//! The 3D pick and its independent oracle — `SmartBox::find_object` over the drawn geometry,
//! the projected-bbox scan `--probe-ui` compares it against (moved out of `acre.rs` at
//! the 2026-09-10 split, see [`super`]).

use crate::play::app::App;
use crate::play::net::probe_cpu_budget;
use crate::scene::{Dats, DynInstance};
use ac_render::convert;
use ac_world::pick::{MouseSelect, PickGeom};
use glam::{Mat4, Vec3};
use std::collections::{HashMap, HashSet};
use std::time::Instant;

/// How far inside a projected polygon's every edge a sample must sit before the
/// §3.9 rasteriser oracle will claim it covers that pixel. See
/// [`point_in_screen_polygon`].
pub const PICK_ORACLE_MARGIN_PX: f32 = 0.5;

/// `--probe-ui`'s §3.9 pick scan grid, in display pixels. Coarse enough that a
/// 2560×1440 viewport is a few thousand rays, fine enough to land on a creature.
pub const PICK_SCAN_STEP: i32 = 24;

/// A screen-space box, `(x0, y0, x1, y1)`.
pub type Bounds2 = (f32, f32, f32, f32);

/// Containment of a screen point in a projected polygon, by consistent edge
/// sidedness — the 2D counterpart of `ac_world::pick::point_in_polygon`, and the
/// containment half of [`App::pick_reference_grid`]. Retail's drawing polygons are
/// authored convex, so consistent sidedness is containment.
///
/// Returns the point's signed distance in pixels to the polygon's nearest edge —
/// **positive inside, negative outside** — so the caller can tell "inside", "outside"
/// and "too close to say" apart. `None` for a degenerate polygon.
///
/// The three-way answer is the point. On a silhouette edge the ray and the
/// rasteriser are deciding about points a fraction of a pixel apart, so a
/// disagreement there is a tie rather than an answer: two polygons that share an
/// edge can each place the sample just outside (a hairline crack the same sidedness
/// arithmetic would open in retail), and a polygon the ray grazes can be a real hit
/// that no rasteriser should claim. [`App::pick_reference_grid`] therefore drops any
/// grid cell that lands within [`PICK_ORACLE_MARGIN_PX`] of ANY polygon's edge,
/// rather than deciding it. Refusing to measure the ambiguous samples keeps the
/// comparison honest without loosening what it asserts about the ones it measures.
pub fn screen_polygon_distance(verts: &[(f32, f32)], px: f32, py: f32) -> Option<f32> {
    let (mut pos, mut neg) = (false, false);
    let mut nearest = f32::MAX;
    for k in 0..verts.len() {
        let (ax, ay) = verts[k];
        let (bx, by) = verts[(k + 1) % verts.len()];
        let (ex, ey) = (bx - ax, by - ay);
        let len = (ex * ex + ey * ey).sqrt();
        if len <= f32::EPSILON {
            return None;
        }
        let cross = ex * (py - ay) - ey * (px - ax);
        if cross > 0.0 {
            pos = true;
        } else if cross < 0.0 {
            neg = true;
        }
        nearest = nearest.min(cross.abs() / len);
    }
    if !nearest.is_finite() {
        return None;
    }
    Some(if pos && neg { -nearest } else { nearest })
}

/// The inclusive grid-cell span one axis of a projected bounding box can cover,
/// **intersected with the scan's own grid** — and that intersection is the fix for
/// board defect 79.
///
/// [`App::pick_reference_grid`] derives the cells a polygon may cover from its
/// PROJECTED bounding box, and that box is unbounded. A polygon with one corner a
/// fraction of a millimetre in front of the near plane survives the `clip.w <= 1e-4`
/// reject and is then divided by that `w`, so it projects to millions of pixels
/// across: the oracle walked millions of cells for one triangle, burned 400–500 s of
/// CPU with nothing reading the socket, and ace-vanilla reaped the session 60 s
/// later. The function's own doc comment said the cost was *"proportional to the
/// projected area of the geometry"* — which was true, and is exactly the hazard.
///
/// **Clamping is lossless, not an approximation.** The scan that consumes the oracle
/// reads cells `0..view.w / step` × `0..view.h / step` and nothing else, so a cell
/// outside that rectangle can never be compared against anything; and the per-cell
/// bbox test the caller still runs is what decides coverage, so the ±1 pad is only a
/// pad. Cost stops being proportional to projected area and becomes "at most one
/// viewport per polygon".
///
/// Returns the clamped inclusive span (`None` when the box misses the grid entirely)
/// and, for the diagnostic, how many cells the UNCLAMPED loop would have walked on
/// this axis — so a run measures defect 79's mechanism instead of asserting it.
pub fn oracle_cell_span(
    lo: f32,
    hi: f32,
    origin: i32,
    step: i32,
    cells: i32,
) -> (Option<(i32, i32)>, u64) {
    if !lo.is_finite() || !hi.is_finite() || hi < lo || step <= 0 || cells <= 0 {
        return (None, 0);
    }
    // `as i64` on a float saturates rather than wrapping, so a bbox corner out at
    // 1e30 px lands on `i64::MAX` instead of a nonsense negative.
    let cell = |v: f32| ((v - origin as f32) / step as f32).floor() as i64;
    let (raw_lo, raw_hi) = (cell(lo).saturating_sub(1), cell(hi).saturating_add(1));
    let unclamped = raw_hi.saturating_sub(raw_lo).saturating_add(1).max(0) as u64;
    let (a, b) = (raw_lo.max(0), raw_hi.min(cells as i64 - 1));
    if a > b {
        (None, unclamped)
    } else {
        (Some((a as i32, b as i32)), unclamped)
    }
}

/// One member of the frame's pick set: a drawn mesh, the object id it belongs
/// to, and its placement (`render/pipeline.md` §3.9.3/§3.9.4).
///
/// The set is built from the same instantiation the draw consumes, in the same
/// order, so "the pick set is exactly the frame's drawn meshes" is structural
/// here rather than a coincidence — and §3.9.6's tie-break, *the first-drawn
/// mesh keeps a tie*, is this vector's own order.
#[derive(Clone)]
pub struct PickPart {
    /// `CPhysicsObj`'s object id — the answer's identity (§3.9.4).
    pub gid: u32,
    /// `CPhysicsPart::physobj_index` — the part's index in its object.
    pub part_index: u32,
    /// The part's `Position` AT THE BUILD: its cell, and its frame block-local to that
    /// cell's landblock (`camera.md` §3.13.1 item 18 — the ray's origin is
    /// taken into the part's frame by `Position::localtolocal`). **Item PICK2: nothing
    /// refreshes these after the build** — no pose write walks the set; the App's probe
    /// oracles read the live pose off the record ([`App::pick_part_pose`]), and only an
    /// offline tool that built the set itself reads these two.
    pub cell: u32,
    pub frame: ac_dat::setup::Frame,
    pub scale: [f32; 3],
    pub geom: std::sync::Arc<PickGeom>,
}

/// Build the pick set from the instantiated dynamics (§3.9.3).
///
/// A part whose GfxObj will not resolve is dropped rather than skipping the
/// object: retail tests each `CPhysicsPart::Draw` independently, so one bad
/// part does not make the rest of a creature unpickable.
pub fn build_pick_set<D: std::borrow::Borrow<DynInstance>>(
    dats: &mut Dats,
    instances: &[D],
) -> Vec<PickPart> {
    let mut out = Vec::new();
    for d in instances {
        // Item ST7a: the App's records, read by reference.
        let DynInstance { gid, inst, .. } = d.borrow();
        for (i, part) in inst.parts.iter().enumerate() {
            // B.10: `part.gfx` is the DRESSED model where an AnimPartChange
            // swapped it, so the pick reads the geometry that is on screen.
            // Item ST7: the GFXOBJ record's own pick geometry (`objects.md` §3.8.0).
            let d = dats.parts_mut();
            let Ok(geom) = d.mesh_cache.pick_geom(d.portal, part.gfx) else {
                continue;
            };
            out.push(PickPart {
                gid: *gid,
                part_index: i as u32,
                cell: part.cell,
                frame: part.frame,
                scale: part.scale,
                geom,
            });
        }
    }
    out
}

/// **Item PICK1 — stamp each dynamics draw item with its part's pick tag**
/// (`ac_render::statics::PartPick`): the owner's object id and the drawing geometry of the
/// GfxObj THAT ITEM DRAWS (`render/pipeline.md` §3.9.4: a part of a world object with an id).
/// `gids` is the scene's object index → gid join ([`crate::scene::DynScene::gids`]). Run once
/// per build, before the upload; never per frame.
///
/// **Item PICK2 — §3.9.3 / §3.9.5: the test runs on the mesh `DrawMesh` is drawing**, the
/// part's `gfxobj[deg_level]`. The builder lays one set of subsets per `gfxobj[]` level, each
/// on its own record's mesh ([`ac_render::statics::MeshData::gfx`]), so each item is tagged
/// with ITS level's GfxObj — its drawing sphere and polygons, off the ONE GFXOBJ store
/// (`MeshCache::pick_geom`, item ST7) — and the walk tests the level it draws
/// (`StaticsRenderer::select_part`). A record the store cannot resolve tags nothing: that
/// subset is not tested.
pub fn tag_scene_picks(
    scene: &mut ac_render::statics::StaticsScene,
    gids: &[u32],
    dats: &mut Dats,
) {
    let mut by_gfx: HashMap<u32, Option<std::sync::Arc<PickGeom>>> = HashMap::new();
    let meshes = &scene.meshes;
    for item in scene
        .opaque
        .iter_mut()
        .chain(scene.clip.iter_mut())
        .chain(scene.alpha.iter_mut())
    {
        let Some(&gid) = gids.get(item.object) else {
            item.pick = None;
            continue;
        };
        let Some(gfx) = meshes.get(item.mesh).map(|m| m.gfx) else {
            item.pick = None;
            continue;
        };
        let geom = by_gfx
            .entry(gfx.raw())
            .or_insert_with(|| {
                let d = dats.parts_mut();
                d.mesh_cache.pick_geom(d.portal, gfx).ok()
            })
            .clone();
        item.pick = geom.map(|geom| ac_render::statics::PartPick { gid, geom });
    }
}

/// **Item PICK1 — `UIElement_SmartBoxWrapper` / `SmartBox`'s pick words** (`ui/panels.md`
/// §6.24.1–§6.24.4, `render/pipeline.md` §3.9.1/§3.9.7): the pending reason, the armed pixel,
/// the found id, the two latches a deferred answer needs, and the answer the last world draw
/// read back.
#[derive(Debug, Default)]
pub struct SmartBoxPick {
    /// `m_SearchReason` — the pending reason (`sr_None` = nothing pending); the handler's step
    /// 6 resets it.
    pub reason: u32,
    /// The selection cursor `find_object`'s accept arm sets (`set_selection_cursor`, whose
    /// `check_selection` the ray test reads first): the window point the next draw casts its
    /// ray through. A refused arm lowers it (`clear_selection_cursor`) and the draw tests no
    /// mesh (`ui/panels.md` §6.24.3.1, A·R490, item CURSOR2).
    pub armed_at: Option<(f32, f32)>,
    /// `lookingForObject` — raised only by an accepted `find_object`, lowered only by the draw
    /// that delivers; a refused arm does not write it, so it stands apart from
    /// [`SmartBoxPick::armed_at`] (§6.24.3.1, item CURSOR2).
    pub looking: bool,
    /// `SmartBox::click_object_id` after the handler's acceptance filter (0 = nothing); a
    /// geometric arm clears it to 0 until its answer (§6.24.3, item PICK2).
    pub found: u32,
    /// The `sr_TargetedUse` arm's latched `targetMode` (§6.24.1, A·R320).
    pub latched_mode: Option<ac_inventory::place::TargetMode>,
    /// `HandleDropRelease`'s latched item for the `sr_Drop` answer (§6.20.4).
    pub drop: Option<crate::play::inventory::ItemDrag>,
    /// The last world draw's records, read back and not yet delivered.
    pub answer: Option<MouseSelect>,
}

/// `Render::pick_ray`'s arithmetic (`render/pipeline.md` §3.9.2) as a free
/// function, so a gate can cast the SAME ray production casts: the unit
/// direction through viewport pixel `(vx, vy)` of a `vw × vh` viewport, from
/// the viewer's rotation `quat` and the vertical lens `fov_y`.
///
/// The pixel in NDC, with no half-pixel bias: §3.9.2 carries none, and the
/// unbiased form is the exact inverse of the viewport map every projection in
/// this client uses, so a ray and a projected vertex agree by construction
/// rather than to within a pixel. The camera Frame's local axes are +X right,
/// +Y forward, +Z up (`ac_render::camera`), which is §3.9.2's Xaxis / Yaxis /
/// Zaxis — and the sign on the up axis is already in `v`. No `Position` and no
/// coordinate enters it (`camera.md` §3.13.6: the ray's direction has no space).
pub fn pick_ray_dir(
    quat: glam::Quat,
    fov_y: f32,
    vx: f32,
    vy: f32,
    vw: f32,
    vh: f32,
) -> Option<Vec3> {
    let tan = (fov_y * 0.5).tan();
    let u = ((2.0 * vx / vw) - 1.0) * tan * (vw / vh);
    let v = (1.0 - (2.0 * vy / vh)) * tan;
    let dir = quat * Vec3::new(u, 1.0, v);
    let dir = dir.normalize_or_zero();
    (dir != Vec3::ZERO).then_some(dir)
}

/// [`App::pick_reference_grid`]'s answer: grid cell -> (object id, view-space
/// depth). Named only because the tuple-in-a-map trips clippy's complexity bar
/// once it is wrapped in a `Result`.
pub type PickReferenceGrid = HashMap<(i32, i32), (u32, f32)>;

impl App {
    /// **Item PICK1 — `SmartBox::get_found_object_id()`**: the object the last answered pick
    /// found — the last world draw's answer (`render/pipeline.md` §3.9.7) or an item cell's
    /// own id (`ui/panels.md` §6.24.2), after `RecvNotice_SmartBoxObjectFound`'s acceptance
    /// filter (§6.24.4 step 1). `None` is the answer `0`. Every reader that wants "the object
    /// under the pointer" between answers — the cursor ladder's `found` term, the
    /// targeted-use preview — reads this one word; none casts a ray.
    ///
    /// What the answer can and cannot be is §3.9's, and three consequences look like bugs
    /// and are not:
    ///
    /// - **the landscape is not pickable at all** (§3.9.3): terrain, cell and building
    ///   geometry never reach `DrawMesh`, so a click on open ground answers nothing. Our
    ///   world statics carry no pick tag ([`tag_scene_picks`] tags the dynamics only);
    /// - **objects that overlap are genuinely hard to click**: the answer is whichever
    ///   polygon the ray meets first and nothing widens the cursor;
    /// - **the player's own body is in the pick set** (§3.9.8, A1 board defect 20): nothing
    ///   on the path asks who the player is, and a wielded or held item is its own candidate.
    pub fn pick_world_object(&self) -> Option<u32> {
        (self.smartbox_pick.found != 0).then_some(self.smartbox_pick.found)
    }

    /// `UIElement_SmartBoxWrapper::RecvNotice_SmartBoxObjectFound` (`panels.md` §6.24.4)
    /// for one answer — step 2, the blink. Step 1's acceptance filter is the pick's own: a
    /// drawn object with no weenie answers `None`, which is the reject rung's `id 0`, as is
    /// a miss. Steps 3–6 (the selection, the dispatch, the tooltip) stay with each caller.
    pub fn smartbox_found(&mut self, id: Option<u32>, reason: u32) {
        let now = self.now();
        let ops = self.world_blink.found(id.unwrap_or(0), reason, now);
        self.apply_world_light_ops(ops);
    }

    /// `Global_Loop`'s blink tick (global message 3), run before its hover arm.
    pub fn tick_world_blink(&mut self) {
        let now = self.now();
        if let Some(op) = self.world_blink.tick(now) {
            self.apply_world_light_ops(vec![op]);
        }
    }

    /// `ApplyLighting` through `CObjectMaint::GetObjectA`: an object that is not drawn
    /// resolves to nothing and the call applies nothing — the count runs on regardless.
    fn apply_world_light_ops(&mut self, ops: Vec<(u32, crate::partlight::LightOp)>) {
        if ops.is_empty() {
            return;
        }
        for (gid, op) in ops {
            let parts = self.gfx.as_ref().and_then(|g| {
                let object = *self.dyn_object_of.get(&gid)?;
                Some(g.world.dynamics.as_ref()?.object_part_count(object))
            });
            if crate::partlight::apply_light_op(&mut self.world_lights, gid, op, parts) {
                self.world_lights_dirty.push(gid);
            }
        }
        self.push_world_lights();
    }

    /// The lit world objects' part materials to their dynamics-renderer objects — **item
    /// FT3:** only the objects named dirty, at their events: a light op or a hook's change
    /// (`world_lights_dirty`), and a dynamics rebuild or re-add, which uploads the object
    /// without them and so names it dirty. A pose write never touches them (it rewrites
    /// `model`/`rot` only); nothing is walked per frame.
    pub fn push_world_lights(&mut self) {
        if self.world_lights_dirty.is_empty() {
            return;
        }
        let mut dirty = std::mem::take(&mut self.world_lights_dirty);
        dirty.sort_unstable();
        dirty.dedup();
        let Some(g) = self.gfx.as_mut() else {
            return;
        };
        let Some(d) = g.world.dynamics.as_mut() else {
            return;
        };
        for gid in dirty {
            if let (Some(light), Some(&object)) =
                (self.world_lights.get(&gid), self.dyn_object_of.get(&gid))
            {
                crate::partlight::push_object(d, &g.queue, object, light);
            }
        }
    }

    /// **The pick's independent oracle** (board defect 61): what is drawn under
    /// each point of a coarse screen grid, answered by *rasterising* the pick set's
    /// drawing polygons instead of casting a ray at them.
    ///
    /// The two paths share only `view_proj` — the matrix the frame actually drew
    /// with — and nothing else: this one projects every polygon to the screen and
    /// asks 2D containment, where [`App::probe_mouse_select`] un-projects one pixel and
    /// walks §3.9.5's sphere/polygon tests in each part's own model space. So a
    /// disagreement is a real statement about the pick, not a tautology. What it
    /// deliberately does *not* test is the matrix itself; if `view_proj` were wrong
    /// both answers would be wrong together, and the witness for that is a
    /// screenshot, not this.
    ///
    /// The value per cell is `(object id, view-space depth)` — the clip `w`, which
    /// for [`convert::view_to_clip`] is distance along the camera's forward axis, so
    /// it is comparable across objects. Polygons with any corner at or behind the
    /// near plane are skipped whole rather than clipped: a partially-clipped polygon
    /// cannot be projected corner-wise, and dropping it can only make the oracle
    /// *miss* something, never invent one.
    ///
    /// Cost is proportional to the projected area of the geometry, not to the number
    /// of grid points, because it walks polygons and stamps the cells they cover.
    ///
    /// **It takes `&mut self` only so it can PUMP THE SOCKET**, and that is not
    /// housekeeping: this body is ~110 s of pure CPU on the reference rig, which
    /// is past ace-vanilla's own session timeout, and a run measured on
    /// 2026-09-07 was dropped mid-build with *"Reason: Network Timeout"* — after
    /// which every later leg scored against a dead link while still passing.
    /// A38's "the probe starved its own socket", one function further in.
    pub fn pick_reference_grid(&mut self, step: i32) -> Result<PickReferenceGrid, String> {
        let view = self.ui.game_viewport();
        let (vw, vh) = (view.w.max(1) as f32, view.h.max(1) as f32);
        // The scan's own grid, and the ONLY cells anything downstream reads.
        let (grid_w, grid_h) = ((view.w / step).max(1), (view.h / step).max(1));
        // Defect 79's own measurement: the most cells any ONE polygon would have
        // driven the loop through before the clamp. On a healthy scene it is a
        // handful; on the scene that hung the run it is millions.
        let mut worst_cells: u64 = 0;
        let mut grid: HashMap<(i32, i32), (u32, f32)> = HashMap::new();
        let mut ambiguous: HashSet<(i32, i32)> = HashSet::new();
        let mut screen: Vec<(f32, f32)> = Vec::with_capacity(32);
        let started = Instant::now();
        for pi in 0..self.pick_set.len() {
            if pi % 16 == 0 {
                self.pump_net_unframed()?;
                probe_cpu_budget(started, "the §3.9 rasteriser oracle")?;
            }
            let part = &self.pick_set[pi];
            // Item PICK2: the part's pose off its record, read at the question.
            let Some((cell, frame)) = self.pick_part_pose(part) else {
                continue;
            };
            let q = frame.quat;
            // The part's block-local model matrix with `off` = block delta to
            // the viewer plus the block-local origin (`camera.md` §3.13.2):
            // the same space `view_proj` is built in.
            let model = Mat4::from_scale_rotation_translation(
                Vec3::from(part.scale),
                glam::Quat::from_xyzw(q[1], q[2], q[3], q[0]),
                Vec3::from(ac_render::space::object_offset(
                    self.cam.cell,
                    cell,
                    frame.origin,
                )),
            );
            let mvp = self.view_proj * model;
            for poly in &part.geom.polys {
                screen.clear();
                let mut depth = f32::MAX;
                let mut clipped = false;
                for v in &poly.verts {
                    let clip = mvp * Vec3::from(*v).extend(1.0);
                    if clip.w <= 1e-4 {
                        clipped = true;
                        break;
                    }
                    let ndc = clip.truncate() / clip.w;
                    screen.push((
                        view.x as f32 + (ndc.x * 0.5 + 0.5) * vw,
                        view.y as f32 + (1.0 - (ndc.y * 0.5 + 0.5)) * vh,
                    ));
                    depth = depth.min(clip.w);
                }
                if clipped || screen.len() < 3 {
                    continue;
                }
                let (mut x0, mut y0, mut x1, mut y1) = (f32::MAX, f32::MAX, f32::MIN, f32::MIN);
                for &(x, y) in &screen {
                    x0 = x0.min(x);
                    y0 = y0.min(y);
                    x1 = x1.max(x);
                    y1 = y1.max(y);
                }
                // The grid cells whose sample point can fall inside the bbox, clamped
                // to the scan's own grid — [`oracle_cell_span`], and board defect 79.
                // The sample point of cell (gx, gy) is the same one the scan uses.
                let (sx, ux) = oracle_cell_span(x0, x1, view.x, step, grid_w);
                let (sy, uy) = oracle_cell_span(y0, y1, view.y, step, grid_h);
                worst_cells = worst_cells.max(ux.saturating_mul(uy));
                let (Some((gx0, gx1)), Some((gy0, gy1))) = (sx, sy) else {
                    continue;
                };
                for gy in gy0..=gy1 {
                    for gx in gx0..=gx1 {
                        let px = (view.x + gx * step + step / 2) as f32;
                        let py = (view.y + gy * step + step / 2) as f32;
                        if px < x0 || px > x1 || py < y0 || py > y1 {
                            continue;
                        }
                        let Some(d) = screen_polygon_distance(&screen, px, py) else {
                            continue;
                        };
                        if d.abs() < PICK_ORACLE_MARGIN_PX {
                            // Too close to this polygon's edge for either method to
                            // be believed about it. The CELL is undecidable, not
                            // just this polygon: awarding it to whatever else covers
                            // it solidly is how a graze became a false failure.
                            ambiguous.insert((gx, gy));
                            continue;
                        }
                        if d < 0.0 {
                            continue;
                        }
                        let e = grid.entry((gx, gy)).or_insert((part.gid, depth));
                        if depth < e.1 {
                            *e = (part.gid, depth);
                        }
                    }
                }
            }
        }
        for cell in &ambiguous {
            grid.remove(cell);
        }
        // Say it out loud when a polygon projected past the viewport, because that is
        // the whole of defect 79 and the clamp makes it invisible.
        let one_viewport = grid_w as u64 * grid_h as u64;
        if worst_cells > one_viewport {
            println!(
                "  (§3.9 oracle: one polygon's projected bbox spans {worst_cells} grid cells, {:.0}× the {grid_w}×{grid_h} scan grid — a near-plane graze, and defect 79's mechanism. Clamped to the grid, which is lossless.)",
                worst_cells as f64 / one_viewport as f64,
            );
        }
        Ok(grid)
    }

    /// Every candidate the ray met at one point, part by part: what the view cone
    /// did with it, what §3.9.5's two stages answered, and the geometry each stage
    /// read. This is the diagnostic the board asked for on defect 61 — a mis-pick is
    /// a statement about which mesh answered, and nothing short of the per-mesh
    /// record says which.
    pub fn dump_pick_candidates(&self, at: (i32, i32), only: &[u32]) {
        let view = self.ui.game_viewport();
        let (vw, vh) = (view.w.max(1) as f32, view.h.max(1) as f32);
        let (vx, vy) = (at.0 as f32 - view.x as f32, at.1 as f32 - view.y as f32);
        let viewer = self.cam.position();
        let Some(dir) = self.pick_ray(vx, vy, vw, vh) else {
            return;
        };
        let planes = convert::frustum_planes(self.view_proj);
        println!(
            "    candidates at {at:?} (ray from {:#010x} {:?} along {dir:?}):",
            viewer.objcell.raw(),
            viewer.frame.origin
        );
        for part in &self.pick_set {
            if !only.is_empty() && !only.contains(&part.gid) {
                continue;
            }
            let name = self.object_name(part.gid);
            // Item PICK2: the part's pose off its record, read at the question.
            let Some((cell, frame)) = self.pick_part_pose(part) else {
                continue;
            };
            let Some((c, r)) = part.geom.sphere else {
                println!(
                    "      {name:?} {:#010x} part {} — NO drawing sphere (unpickable)",
                    part.gid, part.part_index
                );
                continue;
            };
            let q = frame.quat;
            let rot = glam::Quat::from_xyzw(q[1], q[2], q[3], q[0]);
            let scale = Vec3::from(part.scale);
            // Everything in the VIEWER's block space, as `probe_mouse_select` does it.
            let off = Vec3::from(ac_render::space::object_offset(
                viewer.objcell.raw(),
                cell,
                frame.origin,
            ));
            let origin = viewer.frame.origin;
            let origin_in_block = ac_types::position::get_block_offset(cell, viewer.objcell.raw())
                + viewer.frame.origin;
            let centre = off + rot * (scale * Vec3::from(c));
            let world_r = r * scale.abs().max_element();
            let coned = convert::sphere_outside(&planes, centre, world_r);
            let (ts, tp) = match ac_world::pick::part_ray(
                &frame,
                part.scale,
                origin_in_block.to_array(),
                dir.to_array(),
            ) {
                None => (None, None),
                Some((o, d)) => {
                    let ts = ac_world::pick::sphere_intersects_ray(c, r, o, d);
                    let tp = part
                        .geom
                        .polys
                        .iter()
                        .find_map(|p| ac_world::pick::polygon_hits_ray(p, o, d));
                    (ts, tp)
                }
            };
            // How far the ray passes from the sphere's world centre — the number
            // that says whether stage 1 *should* have hit.
            let miss = (centre - origin).reject_from_normalized(dir).length();
            println!(
                "      {name:?} {:#010x} part {:<2} cone={} sphere r={world_r:6.3} \
                 miss={miss:6.3} t_sphere={ts:?} t_poly={tp:?} polys={}",
                part.gid,
                part.part_index,
                if coned { "REJECT" } else { "keep  " },
                part.geom.polys.len(),
            );
            // Per POLYGON, for the ones the rasteriser says cover this pixel: which
            // step of `polygon_hits_ray` refuses them. A mesh that is drawn under the
            // cursor and answers no polygon is refused by one of exactly three tests,
            // and this says which.
            let Some((o, d)) = ac_world::pick::part_ray(
                &frame,
                part.scale,
                origin_in_block.to_array(),
                dir.to_array(),
            ) else {
                continue;
            };
            let model = Mat4::from_scale_rotation_translation(scale, rot, off);
            let mvp = self.view_proj * model;
            let mut shown = 0;
            for (i, poly) in part.geom.polys.iter().enumerate() {
                let mut screen = Vec::with_capacity(poly.verts.len());
                let mut ok = true;
                for v in &poly.verts {
                    let clip = mvp * Vec3::from(*v).extend(1.0);
                    if clip.w <= 1e-4 {
                        ok = false;
                        break;
                    }
                    let ndc = clip.truncate() / clip.w;
                    screen.push((
                        view.x as f32 + (ndc.x * 0.5 + 0.5) * vw,
                        view.y as f32 + (1.0 - (ndc.y * 0.5 + 0.5)) * vh,
                    ));
                }
                // (`Option::is_none_or` is 1.82 and this workspace declares
                // MSRV 1.80, so the match spells it out.)
                if !ok
                    || match screen_polygon_distance(&screen, at.0 as f32, at.1 as f32) {
                        Some(d) => d < PICK_ORACLE_MARGIN_PX,
                        None => true,
                    }
                {
                    continue;
                }
                let nd = poly.normal[0] * d[0] + poly.normal[1] * d[1] + poly.normal[2] * d[2];
                let no = poly.normal[0] * o[0] + poly.normal[1] * o[1] + poly.normal[2] * o[2];
                let t = -(no + poly.d) / nd;
                let hit = [o[0] + t * d[0], o[1] + t * d[1], o[2] + t * d[2]];
                let inside = ac_world::pick::point_in_polygon(&poly.verts, poly.normal, hit);
                println!(
                    "        poly {i:<4} sides={} n·dir={nd:+.5} t={t:+.4} \
                     backface_reject={} in_polygon={inside} verts={}",
                    poly.sides_type,
                    poly.sides_type == 0 && nd > 0.0,
                    poly.verts.len(),
                );
                if !inside {
                    // Why not. The dropped-axis projection the 3D test runs in, the
                    // screen projection the rasteriser ran in, and the plane the two
                    // are supposed to share.
                    let n = poly.normal;
                    let (ax, ay, az) = (n[0].abs(), n[1].abs(), n[2].abs());
                    let (pi, pj) = if ax >= ay && ax >= az {
                        (1, 2)
                    } else if ay >= az {
                        (2, 0)
                    } else {
                        (0, 1)
                    };
                    println!(
                        "          normal {n:?} d={} drop axis -> ({pi},{pj})",
                        poly.d
                    );
                    // Where the ray's own plane-hit lands on screen. It MUST be the
                    // point we cast through, because the un-projection round-trips
                    // and `part_ray` is the exact inverse of this same `mvp`. If it
                    // is not, the ray and the draw are not the same ray.
                    let hclip = mvp * Vec3::from(hit).extend(1.0);
                    let hndc = hclip.truncate() / hclip.w;
                    println!(
                        "          hit(model) {hit:?}  2D ({:.4},{:.4})  reprojects to \
                         ({:.2},{:.2})",
                        hit[pi],
                        hit[pj],
                        view.x as f32 + (hndc.x * 0.5 + 0.5) * vw,
                        view.y as f32 + (1.0 - (hndc.y * 0.5 + 0.5)) * vh,
                    );
                    for (k, v) in poly.verts.iter().enumerate() {
                        let plane_err = n[0] * v[0] + n[1] * v[1] + n[2] * v[2] + poly.d;
                        let a = *v;
                        let b = poly.verts[(k + 1) % poly.verts.len()];
                        let cross = (b[pi] - a[pi]) * (hit[pj] - a[pj])
                            - (b[pj] - a[pj]) * (hit[pi] - a[pi]);
                        println!(
                            "          v{k} model {v:?} 2D ({:.4},{:.4}) screen {:?} \
                             off-plane {plane_err:+.5} cross {cross:+.6}",
                            v[pi], v[pj], screen[k],
                        );
                    }
                    println!("          point {:?}", (at.0 as f32, at.1 as f32));
                }
                shown += 1;
                if shown == 2 {
                    break;
                }
            }
            if shown == 0 {
                println!("        (no polygon of this part projects over the point)");
            }
        }
    }

    /// The screen-space bounding box of one object's **drawn** geometry, by
    /// projecting the pick set's own vertices — and, separately, of its parts'
    /// drawing spheres. `None` for a box nothing contributed to.
    ///
    /// This exists for the gate, and it is deliberately a *different* question
    /// from the ray: it measures where the model is on screen without asking
    /// the pick anything, so "the cursor is over the model" can be checked
    /// against something other than the code under test.
    ///
    /// Two boxes because §3.9.6 has two records. A POLYGON answer means the ray
    /// met the model, so the cursor must be inside the mesh box. A SPHERE answer
    /// means every polygon missed and the mesh answered off its drawing sphere,
    /// which is bigger than the model — so only the sphere box binds. Checking a
    /// sphere answer against the mesh box would be checking retail's fallback
    /// against a rule it does not follow.
    pub fn picked_screen_bounds(
        &self,
        gid: u32,
    ) -> (Option<Bounds2>, Option<Bounds2>, usize, usize) {
        let view = self.ui.game_viewport();
        let (vw, vh) = (view.w.max(1) as f32, view.h.max(1) as f32);
        let (mut mesh, mut sphere) = (None, None);
        let (mut parts, mut polys) = (0usize, 0usize);
        let add = |b: &mut Option<Bounds2>, clip: glam::Vec4| {
            if clip.w <= 0.0 {
                return;
            }
            let ndc = clip.truncate() / clip.w;
            let sx = view.x as f32 + (ndc.x * 0.5 + 0.5) * vw;
            let sy = view.y as f32 + (1.0 - (ndc.y * 0.5 + 0.5)) * vh;
            *b = Some(match *b {
                None => (sx, sy, sx, sy),
                Some((x0, y0, x1, y1)) => (x0.min(sx), y0.min(sy), x1.max(sx), y1.max(sy)),
            });
        };
        for part in self.pick_set.iter().filter(|p| p.gid == gid) {
            // Item PICK2: the part's pose off its record, read at the question.
            let Some((cell, frame)) = self.pick_part_pose(part) else {
                continue;
            };
            parts += 1;
            polys += part.geom.polys.len();
            let q = frame.quat;
            let model = Mat4::from_scale_rotation_translation(
                Vec3::from(part.scale),
                glam::Quat::from_xyzw(q[1], q[2], q[3], q[0]),
                Vec3::from(ac_render::space::object_offset(
                    self.cam.cell,
                    cell,
                    frame.origin,
                )),
            );
            for poly in &part.geom.polys {
                for v in &poly.verts {
                    add(
                        &mut mesh,
                        self.view_proj * model * Vec3::from(*v).extend(1.0),
                    );
                }
            }
            // The drawing sphere's extent, bounded CONSERVATIVELY: the eight
            // corners of the sphere's world AABB. The AABB encloses the sphere,
            // so its projection encloses the sphere's silhouette — where four
            // points on the screen axes do not, and under-covered the true
            // silhouette by a pixel on the first live run.
            if let Some((c, r)) = part.geom.sphere {
                let centre = (model * Vec3::from(c).extend(1.0)).truncate();
                let r = r * Vec3::from(part.scale).abs().max_element();
                for i in 0..8u8 {
                    let d = Vec3::new(
                        if i & 1 == 0 { -r } else { r },
                        if i & 2 == 0 { -r } else { r },
                        if i & 4 == 0 { -r } else { r },
                    );
                    add(&mut sphere, self.view_proj * (centre + d).extend(1.0));
                }
            }
        }
        (mesh, sphere, parts, polys)
    }

    /// **Item PICK1 — one arming site of `ui/panels.md` §6.24.1**: the reason ladder's guard,
    /// then `UIElement_SmartBoxWrapper::FindObject` at the pointer. The guard refuses an arm
    /// whose reason the pending one already outranks — the pending reason is `m_SearchReason`,
    /// which only the handler's step 6 resets — so at most one pick is armed per world draw.
    /// Answers whether the arm was taken.
    ///
    /// `FindObject` (§6.24.2): over an item cell the found object is that cell's item id,
    /// answered at once through the handler with no ray. Otherwise `SmartBox::find_object`
    /// (`render/pipeline.md` §3.9.1, `ui/panels.md` §6.24.3.1, item CURSOR1) clears the found id
    /// to 0 FIRST, then: inside the 3-D viewport it stores the pixel the NEXT world draw casts its
    /// ray through ([`App::selection_ray`]) and stores 0 into `selected_object_in_view`
    /// (§6.21.5.1 item 7); outside it, it refuses — nothing is armed and no answer will come.
    ///
    /// The reason is written BEFORE `find_object` and a refusal leaves it pending (§6.24.3.1):
    /// the one reset is the handler's step 6, so after a refused hover arm the `< 1` guard shuts
    /// every hover arm until a higher arm is taken inside the viewport and answered. `sr_Drop`
    /// arms with no guard (`HandleDropRelease`, §6.24.3.1).
    pub fn arm_world_pick(&mut self, reason: u32) -> bool {
        if reason != crate::partlight::sr::DROP && self.smartbox_pick.reason >= reason {
            return false;
        }
        // Every arming site writes `m_SearchReason` before it calls `FindObject` (§6.24.3.1).
        self.smartbox_pick.reason = reason;
        let at = (self.cursor.0 as i32, self.cursor.1 as i32);
        if let Some(hit) = self.mouse.over.and_then(|e| self.item_cell_hit(e, at)) {
            self.smartbox_object_found(hit.object.unwrap_or(0));
            return true;
        }
        // `find_object` step 2 (item PICK2, CURSOR1): the pair (`click_object_id` 0,
        // `click_object_index` −1; this client keeps no index) is cleared BEFORE the viewport
        // subtract, so a refused point clears it too — WITHOUT raising: no handler, no ladder.
        // Until an answer, `get_found_object_id()` reads 0.
        self.smartbox_pick.found = 0;
        let vp = self.ui.game_viewport();
        let inside = at.0 >= vp.x && at.1 >= vp.y && at.0 < vp.x + vp.w && at.1 < vp.y + vp.h;
        if !inside {
            // Step 5: `clear_selection_cursor()`, return 0; neither `lookingForObject` nor the
            // in-view flag is written, and the reason above stays pending. After an accepted
            // arm in the same frame `lookingForObject` stays up with no pixel, so the draw tests
            // no mesh and delivers id 0 under THIS arm's reason (§6.24.3.1, A·R490, item
            // CURSOR2).
            self.smartbox_pick.armed_at = None;
            return false;
        }
        // Step 4: `set_selection_cursor`, the in-view flag 0, `lookingForObject` 1.
        self.smartbox_pick.armed_at = Some(self.cursor);
        self.smartbox_pick.looking = true;
        self.selected_object_in_view = false;
        true
    }

    /// **Item PICK1 — `Render::update_viewpoint`'s selection ray** (`render/pipeline.md`
    /// §3.9.2) for this frame's world draw: the unit direction through the pixel
    /// `find_object` stored ([`App::pick_ray`]), from the viewer the draw is built from.
    /// `None` while no pick is armed — `check_selection` stays down and the draw tests
    /// nothing.
    pub fn selection_ray(&self) -> Option<ac_render::statics::SelectionRay> {
        let at = self.smartbox_pick.armed_at?;
        let view = self.ui.game_viewport();
        let (vw, vh) = (view.w.max(1) as f32, view.h.max(1) as f32);
        let dir = self.pick_ray(at.0 - view.x as f32, at.1 - view.y as f32, vw, vh)?;
        // `frameContext.viewer.viewpoint`; each part takes it into its own block in the draw.
        let viewer = self.cam.position();
        Some(ac_render::statics::SelectionRay {
            viewer_cell: viewer.objcell.raw(),
            origin: viewer.frame.origin,
            dir,
        })
    }

    /// **Item PICK1 — `SmartBox::DrawNoBlit`'s read-back** (§3.9.7), after this frame's world
    /// draw: the draw's `selected_object_in_view` store of 1 (§6.21.5.1 item 7: a part of the
    /// in-view object was drawn inside the view cone), and — only while `lookingForObject` is
    /// up — the answer, held for [`App::deliver_world_pick`], and `lookingForObject` lowered;
    /// then `clear_selection_cursor()` as always: one arm, one answer.
    ///
    /// Item CURSOR2 (§6.24.3.1, A·R490): `lookingForObject` up with the selection cursor down
    /// (an accepted arm, then a refused one) still delivers — the draw tested no mesh, so both
    /// records are empty and the answer is id 0 (part index 0), under the pending reason.
    pub fn read_back_selection(&mut self, answer: MouseSelect, in_view: bool) {
        if in_view {
            self.selected_object_in_view = true;
        }
        if std::mem::take(&mut self.smartbox_pick.looking) {
            self.smartbox_pick.answer = Some(answer);
        }
        self.smartbox_pick.armed_at = None;
    }

    /// **Item PICK1 — `ECM_UI::SendNotice_SmartBoxObjectFound`** for the world draw's held
    /// answer (§6.24.3): `GetMouseSelectionObjectID()` — the POLYGON record, else the SPHERE
    /// record, else 0 (§3.9.6) — to the handler. Run after the frame is presented, so what the
    /// answer changes (a blink's first HIGH) is first drawn by the next frame, as §6.24.4's
    /// timeline has it.
    ///
    /// Item CURSOR1 (`ui/panels.md` §6.23.2.1): the ladder's event callers the answer's steps 3–4
    /// moved (the busy count of a use on the object already under the pointer, a target mode)
    /// are compared right after it, so the cursor changes in the frame the answer lands.
    pub fn deliver_world_pick(&mut self) {
        if let Some(answer) = self.smartbox_pick.answer.take() {
            self.smartbox_object_found(answer.answer().map_or(0, |r| r.object_id));
            self.cursor_events();
        }
    }

    /// **`UIElement_SmartBoxWrapper::RecvNotice_SmartBoxObjectFound` — one body, every
    /// answer** (`ui/panels.md` §6.24.3/§6.24.4), under the pending reason. Raised by the
    /// world draw's read-back ([`App::deliver_world_pick`]) and by `FindObject`'s item-cell
    /// short circuit. In the handler's order: step 1, the acceptance filter (a non-zero id the
    /// client holds no weenie for re-enters as `0`) and `click_object_id`; step 2, the blink;
    /// steps 3–4 by reason — a press's [`App::world_pick_answered`], `sr_Drop`'s
    /// [`App::drop_answered`], nothing for `sr_MouseOver`; step 5, the tooltip on a change of
    /// found id ([`App::world_tooltip_found`]); step 6, the reason back to `sr_None`.
    pub fn smartbox_object_found(&mut self, raw: u32) {
        use crate::partlight::sr;
        let reason = self.smartbox_pick.reason;
        // Item UIFRAME1: a keyed read of the object table, not a scan.
        let id = (raw != 0 && self.session.object(raw).is_some()).then_some(raw);
        self.smartbox_pick.found = id.unwrap_or(0);
        self.smartbox_found(id, reason);
        match reason {
            sr::NONE | sr::MOUSE_OVER => {}
            sr::DROP => self.drop_answered(id),
            _ => self.world_pick_answered(reason, raw, id),
        }
        self.world_tooltip_found(id);
        self.smartbox_pick.reason = sr::NONE;
    }

    /// `Render::pick_ray(viewer_origin, sel_x, sel_y)` (`render/pipeline.md`
    /// §3.9.2): the world-space unit direction through one viewport-relative pixel.
    ///
    /// §3.9.2 builds it out of the **viewer frame's own axes** and the screen
    /// parameters — `d = Xaxis·u + Yaxis·vdst − Zaxis·v` — and inverts nothing.
    /// This does the same: `u`/`v` are the pixel in tangent units off this frame's
    /// FOV and aspect, and the camera quaternion turns the camera-local triple
    /// (right, forward, up) into world. §3.4's software `xinvscale`/`yinvscale`/
    /// `tx`/`ty`/`vdst` are not carried by this client, so the tangent form is
    /// [STATED, §3.9.9] — it describes the same frustum §3.4's projection does, which is
    /// what makes the ray agree with the draw.
    ///
    /// **Board defect 61 was here, and the shape of the bug is worth keeping.**
    /// This used to un-project the pixel through `self.view_proj.inverse()`. That
    /// is algebraically the same ray and numerically is not: `view_proj` folds in
    /// `view_from_world`'s translation by the **absolute world position**, which in
    /// a landblock like Holtburg is ≈ (31264, 18472). Inverting a matrix whose
    /// entries span 1 … 3·10⁴ in `f32`, then subtracting the camera position back
    /// off a far-plane point built from those same huge numbers, is two rounds of
    /// catastrophic cancellation. Measured live: the ray cast through pixel
    /// (1164, 492) reprojected to (1122.4, 493.9) — **~42 px of error**, about
    /// 1.5°. Big targets survived that; thin ones and grazing surfaces did not, so
    /// the pick answered a *different* object with no rule in §3.9 to blame. The
    /// camera-basis form never touches a world coordinate at all: the numbers it
    /// works in are the tangent of half an angle and a unit quaternion.
    pub fn pick_ray(&self, vx: f32, vy: f32, vw: f32, vh: f32) -> Option<Vec3> {
        // The lens the draw was built with (`App::lens` — the preference over
        // the same viewport aspect, or the fade's override), so the ray and
        // the draw share a frustum.
        pick_ray_dir(self.cam.quat(), self.lens(vw / vh).fov_y, vx, vy, vw, vh)
    }

    /// **Probe instrument (item PICK2)** — a pick part's `Position` as its object's RECORD
    /// holds it now: `(cell, block-local frame)` of part `part_index`, the pair every pose
    /// writer composes (`UpdateParts` / the rigid move, item ST7b) and the device is written
    /// from. Read on demand by the probe oracles; `None` once the record is gone.
    pub fn pick_part_pose(&self, part: &PickPart) -> Option<(u32, ac_dat::setup::Frame)> {
        self.dyn_records
            .get(&part.gid)?
            .part_pose(part.part_index as usize)
    }

    /// **Probe instrument (item PICK1)** — the interior cells a fresh plan's walks draw (each
    /// `CellClip::drawn_cells`, the indoor walk's and every building walk's): the drawn-cell
    /// half of [`App::probe_mouse_select`]'s candidate test. Taken once per probe question;
    /// the frame keeps no such set.
    pub fn probe_drawn_cells(&self) -> std::collections::BTreeSet<u32> {
        let plan = self.world_plan();
        plan.cell_clip
            .iter()
            .flat_map(|c| c.drawn_cells().iter().copied())
            .chain(
                plan.building_clips
                    .iter()
                    .flat_map(|(_, c)| c.drawn_cells().iter().copied()),
            )
            .collect()
    }

    /// **Probe instrument (item PICK1)** — §3.9's pick re-run on the CPU at the CURRENT
    /// cursor over the resident `pick_set`: each part kept when its cell is in `drawn` (or
    /// outdoors), it is not NoDraw and its drawing sphere is not outside the view cone, then
    /// the ray and §3.9.6's records, in pick-set order. This is the walk production ran per
    /// moved frame until PICK1; production now answers from the world draw's own admitted
    /// parts (`StaticsRenderer::take_selection`). The probe rows ask thousands of synthetic
    /// cursor points with no world draw between them, which an armed pick cannot answer —
    /// nothing on the production path calls this.
    pub fn probe_mouse_select(&self, drawn: &std::collections::BTreeSet<u32>) -> MouseSelect {
        let none = MouseSelect::new();
        let view = self.ui.game_viewport();
        let vx = self.cursor.0 - view.x as f32;
        let vy = self.cursor.1 - view.y as f32;
        let (vw, vh) = (view.w.max(1) as f32, view.h.max(1) as f32);
        if !(0.0..vw).contains(&vx) || !(0.0..vh).contains(&vy) {
            return none;
        }
        let viewer = self.cam.position();
        let Some(dir) = self.pick_ray(vx, vy, vw, vh) else {
            return none;
        };
        let planes = convert::frustum_planes(self.view_proj);
        let mut ms = MouseSelect::new();
        for part in &self.pick_set {
            if !self.probe_part_drawn_in_cone(part, &planes, &viewer, drawn) {
                continue;
            }
            // Item PICK2: the part's pose off its record, read at the question.
            let Some((cell, frame)) = self.pick_part_pose(part) else {
                continue;
            };
            let origin_in_block = ac_types::position::get_block_offset(cell, viewer.objcell.raw())
                + viewer.frame.origin;
            ms.test_part(
                &part.geom,
                &frame,
                part.scale,
                origin_in_block.to_array(),
                dir.to_array(),
                part.gid,
                part.part_index,
                true,
            );
        }
        ms
    }

    /// **Probe instrument (item PICK1)** — [`App::probe_mouse_select`]'s answer through
    /// §6.24.4 step 1's acceptance filter, named as the selection names it.
    pub fn probe_pick_world_named(&self) -> Option<(u32, String)> {
        let hit = self
            .probe_mouse_select(&self.probe_drawn_cells())
            .answer()?;
        self.session.objects().find(|o| o.gid.0 == hit.object_id)?;
        Some((hit.object_id, self.object_name(hit.object_id)))
    }

    /// **Probe instrument (item PICK1)** — [`App::probe_pick_world_named`]'s id.
    pub fn probe_pick_world_object(&self) -> Option<u32> {
        self.probe_pick_world_named().map(|(g, _)| g)
    }

    /// **Probe instrument (item PICK1)** — [`App::probe_mouse_select`]'s candidate test for
    /// one resident part: its cell drawn (the player family by its LIVE registration, item
    /// AP3), not NoDraw (`CPhysicsPart::Draw`'s first return, item CF1), and its drawing
    /// sphere not outside `planes` (§3.9.3's reject).
    fn probe_part_drawn_in_cone(
        &self,
        part: &PickPart,
        planes: &[glam::Vec4; 6],
        viewer: &ac_types::position::Position,
        drawn: &std::collections::BTreeSet<u32>,
    ) -> bool {
        // Item PICK2: the part's pose off its record, read at the question.
        let Some((cell, frame)) = self.pick_part_pose(part) else {
            return false;
        };
        let is_drawn = |c: &u32| ac_types::position::is_outdoor_cell(*c) || drawn.contains(c);
        let (family, registration) = &self.dyn_player_registration;
        let cell_drawn = if family.contains(&part.gid) {
            registration.iter().any(is_drawn)
        } else {
            is_drawn(&cell)
        };
        if !cell_drawn {
            return false;
        }
        if self
            .effects
            .appearance(part.gid)
            .and_then(|a| a.parts.get(part.part_index as usize))
            .is_some_and(|p| p.no_draw)
        {
            return false;
        }
        let Some((c, r)) = part.geom.sphere else {
            return false;
        };
        let q = frame.quat;
        let rot = glam::Quat::from_xyzw(q[1], q[2], q[3], q[0]);
        let scale = Vec3::from(part.scale);
        let off = Vec3::from(ac_render::space::object_offset(
            viewer.objcell.raw(),
            cell,
            frame.origin,
        ));
        let centre = off + rot * (scale * Vec3::from(c));
        let world_r = r * scale.abs().max_element();
        !convert::sphere_outside(planes, centre, world_r)
    }
}

/// `App` as §6.24.5's pointer surface — the two calls a pick answer orders, each the
/// production body every other trigger already reaches: `SetSelectedObject(id, 0)` and
/// `ClientUISystem::ExamineObject(id)`.
///
/// Nothing here decides anything. The decision is
/// [`crate::panels::smartbox::answer`]'s and the ORDER is
/// [`crate::panels::smartbox::apply`]'s, so the 3D view, the item list, the paperdoll and
/// the examine-target pick cannot drift apart: there is one body that runs select-then-
/// examine and all four call it.
impl crate::panels::smartbox::PointerSurface for App {
    fn select(&mut self, id: u32) {
        self.set_selected(Some(id));
    }

    fn examine(&mut self, id: u32) {
        self.examine_object(id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A 2560×1440 viewport at [`PICK_SCAN_STEP`], which is the reference rig.
    const GRID: (i32, i32) = (2560 / PICK_SCAN_STEP, 1440 / PICK_SCAN_STEP);

    /// An ordinary on-screen polygon keeps exactly the span the pre-defect-79
    /// code walked — `floor((v - origin) / step)` with a one-cell pad — so the
    /// clamp cannot have changed a single answer on a healthy scene.
    #[test]
    fn a_polygon_inside_the_viewport_keeps_its_old_span() {
        let step = PICK_SCAN_STEP;
        let (span, unclamped) = oracle_cell_span(100.0, 260.0, 0, step, GRID.0);
        let want = (
            (100.0f32 / step as f32).floor() as i32 - 1,
            (260.0f32 / step as f32).floor() as i32 + 1,
        );
        assert_eq!(span, Some(want), "the unclamped formula, unchanged");
        assert_eq!(unclamped, (want.1 - want.0 + 1) as u64);
    }

    /// **Board defect 79, as a number.** A polygon with one corner a fraction of a
    /// millimetre in front of the near plane survives `pick_reference_grid`'s
    /// `clip.w <= 1e-4` reject and is then divided by that `w`. At w = 2e-4 and a
    /// half-metre of lateral offset the corner lands millions of pixels off screen,
    /// and the old loop walked every cell of that box: **over 27 million cells for
    /// ONE triangle**, at ~4 edge tests each. That is the 400–500 s of unread socket
    /// the shard then reaped, and it is why the burn was rig-state dependent rather
    /// than input-dependent — it takes one polygon in one pose, not more geometry.
    ///
    /// The clamp answers the scan's own grid and nothing wider.
    #[test]
    fn a_near_plane_graze_is_what_burned_the_cpu_and_is_now_bounded() {
        let step = PICK_SCAN_STEP;
        // ndc.x = clip.x / w with w just past the reject; the projected corner is
        // (0.5 / 2e-4) × half-width pixels out.
        let grazed = (0.5f32 / 2.0e-4) * 0.5 * 2560.0;
        let (sx, ux) = oracle_cell_span(-grazed, grazed, 0, step, GRID.0);
        let (sy, uy) = oracle_cell_span(-grazed, grazed, 0, step, GRID.1);
        let would_have_walked = ux * uy;
        assert!(
            would_have_walked > 27_000_000,
            "one polygon, {would_have_walked} cells before the clamp"
        );
        // …and after it, at most the grid the scan reads.
        assert_eq!(sx, Some((0, GRID.0 - 1)));
        assert_eq!(sy, Some((0, GRID.1 - 1)));
        let walked = (GRID.0 as u64) * (GRID.1 as u64);
        assert!(
            would_have_walked / walked > 4_000,
            "the 4000× CPU gap defect 78 recorded and could not explain"
        );
    }

    /// A box wholly off the grid is not iterated at all — the same answer the old
    /// per-cell bbox test gave, reached without walking to it.
    #[test]
    fn a_bbox_off_the_grid_yields_no_span() {
        let step = PICK_SCAN_STEP;
        assert_eq!(oracle_cell_span(-9000.0, -8000.0, 0, step, GRID.0).0, None);
        assert_eq!(
            oracle_cell_span(90_000.0, 99_000.0, 0, step, GRID.0).0,
            None
        );
    }

    /// The saturating casts are load-bearing: `f32::MAX / step` does not fit an
    /// `i32`, and a wrapping cast would turn the span negative and iterate nothing
    /// — silently dropping real coverage instead of clamping it.
    #[test]
    fn an_absurd_bbox_saturates_instead_of_wrapping() {
        let step = PICK_SCAN_STEP;
        let (span, unclamped) = oracle_cell_span(-f32::MAX, f32::MAX, 0, step, GRID.0);
        assert_eq!(span, Some((0, GRID.0 - 1)), "still the whole grid");
        assert_eq!(unclamped, i64::MAX as u64, "saturated, not wrapped");
        assert_eq!(oracle_cell_span(f32::NAN, 1.0, 0, step, GRID.0).0, None);
        assert_eq!(
            oracle_cell_span(0.0, f32::INFINITY, 0, step, GRID.0).0,
            None
        );
    }
}

//! `panels.md` §6.9.4 — `VividTargetIndicator`, the 3D world's selection
//! indicator: the four arrows that surround the selected creature, and the
//! single pointer they collapse into once it leaves the view.
//!
//! **This is not the radar's selection mark.** The radar's is four static
//! 5-px bars drawn into the radar disc (`super::blips`, §6.9.2); this is a
//! separate singleton living inside classic_smartbox, the 3D window. The two
//! were reported as one thing and are two. What they DO share is the colour:
//! `SetSelected` calls `gmRadarUI::GetBlipColor(selectedID)` verbatim and
//! subscribes to the same `SendNotice_ChangeRadarLook`, so the code below
//! calls [`super::blips::blip_color`] rather than forking a second ladder.
//!
//! **There is no animation in this widget** — no frame sequence, no duration,
//! no easing. `OnDraw` moves and resizes the container to the target's screen
//! rectangle every frame; the four arrows are corner-anchored children, so they
//! open and close because the *box* does.
//!
//! **Two things A36 got wrong, both corrected here by A·R53** (§6.9.6 plus the
//! rewritten §6.9.4 bullets — A1 board defect 57):
//!
//! 1. **The box is the rectangle INFLATED BY ONE CORNER ICON ON EVERY SIDE** —
//!    `MoveTo(left − cw, top − ch)` then `ResizeTo((R − X) + cw, (B − Y) + ch)`,
//!    i.e. `(w + 2·cw) × (h + 2·ch)`. So the four arrows sit *outside* the
//!    target rather than on it, and as the projected target shrinks toward a
//!    point the box **floors at 24 × 24**. That inflation is the whole of the
//!    indicator's minimum size; there is no separate floor constant, and a
//!    client that sets the box equal to the rectangle has no floor at all.
//! 2. **`min_dist` = 8.0 is the OFF-SCREEN pointer's clamp margin and nothing
//!    else.** The on-screen branch's eight `8`s are integer literals in that
//!    body and it never reads `min_dist`. Same number, different provenance —
//!    which is why [`MIN_DIST`] and [`ONSCREEN_MARGIN`] are two constants.
//!
//! The rectangle itself is §6.9.6 — [`bounding_box`], the projection of two
//! corners of a **view-aligned square around the selection sphere**, not a
//! model AABB — computed for the frame the world pass drew, from the viewer it
//! drew with (`App::bounding_box_for(&plan, gid)`; item SI1), and never from
//! the UI tick's camera.

use ac_types::frame::F_EPSILON;
use ac_types::position::Position;
use ac_ui::draw::Rect;
use glam::{Mat4, Vec3};

/// `PlayerOption` **ordinal** `0x0E` `VividTargetingIndicator`
/// (`types/enums.md`: field `options_`, bit `0x8000` — the ordinal is what
/// the M10 table joins, never the bit).
pub const OPTION_VIVID_TARGETING_INDICATOR: u32 = 0x0E;

/// `min_dist` — a file-static float in the `VividTargetIndicator` translation
/// unit, and the **off-screen pointer's** viewport clamp margin. Its only
/// readers are the two `MathLib::Clamp` calls that close the off-screen branch:
/// it is not a minimum box extent, not a minimum distance, and the on-screen
/// path never reads it (§6.9.4, as re-derived by A·R53 — A·R44's own check on
/// it was vacuous when the section was written).
pub const MIN_DIST: i32 = 8;
/// The eight integer literal `8`s of §6.9.4's **on-screen** clamp. The same
/// number as [`MIN_DIST`] and a different constant, because they are different
/// constants in the image and only one of them is `min_dist`.
pub const ONSCREEN_MARGIN: i32 = 8;

/// The four on-screen corner arrows are 12×12 (classic_smartbox authors them
/// at (0,0)/(88,0)/(0,88)/(88,88) inside a 100×100 box — corner-anchored, so
/// 88 = 100 − 12 and the offsets follow the box at any size).
pub const CORNER_SIZE: i32 = 12;
/// The eight off-screen pointers are 24×24.
pub const POINTER_SIZE: i32 = 24;

/// The `VividIndicators` rows, by their mapper enum (map `0x10000009` →
/// mapper `0x2500000D`; `dat/didmapper.md` §3.3). Enum 0 is `UNDEF`; the
/// twelve the widget fetches are 1…12, and the id order of the four
/// classic_smartbox corner children matches the first four exactly.
pub mod indicators {
    pub const ONSCREEN_NW: u32 = 1;
    pub const ONSCREEN_NE: u32 = 2;
    pub const ONSCREEN_SW: u32 = 3;
    pub const ONSCREEN_SE: u32 = 4;
    pub const OFFSCREEN_NW: u32 = 5;
    pub const OFFSCREEN_N: u32 = 6;
    pub const OFFSCREEN_NE: u32 = 7;
    pub const OFFSCREEN_W: u32 = 8;
    pub const OFFSCREEN_E: u32 = 9;
    pub const OFFSCREEN_SW: u32 = 10;
    pub const OFFSCREEN_S: u32 = 11;
    pub const OFFSCREEN_SE: u32 = 12;
}

/// classic_smartbox's authored element ids (§6.9.4). They carry no image —
/// `CopyImage` renders a Colorized copy at runtime and installs it
/// with `SetImage` — so a client never blits their media; it blits the
/// mapper's surface tinted by the blip colour.
pub mod elements {
    /// The on-screen container, authored 100×100 and centre-anchored.
    pub const BOX: u32 = 0x1000_0038;
    /// Its four corner children, in id order NW / NE / SW / SE.
    pub const CORNERS: [u32; 4] = [0x1000_0039, 0x1000_003A, 0x1000_003B, 0x1000_003C];
    /// The 24×24 off-screen pointer.
    pub const POINTER: u32 = 0x1000_0045;
}

/// `VividTargetIndicator::SetSelected`'s filter (§6.9.6.1(a), §6.9.4 as
/// CORRECTED by A·R221) — the id `SmartBox::SetTargetObjectID` receives, decided
/// BEFORE any projection: `id == player_id` → 0; the object resolves and
/// (`IsOwnedByPlayer()` **OR** `current_state == IN_CONTAINER`) → 0; otherwise the
/// id itself. Three independent refusals, OR-ed — so the player's own wielded
/// weapon, an item in any container and the player are never indicated, and
/// another creature's wielded item (not owned, not contained) is. 0 hides both
/// elements. `resolved` is `None` when the object does not resolve, which keeps
/// the id (§6.9.6's `ObjectNotFound_OSS` then touches neither element).
///
/// [CORRECTED D2 — this was `indicates(...)`, `!(owned && !in_container)`: an
/// AND, which drew the pips for a player-owned object that also carried a
/// container id.]
pub fn set_selected(
    id: u32,
    player: u32,
    resolved: Option<(bool, ac_inventory::PositionState)>,
) -> u32 {
    if id == player {
        return 0;
    }
    match resolved {
        Some((owned, state)) if owned || state == ac_inventory::PositionState::InContainer => 0,
        _ => id,
    }
}

/// [`set_selected`] over the live inventory model — `IsOwnedByPlayer` is the
/// model's container/wielder walk (§6.22.8) and `current_state` its
/// `DeterminePositionState` (`world/inventory.md` §3.7). The ONE body the App's
/// re-evaluation and `cargo xtask selection-rect` [e]/[g] both call.
pub fn filter_selection(model: &ac_inventory::InventoryModel, player: u32, id: u32) -> u32 {
    let resolved = model
        .get(id)
        .map(|n| (model.owned_by_player(id), n.position_state()));
    set_selected(id, player, resolved)
}

/// Whether an inbound event re-runs `SetSelected(selectedID)` (§6.9.6.1(a)):
/// a `ServerSaysMoveItem` for the selected id — the four answers
/// `messages-inbound.md` §3.8 routes to it (`0x0022` ServerSaysContainId,
/// `0x0023` WieldObject, `0x0024` RemoveObject, `0x019A` PutObjectIn3D) and the
/// descriptor route (`SetWeenieDesc`'s notify-flagged delta, `world/inventory.md`
/// §3.10 — item LG3, U64) — any quality change of the selected object, and
/// `PlayerDescReceived`. With nothing selected nothing re-runs. The App's hook
/// and `cargo xtask selection-rect` [g] both ask this body.
pub fn set_selected_reruns(ev: &crate::Event, selected: u32) -> bool {
    use ac_proto::answers::ItemAnswer as A;
    if selected == 0 {
        return false;
    }
    match ev {
        crate::Event::ItemAnswer { answer, .. } => match answer.as_ref() {
            A::ServerSaysContainId { item, .. } | A::WieldObject { item, .. } => *item == selected,
            A::RemoveObject { object } | A::PutObjectIn3D { object } => *object == selected,
            _ => false,
        },
        crate::Event::DescriptorMovedItem { object, .. } => object.0 == selected,
        // `VividTargetIndicator` registers its Int 134 handler on EVERY object
        // (`RegisterQualityHandler(0, Int, 134)`), and it answers with `SetSelected(selectedID)`
        // — the player's own PK change re-checks the selection too (`world/inventory.md`
        // §3.14.11 item 3, item PK1).
        crate::Event::QualityUpdate {
            stat: ac_object::enums::StatType::Int,
            property: 134,
            outcome: ac_object::ApplyOutcome::Applied,
            ..
        } => true,
        crate::Event::QualityUpdate { object, .. } => *object == Some(selected),
        crate::Event::PlayerDescription { .. } => true,
        _ => false,
    }
}

/// What one frame of the widget draws: either the four corner arrows around
/// the (clamped) target box, or the one off-screen pointer. Each entry is a
/// rect and the `VividIndicators` enum whose surface fills it, tinted by the
/// selection colour.
#[derive(Debug, Clone, PartialEq)]
pub enum Indicator {
    /// `ObjectOnscreen_OSS` — the box, plus its four corner-anchored arrows.
    /// The box itself draws nothing; it is carried because it IS the
    /// "animation" (§6.9.4), and a test that only looked at the arrows could
    /// not tell a moving box from a moving arrow.
    OnScreen {
        boxed: Rect,
        arrows: [(Rect, u32); 4],
    },
    /// `ObjectOffscreen` — one 24×24 pointer parked on the viewport edge.
    OffScreen { rect: Rect, indicator: u32 },
}

/// Where the target is this frame, as the widget sees it — `OnDraw`'s two live
/// `ObjectSelectStatus` arms (`ObjectOnscreen_OSS` 1 and `ObjectOffscreen_OSS`
/// 2; on `Invalid_OSS` 0 and `ObjectNotFound_OSS` 3 it touches neither element,
/// which is this whole value being `None` at the call site).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum TargetOnScreen {
    /// §6.9.6's rectangle: `x`/`y` are its `left`/`top` and `w`/`h` are
    /// `right − left` / `bottom − top`, straight off the two projected corners.
    /// Nothing clamps, floors, squares or re-orders it, so it may be **inverted**
    /// near the view plane — which is what [`on_draw`]'s step-1 guard is for.
    Rect(Rect),
    /// The target is not in the view: §6.9.6's bearing, degrees clockwise from
    /// straight up.
    Bearing(f32),
}

/// §6.9.4's eight bearing sectors: the boundaries are
/// 23 / 68 / 113 / 158 / 203 / 248 / 293 / 338 degrees, and **anything
/// outside that ring is `Offscreen_N`** — which is the wrap-around sector
/// [338, 360) ∪ [0, 23), not an error case.
pub fn offscreen_indicator(bearing_deg: f32) -> u32 {
    let d = bearing_deg.rem_euclid(360.0);
    match d {
        d if d < 23.0 => indicators::OFFSCREEN_N,
        d if d < 68.0 => indicators::OFFSCREEN_NE,
        d if d < 113.0 => indicators::OFFSCREEN_E,
        d if d < 158.0 => indicators::OFFSCREEN_SE,
        d if d < 203.0 => indicators::OFFSCREEN_S,
        d if d < 248.0 => indicators::OFFSCREEN_SW,
        d if d < 293.0 => indicators::OFFSCREEN_W,
        d if d < 338.0 => indicators::OFFSCREEN_NW,
        _ => indicators::OFFSCREEN_N,
    }
}

/// §6.9.6's off-screen bearing, over the selection sphere's centre in **viewer
/// space** — AC's convention, `x` right, `y` forward, `z` up:
///
/// > `bearing = fmod(450 − atan2(t, v.x) · (180/π), 360)`, with
/// > `t = v.z` when `v.y > 0` and `t = 0` when `v.y <= 0`
///
/// degrees, 0 = straight up the screen, increasing clockwise — the same
/// expression, and so the same convention, as `Frame::get_heading`
/// (`super::compass::heading_degrees`). A vector `normalize_check_small`
/// reports as too small gives **0**. The `v.y <= 0` arm collapses everything at
/// or behind the view plane to exactly right (90°) or left (270°), which is why
/// a target directly behind you parks on one side rather than sliding.
///
/// This is not a screen-space angle: it never sees the projection, so a
/// non-square viewport does not skew it.
pub fn offscreen_bearing(v: [f32; 3]) -> f32 {
    // `AC1Legacy::Vector3::normalize_check_small` — a zero-ish vector has no
    // bearing at all.
    if v[0] * v[0] + v[1] * v[1] + v[2] * v[2] < 1e-12 {
        return 0.0;
    }
    let t = if v[1] > 0.0 { v[2] } else { 0.0 };
    (450.0 - t.atan2(v[0]).to_degrees()).rem_euclid(360.0)
}

/// `OnDraw` — the whole of the widget's geometry, for one frame.
///
/// On screen: the container is moved to `(rect.left − cw, rect.top − ch)` and
/// resized to `(R − X) + cw` × `(B − Y) + ch`, so the box is the target's
/// rectangle **inflated by one corner icon on every side** and the four 12×12
/// arrows sit just outside the target. Unclamped that is
/// `(rect w + 2·cw) × (rect h + 2·ch)`, which floors at **24 × 24** as the
/// projected target shrinks toward a point — the whole of the indicator's
/// minimum size, and there is no separate floor constant. Off screen: the
/// bearing picks one of the eight pointers and parks it on the viewport edge,
/// [`MIN_DIST`] in.
pub fn on_draw(viewport: Rect, target: TargetOnScreen) -> Indicator {
    match target {
        TargetOnScreen::Rect(r) => {
            let (cw, ch) = (CORNER_SIZE, CORNER_SIZE);
            let m = ONSCREEN_MARGIN;
            // §6.9.4's own names. `VW`/`VH` are the render device's viewport;
            // this client's 3D view can be inset in the window, so each literal
            // bound is taken against the viewport's own edges.
            let (vx, vy) = (viewport.x, viewport.y);
            let (vw, vh) = (viewport.w, viewport.h);
            let mut x = r.x - cw;
            let mut y = r.y - ch;
            let mut right = r.x + r.w;
            let mut bottom = r.y + r.h;
            // 1 — the degenerate guard. The two corners are projected
            // independently, so near the view plane the rectangle can INVERT;
            // this is what catches that.
            if x > right {
                x = right - 1;
            }
            if y > bottom {
                y = bottom - 1;
            }
            // 2
            x = x.max(vx + m);
            y = y.max(vy + m);
            right = right.max(vx + cw + m);
            bottom = bottom.max(vy + ch + m);
            // 3
            x = x.min(vx + vw - 2 * cw - m);
            y = y.min(vy + vh - 2 * ch - m);
            // 4
            right = right.min(vx + vw - cw - m);
            bottom = bottom.min(vy + vh - ch - m);
            // `ResizeTo` takes INCLUSIVE extents (`UIRegion::m_box` is
            // inclusive, §6.9.5), which is the pixel span this `Rect` carries.
            let boxed = Rect {
                x,
                y,
                w: (right - x) + cw,
                h: (bottom - y) + ch,
            };
            let corner = |cx: i32, cy: i32, e: u32| {
                (
                    Rect {
                        x: cx,
                        y: cy,
                        w: CORNER_SIZE,
                        h: CORNER_SIZE,
                    },
                    e,
                )
            };
            // The four children are CORNER-ANCHORED inside the box: the authored
            // 100×100 seats them at (0,0)/(88,0)/(0,88)/(88,88), and 88 = 100 −
            // 12 follows the box at any size.
            let (rx, by) = (
                boxed.x + boxed.w - CORNER_SIZE,
                boxed.y + boxed.h - CORNER_SIZE,
            );
            Indicator::OnScreen {
                boxed,
                arrows: [
                    corner(boxed.x, boxed.y, indicators::ONSCREEN_NW),
                    corner(rx, boxed.y, indicators::ONSCREEN_NE),
                    corner(boxed.x, by, indicators::ONSCREEN_SW),
                    corner(rx, by, indicators::ONSCREEN_SE),
                ],
            }
        }
        TargetOnScreen::Bearing(deg) => Indicator::OffScreen {
            rect: park_on_edge(viewport, deg),
            indicator: offscreen_indicator(deg),
        },
    }
}

/// §6.9.4's off-screen parking table, reproduced arithmetic-for-arithmetic.
///
/// The eight rows tile `[0, 360)` on the **45° octants** — different boundaries
/// from [`offscreen_indicator`]'s 23/68/… ones, which is retail's own split and
/// not a transcription slip — and every middle row's upper bound is inclusive,
/// so no bearing falls through.
///
/// **Note the axis mix, and reproduce the arithmetic rather than the intent**:
/// the top/bottom rows scale the tangent by `VH/2` and the left/right rows by
/// `VW/2`, which is the wrong half-extent for a true ray/rectangle intersection
/// on a non-square viewport. The `Clamp` is therefore load-bearing rather than
/// defensive, and at 2560×1440 a bearing near 45° really does slide along the
/// top edge into the corner instead of crossing where the geometry says.
/// [CORRECTED by A·R53 — A36 implemented the ray/rect intersection that §6.9.4
/// described the *intent* of, marked `[DERIVED]`; the tables are now specced.]
fn park_on_edge(viewport: Rect, bearing_deg: f32) -> Rect {
    let (w, h) = (POINTER_SIZE as f32, POINTER_SIZE as f32);
    let (vw, vh) = (viewport.w as f32, viewport.h as f32);
    let md = MIN_DIST as f32;
    let b = bearing_deg.rem_euclid(360.0);
    let tan = |d: f32| d.to_radians().tan();
    let (x, y) = if b <= 45.0 {
        (vw / 2.0 + (vh / 2.0) * tan(b) - w / 2.0, md)
    } else if b <= 90.0 {
        (vw - md - w, vh / 2.0 - (vw / 2.0) * tan(90.0 - b) - h / 2.0)
    } else if b <= 135.0 {
        (vw - md - w, vh / 2.0 + (vw / 2.0) * tan(b - 90.0) - h / 2.0)
    } else if b <= 180.0 {
        (
            vw / 2.0 + (vh / 2.0) * tan(180.0 - b) - w / 2.0,
            vh - md - h,
        )
    } else if b <= 225.0 {
        (
            vw / 2.0 - (vh / 2.0) * tan(b - 180.0) - w / 2.0,
            vh - md - h,
        )
    } else if b <= 270.0 {
        (md, vh / 2.0 + (vw / 2.0) * tan(270.0 - b) - h / 2.0)
    } else if b <= 315.0 {
        (md, vh / 2.0 - (vw / 2.0) * tan(b - 270.0) - h / 2.0)
    } else {
        (vw / 2.0 - (vh / 2.0) * tan(360.0 - b) - w / 2.0, md)
    };
    // `y` is clamped first, then `x` — independent, but the order is the body's.
    let y = y.clamp(md, (vh - md - h).max(md)).trunc() as i32;
    let x = x.clamp(md, (vw - md - w).max(md)).trunc() as i32;
    Rect {
        x: viewport.x + x,
        y: viewport.y + y,
        w: POINTER_SIZE,
        h: POINTER_SIZE,
    }
}

// -------------------------------------------------------------------------------------
// §6.9.6 — `SmartBox::GetObjectBoundingBox`, the rectangle `OnDraw` is handed
// -------------------------------------------------------------------------------------

/// §6.9.6 step 3's sphere as `CSetup::selection_sphere` stores it — **unscaled**
/// (`dat/setup.md`). [`bounding_box`] applies the part array's scale.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SelectionSphere {
    pub centre: [f32; 3],
    pub radius: f32,
}

impl SelectionSphere {
    /// What `GetSelectionSphere` substitutes when the target has no part
    /// array or no setup: centre `(0, 0, 0.1)`, radius `0.1` — a 0.2-unit ball
    /// at the object's own origin.
    pub const NO_SETUP: SelectionSphere = SelectionSphere {
        centre: [0.0, 0.0, 0.1],
        radius: 0.1,
    };
}

/// What `GetObjectBoundingBox` reads, named by the spec's own stages. Every
/// coordinate is a `Position` (`render/camera.md` §3.13, A·R115): the viewer
/// is `Render::viewer_pos` — the frame's DRAWN camera, the one the world pass
/// pushed every object against (`worldframe::FramePlan::viewer`) — and the
/// target is `obj->m_position`, block-local to its own cell. No absolute is
/// formed anywhere here.
#[derive(Debug, Clone, Copy)]
pub struct BoundingBoxInputs<'a> {
    /// `Render::viewer_pos`: the cell the render space is anchored to and the
    /// camera's frame in it. Its rotation rows are `Render::Xaxis` / `Zaxis`.
    pub viewer: &'a Position,
    /// The frame's world-to-view × view-to-clip — the matrix the world pass
    /// drew with, in the viewer's block space.
    pub view_proj: Mat4,
    /// The render device's viewport (`VW`/`VH`, offset in the window).
    pub viewport: Rect,
    /// `obj->m_position`, cell and frame.
    pub target: &'a Position,
    /// `CSetup::selection_sphere`, unscaled.
    pub sphere: SelectionSphere,
    /// The part array's scale. This client's object scale is one uniform
    /// factor, so step 3's componentwise centre scale and its `scale.z` radius
    /// scale coincide.
    pub scale: f32,
}

/// `GetObjectBoundingBox`'s answer: the two projected corners when both
/// projected (step 6, 1/128-px quantised, before step 7's `trunc`), and
/// `OnDraw`'s argument.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BoundingBox {
    /// Step 4's answer — `Render::viewconeCheck` over the default view.
    pub cone: ac_render::convert::ViewCone,
    /// `P0′` (upper-left) and `P1′` (lower-right) in viewport pixels, `None`
    /// on the off-screen arm.
    pub corners: Option<[(f32, f32); 2]>,
    /// The selection sphere's centre in the VIEWER's block — `positionPush`'s
    /// space, what the world pass drew the object at.
    pub centre: [f32; 3],
    pub target: TargetOnScreen,
}

/// §6.9.6 — **the rectangle is the projected SELECTION SPHERE**, in order:
///
/// 2. `Render::positionPush(3, obj->m_position)`: the object's frame is
///    related to the viewer's block by ONE `get_block_offset` and one add
///    (`camera.md` §3.13.2 — [`ac_render::space::object_offset`]), never a
///    global coordinate.
/// 3. `GetSelectionSphere`: the setup's sphere, centre scaled componentwise
///    by the part array's scale, radius by `scale.z`, in the object's frame.
/// 5. `Render::GetViewerBBox`: two points and only two —
///    `P0 = centre − r·X̂ + r·Ẑ`, `P1 = centre + r·X̂ − r·Ẑ`, with `X̂`/`Ẑ`
///    rows 0 and 2 of the VIEWER position's local→global rotation (the
///    camera's right and up; `Ŷ`, the forward, is not used) — the upper-left
///    and lower-right corner of a view-aligned square of side `2r`.
/// 6. Each corner through `xformPointInternal` independently: object ×
///    world-to-view × view-to-clip, `w < F_EPSILON` → the off-screen arm,
///    viewport pixels quantised to 1/128 px.
/// 7. `rect = trunc(P0′), trunc(P1′)`; nothing clamps, floors, squares or
///    re-orders it — an inversion near the view plane is §6.9.4's step-1
///    guard's to catch, in [`on_draw`].
///
/// **Otherwise the bearing**: `Position::localtolocal` puts the sphere centre
/// in viewer space and [`offscreen_bearing`] runs over it.
///
/// **Step 4, `Render::viewconeCheck(sphere)` (A·R172, item SI1b):** five
/// planes — the viewer's near plane and the four edges of the viewport,
/// which step 2's `set_default_view()` republishes on every call (the portal
/// walk's silhouette discarded; no far plane) — `OUTSIDE` / `PARTIALLY_INSIDE`
/// / `ENTIRELY_INSIDE` over the sphere's centre in the viewer's LANDBLOCK
/// frame ([`ac_render::convert::default_view_planes`],
/// [`ac_render::convert::viewcone_check`]). `OUTSIDE` skips straight to the
/// off-screen arm; the on-screen arm is bounded to 1..2, and §6.9.4's 8-px
/// clamp then holds a straddling target's pips on the edge. Nothing on this
/// path is read past the spec.
pub fn bounding_box(i: &BoundingBoxInputs<'_>) -> BoundingBox {
    // 2 — positionPush(3, obj->m_position): the object's origin in the
    // viewer's block, delta-then-add.
    let off = Vec3::from(ac_render::space::object_offset(
        i.viewer.objcell.raw(),
        i.target.objcell.raw(),
        i.target.frame.origin.to_array(),
    ));
    // 3 — the sphere in the object's frame, scaled, then through the object's
    // rotation into the pushed frame's axes (the viewer's block axes).
    let c_local = Vec3::from(i.sphere.centre) * i.scale;
    let r = i.sphere.radius * i.scale;
    let centre = off + i.target.frame.local_to_global_vec(c_local);
    let vp = i.viewport;
    // 4 — viewconeCheck over set_default_view's five planes. The tested point
    // is `Render::viewer_pos.localtoglobal(FrameCurrent->position, c)` — the
    // centre in the viewer's landblock frame, which `centre` already is — and
    // `Render::object_scale` is 1.0 here (step 2).
    let planes = ac_render::convert::default_view_planes(
        i.viewer.frame.forward(),
        i.viewer.frame.origin,
        vp.w as f32,
        vp.h as f32,
        i.view_proj,
    );
    let cone = ac_render::convert::viewcone_check(&planes, centre, r);
    // 5 — Render::Xaxis / Zaxis: the viewer frame's local X and Z in world.
    let x_axis = i.viewer.frame.local_to_global_vec(Vec3::X);
    let z_axis = i.viewer.frame.local_to_global_vec(Vec3::Z);
    let p0 = centre - x_axis * r + z_axis * r;
    let p1 = centre + x_axis * r - z_axis * r;
    // 6 — each corner independently.
    let project = |p: Vec3| -> Option<(f32, f32)> {
        let clip = i.view_proj * p.extend(1.0);
        if clip.w < F_EPSILON {
            return None;
        }
        let ndc = clip.truncate() / clip.w;
        let sx = vp.x as f32 + (ndc.x * 0.5 + 0.5) * vp.w as f32;
        let sy = vp.y as f32 + (1.0 - (ndc.y * 0.5 + 0.5)) * vp.h as f32;
        let q128 = |v: f32| (v * 128.0).trunc() / 128.0;
        Some((q128(sx), q128(sy)))
    };
    // The "otherwise" arm: the centre in VIEWER space through
    // `Position::localtolocal` — from the target's own block, one
    // `get_block_offset`, then `globaltolocal` through the viewer's frame.
    let bearing = || {
        let centre_in_target_block =
            i.target.frame.origin + i.target.frame.local_to_global_vec(c_local);
        let v = i
            .viewer
            .localtolocal(i.target.objcell.raw(), centre_in_target_block);
        TargetOnScreen::Bearing(offscreen_bearing(v.to_array()))
    };
    // `OUTSIDE` skips straight to the off-screen arm (step 4).
    if cone == ac_render::convert::ViewCone::Outside {
        return BoundingBox {
            cone,
            corners: None,
            centre: centre.to_array(),
            target: bearing(),
        };
    }
    let (Some(a), Some(b)) = (project(p0), project(p1)) else {
        return BoundingBox {
            cone,
            corners: None,
            centre: centre.to_array(),
            target: bearing(),
        };
    };
    // 7 — trunc, and nothing else.
    let (left, top) = (a.0.trunc() as i32, a.1.trunc() as i32);
    let (right, bottom) = (b.0.trunc() as i32, b.1.trunc() as i32);
    BoundingBox {
        cone,
        corners: Some([a, b]),
        centre: centre.to_array(),
        target: TargetOnScreen::Rect(Rect {
            x: left,
            y: top,
            w: right - left,
            h: bottom - top,
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ac_types::position::get_block_offset;
    use ac_types::LandcellId;

    /// §6.9.6 step 4 (A·R172): the cone test is the viewport frustum, and a
    /// projected-rectangle test is NOT a stand-in for it — the rectangle's
    /// near corner leaves the viewport `r·(1 − cos α)` of signed distance
    /// before the sphere leaves the side plane. The spec's own number: at
    /// 2560×1440 and the 67.5° default FOV, a 0.6 m selection sphere 10 m
    /// out stays on the pips for ~33 cm (~36 px) of further lateral travel.
    /// And the two invariants: a sphere ENTIRELY inside all five planes
    /// projects both corners inside the viewport; a sphere OUTSIDE one side
    /// plane yields the pointer whatever the corners would project to.
    #[test]
    fn the_cone_test_keeps_the_pips_a_band_longer_than_the_rect_test() {
        use ac_render::convert::ViewCone;
        let (w, h) = (2560.0_f32, 1440.0_f32);
        let eye = Vec3::new(90.0, 184.0, 97.0);
        let viewer = Position::new(
            LandcellId(0xA9B3_0020),
            ac_types::frame::Frame::from_origin(eye),
        );
        let view_proj = ac_render::convert::view_to_clip(1.178_129_4, w / h, 1000.0)
            * ac_render::convert::view_from_world(&ac_dat::setup::Frame {
                origin: eye.to_array(),
                quat: [1.0, 0.0, 0.0, 0.0],
            });
        let viewport = Rect {
            x: 0,
            y: 0,
            w: w as i32,
            h: h as i32,
        };
        let sphere = SelectionSphere {
            centre: [0.0; 3],
            radius: 0.6,
        };
        let at = |lateral: f32| {
            let t = Position::new(
                LandcellId(0xA9B3_0020),
                ac_types::frame::Frame::from_origin(eye + Vec3::new(lateral, 10.0, 0.0)),
            );
            bounding_box(&BoundingBoxInputs {
                viewer: &viewer,
                view_proj,
                viewport,
                target: &t,
                sphere,
                scale: 1.0,
            })
        };
        // The pre-SI1b substitution, off the corners: the rect wholly outside
        // the viewport.
        let rect_outside = |b: &BoundingBox| match b.corners {
            Some([a, c]) => a.0.trunc() as i32 >= viewport.w || c.0.trunc() as i32 <= 0,
            None => true,
        };
        let mut first_rect_out = None;
        let mut first_cone_out = None;
        let mut x = 11.0;
        while x < 14.0 {
            let b = at(x);
            if first_rect_out.is_none() && rect_outside(&b) {
                first_rect_out = Some(x);
            }
            if first_cone_out.is_none() && b.cone == ViewCone::Outside {
                first_cone_out = Some(x);
            }
            x += 0.001;
        }
        let (r_out, c_out) = (first_rect_out.unwrap(), first_cone_out.unwrap());
        let band = c_out - r_out;
        // α = the horizontal half-field: tan α = tan(67.5°/2) · (16/9).
        let alpha = ((1.178_129_4_f32 / 2.0).tan() * (w / h)).atan();
        let expected = 0.6 * (1.0 - alpha.cos()) / alpha.cos();
        assert!(
            (band - expected).abs() < 0.01 && (band - 0.33).abs() < 0.02,
            "the band is r·(1 − cos α)/cos α = {expected:.3} m (~33 cm): rect out at {r_out:.3}, cone out at {c_out:.3}, band {band:.3}"
        );
        let px_per_m = (w / 2.0) / (10.0 * alpha.tan());
        let px = band * px_per_m;
        assert!((px - 36.0).abs() < 2.0, "~36 px, got {px:.1}");
        // Invariant 1: ENTIRELY_INSIDE ⇒ both corners inside the viewport.
        for lat in [0.0, 3.0, 6.0, 9.0, 10.5] {
            let b = at(lat);
            assert_eq!(b.cone, ViewCone::EntirelyInside, "{lat}: {b:?}");
            let [a, c] = b.corners.expect("projected");
            assert!(
                a.0 >= 0.0 && c.0 <= w && a.1 >= 0.0 && c.1 <= h,
                "{lat}: {b:?}"
            );
            assert!(matches!(b.target, TargetOnScreen::Rect(_)));
        }
        // Invariant 2: OUTSIDE a side plane ⇒ the pointer, whatever the
        // corners project to (they project fine — w > 0 — and are ignored).
        for lat in [c_out + 0.01, c_out + 1.0, c_out + 20.0] {
            let b = at(lat);
            assert_eq!(b.cone, ViewCone::Outside, "{lat}: {b:?}");
            assert!(
                matches!(b.target, TargetOnScreen::Bearing(_)),
                "{lat}: {b:?}"
            );
        }
        // Between the two thresholds: PARTIALLY_INSIDE, the on-screen arm — the
        // pips, which §6.9.4's clamp then holds on the edge.
        let b = at((r_out + c_out) / 2.0);
        assert_eq!(b.cone, ViewCone::PartiallyInside, "{b:?}");
        assert!(matches!(b.target, TargetOnScreen::Rect(_)), "{b:?}");
    }

    /// §6.9.6 as a `Position` end to end (`camera.md` §3.13): a target one
    /// landblock NORTH of the viewer projects to the same corners whether it
    /// is named in its own block or re-based into the viewer's by one
    /// `get_block_offset` — and the pre-SI1 reading (its block-local origin
    /// taken as if in the viewer's block) is a different answer. No DATs: a
    /// synthetic sphere and a synthetic lens.
    #[test]
    fn the_rectangle_is_the_same_position_in_either_block() {
        let viewer = Position::new(
            LandcellId(0xA9B3_0020),
            ac_types::frame::Frame::from_origin(Vec3::new(90.0, 184.0, 97.0)),
        );
        let target_own = Position::new(
            LandcellId(0xA9B4_0019),
            ac_types::frame::Frame::from_origin(Vec3::new(83.0, 14.0, 94.0)),
        );
        let d = get_block_offset(viewer.objcell.raw(), target_own.objcell.raw());
        assert_eq!(d, Vec3::new(0.0, 192.0, 0.0));
        let target_rebased = Position::new(
            LandcellId(viewer.objcell.raw()),
            ac_types::frame::Frame::from_origin(Vec3::new(83.0, 14.0, 94.0) + d),
        );
        let mixed = Position::new(LandcellId(viewer.objcell.raw()), target_own.frame);
        // A lens facing north (+Y) from the viewer: view = look along +Y, up +Z.
        let view = Mat4::look_to_rh(Vec3::new(90.0, 184.0, 97.0), Vec3::Y, Vec3::Z);
        let proj = Mat4::perspective_rh(1.0, 16.0 / 9.0, 0.1, 1000.0);
        let viewport = Rect {
            x: 0,
            y: 0,
            w: 1600,
            h: 900,
        };
        let sphere = SelectionSphere {
            centre: [0.0, 0.0, 0.9],
            radius: 0.9,
        };
        let at = |t: &Position| {
            bounding_box(&BoundingBoxInputs {
                viewer: &viewer,
                view_proj: proj * view,
                viewport,
                target: t,
                sphere,
                scale: 1.0,
            })
        };
        let own = at(&target_own);
        assert!(
            matches!(own.target, TargetOnScreen::Rect(_)),
            "the target 30 m ahead is on screen: {own:?}"
        );
        assert_eq!(
            own,
            at(&target_rebased),
            "the zero arm and the integer arm agree to the bit"
        );
        assert_ne!(
            own,
            at(&mixed),
            "the mixed-space reading is a different answer"
        );
        // The rect is a square about the sphere: right − left == bottom − top
        // within a pixel of truncation, and centred near the screen's middle.
        if let TargetOnScreen::Rect(r) = own.target {
            assert!((r.w - r.h).abs() <= 1, "view-aligned square: {r:?}");
            assert!((r.x + r.w / 2 - 800).abs() < 400, "{r:?}");
        }
    }

    const VP: Rect = Rect {
        x: 0,
        y: 0,
        w: 2560,
        h: 1440,
    };

    /// `SetSelected`'s three refusals, OR-ed (§6.9.6.1(a)): the player, owned,
    /// IN_CONTAINER.
    #[test]
    fn set_selected_refuses_self_owned_and_contained() {
        use ac_inventory::PositionState as P;
        assert_eq!(
            set_selected(9, 1, Some((false, P::Wielded))),
            9,
            "a stranger's wielded item"
        );
        assert_eq!(
            set_selected(9, 1, Some((false, P::In3dView))),
            9,
            "free-standing"
        );
        assert_eq!(set_selected(9, 1, None), 9, "unresolved keeps its id");
        assert_eq!(set_selected(1, 1, None), 0, "never the player itself");
        assert_eq!(set_selected(9, 1, Some((true, P::Wielded))), 0, "owned");
        assert_eq!(
            set_selected(9, 1, Some((true, P::InContainer))),
            0,
            "owned AND contained"
        );
        assert_eq!(
            set_selected(9, 1, Some((false, P::InContainer))),
            0,
            "in anyone's container"
        );
        assert_eq!(set_selected(0, 1, None), 0, "nothing selected");
    }

    /// The eight sectors, on both sides of every boundary, plus the wrap:
    /// anything outside the ring is `Offscreen_N`.
    #[test]
    fn the_bearing_table() {
        use indicators::*;
        for (deg, want) in [
            (0.0, OFFSCREEN_N),
            (22.9, OFFSCREEN_N),
            (23.0, OFFSCREEN_NE),
            (67.9, OFFSCREEN_NE),
            (68.0, OFFSCREEN_E),
            (112.9, OFFSCREEN_E),
            (113.0, OFFSCREEN_SE),
            (157.9, OFFSCREEN_SE),
            (158.0, OFFSCREEN_S),
            (202.9, OFFSCREEN_S),
            (203.0, OFFSCREEN_SW),
            (247.9, OFFSCREEN_SW),
            (248.0, OFFSCREEN_W),
            (292.9, OFFSCREEN_W),
            (293.0, OFFSCREEN_NW),
            (337.9, OFFSCREEN_NW),
            (338.0, OFFSCREEN_N),
            (359.9, OFFSCREEN_N),
        ] {
            assert_eq!(offscreen_indicator(deg), want, "bearing {deg}");
        }
        // A negative or over-wound bearing is the same sector.
        assert_eq!(offscreen_indicator(-10.0), OFFSCREEN_N);
        assert_eq!(offscreen_indicator(450.0), OFFSCREEN_E);
    }

    /// §6.9.6's bearing: 0 is up, 90 is right, over a VIEWER-SPACE vector
    /// (x right, y forward, z up) — and everything at or behind the view plane
    /// collapses to exactly 90° or 270°.
    #[test]
    fn the_offscreen_bearing() {
        let near = |a: f32, b: f32| ((a - b + 180.0).rem_euclid(360.0) - 180.0).abs() < 1e-3;
        // In front (v.y > 0), so `t = v.z`.
        assert!(near(offscreen_bearing([0.0, 1.0, 1.0]), 0.0), "straight up");
        assert!(
            near(offscreen_bearing([1.0, 1.0, 0.0]), 90.0),
            "to the right"
        );
        assert!(near(offscreen_bearing([0.0, 1.0, -1.0]), 180.0), "down");
        assert!(
            near(offscreen_bearing([-1.0, 1.0, 0.0]), 270.0),
            "to the left"
        );
        assert!(
            near(offscreen_bearing([1.0, 1.0, 1.0]), 45.0),
            "up and right"
        );
        // At or behind the view plane: `t = 0`, so the up component is
        // discarded and the answer is exactly right or exactly left.
        assert!(near(offscreen_bearing([1.0, -1.0, 9.0]), 90.0));
        assert!(near(offscreen_bearing([-1.0, 0.0, 9.0]), 270.0));
        // Too small to normalise — no bearing at all.
        assert_eq!(offscreen_bearing([0.0; 3]), 0.0);
    }

    /// The box is the rectangle INFLATED by one corner icon on every side, so
    /// the four arrows sit just OUTSIDE the target — not on its own edges.
    #[test]
    fn the_box_is_the_rect_inflated_by_one_corner() {
        let r = Rect {
            x: 500,
            y: 400,
            w: 100,
            h: 200,
        };
        let Indicator::OnScreen { boxed, arrows } = on_draw(VP, TargetOnScreen::Rect(r)) else {
            panic!("on screen");
        };
        assert_eq!(
            boxed,
            Rect {
                x: 500 - 12,
                y: 400 - 12,
                w: 100 + 24,
                h: 200 + 24,
            },
            "(w + 2·cw) × (h + 2·ch), origin pulled back by one corner"
        );
        // The NW arrow's bottom-right touches the target's top-left corner; the
        // SE arrow's top-left touches its bottom-right.
        assert_eq!((arrows[0].0.x + 12, arrows[0].0.y + 12), (r.x, r.y));
        assert_eq!(
            (arrows[3].0.x, arrows[3].0.y),
            (r.x + r.w, r.y + r.h),
            "the SE arrow starts where the target ends"
        );
        assert!(arrows.iter().all(|(a, _)| a.w == 12 && a.h == 12));
    }

    /// **The minimum size.** A target that has shrunk to a point still draws a
    /// 24 × 24 box with its four arrows meeting corner to corner — A1 board
    /// defect 57. There is no floor constant; the inflation IS the floor.
    #[test]
    fn the_box_floors_at_two_corner_icons() {
        for (w, h) in [(0, 0), (1, 1), (3, 2)] {
            let Indicator::OnScreen { boxed, arrows } = on_draw(
                VP,
                TargetOnScreen::Rect(Rect {
                    x: 1280,
                    y: 720,
                    w,
                    h,
                }),
            ) else {
                panic!("on screen");
            };
            assert_eq!(
                (boxed.w, boxed.h),
                (w + 24, h + 24),
                "a {w}×{h} target still gets 2·cw × 2·ch of chrome"
            );
            assert!(boxed.w >= 24 && boxed.h >= 24, "floored at 24×24");
            assert!(arrows.iter().all(|(a, _)| a.w == 12 && a.h == 12));
        }
    }

    /// Step 1's degenerate guard: the two corners are projected independently,
    /// so near the view plane the rectangle can come in INVERTED. Nothing
    /// upstream re-orders it, so `on_draw` has to survive it.
    #[test]
    fn an_inverted_rectangle_does_not_explode() {
        let Indicator::OnScreen { boxed, .. } = on_draw(
            VP,
            TargetOnScreen::Rect(Rect {
                x: 900,
                y: 800,
                w: -400,
                h: -300,
            }),
        ) else {
            panic!("on screen");
        };
        assert!(boxed.w >= 0 && boxed.h >= 0, "{boxed:?}");
    }

    /// The on-screen clamp — eight integer literal `8`s, NOT `min_dist`. A
    /// target sliding off the left edge keeps all four arrows on screen, that
    /// margin in, until it has fully left the view.
    #[test]
    fn the_clamp_keeps_all_four_pips_visible() {
        let r = Rect {
            x: -400,
            y: 300,
            w: 500,
            h: 200,
        };
        let Indicator::OnScreen { boxed, arrows } = on_draw(VP, TargetOnScreen::Rect(r)) else {
            panic!("on screen");
        };
        assert_eq!(boxed.x, ONSCREEN_MARGIN, "clamped to the margin, not to 0");
        for (rect, _) in arrows {
            assert!(
                rect.x >= ONSCREEN_MARGIN,
                "every arrow is inside the viewport"
            );
            assert!(rect.x + rect.w <= VP.w - ONSCREEN_MARGIN);
            assert!(rect.y >= ONSCREEN_MARGIN && rect.y + rect.h <= VP.h - ONSCREEN_MARGIN);
        }
        // …and a target off the RIGHT edge is held by steps 3 and 4.
        let Indicator::OnScreen { boxed, .. } = on_draw(
            VP,
            TargetOnScreen::Rect(Rect {
                x: 2500,
                y: 300,
                w: 500,
                h: 200,
            }),
        ) else {
            panic!("on screen");
        };
        assert!(
            boxed.x + boxed.w <= VP.w - ONSCREEN_MARGIN,
            "{boxed:?} stays inside the right margin"
        );
    }

    /// Off screen: the pointer parks on the edge the bearing leaves by, the
    /// margin in, and takes the sector's own image.
    #[test]
    fn the_pointer_parks_on_the_edge() {
        let Indicator::OffScreen { rect, indicator } = on_draw(VP, TargetOnScreen::Bearing(90.0))
        else {
            panic!("off screen");
        };
        assert_eq!(indicator, indicators::OFFSCREEN_E);
        assert_eq!(rect.x + rect.w, VP.w - MIN_DIST, "on the right edge");
        assert_eq!(rect.y, 720 - POINTER_SIZE / 2);
        let Indicator::OffScreen { rect, indicator } = on_draw(VP, TargetOnScreen::Bearing(180.0))
        else {
            panic!("off screen");
        };
        assert_eq!(indicator, indicators::OFFSCREEN_S);
        assert_eq!(rect.y + rect.h, VP.h - MIN_DIST, "on the bottom edge");
        // A diagonal bearing leaves by the nearer edge — on a 16:9 viewport
        // 45° leaves by the TOP, not the corner.
        let Indicator::OffScreen { rect, indicator } = on_draw(VP, TargetOnScreen::Bearing(45.0))
        else {
            panic!("off screen");
        };
        assert_eq!(indicator, indicators::OFFSCREEN_NE);
        assert_eq!(rect.y, MIN_DIST);
    }
}

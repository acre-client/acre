//! `portals.md` §5.6–§5.8, over a hand-built two-room scene whose expected
//! screen rect can be worked out on paper.
//!
//! The scene: the camera stands at the world origin looking **north** (+Y),
//! 90° vertical FOV, square aspect, a 100 × 100 viewport. A doorway 5 m north
//! is a 2 × 2 m square in the plane `y = 5`, spanning `x ∈ [-1, 1]` and
//! `z ∈ [-1, 1]`. At 90° the projection is `ndc = view.xy / view.z`, so the
//! hole covers `ndc ∈ [-0.2, 0.2]` in both axes and therefore pixels
//! `[40, 60]²`. Every rect assertion below is that arithmetic, not a captured
//! number.

use super::*;

const A: u32 = 0x0102_0100;
const B: u32 = 0x0102_0101;
const C: u32 = 0x0102_0102;

const W: f32 = 100.0;
const H: f32 = 100.0;

/// World→clip for a camera at `eye` looking north, 90° vertical, square: the
/// composition `perspective_lh(π/2, 1, 0.1, 1000) · swap_yz · translate(-eye)`
/// written out in glam's column-major order, so this test needs no glam.
/// The eye as `Render::viewer_pos`: every test cell shares one block, so the
/// origin is that block's and the deltas are all zero.
fn vp(eye: [f32; 3]) -> Viewpoint {
    Viewpoint {
        cell: A,
        origin: eye,
    }
}

fn look_north(eye: [f32; 3]) -> [f32; 16] {
    let (zn, zf) = (0.1f32, 1000.0f32);
    // ys = 1/tan(45°) = 1; xs = ys/aspect = 1.
    let (xs, ys) = (1.0f32, 1.0f32);
    let a = zf / (zf - zn);
    let b = -zn * zf / (zf - zn);
    // rows: x' = xs·(px−ex); y' = ys·(pz−ez); z' = a·(py−ey)+b; w = py−ey.
    let rows: [[f32; 4]; 4] = [
        [xs, 0.0, 0.0, -xs * eye[0]],
        [0.0, 0.0, ys, -ys * eye[2]],
        [0.0, a, 0.0, -a * eye[1] + b],
        [0.0, 1.0, 0.0, -eye[1]],
    ];
    let mut m = [0.0f32; 16];
    for (c, col) in m.chunks_mut(4).enumerate() {
        for (r, out) in col.iter_mut().enumerate() {
            *out = rows[r][c];
        }
    }
    m
}

/// A 2 × 2 m square hole in the plane `y = plane_y`, wound so Newell's normal
/// is +Y — i.e. a camera south of it is on the **negative** side.
fn doorway(plane_y: f32, x_centre: f32) -> (Vec<[f32; 3]>, [f32; 3], f32) {
    let verts = vec![
        [x_centre - 1.0, plane_y, -1.0],
        [x_centre - 1.0, plane_y, 1.0],
        [x_centre + 1.0, plane_y, 1.0],
        [x_centre + 1.0, plane_y, -1.0],
    ];
    (verts, [0.0, 1.0, 0.0], -plane_y)
}

fn portal(
    other: u32,
    other_portal: i16,
    exact: bool,
    side_negative: bool,
    plane_y: f32,
    xc: f32,
) -> PortalGeom {
    let (verts, normal, d) = doorway(plane_y, xc);
    PortalGeom {
        cell: A,
        other_cell_id: other,
        other_portal_id: other_portal,
        exact_match: exact,
        side_negative,
        verts,
        normal,
        d,
    }
}

/// The two-room scene: A holds one doorway to B; B holds the matching one back.
fn two_rooms() -> (Vec<PortalGeom>, Vec<PortalGeom>) {
    // From A (south of the plane) the viewer is on the NEGATIVE side, so the
    // stored `portal_side` must be NEGATIVE for `inflag` to come out 0.
    let a = vec![portal(B, 0, true, true, 5.0, 0.0)];
    // From B (north of it) the viewer is on the POSITIVE side.
    let b = vec![portal(A, 0, true, false, 5.0, 0.0)];
    (a, b)
}

/// A macro rather than a function so the borrows outlive the call: a
/// `PortalScene` borrows its portal lists, and a slice of references built at
/// the call site would die at the end of the statement.
macro_rules! scene {
    ($(($id:expr, $p:expr)),* $(,)?) => {{
        let mut s = PortalScene::new();
        $( s.insert($id, $p.as_slice()); )*
        s
    }};
}

fn rect_near(got: Rect, want: [f32; 4]) {
    for (g, w) in [got.x0, got.y0, got.x1, got.y1].iter().zip(want) {
        assert!(
            (g - w).abs() < 0.5,
            "rect {got:?} is not ~{want:?} (component {g} vs {w})"
        );
    }
}

/// §5.6: the walk reaches the neighbour through the doorway, and the region it
/// gives it is the doorway's own screen rect — not the whole viewport.
#[test]
fn the_neighbour_is_reached_only_through_the_portals_screen_rect() {
    let (pa, pb) = two_rooms();
    let s = scene![(A, &pa), (B, &pb)];
    let dl = construct_view(
        &s,
        A,
        vp([0.0, 0.0, 0.0]),
        &look_north([0.0, 0.0, 0.0]),
        (W, H),
    );

    assert!(!dl.truncated);
    let ids: Vec<u32> = dl.cell_ids().collect();
    // `DrawCells` reads the list farthest first, so the room next door comes
    // before the room you are standing in.
    assert_eq!(ids, vec![B, A], "draw order is farthest first");

    let here = dl.cells.iter().find(|c| c.cell == A).expect("A drawn");
    rect_near(here.rect, [0.0, 0.0, W, H]);
    let there = dl.cells.iter().find(|c| c.cell == B).expect("B drawn");
    rect_near(there.rect, [40.0, 40.0, 60.0, 60.0]);
    assert_eq!(
        there.regions.len(),
        1,
        "one view, reached through one portal"
    );
}

/// The doorway STAMP's clip rect a caller takes from that rect, rounded
/// outward and clamped (item PV1: the stamp's alone — the cell draws whole).
#[test]
fn the_scissor_is_the_rect_rounded_outward() {
    let (pa, pb) = two_rooms();
    let s = scene![(A, &pa), (B, &pb)];
    let dl = construct_view(
        &s,
        A,
        vp([0.0, 0.0, 0.0]),
        &look_north([0.0, 0.0, 0.0]),
        (W, H),
    );
    let there = dl.cells.iter().find(|c| c.cell == B).expect("B drawn");
    let (x, y, w, h) = there.rect.scissor(100, 100).expect("a scissor");
    // 40 exactly on the near edges; the far edges land a float hair past 60 and
    // `ceil` takes them to 61, which is the outward rounding doing its job —
    // the stamp may over-stamp by a pixel and must never miss one.
    assert_eq!((x, y), (40, 40));
    assert!(
        (20..=21).contains(&w) && (20..=21).contains(&h),
        "20 or 21 px, never 19: got {w}x{h}"
    );
    // The cell you stand in still gets the whole viewport.
    let here = dl.cells.iter().find(|c| c.cell == A).expect("A drawn");
    assert_eq!(here.rect.scissor(100, 100), Some((0, 0, 100, 100)));
}

/// §5.6's `inflag`: a viewer on the WRONG side of a portal does not look
/// through it. This is the defect the item was filed for — the wall slab of the
/// room next door was drawn because nothing asked this question.
#[test]
fn a_portal_facing_away_is_not_looked_through() {
    let (pa, pb) = two_rooms();
    let s = scene![(A, &pa), (B, &pb)];
    // North of the doorway plane: the viewer is now on the POSITIVE side, which
    // differs from A's portal's stored NEGATIVE — inflag = 1.
    let eye = [0.0, 10.0, 0.0];
    let dl = construct_view(&s, A, vp(eye), &look_north(eye), (W, H));
    assert_eq!(dl.cell_ids().collect::<Vec<_>>(), vec![A]);
}

/// A doorway that is off screen delivers no region, so the neighbour is never
/// drawn even though it is in the stab list and its portal faces the viewer.
#[test]
fn a_doorway_off_screen_reaches_nothing() {
    // The hole is 40 m to the east of the camera's forward axis, well outside
    // a 90-degree cone at 5 m.
    let pa = vec![portal(B, 0, true, true, 5.0, 40.0)];
    let pb = vec![portal(A, 0, true, false, 5.0, 40.0)];
    let s = scene![(A, &pa), (B, &pb)];
    let dl = construct_view(
        &s,
        A,
        vp([0.0, 0.0, 0.0]),
        &look_north([0.0, 0.0, 0.0]),
        (W, H),
    );
    assert_eq!(dl.cell_ids().collect::<Vec<_>>(), vec![A]);
}

/// §5.8's hard bound: a cell the walk can name but that has no view level —
/// because it is not in the stab list, so it is not in the scene — is
/// unreachable however the geometry is arranged.
#[test]
fn the_stab_list_bounds_the_walk() {
    let (pa, pb) = two_rooms();
    let _ = pb;
    let s = scene![(A, &pa)]; // B is NOT resident
    let dl = construct_view(
        &s,
        A,
        vp([0.0, 0.0, 0.0]),
        &look_north([0.0, 0.0, 0.0]),
        (W, H),
    );
    assert_eq!(dl.cell_ids().collect::<Vec<_>>(), vec![A]);
}

/// §5.6's `exact_match == 0` second clip: the region is clipped again against
/// the MATCHING portal in the neighbour's own frame, and when the two holes do
/// not overlap the neighbour is not reached. Without this clip, dungeons leak
/// (§6 step 6).
#[test]
fn exact_match_zero_clips_a_second_time_against_the_other_side() {
    // A's hole is centred; B's matching hole is 40 m east of it, so the second
    // clip leaves nothing.
    let pa = vec![portal(B, 0, false, true, 5.0, 0.0)];
    let pb = vec![portal(A, 0, false, false, 5.0, 40.0)];
    let s = scene![(A, &pa), (B, &pb)];
    let dl = construct_view(
        &s,
        A,
        vp([0.0, 0.0, 0.0]),
        &look_north([0.0, 0.0, 0.0]),
        (W, H),
    );
    assert_eq!(
        dl.cell_ids().collect::<Vec<_>>(),
        vec![A],
        "the second clip must kill a neighbour whose own hole does not overlap"
    );

    // The same pair with `exact_match` SET skips the second clip and reaches B
    // — which is what makes the assertion above about the clip and not about
    // the geometry.
    let pa = vec![portal(B, 0, true, true, 5.0, 0.0)];
    let pb = vec![portal(A, 0, true, false, 5.0, 40.0)];
    let s = scene![(A, &pa), (B, &pb)];
    let dl = construct_view(
        &s,
        A,
        vp([0.0, 0.0, 0.0]),
        &look_north([0.0, 0.0, 0.0]),
        (W, H),
    );
    assert_eq!(dl.cell_ids().collect::<Vec<_>>(), vec![B, A]);
}

/// A partial overlap narrows the region rather than killing it: A's hole is at
/// `x ∈ [-1, 1]`, B's at `x ∈ [0, 2]`, so the survivor is `x ∈ [0, 1]` — pixels
/// 50 to 60.
#[test]
fn exact_match_zero_narrows_a_partial_overlap() {
    let pa = vec![portal(B, 0, false, true, 5.0, 0.0)];
    let pb = vec![portal(A, 0, false, false, 5.0, 1.0)];
    let s = scene![(A, &pa), (B, &pb)];
    let dl = construct_view(
        &s,
        A,
        vp([0.0, 0.0, 0.0]),
        &look_north([0.0, 0.0, 0.0]),
        (W, H),
    );
    let there = dl.cells.iter().find(|c| c.cell == B).expect("B drawn");
    rect_near(there.rect, [50.0, 40.0, 60.0, 60.0]);
}

/// §5.6's `0xFFFFFFFF` arm: a portal that opens to nowhere delivers its region
/// to `outside_view`, not to a cell.
#[test]
fn a_portal_to_nowhere_feeds_the_outside_view() {
    let pa = vec![portal(0xFFFF_FFFF, -1, true, true, 5.0, 0.0)];
    let s = scene![(A, &pa)];
    let dl = construct_view(
        &s,
        A,
        vp([0.0, 0.0, 0.0]),
        &look_north([0.0, 0.0, 0.0]),
        (W, H),
    );
    assert_eq!(dl.cell_ids().collect::<Vec<_>>(), vec![A]);
    assert_eq!(dl.outside.len(), 1);
    rect_near(
        dl.outside_rect().expect("an outside region"),
        [40.0, 40.0, 60.0, 60.0],
    );
}

/// Two doorways into the SAME neighbour give it two view regions — retail's
/// `view_count == 2`, drawn once per region — and the rect is their union.
#[test]
fn two_doorways_into_one_cell_give_it_two_views() {
    let mut pa = vec![
        portal(B, 0, true, true, 5.0, -3.0),
        portal(B, 1, true, true, 5.0, 3.0),
    ];
    // Distinguish the two holes' matching ids on B's side so `SetOtherSeen` has
    // something to name; the geometry is what the assertion is about.
    let pb = vec![
        portal(A, 0, true, false, 5.0, -3.0),
        portal(A, 1, true, false, 5.0, 3.0),
    ];
    pa[1].other_portal_id = 1;
    let s = scene![(A, &pa), (B, &pb)];
    let dl = construct_view(
        &s,
        A,
        vp([0.0, 0.0, 0.0]),
        &look_north([0.0, 0.0, 0.0]),
        (W, H),
    );
    let there = dl.cells.iter().find(|c| c.cell == B).expect("B drawn");
    assert_eq!(there.regions.len(), 2, "one region per doorway");
    // −4..−2 and 2..4 metres at 5 m: ndc ∓0.8..∓0.4 and 0.4..0.8 → pixels
    // 10..30 and 70..90; the union spans 10..90.
    rect_near(there.rect, [10.0, 40.0, 90.0, 60.0]);
}

/// A chain A → B → C: the third room is reached only through BOTH holes, so its
/// region is the intersection. A's hole covers pixels 40..60; C's, at `x ∈ [3, 5]`
/// nine metres out, covers 66..78 — no overlap, so C is not drawn. The nested
/// clip is what refuses it, and it is the thing that stops a dungeon drawing
/// itself end to end.
#[test]
fn a_nested_view_is_clipped_by_every_doorway_on_the_way() {
    let pa = vec![portal(B, 0, true, true, 5.0, 0.0)];
    let pb = vec![
        portal(A, 0, true, false, 5.0, 0.0),
        portal(C, 0, true, true, 9.0, 4.0),
    ];
    let pc = vec![portal(B, 1, true, false, 9.0, 4.0)];
    let s = scene![(A, &pa), (B, &pb), (C, &pc)];
    let dl = construct_view(
        &s,
        A,
        vp([0.0, 0.0, 0.0]),
        &look_north([0.0, 0.0, 0.0]),
        (W, H),
    );
    assert_eq!(dl.cell_ids().collect::<Vec<_>>(), vec![B, A]);

    // Move C's doorway onto the axis and it IS reached — so the refusal above
    // is the clip and not the chain.
    let pb = vec![
        portal(A, 0, true, false, 5.0, 0.0),
        portal(C, 0, true, true, 9.0, 0.0),
    ];
    let pc = vec![portal(B, 1, true, false, 9.0, 0.0)];
    let s = scene![(A, &pa), (B, &pb), (C, &pc)];
    let dl = construct_view(
        &s,
        A,
        vp([0.0, 0.0, 0.0]),
        &look_north([0.0, 0.0, 0.0]),
        (W, H),
    );
    assert_eq!(dl.cell_ids().collect::<Vec<_>>(), vec![C, B, A]);
    let far = dl.cells.iter().find(|c| c.cell == C).expect("C drawn");
    // C's hole is 2 m wide at 9 m → ndc ±1/9; A's is 2 m at 5 m → ndc ±0.2.
    // The intersection is C's, so pixels 50 ∓ 100/18 ≈ 44.4 .. 55.6.
    rect_near(far.rect, [44.4, 44.4, 55.6, 55.6]);
}

/// A portal whose hole did not resolve (`CCellStruct::get_portal` found no
/// polygon) is skipped, not treated as a hole of zero size.
#[test]
fn a_portal_with_no_polygon_is_skipped() {
    let mut pa = vec![portal(B, 0, true, true, 5.0, 0.0)];
    pa[0].verts.clear();
    let pb = vec![portal(A, 0, true, false, 5.0, 0.0)];
    let s = scene![(A, &pa), (B, &pb)];
    let dl = construct_view(
        &s,
        A,
        vp([0.0, 0.0, 0.0]),
        &look_north([0.0, 0.0, 0.0]),
        (W, H),
    );
    assert_eq!(dl.cell_ids().collect::<Vec<_>>(), vec![A]);
}

/// The eye-plane cut, both ways (`RegionClip`, item W 2026-09-12). A doorway
/// the camera has walked INTO — closer than the 0.1 m near plane — is a hole
/// every ray still passes through, so the cell behind it gets the whole
/// screen; under the old near-plane cut (kept as the gate's sabotage arm) the
/// same eye projected nothing and the frame behind the hole was bare. A
/// doorway just outside the near plane projects to something far larger than
/// the screen and the clip bounds it. Nothing here may produce an infinity.
#[test]
fn a_doorway_the_camera_is_on_top_of_is_still_looked_through() {
    let pa = vec![portal(B, 0, true, true, 5.0, 0.0)];
    let pb = vec![portal(A, 0, true, false, 5.0, 0.0)];
    let s = scene![(A, &pa), (B, &pb)];

    // 0.05 m from the hole: wholly inside znear. The eye-plane cut keeps it
    // and the region is the screen; the near-plane cut loses B entirely.
    let eye = [0.0, 4.95, 0.0];
    let dl = construct_view(&s, A, vp(eye), &look_north(eye), (W, H));
    assert_eq!(dl.cell_ids().collect::<Vec<_>>(), vec![B, A]);
    let there = dl.cells.iter().find(|c| c.cell == B).expect("B drawn");
    assert!(there.rect.x0.is_finite() && there.rect.x1.is_finite());
    rect_near(there.rect, [0.0, 0.0, W, H]);
    let old = construct_view_with(
        &s,
        A,
        vp(eye),
        &look_north(eye),
        (W, H),
        RegionClip::NearPlane,
    );
    assert_eq!(
        old.cell_ids().collect::<Vec<_>>(),
        vec![A],
        "the near-plane arm must still reproduce the bare frame, or the gate's sabotage proves nothing"
    );

    // 0.5 m from it: the 2 m hole covers ndc ±2, five times the screen — and the
    // region B gets is the hole clipped BY A's view, so it is the screen itself
    // and nothing larger. That the clip bounds the projection rather than the
    // scissor clamp doing it is the point: an unclipped region would carry the
    // ±2 out to whatever consumes it.
    let eye = [0.0, 4.5, 0.0];
    let dl = construct_view(&s, A, vp(eye), &look_north(eye), (W, H));
    let there = dl.cells.iter().find(|c| c.cell == B).expect("B drawn");
    assert!(there.rect.x0.is_finite() && there.rect.x1.is_finite());
    rect_near(there.rect, [0.0, 0.0, W, H]);
    assert_eq!(there.rect.scissor(100, 100), Some((0, 0, 100, 100)));
}

/// The seed is the whole viewport (§5.6's `copy_view(view, NULL, 4)`), whatever
/// the viewport is.
#[test]
fn the_seed_is_the_whole_viewport() {
    let (pa, pb) = two_rooms();
    let s = scene![(A, &pa), (B, &pb)];
    let dl = construct_view(
        &s,
        A,
        vp([0.0, 0.0, 0.0]),
        &look_north([0.0, 0.0, 0.0]),
        (2560.0, 1440.0),
    );
    let here = dl.cells.iter().find(|c| c.cell == A).expect("A drawn");
    rect_near(here.rect, [0.0, 0.0, 2560.0, 1440.0]);
}

/// A cell that is not in the scene at all cannot be the start.
#[test]
fn an_absent_start_draws_nothing() {
    let (pa, _) = two_rooms();
    let s = scene![(A, &pa)];
    let dl = construct_view(
        &s,
        B,
        vp([0.0, 0.0, 0.0]),
        &look_north([0.0, 0.0, 0.0]),
        (W, H),
    );
    assert!(dl.cells.is_empty());
}

// ---- §5.4: the walk that starts at a BUILDING doorway (B.11) --------------
//
// Two things here are branch SENSES, not branch presences, and the deleted
// `render-building` row could not pin either: its pixel checks are satisfied whether or not the
// sidedness gate fires (B.7 found the screen-space clip already rejects a hole
// that faces away), and its INSIDE frame never exercises `draw_landscape` at
// all. A gate that pins a branch's presence and not its sense will bless an
// inverted reading indefinitely (root `CLAUDE.md`, A·R75) — so both polarities
// are asserted BOTH WAYS below, which is what a sabotage of either turns red.

/// One building doorway in the plane `y = 5`, opening into cell `B`.
fn bld_doorway(side_negative: bool, other_portal_id: i16) -> BuildingPortal {
    let (verts, normal, d) = doorway(5.0, 0.0);
    BuildingPortal {
        cell: A,
        building: A,
        verts,
        normal,
        d,
        node: 0,
        node_normal: normal,
        node_d: d,
        part_quat: [1.0, 0.0, 0.0, 0.0],
        part_origin: [0.0; 3],
        side_negative,
        other_cell_id: B,
        other_portal_id,
        stabs: vec![B],
    }
}

/// §5.4's gate, in the words the spec gives it: *"`if (bld->portal_side == 0)
/// { if (side != POSITIVE) return 0 } else { if (side != NEGATIVE) return 0 }`"*.
///
/// The camera at the origin is SOUTH of the plane and therefore on the
/// **negative** side of a hole whose normal is +Y. So a `portal_side` of
/// NEGATIVE accepts it and a `portal_side` of POSITIVE rejects it — and the
/// test asserts both, because either half alone is satisfied by a gate that
/// always accepts or always rejects.
#[test]
fn a_building_doorway_is_looked_through_from_one_side_only() {
    let (_, pb) = two_rooms();
    let s = scene![(B, &pb)];
    let eye = [0.0, 0.0, 0.0];
    let m = look_north(eye);

    let accepted = construct_view_from_building(&s, &[bld_doorway(true, 0)], vp(eye), &m, (W, H));
    let ids: Vec<u32> = accepted.cell_ids().collect();
    assert_eq!(ids, vec![B], "the room behind the doorway is drawn");
    rect_near(accepted.cells[0].rect, [40.0, 40.0, 60.0, 60.0]);

    let rejected = construct_view_from_building(&s, &[bld_doorway(false, 0)], vp(eye), &m, (W, H));
    assert!(
        rejected.cells.is_empty(),
        "a viewer on the wrong side of a doorway reaches nothing through it; got {:?}",
        rejected.cell_ids().collect::<Vec<_>>()
    );
}

/// §5.4 again, from the OTHER side of the same plane, so the pair above cannot
/// be satisfied by a gate that reads the camera and ignores `portal_side`, and
/// the IN_PLANE arm besides — §5.4: *"a viewer in the plane of a doorway is
/// rejected by both arms."*
#[test]
fn the_building_gate_swaps_with_the_camera() {
    let (_, pb) = two_rooms();
    let s = scene![(B, &pb)];
    let north = bld_doorway(false, 0);
    assert_eq!(north.side_of(&vp([0.0, 10.0, 0.0])), POSITIVE);
    assert_eq!(north.side_of(&vp([0.0, 0.0, 0.0])), NEGATIVE);
    assert_eq!(north.side_of(&vp([0.0, 5.0, 0.0])), IN_PLANE);
    for side_negative in [true, false] {
        let dl = construct_view_from_building(
            &s,
            &[bld_doorway(side_negative, 0)],
            vp([0.0, 5.0, 0.0]),
            &look_north([0.0, 5.0, 0.0]),
            (W, H),
        );
        assert!(
            dl.cells.is_empty(),
            "a viewer in the doorway's own plane reaches nothing (portal_side {side_negative})"
        );
    }
}

/// §4.3 (f): `RenderDeviceD3D::Init` builds `indoor_pview = PView(1)` and
/// `outdoor_pview = PView(0)`, and `draw_landscape` is that argument. So a walk
/// that started at a building doorway never fills `outside_view`, however many
/// `0xFFFFFFFF` cell portals the room it reaches has — *"looking into a room
/// from outdoors never re-draws terrain inside the room."*
///
/// **One scene, one camera, one geometry: only the ENTRY differs.** That is the
/// whole design of this test, and the first draft did not have it — B's outside
/// hole was wound so the camera was on its `inflag` side, so "outside is empty"
/// was true for a reason that had nothing to do with `draw_landscape`, and
/// forcing the flag on changed nothing. Sabotage-tested in both directions
/// after that was fixed: flip `draw_landscape` and the second assertion goes
/// red; flip the sidedness gate and the first does.
#[test]
fn a_building_walk_delivers_no_outside_and_an_indoor_walk_does() {
    let pa = two_rooms().0;
    let mut pb = two_rooms().1;
    // A hole to the outdoors at `y = 8`, three metres beyond the doorway and
    // wound so the camera at the origin is on the side it is looked THROUGH
    // from (`inflag == 0`): stored side NEGATIVE, and `n·p + d = −8 < 0`.
    pb.push(portal(0xFFFF_FFFF, -1, true, true, 8.0, 0.0));
    let s = scene![(A, &pa), (B, &pb)];
    let eye = [0.0, 0.0, 0.0];
    let m = look_north(eye);

    // PView(1): the indoor entry. The chain A → B → outdoors delivers a region.
    let inside = construct_view(&s, A, vp(eye), &m, (W, H));
    assert_eq!(inside.cell_ids().collect::<Vec<_>>(), vec![B, A]);
    assert!(
        !inside.outside.is_empty(),
        "PView(1) delivers the hole's clipped region to outside_view"
    );
    // …and it is the HOLE's region, narrowed by the doorway it was seen
    // through, not the viewport: 2 m wide at 8 m is ndc ±0.125 → px [43.75,
    // 56.25], and the doorway's own [40, 60] does not narrow it further.
    rect_near(
        inside.outside_rect().expect("an outside region"),
        [43.75, 43.75, 56.25, 56.25],
    );

    // PView(0): the building entry. The SAME room is reached through the SAME
    // doorway with the SAME camera, and the outside arm is off.
    let from_outside =
        construct_view_from_building(&s, &[bld_doorway(true, 0)], vp(eye), &m, (W, H));
    assert_eq!(
        from_outside.cell_ids().collect::<Vec<_>>(),
        vec![B],
        "the room is still reached"
    );
    assert!(
        from_outside.outside.is_empty() && from_outside.outside_rect().is_none(),
        "PView(0) fills no outside_view; got {} region(s)",
        from_outside.outside.len()
    );
}

// ---- §8.1 / §8.2: the clip and the region build (item Y) -------------------
//
// REGRESSION PINS (ADR 0009 §2), item Y — not parity evidence. Each one is a
// `portals.md` §8.1 / §8.2 sentence written as a check on the client's own
// functions; the measure is the spec's recipe, the retail pair, and the
// human eye (ADR 0009).

/// A region or subject polygon already in screen pixels, as `w = 1`
/// `Vec2Dscreen`s — `copy_view`'s divide leaves those alone.
fn hom(p: &[[f32; 2]]) -> Vec<Hom> {
    p.iter().map(|q| [q[0], q[1], 0.0, 1.0]).collect()
}

/// A matrix under which a corner `[x, y, w]` projects to clip space
/// `(x, y, 0, w)` — so the test states `w` directly.
fn w_is_z() -> [f32; 16] {
    let mut m = [0.0f32; 16];
    m[0] = 1.0; // x' = x
    m[5] = 1.0; // y' = y
    m[11] = 1.0; // w' = z
    m
}

/// §8.1(b): the cut is `w ≥ cdstW`, `cdstW` = 0.0002 — a polygon with no
/// vertex below it skips the stage outright (count and vertices unchanged,
/// nothing divided); one with a vertex below it is cut there, every survivor
/// at `w ≥ 0.0002`, the new corners on the plane.
#[test]
fn the_near_cut_is_w_at_or_above_cdst_w() {
    assert_eq!(CDST_W, 0.0002);
    let m = w_is_z();
    let on = vec![[0.0, 0.0, 0.0002], [1.0, 0.0, 1.0], [0.0, 1.0, 1.0]];
    let kept = project(&on, [0.0; 3], &m, (2.0, 2.0), RegionClip::EyePlane).expect("kept");
    assert_eq!(kept.len(), 3, "a vertex AT cdstW is inside: {kept:?}");
    // §8.1(a): xw = bw/2·(x + w), yw = bh/2·(w − y), undivided.
    assert_eq!(kept[1], [2.0, 1.0, 0.0, 1.0]);

    let below = vec![[0.0, 0.0, 0.0001], [1.0, 0.0, 1.0], [0.0, 1.0, 1.0]];
    let cut = project(&below, [0.0; 3], &m, (2.0, 2.0), RegionClip::EyePlane).expect("cut");
    assert_eq!(cut.len(), 4, "one vertex out, two crossings in: {cut:?}");
    // The two crossings sit on the plane to f32 rounding of the lerp; the
    // vertex at w = 0.0001 is gone.
    assert!(cut.iter().all(|v| v[3] > 0.0001), "{cut:?}");
    assert_eq!(
        cut.iter().filter(|v| (v[3] - 0.0002).abs() < 1e-6).count(),
        2,
        "{cut:?}"
    );
}

/// §8.2(c): inside is `f ≤ 0` INCLUSIVE, the crossing is the inequality of the
/// two flags, `t = f_prev / (f_prev − f_cur)` — so a subject corner exactly on
/// a region edge, followed by an outside neighbour, is emitted TWICE, bit for
/// bit, and the clipper keeps it.
#[test]
fn an_on_edge_vertex_is_emitted_twice_and_kept() {
    let region = vec![[0.0, 0.0], [10.0, 0.0], [10.0, 10.0], [0.0, 10.0]];
    let subject = hom(&[[2.0, 2.0], [10.0, 5.0], [15.0, 8.0], [2.0, 8.0]]);
    let out = clip_to(&subject, &region);
    let pairs = (0..out.len())
        .filter(|&i| out[i] == out[(i + 1) % out.len()])
        .count();
    assert_eq!(pairs, 1, "the on-edge corner (10, 5) twice: {out:?}");
    assert!(out.contains(&[10.0, 5.0, 0.0, 1.0]));
    // …and `copy_view` is what removes it when the region is built.
    let region2 = copy_view(&out).expect("a region");
    assert_eq!(region2.len(), out.len() - 1, "{region2:?}");
}

/// §8.2(b): a region edge whose two vertices coincide has `dx = dy = 0`, so
/// `f = ±0` for every vertex — all inside, no crossing, the subject copied
/// through with its count unchanged. Tolerated, not skipped, never an empty
/// result.
#[test]
fn a_zero_length_region_edge_passes_the_subject_through() {
    let region = vec![
        [0.0, 0.0],
        [10.0, 0.0],
        [10.0, 0.0],
        [10.0, 10.0],
        [0.0, 10.0],
    ];
    let subject = hom(&[[2.0, 2.0], [8.0, 2.0], [8.0, 8.0], [2.0, 8.0]]);
    assert_eq!(clip_to(&subject, &region), subject);
}

/// Roadmap BB2's traced frame (1280×720), re-read under §8.2: the once-clipped
/// region of cell 0x8C04026E carried a corner and its own intersection a
/// rounding apart. Retail's region build (`copy_view`, the 1.0 px rule) drops
/// the pair before the region exists, so the clip against the BUILT region
/// reaches the 0x8C04026E→0x8C040284 doorway exactly as the clean region does.
#[test]
fn a_region_with_a_coincident_vertex_pair_clips_like_the_region_without_it() {
    let doorway = hom(&[
        [2443.0, -308.0],
        [1074.0, -120.0],
        [1011.0, 291.0],
        [2041.0, 370.0],
    ]);
    let clean = copy_view(&hom(&[
        [1143.0, 0.0],
        [1022.0, 658.0],
        [1252.0, 720.0],
        [1280.0, 720.0],
        [1280.0, 0.0],
    ]))
    .expect("the clean region");
    let doubled = copy_view(&hom(&[
        [1022.0, 658.0],
        [1021.9999, 658.0],
        [1252.0, 720.0],
        [1280.0, 720.0],
        [1280.0, 0.0],
        [1143.0, 0.0],
    ]))
    .expect("the doubled region");
    assert_eq!(
        doubled.len(),
        clean.len(),
        "the pair is one vertex once built"
    );
    let a = copy_view(&clip_to(&doorway, &clean)).expect("the clean region reaches the doorway");
    let b = copy_view(&clip_to(&doorway, &doubled)).expect("the built region reaches the doorway");
    let (aa, ab) = (signed_area2(&a).abs(), signed_area2(&b).abs());
    assert!(
        (aa - ab).abs() < 1.0,
        "the two clips differ in area: {aa} vs {ab}"
    );
}

/// §8.2(e) rule 1: dropped iff `|Δx| ≤ 1.0` AND `|Δy| ≤ 1.0` of the previous
/// KEPT vertex; `|Δ| > 1.0` on either axis strictly keeps. (The kept case's
/// `|cross|` equals its chord, which rule 2 also keeps.)
#[test]
fn copy_view_drops_a_vertex_within_one_pixel_on_both_axes() {
    let kept = copy_view(&hom(&[[0.0, 0.0], [1.0, 1.0001], [0.0, 20.0]])).expect("kept");
    assert_eq!(kept, vec![[0.0, 0.0], [1.0, 1.0001], [0.0, 20.0]]);
    assert!(copy_view(&hom(&[[0.0, 0.0], [1.0, 1.0], [0.0, 20.0]])).is_none());
}

/// §8.2(e) rule 2: `B` goes iff `|(A − B) × (B − C)|` is below the chord's
/// Chebyshev length.
#[test]
fn copy_view_drops_a_vertex_within_a_pixel_of_its_chord() {
    let r = copy_view(&hom(&[[0.0, 0.0], [10.0, 0.05], [20.0, 0.0], [10.0, 20.0]]));
    assert_eq!(r, Some(vec![[0.0, 0.0], [20.0, 0.0], [10.0, 20.0]]));
}

/// §8.2(e) rule 3 and the divide: fewer than three → no view; the kept count
/// capped at 31; `w != 1` divided before any decision.
#[test]
fn copy_view_floors_at_three_caps_at_31_and_divides_first() {
    assert!(copy_view(&hom(&[[0.0, 0.0], [50.0, 0.0]])).is_none());
    let ring: Vec<[f32; 2]> = (0..40)
        .map(|i| {
            let a = i as f32 / 40.0 * std::f32::consts::TAU;
            [600.0 + 500.0 * a.cos(), 600.0 + 500.0 * a.sin()]
        })
        .collect();
    assert_eq!(
        copy_view(&hom(&ring)).expect("a region").len(),
        COPY_VIEW_MAX
    );
    assert_eq!(COPY_VIEW_MAX, 31);
    let halved = copy_view(&[
        [0.0, 0.0, 0.0, 2.0],
        [40.0, 0.0, 0.0, 2.0],
        [0.0, 40.0, 0.0, 2.0],
    ]);
    assert_eq!(halved, Some(vec![[0.0, 0.0], [20.0, 0.0], [0.0, 20.0]]));
}

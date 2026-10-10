//! Resolution independence — `widgets.md` §3.6.
//!
//! Layout records are authored at their layout's own `m_displayWidth ×
//! m_displayHeight` and mapped to the real display **per element, by
//! re-anchoring, never by scaling**: each `ElementDesc` carries four edge
//! words (`uilayout.md` §3.4 — left, top, right, bottom) and
//! `UIElement::UpdateForParentSizeChange` recomputes the element's box from
//! its AUTHORED box against its container's size delta, one edge at a time.
//! Widgets keep their authored pixel sizes unless an edge word says
//! otherwise; a 32-px slot is 32 px at any width.
//!
//! This module holds the pure law ([`anchor_axis`], [`anchored_box`]) and the
//! game-view clamp arithmetic ([`clamp_game_view`]); `tree` wires them to the
//! element tree (creation, the resize cascade, the manager-root display
//! refresh, visibility changes).

/// A pixel box: `x, y` its top-left, `w, h` its size. Element boxes are
/// parent-relative; a root's is display-relative.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

/// Edge mode 0: keep the CURRENT coordinate (a placed / user-moved box is not
/// disturbed; a not-yet-placed element keeps its authored one).
pub const EDGE_KEEP: u32 = 0;
/// Edge mode 1 (the default): a start edge keeps its authored offset from
/// the near edge; an END edge follows the far edge (`x1 += Δw`).
pub const EDGE_DEFAULT: u32 = 1;
/// Edge mode 2: a START edge follows the far edge (`x0 += Δw`); an end edge
/// keeps its authored offset from the near edge.
pub const EDGE_FAR: u32 = 2;
/// Edge mode 3: centred in the new container span.
pub const EDGE_CENTER: u32 = 3;
/// Edge mode 4: proportional — `trunc(x · newW / oldW)`.
pub const EDGE_PROPORTIONAL: u32 = 4;

/// `UICore_Element_ClampGameViewEdgeToObject` (0x52): which game-view edge
/// a visible element pushes past its box (§3.6 second half).
pub const CLAMP_TOP: u32 = 1;
pub const CLAMP_BOTTOM: u32 = 2;
pub const CLAMP_LEFT: u32 = 3;
pub const CLAMP_RIGHT: u32 = 4;

/// One axis of the §3.6 law. `modes` are the (start, end) edge words;
/// `authored` and `current` are the element's (start, end) coordinates —
/// INCLUSIVE, in its container's space — from its authored box and its
/// current box; `old_len` / `new_len` are the container's old and new spans.
/// Returns the new inclusive (start, end).
///
/// Mind the asymmetry the spec calls out: "follow the far edge" is mode 2 on
/// a start edge but mode **1** on an end edge — mode 1 means "default
/// stretch" for ends and "fixed" for starts. A word outside 0–4 (none in
/// retail's census) is treated as the default, 1.
pub fn anchor_axis(
    modes: [u32; 2],
    authored: (i32, i32),
    current: (i32, i32),
    old_len: i32,
    new_len: i32,
) -> (i32, i32) {
    let delta = new_len - old_len;
    let elem_len = authored.1 - authored.0 + 1;
    let proportional = |v: i32| {
        if old_len <= 0 {
            v
        } else {
            (i64::from(v) * i64::from(new_len) / i64::from(old_len)) as i32
        }
    };
    let start = match modes[0] {
        EDGE_KEEP => current.0,
        EDGE_FAR => authored.0 + delta,
        EDGE_CENTER => new_len / 2 - elem_len / 2,
        EDGE_PROPORTIONAL => proportional(authored.0),
        _ => authored.0,
    };
    let end = match modes[1] {
        EDGE_KEEP => current.1,
        EDGE_FAR => authored.1,
        EDGE_CENTER => new_len / 2 + elem_len / 2 - 1,
        EDGE_PROPORTIONAL => proportional(authored.1),
        _ => authored.1 + delta,
    };
    (start, end)
}

/// The whole box: `edges` = the desc's `[left, top, right, bottom]` words;
/// `old` / `new` = the container's (w, h) before and after. New size = the
/// new edge span.
pub fn anchored_box(
    edges: [u32; 4],
    authored: Rect,
    current: Rect,
    old: (i32, i32),
    new: (i32, i32),
) -> Rect {
    let (x0, x1) = anchor_axis(
        [edges[0], edges[2]],
        (authored.x, authored.x + authored.w - 1),
        (current.x, current.x + current.w - 1),
        old.0,
        new.0,
    );
    let (y0, y1) = anchor_axis(
        [edges[1], edges[3]],
        (authored.y, authored.y + authored.h - 1),
        (current.y, current.y + current.h - 1),
        old.1,
        new.1,
    );
    Rect {
        x: x0,
        y: y0,
        w: x1 - x0 + 1,
        h: y1 - y0 + 1,
    }
}

/// `RenderUI::ComputeGameViewport`'s per-object step (§3.6): push the
/// matching game-view edge past a visible clamping object's absolute box.
/// `view` is the running viewport (starts as the full display).
pub fn clamp_game_view(view: Rect, edge: u32, object: Rect) -> Rect {
    let (vx0, vy0) = (view.x, view.y);
    let (vx1, vy1) = (view.x + view.w, view.y + view.h); // exclusive
    let (ox0, oy0) = (object.x, object.y);
    let (ox1, oy1) = (object.x + object.w, object.y + object.h);
    let (nx0, ny0, nx1, ny1) = match edge {
        CLAMP_TOP => (vx0, vy0.max(oy1), vx1, vy1),
        CLAMP_BOTTOM => (vx0, vy0, vx1, vy1.min(oy0)),
        CLAMP_LEFT => (vx0.max(ox1), vy0, vx1, vy1),
        CLAMP_RIGHT => (vx0, vy0, vx1.min(ox0), vy1),
        _ => return view,
    };
    Rect {
        x: nx0,
        y: ny0,
        w: (nx1 - nx0).max(0),
        h: (ny1 - ny0).max(0),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn r(x: i32, y: i32, w: i32, h: i32) -> Rect {
        Rect { x, y, w, h }
    }

    #[test]
    fn mode_1_fixes_starts_and_stretches_ends() {
        // (1,1,1,1): the root-style stretch — near edges fixed, far edges follow.
        let a = r(0, 0, 800, 600);
        assert_eq!(
            anchored_box([1, 1, 1, 1], a, a, (800, 600), (1920, 1080)),
            r(0, 0, 1920, 1080)
        );
        // (1,1,1,2): top-left fixed, the right edge follows the far edge
        // (a strip that widens with the display), the bottom — end mode 2 —
        // keeps its authored offset from the near edge: fixed height.
        let a = r(95, 400, 610, 25);
        assert_eq!(
            anchored_box([1, 1, 1, 2], a, a, (800, 600), (1920, 1080)),
            r(95, 400, 1730, 25)
        );
    }

    #[test]
    fn mode_2_docks_a_fixed_box_to_the_far_edges() {
        // The docked content shell (490,128,310,372) with (2,2,1,1): both x
        // edges and both y edges follow the far edge → same size, bottom-right.
        let a = r(490, 128, 310, 372);
        assert_eq!(
            anchored_box([2, 2, 1, 1], a, a, (800, 600), (1920, 1080)),
            r(1610, 608, 310, 372)
        );
        // The radar (680,0,120,140) with (2,1,1,2): top-right, fixed size.
        let a = r(680, 0, 120, 140);
        assert_eq!(
            anchored_box([2, 1, 1, 2], a, a, (800, 600), (1920, 1080)),
            r(1800, 0, 120, 140)
        );
        // At the authored display nothing moves.
        assert_eq!(anchored_box([2, 2, 1, 1], a, a, (800, 600), (800, 600)), a);
    }

    #[test]
    fn mode_3_centres_on_the_new_span() {
        // The stacked vitals float (0,0,160,58) with (3,1,3,2): centred in x,
        // glued to the top, fixed height — even at the authored display the
        // law centres it (the initial 800×600 mapping runs the same law).
        let a = r(0, 0, 160, 58);
        assert_eq!(
            anchored_box([3, 1, 3, 2], a, a, (800, 600), (800, 600)),
            r(320, 0, 160, 58)
        );
        assert_eq!(
            anchored_box([3, 1, 3, 2], a, a, (800, 600), (1920, 1080)),
            r(880, 0, 160, 58)
        );
        // (3,3,3,3): centred both ways.
        let a = r(0, 0, 416, 400);
        assert_eq!(
            anchored_box([3, 3, 3, 3], a, a, (800, 600), (1920, 1080)),
            r(752, 340, 416, 400)
        );
    }

    #[test]
    fn mode_4_tiles_proportionally() {
        // The classic top-bar vitals (0x21000014): health (1,1,4,1),
        // stamina (4,1,4,1), mana (4,1,1,1) tile the full width at 1920.
        let w = (800, 28);
        let n = (1920, 28);
        let health = anchored_box([1, 1, 4, 1], r(0, 0, 260, 28), r(0, 0, 260, 28), w, n);
        let stamina = anchored_box([4, 1, 4, 1], r(270, 0, 260, 28), r(270, 0, 260, 28), w, n);
        let mana = anchored_box([4, 1, 1, 1], r(540, 0, 260, 28), r(540, 0, 260, 28), w, n);
        assert_eq!(health, r(0, 0, 622, 28));
        assert_eq!(stamina, r(648, 0, 622, 28));
        assert_eq!(mana, r(1296, 0, 624, 28));
        assert_eq!(mana.x + mana.w, 1920);
    }

    #[test]
    fn mode_0_keeps_a_placed_box() {
        let a = r(0, 145, 250, 104);
        // Not yet placed: current == authored → authored survives.
        assert_eq!(
            anchored_box([0, 0, 0, 0], a, a, (800, 600), (1920, 1080)),
            a
        );
        // User-moved: the current box is untouched by a display change.
        let moved = r(700, 900, 250, 104);
        assert_eq!(
            anchored_box([0, 0, 0, 0], a, moved, (800, 600), (2560, 1440)),
            moved
        );
    }

    #[test]
    fn game_view_clamps_past_visible_objects() {
        let full = r(0, 0, 1920, 1080);
        // A right-docked panel (491, 28, 309, 482) at 1920 → x0 = 1611.
        let v = clamp_game_view(full, CLAMP_RIGHT, r(1611, 28, 309, 482));
        assert_eq!(v, r(0, 0, 1611, 1080));
        let v = clamp_game_view(v, CLAMP_TOP, r(0, 0, 1920, 28));
        assert_eq!(v, r(0, 28, 1611, 1052));
        let v = clamp_game_view(v, CLAMP_BOTTOM, r(0, 980, 1920, 100));
        assert_eq!(v, r(0, 28, 1611, 952));
        let v = clamp_game_view(v, CLAMP_LEFT, r(0, 0, 100, 1080));
        assert_eq!(v, r(100, 28, 1511, 952));
        // An unknown edge word changes nothing.
        assert_eq!(clamp_game_view(full, 9, r(0, 0, 10, 10)), full);
    }
}

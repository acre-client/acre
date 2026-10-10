//! A surface owner's dirty list — `ui/widgets.md` §3.1.3 (A·R291), "the merge".
//!
//! `UIObject::AddDirtyRect` keeps a `SmartArray<Box2D>` of **pairwise disjoint** rects
//! in the owner's own surface pixels (`(0, 0)` = the surface's top-left). A mark is a
//! `Box2D`, inclusive on both ends (`x1 = x0 + w − 1`); [`Rect`] is the same box stored
//! as origin + size, and every test below is written on the inclusive edges.
//!
//! 1. An empty rect (`x1 < x0` or `y1 < y0`) is refused.
//! 2. Walk the list from index 0: an entry that INCLUDES the mark → the mark is dropped;
//!    an entry the mark includes → removed (the LAST entry moves into its slot, which is
//!    examined again); an entry the mark COLLIDES with → the mark is cut into up to four
//!    bands (left, right, then top and bottom inside the columns left over), each added
//!    again from index 0, and the mark itself is done.
//! 3. A mark that touched nothing is appended.
//!
//! No bounding-box union, no coalescing of neighbours, no cap. Worked example (§3.1.3):
//! `(0,0,9,9)` held, `(5,5,14,14)` marked → `(0,0,9,9) (10,5,14,14) (5,10,9,14)`.

use crate::layout::Rect;

/// The inclusive edges `(x0, y0, x1, y1)` of a box.
fn edges(r: &Rect) -> (i32, i32, i32, i32) {
    (r.x, r.y, r.x + r.w - 1, r.y + r.h - 1)
}

/// A box from inclusive edges.
fn from_edges(x0: i32, y0: i32, x1: i32, y1: i32) -> Rect {
    Rect {
        x: x0,
        y: y0,
        w: x1 - x0 + 1,
        h: y1 - y0 + 1,
    }
}

/// `x1 < x0 || y1 < y0`.
pub fn is_empty(r: &Rect) -> bool {
    r.w <= 0 || r.h <= 0
}

/// `Box2D::Includes` — all four edges of `b` inside `a`, inclusive.
pub fn includes(a: &Rect, b: &Rect) -> bool {
    let (ax0, ay0, ax1, ay1) = edges(a);
    let (bx0, by0, bx1, by1) = edges(b);
    bx0 >= ax0 && by0 >= ay0 && bx1 <= ax1 && by1 <= ay1
}

/// `Box2D::Collide` — the two overlap (inclusive).
pub fn collides(a: &Rect, b: &Rect) -> bool {
    let (ax0, ay0, ax1, ay1) = edges(a);
    let (bx0, by0, bx1, by1) = edges(b);
    ax0 <= bx1 && bx0 <= ax1 && ay0 <= by1 && by0 <= ay1
}

/// The intersection of two boxes (empty when they do not overlap).
pub fn intersect(a: &Rect, b: &Rect) -> Rect {
    let (ax0, ay0, ax1, ay1) = edges(a);
    let (bx0, by0, bx1, by1) = edges(b);
    from_edges(ax0.max(bx0), ay0.max(by0), ax1.min(bx1), ay1.min(by1))
}

/// `UIObject::AddDirtyRect(r)` — §3.1.3's merge into `list`.
pub fn add_dirty_rect(list: &mut Vec<Rect>, r: Rect) {
    // 1.
    if is_empty(&r) {
        return;
    }
    // 2.
    let mut i = 0;
    while i < list.len() {
        let e = list[i];
        if includes(&e, &r) {
            return;
        }
        if includes(&r, &e) {
            list.swap_remove(i);
            continue;
        }
        if collides(&r, &e) {
            let (rx0, ry0, rx1, ry1) = edges(&r);
            let (ex0, ey0, ex1, ey1) = edges(&e);
            let mut bands: Vec<Rect> = Vec::with_capacity(4);
            if rx0 <= ex0 {
                bands.push(from_edges(rx0, ry0, ex0 - 1, ry1));
            }
            if rx1 >= ex1 {
                bands.push(from_edges(ex1 + 1, ry0, rx1, ry1));
            }
            // The columns left over.
            let (cx0, cx1) = (rx0.max(ex0), rx1.min(ex1));
            if ry0 <= ey0 {
                bands.push(from_edges(cx0, ry0, cx1, ey0 - 1));
            }
            if ry1 >= ey1 {
                bands.push(from_edges(cx0, ey1 + 1, cx1, ry1));
            }
            for b in bands {
                add_dirty_rect(list, b);
            }
            return;
        }
        i += 1;
    }
    // 3.
    list.push(r);
}

//! Item EXT30 — a host's canvas: a list of plain shapes a host draws into one of the elements it
//! built (a dungeon map, a minimap), in that element's own pixels, composed with the element's
//! surface like the radar's blips. Not retail: the client draws nothing of the kind. Each shape
//! is clipped to the element's box and its ancestors' clip; colours are straight RGBA.
//! [DERIVED — host seam: no retail element draws host vector shapes.]

/// One shape, in pixels from the element's top-left corner.
#[derive(Debug, Clone, PartialEq)]
pub enum CanvasItem {
    /// A filled rectangle.
    Rect {
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        rgba: [u8; 4],
    },
    /// A straight line `width` pixels thick.
    Line {
        from: (f32, f32),
        to: (f32, f32),
        width: f32,
        rgba: [u8; 4],
    },
    /// A filled disc.
    Dot {
        at: (f32, f32),
        radius: f32,
        rgba: [u8; 4],
    },
    /// A circle's outline, one pixel wide.
    Ring {
        at: (f32, f32),
        radius: f32,
        rgba: [u8; 4],
    },
    /// A short label in the small outlined font, its top-left at `at`.
    Text {
        at: (f32, f32),
        text: String,
        rgba: [u8; 4],
    },
}

/// Draw `items` (except the labels, which the draw list carries as text items) into `frame`
/// (`fw` x `fh` RGBA), offset by `origin`, through `plot` (one pixel, already clipped).
pub fn raster(items: &[CanvasItem], origin: (i32, i32), mut plot: impl FnMut(i32, i32, [u8; 4])) {
    let (ox, oy) = (origin.0 as f32, origin.1 as f32);
    for it in items {
        match it {
            CanvasItem::Rect { x, y, w, h, rgba } => {
                let (x0, y0) = ((ox + x).round() as i32, (oy + y).round() as i32);
                let (x1, y1) = (
                    (ox + x + w).round().max(x0 as f32 + 1.0) as i32,
                    (oy + y + h).round().max(y0 as f32 + 1.0) as i32,
                );
                for py in y0..y1 {
                    for px in x0..x1 {
                        plot(px, py, *rgba);
                    }
                }
            }
            CanvasItem::Line {
                from,
                to,
                width,
                rgba,
            } => {
                let (ax, ay) = (ox + from.0, oy + from.1);
                let (bx, by) = (ox + to.0, oy + to.1);
                let steps = (bx - ax).abs().max((by - ay).abs()).ceil().max(1.0) as i32;
                let half = ((width.max(1.0) - 1.0) / 2.0).round() as i32;
                for s in 0..=steps {
                    let t = s as f32 / steps as f32;
                    let (px, py) = (
                        (ax + (bx - ax) * t).round() as i32,
                        (ay + (by - ay) * t).round() as i32,
                    );
                    for dy in -half..=half {
                        for dx in -half..=half {
                            plot(px + dx, py + dy, *rgba);
                        }
                    }
                }
            }
            CanvasItem::Dot { at, radius, rgba } => {
                let (cx, cy) = (ox + at.0, oy + at.1);
                let r = radius.max(0.5);
                let ri = r.ceil() as i32;
                for dy in -ri..=ri {
                    for dx in -ri..=ri {
                        if (dx * dx + dy * dy) as f32 <= r * r {
                            plot(cx.round() as i32 + dx, cy.round() as i32 + dy, *rgba);
                        }
                    }
                }
            }
            CanvasItem::Ring { at, radius, rgba } => {
                let (cx, cy) = (ox + at.0, oy + at.1);
                let n = ((radius * std::f32::consts::TAU).ceil() as i32).clamp(8, 4096);
                let mut last = (i32::MIN, i32::MIN);
                for k in 0..n {
                    let a = k as f32 / n as f32 * std::f32::consts::TAU;
                    let p = (
                        (cx + radius * a.cos()).round() as i32,
                        (cy + radius * a.sin()).round() as i32,
                    );
                    if p != last {
                        plot(p.0, p.1, *rgba);
                        last = p;
                    }
                }
            }
            CanvasItem::Text { .. } => {}
        }
    }
}

//! `panels.md` §6.9.5 — `gmRadarUI::UpdateCompassTokens`, the counter-rotating
//! compass ring.
//!
//! **The ring is MOVED, not redrawn.** The four N/E/S/W tokens are ordinary
//! authored children carrying ordinary authored art; every 25 ms tick the
//! widget calls `MoveTo` on each of them, placing it at the screen bearing of
//! its own cardinal direction *relative to the player's heading*. Nothing
//! rotates art, nothing is hidden and no element ever changes which glyph it
//! carries. Facing south therefore puts **S at the top of the ring**, which is
//! the observable law (A1 board defect 55: the blips were made heading-up by
//! A36 and the ring was left pinned north, so the two disagreed on screen).
//!
//! **The heading has its own source.** Where the blips go through
//! `SmartBox::convert_to_player_space` (`super::blips`, §6.9.2 step 1), the
//! tokens read `CPhysicsObj::get_heading` → `Frame::get_heading`:
//!
//! > `heading = fmod(450 − atan2(…) · (180/π), 360)`
//!
//! degrees, 0 = world north, increasing clockwise. **That expression is already
//! this client's own `ac_types::frame::heading_of_xy`**, which `Frame::heading()`
//! reads off the frame's forward vector — so the caller hands
//! [`Compass::update`] `position.frame.heading()` and no second copy of the
//! formula exists here. The widget caches it and
//! **skips the whole body while the new heading is bit-identical to the cached
//! one** — no epsilon, a plain float compare — so the ring repaints only on a
//! turn while the blips repaint every tick. [`Compass::update`] is that cache.
//!
//! **The magnitudes are not all equal**, and the reason is load-bearing:
//! `UIRegion::m_box` is **inclusive** (`right = x + w − 1`, `GetWidth` is
//! `right − left + 1`), so a box authored `(x, y, w×h)` has centre
//! `(x + (w−1)/2, y + (h−1)/2)`. `PostInit` measures each token's distance from
//! the radar centre once, off that inclusive centre, and the four authored 10×9
//! tokens do not land on one circle — 55.0023 / 54.5092 / 54.0023 / 55.5090 on
//! the classic HUD's radar. [`magnitude`] reproduces the measurement rather than
//! hard-coding the numbers, so any radar layout gets its own four radii.

//! **Retail's tick is `RADAR_UPDATE_INTERVAL` = 0.025 s**, and so is this client's:
//! `App::radar_use_time` (item DD1). The cache below only skips a repaint when the
//! heading has not changed.

use ac_ui::draw::Rect;

/// The four tokens, in §6.9.5's own table order (N / E / S / W), as
/// (master-property name, phase φ_D, cardinal world bearing β_D).
///
/// The phases are the literals in the body: a `double` π for North, a float
/// π/2 for East, **no add instruction at all** for South, and 4.712389 for
/// West. Equivalently token D sits at screen bearing `(β_D − heading)`
/// clockwise from straight up.
pub const TOKENS: [Token; 4] = [
    Token {
        name: "N",
        property: props::NORTH_TOKEN,
        element: elements::NORTH,
        phase: std::f32::consts::PI,
        bearing: 0.0,
    },
    Token {
        name: "E",
        property: props::EAST_TOKEN,
        element: elements::EAST,
        phase: std::f32::consts::FRAC_PI_2,
        bearing: 90.0,
    },
    Token {
        name: "S",
        property: props::SOUTH_TOKEN,
        element: elements::SOUTH,
        phase: 0.0,
        bearing: 180.0,
    },
    Token {
        name: "W",
        property: props::WEST_TOKEN,
        element: elements::WEST,
        // The literal is float 0x4096CBE4 = 4.712389, not 3·FRAC_PI_2 rounded
        // some other way; they agree to f32.
        phase: 4.712_389,
        bearing: 270.0,
    },
];

/// One row of [`TOKENS`].
#[derive(Debug, Clone, Copy)]
pub struct Token {
    /// "N" / "E" / "S" / "W" — for log lines and gate messages only.
    pub name: &'static str,
    /// The `UI_Radar_*Token` master property that names the element.
    pub property: u32,
    /// The element the classic layouts bind that property to (§6.9.5's map is
    /// the same in both bound layouts and in both DAT sets) — the fallback when
    /// the radar element carries no such property.
    pub element: u32,
    /// φ_D — the phase added to the heading in radians.
    pub phase: f32,
    /// β_D — the cardinal's own world bearing, degrees clockwise from north.
    pub bearing: f32,
}

/// The `UI_Radar_*Token` master-property names (§6.9's 0x1000002D–0x10000038
/// contract block).
pub mod props {
    pub const NORTH_TOKEN: u32 = 0x1000_0031;
    pub const SOUTH_TOKEN: u32 = 0x1000_0032;
    pub const EAST_TOKEN: u32 = 0x1000_0033;
    pub const WEST_TOKEN: u32 = 0x1000_0034;
}

/// The elements both bound radar layouts map those properties to (§6.9.3's
/// tree, §6.9.5's map). classic_radar's root is bare and binds none of them,
/// so it has no ring at all.
pub mod elements {
    pub const NORTH: u32 = 0x1000_0040;
    pub const EAST: u32 = 0x1000_0041;
    pub const SOUTH: u32 = 0x1000_0042;
    pub const WEST: u32 = 0x1000_0043;
}

/// The inclusive centre of an authored box: `(x + (w−1)/2, y + (h−1)/2)`.
///
/// `UIRegion::m_box` stores `right = x + w − 1`, so this is `((left+right)/2,
/// (top+bottom)/2)` — the arithmetic `PostInit` actually runs, and the reason
/// the four radii differ by ~1.5 px.
pub fn box_centre(r: Rect) -> (f32, f32) {
    (
        r.x as f32 + (r.w - 1) as f32 / 2.0,
        r.y as f32 + (r.h - 1) as f32 / 2.0,
    )
}

/// `PostInit`'s per-token magnitude: `|centre − boxCentre_D|`, measured once
/// from the token's **authored** box.
pub fn magnitude(centre: (f32, f32), authored: Rect) -> f32 {
    let (bx, by) = box_centre(authored);
    ((centre.0 - bx).powi(2) + (centre.1 - by).powi(2)).sqrt()
}

/// §6.9.5's placement, for one token:
///
/// > `a = heading · (π/180) + φ_D`
/// > `x = trunc(centre.x + sin(a)·mag − w/2)`
/// > `y = trunc(centre.y + cos(a)·mag − h/2)`
///
/// `trunc` is `_ftol2` — toward zero — and the halving literal is 0.5, so the
/// token is *centred* on its ring point rather than hung off it. `w`/`h` are
/// `GetWidth`/`GetHeight`, i.e. the element's current box size.
pub fn token_position(
    centre: (f32, f32),
    heading_deg: f32,
    phase: f32,
    mag: f32,
    size: (i32, i32),
) -> (i32, i32) {
    let a = heading_deg.to_radians() + phase;
    let x = centre.0 + a.sin() * mag - size.0 as f32 / 2.0;
    let y = centre.1 + a.cos() * mag - size.1 as f32 / 2.0;
    (x.trunc() as i32, y.trunc() as i32)
}

/// The four tokens' authored boxes and magnitudes, measured once — the client's
/// `PostInit` — plus §6.9.5's cache of the last heading the ring was drawn at.
#[derive(Debug, Clone, Default)]
pub struct Compass {
    /// `m_vecCenterPoint`, in the radar element's own space.
    pub centre: (f32, f32),
    /// One entry per [`TOKENS`] row that resolved to a real element: its id,
    /// its magnitude and its size.
    pub tokens: Vec<CompassToken>,
    /// `m_fPlayerHeading` — `None` until the first update, so the first tick
    /// always places the ring.
    cached_heading: Option<f32>,
}

/// One resolved token.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CompassToken {
    /// The element the `MoveTo` lands on.
    pub element: u32,
    /// φ_D.
    pub phase: f32,
    /// `mag_D`, measured off the authored box at bind time.
    pub mag: f32,
    /// `(GetWidth, GetHeight)`.
    pub size: (i32, i32),
}

impl Compass {
    /// `PostInit` — "fetch the child whose id the property carries", then
    /// measure the four magnitudes. `resolve` is handed the whole [`Token`] so
    /// the caller can read `UI_Radar_*Token` off the radar element and fall back
    /// to [`Token::element`]; it answers the id it settled on and that element's
    /// **authored** box. A token that resolves to nothing is skipped, exactly as
    /// retail's four independent blocks each skip on a null pointer.
    ///
    /// Measure once, at bind: after the first tick the boxes have been moved and
    /// no longer carry the authored geometry the magnitude comes from.
    pub fn bind(
        centre: (f32, f32),
        mut resolve: impl FnMut(&Token) -> Option<(u32, Rect)>,
    ) -> Compass {
        let tokens = TOKENS
            .iter()
            .filter_map(|t| {
                let (element, r) = resolve(t)?;
                Some(CompassToken {
                    element,
                    phase: t.phase,
                    mag: magnitude(centre, r),
                    size: (r.w, r.h),
                })
            })
            .collect();
        Compass {
            centre,
            tokens,
            cached_heading: None,
        }
    }

    /// One `UpdateCompassTokens` tick. Answers `None` when the body is skipped
    /// — the heading is bit-identical to the cached one — and otherwise the
    /// `(element, x, y)` `MoveTo` each token takes, parent-relative.
    pub fn update(&mut self, heading_deg: f32) -> Option<Vec<(u32, i32, i32)>> {
        // The cache gate is an `FCOM` against the cached float with no epsilon.
        if self.cached_heading == Some(heading_deg) {
            return None;
        }
        self.cached_heading = Some(heading_deg);
        Some(
            self.tokens
                .iter()
                .map(|t| {
                    let (x, y) = token_position(self.centre, heading_deg, t.phase, t.mag, t.size);
                    (t.element, x, y)
                })
                .collect(),
        )
    }

    /// The heading the ring is currently drawn at, or `None` before the first
    /// update.
    pub fn cached_heading(&self) -> Option<f32> {
        self.cached_heading
    }

    /// Drop the cache so the next [`Compass::update`] places the ring whatever
    /// the heading is — for a rebuilt tree, whose boxes are back at the
    /// authored ones.
    pub fn invalidate(&mut self) {
        self.cached_heading = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The classic HUD's radar: `m_vecCenterPoint` (60,60) and §6.9.3's four
    /// authored 10×9 token boxes.
    const CENTRE: (f32, f32) = (60.0, 60.0);
    const AUTHORED: [(u32, Rect); 4] = [
        (elements::NORTH, rect(55, 1)),
        (elements::EAST, rect(110, 55)),
        (elements::SOUTH, rect(55, 110)),
        (elements::WEST, rect(0, 55)),
    ];

    const fn rect(x: i32, y: i32) -> Rect {
        Rect { x, y, w: 10, h: 9 }
    }

    fn bind() -> Compass {
        Compass::bind(CENTRE, |t| {
            AUTHORED
                .iter()
                .find(|(e, _)| *e == t.element)
                .map(|(e, r)| (*e, *r))
        })
    }

    /// §6.9.5's own four numbers, and the reason they differ: the box is
    /// INCLUSIVE, so a 10×9 token authored at (55,1) is centred at (59.5, 5.0)
    /// and not at (60, 5.5).
    #[test]
    fn the_four_magnitudes_are_not_equal() {
        let c = bind();
        let mags: Vec<f32> = c.tokens.iter().map(|t| t.mag).collect();
        for (got, want) in mags.iter().zip([55.0023, 54.5092, 54.0023, 55.5090]) {
            assert!((got - want).abs() < 5e-4, "{got} vs {want}");
        }
        // An EXCLUSIVE centre would put all four on one circle at 55.0 / 54.5 /
        // 54.0 / 55.5 — the halves are exactly what the inclusive box adds.
        assert!(
            (mags[0] - 55.0).abs() > 1e-4,
            "the inclusive box is what makes this not 55.0"
        );
    }

    /// The pass condition, from retail: **facing south, S is at the top.**
    #[test]
    fn facing_south_puts_south_at_the_top() {
        let mut c = bind();
        let moves = c.update(180.0).expect("the first tick always places");
        let at = |name: &str| {
            let e = TOKENS.iter().find(|t| t.name == name).unwrap().element;
            let m = moves.iter().find(|(el, _, _)| *el == e).unwrap();
            (m.1, m.2)
        };
        let (sx, sy) = at("S");
        let (_nx, ny) = at("N");
        let (ex, ey) = at("E");
        let (wx, wy) = at("W");
        // S: a = 180°·π/180 + 0 = π, so sin = 0, cos = −1 — straight up. The
        // x lands within a pixel of the ring's own centre line; `trunc` toward
        // zero against a value sitting exactly on 55.0 is what the ±1 is.
        assert!((sx - 55).abs() <= 1, "S on the centre line: {sx}");
        assert!(
            sy <= 2,
            "S at the TOP of the ring: y = 60−54.0023−4.5 = {sy}"
        );
        assert!(sy < ny, "S above N");
        assert!(ny > 60, "N at the bottom");
        // E swings to the LEFT and W to the right when you face south.
        assert!(ex < 60 && wx > 60, "E left, W right: {ex} / {wx}");
        // The MoveTo is the box ORIGIN, and the token is centred on its ring
        // point — so on the horizontal axis the origin sits h/2 above 60.
        assert!(
            (ey + 4 - 60).abs() <= 1 && (wy + 4 - 60).abs() <= 1,
            "both centred on the horizontal axis: {ey} / {wy}"
        );
    }

    /// Facing north the ring sits back on (near enough) its authored boxes —
    /// which is why a north-facing screenshot cannot tell a pinned ring from a
    /// working one. The ±1 is `trunc` toward zero against an authored integer.
    #[test]
    fn facing_north_reproduces_the_authored_ring() {
        let mut c = bind();
        let moves = c.update(0.0).unwrap();
        for (el, x, y) in moves {
            let a = AUTHORED.iter().find(|(e, _)| *e == el).unwrap().1;
            assert!(
                (x - a.x).abs() <= 1 && (y - a.y).abs() <= 1,
                "token {el:#010x}: ({x},{y}) vs authored ({},{})",
                a.x,
                a.y
            );
        }
    }

    /// Every token sits at screen bearing `(β_D − heading)` clockwise from
    /// straight up — §6.9.5's equivalent form, checked over a full turn.
    #[test]
    fn every_token_sits_at_its_own_screen_bearing() {
        let mut c = bind();
        for h in (0..360).step_by(7) {
            let h = h as f32;
            c.invalidate();
            let moves = c.update(h).unwrap();
            for (el, x, y) in moves {
                let t = TOKENS.iter().find(|t| t.element == el).unwrap();
                let m = c.tokens.iter().find(|m| m.element == el).unwrap();
                // The token's own centre, back off the MoveTo.
                let (cx, cy) = (
                    x as f32 + m.size.0 as f32 / 2.0,
                    y as f32 + m.size.1 as f32 / 2.0,
                );
                // Screen bearing: clockwise from up, y growing downward.
                let got = (cx - c.centre.0)
                    .atan2(c.centre.1 - cy)
                    .to_degrees()
                    .rem_euclid(360.0);
                let want = (t.bearing - h).rem_euclid(360.0);
                let d = (got - want + 180.0).rem_euclid(360.0) - 180.0;
                assert!(d.abs() < 2.0, "{} at heading {h}: {got} vs {want}", t.name);
            }
        }
    }

    /// The cache gate: the body is skipped while the heading is bit-identical,
    /// and a turn of any size at all repaints.
    #[test]
    fn the_body_is_skipped_until_the_heading_changes() {
        let mut c = bind();
        assert!(c.update(12.5).is_some(), "the first tick places the ring");
        assert!(c.update(12.5).is_none(), "bit-identical: skipped whole");
        assert!(
            c.update(12.5001).is_some(),
            "no epsilon — any change repaints"
        );
    }

    /// A layout that binds no token element gets no ring and no panic — the
    /// four blocks are independent and each skips on a null pointer
    /// (classic_radar's bare root is exactly this case).
    #[test]
    fn a_bare_radar_root_has_no_ring() {
        let mut c = Compass::bind(CENTRE, |_| None);
        assert!(c.tokens.is_empty());
        assert_eq!(c.update(90.0).map(|m| m.len()), Some(0));
    }
}

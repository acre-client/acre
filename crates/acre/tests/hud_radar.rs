//! A1 gate for `panels.md` §6.9.5 — the radar's compass ring, over the REAL
//! `classic_gameplay` tree. Structural, no pixels.
//!
//! Board defect 55: A36 made the blips heading-up and left the four N/E/S/W
//! tokens at their authored boxes, so the ring said "N at the top" whichever way
//! the player faced. What is gated here is the placement law and the two traps
//! §6.9.5 names — the unequal radii, and that they are unequal *because
//! `UIRegion::m_box` is inclusive*.
//!
//! **What this gate does NOT cover, stated where the gate is defined:** it never
//! reads a heading off a live character. The read is
//! `position.frame.heading()` in `acre::compose_hud`, and `--probe-ui`'s
//! own compass row drives the same `App::update_compass` this file's arithmetic
//! sits under; the *turn* itself is only ever exercised by a live run.
//!
//! Needs the real interface DAT. With `$AC_INSTALL` **unset** it skips; with it
//! set and the load failing it **panics**, because a loader that is also its own
//! error path is how `hud_assembly` reported `ok` having read nothing (A38).

use ac_dat::uilayout::{LayoutDesc, MasterProperty, PropValue};
use ac_dat::Container;
use ac_types::DataId;
use ac_ui::draw::Rect;
use ac_ui::resolve::LayoutSet;
use ac_ui::tree::UiManager;
use acre::panels::compass::{self, Compass, TOKENS};

const GAMEPLAY_LAYOUT: u32 = 0x2100_0005;
const GAMEPLAY_ROOT: u32 = 0x1000_0495;
/// The radar instance classic_gameplay embeds (§5.1's floaty slot; the outer
/// ref id wins, §3.4).
const RADAR_ELEMENT: u32 = 0x1000_06D2;
/// `m_vecCenterPoint` — §6.9.3's authored (60,60) inside the 120×120 face.
const CENTRE: (f32, f32) = (60.0, 60.0);

struct Dat {
    set: LayoutSet,
}

/// `None` only when `AC_INSTALL` is unset. Anything else is a failure, not a
/// skip: see the module header.
fn load() -> Option<Dat> {
    let install = std::env::var("AC_INSTALL").ok()?;
    let install = std::path::Path::new(&install);
    let mut portal =
        Container::open(&install.join("client_portal.dat")).expect("AC_INSTALL/client_portal.dat");
    let mut local = Container::open(&install.join("client_local_English.dat"))
        .expect("AC_INSTALL/client_local_English.dat");
    let mp_entry = portal
        .lookup(DataId(0x3900_0001))
        .expect("MASTER_PROPERTY lookup")
        .expect("MASTER_PROPERTY 0x39000001");
    let mp = MasterProperty::parse(&portal.read(&mp_entry).expect("MASTER_PROPERTY read"))
        .expect("MASTER_PROPERTY parse");
    let mut set = LayoutSet::new();
    for e in &local.entries().expect("local entries") {
        let raw = e.id.raw();
        if (0x2100_0000..=0x21FF_FFFF).contains(&raw) {
            let bytes = local.read(e).expect("layout read");
            if let Ok(ld) = LayoutDesc::parse(&bytes, &mp) {
                set.insert(raw, ld);
            }
        }
    }
    Some(Dat { set })
}

fn gameplay(d: &Dat) -> UiManager {
    let mut mgr = UiManager::new();
    mgr.register_engine_widgets();
    ac_ui::panels::register_game_widgets(&mut mgr);
    mgr.set_display(2560, 1440);
    mgr.create_root_by_did(&d.set, GAMEPLAY_LAYOUT, GAMEPLAY_ROOT)
        .expect("classic_gameplay");
    mgr
}

/// The client's own `PostInit`: resolve each `UI_Radar_*Token` property to a
/// child and measure its magnitude off the authored box.
fn bind(mgr: &UiManager) -> Compass {
    let radar = mgr.get_element(RADAR_ELEMENT);
    Compass::bind(CENTRE, |t| {
        let named = radar.and_then(|i| match mgr.elements[i].inq_property(t.property) {
            Some(PropValue::Integer(v) | PropValue::DataFile(v) | PropValue::Enum(v)) => Some(*v),
            _ => None,
        });
        let id = named.unwrap_or(t.element);
        mgr.get_element(id).map(|i| (id, mgr.elements[i].rect))
    })
}

/// §6.9.5's property→element map and §6.9.3's four authored boxes, read off the
/// DAT rather than transcribed. If the radar element carries the four
/// `UI_Radar_*Token` properties they must name exactly these children.
#[test]
fn the_four_tokens_are_the_authored_ones() {
    let Some(d) = load() else {
        eprintln!("AC_INSTALL unset — skipped");
        return;
    };
    let mgr = gameplay(&d);
    let radar = mgr
        .get_element(RADAR_ELEMENT)
        .expect("the classic HUD embeds a radar");
    let want: [(u32, Rect); 4] = [
        (compass::elements::NORTH, rect(55, 1)),
        (compass::elements::EAST, rect(110, 55)),
        (compass::elements::SOUTH, rect(55, 110)),
        (compass::elements::WEST, rect(0, 55)),
    ];
    let mut named = 0;
    for (t, (element, authored)) in TOKENS.iter().zip(want) {
        // The property is the contract; where the radar authors it, it must name
        // the child §6.9.5's map names.
        if let Some(PropValue::Integer(v) | PropValue::DataFile(v) | PropValue::Enum(v)) =
            mgr.elements[radar].inq_property(t.property)
        {
            named += 1;
            assert_eq!(
                *v, element,
                "{} : UI_Radar_*Token {:#010X} names {:#010X}, not {:#010X}",
                t.name, t.property, v, element
            );
        }
        let i = mgr
            .get_element(element)
            .unwrap_or_else(|| panic!("{} token {element:#010X} is in the tree", t.name));
        assert_eq!(
            mgr.elements[i].rect, authored,
            "{}'s authored box (§6.9.3)",
            t.name
        );
    }
    // Say which path the client is actually on rather than leaving the loop's
    // `if let` to pass silently either way: 4 means the property map drives it,
    // 0 means `Token::element` does.
    eprintln!("UI_Radar_*Token properties resolved on the radar element: {named} of 4");
    assert!(
        named == 4 || named == 0,
        "the radar authors {named} of the four token properties — a partial map          is neither the property path nor the fallback"
    );
}

const fn rect(x: i32, y: i32) -> Rect {
    Rect { x, y, w: 10, h: 9 }
}

/// §6.9.5's second trap: the four magnitudes are **not equal**, and they are not
/// equal because `UIRegion::m_box` is inclusive — a box authored `w×h` has
/// centre `x + (w−1)/2`. Measuring an EXCLUSIVE centre instead puts all four on
/// one circle at 55.0 / 54.5 / 54.0 / 55.5, so this asserts the halves.
#[test]
fn the_four_radii_come_out_of_the_inclusive_box() {
    let Some(d) = load() else {
        eprintln!("AC_INSTALL unset — skipped");
        return;
    };
    let c = bind(&gameplay(&d));
    assert_eq!(c.tokens.len(), 4, "all four tokens resolved");
    let got: Vec<f32> = c.tokens.iter().map(|t| t.mag).collect();
    for (g, want) in got.iter().zip([55.0023, 54.5092, 54.0023, 55.5090]) {
        assert!(
            (g - want).abs() < 5e-4,
            "magnitude {g} vs §6.9.5's {want} (N/E/S/W order)"
        );
    }
    // The distinguishing half: an exclusive centre gives whole and half numbers.
    assert!(
        got.iter().any(|m| (m - m.round()).abs() > 1e-3),
        "an exclusive box would land every radius on .0 or .5"
    );
}

/// The observable law, over the real tree: **facing south, S is at the top.**
/// And facing north the ring sits back on its authored boxes — which is exactly
/// why a north-facing screenshot could not settle board defect 55.
#[test]
fn the_ring_counter_rotates_with_the_heading() {
    let Some(d) = load() else {
        eprintln!("AC_INSTALL unset — skipped");
        return;
    };
    let mut mgr = gameplay(&d);
    let mut c = bind(&mgr);
    let apply = |mgr: &mut UiManager, moves: Vec<(u32, i32, i32)>| {
        for (element, x, y) in moves {
            let i = mgr.get_element(element).expect("token element");
            mgr.move_to(i, x, y);
        }
    };
    let centre_of = |mgr: &UiManager, element: u32| {
        let r = mgr.elements[mgr.get_element(element).expect("token element")].rect;
        (r.x as f32 + r.w as f32 / 2.0, r.y as f32 + r.h as f32 / 2.0)
    };

    apply(&mut mgr, c.update(180.0).expect("the first tick places"));
    let s = centre_of(&mgr, compass::elements::SOUTH);
    let n = centre_of(&mgr, compass::elements::NORTH);
    let e = centre_of(&mgr, compass::elements::EAST);
    let w = centre_of(&mgr, compass::elements::WEST);
    assert!(
        s.1 < n.1 && s.1 < e.1 && s.1 < w.1,
        "facing south, S is at the TOP: S {s:?} N {n:?} E {e:?} W {w:?}"
    );
    assert!(e.0 < s.0 && w.0 > s.0, "E to the left, W to the right");

    // A full turn: every token at screen bearing (β − heading) clockwise from
    // straight up. The tolerance is the `trunc` — one pixel at radius ~54 is
    // just over a degree.
    for h in (0..360).step_by(5) {
        let h = h as f32;
        c.invalidate();
        apply(&mut mgr, c.update(h).expect("invalidated"));
        for t in TOKENS {
            let (cx, cy) = centre_of(&mgr, t.element);
            let got = (cx - CENTRE.0)
                .atan2(CENTRE.1 - cy)
                .to_degrees()
                .rem_euclid(360.0);
            let want = (t.bearing - h).rem_euclid(360.0);
            let d = ((got - want + 180.0).rem_euclid(360.0) - 180.0).abs();
            assert!(d < 2.0, "{} at heading {h}: {got:.1} vs {want:.1}", t.name);
        }
    }

    // Back to north, and the ring is (within the truncation) the authored one.
    c.invalidate();
    apply(&mut mgr, c.update(0.0).expect("invalidated"));
    for (t, authored) in TOKENS
        .iter()
        .zip([rect(55, 1), rect(110, 55), rect(55, 110), rect(0, 55)])
    {
        let r = mgr.elements[mgr.get_element(t.element).expect("token")].rect;
        assert!(
            (r.x - authored.x).abs() <= 1 && (r.y - authored.y).abs() <= 1,
            "{} back at ({},{}) vs authored ({},{})",
            t.name,
            r.x,
            r.y,
            authored.x,
            authored.y
        );
    }
}

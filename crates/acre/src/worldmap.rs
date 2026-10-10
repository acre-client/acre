//! `gmMapUI` — the world map page of the World panel (F10), `ui/map.md` (A·R356), the parts that
//! need no App: the element ids, `s_rgLocations`, the date / time and coordinate texts, the
//! coordinate → pixel affine and the press → cell arithmetic. The wiring is `play::worldmap`.

use ac_dat::region::GameTime;
use ac_world::sky::GameClock;

/// `classic_map` (§2) — the layout the pin template is cloned from.
pub const LAYOUT: u32 = 0x2100_0026;
/// `m_pDateTimeText`.
pub const DATE_TIME: u32 = 0x1000_01EB;
/// `m_pMap` — the 257×267 image, parent of the dots and the pins.
pub const MAP: u32 = 0x1000_01EC;
/// `m_pPlayerLocationIcon` — the green 17×16 dot.
pub const PLAYER_DOT: u32 = 0x1000_01ED;
/// `m_pHouseLocationIcon` — the 8×8 house dot.
pub const HOUSE_DOT: u32 = 0x1000_01EE;
/// `m_pCoordinateText`.
pub const COORDS: u32 = 0x1000_01EF;
/// The pin template, `classic_map`'s second root (§4).
pub const PIN_TEMPLATE: u32 = 0x1000_01F0;
/// `UI_Map_MapX0` / `MapX1` / `MapY0` / `MapY1` on the map element (§2).
pub const MAP_X0: u32 = 0x1000_004E;
pub const MAP_X1: u32 = 0x1000_004F;
pub const MAP_Y0: u32 = 0x1000_0050;
pub const MAP_Y1: u32 = 0x1000_0051;
/// §1 item 4: `m_nextUpdate = cur_time + 5.0`.
pub const UPDATE_INTERVAL: f64 = 5.0;
/// §3.4: `HouseData.m_type` 4 — an apartment gets no dot.
pub const HOUSE_TYPE_APARTMENT: i32 = 4;
/// §5.2 item 2: `PlayerDesc::PlayerIsPSR`'s three `PropertyBool`s.
pub const BOOL_IS_ADMIN: u32 = 44;
pub const BOOL_IS_ARCH: u32 = 45;
pub const BOOL_IS_PSR: u32 = 97;

/// `m_boxMapMarkerArea` (§2 `PostInit`): (x0, y0, x1, y1) in the map element.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MarkerBox {
    pub x0: i32,
    pub y0: i32,
    pub x1: i32,
    pub y1: i32,
}

/// One `s_rgLocations` row (§4): the pin's box in the map element and its tooltip.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Location {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
    pub name: &'static str,
}

const fn loc(x: i32, y: i32, w: i32, h: i32, name: &'static str) -> Location {
    Location { x, y, w, h, name }
}

/// `gmMapUI::s_rgLocations` — the 53 rows, in table order (§4).
pub const LOCATIONS: [Location; 53] = [
    loc(178, 20, 11, 12, "Aerlinthe Island"),
    loc(18, 74, 5, 5, "Ahurenga"),
    loc(141, 166, 7, 6, "Al-Arqas"),
    loc(129, 121, 7, 6, "Al-Jalima"),
    loc(190, 88, 9, 8, "Arwic"),
    loc(19, 201, 7, 6, "Ayan Baqur"),
    loc(200, 190, 7, 6, "Baishi"),
    loc(184, 53, 5, 5, "Bandit Castle"),
    loc(34, 84, 5, 5, "Bluespire"),
    loc(44, 235, 5, 5, "Candeth Keep"),
    loc(180, 97, 9, 8, "Cragstone"),
    loc(91, 102, 5, 5, "Danby's Outpost"),
    loc(211, 138, 9, 8, "Dryreach"),
    loc(199, 106, 9, 8, "Eastham"),
    loc(56, 13, 5, 5, "Fiun Outpost"),
    loc(37, 127, 9, 8, "Fort Tethana"),
    loc(156, 94, 9, 8, "Glenden Wood"),
    loc(43, 79, 5, 5, "Greenspire"),
    loc(224, 177, 7, 6, "Hebian-to"),
    loc(164, 77, 9, 8, "Holtburg"),
    loc(182, 230, 7, 6, "Kara"),
    loc(155, 185, 7, 6, "Khayyaban"),
    loc(224, 218, 7, 6, "Kryst"),
    loc(212, 195, 7, 6, "Lin"),
    loc(159, 224, 5, 5, "Linvak Tukal"),
    loc(185, 126, 9, 8, "Lytelthorpe"),
    loc(235, 220, 7, 6, "MacNiall's Freehold"),
    loc(223, 203, 7, 6, "Mayoi"),
    loc(141, 53, 5, 5, "Mt Esper-Crater Village"),
    loc(224, 191, 7, 6, "Nanto"),
    loc(142, 46, 5, 5, "Neydisa"),
    loc(240, 128, 5, 5, "Oolutanga's Refuge"),
    loc(74, 79, 5, 5, "Plateau Village"),
    loc(148, 218, 7, 6, "Qalaba'r"),
    loc(26, 83, 5, 5, "Redspire"),
    loc(193, 114, 9, 8, "Rithwic"),
    loc(146, 133, 7, 6, "Samsur"),
    loc(50, 42, 5, 5, "Sanamar"),
    loc(195, 163, 7, 6, "Sawato"),
    loc(213, 171, 7, 6, "Shoushi"),
    loc(41, 25, 5, 5, "Silyun"),
    loc(6, 239, 15, 16, "Singularity Caul Island"),
    loc(100, 48, 5, 5, "Stonehold"),
    loc(32, 76, 5, 5, "Timaru"),
    loc(239, 163, 7, 6, "Tou-Tou"),
    loc(131, 148, 7, 6, "Tufa"),
    loc(112, 244, 5, 5, "Ulgrim's Island"),
    loc(159, 160, 7, 6, "Uziz"),
    loc(63, 203, 7, 6, "Wai Jhou"),
    loc(144, 181, 7, 6, "Xarabydun"),
    loc(175, 145, 7, 6, "Yanshi"),
    loc(121, 156, 7, 6, "Yaraq"),
    loc(123, 112, 7, 6, "Zaikhal"),
];

/// `InqPlayerCoords`' axis (§3.2 item 2, the radar's formula): `(l − 1024) × 0.1 + 0.5`, a double.
pub fn axis(l: u32) -> f64 {
    (f64::from(l) - 1024.0) * 0.1 + 0.5
}

/// §3.2 item 3: `%.1f%s, %.1f%s` of `(|ns|, h_ns, |ew|, h_ew)` — NS first, the letter empty on
/// an exact zero.
pub fn coord_text(ew: f64, ns: f64) -> String {
    let letter = |v: f64, neg: &'static str, pos: &'static str| {
        if v < 0.0 {
            neg
        } else if v > 0.0 {
            pos
        } else {
            ""
        }
    };
    format!(
        "{:.1}{}, {:.1}{}",
        ns.abs(),
        letter(ns, "S", "N"),
        ew.abs(),
        letter(ew, "W", "E")
    )
}

/// `PlaceMarkerOnMap(icon, ew, ns)` (§3.3): the icon's top-left in the map element.
pub fn place_marker(b: MarkerBox, icon_w: i32, icon_h: i32, ew: f64, ns: f64) -> (i32, i32) {
    let w = f64::from(b.x1 - b.x0 + 1);
    let h = f64::from(b.y1 - b.y0 + 1);
    let left = b.x0 - icon_w / 2 + ((10.0 * ew + 1024.0) * w / 2048.0).trunc() as i32;
    let top = b.y0 - icon_h / 2 + ((2047.0 - (10.0 * ns + 1024.0)) * h / 2048.0).trunc() as i32;
    (left, top)
}

/// §5.2 items 3–5: a press at `(px, py)` in the map element. `None` outside
/// `x0 ≤ px < x1, y0 ≤ py < y1` (nothing happens); otherwise the cell `lcoord_to_gid` makes
/// of `(lx, ly)`, **0** when either leaves 0…0x7F7 — sent anyway.
pub fn press_cell(b: MarkerBox, px: i32, py: i32) -> Option<u32> {
    if !(b.x0 <= px && px < b.x1 && b.y0 <= py && py < b.y1) {
        return None;
    }
    let lx = (px - b.x0) * 0x7FF / (b.x1 - b.x0);
    let ly = (b.y0 - py) * 0x7FF / (b.y1 - b.y0) + 0x7FF;
    if lx < 0 || ly < 0 {
        return Some(0);
    }
    Some(ac_types::position::lcoord_to_gid(lx as u32, ly as u32).unwrap_or(0))
}

/// `GameTime::GetDateTimeString` + `Update`'s join (§3.1): `Date: <date>\nTime: <time>`. With no
/// calendar (`None`) each part is one space.
pub fn date_time_text(calendar: Option<(&GameTime, &GameClock)>) -> String {
    let (date, time) = match calendar {
        Some((gt, c)) => (date_part(gt, c), time_part(gt, c)),
        None => (" ".to_string(), " ".to_string()),
    };
    format!("Date: {date}\nTime: {time}")
}

/// §3.1 item 2: `times_of_day[current_time_of_day]`'s name when under 30 characters, else one
/// space.
fn time_part(gt: &GameTime, c: &GameClock) -> String {
    match c.current_time_of_day.and_then(|i| gt.times_of_day.get(i)) {
        Some(t) if t.name.len() < 30 => t.name.clone(),
        _ => " ".to_string(),
    }
}

/// §3.1 item 3: `<season> <current_day − season.begin + 1>, <year> <year_spec>`, written only
/// when the four lengths + 9 are under 60, else one space.
fn date_part(gt: &GameTime, c: &GameClock) -> String {
    // [DERIVED — no season (a day before the first `begin`) is one space, like the other
    // failed arms; unreachable while the first season begins on day 0.]
    let Some(season) = c.current_season.and_then(|i| gt.seasons.get(i)) else {
        return " ".to_string();
    };
    let day = (c.current_day - season.begin + 1).to_string();
    let year = c.current_year.to_string();
    if season.name.len() + day.len() + year.len() + gt.year_spec.len() + 9 >= 60 {
        return " ".to_string();
    }
    format!("{} {day}, {year} {}", season.name, gt.year_spec)
}

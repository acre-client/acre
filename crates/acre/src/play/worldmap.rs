//! `gmMapUI` on the App — `ui/map.md` (A·R356, item MP1): `PostInit` (the marker box and the 53
//! pins), the visibility edge and the 5 s `Update` (date / time, coordinates + the green dot
//! outdoors only, the house dot), the two house notices, and the PSR / admin press → `0x00D6`.
//! The arithmetic is [`crate::worldmap`].

use crate::play::app::App;
use crate::worldmap as wm;

/// The panel's own state (`gmMapUI`'s members).
#[derive(Debug, Default)]
pub struct MapUi {
    /// `m_boxMapMarkerArea`, set by `PostInit` when the map exists.
    pub marker_box: Option<wm::MarkerBox>,
    /// `m_nextUpdate`.
    pub next_update: f64,
    /// Registered for global message 3 — the page is shown (§1 item 4).
    pub registered: bool,
    /// `m_HousePosition`: `(objcell_id, origin)`; a zeroed cell is the invalid position.
    pub house: (u32, [f32; 3]),
}

impl App {
    fn map_el(&self, id: u32) -> Option<usize> {
        self.ui.index_of(id)
    }

    /// `gmMapUI::PostInit` (§2): the marker box off the map's four `UI_Map_*` ints, then the 53
    /// pins (§4) — `CreateChildElement(map, 0x21000026, 0x100001F0)` → `MoveTo(x, y)` →
    /// `ResizeTo(w, h)` → `SetTooltip(name)`. The two house notices are [`App::map_update_house_data`]
    /// and [`App::map_failed_house_transaction`].
    pub fn map_post_init(&mut self) {
        let Some(map) = self.map_el(wm::MAP) else {
            self.log("gmMapUI::PostInit: no map element 0x100001EC");
            return;
        };
        let int = |app: &App, name: u32| match app.ui.gameplay.elements[map].inq_property(name) {
            Some(ac_dat::uilayout::PropValue::Integer(v)) => *v as i32,
            _ => 0,
        };
        let b = wm::MarkerBox {
            x0: int(self, wm::MAP_X0),
            y0: int(self, wm::MAP_Y0),
            x1: int(self, wm::MAP_X1),
            y1: int(self, wm::MAP_Y1),
        };
        self.map_ui.marker_box = Some(b);
        // The house dot is the same Button shape: its creation ran `UpdateState_`, which entered
        // state 1 — the one that hides its frame (`widgets.md` §4.4.3 item 8, item WG1).
        let Ok(desc) = self
            .ui
            .set
            .access_element(wm::LAYOUT, wm::PIN_TEMPLATE)
            .cloned()
        else {
            self.log("gmMapUI::PostInit: the pin template did not load — no pins");
            return;
        };
        let mut made = 0;
        for l in wm::LOCATIONS {
            let Ok(pin) = self
                .ui
                .gameplay
                .create_child_in(&self.ui.set, map, &desc, wm::LAYOUT)
            else {
                continue;
            };
            self.ui.gameplay.move_to(pin, l.x, l.y);
            self.ui
                .gameplay
                .resize_to(pin, l.w, l.h, ac_ui::tree::SizeBounds::default());
            self.ui.gameplay.elements[pin].set_tooltip(Some(l.name.to_string()));
            // The pin is a Button (type 0x01): its creation (`create_child_in`) ran `PostInit`'s
            // `UpdateState_`, which entered state 1 — the one that hides the green frame child
            // (`ui/widgets.md` §4.4.3 item 8, item WG1).
            made += 1;
        }
        self.log(&format!(
            "gmMapUI::PostInit: marker box ({}, {}, {}, {}), {made} pins",
            b.x0, b.y0, b.x1, b.y1
        ));
    }

    /// §1 item 4's `0x18` half: the show registers `gmMapUI` for global message 3 (and runs
    /// `Update` at once); the hide unregisters it (item FT1: with the visibility edges).
    pub fn map_visibility_edge(&mut self) {
        let shown = self
            .map_el(wm::MAP)
            .is_some_and(|m| self.ui.gameplay.is_shown(m));
        if shown == self.map_ui.registered {
            return;
        }
        self.map_ui.registered = shown;
        if shown {
            self.ui_register(crate::play::uitick::ClientListener::MapUi);
            self.map_update();
        } else {
            self.ui_unregister(crate::play::uitick::ClientListener::MapUi);
        }
    }

    /// §1 item 4's message-3 half, while registered: `Update` when `cur_time ≥ m_nextUpdate`.
    pub fn map_tick(&mut self) {
        if self.map_ui.registered && self.now() >= self.map_ui.next_update {
            self.map_update();
        }
    }

    /// `gmMapUI::Update` (§3): `m_nextUpdate = cur_time + 5` first, then the date / time text,
    /// the coordinates and the player dot (outdoors only), and the house dot.
    pub fn map_update(&mut self) {
        self.map_ui.next_update = self.now() + wm::UPDATE_INTERVAL;
        let text = {
            let region = self.dats.region();
            wm::date_time_text(Some((&region.game_time, &self.atmos.lscape_time.clock)))
        };
        if let Some(e) = self.map_el(wm::DATE_TIME) {
            self.map_set_text(e, text);
        }
        let (Some(coords), Some(dot)) = (self.map_el(wm::COORDS), self.map_el(wm::PLAYER_DOT))
        else {
            return;
        };
        let Some(b) = self.map_ui.marker_box else {
            return;
        };
        // Item LF5 — `ui/frontend.md` §3.6.5.3 item 6: before the player's create
        // `CPlayerSystem::IsOutside` answers false — the coordinate text blanked, the player
        // icon hidden; the date / time and the house marker run as usual.
        let cell = self.body_position().map(|p| p.objcell.raw());
        if let Some(cell) = cell.filter(|c| c & 0xFFFF < 0x100) {
            if let Some((lx, ly)) = ac_types::position::gid_to_lcoord(cell) {
                let (ew, ns) = (wm::axis(lx), wm::axis(ly));
                self.map_set_text(coords, wm::coord_text(ew, ns));
                self.map_place(dot, b, ew, ns);
            }
        } else {
            self.map_set_text(coords, String::new());
            self.ui.gameplay.set_visible(dot, false);
        }
        if let Some(house) = self.map_el(wm::HOUSE_DOT) {
            // [DERIVED — "the stored Position is valid" read as a non-zero cell: both
            // writers that invalidate it zero the cell (§3.4); the origin alone places it.]
            let lcoord = (self.map_ui.house.0 != 0)
                .then(|| {
                    let (cell, o) = self.map_ui.house;
                    ac_types::position::Position::unpack(
                        cell,
                        [o[0], o[1], o[2], 1.0, 0.0, 0.0, 0.0],
                    )
                })
                .flatten()
                .and_then(|p| p.outside_cell_id())
                .and_then(ac_types::position::gid_to_lcoord);
            match lcoord {
                Some((lx, ly)) => self.map_place(house, b, wm::axis(lx), wm::axis(ly)),
                None => self.ui.gameplay.set_visible(house, false),
            }
        }
    }

    /// `PlaceMarkerOnMap` (§3.3): `MoveTo(left, top)` + `SetVisible(1)`.
    fn map_place(&mut self, icon: usize, b: wm::MarkerBox, ew: f64, ns: f64) {
        let r = self.ui.gameplay.elements[icon].rect;
        let (left, top) = wm::place_marker(b, r.w, r.h, ew, ns);
        self.ui.gameplay.move_to(icon, left, top);
        self.ui.gameplay.set_visible(icon, true);
    }

    /// `SetText` only when the text differs from what the element holds (§3.1 item 4, §3.2 item 3).
    fn map_set_text(&mut self, e: usize, text: String) {
        if self.text_fields.fields.get(&e).map(|f| f.text.as_str()) == Some(text.as_str()) {
            return;
        }
        self.set_field_text(e, text);
    }

    /// `RecvNotice_UpdateHouseData` (§3.4): an apartment zeroes the stored cell, any other type
    /// copies `m_pos`. The dot moves at the next `Update`.
    pub fn map_update_house_data(&mut self, d: &ac_proto::interactevents::HouseData) {
        self.map_ui.house = if d.house_type == wm::HOUSE_TYPE_APARTMENT {
            (0, [0.0; 3])
        } else {
            (d.position.objcell.raw(), d.position.origin)
        };
        self.log(&format!(
            "<- 0x0225 HouseData type {} at {:#010x} — the map's house position {:#010x}",
            d.house_type,
            d.position.objcell.raw(),
            self.map_ui.house.0
        ));
    }

    /// `RecvNotice_FailedHouseTransaction` (§3.4): the stored position zeroed.
    pub fn map_failed_house_transaction(&mut self) {
        self.map_ui.house = (0, [0.0; 3]);
    }

    /// `gmMapUI::ListenToElementMessage`'s `0x1C` arm (§5.2): a press — any button — on any
    /// element of the map's subtree. Not a PSR → nothing. Outside the marker box → nothing.
    /// Otherwise `0x00D6 {"", cell, (10, 10, 0), heading 0}`, and nothing on the client side.
    /// Returns whether the press was the map's.
    pub fn map_press(&mut self, element: usize) -> bool {
        let Some(map) = self.map_el(wm::MAP) else {
            return false;
        };
        if element != map && !self.ui.gameplay.is_descendant(element, map) {
            return false;
        }
        if !self.player_is_psr() {
            return true;
        }
        let Some(b) = self.map_ui.marker_box else {
            return true;
        };
        let r = self.ui.gameplay.abs_rect(map);
        let (px, py) = (self.cursor.0 as i32 - r.x, self.cursor.1 as i32 - r.y);
        let Some(cell) = wm::press_cell(b, px, py) else {
            return true;
        };
        let action = ac_proto::outbound::ActionPayload::AdvocateTeleport {
            target: ac_proto::wire::PString(Vec::new()),
            position: ac_proto::outbound::Position {
                objcell: ac_types::LandcellId(cell),
                origin: [10.0, 10.0, 0.0],
                quat: [1.0, 0.0, 0.0, -0.0],
            },
        };
        let step = self.session.send_action(&action);
        let _ = self.emit(&step);
        self.log(&format!(
            "-> 0x00D6 Advocate_Teleport: map pixel ({px}, {py}) → cell {cell:#010x}"
        ));
        true
    }

    /// `PlayerDesc::PlayerIsPSR` (`ui/map.md` §5.2 item 2): Bool 44 `IsAdmin` or 45 `IsArch`
    /// (`PlayerIsPSRLead`) or 97 `IsPsr`, off the player's own qualities. Also the
    /// inscription's gate (`panels.md` §6.25.9 items 1–2).
    pub fn player_is_psr(&self) -> bool {
        let me = self.session.player_id().map(|i| i.0).unwrap_or(0);
        self.session.qualities().get(me).is_some_and(|o| {
            let b = &o.qualities.base.props.bools;
            [wm::BOOL_IS_ADMIN, wm::BOOL_IS_ARCH, wm::BOOL_IS_PSR]
                .iter()
                .any(|id| b.get(id).copied().unwrap_or(0) != 0)
        })
    }
}

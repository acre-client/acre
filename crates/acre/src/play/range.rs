//! **Item SL2** — the play layer's half of `CPlayerSystem`'s object-range-handler machine
//! (`ui/panels.md` §6.21.5.1): the per-frame sweep and its dispatch, the selection's
//! registrant (`RecvNotice_SetSelectedItem`) and exit (`OnObjectRangeExit`), and
//! `CPhysicsPart::selected_object_in_view` — set by the world draw, cleared by the hover
//! pick. The list itself is [`crate::rangecheck`].

use crate::play::app::App;
use crate::rangecheck::{objects_in_range, RangeBody, RangeFire, RangeHandler};

/// `CHECK_SELECTED_OBJECT_INTERVAL` (§6.21.5.1 item 5).
pub const CHECK_SELECTED_OBJECT_INTERVAL: f64 = 1.0;
/// `RADAR_OUTDOOR_RADIUS` (§6.21.5.1 item 5).
pub const RADAR_OUTDOOR_RADIUS: f64 = 75.0;
/// `RADAR_INDOOR_RADIUS` (§6.21.5.1 item 5).
pub const RADAR_INDOOR_RADIUS: f64 = 25.0;

impl App {
    /// `CPlayerSystem::CalculateObjectRangeChecks` (§6.21.5.1 item 3) — once per frame,
    /// ahead of the frame's UI tick and world draw, then each fire to its handler.
    pub fn calculate_object_range_checks(&mut self) {
        let now = self.now();
        let player = self.player_range_body();
        let mut list = std::mem::take(&mut self.range_checks);
        let fires = list.sweep(now, |n| {
            let object = self.range_body(n.object_id);
            objects_in_range(object, player, n.range, n.use_radii, n.ignore_z_delta)
        });
        self.range_checks = list;
        for f in fires {
            match f {
                RangeFire::Exit(RangeHandler::Selection, id) => self.on_object_range_exit(id),
                RangeFire::Exit(RangeHandler::Trade, id) => self.trade_range_exit(id),
                RangeFire::Exit(RangeHandler::Vendor, id) => self.vendor_range_exit(id),
                RangeFire::Exit(RangeHandler::Ground, id) => self.ground_range_exit(id),
                RangeFire::Exit(RangeHandler::Slumlord, id) => self.slumlord_range_exit(id),
                RangeFire::Exit(RangeHandler::Book, id) => self.book_range_exit(id),
                // `OnObjectRangeTimeout` — the base body is an empty `RET 4` and neither
                // registrant overrides it (both pass `timeOut 0`).
                RangeFire::Timeout(_, _) => {}
            }
        }
    }

    /// The player's physics object (`CPlayerSystem+0x1E8`): the driver's body, with its
    /// part array's radius / height ([`App::part_array_cylinder`]).
    fn player_range_body(&mut self) -> Option<RangeBody> {
        let me = self.session.player_id()?.0;
        let (radius, height) = self.part_array_cylinder(me);
        Some(RangeBody {
            position: self.body_position()?,
            radius,
            height,
        })
    }

    /// `CPartArray::GetRadius` / `GetHeight` (`physics/movement.md` §3.11(c)): the Setup's
    /// bounding-cylinder `radius` / `height` × the object's scale, 0.0 with no part array
    /// (no drawn Setup here). Only the cylinder arm reads it — the trade watch (TR1); the
    /// selection's `ignoreZDelta` arm reads neither.
    pub fn part_array_cylinder(&mut self, id: u32) -> (f32, f32) {
        self.part_array_of(id).map_or((0.0, 0.0), |p| {
            (p.setup_radius * p.scale, p.setup_height * p.scale)
        })
    }

    /// The object's `CPartArray` dimensions — its drawn Setup's bounding-cylinder
    /// `radius` / `height` and its scale — or `None` with no drawn Setup (item MV1: the
    /// same read [`App::part_array_cylinder`] multiplies out).
    pub fn part_array_of(&mut self, id: u32) -> Option<ac_physics::object::PartArray> {
        let (setup, scale) = self
            .dyn_entries
            .iter()
            .find(|e| e.gid == id)
            .map(|e| (e.setup, e.scale))?;
        let s = self.dats.setup(ac_types::DataId::new(setup))?;
        Some(ac_physics::object::PartArray {
            setup_radius: s.radius,
            setup_height: s.height,
            scale,
        })
    }

    /// `CObjectMaint::GetObjectA(id)`'s `m_position`: the drawn object's
    /// ([`App::selection_position_of`], the §6.9.6 canon), else the directory's — the
    /// physics object outlives the draw until its delete (§6.21.5.1 item 8) — else
    /// missing. Radius and height are 0: only the selection registers, and it passes
    /// `ignoreZDelta = 1`, whose arm reads neither.
    fn range_body(&mut self, id: u32) -> Option<RangeBody> {
        let (position, _) = self.physics_position_of(id)?;
        let (radius, height) = self.part_array_cylinder(id);
        Some(RangeBody {
            position,
            radius,
            height,
        })
    }

    /// **Item PK1 — the physics object's `m_position`** (§6.21.5.1 item 4: both ends are
    /// looked up in the PHYSICS object table): a wielded child's is `UpdateChild`'s frame
    /// ([`App::selection_position_of`]'s child arm); a tracked creature's is her sim's
    /// ([`crate::motions::Motions::position`] — the same one `MoveToObject` aims at,
    /// `play::net::movement_target`); anything else stands at its last wire `Position`.
    /// Never the drawn entry's frame, which only moves at the dynamics beat. The `&str`
    /// names the source.
    pub fn physics_position_of(
        &mut self,
        id: u32,
    ) -> Option<(ac_types::position::Position, &'static str)> {
        let child = self
            .session
            .inventory()
            .get(id)
            .is_some_and(|n| n.parent.is_some());
        if child {
            return self.selection_position_of(id).map(|p| (p, "UpdateChild"));
        }
        // Item PP1: the one `m_position` source (a tracked creature's sim).
        if self.motions.position(id).is_some() {
            return self.object_m_position(id).map(|p| (p, "sim"));
        }
        self.session
            .objects()
            .find(|o| o.gid.0 == id)
            .and_then(|o| o.position)
            .map(|p| (crate::scene::placed_position(&p), "wire"))
    }

    /// The Ground exit's measurement (item PK1): `d`, both origins, both radii and the
    /// object's position source, as the sweep that fired it saw them.
    pub fn ground_exit_measure(&mut self, id: u32) -> String {
        let src = self.physics_position_of(id).map_or("none", |(_, s)| s);
        let (o, p) = (self.range_body(id), self.player_range_body());
        match (o, p) {
            (Some(o), Some(p)) => format!(
                "d {:.3} m; object {:#010x} {:?} r {:.3} h {:.3} ({src}); player {:#010x} {:?} r {:.3} h {:.3}",
                crate::rangecheck::cylinder_distance(o, p),
                o.position.objcell.raw(),
                o.position.frame.origin,
                o.radius,
                o.height,
                p.position.objcell.raw(),
                p.position.frame.origin,
                p.radius,
                p.height,
            ),
            _ => format!("a side is missing from the physics table ({src})"),
        }
    }

    /// `SmartBox::is_player_outside` — the player's cell word & 0xFFFF < 0x100.
    fn player_is_outside(&self) -> bool {
        // Item LF5 — `ui/frontend.md` §3.6.5.3 item 6: no player → `is_player_outside` = 0.
        self.body_position()
            .is_some_and(|p| p.objcell.raw() & 0xFFFF < 0x100)
    }

    /// The selection's registration (§6.21.5.1 item 5 step 4 and item 6's re-register):
    /// 2-D (`ignoreZDelta = 1`, `useRadii = 1`), `timeOut 0`, the radius chosen by where
    /// the PLAYER stands now.
    fn register_selection_watch(&mut self, id: u32) {
        let range = if self.player_is_outside() {
            RADAR_OUTDOOR_RADIUS
        } else {
            RADAR_INDOOR_RADIUS
        };
        let now = self.now();
        self.range_checks.register(
            RangeHandler::Selection,
            id,
            range,
            true,
            true,
            CHECK_SELECTED_OBJECT_INTERVAL,
            0.0,
            now,
        );
    }

    /// `CPlayerSystem::RecvNotice_SetSelectedItem(old, new)` (§6.21.5.1 item 5), reached
    /// from `SetSelectedObject` step 5 (`GenItemHolder::SetSelectedItem_s`) — every change
    /// of the selection, `Remove`'s retirement included.
    pub fn player_system_set_selected_item(&mut self, old: u32, new: u32) {
        // 1. the previous selection stops being watched.
        self.range_checks.unregister(RangeHandler::Selection, old);
        // 2. no weenie (including `new == 0`) → return; the in-view id is NOT updated.
        let model = self.session.inventory();
        if new == 0 || model.get(new).is_none() {
            return;
        }
        // 3. only a WORLD object is watched: not the player's, not the open ground
        //    container's (`ClientUISystem+0x18`, `Session::ground_object` — item SL3: the
        //    corpse's items were watched, found no position, and were cleared at the first
        //    1 s test), not the open vendor's (`+0x20`); the trade partner's skips to 5.
        let ground = self.session.ground_object();
        let vendor = self.session.vendor_model().vendor().unwrap_or(0);
        let partner = self.session.trade_window().map_or(0, |t| t.trade.partner);
        let owned_by = |owner: u32| owner != 0 && model.owned_by_object(new, owner);
        let watch = !model.owned_by_player(new)
            && !owned_by(ground)
            && !owned_by(vendor)
            && !owned_by(partner);
        // 4.
        if watch {
            self.register_selection_watch(new);
        }
        // 5. `SmartBox::set_selected_object_id(new)`.
        self.viewcone_check_object_id = new;
    }

    /// `CPlayerSystem::OnObjectRangeExit(id)` (§6.21.5.1 item 6): a stale node → nothing;
    /// still drawn on the last frame → keep and watch again; else §6.21.5's retirement.
    fn on_object_range_exit(&mut self, id: u32) {
        if self.selected.as_ref().map(|(g, _)| *g) != Some(id) {
            return;
        }
        if self.selected_object_in_view {
            self.log(&format!(
                "selection {id:#010x} out of range but drawn — kept (§6.21.5.1 item 6)"
            ));
            self.register_selection_watch(id);
        } else {
            self.log(&format!(
                "selection {id:#010x} out of range and not drawn — cleared (§6.21.5.1 item 6)"
            ));
            self.set_selected(None);
        }
    }
}

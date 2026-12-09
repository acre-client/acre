//! Item EXT1 — the App's side of the extension seams (`crate::ext`): where each seam is
//! met in the frame, and the one place an [`Action`] becomes a call on the player's path.

use crate::ext::{Action, Delivered, Extensions, Frame, Lane, NoExtensions};
use crate::play::app::App;

impl App {
    /// Take the box out for a call that also needs `&self` / `&mut self` elsewhere. A
    /// zero-sized `NoExtensions` stands in; no allocation.
    fn ext_take(&mut self) -> Box<dyn Extensions> {
        std::mem::replace(&mut self.ext, Box::new(NoExtensions))
    }

    /// Seam 1, after `net_step`'s hearers: every delivered blob, then the step's events.
    pub fn ext_after_step(&mut self, step: &crate::Step) {
        after_step(&mut *self.ext, step);
    }

    /// Seam 2 + 3, once per frame after the world tick: the view, then the actions.
    pub fn ext_tick(&mut self) {
        let frame = Frame {
            now: self.now(),
            frame_ms: self.frame_ms,
            body: self.driver.is_some(),
        };
        let mut ext = self.ext_take();
        let mut actions = Vec::new();
        ext.tick(&*self, &frame, &mut actions);
        self.ext = ext;
        for action in actions {
            if let Err(why) = self.perform(&action) {
                self.ext.refused(&action, why);
            }
        }
    }

    /// Item EXT29: the host's last look before the player leaves the world (the log-off or the
    /// quit). Its actions are not run: the world is going.
    pub fn ext_leaving_world(&mut self) {
        let mut ext = self.ext_take();
        ext.leaving_world(&*self);
        self.ext = ext;
    }

    /// Seam 3: one action onto the player's own path. `Err` only where the path reports a
    /// refusal by its return value; a path that prints its own refusal line returns `Ok`.
    fn perform(&mut self, action: &Action) -> Result<(), &'static str> {
        match action {
            Action::Select(sel) => self.set_selected(*sel),
            Action::SelectionAction(name) => {
                if !self.selection_action(name) {
                    return Err("no such selection action");
                }
            }
            Action::CombatMode(mode) => self.set_combat_mode_ui(*mode),
            Action::CombatAction { action, start } => {
                if !self.combat_action(*action, *start) {
                    return Err("not a combat action");
                }
            }
            Action::GameAction(id) => {
                if !self.game_action(*id) {
                    return Err("no element registered for this action");
                }
            }
            Action::SpellbarCast => self.spellbar_cast(),
            Action::Use(object) => self.use_object(*object),
            Action::UseOn { source, target } => self.use_object_with(*source, Some(*target)),
            Action::PickUpSelected => self.pick_up_selected(),
            Action::DropSelected => self.selection_place_in_3d(false),
            Action::GiveSelected => self.selection_place_in_3d(true),
            Action::MoveSelectedToMainPack => self.move_selected_to_main_pack(),
            Action::MoveItem {
                item,
                container,
                placement,
            } => {
                if !self.move_item(*item, *container, *placement) {
                    return Err("the move was refused or nothing was sent");
                }
            }
            Action::Salvage { tool, items } => {
                if self.salvage_items(*tool, items) == 0 {
                    return Err("no item passed the salvage panel's law, nothing was sent");
                }
            }
            Action::MoveKey { key, down } => {
                let Some(id) = self.ui.actions.id_for(key.action_name()) else {
                    return Err("the keymap has no such movement action");
                };
                match key {
                    crate::ext::MoveKey::Forward => self.host_keys[0] = *down,
                    crate::ext::MoveKey::TurnLeft => self.host_keys[1] = *down,
                    crate::ext::MoveKey::TurnRight => self.host_keys[2] = *down,
                    _ => {}
                }
                // Item EXT9KEYS: a mouse turn owns the turn slot while it runs (render/camera.md
                // §3.5 arm 3; `MoveKeys::apply_to`), and only `StopDrift` clears it — which never
                // comes while the window is unfocused or hidden. A stale one turned the body
                // clockwise at the mouse-turn speed whatever turn key the host held, and made
                // Forward a sidestep (the owner's hive route, 2026-12-05). A host's key press
                // takes the slot back: the stale mouse turn is dropped. The player's own mouse
                // path is unchanged.
                if *down && self.keys.mouse_turn.take().is_some() {
                    self.log(
                        "ext: a stale mouse turn dropped by the host's movement key (EXT9KEYS)",
                    );
                }
                self.movement_action(id, *down);
            }
            Action::MoveToPosition {
                objcell,
                origin,
                stop_distance,
            } => {
                if !self.host_move_to(*objcell, *origin, *stop_distance) {
                    return Err("no body to move");
                }
            }
            Action::StopMoveTo => self.host_stop_move_to(),
            Action::AttackPower(p) => self.set_attack_power(*p),
            Action::AttackHeight(h) => self.attack_height_press(*h),
            Action::AttackRelease => self.attack_release(),
            Action::MergeStack { from, to } => {
                if !self.merge_stack(*from, *to) {
                    return Err("the merge was refused or nothing was sent");
                }
            }
            Action::Wield { item, offhand } => {
                if !self.wield_item(*item, *offhand) {
                    return Err("the wield was refused or nothing was sent");
                }
            }
            Action::Examine(object) => self.examine_object(*object),
            Action::VendorBuy(object) => {
                if !self.vendor_buy_single(*object) {
                    return Err("the vendor did not take the buy");
                }
            }
            Action::VendorBuyAmount { object, amount } => {
                if !self.vendor_buy_n(*object, i32::try_from(*amount).unwrap_or(i32::MAX)) {
                    return Err("the vendor did not take the buy");
                }
            }
            Action::VendorBuyAll => self.vendor_buy_all(),
            Action::VendorAddToSell(item) => self.vendor_add_to_sell(*item),
            Action::VendorSell(object) => self.vendor_sell_item(*object),
            Action::VendorSellAll => self.vendor_sell_all(),
            Action::SetPlayerOption { option, value } => self.set_option(*option, *value),
            Action::BackgroundPace { fps } => self.device.set_background_pace(*fps),
            Action::VendorSellAmount { item, amount } => {
                if !self.vendor_sell_amount(*item, *amount) {
                    return Err("no vendor open, or the item is not ours to sell");
                }
            }
            Action::SetMarkers { lines, points } => {
                self.markers.lines.clone_from(lines);
                self.markers.points.clone_from(points);
            }
            Action::GroundPanelHide => self.ground_panel_hide(),
            Action::Chat { text, window } => self.on_chat_command(text, *window),
            Action::TurnToHeading { heading } => match self.driver.as_mut() {
                Some(d) => d.turn_to_heading(*heading),
                None => return Err("no player body yet"),
            },
            Action::Canvas { element, items } => {
                if *element >= self.ui.gameplay.elements.len() {
                    return Err("no such element in the gameplay tree");
                }
                self.ui.gameplay.set_canvas(*element, items.clone());
            }
            Action::HostDraw(frame) => self.host_draw.frame = Some(frame.clone()),
            Action::HostTexture(t) => self.host_draw.pending.push(t.clone()),
            Action::SetHeading { heading } => match self.driver.as_mut() {
                Some(d) => d.set_heading(*heading),
                None => return Err("no player body yet"),
            },
            Action::QueryHealth(object) => {
                // The selection's own path (`send_well_queries`): the combat model's query, then
                // the one wire path.
                let a = self
                    .session
                    .combat_mut()
                    .query_health((*object != 0).then_some(ac_types::ObjectId(*object)));
                let _ = self.session.send_combat_action(&a);
            }
            Action::ChatPrint {
                text,
                chat_type,
                window,
            } => self.add_text_to_scroll(text, *chat_type, *window),
            Action::KeepAwake => self.last_input_event = self.now(),
            Action::WindowVisible { window, visible } => self.set_window_visible(*window, *visible),
            Action::UiText { element, text } => {
                if *element >= self.ui.gameplay.elements.len() {
                    return Err("no such element");
                }
                let Some(tp) = ac_ui::draw::TextProps::from_master(&self.ui.mp) else {
                    return Err("no text property in the master table");
                };
                self.ui.gameplay.set_text(*element, tp.entry, text);
            }
            Action::UiState { element, state } => {
                if *element >= self.ui.gameplay.elements.len() {
                    return Err("no such element");
                }
                self.ui.gameplay.set_state(*element, *state);
            }
            Action::UiMove { element, x, y } => {
                if *element >= self.ui.gameplay.elements.len() {
                    return Err("no such element");
                }
                self.ui.gameplay.move_to(*element, *x, *y);
            }
            Action::UiVisible { element, visible } => {
                if *element >= self.ui.gameplay.elements.len() {
                    return Err("no such element");
                }
                self.ui.gameplay.set_visible(*element, *visible);
            }
            Action::AskText {
                tag,
                prompt,
                initial,
            } => self.host_ask_text(*tag, prompt, initial)?,
            Action::AskChoice {
                tag,
                prompt,
                items,
                pick,
            } => self.host_ask_choice(*tag, prompt, items.clone(), *pick)?,
            Action::UiMeter { element, level } => {
                if *element >= self.ui.gameplay.elements.len() {
                    return Err("no such element");
                }
                self.ui
                    .gameplay
                    .set_meter_position(*element, level.clamp(0.0, 1.0));
            }
            Action::UiSize { element, w, h } => {
                if *element >= self.ui.gameplay.elements.len() {
                    return Err("no such element");
                }
                let mut r = self.ui.gameplay.elements[*element].rect;
                (r.w, r.h) = ((*w).max(1), (*h).max(1));
                self.ui.gameplay.set_box(*element, r);
            }
            Action::Cast { spell, target } => {
                self.cast_spell(*spell, target.map(ac_types::ObjectId));
            }
            Action::Appraise(object) => self.appraise_quietly(*object),
            Action::ShowOsWindow(visible) => self.set_os_window_visible(*visible),
            Action::Quit => {
                self.quit_from_gameplay();
                for out in self.session.logoff() {
                    let _ = crate::play::net::send(&self.socket, out.to, &out.datagram);
                }
                crate::play::consolelog::exit(0);
            }
        }
        Ok(())
    }

    /// Item EXT2: the OS window shown or hidden on the host's request. Hidden, the frame
    /// still runs the network, the world and the UI's dirty paint, and skips the draw and the
    /// present (`App::frame`); shown again, the whole root is repainted.
    pub fn set_os_window_visible(&mut self, visible: bool) {
        if self.os_window_hidden == !visible {
            return;
        }
        if let Some(g) = &self.gfx {
            g.window.set_visible(visible);
        }
        self.os_window_hidden = !visible;
        if visible {
            let root = self.ui.gameplay_root;
            self.ui.gameplay.make_root_dirty_here(root);
        }
        self.log(&format!(
            "extensions: the OS window {} (EXT2)",
            if visible { "shown" } else { "hidden" }
        ));
    }

    /// Seam 4, once, at the end of `build_app`.
    pub fn ext_ui_built(&mut self) {
        let mut ext = self.ext_take();
        ext.ui_built(&mut self.ui);
        self.ext = ext;
    }

    /// Seam 4: the status overlay's host rows (empty for the vanilla binary).
    pub fn ext_status_lines(&mut self) -> Vec<String> {
        let mut rows = Vec::new();
        self.ext.status_lines(&mut rows);
        rows
    }

    /// Seam 5: a window input event, before the client. Only input kinds are offered;
    /// redraw, close, resize and focus events are the client's alone.
    pub fn ext_input(&mut self, event: &winit::event::WindowEvent) -> bool {
        use winit::event::WindowEvent as W;
        match event {
            W::KeyboardInput { .. }
            | W::MouseInput { .. }
            | W::MouseWheel { .. }
            | W::CursorMoved { .. }
            | W::ModifiersChanged(_) => self.ext.input(event),
            _ => false,
        }
    }
}

/// Seam 1 for either screen: every delivered blob in order, then the step's events.
pub fn after_step(ext: &mut dyn Extensions, step: &crate::Step) {
    for (queue, blob) in &step.delivered {
        let lane = if *queue == 10 {
            Lane::Object
        } else {
            Lane::Login
        };
        ext.delivered(&Delivered { lane, blob });
    }
    if !step.events.is_empty() {
        ext.events(&step.events);
    }
}

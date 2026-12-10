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

    /// Item EXT33: the host's ambient floor over the frame's sky ambient (per channel, the larger
    /// of the two), and the pair recorded for [`App::ambient_drawn`]. A floor of 0 leaves the
    /// client's value bit-exact.
    pub(crate) fn apply_host_ambient_floor(&mut self, sky: &mut ac_render::statics::SkyParams) {
        let pack = |c: [f32; 3]| {
            let b = c.map(|v| (v.clamp(0.0, 1.0) * 255.0).round() as u32);
            0xFF00_0000 | (b[0] << 16) | (b[1] << 8) | b[2]
        };
        let client = pack(sky.ambient);
        let f = self.host_ambient_floor;
        if f != 0 {
            // [DERIVED — host seam: EXT33, a floor under the world ambient (RynthCore's
            // SetAmbientLightFloor); retail draws D3DRS_AMBIENT as the client sets it.]
            let floor = [(f >> 16) & 0xFF, (f >> 8) & 0xFF, f & 0xFF].map(|b| b as f32 / 255.0);
            for (a, fl) in sky.ambient.iter_mut().zip(floor) {
                *a = a.max(fl);
            }
        }
        self.ambient_drawn = Some((client, pack(sky.ambient)));
    }

    /// Item EXT33: a world point (`objcell`, cell-local `origin`) on the screen, in window pixels,
    /// projected as the markers project (`markers::MarkerView::project`, the last drawn frame's
    /// viewer, matrix and 3-D viewport); `None` before a world frame or behind the eye.
    pub fn project_world(&self, objcell: u32, origin: [f32; 3]) -> Option<[f32; 2]> {
        let (viewer, base) = self.view_snapshot.as_ref()?;
        let (x, y, w, h) = *base;
        crate::markers::MarkerView {
            viewer,
            view_proj: self.view_proj,
            viewport: (x as f32, y as f32, w as f32, h as f32),
        }
        .project(crate::ext::MarkerPos { objcell, origin })
    }

    /// Item EXT33: end an item drag with no placement — the gesture's own release with nothing
    /// under it: the hover and the ghost cleared, the item no longer waiting. Nothing is sent and
    /// no shortcut is removed.
    pub(crate) fn abandon_item_drag(&mut self) -> bool {
        // [DERIVED — host seam: EXT33, RynthCore's DropTarget lets go of a drag over its own window;
        // the player's release always lands somewhere (a cell, a panel, the 3-D view).]
        self.drag_hover = None;
        self.item_notice();
        let Some(drag) = self.drag.take() else {
            return false;
        };
        self.doll_drag_over = false;
        self.item_ghost_hold();
        if drag.active && !drag.icon.is_alias() {
            self.set_waiting(drag.object, false);
        }
        true
    }

    /// Item EXT33: `CreateShortcutToItem(object, slot, allowPickup = 0, quiet = 0)` by id — the
    /// shortcut key's own eligibility law and refusal lines (`ui/panels.md` §6.22.4), no pickup
    /// of an item the player does not own.
    fn host_set_shortcut(&mut self, slot: i32, object: u32) -> Result<(), &'static str> {
        // [DERIVED — host seam: EXT33, a shortcut by id into a named slot (RynthCore's ShortcutAction
        // Set); the player's are the shortcut key on the selection and the drop on a well.]
        if !(0..crate::panels::shortcuts::SLOTS as i32).contains(&slot) {
            return Err("no such shortcut slot");
        }
        if self.session.inventory().get(object).is_none() {
            return Err("no such item");
        }
        let player = self.session.player_id().map(|i| i.0).unwrap_or(0);
        let item_type = self
            .session
            .objects()
            .find(|o| o.gid.0 == object)
            .map(|o| o.object_type)
            .unwrap_or(0);
        let vendor = self.session.vendor_model().vendor();
        let (bitfield, container) = self
            .session
            .inventory()
            .get(object)
            .map(|n| (self.session.object_bitfield(object), n.weenie.container_id))
            .unwrap_or((0, 0));
        if !crate::panels::shortcuts::is_shortcut_eligible(
            object, player, item_type, bitfield, container, vendor,
        ) {
            let line = self.fill_refusal(crate::panels::shortcuts::CANNOT_SHORTCUT, object);
            self.add_text_to_scroll(&line, 0x1A, 0);
            return Err("the item cannot be a shortcut");
        }
        if !self.owned_by_player(object) {
            return Err("the player does not own the item (no pickup)");
        }
        let Some(desc) = self.session.player_description() else {
            return Err("no player description yet");
        };
        match crate::panels::shortcuts::create_shortcut_to_item(&desc.module, object, Some(slot)) {
            Ok(changes) => {
                self.apply_shortcut_changes(&changes);
                Ok(())
            }
            Err(m) => {
                let line = self.fill_refusal(m, object);
                self.add_text_to_scroll(&line, 0x1A, 0);
                Err("the toolbar refused the shortcut")
            }
        }
    }

    /// Item EXT33: `RemoveShortcut(slot)` — `0x019D` and the local removal; nothing when the slot
    /// is empty.
    /// [DERIVED — host seam: EXT33, a host's key binding through the keyboard panel's own
    /// SetBinding / EraseBinding (§6.33.7–6.33.8); the player binds keys in the panel.]
    fn host_bind_key(
        &mut self,
        map: u32,
        action: u32,
        qc: ac_ui::keymap::QualifiedControl,
        bind: bool,
    ) -> Result<(), &'static str> {
        use ac_ui::keymap::panel;
        let ui = &mut self.ui;
        let am = ui.action_map.as_ref().ok_or("no action map loaded")?;
        if am.row(map, action).is_none() {
            return Err("the action is not in that input map");
        }
        let current = ui.keymap.find_keys_for_action(action, map);
        let mut row = panel::Row {
            map,
            action,
            class: 0,
            name: 0,
            description: 0,
            current: current.clone(),
            saved: current,
            defaults: Vec::new(),
        };
        if bind {
            let set = panel::conflict_set(&ui.keymap, am, map, qc);
            if matches!(panel::verdict(am, set), panel::Verdict::Refuse) {
                return Err("the key is held by an action that cannot be rebound");
            }
            let at = row.current.len() as i32;
            panel::set_binding(&mut ui.keymap, am, &mut row, qc, at);
        } else {
            let Some(i) = row.current.iter().position(|c| *c == qc) else {
                return Err("the key is not bound to that action");
            };
            panel::erase_binding(&mut ui.keymap, am, &mut row, i);
        }
        self.kb_refresh_holding(qc);
        Ok(())
    }

    fn host_clear_shortcut(&mut self, slot: i32) -> Result<(), &'static str> {
        let held = self
            .session
            .player_description()
            .and_then(|d| crate::panels::shortcuts::object_in(&d.module, slot))
            .is_some();
        if !held {
            return Err("the shortcut slot is empty");
        }
        self.apply_shortcut_changes(&[crate::panels::shortcuts::Change::Remove { index: slot }]);
        Ok(())
    }

    /// Item EXT33: one trade verb ([`crate::ext::HostTradeOp`]).
    fn host_trade(&mut self, op: crate::ext::HostTradeOp) -> Result<(), &'static str> {
        use crate::ext::HostTradeOp as O;
        use ac_proto::trade::TradeAction as T;
        // [DERIVED — host seam: EXT33, RynthCore's CM_Trade events sent as they are — no peace-mode
        // check on open (§3.16.2's AttemptToOpenTradeNegotiations) and no container expansion on add.]
        let action = match op {
            O::Open { partner } => T::Open {
                partner: ac_types::ObjectId(partner),
            },
            O::Add { item, slot } => T::Add {
                item: ac_types::ObjectId(item),
                slot,
            },
            O::Reset => T::Reset,
            O::Close => T::Close,
            O::Accept => match self.session.trade_window_mut() {
                Some(w) => w.accept_trade(),
                None => return Err("no trade is open"),
            },
            O::Decline => match self.session.trade_window_mut() {
                Some(w) => w.decline(),
                None => return Err("no trade is open"),
            },
        };
        let step = self.session.send_trade_action(&action);
        let _ = self.emit(&step);
        self.log(&format!("-> {op:?} (host, EXT33)"));
        Ok(())
    }

    /// Item EXT33: a server yes/no question offered to the host before the client's dialog.
    /// `true` = the host answered it (no dialog).
    pub(crate) fn host_answers_confirmation(
        &mut self,
        kind: i32,
        context: u32,
        text: &str,
    ) -> bool {
        let Some(yes) = self.ext.confirmation_request(kind, context, text) else {
            return false;
        };
        // [DERIVED — host seam: EXT33, a host's answer in place of the dialog (RynthCore's
        // ArmConfirmation); the player's own answer is the dialog's Yes / No.]
        let sent = match self.session.answer_confirmation(kind, context, yes) {
            Some(step) => {
                let _ = self.emit(&step);
                self.log(&format!(
                    "-> ConfirmationResponse type {kind} context {context}: {} (host, EXT33)",
                    if yes { "yes" } else { "no" }
                ));
                true
            }
            None => false,
        };
        self.ext.confirmation_answered(kind, context, yes, sent);
        true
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
            Action::SetMarkerTriangles(t) => self.markers.triangles.clone_from(t),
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
                // Item EXT33: the step is emitted (EXT21 built it and dropped it: nothing was sent).
                let step = self.session.send_combat_action(&a);
                let _ = self.emit(&step);
            }
            Action::SalvageOpen(tool) => self.salvage_open(*tool),
            Action::KeyAction { map, action, start } => self.deliver_action(*map, *action, *start),
            Action::SetPanelVisible { panel, shown } => self.ui.set_panel_visible(*panel, *shown),
            Action::AbandonDrag => {
                if !self.abandon_item_drag() {
                    return Err("no item drag in progress");
                }
            }
            Action::SetShortcut { slot, object } => self.host_set_shortcut(*slot, *object)?,
            Action::ClearShortcut { slot } => self.host_clear_shortcut(*slot)?,
            Action::SetAutoRun(on) => {
                // [DERIVED — host seam: EXT33, RynthCore's SetAutoRun: the autorun key's body for
                // a given value (§3.9.1 (b)/(c)); the player toggles it with the key.]
                self.host_set_auto_run(*on);
            }
            Action::ForegroundPace { fps } => self.device.set_foreground_pace(*fps),
            Action::NativeAttack { height, power } => {
                // [DERIVED — host seam: EXT33, RynthCore's NativeAttack: StartAttackRequest +
                // EndAttackRequest(h, power) as given (§3.9.3.1 items 4–5); the player's own
                // release reads the power bar.]
                self.attack_with_power(*height, *power);
            }
            Action::BindKey {
                map,
                action,
                key,
                bind,
            } => self.host_bind_key(*map, *action, *key, *bind)?,
            Action::SalvageAdd(item) => {
                if !self.salvage_shown() {
                    return Err("the salvage panel is not open");
                }
                self.salvage_add_new_item(*item);
            }
            Action::SalvageExecute => {
                if !self.salvage_shown() {
                    return Err("the salvage panel is not open");
                }
                self.salvage_send();
            }
            Action::Trade(op) => self.host_trade(*op)?,
            Action::Train(t) => {
                // [DERIVED — host seam: EXT33, the CM_Train event below the stat panel (RynthCore's
                // Raise / TrainSkill); the panel's awaiting-raise latch (§3.11.7) is not armed.]
                let step = self
                    .session
                    .send_action(&ac_proto::outbound::ActionPayload::Train(*t));
                let _ = self.emit(&step);
                self.log(&format!(
                    "-> {} {:#06X} {{ id {}, amount {} }} (host, EXT33)",
                    t.name(),
                    t.opcode(),
                    t.id(),
                    t.amount()
                ));
            }
            Action::JumpNonAutonomous { extent } => {
                // [DERIVED — host seam: EXT33, the non-autonomous jump sent as RynthCore's
                // JumpNonAutonomous does; the client's own jump is the autonomous JumpPack.]
                let step = self.session.send_action(
                    &ac_proto::outbound::ActionPayload::JumpNonAutonomous {
                        extent: extent.clamp(0.0, 1.0),
                    },
                );
                let _ = self.emit(&step);
                self.log(&format!("-> Jump_NonAutonomous {extent:.2} (host, EXT33)"));
            }
            Action::JumpWithMotion {
                shift,
                forward,
                backward,
                left,
                right,
            } => {
                if !self.host_jump_with_motion(*shift, *forward, *backward, *left, *right) {
                    return Err("no jump charge pending");
                }
            }
            Action::RemoveObject(gid) => {
                // [DERIVED — host seam: EXT33, a local delete of an object the server stopped
                // talking about (RynthCore's RemoveClientObject); retail deletes only on 0xF747.]
                if self.session.object(*gid).is_none() {
                    return Err("no such object");
                }
                let ev = self.session.delete_object(*gid);
                let step = crate::Step {
                    events: vec![ev],
                    ..Default::default()
                };
                self.log(&format!("object {gid:#010x} removed locally (host, EXT33)"));
                if self.net_step(step).is_err() {
                    return Err("the local delete's step failed");
                }
            }
            Action::SuppressRadarBlips(on) => {
                // [DERIVED — host seam: EXT33, the client's radar blips hidden while a host draws
                // its own (RynthCore's SetRadarSuppressed).]
                self.host_radar_suppressed = *on;
            }
            Action::SuppressPowerBar(on) => {
                self.host_powerbar_suppressed = *on;
                if *on {
                    if let Some(root) = self.ui.power_bar.as_ref().map(|pb| pb.root) {
                        self.ui.gameplay.set_visible(root, false);
                    }
                }
            }
            Action::AmbientFloor(rgb) => self.host_ambient_floor = *rgb & 0x00FF_FFFF,
            Action::SendItem(a) => {
                // [DERIVED — host seam: EXT33, the bare CM_Inventory sender below §3.8.10's gate,
                // as RynthCore calls it; the player's item paths all pass the gate.]
                let step = self
                    .session
                    .send_action(&ac_proto::outbound::ActionPayload::Item(a.clone()));
                let _ = self.emit(&step);
                self.log(&format!("-> {a:?} (host, bare, EXT33)"));
            }
            Action::SendCombat(a) => {
                // [DERIVED — host seam: EXT33, the bare CM_Combat sender with the host's own
                // power (RynthCore's MeleeAttack / MissileAttack / NativeAttack); the player's
                // attack is the height key and the power bar.]
                let step = self.session.send_combat_action(a);
                let _ = self.emit(&step);
                self.log(&format!("-> {a:?} (host, bare, EXT33)"));
            }
            Action::SendShopEvent(a) => {
                // [DERIVED — host seam: EXT33, the shop event with the host's own list (RynthCore's
                // VendorBuy / VendorSell); the player's are the panel's staged Buy / Sell lists.]
                if !self.vendor_send(a.clone(), "shop event (host, EXT33)") {
                    return Err("the shop event was not sent");
                }
            }
            Action::MovementCommand {
                motion,
                speed,
                holdkey,
                start,
            } => {
                // [DERIVED — host seam: EXT33, RynthCore's raw DoMovement / StopMovement (measured:
                // acclient moves nothing locally for them); the player's movement is the keys.]
                let payload = if *start {
                    ac_proto::outbound::ActionPayload::DoMovementCommand {
                        motion: *motion,
                        speed: *speed,
                        holdkey: *holdkey,
                    }
                } else {
                    ac_proto::outbound::ActionPayload::StopMovementCommand {
                        motion: *motion,
                        holdkey: *holdkey,
                    }
                };
                let step = self.session.send_action(&payload);
                let _ = self.emit(&step);
            }
            Action::ResetBusyCount => {
                let n = self.session.reset_busy_count();
                self.log(&format!(
                    "busy count reset by the host: {n} dropped (EXT33)"
                ));
            }
            Action::CancelAttack => {
                // [DERIVED — host seam: EXT33, RynthCore's cancel sends 0x01B7 whenever asked; the
                // client's own four sites send it only with something outstanding (§3.9.5).]
                let step = self
                    .session
                    .send_combat_action(&ac_proto::combat::CombatAction::CancelAttack);
                let _ = self.emit(&step);
                self.log("-> CancelAttack (host, EXT33)");
            }
            Action::Give {
                item,
                target,
                amount,
            } => {
                // [DERIVED — host seam: EXT33, the give and the split by id (RynthCore's GiveObjectTo
                // / SplitStackInternal); the player's own paths are the drop on a target and the
                // split panel, which resolve the same requests through the drop resolver.]
                let a = ac_proto::items::ItemAction::GiveObjectRequest {
                    target: ac_types::ObjectId(*target),
                    object: ac_types::ObjectId(*item),
                    amount: *amount,
                };
                match self.session.send_item_action(&a) {
                    Ok(step) => {
                        let _ = self.emit(&step);
                    }
                    Err(_) => return Err("the inventory request gate refused the give"),
                }
            }
            Action::SplitStack {
                stack,
                container,
                placement,
                amount,
            } => {
                let a = ac_proto::items::ItemAction::StackableSplitToContainer {
                    stack: ac_types::ObjectId(*stack),
                    container: ac_types::ObjectId(*container),
                    placement: *placement,
                    amount: *amount,
                };
                match self.session.send_item_action(&a) {
                    Ok(step) => {
                        let _ = self.emit(&step);
                    }
                    Err(_) => return Err("the inventory request gate refused the split"),
                }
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

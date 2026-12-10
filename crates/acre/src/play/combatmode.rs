//! Combat modes in the UI — `ui/panels.md` §6.11.2–§6.11.3 (A·R262), item CM1.
//!
//! **One switch, no mode picker.** The grave key (`CombatToggleCombat` `0x1000005A`) and a
//! click on whichever toolbar stance button shows (`0x10000192`–`0x10000195`) are the same
//! `ToggleCombatMode`: from peace the mode the wielded gear implies (`GetDefaultCombatMode`),
//! from any combat mode back to peace. `SetCombatMode` changes the client's own mode FIRST,
//! then sends `0x0053`; the server's `PropertyInt 40` is applied without a reply.
//!
//! **The floaty combat window `0x100006B5`** is a two-child host: `gmCombatUI` (PanelID 17,
//! instance `0x1000005C`) shows in melee / missile with the advanced combat UI off, the spell
//! bar (PanelID 22, instance `0x10000061`) in magic, and the host shows exactly while one of
//! them does (§6.11.3's resulting law). No `ResizeTo`.

use ac_combat::CombatMode;
use ac_inventory::SlotEvent;

use super::app::App;

/// `MELEE_WEAPON_LOC | MISSILE_WEAPON_LOC | TWO_HANDED_LOC` — the weapon band.
pub const WEAPON_BAND: u32 = 0x0250_0000;
/// `HELD_LOC`.
pub const HELD_LOC: u32 = 0x0100_0000;
/// `TYPE_CASTER` — `InqType`'s sign bit of `AH`.
pub const TYPE_CASTER: u32 = 0x8000;
/// `COMBAT_USE_MISSILE`.
pub const COMBAT_USE_MISSILE: u8 = 2;
/// `CombatToggleCombat`.
pub const ACTION_TOGGLE_COMBAT: u32 = 0x1000_005A;
/// The toolbar's four stance buttons, peace / melee / missile / magic.
pub const STANCE_BUTTONS: [(u32, CombatMode); 4] = [
    (0x1000_0192, CombatMode::NonCombat),
    (0x1000_0193, CombatMode::Melee),
    (0x1000_0194, CombatMode::Missile),
    (0x1000_0195, CombatMode::Magic),
];
/// Window 15, the floaty combat window's element in classic_gameplay.
pub const COMBAT_WINDOW: u32 = 0x1000_06B5;
/// Its two children: `gmCombatUI` and the spell bar.
pub const COMBAT_CHILD: u32 = 0x1000_005C;
pub const SPELLBAR_CHILD: u32 = 0x1000_0061;
/// `gmCombatUI`'s two states: melee / missile.
pub const COMBAT_STATE_MELEE: u32 = 0x1000_0003;
pub const COMBAT_STATE_MISSILE: u32 = 0x1000_0004;
/// `PlayerOption 0x0C AdvancedCombatUI`.
pub const ADVANCED_COMBAT_UI: u32 = 0x0C;
/// `PlayerOption 0x07 ViewCombatTarget` — Keep Combat Targets in View (`options_` bit
/// `0x80`, `render/camera.md` §3.12.1).
pub const VIEW_COMBAT_TARGET: u32 = 0x07;
/// `MISSILE_WEAPON_LOC | MISSILE_AMMO_LOC` — the move notice's ammo mask (§6.11.8).
pub const AMMO_SLOT_LOCS: u32 = 0x00C0_0000;
/// The toolbar's missile stance button — its text child shows the ammo count (§6.11.8).
pub const AMMO_BUTTON: u32 = 0x1000_0194;
/// `PropertyInt 40 CombatMode`.
pub const PROPERTY_INT_COMBAT_MODE: u32 = 40;
const DISPLAY_TYPE: u32 = 0x1A;

/// What the combat window shows for a mode (§6.11.3's table): `(gmCombatUI state, spell bar)`
/// — `gmCombatUI` `Some(state)` when shown; the host is shown iff either child is.
pub fn window_law(mode: CombatMode, advanced: bool) -> (Option<u32>, bool) {
    match mode {
        CombatMode::Melee if !advanced => (Some(COMBAT_STATE_MELEE), false),
        CombatMode::Missile if !advanced => (Some(COMBAT_STATE_MISSILE), false),
        CombatMode::Magic => (None, true),
        _ => (None, false),
    }
}

impl App {
    /// `ACCWeenieObject::GetObjectAtLocation(mask, 0)` on the player — the first-match walk
    /// of the placement list (`world/inventory.md` §3.14.5c).
    pub fn player_object_at(&self, mask: u32) -> Option<u32> {
        let model = self.session.inventory();
        model
            .player_placements()
            .iter()
            .copied()
            .find(|&id| model.get(id).is_some_and(|n| n.weenie.location & mask != 0))
    }

    /// `CPlayerSystem::inventoryMask` — the OR of the player's wielded locations.
    fn inventory_mask(&self) -> u32 {
        let Some(me) = self.session.player_id().map(|i| i.0) else {
            return 0;
        };
        self.session
            .inventory()
            .objects()
            .filter(|n| n.weenie.wielder_id == me)
            .fold(0, |m, n| m | n.weenie.location)
    }

    /// `GetDefaultCombatMode(quiet)` (§6.11.2): the weapon band (missile iff `_combatUse` 2,
    /// else melee), else the held slot (empty → melee, `TYPE_CASTER` → magic, anything else →
    /// peace and, unless quiet, the refusal line).
    pub fn default_combat_mode(&mut self, quiet: bool) -> CombatMode {
        if self.session.player_id().is_none() {
            return CombatMode::NonCombat;
        }
        if let Some(w) = self.player_object_at(WEAPON_BAND) {
            let Some(n) = self.session.inventory().get(w) else {
                return CombatMode::NonCombat;
            };
            return if n.weenie.combat_use == COMBAT_USE_MISSILE {
                CombatMode::Missile
            } else {
                CombatMode::Melee
            };
        }
        let Some(h) = self.player_object_at(HELD_LOC) else {
            return CombatMode::Melee;
        };
        let Some(o) = self.session.objects().find(|o| o.gid.0 == h) else {
            return CombatMode::NonCombat;
        };
        if o.object_type & TYPE_CASTER != 0 {
            return CombatMode::Magic;
        }
        if !quiet {
            let line = format!(
                "You can't enter combat mode while wielding the {}",
                self.object_name(h)
            );
            self.add_text_to_scroll(&line, DISPLAY_TYPE, 0);
        }
        CombatMode::NonCombat
    }

    /// `CompatibleCombatMode(mode)` against `inventoryMask` (§6.11.2 step 2).
    fn compatible_combat_mode(&self, mode: CombatMode) -> bool {
        let m = self.inventory_mask();
        match mode {
            CombatMode::Missile => m & 0x0040_0000 != 0,
            CombatMode::Magic => m & HELD_LOC != 0,
            CombatMode::Melee => !(m & (0x0010_0000 | 0x0200_0000) == 0 && m & 0x0350_0000 != 0),
            CombatMode::NonCombat => true,
        }
    }

    /// `ClientCombatSystem::SetCombatMode(mode, notify = true)` (§6.11.2): the equal-mode
    /// no-op, `CompatibleCombatMode`'s refusal, portal space, the ready deferral, then the
    /// client's own mode and `0x0053` (the model's `set_combat_mode`).
    pub fn set_combat_mode_ui(&mut self, mode: CombatMode) {
        // Item LF5 — `ui/frontend.md` §3.6.5.3 item 6: before the player's create the readiness
        // is false (`net::ready`'s `None`) and this body runs its not-ready branch.
        let motions_pending = self.driver.as_ref().map(|d| d.sim.obj.motions_pending());
        if mode == self.session.combat().combat_mode() {
            return;
        }
        if !self.compatible_combat_mode(mode) {
            // §6.11.2.1: the paper doll's `weaponReadySlot` — the object last moved into a
            // weapon location; an empty slot (or one with no weenie) prints nothing.
            let slot = self.weapon_ready_slot;
            if slot != 0 && self.session.objects().any(|o| o.gid.0 == slot) {
                let line = format!(
                    "You can't enter {} mode while wielding the {}",
                    combat_mode_string(mode),
                    self.object_name(slot)
                );
                self.add_text_to_scroll(&line, DISPLAY_TYPE, 0);
            }
            return;
        }
        if self.session.teleport_in_progress() {
            self.add_text_to_scroll(
                "You can't enter combat mode while in portal space",
                DISPLAY_TYPE,
                0,
            );
            return;
        }
        // `panels.md` §6.11.2 step 4: `PlayerInReadyPosition(0)` switches on the CURRENT
        // `combatMode` (`+0x1C`), never the requested one (A·R279, `enums.md` §6.3) — from
        // peace that is "no motions pending", so the bow's missile request is sent.
        let loads = self.combat_table_loads();
        let current = self.session.combat().combat_mode();
        let rdy = super::net::ready(&self.stance, current, loads, false, motions_pending);
        let (req, step) = self.session.set_combat_mode(mode, rdy);
        let _ = self.emit(&step);
        self.log(&format!("-> combat mode {mode:?}: {req:?}"));
    }

    /// `ToggleCombatMode()` — the grave key and the stance button (§6.11.2).
    pub fn toggle_combat_mode(&mut self) {
        let want = if self.session.combat().combat_mode() == CombatMode::NonCombat {
            self.default_combat_mode(false)
        } else {
            CombatMode::NonCombat
        };
        self.set_combat_mode_ui(want);
    }

    /// **Item FX19 — W1d's tail** (`physics/frame.md` §3.7.2 W1d: *"… auto-repeat; a pending
    /// combat-mode change"*): `UseTime`'s deferred stance (§6.11.2 step 4), retried every tick
    /// after the power-bar arm ([`Self::combat_use_time`]). A retry that lands runs
    /// `SetCombatMode`, whose step 7 raises the `0x4DD1FB` notice inside the call, so the
    /// notice's edge is taken here too.
    pub fn combat_mode_use_time(&mut self) {
        // Item LF5 — `ui/frontend.md` §3.6.5.3 item 6: before the player's create the readiness
        // is false (`net::ready`'s `None`) and this body runs its not-ready branch.
        let motions_pending = self.driver.as_ref().map(|d| d.sim.obj.motions_pending());
        if let Some(pending) = self.session.combat().pending_combat_mode() {
            // The readiness is taken first: the retry borrows the session mutably.
            // The same test on the retry — the current mode, not the pending one.
            let loads = self.combat_table_loads();
            let current = self.session.combat().combat_mode();
            if super::net::ready(&self.stance, current, loads, false, motions_pending) {
                let step = self.session.combat_mode_use_time(&|_| true);
                if !step.send.is_empty() {
                    let _ = self.emit(&step);
                    self.log(&format!(
                        "-> combat mode {pending:?} (the deferred stance, UseTime)"
                    ));
                }
            }
        }
        self.combat_mode_edge();
    }

    /// Every mode change, whoever made it (the toggle, the retry, `PropertyInt 40`, a probe
    /// leg), raises the `0x4DD1FB` listeners once, on the edge.
    fn combat_mode_edge(&mut self) {
        let mode = self.session.combat().combat_mode();
        if self.spellbar.shown_mode != Some(mode) {
            self.spellbar.shown_mode = Some(mode);
            self.combat_mode_changed();
        }
    }

    /// The per-frame reads of the combat UI's EVENTS: the weapon-slot events, the
    /// auto-repeat options and their queued notices, the tracking option, the mode edge
    /// and the spell bar's bank edge. Retail runs each on its event, so
    /// `physics/frame.md` §3.7.2 has no row for them. They stay where they were, after W8f
    /// (item FX19). W1d's pending combat-mode change is [`Self::combat_mode_use_time`].
    pub fn tick_combat_mode(&mut self) {
        self.weapon_ready_slot_events();
        // `panels.md` §6.11.6.7 (item CB4): the options into the model, its queued notices out.
        self.repeat_use_time();
        // `CPlayerModule::OnInitialize` / `OnChanged` → `TrackTarget(bool)` (`render/camera.md`
        // §3.12.1): the stored option at login, then each flip of it.
        if self.session.player_description().is_some() {
            let on = self.player_option(VIEW_COMBAT_TARGET);
            if self.tracking_option_seen != Some(on) {
                self.tracking_option_seen = Some(on);
                self.track_target_option(on);
            }
        }
        self.combat_mode_edge();
        // `panels.md` §6.4.2: the endowment and the Cast button re-run on every bank change —
        // a tab click opens another page.
        let bank = self.spellbar_open_bank();
        if self.spellbar.open_bank != Some(bank) {
            self.spellbar.open_bank = Some(bank);
            self.item_notice();
            self.spellbar_refresh();
        }
    }

    /// `OnQualityChanged`'s `PropertyInt 40` arm — `SetCombatMode(v, notify = 0)`.
    pub fn apply_property_combat_mode(&mut self) {
        let me = self.session.player_id().map(|i| i.0).unwrap_or(0);
        let v = self.session.qualities().get(me).and_then(|o| {
            o.qualities
                .base
                .props
                .ints
                .get(&PROPERTY_INT_COMBAT_MODE)
                .copied()
        });
        let Some(mode) = v.and_then(|v| CombatMode::from_wire(v as u32)) else {
            return;
        };
        if mode != self.session.combat().combat_mode() {
            self.session.apply_server_combat_mode(mode);
            self.log(&format!(
                "combat mode {mode:?} from PropertyInt 40 (no reply)"
            ));
        }
    }

    /// The `0x4DD1FB` notice's listeners: the toolbar's four stance buttons
    /// (`SetVisible(mode == 1 / 2 / 4 / 8)`), the two combat-window children and the host
    /// (§6.11.3's law), and the spell bar's own refresh.
    pub fn combat_mode_changed(&mut self) {
        // `SetCombatMode` → `UpdateTargetTracking`, only while tracking is on (§3.12.1).
        if self.tracking_target {
            self.update_target_tracking();
        }
        // `SetCombatMode`'s step 8 (`panels.md` §6.11.6.4, item CB4).
        self.combat_mode_auto_target();
        let mode = self.session.combat().combat_mode();
        for (id, m) in STANCE_BUTTONS {
            if let Some(b) = self.ui.index_of(id) {
                self.ui.gameplay.set_visible(b, m == mode);
            }
        }
        // `panels.md` §6.22.6.1: every occupied well's `SetShortcutNum(i, ghosted = mode == 8)`,
        // the flag kept on the object (so its pack / paper-doll cells repaint too).
        let objects: Vec<u32> = self
            .session
            .player_description()
            .map(|d| {
                d.module
                    .shortcuts
                    .iter()
                    .map(|s| s.object)
                    .filter(|&o| o != 0)
                    .collect()
            })
            .unwrap_or_default();
        for o in objects {
            if mode == CombatMode::Magic {
                self.ghosted_shortcuts.insert(o);
                self.item_notice();
            } else {
                self.ghosted_shortcuts.remove(&o);
                self.item_notice();
            }
        }
        let advanced = self.player_option(ADVANCED_COMBAT_UI);
        let (combat, bar) = window_law(mode, advanced);
        let Some(wp) = self.ui.wprops else {
            return;
        };
        // `SetVisible` with its `0x18` (`ac_ui::panel::set_visible`, `widgets.md` §4.4.1).
        if let Some(c) = self.ui.index_of(COMBAT_CHILD) {
            if let Some(state) = combat {
                self.ui.gameplay.set_state(c, state);
            }
            // §6.11.3.1: the melee arm re-tests the Recklessness field.
            if combat == Some(COMBAT_STATE_MELEE) {
                self.recklessness_retest();
            }
            ac_ui::panel::set_visible(&mut self.ui.gameplay, &wp, c, combat.is_some());
        }
        if let Some(s) = self.ui.index_of(SPELLBAR_CHILD) {
            ac_ui::panel::set_visible(&mut self.ui.gameplay, &wp, s, bar);
        }
        if let Some(w) = self.ui.index_of(COMBAT_WINDOW) {
            ac_ui::panel::set_visible(&mut self.ui.gameplay, &wp, w, combat.is_some() || bar);
        }
        // A relay's `Update` `0x2C`, delivered up its parents (§6.4.2.2 (c.1), item WG1).
        self.deliver_element_messages();
        if bar {
            self.spellbar_refresh();
        }
    }

    /// Element message 1 on whichever stance button shows → the toggle.
    pub fn stance_button_press(&mut self, element: usize) -> bool {
        let mut n = Some(element);
        while let Some(k) = n {
            let id = self.ui.gameplay.elements[k].desc.element_id;
            if STANCE_BUTTONS.iter().any(|(b, _)| *b == id) {
                self.toggle_combat_mode();
                return true;
            }
            n = self.ui.gameplay.elements[k].parent;
        }
        false
    }
}

/// `CombatEnumMapper::CombatModeToString` (`types/enums.md` §5.1 finding 1).
pub fn combat_mode_string(mode: CombatMode) -> &'static str {
    match mode {
        CombatMode::NonCombat => "peace",
        CombatMode::Melee => "melee",
        CombatMode::Missile => "missile",
        CombatMode::Magic => "magic",
    }
}

/// `gmCombatUI::PostInit`'s three option checkboxes (`panels.md` §6.11's CONTRADICTION note):
/// `(element, PlayerOption, label key suffix)`.
pub const OPTION_BOXES: [(u32, u32, &str); 3] = [
    (0x1000_0053, 0x00, "AutoRepeatAttack"),
    (0x1000_0054, 0x0D, "AutoTarget"),
    (0x1000_0055, 0x07, "ViewCombatTarget"),
];
/// The combat meter's scrollbar — its element message 10 re-tests Recklessness.
pub const POWER_SCROLLBAR: u32 = 0x1000_004F;
/// `Recklessness` — skill 50.
pub const SKILL_RECKLESSNESS: u32 = 50;
/// `WEAPON_READY_SLOT_LOC` — melee | missile | held | two-handed.
pub const WEAPON_READY_SLOT_LOC: u32 = 0x0350_0000;

/// The wear bits `ServerSaysMoveItem`'s halves test on `_valid_locations` (§6.11.2.1).
pub const WEAR_LOCATIONS: u32 = 0x0800_7FFF;

impl App {
    /// `gmCombatUI::PostInit` (§6.11, §6.11.3.1): the three option checkboxes bound
    /// (`SetPlayerOption`: the label `ID_CombatPanelOption_<X>`, the tooltip
    /// `ID_PlayerOption_<X>_Help`, both in the Preference table; the lamp = the option) and
    /// the Recklessness field hidden.
    pub fn combat_panel_post_init(&mut self) {
        for (id, _, name) in OPTION_BOXES {
            let Some(b) = self.ui.index_of(id) else {
                continue;
            };
            let text = |key: String| {
                self.ui
                    .strings
                    .get_named(crate::play::chatoptions::PREFERENCE_TABLE, &key)
                    .map(|e| e.render(|_| None))
            };
            let label = text(format!("ID_CombatPanelOption_{name}"));
            let help = text(format!("ID_PlayerOption_{name}_Help"));
            if let Some(l) = label {
                self.ui.set_entry_text(b, &l);
            }
            self.ui.gameplay.elements[b].set_tooltip(help);
            self.ui.gameplay.elements[b].mouse_visible_req = true;
        }
        self.combat_option_boxes_refresh();
        // §6.22.6.1's two digit arrays as the wells' chrome resolved them.
        let well = ac_ui::panels::toolbar::SHORTCUT_SLOTS[0];
        if let Some(c) = self.ui.cell_chrome.get(&well) {
            self.log(&format!(
                "hotbar digits: normal {:#010x} ghosted {:#010x} (well 0)",
                c.shortcut_overlays[0], c.shortcut_ghosted[0]
            ));
        }
        if let Some(f) = self.ui.index_of(ac_ui::panels::combat::RECKLESSNESS_FIELD) {
            self.ui.gameplay.set_visible(f, false);
        }
    }

    /// `UIOption_Checkbox::Refresh` on the three boxes: the lamp = the option.
    pub fn combat_option_boxes_refresh(&mut self) {
        for (id, option, _) in OPTION_BOXES {
            let on = self.player_option(option);
            // Item FX7 — `widgets.md` §4.12: Refresh is `SetAttribute_Bool(0xE, m_current)` →
            // `UpdateState_` (§4.4.4), so a hover keeps the lamp the option set.
            if let Some(b) = self.ui.index_of(id) {
                self.ui.gameplay.set_highlighted(b, on);
            }
        }
    }

    /// A click on one of the three boxes: the flipped value `Apply(true)` → the one
    /// `SetOption` path (`panels.md` §6.10.2 item 6).
    pub fn combat_option_box_press(&mut self, element: usize) -> bool {
        let mut n = Some(element);
        while let Some(k) = n {
            let id = self.ui.gameplay.elements[k].desc.element_id;
            if let Some(&(_, option, _)) = OPTION_BOXES.iter().find(|(b, ..)| *b == id) {
                let v = !self.player_option(option);
                self.set_option(option, v);
                self.combat_option_boxes_refresh();
                return true;
            }
            n = self.ui.gameplay.elements[k].parent;
        }
        false
    }

    /// The `skill 50 ≥ 2` test (§6.11.3.1): Recklessness trained or specialised.
    pub(crate) fn recklessness_trained(&self) -> bool {
        self.session
            .sheet()
            .skills
            .get(&SKILL_RECKLESSNESS)
            .is_some_and(|s| s.training as u32 >= 2)
    }

    /// `SetVisible(skill 50 ≥ 2)` on `m_RecklessnessField` — the melee notice (advanced UI
    /// off) and the power scrollbar's element message 10 (§6.11.3.1).
    pub fn recklessness_retest(&mut self) {
        let on = self.recklessness_trained();
        if let Some(f) = self.ui.index_of(ac_ui::panels::combat::RECKLESSNESS_FIELD) {
            self.ui.gameplay.set_visible(f, on);
        }
    }

    /// Element message 10 on the combat meter's scrollbar (§6.11.3.1, §6.11.5 item 6): the
    /// Recklessness re-test, then `m_rUIRequestedPower` = `dwParam1 × 0.001`, clamped. No
    /// notice. Returns whether the bar was it.
    pub fn combat_power_scrolled(&mut self, element: usize, param: u32) -> bool {
        if self.ui.gameplay.elements[element].desc.element_id != POWER_SCROLLBAR {
            return false;
        }
        self.recklessness_retest();
        self.session.combat_mut().set_ui_power_from_slider(param);
        self.log(&format!(
            "combat: the power slider → {:.3} (message 10)",
            self.session.combat().ui_power()
        ));
        true
    }

    // --- item CB2: `HandleCombatAction`, the height selector, the power slider --------

    /// `ClientCombatSystem::HandleCombatAction` (`messages-outbound.md` §3.9.3.1 item 2) for
    /// the melee / missile maps: a power key's PRESS steps the power (+ the notice); a
    /// height key's PRESS sets the height and starts a request (+ the notice), its RELEASE
    /// ends it. Anything else → false (unconsumed).
    pub fn combat_action(&mut self, action: u32, start: bool) -> bool {
        use ac_combat::AttackHeight as H;
        let name = self.action_name(action);
        let power_up = match name.as_str() {
            "CombatDecreaseAttackPower" | "CombatDecreaseMissileAccuracy" => Some(false),
            "CombatIncreaseAttackPower" | "CombatIncreaseMissileAccuracy" => Some(true),
            _ => None,
        };
        if let Some(up) = power_up {
            if start {
                let p = self.session.combat_mut().power_step(up);
                self.log(&format!("combat: {name} → power {p:.4}"));
                self.combat_desired_power_changed(p);
            }
            return true;
        }
        let height = match name.as_str() {
            "CombatLowAttack" | "CombatAimLow" => H::Low,
            "CombatMediumAttack" | "CombatAimMedium" => H::Medium,
            "CombatHighAttack" | "CombatAimHigh" => H::High,
            _ => return false,
        };
        if start {
            self.combat_height_press(height);
            self.combat_attack_height_changed(height);
        } else {
            self.combat_release(ac_proto::combat::USE_POWER_BAR_LEVEL);
        }
        true
    }

    /// The combat target: the selection, when it is an attackable object other than me
    /// (`GetAttackTarget` / `ObjectIsAttackable`).
    fn combat_target(&self) -> (Option<ac_types::ObjectId>, bool) {
        let me = self.session.player_id().map_or(0, |p| p.0);
        let sel = self.selected.as_ref().map(|(g, _)| *g).filter(|&g| g != me);
        let attackable = sel.is_some_and(|g| self.well_facts(g).is_some_and(|f| f.attackable));
        (sel.map(ac_types::ObjectId), attackable)
    }

    /// Item EXT9 (move-to mode): start the client's own move-to toward a point for a host.
    pub fn host_move_to(&mut self, objcell: u32, origin: [f32; 3], stop_distance: f32) -> bool {
        let Some(d) = self.driver.as_mut() else {
            return false;
        };
        let target = ac_types::position::Position::new(
            ac_types::LandcellId(objcell),
            ac_types::frame::Frame::from_origin(glam::Vec3::from(origin)),
        );
        d.host_move_to(target, stop_distance);
        self.log(&format!(
            "move: a host move-to {objcell:#010x} {origin:?} within {stop_distance} m (EXT9)"
        ));
        true
    }

    /// Item EXT9: cancel the host's move-to.
    pub fn host_stop_move_to(&mut self) {
        if let Some(d) = self.driver.as_mut() {
            d.host_stop_move_to();
        }
    }

    /// Item EXT5: a host's power bar — the slider's own law (`set_ui_power_from_slider`,
    /// `dwParam1 × 0.001`, clamped), the thumb moved with it.
    pub fn set_attack_power(&mut self, p: f32) {
        let param = (p.clamp(0.0, 1.0) * 1000.0).round() as u32;
        self.session.combat_mut().set_ui_power_from_slider(param);
        let p = self.session.combat().ui_power();
        self.combat_desired_power_changed(p);
        self.log(&format!("combat: a host set the power bar → {p:.3} (EXT5)"));
    }

    /// Item EXT5: a host's height key PRESS — [`App::combat_action`]'s height arm without
    /// the keymap: the height set, the request started, the notice.
    pub fn attack_height_press(&mut self, h: ac_combat::AttackHeight) {
        self.combat_height_press(h);
        self.combat_attack_height_changed(h);
    }

    /// Item EXT5: a host's height key RELEASE.
    pub fn attack_release(&mut self) {
        self.combat_release(ac_proto::combat::USE_POWER_BAR_LEVEL);
    }

    /// Item EXT33: a host's attack as the client makes one — `StartAttackRequest` at `h`, then
    /// `EndAttackRequest(h, power)` with the power as given (§3.9.3.1 items 4–5).
    pub fn attack_with_power(&mut self, h: ac_combat::AttackHeight, power: f32) {
        self.attack_height_press(h);
        self.combat_release(power);
    }

    /// `SetRequestedAttackHeight(h)` (§3.9.3.1 item 4) — a key press or a member's 0x1C.
    fn combat_height_press(&mut self, h: ac_combat::AttackHeight) {
        // Item LF5 — `ui/frontend.md` §3.6.5.3 item 6: before the player's create the readiness
        // is false (`net::ready`'s `None`) and this body runs its not-ready branch.
        let motions_pending = self.driver.as_ref().map(|d| d.sim.obj.motions_pending());
        let advanced = self.player_option(ADVANCED_COMBAT_UI);
        self.session.combat_mut().set_advanced_ui(advanced);
        let (_, attackable) = self.combat_target();
        let mode = self.session.combat().combat_mode();
        let loads = self.combat_table_loads();
        let rdy = crate::play::net::ready(&self.stance, mode, loads, true, motions_pending);
        let now = self.now();
        let same = self.session.combat().is_same_request(h);
        match self
            .session
            .combat_mut()
            .set_requested_attack_height(h, attackable, rdy, now)
        {
            Some(notices) => {
                // `StartAttackRequest` (a valid target, or advanced combat) →
                // `MaybeStopCompletely` (`physics/movement.md` §3.9.1 (e) #5): autorun off,
                // the lists cleared, one `MoveToState` — unless server-controlled.
                if !same {
                    self.maybe_stop_completely("StartAttackRequest");
                }
                self.combat_power_notices(&notices);
                self.log(&format!(
                    "combat: height {h:?} — the attack request started"
                ));
            }
            None => self.add_text_to_scroll(
                ac_combat::text::NO_TARGET,
                ac_combat::text::REFUSAL_TYPE,
                0,
            ),
        }
    }

    /// `EndAttackRequest(h, USE_POWER_BAR_LEVEL)` — a key release or a member's click.
    fn combat_release(&mut self, power: f32) {
        // Item LF5 — `ui/frontend.md` §3.6.5.3 item 6: before the player's create the readiness
        // is false (`net::ready`'s `None`) and this body runs its not-ready branch.
        let motions_pending = self.driver.as_ref().map(|d| d.sim.obj.motions_pending());
        let (target, _) = self.combat_target();
        let mode = self.session.combat().combat_mode();
        let loads = self.combat_table_loads();
        let rdy = crate::play::net::ready(&self.stance, mode, loads, true, motions_pending);
        let now = self.now();
        let (reqs, notices) = self
            .session
            .combat_mut()
            .release_attack_request(target, power, rdy, now);
        self.combat_power_notices(&notices);
        if reqs.is_empty() && self.session.combat().build_in_progress() {
            self.log(
                "combat: released before the bar reached the slider — the attack waits for it",
            );
        }
        for r in reqs {
            self.combat_request(r);
        }
    }

    /// One `ExecuteAttack` outcome: the send, or its line.
    fn combat_request(&mut self, r: ac_combat::AttackRequest) {
        use ac_combat::AttackRequest as R;
        match r {
            R::Send(a) => {
                let step = self.session.send_combat_action(&a);
                let _ = self.emit(&step);
                self.log(&format!("-> {a:?}"));
            }
            R::Deferred => self.log("combat: a response is pending — the attack is deferred"),
            // `UseTime`'s leave-the-ready-position arm (§6.11.6.7 item 6).
            R::Cancel => {
                let step = self
                    .session
                    .send_combat_action(&ac_proto::combat::CombatAction::CancelAttack);
                let _ = self.emit(&step);
                self.log("-> CancelAttack (left the ready position mid-build)");
            }
            R::NotReady | R::NoTarget => self.add_text_to_scroll(
                ac_combat::text::NO_TARGET,
                ac_combat::text::REFUSAL_TYPE,
                0,
            ),
        }
    }

    /// `UseTime`'s PBM_COMBAT arm each frame (§3.9.3.1 item 5).
    pub fn combat_use_time(&mut self) {
        // Item LF5 — `ui/frontend.md` §3.6.5.3 item 6: before the player's create the readiness
        // is false (`net::ready`'s `None`) and this body runs its not-ready branch.
        let motions_pending = self.driver.as_ref().map(|d| d.sim.obj.motions_pending());
        // PlayerOption `AdvancedCombatUI` (§3.9.3): the release's send rule.
        let advanced = self.player_option(ADVANCED_COMBAT_UI);
        self.session.combat_mut().set_advanced_ui(advanced);
        let (target, _) = self.combat_target();
        let mode = self.session.combat().combat_mode();
        let loads = self.combat_table_loads();
        let rdy = crate::play::net::ready(&self.stance, mode, loads, true, motions_pending);
        let now = self.now();
        let (req, notices) = self.session.combat_mut().use_time_combat(target, rdy, now);
        self.combat_power_notices(&notices);
        if let Some(r) = req {
            self.log("combat: the bar reached the slider — the auto-release");
            self.combat_request(r);
        }
    }

    /// `gmCombatUI::RecvNotice_SetPowerbarLevel` (mode `PBM_COMBAT`): the meter's `position`
    /// 0x69 (§6.11.5 item 7).
    ///
    /// The level arrives once per tick while building (§6.11.1's notice table); the meter
    /// takes the immediate 0x69, never smoothed (`widgets.md` §4.1), and that write marks
    /// the meter's whole box EVERY time (§3.1.2) — written through (item DD1 stage 2).
    pub(crate) fn combat_power_notices(&mut self, notices: &[ac_combat::PowerBarNotice]) {
        // The floaty `gmPowerbarUI` hears every combat notice too (`panels.md` §6.11.1): it
        // returns on `PBM_COMBAT` and drives the advanced build's bar (item RC5).
        self.recv_power_bar(notices.iter().copied());
        for n in notices {
            if let ac_combat::PowerBarNotice::SetLevel(ac_combat::PowerBarMode::Combat, v) = n {
                self.combat_meter = *v;
                for m in self
                    .ui
                    .gameplay
                    .find_all(ac_ui::panels::combat::POWER_METER)
                {
                    self.ui.gameplay.set_meter_position(m, *v);
                }
            }
        }
    }

    /// `RecvNotice_AttackHeightChanged(h)` (§6.11.5 item 5): the GroupBox's 0xB1 ← the
    /// member for `h` — the arrows move.
    fn combat_attack_height_changed(&mut self, h: ac_combat::AttackHeight) {
        use ac_combat::AttackHeight as H;
        let member = match h {
            H::High => ac_ui::panels::combat::HEIGHT_ROWS[0],
            H::Medium => ac_ui::panels::combat::HEIGHT_ROWS[1],
            H::Low => ac_ui::panels::combat::HEIGHT_ROWS[2],
            #[allow(unreachable_patterns)]
            _ => return,
        };
        if let Some(g) = self.ui.index_of(ac_ui::panels::combat::HEIGHT_GROUP) {
            self.ui.gameplay.group_box_select(g, member);
        }
    }

    /// `RecvNotice_DesiredAttackPowerChanged(p)` (§6.11.5 item 5): the scrollbar's
    /// `goal_position` 0x85 ← p — with `smooth_movement` 0, `position` 0x86 at once, the
    /// thumb jumps; no element message 10.
    fn combat_desired_power_changed(&mut self, p: f32) {
        if let Some(sb) = self.ui.index_of(POWER_SCROLLBAR) {
            ac_ui::input::scroll_commit(&mut self.ui.gameplay, sb, &self.ui.input.scroll, p);
        }
    }

    /// `UIElement_GroupBox::PostInit` for the height group (§6.11.5 item 3): Medium.
    pub fn combat_group_post_init(&mut self) {
        if let Some(g) = self.ui.index_of(ac_ui::panels::combat::HEIGHT_GROUP) {
            self.ui.gameplay.group_box_post_init(g);
        }
    }

    /// The height member an element belongs to, and its height.
    fn combat_height_member(&self, element: usize) -> Option<(usize, ac_combat::AttackHeight)> {
        use ac_combat::AttackHeight as H;
        let rows = ac_ui::panels::combat::HEIGHT_ROWS;
        for (id, h) in [(rows[0], H::High), (rows[1], H::Medium), (rows[2], H::Low)] {
            if let Some(m) = self.ui.index_of(id) {
                if element == m || self.ui.gameplay.is_descendant(element, m) {
                    return Some((m, h));
                }
            }
        }
        None
    }

    /// `gmCombatUI::ListenToElementMessage` 0x1C from a member (§6.11.5 item 6):
    /// `SetRequestedAttackHeight` — the mouse path sends no notice.
    pub fn combat_height_press_element(&mut self, element: usize) {
        if let Some((_, h)) = self.combat_height_member(element) {
            self.combat_height_press(h);
        }
    }

    /// Element message 1 from a member: the GroupBox's arm (the selection), then — the
    /// message going on up — `gmCombatUI`'s `EndAttackRequest(h, USE_POWER_BAR_LEVEL)`.
    pub fn combat_height_click(&mut self, element: usize) -> bool {
        let Some((member, _)) = self.combat_height_member(element) else {
            return false;
        };
        let Some(g) = self.ui.index_of(ac_ui::panels::combat::HEIGHT_GROUP) else {
            return false;
        };
        if self.ui.gameplay.group_box_click(g, member) {
            self.combat_release(ac_proto::combat::USE_POWER_BAR_LEVEL);
        }
        true
    }

    /// `CInvSlotModule::weaponReadySlot` (§6.11.2.1, A·R264): its two writer events, in the
    /// order the model applied them. The move notice `0x186A8` (`gmPaperDollUI::
    /// ServerSaysMoveItem`): an OUT (old wielder = the player, old location ≠ 0) whose
    /// location touches the band `0x03500000` writes 0 — whatever the slot holds; an IN
    /// (new wielder = the player, new location ≠ 0) touching the band writes the item. The
    /// location is the item's `_valid_locations` when those carry wear bits `0x08007FFF`.
    /// `RemakeCharacterInventory` (login-complete; every apply of the player's own object):
    /// the slot cleared, then the player's placement list walked front to back.
    pub fn weapon_ready_slot_events(&mut self) {
        let events = self.session.take_slot_events();
        if events.is_empty() {
            return;
        }
        let me = self.session.player_id().map_or(0, |i| i.0);
        let before = self.weapon_ready_slot;
        let mut ammo_id = false;
        let mut ammo_number = false;
        for e in events {
            match e {
                // `panels.md` §6.11.8: `ItemAttributesChanged(player)` → `UpdateAmmoID`;
                // `ItemAttributesChanged(the ammo id)` → `UpdateAmmoNumber`.
                SlotEvent::AttributesChanged { object } => {
                    if me != 0 && object == me {
                        ammo_id = true;
                    } else if object != 0 && object == self.ammo_object {
                        ammo_number = true;
                    }
                }
                SlotEvent::Move {
                    item,
                    old_wielder,
                    old_location,
                    new_wielder,
                    new_location,
                    valid_locations,
                } => {
                    // §6.11.8: the move notice with the player on either side and a bit of
                    // `0xC00000` in either location → `UpdateAmmoID`.
                    if me != 0
                        && (old_wielder == me || new_wielder == me)
                        && (old_location | new_location) & AMMO_SLOT_LOCS != 0
                    {
                        ammo_id = true;
                    }
                    let loc = |l: u32| {
                        if valid_locations & WEAR_LOCATIONS != 0 {
                            valid_locations
                        } else {
                            l
                        }
                    };
                    if me != 0
                        && old_wielder == me
                        && old_location != 0
                        && loc(old_location) & WEAPON_READY_SLOT_LOC != 0
                    {
                        self.weapon_ready_slot = 0;
                    }
                    if me != 0
                        && new_wielder == me
                        && new_location != 0
                        && loc(new_location) & WEAPON_READY_SLOT_LOC != 0
                    {
                        self.weapon_ready_slot = item;
                    }
                }
                SlotEvent::Remake => {
                    self.weapon_ready_slot = 0;
                    let inv = self.session.inventory();
                    for &iid in inv.player_placements() {
                        let l = inv.get(iid).map_or(0, |n| n.weenie.location);
                        if l & WEAPON_READY_SLOT_LOC != 0 {
                            self.weapon_ready_slot = iid;
                        }
                    }
                }
            }
        }
        if ammo_id {
            self.update_ammo_id();
        } else if ammo_number {
            self.update_ammo_number();
        }
        if self.weapon_ready_slot != before {
            let slot = self.weapon_ready_slot;
            let name = if slot == 0 {
                "empty".to_string()
            } else {
                self.object_name(slot)
            };
            self.log(&format!(
                "weaponReadySlot {before:#010x} -> {slot:#010x} ({name})"
            ));
        }
    }
}

// --- item CB3: the combat residue (A·R274) ---------------------------------------------

impl App {
    /// `dat/combat.md` §3.2 steps 3–4: the player's `PropertyDataId 4 CombatTable`, and
    /// whether `CombatManeuverTable::Get` loads it — the whole of the melee ready test.
    /// Remembered per DID, as the DBObj cache holds a loaded table.
    pub fn combat_table_loads(&mut self) -> bool {
        let me = self.session.player_id().map_or(0, |i| i.0);
        let did = self
            .session
            .qualities()
            .get(me)
            .and_then(|o| {
                o.qualities
                    .base
                    .props
                    .data_ids
                    .get(&super::net::PROPERTY_DID_COMBAT_TABLE)
                    .copied()
            })
            .unwrap_or(0);
        if did == 0 {
            return false;
        }
        if let Some(&ok) = self.combat_tables.get(&did) {
            return ok;
        }
        let ok = {
            let mut dat = self.dats.portal();
            match dat.lookup(ac_types::DataId::new(did)) {
                Ok(Some(e)) => dat
                    .read(&e)
                    .ok()
                    .and_then(|b| ac_dat::CombatManeuverTable::parse(&b).ok())
                    .map(|t| t.maneuvers.len()),
                _ => None,
            }
        };
        match ok {
            Some(n) => self.log(&format!(
                "combat table {did:#010x} loads ({n} maneuvers) — the melee ready test passes"
            )),
            None => self.log(&format!(
                "combat table {did:#010x} does not load — never ready in melee (dat/combat.md §4)"
            )),
        }
        self.combat_tables.insert(did, ok.is_some());
        ok.is_some()
    }

    /// `ClientCombatSystem::TrackTarget(bool)` (`render/camera.md` §3.12.1): only when the
    /// bool changes, `m_bTrackingTarget` and `UpdateTargetTracking`.
    pub fn track_target_option(&mut self, on: bool) {
        if on == self.tracking_target {
            return;
        }
        self.tracking_target = on;
        self.log(&format!(
            "Keep Combat Targets in View {}",
            if on { "on" } else { "off" }
        ));
        self.update_target_tracking();
    }

    /// `ClientCombatSystem::GetAttackTarget` (§3.12.1): the selection; a selected child (a
    /// wielded item) → its parent; 0 if none, not a weenie, or owned by the player.
    pub fn get_attack_target(&self) -> u32 {
        let Some(sel) = self.selected.as_ref().map(|(g, _)| *g) else {
            return 0;
        };
        let sel = self
            .session
            .inventory()
            .get(sel)
            .and_then(|n| n.parent)
            .unwrap_or(sel);
        if !self.session.objects().any(|o| o.gid.0 == sel) {
            return 0;
        }
        if self.owned_by_player(sel) {
            return 0;
        }
        sel
    }

    /// `ClientCombatSystem::UpdateTargetTracking` (§3.12.1): tracking on, melee or
    /// missile, and an attackable `GetAttackTarget` → `TrackTarget(id)`; otherwise
    /// `TrackTarget(0)`. Run on its three triggers only — never per frame.
    pub fn update_target_tracking(&mut self) {
        let mode = self.session.combat().combat_mode();
        let mut id = 0;
        if self.tracking_target && matches!(mode, CombatMode::Melee | CombatMode::Missile) {
            let t = self.get_attack_target();
            if t != 0 && self.well_facts(t).is_some_and(|f| f.attackable) {
                id = t;
            }
        }
        let was = if self.cam_set.targeting {
            self.cam_set.target_object_id
        } else {
            0
        };
        self.cam_set.track_target(id);
        if was != id {
            self.log(&format!(
                "TrackTarget({id:#010x}){}",
                if id == 0 {
                    String::new()
                } else {
                    format!(" — {}", self.object_name(id))
                }
            ));
        }
    }

    /// `gmToolbarUI::UpdateAmmoID` (`panels.md` §6.11.8 item 1): the old id cleared; the
    /// player's first inventory placement at `MISSILE_WEAPON_LOC` if its `_maxStackSize` is
    /// over 1, else the first at `MISSILE_AMMO_LOC`; a changed id → `UpdateAmmoNumber`. No
    /// player weenie → the id stays 0 and the text is not rewritten.
    pub fn update_ammo_id(&mut self) {
        use ac_inventory::enums::inventory_loc::{MISSILE_AMMO_LOC, MISSILE_WEAPON_LOC};
        let old = self.ammo_object;
        self.ammo_object = 0;
        let me = self.session.player_id().map_or(0, |i| i.0);
        let inv = self.session.inventory();
        if me == 0 || inv.get(me).is_none() {
            return;
        }
        let at = |mask: u32| {
            inv.player_placements()
                .iter()
                .copied()
                .find(|&i| inv.get(i).is_some_and(|n| n.weenie.location & mask != 0))
        };
        let id = at(MISSILE_WEAPON_LOC)
            .filter(|&i| inv.get(i).is_some_and(|n| n.weenie.max_stack_size > 1))
            .or_else(|| at(MISSILE_AMMO_LOC))
            .unwrap_or(0);
        self.ammo_object = id;
        if id != old {
            self.update_ammo_number();
        }
    }

    /// `gmToolbarUI::UpdateAmmoNumber` (§6.11.8 item 2): `0x10000194`'s text reads the ammo
    /// object's `_stackSize` (0 read as 1); no object → the empty string. The DAT gives
    /// the button no child (both its template `0x100002BC` and that one's base `0x1000047F`
    /// are childless) and a `UIElement_Button` IS a `UIElement_Text` (`widgets.md` §4.4),
    /// so the text written is the button's own.
    pub fn update_ammo_number(&mut self) {
        let id = self.ammo_object;
        let text = match self.session.inventory().get(id).filter(|_| id != 0) {
            Some(n) => n.weenie.stack_size.max(1).to_string(),
            None => String::new(),
        };
        let Some(button) = self.ui.index_of(AMMO_BUTTON) else {
            return;
        };
        let is_text = matches!(
            self.ui.gameplay.elements[button].widget,
            ac_ui::tree::Widget::Button | ac_ui::tree::Widget::Text
        );
        let Some(t) = is_text
            .then_some(button)
            .or_else(|| text_child(&self.ui.gameplay, button))
        else {
            self.log("ammo count: the missile button carries no text");
            return;
        };
        crate::chargen::set_text_literal(&mut self.ui.gameplay, t, self.ui.text_entry, &text);
        self.log(&format!("ammo count: {id:#010x} → {text:?}"));
    }
}

/// The first `Widget::Text` in `idx`'s subtree.
fn text_child(m: &ac_ui::tree::UiManager, idx: usize) -> Option<usize> {
    for &c in &m.elements[idx].children {
        if m.elements[c].widget == ac_ui::tree::Widget::Text {
            return Some(c);
        }
        if let Some(h) = text_child(m, c) {
            return Some(h);
        }
    }
    None
}

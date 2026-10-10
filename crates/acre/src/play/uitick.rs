//! **Item FT1 — the UI tick's subscribers** (`physics/frame.md` §3.7 rows W8b / W8e, §3.7.3;
//! `ui/framework.md` §4.1). `UIElementManager::UseTime`'s W8e is `BroadcastGlobalMessage(3, 0)`:
//! one lookup of id 3's array in the listener table, then `ListenToGlobalMessage(3, 0)` on each
//! entry — *"Message 3 does not walk the tree"*; CLIENT 6: *"the id-3 listeners **only**"*. The
//! table is the manager's ([`ac_ui::globalmsg`]); this module is the game layer's side of it: the
//! panel classes it registers (for life at their `PostInit`, or while shown / running), and the
//! dispatch of one call to the body that is that listener's `ListenToGlobalMessage`.
//!
//! Before FT1 `App::frame` called ~30 tick bodies unconditionally every frame, two of them over
//! whole sets (`docs/audits/2026-10-04-frame-loop-audit.md` W8e, E1, E2).

use crate::play::app::App;
use ac_ui::globalmsg::{Listener, TICK};

/// The game layer's listeners of global message 3 — the panel classes of §3.7.3's table this
/// client has a body for. Each is `Listener::Client(tag)` in the manager's table.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u32)]
pub enum ClientListener {
    /// `UIElement_UIItem` — every item cell, every list, hidden or not; for life
    /// (`PostInit`). The call: one compare per cell, the cooldown pie once a second
    /// (`widgets.md` §4.2.1 (c)–(d)). [DERIVED — one registration stands for all the cells
    /// (retail registers each cell at its `PostInit`); this client's cells are not elements.
    /// The call walks exactly the cells, each on its own clock, as retail's C calls do.]
    ItemCells = 1,
    /// `gmSmartBoxUI` — for life (`PostInit`): `UpdateCamera` every frame (the fade write,
    /// `render/camera.md` §3.7), the viewport's hover pick (`panels.md` §6.21.5.1 item 7), then
    /// `UpdateFPSMeter` only while the fps text exists.
    SmartBoxUi,
    /// `gmMainChatUI` (+ `ChatInterface`) — for life (`PostInit`): the talk-focus range check
    /// every 1.0 s; the chat windows' opacity fade.
    MainChatUi,
    /// `gmSpewBoxUI` — for life (`PostInit`), no gate: `Update` (the spew list).
    SpewBoxUi,
    /// `gmVendorUI` — for life (`PostInit`): `UpdateDragOver` (a visibility test first).
    VendorUi,
    /// `UIFlow` — for life (ctor): `UseNewMode` on a pending mode.
    UiFlow,
    /// `gmExaminationUI` — for life (`PostInit`): visible bit, then the 0.75 s re-appraise.
    ExaminationUi,
    /// `gmJournalUI` / `gmPageListUI` — for life (`PostInit`): visible bit, then the 0.5 s
    /// timer / list refresh.
    JournalUi,
    /// `gmContractsUI` — for life (`PostInit`): visible bit, then the 0.5 s refresh.
    ContractsUi,
    /// `gmMapUI` — while shown: registered by the show (`0x18`), dropped by the hide;
    /// `Update` when `m_nextUpdate` is due.
    MapUi,
    /// `UIOption_Menu` (the Resolution menu's two-tick count) and its confirmation `Dialog`'s
    /// countdown — an event: registered by the pick, dropped when the question is settled.
    ResolutionMenu,
    /// `gmUIElement_LinkStatusIndicator` (for life: `UpdateLinkState` every 4.0 s, the flash
    /// every 0.75 s) and `gmLinkStatusUI` (its text every 5.0 s while shown) — item FT4.
    LinkStatusUi,
    /// `gmEffectsUI` — while shown: `UpdateDurations` when `m_nextDurationUpdate` is due
    /// (item FT4).
    EffectsUi,
    /// `gmRadarUI` — `PostInit`, re-subscribed on each show and dropped on each hide: every
    /// 0.025 s the range, the compass, the readout, then the radar's mark (item FT4).
    RadarUi,
    /// `gmGamePlayUI` — for life (ctor): global 1 (a key action) and 0xE (a display reset)
    /// (`framework.md` §4.1; item FT8).
    GamePlayUi,
    /// `gmConfigUI` — for life (`PostInit`): global 0xC, the mouse-turning defaults (item FT8).
    ConfigUi,
    /// `UIOption_ActionKeyMap` — for life (`PostInit`): global 0xC (item FT8).
    ActionKeyMap,
    /// The floaty windows — for life: global 0xD, LockUI changed (`panels.md` §5.3.2; item FT8).
    FloatyWindows,
    /// `gmBarberUI` — for life (`PostInit`, `ui/barber.md` §1 step 3): the rotation (§4) while
    /// a rotate button runs it (item BARBER1).
    BarberUi,
    /// `gmUIElement_PortalStormIndicator` — an event: registered by `Update` at a positive
    /// level, dropped by `Update(0.0)` (`panels.md` §6.12; item PSTORM2). Its call: the 120.0 s
    /// lapse.
    PortalStormIndicator,
}

impl ClientListener {
    pub const ALL: [ClientListener; 20] = [
        ClientListener::ItemCells,
        ClientListener::SmartBoxUi,
        ClientListener::MainChatUi,
        ClientListener::SpewBoxUi,
        ClientListener::VendorUi,
        ClientListener::UiFlow,
        ClientListener::ExaminationUi,
        ClientListener::JournalUi,
        ClientListener::ContractsUi,
        ClientListener::MapUi,
        ClientListener::ResolutionMenu,
        ClientListener::LinkStatusUi,
        ClientListener::EffectsUi,
        ClientListener::RadarUi,
        ClientListener::GamePlayUi,
        ClientListener::ConfigUi,
        ClientListener::ActionKeyMap,
        ClientListener::FloatyWindows,
        ClientListener::BarberUi,
        ClientListener::PortalStormIndicator,
    ];

    /// Item FT8: the for-life registrations for the OTHER global messages (`framework.md`
    /// §4.1's census: 1, 0xB, 0xC, 0xD, 0xE), `(id, listener)` in registration order.
    pub const FOR_LIFE_OTHER_IDS: [(u32, ClientListener); 6] = [
        (1, ClientListener::GamePlayUi),
        (0xE, ClientListener::GamePlayUi),
        (0xB, ClientListener::JournalUi),
        (0xC, ClientListener::ConfigUi),
        (0xC, ClientListener::ActionKeyMap),
        (0xD, ClientListener::FloatyWindows),
    ];

    /// The listeners registered for life — a panel's constructor or `PostInit`, until it is
    /// deleted (§3.7.3 "for life"). The while-shown / event kinds register at their edge.
    pub const FOR_LIFE: [ClientListener; 11] = [
        ClientListener::ItemCells,
        ClientListener::SmartBoxUi,
        ClientListener::MainChatUi,
        ClientListener::SpewBoxUi,
        ClientListener::VendorUi,
        ClientListener::UiFlow,
        ClientListener::ExaminationUi,
        ClientListener::JournalUi,
        ClientListener::ContractsUi,
        ClientListener::LinkStatusUi,
        ClientListener::BarberUi,
    ];

    pub fn tag(self) -> u32 {
        self as u32
    }

    pub fn from_tag(tag: u32) -> Option<ClientListener> {
        ClientListener::ALL.iter().copied().find(|c| c.tag() == tag)
    }
}

impl App {
    /// `RegisterForGlobalMessage(id)` for a game-layer listener (item FT8: any id, the one table).
    pub fn ui_register_for(&mut self, id: u32, c: ClientListener) {
        self.ui.gameplay.gm_register(id, Listener::Client(c.tag()));
    }

    /// `RegisterForGlobalMessage(3)` for a game-layer listener.
    pub fn ui_register(&mut self, c: ClientListener) {
        self.ui_register_for(TICK, c);
    }

    /// `UnRegisterForGlobalMessage(id)` (the entry leaves at W8b).
    pub fn ui_unregister_for(&mut self, id: u32, c: ClientListener) {
        self.ui
            .gameplay
            .gm_unregister(id, Listener::Client(c.tag()));
    }

    /// `UnRegisterForGlobalMessage(3)` for a game-layer listener (the entry leaves at W8b).
    pub fn ui_unregister(&mut self, c: ClientListener) {
        self.ui_unregister_for(TICK, c);
    }

    pub fn ui_is_registered(&self, c: ClientListener) -> bool {
        self.ui
            .gameplay
            .gm_is_registered(TICK, Listener::Client(c.tag()))
    }

    /// The panels' `PostInit` / constructors: the for-life listeners, once, at the App's build
    /// — id 3's (`FOR_LIFE`) and, item FT8, the other ids' (`framework.md` §4.1's subscriber
    /// census): `gmGamePlayUI` for 1 and 0xE, `gmJournalUI` for 0xB, `gmConfigUI` and
    /// `UIOption_ActionKeyMap` for 0xC, the floaty windows for 0xD.
    pub fn register_global_listeners_for_life(&mut self) {
        for c in ClientListener::FOR_LIFE {
            if !self.ui_is_registered(c) {
                self.ui_register(c);
            }
        }
        for (id, c) in ClientListener::FOR_LIFE_OTHER_IDS {
            if !self
                .ui
                .gameplay
                .gm_is_registered(id, Listener::Client(c.tag()))
            {
                self.ui_register_for(id, c);
            }
        }
    }

    /// **W8b `ProcessUIMessageRemovalData`**: the zero-count entries leave their arrays — the
    /// one table's (item FT8).
    pub fn process_ui_message_removals(&mut self) {
        self.ui.gameplay.gm_process_removals();
    }

    /// **W8e `BroadcastGlobalMessage(3, 0)`**: id 3's array, one call per listener — nothing
    /// else ticks. Item FT8: the ONE table, every tree's listeners in it (`framework.md` §4.1).
    pub fn broadcast_ui_tick(&mut self) {
        self.mouse.clock = self.now();
        self.broadcast_global(TICK, 0);
    }

    /// `UIElementManager::BroadcastGlobalMessage(id, param)` (`framework.md` §4.1; item FT8):
    /// one lookup of `id`'s array in the one table, then `ListenToGlobalMessage(id, param)` on
    /// each listener. A message with no listener dispatches to no one (id 5, `framework.md`
    /// §4.1's census).
    pub fn broadcast_global(&mut self, id: u32, param: u32) {
        for l in self.ui.gameplay.gm_listeners(id) {
            self.listen_to_global_message(id, param, l);
        }
    }

    /// The manager of tree `tree`, among the trees this App holds (the gameplay HUD, the open
    /// dialogs, the showing tooltip, the talk-focus popup).
    fn manager_by_tree(&mut self, tree: u32) -> Option<&mut ac_ui::tree::UiManager> {
        if self.ui.gameplay.tree_id == tree {
            return Some(&mut self.ui.gameplay);
        }
        if let Some(d) = self.dialogs.open_mut().find(|d| d.mgr.tree_id == tree) {
            return Some(&mut d.mgr);
        }
        if let Some(t) = self
            .tooltips
            .showing_mut()
            .filter(|t| t.mgr.tree_id == tree)
        {
            return Some(&mut t.mgr);
        }
        if let Some(t) = self.talk_focus.tree.as_mut().filter(|t| t.tree_id == tree) {
            return Some(t);
        }
        None
    }

    /// One listener's `ListenToGlobalMessage(id, param)`.
    fn listen_to_global_message(&mut self, id: u32, param: u32, l: Listener) {
        match l {
            Listener::Media(tree, el) => {
                if id != TICK {
                    return;
                }
                let (now, hide) = (self.now(), self.ui.hide_prop);
                if let Some(m) = self.manager_by_tree(tree) {
                    m.media_tick(el, now, hide);
                }
            }
            Listener::Scrollbar(tree, sb) => {
                if id != TICK {
                    return;
                }
                let now = self.now();
                if let Some(m) = self.manager_by_tree(tree) {
                    m.tick_scrollbar(sb, now);
                }
            }
            // Item UT2 — message 3 to a hot Button held down (`widgets.md` §4.8.5 item 3).
            Listener::HotButton => {
                if id != TICK {
                    return;
                }
                let hot = self
                    .mouse
                    .hot_click_tick(&mut self.ui.gameplay, &self.ui.input);
                if !hot.is_empty() {
                    self.handle_notices(hot);
                }
            }
            // `UIElement_Text` while focused (`widgets.md` §4.5.2 item 6): `Global_Loop`, the
            // band and the caret to `DrawSelf`.
            Listener::Text(tree, el) => {
                if id != TICK {
                    return;
                }
                if tree == self.ui.gameplay.tree_id {
                    self.text_global_loop(el);
                } else if self.dialogs.open().any(|d| d.mgr.tree_id == tree) {
                    // The Save As field's `Global_Loop` (`widgets.md` §4.5.2 item 6).
                    self.kb_text_dialog_tick();
                }
            }
            Listener::Client(tag) => {
                if let Some(c) = ClientListener::from_tag(tag) {
                    self.listen_client(id, param, c);
                }
            }
        }
    }

    /// A game-layer panel class's `ListenToGlobalMessage(id, param)`.
    fn listen_client(&mut self, id: u32, param: u32, c: ClientListener) {
        match (id, c) {
            (TICK, ClientListener::ItemCells) => self.tick_cooldown_heartbeat(),
            (TICK, ClientListener::SmartBoxUi) => {
                // `gmSmartBoxUI::UseTime`: `UpdateCamera` (the fade write, item CF1), then the
                // `@framerate` meter while shown. (The viewport's hover pick, and with it
                // `find_object`'s in-view store of 0, is the wrapper's `Global_Loop` arm —
                // item PICK1, `App::arm_world_pick`.)
                self.update_player_fade();
                self.smartbox_use_time_meter();
            }
            (TICK, ClientListener::MainChatUi) => {
                self.tick_talk_focus_tracker();
                self.tick_chat_opacity();
            }
            (TICK, ClientListener::SpewBoxUi) => self.spewbox_update(),
            (TICK, ClientListener::VendorUi) => self.vendor_drag_over_tick(),
            (TICK, ClientListener::UiFlow) => self.tick_flow(),
            (TICK, ClientListener::ExaminationUi) => self.examine_use_time(),
            (TICK, ClientListener::JournalUi) => self.journal_tick(),
            (TICK, ClientListener::ContractsUi) => self.contracts_tick(),
            (TICK, ClientListener::MapUi) => self.map_tick(),
            (TICK, ClientListener::ResolutionMenu) => {
                self.tick_resolution_confirm();
                if self.resolution_confirm.is_none() {
                    self.ui_unregister(ClientListener::ResolutionMenu);
                }
            }
            (TICK, ClientListener::LinkStatusUi) => self.link_status_tick(),
            (TICK, ClientListener::EffectsUi) => self.effects_tick(),
            (TICK, ClientListener::RadarUi) => self.radar_tick(),
            (TICK, ClientListener::BarberUi) => self.barber_tick(),
            (TICK, ClientListener::PortalStormIndicator) => self.portal_storm_lapse(),
            // Global 1 (a key action's start edge): `gmGamePlayUI::ListenToGlobalMessage` →
            // `HandleKeyPress` — the same channel a real keypress rides (`framework.md` §4.1,
            // §3.16.2), which is what makes Exit Game's `BroadcastGlobalMessage(1, EXITGAME)`
            // an ordinary synthesised action. [DERIVED — retail's 11 id-1 registrants (the
            // toolbars, the chargen page, …) are one dispatcher body here, `key_press_event`.]
            (1, ClientListener::GamePlayUi) => self.key_press_event(param),
            // Global 0xE — a display reset: `LoadScreenLayout("#auto")` at the root's NEW size
            // unless the session is ending; the result is ignored (`ui/panels.md` §5.3.8
            // `#auto` (2); item OP4).
            (0xE, ClientListener::GamePlayUi) => {
                if !self.to_char_select {
                    let loaded = self.load_screen_layout(crate::layoutfile::AUTO);
                    self.log(&format!(
                        "global 0x0E: #auto layout at {}x{} — {}",
                        self.ui.display.0,
                        self.ui.display.1,
                        if loaded { "loaded" } else { "no file" }
                    ));
                }
            }
            // Global 0xC's two subscribers (`panels.md` §6.10.1 / §6.33.11), in the array's
            // order. [DERIVED — the order between the two is UNKNOWN; the Config page registers
            // first here (item KB1).]
            (0xC, ClientListener::ConfigUi) => self.config_set_mouse_turning_defaults(),
            (0xC, ClientListener::ActionKeyMap) => self.kb_set_mouse_turning_defaults(),
            // Global 0xB — login complete (`framework.md` §4.1): `gmJournalUI` loads its file
            // the first time (`ui/journal.md` §4.1, item JN1).
            (0xB, ClientListener::JournalUi) => self.journal_login_complete(),
            // Global 0xD — LockUI changed (`framework.md` §4.1): the floaty windows'
            // `UpdateLockedStatus` (`panels.md` §5.3.2) reads the option just written.
            // [DERIVED — retail's 12 id-0xD registrants (one per floaty window) are one body
            // here, `UiEnv::set_lock_ui`.]
            (0xD, ClientListener::FloatyWindows) => {
                let locked = self.player_option(crate::play::hud::PLAYER_OPTION_LOCK_UI);
                self.ui.set_lock_ui(locked);
            }
            _ => {}
        }
    }

    /// The focused Text's message-3 arm, by which Text it is: the chat entry
    /// (`tick_chat_entry_caret`), a chat log (its band), or an editable field.
    fn text_global_loop(&mut self, el: usize) {
        if el >= self.ui.gameplay.elements.len() {
            return;
        }
        if self.is_chat_entry(el) {
            self.tick_chat_entry_caret();
        } else if self.is_chat_log(el) {
            self.tick_chat_log_band(el);
        } else {
            self.tick_text_fields();
        }
    }

    /// **The focus edges — element message `0x2F`** (`framework.md` §3.8): a focus the
    /// dispatcher moved runs its owners' listeners here at the latest, one compare of the
    /// tree's focus against the last seen. Not a message-3 listener. [DERIVED — retail runs
    /// the owners inside `SetFocus`'s `0x2F` delivery; ours at the frame's UI step, from one
    /// compare (the "next tick" pattern the journal's edges used before FT1).]
    pub fn deliver_focus_edges(&mut self) {
        self.sync_focus_edges();
        self.chat_log_focus_edge();
    }

    /// **The visibility edges — element message `0x18`** (`framework.md` §3.16.4): the
    /// `OnVisibilityChanged` bodies of the panels that have one, run only on a frame some
    /// visibility bit flipped (`UiManager::visibility_rev` moved) — never per frame. Not a
    /// message-3 listener (frame-loop audit E9). [DERIVED — retail delivers `0x18` to the
    /// element inside `SetVisible`; ours runs the panels' bodies at the frame's UI step when
    /// the tree's visibility revision moved, each body on its own shown-edge.]
    pub fn deliver_visibility_edges(&mut self) {
        let rev = self.ui.gameplay.visibility_rev;
        if rev == self.visibility_rev_seen {
            return;
        }
        self.visibility_rev_seen = rev;
        // `0x18`'s show arms: the stat pages', the Vitae and Character Information `Update`s.
        self.hud_show_edges();
        // The while-shown listeners' register / unregister (`physics/frame.md` §3.7.3).
        self.effects_visibility_edge();
        self.radar_visibility_edge();
        self.tick_chat_options_visibility();
        self.tick_char_options_visibility();
        self.tick_config_options_visibility();
        self.journal_visibility_edges();
        self.book_visibility_edges();
        self.contracts_visibility_edge();
        self.map_visibility_edge();
    }
}

impl App {
    /// `gmEffectsUI`'s `0x18`: shown → `RegisterForGlobalMessage(3)`; hidden → unregister
    /// (`physics/frame.md` §3.7.3 "while shown"; item FT4). Either effects window counts.
    pub fn effects_visibility_edge(&mut self) {
        let shown = crate::play::launchedui::EFFECTS_WINDOWS
            .iter()
            .any(|(pid, _)| {
                self.ui
                    .panel_tab(*pid)
                    .is_some_and(|r| self.ui.gameplay.is_shown(r))
            });
        let registered = self.ui_is_registered(ClientListener::EffectsUi);
        if shown && !registered {
            self.ui_register(ClientListener::EffectsUi);
        } else if !shown && registered {
            self.ui_unregister(ClientListener::EffectsUi);
        }
    }

    /// `gmRadarUI`'s `0x18`: re-subscribed on each show, dropped on each hide (§3.7.3; item
    /// FT4).
    pub fn radar_visibility_edge(&mut self) {
        let shown = self
            .ui
            .gameplay
            .get_element(crate::play::hud::RADAR_ELEMENT)
            .is_some_and(|r| self.ui.gameplay.is_shown(r));
        let registered = self.ui_is_registered(ClientListener::RadarUi);
        if shown && !registered {
            self.ui_register(ClientListener::RadarUi);
        } else if !shown && registered {
            self.ui_unregister(ClientListener::RadarUi);
        }
    }
}

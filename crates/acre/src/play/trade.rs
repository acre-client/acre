//! The secure trade window in play — `gmSecureTradeUI` (`ui/panels.md` §6.7) over the M11
//! trade window, item TR1.
//!
//! The wire and the `Trade` mirror are `ac_world_interact::trade::TradeWindow` (applied by the
//! session); this module is the PANEL: shown on `0x01FD`'s `RecvNotice_RegisterTrade` through
//! `gmEnvPanelUI`'s exclusivity (`panels.md` §5.4.3 — the same policy as the docked shell, over
//! the world-interaction band), the accept control's three states and its click switch
//! (`net/messages-inbound.md` §3.17.5.1), `UpdateTradeButtonState`, the notices, Clear All
//! (`0x0204`), the partner watch at 5.0 through the range-handler machine
//! (`net/messages-outbound.md` §3.16.2.1), the self list's drop (`panels.md` §6.20.6) and the
//! use gesture's open (`0x01F6`, peace mode only).

use ac_proto::tradeevents::TradeEvent;
use ac_types::ObjectId;
use ac_ui::panels::securetrade as ids;
use ac_ui::toggles::DockedRegion;
use ac_ui::tree::{STATE_CHECKED, STATE_GHOSTED, STATE_NORMAL};
use ac_world_interact::trade::{AcceptGesture, TradeWindow, PARTNER_RANGE};

use super::app::App;
use crate::rangecheck::RangeHandler;

/// classic_floatyenvpanel's window (`panels.md` §5.3.1, window id 6): the host of the five
/// world-interaction panels, each a direct child keyed by its `PanelID`.
pub const ENV_WINDOW: u32 = 0x1000_05FD;
/// The panel's close button (`ListenToElementMessage` message 1 → hide).
pub const CLOSE_BUTTON: u32 = 0x1000_008B;
/// `CHECK_TRADE_INTERVAL` (`messages-outbound.md` §3.16.2.1 item 1).
pub const CHECK_TRADE_INTERVAL: f64 = 1.0;

/// `gmEnvPanelUI`'s band: the env window as both shell and container, its panels hidden
/// (`gmPanelUI::SetupChildren`'s rule, which §5.4.3 says the env panel applies too).
pub fn env_region(
    mgr: &mut ac_ui::tree::UiManager,
    input: &ac_ui::input::InputProps,
) -> Option<DockedRegion> {
    let region = DockedRegion::new(mgr, ENV_WINDOW, ENV_WINDOW)?;
    let kids = mgr.elements[region.container].children.clone();
    for c in kids {
        if input.panel_id_of(mgr, c).is_some() {
            mgr.set_visible(c, false);
        }
    }
    mgr.set_visible(region.shell, false);
    Some(region)
}

impl App {
    /// The trade panel's root in this tree — the env window's child holding the partner
    /// name (the base-referenced root takes its referencing element's id) — and its
    /// `PanelID`.
    fn trade_panel(&self) -> Option<(usize, u32)> {
        let mgr = &self.ui.gameplay;
        let shell = mgr.get_element(ENV_WINDOW)?;
        let mut n = mgr.get_element(ids::OTHER_NAME)?;
        while mgr.elements[n].parent != Some(shell) {
            n = mgr.elements[n].parent?;
        }
        Some((n, self.ui.input.panel_id_of(mgr, n)?))
    }

    /// `SetVisible` on the trade panel → [`App::env_panel_visible`].
    fn trade_panel_visible(&mut self, shown: bool) {
        let Some((root, pid)) = self.trade_panel() else {
            self.log("trade: the securetrade panel is not in the gameplay tree");
            return;
        };
        self.env_panel_visible(root, pid, shown);
    }

    /// `SetVisible` on an env-band panel → element `0x18` → `gmEnvPanelUI`'s policy
    /// (`panels.md` §5.4.3's env note): showing a NEW child hides the shown one, then
    /// `ResizeTo(own width, the child's height)`s the env window; hiding the shown child
    /// hides the env window (nothing is remembered). Every panel whose effective visibility
    /// dropped runs its `OnVisibilityChanged(false)` — the trade panel's (§6.7.1 item 4:
    /// the range watch dropped, `0x01F7`, `Reset`) and the vendor's (§6.6.3 item 4).
    pub fn env_panel_visible(&mut self, root: usize, pid: u32, shown: bool) {
        let trade = self.trade_panel().map(|(r, _)| r);
        let vendor = self.vendor_panel().map(|(r, _)| r);
        let ground = self.ui.index_of(ac_ui::panels::external::ROOT);
        let was = |app: &App, r: Option<usize>| r.is_some_and(|r| app.ui.gameplay.is_shown(r));
        let (trade_was, vendor_was) = (was(self, trade), was(self, vendor));
        let ground_was = was(self, ground);
        let salvage = self.salvage_panel().map(|(r, _)| r);
        let salvage_was = was(self, salvage);
        let slumlord = self.slumlord_panel().map(|(r, _)| r);
        let slumlord_was = was(self, slumlord);
        if let Some(mut env) = self.trade_env.take() {
            let current = env.shown();
            env.recv_set_panel_visibility(
                &mut self.ui.gameplay,
                &self.ui.input,
                self.ui.wprops.as_ref(),
                pid,
                shown,
            );
            if shown && current != Some(pid) {
                let w = self.ui.gameplay.elements[env.shell].rect.w;
                let h = self.ui.gameplay.elements[root].rect.h;
                let bounds = self.ui.input.bounds;
                self.ui.gameplay.resize_to(env.shell, w, h, bounds);
            }
            self.trade_env = Some(env);
        }
        if trade_was && !was(self, trade) {
            self.trade_on_hidden();
        }
        if vendor_was && !was(self, vendor) {
            self.vendor_on_hidden();
        }
        // `gmExternalContainerUI::OnVisibilityChanged(false)` → `CloseCurrentContainer`
        // (`panels.md` §6.26.6 item 4, item LT2).
        if ground_was && !was(self, ground) {
            self.ground_on_hidden();
        }
        // `gmSalvageUI::OnVisibilityChanged(false)` → `CloseSalvagePanel` (`panels.md`
        // §6.34.6, item SV1).
        if salvage_was && !was(self, salvage) {
            self.salvage_on_hidden();
        }
        // `gmSlumlordUI`'s own 0x18 flip (`ui/slumlord.md` §3, §8): every show and every hide
        // empties both lists; a hide drops the lord's range watch (item HP1).
        if slumlord_was != was(self, slumlord) {
            self.slumlord_on_visibility_changed(was(self, slumlord));
        }
    }

    /// `gmSecureTradeUI::OnVisibilityChanged(false)` (§6.7.1 item 4):
    /// `UnregisterAllObjectRangeHandlers(panel)`, `CloseTradeNegotiations` (`0x01F7`), `Reset`.
    fn trade_on_hidden(&mut self) {
        self.range_checks.unregister_all(RangeHandler::Trade);
        if let Some(action) = self.session.trade_window().map(TradeWindow::close) {
            let step = self.session.send_trade_action(&action);
            let _ = self.emit(&step);
            self.log("-> CloseTradeNegotiations (0x01F7) — the trade panel was hidden");
        }
        self.trade_panel_reset(&[]);
    }

    /// `CM_Trade::SendNotice_CloseTrade(word)` → its ONE receiver,
    /// `gmSecureTradeUI::RecvNotice_CloseTrade` (`panels.md` §6.7.7 items 1–3, item TR3): the
    /// panel's `Reset`, then `SetText("")` on the partner name `0x1000007E`. A local notice:
    /// it does not hide the panel, drop the range handler, print or send anything, and the
    /// word is never read. Its two callers are the server's `0x01FF` and `CleanUpGameUI`
    /// (`0x451`).
    /// `flushed`: the panel's rows the session model already emptied (item U1).
    pub fn trade_recv_close_trade(&mut self, word: u32, flushed: &[ObjectId]) {
        self.log(&format!(
            "trade: RecvNotice_CloseTrade({word:#x}) — Reset, the partner name blanked (nothing sent)"
        ));
        self.trade_panel_reset(flushed);
        self.trade_partner_blanked = true;
        self.trade_texts_write();
    }

    /// `gmGamePlayUI::~gmGamePlayUI` step 2 (`panels.md` §6.7.7 item 7, item TR3):
    /// `RemoveRootElement(0x10000495)` hides the gameplay root at once, and every shown
    /// panel below it runs its `OnVisibilityChanged(false)` — the trade panel's builds
    /// `0x01F7` (§6.7.1 item 4), the vendor's is §6.6.3 item 4. Runs before
    /// `OnEndCharacterSession`'s `CleanUpGameUI`.
    pub fn gameplay_root_removed(&mut self) {
        let trade = self.trade_panel().map(|(r, _)| r);
        let vendor = self.vendor_panel().map(|(r, _)| r);
        let ground = self.ui.index_of(ac_ui::panels::external::ROOT);
        let was = |app: &App, r: Option<usize>| r.is_some_and(|r| app.ui.gameplay.is_shown(r));
        let (trade_was, vendor_was) = (was(self, trade), was(self, vendor));
        let ground_was = was(self, ground);
        let salvage = self.salvage_panel().map(|(r, _)| r);
        let salvage_was = was(self, salvage);
        let slumlord = self.slumlord_panel().map(|(r, _)| r);
        let slumlord_was = was(self, slumlord);
        let root = self.ui.gameplay_root;
        self.ui.gameplay.set_visible(root, false);
        // `gmJournalUI::OnVisibilityChanged(false)` — the logout hide saves the journal
        // when it was showing (`ui/journal.md` §3.3, item JN1).
        self.journal_visibility_edges();
        if trade_was && !was(self, trade) {
            self.log("leaving the world: the gameplay root hidden — the trade panel's hide arm");
            self.trade_on_hidden();
        }
        if vendor_was && !was(self, vendor) {
            self.vendor_on_hidden();
        }
        // `gmExternalContainerUI::OnVisibilityChanged(false)` → `CloseCurrentContainer`
        // (`panels.md` §6.26.6 item 4, item LT2).
        if ground_was && !was(self, ground) {
            self.ground_on_hidden();
        }
        // `gmSalvageUI::OnVisibilityChanged(false)` → `CloseSalvagePanel` (`panels.md`
        // §6.34.6, item SV1).
        if salvage_was && !was(self, salvage) {
            self.salvage_on_hidden();
        }
        // `gmSlumlordUI`'s own 0x18 flip (`ui/slumlord.md` §3, §8): every show and every hide
        // empties both lists; a hide drops the lord's range watch (item HP1).
        if slumlord_was != was(self, slumlord) {
            self.slumlord_on_visibility_changed(was(self, slumlord));
        }
    }

    fn trade_button_set_state(&mut self, state: u32) {
        if let Some(e) = self.ui.index_of(ids::ACCEPT_BUTTON) {
            self.ui.gameplay.set_button_state(e, state);
        }
    }

    fn trade_indicator_set_state(&mut self, state: u32) {
        if let Some(e) = self.ui.index_of(ids::OTHER_STATUS) {
            self.ui.gameplay.set_state(e, state);
        }
    }

    /// `UpdateTradeButtonState` (§3.17.5.1 item 4): with `n` the two lists' item counts,
    /// three tests in order — 6 and `n == 0` → `0xD`; 1 and `n == 0` → `0xD`; `0xD` and
    /// `n > 0` → 1.
    pub fn trade_update_button_state(&mut self) {
        let n = self
            .session
            .trade_window()
            .map_or(0, |w| w.panel_self.len() + w.panel_partner.len());
        let Some(e) = self.ui.index_of(ids::ACCEPT_BUTTON) else {
            return;
        };
        let state = |app: &App| app.ui.gameplay.elements[e].cur_state;
        if state(self) == STATE_CHECKED && n == 0 {
            self.trade_button_set_state(STATE_GHOSTED);
        }
        if state(self) == STATE_NORMAL && n == 0 {
            self.trade_button_set_state(STATE_GHOSTED);
        }
        if state(self) == STATE_GHOSTED && n > 0 {
            self.trade_button_set_state(STATE_NORMAL);
        }
    }

    /// The accept control at build: its `m_state` is only ever 1, 6 or `0xD` outside a press
    /// (§3.17.5.1 item 1) — the Button's computed look, not the desc's raw `default_state`,
    /// which this tree enters as-is. Enter the look, then `UpdateTradeButtonState`.
    pub fn trade_button_init(&mut self) {
        if let Some(e) = self.ui.index_of(ids::ACCEPT_BUTTON) {
            let s = self.ui.gameplay.elements[e].cur_state;
            if ![STATE_NORMAL, STATE_CHECKED, STATE_GHOSTED].contains(&s) {
                self.ui.gameplay.set_state(e, STATE_NORMAL);
            }
        }
        self.trade_update_button_state();
    }

    /// The panel's `Reset` (§3.17.5.1 item 5, §6.7.2–§6.7.4): `FlushTradeLists` — every item of
    /// MY list back to `tradeState` 0 and nothing else (item U1: salvage and slumlord write the
    /// same word, so their marks stay), both panel lists emptied (the `Trade` object is not
    /// touched) — the indicator `0xD`, the two labels (bound), the partner name re-written
    /// (bound), the update. `flushed` is MY list as it stood when the session model's own
    /// arm (`0x0205` / `0x0208` / `0x01FF`) already emptied it; a hide passes none.
    fn trade_panel_reset(&mut self, flushed: &[ObjectId]) {
        // `Reset` re-writes the partner name from `ClientTradeSystem`'s partner (§6.7.3 item 4).
        self.trade_partner_blanked = false;
        let mut mine: Vec<u32> = flushed.iter().map(|o| o.0).collect();
        if let Some(w) = self.session.trade_window() {
            mine.extend(w.panel_self.iter().map(|o| o.0));
        }
        for id in mine {
            self.set_trade_state(id, 0);
        }
        if let Some(w) = self.session.trade_window_mut() {
            w.panel_self.clear();
            w.panel_partner.clear();
        }
        self.trade_indicator_set_state(STATE_GHOSTED);
        self.trade_update_button_state();
        self.trade_texts_write();
    }

    /// The panel's three texts (item DD1 stage 2): `SetTradePartner` — the partner's
    /// `GetObjectNameWide(id, 2)`, blank with none (§6.7.3 item 3) — and `SetMyItemNumber` /
    /// `SetOtherItemNumber` — `ID_SecureTrade_TotalItemsLabel` with `ITEMS` = that side's
    /// panel row count (§6.7.2).
    /// [DERIVED — §6.7.2 / §6.7.3 name each writer; this writes all three wherever one of
    /// them runs, so an unchanged text is marked too (same pixels)]
    pub fn trade_texts_write(&mut self) {
        use ac_ui::panels::securetrade as st;
        let Some(entry) = self.ui.text_props().map(|tp| tp.entry) else {
            return;
        };
        let (partner, mine, theirs) = match self.session.trade_window() {
            Some(w) => (w.trade.partner, w.panel_self.len(), w.panel_partner.len()),
            None => (0, 0, 0),
        };
        let name = if partner == 0 || self.trade_partner_blanked {
            String::new()
        } else {
            self.object_name(partner)
        };
        let strings = crate::panels::launched::Strings {
            tables: &self.ui.strings,
            fmt: &self.ui.number_format,
        };
        let count = |n: usize| {
            strings.ui("ID_SecureTrade_TotalItemsLabel", &move |v| {
                (v == "ITEMS").then_some(ac_dat::stringtable::VarValue::Int(n as i64))
            })
        };
        let texts = [
            (st::OTHER_NAME, name),
            (st::SELF_ITEMS_LABEL, count(mine)),
            (st::OTHER_ITEMS_LABEL, count(theirs)),
        ];
        let w = texts
            .into_iter()
            .flat_map(|(id, t)| {
                self.ui
                    .gameplay
                    .find_all(id)
                    .into_iter()
                    .map(move |i| (i, crate::panels::held::Held::Text(Some(t.clone()))))
            })
            .collect();
        crate::panels::held::apply(&mut self.ui.gameplay, entry, w);
    }

    /// One applied `CM_Trade` event → the panel's notice (§3.17.3–§3.17.7, §3.17.5.1).
    pub fn trade_notice(
        &mut self,
        event: &TradeEvent,
        applied: &ac_world_interact::trade::Applied,
    ) {
        use ac_world_interact::trade::Applied as A;
        let own = self.session.player_id().map_or(0, |p| p.0);
        match (event, applied) {
            // `RecvNotice_RegisterTrade`: show, `SetTradePartner`, and the partner watch at
            // 5.0 (cylinder, 3-D), every `CHECK_TRADE_INTERVAL`, no timeout.
            (_, A::Registered { partner, .. }) => {
                // `SetTradePartner` writes the name (item TR3's blank undone).
                self.trade_partner_blanked = false;
                self.trade_panel_visible(true);
                let now = self.now();
                self.range_checks.register(
                    RangeHandler::Trade,
                    *partner,
                    f64::from(PARTNER_RANGE),
                    true,
                    false,
                    CHECK_TRADE_INTERVAL,
                    0.0,
                    now,
                );
                self.trade_update_button_state();
                self.log(&format!(
                    "trade: open with {} (0x01FD) — watching at {} m",
                    self.object_name(*partner),
                    PARTNER_RANGE
                ));
                // §6.7.5 item 6: a drop-on-player waiting on this partner is replayed
                // (the first arm now — the item is added and `0x01F8` sent); the latch is
                // zeroed whether or not it replayed.
                if let Some((target, item)) = self.trade_attempt.take() {
                    if target == *partner {
                        self.trade_attempt_item(target, item);
                    }
                }
            }
            (TradeEvent::Accept { who }, _) => {
                if *who == 0 {
                    self.trade_button_set_state(STATE_NORMAL);
                    self.trade_update_button_state();
                } else if *who == own {
                    self.trade_button_set_state(STATE_CHECKED);
                    self.trade_update_button_state();
                } else {
                    self.trade_indicator_set_state(STATE_CHECKED);
                }
            }
            (TradeEvent::Decline { who }, _) => {
                if *who == own {
                    self.trade_button_set_state(STATE_NORMAL);
                    self.trade_update_button_state();
                } else {
                    self.trade_indicator_set_state(STATE_GHOSTED);
                }
            }
            // `Handle_Trade__Recv_CloseTrade` (§6.7.3 item 5, §6.7.7 item 4): the fixed line,
            // then `SendNotice_CloseTrade(reason)` — the ONE notice body (item TR3).
            (_, A::Closed { reason, panel_self }) => {
                self.add_text_to_scroll("The trade has been cancelled.", 0x1A, 0);
                self.trade_recv_close_trade(*reason, panel_self);
            }
            (_, A::Reset { panel_self, .. } | A::PanelCleared { panel_self }) => {
                self.trade_panel_reset(panel_self)
            }
            // `AddPartnerItem` (§3.17.4): the partner's item — and its contents
            // (`RemoveContentsFromDestructionQueue`) — out of the destruction queue before
            // it is added, so the lost-object sweep cannot reap it mid-trade.
            (_, A::Added { unqueue, item }) => {
                // `AddMyItem` (§6.7.4): the echo marks an item it lists.
                if unqueue.is_none() {
                    self.set_trade_state(item.0, 1);
                }
                if let Some(item) = unqueue {
                    let contents = crate::items::pack_items(self.session.inventory(), *item);
                    self.objmaint.remove_object_to_be_destroyed(item.0);
                    for c in contents {
                        self.objmaint.remove_object_to_be_destroyed(c);
                    }
                }
                self.trade_update_button_state()
            }
            // `RemoveItem` — my item leaves my list: its `tradeState` back to 0 (§6.7.4).
            (TradeEvent::Remove { side: 1, .. }, A::Removed { item, .. })
            | (_, A::Refused { item, .. }) => {
                self.set_trade_state(item.0, 0);
                self.trade_update_button_state();
            }
            (_, A::Removed { .. }) => self.trade_update_button_state(),
            _ => {}
        }
        self.trade_texts_write();
    }

    /// `gmSecureTradeUI::ListenToElementMessage`, message 1 (§3.17.5.1 item 3): the accept
    /// toggle, Clear All (`0x0204`) and the close (hide). Answers whether `element` was one.
    pub fn trade_button_press(&mut self, element: usize) -> bool {
        let owner = |app: &App, id: u32| {
            app.ui
                .index_of(id)
                .filter(|&b| b == element || app.ui.gameplay.is_descendant(element, b))
        };
        if let Some(b) = owner(self, ids::ACCEPT_BUTTON) {
            // The Button's release has already toggled `highlighted` and run `UpdateState_`
            // (`widgets.md` §4.4.3 item 3, item WG1): the handler reads the state it left.
            let now = self.ui.gameplay.elements[b].cur_state;
            match now {
                STATE_CHECKED => {
                    self.trade_accept_the_trade();
                    self.trade_button_set_state(STATE_CHECKED);
                }
                STATE_NORMAL => {
                    self.trade_decline_the_trade();
                    self.trade_button_set_state(STATE_NORMAL);
                }
                _ => {}
            }
            self.trade_update_button_state();
            return true;
        }
        if owner(self, ids::CLEAR_ALL_BUTTON).is_some() {
            if let Some(action) = self.session.trade_window().map(TradeWindow::reset) {
                let step = self.session.send_trade_action(&action);
                let _ = self.emit(&step);
                self.log("-> ResetTrade (0x0204)");
            }
            return true;
        }
        if owner(self, CLOSE_BUTTON).is_some() {
            // Message 1 → `SetVisible(0)` → `OnVisibilityChanged(false)` (§6.7.1 item 4).
            self.trade_panel_visible(false);
            return true;
        }
        false
    }

    /// `AcceptTheTrade` (§3.16.7): the length check → the whole window, or the empty
    /// out-of-sync report.
    fn trade_accept_the_trade(&mut self) {
        let Some(g) = self
            .session
            .trade_window_mut()
            .map(TradeWindow::accept_gesture)
        else {
            return;
        };
        let (action, what) = match g {
            AcceptGesture::Accept(a) => (a, "AcceptTrade (0x01FA)"),
            AcceptGesture::OutOfSync(a) => {
                (a, "AcceptTrade (0x01FA) — the empty out-of-sync report")
            }
        };
        let step = self.session.send_trade_action(&action);
        let _ = self.emit(&step);
        self.log(&format!("-> {what}"));
    }

    /// `DeclineTheTrade`: `_accepted = 0`, then `0x01FB`.
    fn trade_decline_the_trade(&mut self) {
        let Some(action) = self.session.trade_window_mut().map(TradeWindow::decline) else {
            return;
        };
        let step = self.session.send_trade_action(&action);
        let _ = self.emit(&step);
        self.log("-> DeclineTrade (0x01FB)");
    }

    /// `gmSecureTradeUI::OnObjectRangeExit(id)` (§3.16.2.1 item 3): the partner →
    /// `CloseTradeNegotiations` (`0x01F7`) and `Reset`; anything else nothing.
    pub fn trade_range_exit(&mut self, id: u32) {
        let partner = self.session.trade_window().map_or(0, |w| w.trade.partner);
        if id == 0 || id != partner {
            return;
        }
        let Some(action) = self.session.trade_window().map(TradeWindow::close) else {
            return;
        };
        let step = self.session.send_trade_action(&action);
        let _ = self.emit(&step);
        self.log(&format!(
            "-> CloseTradeNegotiations (0x01F7) — {} left the {} m trade range",
            self.object_name(id),
            PARTNER_RANGE
        ));
        self.trade_panel_reset(&[]);
    }

    /// `ClientTradeSystem::AttemptToOpenTradeNegotiations(partner)` (§3.16.2): only in peace
    /// mode (1) → `0x01F6`; otherwise a local line and nothing on the wire.
    pub fn trade_attempt_open(&mut self, partner: u32) {
        let mode = self.session.combat().combat_mode().to_wire();
        match TradeWindow::open_trade(ObjectId(partner), mode) {
            Some(action) => {
                let step = self.session.send_trade_action(&action);
                let _ = self.emit(&step);
                self.log(&format!(
                    "-> OpenTradeNegotiations {} (0x01F6)",
                    self.object_name(partner)
                ));
            }
            // §6.7.5 item 5: the local line at chat type `0x1A`; nothing sent.
            None => self.add_text_to_scroll("You need to be in peace mode to trade.", 0x1A, 0),
        }
    }

    /// `gmSecureTradeUI::DragItemAcceptable(object, quiet)` (`panels.md` §6.20.6): refuse an
    /// object the player does not own (the sentence on a drop only) or one already in the
    /// player's own trade list.
    pub fn trade_drag_acceptable(&mut self, object: u32, quiet: bool) -> bool {
        if !self.owned_by_player(object) {
            // §6.20.6 (A·R408, item CT3): on the drop only, a chat line at type `0x1A`.
            if !quiet {
                self.add_text_to_scroll("You can only trade items you are carrying", 0x1A, 0);
            }
            return false;
        }
        !self
            .session
            .trade_window()
            .is_some_and(|w| w.panel_self.iter().any(|o| o.0 == object))
    }

    /// A drop on the self list: acceptable → [`App::trade_add_item`].
    pub fn trade_drop(&mut self, object: u32) {
        if object == 0 || !self.trade_drag_acceptable(object, false) {
            return;
        }
        self.trade_add_item(object);
    }

    /// `gmSecureTradeUI::AddItem(item, slot 0)` (§6.7.5 item 3): a container WITH contents is
    /// not itself added — *"Trading contents of %s"* and each contained item added the same
    /// way; otherwise `SetTradeState(1)`, the row into my list (locally, before the send), my
    /// label (bound), `UpdateTradeButtonState`, then `0x01F8 {item, 0}` (the slot word 0 —
    /// every captured send, `messages-outbound.md` §3.16.3).
    pub fn trade_add_item(&mut self, item: u32) {
        let contents = crate::items::pack_items(self.session.inventory(), ObjectId(item));
        if !contents.is_empty() {
            let line = format!("Trading contents of {}", self.object_name(item));
            self.add_text_to_scroll(&line, 0x1A, 0);
            for c in contents {
                self.trade_add_item(c);
            }
            return;
        }
        let Some(w) = self.session.trade_window_mut() else {
            return;
        };
        if !w.add_self_local(ObjectId(item)) {
            return;
        }
        let action = w.add_item(ObjectId(item));
        self.set_trade_state(item, 1);
        self.trade_update_button_state();
        // `AddMyItem` → `SetMyItemNumber` (§6.7.2).
        self.trade_texts_write();
        let step = self.session.send_trade_action(&action);
        let _ = self.emit(&step);
        self.log(&format!(
            "-> AddToTrade {} (0x01F8)",
            self.object_name(item)
        ));
    }

    /// `ClientTradeSystem::AttemptToTradeItem(target, item)` (§6.7.5 item 2) — a drop on a
    /// player with `DragItemOnPlayerOpensSecureTrade` on. Nothing unless the item is mine; then
    /// by the stored partner: the target → `TradeAnItemForDummies`; someone else → the local
    /// line, nothing sent; none → the ordinary use on the player and the pair latched for
    /// the next `0x01FD`.
    pub fn trade_attempt_item(&mut self, target: u32, item: u32) {
        if item == 0 || !self.owned_by_player(item) {
            return;
        }
        let partner = self.session.trade_window().map_or(0, |w| w.trade.partner);
        if partner == target {
            self.trade_an_item_for_dummies(item);
        } else if partner != 0 {
            self.add_text_to_scroll("You are already trading with someone else.", 0x1A, 0);
        } else {
            self.use_object(target);
            self.trade_attempt = Some((target, item));
        }
    }

    /// `gmSecureTradeUI::TradeAnItemForDummies(item)` (§6.7.5 item 3): an item already in my
    /// list → nothing; the item is the selection with the split slider short of its maximum →
    /// *"You must split the stack before trading it."*, nothing added; otherwise `AddItem`.
    fn trade_an_item_for_dummies(&mut self, item: u32) {
        if self
            .session
            .trade_window()
            .is_some_and(|w| w.panel_self.contains(&ObjectId(item)))
        {
            return;
        }
        let selected = self.selected.as_ref().map(|(g, _)| *g);
        if selected == Some(item) && self.split.split_size != self.split.max_split_size {
            self.add_text_to_scroll("You must split the stack before trading it.", 0x1A, 0);
            return;
        }
        self.trade_add_item(item);
    }
}

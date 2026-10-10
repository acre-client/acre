//! The formed-fellowship panel's six buttons, their states, the Open/Close label and the
//! list selection — items FE2, FE3.
//!
//! `net/messages-outbound.md` §3.13.4: every fellowship sender has ONE caller, a method of
//! `gmFellowshipUI`, reached by one button of `m_pInAFellowshipFrame` `0x10000275`
//! (`ui/panels.md` §6.5): Leader `0x1000027B`, Quit `0x1000027C`, Open/Close `0x1000027D`,
//! Recruit `0x1000027E`, Dismiss `0x1000027F`, Disband `0x10000280`. The senders and the
//! six local refusals are `ac_social::FellowshipModel`'s; this is the panel that calls them.
//!
//! Two selections (§3.13.4 consequence 2): Recruit reads the WORLD selection
//! (`ACCWeenieObject::selectedID`), Leader and Dismiss read `m_iidSelectedFellow` — the
//! row selected in the panel's list box `0x10000279`.
//!
//! `ui/panels.md` §6.5.1 (A·R244, item FE3): `UpdateButtons` is the ONE writer of the six
//! buttons' states (1 / 0xD) and of the Open/Close label; it runs from the list's row
//! messages, the Open press and `UpdateFellowSelection` (every world-selection change and
//! the end of every `Update`).

use ac_social::fellowship::Applied;
use ac_social::FellowshipRefused;
use ac_types::ObjectId;
use ac_ui::panels::fellowship as ids;
use ac_ui::tree::{ListBoxMessage, ListBoxPress};

use super::app::App;

/// `SendNotice_DisplayStringInfo`'s type for every fellowship refusal (§3.13.5).
const REFUSAL_TYPE: u32 = 0x1A;
/// §6.5.1 item 3: `1` enabled, `0xD` ghosted — the only two states written.
const ENABLED: u32 = 1;
const GHOSTED: u32 = ac_ui::tree::STATE_GHOSTED;

impl App {
    /// `gmFellowshipUI::ListenToElementMessage` on a click of one of the six buttons.
    /// Answers whether `element` is (inside) one of them.
    pub fn fellowship_button_press(&mut self, element: usize) -> bool {
        let mut n = Some(element);
        let id = loop {
            let Some(k) = n else {
                return false;
            };
            let id = self.ui.gameplay.elements[k].desc.element_id;
            if matches!(
                id,
                ids::LEADER_BUTTON
                    | ids::QUIT_BUTTON
                    | ids::OPEN_BUTTON
                    | ids::RECRUIT_BUTTON
                    | ids::DISMISS_BUTTON
                    | ids::DISBAND_BUTTON
            ) {
                break id;
            }
            n = self.ui.gameplay.elements[k].parent;
        };
        let target = ObjectId(self.fellow_selected.unwrap_or(0));
        let sent = match id {
            // `AssignLeadershipToFellow` on `m_iidSelectedFellow`.
            ids::LEADER_BUTTON => self
                .session
                .fellowship()
                .assign_new_leader(target)
                .map(|p| vec![p]),
            // §3.13.4's compound Quit: the leader of a fellowship with another member
            // hands leadership to a non-leader first, then `0x00A3 0`.
            ids::QUIT_BUTTON => self.session.fellowship().quit(),
            // §3.13.3 / §6.5.1 item 5: the local `_open_fellow` flipped first, the result
            // sent, then `UpdateButtons` (below) — the label flips at the press.
            ids::OPEN_BUTTON => self
                .session
                .fellowship_mut()
                .toggle_openness()
                .map(|p| vec![p]),
            // `RecruitFellow` on the WORLD selection.
            ids::RECRUIT_BUTTON => {
                let sel = self.selected.as_ref().map_or(0, |(g, _)| *g);
                self.session
                    .fellowship()
                    .recruit(ObjectId(sel), self.world_is_player(sel))
                    .map(|p| vec![p])
            }
            // `DismissFellow` on `m_iidSelectedFellow`.
            ids::DISMISS_BUTTON => self.session.fellowship().dismiss(target).map(|p| vec![p]),
            // The Disband button: the same sender as Quit, the flag set.
            _ => self.session.fellowship().disband().map(|p| vec![p]),
        };
        match sent {
            Ok(payloads) => {
                for p in &payloads {
                    self.send_payload(p);
                }
                self.log(&format!(
                    "fellowship: button {id:#010x} sent {} message(s)",
                    payloads.len()
                ));
                if id == ids::OPEN_BUTTON {
                    self.update_fellowship_buttons();
                }
            }
            // §3.13.5: no fellowship → a silent return.
            Err(FellowshipRefused::NoFellowship) => {}
            Err(r) => {
                let text = match (r.string_id(), r.literal()) {
                    (Some(key), _) => self
                        .ui
                        .strings
                        .get_named(crate::panels::launched::UI_TABLE, key)
                        .map(|e| e.render(|_| None)),
                    (None, Some(l)) => Some(l.to_string()),
                    (None, None) => None,
                };
                if let Some(t) = text {
                    self.add_text_to_scroll(&t, REFUSAL_TYPE, 0);
                }
            }
        }
        true
    }

    /// The fellows list `0x10000279` inside the Social tab's fellowship page.
    fn fellows_list(&self) -> Option<usize> {
        self.ui
            .gameplay
            .get_element(super::hud::SUB_FELLOWSHIP)
            .and_then(|h| self.ui.gameplay.find_in_subtree(h, ids::FELLOWS_LIST))
    }

    /// The list row that shows `fellow` (rows follow the roster's order).
    fn fellow_row_of(&self, list: usize, fellow: u32) -> Option<usize> {
        let at = self
            .session
            .fellowship()
            .roster()
            .iter()
            .position(|(id, _)| *id == fellow)?;
        self.ui.gameplay.list_items(list).get(at).copied()
    }

    /// `SetSelectedItem(row, …)` on the fellows list — the row's authored states.
    fn select_fellow_row(&mut self, row: Option<usize>) {
        if let (Some(list), Some(wp)) = (self.fellows_list(), self.ui.wprops) {
            self.ui.gameplay.listbox_select(&wp, list, row);
        }
    }

    /// `ACCWeenieObject::IsPlayer` on the world selection (§6.5.1 item 3: `GetWeenieObject`
    /// non-null and vtable `+0x10`), over the `BF_PLAYER` reading `panels::blips::virt`
    /// already makes.
    pub(crate) fn world_is_player(&self, id: u32) -> bool {
        id != 0
            && self
                .session
                .objects()
                .find(|o| o.gid.0 == id)
                .is_some_and(|o| {
                    crate::panels::blips::virt::is_player(self.session.object_bitfield(o.gid.0))
                })
    }

    /// `gmFellowshipUI::ListenToElementMessage`'s messages 4 / `0x43`, raised by
    /// `UIElement_ListBox::SetSelectedItem(row, 1)` ON THE PRESS (`framework.md` §3.11.9
    /// item 6, `panels.md` §6.23.3 / §6.5, A·R341, item MK3). The arm, in order: the row's
    /// fellow → `SetSelectedObject(id, 0)`, then — a live mode — `ExecuteTargetModeForItem`,
    /// then the panel's selected fellow and `UpdateButtons`. It runs INSIDE the press, so it
    /// reads the live mode, before `UseTime`.
    ///
    /// How many times it runs is the ListBox's law, not this arm's ([`App::listbox_press`],
    /// LISTSEL1): a row's elements are not hit-testable by authoring except the name Text
    /// `0x10000283` while cut off (§3.19.9), so a press normally lands on the ListBox body,
    /// whose `MouseDown` runs the base 0x1C (`click_select` on action 7 → the arm) and then
    /// selects AGAIN (action 7 / 0xA → `0x43` → the arm). So: action 7 on the body → twice;
    /// action 7 on the name → once; 0xA on the body → once; 0xA on the name → never — one
    /// message each, this arm per message. [DERIVED in the spec — the hit on the list body by
    /// §3.12.5.1's class rule; the second `TargetAcquired` stops silently, a `UseObject` /
    /// `ExamineObject` runs twice.] Answers whether `p` is the fellows list's.
    pub fn fellow_row_message(&mut self, p: &ListBoxPress, _m: ListBoxMessage) -> bool {
        if Some(p.list) != self.fellows_list() {
            return false;
        }
        // Rows follow the roster's order (the same join `bind::FellowshipPanelBindings` makes).
        let Some(fellow) = self
            .session
            .fellowship()
            .roster()
            .get(p.index)
            .map(|(id, _)| *id)
        else {
            return true;
        };
        self.set_selected(Some(fellow));
        if self.target_mode != ac_inventory::place::TargetMode::None {
            self.log(&format!(
                "fellow row completes the target mode on {}",
                self.object_name(fellow)
            ));
            self.execute_target_mode_for_item(fellow);
        }
        self.fellow_selected = Some(fellow);
        self.update_fellowship_buttons();
        true
    }

    /// The list's row messages 4 / `0x43` (§6.5.1 item 4): *list* ← the row's fellow, the
    /// WORLD selection set to that fellow, then `UpdateButtons`. Answers whether `element`
    /// was a fellow row.
    pub fn fellow_row_select(&mut self, element: usize) -> bool {
        let Some(fellow) = self.fellow_row_at(element) else {
            return false;
        };
        self.fellow_selected = Some(fellow);
        let row = self
            .fellows_list()
            .and_then(|l| self.fellow_row_of(l, fellow));
        self.select_fellow_row(row);
        self.set_selected(Some(fellow));
        self.update_fellowship_buttons();
        true
    }

    /// `gmFellowshipUI::UpdateFellowSelection` (§6.5.1 item 4): the row whose fellow IS
    /// the world selection → *list* ← it, the row selected silently, and NO
    /// `UpdateButtons`; none → the old *list* row re-selected silently, *list* unchanged,
    /// then `UpdateButtons`.
    pub fn update_fellow_selection(&mut self) {
        let world = self.selected.as_ref().map_or(0, |(g, _)| *g);
        let list = self.fellows_list();
        if let Some(row) = list.and_then(|l| self.fellow_row_of(l, world)) {
            self.fellow_selected = Some(world);
            self.select_fellow_row(Some(row));
            return;
        }
        let old = self.fellow_selected.unwrap_or(0);
        let row = list.and_then(|l| self.fellow_row_of(l, old));
        self.select_fellow_row(row);
        self.update_fellowship_buttons();
    }

    /// `RecvNotice_SelectionChanged` (the WORLD selection changed): ignored while there is
    /// no fellowship, else `UpdateFellowSelection`.
    pub fn fellowship_selection_changed(&mut self) {
        if self.session.fellowship().fellowship().is_some() {
            self.update_fellow_selection();
        }
    }

    /// The fellowship handlers' panel half (§6.5.1 item 4): the departure handlers clear
    /// *list* (`FellowQuit` / `FellowDismissed` when it names the departing fellow,
    /// `FellowshipDisbanded` always), then `Update` — whose last step, with a fellowship,
    /// is `UpdateFellowSelection`. `FellowUpdated` reaches `Update` for scope 1 Full only.
    pub fn fellowship_panel_hears(
        &mut self,
        event: &ac_proto::fellowevents::FellowEvent,
        applied: Applied,
    ) {
        use ac_proto::fellowevents::FellowEvent as F;
        let update = match event {
            F::FullUpdate { .. } => true,
            F::Disband => {
                self.fellow_selected = None;
                true
            }
            F::Quit { fellow } | F::Dismiss { fellow } => {
                if self.fellow_selected == Some(*fellow) {
                    self.fellow_selected = None;
                }
                true
            }
            F::UpdateFellow { update_type, .. } => {
                matches!(applied, Applied::Added(_))
                    || (matches!(applied, Applied::Replaced1(_))
                        && *update_type == ac_proto::fellowevents::update_scope::FULL)
            }
            F::FellowUpdateDone { .. } | F::FellowStatsDone { .. } => false,
        };
        if update {
            self.fellowship_panel_write();
        }
        // §6.5's `UpdateFellowStats` / `UpdateFellowVitals`: scopes 2 / 3 repaint the rows.
        // [DERIVED — ui/panels.md §6.5: a scope-2/3 update repaints the ONE fellow's row;
        // this rewrites every row, so the unchanged rows are marked too (same pixels)]
        if matches!(event, F::UpdateFellow { .. }) && !update {
            self.fellowship_panel_write();
        }
        if update && self.session.fellowship().fellowship().is_some() {
            self.update_fellow_selection();
        }
    }

    /// `gmFellowshipUI::Update`'s writes (§6.5; item DD1 stage 2): the fellowship's name,
    /// one row clone per fellow in roster order, and each row's name (the leader starred),
    /// `{LEVEL}/{EXPERIENCE}%` stat text and the three vitals meters and their labels.
    pub fn fellowship_panel_write(&mut self) {
        use crate::panels::held::{self, Held};
        use ac_ui::binding::{Bindings, Scope};
        let Some(entry) = self.ui.text_props().map(|tp| tp.entry) else {
            return;
        };
        let n = self.session.fellowship().roster().len();
        self.ui.sync_list(ids::FELLOWS_LIST, n);
        let b = crate::panels::FellowshipPanelBindings {
            model: self.session.fellowship(),
        };
        let g = &self.ui.gameplay;
        let mut w = Vec::new();
        if let Some(h) = g.get_element(super::hud::SUB_FELLOWSHIP) {
            held::each(
                g,
                h,
                ids::FELLOWSHIP_NAME,
                Held::Text(b.text(ids::FELLOWSHIP_NAME)),
                &mut w,
            );
        }
        if let Some(list) = self.fellows_list() {
            for (index, &r) in g.list_items(list).iter().enumerate() {
                let sc = Scope {
                    host: ids::FELLOWS_LIST,
                    index,
                    outer: 0,
                };
                for id in [
                    ids::ROW_NAME,
                    ids::ROW_STAT,
                    ids::ROW_HEALTH_LABEL,
                    ids::ROW_STAMINA_LABEL,
                    ids::ROW_MANA_LABEL,
                ] {
                    held::each(g, r, id, Held::Text(b.text_in(sc, id)), &mut w);
                }
                for id in [ids::ROW_HEALTH, ids::ROW_STAMINA, ids::ROW_MANA] {
                    let v = b.meter_in(sc, id).map(|v| v.fraction());
                    held::each(g, r, id, Held::Meter(v), &mut w);
                }
            }
        }
        held::apply(&mut self.ui.gameplay, entry, w);
    }

    /// `gmFellowshipUI::UpdateButtons` (§6.5.1 items 2–3): with no fellowship, nothing. Quit
    /// 1; the leader's Disband / Open 1, Leader / Dismiss 1 iff *list* ≠ 0 and ≠ me,
    /// Recruit 1 iff the world selection is a player who is not a fellow and the
    /// fellowship is not full; a member's Leader / Disband / Dismiss / Open 0xD, Recruit
    /// 0xD when closed, the leader's rule when open — NOT WRITTEN when the world
    /// selection is not a player. Then the label: `Open` when closed, `Close` when open.
    pub fn update_fellowship_buttons(&mut self) {
        let model = self.session.fellowship();
        let Some(f) = model.fellowship() else {
            return;
        };
        let me = self.session.player_id().map_or(0, |i| i.0);
        let leader = f.leader == me;
        let open = f.open_fellow != 0;
        let world = self.selected.as_ref().map_or(0, |(g, _)| *g);
        let world_player = self.world_is_player(world);
        let recruit = world_player && !model.is_fellow(ObjectId(world)) && !model.is_full();
        let list = self.fellow_selected.unwrap_or(0);
        let on = |b: bool| if b { ENABLED } else { GHOSTED };
        let mut writes = vec![(ids::QUIT_BUTTON, ENABLED)];
        if leader {
            let pick = on(list != 0 && list != me);
            writes.extend([
                (ids::DISBAND_BUTTON, ENABLED),
                (ids::OPEN_BUTTON, ENABLED),
                (ids::RECRUIT_BUTTON, on(recruit)),
                (ids::DISMISS_BUTTON, pick),
                (ids::LEADER_BUTTON, pick),
            ]);
        } else {
            writes.extend([
                (ids::LEADER_BUTTON, GHOSTED),
                (ids::DISBAND_BUTTON, GHOSTED),
                (ids::DISMISS_BUTTON, GHOSTED),
                (ids::OPEN_BUTTON, GHOSTED),
            ]);
            if !open {
                writes.push((ids::RECRUIT_BUTTON, GHOSTED));
            } else if world_player {
                writes.push((ids::RECRUIT_BUTTON, on(recruit)));
            }
        }
        for (id, state) in writes {
            if let Some(e) = self.ui.index_of(id) {
                // `UIElement_Button::SetState` — `0xD` is the ghosted attribute (§4.4.3).
                self.ui.gameplay.set_button_state(e, state);
            }
        }
        let key = if open {
            "ID_Fellowship_CloseFellowshipButtonText"
        } else {
            "ID_Fellowship_OpenFellowshipButtonText"
        };
        self.fellowship_open_label = self
            .ui
            .strings
            .get_named(crate::panels::launched::UI_TABLE, key)
            .map(|e| e.render(|_| None));
        // `UIElement_Text::SetText` on `+0x62C` (§6.5.1 item 2), written through (item DD1).
        let label = self.fellowship_open_label.clone();
        self.write_text_by_id(ids::OPEN_BUTTON, label);
    }
}

impl App {
    /// `gmFellowshipUI::RecvNotice_FellowshipRequest` -> `MakeFellowRequestDialog`
    /// (`ui/panels.md` §6.19.1 (c), item CD2) for a `0x0274` of type 4, whose text is only the
    /// inviter's NAME. Guard: a box already latched -> nothing (a second invite is dropped, (e)).
    /// Text: `ID_Fellowship_FellowshipRequest` (`0x23000001`) with `PLAYER` = the name — *"{name}
    /// has invited you to join their fellowship. Do you accept?"*. Request `{0x8E = 1, 0xC5}`:
    /// not modal, queue 2, no timer, the DAT's Yes / No. Only an opened (or queued) box latches
    /// its context and then the server's. Nothing else changes: no panel write, no chat line,
    /// no read of the Ignore / AutoAccept options (those act on the server).
    pub fn recv_fellowship_request(&mut self, name: &str, server_context: u32) {
        if self.fellow_request_context != 0 {
            self.log(&format!(
                "fellowship: an invite from {name} (ctx {server_context}) dropped — a box is open (§6.19.1 (e))"
            ));
            return;
        }
        let strings = crate::panels::launched::Strings {
            tables: &self.ui.strings,
            fmt: &self.ui.number_format,
        };
        let who = name.to_string();
        let text = strings.ui("ID_Fellowship_FellowshipRequest", &move |v| {
            (v == "PLAYER").then(|| ac_dat::stringtable::VarValue::Str(who.clone()))
        });
        let req = ac_ui::dialog::DialogRequest::confirmation(text.as_str());
        match self.make_dialog(req) {
            Ok(ctx) if ctx != 0 => {
                self.ui.fit_dialog(&mut self.dialogs, ctx);
                self.fellow_request_context = ctx;
                self.fellow_request_server_context = server_context;
                self.log(&format!(
                    "fellowship: {text:?} (server ctx {server_context}, dialog {ctx})"
                ));
            }
            Ok(_) => {}
            Err(e) => self.log(&format!("fellowship invite dialog: {e:?}")),
        }
    }

    /// `gmFellowshipUI::RecvNotice_CloseDialog` (§6.19.1 (c)): the invite's context -> clear
    /// it, send **`0x0275 {4, server context, answer}`** (Yes 1, No or a cancel 0), clear the
    /// server's. Answers whether `context` was the invite. The panel never registers for the
    /// `0x0276` abort (§6.19.1 (d)), so a server abort leaves this box up and a later click
    /// answers the old context — retail's behaviour, reproduced.
    pub fn fellowship_request_close_dialog(&mut self, context: u32, yes: bool) -> bool {
        if context == 0 || context != self.fellow_request_context {
            return false;
        }
        self.fellow_request_context = 0;
        let p = ac_proto::outbound::ActionPayload::Interact(
            ac_proto::interact::InteractAction::ConfirmationResponse {
                kind: ac_proto::interact::confirmation::FELLOWSHIP_RECRUIT,
                context: self.fellow_request_server_context,
                accepted: u32::from(yes),
            },
        );
        self.fellow_request_server_context = 0;
        self.log(&format!("fellowship: invite answered {yes} -> {p:?}"));
        self.send_payload(&p);
        true
    }
}

/// `ui/panels.md` §6.5.3 item 1 (A·R363, item FW1): the not-in-a-fellowship frame's four
/// `UIOption_Checkbox` rows, in `PostInit`'s binding order — (element, `PlayerOption`, the
/// `ID_PlayerOption_<X>` suffix of the label and of its `_Help` tooltip).
pub const OPTION_ROWS: [(u32, u32, &str); 4] = [
    (ids::IGNORE_CHECKBOX, 0x02, "IgnoreFellowshipRequests"),
    (
        ids::AUTO_ACCEPT_CHECKBOX,
        0x12,
        "FellowshipAutoAcceptRequests",
    ),
    (ids::SHARE_XP_CHECKBOX, 0x0F, "FellowshipShareXP"),
    (ids::SHARE_LOOT_CHECKBOX, 0x11, "FellowshipShareLoot"),
];

/// `ui/panels.md` §6.5 (A·R480, item UIRES1): the allegiance page's "Ignore Allegiance
/// Requests" check box `0x10000262`, bound by `gmAllegianceUI::PostInit` before anything else
/// to PlayerOption `0x01` — the same `SetPlayerOption` / `SetStringInfo` / `_Help` path as the
/// fellowship rows (§6.5.3 item 2), the same press path (item 3) and the same mirror (item 5).
pub const ALLEGIANCE_OPTION_ROW: (u32, u32, &str) = (
    ac_ui::panels::allegiance::IGNORE_CHECKBOX,
    0x01,
    "IgnoreAllegianceRequests",
);

/// Every `UIOption_Checkbox` a panel's `PostInit` binds by `SetPlayerOption` outside the
/// Options page: the fellowship page's four rows, then the allegiance page's box.
pub fn bound_option_rows() -> impl Iterator<Item = (u32, u32, &'static str)> {
    OPTION_ROWS
        .into_iter()
        .chain(std::iter::once(ALLEGIANCE_OPTION_ROW))
}

impl App {
    /// `gmFellowshipUI::PostInit`'s four rows (§6.5.3 item 2) and `gmAllegianceUI::PostInit`'s
    /// box (§6.5, A·R480): `SetPlayerOption(option)` — each row registered for the
    /// option-changed notice ([`App::option_rows_refresh`] from
    /// `recv_notice_player_option_changed`) — the label `ID_PlayerOption_<X>` and the
    /// tooltip `ID_PlayerOption_<X>_Help` from the Preference table `0x23000003` (the DAT
    /// authors no text). `SetPlayerOption` does NOT read the value: the rows are built OFF
    /// and the module's arrival repaints them — `Handle_PlayerDescription`'s ReloadOptions,
    /// [`App::reload_options`] (§6.5.3 item 6, UNKNOWN (i) answered by A·R403, item WV1).
    pub fn option_rows_post_init(&mut self) {
        for (id, _, name) in bound_option_rows() {
            let Some(b) = self.ui.index_of(id) else {
                continue;
            };
            let text = |key: String| {
                self.ui
                    .strings
                    .get_named(crate::play::chatoptions::PREFERENCE_TABLE, &key)
                    .map(|e| e.render(|_| None))
            };
            let label = text(format!("ID_PlayerOption_{name}"));
            let help = text(format!("ID_PlayerOption_{name}_Help"));
            match label {
                Some(l) => self.ui.set_entry_text(b, &l),
                None => self.log(&format!("fellowship: no label ID_PlayerOption_{name}")),
            }
            self.ui.gameplay.elements[b].set_tooltip(help);
            self.ui.gameplay.elements[b].mouse_visible_req = true;
        }
    }

    /// `UIOption_Checkbox::RecvNotice_PlayerOptionChanged` / `RecvNotice_ReloadOptions` on
    /// the four rows and the allegiance box (§6.5.3 items 5–6; §6.5): `m_current =
    /// GetValue()`, then `Refresh` — the lamp follows the store. `option` = the notice's
    /// option (only its row answers); `None` = ReloadOptions (every row).
    pub fn option_rows_refresh(&mut self, option: Option<u32>) {
        for (id, o, _) in bound_option_rows() {
            if option.is_some_and(|x| x != o) {
                continue;
            }
            let on = self.player_option(o);
            self.ui.set_check(id, on);
        }
    }

    /// A press on one of the four rows or the allegiance box (§6.5.3 item 3; §6.5):
    /// `UIOption_Checkbox::ListenToElementMessage` message 1 — the flipped highlighted
    /// attribute into `m_current` — then `Apply(true)` → `PlayerModule::SetOption`, the one
    /// path the Options page's rows take ([`App::set_option`]: the notice, the `0x02` /
    /// `0x12` clear with its own `0x0005` first, `0x0005 {option, v}` at once — `0x01` is
    /// auto-save too, §6.10.2 row 19). No Apply / Reset, no fellowship or allegiance message.
    /// Returns whether it was one of them.
    pub fn option_row_press(&mut self, element: usize) -> bool {
        let mut n = Some(element);
        while let Some(k) = n {
            let id = self.ui.gameplay.elements[k].desc.element_id;
            if let Some((_, option, _)) = bound_option_rows().find(|(b, ..)| *b == id) {
                let v = !self.player_option(option);
                self.set_option(option, v);
                return true;
            }
            n = self.ui.gameplay.elements[k].parent;
        }
        false
    }

    /// `RecvNotice_ReloadOptions` (§6.5.3 item 6; `CPlayerSystem::Handle_PlayerDescription`
    /// sends it when the login's `PlayerModule` arrives): every bound `UIOption_Checkbox`
    /// re-reads the store — the fellowship page's four, the allegiance box, the Options
    /// Character page's rows, the combat panel's three.
    pub fn reload_options(&mut self) {
        self.option_rows_refresh(None);
        self.char_options_reload();
        self.combat_option_boxes_refresh();
    }
}

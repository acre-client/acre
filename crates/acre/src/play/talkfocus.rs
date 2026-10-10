//! The talk-focus menu and its 1 Hz selection tracker — `ui/chat.md` §5.4 (item CH3
//! §8 item 11), and the squelch row (§8 item 12) that is row 0 of the same menu.
//!
//! `gmMainChatUI::InitTalkFocusMenu` builds menu `0x10000014`'s popup at runtime: row 0
//! the squelch toggle, then thirteen rows each tagged with its focus value in
//! `UI_Chat_TalkFocus` (`0x1000000B`). The popup is the menu's `popup` root
//! (`0x1000001C` of the chat layout, `widgets.md` §4.9) with ListBox `0x1000001D`, the
//! rows `text_item` `0x1000001E` clones; it opens below the menu and closes on a
//! selection or a press anywhere else. **It is a separate ROOT element, not a child**
//! (§4.9, item CT2 — the ledger's U71 retired): its own tree ([`TalkFocusMenu::tree`]),
//! composited over every panel and dialog while shown, and offered the mouse first. `HandleSelection` → `SetTalkFocus(n)`, the label
//! Text `0x10000015` ← the short name, focus 7 → `SetWantsToBeInAllegChat(1)`; a
//! disabled row (not in `m_uiAllowedTalkFocusBitmask`) is refused. A choice forgets the
//! list's row first and ends in `ResetAllTalkFocusMenuButtons`; `SetSelected` is the one
//! writer of the target and of rows 0 / 2 (`ui/chat.md` §5.4.2, item TALKF1).

use ac_dat::uilayout::PropValue;
use ac_social::send;

use crate::play::app::App;
use crate::play::hud::MAIN_CHAT_WINDOW_ID;

/// The menu, its label, and the popup's three elements (`ui/chat.md` §5.4, §6.8.1).
pub const MENU: u32 = 0x1000_0014;
pub const LABEL: u32 = 0x1000_0015;
pub const POPUP: u32 = 0x1000_001C;
pub const POPUP_LIST: u32 = 0x1000_001D;
pub const POPUP_ITEM: u32 = 0x1000_001E;
/// The chat layout the popup and its item live in.
pub const CHAT_LAYOUT: u32 = 0x2100_0006;
/// `UI_Chat_TalkFocus` — the row tag.
pub const TALK_FOCUS_PROP: u32 = 0x1000_000B;
/// `UICore_ListBox_max_columns` (0x5F, `widgets.md` §4.3).
const LISTBOX_MAX_COLUMNS: u32 = 0x5F;
/// `CHECK_SELECTED_OBJECT_INTERVAL` — `gmMainChatUI::UseTime`'s selection check.
pub const CHECK_SELECTED_OBJECT_INTERVAL: f64 = 1.0;
/// `m_uiAllowedTalkFocusBitmask`'s constructor seed (§5.4.1): 2 = Chat to All only.
pub const ALLOWED_SEED: u32 = 2;

/// Row 0's third look (§5.4.2 item 4): state `0x10000001` → image `0x0600124D`, the
/// squelched-target plate (item TALKF1).
pub const ROW_STATE_SQUELCHED: u32 = 0x1000_0001;

/// `EnableSelection`'s two row states (§5.4.1): 1 bright, `0xD` dim.
fn row_state(bright: bool) -> u32 {
    if bright {
        1
    } else {
        ac_ui::tree::STATE_GHOSTED
    }
}

/// The thirteen focus rows in menu order (§5.4's table): the row's UI string key, the
/// focus value, and the button-label key `HandleSelection` loads for that focus (item CT3,
/// A·R408) — looked up in the UI table `0x23000001` and written to the label Text only.
pub const FOCUS_ROWS: [(&str, u32, &str); 13] = [
    ("ID_Chat_TellToMonarch", 5, "ID_Chat_ChatTargetMenuMonarch"),
    (
        "ID_Chat_TellToSelectedNoSelection",
        2,
        "ID_Chat_ChatTargetMenuSelected",
    ),
    ("ID_Chat_TellToPatron", 4, "ID_Chat_ChatTargetMenuPatron"),
    ("ID_Chat_TellToAll", 1, "ID_Chat_ChatTargetMenu"),
    ("ID_Chat_TellToVassals", 6, "ID_Chat_ChatTargetMenuVassals"),
    ("ID_Chat_TellToFellows", 3, "ID_Chat_ChatTargetMenuFellows"),
    (
        "ID_Chat_TellToAllegiance",
        7,
        "ID_Chat_ChatTargetMenuAllegiance",
    ),
    ("ID_Chat_TellToGeneral", 8, "ID_Chat_ChatTargetMenuGeneral"),
    ("ID_Chat_TellToTrade", 9, "ID_Chat_ChatTargetMenuTrade"),
    ("ID_Chat_TellToLFG", 10, "ID_Chat_ChatTargetMenuLFG"),
    (
        "ID_Chat_TellToRoleplay",
        11,
        "ID_Chat_ChatTargetMenuRoleplay",
    ),
    ("ID_Chat_TellToSociety", 12, "ID_Chat_ChatTargetMenuSociety"),
    ("ID_Chat_TellToOlthoi", 13, "ID_Chat_ChatTargetMenuOlthoi"),
];

/// One activatable ROOT of the gameplay screen's manager (`framework.md` §3.14.1, items
/// POP1 / POP2): the gameplay root `0x10000495` (every window is a node of it,
/// §3.12.5.3), the talk-focus popup root, and each open dialog root (§3.14.1.1 item 5: all
/// six of `0x2100003C` author `activatable` / `activate_on_show`), named by its
/// `DialogFactory` context. The frontend screens' roots are never beside these.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ActiveRoot {
    #[default]
    Gameplay,
    TalkFocusPopup,
    Dialog(u32),
}

/// The gameplay screen's manager: its active root, MRU and each root's remembered focus —
/// the one model both stages drive ([`crate::play::rootactivation`], item POP6). The popup
/// root's remembered focus is an index of the popup's tree (the row a choice `TakeFocus`ed
/// after the hide, restored by the next `Open`'s activation, item POP2); a dialog root's, of
/// its dialog's tree.
pub type RootActivation = crate::play::rootactivation::RootActivation<ActiveRoot>;

impl Default for RootActivation {
    /// The gameplay root active and registered, as POP1 left it (no § names its first
    /// `Activate`; the item's consumption map).
    fn default() -> Self {
        RootActivation::new(Some(ActiveRoot::Gameplay))
    }
}

/// The menu's runtime state.
#[derive(Default)]
pub struct TalkFocusMenu {
    /// The popup's own tree — `MakePopup`'s `CreateRootElement(popup_layout, popup)`
    /// (`widgets.md` §4.9): a root of its own, never a node of the gameplay tree.
    pub tree: Option<ac_ui::tree::UiManager>,
    /// The popup root's index in [`Self::tree`], once built.
    pub popup: Option<usize>,
    pub list: Option<usize>,
    /// Row 0 (the squelch row) then the thirteen focus rows, by tree index.
    pub rows: Vec<usize>,
    pub open: bool,
    /// `m_uiAllowedTalkFocusBitmask` — bit `n` = focus `n` may be chosen.
    pub allowed: u32,
    /// `m_WantsToBeInAllegChat`.
    pub wants_alleg_chat: bool,
    /// The tracker's last check.
    pub last_check: f64,
    /// The tracked target's name, for row 0 / row 2's texts.
    pub target_name: Option<String>,
    /// The mouse actions whose PRESS the popup took — their releases are its too
    /// (`framework.md` §3.12.3: a release goes where its press went).
    pub presses: std::collections::BTreeSet<u32>,
}

impl App {
    /// `InitTalkFocusMenu`: the popup built and hidden, the fourteen rows cloned and
    /// texted, every focus allowed until `EnableChatTalkFocuses` runs at login.
    pub fn init_talk_focus_menu(&mut self) {
        if self.talk_focus.popup.is_some() {
            return;
        }
        let Some(wp) = self.ui.wprops else { return };
        let Ok(item_desc) = self.ui.set.access_element(CHAT_LAYOUT, POPUP_ITEM).cloned() else {
            println!(
                "talk-focus menu: item {POPUP_ITEM:#010x} is not in layout {CHAT_LAYOUT:#010x}"
            );
            return;
        };
        // `widgets.md` §4.9 `MakePopup`: `CreateRootElement(popup_layout, popup)` — a ROOT
        // element, composited over every panel (item CT2; U71 retired). Its own tree, built
        // the way every root tree is (the dialog's, `ac_ui::dialog`).
        let mut tree = ac_ui::tree::UiManager::new();
        // Item FT8: one global-message table (`framework.md` §4.1).
        tree.share_global_table(&self.ui.global_table);
        tree.register_engine_widgets();
        ac_ui::panels::register_game_widgets(&mut tree);
        let (dw, dh) = self.ui.gameplay.display();
        tree.set_display(dw, dh);
        let popup = match tree.create_root_by_did(&self.ui.set, CHAT_LAYOUT, POPUP) {
            Ok(p) => p,
            Err(e) => {
                println!("talk-focus menu: popup {POPUP:#010x} of {CHAT_LAYOUT:#010x}: {e:?}");
                return;
            }
        };
        tree.post_init_scrollables(&wp, popup);
        // A root owns its surface (`widgets.md` §3.1.1 item 1); hidden until `Open`.
        tree.elements[popup].owns_surface = true;
        tree.set_visible(popup, false);
        let Some(list) = tree.find_in_subtree(popup, POPUP_LIST) else {
            return;
        };
        let columns = match tree.elements[list].inq_property(LISTBOX_MAX_COLUMNS) {
            Some(PropValue::Integer(v)) => *v as i32,
            _ => 1,
        };
        let count = 1 + FOCUS_ROWS.len();
        // `widgets.md` §4.9 `RecalculatePopupSize`: the borders measured at init as
        // popup-minus-list.
        let (pr, lr) = (tree.elements[popup].rect, tree.elements[list].rect);
        let border = (pr.w - lr.w, pr.h - lr.h);
        let rows = match tree.listbox_set_items_explicit(
            &self.ui.set,
            &wp,
            list,
            &item_desc,
            count,
            columns,
        ) {
            Ok(r) => r,
            Err(e) => {
                println!("talk-focus menu: the rows could not be cloned: {e:?}");
                return;
            }
        };
        // … then, on the list's resize, the popup is set to `(paper_w + XBorder,
        // paper_h + YBorder)` along each axis whose list edges are BOTH mode 1, and
        // `ResizeTo` clamps it (§4.9).
        let paper = rows.iter().fold((0, 0), |(w, h), &r| {
            let b = tree.elements[r].rect;
            (w.max(b.x + b.w), h.max(b.y + b.h))
        });
        let edges = tree.elements[list].desc.edges;
        let pr = tree.elements[popup].rect;
        let w = if edges[0] == 1 && edges[2] == 1 {
            paper.0 + border.0
        } else {
            pr.w
        };
        let h = if edges[1] == 1 && edges[3] == 1 {
            paper.1 + border.1
        } else {
            pr.h
        };
        tree.resize_to(popup, w, h, self.ui.input.bounds);
        if self.args.trace_chat {
            let r = tree.elements[popup].rect;
            println!(
                "[chat] talk-focus menu: popup #{popup} {}x{} with {} rows in {columns} column(s)",
                r.w,
                r.h,
                rows.len()
            );
        }
        for (i, &row) in rows.iter().enumerate() {
            let el = &mut tree.elements[row];
            el.mouse_visible_req = true;
            if i > 0 {
                let focus = FOCUS_ROWS[i - 1].1;
                el.instance_props
                    .push((TALK_FOCUS_PROP, PropValue::Integer(focus)));
            }
        }
        self.talk_focus.tree = Some(tree);
        self.talk_focus.popup = Some(popup);
        self.talk_focus.list = Some(list);
        self.talk_focus.rows = rows;
        // `gmCCommunicationSystem`'s ctor seeds the mask to 2 — Chat to All only (§5.4.1);
        // every other row waits for its own writer.
        self.talk_focus.allowed = ALLOWED_SEED;
        self.init_talk_focus_texts();
        // `PostInit` @ `0xCE130` (§5.4.2 item 2): `SetSelected(0)`, `HandleSelection(1)` — the
        // label starts *Chat* and the rows in the no-target form (item TALKF1).
        self.talk_focus_set_selected(0);
        self.handle_talk_focus_selection(1);
    }

    /// `SetTalkFocusEnabled(focus, on)` (§5.4.1): the bit set or cleared, then
    /// `SendNotice_EnableChatTargetSelection` → `EnableSelection`: the row bright
    /// (`SetState(1)`) or dim (`SetState(0xD)`), and disabling the CURRENT focus falls
    /// back to `HandleSelection(1)`.
    pub fn set_talk_focus_enabled(&mut self, focus: u32, on: bool) {
        if on {
            self.talk_focus.allowed |= 1 << focus;
        } else {
            self.talk_focus.allowed &= !(1 << focus);
        }
        if self.args.trace_chat {
            println!(
                "[chat] SetTalkFocusEnabled({focus}, {on}) → mask {:#06x}",
                self.talk_focus.allowed
            );
        }
        self.enable_selection(focus, on);
    }

    /// `gmMainChatUI::EnableSelection(focus, on)` (§5.4.1): the row's Text state; an
    /// Olthoi character's rows other than 13 / 1 / 2 forced dim; the current focus
    /// disabled → `HandleSelection(1)`.
    fn enable_selection(&mut self, focus: u32, on: bool) {
        let olthoi_forced = self.session.is_olthoi() && ![13, 1, 2].contains(&focus);
        let bright = on && !olthoi_forced;
        if let Some(i) = FOCUS_ROWS.iter().position(|(_, f, _)| *f == focus) {
            if let (Some(&row), Some(t)) = (
                self.talk_focus.rows.get(i + 1),
                self.talk_focus.tree.as_mut(),
            ) {
                t.set_button_state(row, row_state(bright));
            }
        }
        if !on && self.chat.talk_focus == focus {
            self.handle_talk_focus_selection(1);
        }
    }

    /// Fellows (3, §5.4.1): `0x02BE FullUpdate` / `0x02C0 UpdateFellow` → true; `0x02BF
    /// Disband` → false; `0x00A3 Quit` / `0x00A4 Dismiss` → false only when the departing
    /// id is the local player (the model's `Destroyed`).
    pub fn fellowship_talk_focus(&mut self, opcode: u32, applied: ac_social::fellowship::Applied) {
        match opcode {
            0x02BE | 0x02C0 => self.set_talk_focus_enabled(3, true),
            0x02BF => self.set_talk_focus_enabled(3, false),
            0x00A3 | 0x00A4 if applied == ac_social::fellowship::Applied::Destroyed => {
                self.set_talk_focus_enabled(3, false)
            }
            _ => {}
        }
    }

    /// `gmAllegianceUI::Update` @ `0x92670` (§5.4.1) — the body every `0x0020
    /// AllegianceUpdate` runs, and the aborted arm's (`0x0003` while an update is
    /// awaited): first `m_bAwaitingUpdate` cleared with `DecrementBusyCount`, then, over
    /// the profile the allegiance system holds (the last `0x0020`'s — an abort carries
    /// none): `UpdatePatronData` — Patron (4) iff `GetPatron(self)` ≠ 0 and its record's
    /// `LoggedIn` bit; `UpdateMonarchData` — Monarch (5) iff `GetMonarch()` ≠ 0, ≠ self
    /// and `LoggedIn`; `UpdateVassalsData` — Vassals (6) iff any vassal of the walk is
    /// `LoggedIn`. Nothing else writes the three. The panel's own rows and the Swear /
    /// Break / Kick buttons read the same model through their bindings.
    pub fn allegiance_ui_update(&mut self) {
        self.allegiance_update_answered();
        let model = self.session.allegiance();
        let me = model.player_id();
        let (patron, monarch, vassals) = match model.tree() {
            Some(t) => {
                let logged = |id: ac_types::ObjectId| t.data(id).is_some_and(|n| n.is_logged_in());
                (
                    t.patron(me).is_some_and(|p| p.0 != 0 && logged(p)),
                    t.monarch_id()
                        .is_some_and(|m| m.0 != 0 && m != me && logged(m)),
                    t.vassals(me).into_iter().any(logged),
                )
            }
            None => (false, false, false),
        };
        self.set_talk_focus_enabled(4, patron);
        self.set_talk_focus_enabled(5, monarch);
        self.set_talk_focus_enabled(6, vassals);
        // The same `Update`'s panel half, written through (item DD1 stage 2).
        self.allegiance_panel_write();
    }

    /// `Handle_Communication__Recv_ChatRoomTracker` (`0x0295`, §5.4.1): Allegiance (7)
    /// iff the tracker's first word `m_allegianceRoomID` ≠ 0 — and, when
    /// `WantsToBeInAllegChat`, the focus set to 7 there.
    pub fn recv_chat_room_tracker(&mut self, allegiance_room: u32) {
        let on = allegiance_room != 0;
        self.set_talk_focus_enabled(7, on);
        if on && self.talk_focus.wants_alleg_chat {
            self.handle_talk_focus_selection(7);
        }
    }

    /// `InitTalkFocusMenu`'s row texts (§5.4's string ids): row 0
    /// `ID_Chat_SquelchSelectedNoSelection` — its ONLY writer (§5.4.2 item 4; `PostInit`'s
    /// `SetSelected(0)` overwrites it before the window shows) — then each focus row's key.
    fn init_talk_focus_texts(&mut self) {
        let rows = self.talk_focus.rows.clone();
        for (i, &row) in rows.iter().enumerate() {
            let text = if i == 0 {
                self.ui_string("ID_Chat_SquelchSelectedNoSelection")
            } else {
                self.ui_string(FOCUS_ROWS[i - 1].0)
            };
            self.set_talk_focus_row_text(row, &text);
        }
    }

    /// One popup row's Text (item TALKF1).
    fn set_talk_focus_row_text(&mut self, row: usize, text: &str) {
        let Some(entry) = self.ui.text_props().map(|tp| tp.entry) else {
            return;
        };
        if let Some(t) = self.talk_focus.tree.as_mut() {
            t.set_prop_marked(
                row,
                entry,
                PropValue::String(ac_types::cp1252::encode(text)),
            );
        }
    }

    /// One popup row's state (item TALKF1): 1 / `0xD` / `0x10000001`, the three the row
    /// template authors (§5.4.2 item 4).
    fn set_talk_focus_row_state(&mut self, row: usize, state: u32) {
        if let Some(t) = self.talk_focus.tree.as_mut() {
            t.set_button_state(row, state);
        }
    }

    /// `gmMainChatUI::ResetAllTalkFocusMenuButtons` (§5.4.2 item 2, item TALKF1) — what every
    /// `HandleSelection` ends in: each focus row's state rewritten (1 when its focus is
    /// allowed, `0xD` when not; an Olthoi's rows other than 13 / 1 are `0xD`), then
    /// `SetSelected(GetLastSpeakableTarget())` rewrites rows 0 and 2.
    fn reset_all_talk_focus_menu_buttons(&mut self) {
        let rows = self.talk_focus.rows.clone();
        let olthoi = self.session.is_olthoi();
        for (i, &row) in rows.iter().enumerate().skip(1) {
            let focus = FOCUS_ROWS[i - 1].1;
            let on = self.talk_focus.allowed & (1 << focus) != 0;
            let olthoi_forced = olthoi && ![13, 1].contains(&focus);
            self.set_talk_focus_row_state(row, row_state(on && !olthoi_forced));
        }
        let target = self.chat.last_speakable_target;
        self.talk_focus_set_selected(target);
    }

    /// `gmMainChatUI::SetSelected(id)` @ `0xCD730` (§5.4.2 item 4, item TALKF1) — the ONE
    /// writer of `m_iidLastSpeakableTarget` (its last act). `name` = the weenie's name, empty
    /// when there is none. Empty: row 0 `ID_Chat_SquelchSelected` + "" (*Squelch (ignore) *)
    /// state `0xD`; row 2 `ID_Chat_TellToSelectedNoSelection`, `0xD`; `SetTalkFocusEnabled(2,
    /// 0)` (a current focus of 2 → `HandleSelection(1)` there). A name: row 0 + name, state 1,
    /// then `0x10000001` for a talkable id `IsSquelched(id, "", 1)`; row 2
    /// `ID_Chat_TellToSelected` + name, state 1; `SetTalkFocusEnabled(2, 1)`.
    fn talk_focus_set_selected(&mut self, id: u32) {
        let Some((&row0, &row2)) = self
            .talk_focus
            .rows
            .first()
            .zip(self.talk_focus.rows.get(2))
        else {
            return;
        };
        let weenie = (id != 0).then(|| self.session.object(id)).flatten();
        let name = weenie
            .map(|o| o.name.text().to_string())
            .unwrap_or_default();
        let talkable = weenie.is_some_and(|o| o.object_type == 0x10);
        let squelch_text = self.ui_string_with("ID_Chat_SquelchSelected", &name);
        self.set_talk_focus_row_text(row0, &squelch_text);
        if name.is_empty() {
            self.set_talk_focus_row_state(row0, ac_ui::tree::STATE_GHOSTED);
            let tell_text = self.ui_string("ID_Chat_TellToSelectedNoSelection");
            self.set_talk_focus_row_text(row2, &tell_text);
            self.set_talk_focus_row_state(row2, ac_ui::tree::STATE_GHOSTED);
            self.talk_focus.target_name = None;
            self.chat.last_speakable_target = id;
            self.set_talk_focus_enabled(2, false);
        } else {
            self.set_talk_focus_row_state(row0, ac_ui::tree::STATE_NORMAL);
            if talkable && self.is_talk_target_squelched(id) {
                self.set_talk_focus_row_state(row0, ROW_STATE_SQUELCHED);
            }
            let tell_text = self.ui_string_with("ID_Chat_TellToSelected", &name);
            self.set_talk_focus_row_text(row2, &tell_text);
            self.set_talk_focus_row_state(row2, ac_ui::tree::STATE_NORMAL);
            self.talk_focus.target_name = Some(name);
            self.chat.last_speakable_target = id;
            self.set_talk_focus_enabled(2, true);
        }
        if self.args.trace_chat {
            println!(
                "[chat] SetSelected({id:#010x}) → target {:?}",
                self.talk_focus.target_name
            );
        }
    }

    /// `IsSquelched(id, "", 1)` over the squelch database (§3.11).
    fn is_talk_target_squelched(&self, id: u32) -> bool {
        self.session
            .chat()
            .squelch()
            .database()
            .is_squelched(id, 1, None)
    }

    /// `gmMainChatUI::RecvNotice_SelectionChanged` @ `0xCE050` (§5.4.2 item 3, item TALKF1):
    /// the new `selectedID` has a weenie, is talkable and is not the player →
    /// `SetSelected(selectedID)` at once, with no range test. Selecting nothing, or a
    /// non-creature, changes nothing.
    pub fn talk_focus_selection_changed(&mut self) {
        let Some(gid) = self.selected.as_ref().map(|(g, _)| *g) else {
            return;
        };
        let me = self.session.player_id().map(|p| p.0).unwrap_or(0);
        if gid == me {
            return;
        }
        let talkable = self
            .session
            .object(gid)
            .is_some_and(|o| o.object_type == 0x10);
        if !talkable {
            return;
        }
        self.talk_focus_set_selected(gid);
    }

    fn ui_string(&self, key: &str) -> String {
        self.ui
            .strings
            .get_named(crate::panels::launched::UI_TABLE, key)
            .map(|e| e.render(|_| None))
            .unwrap_or_else(|| key.to_string())
    }

    /// A UI string with its one variable filled (the selected target's name).
    fn ui_string_with(&self, key: &str, name: &str) -> String {
        self.ui
            .strings
            .get_named(crate::panels::launched::UI_TABLE, key)
            .map(|e| e.render(|_| Some(name.to_string())))
            .unwrap_or_else(|| format!("{key} {name}"))
    }

    /// `EnableChatTalkFocuses` (from `RecvNotice_PlayerDescReceived` and
    /// `RecvNotice_PlayerOptionChanged`, §5.4 / §5.4.1): rows 8–13 ONLY — disabled when
    /// Turbine chat is off, otherwise each by its `Hear*Chat` option; Olthoi (13) by
    /// `IsOlthoi` (`ui/chat.md` §3.2.1 item 1). It pushes no row below 8.
    pub fn enable_chat_talk_focuses(&mut self) {
        let turbine = self.chat.table.turbine_chat;
        let opt = |app: &App, o: u32| {
            app.session
                .player_description()
                .and_then(|d| crate::panels::player_option_value(&d.module, o))
                .unwrap_or(false)
        };
        for (focus, option) in [
            (8u32, 0x23u32),
            (9, 0x24),
            (10, 0x25),
            (11, 0x26),
            (12, 0x2E),
        ] {
            let on = turbine && opt(self, option);
            self.set_talk_focus_enabled(focus, on);
        }
        let olthoi = turbine && self.session.is_olthoi();
        self.set_talk_focus_enabled(13, olthoi);
    }

    /// The menu button's click (element message 1, `widgets.md` §4.9.1): `Close` if
    /// open else `Open`. Returns whether the press was the menu's.
    pub fn talk_focus_menu_press(&mut self, element: usize) -> bool {
        let Some(w) = self.ui.window(MAIN_CHAT_WINDOW_ID) else {
            return false;
        };
        if self.ui.gameplay.find_in_subtree(w, MENU) != Some(element) {
            return false;
        }
        if self.talk_focus.open {
            self.close_talk_focus_menu();
        } else {
            self.open_talk_focus_menu(element);
        }
        true
    }

    /// `Open` (§4.9): placed by `menu_popup_origin` (the ▼ menu authors `open_up`: the list
    /// opens above it, item TALKUP1), shown, and
    /// `highlighted` 0xE ← true — the Button's checked state 6 through `SetState`
    /// (`pass_to_children`, the arrow's open look), as the vendor's menu does (item CT2).
    /// The show `Activate`s the popup root — `MakePopup` set `activatable` 0x33 and
    /// `activate_on_show` 0x34 (`OnVisibilityChanged` → `Activate`, item POP1) — which
    /// deactivates the gameplay root and restores the popup's remembered focus, the row the
    /// last choice `TakeFocus`ed (`widgets.md` §4.9.2 item 1, item POP2).
    fn open_talk_focus_menu(&mut self, menu: usize) {
        let Some(popup) = self.talk_focus.popup else {
            return;
        };
        let (mx, my) = self.abs_origin(menu);
        let r = self.ui.gameplay.elements[menu].rect;
        let menu_box = ac_ui::layout::Rect { x: mx, y: my, ..r };
        if let Some(t) = self.talk_focus.tree.as_mut() {
            let p = t.elements[popup].rect;
            let (x, y) = self.ui.gameplay.menu_popup_origin(menu, menu_box, p.w, p.h);
            t.move_to(popup, x, y);
            t.set_visible(popup, true);
        }
        self.talk_focus.open = true;
        self.activate_root(ActiveRoot::TalkFocusPopup);
        // The attribute itself (item TIP1): a hover's `UpdateState_` re-derives 6 from it.
        self.ui.gameplay.set_highlighted(menu, true);
    }

    /// `Close` (`widgets.md` §4.9.2 item 0): the popup hidden FIRST — the hide's
    /// `OnVisibilityChanged` ([`Self::root_hidden`]) — then `m_open` cleared and
    /// `highlighted` ← false (state 1, item CT2). `Close` itself calls no `Deactivate` and
    /// no `ActivateNext` (item POP2).
    pub fn close_talk_focus_menu(&mut self) {
        let hidden = match (self.talk_focus.popup, self.talk_focus.tree.as_mut()) {
            (Some(popup), Some(t)) => {
                let shown = t.elements[popup].visible;
                t.set_visible(popup, false);
                shown
            }
            _ => false,
        };
        if hidden {
            self.root_hidden(ActiveRoot::TalkFocusPopup);
        }
        if self.talk_focus.open {
            let menu = self
                .ui
                .window(MAIN_CHAT_WINDOW_ID)
                .and_then(|w| self.ui.gameplay.find_in_subtree(w, MENU));
            if let Some(menu) = menu {
                self.ui.gameplay.set_highlighted(menu, false);
            }
        }
        self.talk_focus.open = false;
    }

    /// `UIElement::Activate` on a gameplay-screen ROOT — the one model's
    /// ([`crate::play::rootactivation::activate_root`], items POP2 / POP6). `BringToFront` needs
    /// no write: the popup's chunk is drawn after every other root (item CT2), each dialog after
    /// the HUD (z 0, §3.14.2).
    pub fn activate_root(&mut self, root: ActiveRoot) {
        crate::play::rootactivation::activate_root(self, root);
    }

    /// `UIElement::OnVisibilityChanged`'s hide arm on a gameplay-screen ROOT — the one model's
    /// ([`crate::play::rootactivation::root_hidden`]). The hide's 0x2A is raised inside a
    /// broadcast and queued (§3.14.1.1 item 3): the menu gets it after `Close` cleared `m_open`
    /// and ignores it (`widgets.md` §4.9.2 item 1), so it is not delivered (item POP2).
    pub fn root_hidden(&mut self, root: ActiveRoot) {
        crate::play::rootactivation::root_hidden(self, root);
    }

    /// The menu's over-top bit (`UIRegion` `+0xA4` bit 0, `widgets.md` §4.9.2 item 0):
    /// `MouseOverTop` sets it while the menu is the topmost element under the cursor — the
    /// manager's entered element (`framework.md` §3.12.6).
    fn talk_focus_menu_over_top(&self) -> bool {
        let menu = self
            .ui
            .window(MAIN_CHAT_WINDOW_ID)
            .and_then(|w| self.ui.gameplay.find_in_subtree(w, MENU));
        menu.is_some() && self.mouse.entered == menu
    }

    /// An element's screen origin — the parent chain's offsets summed.
    fn abs_origin(&self, idx: usize) -> (i32, i32) {
        let mut n = Some(idx);
        let (mut x, mut y) = (0, 0);
        while let Some(i) = n {
            let r = self.ui.gameplay.elements[i].rect;
            x += r.x;
            y += r.y;
            n = self.ui.gameplay.elements[i].parent;
        }
        (x, y)
    }

    /// The popup ROOT offered the press first (`widgets.md` §4.9: a root shown on top of
    /// every panel; item CT2): the hit test over its own tree at `at`. A hit makes the
    /// popup the root under the cursor (`framework.md` §3.12.2 step 4 — already the active
    /// one since its show); a LEFT press on a row is the list's `click_select` select
    /// ([`ac_ui::tree::UiManager::listbox_press`], LISTSEL1) → the Menu's message-4 arm →
    /// `HandleSelection` (row 0 → the squelch toggle), then `Close` — a choice commits on the
    /// PRESS; a right press selects nothing. Answers whether the press landed on the popup (and
    /// so is the popup's, release included); a miss is the gameplay tree's, whose root's
    /// activation closes the popup (item POP1).
    pub fn talk_focus_popup_press(&mut self, at: (i32, i32), action: u32) -> bool {
        if !self.talk_focus.open {
            return false;
        }
        let (Some(tree), Some(popup)) = (self.talk_focus.tree.as_ref(), self.talk_focus.popup)
        else {
            return false;
        };
        let surfaces = &self.ui.surfaces;
        let punch = |m: &ac_ui::tree::UiManager, i: usize, lx: i32, ly: i32| {
            crate::play::hud::punched(surfaces, m, i, lx, ly)
        };
        let Some(hit) = ac_ui::input::hit_test(tree, popup, at.0, at.1, &self.ui.input, &punch)
        else {
            return false;
        };
        self.activate_root(ActiveRoot::TalkFocusPopup);
        // The list's own press (`framework.md` §3.12.5.1, `widgets.md` §4.9.1; item LISTSEL1):
        // `click_select` selects the row under the cursor on a LEFT press only — a right press
        // selects nothing and the popup stays open. Then the Menu's arms: message 4 →
        // `NewSelection` + message 7 → `HandleSelection` (row 0 → the squelch toggle), and
        // `Close`; 0x43 (the row chosen last time, again) → `Close` only.
        let Some(wp) = self.ui.wprops else {
            return true;
        };
        let Some(tree) = self.talk_focus.tree.as_mut() else {
            return true;
        };
        let Some(press) = tree.listbox_press(&wp, hit, at, action) else {
            return true;
        };
        let Some(i) = self.talk_focus.rows.iter().position(|&r| r == press.row) else {
            return true;
        };
        // `ui/chat.md` §5.4.2 item 1 (item TALKF1): the chat window's message-7 arm runs
        // `UIElement_Menu::SetSelectedItem(NULL, FALSE)` FIRST — the list holds no selected
        // row between choices, so every `SetSelectedItem(row)` of this menu is a NEW
        // selection (4 → 7) and 0x43 never occurs here. A press whose second select
        // (`MouseDown`'s, on the body) the list answered 0x43 is therefore a 4 too: the
        // selection re-made (the clear emptied it), cleared, and acted on.
        for _ in 0..press.messages.len() {
            if let Some(t) = self.talk_focus.tree.as_mut() {
                t.listbox_select(&wp, press.list, Some(press.row));
                t.listbox_select(&wp, press.list, None);
            }
            if i == 0 {
                self.toggle_squelch_on_current_speakable_target();
            } else {
                let focus = FOCUS_ROWS[i - 1].1;
                self.handle_talk_focus_selection(focus);
            }
        }
        self.close_talk_focus_menu();
        // `widgets.md` §4.9.2 item 1 (ii)–(iii), back in the row's `Scrollable::MouseDown`
        // after the close: `root->Activate()` refuses the now-hidden popup, and the
        // row's `TakeFocus` only leaves it as the popup's remembered focus (item POP2).
        let row = self.talk_focus.rows[i];
        self.activate_root(ActiveRoot::TalkFocusPopup);
        self.popup_take_focus(row);
        true
    }

    /// `UIElement::TakeFocus` on a popup row (`framework.md` §3.14.1.1 item 4): the popup
    /// root's `m_pFocusElement` ← the row, and the manager's focus only while that root is
    /// ACTIVE (item POP2).
    fn popup_take_focus(&mut self, row: usize) {
        if crate::play::rootactivation::take_focus(self, ActiveRoot::TalkFocusPopup, row) {
            if let Some(t) = self.talk_focus.tree.as_mut() {
                t.set_focus(Some(row));
            }
        }
    }

    /// `HandleSelection(focus)`: a disabled row is refused; else `SetTalkFocus(n)`,
    /// the label ← the short name, and for 7 `SetWantsToBeInAllegChat(1)`. Every
    /// `HandleSelection` ends in `ResetAllTalkFocusMenuButtons` (§5.4.2 item 2, item TALKF1).
    pub fn handle_talk_focus_selection(&mut self, focus: u32) {
        if self.talk_focus.allowed & (1 << focus) != 0 {
            self.chat.talk_focus = focus;
            if focus == 7 {
                self.talk_focus.wants_alleg_chat = true;
            }
            // §5.4 (A·R408, item CT3): the arm loads its ONE label key into a `StringInfo` on
            // the UI table and writes the label Text only when it `IsValid` — no other text.
            let label = FOCUS_ROWS
                .iter()
                .find(|(_, f, _)| *f == focus)
                .and_then(|(_, _, key)| {
                    self.ui
                        .strings
                        .get_named(crate::panels::launched::UI_TABLE, key)
                })
                .map(|e| e.render(|_| None));
            if let Some(label) = label {
                self.set_talk_focus_label(&label);
            }
        }
        self.reset_all_talk_focus_menu_buttons();
    }

    fn set_talk_focus_label(&mut self, text: &str) {
        let Some(entry) = self.ui.text_props().map(|tp| tp.entry) else {
            return;
        };
        let Some(w) = self.ui.window(MAIN_CHAT_WINDOW_ID) else {
            return;
        };
        let Some(l) = self.ui.gameplay.find_in_subtree(w, LABEL) else {
            return;
        };
        self.ui.gameplay.set_prop_marked(
            l,
            entry,
            PropValue::String(ac_types::cp1252::encode(text)),
        );
    }

    /// `gmMainChatUI::UseTime` @ `0xCDB20`, every 1.0 s (`ui/chat.md` §5.4.2 item 3, item
    /// TALKF1). With focus 2 **disabled** (no target) it adopts the selection when it is
    /// talkable, not the player and `ObjectsInRange(selectedID, player, radar radius)`; with
    /// focus 2 **enabled** it range-tests the TARGET only (not the selection; an object owned
    /// by the player is skipped) and, out of range or gone, calls `SetSelected(0)`. So
    /// deselecting does not clear the target: the rows keep *Tell to <name>* / *Squelch
    /// (ignore) <name>* while that object stays within the radar radius.
    ///
    /// `PublicWeenieDesc::IsTalkable(type)` is `type == TYPE_CREATURE (0x10)` — one exact
    /// compare, not a bit test (`ui/chat.md` §5.4, A·R379; item FX1). Players and NPCs are
    /// creatures.
    pub fn tick_talk_focus_tracker(&mut self) {
        let now = self.now();
        if now - self.talk_focus.last_check < CHECK_SELECTED_OBJECT_INTERVAL {
            return;
        }
        self.talk_focus.last_check = now;
        let me = self.session.player_id().map(|p| p.0).unwrap_or(0);
        let focus_2_enabled = self.talk_focus.allowed & (1 << 2) != 0;
        if !focus_2_enabled {
            let Some(gid) = self.selected.as_ref().map(|(g, _)| *g) else {
                return;
            };
            if gid == me {
                return;
            }
            let talkable = self
                .session
                .object(gid)
                .is_some_and(|o| o.object_type == 0x10);
            if talkable && self.talk_target_in_radar_range(gid) {
                self.talk_focus_set_selected(gid);
            }
            return;
        }
        let target = self.chat.last_speakable_target;
        if target != 0 && self.owned_by_player(target) {
            return;
        }
        if !self.talk_target_in_radar_range(target) {
            self.talk_focus_set_selected(0);
        }
    }

    /// `ObjectsInRange(gid, player, GetRadarRadius())` for the tracker: the object's
    /// planar distance from the body against the radar radius; a gone object, or no body
    /// yet, is "out of range" (item LF5 — `ui/frontend.md` §3.6.5.3 item 6: before the
    /// player's create `ObjectsInRange(…, player_id)` finds no physics object).
    fn talk_target_in_radar_range(&self, gid: u32) -> bool {
        let Some(p) = self.body_position() else {
            return false;
        };
        let Some(o) = self.session.object(gid) else {
            return false;
        };
        let Some(pos) = o.position.as_ref() else {
            return false;
        };
        let radius = crate::panels::blips::radar_range(p.objcell.raw());
        let block = ac_types::position::get_block_offset(p.objcell.raw(), pos.objcell_id);
        let dx = block.x + pos.origin[0] - p.frame.origin.x;
        let dy = block.y + pos.origin[1] - p.frame.origin.y;
        dx * dx + dy * dy <= radius * radius
    }

    /// Row 0: `ToggleSquelchOnCurrentSpeakableTarget` @ `0xCD230` (§5.4.2 item 5, item
    /// TALKF1) acts on the LAST SPEAKABLE TARGET, not the live selection: target 0 or no
    /// weenie → nothing at all. Else name = the weenie's name and `IsSquelched(target, "",
    /// 1)`: squelched → row 0 state 1 and `0x0058 ModifyCharacterSquelch(0, target, name, 1)`;
    /// not → row 0 state `0x10000001` and `0x0058(1, target, name, 1)` — the look flips on
    /// the SEND, before any answer. The focus and the label do not change.
    pub fn toggle_squelch_on_current_speakable_target(&mut self) {
        let target = self.chat.last_speakable_target;
        if target == 0 {
            return;
        }
        let Some(name) = self
            .session
            .object(target)
            .map(|o| o.name.text().to_string())
        else {
            return;
        };
        let squelched = self.is_talk_target_squelched(target);
        if let Some(&row0) = self.talk_focus.rows.first() {
            let state = if squelched {
                ac_ui::tree::STATE_NORMAL
            } else {
                ROW_STATE_SQUELCHED
            };
            self.set_talk_focus_row_state(row0, state);
        }
        let payload =
            send::modify_character_squelch(!squelched, ac_types::ObjectId(target), &name, 1);
        let step = self.session.send_action(&payload);
        let _ = self.emit(&step);
    }
}

/// The gameplay screen's three kinds of root on the one activation model (items POP1 / POP2 /
/// POP6).
impl crate::play::rootactivation::RootHost<ActiveRoot> for App {
    fn activation(&self) -> &RootActivation {
        &self.root_activation
    }

    fn activation_mut(&mut self) -> &mut RootActivation {
        &mut self.root_activation
    }

    /// Is the root shown — `IsVisible` (`framework.md` §3.14.1.1 item 4)? A dialog root is
    /// shown while it is built (open).
    fn root_visible(&self, root: ActiveRoot) -> bool {
        match root {
            ActiveRoot::Gameplay => true,
            ActiveRoot::TalkFocusPopup => matches!(
                (self.talk_focus.popup, self.talk_focus.tree.as_ref()),
                (Some(p), Some(t)) if t.elements[p].visible
            ),
            ActiveRoot::Dialog(ctx) => self.dialogs.open().any(|d| d.context == ctx),
        }
    }

    /// The root's 0x29 and its remembered focus back into the manager. A restored chat entry
    /// is the keys' text sink again (its 0x2F / 1 re-registers its input maps).
    fn root_activated(&mut self, root: ActiveRoot, focus: Option<usize>) {
        match root {
            ActiveRoot::Gameplay => {
                self.ui.gameplay.set_focus(focus);
                self.sync_focus_edges();
                if focus.is_some_and(|e| self.is_chat_entry(e)) {
                    self.typing = true;
                }
            }
            ActiveRoot::TalkFocusPopup => {
                if let (Some(p), Some(t)) = (self.talk_focus.popup, self.talk_focus.tree.as_mut()) {
                    t.activate(p);
                    t.set_focus(focus);
                }
            }
            // No dialog class answers 0x29 (§3.14.1.1 item 5); the dialog tree's remembered
            // focus — the Save As field's, once a Button took it — returns (item POP6).
            ActiveRoot::Dialog(ctx) => {
                crate::play::rootactivation::dialog_root_activated(&mut self.dialogs, ctx, focus);
            }
        }
    }

    /// The manager's focus cleared (the holder's 0x2F / 0) and kept by the root, then its
    /// 0x2A. With `deliver` the 0x2A reaches the menu's arm at once (raised outside any
    /// broadcast, item 3), which `Close`s the list only while `m_open` and the menu is not the
    /// over-top element (`widgets.md` §4.9.2 item 0). No dialog class answers 0x2A: a
    /// deactivated dialog stays open, drawn over the gameplay root (item 5); its field's
    /// 0x2F / 0 is `Deselect` (`widgets.md` §4.5.4 item 1, item POP6).
    fn root_deactivated(&mut self, root: ActiveRoot, deliver: bool) -> Option<usize> {
        match root {
            ActiveRoot::Gameplay => {
                let kept = self.ui.gameplay.focus();
                self.ui.gameplay.set_focus(None);
                self.sync_focus_edges();
                kept
            }
            ActiveRoot::TalkFocusPopup => {
                let mut kept = None;
                if let (Some(p), Some(t)) = (self.talk_focus.popup, self.talk_focus.tree.as_mut()) {
                    kept = t.focus();
                    t.set_focus(None);
                    t.deactivate(p);
                }
                if deliver && self.talk_focus.open && !self.talk_focus_menu_over_top() {
                    self.close_talk_focus_menu();
                }
                kept
            }
            ActiveRoot::Dialog(ctx) => {
                let kept =
                    crate::play::rootactivation::dialog_root_deactivated(&mut self.dialogs, ctx);
                self.kb_save_field_focus_lost(ctx, kept);
                kept
            }
        }
    }
}

//! The Keyboard Configuration panel — `gmKeyboardUI` + `UIOption_ActionKeyMap`
//! (`ui/panels.md` §6.33, A·R308; the names §6.33.4 / §6.33.15, A·R319) — item KB1.
//!
//! The panel is an `OptionPage` over the **live** key map: every edit rewrites
//! [`crate::play::hud::UiEnv::keymap`] at once; OK writes the keymap file when a row
//! changed; the file is also written by *Save As...* and at shutdown. Showing and hiding
//! take no snapshot. The model (rows, conflicts, `SetBinding`, …) is
//! [`ac_ui::keymap::panel`]; a binding's text is [`crate::keynames`]. The files carry this
//! client's `acre` prefix (ADR 0005 D3): *Load File...* lists only ours, *Save As...*
//! prefixes a name that lacks it.

use crate::keynames;
use crate::play::app::App;
use crate::play::configoptions::{
    MENU_LISTBOX, MENU_POPUP, MENU_POPUP_LAYOUT, MENU_SELECTION_DISPLAY, MENU_TEXT_ITEM,
    MENU_TEXT_ITEM_LAYOUT,
};
use ac_dat::keymap::ControlSpec;
use ac_dat::uilayout::PropValue;
use ac_ui::dialog::{DialogRequest, DialogResult};
use ac_ui::keymap::panel::{self, Capture, Row, Verdict};
use ac_ui::keymap::QualifiedControl;
use ac_ui::tree::UiManager;

/// `gmKeyboardUI` 0x10000020 — the page (§6.33.1).
pub const KB_PAGE: u32 = 0x1000_0020;
/// The ListBox on each tab's page (`UI_Keyboard_ActionMappingListBox`).
const KB_LIST: u32 = 0x1000_0025;
const KB_LOAD: u32 = 0x1000_0027;
const KB_LABEL: u32 = 0x1000_0028;
const KB_SAVE: u32 = 0x1000_0029;
const KB_DEFAULTS: u32 = 0x1000_002A;
const KB_REVERT: u32 = 0x1000_002B;
const KB_OK: u32 = 0x1000_002C;
const KB_CANCEL: u32 = 0x1000_002D;
/// `UI_ActionKeyMap_BindButtons` — the row's three binding buttons.
const BIND_BUTTONS: [u32; 3] = [0x1000_0030, 0x1000_0031, 0x1000_0032];
/// The six pages, in tab order — the classes of [`panel::TAB_CLASSES`].
const TAB_PAGES: [u32; 6] = [
    0x1000_049D,
    0x1000_049F,
    0x1000_04A1,
    0x1000_04A3,
    0x1000_0211,
    0x1000_04A5,
];
/// The ListBox's `entry_templates`: [0] the map header, [1] the binding row.
const T_HEADER: usize = 0;
const T_BINDING: usize = 1;
/// The panel's dialog queue — every button is ignored while one is open on it (§6.33.9).
pub const KB_QUEUE: u32 = 0x1000_0001;
/// `ID_InputMap_*` headers: table enum 7.
const HEADER_TABLE: u32 = 0x2300_0005;
/// `ID_ActionKeyMap_ButtonLabel` (`{LABEL}`): table `0x23000004`.
const LABEL_TABLE: u32 = 0x2300_0004;
/// A Button's normal and ghosted states (`widgets.md` §4.4).
const STATE_NORMAL: u32 = 1;
const STATE_GHOSTED: u32 = 0xD;
/// The keymap file extension.
const KEYMAP_EXT: &str = ".keymap";

/// One row's widgets.
#[derive(Debug, Clone, Default)]
pub struct RowUi {
    pub item: usize,
    pub buttons: [Option<usize>; 3],
}

/// The open Load dialog's menu, built inside the dialog's own tree.
#[derive(Debug, Clone, Default)]
pub struct DialogMenu {
    pub context: u32,
    pub names: Vec<String>,
    pub menu: Option<usize>,
    pub popup: Option<usize>,
    pub rows: Vec<usize>,
    pub open: bool,
}

/// `gmKeyboardUI`'s state.
#[derive(Debug, Default)]
pub struct KeyboardUi {
    pub built: bool,
    pub rows: Vec<Row>,
    pub row_ui: Vec<RowUi>,
    pub lists: [Option<usize>; 6],
    pub label: Option<usize>,
    pub buttons: [Option<usize>; 6],
    /// An armed capture: `(row, button index, the WaitDialog's context)`.
    pub capture: Option<(usize, usize, u32)>,
    /// The Yes / No over a conflict: `(context, row, index, control)`.
    pub conflict: Option<(u32, usize, i32, QualifiedControl)>,
    pub load: Option<DialogMenu>,
    pub save: Option<u32>,
    /// The Save As field 0x2C's edit members (`widgets.md` §4.5.4; item OQ1, U121) — set from
    /// its authored properties at each open.
    pub save_edit: ac_ui::edit::EditState,
    /// *Overwrite {KEYMAP}?*: `(context, name)`.
    pub overwrite: Option<(u32, String)>,
    /// Item EXT25: the Save As / Load slots are a host's (`Action::AskText` / `AskChoice`),
    /// with its tag: the answer goes to `Extensions::dialog_answer`, not to the keymap.
    pub host_text: Option<u32>,
    pub host_menu: Option<u32>,
}

/// Which bottom button (indices into [`KeyboardUi::buttons`]).
const B_LOAD: usize = 0;
const B_SAVE: usize = 1;
const B_DEFAULTS: usize = 2;
const B_REVERT: usize = 3;
const B_OK: usize = 4;
const B_CANCEL: usize = 5;

impl App {
    /// `gmKeyboardUI::PostInit` (§6.33.2): each page's ListBox filed under its class, the
    /// seven parts stored, then `InitOptions`.
    pub fn init_keyboard_page(&mut self) {
        let Some(page) = self.ui.gameplay.get_element(KB_PAGE) else {
            self.log("keyboard panel: gmKeyboardUI 0x10000020 is not in the tree");
            return;
        };
        for (i, &p) in TAB_PAGES.iter().enumerate() {
            self.kb.lists[i] = self
                .ui
                .gameplay
                .find_in_subtree(page, p)
                .and_then(|pg| self.ui.gameplay.find_in_subtree(pg, KB_LIST));
        }
        for (i, id) in [KB_LOAD, KB_SAVE, KB_DEFAULTS, KB_REVERT, KB_OK, KB_CANCEL]
            .into_iter()
            .enumerate()
        {
            self.kb.buttons[i] = self.ui.gameplay.find_in_subtree(page, id);
        }
        self.kb.label = self.ui.gameplay.find_in_subtree(page, KB_LABEL);
        self.kb.built = true;
        self.kb_init_options();
    }

    /// `gmKeyboardUI::InitOptions` (§6.33.2): the label, the defaults copy, every row from
    /// the ACTIONMAP by class then map, each header and row cloned, every row painted, the
    /// snapshot taken.
    pub fn kb_init_options(&mut self) {
        if !self.kb.built {
            return;
        }
        self.kb_set_label();
        let (Some(am), Some(gm), Some(d), Some(wp)) = (
            self.ui.action_map.clone(),
            self.ui.gm_default_map.clone(),
            self.ui.default_map.clone(),
            self.ui.wprops,
        ) else {
            self.log("keyboard panel: no ACTIONMAP / KEYMAP records — no rows");
            return;
        };
        let copy = panel::defaults_copy(&gm, &d, &am, &self.ui.keymap);
        let (rows, tabs) = panel::build_rows(&am, &self.ui.keymap, &copy);
        let mut row_ui = vec![RowUi::default(); rows.len()];
        for (t, &class) in panel::TAB_CLASSES.iter().enumerate() {
            let Some(list) = self.kb.lists[t] else {
                continue;
            };
            let layout = tabs.iter().find(|l| l.class == class);
            let mut order = Vec::new();
            if let Some(l) = layout {
                for (_, rs) in &l.maps {
                    order.push(T_HEADER);
                    order.extend(std::iter::repeat(T_BINDING).take(rs.len()));
                }
            }
            let items =
                match self
                    .ui
                    .gameplay
                    .listbox_set_items_from(&self.ui.set, &wp, list, &order)
                {
                    Ok(items) => items,
                    Err(e) => {
                        self.log(&format!("keyboard panel: tab {t}'s rows: {e:?}"));
                        continue;
                    }
                };
            let Some(l) = layout else {
                continue;
            };
            let mut it = items.into_iter();
            for (map, rs) in &l.maps {
                // `GetStringInfoFromInputMapID`: `ID_InputMap_<map name>`, blank when absent.
                let Some(header) = it.next() else {
                    break;
                };
                let text = self
                    .ui
                    .input_maps
                    .name_for(*map)
                    .map(|n| format!("ID_InputMap_{}", String::from_utf8_lossy(n)))
                    .and_then(|k| self.ui.strings.get_named(HEADER_TABLE, &k))
                    .map(|e| e.render(|_| None))
                    .unwrap_or_default();
                self.ui.set_entry_text(header, &text);
                for &r in rs {
                    let Some(item) = it.next() else {
                        break;
                    };
                    let mut buttons = [None; 3];
                    for (b, id) in BIND_BUTTONS.iter().enumerate() {
                        buttons[b] = self.ui.gameplay.find_in_subtree(item, *id);
                    }
                    row_ui[r] = RowUi { item, buttons };
                }
            }
        }
        self.kb.rows = rows;
        self.kb.row_ui = row_ui;
        // `UIOption_ActionKeyMap::Init`: the row's text, and its description as the
        // tooltip when non-empty (the row then mouse-visible).
        for i in 0..self.kb.rows.len() {
            let (name, desc) = (
                self.kb_string(self.kb.rows[i].name),
                self.kb_string(self.kb.rows[i].description),
            );
            let item = self.kb.row_ui[i].item;
            if item == 0 {
                continue;
            }
            self.ui.set_entry_text(item, &name);
            if !desc.is_empty() {
                self.ui.gameplay.elements[item].mouse_visible_req = true;
                self.ui.gameplay.elements[item].set_tooltip(Some(desc));
            }
            self.kb_refresh_row(i);
        }
        self.kb_save_current_values();
        self.log(&format!(
            "keyboard panel: {} rows under {} map headers on {} tabs",
            self.kb.rows.len(),
            tabs.iter().map(|t| t.maps.len()).sum::<usize>(),
            tabs.len()
        ));
    }

    /// A string of the ACTIONMAP's table (`m_action_name` / the description).
    fn kb_string(&self, id: u32) -> String {
        let table = self.ui.action_map.as_ref().map_or(0, |am| am.string_table);
        self.ui
            .strings
            .get(table, id)
            .map(|e| e.render(|_| None))
            .unwrap_or_default()
    }

    /// The name label 0x10000028: the current keymap file (§6.33.10).
    fn kb_set_label(&mut self) {
        let name = self.kb_file_name();
        if let Some(l) = self.kb.label {
            self.ui.set_entry_text(l, &name);
        }
    }

    /// `gmClient` +0x144 — the current keymap file's name.
    pub fn kb_file_name(&self) -> String {
        self.args
            .user_files
            .as_ref()
            .map(|f| f.keymap_name.clone())
            .unwrap_or_default()
    }

    /// `UIOption_ActionKeyMap::Refresh` (§6.33.4): the current list in order, each binding
    /// with a non-empty name on the next of the three buttons (text `{LABEL}`, the
    /// change / remove tooltip), a fourth or later not shown; every button left over
    /// emptied with the add tooltip; all three in state 1.
    fn kb_refresh_row(&mut self, i: usize) {
        let Some(row) = self.kb.rows.get(i).cloned() else {
            return;
        };
        let buttons = self.kb.row_ui[i].buttons;
        let mut texts: Vec<String> = Vec::new();
        for q in &row.current {
            if texts.len() == panel::BUTTONS {
                break;
            }
            let n = keynames::name_of(&self.ui.keymap, &self.ui.strings, q);
            if !n.is_empty() {
                texts.push(n);
            }
        }
        for (b, button) in buttons.iter().enumerate() {
            let Some(button) = *button else {
                continue;
            };
            // [DERIVED — the two tooltips are the spec's quoted English (§6.33.4); their
            // tokens are not named. Item KB1.]
            let (text, tip) = match texts.get(b) {
                Some(name) => {
                    let label = self
                        .ui
                        .strings
                        .get_named(LABEL_TABLE, "ID_ActionKeyMap_ButtonLabel")
                        .map(|e| e.render(|_| Some(name.clone())))
                        .filter(|t| !t.is_empty())
                        .unwrap_or_else(|| name.clone());
                    (
                        label,
                        format!(
                            "('{name}') Left-Click to change this binding. Right-click to remove it."
                        ),
                    )
                }
                None => (
                    String::new(),
                    "Left-Click to add a binding for this action.".to_string(),
                ),
            };
            self.ui.set_entry_text(button, &text);
            self.ui.gameplay.elements[button].mouse_visible_req = true;
            self.ui.gameplay.elements[button].set_tooltip(Some(tip));
            self.ui.gameplay.set_button_state(button, STATE_NORMAL);
        }
    }

    /// `gmKeyboardUI::OnOptionChanged` (§6.33.9): *Revert* in state 1 while any row differs
    /// from the snapshot, 0xD (ghosted) otherwise.
    fn kb_on_option_changed(&mut self) {
        let any = self.kb.rows.iter().any(Row::changed);
        if let Some(b) = self.kb.buttons[B_REVERT] {
            self.ui
                .gameplay
                .set_button_state(b, if any { STATE_NORMAL } else { STATE_GHOSTED });
        }
    }

    /// `SaveCurrentValues` (+0x138): the snapshot is the current list, every row.
    fn kb_save_current_values(&mut self) {
        for r in &mut self.kb.rows {
            r.saved = r.current.clone();
        }
        self.kb_on_option_changed();
    }

    /// `RestoreSavedValues` (+0x140): every changed row's `RestoreSavedValue`, in
    /// registration order, each repainted; the change hook.
    fn kb_restore_saved_values(&mut self) {
        let Some(am) = self.ui.action_map.clone() else {
            return;
        };
        for i in 0..self.kb.rows.len() {
            if self.kb.rows[i].changed() {
                panel::restore_saved_value(&mut self.ui.keymap, &am, &mut self.kb.rows[i]);
                self.kb_refresh_row(i);
            }
        }
        self.kb_on_option_changed();
    }

    /// *Defaults* — `gmKeyboardUI::RestoreDefaultValues` (§6.33.9): `ClearKeyMap`,
    /// `AddKeyMap(0x10000001)`, `AddKeyMap(1)` — the two records alone, without the file —
    /// then each row's `RestoreDefaultValue` (current = its defaults, repaint only).
    fn kb_restore_default_values(&mut self) {
        self.ui.apply_keymap_file(None);
        for i in 0..self.kb.rows.len() {
            self.kb.rows[i].current = self.kb.rows[i].defaults.clone();
            self.kb_refresh_row(i);
        }
        self.kb_on_option_changed();
        self.log("keyboard panel: Defaults — the live map is the two DAT keymaps");
    }

    /// Is a dialog open on the panel's queue (§6.33.9: every button is then ignored)?
    fn kb_dialog_open(&self) -> bool {
        self.dialogs.open().any(|d| d.request.queue == KB_QUEUE)
    }

    /// The row and button index of a click on a binding button (or its pieces).
    fn kb_bind_button_at(&self, element: usize) -> Option<(usize, usize)> {
        for (i, r) in self.kb.row_ui.iter().enumerate() {
            for (b, button) in r.buttons.iter().enumerate() {
                if let Some(button) = *button {
                    if element == button || self.ui.gameplay.is_descendant(element, button) {
                        return Some((i, b));
                    }
                }
            }
        }
        None
    }

    fn kb_bottom_button_at(&self, element: usize) -> Option<usize> {
        self.kb.buttons.iter().position(|b| {
            b.is_some_and(|b| element == b || self.ui.gameplay.is_descendant(element, b))
        })
    }

    /// A left click in the panel (element message 1 / `0x19` with 7). Returns whether it
    /// was the panel's AND should stop there — OK and Cancel answer `false` so their
    /// `click_action` (0x1000001F) hides the panel on the same click.
    pub fn keyboard_panel_press(&mut self, element: usize) -> bool {
        if !self.kb.built {
            return false;
        }
        if let Some((row, b)) = self.kb_bind_button_at(element) {
            if !self.kb_dialog_open() {
                self.kb_initiate_binding(row, b);
            }
            return true;
        }
        let Some(which) = self.kb_bottom_button_at(element) else {
            return false;
        };
        if self.kb_dialog_open() {
            return true;
        }
        match which {
            B_OK => {
                if self.kb.rows.iter().any(Row::changed) {
                    let name = self.kb_file_name();
                    self.kb_save_keymap(&name, false);
                }
                self.kb_save_current_values();
                false
            }
            B_CANCEL => {
                self.kb_restore_saved_values();
                false
            }
            B_REVERT => {
                self.kb_restore_saved_values();
                true
            }
            B_DEFAULTS => {
                self.kb_restore_default_values();
                true
            }
            B_LOAD => {
                self.kb_make_load_dialog();
                true
            }
            B_SAVE => {
                self.kb_make_save_dialog();
                true
            }
            _ => false,
        }
    }

    /// A right click (element message `0x19` with 8) on a FILLED binding button →
    /// `EraseBinding(index)` (§6.33.8): no dialog.
    pub fn keyboard_panel_right_click(&mut self, element: usize) -> bool {
        if !self.kb.built {
            return false;
        }
        let Some((row, b)) = self.kb_bind_button_at(element) else {
            return false;
        };
        let Some(am) = self.ui.action_map.clone() else {
            return true;
        };
        if b >= self.kb.rows[row].current.len() {
            return true;
        }
        if let Some(old) = panel::erase_binding(&mut self.ui.keymap, &am, &mut self.kb.rows[row], b)
        {
            self.kb_refresh_notice(old, row);
        }
        self.kb_on_option_changed();
        true
    }

    /// `InitiateBinding(index)` (§6.33.5 step 1): the capture prompt — a WaitDialog, no
    /// buttons, queue 0x10000001, modal — and the row as the exclusive key-hit handler.
    fn kb_initiate_binding(&mut self, row: usize, index: usize) {
        let action = self.kb_string(self.kb.rows[row].name);
        // [DERIVED — the dialog texts of §6.33.5–§6.33.9 are the spec's quoted English; their
        // string-table tokens are not named. Item KB1.]
        let text = format!(
            "The next key you press or mouse button that you click will be mapped to the '{action}' action.  You may combine keys with SHIFT, CTRL or ALT to create new mappings.  Remapping joystick input or mouse buttons zero(0) or one(1) is not supported.\n\nPress the ESC key to cancel."
        );
        let req = DialogRequest::wait(text).queued_on(KB_QUEUE).modal();
        if let Some(ctx) = self.kb_make_dialog(req) {
            self.kb.capture = Some((row, index, ctx));
        }
    }

    fn kb_make_dialog(&mut self, req: DialogRequest) -> Option<u32> {
        match self.make_dialog(req) {
            Ok(ctx) => {
                self.ui.fit_dialog(&mut self.dialogs, ctx);
                Some(ctx)
            }
            Err(e) => {
                self.log(&format!("keyboard panel dialog: {e:?}"));
                None
            }
        }
    }

    /// Is a capture armed (`CInputManager::CallKeyHitHandler` has a handler)?
    pub fn kb_capturing(&self) -> bool {
        self.kb.capture.is_some()
    }

    /// `KeyHitHandler` (§6.33.5 steps 2–3): offered every input event before any input map
    /// while a capture is armed; every one is eaten. `device_type` is the control's device
    /// (keyboard 1 / mouse 2); `activation` the event's.
    pub fn kb_key_hit(&mut self, control: ControlSpec, activation: u32, device_type: u8) {
        let Some((row, index, ctx)) = self.kb.capture else {
            return;
        };
        let meta = self.meta_mode();
        let verdict = panel::capture(
            control,
            meta,
            activation,
            device_type == keynames::DEVICE_KEYBOARD,
            device_type == keynames::DEVICE_MOUSE,
        );
        match verdict {
            Capture::Ignore => {}
            Capture::Cancel => {
                self.kb_end_capture(ctx);
                self.log("keyboard panel: capture cancelled (Esc)");
            }
            Capture::Take(qc) => {
                self.kb_end_capture(ctx);
                self.kb_bind(row, index as i32, qc, false);
            }
        }
    }

    /// The capture ends: unregister, close the WaitDialog.
    fn kb_end_capture(&mut self, ctx: u32) {
        self.kb.capture = None;
        let display = self.ui.gameplay.display();
        self.dialogs
            .close(&self.ui.set, display, ctx, DialogResult::No);
    }

    /// The live map's device index of a device type (keyboard 1, mouse 2).
    pub fn kb_device_index(&self, device_type: u8) -> Option<u8> {
        self.ui
            .keymap
            .devices
            .iter()
            .position(|d| d.device_type == device_type)
            .map(|i| i as u8)
    }

    /// §6.33.5 step 3's tail: the same control already held → nothing; else the conflict
    /// set → `SetBinding` now, the refusal, or the Yes / No. `skip` is the 0xC half's flag.
    fn kb_bind(&mut self, row: usize, index: i32, qc: QualifiedControl, skip: bool) {
        let Some(am) = self.ui.action_map.clone() else {
            return;
        };
        if self.kb.rows[row].current.contains(&qc) {
            return;
        }
        if skip {
            self.kb_set_binding(row, index, qc);
            return;
        }
        let set = panel::conflict_set(&self.ui.keymap, &am, self.kb.rows[row].map, qc);
        let key = keynames::name_of(&self.ui.keymap, &self.ui.strings, &qc);
        match panel::verdict(&am, set) {
            Verdict::Bind => self.kb_set_binding(row, index, qc),
            Verdict::Refuse => {
                // [DERIVED — the refusal MessageDialog's queue / modality are not stated; it opens
                // on the default queue, not modal. Item KB1.]
                let req = DialogRequest::message(format!(
                    "'{key}' is currently bound to a non user-bindable action. Please select a different binding."
                ));
                self.kb_make_dialog(req);
            }
            Verdict::Ask(triples) => {
                let action_name = |app: &App, map: u32, action: u32| {
                    let id = am.row(map, action).map_or(0, |v| v.name);
                    app.kb_string(id)
                };
                let text = if triples.len() == 1 {
                    let (m, _, a) = triples[0];
                    format!(
                        "'{key}' is currently bound to '{}'. Do you wish to erase that binding?",
                        action_name(self, m, a)
                    )
                } else {
                    let mut t = format!("'{key}' conflicts with the following bindings:\n");
                    for &(m, q, a) in &triples {
                        let k = keynames::name_of(&self.ui.keymap, &self.ui.strings, &q);
                        t.push_str(&format!("'{}' ('{k}')\n", action_name(self, m, a)));
                    }
                    t.push_str("\nDo you wish to erase those bindings?");
                    t
                };
                let req = DialogRequest::confirmation(text)
                    .queued_on(KB_QUEUE)
                    .modal();
                if let Some(ctx) = self.kb_make_dialog(req) {
                    self.kb.conflict = Some((ctx, row, index, qc));
                }
            }
        }
    }

    /// `SetBinding` (§6.33.7) and its refresh notice: every row that held the control
    /// re-reads its list from the live map; the edited row repaints; the change hook.
    fn kb_set_binding(&mut self, row: usize, index: i32, qc: QualifiedControl) {
        let Some(am) = self.ui.action_map.clone() else {
            return;
        };
        panel::set_binding(&mut self.ui.keymap, &am, &mut self.kb.rows[row], qc, index);
        self.kb_refresh_notice(qc, row);
        self.kb_on_option_changed();
        let name = self.kb_string(self.kb.rows[row].name);
        let key = keynames::name_of(&self.ui.keymap, &self.ui.strings, &qc);
        self.log(&format!("keyboard panel: '{name}' ← {key}"));
    }

    /// After a host's binding change (EXT33 BindKey): the open panel's rows that hold `qc` or
    /// belong to a changed action re-read from the live map (§6.33.7 step 4's refresh).
    pub(crate) fn kb_refresh_holding(&mut self, qc: QualifiedControl) {
        for i in 0..self.kb.rows.len() {
            let (a, m) = (self.kb.rows[i].action, self.kb.rows[i].map);
            let now = self.ui.keymap.find_keys_for_action(a, m);
            if now != self.kb.rows[i].current || panel::holds(&self.kb.rows[i], qc) {
                self.kb.rows[i].current = now;
                self.kb_refresh_row(i);
            }
        }
    }

    /// `SendNotice_RefreshActionKeyMapping(control)` (§6.33.7 step 4): each row holding the
    /// control re-reads from the live map and repaints; `edited` repaints too.
    fn kb_refresh_notice(&mut self, qc: QualifiedControl, edited: usize) {
        for i in 0..self.kb.rows.len() {
            if i != edited && panel::holds(&self.kb.rows[i], qc) {
                let (a, m) = (self.kb.rows[i].action, self.kb.rows[i].map);
                self.kb.rows[i].current = self.ui.keymap.find_keys_for_action(a, m);
                self.kb_refresh_row(i);
            }
        }
        self.kb_refresh_row(edited);
    }

    /// `RecvNotice_CloseDialog` for the panel's dialogs. `typed` / `choice` are the text-input
    /// and menu answers. Returns whether the dialog was the panel's.
    pub fn kb_close_dialog(
        &mut self,
        context: u32,
        result: DialogResult,
        typed: &str,
        choice: i32,
    ) -> bool {
        let yes = result == DialogResult::Yes;
        if let Some((ctx, row, index, qc)) = self.kb.conflict {
            if ctx == context {
                self.kb.conflict = None;
                if yes {
                    self.kb_set_binding(row, index, qc);
                }
                return true;
            }
        }
        if let Some(m) = self.kb.load.clone() {
            if m.context == context {
                self.kb.load = None;
                if let Some(tag) = self.kb.host_menu.take() {
                    let ok = result == DialogResult::Yes || choice >= 0;
                    self.ext.dialog_answer(tag, ok, "", choice);
                    return true;
                }
                // The type-7 arm reads 0xAB alone, never `0x92` (`panels.md` §6.7.7 item 9 (d),
                // A·R520 [K2] [K3]): `HandleCloseLoadKeymapDialog(index)` — an index →
                // `gmClient::InitKeymap(name)` + `InitOptions`; −1 → nothing. OK wrote the
                // selection, Cancel −1; `Reset` wrote nothing, so it reads the request's
                // preselect: the current file RELOADED, unsaved edits dropped (item TEAR1).
                if choice >= 0 {
                    if let Some(name) = m.names.get(choice as usize) {
                        self.kb_init_keymap(&name.clone());
                    }
                }
                return true;
            }
        }
        if self.kb.save == Some(context) {
            self.kb.save = None;
            if let Some(tag) = self.kb.host_text.take() {
                self.ext.dialog_answer(tag, yes, typed, -1);
                return true;
            }
            if yes && !typed.is_empty() {
                self.kb_save_keymap(typed, true);
            }
            return true;
        }
        if let Some((ctx, name)) = self.kb.overwrite.clone() {
            if ctx == context {
                self.kb.overwrite = None;
                if yes {
                    self.kb_save_keymap(&name, false);
                }
                return true;
            }
        }
        false
    }

    // --- files ------------------------------------------------------------------------------

    /// *Load File...* (§6.33.9): a ConfirmationMenuDialog (queue 0x10000001, modal) over every
    /// `*.keymap` in the keymap folder, the current file preselected.
    fn kb_make_load_dialog(&mut self) {
        let Some(dir) = self.args.user_files.as_ref().map(|f| f.dir.clone()) else {
            return;
        };
        // [DERIVED — the folder's own listing order (`read_dir`); `PSUtils::find_files`'s
        // order is UNKNOWN (§6.33.14). ADR 0005 D3: only this client's `acre` files. Item KB1.]
        let names: Vec<String> = std::fs::read_dir(&dir)
            .map(|rd| {
                rd.filter_map(|e| e.ok())
                    .filter_map(|e| e.file_name().into_string().ok())
                    .filter(|n| {
                        n.to_ascii_lowercase().ends_with(KEYMAP_EXT)
                            && n.starts_with(crate::userfiles::PREFIX)
                    })
                    .collect()
            })
            .unwrap_or_default();
        let current = self.kb_file_name().to_ascii_lowercase();
        // `MakeLoadKeymapDialog`'s 0xAB: the current file's index, absent (−1) when the folder
        // has no file of that name (`panels.md` §6.7.7 item 9 (d), A·R520 [K3]).
        let pick = names.iter().position(|n| n.to_ascii_lowercase() == current);
        let req = DialogRequest::menu(
            "Select a keymap from the list. WARNING: Any changes you have made to the current keymap will be lost!",
            names.clone(),
        )
        .queued_on(KB_QUEUE)
        .modal();
        let Some(ctx) = self.kb_make_dialog(req) else {
            return;
        };
        let mut menu = DialogMenu {
            context: ctx,
            names,
            ..Default::default()
        };
        self.kb_menu_build(&mut menu, pick);
        self.kb.load = Some(menu);
    }

    /// *Save As...*: a ConfirmationTextInputDialog (queue 0x10000001, modal).
    fn kb_make_save_dialog(&mut self) {
        let req = DialogRequest::text_input("Enter a name to save your customized keymap:")
            .queued_on(KB_QUEUE)
            .modal();
        self.kb.save = self.kb_make_dialog(req);
        // `framework.md` §4.2.3: field 0x2C is `editable`, `selectable`, `focus_on_show`, and
        // the dialog's `SetData` `Activate`s it — it holds the focus from the open, its edit
        // members as its properties leave them (items OQ1 / POP6: the shared field body).
        if let Some(ctx) = self.kb.save {
            if let Some(edit) = crate::play::dialogfield::shown(&self.ui, &mut self.dialogs, ctx) {
                self.kb.save_edit = edit;
            }
        }
    }

    /// Item EXT25: a host's text question in the Save As slot (its typing, caret and focus are
    /// the slot's own).
    pub(crate) fn host_ask_text(
        &mut self,
        tag: u32,
        prompt: &str,
        initial: &str,
    ) -> Result<(), &'static str> {
        if self.kb.save.is_some() || self.kb.load.is_some() {
            return Err("a dialog is already open");
        }
        let req = DialogRequest::text_input(prompt)
            .queued_on(KB_QUEUE)
            .modal();
        self.kb.save = self.kb_make_dialog(req);
        let Some(ctx) = self.kb.save else {
            return Err("the dialog did not open");
        };
        self.kb.host_text = Some(tag);
        if let Some(mut edit) = crate::play::dialogfield::shown(&self.ui, &mut self.dialogs, ctx) {
            if !initial.is_empty() {
                if let Some(d) = self.dialogs.open_mut().find(|d| d.context == ctx) {
                    d.typed = initial.to_string();
                }
                edit.cursor = initial.chars().count();
                if let Some(f) = crate::play::dialogfield::field_of(&self.dialogs, ctx) {
                    crate::play::dialogfield::write(&self.ui, &mut self.dialogs, ctx, f, &edit);
                }
            }
            self.kb.save_edit = edit;
        }
        Ok(())
    }

    /// Item EXT25: a host's choice question in the Load slot.
    pub(crate) fn host_ask_choice(
        &mut self,
        tag: u32,
        prompt: &str,
        items: Vec<String>,
        pick: Option<usize>,
    ) -> Result<(), &'static str> {
        if self.kb.save.is_some() || self.kb.load.is_some() {
            return Err("a dialog is already open");
        }
        let req = DialogRequest::menu(prompt, items.clone())
            .queued_on(KB_QUEUE)
            .modal();
        let Some(ctx) = self.kb_make_dialog(req) else {
            return Err("the dialog did not open");
        };
        let mut menu = DialogMenu {
            context: ctx,
            names: items,
            ..Default::default()
        };
        self.kb_menu_build(&mut menu, pick);
        self.kb.load = Some(menu);
        self.kb.host_menu = Some(tag);
        Ok(())
    }

    /// The open Save As dialog's field 0x2C: `(context, element)`.
    fn kb_save_field(&self) -> Option<(u32, usize)> {
        let ctx = self.kb.save?;
        Some((ctx, crate::play::dialogfield::field_of(&self.dialogs, ctx)?))
    }

    /// `gmClient::InitKeymap(name)` (§11.6.2 with that file) — the file becomes the current
    /// keymap file — then `InitOptions` rebuilds every row and takes a new snapshot.
    fn kb_init_keymap(&mut self, name: &str) {
        let Some(dir) = self.args.user_files.as_ref().map(|f| f.dir.clone()) else {
            return;
        };
        let bytes = std::fs::read(dir.join(name)).ok();
        let ok = self.ui.apply_keymap_file(bytes.as_deref());
        self.kb_set_file_name(name);
        self.kb_init_options();
        self.log(&format!(
            "keyboard panel: loaded {name} ({})",
            if ok {
                "merged"
            } else {
                "not read — the two DAT keymaps alone"
            }
        ));
    }

    /// `gmClient::SetKeyMapFileName`: the current file and `Input.KeymapFile`.
    fn kb_set_file_name(&mut self, name: &str) {
        if let Some(f) = self.args.user_files.as_mut() {
            f.keymap_name = name.to_string();
            f.keymap = f.dir.join(name);
        }
        self.args
            .preferences
            .set_string(crate::prefs::KEYMAP_FILE_KEY, name);
    }

    /// `gmKeyboardUI::SaveKeymap(name, ask)` (§6.33.9): `.keymap` appended unless present;
    /// a read-only file refuses; an existing one with `ask` asks first; else the name
    /// becomes the current file, the whole live map is written, the label updated and the
    /// preferences saved.
    fn kb_save_keymap(&mut self, name: &str, ask: bool) {
        let Some(dir) = self.args.user_files.as_ref().map(|f| f.dir.clone()) else {
            return;
        };
        let mut name = name.to_string();
        if !name.to_ascii_lowercase().ends_with(KEYMAP_EXT) {
            name.push_str(KEYMAP_EXT);
        }
        // [DERIVED — ADR 0005 D3: a name without this client's `acre` prefix gets it, so no
        // retail-named file is ever written. Item KB1.]
        if !name.starts_with(crate::userfiles::PREFIX) {
            name = format!("{}-{name}", crate::userfiles::PREFIX);
        }
        let path = dir.join(&name);
        if let Ok(meta) = std::fs::metadata(&path) {
            if meta.permissions().readonly() {
                // [DERIVED — this MessageDialog's queue / modality are not stated; the default
                // queue, not modal. Item KB1.]
                let req = DialogRequest::message(format!(
                    "Could not overwrite {name}. Keymap was not saved."
                ));
                self.kb_make_dialog(req);
                return;
            }
            if ask {
                // [DERIVED — the Overwrite confirmation's queue / modality are not stated; the
                // panel's 0x10000001, modal, like the Load and Save dialogs. Item KB1.]
                let req = DialogRequest::confirmation(format!("Overwrite {name}?"))
                    .queued_on(KB_QUEUE)
                    .modal();
                if let Some(ctx) = self.kb_make_dialog(req) {
                    self.kb.overwrite = Some((ctx, name));
                }
                return;
            }
        }
        self.kb_set_file_name(&name);
        let bytes = self.ui.keymap_file_bytes();
        if let Err(e) = std::fs::write(&path, bytes) {
            self.log(&format!("keyboard panel: {}: {e}", path.display()));
            return;
        }
        self.kb_set_label();
        self.args.save_preferences();
        self.log(&format!(
            "keyboard panel: the live keymap written to {name}"
        ));
    }

    // --- the Load dialog's menu (a `UIElement_Menu` inside the dialog, `widgets.md` §4.9) ---

    /// `Menu::InsertTextItem` for each name into the dialog's menu 0x21, `pick` selected (item 0
    /// when the request carries none) and written as the dialog's 0xAB (−1 when none).
    fn kb_menu_build(&mut self, menu: &mut DialogMenu, pick: Option<usize>) {
        let (Some(wp), Some(entry)) = (self.ui.wprops, self.ui.text_props().map(|t| t.entry))
        else {
            return;
        };
        let set = &self.ui.set;
        let Some(d) = self.dialogs.open_mut().find(|d| d.context == menu.context) else {
            return;
        };
        d.selection = pick.unwrap_or(0) as i32;
        d.choice = pick.map_or(-1, |k| k as i32);
        let Some(m) = d.mgr.get_element(ac_ui::dialog::MENU) else {
            return;
        };
        menu.menu = Some(m);
        let word = |mgr: &UiManager, prop: u32| match mgr.elements[m].inq_property(prop) {
            Some(PropValue::Integer(v))
            | Some(PropValue::Enum(v))
            | Some(PropValue::DataFile(v))
            | Some(PropValue::InstanceId(v)) => Some(*v),
            _ => None,
        };
        let (Some(popup_id), Some(layout), Some(list_id), Some(item_id), Some(item_layout)) = (
            word(&d.mgr, MENU_POPUP),
            word(&d.mgr, MENU_POPUP_LAYOUT),
            word(&d.mgr, MENU_LISTBOX),
            word(&d.mgr, MENU_TEXT_ITEM),
            word(&d.mgr, MENU_TEXT_ITEM_LAYOUT),
        ) else {
            return;
        };
        if set.access_element(layout, popup_id).is_err() {
            return;
        }
        let Ok(item_desc) = set.access_element(item_layout, item_id).cloned() else {
            return;
        };
        let root = d.root;
        // `widgets.md` §4.9: `MakePopup` creates the popup through `CreateRootElement` — a root
        // owns its own surface (§3.1.1 item 1; it authors no `0xCD`). Under the dialog root
        // `0x1F`, which authors `0xCD` 0 and owns none, it would paint nowhere (item FX1).
        let Some(popup) = d.mgr.make_menu_popup(set, root, layout, popup_id) else {
            return;
        };
        let Some(list) = d.mgr.find_in_subtree(popup, list_id) else {
            return;
        };
        // One column: the dialog's menu is a plain list (this panel's law, kept).
        let Some(rows) =
            d.mgr
                .menu_fill_text_rows(set, &wp, list, &item_desc, &menu.names, 1, entry)
        else {
            return;
        };
        let (pr, lr) = (d.mgr.elements[popup].rect, d.mgr.elements[list].rect);
        let paper = rows.iter().fold(0, |h, &r| {
            let b = d.mgr.elements[r].rect;
            h.max(b.y + b.h)
        });
        d.mgr.set_box(
            popup,
            ac_ui::layout::Rect {
                h: paper + (pr.h - lr.h),
                ..pr
            },
        );
        menu.popup = Some(popup);
        menu.rows = rows;
        Self::kb_menu_show_choice(d, menu, entry, word(&d.mgr, MENU_SELECTION_DISPLAY));
    }

    /// `NewSelection`: the chosen name into the menu's value plate; the row in state 6.
    fn kb_menu_show_choice(
        d: &mut ac_ui::dialog::OpenDialog,
        menu: &DialogMenu,
        entry: u32,
        plate_id: Option<u32>,
    ) {
        let k = d.selection.max(0) as usize;
        for (n, &r) in menu.rows.iter().enumerate() {
            d.mgr
                .set_state(r, if n == k { 6 } else { ac_ui::tree::STATE_NORMAL });
        }
        let text = menu.names.get(k).cloned().unwrap_or_default();
        if let (Some(m), Some(pid)) = (menu.menu, plate_id) {
            if let Some(plate) = d.mgr.find_in_subtree(m, pid) {
                d.mgr.set_prop_marked(
                    plate,
                    entry,
                    PropValue::String(ac_types::cp1252::encode(&text)),
                );
            }
        }
    }

    /// A press over the Load dialog (the topmost) with its popup OPEN: a press on a row picks
    /// it (`widgets.md` §4.9.1: the list selects on `0x1C` with action `7` — a choice commits
    /// on the press) and closes the list; a press on the menu itself is the menu's own
    /// (`UIElement_Button::MouseDown`, `App::dialog_button_press` — its 0x2A is ignored while
    /// the menu is the over-top element, and the release's message 1 `Close`s, §4.9.1 /
    /// §4.9.2 item 0; item POP4); anywhere else the dialog root's activation is the popup's
    /// `0x2A` — the list closes and the press goes on. With the popup closed nothing here
    /// takes the press: the menu opens on its message 1, the click (§4.9.1 row 1). Returns
    /// whether the list took the press. A non-`left` press (item POP3) picks no row and
    /// toggles nothing; on the open list or the menu it changes nothing, elsewhere it closes
    /// the list.
    pub fn kb_menu_dialog_input(&mut self, at: (i32, i32), left: bool) -> bool {
        let Some(mut menu) = self.kb.load.clone() else {
            return false;
        };
        if self.dialogs.topmost().map(|d| d.context) != Some(menu.context) || !menu.open {
            return false;
        }
        let entry = self.ui.text_props().map(|t| t.entry);
        let Some(d) = self.dialogs.open_mut().find(|d| d.context == menu.context) else {
            return false;
        };
        let inside = |mgr: &UiManager, i: usize| {
            let r = mgr.abs_rect(i);
            at.0 >= r.x && at.1 >= r.y && at.0 < r.x + r.w && at.1 < r.y + r.h
        };
        let plate = match menu
            .menu
            .and_then(|m| d.mgr.elements[m].inq_property(MENU_SELECTION_DISPLAY))
        {
            Some(PropValue::Integer(v)) | Some(PropValue::Enum(v)) => Some(*v),
            _ => None,
        };
        let over = |e: Option<usize>| e.is_some_and(|e| inside(&d.mgr, e));
        if over(menu.menu) {
            return false;
        }
        let mut took = false;
        if !left {
            if menu.rows.iter().any(|&r| inside(&d.mgr, r)) {
                return true;
            }
        } else if let Some(k) = menu.rows.iter().position(|&r| inside(&d.mgr, r)) {
            d.selection = k as i32;
            if let Some(e) = entry {
                Self::kb_menu_show_choice(d, &menu, e, plate);
            }
            took = true;
        }
        Self::kb_menu_close(d, &mut menu);
        self.kb.load = Some(menu);
        took
    }

    /// The menu's own message 1 — its click, `UIElement_Button::MouseUp`'s broadcast
    /// (`widgets.md` §4.9.1 row 1): `Close` if open else `Open`. `Open` (§4.9): the popup at
    /// the menu's screen x0 / y1 (below), shown, `highlighted` ← true (the checked look
    /// through `UpdateState_`); `Close`: hidden, `highlighted` ← false. Item POP4.
    pub(crate) fn kb_menu_toggle(&mut self, ctx: u32) {
        let Some(mut menu) = self.kb.load.clone() else {
            return;
        };
        if menu.context != ctx {
            return;
        }
        let Some(d) = self.dialogs.open_mut().find(|d| d.context == ctx) else {
            return;
        };
        if menu.open {
            Self::kb_menu_close(d, &mut menu);
        } else if let (Some(m), Some(p)) = (menu.menu, menu.popup) {
            let r = d.mgr.abs_rect(m);
            d.mgr.move_to(p, r.x, r.y + r.h);
            d.mgr.set_visible(p, true);
            d.mgr.set_highlighted(m, true);
            menu.open = true;
        }
        self.kb.load = Some(menu);
    }

    /// `UIElement_Menu::Close` (`widgets.md` §4.9): the popup hidden, `highlighted` ← false,
    /// `m_open` cleared.
    fn kb_menu_close(d: &mut ac_ui::dialog::OpenDialog, menu: &mut DialogMenu) {
        if let Some(p) = menu.popup {
            d.mgr.set_visible(p, false);
        }
        if let Some(m) = menu.menu {
            d.mgr.set_highlighted(m, false);
        }
        menu.open = false;
    }

    /// **Item OQ1 (U121)** — the open Save As dialog's field 0x2C is an editable one-line Text
    /// (`panels.md` §6.33.9, `framework.md` §4.2.3): a key press is the shared field body's
    /// ([`crate::play::dialogfield::key`], item POP6) — `widgets.md` §4.5.4's maps 7 / 8 and
    /// `CharacterHandler`, only while the field holds the focus. Returns whether it was taken
    /// (every key while the dialog is open: it is modal).
    pub fn kb_text_dialog_key(&mut self, key: &winit::event::KeyEvent) -> bool {
        let Some((ctx, _)) = self.kb_save_field() else {
            return false;
        };
        let kc = crate::play::dialogfield::KeyCtx {
            meta: self.meta_mode(),
            shift: self.shift_key_down(),
            now: self.now(),
            window: self.gfx.as_ref().map(|g| &*g.window),
        };
        let edit = &mut self.kb.save_edit;
        crate::play::dialogfield::key(&mut self.ui, &mut self.dialogs, ctx, edit, key, &kc);
        true
    }

    /// The Save As field 0x2C was the focus holder `old` of dialog `ctx` and another element
    /// took it, or its root deactivated (items POP4 / POP6): its 0x2F / 0 — `widgets.md` §4.5.4
    /// item 1: `Deselect`, and no caret.
    pub(crate) fn kb_save_field_focus_lost(&mut self, ctx: u32, old: Option<usize>) {
        if self.kb.save != Some(ctx) {
            return;
        }
        crate::play::dialogfield::focus_lost(&mut self.dialogs, ctx, old, &mut self.kb.save_edit);
    }

    /// A right / middle press on the Save As field (item POP3) — the shared body
    /// ([`crate::play::dialogfield::focus_press`]): the field takes the focus, the caret and
    /// band stay.
    pub(crate) fn kb_text_dialog_focus_press(&mut self, at: (i32, i32)) -> bool {
        let Some(ctx) = self.kb.save else {
            return false;
        };
        crate::play::dialogfield::focus_press(&mut self.dialogs, ctx, at)
    }

    /// The Save As field's mouse caret (`widgets.md` §4.5.4 items 9 / 10 / 12; item OQ1) — the
    /// shared body ([`crate::play::dialogfield::mouse`]).
    pub(crate) fn kb_text_dialog_mouse(
        &mut self,
        at: (i32, i32),
        edge: crate::play::frontend::CaretEdge,
    ) -> bool {
        let Some(ctx) = self.kb.save else {
            return false;
        };
        let (shift, now) = (self.shift_key_down(), self.now());
        crate::play::dialogfield::mouse(
            &mut self.ui,
            &mut self.dialogs,
            ctx,
            &mut self.kb.save_edit,
            at,
            edge,
            (shift, now),
        )
    }

    /// The UI tick's half for the Save As field (§4.5.2 item 6, §4.5.4 item 1):
    /// `Global_Loop` while it holds the focus, its band and caret to `DrawSelf`.
    pub fn kb_text_dialog_tick(&mut self) {
        let Some(ctx) = self.kb.save else {
            return;
        };
        let (now, period) = (self.now(), self.chat.caret_blink_period);
        crate::play::dialogfield::tick(&mut self.dialogs, ctx, &mut self.kb.save_edit, now, period);
    }

    // --- the 0xC keyboard half --------------------------------------------------------------

    /// `UIOption_ActionKeyMap::SetMouseTurningDefaults` (§6.33.11): the `CameraControls` rows
    /// of 0x33 / 0x34 hand `{wheel up / down, metamode 0, activation 2}` to their own
    /// `KeyHitHandler` with the skip flag set — no dialog, activation stored as 3,
    /// `SetBinding(index −1 → 0)` — and print their chat line (type 7) either way.
    pub fn kb_set_mouse_turning_defaults(&mut self) {
        if !self.kb.built {
            return;
        }
        let Some(mouse) = self.kb_device_index(keynames::DEVICE_MOUSE) else {
            return;
        };
        for (map, action, control) in panel::MOUSE_TURNING_KEYS {
            let Some(row) = self
                .kb
                .rows
                .iter()
                .position(|r| r.map == map && r.action == action)
            else {
                continue;
            };
            let spec = ControlSpec(control).with_device(mouse);
            if let Capture::Take(qc) = panel::capture(spec, 0, 2, false, true) {
                self.kb_bind(row, -1, qc, true);
            }
            let line = if action == 0x33 {
                "The key for Camera Zoom In has been changed to the mouse wheel up."
            } else {
                "The key for Camera Zoom Out has been changed to the mouse wheel down."
            };
            self.add_text_to_scroll(line, 7, 0);
        }
    }
}

//! The pre-world screens — character selection (`CharManagement`), creation (`CharGen`), the
//! `Frontend` stage and the `Client` stage machine that swaps it for the world (moved out of
//! `acre.rs` at the 2026-09-10 split, see [`super`]).

use crate::auth;
use crate::chargen;
use crate::charselect::{self, CharacterList};
use crate::display::Device;
use crate::flow::{mode, UiFlow};
use crate::play::app::{
    ac_net_max, apply_presentation, build_app, App, Args, GfxCarry, Overlay, PREWORLD_SIZE,
    WINDOW_TITLE,
};
use crate::play::hud::{
    apply_hide_defaults, dialog_button_down, dialog_button_hover, dialog_button_up, dialog_commit,
    dialog_hit, dialog_root_at, dialog_text_down, punched, UiEnv,
};
use crate::play::net::{send, send_step};
#[cfg(feature = "probes")]
use crate::play::probes::frontend::FrontendProbe;
use crate::{CharacterSet, Session};
use ac_dat::uilayout::PropValue;
use ac_dat::Container;
use ac_types::{DataId, ObjectId};
use ac_ui::cursor::CursorManager;
use ac_ui::draw::{build_draw_list, DrawCtx, Rect, TextProps};
use ac_ui::input::{self, Mouse, Notice};
use ac_ui::panels;
use ac_ui::tree::{ListBoxMessage, UiManager, Widget};
use std::net::{SocketAddr, UdpSocket};
use std::path::Path;
use std::time::Instant;
use winit::application::ApplicationHandler;
use winit::event::{DeviceEvent, DeviceId, ElementState, MouseButton, WindowEvent};
use winit::event_loop::ActiveEventLoop;
use winit::keyboard::{KeyCode, NamedKey, PhysicalKey};
use winit::window::WindowId;

/// STRINGTABLE row `0x10000002` — **`UI_Pregame`, STRING_TABLE `0x23000002`**:
/// the table every pre-world screen's strings resolve against
/// (`ui/frontend.md` §5.2.1, A·R84). §3.4.1's `ID_CHAR_ERROR_<code name>`
/// literals are in it, and so are all seven `ID_CharacterManagement_*` keys —
/// each of which hashes onto a live entry here **and in no other shipped table**,
/// so asking the wrong one fails loudly instead of rendering a wrong sentence.
///
/// The row used to be named for the char-error literals alone, which is how
/// A2.1e came to ask `0x23000001` (enum `0x10000001`, the in-world HUD's table)
/// for the exit dialog's sentence and get nothing: the right table was already
/// resolved three lines away under a name that did not say so.
pub const STRINGTABLE_ROW_PREGAME: u32 = 0x1000_0002;

/// `ui/frontend.md` §5.2: the EXIT button's `MakeConfirmExitDialog` is a **type
/// 1** confirmation carrying this key, and answering it *yes* is
/// `QueueUIMode(EPILOGUE)`. Runtime-hashed in the UI string table, like every
/// other dialog text (`framework.md` §4.2.1's `UICore_Dialog_text`).
pub const CHARACTER_MANAGEMENT_CONFIRM_EXIT: &str = "ID_CharacterManagement_ConfirmExit";

/// §5.2's other key, and the one that gates DELETE: `CloseDeleteCharacterDialog`
/// resolves it and compares the typed text against it **case-insensitively**.
/// **The delete confirmation is not "type the character's name"** — it is
/// "type the word the string table gives you". Same RE gap as its sibling
/// above: §5.2 names the key and no table.
pub const DELETE_CHARACTER_RESPONSE: &str = "ID_CharacterManagement_DeleteCharacterResponse";

/// §5.2.1: the type-5 dialog's own sentence — two fragments around ONE
/// variable slot, which is the character's name.
pub const DELETE_CHARACTER_CONFIRMATION: &str =
    "ID_CharacterManagement_DeleteCharacterConfirmation";

/// §5.2.1: *"Please Wait"*.
pub const CHARACTER_MANAGEMENT_PLEASE_WAIT: &str = "ID_CharacterManagement_PleaseWait";

/// §5.2.0b / §5.2.1 (A·R516): *"Entering World"* — the entering-world dialog's one fixed entry
/// (hash `0x03058D84`, live in `0x23000002` only; one fragment, nothing substituted). The prefix
/// is `ID_Character_`, not `ID_CharacterManagement_`.
pub const CHARACTER_ENTERING_WORLD: &str = "ID_Character_EnteringWorld";

/// §5.2.1's last three `ID_CharacterManagement_*` keys — the SELECTION screen's
/// answer to `CG_VERIFICATION_RESPONSE`, which §6.5 says it routes through
/// `SetErrorMsg` with a string set of its own.
///
/// **They are RESTORE sentences.** Every one of them ends *"…can not be
/// restored"*, which is what says out loud that a `0xF643` reaching this screen
/// rather than the creation screen is the answer to a `0xF7D9` — the screen
/// that sent the restore is the screen that shows the refusal.
///
/// `..._DATABASE_DOWN` is here for fidelity and can never be shown: the handler
/// collapses wire code 6 onto `CORRUPT` and nothing anywhere posts the
/// `DATABASE_DOWN` notice (§6.5, A·R36). `gmCharacterManagementUI::
/// RecvNotice_CharGenVerificationResponse` carries the arm all the same.
pub const CHARACTER_MANAGEMENT_CG_NAME_IN_USE: &str =
    "ID_CharacterManagement_CG_VERIFICATION_RESPONSE_NAME_IN_USE";

pub const CHARACTER_MANAGEMENT_CG_CORRUPT: &str =
    "ID_CharacterManagement_CG_VERIFICATION_RESPONSE_CORRUPT";

#[allow(dead_code)]
pub const CHARACTER_MANAGEMENT_CG_DATABASE_DOWN: &str =
    "ID_CharacterManagement_CG_VERIFICATION_RESPONSE_DATABASE_DOWN";

// -------------------------------------------------------------------------------------
// The pre-world screens — `ui/frontend.md` §3 (the mode machine), §4, §5
// -------------------------------------------------------------------------------------

/// `gmCharacterManagementUI` (§5) — the tree, the list, and the world name.
///
/// The list is built entirely in code from `UIPersistantData::_charSet`; the
/// DAT contributes only the row template, which is the layout's own **second
/// root** (§5.1).
pub struct CharManagement {
    pub mgr: UiManager,
    pub root: usize,
    /// §5.3's row model — the sort, the selection ladder and `UpdateButtons`,
    /// all of it in `acre::charselect` where it can be tested without a DAT.
    pub list: CharacterList,
    /// The ListBox's tree index, and one tree index per built row.
    pub list_el: Option<usize>,
    pub rows: Vec<usize>,
    /// The element id of a row's class-`0x0C` Text child — every row clones the
    /// same template, so there is one id for all of them. `None` until the
    /// first rebuild finds it.
    pub row_text_id: Option<u32>,
    /// `m_errorMessageDialogContext` (`+0xBC`, `ui/frontend.md` §3.4, A·R404, item FW2): the
    /// context of the error box `SetErrorMsg` opened — set once and never cleared by a close,
    /// so one screen instance shows at most one; the destructor closes it.
    pub error_dialog_context: Option<u32>,
    /// `LogOnCharacter` has been called — the screen is waiting for
    /// `RecvNotice_BeginEnterWorld` (§6.3). The entering-world dialog (§5.2.0b, item POP9) is
    /// modal, so no second ENTER can reach `EnterGame` while it is up; this flag is the
    /// world-entry handshake's "the screen asked" gate ([`Frontend::char_management_world_entry`]).
    pub entering: bool,
    /// The display this screen was CONSTRUCTED against (§3.2.1). Not retail
    /// state -- it is here so a live gate can assert resize-THEN-build rather
    /// than only the end state: a screen built at the play size and re-anchored
    /// by a later `Resized` event ends up looking identical, and that one frame
    /// of mis-anchored screen is exactly what §3.2.1 says retail never shows.
    pub built_at: (u32, u32),
    /// What the built rows stand for — the "is this tree already showing this
    /// set" test. A count comparison cannot tell a delete from a rename, and on
    /// an EMPTY account it can never be satisfied at all.
    ///
    /// **It is the whole of what §5.3 makes a row out of, not just the gid.**
    /// A restore changes no gid and no count — it clears one identity's
    /// `secondsGreyedOut` (`net/messages-inbound.md` §3.21.1) — so a gid-only
    /// fingerprint calls the amended set stale-free, `Update` skips the
    /// rebuild, and the row stays red at the end of the list until the next
    /// login. That is the second half of the 2026-09-09 report: even with
    /// the amendment landed, the repaint needs the test to be able to SEE it.
    /// The name is in here for the same reason a rename would be invisible.
    pub built_for: Option<Vec<(ObjectId, String, bool)>>,
    /// The world name `UpdateWorldName` last wrote into `0x1000039B` (item DD1 stage 2).
    pub world_name_shown: Option<String>,
}

/// The read-through source for the selection screen. It holds nothing: the
/// world name comes off the session (§5.4's "read it back from the client
/// singleton") and each row's text off the list model.
pub struct CharManagementBindings<'a> {
    pub screen: &'a CharManagement,
    pub world_name: &'a str,
}

impl ac_ui::binding::Bindings for CharManagementBindings<'_> {
    fn meter(&self, _element_id: u32) -> Option<ac_ui::MeterValue> {
        None
    }

    fn text(&self, element_id: u32) -> Option<String> {
        // §5.4: `UpdateWorldName` fetches Text `0x1000039B` and sets it from
        // `Client::GetInstance()`'s world-name accessor — **not** from the
        // `0xF7E1` payload. `RecvNotice_WorldName` is a byte-identical body, so
        // the notice is a trigger and this is the value.
        (element_id == charselect::element::WORLD_NAME && !self.world_name.is_empty())
            .then(|| self.world_name.to_string())
    }

    fn text_in(&self, scope: ac_ui::Scope, element_id: u32) -> Option<String> {
        if scope.host != charselect::element::CHARACTER_LIST {
            return None;
        }
        if self.screen.row_text_id.is_some_and(|id| id != element_id) {
            return None;
        }
        // §5.3 step 4's `SetText(name)`.
        self.screen
            .list
            .rows
            .get(scope.index)
            .map(|r| r.name.clone())
    }
}

impl CharManagement {
    /// `gmCharacterManagementUI::gmCharacterManagementUI` — build the root
    /// (§5.1) and apply the DAT's own default visibility.
    pub fn build(ui: &UiEnv, display: (u32, u32)) -> Result<CharManagement, String> {
        let mut mgr = UiManager::new();
        // Item FT8: one global-message table (`framework.md` §4.1).
        mgr.share_global_table(&ui.global_table);
        mgr.register_engine_widgets();
        panels::register_game_widgets(&mut mgr);
        let root = mgr
            .create_root_by_did(&ui.set, charselect::LAYOUT, charselect::element::ROOT)
            .map_err(|e| format!("charactermanagement: {e}"))?;
        apply_hide_defaults(&mut mgr, ui.hide_prop);
        // AFTER the root exists, never before: `set_display` is
        // `UIElementManager::RefreshEvent` (`widgets.md` §3.6) and it re-anchors
        // every ROOT it can see. Called on an empty manager it anchors nothing,
        // and the screen then draws at its authored 800x600 in the corner.
        mgr.set_display(display.0 as i32, display.1 as i32);
        let list_el = mgr.get_element(charselect::element::CHARACTER_LIST);
        Ok(CharManagement {
            mgr,
            root,
            list: CharacterList::default(),
            list_el,
            rows: Vec::new(),
            row_text_id: None,
            error_dialog_context: None,
            entering: false,
            built_at: display,
            built_for: None,
            world_name_shown: None,
        })
    }

    /// The first `Widget::Text` in `idx`'s subtree — §5.3 step 4's "its
    /// class-`0x0C` Text child".
    pub fn text_child(&self, idx: usize) -> Option<usize> {
        for &c in &self.mgr.elements[idx].children {
            if self.mgr.elements[c].widget == Widget::Text {
                return Some(c);
            }
            if let Some(h) = self.text_child(c) {
                return Some(h);
            }
        }
        None
    }

    /// `RebuildCharacterList` (§5.3), the tree half: `Flush`, clone one row per
    /// live character, and give each row the four things step 4 gives it — the
    /// computed height, mouse-visibility, the double-click opt-in, and the gid.
    // `remembered` is A2.1e's addition: `m_iidSelectedAvatar`, supplied by the caller.
    pub fn rebuild(&mut self, ui: &UiEnv, set: &CharacterSet, remembered: Option<ObjectId>) {
        let selected_gid = self.list.rebuild(set, remembered);
        // The set as it arrived, beside the rows §5.3 made of it: the live list
        // and the pending-delete list are two different lists (`net/
        // messages-inbound.md` §4) and only the first becomes rows.
        println!(
            "CharacterSet: {} live, {} pending delete, {} allowed (account {:?})",
            set.characters.len(),
            set.deleted.len(),
            self.list.num_allowed,
            set.account.text()
        );
        for r in &self.list.rows {
            println!(
                "  row {:#010x} {:?}{}",
                r.gid.0,
                r.name,
                if r.greyed { "  (pending delete)" } else { "" }
            );
        }
        let Some(list_el) = self.list_el else { return };
        let Some(wp) = ui.wprops else { return };
        let count = self.list.rows.len();
        self.rows = match self.mgr.listbox_set_items(&ui.set, &wp, list_el, count) {
            Ok(r) => r,
            Err(e) => {
                eprintln!("character list: {e}");
                Vec::new()
            }
        };
        // Step 3: `max(listHeight / max(numAllowedCharacters, count),
        // listHeight / 20)` — the LARGER term, so 20 is a CEILING on rows per
        // page, not a floor (A·R78 corrected the sense; the DAT's `max_rows`
        // is a separate 20 and still a ceiling on how many draw).
        let list_h = self.mgr.elements[list_el].rect.h;
        let row_h = charselect::row_height(list_h, self.list.num_allowed, count);
        let mut y = 0;
        for (i, r) in self.rows.clone().into_iter().enumerate() {
            let text = self.text_child(r).unwrap_or(r);
            if self.row_text_id.is_none() {
                self.row_text_id = Some(self.mgr.elements[text].desc.element_id);
            }
            // Step 4: resize the Text to (its own width, the computed row
            // height) and re-lay the rows at that pitch.
            if let Some(h) = row_h.filter(|h| *h > 0) {
                let w = self.mgr.elements[text].rect.w;
                self.mgr.set_box(text, Rect { x: 0, y: 0, w, h });
                let rw = self.mgr.elements[r].rect.w;
                self.mgr.set_box(r, Rect { x: 0, y, w: rw, h });
                y += h;
            }
            // …make it mouse-visible (a Text is mouse-TRANSPARENT by
            // §3.12.5.1's class rule, so without this the click lands on the
            // ListBox behind it)…
            self.mgr.elements[text].mouse_visible_req = true;
            // …and OR its flag word with `0x00800000`, the double-click opt-in
            // of `framework.md` §3.13.3. This is the ONE writer of that bit
            // image-wide, and `EnterGame()` is its one consumer: double-clicking
            // a character enters the world.
            self.mgr.set_dbl_click_opt_in(text, true);
            // §5.3 step 4's `SetText(name)`, written through (item DD1 stage 2).
            if let (Some(tp), Some(row)) = (TextProps::from_master(&ui.mp), self.list.rows.get(i)) {
                self.mgr.set_prop_marked(
                    text,
                    tp.entry,
                    PropValue::String(ac_types::cp1252::encode(&row.name)),
                );
            }
            // Step 4's last clause: a character pending delete draws **red** —
            // colour property `0x19` set to (1, 0, 0, 1). Retail writes it into
            // the `0x1B` collection; this client writes the same property id as
            // a §3.6 probe-1 instance override, which the property chain reads
            // first and which a rebuild replaces wholesale.
            self.mgr.elements[text]
                .instance_props
                .retain(|(n, _)| Some(*n) != ui.text_color_prop);
            if self.list.rows.get(i).is_some_and(|r| r.greyed) {
                if let Some(p) = ui.text_color_prop {
                    let [r0, g0, b0, a0] = charselect::GREYED_ROW_COLOUR;
                    let packed = (((a0 * 255.0) as u32) << 24)
                        | (((r0 * 255.0) as u32) << 16)
                        | (((g0 * 255.0) as u32) << 8)
                        | ((b0 * 255.0) as u32);
                    self.mgr.elements[text]
                        .instance_props
                        .push((p, PropValue::Color(packed)));
                }
            }
        }
        self.apply_buttons();
        if let Some(gid) = selected_gid {
            self.highlight(gid);
        }
        // Recorded in the SET's own order — the rows are re-ordered by §5.3 and would never
        // match. (`update_char_management` no longer compares it: it runs once per arrival and
        // rebuilds every time, item POP8.)
        self.built_for = Some(charselect::char_set_fingerprint(set));
        // Where §3.6's re-anchor put the screen's own controls at this display.
        // The authored layout is 800x600 and the live one is not, so "which
        // pixel is ENTER" is not derivable without running the anchor — and the
        // live gate has to aim a real click at it.
        for (name, id) in [
            ("ENTER", charselect::element::ENTER),
            ("CREATE", charselect::element::CREATE),
            ("DELETE", charselect::element::DELETE),
            ("RESTORE", charselect::element::RESTORE),
            ("CREDITS", charselect::element::CREDITS),
            ("EXIT", charselect::element::EXIT),
            ("list", charselect::element::CHARACTER_LIST),
        ] {
            if let Some(i) = self.mgr.get_element(id) {
                let r = self.mgr.abs_rect(i);
                println!("  {name:8} {id:#010x} at ({},{}) {}x{}", r.x, r.y, r.w, r.h);
            }
        }
    }

    /// The list's message-4 arm (§5.2): clear the previous row's highlight and
    /// set attribute `0x0E` -- `UICore_Button_highlighted` -- on the new one.
    ///
    /// §5.1.1 is what makes that a picture: `UpdateState_` (`widgets.md`
    /// §4.4) computes `highlighted ? 6 : 1`, and the row template's three
    /// strips author states 2/3/6/7. So the selected row enters state **6** and
    /// every other row enters state **1** -- which the strips do NOT author, so
    /// §3.4's unknown-id rule drops them to state 0, whose base `Image` has
    /// DID 0 (`ClearImage`) and wipes the plate.
    ///
    /// It used to enter state `0x0E` (the property id, mistaken for a state).
    /// No strip authors that, so the highlight never drew.
    ///
    /// **Through `UiManager::set_state`, the relaying `SetState` of
    /// `widgets.md` §3.4 — never the raw store.** The row's states are all
    /// `pass_to_children`, and its three strips hold a state of their OWN once
    /// anything has relayed one into them (the rollover look, `f89677e`): a
    /// raw store on the row then changes nothing the strips draw, and the
    /// plate stays in whatever look the last relay left — which is how the
    /// chosen row stopped indicating on 2026-09-10.
    pub fn highlight(&mut self, gid: ObjectId) {
        let want = self.list.rows.iter().position(|r| r.gid == gid);
        // Item WG1 — §5.2's message-4 arm: clear the previous row's highlight and set
        // attribute `0x0E` (`UICore_Button_highlighted`) on the new one; `OnSetAttribute` →
        // `UpdateState_` computes 6 / 1 (+1 under an authored rollover).
        for (i, &r) in self.rows.iter().enumerate() {
            self.mgr.set_highlighted(r, Some(i) == want);
        }
    }

    /// `UpdateButtons` (§5.3): ENTER/DELETE enabled iff a live row is selected,
    /// exactly one of RESTORE and DELETE visible, Create closed at the limit.
    pub fn apply_buttons(&mut self) {
        let b = self.list.buttons();
        for (id, enabled) in [
            (charselect::element::ENTER, b.enter_enabled),
            (charselect::element::DELETE, b.delete_enabled),
            (charselect::element::CREATE, b.create_enabled),
        ] {
            if let Some(i) = self.mgr.get_element(id) {
                // `UIElement_Button::SetState` — `0xD` ghosts (`widgets.md` §4.4.3).
                self.mgr
                    .set_button_state(i, charselect::ButtonStates::state(enabled));
            }
        }
        for (id, shown) in [
            (charselect::element::RESTORE, b.restore_visible),
            (charselect::element::DELETE, b.delete_visible),
        ] {
            if let Some(i) = self.mgr.get_element(id) {
                self.mgr.set_visible(i, shown);
            }
        }
    }

    /// Which row (if any) an element belongs to — a click lands on the row's
    /// Text child, not on the row.
    pub fn row_of(&self, element: usize) -> Option<usize> {
        self.rows
            .iter()
            .position(|&r| r == element || self.mgr.is_descendant(element, r))
    }
}

/// `gmCharGenMainUI` (§6) — the creation shell and its six pages.
///
/// The tree is one root: §6.1's six page slots name their page layouts as
/// bases, so building `chargen_master` builds every page with it. What moves
/// between pages is the master page's STATE and five `SetVisible(false)`s
/// (§6.2), never a rebuild.
///
/// Everything that decides *what* the tree says is `acre::chargen`; this
/// §6.8's value Text in edit (item CG1) — see [`CharGen::attr_edit`].
#[derive(Debug, Clone, PartialEq)]
pub struct AttrEdit {
    pub attr: u32,
    pub element: usize,
    pub draft: String,
    /// The Text's edit members (`widgets.md` §4.5.4, item CG5): the caret, the band the focus
    /// gain's `SelectAll` makes, the blink.
    pub edit: ac_ui::edit::EditState,
}

/// holds the widgets and the generator.
pub struct CharGen {
    pub mgr: UiManager,
    pub root: usize,
    /// §6.6's one shared state, plus which page is up.
    pub shell: chargen::Shell,
    /// The CHAR_GEN record every page indexes into — fetched once, the way
    /// `CharGenState`'s constructor caches the pointer (§6.6).
    pub cg: ac_dat::chargen::CharGenData,
    /// The CLOTHING records the four style setters read, walked into hash order
    /// (`ui/frontend.md` §6.10.3, item CG2) — every style of every (heritage, gender) the
    /// CHAR_GEN record names, loaded once with the record.
    pub clothing: ac_character::chargen::ClothingColourTables,
    /// The read-through source the tree draws from, rebuilt on every repaint.
    pub binds: chargen::PageBindings,
    /// The CRT `rand()` every roll on this screen goes through (§6.6.1.1).
    pub rng: chargen::CrtRandom,
    /// §6.10's page-local mode: which of the two mutually exclusive spinner
    /// groups is showing. Not `CharGenState` — the state has no such field.
    pub clothes_mode: bool,
    /// `gmCGAppearancePage`'s own members (`ui/frontend.md` §6.10.2, item CG2).
    pub appearance: crate::play::appearance::AppearancePage,
    /// The CLOTHING records themselves, for the preview's `BuildObjDesc` (§6.17.2 step 7.3,
    /// item CG3) — the same set [`CharGen::clothing`] was walked from.
    pub records: ac_character::chargen::ClothingRecords,
    /// The DAT set the 3-D preview draws from (item CG3), opened with the creator.
    pub dats: Option<crate::scene::Dats>,
    /// The two `gmCG3DView`s (§6.17): the Appearance page's and the Summary page's.
    pub appearance_view: crate::play::cgview::CgView,
    pub summary_view: crate::play::cgview::CgView,
    /// The previous preview draw's clock — `CreatureMode::Render` advances the sequence by it.
    pub view_clock: Option<f64>,
    /// §6.8's value Text while it holds the focus (item CG1): the attribute id, the Text's
    /// element, the typed text, and "selected all" (the focus gain selects the whole text, so
    /// the first key replaces it). Committed on focus loss.
    pub attr_edit: Option<AttrEdit>,
    /// The display this screen was CONSTRUCTED against (§3.2.1), for the same
    /// reason `CharManagement` carries it: a live gate can then assert
    /// resize-THEN-build rather than only the end state.
    pub built_at: (u32, u32),

    // ---- A2.2c: the create path (§6.4, §6.5, §6.12, §6.13) ----------------
    /// `CharGenState::verificationState` (§6.6, off 0x220). It lives on the
    /// state in retail; it is here because this screen is its only reader and
    /// its only writer, and a copy on the state that nothing else touched
    /// would be a field pretending to be shared.
    ///
    /// **This is the PENDING latch** (§6.4 step 4): `DoFinish` sends only if
    /// it is `UNDEF`, and sets it to `PENDING` in the same breath, so a second
    /// Finish while one is outstanding sends nothing.
    pub verification: u32,
    /// §6.12's "a name was entered" latch — the FIRST of `DoFinish`'s two
    /// refusals, and it is not "the name is empty": a name can be typed and
    /// then trimmed away, and the two refusals answer differently.
    pub name_entered: bool,
    /// §6.5's `m_bAwaitingCharSetForLogin` — **the last step of creation**.
    /// Set when the answer says OK; the next `CharacterSet` to arrive is what
    /// finds the new character BY NAME and enters the world as it.
    pub awaiting_char_set_for_login: bool,
    /// The name field's live text (§6.12). The page commits it to the state on
    /// every edit, so this is the keyboard's buffer and the state is the value.
    pub name_draft: String,
    /// The name field's edit members (`widgets.md` §4.5.4, item CG5): the caret the keys move
    /// and `DrawSelf` draws, the seed's band, the blink.
    pub name_edit: ac_ui::edit::EditState,
    /// `GetCaretBlinkTime() · 0.001` — the blink period (`widgets.md` §4.5.2 item 6).
    pub caret_blink_period: f64,
    /// §6.9's `ListBox` **selection message 4**: the skill whose row is
    /// selected, and so whose name and description the info box
    /// (`0x100003FB` / `0x100003FC`) shows. `None` until a row is clicked —
    /// retail's box is empty until then too.
    pub selected_skill: Option<u32>,
}

impl CharGen {
    /// `gmCharGenMainUI::gmCharGenMainUI` (§6.1): build the root, randomize the
    /// character **before anything is shown**, and `SetProgressState(
    /// ECG_HERTAGE)`.
    pub fn build(
        ui: &UiEnv,
        install: &Path,
        skills: &ac_dat::charsheet::SkillTable,
        display: (u32, u32),
        has_tod: bool,
        slot: i32,
        prior: Option<ac_character::chargen::CharGenState>,
    ) -> Result<CharGen, String> {
        let cg = load_chargen_record(install)?;
        let (clothing, records) = load_clothing_colour_tables(install, &cg);
        // The 3-D preview's DAT set (§6.17, item CG3); without it the Viewports stay empty.
        let dats = crate::scene::Dats::open(install)
            .map_err(|e| println!("chargen view: {e}"))
            .ok();
        let mut mgr = UiManager::new();
        // Item FT8: one global-message table (`framework.md` §4.1).
        mgr.share_global_table(&ui.global_table);
        mgr.register_engine_widgets();
        panels::register_game_widgets(&mut mgr);
        let root = mgr
            .create_root_by_did(&ui.set, chargen::LAYOUT, chargen::element::ROOT)
            .map_err(|e| format!("chargen_master: {e}"))?;
        apply_hide_defaults(&mut mgr, ui.hide_prop);
        // AFTER the root exists — `set_display` is `RefreshEvent` and it
        // re-anchors every ROOT it can see (§3.6); on an empty manager it
        // anchors nothing.
        mgr.set_display(display.0 as i32, display.1 as i32);
        // §4.5.4 (item CG5): the name field's edit members, as its constructor and resolved
        // properties leave them.
        let name_edit = mgr
            .get_element(chargen::summary::NAME)
            .map_or_else(ac_ui::edit::EditState::default, |e| {
                crate::play::textfield::authored_edit_state(&ui.mp, &mgr.elements[e])
            });
        let mut rng = chargen::CrtRandom::from_clock();
        let shell = {
            let tables = ac_character::chargen::CharGenTables {
                chargen: &cg,
                skills,
                clothing: Some(&clothing),
            };
            chargen::Shell::new(&tables, &mut rng, has_tod, slot, prior)
        };
        let mut s = CharGen {
            mgr,
            root,
            shell,
            cg,
            clothing,
            records,
            dats,
            appearance_view: Default::default(),
            summary_view: Default::default(),
            view_clock: None,
            binds: chargen::PageBindings::new(),
            rng,
            clothes_mode: false,
            appearance: Default::default(),
            attr_edit: None,
            built_at: display,
            verification: ac_proto::chargen::verification::UNDEF,
            name_entered: false,
            awaiting_char_set_for_login: false,
            name_draft: String::new(),
            name_edit,
            caret_blink_period: f64::from(crate::play::win32::caret_blink_time_ms()) * 0.001,
            selected_skill: None,
        };
        s.repaint(ui, skills);
        Ok(s)
    }

    /// `SetProgressState` + the page's own `Update()` (§6.2): drive the tree to
    /// the page that is up, then rebuild every string it draws.
    pub fn repaint(&mut self, ui: &UiEnv, skills: &ac_dat::charsheet::SkillTable) {
        let view = self.shell.view();
        if let Some(m) = self.mgr.get_element(chargen::element::MASTER_PAGE) {
            self.mgr.set_state(m, view.master_state);
        }
        for p in chargen::PAGES {
            if let Some(i) = self.mgr.get_element(p.slot) {
                self.mgr.set_visible(i, p.slot == view.shown_slot);
            }
        }
        for (tab, visible, state) in view.tabs {
            if let Some(i) = self.mgr.get_element(tab) {
                // §6.16's immediate toggle wins over the override's own answer
                // while it stands: a heritage click moves these before the next
                // `SetProgressState` works the override out.
                let vis = if chargen::OLTHOI_HIDDEN_TABS.contains(&tab) {
                    self.shell.middle_tabs_visible
                } else {
                    visible
                };
                self.mgr.set_visible(i, vis);
                self.mgr.set_state(i, state);
            }
        }
        // §6.2: *next* on every page but Summary, *finish* only on Summary.
        for (id, shown) in [
            (chargen::element::NEXT, view.next_visible),
            (chargen::element::FINISH, view.finish_visible),
        ] {
            if let Some(i) = self.mgr.get_element(id) {
                self.mgr.set_visible(i, shown);
            }
        }
        self.rebuild_bindings(ui, skills);
    }

    /// A string out of the creation vocabulary (table `0x23000002`).
    pub fn text(ui: &UiEnv, key: &str) -> String {
        ui.strings
            .get_named(chargen::heritage::STRINGS, key)
            .map(|e| e.render(|_| None).replace("\\n", "\n"))
            .unwrap_or_default()
    }

    /// Every page's `Update()`, as the text the tree reads back.
    pub fn rebuild_bindings(&mut self, ui: &UiEnv, skills: &ac_dat::charsheet::SkillTable) {
        let mut b = chargen::PageBindings::new();
        let state = &self.shell.state;
        match self.shell.page {
            chargen::progress::HERITAGE => {
                let v = chargen::heritage_view(state);
                for (e, s) in &v.buttons {
                    if let Some(i) = self.mgr.get_element(*e) {
                        self.mgr.set_state(i, *s);
                    }
                }
                if let (Some(i), Some(s)) = (
                    self.mgr.get_element(chargen::heritage::BACKDROP),
                    v.backdrop_state,
                ) {
                    self.mgr.set_state(i, s);
                }
                // §6.7.1: FIVE fragments, in `Update`'s own order — the
                // starting-skills header and body (both heritage-independent),
                // the bonus header, this heritage's bonus line, a newline, and
                // the description. A2.2b drew the description alone because the
                // other four keys were not named; A·R84 names them.
                if let Some(keys) = chargen::heritage::description_fragments(state.heritage_group) {
                    let rendered: [String; 6] = std::array::from_fn(|i| {
                        if keys[i].is_empty() {
                            String::new()
                        } else {
                            Self::text(ui, &keys[i])
                        }
                    });
                    // §6.7.2: the fragments are appended with two DIFFERENT
                    // `UICore_Text_font_colors` indices — 1 on the two headers,
                    // 0 on the three body fragments — and `0x100003C4` authors
                    // white at 0 and GREEN at 1. Bound as runs carrying the
                    // INDEX, never a colour: nothing in this client names
                    // green, and if the element's array changes the page
                    // follows it.
                    b.set_spans(
                        chargen::heritage::DESCRIPTION,
                        chargen::heritage::fragment_spans(&rendered),
                    );
                }
            }
            chargen::progress::PROFESSION => {
                // §6.8: "After every repaint the page re-runs
                // `FitTemplateToCharacter` so the profession highlight follows
                // the sliders." It is a WRITE to `template_`, so it has to run
                // before the view is taken, not after it.
                {
                    let tables = ac_character::chargen::CharGenTables {
                        chargen: &self.cg,
                        skills,
                        clothing: Some(&self.clothing),
                    };
                    self.shell.state.fit_template_to_character(&tables);
                }
                let state = &self.shell.state;
                let v = chargen::profession_view(state);
                for (e, s) in &v.buttons {
                    if let Some(i) = self.mgr.get_element(*e) {
                        self.mgr.set_state(i, *s);
                    }
                }
                if let (Some(i), Some(s)) = (
                    self.mgr.get_element(chargen::profession::HOST),
                    v.host_state,
                ) {
                    self.mgr.set_state(i, s);
                }
                if let Some(k) = v.description_key {
                    b.set(chargen::profession::DESCRIPTION, Self::text(ui, k));
                }
                // §6.8.2: `0x100003E2`..`E5` are LABEL HOSTS whose own
                // `UICore_Text_entry` draws the caption out of the DAT; the
                // NUMBER goes in a Text child of each. Binding the host as the
                // value Text — which is what this did — overwrites the caption
                // with the number and draws no labels at all, and that is
                // exactly the retail-vs-ours difference in the reported frames.
                // Health, Stamina and Mana share ONE child id, so each value is
                // bound under its host's own scope.
                b.set_in(
                    chargen::profession::CREDITS,
                    0,
                    chargen::profession::CREDITS_VALUE,
                    v.credits.to_string(),
                );
                for (host, value) in [
                    (chargen::profession::HEALTH, v.health),
                    (chargen::profession::STAMINA, v.stamina),
                    (chargen::profession::MANA, v.mana),
                ] {
                    b.set_in(host, 0, chargen::profession::VITAL_VALUE, value.to_string());
                }
                // Each row's value Text and padlock/Scrollbar state. The four
                // children share one id across all six rows, so the value is
                // written into the row's own subtree.
                for (row, id, value, locked) in &v.rows {
                    let Some(r) = self.mgr.get_element(*row) else {
                        continue;
                    };
                    // §6.8 (item CG1): while the value Text is being edited it shows the typed
                    // text, and the bar tracks it without committing (messages 0x12 / 0x44).
                    let editing = self.attr_edit.as_ref().filter(|e| e.attr == *id);
                    let shown = editing.map_or_else(|| value.to_string(), |e| e.draft.clone());
                    let bar_value =
                        editing.map_or(*value, |e| chargen::profession::parse_value(&e.draft));
                    if let Some(t) = self.mgr.find_in_subtree(r, chargen::profession::ROW_VALUE) {
                        chargen::set_text_literal(&mut self.mgr, t, ui.text_entry, &shown);
                    }
                    // §6.8.1: the name is a HARD-CODED ASCII literal in the
                    // image — `GetAttributeName` copies one of six out of a
                    // packed `.rdata` blob and makes no calls at all: no hash,
                    // no `StringInfo`, no string table. Nothing in the DAT
                    // carries these labels, and they are the one part of this
                    // screen retail never localized. A2.2b left the six rows
                    // unlabelled and filed the gap; A·R84's answer is to type
                    // them, so they are typed.
                    if let (Some(n), Some(label)) = (
                        self.mgr.find_in_subtree(r, chargen::profession::ROW_NAME),
                        chargen::profession::attribute_name(*id),
                    ) {
                        chargen::set_text_literal(&mut self.mgr, n, ui.text_entry, label);
                    }
                    let s = if *locked {
                        chargen::profession::STATE_LOCKED
                    } else {
                        chargen::profession::STATE_UNLOCKED
                    };
                    for child in [
                        chargen::profession::ROW_PADLOCK,
                        chargen::profession::ROW_SCROLLBAR,
                    ] {
                        if let Some(c) = self.mgr.find_in_subtree(r, child) {
                            self.mgr.set_state(c, s);
                        }
                    }
                    // **The bar has to SHOW the value.** §6.8 gives the mapping
                    // in the edit direction — a typed value writes the bar's
                    // `0x85` as `clamp(value x 0.01, 0.1, 1.0)` — and a repaint
                    // is the same mapping used the other way round. Without it
                    // every row drew its thumb at the far left whatever the
                    // attribute said, which is the first half of the roadmap
                    // row's *"the Scrollbar thumb does not track its value"*;
                    // §6.8.3's fill is the second half and is geometry.
                    //
                    // It goes through `scroll_commit`, the one path every
                    // gesture takes, so the thumb and §6.8.3's child-4 fill are
                    // laid by the same call that a drag uses and cannot
                    // disagree with it.
                    if let (Some(bar), Some(sp)) = (
                        self.mgr
                            .find_in_subtree(r, chargen::profession::ROW_SCROLLBAR),
                        ui.wprops.map(|w| w.scroll),
                    ) {
                        let p = chargen::profession::scrollbar_position(bar_value);
                        ac_ui::input::scroll_commit(&mut self.mgr, bar, &sp, p);
                    }
                }
            }
            chargen::progress::SKILLS => {
                let lines = {
                    let tables = ac_character::chargen::CharGenTables {
                        chargen: &self.cg,
                        skills,
                        clothing: Some(&self.clothing),
                    };
                    chargen::skill_lines(state, &tables)
                };
                if let (Some(list), Some(wp)) =
                    (self.mgr.get_element(chargen::skills::LIST), ui.wprops)
                {
                    let t: Vec<usize> = lines.iter().map(|l| l.template()).collect();
                    match self.mgr.listbox_set_items_from(&ui.set, &wp, list, &t) {
                        Ok(rows) => {
                            // §6.9.1 part 4 STEP 0 (A·R104): the PAGE seeds
                            // every SKILL row with state 1 as it adds it, and
                            // the four section headers with nothing. It is
                            // first because retail seeds at add time and
                            // selects afterwards — seeding last would paint
                            // over the selected row's state 6.
                            chargen::seed_skill_row_states(&mut self.mgr, &rows, &lines);
                            // §6.9 (A·R376): each header's Text takes its
                            // tooltip by the label key's `_Tooltip` twin, out
                            // of the same table as the label.
                            for (i, &r) in rows.iter().enumerate() {
                                if let Some(chargen::SkillLine::Header(c)) = lines.get(i) {
                                    if let Some(t) =
                                        self.mgr.find_in_subtree(r, chargen::skills::HEADER_TEXT)
                                    {
                                        let tip = Self::text(ui, &c.tooltip_key());
                                        self.mgr.elements[t].set_tooltip(Some(tip));
                                    }
                                }
                            }
                            // §6.9: a row carries its skill id in element
                            // attribute 0x1000000A — the same instance-id
                            // mechanism the selection screen's rows use.
                            for (i, &r) in rows.iter().enumerate() {
                                if let Some(chargen::SkillLine::Skill(s)) = lines.get(i) {
                                    // An input attribute: it paints nothing.
                                    self.mgr.set_prop_quiet(
                                        r,
                                        chargen::skills::ROW_SKILL_ATTRIBUTE,
                                        PropValue::Integer(s.skill),
                                    );
                                    self.mgr.elements[r].mouse_visible_req = true;
                                }
                            }
                            // §6.9.1 part 4: the SELECTED row's ink. Nothing
                            // here writes a colour — the ListBox pushes the
                            // 1/6 states onto the leaving and entering rows,
                            // the row's three EMPTY `pass_to_children` states
                            // relay them, and the four Texts' base
                            // `0x100002FE` supplies 0xFFA3A3A3 / 0xFFFFFFFF.
                            //
                            // **Before the arrows below, deliberately.** The
                            // relay hands state 6 to every child, and the two
                            // arrow Buttons have no state 6, so §3.4 forces
                            // them to 0 — where retail keeps drawing their old
                            // art (the MediaMachine is not reset by a state
                            // with no media) and this client would draw none.
                            // Re-pushing the affordability state after the
                            // relay gives retail's pixels; `client/BACKLOG.md`
                            // carries the media law itself.
                            let selected = self.selected_skill.and_then(|id| {
                                rows.iter().zip(lines.iter()).find_map(|(&r, l)| match l {
                                    chargen::SkillLine::Skill(s) if s.skill == id => Some(r),
                                    _ => None,
                                })
                            });
                            self.mgr.listbox_select(&wp, list, selected);
                            for (i, &r) in rows.iter().enumerate() {
                                let Some(chargen::SkillLine::Skill(s)) = lines.get(i) else {
                                    continue;
                                };
                                // §6.9.1: the two Buttons' states are read off
                                // the affordability compare, NOT from the
                                // template's default — which is `0x1000001A`,
                                // the unavailable one, so a client that leaves
                                // them alone draws every row as if nothing
                                // could be raised.
                                if let Some((up, down)) = s.button_states() {
                                    for (child, st) in [
                                        (chargen::skills::ROW_RAISE, up),
                                        (chargen::skills::ROW_LOWER, down),
                                    ] {
                                        if let Some(c) = self.mgr.find_in_subtree(r, child) {
                                            self.mgr.set_state(c, st);
                                        }
                                    }
                                }
                            }
                        }
                        Err(e) => eprintln!("skills list: {e}"),
                    }
                }
                b.bind_skills(&lines, |k| Self::text(ui, k));
                // §6.8.2's other label host: `0x100003F9` draws the caption
                // *"Available Skill Credits"* out of the DAT and the NUMBER
                // goes in its `0x100002F3` child. Ours showed the caption with
                // no number because nothing was bound at all.
                b.set_in(
                    chargen::skills::CREDITS_HOST,
                    0,
                    chargen::skills::CREDITS,
                    state.remaining_skill_credits.to_string(),
                );
                // §6.9.2's selection message 4: `ShowSkillsText` rebuilds BOTH
                // Texts from scratch — the title is the name plus the SCORE in
                // `" (%d)\n"`, and the body is the description, a newline, one
                // bonus line or none, the formula and a closing newline.
                // Binding the name and the description alone (which is what
                // this did) is missing the score in the title and steps 2–5 of
                // the body.
                //
                // **The miss path clears BOTH**, title first: a row that is
                // null, carries no `0x1000000A` or is not in the page's hash
                // leaves nothing behind, and there is no "keep the last
                // selection" behaviour. Here that is simply binding nothing —
                // an unbound Text draws its own (absent) authored entry.
                if let Some(sel) = self.selected_skill.and_then(|id| {
                    lines.iter().find_map(|l| match l {
                        chargen::SkillLine::Skill(r) if r.skill == id => Some(r),
                        _ => None,
                    })
                }) {
                    // §6.9.2: the title's `" (%d)"` takes the SAME
                    // `GetSkillScore` the row's `0x10000302` does — two of the
                    // four consumers §6.9.1.1's closed census names, so they
                    // cannot disagree. It is an int and never absent: §6.9.1.1's
                    // three failure tails all return 0, `z == 0` included.
                    b.set(
                        chargen::skills::INFO_TITLE,
                        chargen::skills::info_title(&sel.name, sel.score),
                    );
                    b.set(
                        chargen::skills::INFO_BODY,
                        chargen::skills::info_body(&sel.description, sel.class, &sel.formula),
                    );
                }
            }
            chargen::progress::TOWN => {
                for (e, _, a) in chargen::town::BUTTONS {
                    if let Some(i) = self.mgr.get_element(e) {
                        self.mgr.set_state(
                            i,
                            if a == state.start_area {
                                chargen::town::STATE_SELECTED
                            } else {
                                chargen::town::STATE_ENABLED
                            },
                        );
                    }
                }
                if let Some(s) = chargen::town::page_state(state.start_area) {
                    for id in [chargen::PAGES[4].slot, chargen::town::HEADING] {
                        if let Some(i) = self.mgr.get_element(id) {
                            self.mgr.set_state(i, s);
                        }
                    }
                }
                // §6.11 (A·R84): **the Text is two strings, not one.**
                // `SetTownString` renders the description and the how-to, then
                // appends the how-to onto the description with a blank line
                // between — so it cannot be one `StringInfo` reference and has
                // to be composed and set as a literal.
                if let Some(k) = chargen::town::description_key(state.start_area) {
                    // The id is not unique in the page (§6.11): resolve the
                    // description as the one that is NOT inside a Button.
                    if let Some(i) = self.town_description() {
                        let text = chargen::town::town_text(
                            &Self::text(ui, k),
                            &Self::text(ui, chargen::town::HOW_TO),
                        );
                        chargen::set_text_literal(&mut self.mgr, i, ui.text_entry, &text);
                    }
                }
            }
            chargen::progress::SUMMARY => {
                let rows = {
                    let tables = ac_character::chargen::CharGenTables {
                        chargen: &self.cg,
                        skills,
                        clothing: Some(&self.clothing),
                    };
                    chargen::summary_rows(
                        state,
                        &tables,
                        &chargen::template_display_name(
                            &self.cg,
                            state.heritage_group,
                            state.template,
                        ),
                        &chargen::gender_name(&self.cg, state.heritage_group, state.gender),
                        &chargen::heritage_name(&self.cg, state.heritage_group),
                        &chargen::start_area_name(&self.cg, state.start_area),
                    )
                };
                if let (Some(list), Some(wp)) =
                    (self.mgr.get_element(chargen::summary::LIST), ui.wprops)
                {
                    let t: Vec<usize> = rows
                        .iter()
                        .map(|r| match r {
                            chargen::summary::Row::Line(_) => chargen::summary::TEMPLATE_LINE,
                            chargen::summary::Row::Header(_) => chargen::summary::TEMPLATE_HEADER,
                            chargen::summary::Row::Pair(..) => chargen::summary::TEMPLATE_PAIR,
                        })
                        .collect();
                    if let Err(e) = self.mgr.listbox_set_items_from(&ui.set, &wp, list, &t) {
                        eprintln!("summary list: {e}");
                    }
                }
                b.bind_summary(&rows);
                // §6.12.2: `Update` seeds the field from the literal key
                // `ID_CharGen_NamePrompt` — table `0x23000002`, stored escaped
                // as `\[ Name \]` because `[` and `]` are `stringmeta.md`
                // markers — **only while the "a name was entered" latch is
                // clear**, and then `SelectAll`s it. Once anything is typed the
                // latch is set and `Update` never touches the text again.
                //
                // The layout authors NO text on `0x10000402` in either DAT set,
                // so a field that starts empty is missing this step and not a
                // DAT string; that is what ours did.
                //
                // …and step 5, which this client skipped: `Update` then
                // `SelectAll`s the field, **so the first keystroke replaces
                // the whole seed rather than appending to it**. Retail draws
                // `[ Name ]` with the band over it; ours drew it plain, and a
                // player who typed got `[ Name ]Tamsin`.
                //
                // `widgets.md` §4.5.2's band is an INVERSION, not a colour, and
                // the gate is the SELECTABLE bit — which `0x10000402` inherits
                // only through its base `0x2100004C`/`0x100002E5`, so this asks
                // the resolved chain and not the instance.
                let (seed, select) = chargen::summary::name_field(
                    self.name_entered,
                    &state.name,
                    &Self::text(ui, chargen::summary::NAME_PROMPT_KEY),
                );
                if let Some(f) = self.mgr.get_element(chargen::summary::NAME) {
                    // Step 1: the field takes the focus on every `Update` (item CG5 — ours never
                    // gave it, so no caret could draw).
                    if self.attr_edit.is_none() {
                        self.mgr.set_focus(Some(f));
                    }
                    if select {
                        // Step 4's `SetStringInfo` is the APPEND path: the caret is untouched
                        // (`widgets.md` §4.5.4 item 5 step 4). Step 5's `SelectAll`.
                        self.name_draft = seed.clone();
                        self.name_edit.select_all(seed.chars().count());
                    }
                    let caret = self.mgr.elements[f].caret;
                    self.mgr.set_text_look(f, self.name_edit.selection(), caret);
                }
                b.set(chargen::summary::NAME, seed);
                // §6.12.2's how-to paragraph `0x10000404`, which is THREE
                // `0x23000002` strings concatenated in code — the fixed
                // opening, one of 22 heritage x sex example-name paragraphs,
                // and the fixed closing. Unlike the name seed there is **no
                // latch**: `Update` opens with `IsVisible` and rewrites this
                // unconditionally on every visible update.
                //
                // Ours drew an empty box because no spec named the keys until
                // A·R93; binding one StringInfo would still have been two
                // thirds short.
                b.set(
                    chargen::summary::HOWTO,
                    chargen::summary::howto_text(state.heritage_group, state.gender, |k| {
                        ui.strings
                            .get_named(chargen::heritage::STRINGS, k)
                            .map(|e| e.render(|_| None))
                    }),
                );
            }
            // §6.10.2 (a) (item CG2): the three labels `Update` wrote, font 0 / colour index 1
            // (§6.7.1's `SetStringInfoWithFont(si, 0, 1)`). The 3-D Viewport is drawn by
            // `Frontend::chargen_view_hole` (items CG3, DV2).
            chargen::progress::APPEARANCE => {
                for (part, text) in &self.appearance.labels {
                    b.set_spans(
                        chargen::appearance::PARTS[*part as usize - 1].element,
                        vec![ac_ui::binding::TextSpan::new(text, 1)],
                    );
                }
            }
            _ => {}
        }
        // Every page's `Update()` writes its texts into the tree (item DD1 stage 2); what
        // the last one wrote and this one does not is taken back to the authored text.
        if let Some(tp) = TextProps::from_master(&ui.mp) {
            b.write_into(&self.binds, &mut self.mgr, tp.entry);
        }
        self.binds = b;
    }

    /// §6.11's description Text — the one occurrence of `0x10000409` that is
    /// not a town Button's own label.
    pub fn town_description(&self) -> Option<usize> {
        let slot = self.mgr.get_element(chargen::PAGES[4].slot)?;
        let buttons: Vec<usize> = chargen::town::BUTTONS
            .iter()
            .filter_map(|(e, _, _)| self.mgr.get_element(*e))
            .collect();
        fn walk(mgr: &UiManager, i: usize, id: u32, out: &mut Vec<usize>) {
            if mgr.elements[i].desc.element_id == id {
                out.push(i);
            }
            for &c in &mgr.elements[i].children {
                walk(mgr, c, id, out);
            }
        }
        let mut hits = Vec::new();
        walk(&self.mgr, slot, chargen::town::DESCRIPTION, &mut hits);
        hits.into_iter()
            .find(|&h| !buttons.iter().any(|&b| self.mgr.is_descendant(h, b)))
    }

    /// §6.13 step 3's `classID`, resolved **through the WCLASSID map** rather
    /// than baked in: `wclassid::row` names the enum row for this heritage and
    /// admin flag, and the map answers it.
    ///
    /// If the map is missing the row, `retail_id` says what retail's map
    /// answers and the console says the lookup failed — because a `classID` of
    /// 0 would be sent and rejected, and a silent zero is the worst of the
    /// three outcomes.
    pub fn class_id(&self, ui: &UiEnv) -> u32 {
        let heritage = self.shell.state.heritage_group;
        let admin = self.shell.state.create_as_admin;
        let row = ac_proto::chargen::wclassid::row(heritage, admin);
        match ui.wclassid.get(&row) {
            Some(id) => *id,
            None => {
                let fallback = ac_proto::chargen::wclassid::retail_id(heritage, admin);
                println!(
                    "CharGen: WCLASSID row {row:#010x} is not in the map; using retail's \
                     {fallback:#06x} (§6.13 step 3)"
                );
                fallback
            }
        }
    }

    /// `gmCharGenMainUI::DoFinish` (§6.4), up to but not including the send.
    ///
    /// Its four steps in order: trim the name and write it back; refuse in two
    /// cases with a dialog rather than a send; warn on unspent credits; and
    /// **only if the verification state is UNDEF**, latch PENDING and build the
    /// payload. The latch is what makes a second Finish a no-op.
    ///
    /// `warn_credits` is `DoFinish`'s own argument — the caller says whether
    /// this is the first press (warn) or the confirmation of one (do not).
    pub fn do_finish(
        &mut self,
        ui: &UiEnv,
        skills: &ac_dat::charsheet::SkillTable,
        warn_credits: bool,
    ) -> Result<ac_proto::chargen::CharGenResult, FinishRefusal> {
        // Step 1: trim `[`, `]` and space from BOTH ends and write it back.
        let trimmed = ac_character::chargen::trim_name(&self.shell.state.name);
        self.shell.state.name = trimmed.clone();
        self.name_draft = trimmed.clone();
        // Step 2: the two refusals, each a dialog rather than a send.
        if ac_character::chargen::name_is_refused(self.name_entered, &trimmed) {
            return Err(FinishRefusal::NoName);
        }
        // Step 3: unspent credits, if the caller asked to warn — `ui/frontend.md` §6.18.1
        // (A·R337, item CG3): `DoFinish` tests `remainingAtrbCredits > 0` and NOTHING else;
        // unspent skill credits create silently.
        if warn_credits && self.shell.state.remaining_atrb_credits > 0 {
            return Err(FinishRefusal::UnspentCredits {
                attributes: self.shell.state.remaining_atrb_credits,
                skills: self.shell.state.remaining_skill_credits,
            });
        }
        // Step 4: the latch, THEN the payload.
        if self.verification != ac_proto::chargen::verification::UNDEF {
            return Err(FinishRefusal::AlreadyPending);
        }
        self.verification = ac_proto::chargen::verification::PENDING;
        let class_id = self.class_id(ui);
        let tables = ac_character::chargen::CharGenTables {
            chargen: &self.cg,
            skills,
            clothing: Some(&self.clothing),
        };
        Ok(ac_character::chargen::get_char_gen_result(
            &self.shell.state,
            &tables,
            class_id,
        ))
    }

    /// The skill id a clicked element's row carries (§6.9's `0x1000000A`).
    pub fn skill_of(&self, element: usize) -> Option<u32> {
        let list = self.mgr.get_element(chargen::skills::LIST)?;
        for &r in self.mgr.list_items(list) {
            if r == element || self.mgr.is_descendant(element, r) {
                return match self.mgr.elements[r].inq_property(chargen::skills::ROW_SKILL_ATTRIBUTE)
                {
                    Some(PropValue::Integer(w)) => Some(*w),
                    _ => None,
                };
            }
        }
        None
    }

    /// Which of §6.10's nine spinner rows an arrow click landed inside — the
    /// two arrows are shared by every row, so the row IS the answer.
    pub fn part_of(&self, element: usize) -> Option<u32> {
        chargen::appearance::PARTS.iter().find_map(|p| {
            let i = self.mgr.get_element(p.element)?;
            (i == element || self.mgr.is_descendant(element, i)).then_some(p.id)
        })
    }
}

/// One keystroke as a text field sees it.
///
/// This is the seam `--probe-frontend` substitutes for the OS keyboard, and it
/// is deliberately as thin as `synth_click`'s: the translation from winit's
/// `KeyEvent` is the only thing a scripted key skips, and everything from
/// [`Frontend::type_into_field`] inward — §6.12's 32-character refusal, the
/// name latch, §5.2's typed-word comparison — is the production path.
/// Which mouse edge the creator's caret law runs on (item PS1).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CaretEdge {
    Down,
    Move,
    Up,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FieldKey {
    Char(char),
    Backspace,
    Enter,
    Escape,
}

impl FieldKey {
    pub fn from_event(event: &winit::event::KeyEvent) -> Option<FieldKey> {
        match &event.logical_key {
            winit::keyboard::Key::Named(NamedKey::Backspace) => Some(FieldKey::Backspace),
            winit::keyboard::Key::Named(NamedKey::Enter) => Some(FieldKey::Enter),
            winit::keyboard::Key::Named(NamedKey::Escape) => Some(FieldKey::Escape),
            _ => event
                .text
                .as_ref()
                .and_then(|t| t.chars().find(|c| !c.is_control()))
                .map(FieldKey::Char),
        }
    }
}

/// Why `DoFinish` did not send (§6.4). Every one of these is a **dialog**
/// rather than a send, which is the shape of that step: the screen refuses
/// locally and stays where it is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FinishRefusal {
    /// Step 2 — the summary page never had a name entered, or the trimmed name
    /// is one character. `ID_CharGen_NoNameWarning`.
    NoName,
    /// Step 3 — `MakeCreditWarningDialog`. The player may confirm, which is
    /// why `DoFinish` takes a "warn" argument at all.
    UnspentCredits { attributes: i32, skills: i32 },
    /// Step 4's latch — a create is already outstanding. Not a dialog in
    /// retail: the send is simply skipped.
    AlreadyPending,
}

/// Every CLOTHING record the CHAR_GEN record's clothing styles name, walked into
/// `StoreColorInformation`'s order (`ui/frontend.md` §6.10.3, item CG2). A record that will not
/// load is simply absent, which the setter reads as count 0 — the spec's own arm.
pub fn load_clothing_colour_tables(
    install: &Path,
    cg: &ac_dat::chargen::CharGenData,
) -> (
    ac_character::chargen::ClothingColourTables,
    ac_character::chargen::ClothingRecords,
) {
    let mut out = ac_character::chargen::ClothingColourTables::new();
    let mut records = ac_character::chargen::ClothingRecords::new();
    let Ok(mut portal) = Container::open(&install.join("client_portal.dat")) else {
        return (out, records);
    };
    let dids: std::collections::BTreeSet<u32> = cg
        .heritages
        .entries
        .iter()
        .flat_map(|(_, h)| h.genders.entries.iter())
        .flat_map(|(_, sex)| {
            sex.headgear
                .iter()
                .chain(&sex.shirts)
                .chain(&sex.pants)
                .chain(&sex.footwear)
                .map(|st| st.clothing_table.0)
                .collect::<Vec<u32>>()
        })
        .collect();
    for did in dids {
        let Ok(Some(e)) = portal.lookup(DataId(did)) else {
            continue;
        };
        let Ok(bytes) = portal.read(&e) else { continue };
        if let Ok(t) = ac_dat::clothing::ClothingTable::parse(&bytes, DataId(did)) {
            out.insert(did, ac_character::chargen::clothing_candidates(&t));
            records.insert(did, t);
        }
    }
    (out, records)
}

/// The CHAR_GEN record, fetched once by its DID the way `CharGenState`'s
/// constructor fetches it by UNIQUEDB enum `0x0E` (§6.6).
pub fn load_chargen_record(install: &Path) -> Result<ac_dat::chargen::CharGenData, String> {
    let mut portal = Container::open(&install.join("client_portal.dat"))
        .map_err(|e| format!("client_portal.dat: {e}"))?;
    let e = portal
        .lookup(DataId(ac_dat::chargen::CHAR_GEN_DID))
        .map_err(|e| e.to_string())?
        .ok_or("CHAR_GEN is not in the portal")?;
    let bytes = portal.read(&e).map_err(|e| e.to_string())?;
    ac_dat::chargen::CharGenData::parse(&bytes).map_err(|e| format!("CHAR_GEN: {e}"))
}

/// The pre-world stage: `UIFlow` and whatever screen it currently has up.
///
/// It owns the same window and device the world will draw into (`GfxCarry`) and
/// the same `UiEnv` — §3.2 destroys the outgoing *screen*, not the device or
/// the DAT.
/// One activatable ROOT of the pre-world stage's manager (`framework.md` §3.14.1, item POP6):
/// the screen's root — whichever of the selection screen, the creator, the data-patch or the
/// disconnected screen is built (one at a time, §3.2) — and each open dialog root, named by
/// its `DialogFactory` context (all six of `0x2100003C` author `activatable` /
/// `activate_on_show`, §3.14.1.1 item 5).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PreworldRoot {
    Screen,
    Dialog(u32),
}

pub struct Frontend {
    pub args: Args,
    pub socket: UdpSocket,
    pub session: Session,
    /// `physics/frame.md` §3.4's ONE process clock (`crate::clock`): latched
    /// every frame, fed every TimeSync from the connect on, and handed to the
    /// world's `App` at entry — the clock does not restart with the world.
    pub clock: crate::clock::ProcessClock,
    /// Item EXT1: carried from the boot to the world's `App`; seam 1 fires pre-world too.
    pub ext: Box<dyn crate::ext::Extensions>,
    pub tables: ac_character::Tables,
    pub spell_table: ac_magic::SpellBook,
    pub ui: UiEnv,
    pub flow: UiFlow,
    /// `Device` (`ui/frontend.md` §3.2.1). **This half holds the override
    /// FORCED** -- `gmClient::Init`'s first call armed it before a window
    /// existed, and it stays armed until `gmGamePlayUI`'s constructor releases
    /// it. Nothing on this side resizes anything: the two writers are the
    /// gameplay screen's constructor and destructor, and both live in
    /// [`Client`].
    pub device: Device,
    pub screen: Option<CharManagement>,
    /// `gmCharGenMainUI` (§6) when CHARGEN is the mode. At most one of this
    /// and [`Frontend::screen`] is `Some`: §3.2 destroys the outgoing screen,
    /// so the swap clears both and builds one.
    pub chargen: Option<CharGen>,
    /// **Item PS1** — `CPlayerSystem`'s `ClientCharGenState` (`ui/frontend.md` §6.6:
    /// `CPlayerSystem::GetCharGenState` hands every page the ONE object): lent to the creator
    /// while it is up ([`CharGen::shell`]) and kept here otherwise, so the selection screen's
    /// `SelectCharacter` writes its `slot` (§5.3) and a refused create's −1 (§6.5) stays.
    /// [DERIVED — the state is constructed at the creator's first open (it needs the CHAR_GEN
    /// record this client loads there), not at `CPlayerSystem`'s; until then `SetSlot`'s value
    /// is computed at that open from `m_iidSelectedAvatar`, the same index.]
    pub chargen_state: Option<ac_character::chargen::CharGenState>,
    /// Item LS1 — `gmIntroUI` (`frontend.md` §3.7), while INTRO is the mode.
    pub intro: Option<crate::play::intro::Intro>,
    /// `gmCreditsUI` (item CE1, `ui/frontend.md` §3.8) while CREDITS is the mode.
    pub credits: Option<crate::play::credits::Credits>,
    /// Left Ctrl, left Alt, left Shift as the input manager holds them (`IsMetaKeyDown` of
    /// `DIK_LCONTROL` / `DIK_LMENU` / `DIK_LSHIFT`, §3.8.3) — tracked from the key events.
    pub left_meta: (bool, bool, bool),
    /// **Item PS1** — the held mouse buttons (`c_dfDIMouse2` offsets 0–2), for the key map's
    /// meta mode (`framework.md` §3.11.2).
    pub held_buttons: std::collections::BTreeSet<u16>,
    /// **Item PS1** — `UIElementManager`'s started actions, by mouse control: a release goes
    /// where its press went (`framework.md` §3.12.3).
    pub mouse_started: std::collections::HashMap<u32, u32>,
    /// **Item PS1** — a button's press went to the pre-world dialog layer (item MC1's rule,
    /// `framework.md` §3.11 / §3.12.3 / §4.2): its release is the dialog's, and only then.
    /// Indexed by [`input::Button`]; every press button, as on the gameplay side (item POP5).
    pub dialog_presses: [bool; 3],
    /// **Item POP5** — the dialog Button the left press captured, `(context, element)`: its
    /// release runs `UIElement_Button::MouseUp` (`widgets.md` §4.4.4 item 3, [`dialog_button_up`]).
    pub dialog_pressed: Option<(u32, usize)>,
    /// Item LS2 — `gmDataPatchUI` (`frontend.md` §3.6), while DATAPATCH is the mode.
    pub datapatch: Option<crate::play::datapatch::DataPatch>,
    /// Item NW2 — `gmDisconnectedUI` (`frontend.md` §3.4.2), while DISCONNECTED is the mode.
    pub disconnected: Option<crate::play::disconnected::Disconnected>,
    pub gfx: Option<GfxCarry>,
    /// The depth attachment the creator's Viewport holes clear and draw against (§4.7's
    /// `Clear(4, …)` covers the whole display; item DV2), at the swapchain's size.
    pub view_depth: Option<((u32, u32), ac_render::renderer::DepthTarget)>,
    /// The creator Viewport the last [`Frontend::draw_ui_frame`] left as a hole.
    pub view_hole: Option<u32>,
    pub cursor_mgr: CursorManager,
    pub cursor_shown: Option<(u32, (u16, u16))>,
    pub mouse: Mouse,
    pub cursor: (i32, i32),
    pub shift: bool,
    /// Item FS2 — Alt held (either key), the `WM_SYSKEYDOWN` condition for Enter.
    pub alt: bool,
    /// Item FS2 — `Render::UpdateFromPreferences`' four `Current_Display_*` shadows on the
    /// pre-world screens (§3.10.5.1(b) step 1), seeded from the store at this stage's build
    /// (the start-up apply: nothing changes). The App's [`crate::play::renderprefs::PrefShadows`]
    /// holds the world's.
    pub display_shadow: crate::play::renderprefs::DisplayShadow,
    /// `framework.md` §3.19's tooltip system, on the PRE-WORLD screens.
    ///
    /// The creator needs no tooltip code of its own (`frontend.md` §6.1.1):
    /// **75** of its elements author `UICore_Element_tooltip_entry`, every one
    /// against STRING_TABLE `0x23000002` and every one naming the same root
    /// `0x10000487` in layout `0x21000041`, with `tooltips_on` set. §3.19's
    /// machinery draws them unchanged — it was simply never run on this side
    /// of the client, so the whole pre-world screen had no tooltips at all.
    pub tooltips: ac_ui::tooltip::Tooltips,
    pub tooltip_props: ac_ui::tooltip::TooltipProps,
    /// `widgets.md` §4.4's rollover look (`frontend.md` §6.1.1's two hover
    /// families: the two arrows swap ART, the four word Buttons swap INK).
    /// `framework.md` §4.2's DialogFactory layer — the same one the gameplay
    /// screen uses; on this screen it carries §5.2's exit confirmation.
    pub dialogs: ac_ui::dialog::DialogFactory,
    /// `gmCharacterManagementUI +0xC0` — the context of the open OR QUEUED
    /// `MakeConfirmExitDialog`, latched one at a time (§5.2.0 fact 4): non-zero, the make
    /// builds nothing; cleared only by `RecvNotice_CloseDialog`'s type-1 arm.
    pub exit_context: Option<u32>,
    /// A2.2c's four latched dialog contexts, each one at a time the way
    /// `m_logoutContext` is. They are separate fields rather than one because
    /// §5.2's `RecvNotice_CloseDialog` dispatches on the dialog's TYPE and then
    /// on the context, and two of these are the same type.
    ///
    /// `wait_context` is the please-wait §5.2/§6.5 raise while a create, delete
    /// or restore is outstanding — **and it has no timeout**, by §5.2's own
    /// finding that the request stamp is write-only.
    pub wait_context: Option<u32>,
    /// `MakeCreditWarningDialog` (§6.4 step 3) — a confirmation whose Yes
    /// re-runs `DoFinish` with the warning suppressed.
    pub credit_context: Option<u32>,
    /// `gmCharGenMainUI::m_uiExitContext` (§6.3.1) — the creator's OWN exit
    /// warning, and it is a **latch**: `DoExit` returns immediately while this
    /// is set, so a second press of Exit (or *back* on Heritage) under an open
    /// warning is a no-op rather than a second dialog. It is a different
    /// dialog from [`Frontend::exit_context`], which is the selection screen's
    /// `MakeConfirmExitDialog` and quits the client. No key reaches `DoExit`
    /// (§6.3.1 CORRECTED, A·R514; item POP7).
    pub chargen_exit_context: Option<u32>,
    /// `gmCharGenMainUI +0x110` — the Summary Random's warning (`ui/frontend.md` §6.18.1).
    pub randomize_context: Option<u32>,
    /// `gmCharGenMainUI +0x108` — the refused create's error box (§6.18.1), a MessageDialog, no
    /// result.
    pub message_context: Option<u32>,
    /// `gmCGSummaryPage +0x620` — `DoNameLimitDialog`'s latch (§6.18.1 / §5.2.0b (4), A·R516;
    /// item POP9): the page's close notice clears it on a context match, whatever the type.
    pub name_limit_context: Option<u32>,
    /// `gmCharGenMainUI +0x114` — `MakeToDWarningDialog`'s latch (§6.18.1 / §5.2.0b (4), A·R516;
    /// item POP9), cleared on a type-3 close.
    pub tod_context: Option<u32>,
    /// `gmCharacterManagementUI +0xCC` — the entering-world dialog's latch (`ui/frontend.md`
    /// §5.2.0a / §5.2.0b, A·R516; item POP9). Written by the constructor, the maker and the
    /// destructor only; read by the maker's latch test and the destructor's close.
    pub entering_context: Option<u32>,
    /// `MakeDeleteCharacterConfirmationDialog` (§5.2) — the **type-5**
    /// ConfirmationTextInputDialog, and the character it was raised for.
    pub delete_context: Option<(u32, ObjectId)>,
    /// The type-5 dialog's field 0x2C's edit members (`widgets.md` §4.5.4); its text is the
    /// dialog's own `typed` — the shared field body's (item POP6).
    pub delete_edit: ac_ui::edit::EditState,
    /// `GetCaretBlinkTime`, read when the type-5 dialog opens: its field's blink period.
    pub delete_blink_period: f64,
    /// **Item POP6** — the pre-world manager's active root, MRU and each root's remembered
    /// focus: the one model the gameplay screen drives ([`crate::play::rootactivation`]).
    pub root_activation: crate::play::rootactivation::RootActivation<PreworldRoot>,
    /// The character a `0xF655` is outstanding for, and **the slot the client
    /// recorded when it sent** — §3.21.2's ack is four bytes and names
    /// nothing, so this is the row the answer clears. A client that waits to
    /// be told hangs; one that lost the slot deletes the wrong row.
    pub deleting: Option<(ObjectId, i32)>,
    /// A world entry that a CREATE started (§6.5), so the GAMEPLAY swap knows
    /// the screen it is leaving is the creation screen and not the list.
    pub entering_created: bool,
    pub t0: Instant,
    pub buf: Vec<u8>,
    pub quit: bool,
    /// Set once world entry is done: `run` swaps the [`App`] in.
    pub enter_world: Option<String>,
    /// Item ENT1 — `--enter NAME`, until the selection screen's first list consumes it.
    pub auto_enter: Option<String>,
    pub fatal: Option<String>,
    /// **Item UP2** — a fatal error that ends the run through [`run_frontend`]'s shutdown
    /// (the log-off, the user files), never a `process::exit` past it.
    pub exit_error: Option<String>,
    /// How many times [`Frontend::frame`] has run — one per §3.1 tick, because
    /// `frame` is the only caller of [`Frontend::tick_flow`]. Not retail state:
    /// it is the clock `--probe-frontend`'s settle window is measured in, so the
    /// bound is stated in the units the mode machine actually commits in
    /// rather than in wall-clock milliseconds that mean nothing to it.
    pub ticks: u64,
}

impl Frontend {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        args: Args,
        socket: UdpSocket,
        session: Session,
        tables: ac_character::Tables,
        spell_table: ac_magic::SpellBook,
        ui: UiEnv,
        device: Device,
        ext: Box<dyn crate::ext::Extensions>,
    ) -> Frontend {
        let mut session = session;
        // Item FT5 — `physics/frame.md` §3.7: the front end drives retail's frame too (queue 9 /
        // 4 / 10 wait for W1 / W5 / W9i).
        session.drive_by_frame();
        let now = Instant::now();
        // The tooltip property ids, taken before `ui` moves into the struct.
        let tooltip_props = ac_ui::tooltip::TooltipProps::from_master(&ui.mp);
        let dialog_text_entry = TextProps::from_master(&ui.mp).map(|t| t.entry);
        // Item FT8: the dialogs' and tooltips' trees join the one table at their builds.
        let global_table = ui.global_table.clone();
        let mut dialogs = ac_ui::dialog::DialogFactory::with_text_entry(dialog_text_entry);
        dialogs.global_table = Some(global_table.clone());
        let mut tooltips = ac_ui::tooltip::Tooltips::new();
        tooltips.global_table = Some(global_table);
        let display_shadow = crate::play::renderprefs::DisplayShadow::read(&args.preferences);
        let auto_enter = args.enter.clone();
        Frontend {
            args,
            ext,
            device,
            socket,
            session,
            clock: crate::clock::ProcessClock::new(),
            tables,
            spell_table,
            ui,
            // `gmUIFlow::gmUIFlow` registers the eight modes and queues the boot
            // one: the client boots into `gmDataPatchUI` (§3.3).
            flow: UiFlow::new(),
            screen: None,
            chargen: None,
            chargen_state: None,
            intro: None,
            credits: None,
            left_meta: (false, false, false),
            held_buttons: Default::default(),
            mouse_started: Default::default(),
            dialog_presses: [false; 3],
            dialog_pressed: None,
            datapatch: None,
            disconnected: None,
            gfx: None,
            view_depth: None,
            view_hole: None,
            cursor_mgr: CursorManager::new(),
            cursor_shown: None,
            mouse: Mouse::new(crate::play::input::startup_mouse_timing()),
            tooltips,
            tooltip_props,
            cursor: (0, 0),
            shift: false,
            alt: false,
            display_shadow,
            dialogs,
            exit_context: None,
            wait_context: None,
            credit_context: None,
            chargen_exit_context: None,
            randomize_context: None,
            message_context: None,
            name_limit_context: None,
            tod_context: None,
            entering_context: None,
            delete_context: None,
            delete_edit: Default::default(),
            delete_blink_period: 0.0,
            root_activation: crate::play::rootactivation::RootActivation::new(None),
            deleting: None,
            entering_created: false,
            t0: now,
            buf: vec![0u8; ac_net_max()],
            quit: false,
            enter_world: None,
            auto_enter,
            fatal: None,
            exit_error: None,
            ticks: 0,
        }
    }

    /// The socket pump. Identical in shape to [`App::pump_net`]'s — `ProcessConnections`
    /// every pass, then everything the socket has.
    pub fn pump_net(&mut self) -> Result<(), String> {
        // Item FT5 — `physics/frame.md` §3.7 W4: every waiting datagram until the read is empty
        // or 50 ms are spent (the blobs it completes are queued for W1 / W5 / W9i) ...
        let budget = Instant::now();
        let spent = || budget.elapsed() >= crate::play::net::READ_BUDGET;
        loop {
            if spent() {
                break;
            }
            match self.socket.recv_from(&mut self.buf) {
                Ok((n, from)) => {
                    let dg = self.buf[..n].to_vec();
                    // `Timer::cur_time` for the enchantment rebase (§3.11.2, item ES1).
                    let now = self.clock.timer.cur_time();
                    self.session.set_cur_time(now);
                    let step = self.session.on_datagram(&dg, from);
                    self.on_events(&step);
                    send_step(&self.socket, &step)?;
                }
                Err(e)
                    if e.kind() == std::io::ErrorKind::WouldBlock
                        || e.kind() == std::io::ErrorKind::TimedOut =>
                {
                    break;
                }
                Err(e) => return Err(format!("recv: {e}")),
            }
        }
        // ... then `ProcessConnections` (`session.md` §3.2): the referral queue, then the LIVE
        // connections under the same budget — the ConnectResponse retransmit and the periodic
        // sends, on the process clock (item NG5).
        let (cur, local) = (self.clock.timer.cur_time(), self.clock.timer.local_time());
        for out in self.session.process_connections_until(cur, local, &spent) {
            send(&self.socket, out.to, &out.datagram)?;
        }
        // Item NW2: what the connection tick raised (a removed slot, the referral cap).
        let events = self.session.take_net_events();
        if !events.is_empty() {
            self.on_events(&crate::Step {
                events,
                ..Default::default()
            });
        }
        // Item FT5 — W5: `Client::ProcessLogonEventQueue`, after the read.
        let logon = self.session.process_logon_event_queue();
        self.on_events(&logon);
        send_step(&self.socket, &logon)?;
        // Item FT9 — W6 `PacketController::UseTime`: the due flow timers, then `haveNaks_`.
        for out in self.session.packet_controller_use_time(cur, local) {
            send(&self.socket, out.to, &out.datagram)?;
        }
        Ok(())
    }

    /// **Item FT5** — a tool's own loop (the probe's log-off wait), which drives no frame:
    /// [`Self::pump_net`] and the two drains a frame runs around it (W1, W9i).
    pub fn pump_net_unframed(&mut self) -> Result<(), String> {
        self.pump_net()?;
        let ui = self.session.ui_queue_use_time();
        self.queue_step(ui)?;
        let objects = self.session.smartbox_use_time();
        self.queue_step(objects)
    }

    /// Item FT5 — a frame drain's step (W1 / W9i): its events, then its sends.
    fn queue_step(&mut self, step: crate::Step) -> Result<(), String> {
        self.on_events(&step);
        send_step(&self.socket, &step)
    }

    /// The two notices the pre-world screens listen to (§3.4, §4).
    pub fn on_events(&mut self, step: &crate::Step) {
        // `ClientNet::HandleTimeSynch` on every datagram, whatever screen is up.
        self.clock.on_step(step);
        for e in &step.events {
            match e {
                // Item LS2 — `CLCache::NotifyDDDEvent` → the screen's `OnDDDEvent`.
                crate::Event::DddEvent { event, value } => {
                    self.datapatch_ddd_event(*event, *value);
                    // Item KEYRT1 — `gmClient::OnDDDEvent` (`types/enums.md` §11.6.2 *When it
                    // runs*; `ui/panels.md` §6.33.10, A·R521): after `Client::OnDDDEvent`, on
                    // event 4 `DDD_PatchtimeEnd` only, `InitKeymap("")` — the keymap FILE under
                    // the two records, the name the `Input.KeymapFile` already held. Once per
                    // connection, before character select; never at the gameplay teardown,
                    // at character select or at the next world entry.
                    if *event == 4 {
                        let merged = self
                            .ui
                            .apply_keymap_file(self.args.keymap_bytes().as_deref());
                        println!(
                            "DDD_PatchtimeEnd: keymap file {}",
                            if merged {
                                "merged under the two DAT keymaps"
                            } else {
                                "not read — the two DAT keymaps alone"
                            }
                        );
                    }
                }
                // `ECM_Character::SendNotice_CharacterSet` →
                // `UIPersistantData::RecvNotice_CharacterSet` (§4): assign the
                // set, then drive an out-of-band `Update()` on whatever screen
                // is up. `gmCharacterManagementUI::Update` is the one that
                // refreshes the world name, rebuilds the list and closes the
                // please-wait dialog.
                crate::Event::CharacterSet(cs) => {
                    self.flow
                        .persistant_mut()
                        .recv_notice_character_set(cs.clone());
                    // `UIFlow::Update` → the selection screen's `Update` — on this arrival only,
                    // never per frame (§3.2 CORRECTED, A·R515; item POP8).
                    self.update_char_management();
                    // Item ENT1: a launcher's pick, pressed on the screen's first list.
                    self.auto_enter_once();
                    // §6.5's LAST step of creation: with
                    // `m_bAwaitingCharSetForLogin` set, this arrival is what
                    // finds the new character — **by NAME**, because the gid is
                    // never handed to the creation screen directly.
                    self.enter_created_character(cs);
                }
                // §3.21.1 — the create answer.
                crate::Event::CharGenVerification { code, identity } => {
                    self.recv_char_gen_verification(*code, identity.clone());
                }
                // §3.21.2 — four bytes, naming nothing.
                crate::Event::CharacterDeleteAck => {
                    // `Handle_CharacterDelete` clears the identity at the char-gen slot and THEN
                    // re-raises the character-set notice (`messages-inbound.md` §3.21.2) →
                    // `UIFlow::Update` → the screen's `Update`, which rebuilds the list and closes
                    // the please-wait (`frontend.md` §5.2.0a (2) step 4; item POP8). Both halves
                    // are the session's (`Session::step`'s ack arm): the clear, then the
                    // `Event::CharacterSet` that follows this event in the same step. Nothing is
                    // re-raised HERE — a rebuild from this side ran on the persistant copy, i.e.
                    // the OLD set (POP8's client pointer; item POP9).
                    match self.deleting.take() {
                        Some((gid, slot)) => println!(
                            "CharacterDelete ack (0xF655): clearing the row at slot {slot}                              ({gid:?}) — the ack names nothing, so this is the slot the client                              recorded when it sent"
                        ),
                        None => println!(
                            "CharacterDelete ack (0xF655) with no outstanding delete — ignored"
                        ),
                    }
                    // The list itself is rebuilt from the server's fresh
                    // `0xF658`, not amended here: two writers on one list is
                    // the second-source-of-truth failure, and the set that
                    // arrives is the one the screen re-selects from.
                }
                // Item NW2 — `Handle_AccountBooted` (`messages-inbound.md` §3.5.3, `ui/frontend.md`
                // §3.4.2): DISCONNECTED with the text, unguarded; no net call, no reconnect. At
                // character selection the outgoing screen's destruction sends nothing.
                crate::Event::AccountBooted { text } => {
                    println!("0xF7DC AccountBooted: {text}");
                    self.flow
                        .queue_ui_mode_with_error(mode::DISCONNECTED, text.clone());
                }
                // Item NW3 — `Handle_AccountBanned` (§3.5.3, A·R413): the same queue, its own
                // text; no net call, no reconnect.
                crate::Event::AccountBanned { text } => {
                    println!("0xF7C1 AccountBanned: {text}");
                    self.flow
                        .queue_ui_mode_with_error(mode::DISCONNECTED, text.clone());
                }
                // Item NW2 — `RecvNotice_ServerDied` (§3.4.2) when the server's slot is gone.
                // [DERIVED — `ui/frontend.md` §3.4 (item NW2): `RemoveConnection`'s condition for
                // raising it is not stated — ours raises it for the logon / current server's slot.]
                crate::Event::ConnectionRemoved {
                    server_lost: true, ..
                } => {
                    let text = self
                        .ui
                        .strings
                        .get_named(crate::play::datapatch::STRINGS, "ID_NetErr_ConnectionLost")
                        .map(|e| e.render(|_| None))
                        .unwrap_or_else(|| "ID_NetErr_ConnectionLost".to_string());
                    self.flow.recv_notice_server_died(text);
                }
                // `gmUIFlow::RecvNotice_CharacterError` (§3.4.1).
                crate::Event::CharacterError { error } => {
                    // §3.4.1: the message is `ID_CHAR_ERROR_<code name>` in
                    // string table **enum 0x10000002**, resolved at runtime by
                    // hash — the same two-level `didmapper.md` §3.2 walk the
                    // title vocabulary takes, never a hard-coded DID. The texts are
                    // §3.4.1's table, code by code (A·R516; item POP9), the two retail
                    // defects included: `0x0B` GENERIC's DAT text IS the string
                    // "ID_CHAR_ERROR_ENTER_GAME_OLD_CHARACTER" (rendered as the table holds
                    // it); `0x11` OLD_CHARACTER has no entry in any shipped table, so the box
                    // reads `dat/stringmeta.md` §3.1.1's placeholder with that key's hash
                    // (`0x0DCA98F2`) and the table DID — never the key name, never a
                    // substituted sentence. `0x02` / `0x07` / `0x16` and `0x00` have no key
                    // and queue nothing (`character_error_mode`).
                    let msg = crate::flow::character_error_string_key(*error)
                        .map(|k| self.pregame_text(k));
                    if self.flow.recv_notice_character_error(*error, msg) {
                        println!(
                            "character error {error:#04x} -> {}",
                            crate::flow::mode_name(self.flow.next_mode())
                        );
                    }
                }
                e => {
                    if let Some(line) = crate::play::net::dropped_line(e, "pre-world screen") {
                        println!("{line}");
                    }
                    // Item LF4 — `ui/frontend.md` §3.6.5.3: a message before the `0xF657` is
                    // dispatched to the systems on arrival; no screen replays it later.
                }
            }
        }
        // Item EXT1 seam 1, pre-world: after the two notices, the host sees the step.
        crate::play::extseam::after_step(&mut *self.ext, step);
    }

    /// One frame of the machine: §3.1's tick, then the screen that is up.
    pub fn tick_flow(&mut self) {
        // The two stubbed screens, each advancing on the edge §3.4 names for it.
        match self.flow.cur_mode() {
            // `gmDataPatchUI::UseTime` (§3.6): INTRO when the connect and patch
            // levels both reach 1.0 **and** either there is no packet controller
            // or the character set has arrived. This client has no patch stream,
            // so both levels are 1.0 from the start and the character set is the
            // whole condition. The screen itself is NOT built — §3.6's nine
            // elements are unimplemented and that is a stated gap, not a swap.
            // Item LS2 — `gmDataPatchUI::UseTime` (§3.6.4): the connect meter, then the
            // exit once both levels are full and the character set has arrived.
            mode::DATAPATCH => self.datapatch_use_time(),
            // Item LS1 — `gmIntroUI` (§3.7): the splash programs run on the UI tick and
            // their closing `Message`s advance it; it leaves when the list empties.
            mode::INTRO => self.tick_intro(),
            // Item CE1 — `gmCreditsUI::Update` (§3.8.9): the text's absolute position against
            // the clock, the picture column by the text's measured delta; it leaves at the end
            // of the roll or on any action.
            mode::CREDITS => self.tick_credits(),
            // §6: the creation screen is real from A2.2b. It leaves only when
            // something presses Exit or *back* on Heritage (`DoExit`), or when
            // A2.2c's create answer takes it out — never on its own.
            mode::CHARGEN => {
                if self.chargen.is_none() {
                    // The build failed at the swap; do not sit on a black
                    // screen, go back the way `DoExit` would.
                    self.flow.queue_ui_mode(mode::CHARACTERMANAGEMENT);
                } else if self.entering_created && self.session.enter_world_sent() {
                    // §6.3/§6.5: the creation screen enters the world itself
                    // once its name match found the new character — it does
                    // NOT hand back to the selection screen first. Gated on
                    // the screen having asked (`entering_created`) for the same
                    // reason A2.1d gated the other one: a poll of world state
                    // fires for any reason the state happens to be true.
                    self.flow.queue_ui_mode(mode::GAMEPLAY);
                }
            }
            // §3.2 CORRECTED (A·R515): the screen's `Update` runs on a character-list arrival,
            // not here; the frame carries only §6.3's world-entry handshake (item POP8).
            mode::CHARACTERMANAGEMENT => self.char_management_world_entry(),
            // §3.5: `gmEpilogueUI`'s constructor calls `LogOffCharacter` itself
            // and its element handler answers with `Device::Done()`. Merely
            // entering the mode ends the session.
            mode::EPILOGUE => self.quit = true,
            mode::DISCONNECTED => {}
            _ => {}
        }
        let Some(swap) = self.flow.commit_on_tick() else {
            return;
        };
        println!(
            "UIFlow: {} -> {}",
            crate::flow::mode_name(swap.from),
            crate::flow::mode_name(swap.to)
        );
        // §3.2 steps 1 and 2: the outgoing screen is DESTROYED, not hidden.
        // Both halves, because either of them may be the one that is up.
        // Item POP6: the outgoing screen root's hide arm (`framework.md` §3.14.1.1 item 1) — it
        // leaves the MRU and, if active, `Deactivate`s and runs `ActivateNext`; its tree goes.
        crate::play::rootactivation::root_hidden(self, PreworldRoot::Screen);
        self.root_activation.forget(PreworldRoot::Screen);
        // `~gmCharacterManagementUI` (`frontend.md` §5.2.0b (5), A·R517 `[L]`): the screen's root
        // went first (above); then its five closes, in order, with the screen's close handler
        // still live (item POP10).
        if self.screen.is_some() {
            self.char_management_destructor_closes();
            self.screen = None;
        }
        // Item PS1: the creator gives `CPlayerSystem`'s state back (§6.6).
        if let Some(c) = self.chargen.take() {
            self.chargen_state = Some(c.shell.state);
            // `~gmCharGenMainUI` (`frontend.md` §5.2.0b (6), A·R518; item POP11): it closes NO
            // dialog. It zeroes its latches (exit `+0x100`, please-wait `+0x104`, error `+0x108`)
            // and unregisters its close handler BEFORE `Reset` (below) meets its dialogs, current
            // or waiting, so no notice is acted on: an exit warning up at a DISCONNECTED swap
            // queues no mode, a credit / randomize warning finishes / randomizes nothing. The
            // creator's other latches and the Summary page's `+0x620` die with their objects
            // (the page's handler is id-first and only clears it). Ours hold them on the
            // `Frontend`, so they are zeroed here — a stale one would refuse the next creator's
            // dialog of that kind.
            self.chargen_exit_context = None;
            self.wait_context = None;
            self.message_context = None;
            self.credit_context = None;
            self.randomize_context = None;
            self.name_limit_context = None;
            self.tod_context = None;
        }
        // §3.7.6: the intro's teardown — its root, its input registrations and text
        // mode are this object's and go with it.
        self.intro = None;
        // §3.8.10: `~gmCreditsUI` — both roots, and `CloseDialog(m_waitContext)`.
        self.teardown_credits();
        self.datapatch = None;
        self.disconnected = None;
        // `~UIMainFramework`'s first act, `DialogFactory::Reset` (`framework.md` §4.2.2,
        // `frontend.md` §5.2.0b (5), A·R517 `[U]` `[R]`): every queue empty for the next screen —
        // queue 2 is the factory's, never the screen's, and never survives a swap. The
        // outgoing screen's handler is already gone, so nothing hears it. Item POP10.
        let before = self.open_dialog_contexts();
        self.dialogs.reset();
        self.dialog_roots_changed(&before);
        self.mouse = Mouse::new(crate::play::input::startup_mouse_timing());
        // Step 5: the create-fn runs. Step 6: `SetErrorMsg` — before step 7's
        // first `Show(true)`.
        if swap.to == mode::CHARACTERMANAGEMENT {
            let display = self
                .gfx
                .as_ref()
                .map(|g| (g.config.width, g.config.height))
                .unwrap_or((self.args.width, self.args.height));
            match CharManagement::build(&self.ui, display) {
                Ok(s) => {
                    self.screen = Some(s);
                    if let Some(m) = swap.error.clone() {
                        println!("  {m}");
                        self.char_management_set_error_msg(m);
                    }
                    self.update_char_management();
                    // Item ENT1: the set usually arrives on DATAPATCH, before this screen
                    // exists -- the pick waits for the screen's first list, which is this one.
                    self.auto_enter_once();
                }
                Err(e) => self.fatal = Some(e),
            }
        }
        // Item NW2 — §3.4.2: the DISCONNECTED screen, its message written once, before the show.
        if swap.to == mode::DISCONNECTED {
            let display = self
                .gfx
                .as_ref()
                .map(|g| (g.config.width, g.config.height))
                .unwrap_or((self.args.width, self.args.height));
            self.build_disconnected(display, swap.error.as_deref());
        }
        if swap.to == mode::DATAPATCH {
            let display = self
                .gfx
                .as_ref()
                .map(|g| (g.config.width, g.config.height))
                .unwrap_or((self.args.width, self.args.height));
            self.build_datapatch(display);
        }
        if swap.to == mode::CREDITS {
            let display = self
                .gfx
                .as_ref()
                .map(|g| (g.config.width, g.config.height))
                .unwrap_or((self.args.width, self.args.height));
            self.build_credits(display);
        }
        if swap.to == mode::INTRO {
            let display = self
                .gfx
                .as_ref()
                .map(|g| (g.config.width, g.config.height))
                .unwrap_or((self.args.width, self.args.height));
            self.build_intro(display);
        }
        if swap.to == mode::CHARGEN {
            // §6.1's constructor: build the root, randomize the character
            // BEFORE anything is shown, and land on Heritage. The slot the new
            // character will occupy is the count the selection screen had —
            // `CharGenState::slot` is written by the selection screen (§6.6)
            // and read by `DoFinish`, which is A2.2c's sender.
            let display = self
                .gfx
                .as_ref()
                .map(|g| (g.config.width, g.config.height))
                .unwrap_or((self.args.width, self.args.height));
            // §6.18.3 (A·R337, item CG3): `CharGenState.slot` is written only by the
            // selection screen — the WIRE index of the character selected when Create was
            // pressed (`SelectCharacter`, the persistant `m_iidSelectedAvatar`), else −1 (an
            // empty account); a refused create resets it to −1 (§6.5). Never the list's length.
            // Item PS1: the persistent state's own slot when it exists (written by
            // `SelectCharacter`, −1 after a refused create); else the first `SetSlot`'s value.
            let prior = self.chargen_state.take();
            let slot = match &prior {
                Some(st) => st.slot,
                None => self.wire_slot_of_selected(),
            };
            match CharGen::build(
                &self.ui,
                &self.args.install,
                &self.tables.skills,
                display,
                charselect::ACCOUNT_HAS_THRONE_OF_DESTINY,
                slot,
                prior,
            ) {
                Ok(s) => {
                    let st = &s.shell.state;
                    println!(
                        "CharGen: heritage {} gender {} template {} startArea {} (slot {slot})",
                        st.heritage_group, st.gender, st.template, st.start_area
                    );
                    self.chargen = Some(s);
                    // §6.1 / §6.10: every page's `InitializePage` after `RandomizeCharacter` —
                    // the appearance page's (item CG2).
                    self.appearance_initialize_page();
                    // The Summary page's `InitializePage` — its 3-D view (§6.17.3, item CG3).
                    self.summary_initialize_view();
                    // `CharGen::build`'s own `repaint` runs before the screen
                    // is installed here, so the first page's scrolled Text
                    // gets its paper size now — otherwise the Heritage
                    // description's bar is dead until something else repaints.
                    self.chargen_sync_scrolled_texts();
                }
                // Not fatal: the selection screen is still reachable, and
                // `tick_flow`'s CHARGEN arm takes `DoExit`'s edge next tick.
                Err(e) => eprintln!("chargen: {e}"),
            }
        }
        // Item POP6: the new screen root's show (§3.14.1.1 item 5).
        self.screen_shown();
        if swap.to == mode::GAMEPLAY {
            // `RecvNotice_BeginEnterWorld` (§3.4): the ONE COMDAT-shared body
            // serving both pre-world screens — which is why a create enters
            // through the same path and not one of its own. `run` builds the
            // world from here.
            self.entering_created = false;
            self.enter_world = Some(self.entering_name());
        }
    }

    /// The character world entry is happening as, read the way §4 says to read
    /// it: off `UIPersistantData`, not off the screen. By the time the GAMEPLAY
    /// swap commits, §3.2 step 2 has already **destroyed** the selection screen
    /// — which is precisely the swap `m_iidSelectedAvatar` exists to survive.
    pub fn entering_name(&self) -> String {
        let p = self.flow.persistant();
        let Some(gid) = p.selected_avatar else {
            return String::new();
        };
        p.char_set()
            .and_then(|cs| cs.characters.iter().find(|c| c.gid == gid))
            .map(|c| c.name.text().into_owned())
            .unwrap_or_default()
    }

    /// `gmCharacterManagementUI::Update` (§4): if the set has arrived, refresh
    /// the world name, rebuild the list and close the please-wait dialog.
    /// `gmCharacterManagementUI::UpdateWorldName` (`ui/frontend.md` §5.4): Text
    /// `0x1000039B` ← the client's world name, read back from the session — run by
    /// `RecvNotice_WorldName` (the session storing a new `0xF7E1` name).
    /// [DERIVED — §5.4 states the notice entry only; the name the screen is built after
    /// (the login burst's `0xF7E1` precedes it) is written on its first frame]
    pub fn update_world_name(&mut self) {
        let world = self.session.world_name().unwrap_or_default().to_string();
        let Some(tp) = TextProps::from_master(&self.ui.mp) else {
            return;
        };
        let Some(s) = self.screen.as_mut() else {
            return;
        };
        if s.world_name_shown.as_deref() == Some(world.as_str()) || world.is_empty() {
            return;
        }
        for e in s.mgr.find_all(charselect::element::WORLD_NAME) {
            s.mgr.set_prop_marked(
                e,
                tp.entry,
                PropValue::String(ac_types::cp1252::encode(&world)),
            );
        }
        s.world_name_shown = Some(world);
    }

    /// `gmCharacterManagementUI::Update` (`frontend.md` §4 / §5.2.0a (2) step 4): the list
    /// rebuilt, then `CloseDialog(+0xC8)` and `+0xC8` := 0. Run by a character-list arrival —
    /// `UIPersistantData::RecvNotice_CharacterSet` → `UIFlow::Update`, and the delete ack's
    /// re-raise of that notice — **never per frame** (§3.2 CORRECTED, A·R515; item POP8).
    pub fn update_char_management(&mut self) {
        if !self.flow.persistant().received_set() {
            return;
        }
        let set = self.flow.persistant().char_set().cloned();
        let (Some(set), Some(_)) = (set, self.screen.as_ref()) else {
            return;
        };
        // `Update` runs once per arrival (§3.2 CORRECTED, A·R515), so it rebuilds every time it
        // runs — the per-frame "already showing this set" skip went with the per-frame call.
        // §5.3 step 1's "remember the currently selected gid", read off the
        // one field §4 says holds it — and read BEFORE the rebuild, because
        // the line below overwrites it with whatever step 8 chose. On the
        // way back from the world this is the character that just played,
        // which is what makes step 8's second rung re-select its row instead
        // of falling through to step 5's candidate (A2.1e). On a fresh
        // process it is §4.1's literal 0 — never loaded from disk — and the
        // ladder falls to that candidate: the first non-greyed entry in the
        // SERVER's order (§5.3.1), wherever the sort drew it (CS1).
        let remembered = self.flow.persistant().selected_avatar;
        let ui = &self.ui;
        if let Some(s) = &mut self.screen {
            s.rebuild(ui, &set, remembered);
        }
        // Step 8's `SetSelectedItem(row, bNotify = true)`: the notify
        // re-enters `SelectCharacter`, which is how the first build of a
        // session records its own choice in `m_iidSelectedAvatar`.
        let gid = self.screen.as_ref().and_then(|s| s.list.selected_gid());
        self.flow.persistant_mut().selected_avatar = gid;
        self.chargen_set_slot();
        // The please-wait closes here — on a list's arrival; with none it stays (§5.2.2).
        self.close_wait_dialog();
    }

    /// §6.3's world-entry handshake on the selection screen's frame — the one per-frame piece
    /// left of what used to be the screen's per-frame `Update` (item POP8).
    fn char_management_world_entry(&mut self) {
        // §6.3's world-entry handshake, second half: once the world is up the
        // notice fires and the screen leaves for GAMEPLAY.
        //
        // **Gated on the screen having asked**, which is A2.1d's first bug from
        // the other side. §6.3 is explicit that the swap is driven by the
        // client's *own* `CM_Login::SendNotice_BeginEnterWorld`, raised inside
        // `LogOnCharacter`'s hot path — so it can only ever fire because
        // `EnterGame()` ran. A poll of the world's state is not that: it fires
        // for any reason the state happens to be true, including a stale one,
        // and a screen that swaps itself out with nothing pressed is exactly
        // what was reported. `Session::leave_world` stops the state going stale;
        // this stops the screen acting on it unprompted, and each is a fix on
        // its own.
        let asked = self.screen.as_ref().is_some_and(|s| s.entering);
        // (Item LF1 — `net/session.md` §3.7, A·R383: there is no DDD timeout; retail never
        // forces the `0xF7C8`.)
        // Item LF4 — §3.6.5.3 item 5 (A·R421): `LogOnCharacter` sends `0xF657` and then raises
        // `SendNotice_BeginEnterWorld`, so GAMEPLAY is queued in the frame the `0xF657` goes
        // out — the gameplay UI exists before the player's create.
        if asked && self.session.enter_world_sent() {
            self.flow.queue_ui_mode(mode::GAMEPLAY);
        }
    }

    /// `EnterGame()` — §5.2's two arms (the ENTER button's message 1 and a row's
    /// message `0x1A`) reach the same body, which calls
    /// `CPlayerSystem::LogOnCharacter` with the SCREEN's
    /// `m_iidSelectedCharacter` — the list's own selection, read here off
    /// `s.list` — and never the persistant gid (§4.1, A·R169's correction of
    /// §4's older text). `SelectCharacter` keeps the two equal, and the write
    /// below is that other half; the persistant field is the DELETE path's.
    pub fn enter_game(&mut self) {
        let Some(s) = &mut self.screen else { return };
        if s.entering || !s.list.may_enter() {
            return;
        }
        let Some(gid) = s.list.selected_gid() else {
            return;
        };
        let name = s.list.selected_name().unwrap_or("?").to_string();
        s.entering = true;
        self.flow.persistant_mut().selected_avatar = Some(gid);
        println!("EnterGame: {name:?} ({:#010x})", gid.0);
        // §5.2.0b (2): `EnterGame` calls `MakeEnteringWorldDialog` FIRST and then
        // `LogOnCharacter` — the dialog is up before the cold `0xF7C8` goes on the wire; the
        // maker's own answer is ignored. Item POP9.
        self.make_entering_world_dialog();
        match self.session.select_character(gid) {
            Ok(step) => {
                if let Err(e) = send_step(&self.socket, &step) {
                    self.fatal = Some(e);
                }
            }
            Err(e) => self.fatal = Some(format!("select_character: {e}")),
        }
    }

    /// `UIElementManager::CheckTooltip` (`framework.md` §3.19), on the
    /// pre-world screens — one call per frame, exactly as the gameplay HUD
    /// runs it.
    ///
    /// **There is no per-element plumbing here and there must not be**
    /// (`frontend.md` §6.1.1): every tooltip on these screens is AUTHORED —
    /// 75 elements across the ten creator layouts, all resolving against
    /// STRING_TABLE `0x23000002` through the same root and layout — so §3.19's
    /// ladder finds them off the property chain. What was missing was this
    /// call: the system existed, and nothing on this side of the client ran
    /// it, so the back arrow's *"Return to previous screen."* and Exit's
    /// *"Abandon this character and return to main menu."* had nowhere to come
    /// from.
    pub fn update_tooltip(&mut self, now: f64) {
        let Some(display) = self.tree().map(|m| m.display()) else {
            self.tooltips.reset();
            return;
        };
        let state = ac_ui::tooltip::HoverState {
            entered: self.mouse.entered,
            captured: self.mouse.capture.is_some(),
            mouse_left_window: self.mouse.left_window,
            cursor: self.cursor,
            display,
        };
        // §3.19.11's two tooltip fonts, warmed before the closure borrows the
        // cache: a cold font measures (0, 0) and the box would never size.
        for f in [0x4000_0002u32, 0x4000_0015] {
            let _ = self.ui.font(f);
        }
        let media = &self.ui.surfaces;
        let measure = |text: &str, wrap: i32, font: Option<u32>| -> (i32, i32) {
            let Some(atlas) = font.and_then(|f| media.font(f)) else {
                return (0, 0);
            };
            let fb = ac_ui::text::fallback_for(&atlas, text, |d| media.font(d));
            let glyphs = ac_ui::text::GlyphFonts::new(&atlas, fb.as_deref());
            let lines: Vec<String> = text
                .split('\n')
                .flat_map(|para| ac_ui::text::wrap_words(glyphs, para, wrap))
                .collect();
            let w = lines.iter().map(|l| glyphs.measure(l)).max().unwrap_or(0);
            let h = atlas.font.max_char_height.max(1) as i32 * lines.len().max(1) as i32;
            (w, h)
        };
        let Some(tree) = (match (&self.screen, &self.chargen) {
            (Some(s), _) => Some(&s.mgr),
            (None, Some(c)) => Some(&c.mgr),
            _ => None,
        }) else {
            return;
        };
        let r = self.tooltips.check(
            now,
            tree,
            &self.ui.set,
            &self.tooltip_props,
            &state,
            Some(&self.ui.strings),
            &measure,
        );
        // Item TIPEXP1 — `framework.md` §3.19.2: the expire arm ends in `SwitchMouseOver(NULL)`:
        // the entered element is dropped (its leave, `MouseOverTop(false)`), so a still pointer
        // does not re-tooltip; the next move re-enters it.
        if r == Err(ac_ui::tooltip::NoTooltip::Expired) {
            let n = self.mouse.switch_mouse_over_null();
            self.handle_notices(n);
        }
        self.tooltips.stamp(now);
    }

    /// Whichever of the two pre-world trees is up — §3.2 destroys the outgoing
    /// screen, so at most one of them is `Some`. The `mouse_*` handlers pick
    /// the same way; this is that choice, once, for everything that only reads.
    /// (There is deliberately no `&mut` twin: every mutable caller so far also
    /// holds another field of `self`, and one would just be borrowed out of.)
    pub fn tree(&self) -> Option<&UiManager> {
        match (&self.screen, &self.chargen) {
            (Some(s), _) => Some(&s.mgr),
            (None, Some(c)) => Some(&c.mgr),
            _ => None,
        }
    }

    /// The screen's element map (§5.2), driven off the dispatcher's notices.
    pub fn handle_notices(&mut self, notices: Vec<Notice>) {
        // Whatever a notice's arm moves in the tree is a write, and every write marks
        // (`widgets.md` §3.1.2): the next frame's `draw_ui_frame` draws it. (Before item
        // DD1 the front end composed only on a flag, and an arm that forgot it froze the
        // screen — "the vertical scrollbar does not drag".)
        for n in notices {
            match n {
                // `widgets.md` §4.4's rollover look, and `frontend.md` §6.1.1's
                // census of what actually has one. Nothing consumed
                // `Notice::Enter`/`Leave` anywhere in this client before, so no
                // Button on either pre-world screen had a mouse-over look at
                // all — the back and next arrows never swapped art and Finish,
                // Help, Exit and Random never went red.
                // Item WG1 — `UIElement_Button::MouseOverTop` (`widgets.md` §4.4.4 item 4): the
                // over bit, then `UpdateState_`.
                Notice::Enter { element } | Notice::Leave { element } => {
                    let entering = matches!(n, Notice::Enter { .. });
                    let mgr = match (&mut self.screen, &mut self.chargen) {
                        (Some(s), _) => Some(&mut s.mgr),
                        (None, Some(c)) => Some(&mut c.mgr),
                        _ => None,
                    };
                    if let Some(mgr) = mgr {
                        self.mouse.button_mouse_over(mgr, element, entering);
                    }
                }
                // The row's message `0x1A` — the one consumer of the
                // double-click opt-in image-wide. Double-clicking a character
                // enters the world.
                Notice::Down { element, action } => {
                    // `framework.md` §3.12.5.1 (item LISTSEL1): the ListBox's own press on the
                    // two pre-world lists that author `click_select` — the character list and
                    // the creator's skills list — selects the row NOW; their message-4 arms.
                    self.frontend_listbox_press(element, action);
                    // Item PS1: `widgets.md` §4.5.4 items 9 / 12 on the creator's edit Texts.
                    if self.chargen.is_some() {
                        self.chargen_field_mouse_down(element, action);
                    }
                }
                Notice::Up { element, .. } if self.chargen.is_some() => {
                    self.chargen_field_mouse_up(element);
                }
                Notice::DblClick { element, over, .. } if over => {
                    let row = self.screen.as_ref().and_then(|s| s.row_of(element));
                    if let Some(i) = row {
                        self.select_row(i);
                        self.enter_game();
                    }
                }
                // `widgets.md` §4.8's element message **0xA** — a Scrollbar
                // committed a position. On the creation screen that is the
                // profession page's attribute slider (§6.8), and answering it
                // is the whole of "dragging commits": before this the bar moved
                // under the cursor and nothing else on the page changed, which
                // is what the 56-second clip shows.
                Notice::Scrolled { element, param, .. } => {
                    if self.chargen.is_some() {
                        self.chargen_scrolled(element, param);
                    }
                }
                // `widgets.md` §4.4.3: a ghosted Button's release is no click.
                Notice::Click {
                    element,
                    over,
                    ghosted: false,
                    ..
                } if over => {
                    // Item LS2 — `gmDataPatchUI::ListenToElementMessage`: Cancel (element
                    // message 1) → EPILOGUE (§3.4, §3.6.6 item 6).
                    if let Some(d) = self.datapatch.as_ref() {
                        if d.mgr.elements[element].desc.element_id == crate::play::datapatch::CANCEL
                        {
                            self.flow.queue_ui_mode(mode::EPILOGUE);
                        }
                        continue;
                    }
                    // Item NW2 — `gmDisconnectedUI::ListenToElementMessage` (§3.4.2): "Quit
                    // Game" (element message 1) → EPILOGUE, the only way off the screen.
                    if let Some(d) = self.disconnected.as_ref() {
                        if d.mgr.elements[element].desc.element_id
                            == crate::play::disconnected::QUIT_GAME
                        {
                            self.flow.queue_ui_mode(mode::EPILOGUE);
                        }
                        continue;
                    }
                    // §6's element handler, when the creation screen is up.
                    if self.chargen.is_some() {
                        self.chargen_click(element);
                        continue;
                    }
                    // (A character row's click: no arm — the list selected it on the PRESS,
                    // `frontend.md` §5.2's message 4; item LISTSEL1.)
                    if self
                        .screen
                        .as_ref()
                        .and_then(|s| s.row_of(element))
                        .is_some()
                    {
                        continue;
                    }
                    let id = self
                        .screen
                        .as_ref()
                        .map(|s| s.mgr.elements[element].desc.element_id);
                    match id {
                        Some(charselect::element::ENTER) => self.enter_game(),
                        Some(charselect::element::EXIT) => self.make_confirm_exit_dialog(),
                        Some(charselect::element::CREDITS) => {
                            self.flow.queue_ui_mode(mode::CREDITS);
                        }
                        Some(charselect::element::CREATE) => {
                            self.flow.queue_ui_mode(mode::CHARGEN);
                        }
                        // §5.2: RESTORE raises the please-wait and sends the
                        // **admin** `0xF7D9` on the CONTROL queue — there is no
                        // non-admin restore. DELETE raises the type-5 dialog
                        // and sends nothing until a word is typed into it.
                        Some(charselect::element::RESTORE) => self.restore_character(),
                        Some(charselect::element::DELETE) => {
                            self.make_delete_character_confirmation_dialog()
                        }
                        _ => {}
                    }
                }
                _ => {}
            }
        }
    }

    /// The two text fields on the pre-world screens — §6.12's name entry and
    /// §5.2's type-5 delete confirmation. Returns whether the key was taken.
    ///
    /// **§6.12's length rule is the one thing here that is not obvious**: the
    /// entry commits only if its buffer length is at most `0x21`, and that
    /// length **includes the terminator**, so the limit is 32 characters. A
    /// longer entry is *reverted to the stored name* and refused with
    /// `ID_CharGen_NameTooLong` — it does not truncate.
    pub fn type_into_field(&mut self, key: FieldKey) -> bool {
        // The type-5 dialog's field 0x2C takes keys only while it holds the focus (`widgets.md`
        // §4.5.4 item 1; item POP6): a character through the shared field body's
        // `CharacterHandler`. A key event's whole path is [`Frontend::delete_field_key`], run
        // first; Return / Escape act on the field, never dismiss the dialog (`framework.md`
        // §4.2.6).
        if let Some((ctx, _)) = self.delete_context {
            if crate::play::dialogfield::focused(&self.dialogs, ctx) {
                if let FieldKey::Char(c) = key {
                    let now = self.clock.timer.cur_time();
                    let edit = &mut self.delete_edit;
                    crate::play::dialogfield::character(
                        &mut self.ui,
                        &mut self.dialogs,
                        ctx,
                        edit,
                        c,
                        now,
                    );
                    if let Some(f) = crate::play::dialogfield::field_of(&self.dialogs, ctx) {
                        crate::play::dialogfield::write(&self.ui, &mut self.dialogs, ctx, f, edit);
                    }
                }
                return true;
            }
        }
        // §6.8 (item CG1): the profession page's value Text while it has the focus. Typing
        // edits the text (messages 0x12 / 0x44) and the bar tracks it; nothing commits until
        // the focus leaves. No input filter (§6.8: retail's `NumberInputFilter` sits on the
        // name label, not this field).
        let (shift, now) = (self.shift, self.clock.timer.cur_time());
        if let Some(edit) = self.chargen.as_mut().and_then(|c| c.attr_edit.as_mut()) {
            let reaches = matches!(key, FieldKey::Char(c) if edit.edit.inserts(c).is_some());
            let e = edit.element;
            if !creator_edit_key(&mut edit.edit, &mut edit.draft, key, shift, now) {
                return false;
            }
            self.chargen_field_caret_moved(e, true);
            if reaches {
                self.chargen_field_typed_at_end(e, true);
            }
            self.chargen_repaint();
            return true;
        }
        // §6.12: the name field, and only on the summary page — it is the one
        // editable field in the whole wizard, and `Update()` gives it focus.
        let on_summary = self
            .chargen
            .as_ref()
            .is_some_and(|c| c.shell.page == chargen::progress::SUMMARY);
        if !on_summary {
            return false;
        }
        let name_field = {
            let Some(c) = &mut self.chargen else {
                return false;
            };
            let reaches = matches!(key, FieldKey::Char(ch) if c.name_edit.inserts(ch).is_some());
            // Nothing in §6.12 binds Enter to Finish; the Finish button is
            // the only path, so Enter is not invented into one.
            if !creator_edit_key(&mut c.name_edit, &mut c.name_draft, key, shift, now) {
                return false;
            }
            c.mgr
                .get_element(chargen::summary::NAME)
                .map(|e| (e, reaches))
        };
        // `CharacterHandler` steps 4–5 (§4.5.4 item 5) before its step-6 `0x12` (the page's
        // latch / refusal, `chargen_name_edited`).
        if let Some((e, reaches)) = name_field {
            self.chargen_field_caret_moved(e, false);
            if reaches {
                self.chargen_field_typed_at_end(e, false);
            }
        }
        self.chargen_name_edited();
        true
    }

    /// `SetCursorPosition` step 4 (`widgets.md` §4.5.4 item 4) on the creator's edit Text `e`
    /// (U187 → item UIRES1): a caret not in view on an editable Text → `ScrollToPosition(caret)`.
    /// Every caret change ends here — the `MoveCursor` arms, Delete / Backspace, the mouse
    /// edges, an insertion's own move, and Paste's closing scroll (item 6).
    fn chargen_field_caret_moved(&mut self, e: usize, is_attr: bool) {
        let Some(c) = self.chargen.as_mut() else {
            return;
        };
        let (text, caret) = match c.attr_edit.as_ref() {
            Some(a) if is_attr => (a.draft.clone(), a.edit.cursor),
            _ => (c.name_draft.clone(), c.name_edit.cursor),
        };
        if !self
            .ui
            .text_position_in_view_in(&mut c.mgr, e, &text, caret)
        {
            self.ui
                .text_scroll_to_position_in(&mut c.mgr, e, &text, caret);
        }
    }

    /// `CharacterHandler` step 5 (§4.5.4 item 5): after an insertion, a caret at the glyph
    /// count → `ScrollToPosition(count)` — typing at the end keeps the end in view.
    fn chargen_field_typed_at_end(&mut self, e: usize, is_attr: bool) {
        let Some(c) = self.chargen.as_mut() else {
            return;
        };
        let (text, caret) = match c.attr_edit.as_ref() {
            Some(a) if is_attr => (a.draft.clone(), a.edit.cursor),
            _ => (c.name_draft.clone(), c.name_edit.cursor),
        };
        if caret == text.chars().count() {
            self.ui
                .text_scroll_to_position_in(&mut c.mgr, e, &text, caret);
        }
    }

    /// §6.12's rules after any edit of the name field (the character path, the map-7/8
    /// actions — item PS1): the "a name was entered" latch, the 32-character refusal (the
    /// text reverted to the stored name, not truncated), else the name stored; repaint.
    fn chargen_name_edited(&mut self) {
        let mut too_long = false;
        {
            let Some(c) = &mut self.chargen else {
                return;
            };
            // The page latches "a name was entered" on any edit — the FIRST of
            // `DoFinish`'s two refusals is this latch, not emptiness.
            c.name_entered = true;
            if c.name_draft.chars().count() > ac_character::chargen::NAME_MAX_CHARS {
                // Reverted to the stored name, not truncated.
                c.name_draft = c.shell.state.name.clone();
                too_long = true;
            } else {
                c.shell.state.name = c.name_draft.clone();
            }
        }
        if too_long {
            let text = CharGen::text(&self.ui, "ID_CharGen_NameTooLong");
            println!("CharGen: {text}");
            self.make_name_limit_dialog(text);
        }
        self.chargen_repaint();
    }

    /// The creator's edit Text that holds the keyboard now (item PS1): §6.8's value Text while
    /// it edits, else §6.12's name field while it has the focus on the Summary page.
    /// `(element, is the value Text)`.
    fn creator_focused_field(&self) -> Option<(usize, bool)> {
        let c = self.chargen.as_ref()?;
        if let Some(a) = &c.attr_edit {
            return Some((a.element, true));
        }
        let f = c.mgr.get_element(chargen::summary::NAME)?;
        (c.shell.page == chargen::progress::SUMMARY && c.mgr.focus() == Some(f))
            .then_some((f, false))
    }

    /// The Text `e` of the creator's tree, a bool property by spelling.
    fn creator_text_bool(&self, e: usize, spelling: &[u8]) -> bool {
        let Some(c) = self.chargen.as_ref() else {
            return false;
        };
        self.ui
            .mp
            .name_id(spelling)
            .and_then(|n| c.mgr.elements[e].inq_property(n).cloned())
            .is_some_and(|v| matches!(v, PropValue::Bool(true)))
    }

    /// **Item PS1 (U130)** — `widgets.md` §4.5.4 items 1–13 on the creator's focused edit
    /// Text: a key press is matched against the Text's two input maps, `EditControls` (7) and
    /// `CopyAndPasteControls` (8) of the live key map — the same walk the game's fields take
    /// (`App::edit_control_key`) — and the action goes to `UIElement_Text::OnAction` over the
    /// field's line records (the arrows, Home / End, Delete, Backspace, copy / cut / paste).
    /// Answers whether the key was one of them; characters stay `CharacterHandler`'s
    /// ([`Frontend::type_into_field`]). [DERIVED — item FX7: an OS auto-repeat is not a press here,
    /// and the type-4 actions' client-clock repeat (`framework.md` §3.11.7, item KR1) is not run
    /// on the pre-world screens, as the Save As field reads it.]
    pub fn creator_edit_control_key(&mut self, event: &winit::event::KeyEvent) -> bool {
        if event.repeat || event.state != ElementState::Pressed {
            return false;
        }
        let Some((e, is_attr)) = self.creator_focused_field() else {
            return false;
        };
        let dik = match event.physical_key {
            PhysicalKey::Code(c) => crate::play::input::dik_of(c),
            _ => None,
        };
        let Some(dik) = dik else {
            return false;
        };
        let meta = self.pre_world_key_meta();
        let Some((_, id)) = ac_ui::keymap::walk(
            &self.ui.keymap,
            &[
                ac_ui::edit::EDIT_CONTROLS,
                ac_ui::edit::COPY_AND_PASTE_CONTROLS,
            ],
            ac_dat::keymap::ControlSpec::new(0, 0, dik),
            meta,
            ac_ui::keymap::activation::DOWN,
            true,
        ) else {
            return false;
        };
        let lfa = self.creator_text_bool(e, b"UICore_Text_lose_focus_on_acceptinput");
        let lfe = self.creator_text_bool(e, b"UICore_Text_lose_focus_on_escape");
        let (shift, now) = (self.shift, self.clock.timer.cur_time());
        let Some(c) = &self.chargen else {
            return false;
        };
        let draft = match &c.attr_edit {
            Some(a) if is_attr => a.draft.clone(),
            _ => c.name_draft.clone(),
        };
        let Some((list, h_just, box_w)) = self.ui.text_glyph_lines_in(&c.mgr, e, &draft) else {
            return false;
        };
        let lines = ac_ui::edit::Lines {
            list: &list,
            h_just,
            box_w,
        };
        let Some(c) = &mut self.chargen else {
            return false;
        };
        let (edit, text) = match c.attr_edit.as_mut() {
            Some(a) if is_attr => (&mut a.edit, &mut a.draft),
            _ => (&mut c.name_edit, &mut c.name_draft),
        };
        use ac_ui::edit::ActionOutcome as O;
        let mut pasted = None;
        match edit.on_action(id, text, &lines, shift, lfa, lfe, now) {
            O::NotMine => return false,
            O::ToClipboard(clip) => {
                if let Some(g) = self.gfx.as_ref() {
                    crate::play::win32::send_string_to_clipboard(&g.window, &clip);
                }
            }
            O::Paste => {
                let clip = self
                    .gfx
                    .as_ref()
                    .and_then(|g| crate::play::win32::get_string_from_clipboard(&g.window));
                if let Some(clip) = clip {
                    pasted = edit.paste_begin(text, &clip, now);
                }
            }
            O::RelinquishFocus => {
                if is_attr {
                    self.chargen_commit_attr_edit();
                } else {
                    c.mgr.set_focus(None);
                }
            }
            O::Page(_) | O::Done => {}
        }
        // Every arm ends in `SetCursorPosition` (item 3): its step 4, the in-view scroll.
        self.chargen_field_caret_moved(e, is_attr);
        if is_attr {
            self.chargen_repaint();
        } else {
            self.chargen_name_edited();
        }
        // `Paste` (§4.5.4 item 6, item TEXT2): after `DeleteSelection`, **each character
        // through `CharacterHandler`** — the same path a typed key takes, so the page hears
        // its `0x12` per character (§6.8's bar, §6.12's latch and 32-character refusal);
        // then the caret is scrolled into view (item UIRES1).
        if let Some(p) = pasted {
            for ch in p.chars() {
                self.type_into_field(FieldKey::Char(ch));
            }
            self.chargen_field_caret_moved(e, is_attr);
        }
        true
    }

    /// `widgets.md` §4.5.4 item 9 on the creator's edit Texts (item PS1): the press —
    /// `Scrollable::MouseDown`'s focus (the value Text's focus gain selects all, §6.8, and
    /// stops there), then for `SelectLeft` the caret: `DeterminePositionFromXY` and
    /// `mouse_down` (the band's anchor, the drag bit).
    pub fn chargen_field_mouse_down(&mut self, element: usize, action: u32) {
        let was = self.creator_focused_field();
        if self.chargen_focus_attr_value(element) && was.map(|w| w.0) != Some(element) {
            return;
        }
        let Some((e, is_attr)) = self.creator_focused_field() else {
            return;
        };
        if e != element || action != ac_ui::input::SELECT_LEFT {
            return;
        }
        self.chargen_field_caret(e, is_attr, CaretEdge::Down);
    }

    /// Item 10: the capture's `MouseMove` — with the drag bit the caret follows the pointer.
    pub fn chargen_field_mouse_move(&mut self, element: usize) {
        if let Some((e, is_attr)) = self.creator_focused_field() {
            if e == element {
                self.chargen_field_caret(e, is_attr, CaretEdge::Move);
            }
        }
    }

    /// Item 12: the release — through the door while dragging, then the drag bit clears.
    pub fn chargen_field_mouse_up(&mut self, element: usize) {
        if let Some((e, is_attr)) = self.creator_focused_field() {
            if e == element {
                self.chargen_field_caret(e, is_attr, CaretEdge::Up);
            }
        }
    }

    fn chargen_field_caret(&mut self, e: usize, is_attr: bool, edge: CaretEdge) {
        let (x, y) = self.cursor;
        let (shift, now) = (self.shift, self.clock.timer.cur_time());
        let Some(c) = &self.chargen else { return };
        let draft = match &c.attr_edit {
            Some(a) if is_attr => a.draft.clone(),
            _ => c.name_draft.clone(),
        };
        let dragging = match &c.attr_edit {
            Some(a) if is_attr => a.edit.dragging,
            _ => c.name_edit.dragging,
        };
        if edge != CaretEdge::Down && !dragging {
            return;
        }
        let pos = self.ui.text_position_from_xy_in(&c.mgr, e, &draft, x, y);
        let count = draft.chars().count();
        let Some(c) = &mut self.chargen else { return };
        let edit = match c.attr_edit.as_mut() {
            Some(a) if is_attr => &mut a.edit,
            _ => &mut c.name_edit,
        };
        match edge {
            CaretEdge::Down => {
                if let Some(p) = pos {
                    edit.mouse_down(p, shift, count, now);
                }
            }
            CaretEdge::Move => {
                if let Some(p) = pos {
                    edit.mouse_move(p, shift, count, now);
                }
            }
            CaretEdge::Up => {
                edit.mouse_up(pos, shift, count, now);
            }
        }
        c.mgr.make_root_dirty_here(e);
        // Each edge's `SetCursorPosition` → step 4 (item UIRES1).
        self.chargen_field_caret_moved(e, is_attr);
        self.chargen_repaint();
    }

    /// `gmCharGenMainUI::RecvNotice_CharGenVerificationResponse` (§6.5).
    ///
    /// **The wire code is not the notice.** §3.21.1's handler collapses 5 and
    /// 6 onto `CORRUPT` and maps everything unknown to `UNDEF`, so the code is
    /// run through `verification_notice` rather than switched on. Every arm but
    /// `OK` does the same two things — slot ← −1, verification ← UNDEF — which
    /// is what lets the player fix the name and press Finish again.
    pub fn recv_char_gen_verification(
        &mut self,
        code: u32,
        identity: Option<ac_proto::inbound::CharacterIdentity>,
    ) {
        use ac_proto::chargen::verification as v;
        let notice = ac_proto::chargen::verification_notice(code);
        self.close_wait_dialog();
        if self.chargen.is_none() {
            // §6.5: the SELECTION screen answers the same notice with its own
            // strings, through `SetErrorMsg` — and §5.2.1 shows what for: all
            // three of its sentences end *"…can not be restored"*. **This is
            // the RESTORE answer**, and until 2026-09-09 this arm printed
            // *"…arrived with no creation screen up"* and returned, which is
            // why a restored row stayed red at the end of the list until
            // relaunch.
            //
            // The OK arm does nothing HERE by design: the set amendment is the
            // session's (`Session::on_blob`, §3.21.1's "unpack it over the
            // identity at the char-gen slot"), and the `Event::CharacterSet`
            // it raises in the same step is what rebuilds the list. Two writers
            // on one list is the second-source-of-truth failure A2.2c already
            // paid for.
            self.recv_char_gen_verification_on_selection(code, notice);
            return;
        }
        let c = self.chargen.as_mut().expect("checked one line up");
        if notice == v::OK {
            // §6.5: the state is cleared and the LAST step of creation is armed.
            // The identity is NOT what enters the world — the name match in the
            // next set is — but it IS what goes into the set.
            c.verification = v::UNDEF;
            c.awaiting_char_set_for_login = true;
            let name = identity
                .as_ref()
                .map(|i| i.name.text().into_owned())
                .unwrap_or_else(|| c.shell.state.name.clone());
            // §6.5's LAST step is armed, and nothing else happens here: the
            // set amendment and the character-set notice are the SESSION's,
            // where the received set lives, so the `Event::CharacterSet` that
            // arrives in this same step is what runs the name match.
            println!("CharGen: created {name:?} — waiting for the amended set (§6.5)");
            return;
        }
        // Every failure arm: slot ← −1, verification ← UNDEF.
        c.shell.state.slot = -1;
        c.verification = v::UNDEF;
        let key = match notice {
            v::NAME_IN_USE => "ID_Character_Err_NameReserved",
            v::NAME_BANNED => "ID_Character_Err_NameBanned",
            v::ADMIN_PRIVILEGE_DENIED => "ID_Character_Err_NameAdminDenied",
            // 5 AND 6 land here — two wire codes, one outcome.
            _ => "ID_Character_Err_NameDBDown",
        };
        let text = CharGen::text(&self.ui, key);
        println!("CharGen: create refused — wire code {code} -> notice {notice} ({key})");
        // §6.5: the creation screen routes these through its OWN error dialog,
        // with its own string set — not the selection screen's `SetErrorMsg`.
        // §6.18.1: the refused-create MessageDialog — OK only, modal, latched (item CG3).
        self.make_chargen_message_dialog(
            if text.is_empty() {
                format!("The server refused the name (code {code}).")
            } else {
                text
            },
            true,
        );
    }

    /// `gmCharacterManagementUI::RecvNotice_CharGenVerificationResponse`
    /// (§6.5) — the SELECTION screen's arm of the same notice, which is the
    /// arm a **restore** takes.
    ///
    /// §6.5 reads the retail body as a `SUB 3 / JZ`, `SUB 2 / JZ`, `DEC / JNZ`
    /// ladder handling notices **3, 5 and 6**, each loading its own string
    /// global, *"and only the first two can ever arrive"* — the posted set is
    /// closed at `{0, 1, 3, 4, 5, 7}` and nothing posts `DATABASE_DOWN`. So the
    /// third arm is carried for fidelity and never expected, and notices 1, 4
    /// and 7 fall out of the ladder with **no message at all**: a restore that
    /// is refused for admin privilege says nothing on this screen, and that
    /// silence is retail's, not an omission here.
    ///
    /// The message goes through the same `SetErrorMsg` a `QueueUIModeWithError` swap's
    /// step 6 calls — [`Frontend::char_management_set_error_msg`], a modal OK box.
    pub fn recv_char_gen_verification_on_selection(&mut self, code: u32, notice: u32) {
        use ac_proto::chargen::verification as v;
        let key = match notice {
            v::NAME_IN_USE => Some(CHARACTER_MANAGEMENT_CG_NAME_IN_USE),
            v::CORRUPT => Some(CHARACTER_MANAGEMENT_CG_CORRUPT),
            _ => None,
        };
        if notice == v::OK {
            // The set amendment already happened in the session; this line is
            // the client saying which mechanism ran, because "nothing visible
            // changed" and "the answer was dropped" look identical otherwise.
            println!(
                "CharGenVerificationResponse code {code} -> OK on the selection screen \
                 (§3.21.1: the identity is unpacked OVER the row at the char-gen slot; \
                 the list repaints off the notice the session raised)"
            );
            return;
        }
        let text = key.map(|k| {
            self.ui
                .strings
                .get_named(chargen::heritage::STRINGS, k)
                .map(|e| e.render(|_| None))
                .unwrap_or_default()
        });
        match text {
            Some(t) if !t.is_empty() => {
                println!("Restore refused — wire code {code} -> notice {notice}: {t}");
                self.char_management_set_error_msg(t);
            }
            _ => println!(
                "CharGenVerificationResponse code {code} -> notice {notice}: \
                 no sentence on this screen (§6.5's ladder handles 3, 5 and 6 only)"
            ),
        }
    }

    /// Item ENT1 — `--enter NAME`: on the FIRST list the selection screen builds, select the
    /// named row and press ENTER — through the screen's own `EnterGame`, so the entering-world
    /// dialog, the `0xF657` and every later edge (back to the list on a log-off, a second pick,
    /// the quit) are the screen's. The name is held until BOTH the screen and a set exist (the
    /// set arrives on DATAPATCH, the screen is built two modes later), then consumed on its
    /// first try: a name the list does not carry is said once and the screen is left to the
    /// player. The match is `pick_character`'s (exact, else `+` and case ignored).
    fn auto_enter_once(&mut self) {
        if self.auto_enter.is_none() || self.screen.is_none() {
            return;
        }
        let Some(cs) = self.flow.persistant().char_set().cloned() else {
            return;
        };
        let Some(want) = self.auto_enter.take() else {
            return;
        };
        match crate::play::net::pick_character(&cs, Some(&want)) {
            Ok((gid, name)) => {
                let on_list = self
                    .screen
                    .as_mut()
                    .and_then(|s| s.list.select_gid(gid))
                    .is_some();
                if on_list {
                    println!("--enter: {name:?} selected on the list; EnterGame");
                    // The press this stands in for is an input event: it stamps
                    // `m_ttLastInputEvent` (item FX6 / LO4) as the Enter click would, else the
                    // world measures its idle log-off from the process's 0 and leaves at once.
                    self.clock.stamp_input();
                    self.enter_game();
                } else {
                    println!(
                        "--enter: {name:?} is in the set but not on the list -- left to the player"
                    );
                }
            }
            Err(e) => println!("--enter: {e} -- left to the player"),
        }
    }

    /// §6.5's last step, run on every `CharacterSet` arrival while
    /// `m_bAwaitingCharSetForLogin` is set.
    ///
    /// It walks the arriving set and, **for each non-greyed identity**,
    /// compares its name against the char-gen state's **case-insensitively**;
    /// on a match with a non-zero gid it enters the world as it, and if no row
    /// matches it gives up and goes to the selection screen.
    ///
    /// **The new character's gid is never handed back to the creation screen
    /// directly** — this name match is how it is recovered.
    pub fn enter_created_character(&mut self, cs: &CharacterSet) {
        let want = match &self.chargen {
            Some(c) if c.awaiting_char_set_for_login => c.shell.state.name.clone(),
            _ => return,
        };
        let found = cs
            .characters
            .iter()
            .filter(|i| i.seconds_greyed_out == 0)
            .find(|i| i.name.text().eq_ignore_ascii_case(&want))
            .filter(|i| i.gid.0 != 0);
        match found {
            Some(i) => {
                println!(
                    "CharGen: the new character {:?} is in the set at {:#010x} — entering",
                    want, i.gid.0
                );
                if let Some(c) = &mut self.chargen {
                    c.awaiting_char_set_for_login = false;
                }
                self.flow.persistant_mut().selected_avatar = Some(i.gid);
                match self.session.select_character(i.gid) {
                    Ok(step) => {
                        self.entering_created = true;
                        if let Err(e) = send_step(&self.socket, &step) {
                            self.fatal = Some(e);
                        }
                    }
                    Err(e) => self.fatal = Some(format!("select_character: {e:?}")),
                }
            }
            None => {
                // §6.5's own else: no row matched, so the screen gives up on
                // entering and hands back to the list rather than waiting for a
                // set that will never name it.
                println!("CharGen: no row in the set matches {want:?} — back to the list");
                if let Some(c) = &mut self.chargen {
                    c.awaiting_char_set_for_login = false;
                }
                self.flow.queue_ui_mode(mode::CHARACTERMANAGEMENT);
            }
        }
    }

    /// §5.2's RESTORE arm: the please-wait dialog, then
    /// `CPlayerSystem::RestoreCharacter(gid)` — **the admin `0xF7D9` on the
    /// CONTROL queue**, which is the one message of its band not on logon.
    ///
    /// The row it restores is a **greyed** one: §5.3's `UpdateButtons` shows
    /// RESTORE only when the selected row is pending delete, and Delete
    /// otherwise, so the two are never both live.
    pub fn restore_character(&mut self) {
        let Some(gid) = self.screen.as_ref().and_then(|s| s.list.selected_gid()) else {
            return;
        };
        match self.session.restore_character(gid) {
            Ok(step) => {
                // §5.2's row: the please-wait dialog, then `RestoreCharacter` (item POP8).
                let w = self.please_wait_text();
                self.make_wait_dialog(w);
                println!("Restore: 0xF7D9 ({:#010x}) on the control queue", gid.0);
                if let Err(e) = send_step(&self.socket, &step) {
                    self.fatal = Some(e);
                }
            }
            Err(e) => println!("Restore refused locally: {e:?}"),
        }
    }

    /// §5.2's DELETE arm: `MakeDeleteCharacterConfirmationDialog`, a **type-5
    /// ConfirmationTextInputDialog** that makes you type a word.
    ///
    /// Nothing is sent here. The send is `close_delete_character_dialog`'s,
    /// and only if what was typed matches the string table's own word.
    pub fn make_delete_character_confirmation_dialog(&mut self) {
        if self.delete_context.is_some() {
            return;
        }
        let Some(gid) = self.screen.as_ref().and_then(|s| s.list.selected_gid()) else {
            return;
        };
        let name = self
            .screen
            .as_ref()
            .and_then(|s| s.list.selected_name())
            .unwrap_or("?")
            .to_string();
        let word = self.delete_confirmation_word();
        // §5.2.1: the dialog's sentence is its own key — two fragments around
        // one variable slot, the character's name. Retail's reads
        // *"WARNING! <name> will be deleted. …type 'DELETE' in the box below…"*.
        let text = self
            .ui
            .strings
            .get_named(chargen::heritage::STRINGS, DELETE_CHARACTER_CONFIRMATION)
            .map(|e| e.render(|_| Some(name.clone())))
            .filter(|t| !t.is_empty())
            .unwrap_or_else(|| format!("Delete {name}? Type {word:?} to confirm."));
        // §5.2.0 fact 5 (A·R514): `MakeDeleteCharacterConfirmationDialog` has
        // `MakeConfirmExitDialog`'s shape — latch `+0xC4` first, type 5, **modal**, queue 2, no
        // topmost. Modal: a press beside the box lands on the dialog's own full-screen root,
        // never on the selection screen (`framework.md` §3.14.1.1 item 5; POP6's
        // `dialog_root_at` / `dialog_hit`). Item POP7.
        let req = ac_ui::dialog::DialogRequest {
            dialog_type: ac_ui::dialog::TYPE_CONFIRM_TEXT_INPUT,
            queue: ac_ui::dialog::DEFAULT_QUEUE,
            topmost: false,
            modal: true,
            text,
            yes_label: None,
            no_label: None,
            items: Vec::new(),
        };
        if let Some(ctx) = self.make_latched_dialog(req, "delete confirmation") {
            // §4.2.3 / §3.14.1.1 item 5: field 0x2C is `focus_on_show` — it takes the manager's
            // focus in the root's show walk — and §4.2.4's `SetData` `Activate`s it (+0xFC,
            // delegating to the dialog root, already active). Item POP6.
            self.delete_edit = crate::play::dialogfield::shown(&self.ui, &mut self.dialogs, ctx)
                .unwrap_or_default();
            self.delete_blink_period = f64::from(crate::play::win32::caret_blink_time_ms()) * 0.001;
            self.delete_context = Some((ctx, gid));
            println!("Delete: confirm {name:?} by typing the string table's word");
        }
    }

    /// The display the dialog layer lays out against — whichever pre-world
    /// screen is up, and 800×600 if neither is.
    pub fn dialog_display(&self) -> (i32, i32) {
        match (self.screen.as_ref(), self.chargen.as_ref()) {
            (Some(s), _) => s.mgr.display(),
            (None, Some(c)) => c.mgr.display(),
            _ => (PREWORLD_SIZE.0 as i32, PREWORLD_SIZE.1 as i32),
        }
    }

    /// One dialog of `req`, latched into `slot` — the shape all four of A2.2c's
    /// share with §5.2's exit confirmation.
    pub fn make_latched_dialog(
        &mut self,
        req: ac_ui::dialog::DialogRequest,
        what: &str,
    ) -> Option<u32> {
        let display = self.dialog_display();
        let before = self.open_dialog_contexts();
        let made = self.dialogs.make(&self.ui.set, display, req);
        self.dialog_roots_changed(&before);
        match made {
            Ok(ctx) => {
                self.ui.fit_dialog(&mut self.dialogs, ctx);
                Some(ctx)
            }
            Err(e) => {
                println!("{what} dialog: {e:?}");
                None
            }
        }
    }

    /// `MakePleaseWaitDialog` (`frontend.md` §5.2.0a, A·R515): the selection screen's
    /// please-wait for a delete or a restore. Latched on `+0xC8` (non-zero → nothing built);
    /// type 2, **modal**, the default **queue 2**, never topmost — no `0x9E` wait key and no
    /// `0xC6` duration, so no button, no key and no expiry: **no timeout** (§5.2.2 — the
    /// request stamp is write-only) and no user close. Was non-queued, non-modal (item POP8).
    pub fn make_wait_dialog(&mut self, text: impl Into<String>) {
        if self.wait_context.is_some() {
            return;
        }
        let req = ac_ui::dialog::DialogRequest::wait(text).modal();
        self.wait_context = self.make_latched_dialog(req, "please-wait");
    }

    /// `MakeEnteringWorldDialog` (`ui/frontend.md` §5.2.0a / §5.2.0b, A·R516; item POP9): from
    /// `EnterGame` only — the ENTER button's message 1 and a row's double-click `0x1A`, on a
    /// selected, not-greyed row — and BEFORE `LogOnCharacter` sends. Latched on `+0xCC`
    /// (non-zero → nothing built); type 2 WaitDialog (layout `0x2100003C` element `0x31`),
    /// **modal**, the default **queue 2**, never topmost; the text is
    /// `ID_Character_EnteringWorld` (*"Entering World"*, table `0x23000002`, nothing
    /// substituted); no `0x9E` wait key and no `0xC6` duration — no button, no key, no expiry,
    /// and **no client-side timer or watchdog may be added**. Only the destructor closes it (the
    /// swap's teardown: GAMEPLAY, the refused-`0xF659` rebuild, DISCONNECTED); a character list
    /// arriving meanwhile leaves it up (`Update` closes `+0xC8` only).
    pub fn make_entering_world_dialog(&mut self) {
        if self.entering_context.is_some() {
            return;
        }
        let text = self.pregame_text(CHARACTER_ENTERING_WORLD);
        let req = ac_ui::dialog::DialogRequest::wait(text).modal();
        self.entering_context = self.make_latched_dialog(req, "entering-world");
    }

    /// A pre-world key rendered as `StringInfo::GetString` renders it (§5.2.1's table enum
    /// `0x10000002` = STRING_TABLE `0x23000002`, no variables): the entry's text, or — for a
    /// key the table does not hold — `dat/stringmeta.md` §3.1.1's
    /// `<string table error; token: 0x%08X tableDID: 0x%08X>` placeholder with the key's
    /// `compute_str_hash` and the table DID, which is what the accessor returns untested.
    /// §3.4.1's `0x11` OLD_CHARACTER is the pre-world case that reaches the placeholder. Item POP9.
    pub fn pregame_text(&self, key: &str) -> String {
        let table = self.ui.pregame_strings;
        match self.ui.strings.get_named(table, key) {
            Some(e) => e.render(|_| None),
            None => ac_dat::stringmeta::error_placeholder(
                ac_dat::stringtable::compute_str_hash(key.as_bytes()),
                table,
            ),
        }
    }

    /// §5.2.1's *"Please Wait"*, out of the pre-world table.
    pub fn please_wait_text(&self) -> String {
        self.ui
            .strings
            .get_named(chargen::heritage::STRINGS, CHARACTER_MANAGEMENT_PLEASE_WAIT)
            .map(|e| e.render(|_| None))
            .unwrap_or_default()
    }

    /// `CloseDialog(+0xC8)` and the latch zeroed (`frontend.md` §5.2.0a): from `Update` on a
    /// character-list arrival ([`Self::update_char_management`]), from
    /// `RecvNotice_CharGenVerificationResponse` (its first act), and from the destructor — the
    /// only three. Through the shared close body, so the close's `OpenNextDialog(2)` opens what
    /// waited behind it (an exit confirmation Escape queued there) — item POP8.
    pub fn close_wait_dialog(&mut self) {
        if let Some(ctx) = self.wait_context.take() {
            crate::play::hud::close_dialog(self, ctx, ac_ui::dialog::DialogResult::No);
        }
    }

    /// `~gmCharacterManagementUI`'s five closes (`ui/frontend.md` §5.2.0b (5) step 2, A·R517 `[L]`;
    /// item POP10): `CloseDialog(latch)` then `latch := 0`, in the fixed order error `+0xBC`, exit
    /// `+0xC0`, delete `+0xC4`, please-wait `+0xC8`, entering-world `+0xCC` — with the screen still
    /// installed, so [`Self::close_dialog_notice`] hears every close (step 3: a type-1 close reads
    /// no `0x92`, so no EPILOGUE; types 2 / 3 clear their latch). Each goes through POP8's one body,
    /// so a current dialog's close pops and builds what waited behind it on this dying screen
    /// (never drawn: no frame runs inside the destructor). A zero or stale latch closes nothing.
    /// A latch whose dialog is still WAITING (an exit confirmation behind the delete box /
    /// please-wait / entering-world; an error box behind the exit confirmation) is where retail
    /// FAULTS (§5.2.0b (5): data `0x5FC` read before the id test); the shared body's waiting arm
    /// is the declared continuation — dropped with no notice, dequeued — the same one the
    /// in-world closes take (`panels.md` §6.19.1 (g); items POP10 / POP11). The latch is zeroed
    /// after, like the other four; `Reset` empties what is left.
    fn char_management_destructor_closes(&mut self) {
        for latch in 0..5 {
            let ctx = match latch {
                0 => self.screen.as_ref().and_then(|s| s.error_dialog_context),
                1 => self.exit_context,
                2 => self.delete_context.map(|(c, _)| c),
                3 => self.wait_context,
                _ => self.entering_context,
            };
            if let Some(ctx) = ctx {
                crate::play::hud::close_dialog(self, ctx, ac_ui::dialog::DialogResult::No);
            }
            match latch {
                0 => {
                    if let Some(s) = self.screen.as_mut() {
                        s.error_dialog_context = None;
                    }
                }
                1 => self.exit_context = None,
                2 => self.delete_context = None,
                3 => self.wait_context = None,
                _ => self.entering_context = None,
            }
        }
    }

    /// `gmCharacterManagementUI::SetErrorMsg` → `MakeErrorMessageDialog` (`ui/frontend.md` §3.4,
    /// A·R404, item FW2): no element of the screen shows the text. Nothing while the screen's
    /// latch `+0xBC` is set; else a type-3 Message dialog, modal, the default queue 2, the
    /// message its text — its context stored in the latch.
    pub fn char_management_set_error_msg(&mut self, text: String) {
        match &self.screen {
            Some(s) if s.error_dialog_context.is_none() => {}
            _ => return,
        }
        let req = ac_ui::dialog::DialogRequest::message(text).modal();
        let ctx = self.make_latched_dialog(req, "selection-screen error");
        if let Some(s) = &mut self.screen {
            s.error_dialog_context = ctx;
        }
    }

    /// `gmCGSummaryPage::DoNameLimitDialog` (§6.18.1 / §5.2.0b (4), A·R516; item POP9): a name
    /// over 32 characters (§6.12). Latched on the page's `+0x620` (first test, then the store);
    /// type **3** Message, **modal**, the default queue 2, one `MakeDialog`; the text is
    /// `ID_CharGen_NameTooLong`. Was a non-queued, non-modal MessageDialog on the refused-create
    /// latch.
    pub fn make_name_limit_dialog(&mut self, text: impl Into<String>) {
        if self.name_limit_context.is_some() {
            return;
        }
        let req = ac_ui::dialog::DialogRequest::message(text).modal();
        self.name_limit_context = self.make_latched_dialog(req, "name limit");
    }

    /// `MakeToDWarningDialog` (§6.7 / §6.11, §6.18.1 / §5.2.0b (4), A·R516; item POP9): the
    /// shell's Throne-of-Destiny gate — Viamontian on Heritage, Sanamar on Town. Latched on
    /// `+0x114`; type **3** Message, **modal**, the default queue 2, one `MakeDialog`; the text
    /// is `ID_CharGen_ToDRequiredWarning` (*"You must have the Throne of Destiny expansion pack
    /// to choose this option"*). Unreachable in retail and here alike — §5.5 sets the account's
    /// ToD flag unconditionally true (`charselect::ACCOUNT_HAS_THRONE_OF_DESTINY`); built as
    /// stated where it was a printed line.
    pub fn make_tod_warning_dialog(&mut self) {
        if self.chargen.is_none() || self.tod_context.is_some() {
            return;
        }
        let text = CharGen::text(&self.ui, "ID_CharGen_ToDRequiredWarning");
        let req = ac_ui::dialog::DialogRequest::message(text).modal();
        self.tod_context = self.make_latched_dialog(req, "ToD warning");
    }

    /// §6.18.1 (A·R337, item CG3): the creator's two MessageDialogs — type 3 (OK only), **modal**,
    /// the default queue. The no-name refusal has **no latch** (every refused Finish queues
    /// another); the refused-create error is latched (+0x108) and parented to the creator.
    pub fn make_chargen_message_dialog(&mut self, text: impl Into<String>, latched: bool) {
        let req = ac_ui::dialog::DialogRequest::message(text).modal();
        if !latched {
            let _ = self.make_latched_dialog(req, "no-name");
            return;
        }
        if self.message_context.is_some() {
            return;
        }
        self.message_context = self.make_latched_dialog(req, "create refused");
    }

    /// §6.4 step 3's `MakeCreditWarningDialog` — a confirmation whose Yes
    /// re-runs `DoFinish` with the warning suppressed.
    pub fn make_credit_warning_dialog(&mut self, text: impl Into<String>) {
        if self.credit_context.is_some() {
            return;
        }
        // §6.18.1: type 1, **modal**, the default queue, latched (+0x10C).
        let req = ac_ui::dialog::DialogRequest::confirmation(text).modal();
        self.credit_context = self.make_latched_dialog(req, "credit warning");
    }

    /// `SetProgressState` + the page's `Update()` (§6.2), and then the tree
    /// work that depends on what `Update` bound: the scrolled Texts' paper
    /// size (`widgets.md` §4.8). One call, so a new caller cannot get half of
    /// the repaint — which is how the three scrolled Texts came to have bars
    /// with no area in the first place.
    pub fn chargen_repaint(&mut self) {
        {
            let ui = &self.ui;
            let skills = &self.tables.skills;
            let Some(c) = &mut self.chargen else { return };
            c.repaint(ui, skills);
        }
        // `gmCGSummaryPage::Update`'s `TakeFocus` (§6.12.2 step 1) on the creator root while it
        // is not active only remembers (`framework.md` §3.14.1.1 item 4; item POP6).
        if self.root_activation.active != Some(PreworldRoot::Screen) {
            if let Some(f) = self.chargen.as_mut().and_then(|c| {
                let f = c.mgr.focus();
                c.mgr.set_focus(None);
                f
            }) {
                self.root_activation.remember(PreworldRoot::Screen, Some(f));
            }
        }
        self.chargen_sync_scrolled_texts();
    }

    /// `widgets.md` §4.8 for the creation screen's **scrolled Texts** — the
    /// half the "vertical scrollbar" fix did not reach.
    ///
    /// That fix was about the SCREEN: a notice moved the tree and nothing redrew it,
    /// so a working drag drew nothing. This is the other half, and
    /// it is about the TREE: three of the creator's Texts author
    /// `UICore_Scrollable_vertical_scrollbar` and nothing ever published a
    /// scroll AREA for them, so their bars had nothing to scroll — they drew,
    /// they took the gesture, and the body did not move. A ListBox gets its
    /// area for free from `listbox_set_items_from`, which is why the skills
    /// and summary LISTS scrolled and the heritage description
    /// (`0x100003C4`), the appearance description (`0x100003AB`) and the
    /// summary's right-hand how-to (`0x10000404`) did not.
    ///
    /// It is driven off the PROPERTY rather than off a list of three ids: a
    /// Text that names a bar is a scrollable, and asking the DAT cannot miss a
    /// fourth one. The measure itself is `ac_ui::draw::sync_text_scrollable`,
    /// shared with the gameplay HUD's examine body.
    pub fn chargen_sync_scrolled_texts(&mut self) {
        let Some(wp) = self.ui.wprops else { return };
        // Pass 1 — `ac_ui::draw::scrolled_texts`: which Texts author a bar,
        // what each will draw, in what style. Held immutably, because pass 2
        // has to borrow the font cache mutably.
        let want = match &self.chargen {
            Some(c) => {
                let ctx = DrawCtx {
                    origin: (0, 0),
                    text_props: TextProps::from_master(&self.ui.mp),
                    strings: Some(&self.ui.strings),
                    cell_chrome: None,
                    scopes: &chargen::SCOPES,
                    alpha_of: None,
                };
                ac_ui::draw::scrolled_texts(&c.mgr, &wp, &ctx, &ac_ui::binding::NoBindings)
            }
            None => return,
        };
        // Pass 2 — warm each font, then publish. A cold font measures (0, 0)
        // and the paper would come out one line tall whatever the body says.
        for ac_ui::draw::ScrolledText {
            element,
            style,
            spans,
        } in want
        {
            let Some(did) = style.font else { continue };
            let Some(atlas) = self.ui.font(did) else {
                continue;
            };
            let all: String = spans.iter().map(|(t, _)| t.as_str()).collect();
            let fb = ac_ui::text::fallback_for(&atlas, &all, |d| self.ui.font(d));
            let glyphs = ac_ui::text::GlyphFonts::new(&atlas, fb.as_deref());
            if let Some(c) = &mut self.chargen {
                ac_ui::draw::sync_text_scrollable(&mut c.mgr, &wp, element, &style, glyphs, &spans);
            }
        }
    }

    /// `gmCharGenMainUI::ListenToGlobalMessage` (§6.3.1) — the listener's table, which
    /// **no key feeds** (§6.3.1 CORRECTED, A·R514; item POP7): global message 1 is raised
    /// only for an action a live layer bound and the matched callback did not consume, and
    /// in the creator no shipped layer binds plain Escape (map 9's registrants are destroyed
    /// before the creator is built; `UICommands` exists only in a character session) or F1,
    /// while a focused editable Text consumes `0x27` itself. So retail's Escape in the
    /// creator does nothing and F1 does nothing; this body has no caller, as the spec's
    /// shape: the arms are the listener's, the absent producer is retail's.
    pub fn chargen_global_message(&mut self, action: u32) {
        match chargen::listen_to_global_message(action) {
            Some(chargen::Action::Exit) => self.chargen_do_exit(),
            Some(chargen::Action::ToggleHelp) => println!(
                "CharGen: ToggleHelp ({:#04x}) is not implemented",
                chargen::HELP_CLICK_ACTION
            ),
            // §6.3.1: "anything else — ignored, the body falls to its `RET`."
            _ => {}
        }
    }

    /// `gmCharGenMainUI::DoExit` (§6.3.1) — **and `DoExit` does not exit.**
    ///
    /// It is the one function the Exit button (`0x100003CA`) and *back* on
    /// Heritage reach — no key does (§6.3.1 CORRECTED, A·R514; item POP7) —
    /// and its whole body is: return if `m_uiExitContext` is already set (the
    /// latch), otherwise hash `ID_CharGen_ExitWarning` against table enum
    /// `0x10000002` and raise **one** `MakeDialogInCurrentUI`. It queues no UI
    /// mode and tears down no root — **the leave happens later**, in
    /// `RecvNotice_CloseDialog`, on the dialog's yes answer.
    ///
    /// This client used to queue `CHARACTERMANAGEMENT` here and from Escape,
    /// which threw away a half-built character on one keypress with no way
    /// back; then it routed Escape here, which retail never does.
    pub fn chargen_do_exit(&mut self) {
        if self.chargen.is_none() {
            return;
        }
        // The latch. A second press of Exit under an open warning changes nothing.
        if self.chargen_exit_context.is_some() {
            return;
        }
        let text = CharGen::text(&self.ui, chargen::EXIT_WARNING_KEY);
        if text.is_empty() {
            println!(
                "{} is not in STRING_TABLE {:#010x}; §6.3.1 says it is",
                chargen::EXIT_WARNING_KEY,
                chargen::heritage::STRINGS
            );
        }
        let req =
            ac_ui::dialog::DialogRequest::confirmation(text).queued_on(ac_ui::dialog::NON_QUEUED);
        self.chargen_exit_context = self.make_latched_dialog(req, "chargen exit warning");
        println!("CharGen: DoExit — the exit warning");
    }

    /// `audio/sound.md` §3.7.3 on the pre-world screens (item CG1): every Sound media a state
    /// entry ran in any of this screen's trees — the selection screen, the creator, the intro,
    /// the data-patch screen and each open dialog — played through the one UI-sound body
    /// ([`crate::play::sound::play_ui_sound`]) the gameplay HUD uses.
    /// `Device::Activate` / `Device::Deactivate` on the pre-world screens (`render/pipeline.md`
    /// §3.10.10 (4), item PP3): `m_bIsActiveApp` for `DoFrameSleep` (item FT7) and the sound
    /// manager's `PlaySound*` skip, and, windowed, Deactivate's arrow cursor — the App's
    /// [`crate::play::app::App::set_active_app`] for the same three readers.
    /// Full screen (§3.10.10 (5)(e), item FS2): the arrow-cursor call is skipped and retail's
    /// own code does nothing more; the D3D9 runtime's minimise / desktop mode / re-entered
    /// mode are [`crate::play::resolution::full_screen_deactivate`] /
    /// [`crate::play::resolution::full_screen_activate`].
    pub fn set_active_app(&mut self, active: bool) {
        self.device.set_active_app(active);
        if let Some(s) = self.ui.sound.as_mut() {
            s.active_app = active;
        }
        let full_screen = crate::play::win32::is_full_screen();
        if !active {
            if full_screen {
                if let Some(g) = &self.gfx {
                    crate::play::resolution::full_screen_deactivate(&g.window);
                }
            } else {
                crate::play::win32::set_arrow_cursor();
            }
        } else if full_screen {
            if let Some(g) = &self.gfx {
                crate::play::resolution::full_screen_activate(
                    &g.surface, &g.device, &g.queue, &g.back, &g.window,
                );
            }
        }
    }

    /// Item FS2 — step 1 of `Render::UpdateFromPreferences` on the pre-world screens
    /// (`render/pipeline.md` §3.10.5.1(b); §3.10.10 (5)(c)): the four display preferences
    /// against their `Current_*` shadows; a difference raises the presentation flag and runs
    /// `Device::ChangePresentation` — here [`apply_presentation`], the body both screen swaps
    /// use, under §3.2.1's force, so Alt+Enter gives the forced 800×600 in the other mode
    /// (`ui/frontend.md` §3.2.1). The rest of the diff is the App's: no Config page exists
    /// outside a world. Runs once a frame before the draw, as the App's does.
    pub fn update_display_from_preferences(&mut self) {
        let display = crate::play::renderprefs::DisplayShadow::read(&self.args.preferences);
        if display == self.display_shadow {
            return;
        }
        let resolution_moved = display.resolution != self.display_shadow.resolution;
        self.display_shadow = display;
        // The PLAY presentation the next swap restores (as `App::resize_presentation` keeps it).
        self.args.full_screen = display.full_screen;
        // `LoadDisplayPreferences` reads the stored `Display.Resolution` (`ui/frontend.md`
        // §3.2.1); the force replaces only the presented pair. So a moved preference is the
        // play size the next `gmGamePlayUI` constructor releases to — `Reset`'s Resolution
        // revert (`panels.md` §6.7.7 item 9 (d), A·R520) reaching the next world entry (item
        // TEAR1). Below the 800×600 floor every caller aborts: nothing changes.
        let (w, h) = (display.resolution >> 16, display.resolution & 0xFFFF);
        if resolution_moved && w >= crate::display::FLOOR.0 && h >= crate::display::FLOOR.1 {
            self.args.width = w;
            self.args.height = h;
        }
        let prefs = self.args.display_preferences();
        let Some(p) = self.device.load_display_preferences(&prefs) else {
            return;
        };
        let size = apply_presentation(self.gfx.as_mut(), p, display.refresh_rate);
        println!(
            "prefs: Display.* moved — ChangePresentation: {:?} full screen {} (pre-world)",
            size,
            crate::play::win32::is_full_screen()
        );
    }

    pub fn tick_front_sound(&mut self) {
        let mut sounds: Vec<(usize, u32, u32)> = Vec::new();
        if let Some(s) = self.screen.as_mut() {
            sounds.append(&mut s.mgr.media_sounds);
        }
        if let Some(c) = self.chargen.as_mut() {
            sounds.append(&mut c.mgr.media_sounds);
        }
        if let Some(i) = self.intro.as_mut() {
            sounds.append(&mut i.mgr.media_sounds);
        }
        if let Some(d) = self.datapatch.as_mut() {
            sounds.append(&mut d.mgr.media_sounds);
        }
        if let Some(d) = self.disconnected.as_mut() {
            sounds.append(&mut d.mgr.media_sounds);
        }
        for d in self.dialogs.open_mut() {
            sounds.append(&mut d.mgr.media_sounds);
        }
        let now = self.clock.timer.cur_time();
        let ui = &mut self.ui;
        let Some(sound) = ui.sound.as_mut() else {
            return;
        };
        sound.now = now;
        for (_, file, stype) in sounds {
            let play = crate::play::sound::play_ui_sound(sound, file, stype, &mut ui.portal);
            println!("[sound] pre-world media op 9: file {file:#010x} type {stype:#x} -> {play:?}");
        }
    }

    /// §6.8's value Text, message `0x2F` gained (item CG1): the profession page's value Text
    /// `0x100002EF` takes the focus and selects all — the first key typed replaces the text.
    /// Answers whether `element` was one.
    pub fn chargen_focus_attr_value(&mut self, element: usize) -> bool {
        let Some(c) = &mut self.chargen else {
            return false;
        };
        if c.shell.page != chargen::progress::PROFESSION
            || c.mgr.elements[element].desc.element_id != chargen::profession::ROW_VALUE
        {
            return false;
        }
        let Some((_, attr)) = chargen::profession::ROWS.iter().find(|(row, _)| {
            c.mgr
                .get_element(*row)
                .is_some_and(|r| c.mgr.is_descendant(element, r))
        }) else {
            return false;
        };
        let attr = *attr;
        if c.attr_edit.as_ref().is_some_and(|e| e.element == element) {
            return true;
        }
        let value = c.shell.state.attribute(attr).unwrap_or(0);
        // §6.8: gaining focus selects all — `SelectAll`, gated on the Text's SELECTABLE bit
        // (`widgets.md` §4.5.2) — so the first key typed replaces the text.
        let draft = value.to_string();
        let mut edit =
            crate::play::textfield::authored_edit_state(&self.ui.mp, &c.mgr.elements[element]);
        edit.select_all(draft.chars().count());
        c.mgr.set_text_look(element, edit.selection(), None);
        c.attr_edit = Some(AttrEdit {
            attr,
            element,
            draft,
            edit,
        });
        c.mgr.set_focus(Some(element));
        println!("CharGen: attribute {attr} value field focused (select all)");
        self.chargen_repaint();
        true
    }

    /// §6.8's value Text, message `0x2F` lost (item CG1): parse the text, commit it clamped to
    /// 10..100 through the ONE commit helper ([`chargen::commit_attribute`] — the credit
    /// ceiling, the setter with balancing on), repaint.
    /// `UIElement_Text::Global_Loop` on the creator's focused edit Text (`widgets.md` §4.5.2
    /// item 6, item CG5) — the profession value Text while it edits, else the summary name
    /// field while it holds the focus — then its band and caret to `DrawSelf`
    /// (`UiManager::set_text_look`, which marks the caret's last box on a blink).
    pub fn chargen_text_tick(&mut self) {
        let now = self.clock.timer.cur_time();
        let Some(c) = &mut self.chargen else { return };
        let period = c.caret_blink_period;
        let (e, edit, count) = if let Some(a) = c.attr_edit.as_mut() {
            (a.element, &mut a.edit, a.draft.chars().count())
        } else {
            let Some(f) = c.mgr.get_element(chargen::summary::NAME) else {
                return;
            };
            if c.shell.page != chargen::progress::SUMMARY || c.mgr.focus() != Some(f) {
                return;
            }
            (f, &mut c.name_edit, c.name_draft.chars().count())
        };
        edit.global_loop(now, period, true);
        let (sel, car) = (edit.selection(), edit.caret_drawn(true, count));
        let el = &c.mgr.elements[e];
        if el.selection != sel || el.caret != car {
            c.mgr.set_text_look(e, sel, car);
        }
    }

    pub fn chargen_commit_attr_edit(&mut self) {
        let Some(c) = &mut self.chargen else { return };
        let Some(edit) = c.attr_edit.take() else {
            return;
        };
        // Focus loss: `Deselect`, and no caret (`widgets.md` §4.5.4 item 1).
        c.mgr.set_text_look(edit.element, None, None);
        c.mgr.set_focus(None);
        let v = chargen::profession::parse_value(&edit.draft).clamp(
            chargen::profession::VALUE_MIN,
            chargen::profession::VALUE_MAX,
        );
        let moved = chargen::commit_attribute(&mut c.shell.state, edit.attr, v);
        println!(
            "CharGen: attribute {} value {:?} committed as {v} (moved {moved})",
            edit.attr, edit.draft
        );
        self.chargen_repaint();
    }

    /// `gmCharGenMainUI::DoRandom` for the page that is up (§6.6.1's table) — the Appearance
    /// arm by the page's Face / Clothes mode (item CG1) — then the repaint.
    pub fn chargen_do_random(&mut self) {
        let Some(c) = &mut self.chargen else { return };
        let tables = ac_character::chargen::CharGenTables {
            chargen: &c.cg,
            skills: &self.tables.skills,
            clothing: Some(&c.clothing),
        };
        let clothes = c.clothes_mode;
        let mut rng = std::mem::replace(&mut c.rng, chargen::CrtRandom::new(0));
        chargen::do_random(&mut c.shell, &tables, &mut rng, clothes);
        c.rng = rng;
        // §6.6.1's table: the Appearance arm is followed by the page's `Update` (item CG2).
        if c.shell.page == chargen::progress::APPEARANCE {
            self.appearance_update();
            return;
        }
        self.chargen_repaint();
    }

    /// `gmCharGenMainUI::MakeRandomizeWarningDialog` (`ui/frontend.md` §6.18.1, item CG1):
    /// `ID_CharGen_RandomizeWarning` (table `0x23000002`), a **type 1** confirmation,
    /// **modal**, the default queue, latched in `+0x110` — a second Random under it opens
    /// nothing. Its close is `CloseRandomizeWarningDialog`.
    pub fn make_randomize_warning_dialog(&mut self) {
        if self.chargen.is_none() || self.randomize_context.is_some() {
            return;
        }
        let text = CharGen::text(&self.ui, chargen::RANDOMIZE_WARNING_KEY);
        let req = ac_ui::dialog::DialogRequest::confirmation(text).modal();
        self.randomize_context = self.make_latched_dialog(req, "randomize warning");
        println!("CharGen: Random on the Summary — the randomize warning");
    }

    /// `gmCharacterManagementUI::MakeConfirmExitDialog` (§5.2 / §5.2.0 fact 4, A·R514) — a
    /// **type 1** confirmation carrying `ID_CharacterManagement_ConfirmExit`, **modal**, no
    /// `0xC3` queue (so queue 2) and no topmost, **latched on the exit context `+0xC0`**: the
    /// first test is that word, and non-zero returns having built nothing. With a queue-2
    /// dialog up (the delete box, a message, the please-wait — every dialog this screen
    /// raises) the request is QUEUED behind it and opens when it closes, never drawn over it
    /// (§5.2.0 (b)); the latch holds the queued context meanwhile, so a second Escape does
    /// nothing (§5.2.0 (c)). The latch's only clear is `RecvNotice_CloseDialog`'s type-1 arm
    /// ([`Frontend::close_dialog`]).
    pub fn make_confirm_exit_dialog(&mut self) {
        if self.exit_context.is_some() {
            return;
        }
        // §5.2.1 (A·R84): the key resolves against **enum `0x10000002`,
        // `UI_Pregame` = STRING_TABLE `0x23000002`** — the same row §3.4.1's
        // char-error literals come from, reached by the `didmapper.md` walk rather
        // than by a hard-coded DID. It renders *"Are you sure you want to leave?"*.
        //
        // A2.1e asked `0x23000001` (enum `0x10000001`, the in-world HUD's table),
        // got nothing, and filed it as an RE gap rather than hardcoding the
        // sentence — which was the right call: A·R84 then found the answer was a
        // table this client was already resolving three lines away, and that each
        // of the seven keys is in `0x23000002` and in **no other shipped table**,
        // so a wrong table cannot render a plausible wrong sentence.
        let text = self
            .ui
            .strings
            .get_named(self.ui.pregame_strings, CHARACTER_MANAGEMENT_CONFIRM_EXIT)
            // The `.replace(r"\n", "\n")` that used to be here is gone:
            // `dat/stringmeta.md` §3.9's `UnescapeString` is the last stage of
            // the display pipeline and `TableString::render` now runs it, so
            // every escaped string in the DAT arrives unescaped instead of this
            // one being fixed up by hand at one call site.
            .map(|e| e.render(|_| None))
            .unwrap_or_default();
        if text.is_empty() {
            let held = self
                .ui
                .strings
                .tables_holding(CHARACTER_MANAGEMENT_CONFIRM_EXIT);
            println!(
                "{CHARACTER_MANAGEMENT_CONFIRM_EXIT} is not in STRING_TABLE {:#010x}                  (§5.2.1 says it is); tables that DO carry the key: {}",
                self.ui.pregame_strings,
                if held.is_empty() {
                    "none of the loaded tables".to_string()
                } else {
                    held.iter()
                        .map(|d| format!("{d:#010x}"))
                        .collect::<Vec<_>>()
                        .join(", ")
                }
            );
        }
        // §5.2.0 fact 4: modal (`0xAC` 1), no `0xC3` (queue 2), no `0x8D` (not topmost).
        let req = ac_ui::dialog::DialogRequest::confirmation(text).modal();
        let display = self
            .screen
            .as_ref()
            .map(|s| s.mgr.display())
            .unwrap_or((PREWORLD_SIZE.0 as i32, PREWORLD_SIZE.1 as i32));
        let before = self.open_dialog_contexts();
        let made = self.dialogs.make(&self.ui.set, display, req);
        self.dialog_roots_changed(&before);
        match made {
            Ok(ctx) => {
                // `+0xC0` := `MakeDialog`'s context — a queued request's too (§5.2.0 fact 6:
                // no widget yet; `fit_dialog` finds nothing open and the pop fits it).
                self.exit_context = Some(ctx);
                self.ui.fit_dialog(&mut self.dialogs, ctx);
                if self.dialogs.open().any(|d| d.context == ctx) {
                    println!("Exit: confirm?");
                } else {
                    println!("Exit: confirm? (queued behind the open dialog)");
                }
            }
            Err(e) => println!("exit dialog: {e:?}"),
        }
    }

    /// `DialogFactory::CloseDialog` — the body the gameplay `App` closes through too
    /// ([`crate::play::hud::close_dialog`], `framework.md` §4.2.2 / `frontend.md` §5.2.0a, A·R515;
    /// item POP8): the queue's slot emptied, then [`Self::close_dialog_notice`], then
    /// `OpenNextDialog` — which DISCARDS the waiting head when the notice filled the slot.
    pub fn close_dialog(&mut self, context: u32, result: ac_ui::dialog::DialogResult) {
        crate::play::hud::close_dialog(self, context, result);
    }

    /// `RecvNotice_CloseDialog` (§5.2), run inside `DialogDone` while queue 2 has no current
    /// dialog: it reads the dialog's TYPE property `0x8E` and dispatches on it — **type 1**
    /// reads the yes/no result `0x92`, **type 5** reads the typed string `0x9C` (§4.2.4: field
    /// 0x2C's text, `typed`) and hands it to `CloseDeleteCharacterDialog`.
    fn close_dialog_notice(
        &mut self,
        context: u32,
        req: ac_ui::dialog::DialogRequest,
        result: ac_ui::dialog::DialogResult,
        typed: &str,
    ) {
        // `frontend.md` §5.2.0a's table: the type-3 arm clears the error box's `+0xBC` on a
        // match (its OK) — ours never cleared it, so a second `SetErrorMsg` on the same screen
        // built nothing — and the type-2 arm `+0xC8` (the please-wait; its closers zero it
        // first, so this is the arm's own clear). Item POP8.
        if let Some(s) = self.screen.as_mut() {
            if req.dialog_type == ac_ui::dialog::TYPE_MESSAGE
                && s.error_dialog_context == Some(context)
            {
                s.error_dialog_context = None;
                return;
            }
        }
        if req.dialog_type == ac_ui::dialog::TYPE_WAIT && self.wait_context == Some(context) {
            self.wait_context = None;
            return;
        }
        // §5.2.0a's type-2 arm, second test: `+0xCC` after `+0xC8` (item POP9). Only the
        // destructor's close reaches it.
        if req.dialog_type == ac_ui::dialog::TYPE_WAIT && self.entering_context == Some(context) {
            self.entering_context = None;
            return;
        }
        // A MessageDialog carries no result at all; closing it is the whole of
        // what OK does (§6.18.1's refused create).
        if self.message_context == Some(context) {
            self.message_context = None;
            return;
        }
        // `gmCGSummaryPage::RecvNotice_CloseDialog` (§5.2.0b (4)): `+0x620` cleared on a
        // context match, whatever the type. Item POP9.
        if self.name_limit_context == Some(context) {
            self.name_limit_context = None;
            return;
        }
        // §6.18.1: the ToD warning's `+0x114`, cleared on a type-3 close. Item POP9.
        if req.dialog_type == ac_ui::dialog::TYPE_MESSAGE && self.tod_context == Some(context) {
            self.tod_context = None;
            return;
        }
        // The type-5 arm, before the type-1 gate below — it is a different
        // family and its result is a STRING, not a bool.
        if self.delete_context.map(|(c, _)| c) == Some(context) {
            let (_, opened_on) = self.delete_context.take().expect("checked");
            if result == ac_ui::dialog::DialogResult::Yes {
                // §4.1: `CloseDeleteCharacterDialog` reads
                // `UIPersistantData::m_iidSelectedAvatar` — the persistant gid
                // is the DELETE path's (world entry takes the screen's) — and
                // hands it to `CPlayerSystem::DeleteCharacter`. Read at close,
                // as retail does, not the gid the dialog was opened on.
                match self.flow.persistant().selected_avatar {
                    Some(gid) => {
                        if gid != opened_on {
                            println!(
                                "Delete: the selection moved while the dialog was up ({:#010x} -> {:#010x}); §4.1 deletes the persistant gid",
                                opened_on.0, gid.0
                            );
                        }
                        self.close_delete_character_dialog(gid, typed);
                    }
                    None => println!("Delete: no persistant selection; nothing sent"),
                }
            } else {
                println!("Delete: cancelled");
            }
            return;
        }
        if req.dialog_type != ac_ui::dialog::TYPE_CONFIRMATION {
            return;
        }
        if self.exit_context == Some(context) {
            self.exit_context = None;
            match result {
                ac_ui::dialog::DialogResult::Yes => {
                    self.flow.queue_ui_mode(mode::EPILOGUE);
                }
                ac_ui::dialog::DialogResult::No => println!("Exit: cancelled"),
            }
            return;
        }
        // §6.3.1: **this is where the creator actually leaves.** `DoExit`
        // raised the warning and did nothing else; `RecvNotice_CloseDialog`'s
        // yes answer is the edge back to the selection screen, and the No arm
        // simply drops the latch so the next Escape can raise it again.
        if self.chargen_exit_context == Some(context) {
            self.chargen_exit_context = None;
            match result {
                ac_ui::dialog::DialogResult::Yes => {
                    println!("CharGen: exit confirmed");
                    self.flow.queue_ui_mode(mode::CHARACTERMANAGEMENT);
                }
                ac_ui::dialog::DialogResult::No => println!("CharGen: exit cancelled"),
            }
            return;
        }
        // §6.18.1: `CloseRandomizeWarningDialog(answer)` — clear the latch; Yes →
        // `DoRandom` (the Summary arm: `RandomizeCharacter` + the page's `Update`); No → nothing.
        if self.randomize_context == Some(context) {
            self.randomize_context = None;
            match result {
                ac_ui::dialog::DialogResult::Yes => self.chargen_do_random(),
                ac_ui::dialog::DialogResult::No => println!("CharGen: randomize cancelled"),
            }
            return;
        }
        // §6.4 step 3: the credit warning's Yes re-runs `DoFinish` with the
        // warning suppressed, which is what its "warn" argument is for.
        if self.credit_context == Some(context) {
            self.credit_context = None;
            match result {
                ac_ui::dialog::DialogResult::Yes => self.finish_character(false),
                ac_ui::dialog::DialogResult::No => println!("CharGen: create cancelled"),
            }
        }
    }

    /// `CloseDeleteCharacterDialog` (§5.2) — and the sentence that matters:
    /// **the delete confirmation is not "type the character's name"**, it is
    /// *"type the word the string table gives you"*.
    ///
    /// It resolves `ID_CharacterManagement_DeleteCharacterResponse` and
    /// compares the typed text against it **case-insensitively**; only on a
    /// match does it open the please-wait dialog and call `DeleteCharacter`.
    pub fn close_delete_character_dialog(&mut self, gid: ObjectId, typed: &str) {
        let want = self
            .ui
            .strings
            .get_named(chargen::heritage::STRINGS, DELETE_CHARACTER_RESPONSE)
            .map(|e| e.render(|_| None))
            .unwrap_or_default();
        if want.is_empty() {
            // §5.2.1 (A·R84) closed the RE gap this used to report: the key
            // is in `0x23000002` and **in no other shipped table**, so an
            // empty answer is a real failure now, not a missing spec. The
            // refusal stays right — with no word to compare against, no
            // typing can match and nothing is deleted.
            println!(
                "{DELETE_CHARACTER_RESPONSE} is not in STRING_TABLE {:#010x}; §5.2.1 says it is",
                chargen::heritage::STRINGS
            );
            return;
        }
        if !typed.eq_ignore_ascii_case(want.trim()) {
            println!(
                "Delete: typed {typed:?}, wanted {:?} — refused",
                want.trim()
            );
            return;
        }
        match self.session.delete_character(gid) {
            Ok((step, slot)) => {
                println!("Delete: 0xF655 slot {slot} ({:#010x})", gid.0);
                // §3.21.2: the ack names nothing, so the slot the client
                // recorded HERE is the row it will clear.
                self.deleting = Some((gid, slot));
                // §5.2.0a (2) step 1: `MakePleaseWaitDialog` → `MakeDialog` finds queue 2 with no
                // current dialog (this runs inside the delete box's close notice) → built at once;
                // `0xF655` goes out AFTER it is up. Item POP8.
                let w = self.please_wait_text();
                self.make_wait_dialog(w);
                if let Err(e) = send_step(&self.socket, &step) {
                    self.fatal = Some(e);
                }
            }
            Err(e) => println!("Delete refused locally: {e:?}"),
        }
    }

    /// `UIElement_ListBox`'s press over the pre-world screen that is up
    /// ([`UiManager::listbox_press`] — `framework.md` §3.12.5.1, item LISTSEL1), then the
    /// screen's message-4 arm: the character list `0x1000039D` → [`Self::select_row`]
    /// (`frontend.md` §5.2); the creator's skills list `0x100003F7` → the selected skill and
    /// the info box (§6.9 / §6.9.2). Neither screen answers 0x43; the summary list `0x10000400`
    /// selects (its rows author no states) and nothing listens.
    fn frontend_listbox_press(&mut self, element: usize, action: u32) {
        let Some(wp) = self.ui.wprops else { return };
        let at = self.cursor;
        if let Some(s) = self.screen.as_mut() {
            let press = s.mgr.listbox_press(&wp, element, at, action);
            if let Some(p) = press {
                if p.messages.contains(&ListBoxMessage::SelectionChanged) {
                    self.select_row(p.index);
                }
            }
            return;
        }
        let Some(c) = self.chargen.as_mut() else {
            return;
        };
        let Some(p) = c.mgr.listbox_press(&wp, element, at, action) else {
            return;
        };
        if c.mgr.get_element(chargen::skills::LIST) != Some(p.list)
            || !p.messages.contains(&ListBoxMessage::SelectionChanged)
        {
            return;
        }
        let want = c.skill_of(p.row);
        if c.selected_skill != want {
            c.selected_skill = want;
            self.chargen_repaint();
        }
    }

    /// The list's message-4 arm (§5.2): `SelectCharacter(gid)`, which writes
    /// `UIPersistantData::m_iidSelectedAvatar` and re-runs `UpdateButtons`.
    pub fn select_row(&mut self, row: usize) {
        let Some(s) = &mut self.screen else { return };
        let Some(gid) = s.list.select_row(row) else {
            return;
        };
        // §4.4: checking a Button re-runs `UpdateState_` (`set_highlighted`), so the row under
        // the pointer takes the CHECKED rollover (7) over its 6.
        s.highlight(gid);
        s.apply_buttons();
        self.flow.persistant_mut().selected_avatar = Some(gid);
        self.chargen_set_slot();
    }

    /// The WIRE index of `m_iidSelectedAvatar` in the received set, else −1 (§6.18.3,
    /// A·R337: never the list's length).
    fn wire_slot_of_selected(&self) -> i32 {
        let p = self.flow.persistant();
        match (p.char_set(), p.selected_avatar) {
            (Some(cs), Some(gid)) => cs
                .characters
                .iter()
                .position(|c| c.gid == gid)
                .map_or(-1, |i| i as i32),
            _ => -1,
        }
    }

    /// `SelectCharacter`'s `CharGenState::SetSlot` (`ui/frontend.md` §5.3, item PS1): the
    /// selected character's slot into `CPlayerSystem`'s state.
    fn chargen_set_slot(&mut self) {
        let slot = self.wire_slot_of_selected();
        if let Some(st) = self.chargen_state.as_mut() {
            st.slot = slot;
        }
    }

    /// `DoFinish` (§6.4) and its send (§6.13/§3.22.2).
    ///
    /// `warn_credits` is the argument §6.4 step 3 takes: the Finish button
    /// passes `true`, and the Yes arm of the credit warning it raises passes
    /// `false` — which is the whole reason the argument exists.
    pub fn finish_character(&mut self, warn_credits: bool) {
        let ui = &self.ui;
        let skills = &self.tables.skills;
        let built = match &mut self.chargen {
            Some(c) => c.do_finish(ui, skills, warn_credits),
            None => return,
        };
        match built {
            Ok(result) => {
                // The one line worth printing on a create: the checksum is the
                // field a server rejects silently, so it is said out loud.
                println!(
                    "CharGen: DoFinish -> 0xF656 {:?} slot {} class {:#06x} \
                     ({} skills, checksum {})",
                    result.name.text(),
                    result.slot,
                    result.class_id,
                    result.skill_advancement_classes.len(),
                    result.checksum()
                );
                match self.session.create_character(&result) {
                    Ok(step) => {
                        if let Err(e) = send_step(&self.socket, &step) {
                            self.fatal = Some(e);
                        }
                        // §6.5: the screen waits, with no timeout (§5.2: the sibling
                        // request's stamp is write-only). §6.18.2 (A·R337, item CG3): retail
                        // raises NO please-wait between Finish and the `0xF643` answer —
                        // nothing is shown over the Summary.
                    }
                    Err(e) => {
                        // The latch was taken by `do_finish`; a send that never
                        // left has to give it back or Finish is dead for the
                        // life of the screen.
                        if let Some(c) = &mut self.chargen {
                            c.verification = ac_proto::chargen::verification::UNDEF;
                        }
                        println!("CharGen: create refused locally: {e:?}");
                    }
                }
            }
            Err(FinishRefusal::NoName) => {
                let text = CharGen::text(&self.ui, "ID_CharGen_NoNameWarning");
                println!("CharGen: {text}");
                // §6.18.1: modal, and no latch — every refused Finish queues another.
                self.make_chargen_message_dialog(text, false);
            }
            Err(FinishRefusal::UnspentCredits { attributes, skills }) => {
                let text = CharGen::text(&self.ui, "ID_CharGen_CreditWarning");
                println!(
                    "CharGen: unspent credits (attributes {attributes}, skills {skills}) — warning"
                );
                self.make_credit_warning_dialog(text);
            }
            Err(FinishRefusal::AlreadyPending) => {
                // §6.4's latch, doing its job. Retail sends nothing and says
                // nothing; the line is here because a live gate reading the
                // console needs to tell "refused" from "never pressed".
                println!("CharGen: a create is already outstanding (PENDING) — not sending");
            }
        }
    }

    /// §6.2's element handler, plus the page arms of §6.7–§6.11 — one click on
    /// the creation screen.
    ///
    /// The shell's own twelve Buttons answer first (`shell_press`); anything
    /// else is offered to the page that is up. A press that changes the state
    /// repaints, which is the page's `Update()`.
    /// §6.8's Scrollbar arm: **message 10 commits the attribute.**
    ///
    /// The bar the notice names is one of the six rows' `0x100002EE`, so the
    /// row — and therefore the ATTRIBUTE — is found by walking up to whichever
    /// of §6.8's six row elements contains it, exactly as the padlock arm does.
    /// The value goes through the state's own setter **with balancing on**, so
    /// the credits readout and the other five rows move with it; retail spends
    /// 270 credits down to 0 in about four seconds of dragging and so does
    /// this.
    ///
    /// A locked row refuses: §6.8's padlock sets `bAttribLocked[i]`, and the
    /// setter is the one place that decides what a lock means.
    pub fn chargen_scrolled(&mut self, element: usize, param: u32) {
        // Pressing the bar takes the focus from the value Text first (item CG1).
        self.chargen_commit_attr_edit();
        // §6.10.2 (e): the Appearance page's shade bar (item CG2).
        if self.appearance_scrolled(element, param) {
            return;
        }
        let Some(c) = &mut self.chargen else { return };
        if c.shell.page != chargen::progress::PROFESSION {
            return;
        }
        if c.mgr.elements[element].desc.element_id != chargen::profession::ROW_SCROLLBAR {
            return;
        }
        let Some((_, attr)) = chargen::profession::ROWS.iter().find(|(row, _)| {
            c.mgr
                .get_element(*row)
                .is_some_and(|r| r == element || c.mgr.is_descendant(element, r))
        }) else {
            return;
        };
        let want = chargen::profession::attribute_from_message(param);
        // §6.8's ONE commit helper — the same one the value Text's own commit
        // goes through: it refuses to spend more than `GetAbsRemainingCredits`
        // allows, writes through the setter with BALANCING on, and a locked row
        // refuses inside the setter.
        let attr = *attr;
        if chargen::commit_attribute(&mut c.shell.state, attr, want) {
            self.chargen_repaint();
        }
    }

    pub fn chargen_click(&mut self, element: usize) {
        // §6.8 (item CG1): a click anywhere else takes the focus from the value Text, and its
        // 0x2F focus loss commits.
        if self
            .chargen
            .as_ref()
            .and_then(|c| c.attr_edit.as_ref())
            .is_some_and(|e| e.element != element)
        {
            self.chargen_commit_attr_edit();
        }
        if self.chargen_focus_attr_value(element) {
            return;
        }
        // §6.10.2 (item CG2): the Appearance page's rows, arrows, mode Buttons and swatches.
        if self.appearance_click(element) {
            return;
        }
        let Some(c) = &mut self.chargen else { return };
        let id = c.mgr.elements[element].desc.element_id;
        let page = c.shell.page;

        if let Some(action) = chargen::shell_press(id, page) {
            match action {
                chargen::Action::Goto(want, dir) => {
                    let landed = c.shell.goto(want, dir);
                    if landed == chargen::progress::APPEARANCE {
                        // The page's `Update` as it is shown (§6.10.2; item CG2) — which is
                        // where the Gear-Knight edge (f) is caught.
                        self.appearance_update();
                        return;
                    }
                    if landed == chargen::progress::SUMMARY {
                        // `gmCGSummaryPage::Update` as it is shown: the camera by heritage,
                        // then the 3-D view's `Update` (§6.17.3, item CG3).
                        self.summary_view_update();
                    }
                    println!(
                        "CharGen: -> page {landed}{}",
                        if landed == want {
                            String::new()
                        } else {
                            format!(" (Olthoi override remapped {want})")
                        }
                    );
                }
                // §6.2: *back* on Heritage and the Exit button are both
                // `DoExit` — which §6.3.1 says raises the exit WARNING and
                // leaves the screen up. The edge back to the selection screen
                // is the dialog's yes answer, not this press.
                chargen::Action::Exit => {
                    self.chargen_do_exit();
                    return;
                }
                // §6.4: trim, the two refusals, the credit warning, the
                // PENDING latch, then §6.13's payload on the wire.
                chargen::Action::Finish => {
                    self.finish_character(true);
                    return;
                }
                // §6.18.1 (item CG1): Random on the SUMMARY page is
                // `MakeRandomizeWarningDialog` first — its Yes runs `DoRandom`.
                chargen::Action::Random(_) if c.shell.page == chargen::progress::SUMMARY => {
                    self.make_randomize_warning_dialog();
                    return;
                }
                chargen::Action::Random(_) => {
                    self.chargen_do_random();
                }
                // §6.1: `Help`'s own click action is `0x7B ToggleHelp`, and
                // the help system is not this item's.
                // `ui/panels.md` §6.10.1 / ADR 0005 D4 (item CG1): `KeyStone::OpenHelp` is
                // outside acclient.exe — the declared no-op, as in play.
                chargen::Action::ToggleHelp => {
                    println!(
                        "In-Game Help Files ({:#04x}): KeyStone::OpenHelp is outside acclient.exe (panels.md §6.10.1; ADR 0005 D4) — there is no help viewer to open",
                        chargen::HELP_CLICK_ACTION
                    );
                    return;
                }
            }
            self.chargen_repaint();
            return;
        }

        // The page's own arms.
        let mut changed = false;
        let mut gender_clicked = false;
        let mut tod_warning = false;
        {
            let tables = ac_character::chargen::CharGenTables {
                chargen: &c.cg,
                skills: &self.tables.skills,
                clothing: Some(&c.clothing),
            };
            let mut rng = std::mem::replace(&mut c.rng, chargen::CrtRandom::new(0));
            match chargen::page_press(&mut c.shell, &tables, &mut rng, id) {
                chargen::PagePress::Repaint => {
                    changed = true;
                    // §6.10.2 (c): a gender Button sends `SetGender` then `Update` (item CG2).
                    gender_clicked = page == chargen::progress::APPEARANCE;
                }
                // §6.7/§6.11: the page opens the SHELL's ToD dialog and
                // changes nothing.
                // §6.7 / §6.11: the page opens the SHELL's ToD dialog (item POP9) and changes
                // nothing.
                chargen::PagePress::ThroneOfDestiny => {
                    println!("CharGen: that option needs Throne of Destiny");
                    tod_warning = true;
                }
                chargen::PagePress::None => {}
            }
            c.rng = rng;

            match page {
                // §6.8: the padlock toggles; the value Text and the Scrollbar
                // are keyboard/drag paths this item does not wire.
                chargen::progress::PROFESSION if id == chargen::profession::ROW_PADLOCK => {
                    if let Some((_, attr)) = chargen::profession::ROWS.iter().find(|(row, _)| {
                        c.mgr
                            .get_element(*row)
                            .is_some_and(|r| r == element || c.mgr.is_descendant(element, r))
                    }) {
                        chargen::toggle_lock(&mut c.shell.state, *attr);
                        changed = true;
                    }
                }
                // §6.9's raise and lower, through the state's own
                // `SetSkillLevel` refusal. (§6.9's ListBox **selection message 4** — a press
                // anywhere on a row selects it, an arrow's press included — is the list's own
                // PRESS, [`Self::frontend_listbox_press`]; item LISTSEL1.)
                chargen::progress::SKILLS
                    if id == chargen::skills::ROW_RAISE || id == chargen::skills::ROW_LOWER =>
                {
                    if let Some(skill) = c.skill_of(element) {
                        let moved = if id == chargen::skills::ROW_RAISE {
                            chargen::raise_skill(&mut c.shell.state, &tables, skill)
                        } else {
                            chargen::lower_skill(&mut c.shell.state, &tables, skill)
                        };
                        changed |= moved;
                    }
                }
                _ => {}
            }
        }
        if tod_warning {
            self.make_tod_warning_dialog();
        }
        if gender_clicked {
            self.appearance_update();
            // §6.10.2 (c): then the 3-D view's `Update` — the page is visible (item CG3).
            self.appearance_view_update();
            return;
        }
        if changed {
            self.chargen_repaint();
        }
    }

    /// `CInputManager_WIN32::GenerateMouseButtonEvent` on the pre-world screens (`framework.md`
    /// §3.11.1 / §3.11.2, item PS1): button `n` → the mouse device's key offset `n + 0x0C`,
    /// the activation synthesised (`Down` / `Up`, the double-click), walked through the LIVE
    /// key map over the layers registered here — `MouseCommands` (3) at 0
    /// (`UIElementManager::Init`) and `SystemKeys` at −1; no in-world layer exists before the
    /// world. A `MouseCommands` match is `UIElementManager::OnAction`'s press / release; a
    /// release goes where its press went.
    fn mouse_edge(&mut self, b: input::Button, down: bool) -> Vec<Notice> {
        use crate::play::input::input_map::{MOUSE_COMMANDS, SYSTEM_KEYS};
        let n = b as u16;
        let Some(dev) = self
            .ui
            .keymap
            .devices
            .iter()
            .position(|d| d.device_type == crate::keynames::DEVICE_MOUSE)
            .map(|i| i as u8)
        else {
            return Vec::new();
        };
        if down {
            self.held_buttons.insert(n);
        } else {
            self.held_buttons.remove(&n);
        }
        let now = self.t0.elapsed().as_millis() as u64;
        let act = self.mouse.activation_edge(usize::from(n), down, now);
        let control =
            ac_dat::keymap::ControlSpec::new(dev, 0, ac_ui::keymap::panel::MOUSE_BUTTON0 + n);
        let started = if down {
            None
        } else {
            self.mouse_started.remove(&control.0)
        };
        let action = match started {
            Some(a) => a,
            None => {
                let meta = self.pre_world_meta_mode(dev);
                let Some((map, action)) = ac_ui::keymap::walk(
                    &self.ui.keymap,
                    &[MOUSE_COMMANDS, SYSTEM_KEYS],
                    control,
                    meta,
                    act,
                    false,
                ) else {
                    return Vec::new();
                };
                if map != MOUSE_COMMANDS {
                    return Vec::new();
                }
                if down {
                    self.mouse_started.insert(control.0, action);
                }
                action
            }
        };
        let surfaces = &self.ui.surfaces;
        let punch = |m: &UiManager, i: usize, lx: i32, ly: i32| punched(surfaces, m, i, lx, ly);
        // Item UT2: the hot click's clock (`Timer::cur_time`).
        self.mouse.clock = self.clock.timer.cur_time();
        let mouse = &mut self.mouse;
        let input = &self.ui.input;
        let (mgr, root) = match (
            &mut self.screen,
            &mut self.chargen,
            &mut self.datapatch,
            &mut self.disconnected,
        ) {
            (Some(s), _, _, _) => (&mut s.mgr, s.root),
            (None, Some(c), _, _) => (&mut c.mgr, c.root),
            (None, None, Some(d), _) => (&mut d.mgr, d.root),
            (None, None, None, Some(d)) => (&mut d.mgr, d.root),
            _ => return Vec::new(),
        };
        if down {
            mouse.press_action(mgr, root, action, input, &punch)
        } else {
            mouse.release_action(mgr, root, action, input, &punch)
        }
    }

    /// The key map's meta mode on these screens (`framework.md` §3.11.2): the three
    /// left-hand modifiers this screen latches (§3.8.3) and the held mouse buttons.
    fn pre_world_meta_mode(&self, mouse: u8) -> u32 {
        use winit::keyboard::KeyCode as K;
        let kb = self
            .ui
            .keymap
            .devices
            .iter()
            .position(|d| d.device_type == crate::keynames::DEVICE_KEYBOARD)
            .map_or(0, |i| i as u8);
        let dik = crate::play::input::dik_of;
        let held_key = |k: u16| {
            (Some(k) == dik(K::ControlLeft) && self.left_meta.0)
                || (Some(k) == dik(K::AltLeft) && self.left_meta.1)
                || (Some(k) == dik(K::ShiftLeft) && self.left_meta.2)
        };
        self.ui.keymap.meta_mode(|c| {
            c.sub() == 0
                && if c.device() == kb {
                    held_key(c.key())
                } else if c.device() == mouse {
                    c.key()
                        .checked_sub(ac_ui::keymap::panel::MOUSE_BUTTON0)
                        .is_some_and(|n| self.held_buttons.contains(&n))
                } else {
                    false
                }
        })
    }

    pub fn mouse_press(&mut self, b: input::Button) -> Vec<Notice> {
        self.mouse_edge(b, true)
    }

    /// **Item UT2** — a held hot Button's repeats, once a frame (`widgets.md` §4.8.5 item 3).
    fn hot_click_tick(&mut self) {
        self.mouse.clock = self.clock.timer.cur_time();
        let mouse = &mut self.mouse;
        let input = &self.ui.input;
        let mgr = match (
            &mut self.screen,
            &mut self.chargen,
            &mut self.datapatch,
            &mut self.disconnected,
        ) {
            (Some(s), _, _, _) => &mut s.mgr,
            (None, Some(c), _, _) => &mut c.mgr,
            (None, None, Some(d), _) => &mut d.mgr,
            (None, None, None, Some(d)) => &mut d.mgr,
            _ => return,
        };
        let n = mouse.hot_click_tick(mgr, input);
        if !n.is_empty() {
            self.handle_notices(n);
        }
    }

    pub fn mouse_release(&mut self, b: input::Button) -> Vec<Notice> {
        self.mouse_edge(b, false)
    }

    pub fn mouse_moved(&mut self, x: i32, y: i32) -> Vec<Notice> {
        self.cursor = (x, y);
        // `widgets.md` §4.4.4 item 4 on the topmost dialog's Button-family elements: the over
        // bit, then `UpdateState_` — the gameplay dialogs' body (items POP4 / POP5).
        dialog_button_hover(&mut self.dialogs, (x, y));
        // The type-5 field's drag selection: its capture's moves (`widgets.md` §4.5.4 item 10).
        if let Some((ctx, _)) = self.delete_context {
            let (shift, now) = (self.shift, self.clock.timer.cur_time());
            crate::play::dialogfield::mouse(
                &mut self.ui,
                &mut self.dialogs,
                ctx,
                &mut self.delete_edit,
                (x, y),
                CaretEdge::Move,
                (shift, now),
            );
        }
        // §3.19.2's `m_lastMouseMoveTime`: the tooltip delay restarts on every
        // pixel of motion, so a pointer that is still for the delay is what
        // arms the box — not a pointer that entered an element once.
        self.tooltips.mouse_moved(self.t0.elapsed().as_secs_f64());
        let shift = self.shift;
        let surfaces = &self.ui.surfaces;
        let punch = |m: &UiManager, i: usize, lx: i32, ly: i32| punched(surfaces, m, i, lx, ly);
        // Item UT2: the hot click's clock (`Timer::cur_time`).
        self.mouse.clock = self.clock.timer.cur_time();
        // `framework.md` §3.12.5 / §3.12.5.2: ONE hit test, topmost root first — a dialog
        // root under the cursor (its `blocks_clicks` box or button, or anywhere under a
        // modal root, [`dialog_root_at`]) is the hit, so nothing in the screen's tree is
        // entered: the screen's entered element gets `MouseOverTop(false)` (§3.12.6), the
        // same clear the win32 leave runs (§3.12.4). Item DELF1 — the hover over the delete
        // box's field lit ENTER behind it.
        if dialog_root_at(&self.dialogs, (x, y)).is_some() {
            return self.mouse.mouse_leave_event();
        }
        let mouse = &mut self.mouse;
        let input = &self.ui.input;
        let (mgr, root) = match (
            &mut self.screen,
            &mut self.chargen,
            &mut self.datapatch,
            &mut self.disconnected,
        ) {
            (Some(s), _, _, _) => (&mut s.mgr, s.root),
            (None, Some(c), _, _) => (&mut c.mgr, c.root),
            (None, None, Some(d), _) => (&mut d.mgr, d.root),
            (None, None, None, Some(d)) => (&mut d.mgr, d.root),
            _ => return Vec::new(),
        };
        let out = mouse.moved(mgr, root, x, y, shift, input, &punch);
        // Item PS1: item 10 — the capture element's `MouseMove` (the creator's edit Texts).
        if let Some(cap) = self.mouse.capture.filter(|_| self.chargen.is_some()) {
            self.chargen_field_mouse_move(cap);
        }
        out
    }

    /// One mouse button edge on the pre-world stage: §4.2's dialog layer first — an open
    /// dialog is a fresh ROOT over the whole screen and is offered the mouse first; the modal
    /// law decides whether a miss falls through — then the screen's tree. Item PS1 (MC1's
    /// rule, `framework.md` §3.11 / §3.12.3): the dialog takes a RELEASE only when it took
    /// the press; any other release runs `MouseUpEvent` even over a modal dialog.
    pub fn mouse_button(&mut self, b: input::Button, press: bool) {
        if press {
            self.press_activation();
        }
        let to_dialog = if press {
            self.dialog_mouse_down(b)
        } else {
            self.dialog_mouse_up(b)
        };
        if to_dialog {
            return;
        }
        let n = if press {
            self.mouse_press(b)
        } else {
            self.mouse_release(b)
        };
        self.handle_notices(n);
    }

    /// A press over the pre-world dialog layer — the gameplay dialogs' bodies (item POP5).
    /// Every press button: `framework.md` §3.12.2 step 5 delivers right and middle to the
    /// dialog's element too, so none reaches the screen under a dialog (POP3's law). A
    /// Button-family element runs `UIElement_Button::MouseDown` ([`dialog_button_down`],
    /// `widgets.md` §4.4.3 item 2 / §4.4.4 item 2: `TakeFocus` for any button, the pressed
    /// look and the capture for `7` / `10`); else §4.2.1's modal law ([`dialog_hit`]).
    /// The Button's `TakeFocus` — and a Text's, the type-5 field's own or the message 0x3E
    /// (`Scrollable::MouseDown`, §4.5.4 item 9 step 1) — runs the old holder's 0x2F / 0: the
    /// field's `Deselect` and the end of its keys (§4.5.4 item 1; item POP6). §3.12.2 step 4's
    /// activation ran first ([`Frontend::press_activation`]). Returns whether the dialog layer
    /// took the press.
    fn dialog_mouse_down(&mut self, b: input::Button) -> bool {
        let action = match b {
            input::Button::Left => input::SELECT_LEFT,
            input::Button::Right => input::SELECT_RIGHT,
            input::Button::Middle => input::SELECT_MID,
        };
        let at = self.cursor;
        let took = if let Some(down) =
            dialog_button_down(&mut self.dialogs, &mut self.dialog_pressed, at, action)
        {
            self.delete_field_focus_lost(down.context, down.focus_lost);
            true
        } else if self.delete_field_press(at, b == input::Button::Left) {
            true
        } else if let Some(down) = dialog_text_down(&mut self.dialogs, at) {
            self.delete_field_focus_lost(down.context, down.focus_lost);
            true
        } else {
            dialog_hit(&self.dialogs, at)
        };
        self.dialog_presses[b as usize] = took;
        took
    }

    /// §3.12.2 step 4 on the pre-world stage (item POP6): the root under the cursor — the
    /// topmost dialog's ([`dialog_root_at`]), else the screen's — `Activate`s when it answers
    /// `GetActivatable` (its authored `UICore_Element_activatable`, §3.14.1); otherwise the
    /// active root only `Deactivate`s (§3.14.1.1 item 2). The selection screen's root
    /// `0x1000039A` authors none, so a press on that screen deactivates an open non-modal
    /// dialog; the creator's root `0x100003CC` authors it.
    fn press_activation(&mut self) {
        let root = match dialog_root_at(&self.dialogs, self.cursor) {
            Some(ctx) => Some(PreworldRoot::Dialog(ctx)),
            None => self.screen_tree().map(|_| PreworldRoot::Screen),
        };
        match root {
            Some(r) if self.root_authors(r, b"UICore_Element_activatable") => {
                crate::play::rootactivation::activate_root(self, r);
            }
            _ => crate::play::rootactivation::deactivate_active(self),
        }
    }

    /// The screen root's tree and root index — whichever pre-world screen is built.
    fn screen_tree(&self) -> Option<(&UiManager, usize)> {
        match (
            &self.screen,
            &self.chargen,
            &self.datapatch,
            &self.disconnected,
        ) {
            (Some(s), _, _, _) => Some((&s.mgr, s.root)),
            (None, Some(c), _, _) => Some((&c.mgr, c.root)),
            (None, None, Some(d), _) => Some((&d.mgr, d.root)),
            (None, None, None, Some(d)) => Some((&d.mgr, d.root)),
            _ => None,
        }
    }

    fn screen_tree_mut(&mut self) -> Option<&mut UiManager> {
        match (
            &mut self.screen,
            &mut self.chargen,
            &mut self.datapatch,
            &mut self.disconnected,
        ) {
            (Some(s), _, _, _) => Some(&mut s.mgr),
            (None, Some(c), _, _) => Some(&mut c.mgr),
            (None, None, Some(d), _) => Some(&mut d.mgr),
            (None, None, None, Some(d)) => Some(&mut d.mgr),
            _ => None,
        }
    }

    /// Does the root element author the bool property `spelling` true?
    fn root_authors(&self, root: PreworldRoot, spelling: &[u8]) -> bool {
        let Some(n) = self.ui.mp.name_id(spelling) else {
            return false;
        };
        let el = match root {
            PreworldRoot::Screen => self.screen_tree().map(|(m, r)| &m.elements[r]),
            PreworldRoot::Dialog(ctx) => self
                .dialogs
                .open()
                .find(|d| d.context == ctx)
                .map(|d| &d.mgr.elements[d.root]),
        };
        el.and_then(|e| e.inq_property(n))
            .is_some_and(|v| matches!(v, PropValue::Bool(true)))
    }

    /// The new screen root's show (`framework.md` §3.14.1.1 item 5: `CreateRootElement` →
    /// `UpdateForParentVisibilityChange(true)`, whose show arm `Activate`s an element authoring
    /// `activate_on_show` — on a non-root, its root). Neither pre-world screen authors it, so a
    /// screen root becomes active only by a press (item POP6).
    fn screen_shown(&mut self) {
        let Some(n) = self.ui.mp.name_id(b"UICore_Element_activate_on_show") else {
            return;
        };
        let shows = self.screen_tree().is_some_and(|(m, _)| {
            (0..m.elements.len()).any(|i| {
                m.is_shown(i)
                    && matches!(m.elements[i].inq_property(n), Some(PropValue::Bool(true)))
            })
        });
        if shows {
            crate::play::rootactivation::activate_root(self, PreworldRoot::Screen);
            return;
        }
        // The build's own `Update` `TakeFocus`ed (the creator's name field, §6.12.2 step 1) on
        // a root that is not active: only the root remembers it, for its first `Activate`
        // (§3.14.1.1 item 4).
        let kept = self.screen_tree_mut().and_then(|m| {
            let f = m.focus();
            m.set_focus(None);
            f
        });
        if kept.is_some() {
            self.root_activation.remember(PreworldRoot::Screen, kept);
        }
    }

    /// The open dialogs' contexts, before a `MakeDialog` / `CloseDialog`.
    pub(crate) fn open_dialog_contexts(&self) -> Vec<u32> {
        self.dialogs.open().map(|d| d.context).collect()
    }

    /// The dialog roots a `MakeDialog` / `CloseDialog` removed and built — the one model's body
    /// ([`crate::play::rootactivation::dialog_roots_changed`], item POP6).
    pub(crate) fn dialog_roots_changed(&mut self, before: &[u32]) {
        let now = self.open_dialog_contexts();
        if self.dialog_pressed.is_some_and(|(c, _)| !now.contains(&c)) {
            self.dialog_pressed = None;
        }
        crate::play::rootactivation::dialog_roots_changed(self, before, &now, PreworldRoot::Dialog);
    }

    /// The type-5 field 0x2C was dialog `ctx`'s focus holder `old` and lost it: its 0x2F / 0
    /// (`widgets.md` §4.5.4 item 1) — the shared field body.
    fn delete_field_focus_lost(&mut self, ctx: u32, old: Option<usize>) {
        if self.delete_context.map(|(c, _)| c) == Some(ctx) {
            crate::play::dialogfield::focus_lost(
                &mut self.dialogs,
                ctx,
                old,
                &mut self.delete_edit,
            );
        }
    }

    /// A press on the type-5 field 0x2C: `Scrollable::MouseDown`'s `TakeFocus` (any button),
    /// then the left button's caret (`widgets.md` §4.5.4 item 9) — the shared field body.
    fn delete_field_press(&mut self, at: (i32, i32), left: bool) -> bool {
        let Some((ctx, _)) = self.delete_context else {
            return false;
        };
        if !left {
            return crate::play::dialogfield::focus_press(&mut self.dialogs, ctx, at);
        }
        let (shift, now) = (self.shift, self.clock.timer.cur_time());
        crate::play::dialogfield::mouse(
            &mut self.ui,
            &mut self.dialogs,
            ctx,
            &mut self.delete_edit,
            at,
            CaretEdge::Down,
            (shift, now),
        )
    }

    /// A key on the type-5 field 0x2C while it holds the focus — the shared field body
    /// ([`crate::play::dialogfield::key`], `widgets.md` §4.5.4; item POP6). A key it does not
    /// hold is not its own: it falls to the screen.
    fn delete_field_key(&mut self, event: &winit::event::KeyEvent) -> bool {
        let Some((ctx, _)) = self.delete_context else {
            return false;
        };
        let kc = crate::play::dialogfield::KeyCtx {
            meta: self.pre_world_key_meta(),
            shift: self.shift,
            now: self.clock.timer.cur_time(),
            window: self.gfx.as_ref().map(|g| &*g.window),
        };
        let edit = &mut self.delete_edit;
        crate::play::dialogfield::key(&mut self.ui, &mut self.dialogs, ctx, edit, event, &kc)
            .is_some()
    }

    /// The live meta mode for a pre-world key (the mouse device's index, then
    /// [`Frontend::pre_world_meta_mode`]).
    fn pre_world_key_meta(&self) -> u32 {
        let mouse_dev = self
            .ui
            .keymap
            .devices
            .iter()
            .position(|d| d.device_type == crate::keynames::DEVICE_MOUSE)
            .map_or(0, |i| i as u8);
        self.pre_world_meta_mode(mouse_dev)
    }

    /// A release whose press the pre-world dialog layer took (§3.12.3): a captured Button's
    /// `UIElement_Button::MouseUp` ([`dialog_button_up`], `widgets.md` §4.4.4 item 3) — its
    /// message 1, iff armed (left, over, not ghosted), is the commit: `RecvNotice_CloseDialog`
    /// by §4.2.4's result (no pre-world dialog is a ConfirmationMenuDialog, so no Menu
    /// toggles here). A drag off before the release commits nothing. Item POP5.
    fn dialog_mouse_up(&mut self, b: input::Button) -> bool {
        if !std::mem::take(&mut self.dialog_presses[b as usize]) {
            return false;
        }
        let action = match b {
            input::Button::Left => input::SELECT_LEFT,
            input::Button::Right => input::SELECT_RIGHT,
            input::Button::Middle => input::SELECT_MID,
        };
        match dialog_button_up(&mut self.dialogs, &mut self.dialog_pressed, action) {
            Some(Some((ctx, id))) => {
                let result = dialog_commit(&mut self.dialogs, ctx, id);
                self.close_dialog(ctx, result);
            }
            Some(None) => {}
            // The type-5 field's drag release (`widgets.md` §4.5.4 item 12; item POP6).
            None if b == input::Button::Left => {
                if let Some((ctx, _)) = self.delete_context {
                    let (shift, now) = (self.shift, self.clock.timer.cur_time());
                    crate::play::dialogfield::mouse(
                        &mut self.ui,
                        &mut self.dialogs,
                        ctx,
                        &mut self.delete_edit,
                        self.cursor,
                        CaretEdge::Up,
                        (shift, now),
                    );
                }
            }
            None => {}
        }
        true
    }

    /// A click at a display pixel, through the SAME routing
    /// `WindowEvent::MouseInput` takes — the dialog layer first (§4.2), then the
    /// tree. `--probe-frontend`'s one substitution: the OS event queue.
    pub fn synth_click(&mut self, x: i32, y: i32) {
        let n = self.mouse_moved(x, y);
        self.handle_notices(n);
        self.mouse_button(input::Button::Left, true);
        self.mouse_button(input::Button::Left, false);
    }

    /// A press-drag-release at display pixels, through the same routing
    /// [`Frontend::synth_click`] takes. `widgets.md` §4.8's thumb drag is a
    /// press, one or more MOVES, and a release — a click cannot express it, and
    /// the intermediate move is the whole gesture: `p = reset + Δpx / active`
    /// is computed on the MOVE, not on the release.
    ///
    /// A press an open dialog takes ends the gesture there — its release goes to the dialog
    /// (§3.12.3), at the press point.
    pub fn synth_drag(&mut self, from: (i32, i32), to: (i32, i32), shift: bool) {
        let n = self.mouse_moved(from.0, from.1);
        self.handle_notices(n);
        self.press_activation();
        if self.dialog_mouse_down(input::Button::Left) {
            self.dialog_mouse_up(input::Button::Left);
            return;
        }
        let n = self.mouse_press(input::Button::Left);
        self.handle_notices(n);
        self.shift = shift;
        // A midpoint, then the target: one move is enough for §4.8's law, two
        // are what a hand produces, and the second proves the drag TRACKS
        // rather than jumping once.
        for at in [((from.0 + to.0) / 2, (from.1 + to.1) / 2), to] {
            let n = self.mouse_moved(at.0, at.1);
            self.handle_notices(n);
        }
        let n = self.mouse_release(input::Button::Left);
        self.handle_notices(n);
        self.shift = false;
    }

    /// The absolute box of one element on the live screen, for a scripted click.
    pub fn element_rect(&self, id: u32) -> Option<Rect> {
        match (self.screen.as_ref(), self.chargen.as_ref()) {
            (Some(s), _) => s.mgr.get_element(id).map(|i| s.mgr.abs_rect(i)),
            (None, Some(c)) => c.mgr.get_element(id).map(|i| c.mgr.abs_rect(i)),
            _ => None,
        }
    }

    /// How many rows the list currently carries — the precondition every leg of
    /// `--probe-frontend` asserts before it clicks anything.
    pub fn row_count(&self) -> usize {
        self.screen.as_ref().map_or(0, |s| s.list.rows.len())
    }

    // The four accessors `--probe-frontend`'s A2.2b creation legs read the
    // creation screen through (§6.1/§6.2/§6.6.1).

    /// Which creation page is up (`ECGProgress`), or `None` when the creation
    /// screen is not the one built.
    pub fn chargen_page(&self) -> Option<u32> {
        self.chargen.as_ref().map(|c| c.shell.page)
    }

    /// The display the creation screen was CONSTRUCTED against — §3.2.1's
    /// resize-THEN-build law, asserted the same way `CharManagement::built_at`
    /// is, because a screen built at the play size and re-anchored a frame
    /// later ends up looking identical.
    pub fn chargen_built_at(&self) -> Option<(u32, u32)> {
        self.chargen.as_ref().map(|c| c.built_at)
    }

    /// §6.6.1: a fresh screen is ALWAYS a random character. `(heritage,
    /// gender, template, startArea)` — a blank one is `(0, 0, -1, -1)`, so the
    /// leg can tell "randomized" from "never ran" rather than trusting a flag.
    pub fn chargen_rolled(&self) -> Option<(u32, u32, i32, i32)> {
        self.chargen.as_ref().map(|c| {
            let s = &c.shell.state;
            (s.heritage_group, s.gender, s.template, s.start_area)
        })
    }

    /// The page slot the tree currently SHOWS — read off the tree, not off the
    /// model, so the check is what a player sees. `None` if the creation screen
    /// is not up or (the failure this exists to catch) more than one slot is
    /// visible at once.
    pub fn chargen_shown_slot(&self) -> Option<u32> {
        let c = self.chargen.as_ref()?;
        let shown: Vec<u32> = chargen::PAGES
            .iter()
            .filter(|p| c.mgr.get_element(p.slot).is_some_and(|i| c.mgr.is_shown(i)))
            .map(|p| p.slot)
            .collect();
        (shown.len() == 1).then(|| shown[0])
    }

    // The five accessors `--probe-frontend`'s A2.1e legs read the screen through.

    /// The clickable box of list row `index` — the row's Text child, which is
    /// the element §5.3 step 4 makes mouse-visible (a Text is mouse-TRANSPARENT
    /// by class, so the row itself is not what a click lands on).
    pub fn row_rect(&self, index: usize) -> Option<Rect> {
        let s = self.screen.as_ref()?;
        let r = *s.rows.get(index)?;
        let t = s.text_child(r).unwrap_or(r);
        Some(s.mgr.abs_rect(t))
    }

    /// The last row of the list that can actually be entered — a live (non-greyed)
    /// character that is **not** the one step 8's third rung would pick on its own.
    /// `--probe-frontend` selects this one precisely so that "did the screen
    /// remember?" and "did it fall back to the first row?" give different answers.
    pub fn last_live_row(&self) -> Option<usize> {
        let s = self.screen.as_ref()?;
        s.list.rows.iter().rposition(|r| !r.greyed)
    }

    /// The screen row §5.3 step 8's third rung names — step 5's candidate,
    /// the wire-first non-greyed entry (§5.3.1), located in the drawn list. A
    /// return leg that wants to tell "remembered" from "fell back" must enter
    /// on some OTHER row (CS1: before it, rung 3 was always drawn row 0).
    pub fn fallback_row(&self) -> Option<usize> {
        let s = self.screen.as_ref()?;
        let slot = s.list.fallback_slot?;
        s.list.rows.iter().position(|r| r.slot == slot)
    }

    /// The last live row that is not `except` — the probe's pick when no
    /// `--character` names one.
    pub fn last_live_row_except(&self, except: Option<usize>) -> Option<usize> {
        let s = self.screen.as_ref()?;
        s.list.rows.iter().rposition(|r| {
            !r.greyed && Some(r.slot) != except.and_then(|i| s.list.rows.get(i)).map(|r| r.slot)
        })
    }

    /// Which row the TREE is drawing as selected — the element in `charselect`'s
    /// state 6 or 7, not the model's index. Asserting the model would assert the
    /// thing the fix writes; this asserts what a player sees.
    pub fn highlighted_row(&self) -> Option<usize> {
        let s = self.screen.as_ref()?;
        s.rows.iter().position(|&r| {
            matches!(
                s.mgr.elements[r].cur_state,
                charselect::STATE_SELECTED | charselect::STATE_SELECTED_ROLLOVER
            )
        })
    }

    /// The name in row `index`.
    pub fn row_name(&self, index: usize) -> Option<String> {
        let s = self.screen.as_ref()?;
        s.list.rows.get(index).map(|r| r.name.clone())
    }

    /// The live row carrying this name, if the account has one.
    pub fn row_named(&self, name: &str) -> Option<usize> {
        let s = self.screen.as_ref()?;
        s.list.rows.iter().position(|r| !r.greyed && r.name == name)
    }

    /// Any row carrying this name, greyed or not, with whether it IS greyed —
    /// A2.2c's delete/restore legs need to tell "gone" from "pending delete",
    /// and [`Frontend::row_named`] deliberately answers only for live rows.
    pub fn row_named_any(&self, name: &str) -> Option<(usize, bool)> {
        let s = self.screen.as_ref()?;
        s.list
            .rows
            .iter()
            .position(|r| r.name == name)
            .map(|i| (i, s.list.rows[i].greyed))
    }

    /// Every row's `(name, greyed)` in list order — what `--probe-frontend`'s
    /// restore leg asserts the ORDER of, because §5.3's two passes (step 6
    /// alphabetical by `wcscmp`, step 7 greyed to the end) are the thing a
    /// repaint has to have re-run. Checking only that a row is no longer red
    /// would pass over a list that never re-sorted.
    pub fn rows_snapshot(&self) -> Vec<(String, bool)> {
        self.screen.as_ref().map_or(Vec::new(), |s| {
            s.list
                .rows
                .iter()
                .map(|r| (r.name.clone(), r.greyed))
                .collect()
        })
    }

    /// The word §5.2's delete confirmation wants typed — the string table's
    /// own, not the character's name.
    pub fn delete_confirmation_word(&self) -> String {
        self.ui
            .strings
            .get_named(chargen::heritage::STRINGS, DELETE_CHARACTER_RESPONSE)
            .map(|e| e.render(|_| None).trim().to_string())
            .unwrap_or_default()
    }

    /// §5.3's RESTORE/DELETE visibility, as the TREE has it: `(restore,
    /// delete)`. They share one box, so exactly one is ever shown — which is
    /// why a probe must READ this rather than click the box.
    pub fn restore_delete_visibility(&self) -> Option<(bool, bool)> {
        let s = self.screen.as_ref()?;
        let vis = |id: u32| {
            s.mgr
                .get_element(id)
                .map(|i| s.mgr.is_shown(i))
                .unwrap_or(false)
        };
        Some((
            vis(charselect::element::RESTORE),
            vis(charselect::element::DELETE),
        ))
    }

    /// A2.2c: type a whole string into whichever pre-world field has the
    /// keyboard, through the SAME [`Frontend::type_into_field`] the OS path
    /// reaches. Only winit's `KeyEvent` translation is skipped.
    pub fn synth_text(&mut self, text: &str) {
        for ch in text.chars() {
            self.type_into_field(FieldKey::Char(ch));
        }
    }

    /// The creation screen's state, for the create legs: `(page, name in the
    /// state, verification, awaiting the set)`.
    pub fn chargen_create_state(&self) -> Option<(u32, String, u32, bool)> {
        self.chargen.as_ref().map(|c| {
            (
                c.shell.page,
                c.shell.state.name.clone(),
                c.verification,
                c.awaiting_char_set_for_login,
            )
        })
    }

    /// The screen's composed pixels. Nothing 3D is behind it, so the canvas IS
    /// the frame.
    /// The screen tree's draw list — the character screen, the creation screen, the intro,
    /// or the data-patch page, whichever is up (the order `compose` has always used).
    pub fn front_items(&self) -> Option<Vec<ac_ui::draw::DrawItem>> {
        let intro = self.intro_items();
        let items = match (self.screen.as_ref(), self.chargen.as_ref()) {
            (Some(s), _) => {
                let scopes = [charselect::element::CHARACTER_LIST];
                let ctx = DrawCtx {
                    origin: (0, 0),
                    text_props: TextProps::from_master(&self.ui.mp),
                    strings: Some(&self.ui.strings),
                    cell_chrome: None,
                    scopes: &scopes,
                    alpha_of: None,
                };
                // Every value is written into the tree (item DD1 stage 2).
                build_draw_list(&s.mgr, s.root, &ac_ui::binding::NoBindings, &ctx)
            }
            // §6: the creation screen composes the same way, with its two
            // `ListBox` hosts declared as scopes so a cloned row's Texts
            // reach `PageBindings::text_in` rather than the element-id map.
            (None, Some(c)) => {
                let ctx = DrawCtx {
                    origin: (0, 0),
                    text_props: TextProps::from_master(&self.ui.mp),
                    strings: Some(&self.ui.strings),
                    cell_chrome: None,
                    scopes: &chargen::SCOPES,
                    alpha_of: None,
                };
                build_draw_list(&c.mgr, c.root, &ac_ui::binding::NoBindings, &ctx)
            }
            (None, None) => match intro {
                Some(i) => i,
                None => match self.credits_items() {
                    Some(c) => c,
                    None => match self.datapatch_items() {
                        Some(d) => d,
                        None => self.disconnected_items()?,
                    },
                },
            },
        };
        Some(items)
    }

    /// The showing tooltip's draw list (`framework.md` §3.19.6), empty with none.
    pub fn tooltip_items(&self) -> Vec<ac_ui::draw::DrawItem> {
        let Some(t) = self.tooltips.showing() else {
            return Vec::new();
        };
        let ctx = DrawCtx {
            origin: (0, 0),
            text_props: TextProps::from_master(&self.ui.mp),
            strings: Some(&self.ui.strings),
            cell_chrome: None,
            scopes: &[],
            alpha_of: None,
        };
        // The text is written into the tooltip's tree (item DD1).
        build_draw_list(&t.mgr, t.root, &ac_ui::binding::NoBindings, &ctx)
    }

    /// **`UIElementManager::DrawDirtyRegions` for the front end** (`widgets.md` §3.1.5, item
    /// DD1 stage 3): the screen's tree, every open dialog and the tooltip, each tree's
    /// owners as retained surfaces redrawn where their writes marked them
    /// ([`crate::play::uiframe::draw_owners`]) — the same body the HUD draws with. The
    /// intro movie's frame is laid 1:1 into its element's rect (`frontend.md` §3.7.3.2)
    /// in whichever of its owner's rects is redrawn; a new frame marks the element.
    pub fn draw_ui_frame(&mut self) {
        use crate::play::uiquads::{TREE_DIALOG, TREE_FRONT, TREE_TOOLTIP};
        let Some(main) = self.front_items() else {
            return;
        };
        let dialogs: Vec<Vec<ac_ui::draw::DrawItem>> = self
            .dialogs
            .open()
            .map(|d| self.ui.dialog_items(d))
            .collect();
        let tooltip = self.tooltip_items();
        // Item FX20 — every tree's `replaced` record (`widgets.md` §3.1.4) drained at its list
        // build, with the one body the HUD's trees drain with; the front end re-derives each of
        // these lists whole every frame, so every owner is laid off the current boxes and the
        // answer is unused.
        for m in self
            .screen
            .as_mut()
            .map(|s| &mut s.mgr)
            .into_iter()
            .chain(self.chargen.as_mut().map(|c| &mut c.mgr))
            .chain(self.intro.as_mut().map(|i| &mut i.mgr))
            .chain(self.credits.as_mut().map(|c| &mut c.mgr))
            .chain(self.datapatch.as_mut().map(|d| &mut d.mgr))
            .chain(self.disconnected.as_mut().map(|d| &mut d.mgr))
            .chain(self.dialogs.open_mut().map(|d| &mut d.mgr))
            .chain(self.tooltips.showing_mut().map(|t| &mut t.mgr))
        {
            let _ = m.take_replaced_owners(|_, _| false);
        }
        self.ui.preload(&main);
        for d in &dialogs {
            self.ui.preload(d);
        }
        self.ui.preload(&tooltip);
        // Item UM4: the links the UI's image writes posted, and the RENDERSURFACE FIFO tick.
        let now = self.clock.timer.cur_time();
        self.ui.apply_media_links(now);
        // §6.17 (items CG3, DV2): the shown creator page's 3-D view is a `UIViewportObject` —
        // no surface; its scene is made or kept, ticked and aimed here and drawn into the
        // frame's hole at present (`ui/widgets.md` §4.7, §3.1.5 item 2).
        let target = self.gfx.as_ref().map(|g| {
            (
                Overlay::target_format(g.config.format),
                (g.config.width, g.config.height),
            )
        });
        self.view_hole = target.and_then(|(format, size)| self.chargen_view_hole(format, size));
        let holes: Vec<u32> = self.view_hole.into_iter().collect();
        let Some(g) = self.gfx.as_mut() else {
            return;
        };
        let main_mgr: Option<&mut ac_ui::tree::UiManager> = if let Some(s) = self.screen.as_mut() {
            Some(&mut s.mgr)
        } else if let Some(c) = self.chargen.as_mut() {
            Some(&mut c.mgr)
        } else if let Some(i) = self.intro.as_mut() {
            Some(&mut i.mgr)
        } else if let Some(c) = self.credits.as_mut() {
            Some(&mut c.mgr)
        } else if let Some(d) = self.datapatch.as_mut() {
            Some(&mut d.mgr)
        } else {
            self.disconnected.as_mut().map(|d| &mut d.mgr)
        };
        let mut chunks = vec![crate::play::uiframe::Chunk {
            tag: TREE_FRONT,
            items: std::sync::Arc::new(main),
            generation: None,
            splices: Vec::new(),
            mgr: main_mgr,
        }];
        let mut dmgrs = self.dialogs.open_mut().map(|d| &mut d.mgr);
        for (i, items) in dialogs.into_iter().enumerate() {
            chunks.push(crate::play::uiframe::Chunk {
                tag: TREE_DIALOG + i as u32,
                items: std::sync::Arc::new(items),
                generation: None,
                splices: Vec::new(),
                mgr: dmgrs.next(),
            });
        }
        chunks.push(crate::play::uiframe::Chunk {
            tag: TREE_TOOLTIP,
            items: std::sync::Arc::new(tooltip),
            generation: None,
            splices: Vec::new(),
            mgr: self.tooltips.showing_mut().map(|t| &mut t.mgr),
        });
        crate::play::uiframe::draw_owners(
            &mut g.ui,
            &g.device,
            &g.queue,
            chunks,
            crate::play::uiframe::FrameInputs {
                surfaces: &self.ui.surfaces,
                display: self.ui.display,
                extra: Default::default(),
                top: Vec::new(),
                holes: &holes,
            },
            &mut |_, _| None,
        );
    }

    /// The screen's composed pixels, whole (the `--probe-frontend` captures). The window
    /// draws [`Frontend::draw_ui_frame`] instead.
    pub fn compose(&mut self) -> Option<Vec<u8>> {
        let items = {
            let main = self.front_items()?;
            // Item VP2: the same object sync the window frame runs (`uiframe::sync_owners`);
            // an owner over the 2048 px cap composites nothing.
            let found = ac_ui::draw::owner_spans(&main);
            // Item UT2: each owner's region Graphic decoded first (a mode-2 owner's size).
            for d in crate::play::uiframe::region_graphics(&found) {
                self.ui.surface(d);
            }
            let surfaces = &self.ui.surfaces;
            let graphic = |d: u32| crate::play::uiframe::decoded_size(surfaces.get(&d));
            let refused = if let Some(s) = self.screen.as_mut() {
                crate::play::uiframe::sync_owners(&mut s.mgr, &found, &graphic)
            } else if let Some(c) = self.chargen.as_mut() {
                crate::play::uiframe::sync_owners(&mut c.mgr, &found, &graphic)
            } else if let Some(i) = self.intro.as_mut() {
                crate::play::uiframe::sync_owners(&mut i.mgr, &found, &graphic)
            } else if let Some(c) = self.credits.as_mut() {
                crate::play::uiframe::sync_owners(&mut c.mgr, &found, &graphic)
            } else {
                Default::default()
            };
            let mut items = ac_ui::draw::without_owners(&main, &refused);
            // Item UT2: a stretched owner is captured stretched (`widgets.md` §3.1.6 (b)).
            if let Some(s) = self.screen.as_ref() {
                ac_ui::draw::with_surfaces(&mut items, &s.mgr);
            } else if let Some(c) = self.chargen.as_ref() {
                ac_ui::draw::with_surfaces(&mut items, &c.mgr);
            } else if let Some(i) = self.intro.as_ref() {
                ac_ui::draw::with_surfaces(&mut items, &i.mgr);
            } else if let Some(c) = self.credits.as_ref() {
                ac_ui::draw::with_surfaces(&mut items, &c.mgr);
            }
            // §4.2: the dialog is a separate tree in display coordinates,
            // composed onto the same canvas last.
            for d in self.dialogs.open() {
                items.extend(self.ui.dialog_items(d));
            }
            // `framework.md` §3.19.6: a tooltip is its own root with a
            // one-showing lifetime, drawn over everything — the same way the
            // gameplay HUD composes it, and after the dialogs for the same
            // reason.
            items.extend(self.tooltip_items());
            items
        };
        // Item FX9: the intro movie's frame is its element's own surface raster
        // (`frontend.md` §3.7.3.2) — `with_surfaces` above carries it in.
        Some(self.ui.compose_canvas(&items, &mut |_, _| None))
    }

    pub fn frame(&mut self) {
        self.ticks += 1;
        // `Client::UseTime` → `Timer::update_time`, before the net pump; then
        // `SmartBox::UseTime`'s share with no world loaded — the physics sweep
        // and `GameTime` keep running (`physics/frame.md` §3.4, `sky.md` §3.12).
        self.clock.latch();
        // Item TEXV1: the creator's preview viewports are the front end's only GfxObj holders.
        let chargen = self.chargen.as_ref();
        self.clock.idle_tick(&|id| {
            chargen.is_some_and(|c| c.appearance_view.holds_gfx(id) || c.summary_view.holds_gfx(id))
        });
        self.tick_front_sound();
        // Item EXT3: the host's pre-world tick; its one action is the epilogue's quit.
        let mut front_actions = Vec::new();
        self.ext.front_tick(&mut front_actions);
        for a in front_actions {
            match a {
                crate::ext::FrontAction::Quit => self.quit = true,
            }
        }
        // §6.17.3: the Appearance page's global message 3 — the zoom, then the rotation.
        self.appearance_view_tick();
        // The same message 3 to the creator's focused edit Text: the caret's blink (item CG5).
        self.chargen_text_tick();
        // ... and to the type-5 dialog's field while it holds the focus (item POP6).
        if let Some((ctx, _)) = self.delete_context {
            let now = self.clock.timer.cur_time();
            let edit = &mut self.delete_edit;
            crate::play::dialogfield::tick(
                &mut self.dialogs,
                ctx,
                edit,
                now,
                self.delete_blink_period,
            );
        }
        // Item UT2 — message 3 to a hot Button held down (`widgets.md` §4.8.5 item 3).
        self.hot_click_tick();
        // Item FT8: message 3 to the pre-world trees' machines and animating bars, from the
        // one table (`framework.md` §4.1) — a dialog's included.
        self.front_broadcast_media_tick();
        // Item OP4 — `SmartBox::UseTime` → `Render::CalcDegLevel` ticks on the pre-world
        // screens too (`world/envcell.md` §3.13.2.2(h)1).
        crate::degrade::calc_deg_level(&self.args.render_preferences().unwrap_or_default());
        // Item UP2: a fatal error ends the run through `run_frontend`'s shutdown.
        if self.exit_error.is_some() {
            return;
        }
        // Item FT5 — `physics/frame.md` §3.7.1 / W1: the UI message queue, drained BEFORE
        // `Client::UseTime` (nothing while the boot holds it — §3.6.6 item 9).
        let ui = self.session.ui_queue_use_time();
        if let Err(e) = self.queue_step(ui) {
            self.exit_error = Some(format!("net: {e}"));
            return;
        }
        // Item FT10 — W1a's stale-request arm (`physics/frame.md` §3.7 W1a, A·R444): the
        // enter-world goes out from this screen, so its 110.0 s test runs here too.
        if self
            .session
            .stale_log_on_request(self.clock.timer.cur_time())
        {
            println!("W1a: the enter-world request went unanswered for 110 s — ServerDied");
            let text = self
                .ui
                .strings
                .get_named(crate::play::datapatch::STRINGS, "ID_NetErr_ConnectionLost")
                .map(|e| e.render(|_| None))
                .unwrap_or_else(|| "ID_NetErr_ConnectionLost".to_string());
            self.flow.recv_notice_server_died(text);
        }
        if let Some(f) = self.fatal.take() {
            self.exit_error = Some(f);
            return;
        }
        if let Err(e) = self.pump_net() {
            self.exit_error = Some(format!("net: {e}"));
            return;
        }
        // Item FT5 — W9i: SmartBox's object-message drain.
        // [DERIVED — `physics/frame.md` §3.7 W9i (item FT5): the pre-world screens run no quantum
        // of their own, so the drain sits right after the read and the logon queue; where
        // retail's `SmartBox::UseTime` falls with no world is not stated.]
        let objects = self.session.smartbox_use_time();
        if let Err(e) = self.queue_step(objects) {
            self.exit_error = Some(format!("net: {e}"));
            return;
        }
        // Item LS2 — `CLCache::UseTime`, ONE queue-5 blob per frame (§3.6.5.1a).
        let ddd = self.session.ddd_use_time();
        self.on_events(&ddd);
        if let Err(e) = send_step(&self.socket, &ddd) {
            self.exit_error = Some(format!("net: {e}"));
            return;
        }
        self.tick_flow();
        self.update_world_name();
        // Item LS2 — `Connect` returns (§3.6.5.2): once the boot mode is committed and the
        // logon connection is up, `UIQueueManager::UseTime` runs — the held queue-9
        // messages (`0xF658`, `0xF7E1`, an early `0xF659`) land on DATAPATCH, not on the
        // still-queued boot word.
        if self.session.ui_queue_held()
            && self.flow.cur_mode() == mode::DATAPATCH
            && self.session.logon_connected()
        {
            let ui = self.session.release_ui_queue();
            println!(
                "UIFlow: the UI queue opens on DATAPATCH (t={:.3})",
                self.t0.elapsed().as_secs_f64()
            );
            self.on_events(&ui);
            if let Err(e) = send_step(&self.socket, &ui) {
                self.exit_error = Some(format!("net: {e}"));
                return;
            }
        }
        if self.quit || self.enter_world.is_some() {
            return;
        }
        if self.gfx.is_none() {
            return;
        }
        // Item FS2 — step 5's `Render::UpdateFromPreferences`, the display compares
        // (§3.10.5.1(b) step 1), before the draw.
        self.update_display_from_preferences();
        // §3.19: one `CheckTooltip` per frame, BEFORE the draw — it may show one.
        self.update_tooltip(self.t0.elapsed().as_secs_f64());
        // Every frame, as `DrawDirtyRegions` does: each owner redrawn where it was marked.
        self.draw_ui_frame();
        let Some(g) = &self.gfx else { return };
        let size = (g.config.width, g.config.height);
        if self.view_depth.as_ref().map(|(s, _)| *s) != Some(size) {
            self.view_depth = Some((
                size,
                ac_render::renderer::create_depth_target(&g.device, size.0, size.1),
            ));
        }
        let Some((_, depth)) = self.view_depth.as_ref() else {
            return;
        };
        let frame = match g.surface.get_current_texture() {
            Ok(f) => f,
            Err(wgpu::SurfaceError::Lost | wgpu::SurfaceError::Outdated) => {
                // Item PP3 — `pipeline.md` §3.10.10 CLIENT 3: reset, then three black presents.
                crate::play::resolution::reset_lost_surface(
                    &g.surface, &g.device, &g.queue, &g.back, &g.window,
                );
                return;
            }
            Err(e) => {
                eprintln!("surface: {e}");
                return;
            }
        };
        // Item VB2: the W x H back buffer, flipped 1:1 below.
        let hud_view = Overlay::attachment_view(&g.back.texture, g.config.format);
        let mut encoder = g.device.create_command_encoder(&Default::default());
        // Retail's pre-world screens are full-screen art over black; there is no world pass
        // behind them, so the clear IS the background. Then the UI's objects in walk order with
        // the creator's Viewport hole in place (item DV2, as the HUD's since DV1).
        let hole = self.view_hole;
        crate::play::doll::record_ui_frame(
            &mut encoder,
            &hud_view,
            &depth.view,
            &g.ui,
            size,
            wgpu::LoadOp::Clear(wgpu::Color::BLACK),
            &|el| {
                if hole == Some(el) {
                    self.chargen_view(el)
                } else {
                    None
                }
            },
        );
        g.back.flip(&mut encoder, &frame.texture);
        g.queue.submit([encoder.finish()]);
        g.window.pre_present_notify();
        frame.present();
        crate::scenetool::end_frame();
        crate::present_log::present(g.config.width, g.config.height, true, "frontend");
    }
}

/// Which half of the client is up. The swap is `ui/frontend.md` §3.2's, one
/// level out: the pre-world screens run until the flow reaches GAMEPLAY, and
/// then the world takes the same window.
pub enum Stage {
    /// Item BOOTWIN1 — `Client::Init` up to `Client::InitUI`'s `Device::Init` is done; the
    /// window, the sound device, the interface and the login are still to come, in that
    /// order, and they come inside the event loop because the window needs it
    /// ([`Boot::init_ui`]).
    Boot(Box<Boot>),
    Front(Box<Frontend>),
    Play(Box<App>),
}

/// **Item BOOTWIN1** — `ui/frontend.md` §3.2.1 "Where the window comes in the boot" (A·R525)
/// row 4, `Client::InitNet`: the net OBJECTS — the socket and the `Session` (`ClientNet` +
/// `PacketController`) — built after the preferences and BEFORE the DAT cache, connected to
/// nothing. No datagram leaves here; the login is [`Boot::init_ui`]'s last step.
pub struct BootNet {
    pub socket: UdpSocket,
    pub session: Session,
}

impl BootNet {
    pub fn new(args: &Args) -> Result<BootNet, String> {
        let socket =
            UdpSocket::bind(("0.0.0.0", args.local_port())).map_err(|e| format!("bind: {e}"))?;
        socket
            .set_nonblocking(true)
            .map_err(|e| format!("set_nonblocking: {e}"))?;
        Ok(BootNet {
            socket,
            session: Session::new(),
        })
    }
}

/// **Item BOOTWIN1** — what `run_frontend` has in hand when the event loop starts: everything
/// §3.2.1 (A·R525) rows 1–6 built (the 800×600 force, the preferences, the net objects, the
/// DAT tables), and nothing of row 7 yet. [`Boot::init_ui`] is row 7 and `Client::Run`'s
/// `Connect`, in the § order.
pub struct Boot {
    pub args: Args,
    pub server: SocketAddr,
    pub net: BootNet,
    pub tables: ac_character::Tables,
    pub spell_table: ac_magic::SpellBook,
    pub device: Device,
    /// Item EXT1: the extensions the `App` will own; the no-op box in the `acre` binary.
    pub ext: Box<dyn crate::ext::Extensions>,
}

impl Boot {
    /// `Client::InitUI` (§3.2.1 A·R525 row 7) then `Client::Run`'s `Connect` (§3.6.6), inside
    /// `resumed` because `Device::Init`'s window needs the `ActiveEventLoop`:
    ///
    /// 1. `Device::Init` — the window created visible, shown, foregrounded, activated and set
    ///    non-topmost (A·R491's rows 7–11, item WIN1 / FGLOG1 unchanged inside
    ///    [`App::create_window_and_device`]), then the device, whose creation presents the
    ///    cleared (black) back buffer (item PP3) — what the window shows until the first
    ///    screen; the § does not say what retail's shows in that gap.
    /// 2. `SoundManager::Init` (`audio/sound.md` §3.1, after `Device::Init`).
    /// 3. `UIElementManager` / the `UIFlow` construction — [`UiEnv::open`] and
    ///    [`Frontend::new`], whose flow queues the boot mode; `gmUIFlow`'s boot cursor
    ///    ([`App::boot_cursor`], §3.17.2). The first screen is committed on the first tick,
    ///    as retail's is on `Connect`'s first `KeepUIAlive` (§3.6.6).
    /// 4. `Connect` — the login sent, the UI queue held (item LS2).
    pub fn init_ui(self, event_loop: &ActiveEventLoop) -> Result<Frontend, String> {
        let Boot {
            mut args,
            server,
            net,
            tables,
            spell_table,
            device,
            ext,
        } = self;
        // §3.2.1: `gmClient::Init` forced 800x600 before `Client::Init` ran,
        // so `Device::Init` hands the already-overridden presentation straight
        // to `CreateWindowExA` -- the window is CREATED at the pre-world size
        // and there is no grow-then-shrink at boot.
        let present = device
            .load_display_preferences(&args.display_preferences())
            .ok_or("display preferences below the 800x600 floor (§3.2.1)")?;
        let mut carry = App::create_window_and_device(
            event_loop,
            present,
            // A2.1e: a fixed caption, never `acre — <character>`.
            WINDOW_TITLE,
            &args.preferences,
            // Item AI2: the pre-world window is titled whatever `WindowStyle` says.
            false,
        )?;
        // `audio/sound.md` §3.1: `SoundManager::Init` runs from `Client::InitUI` after
        // `Device::Init` and before any screen — so the pre-world screens' Button clicks sound
        // (§3.7.3, item CG1). Its table is read through the interface DAT, which is not open yet
        // (the element manager comes after the sound device), so it takes its own handle.
        let sound = {
            let mut portal = Container::open(&args.install.join("client_portal.dat"))
                .map_err(|e| format!("client_portal.dat: {e}"))?;
            crate::play::sound::start_sound_manager(
                &mut args.preferences,
                !args.no_audio_device,
                &mut portal,
                &mut |l| println!("{l}"),
            )
        };
        #[cfg(feature = "probes")]
        if args.probe_frontend.is_some() {
            crate::watchdog::step_global("open-interface");
        }
        println!("loading the interface...");
        let mut ui = UiEnv::open(&args.install)?;
        ui.sound = Some(sound);
        // Item KEYRT1 — the keymap FILE is NOT read here. `gmClient::InitKeymap` has two
        // callers (`types/enums.md` §11.6.2 *When it runs*, A·R521): the keyboard panel's
        // *Load File…* and `gmClient::OnDDDEvent` on `DDD_PatchtimeEnd` — once per
        // connection, before character select ([`Frontend::on_events`]). Until then the
        // live map is the one `UiEnv::open` built.
        let BootNet {
            socket,
            mut session,
        } = net;
        // Item NW1 — the `0xF7E6` from this install's own DATs (`messages-outbound.md` §3.7.3).
        session.set_ddd_response(crate::ddd_response_from_install(&args.install));
        // Item DDD1 (ADR 0014) — the DAT writer for a patching server's data (read-only by
        // default, so nothing is written unless `-rodat` opened the DATs writable).
        session.set_ddd_writer(crate::ddd_write::DddWriter::new(&args.install));
        // The sheet only runs with XP_TABLE in hand, and it has to be there before
        // the login 0x0013 arrives (`types/character.md` §3.5).
        session.set_experience_table(tables.xp.clone());
        session.set_vital_tables(tables.clone());
        let blob = auth::login_blob(&args.account, &args.password, &args.launch.gls_ticket)
            .map_err(|e| e.to_string())?;
        let mut front = Frontend::new(args, socket, session, tables, spell_table, ui, device, ext);
        // `gmUIFlow::gmUIFlow` (§3.17.2): the boot cursor, with the interface open.
        front.cursor_shown =
            App::boot_cursor(event_loop, &mut carry, &front.ui, &mut front.cursor_mgr);
        front
            .ui
            .set_display(carry.config.width, carry.config.height);
        front.gfx = Some(carry);
        // `Client::Run` → `Connect` (§3.6.6): the login, after everything `InitUI` built.
        println!("logging in to {server}...");
        let step = front.session.start(server, &blob);
        send_step(&front.socket, &step)?;
        // Item LS2 — `frontend.md` §3.6.6 items 8–9: the DDD band one blob per frame, and the UI
        // queue held while connecting (retail's `KeepUIAlive` never drains it). **Item RL1**:
        // this is the BOOT order, once per connection — only the process's first front end holds;
        // the one rebuilt after a log-off (`Client::leave_world`) carries a released session.
        front.session.hold_for_boot();
        Ok(front)
    }
}

pub struct Client {
    /// `Option` only so the stage can be MOVED out on the swap — it is `Some`
    /// everywhere except inside [`Client::advance`]'s own body.
    pub stage: Option<Stage>,
    /// `--probe-frontend`'s script, when one is running.
    #[cfg(feature = "probes")]
    pub probe: Option<FrontendProbe>,
    /// Item BOOTWIN1 — [`Boot::init_ui`] failed: the loop was exited with no front end
    /// built and nothing to log off; `run_frontend` returns this.
    pub boot_error: Option<String>,
}

impl Client {
    /// §3.2 step 5 for the GAMEPLAY mode: build the world and hand it the
    /// window. Called after every event, because that is where the frontend's
    /// own frame decided it was done.
    pub fn advance(&mut self, event_loop: &ActiveEventLoop) {
        match &self.stage {
            Some(Stage::Front(f)) if f.enter_world.is_some() || f.quit => {
                self.enter_world(event_loop)
            }
            // Item NW2: DISCONNECTED leaves the world the same way (`ui/frontend.md` §3.4.2).
            Some(Stage::Play(a)) if a.to_char_select || a.to_disconnected => {
                self.leave_world(event_loop)
            }
            _ => {}
        }
    }

    /// §3.2 step 5 for the GAMEPLAY mode: build the world and hand it the
    /// window, at the play resolution.
    pub fn enter_world(&mut self, event_loop: &ActiveEventLoop) {
        let Some(Stage::Front(f)) = self.stage.take() else {
            unreachable!("checked by the caller")
        };
        let mut f = *f;
        if f.quit {
            // §3.5: entering the epilogue ENDS the session, and its element
            // handler answers `Device::Done()`.
            f.device.set_done();
            for out in f.session.logoff() {
                let _ = send(&f.socket, out.to, &out.datagram);
            }
            event_loop.exit();
            return;
        }
        let name = f.enter_world.clone().unwrap_or_default();
        let Frontend {
            args,
            socket,
            session,
            clock,
            tables,
            spell_table,
            ui,
            mut gfx,
            flow,
            mut device,
            ext,
            ..
        } = f;
        // §3.2.1, and it is `gmGamePlayUI`'s CONSTRUCTOR that does this, not
        // the swap: release the 800x600 override *before* `SetupChildren`, so
        // the display has already grown to the play resolution when the HUD
        // lays out and `widgets.md` §3.6's re-anchor runs once, correctly.
        // RESIZE-THEN-BUILD — a client that resizes after building shows one
        // frame of a mis-anchored HUD that retail never shows.
        // Item AI2 (ADR 0005 D7): `WindowStyle` takes effect here, at the world's
        // resize — restyle first, then size. A play size equal to 800x600 has no
        // resize of its own, so a changed style resizes at the play presentation
        // to put the client back at W x H under the new frame.
        let restyled = gfx
            .as_ref()
            .is_some_and(|g| crate::play::app::set_window_style_for(&g.window, true));
        let live = gfx.as_ref().map(|g| (g.config.width, g.config.height));
        let prefs = args.display_preferences();
        let resize = device.gameplay_ui_ctor(&prefs, live).or_else(|| {
            restyled
                .then(|| device.load_display_preferences(&prefs))
                .flatten()
        });
        if let Some(p) = resize {
            apply_presentation(
                gfx.as_mut(),
                p,
                args.preferences.u32("Display.RefreshRate").unwrap_or(0),
            );
        }
        // §3.2.2's frame N: inside the resize only `OnDeviceDisplayModeChange`'s three
        // black presents (`apply_presentation`, A·R306 / A·R376); the frame's one
        // `Present` at `+0x6D` is the first GAMEPLAY frame — the black clear with the
        // gameplay UI over it — which is the App's first frame (`present_without_world`
        // until the player's create). Item ENTER1 (U31): no HUD-less black present here.
        // The world load is NOT here (it is `App::object_create_arm`, at the create).
        println!("preparing the world...");
        let mut app = match build_app(
            args,
            socket,
            session,
            clock,
            name,
            tables,
            spell_table,
            Some(ui),
            flow,
            device,
            ext,
        ) {
            Ok(a) => a,
            Err(e) => {
                eprintln!("{e}");
                event_loop.exit();
                return;
            }
        };
        if let Some(carry) = gfx {
            if let Err(e) = app.adopt_gfx(carry) {
                eprintln!("{e}");
                event_loop.exit();
                return;
            }
        }
        app.check_camera_ids();
        self.stage = Some(Stage::Play(Box::new(app)));
    }

    /// The other direction — §3.4's `gmGamePlayUI::Update` edge. The world is
    /// **destroyed** (§3.2 step 2: the outgoing screen does not persist) and the
    /// window goes back to 800x600 with a fresh selection screen on it.
    ///
    /// The `UiEnv` is re-opened rather than reused. Its `gameplay` tree IS the
    /// outgoing screen — shown panels, scroll offsets, the placements the last
    /// character's PlayerModule put there — and §3.2 destroys that. Re-opening
    /// is a second read of the DATs; rebuilding only the tree in place would be
    /// faster and is the thing to do if it ever shows.
    pub fn leave_world(&mut self, event_loop: &ActiveEventLoop) {
        let Some(Stage::Play(a)) = self.stage.take() else {
            unreachable!("checked by the caller")
        };
        let a = *a;
        let App {
            ext,
            args,
            socket,
            session,
            tables,
            spell_table,
            flow,
            t0,
            clock,
            driver,
            process_sweep,
            atmos,
            dats,
            gfx,
            last_input_event,
            cursor_mgr,
            cursor_shown,
            cursor_cache,
            device: mut display,
            sound,
            pref_shadows,
            ui: world_ui,
            ..
        } = a;
        let mut carry = gfx.map(|g| GfxCarry {
            window: g.window,
            surface: g.surface,
            device: g.device,
            queue: g.queue,
            config: g.config,
            back: g.back,
            present_modes: g.present_modes,
            overlay: g.overlay,
            ui: g.ui,
            // The cursors were prepared by the event loop once and their
            // DIDs do not move, so the cache crosses the swap rather than
            // every icon being handed to winit again.
            cursor_cache,
            pending_client: g.pending_client,
        });
        // §3.2.1's other half: `gmGamePlayUI`'s DESTRUCTOR re-forces 800x600,
        // and the destructor IS §3.2 step 2 -- so the display shrinks BEFORE
        // `gmCharacterManagementUI` is constructed at step 5. That is why the
        // resize is here and not left to the `Resized` event: A2.1b requested
        // the size and let the event finish it, which built the incoming screen
        // against the OUTGOING display for a frame.
        //
        // The re-force is guarded on `Device::m_bIsDone`, so a client shutting
        // down does not resize on the way out.
        //
        // Item AI2 (ADR 0005 D7): the titled pre-world window comes back first, then
        // the 800x600 resize centres it on the outgoing window (§3.10.5.2 row 3).
        let restyled = !display.is_done()
            && carry
                .as_ref()
                .is_some_and(|c| crate::play::app::set_window_style_for(&c.window, false));
        let live = carry.as_ref().map(|c| (c.config.width, c.config.height));
        let prefs = args.display_preferences();
        let resize = display.gameplay_ui_dtor(&prefs, live).or_else(|| {
            restyled
                .then(|| display.load_display_preferences(&prefs))
                .flatten()
        });
        if let Some(p) = resize {
            apply_presentation(
                carry.as_mut(),
                p,
                args.preferences.u32("Display.RefreshRate").unwrap_or(0),
            );
        }
        println!("loading the interface...");
        let mut ui = match UiEnv::open(&args.install) {
            Ok(u) => u,
            Err(e) => {
                eprintln!("{e}");
                event_loop.exit();
                return;
            }
        };
        // Item KEYRT1 — the live keymap survives the swap in memory (`ui/prefs.md` §2.4,
        // `ui/panels.md` §6.33.10, A·R521): it is `CInputManager_WIN32`'s, built by
        // `Device::Init` at start-up and freed at exit, not the gameplay UI's. Nothing on the
        // swap re-reads the keymap FILE or writes it; unsaved edits ride through to character
        // select and back, live the whole time. The map carried here is the world's as the
        // teardown left it — a *Load File…* box open at `Reset` already reloaded the current
        // file into it (TEAR1, §6.7.7 item 9 (d)).
        ui.keymap = world_ui.keymap;
        // The process's `SoundManager` goes back to the pre-world screens (item CG1): one
        // `Client::InitUI` per process (`audio/sound.md` §3.1), not one per world.
        ui.sound = sound;
        // Item ENT1: `--enter` is the LAUNCH's pick only — the list the player logs off to is
        // theirs (a re-entry here would re-enter the same character at once; the owner,
        // 2026-12-03). An auto-relaunch feature would arm it again on purpose.
        let mut args = args;
        args.enter = None;
        let mut front = Frontend::new(args, socket, session, tables, spell_table, ui, display, ext);
        // `physics/frame.md` §3.4: the process clock is NOT the world's. The App's
        // counter base, `Timer` and sweep go back into the front end, which feeds
        // the same clock through character select and hands it to the next world
        // — `Frontend::new`'s fresh one would put `cur_time` back at local zero
        // and the next TimeSync's whole jump into one sweep (WL5d).
        front.clock = crate::clock::ProcessClock::carried(
            t0,
            clock,
            // Item LF4: the body's sweep, or the process sweep a body-less world ran.
            driver.as_ref().map_or(&process_sweep, |d| &d.sim.sweep),
            atmos,
            Some(dats.region().game_time.clone()),
            // Item FX6 (LO4): `m_ttLastInputEvent` is the process's, not the world's.
            last_input_event,
        );
        front.flow = flow;
        // Item TEAR1 — `Render::UpdateFromPreferences`' `Current_Display_*` shadows are the
        // process's, so the pre-world frame compares against what the world's last frame saw:
        // a Resolution confirm reverted by `Reset` (`panels.md` §6.7.7 item 9 (d), A·R520) is
        // a difference there, and `ChangePresentation` runs again under the force. A world
        // that drew no frame left no shadow; the store's seed stands.
        if !pref_shadows.is_first_time {
            front.display_shadow = pref_shadows.display;
        }
        front.cursor_mgr = cursor_mgr;
        front.cursor_shown = cursor_shown;
        // The freshly re-opened `UiEnv` learns the display the resize above
        // already applied, so the incoming screen lays out against it.
        if let Some(c) = &carry {
            front.ui.set_display(c.config.width, c.config.height);
        }
        front.gfx = carry;
        self.stage = Some(Stage::Front(Box::new(front)));
    }
}

impl ApplicationHandler for Client {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        match self.stage.as_mut() {
            // Item BOOTWIN1: `Client::InitUI` from `Device::Init` on, then `Connect`
            // (`ui/frontend.md` §3.2.1 A·R525 row 7) — here, because the window needs
            // the live event loop; the stage is Front once the front end holds it all.
            Some(Stage::Boot(_)) => {
                let Some(Stage::Boot(b)) = self.stage.take() else {
                    unreachable!("matched above")
                };
                match b.init_ui(event_loop) {
                    Ok(front) => self.stage = Some(Stage::Front(Box::new(front))),
                    Err(e) => {
                        eprintln!("init: {e}");
                        self.boot_error = Some(e);
                        event_loop.exit();
                    }
                }
            }
            Some(Stage::Front(_)) => {}
            Some(Stage::Play(a)) => a.resumed(event_loop),
            None => {}
        }
    }

    fn window_event(&mut self, event_loop: &ActiveEventLoop, id: WindowId, event: WindowEvent) {
        match self.stage.as_mut() {
            Some(Stage::Front(f)) => f.window_event(event_loop, event),
            Some(Stage::Play(a)) => a.window_event(event_loop, id, event),
            Some(Stage::Boot(_)) | None => {}
        }
        self.advance(event_loop);
    }

    fn device_event(&mut self, el: &ActiveEventLoop, id: DeviceId, event: DeviceEvent) {
        if let Some(Stage::Play(a)) = self.stage.as_mut() {
            a.device_event(el, id, event);
        }
    }

    fn about_to_wait(&mut self, el: &ActiveEventLoop) {
        match self.stage.as_mut() {
            Some(Stage::Front(f)) => {
                if let Some(g) = &f.gfx {
                    g.window.request_redraw();
                }
            }
            Some(Stage::Play(a)) => a.about_to_wait(el),
            Some(Stage::Boot(_)) | None => {}
        }
        // **The probe steps BEFORE the stage advances.** `Client::advance` is
        // what builds the world on a GAMEPLAY swap, and the A2.2c create leg's
        // whole assertion lives in the tick between the swap committing and
        // that build (which, before B.2, refused a freshly created character's
        // interior cell and ended the process). Stepping first lets the leg see
        // the swap it is about; every other leg is unaffected because they wait
        // on a stage that is already settled.
        #[cfg(feature = "probes")]
        self.probe_step(el);
        self.advance(el);
    }
}

impl Frontend {
    /// `Device::WndProc`'s `ForwardToInputManager` for the pre-world screens: every key, on
    /// whichever screen is up (the credits, the intro, the creator's fields, the selection
    /// screen's Escape).
    fn front_key_event(&mut self, event: &winit::event::KeyEvent) {
        // Item FX6 (LO4) — `FireInputEvent` stamps `m_ttLastInputEvent` for every
        // event it fires, on every screen (`messages-outbound.md` §3.22.5.1); the OS
        // auto-repeat `GenerateKeyboardEvent` drops never reaches it.
        if !event.repeat {
            self.clock.stamp_input();
        }
        // §3.8.3: the input manager's held set, for `IsMetaKeyDown` of the three
        // left-hand modifiers — every press and release, whatever screen is up.
        let down = event.state == ElementState::Pressed;
        match event.physical_key {
            PhysicalKey::Code(KeyCode::ControlLeft) => self.left_meta.0 = down,
            PhysicalKey::Code(KeyCode::AltLeft) => self.left_meta.1 = down,
            PhysicalKey::Code(KeyCode::ShiftLeft) => self.left_meta.2 = down,
            _ => {}
        }
        // Item CE1 — `gmCreditsUI` registers input map 9 ALONE (§3.8.4): ESC →
        // `EscapeKey`, ENTER → `AcceptInput`, and `OnAction` answers either on EITHER
        // edge (§3.8.8). No text mode, no character handler: every other key is
        // nothing. A held key's repeats are not new edges.
        if self.credits.is_some() {
            if !event.repeat
                && matches!(
                    event.physical_key,
                    PhysicalKey::Code(KeyCode::Escape | KeyCode::Enter | KeyCode::NumpadEnter)
                )
            {
                self.credits_on_action();
            }
            return;
        }
        // §5.2: `OnAction` answers input action 0x27 with the exit
        // confirmation, so the screen has a keyboard escape as well as
        // the button.
        // §5.2: `OnAction` answers input action **0x27** with the exit
        // confirmation, so the screen has a keyboard escape as well as
        // the button — the same `MakeConfirmExitDialog`, not a shortcut
        // past it.
        //
        // Nothing in §5.2 binds Enter here — the two ways INTO the world
        // are the ENTER button and a row's double-click — so no third
        // one is invented.
        if event.state != ElementState::Pressed {
            return;
        }
        // Item LS1 — the intro's input (`frontend.md` §3.7.5): map 9 binds ESC →
        // `EscapeKey` 0x27 and ENTER → `AcceptInput` 0x25; every other key reaches
        // `CharacterHandler` as the character it types. One gesture, one arm; a
        // held key's repeats are not new start edges.
        if self.intro.is_some() {
            if event.repeat {
                return;
            }
            match event.physical_key {
                PhysicalKey::Code(KeyCode::Escape) => {
                    self.intro_on_action(crate::play::intro::ACTION_ESCAPE)
                }
                PhysicalKey::Code(KeyCode::Enter | KeyCode::NumpadEnter) => {
                    self.intro_on_action(crate::play::intro::ACTION_ACCEPT_INPUT)
                }
                _ => {
                    if let Some(t) = event.text.as_ref() {
                        for c in t.chars() {
                            self.intro_character(c);
                        }
                    }
                }
            }
            return;
        }
        // A2.2c: two text fields live on these screens — §6.12's name
        // entry and §5.2's type-5 delete confirmation — and while one
        // has the keyboard it takes it, exactly as the chat entry does
        // on the gameplay side. §5.2.0 fact 7 (A·R514, item POP7): the focused
        // editable Text's maps 1 / 7 / 8 are registered at 3000 on focus gain,
        // newer than any screen's map 9, so they walk FIRST — Escape and Enter
        // are the field's `OnAction` 0x27 / 0x25, consumed either way (a
        // `RelinquishFocus` only with the field's `lose_focus_on_*` bit); the
        // screen never sees them.
        // Item POP6: the type-5 dialog's field 0x2C, while it holds the focus.
        if self.delete_field_key(event) {
            return;
        }
        // Item PS1 (U130): the creator's focused edit Text takes maps 7 / 8 first.
        if self.creator_edit_control_key(event) {
            return;
        }
        if let Some(k) = FieldKey::from_event(event) {
            // Item FX7 — `widgets.md` §4.5.4 (A·R431): a key's repeat is the key map's,
            // never the OS's — on a creator field an OS auto-repeat Backspace is not a
            // press, as the arrows and Delete above already read it.
            if event.repeat && k == FieldKey::Backspace && self.creator_focused_field().is_some() {
                return;
            }
            if self.type_into_field(k) {
                return;
            }
        }
        // Item POP7 — `ui/frontend.md` §5.2.0 (A·R514): the key is routed by the input-map
        // walk, never by which root is active or whether a dialog is up. A focused editable
        // Text's map 7 walked first above and consumed Escape / Enter. Otherwise the only
        // live layer binding plain Escape pre-world is the SELECTION screen's map 9 (3000),
        // registered by its constructor, under every dialog: its `OnAction` compares the
        // action with `0x27` and nothing else → `MakeConfirmExitDialog` (the latch, queue 2),
        // consumed. The creator registers no map and no shipped layer live there binds
        // Escape or F1 (§6.3.1 CORRECTED): Escape does nothing — `DoExit` is the Exit
        // button's alone. The data-patch and disconnected screens register no map either
        // (§3.4.2 "Keys: none"; §6.3.1: map 9's registrants are the intro, credits and
        // selection screens).
        if event.physical_key == PhysicalKey::Code(KeyCode::Escape) && self.screen.is_some() {
            self.make_confirm_exit_dialog();
        }
    }

    pub fn window_event(&mut self, event_loop: &ActiveEventLoop, event: WindowEvent) {
        match event {
            WindowEvent::CloseRequested => {
                // `Device::Done()` (§3.5 / §3.2.1): the shutdown latch. Set
                // it BEFORE anything tears a screen down, so `gmGamePlayUI`'s
                // destructor does not resize the window on the way out.
                self.device.set_done();
                for out in self.session.logoff() {
                    let _ = send(&self.socket, out.to, &out.datagram);
                }
                event_loop.exit();
            }
            // Item FT7 — `Device::m_bIsActiveApp`: `DoFrameSleep`'s arm (W12).
            WindowEvent::Focused(f) => {
                crate::play::win32::note_focus_event(f);
                self.set_active_app(f)
            }
            WindowEvent::Resized(size) => {
                // Item FT7 — `SIZE_MINIMIZED` → `Deactivate`: `m_bIsActiveApp` clear.
                if size.width == 0 || size.height == 0 {
                    self.set_active_app(false);
                }
                // §3.2.2 (item PS3c): a window resize never drives a device
                // resize — `WM_SIZE` acts only on `SIZE_MINIMIZED`. The echo of
                // `apply_presentation`'s own `SetWindowPos` (leaving the world:
                // the play size back to 800×600) finds the device already at
                // this size; any other size is the OS's and the device keeps
                // its own. The screen was laid out against the presentation
                // when it was built (§3.2.1: resize-then-build).
                // Item VB2: the echo is of the swap chain's client size; the device is W x H.
                let device = self.gfx.as_ref().map(|g| g.back.client());
                if size.width != 0 && size.height != 0 && device != Some((size.width, size.height))
                {
                    // Item LNXWIN1 (off Windows only; `false` on Windows): the logout resize
                    // to 800×600 and the full-screen boot window are not always applied at
                    // the request (LNXWIN2: X11 finishes it here; a Wayland stateful
                    // configure answers the old size), so the swap chain is re-made at the
                    // client size the window got. The device stays W x H.
                    let followed = self.gfx.as_mut().is_some_and(|g| {
                        crate::play::resolution::swap_chain_follows_window(
                            &g.device,
                            &g.surface,
                            &g.config,
                            &mut g.back,
                            (size.width, size.height),
                        )
                    });
                    if !followed {
                        println!(
                            "window: the OS resized the window to {}x{} — the device stays at {:?} (§3.2.2)",
                            size.width, size.height, device
                        );
                    }
                }
                // Item LNXWIN2 (off Windows only; nothing pending on Windows): the size the
                // presentation change asked for is requested again when the compositor's
                // configure landed another; a synchronous answer re-makes the swap chain at
                // it, as a `Resized` would.
                if size.width != 0 && size.height != 0 {
                    if let Some(g) = self.gfx.as_mut() {
                        if let Some(c) = crate::play::resolution::follow_pending(
                            &g.window,
                            &mut g.pending_client,
                            (size.width, size.height),
                        ) {
                            crate::play::resolution::swap_chain_follows_window(
                                &g.device,
                                &g.surface,
                                &g.config,
                                &mut g.back,
                                c,
                            );
                        }
                    }
                }
            }
            WindowEvent::ModifiersChanged(m) => {
                self.shift = m.state().shift_key();
                // Item FS2: Alt held, for `WM_SYSKEYDOWN`'s Enter.
                self.alt = m.state().alt_key();
            }
            WindowEvent::KeyboardInput { event, .. } => {
                // `Device::WndProc`'s key arm: the input manager first ([`Self::front_key_event`]
                // — `ForwardToInputManager`, every screen's handling), then, item FS2
                // (`render/pipeline.md` §3.10.10 (5)(a)), Enter with Alt held sets the
                // full-screen toggle latch (auto-repeats included); the message still goes
                // to `DefWindowProcA`.
                self.front_key_event(&event);
                if crate::play::resolution::is_alt_enter_down(&event, self.alt) {
                    self.device.set_toggle_full_screen_latch();
                }
            }
            // Item WG1 — `MouseLeaveEvent` (`framework.md` §3.12.4).
            WindowEvent::CursorLeft { .. } => {
                let n = self.mouse.mouse_leave_event();
                self.handle_notices(n);
            }
            WindowEvent::CursorMoved { position, .. } => {
                // Item FX6 (LO4): `GetInput`'s mouse move stamps it too (§3.22.5.1).
                self.clock.stamp_input();
                // Item LNXFS1: device coordinates — the identity on Windows and whenever no
                // scale is active; under the scaled full-screen flip the client's scale.
                let (x, y) = crate::play::resolution::client_to_device(
                    self.gfx.as_ref().map(|g| &g.back),
                    position.x,
                    position.y,
                );
                let n = self.mouse_moved(x as i32, y as i32);
                self.handle_notices(n);
            }
            WindowEvent::MouseInput { button, state, .. } => {
                // Item FX6 (LO4): a button is a fired input event (§3.22.5.1).
                self.clock.stamp_input();
                let b = match button {
                    MouseButton::Left => input::Button::Left,
                    MouseButton::Right => input::Button::Right,
                    MouseButton::Middle => input::Button::Middle,
                    _ => return,
                };
                // Item LS1 — map 3 at priority 3000 sits ahead of the element manager
                // (§3.7.5): a button's press is a `Select*` action's start edge, which
                // `OnAction` answers with `NextFrame` and consumes; the release is the
                // end edge and does nothing.
                if self.intro.is_some() {
                    if state == ElementState::Pressed {
                        self.intro_on_action(match b {
                            input::Button::Left => input::SELECT_LEFT,
                            input::Button::Right => input::SELECT_RIGHT,
                            input::Button::Middle => input::SELECT_MID,
                        });
                    }
                    return;
                }
                self.mouse_button(b, state == ElementState::Pressed);
            }
            WindowEvent::RedrawRequested => {
                // §3.10.10 (4): a window drag's `WM_ENTERSIZEMOVE` / `WM_EXITSIZEMOVE` (item PP3).
                if let Some(active) = crate::play::win32::take_size_move() {
                    self.set_active_app(active);
                }
                // Item FS2 — `DoEventLoop`'s Alt+Enter block, after the frame's message drain
                // (§3.10.10 (5)(b)): the preference's own byte written; the frame's display
                // diff ([`Self::update_display_from_preferences`]) carries it through
                // `ChangePresentation`.
                if let Some(v) = crate::play::resolution::do_event_loop_full_screen_toggle(
                    &mut self.device,
                    self.gfx.is_some(),
                    &mut self.args.preferences,
                ) {
                    println!("Alt+Enter: Display.FullScreen := {v} (DoEventLoop, §3.10.10 (5))");
                }
                self.frame();
                // Item FT7 — W12 `Device::DoFrameSleep`, the frame's last call.
                self.device.do_frame_sleep();
                // Item UP2: a fatal error leaves through the run's shutdown.
                if self.exit_error.is_some() {
                    event_loop.exit();
                }
            }
            _ => {}
        }
    }
}

/// **Item BOOTWIN1** — the boot in `ui/frontend.md` §3.2.1's order (A·R525): the caller has
/// run the preferences (row 3), built `net` (row 4, [`BootNet::new`]) and opened the DAT
/// tables (row 5). Here: the 800×600 force (row 1 — before any window, which is what it is
/// for), then the event loop, inside which [`Boot::init_ui`] is row 7 — the window and the
/// device FIRST, then the sound device, the interface, and only then the login.
pub fn run_frontend(
    args: Args,
    server: SocketAddr,
    net: BootNet,
    tables: ac_character::Tables,
    spell_table: ac_magic::SpellBook,
    ext: Box<dyn crate::ext::Extensions>,
) -> Result<(), String> {
    // **The leg this whole item comes from.** Armed before anything else so a
    // hang in the DAT open, the login, or the event loop is bounded the same way
    // a hang in a script step is.
    #[cfg(feature = "probes")]
    if args.probe_frontend.is_some() {
        crate::watchdog::arm_global(crate::watchdog::PROBE_FRONTEND, args.probe_watchdog);
        crate::watchdog::step_global("boot-window");
    }
    #[cfg(feature = "probes")]
    let probe = {
        let front_probe = args.probe_frontend.clone();
        // A2.1e: with `--probe-frontend`, `--character` names the ROW leg 0 selects
        // rather than a character to enter unattended — see [`FrontendProbe::want`].
        let front_char = args.character.clone();
        // A2.1e: `front_char` names leg 0's row.
        front_probe.map(|dir| FrontendProbe::new(dir, (args.width, args.height), front_char))
    };
    // `gmClient::Init` (§3.2.1): the FIRST thing the client does is force
    // 800x600, before `Client::Init` has built a window. Everything after this
    // point reads the device rather than deciding a size for itself, and the
    // `None` here is the abort §3.2.1 gives every caller when the player's
    // display preference is below the hard floor.
    let prefs = args.display_preferences();
    let mut device = Device::new();
    device
        .gm_client_init(&prefs)
        .ok_or("display preferences below the 800x600 floor (§3.2.1)")?;
    let boot = Boot {
        args,
        server,
        net,
        tables,
        spell_table,
        device,
        ext,
    };
    let mut client = Client {
        stage: Some(Stage::Boot(Box::new(boot))),
        #[cfg(feature = "probes")]
        probe,
        boot_error: None,
    };
    // The window needs the loop's `ActiveEventLoop`, so `Client::InitUI`'s window and
    // everything §3.2.1 puts after it run in `resumed` ([`Boot::init_ui`]). Item LNXBACK1:
    // the loop under `acre.ini`'s `DisplayBackend` (`play::eventloop`).
    let event_loop = crate::play::eventloop::create()?;
    let ran = event_loop.run_app(&mut client).map_err(|e| e.to_string());
    // Item FS1: the device's release gives the desktop its display mode back, whichever
    // way the loop ended (a no-op when no full-screen mode was set).
    let _ = crate::play::win32::set_display_mode(None);
    ran?;
    // The scripted verdict, if one was running. It is read BEFORE the log-off
    // below so the exit code cannot depend on whether the goodbye landed.
    #[cfg(feature = "probes")]
    let verdict = client.probe.as_ref().map(|pr| {
        pr.report();
        pr.inconclusive.is_some() || pr.checks.iter().all(|(_, ok)| *ok)
    });
    #[cfg(not(feature = "probes"))]
    let verdict: Option<bool> = None;
    // The window closed: leave cleanly from whichever half was up, and write the
    // user files back (`gmClient::Cleanup`, KM2 / `ui/prefs.md` §2.2). Item UP2: every way
    // out of the loop lands here — the close button, Alt-F4, the epilogue's Exit, a quit
    // from gameplay, and a fatal error (returned AFTER the write).
    let exit_error = match client.stage {
        Some(Stage::Front(mut f)) => {
            for out in f.session.logoff() {
                let _ = send(&f.socket, out.to, &out.datagram);
            }
            f.args.save_user_files(Some(f.ui.keymap_file_bytes()));
            f.exit_error.take()
        }
        Some(Stage::Play(mut a)) => {
            for out in a.session.logoff() {
                let _ = send(&a.socket, out.to, &out.datagram);
            }
            a.args.save_user_files(Some(a.ui.keymap_file_bytes()));
            a.exit_error.take()
        }
        // Item BOOTWIN1: the boot never reached the login — nothing to log off, no front end's
        // files to write; the failure is `boot_error`.
        Some(Stage::Boot(_)) => client.boot_error.take(),
        None => client.boot_error.take(),
    };
    if let Some(e) = exit_error {
        return Err(e);
    }
    if verdict == Some(false) {
        crate::play::consolelog::exit(1);
    }
    Ok(())
}

/// A key on one of the creator's two edit Texts (item CG5) through `UIElement_Text`'s own
/// bodies (`widgets.md` §4.5.4): a character → `CharacterHandler` (a band is replaced, the glyph
/// inserted at the caret); Backspace → `OnAction(BackspaceKey)`. `false` for Enter / Escape,
/// which neither field takes.
fn creator_edit_key(
    edit: &mut ac_ui::edit::EditState,
    text: &mut String,
    key: FieldKey,
    shift: bool,
    now: f64,
) -> bool {
    match key {
        FieldKey::Char(ch) => {
            edit.character_handler(text, ch, now);
        }
        FieldKey::Backspace => {
            // The Backspace arm reads no line records.
            let list = ac_ui::caret::GlyphList::default();
            let lines = ac_ui::edit::Lines {
                list: &list,
                h_just: 0,
                box_w: 0,
            };
            edit.on_action(
                ac_ui::edit::action::BACKSPACE_KEY,
                text,
                &lines,
                shift,
                false,
                false,
                now,
            );
        }
        FieldKey::Enter | FieldKey::Escape => return false,
    }
    true
}

impl Frontend {
    /// The manager of tree `tree` among the pre-world trees (the selection screen, the
    /// creator, the data-patch and disconnected screens, the open dialogs, the showing
    /// tooltip). The intro's tree is NOT answered: its machines run on the intro's own clock
    /// (`tick_intro`).
    fn front_manager_by_tree(&mut self, tree: u32) -> Option<&mut ac_ui::tree::UiManager> {
        if let Some(s) = self.screen.as_mut().filter(|s| s.mgr.tree_id == tree) {
            return Some(&mut s.mgr);
        }
        if let Some(c) = self.chargen.as_mut().filter(|c| c.mgr.tree_id == tree) {
            return Some(&mut c.mgr);
        }
        if let Some(d) = self.datapatch.as_mut().filter(|d| d.mgr.tree_id == tree) {
            return Some(&mut d.mgr);
        }
        if let Some(d) = self.disconnected.as_mut().filter(|d| d.mgr.tree_id == tree) {
            return Some(&mut d.mgr);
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
        None
    }

    /// **Item FT8 — `BroadcastGlobalMessage(3, 0)`'s framework half on the pre-world screens**:
    /// the one table's `Media` and `Scrollbar` listeners whose tree is one of this screen's
    /// (`physics/frame.md` §3.7.3). The screens' own message-3 bodies (the appearance view,
    /// the creator's caret, the hot button) are the calls above; W8b's removals run here too.
    pub fn front_broadcast_media_tick(&mut self) {
        use ac_ui::globalmsg::{Listener, TICK};
        self.ui.gameplay.gm_process_removals();
        let now = self.clock.timer.cur_time();
        let hide = self.ui.hide_prop;
        for l in self.ui.gameplay.gm_listeners(TICK) {
            match l {
                Listener::Media(tree, el) => {
                    if let Some(m) = self.front_manager_by_tree(tree) {
                        m.media_tick(el, now, hide);
                    }
                }
                Listener::Scrollbar(tree, sb) => {
                    if let Some(m) = self.front_manager_by_tree(tree) {
                        m.tick_scrollbar(sb, now);
                    }
                }
                _ => {}
            }
        }
    }
}

/// The pre-world stage's roots on the one activation model (item POP6).
impl crate::play::hud::DialogOwner for Frontend {
    fn owner_dialogs(&mut self) -> (&mut ac_ui::dialog::DialogFactory, &mut UiEnv) {
        (&mut self.dialogs, &mut self.ui)
    }
    fn owner_display(&self) -> (i32, i32) {
        self.dialog_display()
    }
    fn owner_roots_changed(&mut self, before: &[u32]) {
        self.dialog_roots_changed(before);
    }
    fn owner_close_notice(
        &mut self,
        context: u32,
        request: ac_ui::dialog::DialogRequest,
        result: ac_ui::dialog::DialogResult,
        answer: (String, i32),
    ) {
        self.close_dialog_notice(context, request, result, &answer.0);
    }
}

impl crate::play::rootactivation::RootHost<PreworldRoot> for Frontend {
    fn activation(&self) -> &crate::play::rootactivation::RootActivation<PreworldRoot> {
        &self.root_activation
    }

    fn activation_mut(&mut self) -> &mut crate::play::rootactivation::RootActivation<PreworldRoot> {
        &mut self.root_activation
    }

    /// `IsVisible`: a screen root while its screen is built; a dialog root while it is open.
    fn root_visible(&self, root: PreworldRoot) -> bool {
        match root {
            PreworldRoot::Screen => self.screen_tree().is_some(),
            PreworldRoot::Dialog(ctx) => self.dialogs.open().any(|d| d.context == ctx),
        }
    }

    /// The root's remembered focus back into the manager — the holder's 0x2F / 1. On the
    /// creator, the profession value Text's gain selects all (§6.8, item CG1); the name field's
    /// caret blinks again (item CG5). A dialog's: the type-5 field's keys return.
    fn root_activated(&mut self, root: PreworldRoot, focus: Option<usize>) {
        match root {
            PreworldRoot::Screen => {
                if let Some(f) = focus {
                    if self.chargen_focus_attr_value(f) {
                        return;
                    }
                }
                if let Some(m) = self.screen_tree_mut() {
                    m.set_focus(focus);
                }
            }
            PreworldRoot::Dialog(ctx) => {
                crate::play::rootactivation::dialog_root_activated(&mut self.dialogs, ctx, focus);
            }
        }
    }

    /// The manager's focus cleared — the holder's 0x2F / 0 — and kept by the root. On the
    /// creator the profession value Text's loss commits (§6.8, item CG1) and the name field
    /// `Deselect`s (`widgets.md` §4.5.4 item 1); the type-5 field's the same (item POP6). No
    /// pre-world root answers 0x2A, and none passes `deliver` anywhere.
    fn root_deactivated(&mut self, root: PreworldRoot, _deliver: bool) -> Option<usize> {
        match root {
            PreworldRoot::Screen => {
                // The value Text's commit repaints: `Update`'s `TakeFocus(name)` on the root,
                // inactive by now, writes only the root's `m_pFocusElement` — what it keeps.
                if self.chargen.as_ref().is_some_and(|c| c.attr_edit.is_some()) {
                    self.chargen_commit_attr_edit();
                }
                let kept = self.screen_tree_mut().and_then(|m| {
                    let f = m.focus();
                    m.set_focus(None);
                    f
                });
                if let Some(c) = self.chargen.as_mut() {
                    if let Some(f) = c.mgr.get_element(chargen::summary::NAME) {
                        if kept == Some(f) {
                            c.name_edit.deselect();
                            c.mgr.set_text_look(f, None, None);
                        }
                    }
                }
                kept.or(self.root_activation.remembered(PreworldRoot::Screen))
            }
            PreworldRoot::Dialog(ctx) => {
                let kept =
                    crate::play::rootactivation::dialog_root_deactivated(&mut self.dialogs, ctx);
                self.delete_field_focus_lost(ctx, kept);
                kept
            }
        }
    }
}

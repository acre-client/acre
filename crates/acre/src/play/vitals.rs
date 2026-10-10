//! The vitals floats' click, art mode and side-by-side — `ui/panels.md` §6.1.3 (A·R255),
//! item VT1.
//!
//! The art mode is the vitals ROOT's state: `0x10000006` numbers, `0x10000007` art. Both are
//! authored `pass_to_children` down to every label (whose `UICore_Element_hide` flips) and every
//! ornament `0x100004A9` (whose image appears), so one `SetState` on the root restyles the whole
//! float (`widgets.md` §3.4). `gmVitalsUI::ListenToElementMessage` toggles it on a left PRESS
//! (`0x1C`, action 7 or 10) anywhere in the window — the floats' Dragbar / Resizebar replay an
//! action-7 press from the root, so grabbing an edge toggles too. Nothing persists it.
//!
//! Which float shows is the `SideBySideVitals` option (`0x13`, `options_` bit `0x00200000`):
//! `gmGamePlayUI::RecvNotice_PlayerOptionChanged(0x13)` and both floats'
//! `UpdateFromPlayerModule` (PostInit and every login) show exactly one.

use ac_ui::input::Button;
use ac_ui::tree::Widget;

use super::app::App;
use super::hud::{FLOATY_VITALS_SIDE, FLOATY_VITALS_STACKED};
use crate::panels as bind;

/// The numbers state (§6.1.3 item 2).
pub const VITALS_NUMBERS: u32 = 0x1000_0006;
/// The art state.
pub const VITALS_ART: u32 = 0x1000_0007;
/// `SideBySideVitals` — the PlayerOption ordinal (`types/enums.md` §9.4).
pub const SIDE_BY_SIDE_VITALS: u32 = 0x13;

impl App {
    /// The vitals float whose subtree holds `element`, as its root's tree index.
    fn vitals_root_of(&self, element: usize) -> Option<usize> {
        let mgr = &self.ui.gameplay;
        let mut n = Some(element);
        while let Some(k) = n {
            let id = mgr.elements[k].desc.element_id;
            if id == FLOATY_VITALS_STACKED || id == FLOATY_VITALS_SIDE {
                return Some(k);
            }
            n = mgr.elements[k].parent;
        }
        None
    }

    /// `gmVitalsUI::ListenToElementMessage` on the press (§6.1.3 item 3): action 7 or 10
    /// anywhere in the window toggles the root between `0x10000006` and `0x10000007` (any
    /// other state — the build's 0 included — enters `0x10000006`). A Dragbar / Resizebar
    /// replays only an action-7 press. Answers whether it toggled.
    pub fn vitals_press(&mut self, b: Button) -> bool {
        if b != Button::Left {
            return false;
        }
        let Some(over) = self.mouse.over else {
            return false;
        };
        let Some(root) = self.vitals_root_of(over) else {
            return false;
        };
        let action = self.mouse.started_action(Button::Left);
        let chrome = matches!(
            self.ui.gameplay.elements[over].widget,
            Widget::Dragbar | Widget::Resizebar
        );
        let toggles = match action {
            Some(ac_ui::input::SELECT_LEFT) => true,
            Some(ac_ui::input::SELECT_DBL_LEFT) => !chrome,
            _ => false,
        };
        if !toggles {
            return false;
        }
        let next = if self.ui.gameplay.elements[root].cur_state == VITALS_NUMBERS {
            VITALS_ART
        } else {
            VITALS_NUMBERS
        };
        self.ui.gameplay.set_state(root, next);
        self.log(&format!(
            "vitals: {} (state {next:#x})",
            if next == VITALS_ART { "art" } else { "numbers" }
        ));
        true
    }

    /// `PlayerModule::SideBySideVitals` — `false` before the module arrives.
    pub fn side_by_side_vitals(&self) -> bool {
        self.session
            .player_description()
            .and_then(|d| bind::player_option_value(&d.module, SIDE_BY_SIDE_VITALS))
            .unwrap_or(false)
    }

    /// Both floats' `UpdateFromPlayerModule` visibility half, and
    /// `gmGamePlayUI::RecvNotice_PlayerOptionChanged(0x13)` (§6.1.3 item 4): ON → the side
    /// float alone, OFF → the stacked float alone.
    pub fn vitals_show_one_float(&mut self) {
        let on = self.side_by_side_vitals();
        for (id, shown) in [(FLOATY_VITALS_STACKED, !on), (FLOATY_VITALS_SIDE, on)] {
            if let Some(i) = self.ui.gameplay.get_element(id) {
                self.ui.gameplay.set_visible(i, shown);
            }
        }
    }

    /// `SetSideBySideVitals(!SideBySideVitals())` — the input action `0x1000013E`'s arm in
    /// `CPlayerSystem::OnAction` (§6.1.3 item 5), through the one `SetOption` →
    /// `OnChanged(0x13)` path ([`App::set_option`]): the notice (the float switch, the
    /// Character page's row) and the module dirtied — `0x13` is not an auto-save option, so
    /// no `0x0005` goes out; the bit rides the PlayerModule save.
    pub fn toggle_side_by_side_vitals(&mut self) {
        let on = self.side_by_side_vitals();
        self.set_option(SIDE_BY_SIDE_VITALS, !on);
    }
}

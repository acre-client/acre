//! The spellbook tab — `gmSpellbookUI`, `ui/panels.md` §6.4.1 (A·R256), item SP1.
//!
//! The panel keeps its OWN list (`m_spellList`'s rows, in list order): `UpdateFromPlayerDesc`
//! flushes it and re-adds every spell of the player's book through `AddSpell`, which drops a
//! spell whose record does not load or that the filter hides and inserts the rest before the
//! first row with a greater `_display_order`. It runs at login, on the spell-removed notice and
//! after every filter click; the spell-added notice runs one `AddSpell` and selects the spell.
//! The filter is the `PlayerModule`'s `SpellbookFilter` word; a checkbox that changes it sends
//! `0x0286`. Delete asks through a callback dialog and sends `0x01A8` on Yes — nothing local
//! changes until the server's own `0x01A8` removes the spell.

use ac_magic::spellbook::SpellbookChange;
use ac_magic::vocab::spellbook_filter;
use ac_proto::magic::MagicAction;
use ac_proto::outbound::ActionPayload;
use ac_ui::dialog::DialogRequest;
use ac_ui::draw::BUTTON_CHECKED;
use ac_ui::panels::spellbook as ids;

use super::app::App;
use crate::panels as bind;

/// The thirteen filter checkboxes (§6.4.1's table) — there is no level-9 button.
pub fn filter_buttons() -> [u32; 13] {
    [
        ids::BTN_CREATURE,
        ids::BTN_ITEM,
        ids::BTN_LIFE,
        ids::BTN_WAR,
        ids::BTN_VOID,
        ids::BTN_LEVELS[0],
        ids::BTN_LEVELS[1],
        ids::BTN_LEVELS[2],
        ids::BTN_LEVELS[3],
        ids::BTN_LEVELS[4],
        ids::BTN_LEVELS[5],
        ids::BTN_LEVELS[6],
        ids::BTN_LEVELS[7],
    ]
}

/// `DeleteSpell`'s dialog text, the name through a narrow `%s` (§6.4.1).
pub fn delete_text(name: &str) -> String {
    format!(
        "Are you sure you want to remove {name} from your spellbook? You will no longer be able \
         to cast this spell unless you learn it again!"
    )
}

impl App {
    /// `GetSpellbookFilters` — the `PlayerModule`'s word (`types/qualities.md` §3.8's `0x020`;
    /// the module's own default `0x3FFF` when absent).
    pub fn spellbook_filter(&self) -> u32 {
        self.session
            .player_description()
            .map_or(spellbook_filter::DEFAULT, |d| d.module.spell_filters)
    }

    /// `IsFilteredOut`: visible only when BOTH the school bit and the heuristic-level bit are
    /// set; a school outside 1…5 or a level outside 1…9 always hides. `None` when the spell's
    /// record does not load.
    fn spellbook_filtered_out(&self, id: u32) -> Option<bool> {
        let spell = self.spell_table.spell(id)?;
        let mask = self.spellbook_filter();
        let school = spellbook_filter::for_school(spell.base.school);
        let level = spellbook_filter::for_level(bind::spell_level_rough_heuristic(&spell.formula));
        Some(match (school, level) {
            (Some(s), Some(l)) => mask & s == 0 || mask & l == 0,
            _ => true,
        })
    }

    /// `AddSpell` + `GetSortedInsertionPlace` (§6.4.1): drop an unloadable or filtered spell;
    /// otherwise insert before the first row whose `_display_order` is greater (ties keep
    /// arrival order). Answers whether a row was added.
    fn spellbook_add_spell(&mut self, id: u32) -> bool {
        if self.spellbook_filtered_out(id) != Some(false) {
            return false;
        }
        let order = |s: u32| self.spell_table.spell(s).map(|sp| sp.base.display_order);
        let mine = order(id);
        let at = self
            .spellbook_list
            .iter()
            .position(|&r| order(r) > mine)
            .unwrap_or(self.spellbook_list.len());
        self.spellbook_list.insert(at, id);
        self.item_notice();
        true
    }

    /// `UpdateFromPlayerDesc` (§6.4.1): flush, `AddSpell` for every id of the book, then
    /// `ResetFilterButtons`. It re-adds rows without `SetSelected`, so the highlight is gone
    /// while `m_selectedSpellID` still names the old spell.
    pub fn spellbook_update_from_player_desc(&mut self) {
        self.spellbook_list.clear();
        self.item_notice();
        self.spellbook_highlight = None;
        self.item_notice();
        // [DERIVED — `TranscribeSpells`' order (the arrival order ties keep) is unstated; the
        // book is id-ordered here.]
        let ids: Vec<u32> = self.session.spellbook().ids().collect();
        for id in ids {
            self.spellbook_add_spell(id);
        }
        self.spellbook_reset_filter_buttons();
    }

    /// `ResetFilterButtons`: each button 6 (checked) when its bit is set, 1 otherwise.
    pub fn spellbook_reset_filter_buttons(&mut self) {
        let mask = self.spellbook_filter();
        for id in filter_buttons() {
            let on = bind::spellbook_filter_bit(id).is_some_and(|b| mask & b != 0);
            self.ui.set_check(id, on);
        }
    }

    /// The spell-added notice (inbound `0x02C1`): `AddSpell`, then, if the spell is not
    /// filtered out, select it.
    fn spellbook_spell_added(&mut self, id: u32) {
        if self.spellbook_list.contains(&id) {
            return;
        }
        if self.spellbook_add_spell(id) {
            self.spellbook_select(id);
        }
    }

    /// `gmSpellbookUI::SetSelected(spell)` (`widgets.md` §4.3.1 item 7): the matching row is
    /// highlighted and brought into view by `ScrollToView` (the MINIMAL scroll — item SP2),
    /// then the id is remembered (`m_selectedSpellID`).
    fn spellbook_select(&mut self, id: u32) {
        if self.spellbook_selected != Some(id) {
            self.log(&format!("selected spell: {}", self.spell_name(id)));
        }
        if let Some(i) = self.spellbook_list.iter().position(|&s| s == id) {
            let n = self.spellbook_list.len();
            self.item_list_scroll_to_view(ids::SPELL_LIST, n, i);
        }
        self.spellbook_selected = Some(id);
        self.spellbook_highlight = Some(id);
        self.item_notice();
    }

    /// The two spellbook notices, from the session's `CM_Magic` spellbook changes.
    pub fn spellbook_notice(&mut self, change: SpellbookChange) {
        match change {
            SpellbookChange::Learned(id) | SpellbookChange::Relearned(id) => {
                self.spellbook_spell_added(id)
            }
            SpellbookChange::Forgotten(_) | SpellbookChange::NotHeld(_) => {
                self.spellbook_update_from_player_desc();
                // §6.4.2: the spell-removed notice rebuilds the bar's banks too (the purge).
                self.spellbar_update_from_player_module();
            }
        }
    }

    /// Element message 1 on a filter checkbox → `UpdateFilter(id)` (§6.4.1). The click
    /// flips the box first (`widgets.md` §4.12: `UIElement_Button::MouseUp` flips a
    /// `boolean_button` before broadcasting message 1); state 6 then sets the bit, anything
    /// else clears it; only a changed mask is stored and sent (`0x0286`). Then the list is
    /// rebuilt and, if it has rows, scrolled to show row 0.
    pub fn spellbook_filter_press(&mut self, element: usize) -> bool {
        // The press may land on the box's art or label child; the button is the ancestor.
        let mut n = Some(element);
        let (element, bit) = loop {
            let Some(k) = n else {
                return false;
            };
            let id = self.ui.gameplay.elements[k].desc.element_id;
            if filter_buttons().contains(&id) {
                if let Some(bit) = bind::spellbook_filter_bit(id) {
                    break (k, bit);
                }
            }
            n = self.ui.gameplay.elements[k].parent;
        };
        // Item WG1: the release already flipped `highlighted` and ran `UpdateState_`
        // (`widgets.md` §4.4.3 item 3) — the handler reads the state it left.
        let after = self.ui.gameplay.elements[element].cur_state;
        let old = self.spellbook_filter();
        let new = if after == BUTTON_CHECKED {
            old | bit
        } else {
            old & !bit
        };
        if new != old {
            if let Some(desc) = self.session.player_description_mut() {
                desc.module.spell_filters = new;
                desc.module.header |= ac_object::enums::module_header::SPELL_FILTERS;
            }
            let step = self
                .session
                .send_action(&ActionPayload::SpellbookFilterEvent { mask: new });
            let _ = self.emit(&step);
            self.log(&format!(
                "-> SpellbookFilterEvent {new:#06x} (0x0286; was {old:#06x})"
            ));
        }
        self.spellbook_update_from_player_desc();
        // `ScrollToShow(0)` (`widgets.md` §4.3.1 items 2 and 6), if the list has rows.
        if !self.spellbook_list.is_empty() {
            let n = self.spellbook_list.len();
            self.item_list_scroll_to_show(ids::SPELL_LIST, n, 0);
        }
        true
    }

    /// A press on a row (`0x1C`): 7 selects, 8 selects and the `UIElement_ItemList` base
    /// calls `ExamineSpell(spell)` (§6.4.1, item AP1), 10 is `SendNotice_AddSpellShortcut`
    /// → the spell bar's `RecvNotice_AddSpellShortcut` (`panels.md` §6.4.2, item SB1).
    pub fn spellbook_row_action(&mut self, spell: u32, action: u32) {
        match action {
            ac_ui::input::SELECT_RIGHT => {
                // [DERIVED — §6.4.1's row table gives the two columns, not their order;
                // the select touches nothing `ExamineSpell` reads.]
                self.spellbook_select(spell);
                self.examine_spell(spell);
            }
            ac_ui::input::SELECT_DBL_LEFT => self.spellbar_add_shortcut(spell),
            _ => self.spellbook_select(spell),
        }
    }

    /// Element message 1 on `0x100002A5` → `DeleteSpell` (§6.4.1): no remembered spell does
    /// nothing; otherwise the callback dialog with its text, the spell id carried with it.
    pub fn spellbook_delete_press(&mut self, element: usize) -> bool {
        let Some(button) = self.ui.index_of(ids::DELETE) else {
            return false;
        };
        if element != button && !self.ui.gameplay.is_descendant(element, button) {
            return false;
        }
        let Some(spell) = self.spellbook_selected else {
            return true;
        };
        let text = delete_text(&self.spell_name(spell));
        let display = self.ui.gameplay.display();
        match self
            .dialogs
            .make(&self.ui.set, display, DialogRequest::confirmation(text))
        {
            Ok(ctx) => {
                self.ui.fit_dialog(&mut self.dialogs, ctx);
                self.spellbook_delete_contexts.push((ctx, spell));
                self.log(&format!(
                    "spellbook: delete {}? (ctx {ctx})",
                    self.spell_name(spell)
                ));
            }
            Err(e) => self.log(&format!("spellbook delete dialog: {e:?}")),
        }
        true
    }

    /// `DeleteSpellDialogCallback`: the answer TRUE → `CM_Magic::Event_RemoveSpell` =
    /// `0x01A8` with the dialog's `0x1000003F`. Answers whether `context` was ours.
    pub fn spellbook_dialog_result(&mut self, context: u32, yes: bool) -> bool {
        let Some(i) = self
            .spellbook_delete_contexts
            .iter()
            .position(|(c, _)| *c == context)
        else {
            return false;
        };
        let (_, spell) = self.spellbook_delete_contexts.remove(i);
        if yes {
            let step = self
                .session
                .send_magic_action(&MagicAction::RemoveSpell { spell_id: spell });
            let _ = self.emit(&step);
            self.log(&format!(
                "-> RemoveSpell {spell} \"{}\" (0x01A8)",
                self.spell_name(spell)
            ));
        }
        true
    }
}

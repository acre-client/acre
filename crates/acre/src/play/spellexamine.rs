//! The examination window's spell body in the app (`types/appraisal.md` §3.17.3–§3.17.5,
//! A·R460): `SpellExamineUI::ExamineSpell`'s writes into the elements, `UpdateComponents`'
//! dark overlay on the component tracker's notice, and the component strip's message 4.
//! The content itself is [`crate::panels::spellexamine::fill`].

use crate::panels::held::{self, Held};
use crate::panels::spellexamine::{self as se, SpellPanel};
use crate::play::app::App;
use ac_ui::binding::{BoundIcon, IconBlit, IconComposite};
use ac_ui::panels::examination as ex;
use ac_ui::tree::{ListBoxMessage, ListBoxPress};

impl App {
    /// `SpellExamineUI::ExamineSpell(id)` (§3.17.3): the window's name Text and the body's
    /// six elements written, then the component strip rebuilt (`ClearIcons`, the move and
    /// resize, one row per component with property `0x10000010` and its icon), then
    /// `UpdateComponents`. The skill is read here only, so a later skill change shows at the
    /// next examine (step 7).
    pub fn spell_examine_fill(&mut self, id: u32) {
        let Some(spell) = self.spell_table.spell(id) else {
            return;
        };
        // Step 10: `GetAppropriateSpellFormula` — the formula THIS player would burn.
        let formula = spell.appropriate_formula(&self.session.formula_inputs());
        // Step 9: `GetSpellIcon(id)` — the `CompositeSpellIcon` of `ui/widgets.md` §4.13.
        let (icon, layers) = crate::panels::spell_icon(
            &crate::panels::SpellIconInputs {
                icon: spell.base.icon_id.raw(),
                power_level: spell.formula.power_level(),
                bitfield: spell.base.bitfield,
            },
            &crate::panels::SpellIconMaps {
                backgrounds: &|row| self.ui.spell_backgrounds.get(&row).copied(),
                overlays: &|row| self.ui.spell_overlays.get(&row).copied(),
            },
        );
        // Step 7: `InqSkillLevel` on the player's qualities — ranks only.
        let sheet = self.session.sheet();
        let level = |skill: u32| ac_character::sheet::skill_level(sheet, skill).unwrap_or(0);
        let Some(panel) = se::fill(
            &self.spell_table,
            id,
            &formula,
            &level,
            (icon != 0).then_some(icon),
        ) else {
            return;
        };
        self.spell_examine_write(&panel, layers);
        self.spell_examine_update_components();
    }

    /// Steps 2–10's element writes.
    fn spell_examine_write(&mut self, p: &SpellPanel, layers: ac_ui::SpellIconLayers) {
        let (Some(entry), Some(root)) = (
            self.ui.text_props().map(|tp| tp.entry),
            self.ui.window(ex::WINDOW_ID),
        ) else {
            return;
        };
        let g = &self.ui.gameplay;
        let mut w = Vec::new();
        // Steps 2–7: name, school, mana always rewritten; duration and range cleared
        // (an empty Text) when they have no line.
        for (id, text) in [
            (ex::TITLE, p.name.clone()),
            (ex::SPELL_SCHOOL, p.school.clone()),
            (ex::SPELL_MANA, p.mana.clone()),
            (ex::SPELL_DURATION, p.duration.clone().unwrap_or_default()),
            (ex::SPELL_RANGE, p.range.clone().unwrap_or_default()),
            // Step 8 / 10: `AppendText` — no font or colour index.
            (ex::SPELL_TEXT, p.display.clone()),
        ] {
            held::each(g, root, id, Held::Text(Some(text)), &mut w);
        }
        // Step 9: `ClearImage`, then the composite drawn `SetBlitMode(1)` (Blit_3Alpha).
        let icon = p.icon.map(|surface| BoundIcon {
            surface,
            layers: layers.into(),
            blit: IconBlit::ThreeAlpha,
        });
        held::each(g, root, ex::SPELL_ICON, Held::Icon(icon), &mut w);
        held::apply(&mut self.ui.gameplay, entry, w);

        // Step 2's `ClearIcons` and step 10's strip.
        let Some(list) = self.ui.gameplay.find_in_subtree(root, ex::SPELL_COMPONENTS) else {
            return;
        };
        self.ui.sync_list_at(list, 0);
        if let Some((x, width)) = se::strip_box(p.slots) {
            // `MoveTo(x, own y)`, then `ResizeTo(width, current height)`.
            let r = self.ui.gameplay.elements[list].rect;
            self.ui.gameplay.move_to(list, x, r.y);
            let bounds = ac_ui::tree::SizeBounds::from_master(&self.ui.mp);
            self.ui.gameplay.resize_to(list, width, r.h, bounds);
        }
        self.ui.sync_list_at(list, p.components.len());
        let rows: Vec<usize> = self.ui.gameplay.list_items(list).to_vec();
        let mut w = Vec::new();
        for (&row, c) in rows.iter().zip(&p.components) {
            // Property `0x10000010` = the SCID, then `ClearImage`, then
            // `GetSpellComponentIcon(_iconID)` Blit_3Alpha (`ui/panels.md` §6.4.3.2's composite).
            self.ui.gameplay.set_prop_quiet(
                row,
                ex::SPELL_COMPONENT_ID_PROP,
                ac_dat::uilayout::PropValue::Integer(c.scid),
            );
            w.push((
                row,
                Held::Icon(Some(BoundIcon {
                    surface: c.icon,
                    layers: IconComposite::SpellComponent,
                    blit: IconBlit::ThreeAlpha,
                })),
            ));
        }
        held::apply(&mut self.ui.gameplay, entry, w);
    }

    /// A row's property `0x10000010` (the SCID), 0 when it has none.
    fn spell_examine_row_scid(&self, row: usize) -> u32 {
        match self.ui.gameplay.elements[row].inq_property(ex::SPELL_COMPONENT_ID_PROP) {
            Some(ac_dat::uilayout::PropValue::Integer(v)) => *v,
            _ => 0,
        }
    }

    /// The component strip's tree index, when the window has one.
    fn spell_examine_list(&self) -> Option<usize> {
        let root = self.ui.window(ex::WINDOW_ID)?;
        self.ui.gameplay.find_in_subtree(root, ex::SPELL_COMPONENTS)
    }

    /// `SpellExamineUI::UpdateComponents` (§3.17.4): every row with the overlay child
    /// `0x10000330` — its SCID → `SCIDtoWCID` → `ComponentIsOwned`; owned hides the overlay,
    /// not owned (or no tracker) shows it. Run after each fill and on every
    /// `RecvNotice_UpdateSpellComponents` (the tracker's notice, `App::hud_notice_writes`) —
    /// never per frame.
    pub fn spell_examine_update_components(&mut self) {
        let Some(list) = self.spell_examine_list() else {
            return;
        };
        let rows: Vec<usize> = self.ui.gameplay.list_items(list).to_vec();
        for row in rows {
            let Some(overlay) = self
                .ui
                .gameplay
                .find_in_subtree(row, ex::SPELL_COMPONENT_OVERLAY)
            else {
                continue;
            };
            let owned = self.component_held(self.spell_examine_row_scid(row));
            self.ui.gameplay.set_visible(overlay, !owned);
        }
    }

    /// The component strip's row messages — the ListBox's own `SetSelectedItem`
    /// (`click_select` 1) on the PRESS ([`App::listbox_press`], LISTSEL1), whose message 4 —
    /// only when the selection changed — is `gmExaminationUI::ListenToElementMessage`'s arm
    /// (§3.17.5): the row's SCID → `GetComponentObjectID` → a non-zero object selected with
    /// `m_examineNewlySelectedItem` down around the call, so the window does not examine it.
    /// Answers whether `p` is the strip's.
    pub fn spell_examine_row_message(&mut self, p: &ListBoxPress, m: ListBoxMessage) -> bool {
        if Some(p.list) != self.spell_examine_list() {
            return false;
        }
        if m != ListBoxMessage::SelectionChanged {
            return true;
        }
        let scid = self.spell_examine_row_scid(p.row);
        if scid == 0 {
            return true;
        }
        let object = self.spell_component_object(scid);
        if object != 0 {
            self.examine_newly_selected_item = false;
            self.set_selected(Some(object));
            self.examine_newly_selected_item = true;
            self.log(&format!(
                "spell examine component {scid:#x} → SetSelectedObject({object:#010x}) (§3.17.5)"
            ));
        }
        true
    }

    /// `SpellExamineUI::GetComponentObjectID(scid)` (§3.17.5 step 2): `SCIDtoWCID`, then the
    /// tracker's seven lists in order for the first entry whose class is that WCID — its
    /// first object (§6.4.3.1); 0 with no match.
    fn spell_component_object(&self, scid: u32) -> u32 {
        let Some(&wcid) = self.ui.scid_to_wcid.get(&scid) else {
            return 0;
        };
        self.component_rows()
            .into_iter()
            .find_map(|r| match r {
                crate::play::components::ComponentRow::Entry(e) if e.wcid == wcid => Some(e.first),
                _ => None,
            })
            .unwrap_or(0)
    }
}

//! The salvage panel in play — `gmSalvageUI` (`ui/panels.md` §6.34), item SV1.
//!
//! The Ust's use is LOCAL (`UsingItem` code 6 → the notice `0x4DD222` →
//! `OpenSalvagePanel`, §6.34.1): the panel shows as the env window's child `0x1000005E`
//! (PanelID 19) through `gmEnvPanelUI`'s exclusivity (§5.4.3), so it hides whichever of
//! vendor / trade / external container was up and is hidden by them. Only a DROP on its
//! one list adds (§6.34.3); a double-click or a drag started on a row removes (§6.34.4);
//! *Salvage* sends `0x027D` last row first and empties the list, the panel staying open
//! (§6.34.5); any hide clears without sending (§6.34.6). The client computes no preview:
//! the only result is `0x02B4`'s chat line (§6.34.7).

use ac_inventory::place::bf;
use ac_proto::answers::SalvageResult;
use ac_proto::items::{ItemAction, PackableIdList};
use ac_types::ObjectId;
use ac_ui::panels::salvage as ids;
use ac_ui::tree::{STATE_GHOSTED, STATE_NORMAL};

use super::app::App;
use crate::panels::drop::{self as dropbind, AcceptFacts, AcceptPanel, DragIcon};

/// `UI_ItemList_IsSalvage` rows' material test — `TinkeringSystem::IsValidMaterialType`
/// (§6.34.3 item 4): 72 of 1…77, refusing 0 (none), the five category rows 3 Cloth,
/// 9 Gem, 56 Metal, 65 Stone, 72 Wood, and everything ≥ 78.
pub fn is_valid_material_type(material: u32) -> bool {
    (1..=77).contains(&material) && !matches!(material, 3 | 9 | 56 | 65 | 72)
}

/// PlayerOption `0x22` `SalvageMultiple` (`options2_` `0x80`, §6.10.2 item 8).
pub const SALVAGE_MULTIPLE_OPTION: u32 = 0x22;

/// Chat type 25 *Salvaging* — the type `0x02B4`'s printer asks `IsSquelched(0, "", 0x19)`
/// about (§6.34.7 item 1); the line itself prints at type 0.
pub const SALVAGING_SQUELCH_TYPE: u32 = 0x19;

/// The owner refusal's and *"Adding contents of %s"*'s chat type (§6.34.3).
const PANEL_LINE_TYPE: u32 = 0x1A;

/// `AppraisalSystem::SkillToString` (§6.34.7, A·R377): the client's 54-case switch over
/// skills 1…54, the client's own literals (not the DAT's `SkillBase` names). 48 (Shield) and
/// every id outside 1…54 append nothing and return 0 — `None` here.
pub fn salvage_skill_name(skill: u32) -> Option<&'static str> {
    Some(match skill {
        1 => "Axe",
        2 => "Bow",
        3 => "Crossbow",
        4 => "Dagger",
        5 => "Mace",
        6 => "Melee Defense",
        7 => "Missile Defense",
        8 => "Sling",
        9 => "Spear",
        10 => "Staff",
        11 => "Sword",
        12 => "Thrown Weapon",
        13 => "Unarmed Combat",
        14 => "Arcane Lore",
        15 => "Magic Defense",
        16 => "Mana Conversion",
        17 => "Spellcraft",
        18 => "Item Tinkering",
        19 => "Person Appraisal",
        20 => "Deception",
        21 => "Healing",
        22 => "Jump",
        23 => "Lockpick",
        24 => "Run",
        25 => "Awareness",
        26 => "Armor Repair",
        27 => "Creature Appraisal",
        28 => "Weapon Tinkering",
        29 => "Armor Tinkering",
        30 => "Magic Item Tinkering",
        31 => "Creature Enchantment",
        32 => "Item Enchantment",
        33 => "Life Magic",
        34 => "War Magic",
        35 => "Leadership",
        36 => "Loyalty",
        37 => "Fletching",
        38 => "Alchemy",
        39 => "Cooking",
        40 => "Salvaging",
        41 => "Two Handed Combat",
        42 => "Gearcraft",
        43 => "Void Magic",
        44 => "Heavy Weapons",
        45 => "Light Weapons",
        46 => "Finesse Weapons",
        47 => "Missile Weapons",
        49 => "Dual Wield",
        50 => "Recklessness",
        51 => "Sneak Attack",
        52 => "Dirty Fighting",
        53 => "Challenge",
        54 => "Summoning",
        _ => return None,
    })
}

/// `GenerateMaterialsSalvagedString` + the aug clause (§6.34.7 item 2):
/// `You obtain <materials> using your knowledge of <skill>.<aug>\n`.
pub fn materials_salvaged_line(
    results: &[SalvageResult],
    skill: &str,
    aug_bonus: i32,
    material_name: &dyn Fn(u32) -> String,
) -> String {
    let mut materials = String::new();
    let n = results.len();
    for (i, r) in results.iter().enumerate() {
        let sep = if i == 0 {
            ""
        } else if i == n - 1 {
            " and "
        } else {
            ", "
        };
        materials.push_str(&format!(
            "{sep}{} {} (ws {:.2})",
            r.units,
            material_name(r.material),
            r.workmanship
        ));
    }
    let aug = if aug_bonus != 0 {
        format!(" Your augmentation has given you a return bonus of {aug_bonus}%!")
    } else {
        String::new()
    };
    format!("You obtain {materials} using your knowledge of {skill}.{aug}\n")
}

/// `GenerateNonSuitablesString` (§6.34.7 item 3): the leading-space sentence, then
/// `": "` / `", "` and each RESOLVED object's name, then `".\n"` when one resolved —
/// or the empty string when none did.
pub fn non_suitables_line(names: &[String]) -> String {
    if names.is_empty() {
        return String::new();
    }
    let mut s = String::from(" The following were not suitable for salvaging");
    for (i, n) in names.iter().enumerate() {
        s.push_str(if i == 0 { ": " } else { ", " });
        s.push_str(n);
    }
    s.push_str(".\n");
    s
}

/// `gmSalvageUI`'s members (§6.34.2): `m_toolID` `+0x608`, `m_material` `+0x60C`, and
/// the salvage list's rows in list order (`ItemList_AddItem` appends — the newest row is
/// the LAST).
#[derive(Debug, Clone, Default)]
pub struct SalvagePanel {
    pub tool: u32,
    pub material: u32,
    pub rows: Vec<u32>,
}

impl App {
    /// The panel's root in this tree — the env child `0x1000005E` — and its `PanelID`.
    pub fn salvage_panel(&self) -> Option<(usize, u32)> {
        let root = self.ui.index_of(ids::ROOT)?;
        Some((root, self.ui.input.panel_id_of(&self.ui.gameplay, root)?))
    }

    /// Is the salvage panel shown?
    pub fn salvage_shown(&self) -> bool {
        self.salvage_panel()
            .is_some_and(|(root, _)| self.ui.gameplay.is_shown(root))
    }

    /// `SetVisible` on the panel → element `0x18` → `gmEnvPanelUI`'s law (§6.34.1 item 4).
    fn salvage_panel_visible(&mut self, shown: bool) {
        let Some((root, pid)) = self.salvage_panel() else {
            self.log("salvage: the classic_salvage panel (0x1000005E) is not in the gameplay tree");
            return;
        };
        self.env_panel_visible(root, pid, shown);
    }

    /// The Salvage button's `SetState` (`0xD` ghosted, 1 normal — §6.34.2's looks).
    fn salvage_button_set_state(&mut self, state: u32) {
        if let Some(e) = self.ui.index_of(ids::SALVAGE_BUTTON) {
            self.ui.gameplay.set_button_state(e, state);
        }
    }

    /// `ClearAllTradeStates`: every row's object `SetTradeState(0)`.
    fn salvage_clear_all_trade_states(&mut self) {
        for id in self.salvage.rows.clone() {
            self.set_trade_state(id, 0);
        }
    }

    /// `ItemList_Flush`, `m_material ← 0`, the button `SetState(0xD)` — the tail every
    /// empty-the-panel path shares (§6.34.1 item 3, §6.34.5 item 3, §6.34.6).
    fn salvage_flush(&mut self) {
        self.salvage.rows.clear();
        self.salvage.material = 0;
        self.salvage_button_set_state(STATE_GHOSTED);
    }

    /// `CM_Inventory::SendNotice_OpenSalvagePanel(tool)` → `gmSalvageUI::OpenSalvagePanel`
    /// (§6.34.1 item 3): `m_toolID` ← tool; every row's mark cleared; the list flushed;
    /// `m_material` ← 0; the button ghosted; `SetVisible(1)`. Opening again with the panel up
    /// empties it. Nothing is sent.
    pub fn salvage_open(&mut self, tool: u32) {
        self.salvage.tool = tool;
        self.salvage_clear_all_trade_states();
        self.salvage_flush();
        self.salvage_panel_visible(true);
        self.log(&format!(
            "salvage: OpenSalvagePanel({}) — the env child 0x1000005E shown, nothing sent",
            self.object_name(tool)
        ));
    }

    /// `OnVisibilityChanged(false)` → `CloseSalvagePanel` (§6.34.6): `m_toolID` ← 0; every
    /// row's mark cleared; the list flushed; `m_material` ← 0; the button ghosted. Nothing
    /// is sent — closing never salvages.
    pub fn salvage_on_hidden(&mut self) {
        let n = self.salvage.rows.len();
        self.salvage.tool = 0;
        self.salvage_clear_all_trade_states();
        self.salvage_flush();
        self.log(&format!(
            "salvage: CloseSalvagePanel — {n} row(s) dropped, nothing sent"
        ));
    }

    /// `ACCWeenieObject::GetNumContainedItems(object) > 0`.
    fn salvage_has_contents(&self, object: u32) -> bool {
        let model = self.session.inventory();
        !crate::items::pack_items(model, ObjectId(object)).is_empty()
            || !crate::items::pack_containers(model, ObjectId(object)).is_empty()
    }

    /// `gmSalvageUI::IsItemSuitable(object)` (§6.34.3 item 3), all four in order: a valid
    /// material; `_structure < 100` (unsigned; absent reads 0); Salvage Multiple on, or
    /// `m_material == 0`, or the same material; not `BF_RETAINED`.
    pub fn salvage_item_suitable(&self, object: u32) -> bool {
        let Some(w) = self.session.inventory().get(object).map(|n| n.weenie) else {
            return false;
        };
        is_valid_material_type(w.material_type)
            && w.structure < 100
            && (self.player_option(SALVAGE_MULTIPLE_OPTION)
                || self.salvage.material == 0
                || w.material_type == self.salvage.material)
            && self.session.object_bitfield(object) & bf::RETAINED == 0
    }

    /// `gmSalvageUI::DragItemAcceptable(id, quiet)` (§6.34.3 item 2) — §6.20.6's row: the
    /// object resolves; `IsOwnedByPlayer` (the sentence at `0x1A` on a drop only); a list and
    /// the id not already in it; contents → accept outright; `IsItemSuitable`.
    pub fn salvage_drag_acceptable(&mut self, icon: DragIcon, quiet: bool) -> bool {
        let object = icon.object;
        if self.session.inventory().get(object).is_none() {
            return false;
        }
        let facts = AcceptFacts {
            has_list: self.ui.index_of(ids::LIST).is_some(),
            already_listed: self.salvage.rows.contains(&object),
            is_empty: !self.salvage_has_contents(object),
            salvage_suitable: self.salvage_item_suitable(object),
            ..AcceptFacts::default()
        };
        let owned = self.owned_by_player(object);
        let verdict = dropbind::drag_item_acceptable(AcceptPanel::Salvage, icon, owned, facts);
        if !quiet {
            if let Some(m) = verdict.message {
                self.add_text_to_scroll(m, PANEL_LINE_TYPE, 0);
            }
        }
        verdict.accepted
    }

    /// `OnItemListDragOver` (§6.34.3 item 8): a zero object or an alias bit paints nothing;
    /// else `DragItemAcceptable(id, quiet = 1)` → accept `0x10000040` / refuse `0x10000041`.
    pub fn salvage_drag_over(&mut self, icon: DragIcon) -> crate::panels::drop::DragAccept {
        if icon.object == 0 || icon.is_alias() {
            return crate::panels::drop::DragAccept::Neutral;
        }
        if self.salvage_drag_acceptable(icon, true) {
            crate::panels::drop::DragAccept::Accept
        } else {
            crate::panels::drop::DragAccept::Reject
        }
    }

    /// `HandleDropRelease` → `AcceptDragObject` → `AddNewItem` (§6.34.3 item 1): the
    /// dragged icon must name an object with no alias bit, else nothing, silently.
    pub fn salvage_drop(&mut self, icon: DragIcon) {
        if icon.object == 0 || icon.is_alias() {
            return;
        }
        if self.salvage_drag_acceptable(icon, false) {
            self.salvage_add_new_item(icon.object);
        }
    }

    /// `AddNewItem(id)` (§6.34.3 item 5): with contents → `_AddContainedItems`, else
    /// `_AddItem`.
    pub(crate) fn salvage_add_new_item(&mut self, id: u32) {
        if self.salvage_has_contents(id) {
            self.salvage_add_contained_items(id);
        } else {
            self.salvage_add_item(id);
        }
    }

    /// `_AddItem(object)` (§6.34.3 item 6): listed or unsuitable → nothing (silent); else
    /// `SetTradeState(1)`, the row appended, and when it is the only row `m_material` ← its
    /// material and the button `SetState(1)`.
    fn salvage_add_item(&mut self, id: u32) {
        if self.salvage.rows.contains(&id) || !self.salvage_item_suitable(id) {
            return;
        }
        self.set_trade_state(id, 1);
        self.salvage.rows.push(id);
        if self.salvage.rows.len() == 1 {
            self.salvage.material = self
                .session
                .inventory()
                .get(id)
                .map_or(0, |n| n.weenie.material_type);
            self.salvage_button_set_state(STATE_NORMAL);
        }
        self.log(&format!(
            "salvage: row {} = {} (material {})",
            self.salvage.rows.len(),
            self.object_name(id),
            self.salvage.material
        ));
    }

    /// `_AddContainedItems(container)` (§6.34.3 item 7): *"Adding contents of %s"* at
    /// `0x1A` (printed even when nothing is added), then the contained items in order — one
    /// with contents recurses, any other goes through `_AddItem` against the `m_material`
    /// the previous ones set. The container itself is never a row.
    fn salvage_add_contained_items(&mut self, container: u32) {
        let line = format!("Adding contents of {}", self.object_name(container));
        self.add_text_to_scroll(&line, PANEL_LINE_TYPE, 0);
        // [DERIVED — "the container's contained-items list" read as our two lists, items then
        // side packs; the spec itself tags that walk order as derived]
        let model = self.session.inventory();
        let mut contents = crate::items::pack_items(model, ObjectId(container));
        contents.extend(crate::items::pack_containers(model, ObjectId(container)));
        for c in contents {
            if self.salvage_has_contents(c) {
                self.salvage_add_contained_items(c);
            } else {
                self.salvage_add_item(c);
            }
        }
    }

    /// `RemoveItem(id)` (§6.34.4): the mark cleared, the row deleted; when the list is now
    /// empty `m_material` ← 0 and the button ghosted. Removing one of several rows leaves
    /// `m_material` alone.
    pub fn salvage_remove_item(&mut self, id: u32) {
        let Some(i) = self.salvage.rows.iter().position(|&r| r == id) else {
            return;
        };
        self.set_trade_state(id, 0);
        self.salvage.rows.remove(i);
        if self.salvage.rows.is_empty() {
            self.salvage.material = 0;
            self.salvage_button_set_state(STATE_GHOSTED);
        }
        self.log(&format!(
            "salvage: {} removed ({} row(s) left)",
            self.object_name(id),
            self.salvage.rows.len()
        ));
    }

    /// The list's double-click (§6.34.4): message `0x1C`, `dwParam1 == 10`, a row under the
    /// mouse → `RemoveItem`. Answers whether `list` was the salvage list.
    pub fn salvage_double_click(&mut self, list: u32, object: u32) -> bool {
        if list != ids::LIST {
            return false;
        }
        self.salvage_remove_item(object);
        true
    }

    /// `Salvage()` (§6.34.5): the ids from the LAST row to the first; nothing unless the
    /// list is non-empty and `m_toolID ≠ 0`; then the marks cleared, `0x027D {tool, list}`,
    /// the list flushed, `m_material` ← 0, the button ghosted. The panel stays open and
    /// keeps its tool. Ungated (`messages-outbound.md` §3.8.10).
    pub(crate) fn salvage_send(&mut self) {
        let items: Vec<u32> = self
            .salvage
            .rows
            .iter()
            .rev()
            .copied()
            .filter(|&i| i != 0)
            .collect();
        if items.is_empty() || self.salvage.tool == 0 {
            return;
        }
        self.salvage_clear_all_trade_states();
        let action = ItemAction::CreateTinkeringTool {
            tool: ObjectId(self.salvage.tool),
            items: PackableIdList(items.clone()),
        };
        match self.send_item(&action) {
            Ok(step) => {
                let _ = self.emit(&step);
                let names: Vec<String> = items.iter().map(|&i| self.object_name(i)).collect();
                self.log(&format!(
                    "-> CreateTinkeringTool (0x027D) tool {} [{}]",
                    self.object_name(self.salvage.tool),
                    names.join(", ")
                ));
            }
            Err(e) => self.log(&format!("salvage: 0x027D refused: {e}")),
        }
        self.salvage_flush();
    }

    /// Item EXT8: a host's salvage — `OpenSalvagePanel(tool)`, each item through the panel's
    /// own drop law (`salvage_drop`: suitability, the Salvage Multiple clause), `Salvage()` for
    /// the rows that passed, then the panel hidden (which flushes, sending nothing more).
    /// Returns how many rows were sent.
    pub fn salvage_items(&mut self, tool: u32, items: &[u32]) -> usize {
        self.salvage_open(tool);
        for &id in items {
            self.salvage_drop(DragIcon {
                object: id,
                container: 0,
                flags: 0,
            });
        }
        let n = self.salvage.rows.len();
        if n > 0 {
            self.salvage_send();
        }
        self.salvage_panel_visible(false);
        n
    }

    /// `ListenToElementMessage` message 1 (§6.34.5, §6.34.6): *Salvage* `0x10000076` →
    /// `Salvage()`; the close button `0x10000078` → `SetVisible(0)`. Answers whether
    /// `element` was one of them.
    pub fn salvage_button_press(&mut self, element: usize) -> bool {
        let owner = |app: &App, id: u32| {
            app.ui
                .index_of(id)
                .is_some_and(|b| b == element || app.ui.gameplay.is_descendant(element, b))
        };
        if owner(self, ids::SALVAGE_BUTTON) {
            self.salvage_send();
            return true;
        }
        if owner(self, ids::CLOSE_BUTTON) {
            self.salvage_panel_visible(false);
            return true;
        }
        false
    }

    /// `ClientUISystem::Handle_Inventory__Recv_SalvageOperationsResultData` (§6.34.7): the
    /// Salvaging squelch (type 25) → nothing; results → the obtain line; `not_salvagable` →
    /// the not-suitable line (the empty string when no id resolved); both empty →
    /// *"Salvaging Failed!"*. Every line at chat type 0. The panel is told nothing.
    pub fn salvage_operations_result(
        &mut self,
        skill: u32,
        not_salvagable: &[u32],
        results: &[SalvageResult],
        aug_bonus: i32,
    ) {
        if self
            .session
            .chat()
            .type_is_squelched(SALVAGING_SQUELCH_TYPE)
        {
            self.log("salvage: 0x02B4 — the Salvaging channel is squelched, nothing printed");
            return;
        }
        if !results.is_empty() {
            let names = self.ui.material_names.clone();
            let name = |m: u32| names.get(&m).cloned().unwrap_or_else(|| "Unknown".into());
            // §6.34.7: an id the switch does not name appends nothing — the printer ignores
            // the return, so the line reads "…using your knowledge of ."
            let skill_name = salvage_skill_name(skill).unwrap_or("");
            let line = materials_salvaged_line(results, skill_name, aug_bonus, &name);
            self.add_text_to_scroll(&line, 0, 0);
        }
        if !not_salvagable.is_empty() {
            let names: Vec<String> = not_salvagable
                .iter()
                .filter_map(|&id| {
                    self.session
                        .objects()
                        .find(|o| o.gid.0 == id)
                        .map(|o| o.name.text().into_owned())
                })
                .collect();
            let line = non_suitables_line(&names);
            self.add_text_to_scroll(&line, 0, 0);
        }
        if results.is_empty() && not_salvagable.is_empty() {
            self.add_text_to_scroll("Salvaging Failed!\n", 0, 0);
        }
    }
}

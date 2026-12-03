//! The spell bar — `gmSpellcastingUI` (classic_spellcasting `0x21000010`), `ui/panels.md`
//! §6.4.2 (A·R256), item SB1; the wire is `net/messages-outbound.md` §3.20.3.
//!
//! Eight banks (tabs I…VIII), each a one-row ItemList of spell icons, whose contents ARE the
//! `PlayerModule`'s eight `favorite_spells_` lists (`types/qualities.md` §3.8). Every change is
//! sent at once — `0x01E3 AddSpellFavorite {spell, index, bank}` / `0x01E4 RemoveSpellFavorite
//! {spell, bank}` — and the server echoes nothing. A move is always two messages: `0x01E4` at
//! the drag's START, `0x01E3` on the drop. The bar shows only in magic combat mode.

use ac_proto::outbound::ActionPayload;
use ac_types::ObjectId;
use ac_ui::binding::GridCell;
use ac_ui::input as uin;
use ac_ui::{Bindings, IconComposite, Rect};

use super::app::App;
use crate::panels as bind;

/// The bank Panel (type 8), holding the eight tab buttons and the eight pages.
pub const BANK_PANEL: u32 = 0x1000_00A2;
/// `gmSpellcastingUI`'s element — the `0x2C` listener with no sender test (§6.4.2.2 (c.1)).
const SPELLCASTING_UI: u32 = 0x1000_0061;
/// `gmVendorUI`'s element — the `0x2C` listener for sender `0x100000B8` (§6.4.2.2 (c.1)).
const VENDOR_UI: u32 = 0x1000_0062;
/// The tab buttons, bank 0…7 (labels I…VIII).
pub const TABS: [u32; 8] = [
    0x1000_00A3,
    0x1000_00A4,
    0x1000_00A5,
    0x1000_00A6,
    0x1000_00A7,
    0x1000_00A8,
    0x1000_00A9,
    0x1000_05C2,
];
/// The pages, bank 0…7.
pub const PAGES: [u32; 8] = [
    0x1000_00AA,
    0x1000_00AB,
    0x1000_00AC,
    0x1000_00AD,
    0x1000_00AE,
    0x1000_00AF,
    0x1000_00B0,
    0x1000_05C3,
];
/// Each page's ItemList (one id, eight instances).
pub const BANK_LIST: u32 = 0x1000_00B6;
/// The bar background — a drop here is "the open bank, at the end".
pub const BACKGROUND: u32 = 0x1000_00A0;
/// The spell-name line.
pub const NAME_LINE: u32 = 0x1000_048B;
/// The endowment well and its three children.
pub const ENDOWMENT: u32 = 0x1000_00B1;
pub const ENDOWMENT_UNDERLAY: u32 = 0x1000_0452;
pub const ENDOWMENT_OVERLAY: u32 = 0x1000_0453;
pub const ENDOWMENT_SELECTED: u32 = 0x1000_0454;
/// The Cast button.
pub const CAST_BUTTON: u32 = 0x1000_00B2;
/// `SetShortcutNum(row)` for rows 0…8; −1 (no badge) past them.
pub const BADGED_ROWS: usize = 9;
/// `Cast()`'s refusal line, at chat type `0x1A`.
pub const NO_SPELL_SELECTED: &str = "You must select a spell to cast";
const DISPLAY_TYPE: u32 = 0x1A;
/// `HELD_LOC` / `TYPE_CASTER` — the endowment's two tests.
const HELD_LOC: u32 = 0x0100_0000;
const TYPE_CASTER: u32 = 0x8000;
/// The `MagicCombat` actions (`gmDefaultMap`, §6.4.2's key table).
pub mod action {
    pub const CAST_CURRENT: u32 = 0x1000_0060;
    pub const PREV_SPELL: u32 = 0x1000_0061;
    pub const NEXT_SPELL: u32 = 0x1000_0062;
    pub const PREV_TAB: u32 = 0x1000_0063;
    pub const NEXT_TAB: u32 = 0x1000_0064;
    pub const SLOT_1: u32 = 0x1000_0065;
    pub const SLOT_12: u32 = 0x1000_0070;
    pub const FIRST_SPELL: u32 = 0x1000_0102;
    pub const LAST_SPELL: u32 = 0x1000_0103;
    pub const FIRST_TAB: u32 = 0x1000_0104;
    pub const LAST_TAB: u32 = 0x1000_0105;
}

/// A spell drag in flight — a spellbook row or a bar row (§6.4.2: the drag's spell id is
/// `InqDropIconInfo`'s second out, property `0x10000010`).
#[derive(Clone, Copy, Debug)]
pub struct SpellDrag {
    pub spell: u32,
    /// The bank the row was dragged out of (a bar row), else `None` (the spellbook).
    pub from_bank: Option<usize>,
    pub press: (i32, i32),
    pub grab: (i32, i32),
    pub cell: (i32, i32),
    pub active: bool,
}

/// The bar's runtime state: per bank `m_selectedSpellID` and the *endowment selected* flag.
#[derive(Debug, Default)]
pub struct SpellBar {
    pub selected: [Option<u32>; 8],
    pub endowment_selected: [bool; 8],
    /// The combat mode the `0x4DD1FB` listeners last ran for (`panels.md` §6.11.3).
    pub shown_mode: Option<ac_combat::CombatMode>,
    /// The open bank the last refresh ran for (a tab click changes it).
    pub open_bank: Option<usize>,
    pub drag: Option<SpellDrag>,
}

/// `PackableList::InsertPos` (§6.4.2 step 7): an empty list, or `index ≥ length`, appends;
/// otherwise insert before element `index`.
pub fn insert_pos(list: &mut Vec<u32>, spell: u32, index: i32) {
    if list.is_empty() || index < 0 || index as usize >= list.len() {
        list.push(spell);
    } else {
        list.insert(index as usize, spell);
    }
}

/// `gmSpellcastingUI::PostInit`'s two `SetMouseVisible(true)` calls (`framework.md`
/// §3.12.5.1 "`gmSpellcastingUI::PostInit`'s two requests", A·R504; item PN2), run once at
/// the HUD's stand-up beside the radar's (`hud::set_radar_mouse_visible`):
///
/// 1. `GetChildRecursive(0x100000A0)` — the bar background (`panels.md` §6.4.2: (0,20)
///    800×60, a type-3 Field authoring only `container`, so its class rule is false) —
///    requested. With it the bar's whole stone answers the hit test: a press anywhere on
///    the strip that no tab, page, cell or button takes lands on the background, never on
///    the world behind it (and it is the drop target §6.4.2 names).
/// 2. `GetChildRecursive(0x100000B1)` — the endowment well (a type-3 Field authoring only
///    the tooltip-root pair, not a valid `m_TTText`, so class-false too) — requested, then
///    `SetVisible(false)`: the well starts hidden, mouse-visible for whenever
///    `UpdateEndowmentIcon` ([`App::spellbar_refresh`]) shows it. Its three children are
///    fetched but NOT requested.
///
/// Both are looked up under the bar's own root (the bank Panel's parent), as
/// `GetChildRecursive` on the panel does.
pub fn set_spellbar_mouse_visible(gameplay: &mut ac_ui::tree::UiManager) {
    let Some(root) = gameplay
        .get_element(BANK_PANEL)
        .and_then(|p| gameplay.elements[p].parent)
    else {
        return;
    };
    if let Some(bg) = gameplay.find_in_subtree(root, BACKGROUND) {
        gameplay.elements[bg].mouse_visible_req = true;
    }
    if let Some(well) = gameplay.find_in_subtree(root, ENDOWMENT) {
        gameplay.elements[well].mouse_visible_req = true;
        gameplay.set_visible(well, false);
    }
}

impl App {
    /// The bank's list — the `PlayerModule`'s `favorite_spells_[bank]`.
    pub fn spellbar_bank(&self, bank: usize) -> Vec<u32> {
        self.session
            .player_description()
            .and_then(|d| d.module.favourite_spells.get(bank).cloned())
            .unwrap_or_default()
    }

    /// `GetOpenSubMenuIndex`: the Panel's open page (`m_OpenPageToken`) → 0…7, anything
    /// else → 0.
    pub fn spellbar_open_bank(&self) -> usize {
        self.ui
            .index_of(BANK_PANEL)
            .and_then(|p| self.ui.gameplay.elements[p].open_page)
            .and_then(|o| PAGES.iter().position(|&p| p == o))
            .unwrap_or(0)
    }

    /// The open bank's ItemList element (the page's `0x100000B6`).
    pub fn spellbar_open_list(&self) -> Option<usize> {
        let page = self.ui.index_of(PAGES[self.spellbar_open_bank()])?;
        self.ui.gameplay.find_in_subtree(page, BANK_LIST)
    }

    /// The bar's own root — the layout root the bank Panel hangs off.
    fn spellbar_root(&self) -> Option<usize> {
        let panel = self.ui.index_of(BANK_PANEL)?;
        self.ui.gameplay.elements[panel].parent
    }

    /// The cells a bank list draws: one row padded with empty cells to its width
    /// (`max_columns` −1, `widgets.md` §4.2).
    pub fn spellbar_cell_count(&self, list: usize, bound: usize) -> usize {
        let w = self.ui.gameplay.elements[list].rect.w;
        let cw = self
            .ui
            .cell_chrome
            .get(&BANK_LIST)
            .map_or(32, |c| c.w.max(1));
        bound.max((w / cw).max(0) as usize)
    }

    /// The cell of the OPEN bank's list under the pointer: `(cell index, its rect)`.
    pub fn spellbar_cell_at(&self, element: usize, at: (i32, i32)) -> Option<(usize, Rect)> {
        let list = self.spellbar_open_list()?;
        if element != list && !self.ui.gameplay.is_descendant(element, list) {
            return None;
        }
        let chrome = *self.ui.cell_chrome.get(&BANK_LIST)?;
        let n = self.spellbar_cell_count(list, self.spellbar_bank(self.spellbar_open_bank()).len());
        let rect = self.ui.gameplay.abs_rect(list);
        let el = &self.ui.gameplay.elements[list];
        ac_ui::draw::item_cell_rects(el, rect, chrome, n)
            .into_iter()
            .find(|(_, cr)| {
                at.0 >= cr.x && at.1 >= cr.y && at.0 < cr.x + cr.w && at.1 < cr.y + cr.h
            })
    }

    /// Is `element` inside the bar at all (an item drop on it does nothing — §6.4.2's hover
    /// answers TRUE for every drag, so the engine's item logic never runs)?
    pub fn spellbar_contains(&self, element: usize) -> bool {
        self.spellbar_root()
            .is_some_and(|r| element == r || self.ui.gameplay.is_descendant(element, r))
    }

    fn spellbar_send(&mut self, payload: ActionPayload) {
        let step = self.session.send_action(&payload);
        let _ = self.emit(&step);
        match payload {
            ActionPayload::AddSpellFavorite { spell, index, bank } => self.log(&format!(
                "-> AddSpellFavorite {} index {index} bank {bank} (0x01E3)",
                self.spell_name(spell)
            )),
            ActionPayload::RemoveSpellFavorite { spell, bank } => self.log(&format!(
                "-> RemoveSpellFavorite {} bank {bank} (0x01E4)",
                self.spell_name(spell)
            )),
            _ => {}
        }
    }

    /// `RemoveSpellFromPlayerModule`: the first match out of the module's list, then `0x01E4`.
    fn spellbar_remove_from_module(&mut self, bank: usize, spell: u32) {
        if let Some(desc) = self.session.player_description_mut() {
            if let Some(list) = desc.module.favourite_spells.get_mut(bank) {
                if let Some(p) = list.iter().position(|&s| s == spell) {
                    list.remove(p);
                }
            }
        }
        self.spellbar_send(ActionPayload::RemoveSpellFavorite {
            spell,
            bank: bank as i32,
        });
    }

    /// `SpellCastSubMenu::UpdateFromPlayerModule` for every bank (the PlayerDescription and
    /// the spell-removed notices): the **purge** — each id the character no longer knows is
    /// removed from the module and sent as `0x01E4` — then the rows are the list.
    pub fn spellbar_update_from_player_module(&mut self) {
        let banks = self
            .session
            .player_description()
            .map_or(0, |d| d.module.favourite_spells.len());
        for bank in 0..banks.min(8) {
            let stale: Vec<u32> = self
                .spellbar_bank(bank)
                .into_iter()
                .filter(|&s| !self.session.spellbook().knows(s))
                .collect();
            for s in stale {
                self.spellbar_remove_from_module(bank, s);
            }
        }
        self.spellbar_refresh();
    }

    /// `RemoveSpellFromMenu(spell)`: if a row of `bank` holds it, remove it (`0x01E4`, the
    /// rebuild) and return its row.
    fn spellbar_remove_from_menu(&mut self, bank: usize, spell: u32) -> Option<usize> {
        let pos = self.spellbar_bank(bank).iter().position(|&s| s == spell)?;
        self.spellbar_remove_from_module(bank, spell);
        self.spellbar_update_from_player_module();
        Some(pos)
    }

    /// `SpellCastSubMenu::AddFavorite(spell, index, move)` — the one body every add goes
    /// through (§6.4.2 steps 1–8).
    pub fn spellbar_add_favorite(&mut self, bank: usize, spell: u32, index: i32, mv: bool) {
        // 1. Not a move and already there → stop.
        if !mv && self.spellbar_bank(bank).contains(&spell) {
            return;
        }
        // 2.
        if spell == 0 {
            return;
        }
        // 3. The removal shifts the target left.
        let mut index = index;
        if let Some(pos) = self.spellbar_remove_from_menu(bank, spell) {
            if (pos as i32) < index {
                index -= 1;
            }
        }
        // 4 + 6: the count after the insert; −1 → that count.
        let count = self.spellbar_bank(bank).len() as i32 + 1;
        if index == -1 {
            index = count;
        }
        // 7. `PlayerModule::AddSpellFavorite` (InsertPos) and `0x01E3`.
        let Some(desc) = self.session.player_description_mut() else {
            return;
        };
        while desc.module.favourite_spells.len() <= bank {
            desc.module.favourite_spells.push(Vec::new());
        }
        insert_pos(&mut desc.module.favourite_spells[bank], spell, index);
        self.spellbar_send(ActionPayload::AddSpellFavorite {
            spell,
            index,
            bank: bank as i32,
        });
        // 8.
        self.spellbar_select(bank, spell);
    }

    /// Select `spell` in `bank` (`m_selectedSpellID`), clearing the endowment selection, and
    /// scroll its row into view.
    pub fn spellbar_select(&mut self, bank: usize, spell: u32) {
        self.spellbar.selected[bank] = Some(spell);
        self.item_notice();
        self.spellbar.endowment_selected[bank] = false;
        self.item_notice();
        if let Some(i) = self.spellbar_bank(bank).iter().position(|&s| s == spell) {
            if let Some(list) = self
                .ui
                .index_of(PAGES[bank])
                .and_then(|p| self.ui.gameplay.find_in_subtree(p, BANK_LIST))
            {
                if let (Some(wp), Some(chrome)) =
                    (self.ui.wprops, self.ui.cell_chrome.get(&BANK_LIST).copied())
                {
                    let n = self.spellbar_bank(bank).len();
                    let el = &self.ui.gameplay.elements[list];
                    if let Some((origin, size)) =
                        ac_ui::draw::item_cell_origin(el, el.rect, chrome, n, i)
                    {
                        self.ui.gameplay.scroll_to_view_at(&wp, list, origin, size);
                    }
                }
            }
        }
        self.spellbar_refresh();
    }

    /// The endowment: the player's object at `HELD_LOC` whose `InqType` has `TYPE_CASTER`
    /// and whose `_spellID` is non-zero → `(item, spell)`.
    pub fn spellbar_endowment(&self) -> Option<(u32, u32)> {
        let me = self.session.player_id()?.0;
        let item = self
            .session
            .inventory()
            .objects()
            .find(|n| n.weenie.wielder_id == me && n.weenie.location & HELD_LOC != 0)?
            .id;
        let o = self.session.objects().find(|o| o.gid.0 == item)?;
        let spell = u32::from(o.spell_id?);
        (o.object_type & TYPE_CASTER != 0 && spell != 0).then_some((item, spell))
    }

    /// `UpdateEndowmentIcon` + `UpdateCastButtonTooltip` (§6.4.2): the well shown or hidden,
    /// its selected frame, the endowment selected when the open bank has no spell; then the
    /// Cast button's tooltip / state and the name line.
    pub fn spellbar_refresh(&mut self) {
        let bank = self.spellbar_open_bank();
        let endow = self.spellbar_endowment();
        match endow {
            Some(_) => {
                if self.spellbar.selected[bank].is_none() {
                    self.spellbar.endowment_selected[bank] = true;
                    self.item_notice();
                }
            }
            None => {
                self.spellbar.endowment_selected[bank] = false;
                self.item_notice();
            }
        }
        let sel = self.spellbar.endowment_selected[bank];
        if let Some(w) = self.ui.index_of(ENDOWMENT) {
            self.ui.gameplay.set_visible(w, endow.is_some());
            if let Some(f) = self.ui.gameplay.find_in_subtree(w, ENDOWMENT_SELECTED) {
                self.ui.gameplay.set_visible(f, endow.is_some() && sel);
            }
            let tip = endow.map(|(item, spell)| {
                format!(
                    "{} ({})\nDouble-click to cast this spell",
                    self.object_name(item),
                    self.spell_name(spell)
                )
            });
            self.ui.gameplay.elements[w].set_tooltip(tip);
        }
        let (name, tip, enabled) = self.spellbar_cast_tooltip(bank, endow);
        if let Some(b) = self.ui.index_of(CAST_BUTTON) {
            self.ui.gameplay.set_button_state(
                b,
                if enabled {
                    ac_ui::draw::BUTTON_NORMAL
                } else {
                    ac_ui::tree::STATE_GHOSTED
                },
            );
            self.ui.gameplay.elements[b].set_tooltip(tip);
        }
        // `SetText` on the name line and `UpdateEndowmentIcon`'s two images, written
        // through (item DD1): the item's icon over its spell's.
        self.write_text_by_id(NAME_LINE, Some(name.clone().unwrap_or_default()));
        self.spellbar_name_line = name;
        self.item_notice();
        let me = self.session.player_id().map(|i| i.0);
        let icons = endow.and_then(|(item, spell)| {
            let o = self.session.objects().find(|o| o.gid.0 == item)?;
            let (icon, layers) = self.ui.render_icon(o, Some(item) == me)?;
            let backgrounds = &self.ui.spell_backgrounds;
            let overlays = &self.ui.spell_overlays;
            let under = self.spell_table.spell(spell).map(|s| {
                bind::spell_icon(
                    &bind::SpellIconInputs {
                        icon: s.base.icon_id.raw(),
                        power_level: s.formula.power_level(),
                        bitfield: s.base.bitfield,
                    },
                    &bind::SpellIconMaps {
                        backgrounds: &|row| backgrounds.get(&row).copied(),
                        overlays: &|row| overlays.get(&row).copied(),
                    },
                )
            });
            Some((icon, layers, under.filter(|u| u.0 != 0)))
        });
        for (id, icon) in [
            (
                ENDOWMENT_UNDERLAY,
                icons
                    .and_then(|(_, _, u)| u)
                    .map(|(surface, layers)| ac_ui::binding::BoundIcon {
                        surface,
                        layers: ac_ui::binding::IconComposite::Spell(layers),
                        blit: ac_ui::binding::IconBlit::Normal,
                    }),
            ),
            (
                ENDOWMENT_OVERLAY,
                icons.map(|(surface, layers, _)| ac_ui::binding::BoundIcon {
                    surface,
                    layers: ac_ui::binding::IconComposite::Item(layers),
                    blit: ac_ui::binding::IconBlit::Normal,
                }),
            ),
        ] {
            for e in self.ui.gameplay.find_all(id) {
                self.ui.gameplay.set_content_icon(e, icon);
            }
        }
    }

    /// `UpdateCastButtonTooltip`'s table (§6.4.2): `(name line, tooltip, Cast lit)`. The
    /// target rows ask §6.4.2.1's two tests quietly; the tooltip checks no components.
    fn spellbar_cast_tooltip(
        &self,
        bank: usize,
        endow: Option<(u32, u32)>,
    ) -> (Option<String>, Option<String>, bool) {
        let target = self.selected.as_ref().map(|(g, _)| *g);
        // §6.4.2.2 (a): the endowment rows when an endowment exists AND the open bank has no
        // selected spell (the *endowment selected* flag agrees, but is not what is read).
        if let Some((item, spell)) = endow.filter(|_| self.spellbar.selected[bank].is_none()) {
            let item_name = self.object_name(item);
            let line = Some(format!("{item_name} ({})", self.spell_name(spell)));
            // §6.4.2.2 (b): the one question — `ItemUses::IsUseable_SelfTarget`; a
            // self-usable item is `USE the <item>` whatever is selected.
            let targeted = !self
                .session
                .inventory()
                .get(item)
                .map(|n| n.weenie.useability)
                .is_some_and(|u| ac_inventory::place::ItemUses(u).is_useable_self_target());
            return match (targeted, target) {
                (false, _) => (line, Some(format!("USE the {item_name}")), true),
                (true, None) => (
                    line,
                    Some(format!("You must select a target for the {item_name}")),
                    false,
                ),
                (true, Some(t)) if self.target_compatible_with_object(t, item) => (
                    line,
                    Some(format!("USE the {item_name} on {}", self.object_name(t))),
                    true,
                ),
                (true, Some(_)) => (
                    line,
                    Some(format!(
                        "You must select an appropriate\ntarget for the {item_name}"
                    )),
                    false,
                ),
            };
        }
        let Some(spell) = self.spellbar.selected[bank] else {
            let all_empty = (0..8).all(|b| self.spellbar_bank(b).is_empty());
            let tip = if endow.is_none() && all_empty {
                "You have no spells ready to cast"
            } else {
                "Select a spell to cast"
            };
            return (None, Some(tip.into()), false);
        };
        let name = self.spell_name(spell);
        let untargeted = self.spell_table.spell(spell).map_or(true, |s| {
            s.has_flag(ac_magic::enums::SPELL_INDEX_SELF_TARGETED)
                || s.target_type() == ac_magic::enums::TYPE_SELF
        });
        if untargeted {
            return (Some(name.clone()), Some(format!("CAST {name}")), true);
        }
        match target {
            None => (
                Some(name.clone()),
                Some(format!("You must select a target for {name}")),
                false,
            ),
            Some(t) if self.object_compatible_with_spell(t, spell) => (
                Some(name.clone()),
                Some(format!("CAST {name} on {}", self.object_name(t))),
                true,
            ),
            Some(_) => (
                Some(name.clone()),
                Some(format!("You must select an appropriate target for {name}")),
                false,
            ),
        }
    }

    /// `ClientMagicSystem::ObjectCompatibleWithSpell` → `ObjectCompatibleWithSpellTargetType`,
    /// quiet (§6.4.2.1's nine rows) — the one rule in `ac_magic::cast`, the cast's own.
    pub fn object_compatible_with_spell(&self, object: u32, spell: u32) -> bool {
        let Some(s) = self.spell_table.spell(spell) else {
            return false;
        };
        ac_magic::cast::object_compatible_with_spell_target_type(
            s.target_type(),
            object,
            self.session.player_id(),
            self.session.spell_target_facts(object),
        )
        .is_ok()
    }

    /// `ItemHolder::TargetCompatibleWithObject(target, item)`, quiet (§6.4.2.1's six rows).
    pub fn target_compatible_with_object(&self, target: u32, item: u32) -> bool {
        use ac_inventory::place::{ItemUses, USEABLE_CONTAINED, USEABLE_WIELDED};
        let me = self.session.player_id().map_or(0, |i| i.0);
        let model = self.session.inventory();
        let tobj = self.session.objects().find(|o| o.gid.0 == target);
        // 1.
        if target == 0 || item == 0 || tobj.is_none() {
            return false;
        }
        let Some(inode) = model.get(item) else {
            return false;
        };
        let uses = ItemUses(inode.weenie.useability);
        // 2.
        if !model.owned_by_player(item)
            && matches!(
                uses.least_limited_source_use(),
                USEABLE_CONTAINED | USEABLE_WIELDED
            )
        {
            return false;
        }
        // 3.
        if self.trade_state.get(&target).copied() == Some(1) {
            return false;
        }
        // 4.
        if !model.owned_by_player(target) {
            match uses.least_limited_target_use() {
                USEABLE_CONTAINED if !(target == me && uses.is_useable_self_target()) => {
                    return false
                }
                USEABLE_WIELDED => return false,
                _ => {}
            }
        }
        // 5.
        if target == me && !uses.is_useable_self_target() {
            return false;
        }
        // 6.
        let ttype = tobj.map_or(0, |o| o.object_type);
        inode.weenie.target_type & ttype != 0
    }

    /// `ComponentTracker::ComponentIsOwned(SCIDtoWCID(scid))` (§6.4.2.1 items 3–4): held while
    /// at least one owned object is of that class; no count is read.
    pub fn component_held(&self, scid: u32) -> bool {
        let Some(&wcid) = self.ui.scid_to_wcid.get(&scid) else {
            return false;
        };
        let model = self.session.inventory();
        self.session
            .objects()
            .any(|o| o.wcid == wcid && model.owned_by_player(o.gid.0))
    }

    /// `gmSpellcastingUI::Cast()` @ 0xC6050.
    pub fn spellbar_cast(&mut self) {
        let bank = self.spellbar_open_bank();
        if self.spellbar.endowment_selected[bank] {
            if let Some((item, _)) = self.spellbar_endowment() {
                self.send_use(item);
                return;
            }
        }
        let Some(spell) = self.spellbar.selected[bank] else {
            self.add_text_to_scroll(NO_SPELL_SELECTED, DISPLAY_TYPE, 0);
            return;
        };
        let target = self.selected.as_ref().map(|(g, _)| ObjectId(*g));
        self.cast_spell(spell, target);
    }

    /// The cast steps from the spell on, as `gmSpellcastingUI::Cast()` runs them for the
    /// selected row — shared with item EXT2's `Action::Cast`, which names the spell and the
    /// target itself. The order and every line are the bar's.
    pub fn cast_spell(&mut self, spell: u32, target: Option<ObjectId>) {
        // §6.4.2.1: the components are checked HERE, at the press — each SCID → WCID, held
        // while an owned object is of that class.
        // The list is `GetAppropriateSpellFormula`'s (§6.4.2.1 item 2) — the Infused
        // augmentation's or an owned focus's scarab-only formula, else the account-customized one
        // (`dat/spell.md` §3.9).
        let formula = self.session.formula_inputs();
        let held: std::collections::HashSet<u32> = self
            .spell_table
            .spell(spell)
            .map(|s| {
                s.appropriate_formula(&formula)
                    .components()
                    .iter()
                    .copied()
                    .filter(|&c| self.component_held(c))
                    .collect()
            })
            .unwrap_or_default();
        let decision = self
            .session
            .decide_cast(&self.spell_table, spell, target, &|c| held.contains(&c));
        match decision {
            ac_magic::cast::CastDecision::Send(a) => {
                // §6.4.2.1 (A·R377): `CastSpell` asks `ObjectCompatibleWithSpell` with
                // `announce`, and a pass prints "Casting %hs" (the spell name) at `0x1A` —
                // the test runs at the targeted send site only (§3.10.4 step 5).
                if matches!(a, ac_proto::magic::MagicAction::CastTargetedSpell { .. }) {
                    let line = format!("Casting {}", self.spell_name(spell));
                    self.add_text_to_scroll(&line, DISPLAY_TYPE, 0);
                }
                // `FreeHandsAndCastSpell` opens with `MaybeStopCompletely`
                // (`physics/movement.md` §3.9.1 (e) #5): the stop's `MoveToState` goes out
                // BEFORE the cast — autorun off, the lists cleared, unless server-controlled.
                self.maybe_stop_completely("CastSpell");
                let step = self.session.send_cast(a);
                let _ = self.emit(&step);
                self.log(&format!(
                    "cast {} -> {} ({:#06x})",
                    self.spell_name(spell),
                    a.name(),
                    a.opcode()
                ))
            }
            ac_magic::cast::CastDecision::Refuse(r) => {
                self.log(&format!("cast {} refused: {r:?}", self.spell_name(spell)));
                // §3.10.4 / §6.4.2.1: `CastSpell` asks with its lines on — each at `0x1A`.
                let name = target.map(|t| self.object_name(t.0)).unwrap_or_default();
                if let Some(s) = r.line(&name) {
                    self.add_text_to_scroll(&s, DISPLAY_TYPE, 0);
                }
            }
        }
    }

    /// `gmSpellcastingUI::RecvNotice_SetCombatMode` — `SetVisible(mode == 8)` — is one of
    /// the `0x4DD1FB` listeners [`App::combat_mode_changed`] runs (`panels.md` §6.11.3); this
    /// prints the bar's login state once.
    pub fn spellbar_login_line(&mut self) {
        let lens: Vec<usize> = (0..8).map(|b| self.spellbar_bank(b).len()).collect();
        let chrome = self.ui.cell_chrome.contains_key(&BANK_LIST);
        self.log(&format!(
            "spell bar: root {:?}, list chrome {chrome}, banks {lens:?}",
            self.spellbar_root()
        ));
    }

    /// A left / right / double press on the bar (§6.4.2 *Casting from the bar*): a row of
    /// the open bank selects (7), casts (10) or is the base's `ExamineSpell` (8); the
    /// endowment well selects (7), casts (10) or examines the item (8).
    pub fn spellbar_press(&mut self, element: usize, action: u32) -> bool {
        let at = (self.cursor.0 as i32, self.cursor.1 as i32);
        let bank = self.spellbar_open_bank();
        if let Some(w) = self.ui.index_of(ENDOWMENT) {
            if element == w || self.ui.gameplay.is_descendant(element, w) {
                if let Some((item, _)) = self.spellbar_endowment() {
                    match action {
                        uin::SELECT_LEFT => {
                            self.spellbar.selected[bank] = None;
                            self.item_notice();
                            self.spellbar.endowment_selected[bank] = true;
                            self.item_notice();
                            self.spellbar_refresh();
                        }
                        uin::SELECT_DBL_LEFT => self.spellbar_cast(),
                        uin::SELECT_RIGHT => self.examine_object(item),
                        _ => {}
                    }
                }
                return true;
            }
        }
        let Some((cell, _)) = self.spellbar_cell_at(element, at) else {
            return false;
        };
        let Some(spell) = self.spellbar_bank(bank).get(cell).copied() else {
            return true;
        };
        match action {
            uin::SELECT_LEFT => self.spellbar_select(bank, spell),
            uin::SELECT_DBL_LEFT => self.spellbar_cast(),
            uin::SELECT_RIGHT => self.examine_spell(spell),
            _ => {}
        }
        true
    }

    /// The Cast button's click (element message 1). A ghosted button broadcasts no click.
    pub fn spellbar_cast_press(&mut self, element: usize) -> bool {
        let Some(b) = self.ui.index_of(CAST_BUTTON) else {
            return false;
        };
        if element != b && !self.ui.gameplay.is_descendant(element, b) {
            return false;
        }
        if self.ui.gameplay.elements[b].cur_state != ac_ui::tree::STATE_GHOSTED {
            self.spellbar_cast();
        }
        true
    }

    /// A left press that may start a spell drag: a spellbook row, or a row of the open bank.
    pub fn arm_spell_drag(&mut self, element: usize) {
        let at = (self.cursor.0 as i32, self.cursor.1 as i32);
        let bank = self.spellbar_open_bank();
        let hit = match self.spellbar_cell_at(element, at) {
            Some((cell, rect)) => self
                .spellbar_bank(bank)
                .get(cell)
                .map(|&s| (s, Some(bank), rect)),
            None => self
                .spellbook_cell_hit(element, at)
                .map(|(s, r)| (s, None, r)),
        };
        self.spellbar.drag = hit.map(|(spell, from_bank, rect)| SpellDrag {
            spell,
            from_bank,
            press: at,
            grab: (at.0 - rect.x, at.1 - rect.y),
            cell: (rect.w, rect.h),
            active: false,
        });
    }

    /// `StartDragandDrop`'s threshold (`dx² + dy² > 15`); a bar row's drag start runs
    /// `RecvNotice_ItemListBeginDrag` → `RemoveSpellFromMenu` AT ONCE (`0x01E4`).
    pub fn start_spell_drag(&mut self) {
        let at = (self.cursor.0 as i32, self.cursor.1 as i32);
        let Some(d) = self.spellbar.drag.as_mut() else {
            return;
        };
        if d.active {
            return;
        }
        let (dx, dy) = (at.0 - d.press.0, at.1 - d.press.1);
        if dx * dx + dy * dy <= 15 {
            return;
        }
        d.active = true;
        let d = *d;
        // Item UM4: the ghost's link, at the drag's start.
        let ghost = self.spell_drag_ghost_items();
        self.ui.hold_ghost(1, &ghost);
        match d.from_bank {
            Some(bank) => {
                self.spellbar_remove_from_menu(bank, d.spell);
            }
            // `panels.md` §6.4.1 *Dragging a row* (U92): a spellbook row that is not the
            // selected one clears the selection — `SetSelectedObject(0, 0)`.
            None if self.spellbook_selected != Some(d.spell) => self.set_selected(None),
            None => {}
        }
    }

    /// The hover (`OnItemListDragOver`): a spell drag over a cell of the open bank paints it
    /// `0x10000040`; nothing else paints.
    pub fn spellbar_drag_hover(&self) -> Option<(u32, usize, u32)> {
        let d = self.spellbar.drag.filter(|d| d.active)?;
        let _ = d;
        let at = (self.cursor.0 as i32, self.cursor.1 as i32);
        let over = self.mouse.over?;
        let (cell, _) = self.spellbar_cell_at(over, at)?;
        Some((BANK_LIST, cell, bind::drop::DragAccept::Accept.state_id()))
    }

    /// The drop (`HandleDropRelease`, §6.4.2's table): a row / empty cell of the open bank →
    /// insert before it; the background → the open bank's end; a tab button → that bank's
    /// end (the tab is not opened); anywhere else nothing (a dragged-off bar row stays gone).
    /// Returns whether a spell drag ended here.
    pub fn finish_spell_drag(&mut self) -> bool {
        let Some(d) = self.spellbar.drag.take() else {
            return false;
        };
        if !d.active {
            return false;
        }
        // Item UM4: the ghost goes with the drag — its link released.
        self.ui.hold_ghost(1, &[]);
        self.drag_hover = None;
        self.item_notice();
        let at = (self.cursor.0 as i32, self.cursor.1 as i32);
        let Some(over) = self.mouse.over else {
            return true;
        };
        if let Some((cell, _)) = self.spellbar_cell_at(over, at) {
            let bank = self.spellbar_open_bank();
            self.spellbar_add_favorite(bank, d.spell, cell as i32, true);
            return true;
        }
        let mut n = Some(over);
        while let Some(k) = n {
            let id = self.ui.gameplay.elements[k].desc.element_id;
            if let Some(bank) = TABS.iter().position(|&t| t == id) {
                self.spellbar_add_favorite(bank, d.spell, -1, true);
                return true;
            }
            if id == BACKGROUND {
                let bank = self.spellbar_open_bank();
                self.spellbar_add_favorite(bank, d.spell, -1, true);
                return true;
            }
            n = self.ui.gameplay.elements[k].parent;
        }
        if d.from_bank.is_some() {
            self.log(&format!(
                "{} dragged off the spell bar",
                self.spell_name(d.spell)
            ));
        }
        true
    }

    /// The spell drag's ghost: the spell's composite icon at the grab offset, over everything.
    pub fn spell_drag_ghost_items(&self) -> Vec<ac_ui::draw::DrawItem> {
        let Some(d) = self.spellbar.drag.filter(|d| d.active) else {
            return Vec::new();
        };
        let Some(spell) = self.spell_table.spell(d.spell) else {
            return Vec::new();
        };
        let (icon, layers) = bind::spell_icon(
            &bind::SpellIconInputs {
                icon: spell.base.icon_id.raw(),
                power_level: spell.formula.power_level(),
                bitfield: spell.base.bitfield,
            },
            &bind::SpellIconMaps {
                backgrounds: &|row| self.ui.spell_backgrounds.get(&row).copied(),
                overlays: &|row| self.ui.spell_overlays.get(&row).copied(),
            },
        );
        let at = (self.cursor.0 as i32, self.cursor.1 as i32);
        let rect = Rect {
            x: at.0 - d.grab.0,
            y: at.1 - d.grab.1,
            w: d.cell.0.min(32),
            h: d.cell.1.min(32),
        };
        vec![
            ac_ui::draw::DrawItem::SurfaceBegin {
                element: crate::play::inventory::DRAG_ICON_ROOT,
                index: usize::MAX,
                rect,
                full: rect,
                opacity: 1.0,
                surface: None,
                tile: false,
                base: None,
            },
            ac_ui::draw::DrawItem::Icon {
                element: crate::play::inventory::DRAG_ICON_ROOT,
                rect,
                surface: icon,
                layers: ac_ui::IconComposite::Spell(layers),
                blit: ac_ui::IconBlit::Normal,
                clip: None,
            },
            ac_ui::draw::DrawItem::SurfaceEnd,
        ]
    }

    /// The `MagicCombat` map (§6.4.2's key table; live only in magic mode). Returns whether
    /// the action was one of the 21.
    pub fn spellbar_action(&mut self, a: u32) -> bool {
        let bank = self.spellbar_open_bank();
        let rows = self.spellbar_bank(bank);
        let has_endow = self.spellbar_endowment().is_some();
        // The selection as a position: `Some(i)` a row, `None` the endowment (or nothing).
        let cur = self.spellbar.selected[bank].and_then(|s| rows.iter().position(|&r| r == s));
        let on_endow = self.spellbar.endowment_selected[bank];
        enum Pick {
            Row(usize),
            Endow,
            Keep,
        }
        let pick = match a {
            action::CAST_CURRENT => {
                self.spellbar_cast();
                return true;
            }
            action::NEXT_SPELL => match (cur, on_endow) {
                (_, true) if !rows.is_empty() => Pick::Row(0),
                (Some(i), _) if i + 1 < rows.len() => Pick::Row(i + 1),
                (Some(_), _) if has_endow => Pick::Endow,
                (_, _) if !rows.is_empty() => Pick::Row(0),
                _ => Pick::Keep,
            },
            action::PREV_SPELL => match (cur, on_endow) {
                (_, true) if !rows.is_empty() => Pick::Row(rows.len() - 1),
                (Some(0), _) if has_endow => Pick::Endow,
                (Some(i), _) if i > 0 => Pick::Row(i - 1),
                (_, _) if !rows.is_empty() => Pick::Row(rows.len() - 1),
                _ => Pick::Keep,
            },
            action::FIRST_SPELL => {
                if has_endow {
                    Pick::Endow
                } else if rows.is_empty() {
                    Pick::Keep
                } else {
                    Pick::Row(0)
                }
            }
            action::LAST_SPELL => {
                if !rows.is_empty() {
                    Pick::Row(rows.len() - 1)
                } else if has_endow {
                    Pick::Endow
                } else {
                    Pick::Keep
                }
            }
            action::NEXT_TAB | action::PREV_TAB | action::FIRST_TAB | action::LAST_TAB => {
                let to = match a {
                    action::NEXT_TAB => (bank + 1) % 8,
                    action::PREV_TAB => (bank + 7) % 8,
                    action::FIRST_TAB => 0,
                    _ => 7,
                };
                self.spellbar_open_tab(to);
                return true;
            }
            a if (action::SLOT_1..=action::SLOT_12).contains(&a) => {
                let n = (a - action::SLOT_1) as usize;
                if let Some(&s) = rows.get(n) {
                    self.spellbar_select(bank, s);
                    self.spellbar_cast();
                }
                return true;
            }
            _ => return false,
        };
        match pick {
            Pick::Row(i) => self.spellbar_select(bank, rows[i]),
            Pick::Endow => {
                self.spellbar.selected[bank] = None;
                self.item_notice();
                self.spellbar.endowment_selected[bank] = true;
                self.item_notice();
                self.spellbar_refresh();
            }
            Pick::Keep => self.spellbar_refresh(),
        }
        true
    }

    /// **Item WG1 — element message `0x2C`'s delivery** (`ui/panels.md` §6.4.2.2 (c.1),
    /// A·R424): `UIElementManager::BroadcastElementMessage` hands it to the sender's own
    /// listener, then `ForwardElementMessage` climbs host → parents → root; with no parent
    /// left, `DefElementMessageHandler` looks the sender up in the manager's id table, whose
    /// one registration is `gmEpilogueUI`'s — so an unanswered `0x2C` is DROPPED (no queue,
    /// no retry, no log). On the climb only two listeners answer it: `gmSpellcastingUI`
    /// (`0x10000061`, any sender → `UpdateEndowmentIcon`, `UpdateCastButtonTooltip`, the open
    /// bank's badges) and `gmVendorUI` (`0x10000062`, sender `0x100000B8` only → the open
    /// page's refresh). Run right after each `OpenTab` caller.
    pub fn deliver_element_messages(&mut self) {
        for (sender, msg) in self.ui.gameplay.take_element_messages() {
            if msg != ac_ui::tree::ELEMENT_MESSAGE_PAGE_OPENED {
                continue;
            }
            let sender_id = self.ui.gameplay.elements[sender].desc.element_id;
            let mut at = Some(sender);
            while let Some(e) = at {
                match self.ui.gameplay.elements[e].desc.element_id {
                    SPELLCASTING_UI => {
                        self.spellbar_refresh();
                        break;
                    }
                    VENDOR_UI if sender_id == ac_ui::panels::vendor::TAB_HOST => {
                        self.vendor_page_opened();
                        break;
                    }
                    _ => {}
                }
                at = self.ui.gameplay.elements[e].parent;
            }
        }
    }

    /// Open bank `to`'s page — the tab button's own click (`UIElement_Panel`'s tab law).
    fn spellbar_open_tab(&mut self, to: usize) {
        let (Some(panel), Some(wp)) = (self.ui.index_of(BANK_PANEL), self.ui.wprops) else {
            return;
        };
        ac_ui::panel::open_tab(&mut self.ui.gameplay, &wp, panel, TABS[to]);
        // `Update`'s `0x2C` → the bar's own listener (item WG1).
        self.deliver_element_messages();
    }

    /// The spellbook's double-click (`SendNotice_AddSpellShortcut` →
    /// `RecvNotice_AddSpellShortcut`): the open bank, `AddFavorite(spell, −1, FALSE)`.
    pub fn spellbar_add_shortcut(&mut self, spell: u32) {
        let bank = self.spellbar_open_bank();
        self.spellbar_add_favorite(bank, spell, -1, false);
    }

    /// The bar list's cell tooltip: `<spell name>\nDouble-click to cast this spell`.
    pub fn spellbar_cell_tooltip(&self, cell: usize) -> Option<String> {
        let spell = *self.spellbar_bank(self.spellbar_open_bank()).get(cell)?;
        Some(format!(
            "{}\nDouble-click to cast this spell",
            self.spell_name(spell)
        ))
    }
}

/// The bar's read-through binding: the open bank's cells (one row, padded; badges 0…8; the
/// selected row highlighted), the spell-name line, the endowment well's two icons.
pub struct SpellBarBindings<'a> {
    pub rows: Vec<u32>,
    pub pad: usize,
    pub selected: Option<u32>,
    pub table: &'a ac_magic::SpellBook,
    pub maps: bind::SpellIconMaps<'a>,
    pub name_line: Option<String>,
    /// `(item icon, its layers, the endowment's spell)`.
    pub endowment: Option<(u32, ac_ui::IconLayers, u32)>,
    pub drag_over: Option<(u32, usize, u32)>,
}

impl SpellBarBindings<'_> {
    fn spell_icon(&self, id: u32) -> (u32, ac_ui::SpellIconLayers) {
        let Some(spell) = self.table.spell(id) else {
            return (0, ac_ui::SpellIconLayers::default());
        };
        bind::spell_icon(
            &bind::SpellIconInputs {
                icon: spell.base.icon_id.raw(),
                power_level: spell.formula.power_level(),
                bitfield: spell.base.bitfield,
            },
            &self.maps,
        )
    }
}

impl Bindings for SpellBarBindings<'_> {
    fn meter(&self, _element_id: u32) -> Option<ac_ui::MeterValue> {
        None
    }
    /// The name line is written by `spellbar_refresh` (item DD1).
    fn text(&self, _element_id: u32) -> Option<String> {
        None
    }
    fn grid(&self, element_id: u32) -> Vec<GridCell> {
        if element_id != BANK_LIST {
            return Vec::new();
        }
        let mut cells: Vec<GridCell> = self
            .rows
            .iter()
            .enumerate()
            .map(|(i, &id)| {
                let (icon, layers) = self.spell_icon(id);
                GridCell {
                    icon: (icon != 0).then_some(icon),
                    layers: IconComposite::Spell(layers),
                    highlight: self.selected == Some(id),
                    shortcut: (i < BADGED_ROWS).then_some(i as u32),
                    ..GridCell::default()
                }
            })
            .collect();
        cells.resize(self.pad.max(cells.len()), GridCell::default());
        cells
    }
    fn drag_accept(&self, element_id: u32, cell: usize) -> u32 {
        match self.drag_over {
            Some((l, c, s)) if l == element_id && c == cell => s,
            _ => 0,
        }
    }
    /// A spell cell's identity for a re-add (`itemID` 0, `widgets.md` §4.2.1 (a)).
    fn cell_ident(&self, element_id: u32, cell: usize) -> Option<u32> {
        (element_id == BANK_LIST)
            .then(|| self.rows.get(cell).map(|&id| bind::SPELL_IDENT | id))
            .flatten()
    }
    fn icon(&self, element_id: u32) -> Option<u32> {
        let (item_icon, _, spell) = self.endowment?;
        match element_id {
            ENDOWMENT_UNDERLAY => Some(self.spell_icon(spell).0).filter(|&i| i != 0),
            ENDOWMENT_OVERLAY => Some(item_icon),
            _ => None,
        }
    }
    fn icon_layers(&self, element_id: u32) -> IconComposite {
        match (element_id, self.endowment) {
            (ENDOWMENT_UNDERLAY, Some((_, _, spell))) => {
                IconComposite::Spell(self.spell_icon(spell).1)
            }
            (ENDOWMENT_OVERLAY, Some((_, layers, _))) => IconComposite::Item(layers),
            _ => IconComposite::default(),
        }
    }
}

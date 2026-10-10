//! The toolbar's launched windows written through (item DD1 stage 2, ADR 0013): Link
//! Status (`ui/panels.md` §6.14), the two effects windows (§6.15) and Vitae (§6.16). Each
//! writer is the window's own `Update`, run from the entries its section states, and writes
//! what the window displays into its elements through [`crate::panels::held`].
//!
//! Character Information (§6.13) is NOT here: one of its three entries is
//! `RecvNotice_LoadChanged`, whose sender `specs/` does not state (item DD1's STOP on it).

use crate::panels::held::{self, Held};
use crate::panels::launched;
use crate::play::app::App;
use ac_ui::binding::{BoundIcon, IconBlit};
use ac_ui::panels;

/// `m_nextDurationUpdate`'s step (§6.15): `UpdateDurations` runs no more than once per
/// 1.0 s while the window is visible.
pub const EFFECTS_DURATION_SECS: f64 = 1.0;

/// The two effects windows: (PanelID, `UI_Effects_EffectsUIType`).
pub const EFFECTS_WINDOWS: [(u32, u32); 2] = [
    (panels::effects::PANEL_ID_BENEFICIAL, 1),
    (panels::effects::PANEL_ID_HARMFUL, 2),
];

impl App {
    fn text_entry_prop(&self) -> Option<u32> {
        self.ui.text_props().map(|tp| tp.entry)
    }

    /// §6.14: the Link Status text, written when `gmLinkStatusUI::Update` rebuilt it (on
    /// the show, then every 5.0 s, and after a ping reply).
    pub fn link_status_write(&mut self) {
        let (Some(entry), Some(root)) = (
            self.text_entry_prop(),
            self.ui.panel_tab(panels::linkstatus::PANEL_ID),
        ) else {
            return;
        };
        let t = self.link_text.text();
        let h = Held::Text((!t.is_empty()).then(|| t.to_string()));
        let mut w = Vec::new();
        held::each(&self.ui.gameplay, root, panels::linkstatus::TEXT, h, &mut w);
        held::apply(&mut self.ui.gameplay, entry, w);
    }

    /// `gmVitaeUI::Update` (§6.16) — only while the window is visible: the vitae text.
    /// Run from `RecvNotice_VitaeChanged` and the registered quality `0x81` (PropertyInt
    /// 129 VitaeCpPool). [DERIVED — §6.16 states no show entry; the §6.13 frame it shares
    /// answers its show `0x18` with `Update`, so this one does too]
    pub fn vitae_update(&mut self) {
        let (Some(entry), Some(root)) = (
            self.text_entry_prop(),
            self.ui.panel_tab(panels::vitae::PANEL_ID),
        ) else {
            return;
        };
        if !self.ui.gameplay.is_shown(root) {
            return;
        }
        let default = ac_object::PropertyStore::default();
        let ints = &self.session.player_properties().unwrap_or(&default).ints;
        let strings = launched::Strings {
            tables: &self.ui.strings,
            fmt: &self.ui.number_format,
        };
        let vitae = f64::from(launched::registry_vitae(self.session.enchantments()));
        let text = launched::vitae_text(strings, vitae, ints);
        let mut w = Vec::new();
        held::each(
            &self.ui.gameplay,
            root,
            panels::vitae::TEXT,
            Held::Text(Some(text)),
            &mut w,
        );
        held::apply(&mut self.ui.gameplay, entry, w);
    }

    /// `RecvNotice_EnchantmentsChanged` (§6.15): `m_bNeedToRebuild` on both windows.
    pub fn effects_enchantments_changed(&mut self) {
        self.effects_need_rebuild = [true, true];
    }

    /// Each frame: a visible effects window runs its `Update` on its show and then no
    /// more than once per [`EFFECTS_DURATION_SECS`] (§6.15's global-message-3 listener,
    /// registered by the show and unregistered by the hide).
    /// [DERIVED — §6.15 puts `RebuildList` "on the next `Update`" and `UpdateDurations` on
    /// the 1.0 s listener; the listener's tick is read as that next `Update`]
    pub fn effects_tick(&mut self) {
        let now = self.now();
        for (win, (pid, _)) in EFFECTS_WINDOWS.into_iter().enumerate() {
            let Some(root) = self.ui.panel_tab(pid) else {
                continue;
            };
            if !self.ui.gameplay.is_shown(root) {
                self.effects_next_duration[win] = None;
                continue;
            }
            #[allow(clippy::unnecessary_map_or)] // MSRV 1.80: no `is_none_or`
            let due = self.effects_next_duration[win].map_or(true, |t| now >= t);
            if due {
                self.effects_update(win, root, now);
                self.effects_next_duration[win] = Some(now + EFFECTS_DURATION_SECS);
            }
        }
    }

    /// The registry's rows for window `win` as of `now` (`RebuildList`'s walk, §6.15).
    fn effect_rows_now(&self, win: usize, now: f64) -> Vec<launched::EffectRow> {
        let spells = &self.spell_table;
        let backgrounds = &self.ui.spell_backgrounds;
        let overlays = &self.ui.spell_overlays;
        // §4.13: every spell icon goes through `CompositeSpellIcon`.
        let spell_layers = |spell_id: u16| -> ac_ui::SpellIconLayers {
            let Some(spell) = spells.spell(u32::from(spell_id)) else {
                return ac_ui::SpellIconLayers::default();
            };
            crate::panels::spell_icon(
                &crate::panels::SpellIconInputs {
                    icon: spell.base.icon_id.raw(),
                    power_level: spell.formula.power_level(),
                    bitfield: spell.base.bitfield,
                },
                &crate::panels::SpellIconMaps {
                    backgrounds: &|row| backgrounds.get(&row).copied(),
                    overlays: &|row| overlays.get(&row).copied(),
                },
            )
            .1
        };
        // `_start_time` is rebased at UNPACK (§3.11.2, item ES1); this only reads it.
        launched::effect_rows(
            self.session.enchantments(),
            spells,
            EFFECTS_WINDOWS[win].1,
            now,
            &spell_layers,
        )
    }

    /// `gmEffectsUI::Update` for window `win` (§6.15): `RebuildList` when flagged (the
    /// list flushed and refilled name-sorted, each row's name and 3Alpha spell icon, a
    /// selection no longer enchanted cleared, `UpdateSelection`), then every row's
    /// duration (`UpdateDurations`, gated on the SpellDuration option).
    fn effects_update(&mut self, win: usize, root: usize, now: f64) {
        let Some(entry) = self.text_entry_prop() else {
            return;
        };
        let Some(list) = self
            .ui
            .gameplay
            .find_in_subtree(root, panels::effects::LIST)
        else {
            return;
        };
        let rows = self.effect_rows_now(win, now);
        let mut w = Vec::new();
        if self.effects_need_rebuild[win] {
            self.effects_need_rebuild[win] = false;
            self.effects_rows[win] = rows.iter().map(|r| r.spell_id).collect();
            if self.effects_selected[win].is_some_and(|id| !self.effects_rows[win].contains(&id)) {
                self.effects_selected[win] = None;
            }
            self.ui.sync_list_at(list, rows.len());
            let g = &self.ui.gameplay;
            for (i, &r) in g.list_items(list).iter().enumerate() {
                let Some(row) = rows.get(i) else { break };
                held::each(
                    g,
                    r,
                    panels::effects::ROW_NAME,
                    Held::Text(Some(row.name.clone())),
                    &mut w,
                );
                // `GetSpellIcon` (§4.13) blitted 3Alpha into the icon Field (§6.15).
                held::each(
                    g,
                    r,
                    panels::effects::ROW_ICON,
                    Held::Icon(Some(BoundIcon {
                        surface: row.icon,
                        layers: row.layers.into(),
                        blit: IconBlit::ThreeAlpha,
                    })),
                    &mut w,
                );
            }
            held::apply(&mut self.ui.gameplay, entry, std::mem::take(&mut w));
            self.effects_update_selection(win);
        }
        // `UpdateDurations`: each row's `GetDuration` → `Update(double)`.
        let show_duration = self
            .session
            .player_description()
            .and_then(|d| crate::panels::player_option_value(&d.module, 0x15))
            .unwrap_or(false);
        let g = &self.ui.gameplay;
        for (i, &r) in g.list_items(list).iter().enumerate() {
            let Some(&id) = self.effects_rows[win].get(i) else {
                break;
            };
            let remaining = rows
                .iter()
                .find(|row| row.spell_id == id)
                .and_then(|row| row.remaining);
            let text = match remaining {
                Some(s) if show_duration => launched::duration_text(s),
                _ => String::new(),
            };
            held::each(
                g,
                r,
                panels::effects::ROW_VALUE,
                Held::Text(Some(text)),
                &mut w,
            );
        }
        held::apply(&mut self.ui.gameplay, entry, w);
    }

    /// `gmEffectsUI::UpdateSelection` (§6.15): every row state 6 if it holds the selected
    /// spell else 1, then the info Text — NO SPELLS / the spell's name and description /
    /// SELECT A SPELL.
    pub fn effects_update_selection(&mut self, win: usize) {
        let (Some(entry), Some(root)) = (
            self.text_entry_prop(),
            self.ui.panel_tab(EFFECTS_WINDOWS[win].0),
        ) else {
            return;
        };
        let g = &self.ui.gameplay;
        let mut w = Vec::new();
        if let Some(list) = g.find_in_subtree(root, panels::effects::LIST) {
            for (i, &r) in g.list_items(list).iter().enumerate() {
                let selected = self.effects_selected[win].is_some()
                    && self.effects_rows[win].get(i).copied() == self.effects_selected[win];
                let st = if selected {
                    panels::effects::ROW_STATE_SELECTED
                } else {
                    panels::effects::ROW_STATE_NORMAL
                };
                held::each(g, r, panels::effects::ROW_ROOT, Held::State(st), &mut w);
            }
        }
        let strings = launched::Strings {
            tables: &self.ui.strings,
            fmt: &self.ui.number_format,
        };
        let no_vars = launched::no_vars;
        let info = if self.effects_rows[win].is_empty() {
            strings.ui("ID_Effects_Info_NoSpells", &no_vars)
        } else {
            match self.effects_selected[win]
                .filter(|id| self.effects_rows[win].contains(id))
                .and_then(|id| self.spell_table.spell(u32::from(id)))
            {
                Some(spell) => format!("{}\n\n{}", spell.name, spell.desc),
                None => strings.ui("ID_Effects_Info_SelectASpell", &no_vars),
            }
        };
        held::each(
            g,
            root,
            panels::effects::INFO_TEXT,
            Held::Text(Some(info)),
            &mut w,
        );
        held::apply(&mut self.ui.gameplay, entry, w);
    }
}

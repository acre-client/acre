//! The Character options page — `ui/panels.md` §6.10.2 (A·R259), item CO1 — and the ONE
//! option path every PlayerOption writer goes through (`PlayerModule::SetOption` →
//! `CPlayerModule::OnChanged`, §6.10.2 item 6).
//!
//! `classic_charactersettings` `0x21000028` (root `0x100001F9` = `gmCharacterSettingsUI`) is
//! the Options panel's SECOND tab (page `0x10000211`). `InitOptions` calls only four builders:
//! per section `AddHeader` (template 0, the Preference-table string), N × `AddToggleOption` +
//! `SetToggleLabel` (template 2, the checkbox `0x10000219` bound to one PlayerOption, its label
//! and tooltip `ID_PlayerOption_<X>` / `_Help`), `AddSeperator` (template 1) — six sections,
//! 50 rows (11.6096), one column: 6·22 + 6·8 + 50·20 = 1180 px of paper in a 560-px list.
//!
//! The page is a `PlayerOptionPage`, the same machinery as the Chat page
//! ([`crate::play::chatoptions`]): each row keeps `m_current` / `m_saved` / `m_default`; a
//! click applies AT ONCE; Apply saves (`SaveToServer(false)`) and re-snapshots; Reset and
//! Defaults write back through the same `SetOption`; showing the tab runs Apply's body, hiding
//! it Reset's.

use crate::panels as bind;
use crate::play::app::App;
use crate::play::chatoptions::{
    APPLY_BUTTON, CHECKBOX, DEFAULTS_BUTTON, GHOSTED_STATE, PREFERENCE_TABLE, RESET_BUTTON,
    T_HEADER, T_SEPARATOR,
};
use crate::play::hud::{UiEnv, SUB_OPT_SETTINGS};

/// The page's options ListBox (§6.10.2 item 2, 276×560).
pub const OPTIONS_LIST: u32 = 0x1000_01FA;
/// `entry_templates` index 2 — the toggle row `0x10000218` (272×20).
pub const T_TOGGLE: usize = 2;

/// The six section headers in page order — `ID_CharacterOption_<X>_Section` in the
/// Preference table `0x23000003` (§6.10.2 item 3a): list items 0 / 5 / 22 / 30 / 43 / 52,
/// top y 0 / 90 / 420 / 570 / 820 / 990 in the 1180-px paper.
pub const SECTIONS: [&str; 6] = [
    "ID_CharacterOption_UIBehavior_Section",
    "ID_CharacterOption_UIDisplay_Section",
    "ID_CharacterOption_Grouping_Section",
    "ID_CharacterOption_OtherPlayers_Section",
    "ID_CharacterOption_CharacterBehavior_Section",
    "ID_CharacterOption_Chat_Section",
];

/// §6.10.2 item 4, in page order: (section index, PlayerOption, the `ID_PlayerOption_<X>`
/// suffix — label `…<X>`, tooltip `…<X>_Help`).
pub const ROWS: [(usize, u32, &str); 50] = [
    (0, 0x07, "ViewCombatTarget"),
    (0, 0x22, "SalvageMultiple"),
    (0, 0x29, "MainPackPreferred"),
    (1, 0x0E, "VividTargetingIndicator"),
    (1, 0x08, "ShowTooltips"),
    (1, 0x14, "CoordinatesOnRadar"),
    (1, 0x13, "SideBySideVitals"),
    (1, 0x15, "SpellDuration"),
    (1, 0x04, "DisableMostWeatherEffects"),
    (1, 0x30, "DisableDistanceFog"),
    (1, 0x05, "PersistentAtDay"),
    (1, 0x16, "DisableHouseRestrictionEffects"),
    (1, 0x1A, "UseCraftSuccessDialog"),
    (1, 0x2D, "ConfirmVolatileRareUse"),
    (1, 0x21, "DisplayTimeStamps"),
    (1, 0x2C, "FilterLanguage"),
    (1, 0x2F, "ShowHelm"),
    (1, 0x32, "ShowCloak"),
    (2, 0x01, "IgnoreAllegianceRequests"),
    (2, 0x02, "IgnoreFellowshipRequests"),
    (2, 0x18, "DisplayAllegianceLogonNotifications"),
    (2, 0x0F, "FellowshipShareXP"),
    (2, 0x11, "FellowshipShareLoot"),
    (2, 0x12, "FellowshipAutoAcceptRequests"),
    (3, 0x10, "AcceptLootPermits"),
    (3, 0x09, "UseDeception"),
    (3, 0x06, "AllowGive"),
    (3, 0x03, "IgnoreTradeRequests"),
    (3, 0x17, "DragItemOnPlayerOpensSecureTrade"),
    (3, 0x1C, "DisplayDateOfBirth"),
    (3, 0x1D, "DisplayAge"),
    (3, 0x1E, "DisplayChessRank"),
    (3, 0x1F, "DisplayFishingSkill"),
    (3, 0x20, "DisplayNumberDeaths"),
    (3, 0x28, "DisplayNumberCharacterTitles"),
    (4, 0x0A, "ToggleRun"),
    (4, 0x0C, "AdvancedCombatUI"),
    (4, 0x0D, "AutoTarget"),
    (4, 0x00, "AutoRepeatAttack"),
    (4, 0x19, "UseChargeAttack"),
    (4, 0x2A, "LeadMissileTargets"),
    (4, 0x2B, "UseFastMissiles"),
    (5, 0x0B, "StayInChatMode"),
    (5, 0x1B, "HearAllegianceChat"),
    (5, 0x23, "HearGeneralChat"),
    (5, 0x24, "HearTradeChat"),
    (5, 0x25, "HearLFGChat"),
    (5, 0x26, "HearRoleplayChat"),
    (5, 0x2E, "HearSocietyChat"),
    (5, 0x34, "HearPKDeaths"),
];

/// `PlayerModule::GetDefaultOptionValue` (§6.10.2 item 5): a byte-indexed switch BOUNDED at
/// `0x2A` — these sixteen answer true, every other ordinal (every one above `0x2A` included)
/// false. So Defaults turns `0x2D`, `0x2F`, `0x32` and `0x34` OFF although a new module seeds
/// them ON; the bytes do that, and so does this.
pub const DEFAULT_TRUE: [u32; 16] = [
    0x00, 0x02, 0x06, 0x08, 0x0A, 0x0D, 0x0E, 0x0F, 0x14, 0x15, 0x19, 0x1B, 0x23, 0x24, 0x25, 0x2A,
];

pub fn default_option_value(option: u32) -> bool {
    option <= 0x2A && DEFAULT_TRUE.contains(&option)
}

/// One `UIOption_Checkbox` row.
#[derive(Debug, Clone, Copy)]
pub struct OptionRow {
    pub option: u32,
    /// The checkbox Button `0x10000219` in this row's clone.
    pub button: usize,
    pub current: bool,
    pub saved: bool,
    pub default: bool,
}

/// The page's runtime state.
#[derive(Debug, Default)]
pub struct CharacterOptionsPage {
    pub built: bool,
    pub shown: bool,
    pub rows: Vec<OptionRow>,
}

impl UiEnv {
    /// `gmCharacterSettingsUI::InitOptions`'s tree half (§6.10.2 item 3): the 62 rows cloned
    /// into list `0x100001FA` in page order, the headers' text, each checkbox's label and
    /// tooltip. Returns `(option, checkbox)` per toggle row.
    pub fn build_character_options_page(&mut self) -> Result<Vec<(u32, usize)>, String> {
        let Some(wp) = self.wprops else {
            return Err("no widget props".into());
        };
        let Some(page) = self.gameplay.get_element(SUB_OPT_SETTINGS) else {
            return Err(format!("page {SUB_OPT_SETTINGS:#010x} is not in the tree"));
        };
        let Some(list) = self.gameplay.find_in_subtree(page, OPTIONS_LIST) else {
            return Err(format!("list {OPTIONS_LIST:#010x} is not under the page"));
        };
        let mut order = Vec::new();
        for s in 0..SECTIONS.len() {
            order.push(T_HEADER);
            order.extend(ROWS.iter().filter(|r| r.0 == s).map(|_| T_TOGGLE));
            order.push(T_SEPARATOR);
        }
        let items = self
            .gameplay
            .listbox_set_items_from(&self.set, &wp, list, &order)
            .map_err(|e| format!("the list's rows could not be cloned: {e:?}"))?;
        let mut toggles = Vec::with_capacity(ROWS.len());
        let mut next = 0;
        for (s, key) in SECTIONS.iter().enumerate() {
            // `AddHeader` (§6.10.2 item 3a): template 0 appended, cast to Text, and
            // `StringInfo(id, 0x10000003)` set ONLY if the key resolves — the font, colour
            // and margins are the template's (`0x10000216` → `0x1000038C`).
            let text = self
                .strings
                .get_named(PREFERENCE_TABLE, key)
                .map(|e| e.render(|_| None));
            match text {
                Some(t) => self.set_entry_text(items[next], &t),
                None => println!("character options: no header {key}"),
            }
            next += 1;
            for &(_, option, name) in ROWS.iter().filter(|r| r.0 == s) {
                let row = items[next];
                next += 1;
                let Some(button) = self.gameplay.find_in_subtree(row, CHECKBOX) else {
                    return Err(format!(
                        "row {name}'s clone has no checkbox {CHECKBOX:#010x}"
                    ));
                };
                self.gameplay.elements[button].mouse_visible_req = true;
                // `SetToggleLabel(row, ID_PlayerOption_<X>, ID_PlayerOption_<X>_Help)`: the
                // label is the checkbox's own Text, the help its tooltip — both
                // `StringInfo(id, 0x10000003)` = the Preference table.
                let text = |key: String| {
                    self.strings
                        .get_named(PREFERENCE_TABLE, &key)
                        .map(|e| e.render(|_| None))
                };
                let label = text(format!("ID_PlayerOption_{name}"));
                let help = text(format!("ID_PlayerOption_{name}_Help"));
                match label {
                    Some(l) => self.set_entry_text(button, &l),
                    None => println!("character options: no label ID_PlayerOption_{name}"),
                }
                self.gameplay.elements[button].set_tooltip(help);
                toggles.push((option, button));
            }
            next += 1; // the separator
        }
        Ok(toggles)
    }
}

/// `DisableMostWeatherEffects` — the PlayerOption ordinal (`types/enums.md` §9.4;
/// `options_` bit `0x00010000`).
pub const DISABLE_MOST_WEATHER_EFFECTS: u32 = 0x04;

/// `CPlayerSystem::OnAction`'s option arms (`ui/panels.md` §6.10.3 item 3, A·R324, item OK1):
/// the action NAME (the InputActions table) → the PlayerOption ordinal its setter flips. Fifty
/// arms (11.6096); `PlayerOption_ShowCloak` `0x1000012F` has none. No row has a default
/// binding.
pub const OPTION_KEYS: [(&str, u32); 50] = [
    ("PlayerOption_AutoRepeatAttack", 0x00),
    ("PlayerOption_IgnoreAllegianceRequests", 0x01),
    ("PlayerOption_IgnoreFellowshipRequests", 0x02),
    ("PlayerOption_IgnoreTradeRequests", 0x03),
    ("PlayerOption_DisableDistanceFog", 0x30),
    ("PlayerOption_PersistentAtDay", 0x05),
    ("PlayerOption_AllowGive", 0x06),
    ("PlayerOption_ViewCombatTarget", 0x07),
    ("PlayerOption_ShowTooltips", 0x08),
    ("PlayerOption_UseDeception", 0x09),
    ("PlayerOption_ToggleRun", 0x0a),
    ("PlayerOption_StayInChatMode", 0x0b),
    ("PlayerOption_AdvancedCombatUI", 0x0c),
    ("PlayerOption_AutoTarget", 0x0d),
    ("PlayerOption_VividTargetingIndicator", 0x0e),
    ("PlayerOption_FellowshipShareXP", 0x0f),
    ("PlayerOption_AcceptLootPermits", 0x10),
    ("PlayerOption_FellowshipShareLoot", 0x11),
    ("PlayerOption_FellowshipAutoAcceptRequests", 0x12),
    ("PlayerOption_CoordinatesOnRadar", 0x14),
    ("PlayerOption_SideBySideVitals", 0x13),
    ("PlayerOption_SpellDuration", 0x15),
    ("PlayerOption_DisableHouseRestrictionEffects", 0x16),
    ("PlayerOption_DragItemOnPlayerOpensSecureTrade", 0x17),
    ("PlayerOption_DisplayAllegianceLogonNotifications", 0x18),
    ("PlayerOption_UseChargeAttack", 0x19),
    ("PlayerOption_LeadMissileTargets", 0x2a),
    ("PlayerOption_UseFastMissiles", 0x2b),
    ("PlayerOption_UseCraftSuccessDialog", 0x1a),
    ("PlayerOption_ConfirmVolatileRareUse", 0x2d),
    ("PlayerOption_HearAllegianceChat", 0x1b),
    ("PlayerOption_HearGeneralChat", 0x23),
    ("PlayerOption_HearTradeChat", 0x24),
    ("PlayerOption_HearLFGChat", 0x25),
    ("PlayerOption_HearRoleplayChat", 0x26),
    ("PlayerOption_HearSocietyChat", 0x2e),
    ("PlayerOption_DisplayDateOfBirth", 0x1c),
    ("PlayerOption_DisplayAge", 0x1d),
    ("PlayerOption_DisplayChessRank", 0x1e),
    ("PlayerOption_DisplayFishingSkill", 0x1f),
    ("PlayerOption_DisplayNumberDeaths", 0x20),
    ("PlayerOption_DisplayNumberCharacterTitles", 0x28),
    ("PlayerOption_DisplayTimeStamps", 0x21),
    ("PlayerOption_FilterLanguage", 0x2c),
    ("PlayerOption_SalvageMultiple", 0x22),
    ("PlayerOption_MainPackPreferred", 0x29),
    ("PlayerOption_ShowHelm", 0x2f),
    ("PlayerOption_DisableMostWeatherEffects", 0x04),
    ("PlayerOption_UseMouseTurning", 0x31),
    ("PlayerOption_HearPKDeaths", 0x34),
];

impl App {
    /// `SmartBox::EnableWeather(DisableMostWeatherEffects() ? 0 : 1)` (`render/sky.md`
    /// §3.10.1) — what both `CPlayerModule::OnInitialize` (the module arriving, at App
    /// build) and `OnChanged(4)` call: the option ON means `weather_enabled = 0`. From
    /// the next frame the draws skip every `properties & 4` object; the next sky tick's
    /// `CreateDeletePhysicsObjects` sees the flip and destroys (or re-makes) them (§3.13).
    pub fn enable_weather_from_option(&mut self) {
        let disable = self.player_option(DISABLE_MOST_WEATHER_EFFECTS);
        self.atmos
            .weather_enabled
            .enable_weather(if disable { 0 } else { 1 });
        self.log(&format!(
            "weather: DisableMostWeatherEffects {} -> EnableWeather({})",
            u32::from(disable),
            u32::from(!disable)
        ));
    }

    /// A `CharacterOptionCommands` key (`ui/panels.md` §6.10.3, A·R324, item OK1):
    /// `CPlayerSystem::OnAction`'s option arm — `Set<X>(!<X>())` on the player's module
    /// through the SAME setter the Options page uses ([`App::set_option`]: the notice, the
    /// local arm, `0x0005` or dirty), consumed, no chat line. Answers whether `name` has an
    /// arm; `PlayerOption_ShowCloak` has none (not consumed — it goes on as retail's
    /// default arm does).
    pub fn option_key(&mut self, name: &str) -> bool {
        let Some(&(_, ordinal)) = OPTION_KEYS.iter().find(|(n, _)| *n == name) else {
            return false;
        };
        let on = self.player_option(ordinal);
        self.set_option(ordinal, !on);
        true
    }

    /// `PlayerModule::SetOption(option, value)` → `CPlayerModule::OnChanged(option)` (§6.10.2
    /// item 6.2) — THE path every writer of a PlayerOption takes (the page's rows, the chat
    /// commands, the vitals action, the radar's LockUI). The bit is written only when it
    /// changes; then, in order: the player-option-changed notice (every consumer re-reads),
    /// the local side effects of `types/enums.md` §9.4.2, and `0x0005 {option, value}` at once
    /// for an `IsAutoSaveOption` ordinal, else the module dirtied for the bulk `0x01A1`.
    pub fn set_option(&mut self, option: u32, value: bool) {
        let Some(&(_, _, field, bit)) = ac_social::vocab::PLAYER_OPTIONS
            .iter()
            .find(|(o, ..)| *o == option)
        else {
            return;
        };
        let Some(desc) = self.session.player_description_mut() else {
            return;
        };
        let word = if field == 1 {
            &mut desc.module.options
        } else {
            &mut desc.module.options2
        };
        let before = *word;
        if value {
            *word |= bit;
        } else {
            *word &= !bit;
        }
        if *word == before {
            return;
        }
        self.recv_notice_player_option_changed(option);
        // §9.4.2's local side effects. `0x02` / `0x12` clear each other, each clearing its
        // own `SetOption` (so its own notice and `0x0005`). `0x04` is `OnChanged`'s
        // `EnableWeather` arm (`render/sky.md` §3.10.1); `0x07` is read by the combat
        // tick's edge; `0x30` fog is read every frame off the module.
        match option {
            0x02 if value => self.set_option(0x12, false),
            0x12 if value => self.set_option(0x02, false),
            DISABLE_MOST_WEATHER_EFFECTS => self.enable_weather_from_option(),
            0x05 => self.atmos.lscape_time.set_day(value),
            _ => {}
        }
        if ac_social::vocab::is_auto_save_option(option) {
            self.send_payload(&ac_social::vocab::set_player_option(option, value));
            self.log(&format!(
                "option {option:#04x} -> {} : 0x0005",
                u32::from(value)
            ));
        } else {
            self.mark_module_dirty();
            self.log(&format!(
                "option {option:#04x} -> {} : module dirty (rides 0x01A1)",
                u32::from(value)
            ));
        }
    }

    /// `CM_UI::SendNotice_PlayerOptionChanged(option)`'s receivers in ours: the chat's
    /// `EnableChatTalkFocuses`, `gmGamePlayUI`'s vitals swap (`0x13`, §6.1.3), the radar's
    /// lock (`0x33`), and every Character-page row bound to the option (`m_current =
    /// GetValue()`, the lamp; `m_saved` untouched — §6.10.2 item 7).
    fn recv_notice_player_option_changed(&mut self, option: u32) {
        // Item UIFRAME1: the notice the HUD's option readers (`sync_social`) run on.
        self.ui_notice();
        self.enable_chat_talk_focuses();
        match option {
            crate::play::vitals::SIDE_BY_SIDE_VITALS => self.vitals_show_one_float(),
            // The combat panel's three option boxes (`panels.md` §6.11, item CM2).
            0x00 | 0x07 | 0x0D => self.combat_option_boxes_refresh(),
            // The fellowship page's four rows (`panels.md` §6.5.3 item 5, item FW1) and the
            // allegiance page's Ignore box (§6.5, A·R480, item UIRES1).
            0x01 | 0x02 | 0x0F | 0x11 | 0x12 => self.option_rows_refresh(Some(option)),
            // `DoLockUI`: the option written, then `BroadcastGlobalMessage(0xD, 0)` — the
            // floaty windows answer (`framework.md` §4.1; item FT8).
            crate::play::hud::PLAYER_OPTION_LOCK_UI => self.broadcast_global(0xD, 0),
            // `ACCmdInterp::RecvNotice_PlayerOptionChanged(0x0A)` (§6.10.2 item 8, item OP5).
            crate::play::input::RUN_AS_DEFAULT => self.run_as_default_changed(),
            _ => {}
        }
        let value = self.player_option(option);
        let mut hit = false;
        for r in self
            .char_options
            .rows
            .iter_mut()
            .filter(|r| r.option == option)
        {
            r.current = value;
            hit = true;
        }
        if hit {
            self.char_options_refresh();
        }
    }

    /// `InitOptions` + `PostInit`'s NULL re-evaluation (§6.10.2 item 3): the rows cloned once,
    /// each bound, Apply / Reset ghosted.
    pub fn init_character_options_page(&mut self) {
        if self.char_options.built {
            return;
        }
        let toggles = match self.ui.build_character_options_page() {
            Ok(t) => t,
            Err(e) => {
                println!("character options page: {e}");
                return;
            }
        };
        self.char_options.rows = toggles
            .into_iter()
            .map(|(option, button)| OptionRow {
                option,
                button,
                current: false,
                saved: false,
                default: default_option_value(option),
            })
            .collect();
        self.char_options.built = true;
        let paper = self
            .ui
            .index_of(SUB_OPT_SETTINGS)
            .and_then(|p| self.ui.gameplay.find_in_subtree(p, OPTIONS_LIST))
            .map_or(0, |l| self.ui.gameplay.listbox_paper_height(l));
        // The six headers' list index and top y (§6.10.2 item 3a's worked table).
        let headers: Vec<(usize, i32)> = self
            .ui
            .index_of(SUB_OPT_SETTINGS)
            .and_then(|p| self.ui.gameplay.find_in_subtree(p, OPTIONS_LIST))
            .map(|l| self.ui.gameplay.list_items(l).to_vec())
            .map(|items| {
                let mut out = Vec::new();
                let mut i = 0;
                for s in 0..SECTIONS.len() {
                    out.push((i, self.ui.gameplay.elements[items[i]].rect.y));
                    i += 2 + ROWS.iter().filter(|r| r.0 == s).count();
                }
                out
            })
            .unwrap_or_default();
        println!(
            "character options page: {} rows in {} sections, paper {paper} px, headers (item, y) {headers:?}",
            self.char_options.rows.len(),
            SECTIONS.len()
        );
        self.char_options_load_values(true);
        self.char_options_refresh();
        self.char_options_on_option_changed();
    }

    /// `RecvNotice_ReloadOptions` on the page's rows (`panels.md` §6.5.3 item 6):
    /// `m_current = GetValue()` and the lamp; `m_saved` untouched. Nothing before the page
    /// is built.
    pub fn char_options_reload(&mut self) {
        if !self.char_options.built {
            return;
        }
        self.char_options_load_values(false);
        self.char_options_refresh();
    }

    /// `m_current = GetValue()` for every row, and `m_saved` too when `snapshot`.
    fn char_options_load_values(&mut self, snapshot: bool) {
        let module = self.session.player_description().map(|d| d.module.clone());
        for r in &mut self.char_options.rows {
            let v = module
                .as_ref()
                .and_then(|m| bind::player_option_value(m, r.option))
                .unwrap_or(false);
            r.current = v;
            if snapshot {
                r.saved = v;
            }
        }
    }

    /// `UIOption_Checkbox::Refresh`: the lamp = `m_current` (the Button's highlighted
    /// attribute → state 6 / 1).
    fn char_options_refresh(&mut self) {
        // The `highlighted` write itself (item TIP1), so any `UpdateState_` re-derives 6 / 1.
        for r in &self.char_options.rows {
            self.ui.gameplay.set_highlighted(r.button, r.current);
            // `OnSetAttribute` → `UpdateState_` even when the attribute already agrees: the
            // clone's creation state is not derived from it.
            self.ui.gameplay.update_state_(r.button);
        }
    }

    /// `PlayerOptionPage::OnOptionChanged` (`ui/chat.md` §5.5.2 item 1): Apply and Reset lit
    /// while any row's `m_current ≠ m_saved`, else ghosted `0xD`.
    fn char_options_on_option_changed(&mut self) {
        let any = self.char_options.rows.iter().any(|r| r.current != r.saved);
        let Some(page) = self.ui.index_of(SUB_OPT_SETTINGS) else {
            return;
        };
        for id in [APPLY_BUTTON, RESET_BUTTON] {
            if let Some(b) = self.ui.gameplay.find_in_subtree(page, id) {
                self.ui.gameplay.set_button_state(
                    b,
                    if any {
                        ac_ui::draw::BUTTON_NORMAL
                    } else {
                        GHOSTED_STATE
                    },
                );
            }
        }
    }

    /// A press on the page (`UIOption_Checkbox::ListenToElementMessage` message 1, and
    /// `gmCharacterSettingsUI::ListenToElementMessage`'s three buttons). Returns whether it
    /// was the page's.
    pub fn char_options_press(&mut self, element: usize) -> bool {
        if !self.char_options.built || !self.char_options.shown {
            return false;
        }
        if let Some(i) = self
            .char_options
            .rows
            .iter()
            .position(|r| r.button == element)
        {
            // The highlighted attribute flipped into `m_current`, then `Apply(true)`.
            let r = &mut self.char_options.rows[i];
            r.current = !r.current;
            let (option, value) = (r.option, r.current);
            self.set_option(option, value);
            self.char_options_refresh();
            self.char_options_on_option_changed();
            return true;
        }
        let Some(page) = self.ui.index_of(SUB_OPT_SETTINGS) else {
            return false;
        };
        let button = |app: &App, id: u32| app.ui.gameplay.find_in_subtree(page, id);
        if button(self, APPLY_BUTTON) == Some(element) {
            self.char_options_save_current_values();
            return true;
        }
        if button(self, RESET_BUTTON) == Some(element) {
            self.char_options_restore_saved_values();
            return true;
        }
        if button(self, DEFAULTS_BUTTON) == Some(element) {
            self.char_options_restore_default_values();
            return true;
        }
        false
    }

    /// `PlayerOptionPage::SaveCurrentValues` (Apply, and the show — §6.10.2 items 6.3 / 6.6):
    /// `SaveToServer(false)` — `0x01A1` iff the module is dirty — then every row `m_saved =
    /// m_current = GetValue()`, Apply / Reset ghosted.
    pub fn char_options_save_current_values(&mut self) {
        self.save_module(false);
        self.char_options_load_values(true);
        self.char_options_refresh();
        self.char_options_on_option_changed();
    }

    /// `RestoreSavedValues` (Reset, and the hide — items 6.4 / 6.6): each changed row
    /// `m_current = m_saved`, `Apply(false)` (the same `SetOption`: the notice, and `0x0005`
    /// again for an auto-save option), `Refresh`.
    pub fn char_options_restore_saved_values(&mut self) {
        let changed: Vec<(u32, bool)> = self
            .char_options
            .rows
            .iter()
            .filter(|r| r.current != r.saved)
            .map(|r| (r.option, r.saved))
            .collect();
        for (option, saved) in changed {
            for r in self
                .char_options
                .rows
                .iter_mut()
                .filter(|r| r.option == option)
            {
                r.current = saved;
            }
            self.set_option(option, saved);
        }
        self.char_options_refresh();
        self.char_options_on_option_changed();
    }

    /// `RestoreDefaultValues` (Defaults — item 6.5): every row `m_current = m_default`
    /// ([`default_option_value`]), `Apply(false)`, `Refresh`; Apply / Reset lit iff any
    /// default differs from the snapshot.
    pub fn char_options_restore_default_values(&mut self) {
        let rows: Vec<(u32, bool)> = self
            .char_options
            .rows
            .iter()
            .map(|r| (r.option, r.default))
            .collect();
        for (option, default) in rows {
            for r in self
                .char_options
                .rows
                .iter_mut()
                .filter(|r| r.option == option)
            {
                r.current = default;
            }
            self.set_option(option, default);
        }
        self.char_options_refresh();
        self.char_options_on_option_changed();
    }

    /// `PlayerOptionPage::OnVisibilityChanged`: shown → Apply's body; hidden → Reset's.
    /// Called every frame; acts on the edge.
    pub fn tick_char_options_visibility(&mut self) {
        let shown = self.ui.shown(SUB_OPT_SETTINGS);
        if shown == self.char_options.shown {
            return;
        }
        self.char_options.shown = shown;
        if !self.char_options.built {
            return;
        }
        if shown {
            self.char_options_save_current_values();
        } else {
            self.char_options_restore_saved_values();
        }
    }
}

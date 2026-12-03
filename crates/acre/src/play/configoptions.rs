//! The Options panel's **Config** tab — all six sections (item SN1 built the Sound section;
//! item OP1 the other five).
//!
//! `gmConfigUI::InitOptions` (`ui/widgets.md` §4.10.1, `[A4]`; §4.10.1.1's six headers) builds
//! the page into the Config list `0x10000200` from the shared row layout `0x2100002B`, in the
//! order [`PAGE`] states: Sound → Camera → Graphics → Rendering Quality → Input → UI, each a
//! header, its rows and a separator. Every row binds its `UserPreferences` key through the
//! UIPreferences table (§4.11.2: label `ID_<X>`, help `ID_<X>_Help`, table enum `0x10000003`
//! = the Preference table; each slider's `SetPreferenceRange`; each menu's choice tokens with
//! the store's choice values, ordinals when the store has none — §4.11.3); the Resolution
//! menu alone takes the store's LITERAL strings (`SetUserPreference`, §4.11.3).
//!
//! The page is a `PlayerOptionPage` like the Chat and Character pages: every option keeps
//! `m_current` / `m_saved` / `m_default` (§4.11.6); **an edit applies at once** — the row's
//! own `Apply(true)` writes the store and fires the key's change callback
//! ([`App::config_preference_changed`]) — Apply re-snapshots, Reset restores the changed
//! rows, Defaults restores `gmConfigUI::InitOptions`' `SetDefaultValue`s (§4.11.5); shown →
//! snapshot, hidden → Reset. The ini is written only at shutdown (`UserPreferences::Save`).

use ac_dat::uilayout::PropValue;
use ac_ui::tree::{ListBoxMessage, ListBoxPress};

use crate::play::app::App;
use crate::play::chatoptions::{
    APPLY_BUTTON, CHECKBOX, DEFAULTS_BUTTON, END_LABEL_LEFT, END_LABEL_RIGHT, GHOSTED_STATE,
    PREFERENCE_TABLE, RESET_BUTTON, SLIDER, SLIDER_LABEL, T_HEADER, T_SEPARATOR, T_SLIDER,
    T_SLIDER_ENDS,
};
use crate::play::hud::{UiEnv, SUB_OPT_CONFIG};
use crate::prefs::{Choices, Preferences, Value};

/// The Config list (`widgets.md` §4.10.1: 276×560, scrollbar `0x10000201`).
pub const CONFIG_LIST: u32 = 0x1000_0200;
/// The list's template indices (`0x2100002B`): 2 toggle, 4 menu, 5 toggle+slider.
pub const T_TOGGLE: usize = 2;
pub const T_MENU: usize = 4;
pub const T_TOGGLE_SLIDER: usize = 5;
/// Template 4's children: the label Text and the `UIOption_Menu`.
pub const MENU_LABEL: u32 = 0x1000_0223;
pub const MENU: u32 = 0x1000_0224;

/// The dialog string table: `StringInfo` table enum `0x10000004` → `0x23000004`
/// (`ui/widgets.md` §4.11.4.2).
const HIGH_RES_TABLE: u32 = 0x2300_0004;
/// `UIElement_Menu`'s properties (`widgets.md` §4.9: MASTER_PROPERTY ids 2, 6–0xA).
pub(crate) const MENU_LISTBOX: u32 = 0x2;
pub(crate) const MENU_POPUP: u32 = 0x6;
pub(crate) const MENU_POPUP_LAYOUT: u32 = 0x7;
pub(crate) const MENU_SELECTION_DISPLAY: u32 = 0x8;
pub(crate) const MENU_TEXT_ITEM: u32 = 0x9;
pub(crate) const MENU_TEXT_ITEM_LAYOUT: u32 = 0xA;
const LISTBOX_MAX_COLUMNS: u32 = 0x5F;
/// A ListBox row's selected state (the popup list's `item_selected_state` 6, §4.9).
const ROW_SELECTED: u32 = 6;

/// §4.10.1.1: the Sound section's `AddHeader` id — `compute_str_hash("ID_Sound_SoundSection")`.
pub const HEADER_SOUND: u32 = 0x09FB_638E;

/// A menu's entries (`widgets.md` §4.11.3).
#[derive(Debug, Clone, Copy)]
pub enum Entries {
    /// `SetUIPreference`: the item's choice TOKENS in the Preference table, paired with the
    /// store's choice values in order (ordinals when the store has none).
    Tokens(&'static [&'static str]),
    /// `SetUserPreference` — `Display.Resolution` alone: the store's literal `%ix%i` strings
    /// over `Device::InitializeDisplayPreferences`' mode list (§4.11.1).
    Resolution,
}

/// One `PlayerOptionPage::Add*` call of `gmConfigUI::InitOptions`, in page order.
#[derive(Debug, Clone, Copy)]
pub enum Row {
    /// `AddHeader(compute_str_hash(token))` — template 0.
    Header(&'static str),
    /// `AddSeperator` — template 1.
    Separator,
    /// `AddMenuOption` — template 4: key, label token, entries, `SetDefaultValue`.
    Menu(&'static str, &'static str, Entries, u32),
    /// `AddToggleOption` — template 2: key, label token, default.
    Toggle(&'static str, &'static str, bool),
    /// `AddToggleWithSliderOption` — template 5: the checkbox's key / label / default, the
    /// slider's key / help token / default / `SetPreferenceRange`.
    ToggleSlider(
        &'static str,
        &'static str,
        bool,
        &'static str,
        &'static str,
        f32,
        (f32, f32),
    ),
    /// `AddSliderOption` — template 3, or 6 with `SetSliderLabel`'s two end-label tokens:
    /// key, label token, default, range, end labels.
    Slider(
        &'static str,
        &'static str,
        f32,
        (f32, f32),
        Option<(&'static str, &'static str)>,
    ),
}

/// `ID_Graphics_Value_*` end labels. [DERIVED — `widgets.md` §4.10.1 states the six
/// `SetSliderLabel` pairs by their English only (*Soft*/*Hard* …); the Preference table
/// `0x23000003` holds each of the twelve strings exactly once, at
/// `compute_str_hash("ID_Graphics_Value_<English>")` (item OP1, measured on the DAT)]
const SOFT_HARD: (&str, &str) = ("ID_Graphics_Value_Soft", "ID_Graphics_Value_Hard");
const SLOW_FAST: (&str, &str) = ("ID_Graphics_Value_Slow", "ID_Graphics_Value_Fast");
const NARROW_WIDE: (&str, &str) = ("ID_Graphics_Value_Narrow", "ID_Graphics_Value_Wide");
const DARK_BRIGHT: (&str, &str) = ("ID_Graphics_Value_Dark", "ID_Graphics_Value_Bright");
const SPEED_DETAIL: (&str, &str) = ("ID_Graphics_Value_Speed", "ID_Graphics_Value_Detail");
const CLOSE_FAR: (&str, &str) = ("ID_Graphics_Value_Close", "ID_Graphics_Value_Far");

const QUALITY: &[&str] = &[
    "ID_Graphics_Value_VeryLow",
    "ID_Graphics_Value_Low",
    "ID_Graphics_Value_Medium",
    "ID_Graphics_Value_High",
    "ID_Graphics_Value_VeryHigh",
];

/// `gmConfigUI::InitOptions`, row for row (`widgets.md` §4.10.1 / §4.10.1.1; keys, tokens and
/// ranges §4.11.2; defaults §4.11.5 = `ui/prefs.md` §4) — 30 options, 6 headers, 6
/// separators: the 816-px paper of §4.10.1.1.
pub const PAGE: &[Row] = &[
    Row::Header("ID_Sound_SoundSection"),
    Row::Menu(
        "Sound.SoundFeatures",
        "ID_Sound_SoundFeatures",
        Entries::Tokens(&["ID_Sound_Stereo", "ID_Sound_Mono"]),
        0,
    ),
    Row::ToggleSlider(
        "Sound.SoundDisabled",
        "ID_Sound_DisableSound",
        true,
        "Sound.SoundVolume",
        "ID_Sound_EffectVolume",
        1.0,
        (0.0, 1.0),
    ),
    Row::ToggleSlider(
        "Sound.AmbientSoundDisabled",
        "ID_Sound_DisableAmbientSound",
        true,
        "Sound.AmbientSoundVolume",
        "ID_Sound_AmbientVolume",
        1.0,
        (0.0, 1.0),
    ),
    Row::ToggleSlider(
        "Sound.InterfaceSoundDisabled",
        "ID_Sound_DisableInterfaceSound",
        true,
        "Sound.InterfaceSoundVolume",
        "ID_Sound_InterfaceVolume",
        1.0,
        (0.0, 1.0),
    ),
    Row::Toggle(
        "Sound.PlaySoundOnlyWhenActive",
        "ID_Sound_NoFocusNoSound",
        true,
    ),
    Row::Separator,
    Row::Header("ID_Camera_CameraSection"),
    Row::Slider(
        "Camera.Stiffness",
        "ID_Camera_Stiffness",
        0.45,
        (0.285_714_3, 1.0),
        Some(SOFT_HARD),
    ),
    Row::Slider(
        "Camera.AdjustmentSpeed",
        "ID_Camera_AdjustmentSpeed",
        40.0,
        (5.0, 80.0),
        Some(SLOW_FAST),
    ),
    Row::Slider(
        "Render.FieldOfView",
        "ID_Graphics_FieldOfView",
        90.0,
        (10.0, 160.0),
        Some(NARROW_WIDE),
    ),
    Row::Toggle("Camera.AlignToSlope", "ID_Camera_AlignToSlope", true),
    Row::Separator,
    Row::Header("ID_Graphics_GraphicsSection"),
    Row::Menu(
        "Display.Resolution",
        "ID_Rendering_DisplayResolution",
        Entries::Resolution,
        0x0320_0258,
    ),
    Row::Toggle("Display.FullScreen", "ID_Rendering_FullScreen", true),
    Row::Toggle(
        "Display.SyncToRefresh",
        "ID_Rendering_SyncToDisplayRefresh",
        false,
    ),
    Row::Slider(
        "Render.ScreenBrightness",
        "ID_Graphics_ScreenBrightness",
        0.0,
        (-1.0, 1.0),
        Some(DARK_BRIGHT),
    ),
    Row::Toggle(
        "Render.AutomaticDegrades",
        "ID_Graphics_AdaptiveDegrade",
        false,
    ),
    Row::Slider(
        "Render.GraphicsPerformance",
        "ID_Graphics_AdaptiveDegradeBias",
        0.0,
        (-1.0, 1.0),
        Some(SPEED_DETAIL),
    ),
    Row::Slider(
        "Render.DegradeDistance",
        "ID_Graphics_DegradeDistance",
        50.0,
        (0.0, 100.0),
        Some(CLOSE_FAR),
    ),
    Row::Separator,
    Row::Header("ID_Graphics_TextureSection"),
    Row::Menu(
        "Render.LandscapeTextureDetail",
        "ID_Graphics_LandscapeTextureDetail",
        Entries::Tokens(QUALITY),
        2,
    ),
    Row::Menu(
        "Render.EnvironmentTextureDetail",
        "ID_Graphics_EnvironmentTextureDetail",
        Entries::Tokens(QUALITY),
        1,
    ),
    Row::Menu(
        "Render.TextureFiltering",
        "ID_Graphics_TextureFiltering",
        Entries::Tokens(&[
            "ID_Graphics_TextureFiltering_Bilinear",
            "ID_Graphics_TextureFiltering_Trilinear",
            "ID_Graphics_TextureFiltering_Sharp",
            "ID_Graphics_TextureFiltering_Anisotropic",
        ]),
        1,
    ),
    Row::Menu(
        "Render.LandscapeDrawDistance",
        "ID_Graphics_LandscapeDrawDistance",
        Entries::Tokens(&[
            "ID_Graphics_Value_VeryLow",
            "ID_Graphics_Value_Low",
            "ID_Graphics_Value_Medium",
            "ID_Graphics_Value_High",
            "ID_Graphics_Value_VeryHigh",
            "ID_Graphics_Value_Extreme",
        ]),
        8,
    ),
    Row::Toggle(
        "Render.BuildingDetailTextures",
        "ID_Graphics_BuildingDetailTextures",
        true,
    ),
    Row::Toggle("Render.MultiPassAlpha", "ID_Graphics_MultiPassAlpha", false),
    Row::Separator,
    Row::Header("ID_Input_InputSection"),
    Row::Slider(
        "Input.MouseLookSensitivity",
        "ID_Input_MouseLookSensitivity",
        0.55,
        (0.01, 1.0),
        None,
    ),
    Row::Toggle(
        "Input.InvertMouseLookYAxis",
        "ID_Input_InvertMouseLookYAxis",
        false,
    ),
    Row::Toggle("Input.UseMouseTurning", "ID_Input_UseMouseTurning", false),
    Row::Separator,
    Row::Header("ID_UI_UISection"),
    Row::Menu(
        "UI.ChatFontFace",
        "ID_UI_ChatFontFace",
        Entries::Tokens(&[
            "ID_UI_Value_Arial",
            "ID_UI_Value_CourierNew",
            "ID_UI_Value_PalatinoLinotype",
            "ID_UI_Value_Tahoma",
            "ID_UI_Value_TimesNewRoman",
        ]),
        2,
    ),
    Row::Menu(
        "UI.ChatFontSize",
        "ID_UI_ChatFontSize",
        Entries::Tokens(&[
            "ID_UI_Value_Tiny",
            "ID_UI_Value_Small",
            "ID_UI_Value_Medium",
            "ID_UI_Value_Large",
            "ID_UI_Value_XLarge",
        ]),
        1,
    ),
    Row::Separator,
];

/// One `UIOption`'s three values (§4.11.6).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Tri<T: Copy + PartialEq> {
    pub current: T,
    pub saved: T,
    pub default: T,
}

impl<T: Copy + PartialEq> Tri<T> {
    fn new(v: T, default: T) -> Self {
        Tri {
            current: v,
            saved: v,
            default,
        }
    }
    fn changed(&self) -> bool {
        self.saved != self.current
    }
}

#[derive(Debug, Clone)]
pub struct ToggleOpt {
    pub key: &'static str,
    pub button: usize,
    pub v: Tri<bool>,
}

#[derive(Debug, Clone)]
pub struct SliderOpt {
    pub key: &'static str,
    pub slider: usize,
    /// `m_lowerValue` / `m_upperValue` (`InqPreferenceRange`, §4.11.3).
    pub range: (f32, f32),
    pub v: Tri<f32>,
}

/// One `UIOption_Menu` and its popup (`widgets.md` §4.9).
#[derive(Debug, Clone)]
pub struct MenuOpt {
    pub key: &'static str,
    pub menu: usize,
    pub v: Tri<u32>,
    pub labels: Vec<String>,
    pub values: Vec<u32>,
    pub popup: Option<usize>,
    pub list: Option<usize>,
    pub rows: Vec<usize>,
    pub open: bool,
}

/// The page's runtime state.
#[derive(Debug, Default)]
pub struct ConfigOptionsPage {
    pub built: bool,
    /// Item LNXRES2 (off Windows): the Resolution menu's entries were rebuilt from the
    /// window's monitor once it had one. Never set on Windows.
    pub resolution_rebuilt: bool,
    pub shown: bool,
    pub toggles: Vec<ToggleOpt>,
    pub sliders: Vec<SliderOpt>,
    pub menus: Vec<MenuOpt>,
}

/// One built menu: its key, element, entries and `SetDefaultValue`.
#[derive(Debug)]
pub struct TreeMenu {
    pub key: &'static str,
    pub menu: usize,
    pub labels: Vec<String>,
    pub values: Vec<u32>,
    pub default: u32,
}

/// What the tree build hands the App: each bound widget with its row.
#[derive(Debug, Default)]
pub struct ConfigTree {
    pub toggles: Vec<(&'static str, usize, bool)>,
    pub sliders: Vec<(&'static str, usize, f32, (f32, f32))>,
    pub menus: Vec<TreeMenu>,
    /// Each header's drawn text, in page order (`None` when the table lacks the id).
    pub headers: Vec<Option<String>>,
}

/// `Device::InitializeDisplayPreferences`' resolution list (`widgets.md` §4.11.1 and its
/// A·R306 CONTRADICTION note): the modes with width ≥ 800 AND height ≥ 600 AND ≥ 32 bpp,
/// **plus 1024×768 always** (the walk's `m_num + 1`-th pass), deduplicated on (w, h), sorted
/// ascending by PIXEL COUNT `w·h`, each `"%ix%i"` with the value `(w << 16) | h`; built once
/// at start-up.
pub fn resolution_entries(modes: &[(u32, u32, u32)]) -> Vec<(String, u32)> {
    let mut v: Vec<u32> = modes
        .iter()
        .filter(|&&(w, h, bpp)| w >= 800 && h >= 600 && bpp >= 32)
        .map(|&(w, h, _)| (w << 16) | (h & 0xFFFF))
        .chain(std::iter::once((1024 << 16) | 768))
        .collect();
    v.sort_unstable();
    v.dedup();
    v.sort_by_key(|x| (x >> 16) * (x & 0xFFFF));
    v.into_iter()
        .map(|x| (format!("{}x{}", x >> 16, x & 0xFFFF), x))
        .collect()
}

/// `UserPreferences::InqChoiceValues(key)` — the registered values, in order; `None` for a
/// key with no choice array (the ordinals then, §4.11.3).
fn choice_values(key: &str) -> Option<Vec<u32>> {
    match Preferences::key(key)?.choices {
        Choices::Named(rows) if !rows.is_empty() => Some(rows.iter().map(|(v, _)| *v).collect()),
        _ => None,
    }
}

impl UiEnv {
    fn preference_string(&self, key: &str) -> Option<String> {
        self.strings
            .get_named(PREFERENCE_TABLE, key)
            .map(|e| e.render(|_| None))
    }

    /// `gmConfigUI::InitOptions`, the tree half: every row of [`PAGE`] cloned into the
    /// Config list in page order, each header's string, each row's label (`SetLabel` into
    /// the row's label Text, or the checkbox's own Text) and tooltip (`SetTooltip`,
    /// `ID_<X>_Help`), each labelled slider's two end labels (`SetSliderLabel`), each menu's
    /// entries. `modes` is the display's mode list for the Resolution menu.
    pub fn build_config_page(&mut self, modes: &[(u32, u32, u32)]) -> Result<ConfigTree, String> {
        let Some(wp) = self.wprops else {
            return Err("no widget props".into());
        };
        let Some(page) = self.gameplay.get_element(SUB_OPT_CONFIG) else {
            return Err(format!("page {SUB_OPT_CONFIG:#010x} is not in the tree"));
        };
        let Some(list) = self.gameplay.find_in_subtree(page, CONFIG_LIST) else {
            return Err(format!("list {CONFIG_LIST:#010x} is not under the page"));
        };
        let order: Vec<usize> = PAGE
            .iter()
            .map(|r| match r {
                Row::Header(_) => T_HEADER,
                Row::Separator => T_SEPARATOR,
                Row::Menu(..) => T_MENU,
                Row::Toggle(..) => T_TOGGLE,
                Row::ToggleSlider(..) => T_TOGGLE_SLIDER,
                Row::Slider(.., None) => T_SLIDER,
                Row::Slider(.., Some(_)) => T_SLIDER_ENDS,
            })
            .collect();
        let rows = self
            .gameplay
            .listbox_set_items_from(&self.set, &wp, list, &order)
            .map_err(|e| format!("the list's rows could not be cloned: {e:?}"))?;
        let mut tree = ConfigTree::default();
        let tooltip = |env: &mut UiEnv, el: usize, key: &str| {
            let help = env.preference_string(&format!("{key}_Help"));
            env.gameplay.elements[el].set_tooltip(help);
        };
        let find = |env: &UiEnv, row: usize, id: u32, what: &str| {
            env.gameplay
                .find_in_subtree(row, id)
                .ok_or_else(|| format!("{what}'s row has no {id:#010x}"))
        };
        for (&r, spec) in rows.iter().zip(PAGE) {
            match *spec {
                Row::Header(token) => {
                    // `AddHeader` (§4.10.1.1): the cloned item IS the Text; its string only
                    // if valid.
                    let t = self.preference_string(token);
                    if let Some(t) = &t {
                        self.set_entry_text(r, t);
                    }
                    tree.headers.push(t);
                }
                Row::Separator => {}
                Row::Menu(key, label, entries, default) => {
                    if let Some(l) = self.gameplay.find_in_subtree(r, MENU_LABEL) {
                        if let Some(t) = self.preference_string(label) {
                            self.set_entry_text(l, &t);
                        }
                    }
                    let menu = find(self, r, MENU, key)?;
                    self.gameplay.elements[menu].mouse_visible_req = true;
                    tooltip(self, menu, label);
                    let (labels, values) = match entries {
                        Entries::Tokens(tokens) => {
                            let values = choice_values(key)
                                .filter(|v| v.len() == tokens.len())
                                .unwrap_or_else(|| (0..tokens.len() as u32).collect());
                            let labels = tokens
                                .iter()
                                .map(|t| self.preference_string(t).unwrap_or_else(|| t.to_string()))
                                .collect();
                            (labels, values)
                        }
                        Entries::Resolution => resolution_entries(modes).into_iter().unzip(),
                    };
                    tree.menus.push(TreeMenu {
                        key,
                        menu,
                        labels,
                        values,
                        default,
                    });
                }
                Row::Toggle(key, label, default) => {
                    let button = find(self, r, CHECKBOX, key)?;
                    self.gameplay.elements[button].mouse_visible_req = true;
                    if let Some(t) = self.preference_string(label) {
                        self.set_entry_text(button, &t);
                    }
                    tooltip(self, button, label);
                    tree.toggles.push((key, button, default));
                }
                Row::ToggleSlider(bkey, blabel, bdefault, skey, slabel, sdefault, range) => {
                    // The checkbox's own label (the row has no slider label), each child its
                    // pref's help (`UIOption_CheckboxSlider` passes its two names, §4.11.3).
                    let button = find(self, r, CHECKBOX, bkey)?;
                    let slider = find(self, r, SLIDER, skey)?;
                    self.gameplay.elements[button].mouse_visible_req = true;
                    if let Some(t) = self.preference_string(blabel) {
                        self.set_entry_text(button, &t);
                    }
                    tooltip(self, button, blabel);
                    tooltip(self, slider, slabel);
                    tree.toggles.push((bkey, button, bdefault));
                    tree.sliders.push((skey, slider, sdefault, range));
                }
                Row::Slider(key, label, default, range, ends) => {
                    let slider = find(self, r, SLIDER, key)?;
                    // `UIOption_Slider::SetLabel` into 0x1000021B.
                    if let Some(l) = self.gameplay.find_in_subtree(r, SLIDER_LABEL) {
                        if let Some(t) = self.preference_string(label) {
                            self.set_entry_text(l, &t);
                        }
                    }
                    tooltip(self, slider, label);
                    // `SetSliderLabel(slider, lo, hi)` into 0x1000021E / 0x1000021F.
                    if let Some((lo, hi)) = ends {
                        for (id, token) in [(END_LABEL_LEFT, lo), (END_LABEL_RIGHT, hi)] {
                            if let (Some(el), Some(t)) = (
                                self.gameplay.find_in_subtree(r, id),
                                self.preference_string(token),
                            ) {
                                self.set_entry_text(el, &t);
                            }
                        }
                    }
                    tree.sliders.push((key, slider, default, range));
                }
            }
        }
        Ok(tree)
    }
}

impl App {
    /// `InitOptions` + `PostInit` for the whole page.
    pub fn init_config_options_page(&mut self) {
        if self.config_options.built {
            return;
        }
        // Item LNXRES1: the window's monitor is the mode source off Windows; Windows ignores it.
        let modes = crate::play::win32::display_modes(self.gfx.as_ref().map(|g| g.window.as_ref()));
        let tree = match self.ui.build_config_page(&modes) {
            Ok(t) => t,
            Err(e) => {
                self.log(&format!("config options page: {e}"));
                return;
            }
        };
        self.log(&format!(
            "Config tab: headers {:?}; {} toggles, {} sliders, {} menus ({} resolutions)",
            tree.headers,
            tree.toggles.len(),
            tree.sliders.len(),
            tree.menus.len(),
            tree.menus
                .iter()
                .find(|m| m.key == "Display.Resolution")
                .map_or(0, |m| m.values.len()),
        ));
        self.config_options.toggles = tree
            .toggles
            .into_iter()
            .map(|(key, button, default)| ToggleOpt {
                key,
                button,
                v: Tri::new(false, default),
            })
            .collect();
        self.config_options.sliders = tree
            .sliders
            .into_iter()
            .map(|(key, slider, default, range)| SliderOpt {
                key,
                slider,
                range,
                v: Tri::new(0.0, default),
            })
            .collect();
        self.config_options.menus = tree
            .menus
            .into_iter()
            .map(|t| MenuOpt {
                key: t.key,
                menu: t.menu,
                v: Tri::new(t.default, t.default),
                labels: t.labels,
                values: t.values,
                popup: None,
                list: None,
                rows: Vec::new(),
                open: false,
            })
            .collect();
        for i in 0..self.config_options.menus.len() {
            self.config_menu_set_entries(i);
        }
        self.config_options.built = true;
        self.config_options_load_values(true);
        self.config_options_refresh();
        self.config_options_on_option_changed();
    }

    /// **Item LNXRES2 — the Resolution list off Windows, rebuilt once the window has a
    /// monitor** (`client/docs/LINUX-NOTES.md` round 2 finding 2). The page is built inside
    /// `build_app` with no window (`display_modes(None)` answers empty, so the list is the
    /// always-added 1024×768 alone), and `adopt_gfx` comes after; winit's `primary_monitor()`
    /// is always `None` on Wayland and `current_monitor()` is `None` until the window is
    /// mapped. So at the first point the window has a monitor (`adopt_gfx` when
    /// `current_monitor()` answers, else the first `Resized`) the `Display.Resolution` menu's
    /// values and labels are rebuilt from `display_modes(Some(window))` through the same
    /// `resolution_entries` / `config_menu_set_entries` path — the old popup destroyed first
    /// (item UH1), the plate re-selected by `m_current`. Once. Windows: the page is built
    /// exactly as before and this body never runs. [DERIVED — platform: §4.11.1's list is
    /// built once at start-up from a D3D adapter that needs no window.]
    #[cfg(not(windows))]
    pub fn rebuild_resolution_list_once(&mut self) {
        if self.config_options.resolution_rebuilt || !self.config_options.built {
            return;
        }
        let Some(window) = self.gfx.as_ref().map(|g| g.window.clone()) else {
            return;
        };
        let modes = crate::play::win32::display_modes(Some(&window));
        if modes.is_empty() {
            // No monitor yet: the next `Resized` tries again.
            return;
        }
        let Some(i) = self
            .config_options
            .menus
            .iter()
            .position(|m| m.key == "Display.Resolution")
        else {
            return;
        };
        let (labels, values): (Vec<String>, Vec<u32>) =
            resolution_entries(&modes).into_iter().unzip();
        self.log(&format!(
            "Config tab: Resolution list rebuilt from the window's monitor — {} resolutions \
             (LNXRES2)",
            values.len()
        ));
        self.config_menu_close(i);
        if let Some(popup) = self.config_options.menus[i].popup.take() {
            self.ui.gameplay.destroy_subtree(popup);
        }
        let m = &mut self.config_options.menus[i];
        m.list = None;
        m.rows = Vec::new();
        m.labels = labels;
        m.values = values;
        self.config_options.resolution_rebuilt = true;
        self.config_menu_set_entries(i);
        self.config_menu_refresh(i);
    }

    /// Windows builds the list once at start-up (§4.11.1); nothing to rebuild (item LNXRES2
    /// is off Windows only).
    #[cfg(windows)]
    pub fn rebuild_resolution_list_once(&mut self) {}

    /// `m_current = GetValue()` — the store's value — for every row, and `m_saved` too
    /// when `snapshot`.
    fn config_options_load_values(&mut self, snapshot: bool) {
        let p = &self.args.preferences;
        for o in &mut self.config_options.toggles {
            let v = p.bool(o.key).unwrap_or(o.v.default);
            o.v.current = v;
            if snapshot {
                o.v.saved = v;
            }
        }
        for o in &mut self.config_options.sliders {
            let v = p.f32(o.key).unwrap_or(o.v.default);
            o.v.current = v;
            if snapshot {
                o.v.saved = v;
            }
        }
        for m in &mut self.config_options.menus {
            let v = p.u32(m.key).unwrap_or(m.v.default);
            m.v.current = v;
            if snapshot {
                m.v.saved = v;
            }
        }
    }

    /// Every row's `Refresh` (§4.11.6 slot `+0x2B8`): the lamp from `m_current`, the slider's
    /// `position = (clamp(current) − lower) / (upper − lower)` (§4.10), each menu's selected
    /// row.
    fn config_options_refresh(&mut self) {
        // The `highlighted` write itself (item TIP1), so any `UpdateState_` re-derives 6 / 1.
        for o in &self.config_options.toggles {
            self.ui.gameplay.set_highlighted(o.button, o.v.current);
            // `OnSetAttribute` → `UpdateState_` even when the attribute already agrees: the
            // clone's creation state is not derived from it.
            self.ui.gameplay.update_state_(o.button);
        }
        if let Some(wp) = self.ui.wprops {
            for o in &self.config_options.sliders {
                let (lo, hi) = o.range;
                let v = o.v.current.clamp(lo, hi);
                let p = if hi > lo { (v - lo) / (hi - lo) } else { 0.0 };
                ac_ui::input::scroll_commit(&mut self.ui.gameplay, o.slider, &wp.scroll, p);
            }
        }
        for i in 0..self.config_options.menus.len() {
            self.config_menu_refresh(i);
        }
    }

    /// `PlayerOptionPage::OnOptionChanged`: Apply / Reset lit while any row differs from its
    /// snapshot, else ghosted `0xD`.
    pub(crate) fn config_options_on_option_changed(&mut self) {
        let c = &self.config_options;
        let any = c.toggles.iter().any(|o| o.v.changed())
            || c.sliders.iter().any(|o| o.v.changed())
            || c.menus.iter().any(|m| m.v.changed());
        let Some(page) = self.ui.index_of(SUB_OPT_CONFIG) else {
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

    /// `UIOption_*::Apply` (§4.11.4): `ModifyPreference(name, current)` → `SetValue` — the
    /// store written, then the key's change callback (`ui/prefs.md` §3).
    pub(crate) fn config_apply(&mut self, key: &str, value: Value) {
        self.args.preferences.set(key, value.clone());
        self.log(&format!("Config: {key} := {value:?}"));
        self.config_preference_changed(key);
    }

    /// `UIOption_Menu::Apply` (`ui/widgets.md` §4.11.4.2): `ModifyPreference(name, m_current)`,
    /// then `SendNotice_UserPreferenceChanged_Menu(name, m_saved, m_current)` —
    /// `gmConfigUI::RecvNotice_UserPreferenceChanged_Menu`: for the two texture-detail keys,
    /// when the SAVED or the new value is 0 (VeryHigh), the high-res notice. No latch.
    fn config_apply_menu(&mut self, key: &'static str, saved: u32, value: u32) {
        self.config_apply(key, Value::U32(value));
        let texture = matches!(
            key,
            "Render.LandscapeTextureDetail" | "Render.EnvironmentTextureDetail"
        );
        if texture && (saved == 0 || value == 0) {
            self.high_res_change_notice();
        }
    }

    /// §4.11.4.2's request: `0x8E` = 3 (MessageDialog), `0xC3` = 1 (non-queued — it opens at
    /// once, beside any other dialog), `0xC5` = `ID_Option_HighResChange` in the dialog table
    /// (`0x10000004` → `0x23000004`); no modal, no duration, no topmost; no callback, the
    /// context discarded — OK only closes it.
    fn high_res_change_notice(&mut self) {
        let text = self
            .ui
            .strings
            .get_named(HIGH_RES_TABLE, "ID_Option_HighResChange")
            .map(|e| e.render(|_| None))
            .unwrap_or_else(|| "ID_Option_HighResChange".to_string());
        let req = ac_ui::dialog::DialogRequest::message(text).queued_on(ac_ui::dialog::NON_QUEUED);
        match self.make_dialog(req) {
            Ok(ctx) => self.ui.fit_dialog(&mut self.dialogs, ctx),
            Err(e) => self.log(&format!("ID_Option_HighResChange dialog: {e:?}")),
        }
    }

    /// `GRPTypedVariableObject::SetVariable`'s callback half (`ui/widgets.md` §4.11.1,
    /// `ui/prefs.md` §3) for a key the Config page writes — what reaches the engine NOW:
    /// - `Sound.*`: the backing globals the next play reads (item SN1);
    /// - `Camera.Stiffness`: `CameraManager::OnStiffnessChanged` → `CameraSet::SetStiffness`
    ///   (`render/camera.md` §3.9); `Camera.AdjustmentSpeed` / `Camera.AlignToSlope`: the
    ///   manager's own fields, read at every step (§3.9, no callback);
    /// - `UI.ChatFontFace` / `.ChatFontSize`: `gmClient::GRPCallback_OnFontPreferenceChanged`
    ///   → `SendNotice_FontSettingsChanged` → every chat window's log re-fonted and re-flowed
    ///   (`ui/chat.md` §4.2).
    ///
    /// - `Input.MouseLookSensitivity` / `.MouseLookSmoothingAmount` /
    ///   `.InvertMouseLookYAxis` / `.UseMouseTurning`: `CInputManager`'s members, read by
    ///   their consumers at every use (`render/camera.md` §3.10.1, no callback; item OP2).
    ///
    /// Every other key is stored only: `Render.*` / `Display.*` reach the renderer through
    /// `Render::UpdateFromPreferences`' per-frame diff (`render/pipeline.md` §3.10.5.1,
    /// item OP3 — [`crate::play::renderprefs`]), never from here.
    pub fn config_preference_changed(&mut self, key: &str) {
        let p = &self.args.preferences;
        match key {
            k if k.starts_with("Sound.") => self.sound_prefs_changed(),
            "Camera.Stiffness" => {
                if let Some(v) = p.f32(key) {
                    self.cam_set.set_stiffness(v);
                }
            }
            "Camera.AdjustmentSpeed" => {
                if let Some(v) = p.f32(key) {
                    self.cam_set.adjustment_speed = v;
                }
            }
            "Camera.AlignToSlope" => {
                if let Some(v) = p.bool(key) {
                    self.cam_set.align_to_slope = v;
                }
            }
            k if k.starts_with("Input.") => self.input_prefs_install(),
            "UI.ChatFontFace" | "UI.ChatFontSize" => {
                let face = p.u32("UI.ChatFontFace").unwrap_or(2);
                let size = p.u32("UI.ChatFontSize").unwrap_or(1);
                if self.ui.chat_font_settings_changed(face, size).is_some() {
                    // `ChangeExistingTextToNewFont` re-flows every glyph, so each log's
                    // paper is measured again (`widgets.md` §4.5.5 item 4).
                    self.chat_paper_keys.clear();
                    for i in 0..self.chat_panes.len() {
                        self.chat_log_write(i);
                    }
                }
            }
            _ => {}
        }
    }

    /// `CameraManager::SetCameraSet` at the camera set's creation (`render/camera.md` §3.9,
    /// A·R307): the stored `Camera.Stiffness` pushed through `SetStiffness` (0.45 survives
    /// only when the stored value is outside `[0, 1]`); the other two fields ARE their
    /// preferences.
    pub fn camera_prefs_install(&mut self) {
        let p = &self.args.preferences;
        if let Some(v) = p.f32("Camera.Stiffness") {
            self.cam_set.set_stiffness(v);
        }
        if let Some(v) = p.f32("Camera.AdjustmentSpeed") {
            self.cam_set.adjustment_speed = v;
        }
        if let Some(v) = p.bool("Camera.AlignToSlope") {
            self.cam_set.align_to_slope = v;
        }
        self.input_prefs_install();
    }

    /// The four `Input.*` mouse-look keys (`render/camera.md` §3.10.1, `ui/prefs.md` §3.4):
    /// `CInputManager`'s members, which the camera set carries as its fields — written here
    /// at install and on every write of a key, so each consumer reads the live value.
    pub fn input_prefs_install(&mut self) {
        let p = &self.args.preferences;
        if let Some(v) = p.f32("Input.MouseLookSensitivity") {
            self.cam_set.mouse_look_sensitivity = v;
        }
        if let Some(v) = p.f32("Input.MouseLookSmoothingAmount") {
            self.cam_set.mouse_look_smoothing = v;
        }
        if let Some(v) = p.bool("Input.InvertMouseLookYAxis") {
            self.cam_set.invert_mouse_look = v;
        }
        if let Some(v) = p.bool("Input.UseMouseTurning") {
            self.cam_set.use_mouse_turning = v;
        }
    }

    /// A press on the page: a checkbox flips and applies; a menu opens / closes; Apply /
    /// Reset / Defaults. Returns whether it was the page's.
    pub fn config_options_press(&mut self, element: usize) -> bool {
        if !self.config_options.built || !self.config_options.shown {
            return false;
        }
        if let Some(i) = self
            .config_options
            .toggles
            .iter()
            .position(|o| o.button == element)
        {
            let o = &mut self.config_options.toggles[i];
            o.v.current = !o.v.current;
            let (key, v) = (o.key, o.v.current);
            self.config_apply(key, Value::Bool(v));
            self.config_options_refresh();
            self.config_options_on_option_changed();
            return true;
        }
        let hit_menu = self
            .config_options
            .menus
            .iter()
            .position(|m| element == m.menu || self.ui.gameplay.is_descendant(element, m.menu));
        if let Some(i) = hit_menu {
            // The menu's own message 1 (§4.9.1): `Close` if open else `Open`.
            if self.config_options.menus[i].open {
                self.config_menu_close(i);
            } else {
                self.config_menu_open(i);
            }
            return true;
        }
        let Some(page) = self.ui.index_of(SUB_OPT_CONFIG) else {
            return false;
        };
        let button = |app: &App, id: u32| app.ui.gameplay.find_in_subtree(page, id);
        if button(self, APPLY_BUTTON) == Some(element) {
            self.config_options_save_current_values();
            return true;
        }
        if button(self, RESET_BUTTON) == Some(element) {
            self.config_options_restore_saved_values();
            return true;
        }
        if button(self, DEFAULTS_BUTTON) == Some(element) {
            self.config_options_restore_default_values();
            return true;
        }
        false
    }

    /// A slider's commit (message 0xA, §4.10): `ListenToElementMessage` reads the bar's
    /// `position` 0x86 back and sets `current = lower + (upper − lower) · p`, then the row's
    /// `Apply(true)`. Returns whether the bar was the page's.
    pub fn config_options_slider(&mut self, element: usize, per_mille: u32) -> bool {
        if !self.config_options.built {
            return false;
        }
        let Some(i) = self
            .config_options
            .sliders
            .iter()
            .position(|o| o.slider == element)
        else {
            return false;
        };
        let p = self
            .ui
            .wprops
            .and_then(|wp| wp.scroll.position)
            .and_then(
                |n| match self.ui.gameplay.elements[element].inq_property(n) {
                    Some(PropValue::Float(bits)) => Some(f32::from_bits(*bits)),
                    _ => None,
                },
            )
            .unwrap_or(per_mille as f32 / 1000.0)
            .clamp(0.0, 1.0);
        let o = &mut self.config_options.sliders[i];
        let (lo, hi) = o.range;
        o.v.current = lo + (hi - lo) * p;
        let (key, v) = (o.key, o.v.current);
        self.config_apply(key, Value::F32(v));
        self.config_options_on_option_changed();
        true
    }

    /// `SaveCurrentValues` (Apply, and the show): `SaveToServer(false)` (the shared
    /// `PlayerOptionPage` body — `0x01A1` iff the module is dirty), then every row
    /// `m_saved = m_current = GetValue()`.
    pub fn config_options_save_current_values(&mut self) {
        self.save_module(false);
        self.config_options_load_values(true);
        self.config_options_refresh();
        self.config_options_on_option_changed();
    }

    /// One menu row's `RestoreSavedValue` (`ui/widgets.md` §4.11.6): `current = saved`,
    /// `Apply(false)`, `Refresh` — the Resolution dialog's No / timeout (§4.11.4.1 step 6);
    /// the caller then runs `OnOptionChangeConfirmed`'s `OnOptionChanged(row)`.
    pub fn config_restore_saved_value(&mut self, key: &str) {
        let Some(i) = self.config_options.menus.iter().position(|m| m.key == key) else {
            return;
        };
        let (k, saved) = {
            let m = &mut self.config_options.menus[i];
            m.v.current = m.v.saved;
            (m.key, m.v.saved)
        };
        self.config_apply_menu(k, saved, saved);
        self.config_menu_refresh(i);
    }

    /// `RestoreSavedValues` (Reset, and the hide): each changed row back to its snapshot,
    /// `Apply(false)`.
    pub fn config_options_restore_saved_values(&mut self) {
        let mut writes = Vec::new();
        for o in &mut self.config_options.toggles {
            if o.v.changed() {
                o.v.current = o.v.saved;
                writes.push((o.key, Value::Bool(o.v.saved)));
            }
        }
        for o in &mut self.config_options.sliders {
            if o.v.changed() {
                o.v.current = o.v.saved;
                writes.push((o.key, Value::F32(o.v.saved)));
            }
        }
        let mut menu_writes = Vec::new();
        for m in &mut self.config_options.menus {
            if m.v.changed() {
                m.v.current = m.v.saved;
                menu_writes.push((m.key, m.v.saved, m.v.saved));
            }
        }
        for (k, v) in writes {
            self.config_apply(k, v);
        }
        for (k, saved, v) in menu_writes {
            self.config_apply_menu(k, saved, v);
        }
        self.config_options_refresh();
        self.config_options_on_option_changed();
    }

    /// `RestoreDefaultValues` (Defaults): every row to `gmConfigUI::InitOptions`'
    /// `SetDefaultValue` (§4.11.5), `Apply(false)`.
    pub fn config_options_restore_default_values(&mut self) {
        let mut writes = Vec::new();
        for o in &mut self.config_options.toggles {
            o.v.current = o.v.default;
            writes.push((o.key, Value::Bool(o.v.default)));
        }
        for o in &mut self.config_options.sliders {
            o.v.current = o.v.default;
            writes.push((o.key, Value::F32(o.v.default)));
        }
        let mut menu_writes = Vec::new();
        for m in &mut self.config_options.menus {
            m.v.current = m.v.default;
            menu_writes.push((m.key, m.v.saved, m.v.default));
        }
        for (k, v) in writes {
            self.config_apply(k, v);
        }
        for (k, saved, v) in menu_writes {
            self.config_apply_menu(k, saved, v);
        }
        self.config_options_refresh();
        self.config_options_on_option_changed();
    }

    /// Global message `0xC` → `gmConfigUI::SetMouseTurningDefaults` (`ui/panels.md` §6.10.1,
    /// `render/camera.md` §3.9 / §3.10.1): six rows forced, each only if it is not already
    /// there — Camera Stiffness 0.95, Camera Adjustment 50.0, Mouse Sensitivity 0.70, Align To
    /// Slope false, Invert Mouselook Axes true, Turn to Face Camera true — each through the
    /// row's value and `Apply`, then the page's `+0x138` (`SaveCurrentValues`, the Apply
    /// button's verb): the macro COMMITS.
    ///
    /// §6.10.1 "The six lines, exactly" (A·R312, item OP2): the arms run in that order; each
    /// SETS its row, then prints ONE fixed line at chat type 7 (Magic) through
    /// `AddTextToScroll(text, 7, 1, 0)` — timestamped and logged. A slider acts on any
    /// current value but an exact float match (NaN acts); a checkbox only in the stated
    /// state. So a row already there is skipped — no set, no line — and a second press
    /// prints nothing. The slider lines' `%f` is the old value, then `(double)0.95f` in ALL
    /// THREE arms (the Adjustment and Sensitivity lines too — retail's bug, kept).
    pub fn config_set_mouse_turning_defaults(&mut self) {
        if !self.config_options.built {
            return;
        }
        // `0x3FEE666660000000` — the one double every slider arm pushes second.
        let pushed = f64::from(0.95f32);
        let floats: [(&str, f32, &str); 3] = [
            ("Camera.Stiffness", 0.95, "Camera Stiffness"),
            ("Camera.AdjustmentSpeed", 50.0, "Camera Adjustment"),
            ("Input.MouseLookSensitivity", 0.70, "Mouse Sensitivity"),
        ];
        let bools: [(&str, bool, &str); 3] = [
            (
                "Camera.AlignToSlope",
                false,
                "Align To Slope was changed from TRUE to the mouse turning default of FALSE.",
            ),
            (
                "Input.InvertMouseLookYAxis",
                true,
                "Invert Mouselook Axes was changed from FALSE to the mouse turning default of TRUE.",
            ),
            (
                "Input.UseMouseTurning",
                true,
                "Turn to Face Camera was changed from FALSE to the mouse turning default of TRUE.",
            ),
        ];
        for (key, v, label) in floats {
            let Some(o) = self
                .config_options
                .sliders
                .iter_mut()
                .find(|o| o.key == key)
            else {
                continue;
            };
            // `FCOMP` / `TEST AH,0x44` / `JNP`: only an exact match skips.
            if o.v.current == v {
                continue;
            }
            let old = o.v.current;
            o.v.current = v;
            self.config_apply(key, Value::F32(v));
            let line = format!(
                "{label} was changed from {:.6} to the mouse turning default of {pushed:.6}.",
                f64::from(old)
            );
            self.add_text_to_scroll(&line, 7, 0);
        }
        for (key, v, line) in bools {
            let Some(o) = self
                .config_options
                .toggles
                .iter_mut()
                .find(|o| o.key == key)
            else {
                continue;
            };
            if o.v.current == v {
                continue;
            }
            o.v.current = v;
            self.config_apply(key, Value::Bool(v));
            self.add_text_to_scroll(line, 7, 0);
        }
        self.config_options_save_current_values();
    }

    /// `PlayerOptionPage::OnVisibilityChanged`: shown → Apply's body; hidden → Reset's (and
    /// every menu's popup closes with it — `SetVisible(false)` on the menu, §4.9.1).
    pub fn tick_config_options_visibility(&mut self) {
        let shown = self.ui.shown(SUB_OPT_CONFIG);
        if shown == self.config_options.shown {
            return;
        }
        self.config_options.shown = shown;
        if !self.config_options.built {
            return;
        }
        if shown {
            self.config_options_save_current_values();
        } else {
            for i in 0..self.config_options.menus.len() {
                self.config_menu_close(i);
            }
            self.config_options_restore_saved_values();
        }
    }

    // --- the menus (`UIOption_Menu`, `widgets.md` §4.9) -------------------------------------

    fn config_menu_word(&self, i: usize, prop: u32) -> Option<u32> {
        let m = self.config_options.menus.get(i)?.menu;
        match self.ui.gameplay.elements[m].inq_property(prop)? {
            PropValue::Integer(v)
            | PropValue::Enum(v)
            | PropValue::DataFile(v)
            | PropValue::InstanceId(v) => Some(*v),
            _ => None,
        }
    }

    /// `MakePopup` (hidden, its ListBox kept) + `SetEntries` / `SetLiteralEntries`: one text
    /// row per choice, stamped with its value; the popup autosized (`RecalculatePopupSize`).
    fn config_menu_set_entries(&mut self, i: usize) {
        let (Some(popup_id), Some(layout), Some(list_id)) = (
            self.config_menu_word(i, MENU_POPUP),
            self.config_menu_word(i, MENU_POPUP_LAYOUT),
            self.config_menu_word(i, MENU_LISTBOX),
        ) else {
            self.log("config options: a menu authors no popup / popup_layout / listbox");
            return;
        };
        let root = self.ui.gameplay_root;
        // A root of its own in retail, over every panel (the vendor menu's placement).
        let Some(popup) = self
            .ui
            .gameplay
            .make_menu_popup(&self.ui.set, root, layout, popup_id)
        else {
            return;
        };
        let Some(list) = self.ui.gameplay.find_in_subtree(popup, list_id) else {
            return;
        };
        let (Some(item_id), Some(item_layout), Some(wp), Some(entry)) = (
            self.config_menu_word(i, MENU_TEXT_ITEM),
            self.config_menu_word(i, MENU_TEXT_ITEM_LAYOUT),
            self.ui.wprops,
            self.ui.text_props().map(|tp| tp.entry),
        ) else {
            return;
        };
        let Ok(item_desc) = self.ui.set.access_element(item_layout, item_id).cloned() else {
            return;
        };
        let columns = match self.ui.gameplay.elements[list].inq_property(LISTBOX_MAX_COLUMNS) {
            Some(PropValue::Integer(v)) => *v as i32,
            _ => 1,
        };
        let (pr, lr) = (
            self.ui.gameplay.elements[popup].rect,
            self.ui.gameplay.elements[list].rect,
        );
        let border = (pr.w - lr.w, pr.h - lr.h);
        let labels = self.config_options.menus[i].labels.clone();
        let Some(rows) = self.ui.gameplay.menu_fill_text_rows(
            &self.ui.set,
            &wp,
            list,
            &item_desc,
            &labels,
            columns,
            entry,
        ) else {
            return;
        };
        let paper = rows.iter().fold((0, 0), |(w, h), &r| {
            let b = self.ui.gameplay.elements[r].rect;
            (w.max(b.x + b.w), h.max(b.y + b.h))
        });
        let edges = self.ui.gameplay.elements[list].desc.edges;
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
        self.ui
            .gameplay
            .resize_to(popup, w, h, self.ui.input.bounds);
        let m = &mut self.config_options.menus[i];
        m.popup = Some(popup);
        m.list = Some(list);
        m.rows = rows;
    }

    /// `UIOption_Menu::Refresh`: the row whose value equals `m_current` (else row 0) selected
    /// — its text into the value plate (`NewSelection`), the ListBox's state 6 on it.
    fn config_menu_refresh(&mut self, i: usize) {
        let Some(m) = self.config_options.menus.get(i).cloned() else {
            return;
        };
        let k = m.values.iter().position(|&v| v == m.v.current).unwrap_or(0);
        // The ListBox's `SetSelectedItem` — its selected row is the one a press re-selects
        // (message 4 vs 0x43, [`App::listbox_press`]) — then the rows' states.
        if let (Some(&r), Some(wp)) = (m.rows.get(k), self.ui.wprops) {
            if let Some(list) = self.ui.gameplay.listbox_of(r) {
                self.ui.gameplay.listbox_select(&wp, list, Some(r));
            }
        }
        for (n, &r) in m.rows.iter().enumerate() {
            self.ui.gameplay.set_state(
                r,
                if n == k {
                    ROW_SELECTED
                } else {
                    ac_ui::tree::STATE_NORMAL
                },
            );
        }
        let text = m.labels.get(k).cloned().unwrap_or_default();
        let (Some(plate_id), Some(entry)) = (
            self.config_menu_word(i, MENU_SELECTION_DISPLAY),
            self.ui.text_props().map(|tp| tp.entry),
        ) else {
            return;
        };
        let Some(plate) = self.ui.gameplay.find_in_subtree(m.menu, plate_id) else {
            return;
        };
        self.ui.gameplay.set_prop_marked(
            plate,
            entry,
            PropValue::String(ac_types::cp1252::encode(&text)),
        );
    }

    /// `Open` (§4.9): placed by `menu_popup_origin` (item TALKUP1); shown; `highlighted` ← true (state 6).
    /// One popup is open at a time: opening one closes any other.
    fn config_menu_open(&mut self, i: usize) {
        for j in 0..self.config_options.menus.len() {
            if j != i {
                self.config_menu_close(j);
            }
        }
        let Some(m) = self.config_options.menus.get_mut(i) else {
            return;
        };
        let (Some(popup), menu) = (m.popup, m.menu) else {
            return;
        };
        m.open = true;
        let r = self.ui.gameplay.abs_rect(menu);
        let p = self.ui.gameplay.elements[popup].rect;
        let (x, y) = self.ui.gameplay.menu_popup_origin(menu, r, p.w, p.h);
        self.ui.gameplay.move_to(popup, x, y);
        self.ui.gameplay.set_visible(popup, true);
        // `highlighted` ← true (§4.9 `Open`; item TIP1): a hover's `UpdateState_` keeps 6.
        self.ui.gameplay.set_highlighted(menu, true);
    }

    /// `Close`: hidden, `highlighted` ← false.
    fn config_menu_close(&mut self, i: usize) {
        let Some(m) = self.config_options.menus.get_mut(i) else {
            return;
        };
        let was = m.open;
        m.open = false;
        let (popup, menu) = (m.popup, m.menu);
        if let Some(p) = popup {
            self.ui.gameplay.set_visible(p, false);
        }
        if was {
            self.ui.gameplay.set_highlighted(menu, false);
        }
    }

    /// The open popup list's row messages — a choice commits on the PRESS (§4.9.1), raised by
    /// the ListBox's own `SetSelectedItem` on a left press ([`App::listbox_press`], LISTSEL1;
    /// a right press selects nothing and the popup stays open): a new row → message 4 →
    /// `NewSelection` + message 7 → `m_current` and the row's `Apply(true)`, then `Close`;
    /// the selected row again → `Close` only (0x43). Answers whether `p` is that popup's list's.
    pub fn config_menu_row_message(&mut self, p: &ListBoxPress, msg: ListBoxMessage) -> bool {
        let Some(i) = self.config_options.menus.iter().position(|m| m.open) else {
            return false;
        };
        let m = self.config_options.menus[i].clone();
        let Some(k) = m.rows.iter().position(|&r| r == p.row) else {
            return false;
        };
        if msg == ListBoxMessage::SelectionChanged {
            let value = m.values[k];
            if value != m.v.current {
                self.config_options.menus[i].v.current = value;
                self.config_apply_menu(m.key, m.v.saved, value);
                self.config_menu_refresh(i);
                self.config_options_on_option_changed();
                // `SetConfirmChange(1)` — the Resolution row only (§4.11.4.1 step 1).
                if m.key == "Display.Resolution" {
                    self.resolution_picked();
                }
            }
        }
        self.config_menu_close(i);
        true
    }

    /// A press anywhere but the open popup and its menu → the popup's deactivation closes it
    /// (§4.9.2 item 2).
    pub fn config_menu_press_elsewhere(&mut self, element: usize) {
        let Some(i) = self.config_options.menus.iter().position(|m| m.open) else {
            return;
        };
        let m = self.config_options.menus[i].clone();
        let inside = m
            .popup
            .is_some_and(|p| element == p || self.ui.gameplay.is_descendant(element, p));
        let on_menu = element == m.menu || self.ui.gameplay.is_descendant(element, m.menu);
        if !inside && !on_menu {
            self.config_menu_close(i);
        }
    }
}

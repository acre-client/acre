//! The Chat options page — `ui/chat.md` §5.5 (`classic_chatoptions` `0x2100005C`,
//! `panels.md` §6.10), item CH3 §8 item 14 — and the per-window opacity fade (§5.2).
//!
//! `gmChatOptionsUI::InitOptions`, in build order (§5.5, A·R235): the header *General
//! Chat Options* (template 0), a **Default opacity** slider (template 3,
//! `Option_DefaultOpacity`) and an **Active opacity** slider (template 6,
//! `Option_ActiveOpacity`, end labels `ID_UI_Value_Transparent` / `_Opaque`), linked so
//! the active value is never below the default, a separator (template 1); then per
//! window — 8 (the main chat by its floated id), 2, 3, 4, 5 — a header (*Main Chat
//! Window*, *Chat Window 1–4*), a `CheckboxBitfield64` row (template 8) bound to
//! `Option_TextType` whose children are the thirteen filter toggles (twelve for the main
//! window, which has no Gameplay toggle) and which `CreateChildren` resizes to N × 20, and
//! a separator. One column, so the list's paper is the sum of the row heights and the
//! page scrolls.
//!
//! The page is a `PlayerOptionPage` (`widgets.md` §4.11.6): every option keeps
//! `m_current` / `m_saved` / `m_default`; a checkbox click writes through at once
//! (§4.12's `Apply(true)`); **Apply** re-snapshots, **Reset** restores the changed rows,
//! **Defaults** restores the defaults; shown → snapshot, hidden without Apply → revert.

use std::collections::HashMap;

use ac_dat::uilayout::PropValue;
use ac_object::module::{engine_property as ep, ArchiveEntry, ArchiveValue, PlayerModule};

use crate::chatscroll::seed_filter;
use crate::play::app::App;
use crate::play::hud::{UiEnv, CHAT_WINDOW_IDS, MAIN_CHAT_WINDOW_ID, SUB_OPT_CHAT};

/// The page's list and the three page buttons (`panels.md` §6.10).
pub const OPTIONS_LIST: u32 = 0x1000_050D;
pub const APPLY_BUTTON: u32 = 0x1000_01FC;
pub const RESET_BUTTON: u32 = 0x1000_01FD;
/// §4.4's ghosted state — Apply / Reset with nothing changed (`widgets.md` §4.9).
pub const GHOSTED_STATE: u32 = 0xD;
pub const DEFAULTS_BUTTON: u32 = 0x1000_01FE;
/// The row templates' child ids (`widgets.md` §4.10.1): the slider, its two end labels,
/// the bitfield row's checkbox Button.
pub const SLIDER: u32 = 0x1000_021C;
pub const SLIDER_LABEL: u32 = 0x1000_021B;
pub const END_LABEL_LEFT: u32 = 0x1000_021E;
pub const END_LABEL_RIGHT: u32 = 0x1000_021F;
pub const CHECKBOX: u32 = 0x1000_0219;
/// The `Options` string table (`0x2300000D`) the filter labels come from.
pub const OPTIONS_TABLE: u32 = 0x2300_000D;
/// `Option_DefaultOpacity`'s master-property default (§5.2) — what a window holds
/// before the page's defaults record is read.
pub const DEFAULT_OPACITY_DEFAULT: f32 = 0.5;
/// §5.2: 0.05 per tick toward the target opacity.
pub const OPACITY_STEP: f32 = 0.05;

/// §5.5's thirteen filter toggles in row order: the label key's suffix and the mask.
pub const FILTERS: [(&str, u64); 13] = [
    ("Gameplay", 0x8391_2021),
    ("Combat", 0x0060_0040),
    ("Magic", 0x0002_0080),
    ("AreaSpeech", 0x0000_1004),
    ("Tells", 0x0000_0018),
    ("Allegience", 0x0004_0C00),
    ("Fellowship", 0x0008_0000),
    ("General", 0x0800_0000),
    ("Trade", 0x1000_0000),
    ("LFG", 0x2000_0000),
    ("Roleplay", 0x4000_0000),
    ("Society", 0x1_0000_0000),
    ("Error", 0x0400_0000),
];

/// The windows the page addresses, in list order (8 = the main chat by its floated id).
pub const PAGE_WINDOWS: [u32; 5] = [MAIN_CHAT_WINDOW_ID, 2, 3, 4, 5];

/// The Preference string table (`0x23000003`, table enum `0x10000003`) `AddHeader` sets
/// its `StringInfo` from.
pub const PREFERENCE_TABLE: u32 = 0x2300_0003;
/// The six `AddHeader` ids (§5.5: `compute_str_hash` of the `ID_ChatOption_*_Section`
/// names): *General Chat Options*, then *Main Chat Window*, *Chat Window 1* … *4* — the
/// last five in [`PAGE_WINDOWS`] order.
pub const HEADER_GENERAL: u32 = 93_804_558;
pub const HEADER_WINDOWS: [u32; 5] = [
    18_824_750,
    230_930_942,
    230_930_686,
    230_930_430,
    230_930_174,
];
/// The page list's template indices (`0x2100002B`): 0 the header Text, 1 the separator,
/// 3 / 6 the two slider rows, 8 the bitfield row.
pub const T_HEADER: usize = 0;
pub const T_SEPARATOR: usize = 1;
pub const T_SLIDER: usize = 3;
pub const T_SLIDER_ENDS: usize = 6;
pub const T_BITFIELD: usize = 8;

/// One `UIOption`'s three values (`widgets.md` §4.11.6).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Tri<T: Copy + PartialEq> {
    pub current: T,
    pub saved: T,
    pub default: T,
}

impl<T: Copy + PartialEq> Tri<T> {
    fn changed(&self) -> bool {
        self.saved != self.current
    }
}

/// One filter checkbox: which window, which mask, which Button element, and the
/// bitfield row (`0x10000520`, a `UIOption_CheckboxBitfield64`) it was cloned into —
/// the row carries the two lamp images `Refresh` writes (§5.5).
#[derive(Debug, Clone, Copy)]
pub struct FilterBox {
    pub window: u32,
    pub mask: u64,
    pub button: usize,
    pub row: usize,
}

/// `UIOption_CheckboxBitfield_FullyCheckedImage` / `_PartlyCheckedImage` — the bitfield
/// row's two DID properties (`ui/chat.md` §5.5: `0x06004D17` / `0x06004D19` in the DAT).
pub const FULLY_CHECKED_IMAGE: u32 = 0x1000_0082;
pub const PARTLY_CHECKED_IMAGE: u32 = 0x1000_0083;

/// The page's runtime state.
#[derive(Debug, Default)]
pub struct ChatOptionsPage {
    pub built: bool,
    pub shown: bool,
    pub default_opacity: Option<Tri<f32>>,
    pub active_opacity: Option<Tri<f32>>,
    /// Per window id.
    pub text_types: HashMap<u32, Tri<u64>>,
    pub boxes: Vec<FilterBox>,
    pub default_slider: Option<usize>,
    pub active_slider: Option<usize>,
    /// Per window: `m_fCurrentOpacity` (§5.2's fade).
    pub current_opacity: HashMap<u32, f32>,
    /// Per window: the saved `Option_DefaultOpacity` / `Option_ActiveOpacity`.
    pub window_opacity: HashMap<u32, (f32, f32)>,
    /// The sliders' `(lower, upper)` — §5.5.1's min / max, the same `0.0 / 1.0` on
    /// both rows; `(0, 0)` until the page is built.
    pub range: (f32, f32),
}

/// §5.5.1: one `0xD3 GameplayOption` struct of `0x78000000` — `Option_Name` (the row
/// label), `Option_Description` (the tooltip), `Option_MinFloatValue` /
/// `Option_MaxFloatValue` (the slider's range).
#[derive(Debug, Clone, PartialEq)]
pub struct GameplayOption {
    pub name: Option<String>,
    pub description: Option<String>,
    pub min: f32,
    pub max: f32,
}

/// The page's tree part, built once: the row indices and the bound elements.
#[derive(Debug, Default, Clone)]
pub struct ChatOptionsTree {
    pub rows: Vec<usize>,
    pub default_slider: Option<usize>,
    pub active_slider: Option<usize>,
    pub boxes: Vec<FilterBox>,
}

impl UiEnv {
    /// `UIOption::InqGameplayOptionNameAndTooltip` → `InqGameplayOptionProperty`
    /// (§5.5.1): in `0x78000000`'s `GameplayOptionList` array, the `GameplayOption`
    /// struct whose `Option_PropertyName` equals `property`. Every name is resolved
    /// by spelling through MASTER_PROPERTY.
    pub fn gameplay_option(&self, property: u32) -> Option<GameplayOption> {
        let rec = self.gameplay_options.as_ref()?;
        let id = |n: &[u8]| self.mp.name_id(n);
        let (list, prop_name, name, desc, max, min) = (
            id(b"GameplayOptionList")?,
            id(b"Option_PropertyName")?,
            id(b"Option_Name")?,
            id(b"Option_Description")?,
            id(b"Option_MaxFloatValue")?,
            id(b"Option_MinFloatValue")?,
        );
        let Some(PropValue::Array(items)) = rec.properties.get(list)?.value.as_ref() else {
            return None;
        };
        items.iter().find_map(|item| {
            let Some(PropValue::Struct(fields)) = item.value.as_ref() else {
                return None;
            };
            let field = |n: u32| fields.get(n).and_then(|p| p.value.as_ref());
            let bound = match field(prop_name)? {
                PropValue::Enum(v) | PropValue::Integer(v) => *v,
                _ => return None,
            };
            if bound != property {
                return None;
            }
            let text = |n: u32| match field(n) {
                Some(PropValue::StringInfo(si)) => {
                    ac_ui::draw::string_info_text_with(si, Some(&self.strings))
                }
                _ => None,
            };
            let float = |n: u32| match field(n) {
                Some(PropValue::Float(bits)) => Some(f32::from_bits(*bits)),
                _ => None,
            };
            Some(GameplayOption {
                name: text(name),
                description: text(desc),
                min: float(min)?,
                max: float(max)?,
            })
        })
    }

    /// §5.5.1's defaults: `property`'s float in `0x78000001` `GameplayOptionDefaults`.
    pub fn gameplay_option_default(&self, property: u32) -> Option<f32> {
        match self
            .gameplay_option_defaults
            .as_ref()?
            .properties
            .get(property)?
            .value
            .as_ref()?
        {
            PropValue::Float(bits) => Some(f32::from_bits(*bits)),
            _ => None,
        }
    }

    /// `gmChatOptionsUI::InitOptions`'s tree half (§5.5): the nineteen rows cloned into
    /// list `0x1000050D` in build order (header, two sliders, separator, then header /
    /// bitfield row / separator per window); the headers' Preference strings; the two
    /// end labels; each bitfield row's checkbox clones with their
    /// `ID_ChatOption_TextFilter_*` labels, then the row `ResizeTo(width,
    /// CalculatePaperSize(false, −1))` = N × 20, and the list re-laid over the new
    /// heights. Pure tree work on the interface DATs — the App binds the values.
    pub fn build_chat_options_page(&mut self) -> Result<ChatOptionsTree, String> {
        let Some(wp) = self.wprops else {
            return Err("no widget props".into());
        };
        let Some(page) = self.gameplay.get_element(SUB_OPT_CHAT) else {
            return Err(format!("page {SUB_OPT_CHAT:#010x} is not in the tree"));
        };
        let Some(list) = self.gameplay.find_in_subtree(page, OPTIONS_LIST) else {
            return Err(format!("list {OPTIONS_LIST:#010x} is not under the page"));
        };
        // §5.5's build order: header, the two sliders, separator; then per window a
        // header, its bitfield row and a separator.
        let mut order = vec![T_HEADER, T_SLIDER, T_SLIDER_ENDS, T_SEPARATOR];
        for _ in PAGE_WINDOWS {
            order.extend([T_HEADER, T_BITFIELD, T_SEPARATOR]);
        }
        let rows = self
            .gameplay
            .listbox_set_items_from(&self.set, &wp, list, &order)
            .map_err(|e| format!("the list's rows could not be cloned: {e:?}"))?;
        // `AddHeader(id)`: the cloned item ITSELF is the Text, its `StringInfo(id,
        // 0x10000003)` = the Preference table's string.
        let headers: Vec<(usize, u32)> = std::iter::once((rows[0], HEADER_GENERAL))
            .chain(
                HEADER_WINDOWS
                    .iter()
                    .enumerate()
                    .map(|(i, &id)| (rows[4 + 3 * i], id)),
            )
            .collect();
        for (row, id) in headers {
            if let Some(text) = self
                .strings
                .get(PREFERENCE_TABLE, id)
                .map(|e| e.render(|_| None))
            {
                self.set_entry_text(row, &text);
            }
        }
        let (row_default, row_active) = (rows[1], rows[2]);
        // The two sliders, bound by `SetGameplayOptionProperty(0x10000080 / 81)`
        // (§5.5.1): the struct's `Option_Name` → `SetLabel` → the label `0x1000021B`
        // on each row, and its `Option_Description` → `SetTooltip` on the slider
        // `0x1000021C` itself — the label gets none (A·R379 `[R507]`, item OPT1). The end
        // labels are §5.5's two string ids.
        let default_slider = self.gameplay.find_in_subtree(row_default, SLIDER);
        let active_slider = self.gameplay.find_in_subtree(row_active, SLIDER);
        for (row, slider, property) in [
            (row_default, default_slider, ep::DEFAULT_OPACITY),
            (row_active, active_slider, ep::ACTIVE_OPACITY),
        ] {
            let option = self.gameplay_option(property);
            let target = self.gameplay.find_in_subtree(row, SLIDER_LABEL);
            if let (Some(t), Some(text)) = (target, option.as_ref().and_then(|o| o.name.clone())) {
                self.set_entry_text(t, &text);
            }
            if let Some(s) = slider {
                self.gameplay.elements[s].set_tooltip(option.and_then(|o| o.description));
            }
        }
        for (child, key) in [
            (END_LABEL_LEFT, "ID_UI_Value_Transparent"),
            (END_LABEL_RIGHT, "ID_UI_Value_Opaque"),
        ] {
            if let Some(t) = self.gameplay.find_in_subtree(row_active, child) {
                if let Some(text) = self.options_string(key) {
                    self.set_entry_text(t, &text);
                }
            }
        }
        // The five bitfield rows: each is its own list of checkbox clones.
        let mut boxes = Vec::new();
        for (i, &wid) in PAGE_WINDOWS.iter().enumerate() {
            let row = rows[5 + 3 * i];
            // The main window has no Gameplay toggle (§5.5).
            let filters: Vec<&(&str, u64)> = FILTERS
                .iter()
                .filter(|(name, _)| wid != MAIN_CHAT_WINDOW_ID || *name != "Gameplay")
                .collect();
            let kids = self
                .gameplay
                .listbox_set_items_from(&self.set, &wp, row, &vec![0usize; filters.len()])
                .map_err(|e| format!("window {wid}'s checkboxes could not be cloned: {e:?}"))?;
            for (kid, (name, mask)) in kids.iter().zip(filters) {
                let Some(button) = self.gameplay.find_in_subtree(*kid, CHECKBOX) else {
                    return Err(format!(
                        "window {wid}'s checkbox clone has no Button {CHECKBOX:#010x}"
                    ));
                };
                self.gameplay.elements[button].mouse_visible_req = true;
                let label = self
                    .options_string(&format!("ID_ChatOption_TextFilter_{name}"))
                    .unwrap_or_else(|| name.to_string());
                self.set_entry_text(button, &label);
                // §5.5 (A·R474): `AddChild`'s third argument, the `_Desc` key in `Options`
                // `0x2300000D`, given by `CreateChildren` with `SetTooltip` to the Button
                // itself; its authored `0x4B` / `0x47` `0x10000397` arm it.
                let tip = self
                    .strings
                    .get_named(
                        OPTIONS_TABLE,
                        &format!("ID_ChatOption_TextFilter_{name}_Desc"),
                    )
                    .map(|e| e.render(|_| None));
                self.gameplay.elements[button].set_tooltip(tip);
                boxes.push(FilterBox {
                    window: wid,
                    mask: *mask,
                    button,
                    row,
                });
            }
            // `CreateChildren`'s tail: `ResizeTo(GetWidth(), CalculatePaperSize(false,
            // −1))` — the row as tall as its N toggles (the authored 100 never shows). The
            // size change tells the page list (`UpdateForChildSizeChange`, `widgets.md`
            // §4.3.4 item 3), whose relayout re-places the rows: one column, the paper the
            // sum (item LIST1).
            let w = self.gameplay.elements[row].rect.w;
            let h = self.gameplay.listbox_paper_height(row);
            self.gameplay.resize_to(row, w, h, self.input.bounds);
        }
        Ok(ChatOptionsTree {
            rows,
            default_slider,
            active_slider,
            boxes,
        })
    }

    /// A master property's authored FLOAT default (`Option_DefaultOpacity`'s 0.5).
    pub fn master_float_default(&self, name: u32) -> Option<f32> {
        match self.mp.descs.get(name)?.default {
            Some(PropValue::Float(bits)) => Some(f32::from_bits(bits)),
            _ => None,
        }
    }

    fn options_string(&self, key: &str) -> Option<String> {
        for table in [
            OPTIONS_TABLE,
            crate::panels::launched::UI_TABLE,
            0x2300_0003,
        ] {
            if let Some(e) = self.strings.get_named(table, key) {
                return Some(e.render(|_| None));
            }
        }
        None
    }

    pub(crate) fn set_entry_text(&mut self, idx: usize, text: &str) {
        let Some(entry) = self.text_props().map(|tp| tp.entry) else {
            return;
        };
        self.gameplay.set_prop_marked(
            idx,
            entry,
            PropValue::String(ac_types::cp1252::encode(text)),
        );
    }
}

impl App {
    /// `InitOptions`: the rows cloned into the list once, each bound.
    pub fn init_chat_options_page(&mut self) {
        if self.chat_options.built {
            return;
        }
        let tree = match self.ui.build_chat_options_page() {
            Ok(t) => t,
            Err(e) => {
                println!("chat options page: {e}");
                return;
            }
        };
        if self.args.trace_chat {
            let heights: Vec<i32> = tree
                .rows
                .iter()
                .map(|&r| self.ui.gameplay.elements[r].rect.h)
                .collect();
            let list = self
                .ui
                .index_of(SUB_OPT_CHAT)
                .and_then(|p| self.ui.gameplay.find_in_subtree(p, OPTIONS_LIST));
            let paper = list.map_or(0, |l| self.ui.gameplay.listbox_paper_height(l));
            let entry = self.ui.text_props().map(|tp| tp.entry);
            let headers: Vec<String> = tree
                .rows
                .iter()
                .filter_map(|&r| {
                    let el = &self.ui.gameplay.elements[r];
                    let n = entry?;
                    match el.instance_props.iter().find(|(k, _)| *k == n) {
                        Some((_, PropValue::String(b))) => {
                            Some(ac_types::cp1252::decode(b).into_owned())
                        }
                        _ => None,
                    }
                })
                .collect();
            println!(
                "[chat] options page: {} rows, heights {heights:?}, paper {paper}, headers {headers:?}, {} checkboxes",
                tree.rows.len(),
                tree.boxes.len()
            );
        }
        self.chat_options.built = true;
        self.chat_options.default_slider = tree.default_slider;
        self.chat_options.range = self
            .ui
            .gameplay_option(ep::DEFAULT_OPACITY)
            .map_or((0.0, 1.0), |o| (o.min, o.max));
        self.chat_options.active_slider = tree.active_slider;
        self.chat_options.boxes = tree.boxes;
        self.chat_options_load_values();
        self.chat_options_refresh();
        // §5.5.2 step 8: `gmChatOptionsUI::PostInit` ends in the NULL re-evaluation.
        self.chat_options_on_option_changed();
    }

    /// The live values into `m_current` and, at a show, `m_saved`; the defaults are
    /// §4's seeds and the two opacities' `0x78000001` `GameplayOptionDefaults`
    /// (§5.5.1: 0.5 and 1.0).
    fn chat_options_load_values(&mut self) {
        let d_default = self
            .ui
            .gameplay_option_default(ep::DEFAULT_OPACITY)
            .unwrap_or(DEFAULT_OPACITY_DEFAULT);
        let a_default = self.ui.gameplay_option_default(ep::ACTIVE_OPACITY);
        let (d, a) = self
            .chat_options
            .window_opacity
            .get(&MAIN_CHAT_WINDOW_ID)
            .copied()
            .unwrap_or((d_default, a_default.unwrap_or(1.0)));
        self.chat_options.default_opacity = Some(Tri {
            current: d,
            saved: d,
            default: d_default,
        });
        self.chat_options.active_opacity = Some(Tri {
            current: a,
            saved: a,
            default: a_default.unwrap_or(a),
        });
        for &wid in &PAGE_WINDOWS {
            let live = self
                .chat_panes
                .iter()
                .find(|p| p.window_id == wid)
                .map(|p| p.filter)
                .unwrap_or_else(|| seed_filter(wid).unwrap_or(0));
            self.chat_options.text_types.insert(
                wid,
                Tri {
                    current: live,
                    saved: live,
                    default: seed_filter(wid).unwrap_or(0),
                },
            );
        }
    }

    /// `Refresh` @ `0x859C0` on every row (§5.5, A·R237): per child i, over
    /// `(value & mask_i)`, TWO writes — `SetAttribute_Bool(UICore_Button_highlighted
    /// 0xE, any bit)`, which the Button's `UpdateState_` turns into state 6 / 1 and
    /// `pass_to_children` hands to the lamp; and, when any bit is set,
    /// `SetMediaImageForState(lamp, image, word 1, state 6)` on the Button's FIRST
    /// child (the lamp Field `0x10000328`): the row's `FullyCheckedImage` when every
    /// bit of the mask is set, else its `PartlyCheckedImage`. The write is to the
    /// lamp's STATE-6 media, never to state 1 — an OFF box always draws its authored
    /// off art; a box turned on draws whatever the last `Refresh` put in state 6.
    /// The sliders' positions from their values.
    fn chat_options_refresh(&mut self) {
        let boxes = self.chat_options.boxes.clone();
        for b in boxes {
            let bits = self
                .chat_options
                .text_types
                .get(&b.window)
                .map_or(0, |t| t.current & b.mask);
            let on = bits != 0;
            // The attribute, not a bare `SetState`: a hover's `UpdateState_` re-derives 6 / 1
            // from it (`widgets.md` §4.4.4), so the lamp holds under the pointer (item TIP1).
            self.ui.gameplay.set_highlighted(b.button, on);
            // `OnSetAttribute` → `UpdateState_` even when the attribute already agrees: the
            // clone's creation state is not derived from it.
            self.ui.gameplay.update_state_(b.button);
            if !on {
                continue;
            }
            let image = if bits == b.mask {
                FULLY_CHECKED_IMAGE
            } else {
                PARTLY_CHECKED_IMAGE
            };
            let did = match self.ui.gameplay.elements[b.row].inq_property(image) {
                Some(ac_dat::uilayout::PropValue::DataFile(d)) => *d,
                _ => continue,
            };
            // `GetFirstChildElement(button)` — the head of the child list.
            if let Some(&lamp) = self.ui.gameplay.elements[b.button].children.first() {
                self.ui.gameplay.set_media_image_for_state(
                    lamp,
                    did,
                    1,
                    ac_ui::draw::BUTTON_CHECKED,
                );
            }
        }
        let Some(wp) = self.ui.wprops else { return };
        for (slider, value) in [
            (
                self.chat_options.default_slider,
                self.chat_options.default_opacity.map(|t| t.current),
            ),
            (
                self.chat_options.active_slider,
                self.chat_options.active_opacity.map(|t| t.current),
            ),
        ] {
            if let (Some(s), Some(v)) = (slider, value) {
                let (lo, hi) = self.chat_options.range;
                let p = if hi > lo { (v - lo) / (hi - lo) } else { 0.0 };
                ac_ui::input::scroll_commit(
                    &mut self.ui.gameplay,
                    s,
                    &wp.scroll,
                    p.clamp(0.0, 1.0),
                );
            }
        }
    }

    /// A press on the page: a checkbox sets or clears its WHOLE mask by the Button's new
    /// `highlighted` (§5.5, `BitUtils::SetBitsOnOrOff` — MouseUp has already flipped it) and
    /// writes through (§4.12's `Apply(true)`); Apply / Reset / Defaults run the page verbs. Returns whether it
    /// was the page's.
    pub fn chat_options_press(&mut self, element: usize) -> bool {
        if !self.chat_options.built || !self.chat_options.shown {
            return false;
        }
        if let Some(b) = self
            .chat_options
            .boxes
            .iter()
            .find(|b| b.button == element)
            .copied()
        {
            let on = self.ui.gameplay.elements[b.button].highlighted;
            if let Some(t) = self.chat_options.text_types.get_mut(&b.window) {
                if on {
                    t.current |= b.mask;
                } else {
                    t.current &= !b.mask;
                }
            }
            self.chat_options_apply_window(b.window);
            self.chat_options_refresh();
            self.chat_options_on_option_changed();
            return true;
        }
        let Some(page) = self.ui.index_of(SUB_OPT_CHAT) else {
            return false;
        };
        let button = |app: &App, id: u32| app.ui.gameplay.find_in_subtree(page, id);
        if button(self, APPLY_BUTTON) == Some(element) {
            self.chat_options_save_current_values();
            return true;
        }
        if button(self, RESET_BUTTON) == Some(element) {
            self.chat_options_restore_saved_values();
            return true;
        }
        if button(self, DEFAULTS_BUTTON) == Some(element) {
            self.chat_options_restore_default_values();
            return true;
        }
        false
    }

    /// A slider's commit (element message 0xA, `widgets.md` §4.10): the value is
    /// `lower + (upper − lower) · p`, the range §5.5.1's `Option_MinFloatValue` /
    /// `Option_MaxFloatValue`; the two are linked so the active value is never below
    /// the default (§5.5). Returns whether the bar was the page's.
    pub fn chat_options_slider(&mut self, element: usize, per_mille: u32) -> bool {
        if !self.chat_options.built {
            return false;
        }
        let (lo, hi) = self.chat_options.range;
        let p = lo + (hi - lo) * (per_mille as f32 / 1000.0).clamp(0.0, 1.0);
        if self.chat_options.default_slider == Some(element) {
            if let Some(t) = self.chat_options.default_opacity.as_mut() {
                t.current = p;
            }
            if let Some(a) = self.chat_options.active_opacity.as_mut() {
                if a.current < p {
                    a.current = p;
                }
            }
        } else if self.chat_options.active_slider == Some(element) {
            if let Some(t) = self.chat_options.active_opacity.as_mut() {
                t.current = p;
            }
            if let Some(d) = self.chat_options.default_opacity.as_mut() {
                if d.current > p {
                    d.current = p;
                }
            }
        } else {
            return false;
        }
        self.chat_options_apply_opacity();
        self.chat_options_refresh();
        self.chat_options_on_option_changed();
        true
    }

    /// `PlayerOptionPage::OnOptionChanged` @ `0xF27D0` — the re-evaluation (`ui/chat.md`
    /// §5.5.2): `OptionPage::Changed()` = any row with `m_saved ≠ m_current` → Apply and
    /// Reset (`0x100001FC` / `FD`) both **1**, else both **0xD**; Defaults is never
    /// touched. Every path ends in it: a row edit (`Apply(true)` → `OnOptionChanged(row)`),
    /// and the NULL call after Apply / the show (`SaveCurrentValues`), Reset / the hide
    /// (`RestoreSavedValues`), Defaults (`RestoreDefaultValues`) and `PostInit`.
    fn chat_options_on_option_changed(&mut self) {
        let any = self.chat_options.text_types.values().any(|t| t.changed())
            || self
                .chat_options
                .default_opacity
                .is_some_and(|t| t.changed())
            || self
                .chat_options
                .active_opacity
                .is_some_and(|t| t.changed());
        let Some(page) = self.ui.index_of(SUB_OPT_CHAT) else {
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

    /// `Apply(true)` for one window's `Option_TextType`: the pane's filter, the
    /// PlayerModule's placement slot, the save.
    fn chat_options_apply_window(&mut self, wid: u32) {
        let Some(t) = self.chat_options.text_types.get(&wid).copied() else {
            return;
        };
        if let Some(p) = self.chat_panes.iter_mut().find(|p| p.window_id == wid) {
            p.filter = t.current;
        }
        if let Some(desc) = self.session.player_description_mut() {
            write_placement_word(
                &mut desc.module,
                wid,
                ep::TEXT_TYPE,
                ArchiveValue::Bits64(t.current),
            );
        }
        self.mark_module_dirty();
    }

    /// The two sliders' `Apply` (`ui/chat.md` §5.2.1, A·R290): `SetOption` writes
    /// `{0x10000080}` / `{0x10000081}` ONCE, at the TOP level of the gameplay-options
    /// collection — never into a window's placement element — and the notice moves every
    /// chat window: each keeps its own runtime copy (and fades on its own, §5.2).
    fn chat_options_apply_opacity(&mut self) {
        let (Some(d), Some(a)) = (
            self.chat_options.default_opacity,
            self.chat_options.active_opacity,
        ) else {
            return;
        };
        for &wid in &PAGE_WINDOWS {
            self.chat_options
                .window_opacity
                .insert(wid, (d.current, a.current));
        }
        if let Some(desc) = self.session.player_description_mut() {
            write_top_level_option(
                &mut desc.module,
                ep::DEFAULT_OPACITY,
                ArchiveValue::Float(d.current),
            );
            write_top_level_option(
                &mut desc.module,
                ep::ACTIVE_OPACITY,
                ArchiveValue::Float(a.current),
            );
        }
        self.mark_module_dirty();
    }

    /// `SaveCurrentValues` (Apply, and the show — §5.5.2 steps 2 and 5): `m_saved =
    /// m_current` (the live store value), then the NULL re-evaluation → Apply / Reset 0xD.
    /// `CPlayerModule::SaveToServer(false)` runs first — `0x01A1` iff the module is dirty
    /// (`panels.md` §6.10.2 item 6.3, the shared `PlayerOptionPage::SaveCurrentValues`).
    pub fn chat_options_save_current_values(&mut self) {
        self.save_module(false);
        for t in self.chat_options.text_types.values_mut() {
            t.saved = t.current;
        }
        if let Some(t) = self.chat_options.default_opacity.as_mut() {
            t.saved = t.current;
        }
        if let Some(t) = self.chat_options.active_opacity.as_mut() {
            t.saved = t.current;
        }
        self.chat_options_on_option_changed();
    }

    /// `RestoreSavedValues` (Reset, and the hide): only the rows whose `Changed`.
    pub fn chat_options_restore_saved_values(&mut self) {
        let wids: Vec<u32> = self
            .chat_options
            .text_types
            .iter()
            .filter(|(_, t)| t.changed())
            .map(|(w, _)| *w)
            .collect();
        for wid in wids {
            if let Some(t) = self.chat_options.text_types.get_mut(&wid) {
                t.current = t.saved;
            }
            self.chat_options_apply_window(wid);
        }
        let mut op = false;
        if let Some(t) = self.chat_options.default_opacity.as_mut() {
            if t.changed() {
                t.current = t.saved;
                op = true;
            }
        }
        if let Some(t) = self.chat_options.active_opacity.as_mut() {
            if t.changed() {
                t.current = t.saved;
                op = true;
            }
        }
        if op {
            self.chat_options_apply_opacity();
        }
        self.chat_options_refresh();
        // §5.5.2 steps 3 and 6: the NULL re-evaluation.
        self.chat_options_on_option_changed();
    }

    /// `RestoreDefaultValues` (Defaults): every row to its default, `Apply(false)`.
    pub fn chat_options_restore_default_values(&mut self) {
        for &wid in &PAGE_WINDOWS {
            if let Some(t) = self.chat_options.text_types.get_mut(&wid) {
                t.current = t.default;
            }
            self.chat_options_apply_window(wid);
        }
        if let Some(t) = self.chat_options.default_opacity.as_mut() {
            t.current = t.default;
        }
        if let Some(t) = self.chat_options.active_opacity.as_mut() {
            t.current = t.default;
        }
        self.chat_options_apply_opacity();
        self.chat_options_refresh();
        // §5.5.2 step 4: 1 if any default differs from its saved value, else 0xD.
        self.chat_options_on_option_changed();
    }

    /// `PlayerOptionPage::OnVisibilityChanged`: shown → `SaveCurrentValues`; hidden →
    /// `RestoreSavedValues`. Called every frame; acts on the edge.
    pub fn tick_chat_options_visibility(&mut self) {
        let shown = self.ui.shown(SUB_OPT_CHAT);
        if shown == self.chat_options.shown {
            return;
        }
        self.chat_options.shown = shown;
        if !self.chat_options.built {
            return;
        }
        if shown {
            self.chat_options_load_values();
            self.chat_options_save_current_values();
            self.chat_options_refresh();
        } else {
            self.chat_options_restore_saved_values();
        }
    }

    /// The saved opacity pair ([`read_opacity_pair`]) seeding every chat window's runtime
    /// copy, at login (`UpdateFromPlayerModule`, `ui/chat.md` §5.2).
    pub fn load_window_opacities(&mut self, rows: Vec<(u32, Option<f32>, Option<f32>)>) {
        for (wid, d, a) in rows {
            let cur = self
                .chat_options
                .window_opacity
                .get(&wid)
                .copied()
                .unwrap_or((DEFAULT_OPACITY_DEFAULT, 1.0));
            self.chat_options
                .window_opacity
                .insert(wid, (d.unwrap_or(cur.0), a.unwrap_or(cur.1)));
            if self.args.trace_chat && (d.is_some() || a.is_some()) {
                println!(
                    "[chat] window {wid}: Option_DefaultOpacity {:?} Option_ActiveOpacity {:?} from the PlayerModule",
                    d, a
                );
            }
        }
    }

    /// §5.2's fade, every tick: each window's current opacity moves 0.05 toward
    /// `active` while its entry is focused **or the mouse is over the window** — the
    /// `UIRegion` MOUSE-OVER bit, which `SwitchMouseOver` sets on every ancestor of the
    /// entered element (`framework.md` §3.12.6), so: the entered element lies in the
    /// window's subtree — and toward `default` otherwise.
    pub fn tick_chat_opacity(&mut self) {
        let entered = self.mouse.entered;
        for &wid in [MAIN_CHAT_WINDOW_ID].iter().chain(CHAT_WINDOW_IDS.iter()) {
            let mouse_over = match (entered, self.ui.window(wid)) {
                (Some(e), Some(root)) => self.ui.gameplay.is_descendant(e, root),
                _ => false,
            };
            let (d, a) = self
                .chat_options
                .window_opacity
                .get(&wid)
                .copied()
                .unwrap_or((DEFAULT_OPACITY_DEFAULT, 1.0));
            let target = if (self.typing && self.chat_window == wid) || mouse_over {
                a
            } else {
                d
            };
            let cur = self
                .chat_options
                .current_opacity
                .get(&wid)
                .copied()
                .unwrap_or(target);
            let next = if (target - cur).abs() <= OPACITY_STEP {
                target
            } else if target > cur {
                cur + OPACITY_STEP
            } else {
                cur - OPACITY_STEP
            };
            self.chat_options.current_opacity.insert(wid, next);
        }
    }

    /// The window roots' alphas for the draw walk: `(root element id, opacity)`.
    pub fn chat_window_alphas(&self) -> Vec<(u32, f32)> {
        self.ui
            .chat_windows()
            .into_iter()
            .filter_map(|(root, wid)| {
                self.chat_options
                    .current_opacity
                    .get(&wid)
                    .map(|a| (root, a.clamp(0.0, 1.0)))
            })
            .collect()
    }
}

/// One word into a window's placement slot (`panels.md` §5.3.3's array, `window_id − 1`).
/// `PlayerModule::SetOption(BaseProperty)` — the TOP level of `m_colGameplayOptions`
/// (`ui/chat.md` §5.2.1): the entry replaced, or added. The writer orders it (`ac-object`'s
/// one archive writer, `types/qualities.md` §3.10.1).
pub fn write_top_level_option(module: &mut PlayerModule, key: u32, value: ArchiveValue) {
    let archive = module
        .gameplay_options
        .get_or_insert_with(ac_object::module::PropertyArchive::default_v2);
    match archive.body.entries.iter_mut().find(|e| e.key == key) {
        Some(e) => e.value = value,
        None => archive.body.entries.push(ArchiveEntry {
            key,
            name: key,
            value,
        }),
    }
}

pub fn write_placement_word(module: &mut PlayerModule, wid: u32, key: u32, value: ArchiveValue) {
    let Some(archive) = module.gameplay_options.as_mut() else {
        return;
    };
    let Some(ArchiveValue::Array(elems)) = archive
        .body
        .entries
        .iter_mut()
        .find(|e| e.key == ep::PLACEMENT_ARRAY)
        .map(|e| &mut e.value)
    else {
        return;
    };
    let Some(body) = elems.get_mut(wid as usize - 1) else {
        return;
    };
    match body.entries.iter_mut().find(|e| e.key == key) {
        Some(e) => e.value = value,
        None => body.entries.push(ArchiveEntry {
            key,
            name: key,
            value,
        }),
    }
}

/// `PlayerModule::InqOption` for the one opacity pair (`ui/chat.md` §5.2, A·R290): the TOP
/// level of the gameplay-options collection, read by every chat window. An element's copy
/// (an old acre save wrote one per window) is never read — retail keeps none there.
pub fn read_opacity_pair(module: &PlayerModule) -> Vec<(u32, Option<f32>, Option<f32>)> {
    let Some(archive) = &module.gameplay_options else {
        return Vec::new();
    };
    let f = |key: u32| {
        archive
            .body
            .entries
            .iter()
            .find_map(|e| match (e.key == key, &e.value) {
                (true, ArchiveValue::Float(v)) => Some(*v),
                _ => None,
            })
    };
    let (d, a) = (f(ep::DEFAULT_OPACITY), f(ep::ACTIVE_OPACITY));
    PAGE_WINDOWS.iter().map(|&wid| (wid, d, a)).collect()
}

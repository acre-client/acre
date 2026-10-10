//! `gmSpewBoxUI` — the on-screen text at the top of the 3-D view (`ui/panels.md` §6.32,
//! A·R270): the chat funnel's SECOND listener of notice `0x186B6`, which keeps only type
//! `0x1A` and shows each line for its row's authored 5 s, newest on top, at most
//! `UI_SpewBox_MaxMessagesToDisplay` rows.
//!
//! The box is `classic_smartbox`'s child `0x10000046` (layout `0x21000011`), instanced in
//! the gameplay tree at its authored place ((0, 20), 450 × 72, centred — `widgets.md`
//! §3.6); its rows are clones of the template `0x1000004A` inserted into the ListBox
//! `0x10000049`, each running its own default state's media program (the Pause, then the
//! Message that deletes it). The row's TEXT is read at draw time through
//! [`SpewBindings`], under the list's per-row scope.

use ac_dat::uilayout::{BaseProperty, PropValue};
use ac_ui::binding::{Bindings, MeterValue, Scope};

use crate::play::app::App;

/// `gmSpewBoxUI` (widget type `0x10000016`) — `classic_smartbox`'s `0x10000046`.
pub const SPEWBOX: u32 = 0x1000_0046;
/// The ListBox `0x10000049` — authors `UI_SpewBox_MaxMessagesToDisplay`.
pub const SPEWBOX_LIST: u32 = 0x1000_0049;
/// The row template `0x1000004A` (450 × 18, a Text).
pub const SPEWBOX_ROW: u32 = 0x1000_004A;
/// `classic_spewbox` — the layout the row template is created from (panel enum
/// `0x10000012`).
pub const SPEWBOX_LAYOUT: u32 = 0x2100_0011;
/// The one chat type the box keeps.
pub const SPEW_CHAT_TYPE: u32 = crate::chatscroll::ERROR_CHAT_TYPE;
/// The element message the row's Message op broadcasts; the box deletes that row.
pub const ROW_EXPIRED: u32 = 0x1000_0003;
/// 11.6096's `.data` `RGBAColor` at `0x81C5A0` = (1.0, 1.0, 0.0, 1.0): pure yellow,
/// packed ARGB. It replaces the DAT's red (11.4186's colour) at index 0 of the row's
/// `UICore_Text_font_colors`.
pub const SPEW_COLOR: u32 = 0xFFFF_FF00;

/// The box's state: the pending array (`+0x600`) and the rows' text in list order.
#[derive(Debug, Default)]
pub struct SpewBox {
    /// `RecvNotice_DisplayFinalStringInfo`'s appends, drained by the next `Update`.
    pub pending: Vec<String>,
    /// (row element index, its text), in the list's item order — row 0 is the top.
    pub rows: Vec<(usize, String)>,
}

/// The rows' text, read under the list's per-row scope (`widgets.md` §4.3).
pub struct SpewBindings<'a> {
    pub rows: &'a [(usize, String)],
}

impl Bindings for SpewBindings<'_> {
    fn meter(&self, _element_id: u32) -> Option<MeterValue> {
        None
    }
    fn text(&self, _element_id: u32) -> Option<String> {
        None
    }
    fn text_in(&self, scope: Scope, element_id: u32) -> Option<String> {
        if scope.host != SPEWBOX_LIST || element_id != SPEWBOX_ROW {
            return None;
        }
        self.rows.get(scope.index).map(|(_, t)| t.clone())
    }
}

impl App {
    /// `gmSpewBoxUI::RecvNotice_DisplayFinalStringInfo` — slot `+0x38` of notice
    /// `0x186B6`: a `0x1A` line is appended to the pending array; every other type is
    /// ignored. The prefix and the window id are not read.
    pub fn spewbox_recv(&mut self, chat_type: u32, text: &str) {
        if chat_type == SPEW_CHAT_TYPE {
            self.spewbox.pending.push(text.to_string());
        }
    }

    /// `gmSpewBoxUI::Update`, once per UI frame (global message 3), when the list exists
    /// and lines are pending — each line in arrival order: a fresh row from the template
    /// (its default state entered now, so its Pause starts now); the text with trailing
    /// whitespace trimmed; 11.6096's yellow; the row as wide as the list and as tall as
    /// its word-wrapped text; a repeat of row 0 deletes row 0; the row inserted at 0; past
    /// the cap the last row deleted. Then `ScrollToShow(0)`.
    pub fn spewbox_update(&mut self) {
        if self.spewbox.pending.is_empty() {
            return;
        }
        let (Some(wp), Some(list)) = (self.ui.wprops, self.ui.index_of(SPEWBOX_LIST)) else {
            return;
        };
        let template = match self.ui.set.access_element(SPEWBOX_LAYOUT, SPEWBOX_ROW) {
            Ok(t) => t.clone(),
            Err(e) => {
                self.log(&format!("spew box: the row template did not resolve: {e}"));
                self.spewbox.pending.clear();
                return;
            }
        };
        let cap = self.spewbox_cap(list);
        let now = self.now();
        let hide = self.ui.hide_prop;
        let tp = ac_ui::draw::TextProps::from_master(&self.ui.mp);
        let lines = std::mem::take(&mut self.spewbox.pending);
        for line in lines {
            // Step 1: `CreateChildElementByEnum(0, 0x10000012, 0x1000004A)`.
            let row = match self.ui.gameplay.create_child_in(
                &self.ui.set,
                list,
                &template,
                SPEWBOX_LAYOUT,
            ) {
                Ok(r) => r,
                Err(e) => {
                    self.log(&format!("spew box: the row did not build: {e}"));
                    continue;
                }
            };
            self.ui.gameplay.media_initialize(row, now, hide);
            // Step 2: `SetText`, the right side trimmed — written into the row (item DD1).
            let text = line.trim_end().to_string();
            if let Some(tp) = &tp {
                self.ui.gameplay.set_prop_marked(
                    row,
                    tp.entry,
                    PropValue::String(ac_types::cp1252::encode(&text)),
                );
            }
            // Step 3 (11.6096): `font_colors[0]` = yellow, set on the row.
            if let Some(tp) = &tp {
                let colors = PropValue::Array(vec![BaseProperty {
                    name: tp.color,
                    value: Some(PropValue::Color(SPEW_COLOR)),
                }]);
                self.ui.gameplay.set_prop_marked(row, tp.colors, colors);
            }
            // Step 4: as wide as the list, as tall as the wrapped text.
            let w = self.ui.gameplay.elements[list].rect.w;
            let h = self.spewbox_row_height(row, w, &text);
            self.ui
                .gameplay
                .set_box(row, ac_ui::draw::Rect { x: 0, y: 0, w, h });
            // Step 5: a repeat of the top line replaces it.
            if self.spewbox.rows.first().is_some_and(|(_, t)| *t == text) {
                let (old, _) = self.spewbox.rows.remove(0);
                self.ui.gameplay.listbox_delete_item(&wp, list, old);
            }
            // Step 6: the newest on top.
            self.ui.gameplay.listbox_insert_item(&wp, list, row, 0);
            println!(
                "spew box: t={now:.3} row {row} on top ({} px): {text:?}",
                self.ui.gameplay.elements[row].rect.h
            );
            self.spewbox.rows.insert(0, (row, text));
            // Step 7: past the cap, the oldest goes.
            if self.spewbox.rows.len() > cap {
                if let Some((last, _)) = self.spewbox.rows.pop() {
                    self.ui.gameplay.listbox_delete_item(&wp, list, last);
                }
            }
        }
        // `ScrollToShow(0)` (`widgets.md` §4.3.1 items 2 and 6, item WG1): row 0's paper origin
        // `(0, 0)` through `SetScrollableXY` — when the list holds a row (an index outside it
        // does nothing, item 1).
        if !self.spewbox.rows.is_empty() {
            self.ui.gameplay.scroll_to_show_at(&wp, list, (0, 0));
        }
    }

    /// `ListenToElementMessage`: element message `0x10000003` from a row (its Message op,
    /// 5.0 s after it was made) deletes that row. Every other media message the gameplay
    /// tree broadcast has no listener here.
    pub fn spewbox_messages(&mut self) {
        let msgs = std::mem::take(&mut self.ui.gameplay.media_messages);
        let (Some(wp), Some(list)) = (self.ui.wprops, self.ui.index_of(SPEWBOX_LIST)) else {
            return;
        };
        let now = self.now();
        for (sender, id, msg) in msgs {
            if id != SPEWBOX_ROW || msg != ROW_EXPIRED {
                continue;
            }
            let Some(at) = self.spewbox.rows.iter().position(|(r, _)| *r == sender) else {
                continue;
            };
            let (row, text) = self.spewbox.rows.remove(at);
            self.ui.gameplay.listbox_delete_item(&wp, list, row);
            println!("spew box: t={now:.3} row {row} expired: {text:?}");
        }
    }

    /// `PostInit`'s cap: the list's `UI_SpewBox_MaxMessagesToDisplay` read as an int (a
    /// present property that fails to read → 1). Absent: §6.32 (iii) is UNKNOWN (the ctor
    /// never writes `+0x60C`); retail authors it, so no shipped path reaches the fallback.
    fn spewbox_cap(&self, list: usize) -> usize {
        let Some(name) = self.ui.mp.name_id(b"UI_SpewBox_MaxMessagesToDisplay") else {
            return usize::MAX;
        };
        match self.ui.gameplay.elements[list].inq_property(name) {
            Some(PropValue::Integer(v)) => *v as usize,
            Some(PropValue::Enum(v)) => *v as usize,
            Some(_) => 1,
            None => usize::MAX,
        }
    }

    /// Step 4's `ResizeTo(list width, row height)` → `RecalculateGlyphList` → `ResizeTo(
    /// list width, the Text's scrollable height)`: the lines the row's own style wraps
    /// the text into at its margins, times the font's pitch.
    fn spewbox_row_height(&mut self, row: usize, width: i32, text: &str) -> i32 {
        let style = {
            let ctx = ac_ui::draw::DrawCtx {
                origin: (0, 0),
                text_props: ac_ui::draw::TextProps::from_master(&self.ui.mp),
                strings: Some(&self.ui.strings),
                cell_chrome: None,
                scopes: &self.ui.scope_hosts,
                alpha_of: None,
            };
            ac_ui::draw::resolve_text_style(&ctx, &self.ui.gameplay.elements[row])
        };
        let authored = self.ui.gameplay.elements[row].rect.h;
        let Some(atlas) = style.font.and_then(|d| self.ui.font(d)) else {
            return authored;
        };
        let [ml, mr, _, _] = style.margins;
        let box_w = (width - ml - mr).max(1);
        let pitch = (atlas.font.max_char_height as i32).max(1);
        let spans = [(text.to_string(), 0u32)];
        let fb = ac_ui::text::fallback_for(&atlas, text, |d| self.ui.font(d));
        let glyphs = ac_ui::text::GlyphFonts::new(&atlas, fb.as_deref());
        let lines = ac_ui::text::span_lines(glyphs, &spans, box_w, !style.one_line).len() as i32;
        pitch * lines.max(1)
    }
}

//! Write-through (item DD1 stage 2, ADR 0013): a panel's writer computes what each of its
//! elements DISPLAYS and hands the list here, which writes it into the elements through
//! the marking setters — each marking as `ui/widgets.md` §3.1.2 states for that write.
//! An element holds what it displays, never gameplay state.

use ac_ui::binding::{BoundIcon, TextSpan};
use ac_ui::tree::UiManager;

/// One displayed value.
#[derive(Debug, Clone)]
pub enum Held {
    /// A Text's string (`SetText` → `MakeRootDirtyHere`); `None` takes the written text
    /// away, so the authored `entry` shows again.
    Text(Option<String>),
    /// A Text's coloured runs (`SetText` with a colour index → `MakeRootDirtyHere`).
    Spans(Option<Vec<TextSpan>>),
    /// A meter's `position` 0x69 (the whole box, every write); `None` removes it.
    Meter(Option<f32>),
    /// A content icon (`SetImageByDID` / `ClearImage` — the box, every time).
    Icon(Option<BoundIcon>),
    /// `SetState` on the one element (its §3.1.2 mark when an image is involved).
    State(u32),
    /// `UIElement::SetTooltip` + `SetMouseVisible(true)` on the one element — an
    /// `InfoRegion` ctor's pair on its row (`ui/panels.md` §6.2.5), run only *"when the
    /// text source answers"*: with no text neither call is made, so the request is
    /// written only for `Some` (item PN1). The setter is a no-op on an unchanged text
    /// (`framework.md` §3.19.7), so a re-run writes nothing.
    Tooltip(Option<String>),
}

/// Write each value into its element (`entry` is `UICore_Text_entry`'s property id).
pub fn apply(mgr: &mut UiManager, entry: u32, writes: Vec<(usize, Held)>) {
    for (i, w) in writes {
        match w {
            Held::Text(Some(t)) => mgr.set_text(i, entry, &t),
            Held::Text(None) => mgr.clear_prop_marked(i, entry),
            Held::Spans(s) => mgr.set_text_spans(i, s),
            Held::Meter(Some(p)) => mgr.set_meter_position(i, p),
            Held::Meter(None) => mgr.clear_prop_marked(i, ac_ui::draw::METER_POSITION),
            Held::Icon(ic) => mgr.set_content_icon(i, ic),
            Held::State(s) => mgr.set_state(i, s),
            Held::Tooltip(t) => {
                let answered = t.is_some();
                mgr.elements[i].set_tooltip(t);
                if answered {
                    mgr.elements[i].mouse_visible_req = true;
                }
            }
        }
    }
}

/// Push `h` for every element of the tree carrying `id`.
pub fn each_all(mgr: &UiManager, id: u32, h: Held, out: &mut Vec<(usize, Held)>) {
    for i in mgr.find_all(id) {
        out.push((i, h.clone()));
    }
}

/// Push `h` for every element of `root`'s subtree carrying `id`.
pub fn each(mgr: &UiManager, root: usize, id: u32, h: Held, out: &mut Vec<(usize, Held)>) {
    for i in mgr.find_all_in_subtree(root, id) {
        out.push((i, h.clone()));
    }
}

//! A ConfirmationTextInputDialog's field 0x2C — `editable`, `selectable`, `focus_on_show`,
//! `InputMapID` 9 (`ui/framework.md` §4.2.3) — as a `UIElement_Text` edit control
//! (`ui/widgets.md` §4.5.4): ONE body for both stages' type-5 dialogs, the keyboard panel's Save
//! As (items OQ1 / UIRES1 / TEXT2 / POP4) and the selection screen's delete confirmation (item
//! POP6). The field's text is the dialog's `typed` (0x9C on Done, §4.2.4); its edit members
//! are the owner's [`EditState`]. Keys reach it only while it holds the focus — focus GAIN
//! registers its character handler and maps 1 / 7 / 8, LOSS unregisters them and `Deselect`s
//! (§4.5.4 item 1); the focus is the dialog tree's while its root is active
//! ([`crate::play::rootactivation`]).

use crate::play::hud::UiEnv;
use ac_dat::keymap::ControlSpec;
use ac_dat::uilayout::PropValue;
use ac_ui::dialog::DialogFactory;
use ac_ui::edit::EditState;

/// The open dialog `ctx`'s field 0x2C, by tree index: the Text inside the well 0x1000047E
/// (`framework.md` §4.2.3; [`ac_ui::dialog::OpenDialog::text_field`]) — the type-5 root
/// shares the id, and a flat lookup focused the root, which swallowed every key (item DELF1).
pub fn field_of(dialogs: &DialogFactory, ctx: u32) -> Option<usize> {
    dialogs.open().find(|d| d.context == ctx)?.text_field()
}

/// The field holds its dialog tree's focus — the manager's, its root being active.
pub fn focused(dialogs: &DialogFactory, ctx: u32) -> bool {
    dialogs.open().find(|d| d.context == ctx).is_some_and(|d| {
        let f = d.text_field();
        f.is_some() && d.mgr.focus() == f
    })
}

/// The dialog's build: `focus_on_show` — the root's show walk runs before its children's, so
/// the field takes the manager's focus in the same walk (`framework.md` §3.14.1.1 item 5) —
/// and `SetData`'s `Activate` (+0xFC) of the field, which delegates to the dialog root, already
/// active (§4.2.4). Answers the field's edit members as its properties leave them.
pub fn shown(ui: &UiEnv, dialogs: &mut DialogFactory, ctx: u32) -> Option<EditState> {
    let f = field_of(dialogs, ctx)?;
    let d = dialogs.open_mut().find(|d| d.context == ctx)?;
    let edit = crate::play::textfield::authored_edit_state(&ui.mp, &d.mgr.elements[f]);
    d.mgr.set_focus(Some(f));
    Some(edit)
}

/// The field's bool property, by spelling (its `lose_focus_on_*` pair).
fn text_bool(ui: &UiEnv, dialogs: &DialogFactory, ctx: u32, f: usize, spelling: &[u8]) -> bool {
    let Some(d) = dialogs.open().find(|d| d.context == ctx) else {
        return false;
    };
    ui.mp
        .name_id(spelling)
        .and_then(|n| d.mgr.elements[f].inq_property(n).cloned())
        .is_some_and(|v| matches!(v, PropValue::Bool(true)))
}

/// What the keyboard needs from its owner: the live meta mode, Shift, the UI clock, and the
/// window the clipboard belongs to.
pub struct KeyCtx<'w> {
    pub meta: u32,
    pub shift: bool,
    pub now: f64,
    pub window: Option<&'w winit::window::Window>,
}

/// A key press on the field (`widgets.md` §4.5.4): `None` when the field does not hold the
/// focus — its maps and character handler are unregistered, the key is not its own. Else it is
/// matched against the Text's two input maps, `EditControls` (7) and `CopyAndPasteControls` (8)
/// of the live key map, and the action goes to `UIElement_Text::OnAction` over the field's line
/// records (the arrows, Home / End, Delete, Backspace, Return / Escape — `RelinquishFocus` only
/// with their `lose_focus_on_*` bit, never a dismissal, `framework.md` §4.2.6 — copy / cut /
/// paste); any other key's characters are `CharacterHandler`'s, at the caret. `Some(true)`: the
/// key was the field's (a release, too).
pub fn key(
    ui: &mut UiEnv,
    dialogs: &mut DialogFactory,
    ctx: u32,
    edit: &mut EditState,
    key: &winit::event::KeyEvent,
    kc: &KeyCtx,
) -> Option<bool> {
    let f = field_of(dialogs, ctx)?;
    if !focused(dialogs, ctx) {
        return None;
    }
    if key.state != winit::event::ElementState::Pressed {
        return Some(true);
    }
    let dik = match key.physical_key {
        winit::keyboard::PhysicalKey::Code(c) => crate::play::input::dik_of(c),
        _ => None,
    };
    // [DERIVED — as the creator's fields (item PS1): an OS auto-repeat is not a press, and
    // the type-4 actions' client-clock repeat (`framework.md` §3.11.7, item KR1) is not
    // run on this dialog's tree.]
    let hit = dik.filter(|_| !key.repeat).and_then(|d| {
        ac_ui::keymap::walk(
            &ui.keymap,
            &[
                ac_ui::edit::EDIT_CONTROLS,
                ac_ui::edit::COPY_AND_PASTE_CONTROLS,
            ],
            ControlSpec::new(0, 0, d),
            kc.meta,
            ac_ui::keymap::activation::DOWN,
            true,
        )
    });
    if let Some((_, id)) = hit {
        action(ui, dialogs, ctx, f, edit, id, kc);
    } else if let Some(t) = &key.text {
        for c in t.chars() {
            character(ui, dialogs, ctx, edit, c, kc.now);
        }
    }
    write(ui, dialogs, ctx, f, edit);
    Some(true)
}

/// `UIElement_Text::CharacterHandler(c)` on the field (§4.5.4 item 5): insert at the caret, a
/// band replaced, the field's refusals — a typed character and each pasted one (item 6) take
/// this one body. Then the insertion's `SetCursorPosition` → step 4, and step 5: a caret at the
/// glyph count → `ScrollToPosition(count)` (U187 → item UIRES1).
pub fn character(
    ui: &mut UiEnv,
    dialogs: &mut DialogFactory,
    ctx: u32,
    edit: &mut EditState,
    c: char,
    now: f64,
) {
    let reaches = edit.inserts(c).is_some();
    let Some(f) = field_of(dialogs, ctx) else {
        return;
    };
    if let Some(d) = dialogs.open_mut().find(|d| d.context == ctx) {
        let mut text = std::mem::take(&mut d.typed);
        edit.character_handler(&mut text, c, now);
        d.typed = text;
    }
    caret_moved(ui, dialogs, ctx, f, edit);
    if reaches {
        let caret = edit.cursor;
        if let Some(d) = dialogs.open_mut().find(|d| d.context == ctx) {
            let text = d.typed.clone();
            if caret == text.chars().count() {
                ui.text_scroll_to_position_in(&mut d.mgr, f, &text, caret);
            }
        }
    }
}

/// `SetCursorPosition` step 4 (`widgets.md` §4.5.4 item 4) on the field (U187 → item UIRES1): a
/// caret not in view → `ScrollToPosition(caret)` on the dialog's tree.
pub fn caret_moved(
    ui: &mut UiEnv,
    dialogs: &mut DialogFactory,
    ctx: u32,
    f: usize,
    edit: &EditState,
) {
    let caret = edit.cursor;
    let Some(d) = dialogs.open_mut().find(|d| d.context == ctx) else {
        return;
    };
    let text = d.typed.clone();
    if !ui.text_position_in_view_in(&mut d.mgr, f, &text, caret) {
        ui.text_scroll_to_position_in(&mut d.mgr, f, &text, caret);
    }
}

/// One pressed action on the field: `UIElement_Text::OnAction` (§4.5.4 item 2).
fn action(
    ui: &mut UiEnv,
    dialogs: &mut DialogFactory,
    ctx: u32,
    f: usize,
    edit: &mut EditState,
    id: u32,
    kc: &KeyCtx,
) {
    let lfa = text_bool(
        ui,
        dialogs,
        ctx,
        f,
        b"UICore_Text_lose_focus_on_acceptinput",
    );
    let lfe = text_bool(ui, dialogs, ctx, f, b"UICore_Text_lose_focus_on_escape");
    let Some(d) = dialogs.open().find(|d| d.context == ctx) else {
        return;
    };
    let Some((list, h_just, box_w)) = ui.text_glyph_lines_in(&d.mgr, f, &d.typed) else {
        return;
    };
    let lines = ac_ui::edit::Lines {
        list: &list,
        h_just,
        box_w,
    };
    let Some(d) = dialogs.open_mut().find(|d| d.context == ctx) else {
        return;
    };
    let mut text = std::mem::take(&mut d.typed);
    let mut pasted = None;
    use ac_ui::edit::ActionOutcome as O;
    match edit.on_action(id, &mut text, &lines, kc.shift, lfa, lfe, kc.now) {
        O::ToClipboard(clip) => {
            if let Some(w) = kc.window {
                crate::play::win32::send_string_to_clipboard(w, &clip);
            }
        }
        O::Paste => {
            let clip = kc
                .window
                .and_then(crate::play::win32::get_string_from_clipboard);
            if let Some(clip) = clip {
                pasted = edit.paste_begin(&mut text, &clip, kc.now);
            }
        }
        O::RelinquishFocus => {
            // Focus loss: `Deselect`, and no caret (§4.5.4 item 1).
            d.mgr.set_focus(None);
            d.mgr.set_text_look(f, None, None);
        }
        O::NotMine | O::Page(_) | O::Done => {}
    }
    d.typed = text;
    // Every arm ends in `SetCursorPosition` (item 3): its step 4, the in-view scroll.
    caret_moved(ui, dialogs, ctx, f, edit);
    // `Paste` (§4.5.4 item 6, item TEXT2): after `DeleteSelection`, each character
    // through `CharacterHandler` — the body a typed key takes; then the caret is
    // scrolled into view (item UIRES1).
    if let Some(p) = pasted {
        for c in p.chars() {
            character(ui, dialogs, ctx, edit, c, kc.now);
        }
        caret_moved(ui, dialogs, ctx, f, edit);
    }
}

/// The field's text into its entry property, and its band / caret into the draw while it holds
/// the focus.
pub fn write(ui: &UiEnv, dialogs: &mut DialogFactory, ctx: u32, f: usize, edit: &EditState) {
    let entry = ui.text_props().map(|t| t.entry);
    let is_focused = focused(dialogs, ctx);
    let Some(d) = dialogs.open_mut().find(|d| d.context == ctx) else {
        return;
    };
    if let Some(e) = entry {
        let t = d.typed.clone();
        d.mgr
            .set_prop_marked(f, e, PropValue::String(ac_types::cp1252::encode(&t)));
    }
    if is_focused {
        let caret = edit.caret_drawn(true, d.typed.chars().count());
        d.mgr.set_text_look(f, edit.selection(), caret);
    }
}

/// The field was the focus holder `old` of dialog `ctx` and lost it — another element's
/// `TakeFocus` (a Button's press, the message Text's), or its root's `Deactivate`: its 0x2F / 0
/// — `widgets.md` §4.5.4 item 1: `Deselect`, and no caret — the look the `RelinquishFocus` arm
/// leaves.
pub fn focus_lost(dialogs: &mut DialogFactory, ctx: u32, old: Option<usize>, edit: &mut EditState) {
    let Some(f) = field_of(dialogs, ctx) else {
        return;
    };
    if old != Some(f) {
        return;
    }
    edit.deselect();
    if let Some(d) = dialogs.open_mut().find(|d| d.context == ctx) {
        d.mgr.set_text_look(f, None, None);
    }
}

/// A right / middle press on the field (item POP3): `widgets.md` §4.5.4 item 9 step 1 —
/// `Scrollable::MouseDown`'s `TakeFocus` has no button test — then step 2 refuses every button
/// but `7`: the field takes the focus, the caret and band stay. Answers whether the press was on
/// the field.
pub fn focus_press(dialogs: &mut DialogFactory, ctx: u32, at: (i32, i32)) -> bool {
    let Some(f) = field_of(dialogs, ctx) else {
        return false;
    };
    let Some(d) = dialogs.open_mut().find(|d| d.context == ctx) else {
        return false;
    };
    let r = d.mgr.abs_rect(f);
    if !(at.0 >= r.x && at.1 >= r.y && at.0 < r.x + r.w && at.1 < r.y + r.h) {
        return false;
    }
    d.mgr.set_focus(Some(f));
    true
}

/// The field's mouse caret (`widgets.md` §4.5.4 items 9 / 10 / 12; item OQ1): a left press on
/// the field takes the focus and places the caret (`DeterminePositionFromXY`, the band's
/// anchor, the drag bit), a move extends the band while dragging, the release ends the drag.
/// Answers whether a press landed on the field. `(shift, now)`: Shift held, the UI clock.
pub(crate) fn mouse(
    ui: &mut UiEnv,
    dialogs: &mut DialogFactory,
    ctx: u32,
    edit: &mut EditState,
    at: (i32, i32),
    edge: crate::play::frontend::CaretEdge,
    (shift, now): (bool, f64),
) -> bool {
    use crate::play::frontend::CaretEdge as E;
    let Some(f) = field_of(dialogs, ctx) else {
        return false;
    };
    let Some(d) = dialogs.open_mut().find(|d| d.context == ctx) else {
        return false;
    };
    if edge == E::Down {
        let r = d.mgr.abs_rect(f);
        if !(at.0 >= r.x && at.1 >= r.y && at.0 < r.x + r.w && at.1 < r.y + r.h) {
            return false;
        }
        d.mgr.set_focus(Some(f));
    } else if !edit.dragging {
        return false;
    }
    let Some(d) = dialogs.open().find(|d| d.context == ctx) else {
        return false;
    };
    let pos = ui.text_position_from_xy_in(&d.mgr, f, &d.typed, at.0, at.1);
    let count = d.typed.chars().count();
    match (edge, pos) {
        (E::Down, Some(p)) => {
            edit.mouse_down(p, shift, count, now);
        }
        (E::Move, Some(p)) => {
            edit.mouse_move(p, shift, count, now);
        }
        (E::Up, p) => {
            edit.mouse_up(p, shift, count, now);
        }
        _ => {}
    }
    // Each edge's `SetCursorPosition` → step 4 (item UIRES1).
    caret_moved(ui, dialogs, ctx, f, edit);
    write(ui, dialogs, ctx, f, edit);
    edge == E::Down
}

/// The UI tick's half for the field (§4.5.2 item 6, §4.5.4 item 1): `Global_Loop` while it
/// holds the focus, its band and caret to `DrawSelf`.
pub fn tick(dialogs: &mut DialogFactory, ctx: u32, edit: &mut EditState, now: f64, period: f64) {
    let Some(f) = field_of(dialogs, ctx) else {
        return;
    };
    if !focused(dialogs, ctx) {
        return;
    }
    let Some(d) = dialogs.open_mut().find(|d| d.context == ctx) else {
        return;
    };
    edit.global_loop(now, period, true);
    let (sel, car) = (
        edit.selection(),
        edit.caret_drawn(true, d.typed.chars().count()),
    );
    let el = &d.mgr.elements[f];
    if el.selection != sel || el.caret != car {
        d.mgr.set_text_look(f, sel, car);
    }
}

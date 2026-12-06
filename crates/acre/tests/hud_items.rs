//! A1 interaction gate: item selection, the split-stack strip
//! (`panels.md` §6.18) and the engine dialog layer (`framework.md` §4.2 +
//! `panels.md` §6.19), over the REAL DAT trees. Structural + behavioural,
//! no pixels.
//!
//! Needs the real interface DAT; with `$AC_INSTALL` unset it skips.

use ac_dat::stringtable::StringTable;
use ac_dat::uilayout::{LayoutDesc, MasterProperty, PropValue};
use ac_dat::Container;
use ac_types::DataId;
use ac_ui::binding::{Bindings, GridCell, IconLayers, MeterValue};
use ac_ui::dialog::{DialogFactory, DialogRequest, DialogResult};
use ac_ui::draw::{CellChrome, StringTables};
use ac_ui::input::{self, never_punched, Button, InputProps, Mouse, Notice, Timing};
use ac_ui::layout::Rect;
use ac_ui::panels;
use ac_ui::resolve::LayoutSet;
use ac_ui::tree::{UiManager, Widget};
use acre::panels::split::{self, SplitStrip};

const GAMEPLAY_LAYOUT: u32 = 0x2100_0005;
const GAMEPLAY_ROOT: u32 = 0x1000_0495;
/// The ItemSlot layout and the standard 32×32 cell root (`widgets.md` §4.2).
const ITEMSLOT_LAYOUT: u32 = 0x2100_0037;
const ITEMSLOT_STANDARD: u32 = 0x1000_033A;
/// `m_elem_Icon_Selected` and the frame it draws (§4.2's cell-anatomy table).
const CELL_SELECTED_MEDIA: u32 = 0x0600_4D09;
/// The UI string table (`panels.md` §7: table enum 0x10000001).
const UI_TABLE: u32 = 0x2300_0001;

struct Dat {
    mp: MasterProperty,
    set: LayoutSet,
    strings: StringTables,
}

fn load() -> Option<Dat> {
    let install = std::env::var("AC_INSTALL").ok()?;
    let install = std::path::Path::new(&install);
    let mut portal = Container::open(&install.join("client_portal.dat")).ok()?;
    let mut local = Container::open(&install.join("client_local_English.dat")).ok()?;
    let mp_entry = portal.lookup(DataId(0x3900_0001)).ok()??;
    let mp = MasterProperty::parse(&portal.read(&mp_entry).ok()?).ok()?;
    let mut set = LayoutSet::new();
    let mut strings = StringTables::new();
    for e in &local.entries().ok()? {
        let raw = e.id.raw();
        if (0x2100_0000..=0x21FF_FFFF).contains(&raw) {
            let bytes = local.read(e).ok()?;
            if let Ok(ld) = LayoutDesc::parse(&bytes, &mp) {
                set.insert(raw, ld);
            }
        } else if (0x2300_0000..=0x24FF_FFFF).contains(&raw) {
            let bytes = local.read(e).ok()?;
            if let Ok(st) = StringTable::parse(&bytes) {
                strings.insert(raw, st);
            }
        }
    }
    Some(Dat { mp, set, strings })
}

fn build(dat: &Dat) -> (UiManager, usize) {
    let mut mgr = UiManager::new();
    mgr.register_engine_widgets();
    panels::register_game_widgets(&mut mgr);
    let root = mgr
        .create_root_by_did(&dat.set, GAMEPLAY_LAYOUT, GAMEPLAY_ROOT)
        .expect("classic_gameplay builds");
    // As acre stands the tree up: the DAT's own `UICore_Element_hide`
    // defaults (which hide the selected-object meters over the strip), and
    // the 3D window's subtree.
    if let Some(hide) = dat.mp.name_id(b"UICore_Element_hide") {
        for i in 0..mgr.elements.len() {
            if matches!(
                mgr.elements[i].inq_property(hide),
                Some(PropValue::Bool(true))
            ) {
                mgr.set_visible(i, false);
            }
        }
    }
    if let Some(i) = mgr.get_element(0x1000_049A) {
        mgr.set_visible(i, false);
    }
    (mgr, root)
}

/// One item cell's bound object list, as the client's own bindings supply it.
struct Cells(Vec<GridCell>);

impl Bindings for Cells {
    fn meter(&self, _: u32) -> Option<MeterValue> {
        None
    }
    fn text(&self, _: u32) -> Option<String> {
        None
    }
    fn grid(&self, _: u32) -> Vec<GridCell> {
        self.0.clone()
    }
}

// --- §6.18: the strip is authored where the spec says, and its widgets are
// the ones §6.18/§4.8 name -------------------------------------------------

#[test]
fn the_split_strip_is_the_toolbars_own_entry_box_and_horizontal_slider() {
    let Some(dat) = load() else {
        eprintln!("AC_INSTALL unset — skipping the split-strip gate");
        return;
    };
    let (mgr, _) = build(&dat);
    let props = InputProps::from_master(&dat.mp);

    // §6.18's anatomy: inside the selected-object Field 0x1000019E at
    // (78,27) 140×31, the entry box at (0,13) 50×14 and the slider at
    // (50,13) 90×14.
    let field = mgr
        .get_element(panels::toolbar::SEL_FIELD)
        .expect("the selected-object field");
    let entry = mgr
        .get_element(panels::toolbar::STACK_ENTRY)
        .expect("the stack-size entry box");
    let slider = mgr
        .get_element(panels::toolbar::STACK_SLIDER)
        .expect("the stack-size slider");
    assert_eq!(
        mgr.elements[field].rect,
        Rect {
            x: 78,
            y: 27,
            w: 140,
            h: 31
        }
    );
    assert_eq!(
        mgr.elements[entry].rect,
        Rect {
            x: 0,
            y: 13,
            w: 50,
            h: 14
        }
    );
    assert_eq!(
        mgr.elements[slider].rect,
        Rect {
            x: 50,
            y: 13,
            w: 90,
            h: 14
        }
    );
    assert_eq!(mgr.elements[entry].parent, Some(field));
    assert_eq!(mgr.elements[slider].parent, Some(field));

    // The entry box is an editable one-line Text with the §6.18 flags; the
    // slider is an engine Scrollbar (0x0B), horizontal + move-to-touched.
    let bool_prop = |i: usize, name: &[u8]| {
        dat.mp
            .name_id(name)
            .and_then(|p| mgr.elements[i].inq_property(p))
            .is_some_and(|v| matches!(v, PropValue::Bool(true)))
    };
    assert!(bool_prop(entry, b"UICore_Text_editable"));
    assert!(bool_prop(entry, b"UICore_Text_lose_focus_on_acceptinput"));
    assert!(bool_prop(
        entry,
        b"UICore_Text_select_all_on_gainfocus_mousedown"
    ));
    assert_eq!(mgr.elements[slider].widget, Widget::Scrollbar);
    assert!(bool_prop(slider, b"UICore_Scrollbar_horizontal"));
    assert!(bool_prop(
        slider,
        b"UICore_Scrollbar_move_to_touched_position"
    ));

    // §4.8's fixed child contract: child 1 the thumb (16×14), child 4 the
    // horizontal track (90×14); no end buttons, so the scrolling area is the
    // whole box and `active = 90 − 16`.
    let g = input::scroll_geometry(&mgr, slider, &props.scroll).expect("the slider's geometry");
    assert!(g.horizontal);
    assert_eq!((g.area_start, g.area_len), (0, 90));
    assert_eq!(g.thumb_len, 16);
    assert_eq!(g.active, 74);

    // The floaty toolbar (0x21000070) has NO selected-object subtree — in
    // floaty mode stacks always drag whole (§6.18's last anatomy line).
    let mut floaty = UiManager::new();
    floaty.register_engine_widgets();
    panels::register_game_widgets(&mut floaty);
    if floaty
        .create_root_by_did(&dat.set, 0x2100_0070, 0x1000_05E9)
        .is_ok()
    {
        assert!(
            floaty.get_element(panels::toolbar::STACK_ENTRY).is_none()
                && floaty.get_element(panels::toolbar::STACK_SLIDER).is_none(),
            "the floaty toolbar carries no split strip"
        );
    }
}

#[test]
fn a_press_on_the_slider_jumps_the_thumb_and_broadcasts_the_per_mille_param() {
    let Some(dat) = load() else {
        eprintln!("AC_INSTALL unset — skipping the slider gate");
        return;
    };
    let (mut mgr, root) = build(&dat);
    let props = InputProps::from_master(&dat.mp);
    mgr.set_display(800, 600);
    let slider = mgr.get_element(panels::toolbar::STACK_SLIDER).unwrap();
    let bar = mgr.abs_rect(slider);

    // §4.8's `move_to_touched_position`: a press anywhere on the bar first
    // jumps there (`PointToPosition`), broadcasting message 0xA with
    // `trunc(p·1000)` — the A·R12 per-mille correction.
    let mut mouse = Mouse::new(Timing::default());
    let at = (bar.x + 45, bar.y + 7);
    mouse.moved(&mut mgr, root, at.0, at.1, false, &props, &never_punched);
    let n = mouse.press(&mut mgr, root, Button::Left, 10, &props, &never_punched);
    let param = n.iter().find_map(|x| match x {
        Notice::Scrolled { element, param, .. } if *element == slider => Some(*param),
        _ => None,
    });
    // `off = (45 − 0) − 8 = 37`, clamped to [0, 73], `p = 37/73`.
    let want = ((37.0f32 / 73.0) * 1000.0) as u32;
    assert_eq!(param, Some(want), "the 0xA broadcast is per-mille");

    // `UpdateLayout` placed the thumb at `trunc(p · active)`.
    let g = input::scroll_geometry(&mgr, slider, &props.scroll).unwrap();
    let thumb = mgr.elements[g.thumb].rect;
    assert_eq!(thumb.x, ((37.0f32 / 73.0) * 74.0) as i32);

    // §6.18's slider law over that param: `splitSize = clamp(1 +
    // trunc(param · max / 1000), 1, max)`.
    let mut strip = SplitStrip::on_selection_changed(40, false, 0);
    strip.on_slider(param.unwrap());
    assert_eq!(strip.split_size, 1 + (u64::from(want) * 40 / 1000) as u32);

    // A release ends the drag.
    mouse.release(&mut mgr, root, Button::Left, 20, &props, &never_punched);
}

// --- §4.2: the cell selection frame and the shared cell geometry ----------

#[test]
fn the_cell_selection_frame_is_the_itemslots_own_media_and_follows_the_selection() {
    let Some(dat) = load() else {
        eprintln!("AC_INSTALL unset — skipping the cell-selection gate");
        return;
    };
    // §4.2's cell anatomy: `m_elem_Icon_Selected` 0x10000342 carries the
    // selection frame 0x6004D09 (draw-mode word 3 → 4Alpha over the icon).
    let mut cell = UiManager::new();
    cell.register_engine_widgets();
    panels::register_game_widgets(&mut cell);
    cell.create_root_by_did(&dat.set, ITEMSLOT_LAYOUT, ITEMSLOT_STANDARD)
        .expect("the standard 32x32 cell root builds");
    let sel = cell
        .get_element(ac_ui::draw::CELL_SELECTED)
        .expect("m_elem_Icon_Selected");
    let media = cell.elements[sel]
        .desc
        .base
        .media
        .first()
        .expect("the frame's media");
    match media {
        ac_dat::uilayout::MediaDesc::Image { surface, draw_mode } => {
            assert_eq!(*surface, CELL_SELECTED_MEDIA);
            assert_eq!(*draw_mode, 3, "the cutout frame draws 4Alpha OVER (A·R10)");
        }
        other => panic!("unexpected selection media {other:?}"),
    }

    // The draw walk emits the frame for the SELECTED cell and no other.
    let (mgr, _) = build(&dat);
    let list = mgr
        .get_element(panels::inventory::CONTENTS_LIST)
        .expect("the wide pack grid");
    let chrome = CellChrome {
        open_container: None,
        ghost: None,
        trade_mark: None,
        sell_mark: None,
        cooldown_pies: [None; 10],
        selected_under: None,
        tooltip_root: 0,
        tooltip_layout: 0,
        bg: 0x0600_4D20,
        w: 32,
        h: 32,
        inset: Rect {
            x: 0,
            y: 0,
            w: 32,
            h: 32,
        },
        shortcut_overlays: [0; ac_ui::draw::SHORTCUT_SLOTS],
        shortcut_empty: [0; ac_ui::draw::SHORTCUT_SLOTS],
        shortcut_ghosted: [0; ac_ui::draw::SHORTCUT_SLOTS],
        quantity: None,
        selected: CELL_SELECTED_MEDIA,
        selected_rect: Rect {
            x: 0,
            y: 0,
            w: 32,
            h: 32,
        },
        root_media: 0,
        root_draw_mode: 1,
        label: None,
        at_least_one_empty: false,
        capacity: None,
        structure: None,
        drag_accept: ac_ui::draw::DragAcceptArt::default(),
    };
    let cells = Cells(vec![
        GridCell {
            open: false,
            trade: false,
            sell: false,
            cooldown: 0,
            icon: Some(0x0600_0001),
            badge: None,
            highlight: false,
            layers: IconLayers::default().into(),
            shortcut: None,
            shortcut_ghosted: false,
            capacity: None,
            structure: None,
            waiting: false,
        },
        GridCell {
            open: false,
            trade: false,
            sell: false,
            cooldown: 0,
            icon: Some(0x0600_0002),
            badge: None,
            highlight: true,
            layers: IconLayers::default().into(),
            shortcut: None,
            shortcut_ghosted: false,
            capacity: None,
            structure: None,
            waiting: false,
        },
    ]);
    let cell_chrome = |id: u32| (id == panels::inventory::CONTENTS_LIST).then_some(chrome);
    let ctx = ac_ui::draw::DrawCtx {
        cell_chrome: Some(&cell_chrome),
        ..Default::default()
    };
    let items = ac_ui::draw::build_draw_list(&mgr, list, &cells, &ctx);
    let frames: Vec<Rect> = items
        .iter()
        .filter_map(|it| match it {
            ac_ui::draw::DrawItem::Overlay { rect, surface, .. }
                if *surface == CELL_SELECTED_MEDIA =>
            {
                Some(*rect)
            }
            _ => None,
        })
        .collect();
    assert_eq!(frames.len(), 1, "exactly the selected cell wears the frame");

    // …and it sits on cell 1's own rect — the SAME geometry a hit test uses.
    // The draw walk started at the list, so its items are in the list's own
    // parent-relative space; the geometry helper is handed the same box.
    let rects =
        ac_ui::draw::item_cell_rects(&mgr.elements[list], mgr.elements[list].rect, chrome, 2);
    let cell1 = rects.iter().find(|(i, _)| *i == 1).map(|(_, r)| *r);
    assert_eq!(Some(frames[0]), cell1);
    // Every cell is the ItemSlot root's own size, laid out inside the list.
    assert!(rects.iter().all(|(_, r)| r.w == 32 && r.h == 32));
}

// --- §4.2 + §4.5: the engine dialog layer --------------------------------

#[test]
fn the_confirmation_dialog_builds_from_the_engine_layout_by_type() {
    let Some(dat) = load() else {
        eprintln!("AC_INSTALL unset — skipping the dialog gate");
        return;
    };
    // §4.2.2's type table over the ONE engine layout 0x2100003C.
    assert_eq!(ac_ui::dialog::element_for_type(1), Some(0x15));
    assert_eq!(ac_ui::dialog::element_for_type(5), Some(0x2C));
    assert_eq!(ac_ui::dialog::element_for_type(8), None);

    let mut f = DialogFactory::new();
    let text = dat
        .strings
        .get_named(UI_TABLE, "ID_Client_EndCharacterSessionConfirm")
        .map(|e| e.render(|_| None).replace("\\n", "\n"))
        .expect("the logout confirm string");
    assert!(text.contains("Are you sure?"));

    // §6.19's logout request: {type 1, queue 1 (non-queued), text}, NOT modal.
    let ctx = f
        .make(
            &dat.set,
            (800, 600),
            DialogRequest::confirmation(text.clone()).queued_on(ac_ui::dialog::NON_QUEUED),
        )
        .expect("the logout dialog builds");
    assert!(f.any_open() && !f.modal_open());
    let d = f.topmost().expect("open");
    assert_eq!(d.context, ctx);

    // §4.2.3's body plan: the full-screen root, the 400-wide box, the
    // message Text, and the family's two buttons.
    assert_eq!(
        d.mgr.elements[d.root].rect,
        Rect {
            x: 0,
            y: 0,
            w: 800,
            h: 600
        }
    );
    let bx = d.box_rect();
    assert_eq!((bx.w, bx.h), (400, 95));
    for id in [
        ac_ui::dialog::TEXT,
        ac_ui::dialog::YES_BUTTON,
        ac_ui::dialog::NO_BUTTON,
    ] {
        assert!(d.mgr.get_element(id).is_some(), "{id:#x} is in the dialog");
    }
    // The buttons are the shared 80×32 template (§4.2.3).
    for id in [ac_ui::dialog::YES_BUTTON, ac_ui::dialog::NO_BUTTON] {
        let r = d.mgr.elements[d.mgr.get_element(id).unwrap()].rect;
        assert_eq!((r.w, r.h), (80, 32));
    }
    // Their DEFAULT labels come from string table 0x23000001 through the
    // DAT's own `UICore_Text_entry` — the request overrides neither.
    let entry = dat.mp.name_id(b"UICore_Text_entry").unwrap();
    let label = |id: u32| {
        let i = d.mgr.get_element(id).unwrap();
        match d.mgr.elements[i].inq_property(entry) {
            Some(PropValue::StringInfo(si)) => dat.strings.resolve(si.table_id, si.string_id),
            _ => None,
        }
    };
    assert_eq!(label(ac_ui::dialog::YES_BUTTON).as_deref(), Some("Yes"));
    assert_eq!(label(ac_ui::dialog::NO_BUTTON).as_deref(), Some("No"));

    // The message text binds through the dialog's own source, not the DAT.
    assert_eq!(d.bindings().text(ac_ui::dialog::TEXT), Some(text));

    // §4.2.3's centring: the box re-centres on the display.
    for d in f.open_mut() {
        d.update_size_and_position(&|_, _| 0);
    }
    let bx = f.topmost().unwrap().box_rect();
    assert_eq!((bx.x, bx.y), ((800 - bx.w) / 2, (600 - bx.h) / 2));
    // A click on Yes is the 0x92 result; the close hands it back.
    let d = f.topmost().unwrap();
    let yes = d
        .mgr
        .abs_rect(d.mgr.get_element(ac_ui::dialog::YES_BUTTON).unwrap());
    assert_eq!(
        d.button_at(yes.x + 4, yes.y + 4),
        Some(ac_ui::dialog::YES_BUTTON)
    );
    assert!(d.box_contains(yes.x + 4, yes.y + 4));
    assert!(!d.box_contains(2, 2), "a click outside the box misses it");
    let (req, res) = f
        .close(&dat.set, (800, 600), ctx, DialogResult::Yes)
        .expect("the close returns the request + result");
    assert_eq!(req.dialog_type, ac_ui::dialog::TYPE_CONFIRMATION);
    assert_eq!(res, DialogResult::Yes);
    assert!(!f.any_open());
}

#[test]
fn the_factory_queues_by_queue_id_and_topmost_jumps_the_line() {
    let Some(dat) = load() else {
        eprintln!("AC_INSTALL unset — skipping the dialog-queue gate");
        return;
    };
    let mut f = DialogFactory::new();
    // Queue 0 is rejected (§4.2.2).
    assert!(f
        .make(
            &dat.set,
            (800, 600),
            DialogRequest::confirmation("no").queued_on(0)
        )
        .is_err());
    // The default queue 2 holds ONE open dialog; a second request waits.
    let a = f
        .make(&dat.set, (800, 600), DialogRequest::confirmation("first"))
        .unwrap();
    f.make(&dat.set, (800, 600), DialogRequest::confirmation("second"))
        .unwrap();
    assert_eq!(f.open().count(), 1);
    assert_eq!(f.pending(), 1);
    assert_eq!(f.topmost().map(|d| d.request.text.as_str()), Some("first"));
    // Closing the open one opens the queue head (`OpenNextDialog`).
    f.close(&dat.set, (800, 600), a, DialogResult::No).unwrap();
    assert_eq!(f.topmost().map(|d| d.request.text.as_str()), Some("second"));
    assert_eq!(f.pending(), 0);
    // `topmost` closes the current one and re-inserts it at the queue HEAD.
    let mut jump = DialogRequest::confirmation("urgent");
    jump.topmost = true;
    f.make(&dat.set, (800, 600), jump).unwrap();
    assert_eq!(f.topmost().map(|d| d.request.text.as_str()), Some("urgent"));
    assert_eq!(f.pending(), 1);
    // A queue-1 request always opens at once, beside the queued one.
    f.make(
        &dat.set,
        (800, 600),
        DialogRequest::confirmation("logout").queued_on(ac_ui::dialog::NON_QUEUED),
    )
    .unwrap();
    assert_eq!(f.open().count(), 2);
    assert_eq!(f.topmost().map(|d| d.request.text.as_str()), Some("logout"));
    // The modal law is a property of the REQUEST, and only a modal dialog
    // reports it (§4.2.1).
    assert!(!f.modal_open());
    f.make(
        &dat.set,
        (800, 600),
        DialogRequest::confirmation("modal").queued_on(7).modal(),
    )
    .unwrap();
    assert!(f.modal_open());
}

#[test]
fn the_split_consumption_law_picks_the_sender() {
    // §6.18's consumption law, over the real strip values a live stack gives.
    let mut strip = SplitStrip::on_selection_changed(40, false, 0);
    let sel = Some(0x8000_0001);
    assert!(strip.shown && strip.split_size == 40);
    // The full stack is a plain put / drop.
    assert_eq!(
        split::place_in_container(&strip, sel, 0x8000_0001, 0x5000_0001, 0).name(),
        "PutItemInContainer"
    );
    assert_eq!(
        split::place_in_3d(&strip, sel, 0x8000_0001).name(),
        "DropItem"
    );
    // A partial one splits, both ways.
    strip.on_entry_commit("5");
    assert_eq!(
        split::place_in_container(&strip, sel, 0x8000_0001, 0x5000_0001, 0).name(),
        "StackableSplitToContainer"
    );
    assert_eq!(
        split::place_in_3d(&strip, sel, 0x8000_0001).name(),
        "StackableSplitTo3D"
    );
    // A NON-selected object ignores the strip entirely.
    assert_eq!(
        split::place_in_3d(&strip, sel, 0x8000_0002).name(),
        "DropItem"
    );
}

// --- A2 / A4: the drop matrix's DAT premises and the login container order ---

/// `ui/panels.md` §6.20.4's 24-row slot table is not a name-to-name join any
/// more — every element id in it must be a real child of `classic_paperdoll`
/// in this DAT set (the spec's own `[D4]`), and the wide pack grid must offer
/// a trailing EMPTY cell for a drop to land on (`widgets.md` §4.2's growth
/// rule, `UI_ItemList_AtLeastOneEmptySlot`).
#[test]
fn the_paperdoll_slot_table_is_real_and_the_pack_grid_keeps_a_trailing_empty() {
    let Some(dat) = load() else {
        eprintln!("AC_INSTALL unset — skipping");
        return;
    };
    let (mgr, _) = build(&dat);
    // [D4]: all 24 ids resolve in the live tree.
    for s in acre::panels::drop::PAPERDOLL_SLOTS {
        assert!(
            mgr.get_element(s.element).is_some(),
            "paperdoll slot {:#010X} is not in classic_gameplay",
            s.element
        );
        assert_ne!(s.mask, 0, "slot {:#010X} has an empty mask", s.element);
    }
    // The two §6.20.4 corrections to the earlier DERIVED join.
    let by = |el: u32| {
        acre::panels::drop::paperdoll_slot(el)
            .map(|s| s.mask)
            .unwrap()
    };
    assert_eq!(
        by(0x1000_01DF),
        0x0350_0000,
        "the main hand is the whole ready band"
    );
    assert_eq!(by(0x1000_01E2), 0x2, "shirt is one bit");
    assert_eq!(by(0x1000_01E3), 0x40, "pants is one bit");

    // §4.2's growth rule, and the real premise behind "a drop onto an EMPTY
    // pack slot lands": the wide pack grid is not growable at all — it
    // authors `UI_ItemList_FixedListSize` **102** (17 rows of 6), so the
    // vacant cells a drop targets are already there, padded by
    // `UpdateFixedSlots`. `UI_ItemList_AtLeastOneEmptySlot` is declared by the
    // DAT and authored FALSE everywhere in classic_gameplay, so the growth
    // rule is implemented and dormant rather than load-bearing here.
    let fixed_prop = dat
        .mp
        .name_id(b"UI_ItemList_FixedListSize")
        .expect("the DAT declares UI_ItemList_FixedListSize");
    let empty_prop = dat
        .mp
        .name_id(b"UI_ItemList_AtLeastOneEmptySlot")
        .expect("the DAT declares UI_ItemList_AtLeastOneEmptySlot");
    let grid = mgr
        .get_element(panels::inventory::CONTENTS_LIST)
        .expect("the wide pack grid");
    assert!(
        matches!(
            mgr.elements[grid].inq_property(fixed_prop),
            Some(PropValue::Integer(102))
        ),
        "the pack grid is a FIXED 102-cell list, which is where its empty          drop targets come from"
    );
    // …and several GROWABLE lists (FixedListSize −1) do author it true, so
    // the rule is live, not decorative. `widgets.md` §4.2 "`UpdateEmptySlots`
    // exactly" (A·R289) item 2: the flag is read on the single-row arm ONLY
    // (`UICore_ListBox_max_columns` == −1), so that is the list to ask.
    let max_columns_prop = dat
        .mp
        .name_id(b"UICore_ListBox_max_columns")
        .expect("the DAT declares UICore_ListBox_max_columns");
    let growable_with_flag = mgr
        .elements
        .iter()
        .find(|e| {
            matches!(e.inq_property(empty_prop), Some(PropValue::Bool(true)))
                && matches!(e.inq_property(fixed_prop), Some(PropValue::Integer(v)) if (*v as i32) < 0)
                && matches!(
                    e.inq_property(max_columns_prop),
                    Some(PropValue::Integer(v)) | Some(PropValue::Enum(v)) if *v as i32 == -1
                )
        })
        .expect("classic_gameplay has a growable list authoring AtLeastOneEmptySlot");
    let chrome = |at_least_one_empty| CellChrome {
        open_container: None,
        ghost: None,
        trade_mark: None,
        sell_mark: None,
        cooldown_pies: [None; 10],
        selected_under: None,
        tooltip_root: 0,
        tooltip_layout: 0,
        bg: 0x0600_4D20,
        w: 32,
        h: 32,
        inset: Rect {
            x: 0,
            y: 0,
            w: 32,
            h: 32,
        },
        shortcut_overlays: [0; ac_ui::draw::SHORTCUT_SLOTS],
        shortcut_empty: [0; ac_ui::draw::SHORTCUT_SLOTS],
        shortcut_ghosted: [0; ac_ui::draw::SHORTCUT_SLOTS],
        quantity: None,
        selected: CELL_SELECTED_MEDIA,
        selected_rect: Rect {
            x: 0,
            y: 0,
            w: 32,
            h: 32,
        },
        root_media: 0,
        root_draw_mode: 1,
        label: None,
        at_least_one_empty,
        capacity: None,
        structure: None,
        drag_accept: ac_ui::draw::DragAcceptArt::default(),
    };
    // The fixed list pads to its authored N whatever is bound.
    assert_eq!(
        ac_ui::draw::cell_count(&mgr.elements[grid], chrome(false), 3),
        102
    );
    // A growable single-row strip is padded to its own width in cells, and
    // keeps one trailing empty when the flag is set — the vacant cell a drop
    // lands on at the end. §4.2 (A·R289) item 2, with `W` the list's current
    // width and `c` the cell width: "a strip holding `k` items [ends] at
    // `max(⌊W / c⌋, k + 1)` with the at-least-one flag (`max(⌊W / c⌋, k)`
    // without)".
    let strip = (growable_with_flag.rect.w / 32) as usize;
    assert!(strip > 0, "the strip is at least one 32-px cell wide");
    let count = |flag, k| ac_ui::draw::cell_count(growable_with_flag, chrome(flag), k);
    // A strip that is not full is its width in cells, flag or no flag…
    for k in [0, 3.min(strip - 1), strip - 1] {
        assert_eq!(count(false, k), strip.max(k), "k = {k}, no flag");
        assert_eq!(count(true, k), strip.max(k + 1), "k = {k}, flag");
        assert_eq!(count(true, k), strip, "k = {k}: padding IS the empty cell");
    }
    // …and a full or overfull one grows by exactly the one trailing empty.
    for k in [strip, strip + 2] {
        assert_eq!(count(false, k), k, "k = {k}, no flag");
        assert_eq!(count(true, k), k + 1, "k = {k}, flag");
    }
}

/// A·R16 / `world/inventory.md` §3.11.1: **the player's own pack order is the
/// login blob's list, verbatim.** This is the half that makes the claim true
/// of OUR client rather than of the server's create order — the model files
/// the `0x0013` `ContentProfile` run in wire order, splitting on
/// `container_properties`, and a later create does not re-order it.
#[test]
fn the_login_blob_files_the_pack_in_wire_order() {
    use ac_inventory::InventoryModel;

    const ME: u32 = 0x5000_0000;
    let mut model = InventoryModel::new(ME);
    // The player has to exist for the blob's list to file under it.
    let create = ac_proto::objects::ObjectCreate {
        gid: ac_types::ObjectId(ME),
        obj_desc: Default::default(),
        physics: Default::default(),
        weenie: Default::default(),
    };
    model.apply(&ac_proto::objects::ObjectMessage::ObjectCreate(Box::new(
        create,
    )));

    // The blob's own order: three main-pack items, then two side packs —
    // exactly the shape §3.11.1's census reports (main-pack entries first,
    // the container entries after them).
    let wire = [(0xA1, 0), (0xA2, 0), (0xA3, 0), (0xB1, 1), (0xB2, 2)];
    assert!(model.handle_player_description(ME, wire.iter().copied()));
    let me = model.get(ME).expect("the player");
    assert_eq!(
        me.items,
        vec![0xA1, 0xA2, 0xA3],
        "the items list is the blob's order, index for index"
    );
    assert_eq!(
        me.containers,
        vec![0xB1, 0xB2],
        "container_properties != 0 files into the containers list"
    );

    // A REVERSED blob is drawn reversed — the client has no ordering policy
    // to disagree with (§3.11.1's "consequence for parity").
    let reversed: Vec<(u32, u32)> = wire.iter().rev().copied().collect();
    model.handle_player_description(ME, reversed);
    assert_eq!(model.get(ME).unwrap().items, vec![0xA3, 0xA2, 0xA1]);

    // …and the blob must file even when it arrives BEFORE the player's own
    // `0xF745` — which is what ace-vanilla actually does. Filing it into the
    // null weenie and letting the create promote it is the only thing that
    // keeps the server's order; bailing loses it entirely and the pack ends up
    // in create arrival order.
    let mut early = InventoryModel::new(ME);
    assert!(early.handle_player_description(ME, wire.iter().copied()));
    assert!(
        early.get(ME).is_none(),
        "the player has not been created yet"
    );
    let create = ac_proto::objects::ObjectCreate {
        gid: ac_types::ObjectId(ME),
        obj_desc: Default::default(),
        physics: Default::default(),
        weenie: Default::default(),
    };
    early.apply(&ac_proto::objects::ObjectMessage::ObjectCreate(Box::new(
        create,
    )));
    assert_eq!(
        early.get(ME).expect("the player now exists").items,
        vec![0xA1, 0xA2, 0xA3],
        "the create promotes the blob's order verbatim"
    );
    assert_eq!(early.get(ME).unwrap().containers, vec![0xB1, 0xB2]);
}

/// **`world/inventory.md` §3.14.5c's `_invPlacement`, over the real message paths.**
///
/// The order is the whole content of that list — it is what `GetObjectAtLocation`
/// walks, and it is the ONLY thing that decides between two qualifying worn pieces.
/// The unit tests in `ac-inventory` seed it directly; this drives the two writers the
/// live client actually uses, because a list that is never populated turns
/// `AutoWearIsLegal` into a silent refusal of everything and no fixture that seeds it
/// by hand can see that:
///
/// - the login `0x0013` blob's trailing list, unpacked with `InsertTail` — **wire
///   order, oldest first**;
/// - `SetPlayerWieldLocation` on every wield answered afterwards, which **removes**
///   the item's old entry and inserts the new one at the **HEAD**.
#[test]
fn the_placement_list_is_wire_order_with_every_later_wield_at_the_head() {
    use ac_inventory::InventoryModel;
    use ac_proto::objects::{ObjectCreate, ObjectMessage, PublicWeenieDesc};

    const ME: u32 = 0x5000_0000;
    let mut model = InventoryModel::new(ME);
    model.apply(&ObjectMessage::ObjectCreate(Box::new(ObjectCreate {
        gid: ac_types::ObjectId(ME),
        obj_desc: Default::default(),
        physics: Default::default(),
        weenie: Default::default(),
    })));

    // The blob's list, in wire order.
    model.handle_player_placements([0xC1, 0xC2, 0xC3]);
    assert_eq!(
        model.player_placements(),
        &[0xC1, 0xC2, 0xC3],
        "InsertTail: the wire's order verbatim, oldest first"
    );

    // A create that names the player as wielder with a non-zero location is a wield
    // answer, so it goes to the HEAD — and an item already in the list MOVES rather
    // than duplicating.
    let wield = |id: u32, location: u32| {
        ObjectMessage::ObjectCreate(Box::new(ObjectCreate {
            gid: ac_types::ObjectId(id),
            obj_desc: Default::default(),
            physics: Default::default(),
            weenie: PublicWeenieDesc {
                wielder_id: Some(ME),
                location: Some(location),
                ..Default::default()
            },
        }))
    };
    model.apply(&wield(0xC4, 0x200));
    assert_eq!(model.player_placements(), &[0xC4, 0xC1, 0xC2, 0xC3]);
    model.apply(&wield(0xC2, 0x400));
    assert_eq!(
        model.player_placements(),
        &[0xC2, 0xC4, 0xC1, 0xC3],
        "remove, then InsertPos(0) — the newest wield is the head"
    );

    // …and something the player does NOT wield never enters it.
    model.apply(&ObjectMessage::ObjectCreate(Box::new(ObjectCreate {
        gid: ac_types::ObjectId(0xC5),
        obj_desc: Default::default(),
        physics: Default::default(),
        weenie: PublicWeenieDesc {
            container_id: Some(ME),
            ..Default::default()
        },
    })));
    assert_eq!(model.player_placements(), &[0xC2, 0xC4, 0xC1, 0xC3]);
}

/// `panels.md` §6.20.2's third drag-accept state, in the DAT: `0x10000046`
/// ("into this container") is authored on **one** drag-accept base — the one
/// the side-pack COLUMN's cell uses — which is what makes the state reachable
/// exactly where the spec says the case arises (board defect 27).
#[test]
fn the_into_this_container_frame_is_authored_only_on_the_column_cell() {
    let Some(dat) = load() else {
        eprintln!("AC_INSTALL unset — skipping");
        return;
    };
    // The container column's own cell root, read off the list element rather
    // than pinned here: `UI_ItemList_ItemSlotID` (0x1000000E).
    let (mgr, _) = build(&dat);
    let column = mgr
        .get_element(panels::backpack::CONTAINER_LIST)
        .expect("the side-pack column");
    let slot_prop = dat
        .mp
        .names
        .entries
        .iter()
        .find(|(_, n)| n.as_slice() == b"UI_ItemList_ItemSlotID")
        .map(|(k, _)| *k)
        .expect("UI_ItemList_ItemSlotID");
    let column_cell = match mgr.elements[column].inq_property(slot_prop) {
        Some(PropValue::Enum(v)) | Some(PropValue::Integer(v)) => *v,
        other => panic!("the column names no cell root: {other:?}"),
    };

    // The three state medias off a cell root's own `m_elem_Icon_DragAccept`.
    let art = |root: u32| -> ac_ui::draw::DragAcceptArt {
        let mut cell = UiManager::new();
        cell.register_engine_widgets();
        panels::register_game_widgets(&mut cell);
        cell.create_root_by_did(&dat.set, ITEMSLOT_LAYOUT, root)
            .expect("the cell root builds");
        let e = cell
            .get_element(ac_ui::draw::CELL_DRAG_ACCEPT)
            .expect("m_elem_Icon_DragAccept");
        let media = |st: u32| {
            cell.elements[e]
                .desc
                .states
                .get(st)
                .and_then(|s| s.media.first())
                .map(|m| match m {
                    ac_dat::uilayout::MediaDesc::Image { surface, draw_mode } => {
                        assert_eq!(*draw_mode, 3, "a drag-accept frame is 4Alpha (A·R10)");
                        *surface
                    }
                    other => panic!("unexpected drag-accept media {other:?}"),
                })
                .unwrap_or(0)
        };
        ac_ui::draw::DragAcceptArt {
            accept: media(ac_ui::draw::DRAG_ACCEPT_ACCEPT),
            reject: media(ac_ui::draw::DRAG_ACCEPT_REJECT),
            into: media(ac_ui::draw::DRAG_ACCEPT_INTO),
            under_overlays: false,
        }
    };
    let column_art = art(column_cell);
    let standard = art(ITEMSLOT_STANDARD);
    assert_eq!(column_art.accept, 0x0600_11F9);
    assert_eq!(column_art.reject, 0x0600_11F8);
    assert_eq!(
        column_art.into, 0x0600_11F7,
        "the column's cell authors the into-this-container frame"
    );
    assert_eq!(
        standard.into, 0,
        "the standard 32x32 cell authors no into-this-container frame"
    );
    assert_eq!(standard.accept, 0x0600_11F9);
    // The neutral state is authored with NO media: it paints nothing.
    assert_eq!(column_art.frame(ac_ui::draw::DRAG_ACCEPT_NEUTRAL), 0);
    assert_eq!(column_art.frame(ac_ui::draw::DRAG_ACCEPT_INTO), 0x0600_11F7);
}

/// Board defect 26(a): the wide pack grid is padded to the OPEN container's
/// capacity, not to the layout's authored 102 — and the authored 102 is
/// itself a retail character's own `_itemsCapacity`, which is the evidence
/// the runtime size rests on.
#[test]
fn the_pack_grid_is_padded_to_the_open_containers_capacity() {
    let Some(dat) = load() else {
        eprintln!("AC_INSTALL unset — skipping");
        return;
    };
    let (mut mgr, _) = build(&dat);
    let grid = mgr
        .get_element(panels::inventory::CONTENTS_LIST)
        .expect("the wide pack grid");
    let chrome = CellChrome {
        open_container: None,
        ghost: None,
        trade_mark: None,
        sell_mark: None,
        cooldown_pies: [None; 10],
        selected_under: None,
        tooltip_root: 0,
        tooltip_layout: 0,
        bg: 0x0600_4D20,
        w: 32,
        h: 32,
        inset: Rect {
            x: 0,
            y: 0,
            w: 32,
            h: 32,
        },
        shortcut_overlays: [0; ac_ui::draw::SHORTCUT_SLOTS],
        shortcut_empty: [0; ac_ui::draw::SHORTCUT_SLOTS],
        shortcut_ghosted: [0; ac_ui::draw::SHORTCUT_SLOTS],
        quantity: None,
        selected: CELL_SELECTED_MEDIA,
        selected_rect: Rect {
            x: 0,
            y: 0,
            w: 32,
            h: 32,
        },
        root_media: 0,
        root_draw_mode: 1,
        label: None,
        at_least_one_empty: false,
        capacity: None,
        structure: None,
        drag_accept: ac_ui::draw::DragAcceptArt::default(),
    };
    // The authored default — the player's main pack.
    assert_eq!(
        ac_ui::draw::cell_count(&mgr.elements[grid], chrome, 2),
        102,
        "the layout authors 102 = a retail character's own _itemsCapacity"
    );
    // A 24-slot side pack opened: 24 cells, and the cell rects follow.
    mgr.set_list_size(grid, Some(24));
    assert_eq!(ac_ui::draw::cell_count(&mgr.elements[grid], chrome, 2), 24);
    let rect = mgr.abs_rect(grid);
    let rects = ac_ui::draw::item_cell_rects(&mgr.elements[grid], rect, chrome, 2);
    assert!(
        rects.iter().all(|(i, _)| *i < 24),
        "no cell past the open container's capacity: {rects:?}"
    );
}

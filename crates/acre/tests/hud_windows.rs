//! A1 interaction gate: the window layer (`panels.md` §5.3) and the mouse
//! pipeline (`framework.md` §3.11–§3.15) over the REAL classic_gameplay
//! tree. Structural + behavioural, no pixels: the DAT's window inventory
//! and authored chrome match the spec's capability table, every content
//! tab's toggle action resolves by name through the InputActions mapper,
//! and a synthesized press/move/release on the real Dragbars/Resizebars
//! moves and resizes the windows exactly as §3.15 says.
//!
//! Needs the real interface DAT; with `$AC_INSTALL` unset it skips.

use ac_dat::enummapper::{EnumMapper, EnumMapperChain, INPUT_ACTIONS, INPUT_ACTIONS_BASE};
use ac_dat::uilayout::{LayoutDesc, MasterProperty};
use ac_dat::Container;
use ac_types::DataId;
use ac_ui::input::{self, never_punched, Button, InputProps, Mouse, Notice, Timing};
use ac_ui::layout::Rect;
use ac_ui::panels;
use ac_ui::resolve::LayoutSet;
use ac_ui::tree::{UiManager, Widget};

const GAMEPLAY_LAYOUT: u32 = 0x2100_0005;
const GAMEPLAY_ROOT: u32 = 0x1000_0495;
const TAB_CONTAINER: u32 = 0x1000_0180;

struct Dat {
    mp: MasterProperty,
    set: LayoutSet,
    actions: EnumMapperChain,
}

fn load() -> Option<Dat> {
    let install = std::env::var("AC_INSTALL").ok()?;
    let install = std::path::Path::new(&install);
    let mut portal = Container::open(&install.join("client_portal.dat")).ok()?;
    let mut local = Container::open(&install.join("client_local_English.dat")).ok()?;
    let mp_entry = portal.lookup(DataId(0x3900_0001)).ok()??;
    let mp = MasterProperty::parse(&portal.read(&mp_entry).ok()?).ok()?;
    let mut set = LayoutSet::new();
    for e in &local.entries().ok()? {
        let raw = e.id.raw();
        if (0x2100_0000..=0x21FF_FFFF).contains(&raw) {
            let bytes = local.read(e).ok()?;
            if let Ok(ld) = LayoutDesc::parse(&bytes, &mp) {
                set.insert(raw, ld);
            }
        }
    }
    let mut tables = Vec::new();
    for did in [INPUT_ACTIONS, INPUT_ACTIONS_BASE] {
        let e = portal.lookup(DataId(did)).ok()??;
        tables.push(EnumMapper::parse(&portal.read(&e).ok()?).ok()?);
    }
    Some(Dat {
        mp,
        set,
        actions: EnumMapperChain { tables },
    })
}

fn build(dat: &Dat) -> (UiManager, usize) {
    let mut mgr = UiManager::new();
    mgr.register_engine_widgets();
    panels::register_game_widgets(&mut mgr);
    let root = mgr
        .create_root_by_did(&dat.set, GAMEPLAY_LAYOUT, GAMEPLAY_ROOT)
        .expect("classic_gameplay builds");
    // As acre stands the tree up: the DAT's `UICore_Element_hide`
    // defaults applied, and the 3D window's subtree (the world) hidden.
    if let Some(hide) = dat.mp.name_id(b"UICore_Element_hide") {
        for i in 0..mgr.elements.len() {
            if matches!(
                mgr.elements[i].inq_property(hide),
                Some(ac_dat::uilayout::PropValue::Bool(true))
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

/// (window id, element index) for every window root in the tree.
fn windows(mgr: &UiManager, props: &InputProps) -> Vec<(u32, usize)> {
    (0..mgr.elements.len())
        .filter_map(|i| props.window_id_of(mgr, i).map(|w| (w, i)))
        .collect()
}

/// The bars that drive a window: its DIRECT Dragbar/Resizebar children.
fn chrome(mgr: &UiManager, props: &InputProps, w: usize) -> (usize, Vec<input::Border>) {
    let mut drag = 0;
    let mut borders = Vec::new();
    for &c in &mgr.elements[w].children {
        match mgr.elements[c].widget {
            Widget::Dragbar => drag += 1,
            Widget::Resizebar => borders.push(props.border_of(mgr, c)),
            _ => {}
        }
    }
    (drag, borders)
}

#[test]
fn window_census_and_authored_chrome_match_the_capability_table() {
    let Some(dat) = load() else {
        eprintln!("AC_INSTALL unset — skipping the window gate");
        return;
    };
    let props = InputProps::from_master(&dat.mp);
    assert!(props.window_id.is_some(), "UI_Chat_WindowID names");
    let (mgr, _) = build(&dat);
    // §5.3.1: 16 windows, ids 2..=17, id 1 never declared.
    let mut ids: Vec<u32> = windows(&mgr, &props).iter().map(|(w, _)| *w).collect();
    ids.sort_unstable();
    assert_eq!(ids, (2..=17).collect::<Vec<u32>>(), "window ids");

    // §5.3.1's move/resize column, read off the authored chrome.
    #[derive(PartialEq, Debug)]
    enum Cap {
        DragOnly,
        DragHeight,
        DragWidth,
        Drag8,
        Resize8Only,
    }
    let table: &[(u32, Cap)] = &[
        (2, Cap::Drag8),
        (3, Cap::Drag8),
        (4, Cap::Drag8),
        (5, Cap::Drag8),
        (6, Cap::DragWidth),
        (7, Cap::Drag8),
        (8, Cap::Drag8),
        (9, Cap::DragHeight),
        (10, Cap::DragHeight),
        (11, Cap::DragWidth),
        (12, Cap::DragOnly),
        (13, Cap::DragWidth),
        (14, Cap::DragOnly),
        (15, Cap::Drag8),
        (16, Cap::Resize8Only),
        (17, Cap::DragWidth),
    ];
    for &(wid, ref cap) in table {
        let (_, w) = windows(&mgr, &props)
            .into_iter()
            .find(|(id, _)| *id == wid)
            .unwrap();
        // The radar's window root is the base-referenced floatyradar root;
        // its bars hang off whichever element carries the id.
        let (drag, borders) = chrome(&mgr, &props, w);
        let has = |f: fn(&input::Border) -> bool| borders.iter().any(f);
        let vertical = has(|b| b.top) || has(|b| b.bottom);
        let horizontal = has(|b| b.left) || has(|b| b.right);
        let got = match (drag > 0, borders.is_empty(), vertical, horizontal) {
            (true, true, _, _) => Cap::DragOnly,
            (true, false, true, false) => Cap::DragHeight,
            (true, false, false, true) => Cap::DragWidth,
            (true, false, true, true) => Cap::Drag8,
            (false, false, true, true) => Cap::Resize8Only,
            other => panic!("window {wid}: unclassified chrome {other:?}"),
        };
        assert_eq!(
            got, *cap,
            "window {wid} (0x{:08X}): {drag} dragbars, borders {borders:?}",
            mgr.elements[w].desc.element_id
        );
    }
    // The main chat's chrome, for the record: §5.3.1 names a single
    // top-border Resizebar authored by classic_chat itself; in the resolved
    // gameplay tree window 8's bars are its direct children (printed, not
    // gated — the inner layout's bar is not a separate element here).
    let main_chat = mgr.get_element(0x1000_0601).unwrap();
    let (drag, borders) = chrome(&mgr, &props, main_chat);
    eprintln!("window 8 (floatymainchat): {drag} dragbars, resizebar borders {borders:?}");
}

#[test]
fn every_content_tab_toggle_resolves_by_name_and_the_keymap_spellings_exist() {
    let Some(dat) = load() else {
        eprintln!("AC_INSTALL unset — skipping the toggle-join gate");
        return;
    };
    let props = InputProps::from_master(&dat.mp);
    let (mgr, _) = build(&dat);
    let container = mgr.get_element(TAB_CONTAINER).unwrap();
    let mut joined = 0;
    for &tab in &mgr.elements[container].children {
        let action = (0..mgr.elements.len()).find_map(|i| {
            (mgr.elements[i].widget == Widget::Button && mgr.is_descendant(i, tab))
                .then(|| props.click_action_of(&mgr, i))
                .flatten()
        });
        let tab_id = mgr.elements[tab].desc.element_id;
        let Some(a) = action else {
            panic!("tab 0x{tab_id:08X} has no close button with a click_action");
        };
        let name =
            String::from_utf8_lossy(dat.actions.name_for(a).expect("named action")).into_owned();
        assert!(
            name.starts_with("Toggle") && name.ends_with("Panel"),
            "tab 0x{tab_id:08X}: click_action {a:#x} is {name}"
        );
        joined += 1;
    }
    assert_eq!(joined, 16, "all 16 content tabs join to a toggle action");
    // The toolbar's and the indicator strip's buttons fire those same ids.
    for (name, elem) in [
        ("ToggleInventoryPanel", 0x1000_01B1u32),
        ("ToggleSocialPanel", 0x1000_0197),
        ("ToggleSpellManagementPanel", 0x1000_0198),
        ("ToggleSkillManagementPanel", 0x1000_0199),
        ("ToggleWorldPanel", 0x1000_019A),
        ("ToggleOptionsPanel", 0x1000_019B),
        ("ToggleCharacterInfoPanel", 0x1000_00F7),
        ("ToggleVitaePanel", 0x1000_00F4),
    ] {
        let i = mgr.get_element(elem).unwrap();
        assert_eq!(
            props.click_action_of(&mgr, i),
            dat.actions.id_for(name),
            "{name} on 0x{elem:08X}"
        );
    }
    // The keymap's spellings (default.keymap) all resolve.
    for name in [
        "ToggleAllegiancePanel",
        "ToggleFellowshipPanel",
        "ToggleSpellbookPanel",
        "ToggleSpellComponentsPanel",
        "ToggleAttributesPanel",
        "ToggleSkillsPanel",
        "ToggleWorldPanel",
        "ToggleOptionsPanel",
        "ToggleInventoryPanel",
        "ToggleFloatingChatWindow1",
        "ToggleFloatingChatWindow4",
        "SelectLeft",
        "SelectDblLeft",
    ] {
        assert!(dat.actions.id_for(name).is_some(), "{name} resolves");
    }
}

#[test]
fn the_real_windows_move_resize_and_keep_their_placed_box_but_are_never_raised() {
    let Some(dat) = load() else {
        eprintln!("AC_INSTALL unset — skipping the dispatch gate");
        return;
    };
    let props = InputProps::from_master(&dat.mp);
    let (mut mgr, root) = build(&dat);
    let mut m = Mouse::new(Timing::default());
    let win = |mgr: &UiManager, wid: u32| {
        windows(mgr, &props)
            .into_iter()
            .find(|(id, _)| *id == wid)
            .map(|(_, i)| i)
            .unwrap()
    };
    // Chat window 2 (hidden by the DAT default) shown for the test; the
    // stacked vitals float overlaps nothing it needs.
    let chat = win(&mgr, 2);
    mgr.set_visible(chat, true);
    let before = mgr.elements[chat].rect;
    assert_eq!(
        before,
        Rect {
            x: 0,
            y: 35,
            w: 250,
            h: 104
        },
        "authored box"
    );
    // Its title Dragbar (5,5,240,20) → press at (100, 35+15).
    let order_before = mgr.draw_order(root);
    let bar = mgr.elements[chat]
        .children
        .iter()
        .copied()
        .find(|&c| mgr.elements[c].widget == Widget::Dragbar)
        .unwrap();
    m.moved(&mut mgr, root, 100, 50, false, &props, &never_punched);
    let n = m.press(&mut mgr, root, Button::Left, 1000, &props, &never_punched);
    let hit = input::hit_test(&mgr, root, 100, 50, &props, &never_punched);
    let chain: Vec<String> = std::iter::successors(hit, |&h| mgr.elements[h].parent)
        .map(|h| {
            format!(
                "{:08X}/{:?}",
                mgr.elements[h].desc.element_id, mgr.elements[h].widget
            )
        })
        .collect();
    assert!(
        n.contains(&Notice::Down {
            element: bar,
            action: input::SELECT_LEFT
        }),
        "press at (100,50) hit {chain:?}; notices {n:?}"
    );
    assert!(n.contains(&Notice::Activated { window: chat }));
    assert!(n.contains(&Notice::LatchStart {
        element: chat,
        resize: false
    }));
    m.moved(&mut mgr, root, 220, 130, false, &props, &never_punched);
    m.release(&mut mgr, root, Button::Left, 1100, &props, &never_punched);
    assert_eq!(
        mgr.elements[chat].rect,
        Rect {
            x: 120,
            y: 115,
            w: 250,
            h: 104
        }
    );
    // The bar and the window's other children rode along (parent-relative).
    assert_eq!(
        mgr.elements[bar].rect,
        Rect {
            x: 5,
            y: 5,
            w: 240,
            h: 20
        }
    );
    // NOT raised. §3.12.5.3: activation applies to ROOTS only, so clicking a HUD
    // window never reorders the gameplay screen's children — the DAT's order (z band,
    // then read order) stands for the whole session, and `panels.md` §5.3.6 tabulates
    // the result. classic_floatymainchat is read order 9 against classic_floatypanel's
    // 15, so the content window stays authored in front of it however often the chat
    // is clicked.
    assert_eq!(
        mgr.draw_order(root),
        order_before,
        "a click raises no HUD window"
    );
    // Resize by the bottom-right corner (245,99 5×5 → abs 365..370, 214..219).
    let corner = mgr.elements[chat]
        .children
        .iter()
        .copied()
        .find(|&c| {
            mgr.elements[c].widget == Widget::Resizebar && {
                let b = props.border_of(&mgr, c);
                b.bottom && b.right
            }
        })
        .unwrap();
    let cr = mgr.abs_rect(corner);
    m.moved(
        &mut mgr,
        root,
        cr.x + 2,
        cr.y + 2,
        false,
        &props,
        &never_punched,
    );
    let n = m.press(&mut mgr, root, Button::Left, 2000, &props, &never_punched);
    assert!(n.contains(&Notice::LatchStart {
        element: chat,
        resize: true
    }));
    m.moved(
        &mut mgr,
        root,
        cr.x + 62,
        cr.y + 42,
        false,
        &props,
        &never_punched,
    );
    m.release(&mut mgr, root, Button::Left, 2100, &props, &never_punched);
    assert_eq!(
        mgr.elements[chat].rect,
        Rect {
            x: 120,
            y: 115,
            w: 310,
            h: 144
        }
    );
    // Under the authored min (150×76, `UICore_Element_min_width/height`).
    m.moved(
        &mut mgr,
        root,
        120 + 307,
        115 + 141,
        false,
        &props,
        &never_punched,
    );
    m.press(&mut mgr, root, Button::Left, 3000, &props, &never_punched);
    m.moved(&mut mgr, root, 0, 0, false, &props, &never_punched);
    m.release(&mut mgr, root, Button::Left, 3100, &props, &never_punched);
    assert_eq!(
        mgr.elements[chat].rect,
        Rect {
            x: 120,
            y: 115,
            w: 150,
            h: 76
        }
    );
    // A placed (mode-0) window keeps its box across a display re-anchor.
    mgr.set_display(1920, 1080);
    assert_eq!(
        mgr.elements[chat].rect,
        Rect {
            x: 120,
            y: 115,
            w: 150,
            h: 76
        }
    );
    mgr.set_display(800, 600);

    // The content window (9) is height-only: its title Dragbar moves it,
    // its left edge is a Dragbar too (no left Resizebar exists).
    let shell = win(&mgr, 9);
    assert_eq!(
        mgr.elements[shell].rect,
        Rect {
            x: 490,
            y: 128,
            w: 310,
            h: 372
        }
    );
    let top = mgr.elements[shell]
        .children
        .iter()
        .copied()
        .find(|&c| mgr.elements[c].widget == Widget::Dragbar && mgr.elements[c].rect.y == 0)
        .expect("the panel's top Dragbar");
    let tr = mgr.abs_rect(top);
    m.moved(
        &mut mgr,
        root,
        tr.x + 100,
        tr.y + 2,
        false,
        &props,
        &never_punched,
    );
    m.press(&mut mgr, root, Button::Left, 4000, &props, &never_punched);
    m.moved(
        &mut mgr,
        root,
        tr.x,
        tr.y - 48,
        false,
        &props,
        &never_punched,
    );
    m.release(&mut mgr, root, Button::Left, 4100, &props, &never_punched);
    assert_eq!(
        mgr.elements[shell].rect,
        Rect {
            x: 390,
            y: 78,
            w: 310,
            h: 372
        }
    );
    // Its tab container rode along at its authored inset.
    let container = mgr.get_element(TAB_CONTAINER).unwrap();
    assert_eq!(
        mgr.abs_rect(container),
        Rect {
            x: 395,
            y: 83,
            w: 300,
            h: 362
        }
    );
    // Its bottom edge resizes height only: width pinned at 310.
    let bottom = mgr.elements[shell]
        .children
        .iter()
        .copied()
        .find(|&c| {
            mgr.elements[c].widget == Widget::Resizebar && {
                let b = props.border_of(&mgr, c);
                b.bottom && !b.left && !b.right
            }
        })
        .expect("the panel's bottom Resizebar");
    let br = mgr.abs_rect(bottom);
    m.moved(
        &mut mgr,
        root,
        br.x + 100,
        br.y + 2,
        false,
        &props,
        &never_punched,
    );
    m.press(&mut mgr, root, Button::Left, 5000, &props, &never_punched);
    m.moved(
        &mut mgr,
        root,
        br.x + 100,
        br.y + 52,
        false,
        &props,
        &never_punched,
    );
    m.release(&mut mgr, root, Button::Left, 5100, &props, &never_punched);
    assert_eq!(
        mgr.elements[shell].rect,
        Rect {
            x: 390,
            y: 78,
            w: 310,
            h: 422
        }
    );

    // A click on the toolbar's inventory button (0x100001B1) is a 0x19
    // click on an element whose click_action is ToggleInventoryPanel.
    let button = mgr.get_element(0x1000_01B1).unwrap();
    let b = mgr.abs_rect(button);
    m.moved(
        &mut mgr,
        root,
        b.x + b.w / 2,
        b.y + b.h / 2,
        false,
        &props,
        &never_punched,
    );
    m.press(&mut mgr, root, Button::Left, 6000, &props, &never_punched);
    let n = m.release(&mut mgr, root, Button::Left, 6100, &props, &never_punched);
    let clicked = n.iter().find_map(|n| match n {
        Notice::Click {
            element,
            over: true,
            ..
        } => Some(*element),
        _ => None,
    });
    // The hit may be a child of the button (its cap art); bubble up.
    let mut e = clicked.expect("a click notice");
    let action = loop {
        if let Some(a) = props.click_action_of(&mgr, e) {
            break Some(a);
        }
        match mgr.elements[e].parent {
            Some(p) => e = p,
            None => break None,
        }
    };
    assert_eq!(action, dat.actions.id_for("ToggleInventoryPanel"));
}

/// `panels.md` §5.4.7 (A·R47 — board defect 51b): the four floaty chat window
/// titles are a **literal table**, not a format string and not a word list —
/// four whole strings `ID_Chat_Chat1..4_DefaultTitle` in the local UI
/// STRING_TABLE `0x23000001`, one frozen per window. This is the gate for the
/// half a human eye could not derive: changing a window's ticked text types
/// never moves its title, because nothing derives a title from the filter set.
///
/// It also pins **the off-by-one**, which is the reason the second word never
/// seemed to line up: the four instances author `UI_Chat_WindowID` 2, 3, 4, 5,
/// so window *N* carries title *N−1*.
#[test]
fn the_four_floaty_chat_titles_are_whole_literals_offset_by_one() {
    use ac_dat::stringtable::{compute_str_hash, StringTable};

    let Some(dat) = load() else {
        eprintln!("AC_INSTALL unset — skipping the chat-title gate");
        return;
    };
    let install = std::env::var("AC_INSTALL").expect("checked by load()");
    let mut local =
        Container::open(&std::path::Path::new(&install).join("client_local_English.dat")).unwrap();
    let e = local
        .lookup(DataId(0x2300_0001))
        .unwrap()
        .expect("the UI STRING_TABLE 0x23000001");
    let table = StringTable::parse(&local.read(&e).unwrap()).unwrap();

    // §5.4.7 step 2's table, verbatim.
    let want = [
        (0x0997_AF25u32, "Chat Window 1: Speech"),
        (0x0997_AAB5, "Chat Window 2: Allegiance"),
        (0x0997_AA45, "Chat Window 3: Fellowship"),
        (0x0997_AA55, "Chat Window 4: Channels"),
    ];
    for (i, (hash, text)) in want.into_iter().enumerate() {
        let key = format!("ID_Chat_Chat{}_DefaultTitle", i + 1);
        // The hashes are NOT stored — `gmGamePlayUI::SetupChildren` computes
        // them at runtime from the ASCII names (§5.4.7 step 1).
        assert_eq!(compute_str_hash(key.as_bytes()), hash, "{key}");
        let entry = table
            .strings
            .get(hash)
            .unwrap_or_else(|| panic!("{key} missing from 0x23000001"));
        assert_eq!(entry.render(|_| None), text, "{key}");
        // A whole literal: one fragment, no variable slot to substitute.
        assert_eq!(entry.variables.len(), 0, "{key} carries a variable slot");
    }

    // The off-by-one, read off the DAT rather than assumed: the four floaty
    // chat roots in classic_gameplay author window ids 2..5, in order.
    let mut mgr = UiManager::new();
    mgr.register_engine_widgets();
    panels::register_game_widgets(&mut mgr);
    mgr.create_root_by_did(&dat.set, GAMEPLAY_LAYOUT, GAMEPLAY_ROOT)
        .unwrap();
    let wid_prop = dat
        .mp
        .name_id(b"UI_Chat_WindowID")
        .expect("UI_Chat_WindowID");
    let ids: Vec<u32> = [0x1000_0505u32, 0x1000_050E, 0x1000_050F, 0x1000_0510]
        .into_iter()
        .map(|e| {
            let i = mgr
                .get_element(e)
                .unwrap_or_else(|| panic!("{e:#x} missing"));
            match mgr.elements[i].inq_property(wid_prop) {
                Some(ac_dat::uilayout::PropValue::Enum(v))
                | Some(ac_dat::uilayout::PropValue::Integer(v)) => *v,
                other => panic!("{e:#x} authors no window id: {other:?}"),
            }
        })
        .collect();
    assert_eq!(ids, vec![2, 3, 4, 5], "§5.4.7 step 3's window ids");

    // …and the shared floaty layout's title Text authors NO `UICore_Text_entry`,
    // so `SetWindowTitle` is its only source (§5.4.7 step 2's last sentence).
    let entry_prop = dat.mp.name_id(b"UICore_Text_entry").expect("entry");
    let t = mgr
        .get_element(0x1000_04D9)
        .expect("the title Text 0x100004D9");
    assert!(
        mgr.elements[t].inq_property(entry_prop).is_none(),
        "the floaty chat title Text authors an entry — §5.4.7 says it has none"
    );
}

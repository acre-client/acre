//! A1 structural gate: the assembled HUD hangs off the REAL classic_gameplay
//! parent tree (`panels.md` §5.1), not bin-anchored panels — so the wired
//! panels must resolve inside that ONE tree, at the positions the DAT gives
//! them (not (0,0)). This is deliberately structural, per the milestone's
//! "keep automated visual gates minimal — structural only, no screenshot
//! diffs": panels present, placed off the parent tree, bound by element id.
//!
//! Needs the real interface DAT; with `$AC_INSTALL` unset it skips (passes),
//! so it runs locally and never blocks a DAT-less CI.
//!
//! The fourth test is the `widgets.md` §3.6 resolution-independence gate:
//! every element's box is its AUTHORED box re-anchored by its four edge
//! words against the real display — asserted at the spec's own values for
//! 800×600 and 1920×1080, with the retail edge-word census, the three
//! 800×500 layouts, and the game-view clamp.

use ac_dat::uilayout::{ElementDesc, LayoutDesc, MasterProperty};
use ac_dat::Container;
use ac_types::DataId;
use ac_ui::layout::Rect;
use ac_ui::panels::{self, vitals};
use ac_ui::resolve::LayoutSet;
use ac_ui::tree::{UiManager, Widget};
use acre::panels::HudBindings;

const GAMEPLAY_LAYOUT: u32 = 0x2100_0005;
const GAMEPLAY_ROOT: u32 = 0x1000_0495;

/// Absolute (x,y) of the first element matching `id` — its CURRENT box
/// (`widgets.md` §3.6), parents' boxes summed.
fn abs_pos(mgr: &UiManager, id: u32) -> Option<(i32, i32)> {
    let r = mgr.abs_rect(mgr.get_element(id)?);
    Some((r.x, r.y))
}

/// The real interface DATs: the MASTER_PROPERTY record and every UI_LAYOUT.
fn load_layouts() -> Option<(MasterProperty, LayoutSet)> {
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
    Some((mp, set))
}

fn build_root(set: &LayoutSet, layout: u32, root: u32) -> Option<UiManager> {
    let mut mgr = UiManager::new();
    mgr.register_engine_widgets();
    panels::register_game_widgets(&mut mgr);
    mgr.create_root_by_did(set, layout, root).ok()?;
    Some(mgr)
}

fn build_gameplay() -> Option<UiManager> {
    let (_, set) = load_layouts()?;
    build_root(&set, GAMEPLAY_LAYOUT, GAMEPLAY_ROOT)
}

#[test]
fn wired_panels_resolve_inside_the_gameplay_tree() {
    let Some(mgr) = build_gameplay() else {
        eprintln!("AC_INSTALL unset — skipping HUD assembly gate");
        return;
    };
    // A whole HUD, not a handful of panels: the resolved tree is large.
    assert!(
        mgr.elements.len() > 1000,
        "classic_gameplay resolved to only {} elements",
        mgr.elements.len()
    );

    // Every wired HUD panel's key element must exist IN THIS ONE tree
    // (reached through base references, not bin-anchored separately).
    for (id, what) in [
        (vitals::HEALTH_METER, "health meter"),
        (vitals::STAMINA_METER, "stamina meter"),
        (vitals::MANA_METER, "mana meter"),
        (0x1000_001B, "toolbar instance"),
        (0x1000_06D2, "radar instance"),
        (0x1000_0010, "main-chat log field"),
        (0x1000_011D, "character-info host"),
        (0x1000_018B, "inventory tab"),
        (0x1000_01D8, "backpack burden text"),
    ] {
        assert!(
            mgr.get_element(id).is_some(),
            "{what} (0x{id:08X}) missing from the classic_gameplay tree"
        );
    }

    // Placed OFF the parent tree, not at a (0,0) bin anchor: the vitals row
    // sits in the top band, sized slim (each meter ~150 px, the classic
    // tri-colour bar — NOT the old 800-px full-width slab).
    for id in [
        vitals::HEALTH_METER,
        vitals::STAMINA_METER,
        vitals::MANA_METER,
    ] {
        let i = mgr.get_element(id).unwrap();
        // A Meter widget (bindable), not a bare field.
        assert_eq!(
            mgr.elements[i].widget,
            Widget::Meter,
            "0x{id:08X} not a Meter"
        );
        let (_, ay) = abs_pos(&mgr, id).unwrap();
        assert!(
            ay < 60,
            "vitals meter 0x{id:08X} not in the top band (y={ay})"
        );
        let w = mgr.elements[i].desc.width;
        assert!(
            (1..=200).contains(&w),
            "vitals meter 0x{id:08X} is {w}px wide, not the slim classic bar"
        );
    }

    // The side-by-side vitals row (`floatysidevitals`) — the one the HUD
    // shows — steps the three meters left→right across the top band.
    let side = mgr.get_element(0x1000_06D5).expect("floatysidevitals slot");
    let row: Vec<(u32, i32)> = mgr.elements[side]
        .children
        .iter()
        .filter_map(|&c| {
            let d = &mgr.elements[c].desc;
            matches!(mgr.elements[c].widget, Widget::Meter)
                .then_some((d.element_id, mgr.elements[c].rect.x))
        })
        .collect();
    assert_eq!(row.len(), 3, "side-vitals row is not three meters: {row:?}");
    let mut xs: Vec<i32> = row.iter().map(|(_, x)| *x).collect();
    xs.sort_unstable();
    assert!(
        xs[0] < xs[1] && xs[1] < xs[2] && xs[0] < 100 && xs[2] > 200,
        "side-vitals not stepped left→right across the row: {row:?}"
    );

    // And the router colours them the classic red / yellow / blue.
    let colors = HudBindings::vital_colors();
    assert_eq!(colors[&vitals::HEALTH_METER], 0xC8_1E_1E);
    assert_eq!(colors[&vitals::STAMINA_METER], 0xD0_B0_20);
    assert_eq!(colors[&vitals::MANA_METER], 0x30_60_D0);
}

/// Is `node` inside the subtree rooted at `ancestor`?
fn is_descendant(mgr: &UiManager, node: usize, ancestor: usize) -> bool {
    let mut n = node;
    loop {
        if n == ancestor {
            return true;
        }
        match mgr.elements[n].parent {
            Some(p) => n = p,
            None => return false,
        }
    }
}

#[test]
fn content_panels_are_tabs_of_one_docked_region() {
    let Some(mgr) = build_gameplay() else {
        eprintln!("AC_INSTALL unset — skipping HUD tab-grouping gate");
        return;
    };
    // The docked content region and its tab container both exist, and the
    // container sits inside the region (retail's single main window).
    let shell = mgr.get_element(0x1000_05FF).expect("content shell missing");
    let container = mgr.get_element(0x1000_0180).expect("tab container missing");
    assert!(
        is_descendant(&mgr, container, shell),
        "the tab container is not inside the docked shell"
    );

    // Each main tab is a child of the container (one tab shown at a time).
    let tabs = mgr.elements[container].children.clone();
    let tab_ids: Vec<u32> = tabs
        .iter()
        .map(|&t| mgr.elements[t].desc.element_id)
        .collect();
    for main in [
        0x1000_0183,
        0x1000_018B,
        0x1000_018E,
        0x1000_018F,
        0x1000_0190,
    ] {
        assert!(
            tab_ids.contains(&main),
            "main tab 0x{main:08X} is not a tab of the docked region"
        );
    }

    // Social is ONE tabbed panel: allegiance AND fellowship (and friends,
    // squelch) are sub-panels INSIDE it — NOT separate windows.
    let social = mgr.get_element(0x1000_018F).expect("social tab missing");
    for (sub, what) in [
        (0x1000_0291, "allegiance"),
        (0x1000_0292, "fellowship"),
        (0x1000_0513, "friends"),
        (0x1000_054A, "squelch"),
    ] {
        let s = mgr
            .get_element(sub)
            .unwrap_or_else(|| panic!("{what} sub-panel missing"));
        assert!(
            is_descendant(&mgr, s, social),
            "{what} (0x{sub:08X}) is not a sub-panel of the social tab"
        );
    }

    // The character stats panel groups Attributes / Skills / Titles the same
    // way (sub-panels of one skill-management tab).
    let skills = mgr
        .get_element(0x1000_018E)
        .expect("skillmanagement tab missing");
    for (sub, what) in [
        (0x1000_022B, "attributes"),
        (0x1000_022C, "skills"),
        (0x1000_0539, "titles"),
    ] {
        let s = mgr
            .get_element(sub)
            .unwrap_or_else(|| panic!("{what} sub-panel missing"));
        assert!(
            is_descendant(&mgr, s, skills),
            "{what} (0x{sub:08X}) is not a sub-panel of the character tab"
        );
    }

    // The spellbook is a sub-panel of the spell-management tab (in the tree,
    // not a standalone window).
    let spellmgmt = mgr
        .get_element(0x1000_0190)
        .expect("spellmanagement tab missing");
    let spellbook = mgr
        .get_element(0x1000_02AC)
        .expect("spellbook sub-panel missing");
    assert!(
        is_descendant(&mgr, spellbook, spellmgmt),
        "the spellbook is not a sub-panel of the spell-management tab"
    );
}

/// `widgets.md` §4.4: every tabbed container in the assembled HUD is an
/// engine Panel declaring `UICore_Panel_pages` — an array of
/// `{tab_element, page_element, page_open}` — and NOT a geometric row of
/// Text children a hit test has to guess at (which is what this gate used to
/// assert, and what left the World and Options rows dead).
///
/// Three things, structural, over the DAT's own declarations:
/// 1. all six §5.2 nested sub-shells declare a page array, with the tab and
///    page of every pair present under them;
/// 2. `SetupTabPageHash` makes each tab element mouse-visible (§3.12.5.1's
///    request half) — without that a tab is a plain `UIElement_Text` and no
///    click can ever reach it;
/// 3. exactly one page per panel is authored `page_open`, and it seeds the
///    Panel's `m_OpenPageToken`.
#[test]
fn every_tabbed_panel_declares_its_pages() {
    let Some((mp, set)) = load_layouts() else {
        eprintln!("AC_INSTALL unset — skipping tab-row gate");
        return;
    };
    let mut mgr = build_root(&set, GAMEPLAY_LAYOUT, GAMEPLAY_ROOT).expect("gameplay tree");
    let wp = ac_ui::tree::WidgetProps::from_master(&mp).expect("widget props");
    let ip = ac_ui::input::InputProps::from_master(&mp);
    mgr.setup_tab_page_hash(&wp);

    // The six §5.2 nested sub-shells, with the page count each declares.
    // The Options row's order is the DAT's, not the id order — that
    // mismatch is exactly what the old geometric scan got wrong.
    let expected: &[(u32, &[(u32, u32)])] = &[
        (
            0x1000_018C,
            &[(0x1000_01F3, 0x1000_01F6), (0x1000_01F4, 0x1000_01F7)],
        ), // World
        (
            0x1000_018D,
            &[
                (0x1000_020D, 0x1000_0212),
                (0x1000_020E, 0x1000_0211),
                (0x1000_050B, 0x1000_050C),
                (0x1000_020F, 0x1000_0213),
            ],
        ), // Options
        (
            0x1000_018E,
            &[
                (0x1000_0228, 0x1000_022B),
                (0x1000_0229, 0x1000_022C),
                (0x1000_0538, 0x1000_0539),
            ],
        ), // Character
        (
            0x1000_018F,
            &[
                (0x1000_028C, 0x1000_0291),
                (0x1000_028E, 0x1000_0292),
                (0x1000_0512, 0x1000_0513),
                (0x1000_053B, 0x1000_054A),
            ],
        ), // Social
        (
            0x1000_0190,
            &[(0x1000_02A9, 0x1000_02AC), (0x1000_02AA, 0x1000_02AD)],
        ), // Spellbook
        (
            0x1000_0559,
            &[
                (0x1000_05D3, 0x1000_05D4),
                (0x1000_0560, 0x1000_0563),
                (0x1000_0561, 0x1000_0564),
            ],
        ), // Quests
    ];
    for &(host_id, pairs) in expected {
        let host = mgr
            .get_element(host_id)
            .unwrap_or_else(|| panic!("panel 0x{host_id:08X} missing"));
        let pages = mgr.panel_pages(&wp, host);
        let got: Vec<(u32, u32)> = pages.iter().map(|p| (p.tab, p.page)).collect();
        assert_eq!(
            got, pairs,
            "panel 0x{host_id:08X}: declared pages differ from the DAT's own order"
        );
        // Exactly one authored default, and it is the token the Panel opens on.
        let opens: Vec<u32> = pages.iter().filter(|p| p.open).map(|p| p.page).collect();
        assert_eq!(
            opens.len(),
            1,
            "panel 0x{host_id:08X}: {} pages author page_open",
            opens.len()
        );
        assert_eq!(
            mgr.panel_open_page(&wp, host),
            Some(opens[0]),
            "panel 0x{host_id:08X}: SetupTabPageHash did not seed m_OpenPageToken"
        );
        for &(tab, page) in pairs {
            let ti = mgr
                .find_in_subtree(host, tab)
                .unwrap_or_else(|| panic!("tab 0x{tab:08X} not under 0x{host_id:08X}"));
            assert!(
                mgr.find_in_subtree(host, page).is_some(),
                "page 0x{page:08X} not under 0x{host_id:08X}"
            );
            // The tab must be a DIRECT child — §4.4.1's parent role only
            // hears direct children — and mouse-visible, or its click is
            // delivered to whatever is behind it.
            assert_eq!(
                mgr.elements[ti].parent,
                Some(host),
                "tab 0x{tab:08X} is not a direct child of 0x{host_id:08X}"
            );
            assert!(
                ac_ui::input::should_be_mouse_visible(&mgr, ti, &ip),
                "tab 0x{tab:08X} is mouse-transparent: SetupTabPageHash never requested it"
            );
            // And the tabs are a real row: distinct, non-empty boxes.
            let r = mgr.elements[ti].rect;
            assert!(r.w > 0 && r.h > 0, "tab 0x{tab:08X} has an empty box {r:?}");
        }
        let mut xs: Vec<i32> = pairs
            .iter()
            .map(|&(t, _)| mgr.elements[mgr.find_in_subtree(host, t).unwrap()].rect.x)
            .collect();
        let n = xs.len();
        xs.sort_unstable();
        xs.dedup();
        assert_eq!(xs.len(), n, "panel 0x{host_id:08X}: tabs overlap in x");
    }
}

/// The Social tab's pages are 300×600 panel roots hosted in a 300×362 tab
/// (`panels.md` §5.2's base references): `widgets.md` §3.6's law applied
/// at DESC level (`StateDesc::UpdateSizeAndPosition`) re-anchors every page
/// child from the root's authored span to the tab's, so the bottom-docked
/// buttons/checkbox sit inside the tab and the vassal list shrinks. Then the
/// §4.4 tab law raises the open page's tab, and the §4.3/§4.8 laws clone the
/// vassal rows from the entry template and size the scrollbar to them.
#[test]
fn social_pages_re_anchor_clone_rows_and_raise_tabs() {
    use ac_ui::panels::{allegiance, social};
    use ac_ui::tree::{WidgetProps, SCROLLBAR_THUMB, TAB_ACTIVE, TAB_INACTIVE};
    let Some((mp, set)) = load_layouts() else {
        eprintln!("AC_INSTALL unset — skipping social-page gate");
        return;
    };
    let Some(mut mgr) = build_root(&set, GAMEPLAY_LAYOUT, GAMEPLAY_ROOT) else {
        panic!("classic_gameplay did not build");
    };
    let wp = WidgetProps::from_master(&mp).expect("widget property names");
    let rect_of = |mgr: &UiManager, id: u32| mgr.elements[mgr.get_element(id).unwrap()].rect;

    // The page: authored (0,25,300,575) under a 600-tall root → 337 tall in
    // the 362-tall tab; its bottom-docked children move by Δ = −263.
    assert_eq!(
        rect_of(&mgr, social::PAGE_ALLEGIANCE),
        rect(0, 25, 300, 337)
    );
    assert_eq!(
        rect_of(&mgr, allegiance::SWEAR_BUTTON),
        rect(9, 299, 88, 33)
    );
    assert_eq!(
        rect_of(&mgr, allegiance::IGNORE_CHECKBOX),
        rect(9, 272, 275, 14)
    );
    // The list: top fixed, bottom follows the far edge → 350 − 263 = 87.
    assert_eq!(
        rect_of(&mgr, allegiance::VASSAL_LIST),
        rect(0, 171, 279, 87)
    );
    // A button instanced 88 wide from the 79-px template: its mid cap
    // stretches (15 → 24), its right cap docks at 56, and every cap follows
    // the 33-px height (bottom edge mode 1).
    let swear = mgr.get_element(allegiance::SWEAR_BUTTON).unwrap();
    let caps: Vec<Rect> = mgr.elements[swear]
        .children
        .iter()
        .map(|&c| mgr.elements[c].rect)
        .collect();
    assert_eq!(
        caps,
        vec![rect(0, 0, 32, 33), rect(32, 0, 24, 33), rect(56, 0, 32, 33)]
    );

    // §4.4: opening the Allegiance page raises its tab and shows only it.
    let social_tab = mgr.get_element(0x1000_018F).unwrap();
    let state_of = |mgr: &UiManager, id: u32| mgr.elements[mgr.get_element(id).unwrap()].cur_state;
    let shown = |mgr: &UiManager, id: u32| mgr.elements[mgr.get_element(id).unwrap()].visible;
    // §4.4.2 steps 5–6: `SetupTabPageHash`'s tail `Update(open_page, open_tab)`
    // already does it once, at build, for the authored `page_open` row — "per
    // pair: page `SetVisible` 0/1, tab `SetState` 0xB / 0xC". Social authors
    // it on row 0, the Allegiance pair.
    mgr.setup_tab_page_hash(&wp);
    let allegiance_is_the_open_one = |mgr: &UiManager| {
        assert_eq!(state_of(mgr, social::TAB_ALLEGIANCE), TAB_ACTIVE);
        assert_eq!(state_of(mgr, social::TAB_FELLOWSHIP), TAB_INACTIVE);
        assert_eq!(state_of(mgr, social::TAB_SQUELCH), TAB_INACTIVE);
        assert!(shown(mgr, social::PAGE_ALLEGIANCE));
        assert!(!shown(mgr, social::PAGE_FELLOWSHIP));
        assert!(!shown(mgr, social::PAGE_SQUELCH));
    };
    allegiance_is_the_open_one(&mgr);
    // …so `OpenTab` of the tab that is already open flips nothing (§4.4.2:
    // "`Update`'s guard returns unless both tokens differ from the stored ones").
    assert!(ac_ui::panel::open_tab(&mut mgr, &wp, social_tab, social::TAB_ALLEGIANCE).is_empty());
    allegiance_is_the_open_one(&mgr);
    // A different tab does move: its page shows, Allegiance's hides.
    assert!(!ac_ui::panel::open_tab(&mut mgr, &wp, social_tab, social::TAB_FELLOWSHIP).is_empty());
    assert_eq!(state_of(&mgr, social::TAB_FELLOWSHIP), TAB_ACTIVE);
    assert_eq!(state_of(&mgr, social::TAB_ALLEGIANCE), TAB_INACTIVE);
    assert_eq!(state_of(&mgr, social::TAB_SQUELCH), TAB_INACTIVE);
    assert!(shown(&mgr, social::PAGE_FELLOWSHIP));
    assert!(!shown(&mgr, social::PAGE_ALLEGIANCE));
    assert!(!shown(&mgr, social::PAGE_SQUELCH));
    // And back: opening the Allegiance page raises its tab and shows only it.
    assert!(!ac_ui::panel::open_tab(&mut mgr, &wp, social_tab, social::TAB_ALLEGIANCE).is_empty());
    allegiance_is_the_open_one(&mgr);

    // §4.3: three vassal rows cloned from the 279×32 entry template, stacked.
    let list = mgr.get_element(allegiance::VASSAL_LIST).unwrap();
    let rows = mgr
        .listbox_set_items(&set, &wp, list, 3)
        .expect("vassal rows");
    assert_eq!(rows.len(), 3);
    for (i, &r) in rows.iter().enumerate() {
        assert_eq!(mgr.elements[r].rect, rect(0, 32 * i as i32, 279, 32));
        assert_eq!(mgr.elements[r].desc.element_id, allegiance::ROW_ROOT);
        assert!(mgr.find_in_subtree(r, allegiance::ROW_NAME).is_some());
        assert!(mgr.find_in_subtree(r, allegiance::ROW_XP).is_some());
    }
    // §4.8: 96 px of rows in an 87-px list → the scrollbar shows, its thumb
    // proportional and parked under the decrement button. §4.8.3 item 6 (A·R240):
    // `thumb = max(floor(widget_size · track + 0.5), min_widget_size)` — ROUND HALF
    // UP, not truncation: track 87−16−16 = 55, widget_size 87/96 →
    // floor(49.84 + 0.5) = 50 ≥ min 16.
    let sb = mgr.get_element(allegiance::VASSAL_SCROLLBAR).unwrap();
    assert!(mgr.elements[sb].visible);
    let thumb = mgr.elements[sb]
        .children
        .iter()
        .copied()
        .find(|&c| mgr.elements[c].desc.element_id == SCROLLBAR_THUMB)
        .unwrap();
    assert_eq!(mgr.elements[thumb].rect, rect(0, 16, 16, 50));
    // Two rows fit → hidden (`hide_when_disabled`), and the old rows detach.
    let rows2 = mgr
        .listbox_set_items(&set, &wp, list, 2)
        .expect("vassal rows");
    assert_eq!(rows2.len(), 2);
    assert_eq!(mgr.elements[list].children.len(), 2);
    assert!(!mgr.elements[sb].visible);
}

fn rect(x: i32, y: i32, w: i32, h: i32) -> Rect {
    Rect { x, y, w, h }
}

fn abs_of(mgr: &UiManager, id: u32) -> Rect {
    mgr.abs_rect(
        mgr.get_element(id)
            .unwrap_or_else(|| panic!("element 0x{id:08X} missing")),
    )
}

/// Count every edge word across a layout's whole element forest.
fn edge_census(e: &ElementDesc, counts: &mut [usize; 5]) {
    for &m in &e.edges {
        counts[(m as usize).min(4)] += 1;
    }
    for (_, c) in &e.children.entries {
        edge_census(c, counts);
    }
}

/// `widgets.md` §3.6: resolution independence by re-anchoring, never by
/// scaling. Every box below is the spec's own law applied to the DAT's
/// authored boxes and edge words — asserted at the SPEC's values, not at
/// whatever the code emits.
#[test]
fn hud_re_anchors_per_element_at_native_resolution() {
    let Some((mp, set)) = load_layouts() else {
        eprintln!("AC_INSTALL unset — skipping the §3.6 resolution gate");
        return;
    };

    // The retail edge-word census (§3.6, both DAT sets byte-identical):
    // 0×3106 / 1×4015 / 2×1407 / 3×104 / 4×16 over the 101 layouts.
    let mut counts = [0usize; 5];
    let mut small_displays = Vec::new();
    for did in 0x2100_0000u32..=0x2100_00FF {
        let Some(ld) = set.get(did) else { continue };
        for (_, e) in &ld.elements.entries {
            edge_census(e, &mut counts);
        }
        if (ld.display_width, ld.display_height) != (800, 600) {
            small_displays.push((did, ld.display_width, ld.display_height));
        }
    }
    assert_eq!(counts, [3106, 4015, 1407, 104, 16], "edge-word census");
    // The per-layout display size is load-bearing: three late panels are
    // authored 800×500, everything else 800×600.
    small_displays.sort_unstable();
    assert_eq!(
        small_displays,
        vec![
            (0x2100_0066, 800, 500),
            (0x2100_0067, 800, 500),
            (0x2100_0069, 800, 500)
        ]
    );

    // --- classic_gameplay at the authored display: the law is the identity
    // for docked/fixed boxes and CENTRES the mode-3 floats. ---
    let mut mgr = build_root(&set, GAMEPLAY_LAYOUT, GAMEPLAY_ROOT).unwrap();
    assert_eq!(mgr.display(), (800, 600));
    let root = mgr.get_element(GAMEPLAY_ROOT).unwrap();
    assert_eq!(mgr.elements[root].display, Some((800, 600)));
    assert_eq!(mgr.elements[root].rect, rect(0, 0, 800, 600));
    // The docked content region (490,128,310,372) (2,2,1,1): at 800×600 it is
    // where retail's is — top at y=128, above the toolbar host at y=500.
    assert_eq!(abs_of(&mgr, 0x1000_05FF), rect(490, 128, 310, 372));
    assert_eq!(abs_of(&mgr, 0x1000_0603), rect(490, 500, 310, 100));
    // The radar (2,1,1,2): top-right, fixed size.
    assert_eq!(abs_of(&mgr, 0x1000_06D2), rect(680, 0, 120, 140));
    // The stacked vitals float (0,0,160,58) (3,1,3,2): centred, top.
    assert_eq!(abs_of(&mgr, 0x1000_05FA), rect(320, 0, 160, 58));
    // Its meters are (1,1,1,1) children of a fixed box: authored pixels.
    assert_eq!(abs_of(&mgr, vitals::HEALTH_METER), rect(325, 5, 150, 16));
    // A mode-0 chat window keeps its authored (not-yet-placed) box.
    assert_eq!(abs_of(&mgr, 0x1000_050E), rect(0, 145, 250, 104));
    // The tab container inside the shell keeps its authored inset.
    assert_eq!(abs_of(&mgr, 0x1000_0180), rect(495, 133, 300, 362));

    // --- 1920×1080: the display-change cascade (`RefreshEvent`). ---
    mgr.set_display(1920, 1080);
    assert_eq!(mgr.elements[root].rect, rect(0, 0, 1920, 1080));
    // Docked bottom-right, SAME size: x0 = 490+1120, y0 = 128+480.
    assert_eq!(abs_of(&mgr, 0x1000_05FF), rect(1610, 608, 310, 372));
    assert_eq!(abs_of(&mgr, 0x1000_0603), rect(1610, 980, 310, 100));
    assert_eq!(abs_of(&mgr, 0x1000_0180), rect(1615, 613, 300, 362));
    // The inventory tab (1,1,1,1) inside the same-sized container: unmoved.
    assert_eq!(abs_of(&mgr, 0x1000_018B), rect(1615, 613, 300, 362));
    // Radar top-right; vitals centred at the top, still 160×58.
    assert_eq!(abs_of(&mgr, 0x1000_06D2), rect(1800, 0, 120, 140));
    assert_eq!(abs_of(&mgr, 0x1000_05FA), rect(880, 0, 160, 58));
    assert_eq!(abs_of(&mgr, vitals::HEALTH_METER), rect(885, 5, 150, 16));
    // The 3D window (1,1,1,1) fills the display; a (1,2,2,1) bottom-left
    // box (0,500,410,100) rides the bottom edge at its authored width.
    assert_eq!(abs_of(&mgr, 0x1000_049A), rect(0, 0, 1920, 1080));
    assert_eq!(abs_of(&mgr, 0x1000_0601), rect(0, 980, 410, 100));
    // Mode 0: not-yet-placed keeps authored; a placed box survives the resize.
    assert_eq!(abs_of(&mgr, 0x1000_050E), rect(0, 145, 250, 104));
    let chat = mgr.get_element(0x1000_050E).unwrap();
    mgr.set_box(chat, rect(1500, 900, 250, 104));
    mgr.set_display(2560, 1440);
    assert_eq!(abs_of(&mgr, 0x1000_050E), rect(1500, 900, 250, 104));
    assert_eq!(abs_of(&mgr, 0x1000_05FF), rect(2250, 968, 310, 372));
    // Building fresh at a display gives the same boxes as resizing to it
    // (attach maps element by element; the cascade maps the same way).
    let mut fresh = build_root(&set, GAMEPLAY_LAYOUT, GAMEPLAY_ROOT).unwrap();
    fresh.set_display(2560, 1440);
    for (a, b) in mgr.elements.iter().zip(fresh.elements.iter()) {
        if a.desc.element_id != 0x1000_050E {
            assert_eq!(a.rect, b.rect, "element 0x{:08X}", a.desc.element_id);
        }
    }

    // --- Mode 4: the classic top-bar vitals (0x21000014) tile the full
    // width proportionally — health (1,1,4,1), stamina (4,1,4,1), mana
    // (4,1,1,1) — while the floaty vitals above stayed fixed-pixel. Both
    // fall out of the one law. ---
    let mut bar = build_root(&set, 0x2100_0014, 0x1000_00E5).unwrap();
    assert_eq!(abs_of(&bar, vitals::HEALTH_METER), rect(0, 0, 260, 28));
    assert_eq!(abs_of(&bar, vitals::STAMINA_METER), rect(270, 0, 260, 28));
    assert_eq!(abs_of(&bar, vitals::MANA_METER), rect(540, 0, 260, 28));
    bar.set_display(1920, 1080);
    let bar_root = bar.get_element(0x1000_00E5).unwrap();
    assert_eq!(bar.elements[bar_root].rect, rect(0, 0, 1920, 28));
    assert_eq!(abs_of(&bar, vitals::HEALTH_METER), rect(0, 0, 622, 28));
    assert_eq!(abs_of(&bar, vitals::STAMINA_METER), rect(648, 0, 622, 28));
    assert_eq!(abs_of(&bar, vitals::MANA_METER), rect(1296, 0, 624, 28));

    // --- An 800×500 layout maps from ITS display: classic_journal's root
    // grows by the 100-row delta at the default 800×600. ---
    let journal_root = set.get(0x2100_0066).unwrap().elements.entries[0].0;
    let journal = build_root(&set, 0x2100_0066, journal_root).unwrap();
    let jr = journal.get_element(journal_root).unwrap();
    assert_eq!(journal.elements[jr].display, Some((800, 500)));
    let authored = journal.authored_box(jr);
    let expected = ac_ui::layout::anchored_box(
        journal.elements[jr].desc.edges,
        authored,
        authored,
        (800, 500),
        (800, 600),
    );
    // (The journal root's own edge words happen to pin it; the tree unit
    // test `a_root_authored_at_800x500_maps_from_its_own_display` proves the
    // delta moves a root whose edges follow the far edge.)
    assert_eq!(journal.elements[jr].rect, expected);

    // --- The game-view clamp (§3.6 second half). classic_gameplay declares
    // no `UICore_Element_ClampGameViewEdgeToObject`: the world is the full
    // display. classic_panel's root declares edge 4 (right): the game view
    // stops at the panel's left edge, and follows it as the panel docks. ---
    let clamp = mp
        .name_id(b"UICore_Element_ClampGameViewEdgeToObject")
        .expect("MASTER_PROPERTY names the clamp property");
    assert_eq!(clamp, 0x52);
    assert_eq!(mgr.game_viewport(clamp), rect(0, 0, 2560, 1440));
    let mut panel = build_root(&set, 0x2100_0017, 0x1000_017B).unwrap();
    assert_eq!(abs_of(&panel, 0x1000_017B), rect(491, 28, 309, 482));
    assert_eq!(panel.game_viewport(clamp), rect(0, 0, 491, 600));
    panel.set_display(1920, 1080);
    // (2,1,1,1): docked right, top fixed, bottom follows the far edge — the
    // old docked skin's panel fills the right side top to bottom.
    assert_eq!(abs_of(&panel, 0x1000_017B), rect(1611, 28, 309, 962));
    assert_eq!(panel.game_viewport(clamp), rect(0, 0, 1611, 1080));
    let pr = panel.get_element(0x1000_017B).unwrap();
    panel.set_visible(pr, false);
    assert_eq!(panel.game_viewport(clamp), rect(0, 0, 1920, 1080));
}

/// `widgets.md` §4.8's two halves, on the two ItemLists that showed both A1
/// defects: the side-pack column (**defect 7** — a bar that should never
/// draw) and the "Contents of Backpack" grid (**defect 8** — a bar that
/// should scroll).
///
/// The premise is in the DAT, not in a resize clamp: the column is a
/// `FixedListSize` **7** list exactly seven container cells tall, so its
/// content can never exceed its box at any size the inventory panel takes —
/// the bar is DISABLED, and the shared scrollbar template (0x2100003E)
/// authors `hide_when_disabled`, so it is hidden. The grid is a
/// `FixedListSize` **102** list six columns wide in three visible rows, so it
/// really does overflow and its bar stays, enabled, with a proportional
/// thumb that moves the content.
#[test]
fn scrollbars_hide_when_their_content_fits_and_scroll_when_it_does_not() {
    use ac_ui::panels::{backpack, inventory};
    use ac_ui::tree::{ScrollArea, WidgetProps, SCROLLBAR_THUMB};
    const ITEMSLOT_LAYOUT: u32 = 0x2100_0037;
    /// The two `UI_ItemList_ItemSlotID` cell roots the two lists name.
    const COLUMN_CELL: u32 = 0x1000_033F;
    const GRID_CELL: u32 = 0x1000_033A;
    /// The bars the two lists name in `UICore_Scrollable_vertical_scrollbar`.
    const COLUMN_BAR: u32 = 0x1000_01CB;
    const GRID_BAR: u32 = 0x1000_01C7;

    let Some((mp, set)) = load_layouts() else {
        eprintln!("AC_INSTALL unset — skipping the §4.8 scrollbar gate");
        return;
    };
    let Some(mut mgr) = build_root(&set, GAMEPLAY_LAYOUT, GAMEPLAY_ROOT) else {
        panic!("classic_gameplay did not build");
    };
    let wp = WidgetProps::from_master(&mp).expect("widget property names");
    let input = ac_ui::input::InputProps::from_master(&mp);
    // A cell's size, measured off the ItemSlot root the list names (§4.2).
    let cell_size = |root: u32| -> (i32, i32) {
        let mut m = UiManager::new();
        m.register_engine_widgets();
        panels::register_game_widgets(&mut m);
        let r = m
            .create_root_by_did(&set, ITEMSLOT_LAYOUT, root)
            .expect("ItemSlot root");
        (m.elements[r].rect.w, m.elements[r].rect.h)
    };
    let idx = |mgr: &UiManager, id: u32| mgr.get_element(id).expect("element in the tree");

    // --- defect 7: seven cells in a seven-cell list never overflow ---------
    let (ccw, cch) = cell_size(COLUMN_CELL);
    let col = idx(&mgr, backpack::CONTAINER_LIST);
    let col_box = mgr.elements[col].rect;
    assert_eq!(
        col_box.h,
        7 * cch,
        "the pack column is authored exactly seven {cch}-px cells tall"
    );
    mgr.scrollable_update(&wp, col, (ccw, 7 * cch), (ccw, cch));
    let col_bar = idx(&mgr, COLUMN_BAR);
    let area = mgr.scroll_area(col, false).expect("the column binds a bar");
    assert_eq!(area.bar, Some(col_bar));
    assert!(
        !area.enabled(),
        "content {} fits {}",
        area.content,
        area.visible
    );
    assert!(mgr.scroll_bar_disabled(col_bar));
    assert!(
        !mgr.elements[col_bar].visible,
        "§4.8: disabled AND hide_when_disabled -> hidden"
    );
    // And it stays hidden with a full seven packs bound, which is the most
    // the list can ever hold.
    mgr.scrollable_update(&wp, col, (ccw, 7 * cch), (ccw, cch));
    assert!(!mgr.elements[col_bar].visible);

    // At the live 1920x1080 the §3.6 re-anchor may resize the column; the
    // law is size-independent, so assert the CONCLUSION at that size too.
    {
        let mut big = build_root(&set, GAMEPLAY_LAYOUT, GAMEPLAY_ROOT).expect("tree");
        big.set_display(1920, 1080);
        let c = idx(&big, backpack::CONTAINER_LIST);
        let h = big.elements[c].rect.h;
        assert!(
            h >= 7 * cch,
            "at 1920x1080 the pack column is {h} px, under seven {cch}-px cells"
        );
        big.scrollable_update(&wp, c, (ccw, 7 * cch), (ccw, cch));
        let b = idx(&big, COLUMN_BAR);
        assert!(
            !big.elements[b].visible,
            "no bar on the pack column at 1920x1080"
        );
    }

    // --- defect 8: the contents grid overflows, and its bar scrolls --------
    let (gcw, gch) = cell_size(GRID_CELL);
    let grid = idx(&mgr, inventory::CONTENTS_LIST);
    let grid_box = mgr.elements[grid].rect;
    // 102 fixed cells over six columns = 17 rows.
    let rows = 102i32.div_euclid(6) + i32::from(102 % 6 != 0);
    mgr.scrollable_update(&wp, grid, (6 * gcw, rows * gch), (gcw, gch));
    let grid_bar = idx(&mgr, GRID_BAR);
    let area = mgr.scroll_area(grid, false).expect("the grid binds a bar");
    assert_eq!(area.bar, Some(grid_bar));
    assert!(
        area.enabled(),
        "17 rows of {gch} px in a {}-px list",
        grid_box.h
    );
    assert!(!mgr.scroll_bar_disabled(grid_bar));
    assert!(mgr.elements[grid_bar].visible);
    // A proportional thumb, floored at min_widget_size 16, inside the track.
    let thumb = mgr.elements[grid_bar]
        .children
        .iter()
        .copied()
        .find(|&c| mgr.elements[c].desc.element_id == SCROLLBAR_THUMB)
        .expect("the bar's thumb");
    let thumb_h = mgr.elements[thumb].rect.h;
    assert!(
        (16..grid_bar_track(&mgr, grid_bar)).contains(&thumb_h),
        "thumb {thumb_h} outside [16, track)"
    );

    // The content starts at its origin, and a wheel notch moves it exactly
    // one cell row — the ItemList snap (`ScrollArea::snap`).
    assert_eq!(mgr.elements[grid].scroll_offset, (0, 0));
    ac_ui::input::scroll_by_lines(&mut mgr, grid_bar, &input.scroll, 1).expect("one line down");
    assert_eq!(mgr.elements[grid].scroll_offset, (0, gch));
    // A page click moves by one visible span, still on a row boundary.
    ac_ui::input::scroll_page(&mut mgr, grid_bar, &input.scroll, true).expect("one page down");
    let paged = mgr.elements[grid].scroll_offset.1;
    assert!(paged > gch && paged % gch == 0, "paged to {paged}");
    // Position 1.0 parks the last row flush with the bottom of the list.
    let travel = area.travel();
    ac_ui::input::scroll_commit(&mut mgr, grid_bar, &input.scroll, 1.0);
    assert_eq!(mgr.elements[grid].scroll_offset, (0, travel));
    assert_eq!(travel, rows * gch - grid_box.h);
    // And back to the top.
    ac_ui::input::scroll_commit(&mut mgr, grid_bar, &input.scroll, 0.0);
    assert_eq!(mgr.elements[grid].scroll_offset, (0, 0));

    // The mouse path, end to end, on the grid's own panel (classic_3ditems
    // alone — the docked shell stacks every content tab in one place, so a
    // hit test over the whole gameplay tree would answer for whichever tab
    // happens to be showing): a press on the thumb latches the drag, the
    // moves that follow reach the BAR wherever the cursor has wandered to,
    // and the release ends it (§4.8's `StartWidgetDrag`).
    {
        use ac_ui::input::{Button, Mouse};
        const ITEMS3D_LAYOUT: u32 = 0x2100_0021;
        const ITEMS3D_ROOT: u32 = 0x1000_01C4;
        let mut p = build_root(&set, ITEMS3D_LAYOUT, ITEMS3D_ROOT).expect("classic_3ditems");
        let pg = p.get_element(inventory::CONTENTS_LIST).expect("grid");
        let pb = p.get_element(GRID_BAR).expect("bar");
        p.scrollable_update(&wp, pg, (6 * gcw, rows * gch), (gcw, gch));
        let area = p.scroll_area(pg, false).expect("area");
        let travel = area.travel();
        assert!(travel > 0);
        let never = ac_ui::input::never_punched;
        let mut m = Mouse::default();
        let bar_abs = p.abs_rect(pb);
        let thumb = p.elements[pb]
            .children
            .iter()
            .copied()
            .find(|&c| p.elements[c].desc.element_id == SCROLLBAR_THUMB)
            .expect("thumb");
        let tr = p.abs_rect(thumb);
        let (tx, ty) = (tr.x + tr.w / 2, tr.y + tr.h / 2);
        m.moved(&mut p, 0, tx, ty, false, &input, &never);
        assert_eq!(
            m.over.and_then(|i| ac_ui::input::scrollbar_of(&p, i)),
            Some(pb),
            "the cursor over the thumb resolves to the bar (§3.10 bubbling)"
        );
        m.press(&mut p, 0, Button::Left, 100, &input, &never);
        // Past the thumb the cursor is over the increment button and then
        // off the bar entirely; the drag must follow it anyway.
        m.moved(&mut p, 0, tx, bar_abs.y + bar_abs.h, false, &input, &never);
        m.release(&mut p, 0, Button::Left, 200, &input, &never);
        assert_eq!(
            p.elements[pg].scroll_offset,
            (0, travel),
            "a thumb drag to the end of the track parks the last row"
        );
        // The release really ended it: a later move scrolls nothing.
        m.moved(&mut p, 0, tx, bar_abs.y, false, &input, &never);
        assert_eq!(p.elements[pg].scroll_offset, (0, travel));
        // At the end, the LAST cell row is on screen — the reason a snapping
        // area's travel counts whole rows.
        let last = (rows - 1) * gch;
        let list = p.abs_rect(pg);
        assert!(
            list.y + last - travel + gch <= list.y + list.h,
            "the last row hangs off the bottom at full scroll"
        );
    }

    // A ListBox scrolls by the PIXEL (its rows clip, §3.2) — the snap is the
    // ItemList's alone.
    let listbox = ScrollArea {
        content: 96,
        visible: 87,
        step: 32,
        bar: None,
        horizontal: false,
    };
    assert_eq!(listbox.offset_at(1.0), 9);
    assert_eq!(listbox.offset_at(0.5), 4);
}

/// The scrolling track of a vertical bar: its box less the two end buttons.
fn grid_bar_track(mgr: &UiManager, bar: usize) -> i32 {
    let ends: i32 = mgr.elements[bar]
        .children
        .iter()
        .filter(|&&c| mgr.elements[c].desc.element_id != ac_ui::tree::SCROLLBAR_THUMB)
        .map(|&c| mgr.elements[c].rect.h)
        .sum();
    mgr.elements[bar].rect.h - ends
}

// --- §6.2's stat list: mixed row templates, and the scope index ----------------------

/// `widgets.md` §4.3 + `types/character.md` §3.8: the attribute/skill list
/// authors **five** `entry_templates` — §4.6's stat row and the four section
/// headers — and `RebuildSkillList` clones a different one per row.
///
/// Two things are pinned here, and the second is the one that bit:
///
/// 1. every header template resolves and carries its own authored
///    `UICore_Text_entry`, so the four section names ("Specialized Skills" …
///    "Unusable Skills") come out of the DAT and are never invented; and
/// 2. a row's binding **scope index is its position in the list's item
///    order**, not in the child vector. `AddChild` keeps children in z /
///    read-order (§3.3) and the header templates read differently from the
///    stat row, so the headers sort to the end of that vector — a walk that
///    used the child position handed every stat row the content of the row
///    before it, which is exactly what the first live run drew.
#[test]
fn the_stat_list_clones_five_templates_and_scopes_rows_by_item_order() {
    let Some((mp, set)) = load_layouts() else {
        eprintln!("AC_INSTALL unset — skipping the stat-list gate");
        return;
    };
    let Some(mut mgr) = build_gameplay() else {
        return;
    };
    let wp = ac_ui::tree::WidgetProps::from_master(&mp).expect("WidgetProps");
    // The scaffold layout is base-referenced by BOTH stat panels, so address
    // the list inside the SKILL page's own subtree.
    let host = mgr.get_element(0x1000_022C).expect("gmSkillUI");
    let list = mgr
        .find_in_subtree(host, panels::statpanel::LIST)
        .expect("the skill page's list");
    // Header, two stat rows, header, one stat row — the shape a character
    // with two specialised and one trained skill produces.
    let templates = [1usize, 0, 0, 2, 0];
    let rows = mgr
        .listbox_set_items_from(&set, &wp, list, &templates)
        .expect("row clones");
    assert_eq!(rows.len(), templates.len());
    let ids: Vec<u32> = rows
        .iter()
        .map(|&r| mgr.elements[r].desc.element_id)
        .collect();
    assert_eq!(
        ids,
        vec![
            0x1000_0249,
            0x1000_0248,
            0x1000_0248,
            0x1000_024A,
            0x1000_0248
        ],
        "each row is cloned from the entry template its index names"
    );
    // Every header template authors its own text: four distinct string ids,
    // none of them shared with another header.
    let entry = mp
        .name_id(b"UICore_Text_entry")
        .expect("UICore_Text_entry in MASTER_PROPERTY");
    let mut string_ids = Vec::new();
    for h in [0x1000_0249u32, 0x1000_024A, 0x1000_024B, 0x1000_024C] {
        let d = set
            .access_element(0x2100_0045, h)
            .unwrap_or_else(|e| panic!("header template {h:#x}: {e}"));
        let v = d
            .base
            .properties
            .get(entry)
            .and_then(|p| p.value.as_ref())
            .expect("the header authors its own entry");
        match v {
            ac_dat::uilayout::PropValue::StringInfo(si) => string_ids.push(si.string_id),
            other => panic!("header {h:#x} entry is {other:?}"),
        }
    }
    string_ids.sort_unstable();
    string_ids.dedup();
    assert_eq!(string_ids.len(), 4, "four distinct section-name strings");

    // The child vector is NOT the item order — that is the trap — but the
    // scope the draw walk opens must follow the item order all the same.
    let child_order: Vec<usize> = mgr.elements[list].children.clone();
    assert_ne!(
        child_order, rows,
        "the header templates sort away from creation order; if this ever \
         stops being true the scope fix below is still right, but the test \
         no longer proves it"
    );
    let ctx = ac_ui::draw::DrawCtx {
        text_props: ac_ui::draw::TextProps::from_master(&mp),
        ..Default::default()
    };
    struct RowProbe;
    impl ac_ui::binding::Bindings for RowProbe {
        fn meter(&self, _: u32) -> Option<ac_ui::binding::MeterValue> {
            None
        }
        fn text(&self, _: u32) -> Option<String> {
            None
        }
        fn text_in(&self, sc: ac_ui::binding::Scope, id: u32) -> Option<String> {
            (sc.host == panels::statpanel::LIST && id == panels::statpanel::ROW_LABEL)
                .then(|| format!("#{}", sc.index))
        }
    }
    let root = mgr
        .get_element(GAMEPLAY_ROOT)
        .expect("the gameplay root index");
    let items = ac_ui::draw::build_draw_list(&mgr, root, &RowProbe, &ctx);
    let mut seen: Vec<(i32, String)> = items
        .iter()
        .filter_map(|it| match it {
            ac_ui::draw::DrawItem::Text {
                element,
                rect,
                text,
                ..
            } if *element == panels::statpanel::ROW_LABEL => Some((rect.y, text.clone())),
            _ => None,
        })
        .collect();
    seen.sort_by_key(|(y, _)| *y);
    // Rows 1, 2 and 4 are the stat rows; each must read ITS OWN index.
    assert_eq!(
        seen.iter().map(|(_, t)| t.as_str()).collect::<Vec<_>>(),
        vec!["#1", "#2", "#4"],
        "a stat row reads its own item index, in top-to-bottom order"
    );
}

// --- board defect 60: the overflowing list ------------------------------------------

/// The §6.2 stat list, filled past its box — the shape the Skills tab (F9)
/// takes on a real character, where 39 rows go into a list eight rows tall.
/// Returns the manager, the list index and its rows.
fn overflowing_stat_list() -> Option<(MasterProperty, UiManager, usize, Vec<usize>)> {
    let (mp, set) = load_layouts()?;
    let mut mgr = build_root(&set, GAMEPLAY_LAYOUT, GAMEPLAY_ROOT)?;
    let wp = ac_ui::tree::WidgetProps::from_master(&mp).expect("WidgetProps");
    let host = mgr.get_element(0x1000_022C).expect("gmSkillUI");
    let list = mgr
        .find_in_subtree(host, panels::statpanel::LIST)
        .expect("the skill page's list");
    // A header and twelve rows, three times over: 39 rows of 20 px against a
    // 160-px box — the retail character's own shape, near enough.
    let mut templates: Vec<usize> = Vec::new();
    for header in [1usize, 2, 3] {
        templates.push(header);
        templates.extend(std::iter::repeat(0usize).take(12));
    }
    let rows = mgr
        .listbox_set_items_from(&set, &wp, list, &templates)
        .expect("row clones");
    Some((mp, mgr, list, rows))
}

/// A probe that hands every §4.6 stat row an icon — the draw item board
/// defect 60(b) was about.
struct IconProbe;
impl ac_ui::binding::Bindings for IconProbe {
    fn meter(&self, _: u32) -> Option<ac_ui::binding::MeterValue> {
        None
    }
    fn text(&self, _: u32) -> Option<String> {
        None
    }
    fn icon_in(&self, sc: ac_ui::binding::Scope, id: u32) -> Option<ac_ui::binding::BoundIcon> {
        (sc.host == panels::statpanel::LIST && id == panels::statpanel::ROW_ICON).then_some(
            ac_ui::binding::BoundIcon {
                surface: 0x0600_0F93,
                layers: ac_ui::IconComposite::default(),
                blit: ac_ui::IconBlit::Normal,
            },
        )
    }
}

fn probe_ctx(mp: &MasterProperty) -> ac_ui::draw::DrawCtx<'_> {
    ac_ui::draw::DrawCtx {
        text_props: ac_ui::draw::TextProps::from_master(mp),
        ..Default::default()
    }
}

/// **`widgets.md` §4.8.2's clip is a property of the TREE, not of the item
/// kind** — board defect 60(b). `UIRegion::DrawChildren` intersects a
/// child's box with the parent's clip box and passes that down, so every
/// draw item emitted inside an element carries its ancestor chain's running
/// intersection. Before this, only `Image` and `Text` carried one: the
/// `Icon` kind carried none at all, and the Skills tab's row icons drew in a
/// column down the screen well below the panel while the row TEXT beside
/// them clipped correctly — same list, same rows, different kind.
///
/// Gated as a law rather than as a symptom: EVERY item the walk emits must
/// carry a clip, and no item may paint outside it. The symptom is checked
/// too, because a law with no witness is not evidence.
#[test]
fn every_draw_item_kind_carries_its_ancestor_clip() {
    let Some((mp, mgr, list, rows)) = overflowing_stat_list() else {
        eprintln!("AC_INSTALL unset — skipping the §4.8.2 clip gate");
        return;
    };
    let ctx = probe_ctx(&mp);
    let root = mgr.get_element(GAMEPLAY_ROOT).expect("gameplay root");
    let items = ac_ui::draw::build_draw_list(&mgr, root, &IconProbe, &ctx);
    assert!(items.len() > 100, "only {} draw items", items.len());

    // 1. The law. Nothing the walk emits is unclipped, and nothing paints
    //    outside its clip. (A `None` clip is legal only for the items a
    //    CALLER appends after the walk — the drag ghost, the cursor — which
    //    are not in this list.)
    //
    //    The two SURFACE BRACKETS are not painted kinds and carry no clip of
    //    their own: `widgets.md` §3.2.3 step 7 has `DrawChildren` SKIP a child
    //    that owns an object ("it is its own surface"), §3.1.1 item 2 keeps it
    //    off its ancestor's surface, and §4.8.2 item 2's running intersection
    //    is "seeded at a root by its own surface size". So a bracket is where a
    //    clip chain STARTS, and the law it owes is the seed: nothing inside it
    //    is clipped wider than the surface's own box.
    let inside = |c: &Rect, s: &Rect| {
        c.w <= 0
            || c.h <= 0
            || (c.x >= s.x && c.y >= s.y && c.x + c.w <= s.x + s.w && c.y + c.h <= s.y + s.h)
    };
    let mut open: Vec<Rect> = Vec::new();
    let mut painted = 0usize;
    for it in &items {
        match it {
            ac_ui::draw::DrawItem::SurfaceBegin { full, .. } => {
                open.push(*full);
                continue;
            }
            ac_ui::draw::DrawItem::SurfaceEnd => {
                open.pop().expect("a SurfaceEnd closes an open surface");
                continue;
            }
            _ => {}
        }
        let Some(c) = it.clip() else {
            panic!("a {it:?} came out of the walk with no clip — §4.8.2 is per-TREE, not per-kind");
        };
        assert!(
            c.w >= 0 && c.h >= 0,
            "an empty clip must be empty, not negative: {c:?}"
        );
        // §3.1: an element's media reaches the screen only through an object's
        // surface — so every painted item sits inside an open one.
        let surface = open
            .last()
            .unwrap_or_else(|| panic!("a {it:?} was emitted outside every surface"));
        assert!(
            inside(&c, surface),
            "a {it:?} is clipped wider than its surface {surface:?} — §4.8.2's seed"
        );
        painted += 1;
    }
    assert!(open.is_empty(), "{} surfaces left open", open.len());
    assert!(painted > 100, "only {painted} painted items");

    // 2. The witness. The list is 160 px tall and holds 39 rows of 20, so
    //    most row icons are emitted below its box — and every one of them
    //    must be clipped to nothing there.
    let lr = mgr.abs_rect(list);
    let icons: Vec<_> = items
        .iter()
        .filter(|it| {
            matches!(it, ac_ui::draw::DrawItem::Icon { element, .. }
                if *element == panels::statpanel::ROW_ICON)
        })
        .collect();
    assert_eq!(
        icons.len(),
        rows.len() - 3,
        "one icon per stat row (the three headers have none)"
    );
    let escaped: usize = icons
        .iter()
        .filter(|it| {
            let r = it.rect();
            let c = it.clip().expect("checked above");
            // Any pixel of this icon that would actually be painted, below
            // the list's own box, is an escape.
            r.y + r.h.min(c.h.max(0)) > lr.y + lr.h && c.h > 0
        })
        .count();
    assert_eq!(
        escaped, 0,
        "{escaped} row icons paint below the list box — the defect-60(b) column"
    );
    // And the check is not vacuous: most of the rows ARE off the bottom.
    let off = icons.iter().filter(|it| it.rect().y >= lr.y + lr.h).count();
    assert!(
        off > icons.len() / 2,
        "only {off} of {} icons are past the list box — this rig no longer overflows",
        icons.len()
    );
}

/// **`widgets.md` §4.3's content origin: a ListBox lays its items out from
/// `(−scrollX, −scrollY)`** — board defect 60(a). `scroll_commit` has always
/// written the offset (defect 8 wired the whole §4.8 gesture set), and
/// `draw::item_cell_rects` reads it for an ItemList's CELLS — but nothing
/// read it for a ListBox's CHILDREN, so the Skills list's bar was correctly
/// enabled, dragged, moved its thumb, reported a new position, and the rows
/// did not move. The published paper size was never the problem: it is
/// asserted here so a future reader does not go looking for it again.
///
/// Both readers are gated, because the draw walk and the hit test sharing
/// ONE definition is the point of `UiManager::content_origin`.
#[test]
fn a_listboxs_rows_ride_its_scrollbar() {
    let Some((mp, mut mgr, list, rows)) = overflowing_stat_list() else {
        eprintln!("AC_INSTALL unset — skipping the §4.3 scroll-origin gate");
        return;
    };
    // The paper size is published, and the bar is enabled: the content is
    // 39 rows of 20 px against a 160-px box.
    let area = mgr
        .scroll_area(list, false)
        .expect("the stat list binds a vertical bar");
    assert_eq!(
        (area.content, area.visible, area.step),
        (rows.len() as i32 * 20, mgr.elements[list].rect.h, 20),
        "§4.3's paper size"
    );
    assert!(area.enabled(), "a 780-px paper in a 160-px box overflows");
    let bar = area.bar.expect("the bar element");

    let ctx = probe_ctx(&mp);
    let root = mgr.get_element(GAMEPLAY_ROOT).expect("gameplay root");
    let row_tops = |mgr: &UiManager| -> Vec<i32> {
        ac_ui::draw::build_draw_list(mgr, root, &IconProbe, &ctx)
            .iter()
            .filter_map(|it| match it {
                ac_ui::draw::DrawItem::Icon { element, rect, .. }
                    if *element == panels::statpanel::ROW_ICON =>
                {
                    Some(rect.y)
                }
                _ => None,
            })
            .collect()
    };
    let before = row_tops(&mgr);
    let first_row_before = mgr.abs_rect(rows[1]);

    // One wheel notch — one row (§4.8's step).
    let input = ac_ui::input::InputProps::from_master(&mp);
    let moved = ac_ui::input::scroll_by_lines(&mut mgr, bar, &input.scroll, 1);
    assert!(moved.is_some(), "the bar has travel and must move");
    assert_eq!(mgr.elements[list].scroll_offset, (0, area.step));

    // The DRAW moves…
    let after = row_tops(&mgr);
    assert_eq!(after.len(), before.len(), "the same rows are emitted");
    assert!(
        before
            .iter()
            .zip(&after)
            .all(|(b, a)| a == &(b - area.step)),
        "every row must rise by one step; before {before:?} after {after:?}"
    );
    // …and the round trip restores every row top EXACTLY. This is the one
    // witness here that cannot be a coincidence of the rig, which is why the
    // live `--probe-ui` row ended up asserting the same identity: two earlier
    // formulations there ("one more row came into view"; "the first wholly
    // visible row advances by one") both held on one character's saved panel
    // height and not on another's, and both failed honestly rather than passing
    // for the wrong reason.
    ac_ui::input::scroll_commit(&mut mgr, bar, &input.scroll, 0.0);
    assert_eq!(mgr.elements[list].scroll_offset, (0, 0));
    assert_eq!(
        row_tops(&mgr),
        before,
        "scrolling back restores every row top"
    );
    let _ = ac_ui::input::scroll_by_lines(&mut mgr, bar, &input.scroll, 1);

    // …and the HIT TEST moves with it, through the same definition.
    let first_row_after = mgr.abs_rect(rows[1]);
    assert_eq!(
        first_row_after.y,
        first_row_before.y - area.step,
        "abs_rect must carry §4.3's content origin too, or a scrolled row \
         draws in one place and answers clicks in another"
    );
}

/// `panels.md` §6.2.2.1 (VT1): the selection footer's title is a composite in
/// the four colours `0x1000024E` authors, and `widgets.md` §4.5's main pass
/// inks every glyph with its own `m_color` — so the vitae parenthetical is
/// PALE CYAN on the same line as the white stem. The live witness
/// (2026-09-16, retail `ScreenShot00145` "Heavy Weapons: 340 (-18)") had ours
/// white: the rasteriser coloured a whole line with the run that opened it.
///
/// The spans are what `StatPanelBindings::footer_title` answers under vitae
/// 0.95 (pinned to retail's numbers in `acre::inq`'s tests); this is the
/// other half — the real element's palette, the real font, and the production
/// compose body.
#[test]
fn the_vitae_parenthetical_draws_pale_cyan_beside_a_white_stem() {
    let Some((mp, _)) = load_layouts() else {
        eprintln!("AC_INSTALL unset — skipping the footer-title colour gate");
        return;
    };
    let Some(mgr) = build_gameplay() else {
        return;
    };
    let install = std::env::var("AC_INSTALL").expect("checked above");
    let mut portal = Container::open(&std::path::Path::new(&install).join("client_portal.dat"))
        .expect("client_portal.dat");
    const STEM: &str = "Heavy Weapons: 340";
    const VITAE: &str = " (-18)";
    struct Title;
    impl ac_ui::binding::Bindings for Title {
        fn meter(&self, _: u32) -> Option<ac_ui::binding::MeterValue> {
            None
        }
        fn text(&self, _: u32) -> Option<String> {
            None
        }
        fn text_indexed(&self, id: u32) -> Option<Vec<ac_ui::binding::TextSpan>> {
            (id == panels::statpanel::FOOTER_TITLE).then(|| {
                vec![
                    ac_ui::binding::TextSpan::new(STEM, 0),
                    ac_ui::binding::TextSpan::new(VITAE, 3),
                ]
            })
        }
    }
    let ctx = probe_ctx(&mp);
    let host = mgr.get_element(0x1000_022C).expect("gmSkillUI");
    let items: Vec<ac_ui::draw::DrawItem> = ac_ui::draw::build_draw_list(&mgr, host, &Title, &ctx)
        .into_iter()
        .filter(|it| {
            matches!(it, ac_ui::draw::DrawItem::Text { element, .. }
                if *element == panels::statpanel::FOOTER_TITLE)
        })
        .take(1)
        .collect();
    let Some(ac_ui::draw::DrawItem::Text {
        rect, spans, style, ..
    }) = items.first()
    else {
        panic!("the skill page draws its footer title");
    };
    const WHITE: u32 = 0xFFFF_FFFF;
    const PALE_CYAN: u32 = 0xFF7F_FFFF;
    assert_eq!(
        spans,
        &vec![(STEM.to_string(), WHITE), (VITAE.to_string(), PALE_CYAN)],
        "0x1000024E's own font_colors resolve index 0 white and index 3 pale cyan"
    );
    let did = style.font.expect("the title names a font");
    // Item UM3: the FONT record with its A8 layers linked, as `debugline::load_font` reads it.
    let atlas = std::sync::Arc::new(acre::debugline::load_font(&mut portal, did).expect("atlas"));
    let (w, h) = ((rect.x + rect.w + 8) as u32, (rect.y + rect.h + 8) as u32);
    let frame = ac_ui::draw::compose_with(
        &items,
        w,
        h,
        &mut |_| None,
        &mut |_| Some(atlas.clone()),
        &mut |_, _| None,
    );
    // Every solidly inked pixel of the title is either white (the stem) or
    // pale cyan (the parenthetical) — a glyph's antialiased rim is darker in
    // every channel, never another hue — and every cyan pixel sits to the
    // RIGHT of every white one: one line, two colours, in append order.
    let (mut white_x, mut cyan_x) = (Vec::new(), Vec::new());
    for y in rect.y.max(0)..(rect.y + rect.h).min(h as i32) {
        for x in rect.x.max(0)..(rect.x + rect.w).min(w as i32) {
            let o = ((y as u32 * w + x as u32) * 4) as usize;
            let (r, g, b, a) = (
                i32::from(frame[o]),
                i32::from(frame[o + 1]),
                i32::from(frame[o + 2]),
                frame[o + 3],
            );
            if a < 200 || g == 0 {
                continue;
            }
            if r == g && g == b {
                white_x.push(x);
            } else if g == b && (r * 2 - g).abs() <= 3 {
                cyan_x.push(x);
            } else {
                panic!("a title pixel at ({x}, {y}) is neither white nor pale cyan: {r} {g} {b}");
            }
        }
    }
    assert!(!white_x.is_empty(), "the stem inks white");
    assert!(!cyan_x.is_empty(), "the parenthetical inks pale cyan");
    assert!(
        white_x.iter().max() < cyan_x.iter().min(),
        "the cyan run follows the white one on the same line"
    );
}

//! A1 gate: the visibility-toggle action path (`framework.md` §3.16) and the
//! docked region's action→effect policy (`panels.md` §5.4) over the REAL
//! classic_gameplay tree. Structural + behavioural, no pixels: the toggle
//! registry is exactly the DAT's authored 0x57 rows (all ToggleType 1), the
//! toolbar buttons join to their panels by `UICore_Element_PanelID`, firing
//! an action swaps the ONE docked view (never two at once), a transient
//! overlay restores the panel it covered, and a button is lit IFF its panel
//! is the shown one.
//!
//! Needs the real interface DAT; with `$AC_INSTALL` unset it skips.

use std::collections::BTreeSet;

use ac_dat::enummapper::{EnumMapper, EnumMapperChain, INPUT_ACTIONS, INPUT_ACTIONS_BASE};
use ac_dat::uilayout::{LayoutDesc, MasterProperty};
use ac_dat::Container;
use ac_types::DataId;
use ac_ui::draw::{BUTTON_CHECKED, BUTTON_NORMAL};
use ac_ui::input::InputProps;
use ac_ui::panels;
use ac_ui::resolve::LayoutSet;
use ac_ui::toggles::{do_visibility_toggle_action, illuminate, DockedRegion, ToggleRegistry};
use ac_ui::tree::{UiManager, Widget, WidgetProps, TAB_ACTIVE, TAB_INACTIVE};

const GAMEPLAY_LAYOUT: u32 = 0x2100_0005;
const GAMEPLAY_ROOT: u32 = 0x1000_0495;
const CONTENT_SHELL: u32 = 0x1000_05FF;
const TAB_CONTAINER: u32 = 0x1000_0180;
const TAB_INVENTORY: u32 = 0x1000_018B;
const TAB_SOCIAL: u32 = 0x1000_018F;
const TAB_CHARINFO: u32 = 0x1000_0183;
const SUB_ALLEGIANCE: u32 = 0x1000_0291;
const SUB_FELLOWSHIP: u32 = 0x1000_0292;
const TOOLBAR_INVENTORY: u32 = 0x1000_01B1;
const TOOLBAR_SOCIAL: u32 = 0x1000_0197;
const CHAT_BUTTON_1: u32 = 0x1000_0522;
const INDICATOR_BURDEN: u32 = 0x1000_00F7;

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

struct Rig {
    mgr: UiManager,
    props: InputProps,
    wprops: WidgetProps,
    reg: ToggleRegistry,
    docked: DockedRegion,
}

/// The tree as acre stands it up: hide defaults, the 3D window hidden,
/// the toggle registry read off the tree, the docked region initialised.
fn build(dat: &Dat) -> Rig {
    let mut mgr = UiManager::new();
    mgr.register_engine_widgets();
    panels::register_game_widgets(&mut mgr);
    mgr.create_root_by_did(&dat.set, GAMEPLAY_LAYOUT, GAMEPLAY_ROOT)
        .expect("classic_gameplay builds");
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
    let props = InputProps::from_master(&dat.mp);
    let wprops = WidgetProps::from_master(&dat.mp).expect("widget props");
    let reg = ToggleRegistry::from_tree(&mgr, &props);
    let mut docked = DockedRegion::new(&mgr, CONTENT_SHELL, TAB_CONTAINER).expect("docked region");
    docked.init(&mut mgr, Some(&wprops));
    Rig {
        mgr,
        props,
        wprops,
        reg,
        docked,
    }
}

impl Rig {
    /// A key / button firing `name`: the manager's toggle broadcast, then
    /// the docked region hearing each 0x18 (exactly acre's `toggle`).
    fn fire(&mut self, dat: &Dat, name: &str) {
        let a = dat
            .actions
            .id_for(name)
            .unwrap_or_else(|| panic!("{name} is not an InputActions name"));
        let flips = do_visibility_toggle_action(&mut self.mgr, Some(&self.wprops), &self.reg, a);
        assert!(!flips.is_empty(), "{name} flipped nothing");
        for f in flips {
            self.docked
                .on_flip(&mut self.mgr, &self.props, Some(&self.wprops), f);
        }
    }

    fn shown(&self, id: u32) -> bool {
        self.mgr
            .get_element(id)
            .is_some_and(|i| self.mgr.is_shown(i))
    }

    fn state(&self, id: u32) -> u32 {
        self.mgr.elements[self.mgr.get_element(id).unwrap()].cur_state
    }

    fn shown_tabs(&self) -> Vec<u32> {
        self.mgr.elements[self.docked.container]
            .children
            .iter()
            .filter(|&&t| self.mgr.is_shown(t))
            .map(|&t| self.mgr.elements[t].desc.element_id)
            .collect()
    }

    fn window(&self, wid: u32) -> usize {
        (0..self.mgr.elements.len())
            .find(|&i| self.props.window_id_of(&self.mgr, i) == Some(wid))
            .unwrap_or_else(|| panic!("window {wid} missing"))
    }
}

#[test]
fn the_toggle_registry_is_the_dats_authored_rows_and_the_toolbar_joins_by_panel_id() {
    let Some(dat) = load() else {
        eprintln!("AC_INSTALL unset — skipping the toggle-registry gate");
        return;
    };
    let rig = build(&dat);
    let (mgr, props, reg) = (&rig.mgr, &rig.props, &rig.reg);
    // §5.4.1: the registry is exactly the 0x57 rows classic_gameplay carries
    // (the 41st row is classic_keyboard's own root, a separate layout); every
    // one authors ToggleType 1; every action is a Toggle* name.
    assert_eq!(reg.len(), 40, "0x57 rows in the classic_gameplay tree");
    let mut names = BTreeSet::new();
    for a in reg.actions() {
        let name =
            String::from_utf8_lossy(dat.actions.name_for(a).expect("named action")).into_owned();
        assert!(name.starts_with("Toggle"), "{name} is a Toggle* action");
        for &(_, ty) in reg.targets(a) {
            assert_eq!(ty, 1, "{name}: ToggleType");
        }
        names.insert(name);
    }
    for want in [
        "ToggleInventoryPanel",
        "ToggleAllegiancePanel",
        "ToggleFellowshipPanel",
        "ToggleGameplayOptionsPanel",
        "ToggleCharacterInfoPanel",
        "ToggleLinkStatusPanel",
        "ToggleVitaePanel",
        "ToggleFloatingChatWindow1",
        "ToggleFloatingChatWindow4",
        "ToggleFloatingExaminationWindow",
        "ToggleKeyboardPanel",
    ] {
        assert!(names.contains(want), "{want} registered");
    }
    // §5.4.3: the 16 content tabs carry PanelID; the transient overlays
    // author RestoreLastOpenPanelWhenClosed (what the DAT authors, row for
    // row — 8 of the 16 in this tree).
    let container = mgr.get_element(TAB_CONTAINER).unwrap();
    let tabs = &mgr.elements[container].children;
    assert_eq!(tabs.len(), 16);
    let mut pids = BTreeSet::new();
    let mut transient = BTreeSet::new();
    for &t in tabs {
        let pid = props.panel_id_of(mgr, t).unwrap_or_else(|| {
            panic!(
                "tab {:#010X} has no PanelID",
                mgr.elements[t].desc.element_id
            )
        });
        assert!(pids.insert(pid), "PanelID {pid} is unique");
        assert!(
            reg.action_of(t).is_some(),
            "tab PanelID {pid} registered a toggle"
        );
        if props.restore_last_of(mgr, t) {
            transient.insert(mgr.elements[t].desc.element_id);
        }
    }
    assert_eq!(
        transient,
        [
            0x1000_0181u32, // abuse
            0x1000_0182,    // book
            0x1000_0183,    // characterinfo
            0x1000_0184,    // +effects
            0x1000_0187,    // linkstatus
            0x1000_0188,    // minigame
            0x1000_0189,    // urgentassistance
            0x1000_018A,    // vitae
        ]
        .into_iter()
        .collect::<BTreeSet<u32>>(),
        "the tabs authoring RestoreLastOpenPanelWhenClosed"
    );
    // §5.4.4: the 7 toolbar buttons carry PanelID = their target tab's, and
    // fire that tab's own toggle action; the 6 indicators carry none.
    let toolbar = rig.window(10);
    let mut toolbar_buttons = 0;
    for i in 0..mgr.elements.len() {
        if !mgr.is_descendant(i, toolbar) || mgr.elements[i].widget != Widget::Button {
            continue;
        }
        let Some(a) = props.click_action_of(mgr, i) else {
            continue;
        };
        let pid = props
            .panel_id_of(mgr, i)
            .expect("toolbar button carries PanelID");
        let targets = reg.targets(a);
        assert_eq!(
            targets.len(),
            1,
            "one registered element per toolbar action"
        );
        assert_eq!(
            props.panel_id_of(mgr, targets[0].0),
            Some(pid),
            "button {:#010X}: its PanelID is its target tab's",
            mgr.elements[i].desc.element_id
        );
        toolbar_buttons += 1;
    }
    assert_eq!(toolbar_buttons, 7);
    for (_, id) in panels::indicators::indicator_elements(mgr) {
        let i = mgr.get_element(id).unwrap();
        assert!(
            props.panel_id_of(mgr, i).is_none(),
            "indicator {id:#010X} has no PanelID"
        );
        assert!(
            props.click_action_of(mgr, i).is_some(),
            "indicator {id:#010X} fires a click action"
        );
    }
}

#[test]
fn the_docked_region_shows_one_panel_at_a_time_and_an_overlay_restores_what_it_covered() {
    let Some(dat) = load() else {
        eprintln!("AC_INSTALL unset — skipping the docked-region gate");
        return;
    };
    let mut rig = build(&dat);
    // SetupChildren: idle — the shell and every tab hidden.
    assert!(!rig.shown(CONTENT_SHELL));
    assert!(rig.shown_tabs().is_empty());
    assert_eq!(rig.docked.shown(), None);

    // F12: the inventory, alone.
    rig.fire(&dat, "ToggleInventoryPanel");
    assert!(rig.shown(CONTENT_SHELL));
    assert_eq!(rig.shown_tabs(), vec![TAB_INVENTORY]);
    assert_eq!(rig.docked.shown(), Some(7));

    // F3: the allegiance PAGE toggle swaps the view to the social tab on its
    // allegiance page — one panel shown, the inventory gone (§5.4.3).
    rig.fire(&dat, "ToggleAllegiancePanel");
    assert_eq!(rig.shown_tabs(), vec![TAB_SOCIAL]);
    assert_eq!(rig.docked.shown(), Some(12));
    assert!(rig.shown(SUB_ALLEGIANCE) && !rig.shown(SUB_FELLOWSHIP));
    // §4.4's tab law: the allegiance tab raised, the others inactive.
    let social = rig.mgr.get_element(TAB_SOCIAL).unwrap();
    let pages = rig.mgr.panel_pages(&rig.wprops, social);
    assert!(pages.len() >= 2, "classic_social declares its pages");
    for p in &pages {
        let t = rig.mgr.find_in_subtree(social, p.tab).expect("tab element");
        let want = if p.page == SUB_ALLEGIANCE {
            TAB_ACTIVE
        } else {
            TAB_INACTIVE
        };
        assert_eq!(
            rig.mgr.elements[t].cur_state, want,
            "tab for page {:#010X}",
            p.page
        );
    }

    // F4 while allegiance shows: the SAME window switches page (F3 and F4
    // are different actions on different roots — not two windows).
    rig.fire(&dat, "ToggleFellowshipPanel");
    assert_eq!(rig.shown_tabs(), vec![TAB_SOCIAL]);
    assert!(rig.shown(SUB_FELLOWSHIP) && !rig.shown(SUB_ALLEGIANCE));
    // F4 again: closes the view (§5.4.2 "F-again closes").
    rig.fire(&dat, "ToggleFellowshipPanel");
    assert!(!rig.shown(CONTENT_SHELL));
    assert_eq!(rig.docked.shown(), None);
    // F3 from idle opens straight onto allegiance, whatever page was last.
    rig.fire(&dat, "ToggleAllegiancePanel");
    assert_eq!(rig.docked.shown(), Some(12));
    assert!(rig.shown(SUB_ALLEGIANCE) && !rig.shown(SUB_FELLOWSHIP));

    // The toolbar's social button fires the TAB toggle: closes it.
    rig.fire(&dat, "ToggleSocialPanel");
    assert!(!rig.shown(CONTENT_SHELL));

    // A transient overlay over the inventory restores it when closed.
    rig.fire(&dat, "ToggleInventoryPanel");
    rig.fire(&dat, "ToggleCharacterInfoPanel");
    assert_eq!(rig.shown_tabs(), vec![TAB_CHARINFO]);
    assert_eq!(rig.docked.shown(), Some(3));
    assert_eq!(rig.docked.pending_restore(), Some(7));
    rig.fire(&dat, "ToggleCharacterInfoPanel");
    assert_eq!(rig.shown_tabs(), vec![TAB_INVENTORY]);
    assert_eq!(rig.docked.shown(), Some(7));
    assert_eq!(rig.docked.pending_restore(), None);
    // A plain content panel over the inventory does NOT restore it.
    rig.fire(&dat, "ToggleSocialPanel");
    assert_eq!(rig.docked.shown(), Some(12));
    rig.fire(&dat, "ToggleSocialPanel");
    assert!(!rig.shown(CONTENT_SHELL));

    // Hiding a panel that is not the shown one does nothing (§5.4.3).
    rig.fire(&dat, "ToggleInventoryPanel");
    let props = rig.props;
    rig.docked
        .recv_set_panel_visibility(&mut rig.mgr, &props, Some(&rig.wprops), 12, false);
    assert_eq!(rig.docked.shown(), Some(7));

    // A chat-window toggle flips ONLY that window (§5.4.1's first group).
    let w2 = rig.window(2);
    let before = rig.mgr.elements[w2].visible;
    rig.fire(&dat, "ToggleFloatingChatWindow1");
    assert_ne!(rig.mgr.elements[w2].visible, before);
    assert_eq!(rig.docked.shown(), Some(7), "the docked view is untouched");
    rig.fire(&dat, "ToggleFloatingChatWindow1");
    assert_eq!(rig.mgr.elements[w2].visible, before);
}

#[test]
fn a_button_is_lit_iff_its_panel_is_the_shown_one() {
    let Some(dat) = load() else {
        eprintln!("AC_INSTALL unset — skipping the illumination gate");
        return;
    };
    let mut rig = build(&dat);
    let relight = |rig: &mut Rig| {
        let shown = rig.docked.shown();
        illuminate(&mut rig.mgr, &rig.props, &rig.reg, shown);
    };
    relight(&mut rig);
    assert_eq!(rig.state(TOOLBAR_INVENTORY), BUTTON_NORMAL);
    assert_eq!(rig.state(TOOLBAR_SOCIAL), BUTTON_NORMAL);

    // Opened by the KEY, not the button: the button lights anyway.
    rig.fire(&dat, "ToggleAllegiancePanel");
    relight(&mut rig);
    assert_eq!(rig.state(TOOLBAR_SOCIAL), BUTTON_CHECKED);
    assert_eq!(rig.state(TOOLBAR_INVENTORY), BUTTON_NORMAL);

    // The view swaps: so does the light.
    rig.fire(&dat, "ToggleInventoryPanel");
    relight(&mut rig);
    assert_eq!(rig.state(TOOLBAR_INVENTORY), BUTTON_CHECKED);
    assert_eq!(rig.state(TOOLBAR_SOCIAL), BUTTON_NORMAL);

    // An indicator never lights off panel visibility — its state is the
    // §6.12 law (the DAT default here: burden 0xE).
    rig.fire(&dat, "ToggleCharacterInfoPanel");
    relight(&mut rig);
    assert_eq!(rig.docked.shown(), Some(3));
    assert_eq!(rig.state(INDICATOR_BURDEN), 0xE);
    assert_eq!(
        rig.state(TOOLBAR_INVENTORY),
        BUTTON_NORMAL,
        "covered, so unlit"
    );

    // The chat-band button follows its WINDOW's visibility.
    let w2 = rig.window(2);
    rig.mgr.set_visible(w2, false);
    relight(&mut rig);
    assert_eq!(rig.state(CHAT_BUTTON_1), BUTTON_NORMAL);
    rig.fire(&dat, "ToggleFloatingChatWindow1");
    assert!(rig.mgr.elements[w2].visible);
    relight(&mut rig);
    assert_eq!(rig.state(CHAT_BUTTON_1), BUTTON_CHECKED);

    // A pressed button (state 3) keeps its look until release.
    let inv = rig.mgr.get_element(TOOLBAR_INVENTORY).unwrap();
    rig.mgr.set_state(inv, 3);
    relight(&mut rig);
    assert_eq!(rig.state(TOOLBAR_INVENTORY), 3);
}

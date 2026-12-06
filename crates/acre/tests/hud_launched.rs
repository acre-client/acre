//! A1 gate: the status toolbar's launched windows (`panels.md` §6.13–§6.16)
//! over the REAL classic_gameplay tree. Structural + binding, no pixels:
//! each window root is in the tree with the element its `Update` writes,
//! the DAT registers each window for its §6.12 toggle action (open/close by
//! the same action), the two effects windows are ONE body instanced twice
//! (same ids, two tree indices) whose rows and info text route by the
//! window root through `Scope::outer`, and the row template's fixed
//! children carry the spec's ids.
//!
//! Needs the real DATs; with `$AC_INSTALL` unset it skips.

use ac_dat::spell::{SpellComponentTable, SpellTable, SPELL_COMPONENT_TABLE_DID, SPELL_TABLE_DID};
use ac_dat::stringtable::{NumberFormat, StringTable};
use ac_dat::uilayout::{LayoutDesc, MasterProperty};
use ac_dat::Container;
use ac_magic::{EnchantmentRegistry, SpellBook};
use ac_proto::magicevents::{Enchantment, StatMod};
use ac_types::DataId;
use ac_ui::draw::{build_draw_list, DrawCtx, DrawItem, StringTables, TextProps};
use ac_ui::input::InputProps;
use ac_ui::panels::{self, characterinfo, effects, linkstatus, vitae};
use ac_ui::resolve::LayoutSet;
use ac_ui::toggles::{do_visibility_toggle_action, DockedRegion, ToggleRegistry};
use ac_ui::tree::{UiManager, Widget, WidgetProps};
use acre::panels::launched::{
    effect_rows, EffectsBindings, EffectsWindow, LinkStatusBindings, Strings,
};

const GAMEPLAY_LAYOUT: u32 = 0x2100_0005;
const GAMEPLAY_ROOT: u32 = 0x1000_0495;
const CONTENT_SHELL: u32 = 0x1000_05FF;
const TAB_CONTAINER: u32 = 0x1000_0180;

struct Dat {
    mp: MasterProperty,
    set: LayoutSet,
    strings: StringTables,
    spells: SpellBook,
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
    let mut read = |did: u32| -> Option<Vec<u8>> {
        let e = portal.lookup(DataId(did)).ok()??;
        portal.read(&e).ok()
    };
    let spells = SpellTable::parse(&read(SPELL_TABLE_DID.raw())?).ok()?;
    let comps = SpellComponentTable::parse(&read(SPELL_COMPONENT_TABLE_DID.raw())?).ok()?;
    Some(Dat {
        mp,
        set,
        strings,
        spells: SpellBook::new(spells, comps),
    })
}

struct Rig {
    mgr: UiManager,
    props: InputProps,
    wprops: WidgetProps,
    reg: ToggleRegistry,
    docked: DockedRegion,
    root: usize,
}

fn build(dat: &Dat) -> Rig {
    let mut mgr = UiManager::new();
    mgr.register_engine_widgets();
    panels::register_game_widgets(&mut mgr);
    let root = mgr
        .create_root_by_did(&dat.set, GAMEPLAY_LAYOUT, GAMEPLAY_ROOT)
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
        root,
    }
}

impl Rig {
    fn fire(&mut self, action: u32) {
        let flips =
            do_visibility_toggle_action(&mut self.mgr, Some(&self.wprops), &self.reg, action);
        assert!(!flips.is_empty(), "{action:#x} flipped nothing");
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
    /// The tab element a launched window lives under (§5.2, by PanelID).
    fn tab(&self, pid: u32) -> usize {
        self.docked
            .tab_of(&self.mgr, &self.props, pid)
            .unwrap_or_else(|| panic!("no panel-shell tab carries PanelID {pid}"))
    }
    fn tab_id(&self, pid: u32) -> u32 {
        self.mgr.elements[self.tab(pid)].desc.element_id
    }
    fn under(&self, pid: u32, id: u32) -> Option<usize> {
        self.mgr.find_in_subtree(self.tab(pid), id)
    }
}

/// Every launched window: its PanelID, the element its text binds to, its
/// toggle action.
const WINDOWS: [(&str, u32, u32, u32); 5] = [
    (
        "characterinfo",
        characterinfo::PANEL_ID,
        characterinfo::TEXT,
        characterinfo::TOGGLE_ACTION,
    ),
    (
        "linkstatus",
        linkstatus::PANEL_ID,
        linkstatus::TEXT,
        linkstatus::TOGGLE_ACTION,
    ),
    (
        "effects+",
        effects::PANEL_ID_BENEFICIAL,
        effects::INFO_TEXT,
        effects::TOGGLE_BENEFICIAL,
    ),
    (
        "effects-",
        effects::PANEL_ID_HARMFUL,
        effects::INFO_TEXT,
        effects::TOGGLE_HARMFUL,
    ),
    ("vitae", vitae::PANEL_ID, vitae::TEXT, vitae::TOGGLE_ACTION),
];

#[test]
fn launched_windows_are_in_the_tree_and_toggle_by_their_action() {
    let Some(dat) = load() else {
        eprintln!("AC_INSTALL unset — skipping");
        return;
    };
    let mut rig = build(&dat);
    for (name, pid, text, action) in WINDOWS {
        let r = rig.tab(pid);
        let root = rig.tab_id(pid);
        assert!(
            rig.mgr.find_in_subtree(r, text).is_some(),
            "{name}: text element {text:#x} not under its tab {root:#x}"
        );
        // §6.12: the DAT registers the window (its tab) for its toggle action.
        let targets = rig.reg.targets(action);
        assert!(
            targets.iter().any(|(i, _)| *i == r),
            "{name}: toggle {action:#x} does not register tab {root:#x} (targets {targets:?})"
        );
        assert!(!rig.shown(root), "{name}: shown before its action");
        rig.fire(action);
        assert!(rig.shown(root), "{name}: the action did not show it");
        rig.fire(action);
        assert!(!rig.shown(root), "{name}: the action again did not hide it");
    }
}

#[test]
fn effects_body_is_one_layout_instanced_twice() {
    let Some(dat) = load() else {
        eprintln!("skip: AC_INSTALL unset or DAT missing");
        return;
    };
    let mut rig = build(&dat);
    let list_b = rig
        .under(effects::PANEL_ID_BENEFICIAL, effects::LIST)
        .expect("+ list");
    let list_h = rig
        .under(effects::PANEL_ID_HARMFUL, effects::LIST)
        .expect("- list");
    assert_ne!(list_b, list_h, "two ListBox instances share the id");
    assert_eq!(rig.mgr.elements[list_b].widget, Widget::ListBox);
    let info_b = rig
        .under(effects::PANEL_ID_BENEFICIAL, effects::INFO_TEXT)
        .expect("+ info");
    let info_h = rig
        .under(effects::PANEL_ID_HARMFUL, effects::INFO_TEXT)
        .expect("- info");
    assert_ne!(info_b, info_h);
    // A cloned row is the template root 0x10000128 with the three fixed
    // children (§6.15 / widgets.md §4.6).
    rig.mgr
        .listbox_set_items(&dat.set, &rig.wprops, list_b, 1)
        .expect("one row clones");
    let row = rig.mgr.list_items(list_b)[0];
    assert_eq!(rig.mgr.elements[row].desc.element_id, effects::ROW_ROOT);
    for id in [effects::ROW_ICON, effects::ROW_NAME, effects::ROW_VALUE] {
        assert!(
            rig.mgr.find_in_subtree(row, id).is_some(),
            "row clone lacks {id:#x}"
        );
    }
    // The §6.12 identity: the two roots carry `UI_Effects_EffectsUIType` 1 / 2.
    let prop = dat
        .mp
        .name_id(b"UI_Effects_EffectsUIType")
        .expect("EffectsUIType");
    let ty = |pid: u32| match rig.mgr.elements[rig.tab(pid)].inq_property(prop) {
        Some(ac_dat::uilayout::PropValue::Integer(v))
        | Some(ac_dat::uilayout::PropValue::Enum(v)) => *v,
        other => panic!("panel {pid}: {other:?}"),
    };
    assert_eq!(
        (
            ty(effects::PANEL_ID_BENEFICIAL),
            ty(effects::PANEL_ID_HARMFUL)
        ),
        (1, 2)
    );
}

fn ench(spell: u16, layer: u16, duration: f64) -> Enchantment {
    Enchantment {
        id: u32::from(spell) | (u32::from(layer) << 16),
        category: 1,
        version: 1,
        power_level: 10,
        start_time_wire: -30.0,
        duration,
        caster: 0x5000_0001,
        degrade_modifier: 0.0,
        degrade_limit: 0.0,
        last_time_degraded_wire: 0.0,
        start_time: 0.0,
        last_time_degraded: 0.0,
        stat_mod: StatMod {
            kind: ac_magic::vocab::enchantment_type::BENEFICIAL
                | ac_magic::vocab::enchantment_type::ADDITIVE
                | ac_magic::vocab::enchantment_type::SINGLE_STAT
                | ac_magic::vocab::enchantment_type::SKILL,
            key: 1,
            value: 1.0,
        },
        spell_set_id: None,
    }
}

/// The draw walk routes each window's rows and info text by `Scope::outer`:
/// with three beneficial and one harmful effect the + window draws three
/// name rows and the − window one, in name order, each with its own info
/// text; the selected row in one window is state 6 there only.
#[test]
fn effects_rows_route_by_window_root_through_the_scope() {
    let Some(dat) = load() else {
        eprintln!("skip: AC_INSTALL unset or DAT missing");
        return;
    };
    let mut rig = build(&dat);
    // Three beneficial + one harmful spell from the real table.
    let mut ben: Vec<&ac_magic::Spell> = Vec::new();
    let mut harm: Vec<&ac_magic::Spell> = Vec::new();
    for s in dat.spells.spells() {
        let b = s.has_flag(ac_magic::enums::SPELL_INDEX_BENEFICIAL);
        if b && ben.len() < 3 && s.id < 0x8000 {
            ben.push(s);
        } else if !b && harm.is_empty() && s.id < 0x8000 {
            harm.push(s);
        }
        if ben.len() == 3 && harm.len() == 1 {
            break;
        }
    }
    assert_eq!((ben.len(), harm.len()), (3, 1));
    let mut registry = EnchantmentRegistry::new();
    for (i, s) in ben.iter().chain(&harm).enumerate() {
        let mut e = ench(
            s.id as u16,
            1,
            if i == 0 { -1.0 } else { 3600.0 * (i as f64) },
        );
        // `panels.md` §6.15 "The row set" (A·R541): the window lists the duel
        // SURVIVORS — "One per `_spell_category`" — so four rows are four
        // categories; entries sharing one would collapse to a single row.
        e.category = 1 + i as u16;
        registry.update(&e);
    }
    let now = 100.0;
    // §4.13's layers come from the DID mappers; this rig pins fixed rows so
    // the composite is exercised without a second DAT read.
    let layers = |_: u16| ac_ui::binding::SpellIconLayers {
        background: Some(0x0600_13F6),
        ring: Some(0x0600_1234),
        target: None,
    };
    let rows_b = effect_rows(&registry, &dat.spells, 1, now, &layers);
    let rows_h = effect_rows(&registry, &dat.spells, 2, now, &layers);
    assert_eq!(rows_b.len(), 3);
    assert_eq!(rows_h.len(), 1);
    let mut names: Vec<&str> = rows_b.iter().map(|r| r.name.as_str()).collect();
    let sorted = names.clone();
    names.sort_by(|a, b| a.as_bytes().cmp(b.as_bytes()));
    assert_eq!(sorted, names, "rows ascend by name (byte-wise)");
    let selected = rows_b[1].spell_id;

    // The docked region shows ONE panel at a time (§5.4.3), so each window
    // is drawn in turn: clone its rows, draw, read the bound texts.
    let (tab_b, tab_h) = (
        rig.tab_id(effects::PANEL_ID_BENEFICIAL),
        rig.tab_id(effects::PANEL_ID_HARMFUL),
    );
    for (pid, n) in [
        (effects::PANEL_ID_BENEFICIAL, 3),
        (effects::PANEL_ID_HARMFUL, 1),
    ] {
        let list = rig.under(pid, effects::LIST).unwrap();
        rig.mgr
            .listbox_set_items(&dat.set, &rig.wprops, list, n)
            .expect("rows clone");
    }
    let fmt = NumberFormat::default();
    let strings = Strings {
        tables: &dat.strings,
        fmt: &fmt,
    };
    let bindings = EffectsBindings {
        windows: vec![
            EffectsWindow {
                root: tab_b,
                rows: rows_b.clone(),
                selected: Some(selected),
                show_duration: true,
                spells: &dat.spells,
            },
            EffectsWindow {
                root: tab_h,
                rows: rows_h.clone(),
                selected: None,
                show_duration: true,
                spells: &dat.spells,
            },
        ],
        strings,
    };
    let ctx = DrawCtx {
        text_props: TextProps::from_master(&dat.mp),
        strings: Some(&dat.strings),
        scopes: &[tab_b, tab_h],
        alpha_of: None,
        ..Default::default()
    };
    let texts = |items: &[DrawItem], id: u32| -> Vec<String> {
        items
            .iter()
            .filter_map(|it| match it {
                DrawItem::Text { element, text, .. } if *element == id => Some(text.clone()),
                _ => None,
            })
            .collect()
    };
    // The + window: three name rows in name order, the selection's info.
    rig.fire(effects::TOGGLE_BENEFICIAL);
    let items = build_draw_list(&rig.mgr, rig.root, &bindings, &ctx);
    let names_b = texts(&items, effects::ROW_NAME);
    assert_eq!(
        names_b,
        rows_b.iter().map(|r| r.name.clone()).collect::<Vec<_>>(),
        "+ rows"
    );
    // Each row draws its spell icon as a 3Alpha content icon (§6.15).
    let icons: Vec<u32> = items
        .iter()
        .filter_map(|it| match it {
            DrawItem::Icon {
                element,
                surface,
                blit,
                layers,
                ..
            } if *element == effects::ROW_ICON => {
                assert_eq!(*blit, ac_ui::binding::IconBlit::ThreeAlpha);
                // §4.13: a spell icon is drawn by the SPELL composite, and
                // its `ReplaceColor` ring is what kills the white outline.
                match layers {
                    ac_ui::binding::IconComposite::Spell(l) => {
                        assert!(l.background.is_some(), "the scarab plate");
                        assert!(l.ring.is_some(), "the ReplaceColor ring");
                    }
                    other => panic!("a spell icon must not use {other:?}"),
                }
                Some(*surface)
            }
            _ => None,
        })
        .collect();
    eprintln!("row icon DIDs: {icons:#x?}");
    assert_eq!(
        icons,
        rows_b.iter().map(|r| r.icon).collect::<Vec<_>>(),
        "+ row icons"
    );
    let info_b = texts(&items, effects::INFO_TEXT);
    let sel_name = &rows_b[1].name;
    assert!(
        info_b.iter().any(|t| t.starts_with(sel_name.as_str())),
        "+ info shows the selection: {info_b:?}"
    );
    // Durations: the permanent one blank, the others h:mm:ss / m:ss.
    let values = texts(&items, effects::ROW_VALUE);
    assert_eq!(values.len(), 3);
    assert!(
        values.iter().any(|v| v.is_empty()),
        "the permanent effect shows no duration: {values:?}"
    );
    assert!(
        values.iter().any(|v| v.matches(':').count() == 2),
        "an hours-long effect: {values:?}"
    );
    // The − window (the action swaps the docked panel): one row, no selection.
    rig.fire(effects::TOGGLE_HARMFUL);
    assert!(
        !rig.shown(tab_b) && rig.shown(tab_h),
        "one docked panel at a time"
    );
    let items = build_draw_list(&rig.mgr, rig.root, &bindings, &ctx);
    assert_eq!(
        texts(&items, effects::ROW_NAME),
        vec![rows_h[0].name.clone()],
        "- rows"
    );
    assert_eq!(
        texts(&items, effects::INFO_TEXT),
        vec!["SELECT A SPELL".to_string()]
    );
    // The selected row wears state 6 in the + window only.
    let scope = |list: u32, outer: u32, i: usize| ac_ui::binding::Scope {
        host: list,
        index: i,
        outer,
    };
    use ac_ui::binding::Bindings;
    assert_eq!(
        bindings.state_in(scope(effects::LIST, tab_b, 1), effects::ROW_ROOT),
        Some(effects::ROW_STATE_SELECTED)
    );
    assert_eq!(
        bindings.state_in(scope(effects::LIST, tab_b, 0), effects::ROW_ROOT),
        Some(effects::ROW_STATE_NORMAL)
    );
    assert_eq!(
        bindings.state_in(scope(effects::LIST, tab_h, 0), effects::ROW_ROOT),
        Some(effects::ROW_STATE_NORMAL)
    );

    // Link Status: the bound text lands on its Text element.
    rig.fire(linkstatus::TOGGLE_ACTION);
    let text = acre::panels::launched::link_status_text(strings, 0.0, None);
    let lb = LinkStatusBindings { text: &text };
    let items = build_draw_list(&rig.mgr, rig.root, &lb, &ctx);
    assert!(items.iter().any(|it| matches!(it, DrawItem::Text { element, text, .. } if *element == linkstatus::TEXT && text.contains("Packet loss"))));
}

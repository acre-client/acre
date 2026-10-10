//! A1 gate for `framework.md` §3.19 — the tooltip **population**, over the
//! real DAT trees. Structural, no pixels.
//!
//! Needs the real interface DAT; with `$AC_INSTALL` unset it skips.

use ac_dat::uilayout::{LayoutDesc, MasterProperty, PropValue};
use ac_dat::Container;
use ac_types::DataId;
use ac_ui::draw::StringTables;
use ac_ui::resolve::LayoutSet;
use ac_ui::tooltip::{TooltipProps, PAPERDOLL_SLOT_TOOLTIPS};
use ac_ui::tree::UiManager;

const GAMEPLAY_LAYOUT: u32 = 0x2100_0005;
const GAMEPLAY_ROOT: u32 = 0x1000_0495;
const SMARTBOX_3D: u32 = 0x1000_049A;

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
            if let Ok(st) = ac_dat::stringtable::StringTable::parse(&bytes) {
                strings.insert(raw, st);
            }
        }
    }
    Some(Dat { mp, set, strings })
}

fn gameplay(d: &Dat) -> UiManager {
    let mut mgr = UiManager::new();
    mgr.register_engine_widgets();
    ac_ui::panels::register_game_widgets(&mut mgr);
    mgr.set_display(2560, 1440);
    mgr.create_root_by_did(&d.set, GAMEPLAY_LAYOUT, GAMEPLAY_ROOT)
        .expect("classic_gameplay");
    mgr
}

fn word(mgr: &UiManager, idx: usize, name: Option<u32>) -> Option<u32> {
    match mgr.elements[idx].inq_property(name?)? {
        PropValue::Integer(v) | PropValue::DataFile(v) | PropValue::Enum(v) => Some(*v),
        _ => None,
    }
}

/// §3.19.1's two disjoint populations, counted over the ONE tree this client
/// builds — the `classic_gameplay` HUD. The section's own 117 / 101 are over
/// every layout in the DAT, so these are a subset by construction; what the
/// gate pins is the SHAPE the client depends on: every element carrying the
/// on-bit also carries a `tooltip_ID` (retail never authors a dangling
/// on-bit), and the pre-wired group carries a root and waits for game code.
#[test]
fn the_hud_carries_both_tooltip_populations_and_no_dangling_on_bit() {
    let Some(d) = load() else {
        eprintln!("AC_INSTALL unset — skipped");
        return;
    };
    let mgr = gameplay(&d);
    let props = TooltipProps::from_master(&d.mp);
    let mut on_with_root = 0usize;
    let mut on_without_root = Vec::new();
    let mut root_only = 0usize;
    let mut with_entry = 0usize;
    for i in 0..mgr.elements.len() {
        let on = matches!(
            props
                .tooltips_on
                .and_then(|n| mgr.elements[i].inq_property(n)),
            Some(PropValue::Bool(true))
        );
        let root = word(&mgr, i, props.tooltip_id).is_some();
        let entry = props
            .tooltip_entry
            .and_then(|n| mgr.elements[i].inq_property(n))
            .is_some();
        match (on, root) {
            (true, true) => on_with_root += 1,
            (true, false) => on_without_root.push(mgr.elements[i].desc.element_id),
            (false, true) => root_only += 1,
            _ => {}
        }
        if entry {
            with_entry += 1;
        }
    }
    println!(
        "classic_gameplay: {on_with_root} armed+rooted, {root_only} rooted-only, \
         {with_entry} carry an authored entry, {} dangling",
        on_without_root.len()
    );
    // §3.19.1: "retail never authors a dangling on-bit".
    assert!(
        on_without_root.is_empty(),
        "elements with tooltips_on and no tooltip_ID: {on_without_root:#x?}"
    );
    // The chrome population is what board defect 54 is about; it must not be
    // empty, or the authored-entry path this client just gained is untested.
    assert!(on_with_root > 0, "no armed tooltip nodes in the HUD tree");
    assert!(with_entry > 0, "no authored tooltip_entry in the HUD tree");
}

/// §3.19.4's ladder rung 2, end to end on the real tree: an element that
/// authors `tooltip_entry` resolves to real text through the string tables.
#[test]
fn every_authored_tooltip_entry_in_the_hud_resolves_to_text() {
    let Some(d) = load() else {
        eprintln!("AC_INSTALL unset — skipped");
        return;
    };
    let mgr = gameplay(&d);
    let props = TooltipProps::from_master(&d.mp);
    let mut seen = 0usize;
    let mut empty = Vec::new();
    for i in 0..mgr.elements.len() {
        if props
            .tooltip_entry
            .and_then(|n| mgr.elements[i].inq_property(n))
            .is_none()
        {
            continue;
        }
        seen += 1;
        match ac_ui::tooltip::authored_entry(&mgr, i, &props, Some(&d.strings)) {
            Some(t) if !t.is_empty() => {
                if seen <= 8 {
                    println!("  {:#010x}: {t:?}", mgr.elements[i].desc.element_id);
                }
            }
            other => empty.push((mgr.elements[i].desc.element_id, other)),
        }
    }
    println!(
        "{seen} authored tooltip entries, {} unresolved",
        empty.len()
    );
    assert!(seen > 0);
    assert!(empty.is_empty(), "unresolved authored entries: {empty:#x?}");
}

/// §3.19.8.1's 24 slots are real elements of the paperdoll, and every one of
/// them is an ItemList the hit test can reach. The table is the client's own
/// (the literals are not in any DAT), so what the DAT can check is the
/// element ids.
#[test]
fn the_24_paperdoll_slot_elements_all_exist_in_the_hud_tree() {
    let Some(d) = load() else {
        eprintln!("AC_INSTALL unset — skipped");
        return;
    };
    let mgr = gameplay(&d);
    let missing: Vec<u32> = PAPERDOLL_SLOT_TOOLTIPS
        .iter()
        .map(|(e, _, _)| *e)
        .filter(|e| mgr.get_element(*e).is_none())
        .collect();
    assert!(missing.is_empty(), "slots not in the tree: {missing:#x?}");
    // …and each authors a tooltip root, so §3.19.4 step 2 can succeed on it.
    let props = TooltipProps::from_master(&d.mp);
    let rooted = PAPERDOLL_SLOT_TOOLTIPS
        .iter()
        .filter_map(|(e, _, _)| mgr.get_element(*e))
        .filter(|i| word(&mgr, *i, props.tooltip_id).is_some())
        .count();
    println!("{rooted} of 24 paperdoll slots author a tooltip_ID directly");
}

/// §3.19.10 / `panels.md` §6.24 step 5: the 3D view's wrapper is the element
/// the world tooltip is owned by. What it authors decides whether this client
/// can reuse §3.19.5's build path for it or has to name a root itself.
#[test]
fn the_smartbox_wrappers_own_tooltip_authoring_is_reported() {
    let Some(d) = load() else {
        eprintln!("AC_INSTALL unset — skipped");
        return;
    };
    let mgr = gameplay(&d);
    let props = TooltipProps::from_master(&d.mp);
    let mut found = Vec::new();
    for i in 0..mgr.elements.len() {
        if !mgr.is_descendant(i, mgr.get_element(SMARTBOX_3D).unwrap()) {
            continue;
        }
        let root = word(&mgr, i, props.tooltip_id);
        let layout = word(&mgr, i, props.tooltip_layout);
        if root.is_some() || layout.is_some() {
            found.push((mgr.elements[i].desc.element_id, root, layout));
        }
    }
    println!("smartbox subtree tooltip authors: {found:#x?}");
    let n = mgr.get_element(SMARTBOX_3D).map(|i| {
        (
            word(&mgr, i, props.tooltip_id),
            word(&mgr, i, props.tooltip_layout),
        )
    });
    println!("classic_smartbox root {SMARTBOX_3D:#010x} authors {n:#x?}");
}

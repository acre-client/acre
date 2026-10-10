//! The Keyboard Configuration panel's model — `gmKeyboardUI` + `UIOption_ActionKeyMap`
//! (`ui/panels.md` §6.33, A·R308) over the live [`MasterInputMap`]: the row list
//! (§6.33.2–§6.33.3), the three-value lists (current / snapshot / defaults), the capture
//! filter (§6.33.5), the conflict set (§6.33.6), `SetBinding` (§6.33.7), `EraseBinding`
//! (§6.33.8), `RestoreSavedValue` and *Defaults* (§6.33.9), and the 0xC keyboard half
//! (§6.33.11). No widgets and no names: the caller owns the tree and the text.

use super::{MasterInputMap, QualifiedControl};
use ac_dat::keymap::{ActionMapRecord, ControlSpec, KeymapRecord};

/// `DoNothing` — the action a replaced or erased control is rebound to (§6.33.7 / §6.33.8).
pub const DO_NOTHING: u32 = 1;

/// The six tabs' action classes, in tab order (§6.33.1): Movement 1, Camera 2, Combat 4,
/// UI 3, CharacterSettings 7, Emote 5.
pub const TAB_CLASSES: [u32; 6] = [1, 2, 4, 3, 7, 5];

/// Buttons per row (`UI_ActionKeyMap_BindButtons`, §6.33.1).
pub const BUTTONS: usize = 3;

/// One binding row — `UIOption_ActionKeyMap` (§6.33.2 step 5).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Row {
    pub map: u32,
    pub action: u32,
    pub class: u32,
    /// `m_action_name` / the description, string ids in the ACTIONMAP's table.
    pub name: u32,
    pub description: u32,
    pub current: Vec<QualifiedControl>,
    pub saved: Vec<QualifiedControl>,
    pub defaults: Vec<QualifiedControl>,
}

impl Row {
    /// `Changed` (+0x2BC): the current list differs from the snapshot.
    pub fn changed(&self) -> bool {
        self.current != self.saved
    }
}

/// One tab's content, in build order: for each input map, its header and its rows.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct TabLayout {
    pub class: u32,
    /// `(input map, the row indices under it)` in first-seen order.
    pub maps: Vec<(u32, Vec<usize>)>,
}

/// `InitOptions` steps 2–5 (§6.33.2): every user-bindable action of every input map, in
/// list order, grouped by action class (tab) then input map (both first-seen). `live`
/// gives each row's current list, `defaults` its defaults list; the snapshot is the
/// current list (step 6).
pub fn build_rows(
    am: &ActionMapRecord,
    live: &MasterInputMap,
    defaults: &MasterInputMap,
) -> (Vec<Row>, Vec<TabLayout>) {
    let mut rows = Vec::new();
    let mut tabs: Vec<TabLayout> = Vec::new();
    for (map, actions) in &am.input_maps.entries {
        for (action, v) in &actions.entries {
            if !am.is_user_bindable(*map, *action) {
                continue;
            }
            let current = live.find_keys_for_action(*action, *map);
            let idx = rows.len();
            rows.push(Row {
                map: *map,
                action: *action,
                class: v.action_class,
                name: v.name,
                description: v.description,
                saved: current.clone(),
                defaults: defaults.find_keys_for_action(*action, *map),
                current,
            });
            let tab = match tabs.iter().position(|t| t.class == v.action_class) {
                Some(t) => t,
                None => {
                    tabs.push(TabLayout {
                        class: v.action_class,
                        maps: Vec::new(),
                    });
                    tabs.len() - 1
                }
            };
            let t = &mut tabs[tab];
            match t.maps.iter_mut().find(|(m, _)| m == map) {
                Some((_, r)) => r.push(idx),
                None => t.maps.push((*map, vec![idx])),
            }
        }
    }
    (rows, tabs)
}

/// `InitOptions` step 3 (§6.33.2): the defaults copy — `gmDefaultMap` with `DefaultMap`
/// merged in, `bOverride` false, `AddMapping`'s conflict test asked of the LIVE map; the
/// first refusal aborts the rest of the merge.
pub fn defaults_copy(
    gm_default: &KeymapRecord,
    default: &KeymapRecord,
    am: &ActionMapRecord,
    live: &MasterInputMap,
) -> MasterInputMap {
    let mut copy = MasterInputMap::from_record(gm_default);
    copy.merge_against(&MasterInputMap::from_record(default), am, false, Some(live));
    copy
}

/// The maps a binding in `map` conflicts with — §11.5 law 4's row, or `map` alone when it
/// has none (every retail row lists its own map as well).
pub fn conflict_maps(am: &ActionMapRecord, map: u32) -> Vec<u32> {
    let row = am.conflicting_maps(map);
    if row.is_empty() {
        vec![map]
    } else {
        row.to_vec()
    }
}

/// What `KeyHitHandler` does with one input event while capturing (§6.33.5 step 3).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Capture {
    /// Ignored; the capture stays armed.
    Ignore,
    /// Escape on the keyboard: the capture ends, nothing binds.
    Cancel,
    /// The capture ends with this control (activation forced to 3 Click).
    Take(QualifiedControl),
}

/// `KeyHitHandler`'s filter (§6.33.5 step 3). `keyboard` / `mouse` say which device the
/// control is on; `activation` is the event's (Down 0x01 or Analog 0x80 are ignored, so a
/// control is captured on its release).
pub fn capture(
    control: ControlSpec,
    metamode: u32,
    activation: u32,
    keyboard: bool,
    mouse: bool,
) -> Capture {
    if activation & (super::activation::DOWN | super::activation::ANALOG) != 0 {
        return Capture::Ignore;
    }
    if mouse {
        let ofs = control.key();
        if ofs == MOUSE_X || ofs == MOUSE_Y || (ofs == MOUSE_BUTTON0 && metamode == 0) {
            return Capture::Ignore;
        }
    }
    if keyboard && control.key() == DIK_ESCAPE {
        return Capture::Cancel;
    }
    Capture::Take(QualifiedControl {
        control,
        metamode,
        activation: super::activation::CLICK,
    })
}

/// `c_dfDIMouse2`'s offsets (§6.33.4): X 0, Y 4, the wheel 8, buttons 0–7 at 0x0C–0x13.
pub const MOUSE_X: u16 = 0x00;
pub const MOUSE_Y: u16 = 0x04;
pub const MOUSE_WHEEL: u16 = 0x08;
pub const MOUSE_BUTTON0: u16 = 0x0C;
/// `DIK_ESCAPE` — the keyboard's offset 1.
pub const DIK_ESCAPE: u16 = 0x01;

/// One conflict — `(map, control, action)` (§6.33.6).
pub type Conflict = (u32, QualifiedControl, u32);

/// The conflict set (§6.33.6): every live binding in the row map's conflict maps that
/// `IsConflicting` with `qc`, without duplicates, minus every `DoNothing` one.
pub fn conflict_set(
    live: &MasterInputMap,
    am: &ActionMapRecord,
    map: u32,
    qc: QualifiedControl,
) -> Vec<Conflict> {
    let mut out: Vec<Conflict> = Vec::new();
    for m in conflict_maps(am, map) {
        let Some(s) = live.section(m) else {
            continue;
        };
        for &(q, a) in &s.bindings {
            if q.matches(&qc) && a != DO_NOTHING && !out.contains(&(m, q, a)) {
                out.push((m, q, a));
            }
        }
    }
    out
}

/// What the conflict set asks for (§6.33.6).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    /// Empty: `SetBinding` at once.
    Bind,
    /// A triple whose action is not user-bindable in its map: the OK-only refusal.
    Refuse,
    /// The Yes / No over these triples.
    Ask(Vec<Conflict>),
}

pub fn verdict(am: &ActionMapRecord, set: Vec<Conflict>) -> Verdict {
    if set.is_empty() {
        Verdict::Bind
    } else if set.iter().any(|&(m, _, a)| !am.is_user_bindable(m, a)) {
        Verdict::Refuse
    } else {
        Verdict::Ask(set)
    }
}

/// `SetBinding(control, index)` (§6.33.7) for row `row`: `index` clamped to `0 ..= count`
/// (−1 → 0); the row's list re-read from the live map. The refresh notice (every OTHER
/// row holding `qc` re-reads) is the caller's.
pub fn set_binding(
    live: &mut MasterInputMap,
    am: &ActionMapRecord,
    row: &mut Row,
    qc: QualifiedControl,
    index: i32,
) {
    let count = row.current.len();
    let index = (index.max(0) as usize).min(count);
    // 1. Every conflicting control in every map of the conflict row is unbound.
    for m in conflict_maps(am, row.map) {
        live.unbind(m, qc);
    }
    if index < count {
        // 2. Replace.
        let old = row.current[index];
        live.unbind(row.map, old);
        if !old.matches(&qc) {
            live.add_mapping(row.map, DO_NOTHING, old, am);
        }
        row.current[index] = qc;
        if let Some(s) = live.sections.iter_mut().find(|s| s.id == row.map) {
            s.bindings.retain(|(_, a)| *a != row.action);
        }
        for q in row.current.clone() {
            live.add_mapping(row.map, row.action, q, am);
        }
    } else {
        // 3. Append (a row already at three loses its first to DoNothing).
        if count >= BUTTONS {
            let first = row.current[0];
            live.unbind(row.map, first);
            live.add_mapping(row.map, DO_NOTHING, first, am);
        }
        live.add_mapping(row.map, row.action, qc, am);
    }
    row.current = live.find_keys_for_action(row.action, row.map);
}

/// `EraseBinding(index)` (§6.33.8): the control unbound from the row's map and rebound
/// there to `DoNothing`. Returns the erased control (the refresh notice's key).
pub fn erase_binding(
    live: &mut MasterInputMap,
    am: &ActionMapRecord,
    row: &mut Row,
    index: usize,
) -> Option<QualifiedControl> {
    let old = *row.current.get(index)?;
    live.unbind(row.map, old);
    live.add_mapping(row.map, DO_NOTHING, old, am);
    row.current = live.find_keys_for_action(row.action, row.map);
    Some(old)
}

/// `RestoreSavedValue` (§6.33.9, a row whose current list differs from its snapshot):
/// each current control still bound to this action is unbound and rebound to
/// `DoNothing`; each snapshot control is unbound from every map of the conflict row and
/// bound to the action again; current = snapshot.
pub fn restore_saved_value(live: &mut MasterInputMap, am: &ActionMapRecord, row: &mut Row) {
    for q in row.current.clone() {
        let still = live.section(row.map).is_some_and(|s| {
            s.bindings
                .iter()
                .any(|(b, a)| b.matches(&q) && *a == row.action)
        });
        if still {
            live.unbind(row.map, q);
            live.add_mapping(row.map, DO_NOTHING, q, am);
        }
    }
    for q in row.saved.clone() {
        for m in conflict_maps(am, row.map) {
            live.unbind(m, q);
        }
        live.add_mapping(row.map, row.action, q, am);
    }
    row.current = row.saved.clone();
}

/// Does `row`'s current list hold `qc` (the refresh notice's test, §6.33.7 step 4)?
pub fn holds(row: &Row, qc: QualifiedControl) -> bool {
    row.current.iter().any(|q| q.matches(&qc))
}

/// §6.33.11: the 0xC keyboard half's two rows — map 5 `CameraControls`, action 0x33
/// `CameraMoveToward` → the wheel up `0x00080101`, 0x34 `CameraMoveAway` → the wheel
/// down `0x00080201`, metamode 0, activation 2 (forced to 3 by `KeyHitHandler`).
pub const MOUSE_TURNING_KEYS: [(u32, u32, u32); 2] =
    [(5, 0x33, 0x0008_0101), (5, 0x34, 0x0008_0201)];

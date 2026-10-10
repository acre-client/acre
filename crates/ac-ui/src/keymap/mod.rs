//! The live key map — `CMasterInputMap` (`types/enums.md` §11.6 / §11.6.2): the
//! load order, the merge law, `AddMapping`'s conflict refusal and `push_tail`, and
//! `FindBestMatch` (`ui/framework.md` §3.11.2) over the result.
//!
//! * [`controls`] — §11.6.3's control-name table and the writer's spelling choice;
//! * [`node`] — the bracketed-node file (the grammar and `PFileParser`'s layout);
//! * [`file`] — `FromFileNode` / `ToFileNode`, the keymap reading of a document.

pub mod controls;
pub mod file;
pub mod node;
pub mod panel;

use ac_dat::keymap::{ActionMapRecord, ControlSpec, KeymapRecord};

/// The live map's name, set by `CMasterInputMap`'s constructor (§11.6.2): the
/// shutdown writer emits it — never `DefaultMap` / `gmDefaultMap`, because
/// `Merge` copies neither the name nor `m_guidMap`.
pub const LIVE_MAP_NAME: &str = "User Defined Keymap";

/// §11.6's eleven activation words, `ControlActivationTypeToString`'s spellings.
pub mod activation {
    pub const DOWN: u32 = 0x01;
    pub const UP: u32 = 0x02;
    pub const CLICK: u32 = 0x03;
    pub const TAP: u32 = 0x04;
    pub const DBL_CLICK_DOWN: u32 = 0x08;
    pub const DBL_CLICK_UP: u32 = 0x10;
    pub const DBL_CLICK: u32 = 0x18;
    pub const NEARBY_DOWN: u32 = 0x20;
    pub const NEARBY_UP: u32 = 0x40;
    pub const MOUSE_DBL_CLICK: u32 = 0x60;
    pub const ANALOG: u32 = 0x80;

    pub const NAMES: [(u32, &str); 11] = [
        (DOWN, "Down"),
        (UP, "Up"),
        (CLICK, "Click"),
        (TAP, "Tap"),
        (DBL_CLICK_DOWN, "DblClickDown"),
        (DBL_CLICK_UP, "DblClickUp"),
        (DBL_CLICK, "DblClick"),
        (NEARBY_DOWN, "NearbyDown"),
        (NEARBY_UP, "NearbyUp"),
        (MOUSE_DBL_CLICK, "MouseDblClick"),
        (ANALOG, "Analog"),
    ];

    /// `StringToControlActivationType`: one name, or several joined by `/` (a
    /// union).
    pub fn parse(s: &str) -> Option<u32> {
        s.split('/').try_fold(0u32, |acc, part| {
            NAMES.iter().find(|(_, n)| *n == part).map(|(v, _)| acc | v)
        })
    }

    /// `ControlActivationTypeToString`, masked with `0x7FFFFFFF` first. A value
    /// with no name of its own is written as the `/` union [`parse`] reads back.
    pub fn name(v: u32) -> String {
        let v = v & 0x7FFF_FFFF;
        if let Some((_, n)) = NAMES.iter().find(|(x, _)| *x == v) {
            return (*n).to_string();
        }
        let single = [
            DOWN,
            UP,
            TAP,
            DBL_CLICK_DOWN,
            DBL_CLICK_UP,
            NEARBY_DOWN,
            NEARBY_UP,
            ANALOG,
        ];
        let parts: Vec<&str> = single
            .iter()
            .filter(|b| v & **b != 0)
            .filter_map(|b| NAMES.iter().find(|(x, _)| x == b).map(|(_, n)| *n))
            .collect();
        parts.join("/")
    }
}

/// `StringToDeviceType`'s spellings — §11.7's `DeviceType` without the `dt_`.
pub const DEVICE_TYPE_NAMES: [&str; 5] = ["Invalid", "Keyboard", "Mouse", "Joystick", "Virtual"];

/// `SubControlIndexToString`'s spellings for the three sub-controls §11.7 names
/// exactly. The four `POV*` spellings are not stated (§11.7 gives only `POV*`), so
/// a file that uses one is refused as an unknown name.
pub const SUB_CONTROL_NAMES: [&str; 3] = ["None", "AxisPositive", "AxisNegative"];

/// A device GUID as a keymap carries it. The file names the three DirectInput
/// constants by keyword (§11.6.2); their byte values are not in `specs/`.
///
/// **How a record's device meets a file's keyword.** Merge pass 1 matches devices
/// by GUID. The shipped records list keyboard then mouse; the retail-written
/// witness — produced by retail's own merge of both records into a file whose
/// devices are keywords — lists exactly one `Keyboard [ GUID_SysKeyboard ]` and
/// one `Mouse [ GUID_SysMouse ]` and no second keyboard or mouse, so the records'
/// keyboard and mouse GUIDs ARE those two constants. [`MasterInputMap::from_record`]
/// takes them as the keywords on that evidence.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Guid {
    SysKeyboard,
    SysMouse,
    Virtual,
    Literal([u8; 16]),
}

impl Guid {
    /// The keyword, else a `XXXXXXXX-XXXX-XXXX-XXXX-XXXXXXXXXXXX` literal.
    pub fn parse(s: &str) -> Option<Guid> {
        match s {
            "GUID_SysKeyboard" => return Some(Guid::SysKeyboard),
            "GUID_SysMouse" => return Some(Guid::SysMouse),
            "GUID_Virtual" => return Some(Guid::Virtual),
            _ => {}
        }
        let groups: Vec<&str> = s.split('-').collect();
        let lens = [8, 4, 4, 4, 12];
        if groups.len() != 5 || groups.iter().zip(lens).any(|(g, l)| g.len() != l) {
            return None;
        }
        let d1 = u32::from_str_radix(groups[0], 16).ok()?;
        let d2 = u16::from_str_radix(groups[1], 16).ok()?;
        let d3 = u16::from_str_radix(groups[2], 16).ok()?;
        let tail = format!("{}{}", groups[3], groups[4]);
        let mut g = [0u8; 16];
        g[0..4].copy_from_slice(&d1.to_le_bytes());
        g[4..6].copy_from_slice(&d2.to_le_bytes());
        g[6..8].copy_from_slice(&d3.to_le_bytes());
        for k in 0..8 {
            g[8 + k] = u8::from_str_radix(&tail[2 * k..2 * k + 2], 16).ok()?;
        }
        Some(Guid::Literal(g))
    }

    /// `WriteGuidToFileNode`: the keyword for the three well-known GUIDs, the hex
    /// form otherwise.
    pub fn text(&self) -> String {
        match self {
            Guid::SysKeyboard => "GUID_SysKeyboard".into(),
            Guid::SysMouse => "GUID_SysMouse".into(),
            Guid::Virtual => "GUID_Virtual".into(),
            Guid::Literal(g) => {
                let d1 = u32::from_le_bytes([g[0], g[1], g[2], g[3]]);
                let d2 = u16::from_le_bytes([g[4], g[5]]);
                let d3 = u16::from_le_bytes([g[6], g[7]]);
                let tail: String = g[8..].iter().map(|b| format!("{b:02X}")).collect();
                format!("{d1:08X}-{d2:04X}-{d3:04X}-{}-{}", &tail[..4], &tail[4..])
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Device {
    pub device_type: u8,
    pub guid: Guid,
}

/// `QualifiedControl` — the binding key.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct QualifiedControl {
    pub control: ControlSpec,
    pub metamode: u32,
    pub activation: u32,
}

impl QualifiedControl {
    /// `operator==` and `IsConflicting` (§11.6.2): same spec, same metamode and
    /// **intersecting** activation — not exact equality.
    pub fn matches(&self, other: &QualifiedControl) -> bool {
        self.control == other.control
            && self.metamode == other.metamode
            && self.activation & other.activation != 0
    }
}

/// One live `CInputMap`: its id and its `HashList<QualifiedControl, u32>` in list
/// order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InputMap {
    pub id: u32,
    pub bindings: Vec<(QualifiedControl, u32)>,
}

/// `CMasterInputMap`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MasterInputMap {
    pub name: String,
    /// `m_guidMap`. On the live map no body assigns it (§11.6.2 UNKNOWN (a)); this
    /// client starts it at zero and nothing reads it.
    pub guid: Guid,
    pub devices: Vec<Device>,
    /// `(ControlSpecification, mask)`, the mask in memory order (bit 31 down).
    pub meta_keys: Vec<(ControlSpec, u32)>,
    pub used_meta_keys: u32,
    pub sections: Vec<InputMap>,
}

impl Default for MasterInputMap {
    fn default() -> Self {
        MasterInputMap::new()
    }
}

impl MasterInputMap {
    /// The constructor: empty, named `"User Defined Keymap"` — what `ClearKeyMap`
    /// leaves behind.
    pub fn new() -> MasterInputMap {
        MasterInputMap {
            name: LIVE_MAP_NAME.into(),
            guid: Guid::Literal([0; 16]),
            devices: Vec::new(),
            meta_keys: Vec::new(),
            used_meta_keys: 0,
            sections: Vec::new(),
        }
    }

    /// A KEYMAP record as the incoming side of a merge (see [`Guid`] for the two
    /// keyword devices).
    pub fn from_record(r: &KeymapRecord) -> MasterInputMap {
        MasterInputMap {
            name: r.name.iter().map(|&c| char::from(c)).collect(),
            guid: Guid::Literal(r.guid),
            devices: r
                .devices
                .iter()
                .map(|d| Device {
                    device_type: d.device_type,
                    guid: match d.device_type {
                        1 => Guid::SysKeyboard,
                        2 => Guid::SysMouse,
                        _ => Guid::Literal(d.guid),
                    },
                })
                .collect(),
            meta_keys: r.meta_keys.clone(),
            used_meta_keys: r.meta_keys.iter().fold(0, |a, (_, m)| a | m),
            sections: r
                .sections
                .iter()
                .map(|s| InputMap {
                    id: s.input_map,
                    bindings: s
                        .bindings
                        .iter()
                        .map(|b| {
                            (
                                QualifiedControl {
                                    control: b.control,
                                    metamode: b.metamode,
                                    activation: b.activation,
                                },
                                b.action,
                            )
                        })
                        .collect(),
                })
                .collect(),
        }
    }

    pub fn section(&self, id: u32) -> Option<&InputMap> {
        self.sections.iter().find(|s| s.id == id)
    }

    /// Get-or-create: a new section goes at the TAIL of the section list.
    fn section_mut(&mut self, id: u32) -> &mut InputMap {
        let at = match self.sections.iter().position(|s| s.id == id) {
            Some(i) => i,
            None => {
                self.sections.push(InputMap {
                    id,
                    bindings: Vec::new(),
                });
                self.sections.len() - 1
            }
        };
        &mut self.sections[at]
    }

    pub fn binding_count(&self) -> usize {
        self.sections.iter().map(|s| s.bindings.len()).sum()
    }

    /// `CInputMap::AddMapping(action, QualifiedControl)` on section `map`, in order:
    ///
    /// 1. **the cross-map conflict test** — for every OTHER map on the section's
    ///    ACTIONMAP conflicts row, a live binding there matching `qc` refuses this
    ///    one;
    /// 2. **`push_tail`** — key absent ⇒ append; key present ⇒ move that node to the
    ///    tail and KEEP ITS ACTION. It never overwrites.
    pub fn add_mapping(
        &mut self,
        map: u32,
        action: u32,
        qc: QualifiedControl,
        am: &ActionMapRecord,
    ) -> bool {
        if cross_map_conflict(self, map, qc, am) {
            return false;
        }
        self.push_tail(map, action, qc);
        true
    }

    /// `push_tail` alone — [`MasterInputMap::add_mapping`]'s second step.
    fn push_tail(&mut self, map: u32, action: u32, qc: QualifiedControl) {
        let s = self.section_mut(map);
        match s.bindings.iter().position(|(q, _)| q.matches(&qc)) {
            Some(i) => {
                let node = s.bindings.remove(i);
                s.bindings.push(node);
            }
            None => s.bindings.push((qc, action)),
        }
    }

    /// `CInputMap::RemoveMapping` — every binding in `map` that is the same key as `qc`
    /// (`operator==`, [`QualifiedControl::matches`]) is removed. Answers whether any was.
    pub fn unbind(&mut self, map: u32, qc: QualifiedControl) -> bool {
        let Some(s) = self.sections.iter_mut().find(|s| s.id == map) else {
            return false;
        };
        let before = s.bindings.len();
        s.bindings.retain(|(q, _)| !q.matches(&qc));
        s.bindings.len() != before
    }

    /// `FindKeysForAction(action, map)` (`ui/panels.md` §6.33.2 step 5): the controls
    /// bound to `action` in `map`, in list order.
    pub fn find_keys_for_action(&self, action: u32, map: u32) -> Vec<QualifiedControl> {
        self.section(map).map_or_else(Vec::new, |s| {
            s.bindings
                .iter()
                .filter(|(_, a)| *a == action)
                .map(|(q, _)| *q)
                .collect()
        })
    }

    /// `CMasterInputMap::Merge(live, incoming, bOverride)` — three passes
    /// (§11.6.2): devices by GUID, meta keys with their device byte remapped, then
    /// every section in list order through [`MasterInputMap::add_mapping`]; a
    /// refused mapping is ignored while `override_` is set and fails the merge
    /// otherwise. The incoming name and GUID are not copied.
    pub fn merge(&mut self, inc: &MasterInputMap, am: &ActionMapRecord, override_: bool) -> bool {
        self.merge_against(inc, am, override_, None)
    }

    /// [`MasterInputMap::merge`] with `AddMapping`'s cross-map conflict test asked of
    /// `against` instead of `self` — `gmKeyboardUI::InitOptions`' defaults copy
    /// (`ui/panels.md` §6.33.2 step 3): the test asks the input manager, i.e. the LIVE
    /// map, while the bindings land in the copy. `None` is the ordinary merge.
    pub fn merge_against(
        &mut self,
        inc: &MasterInputMap,
        am: &ActionMapRecord,
        override_: bool,
        against: Option<&MasterInputMap>,
    ) -> bool {
        let mut remap = Vec::with_capacity(inc.devices.len());
        for d in &inc.devices {
            match self.devices.iter().position(|l| l.guid == d.guid) {
                Some(i) => {
                    if self.devices[i].device_type != d.device_type {
                        if !override_ {
                            return false;
                        }
                        self.devices[i].device_type = d.device_type;
                    }
                    remap.push(i);
                }
                None => {
                    self.devices.push(*d);
                    remap.push(self.devices.len() - 1);
                }
            }
        }
        for &(spec, mask) in &inc.meta_keys {
            let spec = match remap.get(usize::from(spec.device())) {
                Some(&i) => spec.with_device(i as u8),
                None => spec,
            };
            match self.meta_keys.iter().find(|(s, _)| *s == spec) {
                None => {
                    self.meta_keys.push((spec, mask));
                    self.used_meta_keys |= mask;
                }
                Some(&(_, m)) if m != mask && !override_ => return false,
                Some(_) => {}
            }
        }
        for sec in &inc.sections {
            self.section_mut(sec.id);
            for &(qc, action) in &sec.bindings {
                let refused = cross_map_conflict(against.unwrap_or(self), sec.id, qc, am);
                if refused {
                    if !override_ {
                        return false;
                    }
                    continue;
                }
                self.push_tail(sec.id, action, qc);
            }
        }
        true
    }

    /// `m_metaKeyMode` for the controls held right now: the union of the masks of
    /// every meta key whose control is down (`framework.md` §3.11.1).
    pub fn meta_mode(&self, held: impl Fn(ControlSpec) -> bool) -> u32 {
        self.meta_keys
            .iter()
            .filter(|(s, _)| held(*s))
            .fold(0, |a, (_, m)| a | m)
    }

    /// `FindBestMatch` inside one map (`framework.md` §3.11.2, `IsBetterMatch`
    /// §11.6.1): eligible when the binding's metamode is a SUBSET of `meta` and its
    /// activation intersects `activation`; the best is the higher activation, then
    /// more matching modifier bits, then the numerically larger mask.
    pub fn find_best_match(
        &self,
        map: u32,
        control: ControlSpec,
        meta: u32,
        activation: u32,
    ) -> Option<u32> {
        let s = self.section(map)?;
        let mut best: Option<(QualifiedControl, u32)> = None;
        for &(q, a) in &s.bindings {
            if q.control != control || q.metamode & !meta != 0 || q.activation & activation == 0 {
                continue;
            }
            let better = match &best {
                None => true,
                Some((b, _)) => {
                    let key = |x: &QualifiedControl| {
                        (x.activation, (x.metamode & meta).count_ones(), x.metamode)
                    };
                    key(&q) > key(b)
                }
            };
            if better {
                best = Some((q, a));
            }
        }
        best.map(|(_, a)| a)
    }
}

/// `AddMapping`'s first step: for every OTHER map on `map`'s ACTIONMAP conflicts row, a
/// live binding there matching `qc` refuses it.
fn cross_map_conflict(
    m: &MasterInputMap,
    map: u32,
    qc: QualifiedControl,
    am: &ActionMapRecord,
) -> bool {
    am.conflicting_maps(map).iter().any(|&other| {
        other != map
            && m.section(other)
                .is_some_and(|s| s.bindings.iter().any(|(q, _)| q.matches(&qc)))
    })
}

/// Input map 1 `EatKeyboardInput` — ends a keyboard event's walk (`ui/framework.md`
/// §3.11.2).
pub const EAT_KEYBOARD_INPUT: u32 = 1;
/// Input map 2 `IgnoreRemainingMaps` — ends any event's walk (registered by nothing
/// in retail, §3.11.2b).
pub const IGNORE_REMAINING_MAPS: u32 = 2;

/// `QualifiedControl::IsBetterMatch`'s order: the higher activation word, then more
/// meta bits, then the numerically larger mask. "Better" is strictly greater.
fn better_key(q: &QualifiedControl) -> (u32, u32, u32) {
    (q.activation, q.metamode.count_ones(), q.metamode)
}

fn best_in_map(
    m: &MasterInputMap,
    map: u32,
    control: ControlSpec,
    meta: u32,
    activation: u32,
) -> Option<(QualifiedControl, u32)> {
    let s = m.section(map)?;
    let mut best: Option<(QualifiedControl, u32)> = None;
    for &(q, a) in &s.bindings {
        if q.control != control || q.metamode & !meta != 0 || q.activation & activation == 0 {
            continue;
        }
        let better = match &best {
            None => true,
            Some((b, _)) => better_key(&q) > better_key(b),
        };
        if better {
            best = Some((q, a));
        }
    }
    best
}

/// `FireInputEvent`'s walk (`ui/framework.md` §3.11.2, corrected by A·R174): EVERY
/// layer, head to tail, in registration-list order; a layer's best binding replaces
/// the standing match only when `IsBetterMatch` says it is STRICTLY better, so an exact
/// tie keeps the earlier layer and a lower-priority layer can still take a control
/// with a better binding. Map 1 ends the walk for a keyboard event, map 2 for any.
/// Returns the winning `(map, action)`.
pub fn walk(
    m: &MasterInputMap,
    layers: &[u32],
    control: ControlSpec,
    meta: u32,
    activation: u32,
    keyboard: bool,
) -> Option<(u32, u32)> {
    let mut best: Option<(QualifiedControl, u32, u32)> = None;
    for &map in layers {
        if (map == EAT_KEYBOARD_INPUT && keyboard) || map == IGNORE_REMAINING_MAPS {
            break;
        }
        let Some((q, a)) = best_in_map(m, map, control, meta, activation) else {
            continue;
        };
        // Only a STRICTLY better binding replaces the standing one.
        let better = match &best {
            None => true,
            Some((b, _, _)) => better_key(&q) > better_key(b),
        };
        if better {
            best = Some((q, map, a));
        }
    }
    best.map(|(_, map, a)| (map, a))
}

/// `gmClient::InitKeymap`'s order (§11.6.2): `ClearKeyMap`; the FILE; if that
/// returned false, `ClearKeyMap` again; then `gmDefaultMap`, then `DefaultMap`,
/// each merged with `bOverride` set. `file` is the file's bytes when one was found.
/// Returns the live map and whether the file merged.
pub fn init_keymap(
    file: Option<&[u8]>,
    gm_default: &KeymapRecord,
    default: &KeymapRecord,
    names: &dyn file::Names,
    am: &ActionMapRecord,
) -> (MasterInputMap, bool) {
    let mut live = MasterInputMap::new();
    let file_ok = match file.map(|b| file::from_file_bytes(b, names, am)) {
        Some(Ok(temp)) => live.merge(&temp, am, true),
        _ => false,
    };
    if !file_ok {
        live = MasterInputMap::new();
    }
    live.merge(&MasterInputMap::from_record(gm_default), am, true);
    live.merge(&MasterInputMap::from_record(default), am, true);
    (live, file_ok)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ac_dat::keymap::{ActionMapValue, ConflictRow, Ihl};
    use ac_dat::uilayout::IHash;

    fn qc(key: u16, metamode: u32) -> QualifiedControl {
        QualifiedControl {
            control: ControlSpec::new(0, 0, key),
            metamode,
            activation: activation::CLICK,
        }
    }

    fn actionmap(conflicts: &[(u32, &[u32])]) -> ActionMapRecord {
        ActionMapRecord {
            did: 0x2600_0000,
            input_maps: Ihl {
                buckets: 11,
                entries: Vec::new(),
            },
            string_table: 0,
            conflicts: IHash {
                bucket_index: 0,
                entries: conflicts
                    .iter()
                    .map(|(k, v)| {
                        (
                            *k,
                            ConflictRow {
                                input_map: *k,
                                conflicting: v.to_vec(),
                            },
                        )
                    })
                    .collect(),
            },
        }
    }

    /// §11.6.2's `push_tail`: a present key moves to the tail and KEEPS its action.
    #[test]
    fn push_tail_keeps_the_first_action_and_moves_the_node() {
        let am = actionmap(&[]);
        let mut m = MasterInputMap::new();
        assert!(m.add_mapping(7, 100, qc(0x10, 0), &am));
        assert!(m.add_mapping(7, 101, qc(0x11, 0), &am));
        // The same control again, another action: moved, action kept.
        assert!(m.add_mapping(7, 999, qc(0x10, 0), &am));
        let s = m.section(7).unwrap();
        assert_eq!(
            s.bindings.iter().map(|b| b.1).collect::<Vec<_>>(),
            vec![101, 100]
        );
        // A different metamode is a different key.
        assert!(m.add_mapping(7, 102, qc(0x10, 0x8000_0000), &am));
        assert_eq!(m.section(7).unwrap().bindings.len(), 3);
        // Intersecting activation is the same key.
        let mut dbl = qc(0x11, 0);
        dbl.activation = activation::DOWN;
        assert!(m.add_mapping(7, 555, dbl, &am));
        assert_eq!(m.section(7).unwrap().bindings.last().unwrap().1, 101);
    }

    /// §11.6.2's conflict refusal: `UseQuickSlot_10` on Alt+1 is refused while
    /// `UICommands` holds Alt+1, because the Quickslot row lists `UICommands`.
    #[test]
    fn a_control_bound_in_a_listed_map_is_refused() {
        let (ui, quick, magic) = (0x1000_0009, 0x1000_000C, 0x1000_0005);
        let am = actionmap(&[(quick, &[ui])]);
        let mut m = MasterInputMap::new();
        let alt1 = qc(0x02, 0x2000_0000);
        assert!(m.add_mapping(ui, 0x1000_0100, alt1, &am));
        assert!(!m.add_mapping(quick, 0x1000_0200, alt1, &am));
        // A map the row does not list shares the control legally.
        assert!(m.add_mapping(magic, 0x1000_0300, qc(0x02, 0), &am));
        assert!(m.add_mapping(quick, 0x1000_0201, qc(0x02, 0), &am));
        assert!(m.section(quick).unwrap().bindings.len() == 1);
    }

    /// `IsBetterMatch`: a metamode-0 row still wins with a modifier held unless a
    /// row carrying that modifier exists; then the modifier row wins.
    #[test]
    fn find_best_match_prefers_the_modifier_row_that_fits() {
        let am = actionmap(&[]);
        let mut m = MasterInputMap::new();
        m.add_mapping(4, 1, qc(0x1E, 0), &am);
        m.add_mapping(4, 2, qc(0x1E, 0x2000_0000), &am);
        let a = ControlSpec::new(0, 0, 0x1E);
        assert_eq!(m.find_best_match(4, a, 0, activation::DOWN), Some(1));
        assert_eq!(
            m.find_best_match(4, a, 0x2000_0000, activation::DOWN),
            Some(2)
        );
        // Ctrl held: only the metamode-0 row is a subset.
        assert_eq!(
            m.find_best_match(4, a, 0x4000_0000, activation::DOWN),
            Some(1)
        );
        assert_eq!(m.find_best_match(4, a, 0, 0x80), None);
    }

    /// §3.11.2 (A·R174): the walk takes every layer and keeps the standing match on an
    /// exact tie; a STRICTLY better binding in a later, lower-priority layer takes the
    /// control; `EatKeyboardInput` ends a keyboard walk and not a mouse one.
    #[test]
    fn the_walk_keeps_ties_and_lets_a_strictly_better_layer_win() {
        let am = actionmap(&[]);
        let mut m = MasterInputMap::new();
        let (ui, system, quick, magic) = (0x1000_0009, 0x10, 0x1000_000C, 0x1000_0005);
        m.add_mapping(ui, 0x27, qc(0x01, 0), &am); // EscapeKey
        m.add_mapping(ui, 0x1000_0026, qc(0x01, 0x8000_0000), &am); // LOGOUT, Shift
        m.add_mapping(system, 0x70, qc(0x01, 0xC000_0000), &am); // CtrlShiftEsc
        m.add_mapping(quick, 0x1000_0100, qc(0x02, 0), &am); // UseQuickSlot_1
        m.add_mapping(magic, 0x1000_0200, qc(0x02, 0), &am); // UseSpellSlot_1
        let key = |k| ControlSpec::new(0, 0, k);
        let d = activation::DOWN;
        let layers = [ui, system];
        assert_eq!(walk(&m, &layers, key(0x01), 0, d, true), Some((ui, 0x27)));
        assert_eq!(
            walk(&m, &layers, key(0x01), 0x8000_0000, d, true),
            Some((ui, 0x1000_0026))
        );
        // Two meta bits beat one: the −1 layer takes Ctrl+Shift+Esc.
        assert_eq!(
            walk(&m, &layers, key(0x01), 0xC000_0000, d, true),
            Some((system, 0x70))
        );
        // A tie keeps the EARLIER layer — the newest registration sits first.
        assert_eq!(
            walk(&m, &[magic, quick], key(0x02), 0, d, true),
            Some((magic, 0x1000_0200))
        );
        assert_eq!(
            walk(&m, &[quick, magic], key(0x02), 0, d, true),
            Some((quick, 0x1000_0100))
        );
        assert_eq!(
            walk(&m, &[EAT_KEYBOARD_INPUT, ui], key(0x01), 0, d, true),
            None
        );
        assert_eq!(
            walk(&m, &[EAT_KEYBOARD_INPUT, ui], key(0x01), 0, d, false),
            Some((ui, 0x27))
        );
        assert_eq!(
            walk(&m, &[IGNORE_REMAINING_MAPS, ui], key(0x01), 0, d, false),
            None
        );
    }

    #[test]
    fn guids_round_trip_their_text() {
        for s in ["GUID_SysKeyboard", "8F09E790-786F-11F1-8001-444553540000"] {
            assert_eq!(Guid::parse(s).unwrap().text(), s);
        }
        assert!(Guid::parse("nope").is_none());
    }

    #[test]
    fn activation_names_parse_and_print() {
        assert_eq!(activation::parse("Click"), Some(3));
        assert_eq!(activation::parse("Down/Up"), Some(3));
        assert_eq!(activation::parse("MouseDblClick"), Some(0x60));
        assert_eq!(activation::parse("Nope"), None);
        assert_eq!(activation::name(0x80), "Analog");
        assert_eq!(activation::name(0x8000_0003), "Click");
        assert_eq!(activation::parse(&activation::name(0x05)), Some(0x05));
    }

    #[allow(dead_code)]
    fn value(toggle: u32) -> ActionMapValue {
        ActionMapValue {
            vestigial_flag: false,
            toggle_type: toggle,
            vestigial_list: Vec::new(),
            action_class: 3,
            name: 1,
            description: 1,
        }
    }
}

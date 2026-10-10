//! The keymap RECORDS — `types/enums.md` §11.6 (KEYMAP, DB type `0x1D`: the two
//! shipped default key bindings) and §11.5 (ACTIONMAP, DB type `0x27`: per-action
//! metadata, including the cross-map conflicts table a merge consults).
//!
//! Both are read to exact consumption and re-encode byte-exact from the parsed
//! model. What a client does with them — the load order, the merge, the file —
//! is `ac_ui::keymap` (`types/enums.md` §11.6.2).
//!
//! KEYMAP (`sym:CMasterInputMap::Serialize`):
//!
//! ```text
//! u32  DID
//! pstrA m_strName                          ("DefaultMap" / "gmDefaultMap")
//! 16B  m_guidMap
//! u32  device count, count × { u8 DeviceType, 16B GUID }
//! u32  meta-key count, count × { u32 ControlSpecification, u32 mask }
//! u32  section count, count × { u32 inputmap_id,
//!        u32 binding count, count × { u32 spec, u32 m_metamode, u32 m_activation, u32 action } }
//! ```
//!
//! ACTIONMAP (`sym:ActionMap::Serialize`):
//!
//! ```text
//! u32  DID
//! ihl  m_hashInputMaps       (cu32 buckets + cu32 count, count × (u32 inputmap_id, ihl))
//!        inner ihl: count × (u32 action_id, ActionMapValue)
//! u32  m_didStringTable
//! ihash m_hashConflictingMaps (u8 bucket idx + cu32 count,
//!        count × (u32 key, u32 m_eInputMap + u32 count + count × u32))
//! ActionMapValue: u32 magic (0), u8 vestigial (0/1), u32 m_eToggleType,
//!        u32 count + count × u32 (vestigial), u32 m_eActionClass, u32 m_action_name,
//!        u32 m_description
//! ```

use crate::cursor::Cur;
use crate::uilayout::IHash;
use crate::uiprims::{
    bool8, cu32, done, parse_ihash, pstr_a, put_bool8, put_cu32, put_ihash, put_pstr_a, UiDatError,
};

/// KEYMAP mapper row `gmDefault` → `gmDefaultMap`, the game bindings (§11.6).
pub const GM_DEFAULT_MAP: u32 = 0x1400_0000;
/// KEYMAP mapper row `Default` → `DefaultMap`, the engine bindings (§11.6).
pub const DEFAULT_MAP: u32 = 0x1400_0002;
/// The ACTIONMAP record (§11.5): ACTIONMAP mapper row 1 `Default`.
pub const ACTION_MAP: u32 = 0x2600_0000;

/// §11.5 law 3's held-style mask: `Down | DblClickDown | NearbyDown | Analog`.
pub const HELD_STYLE_ACTIVATION: u32 = 0xA9;

/// `ControlSpecification` — one u32 packing `{u8 m_idxDevice, u8 m_eSubControl,
/// u16 m_ofsKey}` (§11.6): device index in the low byte, sub-control next, the
/// DirectInput data offset (a DIK scan code on the keyboard) in the high half.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ControlSpec(pub u32);

impl ControlSpec {
    pub fn new(device: u8, sub: u8, key: u16) -> ControlSpec {
        ControlSpec(u32::from(device) | (u32::from(sub) << 8) | (u32::from(key) << 16))
    }
    pub fn device(self) -> u8 {
        self.0 as u8
    }
    pub fn sub(self) -> u8 {
        (self.0 >> 8) as u8
    }
    pub fn key(self) -> u16 {
        (self.0 >> 16) as u16
    }
    /// The same control on another device index — §11.6.2 merge pass 2's remap.
    pub fn with_device(self, device: u8) -> ControlSpec {
        ControlSpec((self.0 & !0xFF) | u32::from(device))
    }
}

/// One `{u8 DeviceType, 16B GUID}` device row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KeymapDevice {
    pub device_type: u8,
    pub guid: [u8; 16],
}

/// One binding: the `QualifiedControl` `{spec, m_metamode, m_activation}` and the
/// action it fires.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KeymapBinding {
    pub control: ControlSpec,
    pub metamode: u32,
    pub activation: u32,
    pub action: u32,
}

/// One section: an input map id and its bindings, in record order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeymapSection {
    pub input_map: u32,
    pub bindings: Vec<KeymapBinding>,
}

/// One KEYMAP record (§11.6).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeymapRecord {
    pub did: u32,
    pub name: Vec<u8>,
    pub guid: [u8; 16],
    pub devices: Vec<KeymapDevice>,
    /// `(ControlSpecification, mask)` — the mask in memory order, bit 31 down.
    pub meta_keys: Vec<(ControlSpec, u32)>,
    pub sections: Vec<KeymapSection>,
}

fn guid(c: &mut Cur) -> Result<[u8; 16], UiDatError> {
    let b = c.take(16)?;
    let mut g = [0u8; 16];
    g.copy_from_slice(b);
    Ok(g)
}

fn count(c: &mut Cur) -> Result<usize, UiDatError> {
    Ok(c.u32()? as usize)
}

impl KeymapRecord {
    /// `CMasterInputMap::Serialize` read back, with exact consumption.
    pub fn parse(b: &[u8]) -> Result<KeymapRecord, UiDatError> {
        let mut c = Cur { b, off: 0 };
        let did = c.u32()?;
        let name = pstr_a(&mut c)?;
        let map_guid = guid(&mut c)?;
        let n = count(&mut c)?;
        let mut devices = Vec::with_capacity(n.min(256));
        for _ in 0..n {
            let device_type = c.u8()?;
            devices.push(KeymapDevice {
                device_type,
                guid: guid(&mut c)?,
            });
        }
        let n = count(&mut c)?;
        let mut meta_keys = Vec::with_capacity(n.min(64));
        for _ in 0..n {
            meta_keys.push((ControlSpec(c.u32()?), c.u32()?));
        }
        let n = count(&mut c)?;
        let mut sections = Vec::with_capacity(n.min(64));
        for _ in 0..n {
            let input_map = c.u32()?;
            let m = count(&mut c)?;
            let mut bindings = Vec::with_capacity(m.min(1024));
            for _ in 0..m {
                bindings.push(KeymapBinding {
                    control: ControlSpec(c.u32()?),
                    metamode: c.u32()?,
                    activation: c.u32()?,
                    action: c.u32()?,
                });
            }
            sections.push(KeymapSection {
                input_map,
                bindings,
            });
        }
        done(&c)?;
        Ok(KeymapRecord {
            did,
            name,
            guid: map_guid,
            devices,
            meta_keys,
            sections,
        })
    }

    /// The record re-encoded from the parsed model alone.
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend(self.did.to_le_bytes());
        put_pstr_a(&mut out, &self.name);
        out.extend(self.guid);
        out.extend((self.devices.len() as u32).to_le_bytes());
        for d in &self.devices {
            out.push(d.device_type);
            out.extend(d.guid);
        }
        out.extend((self.meta_keys.len() as u32).to_le_bytes());
        for (s, m) in &self.meta_keys {
            out.extend(s.0.to_le_bytes());
            out.extend(m.to_le_bytes());
        }
        out.extend((self.sections.len() as u32).to_le_bytes());
        for s in &self.sections {
            out.extend(s.input_map.to_le_bytes());
            out.extend((s.bindings.len() as u32).to_le_bytes());
            for b in &s.bindings {
                out.extend(b.control.0.to_le_bytes());
                out.extend(b.metamode.to_le_bytes());
                out.extend(b.activation.to_le_bytes());
                out.extend(b.action.to_le_bytes());
            }
        }
        out
    }

    pub fn binding_count(&self) -> usize {
        self.sections.iter().map(|s| s.bindings.len()).sum()
    }
}

/// `SerializeIntrusiveHashList` as stored: the bucket COUNT (not an index — §11.9
/// trap 1) and the entries in stored order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ihl<V> {
    pub buckets: u32,
    pub entries: Vec<(u32, V)>,
}

impl<V> Ihl<V> {
    pub fn get(&self, key: u32) -> Option<&V> {
        self.entries.iter().find(|(k, _)| *k == key).map(|(_, v)| v)
    }
}

fn parse_ihl<V>(
    c: &mut Cur,
    mut value: impl FnMut(&mut Cur) -> Result<V, UiDatError>,
) -> Result<Ihl<V>, UiDatError> {
    let buckets = cu32(c)?;
    let n = cu32(c)? as usize;
    let mut entries = Vec::with_capacity(n.min(4096));
    for _ in 0..n {
        let key = c.u32()?;
        entries.push((key, value(c)?));
    }
    Ok(Ihl { buckets, entries })
}

fn put_ihl<V>(out: &mut Vec<u8>, h: &Ihl<V>, mut value: impl FnMut(&mut Vec<u8>, &V)) {
    put_cu32(out, h.buckets);
    put_cu32(out, h.entries.len() as u32);
    for (k, v) in &h.entries {
        out.extend(k.to_le_bytes());
        value(out, v);
    }
}

/// One `ActionMapValue` (§11.5): the toggle type, the action class and the two
/// string ids, plus the two vestigial fields kept only so the record re-encodes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActionMapValue {
    pub vestigial_flag: bool,
    pub toggle_type: u32,
    pub vestigial_list: Vec<u32>,
    pub action_class: u32,
    pub name: u32,
    pub description: u32,
}

fn parse_value(c: &mut Cur) -> Result<ActionMapValue, UiDatError> {
    let magic = c.u32()?;
    if magic != 0 {
        return Err(UiDatError::BadMagic(magic));
    }
    let vestigial_flag = bool8(c)?;
    let toggle_type = c.u32()?;
    let n = count(c)?;
    let mut vestigial_list = Vec::with_capacity(n.min(64));
    for _ in 0..n {
        vestigial_list.push(c.u32()?);
    }
    Ok(ActionMapValue {
        vestigial_flag,
        toggle_type,
        vestigial_list,
        action_class: c.u32()?,
        name: c.u32()?,
        description: c.u32()?,
    })
}

fn put_value(out: &mut Vec<u8>, v: &ActionMapValue) {
    out.extend(0u32.to_le_bytes());
    put_bool8(out, v.vestigial_flag);
    out.extend(v.toggle_type.to_le_bytes());
    out.extend((v.vestigial_list.len() as u32).to_le_bytes());
    for x in &v.vestigial_list {
        out.extend(x.to_le_bytes());
    }
    out.extend(v.action_class.to_le_bytes());
    out.extend(v.name.to_le_bytes());
    out.extend(v.description.to_le_bytes());
}

/// One `m_hashConflictingMaps` row: `m_eInputMap` and the maps it conflicts with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConflictRow {
    pub input_map: u32,
    pub conflicting: Vec<u32>,
}

/// The ACTIONMAP record (§11.5).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActionMapRecord {
    pub did: u32,
    pub input_maps: Ihl<Ihl<ActionMapValue>>,
    pub string_table: u32,
    pub conflicts: IHash<ConflictRow>,
}

impl ActionMapRecord {
    /// `ActionMap::Serialize` read back, with exact consumption.
    pub fn parse(b: &[u8]) -> Result<ActionMapRecord, UiDatError> {
        let mut c = Cur { b, off: 0 };
        let did = c.u32()?;
        let input_maps = parse_ihl(&mut c, |c| parse_ihl(c, parse_value))?;
        let string_table = c.u32()?;
        let conflicts = parse_ihash(&mut c, |c, _| {
            let input_map = c.u32()?;
            let n = count(c)?;
            let mut conflicting = Vec::with_capacity(n.min(64));
            for _ in 0..n {
                conflicting.push(c.u32()?);
            }
            Ok(ConflictRow {
                input_map,
                conflicting,
            })
        })?;
        done(&c)?;
        Ok(ActionMapRecord {
            did,
            input_maps,
            string_table,
            conflicts,
        })
    }

    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend(self.did.to_le_bytes());
        put_ihl(&mut out, &self.input_maps, |out, inner| {
            put_ihl(out, inner, put_value)
        });
        out.extend(self.string_table.to_le_bytes());
        put_ihash(&mut out, &self.conflicts, |out, r| {
            out.extend(r.input_map.to_le_bytes());
            out.extend((r.conflicting.len() as u32).to_le_bytes());
            for m in &r.conflicting {
                out.extend(m.to_le_bytes());
            }
        });
        out
    }

    /// The action's row in one input map.
    pub fn row(&self, input_map: u32, action: u32) -> Option<&ActionMapValue> {
        self.input_maps.get(input_map)?.get(action)
    }

    /// `ActionMap::GetConflictingInputMaps(map)` — §11.5 law 4, the list
    /// §11.6.2's `AddMapping` walks.
    pub fn conflicting_maps(&self, input_map: u32) -> &[u32] {
        self.conflicts
            .get(input_map)
            .map_or(&[][..], |r| r.conflicting.as_slice())
    }

    /// §11.5 law 1, `IsUserBindable`.
    pub fn is_user_bindable(&self, input_map: u32, action: u32) -> bool {
        self.row(input_map, action)
            .is_some_and(|r| r.action_class != 0 && r.name != 0)
    }

    /// `framework.md` §3.11.3: the matched action's toggle type — **3** when the
    /// action has no row.
    pub fn toggle_type(&self, input_map: u32, action: u32) -> u32 {
        self.row(input_map, action).map_or(3, |r| r.toggle_type)
    }

    /// §11.5 law 3, `VerifyActivationAndToggleType`'s coupling: a toggle type in
    /// 4..=5 needs an activation intersecting `0xA9`.
    pub fn activation_allowed(&self, input_map: u32, action: u32, activation: u32) -> bool {
        match self.row(input_map, action).map(|r| r.toggle_type) {
            Some(4..=5) => activation & HELD_STYLE_ACTIVATION != 0,
            _ => true,
        }
    }

    pub fn row_count(&self) -> usize {
        self.input_maps
            .entries
            .iter()
            .map(|(_, m)| m.entries.len())
            .sum()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn portal() -> Option<crate::Container<crate::container::DatFile>> {
        let install = std::env::var("AC_INSTALL").ok()?;
        crate::Container::open(&std::path::Path::new(&install).join("client_portal.dat")).ok()
    }

    fn read(p: &mut crate::Container<crate::container::DatFile>, did: u32) -> Vec<u8> {
        let e = p.lookup(ac_types::DataId(did)).unwrap().unwrap();
        p.read(&e).unwrap()
    }

    #[test]
    fn control_spec_packs_device_sub_key() {
        // §11.6.1: 0x00370000 = {device 0, sub 0, key 0x37}.
        let s = ControlSpec(0x0037_0000);
        assert_eq!((s.device(), s.sub(), s.key()), (0, 0, 0x37));
        assert_eq!(ControlSpec::new(0, 0, 0x37), s);
        assert_eq!(
            ControlSpec::new(1, 2, 8).with_device(0),
            ControlSpec::new(0, 2, 8)
        );
    }

    /// §11.6's census, byte-exact re-encode, and the §11.6.1 row; §11.5's census and
    /// the conflicts row the witness arithmetic turns on. Skipped without `$AC_INSTALL`.
    #[test]
    fn retail_records_parse_exactly_and_match_the_census() {
        let Some(mut p) = portal() else {
            eprintln!("AC_INSTALL unset — skipping");
            return;
        };
        let gm_bytes = read(&mut p, GM_DEFAULT_MAP);
        let gm = KeymapRecord::parse(&gm_bytes).unwrap();
        assert_eq!(gm.encode(), gm_bytes);
        assert_eq!(gm.name, b"gmDefaultMap");
        assert_eq!((gm.sections.len(), gm.binding_count()), (14, 133));
        let d_bytes = read(&mut p, DEFAULT_MAP);
        let d = KeymapRecord::parse(&d_bytes).unwrap();
        assert_eq!(d.encode(), d_bytes);
        assert_eq!(d.name, b"DefaultMap");
        assert_eq!((d.sections.len(), d.binding_count()), (7, 51));
        // §11.6.1: exactly one binding on DIK 0x37, in UICommands, Click, no mask.
        let hits: Vec<_> = gm
            .sections
            .iter()
            .flat_map(|s| s.bindings.iter().map(move |b| (s.input_map, *b)))
            .filter(|(_, b)| b.control.key() == 0x37 && b.control.device() == 0)
            .collect();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].0, 0x1000_0009);
        assert_eq!(hits[0].1.control, ControlSpec(0x0037_0000));
        assert_eq!(
            (hits[0].1.metamode, hits[0].1.activation, hits[0].1.action),
            (0, 3, 0x55)
        );
        // §6.25.7: SelectionExamine on 0x00120000.
        assert!(gm.sections.iter().any(|s| s
            .bindings
            .iter()
            .any(|b| b.action == 0x1000_002B && b.control == ControlSpec(0x0012_0000))));
        // framework.md §3.11.6: the wheel is device 1, key 0x08, sub 1 / 2.
        let wheel: Vec<_> = d
            .sections
            .iter()
            .flat_map(|s| s.bindings.iter())
            .filter(|b| b.control.device() == 1 && b.control.key() == 0x08)
            .map(|b| (b.control.sub(), b.action))
            .collect();
        assert_eq!(wheel, vec![(1, 5), (2, 6)]);
        // §11.6: CtrlShiftEsc = spec 0x00010000, metamode 0xC0000000.
        assert!(d
            .sections
            .iter()
            .flat_map(|s| s.bindings.iter())
            .any(|b| { b.control == ControlSpec(0x0001_0000) && b.metamode == 0xC000_0000 }));
        let am_bytes = read(&mut p, ACTION_MAP);
        let am = ActionMapRecord::parse(&am_bytes).unwrap();
        assert_eq!(am.encode(), am_bytes);
        assert_eq!(am.input_maps.entries.len(), 27);
        assert_eq!(am.row_count(), 389);
        assert_eq!(am.conflicts.entries.len(), 16);
        assert_eq!(am.string_table, 0x2300_0005);
        // §11.6.2's reconciliation: QuickslotCommands lists UICommands, not MagicCombat.
        let q = am.conflicting_maps(0x1000_000C);
        assert!(q.contains(&0x1000_0009), "{q:x?}");
        assert!(!q.contains(&0x1000_0005), "{q:x?}");
        // §11.6.1: CaptureScreenshot's row — toggle 3, class 3, bindable.
        let r = am.row(0x1000_0009, 0x55).unwrap();
        assert_eq!((r.toggle_type, r.action_class), (3, 3));
        assert!(am.is_user_bindable(0x1000_0009, 0x55));
    }
}

//! The keymap reading of a node document — `CMasterInputMap::FromFileNode` and
//! `ToFileNode` (`types/enums.md` §11.6.2): the four positional parts, the binding
//! line, the bit-reversed meta mask, and the writer's omissions.

use super::controls;
use super::node::{self, Node};
use super::{
    activation, Device, Guid, InputMap, MasterInputMap, QualifiedControl, DEVICE_TYPE_NAMES,
    SUB_CONTROL_NAMES,
};
use ac_dat::enummapper::EnumMapperChain;
use ac_dat::keymap::{ActionMapRecord, ControlSpec};

/// The two name spaces a keymap file spells in: `EnumMapper` table **`0x19`**
/// InputActions (a binding's action) and **`0x1A`** InputMap (a section).
pub trait Names {
    fn action_id(&self, name: &str) -> Option<u32>;
    fn action_name(&self, id: u32) -> Option<String>;
    fn map_id(&self, name: &str) -> Option<u32>;
    fn map_name(&self, id: u32) -> Option<String>;
}

/// [`Names`] over the DAT's two chains (§11.2 / §11.3); the reverse lookup is
/// case-insensitive, as the client's load-time reverse map is (§11.4).
pub struct ChainNames<'a> {
    pub actions: &'a EnumMapperChain,
    pub maps: &'a EnumMapperChain,
}

fn text(b: &[u8]) -> String {
    b.iter().map(|&c| char::from(c)).collect()
}

impl Names for ChainNames<'_> {
    fn action_id(&self, name: &str) -> Option<u32> {
        self.actions.id_for(name)
    }
    fn action_name(&self, id: u32) -> Option<String> {
        self.actions.name_for(id).map(text)
    }
    fn map_id(&self, name: &str) -> Option<u32> {
        self.maps.id_for(name)
    }
    fn map_name(&self, id: u32) -> Option<String> {
        self.maps.name_for(id).map(text)
    }
}

/// Why `AddKeyMap(PString)` returned false. Any one of these rejects the WHOLE
/// file (§11.6.2: "There is no partial file").
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum FileError {
    #[error("parse: {0}")]
    Parse(#[from] node::ParseError),
    #[error("ERROR - must have exactly 4 parts (Name, Devices, MetaKeys, Bindings)")]
    Parts,
    #[error("the name part carries no GUID")]
    NoMapGuid,
    #[error("bad GUID {0:?}")]
    BadGuid(String),
    #[error("unknown device type {0:?}")]
    BadDeviceType(String),
    #[error("ERROR - Invalid index {0}, index must be between 1 and 32")]
    BadMetaIndex(String),
    #[error("ERROR - Must have 2 or 3 sub nodes")]
    SpecShape,
    #[error("bad device index {0:?}")]
    BadDeviceIndex(String),
    #[error("ERROR - invalid device constant name {0:?}")]
    BadControlName(String),
    #[error("unknown sub-control {0:?}")]
    BadSubControl(String),
    #[error("unknown input map {0:?}")]
    BadMap(String),
    #[error("unknown action {0:?}")]
    BadAction(String),
    #[error("binding {0:?} has no control-spec node or more than three")]
    BindingShape(String),
    #[error("bad meta mask {0:?}")]
    BadMask(String),
    #[error("bad activation {0:?}")]
    BadActivation(String),
    #[error(
        "{0}: a held action needs an activation in 0xA9 (momentary, etc. vs tap, dblclick, etc)"
    )]
    ToggleActivation(String),
    #[error("{0}: refused — its control is already bound in a conflicting map")]
    Conflict(String),
}

/// `GetNameAsUInt32` — the writer always emits `0x%08X`; a `0x` prefix reads as
/// hex, anything else as decimal.
fn uint(s: &str) -> Option<u32> {
    match s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
        Some(h) => u32::from_str_radix(h, 16).ok(),
        None => s.parse().ok(),
    }
}

/// A control-spec node's children: `<device index> <control name> [<sub>]`.
fn control_spec(kids: &[Node], devices: Option<usize>) -> Result<ControlSpec, FileError> {
    if !(2..=3).contains(&kids.len()) {
        return Err(FileError::SpecShape);
    }
    let dev = uint(&kids[0].name)
        .filter(|&d| {
            d < 0x100
                && match devices {
                    Some(n) => (d as usize) < n,
                    None => true,
                }
        })
        .ok_or_else(|| FileError::BadDeviceIndex(kids[0].name.clone()))?;
    let key = controls::semantic_by_name(&kids[1].name)
        .ok_or_else(|| FileError::BadControlName(kids[1].name.clone()))?;
    let sub = match kids.get(2) {
        None => 0,
        Some(k) => SUB_CONTROL_NAMES
            .iter()
            .position(|n| *n == k.name)
            .ok_or_else(|| FileError::BadSubControl(k.name.clone()))? as u8,
    };
    Ok(ControlSpec::new(dev as u8, sub, key))
}

fn guid_of(n: &Node) -> Result<Guid, FileError> {
    let g = n.children.first().ok_or(FileError::NoMapGuid)?;
    Guid::parse(&g.name).ok_or_else(|| FileError::BadGuid(g.name.clone()))
}

/// `CMasterInputMap::FromFileNode` — a TEMPORARY map built from the document.
pub fn from_file_node(
    doc: &[Node],
    names: &dyn Names,
    am: &ActionMapRecord,
) -> Result<MasterInputMap, FileError> {
    if doc.len() != 4 {
        return Err(FileError::Parts);
    }
    let mut m = MasterInputMap::new();
    m.name = doc[0].name.clone();
    m.guid = guid_of(&doc[0])?;
    for d in &doc[1].children {
        let device_type = DEVICE_TYPE_NAMES
            .iter()
            .position(|n| *n == d.name)
            .ok_or_else(|| FileError::BadDeviceType(d.name.clone()))?
            as u8;
        m.devices.push(Device {
            device_type,
            guid: guid_of(d)?,
        });
    }
    for k in &doc[2].children {
        let idx: u32 = k
            .name
            .parse()
            .ok()
            .filter(|n| (1..=32).contains(n))
            .ok_or_else(|| FileError::BadMetaIndex(k.name.clone()))?;
        let spec = control_spec(&k.children, Some(m.devices.len()))?;
        let mask = 1u32 << (32 - idx);
        m.meta_keys.push((spec, mask));
        m.used_meta_keys |= mask;
    }
    for sec in &doc[3].children {
        let map = names
            .map_id(&sec.name)
            .ok_or_else(|| FileError::BadMap(sec.name.clone()))?;
        if m.section(map).is_none() {
            m.sections.push(InputMap {
                id: map,
                bindings: Vec::new(),
            });
        }
        for b in &sec.children {
            let action = names
                .action_id(&b.name)
                .ok_or_else(|| FileError::BadAction(b.name.clone()))?;
            let (Some(spec_node), true) = (b.children.first(), b.children.len() <= 3) else {
                return Err(FileError::BindingShape(b.name.clone()));
            };
            let control = control_spec(&spec_node.children, None)?;
            let mask = match b.children.get(1) {
                None => 0,
                Some(n) => uint(&n.name).ok_or_else(|| FileError::BadMask(n.name.clone()))?,
            };
            let act = match b.children.get(2) {
                None => activation::CLICK,
                Some(n) => activation::parse(&n.name)
                    .ok_or_else(|| FileError::BadActivation(n.name.clone()))?,
            };
            if !am.activation_allowed(map, action, act) {
                return Err(FileError::ToggleActivation(b.name.clone()));
            }
            // §11.6.2: the file's mask is the BIT REVERSAL of m_metamode.
            let qc = QualifiedControl {
                control,
                metamode: mask.reverse_bits(),
                activation: act,
            };
            if !m.add_mapping(map, action, qc, am) {
                return Err(FileError::Conflict(b.name.clone()));
            }
        }
    }
    Ok(m)
}

/// `AddKeyMap(PString)`'s front half: parse + `FromFileNode`.
pub fn from_file_bytes(
    src: &[u8],
    names: &dyn Names,
    am: &ActionMapRecord,
) -> Result<MasterInputMap, FileError> {
    from_file_node(&node::parse(src)?, names, am)
}

/// A control spec's children as the writer spells them; the control name comes
/// from `GetNameBySemantic` on the device's TYPE, and the empty string when the
/// picker yields none. A sub-control is written only when it is not `None`.
fn spec_children(spec: ControlSpec, devices: &[Device]) -> Vec<Node> {
    let dt = devices
        .get(usize::from(spec.device()))
        .map_or(0, |d| d.device_type);
    let mut kids = vec![
        Node::leaf(spec.device().to_string()),
        Node::leaf(controls::name_by_semantic(dt, spec.key()).unwrap_or("")),
    ];
    if let Some(n) = SUB_CONTROL_NAMES
        .get(usize::from(spec.sub()))
        .filter(|_| spec.sub() != 0)
    {
        kids.push(Node::leaf(*n));
    }
    kids
}

/// `CMasterInputMap::ToFileNode` — the whole live map. The ~50-line header
/// (`StringInfo(compute_str_hash("ID_KeymapHelp"), table enum 3)`) is NOT attached:
/// that string is unresolved in `specs/` (§11.6.2 UNKNOWN (b)).
pub fn to_file_node(m: &MasterInputMap, names: &dyn Names) -> Vec<Node> {
    let name = Node::with(m.name.clone(), vec![Node::leaf(m.guid.text())]);
    let devices = Node::with(
        "Devices",
        m.devices
            .iter()
            .map(|d| {
                let t = DEVICE_TYPE_NAMES
                    .get(usize::from(d.device_type))
                    .copied()
                    .unwrap_or("Invalid");
                Node::with(t, vec![Node::leaf(d.guid.text())])
            })
            .collect(),
    );
    let meta = Node::with(
        "MetaKeys",
        m.meta_keys
            .iter()
            .map(|(s, mask)| {
                Node::with(
                    (32 - mask.trailing_zeros()).to_string(),
                    spec_children(*s, &m.devices),
                )
            })
            .collect(),
    );
    let bindings = Node::with(
        "Bindings",
        m.sections
            .iter()
            .map(|sec| {
                Node::with(
                    names.map_name(sec.id).unwrap_or_default(),
                    sec.bindings
                        .iter()
                        .map(|(q, a)| {
                            let mut kids =
                                vec![Node::with("", spec_children(q.control, &m.devices))];
                            // Both tails omitted only when metamode == 0 AND the
                            // activation is Click; once either is written, the mask
                            // is always written so the activation stays in slot 2.
                            if q.metamode != 0 || q.activation != activation::CLICK {
                                kids.push(Node::leaf(format!(
                                    "0x{:08X}",
                                    q.metamode.reverse_bits()
                                )));
                            }
                            if q.activation != activation::CLICK {
                                kids.push(Node::leaf(activation::name(q.activation)));
                            }
                            Node::with(names.action_name(*a).unwrap_or_default(), kids)
                        })
                        .collect(),
                )
            })
            .collect(),
    );
    vec![name, devices, meta, bindings]
}

/// `SaveKeyMap`'s bytes: `ToFileNode` + `PFileParser::SaveToFile`.
pub fn to_file_bytes(m: &MasterInputMap, names: &dyn Names) -> Vec<u8> {
    node::to_bytes(&node::write(&to_file_node(m, names)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use ac_dat::keymap::Ihl;
    use ac_dat::uilayout::IHash;

    struct Fixed;
    const ACTIONS: [(&str, u32); 4] = [
        ("SelectionExamine", 0x1000_002B),
        ("MovementStrafeLeft", 0x32),
        ("PointerX", 2),
        ("CtrlShiftEsc", 0x70),
    ];
    const MAPS: [(&str, u32); 3] = [
        ("UICommands", 0x1000_0009),
        ("MovementCommands", 4),
        ("MouseCommands", 3),
    ];
    impl Names for Fixed {
        fn action_id(&self, n: &str) -> Option<u32> {
            ACTIONS
                .iter()
                .find(|(s, _)| s.eq_ignore_ascii_case(n))
                .map(|x| x.1)
        }
        fn action_name(&self, id: u32) -> Option<String> {
            ACTIONS.iter().find(|x| x.1 == id).map(|x| x.0.to_string())
        }
        fn map_id(&self, n: &str) -> Option<u32> {
            MAPS.iter()
                .find(|(s, _)| s.eq_ignore_ascii_case(n))
                .map(|x| x.1)
        }
        fn map_name(&self, id: u32) -> Option<String> {
            MAPS.iter().find(|x| x.1 == id).map(|x| x.0.to_string())
        }
    }

    fn am() -> ActionMapRecord {
        ActionMapRecord {
            did: 0x2600_0000,
            input_maps: Ihl {
                buckets: 11,
                entries: Vec::new(),
            },
            string_table: 0,
            conflicts: IHash {
                bucket_index: 0,
                entries: Vec::new(),
            },
        }
    }

    // `concat!` of whole lines: a `\`-continued literal would strip the indents.
    const DOC: &str = concat!(
        "\"User Defined Keymap\" [ 00000240-0016-0000-3B00-0000D0020000 ]\r\n",
        "\r\n",
        "Devices\r\n",
        "[\r\n",
        "  Keyboard [ GUID_SysKeyboard ]\r\n",
        "  Mouse [ GUID_SysMouse ]\r\n",
        "  Virtual [ GUID_Virtual ]\r\n",
        "  Joystick [ 8F09E790-786F-11F1-8001-444553540000 ]\r\n",
        "]\r\n",
        "\r\n",
        "MetaKeys\r\n",
        "[\r\n",
        "  1 [ 0 DIK_LSHIFT ]\r\n",
        "  2 [ 0 DIK_LCONTROL ]\r\n",
        "  3 [ 0 DIK_LMENU ]\r\n",
        "  5 [ 1 DIMOFS_BUTTON3 ]\r\n",
        "]\r\n",
        "\r\n",
        "Bindings\r\n",
        "[\r\n",
        "  MovementCommands\r\n",
        "  [\r\n",
        "    MovementStrafeLeft [ \"\" [ 0 DIK_A ] 0x00000004 ]\r\n",
        "  ]\r\n",
        "\r\n",
        "  UICommands\r\n",
        "  [\r\n",
        "    SelectionExamine [ \"\" [ 0 DIK_E ] ]\r\n",
        "  ]\r\n",
        "\r\n",
        "  MouseCommands\r\n",
        "  [\r\n",
        "    PointerX [ \"\" [ 1 DIMOFS_X ] 0x00000000 Analog ]\r\n",
        "    CtrlShiftEsc [ \"\" [ 0 DIK_ESCAPE ] 0x00000003 ]\r\n",
        "  ]\r\n",
        "]\r\n",
    );

    /// The four parts, the bit reversal and the tail defaults read — and the
    /// writer puts back the same bytes (header aside), so load → write → load is
    /// a fixpoint.
    #[test]
    fn a_document_reads_and_writes_back_byte_for_byte() {
        let m = from_file_bytes(DOC.as_bytes(), &Fixed, &am()).unwrap();
        assert_eq!(m.devices.len(), 4);
        assert_eq!(m.meta_keys[0].1, 0x8000_0000);
        assert_eq!(m.meta_keys[3].1, 0x0800_0000);
        let strafe = m.section(4).unwrap().bindings[0].0;
        assert_eq!(strafe.metamode, 0x2000_0000);
        assert_eq!(strafe.activation, 3);
        let mouse = &m.section(3).unwrap().bindings;
        assert_eq!(mouse[0].0.activation, 0x80);
        assert_eq!(mouse[1].0.metamode, 0xC000_0000);
        let back = to_file_bytes(&m, &Fixed);
        assert_eq!(String::from_utf8_lossy(&back), DOC);
        let again = from_file_bytes(&back, &Fixed, &am()).unwrap();
        assert_eq!(again, m);
    }

    /// One bad line rejects the whole file.
    #[test]
    fn a_bad_line_rejects_the_file() {
        let bad = DOC.replace("DIK_E", "DIK_NOPE");
        assert!(matches!(
            from_file_bytes(bad.as_bytes(), &Fixed, &am()),
            Err(FileError::BadControlName(_))
        ));
        let three = DOC.replace("Bindings\r\n[", "#\r\n");
        assert!(from_file_bytes(three.as_bytes(), &Fixed, &am()).is_err());
        let idx = DOC.replace("5 [ 1 DIMOFS_BUTTON3 ]", "33 [ 1 DIMOFS_BUTTON3 ]");
        assert!(matches!(
            from_file_bytes(idx.as_bytes(), &Fixed, &am()),
            Err(FileError::BadMetaIndex(_))
        ));
    }
}

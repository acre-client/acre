//! UI_LAYOUT + MASTER_PROPERTY — the interface layout records and the typed
//! property table they parse against.
//!
//! Implemented from `specs/dat/uilayout.md` (§ references below). Parsing is
//! STRICT: exact consumption, byte-exact re-encoding from the parsed model
//! alone, the hash-key/id equality the spec gates, and the doubled media
//! type equality. Only the v1 record shape (`ver_ >= 3`) is implemented —
//! the v0 shape has zero retail witnesses (§3.1.2) and the client's own
//! write path refuses to produce it; a v0 record is a distinct error, not a
//! guess.
//!
//! The one structural rule worth restating (§4): property values are
//! TYPELESS on the wire — every value's shape comes from the portal-resident
//! MASTER_PROPERTY record, so [`MasterProperty`] is a parse *dependency* of
//! every layout, not a rendering nicety.

use crate::cursor::Cur;
use crate::uiprims::{
    bool8, cu32, done, parse_ihash, pstr_a, pstr_w, put_bool8, put_cu32, put_ihash, put_pstr_a,
    put_pstr_w,
};
pub use crate::uiprims::{IHash, UiDatError, BUCKET_PRIMES};

type Result<T> = std::result::Result<T, UiDatError>;

/// §3.7: one `BasePropertyDesc` — six header words, up to three values in
/// this desc's own type, the timeout, the twelve packed bytes, and the
/// available-property set (value gated == key by the parser).
#[derive(Debug, Clone, PartialEq)]
pub struct PropertyDesc {
    pub name: u32,
    pub ptype: u32,
    pub group: u32,
    pub provider: u32,
    pub data: u32,
    pub patch_flags: u32,
    pub default: Option<PropValue>,
    pub min: Option<PropValue>,
    pub max: Option<PropValue>,
    /// f32 bit pattern, kept raw for exact re-encoding.
    pub prediction_timeout_bits: u32,
    pub inheritance_type: u8,
    pub dat_file_type: u8,
    pub propagation_type: u8,
    pub caching_type: u8,
    /// m_bRequired, m_bReadOnly, m_bNoCheckpoint, m_bRecorded, m_bDoNotReplay,
    /// m_bAbsoluteTimeStamp, m_bGroupable, m_bPropagateToChildren.
    pub flags8: [bool; 8],
    /// key = name id; the stored value repeats the key (gated).
    pub available: IHash<u32>,
}

/// §3.7: the MASTER_PROPERTY record (`0x39000001`) — the embedded name
/// mapper and the 383 descriptors.
#[derive(Debug, Clone, PartialEq)]
pub struct MasterProperty {
    pub did: u32,
    /// Stored as 0 (embedded, never fetched by DID).
    pub mapper_did: u32,
    /// 0 in retail.
    pub base_emp_did: u32,
    /// key = property-name id, value = the name (pstrA, kept raw).
    pub names: IHash<Vec<u8>>,
    /// key = name id (== each desc's `name`, gated).
    pub descs: IHash<PropertyDesc>,
}

impl MasterProperty {
    /// §3.5: name id -> wire type, the lookup every layout parse hangs on.
    pub fn type_of(&self, name: u32) -> Option<u32> {
        self.descs.get(name).map(|d| d.ptype)
    }

    /// Name id for an ASCII spelling (e.g. `UICore_Text_entry`) — the
    /// data-driven join a client uses instead of hard-coding ids.
    pub fn name_id(&self, spelling: &[u8]) -> Option<u32> {
        self.names
            .entries
            .iter()
            .find(|(_, n)| n.as_slice() == spelling)
            .map(|(k, _)| *k)
    }

    pub fn parse(b: &[u8]) -> Result<Self> {
        let mut c = Cur { b, off: 0 };
        let did = c.u32()?;
        let mapper_did = c.u32()?;
        let base_emp_did = c.u32()?;
        let names = parse_ihash(&mut c, |c, _| pstr_a(c))?;
        let descs = parse_ihash(&mut c, |c, key| {
            let d = PropertyDesc::parse(c)?;
            if d.name != key {
                return Err(UiDatError::KeyIdMismatch { key, id: d.name });
            }
            Ok(d)
        })?;
        done(&c)?;
        Ok(MasterProperty {
            did,
            mapper_did,
            base_emp_did,
            names,
            descs,
        })
    }

    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(&self.did.to_le_bytes());
        out.extend_from_slice(&self.mapper_did.to_le_bytes());
        out.extend_from_slice(&self.base_emp_did.to_le_bytes());
        put_ihash(&mut out, &self.names, |o, n| put_pstr_a(o, n));
        put_ihash(&mut out, &self.descs, |o, d| d.encode(o));
        out
    }
}

impl PropertyDesc {
    fn parse(c: &mut Cur) -> Result<Self> {
        let name = c.u32()?;
        let ptype = c.u32()?;
        let group = c.u32()?;
        let provider = c.u32()?;
        let data = c.u32()?;
        let patch_flags = c.u32()?;
        // Default/min/max are in this desc's OWN type. Array/Struct nest
        // named properties and would need the (still-parsing) master table;
        // no retail desc carries one (§3.5.1's defaults column), so a nested
        // lookup here fails as UnknownPropertyName rather than guessing.
        let opt = |c: &mut Cur| -> Result<Option<PropValue>> {
            Ok(if bool8(c)? {
                Some(PropValue::parse(c, ptype, &|_| None)?)
            } else {
                None
            })
        };
        let default = opt(c)?;
        let min = opt(c)?;
        let max = opt(c)?;
        let prediction_timeout_bits = c.u32()?;
        let inheritance_type = c.u8()?;
        let dat_file_type = c.u8()?;
        let propagation_type = c.u8()?;
        let caching_type = c.u8()?;
        let mut flags8 = [false; 8];
        for f in &mut flags8 {
            *f = bool8(c)?;
        }
        let available = parse_ihash(c, |c, key| {
            let v = c.u32()?;
            if v != key {
                return Err(UiDatError::KeyIdMismatch { key, id: v });
            }
            Ok(v)
        })?;
        Ok(PropertyDesc {
            name,
            ptype,
            group,
            provider,
            data,
            patch_flags,
            default,
            min,
            max,
            prediction_timeout_bits,
            inheritance_type,
            dat_file_type,
            propagation_type,
            caching_type,
            flags8,
            available,
        })
    }

    fn encode(&self, out: &mut Vec<u8>) {
        for w in [
            self.name,
            self.ptype,
            self.group,
            self.provider,
            self.data,
            self.patch_flags,
        ] {
            out.extend_from_slice(&w.to_le_bytes());
        }
        for v in [&self.default, &self.min, &self.max] {
            match v {
                Some(v) => {
                    put_bool8(out, true);
                    v.encode(out);
                }
                None => put_bool8(out, false),
            }
        }
        out.extend_from_slice(&self.prediction_timeout_bits.to_le_bytes());
        out.push(self.inheritance_type);
        out.push(self.dat_file_type);
        out.push(self.propagation_type);
        out.push(self.caching_type);
        for f in self.flags8 {
            put_bool8(out, f);
        }
        put_ihash(out, &self.available, |o, v| {
            o.extend_from_slice(&v.to_le_bytes())
        });
    }
}

/// §3.5.2: a localizable string reference. The override byte is NOT a
/// validated bool (a stored 2 is legal on disk); `literal` is `Some` iff the
/// byte is exactly 1, otherwise the id pair applies.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StringInfo {
    pub override_byte: u8,
    pub literal: Option<Vec<u16>>,
    pub string_id: u32,
    /// A STRING_TABLE DID.
    pub table_id: u32,
    /// Tool-build debug strings: token, english, comment (retail: absent).
    pub debug: Option<(Vec<u8>, Vec<u8>, Vec<u8>)>,
    /// key = variable id; value below.
    pub variables: IHash<StringVar>,
}

/// One `m_variables` value — a `StringInfoData` (`dat/stringmeta.md` §3.11, which corrects
/// §3.5.2's two-field shape): the resolver's `u16` type (it feeds `StringInfoData::Create`),
/// then the object's own `Serialize` — `m_eType` AGAIN, `m_eVarID`, the per-type payload.
/// No retail witness: all 465 retail `StringInfo`s carry an empty hash (item SM1).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StringVar {
    /// The resolver's peek.
    pub rtype: u16,
    /// `m_eType`, written again by `StringInfoData::Serialize` (equals `rtype`).
    pub etype: u16,
    pub var_id: u32,
    pub data: StringVarData,
}

/// §3.11's payload by type. `Create` allocates `LInt_StringInfoData` for 4 and 6 and
/// `Formatted_LInt_StringInfoData` for 5 and 7 (the wire shapes are identical), so the u64
/// types are held — and rendered — as the signed object retail builds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StringVarData {
    /// 1 `StringInfo_StringInfoData`: a whole nested `StringInfo`.
    Nested(Box<StringInfo>),
    /// 2 `Double_StringInfoData`: `f64` (bits) and `m_iPrecision`.
    Double { bits: u64, precision: u16 },
    /// 3 `Formatted_Double_StringInfoData`.
    FormattedDouble {
        bits: u64,
        precision: u16,
        grouping: bool,
        base: u16,
    },
    /// 4 / 6 `LInt_StringInfoData`.
    LInt(i64),
    /// 5 / 7 `Formatted_LInt_StringInfoData`.
    FormattedLInt {
        value: i64,
        grouping: bool,
        base: u16,
    },
}

impl StringVarData {
    /// `StringInfoData::ToString` (§3.11): a nested `StringInfo` by `nested` (the caller's
    /// `InqStringInternal(keepMeta = true)`); a number by `NumToString` (§3.12) through `lang`
    /// — with no record loaded `NumToString` returns `""`.
    pub fn to_value(
        &self,
        lang: Option<&crate::stringtable::LanguageInfo>,
        nested: &mut dyn FnMut(&StringInfo) -> Vec<u16>,
    ) -> Vec<u16> {
        let num = |v: f64, p: u16, g: bool, b: u16| -> Vec<u16> {
            lang.map_or_else(Vec::new, |l| {
                l.num_to_string(v, p, g, b).encode_utf16().collect()
            })
        };
        match self {
            StringVarData::Nested(si) => nested(si),
            StringVarData::Double { bits, precision } => {
                num(f64::from_bits(*bits), *precision, true, 0xFFFF)
            }
            StringVarData::FormattedDouble {
                bits,
                precision,
                grouping,
                base,
            } => num(f64::from_bits(*bits), *precision, *grouping, *base),
            StringVarData::LInt(v) => num(*v as f64, 0, true, 0xFFFF),
            StringVarData::FormattedLInt {
                value,
                grouping,
                base,
            } => num(*value as f64, 0, *grouping, *base),
        }
    }
}

impl StringInfo {
    fn parse(c: &mut Cur) -> Result<Self> {
        let override_byte = c.u8()?;
        let (literal, string_id, table_id) = if override_byte == 1 {
            (Some(pstr_w(c)?), 0, 0)
        } else {
            (None, c.u32()?, c.u32()?)
        };
        let debug = if bool8(c)? {
            Some((pstr_a(c)?, pstr_a(c)?, pstr_a(c)?))
        } else {
            None
        };
        let variables = parse_ihash(c, |c, _| {
            // `SB_TypeAlloc<StringInfoDataResolver>`: the type, `Create(type)`, then the
            // object's `Serialize` (§3.11).
            let rtype = c.u16()?;
            if !(1..=7).contains(&rtype) {
                return Err(UiDatError::UnknownStringInfoDataType(rtype));
            }
            let etype = c.u16()?;
            let var_id = c.u32()?;
            let data = match rtype {
                1 => StringVarData::Nested(Box::new(StringInfo::parse(c)?)),
                2 => StringVarData::Double {
                    bits: c.u64()?,
                    precision: c.u16()?,
                },
                3 => StringVarData::FormattedDouble {
                    bits: c.u64()?,
                    precision: c.u16()?,
                    grouping: bool8(c)?,
                    base: c.u16()?,
                },
                4 | 6 => StringVarData::LInt(c.u64()? as i64),
                _ => StringVarData::FormattedLInt {
                    value: c.u64()? as i64,
                    grouping: bool8(c)?,
                    base: c.u16()?,
                },
            };
            Ok(StringVar {
                rtype,
                etype,
                var_id,
                data,
            })
        })?;
        Ok(StringInfo {
            override_byte,
            literal,
            string_id,
            table_id,
            debug,
            variables,
        })
    }

    fn encode(&self, out: &mut Vec<u8>) {
        out.push(self.override_byte);
        match &self.literal {
            Some(l) => put_pstr_w(out, l),
            None => {
                out.extend_from_slice(&self.string_id.to_le_bytes());
                out.extend_from_slice(&self.table_id.to_le_bytes());
            }
        }
        match &self.debug {
            Some((t, e, cm)) => {
                put_bool8(out, true);
                put_pstr_a(out, t);
                put_pstr_a(out, e);
                put_pstr_a(out, cm);
            }
            None => put_bool8(out, false),
        }
        put_ihash(out, &self.variables, |o, v| {
            o.extend_from_slice(&v.rtype.to_le_bytes());
            o.extend_from_slice(&v.etype.to_le_bytes());
            o.extend_from_slice(&v.var_id.to_le_bytes());
            match &v.data {
                StringVarData::Nested(si) => si.encode(o),
                StringVarData::Double { bits, precision } => {
                    o.extend_from_slice(&bits.to_le_bytes());
                    o.extend_from_slice(&precision.to_le_bytes());
                }
                StringVarData::FormattedDouble {
                    bits,
                    precision,
                    grouping,
                    base,
                } => {
                    o.extend_from_slice(&bits.to_le_bytes());
                    o.extend_from_slice(&precision.to_le_bytes());
                    put_bool8(o, *grouping);
                    o.extend_from_slice(&base.to_le_bytes());
                }
                StringVarData::LInt(v) => o.extend_from_slice(&v.to_le_bytes()),
                StringVarData::FormattedLInt {
                    value,
                    grouping,
                    base,
                } => {
                    o.extend_from_slice(&value.to_le_bytes());
                    put_bool8(o, *grouping);
                    o.extend_from_slice(&base.to_le_bytes());
                }
            }
        });
    }
}

/// §3.5.1: one typed value. Float-shaped fields keep raw bit patterns so
/// re-encoding is exact for any stored pattern.
#[derive(Debug, Clone, PartialEq)]
pub enum PropValue {
    Bool(bool),
    Integer(u32),
    LongInteger(u64),
    /// f32 bits.
    Float(u32),
    /// 3 x f32 bits.
    Vector([u32; 3]),
    /// Packed RGBA dword.
    Color(u32),
    String(Vec<u8>),
    StringInfo(StringInfo),
    /// Types 0x09 and 0x14 (alias) — one wire shape.
    Enum(u32),
    /// A DID.
    DataFile(u32),
    Waveform([u32; 11]),
    InstanceId(u32),
    Position {
        cell: u32,
        frame: [u32; 7],
    },
    TimeStamp(u64),
    Bitfield32(u32),
    Bitfield64(u64),
    Array(Vec<BaseProperty>),
    Struct(IHash<BaseProperty>),
    StringToken(u32),
    /// NOT 0/1-validated (§4).
    TriState(u8),
}

impl PropValue {
    fn parse(c: &mut Cur, ptype: u32, resolve: &dyn Fn(u32) -> Option<u32>) -> Result<Self> {
        Ok(match ptype {
            0x01 => PropValue::Bool(bool8(c)?),
            0x02 => PropValue::Integer(c.u32()?),
            0x03 => PropValue::LongInteger(c.u64()?),
            0x04 => PropValue::Float(c.u32()?),
            0x05 => PropValue::Vector([c.u32()?, c.u32()?, c.u32()?]),
            0x06 => PropValue::Color(c.u32()?),
            0x07 => PropValue::String(pstr_a(c)?),
            0x08 => PropValue::StringInfo(StringInfo::parse(c)?),
            0x09 | 0x14 => PropValue::Enum(c.u32()?),
            0x0A => PropValue::DataFile(c.u32()?),
            0x0B => {
                let mut w = [0u32; 11];
                for x in &mut w {
                    *x = c.u32()?;
                }
                PropValue::Waveform(w)
            }
            0x0C => PropValue::InstanceId(c.u32()?),
            0x0D => {
                let cell = c.u32()?;
                let mut frame = [0u32; 7];
                for x in &mut frame {
                    *x = c.u32()?;
                }
                PropValue::Position { cell, frame }
            }
            0x0E => PropValue::TimeStamp(c.u64()?),
            0x0F => PropValue::Bitfield32(c.u32()?),
            0x10 => PropValue::Bitfield64(c.u64()?),
            0x11 => {
                // §3.5.1: Array count is a PLAIN u32, not cu32 (§4's gotcha).
                let n = c.u32()? as usize;
                let mut items = Vec::with_capacity(n.min(1 << 16));
                for _ in 0..n {
                    items.push(BaseProperty::parse(c, resolve)?);
                }
                PropValue::Array(items)
            }
            0x12 => PropValue::Struct(parse_ihash(c, |c, key| {
                let p = BaseProperty::parse(c, resolve)?;
                if p.name != key {
                    return Err(UiDatError::KeyIdMismatch { key, id: p.name });
                }
                Ok(p)
            })?),
            0x13 => PropValue::StringToken(c.u32()?),
            0x15 => PropValue::TriState(c.u8()?),
            t => return Err(UiDatError::UnknownPropertyType(t)),
        })
    }

    fn encode(&self, out: &mut Vec<u8>) {
        match self {
            PropValue::Bool(v) => put_bool8(out, *v),
            PropValue::Integer(v)
            | PropValue::Float(v)
            | PropValue::Color(v)
            | PropValue::Enum(v)
            | PropValue::DataFile(v)
            | PropValue::InstanceId(v)
            | PropValue::Bitfield32(v)
            | PropValue::StringToken(v) => out.extend_from_slice(&v.to_le_bytes()),
            PropValue::LongInteger(v) | PropValue::TimeStamp(v) | PropValue::Bitfield64(v) => {
                out.extend_from_slice(&v.to_le_bytes())
            }
            PropValue::Vector(v) => {
                for x in v {
                    out.extend_from_slice(&x.to_le_bytes());
                }
            }
            PropValue::String(s) => put_pstr_a(out, s),
            PropValue::StringInfo(si) => si.encode(out),
            PropValue::Waveform(w) => {
                for x in w {
                    out.extend_from_slice(&x.to_le_bytes());
                }
            }
            PropValue::Position { cell, frame } => {
                out.extend_from_slice(&cell.to_le_bytes());
                for x in frame {
                    out.extend_from_slice(&x.to_le_bytes());
                }
            }
            PropValue::Array(items) => {
                out.extend_from_slice(&(items.len() as u32).to_le_bytes());
                for it in items {
                    it.encode(out);
                }
            }
            PropValue::Struct(h) => put_ihash(out, h, |o, p| p.encode(o)),
            PropValue::TriState(b) => out.push(*b),
        }
    }
}

/// §3.5: one property — the name (travelling twice: hash key and first
/// field), and a value whose shape the master table chose. `value` is `None`
/// iff `name` is 0 (an empty slot).
#[derive(Debug, Clone, PartialEq)]
pub struct BaseProperty {
    pub name: u32,
    pub value: Option<PropValue>,
}

impl BaseProperty {
    pub(crate) fn parse(c: &mut Cur, resolve: &dyn Fn(u32) -> Option<u32>) -> Result<Self> {
        let name = c.u32()?;
        let value = if name == 0 {
            None
        } else {
            let ptype = resolve(name).ok_or(UiDatError::UnknownPropertyName(name))?;
            Some(PropValue::parse(c, ptype, resolve)?)
        };
        Ok(BaseProperty { name, value })
    }

    fn encode(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.name.to_le_bytes());
        if let Some(v) = &self.value {
            v.encode(out);
        }
    }
}

/// §3.6: one media descriptor. The type word is stored twice (list
/// dispatch, then the base class re-read); the parser requires the copies
/// equal, so the model holds it once.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MediaDesc {
    Movie {
        filename: Vec<u8>,
        stretch: bool,
    },
    Alpha {
        surface: u32,
    },
    Anim {
        duration_bits: u32,
        draw_mode: u32,
        frames: Vec<u32>,
    },
    Cursor {
        surface: u32,
        hot_x: i32,
        hot_y: i32,
    },
    Image {
        surface: u32,
        draw_mode: u32,
    },
    Jump {
        state: u32,
        ms: u32,
    },
    Message {
        a: u32,
        b: u32,
    },
    Pause {
        a: u32,
        b: u32,
    },
    Sound {
        did: u32,
        sound_type: u32,
    },
    State {
        a: u32,
        b: u32,
    },
    Fade {
        a: u32,
        b: u32,
        c: u32,
    },
}

impl MediaDesc {
    fn parse(c: &mut Cur) -> Result<Self> {
        let list_type = c.u32()?;
        if !(1..=0xB).contains(&list_type) {
            return Err(UiDatError::UnknownMediaType(list_type));
        }
        let base_type = c.u32()?;
        if base_type != list_type {
            return Err(UiDatError::MediaTypeMismatch {
                list: list_type,
                base: base_type,
            });
        }
        Ok(match list_type {
            1 => MediaDesc::Movie {
                filename: pstr_a(c)?,
                stretch: bool8(c)?,
            },
            2 => MediaDesc::Alpha { surface: c.u32()? },
            3 => {
                let duration_bits = c.u32()?;
                let draw_mode = c.u32()?;
                // §3.1.4: sarray counts are PLAIN u32.
                let n = c.u32()? as usize;
                let mut frames = Vec::with_capacity(n.min(1 << 16));
                for _ in 0..n {
                    frames.push(c.u32()?);
                }
                MediaDesc::Anim {
                    duration_bits,
                    draw_mode,
                    frames,
                }
            }
            4 => MediaDesc::Cursor {
                surface: c.u32()?,
                hot_x: c.u32()? as i32,
                hot_y: c.u32()? as i32,
            },
            5 => MediaDesc::Image {
                surface: c.u32()?,
                draw_mode: c.u32()?,
            },
            6 => MediaDesc::Jump {
                state: c.u32()?,
                ms: c.u32()?,
            },
            7 => MediaDesc::Message {
                a: c.u32()?,
                b: c.u32()?,
            },
            8 => MediaDesc::Pause {
                a: c.u32()?,
                b: c.u32()?,
            },
            9 => MediaDesc::Sound {
                did: c.u32()?,
                sound_type: c.u32()?,
            },
            10 => MediaDesc::State {
                a: c.u32()?,
                b: c.u32()?,
            },
            11 => MediaDesc::Fade {
                a: c.u32()?,
                b: c.u32()?,
                c: c.u32()?,
            },
            _ => unreachable!(),
        })
    }

    fn type_id(&self) -> u32 {
        match self {
            MediaDesc::Movie { .. } => 1,
            MediaDesc::Alpha { .. } => 2,
            MediaDesc::Anim { .. } => 3,
            MediaDesc::Cursor { .. } => 4,
            MediaDesc::Image { .. } => 5,
            MediaDesc::Jump { .. } => 6,
            MediaDesc::Message { .. } => 7,
            MediaDesc::Pause { .. } => 8,
            MediaDesc::Sound { .. } => 9,
            MediaDesc::State { .. } => 10,
            MediaDesc::Fade { .. } => 11,
        }
    }

    fn encode(&self, out: &mut Vec<u8>) {
        let t = self.type_id();
        out.extend_from_slice(&t.to_le_bytes());
        out.extend_from_slice(&t.to_le_bytes());
        match self {
            MediaDesc::Movie { filename, stretch } => {
                put_pstr_a(out, filename);
                put_bool8(out, *stretch);
            }
            MediaDesc::Alpha { surface } => out.extend_from_slice(&surface.to_le_bytes()),
            MediaDesc::Anim {
                duration_bits,
                draw_mode,
                frames,
            } => {
                out.extend_from_slice(&duration_bits.to_le_bytes());
                out.extend_from_slice(&draw_mode.to_le_bytes());
                out.extend_from_slice(&(frames.len() as u32).to_le_bytes());
                for f in frames {
                    out.extend_from_slice(&f.to_le_bytes());
                }
            }
            MediaDesc::Cursor {
                surface,
                hot_x,
                hot_y,
            } => {
                out.extend_from_slice(&surface.to_le_bytes());
                out.extend_from_slice(&hot_x.to_le_bytes());
                out.extend_from_slice(&hot_y.to_le_bytes());
            }
            MediaDesc::Image { surface, draw_mode } => {
                out.extend_from_slice(&surface.to_le_bytes());
                out.extend_from_slice(&draw_mode.to_le_bytes());
            }
            MediaDesc::Jump { state: a, ms: b }
            | MediaDesc::Message { a, b }
            | MediaDesc::Pause { a, b }
            | MediaDesc::Sound {
                did: a,
                sound_type: b,
            }
            | MediaDesc::State { a, b } => {
                out.extend_from_slice(&a.to_le_bytes());
                out.extend_from_slice(&b.to_le_bytes());
            }
            MediaDesc::Fade { a, b, c } => {
                out.extend_from_slice(&a.to_le_bytes());
                out.extend_from_slice(&b.to_le_bytes());
                out.extend_from_slice(&c.to_le_bytes());
            }
        }
    }
}

/// §3.3: one state (also an element's embedded base state). In the v1 shape
/// x/y/w/h/z never ride a state — they live in the element's gated block,
/// which writes into these same fields (ElementDesc IS-A StateDesc); `flags`
/// records which of them are present.
#[derive(Debug, Clone, PartialEq)]
pub struct StateDesc {
    pub state_id: u32,
    pub pass_to_children: bool,
    /// §3.3: presence mask — 0x01 pass-to-children, 0x02/04/08/10/20 x/y/w/h/z.
    pub flags: u32,
    pub properties: IHash<BaseProperty>,
    pub media: Vec<MediaDesc>,
}

impl StateDesc {
    fn parse(c: &mut Cur, resolve: &dyn Fn(u32) -> Option<u32>) -> Result<Self> {
        let state_id = c.u32()?;
        let pass_to_children = bool8(c)?;
        let flags = c.u32()?;
        let properties = parse_ihash(c, |c, key| {
            let p = BaseProperty::parse(c, resolve)?;
            if p.name != key {
                return Err(UiDatError::KeyIdMismatch { key, id: p.name });
            }
            Ok(p)
        })?;
        let n = cu32(c)? as usize;
        let mut media = Vec::with_capacity(n.min(1 << 16));
        for _ in 0..n {
            media.push(MediaDesc::parse(c)?);
        }
        Ok(StateDesc {
            state_id,
            pass_to_children,
            flags,
            properties,
            media,
        })
    }

    fn encode(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.state_id.to_le_bytes());
        put_bool8(out, self.pass_to_children);
        out.extend_from_slice(&self.flags.to_le_bytes());
        put_ihash(out, &self.properties, |o, p| p.encode(o));
        put_cu32(out, self.media.len() as u32);
        for m in &self.media {
            m.encode(out);
        }
    }
}

/// §3.4: one widget node. `x..z` are meaningful only where the base state's
/// flags say so (absent fields read 0); the wire skips them entirely.
#[derive(Debug, Clone, PartialEq)]
pub struct ElementDesc {
    /// The element's own base state (ElementDesc IS-A StateDesc, §3.4).
    pub base: StateDesc,
    pub read_order: u32,
    pub element_id: u32,
    /// Widget class id; 0 = base-reference (§3.4.1).
    pub etype: u32,
    pub base_element: u32,
    /// A UI_LAYOUT DID, or 0.
    pub base_layout: u32,
    pub default_state: u32,
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
    pub z_level: i32,
    pub edges: [u32; 4],
    /// key = state id (== each value's state_id, gated).
    pub states: IHash<StateDesc>,
    /// key = element id (== each value's element_id, gated); recursive.
    pub children: IHash<ElementDesc>,
}

impl ElementDesc {
    fn parse(c: &mut Cur, resolve: &dyn Fn(u32) -> Option<u32>) -> Result<Self> {
        let base = StateDesc::parse(c, resolve)?;
        let read_order = c.u32()?;
        let element_id = c.u32()?;
        let etype = c.u32()?;
        let base_element = c.u32()?;
        let base_layout = c.u32()?;
        let default_state = c.u32()?;
        // §3.4: the gated position block — driven by the BASE STATE's flags,
        // read six fields after that flags word rode the wire.
        let mut pos = [0i32; 5];
        for (i, bit) in [0x02u32, 0x04, 0x08, 0x10, 0x20].iter().enumerate() {
            if base.flags & bit != 0 {
                pos[i] = c.u32()? as i32;
            }
        }
        let edges = [c.u32()?, c.u32()?, c.u32()?, c.u32()?];
        let states = parse_ihash(c, |c, key| {
            let s = StateDesc::parse(c, resolve)?;
            if s.state_id != key {
                return Err(UiDatError::KeyIdMismatch {
                    key,
                    id: s.state_id,
                });
            }
            Ok(s)
        })?;
        let children = parse_ihash(c, |c, key| {
            let e = ElementDesc::parse(c, resolve)?;
            if e.element_id != key {
                return Err(UiDatError::KeyIdMismatch {
                    key,
                    id: e.element_id,
                });
            }
            Ok(e)
        })?;
        Ok(ElementDesc {
            base,
            read_order,
            element_id,
            etype,
            base_element,
            base_layout,
            default_state,
            x: pos[0],
            y: pos[1],
            width: pos[2],
            height: pos[3],
            z_level: pos[4],
            edges,
            states,
            children,
        })
    }

    fn encode(&self, out: &mut Vec<u8>) {
        self.base.encode(out);
        for w in [
            self.read_order,
            self.element_id,
            self.etype,
            self.base_element,
            self.base_layout,
            self.default_state,
        ] {
            out.extend_from_slice(&w.to_le_bytes());
        }
        for (bit, v) in [
            (0x02u32, self.x),
            (0x04, self.y),
            (0x08, self.width),
            (0x10, self.height),
            (0x20, self.z_level),
        ] {
            if self.base.flags & bit != 0 {
                out.extend_from_slice(&v.to_le_bytes());
            }
        }
        for e in self.edges {
            out.extend_from_slice(&e.to_le_bytes());
        }
        put_ihash(out, &self.states, |o, s| s.encode(o));
        put_ihash(out, &self.children, |o, e| e.encode(o));
    }
}

/// §3.2: one UI_LAYOUT record.
#[derive(Debug, Clone, PartialEq)]
pub struct LayoutDesc {
    pub did: u32,
    pub display_width: u32,
    pub display_height: u32,
    /// key = element id (gated equal).
    pub elements: IHash<ElementDesc>,
}

impl LayoutDesc {
    /// Parse a stored v1 record against the master table. The caller must
    /// have checked `ver_ >= 3` on the directory entry (§3.1.2); this parser
    /// implements only the v1 shape.
    pub fn parse(b: &[u8], mp: &MasterProperty) -> Result<Self> {
        let resolve = |name: u32| mp.type_of(name);
        let mut c = Cur { b, off: 0 };
        let did = c.u32()?;
        let display_width = c.u32()?;
        let display_height = c.u32()?;
        let elements = parse_ihash(&mut c, |c, key| {
            let e = ElementDesc::parse(c, &resolve)?;
            if e.element_id != key {
                return Err(UiDatError::KeyIdMismatch {
                    key,
                    id: e.element_id,
                });
            }
            Ok(e)
        })?;
        done(&c)?;
        Ok(LayoutDesc {
            did,
            display_width,
            display_height,
            elements,
        })
    }

    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(&self.did.to_le_bytes());
        out.extend_from_slice(&self.display_width.to_le_bytes());
        out.extend_from_slice(&self.display_height.to_le_bytes());
        put_ihash(&mut out, &self.elements, |o, e| e.encode(o));
        out
    }
}

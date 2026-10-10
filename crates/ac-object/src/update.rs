//! The quality update / remove messages — `specs/types/updates.md`.
//!
//! Once an object exists on the client the server never re-sends its whole quality
//! blob. It sends **one message per changed property**, and the family is a strict
//! cross-product: `{Private, Public} × {Update, Remove} × {the 11 StatTypes}`, 46
//! opcodes in all.
//!
//! Three things shape this decoder:
//!
//! 1. **They are top-level messages, not game events** (§1). The opcode is the
//!    leading `u32` of the reassembled blob; none of them arrives inside the
//!    `0xF7B0` wrapper that carries `PlayerDescription`.
//! 2. **Nothing is aligned or padded — except one message** (§3.2). The `u32`s sit
//!    at byte offsets 5, 9 and 13 and are read unaligned. The string pair is the
//!    single exception: it rounds the cursor up to 4 before the string (§3.4).
//! 3. **The public string update carries its two ids in the opposite order from the
//!    other 22 public messages** (§4.1) — `{seq, property, object}`, not
//!    `{seq, object, property}`. That is what retail servers sent; retail's own
//!    client read them in the family order anyway and therefore dropped every
//!    public string update. This decoder parses the **wire** order, because
//!    otherwise it decodes garbage; whether a parity client should then *behave*
//!    like retail and drop the update is `updates.md` §5's open question, and the
//!    apply path leaves the decision to the caller by simply applying it.
//!
//! `StatType` is **not on the wire**: the opcode is the discriminator. The stat type
//! matters anyway, because it is half of the `WTimeStamper` key (§3.5.2).

use ac_proto::wire::{PString, Reader};

use crate::enums::StatType;
use crate::qualities::{Attribute, SecondaryAttribute, Skill};
use crate::store::{Position, PropertyValue};
use crate::ObjectError;

/// The 46 opcodes (§3.1). Private is odd, public is even, throughout.
pub mod opcode {
    pub const PRIVATE_REMOVE_INT: u32 = 0x01D1;
    pub const REMOVE_INT: u32 = 0x01D2;
    pub const PRIVATE_REMOVE_BOOL: u32 = 0x01D3;
    pub const REMOVE_BOOL: u32 = 0x01D4;
    pub const PRIVATE_REMOVE_FLOAT: u32 = 0x01D5;
    pub const REMOVE_FLOAT: u32 = 0x01D6;
    pub const PRIVATE_REMOVE_STRING: u32 = 0x01D7;
    pub const REMOVE_STRING: u32 = 0x01D8;
    pub const PRIVATE_REMOVE_DATA_ID: u32 = 0x01D9;
    pub const REMOVE_DATA_ID: u32 = 0x01DA;
    pub const PRIVATE_REMOVE_INSTANCE_ID: u32 = 0x01DB;
    pub const REMOVE_INSTANCE_ID: u32 = 0x01DC;
    pub const PRIVATE_REMOVE_POSITION: u32 = 0x01DD;
    pub const REMOVE_POSITION: u32 = 0x01DE;
    /// Int64 removal was bolted on later, outside the `0x01Dx` block.
    pub const PRIVATE_REMOVE_INT64: u32 = 0x02B8;
    pub const REMOVE_INT64: u32 = 0x02B9;

    pub const PRIVATE_UPDATE_INT: u32 = 0x02CD;
    pub const UPDATE_INT: u32 = 0x02CE;
    pub const PRIVATE_UPDATE_INT64: u32 = 0x02CF;
    pub const UPDATE_INT64: u32 = 0x02D0;
    pub const PRIVATE_UPDATE_BOOL: u32 = 0x02D1;
    pub const UPDATE_BOOL: u32 = 0x02D2;
    pub const PRIVATE_UPDATE_FLOAT: u32 = 0x02D3;
    pub const UPDATE_FLOAT: u32 = 0x02D4;
    /// The string pair has no `CM_Qualities` dispatcher; both go through
    /// `UIQueueManager::HandleStringUpdateEvents` (§3.4).
    pub const PRIVATE_UPDATE_STRING: u32 = 0x02D5;
    pub const UPDATE_STRING: u32 = 0x02D6;
    pub const PRIVATE_UPDATE_DATA_ID: u32 = 0x02D7;
    pub const UPDATE_DATA_ID: u32 = 0x02D8;
    pub const PRIVATE_UPDATE_INSTANCE_ID: u32 = 0x02D9;
    pub const UPDATE_INSTANCE_ID: u32 = 0x02DA;
    pub const PRIVATE_UPDATE_POSITION: u32 = 0x02DB;
    pub const UPDATE_POSITION: u32 = 0x02DC;
    pub const PRIVATE_UPDATE_SKILL: u32 = 0x02DD;
    pub const UPDATE_SKILL: u32 = 0x02DE;
    pub const PRIVATE_UPDATE_SKILL_LEVEL: u32 = 0x02DF;
    pub const UPDATE_SKILL_LEVEL: u32 = 0x02E0;
    pub const PRIVATE_UPDATE_SKILL_AC: u32 = 0x02E1;
    pub const UPDATE_SKILL_AC: u32 = 0x02E2;
    pub const PRIVATE_UPDATE_ATTRIBUTE: u32 = 0x02E3;
    pub const UPDATE_ATTRIBUTE: u32 = 0x02E4;
    pub const PRIVATE_UPDATE_ATTRIBUTE_LEVEL: u32 = 0x02E5;
    pub const UPDATE_ATTRIBUTE_LEVEL: u32 = 0x02E6;
    pub const PRIVATE_UPDATE_ATTRIBUTE_2ND: u32 = 0x02E7;
    pub const UPDATE_ATTRIBUTE_2ND: u32 = 0x02E8;
    pub const PRIVATE_UPDATE_ATTRIBUTE_2ND_LEVEL: u32 = 0x02E9;
    pub const UPDATE_ATTRIBUTE_2ND_LEVEL: u32 = 0x02EA;
}

/// What a message carries after its ids.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ValueShape {
    /// A remove message: no value.
    None,
    Int,
    Int64,
    Bool,
    Float,
    /// 4-byte aligned, then a `PStringBase<char>` (§3.4).
    Str,
    DataId,
    InstanceId,
    Position,
    Skill,
    SkillLevel,
    SkillAc,
    Attribute,
    AttributeLevel,
    Attribute2nd,
    Attribute2ndLevel,
}

/// One row of §3.1's opcode table.
#[derive(Debug, Clone, Copy)]
pub struct OpcodeSpec {
    pub opcode: u32,
    /// The PDB name.
    pub name: &'static str,
    /// Public messages name their object; private ones mean the local player.
    pub public: bool,
    pub stat: StatType,
    pub shape: ValueShape,
    /// §3.1's fixed-size column; `None` for the two variable-length string forms.
    pub size: Option<usize>,
}

impl OpcodeSpec {
    pub fn is_remove(&self) -> bool {
        matches!(self.shape, ValueShape::None)
    }
}

use opcode as op;
use StatType as S;
use ValueShape as V;

/// §3.1 in full, in opcode order.
static TABLE: [OpcodeSpec; 46] = [
    spec(
        op::PRIVATE_REMOVE_INT,
        "PrivateRemoveIntEvent",
        false,
        S::Int,
        V::None,
        Some(9),
    ),
    spec(
        op::REMOVE_INT,
        "RemoveIntEvent",
        true,
        S::Int,
        V::None,
        Some(13),
    ),
    spec(
        op::PRIVATE_REMOVE_BOOL,
        "PrivateRemoveBoolEvent",
        false,
        S::Bool,
        V::None,
        Some(9),
    ),
    spec(
        op::REMOVE_BOOL,
        "RemoveBoolEvent",
        true,
        S::Bool,
        V::None,
        Some(13),
    ),
    spec(
        op::PRIVATE_REMOVE_FLOAT,
        "PrivateRemoveFloatEvent",
        false,
        S::Float,
        V::None,
        Some(9),
    ),
    spec(
        op::REMOVE_FLOAT,
        "RemoveFloatEvent",
        true,
        S::Float,
        V::None,
        Some(13),
    ),
    spec(
        op::PRIVATE_REMOVE_STRING,
        "PrivateRemoveStringEvent",
        false,
        S::String,
        V::None,
        Some(9),
    ),
    spec(
        op::REMOVE_STRING,
        "RemoveStringEvent",
        true,
        S::String,
        V::None,
        Some(13),
    ),
    spec(
        op::PRIVATE_REMOVE_DATA_ID,
        "PrivateRemoveDataIDEvent",
        false,
        S::DataId,
        V::None,
        Some(9),
    ),
    spec(
        op::REMOVE_DATA_ID,
        "RemoveDataIDEvent",
        true,
        S::DataId,
        V::None,
        Some(13),
    ),
    spec(
        op::PRIVATE_REMOVE_INSTANCE_ID,
        "PrivateRemoveInstanceIDEvent",
        false,
        S::InstanceId,
        V::None,
        Some(9),
    ),
    spec(
        op::REMOVE_INSTANCE_ID,
        "RemoveInstanceIDEvent",
        true,
        S::InstanceId,
        V::None,
        Some(13),
    ),
    spec(
        op::PRIVATE_REMOVE_POSITION,
        "PrivateRemovePositionEvent",
        false,
        S::Position,
        V::None,
        Some(9),
    ),
    spec(
        op::REMOVE_POSITION,
        "RemovePositionEvent",
        true,
        S::Position,
        V::None,
        Some(13),
    ),
    spec(
        op::PRIVATE_REMOVE_INT64,
        "PrivateRemoveInt64Event",
        false,
        S::Int64,
        V::None,
        Some(9),
    ),
    spec(
        op::REMOVE_INT64,
        "RemoveInt64Event",
        true,
        S::Int64,
        V::None,
        Some(13),
    ),
    spec(
        op::PRIVATE_UPDATE_INT,
        "PrivateUpdateInt",
        false,
        S::Int,
        V::Int,
        Some(13),
    ),
    spec(op::UPDATE_INT, "UpdateInt", true, S::Int, V::Int, Some(17)),
    spec(
        op::PRIVATE_UPDATE_INT64,
        "PrivateUpdateInt64",
        false,
        S::Int64,
        V::Int64,
        Some(17),
    ),
    spec(
        op::UPDATE_INT64,
        "UpdateInt64",
        true,
        S::Int64,
        V::Int64,
        Some(21),
    ),
    spec(
        op::PRIVATE_UPDATE_BOOL,
        "PrivateUpdateBool",
        false,
        S::Bool,
        V::Bool,
        Some(13),
    ),
    spec(
        op::UPDATE_BOOL,
        "UpdateBool",
        true,
        S::Bool,
        V::Bool,
        Some(17),
    ),
    spec(
        op::PRIVATE_UPDATE_FLOAT,
        "PrivateUpdateFloat",
        false,
        S::Float,
        V::Float,
        Some(17),
    ),
    spec(
        op::UPDATE_FLOAT,
        "UpdateFloat",
        true,
        S::Float,
        V::Float,
        Some(21),
    ),
    spec(
        op::PRIVATE_UPDATE_STRING,
        "PrivateUpdateString",
        false,
        S::String,
        V::Str,
        None,
    ),
    spec(
        op::UPDATE_STRING,
        "UpdateString",
        true,
        S::String,
        V::Str,
        None,
    ),
    spec(
        op::PRIVATE_UPDATE_DATA_ID,
        "PrivateUpdateDataID",
        false,
        S::DataId,
        V::DataId,
        Some(13),
    ),
    spec(
        op::UPDATE_DATA_ID,
        "UpdateDataID",
        true,
        S::DataId,
        V::DataId,
        Some(17),
    ),
    spec(
        op::PRIVATE_UPDATE_INSTANCE_ID,
        "PrivateUpdateInstanceID",
        false,
        S::InstanceId,
        V::InstanceId,
        Some(13),
    ),
    spec(
        op::UPDATE_INSTANCE_ID,
        "UpdateInstanceID",
        true,
        S::InstanceId,
        V::InstanceId,
        Some(17),
    ),
    spec(
        op::PRIVATE_UPDATE_POSITION,
        "PrivateUpdatePosition",
        false,
        S::Position,
        V::Position,
        Some(41),
    ),
    spec(
        op::UPDATE_POSITION,
        "UpdatePosition",
        true,
        S::Position,
        V::Position,
        Some(45),
    ),
    spec(
        op::PRIVATE_UPDATE_SKILL,
        "PrivateUpdateSkill",
        false,
        S::Skill,
        V::Skill,
        Some(37),
    ),
    spec(
        op::UPDATE_SKILL,
        "UpdateSkill",
        true,
        S::Skill,
        V::Skill,
        Some(41),
    ),
    spec(
        op::PRIVATE_UPDATE_SKILL_LEVEL,
        "PrivateUpdateSkillLevel",
        false,
        S::Skill,
        V::SkillLevel,
        Some(13),
    ),
    spec(
        op::UPDATE_SKILL_LEVEL,
        "UpdateSkillLevel",
        true,
        S::Skill,
        V::SkillLevel,
        Some(17),
    ),
    spec(
        op::PRIVATE_UPDATE_SKILL_AC,
        "PrivateUpdateSkillAC",
        false,
        S::Skill,
        V::SkillAc,
        Some(13),
    ),
    spec(
        op::UPDATE_SKILL_AC,
        "UpdateSkillAC",
        true,
        S::Skill,
        V::SkillAc,
        Some(17),
    ),
    spec(
        op::PRIVATE_UPDATE_ATTRIBUTE,
        "PrivateUpdateAttribute",
        false,
        S::Attribute,
        V::Attribute,
        Some(21),
    ),
    spec(
        op::UPDATE_ATTRIBUTE,
        "UpdateAttribute",
        true,
        S::Attribute,
        V::Attribute,
        Some(25),
    ),
    spec(
        op::PRIVATE_UPDATE_ATTRIBUTE_LEVEL,
        "PrivateUpdateAttributeLevel",
        false,
        S::Attribute,
        V::AttributeLevel,
        Some(13),
    ),
    spec(
        op::UPDATE_ATTRIBUTE_LEVEL,
        "UpdateAttributeLevel",
        true,
        S::Attribute,
        V::AttributeLevel,
        Some(17),
    ),
    spec(
        op::PRIVATE_UPDATE_ATTRIBUTE_2ND,
        "PrivateUpdateAttribute2nd",
        false,
        S::Attribute2nd,
        V::Attribute2nd,
        Some(25),
    ),
    spec(
        op::UPDATE_ATTRIBUTE_2ND,
        "UpdateAttribute2nd",
        true,
        S::Attribute2nd,
        V::Attribute2nd,
        Some(29),
    ),
    spec(
        op::PRIVATE_UPDATE_ATTRIBUTE_2ND_LEVEL,
        "PrivateUpdateAttribute2ndLevel",
        false,
        S::Attribute2nd,
        V::Attribute2ndLevel,
        Some(13),
    ),
    spec(
        op::UPDATE_ATTRIBUTE_2ND_LEVEL,
        "UpdateAttribute2ndLevel",
        true,
        S::Attribute2nd,
        V::Attribute2ndLevel,
        Some(17),
    ),
];

const fn spec(
    opcode: u32,
    name: &'static str,
    public: bool,
    stat: StatType,
    shape: ValueShape,
    size: Option<usize>,
) -> OpcodeSpec {
    OpcodeSpec {
        opcode,
        name,
        public,
        stat,
        shape,
        size,
    }
}

/// §3.1's opcode table.
pub fn opcode_table() -> &'static [OpcodeSpec; 46] {
    &TABLE
}

/// The row for one opcode, if it is in the family.
pub fn opcode_spec(opcode: u32) -> Option<&'static OpcodeSpec> {
    TABLE.iter().find(|s| s.opcode == opcode)
}

/// A value carried by an update message. The eight typed-table values are the same
/// [`PropertyValue`]s the static store holds; the sub-object forms are extra.
#[derive(Debug, Clone, PartialEq)]
pub enum QualityValue {
    Int(i32),
    Int64(i64),
    Bool(i32),
    Float(f64),
    String(PString),
    DataId(u32),
    InstanceId(u32),
    Position(Position),
    Skill(Skill),
    SkillLevel(i32),
    /// `SKILL_ADVANCEMENT_CLASS`, **0–3**: `Undef` is on the wire here even though no
    /// `PlayerDescription` shows it (§4.6).
    SkillAc(u32),
    Attribute(Attribute),
    AttributeLevel(u32),
    Attribute2nd(SecondaryAttribute),
    Attribute2ndLevel(u32),
}

impl QualityValue {
    /// The eight typed-table values, as the store holds them.
    pub fn as_property(&self) -> Option<PropertyValue> {
        Some(match self {
            QualityValue::Int(v) => PropertyValue::Int(*v),
            QualityValue::Int64(v) => PropertyValue::Int64(*v),
            QualityValue::Bool(v) => PropertyValue::Bool(*v),
            QualityValue::Float(v) => PropertyValue::Float(*v),
            QualityValue::String(v) => PropertyValue::String(v.clone()),
            QualityValue::DataId(v) => PropertyValue::DataId(*v),
            QualityValue::InstanceId(v) => PropertyValue::InstanceId(*v),
            QualityValue::Position(v) => PropertyValue::Position(*v),
            _ => return None,
        })
    }
}

/// Update or remove.
#[derive(Debug, Clone, PartialEq)]
pub enum UpdateAction {
    /// Delete the property from the table the opcode names. The stat type is *only*
    /// in the opcode (§4.8) — deleting the same id from the wrong table is a silent,
    /// invisible bug.
    Remove,
    Update(QualityValue),
}

/// One decoded quality update / remove message.
#[derive(Debug, Clone, PartialEq)]
pub struct QualityUpdate {
    pub opcode: u32,
    /// The per-(object, key) ordering stamp (§3.5.2). It is **not** a message
    /// counter: the corpus contains the full 0–255 range on essentially every opcode.
    pub sequence: u8,
    /// `None` for a private message — the client substitutes the local player id.
    pub object: Option<u32>,
    pub property: u32,
    pub value: UpdateAction,
}

impl QualityUpdate {
    pub fn is_quality_opcode(opcode: u32) -> bool {
        opcode_spec(opcode).is_some()
    }

    /// The message's `StatType` — from the opcode, since it is not on the wire.
    pub fn stat_type(&self) -> StatType {
        opcode_spec(self.opcode)
            .expect("a decoded message has a table row")
            .stat
    }

    /// The `WTimeStamper` key, `(StatType << 16) | property_id` (§3.5.2). Note that
    /// `SkillLevel` and `SkillAC` share `Skill`'s tag, and the two `*Level` forms
    /// share their parent's — so a `PrivateUpdateSkill` and a
    /// `PrivateUpdateSkillLevel` for the same skill id share **one** counter.
    pub fn stamp_key(&self) -> u32 {
        self.stat_type().stamp_key(self.property)
    }

    /// Decode one whole reassembled message. The cursor must land on the last byte.
    pub fn decode(buf: &[u8]) -> Result<QualityUpdate, ObjectError> {
        let mut r = Reader::new(buf);
        let opcode = r.u32()?;
        let s = opcode_spec(opcode).ok_or(ObjectError::UnknownOpcode { opcode })?;
        let sequence = r.u8()?;

        // §3.4: the string pair reverses the public form's two ids and aligns.
        let (object, property) = if matches!(s.shape, ValueShape::Str) {
            let property = r.u32()?;
            let object = if s.public { Some(r.u32()?) } else { None };
            r.align4()?;
            (object, property)
        } else {
            let object = if s.public { Some(r.u32()?) } else { None };
            (object, r.u32()?)
        };

        let value = match s.shape {
            ValueShape::None => UpdateAction::Remove,
            shape => UpdateAction::Update(read_value(&mut r, shape)?),
        };
        r.finish()?;
        Ok(QualityUpdate {
            opcode,
            sequence,
            object,
            property,
            value,
        })
    }
}

fn read_value(r: &mut Reader<'_>, shape: ValueShape) -> Result<QualityValue, ObjectError> {
    Ok(match shape {
        ValueShape::None => unreachable!("removes carry no value"),
        ValueShape::Int => QualityValue::Int(r.i32()?),
        ValueShape::Int64 => QualityValue::Int64(r.i64()?),
        ValueShape::Bool => QualityValue::Bool(r.i32()?),
        ValueShape::Float => QualityValue::Float(r.f64()?),
        ValueShape::Str => QualityValue::String(r.pstring()?),
        ValueShape::DataId => QualityValue::DataId(r.u32()?),
        ValueShape::InstanceId => QualityValue::InstanceId(r.u32()?),
        ValueShape::Position => QualityValue::Position(Position::read(r)?),
        ValueShape::Skill => QualityValue::Skill(Skill::read(r)?),
        ValueShape::SkillLevel => QualityValue::SkillLevel(r.i32()?),
        ValueShape::SkillAc => QualityValue::SkillAc(r.u32()?),
        ValueShape::Attribute => QualityValue::Attribute(Attribute::read(r)?),
        ValueShape::AttributeLevel => QualityValue::AttributeLevel(r.u32()?),
        ValueShape::Attribute2nd => QualityValue::Attribute2nd(SecondaryAttribute::read(r)?),
        ValueShape::Attribute2ndLevel => QualityValue::Attribute2ndLevel(r.u32()?),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use ac_proto::wire::Writer;
    use ac_types::LandcellId;

    /// The table is the strict cross-product §1 describes: 46 rows, private odd and
    /// public even throughout, and every `StatType` that has messages present.
    #[test]
    fn the_opcode_table_is_the_cross_product() {
        assert_eq!(TABLE.len(), 46);
        let mut opcodes: Vec<u32> = TABLE.iter().map(|s| s.opcode).collect();
        opcodes.sort_unstable();
        opcodes.dedup();
        assert_eq!(opcodes.len(), 46, "duplicate opcode in the table");
        for s in &TABLE {
            assert_eq!(s.name.starts_with("Private"), !s.public, "{}", s.name);
            // "Private is odd, public is even" holds inside the two blocks. The
            // bolted-on Int64 remove pair sits outside them and is the other way
            // round: 0x02B8 is *private*. The table is authority, not the prose.
            let in_a_block =
                (0x01D1..=0x01DE).contains(&s.opcode) || (0x02CD..=0x02EA).contains(&s.opcode);
            if in_a_block {
                assert_eq!(s.public, s.opcode % 2 == 0, "{} parity", s.name);
            } else {
                assert!(
                    matches!(s.opcode, 0x02B8 | 0x02B9),
                    "{} is outside both blocks",
                    s.name
                );
                assert_eq!(s.public, s.opcode % 2 == 1, "{} parity", s.name);
            }
        }
        assert_eq!(TABLE.iter().filter(|s| s.is_remove()).count(), 16);
        // The eleven StatTypes the family covers (`enums.md` §2).
        let mut stats: Vec<u32> = TABLE.iter().map(|s| s.stat.to_u32()).collect();
        stats.sort_unstable();
        stats.dedup();
        assert_eq!(stats, vec![1, 2, 3, 4, 5, 6, 7, 8, 9, 13, 14]);
    }

    /// §3.2's size formula: `4 + 1 + 4*(1 + public) + sizeof(value)`, with nothing
    /// aligned or padded. Every fixed-size row must satisfy it.
    #[test]
    fn every_fixed_size_matches_the_shape_formula() {
        for s in &TABLE {
            let Some(size) = s.size else {
                assert_eq!(s.shape, ValueShape::Str, "{} has no size", s.name);
                continue;
            };
            let value = match s.shape {
                ValueShape::None => 0,
                ValueShape::Int | ValueShape::Bool | ValueShape::SkillLevel => 4,
                ValueShape::DataId
                | ValueShape::InstanceId
                | ValueShape::SkillAc
                | ValueShape::AttributeLevel
                | ValueShape::Attribute2ndLevel => 4,
                ValueShape::Int64 | ValueShape::Float => 8,
                ValueShape::Attribute => 12,
                ValueShape::Attribute2nd => 16,
                ValueShape::Skill => 28,
                ValueShape::Position => 32,
                ValueShape::Str => unreachable!(),
            };
            let want = 4 + 1 + 4 * (1 + usize::from(s.public)) + value;
            assert_eq!(size, want, "{} size", s.name);
        }
    }

    fn private_int(seq: u8, property: u32, value: i32) -> Vec<u8> {
        let mut w = Writer::new();
        w.u32(op::PRIVATE_UPDATE_INT);
        w.u8(seq);
        w.u32(property);
        w.i32(value);
        w.into_inner()
    }

    /// A `PrivateUpdateInt` is exactly 13 bytes with its value at offset 9 — the
    /// concrete case §3.2 spells out.
    #[test]
    fn private_update_int_is_unaligned_and_13_bytes() {
        let buf = private_int(7, 25, 275);
        assert_eq!(buf.len(), 13);
        assert_eq!(&buf[9..], &275i32.to_le_bytes());
        let m = QualityUpdate::decode(&buf).unwrap();
        assert_eq!(m.sequence, 7);
        assert_eq!(m.object, None);
        assert_eq!(m.property, 25);
        assert_eq!(m.value, UpdateAction::Update(QualityValue::Int(275)));
        assert_eq!(m.stat_type(), StatType::Int);
        assert_eq!(m.stamp_key(), 0x0001_0019);
    }

    /// One byte over or under is a decode failure, never a partial parse.
    #[test]
    fn exact_consumption_is_required() {
        let buf = private_int(1, 25, 1);
        assert!(QualityUpdate::decode(&buf[..buf.len() - 1]).is_err());
        let mut long = buf.clone();
        long.push(0);
        assert!(matches!(
            QualityUpdate::decode(&long),
            Err(ObjectError::Codec(
                ac_proto::wire::CodecError::TrailingBytes { n: 1 }
            ))
        ));
    }

    #[test]
    fn an_opcode_outside_the_family_is_refused() {
        let mut w = Writer::new();
        w.u32(0xF7B0);
        w.u8(0);
        w.u32(1);
        let buf = w.into_inner();
        assert!(matches!(
            QualityUpdate::decode(&buf),
            Err(ObjectError::UnknownOpcode { opcode: 0xF7B0 })
        ));
    }

    /// The public form names its object first — for every opcode but the string one.
    #[test]
    fn public_messages_carry_object_then_property() {
        let mut w = Writer::new();
        w.u32(op::UPDATE_INSTANCE_ID);
        w.u8(200);
        w.u32(0x8000_1234);
        w.u32(11);
        w.u32(0x8000_9999);
        let buf = w.into_inner();
        assert_eq!(buf.len(), 17);
        let m = QualityUpdate::decode(&buf).unwrap();
        assert_eq!(m.object, Some(0x8000_1234));
        assert_eq!(m.property, 11);
        assert_eq!(
            m.value,
            UpdateAction::Update(QualityValue::InstanceId(0x8000_9999))
        );
    }

    /// §3.4/§4.1: `0x02D6` is `{seq, property, object}` — the reverse — and both
    /// string forms align the cursor to 4 before the string (9→12 private, 13→16
    /// public).
    #[test]
    fn the_string_pair_reverses_its_ids_and_aligns() {
        let mut w = Writer::new();
        w.u32(op::UPDATE_STRING);
        w.u8(3);
        w.u32(1); // property id first
        w.u32(0xB000_0042); // then the object guid
        w.bytes(&[0, 0, 0]); // the align pad, 13 -> 16
        w.pstring(&PString::new("Validus"));
        let buf = w.into_inner();
        assert_eq!(buf.len() % 4, 0);
        let m = QualityUpdate::decode(&buf).unwrap();
        assert_eq!(m.property, 1);
        assert_eq!(m.object, Some(0xB000_0042));
        assert_eq!(
            m.value,
            UpdateAction::Update(QualityValue::String(PString::new("Validus")))
        );

        let mut w = Writer::new();
        w.u32(op::PRIVATE_UPDATE_STRING);
        w.u8(3);
        w.u32(1);
        w.bytes(&[0, 0, 0]); // 9 -> 12
        w.pstring(&PString::new("Name"));
        let buf = w.into_inner();
        let m = QualityUpdate::decode(&buf).unwrap();
        assert_eq!(m.object, None);
        assert_eq!(m.property, 1);
    }

    /// Every remove opcode: 9 bytes private, 13 public, no value, and the table it
    /// deletes from comes only from the opcode.
    #[test]
    fn every_remove_opcode_decodes() {
        for s in TABLE.iter().filter(|s| s.is_remove()) {
            let mut w = Writer::new();
            w.u32(s.opcode);
            w.u8(9);
            if s.public {
                w.u32(0x8000_0001);
            }
            w.u32(52);
            let buf = w.into_inner();
            assert_eq!(Some(buf.len()), s.size, "{}", s.name);
            let m = QualityUpdate::decode(&buf).unwrap();
            assert_eq!(m.value, UpdateAction::Remove, "{}", s.name);
            assert_eq!(m.property, 52);
            assert_eq!(m.object.is_some(), s.public);
            assert_eq!(m.stat_type(), s.stat);
        }
    }

    /// Every update opcode round-trips at exactly its §3.1 size.
    #[test]
    fn every_update_opcode_decodes_at_its_stated_size() {
        for s in TABLE.iter().filter(|s| !s.is_remove()) {
            let mut w = Writer::new();
            w.u32(s.opcode);
            w.u8(1);
            if matches!(s.shape, ValueShape::Str) {
                w.u32(1);
                if s.public {
                    w.u32(0x8000_0001);
                }
                w.align4();
                w.pstring(&PString::new("x"));
            } else {
                if s.public {
                    w.u32(0x8000_0001);
                }
                w.u32(4);
                write_sample_value(&mut w, s.shape);
            }
            let buf = w.into_inner();
            if let Some(size) = s.size {
                assert_eq!(buf.len(), size, "{}", s.name);
            }
            let m = QualityUpdate::decode(&buf).unwrap();
            assert!(matches!(m.value, UpdateAction::Update(_)), "{}", s.name);
        }
    }

    fn write_sample_value(w: &mut Writer, shape: ValueShape) {
        match shape {
            ValueShape::Int | ValueShape::Bool | ValueShape::SkillLevel => w.i32(1),
            ValueShape::DataId
            | ValueShape::InstanceId
            | ValueShape::AttributeLevel
            | ValueShape::Attribute2ndLevel => w.u32(1),
            ValueShape::SkillAc => w.u32(3),
            ValueShape::Int64 => w.i64(1),
            ValueShape::Float => w.f64(1.0),
            ValueShape::Position => {
                let p = Position {
                    objcell: LandcellId(0x00A9_0107),
                    origin: [1.0, 2.0, 3.0],
                    quat: [1.0, 0.0, 0.0, 0.0],
                };
                p.write(w);
            }
            ValueShape::Skill => {
                w.u32((1 << 16) | 208);
                w.u32(2);
                w.u32(0);
                w.u32(0);
                w.i32(0);
                w.f64(0.0);
            }
            ValueShape::Attribute => {
                w.u32(100);
                w.u32(10);
                w.u32(0);
            }
            ValueShape::Attribute2nd => {
                w.u32(100);
                w.u32(10);
                w.u32(0);
                w.u32(55);
            }
            ValueShape::Str | ValueShape::None => unreachable!(),
        }
    }
}

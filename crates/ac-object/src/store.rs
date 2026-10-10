//! The typed property store — `specs/types/qualities.md` §1 and §3.4.
//!
//! > A game object's mutable state is a **bag of typed, id-keyed properties**. There
//! > is no struct: a quality is `(u32 property_id) -> value`, and the value's type is
//! > decided by *which of eight tables* the id lives in.
//!
//! So this is eight maps, not one map of a tagged union: the same numeric id means
//! different things in different tables (`5` is `EncumbranceVal` as an Int and
//! `Template` as a String), and the update messages address a table by *opcode*, so
//! the table has to be part of the address, never inferred from the value.
//!
//! `Bool` is stored as `i32` on purpose: the wire table is
//! `PackableHashTable<u32,int>` — a bool property is four bytes (§4.5) — and the
//! only place the spec constrains the value to `{0, 1}` is the update family's
//! observed traffic (`updates.md` §6). Narrowing to Rust's `bool` at decode time
//! would invent a validation the client does not do.

use std::collections::BTreeMap;

use ac_proto::wire::PString;

use crate::enums::PropertyKind;

/// The 32-byte wire `Position` (`qualities.md` §3.2) — the same block the movement
/// messages carry, re-used rather than re-specified.
pub use ac_proto::outbound::Position;

/// One property value, tagged with the table it came from.
#[derive(Debug, Clone, PartialEq)]
pub enum PropertyValue {
    Int(i32),
    Int64(i64),
    /// Four bytes on the wire; see the module note.
    Bool(i32),
    Float(f64),
    String(PString),
    DataId(u32),
    InstanceId(u32),
    Position(Position),
}

impl PropertyValue {
    pub fn kind(&self) -> PropertyKind {
        match self {
            PropertyValue::Int(_) => PropertyKind::Int,
            PropertyValue::Int64(_) => PropertyKind::Int64,
            PropertyValue::Bool(_) => PropertyKind::Bool,
            PropertyValue::Float(_) => PropertyKind::Float,
            PropertyValue::String(_) => PropertyKind::String,
            PropertyValue::DataId(_) => PropertyKind::DataId,
            PropertyValue::InstanceId(_) => PropertyKind::InstanceId,
            PropertyValue::Position(_) => PropertyKind::Position,
        }
    }
}

/// `CBaseQualities`' eight typed tables.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PropertyStore {
    pub ints: BTreeMap<u32, i32>,
    pub int64s: BTreeMap<u32, i64>,
    pub bools: BTreeMap<u32, i32>,
    pub floats: BTreeMap<u32, f64>,
    pub strings: BTreeMap<u32, PString>,
    pub data_ids: BTreeMap<u32, u32>,
    pub instance_ids: BTreeMap<u32, u32>,
    pub positions: BTreeMap<u32, Position>,
}

impl PropertyStore {
    pub fn new() -> PropertyStore {
        PropertyStore::default()
    }

    /// Total entries across all eight tables.
    pub fn len(&self) -> usize {
        self.ints.len()
            + self.int64s.len()
            + self.bools.len()
            + self.floats.len()
            + self.strings.len()
            + self.data_ids.len()
            + self.instance_ids.len()
            + self.positions.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// `CBaseQualities::Set*` — insert or overwrite, returning what was there.
    pub fn set(&mut self, id: u32, v: PropertyValue) -> Option<PropertyValue> {
        match v {
            PropertyValue::Int(v) => self.ints.insert(id, v).map(PropertyValue::Int),
            PropertyValue::Int64(v) => self.int64s.insert(id, v).map(PropertyValue::Int64),
            PropertyValue::Bool(v) => self.bools.insert(id, v).map(PropertyValue::Bool),
            PropertyValue::Float(v) => self.floats.insert(id, v).map(PropertyValue::Float),
            PropertyValue::String(v) => self.strings.insert(id, v).map(PropertyValue::String),
            PropertyValue::DataId(v) => self.data_ids.insert(id, v).map(PropertyValue::DataId),
            PropertyValue::InstanceId(v) => self
                .instance_ids
                .insert(id, v)
                .map(PropertyValue::InstanceId),
            PropertyValue::Position(v) => self.positions.insert(id, v).map(PropertyValue::Position),
        }
    }

    /// `CBaseQualities::Inq*` — the value in table `kind` under `id`.
    pub fn get(&self, kind: PropertyKind, id: u32) -> Option<PropertyValue> {
        match kind {
            PropertyKind::Int => self.ints.get(&id).copied().map(PropertyValue::Int),
            PropertyKind::Int64 => self.int64s.get(&id).copied().map(PropertyValue::Int64),
            PropertyKind::Bool => self.bools.get(&id).copied().map(PropertyValue::Bool),
            PropertyKind::Float => self.floats.get(&id).copied().map(PropertyValue::Float),
            PropertyKind::String => self.strings.get(&id).cloned().map(PropertyValue::String),
            PropertyKind::DataId => self.data_ids.get(&id).copied().map(PropertyValue::DataId),
            PropertyKind::InstanceId => self
                .instance_ids
                .get(&id)
                .copied()
                .map(PropertyValue::InstanceId),
            PropertyKind::Position => self
                .positions
                .get(&id)
                .copied()
                .map(PropertyValue::Position),
        }
    }

    /// The property ids present in table `kind`, in id order.
    pub fn keys(&self, kind: PropertyKind) -> Vec<u32> {
        match kind {
            PropertyKind::Int => self.ints.keys().copied().collect(),
            PropertyKind::Int64 => self.int64s.keys().copied().collect(),
            PropertyKind::Bool => self.bools.keys().copied().collect(),
            PropertyKind::Float => self.floats.keys().copied().collect(),
            PropertyKind::String => self.strings.keys().copied().collect(),
            PropertyKind::DataId => self.data_ids.keys().copied().collect(),
            PropertyKind::InstanceId => self.instance_ids.keys().copied().collect(),
            PropertyKind::Position => self.positions.keys().copied().collect(),
        }
    }

    /// `CBaseQualities::Remove*` — delete from exactly the named table. A remove
    /// message names its table only through its opcode (`updates.md` §4.8), so
    /// deleting from the wrong one is a silent, invisible bug; the caller passes the
    /// kind explicitly for that reason.
    pub fn remove(&mut self, kind: PropertyKind, id: u32) -> Option<PropertyValue> {
        match kind {
            PropertyKind::Int => self.ints.remove(&id).map(PropertyValue::Int),
            PropertyKind::Int64 => self.int64s.remove(&id).map(PropertyValue::Int64),
            PropertyKind::Bool => self.bools.remove(&id).map(PropertyValue::Bool),
            PropertyKind::Float => self.floats.remove(&id).map(PropertyValue::Float),
            PropertyKind::String => self.strings.remove(&id).map(PropertyValue::String),
            PropertyKind::DataId => self.data_ids.remove(&id).map(PropertyValue::DataId),
            PropertyKind::InstanceId => {
                self.instance_ids.remove(&id).map(PropertyValue::InstanceId)
            }
            PropertyKind::Position => self.positions.remove(&id).map(PropertyValue::Position),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ac_types::LandcellId;

    fn pos() -> Position {
        Position {
            objcell: LandcellId(0x00A9_0107),
            origin: [12.0, 34.0, 56.0],
            quat: [1.0, 0.0, 0.0, 0.0],
        }
    }

    /// The same id in two tables is two different properties — the whole reason the
    /// store is eight maps.
    #[test]
    fn tables_are_independent_namespaces() {
        let mut s = PropertyStore::new();
        s.set(5, PropertyValue::Int(1200));
        s.set(5, PropertyValue::String(PString::new("Olthoi")));
        assert_eq!(s.get(PropertyKind::Int, 5), Some(PropertyValue::Int(1200)));
        assert_eq!(
            s.get(PropertyKind::String, 5),
            Some(PropertyValue::String(PString::new("Olthoi")))
        );
        // Removing one leaves the other alone.
        s.remove(PropertyKind::Int, 5);
        assert_eq!(s.get(PropertyKind::Int, 5), None);
        assert!(s.get(PropertyKind::String, 5).is_some());
    }

    #[test]
    fn set_get_remove_round_trip_every_kind() {
        let values = [
            PropertyValue::Int(-7),
            PropertyValue::Int64(i64::MIN),
            PropertyValue::Bool(1),
            PropertyValue::Float(0.5),
            PropertyValue::String(PString::new("Validus")),
            PropertyValue::DataId(0x0900_0123),
            PropertyValue::InstanceId(0x8000_0001),
            PropertyValue::Position(pos()),
        ];
        assert_eq!(values.len(), PropertyKind::WIRE_ORDER.len());
        let mut s = PropertyStore::new();
        for v in &values {
            assert_eq!(s.set(42, v.clone()), None, "{v:?} was not new");
            assert_eq!(s.get(v.kind(), 42), Some(v.clone()));
        }
        assert_eq!(s.len(), 8);
        for v in &values {
            assert_eq!(s.remove(v.kind(), 42), Some(v.clone()));
            assert_eq!(s.get(v.kind(), 42), None);
        }
        assert!(s.is_empty());
    }

    #[test]
    fn set_returns_the_previous_value() {
        let mut s = PropertyStore::new();
        assert_eq!(s.set(25, PropertyValue::Int(1)), None);
        assert_eq!(
            s.set(25, PropertyValue::Int(2)),
            Some(PropertyValue::Int(1))
        );
        assert_eq!(s.get(PropertyKind::Int, 25), Some(PropertyValue::Int(2)));
    }

    /// A `Bool` property is four bytes and the store keeps the word, not a `bool`.
    #[test]
    fn bool_properties_keep_their_word() {
        let mut s = PropertyStore::new();
        s.set(44, PropertyValue::Bool(0));
        assert_eq!(s.get(PropertyKind::Bool, 44), Some(PropertyValue::Bool(0)));
        s.set(44, PropertyValue::Bool(1));
        assert_eq!(s.get(PropertyKind::Bool, 44), Some(PropertyValue::Bool(1)));
    }
}

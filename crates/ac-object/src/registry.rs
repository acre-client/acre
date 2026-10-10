//! Applying a quality update to an object — `specs/types/updates.md` §3.5.
//!
//! Three steps, in this order, and the order is the point:
//!
//! 1. **Object resolution** (§3.5.1). A private message has no object id; the client
//!    substitutes the local player. The applier then looks the id up, and **if the
//!    object does not exist the message is discarded silently** — no queue, no
//!    retry, no error. A client that receives a property update for an object it has
//!    not created must do the same.
//! 2. **The sequence stamp** (§3.5.2). Every object owns a `WTimeStamper`: a table
//!    of `(StatType << 16) | property_id -> u8`, compared in wrapping "serial
//!    number" arithmetic. A stale update changes nothing.
//! 3. **The store write** (§3.5.3).
//!
//! What the *level* and *advancement-class* variants write is deliberately not
//! guessed. The spec names the setters (`SetSkillLevel`, `SetAttributeLevel`,
//! `SetAttribute2ndLevel`, `SetSkillAC`) but not which field of the 28-byte `Skill`
//! or the 12/16-byte attribute struct each one lands in — and the wire ids make it
//! genuinely ambiguous: vital ids 1..=6 name six *properties* (`MaxHealth`,
//! `Health`, …) while the `AttributeCache` has only three vital slots. So those four
//! forms are recorded in their own id-keyed maps, exactly as sent. Resolving them
//! into the structs is M9/M12 work, once a subsystem actually reads them; the
//! decode, the ordering and the store are settled either way.

use std::collections::HashMap;

use crate::appraisal::AppraisalProfile;
use crate::qualities::AcQualities;
use crate::update::{QualityUpdate, QualityValue, UpdateAction};
use crate::PropertyKind;

/// What [`ObjectRegistry::apply`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApplyOutcome {
    Applied,
    /// §3.5.1 — an id the client has never seen, or 0. Silently discarded.
    DroppedUnknownObject,
    /// §3.5.2 — the stamper rejected it as stale or out of order.
    DroppedStaleSequence,
}

/// `WTimeStamper` (§3.5.2).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TimeStamper {
    stamps: HashMap<u32, u8>,
}

impl TimeStamper {
    pub fn new() -> TimeStamper {
        TimeStamper::default()
    }

    /// `WTimeStamper::UpdateTS`: accept and store, or reject.
    ///
    /// A key that is not present is inserted and accepted. Otherwise the byte is
    /// treated as a **wrapping counter with a half-space window**: with
    /// `d = |seq - old|` on the 8-bit values, `d < 0x80` means the ordinary
    /// comparison decides and `d >= 0x80` inverts it. `seq == old` is not a reject —
    /// a repeat of the same stamp is applied again.
    pub fn update(&mut self, key: u32, seq: u8) -> bool {
        match self.stamps.get(&key).copied() {
            None => {
                self.stamps.insert(key, seq);
                true
            }
            Some(old) => {
                let d = (i32::from(seq) - i32::from(old)).abs();
                let accept = if d < 0x80 { seq >= old } else { seq <= old };
                if accept {
                    self.stamps.insert(key, seq);
                }
                accept
            }
        }
    }

    /// The stamp currently held for a key, if any.
    pub fn get(&self, key: u32) -> Option<u8> {
        self.stamps.get(&key).copied()
    }
}

/// One `ACCWeenieObject`: its qualities and its stamper.
#[derive(Debug, Clone, Default)]
pub struct WeenieObject {
    pub id: u32,
    pub qualities: AcQualities,
    pub stamper: TimeStamper,
    /// The last appraisal the server answered for this object (§3.11's panel is a
    /// method on it). `None` until one arrives.
    pub appraisal: Option<AppraisalProfile>,
}

impl WeenieObject {
    pub fn new(id: u32) -> WeenieObject {
        WeenieObject {
            id,
            ..WeenieObject::default()
        }
    }

    /// Steps 2 and 3: stamp, then write. The caller has already resolved the object.
    pub fn apply(&mut self, m: &QualityUpdate) -> ApplyOutcome {
        if !self.stamper.update(m.stamp_key(), m.sequence) {
            return ApplyOutcome::DroppedStaleSequence;
        }
        let q = &mut self.qualities;
        match &m.value {
            UpdateAction::Remove => {
                // The table comes only from the opcode (§4.8). The sub-objects have
                // no remove opcode, so every remove is one of the eight tables.
                if let Some(kind) = property_kind(m) {
                    q.base.props.remove(kind, m.property);
                }
            }
            UpdateAction::Update(v) => {
                if let Some(pv) = v.as_property() {
                    q.base.props.set(m.property, pv);
                } else {
                    apply_sub_object(q, m.property, v);
                }
            }
        }
        ApplyOutcome::Applied
    }

    /// Fold an appraisal profile onto this object (`appraisal.md` §3.3): its six
    /// property tables become properties, and the rest of the profile — the four
    /// sub-profiles, the enchantment bitfields, the armour levels, the spell list —
    /// is kept whole, because none of it is a property and the examination UI (M12)
    /// reads it as a unit. There is no sequence stamp: an appraisal is not a
    /// `WTimeStamper`-ordered update, it is a snapshot the server answered a request
    /// with.
    pub fn apply_appraisal(&mut self, p: &AppraisalProfile) {
        p.apply(&mut self.qualities.base.props);
        self.appraisal = Some(p.clone());
    }

    /// Does the store now hold what the message carried? Used by the parity harness
    /// to read every accepted update back out.
    pub fn matches(&self, m: &QualityUpdate) -> bool {
        let q = &self.qualities;
        match &m.value {
            UpdateAction::Remove => match property_kind(m) {
                Some(kind) => q.base.props.get(kind, m.property).is_none(),
                None => true,
            },
            UpdateAction::Update(v) => match v {
                QualityValue::Skill(s) => {
                    q.skills.as_ref().and_then(|t| t.get(&m.property)) == Some(s)
                }
                QualityValue::SkillLevel(l) => q.skill_levels.get(&m.property) == Some(l),
                QualityValue::SkillAc(a) => q.skill_advancement.get(&m.property) == Some(a),
                QualityValue::Attribute(a) => attribute_slot(m.property).is_some_and(|i| {
                    q.attributes
                        .as_ref()
                        .is_some_and(|c| c.attributes[i].as_ref() == Some(a))
                }),
                QualityValue::Attribute2nd(a) => vital_slot(m.property).is_some_and(|i| {
                    q.attributes
                        .as_ref()
                        .is_some_and(|c| c.vitals[i].as_ref() == Some(a))
                }),
                QualityValue::AttributeLevel(l) => q.attribute_levels.get(&m.property) == Some(l),
                QualityValue::Attribute2ndLevel(l) => q.vital_levels.get(&m.property) == Some(l),
                other => other
                    .as_property()
                    .is_some_and(|pv| q.base.props.get(pv.kind(), m.property) == Some(pv)),
            },
        }
    }
}

/// The eight typed tables, keyed by the message's `StatType`. `None` for the
/// sub-object stat types, which have no table of their own.
fn property_kind(m: &QualityUpdate) -> Option<PropertyKind> {
    use crate::enums::StatType as S;
    Some(match m.stat_type() {
        S::Int => PropertyKind::Int,
        S::Int64 => PropertyKind::Int64,
        S::Bool => PropertyKind::Bool,
        S::Float => PropertyKind::Float,
        S::String => PropertyKind::String,
        S::DataId => PropertyKind::DataId,
        S::InstanceId => PropertyKind::InstanceId,
        S::Position => PropertyKind::Position,
        _ => return None,
    })
}

/// Attribute ids 1..=6 are the `AttributeCache`'s six slots in mask order.
fn attribute_slot(id: u32) -> Option<usize> {
    (1..=6).contains(&id).then(|| id as usize - 1)
}

/// Vital ids 1..=6 name six *properties* over three slots — `MaxHealth`/`Health`
/// are both the health slot (`enums.md` §2). A full `SecondaryAttribute` carries
/// both halves, so either id addresses the same slot.
fn vital_slot(id: u32) -> Option<usize> {
    (1..=6).contains(&id).then(|| (id as usize - 1) / 2)
}

fn apply_sub_object(q: &mut AcQualities, id: u32, v: &QualityValue) {
    match v {
        QualityValue::Skill(s) => {
            q.skills.get_or_insert_with(Default::default).insert(id, *s);
        }
        QualityValue::SkillLevel(l) => {
            q.skill_levels.insert(id, *l);
        }
        QualityValue::SkillAc(a) => {
            q.skill_advancement.insert(id, *a);
        }
        QualityValue::Attribute(a) => {
            if let Some(i) = attribute_slot(id) {
                q.attributes.get_or_insert_with(Default::default).attributes[i] = Some(*a);
            }
        }
        QualityValue::Attribute2nd(a) => {
            if let Some(i) = vital_slot(id) {
                q.attributes.get_or_insert_with(Default::default).vitals[i] = Some(*a);
            }
        }
        QualityValue::AttributeLevel(l) => {
            q.attribute_levels.insert(id, *l);
        }
        QualityValue::Attribute2ndLevel(l) => {
            q.vital_levels.insert(id, *l);
        }
        // The eight typed-table values never reach here.
        _ => {}
    }
}

/// The client's object table, as far as the quality system needs it: id → object,
/// plus which id "private" means.
#[derive(Debug, Clone, Default)]
pub struct ObjectRegistry {
    player: u32,
    objects: HashMap<u32, WeenieObject>,
}

impl ObjectRegistry {
    /// `player` is `SmartBox::smartbox->player_id`; §3.5.1 says it is **0** before
    /// there is a smartbox, and a lookup of 0 finds nothing.
    pub fn new(player: u32) -> ObjectRegistry {
        ObjectRegistry {
            player,
            objects: HashMap::new(),
        }
    }

    pub fn player_id(&self) -> u32 {
        self.player
    }

    /// The player id is **0 until there is a smartbox** (§3.5.1) — it becomes known
    /// partway through world entry, which is exactly when a live client can set it.
    /// Objects already in the table are kept: a private update that arrived before
    /// the id was known was dropped by §3.5.1's own rule, not by this.
    pub fn set_player(&mut self, player: u32) {
        self.player = player;
    }

    /// Create the object if it is not there yet (what `ObjectCreate` would do).
    pub fn ensure(&mut self, id: u32) -> &mut WeenieObject {
        self.objects
            .entry(id)
            .or_insert_with(|| WeenieObject::new(id))
    }

    pub fn insert(&mut self, obj: WeenieObject) {
        self.objects.insert(obj.id, obj);
    }

    pub fn get(&self, id: u32) -> Option<&WeenieObject> {
        self.objects.get(&id)
    }

    /// `~ACCWeenieObject` releasing `m_pQualities` (`world/objects.md` §3.8 /
    /// §3.8.1, A·R401): an `ObjectDelete` destroys the object's qualities record,
    /// so an update for the id before its next create is dropped ([`Self::apply`])
    /// and the re-created object starts empty.
    pub fn remove(&mut self, id: u32) -> Option<WeenieObject> {
        self.objects.remove(&id)
    }

    pub fn get_mut(&mut self, id: u32) -> Option<&mut WeenieObject> {
        self.objects.get_mut(&id)
    }

    pub fn len(&self) -> usize {
        self.objects.len()
    }

    pub fn is_empty(&self) -> bool {
        self.objects.is_empty()
    }

    /// The whole §3.5 path: resolve, stamp, store.
    pub fn apply(&mut self, m: &QualityUpdate) -> ApplyOutcome {
        let id = m.object.unwrap_or(self.player);
        match self.objects.get_mut(&id) {
            None => ApplyOutcome::DroppedUnknownObject,
            Some(obj) => obj.apply(m),
        }
    }

    /// `appraisal.md` §3.3/§3.11: fold a `0x00C9` profile onto the object it names.
    /// An object the client has never created is dropped, the same way an update for
    /// one is (`updates.md` §3.5.1) — retail's own `SetAppraiseInfo` likewise
    /// discards a response for an object it is not showing.
    pub fn apply_appraisal(&mut self, object: u32, p: &AppraisalProfile) -> ApplyOutcome {
        match self.objects.get_mut(&object) {
            None => ApplyOutcome::DroppedUnknownObject,
            Some(obj) => {
                obj.apply_appraisal(p);
                ApplyOutcome::Applied
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::enums::StatType;
    use crate::store::PropertyValue;
    use crate::update::opcode;
    use ac_proto::wire::PString;

    fn msg(
        opcode: u32,
        seq: u8,
        object: Option<u32>,
        property: u32,
        v: QualityValue,
    ) -> QualityUpdate {
        QualityUpdate {
            opcode,
            sequence: seq,
            object,
            property,
            value: UpdateAction::Update(v),
        }
    }

    const PLAYER: u32 = 0x5000_0001;

    #[test]
    fn a_private_message_resolves_to_the_player() {
        let mut reg = ObjectRegistry::new(PLAYER);
        reg.ensure(PLAYER);
        let m = msg(
            opcode::PRIVATE_UPDATE_INT,
            1,
            None,
            25,
            QualityValue::Int(275),
        );
        assert_eq!(reg.apply(&m), ApplyOutcome::Applied);
        assert_eq!(
            reg.get(PLAYER)
                .unwrap()
                .qualities
                .base
                .props
                .get(PropertyKind::Int, 25),
            Some(PropertyValue::Int(275))
        );
    }

    /// §3.5.1: an update for an object the client has never created is discarded
    /// silently — no queue, no retry, and **no stamp** (the stamper lives on the
    /// object that does not exist).
    #[test]
    fn an_unknown_object_drops_the_message() {
        let mut reg = ObjectRegistry::new(PLAYER);
        let m = msg(
            opcode::UPDATE_INT,
            1,
            Some(0x8000_0001),
            25,
            QualityValue::Int(1),
        );
        assert_eq!(reg.apply(&m), ApplyOutcome::DroppedUnknownObject);
        assert!(reg.is_empty());
        // Private messages before there is a smartbox resolve to 0 and find nothing.
        let mut reg = ObjectRegistry::new(0);
        let m = msg(
            opcode::PRIVATE_UPDATE_INT,
            1,
            None,
            25,
            QualityValue::Int(1),
        );
        assert_eq!(reg.apply(&m), ApplyOutcome::DroppedUnknownObject);
    }

    /// The stamper's comparison, including the wrap: from 250, a 5 is *newer* (the
    /// distance is 245, past the half-space, so the comparison inverts); from 5, a
    /// 250 is not. Inside the window the plain comparison decides.
    #[test]
    fn the_sequence_stamp_wraps() {
        let mut ts = TimeStamper::new();
        let k = StatType::Int.stamp_key(25);
        assert!(ts.update(k, 10), "first stamp is always accepted");
        assert!(!ts.update(k, 9), "an older stamp is rejected");
        assert!(ts.update(k, 10), "the same stamp is applied again");
        assert!(ts.update(k, 11));
        assert!(ts.update(k, 130), "d = 119, inside the window: 130 > 11");
        assert!(ts.update(k, 250), "d = 120, still inside");
        assert!(!ts.update(k, 200), "and 200 < 250");
        assert!(ts.update(k, 5), "d = 245: 250 -> 5 wraps forward");
        assert_eq!(ts.get(k), Some(5));
        assert!(!ts.update(k, 250), "and does not wrap back");
        // Exactly on the boundary: d == 0x80 inverts the comparison.
        let mut ts = TimeStamper::new();
        assert!(ts.update(k, 0));
        assert!(!ts.update(k, 128), "d == 0x80 is the inverted half");
        assert!(ts.update(k, 127), "d == 0x7F is not");
    }

    /// The stamp is per (object, StatType, property): a skill update and an int
    /// update of the same id do not share a counter, but a `SkillLevel` update and
    /// a full `Skill` update do.
    #[test]
    fn stamps_are_keyed_by_stat_type_and_property() {
        let mut reg = ObjectRegistry::new(PLAYER);
        reg.ensure(PLAYER);
        let int = msg(
            opcode::PRIVATE_UPDATE_INT,
            200,
            None,
            6,
            QualityValue::Int(1),
        );
        let lvl = msg(
            opcode::PRIVATE_UPDATE_SKILL_LEVEL,
            5,
            None,
            6,
            QualityValue::SkillLevel(7),
        );
        assert_eq!(reg.apply(&int), ApplyOutcome::Applied);
        assert_eq!(reg.apply(&lvl), ApplyOutcome::Applied, "different table");
        // Same table, older stamp: dropped.
        let ac = msg(
            opcode::PRIVATE_UPDATE_SKILL_AC,
            4,
            None,
            6,
            QualityValue::SkillAc(2),
        );
        assert_eq!(reg.apply(&ac), ApplyOutcome::DroppedStaleSequence);
        // A different property in the same table has its own counter.
        let other = msg(
            opcode::PRIVATE_UPDATE_SKILL_AC,
            4,
            None,
            7,
            QualityValue::SkillAc(2),
        );
        assert_eq!(reg.apply(&other), ApplyOutcome::Applied);
    }

    /// A rejected message changes nothing.
    #[test]
    fn a_stale_message_does_not_write() {
        let mut reg = ObjectRegistry::new(PLAYER);
        reg.ensure(PLAYER);
        reg.apply(&msg(
            opcode::PRIVATE_UPDATE_INT,
            10,
            None,
            25,
            QualityValue::Int(1),
        ));
        assert_eq!(
            reg.apply(&msg(
                opcode::PRIVATE_UPDATE_INT,
                9,
                None,
                25,
                QualityValue::Int(2)
            )),
            ApplyOutcome::DroppedStaleSequence
        );
        assert_eq!(
            reg.get(PLAYER)
                .unwrap()
                .qualities
                .base
                .props
                .get(PropertyKind::Int, 25),
            Some(PropertyValue::Int(1))
        );
    }

    /// A remove deletes from the table its opcode names, and only that one.
    #[test]
    fn remove_deletes_from_exactly_one_table() {
        let mut reg = ObjectRegistry::new(PLAYER);
        let obj = reg.ensure(PLAYER);
        obj.qualities.base.props.set(5, PropertyValue::Int(1200));
        obj.qualities
            .base
            .props
            .set(5, PropertyValue::String(PString::new("Olthoi")));
        let rm = QualityUpdate {
            opcode: opcode::PRIVATE_REMOVE_INT,
            sequence: 1,
            object: None,
            property: 5,
            value: UpdateAction::Remove,
        };
        assert_eq!(reg.apply(&rm), ApplyOutcome::Applied);
        let q = &reg.get(PLAYER).unwrap().qualities;
        assert!(q.base.props.get(PropertyKind::Int, 5).is_none());
        assert!(q.base.props.get(PropertyKind::String, 5).is_some());
        assert!(reg.get(PLAYER).unwrap().matches(&rm));
    }

    /// The two full-struct attribute forms land in the `AttributeCache`; the vital
    /// ids collapse two-to-one onto the three slots.
    #[test]
    fn attribute_updates_land_in_the_cache() {
        let mut reg = ObjectRegistry::new(PLAYER);
        reg.ensure(PLAYER);
        let attr = crate::qualities::Attribute {
            ranks: 100,
            init_level: 10,
            xp_spent: 5,
        };
        let vital = crate::qualities::SecondaryAttribute {
            base: attr,
            current: 42,
        };
        for id in 1..=6u32 {
            let m = msg(
                opcode::PRIVATE_UPDATE_ATTRIBUTE,
                1,
                None,
                id,
                QualityValue::Attribute(attr),
            );
            assert_eq!(reg.apply(&m), ApplyOutcome::Applied);
            assert!(reg.get(PLAYER).unwrap().matches(&m));
        }
        for id in 1..=6u32 {
            let m = msg(
                opcode::PRIVATE_UPDATE_ATTRIBUTE_2ND,
                1,
                None,
                id,
                QualityValue::Attribute2nd(vital),
            );
            assert_eq!(reg.apply(&m), ApplyOutcome::Applied);
            assert!(reg.get(PLAYER).unwrap().matches(&m));
        }
        let c = reg.get(PLAYER).unwrap().qualities.attributes.unwrap();
        assert!(c.attributes.iter().all(Option::is_some));
        assert!(c.vitals.iter().all(Option::is_some));
    }

    /// The four `*Level` / `*AC` forms are recorded as sent, keyed by the wire id.
    #[test]
    fn level_variants_are_recorded_as_sent() {
        let mut reg = ObjectRegistry::new(PLAYER);
        reg.ensure(PLAYER);
        for (opcode, v) in [
            (
                opcode::PRIVATE_UPDATE_SKILL_LEVEL,
                QualityValue::SkillLevel(208),
            ),
            (opcode::PRIVATE_UPDATE_SKILL_AC, QualityValue::SkillAc(3)),
            (
                opcode::PRIVATE_UPDATE_ATTRIBUTE_LEVEL,
                QualityValue::AttributeLevel(220),
            ),
            (
                opcode::PRIVATE_UPDATE_ATTRIBUTE_2ND_LEVEL,
                QualityValue::Attribute2ndLevel(180),
            ),
        ] {
            let m = msg(opcode, 1, None, 4, v);
            assert_eq!(reg.apply(&m), ApplyOutcome::Applied);
            assert!(reg.get(PLAYER).unwrap().matches(&m));
        }
        let q = &reg.get(PLAYER).unwrap().qualities;
        assert_eq!(q.skill_levels[&4], 208);
        assert_eq!(q.skill_advancement[&4], 3);
        assert_eq!(q.attribute_levels[&4], 220);
        assert_eq!(q.vital_levels[&4], 180);
    }
}

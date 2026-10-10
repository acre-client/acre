//! **Item MO1 — the object directory's ONE write path, and its revision.**
//!
//! `world/objects.md` §3.8.1: retail *"does not have a snapshot; it has one resident
//! object store"* — a create is in the store on its frame, a delete gone on its frame.
//! Our draw keeps a snapshot of the dynamics (`App::rebuild_dynamics_if_due`), so the
//! snapshot is re-taken on the frame after ANY write it can read. This type is how that
//! is guaranteed: the map is private to this module, so a write that does not come
//! through a method here does not compile, and every method that can change what the
//! snapshot reads bumps [`Directory::revision`].
//!
//! Two writes are NOT revisions, by name: a position that stays in its cell
//! ([`Directory::set_position`], [`Directory::record_position_update`]) — the per-frame
//! registration pass moves a drawn object — and the movement stamps
//! ([`Directory::note_movement`]), which the snapshot never reads. A position that
//! changes cell (or arrives for the first time) IS a revision: it can change the
//! object's group, its block's residency, or whether it is drawn at all.

use std::collections::BTreeMap;

use ac_proto::objects;

use crate::KnownObject;

/// `CPhysicsObj::MoveOrTeleport`'s gates 1–2 on a `0xF748`'s teleport stamp against the
/// object's `update_times[4]` (`physics/movement.md` §3.11; item GS1).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TeleportVerdict {
    /// Gate 1: the stamp is older — the message does nothing.
    Older,
    /// Gate 2: the stamp is newer — the teleport arm (a placement).
    Newer,
    /// Neither: gates 3–5 and the interpolation decide.
    NotNewer,
}

/// The session's object directory (`CObjectMaint::object_table`'s client-side record).
#[derive(Default)]
pub struct Directory {
    map: BTreeMap<u32, KnownObject>,
    revision: u64,
    /// **Item SW2** — each object's creation sequence: the order its node entered
    /// `CObjectMaint`'s hash (`collision.md` §3.15.6: a new node is pushed at the FRONT of
    /// its bucket chain, so within a bucket the sweep steps the newest first). Stamped at
    /// every create (a re-create replacing the id is a new node); one counter for every
    /// object kind.
    create_seq: std::collections::HashMap<u32, u64>,
    next_seq: u64,
    /// **Item FT2b** — every position this directory ADOPTED since the last take, in order:
    /// `CPhysicsObj::SetPositionInternal`'s writes (`world/objects.md` §3.8.1, A·R381 [P]: the
    /// body every `SetPosition` reaches — `enter_world`, `SetPositionSimple`, `MoveOrTeleport`),
    /// each one the event of its no-cell and lost-object arms ([`crate::objmaint`]).
    position_writes: Vec<u32>,
}

impl Directory {
    pub fn new() -> Directory {
        Directory::default()
    }

    /// Bumped by every write the dynamics snapshot can read.
    pub fn revision(&self) -> u64 {
        self.revision
    }

    pub fn get(&self, gid: &u32) -> Option<&KnownObject> {
        self.map.get(gid)
    }

    pub fn contains_key(&self, gid: &u32) -> bool {
        self.map.contains_key(gid)
    }

    pub fn values(&self) -> impl Iterator<Item = &KnownObject> {
        self.map.values()
    }

    /// A create (or a re-create replacing the id): a revision, and a new creation sequence.
    pub fn insert(&mut self, gid: u32, o: KnownObject) -> Option<KnownObject> {
        self.revision += 1;
        self.next_seq += 1;
        self.create_seq.insert(gid, self.next_seq);
        if o.position.is_some() {
            self.position_writes.push(gid);
        }
        self.map.insert(gid, o)
    }

    /// **Item FT2b** — a position adopted by a write that is not [`Self::set_position`] (a
    /// re-describe's `PhysicsDesc`): queued as [`Self::take_position_writes`] reports.
    pub fn note_position_write(&mut self, gid: u32) {
        self.position_writes.push(gid);
    }

    /// **Item FT2b** — the ids whose position was adopted since the last take, in order
    /// (an id once per write).
    pub fn take_position_writes(&mut self) -> Vec<u32> {
        std::mem::take(&mut self.position_writes)
    }

    /// Item SW2: the object's creation sequence (higher = newer); 0 for an id never created.
    pub fn create_seq(&self, gid: u32) -> u64 {
        self.create_seq.get(&gid).copied().unwrap_or(0)
    }

    /// Leaving the world (`SmartBox::Reset`): every object gone — a revision. The
    /// counter is never rewound, so a reader's last-seen value can never match again.
    pub fn clear(&mut self) {
        self.revision += 1;
        self.map.clear();
        self.create_seq.clear();
        self.position_writes.clear();
    }

    /// A delete: a revision.
    pub fn remove(&mut self, gid: &u32) -> Option<KnownObject> {
        self.revision += 1;
        self.create_seq.remove(gid);
        self.map.remove(gid)
    }

    /// Any other write — a re-describe, a state word, a stack: always a revision.
    pub fn get_mut(&mut self, gid: &u32) -> Option<&mut KnownObject> {
        let o = self.map.get_mut(gid)?;
        self.revision += 1;
        Some(o)
    }

    /// **Item SCALE1** — `CPhysicsObj::SetScaleInternal` / `SetScaleStatic` (one body,
    /// `physics/collision.md` A·R418): the object's `m_scale` (`+0x114`), the ONE field the
    /// create's `set_description` (`OBJSCALE`, `KnownObject::scale`) and a `ScaleHook`
    /// (`physics/animation.md` §3.4.4 type 0) both write — the last write stands. A revision
    /// only when the value changes: the snapshot then re-composes the part array at it
    /// (`scene::recompose` — `CPartArray::SetScaleInternal` + `UpdateParts`). Returns whether
    /// the object is known.
    pub fn set_scale(&mut self, gid: u32, scale: f32) -> bool {
        let Some(o) = self.map.get_mut(&gid) else {
            return false;
        };
        if o.scale.unwrap_or(1.0) != scale {
            self.revision += 1;
        }
        o.scale = Some(scale);
        true
    }

    /// A new `m_position`: a revision only when the cell changes (or the object had
    /// none). Returns whether the object is known.
    pub fn set_position(&mut self, gid: u32, pos: objects::Position) -> bool {
        let Some(o) = self.map.get_mut(&gid) else {
            return false;
        };
        if o.position.map(|p| p.objcell_id) != Some(pos.objcell_id) {
            self.revision += 1;
        }
        o.position = Some(pos);
        self.position_writes.push(gid);
        true
    }

    /// One `0xF748` for the object — `CPhysicsObj::MoveOrTeleport`'s gates 1–2 on
    /// the TELEPORT stamp first (`physics/movement.md` §3.11 "The five gates";
    /// `physics/collision.md` §3.10.1 (c) 3, item GS1): a stamp OLDER than the
    /// object's `update_times[4]` → nothing at all (the message is dropped here, the
    /// count untouched, the draw's position untouched); a NEWER one → the stamp is
    /// stored and the position taken (the sims take the teleport arm, a placement);
    /// otherwise the position is taken and the stamp stays. Then the count and the
    /// first / last `(z, has_contact)` pair ([`Self::set_position`]'s revision rule).
    pub fn record_position_update(
        &mut self,
        gid: u32,
        pos: objects::Position,
        seen: (f32, bool),
        teleport_ts: u16,
    ) -> TeleportVerdict {
        let verdict = match self.map.get(&gid) {
            None => TeleportVerdict::NotNewer,
            // Item PCRE2: the 16-bit `CPhysicsObj::is_newer` (`messages-inbound.md` §3.7.1).
            Some(o) if ac_inventory::enums::is_newer(teleport_ts, o.teleport_ts) => {
                return TeleportVerdict::Older;
            }
            Some(o) if ac_inventory::enums::is_newer(o.teleport_ts, teleport_ts) => {
                TeleportVerdict::Newer
            }
            Some(_) => TeleportVerdict::NotNewer,
        };
        if let Some(o) = self.map.get_mut(&gid) {
            if verdict == TeleportVerdict::Newer {
                o.teleport_ts = teleport_ts;
            }
            o.last_position_teleport_newer = verdict == TeleportVerdict::Newer;
        }
        if !self.set_position(gid, pos) {
            return verdict;
        }
        if let Some(o) = self.map.get_mut(&gid) {
            o.position_updates += 1;
            o.first_position_update.get_or_insert(seen);
            o.last_position_update = Some(seen);
        }
        verdict
    }

    /// **`CPhysics::SetObjectMovement`'s two timestamp gates for a non-player** (`movement.md`
    /// §3.10; item RB2): `movement_ts` must be newer than the stored one (then stored), and
    /// the stored `server_control_ts` must not be newer than the incoming one (then
    /// stored) — each a 16-bit wraparound, half-range `0x7FFF` (§3.10 PRECISION, A·R498,
    /// item PCRE2). The `0xF74C` / `0xF619` carriers and the in-place re-create share it. `false` = the payload is dropped, never applied. On a pass, the forward
    /// index the payload carries (§3.19's update arm). An object the directory does not
    /// hold answers `true` (no record to gate on). Never a revision.
    pub fn note_movement(
        &mut self,
        gid: u32,
        forward_index: Option<u16>,
        movement_ts: u16,
        server_control_ts: u16,
    ) -> bool {
        let Some(o) = self.map.get_mut(&gid) else {
            return true;
        };
        if !ac_inventory::enums::is_newer(o.movement_ts, movement_ts) {
            return false;
        }
        o.movement_ts = movement_ts;
        if ac_inventory::enums::is_newer(server_control_ts, o.server_control_ts) {
            return false;
        }
        o.server_control_ts = server_control_ts;
        o.forward_index = forward_index.or(o.forward_index);
        true
    }
}

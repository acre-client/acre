//! The q10 object-dispatch messages — the world-entry subset of
//! `specs/net/messages-inbound.md` §3.7 (WE·R3).
//!
//! These blobs ride queue 10 and are dispatched by opcode from the fixed 16-entry
//! `ACSmartBox` switch (§3.7.1); a q10 blob whose opcode is not in the switch is an
//! **error**, not an `Other`. Decoded byte-exact here: `ObjectCreate` (`0xF745` —
//! the appearance + the placing position), `PlayerCreate` (`0xF746` — the
//! entering-the-world signal), and `UpdatePosition` (`0xF748`). The remaining
//! switch opcodes are recognised and surfaced opaque (their payloads are §5
//! follow-ups, M4+).
//!
//! The gate semantics (§3.7.1): nothing dispatches before `PlayerCreate` names the
//! player object, and **the character's initial position is the `pos` field of the
//! player's own ObjectCreate** — no separate placement message exists.

use crate::wire::{CodecError, PString, Reader};
use ac_types::ObjectId;

/// The full `ACSmartBox::DispatchSmartBoxEvent` opcode switch (§3.7.1) — a q10
/// blob outside this set is an error status.
pub mod opcode {
    pub const OBJECT_CREATE: u32 = 0xF745;
    pub const PLAYER_CREATE: u32 = 0xF746;
    pub const OBJECT_DELETE: u32 = 0xF747;
    pub const UPDATE_POSITION: u32 = 0xF748;
    pub const PARENT_EVENT: u32 = 0xF749;
    pub const PICKUP_EVENT: u32 = 0xF74A;
    pub const SET_STATE: u32 = 0xF74B;
    pub const MOVEMENT_EVENT: u32 = 0xF74C;
    pub const VECTOR_UPDATE: u32 = 0xF74E;
    pub const SOUND_EVENT: u32 = 0xF750;
    pub const PLAYER_TELEPORT: u32 = 0xF751;
    pub const PLAY_SCRIPT_ID: u32 = 0xF754;
    pub const PLAY_SCRIPT_TYPE: u32 = 0xF755;
    pub const UPDATE_OBJECT: u32 = 0xF7DB;
    pub const POSITION_AND_MOVEMENT: u32 = 0xF619;
    pub const OBJ_DESC_EVENT: u32 = 0xF625;
}

/// `0xF6EA` ForceObjdesc — the client→server object-resend request
/// (`messages-outbound.md` §3.18). **Not a GameAction**: no `OrderHdr`, no
/// sequence, and it rides **queueID 2** (`Proto_UI::SendToControl`), the only
/// client→server traffic that queue ever carries. The wire form is a bare
/// `{u32 0xF6EA, u32 object_id}` — eight bytes, nothing follows.
pub const FORCE_OBJDESC: u32 = 0xF6EA;

/// The queue `SendToControl` wraps a ForceObjdesc on (§3.18 / `fragments.md` §3.5).
pub const FORCE_OBJDESC_QUEUE: u16 = 2;

/// `Proto_UI::SendForceObjdesc(id)`: the 8-byte request for `object_id`'s
/// description to be sent again (§3.18). There is no reply opcode — the answer,
/// if one comes, is an ordinary `0xF745 ObjectCreate` (or the object's removal).
pub fn force_objdesc(object_id: ObjectId) -> [u8; 8] {
    let mut out = [0u8; 8];
    out[..4].copy_from_slice(&FORCE_OBJDESC.to_le_bytes());
    out[4..].copy_from_slice(&object_id.0.to_le_bytes());
    out
}

/// `0xF7CD` — `Proto_UI::SendFriendsCommand` (`messages-outbound.md` §3.27, A·R383).
pub const FRIENDS_COMMAND: u32 = 0xF7CD;

/// `Proto_UI::SendFriendsCommand(command, name)`: the bare top-level `{u32 opcode, u32
/// command, String name}` for `SendToControl` (queue 2). Its one caller, `DoFriends`'
/// `old` arm, passes `(0, "")` — the 12 bytes `cd f7 00 00 · 00 00 00 00 · 00 00 00 00`.
pub fn friends_command(command: u32, name: &crate::wire::PString) -> Vec<u8> {
    let mut w = crate::wire::Writer::new();
    w.u32(FRIENDS_COMMAND);
    w.u32(command);
    w.pstring(name);
    w.into_inner()
}

/// Is `op` in the q10 dispatch switch at all?
pub fn is_object_opcode(op: u32) -> bool {
    use opcode::*;
    matches!(
        op,
        OBJECT_CREATE
            | PLAYER_CREATE
            | OBJECT_DELETE
            | UPDATE_POSITION
            | PARENT_EVENT
            | PICKUP_EVENT
            | SET_STATE
            | MOVEMENT_EVENT
            | VECTOR_UPDATE
            | SOUND_EVENT
            | PLAYER_TELEPORT
            | PLAY_SCRIPT_ID
            | PLAY_SCRIPT_TYPE
            | UPDATE_OBJECT
            | POSITION_AND_MOVEMENT
            | OBJ_DESC_EVENT
    )
}

// --- §3.7.2: packed-DID wire primitives -----------------------------------------

/// Packed DID of known type (`Unpack_AsDataIDOfKnownType`): `u16 v`; if bit 15 is
/// set, a second `u16 lo` follows and the value is `((v & 0x3FFF) << 16 | lo) + base`,
/// else `v + base`. Does not self-align.
pub fn packed_did(r: &mut Reader<'_>, base: u32) -> Result<u32, CodecError> {
    let v = r.u16()? as u32;
    if v & 0x8000 != 0 {
        let lo = r.u16()? as u32;
        Ok((((v & 0x3FFF) << 16) | lo).wrapping_add(base))
    } else {
        Ok(v.wrapping_add(base))
    }
}

/// `Pack_AsDataIDOfKnownType` — the packed-DID **writer**, and it is *not* the
/// mirror of [`packed_did`] (`messages-inbound.md` §3.7.9).
///
/// The decoder selects on bit 15 and masks the high word with `0x3FFF`; the
/// encoder takes the 2-byte form only when `value − base <= 0x3FFF`, the 4-byte
/// form up to `0x3FFF_FFFF`, and **fails above that**. A writer that uses the
/// short form for everything under `0x8000` is accepted by the decoder and
/// differs from the server byte for byte — 186,412 of the corpus's packed DIDs
/// are long-form, and re-encoding was wrong on ~58 % of messages until this
/// threshold was read out of the binary rather than assumed.
///
/// The `value == 0` special case is retail's and is reproduced: it emits `r = 0`,
/// which the decoder reads back as `base`. So this writer is byte-faithful and
/// **not** round-trip-exact at zero — retail's is not either.
///
/// A deliberate second copy of `ac_dat::cursor::put_packed_did`: that one is
/// crate-private and `ac-proto` does not depend on `ac-dat` (nor may it — see
/// the dependency direction in `client/CLAUDE.md`). Recorded in `03-CANON.md`.
pub fn put_packed_did(
    w: &mut crate::wire::Writer,
    value: u32,
    base: u32,
) -> Result<(), CodecError> {
    /// §3.7.9: the writer's short-form ceiling — `CMP ECX,0x3FFF` + `JA`.
    const PACK_SHORT_MAX: u32 = 0x4000;
    /// The long form's ceiling: 14 bits of high word plus 16 low.
    const PACK_LONG_MAX: u32 = 0x4000_0000;
    if value == 0 {
        w.u16(0);
        return Ok(());
    }
    let v = value.wrapping_sub(base);
    if v < PACK_SHORT_MAX {
        w.u16(v as u16);
        Ok(())
    } else if v < PACK_LONG_MAX {
        w.u16(0x8000 | (v >> 16) as u16);
        w.u16(v as u16);
        Ok(())
    } else {
        Err(CodecError::Unsupported {
            what: "a packed DID above Pack_AsDataIDOfKnownType's 0x3FFFFFFF ceiling",
        })
    }
}

/// Packed weenie class id (`Unpack_AsWClassIDCompressed`): same shape but the high
/// word keeps 15 bits (`0x7FFF`) and there is no base. The mask difference from
/// [`packed_did`] is load-bearing (§3.7.2).
pub fn packed_wcid(r: &mut Reader<'_>) -> Result<u32, CodecError> {
    let v = r.u16()? as u32;
    if v & 0x8000 != 0 {
        let lo = r.u16()? as u32;
        Ok(((v & 0x7FFF) << 16) | lo)
    } else {
        Ok(v)
    }
}

/// DAT id-range bases used by the packed DIDs here (§3.7.2).
pub mod did_base {
    pub const PALETTE: u32 = 0x0400_0000;
    pub const SURFACE_TEXTURE: u32 = 0x0500_0000;
    pub const GFX_OBJ: u32 = 0x0100_0000;
    pub const ICON: u32 = 0x0600_0000;
}

// --- §3.7.4: the fixed 32-byte Position ------------------------------------------

/// `Position::UnPack` → `Frame::UnPack` (§3.7.4 row 4): `{u32 objcell_id,
/// f32 origin[3] (x,y,z), f32 quat[4] (w,x,y,z)}` — full quaternion, no flags.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Position {
    /// `(landblock u16 << 16) | cell u16` (§3.7.4 position semantics).
    pub objcell_id: u32,
    pub origin: [f32; 3],
    /// w, x, y, z.
    pub quat: [f32; 4],
}

impl Position {
    fn read(r: &mut Reader<'_>) -> Result<Position, CodecError> {
        Ok(Position {
            objcell_id: r.u32()?,
            origin: [r.f32()?, r.f32()?, r.f32()?],
            quat: [r.f32()?, r.f32()?, r.f32()?, r.f32()?],
        })
    }
}

// --- §3.7.3: ObjDesc --------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Subpalette {
    pub sub_id: u32,
    /// Wire byte × 8 = colour offset (§3.7.3); kept as the raw wire byte.
    pub offset: u8,
    /// Wire byte × 8 = colour count, 0 meaning 256; kept as the raw wire byte.
    pub numcolors: u8,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TextureMapChange {
    pub part_index: u8,
    pub old_tex_id: u32,
    pub new_tex_id: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AnimPartChange {
    pub part_index: u8,
    pub part_id: u32,
}

/// `ObjDesc::UnPack` (§3.7.3) — palette/texture/part overrides. Entries pack tight;
/// one trailing align-4 ends the struct.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ObjDesc {
    /// Base palette — present only when there are subpalettes.
    pub palette_id: Option<u32>,
    pub subpalettes: Vec<Subpalette>,
    pub tm_changes: Vec<TextureMapChange>,
    pub ap_changes: Vec<AnimPartChange>,
}

impl ObjDesc {
    fn read(r: &mut Reader<'_>) -> Result<ObjDesc, CodecError> {
        let version = r.u8()?;
        if version != 0x11 {
            return Err(CodecError::BadObjDescVersion { got: version });
        }
        let num_sub = r.u8()?;
        let num_tm = r.u8()?;
        let num_ap = r.u8()?;
        let palette_id = if num_sub > 0 {
            Some(packed_did(r, did_base::PALETTE)?)
        } else {
            None
        };
        let mut subpalettes = Vec::new();
        for _ in 0..num_sub {
            subpalettes.push(Subpalette {
                sub_id: packed_did(r, did_base::PALETTE)?,
                offset: r.u8()?,
                numcolors: r.u8()?,
            });
        }
        let mut tm_changes = Vec::new();
        for _ in 0..num_tm {
            tm_changes.push(TextureMapChange {
                part_index: r.u8()?,
                old_tex_id: packed_did(r, did_base::SURFACE_TEXTURE)?,
                new_tex_id: packed_did(r, did_base::SURFACE_TEXTURE)?,
            });
        }
        let mut ap_changes = Vec::new();
        for _ in 0..num_ap {
            ap_changes.push(AnimPartChange {
                part_index: r.u8()?,
                part_id: packed_did(r, did_base::GFX_OBJ)?,
            });
        }
        r.align4()?;
        Ok(ObjDesc {
            palette_id,
            subpalettes,
            tm_changes,
            ap_changes,
        })
    }

    /// `ObjDesc::Pack` — the inverse of [`ObjDesc::read`], byte-for-byte as the
    /// server writes it (§3.7.9's re-encode: every one of the 90,221 captured
    /// `0xF625` descriptors re-encodes byte-exact from the parsed fields).
    ///
    /// Two things a hand-written writer gets wrong and this does not: every
    /// packed DID goes through [`put_packed_did`], whose short-form ceiling is
    /// `0x3FFF` and not the reader's `0x8000`; and the `palette_id` is written
    /// **only** when there are subpalettes, because that is the condition the
    /// reader uses to decide whether to read one.
    ///
    /// The three lists are `u8`-counted, so a list longer than 255 cannot be
    /// expressed and is refused rather than truncated.
    pub fn write(&self, w: &mut crate::wire::Writer) -> Result<(), CodecError> {
        let cap = |n: usize| -> Result<u8, CodecError> {
            u8::try_from(n).map_err(|_| CodecError::Unsupported {
                what: "an ObjDesc list longer than the u8 wire count",
            })
        };
        w.u8(0x11);
        w.u8(cap(self.subpalettes.len())?);
        w.u8(cap(self.tm_changes.len())?);
        w.u8(cap(self.ap_changes.len())?);
        if !self.subpalettes.is_empty() {
            put_packed_did(w, self.palette_id.unwrap_or(0), did_base::PALETTE)?;
        }
        for s in &self.subpalettes {
            put_packed_did(w, s.sub_id, did_base::PALETTE)?;
            w.u8(s.offset);
            w.u8(s.numcolors);
        }
        for t in &self.tm_changes {
            w.u8(t.part_index);
            put_packed_did(w, t.old_tex_id, did_base::SURFACE_TEXTURE)?;
            put_packed_did(w, t.new_tex_id, did_base::SURFACE_TEXTURE)?;
        }
        for a in &self.ap_changes {
            w.u8(a.part_index);
            put_packed_did(w, a.part_id, did_base::GFX_OBJ)?;
        }
        w.align4();
        Ok(())
    }
}

/// Build one `0xF625 ObjDescEvent` blob (§3.7.9's wire table), the way the
/// server builds it. The client never sends one — none of the 90,221 captured
/// messages appears client→server — so this exists for the offline gates, which
/// need a re-dress to replay through the real `Session`.
pub fn obj_desc_event(
    gid: ObjectId,
    desc: &ObjDesc,
    ts: PhysicsTimestampPack,
) -> Result<Vec<u8>, CodecError> {
    let mut w = crate::wire::Writer::new();
    w.u32(opcode::OBJ_DESC_EVENT);
    w.u32(gid.0);
    desc.write(&mut w)?;
    w.u16(ts.instance_ts);
    w.u16(ts.kind_ts);
    Ok(w.into_inner())
}

/// Build one `0xF74E VectorUpdate` blob (§3.7.10) — 36 bytes, always.
pub fn vector_update(
    gid: ObjectId,
    velocity: [f32; 3],
    omega: [f32; 3],
    ts: PhysicsTimestampPack,
) -> [u8; VECTOR_UPDATE_LEN] {
    let mut w = crate::wire::Writer::new();
    w.u32(opcode::VECTOR_UPDATE);
    w.u32(gid.0);
    for v in velocity.into_iter().chain(omega) {
        w.f32(v);
    }
    w.u16(ts.instance_ts);
    w.u16(ts.kind_ts);
    let out = w.into_inner();
    let mut fixed = [0u8; VECTOR_UPDATE_LEN];
    fixed.copy_from_slice(&out);
    fixed
}

// --- §3.7.4: PhysicsDesc ----------------------------------------------------------

/// `PhysicsDescInfo` presence flags (§3.7.4; PDB names).
pub mod physics_flags {
    pub const CSETUP: u32 = 0x1;
    pub const MTABLE: u32 = 0x2;
    pub const VELOCITY: u32 = 0x4;
    pub const ACCELERATION: u32 = 0x8;
    pub const OMEGA: u32 = 0x10;
    pub const PARENT: u32 = 0x20;
    pub const CHILDREN: u32 = 0x40;
    pub const OBJSCALE: u32 = 0x80;
    pub const FRICTION: u32 = 0x100;
    pub const ELASTICITY: u32 = 0x200;
    pub const TIMESTAMPS: u32 = 0x400;
    pub const STABLE: u32 = 0x800;
    pub const PETABLE: u32 = 0x1000;
    pub const DEFAULT_SCRIPT: u32 = 0x2000;
    pub const DEFAULT_SCRIPT_INTENSITY: u32 = 0x4000;
    pub const POSITION: u32 = 0x8000;
    pub const MOVEMENT: u32 = 0x10000;
    pub const ANIMFRAME_ID: u32 = 0x20000;
    pub const TRANSLUCENCY: u32 = 0x40000;
}

/// `PhysicsDesc::UnPack` (§3.7.4): a flags word drives which fields follow in the
/// table's **fixed field order** (not bit order); the nine timestamps are read
/// unconditionally; one trailing align-4.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct PhysicsDesc {
    pub flags: u32,
    /// `PhysicsState` bit set.
    pub state: u32,
    /// `MOVEMENT`: the serialized movement byte string (opaque here — M4) and the
    /// autonomy flag that follows it.
    pub movement: Option<(Vec<u8>, u32)>,
    /// `ANIMFRAME_ID` (only read when `MOVEMENT` is absent).
    pub animframe_id: Option<u32>,
    /// `POSITION` — **the placing position** for the player's create (§3.7.1).
    pub pos: Option<Position>,
    pub mtable_id: Option<u32>,
    pub stable_id: Option<u32>,
    pub phstable_id: Option<u32>,
    pub setup_id: Option<u32>,
    /// `PARENT`: `(parent_id, location_id)`.
    pub parent: Option<(u32, u32)>,
    /// `CHILDREN`: `(child_id, child_location_id)` pairs.
    pub children: Vec<(u32, u32)>,
    pub object_scale: Option<f32>,
    pub friction: Option<f32>,
    pub elasticity: Option<f32>,
    pub translucency: Option<f32>,
    pub velocity: Option<[f32; 3]>,
    pub acceleration: Option<[f32; 3]>,
    pub omega: Option<[f32; 3]>,
    pub default_script: Option<u32>,
    pub default_script_intensity: Option<f32>,
    /// Wire order = the `PhysicsTimeStamp` enum: position, movement, state, vector,
    /// teleport, server_controlled_move, force_position, objdesc, instance.
    pub timestamps: [u16; 9],
}

impl PhysicsDesc {
    fn read(r: &mut Reader<'_>) -> Result<PhysicsDesc, CodecError> {
        use physics_flags as f;
        let flags = r.u32()?;
        let state = r.u32()?;
        let has = |bit| flags & bit != 0;

        let mut movement = None;
        let mut animframe_id = None;
        if has(f::MOVEMENT) {
            let len = r.u32()? as usize;
            // "If len == 0 nothing follows the length" (§3.7.4 row 3): the
            // autonomous u32 is part of the non-empty form only.
            if len > 0 {
                let mut bytes = Vec::with_capacity(len.min(4096));
                for _ in 0..len {
                    bytes.push(r.u8()?);
                }
                let autonomous = r.u32()?;
                movement = Some((bytes, autonomous));
            }
        } else if has(f::ANIMFRAME_ID) {
            animframe_id = Some(r.u32()?);
        }
        let pos = if has(f::POSITION) {
            Some(Position::read(r)?)
        } else {
            None
        };
        let mtable_id = if has(f::MTABLE) { Some(r.u32()?) } else { None };
        let stable_id = if has(f::STABLE) { Some(r.u32()?) } else { None };
        let phstable_id = if has(f::PETABLE) {
            Some(r.u32()?)
        } else {
            None
        };
        let setup_id = if has(f::CSETUP) { Some(r.u32()?) } else { None };
        let parent = if has(f::PARENT) {
            Some((r.u32()?, r.u32()?))
        } else {
            None
        };
        let mut children = Vec::new();
        if has(f::CHILDREN) {
            let n = r.u32()?;
            for _ in 0..n {
                children.push((r.u32()?, r.u32()?));
            }
        }
        let f32_if = |bit: u32, r: &mut Reader<'_>| -> Result<Option<f32>, CodecError> {
            if flags & bit != 0 {
                Ok(Some(r.f32()?))
            } else {
                Ok(None)
            }
        };
        let object_scale = f32_if(f::OBJSCALE, r)?;
        let friction = f32_if(f::FRICTION, r)?;
        let elasticity = f32_if(f::ELASTICITY, r)?;
        let translucency = f32_if(f::TRANSLUCENCY, r)?;
        let vec3_if = |bit: u32, r: &mut Reader<'_>| -> Result<Option<[f32; 3]>, CodecError> {
            if flags & bit != 0 {
                Ok(Some([r.f32()?, r.f32()?, r.f32()?]))
            } else {
                Ok(None)
            }
        };
        let velocity = vec3_if(f::VELOCITY, r)?;
        let acceleration = vec3_if(f::ACCELERATION, r)?;
        let omega = vec3_if(f::OMEGA, r)?;
        let default_script = if has(f::DEFAULT_SCRIPT) {
            Some(r.u32()?)
        } else {
            None
        };
        let default_script_intensity = f32_if(f::DEFAULT_SCRIPT_INTENSITY, r)?;
        let mut timestamps = [0u16; 9];
        for t in &mut timestamps {
            *t = r.u16()?;
        }
        r.align4()?;
        Ok(PhysicsDesc {
            flags,
            state,
            movement,
            animframe_id,
            pos,
            mtable_id,
            stable_id,
            phstable_id,
            setup_id,
            parent,
            children,
            object_scale,
            friction,
            elasticity,
            translucency,
            velocity,
            acceleration,
            omega,
            default_script,
            default_script_intensity,
            timestamps,
        })
    }
}

// --- §3.7.5: PublicWeenieDesc -----------------------------------------------------

/// `PublicWeenieDesc::UnPack` (§3.7.5). The fields the world-entry path needs
/// (`name`, `wcid`, headers) and the seven the inventory tree needs
/// (`world/inventory.md` §3.10–§3.12) are surfaced typed; every other optional field
/// is still consumed at its exact size **in the spec's parse order** so the whole desc
/// decodes with exact consumption. `HouseRestrictions` (a `RestrictionDB`, field 27)
/// decodes with `net/messages-inbound.md` §3.18.6's wire-confirmed layout — A·R317
/// corrected the earlier "never set": every house-object create carries it (item HB1).
///
/// The five logical-tree fields are `Option` because **presence is a wire fact**: the
/// inventory census counts descriptors that carry the field, while the tree model
/// treats absent and zero alike (§3.7 tests `!= 0`).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct PublicWeenieDesc {
    pub header: u32,
    pub header2: u32,
    pub name: PString,
    /// `_plural_name` — header bit `0x1`. Retained for `ui/framework.md`
    /// §3.19.8's item-cell tooltip, whose text is `"%d %s"` of the stack size
    /// and the **plural** name: *"a second server-supplied string and not the
    /// singular with an 's'"*.
    pub plural_name: Option<PString>,
    pub wcid: u32,
    pub icon_id: u32,
    /// `ITEM_TYPE` (creature = 0x10).
    pub object_type: u32,
    pub bitfield: u32,
    /// `_useability` — the `ITEM_USEABLE` word. Non-zero is `world/inventory.md`
    /// §3.15's code 1: the object says it can be used.
    pub useability: Option<u32>,
    /// `_useRadius` (header bit `0x20`, §3.7.5 row 7) — the weenie `+0xDC` float the
    /// vendor window's range watch registers at (`ui/panels.md` §6.6.2 item 3.4, item
    /// VW1). `None` when the create carried no such field.
    pub use_radius: Option<f32>,
    /// `_cooldown_id` (header2 bit `0x2`) and `_cooldown_duration` (header2 bit `0x4`, f64) —
    /// the cell's cooldown pie (`ui/widgets.md` §4.2.1 (d)). Item LK1.
    pub cooldown_id: Option<i32>,
    pub cooldown_duration: Option<f64>,
    /// `_combatUse` — §3.15's code 3, the first of its three wield-on-use tests,
    /// and `ACCWeenieObject::BlocksUseOfShield`'s first two clauses
    /// (`world/inventory.md` §3.14.7).
    pub combat_use: Option<u8>,
    /// `_ammoType` — `AMMO_TYPE` (`types/appraisal.md`: 0 `AMMO_NONE`, 1 arrow,
    /// 2 bolt, 4 atlatl). Read by `BlocksUseOfShield`'s launcher clause and by
    /// `AutoWieldIsLegal`'s ammunition refusal (`world/inventory.md` §3.14.7),
    /// and by §3.14.5b's ready-band ammo blocker.
    pub ammo_type: Option<u16>,
    /// `_targetType` — an `ITEM_TYPE` mask. §3.15's post-switch action 2 reads it
    /// ("useable but **not target-useable**").
    pub target_type: Option<u32>,
    /// `_containerID` — who holds this item. Wins over everything in §3.7's
    /// three-way position-state test.
    pub container_id: Option<u32>,
    /// `_wielderID` — who wears or holds it. Names *who*, never *whether*.
    pub wielder_id: Option<u32>,
    /// `_valid_locations` — an `INVENTORY_LOC` mask of every slot it may occupy.
    /// Advisory: `location` is not always a subset of it.
    pub valid_locations: Option<u32>,
    /// `_location` — the `INVENTORY_LOC` slots it currently covers. This, not
    /// `wielder_id`, decides "wielded", and its `READY_SLOT_LOC` band decides whether
    /// the item is a model child or a costume change.
    pub location: Option<u32>,
    /// `_priority` — the paperdoll layering key.
    pub priority: Option<u32>,
    /// `_itemsCapacity` / `_containersCapacity` — two of the three inputs to
    /// `ACCWeenieObject::IsContainer` (§3.11); the third is a bit of `bitfield`.
    pub items_capacity: Option<u8>,
    pub containers_capacity: Option<u8>,
    /// `_value` — the item's worth. Rewritten by `0x0197 SetStackSize`
    /// (`messages-inbound.md` §3.8.3).
    pub value: Option<u32>,
    /// `_stackSize`. Rewritten by `0x0197`.
    pub stack_size: Option<u16>,
    /// `_maxStackSize` — the ceiling `0x0197` is filtered against; a message asking
    /// for more is **dropped**, and does not clear the send gate (§3.8.3).
    pub max_stack_size: Option<u16>,
    /// `_structure` / `_maxStructure` (header bits 0x400 / 0x800) — the item's
    /// condition. Retained now (they were consumed positionally) because
    /// `ui/widgets.md` §4.2's **structure bar** `0x10000348` is
    /// `_structure / _maxStructure` on the cell, and it shares its pixels with
    /// the capacity bar: a client that implements only the capacity rule puts a
    /// capacity bar on a damaged sword.
    pub structure: Option<u16>,
    pub max_structure: Option<u16>,
    /// `_spellID` (header bit `0x400000`, `messages-inbound.md` §3.7 row 25) — a caster
    /// item's built-in spell: the spell bar's endowment (`ui/panels.md` §6.4.2).
    pub spell_id: Option<u16>,
    /// `_iconOverlay` / `_iconUnderlay` (header bit 0x40000000 / header2 bit
    /// 0x1) — ICON DIDs the item system folds into the drawn icon
    /// (`ui/widgets.md` §4.2: `GetIcon` returns a pre-composited icon).
    pub icon_overlay: Option<u32>,
    pub icon_underlay: Option<u32>,
    /// `_material_type` (header bit `0x80000000`) — the `MaterialType` the salvage panel's
    /// `IsItemSuitable` reads (`ui/panels.md` §6.34.3, item SV1); absent reads 0 (`Reset`).
    pub material_type: Option<u32>,
    /// `_effects` (header bit 0x80, `UIEffects`) — the bitfield that picks the
    /// icon's outline colour (`ui/widgets.md` §4.2 `RenderIcons`).
    pub effects: Option<u32>,
    /// `_blipColor` (header bit 0x100000) — the SERVER's override of the radar
    /// blip colour, row 1 of `ui/panels.md` §6.9.2's ladder and the first thing
    /// after the UiHidden bail. 1…10 index the ten-colour palette; **anything
    /// else is `RadarDefault`**, so the value is carried verbatim.
    pub blip_color: Option<u8>,
    /// `_radar_enum` (header bit 0x800000) — `RadarEnum`.
    /// `ACCWeenieObject::InqShowableOnRadar` (§6.9.2's membership rule) admits
    /// only `ShowMovement (2)`, `ShowAttacking (3)` and `ShowAlways (4)`;
    /// `Undef (0)` and `ShowNever (1)` are never drawn.
    pub radar_enum: Option<u8>,
    /// `_monarch` (header bit 0x40) — the head of the object's allegiance.
    /// §6.9.2's shape ladder row 2 asks `ACCWeenieObject::IsAllegianceMember`.
    pub monarch: Option<u32>,
    /// `_pet_owner` (header2 bit 0x8) — `ui/panels.md` §6.1.2's arm 1 (`_pet_owner ≠
    /// 0` → `QueryHealth`) and `ObjectIsAttackable`'s pet test read it.
    pub pet_owner: Option<u32>,
    /// `_pscript` (header bit `0x8000000`, field 22) — the `PScriptType` a house
    /// object plays on a refused mover (`physics/collision.md` §3.16.2 / §3.16.7,
    /// item HB1): `0x98` on every retail house create.
    pub pscript: Option<u16>,
    /// Field 24 (`0x1000000`): `_workmanship`, a float — a salvage bag's average workmanship,
    /// an item's quality (item EXT14: the host combines bags by workmanship band).
    pub workmanship: Option<f32>,
    /// Field 23 (`0x200000`): `_burden`, a u16 (`messages-inbound.md` §3.7.5, the enum-name
    /// erratum: not VendorClassID). Item EXT33: a host reads it as the burden property.
    pub burden: Option<u16>,
    /// `house_owner_iid` (header bit `0x2000000`, field 26) — the owner of a
    /// house object; `CanMoveInto` admits everyone when it is 0 (§3.16.3).
    pub house_owner_iid: Option<u32>,
    /// `HouseRestrictions` (header bit `0x4000000`, field 27) — the house
    /// object's `RestrictionDB` as the create carries it (§3.16.2: *"a new DB,
    /// then its `UnPack`"*), the same structure `0x0248` later replaces.
    pub house_restrictions: Option<crate::interactevents::RestrictionDb>,
    /// `_hook_item_types` (header bit `0x20000000`) / `_hook_type` (`0x10000000`) — retained
    /// for `ACCWeenieObject::OnStatUpdated`'s Int ids 152 / 151 (`types/updates.md` §3.5.3,
    /// item OQ1), which write them.
    pub hook_item_types: Option<u32>,
    pub hook_type: Option<u16>,
}

impl PublicWeenieDesc {
    /// Decode-only, like the struct itself (§3.16.2 records why an encoder would
    /// need to replay each compressed id's short/long form). Crate-visible so the
    /// vendor stock view (`crate::vendor`) reads the same descriptor, not a copy.
    pub(crate) fn read(r: &mut Reader<'_>) -> Result<PublicWeenieDesc, CodecError> {
        let header = r.u32()?;
        let name = r.pstring()?;
        let wcid = packed_wcid(r)?;
        let icon_id = packed_did(r, did_base::ICON)?;
        let object_type = r.u32()?;
        let bitfield = r.u32()?;
        r.align4()?; // no-op in practice (§3.7.5), kept for fidelity
        let header2 = if bitfield & 0x0400_0000 != 0 {
            r.u32()?
        } else {
            0
        };

        // The optional tail, in the exact §3.7.5 parse order. Sizes are the wire
        // reads; consumed positionally, values not retained (M4+ owns meanings).
        let h = |bit: u32| header & bit != 0;
        let h2 = |bit: u32| header2 & bit != 0;
        let plural_name = if h(0x1) { Some(r.pstring()?) } else { None };
        let items_capacity = if h(0x2) { Some(r.u8()?) } else { None };
        let containers_capacity = if h(0x4) { Some(r.u8()?) } else { None };
        let ammo_type = if h(0x100) { Some(r.u16()?) } else { None };
        let value = if h(0x8) { Some(r.u32()?) } else { None };
        let useability = if h(0x10) { Some(r.u32()?) } else { None };
        let use_radius = if h(0x20) { Some(r.f32()?) } else { None };
        let target_type = if h(0x80000) { Some(r.u32()?) } else { None };
        // `UIEffects` — the icon-outline selector (`ui/widgets.md` §4.2:
        // `RenderIcons` swaps the icon's pure-white pixels for the
        // `UIEffectIcons` row `LowestSetBit(effects)+1`, 0x21 Default when 0).
        let effects = if h(0x80) { Some(r.u32()?) } else { None };
        let combat_use = if h(0x200) { Some(r.u8()?) } else { None };
        let structure = if h(0x400) { Some(r.u16()?) } else { None };
        let max_structure = if h(0x800) { Some(r.u16()?) } else { None };
        // §3.8.3: `0x0197 SetStackSize` writes `_stackSize` and `_value`, and applies
        // them only when `stack_size <= _maxStackSize` — so all three are retained
        // now, where the rest of the tail is still consumed positionally.
        let stack_size = if h(0x1000) { Some(r.u16()?) } else { None };
        let max_stack_size = if h(0x2000) { Some(r.u16()?) } else { None };
        // The five logical-tree fields (`world/inventory.md` §3.10/§3.12), read in the
        // §3.7.5 parse order like everything else -- note valid_locations precedes
        // location on the wire, which is the reverse of how §3.12 lists them.
        let container_id = if h(0x4000) { Some(r.u32()?) } else { None };
        let wielder_id = if h(0x8000) { Some(r.u32()?) } else { None };
        let valid_locations = if h(0x10000) { Some(r.u32()?) } else { None };
        let location = if h(0x20000) { Some(r.u32()?) } else { None };
        let priority = if h(0x40000) { Some(r.u32()?) } else { None };
        // §6.9.2's two radar bytes: retained now (they were consumed
        // positionally) because the blip table reads both — `blip_color` as
        // ladder row 1, `radar_enum` as the membership gate.
        let blip_color = if h(0x100000) { Some(r.u8()?) } else { None };
        let radar_enum = if h(0x800000) { Some(r.u8()?) } else { None };
        let pscript = if h(0x8000000) { Some(r.u16()?) } else { None };
        // workmanship (enum-name erratum: not RadarDistance) — retained (item EXT14).
        let workmanship = if h(0x1000000) { Some(r.f32()?) } else { None };
        // burden (enum-name erratum: not VendorClassID) — retained (item EXT33: a host reads it
        // as the item's burden property).
        let burden = if h(0x200000) { Some(r.u16()?) } else { None };
        let spell_id = if h(0x400000) { Some(r.u16()?) } else { None };
        let house_owner_iid = if h(0x2000000) { Some(r.u32()?) } else { None };
        // Field 27: `RestrictionDB` — `net/messages-inbound.md` §3.18.6's layout,
        // wire-confirmed on 114 `0x0248` and on every house create (A·R317).
        let house_restrictions = if h(0x4000000) {
            Some(crate::interactevents::RestrictionDb::read(r)?)
        } else {
            None
        };
        let hook_item_types = if h(0x20000000) { Some(r.u32()?) } else { None };
        let monarch = if h(0x40) { Some(r.u32()?) } else { None };
        let hook_type = if h(0x10000000) { Some(r.u16()?) } else { None };
        let icon_overlay = if h(0x40000000) {
            Some(packed_did(r, did_base::ICON)?)
        } else {
            None
        };
        let icon_underlay = if h2(0x1) {
            Some(packed_did(r, did_base::ICON)?)
        } else {
            None
        };
        let material_type = if h(0x80000000) { Some(r.u32()?) } else { None };
        let cooldown_id = if h2(0x2) { Some(r.u32()? as i32) } else { None };
        let cooldown_duration = if h2(0x4) {
            let lo = r.u32()? as u64;
            let hi = r.u32()? as u64;
            Some(f64::from_bits(lo | (hi << 32)))
        } else {
            None
        };
        let pet_owner = if h2(0x8) { Some(r.u32()?) } else { None };
        r.align4()?;
        Ok(PublicWeenieDesc {
            plural_name,
            header,
            header2,
            name,
            wcid,
            icon_id,
            object_type,
            bitfield,
            useability,
            use_radius,
            cooldown_id,
            cooldown_duration,
            combat_use,
            ammo_type,
            target_type,
            container_id,
            wielder_id,
            valid_locations,
            location,
            priority,
            items_capacity,
            containers_capacity,
            value,
            stack_size,
            max_stack_size,
            structure,
            max_structure,
            spell_id,
            icon_overlay,
            icon_underlay,
            material_type,
            effects,
            blip_color,
            radar_enum,
            monarch,
            pet_owner,
            pscript,
            workmanship,
            burden,
            house_owner_iid,
            house_restrictions,
            hook_item_types,
            hook_type,
        })
    }
}

// --- §3.7.6: PositionPack ---------------------------------------------------------

/// `PositionPack::UnPack` (§3.7.6). The quaternion flag bits mean "this component
/// is zero and omitted"; the four trailing u16 timestamps restore 4-alignment, so
/// there is no trailing align.
#[derive(Debug, Clone, PartialEq)]
pub struct PositionPack {
    pub flags: u32,
    pub objcell_id: u32,
    pub origin: [f32; 3],
    /// w, x, y, z — omitted components decoded as 0.0.
    pub quat: [f32; 4],
    pub velocity: Option<[f32; 3]>,
    pub placement_id: Option<u32>,
    /// `flags & 0x4` — grounded; flag only, no bytes.
    pub has_contact: bool,
    pub instance_ts: u16,
    pub position_ts: u16,
    pub teleport_ts: u16,
    pub force_position_ts: u16,
}

impl PositionPack {
    pub(crate) fn read(r: &mut Reader<'_>) -> Result<PositionPack, CodecError> {
        let flags = r.u32()?;
        let objcell_id = r.u32()?;
        let origin = [r.f32()?, r.f32()?, r.f32()?];
        let mut quat = [0.0f32; 4];
        for (i, omit_bit) in [(0usize, 0x08u32), (1, 0x10), (2, 0x20), (3, 0x40)] {
            if flags & omit_bit == 0 {
                quat[i] = r.f32()?;
            }
        }
        let velocity = if flags & 0x1 != 0 {
            Some([r.f32()?, r.f32()?, r.f32()?])
        } else {
            None
        };
        let placement_id = if flags & 0x2 != 0 {
            Some(r.u32()?)
        } else {
            None
        };
        Ok(PositionPack {
            flags,
            objcell_id,
            origin,
            quat,
            velocity,
            placement_id,
            has_contact: flags & 0x4 != 0,
            instance_ts: r.u16()?,
            position_ts: r.u16()?,
            teleport_ts: r.u16()?,
            force_position_ts: r.u16()?,
        })
    }
}

// --- world/inventory.md §3.1: the shared item-state timestamp tail --------------------

/// `PhysicsTimestampPack` (`world/inventory.md` §3.1) — the 4-byte object every
/// item-state event ends with.
///
/// **The two halves are not interchangeable.** `instance_ts` is
/// `PhysicsTimeStamp::INSTANCE_TS` (index 8) and gates *dispatch*; `kind_ts` is the
/// per-kind stamp — `POSITION_TS` (index 0) for `ParentEvent`/`PickupEvent`,
/// `STATE_TS` (index 2) for `SetState` — and gates the *mutation*. Each
/// `SmartBox::Handle*` compares the field at +0x04 (the first `u16`) against
/// `update_times[8]`, and nothing anywhere compares the second one against it.
///
/// The struct is 8 bytes in memory (a vtable at +0); the wire form is only the two
/// `u16`s, and the trailing align-4 is always a no-op because the pack starts aligned.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PhysicsTimestampPack {
    pub instance_ts: u16,
    pub kind_ts: u16,
}

impl PhysicsTimestampPack {
    fn read(r: &mut Reader<'_>) -> Result<PhysicsTimestampPack, CodecError> {
        let instance_ts = r.u16()?;
        let kind_ts = r.u16()?;
        r.align4()?; // a no-op: the pack always starts 4-aligned (§3.1)
        Ok(PhysicsTimestampPack {
            instance_ts,
            kind_ts,
        })
    }
}

// --- The messages -----------------------------------------------------------------

/// `ObjectCreate` (`0xF745`, §3.7.1): `{u32 gid, ObjDesc, PhysicsDesc,
/// PublicWeenieDesc}` — the appearance and, for the player's own create, the
/// placing position.
#[derive(Debug, Clone, PartialEq)]
pub struct ObjectCreate {
    pub gid: ObjectId,
    pub obj_desc: ObjDesc,
    pub physics: PhysicsDesc,
    pub weenie: PublicWeenieDesc,
}

/// One decoded q10 object message. Typed variants consumed their blob exactly;
/// [`ObjectMessage::Other`] is any *other switch opcode* with its payload opaque —
/// an opcode outside the switch is an error (§3.7.1). The create is boxed: its
/// three descs dwarf every other variant.
#[derive(Debug, Clone, PartialEq)]
pub enum ObjectMessage {
    ObjectCreate(Box<ObjectCreate>),
    /// `0xF746` — the "you are entering the world" signal (§3.7.1); payload is the
    /// player gid, 4 bytes exactly.
    PlayerCreate {
        gid: ObjectId,
    },
    /// `0xF748` — `{u32 gid, PositionPack}`.
    UpdatePosition {
        gid: ObjectId,
        pos: PositionPack,
    },
    /// `0xF7DB` — the identical payload to `ObjectCreate`: `HandleUpdateObject`
    /// tail-calls `HandleCreateObject` with an "is an update" flag
    /// (`world/inventory.md` §3.9). Retail sends 1,352 of them in 25 distinct sizes,
    /// which closes `messages-inbound.md` §5's "captures contain none".
    UpdateObject(Box<ObjectCreate>),
    /// `0xF749` — attach a child model to a parent (`world/inventory.md` §3.2).
    /// **24 bytes, always.**
    ///
    /// The order of the two ids is the trap: `parent_id` comes first and the
    /// **instance stamp belongs to the parent**, while `child_id` comes second and the
    /// position stamp belongs to the child. `location_id` is a `CSetup` holding-location
    /// key (a small integer), *not* an `INVENTORY_LOC` bitmask.
    ParentEvent {
        parent_id: ObjectId,
        child_id: ObjectId,
        location_id: u32,
        placement_id: u32,
        ts: PhysicsTimestampPack,
    },
    /// `0xF74A` — detach and leave the world (`world/inventory.md` §3.3).
    /// **12 bytes, always.**
    ///
    /// The name is misleading: this is "stop drawing this object in the world", not
    /// "an item entered somebody's pack". It touches nothing in the logical tree.
    PickupEvent {
        object_id: ObjectId,
        ts: PhysicsTimestampPack,
    },
    /// `0xF74B` — replace an object's `PhysicsState` (`world/inventory.md` §3.4).
    /// **16 bytes, always.** The word **replaces**; it is not a set/clear delta, and
    /// its `kind_ts` is the STATE stamp, not the POSITION one the other two use.
    SetState {
        object_id: ObjectId,
        state: u32,
        ts: PhysicsTimestampPack,
    },
    /// `0xF747` — destroy an object (`world/inventory.md` §3.5).
    ///
    /// **12 bytes on the wire and 10 to the client.** `DispatchSB_DeleteObject` reads
    /// the id and the `u16` straight off the cursor — no `PhysicsTimestampPack`, no
    /// align — so retail consumes 10, while every one of the 3,541,657 captured
    /// messages is 12 with a zero tail: the sender aligned, the receiver did not. This
    /// decoder accepts both lengths and reports the pad rather than demanding either,
    /// because holding the message to the client's own 10 would reject all of retail's
    /// traffic.
    ObjectDelete {
        object_id: ObjectId,
        instance_ts: u16,
        /// The two bytes the client never reads. Zero in every captured message.
        pad: u16,
    },
    /// `0xF625 ObjDescEvent` (`messages-inbound.md` §3.7.9) — **the only message
    /// that changes a live object's appearance without rebuilding the object**.
    /// Variable length, **minimum 16 bytes**.
    ///
    /// `ts.kind_ts` is `OBJDESC_TS` (index 7), a stamp no other message in this
    /// family uses; it is gated **strictly newer**, so a server that re-sends the
    /// same one changes nothing.
    ObjDescEvent {
        gid: ObjectId,
        desc: ObjDesc,
        ts: PhysicsTimestampPack,
    },
    /// `0xF74E VectorUpdate` (§3.7.10) — the server pushing a linear and angular
    /// velocity directly, with no motion and no `MovementManager`. **36 bytes,
    /// always**: `Vector3::UnPack` adds no padding of its own and the trailing
    /// align is a no-op at 36.
    ///
    /// `ts.kind_ts` is `VECTOR_TS` (index 3) — a different clock from §3.10's
    /// `MOVEMENT_TS`.
    VectorUpdate {
        gid: ObjectId,
        velocity: [f32; 3],
        omega: [f32; 3],
        ts: PhysicsTimestampPack,
    },
    Other {
        opcode: u32,
        payload: Vec<u8>,
    },
}

/// §3.7.9: the shortest legal `0xF625` — opcode, gid, an ObjDesc whose three
/// counts are all zero (four bytes, already aligned), and the timestamp pack.
/// A blob under this is refused rather than parsed.
pub const OBJ_DESC_EVENT_MIN_LEN: usize = 16;

/// §3.7.10: `0xF74E` is this length or it is not a `0xF74E`. Every one of the
/// 394,077 retail and 301 private captured messages is exactly 36 bytes.
pub const VECTOR_UPDATE_LEN: usize = 36;

impl ObjectMessage {
    /// Decode one complete reassembled q10 blob: `{u32 opcode, payload}`.
    pub fn decode(msg: &[u8]) -> Result<ObjectMessage, CodecError> {
        let mut r = Reader::new(msg);
        let op = r.u32()?;
        match op {
            opcode::OBJECT_CREATE => {
                let gid = ObjectId(r.u32()?);
                let obj_desc = ObjDesc::read(&mut r)?;
                let physics = PhysicsDesc::read(&mut r)?;
                let weenie = PublicWeenieDesc::read(&mut r)?;
                r.finish()?;
                Ok(ObjectMessage::ObjectCreate(Box::new(ObjectCreate {
                    gid,
                    obj_desc,
                    physics,
                    weenie,
                })))
            }
            opcode::PLAYER_CREATE => {
                let gid = ObjectId(r.u32()?);
                r.finish()?;
                Ok(ObjectMessage::PlayerCreate { gid })
            }
            opcode::UPDATE_POSITION => {
                let gid = ObjectId(r.u32()?);
                let pos = PositionPack::read(&mut r)?;
                r.finish()?;
                Ok(ObjectMessage::UpdatePosition { gid, pos })
            }
            opcode::UPDATE_OBJECT => {
                // §3.9: literally the same handler, so literally the same payload.
                let gid = ObjectId(r.u32()?);
                let obj_desc = ObjDesc::read(&mut r)?;
                let physics = PhysicsDesc::read(&mut r)?;
                let weenie = PublicWeenieDesc::read(&mut r)?;
                r.finish()?;
                Ok(ObjectMessage::UpdateObject(Box::new(ObjectCreate {
                    gid,
                    obj_desc,
                    physics,
                    weenie,
                })))
            }
            opcode::PARENT_EVENT => {
                let parent_id = ObjectId(r.u32()?);
                let child_id = ObjectId(r.u32()?);
                let location_id = r.u32()?;
                let placement_id = r.u32()?;
                let ts = PhysicsTimestampPack::read(&mut r)?;
                r.finish()?;
                Ok(ObjectMessage::ParentEvent {
                    parent_id,
                    child_id,
                    location_id,
                    placement_id,
                    ts,
                })
            }
            opcode::PICKUP_EVENT => {
                let object_id = ObjectId(r.u32()?);
                let ts = PhysicsTimestampPack::read(&mut r)?;
                r.finish()?;
                Ok(ObjectMessage::PickupEvent { object_id, ts })
            }
            opcode::SET_STATE => {
                let object_id = ObjectId(r.u32()?);
                let state = r.u32()?;
                let ts = PhysicsTimestampPack::read(&mut r)?;
                r.finish()?;
                Ok(ObjectMessage::SetState {
                    object_id,
                    state,
                    ts,
                })
            }
            opcode::OBJECT_DELETE => {
                let object_id = ObjectId(r.u32()?);
                let instance_ts = r.u16()?;
                // §3.5: the client stops here at 10 bytes; the sender writes 12. Take
                // the pad when it is there so the message still consumes exactly, and
                // hand it to the caller to gate.
                let pad = if r.remaining() == 2 { r.u16()? } else { 0 };
                r.finish()?;
                Ok(ObjectMessage::ObjectDelete {
                    object_id,
                    instance_ts,
                    pad,
                })
            }
            opcode::OBJ_DESC_EVENT => {
                // §3.7.9's first step, said as a length and not as a cursor
                // failure: "refuse a blob under 16 bytes". An ObjDesc whose three
                // counts are zero is four bytes and already aligned, so anything
                // shorter cannot carry one.
                if msg.len() < OBJ_DESC_EVENT_MIN_LEN {
                    return Err(CodecError::Truncated {
                        at: msg.len(),
                        need: OBJ_DESC_EVENT_MIN_LEN - msg.len(),
                        have: 0,
                    });
                }
                let gid = ObjectId(r.u32()?);
                // The version-byte gate is inside `ObjDesc::read`: a version that
                // is not 0x11 drops the WHOLE message (§3.7.9), which is what an
                // error out of here does.
                let desc = ObjDesc::read(&mut r)?;
                let ts = PhysicsTimestampPack::read(&mut r)?;
                r.finish()?;
                Ok(ObjectMessage::ObjDescEvent { gid, desc, ts })
            }
            opcode::VECTOR_UPDATE => {
                // §3.7.10: fixed at 36, so the length is a gate and not an
                // outcome. `r.finish()` would catch a long blob and the cursor a
                // short one; stating it here makes the law readable and makes a
                // 36-byte-only claim testable in one place.
                if msg.len() < VECTOR_UPDATE_LEN {
                    return Err(CodecError::Truncated {
                        at: msg.len(),
                        need: VECTOR_UPDATE_LEN - msg.len(),
                        have: 0,
                    });
                }
                if msg.len() > VECTOR_UPDATE_LEN {
                    return Err(CodecError::TrailingBytes {
                        n: msg.len() - VECTOR_UPDATE_LEN,
                    });
                }
                let gid = ObjectId(r.u32()?);
                let velocity = [r.f32()?, r.f32()?, r.f32()?];
                let omega = [r.f32()?, r.f32()?, r.f32()?];
                let ts = PhysicsTimestampPack::read(&mut r)?;
                r.finish()?;
                Ok(ObjectMessage::VectorUpdate {
                    gid,
                    velocity,
                    omega,
                    ts,
                })
            }
            op if is_object_opcode(op) => Ok(ObjectMessage::Other {
                opcode: op,
                payload: r.rest().to_vec(),
            }),
            op => Err(CodecError::UnknownObjectOpcode { opcode: op }),
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn force_objdesc_is_the_bare_eight_byte_request_of_section_3_18() {
        // `messages-outbound.md` §3.18 / §6Q: every one of 935,997 captured
        // requests is exactly 8 bytes — opcode then id, nothing else.
        let b = super::force_objdesc(ac_types::ObjectId(0x8000_1234));
        assert_eq!(b, [0xEA, 0xF6, 0x00, 0x00, 0x34, 0x12, 0x00, 0x80]);
        assert_eq!(super::FORCE_OBJDESC_QUEUE, 2);
    }

    use super::*;
    use crate::wire::Writer;

    #[test]
    fn packed_did_short_and_long_forms() {
        // Short: v < 0x8000 → v + base. Long: bit 15 set → 0x3FFF-masked high word.
        let buf = [0x7E, 0x00];
        let mut r = Reader::new(&buf);
        assert_eq!(packed_did(&mut r, did_base::PALETTE).unwrap(), 0x0400_007E);
        // v = 0xC123 (bit15 + high 0x0123 after 0x3FFF mask), lo = 0x4567.
        let buf = [0x23, 0xC1, 0x67, 0x45];
        let mut r = Reader::new(&buf);
        assert_eq!(
            packed_did(&mut r, did_base::GFX_OBJ).unwrap(),
            0x0123_4567 + 0x0100_0000
        );
    }

    #[test]
    fn packed_wcid_uses_the_wider_mask() {
        // The same long-form bytes must decode differently from packed_did: 0x7FFF
        // keeps bit 14 of the high word, 0x3FFF drops it.
        let buf = [0x00, 0xC0, 0x01, 0x00]; // v=0xC000, lo=1
        let mut r = Reader::new(&buf);
        assert_eq!(packed_wcid(&mut r).unwrap(), 0x4000_0001);
        let mut r = Reader::new(&buf);
        assert_eq!(packed_did(&mut r, 0).unwrap(), 0x0000_0001);
    }

    #[test]
    fn player_create_is_gid_only() {
        let mut w = Writer::new();
        w.u32(opcode::PLAYER_CREATE);
        w.u32(0x5006_17A0);
        let msg = w.into_inner();
        assert_eq!(msg.len(), 8, "§3.7.1: PlayerCreate is 8 bytes total");
        assert_eq!(
            ObjectMessage::decode(&msg).unwrap(),
            ObjectMessage::PlayerCreate {
                gid: ObjectId(0x5006_17A0)
            }
        );
        // Trailing bytes are an error (payload is 4 bytes exactly).
        let mut long = msg;
        long.extend_from_slice(&[0; 4]);
        assert!(matches!(
            ObjectMessage::decode(&long),
            Err(CodecError::TrailingBytes { .. })
        ));
    }

    #[test]
    fn non_switch_opcode_is_an_error_not_other() {
        let mut w = Writer::new();
        w.u32(0xF658); // CharacterSet — a q9 opcode, not in the q10 switch
        assert_eq!(
            ObjectMessage::decode(&w.into_inner()),
            Err(CodecError::UnknownObjectOpcode { opcode: 0xF658 })
        );
    }

    #[test]
    fn switch_opcodes_without_typed_decode_come_back_opaque() {
        // `SoundEvent` is still one of `messages-inbound.md` §5's open follow-ups.
        // (`PickupEvent` used to stand in here; `world/inventory.md` specced it, so it
        // decodes typed now -- see `item_state_events_decode_at_their_fixed_sizes`.
        // `VectorUpdate` stood here until A·R101 specced it as §3.7.10.)
        let mut w = Writer::new();
        w.u32(opcode::SOUND_EVENT);
        w.bytes(&[1, 2, 3, 4, 5, 6, 7, 8]);
        assert_eq!(
            ObjectMessage::decode(&w.into_inner()).unwrap(),
            ObjectMessage::Other {
                opcode: opcode::SOUND_EVENT,
                payload: vec![1, 2, 3, 4, 5, 6, 7, 8]
            }
        );
    }

    /// §3.7.9: `{u32 gid, ObjDesc, PhysicsTimestampPack}`, minimum 16 bytes, and
    /// the two stamps are **not** interchangeable — `ts2` is `OBJDESC_TS`.
    #[test]
    fn obj_desc_event_is_variable_with_a_sixteen_byte_floor() {
        // The floor: an ObjDesc whose three counts are zero.
        let empty = ObjDesc::default();
        let msg = obj_desc_event(
            ObjectId(0x5000_1234),
            &empty,
            PhysicsTimestampPack {
                instance_ts: 0x0102,
                kind_ts: 0x0304,
            },
        )
        .unwrap();
        assert_eq!(
            msg.len(),
            OBJ_DESC_EVENT_MIN_LEN,
            "§3.7.9: minimum 16 bytes"
        );
        assert_eq!(
            ObjectMessage::decode(&msg).unwrap(),
            ObjectMessage::ObjDescEvent {
                gid: ObjectId(0x5000_1234),
                desc: empty,
                ts: PhysicsTimestampPack {
                    instance_ts: 0x0102,
                    kind_ts: 0x0304,
                },
            }
        );
        // One byte short of the floor is refused as a length, not parsed.
        assert!(matches!(
            ObjectMessage::decode(&msg[..15]),
            Err(CodecError::Truncated { .. })
        ));

        // A real one: a palette chain, a texture retarget and a part swap, with a
        // DID in [0x4000, 0x7FFF] -- the band where the encoder and the decoder
        // disagree if the writer mirrors the reader.
        let desc = ObjDesc {
            palette_id: Some(did_base::PALETTE + 0x0067),
            subpalettes: vec![Subpalette {
                sub_id: did_base::PALETTE + 0x5000,
                offset: 0x18,
                numcolors: 0x08,
            }],
            tm_changes: vec![TextureMapChange {
                part_index: 3,
                old_tex_id: did_base::SURFACE_TEXTURE + 0x1234,
                new_tex_id: did_base::SURFACE_TEXTURE + 0x4321,
            }],
            ap_changes: vec![AnimPartChange {
                part_index: 9,
                part_id: did_base::GFX_OBJ + 0x0002_ABCD,
            }],
        };
        let ts = PhysicsTimestampPack {
            instance_ts: 7,
            kind_ts: 9,
        };
        let msg = obj_desc_event(ObjectId(0x5000_0001), &desc, ts).unwrap();
        assert_eq!(msg.len() % 4, 0, "the ObjDesc pads to 4 before the stamps");
        assert_eq!(
            ObjectMessage::decode(&msg).unwrap(),
            ObjectMessage::ObjDescEvent {
                gid: ObjectId(0x5000_0001),
                desc: desc.clone(),
                ts,
            }
        );
        // And the whole blob re-encodes byte-exact from the parsed fields, which
        // is the property §3.7.9 proved over all 90,221 captured messages.
        let ObjectMessage::ObjDescEvent {
            gid,
            desc: back,
            ts: ts_back,
        } = ObjectMessage::decode(&msg).unwrap()
        else {
            panic!("decoded as something else");
        };
        assert_eq!(obj_desc_event(gid, &back, ts_back).unwrap(), msg);
    }

    /// The §3.7.9 note that cost the RE lane ~58 % of its re-encodes: the
    /// encoder's short-form ceiling is `0x3FFF`, **not** the decoder's `0x8000`.
    #[test]
    fn the_packed_did_encoder_is_not_the_decoders_mirror() {
        // 0x4000 is short-form-legal to the DECODER (bit 15 clear) and long-form
        // to the ENCODER. A writer that mirrors the reader emits two bytes here
        // and differs from the server.
        let mut w = Writer::new();
        put_packed_did(&mut w, did_base::PALETTE + 0x4000, did_base::PALETTE).unwrap();
        let long = w.into_inner();
        assert_eq!(long, vec![0x00, 0x80, 0x00, 0x40], "0x4000 goes LONG");
        let mut r = Reader::new(&long);
        assert_eq!(
            packed_did(&mut r, did_base::PALETTE).unwrap(),
            did_base::PALETTE + 0x4000
        );

        // 0x3FFF is the last short one.
        let mut w = Writer::new();
        put_packed_did(&mut w, did_base::PALETTE + 0x3FFF, did_base::PALETTE).unwrap();
        assert_eq!(w.into_inner(), vec![0xFF, 0x3F]);

        // Above 0x3FFF_FFFF the encoder writes nothing and fails.
        let mut w = Writer::new();
        assert!(put_packed_did(&mut w, 0x4000_0000, 0).is_err());

        // Retail's `value == 0` case: emits r = 0, which reads back as `base`.
        // Byte-faithful, deliberately not round-trip-exact.
        let mut w = Writer::new();
        put_packed_did(&mut w, 0, did_base::GFX_OBJ).unwrap();
        let z = w.into_inner();
        assert_eq!(z, vec![0x00, 0x00]);
        let mut r = Reader::new(&z);
        assert_eq!(
            packed_did(&mut r, did_base::GFX_OBJ).unwrap(),
            did_base::GFX_OBJ
        );
    }

    /// §3.7.10: 36 bytes, always. Two `Vector3`s packed tight, then the stamps.
    #[test]
    fn vector_update_is_thirty_six_bytes_always() {
        let ts = PhysicsTimestampPack {
            instance_ts: 0x1111,
            kind_ts: 0x2222,
        };
        let msg = vector_update(
            ObjectId(0x5000_0007),
            [1.5, -2.0, 0.25],
            [0.0, 0.0, 3.0],
            ts,
        );
        assert_eq!(msg.len(), VECTOR_UPDATE_LEN);
        assert_eq!(
            ObjectMessage::decode(&msg).unwrap(),
            ObjectMessage::VectorUpdate {
                gid: ObjectId(0x5000_0007),
                velocity: [1.5, -2.0, 0.25],
                omega: [0.0, 0.0, 3.0],
                ts,
            }
        );
        // Neither a byte short nor a byte long is a VectorUpdate.
        assert!(matches!(
            ObjectMessage::decode(&msg[..35]),
            Err(CodecError::Truncated { .. })
        ));
        let mut long = msg.to_vec();
        long.push(0);
        assert!(matches!(
            ObjectMessage::decode(&long),
            Err(CodecError::TrailingBytes { n: 1 })
        ));
    }

    /// §3.7.10's control, in the small: the two parses **discriminate**. Running
    /// the variable-length ObjDesc framing over a `0xF74E` body and the fixed
    /// 36-byte framing over a `0xF625` body must both fail, or "they all parse"
    /// is a tautology rather than a result.
    #[test]
    fn the_two_framings_discriminate() {
        let ts = PhysicsTimestampPack {
            instance_ts: 3,
            kind_ts: 4,
        };
        let vec_body = vector_update(ObjectId(1), [1.0, 2.0, 3.0], [0.0; 3], ts);
        // Re-label the 36-byte body as an ObjDescEvent: the ObjDesc version byte
        // is the low byte of the velocity's first float and is not 0x11.
        let mut relabelled = vec_body.to_vec();
        relabelled[..4].copy_from_slice(&opcode::OBJ_DESC_EVENT.to_le_bytes());
        assert!(ObjectMessage::decode(&relabelled).is_err());

        // And a 16-byte ObjDescEvent re-labelled 0xF74E is refused on length.
        let od = obj_desc_event(ObjectId(1), &ObjDesc::default(), ts).unwrap();
        let mut relabelled = od.clone();
        relabelled[..4].copy_from_slice(&opcode::VECTOR_UPDATE.to_le_bytes());
        assert!(matches!(
            ObjectMessage::decode(&relabelled),
            Err(CodecError::Truncated { .. })
        ));
    }

    /// `world/inventory.md` §3.2-§3.5: three fixed sizes, one shared 4-byte tail whose
    /// halves are **not** interchangeable, and a delete that is 12 on the wire and 10
    /// to the client.
    #[test]
    fn item_state_events_decode_at_their_fixed_sizes() {
        let mut w = Writer::new();
        w.u32(opcode::PARENT_EVENT);
        w.u32(0x5000_0001); // parent FIRST -- the trap (§3.2)
        w.u32(0x5000_0002); // child second
        w.u32(2); // location_id: LeftHand
        w.u32(3); // placement_id: the value §4 says location 2 always carries
        w.u16(0x1111); // ts1 = the PARENT's instance stamp
        w.u16(0x2222); // ts2 = the CHILD's position stamp
        let msg = w.into_inner();
        assert_eq!(msg.len(), 24, "§3.2: 24 bytes, always");
        assert_eq!(
            ObjectMessage::decode(&msg).unwrap(),
            ObjectMessage::ParentEvent {
                parent_id: ObjectId(0x5000_0001),
                child_id: ObjectId(0x5000_0002),
                location_id: 2,
                placement_id: 3,
                ts: PhysicsTimestampPack {
                    instance_ts: 0x1111,
                    kind_ts: 0x2222,
                },
            }
        );

        let mut w = Writer::new();
        w.u32(opcode::PICKUP_EVENT);
        w.u32(0x5000_0003);
        w.u16(0x0A0A);
        w.u16(0x0B0B);
        let msg = w.into_inner();
        assert_eq!(msg.len(), 12, "§3.3: 12 bytes, always");
        assert_eq!(
            ObjectMessage::decode(&msg).unwrap(),
            ObjectMessage::PickupEvent {
                object_id: ObjectId(0x5000_0003),
                ts: PhysicsTimestampPack {
                    instance_ts: 0x0A0A,
                    kind_ts: 0x0B0B,
                },
            }
        );

        let mut w = Writer::new();
        w.u32(opcode::SET_STATE);
        w.u32(0x5000_0004);
        w.u32(0x0000_4020); // HIDDEN_PS | NODRAW_PS -- a whole word, not a delta
        w.u16(0x0C0C);
        w.u16(0x0D0D); // the STATE stamp here, not POSITION
        let msg = w.into_inner();
        assert_eq!(msg.len(), 16, "§3.4: 16 bytes, always");
        assert_eq!(
            ObjectMessage::decode(&msg).unwrap(),
            ObjectMessage::SetState {
                object_id: ObjectId(0x5000_0004),
                state: 0x0000_4020,
                ts: PhysicsTimestampPack {
                    instance_ts: 0x0C0C,
                    kind_ts: 0x0D0D,
                },
            }
        );

        // Trailing bytes are still an error: the sizes are fixed.
        let mut long = msg;
        long.extend_from_slice(&[0; 4]);
        assert!(matches!(
            ObjectMessage::decode(&long),
            Err(CodecError::TrailingBytes { .. })
        ));
    }

    /// §3.5: the sender aligns to 12, the receiver reads 10. Both must decode, and the
    /// pad must reach the caller so it can be gated (every captured one is zero).
    #[test]
    fn object_delete_accepts_both_the_wire_size_and_the_clients_own() {
        let mut w = Writer::new();
        w.u32(opcode::OBJECT_DELETE);
        w.u32(0x5000_0005);
        w.u16(0x1234);
        let short = w.into_inner();
        assert_eq!(short.len(), 10);
        let mut wire = short.clone();
        wire.extend_from_slice(&[0, 0]);
        assert_eq!(wire.len(), 12);
        let want = ObjectMessage::ObjectDelete {
            object_id: ObjectId(0x5000_0005),
            instance_ts: 0x1234,
            pad: 0,
        };
        assert_eq!(ObjectMessage::decode(&short).unwrap(), want);
        assert_eq!(ObjectMessage::decode(&wire).unwrap(), want);
        // A non-zero pad decodes and is reported rather than refused -- the parity
        // check is what asserts retail never sends one.
        let mut dirty = short;
        dirty.extend_from_slice(&[1, 0]);
        assert_eq!(
            ObjectMessage::decode(&dirty).unwrap(),
            ObjectMessage::ObjectDelete {
                object_id: ObjectId(0x5000_0005),
                instance_ts: 0x1234,
                pad: 1,
            }
        );
    }

    /// A synthetic minimal ObjectCreate: empty ObjDesc, PhysicsDesc with only
    /// POSITION + CSETUP, minimal PWD.
    fn minimal_create(gid: u32, name: &str, pos: Position) -> Vec<u8> {
        let mut w = Writer::new();
        w.u32(opcode::OBJECT_CREATE);
        w.u32(gid);
        // ObjDesc: version 0x11, zero counts, align4.
        w.u8(0x11);
        w.u8(0);
        w.u8(0);
        w.u8(0);
        // PhysicsDesc: flags = POSITION | CSETUP, state, pos, setup_id, 9 ts, align.
        w.u32(physics_flags::POSITION | physics_flags::CSETUP);
        w.u32(0x400); // GRAVITY_PS
        w.u32(pos.objcell_id);
        for v in pos.origin {
            w.f32(v);
        }
        for v in pos.quat {
            w.f32(v);
        }
        w.u32(0x0200_0001); // setup_id
        for i in 0..9u16 {
            w.u16(i);
        }
        w.align4();
        // PWD: header 0, name, wcid 1 (short), icon (short), type, bitfield 0.
        w.u32(0);
        w.pstring(&PString::new(name));
        w.u16(1); // wcid short form
        w.u16(0x0064); // icon short form
        w.u32(0x10); // ITEM_TYPE creature
        w.u32(0);
        w.align4();
        w.into_inner()
    }

    #[test]
    fn object_create_minimal_roundtrip() {
        let pos = Position {
            objcell_id: 0x00E6_041D,
            origin: [191.94, 4.51, 0.005],
            quat: [-0.962, 0.0, 0.0, -0.2732],
        };
        let msg = minimal_create(0x5006_17A0, "Validus", pos);
        match ObjectMessage::decode(&msg).unwrap() {
            ObjectMessage::ObjectCreate(oc) => {
                assert_eq!(oc.gid, ObjectId(0x5006_17A0));
                assert_eq!(oc.obj_desc.palette_id, None);
                assert_eq!(oc.physics.pos, Some(pos));
                assert_eq!(oc.physics.setup_id, Some(0x0200_0001));
                assert_eq!(oc.physics.timestamps[8], 8);
                assert_eq!(oc.weenie.name.text(), "Validus");
                assert_eq!(oc.weenie.wcid, 1);
                assert_eq!(oc.weenie.icon_id, 0x0600_0064);
                assert_eq!(oc.weenie.object_type, 0x10);
            }
            other => panic!("decoded {other:?}"),
        }
    }

    #[test]
    fn object_create_bad_objdesc_version_errors() {
        let pos = Position {
            objcell_id: 1,
            origin: [0.0; 3],
            quat: [1.0, 0.0, 0.0, 0.0],
        };
        let mut msg = minimal_create(1, "x", pos);
        msg[8] = 0x12; // ObjDesc version byte
        assert_eq!(
            ObjectMessage::decode(&msg),
            Err(CodecError::BadObjDescVersion { got: 0x12 })
        );
    }

    #[test]
    fn movement_takes_precedence_over_animframe_and_empty_movement_has_no_tail() {
        // MOVEMENT with len 0: nothing follows the length (§3.7.4 row 3).
        let mut w = Writer::new();
        w.u32(opcode::OBJECT_CREATE);
        w.u32(7);
        w.u8(0x11);
        w.u8(0);
        w.u8(0);
        w.u8(0);
        w.u32(physics_flags::MOVEMENT | physics_flags::ANIMFRAME_ID);
        w.u32(0);
        w.u32(0); // movement len 0 → no bytes, no autonomous, and no animframe_id
        for _ in 0..9u16 {
            w.u16(0);
        }
        w.align4();
        w.u32(0);
        w.pstring(&PString::new("m"));
        w.u16(2);
        w.u16(1);
        w.u32(0x10);
        w.u32(0);
        w.align4();
        let msg = w.into_inner();
        match ObjectMessage::decode(&msg).unwrap() {
            ObjectMessage::ObjectCreate(oc) => {
                assert_eq!(oc.physics.movement, None);
                assert_eq!(oc.physics.animframe_id, None);
                assert_eq!(oc.physics.pos, None);
            }
            other => panic!("decoded {other:?}"),
        }
    }

    #[test]
    fn update_position_full_quat_and_zero_suppressed() {
        // Full quaternion: none of 0x08–0x40 set.
        let mut w = Writer::new();
        w.u32(opcode::UPDATE_POSITION);
        w.u32(0xC6A1_E0F0);
        w.u32(0x4); // flags: has_contact only
        w.u32(0x00E6_041D);
        for v in [10.0f32, 20.0, 30.0] {
            w.f32(v);
        }
        for v in [0.5f32, -0.5, 0.5, -0.5] {
            w.f32(v);
        }
        for t in [1u16, 2, 3, 4] {
            w.u16(t);
        }
        let msg = w.into_inner();
        match ObjectMessage::decode(&msg).unwrap() {
            ObjectMessage::UpdatePosition { gid, pos } => {
                assert_eq!(gid, ObjectId(0xC6A1_E0F0));
                assert_eq!(pos.quat, [0.5, -0.5, 0.5, -0.5]);
                assert!(pos.has_contact);
                assert_eq!(pos.velocity, None);
                assert_eq!(
                    (
                        pos.instance_ts,
                        pos.position_ts,
                        pos.teleport_ts,
                        pos.force_position_ts
                    ),
                    (1, 2, 3, 4)
                );
            }
            other => panic!("decoded {other:?}"),
        }

        // qx/qy/qz omitted (0x10|0x20|0x40): only w on the wire, rest decode 0.
        let mut w = Writer::new();
        w.u32(opcode::UPDATE_POSITION);
        w.u32(1);
        w.u32(0x10 | 0x20 | 0x40);
        w.u32(0x1234_0001);
        for v in [1.0f32, 2.0, 3.0] {
            w.f32(v);
        }
        w.f32(1.0); // qw only
        for t in [0u16, 0, 0, 0] {
            w.u16(t);
        }
        let msg = w.into_inner();
        match ObjectMessage::decode(&msg).unwrap() {
            ObjectMessage::UpdatePosition { pos, .. } => {
                assert_eq!(pos.quat, [1.0, 0.0, 0.0, 0.0]);
            }
            other => panic!("decoded {other:?}"),
        }
    }

    /// Field 27 decodes with §3.18.6's layout (A·R317 corrected the earlier "never
    /// set": every house create carries it) — item HB1. The pre-HB1 body of this
    /// test asserted the refusal.
    #[test]
    fn restriction_db_on_a_create_decodes() {
        let mut w = Writer::new();
        w.u32(opcode::OBJECT_CREATE);
        w.u32(7);
        w.u8(0x11);
        w.u8(0);
        w.u8(0);
        w.u8(0);
        w.u32(0); // PhysicsDesc: no flags
        w.u32(0);
        for _ in 0..9u16 {
            w.u16(0);
        }
        w.align4();
        // PWD header: PScript | HouseOwner | HouseRestrictions (fields 22, 26, 27).
        w.u32(0x0800_0000 | 0x0200_0000 | 0x0400_0000);
        w.pstring(&PString::new("h"));
        w.u16(2);
        w.u16(1);
        w.u32(0x10);
        w.u32(0);
        w.u16(0x98); // _pscript
        w.u32(0x5009_BAFF); // house_owner_iid
        w.u32(0x1000_0002); // RestrictionDB version
        w.u32(1); // _bitmask: open
        w.u32(0); // _monarch_iid
        w.u32(0x0008_0001); // table: 8 buckets, 1 entry
        w.u32(0x5000_0011);
        w.u32(1);
        // §3.7.5: "u8/u16 fields pack tight; one trailing align-4 ends the struct" —
        // the u16 `_pscript` leaves the descriptor 2 bytes short of a boundary.
        w.align4();
        let m = ObjectMessage::decode(&w.into_inner()).expect("decodes");
        let ObjectMessage::ObjectCreate(oc) = m else {
            panic!("a create");
        };
        assert_eq!(oc.weenie.pscript, Some(0x98));
        assert_eq!(oc.weenie.house_owner_iid, Some(0x5009_BAFF));
        let db = oc.weenie.house_restrictions.expect("field 27");
        assert_eq!(
            db.head,
            crate::interactevents::AccessHead::Versioned {
                version: 0x1000_0002,
                bitmask: 1,
                monarch: 0
            }
        );
        assert_eq!(db.entries, vec![(0x5000_0011, 1)]);
    }
}

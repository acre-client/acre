//! The inbound movement stream — one decoder, three carriers. Implemented from
//! `specs/physics/movement.md` §3.10 (with §3.3 for the `InterpretedMotionState` wire
//! form and §3.8 for `MovementParameters`).
//!
//! Everything the server says about how an object is moving funnels into
//! `MovementManager::unpack_movement`, reached through three different framings:
//!
//! | Carrier | Framing before the movement payload |
//! |---|---|
//! | `0xF74C` MovementEvent (q10) | `{u32 opcode, u32 gid, u16 instance_ts}` then `{u16 movement_ts, u16 server_control_ts, u8 autonomous}` + pad to 4 |
//! | ObjectCreate `PhysicsDesc.MOVEMENT` | the flag-3 byte string **is** the payload; the timestamps come from `PhysicsDesc.timestamps[1]/[5]` and `autonomous` from the trailing u32 |
//! | `0xF619` PositionAndMovement (q10) | `{u32 opcode, u32 gid, PositionPack}` then the same `{u16, u16, u8}` + pad header |
//!
//! Two traps this module encodes structurally:
//!
//! * **The IMS read order is not bit order** (§3.3/§4): all four command fields come
//!   before the three speeds. `RawMotionState`, in the same protocol, *is* strictly
//!   bit-ordered ([`crate::outbound::RawMotionState`]). Copying one reader onto the
//!   other breaks any state carrying both a speed and a later command.
//! * **Alignment is relative to the movement payload's base**, not the blob's. The
//!   payload is therefore decoded from its own slice, whose offset the carrier
//!   framing has already 4-aligned.
//!
//! Commands inside a payload are 16-bit packed indices (§3.2). They are kept as
//! indices here: resolving one to its full `u32` needs the per-build 412-entry
//! `command_ids` table, which lives in the retail image and which `movement.md` §3.2
//! records only by its invariant (`command_ids[i] & 0xFFFF == i`) and its cross-build
//! delta — not by its contents. `ac-physics::command::resolve_index` answers for the
//! commands the specs name; anything else is an RE-lane gap, logged in
//! `client/BACKLOG.md`, not a guess made here.

use crate::objects::PositionPack;
use crate::wire::{CodecError, Reader};

/// `movement_type` (§3.10). Any other value is rejected.
pub mod movement_type {
    pub const INTERPRETED_STATE: u8 = 0;
    pub const MOVE_TO_OBJECT: u8 = 6;
    pub const MOVE_TO_POSITION: u8 = 7;
    pub const TURN_TO_OBJECT: u8 = 8;
    pub const TURN_TO_HEADING: u8 = 9;
}

/// `motion_flags` (§3.10).
pub mod motion_flags {
    /// A sticky-object id follows the state (type 0 only).
    pub const STICKY: u8 = 0x1;
    pub const STANDING_LONGJUMP: u8 = 0x2;
}

/// One entry of a motion state's command list: `{u16 index, u16 stamp, f32 speed}`,
/// where stamp bit 15 is the autonomous flag (§3.3).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MotionItem {
    pub command_index: u16,
    /// The low 15 bits of the action stamp.
    pub stamp: u16,
    pub autonomous: bool,
    pub speed: f32,
}

impl MotionItem {
    fn read(r: &mut Reader<'_>) -> Result<MotionItem, CodecError> {
        let command_index = r.u16()?;
        let stamp_word = r.u16()?;
        Ok(MotionItem {
            command_index,
            stamp: stamp_word & 0x7FFF,
            autonomous: stamp_word & 0x8000 != 0,
            speed: r.f32()?,
        })
    }
}

/// `InterpretedMotionState` in its wire form (§3.3). Absent fields carry their
/// documented defaults, which is what the presence bits mean; the raw bits are kept so
/// a caller can tell "explicitly 1.0" from "omitted".
#[derive(Debug, Clone, PartialEq)]
pub struct InterpretedMotionStateWire {
    pub bits: u32,
    /// Packed index; `None` = the default style `0x8000003D`.
    pub style_index: Option<u16>,
    /// Packed index; `None` = the default forward command `Ready`.
    pub forward_index: Option<u16>,
    /// Packed index; `None` = 0 (no sidestep).
    pub sidestep_index: Option<u16>,
    /// Packed index; `None` = 0 (no turn).
    pub turn_index: Option<u16>,
    pub forward_speed: Option<f32>,
    pub sidestep_speed: Option<f32>,
    pub turn_speed: Option<f32>,
    pub commands: Vec<MotionItem>,
}

impl InterpretedMotionStateWire {
    pub const DEFAULT_SPEED: f32 = 1.0;

    fn read(r: &mut Reader<'_>) -> Result<InterpretedMotionStateWire, CodecError> {
        let bits = r.u32()?;
        // Commands first, then speeds — NOT bit order (§3.3's gotcha).
        let style_index = (bits & 0x01 != 0).then(|| r.u16()).transpose()?;
        let forward_index = (bits & 0x02 != 0).then(|| r.u16()).transpose()?;
        let sidestep_index = (bits & 0x08 != 0).then(|| r.u16()).transpose()?;
        let turn_index = (bits & 0x20 != 0).then(|| r.u16()).transpose()?;
        let forward_speed = (bits & 0x04 != 0).then(|| r.f32()).transpose()?;
        let sidestep_speed = (bits & 0x10 != 0).then(|| r.f32()).transpose()?;
        let turn_speed = (bits & 0x40 != 0).then(|| r.f32()).transpose()?;
        let count = (bits >> 7) & 0x1F;
        let mut commands = Vec::with_capacity(count as usize);
        for _ in 0..count {
            commands.push(MotionItem::read(r)?);
        }
        // Pad the cursor to 4, relative to the movement-payload base (§3.3).
        r.align4()?;
        Ok(InterpretedMotionStateWire {
            bits,
            style_index,
            forward_index,
            sidestep_index,
            turn_index,
            forward_speed,
            sidestep_speed,
            turn_speed,
            commands,
        })
    }

    pub fn forward_speed_or_default(&self) -> f32 {
        self.forward_speed.unwrap_or(Self::DEFAULT_SPEED)
    }
    pub fn sidestep_speed_or_default(&self) -> f32 {
        self.sidestep_speed.unwrap_or(Self::DEFAULT_SPEED)
    }
    pub fn turn_speed_or_default(&self) -> f32 {
        self.turn_speed.unwrap_or(Self::DEFAULT_SPEED)
    }
}

/// `Position::UnPackOrigin` (§3.10): `{u32 objcell_id, 3×f32 origin}` — 16 bytes,
/// **no quaternion**.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PositionOrigin {
    pub objcell_id: u32,
    pub origin: [f32; 3],
}

impl PositionOrigin {
    fn read(r: &mut Reader<'_>) -> Result<PositionOrigin, CodecError> {
        Ok(PositionOrigin {
            objcell_id: r.u32()?,
            origin: [r.f32()?, r.f32()?, r.f32()?],
        })
    }
}

/// `MovementParameters::UnPackNet` (§3.10) — **two** wire forms. The MoveTo form
/// (types 6/7) is 28 bytes; the TurnTo form (types 8/9) is 12.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MovementParametersWire {
    pub bitfield: u32,
    pub distance_to_object: f32,
    pub min_distance: f32,
    pub fail_distance: f32,
    pub speed: f32,
    pub walk_run_threshhold: f32,
    pub desired_heading: f32,
}

impl MovementParametersWire {
    /// The 28-byte MoveTo form.
    fn read_move_to(r: &mut Reader<'_>) -> Result<MovementParametersWire, CodecError> {
        Ok(MovementParametersWire {
            bitfield: r.u32()?,
            distance_to_object: r.f32()?,
            min_distance: r.f32()?,
            fail_distance: r.f32()?,
            speed: r.f32()?,
            walk_run_threshhold: r.f32()?,
            desired_heading: r.f32()?,
        })
    }

    /// The 12-byte TurnTo form: everything else keeps its ctor default (§3.8).
    fn read_turn_to(r: &mut Reader<'_>) -> Result<MovementParametersWire, CodecError> {
        let bitfield = r.u32()?;
        let speed = r.f32()?;
        let desired_heading = r.f32()?;
        Ok(MovementParametersWire {
            bitfield,
            distance_to_object: 0.6,
            min_distance: 0.0,
            fail_distance: f32::MAX,
            speed,
            walk_run_threshhold: 15.0,
            desired_heading,
        })
    }
}

/// The per-type body of a movement payload (§3.10).
#[derive(Debug, Clone, PartialEq)]
pub enum MovementBody {
    InterpretedState {
        state: InterpretedMotionStateWire,
        /// Present iff [`motion_flags::STICKY`].
        sticky_gid: Option<u32>,
    },
    MoveToObject {
        target_gid: u32,
        target: PositionOrigin,
        params: MovementParametersWire,
        /// The **mover's** run rate — how NPC speeds reach the client (§3.10).
        my_run_rate: f32,
    },
    MoveToPosition {
        target: PositionOrigin,
        params: MovementParametersWire,
        my_run_rate: f32,
    },
    TurnToObject {
        target_gid: u32,
        desired_heading: f32,
        params: MovementParametersWire,
    },
    TurnToHeading {
        params: MovementParametersWire,
    },
}

/// A decoded movement payload: the `{u8 type, u8 flags, u16 style}` header and its
/// body (§3.10).
#[derive(Debug, Clone, PartialEq)]
pub struct MovementPayload {
    pub movement_type: u8,
    pub flags: u8,
    /// Packed index of the style command (must resolve to a style-classed command).
    pub style_index: u16,
    pub body: MovementBody,
}

impl MovementPayload {
    pub fn standing_longjump(&self) -> bool {
        self.flags & motion_flags::STANDING_LONGJUMP != 0
    }

    /// Decode a movement payload from **its own base** — the slice must start exactly
    /// at the payload, because its internal `align4` is base-relative (§3.3).
    ///
    /// The payload must be consumed exactly: a movement blob carries nothing after it.
    pub fn decode(payload: &[u8]) -> Result<MovementPayload, CodecError> {
        let mut r = Reader::new(payload);
        let out = MovementPayload::read(&mut r)?;
        r.finish()?;
        Ok(out)
    }

    fn read(r: &mut Reader<'_>) -> Result<MovementPayload, CodecError> {
        let movement_type = r.u8()?;
        let flags = r.u8()?;
        let style_index = r.u16()?;
        let body = match movement_type {
            movement_type::INTERPRETED_STATE => {
                let state = InterpretedMotionStateWire::read(r)?;
                let sticky_gid = (flags & motion_flags::STICKY != 0)
                    .then(|| r.u32())
                    .transpose()?;
                MovementBody::InterpretedState { state, sticky_gid }
            }
            movement_type::MOVE_TO_OBJECT => MovementBody::MoveToObject {
                target_gid: r.u32()?,
                target: PositionOrigin::read(r)?,
                params: MovementParametersWire::read_move_to(r)?,
                my_run_rate: r.f32()?,
            },
            movement_type::MOVE_TO_POSITION => MovementBody::MoveToPosition {
                target: PositionOrigin::read(r)?,
                params: MovementParametersWire::read_move_to(r)?,
                my_run_rate: r.f32()?,
            },
            movement_type::TURN_TO_OBJECT => MovementBody::TurnToObject {
                target_gid: r.u32()?,
                desired_heading: r.f32()?,
                params: MovementParametersWire::read_turn_to(r)?,
            },
            movement_type::TURN_TO_HEADING => MovementBody::TurnToHeading {
                params: MovementParametersWire::read_turn_to(r)?,
            },
            other => {
                return Err(CodecError::BadMovementType { got: other });
            }
        };
        Ok(MovementPayload {
            movement_type,
            flags,
            style_index,
            body,
        })
    }
}

/// A movement message as one of the two q10 carriers delivers it (§3.10).
#[derive(Debug, Clone, PartialEq)]
pub struct MovementEvent {
    pub gid: u32,
    pub instance_ts: u16,
    pub movement_ts: u16,
    pub server_control_ts: u16,
    pub autonomous: bool,
    /// Present only on `0xF619` PositionAndMovement.
    pub position: Option<PositionPack>,
    pub payload: MovementPayload,
}

/// `0xF74C` MovementEvent: `{u32 opcode, u32 gid, u16 instance_ts, u16 movement_ts,
/// u16 server_control_ts, u8 autonomous}` + pad to 4, then the payload (§3.10).
pub fn decode_movement_event(blob: &[u8]) -> Result<MovementEvent, CodecError> {
    let mut r = Reader::new(blob);
    let _opcode = r.u32()?;
    let gid = r.u32()?;
    let instance_ts = r.u16()?;
    let movement_ts = r.u16()?;
    let server_control_ts = r.u16()?;
    let autonomous = r.u8()? != 0;
    r.align4()?;
    let base = r.pos();
    let payload = MovementPayload::decode(&blob[base..])?;
    Ok(MovementEvent {
        gid,
        instance_ts,
        movement_ts,
        server_control_ts,
        autonomous,
        position: None,
        payload,
    })
}

/// `0xF619` PositionAndMovement: `{u32 opcode, u32 gid, PositionPack}` then the same
/// `{u16, u16, u8}` + pad header as `0xF74C` (§3.10).
///
/// The instance timestamp lives inside the `PositionPack` on this carrier.
pub fn decode_position_and_movement(blob: &[u8]) -> Result<MovementEvent, CodecError> {
    let mut r = Reader::new(blob);
    let _opcode = r.u32()?;
    let gid = r.u32()?;
    let position = PositionPack::read(&mut r)?;
    let movement_ts = r.u16()?;
    let server_control_ts = r.u16()?;
    let autonomous = r.u8()? != 0;
    r.align4()?;
    let base = r.pos();
    let payload = MovementPayload::decode(&blob[base..])?;
    Ok(MovementEvent {
        gid,
        instance_ts: position.instance_ts,
        movement_ts,
        server_control_ts,
        autonomous,
        position: Some(position),
        payload,
    })
}

/// The type-0 ACTION-stamp compare (`movement.md` §3.10 row 0, `server_action_stamp`):
/// 15-bit wraparound, window `0x4000`.
///
/// Not the `SetObjectMovement` gates: those are `CPhysicsObj::is_newer`, a 16-bit
/// wraparound with half-range `0x7FFF` (§3.10 PRECISION, A·R498) —
/// `ac_inventory::enums::is_newer` (item PCRE2).
pub fn is_newer_15bit(candidate: u16, stored: u16) -> bool {
    let d = candidate.wrapping_sub(stored) & 0x7FFF;
    d != 0 && d < 0x4000
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wire::Writer;

    /// The minimal type-0 payload: header + a bits word of 0, already 4-aligned.
    #[test]
    fn a_default_interpreted_state_decodes_to_all_defaults() {
        let mut w = Writer::new();
        w.u8(0);
        w.u8(0);
        w.u16(0x3D); // NonCombat's packed index
        w.u32(0); // no presence bits, no commands
        let p = MovementPayload::decode(&w.into_inner()).unwrap();
        assert_eq!(p.style_index, 0x3D);
        match p.body {
            MovementBody::InterpretedState { state, sticky_gid } => {
                assert_eq!(sticky_gid, None);
                assert_eq!(state.forward_index, None);
                assert_eq!(state.forward_speed_or_default(), 1.0);
                assert!(state.commands.is_empty());
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn the_ims_reads_commands_before_speeds() {
        // bits: forward_command (0x02) + forward_speed (0x04) + turn_command (0x20).
        // Bit order would read the speed between the two commands; wire order does not.
        let mut w = Writer::new();
        w.u8(0);
        w.u8(0);
        w.u16(0x3D);
        w.u32(0x02 | 0x04 | 0x20);
        w.u16(0x0007); // forward = RunForward's index
        w.u16(0x000D); // turn = TurnRight's index
        w.f32(2.5); // forward_speed
        w.align4();
        let p = MovementPayload::decode(&w.into_inner()).unwrap();
        match p.body {
            MovementBody::InterpretedState { state, .. } => {
                assert_eq!(state.forward_index, Some(0x0007));
                assert_eq!(state.turn_index, Some(0x000D));
                assert_eq!(state.forward_speed, Some(2.5));
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn a_command_list_carries_the_autonomous_bit_in_the_stamp_word() {
        let mut w = Writer::new();
        w.u8(0);
        w.u8(0);
        w.u16(0x3D);
        w.u32(1 << 7); // one command entry, no presence bits
        w.u16(0x0021);
        w.u16(0x8005); // stamp 5, autonomous
        w.f32(1.0);
        let p = MovementPayload::decode(&w.into_inner()).unwrap();
        match p.body {
            MovementBody::InterpretedState { state, .. } => {
                assert_eq!(state.commands.len(), 1);
                assert_eq!(state.commands[0].stamp, 5);
                assert!(state.commands[0].autonomous);
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn the_sticky_gid_follows_the_state_only_when_its_flag_is_set() {
        let mut w = Writer::new();
        w.u8(0);
        w.u8(motion_flags::STICKY);
        w.u16(0x3D);
        w.u32(0);
        w.u32(0x5000_0002);
        let p = MovementPayload::decode(&w.into_inner()).unwrap();
        match p.body {
            MovementBody::InterpretedState { sticky_gid, .. } => {
                assert_eq!(sticky_gid, Some(0x5000_0002))
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn move_to_position_is_16_plus_28_plus_4_bytes() {
        let mut w = Writer::new();
        w.u8(movement_type::MOVE_TO_POSITION);
        w.u8(0);
        w.u16(0x3D);
        w.u32(0xA9B4_0019);
        for v in [12.0f32, 34.0, 5.0] {
            w.f32(v);
        }
        w.u32(0x1EE0F);
        for v in [0.6f32, 0.0, f32::MAX, 1.0, 15.0, 90.0] {
            w.f32(v);
        }
        w.f32(2.25);
        let bytes = w.into_inner();
        assert_eq!(bytes.len(), 4 + 16 + 28 + 4);
        let p = MovementPayload::decode(&bytes).unwrap();
        match p.body {
            MovementBody::MoveToPosition {
                target,
                params,
                my_run_rate,
            } => {
                assert_eq!(target.objcell_id, 0xA9B4_0019);
                assert_eq!(params.walk_run_threshhold, 15.0);
                assert_eq!(params.desired_heading, 90.0);
                assert_eq!(my_run_rate, 2.25);
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn turn_to_heading_uses_the_12_byte_parameter_form() {
        let mut w = Writer::new();
        w.u8(movement_type::TURN_TO_HEADING);
        w.u8(0);
        w.u16(0x3D);
        w.u32(0x1EE0F);
        w.f32(1.0);
        w.f32(213.5);
        let p = MovementPayload::decode(&w.into_inner()).unwrap();
        match p.body {
            MovementBody::TurnToHeading { params } => {
                assert_eq!(params.desired_heading, 213.5);
                // The fields the short form omits keep their ctor defaults (§3.8).
                assert_eq!(params.distance_to_object, 0.6);
                assert_eq!(params.walk_run_threshhold, 15.0);
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn an_unknown_movement_type_is_refused_not_skipped() {
        let bytes = [5u8, 0, 0x3D, 0x00];
        assert_eq!(
            MovementPayload::decode(&bytes),
            Err(CodecError::BadMovementType { got: 5 })
        );
    }

    #[test]
    fn trailing_bytes_after_a_payload_are_an_error() {
        let mut w = Writer::new();
        w.u8(0);
        w.u8(0);
        w.u16(0x3D);
        w.u32(0);
        w.u32(0xDEAD_BEEF);
        assert!(matches!(
            MovementPayload::decode(&w.into_inner()),
            Err(CodecError::TrailingBytes { .. })
        ));
    }

    #[test]
    fn the_movement_event_carrier_pads_its_header_to_four() {
        // opcode(4) + gid(4) + 3×u16(6) + u8(1) = 15 → the payload starts at 16.
        let mut w = Writer::new();
        w.u32(0xF74C);
        w.u32(0x5000_0002);
        w.u16(11);
        w.u16(22);
        w.u16(33);
        w.u8(1);
        w.align4();
        let header = w.into_inner();
        assert_eq!(header.len(), 16, "the payload base must be 4-aligned");
        let mut w = Writer::new();
        w.bytes(&header);
        w.u8(0);
        w.u8(0);
        w.u16(0x3D);
        w.u32(0);
        let ev = decode_movement_event(&w.into_inner()).unwrap();
        assert_eq!(ev.gid, 0x5000_0002);
        assert_eq!(
            (ev.instance_ts, ev.movement_ts, ev.server_control_ts),
            (11, 22, 33)
        );
        assert!(ev.autonomous);
    }

    #[test]
    fn the_fifteen_bit_compare_wraps() {
        assert!(is_newer_15bit(5, 4));
        assert!(!is_newer_15bit(4, 5));
        assert!(!is_newer_15bit(7, 7), "equal is not newer");
        // Wraparound: 1 is newer than 0x7FFE inside the 0x4000 window.
        assert!(is_newer_15bit(1, 0x7FFE));
        assert!(!is_newer_15bit(0x7FFE, 1));
    }
}

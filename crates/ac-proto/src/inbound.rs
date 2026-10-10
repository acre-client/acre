//! Inbound (server→client) messages — the world-entry subset of
//! `specs/net/messages-inbound.md`.
//!
//! Every inbound message is `{u32 opcode, payload}` (§3.1); the blob length is the
//! parse bound. Only the payloads the spec pins byte-exact are decoded here:
//! `CharacterSet` (0xF658), `WorldInfo` (0xF7E1), and `CharacterError` (0xF659).
//! Everything else in the login + DDD bands — including `EnterGame_ServerReady`
//! (payload DERIVED), the reject reasons, and the DDD `Archive` bodies — comes back
//! as [`InboundMessage::Other`] with its payload untouched; their opcodes are still
//! named in [`opcode`] so the session layer can route on them.
//!
//! Routing is the caller's job and happens **by queueID before opcode** (§3.2):
//! this decoder is for the q9 login/game-event family (and recognises the DDD
//! opcodes only as `Other`). A q9 blob leading with `0xF7B0` is a `WOrderHdr`-
//! wrapped ordered game event (`ac-net::frag`), not a login message — the login
//! subset always arrives unwrapped (§4).

use crate::wire::{CodecError, PString, Reader};
use ac_types::ObjectId;

/// The inbound ordered-event wrapper (`fragments.md` §3.8) — 12 bytes, and it
/// carries an `iid` the outbound `OrderHdr` has no room for
/// (`messages-outbound.md` §4).
///
/// **This is the one definition.** It is the inbound counterpart of
/// [`crate::outbound::GAME_ACTION_MAGIC`], and every event module re-exports it
/// under its own path so that `ac_proto::chatevents::GAME_EVENT_MAGIC` and
/// friends still resolve — but there is a single value to change.
pub const GAME_EVENT_MAGIC: u32 = 0xF7B0;

/// **A band decoder's preamble** (item DP2 — the one copy of what six event
/// decoders wrote): a blob whose lead is [`GAME_EVENT_MAGIC`] is this band's only
/// when it holds the 12-byte wrapper and its opcode (at byte 12) passes `wrapped`
/// — then the wrapper is consumed and `(iid, seq)` returned; any other blob is
/// this band's only when its lead opcode passes `bare` (no header). `None` is
/// "not this band", never an error. The reader is left on the opcode.
#[allow(clippy::type_complexity)]
pub fn event_preamble(
    blob: &[u8],
    wrapped: impl Fn(u32) -> bool,
    bare: impl Fn(u32) -> bool,
) -> Option<(Reader<'_>, Option<(u32, u32)>)> {
    if blob.len() < 4 {
        return None;
    }
    let lead = u32::from_le_bytes(blob[0..4].try_into().expect("len >= 4"));
    let mut r = Reader::new(blob);
    let header = if lead == GAME_EVENT_MAGIC {
        if blob.len() < 16 {
            return None;
        }
        let op = u32::from_le_bytes(blob[12..16].try_into().expect("checked"));
        if !wrapped(op) {
            return None;
        }
        let _magic = r.u32().ok()?;
        let iid = r.u32().ok()?;
        let seq = r.u32().ok()?;
        Some((iid, seq))
    } else {
        if !bare(lead) {
            return None;
        }
        None
    };
    Some((r, header))
}

/// The server→client opcode table (inbound §3.4) — world-entry subset.
pub mod opcode {
    /// The character list; receiving it *is* login acceptance (§4).
    pub const CHARACTER_SET: u32 = 0xF658;
    /// `{u32 error}` — login/character error (string-table id).
    pub const CHARACTER_ERROR: u32 = 0xF659;
    pub const AWAITING_SUBSCRIPTION_EXPIRATION: u32 = 0xF651;
    pub const EXECUTE_LOGOFF: u32 = 0xF653;
    pub const CHARACTER_DELETE_ACK: u32 = 0xF655;
    pub const CHAR_GEN_VERIFICATION_RESPONSE: u32 = 0xF643;
    /// `String`-wrapped `CharacterSet` variant; dispatch known, never captured.
    pub const CHARACTER_SET_PERSISTED: u32 = 0xF630;
    /// Server/world name + connection counts.
    pub const WORLD_INFO: u32 = 0xF7E1;
    /// World server ready to enter game; payload DERIVED — kept opaque.
    pub const ENTER_GAME_SERVER_READY: u32 = 0xF7DF;
    pub const ACCOUNT_BANNED: u32 = 0xF7C1;
    pub const ACCOUNT_BOOTED: u32 = 0xF7DC;
    pub const ADMIN_RECEIVE_ACCOUNT_DATA: u32 = 0xF7CA;
    pub const ADMIN_RECEIVE_PLAYER_DATA: u32 = 0xF7CB;

    // The DDD (data-patch) band, dispatched by `CLCache::UseTime` on q5 (§3.5.5).
    // Payloads ride the `Archive` serializer — DERIVED, all opaque here.
    pub const DDD_DATA: u32 = 0xF7E2;
    pub const DDD_ERROR: u32 = 0xF7E4;
    /// Asks the client to declare its DAT iteration versions.
    pub const DDD_INTERROGATION: u32 = 0xF7E5;
    pub const DDD_BEGIN: u32 = 0xF7E7;
    /// Ends the DDD exchange; an up-to-date client gets Interrogation → End (§4).
    pub const DDD_END: u32 = 0xF7EA;
    pub const DDD_END_DDD: u32 = 0xF7EB;
}

/// One character-select entry (`CharacterIdentity::UnPack`, §3.5.1).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CharacterIdentity {
    /// Character GUID; every captured one is in the `0x50000000+` player range.
    pub gid: ObjectId,
    pub name: PString,
    /// Post-delete cooldown in seconds; 0 = selectable.
    pub seconds_greyed_out: u32,
}

impl CharacterIdentity {
    pub fn read(r: &mut Reader<'_>) -> Result<CharacterIdentity, CodecError> {
        let gid = ObjectId(r.u32()?);
        let name = r.pstring()?;
        let seconds_greyed_out = r.u32()?;
        // Trailing ALIGN_PTR — a structural no-op after a u32, kept for fidelity.
        r.align4()?;
        Ok(CharacterIdentity {
            gid,
            name,
            seconds_greyed_out,
        })
    }
}

/// The character list (0xF658, §3.5.1). Two count-prefixed lists — live then
/// pending-delete — then the account limits and flags. Reading one list and
/// stopping desynchronises everything after it (§4).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CharacterSet {
    /// 0 = normal in every capture; other values UNKNOWN (§5).
    pub status: u32,
    pub characters: Vec<CharacterIdentity>,
    /// Pending deletion (empty in every capture).
    pub deleted: Vec<CharacterIdentity>,
    /// Max characters this account may hold.
    pub num_allowed: u32,
    pub account: PString,
    pub use_turbine_chat: u32,
    pub has_throne_of_destiny: u32,
}

impl CharacterSet {
    fn read(r: &mut Reader<'_>) -> Result<CharacterSet, CodecError> {
        let status = r.u32()?;
        let characters = read_identity_list(r)?;
        let deleted = {
            let count = r.u32()?;
            read_identities(r, count)?
        };
        let num_allowed = r.u32()?;
        let account = r.pstring()?;
        let use_turbine_chat = r.u32()?;
        let has_throne_of_destiny = r.u32()?;
        Ok(CharacterSet {
            status,
            characters,
            deleted,
            num_allowed,
            account,
            use_turbine_chat,
            has_throne_of_destiny,
        })
    }
}

fn read_identity_list(r: &mut Reader<'_>) -> Result<Vec<CharacterIdentity>, CodecError> {
    let count = r.u32()?;
    read_identities(r, count)
}

fn read_identities(r: &mut Reader<'_>, count: u32) -> Result<Vec<CharacterIdentity>, CodecError> {
    // Grown per element, never pre-sized from the wire count: a hostile count of
    // 0xFFFFFFFF must fail on Truncated, not allocate.
    let mut v = Vec::new();
    for _ in 0..count {
        v.push(CharacterIdentity::read(r)?);
    }
    Ok(v)
}

/// Server/world name (0xF7E1, §3.5.2). The counts are read positionally but
/// discarded by the client, so their layout is exact and their meaning DERIVED.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorldInfo {
    pub connections: u32,
    /// `0xFFFFFFFF` = unlimited in captures.
    pub max_connections: u32,
    pub world_name: PString,
}

impl WorldInfo {
    fn read(r: &mut Reader<'_>) -> Result<WorldInfo, CodecError> {
        Ok(WorldInfo {
            connections: r.u32()?,
            max_connections: r.u32()?,
            world_name: r.pstring()?,
        })
    }
}

/// A decoded inbound message. Typed variants consumed their blob exactly;
/// [`InboundMessage::Other`] carries any opcode this subset does not decode.
#[derive(Debug, Clone, PartialEq)]
pub enum InboundMessage {
    CharacterSet(CharacterSet),
    WorldInfo(WorldInfo),
    /// 0xF659 — `{u32 error}`; the code→reason mapping needs the string tables (§5).
    CharacterError {
        error: u32,
    },
    /// `0xF643 CharGenVerificationResponse` (§3.21.1) — the create answer.
    ///
    /// **Only `code == 1` reads past the first word**: a failure is eight bytes
    /// and carries no identity, which is why `identity` is an `Option` and not
    /// a field with a sentinel. The new character's gid arrives here and
    /// *nowhere else on the create path* — `ui/frontend.md` §6.5 recovers it by
    /// matching the name in the next `CharacterSet`, because the creation
    /// screen is never handed it directly.
    CharGenVerificationResponse {
        code: u32,
        identity: Option<CharacterIdentity>,
    },
    /// `0xF655 CharacterDelete` ack (§3.21.2) — **the whole message is the
    /// opcode**. The server never says which character went: the client clears
    /// the row at the slot it recorded itself when the row was selected, and
    /// one that waits to be told will hang.
    CharacterDeleteAck,
    /// **Item NW1** — `0xF7DC AccountBooted` (§3.5.3, A·R401): one `String16L`, the reason.
    /// `None` when the unpack fails or the string is empty — `Handle_AccountBooted` then
    /// uses `" for Code of Conduct Violations"`.
    AccountBooted {
        reason: Option<PString>,
    },
    /// **Item NW3** — `0xF7C1 AccountBanned` (§3.5.3, A·R413): a u32 `seconds` at +0, read as
    /// SIGNED, then one `String16L` reason at +4. `reason` is `None` when the unpack fails
    /// or the string is empty — `Handle_AccountBanned` then uses the empty string (no
    /// default clause).
    AccountBanned {
        seconds: i32,
        reason: Option<PString>,
    },
    Other {
        opcode: u32,
        payload: Vec<u8>,
    },
}

impl InboundMessage {
    /// Decode one complete reassembled blob: `{u32 opcode, payload}`. Typed
    /// decodes enforce exact payload consumption.
    pub fn decode(msg: &[u8]) -> Result<InboundMessage, CodecError> {
        let mut r = Reader::new(msg);
        let op = r.u32()?;
        match op {
            opcode::CHARACTER_SET => {
                let cs = CharacterSet::read(&mut r)?;
                r.finish()?;
                Ok(InboundMessage::CharacterSet(cs))
            }
            opcode::WORLD_INFO => {
                let wi = WorldInfo::read(&mut r)?;
                r.finish()?;
                Ok(InboundMessage::WorldInfo(wi))
            }
            opcode::CHARACTER_ERROR => {
                let error = r.u32()?;
                r.finish()?;
                Ok(InboundMessage::CharacterError { error })
            }
            opcode::CHAR_GEN_VERIFICATION_RESPONSE => {
                let code = r.u32()?;
                // §3.21.1: the identity rides ONLY on code 1. Reading it
                // unconditionally would fail every rejection, which is the
                // half of this message a live create is most likely to meet.
                let identity = (code == crate::chargen::verification::OK)
                    .then(|| CharacterIdentity::read(&mut r))
                    .transpose()?;
                r.finish()?;
                Ok(InboundMessage::CharGenVerificationResponse { code, identity })
            }
            opcode::ACCOUNT_BANNED => {
                let seconds = r.i32()?;
                // One `PStringBase<char>::UnPack` from +4; a failed unpack is not an error here.
                let reason = r.pstring().ok().filter(|p| !p.0.is_empty());
                Ok(InboundMessage::AccountBanned { seconds, reason })
            }
            opcode::ACCOUNT_BOOTED => {
                // One `PStringBase<char>::UnPack`; a failed unpack is not an error here.
                let reason = r.pstring().ok().filter(|p| !p.0.is_empty());
                Ok(InboundMessage::AccountBooted { reason })
            }
            opcode::CHARACTER_DELETE_ACK => {
                r.finish()?;
                Ok(InboundMessage::CharacterDeleteAck)
            }
            _ => Ok(InboundMessage::Other {
                opcode: op,
                payload: r.rest().to_vec(),
            }),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wire::Writer;

    /// §3.5.1's raw-byte hand-walk of the first identity from the clean login:
    /// gid 0x500617A0, "Validus" (7 + 3 pad), secondsGreyedOut 0 — 20 bytes.
    /// (These 20 bytes are quoted in the spec itself, not copied from a capture.)
    const VALIDUS: [u8; 20] = [
        0xa0, 0x17, 0x06, 0x50, 0x07, 0x00, 0x56, 0x61, 0x6c, 0x69, 0x64, 0x75, 0x73, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x00,
    ];

    #[test]
    fn character_identity_spec_hand_walk() {
        // An identity at CharacterSet payload offset 8 sits at blob offset 12 —
        // 4-aligned, so a reader over exactly these bytes has the same phase.
        let mut r = Reader::new(&VALIDUS);
        let id = CharacterIdentity::read(&mut r).unwrap();
        assert_eq!(r.pos(), 20, "hand-walk consumes exactly 20 bytes");
        assert_eq!(id.gid, ObjectId(0x500617A0));
        assert_eq!(id.name.text(), "Validus");
        assert_eq!(id.seconds_greyed_out, 0);
    }

    fn encode_identity(w: &mut Writer, gid: u32, name: &str, greyed: u32) {
        w.u32(gid);
        w.pstring(&PString::new(name));
        w.u32(greyed);
        w.align4();
    }

    fn synthetic_character_set() -> Vec<u8> {
        let mut w = Writer::new();
        w.u32(opcode::CHARACTER_SET);
        w.u32(0); // status
        w.u32(2); // count
        encode_identity(&mut w, 0x5000_0001, "Alpha", 0);
        encode_identity(&mut w, 0x5000_0002, "Bet", 30);
        w.u32(0); // delCount
        w.u32(11); // numAllowedCharacters
        w.pstring(&PString::new("acct"));
        w.u32(1); // useTurbineChat
        w.u32(1); // hasThroneOfDestiny
        w.into_inner()
    }

    #[test]
    fn character_set_roundtrip() {
        let msg = synthetic_character_set();
        match InboundMessage::decode(&msg).unwrap() {
            InboundMessage::CharacterSet(cs) => {
                assert_eq!(cs.status, 0);
                assert_eq!(cs.characters.len(), 2);
                assert_eq!(cs.characters[1].name.text(), "Bet");
                assert_eq!(cs.characters[1].seconds_greyed_out, 30);
                assert!(cs.deleted.is_empty());
                assert_eq!(cs.num_allowed, 11);
                assert_eq!(cs.account.text(), "acct");
                assert_eq!((cs.use_turbine_chat, cs.has_throne_of_destiny), (1, 1));
            }
            other => panic!("decoded {other:?}"),
        }
    }

    #[test]
    fn character_set_trailing_bytes_error() {
        let mut msg = synthetic_character_set();
        msg.extend_from_slice(&[0, 0, 0, 0]);
        assert_eq!(
            InboundMessage::decode(&msg),
            Err(CodecError::TrailingBytes { n: 4 })
        );
    }

    #[test]
    fn character_set_truncated_mid_list_errors() {
        let msg = synthetic_character_set();
        // Cut inside the second identity's name.
        let cut = &msg[..12 + 20 + 6];
        assert!(matches!(
            InboundMessage::decode(cut),
            Err(CodecError::Truncated { .. })
        ));
    }

    #[test]
    fn character_set_hostile_count_fails_fast() {
        // A count of 0xFFFFFFFF with no data behind it must error, not allocate.
        let mut w = Writer::new();
        w.u32(opcode::CHARACTER_SET);
        w.u32(0);
        w.u32(0xFFFF_FFFF);
        assert!(matches!(
            InboundMessage::decode(&w.into_inner()),
            Err(CodecError::Truncated { .. })
        ));
    }

    #[test]
    fn world_info_roundtrip_and_truncation() {
        let mut w = Writer::new();
        w.u32(opcode::WORLD_INFO);
        w.u32(52);
        w.u32(0xFFFF_FFFF);
        w.pstring(&PString::new("Morningthaw"));
        let msg = w.into_inner();
        assert_eq!(msg.len(), 4 + 24, "spec §6: WorldInfo payload is 24 bytes");
        match InboundMessage::decode(&msg).unwrap() {
            InboundMessage::WorldInfo(wi) => {
                assert_eq!(wi.connections, 52);
                assert_eq!(wi.max_connections, 0xFFFF_FFFF);
                assert_eq!(wi.world_name.text(), "Morningthaw");
            }
            other => panic!("decoded {other:?}"),
        }
        for cut in [3, 7, 11, msg.len() - 1] {
            assert!(matches!(
                InboundMessage::decode(&msg[..cut]),
                Err(CodecError::Truncated { .. })
            ));
        }
    }

    #[test]
    fn character_error_is_one_u32_exactly() {
        let mut w = Writer::new();
        w.u32(opcode::CHARACTER_ERROR);
        w.u32(0x0456);
        let msg = w.into_inner();
        assert_eq!(
            InboundMessage::decode(&msg).unwrap(),
            InboundMessage::CharacterError { error: 0x0456 }
        );
        let mut long = msg.clone();
        long.push(0);
        assert_eq!(
            InboundMessage::decode(&long),
            Err(CodecError::TrailingBytes { n: 1 })
        );
    }

    #[test]
    fn undecoded_opcodes_come_back_opaque() {
        let mut w = Writer::new();
        w.u32(opcode::DDD_INTERROGATION);
        w.bytes(&[1, 2, 3]);
        assert_eq!(
            InboundMessage::decode(&w.into_inner()).unwrap(),
            InboundMessage::Other {
                opcode: opcode::DDD_INTERROGATION,
                payload: vec![1, 2, 3]
            }
        );
    }

    #[test]
    fn message_without_an_opcode_errors() {
        assert!(matches!(
            InboundMessage::decode(&[0xF7, 0xE1]),
            Err(CodecError::Truncated { .. })
        ));
    }
}

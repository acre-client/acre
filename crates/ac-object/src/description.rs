//! `PlayerDescription` — `specs/types/qualities.md` §3.9.
//!
//! The one inbound message that carries a full `CACQualities`. Object creates
//! (`0xF745`) carry a `PublicWeenieDesc` instead — a much smaller, flag-packed
//! summary whose fields are *drawn from* the same property ids but whose encoding is
//! unrelated (§4.8). Do not implement one from the other.
//!
//! The message ends exactly after the second list, which is what makes the whole
//! decode a layout proof: `Reader::finish` fails on a single byte over or under.

use ac_proto::wire::Reader;

use crate::module::PlayerModule;
use crate::packed::list;
use crate::qualities::AcQualities;
use crate::ObjectError;

/// The ordered-event wrapper (`net/fragments.md` §3.8).
pub const GAME_EVENT: u32 = 0xF7B0;
/// The event opcode inside it.
pub const PLAYER_DESCRIPTION: u32 = 0x0013;

/// `{u32 iid, u32 container_properties}`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ContentProfile {
    pub object: u32,
    pub container_properties: u32,
}

/// `{u32 iid, u32 location, u32 priority}`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InventoryPlacement {
    pub object: u32,
    pub location: u32,
    pub priority: u32,
}

/// The whole message, wrapper included.
#[derive(Debug, Clone, PartialEq)]
pub struct PlayerDescription {
    /// The `WOrderHdr` object id — the character being described.
    pub object: u32,
    /// The `WOrderHdr` ordering stamp.
    pub ordinal: u32,
    pub qualities: AcQualities,
    pub module: PlayerModule,
    pub contents: Vec<ContentProfile>,
    pub placements: Vec<InventoryPlacement>,
}

impl PlayerDescription {
    /// Decode a whole reassembled `0xF7B0` blob whose event opcode is `0x0013`.
    ///
    /// The buffer must start at the wrapper's opcode: `PStringBase` pads are aligned
    /// **relative to the message base**, so handing this a slice that starts mid-
    /// message would misplace every string pad.
    pub fn decode(buf: &[u8]) -> Result<PlayerDescription, ObjectError> {
        let mut r = Reader::new(buf);
        let magic = r.u32()?;
        if magic != GAME_EVENT {
            return Err(ObjectError::UnknownOpcode { opcode: magic });
        }
        let object = r.u32()?;
        let ordinal = r.u32()?;
        let event = r.u32()?;
        if event != PLAYER_DESCRIPTION {
            return Err(ObjectError::UnknownOpcode { opcode: event });
        }
        let qualities = AcQualities::read(&mut r)?;
        let module = PlayerModule::read(&mut r)?;
        let contents = list(&mut r, |r| {
            Ok(ContentProfile {
                object: r.u32()?,
                container_properties: r.u32()?,
            })
        })?;
        let placements = list(&mut r, |r| {
            Ok(InventoryPlacement {
                object: r.u32()?,
                location: r.u32()?,
                priority: r.u32()?,
            })
        })?;
        r.finish()?;
        Ok(PlayerDescription {
            object,
            ordinal,
            qualities,
            module,
            contents,
            placements,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ac_proto::wire::{PString, Writer};

    /// A minimal but complete message: the wrapper, a two-table `CBaseQualities`
    /// (Int **and Int64**, in wire order), no sub-objects, the smallest legal
    /// `PlayerModule`, and both trailing lists.
    fn message() -> Vec<u8> {
        let mut w = Writer::new();
        w.u32(GAME_EVENT);
        w.u32(0x5000_1234);
        w.u32(7);
        w.u32(PLAYER_DESCRIPTION);
        // CBaseQualities
        w.u32(0x01 | 0x80 | 0x10);
        w.u32(10);
        w.u32((4 << 16) | 1);
        w.u32(25);
        w.i32(275); // Int: Level
        w.u32((4 << 16) | 1);
        w.u32(1);
        w.i64(191_226_112_345); // Int64: TotalExperience
        w.u32((4 << 16) | 1);
        w.u32(1);
        w.pstring(&PString::new("Validus")); // String: Name

        // CACQualities
        w.u32(0); // no sub-objects
        w.u32(1); // dbo_did

        // PlayerModule: eight favourite-spell bars, all empty
        w.u32(0x400);
        w.u32(0);
        for _ in 0..8 {
            w.i32(0);
        }

        // The two trailing lists
        w.i32(1);
        w.u32(0x8000_0001);
        w.u32(0);
        w.i32(1);
        w.u32(0x8000_0002);
        w.u32(3);
        w.u32(1);
        w.into_inner()
    }

    #[test]
    fn a_whole_message_decodes_to_exact_consumption() {
        let buf = message();
        let pd = PlayerDescription::decode(&buf).unwrap();
        assert_eq!(pd.object, 0x5000_1234);
        assert_eq!(pd.ordinal, 7);
        assert_eq!(pd.qualities.base.props.ints[&25], 275);
        assert_eq!(pd.qualities.base.props.int64s[&1], 191_226_112_345);
        assert_eq!(
            pd.qualities.base.string(1).map(PString::text).as_deref(),
            Some("Validus")
        );
        assert_eq!(pd.module.favourite_spells.len(), 8);
        assert_eq!(pd.contents.len(), 1);
        assert_eq!(pd.placements[0].priority, 1);
    }

    /// One byte over or under fails — the check the corpus gate rests on.
    #[test]
    fn a_byte_over_or_under_fails() {
        let buf = message();
        let mut long = buf.clone();
        long.push(0);
        assert!(PlayerDescription::decode(&long).is_err());
        assert!(PlayerDescription::decode(&buf[..buf.len() - 1]).is_err());
    }

    #[test]
    fn a_different_event_is_refused() {
        let mut buf = message();
        buf[12..16].copy_from_slice(&0x0014u32.to_le_bytes());
        assert!(matches!(
            PlayerDescription::decode(&buf),
            Err(ObjectError::UnknownOpcode { opcode: 0x14 })
        ));
    }
}

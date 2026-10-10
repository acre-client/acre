//! The character-title band — `specs/net/messages-inbound.md` §3.12.1–§3.12.3.
//!
//! This module holds **both directions of one round trip**, which is unusual here and
//! deliberate: `messages-inbound.md` §3.12.3 specifies the outbound
//! `0x002C SetDisplayCharacterTitle` alongside the inbound `0x002B` it provokes,
//! because the two are one exchange and the flag on the answer means nothing without
//! the request. Splitting them across `train`/`outbound` would put the 17 measured
//! round trips in two files and the reason for them in neither.
//!
//! ## The section this belongs to is the one whose main finding is an absence
//!
//! §3.12's headline is that **there is no inbound advancement message**: `CM_Train`
//! has a send half and no receive half, and walking all 829 (11.4186) / 831 (11.6096)
//! cases of `UIQueueManager::ProcessNetBlobData`'s switch reaches none of its five
//! bodies in either build. A raise is confirmed by the ordinary `types/updates.md`
//! quality updates and by nothing else, and **a raise is refused by silence**. So the
//! *only* messages M9's inbound half has are the two title ones below —
//! `ac_character::advance` is where the rest of the answer lives, as an
//! interpretation of messages other crates already decode.
//!
//! ## What a codec gets wrong by default
//!
//! - **`0x0029` is a LOGIN message and it REPLACES.** It arrives in 2,015 of the 2,018
//!   retail captures carrying a `0x0013 PlayerDescription`, asked for by nothing — the
//!   server volunteers the whole table. A client that implements only `0x002B` starts
//!   every session with an empty title list and never recovers.
//! - **`0x002B`'s add is unconditional; only the *wear* is flagged.** `{title, 0}`
//!   still adds the title. A client that treats word 1 as "is this message live"
//!   silently drops 232 of the corpus' 249 grants.
//! - **Both fields of `0x002B` are `u32`, so the wire cannot prove the order.** §6J
//!   `[A3]` reads it out of the dispatcher's bytes in both builds: it pushes the `+8`
//!   word first and the `+4` word last, and cdecl pushes right to left, so parameter
//!   1 — `title` — is payload word 0. A transposition re-encodes perfectly and asks
//!   the client to wear title number 1.
//! - **The version word is a literal.** `CharacterTitleTable::Pack` writes `1`;
//!   `UnPack` steps over it and discards it. It is 1 in all 4,193 captured messages,
//!   and `enums.md` §8.5.2 says why: the packer has never had a second version.
//! - **There is no remove.** The switch has no `0x002A` and no other title case; a
//!   list only grows, and only a fresh `0x0029` can shrink it by replacement.
//! - **A title id means nothing without the DAT.** The wire carries bare `u32`s;
//!   `EnumMapper 0x10000006` then string table `0x10000007` turn one into text
//!   (`enums.md` §8.5.1 — and the string table is in the *language* dat, not the
//!   portal, so a client with the wrong locale has the right titles and no words for
//!   them). Nothing in this module resolves a name; `ac_character::advance::TitleTable`
//!   carries ids and says so.
//!
//! Verified by `cargo xtask parity advance-answer`.

use crate::items::PackableIdList;
use crate::wire::{CodecError, Reader, Writer};

/// The inbound ordered-event wrapper (`fragments.md` §3.8) — the same 12 bytes
/// [`crate::answers`], [`crate::combatevents`] and [`crate::magicevents`] decode.
/// **Both** title events are wrapped; neither is ever bare.
pub use crate::inbound::GAME_EVENT_MAGIC;

/// The title band's opcodes (§3.12.1), both directions.
pub mod opcode {
    /// Inbound, `0xF7B0`-wrapped on queue 9 — the whole list, at login.
    pub const CHARACTER_TITLE_TABLE: u32 = 0x0029;
    /// Inbound, `0xF7B0`-wrapped on queue 9 — one grant, optionally worn.
    pub const ADD_OR_SET_CHARACTER_TITLE: u32 = 0x002B;
    /// **Outbound** — a `0xF7B1` GameAction on queue 3, the title panel's Display
    /// button. 16-byte blob, no send gate of any kind.
    pub const SET_DISPLAY_CHARACTER_TITLE: u32 = 0x002C;

    /// The two inbound ones. There is deliberately no `0x002A` and no remove:
    /// `0x0028`, `0x002A`, `0x002C` and `0x002D` all fall to the switch's default
    /// (§6J `[A1]`).
    pub const INBOUND: [u32; 2] = [CHARACTER_TITLE_TABLE, ADD_OR_SET_CHARACTER_TITLE];

    pub fn is_inbound(op: u32) -> bool {
        INBOUND.contains(&op)
    }
}

/// The one value `CharacterTitleTable::Pack` writes into its version word
/// (`enums.md` §8.5.2 finding 5: `Current_` and `Initial_CharacterTitleTableVersion`
/// are both 1, and `Undef` is 0).
pub const CHARACTER_TITLE_TABLE_VERSION: u32 = 1;

/// One of the two inbound title messages (§3.12.2 / §3.12.3).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TitleEvent {
    /// `0x0029` — the whole table, and it **replaces**. The fixed part is 8 bytes and
    /// the list is a `PackableList<u32>` delegated to its own unpacker, so the message
    /// runs 16 … 1,772 bytes.
    ///
    /// `version` is carried verbatim rather than dropped: the client discards it, but
    /// a decoder that does not keep it cannot re-encode byte-exact, and the parity
    /// check's whole claim is that it can.
    CharacterTitleTable {
        version: u32,
        /// The title currently worn. **Always a member of `titles`** in all 4,193
        /// captured messages, and never 0 — though the client does not require it
        /// (`RecvNotice_SetDisplayCharacterTitle` inserts an unknown display title
        /// rather than rejecting it, and [`crate::titles`]'s consumer does the same).
        display_title: u32,
        titles: Vec<u32>,
    },
    /// `0x002B` — one grant. **`title` is word 0** (§6J `[A3]`).
    AddOrSetCharacterTitle {
        title: u32,
        /// Non-zero → also wear it. **The add happens either way**; retail sends 0 in
        /// 232 of 249, and a 1 appears in exactly the 17 that answer the player's own
        /// [`TitleAction::SetDisplayCharacterTitle`].
        set_as_display: u32,
    },
}

impl TitleEvent {
    pub fn opcode(&self) -> u32 {
        use self::opcode as o;
        match self {
            TitleEvent::CharacterTitleTable { .. } => o::CHARACTER_TITLE_TABLE,
            TitleEvent::AddOrSetCharacterTitle { .. } => o::ADD_OR_SET_CHARACTER_TITLE,
        }
    }

    pub fn name(&self) -> &'static str {
        match self {
            TitleEvent::CharacterTitleTable { .. } => "CharacterTitleTable",
            TitleEvent::AddOrSetCharacterTitle { .. } => "AddOrSetCharacterTitle",
        }
    }

    /// Decode the payload for `op` from a cursor sitting just past the opcode.
    /// `None` means `op` is not one of the two.
    pub fn read(op: u32, r: &mut Reader<'_>) -> Option<Result<TitleEvent, CodecError>> {
        use self::opcode as o;
        let mut go = || -> Result<Option<TitleEvent>, CodecError> {
            Ok(Some(match op {
                o::CHARACTER_TITLE_TABLE => TitleEvent::CharacterTitleTable {
                    version: r.u32()?,
                    display_title: r.u32()?,
                    titles: PackableIdList::read(r)?.0,
                },
                // `title` FIRST -- §6J [A3], the claim the wire cannot make.
                o::ADD_OR_SET_CHARACTER_TITLE => TitleEvent::AddOrSetCharacterTitle {
                    title: r.u32()?,
                    set_as_display: r.u32()?,
                },
                _ => return Ok(None),
            }))
        };
        match go() {
            Ok(None) => None,
            Ok(Some(e)) => Some(Ok(e)),
            Err(e) => Some(Err(e)),
        }
    }

    pub fn write(&self, w: &mut Writer) {
        match self {
            TitleEvent::CharacterTitleTable {
                version,
                display_title,
                titles,
            } => {
                w.u32(*version);
                w.u32(*display_title);
                PackableIdList(titles.clone()).write(w);
            }
            TitleEvent::AddOrSetCharacterTitle {
                title,
                set_as_display,
            } => {
                w.u32(*title);
                w.u32(*set_as_display);
            }
        }
    }
}

/// One complete inbound title blob: the 12-byte `WOrderHdr`, the opcode, the payload.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TitleEventMessage {
    /// `WOrderHdr`'s `iid` and `sequence`, kept verbatim so a re-encode is byte-exact.
    pub iid: u32,
    pub sequence: u32,
    pub event: TitleEvent,
}

impl TitleEventMessage {
    /// Decode one complete reassembled queue-9 blob.
    ///
    /// `None` means "not one of the two" — the caller's other q9 decoders get it.
    /// Recognition is by **wrapper then opcode**, never from a guessed offset.
    pub fn decode(blob: &[u8]) -> Option<Result<TitleEventMessage, CodecError>> {
        if blob.len() < 16 {
            return None;
        }
        if u32::from_le_bytes(blob[0..4].try_into().expect("len >= 16")) != GAME_EVENT_MAGIC {
            return None;
        }
        let op = u32::from_le_bytes(blob[12..16].try_into().expect("len >= 16"));
        if !opcode::is_inbound(op) {
            return None;
        }
        let mut r = Reader::new(blob);
        let go = || -> Result<TitleEventMessage, CodecError> {
            let _magic = r.u32()?;
            let iid = r.u32()?;
            let sequence = r.u32()?;
            let op = r.u32()?;
            let event = TitleEvent::read(op, &mut r).expect("opcode checked above")?;
            // Exact consumption is the layout check: it is what catches a
            // `PackableList` read as a fixed tail, in either direction.
            r.finish()?;
            Ok(TitleEventMessage {
                iid,
                sequence,
                event,
            })
        };
        Some(go())
    }

    /// The mirror of [`TitleEventMessage::decode`] — captured bytes come back exactly.
    pub fn encode(&self) -> Vec<u8> {
        let mut w = Writer::new();
        w.u32(GAME_EVENT_MAGIC);
        w.u32(self.iid);
        w.u32(self.sequence);
        w.u32(self.event.opcode());
        self.event.write(&mut w);
        w.into_inner()
    }
}

/// The band's **outbound** half (§3.12.3): one `{u32 title}` GameAction on the same
/// six-call send path every other action family walks, with a 16-byte blob and **no
/// send gate of any kind** — unlike the three raises (`crate::train`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TitleAction {
    /// `0x002C` — wear `title`. Emitted by the title panel's Display button, which
    /// reads the selected row's `0x1000008E` attribute. The server answers with a
    /// `0x002B` naming the same title and `set_as_display = 1`; 17 of 17 in the
    /// corpus, and those 17 are the *only* 1s retail ever sends.
    SetDisplayCharacterTitle { title: u32 },
}

impl TitleAction {
    pub fn opcode(&self) -> u32 {
        opcode::SET_DISPLAY_CHARACTER_TITLE
    }

    pub fn name(&self) -> &'static str {
        "SetDisplayCharacterTitle"
    }

    /// `OrderHdr(8) + opcode(4) + one word` = 16.
    pub fn blob_len(&self) -> usize {
        16
    }

    pub fn title(&self) -> u32 {
        match *self {
            TitleAction::SetDisplayCharacterTitle { title } => title,
        }
    }

    pub fn read(op: u32, r: &mut Reader<'_>) -> Option<Result<TitleAction, CodecError>> {
        if op != opcode::SET_DISPLAY_CHARACTER_TITLE {
            return None;
        }
        Some(
            r.u32()
                .map(|title| TitleAction::SetDisplayCharacterTitle { title }),
        )
    }

    pub fn write(&self, w: &mut Writer) {
        w.u32(self.title());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::outbound::{ActionPayload, GameAction};

    fn wrap(event: TitleEvent) -> Vec<u8> {
        let m = TitleEventMessage {
            iid: 0x5000_0001,
            sequence: 3,
            event,
        };
        let bytes = m.encode();
        let back = TitleEventMessage::decode(&bytes)
            .expect("recognised")
            .unwrap();
        assert_eq!(back, m);
        assert_eq!(back.encode(), bytes, "re-encode not byte-identical");
        bytes
    }

    /// §3.12.2: an 8-byte fixed part plus a `PackableList<u32>`. The empty list is the
    /// 16-byte floor the size range starts at.
    #[test]
    fn the_table_is_eight_fixed_bytes_plus_a_packable_list() {
        let bytes = wrap(TitleEvent::CharacterTitleTable {
            version: CHARACTER_TITLE_TABLE_VERSION,
            display_title: 42,
            titles: vec![7, 42, 99],
        });
        assert_eq!(bytes.len(), 12 + 4 + 8 + 4 + 3 * 4);
        assert_eq!(&bytes[16..20], &1u32.to_le_bytes(), "the version word");
        assert_eq!(&bytes[20..24], &42u32.to_le_bytes(), "the display title");
        assert_eq!(&bytes[24..28], &3u32.to_le_bytes(), "the list count");

        // §3.12.1's payload range is 16 … 1,772, measured: 8 fixed + a count + at
        // least one entry, up to 440 of them. The structural floor is one entry
        // shorter than that -- an empty list is a legal message retail never sends.
        let one = wrap(TitleEvent::CharacterTitleTable {
            version: CHARACTER_TITLE_TABLE_VERSION,
            display_title: 7,
            titles: vec![7],
        });
        assert_eq!(one.len() - 16, 16, "§3.12.1's smallest payload");
        let empty = wrap(TitleEvent::CharacterTitleTable {
            version: CHARACTER_TITLE_TABLE_VERSION,
            display_title: 0,
            titles: vec![],
        });
        assert_eq!(empty.len() - 16, 12, "8 fixed bytes and a zero count");
    }

    /// §6J `[A3]`: `title` is word 0. A transposed codec round-trips perfectly and
    /// asks the client to wear title number 1.
    #[test]
    fn add_or_set_is_title_then_flag() {
        let bytes = wrap(TitleEvent::AddOrSetCharacterTitle {
            title: 210,
            set_as_display: 1,
        });
        assert_eq!(bytes.len(), 12 + 4 + 8);
        assert_eq!(&bytes[16..20], &210u32.to_le_bytes(), "word 0 is the title");
        assert_eq!(&bytes[20..24], &1u32.to_le_bytes(), "word 1 is the flag");
    }

    /// A truncated list must be a decode error, not a short read: exact consumption is
    /// the layout check, in both directions.
    #[test]
    fn a_list_that_lies_about_its_count_is_an_error() {
        let mut bytes = wrap(TitleEvent::CharacterTitleTable {
            version: 1,
            display_title: 7,
            titles: vec![7, 8],
        });
        // Claim three entries, supply two.
        bytes[24..28].copy_from_slice(&3u32.to_le_bytes());
        assert!(TitleEventMessage::decode(&bytes)
            .expect("recognised")
            .is_err());
        // …and trailing bytes are just as fatal as missing ones.
        let mut long = wrap(TitleEvent::AddOrSetCharacterTitle {
            title: 1,
            set_as_display: 0,
        });
        long.extend_from_slice(&[0, 0, 0, 0]);
        assert!(TitleEventMessage::decode(&long)
            .expect("recognised")
            .is_err());
    }

    /// The outbound half: a 16-byte GameAction under the `0xF7B1` wrapper, which is
    /// also what keeps it from being confused with anything inbound.
    #[test]
    fn set_display_is_a_sixteen_byte_game_action() {
        let a = TitleAction::SetDisplayCharacterTitle { title: 210 };
        let action = GameAction {
            sequence: 9,
            payload: ActionPayload::Title(a),
        };
        let bytes = action.encode().unwrap();
        assert_eq!(bytes.len(), 16);
        assert_eq!(&bytes[0..4], &0xF7B1u32.to_le_bytes());
        assert_eq!(&bytes[8..12], &0x002Cu32.to_le_bytes());
        assert_eq!(&bytes[12..16], &210u32.to_le_bytes());
        let back = GameAction::decode(&bytes).unwrap();
        assert_eq!(back.payload, ActionPayload::Title(a));
        assert_eq!(back.encode().unwrap(), bytes);
    }

    /// The two directions share no opcode, and the wrapper is what separates the
    /// families: an inbound blob is never a GameAction and vice versa.
    #[test]
    fn the_wrapper_separates_the_two_directions() {
        let inbound = wrap(TitleEvent::AddOrSetCharacterTitle {
            title: 1,
            set_as_display: 0,
        });
        assert!(GameAction::decode(&inbound).is_err());
        let outbound = GameAction {
            sequence: 1,
            payload: ActionPayload::Title(TitleAction::SetDisplayCharacterTitle { title: 1 }),
        }
        .encode()
        .unwrap();
        assert!(TitleEventMessage::decode(&outbound).is_none());
    }
}

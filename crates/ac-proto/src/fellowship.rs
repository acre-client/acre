//! The fellowship actions — `specs/net/messages-outbound.md` §3.13 (`CM_Fellowship`).
//!
//! `CM_Fellowship` is the smallest complete library in the protocol: **exactly seven
//! `Event_*` senders** and no eighth (§3.13.2 — the band is contiguous in the image and
//! every symbol in it is one of these seven, one of §3.14's seven dispatchers, or one
//! of eight local notices that never touch the wire). All seven are here.
//!
//! Nothing here changes the frame: every one is an ordinary `0xF7B1` GameAction in the
//! §3.1 frame on queue 3, walking the same six-call send path the other six `CM_*`
//! bands walk (`6 + 2·strings` calls, §6L `[A4]`), and **six of the seven are a single
//! `u32`, sixteen bytes on the wire**.
//!
//! ## The three things a codec written from the names gets wrong
//!
//! - **`0x00A3` and `0x00A4` exist in BOTH directions with different payload
//!   meanings.** Outbound `0x00A3` carries a *disband flag*; inbound `0x00A3` carries
//!   *which fellow left* ([`crate::fellowevents`]). Nothing in the opcode separates
//!   them — only the wrapper and the queue do (`0xF7B1` on 3 against `0xF7B0` on 9), so
//!   a codec keyed on the opcode alone decodes a departure as a disband request. That
//!   is why [`FellowshipAction::read`] is reached only from *inside*
//!   [`crate::outbound::GameAction::decode`], never from a raw offset.
//! - **Three of the seven words are not object ids** (§3.13.3). `0x00A3`'s is a
//!   *disband flag* — the Quit button sends 0 and the Disband button sends 1 through
//!   the same sender; there is no "quit this person" form. `0x00A6`'s is the fellowship
//!   *panel's visibility*, a subscribe/unsubscribe toggle the server uses to decide
//!   whether to keep streaming `0x02C0` vitals — not a request for data. `0x0291`'s is
//!   the **new** openness, which the client has already flipped locally before sending.
//! - **`0x00A2 FellowshipCreate` writes its STRING FIRST.** The layout is
//!   `{String name, u32 share_xp}`, not `{u32 share_xp, String name}` — and **no
//!   byte-exact test can tell those apart**, because both consume the same bytes in the
//!   same total length. §6L `[A3]` reads the order out of the sender's own instruction
//!   stream in both builds; the unit test at the bottom of this file pins it at the
//!   field offsets, because the parity walk cannot.
//!
//! ## What is deliberately NOT here
//!
//! - **Neither share flag is a fellowship action** (§3.13.7). Share loot and share XP
//!   are `PlayerModule` checkbox bits published the instant they move as
//!   `CM_Character::Event_PlayerOptionChangedEvent 0x0005`; `0x00A2`'s second word only
//!   *snapshots* share XP at creation, and there is no message anywhere that changes an
//!   existing fellowship's `_share_xp`.
//! - **The invite answer is not on this band.** A recruit arrives as a `CM_Character`
//!   ConfirmationRequest **type 4** and Yes/No goes back as `Event_ConfirmationResponse`
//!   — an unspecified band, so `10.2` alone cannot *accept* an invitation.
//! - **The six local refusals and the compound Quit** (§3.13.4 / §3.13.5) are
//!   `ac_social::fellowship`'s, over these bytes. This crate owns byte layout only.
//!
//! Verified by `cargo xtask parity social-action`.

use crate::wire::{CodecError, PString, Reader, Writer};
use ac_types::ObjectId;

/// The seven `CM_Fellowship` sender opcodes (§3.13.2). The space is split in two —
/// five contiguous at `0x00A2`–`0x00A6` and two at `0x0290`–`0x0291`, added later.
pub mod opcode {
    /// `{String name, u32 share_xp}` — the **string is first**. The only sender in the
    /// band that carries one, and the only one that is not 16 bytes.
    pub const CREATE: u32 = 0x00A2;
    /// `{u32 disband}` — 0 from the Quit button, 1 from the Disband button. **Also an
    /// inbound opcode, with a different meaning.**
    pub const QUIT: u32 = 0x00A3;
    /// `{u32 fellow}` — remove someone else. **Also an inbound opcode.**
    pub const DISMISS: u32 = 0x00A4;
    /// `{u32 fellow}` — invite the object selected **in the world**.
    pub const RECRUIT: u32 = 0x00A5;
    /// `{u32 panel_open}` — the panel's visibility: a subscribe / unsubscribe toggle.
    pub const UPDATE_REQUEST: u32 = 0x00A6;
    /// `{u32 new_leader}` — the row selected **in the panel's list box**.
    pub const ASSIGN_NEW_LEADER: u32 = 0x0290;
    /// `{u32 open}` — the **new** openness, already flipped locally.
    pub const CHANGE_OPENNESS: u32 = 0x0291;

    /// All seven in opcode order — the recognition set, filtered on *after* the
    /// `0xF7B1` wrapper and never from a raw offset.
    pub const ALL: [u32; 7] = [
        CREATE,
        QUIT,
        DISMISS,
        RECRUIT,
        UPDATE_REQUEST,
        ASSIGN_NEW_LEADER,
        CHANGE_OPENNESS,
    ];

    /// The two the server also sends, with a different payload meaning (§3.13.2).
    pub const REUSED_INBOUND: [u32; 2] = [QUIT, DISMISS];
}

/// One `CM_Fellowship` action payload (§3.13.2).
///
/// The three non-id words are named for what they carry rather than for the button
/// that sends them, because §3.13.3 is the whole point: a field called `fellow` on
/// `0x00A3` would be wrong in a way nothing on the wire could catch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FellowshipAction {
    /// `0x00A2` — create a fellowship called `name`, snapshotting the sender's own
    /// Share XP option into `share_xp`. **String first.** The client sends whatever is
    /// in the entry box, including an empty string.
    Create { name: PString, share_xp: u32 },
    /// `0x00A3` — leave (`disband == 0`) or dissolve (`disband == 1`). You can only
    /// remove *yourself* with this; removing someone else is [`Self::Dismiss`].
    Quit { disband: u32 },
    /// `0x00A4` — remove `fellow`, who must not be you.
    Dismiss { fellow: ObjectId },
    /// `0x00A5` — invite `fellow`, taken from the **world** selection.
    Recruit { fellow: ObjectId },
    /// `0x00A6` — the panel opened (`panel_open == 1`) or closed (`0`). A subscription
    /// toggle: the server answers a 1 by keeping the `0x02C0` vitals stream running.
    UpdateRequest { panel_open: u32 },
    /// `0x0290` — hand leadership to `new_leader`, taken from the **list** selection.
    AssignNewLeader { new_leader: ObjectId },
    /// `0x0291` — the **new** openness. The client has already flipped its own
    /// `_open_fellow` and repainted the button before this goes out.
    ChangeOpenness { open: u32 },
}

impl FellowshipAction {
    pub fn opcode(&self) -> u32 {
        use self::opcode as o;
        match self {
            FellowshipAction::Create { .. } => o::CREATE,
            FellowshipAction::Quit { .. } => o::QUIT,
            FellowshipAction::Dismiss { .. } => o::DISMISS,
            FellowshipAction::Recruit { .. } => o::RECRUIT,
            FellowshipAction::UpdateRequest { .. } => o::UPDATE_REQUEST,
            FellowshipAction::AssignNewLeader { .. } => o::ASSIGN_NEW_LEADER,
            FellowshipAction::ChangeOpenness { .. } => o::CHANGE_OPENNESS,
        }
    }

    /// The client symbol, for matching a log line against a decompiler window.
    /// `ChangeFellowOpeness` is the client's own typo and is kept so the symbol can be
    /// found (§3.13.2).
    pub fn client_symbol(&self) -> &'static str {
        match self {
            FellowshipAction::Create { .. } => "CM_Fellowship::Event_Create",
            FellowshipAction::Quit { .. } => "CM_Fellowship::Event_Quit",
            FellowshipAction::Dismiss { .. } => "CM_Fellowship::Event_Dismiss",
            FellowshipAction::Recruit { .. } => "CM_Fellowship::Event_Recruit",
            FellowshipAction::UpdateRequest { .. } => "CM_Fellowship::Event_UpdateRequest",
            FellowshipAction::AssignNewLeader { .. } => "CM_Fellowship::Event_AssignNewLeader",
            FellowshipAction::ChangeOpenness { .. } => "CM_Fellowship::Event_ChangeFellowOpeness",
        }
    }

    /// The object id this action names, for the three that name one.
    ///
    /// `0x00A3`, `0x00A6` and `0x0291` answer `None` — their word is a flag, and
    /// §3.13.3 is that the difference is invisible on the wire.
    pub fn subject(&self) -> Option<ObjectId> {
        match *self {
            FellowshipAction::Dismiss { fellow } | FellowshipAction::Recruit { fellow } => {
                Some(fellow)
            }
            FellowshipAction::AssignNewLeader { new_leader } => Some(new_leader),
            _ => None,
        }
    }

    /// Recognise and decode one payload. `None` means "not one of the seven" — the
    /// caller's other decoders get it. Called from inside
    /// [`crate::outbound::GameAction::decode`], never from a raw offset, which is what
    /// keeps the inbound `0x00A3` / `0x00A4` out.
    pub fn read(op: u32, r: &mut Reader<'_>) -> Option<Result<FellowshipAction, CodecError>> {
        if !opcode::ALL.contains(&op) {
            return None;
        }
        Some(Self::read_inner(op, r))
    }

    fn read_inner(op: u32, r: &mut Reader<'_>) -> Result<FellowshipAction, CodecError> {
        use self::opcode as o;
        Ok(match op {
            // The string is FIRST. §6L [A3]; see the module docs.
            o::CREATE => FellowshipAction::Create {
                name: r.pstring()?,
                share_xp: r.u32()?,
            },
            o::QUIT => FellowshipAction::Quit { disband: r.u32()? },
            o::DISMISS => FellowshipAction::Dismiss {
                fellow: ObjectId(r.u32()?),
            },
            o::RECRUIT => FellowshipAction::Recruit {
                fellow: ObjectId(r.u32()?),
            },
            o::UPDATE_REQUEST => FellowshipAction::UpdateRequest {
                panel_open: r.u32()?,
            },
            o::ASSIGN_NEW_LEADER => FellowshipAction::AssignNewLeader {
                new_leader: ObjectId(r.u32()?),
            },
            o::CHANGE_OPENNESS => FellowshipAction::ChangeOpenness { open: r.u32()? },
            _ => unreachable!("read() filtered on opcode::ALL"),
        })
    }

    pub fn write(&self, w: &mut Writer) {
        match self {
            FellowshipAction::Create { name, share_xp } => {
                w.pstring(name);
                w.u32(*share_xp);
            }
            FellowshipAction::Quit { disband } => w.u32(*disband),
            FellowshipAction::Dismiss { fellow } | FellowshipAction::Recruit { fellow } => {
                w.u32(fellow.raw())
            }
            FellowshipAction::UpdateRequest { panel_open } => w.u32(*panel_open),
            FellowshipAction::AssignNewLeader { new_leader } => w.u32(new_leader.raw()),
            FellowshipAction::ChangeOpenness { open } => w.u32(*open),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::outbound::{ActionPayload, GameAction};

    fn round_trip(a: FellowshipAction) -> Vec<u8> {
        let m = GameAction {
            sequence: 11,
            payload: ActionPayload::Fellowship(a.clone()),
        };
        let bytes = m.encode().expect("encode");
        let back = GameAction::decode(&bytes).expect("decode");
        assert_eq!(back.payload, ActionPayload::Fellowship(a));
        bytes
    }

    /// §3.13.1: six of the seven are a single `u32` and every one of those six is
    /// **16 bytes on the wire** — no fellowship action has ever had another size.
    #[test]
    fn the_six_one_word_senders_are_sixteen_bytes() {
        for a in [
            FellowshipAction::Quit { disband: 1 },
            FellowshipAction::Dismiss {
                fellow: ObjectId(0x5000_0001),
            },
            FellowshipAction::Recruit {
                fellow: ObjectId(0x5000_0002),
            },
            FellowshipAction::UpdateRequest { panel_open: 1 },
            FellowshipAction::AssignNewLeader {
                new_leader: ObjectId(0x5000_0003),
            },
            FellowshipAction::ChangeOpenness { open: 0 },
        ] {
            assert_eq!(round_trip(a.clone()).len(), 16, "{a:?}");
        }
    }

    /// **§3.13.2's trap, pinned at the field offsets** — the parity walk cannot reach
    /// it, because `{String, u32}` and `{u32, String}` consume the same bytes in the
    /// same total length whenever the fields are degenerate.
    ///
    /// The frame is 12 bytes, so the string's `u16` length prefix must sit at blob
    /// offset **12** and the share-XP word at the end. A codec with the fields the
    /// other way round puts a `1` where the length belongs and still round-trips.
    #[test]
    fn create_writes_its_string_first() {
        let bytes = round_trip(FellowshipAction::Create {
            name: PString::new("Fellows"),
            share_xp: 1,
        });
        // 12 frame + 2 len + 7 text + 3 pad + 4 share_xp = 28.
        assert_eq!(bytes.len(), 28);
        assert_eq!(u16::from_le_bytes(bytes[12..14].try_into().unwrap()), 7);
        assert_eq!(&bytes[14..21], b"Fellows");
        assert_eq!(u32::from_le_bytes(bytes[24..28].try_into().unwrap()), 1);
    }

    /// §3.13.5: `Event_Create` sends whatever is in the name box, **including an empty
    /// string**. Nothing local refuses it.
    #[test]
    fn create_accepts_an_empty_name() {
        let bytes = round_trip(FellowshipAction::Create {
            name: PString::new(""),
            share_xp: 0,
        });
        assert_eq!(bytes.len(), 20); // 12 + 2 len + 2 pad + 4
    }

    /// §3.13.3: the two flag senders carry values that are not object ids, and
    /// [`FellowshipAction::subject`] must not claim otherwise.
    #[test]
    fn flag_words_are_not_subjects() {
        assert_eq!(FellowshipAction::Quit { disband: 1 }.subject(), None);
        assert_eq!(
            FellowshipAction::UpdateRequest { panel_open: 1 }.subject(),
            None
        );
        assert_eq!(FellowshipAction::ChangeOpenness { open: 1 }.subject(), None);
        assert_eq!(
            FellowshipAction::Recruit {
                fellow: ObjectId(7)
            }
            .subject(),
            Some(ObjectId(7))
        );
    }

    /// The two opcodes that exist in both directions are named as such, so a caller
    /// cannot forget that wrapper + queue is the only separator.
    #[test]
    fn the_two_reused_opcodes_are_declared() {
        assert_eq!(opcode::REUSED_INBOUND, [0x00A3, 0x00A4]);
        for op in opcode::REUSED_INBOUND {
            assert!(opcode::ALL.contains(&op));
        }
    }
}

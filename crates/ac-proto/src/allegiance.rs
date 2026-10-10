//! The allegiance actions — `specs/net/messages-outbound.md` §3.14 (`CM_Allegiance`).
//!
//! `CM_Allegiance` is the **largest** `CM_*` library in the protocol — **twenty-seven
//! `Event_*` senders** against `CM_Fellowship`'s seven — and there is no
//! twenty-eighth: §3.14 reads the band as contiguous in the image, every symbol in it
//! one of these twenty-seven, one of §3.15's three dispatchers, or one of four local
//! notices. All twenty-seven are here.
//!
//! Every one is an ordinary `0xF7B1` GameAction in the §3.1 frame on queue 3, on the
//! same six-call send path (`6 + 2·strings` calls, §6M `[A4]`). **Field order is wire
//! order** in §3.14.2's table, and this module's variants list their fields in it.
//!
//! ## Where these come from — the exact inverse of `CM_Fellowship`
//!
//! Twenty-four of the twenty-seven are reached only from `@allegiance …` / `@motd …`
//! **chat commands**; only swear, break and the subscribe toggle come from
//! `gmAllegianceUI` (§3.14). So a client with no allegiance panel can still exercise
//! almost the whole band from a command parser — where a client with no *fellowship*
//! panel cannot send a single fellowship message.
//!
//! ## The three traps
//!
//! - **`0x003B` and `0x003C` write their two fields in OPPOSITE orders** (§3.14.3).
//!   Both carry one string and one `u32`, they are adjacent in the opcode space and
//!   they are emitted by two branches of the same command — and `0x003B` puts the
//!   **character name first** while `0x003C` puts the **officer level first**. No
//!   byte-exact round trip can catch a codec that gets one of them backwards; the unit
//!   tests at the bottom of this file pin both at the field offsets. `0x0041` and
//!   `0x0277`, the other two mixed senders, agree with `0x003B` and put the string
//!   first.
//! - **`0x001E BreakAllegiance` is not constructible without inbound state**
//!   (§3.14.4). The Break button sends your *patron's* id — looked up in the tree the
//!   last `0x0020` built, not known from the button — and the Kick button sends a
//!   *vassal's*. `ac_social::allegiance` owns that lookup; this module owns the word.
//! - **`0x001F UpdateRequest` is a subscribe toggle, not a poll** (§3.14.5), exactly
//!   as `CM_Fellowship`'s `0x00A6` is. The client sends `1` when the panel opens and
//!   `0` when it closes, and the server pushes `0x0020` whenever the tree changes
//!   thereafter — which is why 11,547 requests answer 131,978 updates.
//!
//! ## Two holes and eighteen silences, stated rather than implied
//!
//! `0x0032` and `0x02A4` sit inside the opcode runs and are **stored by no sender in
//! either build**; whether the server accepts anything there is not observable from
//! the client. And **eighteen of the twenty-seven have zero witnesses** in the retail
//! partition with four more under ten (§3.14.2), so for most of this module the
//! evidence is the two client builds and not the wire. `social-action` gates the
//! silent eighteen **absent**, which is what keeps their layouts from being quietly
//! untested.
//!
//! Verified by `cargo xtask parity social-action`.

use crate::wire::{CodecError, PString, Reader, Writer};
use ac_types::ObjectId;

/// The twenty-seven `CM_Allegiance` sender opcodes (§3.14.2), in four runs:
/// `0x001D`–`0x001F`, `0x0030`–`0x0042`, `0x0254`–`0x0256`, and
/// `0x0277`/`0x027B`/`0x02A0`–`0x02AB`.
pub mod opcode {
    /// `{u32 patron}` — from the swear dialog's OK.
    pub const SWEAR_ALLEGIANCE: u32 = 0x001D;
    /// `{u32 target}` — your patron (Break) or a vassal (Kick). §3.14.4.
    pub const BREAK_ALLEGIANCE: u32 = 0x001E;
    /// `{u32 panel_open}` — a subscribe / unsubscribe toggle, not a poll.
    pub const UPDATE_REQUEST: u32 = 0x001F;
    /// *(empty)* — `@allegiance name`.
    pub const QUERY_ALLEGIANCE_NAME: u32 = 0x0030;
    /// *(empty)* — `@allegiance name clear`.
    pub const CLEAR_ALLEGIANCE_NAME: u32 = 0x0031;
    /// `{str name}` — `@allegiance name <name>`.
    pub const SET_ALLEGIANCE_NAME: u32 = 0x0033;
    /// `{str character, u32 level}` — **the string is first.**
    pub const SET_ALLEGIANCE_OFFICER: u32 = 0x003B;
    /// `{u32 level, str title}` — **the word is first.** The trap of §3.14.3.
    pub const SET_ALLEGIANCE_OFFICER_TITLE: u32 = 0x003C;
    /// *(empty)* — list the three officer titles.
    pub const LIST_ALLEGIANCE_OFFICER_TITLES: u32 = 0x003D;
    /// *(empty)* — reset them to the defaults.
    pub const CLEAR_ALLEGIANCE_OFFICER_TITLES: u32 = 0x003E;
    /// `{u32 action}` — `eAllegianceLockAction`, §3.14.6.
    pub const DO_ALLEGIANCE_LOCK_ACTION: u32 = 0x003F;
    /// `{str character}` — `@allegiance lock bypass <name>`, which is **not** on
    /// `0x003F` despite being spelled as a lock subcommand.
    pub const SET_ALLEGIANCE_APPROVED_VASSAL: u32 = 0x0040;
    /// `{str character, u32 gagged}` — string first.
    pub const ALLEGIANCE_CHAT_GAG: u32 = 0x0041;
    /// `{u32 action}` — `eAllegianceHouseAction`, §3.14.6.
    pub const DO_ALLEGIANCE_HOUSE_ACTION: u32 = 0x0042;
    /// `{str motd}` — `@motd <text>`.
    pub const SET_MOTD: u32 = 0x0254;
    /// *(empty)* — `@motd`.
    pub const QUERY_MOTD: u32 = 0x0255;
    /// *(empty)* — `@motd clear`.
    pub const CLEAR_MOTD: u32 = 0x0256;
    /// `{str character, u32 account}` — string first.
    pub const BREAK_ALLEGIANCE_BOOT: u32 = 0x0277;
    /// `{str character}` — `@allegiance info <name>`; answered by `0x027C`.
    pub const ALLEGIANCE_INFO_REQUEST: u32 = 0x027B;
    /// `{str character, str reason}` — two strings, in that order.
    pub const ALLEGIANCE_CHAT_BOOT: u32 = 0x02A0;
    /// `{str character}`.
    pub const ADD_ALLEGIANCE_BAN: u32 = 0x02A1;
    /// `{str character}`.
    pub const REMOVE_ALLEGIANCE_BAN: u32 = 0x02A2;
    /// *(empty)*.
    pub const LIST_ALLEGIANCE_BANS: u32 = 0x02A3;
    /// `{str character}`.
    pub const REMOVE_ALLEGIANCE_OFFICER: u32 = 0x02A5;
    /// *(empty)*.
    pub const LIST_ALLEGIANCE_OFFICERS: u32 = 0x02A6;
    /// *(empty)*.
    pub const CLEAR_ALLEGIANCE_OFFICERS: u32 = 0x02A7;
    /// *(empty)* — `@allegiance hometown`, the second most common sender in the band.
    pub const RECALL_ALLEGIANCE_HOMETOWN: u32 = 0x02AB;

    /// All twenty-seven in opcode order — the recognition set, filtered on *after* the
    /// `0xF7B1` wrapper.
    pub const ALL: [u32; 27] = [
        SWEAR_ALLEGIANCE,
        BREAK_ALLEGIANCE,
        UPDATE_REQUEST,
        QUERY_ALLEGIANCE_NAME,
        CLEAR_ALLEGIANCE_NAME,
        SET_ALLEGIANCE_NAME,
        SET_ALLEGIANCE_OFFICER,
        SET_ALLEGIANCE_OFFICER_TITLE,
        LIST_ALLEGIANCE_OFFICER_TITLES,
        CLEAR_ALLEGIANCE_OFFICER_TITLES,
        DO_ALLEGIANCE_LOCK_ACTION,
        SET_ALLEGIANCE_APPROVED_VASSAL,
        ALLEGIANCE_CHAT_GAG,
        DO_ALLEGIANCE_HOUSE_ACTION,
        SET_MOTD,
        QUERY_MOTD,
        CLEAR_MOTD,
        BREAK_ALLEGIANCE_BOOT,
        ALLEGIANCE_INFO_REQUEST,
        ALLEGIANCE_CHAT_BOOT,
        ADD_ALLEGIANCE_BAN,
        REMOVE_ALLEGIANCE_BAN,
        LIST_ALLEGIANCE_BANS,
        REMOVE_ALLEGIANCE_OFFICER,
        LIST_ALLEGIANCE_OFFICERS,
        CLEAR_ALLEGIANCE_OFFICERS,
        RECALL_ALLEGIANCE_HOMETOWN,
    ];

    /// The two holes inside the runs (§3.14.2): stored by no sender in either build.
    /// Named so a reader does not assume a gap means an unread opcode.
    pub const HOLES: [u32; 2] = [0x0032, 0x02A4];
}

/// One `CM_Allegiance` action payload (§3.14.2). **Field order is wire order.**
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AllegianceAction {
    /// `0x001D` — swear to `patron`. The *answer* is a `CM_Character`
    /// ConfirmationRequest **type 1** on the other player's client, not anything here.
    SwearAllegiance { patron: ObjectId },
    /// `0x001E` — break with `target`: your own patron, or a vassal you are kicking.
    /// Both ids come out of the stored tree (§3.14.4).
    BreakAllegiance { target: ObjectId },
    /// `0x001F` — the panel opened (`1`) or closed (`0`).
    UpdateRequest { panel_open: u32 },
    /// `0x0030` — ask what the allegiance is called.
    QueryAllegianceName,
    /// `0x0031` — clear the name.
    ClearAllegianceName,
    /// `0x0033` — set the name.
    SetAllegianceName { name: PString },
    /// `0x003B` — make `character` an officer at `level` (1…3). **String first.**
    SetAllegianceOfficer { character: PString, level: u32 },
    /// `0x003C` — rename officer rung `level` to `title`. **Word first** — the exact
    /// opposite of its neighbour, and the trap §3.14.3 exists for.
    SetAllegianceOfficerTitle { level: u32, title: PString },
    /// `0x003D` — list the three officer titles.
    ListAllegianceOfficerTitles,
    /// `0x003E` — reset the officer titles.
    ClearAllegianceOfficerTitles,
    /// `0x003F` — an `eAllegianceLockAction` (§3.14.6 / `types/enums.md` §9.5).
    DoAllegianceLockAction { action: u32 },
    /// `0x0040` — approve `character` to bypass the lock.
    SetAllegianceApprovedVassal { character: PString },
    /// `0x0041` — gag or ungag `character` on allegiance chat. **String first.**
    AllegianceChatGag { character: PString, gagged: u32 },
    /// `0x0042` — an `eAllegianceHouseAction` (§3.14.6).
    DoAllegianceHouseAction { action: u32 },
    /// `0x0254` — set the message of the day.
    SetMotd { motd: PString },
    /// `0x0255` — ask for it.
    QueryMotd,
    /// `0x0256` — clear it.
    ClearMotd,
    /// `0x0277` — boot `character` (or their whole `account`) out of the allegiance.
    /// **String first.**
    BreakAllegianceBoot { character: PString, account: u32 },
    /// `0x027B` — `@allegiance info <name>`, answered by `0x027C`.
    AllegianceInfoRequest { character: PString },
    /// `0x02A0` — boot `character` off allegiance chat, with a `reason`.
    AllegianceChatBoot { character: PString, reason: PString },
    /// `0x02A1` — ban `character` from the allegiance.
    AddAllegianceBan { character: PString },
    /// `0x02A2` — lift that ban.
    RemoveAllegianceBan { character: PString },
    /// `0x02A3` — list the bans. The ban list is only ever a chat answer; it is never
    /// a field of the profile (`messages-inbound.md` §3.15.4's version 5).
    ListAllegianceBans,
    /// `0x02A5` — strip `character` of their officer rank.
    RemoveAllegianceOfficer { character: PString },
    /// `0x02A6` — list the officers.
    ListAllegianceOfficers,
    /// `0x02A7` — clear them all.
    ClearAllegianceOfficers,
    /// `0x02AB` — recall to the allegiance hometown.
    RecallAllegianceHometown,
}

impl AllegianceAction {
    pub fn opcode(&self) -> u32 {
        use self::opcode as o;
        use AllegianceAction as A;
        match self {
            A::SwearAllegiance { .. } => o::SWEAR_ALLEGIANCE,
            A::BreakAllegiance { .. } => o::BREAK_ALLEGIANCE,
            A::UpdateRequest { .. } => o::UPDATE_REQUEST,
            A::QueryAllegianceName => o::QUERY_ALLEGIANCE_NAME,
            A::ClearAllegianceName => o::CLEAR_ALLEGIANCE_NAME,
            A::SetAllegianceName { .. } => o::SET_ALLEGIANCE_NAME,
            A::SetAllegianceOfficer { .. } => o::SET_ALLEGIANCE_OFFICER,
            A::SetAllegianceOfficerTitle { .. } => o::SET_ALLEGIANCE_OFFICER_TITLE,
            A::ListAllegianceOfficerTitles => o::LIST_ALLEGIANCE_OFFICER_TITLES,
            A::ClearAllegianceOfficerTitles => o::CLEAR_ALLEGIANCE_OFFICER_TITLES,
            A::DoAllegianceLockAction { .. } => o::DO_ALLEGIANCE_LOCK_ACTION,
            A::SetAllegianceApprovedVassal { .. } => o::SET_ALLEGIANCE_APPROVED_VASSAL,
            A::AllegianceChatGag { .. } => o::ALLEGIANCE_CHAT_GAG,
            A::DoAllegianceHouseAction { .. } => o::DO_ALLEGIANCE_HOUSE_ACTION,
            A::SetMotd { .. } => o::SET_MOTD,
            A::QueryMotd => o::QUERY_MOTD,
            A::ClearMotd => o::CLEAR_MOTD,
            A::BreakAllegianceBoot { .. } => o::BREAK_ALLEGIANCE_BOOT,
            A::AllegianceInfoRequest { .. } => o::ALLEGIANCE_INFO_REQUEST,
            A::AllegianceChatBoot { .. } => o::ALLEGIANCE_CHAT_BOOT,
            A::AddAllegianceBan { .. } => o::ADD_ALLEGIANCE_BAN,
            A::RemoveAllegianceBan { .. } => o::REMOVE_ALLEGIANCE_BAN,
            A::ListAllegianceBans => o::LIST_ALLEGIANCE_BANS,
            A::RemoveAllegianceOfficer { .. } => o::REMOVE_ALLEGIANCE_OFFICER,
            A::ListAllegianceOfficers => o::LIST_ALLEGIANCE_OFFICERS,
            A::ClearAllegianceOfficers => o::CLEAR_ALLEGIANCE_OFFICERS,
            A::RecallAllegianceHometown => o::RECALL_ALLEGIANCE_HOMETOWN,
        }
    }

    /// The object id this action names — only the two that name one.
    ///
    /// `0x001F`'s word is a panel flag and the two action senders carry an enumerated
    /// action; nineteen more name a character by **string**, which is a different thing
    /// and deliberately not folded in here.
    pub fn subject(&self) -> Option<ObjectId> {
        match *self {
            AllegianceAction::SwearAllegiance { patron } => Some(patron),
            AllegianceAction::BreakAllegiance { target } => Some(target),
            _ => None,
        }
    }

    /// Recognise and decode one payload. `None` means "not one of the twenty-seven".
    /// Called from inside [`crate::outbound::GameAction::decode`].
    pub fn read(op: u32, r: &mut Reader<'_>) -> Option<Result<AllegianceAction, CodecError>> {
        if !opcode::ALL.contains(&op) {
            return None;
        }
        Some(Self::read_inner(op, r))
    }

    fn read_inner(op: u32, r: &mut Reader<'_>) -> Result<AllegianceAction, CodecError> {
        use self::opcode as o;
        use AllegianceAction as A;
        Ok(match op {
            o::SWEAR_ALLEGIANCE => A::SwearAllegiance {
                patron: ObjectId(r.u32()?),
            },
            o::BREAK_ALLEGIANCE => A::BreakAllegiance {
                target: ObjectId(r.u32()?),
            },
            o::UPDATE_REQUEST => A::UpdateRequest {
                panel_open: r.u32()?,
            },
            o::QUERY_ALLEGIANCE_NAME => A::QueryAllegianceName,
            o::CLEAR_ALLEGIANCE_NAME => A::ClearAllegianceName,
            o::SET_ALLEGIANCE_NAME => A::SetAllegianceName { name: r.pstring()? },
            // String FIRST — §3.14.3.
            o::SET_ALLEGIANCE_OFFICER => A::SetAllegianceOfficer {
                character: r.pstring()?,
                level: r.u32()?,
            },
            // Word FIRST — the sibling that goes the other way.
            o::SET_ALLEGIANCE_OFFICER_TITLE => A::SetAllegianceOfficerTitle {
                level: r.u32()?,
                title: r.pstring()?,
            },
            o::LIST_ALLEGIANCE_OFFICER_TITLES => A::ListAllegianceOfficerTitles,
            o::CLEAR_ALLEGIANCE_OFFICER_TITLES => A::ClearAllegianceOfficerTitles,
            o::DO_ALLEGIANCE_LOCK_ACTION => A::DoAllegianceLockAction { action: r.u32()? },
            o::SET_ALLEGIANCE_APPROVED_VASSAL => A::SetAllegianceApprovedVassal {
                character: r.pstring()?,
            },
            o::ALLEGIANCE_CHAT_GAG => A::AllegianceChatGag {
                character: r.pstring()?,
                gagged: r.u32()?,
            },
            o::DO_ALLEGIANCE_HOUSE_ACTION => A::DoAllegianceHouseAction { action: r.u32()? },
            o::SET_MOTD => A::SetMotd { motd: r.pstring()? },
            o::QUERY_MOTD => A::QueryMotd,
            o::CLEAR_MOTD => A::ClearMotd,
            o::BREAK_ALLEGIANCE_BOOT => A::BreakAllegianceBoot {
                character: r.pstring()?,
                account: r.u32()?,
            },
            o::ALLEGIANCE_INFO_REQUEST => A::AllegianceInfoRequest {
                character: r.pstring()?,
            },
            o::ALLEGIANCE_CHAT_BOOT => A::AllegianceChatBoot {
                character: r.pstring()?,
                reason: r.pstring()?,
            },
            o::ADD_ALLEGIANCE_BAN => A::AddAllegianceBan {
                character: r.pstring()?,
            },
            o::REMOVE_ALLEGIANCE_BAN => A::RemoveAllegianceBan {
                character: r.pstring()?,
            },
            o::LIST_ALLEGIANCE_BANS => A::ListAllegianceBans,
            o::REMOVE_ALLEGIANCE_OFFICER => A::RemoveAllegianceOfficer {
                character: r.pstring()?,
            },
            o::LIST_ALLEGIANCE_OFFICERS => A::ListAllegianceOfficers,
            o::CLEAR_ALLEGIANCE_OFFICERS => A::ClearAllegianceOfficers,
            o::RECALL_ALLEGIANCE_HOMETOWN => A::RecallAllegianceHometown,
            _ => unreachable!("read() filtered on opcode::ALL"),
        })
    }

    pub fn write(&self, w: &mut Writer) {
        use AllegianceAction as A;
        match self {
            A::SwearAllegiance { patron } => w.u32(patron.raw()),
            A::BreakAllegiance { target } => w.u32(target.raw()),
            A::UpdateRequest { panel_open } => w.u32(*panel_open),
            A::QueryAllegianceName
            | A::ClearAllegianceName
            | A::ListAllegianceOfficerTitles
            | A::ClearAllegianceOfficerTitles
            | A::QueryMotd
            | A::ClearMotd
            | A::ListAllegianceBans
            | A::ListAllegianceOfficers
            | A::ClearAllegianceOfficers
            | A::RecallAllegianceHometown => {}
            A::SetAllegianceName { name } => w.pstring(name),
            A::SetAllegianceOfficer { character, level } => {
                w.pstring(character);
                w.u32(*level);
            }
            A::SetAllegianceOfficerTitle { level, title } => {
                w.u32(*level);
                w.pstring(title);
            }
            A::DoAllegianceLockAction { action } | A::DoAllegianceHouseAction { action } => {
                w.u32(*action)
            }
            A::SetAllegianceApprovedVassal { character }
            | A::AllegianceInfoRequest { character }
            | A::AddAllegianceBan { character }
            | A::RemoveAllegianceBan { character }
            | A::RemoveAllegianceOfficer { character } => w.pstring(character),
            A::AllegianceChatGag { character, gagged } => {
                w.pstring(character);
                w.u32(*gagged);
            }
            A::SetMotd { motd } => w.pstring(motd),
            A::BreakAllegianceBoot { character, account } => {
                w.pstring(character);
                w.u32(*account);
            }
            A::AllegianceChatBoot { character, reason } => {
                w.pstring(character);
                w.pstring(reason);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::outbound::{ActionPayload, GameAction};

    fn round_trip(a: AllegianceAction) -> Vec<u8> {
        let m = GameAction {
            sequence: 3,
            payload: ActionPayload::Allegiance(a.clone()),
        };
        let bytes = m.encode().expect("encode");
        let back = GameAction::decode(&bytes).expect("decode");
        assert_eq!(back.payload, ActionPayload::Allegiance(a));
        bytes
    }

    /// §3.14.2: nine senders carry nothing at all — twelve bytes, wrapper and opcode.
    #[test]
    fn the_nine_empty_senders_are_twelve_bytes() {
        use AllegianceAction as A;
        for a in [
            A::QueryAllegianceName,
            A::ClearAllegianceName,
            A::ListAllegianceOfficerTitles,
            A::ClearAllegianceOfficerTitles,
            A::QueryMotd,
            A::ClearMotd,
            A::ListAllegianceBans,
            A::ListAllegianceOfficers,
            A::ClearAllegianceOfficers,
            A::RecallAllegianceHometown,
        ] {
            assert_eq!(round_trip(a.clone()).len(), 12, "{a:?}");
        }
    }

    /// **§3.14.3's trap, pinned at the field offsets in BOTH directions.** The parity
    /// walk is blind to it — neither sender has a witness in the whole retail
    /// partition, and even if both did, `{str, u32}` and `{u32, str}` are the same
    /// byte count. What separates them is *where* the `u16` length prefix sits.
    #[test]
    fn the_two_officer_senders_write_opposite_orders() {
        // 0x003B: the name's length prefix is at blob offset 12; the level is last.
        let b = round_trip(AllegianceAction::SetAllegianceOfficer {
            character: PString::new("Astyrrian"),
            level: 3,
        });
        assert_eq!(b.len(), 12 + 2 + 9 + 1 + 4);
        assert_eq!(u16::from_le_bytes(b[12..14].try_into().unwrap()), 9);
        assert_eq!(u32::from_le_bytes(b[24..28].try_into().unwrap()), 3);

        // 0x003C: the LEVEL is at blob offset 12 and the title's prefix at 16.
        let b = round_trip(AllegianceAction::SetAllegianceOfficerTitle {
            level: 3,
            title: PString::new("Castellan"),
        });
        assert_eq!(b.len(), 12 + 4 + 2 + 9 + 1);
        assert_eq!(u32::from_le_bytes(b[12..16].try_into().unwrap()), 3);
        assert_eq!(u16::from_le_bytes(b[16..18].try_into().unwrap()), 9);
    }

    /// §3.14.3's second half: the other two mixed senders agree with `0x003B` and put
    /// the string first. Pinned the same way, for the same reason.
    #[test]
    fn the_other_two_mixed_senders_put_the_string_first() {
        for a in [
            AllegianceAction::AllegianceChatGag {
                character: PString::new("Vassal"),
                gagged: 1,
            },
            AllegianceAction::BreakAllegianceBoot {
                character: PString::new("Vassal"),
                account: 1,
            },
        ] {
            let b = round_trip(a.clone());
            assert_eq!(
                u16::from_le_bytes(b[12..14].try_into().unwrap()),
                6,
                "{a:?}"
            );
            assert_eq!(&b[14..20], b"Vassal");
            assert_eq!(u32::from_le_bytes(b[20..24].try_into().unwrap()), 1);
        }
    }

    /// `0x02A0` is the one sender with two strings and no word, and their order is
    /// character then reason.
    #[test]
    fn chat_boot_carries_two_strings_in_order() {
        let b = round_trip(AllegianceAction::AllegianceChatBoot {
            character: PString::new("Vassal"),
            reason: PString::new("spam"),
        });
        assert_eq!(u16::from_le_bytes(b[12..14].try_into().unwrap()), 6);
        assert_eq!(&b[14..20], b"Vassal");
        assert_eq!(u16::from_le_bytes(b[20..22].try_into().unwrap()), 4);
        assert_eq!(&b[22..26], b"spam");
    }

    /// §3.14.2: the twenty-seven are exactly twenty-seven and the two holes are not
    /// among them.
    #[test]
    fn the_band_is_twenty_seven_with_two_holes() {
        assert_eq!(opcode::ALL.len(), 27);
        let mut sorted = opcode::ALL;
        sorted.sort_unstable();
        assert_eq!(sorted, opcode::ALL, "the table is not in opcode order");
        for hole in opcode::HOLES {
            assert!(!opcode::ALL.contains(&hole), "{hole:#06x} is not a sender");
        }
    }
}

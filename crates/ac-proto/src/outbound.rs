//! Outbound (client→server) messages — the GameAction frame and the
//! movement + chat subset of `specs/net/messages-outbound.md`.
//!
//! Every game action is `{u32 0xF7B1, u32 sequence, u32 action_opcode, payload}`
//! (§3.1) carried on **queueID 3** (§3.2). The `sequence` comes from one
//! process-global counter shared across *all* action types, pre-incremented so the
//! first action sent is 1; issuing it is the session layer's job — this crate only
//! carries the value. The outbound wrapper has **no `iid`** (8 bytes before the
//! opcode), unlike the inbound 12-byte `WOrderHdr` (§4).
//!
//! Typed payloads cover the §3.4 table except `TurnToEvent` (0xF649), whose layout
//! the spec marks DERIVED-partial — it decodes as [`ActionPayload::Other`], as does
//! every out-of-scope GameAction (magic, trade, … — outbound §5). The two specified
//! payload *families* live beside this module and ride the same frame:
//! [`crate::items`] (§3.8) and [`crate::combat`] (§3.9).

use crate::allegiance::AllegianceAction;
use crate::chat::ChatAction;
use crate::combat::CombatAction;
use crate::fellowship::FellowshipAction;
use crate::friends::FriendAction;
use crate::interact::InteractAction;
use crate::items::ItemAction;
use crate::magic::MagicAction;
use crate::titles::TitleAction;
use crate::trade::TradeAction;
use crate::train::TrainAction;
use crate::vendor::VendorAction;
use crate::wire::{CodecError, PString, Reader, Writer};
use ac_types::{LandcellId, ObjectId};

/// The `OrderHdr` wrapper magic: the client→server ordered-action opcode.
pub const GAME_ACTION_MAGIC: u32 = 0xF7B1;

/// The client→server GameAction opcode table (outbound §3.4) — movement + chat.
pub mod opcode {
    pub use super::GAME_ACTION_MAGIC;

    pub const MOVE_TO_STATE: u32 = 0xF61C;
    pub const AUTONOMOUS_POSITION: u32 = 0xF753;
    pub const JUMP: u32 = 0xF61B;
    pub const JUMP_NON_AUTONOMOUS: u32 = 0xF7C9;
    pub const DO_MOVEMENT_COMMAND: u32 = 0xF61E;
    pub const STOP_MOVEMENT_COMMAND: u32 = 0xF661;
    pub const AUTONOMY_LEVEL: u32 = 0xF752;
    /// Payload DERIVED-partial (§3.5.4) — never decoded here, only named.
    pub const TURN_TO_EVENT: u32 = 0xF649;
    pub const TALK: u32 = 0x0015;
    pub const TALK_DIRECT: u32 = 0x0032;
    /// ACE calls this `Tell`; same wire (§4).
    pub const TALK_DIRECT_BY_NAME: u32 = 0x005D;
    pub const EMOTE: u32 = 0x01DF;
    pub const SOUL_EMOTE: u32 = 0x01E1;
    pub const SET_AFK_MESSAGE: u32 = 0x0010;
    /// `CM_Writing::Event_SetInscription` (§3.23, A·R242).
    pub const SET_INSCRIPTION: u32 = 0x00BF;
    pub const SET_AFK_MODE: u32 = 0x000F;
    /// `CM_Character::Event_PlayerOptionChangedEvent` (`messages-outbound.md`
    /// §3.13.7). **Not a `CM_Communication` or `CM_Fellowship` sender** — it is on the
    /// `CM_Character` band — but it is the only wire message the five fellowship
    /// controls have, so §3.13.7 is where it is specified and this is where it lives.
    pub const PLAYER_OPTION_CHANGED: u32 = 0x0005;
    /// `CM_Character::Event_RequestPing` (`messages-outbound.md` §3.19) — the
    /// **smallest GameAction in the client**: opcode and nothing else, so the whole
    /// blob is twelve bytes. Sent only by the Link Status window
    /// (`ui/panels.md` §6.14) and answered by `0x01EA ReturnPing`, which is equally
    /// empty: the round trip is timed entirely client-side.
    pub const REQUEST_PING: u32 = 0x01E9;
    /// `CM_Item::Event_QueryItemMana` (`messages-outbound.md` §3.9.6's twin, A·R221)
    /// — `0x01BF QueryHealth`'s item twin: one `u32 object`, `0` the unsubscribe, the
    /// same §3.1 frame, sent by `gmToolbarUI::HandleSelectionChanged` for an owned,
    /// non-attackable selection (`ui/panels.md` §6.1.2). No send gate.
    pub const QUERY_ITEM_MANA: u32 = 0x0263;
    /// `CM_Social::Event_AbandonContract` (`ui/contracts.md` §3.4, A·R344) — `{u32
    /// contract_id}`, 16 bytes; the Contracts tab's Abandon button. No send gate.
    pub const ABANDON_CONTRACT: u32 = crate::contracts::opcode::ABANDON_CONTRACT;
    /// `CM_Advocate::Event_Teleport` (`messages-outbound.md` §3.26, A·R356) — `{PString
    /// target, Position}`, 48 bytes from the world map. Its only caller is
    /// `gmMapUI::ListenToElementMessage`'s press arm, gated on `PlayerIsPSR` (`ui/map.md` §5).
    pub const ADVOCATE_TELEPORT: u32 = 0x00D6;
    /// `CM_Character::Event_SpellbookFilterEvent` (`messages-outbound.md` §3.20.4, A·R256)
    /// — `{u32 mask}`, the `types/enums.md` §7.5.2 `SpellbookFilter`; 16-byte blob. The one
    /// caller is `gmSpellbookUI::UpdateFilter`, and only when the mask changed
    /// (`ui/panels.md` §6.4.1).
    pub const SPELLBOOK_FILTER_EVENT: u32 = 0x0286;
    /// `CM_Character::Event_AddSpellFavorite` (`messages-outbound.md` §3.20.3, A·R256) —
    /// `{u32 spell, i32 index, i32 bank}`, 24-byte blob; the spell bar's one add sender
    /// (`ui/panels.md` §6.4.2). The server echoes nothing.
    pub const ADD_SPELL_FAVORITE: u32 = 0x01E3;
    /// `CM_Character::Event_RemoveSpellFavorite` (§3.20.3) — `{u32 spell, i32 bank}`,
    /// 20-byte blob; sent at a bar row's drag START and by a bank's purge.
    pub const REMOVE_SPELL_FAVORITE: u32 = 0x01E4;
    /// `CM_Character::Event_SetDesiredComponentLevel` (`messages-outbound.md` §3.20, A·R256)
    /// — `{u32 wcid, i32 amount}`, 20-byte blob; the components panel's desired-level
    /// commit and reset, and `@fillcomps clear`'s `(0, −1)` (`ui/panels.md` §6.4.3). No
    /// inbound echo.
    pub const SET_DESIRED_COMPONENT_LEVEL: u32 = 0x0224;
    /// `CM_Writing::Event_BookData` (`ui/book.md` §1, item BK1) — `{u32 book}`; sent only
    /// after a FAILED add-page answer (§4.4).
    pub const BOOK_DATA: u32 = 0x00AA;
    /// `CM_Writing::Event_BookModifyPage` (`ui/book.md` §1) — `{u32 book, i32 page, String text}`.
    pub const BOOK_MODIFY_PAGE: u32 = 0x00AB;
    /// `CM_Writing::Event_BookAddPage` (`ui/book.md` §1) — `{u32 book}`.
    pub const BOOK_ADD_PAGE: u32 = 0x00AC;
    /// `CM_Writing::Event_BookDeletePage` (`ui/book.md` §1) — `{u32 book, i32 page}`.
    pub const BOOK_DELETE_PAGE: u32 = 0x00AD;
    /// `CM_Writing::Event_BookPageData` (`ui/book.md` §1) — `{u32 book, i32 page}`.
    pub const BOOK_PAGE_DATA: u32 = 0x00AE;
    /// `CM_Character::Event_QueryAge` (`messages-outbound.md` §3.20.4, A·R256) — `{u32
    /// target}`, 16-byte blob; `@age` (`ui/chat.md` row 92), target 0 = yourself.
    pub const QUERY_AGE: u32 = 0x01C2;
    /// `CM_Character::Event_QueryBirth` (§3.20.4) — `{u32 target}`, always 0; `@birth`.
    pub const QUERY_BIRTH: u32 = 0x01C4;
    /// `CM_Character::Event_ClearPlayerConsentList` (§3.20.4) — empty; `@consent clear`.
    pub const CLEAR_PLAYER_CONSENT_LIST: u32 = 0x0216;
    /// `CM_Character::Event_DisplayPlayerConsentList` (§3.20.4) — empty; `@consent who`.
    pub const DISPLAY_PLAYER_CONSENT_LIST: u32 = 0x0217;
    /// `CM_Character::Event_RemoveFromPlayerConsentList` (§3.20.4) — `{String name}`;
    /// `@consent remove <name>`.
    pub const REMOVE_FROM_PLAYER_CONSENT_LIST: u32 = 0x0218;
    /// `CM_Character::Event_AddPlayerPermission` (§3.20.4) — `{String name}`; `@permit add`.
    pub const ADD_PLAYER_PERMISSION: u32 = 0x0219;
    /// `CM_Character::Event_RemovePlayerPermission` (§3.20.4) — `{String name}`;
    /// `@permit remove`.
    pub const REMOVE_PLAYER_PERMISSION: u32 = 0x021A;
    /// `CM_Admin::Event_AbuseLogRequest` (§3.20.4, A·R402) — `{String name, i32 code,
    /// String text}`; `code` is always the literal 1 (`gmAbuseUI::ReportAbuse`, `ui/panels.md`
    /// §6.41, item AB1).
    pub const ABUSE_LOG_REQUEST: u32 = 0x0140;
    /// `CM_Character::Event_FinishBarber` (§3.20.4; `ui/barber.md` §5, A·R466) — fourteen DIDs
    /// then two `i32`s, the `0x0075` StartBarber words in the same order (item BARBER1).
    pub const FINISH_BARBER: u32 = 0x0311;
    /// `CM_Character::Event_AddShortCut` (`messages-outbound.md` §3.20) — one hotbar
    /// well assigned. A bare `ShortCutData` with **no count word**; the count-prefixed
    /// form is the one that rides inside `0x01A1`'s `PlayerModule`.
    pub const ADD_SHORTCUT: u32 = 0x019C;
    /// `CM_Character::Event_RemoveShortCut` (§3.20) — one hotbar well cleared.
    pub const REMOVE_SHORTCUT: u32 = 0x019D;
    /// `CM_Character::Event_CharacterOptionsEvent` (§3.20.2) — the bulk save: the
    /// client's whole packed `PlayerModule`, and the message that persists window
    /// placements across a relogin.
    pub const CHARACTER_OPTIONS_EVENT: u32 = 0x01A1;
    /// `CM_Character::Event_LoginCompleteNotification` (`messages-outbound.md`
    /// §3.7.4) — the message that **ends** world entry. Empty, like
    /// [`REQUEST_PING`], so the whole blob is twelve bytes; sent on **every
    /// arrival**, the login and each teleport alike. A server is entitled to
    /// discard [`CHARACTER_OPTIONS_EVENT`] until it has seen this, and vanilla
    /// ACE does — which is why it is specified beside the entry trio rather
    /// than with the other actions.
    pub const LOGIN_COMPLETE: u32 = 0x00A1;
}

/// The movement `Position` (§3.3): a **fixed 32-byte** block — `u32 objcell_id`,
/// origin, then the **full quaternion** `(w, x, y, z)`. No flags word, no
/// compression; this is *not* the flagged `PositionPack` used in object creation.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Position {
    pub objcell: LandcellId,
    pub origin: [f32; 3],
    /// `(qw, qx, qy, qz)` — wire order.
    pub quat: [f32; 4],
}

impl Position {
    pub fn read(r: &mut Reader<'_>) -> Result<Position, CodecError> {
        Ok(Position {
            objcell: LandcellId(r.u32()?),
            origin: [r.f32()?, r.f32()?, r.f32()?],
            quat: [r.f32()?, r.f32()?, r.f32()?, r.f32()?],
        })
    }
    pub fn write(&self, w: &mut Writer) {
        w.u32(self.objcell.raw());
        for v in self.origin {
            w.f32(v);
        }
        for v in self.quat {
            w.f32(v);
        }
    }
}

/// The four `u16` timestamps that follow the position in every movement action.
/// They belong to the **message**, not to `Position` (§4).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Timestamps {
    pub instance: u16,
    pub server_control: u16,
    pub teleport: u16,
    pub force_position: u16,
}

impl Timestamps {
    fn read(r: &mut Reader<'_>) -> Result<Timestamps, CodecError> {
        Ok(Timestamps {
            instance: r.u16()?,
            server_control: r.u16()?,
            teleport: r.u16()?,
            force_position: r.u16()?,
        })
    }
    fn write(&self, w: &mut Writer) {
        w.u16(self.instance);
        w.u16(self.server_control);
        w.u16(self.teleport);
        w.u16(self.force_position);
    }
}

/// One entry of the `RawMotionState` command list: `u16 command`, `u16 stamp`
/// (low 15 bits; bit `0x8000` flags a non-zero `value`), `u32 value`. The list was
/// never exercised in captures (DERIVED); the stamp is carried verbatim.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RawCommand {
    pub command: u16,
    pub stamp: u16,
    pub value: u32,
}

/// The movement command state (§3.3): a `u32` header whose low 11 bits are
/// presence flags (ascending bit order on the wire) and whose bits 11–15 are the
/// command-list length. A field is present **only when it differs from its
/// default** — `None` here means "at default, omitted on the wire", which is the
/// faithful codec model given that the spec names no numeric value for the
/// hold-key defaults. The documented numeric defaults are the `DEFAULT_*` consts.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct RawMotionState {
    /// Bit 0x001; present when ≠ `HoldKey_None`.
    pub current_holdkey: Option<u32>,
    /// Bit 0x002; present when ≠ [`RawMotionState::DEFAULT_STYLE`].
    pub current_style: Option<u32>,
    /// Bit 0x004; present when ≠ [`RawMotionState::DEFAULT_FORWARD_COMMAND`].
    pub forward_command: Option<u32>,
    /// Bit 0x008; present when ≠ `HoldKey_Invalid`.
    pub forward_holdkey: Option<u32>,
    /// Bit 0x010; present when ≠ 1.0.
    pub forward_speed: Option<f32>,
    /// Bit 0x020; present when ≠ 0.
    pub sidestep_command: Option<u32>,
    /// Bit 0x040; present when ≠ `HoldKey_Invalid`.
    pub sidestep_holdkey: Option<u32>,
    /// Bit 0x080; present when ≠ 1.0.
    pub sidestep_speed: Option<f32>,
    /// Bit 0x100; present when ≠ 0.
    pub turn_command: Option<u32>,
    /// Bit 0x200; present when ≠ `HoldKey_Invalid`.
    pub turn_holdkey: Option<u32>,
    /// Bit 0x400; present when ≠ 1.0.
    pub turn_speed: Option<f32>,
    /// `command_count` entries from bits 11–15 of the header (max 31).
    pub commands: Vec<RawCommand>,
}

impl RawMotionState {
    pub const DEFAULT_STYLE: u32 = 0x8000_003D;
    pub const DEFAULT_FORWARD_COMMAND: u32 = 0x4100_0003;
    pub const DEFAULT_SPEED: f32 = 1.0;

    pub fn read(r: &mut Reader<'_>) -> Result<RawMotionState, CodecError> {
        let header = r.u32()?;
        // Bits 0–10 presence, 11–15 count; anything above is undefined by §3.3
        // and would not survive the byte-exact re-encode — reject it loudly.
        if header >> 16 != 0 {
            return Err(CodecError::UndefinedHeaderBits { header });
        }
        let mut s = RawMotionState::default();
        if header & 0x001 != 0 {
            s.current_holdkey = Some(r.u32()?);
        }
        if header & 0x002 != 0 {
            s.current_style = Some(r.u32()?);
        }
        if header & 0x004 != 0 {
            s.forward_command = Some(r.u32()?);
        }
        if header & 0x008 != 0 {
            s.forward_holdkey = Some(r.u32()?);
        }
        if header & 0x010 != 0 {
            s.forward_speed = Some(r.f32()?);
        }
        if header & 0x020 != 0 {
            s.sidestep_command = Some(r.u32()?);
        }
        if header & 0x040 != 0 {
            s.sidestep_holdkey = Some(r.u32()?);
        }
        if header & 0x080 != 0 {
            s.sidestep_speed = Some(r.f32()?);
        }
        if header & 0x100 != 0 {
            s.turn_command = Some(r.u32()?);
        }
        if header & 0x200 != 0 {
            s.turn_holdkey = Some(r.u32()?);
        }
        if header & 0x400 != 0 {
            s.turn_speed = Some(r.f32()?);
        }
        let count = (header >> 11) & 0x1F;
        for _ in 0..count {
            s.commands.push(RawCommand {
                command: r.u16()?,
                stamp: r.u16()?,
                value: r.u32()?,
            });
        }
        Ok(s)
    }

    fn header(&self) -> Result<u32, CodecError> {
        if self.commands.len() > 31 {
            return Err(CodecError::TooManyCommands {
                n: self.commands.len(),
            });
        }
        let mut h = (self.commands.len() as u32) << 11;
        for (bit, set) in [
            (0x001, self.current_holdkey.is_some()),
            (0x002, self.current_style.is_some()),
            (0x004, self.forward_command.is_some()),
            (0x008, self.forward_holdkey.is_some()),
            (0x010, self.forward_speed.is_some()),
            (0x020, self.sidestep_command.is_some()),
            (0x040, self.sidestep_holdkey.is_some()),
            (0x080, self.sidestep_speed.is_some()),
            (0x100, self.turn_command.is_some()),
            (0x200, self.turn_holdkey.is_some()),
            (0x400, self.turn_speed.is_some()),
        ] {
            if set {
                h |= bit;
            }
        }
        Ok(h)
    }

    pub fn write(&self, w: &mut Writer) -> Result<(), CodecError> {
        w.u32(self.header()?);
        if let Some(v) = self.current_holdkey {
            w.u32(v);
        }
        if let Some(v) = self.current_style {
            w.u32(v);
        }
        if let Some(v) = self.forward_command {
            w.u32(v);
        }
        if let Some(v) = self.forward_holdkey {
            w.u32(v);
        }
        if let Some(v) = self.forward_speed {
            w.f32(v);
        }
        if let Some(v) = self.sidestep_command {
            w.u32(v);
        }
        if let Some(v) = self.sidestep_holdkey {
            w.u32(v);
        }
        if let Some(v) = self.sidestep_speed {
            w.f32(v);
        }
        if let Some(v) = self.turn_command {
            w.u32(v);
        }
        if let Some(v) = self.turn_holdkey {
            w.u32(v);
        }
        if let Some(v) = self.turn_speed {
            w.f32(v);
        }
        for c in &self.commands {
            w.u16(c.command);
            w.u16(c.stamp);
            w.u32(c.value);
        }
        Ok(())
    }
}

/// MoveToState (0xF61C, §3.5.1) — the movement-state stream.
#[derive(Debug, Clone, PartialEq)]
pub struct MoveToState {
    pub motion: RawMotionState,
    pub position: Position,
    pub timestamps: Timestamps,
    /// Bit 0 = `contact`, bit 1 = `longjump_mode` (meanings DERIVED).
    pub flags: u8,
}

impl MoveToState {
    pub const FLAG_CONTACT: u8 = 0x01;
    pub const FLAG_LONGJUMP: u8 = 0x02;
}

/// AutonomousPosition (0xF753, §3.5.2) — MoveToState minus the motion state, with
/// a plain `contact` byte.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AutonomousPosition {
    pub position: Position,
    pub timestamps: Timestamps,
    pub contact: u8,
}

/// Jump (0xF61B, §3.5.3) — carries velocity, no contact/flag byte.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Jump {
    pub extent: f32,
    pub velocity: [f32; 3],
    pub position: Position,
    pub timestamps: Timestamps,
}

/// A GameAction's typed payload (§3.4/§3.5). `Other` carries every opcode outside
/// the movement/chat subset (and `TurnToEvent`) verbatim.
#[derive(Debug, Clone, PartialEq)]
pub enum ActionPayload {
    MoveToState(MoveToState),
    AutonomousPosition(AutonomousPosition),
    Jump(Jump),
    JumpNonAutonomous {
        extent: f32,
    },
    DoMovementCommand {
        motion: u32,
        speed: f32,
        holdkey: u32,
    },
    StopMovementCommand {
        motion: u32,
        holdkey: u32,
    },
    AutonomyLevel {
        level: u32,
    },
    Talk {
        text: PString,
    },
    TalkDirect {
        message: PString,
        target: ObjectId,
    },
    TalkDirectByName {
        message: PString,
        target: PString,
    },
    Emote {
        text: PString,
    },
    SoulEmote {
        text: PString,
    },
    SetAfkMessage {
        text: PString,
    },
    /// `0x00BF SetInscription {u32 object, String inscription}` (§3.23): the examined
    /// item and the whole new text, `""` to erase.
    SetInscription {
        object: u32,
        inscription: PString,
    },
    SetAfkMode {
        afk: u32,
    },
    /// `0x0005` — one `PlayerOption` moved (`messages-outbound.md` §3.13.7,
    /// `types/enums.md` §9.4). `option` is the **dense 52-value ordinal**, not a
    /// bitfield mask: the two `options_` / `options2_` bitfields behind it are the
    /// client's own storage and never cross the wire. Published the instant a checkbox
    /// moves, for every option `CPlayerModule::IsAutoSaveOption` answers yes to.
    PlayerOptionChanged {
        option: u32,
        value: u32,
    },
    /// `0x01E9 RequestPing` (§3.19) — **empty**. The Link Status window sends it on
    /// its own clock and times `now − m_lastPingRequestTime` when the equally empty
    /// `0x01EA ReturnPing` comes back (`ui/panels.md` §6.14); a parity server only
    /// has to echo. Nothing else in the client sends it.
    RequestPing,
    /// `0x0263 QueryItemMana {u32 object}` (§3.9.6's twin) — a **subscription** like
    /// `QueryHealth`: `object` 0 unsubscribes. Answered by `0x0264`.
    QueryItemMana {
        object: u32,
    },
    /// `0x0316 AbandonContract {u32 contract_id}` (`ui/contracts.md` §3.4) — the server
    /// answers with a `0x0315` for the same id, delete 1, display 0 (§7).
    AbandonContract {
        contract_id: u32,
    },
    /// `0x00D6 Advocate_Teleport {PString target, Position}` (§3.26) — the map sends
    /// target `""`, the clicked landcell, origin (10, 10, 0), heading 0 (`ui/map.md` §5.3).
    AdvocateTeleport {
        target: PString,
        position: Position,
    },
    /// `0x0286 SpellbookFilterEvent {u32 mask}` (§3.20.4) — the spellbook's filter word
    /// after a checkbox changed it.
    SpellbookFilterEvent {
        mask: u32,
    },
    /// `0x01E3 AddSpellFavorite {spell, index, bank}` (§3.20.3) — `bank` 0…7; any
    /// `index ≥ length` is an append.
    AddSpellFavorite {
        spell: u32,
        index: i32,
        bank: i32,
    },
    /// `0x01E4 RemoveSpellFavorite {spell, bank}` (§3.20.3).
    RemoveSpellFavorite {
        spell: u32,
        bank: i32,
    },
    /// `0x0224 SetDesiredComponentLevel {wcid, amount}` (`ui/panels.md` §6.4.3).
    SetDesiredComponentLevel {
        wcid: u32,
        amount: i32,
    },
    /// `0x00AA BookData {u32 book}` (`ui/book.md` §1).
    BookData {
        book: u32,
    },
    /// `0x00AB BookModifyPage {u32 book, i32 page, String text}` (`ui/book.md` §1; 0-based page).
    BookModifyPage {
        book: u32,
        page: i32,
        text: PString,
    },
    /// `0x00AC BookAddPage {u32 book}` (`ui/book.md` §1).
    BookAddPage {
        book: u32,
    },
    /// `0x00AD BookDeletePage {u32 book, i32 page}` (`ui/book.md` §1).
    BookDeletePage {
        book: u32,
        page: i32,
    },
    /// `0x00AE BookPageData {u32 book, i32 page}` (`ui/book.md` §1).
    BookPageData {
        book: u32,
        page: i32,
    },
    /// `0x01C2 QueryAge {u32 target}` (§3.20.4) — 0 = yourself.
    QueryAge {
        target: u32,
    },
    /// `0x01C4 QueryBirth {u32 target}` (§3.20.4) — always 0.
    QueryBirth {
        target: u32,
    },
    /// `0x0216 ClearPlayerConsentList` (§3.20.4) — empty.
    ClearPlayerConsentList,
    /// `0x0217 DisplayPlayerConsentList` (§3.20.4) — empty.
    DisplayPlayerConsentList,
    /// `0x0218 RemoveFromPlayerConsentList {String name}` (§3.20.4).
    RemoveFromPlayerConsentList {
        name: PString,
    },
    /// `0x0219 AddPlayerPermission {String name}` (§3.20.4).
    AddPlayerPermission {
        name: PString,
    },
    /// `0x021A RemovePlayerPermission {String name}` (§3.20.4).
    RemovePlayerPermission {
        name: PString,
    },
    /// `0x0140 AbuseLogRequest {String name, i32 code, String text}` (§3.20.4) — the
    /// abuse form's one send; `code` = 1 at its one caller.
    AbuseLogRequest {
        name: PString,
        code: i32,
        text: PString,
    },
    /// `0x0311 FinishBarber {14 × u32 DID, i32 option1, i32 option2}` (§3.20.4, `ui/barber.md`
    /// §5) — 76 bytes with the opcode and wrapper; the barber's Apply, sent only when the
    /// appearance generation succeeded.
    FinishBarber {
        dids: [u32; 14],
        option1: i32,
        option2: i32,
    },
    /// `0x00A1 LoginComplete` (§3.7.4) — **empty**, twelve bytes on the wire, on
    /// queue 3 like every other GameAction. Sent once per ARRIVAL (§3.7.4.4:
    /// 29,782 retail instances against 4,435 world entries and 26,371 teleports),
    /// only after the player object and every contained object exist (§3.7.4.3).
    /// It does **not** gate position reporting — in 4,054 of 4,054 censused
    /// entries the client is already reporting position before it sends this.
    LoginComplete,
    /// `0x019C AddShortCut` (§3.20.1) — a bare `ShortCutData` `{i32 index, u32 object,
    /// u32 spell}`, 24 bytes on the wire. `index` is the well, **0…17**
    /// (`ShortCutManager` is a fixed array of 18). **Retail's `0x019C` never carries a
    /// spell**: all 779 captured messages have `spell == 0`, because the toolbar's
    /// drag-and-drop path only ever shortcuts an *object* — spell shortcuts reach the
    /// bar through `CM_Magic` and persist in the `PlayerModule`'s favourite-spell lists.
    ///
    /// The client writes **both halves** on every change: this message immediately, and
    /// the same row again inside the eventual bulk `0x01A1` save. A server sees the
    /// change twice and must be idempotent about it.
    AddShortCut {
        index: i32,
        object: u32,
        spell: u32,
    },
    /// `0x019D RemoveShortCut` (§3.20.1) — `{i32 index}`, 16 bytes. The sender pads the
    /// cursor to 4 after its single `i32`; that is a no-op at 16 bytes, but it is
    /// written, so the size is fixed rather than incidental.
    RemoveShortCut {
        index: i32,
    },
    /// `0x01A1 CharacterOptionsEvent` (§3.20.2) — the bulk save, carrying the whole
    /// packed `PlayerModule`. The payload is opaque **here**: `PlayerModule` is
    /// `ac-object`'s type and this crate sits underneath it, so the module is packed
    /// by its owner (`ac_object::PlayerModule::pack_save`) and handed over as bytes.
    ///
    /// Two things about those bytes are this layer's business. The module's trailing
    /// `ALIGN_PTR` is measured **from the message start**, not from the module's —
    /// which is exactly what the packer's own offset 0 means once the fixed twelve
    /// bytes of `{0xF7B1, sequence, opcode}` are in front of it. And retail sends
    /// this at most once per **480 s** of fiddling plus once on Apply and once on
    /// log-off (§3.20.2): a client that saves on every window drag floods the server.
    CharacterOptionsEvent {
        module: Vec<u8>,
    },
    /// One of §3.8's twelve `CM_Inventory` senders. They share the frame with every
    /// other GameAction; only the payload family is separate ([`crate::items`]).
    Item(ItemAction),
    /// One of §3.9's five `CM_Combat` senders — the same frame, the same queue 3, the
    /// same six-call send path ([`crate::combat`]).
    Combat(CombatAction),
    /// One of §3.10's three `CM_Magic` senders — the same frame again, and the whole
    /// client→server half of spellcasting ([`crate::magic`]).
    Magic(MagicAction),
    /// One of §3.11's four `CM_Train` senders — the same frame, the same queue 3, the
    /// same six-call send path ([`crate::train`]). The three raises sit behind a send
    /// gate and the train does not.
    Train(TrainAction),
    /// One of §3.12's eight remaining `CM_Communication` senders — the five channel
    /// actions and the three squelch actions ([`crate::chat`]). The other seven of the
    /// band's fifteen are the five local-speech variants above and the two AFK ones,
    /// which §3.5.5 specified and this enum has carried since 2.6.
    Chat(ChatAction),
    /// One of §3.13's seven `CM_Fellowship` senders ([`crate::fellowship`]) — the
    /// smallest complete library in the protocol, and the only one whose whole
    /// outbound half comes from a single UI panel. **Two of its opcodes are also
    /// inbound opcodes with different payload meanings**, which is why this variant is
    /// reached only through the `0xF7B1` wrapper.
    Fellowship(FellowshipAction),
    /// One of §3.14's twenty-seven `CM_Allegiance` senders ([`crate::allegiance`]) —
    /// the largest `CM_*` sender set in the protocol, twenty-four of them reached from
    /// `@allegiance` / `@motd` chat commands rather than from a panel.
    Allegiance(AllegianceAction),
    /// The title band's one outbound message, `0x002C SetDisplayCharacterTitle`
    /// ([`crate::titles`]). `messages-inbound.md` §3.12.3 specifies it beside the
    /// `0x002B` it provokes, which is why it lives with the events it answers.
    Title(TitleAction),
    /// One of `messages-outbound.md` §3.24's three `CM_Social` friends senders
    /// ([`crate::friends`]).
    Friends(FriendAction),
    /// One of §3.15's two `CM_Vendor` senders ([`crate::vendor`]) — the smallest
    /// library in the protocol, and the one whose senders arm §3.8.10's gate without
    /// ever checking it.
    Vendor(VendorAction),
    /// One of §3.16's six `CM_Trade` senders ([`crate::trade`]) — the most symmetric
    /// library in the protocol, whose one structure-bearing message (`0x01FA`) echoes
    /// the whole trade window back to the server.
    Trade(TradeAction),
    /// One of §3.17's twenty-eight world-interaction senders ([`crate::interact`]) —
    /// `CM_House` in full plus `CM_Character`'s recall/command family and the
    /// confirmation answer, seventeen of the housing twenty-one reachable only from
    /// an `@house` chat command.
    Interact(InteractAction),
    Other {
        opcode: u32,
        payload: Vec<u8>,
    },
}

impl ActionPayload {
    pub fn opcode(&self) -> u32 {
        match self {
            ActionPayload::MoveToState(_) => opcode::MOVE_TO_STATE,
            ActionPayload::AutonomousPosition(_) => opcode::AUTONOMOUS_POSITION,
            ActionPayload::Jump(_) => opcode::JUMP,
            ActionPayload::JumpNonAutonomous { .. } => opcode::JUMP_NON_AUTONOMOUS,
            ActionPayload::DoMovementCommand { .. } => opcode::DO_MOVEMENT_COMMAND,
            ActionPayload::StopMovementCommand { .. } => opcode::STOP_MOVEMENT_COMMAND,
            ActionPayload::AutonomyLevel { .. } => opcode::AUTONOMY_LEVEL,
            ActionPayload::Talk { .. } => opcode::TALK,
            ActionPayload::TalkDirect { .. } => opcode::TALK_DIRECT,
            ActionPayload::TalkDirectByName { .. } => opcode::TALK_DIRECT_BY_NAME,
            ActionPayload::Emote { .. } => opcode::EMOTE,
            ActionPayload::SoulEmote { .. } => opcode::SOUL_EMOTE,
            ActionPayload::SetAfkMessage { .. } => opcode::SET_AFK_MESSAGE,
            ActionPayload::SetInscription { .. } => opcode::SET_INSCRIPTION,
            ActionPayload::SetAfkMode { .. } => opcode::SET_AFK_MODE,
            ActionPayload::PlayerOptionChanged { .. } => opcode::PLAYER_OPTION_CHANGED,
            ActionPayload::RequestPing => opcode::REQUEST_PING,
            ActionPayload::QueryItemMana { .. } => opcode::QUERY_ITEM_MANA,
            ActionPayload::AbandonContract { .. } => opcode::ABANDON_CONTRACT,
            ActionPayload::AdvocateTeleport { .. } => opcode::ADVOCATE_TELEPORT,
            ActionPayload::SpellbookFilterEvent { .. } => opcode::SPELLBOOK_FILTER_EVENT,
            ActionPayload::AddSpellFavorite { .. } => opcode::ADD_SPELL_FAVORITE,
            ActionPayload::RemoveSpellFavorite { .. } => opcode::REMOVE_SPELL_FAVORITE,
            ActionPayload::SetDesiredComponentLevel { .. } => opcode::SET_DESIRED_COMPONENT_LEVEL,
            ActionPayload::BookData { .. } => opcode::BOOK_DATA,
            ActionPayload::BookModifyPage { .. } => opcode::BOOK_MODIFY_PAGE,
            ActionPayload::BookAddPage { .. } => opcode::BOOK_ADD_PAGE,
            ActionPayload::BookDeletePage { .. } => opcode::BOOK_DELETE_PAGE,
            ActionPayload::BookPageData { .. } => opcode::BOOK_PAGE_DATA,
            ActionPayload::QueryAge { .. } => opcode::QUERY_AGE,
            ActionPayload::QueryBirth { .. } => opcode::QUERY_BIRTH,
            ActionPayload::ClearPlayerConsentList => opcode::CLEAR_PLAYER_CONSENT_LIST,
            ActionPayload::DisplayPlayerConsentList => opcode::DISPLAY_PLAYER_CONSENT_LIST,
            ActionPayload::RemoveFromPlayerConsentList { .. } => {
                opcode::REMOVE_FROM_PLAYER_CONSENT_LIST
            }
            ActionPayload::AddPlayerPermission { .. } => opcode::ADD_PLAYER_PERMISSION,
            ActionPayload::RemovePlayerPermission { .. } => opcode::REMOVE_PLAYER_PERMISSION,
            ActionPayload::AbuseLogRequest { .. } => opcode::ABUSE_LOG_REQUEST,
            ActionPayload::FinishBarber { .. } => opcode::FINISH_BARBER,
            ActionPayload::LoginComplete => opcode::LOGIN_COMPLETE,
            ActionPayload::AddShortCut { .. } => opcode::ADD_SHORTCUT,
            ActionPayload::RemoveShortCut { .. } => opcode::REMOVE_SHORTCUT,
            ActionPayload::CharacterOptionsEvent { .. } => opcode::CHARACTER_OPTIONS_EVENT,
            ActionPayload::Item(a) => a.opcode(),
            ActionPayload::Combat(a) => a.opcode(),
            ActionPayload::Magic(a) => a.opcode(),
            ActionPayload::Train(a) => a.opcode(),
            ActionPayload::Chat(a) => a.opcode(),
            ActionPayload::Fellowship(a) => a.opcode(),
            ActionPayload::Allegiance(a) => a.opcode(),
            ActionPayload::Title(a) => a.opcode(),
            ActionPayload::Friends(a) => a.opcode(),
            ActionPayload::Vendor(a) => a.opcode(),
            ActionPayload::Trade(a) => a.opcode(),
            ActionPayload::Interact(a) => a.opcode(),
            ActionPayload::Other { opcode, .. } => *opcode,
        }
    }
}

/// One complete GameAction blob: the `OrderHdr` wrapper + opcode + payload.
#[derive(Debug, Clone, PartialEq)]
pub struct GameAction {
    /// `eventCounter_` — monotonic from 1, shared across all action types (§3.2).
    pub sequence: u32,
    pub payload: ActionPayload,
}

impl GameAction {
    /// Decode one complete reassembled queue-3 blob. Typed payloads enforce exact
    /// consumption; out-of-scope opcodes come back as [`ActionPayload::Other`].
    pub fn decode(blob: &[u8]) -> Result<GameAction, CodecError> {
        let mut r = Reader::new(blob);
        let magic = r.u32()?;
        if magic != GAME_ACTION_MAGIC {
            return Err(CodecError::WrongMagic {
                want: GAME_ACTION_MAGIC,
                got: magic,
            });
        }
        let sequence = r.u32()?;
        let op = r.u32()?;
        let payload = match op {
            opcode::MOVE_TO_STATE => {
                let motion = RawMotionState::read(&mut r)?;
                let position = Position::read(&mut r)?;
                let timestamps = Timestamps::read(&mut r)?;
                let flags = r.u8()?;
                r.align4()?;
                ActionPayload::MoveToState(MoveToState {
                    motion,
                    position,
                    timestamps,
                    flags,
                })
            }
            opcode::AUTONOMOUS_POSITION => {
                let position = Position::read(&mut r)?;
                let timestamps = Timestamps::read(&mut r)?;
                let contact = r.u8()?;
                r.align4()?;
                ActionPayload::AutonomousPosition(AutonomousPosition {
                    position,
                    timestamps,
                    contact,
                })
            }
            opcode::JUMP => {
                let extent = r.f32()?;
                let velocity = [r.f32()?, r.f32()?, r.f32()?];
                let position = Position::read(&mut r)?;
                let timestamps = Timestamps::read(&mut r)?;
                r.align4()?; // structurally a no-op here; §3.5.3 lists it
                ActionPayload::Jump(Jump {
                    extent,
                    velocity,
                    position,
                    timestamps,
                })
            }
            opcode::JUMP_NON_AUTONOMOUS => ActionPayload::JumpNonAutonomous { extent: r.f32()? },
            opcode::DO_MOVEMENT_COMMAND => ActionPayload::DoMovementCommand {
                motion: r.u32()?,
                speed: r.f32()?,
                holdkey: r.u32()?,
            },
            opcode::STOP_MOVEMENT_COMMAND => ActionPayload::StopMovementCommand {
                motion: r.u32()?,
                holdkey: r.u32()?,
            },
            opcode::AUTONOMY_LEVEL => ActionPayload::AutonomyLevel { level: r.u32()? },
            opcode::TALK => ActionPayload::Talk { text: r.pstring()? },
            opcode::TALK_DIRECT => ActionPayload::TalkDirect {
                message: r.pstring()?,
                target: ObjectId(r.u32()?),
            },
            opcode::TALK_DIRECT_BY_NAME => ActionPayload::TalkDirectByName {
                message: r.pstring()?,
                target: r.pstring()?,
            },
            opcode::EMOTE => ActionPayload::Emote { text: r.pstring()? },
            opcode::SOUL_EMOTE => ActionPayload::SoulEmote { text: r.pstring()? },
            opcode::SET_AFK_MESSAGE => ActionPayload::SetAfkMessage { text: r.pstring()? },
            opcode::SET_INSCRIPTION => ActionPayload::SetInscription {
                object: r.u32()?,
                inscription: r.pstring()?,
            },
            opcode::SET_AFK_MODE => ActionPayload::SetAfkMode { afk: r.u32()? },
            opcode::PLAYER_OPTION_CHANGED => ActionPayload::PlayerOptionChanged {
                option: r.u32()?,
                value: r.u32()?,
            },
            opcode::REQUEST_PING => ActionPayload::RequestPing,
            opcode::QUERY_ITEM_MANA => ActionPayload::QueryItemMana { object: r.u32()? },
            opcode::ABANDON_CONTRACT => ActionPayload::AbandonContract {
                contract_id: r.u32()?,
            },
            opcode::ADVOCATE_TELEPORT => ActionPayload::AdvocateTeleport {
                target: r.pstring()?,
                position: Position::read(&mut r)?,
            },
            opcode::SPELLBOOK_FILTER_EVENT => {
                ActionPayload::SpellbookFilterEvent { mask: r.u32()? }
            }
            opcode::ADD_SPELL_FAVORITE => ActionPayload::AddSpellFavorite {
                spell: r.u32()?,
                index: r.i32()?,
                bank: r.i32()?,
            },
            opcode::REMOVE_SPELL_FAVORITE => ActionPayload::RemoveSpellFavorite {
                spell: r.u32()?,
                bank: r.i32()?,
            },
            opcode::SET_DESIRED_COMPONENT_LEVEL => ActionPayload::SetDesiredComponentLevel {
                wcid: r.u32()?,
                amount: r.i32()?,
            },
            opcode::BOOK_DATA => ActionPayload::BookData { book: r.u32()? },
            opcode::BOOK_MODIFY_PAGE => ActionPayload::BookModifyPage {
                book: r.u32()?,
                page: r.i32()?,
                text: r.pstring()?,
            },
            opcode::BOOK_ADD_PAGE => ActionPayload::BookAddPage { book: r.u32()? },
            opcode::BOOK_DELETE_PAGE => ActionPayload::BookDeletePage {
                book: r.u32()?,
                page: r.i32()?,
            },
            opcode::BOOK_PAGE_DATA => ActionPayload::BookPageData {
                book: r.u32()?,
                page: r.i32()?,
            },
            opcode::QUERY_AGE => ActionPayload::QueryAge { target: r.u32()? },
            opcode::QUERY_BIRTH => ActionPayload::QueryBirth { target: r.u32()? },
            opcode::CLEAR_PLAYER_CONSENT_LIST => ActionPayload::ClearPlayerConsentList,
            opcode::DISPLAY_PLAYER_CONSENT_LIST => ActionPayload::DisplayPlayerConsentList,
            opcode::REMOVE_FROM_PLAYER_CONSENT_LIST => {
                ActionPayload::RemoveFromPlayerConsentList { name: r.pstring()? }
            }
            opcode::ADD_PLAYER_PERMISSION => {
                ActionPayload::AddPlayerPermission { name: r.pstring()? }
            }
            opcode::REMOVE_PLAYER_PERMISSION => {
                ActionPayload::RemovePlayerPermission { name: r.pstring()? }
            }
            opcode::ABUSE_LOG_REQUEST => ActionPayload::AbuseLogRequest {
                name: r.pstring()?,
                code: r.i32()?,
                text: r.pstring()?,
            },
            opcode::FINISH_BARBER => {
                let mut dids = [0u32; 14];
                for d in &mut dids {
                    *d = r.u32()?;
                }
                ActionPayload::FinishBarber {
                    dids,
                    option1: r.i32()?,
                    option2: r.i32()?,
                }
            }
            opcode::LOGIN_COMPLETE => ActionPayload::LoginComplete,
            opcode::ADD_SHORTCUT => ActionPayload::AddShortCut {
                index: r.i32()?,
                object: r.u32()?,
                spell: r.u32()?,
            },
            opcode::REMOVE_SHORTCUT => {
                let index = r.i32()?;
                r.align4()?;
                ActionPayload::RemoveShortCut { index }
            }
            // The module's grammar lives in `ac-object`; here it is the rest of the
            // blob, which is what makes the re-encode byte-identical either way.
            opcode::CHARACTER_OPTIONS_EVENT => ActionPayload::CharacterOptionsEvent {
                module: r.rest().to_vec(),
            },
            // §3.8's twelve. They are recognised only *through* the wrapper --
            // the reader is already 12 bytes in, so an unrelated blob whose 9th-12th
            // bytes happen to read `0x0054` can never be mistaken for a merge.
            _ => match ItemAction::read(op, &mut r) {
                Some(a) => ActionPayload::Item(a?),
                None => match CombatAction::read(op, &mut r) {
                    Some(a) => ActionPayload::Combat(a?),
                    None => match MagicAction::read(op, &mut r) {
                        Some(a) => ActionPayload::Magic(a?),
                        None => match TrainAction::read(op, &mut r) {
                            Some(a) => ActionPayload::Train(a?),
                            None => match TitleAction::read(op, &mut r) {
                                Some(a) => ActionPayload::Title(a?),
                                None => match FriendAction::read(op, &mut r)
                                    .map(|a| a.map(ActionPayload::Friends))
                                    .or_else(|| {
                                        ChatAction::read(op, &mut r)
                                            .map(|a| a.map(ActionPayload::Chat))
                                    }) {
                                    Some(a) => a?,
                                    None => match FellowshipAction::read(op, &mut r) {
                                        Some(a) => ActionPayload::Fellowship(a?),
                                        None => match AllegianceAction::read(op, &mut r) {
                                            Some(a) => ActionPayload::Allegiance(a?),
                                            None => match VendorAction::read(op, &mut r) {
                                                Some(a) => ActionPayload::Vendor(a?),
                                                None => match TradeAction::read(op, &mut r) {
                                                    Some(a) => ActionPayload::Trade(a?),
                                                    None => {
                                                        match InteractAction::read(op, &mut r) {
                                                            Some(a) => ActionPayload::Interact(a?),
                                                            None => {
                                                                return Ok(GameAction {
                                                                    sequence,
                                                                    payload: ActionPayload::Other {
                                                                        opcode: op,
                                                                        payload: r.rest().to_vec(),
                                                                    },
                                                                })
                                                            }
                                                        }
                                                    }
                                                },
                                            },
                                        },
                                    },
                                },
                            },
                        },
                    },
                },
            },
        };
        r.finish()?;
        Ok(GameAction { sequence, payload })
    }

    /// Encode the complete blob. The mirror of [`GameAction::decode`]; typed
    /// payloads reproduce captured bytes exactly (the net-msg parity bar).
    pub fn encode(&self) -> Result<Vec<u8>, CodecError> {
        let mut w = Writer::new();
        w.u32(GAME_ACTION_MAGIC);
        w.u32(self.sequence);
        w.u32(self.payload.opcode());
        match &self.payload {
            ActionPayload::MoveToState(m) => {
                m.motion.write(&mut w)?;
                m.position.write(&mut w);
                m.timestamps.write(&mut w);
                w.u8(m.flags);
                w.align4();
            }
            ActionPayload::AutonomousPosition(a) => {
                a.position.write(&mut w);
                a.timestamps.write(&mut w);
                w.u8(a.contact);
                w.align4();
            }
            ActionPayload::Jump(j) => {
                w.f32(j.extent);
                for v in j.velocity {
                    w.f32(v);
                }
                j.position.write(&mut w);
                j.timestamps.write(&mut w);
                w.align4();
            }
            ActionPayload::JumpNonAutonomous { extent } => w.f32(*extent),
            ActionPayload::DoMovementCommand {
                motion,
                speed,
                holdkey,
            } => {
                w.u32(*motion);
                w.f32(*speed);
                w.u32(*holdkey);
            }
            ActionPayload::StopMovementCommand { motion, holdkey } => {
                w.u32(*motion);
                w.u32(*holdkey);
            }
            ActionPayload::AutonomyLevel { level } => w.u32(*level),
            ActionPayload::Talk { text }
            | ActionPayload::Emote { text }
            | ActionPayload::SoulEmote { text }
            | ActionPayload::SetAfkMessage { text } => w.pstring(text),
            ActionPayload::SetInscription {
                object,
                inscription,
            } => {
                w.u32(*object);
                w.pstring(inscription);
            }
            ActionPayload::TalkDirect { message, target } => {
                w.pstring(message);
                w.u32(target.raw());
            }
            ActionPayload::TalkDirectByName { message, target } => {
                w.pstring(message);
                w.pstring(target);
            }
            ActionPayload::SetAfkMode { afk } => w.u32(*afk),
            ActionPayload::QueryItemMana { object } => w.u32(*object),
            ActionPayload::AbandonContract { contract_id } => w.u32(*contract_id),
            ActionPayload::AdvocateTeleport { target, position } => {
                w.pstring(target);
                position.write(&mut w);
            }
            ActionPayload::SpellbookFilterEvent { mask } => w.u32(*mask),
            ActionPayload::AddSpellFavorite { spell, index, bank } => {
                w.u32(*spell);
                w.i32(*index);
                w.i32(*bank);
            }
            ActionPayload::RemoveSpellFavorite { spell, bank } => {
                w.u32(*spell);
                w.i32(*bank);
            }
            ActionPayload::SetDesiredComponentLevel { wcid, amount } => {
                w.u32(*wcid);
                w.i32(*amount);
            }
            ActionPayload::PlayerOptionChanged { option, value } => {
                w.u32(*option);
                w.u32(*value);
            }
            ActionPayload::QueryAge { target } | ActionPayload::QueryBirth { target } => {
                w.u32(*target)
            }
            ActionPayload::BookData { book } | ActionPayload::BookAddPage { book } => w.u32(*book),
            ActionPayload::BookModifyPage { book, page, text } => {
                w.u32(*book);
                w.i32(*page);
                w.pstring(text);
            }
            ActionPayload::BookDeletePage { book, page }
            | ActionPayload::BookPageData { book, page } => {
                w.u32(*book);
                w.i32(*page);
            }
            ActionPayload::RemoveFromPlayerConsentList { name }
            | ActionPayload::AddPlayerPermission { name }
            | ActionPayload::RemovePlayerPermission { name } => w.pstring(name),
            ActionPayload::AbuseLogRequest { name, code, text } => {
                w.pstring(name);
                w.i32(*code);
                w.pstring(text);
            }
            ActionPayload::FinishBarber {
                dids,
                option1,
                option2,
            } => {
                for d in dids {
                    w.u32(*d);
                }
                w.i32(*option1);
                w.i32(*option2);
            }
            // §3.19: the opcode IS the message — nothing follows it (§3.20.4's two
            // consent-list senders are empty the same way).
            ActionPayload::RequestPing
            | ActionPayload::LoginComplete
            | ActionPayload::ClearPlayerConsentList
            | ActionPayload::DisplayPlayerConsentList => {}
            ActionPayload::AddShortCut {
                index,
                object,
                spell,
            } => {
                w.i32(*index);
                w.u32(*object);
                w.u32(*spell);
            }
            ActionPayload::RemoveShortCut { index } => {
                w.i32(*index);
                // §3.20: the sender pads to 4 after the single `i32` — a no-op here,
                // written because the sender writes it.
                w.align4();
            }
            // `PlayerModule::Pack` wrote its own trailing pad against the message
            // start, so there is nothing left to align here.
            ActionPayload::CharacterOptionsEvent { module } => w.bytes(module),
            ActionPayload::Item(a) => a.write(&mut w),
            ActionPayload::Combat(a) => a.write(&mut w),
            ActionPayload::Magic(a) => a.write(&mut w),
            ActionPayload::Train(a) => a.write(&mut w),
            ActionPayload::Chat(a) => a.write(&mut w),
            ActionPayload::Fellowship(a) => a.write(&mut w),
            ActionPayload::Allegiance(a) => a.write(&mut w),
            ActionPayload::Title(a) => a.write(&mut w),
            ActionPayload::Friends(a) => a.write(&mut w),
            ActionPayload::Vendor(a) => a.write(&mut w),
            ActionPayload::Trade(a) => a.write(&mut w),
            ActionPayload::Interact(a) => a.write(&mut w),
            ActionPayload::Other { payload, .. } => w.bytes(payload),
        }
        Ok(w.into_inner())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pos() -> Position {
        Position {
            objcell: LandcellId(0xA9B4_0015),
            origin: [42.5, -17.25, 0.005],
            quat: [0.6, 0.0, 0.0, -0.8],
        }
    }

    fn roundtrip(action: GameAction) -> Vec<u8> {
        let bytes = action.encode().unwrap();
        let back = GameAction::decode(&bytes).unwrap();
        assert_eq!(back, action);
        let again = back.encode().unwrap();
        assert_eq!(again, bytes, "re-encode not byte-identical");
        bytes
    }

    #[test]
    fn talk_roundtrip() {
        let bytes = roundtrip(GameAction {
            sequence: 1,
            payload: ActionPayload::Talk {
                text: PString::new("hello"),
            },
        });
        // OrderHdr(8) + opcode(4) + len(2) + 5 text, padded to 4.
        assert_eq!(bytes.len(), 20);
        assert_eq!(&bytes[0..4], &0xF7B1u32.to_le_bytes());
    }

    #[test]
    fn chat_variants_roundtrip() {
        for payload in [
            ActionPayload::TalkDirect {
                message: PString::new("psst"),
                target: ObjectId(0x5000_0001),
            },
            ActionPayload::TalkDirectByName {
                message: PString::new("a tell"),
                target: PString::new("Validus"),
            },
            ActionPayload::Emote {
                text: PString::new("waves."),
            },
            ActionPayload::SoulEmote {
                text: PString::new("kneels low."),
            },
            ActionPayload::SetAfkMessage {
                text: PString::new("brb"),
            },
            ActionPayload::SetAfkMode { afk: 1 },
            // §3.13.7's option sender: the ordinal, then the value.
            ActionPayload::PlayerOptionChanged {
                option: 0x11,
                value: 1,
            },
        ] {
            roundtrip(GameAction {
                sequence: 7,
                payload,
            });
        }
    }

    #[test]
    fn movement_commands_roundtrip() {
        for payload in [
            ActionPayload::JumpNonAutonomous { extent: 0.75 },
            ActionPayload::DoMovementCommand {
                motion: 0x4400_0007,
                speed: 1.5,
                holdkey: 0,
            },
            ActionPayload::StopMovementCommand {
                motion: 0x4400_0007,
                holdkey: 0,
            },
            ActionPayload::AutonomyLevel { level: 2 },
        ] {
            roundtrip(GameAction {
                sequence: 3,
                payload,
            });
        }
    }

    #[test]
    fn move_to_state_roundtrip_and_alignment() {
        let bytes = roundtrip(GameAction {
            sequence: 100,
            payload: ActionPayload::MoveToState(MoveToState {
                motion: RawMotionState {
                    forward_command: Some(0x4500_0005),
                    turn_command: Some(0x6500_000D),
                    ..RawMotionState::default()
                },
                position: pos(),
                timestamps: Timestamps {
                    instance: 1,
                    server_control: 2,
                    teleport: 0,
                    force_position: 4,
                },
                flags: MoveToState::FLAG_CONTACT,
            }),
        });
        // 12 + RawMotionState(4+8) + Position(32) + 4×u16 + flags(1) + pad(3).
        assert_eq!(bytes.len(), 68);
        assert_eq!(bytes.len() % 4, 0);
        // Header: bits 0x004 | 0x100, zero commands.
        assert_eq!(u32::from_le_bytes(bytes[12..16].try_into().unwrap()), 0x104);
    }

    #[test]
    fn autonomous_position_and_jump_roundtrip() {
        let bytes = roundtrip(GameAction {
            sequence: 8,
            payload: ActionPayload::AutonomousPosition(AutonomousPosition {
                position: pos(),
                timestamps: Timestamps::default(),
                contact: 1,
            }),
        });
        assert_eq!(bytes.len(), 12 + 32 + 8 + 4); // contact byte padded to 4
        let bytes = roundtrip(GameAction {
            sequence: 9,
            payload: ActionPayload::Jump(Jump {
                extent: 1.0,
                velocity: [0.0, 2.5, -4.0],
                position: pos(),
                timestamps: Timestamps::default(),
            }),
        });
        assert_eq!(bytes.len(), 12 + 16 + 32 + 8); // already 4-aligned, no pad
    }

    #[test]
    fn raw_motion_state_default_is_empty_header() {
        let mut w = Writer::new();
        RawMotionState::default().write(&mut w).unwrap();
        assert_eq!(w.into_inner(), 0u32.to_le_bytes());
    }

    #[test]
    fn raw_motion_state_command_list_roundtrip() {
        let s = RawMotionState {
            commands: vec![
                RawCommand {
                    command: 3,
                    stamp: 0x8001, // top bit: non-zero extra value
                    value: 42,
                },
                RawCommand {
                    command: 4,
                    stamp: 2,
                    value: 0,
                },
            ],
            ..RawMotionState::default()
        };
        let mut w = Writer::new();
        s.write(&mut w).unwrap();
        let buf = w.into_inner();
        // count 2 in bits 11-15, no presence bits.
        assert_eq!(u32::from_le_bytes(buf[0..4].try_into().unwrap()), 2 << 11);
        let mut r = Reader::new(&buf);
        assert_eq!(RawMotionState::read(&mut r).unwrap(), s);
        r.finish().unwrap();
    }

    #[test]
    fn raw_motion_state_rejects_undefined_header_bits() {
        let buf = 0x0001_0000u32.to_le_bytes();
        let mut r = Reader::new(&buf);
        assert_eq!(
            RawMotionState::read(&mut r),
            Err(CodecError::UndefinedHeaderBits {
                header: 0x0001_0000
            })
        );
    }

    #[test]
    fn raw_motion_state_truncated_command_list_errors() {
        // Header promises one command, buffer ends after it.
        let buf = (1u32 << 11).to_le_bytes();
        let mut r = Reader::new(&buf);
        assert!(matches!(
            RawMotionState::read(&mut r),
            Err(CodecError::Truncated { .. })
        ));
    }

    #[test]
    fn raw_motion_state_rejects_oversized_command_list() {
        let s = RawMotionState {
            commands: vec![
                RawCommand {
                    command: 0,
                    stamp: 0,
                    value: 0
                };
                32
            ],
            ..RawMotionState::default()
        };
        assert_eq!(
            s.write(&mut Writer::new()),
            Err(CodecError::TooManyCommands { n: 32 })
        );
    }

    #[test]
    fn wrong_magic_and_short_blobs_error() {
        // Inbound WOrderHdr magic in the outbound decoder: a codec that reuses
        // the inbound header outbound is wrong (§4) — reject it.
        let mut w = Writer::new();
        w.u32(0xF7B0);
        w.u32(1);
        w.u32(opcode::TALK);
        assert_eq!(
            GameAction::decode(&w.into_inner()),
            Err(CodecError::WrongMagic {
                want: 0xF7B1,
                got: 0xF7B0
            })
        );
        for n in [0, 3, 8, 11] {
            assert!(matches!(
                GameAction::decode(&vec![0xB1; n]),
                Err(CodecError::Truncated { .. }) | Err(CodecError::WrongMagic { .. })
            ));
        }
    }

    /// §3.20.2: the bulk save is the twelve-byte frame plus the packed module
    /// verbatim, and the module's own trailing pad is measured from the message
    /// start — so a payload that is already 4-aligned leaves the blob 4-aligned.
    #[test]
    fn character_options_event_carries_the_module_verbatim() {
        let module: Vec<u8> = (0..40u8).collect();
        let bytes = roundtrip(GameAction {
            sequence: 9,
            payload: ActionPayload::CharacterOptionsEvent {
                module: module.clone(),
            },
        });
        assert_eq!(bytes.len(), 12 + module.len());
        assert_eq!(&bytes[12..], &module[..]);
        assert_eq!(
            &bytes[8..12],
            &opcode::CHARACTER_OPTIONS_EVENT.to_le_bytes()
        );
        assert_eq!(bytes.len() % 4, 0);
    }

    #[test]
    fn typed_payloads_enforce_exact_consumption() {
        let mut base = GameAction {
            sequence: 5,
            payload: ActionPayload::AutonomyLevel { level: 1 },
        }
        .encode()
        .unwrap();
        base.extend_from_slice(&[0, 0, 0, 0]);
        assert_eq!(
            GameAction::decode(&base),
            Err(CodecError::TrailingBytes { n: 4 })
        );
    }

    #[test]
    fn the_two_shortcut_senders_round_trip_at_their_stated_sizes() {
        // §3.20: `0x019C` is a 24-byte blob (wrapper + opcode + a bare `ShortCutData`
        // with NO count word), `0x019D` a 16-byte one.
        let add = GameAction {
            sequence: 4,
            payload: ActionPayload::AddShortCut {
                index: 3,
                object: 0x5001_2345,
                spell: 0,
            },
        };
        let blob = add.encode().unwrap();
        assert_eq!(blob.len(), 24);
        assert_eq!(GameAction::decode(&blob), Ok(add));

        let rm = GameAction {
            sequence: 5,
            payload: ActionPayload::RemoveShortCut { index: 17 },
        };
        let blob = rm.encode().unwrap();
        assert_eq!(blob.len(), 16);
        assert_eq!(GameAction::decode(&blob), Ok(rm));
    }

    #[test]
    fn out_of_scope_opcodes_stay_opaque_and_verbatim() {
        // 0xF649 TurnToEvent: payload DERIVED-partial — must not be typed.
        let mut w = Writer::new();
        w.u32(GAME_ACTION_MAGIC);
        w.u32(77);
        w.u32(opcode::TURN_TO_EVENT);
        w.bytes(&[9, 9, 9, 9, 1]);
        let blob = w.into_inner();
        let a = GameAction::decode(&blob).unwrap();
        assert_eq!(
            a.payload,
            ActionPayload::Other {
                opcode: opcode::TURN_TO_EVENT,
                payload: vec![9, 9, 9, 9, 1]
            }
        );
        assert_eq!(a.encode().unwrap(), blob);
    }
}

//! The world-interaction band outbound — `specs/net/messages-outbound.md` §3.17:
//! `CM_House`'s twenty-one `Event_*` senders and `CM_Character`'s seven, the
//! confirmation answer among them.
//!
//! Most of "world interaction" is **not this band** (§3.17's opening table): a door,
//! a lever, a lifestone, a portal and an NPC are all reached by the one ordinary
//! `0x0036 UseEvent` (or `0x0035 UseWithTargetEvent`) of [`crate::items`], the
//! visible effect arrives on the q10 object dispatch, the result is `0x01C7
//! UseDone`, house storage is M6's ordinary container moves, and a *spell* recall
//! is M8's targeted cast. There is no door message, no lever message, no
//! lifestone-bind message and no NPC-dialogue-tree message; this enum deliberately
//! has no variant for any of them. What IS here:
//!
//! - **Fifteen empty-payload senders** — the opcode is the whole message and the
//!   blob is exactly 12 bytes. Seven of them are the recall/command family
//!   (§3.17.6), each reachable from exactly one `@`-chat-command handler.
//! - **`0x021E QueryHouse`** — not a gesture at all: sent once at login, by every
//!   client, for every character (an `E9` tail jump from
//!   `CPlayerSystem::InitializePlayer`), which makes it the most common message in
//!   the band by two orders of magnitude.
//! - **`0x0275 ConfirmationResponse`** — the answer half of the client's only
//!   server-driven option/response exchange (§3.17.7), which is what an "NPC
//!   dialogue" turns out to be: one sentence in (`0x0274`), one bit back.
//! - The two payments (`0x021C`/`0x0221`, word first, `PackableList<u32>` LAST),
//!   four name-carrying senders, and five one-word senders whose word is a strict
//!   boolean in every captured message.
//!
//! ## The traps, named
//!
//! - **`0x0249 ChangeStoragePermission` puts the STRING first and the word second**
//!   (§3.17.4) — §3.14.3's `0x003B`/`0x003C` trap again. A codec that emits
//!   `{u32, str}` produces a message of the same length and is wrong.
//! - **`0x021C`/`0x0221` write the slumlord word BEFORE the item list** (§3.17.3),
//!   and carry **no price**: the client hands the server *items* and the server
//!   decides whether they add up — §3.15.7's vendor rule, one library over.
//! - **There is no send gate** (§3.17.8): none of the twenty-eight consults or arms
//!   §3.8.10's `IsPlayerReadyToMakeInventoryRequest`. Retail pipelines a second
//!   `0x021E` before the first is answered, and so may we.
//!
//! Verified by `cargo xtask parity worldinteract-action`.

use crate::wire::{CodecError, PString, Reader, Writer};
use ac_types::ObjectId;

/// The twenty-eight sender opcodes (§3.17.2) — twenty-one `CM_House`, seven
/// `CM_Character`.
pub mod opcode {
    // -- CM_Character: the recall/command family (§3.17.6) + the confirmation answer
    pub const TELE_TO_PKL_ARENA: u32 = 0x0026;
    pub const TELE_TO_PK_ARENA: u32 = 0x0027;
    /// `@lifestone` — the command band's recall, NOT the spell (which is M8's
    /// targeted cast). Both exist in retail; a client needs both.
    pub const TELE_TO_LIFESTONE: u32 = 0x0063;
    /// The answer half of the confirmation exchange (§3.17.7).
    pub const CONFIRMATION_RESPONSE: u32 = 0x0275;
    pub const SUICIDE: u32 = 0x0279;
    pub const TELE_TO_MARKETPLACE: u32 = 0x028D;
    pub const ENTER_PK_LITE: u32 = 0x028F;

    // -- CM_House
    pub const BUY_HOUSE: u32 = 0x021C;
    /// The login probe: sent by `CPlayerSystem::InitializePlayer` (via an `E9` tail
    /// jump), and by nothing else — no user gesture produces it.
    pub const QUERY_HOUSE: u32 = 0x021E;
    pub const ABANDON_HOUSE: u32 = 0x021F;
    pub const RENT_HOUSE: u32 = 0x0221;
    pub const ADD_PERMANENT_GUEST: u32 = 0x0245;
    pub const REMOVE_PERMANENT_GUEST: u32 = 0x0246;
    pub const SET_OPEN_HOUSE_STATUS: u32 = 0x0247;
    /// String FIRST, permission word second (§3.17.4's trap).
    pub const CHANGE_STORAGE_PERMISSION: u32 = 0x0249;
    pub const BOOT_SPECIFIC_HOUSE_GUEST: u32 = 0x024A;
    pub const REMOVE_ALL_STORAGE_PERMISSION: u32 = 0x024C;
    pub const REQUEST_FULL_GUEST_LIST: u32 = 0x024D;
    pub const QUERY_LORD: u32 = 0x0258;
    /// **Zero wire witnesses** in 3,685 retail captures; the layout is a read of
    /// both client builds, not of a capture.
    pub const ADD_ALL_STORAGE_PERMISSION: u32 = 0x025C;
    pub const REMOVE_ALL_PERMANENT_GUESTS: u32 = 0x025E;
    pub const BOOT_EVERYONE: u32 = 0x025F;
    /// `@house recall`.
    pub const TELE_TO_HOUSE: u32 = 0x0262;
    pub const SET_HOOKS_VISIBILITY: u32 = 0x0266;
    pub const MODIFY_ALLEGIANCE_GUEST_PERMISSION: u32 = 0x0267;
    pub const MODIFY_ALLEGIANCE_STORAGE_PERMISSION: u32 = 0x0268;
    pub const LIST_AVAILABLE_HOUSES: u32 = 0x0270;
    /// `@mansion recall`.
    pub const TELE_TO_MANSION: u32 = 0x0278;

    /// All twenty-eight in opcode order — the recognition set the parity walk
    /// filters on, *after* the `0xF7B1` wrapper and never from a raw offset.
    pub const ALL: [u32; 28] = [
        TELE_TO_PKL_ARENA,
        TELE_TO_PK_ARENA,
        TELE_TO_LIFESTONE,
        BUY_HOUSE,
        QUERY_HOUSE,
        ABANDON_HOUSE,
        RENT_HOUSE,
        ADD_PERMANENT_GUEST,
        REMOVE_PERMANENT_GUEST,
        SET_OPEN_HOUSE_STATUS,
        CHANGE_STORAGE_PERMISSION,
        BOOT_SPECIFIC_HOUSE_GUEST,
        REMOVE_ALL_STORAGE_PERMISSION,
        REQUEST_FULL_GUEST_LIST,
        QUERY_LORD,
        ADD_ALL_STORAGE_PERMISSION,
        REMOVE_ALL_PERMANENT_GUESTS,
        BOOT_EVERYONE,
        TELE_TO_HOUSE,
        SET_HOOKS_VISIBILITY,
        MODIFY_ALLEGIANCE_GUEST_PERMISSION,
        MODIFY_ALLEGIANCE_STORAGE_PERMISSION,
        LIST_AVAILABLE_HOUSES,
        CONFIRMATION_RESPONSE,
        TELE_TO_MANSION,
        SUICIDE,
        TELE_TO_MARKETPLACE,
        ENTER_PK_LITE,
    ];
}

/// `ConfirmationType` (§3.17.9) — the `type` word of the `0x0274`/`0x0275`/`0x0276`
/// triple. All seven non-sentinel values occur on the retail wire; `YESNO_CONFIRM`
/// is the NPC-dialogue case (5,220 of 8,104 confirmation messages) and is
/// byte-for-byte the same shape as every other yes/no.
pub mod confirmation {
    pub const UNDEF: i32 = 0;
    pub const ALLEGIANCE_SWEAR: i32 = 1;
    pub const ALTER_SKILL: i32 = 2;
    pub const ALTER_ATTRIBUTE: i32 = 3;
    pub const FELLOWSHIP_RECRUIT: i32 = 4;
    pub const CRAFT_INTERACTION: i32 = 5;
    pub const USE_AUGMENTATION: i32 = 6;
    /// The NPC line, the craft warning, every plain yes/no.
    pub const YESNO: i32 = 7;
}

/// One world-interaction action payload (§3.17.2's table). All twenty-eight are
/// ordinary `0xF7B1` GameActions on queue 3, in [`crate::outbound::GameAction`]'s
/// frame, built by the same six-call send path as every band since §3.8 — and
/// **none of them arms or checks §3.8.10's send gate** (§3.17.8).
#[derive(Debug, Clone, PartialEq)]
pub enum InteractAction {
    /// `0x0026` — `@pklarena`.
    TeleToPKLArena,
    /// `0x0027` — `@arena`.
    TeleToPKArena,
    /// `0x0063` — `@lifestone`. The command-band recall; the *spell* is M8's
    /// targeted cast and a different band entirely (§3.17.6).
    TeleToLifestone,
    /// `0x021C` — the buy payment: the slumlord and the item ids being handed
    /// over. Word first, `PackableList<u32>` LAST; **no price crosses the wire**.
    BuyHouse { slumlord: ObjectId, items: Vec<u32> },
    /// `0x021E` — the login probe (§3.17.5). Empty.
    QueryHouse,
    /// `0x021F` — sent only by the abandon dialog's yes-callback (the dialog is the
    /// client-owned kind, not the server's `0x0274`).
    AbandonHouse,
    /// `0x0221` — the rent payment; same shape as [`InteractAction::BuyHouse`].
    RentHouse { slumlord: ObjectId, items: Vec<u32> },
    /// `0x0245` — `@house guest add`.
    AddPermanentGuest { character: PString },
    /// `0x0246` — `@house guest remove`. ONE wire witness.
    RemovePermanentGuest { character: PString },
    /// `0x0247` — `@house open` / `@house close`: 1 = open, 0 = closed (`ui/chat.md` §2.7).
    SetOpenHouseStatus { open: u32 },
    /// `0x0249` — **string FIRST, permission word second** (§3.17.4). The word is a
    /// boolean in every captured message.
    ChangeStoragePermission { character: PString, permission: u32 },
    /// `0x024A` — `@house boot`. ONE wire witness.
    BootSpecificHouseGuest { character: PString },
    /// `0x024C` — `@house storage remove_all`. ONE wire witness.
    RemoveAllStoragePermission,
    /// `0x024D` — `@house guestlist`.
    RequestFullGuestList,
    /// `0x0258` — the client re-querying a slumlord after the server refused a
    /// transaction (`gmSlumlordUI::RecvNotice_FailedHouseTransaction`) — a message
    /// the client sends to itself, not a user gesture.
    QueryLord { house: u32 },
    /// `0x025C` — `@house storage add_all`. **ZERO wire witnesses**; the layout is
    /// an `[A]`-read of both builds and the parity walk gates it ABSENT.
    AddAllStoragePermission,
    /// `0x025E` — `@house guest remove_all`.
    RemoveAllPermanentGuests,
    /// `0x025F` — `@house boot -all`.
    BootEveryone,
    /// `0x0262` — `@house recall`.
    TeleToHouse,
    /// `0x0266` — `@house hooks on|off`; a boolean, NOT a `HookTypeEnum` mask
    /// (`0`/`1` only in all 82 captured).
    SetHooksVisibility { visible: u32 },
    /// `0x0267` — `@house guest add_allegiance` / `remove_allegiance`.
    ModifyAllegianceGuestPermission { allow: u32 },
    /// `0x0268` — `@house storage add_allegiance` / `remove_allegiance`.
    ModifyAllegianceStoragePermission { allow: u32 },
    /// `0x0270` — `@hslist` / `@house available`; `HouseType` 1 cottage, 2 villa,
    /// 3 mansion, 4 apartment (§3.17.9, `ui/chat.md` §2.7).
    ListAvailableHouses { house_type: u32 },
    /// `0x0275` — the answer to a `0x0274 ConfirmationRequest`: `kind` and
    /// `context` echoed back unchanged, `accepted` `1` = yes / `0` = no and
    /// nothing else (§3.17.7). Only a client that showed the modal can send this;
    /// one that renders none leaves the server's question to time out.
    ConfirmationResponse {
        kind: i32,
        context: u32,
        accepted: u32,
    },
    /// `0x0278` — `@mansion recall`.
    TeleToMansion,
    /// `0x0279` — `@die`, sent by the dialog's yes-callback.
    Suicide,
    /// `0x028D` — `@marketplace`.
    TeleToMarketplace,
    /// `0x028F` — `@pklite`.
    EnterPKLite,
}

impl InteractAction {
    pub fn opcode(&self) -> u32 {
        use self::opcode as o;
        match self {
            InteractAction::TeleToPKLArena => o::TELE_TO_PKL_ARENA,
            InteractAction::TeleToPKArena => o::TELE_TO_PK_ARENA,
            InteractAction::TeleToLifestone => o::TELE_TO_LIFESTONE,
            InteractAction::BuyHouse { .. } => o::BUY_HOUSE,
            InteractAction::QueryHouse => o::QUERY_HOUSE,
            InteractAction::AbandonHouse => o::ABANDON_HOUSE,
            InteractAction::RentHouse { .. } => o::RENT_HOUSE,
            InteractAction::AddPermanentGuest { .. } => o::ADD_PERMANENT_GUEST,
            InteractAction::RemovePermanentGuest { .. } => o::REMOVE_PERMANENT_GUEST,
            InteractAction::SetOpenHouseStatus { .. } => o::SET_OPEN_HOUSE_STATUS,
            InteractAction::ChangeStoragePermission { .. } => o::CHANGE_STORAGE_PERMISSION,
            InteractAction::BootSpecificHouseGuest { .. } => o::BOOT_SPECIFIC_HOUSE_GUEST,
            InteractAction::RemoveAllStoragePermission => o::REMOVE_ALL_STORAGE_PERMISSION,
            InteractAction::RequestFullGuestList => o::REQUEST_FULL_GUEST_LIST,
            InteractAction::QueryLord { .. } => o::QUERY_LORD,
            InteractAction::AddAllStoragePermission => o::ADD_ALL_STORAGE_PERMISSION,
            InteractAction::RemoveAllPermanentGuests => o::REMOVE_ALL_PERMANENT_GUESTS,
            InteractAction::BootEveryone => o::BOOT_EVERYONE,
            InteractAction::TeleToHouse => o::TELE_TO_HOUSE,
            InteractAction::SetHooksVisibility { .. } => o::SET_HOOKS_VISIBILITY,
            InteractAction::ModifyAllegianceGuestPermission { .. } => {
                o::MODIFY_ALLEGIANCE_GUEST_PERMISSION
            }
            InteractAction::ModifyAllegianceStoragePermission { .. } => {
                o::MODIFY_ALLEGIANCE_STORAGE_PERMISSION
            }
            InteractAction::ListAvailableHouses { .. } => o::LIST_AVAILABLE_HOUSES,
            InteractAction::ConfirmationResponse { .. } => o::CONFIRMATION_RESPONSE,
            InteractAction::TeleToMansion => o::TELE_TO_MANSION,
            InteractAction::Suicide => o::SUICIDE,
            InteractAction::TeleToMarketplace => o::TELE_TO_MARKETPLACE,
            InteractAction::EnterPKLite => o::ENTER_PK_LITE,
        }
    }

    /// The `Event_*` symbol, for logs and the parity census.
    pub fn name(&self) -> &'static str {
        match self {
            InteractAction::TeleToPKLArena => "TeleToPKLArena",
            InteractAction::TeleToPKArena => "TeleToPKArena",
            InteractAction::TeleToLifestone => "TeleToLifestone",
            InteractAction::BuyHouse { .. } => "BuyHouse",
            InteractAction::QueryHouse => "QueryHouse",
            InteractAction::AbandonHouse => "AbandonHouse",
            InteractAction::RentHouse { .. } => "RentHouse",
            InteractAction::AddPermanentGuest { .. } => "AddPermanentGuest",
            InteractAction::RemovePermanentGuest { .. } => "RemovePermanentGuest",
            InteractAction::SetOpenHouseStatus { .. } => "SetOpenHouseStatus",
            InteractAction::ChangeStoragePermission { .. } => "ChangeStoragePermission",
            InteractAction::BootSpecificHouseGuest { .. } => "BootSpecificHouseGuest",
            InteractAction::RemoveAllStoragePermission => "RemoveAllStoragePermission",
            InteractAction::RequestFullGuestList => "RequestFullGuestList",
            InteractAction::QueryLord { .. } => "QueryLord",
            InteractAction::AddAllStoragePermission => "AddAllStoragePermission",
            InteractAction::RemoveAllPermanentGuests => "RemoveAllPermanentGuests",
            InteractAction::BootEveryone => "BootEveryone",
            InteractAction::TeleToHouse => "TeleToHouse",
            InteractAction::SetHooksVisibility { .. } => "SetHooksVisibility",
            InteractAction::ModifyAllegianceGuestPermission { .. } => {
                "ModifyAllegianceGuestPermission"
            }
            InteractAction::ModifyAllegianceStoragePermission { .. } => {
                "ModifyAllegianceStoragePermission"
            }
            InteractAction::ListAvailableHouses { .. } => "ListAvailableHouses",
            InteractAction::ConfirmationResponse { .. } => "ConfirmationResponse",
            InteractAction::TeleToMansion => "TeleToMansion",
            InteractAction::Suicide => "Suicide",
            InteractAction::TeleToMarketplace => "TeleToMarketplace",
            InteractAction::EnterPKLite => "EnterPKLite",
        }
    }

    /// Decode the payload for `opcode` from a cursor already sitting at blob offset
    /// 0x0C. `None` means `opcode` is not one of the twenty-eight.
    pub fn read(op: u32, r: &mut Reader<'_>) -> Option<Result<InteractAction, CodecError>> {
        use self::opcode as o;
        let mut go = || -> Result<Option<InteractAction>, CodecError> {
            Ok(Some(match op {
                o::TELE_TO_PKL_ARENA => InteractAction::TeleToPKLArena,
                o::TELE_TO_PK_ARENA => InteractAction::TeleToPKArena,
                o::TELE_TO_LIFESTONE => InteractAction::TeleToLifestone,
                o::BUY_HOUSE => InteractAction::BuyHouse {
                    slumlord: ObjectId(r.u32()?),
                    items: read_id_list(r)?,
                },
                o::QUERY_HOUSE => InteractAction::QueryHouse,
                o::ABANDON_HOUSE => InteractAction::AbandonHouse,
                o::RENT_HOUSE => InteractAction::RentHouse {
                    slumlord: ObjectId(r.u32()?),
                    items: read_id_list(r)?,
                },
                o::ADD_PERMANENT_GUEST => InteractAction::AddPermanentGuest {
                    character: r.pstring()?,
                },
                o::REMOVE_PERMANENT_GUEST => InteractAction::RemovePermanentGuest {
                    character: r.pstring()?,
                },
                o::SET_OPEN_HOUSE_STATUS => InteractAction::SetOpenHouseStatus { open: r.u32()? },
                // §3.17.4: string FIRST, word second.
                o::CHANGE_STORAGE_PERMISSION => InteractAction::ChangeStoragePermission {
                    character: r.pstring()?,
                    permission: r.u32()?,
                },
                o::BOOT_SPECIFIC_HOUSE_GUEST => InteractAction::BootSpecificHouseGuest {
                    character: r.pstring()?,
                },
                o::REMOVE_ALL_STORAGE_PERMISSION => InteractAction::RemoveAllStoragePermission,
                o::REQUEST_FULL_GUEST_LIST => InteractAction::RequestFullGuestList,
                o::QUERY_LORD => InteractAction::QueryLord { house: r.u32()? },
                o::ADD_ALL_STORAGE_PERMISSION => InteractAction::AddAllStoragePermission,
                o::REMOVE_ALL_PERMANENT_GUESTS => InteractAction::RemoveAllPermanentGuests,
                o::BOOT_EVERYONE => InteractAction::BootEveryone,
                o::TELE_TO_HOUSE => InteractAction::TeleToHouse,
                o::SET_HOOKS_VISIBILITY => InteractAction::SetHooksVisibility { visible: r.u32()? },
                o::MODIFY_ALLEGIANCE_GUEST_PERMISSION => {
                    InteractAction::ModifyAllegianceGuestPermission { allow: r.u32()? }
                }
                o::MODIFY_ALLEGIANCE_STORAGE_PERMISSION => {
                    InteractAction::ModifyAllegianceStoragePermission { allow: r.u32()? }
                }
                o::LIST_AVAILABLE_HOUSES => InteractAction::ListAvailableHouses {
                    house_type: r.u32()?,
                },
                o::CONFIRMATION_RESPONSE => InteractAction::ConfirmationResponse {
                    kind: r.i32()?,
                    context: r.u32()?,
                    accepted: r.u32()?,
                },
                o::TELE_TO_MANSION => InteractAction::TeleToMansion,
                o::SUICIDE => InteractAction::Suicide,
                o::TELE_TO_MARKETPLACE => InteractAction::TeleToMarketplace,
                o::ENTER_PK_LITE => InteractAction::EnterPKLite,
                _ => return Ok(None),
            }))
        };
        match go() {
            Ok(None) => None,
            Ok(Some(a)) => Some(Ok(a)),
            Err(e) => Some(Err(e)),
        }
    }

    /// The sender's own interleaving (§3.17.3/§3.17.4): the fifteen empty senders
    /// write nothing; the two payments write the word then the list; `0x0249`
    /// writes the string then the word.
    pub fn write(&self, w: &mut Writer) {
        match self {
            InteractAction::TeleToPKLArena
            | InteractAction::TeleToPKArena
            | InteractAction::TeleToLifestone
            | InteractAction::QueryHouse
            | InteractAction::AbandonHouse
            | InteractAction::RemoveAllStoragePermission
            | InteractAction::RequestFullGuestList
            | InteractAction::AddAllStoragePermission
            | InteractAction::RemoveAllPermanentGuests
            | InteractAction::BootEveryone
            | InteractAction::TeleToHouse
            | InteractAction::TeleToMansion
            | InteractAction::Suicide
            | InteractAction::TeleToMarketplace
            | InteractAction::EnterPKLite => {}
            InteractAction::BuyHouse { slumlord, items }
            | InteractAction::RentHouse { slumlord, items } => {
                w.u32(slumlord.raw());
                w.u32(items.len() as u32);
                for id in items {
                    w.u32(*id);
                }
            }
            InteractAction::AddPermanentGuest { character }
            | InteractAction::RemovePermanentGuest { character }
            | InteractAction::BootSpecificHouseGuest { character } => w.pstring(character),
            InteractAction::ChangeStoragePermission {
                character,
                permission,
            } => {
                w.pstring(character);
                w.u32(*permission);
            }
            InteractAction::SetOpenHouseStatus { open: word }
            | InteractAction::SetHooksVisibility { visible: word }
            | InteractAction::ModifyAllegianceGuestPermission { allow: word }
            | InteractAction::ModifyAllegianceStoragePermission { allow: word }
            | InteractAction::QueryLord { house: word }
            | InteractAction::ListAvailableHouses { house_type: word } => w.u32(*word),
            InteractAction::ConfirmationResponse {
                kind,
                context,
                accepted,
            } => {
                w.i32(*kind);
                w.u32(*context);
                w.u32(*accepted);
            }
        }
    }
}

/// §3.3's ordinary `PackableList<u32>` — `{u32 count, u32…}`, the container the two
/// payments carry (the same one §3.8's salvage sender uses).
fn read_id_list(r: &mut Reader<'_>) -> Result<Vec<u32>, CodecError> {
    let count = r.u32()? as usize;
    let need = count.saturating_mul(4);
    if r.remaining() < need {
        return Err(CodecError::Truncated {
            at: r.pos(),
            need,
            have: r.remaining(),
        });
    }
    let mut items = Vec::with_capacity(count);
    for _ in 0..count {
        items.push(r.u32()?);
    }
    Ok(items)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::outbound::{ActionPayload, GameAction};

    fn action_bytes(payload: ActionPayload) -> Vec<u8> {
        GameAction {
            sequence: 7,
            payload,
        }
        .encode()
        .expect("encodes")
    }

    /// §3.17.2: fifteen senders carry nothing at all — the blob is exactly 12
    /// bytes, every time.
    #[test]
    fn the_fifteen_empty_senders_are_twelve_bytes() {
        for action in [
            InteractAction::TeleToPKLArena,
            InteractAction::TeleToPKArena,
            InteractAction::TeleToLifestone,
            InteractAction::QueryHouse,
            InteractAction::AbandonHouse,
            InteractAction::RemoveAllStoragePermission,
            InteractAction::RequestFullGuestList,
            InteractAction::AddAllStoragePermission,
            InteractAction::RemoveAllPermanentGuests,
            InteractAction::BootEveryone,
            InteractAction::TeleToHouse,
            InteractAction::TeleToMansion,
            InteractAction::Suicide,
            InteractAction::TeleToMarketplace,
            InteractAction::EnterPKLite,
        ] {
            let bytes = action_bytes(ActionPayload::Interact(action.clone()));
            assert_eq!(bytes.len(), 12, "{}", action.name());
            let back = GameAction::decode(&bytes).expect("decodes");
            assert_eq!(back.payload, ActionPayload::Interact(action));
        }
    }

    /// §3.17.3's trap, pinned at byte offsets: the slumlord word comes FIRST and
    /// the item list LAST.
    #[test]
    fn payments_write_the_word_before_the_list() {
        let bytes = action_bytes(ActionPayload::Interact(InteractAction::RentHouse {
            slumlord: ObjectId(0x5000_0001),
            items: vec![0x9000_0001, 0x9000_0002],
        }));
        let word = |i: usize| u32::from_le_bytes(bytes[i * 4..i * 4 + 4].try_into().unwrap());
        assert_eq!(bytes.len(), 12 + 4 + 4 + 8);
        assert_eq!(word(2), opcode::RENT_HOUSE);
        assert_eq!(word(3), 0x5000_0001); // slumlord FIRST
        assert_eq!(word(4), 2); // the list count, then the ids
        assert_eq!(word(5), 0x9000_0001);
        assert_eq!(word(6), 0x9000_0002);
        let back = GameAction::decode(&bytes).expect("decodes");
        assert_eq!(back.encode().unwrap(), bytes);
    }

    /// §3.17.4's trap, pinned at byte offsets: `0x0249` writes the STRING first
    /// and the permission word second. A `{u32, str}` codec produces the same
    /// length and different bytes.
    #[test]
    fn storage_permission_string_comes_first() {
        let bytes = action_bytes(ActionPayload::Interact(
            InteractAction::ChangeStoragePermission {
                character: PString::new("Validus"),
                permission: 1,
            },
        ));
        // frame 12 + (2 len + 7 text, padded to 12) + 4 word.
        assert_eq!(bytes.len(), 12 + 12 + 4);
        assert_eq!(u16::from_le_bytes(bytes[12..14].try_into().unwrap()), 7);
        assert_eq!(&bytes[14..21], b"Validus");
        assert_eq!(
            u32::from_le_bytes(bytes[24..28].try_into().unwrap()),
            1,
            "the permission word is LAST"
        );
        let back = GameAction::decode(&bytes).expect("decodes");
        assert_eq!(back.encode().unwrap(), bytes);
    }

    /// §3.17.7: the three words of `0x0275` in declaration order, 24 bytes always.
    #[test]
    fn confirmation_response_is_three_words() {
        let bytes = action_bytes(ActionPayload::Interact(
            InteractAction::ConfirmationResponse {
                kind: confirmation::YESNO,
                context: 0xBEEF,
                accepted: 1,
            },
        ));
        assert_eq!(bytes.len(), 24);
        let word = |i: usize| u32::from_le_bytes(bytes[i * 4..i * 4 + 4].try_into().unwrap());
        assert_eq!(word(2), opcode::CONFIRMATION_RESPONSE);
        assert_eq!(word(3), 7);
        assert_eq!(word(4), 0xBEEF);
        assert_eq!(word(5), 1);
    }

    /// A lying list count is refused, and exact consumption catches a stray word.
    #[test]
    fn decode_is_exact() {
        let mut bytes = action_bytes(ActionPayload::Interact(InteractAction::BuyHouse {
            slumlord: ObjectId(1),
            items: vec![],
        }));
        bytes[16] = 9; // count 9, no items behind it
        assert!(GameAction::decode(&bytes).is_err());
        bytes[16] = 0;
        bytes.extend_from_slice(&[0, 0, 0, 0]);
        assert!(GameAction::decode(&bytes).is_err());
    }
}

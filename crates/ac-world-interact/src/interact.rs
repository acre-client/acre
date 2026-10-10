//! The world-interaction layer — `messages-outbound.md` §3.17's gestures and
//! `messages-inbound.md` §3.18's events, as one model. This is C11.3: what the
//! band *adds* over M6's use gesture — the confirmation exchange, the recall
//! command family, and the housing paperwork.
//!
//! ## Interaction is REUSE, stated first (§3.17's opening table)
//!
//! Opening a door, pulling a lever, using a lifestone, entering a portal and
//! talking to an NPC are all **one gesture**: `0x0036 UseEvent { object }` —
//! [`use_object`] — or, with a source item (a key on a door), `0x0035`
//! [`use_with_target`]. There is no door verb, no lever verb, no bind verb and no
//! talk verb, and this module deliberately offers none. The visible effect is
//! reflected from the server on paths M6/M8 already own:
//!
//! - the door swinging / lever moving: `0xF74B SetState` (+ `0xF755` / `0xF750`)
//!   on the q10 object dispatch — `ac_proto::objects`, applied by the world model;
//! - the result of any use: `0x01C7 UseDone` — `ac_proto::answers`, M6's gate;
//! - every teleport (a recall command here, a recall *spell* on M8's band, a
//!   portal): `0xF751 PlayerTeleport` then a fresh `0x00A1` — M4/M9's law;
//! - house storage (chests, hooks): M6's ordinary container moves, applied by
//!   `ac-inventory`'s tree — a hook is a container, not a housing message.
//!
//! ## The three findings that shape what IS here
//!
//! - **There is no NPC dialogue tree** (§3.18.9). The client's only server-driven
//!   option/response exchange is [`Confirmations`]: one sentence in (`0x0274`),
//!   one bit back (`0x0275`), a teardown (`0x0276`). An NPC's line is a
//!   `YESNO_CONFIRM` byte-identical in shape to a craft warning.
//! - **There is no bind action and no bind-point property** (§3.17.6). Binding at
//!   a lifestone is a plain [`use_object`]; the confirmation is a `0xF7E0` text
//!   line; the client stores nothing — so this model has **no** "where am I bound"
//!   field, deliberately: a client cannot display it, only ask to be sent there.
//! - **There are two lifestone recalls and they are different bands** (§3.17.6):
//!   the *spell* is M8's targeted cast; the `@lifestone` *command* is the empty
//!   `0x0063` here. Both exist in retail; a client needs both.
//!
//! ## The shape rules
//!
//! - **No send gate** (§3.17.8): unlike M6's senders and unlike the vendor band's
//!   arm-without-check, none of the twenty-eight consults or arms §3.8.10's
//!   serialiser. Nothing here touches a gate slot.
//! - **No price math** (§3.17.3): the two payments carry *items*, the server
//!   decides whether they add up, and the coins move on M6's ordinary answers.
//!   This model computes nothing it would have to un-compute on a refusal.
//! - **[`Housing`] reflects the server**: every field is a mirror of one inbound
//!   event, written by [`Interactions::apply`] and by nothing else. The panel's
//!   own text ("rent is due in N days") is composed locally from these mirrors by
//!   retail (`ComposeText`) and is a UI convenience this crate omits.
//!
//! Verified over the corpus by `cargo xtask parity worldinteract-action`; the
//! unit tests here pin what a corpus replay cannot reach (answering a question
//! that was never asked, the double answer, the recall command table).

use std::collections::BTreeMap;

use ac_proto::interact::InteractAction;
use ac_proto::interactevents::{Har, HouseData, HousePayment, HouseProfile, InteractEvent};
use ac_proto::items::ItemAction;
use ac_proto::wire::PString;
use ac_types::ObjectId;

/// §3.8.5 (cited by §3.17): the ONE gesture that reaches a door, a lever, a
/// lifestone, a portal, an NPC — one opcode, one id, nothing type-specific.
pub fn use_object(object: ObjectId) -> ItemAction {
    ItemAction::Use { object }
}

/// §3.8.5: using an item *on* something — a key on a door, a tool on an object.
pub fn use_with_target(source: ObjectId, target: ObjectId) -> ItemAction {
    ItemAction::UseWithTarget { source, target }
}

/// §3.17.5: the probe `CPlayerSystem::InitializePlayer` sends once at login, for
/// every character — no user gesture produces it, and the server answers with
/// `0x0226` (and `0x0225` for an owner).
pub fn login_probe() -> InteractAction {
    InteractAction::QueryHouse
}

/// §3.17.6's command table: the seven recall/command senders, each reachable in
/// retail from exactly one `@`-chat-command handler (plus the two `CM_House`
/// recalls from theirs). `None` is not an error — every other `@house …` form
/// carries arguments and is built directly as its [`InteractAction`] variant.
pub fn chat_command(command: &str) -> Option<InteractAction> {
    Some(match command {
        "@lifestone" => InteractAction::TeleToLifestone,
        "@marketplace" => InteractAction::TeleToMarketplace,
        "@arena" => InteractAction::TeleToPKArena,
        "@pklarena" => InteractAction::TeleToPKLArena,
        "@pklite" => InteractAction::EnterPKLite,
        "@house recall" => InteractAction::TeleToHouse,
        "@mansion recall" => InteractAction::TeleToMansion,
        _ => return None,
    })
}

/// What one applied event did — the caller's hook for everything that is not
/// model state (showing the modal, refreshing the panel).
#[derive(Debug, Clone, PartialEq)]
pub enum Applied {
    /// `0x0274`: the server asked a question — show the modal with `text` and two
    /// buttons. `replaced` is a re-ask of a `(kind, context)` already held.
    Question {
        kind: i32,
        context: u32,
        replaced: bool,
    },
    /// `0x0276`: tear the modal down. `cancelled` = it was still unanswered — the
    /// abort case, 11 of 1,143 in retail; usually the exchange is already over.
    QuestionClosed {
        kind: i32,
        context: u32,
        cancelled: bool,
    },
    /// `0x021D`: a slumlord's terms arrived — the buy/rent panel's data.
    ProfileShown { slumlord: u32 },
    /// `0x0225`: the owner's own house.
    HouseChanged,
    /// `0x0226` / `0x0259` — ONE COMDAT-folded handler in retail (§3.18.8), so
    /// one variant here: the client does the same thing with both, and what the
    /// word says is the string table's business, not the wire's.
    StatusChanged { status: u32 },
    /// `0x0227` / `0x0228`: the rent clock / the rent lines.
    RentChanged,
    /// `0x0257`: the access record.
    AccessChanged,
    /// `0x0248`: one object's restriction table.
    RestrictionsChanged { object: u32 },
    /// `0x0271`: the `@house available` answer.
    AvailableListed { house_type: u32 },
}

/// §3.18.9: the client's entire server-driven dialogue machinery — the pending
/// questions, keyed by the server's own `(type, context)` handle.
///
/// The answer path enforces the one law the bytes state (§3.17.7): **only a held
/// question can be answered** — retail's three call sites are the three panels
/// that own a confirmation modal, and a client that renders no modal sends no
/// response (the server's question times out). Echoing `kind` and `context`
/// unchanged is what the answer *is*; nothing else identifies the question.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Confirmations {
    /// One slot per handle: the server's `(kind, context)` is the question's
    /// identity, and no retail capture ever holds two unanswered questions under
    /// one handle on one connection (the parity walk measures it), so a re-ask
    /// replaces the text.
    pending: BTreeMap<(i32, u32), PString>,
}

impl Confirmations {
    /// `0x0274` arrived. Returns true if it replaced a question already held
    /// under the same handle.
    pub fn apply_request(&mut self, kind: i32, context: u32, text: PString) -> bool {
        self.pending.insert((kind, context), text).is_some()
    }

    /// The user pressed a button. `Some` — the `0x0275` to send, the question
    /// consumed; `None` — no such question is held (nothing goes out: answering
    /// an unasked question is unrepresentable, not merely avoided).
    pub fn answer(&mut self, kind: i32, context: u32, accepted: bool) -> Option<InteractAction> {
        self.pending.remove(&(kind, context))?;
        Some(InteractAction::ConfirmationResponse {
            kind,
            context,
            accepted: u32::from(accepted),
        })
    }

    /// `0x0276` arrived: tear the modal down. Returns true if the question was
    /// still unanswered — the minority abort path (§3.18.9: a done usually names
    /// an exchange that is already over).
    pub fn apply_done(&mut self, kind: i32, context: u32) -> bool {
        self.pending.remove(&(kind, context)).is_some()
    }

    /// The questions currently on screen.
    pub fn pending(&self) -> impl Iterator<Item = (&(i32, u32), &PString)> {
        self.pending.iter()
    }
}

/// The housing mirrors — one slot per inbound event, written by
/// [`Interactions::apply`] and read by a panel. Every slot is *the server's last
/// word*, never a local computation.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Housing {
    /// `0x0226` / `0x0259` — the folded pair (§3.18.8) share the one slot retail's
    /// one handler implies. `2` is "owns no house", the answer to the login probe.
    pub status: Option<u32>,
    /// `0x0225` — the owned house: terms, clock, and where it is.
    pub house: Option<HouseData>,
    /// `0x021D` — the last slumlord inspected, with its terms.
    pub profile: Option<(u32, HouseProfile)>,
    /// `0x0227` — the rent clock, when it arrives alone.
    pub rent_time: Option<i32>,
    /// `0x0228` — the last rent list pushed alone (also folded into
    /// [`Housing::house`] when one is held: the same lines, `paid` refreshed).
    pub rent: Option<Vec<HousePayment>>,
    /// `0x0257` — who may come in.
    pub access: Option<Har>,
    /// `0x0271` — the last `@house available` answer: `(house_type, landblocks,
    /// the trailing word)`. The word equalled the list count in every capture;
    /// what it adds is UNKNOWN and nothing here interprets it.
    pub available: Option<(u32, Vec<u32>, i32)>,
}

/// `ClientHousingSystem::Handle_House__Recv_AvailableHouses(house_type, houses,
/// num_available)` (`net/messages-inbound.md` §3.18.7.1, A·R527, item HSLIST1) — the
/// `@hslist` listing: chat lines only, each ONE funnel call at chat type 0, window 0, in
/// order. (1) The count line `There are %d %s available.\n` from the TRAILING word (never
/// the list length) and the four-arm type word — 1 `cottages`, 2 `villas`, 3 `mansions`,
/// 4 `apartments`, any other the empty string (two spaces). (2) Unless `house_type` is 4,
/// one `     %.1f%s, %.1f%s\n` line per entry in wire order (`DisplayListOfCoords`):
/// `gid_to_lcoord`, then per axis `|(v − 0x400)·0.1 + 0.5|` — the `+0.5` BEFORE the
/// absolute value — with `N`/`S` for `y ≥ 0x400` and `E`/`W` for `x ≥ 0x400`, N/S first.
/// (3) The 400-overflow literal only when the list was printed and `num_available > 400`;
/// the client caps nothing itself.
pub fn available_houses_lines(house_type: u32, houses: &[u32], num_available: i32) -> Vec<String> {
    let word = match house_type {
        1 => "cottages",
        2 => "villas",
        3 => "mansions",
        4 => "apartments",
        _ => "",
    };
    let mut out = vec![format!("There are {num_available} {word} available.\n")];
    if house_type == 4 {
        return out;
    }
    // `gid_to_lcoord` writes `(x, y)` only for an outdoor cell id (low word 1–0x40) and
    // the caller ignores its result, so any other entry prints the PREVIOUS entry's
    // coordinates (§3.18.7.1 item 2). [DERIVED — the first entry's pair is then retail's
    // uninitialised stack; ours starts the pair at (0, 0). Unreached: every one of the
    // 233 captured ids is outdoor.]
    let mut xy = (0u32, 0u32);
    for &id in houses {
        if let Some(c) = ac_types::position::gid_to_lcoord(id) {
            xy = c;
        }
        out.push(coord_line(xy));
    }
    if num_available > 400 {
        out.push(
            "There were too many houses to display all the locations. Only the first 400 locations are displayed here."
                .to_string(),
        );
    }
    out
}

/// One `DisplayListOfCoords` line — `_snprintf(buf, 99, "     %.1f%s, %.1f%s\n", ns, N/S,
/// ew, E/W)` (§3.18.7.1 item 2): the integer difference loaded (`FILD`), `FMUL` the
/// `.rdata` double `0.1`, `FADD` `0.5`, `FABS`.
fn coord_line((x, y): (u32, u32)) -> String {
    let axis = |v: u32| ((i64::from(v) - 0x400) as f64 * 0.1 + 0.5).abs();
    let ns = if y >= 0x400 { "N" } else { "S" };
    let ew = if x >= 0x400 { "E" } else { "W" };
    format!("     {:.1}{ns}, {:.1}{ew}\n", axis(y), axis(x))
}

/// `HAR::Dump(text, roommates)` (`physics/collision.md` §3.16.8, `[B11]`, item HB1)
/// — the one piece of barrier text: `0x0257 UpdateHAR`'s handler prints the
/// access record to chat (type 0, popup, window 0) with `roommates = false`. In
/// order: `Guests:\n`, then per guest `"  " + name`, `" *"` if its
/// `_item_storage_permission != 0`, `"\n"` — or `"  None\n"` for an empty table;
/// `Allegiance Permissions: ` then `guest access` (bit 1) then `storage access` (bit 2)
/// then `\n`, only when `_bitmask & 6`, NO separator between the two words; `[ open
/// house ]\n` only when `_bitmask & 1`. The roommate arm (`Roommates:\n`, then
/// per id two spaces and `0x%08X\n`, or `  None\n`) is never reached from the handler.
pub fn har_dump_text(har: &Har, roommates: bool) -> String {
    let bitmask = match har.head {
        ac_proto::interactevents::AccessHead::Legacy { open } => u32::from(open != 0),
        ac_proto::interactevents::AccessHead::Versioned { bitmask, .. } => bitmask,
    };
    let mut text = String::from("Guests:\n");
    if har.guests.is_empty() {
        text.push_str("  None\n");
    } else {
        for (_, g) in &har.guests {
            text.push_str("  ");
            text.push_str(&g.char_name.text());
            if g.item_storage_permission != 0 {
                text.push_str(" *");
            }
            text.push('\n');
        }
    }
    if bitmask & 6 != 0 {
        // DERIVED: §3.16.8 writes the literal as `Allegiance Permissions:  +
        // "guest access"` — one space after the colon is read as the string's
        // (the other spaces are the spec's own `+` typography); no retail `0x0257`
        // carries the line, so nothing on the wire settles it.
        text.push_str("Allegiance Permissions: ");
        if bitmask & 2 != 0 {
            text.push_str("guest access");
        }
        if bitmask & 4 != 0 {
            text.push_str("storage access");
        }
        text.push('\n');
    }
    if bitmask & 1 != 0 {
        text.push_str("[ open house ]\n");
    }
    if roommates {
        text.push_str("Roommates:\n");
        if har.roommates.is_empty() {
            text.push_str("  None\n");
        } else {
            for id in &har.roommates {
                text.push_str(&format!("  0x{id:08X}\n"));
            }
        }
    }
    text
}

/// The C11.3 model: the dialogue machinery and the housing mirrors, edited only
/// by [`Interactions::apply`] over decoded inbound events (plus the one local
/// gesture the client owns, [`Confirmations::answer`]).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Interactions {
    pub confirmations: Confirmations,
    pub housing: Housing,
}

impl Interactions {
    pub fn new() -> Interactions {
        Interactions::default()
    }

    /// Apply one decoded inbound event — §3.18's edit table, and the only entry
    /// point that writes this model.
    pub fn apply(&mut self, event: &InteractEvent) -> Applied {
        match event {
            InteractEvent::ConfirmationRequest {
                kind,
                context,
                text,
            } => {
                let replaced = self
                    .confirmations
                    .apply_request(*kind, *context, text.clone());
                Applied::Question {
                    kind: *kind,
                    context: *context,
                    replaced,
                }
            }
            InteractEvent::ConfirmationDone { kind, context } => {
                let cancelled = self.confirmations.apply_done(*kind, *context);
                Applied::QuestionClosed {
                    kind: *kind,
                    context: *context,
                    cancelled,
                }
            }
            InteractEvent::HouseProfile { slumlord, profile } => {
                self.housing.profile = Some((*slumlord, profile.clone()));
                Applied::ProfileShown {
                    slumlord: *slumlord,
                }
            }
            InteractEvent::HouseData(hd) => {
                self.housing.house = Some(hd.clone());
                Applied::HouseChanged
            }
            InteractEvent::HouseStatus { status }
            | InteractEvent::HouseTransaction { result: status } => {
                self.housing.status = Some(*status);
                Applied::StatusChanged { status: *status }
            }
            InteractEvent::UpdateRentTime { rent_time } => {
                self.housing.rent_time = Some(*rent_time);
                if let Some(h) = &mut self.housing.house {
                    h.rent_time = *rent_time as u32;
                }
                Applied::RentChanged
            }
            InteractEvent::UpdateRentPayment { payments } => {
                self.housing.rent = Some(payments.clone());
                if let Some(h) = &mut self.housing.house {
                    h.rent = payments.clone();
                }
                Applied::RentChanged
            }
            InteractEvent::UpdateHAR(har) => {
                self.housing.access = Some(har.clone());
                Applied::AccessChanged
            }
            // `0x0248` — the store is the object's own (`KnownObject::house_restrictions`,
            // `Session::apply_update_restrictions`); item OL1 retired this second copy.
            InteractEvent::UpdateRestrictions { object, .. } => {
                Applied::RestrictionsChanged { object: *object }
            }
            InteractEvent::AvailableHouses {
                house_type,
                houses,
                num_available,
            } => {
                self.housing.available = Some((*house_type, houses.clone(), *num_available));
                Applied::AvailableListed {
                    house_type: *house_type,
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ac_proto::interact::confirmation;

    /// §3.17.7: only a held question can be answered; the answer echoes the
    /// server's handle unchanged and consumes the question (no double answer).
    #[test]
    fn answer_requires_a_held_question() {
        let mut m = Interactions::new();
        assert_eq!(m.confirmations.answer(confirmation::YESNO, 7, true), None);

        let a = m.apply(&InteractEvent::ConfirmationRequest {
            kind: confirmation::YESNO,
            context: 7,
            text: PString::new("I can teach you the level one Creature Spells for an L note."),
        });
        assert_eq!(
            a,
            Applied::Question {
                kind: 7,
                context: 7,
                replaced: false
            }
        );
        let sent = m.confirmations.answer(confirmation::YESNO, 7, true);
        assert_eq!(
            sent,
            Some(InteractAction::ConfirmationResponse {
                kind: 7,
                context: 7,
                accepted: 1
            })
        );
        // Consumed: a second press sends nothing.
        assert_eq!(m.confirmations.answer(confirmation::YESNO, 7, true), None);
    }

    /// §3.18.9: a done is a close, not a cancel, usually — `cancelled` is true
    /// only when the question was still unanswered.
    #[test]
    fn done_cancels_only_the_unanswered() {
        let mut m = Interactions::new();
        m.apply(&InteractEvent::ConfirmationRequest {
            kind: confirmation::CRAFT_INTERACTION,
            context: 1,
            text: PString::new("This may destroy the loom."),
        });
        // Answered first: the later done closes an exchange already over.
        m.confirmations
            .answer(confirmation::CRAFT_INTERACTION, 1, false)
            .expect("held");
        assert_eq!(
            m.apply(&InteractEvent::ConfirmationDone {
                kind: confirmation::CRAFT_INTERACTION,
                context: 1
            }),
            Applied::QuestionClosed {
                kind: 5,
                context: 1,
                cancelled: false
            }
        );
        // Unanswered: the done is the abort path.
        m.apply(&InteractEvent::ConfirmationRequest {
            kind: confirmation::YESNO,
            context: 2,
            text: PString::new("Well?"),
        });
        assert_eq!(
            m.apply(&InteractEvent::ConfirmationDone {
                kind: confirmation::YESNO,
                context: 2
            }),
            Applied::QuestionClosed {
                kind: 7,
                context: 2,
                cancelled: true
            }
        );
    }

    /// §3.17's opening table: a door, a lifestone and an NPC are ONE gesture —
    /// M6's `0x0036` — and the model offers no per-object verb to invent bytes
    /// with.
    #[test]
    fn interaction_is_the_one_use_gesture() {
        assert_eq!(
            use_object(ObjectId(0x9000_0001)),
            ItemAction::Use {
                object: ObjectId(0x9000_0001)
            }
        );
        assert_eq!(
            use_with_target(ObjectId(1), ObjectId(2)),
            ItemAction::UseWithTarget {
                source: ObjectId(1),
                target: ObjectId(2)
            }
        );
    }

    /// §3.17.6's table: the seven commands, and the two-recalls finding — the
    /// `@lifestone` command is `0x0063`, not a cast.
    #[test]
    fn the_recall_command_table() {
        assert_eq!(
            chat_command("@lifestone"),
            Some(InteractAction::TeleToLifestone)
        );
        assert_eq!(
            chat_command("@marketplace"),
            Some(InteractAction::TeleToMarketplace)
        );
        assert_eq!(chat_command("@arena"), Some(InteractAction::TeleToPKArena));
        assert_eq!(
            chat_command("@pklarena"),
            Some(InteractAction::TeleToPKLArena)
        );
        assert_eq!(chat_command("@pklite"), Some(InteractAction::EnterPKLite));
        assert_eq!(
            chat_command("@house recall"),
            Some(InteractAction::TeleToHouse)
        );
        assert_eq!(
            chat_command("@mansion recall"),
            Some(InteractAction::TeleToMansion)
        );
        assert_eq!(chat_command("@bind"), None); // there is no bind action
    }

    /// §3.18.8: the folded pair writes ONE slot — a house status and a house
    /// transaction result are indistinguishable to the client.
    #[test]
    fn status_and_transaction_share_one_slot() {
        let mut m = Interactions::new();
        m.apply(&InteractEvent::HouseStatus { status: 2 });
        assert_eq!(m.housing.status, Some(2));
        m.apply(&InteractEvent::HouseTransaction { result: 1_121 });
        assert_eq!(m.housing.status, Some(1_121));
    }
}

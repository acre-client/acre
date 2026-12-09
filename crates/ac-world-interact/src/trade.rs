//! The trade layer — `messages-outbound.md` §3.16's gestures and handshake, and
//! `messages-inbound.md` §3.17's edit tables, as one model.
//!
//! [`TradeWindow`] is the union of the two client objects the specs read this band
//! out of: the `Trade` record (`ClientTradeSystem`'s state — two item lists, two
//! accept flags, the partner, the stamp) and the `gmSecureTradeUI` panel state. It
//! **reflects the server**: the only entry point that changes trade state is
//! [`TradeWindow::apply`], driven by a decoded inbound event, and the only local
//! writes are the two the client's own bytes make — [`TradeWindow::accept_gesture`]
//! arming `_accepted` *before* the send (§3.16.6 rule 1) and
//! [`TradeWindow::decline`] clearing it (§3.16.5).
//!
//! ## The two sources of truth are deliberate (§3.17.6)
//!
//! The model keeps the panel's item rows **separately** from the `Trade` lists,
//! because `0x0208 ClearTradeAcceptance` clears the panel and deliberately touches
//! no `Trade` field — after one arrives the two disagree *on purpose*, and the next
//! accept gesture is forced down the out-of-sync path: it compares the two lengths
//! and sends the **empty `0x01FA`** (§3.16.7) instead of a real accept. A client
//! that clears both on `0x0208` will silently never send that message; retail's six
//! empty accepts, five of them right after a `0x0208`, are that mechanism on the
//! wire.
//!
//! ## What is NOT here, and why
//!
//! - **No remove-one-item gesture.** `CM_Trade` has no such sender (§3.16.5); the
//!   panel's own "remove" paths edit the panel and nothing else, and the only wire
//!   undo is [`TradeWindow::reset`], which clears the whole window.
//! - **No self-clear on a content change.** The client never re-clears `_accepted`
//!   when an item is added (§3.16.6 rule 2, CONFIRMED); that *a content change is
//!   what makes the server clear both accepts* is the server's rule — DERIVED, stated
//!   by ACE from the other end — so accept-validity here is re-derived entirely from
//!   the server's `0x0202`/`0x0203`/`0x0205`/`0x0208` events, never from a local
//!   "still valid" flag. The live gate (`C11.4`) is what settles the derivation.
//! - **No item movement, no path to the M6 tree.** The band never carries the swap
//!   (§3.16.6 rule 3): when both accepts are set the server commits atomically and
//!   the items change hands on §3.8's ordinary answers — `0xF745 CreateObject`,
//!   `0x0022 ServerSaysContainId`, `0x0024 RemoveObject` — applied by
//!   `ac-inventory`'s tree, which reflects the server and never guesses ahead. This
//!   module holds object *ids* only and cannot reach an `InventoryModel`, so an
//!   optimistic local swap is unrepresentable, not merely avoided. What a
//!   [`Applied::Reset`] returns is the *expectation* (the two offered sets) for the
//!   caller's bookkeeping, not a transfer.
//!
//! Verified over the corpus by `cargo xtask parity trade-action` / `trade-event`;
//! the unit tests here pin what a corpus replay cannot reach (the forced
//! out-of-sync path, the who==0 arm against a chosen own id, the peace-mode gate).

use ac_proto::answers::ContentProfile;
use ac_proto::trade::{status, Trade, TradeAction};
use ac_proto::tradeevents::{side, TradeEvent};
use ac_types::ObjectId;

/// §3.16.2: the range the panel registers on the partner when the trade opens —
/// walking further away than this sends `0x01F7`.
pub const PARTNER_RANGE: f32 = 5.0;

/// §3.16.2: `AttemptToOpenTradeNegotiations` sends only when the combat system
/// answers this mode; otherwise it prints a local string and never touches the wire.
/// The *meaning* "1 is non-combat" is DERIVED from the client's own refusal string.
pub const MODE_PEACE: u32 = 1;

/// The `Trade` record's live state — the client's copy of the window, mirrored from
/// server events. Field meanings are `ac_proto::trade::Trade`'s; here the two
/// booleans are `bool` because nothing on this side ever needs the raw words.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct TradeState {
    pub partner: u32,
    pub stamp: f64,
    pub status: u32,
    /// Computed at registration by comparing the event's `initiator` word against
    /// the local player's own id (§3.17.3) — never stored as the id itself.
    pub initiator: bool,
    pub accepted: bool,
    pub p_accepted: bool,
    pub self_list: Vec<ContentProfile>,
    pub partner_list: Vec<ContentProfile>,
}

impl TradeState {
    /// `Trade::Reset` (§3.17.7): flush both lists, zero both accept flags — and
    /// deliberately do NOT clear `status` or `partner`.
    fn reset(&mut self) {
        self.self_list.clear();
        self.partner_list.clear();
        self.accepted = false;
        self.p_accepted = false;
    }

    fn list_mut(&mut self, s: u32) -> Option<&mut Vec<ContentProfile>> {
        match s {
            side::SELF => Some(&mut self.self_list),
            side::PARTNER => Some(&mut self.partner_list),
            _ => None,
        }
    }
}

/// What one applied event did — the caller's hook for everything that is not trade
/// state (object lifetime, the range handler, UI notices).
#[derive(Debug, Clone, PartialEq)]
pub enum Applied {
    /// `0x01FD`: the window opened. `initiator` is the computed boolean; the caller
    /// owes the partner a range handler at [`PARTNER_RANGE`] whose exit sends
    /// [`TradeWindow::close`].
    Registered {
        partner: u32,
        initiator: bool,
    },
    /// `0x0200` / `0x0201`: one item entered or left a list. `unqueue` is `Some` for
    /// a side-2 add — §3.17.4: the partner's items are objects this client knows
    /// only because the server pushed them, and without pinning them out of the
    /// destruction queue the window would empty itself. The caller owns the queue.
    Added {
        item: ObjectId,
        unqueue: Option<ObjectId>,
    },
    Removed {
        item: ObjectId,
        found: bool,
    },
    /// `0x0202` / `0x0203`: one accept flag moved; both flags' new values.
    Flags {
        accepted: bool,
        p_accepted: bool,
    },
    /// `0x01FF`: the window closed. The reason word's vocabulary is UNKNOWN and the
    /// client prints a fixed string whatever it says (§3.17.7).
    Closed {
        reason: u32,
        /// The panel's own rows as they stood (`panel_self`, emptied here): `FlushTradeLists`
        /// zeroes the `tradeState` of exactly these (`ui/panels.md` §6.7.4, item U1).
        panel_self: Vec<ObjectId>,
    },
    /// `0x0205`: the window was flushed. `both_accepted` and the two sets are the
    /// state as it stood — when both flags were set this is the commit's reset, and
    /// the sets name what the server is about to move on M6's ordinary answers.
    /// Nothing here moves them.
    Reset {
        who: u32,
        both_accepted: bool,
        self_items: Vec<ObjectId>,
        partner_items: Vec<ObjectId>,
        /// The panel's own rows as they stood — see [`Applied::Closed`]'s (item U1).
        panel_self: Vec<ObjectId>,
    },
    /// `0x0207`: the server refused `item`; it left the self list (always the self
    /// list — the handler hard-codes side 1).
    Refused {
        item: ObjectId,
        reason: u32,
        found: bool,
    },
    /// `0x0208`: the PANEL was cleared and the trade state deliberately was not.
    PanelCleared {
        /// The panel's own rows as they stood — see [`Applied::Closed`]'s (item U1).
        panel_self: Vec<ObjectId>,
    },
    /// `0x01FE`: dispatched by the client, witnessed by zero retail messages, and
    /// its handler's behaviour is not specced — so this model records it and
    /// changes nothing rather than guessing (§3.17.8).
    Unspecced {
        opcode: u32,
    },
}

/// The accept button's two outcomes (§3.16.7): a genuine armed accept, or the empty
/// out-of-sync report — the same opcode, told apart only by content.
#[derive(Debug, Clone, PartialEq)]
pub enum AcceptGesture {
    /// The panel and the trade agree: `_accepted` was armed (before the send, rule
    /// 1) and the whole window goes out.
    Accept(TradeAction),
    /// They disagree — after a `0x0208`, by construction: the default `Trade` with
    /// `stamp -1.0` goes out instead, and no local flag moves.
    OutOfSync(TradeAction),
}

/// The secure-trade window: the `Trade` mirror, the panel rows, and the six gestures.
#[derive(Debug, Clone, PartialEq)]
pub struct TradeWindow {
    /// The local player — what every who-branch and the initiator computation
    /// compare against.
    own: ObjectId,
    pub trade: TradeState,
    /// The panel's own item rows, kept apart from the trade lists because `0x0208`
    /// clears only these (§3.17.6). Rebuilt from the same events otherwise.
    pub panel_self: Vec<ObjectId>,
    pub panel_partner: Vec<ObjectId>,
}

impl TradeWindow {
    pub fn new(own: ObjectId) -> TradeWindow {
        TradeWindow {
            own,
            trade: TradeState::default(),
            panel_self: Vec::new(),
            panel_partner: Vec::new(),
        }
    }

    pub fn own_id(&self) -> ObjectId {
        self.own
    }

    /// §3.17's edit tables, one event at a time. The ONLY mutation path besides the
    /// two local flag writes the client's own senders make.
    pub fn apply(&mut self, ev: &TradeEvent) -> Applied {
        match *ev {
            TradeEvent::Register {
                initiator,
                partner,
                stamp,
            } => {
                // Trade::Register: _partner, _stamp, _status = Open. The initiator
                // word is compared against the own id and the BOOLEAN stored.
                self.trade.partner = partner;
                self.trade.stamp = stamp;
                self.trade.status = status::OPEN;
                self.trade.initiator = initiator == self.own.raw();
                Applied::Registered {
                    partner,
                    initiator: self.trade.initiator,
                }
            }
            TradeEvent::Open { .. } => Applied::Unspecced {
                opcode: ev.opcode(),
            },
            TradeEvent::Close { reason } => {
                // §3.17.7: Trade::Reset + the stored partner cleared. The panel
                // goes with the window it renders.
                self.trade.reset();
                self.trade.partner = 0;
                let panel_self = std::mem::take(&mut self.panel_self);
                self.panel_partner.clear();
                Applied::Closed { reason, panel_self }
            }
            TradeEvent::Add { item, side: s, .. } => {
                let profile = ContentProfile {
                    iid: item,
                    container_properties: 0,
                };
                match self.trade.list_mut(s) {
                    Some(list) => list.push(profile),
                    // A side outside {1, 2} has no arm in either handler; the
                    // corpus gate holds the domain absolute, so this is recorded
                    // as unspecced rather than guessed into a list.
                    None => {
                        return Applied::Unspecced {
                            opcode: ev.opcode(),
                        }
                    }
                }
                if s == side::PARTNER {
                    self.panel_partner.push(ObjectId(item));
                    // §3.17.4: AddPartnerItem un-queues the object from
                    // destruction before adding it — the pin without which the
                    // partner's items would be reaped mid-trade.
                    Applied::Added {
                        item: ObjectId(item),
                        unqueue: Some(ObjectId(item)),
                    }
                } else {
                    // `gmSecureTradeUI::AddMyItem` (`ui/panels.md` §6.7.4 / §6.7.6 step 4): the
                    // echo lists the item only when it is not already listed — `AddItem`
                    // listed it locally before the `0x01F8`.
                    if !self.panel_self.contains(&ObjectId(item)) {
                        self.panel_self.push(ObjectId(item));
                    }
                    Applied::Added {
                        item: ObjectId(item),
                        unqueue: None,
                    }
                }
            }
            TradeEvent::Remove { item, side: s } => {
                let found = match self.trade.list_mut(s) {
                    Some(list) => {
                        let before = list.len();
                        list.retain(|p| p.iid != item);
                        before != list.len()
                    }
                    None => false,
                };
                let panel = if s == side::SELF {
                    &mut self.panel_self
                } else {
                    &mut self.panel_partner
                };
                panel.retain(|i| i.raw() != item);
                Applied::Removed {
                    item: ObjectId(item),
                    found,
                }
            }
            TradeEvent::Accept { who } => {
                // §3.17.5's three-way branch: me → set mine; 0 → CLEAR mine;
                // anyone else → set the partner's.
                if who == self.own.raw() {
                    self.trade.accepted = true;
                } else if who == 0 {
                    self.trade.accepted = false;
                } else {
                    self.trade.p_accepted = true;
                }
                Applied::Flags {
                    accepted: self.trade.accepted,
                    p_accepted: self.trade.p_accepted,
                }
            }
            TradeEvent::Decline { who } => {
                // The two-way branch: me → clear mine; anyone else (0 included) →
                // clear the partner's.
                if who == self.own.raw() {
                    self.trade.accepted = false;
                } else {
                    self.trade.p_accepted = false;
                }
                Applied::Flags {
                    accepted: self.trade.accepted,
                    p_accepted: self.trade.p_accepted,
                }
            }
            TradeEvent::Reset { who } => {
                let both = self.trade.accepted && self.trade.p_accepted;
                let self_items = self
                    .trade
                    .self_list
                    .iter()
                    .map(|p| ObjectId(p.iid))
                    .collect();
                let partner_items = self
                    .trade
                    .partner_list
                    .iter()
                    .map(|p| ObjectId(p.iid))
                    .collect();
                self.trade.reset();
                let panel_self = std::mem::take(&mut self.panel_self);
                self.panel_partner.clear();
                Applied::Reset {
                    who,
                    both_accepted: both,
                    self_items,
                    partner_items,
                    panel_self,
                }
            }
            TradeEvent::Failure { item, reason } => {
                // §3.17.7: Trade::RemoveItem(item, 1) — ALWAYS the self list.
                let before = self.trade.self_list.len();
                self.trade.self_list.retain(|p| p.iid != item);
                let found = before != self.trade.self_list.len();
                self.panel_self.retain(|i| i.raw() != item);
                Applied::Refused {
                    item: ObjectId(item),
                    reason,
                    found,
                }
            }
            TradeEvent::ClearAcceptance => {
                // §3.17.6: the panel is fully reset and the Trade object is NOT
                // touched — the disagreement this creates is what forces the next
                // accept down the out-of-sync path.
                let panel_self = std::mem::take(&mut self.panel_self);
                self.panel_partner.clear();
                Applied::PanelCleared { panel_self }
            }
        }
    }

    // --- the six gestures (§3.16.1's senders, with their local writes) ------------

    /// `0x01F6`, gated on peace mode (§3.16.2): any other combat mode prints a local
    /// string and never touches the wire. The gesture is the ordinary "use" aimed at
    /// a player; the panel plays no part.
    pub fn open_trade(partner: ObjectId, combat_mode: u32) -> Option<TradeAction> {
        (combat_mode == MODE_PEACE).then_some(TradeAction::Open { partner })
    }

    /// `0x01F7` — sent by the panel hiding or the partner leaving [`PARTNER_RANGE`];
    /// no local state moves (the window is cleared by the server's answer).
    pub fn close(&self) -> TradeAction {
        TradeAction::Close
    }

    /// `gmSecureTradeUI::AddItem`'s local half (`ui/panels.md` §6.7.5 item 3): the item goes
    /// into the panel's own list BEFORE the `0x01F8`; answers whether it was added (an item
    /// already listed is not).
    pub fn add_self_local(&mut self, item: ObjectId) -> bool {
        if self.panel_self.contains(&item) {
            return false;
        }
        self.panel_self.push(item);
        true
    }

    /// `0x01F8` — offer one object. The slot word is the panel row retail fills from
    /// its own listbox; it is `0` in all 2,049 captured sends and a client that
    /// always sends `0` is indistinguishable from retail over the whole corpus
    /// (§3.16.3). The `Trade` object moves only on the server's side-1 `0x0200`; the PANEL
    /// row is added first by [`TradeWindow::add_self_local`] (`ui/panels.md` §6.7.5).
    pub fn add_item(&self, item: ObjectId) -> TradeAction {
        TradeAction::Add { item, slot: 0 }
    }

    /// `ClientTradeSystem::AcceptTrade` (`messages-outbound.md` §3.16.6 rule 1): `_accepted = 1`,
    /// then the whole `Trade` — no length check; that check is the panel's `AcceptTheTrade`
    /// ([`TradeWindow::accept_gesture`]). Item EXT33: a host's accept is this call.
    pub fn accept_trade(&mut self) -> TradeAction {
        self.trade.accepted = true;
        TradeAction::Accept(self.snapshot())
    }

    /// The accept button (§3.16.7): compare the `Trade`'s two list lengths against
    /// the panel's two and either arm-and-send the whole window or send the empty
    /// out-of-sync report. The arming happens HERE, before the send (§3.16.6 rule
    /// 1) — the one local write on the accept path.
    pub fn accept_gesture(&mut self) -> AcceptGesture {
        let in_sync = self.trade.self_list.len() == self.panel_self.len()
            && self.trade.partner_list.len() == self.panel_partner.len();
        if !in_sync {
            return AcceptGesture::OutOfSync(TradeAction::Accept(Trade::out_of_sync_report()));
        }
        self.trade.accepted = true;
        AcceptGesture::Accept(TradeAction::Accept(self.snapshot()))
    }

    /// `0x01FB` — clear the own flag, then send (§3.16.5's read: `DeclineTrade`
    /// clears `_accepted` and tail-jumps to the sender).
    pub fn decline(&mut self) -> TradeAction {
        self.trade.accepted = false;
        TradeAction::Decline
    }

    /// `0x0204` — send and touch nothing; the window is cleared by the `0x0205` the
    /// server sends back (§3.16.5). Also the plugin API's `TradeWindow_Clear`.
    pub fn reset(&self) -> TradeAction {
        TradeAction::Reset
    }

    /// §3.17.5: the accept control is disabled whenever both item lists are empty.
    pub fn accept_control_enabled(&self) -> bool {
        !(self.panel_self.is_empty() && self.panel_partner.is_empty())
    }

    /// The wire form of the current window — what a genuine `0x01FA` carries.
    fn snapshot(&self) -> Trade {
        Trade {
            partner: self.trade.partner,
            stamp: self.trade.stamp,
            status: self.trade.status,
            initiator: self.trade.initiator as u32,
            accepted: self.trade.accepted as u32,
            p_accepted: self.trade.p_accepted as u32,
            self_list: self.trade.self_list.clone(),
            partner_list: self.trade.partner_list.clone(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ME: ObjectId = ObjectId(0x5000_0001);
    const THEM: u32 = 0x5000_0002;

    fn open_window() -> TradeWindow {
        let mut w = TradeWindow::new(ME);
        let applied = w.apply(&TradeEvent::Register {
            initiator: ME.raw(),
            partner: THEM,
            stamp: 3.93e8,
        });
        assert_eq!(
            applied,
            Applied::Registered {
                partner: THEM,
                initiator: true
            }
        );
        w
    }

    fn add(w: &mut TradeWindow, item: u32, s: u32) {
        w.apply(&TradeEvent::Add {
            item,
            side: s,
            slot: 0,
        });
    }

    /// §3.17.3: `_initiator` is computed against the own id, never stored as the
    /// received word — the non-initiator gets `initiator == partner` and must come
    /// out false.
    #[test]
    fn initiator_is_a_computed_boolean() {
        let mut w = TradeWindow::new(ME);
        w.apply(&TradeEvent::Register {
            initiator: THEM,
            partner: THEM,
            stamp: 1.0,
        });
        assert!(!w.trade.initiator);
        assert_eq!(w.trade.status, status::OPEN);
        assert_eq!(w.trade.partner, THEM);
    }

    /// §3.16.6 the handshake, end to end: content lands only from server events,
    /// both accepts move only on server events (plus the two local writes the
    /// client's own senders make), and the add-clears-accepts rule arrives FROM THE
    /// SERVER — the client never self-clears on an add.
    #[test]
    fn an_add_after_an_accept_clears_both_accepts() {
        let mut w = open_window();
        add(&mut w, 0xA1, side::SELF);
        add(&mut w, 0xB1, side::PARTNER);

        // Both sides accept, as the server reports it.
        w.apply(&TradeEvent::Accept { who: ME.raw() });
        w.apply(&TradeEvent::Accept { who: THEM });
        assert!(w.trade.accepted && w.trade.p_accepted);

        // A content change: the partner adds another item. The CLIENT does not
        // self-clear (§3.16.6 rule 2, CONFIRMED) --
        add(&mut w, 0xB2, side::PARTNER);
        assert!(w.trade.accepted && w.trade.p_accepted);

        // -- the clearing is the SERVER's, and it arrives as events: the who==0
        // arm of 0x0202 clears the own flag, 0x0203 clears the partner's.
        w.apply(&TradeEvent::Accept { who: 0 });
        w.apply(&TradeEvent::Decline { who: THEM });
        assert!(!w.trade.accepted && !w.trade.p_accepted);
    }

    /// §3.17.6 + §3.16.7: `0x0208` clears the panel and NOT the trade, and the next
    /// accept gesture is forced down the out-of-sync path — the empty `0x01FA`, no
    /// local flag armed.
    #[test]
    fn clear_acceptance_forces_the_out_of_sync_report() {
        let mut w = open_window();
        add(&mut w, 0xA1, side::SELF);
        add(&mut w, 0xB1, side::PARTNER);
        w.apply(&TradeEvent::Accept { who: ME.raw() });

        assert_eq!(
            w.apply(&TradeEvent::ClearAcceptance),
            Applied::PanelCleared {
                panel_self: vec![ObjectId(0xA1)]
            }
        );
        // The deliberate disagreement: panel empty, trade lists intact, flag kept.
        assert!(w.panel_self.is_empty() && w.panel_partner.is_empty());
        assert_eq!(w.trade.self_list.len(), 1);
        assert_eq!(w.trade.partner_list.len(), 1);
        assert!(w.trade.accepted);

        match w.accept_gesture() {
            AcceptGesture::OutOfSync(TradeAction::Accept(t)) => {
                assert!(t.is_out_of_sync_report());
                assert_eq!(t.stamp, -1.0);
            }
            other => panic!("expected the empty report, got {other:?}"),
        }
    }

    /// §3.16.6 rule 1 + rule 3: a genuine accept arms the flag BEFORE the send and
    /// echoes the whole window; the commit's `0x0205` then names exactly the two
    /// offered sets — and the model moves nothing (it has no tree to move on; the
    /// swap is M6's answers).
    #[test]
    fn commit_names_exactly_the_swapped_sets() {
        let mut w = open_window();
        add(&mut w, 0xA1, side::SELF);
        add(&mut w, 0xA2, side::SELF);
        add(&mut w, 0xB1, side::PARTNER);

        match w.accept_gesture() {
            AcceptGesture::Accept(TradeAction::Accept(t)) => {
                assert_eq!(t.accepted, 1); // armed before the send
                assert_eq!(t.partner, THEM);
                assert_eq!(t.stamp, 3.93e8); // the echo, untouched
                assert_eq!(t.self_list.len(), 2);
                assert_eq!(t.partner_list.len(), 1);
            }
            other => panic!("expected a genuine accept, got {other:?}"),
        }
        assert!(w.trade.accepted);

        w.apply(&TradeEvent::Accept { who: THEM });
        let applied = w.apply(&TradeEvent::Reset { who: THEM });
        assert_eq!(
            applied,
            Applied::Reset {
                who: THEM,
                both_accepted: true,
                self_items: vec![ObjectId(0xA1), ObjectId(0xA2)],
                partner_items: vec![ObjectId(0xB1)],
                panel_self: vec![ObjectId(0xA1), ObjectId(0xA2)],
            }
        );
        // Trade::Reset's exact extent: lists and flags flushed, status and partner
        // deliberately kept (§3.17.7).
        assert!(w.trade.self_list.is_empty() && w.trade.partner_list.is_empty());
        assert!(!w.trade.accepted && !w.trade.p_accepted);
        assert_eq!(w.trade.status, status::OPEN);
        assert_eq!(w.trade.partner, THEM);
    }

    /// §3.17.4: the side switch — 1 is mine, 2 is the partner's, and only the
    /// partner's arm pins the object out of the destruction queue.
    #[test]
    fn side_two_pins_the_partners_item() {
        let mut w = open_window();
        let a = w.apply(&TradeEvent::Add {
            item: 0xA1,
            side: side::SELF,
            slot: 0,
        });
        assert_eq!(
            a,
            Applied::Added {
                item: ObjectId(0xA1),
                unqueue: None
            }
        );
        let b = w.apply(&TradeEvent::Add {
            item: 0xB1,
            side: side::PARTNER,
            slot: 0,
        });
        assert_eq!(
            b,
            Applied::Added {
                item: ObjectId(0xB1),
                unqueue: Some(ObjectId(0xB1))
            }
        );
        assert_eq!(w.trade.self_list[0].iid, 0xA1);
        assert_eq!(w.trade.partner_list[0].iid, 0xB1);
    }

    /// §3.17.7: a `0x0207` removes from the SELF list always — even though the
    /// refused item is named without a side.
    #[test]
    fn failure_removes_from_the_self_list() {
        let mut w = open_window();
        add(&mut w, 0xA1, side::SELF);
        add(&mut w, 0xA1, side::PARTNER); // same id offered by them: must survive
        let applied = w.apply(&TradeEvent::Failure {
            item: 0xA1,
            reason: 1062,
        });
        assert_eq!(
            applied,
            Applied::Refused {
                item: ObjectId(0xA1),
                reason: 1062,
                found: true
            }
        );
        assert!(w.trade.self_list.is_empty());
        assert_eq!(w.trade.partner_list.len(), 1);
    }

    /// §3.16.5: decline clears the own flag locally before the send; reset touches
    /// nothing at all.
    #[test]
    fn decline_clears_locally_and_reset_does_not() {
        let mut w = open_window();
        add(&mut w, 0xA1, side::SELF);
        w.apply(&TradeEvent::Accept { who: ME.raw() });
        assert!(w.trade.accepted);

        assert_eq!(w.decline(), TradeAction::Decline);
        assert!(!w.trade.accepted);

        w.apply(&TradeEvent::Accept { who: ME.raw() });
        assert_eq!(w.reset(), TradeAction::Reset);
        assert!(w.trade.accepted, "reset sends and touches nothing");
        assert_eq!(w.trade.self_list.len(), 1);
    }

    /// §3.16.2: opening is gated on peace mode and is not a panel gesture.
    #[test]
    fn open_is_gated_on_peace_mode() {
        assert_eq!(
            TradeWindow::open_trade(ObjectId(THEM), MODE_PEACE),
            Some(TradeAction::Open {
                partner: ObjectId(THEM)
            })
        );
        for mode in [0, 2, 3] {
            assert_eq!(TradeWindow::open_trade(ObjectId(THEM), mode), None);
        }
    }

    /// §3.17.7: `0x01FF` resets the trade AND clears the stored partner — unlike
    /// `0x0205`, which keeps it.
    #[test]
    fn close_clears_the_partner() {
        let mut w = open_window();
        add(&mut w, 0xA1, side::SELF);
        w.apply(&TradeEvent::Close { reason: 1105 });
        assert_eq!(w.trade.partner, 0);
        assert!(w.trade.self_list.is_empty());
        assert!(!w.accept_control_enabled());
    }
}

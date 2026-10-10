//! The fellowship roster as **state** — `specs/net/messages-inbound.md` §3.14.5 /
//! §3.14.6 / §3.14.7, over [`ac_proto::fellowevents`]'s bytes, plus §3.13.4's compound
//! Quit and §3.13.5's six local refusals over [`ac_proto::fellowship`]'s.
//!
//! Six of the seven inbound messages are not reports, they are **edits**, and this
//! module is where they land. The split is the one `ac-proto`'s module docs state:
//! `ac-proto` owns byte layout, and what a message *does to the roster* is here.
//!
//! ## The one law that governs the whole module
//!
//! **Nothing here mutates on send — with ONE exception retail makes.**
//! [`FellowshipModel::apply`] is the only way the roster changes, and it takes an event
//! the server sent. The outbound builders read the model and never write it, except
//! the Open/Close button: `gmFellowshipUI::ListenToElementMessage` toggles the LOCAL
//! `Fellowship::_open_fellow` (`x = (x == 0)`) and sends the result before the server
//! has confirmed anything (§3.13.3) — [`FellowshipModel::toggle_openness`], item FE2.
//! The next `0x02BE` restates the value, as it does in retail.
//!
//! ## What each message does (§3.14.5)
//!
//! | Message | Effect |
//! |---|---|
//! | `0x02BE FullUpdate` | **REPLACES the whole object** — roster, name, leader, all four flags, the departed table. Nothing is merged and nothing survives. |
//! | `0x02C0 UpdateFellow` | **ADDS or REPLACES one member**, whole, never field-merged — and it does so **even for `update_type` 0**, which the panel ignores. |
//! | `0x00A3 Quit` | **REMOVES one member — or destroys the fellowship** if the id is your own. There is no separate "you were removed" opcode. |
//! | `0x00A4 Dismiss` | The same two-branch rule, on byte-identical code. |
//! | `0x02BF Disband` | **DESTROYS the fellowship**, unconditionally. |
//! | `0x01C9` / `0x01CA` | **Nothing.** Both handlers are one folded stub, and retail never sends either. |
//!
//! ## Three client-side rules the server never states (§3.14.7)
//!
//! 1. **Nine members**, and the cap is the *client's*: it only ever disables the
//!    Recruit button. **Nothing rejects a larger roster on arrival**, so
//!    [`FellowshipModel::apply`] does not enforce it and [`FellowshipModel::is_full`]
//!    is asked by the send path instead.
//! 2. **`_even_xp_split` is recomputed locally and the server's value discarded** — but
//!    only after `AddFellow`, `UpdateFellow` and `RemoveFellow`. A `0x02BE` is
//!    `Fellowship::operator=` and runs none of the three, so a full update leaves the
//!    server's value standing until the next single-member edit. That is the precise
//!    reading of §3.14.7 rule 2 and of §6L `[A9]`'s call table, and it is *not* the same
//!    as "after every roster change".
//! 3. **A departed member has a 15-minute door**, and it is entirely client-side and
//!    silent — so it can make this model **diverge from the server**, which is what
//!    retail does. See [`FellowshipModel::apply_at`].
//!
//! Verified by `cargo xtask parity social-event`; the send half by `social-action`.

use ac_proto::fellowevents::{update_scope, Fellow, FellowEvent, Fellowship};
use ac_proto::fellowship::FellowshipAction;
use ac_proto::outbound::ActionPayload;
use ac_proto::wire::PString;
use ac_types::ObjectId;

/// §3.14.7 rule 1: `Fellowship::IsFull` is `_fellowship_table._currNum >= 9`.
pub const MAX_FELLOWS: usize = 9;

/// §3.14.7 rule 3: `AddFellow`'s single `CMP EAX,900` — fifteen minutes.
pub const DEPARTED_DOOR_SECONDS: f64 = 900.0;

/// §3.14.7 rule 2: the level floor under which the even split can be broken.
pub const EVEN_SPLIT_LEVEL_FLOOR: u32 = 50;

/// §3.14.7 rule 2: how far a level may sit from the leader's before the split breaks.
pub const EVEN_SPLIT_LEVEL_SPREAD: i64 = 5;

/// §3.14.7 rule 2: `RecalculateEvenXPSplitting` seeds its minimum here.
pub const EVEN_SPLIT_LEVEL_SEED: u32 = 100_000;

/// §3.14.7 rule 4: `FellowshipSystem::GetEvenSplitXPPctg` maps a member count 1…10 to
/// a share, and **0.0 for anything else**.
///
/// The table has **ten** entries against the nine-member cap of rule 1, so the tenth is
/// unreachable — recorded as the oddity it is, not as a rule.
pub const EVEN_SPLIT_PCTG: [f32; 10] = [
    1.0,
    0.75,
    0.6,
    0.55,
    0.5,
    0.45,
    0.4,
    0.35,
    0.311_111_1,
    0.28,
];

/// `0x02C0`'s trailing word (§3.14.6), named. The panel has three compares and **no
/// compare against 0**, so `0` is defined by its absence and is never observed.
pub fn fellow_update_scope(v: u32) -> Option<&'static str> {
    match v {
        update_scope::UNDEF => Some("Undef"),
        update_scope::FULL => Some("Full"),
        update_scope::STATS => Some("Stats"),
        update_scope::VITALS => Some("Vitals"),
        _ => None,
    }
}

/// `FellowshipSystem::GetEvenSplitXPPctg` — a table lookup, not a formula.
pub fn even_split_pctg(members: usize) -> f32 {
    match members {
        1..=10 => EVEN_SPLIT_PCTG[members - 1],
        _ => 0.0,
    }
}

/// What one applied event did to the roster. Every variant is an outcome §3.14.5
/// states; `social-event` censuses them over the corpus.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Applied {
    /// `0x01C9` / `0x01CA`, and any edit that arrived with no fellowship to edit.
    Nothing,
    /// `0x02BE` — the whole object replaced. `true` if there was no fellowship before.
    Replaced { was_new: bool },
    /// `0x02C0` on an id that was **not** a fellow. The handler asks `IsFellow` first
    /// precisely so it can raise "fellow added" rather than "fellow updated", which is
    /// how a recruit becomes visible.
    Added(ObjectId),
    /// `0x02C0` on an id that already was one — the whole `Fellow` is replaced.
    Replaced1(ObjectId),
    /// `0x02C0` refused by §3.14.7 rule 3's door. **Silent, client-side, and a real
    /// divergence from the server** — retail behaves this way.
    AddRefusedByDoor(ObjectId),
    /// `0x00A3` / `0x00A4` naming someone else, who was in the roster.
    Removed(ObjectId),
    /// `0x00A3` / `0x00A4` naming someone else, who was not.
    NotAMember(ObjectId),
    /// `0x02BF`, or a `0x00A3` / `0x00A4` naming **you**.
    Destroyed,
}

/// The client's one `CFellowship`, behind `ClientFellowshipSystem::m_pFellowship`.
///
/// The received [`Fellowship`] is kept as-is rather than copied into a parallel model:
/// `0x02BE` is a whole-object assignment and every other edit touches one entry of the
/// same structure, so a second representation would be a second source of truth about a
/// roster the server restates in full at every opportunity.
#[derive(Debug, Clone, Default)]
pub struct FellowshipModel {
    /// `SmartBox::smartbox->player_id` — the id `0x00A3` / `0x00A4` compare against.
    /// Without it those two messages cannot be told from "someone else left", so it is
    /// required rather than optional.
    player_id: ObjectId,
    fellowship: Option<Fellowship>,
}

impl FellowshipModel {
    pub fn new(player_id: ObjectId) -> FellowshipModel {
        FellowshipModel {
            player_id,
            fellowship: None,
        }
    }

    pub fn player_id(&self) -> ObjectId {
        self.player_id
    }

    /// The whole fellowship, or `None` when there is none.
    pub fn fellowship(&self) -> Option<&Fellowship> {
        self.fellowship.as_ref()
    }

    /// The roster, in wire order. Empty when there is no fellowship.
    pub fn roster(&self) -> &[(u32, Fellow)] {
        self.fellowship.as_ref().map_or(&[], |f| &f.roster)
    }

    /// `_fellowship_table`'s ITERATION order (`ui/panels.md` §6.10.3 item 8, A·R324, item
    /// OK1): a `PackableHashTable` of the `0x02BE` header's bucket count (its top half, 16 in
    /// every retail roster), walked bucket 0, 1, …, each chain from its head; `add` puts a
    /// key in bucket `id mod n` at the HEAD. The roster here is kept in insertion order
    /// (`UnPack`'s wire order, then each `0x02C0` add appended; an update keeps its place),
    /// so a bucket's chain is its members in REVERSE roster order.
    pub fn bucket_order(&self) -> Vec<u32> {
        let Some(f) = self.fellowship.as_ref() else {
            return Vec::new();
        };
        let n = (f.roster_header >> 16).max(1);
        (0..n)
            .flat_map(|b| {
                f.roster
                    .iter()
                    .rev()
                    .map(|(id, _)| *id)
                    .filter(move |id| id % n == b)
            })
            .collect()
    }

    pub fn len(&self) -> usize {
        self.roster().len()
    }

    pub fn is_empty(&self) -> bool {
        self.roster().is_empty()
    }

    /// `Fellowship::IsFull` — §3.14.7 rule 1's nine, read off the live count rather
    /// than off the wire header, which is a bucket count and not a member count.
    pub fn is_full(&self) -> bool {
        self.len() >= MAX_FELLOWS
    }

    /// `Fellowship::IsFellow`.
    pub fn is_fellow(&self, id: ObjectId) -> bool {
        self.fellow(id).is_some()
    }

    pub fn fellow(&self, id: ObjectId) -> Option<&Fellow> {
        self.fellowship.as_ref().and_then(|f| f.fellow(id.raw()))
    }

    /// The leader's id, or `None` when there is no fellowship.
    pub fn leader(&self) -> Option<ObjectId> {
        self.fellowship.as_ref().map(|f| ObjectId(f.leader))
    }

    pub fn is_leader(&self) -> bool {
        self.leader() == Some(self.player_id)
    }

    /// `Fellowship::GetLeadersLevel`, which returns `0xFFFFFFFF` when the leader is not
    /// a roster member — a case that really occurs (1 of 2,432 captured full updates),
    /// which is why this answers `None` rather than 0.
    pub fn leaders_level(&self) -> Option<u32> {
        let f = self.fellowship.as_ref()?;
        f.fellow(f.leader).map(|m| m.level)
    }

    /// Apply one server event with the departure door **open** — the reading a replay
    /// of captured traffic must take, because `_fellows_departed` mixes two clocks (the
    /// server's stamps in a received roster and `Timer::get_real_time()` written by a
    /// local removal) and a capture carries neither of this client's.
    pub fn apply(&mut self, event: &FellowEvent) -> Applied {
        // Any `now` at or below every stamp leaves the door open; f64::MIN is that
        // value for every stamp the wire can carry.
        self.apply_at(event, f64::MIN)
    }

    /// Apply one server event at wall-clock `now` (`Timer::get_real_time()`'s scale).
    ///
    /// `now` is used for exactly two things and both are §3.14.7 rule 3's: stamping a
    /// removal while the fellowship is locked, and testing the 900-second door before
    /// a re-insert. **The door can refuse a member the server just sent**, silently —
    /// that is retail's behaviour and it is reported as [`Applied::AddRefusedByDoor`]
    /// rather than hidden.
    pub fn apply_at(&mut self, event: &FellowEvent, now: f64) -> Applied {
        match event {
            FellowEvent::FellowUpdateDone { .. } | FellowEvent::FellowStatsDone { .. } => {
                Applied::Nothing
            }
            FellowEvent::FullUpdate { fellowship, .. } => {
                let was_new = self.fellowship.is_none();
                // `Fellowship::operator=` — nothing merged, nothing survives. Note
                // what does NOT run here: `RecalculateEvenXPSplitting` (§3.14.7 rule 2
                // names the three single-member mutators, and this is not one).
                self.fellowship = Some(fellowship.clone());
                Applied::Replaced { was_new }
            }
            FellowEvent::Disband => {
                self.delete_fellowship();
                Applied::Destroyed
            }
            FellowEvent::Quit { fellow } | FellowEvent::Dismiss { fellow } => {
                let id = ObjectId(*fellow);
                if id == self.player_id {
                    self.delete_fellowship();
                    return Applied::Destroyed;
                }
                let Some(f) = self.fellowship.as_mut() else {
                    return Applied::Nothing;
                };
                match f.roster.iter().position(|(k, _)| *k == id.raw()) {
                    Some(i) => {
                        f.roster.remove(i);
                        // `HandleLockedRemoveFellow` stamps every removal made while
                        // `_locked` is set, and only then.
                        if f.locked != 0 {
                            f.departed.retain(|(k, _)| *k != id.raw());
                            f.departed.push((id.raw(), now as i32));
                        }
                        self.recalculate_even_xp_splitting();
                        Applied::Removed(id)
                    }
                    None => Applied::NotAMember(id),
                }
            }
            FellowEvent::UpdateFellow {
                fellow_id, fellow, ..
            } => {
                let id = ObjectId(*fellow_id);
                let Some(f) = self.fellowship.as_mut() else {
                    return Applied::Nothing;
                };
                // `IsFellow` is asked BEFORE the update, which is the whole reason the
                // client can say "added" rather than "updated".
                match f.roster.iter().position(|(k, _)| *k == id.raw()) {
                    Some(i) => {
                        // `Fellow::operator=` — the record is replaced whole, never
                        // field-merged.
                        f.roster[i].1 = fellow.clone();
                        self.recalculate_even_xp_splitting();
                        Applied::Replaced1(id)
                    }
                    None => {
                        if !Self::add_allowed(f, id.raw(), now) {
                            return Applied::AddRefusedByDoor(id);
                        }
                        f.roster.push((id.raw(), fellow.clone()));
                        self.recalculate_even_xp_splitting();
                        Applied::Added(id)
                    }
                }
            }
        }
    }

    /// `AddFellow`'s door (§3.14.7 rule 3): a **departed** member may be re-inserted
    /// only while the fellowship is unlocked, or within 900 seconds of the stamp. A
    /// member who never departed is not subject to it at all — the rule's subject is
    /// "a departed member".
    fn add_allowed(f: &Fellowship, id: u32, now: f64) -> bool {
        let Some((_, stamp)) = f.departed.iter().find(|(k, _)| *k == id) else {
            return true;
        };
        f.locked == 0 || (now - f64::from(*stamp)) < DEPARTED_DOOR_SECONDS
    }

    /// `DeleteFellowship` — and note what it is *not*: a plain free. Retail copies the
    /// roster out first and raises `CM_Character::SendNotice_ChangeRadarLook` for every
    /// member, because fellows are drawn on the radar in their own colours. Every
    /// mutation above does the same for the ids it touches. A client with a radar must
    /// repaint on all six; that repaint is a UI concern and is deliberately not modelled
    /// here, but the ids are recoverable from the state before the call.
    fn delete_fellowship(&mut self) {
        self.fellowship = None;
    }

    /// `Fellowship::RecalculateEvenXPSplitting` (§3.14.7 rule 2), run after each of the
    /// three single-member mutators and **not** after a full update.
    ///
    /// A parity client that trusts the wire value disagrees with retail's display the
    /// moment a member's level changes.
    pub fn recalculate_even_xp_splitting(&mut self) {
        let Some(f) = self.fellowship.as_mut() else {
            return;
        };
        if f.share_xp == 0 {
            return;
        }
        f.even_xp_split = 1;
        let mut lowest = EVEN_SPLIT_LEVEL_SEED;
        let mut highest = 0u32;
        for (_, m) in &f.roster {
            lowest = lowest.min(m.level);
            highest = highest.max(m.level);
        }
        // `GetLeadersLevel` returns 0xFFFFFFFF when the leader is not in the roster;
        // the comparisons below are done in i64 so that value cannot wrap a `+ 5`.
        let leader = f
            .fellow(f.leader)
            .map_or(i64::from(u32::MAX), |m| i64::from(m.level));
        let (lowest, highest) = (i64::from(lowest), i64::from(highest));
        if lowest < i64::from(EVEN_SPLIT_LEVEL_FLOOR)
            && (highest > leader + EVEN_SPLIT_LEVEL_SPREAD
                || leader > lowest + EVEN_SPLIT_LEVEL_SPREAD)
        {
            f.even_xp_split = 0;
        }
    }
}

// --- the send half (§3.13.4 / §3.13.5) -------------------------------------------------

/// Why a fellowship button produced no message (§3.13.5). Every refusal is local,
/// prints through `SendNotice_DisplayStringInfo(0x1A, …)` and costs the server nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FellowshipRefused {
    /// All six panel senders, when `m_pFellowship` is null: **silent return**, no line.
    NoFellowship,
    /// `Event_Recruit` on yourself, or on something that is not a player.
    CantRecruitSelf,
    /// `Event_Recruit` on someone already in the roster.
    PlayerAlreadyInFellowship,
    /// `Event_Dismiss` on someone who is not a fellow.
    DismisseeNotInFellowship,
    /// `Event_Dismiss` on yourself.
    CantDismissSelf,
    /// `Event_AssignNewLeader` on someone who is not a fellow. **The one message in the
    /// band that is not in the string table** — it is a hard-coded literal.
    NotInTheFellowship,
    /// `Event_AssignNewLeader` on yourself.
    SelfAlreadyLeader,
}

impl FellowshipRefused {
    /// The string-table id, or `None` for the two that have none: the silent return,
    /// and the one hard-coded literal.
    pub fn string_id(self) -> Option<&'static str> {
        match self {
            FellowshipRefused::NoFellowship | FellowshipRefused::NotInTheFellowship => None,
            FellowshipRefused::CantRecruitSelf => Some("ID_Fellowship_Error_CantRecruitSelf"),
            FellowshipRefused::PlayerAlreadyInFellowship => {
                Some("ID_Fellowship_Error_PlayerAlreadyInFellowship")
            }
            FellowshipRefused::DismisseeNotInFellowship => {
                Some("ID_Fellowship_Error_DismisseeNotInFellowship")
            }
            FellowshipRefused::CantDismissSelf => Some("ID_Fellowship_Error_CantDismissSelf"),
            FellowshipRefused::SelfAlreadyLeader => Some("ID_Fellowship_Error_SelfAlreadyLeader"),
        }
    }

    /// The literal retail prints for the one refusal that is not in the string table.
    /// Everything else answers `None`: those sentences live in the DAT string table
    /// (`M12`), and inventing them here would be a guess.
    pub fn literal(self) -> Option<&'static str> {
        match self {
            FellowshipRefused::NotInTheFellowship => Some("That person is not in the fellowship."),
            _ => None,
        }
    }
}

impl FellowshipModel {
    /// `gmFellowshipUI::CreateFellowship` — the Create button.
    ///
    /// **Not gated on anything.** `Event_Create` sends whatever is in the name box,
    /// including an empty string; whether a fellowship may be created here at all is
    /// the server's rule. `share_xp` is the sender's own `FellowshipShareXP` option
    /// **read at the moment the button is pressed** — a snapshot, and the only place in
    /// the whole protocol where a fellowship's share-XP flag can be set.
    pub fn create(name: &str, share_xp: bool) -> ActionPayload {
        ActionPayload::Fellowship(FellowshipAction::Create {
            name: PString::new(name),
            share_xp: u32::from(share_xp),
        })
    }

    /// `gmFellowshipUI::RecruitFellow` — the Recruit button, on the **world**
    /// selection. `target_is_player` is the caller's: this crate has no object store.
    pub fn recruit(
        &self,
        target: ObjectId,
        target_is_player: bool,
    ) -> Result<ActionPayload, FellowshipRefused> {
        self.fellowship
            .as_ref()
            .ok_or(FellowshipRefused::NoFellowship)?;
        if !target_is_player || target == self.player_id {
            return Err(FellowshipRefused::CantRecruitSelf);
        }
        if self.is_fellow(target) {
            return Err(FellowshipRefused::PlayerAlreadyInFellowship);
        }
        Ok(ActionPayload::Fellowship(FellowshipAction::Recruit {
            fellow: target,
        }))
    }

    /// `gmFellowshipUI::DismissFellow` — the Dismiss button, on the **panel list**
    /// selection, which is a different selection from Recruit's.
    pub fn dismiss(&self, target: ObjectId) -> Result<ActionPayload, FellowshipRefused> {
        self.fellowship
            .as_ref()
            .ok_or(FellowshipRefused::NoFellowship)?;
        if target == self.player_id {
            return Err(FellowshipRefused::CantDismissSelf);
        }
        if !self.is_fellow(target) {
            return Err(FellowshipRefused::DismisseeNotInFellowship);
        }
        Ok(ActionPayload::Fellowship(FellowshipAction::Dismiss {
            fellow: target,
        }))
    }

    /// `gmFellowshipUI::AssignLeadershipToFellow` — the Leader button.
    pub fn assign_new_leader(&self, target: ObjectId) -> Result<ActionPayload, FellowshipRefused> {
        self.fellowship
            .as_ref()
            .ok_or(FellowshipRefused::NoFellowship)?;
        if target == self.player_id {
            return Err(FellowshipRefused::SelfAlreadyLeader);
        }
        if !self.is_fellow(target) {
            return Err(FellowshipRefused::NotInTheFellowship);
        }
        Ok(ActionPayload::Fellowship(
            FellowshipAction::AssignNewLeader { new_leader: target },
        ))
    }

    /// **The compound Quit** (§3.13.4): two messages that look like one.
    ///
    /// When you are the leader and the fellowship has another member, the Quit button
    /// first sends `0x0290 AssignNewLeader` naming an **arbitrary non-leader fellow**
    /// and *then* `0x00A3 0`. Leadership is handed off before the leader walks out.
    /// Otherwise it is the single `0x00A3 0`.
    pub fn quit(&self) -> Result<Vec<ActionPayload>, FellowshipRefused> {
        let f = self
            .fellowship
            .as_ref()
            .ok_or(FellowshipRefused::NoFellowship)?;
        let mut out = Vec::with_capacity(2);
        if self.is_leader() {
            if let Some((id, _)) = f.roster.iter().find(|(k, _)| *k != f.leader) {
                out.push(ActionPayload::Fellowship(
                    FellowshipAction::AssignNewLeader {
                        new_leader: ObjectId(*id),
                    },
                ));
            }
        }
        out.push(ActionPayload::Fellowship(FellowshipAction::Quit {
            disband: 0,
        }));
        Ok(out)
    }

    /// The Disband button — the **same sender** as Quit, with the flag set. There is no
    /// "quit this person" form and no separate disband opcode.
    pub fn disband(&self) -> Result<ActionPayload, FellowshipRefused> {
        self.fellowship
            .as_ref()
            .ok_or(FellowshipRefused::NoFellowship)?;
        Ok(ActionPayload::Fellowship(FellowshipAction::Quit {
            disband: 1,
        }))
    }

    /// The Open/Close button's word without the local flip. **The word is the NEW
    /// openness.** The panel runs [`FellowshipModel::toggle_openness`], which flips the
    /// local copy first as retail does (see the module docs).
    pub fn change_openness(&self) -> Result<ActionPayload, FellowshipRefused> {
        let f = self
            .fellowship
            .as_ref()
            .ok_or(FellowshipRefused::NoFellowship)?;
        Ok(ActionPayload::Fellowship(
            FellowshipAction::ChangeOpenness {
                open: u32::from(f.open_fellow == 0),
            },
        ))
    }

    /// The Open/Close button as retail runs it (§3.13.3, item FE2): the LOCAL
    /// `_open_fellow` toggled (`x = (x == 0)`) FIRST, then `0x0291` carrying the result.
    /// A second press before the server's `0x02BE` therefore sends the flip back.
    pub fn toggle_openness(&mut self) -> Result<ActionPayload, FellowshipRefused> {
        let f = self
            .fellowship
            .as_mut()
            .ok_or(FellowshipRefused::NoFellowship)?;
        f.open_fellow = i32::from(f.open_fellow == 0);
        Ok(ActionPayload::Fellowship(
            FellowshipAction::ChangeOpenness {
                open: f.open_fellow as u32,
            },
        ))
    }

    /// `gmFellowshipUI::OnVisibilityChanged` — the subscribe / unsubscribe toggle.
    ///
    /// **Not gated on having a fellowship**: its caller is the panel's visibility
    /// change, and the word is the panel's own state.
    pub fn update_request(panel_open: bool) -> ActionPayload {
        ActionPayload::Fellowship(FellowshipAction::UpdateRequest {
            panel_open: u32::from(panel_open),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ac_proto::fellowevents::FellowshipLocks;

    const ME: ObjectId = ObjectId(0x5000_0001);
    const OTHER: ObjectId = ObjectId(0x5000_0002);
    const THIRD: ObjectId = ObjectId(0x5000_0003);

    fn member(level: u32) -> Fellow {
        Fellow {
            level,
            max_health: 100,
            current_health: 100,
            share_loot: 1,
            name: PString::new("x"),
            ..Default::default()
        }
    }

    fn roster_of(ids: &[(ObjectId, u32)], leader: ObjectId) -> Fellowship {
        Fellowship {
            roster_header: (16 << 16) | ids.len() as u32,
            roster: ids.iter().map(|(i, l)| (i.raw(), member(*l))).collect(),
            name: PString::new("Fellows"),
            leader: leader.raw(),
            share_xp: 1,
            even_xp_split: 1,
            open_fellow: 0,
            locked: 0,
            departed_header: 0,
            departed: vec![],
        }
    }

    fn seeded() -> FellowshipModel {
        let mut m = FellowshipModel::new(ME);
        m.apply(&FellowEvent::FullUpdate {
            fellowship: roster_of(&[(ME, 100), (OTHER, 100)], ME),
            locks: None,
        });
        m
    }

    /// **An add inserts exactly one member** and leaves every other entry untouched.
    #[test]
    fn an_add_inserts_exactly_one_member() {
        let mut m = seeded();
        let before: Vec<u32> = m.roster().iter().map(|(k, _)| *k).collect();
        let out = m.apply(&FellowEvent::UpdateFellow {
            fellow_id: THIRD.raw(),
            fellow: member(7),
            update_type: update_scope::FULL,
        });
        assert_eq!(out, Applied::Added(THIRD));
        assert_eq!(m.len(), before.len() + 1);
        let after: Vec<u32> = m.roster().iter().map(|(k, _)| *k).collect();
        assert_eq!(&after[..before.len()], &before[..], "existing rows moved");
        assert_eq!(m.fellow(THIRD).map(|f| f.level), Some(7));
    }

    /// §3.14.5: a second `0x02C0` on the same id **replaces the record whole** and does
    /// not insert a second row — and the whole record is replaced, not field-merged.
    #[test]
    fn a_second_update_replaces_rather_than_inserting() {
        let mut m = seeded();
        let out = m.apply(&FellowEvent::UpdateFellow {
            fellow_id: OTHER.raw(),
            fellow: Fellow {
                level: 275,
                ..Default::default()
            },
            update_type: update_scope::VITALS,
        });
        assert_eq!(out, Applied::Replaced1(OTHER));
        assert_eq!(m.len(), 2);
        let f = m.fellow(OTHER).unwrap();
        assert_eq!(f.level, 275);
        assert_eq!(f.max_health, 0, "the record is replaced, never merged");
    }

    /// §3.14.5 rule 2: the mutation happens **even for `update_type` 0**, which the
    /// panel ignores. A client that switches on the scope before touching the model
    /// drifts from retail here and nowhere else.
    #[test]
    fn update_type_zero_still_mutates() {
        let mut m = seeded();
        assert_eq!(
            m.apply(&FellowEvent::UpdateFellow {
                fellow_id: THIRD.raw(),
                fellow: member(7),
                update_type: update_scope::UNDEF,
            }),
            Applied::Added(THIRD)
        );
        assert!(m.is_fellow(THIRD));
    }

    /// **A departure clears exactly that member** and nothing else.
    #[test]
    fn a_quit_removes_exactly_that_member() {
        let mut m = seeded();
        m.apply(&FellowEvent::UpdateFellow {
            fellow_id: THIRD.raw(),
            fellow: member(7),
            update_type: update_scope::FULL,
        });
        assert_eq!(m.len(), 3);
        assert_eq!(
            m.apply(&FellowEvent::Quit {
                fellow: OTHER.raw()
            }),
            Applied::Removed(OTHER)
        );
        assert_eq!(m.len(), 2);
        assert!(m.is_fellow(ME) && m.is_fellow(THIRD) && !m.is_fellow(OTHER));
    }

    /// §3.14.5 rule 1: the **same** message means "you are out" when the id is yours,
    /// and there is no separate opcode for that. Both `0x00A3` and `0x00A4` branch.
    #[test]
    fn quit_or_dismiss_naming_you_destroys_the_fellowship() {
        for ev in [
            FellowEvent::Quit { fellow: ME.raw() },
            FellowEvent::Dismiss { fellow: ME.raw() },
        ] {
            let mut m = seeded();
            assert_eq!(m.apply(&ev), Applied::Destroyed);
            assert!(m.fellowship().is_none());
            assert_eq!(m.len(), 0);
        }
    }

    /// `0x02BF` destroys unconditionally — no payload qualifies it.
    #[test]
    fn disband_destroys_unconditionally() {
        let mut m = seeded();
        assert_eq!(m.apply(&FellowEvent::Disband), Applied::Destroyed);
        assert!(m.fellowship().is_none());
    }

    /// **A full update REPLACES**: nothing merged, nothing survives — including a
    /// member the previous roster had and the new one does not.
    #[test]
    fn a_full_update_replaces_the_whole_object() {
        let mut m = seeded();
        m.apply(&FellowEvent::UpdateFellow {
            fellow_id: THIRD.raw(),
            fellow: member(7),
            update_type: update_scope::FULL,
        });
        assert_eq!(m.len(), 3);
        let out = m.apply(&FellowEvent::FullUpdate {
            fellowship: roster_of(&[(OTHER, 5)], OTHER),
            locks: Some(FellowshipLocks::default()),
        });
        assert_eq!(out, Applied::Replaced { was_new: false });
        assert_eq!(m.len(), 1);
        assert!(!m.is_fellow(ME) && !m.is_fellow(THIRD));
        assert_eq!(m.leader(), Some(OTHER));
        assert_eq!(m.fellow(OTHER).map(|f| f.level), Some(5));
    }

    /// §3.14.5: an edit that arrives with no fellowship to edit does nothing rather
    /// than allocating one — only `0x02BE` allocates.
    #[test]
    fn edits_without_a_fellowship_do_nothing() {
        let mut m = FellowshipModel::new(ME);
        for ev in [
            FellowEvent::UpdateFellow {
                fellow_id: OTHER.raw(),
                fellow: member(1),
                update_type: update_scope::FULL,
            },
            FellowEvent::Quit {
                fellow: OTHER.raw(),
            },
        ] {
            assert_eq!(m.apply(&ev), Applied::Nothing);
            assert!(m.fellowship().is_none());
        }
        assert_eq!(
            m.apply(&FellowEvent::FullUpdate {
                fellowship: roster_of(&[(ME, 1)], ME),
                locks: None,
            }),
            Applied::Replaced { was_new: true }
        );
    }

    /// §3.14.8: the two messages retail never sends do nothing at all.
    #[test]
    fn the_two_folded_stubs_do_nothing() {
        let mut m = seeded();
        for ev in [
            FellowEvent::FellowUpdateDone { unknown: Some(1) },
            FellowEvent::FellowStatsDone { unknown: Some(1) },
        ] {
            assert_eq!(m.apply(&ev), Applied::Nothing);
            assert_eq!(m.len(), 2);
        }
    }

    /// §3.14.7 rule 3, both sides of the door — and the divergence it can cause.
    #[test]
    fn the_departure_door_is_fifteen_minutes_and_only_when_locked() {
        let mut base = roster_of(&[(ME, 100), (OTHER, 100)], ME);
        base.locked = 1;
        let mut m = FellowshipModel::new(ME);
        m.apply(&FellowEvent::FullUpdate {
            fellowship: base,
            locks: None,
        });
        // A removal while locked stamps the departed table.
        assert_eq!(
            m.apply_at(
                &FellowEvent::Quit {
                    fellow: OTHER.raw()
                },
                1_000.0
            ),
            Applied::Removed(OTHER)
        );
        assert_eq!(m.fellowship().unwrap().departed, vec![(OTHER.raw(), 1_000)]);

        // Inside the door: the server's re-insert lands.
        let readd = FellowEvent::UpdateFellow {
            fellow_id: OTHER.raw(),
            fellow: member(100),
            update_type: update_scope::FULL,
        };
        let mut inside = m.clone();
        assert_eq!(inside.apply_at(&readd, 1_800.0), Applied::Added(OTHER));

        // Past it: refused, silently, and the model now disagrees with the server.
        let mut outside = m.clone();
        assert_eq!(
            outside.apply_at(&readd, 1_000.0 + DEPARTED_DOOR_SECONDS),
            Applied::AddRefusedByDoor(OTHER)
        );
        assert!(!outside.is_fellow(OTHER));
    }

    /// The door's subject is a **departed** member: an unlocked fellowship never
    /// refuses, and neither does a locked one for someone who never left.
    #[test]
    fn the_door_only_applies_to_departed_members() {
        let mut m = seeded(); // unlocked
        assert_eq!(
            m.apply_at(
                &FellowEvent::UpdateFellow {
                    fellow_id: THIRD.raw(),
                    fellow: member(7),
                    update_type: update_scope::FULL,
                },
                f64::MAX
            ),
            Applied::Added(THIRD)
        );
    }

    /// §3.14.7 rule 2, and the part of it that is easy to get wrong: a **full update
    /// does not recompute**, but the next single-member edit does.
    #[test]
    fn even_xp_split_is_recomputed_only_by_the_three_mutators() {
        let mut f = roster_of(&[(ME, 100), (OTHER, 10)], ME);
        f.even_xp_split = 1; // the server says the split is even
        let mut m = FellowshipModel::new(ME);
        m.apply(&FellowEvent::FullUpdate {
            fellowship: f,
            locks: None,
        });
        assert_eq!(
            m.fellowship().unwrap().even_xp_split,
            1,
            "a full update must leave the server's value standing"
        );
        // The lowest level is under 50 and the leader is more than 5 above it, so the
        // first single-member edit breaks the split.
        m.apply(&FellowEvent::UpdateFellow {
            fellow_id: OTHER.raw(),
            fellow: member(10),
            update_type: update_scope::STATS,
        });
        assert_eq!(m.fellowship().unwrap().even_xp_split, 0);
    }

    /// The other branch of the same rule: `_share_xp` clear means the recompute does
    /// nothing at all, and a roster of equals keeps the even split.
    #[test]
    fn even_xp_split_holds_for_equals_and_is_skipped_without_share_xp() {
        let mut m = FellowshipModel::new(ME);
        m.apply(&FellowEvent::FullUpdate {
            fellowship: roster_of(&[(ME, 100), (OTHER, 100)], ME),
            locks: None,
        });
        m.recalculate_even_xp_splitting();
        assert_eq!(m.fellowship().unwrap().even_xp_split, 1);

        let mut f = roster_of(&[(ME, 100), (OTHER, 10)], ME);
        f.share_xp = 0;
        f.even_xp_split = 7; // an impossible value, kept to prove nothing ran
        let mut m = FellowshipModel::new(ME);
        m.apply(&FellowEvent::FullUpdate {
            fellowship: f,
            locks: None,
        });
        m.recalculate_even_xp_splitting();
        assert_eq!(m.fellowship().unwrap().even_xp_split, 7);
    }

    /// §3.14.5's invariant that is *almost* always true: a leader who is not a member
    /// must not panic anything. `GetLeadersLevel` answers `None`.
    #[test]
    fn a_leader_outside_the_roster_is_tolerated() {
        let mut m = FellowshipModel::new(ME);
        m.apply(&FellowEvent::FullUpdate {
            fellowship: roster_of(&[(ME, 10), (OTHER, 10)], THIRD),
            locks: None,
        });
        assert_eq!(m.leaders_level(), None);
        assert!(!m.is_leader());
        m.recalculate_even_xp_splitting();
        // lowest 10 < 50 and the sentinel leader level is far above it, so the split
        // breaks — the point is that nothing wrapped or panicked getting there.
        assert_eq!(m.fellowship().unwrap().even_xp_split, 0);
    }

    /// §3.14.7 rule 1: the cap is the client's and only gates the send path — nothing
    /// rejects an over-cap roster on arrival.
    #[test]
    fn the_nine_cap_gates_sending_and_not_arrival() {
        let ids: Vec<(ObjectId, u32)> = (1..=10).map(|i| (ObjectId(0x5000_0000 + i), 10)).collect();
        let mut m = FellowshipModel::new(ME);
        m.apply(&FellowEvent::FullUpdate {
            fellowship: roster_of(&ids, ME),
            locks: None,
        });
        assert_eq!(m.len(), 10, "an over-cap roster must still be stored");
        assert!(m.is_full());
    }

    /// §3.14.7 rule 4: ten entries, a `0.0` default, and the tenth unreachable under
    /// rule 1.
    #[test]
    fn even_split_percentages_come_from_a_table() {
        assert_eq!(even_split_pctg(1), 1.0);
        assert_eq!(even_split_pctg(9), 0.311_111_1);
        assert_eq!(even_split_pctg(10), 0.28);
        assert_eq!(even_split_pctg(0), 0.0);
        assert_eq!(even_split_pctg(11), 0.0);
        assert!(EVEN_SPLIT_PCTG.len() > MAX_FELLOWS);
    }

    /// §3.13.5's six refusals, and the silent seventh.
    #[test]
    fn the_six_local_refusals() {
        let m = seeded();
        assert_eq!(m.recruit(ME, true), Err(FellowshipRefused::CantRecruitSelf));
        assert_eq!(
            m.recruit(THIRD, false),
            Err(FellowshipRefused::CantRecruitSelf)
        );
        assert_eq!(
            m.recruit(OTHER, true),
            Err(FellowshipRefused::PlayerAlreadyInFellowship)
        );
        assert!(m.recruit(THIRD, true).is_ok());
        assert_eq!(m.dismiss(ME), Err(FellowshipRefused::CantDismissSelf));
        assert_eq!(
            m.dismiss(THIRD),
            Err(FellowshipRefused::DismisseeNotInFellowship)
        );
        assert!(m.dismiss(OTHER).is_ok());
        assert_eq!(
            m.assign_new_leader(ME),
            Err(FellowshipRefused::SelfAlreadyLeader)
        );
        assert_eq!(
            m.assign_new_leader(THIRD),
            Err(FellowshipRefused::NotInTheFellowship)
        );
        assert!(m.assign_new_leader(OTHER).is_ok());

        // The seventh: with no fellowship, every panel sender returns silently.
        let empty = FellowshipModel::new(ME);
        assert_eq!(
            empty.recruit(OTHER, true),
            Err(FellowshipRefused::NoFellowship)
        );
        assert_eq!(empty.dismiss(OTHER), Err(FellowshipRefused::NoFellowship));
        assert_eq!(empty.quit().unwrap_err(), FellowshipRefused::NoFellowship);
        assert_eq!(
            empty.change_openness().unwrap_err(),
            FellowshipRefused::NoFellowship
        );
        assert!(FellowshipRefused::NoFellowship.string_id().is_none());
        assert!(FellowshipRefused::NotInTheFellowship.literal().is_some());
    }

    /// §3.13.4's compound Quit: **two** messages when the leader walks out of a
    /// fellowship that has someone else in it, one otherwise.
    #[test]
    fn the_leaders_quit_hands_off_first() {
        let m = seeded();
        let msgs = m.quit().unwrap();
        assert_eq!(msgs.len(), 2);
        assert_eq!(
            msgs[0],
            ActionPayload::Fellowship(FellowshipAction::AssignNewLeader { new_leader: OTHER })
        );
        assert_eq!(
            msgs[1],
            ActionPayload::Fellowship(FellowshipAction::Quit { disband: 0 })
        );

        // A non-leader sends one message.
        let mut solo = FellowshipModel::new(OTHER);
        solo.apply(&FellowEvent::FullUpdate {
            fellowship: roster_of(&[(ME, 1), (OTHER, 1)], ME),
            locks: None,
        });
        assert_eq!(solo.quit().unwrap().len(), 1);

        // So does a leader who is alone.
        let mut alone = FellowshipModel::new(ME);
        alone.apply(&FellowEvent::FullUpdate {
            fellowship: roster_of(&[(ME, 1)], ME),
            locks: None,
        });
        assert_eq!(alone.quit().unwrap().len(), 1);
    }

    /// §3.13.3: Quit and Disband are the **same sender** with different constants.
    #[test]
    fn quit_and_disband_are_one_sender_with_two_flags() {
        let m = seeded();
        let q = m.quit().unwrap().pop().unwrap();
        assert_eq!(
            q,
            ActionPayload::Fellowship(FellowshipAction::Quit { disband: 0 })
        );
        assert_eq!(
            m.disband().unwrap(),
            ActionPayload::Fellowship(FellowshipAction::Quit { disband: 1 })
        );
    }

    /// §3.13.3: the openness word is the **new** value, and sending it does not change
    /// the model — the server's next word does.
    #[test]
    fn openness_sends_the_new_value_and_does_not_mutate() {
        let mut m = seeded();
        assert_eq!(m.fellowship().unwrap().open_fellow, 0);
        assert_eq!(
            m.change_openness().unwrap(),
            ActionPayload::Fellowship(FellowshipAction::ChangeOpenness { open: 1 })
        );
        assert_eq!(
            m.fellowship().unwrap().open_fellow,
            0,
            "sending must not mutate the graph"
        );
        // Only a server message moves it.
        let mut f = roster_of(&[(ME, 1)], ME);
        f.open_fellow = 1;
        m.apply(&FellowEvent::FullUpdate {
            fellowship: f,
            locks: None,
        });
        assert_eq!(m.fellowship().unwrap().open_fellow, 1);
        assert_eq!(
            m.change_openness().unwrap(),
            ActionPayload::Fellowship(FellowshipAction::ChangeOpenness { open: 0 })
        );
    }

    /// §3.14.6's vocabulary, including the value defined by an absence.
    #[test]
    fn the_update_scope_names() {
        assert_eq!(fellow_update_scope(0), Some("Undef"));
        assert_eq!(fellow_update_scope(3), Some("Vitals"));
        assert_eq!(fellow_update_scope(4), None);
    }
}

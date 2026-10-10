//! The monarchy tree as **state** — `specs/net/messages-inbound.md` §3.15.7 over
//! [`ac_proto::allegianceevents`]'s bytes, plus `messages-outbound.md` §3.14.4 /
//! §3.14.6 / §3.14.7's send-side laws over [`ac_proto::allegiance`]'s.
//!
//! ## The node list is not a list
//!
//! What arrives is a flat run of records, and a client that stores it as one has not
//! decoded the message. Each record is fed into `AllegianceHierarchy::Add`, whose five
//! rules **are** the format:
//!
//! 1. a record whose `_id` is 0 is refused;
//! 2. the **first** record becomes the monarch and carries **no patron word** — the id
//!    prefixes number `node_count - 1`, which is the single most likely way to
//!    mis-parse this message;
//! 3. every later record's patron must **already be in the tree**, so the wire is
//!    guaranteed parent-before-child — a **pre-order depth-first traversal**. If a
//!    patron is missing, `Add` fails, `UnPack` returns 0 and **the whole profile is
//!    discarded**;
//! 4. a duplicate `_id` is refused, and so is a record naming itself as its own patron;
//! 5. insertion is at the **head** of the patron's vassal list.
//!
//! Rule 5 has a consequence worth stating plainly: **the client's own `Pack` is not the
//! inverse of its own `UnPack`** — re-packing a hierarchy it just unpacked emits every
//! sibling list reversed. That is why [`ac_proto::allegianceevents::AllegianceHierarchy`]
//! keeps the node list *ordered* and byte-exactness is checked there, while the tree is
//! built here as a separate structure. A verifier that round-tripped through the tree
//! would never be byte-exact.
//!
//! ## Two decode-time mutations, which is why the wire bitfield is not the state
//!
//! Retail *changes* two bits while decoding, so a client that stores `_bitfield`
//! verbatim disagrees with retail's own in-memory state:
//!
//! - a record with **no packed level** gets `MayPassupExperience` **set**;
//! - the **monarch's** `MayPassupExperience` is **cleared** after the loop, whatever it
//!   arrived as (confirmed false in all 129,521 non-empty captured profiles).
//!
//! Both live here, on [`TreeNode::may_passup_experience`], and neither touches the wire
//! record — which is what lets the codec round-trip and the model still match retail.
//!
//! ## The tree is replaced wholesale or not at all
//!
//! **There is no incremental edit anywhere in this band** — nothing like
//! `CM_Fellowship`'s six roster-editing messages. Only `0x0020` mutates:
//! `0x027C AllegianceInfoResponse` is **display-only** (the handler prints and throws
//! the profile away), `0x027A AllegianceLoginNotification` renders from the *stored*
//! tree and does **not** refresh that character's `LoggedIn` bit, and `0x0003`'s word is
//! discarded. So "break exactly that bond" is not an operation this protocol has: a
//! break is followed by a fresh `0x0020` whose slice no longer carries the edge, and the
//! model replaces. [`AllegianceModel::apply`] enforces that distinction rather than
//! offering a convenient edit the wire cannot produce.
//!
//! ## And the outbound half is not constructible without this state
//!
//! `0x001E BreakAllegiance` carries your *patron's* id from the Break button and a
//! *vassal's* from the Kick button, and the client knows neither from the button — it
//! reads them out of the tree the last `0x0020` built. A client that has not received
//! one cannot break its own allegiance.
//!
//! Verified by `cargo xtask parity social-event`; the send half by `social-action`.

use ac_proto::allegiance::AllegianceAction;
use ac_proto::allegianceevents::{
    index, AllegianceData, AllegianceEvent, AllegianceHierarchy, AllegianceProfile,
};
use ac_proto::outbound::ActionPayload;
use ac_proto::wire::PString;
use ac_types::ObjectId;

/// `AllegianceSystem::AbsoluteMaxVassals` — and the corpus agrees exactly: over 373,668
/// patron/vassal edges the largest fan-out under one patron is **12**.
pub const ABSOLUTE_MAX_VASSALS: usize = 12;
/// `AllegianceSystem::MaxEffectiveLoyalty`. Largest observed: 419.
pub const MAX_EFFECTIVE_LOYALTY: u32 = 582;
/// `AllegianceSystem::MaxEffectiveLeadership`. Largest observed: 531.
pub const MAX_EFFECTIVE_LEADERSHIP: u32 = 582;
/// `AllegianceSystem::MaxBankToPatronAllegianceXPMod`.
pub const MAX_BANK_TO_PATRON_XP_MOD: f32 = 0.95;

/// The profile is a **slice** — monarch, patron, you, your vassals — so its depth is at
/// most 3 and its size at most `3 + AbsoluteMaxVassals`. Measured exactly that over
/// 706,980 records. `_total_members` meanwhile reaches 37,169: **a client that sizes its
/// parse from the totals reads off the end**.
pub const MAX_PROFILE_NODES: usize = 3 + ABSOLUTE_MAX_VASSALS;
/// The same bound's depth half.
pub const MAX_PROFILE_DEPTH: usize = 3;

/// 11.6096's `Add` refuses once `m_total` passes **40,000**, capping a hierarchy the
/// 2013 build leaves uncapped. This client targets 11.6096, so the cap applies — and it
/// is three orders of magnitude above anything a profile can carry.
pub const MAX_NODES: usize = 40_000;

/// `eAllegianceOfficerLevel` (`messages-outbound.md` §3.14.7). `DoAllegianceOfficer`
/// parses the level with `strtol` and **refuses anything outside 1..3 locally**, so a
/// compliant client never puts `0` or `4` on the wire.
pub mod officer_level {
    pub const SPEAKER: u32 = 1;
    pub const SENESCHAL: u32 = 2;
    pub const CASTELLAN: u32 = 3;
    /// The value half of the officer table the server sends back inside the profile.
    pub const RANGE: std::ops::RangeInclusive<u32> = SPEAKER..=CASTELLAN;
}

/// The name of an officer level, or `None` outside 1…3.
///
/// **`NumberOfOfficerTitles` also spells 3**, which is why a name table generated from
/// the PDB enum alone renders `Castellan` wrong (`types/enums.md` §9.5).
pub fn officer_level_name(v: u32) -> Option<&'static str> {
    match v {
        officer_level::SPEAKER => Some("Speaker"),
        officer_level::SENESCHAL => Some("Seneschal"),
        officer_level::CASTELLAN => Some("Castellan"),
        _ => None,
    }
}

/// `eAllegianceLockAction` — `0x003F`'s word (§3.14.6). Read as the literal arguments
/// the command handler pushes, not from a name table. **Zero wire witnesses.**
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LockAction {
    /// `off`
    OffLock = 1,
    /// `on`
    OnLock = 2,
    /// `toggle`
    ToggleLock = 3,
    /// `check`, **and the bare `@allegiance lock`**
    CheckLock = 4,
    /// `bypass`
    CheckApproved = 5,
    /// `bypass clear`. **`NumberOfActions` also spells 6.**
    ClearApproved = 6,
}

impl LockAction {
    /// `Undef 0` is in the enum and is **never sent**, which is why it is not a variant.
    pub const UNDEF: u32 = 0;

    pub fn value(self) -> u32 {
        self as u32
    }

    /// What the player types. `bypass <name>` is **not** on this opcode at all — it is
    /// `0x0040 SetAllegianceApprovedVassal` with the name.
    pub fn typed_as(self) -> &'static str {
        match self {
            LockAction::OffLock => "off",
            LockAction::OnLock => "on",
            LockAction::ToggleLock => "toggle",
            LockAction::CheckLock => "check",
            LockAction::CheckApproved => "bypass",
            LockAction::ClearApproved => "bypass clear",
        }
    }
}

/// `eAllegianceHouseAction` — `0x0042`'s word (§3.14.6). **Zero wire witnesses.**
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HouseAction {
    /// the bare `@allegiance house`
    CheckStatus = 1,
    /// `guest open`
    GuestOpen = 2,
    /// `guest close`
    GuestClose = 3,
    /// `storage open`
    StorageOpen = 4,
    /// `storage close`. **The PDB spells 5 twice** — `NumberOfActions` collides with it,
    /// so a name table generated from the enum renders this value wrong.
    StorageClose = 5,
}

impl HouseAction {
    /// `Undef 0`, never sent.
    pub const UNDEF: u32 = 0;

    pub fn value(self) -> u32 {
        self as u32
    }

    pub fn typed_as(self) -> &'static str {
        match self {
            HouseAction::CheckStatus => "",
            HouseAction::GuestOpen => "guest open",
            HouseAction::GuestClose => "guest close",
            HouseAction::StorageOpen => "storage open",
            HouseAction::StorageClose => "storage close",
        }
    }
}

/// The name of an [`index`] bit, for a census or a log line.
pub fn allegiance_index_name(bit: u32) -> Option<&'static str> {
    match bit {
        index::LOGGED_IN => Some("LoggedIn"),
        index::UPDATE => Some("Update"),
        index::HAS_ALLEGIANCE_AGE => Some("HasAllegianceAge"),
        index::HAS_PACKED_LEVEL => Some("HasPackedLevel"),
        index::MAY_PASSUP_EXPERIENCE => Some("MayPassupExperience"),
        _ => None,
    }
}

/// One node of the built tree.
///
/// `data` is the record exactly as it arrived. `may_passup_experience` is the
/// **effective** flag after §3.15.6's two decode-time mutations, which is what retail
/// holds in memory and what a UI should read.
#[derive(Debug, Clone, PartialEq)]
pub struct TreeNode {
    pub data: AllegianceData,
    /// The wire bit, **plus** "no packed level" and **minus** "is the monarch".
    pub may_passup_experience: bool,
    patron: Option<usize>,
    /// First child — `_vassal`.
    vassal: Option<usize>,
    /// Next sibling — `_peer`.
    peer: Option<usize>,
}

impl TreeNode {
    pub fn id(&self) -> ObjectId {
        ObjectId(self.data.id)
    }
    /// `AllegianceData::IsLoggedIn` — the bit the info listing renders as `*`.
    pub fn is_logged_in(&self) -> bool {
        self.data.has(index::LOGGED_IN)
    }
    pub fn rank(&self) -> u16 {
        self.data.rank
    }
}

/// Why `AllegianceHierarchy::Add` refused a record. Any one of these discards the
/// **whole** profile — `UnPack` returns 0 and the client keeps the tree it had.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AddError {
    /// Rule 1.
    ZeroId,
    /// Rule 4.
    DuplicateId(u32),
    /// Rule 4's other half.
    SelfPatron(u32),
    /// Rule 3 — the record's patron is not yet in the tree, so the wire was not
    /// parent-before-child.
    PatronNotFound { node: u32, patron: u32 },
    /// A non-first record with no patron word, or a first record with one. The wire
    /// cannot produce either; it is a caller error.
    PatronWordMisplaced(u32),
    /// 11.6096's 40,000-node cap.
    TooManyNodes,
}

/// The monarchy tree, built by `AllegianceHierarchy::Add`'s five rules.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct AllegianceTree {
    nodes: Vec<TreeNode>,
}

impl AllegianceTree {
    /// Replay one hierarchy's node list through the five rules.
    ///
    /// Returns `Err` for a profile the client would discard whole — which is a claim
    /// about the wire, not a convenience: over 131,980 captured profiles and 706,980
    /// records, **every one builds**.
    pub fn build(h: &AllegianceHierarchy) -> Result<AllegianceTree, AddError> {
        let mut t = AllegianceTree::default();
        for (i, (patron, data)) in h.nodes.iter().enumerate() {
            let first = i == 0;
            if first != patron.is_none() {
                return Err(AddError::PatronWordMisplaced(data.id));
            }
            t.add(*patron, data.clone())?;
        }
        // §3.15.6's second decode-time mutation: `UnPack` clears
        // `MayPassupExperience` on the monarch's own record after the loop, whatever
        // the wire said.
        if let Some(m) = t.nodes.first_mut() {
            m.may_passup_experience = false;
        }
        Ok(t)
    }

    /// `AllegianceHierarchy::Add`. `patron` is `None` only for the monarch.
    pub fn add(&mut self, patron: Option<u32>, data: AllegianceData) -> Result<(), AddError> {
        if data.id == 0 {
            return Err(AddError::ZeroId);
        }
        if self.nodes.len() >= MAX_NODES {
            return Err(AddError::TooManyNodes);
        }
        if self.position(data.id).is_some() {
            return Err(AddError::DuplicateId(data.id));
        }
        let parent = match patron {
            None => None,
            Some(p) => {
                if p == data.id {
                    return Err(AddError::SelfPatron(data.id));
                }
                // `Add` searches for the patron from the monarch down. A miss fails the
                // whole profile.
                Some(self.position(p).ok_or(AddError::PatronNotFound {
                    node: data.id,
                    patron: p,
                })?)
            }
        };
        // §3.15.6's first decode-time mutation: a record that carried no level is given
        // `MayPassupExperience`.
        let may_passup = data.has(index::MAY_PASSUP_EXPERIENCE) || data.level.is_none();
        let me = self.nodes.len();
        self.nodes.push(TreeNode {
            data,
            may_passup_experience: may_passup,
            patron: parent,
            vassal: None,
            peer: None,
        });
        if let Some(p) = parent {
            // Rule 5: HEAD insertion — `new->_peer = patron->_vassal; patron->_vassal = new`.
            self.nodes[me].peer = self.nodes[p].vassal;
            self.nodes[p].vassal = Some(me);
        }
        Ok(())
    }

    fn position(&self, id: u32) -> Option<usize> {
        self.nodes.iter().position(|n| n.data.id == id)
    }

    pub fn len(&self) -> usize {
        self.nodes.len()
    }

    pub fn is_empty(&self) -> bool {
        self.nodes.is_empty()
    }

    /// Every node, in the order the wire delivered them.
    pub fn nodes(&self) -> &[TreeNode] {
        &self.nodes
    }

    /// `GetMonarchID` — the root's `_id`.
    pub fn monarch_id(&self) -> Option<ObjectId> {
        self.nodes.first().map(TreeNode::id)
    }

    /// `GetData(id)` — the record, or `None` when the id is not in this **slice**. A
    /// miss does not mean the character is not in the allegiance; the profile is a
    /// slice, not the allegiance.
    pub fn data(&self, id: ObjectId) -> Option<&TreeNode> {
        self.position(id.raw()).map(|i| &self.nodes[i])
    }

    /// `GetPatron(id)` — one hop up.
    pub fn patron(&self, id: ObjectId) -> Option<ObjectId> {
        let n = self.position(id.raw())?;
        self.nodes[n].patron.map(|p| self.nodes[p].id())
    }

    /// `GetFirstVassal(id)` — the first child.
    pub fn first_vassal(&self, id: ObjectId) -> Option<ObjectId> {
        let n = self.position(id.raw())?;
        self.nodes[n].vassal.map(|v| self.nodes[v].id())
    }

    /// `GetNextVassal(id)` — **the next SIBLING of `id`**, not the parent's next child
    /// by index. Taking the id of the previous sibling is how the info listing iterates
    /// a vassal list, and passing a parent id here is the mistake the name invites.
    pub fn next_vassal(&self, id: ObjectId) -> Option<ObjectId> {
        let n = self.position(id.raw())?;
        self.nodes[n].peer.map(|p| self.nodes[p].id())
    }

    /// Every vassal of `id`, walking `_vassal` then `_peer` — which is the **reverse**
    /// of the order the wire delivered them (rule 5 inserts at the head).
    pub fn vassals(&self, id: ObjectId) -> Vec<ObjectId> {
        let mut out = Vec::new();
        let mut cur = self.first_vassal(id);
        while let Some(v) = cur {
            out.push(v);
            cur = self.next_vassal(v);
        }
        out
    }

    /// The deepest patron chain, 0 for a lone monarch. The profile bounds it at
    /// [`MAX_PROFILE_DEPTH`].
    pub fn depth(&self) -> usize {
        self.nodes
            .iter()
            .map(|n| {
                let mut d = 0;
                let mut cur = n.patron;
                while let Some(p) = cur {
                    d += 1;
                    cur = self.nodes[p].patron;
                }
                d
            })
            .max()
            .unwrap_or(0)
    }

    /// The largest number of vassals under any one patron. The corpus tops out at
    /// exactly [`ABSOLUTE_MAX_VASSALS`].
    pub fn max_fan_out(&self) -> usize {
        self.nodes
            .iter()
            .map(|n| self.vassals(n.id()).len())
            .max()
            .unwrap_or(0)
    }
}

/// What one applied event did to the stored tree.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Applied {
    /// `0x0003` — the word is discarded; the panel refreshes if it is visible.
    Nothing,
    /// `0x0020` — the tree was replaced wholesale. `was_new` if there was none before.
    Replaced { was_new: bool },
    /// `0x0020` whose node list broke one of the five rules: `UnPack` returns 0 and the
    /// **whole profile is discarded**, leaving the stored tree exactly as it was.
    Discarded(AddError),
    /// `0x027C` — parsed, printed, thrown away. **The stored tree is untouched.**
    DisplayOnly,
    /// `0x027A` — rendered from the stored tree. It does **not** refresh the named
    /// character's `LoggedIn` bit, and it renders nothing at all for a character the
    /// last `0x0020` did not carry, which is what `known` reports.
    LoginNotice { known: bool, logged_in: bool },
}

/// `ClientAllegianceSystem::m_allegianceProfile`, and the rank word that rides with it.
#[derive(Debug, Clone, Default)]
pub struct AllegianceModel {
    player_id: ObjectId,
    tree: Option<AllegianceTree>,
    /// `0x0020`'s leading word — **your own rank**. The panel ignores it and re-reads
    /// the rank from your own node instead; the two agree in 55,380 of 55,384 measured
    /// profiles and the four disagreements are real and unexplained, which is why both
    /// are kept and neither is derived from the other.
    rank: u32,
    /// The two allegiance-wide totals from the last accepted profile. **Not** the size
    /// of the tree.
    totals: (u32, u32),
    /// `AllegianceHierarchy::allegiance_name` from the last accepted profile (version ≥ 8,
    /// §3.15.4) — the panel's title; empty in 43,268 captured profiles.
    allegiance_name: String,
}

impl AllegianceModel {
    pub fn new(player_id: ObjectId) -> AllegianceModel {
        AllegianceModel {
            player_id,
            ..Default::default()
        }
    }

    pub fn player_id(&self) -> ObjectId {
        self.player_id
    }

    pub fn tree(&self) -> Option<&AllegianceTree> {
        self.tree.as_ref()
    }

    /// `0x0020`'s rank word, as sent.
    pub fn rank_word(&self) -> u32 {
        self.rank
    }

    /// The rank on your own node, which is what the panel actually renders. `None`
    /// when the slice does not carry you.
    pub fn own_node_rank(&self) -> Option<u16> {
        self.tree.as_ref()?.data(self.player_id).map(TreeNode::rank)
    }

    /// `(_total_members, _total_vassals)` — allegiance-wide, and unrelated to
    /// [`AllegianceTree::len`].
    pub fn totals(&self) -> (u32, u32) {
        self.totals
    }

    /// The allegiance's set name (`AllegianceHierarchy::allegiance_name`), or empty
    /// when the profile carried none / no profile has arrived.
    pub fn allegiance_name(&self) -> &str {
        &self.allegiance_name
    }

    /// Apply one server event. Only `0x0020` can change the tree.
    pub fn apply(&mut self, event: &AllegianceEvent) -> Applied {
        match event {
            AllegianceEvent::UpdateAborted { .. } => Applied::Nothing,
            AllegianceEvent::InfoResponse { .. } => Applied::DisplayOnly,
            AllegianceEvent::LoginNotification {
                character,
                logged_in,
            } => {
                let known = self
                    .tree
                    .as_ref()
                    .is_some_and(|t| t.data(ObjectId(*character)).is_some());
                Applied::LoginNotice {
                    known,
                    logged_in: *logged_in != 0,
                }
            }
            AllegianceEvent::Update { rank, profile } => {
                match AllegianceTree::build(&profile.hierarchy) {
                    Ok(t) => {
                        let was_new = self.tree.is_none();
                        // `AllegianceProfile::operator=` — a whole-object replace. There is
                        // no incremental edit anywhere in this band.
                        self.tree = Some(t);
                        self.rank = *rank;
                        self.totals = (profile.total_members, profile.total_vassals);
                        self.allegiance_name = profile.hierarchy.allegiance_name.text().to_string();
                        Applied::Replaced { was_new }
                    }
                    Err(e) => Applied::Discarded(e),
                }
            }
        }
    }

    /// The tree a `0x027C` carries, for the caller to print. Deliberately **not**
    /// stored: the handler walks it for the named character's patron and vassals,
    /// prints them with a leading *"Note: An asterisk (\*) indicates that the character
    /// is currently online."* and throws it away.
    pub fn info_tree(profile: &AllegianceProfile) -> Result<AllegianceTree, AddError> {
        AllegianceTree::build(&profile.hierarchy)
    }

    // --- §3.14.4's button laws, all of them reads of the stored tree ------------------

    /// **Break is enabled iff `GetPatron(me)` returns non-zero** — iff the stored tree
    /// says you have a patron.
    pub fn may_break(&self) -> bool {
        self.break_target().is_some()
    }

    /// The id the Break button sends: **your own patron's**, out of the tree. `None`
    /// means the message is not constructible, which is §3.14.4's whole point.
    pub fn break_target(&self) -> Option<ObjectId> {
        self.tree.as_ref()?.patron(self.player_id)
    }

    /// The Break button.
    pub fn break_allegiance(&self) -> Option<ActionPayload> {
        Some(ActionPayload::Allegiance(
            AllegianceAction::BreakAllegiance {
                target: self.break_target()?,
            },
        ))
    }

    /// The Kick button — **the same opcode**, carrying a vassal's id instead. Refused
    /// for anyone who is not one of your own vassals, which is what the panel's
    /// selection guarantees.
    pub fn kick_vassal(&self, vassal: ObjectId) -> Option<ActionPayload> {
        let t = self.tree.as_ref()?;
        (t.patron(vassal) == Some(self.player_id)).then_some(ActionPayload::Allegiance(
            AllegianceAction::BreakAllegiance { target: vassal },
        ))
    }

    /// **Swear is enabled iff** you have no patron in the stored tree, the selection is
    /// not you, it is a player, and it is **not already in your tree** — the client
    /// refuses locally to swear to someone already in its own allegiance.
    ///
    /// `selection_is_player` is the caller's: this crate has no object store.
    pub fn may_swear(&self, selection: ObjectId, selection_is_player: bool) -> bool {
        if !selection_is_player || selection == self.player_id {
            return false;
        }
        match self.tree.as_ref() {
            // With no tree at all you have no patron and the selection is in no tree.
            None => true,
            Some(t) => t.patron(self.player_id).is_none() && t.data(selection).is_none(),
        }
    }

    /// The swear dialog's OK. The *answer* to being sworn to is a `CM_Character`
    /// ConfirmationRequest **type 1** on the other player's client — so `10.3` alone can
    /// initiate a swear and cannot accept one.
    pub fn swear_allegiance(
        &self,
        patron: ObjectId,
        patron_is_player: bool,
    ) -> Option<ActionPayload> {
        self.may_swear(patron, patron_is_player)
            .then_some(ActionPayload::Allegiance(
                AllegianceAction::SwearAllegiance { patron },
            ))
    }

    /// `gmAllegianceUI::OnVisibilityChanged` — the subscribe / unsubscribe toggle, and
    /// **not** a poll: the server answers a subscribe with `0x0020` and then pushes one
    /// whenever the tree changes.
    pub fn update_request(panel_open: bool) -> ActionPayload {
        ActionPayload::Allegiance(AllegianceAction::UpdateRequest {
            panel_open: u32::from(panel_open),
        })
    }
}

/// `DoAllegianceOfficer`'s local clamp (§3.14.7): the level is parsed with `strtol` and
/// anything outside 1…3 prints *"Please specify a valid officer level as a number
/// between 1 and 3"* **without sending**.
///
/// `add` is an accepted alias for `set`; both reach this sender.
pub fn set_allegiance_officer(character: &str, level: u32) -> Result<ActionPayload, &'static str> {
    if !officer_level::RANGE.contains(&level) {
        return Err("Please specify a valid officer level as a number between 1 and 3");
    }
    Ok(ActionPayload::Allegiance(
        AllegianceAction::SetAllegianceOfficer {
            character: PString::new(character),
            level,
        },
    ))
}

/// The sibling sender, which writes its two fields in the **opposite** order — and the
/// same clamp applies to its level.
pub fn set_allegiance_officer_title(
    level: u32,
    title: &str,
) -> Result<ActionPayload, &'static str> {
    if !officer_level::RANGE.contains(&level) {
        return Err("Please specify a valid officer level as a number between 1 and 3");
    }
    Ok(ActionPayload::Allegiance(
        AllegianceAction::SetAllegianceOfficerTitle {
            level,
            title: PString::new(title),
        },
    ))
}

/// `@allegiance lock …`.
pub fn lock_action(action: LockAction) -> ActionPayload {
    ActionPayload::Allegiance(AllegianceAction::DoAllegianceLockAction {
        action: action.value(),
    })
}

/// `@allegiance house …`.
pub fn house_action(action: HouseAction) -> ActionPayload {
    ActionPayload::Allegiance(AllegianceAction::DoAllegianceHouseAction {
        action: action.value(),
    })
}

/// `AllegianceSystem::GetTitle(rank, heritage, gender)` — the whole ladder of
/// `specs/types/enums.md` §9.6: eleven heritage indices × ten ranks × two genders,
/// reproduced string-for-string (apostrophes and the Undead `Annointed` included).
/// Index 10 (Penumbraen) shares Shadowbound's titles; `gender` 1 is male, 2 female
/// (the only two values on the wire, §9.5). `None` outside the table.
pub fn title(rank: u16, heritage: u8, gender: u8) -> Option<&'static str> {
    const M: [[&str; 10]; 10] = [
        // Aluvian
        [
            "Yeoman",
            "Baronet",
            "Baron",
            "Reeve",
            "Thane",
            "Ealdor",
            "Duke",
            "Aetheling",
            "King",
            "High King",
        ],
        // Gharundim
        [
            "Sayyid", "Shayk", "Maulan", "Mu'allim", "Naquib", "Qadi", "Mushir", "Amir", "Malik",
            "Sultan",
        ],
        // Sho
        [
            "Jinin",
            "Jo-chueh",
            "Nan-chueh",
            "Shi-chueh",
            "Ta-chueh",
            "Kun-chueh",
            "Kou",
            "Taikou",
            "Ou",
            "Koutei",
        ],
        // Viamontian
        [
            "Squire",
            "Banner",
            "Baron",
            "Viscount",
            "Count",
            "Marquis",
            "Duke",
            "Grand Duke",
            "King",
            "High King",
        ],
        // Shadowbound (and Penumbraen, index 10)
        [
            "Tenebrous",
            "Shade",
            "Squire",
            "Knight",
            "Void Knight",
            "Void Lord",
            "Duke",
            "Archduke",
            "Highborn",
            "King",
        ],
        // Gearknight
        [
            "Tribunus",
            "Praefectus",
            "Optio",
            "Centurion",
            "Principes",
            "Legatus",
            "Consul",
            "Dux",
            "Secondus",
            "Primus",
        ],
        // Tumerok
        [
            "Xutua", "Tuona", "Ona", "Nuona", "Turea", "Rea", "Nurea", "Kauh", "Sutah", "Tah",
        ],
        // Lugian
        [
            "Laigus", "Raigus", "Amploth", "Arintoth", "Obeloth", "Lithos", "Kantos", "Gigas",
            "Extas", "Tiatus",
        ],
        // Empyrean
        [
            "Ensign",
            "Corporal",
            "Lieutenant",
            "Commander",
            "Captain",
            "Commodore",
            "Admiral",
            "Warlord",
            "Ipharsin",
            "Aulin",
        ],
        // Undead
        [
            "Neophyte",
            "Acolyte",
            "Adept",
            "Esquire",
            "Squire",
            "Knight",
            "Count",
            "Viscount",
            "Highness",
            "Annointed",
        ],
    ];
    const F: [[&str; 10]; 10] = [
        [
            "Yeoman",
            "Baronet",
            "Baroness",
            "Reeve",
            "Thane",
            "Ealdor",
            "Duchess",
            "Aetheling",
            "Queen",
            "High Queen",
        ],
        [
            "Sayyida",
            "Shayka",
            "Maulana",
            "Mu'allima",
            "Naquiba",
            "Qadiya",
            "Mushira",
            "Amira",
            "Malika",
            "Sultana",
        ],
        [
            "Jinin",
            "Jo-chueh",
            "Nan-chueh",
            "Shi-chueh",
            "Ta-chueh",
            "Kun-chueh",
            "Kou",
            "Taikou",
            "Jo-ou",
            "Koutei",
        ],
        [
            "Dame",
            "Banner",
            "Baroness",
            "Viscountess",
            "Countess",
            "Marquise",
            "Duchess",
            "Grand Duchess",
            "Queen",
            "High Queen",
        ],
        [
            "Tenebrous",
            "Shade",
            "Squire",
            "Knight",
            "Void Knight",
            "Void Lady",
            "Duchess",
            "Archduchess",
            "Highborn",
            "Queen",
        ],
        [
            "Tribunus",
            "Praefectus",
            "Optio",
            "Centurion",
            "Principes",
            "Legatus",
            "Consul",
            "Dux",
            "Secondus",
            "Primus",
        ],
        [
            "Xutua", "Tuona", "Ona", "Nuona", "Turea", "Rea", "Nurea", "Kauh", "Sutah", "Tah",
        ],
        [
            "Laigus", "Raigus", "Amploth", "Arintoth", "Obeloth", "Lithos", "Kantos", "Gigas",
            "Extas", "Tiatus",
        ],
        [
            "Ensign",
            "Corporal",
            "Lieutenant",
            "Commander",
            "Captain",
            "Commodore",
            "Admiral",
            "Warlord",
            "Ipharsia",
            "Aulia",
        ],
        [
            "Neophyte",
            "Acolyte",
            "Adept",
            "Esquire",
            "Squire",
            "Knight",
            "Countess",
            "Viscountess",
            "Highness",
            "Annointed",
        ],
    ];
    if !(1..=10).contains(&rank) {
        return None;
    }
    // §9.6's index space: 1..=9 as listed, 10 = Shadowbound's ladder, 11 = Undead.
    let column = match heritage {
        1..=9 => usize::from(heritage) - 1,
        10 => 4,
        11 => 9,
        _ => return None,
    };
    let row = usize::from(rank) - 1;
    match gender {
        1 => Some(M[column][row]),
        2 => Some(F[column][row]),
        _ => None,
    }
}

/// `AllegianceData::GetFullName` — how the panel renders a node: `"<title> <name>"`,
/// or the bare name when the record's fields fall outside §9.6's ladder.
pub fn full_name(data: &AllegianceData) -> String {
    let name = data.name.text();
    match title(data.rank, data.hg, data.gender) {
        Some(t) => format!("{t} {name}"),
        None => name.to_string(),
    }
}

/// `ClientAllegianceSystem::Handle_Allegiance__AllegianceInfoResponseEvent`
/// (`net/messages-inbound.md` §3.15.2.1, A·R527, item HSLIST1) — the `@allegiance info`
/// listing: chat lines only, each ONE funnel call at chat type 0, window 0, read off the
/// message's OWN profile and never the stored tree. Nothing at all when `character` is
/// not in it (`GetData` fails); else, in order: the asterisk note; `Allegiance
/// information for %hs%s:\n`; `   Patron: %hs%s\n` when `GetPatron` ≠ 0; `   Vassals: \n`
/// when `GetFirstVassal` ≠ 0, then `      %hs%s\n` per vassal in `GetFirstVassal` /
/// `GetNextVassal(previous sibling)` order. `%hs` is [`full_name`]; `%s` is `" *"` when
/// `IsLoggedIn`, else empty. One hop up, one level down; the profile is then dropped.
pub fn info_response_lines(
    character: ObjectId,
    profile: &ac_proto::allegianceevents::AllegianceProfile,
) -> Vec<String> {
    // [DERIVED — the § does not say what a profile the five `Add` rules refuse prints;
    // the refused local profile has no node for the character, so ours prints nothing.
    // Unreached: every one of 131,980 captured profiles builds.]
    let Ok(tree) = AllegianceTree::build(&profile.hierarchy) else {
        return Vec::new();
    };
    let Some(node) = tree.data(character) else {
        return Vec::new();
    };
    let shown = |n: &TreeNode| {
        let mark = if n.is_logged_in() { " *" } else { "" };
        format!("{}{mark}", full_name(&n.data))
    };
    let mut out = vec![
        "Note: An asterisk (*) indicates that the character is currently online.\n".to_string(),
        format!("Allegiance information for {}:\n", shown(node)),
    ];
    if let Some(p) = tree.patron(character).and_then(|p| tree.data(p)) {
        out.push(format!("   Patron: {}\n", shown(p)));
    }
    let vassals = tree.vassals(character);
    if !vassals.is_empty() {
        out.push("   Vassals: \n".to_string());
        for v in vassals.iter().filter_map(|v| tree.data(*v)) {
            out.push(format!("      {}\n", shown(v)));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use ac_proto::allegianceevents::{version, TimeOnline};

    #[test]
    fn the_title_ladder_reads_the_spec_table() {
        // enums.md §9.6: cells, the gendered split, the two alias indices.
        assert_eq!(title(1, 1, 1), Some("Yeoman"));
        assert_eq!(title(2, 5, 1), Some("Shade"));
        assert_eq!(title(2, 5, 2), Some("Shade"));
        assert_eq!(title(1, 5, 1), Some("Tenebrous"));
        assert_eq!(title(3, 1, 2), Some("Baroness"));
        assert_eq!(title(9, 3, 2), Some("Jo-ou"));
        assert_eq!(title(10, 11, 1), Some("Annointed"));
        assert_eq!(title(6, 10, 2), Some("Void Lady"));
        assert_eq!(title(4, 2, 1), Some("Mu'allim"));
        assert_eq!(title(0, 1, 1), None);
        assert_eq!(title(11, 1, 1), None);
        assert_eq!(title(1, 12, 1), None);
        assert_eq!(title(1, 1, 0), None);
    }

    const ME: ObjectId = ObjectId(0x5000_0003);
    const MONARCH: ObjectId = ObjectId(0x5000_0001);
    const PATRON: ObjectId = ObjectId(0x5000_0002);
    const VASSAL_A: ObjectId = ObjectId(0x5000_0004);
    const VASSAL_B: ObjectId = ObjectId(0x5000_0005);

    fn rec(id: ObjectId, rank: u16) -> AllegianceData {
        AllegianceData {
            id: id.raw(),
            cp_cached: 0,
            cp_tithed: 0,
            bitfield: index::HAS_ALLEGIANCE_AGE
                | index::HAS_PACKED_LEVEL
                | index::MAY_PASSUP_EXPERIENCE,
            gender: 1,
            hg: 3,
            rank,
            level: Some(100),
            loyalty: 100,
            leadership: 100,
            time_online: TimeOnline::Words {
                time_online: 1,
                allegiance_age: 1,
            },
            name: PString::new("n"),
        }
    }

    /// monarch → patron → me → {A, B}, in the pre-order the wire guarantees.
    fn hierarchy() -> AllegianceHierarchy {
        AllegianceHierarchy {
            header: (version::NEWEST << 16) | 5,
            nodes: vec![
                (None, rec(MONARCH, 10)),
                (Some(MONARCH.raw()), rec(PATRON, 5)),
                (Some(PATRON.raw()), rec(ME, 3)),
                (Some(ME.raw()), rec(VASSAL_A, 1)),
                (Some(ME.raw()), rec(VASSAL_B, 1)),
            ],
            ..Default::default()
        }
    }

    fn profile(h: AllegianceHierarchy) -> AllegianceProfile {
        AllegianceProfile {
            total_members: 37_169,
            total_vassals: 12,
            hierarchy: h,
        }
    }

    fn seeded() -> AllegianceModel {
        let mut m = AllegianceModel::new(ME);
        assert_eq!(
            m.apply(&AllegianceEvent::Update {
                rank: 3,
                profile: profile(hierarchy()),
            }),
            Applied::Replaced { was_new: true }
        );
        m
    }

    /// **A vassal add inserts exactly one node** and leaves every existing bond intact.
    #[test]
    fn add_inserts_exactly_one_node_and_one_bond() {
        let mut t = AllegianceTree::build(&hierarchy()).unwrap();
        let before = t.len();
        let sub = ObjectId(0x5000_0006);
        t.add(Some(VASSAL_A.raw()), rec(sub, 1)).unwrap();
        assert_eq!(t.len(), before + 1);
        assert_eq!(t.patron(sub), Some(VASSAL_A));
        assert_eq!(t.vassals(VASSAL_A), vec![sub]);
        // Nothing else moved.
        assert_eq!(t.monarch_id(), Some(MONARCH));
        assert_eq!(t.patron(ME), Some(PATRON));
        assert_eq!(t.vassals(ME), vec![VASSAL_B, VASSAL_A]);
    }

    /// §3.15.7 rule 5: insertion is at the **head**, so walking `_vassal`/`_peer` gives
    /// the wire order **reversed** — which is exactly why re-packing a tree is not
    /// byte-exact and why the codec keeps the ordered list instead.
    #[test]
    fn vassals_come_back_in_reverse_wire_order() {
        let t = AllegianceTree::build(&hierarchy()).unwrap();
        assert_eq!(t.vassals(ME), vec![VASSAL_B, VASSAL_A]);
        assert_eq!(t.first_vassal(ME), Some(VASSAL_B));
        // `GetNextVassal` takes the previous SIBLING's id, not the parent's.
        assert_eq!(t.next_vassal(VASSAL_B), Some(VASSAL_A));
        assert_eq!(t.next_vassal(VASSAL_A), None);
        assert_eq!(t.next_vassal(ME), None, "a parent id is not a sibling id");
    }

    /// The four rules that refuse, each discarding the whole profile.
    #[test]
    fn the_five_add_rules() {
        let mut h = hierarchy();
        h.nodes[2].1.id = 0;
        assert_eq!(AllegianceTree::build(&h), Err(AddError::ZeroId));

        let mut h = hierarchy();
        h.nodes[2].1.id = MONARCH.raw();
        assert_eq!(
            AllegianceTree::build(&h),
            Err(AddError::DuplicateId(MONARCH.raw()))
        );

        let mut h = hierarchy();
        h.nodes[2].0 = Some(ME.raw());
        assert_eq!(
            AllegianceTree::build(&h),
            Err(AddError::SelfPatron(ME.raw()))
        );

        // Rule 3: a forward reference means the wire was not parent-before-child.
        let mut h = hierarchy();
        h.nodes.swap(1, 2);
        assert!(matches!(
            AllegianceTree::build(&h),
            Err(AddError::PatronNotFound { .. })
        ));

        // Rule 2's other half: the first record must carry no patron word.
        let mut h = hierarchy();
        h.nodes[0].0 = Some(MONARCH.raw());
        assert_eq!(
            AllegianceTree::build(&h),
            Err(AddError::PatronWordMisplaced(MONARCH.raw()))
        );
    }

    /// §3.15.6's two decode-time mutations, both of which make the stored state differ
    /// from the wire bitfield.
    #[test]
    fn the_two_decode_time_mutations() {
        let mut h = hierarchy();
        // The monarch arrives WITH the bit and must be stored without it.
        assert!(h.nodes[0].1.has(index::MAY_PASSUP_EXPERIENCE));
        // A record with no packed level arrives WITHOUT the bit and gains it.
        h.nodes[3].1.bitfield = index::HAS_ALLEGIANCE_AGE;
        h.nodes[3].1.level = None;

        let t = AllegianceTree::build(&h).unwrap();
        assert!(!t.data(MONARCH).unwrap().may_passup_experience);
        assert!(
            t.data(MONARCH)
                .unwrap()
                .data
                .has(index::MAY_PASSUP_EXPERIENCE),
            "the wire record itself must be untouched"
        );
        let a = t.data(VASSAL_A).unwrap();
        assert!(a.may_passup_experience);
        assert!(!a.data.has(index::MAY_PASSUP_EXPERIENCE));
    }

    /// **A full-set rebuild replaces**: a new `0x0020` whose slice drops one bond
    /// leaves exactly that bond gone and the rest of the structure standing. This is
    /// what "breaking a bond" looks like in a band with no incremental edit.
    #[test]
    fn a_break_is_a_wholesale_replace_that_clears_exactly_that_bond() {
        let mut m = seeded();
        assert_eq!(m.tree().unwrap().patron(ME), Some(PATRON));
        assert_eq!(m.tree().unwrap().len(), 5);

        // After the break the server re-sends the slice without the patron edge: you
        // are your own monarch and keep your vassals.
        let after = AllegianceHierarchy {
            header: (version::NEWEST << 16) | 3,
            nodes: vec![
                (None, rec(ME, 1)),
                (Some(ME.raw()), rec(VASSAL_A, 1)),
                (Some(ME.raw()), rec(VASSAL_B, 1)),
            ],
            ..Default::default()
        };
        assert_eq!(
            m.apply(&AllegianceEvent::Update {
                rank: 1,
                profile: profile(after),
            }),
            Applied::Replaced { was_new: false }
        );
        let t = m.tree().unwrap();
        assert_eq!(t.patron(ME), None, "exactly that bond is gone");
        assert_eq!(t.monarch_id(), Some(ME));
        assert_eq!(t.vassals(ME), vec![VASSAL_B, VASSAL_A], "the rest stands");
        assert_eq!(t.data(MONARCH), None);
        assert_eq!(t.data(PATRON), None);
    }

    /// A profile that breaks a rule is **discarded whole** and the stored tree survives
    /// untouched — `UnPack` returns 0 and the client keeps what it had.
    #[test]
    fn a_bad_profile_leaves_the_stored_tree_alone() {
        let mut m = seeded();
        let mut bad = hierarchy();
        bad.nodes.swap(1, 2);
        let out = m.apply(&AllegianceEvent::Update {
            rank: 9,
            profile: profile(bad),
        });
        assert!(matches!(out, Applied::Discarded(_)));
        assert_eq!(m.tree().unwrap().len(), 5);
        assert_eq!(m.rank_word(), 3, "the rank word must not move either");
    }

    /// §3.15.2: the other three messages **do not** touch the tree.
    #[test]
    fn only_0x0020_mutates() {
        let mut m = seeded();
        let before = m.tree().cloned();

        // An info response carries a whole profile and changes nothing.
        let other = AllegianceHierarchy {
            header: (version::NEWEST << 16) | 1,
            nodes: vec![(None, rec(ObjectId(0x5000_0099), 10))],
            ..Default::default()
        };
        assert_eq!(
            m.apply(&AllegianceEvent::InfoResponse {
                character: 0x5000_0099,
                profile: profile(other),
            }),
            Applied::DisplayOnly
        );
        assert_eq!(m.tree().cloned(), before);

        // A login notice renders from the STORED tree and does not refresh the bit.
        let was_logged_in = m.tree().unwrap().data(PATRON).unwrap().is_logged_in();
        assert_eq!(
            m.apply(&AllegianceEvent::LoginNotification {
                character: PATRON.raw(),
                logged_in: 1,
            }),
            Applied::LoginNotice {
                known: true,
                logged_in: true
            }
        );
        assert_eq!(
            m.tree().unwrap().data(PATRON).unwrap().is_logged_in(),
            was_logged_in,
            "0x027A must not update LoggedIn"
        );

        // And it renders nothing for someone the last 0x0020 did not carry.
        assert_eq!(
            m.apply(&AllegianceEvent::LoginNotification {
                character: 0x5000_00FF,
                logged_in: 0,
            }),
            Applied::LoginNotice {
                known: false,
                logged_in: false
            }
        );

        assert_eq!(
            m.apply(&AllegianceEvent::UpdateAborted { reason: 7 }),
            Applied::Nothing
        );
        assert_eq!(m.tree().cloned(), before);
    }

    /// §3.14.4: the Break message is **not constructible** without the tree, and the
    /// Kick button is the same opcode carrying a vassal.
    #[test]
    fn break_and_kick_read_the_tree() {
        let empty = AllegianceModel::new(ME);
        assert!(!empty.may_break());
        assert_eq!(empty.break_allegiance(), None);

        let m = seeded();
        assert!(m.may_break());
        assert_eq!(
            m.break_allegiance(),
            Some(ActionPayload::Allegiance(
                AllegianceAction::BreakAllegiance { target: PATRON }
            ))
        );
        assert_eq!(
            m.kick_vassal(VASSAL_A),
            Some(ActionPayload::Allegiance(
                AllegianceAction::BreakAllegiance { target: VASSAL_A }
            ))
        );
        assert_eq!(m.kick_vassal(MONARCH), None, "not one of your vassals");
    }

    /// §3.14.4's swear rule, all four clauses.
    #[test]
    fn swear_is_refused_for_anyone_already_in_your_tree() {
        let m = seeded();
        // You have a patron, so swear is disabled outright.
        assert!(!m.may_swear(ObjectId(0x5000_00AA), true));

        // A monarch with no patron may swear — but not to anyone in the slice.
        let mut free = AllegianceModel::new(MONARCH);
        free.apply(&AllegianceEvent::Update {
            rank: 10,
            profile: profile(hierarchy()),
        });
        assert!(!free.may_swear(PATRON, true), "already in your allegiance");
        assert!(!free.may_swear(MONARCH, true), "not yourself");
        assert!(
            !free.may_swear(ObjectId(0x5000_00AA), false),
            "not a player"
        );
        assert!(free.may_swear(ObjectId(0x5000_00AA), true));
        assert!(free.swear_allegiance(ObjectId(0x5000_00AA), true).is_some());
    }

    /// §3.15.3: the two totals are allegiance-wide and are not the node count. A client
    /// that sized its parse from them would read off the end.
    #[test]
    fn the_totals_are_not_the_node_count() {
        let m = seeded();
        assert_eq!(m.totals(), (37_169, 12));
        assert_eq!(m.tree().unwrap().len(), 5);
        assert!(m.tree().unwrap().len() <= MAX_PROFILE_NODES);
        assert!(m.tree().unwrap().depth() <= MAX_PROFILE_DEPTH);
    }

    /// §3.15.2: the rank word and your own node's rank are kept separately, because
    /// they disagree in four captured profiles and neither is derived from the other.
    #[test]
    fn the_rank_word_and_the_node_rank_are_both_kept() {
        let m = seeded();
        assert_eq!(m.rank_word(), 3);
        assert_eq!(m.own_node_rank(), Some(3));
        let mut odd = AllegianceModel::new(ME);
        odd.apply(&AllegianceEvent::Update {
            rank: 9,
            profile: profile(hierarchy()),
        });
        assert_eq!(odd.rank_word(), 9);
        assert_eq!(odd.own_node_rank(), Some(3), "they can disagree");
    }

    /// An empty profile is legal — 2,459 of the captured 131,980 carry no nodes.
    #[test]
    fn an_empty_profile_builds_an_empty_tree() {
        let h = AllegianceHierarchy {
            header: version::NEWEST << 16,
            ..Default::default()
        };
        let t = AllegianceTree::build(&h).unwrap();
        assert!(t.is_empty());
        assert_eq!(t.monarch_id(), None);
        assert_eq!(t.depth(), 0);
        assert_eq!(t.max_fan_out(), 0);
    }

    /// §3.14.6 / §3.14.7's three vocabularies, and the officer clamp that keeps an
    /// illegal level off the wire.
    #[test]
    fn the_action_vocabularies_and_the_officer_clamp() {
        assert_eq!(LockAction::CheckLock.value(), 4);
        assert_eq!(LockAction::ClearApproved.typed_as(), "bypass clear");
        assert_eq!(HouseAction::StorageClose.value(), 5);
        assert_eq!(officer_level_name(3), Some("Castellan"));
        assert_eq!(officer_level_name(0), None);
        assert_eq!(officer_level_name(4), None);
        assert!(set_allegiance_officer("Ib", 0).is_err());
        assert!(set_allegiance_officer("Ib", 4).is_err());
        assert!(set_allegiance_officer("Ib", 1).is_ok());
        assert!(set_allegiance_officer_title(4, "x").is_err());
        assert!(set_allegiance_officer_title(3, "Castellan").is_ok());
        assert_eq!(
            allegiance_index_name(index::MAY_PASSUP_EXPERIENCE),
            Some("MayPassupExperience")
        );
        assert_eq!(allegiance_index_name(0x20), None);
    }
}

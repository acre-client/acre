//! The two trees, and the messages that mutate them —
//! `specs/world/inventory.md` §3.2–§3.11.
//!
//! ## What this type is
//!
//! [`InventoryModel`] is the client's object graph as far as M6 needs it: an id-keyed
//! table of [`ObjectNode`]s, each carrying both its physical links (`parent` /
//! `children`, keyed by a `CSetup` holding location) and its logical ones
//! (`container_id` / `wielder_id` / the `INVENTORY_LOC` masks). It is built from the
//! login `ObjectCreate` stream and mutated by the four item-state events.
//!
//! ## It reflects the server; it never guesses ahead of it
//!
//! Nothing here is speculative. There is no "I clicked, so move the item" path — that
//! is C6.2's outbound half, and even then the tree changes only when the server says
//! so. Two places in the spec make that concrete and both are implemented:
//!
//! - **§3.6's dispatch gate is three-way, not two.** Only an instance stamp *equal* to
//!   the one held applies. A *newer* one means the server is talking about an instance
//!   of the object the client has not been told about, so the message is **queued**
//!   and replayed when that create arrives — never applied early. An older one is
//!   dropped. **Item UQ2** — this model does not HOLD the queued blob: `queue` files the
//!   stub and names the key ([`InventoryModel::queued_on`]); the caller appends the blob
//!   to the gid's one list (`world/objects.md` §3.8.1's `netblob_list`) and re-dispatches
//!   it at the create.
//! - **§3.9's deferral is physics-parent-only.** A create naming a `PhysicsDesc`
//!   parent the client does not know is queued under that parent (the same key, the
//!   same caller-held list) and replayed when it arrives. A create that names a *container* the client has not seen yet is
//!   **not** deferred (§3.10, corrected 2026-09-04 — the old "no `CObjectInventory`"
//!   reading was decompiler field-aliasing): the descriptor applies in full, and the
//!   item is filed under a null weenie object standing in for the container
//!   (`CObjectMaint::null_weenie_object_table`), whose lists the container's own
//!   create inherits when it lands. At login two of a character's items arrive
//!   before the player's own create; under the old rule they were held back and
//!   never re-filed, and only a relogin showed them.
//! - **Every stub asks the server for itself** (§3.10 / `messages-outbound.md`
//!   §3.18). An id the client had to stand in for — a blob queued under an unknown
//!   object, a `CHILDREN` entry naming an unseen child, a container an item was
//!   filed under ahead of its create — sits in the stub table stamped with its
//!   creation time. [`InventoryModel::use_time`] re-requests every stub older than
//!   `FORCE_OBJDESC_TIMEOUT` (20 s, re-stamping it) and reaps one nothing has
//!   validated by `NONVISIBLE_OBJECT_DESTRUCTION_TIME` (25 s, re-filed by every blob
//!   queued onto it). The request itself is the caller's to send: this crate hands
//!   back the ids, `ac-proto` has the eight bytes.
//!
//! ## Two gates per message, on two different stamps
//!
//! The dispatch gate reads `update_times[INSTANCE]`. The mutation gate inside each
//! `Do*` reads `update_times[POSITION]` (parent/pickup) or `update_times[STATE]`
//! (setstate) and is a plain `is_newer` — equal is a no-op. So a message can pass the
//! dispatch gate and still change nothing, which is why [`Dispatch::Processed`]
//! carries `mutated`.
//!
//! ## What this crate deliberately cannot do
//!
//! §3.8 step 1 resolves `location_id` through `CSetup::GetHoldingLocation` on the
//! *parent's* Setup record, and `set_parent` **fails silently** when the parent's
//! model has no such slot. Reading Setup records means `ac-dat`, which this crate does
//! not depend on (and must not — the dependency direction in `client/CLAUDE.md` runs
//! the other way). The lookup is therefore the client's [`HoldingPolicy`], installed
//! in [`InventoryModel::accept_holding_location`] by the client that holds the DAT
//! (item IM1: `acre::play::app::holding_policy`). A model with none installed — a
//! unit test, an offline tool with no DAT — answers every key.

use std::collections::HashMap;

use ac_proto::answers::{AnswerMessage, ItemAnswer};
use ac_proto::objects::{ObjDesc, ObjectCreate, ObjectMessage, PhysicsDesc, PublicWeenieDesc};

use crate::enums::{
    cap_velocity, is_newer, ts, HIDDEN_PS, IGNORE_COLLISIONS_PS, NODRAW_PS, REPORT_COLLISIONS_PS,
};
use crate::object::{ChildLink, ObjectNode, WeenieDesc};

/// What [`InventoryModel::apply`] did with a message — §3.6's three statuses, plus
/// "not one of mine".
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Dispatch {
    /// `NETBLOB_PROCESSED_OK`. `mutated` is false when the message passed the instance
    /// gate but the per-kind stamp inside `Do*` said the state was already at least
    /// this new.
    Processed { mutated: bool },
    /// `NETBLOB_QUEUED` — held under an object id and replayed when that object is
    /// created. Either the object is unknown, or its instance stamp is *newer* than
    /// the one this message belongs to. The id is [`InventoryModel::queued_on`]; the
    /// blob is the caller's to append (item UQ2).
    Queued,
    /// `NETBLOB_OLD_INSTANCE` — a stale event from a previous instance. Dropped.
    OldInstance,
    /// Not a message this model reads.
    Ignored,
}

/// What [`InventoryModel::apply_answer`] did with an item answer
/// (`messages-inbound.md` §3.8).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AnswerOutcome {
    /// The logical tree changed.
    Applied,
    /// `0x0022`'s fallback fired: the client has never seen the item, so its bare id
    /// was filed into the container's list and nothing else is known about it (§3.8.3).
    FiledByIdOnly,
    /// `0x00A0` — a refusal. No state change here; it clears the send gate (§3.8.4).
    Refusal,
    /// `0x01C7` / `0x02B4` / `0x02EB` — informational, and they touch no tree (§3.8.7).
    NoMutation,
    /// The answer names an object the client has never been told about.
    UnknownObject,
    /// `0x0197` rejected by the `WTimeStamper` (§3.8.3 filter 1). **Does not clear the
    /// send gate.**
    DroppedStaleSequence,
    /// `0x0197` asking for more than `_maxStackSize` (§3.8.3 filter 2). **Does not
    /// clear the send gate.**
    DroppedOversizedStack,
}

/// **Item LC2** — which of `SmartBox::HandleCreateObject`'s arms a create or an
/// update takes (`net/messages-outbound.md` §3.7.4.3's per-message table, A·R252;
/// `render/camera.md` §3.7.1 item 2 (f)). Read by [`InventoryModel::create_route`]
/// BEFORE the message applies — the tree and the session's directory route on the
/// same answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CreateRoute {
    /// An id the client does not hold (no created node): `CreateObject` — the
    /// weenie enters the table, then `SetWeenieDesc(…, notify = 0)`.
    Fresh,
    /// A held id, `0xF745` with an EQUAL instance stamp: the delta arm,
    /// `SetWeenieDesc(…, notify = 1)`, in place.
    Delta,
    /// A held id, `0xF745` with a NEWER instance stamp, or ANY `0xF7DB`:
    /// `DeleteObject` (→ `Remove`) and then `CreateObject` as [`CreateRoute::Fresh`].
    Rebuild,
    /// A held id, `0xF745` with an OLDER instance stamp: nothing is applied.
    Old,
}

impl AnswerOutcome {
    /// Did the answer get far enough to clear §3.8.10's send gate? §3.8.3 is explicit
    /// that a filtered `0x0197` does not, because the filters run *before*
    /// `ServerSaysSetStackSize` is reached.
    pub fn clears_gate(self) -> bool {
        !matches!(
            self,
            AnswerOutcome::DroppedStaleSequence | AnswerOutcome::DroppedOversizedStack
        )
    }
}

/// Two knobs that make the model reproduce `inventory.md` §6's **own** replay instead of
/// the client's law.
///
/// **Both default to `false`, and `false` is the spec's law.** They exist for exactly one
/// reason: `inv-state` gates §6's run of record to the message, and §6's three orphan
/// counters are reproducible *only* under a replay that departs from §3.6 and §3.9 in the
/// two ways named below. Rather than quietly not gate those rows, the check runs a second
/// model with these set and gates §6's numbers against it, while the client keeps
/// behaving the way the spec sections say it must.
///
/// Each field is therefore a **disagreement between §6's census tool and the sections §6
/// was written from** — recorded here, not resolved. See `client/BACKLOG.md`.
/// What the paper doll hears that writes `CInvSlotModule::weaponReadySlot` (`ui/panels.md`
/// §6.11.2.1's A·R264 addendum), in the order the model applied it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SlotEvent {
    /// `ServerSaysMoveItem_s` (notice `0x186A8`) — every broadcast move: the item, its OLD
    /// wielder / location, the NEW wielder / location, and its `_valid_locations` (the
    /// paper doll's wear rule).
    Move {
        item: u32,
        old_wielder: u32,
        old_location: u32,
        new_wielder: u32,
        new_location: u32,
        valid_locations: u32,
    },
    /// `RecvNotice_ItemAttributesChanged(player, flags & 1)` — `DeclareValid` on the
    /// player's own object — or `RecvNotice_SetDisplayInventory` (the caller's
    /// [`InventoryModel::remake_character_inventory`]): `RemakeCharacterInventory`.
    Remake,
    /// `RecvNotice_ItemAttributesChanged(object)` — raised by `DeclareValid` on every
    /// object and by `ServerSaysSetStackSize` (`0x0197`, applied). The toolbar's ammo
    /// count listens (`ui/panels.md` §6.11.8, item CB3).
    AttributesChanged { object: u32 },
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CensusCompat {
    /// §3.6 says "all four handlers share one shape" and lists `HandleDeleteObject`
    /// among them, so an `ObjectDelete` whose instance stamp does not match is queued or
    /// dropped rather than destroying anything. §6's replay destroys unconditionally.
    /// Over the retail partition the difference is **312,669** of 3,541,657 deletes
    /// (308,368 queued, 4,301 old-instance).
    pub ungated_delete: bool,
    /// §3.9, and `messages-inbound.md` §3.7.1, queue an `ObjectCreate` whose
    /// `PhysicsDesc` names a `parent_id` the client does not know, under that parent.
    /// §6's replay creates the object there and then.
    pub create_ignores_unknown_parent: bool,
}

/// §3.6's gate, as three outcomes.
enum Gate {
    Apply,
    Queue,
    Old,
}

/// `FORCE_OBJDESC_TIMEOUT` (`messages-outbound.md` §3.18): a stub older than this
/// is re-requested by the sweep, and re-stamped.
pub const FORCE_OBJDESC_TIMEOUT: f64 = 20.0;
/// `NONVISIBLE_OBJECT_DESTRUCTION_TIME` (§3.18): a stub is reaped this long after
/// its creation or the last blob queued onto it, if nothing has validated it.
pub const NONVISIBLE_OBJECT_DESTRUCTION_TIME: f64 = 25.0;

/// One null-table entry (§3.18): when the stand-in was made (or last re-asked), and
/// when the destruction queue would reap it.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Stub {
    created_at: f64,
    deadline: f64,
}

/// A container's two lists held ahead of its create (§3.10's
/// `null_weenie_object_table`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct NullWeenie {
    items: Vec<u32>,
    containers: Vec<u32>,
}

/// The result of a whole-model structural walk. See
/// [`InventoryModel::check_consistency`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Consistency {
    pub objects: usize,
    /// Objects that are their own ancestor. §6 `[C]` requires zero over the corpus;
    /// it is returned rather than raised so a caller can census it.
    pub cycles: u64,
    /// Objects with no physical parent.
    pub roots: usize,
    /// Objects still standing in for a `CHILDREN` entry that never arrived (§3.9).
    pub stubs: usize,
    /// Container-list entries with no object behind them — `messages-inbound.md`
    /// §3.8.3's `0x0022` fallback, which files a **bare id**. Counted, not an error.
    pub filed_ids: u64,
}

/// §3.8 step 1's `CSetup::GetHoldingLocation(location_id)` on the parent's Setup —
/// `(parent_setup_id, location_id)` → whether the key is in its holding-location table
/// (`dat/setup.md` §3.3). `parent_setup_id` is `None` when the parent's create carried
/// no Setup.
pub type HoldingPolicy = std::sync::Arc<dyn Fn(Option<u32>, u32) -> bool + Send + Sync>;

pub struct InventoryModel {
    player: u32,
    /// **Item BF2 — the object's ONE `_bitfield` word, by id** (`world/inventory.md`
    /// §3.14.10 / §3.14.11: every write lands on the object's own `PublicWeenieDesc`).
    /// One table for every object the client knows — a tree node, a world object, a
    /// vendor's materialised stock — read by this model's `IsContainer` and `BF_*` tests
    /// and by the session's readers alike. Written by `SetWeenieDesc` (the create's word),
    /// by [`Self::set_bitfield`] (the session's one `OnStatUpdated` writer and the vendor
    /// stock), dropped with the object ([`Self::delete_object`] / the `0xF747` teardown)
    /// and with the model at `SmartBox::Reset`.
    bitfields: HashMap<u32, u32>,
    /// Item MO1: the node store — its one write path and its revision.
    objects: crate::nodes::Nodes,
    /// **Item UQ2** — `CObjectMaint::QueueBlobForObject`'s key for the message the last
    /// [`InventoryModel::apply`] answered [`Dispatch::Queued`]: the object id whose list
    /// the blob joins (`world/objects.md` §3.8.1). The list itself is the caller's — ONE
    /// per object, in arrival order, with the blobs this model never reads.
    queued_on: Option<u32>,
    /// §3.8 step 1: does `location_id` resolve in the parent's Setup? See the module
    /// doc — the DAT-holding client installs the lookup; `None` answers every key.
    pub accept_holding_location: Option<HoldingPolicy>,
    /// Off by default; see [`CensusCompat`]. Set only by the parity harness.
    pub census_compat: CensusCompat,
    /// §3.10: items filed under a **null weenie object** because their container
    /// had not been created yet (the login-order case). Counted, never held back.
    filed_ahead: u64,
    /// `CObjectMaint::null_weenie_object_table`: the two content lists of a
    /// container the client has been told *about* (an item names it) but not *of*
    /// (no create yet). Promoted into the node by the container's create.
    null_weenies: HashMap<u32, NullWeenie>,
    /// The stub table — every id the client stands in for, with the two clocks
    /// §3.18's sweep reads (`FORCE_OBJDESC_TIMEOUT` / the destruction deadline).
    stubs: HashMap<u32, Stub>,
    /// `Timer::cur_time` as of the last [`InventoryModel::use_time`]; stamps new stubs.
    clock: f64,
    force_requests: u64,
    stubs_reaped: u64,
    /// Attaches, over **every** path that reaches `set_parent` — the three events, a
    /// create's PARENT, and a CHILDREN list — split by whether the child already hung
    /// off a *different* parent (`reparents`) or off the same one (`reattaches`).
    reparents: u64,
    reattaches: u64,
    /// Each object's Setup DID, when a create carried one — the input
    /// `accept_holding_location` would need.
    setups: HashMap<u32, u32>,
    /// A·R16 bookkeeping: how often the login blob filed the player's lists, and
    /// how often a later `0x0196 ViewContents` replaced them.
    login_contents_filed: u32,
    player_view_contents: u32,
    /// `0x0196` lists filed on a null-weenie stand-in (diagnostic).
    contents_on_stand_in: u32,
    /// Every filing that took §3.11.1's **place = 0 fallback** on the descriptor
    /// path — `{item, container, as_container}`. See
    /// [`InventoryModel::invented_placements`].
    invented_placements: Vec<(u32, u32, bool)>,
    /// Every ANSWER-path filing whose wire `placement` was out of range and so
    /// got `AddAtNum`'s append — `{item, container, asked, applied}`. See
    /// [`InventoryModel::clamped_placements`].
    clamped_placements: Vec<(u32, u32, u32, usize)>,
    /// `ACCWeenieObject::splitClassID` / `splitStackSize` / `splitTime` —
    /// `ui/panels.md` §6.21.6's split latch, armed by the two split senders and
    /// read by `DeclareValid`, the tail of every descriptor apply.
    split: Option<SplitLatch>,
    /// The id `DeclareValid` matched, waiting for the caller to hand it to
    /// `SetSelectedObject(id, force = 0)`.
    split_reselect: Option<u32>,
    /// **Item OL1** — `AddContentsToDestructionQueue`'s ids from the last `0x0024`
    /// (`net/messages-inbound.md` §3.8.3): both id lists' children, then the object, in
    /// that order, for the caller to file on `CObjectMaint`'s destruction queue.
    destruction_queued: Vec<u32>,
    /// The player's `_invPlacement` — the `PackableList<InventoryPlacement>`
    /// `GetObjectAtLocation` walks (`world/inventory.md` §3.14.5c). **Order is the
    /// whole content of this field**, so only the ids are kept: each entry's `loc_`
    /// and `priority_` are read back off the node, which is where this client already
    /// keeps them (`place::Ctx::inventory_mask` / `clothing_priority_mask` do the
    /// same). Holding a second copy here would be the second source of truth
    /// `client/CLAUDE.md` rules out, and the two would drift the first time a
    /// descriptor re-stated a `location`.
    ///
    /// Two writers, and §3.14.5c names both:
    ///
    /// - the login `0x0013` blob's list is unpacked with `InsertTail`
    ///   (`PackableList<InventoryPlacement>::UnPack`), so it lands in **wire order,
    ///   oldest first** — [`InventoryModel::handle_player_placements`];
    /// - every wield answered afterwards goes through
    ///   `ACCWeenieObject::SetPlayerWieldLocation`, which **removes** the item's old
    ///   entry and `InsertPos(list, 0, …)`s the new one at the **HEAD** — so the most
    ///   recently wielded qualifying item is the one `GetObjectAtLocation` names.
    player_placements: Vec<u32>,
    /// Every `0xF625 ObjDescEvent` that passed **both** of §3.7.9's gates, in
    /// arrival order, waiting for [`InventoryModel::take_obj_desc_changes`].
    ///
    /// The descriptor itself is deliberately **not** stored here. The client's one
    /// copy of an object's `ObjDesc` is the world directory's
    /// (`acre::KnownObject::obj_desc`), and a second copy in this crate would
    /// be the second-source-of-truth failure `client/CLAUDE.md` rules out — the
    /// two would disagree the first time a `0xF7DB UpdateObject` replaced one.
    /// What this model owns is the *clock* (`update_times[OBJDESC_TS]`) and the
    /// gate; the apply belongs to whoever holds the descriptor.
    ///
    /// It is a queue rather than a return value so the apply runs after the caller's
    /// own arms for the same message (the directory holds the descriptor).
    obj_desc_changes: Vec<(u32, ObjDesc)>,
    /// **Item RJ1** — every `0xF74E VectorUpdate` that passed §3.7.10's gates and
    /// the player veto, `(gid, velocity, omega)` as received, in arrival order,
    /// waiting for [`InventoryModel::take_vector_updates`]. The apply —
    /// `set_velocity(velocity, 1)` then `set_omega(omega, 1)` — is on the
    /// object's physics body, which this crate does not hold; a queue for the
    /// same reason as `obj_desc_changes`.
    vector_updates: Vec<(u32, [f32; 3], [f32; 3])>,
    /// Every object whose `HIDDEN_PS` **changed**, in the order `set_state`
    /// dispatched it, waiting for [`InventoryModel::take_hidden_changes`]
    /// (`world/portalspace.md` §8.1.2).
    ///
    /// The queue carries what this tree cannot do itself: `set_hidden` also plays
    /// a `PhysicsScript` off the object's `PhysicsScriptTable`, and neither the
    /// DAT nor the script queue belongs in this crate. What the tree owns — the
    /// word, the changed-bit dispatch, the children's `NODRAW_PS` and the two
    /// collision bits — is done in [`InventoryModel::write_state`] before the
    /// entry is pushed; the drawing is the caller's.
    hidden_changes: Vec<(u32, bool, bool, u32)>,
    /// **Item PD1** — every object whose `PhysicsState` word a write CHANGED (`set_state`
    /// acts on the XOR of old against new, `render/lighting.md` §3.2.1(b)), in arrival
    /// order, waiting for [`InventoryModel::take_state_changes`].
    state_changes: Vec<u32>,
    /// §3.10's resend requests: ids a notify-flagged descriptor tried to move while
    /// the object's resend latch was clear, waiting for the caller to send
    /// `0xF6EA ForceObjdesc` for each ([`InventoryModel::take_force_resends`]).
    force_resends: Vec<u32>,
    /// `ServerSaysMoveItem(…, 1)` on the descriptor path — `SetWeenieDesc`'s literal
    /// broadcast 1 (`net/messages-outbound.md` §3.7.4.3, A·R252), a fresh create of a
    /// contained or player-wielded item included — waiting for
    /// [`InventoryModel::take_move_notices`]. The third field is `IsOwnedByPlayer` AT the
    /// broadcast (item HOTDEL1): a rebuild's `Remove` notice is heard after the create
    /// re-files the item, so its answer is taken here, before (`ui/panels.md` §6.22.8).
    move_notices: Vec<(u32, u32, bool)>,
    /// The weapon-slot writers' events (§6.11.2.1), waiting for
    /// [`InventoryModel::take_slot_events`].
    slot_events: Vec<SlotEvent>,
    /// `CommandInterpreter::autonomy_level` (`physics/movement.md` §3.9) — **2 by
    /// default**, and moved only by an outbound `AutonomyLevel 0xF752`, which this
    /// client never sends.
    ///
    /// It lives here because this is the one place a behaviour reads it:
    /// §3.7.10's `DoVectorUpdate` asks `UsePositionFromServer()`, whose whole body
    /// is `autonomy_level != 2`, so under normal play every `0xF74E` addressed to
    /// the local player is consumed for its timestamps and discarded. (The
    /// position-report gate in `acre::movement` names the same field and does
    /// not own one either; when this client grows a `0xF752` sender, this is the
    /// field it moves.)
    autonomy_level: u32,
}

/// The autonomy level a client starts at and stays at (`movement.md` §3.9).
pub const AUTONOMY_DEFAULT: u32 = 2;

/// `ui/panels.md` §6.21.6's three latch words. `splitClassID`'s disarmed value
/// is the zero DID (`INVALID_DID` is a zero-filled static with no store
/// anywhere in `.text`), which is why the whole latch is an `Option` here.
#[derive(Debug, Clone, Copy, PartialEq)]
struct SplitLatch {
    /// The **source** stack's `PublicWeenieDesc::_wcid`.
    wcid: u32,
    /// The amount split OFF — the number the message carried, not the source's
    /// own size.
    stack_size: u32,
    /// `Timer::cur_time` at the send.
    time: f64,
}

/// §6.21.6's timeout. It is **lazy**: it lives nowhere but inside
/// `DeclareValid`, so an armed latch with nothing arriving survives
/// indefinitely and is cleared by the next non-matching arrival however much
/// later that is. A client that expires it on a timer diverges.
pub const SPLIT_LATCH_TIMEOUT: f64 = 10.0;

impl InventoryModel {
    pub fn new(player: u32) -> InventoryModel {
        InventoryModel {
            player,
            bitfields: HashMap::new(),
            objects: crate::nodes::Nodes::default(),
            queued_on: None,
            accept_holding_location: None,
            census_compat: CensusCompat::default(),
            filed_ahead: 0,
            null_weenies: HashMap::new(),
            stubs: HashMap::new(),
            clock: 0.0,
            force_requests: 0,
            stubs_reaped: 0,
            reparents: 0,
            reattaches: 0,
            setups: HashMap::new(),
            login_contents_filed: 0,
            player_view_contents: 0,
            contents_on_stand_in: 0,
            invented_placements: Vec::new(),
            clamped_placements: Vec::new(),
            split: None,
            split_reselect: None,
            destruction_queued: Vec::new(),
            player_placements: Vec::new(),
            obj_desc_changes: Vec::new(),
            vector_updates: Vec::new(),
            hidden_changes: Vec::new(),
            state_changes: Vec::new(),
            force_resends: Vec::new(),
            move_notices: Vec::new(),
            slot_events: Vec::new(),
            autonomy_level: AUTONOMY_DEFAULT,
        }
    }

    /// Seed a node directly. Test-only: the resolvers in [`crate::place`] need a
    /// shaped tree, and building one through `apply` would be forty `ObjectCreate`s
    /// of noise per case.
    #[cfg(test)]
    pub(crate) fn insert_for_test(&mut self, node: ObjectNode) {
        self.objects.insert(node.id, node);
    }

    #[cfg(test)]
    pub(crate) fn get_mut_for_test(&mut self, id: u32) -> Option<&mut ObjectNode> {
        self.objects.get_mut_raw(&id)
    }

    /// Item MO1 — bumped by every write that adds, removes or re-shapes a node (its
    /// parent, children, placement, in-world bit, container / wielder).
    pub fn revision(&self) -> u64 {
        self.objects.revision()
    }

    /// `SmartBox::player_id`, from `PlayerCreate 0xF746`. §3.10 step 3 needs it: the
    /// client tracks wielding only for the local player.
    pub fn set_player(&mut self, id: u32) {
        self.player = id;
    }
    pub fn player(&self) -> u32 {
        self.player
    }

    /// `ACCWeenieObject::IsOwnedByPlayer` @0x18D160 = `IsOwnedByObject(this,
    /// player_id)` @0x18CEB0, whose domain `ui/panels.md` §6.22.8 states in
    /// full: it answers true **when the object *is* the player**, when its
    /// `_containerID` or its `_wielderID` is the player, when the player's
    /// container list already holds the object's container, or when
    /// `GetLocationOnObject(player, id)` is non-zero.
    ///
    /// The first of those was missing once, and it is not academic: the
    /// toolbar's own pack cell IS the player object, so `CreateShortcutToItem`
    /// on the Main Pack took §6.22.4's *not yet owned* branch, tried to
    /// `PlaceInBackpack(player)` first, and was refused by §3.14.2's `item ==
    /// player` test. That was A1 board defect 16(b).
    ///
    /// It lives on the model rather than on [`crate::place::Ctx`] because the
    /// walk reads nothing but the tree, and callers that only want the
    /// predicate — §6.18.1's coin arm, say — should not have to assemble a
    /// placement context to ask.
    pub fn owned_by_player(&self, id: u32) -> bool {
        self.owned_by_object(id, self.player)
    }

    /// `ACCWeenieObject::IsOwnedByObject(this, owner)` @0x18CEB0 — the walk
    /// [`InventoryModel::owned_by_player`] documents, for any owner (item SL2:
    /// `ui/panels.md` §6.21.5.1 item 5 step 3 asks it of the open vendor and the
    /// trade partner).
    pub fn owned_by_object(&self, id: u32, owner: u32) -> bool {
        let me = owner;
        if id == me {
            return true;
        }
        // Item HOTDEL1 — §6.22.8's last two clauses: the owner's container list already
        // holds the object's container (a pack the login blob filed before its create),
        // or `GetLocationOnObject(player, id)` is non-zero (the player's placement list).
        let owner_packs = self.objects.get(&me).map_or(&[][..], |o| &o.containers[..]);
        if me == self.player && self.player_placements.contains(&id) {
            return true;
        }
        let mut cur = id;
        for _ in 0..16 {
            let Some(n) = self.objects.get(&cur) else {
                return false;
            };
            if n.weenie.wielder_id == me {
                return true;
            }
            match n.weenie.container_id {
                0 => return false,
                c if c == me || owner_packs.contains(&c) => return true,
                c => cur = c,
            }
        }
        false
    }

    // --- `ui/panels.md` §6.21.6: a SPLIT re-selects the pile it creates ---------------

    /// Arm the split latch — `UIAttemptSplitToContainer` / `UIAttemptSplitTo3D`,
    /// immediately after their `Event_StackableSplit*` send and inside the same
    /// gate branch that arms `prevRequest = IR_SPLIT`.
    ///
    /// `wcid` is the **source** stack's `_wcid`; `amount` is the number split
    /// off, not the source's own size. `splitTime` is stamped from this model's
    /// own `Timer::cur_time` — the clock [`InventoryModel::use_time`] advances
    /// each tick, and the same one `DeclareValid` reads, which is what makes the
    /// 10 s comparison mean anything.
    ///
    /// **`UIAttemptWield`'s split branch arms none of the three**, so a stack
    /// split straight onto a wield slot re-selects nothing — asserted as a
    /// negative in both images, not inferred. There is deliberately no
    /// `arm_split` call on that path.
    pub fn arm_split(&mut self, wcid: u32, amount: u32) {
        self.split = Some(SplitLatch {
            wcid,
            stack_size: amount,
            time: self.clock,
        });
    }

    /// Is the split latch armed? (Diagnostics and tests; nothing in the client
    /// gates on it.)
    pub fn split_armed(&self) -> bool {
        self.split.is_some()
    }

    /// Take the id `DeclareValid` matched, if any. The caller hands it to its
    /// own `SetSelectedObject(id, force = 0)` — §6.21.6's **34th** call site,
    /// and the only one on an inbound path.
    pub fn take_split_reselect(&mut self) -> Option<u32> {
        self.split_reselect.take()
    }

    /// **Item OL1** — take the ids the last `0x0024 RemoveObject` queued for destruction
    /// (`net/messages-inbound.md` §3.8.3), children first and the object last. The caller
    /// files each on `CObjectMaint`'s destruction queue (`world/objects.md` §3.8.1's
    /// `AddObjectToBeDestroyed`); the tree keeps the nodes until that delete runs.
    pub fn take_destruction_queue(&mut self) -> Vec<u32> {
        std::mem::take(&mut self.destruction_queued)
    }

    /// `ACCWeenieObject::DeclareValid`'s latch test — the **last** thing the
    /// descriptor-apply body does, after the object has been filed into its
    /// container (§3.10) and its attribute notifications have gone out. A
    /// client that tests the latch before filing selects something its panels
    /// cannot yet draw.
    ///
    /// The match is the arriving object's own descriptor and nothing else — not
    /// its id (there can be no id test: the id is the server's to invent and
    /// the client learns it from this very message), not the outstanding
    /// request, not the container it landed in:
    ///
    /// 1. armed?
    /// 2. `splitClassID == pwd._wcid`;
    /// 3. `splitStackSize == max(pwd._stackSize, 1)` — **a zero reads as one**,
    ///    so splitting a single unit off also matches an arriving object that
    ///    carries no stack size at all;
    /// 4. on 2 **and** 3: re-select, disarm, return — *before* the timeout is
    ///    ever read.
    ///
    /// On a miss the lazy timeout is evaluated and the latch is cleared only on
    /// **strictly** greater than 10.0 s. A non-matching arrival inside the
    /// window leaves it armed and waiting.
    ///
    /// Retail's own hole is reproduced, not closed: **any** arriving object of
    /// the same `_wcid` carrying exactly that stack size inside the window
    /// takes the selection — another player's dropped pile coming into view, a
    /// vendor row, an unrelated create.
    fn declare_valid(&mut self, id: u32, wcid: u32, stack_size: u32) {
        let Some(latch) = self.split else {
            return;
        };
        if latch.wcid == wcid && latch.stack_size == stack_size.max(1) {
            self.split_reselect = Some(id);
            self.split = None;
            return;
        }
        if self.clock - latch.time > SPLIT_LATCH_TIMEOUT {
            self.split = None;
        }
    }
    /// Is `id` in the object table at all? A `CHILDREN` stub counts: it is exactly
    /// what §3.6's dispatch gate finds and compares against (§3.9).
    pub fn contains(&self, id: u32) -> bool {
        self.objects.contains_key(&id)
    }
    /// Has an actual `ObjectCreate` for `id` arrived? A stub the client invented to
    /// hold a `CHILDREN` link answers **false** — which is the distinction §6's orphan
    /// census turns on ("a parent or child the capture never created").
    pub fn is_created(&self, id: u32) -> bool {
        self.objects.get(&id).is_some_and(|o| o.created)
    }
    pub fn get(&self, id: u32) -> Option<&ObjectNode> {
        self.objects.get(&id)
    }
    /// Store the object's `_bitfield` word in the one table (item BF2) — the session's
    /// `OnStatUpdated` writer (`types/updates.md` §3.5.3) and a vendor's materialised
    /// stock (§3.16.4) write through here; a create's word is `SetWeenieDesc`'s.
    pub fn set_bitfield(&mut self, id: u32, bitfield: u32) {
        self.bitfields.insert(id, bitfield);
    }

    /// The object's `_bitfield` word (item BF2); `None` for an id no create or stock
    /// descriptor has given one.
    pub fn bitfield(&self, id: u32) -> Option<u32> {
        self.bitfields.get(&id).copied()
    }

    /// `ACCWeenieObject::IsContainer` (§3.11) of a held node, over the one word.
    pub fn is_container(&self, id: u32) -> bool {
        self.objects
            .get(&id)
            .is_some_and(|n| n.weenie.is_container_with(self.bitfield(id).unwrap_or(0)))
    }
    /// One field of a held object's descriptor rewritten in place — the Int
    /// `OnStatUpdated` mirror (`types/updates.md` §3.5.3, item OQ1).
    pub fn update_weenie(&mut self, id: u32, f: impl FnOnce(&mut crate::WeenieDesc)) {
        if let Some(mut n) = self.objects.get_mut(&id) {
            f(&mut n.weenie);
        }
    }
    pub fn len(&self) -> usize {
        self.objects.len()
    }
    pub fn is_empty(&self) -> bool {
        self.objects.is_empty()
    }
    pub fn parent_of(&self, id: u32) -> Option<u32> {
        self.objects.get(&id).and_then(|o| o.parent)
    }
    /// How many items were filed under a container **before** that container's own
    /// create arrived (§3.10's login-order case). Nothing is held back by it.
    pub fn filed_ahead(&self) -> u64 {
        self.filed_ahead
    }
    /// **Item LC2** — the arm `HandleCreateObject` takes for `gid` at `instance`
    /// (§3.7.4.3's table): not held → [`CreateRoute::Fresh`]; an `0xF7DB`
    /// (`is_update`) of a held id → [`CreateRoute::Rebuild`] whatever its stamp;
    /// an `0xF745` of a held id → Delta / Rebuild / Old as its stamp is equal,
    /// newer or older (§3.6's wrap-aware [`is_newer`]).
    pub fn create_route(&self, gid: u32, instance: u16, is_update: bool) -> CreateRoute {
        let Some(stored) = self
            .objects
            .get(&gid)
            .filter(|o| o.created)
            .map(|o| o.instance_ts())
        else {
            return CreateRoute::Fresh;
        };
        if is_update || is_newer(stored, instance) {
            CreateRoute::Rebuild
        } else if stored == instance {
            CreateRoute::Delta
        } else {
            CreateRoute::Old
        }
    }

    /// `ACCWeenieObject::AllContainedObjectsExist` (`net/messages-outbound.md`
    /// §3.7.4.3, A·R251), answered with the FIRST id that fails — `None` is
    /// TRUE. It reads `id`'s two live lists and nothing else: `_containersList`
    /// first, each id existing AND its own lists passing (recursively), then
    /// `_itemsList` flat, each id existing. "Exists" is the weenie table — a
    /// created node ([`Self::is_created`]); no physics object, no placement, no
    /// count. An object with no node (no `objInventory`) has nothing missing.
    pub fn first_missing_contained(&self, id: u32) -> Option<u32> {
        let n = self.objects.get(&id)?;
        for &c in &n.containers {
            if !self.is_created(c) {
                return Some(c);
            }
            if let Some(m) = self.first_missing_contained(c) {
                return Some(m);
            }
        }
        n.items.iter().copied().find(|&i| !self.is_created(i))
    }

    /// Ids the client is currently standing in for (§3.18's null tables).
    pub fn stubs_live(&self) -> usize {
        self.stubs.len()
    }
    /// `0xF6EA` requests [`InventoryModel::use_time`] has asked the caller to send.
    pub fn force_requests(&self) -> u64 {
        self.force_requests
    }
    /// Stubs reaped at their destruction deadline with nothing having validated them.
    pub fn stubs_reaped(&self) -> u64 {
        self.stubs_reaped
    }
    /// Containers currently known only through the items filed under them.
    pub fn null_weenies_len(&self) -> usize {
        self.null_weenies.len()
    }

    /// `CObjectMaint::UseTime`'s two passes over the stub table (§3.10 /
    /// `messages-outbound.md` §3.18), at `now` seconds on the caller's clock:
    ///
    /// 1. **reap** every stub whose destruction deadline has passed
    ///    (`NONVISIBLE_OBJECT_DESTRUCTION_TIME` = 25 s after its creation or the last
    ///    blob queued onto it) — the caller releases the list it holds for it, a `CHILDREN`
    ///    placeholder leaves the table, a null weenie's lists go with it. A later
    ///    reference re-stubs the id and the clocks start again;
    /// 2. **re-request** every stub older than `FORCE_OBJDESC_TIMEOUT` = 20 s,
    ///    re-stamping it so it asks again ~20 s later for as long as it lives.
    ///
    /// Returns the ids to send `0xF6EA ForceObjdesc` for. There is no reply opcode:
    /// the answer, if any, is an ordinary create, which promotes the stub through the
    /// normal path. Also advances the clock that stamps new stubs.
    pub fn use_time(&mut self, now: f64) -> Vec<u32> {
        self.clock = now;
        let dead: Vec<u32> = self
            .stubs
            .iter()
            .filter(|(_, s)| s.deadline <= now)
            .map(|(id, _)| *id)
            .collect();
        for id in dead {
            self.reap_stub(id);
        }
        let mut ask: Vec<u32> = self
            .stubs
            .iter_mut()
            .filter(|(_, s)| now - s.created_at >= FORCE_OBJDESC_TIMEOUT)
            .map(|(id, s)| {
                s.created_at = now;
                *id
            })
            .collect();
        ask.sort_unstable();
        self.force_requests += ask.len() as u64;
        ask
    }

    /// File `id` in the stub table (a fresh entry takes its creation stamp; either
    /// way the destruction deadline is re-filed at `now + 25 s`).
    fn stub(&mut self, id: u32) {
        let now = self.clock;
        let e = self.stubs.entry(id).or_insert(Stub {
            created_at: now,
            deadline: now,
        });
        e.deadline = now + NONVISIBLE_OBJECT_DESTRUCTION_TIME;
    }

    /// **Item FX2** — `CObjectMaint::QueueBlobForObject`'s stub half for every blob the caller
    /// queues (`net/messages-inbound.md` §3.7.1 / §3.10.5; `world/objects.md` §3.8.1 A·R412):
    /// with no object for `id`, the null stub is filed (or found) and its 25 s deadline
    /// re-armed on this sweep's clock. Item UQ2: the tree's own queued messages take the
    /// same call through the caller.
    pub fn file_null_stub(&mut self, id: u32) {
        if !self.objects.contains_key(&id) {
            self.stub(id);
        }
    }

    /// Is `id` in the null-stub table (filed, not yet promoted or reaped)?
    pub fn has_stub(&self, id: u32) -> bool {
        self.stubs.contains_key(&id)
    }

    /// A real create arrived: the stub leaves both tables (`InitNullObject` /
    /// `RemoveObjectToBeDestroyed`).
    fn promote(&mut self, id: u32) {
        self.stubs.remove(&id);
    }

    fn reap_stub(&mut self, id: u32) {
        self.stubs.remove(&id);
        self.stubs_reaped += 1;
        self.null_weenies.remove(&id);
        if self.objects.get(&id).is_some_and(|o| !o.created) {
            self.destroy(id);
        }
    }
    /// Attaches that moved a child from one parent to a **different** one, over every
    /// path that reaches `set_parent`.
    pub fn reparents(&self) -> u64 {
        self.reparents
    }
    /// Attaches that put a child back on the parent it already had.
    pub fn reattaches(&self) -> u64 {
        self.reattaches
    }
    /// **Item UQ2** — the object id whose list the last [`InventoryModel::apply`] queued its
    /// message on ([`Dispatch::Queued`]); `None` after any other answer. The caller appends
    /// the blob there (`world/objects.md` §3.8.1: one `netblob_list` per object, arrival
    /// order) and re-dispatches it at the object's create.
    pub fn queued_on(&self) -> Option<u32> {
        self.queued_on
    }
    pub fn objects(&self) -> impl Iterator<Item = &ObjectNode> {
        self.objects.values()
    }

    /// Apply one dispatched q10 message. **Item UQ2** — nothing is replayed here: a message
    /// this answers [`Dispatch::Queued`] is the caller's to hold on [`Self::queued_on`]'s list
    /// and to dispatch again, in arrival order with every other blob on it, at the create
    /// (`SmartBox::ProcessObjectNetBlobs`, `world/objects.md` §3.8.1).
    pub fn apply(&mut self, msg: &ObjectMessage) -> Dispatch {
        self.queued_on = None;
        self.dispatch(msg)
    }

    // --- dispatch (§3.6) ------------------------------------------------------------

    fn dispatch(&mut self, msg: &ObjectMessage) -> Dispatch {
        match msg {
            ObjectMessage::ObjectCreate(oc) => self.handle_create(oc, msg),
            ObjectMessage::UpdateObject(oc) => self.handle_create(oc, msg),
            ObjectMessage::PlayerCreate { gid } => {
                self.set_player(gid.0);
                Dispatch::Processed { mutated: true }
            }
            ObjectMessage::ParentEvent {
                parent_id,
                child_id,
                location_id,
                placement_id,
                ts,
            } => {
                // §3.2/§3.6: the gate runs on the **parent** (whose instance stamp
                // `ts1` is), and the child must exist too. Getting the two ids the
                // other way round builds the tree upside down and every later check
                // still "works".
                match self.gate(parent_id.0, ts.instance_ts) {
                    Gate::Old => return Dispatch::OldInstance,
                    Gate::Queue => {
                        self.queue(parent_id.0);
                        return Dispatch::Queued;
                    }
                    Gate::Apply => {}
                }
                if !self.objects.contains_key(&child_id.0) {
                    // §3.6: parent fine, child unknown -> queued under the *child*.
                    self.queue(child_id.0);
                    return Dispatch::Queued;
                }
                let mutated = self.do_parent_event(
                    child_id.0,
                    parent_id.0,
                    *location_id,
                    *placement_id,
                    ts.kind_ts,
                );
                Dispatch::Processed { mutated }
            }
            ObjectMessage::PickupEvent { object_id, ts } => {
                match self.gate(object_id.0, ts.instance_ts) {
                    Gate::Old => Dispatch::OldInstance,
                    Gate::Queue => {
                        self.queue(object_id.0);
                        Dispatch::Queued
                    }
                    Gate::Apply => Dispatch::Processed {
                        mutated: self.do_pickup_event(object_id.0, ts.kind_ts),
                    },
                }
            }
            ObjectMessage::SetState {
                object_id,
                state,
                ts,
            } => match self.gate(object_id.0, ts.instance_ts) {
                Gate::Old => Dispatch::OldInstance,
                Gate::Queue => {
                    self.queue(object_id.0);
                    Dispatch::Queued
                }
                Gate::Apply => Dispatch::Processed {
                    mutated: self.do_set_state(object_id.0, *state, ts.kind_ts),
                },
            },
            // §3.7.9. The instance gate is the same three-way one — the handler is
            // `SmartBox::HandleSetState` instruction for instruction outside its
            // rel32 tails — and the second gate is a *different clock*, OBJDESC_TS.
            ObjectMessage::ObjDescEvent { gid, desc, ts } => {
                match self.gate(gid.0, ts.instance_ts) {
                    Gate::Old => Dispatch::OldInstance,
                    Gate::Queue => {
                        self.queue(gid.0);
                        Dispatch::Queued
                    }
                    Gate::Apply => Dispatch::Processed {
                        mutated: self.do_obj_desc_event(gid.0, desc, ts.kind_ts),
                    },
                }
            }
            // §3.7.10.
            ObjectMessage::VectorUpdate {
                gid,
                velocity,
                omega,
                ts,
            } => match self.gate(gid.0, ts.instance_ts) {
                Gate::Old => Dispatch::OldInstance,
                Gate::Queue => {
                    self.queue(gid.0);
                    Dispatch::Queued
                }
                Gate::Apply => Dispatch::Processed {
                    mutated: self.do_vector_update(gid.0, *velocity, *omega, ts.kind_ts),
                },
            },
            ObjectMessage::ObjectDelete {
                object_id,
                instance_ts,
                ..
            } => {
                if self.census_compat.ungated_delete {
                    self.destroy(object_id.0);
                    return Dispatch::Processed { mutated: true };
                }
                match self.gate(object_id.0, *instance_ts) {
                    Gate::Old => Dispatch::OldInstance,
                    Gate::Queue => {
                        self.queue(object_id.0);
                        Dispatch::Queued
                    }
                    Gate::Apply => {
                        // Item OM1 — `ObjectBeingDeleted` → `ACCWeenieObject::Remove`
                        // → `ServerSaysMoveItem(0, 0, 0, 0, 1)` before the weenie
                        // leaves the table (`net/messages-outbound.md` §3.7.4.3's
                        // Remove row): the removal notice, new container 0.
                        if self.is_created(object_id.0) {
                            // `Remove` zeroes the triple before it broadcasts.
                            let owned = object_id.0 == self.player;
                            self.move_notices.push((object_id.0, 0, owned));
                            if let Some(old) = self.objects.get(&object_id.0).map(|o| o.weenie) {
                                self.push_slot_move(object_id.0, old, 0, 0);
                            }
                        }
                        self.destroy(object_id.0);
                        Dispatch::Processed { mutated: true }
                    }
                }
            }
            // `physics/animation.md` §3.14's second detach: a `0xF748` addressed to
            // a PARENTED object is `unset_parent`, then the placement re-pose, then
            // the ordinary position path (`SmartBox::HandleReceivedPosition`). The
            // position itself is the flat directory's (`acre`'s `KnownObject`);
            // what the tree owns is the link, the placement key and the cell. Gated
            // on the instance stamp like its siblings. An object the tree does not hold
            // is left alone here: the session parks an unheld gid's `0xF748` on its stub
            // before the tree sees it (item UQ1, `messages-inbound.md` §3.7.1).
            ObjectMessage::UpdatePosition { gid, pos } => {
                if !self.objects.contains_key(&gid.0) {
                    return Dispatch::Ignored;
                }
                match self.gate(gid.0, pos.instance_ts) {
                    Gate::Old => Dispatch::OldInstance,
                    Gate::Queue => Dispatch::Ignored,
                    Gate::Apply => Dispatch::Processed {
                        mutated: self.do_received_position(
                            gid.0,
                            pos.objcell_id,
                            pos.placement_id,
                            pos.position_ts,
                        ),
                    },
                }
            }
            _ => Dispatch::Ignored,
        }
    }

    /// `HandleReceivedPosition`'s tree half (`physics/animation.md` §3.14, "Detach"):
    /// a parented object comes off its parent, re-poses at the sent placement (or 0
    /// — `SetPlacementFrame`'s own fallback), and stands in the sent cell on its own.
    /// An object with no parent only takes the cell and the placement.
    fn do_received_position(
        &mut self,
        id: u32,
        cell: u32,
        placement_id: Option<u32>,
        ts2: u16,
    ) -> bool {
        if !self.stamp(id, ts::POSITION, ts2) {
            return false;
        }
        self.unset_parent(id);
        if let Some(mut o) = self.objects.get_mut(&id) {
            if let Some(p) = placement_id {
                o.placement_id = Some(p);
            }
            o.cell = cell;
            o.in_world = cell != 0;
        }
        true
    }

    /// §3.6's table. **The equality case is the only one that acts.**
    fn gate(&self, id: u32, ts1: u16) -> Gate {
        match self.objects.get(&id) {
            None => Gate::Queue,
            Some(o) => {
                let stored = o.instance_ts();
                if stored == ts1 {
                    Gate::Apply
                } else if is_newer(stored, ts1) {
                    // A *newer* instance stamp does not overwrite -- it defers.
                    Gate::Queue
                } else {
                    Gate::Old
                }
            }
        }
    }

    /// `CObjectMaint::QueueBlobForObject`: name `id` as the blob's list, and — when the
    /// client has no object for `id` at all — enter it in the stub table so §3.18's
    /// sweep asks for it (a *known* object with a newer instance stamp is not a stub).
    /// **Item UQ2** — the blob itself is the caller's to append ([`Self::queued_on`]).
    fn queue(&mut self, id: u32) {
        self.queued_on = Some(id);
        if !self.objects.contains_key(&id) {
            self.stub(id);
        }
    }

    // --- the mutations (§3.2/§3.3/§3.4) ---------------------------------------------

    /// §3.2's four steps. The second — a UI notice to the parent's weenie object when
    /// it gains a visible child — is DERIVED from decompilation only and has no wire
    /// consequence (§5), so it is not modelled.
    fn do_parent_event(
        &mut self,
        child: u32,
        parent: u32,
        location_id: u32,
        placement_id: u32,
        ts2: u16,
    ) -> bool {
        if !self.stamp(child, ts::POSITION, ts2) {
            return false;
        }
        self.set_parent(child, parent, location_id);
        // Step 4: `SetPlacementFrame` -- look the id up in the *child's* own Setup
        // placement-frame table. The lookup is `dat/setup.md` §3.4's, and belongs to
        // whoever draws the model; the model records which frame set is in force.
        if let Some(mut o) = self.objects.get_mut(&child) {
            o.placement_id = Some(placement_id);
        }
        true
    }

    /// §3.3. **The name is misleading and the semantics are narrow**: this is "stop
    /// drawing this object in the world". Nothing about containers, wielders, stacks
    /// or ownership is touched — the logical tree is updated separately by the
    /// ObjectCreate that follows (§3.10).
    fn do_pickup_event(&mut self, id: u32, ts2: u16) -> bool {
        if !self.stamp(id, ts::POSITION, ts2) {
            return false;
        }
        self.unset_parent(id);
        self.leave_world(id);
        true
    }

    /// §3.4. The state word **replaces**, it does not merge.
    fn do_set_state(&mut self, id: u32, state: u32, ts2: u16) -> bool {
        if !self.stamp(id, ts::STATE, ts2) {
            return false;
        }
        // §8.1.1's FIRST carrier: `0xF74B SetState`. The state word replaces; the
        // directory holds no teleport latch (item ARRIVE2 R17: the dead
        // `waiting_for_teleport` field is retired — the arrival gate lives in
        // `Session`/`PortalSpace`, not here).
        self.write_state(id, state, false);
        true
    }

    /// `CPhysicsObj::set_state` → `set_hidden`, the parts this tree carries
    /// (`world/portalspace.md` §8.1.2, `world/inventory.md` §3.8 step 4).
    ///
    /// `set_state` does **not** compare: it builds a CHANGED mask (`xor` of old and
    /// new), stores the incoming word, and dispatches per changed bit. `set_hidden`
    /// runs **only when `HIDDEN_PS` itself changed**, so a server that re-sends the
    /// same word does nothing at all, and a change to any other bit (`set_nodraw`
    /// included) never reaches a child.
    ///
    /// Of `set_hidden`'s five steps the tree owns three: the bit in the object's own
    /// word (step 1), `NODRAW_PS` on every child (step 3) — a wielded weapon
    /// disappears with the body, and the arriving character is HIDDEN until its
    /// un-bubble `SetState`, so an item attached by the login creates is NODRAW from
    /// birth and only this walk ever draws it — and the collision swap (step 4).
    /// Step 2 (the `PhysicsScript` off the object's `PhysicsScriptTable`) and step 5
    /// (`CObjCell::hide_object`) leave here as a [`InventoryModel::take_hidden_changes`]
    /// entry, because neither the DAT nor the cell belongs to this crate.
    fn write_state(&mut self, id: u32, state: u32, from_create: bool) {
        let Some(mut o) = self.objects.get_mut(&id) else {
            return;
        };
        let changed = o.state ^ state;
        o.state = state;
        if changed != 0 {
            self.state_changes.push(id);
        }
        if changed & HIDDEN_PS == 0 {
            return;
        }
        let hidden = state & HIDDEN_PS != 0;
        // Step 4, written on top of the word the server just sent — a bubbly
        // character is intangible. IN: clear `REPORT_COLLISIONS_PS`, set
        // `IGNORE_COLLISIONS_PS`. OUT: clear `IGNORE_COLLISIONS_PS` and re-arm
        // `REPORT_COLLISIONS_PS` **only if it is still clear** — which is why the
        // guard is not dead code: the incoming word may have set it itself.
        // The `report_collision_end` / `report_collision_start` calls §8.1.2 pairs
        // with the two bits run on the object's physics BODY, which holds the
        // collision table they walk (`physics/collision.md` §3.7.1; item TOUCH1):
        // the notice below carries the incoming word so the body can take step 4
        // in retail's order — the end sweep BEFORE the clear, the start sweep
        // inside the re-arm arm.
        if hidden {
            o.state &= !REPORT_COLLISIONS_PS;
            o.state |= IGNORE_COLLISIONS_PS;
        } else {
            o.state &= !IGNORE_COLLISIONS_PS;
            if o.state & REPORT_COLLISIONS_PS == 0 {
                o.state |= REPORT_COLLISIONS_PS;
            }
        }
        let kids: Vec<u32> = o.children.iter().map(|c| c.id).collect();
        drop(o);
        for k in kids {
            if let Some(mut c) = self.objects.get_mut(&k) {
                if hidden {
                    c.state |= NODRAW_PS;
                } else {
                    c.state &= !NODRAW_PS;
                }
            }
        }
        self.hidden_changes.push((id, hidden, from_create, state));
    }

    /// `SmartBox::UpdateVisualDesc` (`messages-inbound.md` §3.7.9) — the second
    /// gate, on a stamp nothing else in this family uses.
    ///
    /// **Strictly newer, and equal is REFUSED**, which is the opposite of the
    /// dispatch gate one step above: a server that re-sends the same `OBJDESC_TS`
    /// changes nothing. On accept the stamp is stored **first**, then the change
    /// is recorded — which is what [`InventoryModel::stamp`] already does.
    ///
    /// The only other object state §3.7.9 says this message touches is that one
    /// `u16`: no position, no physics state, no weenie fields, no motion. The
    /// visible change is entirely inside the part array, and it lands through
    /// [`InventoryModel::take_obj_desc_changes`].
    fn do_obj_desc_event(&mut self, id: u32, desc: &ObjDesc, ts2: u16) -> bool {
        if !self.stamp(id, ts::OBJDESC, ts2) {
            return false;
        }
        self.obj_desc_changes.push((id, desc.clone()));
        true
    }

    /// `SmartBox::DoVectorUpdate` (§3.7.10).
    ///
    /// **The stamp is written before the veto.** `VECTOR_TS` is stored at +0x37
    /// and the object is only then compared against the player at +0x3E, so an
    /// update that is about to be thrown away still advances the clock — a client
    /// that stamps late accepts a later duplicate retail rejects.
    ///
    /// For the local player the apply is then skipped entirely while
    /// `autonomy_level == 2` (`CommandInterpreter::UsePositionFromServer`), which
    /// is every frame of normal play. The `bool` is "did anything change",
    /// so a vetoed update reports `false` while having moved the clock.
    fn do_vector_update(&mut self, id: u32, velocity: [f32; 3], omega: [f32; 3], ts2: u16) -> bool {
        if !self.stamp(id, ts::VECTOR, ts2) {
            return false;
        }
        if id == self.player && self.player != 0 && self.autonomy_level == AUTONOMY_DEFAULT {
            return false;
        }
        let Some(mut o) = self.objects.get_mut(&id) else {
            return false;
        };
        // Item RJ1: the accepted update goes to the physics body's apply
        // (`take_vector_updates`) whether or not this record's copy changes.
        self.vector_updates.push((id, velocity, omega));
        // `set_velocity(v, 1)` then `set_omega(w, 1)`, in that order and nothing
        // else; the trailing `1` is ignored by both bodies. `set_velocity` stores
        // only if the vector actually differs and clamps the result to
        // `max_velocity` by normalising and scaling; `set_omega` is a bare
        // three-dword store.
        let capped = cap_velocity(velocity);
        let mut mutated = false;
        if o.velocity != capped {
            o.velocity = capped;
            mutated = true;
        }
        if o.omega != omega {
            o.omega = omega;
            mutated = true;
        }
        mutated
    }

    /// Every re-dress this model has accepted since the last call, in arrival
    /// order, and it **empties the queue** — the caller owns the descriptors from
    /// here (§3.7.9's apply is `dat/clothing.md` §3.7's, over whatever the caller
    /// holds as the object's current `ObjDesc`).
    pub fn take_obj_desc_changes(&mut self) -> Vec<(u32, ObjDesc)> {
        std::mem::take(&mut self.obj_desc_changes)
    }

    /// **Item RJ1** — every `0xF74E` this model accepted since the last call
    /// (§3.7.10: both gates passed, the player veto not taken), `(gid, velocity,
    /// omega)` unclamped and in arrival order; it **empties the queue**. The
    /// caller runs the apply on the object's physics body. Drain after
    /// [`InventoryModel::apply`].
    pub fn take_vector_updates(&mut self) -> Vec<(u32, [f32; 3], [f32; 3])> {
        std::mem::take(&mut self.vector_updates)
    }

    /// Every `HIDDEN_PS` transition this model has dispatched since the last call,
    /// in order, as `(gid, hidden)` — and it **empties the queue**
    /// (`world/portalspace.md` §8.1.2). Both of §8.1.1's carriers reach it: the
    /// create's `PhysicsDesc.state` through `apply_full` and `0xF74B SetState`
    /// through `do_set_state`, which is exactly retail's closure — a character who
    /// portals in from beyond your radius is created hidden and never sends a
    /// `SetState` at all.
    pub fn take_hidden_changes(&mut self) -> Vec<(u32, bool, bool, u32)> {
        std::mem::take(&mut self.hidden_changes)
    }

    /// **Item PD1** — the objects whose state word changed since the last call, oldest
    /// first (both carriers: `0xF74B SetState` and a create's / `0xF7DB`'s PhysicsDesc).
    pub fn take_state_changes(&mut self) -> Vec<u32> {
        std::mem::take(&mut self.state_changes)
    }

    /// §3.10: the ids to send `0xF6EA ForceObjdesc` for because a notify-flagged
    /// descriptor tried to move them while their resend latch was clear — the same
    /// bare request [`InventoryModel::use_time`]'s stub sweep asks the caller to send.
    pub fn take_force_resends(&mut self) -> Vec<u32> {
        std::mem::take(&mut self.force_resends)
    }

    /// Every object the descriptor path moved through `ServerSaysMoveItem` with
    /// notify set (§3.10; `ui/panels.md` §6.22.9's `SetWeenieDesc` producer), in
    /// order — the notice `RecvNotice_ServerSaysMoveItem` listeners hear.
    pub fn take_move_notices(&mut self) -> Vec<(u32, u32, bool)> {
        std::mem::take(&mut self.move_notices)
    }

    /// Every weapon-slot writer event since the last call, in order (`ui/panels.md`
    /// §6.11.2.1: the move notice `0x186A8` and `RemakeCharacterInventory`).
    pub fn take_slot_events(&mut self) -> Vec<SlotEvent> {
        std::mem::take(&mut self.slot_events)
    }

    /// `gmInventoryUI::RecvNotice_SetDisplayInventory` → `RemakeCharacterInventory`
    /// (§6.11.2.1), raised by the caller's `SendLoginCompleteNotification`.
    pub fn remake_character_inventory(&mut self) {
        self.slot_events.push(SlotEvent::Remake);
    }

    /// The move notice's eight fields, as the slot reads them: `old` is the weenie
    /// before the move.
    fn push_slot_move(&mut self, item: u32, old: WeenieDesc, new_wielder: u32, new_location: u32) {
        self.slot_events.push(SlotEvent::Move {
            item,
            old_wielder: old.wielder_id,
            old_location: old.location,
            new_wielder,
            new_location,
            valid_locations: old.valid_locations,
        });
    }

    /// An object's last accepted `0xF74E` linear velocity, already clamped
    /// (§3.7.10). All-zero until one arrives — 1 of the 394,077 captured messages
    /// is all-zero, which is how the server brings an object to a stop.
    pub fn velocity(&self, id: u32) -> [f32; 3] {
        self.objects
            .get(&id)
            .map(|o| o.velocity)
            .unwrap_or([0.0; 3])
    }

    /// An object's last accepted `0xF74E` angular velocity (§3.7.10). Nearly
    /// always zero on the wire: **16** of 394,077 retail messages carry a non-zero
    /// omega and the private partition has none at all in 301.
    pub fn omega(&self, id: u32) -> [f32; 3] {
        self.objects.get(&id).map(|o| o.omega).unwrap_or([0.0; 3])
    }

    /// `CommandInterpreter::autonomy_level` — see the field. The only writer an
    /// `AutonomyLevel 0xF752` sender would use.
    pub fn autonomy_level(&self) -> u32 {
        self.autonomy_level
    }
    pub fn set_autonomy_level(&mut self, level: u32) {
        self.autonomy_level = level;
    }

    /// The per-kind gate inside every `Do*`: a plain `is_newer`, so **equal is a
    /// no-op** — unlike the dispatch gate, where equal is the only case that acts.
    fn stamp(&mut self, id: u32, slot: usize, ts: u16) -> bool {
        match self.objects.get_mut(&id) {
            None => false,
            Some(mut o) => {
                if !is_newer(o.update_times[slot], ts) {
                    return false;
                }
                o.update_times[slot] = ts;
                true
            }
        }
    }

    // --- the physical tree (§3.8) ---------------------------------------------------

    /// `CPhysicsObj::set_parent`. Returns false when the attach failed silently
    /// because the parent's Setup has no such holding location — retail ignores the
    /// return and leaves the child unparented, and so does every caller here.
    ///
    /// **One deliberate reordering.** Retail runs `add_child` *before* the child's own
    /// `unset_parent`; this runs the detach first. The two differ only when the new
    /// parent is also the old one, where retail's order removes the link it has just
    /// inserted. The corpus holds 2 re-parents in total (§6), and doing the detach
    /// first keeps the tree consistent through them.
    fn set_parent(&mut self, child: u32, parent: u32, location_id: u32) -> bool {
        if !self.objects.contains_key(&parent) || !self.objects.contains_key(&child) {
            return false;
        }
        let setup = self.setups.get(&parent).copied();
        if let Some(resolves) = &self.accept_holding_location {
            if !resolves(setup, location_id) {
                return false;
            }
        }
        match self.objects.get(&child).and_then(|c| c.parent) {
            Some(prev) if prev != parent => self.reparents += 1,
            Some(_) => self.reattaches += 1,
            None => {}
        }
        // Step 2: an attach is always a move.
        self.unset_parent(child);
        self.leave_world(child);

        // Step 1: the parent's CHILDLIST, one entry per child.
        if let Some(mut p) = self.objects.get_mut(&parent) {
            if let Some(i) = p.child_index(child) {
                p.children[i].location_id = location_id;
            } else {
                p.children.push(ChildLink {
                    id: child,
                    location_id,
                });
            }
        }
        // Step 3: the link, and the child follows the parent into its cell.
        let (pcell, pin, phidden) = {
            let p = self.objects.get(&parent).expect("checked");
            (p.cell, p.in_world, p.state & HIDDEN_PS != 0)
        };
        let mut c = self.objects.get_mut(&child).expect("checked");
        c.parent = Some(parent);
        if pin {
            c.cell = pcell;
            c.in_world = true;
        }
        // Step 4: invisibility is inherited on attach -- a client that skips this
        // leaves a floating sword behind a hidden wielder.
        if phidden {
            c.state |= NODRAW_PS;
        }
        true
    }

    /// `CPhysicsObj::unset_parent`, including the exact inverse of §3.8 step 4.
    ///
    /// Retail also "clears the child's transient states and restamps its update time";
    /// the spec names neither the state set nor the stamp slot, so neither is guessed
    /// here (§4's rule: an honest gap beats a plausible invention).
    fn unset_parent(&mut self, child: u32) {
        let old = match self.objects.get(&child).and_then(|o| o.parent) {
            Some(p) => p,
            None => return,
        };
        let was_hidden = self
            .objects
            .get(&old)
            .is_some_and(|p| p.state & HIDDEN_PS != 0);
        if let Some(mut p) = self.objects.get_mut(&old) {
            p.children.retain(|c| c.id != child);
        }
        if let Some(mut c) = self.objects.get_mut(&child) {
            c.parent = None;
            if was_hidden {
                c.state &= !NODRAW_PS;
            }
        }
    }

    /// `CPhysicsObj::unparent_children` — what `SetChildren` does before applying a
    /// `CHILDREN` list (§3.9), because that list is **authoritative and complete**.
    fn unparent_children(&mut self, parent: u32) {
        let kids: Vec<u32> = self
            .objects
            .get(&parent)
            .map(|p| p.children.iter().map(|c| c.id).collect())
            .unwrap_or_default();
        for k in kids {
            self.unset_parent(k);
        }
    }

    /// `CPhysicsObj::leave_world` — out of its cell and out of the visible set.
    fn leave_world(&mut self, id: u32) {
        if let Some(mut o) = self.objects.get_mut(&id) {
            o.cell = 0;
            o.in_world = false;
        }
    }

    /// **Item OM1** — `ACCObjectMaint::DeleteObject` for an id the CLIENT retires:
    /// the maintenance sweep's due-object drain through vtable `+0x1C`
    /// (`world/objects.md` §3.8.1), the same body the server's `ObjectDelete`
    /// reaches — no stamp gate (the id is the client's own queue entry). The
    /// removal notice is skipped: `Remove` does not run for "an object queued for
    /// destruction and not moved since" (`net/messages-outbound.md` §3.7.4.3).
    /// Idempotent: an id already gone is nothing to do.
    pub fn delete_object(&mut self, id: u32) {
        self.destroy(id);
    }

    /// **Item LC2** — `ACCWeenieObject::Remove` → `ServerSaysMoveItem(0, 0, 0, 0,
    /// 1)` (§3.7.4.3's rebuild row): out of the old container's list, the
    /// placement triple cleared (step 3's player-wield clear included), and the
    /// notice with new container 0.
    fn remove_weenie(&mut self, gid: u32) {
        let Some(old) = self.objects.get(&gid).map(|o| o.weenie) else {
            return;
        };
        if old.container_id != 0 {
            self.remove_from_container(old.container_id, gid);
        }
        if let Some(mut o) = self.objects.get_mut(&gid) {
            o.weenie.container_id = 0;
            o.weenie.wielder_id = 0;
            o.weenie.location = 0;
            o.player_wielded = false;
        }
        self.set_player_wield_location(gid, 0, 0);
        let owned = self.owned_by_player(gid);
        self.move_notices.push((gid, 0, owned));
        self.push_slot_move(gid, old, 0, 0);
    }

    /// `SmartBox::HandleDeleteObject`'s mutation (§3.5). The spec specifies this
    /// message's wire form and its gate; the destruction itself is what §6's tree walk
    /// needs — detach both ways, leave the world, and leave no dangling list entry.
    fn destroy(&mut self, id: u32) {
        self.unset_parent(id);
        self.unparent_children(id);
        let container = self.objects.get(&id).map_or(0, |o| o.weenie.container_id);
        if container != 0 {
            self.remove_from_container(container, id);
        }
        // Anything this object contained loses its home; the server sends its own
        // create/delete for each, so nothing is invented on their behalf.
        if let Some(mut o) = self.objects.get_mut(&id) {
            o.items.clear();
            o.containers.clear();
        }
        self.objects.remove(&id);
        // Item BF2: the word goes with the object.
        self.bitfields.remove(&id);
        self.setups.remove(&id);
        self.stubs.remove(&id);
        self.null_weenies.remove(&id);
    }

    // --- creates and updates (§3.9/§3.10) -------------------------------------------

    /// `SmartBox::HandleCreateObject`. `UpdateObject 0xF7DB` is literally the same
    /// function with an "is an update" flag and carries the identical payload (§3.9),
    /// so both arrive here.
    fn handle_create(&mut self, oc: &ObjectCreate, msg: &ObjectMessage) -> Dispatch {
        let gid = oc.gid.0;
        // §3.9 / `messages-inbound.md` §3.7.1: a create naming a parent the client does
        // not know is queued under that parent.
        if let Some((parent, _)) = oc.physics.parent {
            if !self.objects.contains_key(&parent)
                && !self.census_compat.create_ignores_unknown_parent
            {
                self.queue(parent);
                return Dispatch::Queued;
            }
        }

        let inst = oc.physics.timestamps[ts::INSTANCE];
        let route = self.create_route(gid, inst, matches!(msg, ObjectMessage::UpdateObject(_)));
        // Item LC2 (§3.7.4.3): an older-stamp create applies nothing.
        if route == CreateRoute::Old {
            return Dispatch::OldInstance;
        }
        // Item LC2: the rebuild's `DeleteObject` → `ACCWeenieObject::Remove` →
        // `ServerSaysMoveItem(0, 0, 0, 0, 1)` — out of its container's list (so the
        // create below re-files it at slot 0) and one notice with new container 0.
        // The node itself is kept: its lists are the id-hashed `CObjectInventory`,
        // which the delete does not free (§3.7.4.3, `ViewObjectContents`'s row), and
        // the rest of the object's teardown is the session's (U80).
        if route == CreateRoute::Rebuild {
            self.remove_weenie(gid);
        }
        let delta = route == CreateRoute::Delta;

        if delta {
            // §3.9: **an equal-instance create is applied as a delta, through the very
            // same `Do*` routines the events use** -- so `0xF749` and `0xF74A` are not
            // special messages, they are the two branches of a create sent alone.
            self.apply_delta(gid, &oc.physics);
        } else {
            self.apply_full(gid, &oc.physics);
        }
        // §3.10: `SetWeenieDesc` runs on every create and every update; `notify` is
        // set on the delta arm only — the fresh-create path (and a rebuild's
        // create) passes notify = 0.
        self.set_weenie_desc(gid, &oc.weenie, delta);
        Dispatch::Processed { mutated: true }
    }

    fn apply_delta(&mut self, gid: u32, p: &PhysicsDesc) {
        let position_ts = p.timestamps[ts::POSITION];
        match p.parent {
            Some((parent, location_id)) => {
                // On this path the placement id comes from the **`ANIMFRAME_ID`** slot
                // -- the same 32-bit field `ParentEvent` sends as `placement_id`.
                let placement = p.animframe_id.unwrap_or(0);
                self.do_parent_event(gid, parent, location_id, placement, position_ts);
            }
            // §5: a descriptor with no position at all is `objcell_id == 0` -- which is
            // why 1,365 of the 1,366 unattached ready-slot creates are never drawn
            // loose in the world.
            None if p.pos.as_ref().map_or(0, |q| q.objcell_id) == 0 => {
                self.do_pickup_event(gid, position_ts);
            }
            None => {}
        }
        if p.children.is_empty() {
            return;
        }
        self.set_children(gid, &p.children);
    }

    fn apply_full(&mut self, gid: u32, p: &PhysicsDesc) {
        // A re-creation keeps the node so that links pointing *at* it stay valid; the
        // descriptor overwrites everything it carries, and PARENT/CHILDREN below reset
        // the links it speaks about. A field the descriptor omits is left alone —
        // §3.9 gives no rule for discarding one, and inventing one would silently
        // detach objects the server never mentioned.
        // A real create promotes whatever stood in for `gid`: the stub-table
        // entry (§3.18) and, for a container, the null weenie's lists (§3.10) —
        // the items filed there before this create are its contents now.
        self.promote(gid);
        let ahead = self.null_weenies.remove(&gid);
        let mut node = self
            .objects
            .get_or_insert_with(gid, || ObjectNode::new(gid));
        node.created = true;
        if let Some(nw) = ahead {
            for i in nw.items {
                if !node.items.contains(&i) {
                    node.items.push(i);
                }
            }
            for c in nw.containers {
                if !node.containers.contains(&c) {
                    node.containers.push(c);
                }
            }
        }
        drop(node);
        // §3.7.11 row 2: the create's state word goes through the same `DoSetState`.
        // §8.1.1's SECOND carrier — the one an arriving stranger (and the local
        // player's own create) uses.
        self.write_state(gid, p.state, true);
        let mut node = self.objects.get_mut(&gid).expect("inserted above");
        node.update_times = p.timestamps;
        if let Some(pos) = &p.pos {
            node.cell = pos.objcell_id;
            node.in_world = pos.objcell_id != 0;
        }
        // §3.9: `SetPlacementFrameInternal(animframe_id)` — the `PhysicsDesc` ctor zeroes the
        // field, so a create without `ANIMFRAME` installs key 0; this arm builds the object
        // new (fresh, or the replacing arm's re-create), and no placement survives the
        // ObjectDelete before it (`world/objects.md` §3.8.1, A·R381) — item IM1.
        node.placement_id = Some(p.animframe_id.unwrap_or(0));
        drop(node);
        if let Some(s) = p.setup_id {
            self.setups.insert(gid, s);
        }

        if let Some((parent, location_id)) = p.parent {
            let placement = p.animframe_id.unwrap_or(0);
            self.set_parent(gid, parent, location_id);
            if let Some(mut o) = self.objects.get_mut(&gid) {
                o.placement_id = Some(placement);
            }
        }
        if !p.children.is_empty() {
            self.set_children(gid, &p.children);
        }
    }

    /// `CObjectMaint::SetChildren` (§3.9). **`CHILDREN` is authoritative and complete,
    /// not additive**: it drops every current child first, so a create that omits a
    /// child detaches it. An id the client has not seen becomes a stub
    /// (`GetNullObject`) rather than being ignored.
    fn set_children(&mut self, parent: u32, children: &[(u32, u32)]) {
        self.unparent_children(parent);
        for (child, location_id) in children {
            if !self.objects.contains_key(child) {
                self.objects.insert(*child, ObjectNode::stub(*child));
                self.stub(*child);
            }
            self.set_parent(*child, parent, *location_id);
        }
    }

    // --- the logical tree (§3.10/§3.11) ---------------------------------------------

    /// `ACCObjectMaint::SetWeenieDesc` → `ACCWeenieObject::ServerSaysMoveItem`.
    /// `notify` is §3.10's flag: set on §3.9's applied-as-a-delta branch, clear on
    /// a fresh create.
    fn set_weenie_desc(&mut self, gid: u32, pwd: &PublicWeenieDesc, notify: bool) {
        // `PublicWeenieDesc::operator=` copies `_bitfield` whole (§3.14.11 item 4) — the
        // create's word into the one table (item BF2), before the filing below reads it.
        self.bitfields.insert(gid, pwd.bitfield);
        let mut new = WeenieDesc {
            container_id: pwd.container_id.unwrap_or(0),
            wielder_id: pwd.wielder_id.unwrap_or(0),
            location: pwd.location.unwrap_or(0),
            valid_locations: pwd.valid_locations.unwrap_or(0),
            priority: pwd.priority.unwrap_or(0),
            items_capacity: pwd.items_capacity.unwrap_or(0),
            containers_capacity: pwd.containers_capacity.unwrap_or(0),
            stack_size: pwd.stack_size.unwrap_or(0) as u32,
            value: pwd.value.unwrap_or(0),
            max_stack_size: pwd.max_stack_size.unwrap_or(0) as u32,
            useability: pwd.useability.unwrap_or(0),
            combat_use: pwd.combat_use.unwrap_or(0),
            ammo_type: pwd.ammo_type.unwrap_or(0),
            target_type: pwd.target_type.unwrap_or(0),
            effects: pwd.effects.unwrap_or(0),
            structure: pwd.structure.unwrap_or(0) as u32,
            max_structure: pwd.max_structure.unwrap_or(0) as u32,
            material_type: pwd.material_type.unwrap_or(0),
            wcid: pwd.wcid,
            workmanship_centi: (pwd.workmanship.unwrap_or(0.0) * 100.0).round() as u32,
        };
        let old = match self.objects.get(&gid) {
            Some(o) => o.weenie,
            None => return,
        };

        // §3.10's resend latch, on the notify-flagged path only: a latched object's
        // next notify-flagged descriptor clears the latch and applies in full,
        // answer or not; otherwise a placement triple (container, wielder,
        // location) that differs from the stored one sends `0xF6EA ForceObjdesc`
        // for the object, sets the latch, and writes the OLD triple back over the
        // descriptor — the object keeps its old placement for one round trip.
        if notify {
            if let Some(mut o) = self.objects.get_mut(&gid) {
                if o.resend_latch {
                    o.resend_latch = false;
                } else if (new.container_id, new.wielder_id, new.location)
                    != (old.container_id, old.wielder_id, old.location)
                {
                    o.resend_latch = true;
                    self.force_resends.push(gid);
                    new.container_id = old.container_id;
                    new.wielder_id = old.wielder_id;
                    new.location = old.location;
                }
            }
        }

        // §3.10 (CORRECTED 2026-09-04): a container that has not been created yet
        // is NOT a reason to hold the descriptor back — that reading was decompiler
        // field-aliasing. The descriptor applies in full; the item is filed under a
        // null weenie object for the container (step 2 below), and the container's
        // own create inherits the filing. Deferral is §3.9's, for an unknown physics
        // PARENT only, and it happened before this ran.

        // §3.11.1: `SetWeenieDesc` sources the slot from `GetPlaceInItemsList` /
        // `GetPlaceInContainersList` — the moving object's CURRENT index in the
        // container it is joining — and falls back to **0** when the lookup returns
        // −1 (not in that list) or the container has no `CObjectInventory` at all.
        // The lookup runs BEFORE the move, which is why it is taken here rather than
        // after step 1 has emptied the list it reads.
        let place = if new.container_id != 0 {
            self.place_in_container(new.container_id, gid, new.is_container_with(pwd.bitfield))
        } else {
            0
        };
        // §3.11.1: `SetWeenieDesc` falls back to **0** — the FRONT of the list —
        // whenever `GetPlaceInItemsList` / `GetPlaceInContainersList` returns −1,
        // i.e. whenever the arriving object is not already in the list it is
        // joining. That index is the client's own invention, not the server's:
        // it is the one place a descriptor apply can leave the local order
        // disagreeing with the order the server persists, and retail's client
        // has exactly the same hole. Recorded so a gate can SEE it rather than
        // infer it from a relogin (A1 board defect 52).
        if new.container_id != 0
            && !self.is_in_container_list(
                new.container_id,
                gid,
                new.is_container_with(pwd.bitfield),
            )
        {
            self.invented_placements.push((
                gid,
                new.container_id,
                new.is_container_with(pwd.bitfield),
            ));
        }
        // Step 1: leave the old container's list. §3.10 step 1 is UNCONDITIONAL on the
        // container having changed — it removes whenever the object HAD a container,
        // and step 2 re-files it. That is what makes a re-describe order-preserving
        // (out of slot k, back in at min(k, n) — the same slot) instead of a no-op.
        //
        // §3.10 records that `SetWeenieDesc` **skips `ServerSaysMoveItem` entirely**
        // for a create with no container and a wielder that is not the player — the
        // NPC-sword case, which enters no inventory list. Expressing that as an early
        // return here is wrong in one direction: it also skips step 1, so an item that
        // leaves a container keeps a stale back-reference in it and the model can then
        // report the same item in two homes. Since such an item joins no list anyway
        // (steps 2 and 3 below are both no-ops without a container and without the
        // player as wielder), the skip is expressed as "there is nothing to do" rather
        // than as an early exit, and step 1's bookkeeping stays correct.
        // [Found by `inv-state` on real captures: object 0xb81858d5 sat in
        // 0x5009e8bb's items list with a container id of 0.]
        if old.container_id != 0 {
            self.remove_from_container(old.container_id, gid);
        }
        // Step 2: join the new one's, in the list `IsContainer` picks (§3.11).
        if let Some(mut o) = self.objects.get_mut(&gid) {
            o.weenie = new;
            // Step 3: the client tracks wielding only for the local player.
            o.player_wielded = self.player != 0 && new.wielder_id == self.player;
        }
        // §3.14.5c: a wield answered after login is `SetPlayerWieldLocation`, which
        // moves the item to the HEAD of `_invPlacement`.
        self.set_player_wield_location(gid, new.wielder_id, new.location);
        if new.container_id != 0 {
            let as_container = new.is_container_with(pwd.bitfield);
            if self.objects.contains_key(&new.container_id) {
                let mut c = self
                    .objects
                    .get_mut(&new.container_id)
                    .expect("contains_key");
                let list = if as_container {
                    &mut c.containers
                } else {
                    &mut c.items
                };
                add_content(list, gid, place);
                // A capacity change can move an item between the two lists; it has
                // exactly one home either way.
                let other = if as_container {
                    &mut c.items
                } else {
                    &mut c.containers
                };
                other.retain(|x| *x != gid);
            } else {
                // `GetNullWeenieObject`: the container is not created yet — file the
                // item under its stand-in (the login-order case: a character's items
                // can precede the player's own create) and stub the container so
                // §3.18's sweep asks for it if the create never comes.
                let container = new.container_id;
                let nw = self.null_weenies.entry(container).or_default();
                let list = if as_container {
                    &mut nw.containers
                } else {
                    &mut nw.items
                };
                // The same §3.11.1 writer, and the same fallback: a container with
                // no `CObjectInventory` yields place 0, so a bare-filed item goes to
                // the FRONT. A tail append here is the natural implementation and it
                // is the one the law rules out.
                let before = list.len();
                add_content(list, gid, place);
                if list.len() != before {
                    self.filed_ahead += 1;
                }
                let other = if as_container {
                    &mut nw.items
                } else {
                    &mut nw.containers
                };
                other.retain(|x| *x != gid);
                self.stub(container);
            }
        }
        // Item LC2 — `SetWeenieDesc`'s three `ServerSaysMoveItem` windows each
        // push a LITERAL broadcast 1 (`net/messages-outbound.md` §3.7.4.3,
        // A·R252; `ui/panels.md` §6.22.9's old "a fresh create does not" is the
        // resolved CONTRADICTION): a container word ≠ 0, or the local player as
        // wielder, always calls; otherwise only when `notify` is set. A fresh
        // create of a contained item DOES fire the notice.
        let player_wields = self.player != 0 && new.wielder_id == self.player;
        if new.container_id != 0 || player_wields || notify {
            let owned = self.owned_by_player(gid);
            self.move_notices.push((gid, new.container_id, owned));
            let old = WeenieDesc {
                valid_locations: new.valid_locations,
                ..old
            };
            self.push_slot_move(gid, old, new.wielder_id, new.location);
        }
        // `ACCWeenieObject::DeclareValid` — the LAST instruction of
        // `SetWeenieDesc` before the epilogue, so every path through this body
        // reaches it, including the one that files nothing at all
        // (`ui/panels.md` §6.21.6). By now the object is in its container's
        // list, which is the ordering the section insists on.
        self.declare_valid(gid, pwd.wcid, new.stack_size);
        self.slot_events
            .push(SlotEvent::AttributesChanged { object: gid });
        // `DeclareValid`'s `ItemAttributesChanged(obj, 1)`: on the PLAYER's own object
        // the paper doll runs `RemakeCharacterInventory` (§6.11.2.1).
        if self.player != 0 && gid == self.player {
            self.slot_events.push(SlotEvent::Remake);
        }
    }

    // --- §3.8: the inbound `CM_Inventory` answers -----------------------------------

    /// Apply one item answer (`messages-inbound.md` §3.8.3).
    ///
    /// **Every one of these touches the logical tree only.** None of them moves the
    /// physical tree — that is what `0xF749 ParentEvent` / `0xF74A PickupEvent` on
    /// queue 10 are for, and the two arrive independently. A wield answer therefore
    /// does *not* make the item a model child; the ParentEvent that follows does.
    pub fn apply_answer(&mut self, m: &AnswerMessage) -> AnswerOutcome {
        match &m.answer {
            // §3.8.3's table, row by row: each answer supplies four arguments to
            // `ServerSaysMoveItem`, and the zeros are as load-bearing as the values —
            // a wield **clears** the container and a container move **clears** the
            // wield. They are not independent fields on this path.
            ItemAnswer::ServerSaysContainId {
                item,
                container,
                placement,
                container_properties,
            } => {
                if self.objects.contains_key(item) {
                    self.server_says_move_item(*item, *container, *placement, 0, 0);
                    AnswerOutcome::Applied
                } else {
                    // The fallback: the case looks the *item* up first, and only when
                    // the client has never seen it does it look up the **container**
                    // and file the bare id into one of its two lists at `placement`.
                    self.server_says_contain_id(
                        *item,
                        *container,
                        *placement,
                        *container_properties,
                    )
                }
            }
            ItemAnswer::WieldObject { item, location } => {
                if !self.objects.contains_key(item) {
                    return AnswerOutcome::UnknownObject;
                }
                let player = self.player;
                self.server_says_move_item(*item, 0, 0, player, *location);
                AnswerOutcome::Applied
            }
            ItemAnswer::PutObjectIn3D { object } => {
                if !self.objects.contains_key(object) {
                    return AnswerOutcome::UnknownObject;
                }
                self.server_says_move_item(*object, 0, 0, 0, 0);
                AnswerOutcome::Applied
            }
            ItemAnswer::RemoveObject { object } => {
                // Unlike the other rows this one runs even for an object the client
                // has no node for. §3.8.3's fallback in `0x0022` files a **bare id**
                // into a container list without creating anything — a split-off stack
                // arrives exactly that way — and if `RemoveObject` skipped those, the
                // id would sit in the list forever with nothing behind it, and the
                // client would go on believing it holds an object the server destroyed.
                let known = self.objects.contains_key(object);
                self.server_says_remove(*object);
                if known {
                    AnswerOutcome::Applied
                } else {
                    AnswerOutcome::FiledByIdOnly
                }
            }
            ItemAnswer::ViewContents {
                container,
                contents,
            } => {
                // `ACCObjectMaint::ViewObjectContents` is the one body the login blob and
                // `0x0196` share (§3.11.1 writer 1, messages-inbound §3.8.3): a container the
                // client has not been told about yet is filed on its null-weenie stand-in
                // (§3.10), never dropped. Dropping it lost a side pack's server order when its
                // contents reached the client before its own `0xF745`: the pack was then
                // built by creates alone, each to the front — reverse arrival order.
                if !self.objects.contains_key(container) {
                    self.contents_on_stand_in += 1;
                }
                self.view_object_contents(*container, &contents.items);
                AnswerOutcome::Applied
            }
            ItemAnswer::SetStackSize {
                sequence,
                object,
                stack_size,
                value,
            } => self.update_stack_size(*object, *sequence, *stack_size, *value),
            ItemAnswer::CloseGroundContainer { container } => {
                // §3.8.3: the container's `CObjectInventory` is dropped entirely. The
                // open-ground-object *handle* is UI state and stays the caller's.
                match self.objects.get_mut(container) {
                    None => AnswerOutcome::UnknownObject,
                    Some(mut c) => {
                        c.items.clear();
                        c.containers.clear();
                        AnswerOutcome::Applied
                    }
                }
            }
            // §3.8.2: the refusal changes no state — it clears the send gate and
            // produces a sentence. Which request it refers to is the gate's business
            // (§3.8.4 point 3), not the tree's.
            ItemAnswer::ServerSaveFailed { .. } => AnswerOutcome::Refusal,
            // §3.8.7: the three that delegate. `UseDone` moves a UI busy counter,
            // `SalvageOperationsResult` reports what a salvage produced (its inventory
            // effects ride `0x0024`/`0x0197`), and `TransientString` is a chat line.
            ItemAnswer::UseDone { .. }
            | ItemAnswer::SalvageOperationsResult { .. }
            | ItemAnswer::TransientString { .. } => AnswerOutcome::NoMutation,
        }
    }

    /// `ACCWeenieObject::ServerSaysMoveItem(container, placement, wielder, location)`
    /// (§3.8.3) — the workhorse behind four of the answers.
    ///
    /// Note how little this shares with [`InventoryModel::set_weenie_desc`], which
    /// reaches the same client function from a *descriptor*: this path is told the
    /// four values outright and never defers, because the answer is the server's
    /// statement about an item the client already has.
    fn server_says_move_item(
        &mut self,
        item: u32,
        container: u32,
        placement: u32,
        wielder: u32,
        location: u32,
    ) {
        let Some(old) = self.objects.get(&item).map(|o| o.weenie) else {
            return;
        };
        // 1. leave the old container's list. §3.10 step 1 asks only whether the
        //    object HAD a container, never whether the container CHANGED — and that
        //    is the whole of the drop-onto-an-occupied-slot gesture: a `0x0022` that
        //    names the container the item is already in takes it out and step 2 puts
        //    it back at `placement`, shifting everything from that index down. Gating
        //    the removal on a changed container makes an in-place move a no-op, so the
        //    item appears to ignore the slot it was dropped on.
        if old.container_id != 0 {
            self.remove_from_container(old.container_id, item);
        }
        let player = self.player;
        // Item BF2: `IsContainer`'s word, off the one table.
        let word = self.bitfield(item).unwrap_or(0);
        let as_container = {
            let Some(mut o) = self.objects.get_mut(&item) else {
                return;
            };
            // 2. the new container id.
            o.weenie.container_id = container;
            // 3. the client tracks wielding **only** for the local player: set both
            //    when the new wielder is the player, and clear both when the item was
            //    the player's and no longer is.
            if wielder != 0 && wielder == player {
                o.weenie.wielder_id = wielder;
                o.player_wielded = true;
            } else if o.player_wielded {
                o.weenie.wielder_id = 0;
                o.player_wielded = false;
            } else {
                o.weenie.wielder_id = wielder;
            }
            // 4. the coverage mask.
            o.weenie.location = location;
            o.weenie.is_container_with(word)
        };
        // §3.14.5c: the same `SetPlayerWieldLocation` edge, on the answer path.
        self.set_player_wield_location(item, wielder, location);
        // `ServerSaysMoveItem_s` — the notice the paper doll's slot hears (§6.11.2.1).
        self.push_slot_move(item, old, wielder, location);
        // 2 (continued): join the new container's list, in the one `IsContainer` picks
        // (§3.11). `placement` is its slot index.
        if container != 0 {
            let clamped = self.objects.get(&container).and_then(|c| {
                let list = if as_container {
                    &c.containers
                } else {
                    &c.items
                };
                (placement as usize > list.len()).then_some(list.len())
            });
            if let Some(applied) = clamped {
                self.clamped_placements
                    .push((item, container, placement, applied));
            }
            if let Some(mut c) = self.objects.get_mut(&container) {
                let list = if as_container {
                    &mut c.containers
                } else {
                    &mut c.items
                };
                add_content(list, item, placement as usize);
                let other = if as_container {
                    &mut c.items
                } else {
                    &mut c.containers
                };
                other.retain(|x| *x != item);
            }
        }
    }

    /// `ACCWeenieObject::ServerSaysContainID(iid, slot, container_word)` — `0x0022`'s
    /// **fallback**, taken only when the client has never seen the item (§3.8.3).
    /// The container word routes it: zero into `_itemsList`, anything else into
    /// `_containersList` (`types/enums.md` §5.4).
    fn server_says_contain_id(
        &mut self,
        item: u32,
        container: u32,
        placement: u32,
        container_properties: u32,
    ) -> AnswerOutcome {
        let Some(mut c) = self.objects.get_mut(&container) else {
            return AnswerOutcome::UnknownObject;
        };
        let list = if container_properties != 0 {
            &mut c.containers
        } else {
            &mut c.items
        };
        let clamped = (placement as usize > list.len()).then_some(list.len());
        add_content(list, item, placement as usize);
        if let Some(applied) = clamped {
            self.clamped_placements
                .push((item, container, placement, applied));
        }
        AnswerOutcome::FiledByIdOnly
    }

    /// `ACCWeenieObject::ServerSaysRemove` (§3.8.3).
    ///
    /// It runs `ServerSaysMoveItem(0,0,0,0)` first, then `AddContentsToDestructionQueue`
    /// walks **both** of the object's id lists and queues every child for destruction,
    /// the object itself last (item OL1): the ids go to [`Self::take_destruction_queue`]
    /// for `CObjectMaint`'s queue, and nothing is destroyed here — the delete comes when
    /// each is due (`world/objects.md` §3.8.1).
    fn server_says_remove(&mut self, object: u32) {
        self.server_says_move_item(object, 0, 0, 0, 0);
        // …and scrub the id out of every container list, which is the only place a
        // bare-filed id lives (see the caller).
        let holders: Vec<u32> = self
            .objects
            .values()
            .filter(|n| n.items.contains(&object) || n.containers.contains(&object))
            .map(|n| n.id)
            .collect();
        for h in holders {
            self.remove_from_container(h, object);
        }
        // `AddContentsToDestructionQueue`: both of the object's id lists, every child,
        // then the object itself. An id with no weenie behind it (a bare-filed one) has
        // nothing to queue.
        if let Some(o) = self.objects.get(&object) {
            let children: Vec<u32> = o.items.iter().chain(o.containers.iter()).copied().collect();
            self.destruction_queued.extend(children);
            self.destruction_queued.push(object);
        }
    }

    /// `CPlayerSystem::Handle_PlayerDescription` @0x1636A0's inventory edge
    /// (§3.11.1, A·R16) — **the player's own pack order is the login blob's list,
    /// verbatim**.
    ///
    /// The `0x0013` body's `PackableList<ContentProfile>` goes straight to
    /// `ViewObjectContents(player, …)` — writer 1, clear + tail-append in wire order —
    /// and only then does the trailing `PackableList<InventoryPlacement>` reach
    /// `UpdateObjectInventory`, which assigns `_invPlacement` and touches no id list.
    ///
    /// This is what makes "our order is correct" a statement about **this** client
    /// rather than about the server's create order happening to coincide: without it
    /// the pack is whatever the `0xF745` creates and `0x0022` re-describes left behind,
    /// and §3.11.1's third writer puts a create the client has no list entry for at the
    /// **front** — so a pack populated purely by creates ends up in reverse arrival
    /// order.
    /// `contents` is the blob's `{iid, container_properties}` pairs in **wire
    /// order** — the pair, not the carrier type, because the login blob's
    /// `ContentProfile` and `0x0196`'s are two decodes of the same two fields
    /// in two crates.
    /// Returns `true` when the list was actually filed — `false` means the client
    /// had no node for the player yet, which would silently drop the whole order.
    pub fn handle_player_description(
        &mut self,
        player: u32,
        contents: impl IntoIterator<Item = (u32, u32)>,
    ) -> bool {
        self.file_contents(player, contents);
        self.login_contents_filed += 1;
        true
    }

    /// The login `0x0013` blob's trailing `PackableList<InventoryPlacement>`
    /// (`world/inventory.md` §3.14.5c) — `UpdateObjectInventory` assigns
    /// `_invPlacement` outright, and the unpack is `InsertTail`, so this is the
    /// wire order verbatim, **oldest first**.
    ///
    /// It touches no id list: the pack order is [`handle_player_description`]'s
    /// job and the two lists are independent (A·R16).
    pub fn handle_player_placements(&mut self, placements: impl IntoIterator<Item = u32>) {
        self.player_placements = placements.into_iter().collect();
    }

    /// `ACCWeenieObject::SetPlayerWieldLocation` (§3.14.5c) — **remove the item's
    /// old entry, then `InsertPos(list, 0, …)` the new one at the head**, so the
    /// most recently wielded qualifying item is the one `GetObjectAtLocation`
    /// names.
    ///
    /// Only the PLAYER's own list exists in this client (§3.10 step 3: wielding is
    /// tracked for the local player and nobody else), so a wield by anyone else
    /// just removes. An entry whose `loc_` is 0 can never satisfy
    /// `GetObjectAtLocation`'s `mask & loc` test, so whether retail keeps a
    /// zero-location entry or drops it is unobservable through the one reader —
    /// this drops it, which also keeps the list from growing without bound.
    pub(crate) fn set_player_wield_location(&mut self, item: u32, wielder: u32, location: u32) {
        self.player_placements.retain(|&x| x != item);
        if location != 0 && wielder != 0 && wielder == self.player {
            self.player_placements.insert(0, item);
        }
    }

    /// The player's `_invPlacement`, in list order — head first (§3.14.5c).
    pub fn player_placements(&self) -> &[u32] {
        &self.player_placements
    }

    /// How many times the login blob's content list has been filed, and how many
    /// `0x0196 ViewContents` have replaced the PLAYER's own lists since — the two
    /// numbers that say whether the drawn pack order is still the login blob's.
    pub fn login_contents_filed(&self) -> u32 {
        self.login_contents_filed
    }

    pub fn player_view_contents(&self) -> u32 {
        self.player_view_contents
    }

    /// How many `0x0196` content lists were filed on a stand-in (the container not yet
    /// created) this session.
    pub fn contents_on_stand_in(&self) -> u32 {
        self.contents_on_stand_in
    }

    /// `ACCObjectMaint::ViewObjectContents` (§3.8.3) — **a replacement, not a delta**.
    /// Both id lists are cleared and rebuilt, routing each entry on the same
    /// zero/non-zero container-word test. An empty list is a legal, meaningful
    /// message: the container is empty.
    fn view_object_contents(
        &mut self,
        container: u32,
        contents: &[ac_proto::answers::ContentProfile],
    ) {
        self.file_contents(
            container,
            contents.iter().map(|e| (e.iid, e.container_properties)),
        );
    }

    /// The body both carriers of a content list share: clear both id lists, then
    /// tail-append every `{iid, container_properties}` pair in the order given.
    fn file_contents(&mut self, container: u32, contents: impl IntoIterator<Item = (u32, u32)>) {
        if container == self.player {
            self.player_view_contents += 1;
        }
        // `ACCObjectMaint::ViewObjectContents` works on the container's weenie
        // object, and `CObjectMaint::GetNullObject` stands in for one the client has
        // not been told about yet (§3.10). **Bailing here instead loses the whole
        // order**: at login ACE's `0x0013 PlayerDescription` can reach the client
        // before the player's own `0xF745`, and the pack then ends up in create
        // arrival order rather than the server's — which is the one thing §3.11.1
        // says a client must not do. (Measured on ace-vanilla: the blob filed **zero**
        // times before this.)
        // Item MO1: the lists are built, then written through the node store's one
        // write path (its guard) or the stand-in's — the same clear-and-fill.
        let (mut items, mut containers) = (Vec::new(), Vec::new());
        let mut listed = Vec::new();
        for (iid, container_properties) in contents {
            if container_properties != 0 {
                containers.push(iid);
            } else {
                items.push(iid);
            }
            listed.push(iid);
        }
        match self.objects.get_mut(&container) {
            Some(mut c) => {
                c.items = items;
                c.containers = containers;
            }
            None => {
                let nw = self.null_weenies.entry(container).or_default();
                nw.items = items;
                nw.containers = containers;
            }
        }
        // The entries name items the client may not have created yet; those that it
        // has are told where they now live, so the two directions agree.
        for id in listed {
            if let Some(mut o) = self.objects.get_mut(&id) {
                o.weenie.container_id = container;
            }
        }
    }

    /// `ClientObjMaintSystem::UpdateStackSize` (§3.8.3) — **two filters before the
    /// state changes**, and a message that fails either is dropped *and does not clear
    /// the send gate*.
    ///
    /// 1. the object's `WTimeStamper` must accept the leading `sequence` byte for key
    ///    `0x1000C` (`types/updates.md` §3.5.2's wrapping half-space comparison);
    /// 2. `stack_size` must not exceed `_maxStackSize`.
    fn update_stack_size(
        &mut self,
        object: u32,
        sequence: u8,
        stack_size: u32,
        value: u32,
    ) -> AnswerOutcome {
        let Some(mut o) = self.objects.get_mut(&object) else {
            return AnswerOutcome::UnknownObject;
        };
        // `types/updates.md` §3.5.2: absent ⇒ accept and store; otherwise the byte is a
        // wrapping counter with a half-space window, and an equal stamp is *not* a
        // reject.
        let accept = match o.stack_stamp {
            None => true,
            Some(old) => {
                let d = (i32::from(sequence) - i32::from(old)).abs();
                if d < 0x80 {
                    sequence >= old
                } else {
                    sequence <= old
                }
            }
        };
        if !accept {
            return AnswerOutcome::DroppedStaleSequence;
        }
        o.stack_stamp = Some(sequence);
        // §3.8.3's second filter. `_maxStackSize` of 0 means the client was never told
        // one; retail's own test is a plain compare, so a zero ceiling rejects — which
        // is why the descriptor's field had to be retained rather than defaulted away.
        if stack_size > o.weenie.max_stack_size {
            return AnswerOutcome::DroppedOversizedStack;
        }
        o.weenie.stack_size = stack_size;
        o.weenie.value = value;
        // `ServerSaysSetStackSize` raises `ItemAttributesChanged(object)` (§6.11.8).
        self.slot_events
            .push(SlotEvent::AttributesChanged { object });
        AnswerOutcome::Applied
    }

    /// `IDList::GetPlaceInList` through the two `ACCWeenieObject` placement wrappers
    /// (`GetPlaceInItemsList` / `GetPlaceInContainersList`, §3.11.1) — the object's
    /// current index in the list it is about to join, with the spec's own fallback:
    /// **0** when the lookup answers −1, and 0 when the container has no
    /// `CObjectInventory` for the lookup to walk (an uncreated container's null
    /// weenie).
    /// Filings that took §3.11.1's place-0 fallback on the descriptor path —
    /// `{item, container, into_the_containers_list}`, in the order they
    /// happened. **Every entry is a place where this client chose an index the
    /// server never sent**, which is faithful to retail and is also the only
    /// way a session's local order can drift from the order a relogin brings
    /// back. A gate that sees an order mismatch should read this before
    /// concluding anything about the server.
    pub fn invented_placements(&self) -> &[(u32, u32, bool)] {
        &self.invented_placements
    }

    /// Answer-path filings whose wire `placement` was **out of range** —
    /// `{item, container, the index the server asked for, the index this model
    /// used}`, in the order they happened.
    ///
    /// §3.11.1's `AddContent` honours an in-range index exactly and **appends**
    /// an out-of-range one (`AddAtNum(id, min(place, numIDs), force = 1)`). The
    /// clamp is retail's, and it is also the one place on this path where the
    /// index the server named and the index this model used are not the same
    /// number — so if the two lists disagree only at the tail, this is where to
    /// look before blaming either side.
    pub fn clamped_placements(&self) -> &[(u32, u32, u32, usize)] {
        &self.clamped_placements
    }

    /// Is `id` already in `container`'s list — the `!= -1` half of
    /// `GetPlaceInItemsList` / `GetPlaceInContainersList`.
    fn is_in_container_list(&self, container: u32, id: u32, as_container: bool) -> bool {
        let in_node = self.objects.get(&container).map(|n| {
            let list = if as_container {
                &n.containers
            } else {
                &n.items
            };
            list.contains(&id)
        });
        let in_null = self.null_weenies.get(&container).map(|nw| {
            let list = if as_container {
                &nw.containers
            } else {
                &nw.items
            };
            list.contains(&id)
        });
        in_node.unwrap_or(false) || in_null.unwrap_or(false)
    }

    fn place_in_container(&self, container: u32, id: u32, as_container: bool) -> usize {
        let pick = |n: &ObjectNode| {
            let list = if as_container {
                &n.containers
            } else {
                &n.items
            };
            list.iter().position(|x| *x == id)
        };
        self.objects
            .get(&container)
            .and_then(pick)
            .or_else(|| {
                self.null_weenies.get(&container).and_then(|nw| {
                    let list = if as_container {
                        &nw.containers
                    } else {
                        &nw.items
                    };
                    list.iter().position(|x| *x == id)
                })
            })
            .unwrap_or(0)
    }

    fn remove_from_container(&mut self, container: u32, id: u32) {
        if let Some(mut c) = self.objects.get_mut(&container) {
            c.items.retain(|x| *x != id);
            c.containers.retain(|x| *x != id);
        }
        if let Some(nw) = self.null_weenies.get_mut(&container) {
            nw.items.retain(|x| *x != id);
            nw.containers.retain(|x| *x != id);
        }
    }

    // --- the invariants -------------------------------------------------------------

    /// Walk the whole model and prove it is internally consistent. This is the state
    /// half of §6 `[C]` — the half a byte count cannot reach.
    ///
    /// `Err` is a broken invariant: a parent/child link that does not agree in both
    /// directions, an item in two container lists at once, a duplicate entry, or a
    /// list entry whose object says it lives somewhere else. Cycles are **returned,
    /// not raised**, so the corpus check can census them (§6 says zero).
    pub fn check_consistency(&self) -> Result<Consistency, String> {
        let mut c = Consistency {
            objects: self.objects.len(),
            ..Consistency::default()
        };

        for o in self.objects.values() {
            if !o.created {
                c.stubs += 1;
            }
            match o.parent {
                None => c.roots += 1,
                Some(p) => {
                    let parent = self.objects.get(&p).ok_or_else(|| {
                        format!("{:#010x}'s parent {p:#010x} is not in the table", o.id)
                    })?;
                    let n = parent.children.iter().filter(|k| k.id == o.id).count();
                    if n != 1 {
                        return Err(format!(
                            "{:#010x} says its parent is {p:#010x}, which lists it {n} times",
                            o.id
                        ));
                    }
                }
            }
            for (i, k) in o.children.iter().enumerate() {
                if o.children[..i].iter().any(|x| x.id == k.id) {
                    return Err(format!("{:#010x} lists child {:#010x} twice", o.id, k.id));
                }
                let child = self.objects.get(&k.id).ok_or_else(|| {
                    format!("{:#010x}'s child {:#010x} is not in the table", o.id, k.id)
                })?;
                if child.parent != Some(o.id) {
                    return Err(format!(
                        "{:#010x} lists {:#010x} as a child, but that object's parent is {:?}",
                        o.id, k.id, child.parent
                    ));
                }
            }
            // §3.11: two lists, and an item is in exactly one of them.
            for (list, name) in [(&o.items, "items"), (&o.containers, "containers")] {
                for (i, id) in list.iter().enumerate() {
                    if list[..i].contains(id) {
                        return Err(format!(
                            "{:#010x}'s {name} list holds {id:#010x} twice",
                            o.id
                        ));
                    }
                    // `messages-inbound.md` §3.8.3: `0x0022`'s **fallback** files a bare
                    // id into a container list for an item the client has never been
                    // told about, and nothing else about it is known. That is not a
                    // broken model — it is the state the client is specified to reach,
                    // and a give produces one every time (the recipient's list gains
                    // the id while `0x0024` takes the object out of view). Counted, the
                    // way a `CHILDREN` stub is, rather than raised.
                    let Some(held) = self.objects.get(id) else {
                        c.filed_ids += 1;
                        continue;
                    };
                    if held.weenie.container_id != o.id {
                        return Err(format!(
                            "{:#010x}'s {name} list holds {id:#010x}, whose container is {:#010x}",
                            o.id, held.weenie.container_id
                        ));
                    }
                }
            }
            if let Some(dup) = o.items.iter().find(|i| o.containers.contains(i)) {
                return Err(format!(
                    "{:#010x} holds {dup:#010x} in both of its lists",
                    o.id
                ));
            }
        }

        c.cycles = self.count_cycles();
        Ok(c)
    }

    /// Each object has at most one parent, so the physical tree is a functional graph
    /// and one three-colour pass finds every cycle in it.
    fn count_cycles(&self) -> u64 {
        const UNVISITED: u8 = 0;
        const IN_PROGRESS: u8 = 1;
        const DONE: u8 = 2;
        let mut color: HashMap<u32, u8> = HashMap::with_capacity(self.objects.len());
        let mut cycles = 0u64;
        let mut path: Vec<u32> = Vec::new();
        for start in self.objects.keys().copied() {
            if color.get(&start).copied().unwrap_or(UNVISITED) != UNVISITED {
                continue;
            }
            path.clear();
            let mut cur = start;
            loop {
                match color.get(&cur).copied().unwrap_or(UNVISITED) {
                    IN_PROGRESS => {
                        cycles += 1;
                        break;
                    }
                    DONE => break,
                    _ => {}
                }
                color.insert(cur, IN_PROGRESS);
                path.push(cur);
                match self.objects.get(&cur).and_then(|o| o.parent) {
                    Some(p) if self.objects.contains_key(&p) => cur = p,
                    _ => break,
                }
            }
            for id in path.drain(..) {
                color.insert(id, DONE);
            }
        }
        cycles
    }
}

/// `ACCWeenieObject::AddContent(id, place, force = 1)` @0x18CCE0 — `world/inventory.md`
/// §3.11.1's **writer 2**, and the one law every id-list write in this model obeys.
///
/// Two halves, both load-bearing:
///
/// - **`IsInList` skips.** An object already in the list is not added a second time,
///   which is why the caller's step-1 removal is what actually moves it.
/// - **`AddAtNum(id, min(place, numIDs), force = 1)`.** An in-range index is honoured
///   *exactly* — the entry lands AT it and everything from there down shifts one — and
///   an out-of-range one appends. A plain `push` is the natural implementation and it
///   is wrong for every non-zero placement the server sends.
fn add_content(list: &mut Vec<u32>, id: u32, place: usize) {
    if list.contains(&id) {
        return;
    }
    let at = place.min(list.len());
    list.insert(at, id);
}

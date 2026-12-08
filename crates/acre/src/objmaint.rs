//! `CObjectMaint`'s visibility half — the **lost-cell table**, the
//! **destruction queue** and the arms that feed and drain them (item PH1).
//!
//! `world/objects.md` §3.8.1 [CONFIRMED]: nothing removes an object because
//! the viewer MOVED — but a cell that genuinely leaves the visible set sends
//! each of its unparented, non-static objects through
//! `CPhysicsObj::leave_visibility`: `remove_shadows_from_cells`,
//! `RemoveFromLostCell`, `leave_cell(0)`, `AddObjectToBeDestroyed(gid)`, then
//! `store_position`, `GotoLostCell(cell_id)` and a clear of the simulate bit.
//! `AddObjectToBeDestroyed` schedules the delete at
//! `Timer::cur_time + NONVISIBLE_OBJECT_DESTRUCTION_TIME` (**25.0 s**);
//! `prepare_to_enter_world` → `RemoveObjectToBeDestroyed` cancels it, and
//! `CObjectMaint::UseTime` drains the due ids through `DeleteObject(gid)` —
//! the SAME entry point the server's `ObjectDelete` reaches.
//!
//! Where a crossing sends an object there (`world/crossing.md` §1.4, step 10;
//! `world/cells.md` §3.10(i)):
//!
//! * **a block leaving the 3×3 core** — `notify_change_size` → `release_objs`:
//!   every dynamic in its 64 lcells through `leave_visibility` (and
//!   `CLandBlock::release_all`, which a teleport's full rebuild runs on every
//!   block, is `release_objs` + `release_visible` too);
//! * **an interior cell flushed** — `flush_cells` loop 1 →
//!   `CObjCell::release_objects` → `ReleaseObjCell` → `leave_visibility`;
//! * **a position with no cell** — `SetPositionInternal`'s lost-cell arm
//!   (`quantum.md` §3.6; `cells.md` §3.10(i) point 3: *"A dynamic object's cell
//!   pick also gets NULL … `GotoLostCell(cell id)`. The object is parked in the
//!   lost-cell table, it is not drawn, and it is scheduled for deletion 25 s
//!   later unless its cell becomes available first"*).
//!
//! And where one comes back (`crossing.md` §1.5 step 16, §1.6):
//!
//! * **a block entering the core** — `init_dyn_objs` → 64 ×
//!   `CObjCell::init_objects` → `CObjectMaint::InitObjCell`: *"a hash remove on
//!   the lost-cell table, draining any object parked there for that cell id
//!   through `reenter_visibility`"*;
//! * **every visible interior cell** — `flush_cells` loop 2 → `init_objects`.
//!
//! "Available" is the spec's NULL test: an outdoor cell is available iff its
//! block is resident at FULL detail (`LScape::get_landcell`, §3.10(i) point 1)
//! and an interior cell iff it is in the visible cell table. [`Available`] is
//! that pair; [`ObjectMaint::crossing`] diffs it against the last one it saw,
//! at the crossing that changed it (item FT2b) — the crossing's own event. A
//! position adopted by a write or a step runs [`ObjectMaint::position_written`]
//! (`SetPositionInternal`); nothing tests every object per frame.
//!
//! Nothing here is a cap and nothing is a range: an object leaves on the
//! spec's arms and on no other, and the 25 s is the spec's constant.
//!
//! **Item OBJM4 — the orders** (`world/objects.md` §3.8.1 "The drain's order, and a refused
//! re-entry", A·R485). A lost record is an array in arrival order: `GotoLostCell` appends,
//! `CLostCell::remove_object` swap-removes. A released cell appends its objects in the
//! CELL's own list order — `CObjCell::add_object` appends on entry, `remove_object`
//! swap-removes the leaver — so [`ObjectMaint`] keeps that list per cell too, fed by every
//! adopted position ([`ObjectMaint::change_cell`]). `InitObjCell` takes the record out of
//! the table first and walks it front to back. Inside one crossing: the leaving blocks'
//! releases (cells `0x01`–`0x40`), the entering blocks' drains (block id ascending, cells
//! ascending), then the leaving interior cells' releases and every visible interior cell's
//! drain in the flush table's walk — bucket `id mod 191` ascending, later-inserted first.

use std::cmp::Reverse;
use std::collections::{BTreeSet, HashMap};

/// `HashTable<unsigned long, CEnvCell*>`'s bucket count — `visible_cell_table` and
/// `cell_flush_table` both: 191 buckets, never grown (`world/objects.md` §3.8.1 "The order
/// one flush parks its cells", A·R156; the drain's walk, A·R485).
pub const CELL_TABLE_BUCKETS: u32 = 191;

/// `NONVISIBLE_OBJECT_DESTRUCTION_TIME` — `objects.md` §3.8.1, read back from
/// `.rdata`: an object that left visibility is deleted this long after,
/// unless it re-enters first.
pub const NONVISIBLE_OBJECT_DESTRUCTION_TIME: f64 = 25.0;

/// Which cells are live — the answer `CObjCell::GetVisible` / `LScape::
/// get_landcell` would give (`cells.md` §3.10(i) point 1; `objects.md`
/// §3.8.1's visible cell table).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Available {
    /// Block words resident at full detail — the 3×3 core.
    pub core: BTreeSet<u32>,
    /// Interior cells in the visible cell table.
    pub env: BTreeSet<u32>,
}

impl Available {
    /// Is `cell` live? An outdoor land cell (low word 1..=64) of a core block,
    /// or a visible interior cell. Anything else — a reduced block, an empty
    /// slot, the block id `0xNNNNFFFF`, a flushed interior — is NULL.
    pub fn has(&self, cell: u32) -> bool {
        if ac_types::position::is_outdoor_cell(cell) {
            let low = cell & 0xFFFF;
            (1..=64).contains(&low) && self.core.contains(&(cell >> 16))
        } else {
            self.env.contains(&cell)
        }
    }

    /// Built from the draw side's own residency: `lscape`'s full-detail
    /// blocks, and the interior cells the scene holds visible (the indoor
    /// frame's stab set and the core's building interiors, `crossing.md`
    /// §1.5 — W1).
    pub fn of(lscape: &ac_world::lscape::LScape, env: impl IntoIterator<Item = u32>) -> Available {
        Available {
            core: lscape
                .loaded()
                .filter(|(_, b)| b.detail.is_full())
                .map(|(w, _)| w)
                .collect(),
            env: env.into_iter().collect(),
        }
    }
}

/// What one frame's [`run`] did.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct MaintReport {
    /// Blocks that left the core / entered it since the last pass.
    pub blocks_left: usize,
    pub blocks_entered: usize,
    /// Interior cells that left the visible table / entered it.
    pub env_left: usize,
    pub env_entered: usize,
    /// Objects sent through `leave_visibility` by a released block or cell.
    pub released: Vec<u32>,
    /// Objects parked by `SetPositionInternal`'s lost-cell arm (a position in
    /// a cell that is not live).
    pub no_cell: Vec<u32>,
    /// Objects drained back out of the lost-cell table (`InitObjCell`).
    pub reentered: Vec<u32>,
    /// **Item W1 (PH1)** — lost objects a `0xF748` re-positioned into a live cell:
    /// `SetPositionInternal` → `prepare_to_enter_world`, the cell found on the same
    /// call (`world/objects.md` §3.8.1, A·R381 [P]). Each owes `MoveOrTeleport`'s
    /// gate-3 placement (it has no cell) at the new position.
    pub repositioned: Vec<u32>,
    /// **Item OBJM3** — lost objects whose `0xF748` found its new cell not live: lost again
    /// under it, and `store_position(the requested position)` (`physics/collision.md` §3.10
    /// (3)) — the caller stores the directory's received position on the body, which the
    /// drain's `SetPosition(m_position, 0x11)` later reads.
    pub stored: Vec<u32>,
    /// **Item FT2b** — every object whose position was adopted this frame (a directory
    /// write or a sweep step's cell change), once each in adoption order: the event a
    /// mover's regroup reads.
    pub adopted: Vec<u32>,
    /// Objects whose 25 s ran out this pass — the caller deletes each through
    /// the `ObjectDelete` path (`CObjectMaint::UseTime` → `DeleteObject(gid)`).
    pub destroy: Vec<u32>,
}

/// The per-frame counts the `physics` sub-term line prints beside its
/// milliseconds (item PH1) — what the steady sweep's work is proportional to.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct SweepCounts {
    /// Objects in the session's directory.
    pub directory: usize,
    /// Rows the sweep registered and observed this frame.
    pub swept: usize,
    /// Shadow registrations filed (cells × bodies, the player's included).
    pub registered_cells: usize,
    /// Bodies `Motions` simulates.
    pub tracked: usize,
    /// Bodies `Bodies` integrates.
    pub bodies: usize,
    /// Objects parked in the lost-cell table.
    pub lost: usize,
    /// The player's own step inside the sweep, ms.
    pub player_ms: f64,
}

/// A queue node: a due time and the id it is for (`PQueueArray<double>`'s 16-byte node,
/// `world/objects.md` §3.8.1 A·R543).
#[derive(Debug, Clone, Copy, PartialEq)]
struct Due {
    at: f64,
    gid: u32,
}

/// `object_destruction_queue` — `AC1Legacy::PQueueArray<double>` (`world/objects.md` §3.8.1
/// "The delete order of equal due times", A·R543): a 1-based binary min-heap whose every
/// comparison is a strict `<` on the due time; the gid is never compared. `Insert` climbs
/// while less than its parent; `RemoveMin` hands out node 1 and copies the LAST node into it
/// before `_Heapify(1)`; `_Heapify` takes the left child only when less, then the right only
/// when less than that choice. Equal due times therefore leave in the heap's own order (one
/// lone batch: first in, then newest first) — never by gid.
#[derive(Debug, Default)]
struct DestroyQueue {
    /// Node `i` (1-based) at index `i - 1`.
    nodes: Vec<Due>,
}

impl DestroyQueue {
    fn peek(&self) -> Option<Due> {
        self.nodes.first().copied()
    }

    fn insert(&mut self, d: Due) {
        self.nodes.push(d);
        let mut i = self.nodes.len();
        while i > 1 && self.nodes[i - 1].at < self.nodes[i / 2 - 1].at {
            self.nodes.swap(i - 1, i / 2 - 1);
            i /= 2;
        }
    }

    fn remove_min(&mut self) -> Option<Due> {
        let top = self.peek()?;
        let last = self.nodes.pop().expect("a node");
        if !self.nodes.is_empty() {
            self.nodes[0] = last;
            self.heapify(1);
        }
        Some(top)
    }

    fn heapify(&mut self, mut i: usize) {
        let n = self.nodes.len();
        loop {
            let mut pick = i;
            let (l, r) = (2 * i, 2 * i + 1);
            if l <= n && self.nodes[l - 1].at < self.nodes[i - 1].at {
                pick = l;
            }
            if r <= n && self.nodes[r - 1].at < self.nodes[pick - 1].at {
                pick = r;
            }
            if pick == i {
                return;
            }
            self.nodes.swap(i - 1, pick - 1);
            i = pick;
        }
    }
}

/// `CObjectMaint::UseTime`'s match test (A·R543): a popped node deletes only when its gid's
/// table due time is within this of the node's (a `float` constant, read back).
const DUE_MATCH: f64 = 0.0002;

/// `CObjectMaint`'s lost-cell table and destruction queue.
#[derive(Debug, Default)]
pub struct ObjectMaint {
    /// The lost-cell table: cell id → the objects `GotoLostCell` parked under
    /// it.
    lost: HashMap<u32, Vec<u32>>,
    /// Each lost object's cell id — `RemoveFromLostCell`'s key.
    lost_in: HashMap<u32, u32>,
    /// `object_destruction_queue`: due times. A cancel leaves its entry in the
    /// heap; [`Self::scheduled`] is the truth, and a popped entry that no
    /// longer matches it is skipped.
    queue: DestroyQueue,
    /// gid → its live due time.
    scheduled: HashMap<u32, f64>,
    /// **Item FT2b** — a `ChangePosition` changed the live cells since the last frame's
    /// [`run`]: the crossing's arms are due ([`Self::residency_changed`]). True at birth, so a
    /// new world's first frame takes its residency.
    residency_due: bool,
    /// The availability the last pass saw; `None` before the first.
    seen: Option<Available>,
    /// The children each lost object carried when it left — `AddObjectToBeDestroyed`
    /// *"once more per child"*, and `RemoveObjectToBeDestroyed` *"once per child"*
    /// on the way back (§3.8.1).
    kids_of: HashMap<u32, Vec<u32>>,
    /// Item MO1 — bumped by every change to the lost set (the dynamics snapshot drops a
    /// lost object, `world/objects.md` §3.8.1).
    revision: u64,
    /// **Item OBJM4** — `CObjCell`'s object list per cell (`CObjCell` +0xA0 / +0x9C): the
    /// order the objects ENTERED the cell — `add_object` stores at `num_objects`,
    /// `remove_object` moves the last entry into the leaver's slot (`world/objects.md`
    /// §3.8.1 A·R485). `ReleaseObjCell` copies it from index 0 up.
    cell_objects: HashMap<u32, Vec<u32>>,
    /// Each celled object's cell — `CPhysicsObj::cell`'s id; absent = no cell (lost, refused,
    /// never placed).
    in_cell: HashMap<u32, u32>,
    /// **Item OBJM4** — the crossing at which each visible interior cell was inserted into
    /// `visible_cell_table` (`add_visible_cell` pushes onto the FRONT of bucket `id mod 191`,
    /// so within a bucket the later-inserted cell drains first).
    env_inserted: HashMap<u32, u64>,
    /// How many crossings have changed the residency — the insertion stamp above.
    crossings: u64,
}

/// Parent gid → the objects it holds (`CHILDLIST`: wielded, attached) — the
/// session's inventory tree read by [`run`].
pub type Children = HashMap<u32, Vec<u32>>;

/// **Item OBJM4** — the flush table's walk for a set of interior cells (`world/objects.md`
/// §3.8.1 A·R156 / A·R485): buckets `id mod 191` ascending, each chain front to back — the
/// cell inserted LATER first. `inserted(cell)` is the insertion stamp (a later crossing's
/// cells first; two cells inserted at one crossing keep their id order).
/// [DERIVED — `objects.md` §3.8.1 "A demote pushes onto the FRONT of bucket `id mod 191`": two
/// cells one grab inserts into the same bucket chain in the grab's own walk order, which this
/// client does not hold; they are walked in id order. Wrong → two returning objects standing
/// in two interior cells 191 ids apart, inserted by one crossing, whose stored spots overlap
/// settle the other way round.]
pub fn cell_table_walk(
    cells: impl IntoIterator<Item = u32>,
    inserted: impl Fn(u32) -> u64,
) -> Vec<u32> {
    let mut out: Vec<u32> = cells.into_iter().collect();
    out.sort_by_key(|c| (c % CELL_TABLE_BUCKETS, Reverse(inserted(*c)), *c));
    out
}

impl ObjectMaint {
    pub fn new() -> ObjectMaint {
        ObjectMaint {
            residency_due: true,
            ..ObjectMaint::default()
        }
    }

    /// **Item FT2b** — `CellManager::ChangePosition` changed the live cells (a block left or
    /// entered the core, an interior cell left or entered the visible table, `world/objects.md`
    /// §3.8.1): the next [`run`] takes the residency and runs the crossing's arms.
    pub fn residency_changed(&mut self) {
        self.residency_due = true;
    }

    /// **Item FT2b** — whether the crossing's arms are due, cleared.
    pub fn take_residency_due(&mut self) -> bool {
        std::mem::take(&mut self.residency_due)
    }

    /// **Item FX6 (OL1)** — `CObjectMaint::DestroyObjects` (`SmartBox::Reset`, leaving the
    /// world; `world/objects.md` §3.8.1): the whole lost-cell table freed through its
    /// `delete_contents`. The revision moves on (item MO1). [DERIVED — the destruction
    /// queue's fate under `DestroyObjects` is not read: it goes with the table, so a delete
    /// scheduled in one world never reaches the next.]
    pub fn destroy_objects(&mut self) {
        let revision = self.revision + 1;
        *self = ObjectMaint::new();
        self.revision = revision;
    }

    /// Is `gid` parked in the lost-cell table (not drawn, not simulated, no
    /// shadows)?
    pub fn is_lost(&self, gid: u32) -> bool {
        self.lost_in.contains_key(&gid)
    }

    /// Item MO1 — the lost set's revision.
    pub fn revision(&self) -> u64 {
        self.revision
    }

    pub fn lost_count(&self) -> usize {
        self.lost_in.len()
    }

    /// How many deletes are scheduled.
    pub fn scheduled_count(&self) -> usize {
        self.scheduled.len()
    }

    /// **Item OBJM4 — `CPhysicsObj::change_cell` / `enter_cell` → `CObjCell::add_object`**
    /// (`world/objects.md` §3.8.1 A·R485): `gid` adopted a position in `cell`. The same cell
    /// → nothing; another → `leave_cell` (the swap-remove) then an APPEND at the new cell's
    /// `num_objects`. Called for every placed position: the directory's writes and the
    /// sweep's cell changes ([`run`]), the drain's and a lost object's placement
    /// (`App::reenter_and_file`).
    pub fn change_cell(&mut self, gid: u32, cell: u32) {
        if self.in_cell.get(&gid) == Some(&cell) {
            return;
        }
        self.leave_cell(gid);
        self.cell_objects.entry(cell).or_default().push(gid);
        self.in_cell.insert(gid, cell);
    }

    /// **Item OBJM4 — `CPhysicsObj::leave_cell(0)` → `CObjCell::remove_object`**: the record's
    /// last object moves into `gid`'s slot (the swap-remove). A no-op for an object in no cell.
    pub fn leave_cell(&mut self, gid: u32) {
        if let Some(cell) = self.in_cell.remove(&gid) {
            if let Some(v) = self.cell_objects.get_mut(&cell) {
                if let Some(i) = v.iter().position(|g| *g == gid) {
                    v.swap_remove(i);
                }
                if v.is_empty() {
                    self.cell_objects.remove(&cell);
                }
            }
        }
    }

    /// **Item OBJM4** — the cell `gid` is listed in (`CPhysicsObj::cell`), if any.
    pub fn cell_of(&self, gid: u32) -> Option<u32> {
        self.in_cell.get(&gid).copied()
    }

    /// `CPhysicsObj::leave_visibility` for one object standing in `cell`:
    /// out of its cell's object list (`leave_cell(0)`, item OBJM4), out of any
    /// lost cell it was in, into `cell`'s (an APPEND — `GotoLostCell` stores at
    /// `num_objects`), and its delete scheduled `NONVISIBLE_OBJECT_DESTRUCTION_TIME`
    /// from `now` — *"and once more per child"*: each of `children` is scheduled at the
    /// same time.
    pub fn leave_visibility(&mut self, gid: u32, cell: u32, now: f64, children: &[u32]) {
        self.leave_cell(gid);
        self.remove_from_lost_cell(gid);
        self.lost.entry(cell).or_default().push(gid);
        self.lost_in.insert(gid, cell);
        self.revision += 1;
        let at = now + NONVISIBLE_OBJECT_DESTRUCTION_TIME;
        for g in std::iter::once(gid).chain(children.iter().copied()) {
            self.scheduled.insert(g, at);
            self.queue.insert(Due { at, gid: g });
        }
        if children.is_empty() {
            self.kids_of.remove(&gid);
        } else {
            self.kids_of.insert(gid, children.to_vec());
        }
    }

    /// `CObjectMaint::InitObjCell(cell)`: every object parked under `cell`
    /// comes back (`reenter_visibility`), each scheduled delete cancelled
    /// (`prepare_to_enter_world` → `RemoveObjectToBeDestroyed`). Item OBJM4
    /// (`world/objects.md` §3.8.1 A·R485): the record is taken OUT of the table
    /// first, then walked front to back — index 0, 1, … — so each object's
    /// `RemoveFromLostCell` misses and the array is never swap-edited during the
    /// walk; the caller places and files them in this order (MATCHES).
    pub fn init_obj_cell(&mut self, cell: u32) -> Vec<u32> {
        let back = self.lost.remove(&cell).unwrap_or_default();
        if !back.is_empty() {
            self.revision += 1;
        }
        for g in &back {
            self.lost_in.remove(g);
            self.scheduled.remove(g);
            for k in self.kids_of.remove(g).unwrap_or_default() {
                self.scheduled.remove(&k);
            }
        }
        back
    }

    /// `CObjectMaint::AddObjectToBeDestroyed(gid)` (`world/objects.md` §3.8.1): the delete
    /// scheduled at `now + NONVISIBLE_OBJECT_DESTRUCTION_TIME` and pushed into the queue.
    pub fn add_object_to_be_destroyed(&mut self, gid: u32, now: f64) {
        let at = now + NONVISIBLE_OBJECT_DESTRUCTION_TIME;
        self.scheduled.insert(gid, at);
        self.queue.insert(Due { at, gid });
    }

    /// `CObjectMaint::RemoveObjectToBeDestroyed(gid)`: cancel `gid`'s scheduled delete.
    /// The trade's partner items are pinned this way (`net/messages-inbound.md` §3.17.4,
    /// `ClientTradeSystem::AddPartnerItem`) — item TR1.
    pub fn remove_object_to_be_destroyed(&mut self, gid: u32) {
        self.scheduled.remove(&gid);
    }

    /// **Item W1 (PH1)** — `CPhysicsObj::SetPositionInternal` for a LOST object
    /// (`world/objects.md` §3.8.1, A·R381 [P]): its `cell` is 0, so
    /// `prepare_to_enter_world` runs first — `RemoveFromLostCell` (keyed by the OLD
    /// cell id) and `RemoveObjectToBeDestroyed` for the object and once per child —
    /// then `AdjustPosition` looks for `cell`: **found** → the object is in that cell
    /// on this call (`true`); **not found** → `prepare_to_leave_visibility` (a fresh
    /// 25 s delete), `GotoLostCell(cell)` — lost again, now under the NEW cell id
    /// (`false`).
    pub fn set_position(
        &mut self,
        gid: u32,
        cell: u32,
        avail: &Available,
        now: f64,
        children: &[u32],
    ) -> bool {
        self.remove_from_lost_cell(gid);
        for g in std::iter::once(gid).chain(children.iter().copied()) {
            self.scheduled.remove(&g);
        }
        self.kids_of.remove(&gid);
        if avail.has(cell) {
            return true;
        }
        self.leave_visibility(gid, cell, now, children);
        false
    }

    /// **Item W1 (PU1)** — `CPhysicsObj::leave_world`'s first calls (`world/inventory.md`
    /// §3.3, A·R381 [W]): `RemoveFromLostCell` (a no-op for an object that is not lost)
    /// and `RemoveObjectToBeDestroyed(gid)` — a taken object leaves its lost-cell list
    /// and loses its 25 s delete on the `PickupEvent` itself.
    pub fn leave_world(&mut self, gid: u32) {
        self.leave_cell(gid);
        self.remove_from_lost_cell(gid);
        self.remove_object_to_be_destroyed(gid);
    }

    /// The object is gone by another arm (the server's `ObjectDelete`, a
    /// create replacing its id, the drain below): nothing of it stays here.
    pub fn forget(&mut self, gid: u32) {
        self.leave_cell(gid);
        self.remove_from_lost_cell(gid);
        self.scheduled.remove(&gid);
        self.kids_of.remove(&gid);
    }

    /// `CObjectMaint::UseTime`'s second job: every id whose due time has come,
    /// oldest first. Each leaves the lost-cell table here; the caller deletes
    /// it through `DeleteObject(gid)`.
    pub fn use_time(&mut self, now: f64) -> Vec<u32> {
        let mut out = Vec::new();
        // A·R543: the loop runs while node 1 is due STRICTLY before now — a node due exactly
        // now waits for the next pass; every passed node leaves in this one call.
        while let Some(top) = self.queue.peek() {
            if top.at >= now {
                break;
            }
            self.queue.remove_min();
            if !self
                .scheduled
                .get(&top.gid)
                .is_some_and(|at| (at - top.at).abs() < DUE_MATCH)
            {
                // Cancelled, or re-scheduled — a dead node, dropped.
                continue;
            }
            self.scheduled.remove(&top.gid);
            self.leave_cell(top.gid);
            self.remove_from_lost_cell(top.gid);
            self.kids_of.remove(&top.gid);
            out.push(top.gid);
        }
        out
    }

    fn remove_from_lost_cell(&mut self, gid: u32) {
        if let Some(cell) = self.lost_in.remove(&gid) {
            self.revision += 1;
            if let Some(v) = self.lost.get_mut(&cell) {
                // Item OBJM3 — `CLostCell::remove_object` swap-removes the pointer
                // (`world/objects.md` §3.8.1 "What frees an empty record", A·R381): the
                // record's last object takes the removed one's slot.
                if let Some(i) = v.iter().position(|g| *g == gid) {
                    v.swap_remove(i);
                }
                if v.is_empty() {
                    self.lost.remove(&cell);
                }
            }
        }
    }

    /// **Item FT2b — the crossing's arms** (`world/objects.md` §3.8.1, *The crossing itself*;
    /// `world/crossing.md` §1.4 step 10, §1.5 steps 15–16), run at `CellManager::ChangePosition`
    /// when the residency changed: the cells that LEFT (`release_objs` for each block that left
    /// the core, `flush_cells`' first loop for each interior cell still in the flush table) send
    /// every object standing in one through [`Self::leave_visibility`]; the cells that ENTERED
    /// (`init_dyn_objs` for each block that entered — its 64 land cells — and `flush_cells`'
    /// second loop for EVERY visible interior cell) drain the lost-cell table. Nothing is
    /// drained here: the due ids are [`Self::use_time`]'s, per frame.
    ///
    /// **Item OBJM4 — the orders** (`world/objects.md` §3.8.1 "The drain's order, and a refused
    /// re-entry", A·R485). The objects a cell releases are its OWN object list
    /// ([`Self::change_cell`]'s entry order), copied first and walked from index 0 up
    /// (`ReleaseObjCell`), skipping a static or a parented object — `release(gid)` answers
    /// `None` to skip one, else its children. The steps of one crossing, in order: (1) the
    /// leaving blocks' `release_objs` — cells `0x01`–`0x40` each; (2) the entering blocks'
    /// `init_dyn_objs` — block id ascending, cells `0x01`–`0x40`; (3) `flush_cells` loop 1 — the
    /// leaving interior cells' releases; (4) loop 2 — EVERY visible interior cell's drain, in the
    /// table's walk ([`cell_table_walk`]). So an interior release runs AFTER the land drain.
    /// [DERIVED — the order of the leaving blocks among themselves at step (1), and of the
    /// leaving interior cells among themselves at step (3), is not stated for this client's
    /// structures (`notify_change_size` per leaving block; `cell_flush_table`'s chain order by
    /// demote); both are walked block id / `cell_table_walk` ascending. Wrong → nothing
    /// observable: each release feeds its own cell's record at the same stamp.]
    pub fn crossing(
        &mut self,
        avail: &Available,
        now: f64,
        release: &mut dyn FnMut(u32) -> Option<Vec<u32>>,
    ) -> MaintReport {
        let mut r = MaintReport::default();
        if self.seen.as_ref() == Some(avail) {
            return r;
        }
        self.crossings += 1;
        let empty = Available::default();
        let old = self.seen.as_ref().unwrap_or(&empty);
        let left_core: BTreeSet<u32> = old.core.difference(&avail.core).copied().collect();
        let left_env: BTreeSet<u32> = old.env.difference(&avail.env).copied().collect();
        let entered_core: Vec<u32> = avail.core.difference(&old.core).copied().collect();
        let entered_env: Vec<u32> = avail.env.difference(&old.env).copied().collect();
        r.blocks_left = left_core.len();
        r.blocks_entered = entered_core.len();
        r.env_left = left_env.len();
        r.env_entered = entered_env.len();
        for c in &left_env {
            self.env_inserted.remove(c);
        }
        let stamp = self.crossings;
        for c in entered_env {
            self.env_inserted.insert(c, stamp);
        }
        // (1) `CLandBlock::release_objs` on each leaving block: its 64 cells in array order.
        for b in &left_core {
            for low in 1..=64u32 {
                self.release_obj_cell((b << 16) | low, now, release, &mut r.released);
            }
        }
        // (2) `CLandBlock::init_dyn_objs` on each entering block, block id ascending.
        for b in entered_core {
            for low in 1..=64u32 {
                r.reentered.extend(self.init_obj_cell((b << 16) | low));
            }
        }
        // (3) `flush_cells` loop 1: the leaving interior cells' `release_objects`.
        let flush = cell_table_walk(left_env.iter().copied(), |_| 0);
        for c in flush {
            self.release_obj_cell(c, now, release, &mut r.released);
        }
        // (4) `flush_cells` loop 2: every visible interior cell's `init_objects`, in the
        // visible table's walk — bucket ascending, the later-inserted cell first.
        let inserted = &self.env_inserted;
        let drain = cell_table_walk(avail.env.iter().copied(), |c| {
            inserted.get(&c).copied().unwrap_or(0)
        });
        for c in drain {
            r.reentered.extend(self.init_obj_cell(c));
        }
        self.seen = Some(avail.clone());
        r
    }

    /// **Item OBJM4 — `CObjCell::release_objects` → `CObjectMaint::ReleaseObjCell(cell)`**
    /// (`world/objects.md` §3.8.1 A·R485): the cell's object list COPIED from index 0 up, a
    /// static or parented object skipped (`release` answers `None`), then `leave_visibility`
    /// on the copy in that order — so one release appends the cell's eligible objects to its
    /// lost record in the cell's own entry order.
    fn release_obj_cell(
        &mut self,
        cell: u32,
        now: f64,
        release: &mut dyn FnMut(u32) -> Option<Vec<u32>>,
        released: &mut Vec<u32>,
    ) {
        let Some(copy) = self.cell_objects.get(&cell).cloned() else {
            return;
        };
        for gid in copy {
            if self.is_lost(gid) {
                continue;
            }
            let Some(kids) = release(gid) else {
                continue;
            };
            self.leave_visibility(gid, cell, now, &kids);
            released.push(gid);
        }
    }

    /// **Item FT2b — `CPhysicsObj::SetPositionInternal`'s visibility arms for one adopted
    /// position** (`world/objects.md` §3.8.1, A·R381 [P]; `physics/quantum.md` §3.6;
    /// `world/cells.md` §3.10(i) point 3): `gid`, standing in `cell`, with `children`.
    /// A LOST object runs `prepare_to_enter_world` and looks for the cell — found: in that
    /// cell on this call ([`PositionArm::Entered`]); not found: lost again under the new
    /// cell id with a fresh 25 s delete ([`PositionArm::Relost`]). An object not lost whose
    /// cell is not live is parked by the lost-cell arm ([`PositionArm::Parked`]). The live
    /// cells are the residency the last crossing left ([`Self::crossing`]); none before
    /// the first.
    ///
    /// **Item OBJM4** — the ordinary arm ([`PositionArm::None`]) is `SetPositionInternal`'s
    /// `change_cell`: a PLACED object enters `cell`'s object list ([`Self::change_cell`]);
    /// `placed == false` (its placement was refused, or none has run) leaves it in no cell
    /// (`physics/remote-objects.md` §3.5 PRECISION A·R485). A lost object's `Entered` is
    /// listed by the caller at the cell its placement lands in (`App::reenter_and_file`).
    pub fn position_written(
        &mut self,
        gid: u32,
        cell: u32,
        children: &[u32],
        now: f64,
        placed: bool,
    ) -> PositionArm {
        let avail = self.seen.clone().unwrap_or_default();
        if self.is_lost(gid) {
            return if self.set_position(gid, cell, &avail, now, children) {
                PositionArm::Entered
            } else {
                PositionArm::Relost
            };
        }
        if !avail.has(cell) {
            self.leave_visibility(gid, cell, now, children);
            return PositionArm::Parked;
        }
        if placed {
            self.change_cell(gid, cell);
        } else {
            self.leave_cell(gid);
        }
        PositionArm::None
    }
}

/// What [`ObjectMaint::position_written`] did with one adopted position.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PositionArm {
    /// The cell is live and the object was not lost: nothing.
    None,
    /// Not lost, the cell not live: parked (`GotoLostCell`), its delete scheduled.
    Parked,
    /// Lost, and the new cell is live: in it on this call.
    Entered,
    /// Lost, and the new cell is not live either: lost again under it.
    Relost,
}

/// **Item PH1's sabotage arm** (`parity steady-physics` [b]/[c] only): the
/// pre-PH1 client — no maintenance at all, so nothing leaves the directory
/// but the server's own `ObjectDelete`. Production false.
pub static PRE_PH1_NO_MAINTENANCE: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// The cell an object stands in for the arms: a tracked creature's sim position (the
/// quantum adopts it, `physics/quantum.md` §3.6), else the directory's.
fn standing_cell(
    session: &crate::Session,
    motions: &crate::motions::Motions,
    gid: u32,
) -> Option<u32> {
    let cell = directory_cell(session, gid)?;
    Some(motions.position(gid).map_or(cell, |q| q.objcell.raw()))
}

/// **Item LOSTPOS1** — the cell of the position the directory last adopted for `gid` (the
/// wire's `0xF748`, or the create's). `world/objects.md` §3.8.1 (A·R381 [P]): a LOST object's
/// `SetPositionInternal` looks for the **received** cell; its sim body is not stepped while
/// lost, so the sim's cell is the one it was parked under, never the received one.
fn directory_cell(session: &crate::Session, gid: u32) -> Option<u32> {
    let p = session.object(gid)?.position?;
    (p.objcell_id != 0).then_some(p.objcell_id)
}

/// The objects an arm may act on: unparented (a child rides its parent's arms,
/// `AddObjectToBeDestroyed` *"once more per child"*), in the world (item PU1), not the player.
fn eligible(session: &crate::Session, me: u32, gid: u32) -> bool {
    gid != me
        && session
            .inventory()
            .get(gid)
            .map_or(true, |n| n.parent.is_none())
        && !session.left_world(gid)
}

/// `STATIC_PS` on the object's create word — `ReleaseObjCell` skips a static object
/// (`world/objects.md` §3.8.1 A·R485: `state` +0xA8 bit `0x1`).
fn is_static(session: &crate::Session, gid: u32) -> bool {
    session
        .object(gid)
        .is_some_and(|o| o.state & ac_physics::object::state_bits::STATIC != 0)
}

/// The object's children, as its own node holds them (`CHILDLIST`; `physics/animation.md`
/// §3.14 — a child follows its parent's write): no walk of the directory.
pub(crate) fn children_of(session: &crate::Session, gid: u32) -> Vec<u32> {
    session
        .inventory()
        .get(gid)
        .map(|n| n.children.iter().map(|c| c.id).collect())
        .unwrap_or_default()
}

/// **One frame's object maintenance** (`physics/frame.md` §3.7 W9d, CLIENT 7; item FT2b) —
/// the body the play loop runs (`App::maintain_objects`): no walk of the directory per frame.
///
/// 1. `residency` — `Some` on a frame whose `ChangePosition` changed the live cells: the
///    crossing's arms ([`ObjectMaint::crossing`]) over the cells' own object lists (item OBJM4
///    — the event's own walk, `release_objects` / `init_objects`).
/// 2. The positions adopted since the last frame — the directory's writes, the tracked
///    bodies' sweep cell changes and placements, the gravity bodies' placements, in that
///    order — each through [`ObjectMaint::position_written`] (`SetPositionInternal`) — a
///    LOST object's at the directory's received cell (item LOSTPOS1) — and so is any later
///    entry this pass for a gid that entry put back in a live cell (item LOSTPOS2) — any
///    other at its standing cell, entering that cell's list if its body is PLACED (item OBJM4).
/// 3. `CObjectMaint::UseTime`'s per-frame arm: the due ids, deleted through
///    `Session::delete_object` (the server's `ObjectDelete` body).
///
/// Each gid ends the pass in ONE of `no_cell` / `reentered` / `repositioned` — the arm its
/// last call took (item OBJM3: retail runs the calls one after another, so the last one
/// decides where the object is). The simulate bit's clear follows here
/// (`Motions::leave_visibility`); the re-entries' placements need the landscape and are the
/// caller's (`App::maintain_objects` → `Motions` / `Bodies` `reenter_visibility` /
/// `reenter_repositioned`). Returns the report and the teardown events.
pub fn run(
    maint: &mut ObjectMaint,
    session: &mut crate::Session,
    motions: &mut crate::motions::Motions,
    bodies: &mut crate::bodies::Bodies,
    me: u32,
    residency: Option<&Available>,
    now: f64,
) -> (MaintReport, Vec<crate::Event>) {
    let writes = session.take_position_writes();
    let moves = motions.take_cell_changes();
    let placed = bodies.take_adopted();
    if PRE_PH1_NO_MAINTENANCE.load(std::sync::atomic::Ordering::Relaxed) {
        return (MaintReport::default(), Vec::new());
    }
    let mut r = MaintReport::default();
    if let Some(avail) = residency {
        // Item OBJM4: `ReleaseObjCell` skips a static and a parented object; the rest go
        // with their children.
        let session: &crate::Session = session;
        let mut release = |g: u32| -> Option<Vec<u32>> {
            (eligible(session, me, g) && !is_static(session, g)).then(|| children_of(session, g))
        };
        r = maint.crossing(avail, now, &mut release);
    }
    // [DERIVED — `world/objects.md` §3.8.1 [P] runs `SetPositionInternal`'s arms inside the
    // adopting call; ours runs them at the next maintenance pass (W9d, after `ChangePosition`
    // and before the quantum — a sweep's step reaches the next frame's), once per adopted write
    // in adoption order, each at the position the
    // object holds at the pass (items FT2b, W1). Wrong → two writes for one object inside one
    // frame both act at the later position; nothing reads "in a cell" between them.]
    for g in writes.into_iter().chain(moves).chain(placed) {
        if !eligible(session, me, g) {
            continue;
        }
        // Item LOSTPOS1 (`world/objects.md` §3.8.1, A·R381 [P]): a LOST object's
        // `SetPositionInternal` finds the cell of the position it was given — the directory's
        // — never the parked sim body's (FT2b's regression: the stale pre-teleport cell
        // re-lost every `0xF748` of a remote who followed us).
        // Item LOSTPOS2 (same §): that call seats the body at the received position, so the
        // parked cell is never read again — a gid this pass already Entered keeps the
        // received cell for any later entry (its sim is re-seated only after the loop).
        // Item OBJM3 (`world/portalspace.md` §4.4 (2): `SmartBox::UseTime`'s world block —
        // `ChangePosition` and its drain — runs BEFORE the net blobs drain): a gid the
        // crossing drained above is back in a cell when its write comes, so the write meets an
        // object with a cell, never the lost arm. Its cell is its stored position's, the one
        // the drain re-seats it at (the 0x11 placement runs after this loop, at W9d).
        let lost = maint.is_lost(g);
        let cell = if lost || r.repositioned.contains(&g) {
            directory_cell(session, g)
        } else {
            standing_cell(session, motions, g)
        };
        let Some(cell) = cell else {
            continue;
        };
        if !r.adopted.contains(&g) {
            r.adopted.push(g);
        }
        let kids = children_of(session, g);
        // Item OBJM4 (`remote-objects.md` §3.5 PRECISION A·R485): only a PLACED body enters
        // its cell's object list; one whose placement was refused is in no cell.
        let body_placed = !motions.unplaced(g) && !bodies.unplaced(g);
        let arm = maint.position_written(g, cell, &kids, now, body_placed);
        if lost {
            println!(
                "objmaint: lost {g:#010x} given a position — cell {cell:#010x} from the directory's adopted position: {}",
                if arm == PositionArm::Entered {
                    "entered (live), placed by the teleport arm"
                } else {
                    "not live, lost again under it"
                }
            );
        }
        // Item OBJM3 — each entry is one `SetPositionInternal`, run after the ones before
        // it: the gid leaves whatever list an earlier call this pass put it in (a drained or
        // Entered object Parked by a later write is lost; a Parked one Entered later is in
        // its cell) — so it is never both cleared and re-entered (LOSTPOS2's two rows).
        if arm != PositionArm::None {
            for list in [&mut r.no_cell, &mut r.reentered, &mut r.repositioned] {
                list.retain(|x| *x != g);
            }
        }
        match arm {
            PositionArm::None => {}
            PositionArm::Parked => r.no_cell.push(g),
            PositionArm::Entered => r.repositioned.push(g),
            PositionArm::Relost => {
                r.no_cell.push(g);
                if !r.stored.contains(&g) {
                    r.stored.push(g);
                }
            }
        }
    }
    for g in r.released.iter().chain(&r.no_cell) {
        motions.leave_visibility(*g);
    }
    r.destroy = maint.use_time(now);
    let torn = r
        .destroy
        .iter()
        .map(|g| session.delete_object(*g))
        .collect();
    (r, torn)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn core(words: &[u32]) -> Available {
        Available {
            core: words.iter().copied().collect(),
            env: BTreeSet::new(),
        }
    }

    /// Every object released with no children.
    fn plain(_: u32) -> Option<Vec<u32>> {
        Some(Vec::new())
    }

    /// Item OBJM4: an object enters its cell's list by an adopted, PLACED position.
    fn enter(m: &mut ObjectMaint, gid: u32, cell: u32, now: f64) {
        assert_eq!(
            m.position_written(gid, cell, &[], now, true),
            PositionArm::None
        );
    }

    #[test]
    fn a_released_block_parks_its_objects_in_entry_order_and_deletes_them_after_25_s() {
        let mut m = ObjectMaint::new();
        let r = m.crossing(&core(&[0xA9B4, 0xAAB4]), 0.0, &mut plain);
        assert!(r.released.is_empty() && r.no_cell.is_empty());
        enter(&mut m, 1, 0xA9B4_0010, 0.0);
        // Item OBJM4: 3 entered the leaving block's cell before 2 — the release copies the
        // cell's list in entry order, not gid order.
        enter(&mut m, 3, 0xAAB4_0010, 0.0);
        enter(&mut m, 2, 0xAAB4_0010, 0.0);
        let r = m.crossing(&core(&[0xA9B4]), 10.0, &mut plain);
        assert_eq!(r.released, vec![3, 2]);
        assert!(m.is_lost(2) && m.is_lost(3) && !m.is_lost(1));
        assert_eq!(m.cell_of(1), Some(0xA9B4_0010));
        assert_eq!(m.cell_of(2), None);
        assert!(m.use_time(34.9).is_empty());
        // A·R543: the sweep's test is `due < now` — nothing on the pass whose clock equals the
        // due time; then the heap's own order, which for two equal nodes alone is entry order.
        assert!(m.use_time(35.0).is_empty());
        assert_eq!(m.use_time(35.001), vec![3, 2]);
        assert!(!m.is_lost(2));
    }

    #[test]
    fn a_block_that_returns_within_25_s_drains_its_lost_cells_front_to_back() {
        let mut m = ObjectMaint::new();
        m.crossing(&core(&[0xA9B4, 0xAAB4]), 0.0, &mut plain);
        enter(&mut m, 7, 0xAAB4_0021, 0.0);
        enter(&mut m, 8, 0xAAB4_0021, 0.0);
        m.crossing(&core(&[0xA9B4]), 1.0, &mut plain);
        assert!(m.is_lost(7) && m.is_lost(8));
        let r = m.crossing(&core(&[0xA9B4, 0xAAB4]), 20.0, &mut plain);
        // Item OBJM4: the record walked front to back — 7 is re-entered before 8.
        assert_eq!(r.reentered, vec![7, 8]);
        assert!(!m.is_lost(7));
        assert!(m.use_time(100.0).is_empty());
    }

    #[test]
    fn a_create_in_a_cell_that_is_not_live_is_parked_by_the_no_cell_arm() {
        let mut m = ObjectMaint::new();
        m.crossing(&core(&[0xA9B4]), 0.0, &mut plain);
        assert_eq!(
            m.position_written(9, 0xB0B0_0001, &[], 5.0, true),
            PositionArm::Parked
        );
        assert_eq!(m.cell_of(9), None);
        assert!(m.use_time(30.0).is_empty(), "A·R543: due < now, strict");
        assert_eq!(m.use_time(30.001), vec![9]);
    }

    #[test]
    fn flushed_interior_cells_release_and_visible_ones_drain_in_the_table_walk() {
        let mut m = ObjectMaint::new();
        let room = 0x0007_0143;
        let mut a = Available::default();
        a.env.insert(room);
        m.crossing(&a, 0.0, &mut plain);
        enter(&mut m, 3, room, 0.0);
        let r = m.crossing(&Available::default(), 1.0, &mut plain);
        assert_eq!(r.released, vec![3]);
        let r = m.crossing(&a, 2.0, &mut plain);
        assert_eq!(r.reentered, vec![3]);
        // Item OBJM4 — the 191-bucket walk, later-inserted first. 0x0143 mod 191 = 67 and
        // 0x0143 + 191 = 0x0202 share bucket 67; 0x0100 is bucket 65, 0x0101 bucket 66.
        let (b, c, d) = (0x0007_0202u32, 0x0007_0100u32, 0x0007_0101u32);
        let mut first = a.clone();
        first.env.extend([c, d]);
        m.crossing(&first, 3.0, &mut plain);
        for (g, cell) in [(13, c), (14, d)] {
            enter(&mut m, g, cell, 3.0);
        }
        m.change_cell(3, room);
        let mut second = first.clone();
        second.env.insert(b);
        m.crossing(&second, 4.0, &mut plain);
        enter(&mut m, 12, b, 4.0);
        let r = m.crossing(&Available::default(), 5.0, &mut plain);
        assert_eq!(r.released.len(), 4);
        let r = m.crossing(&second, 6.0, &mut plain);
        // Bucket 65 (c), then 66 (d), then 67 — `objects.md` §3.8.1 "The cells' order inside one
        // crossing" (2): bucket `id mod 191` ascending.
        assert_eq!(r.reentered[..2], [13, 14]);
        // The flush at 5.0 took all four cells out of the visible table, so the crossing at 6.0
        // re-inserted `room` and `b` TOGETHER: neither is "later-inserted". §3.8.1 states the
        // order inside a bucket only by insertion order, and the order one grab inserts two
        // cells is not stated for this client ([`cell_table_walk`]'s DERIVED note) — so the
        // pair's order is not asserted here, only that both drained after bucket 66.
        let mut tail = r.reentered[2..].to_vec();
        tail.sort_unstable();
        assert_eq!(tail, vec![3, 12]);
        // The stated half — "each chain front to back, later-inserted first" — on the walk
        // itself: `b` inserted at a later crossing than `room` drains first, whatever the ids.
        assert_eq!(
            cell_table_walk([room, b, c, d], |x| if x == b { 2 } else { 1 }),
            vec![c, d, b, room]
        );
        assert_eq!(
            cell_table_walk([room, b], |x| if x == room { 2 } else { 1 }),
            vec![room, b]
        );
    }

    #[test]
    fn a_parent_takes_its_children_out_and_back() {
        let mut m = ObjectMaint::new();
        let mut with_kids =
            |g: u32| -> Option<Vec<u32>> { Some(if g == 1 { vec![10, 11] } else { vec![] }) };
        m.crossing(&core(&[0xA9B4, 0xAAB4]), 0.0, &mut with_kids);
        enter(&mut m, 1, 0xAAB4_0005, 0.0);
        m.crossing(&core(&[0xA9B4]), 1.0, &mut with_kids);
        assert_eq!(m.scheduled_count(), 3);
        m.crossing(&core(&[0xA9B4, 0xAAB4]), 2.0, &mut with_kids);
        assert_eq!(m.scheduled_count(), 0);
        // Re-entered: the caller lists it at the cell its placement landed in.
        m.change_cell(1, 0xAAB4_0005);
        m.crossing(&core(&[0xA9B4]), 3.0, &mut with_kids);
        assert!(m.use_time(28.0).is_empty(), "A·R543: due < now, strict");
        // A·R543: the cancelled first schedule's three dead nodes (due 26) are still in the
        // heap and shape it — popping them lifts 11, then 10, then 1 and sifts each back down,
        // so the live three leave 1, 10, 11 (alone in the queue they would leave 1, 11, 10).
        assert_eq!(m.use_time(28.001), vec![1, 10, 11]);
    }

    #[test]
    fn a_forgotten_object_is_never_drained() {
        let mut m = ObjectMaint::new();
        m.leave_visibility(4, 0x1234_0001, 0.0, &[]);
        m.forget(4);
        assert!(m.use_time(100.0).is_empty());
        assert_eq!(m.lost_count(), 0);
    }
}

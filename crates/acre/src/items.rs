//! The scripted item sequence C6.2 drives against a live server: pick up, equip,
//! stack/split, salvage, give.
//!
//! Same shape as [`crate::script`]: the runner is I/O-free. It reads the inventory
//! tree the session has been given by the server, produces one
//! `messages-outbound.md` §3.8 action at a time, and then **waits for the server to
//! say what happened** before producing the next. `main.rs` owns the socket.
//!
//! ## Why it is a strict step machine and not a queue
//!
//! §3.8.10's send gate is a **hard serialiser**: `prevRequest` must be `IR_NONE`,
//! and it is cleared only by the server's answer *for that object id*, with **no
//! timeout**. So a faithful client cannot pipeline item actions, and this runner
//! does not: one action is outstanding at a time, and a step is only finished when
//! the tree shows the change. That is also what makes the run a real test —
//! "ACE accepted it" is not a message, it is a state change in the objects ACE
//! broadcast afterwards.
//!
//! ## What each step asserts
//!
//! Every step names a **postcondition on the tree**, never on a reply message. The
//! client applies whatever specced q10 messages arrive (`ac-inventory`); the step
//! passes when the resulting tree says the thing happened. A step that times out
//! with the tree unchanged is a **rejection** and fails the run — which is exactly
//! what the C6.2 gate means by "ACE accepts every action".

use ac_inventory::{InventoryModel, READY_SLOT_LOC};
use ac_proto::items::ItemAction;
use ac_types::ObjectId;

/// How long one step may wait for the server to answer before the run gives up on it.
/// Not a retail behaviour — §3.8.10 says the client has no timeout and would simply
/// wedge. This exists so a wedge is *reported* instead of hanging the test.
pub const STEP_TIMEOUT: f64 = 20.0;
/// `ItemHolder::UseObject`'s minimum interval between two uses (§3.8.10).
pub const USE_MIN_INTERVAL: f64 = 0.2;

/// One scripted item action and the tree change that proves the server took it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ItemStep {
    /// Drop an item into the world (`0x001B`). Done when it is no longer in any
    /// container of ours.
    Drop { item: ObjectId },
    /// Pick an item up (`0x0019` with our own pack as the container — §3.8.2 says
    /// pick-up *is* `PutItemInContainer`). Done when it is in `container`.
    PickUp {
        item: ObjectId,
        container: ObjectId,
        placement: i32,
    },
    /// Equip (`0x001A`). Done when the item's `location` overlaps `location`.
    Equip { item: ObjectId, location: i32 },
    /// Put a wielded item back in a pack (`0x0019`). Done when it is contained and no
    /// longer wielded.
    Unequip { item: ObjectId, container: ObjectId },
    /// Split `amount` off a stack into a container (`0x0055`). Done when a **new**
    /// object appears in that container that was not there before.
    Split {
        stack: ObjectId,
        container: ObjectId,
        placement: i32,
        amount: i32,
    },
    /// Merge the object the previous [`ItemStep::Split`] produced back into its stack
    /// (`0x0054`). The id is not known when the script is written, so it is resolved
    /// from the split's own outcome at run time.
    MergeSplitBack { stack: ObjectId, amount: i32 },
    /// Salvage (`0x027D`). Done when every listed item has left our inventory.
    Salvage {
        tool: ObjectId,
        items: Vec<ObjectId>,
    },
    /// Give (`0x00CD`). Done when the item has left our inventory. **The recipient is
    /// argument 1** (§3.8.7).
    Give {
        target: ObjectId,
        object: ObjectId,
        amount: i32,
    },
    /// Split part of a stack straight into a wield slot (`0x019B`) — the one action
    /// in §3.8 with **no witness anywhere**: zero instances in 3,685 retail captures
    /// and no answer in the corpus either (`messages-inbound.md` §6F). It is not a
    /// separate gesture but a **substitution**: `UIAttemptWield` sends it instead of
    /// `GetAndWieldItem` when the object's stack size is greater than 1 and the split
    /// UI is not asking for the whole stack (§3.8.6). Missile ammo is the item class
    /// that makes it reachable at all — a stack you *wield*.
    ///
    /// Because nothing has ever been observed answering it, this step asserts only
    /// what any taken action must do: the source stack shrinks. What actually answers
    /// is the point of running it, and the run prints it.
    SplitWield {
        stack: ObjectId,
        location: i32,
        amount: i32,
    },
    /// Split part of a stack onto the **ground** (`0x0056`). "3D" throughout §3.8 means
    /// the 3D *world*, the same word `UIAttemptPutIn3D` and `PositionState::In3dView`
    /// use — this is `DropItem` for part of a stack, not a rendering concern. §3.8.2
    /// answers it with a `0x0197` on the **source** stack, like every other split.
    SplitTo3D { stack: ObjectId, amount: i32 },
    /// Use one object **on** another (`0x0035`) — the gesture behind most of crafting,
    /// and the one that opens the salvage panel (a tool on a salvageable item). Like
    /// [`ItemStep::Use`] it arms no gate (§3.8.4 point 1) and is finished by its
    /// `0x01C7 UseDone`, whose `result == 0` is success.
    UseOn { source: ObjectId, target: ObjectId },
    /// Use an object (`0x0036`) — the one step with no required tree change; it is
    /// here because `Use` is one of the twelve and the run should exercise it. Done
    /// when the gate reopens.
    Use { object: ObjectId },
    /// Stop viewing a container (`0x0195`). §3.8.8's exception: it bypasses the gate
    /// and expects no answer, so it completes as soon as it is sent.
    StopViewing { container: ObjectId },
}

impl ItemStep {
    pub fn label(&self) -> &'static str {
        match self {
            ItemStep::Drop { .. } => "drop",
            ItemStep::PickUp { .. } => "pick up",
            ItemStep::Equip { .. } => "equip",
            ItemStep::Unequip { .. } => "unequip",
            ItemStep::Split { .. } => "split",
            ItemStep::MergeSplitBack { .. } => "merge",
            ItemStep::Salvage { .. } => "salvage",
            ItemStep::Give { .. } => "give",
            ItemStep::SplitWield { .. } => "split-wield",
            ItemStep::SplitTo3D { .. } => "split to 3D",
            ItemStep::UseOn { .. } => "use on",
            ItemStep::Use { .. } => "use",
            ItemStep::StopViewing { .. } => "stop viewing",
        }
    }
}

/// What one step did.
#[derive(Debug, Clone, PartialEq)]
pub struct StepOutcome {
    pub label: &'static str,
    pub detail: String,
    pub action: Option<ItemAction>,
    pub accepted: bool,
    pub seconds: f64,
    /// Why it failed, when it did.
    pub note: Option<String>,
}

/// The whole run.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ItemRunReport {
    pub steps: Vec<StepOutcome>,
    /// Actions the §3.8.10 gate refused to send (a pipelining bug, if it ever fires).
    pub gate_refusals: usize,
}

impl ItemRunReport {
    pub fn accepted(&self) -> usize {
        self.steps.iter().filter(|s| s.accepted).count()
    }
    pub fn all_accepted(&self) -> bool {
        !self.steps.is_empty() && self.steps.iter().all(|s| s.accepted)
    }
}

/// A snapshot of one item's place in both trees — the unit every postcondition is
/// written against, and the unit the relogin comparison uses.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Placement {
    pub container_id: u32,
    pub wielder_id: u32,
    pub location: u32,
    pub parent: Option<u32>,
}

/// Where `item` sits, or `None` if the client has never been told about it.
pub fn placement(model: &InventoryModel, item: ObjectId) -> Option<Placement> {
    let n = model.get(item.0)?;
    Some(Placement {
        container_id: n.weenie.container_id,
        wielder_id: n.weenie.wielder_id,
        location: n.weenie.location,
        parent: n.parent,
    })
}

/// Is `item` inside `container`, directly?
pub fn is_in(model: &InventoryModel, item: ObjectId, container: ObjectId) -> bool {
    placement(model, item).is_some_and(|p| p.container_id == container.0)
}

/// Is `item` anywhere in the player's possession — in a container of ours, or
/// wielded by us? `world/inventory.md` §3.7's classification, walked up the
/// container chain.
pub fn is_ours(model: &InventoryModel, player: u32, item: ObjectId) -> bool {
    // `CObjectInventory` is two-way: an item knows its container and the container
    // keeps a list of ids. Both have to be read, because §3.8.3's `0x0022` **fallback**
    // fires for an item the client has never been told about and files a *bare id* into
    // the list — the id is held, but there is no object to carry a `container_id`. A
    // split-off stack arrives exactly that way, so a one-directional test says the
    // client does not hold the very object it just created.
    if container_of(model, item.0).is_some_and(|c| owned_container(model, player, c)) {
        return true;
    }
    let mut id = item.0;
    // A container chain is at most a handful deep (pack in pack); cap it anyway so a
    // server that sent a cycle cannot hang the runner. `ac-inventory`'s own
    // consistency walk is what actually rules cycles out.
    for _ in 0..16 {
        let Some(n) = model.get(id) else { return false };
        if n.weenie.wielder_id == player {
            return true;
        }
        match n.weenie.container_id {
            0 => return false,
            c if c == player => return true,
            c => id = c,
        }
    }
    false
}

/// The container whose list holds `id`, if any.
fn container_of(model: &InventoryModel, id: u32) -> Option<u32> {
    model
        .objects()
        .find(|n| n.items.contains(&id) || n.containers.contains(&id))
        .map(|n| n.id)
}

/// Is `container` the player, or something the player holds?
fn owned_container(model: &InventoryModel, player: u32, container: u32) -> bool {
    container == player || is_ours(model, player, ObjectId(container))
}

/// The ids directly inside `container` (both of `CObjectInventory`'s lists, §3.11).
pub fn contents(model: &InventoryModel, container: ObjectId) -> Vec<u32> {
    match model.get(container.0) {
        Some(n) => n.items.iter().chain(n.containers.iter()).copied().collect(),
        None => Vec::new(),
    }
}

/// `CObjectInventory::_itemsList` alone (`world/inventory.md` §3.11): the
/// **main pack**. The other list, `_containersList`, is the pack-SLOT column,
/// and `ACCWeenieObject::IsContainer` is what files an object into it — so
/// the two never overlap and a side pack must not also appear as an item in
/// the main grid. Use this for anything that draws or hit-tests the main
/// pack view; [`contents`] (both lists) stays the answer for "everything
/// filed directly here", which is what the item-step comparisons need.
pub fn pack_items(model: &InventoryModel, container: ObjectId) -> Vec<u32> {
    match model.get(container.0) {
        Some(n) => n.items.clone(),
        None => Vec::new(),
    }
}

/// `CObjectInventory::_containersList` (§3.11): the pack-slot column.
pub fn pack_containers(model: &InventoryModel, container: ObjectId) -> Vec<u32> {
    match model.get(container.0) {
        Some(n) => n.containers.clone(),
        None => Vec::new(),
    }
}

/// Everything the player holds, as `(id, Placement)`, for the relogin comparison.
pub fn holdings(model: &InventoryModel, player: u32) -> Vec<(u32, Placement)> {
    let mut out: Vec<(u32, Placement)> = model
        .objects()
        .filter(|n| n.created && is_ours(model, player, ObjectId(n.id)))
        .map(|n| {
            (
                n.id,
                Placement {
                    container_id: n.weenie.container_id,
                    wielder_id: n.weenie.wielder_id,
                    location: n.weenie.location,
                    parent: n.parent,
                },
            )
        })
        .collect();
    out.sort_by_key(|(id, _)| *id);
    out
}

/// The runner's view of one step in flight.
pub struct Runner {
    steps: Vec<ItemStep>,
    idx: usize,
    /// The contents of the container a `Split` targeted, before it fired — the only
    /// way to recognise the object the split produced.
    before_split: Vec<u32>,
    /// The source stack's size before a `SplitWield`, so the shrink can be seen.
    stack_before: Option<u32>,
    /// What the last `Split` produced, for `MergeSplitBack`.
    split_product: Option<ObjectId>,
    pub report: ItemRunReport,
}

/// What the runner wants next.
#[derive(Debug, Clone, PartialEq)]
pub enum Next {
    /// Send this, then call [`Runner::poll`] until it resolves.
    Send(ItemAction),
    /// Nothing to do until the current step resolves.
    Wait,
    /// The script is finished.
    Done,
}

impl Runner {
    pub fn new(steps: Vec<ItemStep>) -> Runner {
        Runner {
            steps,
            idx: 0,
            before_split: Vec::new(),
            stack_before: None,
            split_product: None,
            report: ItemRunReport::default(),
        }
    }

    pub fn finished(&self) -> bool {
        self.idx >= self.steps.len()
    }

    pub fn current(&self) -> Option<&ItemStep> {
        self.steps.get(self.idx)
    }

    /// The action for the current step, resolved against the tree as it stands.
    /// `None` means the step cannot be expressed (a missing id) — a script bug, and
    /// the caller records it as a failure rather than sending something invented.
    pub fn action_for(&mut self, model: &InventoryModel) -> Option<ItemAction> {
        let step = self.steps.get(self.idx)?;
        Some(match step {
            ItemStep::Drop { item } => ItemAction::DropItem { item: *item },
            ItemStep::PickUp {
                item,
                container,
                placement,
            } => ItemAction::PutItemInContainer {
                item: *item,
                container: *container,
                placement: *placement,
            },
            ItemStep::Equip { item, location } => ItemAction::GetAndWieldItem {
                item: *item,
                location: *location,
            },
            ItemStep::Unequip { item, container } => ItemAction::PutItemInContainer {
                item: *item,
                container: *container,
                placement: 0,
            },
            ItemStep::SplitWield {
                stack,
                location,
                amount,
            } => {
                self.stack_before = model.get(stack.0).map(|n| n.weenie.stack_size);
                ItemAction::StackableSplitToWield {
                    stack: *stack,
                    location: *location,
                    amount: *amount,
                }
            }
            ItemStep::Split {
                stack,
                container,
                placement,
                amount,
            } => {
                self.before_split = contents(model, *container);
                ItemAction::StackableSplitToContainer {
                    stack: *stack,
                    container: *container,
                    placement: *placement,
                    amount: *amount,
                }
            }
            ItemStep::MergeSplitBack { stack, amount } => ItemAction::StackableMerge {
                merge_from: self.split_product?,
                merge_to: *stack,
                amount: *amount,
            },
            ItemStep::Salvage { tool, items } => ItemAction::CreateTinkeringTool {
                tool: *tool,
                // §3.8.9: `gmSalvageUI::Salvage` walks the panel from its last row to
                // its first, so the wire order is the reverse of the panel's.
                items: ac_proto::items::PackableIdList(items.iter().rev().map(|i| i.0).collect()),
            },
            ItemStep::Give {
                target,
                object,
                amount,
            } => {
                self.stack_before = model.get(object.0).map(|n| n.weenie.stack_size);
                ItemAction::GiveObjectRequest {
                    target: *target,
                    object: *object,
                    amount: *amount,
                }
            }
            ItemStep::SplitTo3D { stack, amount } => {
                self.stack_before = model.get(stack.0).map(|n| n.weenie.stack_size);
                ItemAction::StackableSplitTo3D {
                    stack: *stack,
                    amount: *amount,
                }
            }
            ItemStep::UseOn { source, target } => ItemAction::UseWithTarget {
                source: *source,
                target: *target,
            },
            ItemStep::Use { object } => ItemAction::Use { object: *object },
            ItemStep::StopViewing { container } => ItemAction::NoLongerViewingContents {
                container: *container,
            },
        })
    }

    /// Has the current step's postcondition come true?
    ///
    /// **Two conditions, not one.** `answered` is §3.8.10's gate reopening — the
    /// server said something about the object the action named. The postcondition is
    /// the tree change. Requiring both is what stops a step from "passing" on state
    /// that was already true before it fired: a `PutItemInContainer` for an item
    /// already in that container, or an unequip of something never equipped, would
    /// otherwise report OK without the server having done anything at all — and
    /// would leave the gate closed for every step after it.
    pub fn satisfied(&mut self, model: &InventoryModel, player: u32, answered: bool) -> bool {
        let Some(step) = self.steps.get(self.idx) else {
            return false;
        };
        // Two steps expect no gate to reopen: §3.8.8's courtesy notification, and
        // salvage, which never armed one (§3.8.4 point 1).
        if !answered
            && !matches!(
                step,
                ItemStep::StopViewing { .. } | ItemStep::Salvage { .. }
            )
        {
            return false;
        }
        match step {
            ItemStep::Drop { item } => !is_ours(model, player, *item),
            ItemStep::PickUp {
                item, container, ..
            } => is_in(model, *item, *container),
            ItemStep::Equip { item, location } => placement(model, *item)
                .is_some_and(|p| p.location & (*location as u32) != 0 && p.wielder_id == player),
            ItemStep::Unequip { item, container } => placement(model, *item)
                .is_some_and(|p| p.container_id == container.0 && p.location == 0),
            ItemStep::Split { container, .. } => {
                let now = contents(model, *container);
                // The new id has to name an object the client has actually been
                // **created**, not merely a bare id filed into the list by §3.8.3's
                // `0x0022` fallback. A retail UI cannot drag an item it does not have,
                // and this is not a nicety: the server files the id first and sends the
                // `ObjectCreate` after, so a merge fired the moment the id appears acts
                // on an object that does not exist yet — and the create then lands
                // *after* the `0x0024` that destroyed it, leaving the client holding a
                // ghost the server never had. That is exactly what a relogin caught.
                match now
                    .iter()
                    .find(|id| !self.before_split.contains(id) && model.is_created(**id))
                {
                    Some(new) => {
                        self.split_product = Some(ObjectId(*new));
                        true
                    }
                    None => false,
                }
            }
            // The split's product going away *is* the merge landing.
            ItemStep::MergeSplitBack { .. } => match self.split_product {
                Some(p) => !is_ours(model, player, p),
                None => false,
            },
            // §3.8.2/§3.8.4: salvage is **ungated**, so no gate ever reopens for it.
            // Its own answer is `0x02B4`, which the caller watches; what proves the
            // server acted is that every listed item has left the inventory, and the
            // `0x0024`/`0x0197` that say so arrive on their own.
            ItemStep::Salvage { items, .. } => items.iter().all(|i| !is_ours(model, player, *i)),
            // §3.8.2: a give is taken by `0x0022` when the whole item changes hands and
            // by `0x0197` when only part of a stack does — so "it left" is only half
            // the outcome. Giving 1 of a stack of 5 leaves the stack with us, four
            // smaller, and a postcondition that only looks for the item to vanish
            // waits out its timeout on an action the server took.
            ItemStep::Give { object, amount, .. } => {
                if !is_ours(model, player, *object) {
                    return true;
                }
                match (self.stack_before, model.get(object.0)) {
                    (Some(before), Some(n)) => n.weenie.stack_size + (*amount as u32) <= before,
                    _ => false,
                }
            }
            // The source stack shrinking is the weakest thing that must be true of a
            // taken split, and the only thing that can be asserted about an action no
            // capture has ever witnessed. `stack_size` comes from `0x0197`, which is
            // what answers the other two split senders (§3.8.2).
            ItemStep::SplitWield { stack, amount, .. } => {
                match (self.stack_before, model.get(stack.0)) {
                    (Some(before), Some(n)) => n.weenie.stack_size + (*amount as u32) <= before,
                    _ => false,
                }
            }
            // Same shape as the split-wield: the source stack shrinks by `amount`, and
            // the part that left is now lying in the world.
            ItemStep::SplitTo3D { stack, amount } => {
                match (self.stack_before, model.get(stack.0)) {
                    (Some(before), Some(n)) => n.weenie.stack_size + (*amount as u32) <= before,
                    _ => false,
                }
            }
            // `messages-inbound.md` §3.8.4 point 1: a `Use` arms no gate at all, and
            // §3.8.7 says its `0x01C7 UseDone` is what finishes it. The caller reads
            // that result directly, so reaching here is not how this step ends.
            ItemStep::Use { .. } | ItemStep::UseOn { .. } => false,
            // §3.8.8: nothing waits for a reply.
            ItemStep::StopViewing { .. } => true,
        }
    }

    /// Was the step's postcondition already true before it fired? A step whose
    /// outcome cannot be distinguished from its starting state proves nothing, so the
    /// caller records it rather than counting it as an acceptance.
    pub fn already_satisfied(&mut self, model: &InventoryModel, player: u32) -> bool {
        // `satisfied` with `answered` forced true — the question here is only about
        // the tree, and the split bookkeeping must not be disturbed.
        let saved = self.split_product;
        let before = self.before_split.clone();
        let stack = self.stack_before;
        let out = self.satisfied(model, player, true);
        self.split_product = saved;
        self.before_split = before;
        self.stack_before = stack;
        out
    }

    /// A human-readable description of what the step wanted, for the run log.
    pub fn describe(&self, model: &InventoryModel) -> String {
        let Some(step) = self.steps.get(self.idx) else {
            return String::new();
        };
        let name = |id: ObjectId| -> String {
            match model.get(id.0) {
                Some(_) => format!("{:#010x}", id.0),
                None => format!("{:#010x} (unknown)", id.0),
            }
        };
        match step {
            ItemStep::Drop { item } => format!("drop {}", name(*item)),
            ItemStep::PickUp {
                item, container, ..
            } => format!("put {} into {}", name(*item), name(*container)),
            ItemStep::Equip { item, location } => {
                format!("wield {} into {location:#010x}", name(*item))
            }
            ItemStep::Unequip { item, container } => {
                format!("unwield {} into {}", name(*item), name(*container))
            }
            ItemStep::Split { stack, amount, .. } => format!("split {amount} off {}", name(*stack)),
            ItemStep::MergeSplitBack { stack, amount } => format!(
                "merge {amount} from {} back into {}",
                self.split_product
                    .map(|p| format!("{:#010x}", p.0))
                    .unwrap_or_else(|| "<no split product>".into()),
                name(*stack)
            ),
            ItemStep::Salvage { tool, items } => {
                format!("salvage {} item(s) with {}", items.len(), name(*tool))
            }
            ItemStep::Give {
                target,
                object,
                amount,
            } => format!("give {amount} × {} to {}", name(*object), name(*target)),
            ItemStep::SplitWield {
                stack,
                location,
                amount,
            } => format!(
                "split-wield {amount} off {} into {location:#010x}",
                name(*stack)
            ),
            ItemStep::SplitTo3D { stack, amount } => {
                format!("split {amount} off {} onto the ground", name(*stack))
            }
            ItemStep::UseOn { source, target } => {
                format!("use {} on {}", name(*source), name(*target))
            }
            ItemStep::Use { object } => format!("use {}", name(*object)),
            ItemStep::StopViewing { container } => format!("stop viewing {}", name(*container)),
        }
    }

    /// Record the current step's result and move on.
    pub fn finish_step(
        &mut self,
        action: Option<ItemAction>,
        detail: String,
        accepted: bool,
        seconds: f64,
        note: Option<String>,
    ) {
        let label = self.steps[self.idx].label();
        self.report.steps.push(StepOutcome {
            label,
            detail,
            action,
            accepted,
            seconds,
            note,
        });
        self.idx += 1;
    }
}

/// Is `location` a held slot rather than a worn one (`world/inventory.md` §3.12)?
pub fn is_held_slot(location: u32) -> bool {
    location & READY_SLOT_LOC != 0
}

#[cfg(test)]
mod tests {
    use super::*;
    use ac_proto::objects::{ObjDesc, ObjectCreate, ObjectMessage, PhysicsDesc, PublicWeenieDesc};

    /// Build a model holding a player, a pack and one item inside it, without any
    /// wire bytes: the runner's logic is about the tree, not the codec.
    fn model_with(player: u32, items: &[(u32, u32)]) -> InventoryModel {
        let mut m = InventoryModel::new(player);
        m.apply(&ObjectMessage::PlayerCreate {
            gid: ObjectId(player),
        });
        let mut mk = |id: u32, container: u32| {
            let oc = ObjectCreate {
                gid: ObjectId(id),
                obj_desc: ObjDesc::default(),
                physics: PhysicsDesc::default(),
                weenie: PublicWeenieDesc {
                    container_id: (container != 0).then_some(container),
                    ..PublicWeenieDesc::default()
                },
            };
            m.apply(&ObjectMessage::ObjectCreate(Box::new(oc)));
        };
        mk(player, 0);
        for (id, container) in items {
            mk(*id, *container);
        }
        m
    }

    #[test]
    fn ownership_walks_the_container_chain() {
        // player -> pack -> item
        let m = model_with(
            0x5000_0001,
            &[(0x8000_0001, 0x5000_0001), (0x8000_0002, 0x8000_0001)],
        );
        assert!(is_ours(&m, 0x5000_0001, ObjectId(0x8000_0002)));
        assert!(!is_ours(&m, 0x5000_0001, ObjectId(0x8000_00FF)));
    }

    #[test]
    fn salvage_goes_on_the_wire_in_reverse_panel_order() {
        let m = model_with(0x5000_0001, &[]);
        let mut r = Runner::new(vec![ItemStep::Salvage {
            tool: ObjectId(0x8000_0001),
            items: vec![ObjectId(1), ObjectId(2), ObjectId(3)],
        }]);
        let a = r.action_for(&m).unwrap();
        match a {
            ItemAction::CreateTinkeringTool { items, .. } => assert_eq!(items.0, vec![3, 2, 1]),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn give_puts_the_recipient_first() {
        let m = model_with(0x5000_0001, &[]);
        let mut r = Runner::new(vec![ItemStep::Give {
            target: ObjectId(0x5000_00AA),
            object: ObjectId(0x8000_00BB),
            amount: 1,
        }]);
        assert_eq!(
            r.action_for(&m).unwrap(),
            ItemAction::GiveObjectRequest {
                target: ObjectId(0x5000_00AA),
                object: ObjectId(0x8000_00BB),
                amount: 1
            }
        );
    }

    #[test]
    fn a_merge_with_no_split_product_refuses_to_invent_one() {
        let m = model_with(0x5000_0001, &[]);
        let mut r = Runner::new(vec![ItemStep::MergeSplitBack {
            stack: ObjectId(0x8000_0001),
            amount: 1,
        }]);
        assert_eq!(r.action_for(&m), None);
    }
}

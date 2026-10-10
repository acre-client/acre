//! The motion queue — `physics/animation.md` §3.15–§3.17 (A·R184, slice S2):
//! `MotionTableManager` (`PerformMovement`, `GetObjectSequence`'s arms, the
//! `AnimNode` queue, `remove_redundant_links`, `AnimationDone`) and the
//! reporting side `CMotionInterp` keeps in lockstep with it.
//!
//! Item C1 (2026-09-16): the local player and a `0xF74C` meet at
//! `MovementManager::PerformMovement`; below it he is any creature (§3.16:
//! *"There is no second path"*). This module is that "below": everything from
//! the `MovementStruct` down to the [`crate::seq::Sequence`] edits, with no
//! notion of who is issuing.
//!
//! # The two queues (§3.15.1)
//!
//! | queue | owner | popped by |
//! |---|---|---|
//! | `pending_animations` — `AnimNode{motion, num_anims}`, appended at the tail | [`MotionTableManager`] | `AnimationDone` / `CheckForCompletedMotions` |
//! | `pending_motions` — `{context_id, command, jump_error}`, a FIFO | [`MotionInterp`] | `MotionDone`, which *"pops the head without looking at what it is"* |
//!
//! *"The two stay in step only because every push is a pair … A client that
//! pushes one and not the other desynchronises silently."* Every push here IS
//! a pair: [`MotionInterp::do_interpreted_motion`] pushes its node only when
//! the table side returned success and pushed its own.
//!
//! # What is NOT here
//!
//! The sequence's velocity/omega are held and never applied (`seq.rs`'s module
//! docs: §3.13's NULL-offset mode); `contact_allows_move` and the four-command
//! order of `apply_interpreted_movement` (§3.16) are the physics object's, which
//! has the contact bits — `ac_physics::object::PhysicsObj::apply_raw` issues
//! them through [`MotionInterp`]. The "object has no cell" tail of every
//! `CMotionInterp` exit path (§3.16 item 2) is not modelled: the caller's object
//! always has a cell. `jump_error` is the code `movement.md` §3.7.1 (4) states
//! `DoInterpretedMotion` stores — *"`motion_allows_jump(the motion being
//! queued)`, or, when that is 0 and the motion does not carry bit
//! `0x10000000`, `motion_allows_jump(the current forward command)`"* —
//! computed by the physics object (which owns `motion_allows_jump` and the
//! forward command) and handed in per push; the two stops and
//! `enter_default_state` push 0, as `add_to_queue`'s other callers do (item
//! LG2, U51).

use std::collections::{BTreeMap, VecDeque};
use std::sync::Arc;

use ac_dat::motion::{MotionData, MotionTable};
use ac_types::DataId;

use crate::seq::{FrameCrossing, Sequence};

/// `movement.md` §3.1's class bits, as §3.15 masks them.
pub mod class {
    pub const STYLE: u32 = 0x8000_0000;
    pub const CYCLIC: u32 = 0x4000_0000;
    pub const MODIFIER: u32 = 0x2000_0000;
    pub const ACTION: u32 = 0x1000_0000;
}

/// `Ready 0x41000003` — what BOTH stop arms queue (§3.15.2), and the seed
/// node of every fresh object (§3.15.6).
pub const READY: u32 = 0x4100_0003;
/// `Dead 0x40000011` (§3.1 CORRECTED, A·R184): `DoInterpretedMotion` runs
/// `RemoveLinkAnimations` before issuing it.
pub const DEAD: u32 = 0x4000_0011;
/// `Falling` — the no-contact substitute (`movement.md` §3.4).
pub const FALLING: u32 = 0x4000_0015;
/// `TurnRight` / `SideStepRight` — the stop keys of the turn and sidestep
/// slots (`movement.md` §3.16: a stop is issued through the slot's own key).
pub const TURN_RIGHT: u32 = 0x6500_000D;
pub const SIDE_STEP_RIGHT: u32 = 0x6500_000F;

/// `PerformMovement` answers (§3.15.2): a missing table is `7`, a refused
/// motion `0x43`; `DoInterpretedMotion` refuses an action with no contact with
/// `0x24` (§3.16 item 2).
pub const ERR_NO_TABLE: u32 = 7;
pub const ERR_REFUSED: u32 = 0x43;
pub const ERR_NO_CONTACT: u32 = 0x24;

/// `MotionState` (§3.1, §3.15.6): the motion table's bookkeeping mirror of
/// the interpreted state.
#[derive(Debug, Clone, PartialEq)]
pub struct MotionState {
    pub style: u32,
    pub substate: u32,
    /// The substate's speed.
    pub substate_mod: f32,
    /// `(command, speed)` per active modifier, in the order added.
    pub modifiers: Vec<(u32, f32)>,
    /// `(command, speed)` per pending action, head first.
    pub actions: Vec<(u32, f32)>,
}

impl MotionState {
    /// `MotionState::remove_action_head` (§3.15.1).
    pub fn remove_action_head(&mut self) {
        if !self.actions.is_empty() {
            self.actions.remove(0);
        }
    }
}

/// One `pending_animations` node (§3.15.1): how many animations this motion
/// still owes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AnimNode {
    pub motion: u32,
    pub num_anims: u32,
}

/// One `MotionDone(motion, success)` report (§3.15.1), as
/// `MotionTableManager::AnimationDone` raises it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MotionDone {
    pub motion: u32,
    pub success: bool,
}

/// The `MovementStruct` types the motion table handles (§3.15.2): 2
/// `InterpretedCommand`, 4 `StopInterpretedCommand`, 5 `StopCompletely`.
/// The other six are routed away above the table and never reach it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Movement {
    Interpreted { motion: u32, speed: f32 },
    StopInterpreted { motion: u32, speed: f32 },
    StopCompletely,
}

/// `MotionTableManager` (§3.8, §3.15): the object's `MotionState`, its
/// `AnimNode` queue and the monotone `animation_counter`, over one `MTABLE`.
#[derive(Debug, Clone)]
pub struct MotionTableManager {
    table: Arc<MotionTable>,
    /// `ANIM` DID → its record's frame count — what `set_animation_id`'s clamp
    /// reads off the loaded record (§3.5). Supplied by the caller that owns the
    /// portal; a DID absent here contributes no node.
    frames: BTreeMap<u32, usize>,
    pub state: MotionState,
    pending: VecDeque<AnimNode>,
    animation_counter: u32,
}

impl MotionTableManager {
    /// A manager over `table`, its state seeded by [`Self::initialize_state`]
    /// once the caller hands it the sequence.
    pub fn new(table: Arc<MotionTable>, frames: BTreeMap<u32, usize>) -> MotionTableManager {
        let style = table.default_style;
        let substate = table.style_default(style).unwrap_or(READY);
        MotionTableManager {
            table,
            frames,
            state: MotionState {
                style,
                substate,
                substate_mod: 1.0,
                modifiers: Vec::new(),
                actions: Vec::new(),
            },
            pending: VecDeque::new(),
            animation_counter: 0,
        }
    }

    pub fn table(&self) -> &Arc<MotionTable> {
        &self.table
    }

    pub fn pending(&self) -> &VecDeque<AnimNode> {
        &self.pending
    }

    pub fn animation_counter(&self) -> u32 {
        self.animation_counter
    }

    /// `MotionTableManager::initialize_state` (§3.15.6): `SetDefaultState`
    /// (the modifier and action lists cleared, `style = default_style`,
    /// `substate = style_defaults[default_style]`, `substate_mod = 1.0`,
    /// `clear_physics` + `clear_animations` + `add_motion(cycle, 1.0)`,
    /// reporting `cycle.num_anims − 1`), then push `AnimNode{Ready, that
    /// count}` and `remove_redundant_links`. *"So a fresh object owes a `Ready`
    /// completion before it has done anything."*
    pub fn initialize_state(&mut self, seq: &mut Sequence) {
        let n = self.set_default_state(seq);
        self.add_to_queue(READY, n, seq);
    }

    fn set_default_state(&mut self, seq: &mut Sequence) -> u32 {
        let table = self.table.clone();
        self.state.modifiers.clear();
        self.state.actions.clear();
        self.state.style = table.default_style;
        self.state.substate = table.style_default(table.default_style).unwrap_or(READY);
        self.state.substate_mod = 1.0;
        seq.clear_physics();
        seq.clear_animations();
        let cycle = table.cycle(self.state.style, self.state.substate).cloned();
        let mut frames = frames_fn(&self.frames);
        seq.add_motion(cycle.as_ref(), 1.0, &mut frames);
        cycle.map_or(0, |c| (c.anims.len() as u32).saturating_sub(1))
    }

    /// `MotionTableManager::PerformMovement` (§3.15.2) — the only door. Both
    /// stop arms queue **`Ready`**, not the command being stopped.
    pub fn perform_movement(&mut self, ms: Movement, seq: &mut Sequence) -> Result<(), u32> {
        match ms {
            Movement::Interpreted { motion, speed } => {
                let n = self
                    .get_object_sequence(motion, seq, speed, false)
                    .ok_or(ERR_REFUSED)?;
                self.add_to_queue(motion, n, seq);
            }
            Movement::StopInterpreted { motion, speed } => {
                let n = self
                    .stop_sequence_motion(motion, speed, seq)
                    .ok_or(ERR_REFUSED)?;
                self.add_to_queue(READY, n, seq);
            }
            Movement::StopCompletely => {
                let n = self.stop_object_completely(seq);
                self.add_to_queue(READY, n, seq);
            }
        }
        Ok(())
    }

    // ---- selection (§3.6 CORRECTED, §3.15.2, §3.15.7) --------------------------

    /// `CMotionTable::GetObjectSequence` (§3.6, CORRECTED by A·R185) with its
    /// seventh argument `is_stop` (§3.15.2). `Some(num_anims)` on success — the
    /// count the queue node carries — `None` where the function returns 0.
    ///
    /// *"The four bullets read like a dispatch; the body is four SEQUENTIAL `if`
    /// blocks, each of which returns only when it succeeds, so a command that
    /// fails one arm is offered to the next"* — a refused cyclic arm falls to the
    /// action test, then the modifier test, and only that miss returns 0
    /// (§3.15.7 answer 2: `TurnRight` is a cycle from `Ready` and an overlay
    /// from a walk). A style command equal to the current style *"returns 1 at
    /// once with `*num_anims = 0`, before any lookup"* (answer 1) — the guard
    /// the caller does not have.
    pub fn get_object_sequence(
        &mut self,
        cmd: u32,
        seq: &mut Sequence,
        speed: f32,
        is_stop: bool,
    ) -> Option<u32> {
        let default = self.table.style_default(self.state.style)?;
        if cmd & class::STYLE != 0 && cmd == self.state.style {
            return Some(0);
        }
        // §3.15.2: re-commanding the style's default substate while the current
        // substate is a modifier-class command does nothing, unless the request
        // came from a stop. `*num_anims` keeps the entry zero.
        if cmd == default && !is_stop && self.state.substate & class::MODIFIER != 0 {
            return Some(0);
        }
        if cmd & class::STYLE != 0 {
            if let Some(n) = self.style_arm(cmd, seq, speed) {
                return Some(n);
            }
        }
        if cmd & class::CYCLIC != 0 {
            if let Some(n) = self.cyclic_arm(cmd, seq, speed, default) {
                return Some(n);
            }
        }
        if cmd & class::ACTION != 0 {
            if let Some(n) = self.action_arm(cmd, seq, speed, default) {
                return Some(n);
            }
        }
        if cmd & class::MODIFIER != 0 {
            return self.modifier_arm(cmd, seq, speed);
        }
        None
    }

    /// §3.6's style change: the new style's default substate and its cycle;
    /// `clear_physics` → `remove_cyclic_anims` → `add_motion` of (a) a link
    /// from the old substate to the old style's default, (b) a link from that
    /// to the new style, (c) a two-hop detour through `default_style` when the
    /// direct link is missing, (d) the new cycle; then the state and
    /// `re_modify`. `num_anims` = §3.15.4's `cycle + c + b + a − 1`. Speeds
    /// (§3.15.7 answer 6): *"the command speed, all three links … even though
    /// the detour's two `get_link` lookups use 1.0"*, and the cycle at the
    /// command speed. `clear_modifiers` when the incoming cycle carries
    /// `bitfield & 1` (§3.6 CORRECTED point 4). A `style_defaults[new_style]`
    /// miss returns `None` with nothing written (§3.6 CORRECTED, A·R286): the
    /// caller falls through the class tests, a bare style word misses all three,
    /// and `PerformMovement` answers `0x43` with nothing queued.
    fn style_arm(&mut self, new_style: u32, seq: &mut Sequence, speed: f32) -> Option<u32> {
        let table = self.table.clone();
        let new_default = table.style_default(new_style)?;
        // Item RB2 — §3.6: a hit whose `cycles[(cmd, its default)]` is missing falls
        // through, exactly like a `style_defaults` miss — no `default_style` retry.
        let cycle = table.cycle_exact(new_style, new_default)?.clone();
        let old_style = self.state.style;
        let old_default = table.style_default(old_style)?;
        let a = self
            .get_link(
                old_style,
                self.state.substate,
                self.state.substate_mod,
                old_default,
                1.0,
            )
            .cloned();
        let direct = self
            .get_link(old_style, old_default, 1.0, new_style, 1.0)
            .cloned();
        let (b, c) = match direct {
            Some(b) => (Some(b), None),
            None => {
                let root = table.default_style;
                let root_default = table.style_default(root)?;
                (
                    self.get_link(old_style, old_default, 1.0, root, 1.0)
                        .cloned(),
                    self.get_link(root, root_default, 1.0, new_style, 1.0)
                        .cloned(),
                )
            }
        };
        if cycle.bitfield & 1 != 0 {
            self.state.modifiers.clear();
        }
        seq.clear_physics();
        seq.remove_cyclic_anims();
        let mut frames = frames_fn(&self.frames);
        seq.add_motion(a.as_ref(), speed, &mut frames);
        seq.add_motion(b.as_ref(), speed, &mut frames);
        seq.add_motion(c.as_ref(), speed, &mut frames);
        seq.add_motion(Some(&cycle), speed, &mut frames);
        drop(frames);
        let n = anims(&cycle) + anims_opt(&c) + anims_opt(&b) + anims_opt(&a);
        self.state.style = new_style;
        self.state.substate = new_default;
        self.state.substate_mod = speed;
        self.re_modify(seq);
        Some(n.saturating_sub(1))
    }

    /// §3.6's cyclic substate, in the binary's order (§3.15.7): the cycle
    /// lookup (with the `default_style` fallback), `is_allowed`'s refusal, THEN
    /// the retime test — the same command, the same speed sign **and
    /// `CSequence::has_anims`** (§3.6 CORRECTED point 3): `change_cycle_speed`,
    /// then `subtract_motion(old)` and `combine_motion(new)`, *"the animation keeps
    /// its phase"*, the count left at the entry zero. Otherwise
    /// `clear_modifiers` on a `bitfield & 1` cycle, clear + link + add, the
    /// three-clause push of the outgoing substate (answer 3), the state, and
    /// `re_modify` (answer 6 — what turns a held overlay back into the
    /// turn-in-place cycle when forward is released). `num_anims` =
    /// `cycle + link2 + link1 − 1` (§3.15.4). Speeds: a direct link at the
    /// command speed, *"negated iff `state.substate_mod < 0 && speed > 0`"*;
    /// the detour's out-link at `state.substate_mod`, its in-link at the
    /// command speed; the cycle at the command speed.
    fn cyclic_arm(
        &mut self,
        cmd: u32,
        seq: &mut Sequence,
        speed: f32,
        default: u32,
    ) -> Option<u32> {
        let table = self.table.clone();
        let cycle = table.cycle(self.state.style, cmd)?.clone();
        if !cycle.allowed_from(self.state.substate, default) {
            return None;
        }
        let old = self.state.substate_mod;
        if cmd == self.state.substate && (speed >= 0.0) == (old >= 0.0) && seq.has_anims() {
            let f = if speed.abs() <= crate::seq::F_EPSILON && old.abs() <= crate::seq::F_EPSILON {
                0.0
            } else {
                speed / old
            };
            seq.multiply_cyclic_animation_fr(f);
            seq.subtract_motion(&cycle, old);
            seq.combine_motion(&cycle, speed);
            self.state.substate_mod = speed;
            return Some(0);
        }
        if cycle.bitfield & 1 != 0 {
            self.state.modifiers.clear();
        }
        let style = self.state.style;
        let from = self.state.substate;
        let direct = self.get_link(style, from, old, cmd, speed).cloned();
        let links: Vec<(MotionData, f32)> = match direct {
            Some(l) => {
                let s = if old < 0.0 && speed > 0.0 {
                    -speed
                } else {
                    speed
                };
                vec![(l, s)]
            }
            None => {
                let mut v = Vec::new();
                if let Some(o) = self.get_link(style, from, old, default, 1.0).cloned() {
                    v.push((o, old));
                }
                if let Some(i) = self.get_link(style, default, 1.0, cmd, speed).cloned() {
                    v.push((i, speed));
                }
                v
            }
        };
        seq.clear_physics();
        seq.remove_cyclic_anims();
        let mut frames = frames_fn(&self.frames);
        for (l, s) in &links {
            seq.add_motion(Some(l), *s, &mut frames);
        }
        seq.add_motion(Some(&cycle), speed, &mut frames);
        drop(frames);
        let n = anims(&cycle) + links.iter().map(|(l, _)| anims(l)).sum::<u32>();
        // §3.15.7 answer 3: `add_modifier_no_check` under THREE clauses — the
        // outgoing substate differs from the incoming command, it carries the
        // modifier class bit, and the incoming command is not the style's
        // default substate (a stop always re-enters with that default, so a stop
        // never pushes). At the HEAD, unchecked, as the binary does.
        if from != cmd && from & class::MODIFIER != 0 && default != cmd {
            self.state.modifiers.insert(0, (from, old));
        }
        self.state.substate = cmd;
        self.state.substate_mod = speed;
        self.re_modify(seq);
        Some(n.saturating_sub(1))
    }

    /// §3.6's action (§3.17(b)): the current substate's cycle must exist; the
    /// link into the action — direct, or out → in → back through the style's
    /// default — `MotionState::add_action`, `clear_physics`,
    /// `remove_cyclic_anims`, `add_motion(link, speed)`, `add_motion(the
    /// substate's cycle, substate_mod)`, `re_modify`. `num_anims` = the link's
    /// count alone (no −1: the cycle behind it is not counted), or the three
    /// detour links' sum. Speeds (§3.15.7 answer 6): the direct link at the
    /// command speed; the detour's out- and back-links at 1.0, its in-link at
    /// the command speed; the cycle at `state.substate_mod`.
    fn action_arm(
        &mut self,
        cmd: u32,
        seq: &mut Sequence,
        speed: f32,
        default: u32,
    ) -> Option<u32> {
        let table = self.table.clone();
        let style = self.state.style;
        let substate = self.state.substate;
        let sm = self.state.substate_mod;
        let cycle = table.cycle(style, substate)?.clone();
        let direct = self.get_link(style, substate, sm, cmd, speed).cloned();
        let (links, n) = match direct {
            Some(l) => {
                let n = anims(&l);
                (vec![(l, speed)], n)
            }
            None => {
                let out = self.get_link(style, substate, sm, default, 1.0).cloned();
                let inl = self.get_link(style, default, 1.0, cmd, speed)?.clone();
                let back = self.get_link(style, default, 1.0, substate, sm).cloned();
                let n = anims_opt(&out) + anims(&inl) + anims_opt(&back);
                let mut v = Vec::new();
                if let Some(o) = out {
                    v.push((o, 1.0));
                }
                v.push((inl, speed));
                if let Some(b) = back {
                    v.push((b, 1.0));
                }
                (v, n)
            }
        };
        self.state.actions.push((cmd, speed));
        seq.clear_physics();
        seq.remove_cyclic_anims();
        let mut frames = frames_fn(&self.frames);
        for (l, s) in &links {
            seq.add_motion(Some(l), *s, &mut frames);
        }
        seq.add_motion(Some(&cycle), sm, &mut frames);
        drop(frames);
        self.re_modify(seq);
        Some(n)
    }

    /// §3.6's modifier (§3.15.7 answer 4): the current substate's cycle must
    /// exist and not carry `bitfield & 1`; `modifiers[(style, cmd)]` then
    /// `modifiers[cmd]`; `add_modifier` — which *"returns 0 when the command is
    /// already on the list (or equals the current substate)"* — and on that
    /// failure `StopSequenceMotion(cmd, 1.0)` (the stored speed subtracted, the
    /// node unlinked, no animation touched) then `add_modifier` again; then
    /// `combine_motion` at the new speed. *"One subtract, one combine, never a
    /// double add"*; `num_anims` stays 0.
    fn modifier_arm(&mut self, cmd: u32, seq: &mut Sequence, speed: f32) -> Option<u32> {
        let table = self.table.clone();
        let sub_cycle = table.cycle(self.state.style, self.state.substate)?;
        if sub_cycle.bitfield & 1 != 0 {
            return None;
        }
        let md = table.modifier(self.state.style, cmd)?.clone();
        if !self.add_modifier(cmd, speed) {
            let _ = self.stop_sequence_motion(cmd, 1.0, seq);
            if !self.add_modifier(cmd, speed) {
                return None;
            }
        }
        seq.combine_motion(&md, speed);
        Some(0)
    }

    /// `MotionState::add_modifier`: at the HEAD of the list (the list is
    /// push-at-head throughout, §4); fails when the command is already listed
    /// or equals the current substate.
    fn add_modifier(&mut self, cmd: u32, speed: f32) -> bool {
        if cmd == self.state.substate || self.state.modifiers.iter().any(|(c, _)| *c == cmd) {
            return false;
        }
        self.state.modifiers.insert(0, (cmd, speed));
        true
    }

    /// `re_modify` (§3.15.7 answer 6, §4): *"takes the LIVE state's modifier
    /// head, removes it from the live state and from a private deep copy it
    /// made on entry, and re-issues it through `GetObjectSequence` with
    /// `is_stop = 0`, looping while the copy is non-empty"*. Because the
    /// re-issue pushes the modifier back at the head, with two or more
    /// modifiers it re-applies the newest once per entry and never reaches the
    /// others — retail's, reproduced.
    fn re_modify(&mut self, seq: &mut Sequence) {
        let entries = self.state.modifiers.len();
        for _ in 0..entries {
            if self.state.modifiers.is_empty() {
                break;
            }
            let (cmd, speed) = self.state.modifiers.remove(0);
            let _ = self.get_object_sequence(cmd, seq, speed, false);
        }
    }

    /// `get_link(style, from, from_speed, to, to_speed)` (§3.6): forwards
    /// (both speeds ≥ 0) `links[(style, from)][to]`, otherwise
    /// `links[(style, to)][from]` — a *different table entry*, with its own
    /// asymmetric fallback.
    fn get_link(
        &self,
        style: u32,
        from: u32,
        from_speed: f32,
        to: u32,
        to_speed: f32,
    ) -> Option<&MotionData> {
        if from_speed >= 0.0 && to_speed >= 0.0 {
            self.table.link(style, from, to)
        } else {
            self.table.link_reverse(style, from, to)
        }
    }

    /// `StopObjectMotion` = `StopSequenceMotion` (§3.15.2): a cyclic substate
    /// equal to the current one re-enters `GetObjectSequence(style default,
    /// speed 1.0, is_stop)` — *"stopping a locomotion command is starting the
    /// style's standing command at speed 1.0"*; a modifier on the list is
    /// `subtract_motion` + `remove_modifier` with `n` staying 0; anything else
    /// is 0 → `0x43`.
    pub fn stop_sequence_motion(
        &mut self,
        cmd: u32,
        _speed: f32,
        seq: &mut Sequence,
    ) -> Option<u32> {
        if cmd & class::CYCLIC != 0 && cmd == self.state.substate {
            let default = self.table.style_default(self.state.style)?;
            return self.get_object_sequence(default, seq, 1.0, true);
        }
        if cmd & class::MODIFIER != 0 {
            if let Some(pos) = self.state.modifiers.iter().position(|(c, _)| *c == cmd) {
                let (_, stored) = self.state.modifiers[pos];
                let md = self.table.modifier(self.state.style, cmd)?.clone();
                seq.subtract_motion(&md, stored);
                self.state.modifiers.remove(pos);
                return Some(0);
            }
        }
        None
    }

    /// `StopObjectCompletely` (§3.15.2): `StopSequenceMotion` over the
    /// modifier list until it is empty, then the substate; the `n` that
    /// reaches the queue is the substate stop's.
    fn stop_object_completely(&mut self, seq: &mut Sequence) -> u32 {
        while let Some(&(cmd, speed)) = self.state.modifiers.first() {
            let before = self.state.modifiers.len();
            let _ = self.stop_sequence_motion(cmd, speed, seq);
            if self.state.modifiers.len() == before {
                // §4 (A·R185): retail's loop is UNBOUNDED here — a listed
                // modifier with no table entry spins it forever. No shipped
                // table reaches it; this client drops the entry instead of
                // hanging ([DERIVED] a stated divergence, the C1b map §3).
                self.state.modifiers.remove(0);
            }
        }
        let substate = self.state.substate;
        let sm = self.state.substate_mod;
        self.stop_sequence_motion(substate, sm, seq).unwrap_or(0)
    }

    // ---- the queue (§3.15.4, §3.15.5) ---------------------------------------------

    /// `MotionTableManager::add_to_queue`: push the node at the tail, then
    /// `remove_redundant_links`.
    fn add_to_queue(&mut self, motion: u32, num_anims: u32, seq: &mut Sequence) {
        self.pending.push_back(AnimNode { motion, num_anims });
        self.remove_redundant_links(seq);
    }

    /// `remove_redundant_links` (§3.15.5): *"a command that returns you to a
    /// state already queued makes everything queued in between pointless, and
    /// retail throws it away."* A plain cyclic substate looks back for the same
    /// motion with `num_anims != 0` under stop mask `0xB0000000`; a style
    /// change for the same motion (any count) under `0x70000000`; actions and
    /// modifiers never collapse.
    fn remove_redundant_links(&mut self, seq: &mut Sequence) {
        if self.pending.is_empty() {
            return;
        }
        let mut i = self.pending.len() - 1;
        while self.pending[i].num_anims == 0 {
            if i == 0 {
                return;
            }
            i -= 1;
        }
        let m = self.pending[i].motion;
        let (stop_mask, any_count) = if m & class::CYCLIC != 0 && m & class::MODIFIER == 0 {
            (0xB000_0000u32, false)
        } else if m & class::STYLE != 0 {
            (0x7000_0000u32, true)
        } else {
            return;
        };
        let mut j = i;
        let mut matched = None;
        while j > 0 {
            j -= 1;
            let n = self.pending[j];
            if n.motion == m && (any_count || n.num_anims != 0) {
                matched = Some(j);
                break;
            }
            if n.num_anims != 0 && n.motion & stop_mask != 0 {
                return;
            }
        }
        if let Some(j) = matched {
            self.truncate_animation_list(j, seq);
        }
    }

    /// `truncate_animation_list(match)` (§3.15.5): every node from the tail
    /// back to, but not including, the match has its count summed and zeroed,
    /// and the sequence drops that many nodes from before `first_cyclic`.
    fn truncate_animation_list(&mut self, matched: usize, seq: &mut Sequence) {
        let mut total = 0u32;
        for n in self.pending.iter_mut().skip(matched + 1) {
            total += n.num_anims;
            n.num_anims = 0;
        }
        seq.remove_link_animations(total as usize);
    }

    /// `MotionTableManager::AnimationDone(success)` (§3.15.4): the monotone
    /// counter, decremented by each node it satisfies, so several nodes can
    /// complete on one animation and the surplus carries.
    pub fn animation_done(&mut self, success: bool) -> Vec<MotionDone> {
        if self.pending.is_empty() {
            return Vec::new();
        }
        self.animation_counter += 1;
        self.pop_satisfied(success)
    }

    /// `CheckForCompletedMotions` (§3.15.4): the same loop without the
    /// increment — every head whose `num_anims` is already met reports
    /// `success = 1`.
    pub fn check_for_completed_motions(&mut self) -> Vec<MotionDone> {
        self.pop_satisfied(true)
    }

    fn pop_satisfied(&mut self, success: bool) -> Vec<MotionDone> {
        let mut out = Vec::new();
        while let Some(head) = self.pending.front().copied() {
            if self.animation_counter < head.num_anims {
                break;
            }
            if head.motion & class::ACTION != 0 {
                self.state.remove_action_head();
            }
            out.push(MotionDone {
                motion: head.motion,
                success,
            });
            self.animation_counter -= head.num_anims;
            self.pending.pop_front();
        }
        if self.pending.is_empty() {
            self.animation_counter = 0;
        }
        out
    }

    /// `CPhysicsObj::RemoveLinkAnimations` (§3.15.3's cutters):
    /// `CSequence::remove_all_link_animations` + drain the whole pending queue
    /// with `AnimationDone(success = 0)`.
    pub fn remove_link_animations(&mut self, seq: &mut Sequence) -> Vec<MotionDone> {
        seq.remove_all_link_animations();
        self.drain(false)
    }

    /// `MotionTableManager::HandleExitWorld`: the same drain, sequence untouched.
    pub fn handle_exit_world(&mut self) -> Vec<MotionDone> {
        self.drain(false)
    }

    fn drain(&mut self, success: bool) -> Vec<MotionDone> {
        let mut out = Vec::new();
        // Each call increments the counter, so a finite queue always empties.
        while !self.pending.is_empty() {
            out.extend(self.animation_done(success));
        }
        out
    }
}

/// The `set_animation_id` frame-count lookup over the preloaded map — a borrow
/// of the map alone, so the arms can write the state while it lives.
fn frames_fn(map: &BTreeMap<u32, usize>) -> impl FnMut(DataId) -> Option<usize> + '_ {
    move |did| map.get(&did.raw()).copied()
}

fn anims(md: &MotionData) -> u32 {
    md.anims.len() as u32
}

fn anims_opt(md: &Option<MotionData>) -> u32 {
    md.as_ref().map_or(0, anims)
}

/// One `pending_motions` node (§3.15.1): `{context_id, motion,
/// jump_error_code}` — `movement.md` §3.7.1 (4)'s `MotionNode`, whose
/// `jump_error_code` `jump_is_allowed`'s fourth arm reads off the HEAD.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PendingMotion {
    pub context_id: u32,
    pub command: u32,
    pub jump_error: u32,
}

/// What one object's motion path produced since the caller last drained it:
/// the frames its sequence left (for the hook queue, §3.4.2) and the
/// `MotionDone` reports the AnimDone hooks raised (§3.15.1).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct MotionEvents {
    pub crossings: Vec<FrameCrossing>,
    pub done: Vec<MotionDone>,
    /// Actions `MotionDone` erased from the reporting side — the caller
    /// removes them from BOTH of its motion states (§3.15.1).
    pub actions_completed: Vec<u32>,
}

/// The four commands `apply_interpreted_movement` issues (`movement.md` §3.4,
/// §3.16): the style, the forward slot, the sidestep slot (0 = stop) and the
/// turn slot (0 = stop), each with its speed. The one shape every creature's
/// `0xF74C` type-0 state and the local player's raw-state edges reduce to.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct InterpretedCommands {
    pub style: u32,
    pub forward: u32,
    pub forward_speed: f32,
    pub sidestep: u32,
    pub sidestep_speed: f32,
    pub turn: u32,
    pub turn_speed: f32,
}

impl MotionEvents {
    pub fn is_empty(&self) -> bool {
        self.crossings.is_empty() && self.done.is_empty() && self.actions_completed.is_empty()
    }
}

/// `CMotionInterp`'s table-facing half + the object's `CSequence` (§3.16):
/// the reporting FIFO kept in lockstep with the manager's queue, the three
/// `Do`/`Stop` verbs, the per-step drain and the clock.
#[derive(Debug, Clone)]
pub struct MotionInterp {
    pub manager: MotionTableManager,
    pub seq: Sequence,
    pending_motions: VecDeque<PendingMotion>,
    pub events: MotionEvents,
    /// **Item DG3e (`animation.md` §3.15.8)** — the root motion of each
    /// animation, keyed by anim id: `pos_frames[i].origin`, the per-frame
    /// object-local ground delta. Attached by the caller (who owns the ANIM
    /// records — `acre::motions` / `playerpose`); an anim absent here (or an
    /// animation with no `pos_frames`, e.g. every LINK and the `Ready`/turn
    /// cycles) contributes **zero** translation.
    roots: BTreeMap<u32, Arc<Vec<[f32; 3]>>>,
    /// The object-local translation the frames crossed by the last
    /// [`Self::update`] compose (§3.15.8: one `pos_frames` delta per frame left,
    /// `+1` forward / `−1` backward). Read by the physics step, reset each update.
    step_root: [f32; 3],
    /// **Item QM1 (`physics/quantum.md` §3.3 step 8 / step 15)** — the
    /// `AnimDoneHook`s this quantum's `CSequence::update` QUEUED
    /// (`animation.md` §3.15.4: `anim_done_hook` is pushed onto the object's
    /// hook array, not executed). They fire in [`Self::process_hooks`], the
    /// last act of `UpdatePositionInternal`, BEFORE the transition.
    anim_done_pending: u32,
}

impl MotionInterp {
    /// `CMotionInterp::enter_default_state` (§3.15.6): both motion states
    /// default-constructed by the caller, `InitializeMotionTables`
    /// ([`MotionTableManager::initialize_state`]), then push `{0, Ready, 0}`.
    /// The `LeaveGround` it ends with is the caller's (it re-applies the
    /// movement, which needs the contact bits).
    pub fn new(table: Arc<MotionTable>, frames: BTreeMap<u32, usize>) -> MotionInterp {
        let mut manager = MotionTableManager::new(table, frames);
        let mut seq = Sequence::empty();
        manager.initialize_state(&mut seq);
        let mut pending_motions = VecDeque::new();
        pending_motions.push_back(PendingMotion {
            context_id: 0,
            command: READY,
            jump_error: 0,
        });
        MotionInterp {
            manager,
            seq,
            pending_motions,
            events: MotionEvents::default(),
            roots: BTreeMap::new(),
            step_root: [0.0; 3],
            anim_done_pending: 0,
        }
    }

    /// **Item DG3e** — attach the per-anim `pos_frames` root motion (`animation.md`
    /// §3.15.8). The caller passes `anim id → [pos_frames[i].origin ; num_frames]`,
    /// so [`Self::update`] can compose the frames it crosses. An anim not in the
    /// map contributes zero (a rootless link, `Ready`, a turn cycle).
    pub fn set_roots(&mut self, roots: BTreeMap<u32, Arc<Vec<[f32; 3]>>>) {
        self.roots = roots;
    }

    /// **Item DG3e** — the object-local translation the last [`Self::update`]
    /// composed from the PLAYING animations' `pos_frames` (§3.15.8). Zero when no
    /// crossed animation carries root motion.
    pub fn step_root(&self) -> [f32; 3] {
        self.step_root
    }

    pub fn pending_motions(&self) -> &VecDeque<PendingMotion> {
        &self.pending_motions
    }

    /// `CSequence::get_curr_animframe`'s selector (§3.10): the animation
    /// playing and the floored frame, or `None` (the placement frame).
    pub fn current(&self) -> Option<(DataId, i64)> {
        self.seq.current()
    }

    /// `CMotionInterp::DoInterpretedMotion` (§3.16 item 2). `contact_allowed`
    /// is `contact_allows_move(cmd)` as the physics object evaluates it: false
    /// refuses an action with `0x24` and, for anything else, *"falls through
    /// to a path that writes the interpreted state and returns 0 having queued
    /// nothing"*. `Dead` runs `RemoveLinkAnimations` first. On success the
    /// reporting node is pushed — carrying `jump_error`, §3.7.1 (4)'s stored
    /// `jump_error_code` (item LG2, U51) — and `CheckForCompletedMotions` runs
    /// synchronously (the end of every `CMotionInterp::PerformMovement` arm).
    pub fn do_interpreted_motion(
        &mut self,
        cmd: u32,
        speed: f32,
        contact_allowed: bool,
        jump_error: u32,
    ) -> Result<(), u32> {
        let r = if !contact_allowed {
            if cmd & class::ACTION != 0 {
                Err(ERR_NO_CONTACT)
            } else {
                Ok(())
            }
        } else {
            if cmd == DEAD {
                self.remove_link_animations();
            }
            let r = self
                .manager
                .perform_movement(Movement::Interpreted { motion: cmd, speed }, &mut self.seq);
            if r.is_ok() {
                self.pending_motions.push_back(PendingMotion {
                    context_id: 0,
                    command: cmd,
                    jump_error,
                });
            }
            r
        };
        // `CMotionInterp::PerformMovement` drains at the end of all five arms,
        // whatever `DoInterpretedMotion` answered.
        self.check_for_completed_motions();
        r
    }

    /// `apply_interpreted_movement` (`movement.md` §3.4 CORRECTED, §3.16):
    /// the style issued unconditionally, then one of three shapes — no
    /// contact for the forward command (`allows` false): `Falling`, then the
    /// turn slot; a standing long jump charging: `Ready` at 1.0, the sidestep
    /// slot stopped, the turn slot; otherwise the forward command, the
    /// sidestep slot (issued under its own contact answer, or stopped), the
    /// turn slot (issued or stopped). `allows` is `contact_allows_move` as the
    /// object evaluates it; `jump_error` is §3.7.1 (4)'s stored
    /// `jump_error_code` for the motion being queued, as the object computes
    /// it (item LG2, U51). ONE body for every creature (item C4).
    pub fn apply_interpreted(
        &mut self,
        c: &InterpretedCommands,
        allows: &dyn Fn(u32) -> bool,
        jump_error: &dyn Fn(u32) -> u32,
        charging: bool,
    ) {
        let _ = self.do_interpreted_motion(c.style, 1.0, true, jump_error(c.style));
        if !allows(c.forward) {
            let _ = self.do_interpreted_motion(FALLING, 1.0, true, jump_error(FALLING));
            self.apply_turn(c, jump_error);
            return;
        }
        if charging {
            let _ = self.do_interpreted_motion(READY, 1.0, true, jump_error(READY));
            let _ = self.stop_interpreted_motion(SIDE_STEP_RIGHT, c.sidestep_speed);
            self.apply_turn(c, jump_error);
            return;
        }
        let _ = self.do_interpreted_motion(c.forward, c.forward_speed, true, jump_error(c.forward));
        if c.sidestep != 0 {
            let _ = self.do_interpreted_motion(
                c.sidestep,
                c.sidestep_speed,
                allows(c.sidestep),
                jump_error(c.sidestep),
            );
        } else {
            let _ = self.stop_interpreted_motion(SIDE_STEP_RIGHT, c.sidestep_speed);
        }
        self.apply_turn(c, jump_error);
    }

    fn apply_turn(&mut self, c: &InterpretedCommands, jump_error: &dyn Fn(u32) -> u32) {
        if c.turn != 0 {
            let _ = self.do_interpreted_motion(c.turn, c.turn_speed, true, jump_error(c.turn));
        } else {
            let _ = self.stop_interpreted_motion(TURN_RIGHT, c.turn_speed);
        }
    }

    /// `CMotionInterp::StopInterpretedMotion` (§3.16 item 3): pushes `Ready`,
    /// matching the table side's push — and only when the table side pushed.
    pub fn stop_interpreted_motion(&mut self, cmd: u32, speed: f32) -> Result<(), u32> {
        let r = self.manager.perform_movement(
            Movement::StopInterpreted { motion: cmd, speed },
            &mut self.seq,
        );
        if r.is_ok() {
            self.pending_motions.push_back(PendingMotion {
                context_id: 0,
                command: READY,
                jump_error: 0,
            });
        }
        self.check_for_completed_motions();
        r
    }

    /// `CMotionInterp::StopCompletely` (§3.16 item 3): the caller resets both
    /// motion states; this is `CPhysicsObj::StopCompletely_Internal`
    /// (`MovementStruct` type 5) and the `{0, Ready, jump_error}` push.
    pub fn stop_completely(&mut self) {
        let r = self
            .manager
            .perform_movement(Movement::StopCompletely, &mut self.seq);
        if r.is_ok() {
            self.pending_motions.push_back(PendingMotion {
                context_id: 0,
                command: READY,
                jump_error: 0,
            });
        }
        self.check_for_completed_motions();
    }

    /// `CPhysicsObj::RemoveLinkAnimations` reached from `HitGround` /
    /// `LeaveGround`, `set_hidden`, `enter_world` and the `Dead` command
    /// (§3.15.3): the links go, and every queued motion reports
    /// `success = 0`.
    pub fn remove_link_animations(&mut self) {
        let dones = self.manager.remove_link_animations(&mut self.seq);
        self.motion_done(dones);
    }

    /// `MotionTableManager::HandleExitWorld`.
    pub fn handle_exit_world(&mut self) {
        let dones = self.manager.handle_exit_world();
        self.motion_done(dones);
    }

    /// `CPartArray::HandleMovement` → `MotionTableManager::UseTime` →
    /// `CheckForCompletedMotions` (§3.15.4): once per physics step per object,
    /// the zero-animation drain.
    pub fn handle_movement(&mut self) {
        self.check_for_completed_motions();
    }

    fn check_for_completed_motions(&mut self) {
        let dones = self.manager.check_for_completed_motions();
        self.motion_done(dones);
    }

    /// `CPartArray::Update` → `CSequence::update(quantum, NULL)` for one
    /// physics step (§3.5, §3.13) — `physics/quantum.md` §3.3 **step 8**: the
    /// clock, the root motion, and the hooks QUEUED. The `AnimDone` hooks are
    /// counted here and fired by [`Self::process_hooks`] (**step 15**, the last
    /// act of `UpdatePositionInternal`, before the transition — `animation.md`
    /// §3.4.2 step 3, §3.15.4 [CONFIRMED — A·R215]). Until QM1 they fired
    /// inside this body, i.e. before the managers' `adjust_offset` (steps
    /// 10–12) instead of after them. The frames crossed land in
    /// [`Self::events`] at once (the owner queues their hooks).
    pub fn update(&mut self, quantum: f32) {
        let r = self.seq.update_report(quantum);
        // **Item DG3e (§3.15.8)** — the linear translation is the PLAYING node's
        // own `pos_frames`: one delta per frame crossed, forward (`dir +1`)
        // composed / backward (`dir −1`) subtracted. A crossing whose animation
        // has no root motion here (a link, `Ready`, a turn cycle) adds nothing.
        self.step_root = [0.0; 3];
        for c in &r.crossings {
            if let Some(pf) = self.roots.get(&c.anim.raw()) {
                if let Some(d) = pf.get(c.frame.max(0) as usize) {
                    let s = c.dir as f32;
                    self.step_root[0] += d[0] * s;
                    self.step_root[1] += d[1] * s;
                    self.step_root[2] += d[2] * s;
                }
            }
        }
        self.events.crossings.extend(r.crossings);
        self.anim_done_pending += r.anim_done;
    }

    /// `CPhysicsObj::process_hooks`' pass 2 for the anim-done hooks
    /// (`physics/quantum.md` §3.3 step 15): `AnimDoneHook::Execute` →
    /// `Hook_AnimDone` → `CPartArray::AnimationDone(1)` →
    /// `MotionTableManager::AnimationDone` → `MotionDone` (§3.15.4). Runs once
    /// per quantum after the managers and the physics, before the transition.
    /// Returns how many `AnimationDone`s fired.
    pub fn process_hooks(&mut self) -> u32 {
        let n = std::mem::take(&mut self.anim_done_pending);
        for _ in 0..n {
            let dones = self.manager.animation_done(true);
            self.motion_done(dones);
        }
        n
    }

    /// `CPhysicsObj::MotionDone` → `MovementManager::MotionDone` (drops the
    /// motion) → `CMotionInterp::MotionDone(success)`: pop the head of the
    /// reporting FIFO without looking at it; an action-class head is erased
    /// from both motion states as well (§3.15.1).
    fn motion_done(&mut self, reports: Vec<MotionDone>) {
        for r in reports {
            if let Some(p) = self.pending_motions.pop_front() {
                if p.command & class::ACTION != 0 {
                    self.events.actions_completed.push(p.command);
                }
            }
            self.events.done.push(r);
        }
    }

    /// Hand the caller everything since the last drain.
    pub fn take_events(&mut self) -> MotionEvents {
        std::mem::take(&mut self.events)
    }
}

#[cfg(test)]
mod tests;

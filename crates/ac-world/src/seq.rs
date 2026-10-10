//! A running motion: `physics/animation.md` §3.5's frame clock over §3.6's
//! assembled node list — `CSequence`.
//!
//! `animpose::pose` answers *"where are the parts at frame N"*. This answers
//! *"which frame are we on"* — the `CSequence` half. Together they are what
//! `collision.md` §3.13 needs when it says an opening door stops blocking
//! **because its leaf moves**: no state change is sent while a door swings
//! (`messages-inbound.md` §3.7.11), so the only thing that unblocks the body is
//! the animation actually playing out.
//!
//! # The list (A·R184, §3.15.3 — item C1)
//!
//! `CSequence`'s animation list is one `DLList` of `AnimSequenceNode`, and
//! **`first_cyclic` is the node `append_animation` appended last — the tail.**
//! Playback runs head → tail and, at the tail, `advance_to_next_animation`
//! wraps to `first_cyclic`, so *only the last animation loops; everything ahead
//! of it plays once*. That one field is the whole link/cycle distinction, and it
//! is what the four edits below act on:
//!
//! * [`Sequence::append_animation`] — push at the tail; `first_cyclic` := the tail.
//! * [`Sequence::remove_cyclic_anims`] — *"deletes the LOOPING animation, never
//!   the one-shot ahead of it"*: a new command issued during a link or action
//!   leaves it playing and queues behind it; one issued during the cycle takes
//!   effect at once — the playing node is deleted, `curr_anim` steps back to
//!   the previous node at its **ending** frame, or goes null.
//! * [`Sequence::remove_link_animations`] — unlink `n` nodes from immediately
//!   before `first_cyclic` (the newest links); a deleted `curr_anim` snaps to
//!   the top of the loop (§3.15.5's `truncate_animation_list`).
//! * [`Sequence::apricot`] — after every update, delete already-played nodes
//!   off the head until the head is `curr_anim` or `first_cyclic`.
//!
//! and the one gate: at the end of an animation, `update_internal` queues the
//! `AnimDone` hook **iff `anim_list.head != first_cyclic`** — *"the list still
//! holds more than one animation"* — so every link and action reports its
//! completion exactly once and **a looping cycle reports never** (§3.15.4).
//! [`Sequence::update_report`] counts those hooks; the queue that consumes them
//! is [`crate::motionqueue`].
//!
//! # Why the assembly is link-then-cycle, and what that cost to learn
//!
//! §3.6's cyclic-substate arm is *clear + link + add*: the transition
//! animation into the new substate, then the substate's own cycle. For a door
//! that ordering is not a nicety — it is the whole behaviour. Measured over the
//! 2015 portal by `cargo xtask parity dat-motion`:
//!
//! > 63 motion tables declare `On`/`Off`. **61 carry an `Off → On` LINK
//! > spanning 2–149 frames**, while the `On` **cycle** is a single held-open
//! > frame in 36 of them. The swing is the link.
//!
//! A client that played only the cycle would snap the leaf to open in one tick
//! and let the body through instantly. The same check reads the full `u32` the
//! commands resolve to ([`DOOR_ON`] / [`DOOR_OFF`]) off §3.2.1's rule that the
//! inner link hash is keyed by the full command, because `messages-inbound.md`
//! §3.7.11 gives only the serial.
//!
//! # What this deliberately does NOT do
//!
//! §3.5's clock also applies **root motion** (`pos_frames`, one delta per frame
//! crossed) and **`apply_physics`** (the sequence velocity/omega) onto an
//! offset Frame. Neither reaches an offset here: the velocity and omega are
//! HELD ([`Sequence::velocity`] / [`Sequence::omega`] — `set`, `combine`,
//! `subtract`, `clear` as §3.5/§3.6 state them) and applied by nobody, which is
//! §3.13's legal NULL-offset mode (*"the sequence still advances
//! `frame_number`, still crosses frames, still selects the pose and still
//! fires hooks; it simply contributes no translation or rotation"*). For a
//! door `dat-motion` asserts there is nothing to apply; for the local player
//! the body is moved by `ac_physics`' rate path and the offset is owed by the
//! unified-update item (the client ledger's row U42). **Hooks are half
//! here** (A·R111): the clock reports every frame it LEAVES as a
//! [`FrameCrossing`] — §3.4.2 step 1, `execute_hooks(frame, dir)` with `+1` in
//! the forward loop and `−1` in the backward one — and the caller that owns
//! the animation records queues and runs the hooks (§3.4.2 steps 2–3;
//! `acre::doors` for the door's `EtherealHook`, the player's effects queue
//! for his). Split that way because this type never holds an `Animation`,
//! only a frame count, and a hook's meaning is the object's, not the clock's.

use ac_dat::motion::{AnimData, MotionData, MotionTable};
use ac_types::DataId;

/// `physics/animation.md` §3.5's `get_starting_frame` epsilon — a node entered
/// backwards starts a hair inside `high_frame + 1`.
pub const F_EPSILON: f32 = 0.000_1;

/// The full `u32` commands a door's two poses resolve to (`dat-motion` reads
/// them off the DAT and asserts them; `messages-inbound.md` §3.7.11 gives the
/// serials `0x0B` / `0x0C` and not the class byte). CYCLIC class,
/// `movement.md` §3.1's `0x40000000`.
pub const DOOR_ON: u32 = 0x4000_000B;
pub const DOOR_OFF: u32 = 0x4000_000C;

/// One `AnimSequenceNode` (§3.5): an animation and the clamped, speed-scaled
/// range to play it over.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SeqNode {
    pub anim: DataId,
    /// After `AnimSequenceNode::set_animation_id`'s clamp — always a non-empty
    /// range.
    pub low: i32,
    pub high: i32,
    /// Already multiplied by the command's speed; **signed**, and negative
    /// plays the node backwards.
    pub framerate: f32,
}

impl SeqNode {
    /// §3.5: `get_starting_frame() = framerate >= 0 ? low : high + 1 - F_EPSILON`.
    pub fn starting_frame(&self) -> f32 {
        if self.framerate >= 0.0 {
            self.low as f32
        } else {
            self.high as f32 + 1.0 - F_EPSILON
        }
    }

    /// §3.5: `get_ending_frame() = framerate >= 0 ? high + 1 - F_EPSILON : low`.
    pub fn ending_frame(&self) -> f32 {
        if self.framerate >= 0.0 {
            self.high as f32 + 1.0 - F_EPSILON
        } else {
            self.low as f32
        }
    }

    /// `AnimSequenceNode::multiply_framerate(f)` (§3.5): scale the rate, and
    /// **swap `low_frame` and `high_frame` when `f < 0`**.
    pub fn multiply_framerate(&mut self, f: f32) {
        self.framerate *= f;
        if f < 0.0 {
            std::mem::swap(&mut self.low, &mut self.high);
        }
    }
}

/// One frame the clock LEFT during an [`Sequence::update`] — `animation.md`
/// §3.4.2 step 1. Forward, crossing `i → i+1` leaves frame `i` with `dir = +1`;
/// backward, crossing `i → i−1` leaves frame `i` with `dir = −1`. The frame's
/// hooks whose `direction` is 0 or equals `dir` are the ones that fire.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FrameCrossing {
    pub anim: DataId,
    pub frame: i64,
    pub dir: i32,
}

/// What one [`Sequence::update_report`] did: the frames it left, in order,
/// and how many `AnimDone` hooks `update_internal` queued (§3.15.4's
/// `head != first_cyclic` gate, one per animation that ended behind another).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SeqUpdate {
    pub crossings: Vec<FrameCrossing>,
    pub anim_done: u32,
}

/// An assembled, running motion — `CSequence`.
#[derive(Debug, Clone, PartialEq)]
pub struct Sequence {
    nodes: Vec<SeqNode>,
    /// §3.15.3's `first_cyclic` — the node appended LAST, which the clock wraps
    /// to instead of ending. `None` only while the list is empty or between
    /// `remove_cyclic_anims` and the next append.
    first_cyclic: Option<usize>,
    /// `curr_anim` — `None` when the list is empty (or §3.15.3's "no previous
    /// node" case, which the next append resolves).
    curr: Option<usize>,
    frame_number: f32,
    /// Has the clock reached the looping cycle at least once? For a door that
    /// is "the leaf has finished swinging", which is the only completion
    /// question this milestone asks.
    reached_cycle: bool,
    /// `CSequence`'s velocity (object-local m/s) — SET by `add_motion`,
    /// accumulated by `combine_motion`, zeroed by `clear_physics` (§3.5, §3.6).
    /// Held, not applied — see the module docs.
    pub velocity: [f32; 3],
    /// `CSequence`'s omega (object-local rad/s), the same way.
    pub omega: [f32; 3],
}

impl Sequence {
    /// Build a sequence from an explicit node list. `first_cyclic` is the index
    /// the clock wraps to when the last node finishes — for a list built by
    /// `append_animation` that is the tail (§3.15.3), which is what
    /// [`Sequence::assemble`] and [`Sequence::seed`] pass.
    pub fn new(nodes: Vec<SeqNode>, first_cyclic: usize) -> Option<Sequence> {
        if nodes.is_empty() || first_cyclic >= nodes.len() {
            return None;
        }
        let frame_number = nodes[0].starting_frame();
        Some(Sequence {
            nodes,
            first_cyclic: Some(first_cyclic),
            curr: Some(0),
            frame_number,
            reached_cycle: first_cyclic == 0,
            velocity: [0.0; 3],
            omega: [0.0; 3],
        })
    }

    /// An empty sequence — `CSequence` before `SetDefaultState` (§3.15.6);
    /// [`Sequence::update`] on it applies physics only (§3.5's first branch).
    pub fn empty() -> Sequence {
        Sequence {
            nodes: Vec::new(),
            first_cyclic: None,
            curr: None,
            frame_number: 0.0,
            reached_cycle: false,
            velocity: [0.0; 3],
            omega: [0.0; 3],
        }
    }

    /// §3.6's cyclic-substate assembly, reduced to the arms a door takes:
    /// `get_link(style, from, to)` then `cycles[(style, to)]`.
    ///
    /// `frames` resolves an ANIM DID to its frame count — §3.5's clamp lives in
    /// `set_animation_id`, which loads the record, so the caller supplies the
    /// only thing this needs from the portal. A DID it cannot resolve
    /// contributes no node rather than failing: the same tolerance the static
    /// geometry path has for a missing model.
    ///
    /// `None` when neither route resolves to a single node — there is then no
    /// motion to play and the caller should leave the parts where they are.
    pub fn assemble<F>(
        table: &MotionTable,
        style: u32,
        from: u32,
        to: u32,
        mut frames: F,
    ) -> Option<Sequence>
    where
        F: FnMut(DataId) -> Option<usize>,
    {
        let mut s = Sequence::empty();
        if let Some(link) = table.link(style, from, to) {
            s.add_motion(Some(link), 1.0, &mut frames);
        }
        if let Some(cycle) = table.cycle(style, to) {
            s.add_motion(Some(cycle), 1.0, &mut frames);
        }
        s.has_anims().then_some(s)
    }

    /// §3.6's `SetDefaultState`: seed a **fresh** object at a substate's own
    /// cycle, with **no link**.
    ///
    /// This is what a create means. `messages-inbound.md` §3.7.11's table shows
    /// a door's create carrying its current pose as the `forward_command` —
    /// `Off` for 232,954 of 232,955 solid ones and `On` for 9,061 of 9,266
    /// ethereal ones — and an object that has just appeared has no substate to
    /// transition *from*. Playing a link there would swing a door that was
    /// already open when we first saw it.
    pub fn seed<F>(table: &MotionTable, style: u32, command: u32, mut frames: F) -> Option<Sequence>
    where
        F: FnMut(DataId) -> Option<usize>,
    {
        let mut s = Sequence::empty();
        s.add_motion(Some(table.cycle(style, command)?), 1.0, &mut frames);
        s.has_anims().then_some(s)
    }

    // ---- the four edits and the physics half (§3.5, §3.15.3) --------------------

    /// `CSequence::append_animation` (§3.15.3, CORRECTED by A·R185): insert at
    /// the tail, `first_cyclic` := that node, and *only if `curr_anim` is null*
    /// make the list's HEAD current with `frame_number =
    /// get_starting_frame()` — `low_frame` forwards, **`high_frame + 1 −
    /// F_EPSILON` backwards** (§3.15.7 answer 5: seeded at 0, the backpedal's
    /// reverse link would end on its first quantum and never play).
    pub fn append_animation(&mut self, node: SeqNode) {
        self.nodes.push(node);
        let tail = self.nodes.len() - 1;
        self.first_cyclic = Some(tail);
        if self.curr.is_none() {
            self.curr = Some(0);
            self.frame_number = self.nodes[0].starting_frame();
            self.reached_cycle = tail == 0;
        } else {
            // A node appended behind the current one is ahead of the loop.
            self.reached_cycle = self.curr == self.first_cyclic;
        }
    }

    /// `add_motion(seq, md, speed)` (§3.5): `velocity`/`omega` **set** (scaled
    /// by `speed`), then every `AnimData` appended with its framerate × `speed`
    /// through §3.5's clamp. `add_motion(seq, NULL, speed)` is a no-op (§3.15.3),
    /// which is why an arm can append a missing link unconditionally.
    pub fn add_motion<F>(&mut self, md: Option<&MotionData>, speed: f32, frames: &mut F)
    where
        F: FnMut(DataId) -> Option<usize>,
    {
        let Some(md) = md else { return };
        self.velocity = scaled(md.velocity, speed);
        self.omega = scaled(md.omega, speed);
        for a in &md.anims {
            if let Some(node) = node_of(a, speed, frames) {
                self.append_animation(node);
            }
        }
    }

    /// `combine_motion` (§3.6, A·R81): the additive form — six additions onto
    /// the current velocity and omega, **no animations**.
    pub fn combine_motion(&mut self, md: &MotionData, speed: f32) {
        let v = scaled(md.velocity, speed);
        let o = scaled(md.omega, speed);
        for i in 0..3 {
            self.velocity[i] += v[i];
            self.omega[i] += o[i];
        }
    }

    /// `subtract_motion` — `combine_motion`'s inverse.
    pub fn subtract_motion(&mut self, md: &MotionData, speed: f32) {
        let v = scaled(md.velocity, speed);
        let o = scaled(md.omega, speed);
        for i in 0..3 {
            self.velocity[i] -= v[i];
            self.omega[i] -= o[i];
        }
    }

    /// `CSequence::clear_physics` (§3.15.3): velocity and omega to zero.
    pub fn clear_physics(&mut self) {
        self.velocity = [0.0; 3];
        self.omega = [0.0; 3];
    }

    /// `CSequence::clear_animations` (§3.15.6's `SetDefaultState`).
    pub fn clear_animations(&mut self) {
        self.nodes.clear();
        self.first_cyclic = None;
        self.curr = None;
        self.frame_number = 0.0;
        self.reached_cycle = false;
    }

    /// `change_cycle_speed`'s per-node body (§3.5): multiply every cyclic
    /// node's framerate by `f` — `first_cyclic` to the end of the list.
    pub fn multiply_cyclic_animation_fr(&mut self, f: f32) {
        if let Some(fc) = self.first_cyclic {
            for n in &mut self.nodes[fc..] {
                n.multiply_framerate(f);
            }
        }
    }

    /// `CSequence::remove_cyclic_anims` (§3.15.3, CORRECTED by A·R185): delete
    /// `first_cyclic .. end` — the LOOPING node and nothing ahead of it — and
    /// set `first_cyclic` to the list's **new tail** (null when empty), *"the
    /// whole reason `first_cyclic == tail` is an invariant"*. If the deleted
    /// node was `curr_anim`, `curr_anim` steps back to the previous node and
    /// `frame_number` to that node's **ending** frame, or goes null with
    /// `frame_number` 0 when there is no previous node — the one literal zero.
    pub fn remove_cyclic_anims(&mut self) {
        let Some(fc) = self.first_cyclic else { return };
        self.nodes.truncate(fc);
        if self.curr.is_some_and(|c| c >= fc) {
            if fc > 0 {
                self.curr = Some(fc - 1);
                self.frame_number = self.nodes[fc - 1].ending_frame();
            } else {
                self.curr = None;
                self.frame_number = 0.0;
            }
        }
        self.first_cyclic = self.nodes.len().checked_sub(1);
        self.reached_cycle = false;
    }

    /// `CSequence::remove_link_animations(n)` (§3.15.5): unlink `n` nodes from
    /// **immediately before `first_cyclic`** — the newest links — and, if one
    /// of them was `curr_anim`, set `curr_anim = first_cyclic` and
    /// `frame_number` to its **starting** frame, so the sequence snaps to the
    /// top of the loop.
    pub fn remove_link_animations(&mut self, n: usize) {
        let Some(fc) = self.first_cyclic else { return };
        let n = n.min(fc);
        if n == 0 {
            return;
        }
        let lo = fc - n;
        self.nodes.drain(lo..fc);
        let new_fc = lo;
        self.first_cyclic = Some(new_fc);
        match self.curr {
            Some(c) if c >= lo && c < fc => {
                self.curr = Some(new_fc);
                self.frame_number = self.nodes[new_fc].starting_frame();
                self.reached_cycle = true;
            }
            Some(c) if c >= fc => self.curr = Some(c - n),
            _ => {}
        }
    }

    /// `CSequence::remove_all_link_animations` (§3.15.3's cutters): every node
    /// ahead of `first_cyclic` — [`Sequence::remove_link_animations`] over the
    /// whole prefix.
    pub fn remove_all_link_animations(&mut self) {
        if let Some(fc) = self.first_cyclic {
            self.remove_link_animations(fc);
        }
    }

    /// `CSequence::apricot` (§3.15.4): delete already-played nodes off the head
    /// until the head is `curr_anim` or `first_cyclic`. Called by
    /// [`Sequence::update`] after `update_internal`, its only caller.
    pub fn apricot(&mut self) {
        while self.nodes.len() > 1 && self.curr != Some(0) && self.first_cyclic != Some(0) {
            self.nodes.remove(0);
            self.curr = self.curr.map(|c| c.saturating_sub(1));
            self.first_cyclic = self.first_cyclic.map(|f| f.saturating_sub(1));
        }
    }

    /// `CSequence::has_anims`.
    pub fn has_anims(&self) -> bool {
        !self.nodes.is_empty()
    }

    // ---- reading the clock ---------------------------------------------------------

    /// The node playing now and the integer frame index within it — `floor()`,
    /// never an interpolation (§3.10 law 1: **AC does not blend between
    /// animation frames**). `None` while no animation is current
    /// (`get_curr_animframe` then answers the placement frame, §3.10).
    pub fn current(&self) -> Option<(DataId, i64)> {
        let n = &self.nodes[self.curr?];
        Some((n.anim, self.frame_number.floor() as i64))
    }

    /// True once the clock has entered the looping cycle — for a door, "the
    /// leaf has finished swinging".
    pub fn reached_cycle(&self) -> bool {
        self.reached_cycle
    }

    pub fn nodes(&self) -> &[SeqNode] {
        &self.nodes
    }

    /// Which node the clock is on — `curr_anim`'s index into [`Sequence::nodes`].
    pub fn node_index(&self) -> Option<usize> {
        self.curr
    }

    /// §3.15.3's `first_cyclic` — the node the clock wraps to.
    pub fn first_cyclic(&self) -> Option<usize> {
        self.first_cyclic
    }

    pub fn frame_number(&self) -> f32 {
        self.frame_number
    }

    // ---- the clock (§3.5) ----------------------------------------------------------

    /// §3.5's `CSequence::update(quantum)`, both directions.
    ///
    /// The forward case: advance `frame_number` by `framerate · quantum`; when
    /// `floor(frame_number)` passes `high_frame` the node is finished, the
    /// leftover time is `(frame_number − high − 1)/f` clamped `≥ 0`, and the
    /// clock advances to the next node (or wraps to `first_cyclic`) and repeats
    /// with that leftover. The backward case is the mirror: the bound is
    /// `low_frame`, the leftover is `(frame_number − low)/f` clamped `≤ 0`.
    ///
    /// The per-frame body of §3.5's inner loop — `pos_frames`, `apply_physics`
    /// — is absent by design; see the module docs. `execute_hooks`' half that
    /// belongs to the clock is [`Sequence::update_crossings`], which this
    /// forwards to and drops the report of.
    pub fn update(&mut self, quantum: f32) {
        let _ = self.update_report(quantum);
    }

    /// [`Sequence::update`], reporting every frame the clock LEFT, in order —
    /// §3.4.2 step 1's `execute_hooks(frame, dir)` calls, for the caller that
    /// holds the animation records to queue the hooks from.
    pub fn update_crossings(&mut self, quantum: f32) -> Vec<FrameCrossing> {
        self.update_report(quantum).crossings
    }

    /// [`Sequence::update`] with its whole report: the crossings and the
    /// `AnimDone` hooks `update_internal` queued (§3.15.4), then `apricot`.
    ///
    /// The bounds are the spec's own (still-derived, §3.4.2 step 1) reading of `update_internal`'s two
    /// loops: forward, every whole frame from the one stood on up to (not
    /// including) the one landed on, capped at the node's `high`; backward,
    /// the mirror down to the node's `low`. A node that finishes mid-step has
    /// its remaining frames crossed and the next node's are counted from its
    /// starting frame. For the door this is frame 1 left on passing 2.0 (~67 ms
    /// in, opening) and on dropping below 1.0 (the last frames of closing).
    pub fn update_report(&mut self, quantum: f32) -> SeqUpdate {
        let mut out = SeqUpdate::default();
        self.update_internal(quantum, &mut out);
        self.apricot();
        out
    }

    fn update_internal(&mut self, quantum: f32, out: &mut SeqUpdate) {
        let mut quantum = quantum;
        // §3.5 re-enters the whole loop with the leftover after every node
        // change. A node whose range is one frame at a huge framerate can chew
        // through several per step, so the bound is generous — but it IS a
        // bound: a zero-length node list would otherwise spin forever.
        for _ in 0..64 {
            let Some(ci) = self.curr else { return };
            let Some(node) = self.nodes.get(ci).copied() else {
                return;
            };
            let f = node.framerate;
            let df = f * quantum;
            if df == 0.0 {
                // "animation frozen" — `apply_physics` would still run here.
                return;
            }
            let from = self.frame_number.floor() as i64;
            self.frame_number += df;
            let to = self.frame_number.floor() as i64;
            let leftover = if df > 0.0 {
                // Frames left going up: `from ..= min(to − 1, high)`.
                let last = (to - 1).min(node.high as i64);
                for frame in from..=last {
                    out.crossings.push(FrameCrossing {
                        anim: node.anim,
                        frame,
                        dir: 1,
                    });
                }
                if to as i32 <= node.high {
                    return;
                }
                let lo = (self.frame_number - node.high as f32 - 1.0) / f;
                self.frame_number = node.high as f32;
                lo.max(0.0)
            } else {
                // Frames left going down: `from` down to `max(to + 1, low)`.
                let last = (to + 1).max(node.low as i64);
                let mut frame = from;
                while frame >= last {
                    out.crossings.push(FrameCrossing {
                        anim: node.anim,
                        frame,
                        dir: -1,
                    });
                    frame -= 1;
                }
                if to as i32 >= node.low {
                    return;
                }
                // **Item TP3** — the leftover is a TIME and is positive in
                // both directions. `f` is negative here and `frame_number` has
                // fallen below `low`, so `(frame_number − low) / f` is already
                // positive: the seconds by which this quantum overshot the
                // node's end. It was clamped with `.min(0.0)`, which made every
                // backward wrap return **zero** leftover — so §3.5's *"re-enter
                // the whole loop with the leftover after every node change"*
                // never re-entered, and the rest of that quantum was discarded.
                //
                // Only one animation in the shipped data plays backwards, and
                // it is the one this cost: `animation.md` §3.15.8's *"a negative
                // `framerate` is normal data, not corruption — the NonCombat
                // sidestep animation ships at −30 fps with negative per-frame
                // deltas."* The discarded slice is a fraction of a sweep at
                // every cycle boundary, so the loss scales with how often the
                // cycle wraps: measured **4.5 %** short of §3.7's 1.4976 m/s at
                // walk and **7.4 %** at the run-clamped speed 3.0. It was
                // invisible while the sidestep also carried a duplicate
                // velocity term (the other half of TP3) that more than covered
                // it.
                let lo = (self.frame_number - node.low as f32) / f;
                self.frame_number = node.low as f32;
                lo.max(0.0)
            };
            // §3.15.4: `if (anim_list.head != first_cyclic) add_anim_hook(&anim_done_hook)`.
            if self.first_cyclic != Some(0) {
                out.anim_done += 1;
            }
            self.advance();
            if leftover == 0.0 {
                return;
            }
            quantum = leftover;
        }
    }

    /// `advance_to_next_animation`: the next node, or a wrap to `first_cyclic`,
    /// reseeding `frame_number` from the new node's **float** starting frame.
    fn advance(&mut self) {
        let Some(ci) = self.curr else { return };
        let next = if ci + 1 < self.nodes.len() {
            ci + 1
        } else {
            // No `first_cyclic` (between a `remove_cyclic_anims` and the next
            // append — never observable, the append lands in the same call):
            // hold the tail.
            self.first_cyclic.unwrap_or(ci)
        };
        self.curr = Some(next);
        if self.first_cyclic.is_some_and(|fc| next >= fc) {
            self.reached_cycle = true;
        }
        self.frame_number = self.nodes[next].starting_frame();
    }
}

fn scaled(v: Option<[f32; 3]>, speed: f32) -> [f32; 3] {
    match v {
        Some([x, y, z]) => [x * speed, y * speed, z * speed],
        None => [0.0; 3],
    }
}

/// `add_motion`'s `append_animation` argument (§3.5): `AnimData{anim_id, low,
/// high, framerate · speed}` through `set_animation_id`'s clamp.
fn node_of<F>(a: &AnimData, speed: f32, frames: &mut F) -> Option<SeqNode>
where
    F: FnMut(DataId) -> Option<usize>,
{
    let n = frames(a.anim_id)?;
    if n == 0 {
        return None;
    }
    let (low, high) = a.clamped(n);
    Some(SeqNode {
        anim: a.anim_id,
        low,
        high,
        framerate: a.framerate * speed,
    })
}

#[cfg(test)]
mod tests;

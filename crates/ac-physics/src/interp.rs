//! **The interpolation queue and the constraint leash** — `movement.md` §3.11 /
//! §3.11.1 and `collision.md` §3.15.9(c) (A·R207, A·R208). Item CO5.
//!
//! A remote creature is never snapped to the positions the server sends. Each
//! `0xF748` becomes a NODE on a queue of at most 20; every physics quantum
//! [`Interpolation::adjust_offset`] turns the head node into an offset, capped
//! at `min(max_speed × MAX_INTERPOLATED_VELOCITY_MOD, MAX_INTERPOLATED_VELOCITY)
//! × quantum`, and that offset goes through `transition()` like anything else —
//! so a creature the player stands in front of does not move. The manager
//! measures its own progress from the 6th quantum on a node; below
//! `CREATURE_FAILED_INTERPOLATION_PERCENTAGE` of the mover's max speed while
//! still more than `MIN_DISTANCE_TO_REACH_POSITION` short, the node FAILS and is
//! dropped; four failed nodes (or one node farther than the blip distance from
//! the queue's tail) switch `UseTime` to the blip — `SetPositionSimple(pos, 1)`,
//! a PLACEMENT that may slide ([`crate::sim::Sim::set_position_simple`]).
//!
//! The leash (`ConstraintManager`): every offset's length accumulates since the
//! last received position, and the offset is scaled down linearly from `start`
//! to `max`, zero past `max` — a drift budget, not a spring.

use std::collections::VecDeque;

use ac_types::frame::Frame;
use ac_types::position::Position;
use glam::Vec3;

/// §3.11: the queue holds at most 20 nodes.
pub const MAX_NODES: usize = 20;
/// `DESIRED_DISTANCE` — a node this close is reached.
pub const DESIRED_DISTANCE: f32 = 0.05;
/// `MIN_DISTANCE_TO_REACH_POSITION` — a failing node must still be this far.
pub const MIN_DISTANCE_TO_REACH_POSITION: f32 = 0.2;
/// `CREATURE_FAILED_INTERPOLATION_PERCENTAGE`.
pub const FAILED_INTERPOLATION_PERCENTAGE: f32 = 0.30;
/// `MAX_INTERPOLATED_VELOCITY` (m/s) and `MAX_INTERPOLATED_VELOCITY_MOD`.
pub const MAX_INTERPOLATED_VELOCITY: f32 = 7.5;
pub const MAX_INTERPOLATED_VELOCITY_MOD: f32 = 2.0;
/// The failure count that switches `UseTime` to the blip (`> 3`).
pub const BLIP_FAIL_COUNT: u32 = 4;
/// `BIG_DISTANCE`, the re-seeded `original_distance` when the queue empties.
pub const BIG_DISTANCE: f32 = 999_999.0;
/// The rolling progress window: it closes when `frame_counter + 1 ≥ 5` with the
/// counter read before its unconditional increment — the 5th quantum on a node
/// (`collision.md` §3.15.9(c) 4, A·R211).
pub const WINDOW_QUANTA: u32 = 5;
/// `F_EPSILON` (§3.15.9(c) 3–4): the speed fallback's test and the window's
/// "any progress at all".
pub const F_EPSILON: f32 = 0.0002;

/// What one quantum's ladder did, when it changed state (item CO5b's
/// instrument reads these; `Interpolation::take_events`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Event {
    /// The head node was reached (within `DESIRED_DISTANCE`, or within
    /// `MIN_DISTANCE_TO_REACH_POSITION` when its window closed) — no heading
    /// is applied by this (§3.11.1).
    Reached { distance: f32 },
    /// The window closed without progress while > 0.20 m short: the node is
    /// dropped, `node_fail_counter` bumped, no offset this quantum.
    Failed {
        node_fail_counter: u32,
        ratio: f32,
        distance: f32,
    },
}

/// One queued position.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Node {
    pub pos: Position,
}

/// What [`Interpolation::interpolate_to`] did with a received position.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Received {
    /// Within `DESIRED_DISTANCE` of the object's own position: interpolation
    /// stopped; the caller applies the received heading iff `apply_heading`.
    Reached { apply_heading: bool },
    /// Queued as a node.
    Queued,
    /// Farther than the blip distance from the queue's tail: queued, and
    /// `node_fail_counter` forced to 4 — the next `UseTime` blips.
    QueuedBlip,
}

/// What one quantum's [`Interpolation::adjust_offset`] did (reporting).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Adjust {
    /// The distance to the head node before this quantum's offset.
    pub distance: f32,
    /// (`frame_counter` below is this quantum's ordinal on the node, 1-based,
    /// once the quantum counted; 0 when the node was reached before counting.)
    /// The offset's length this quantum (after the speed cap, before the leash).
    pub step: f32,
    /// The node failed this quantum (dropped, `node_fail_counter` bumped).
    pub failed: bool,
    /// The node was reached this quantum.
    pub reached: bool,
    /// The measured progress fraction, when it was measured.
    pub progress: Option<f32>,
    pub node_fail_counter: u32,
    pub frame_counter: u32,
}

/// `InterpolationManager`.
#[derive(Debug, Clone, Default)]
pub struct Interpolation {
    nodes: VecDeque<Node>,
    /// `node_fail_counter`.
    pub node_fail_counter: u32,
    /// Quanta spent on the head node.
    pub frame_counter: u32,
    /// Accumulated quantum on the head node (`progress_quantum`).
    pub progress_quantum: f32,
    /// The distance to the head node when it became the head.
    pub original_distance: f32,
    /// `blipto_position` — the last node dropped unreached.
    pub blipto: Option<Position>,
    /// §3.11.1's stored `keep_heading` — set per received position: the
    /// node's heading is overwritten with the object's current facing and the
    /// per-step offset carries no rotation.
    pub keep_heading: bool,
    /// The last quantum's record.
    pub last: Option<Adjust>,
    /// The state changes since [`Interpolation::take_events`] (item CO5b).
    pub events: Vec<Event>,
}

impl Interpolation {
    pub fn new() -> Interpolation {
        Interpolation {
            original_distance: BIG_DISTANCE,
            ..Default::default()
        }
    }

    pub fn is_interpolating(&self) -> bool {
        !self.nodes.is_empty()
    }

    pub fn len(&self) -> usize {
        self.nodes.len()
    }

    pub fn is_empty(&self) -> bool {
        self.nodes.is_empty()
    }

    pub fn head(&self) -> Option<&Node> {
        self.nodes.front()
    }

    pub fn tail(&self) -> Option<&Node> {
        self.nodes.back()
    }

    /// `StopInterpolating`.
    pub fn stop(&mut self) {
        self.nodes.clear();
        self.node_fail_counter = 0;
        self.frame_counter = 0;
        self.progress_quantum = 0.0;
        self.original_distance = BIG_DISTANCE;
    }

    /// `InterpolateTo(pos, keep_heading)` — §3.11 / §3.11.1: measured from the
    /// newest queued destination (the tail) when there is one, else from the
    /// object's own position; farther than `blip_distance` ⇒ queued and
    /// `node_fail_counter := 4`; within `DESIRED_DISTANCE` of the object's OWN
    /// position ⇒ stop interpolating (the caller applies the received heading
    /// unless `keep_heading`); else already-reached tail nodes are dropped, the
    /// queue is trimmed to 20 and the position is appended. With `keep_heading`
    /// the new node's heading is overwritten with the object's current facing.
    pub fn interpolate_to(
        &mut self,
        curr: &Position,
        mut pos: Position,
        keep_heading: bool,
        blip_distance: f32,
    ) -> Received {
        let from = self.tail().map_or(*curr, |n| n.pos);
        let far = from.distance(&pos);
        if !far.is_finite() || far > blip_distance {
            // §3.11.1's latent, as stated: the blip arm does NOT store the
            // argument — the new node's heading is rewritten iff the STORED
            // `keep_heading` of the last ordinary call is set.
            if self.keep_heading {
                let mut f = pos.frame;
                f.set_rotate(curr.frame.quat());
                pos.frame = f;
            }
            let stored = self.keep_heading;
            self.push(curr, pos, stored);
            self.node_fail_counter = BLIP_FAIL_COUNT;
            return Received::QueuedBlip;
        }
        if curr.distance(&pos) < DESIRED_DISTANCE {
            self.stop();
            return Received::Reached {
                apply_heading: !keep_heading,
            };
        }
        // Already-reached tail nodes are dropped.
        while let Some(t) = self.nodes.back() {
            if curr.distance(&t.pos) < DESIRED_DISTANCE {
                self.nodes.pop_back();
            } else {
                break;
            }
        }
        if keep_heading {
            let mut f = pos.frame;
            f.set_rotate(curr.frame.quat());
            pos.frame = f;
        }
        self.push(curr, pos, keep_heading);
        Received::Queued
    }

    fn push(&mut self, _curr: &Position, pos: Position, keep_heading: bool) {
        self.keep_heading = keep_heading;
        while self.nodes.len() >= MAX_NODES {
            self.nodes.pop_front();
            self.frame_counter = 0;
            self.progress_quantum = 0.0;
        }
        // A·R211: appending to an EMPTY queue does not re-seed
        // `original_distance` — it stays at the 999999 the ctor,
        // `StopInterpolating` and the emptying `NodeCompleted` wrote, so a
        // cold manager's first window always passes (five quanta spent
        // installing the real distance).
        self.nodes.push_back(Node { pos });
    }

    /// Drain the state changes recorded since the last call (item CO5b).
    pub fn take_events(&mut self) -> Vec<Event> {
        std::mem::take(&mut self.events)
    }

    /// `NodeCompleted(reached)`: pop the head, zero the counters, re-seed
    /// `original_distance` (`BIG_DISTANCE` when the queue empties); a node
    /// dropped UNREACHED is copied into `blipto_position`.
    fn node_completed(&mut self, curr: &Position, reached: bool) {
        if let Some(n) = self.nodes.pop_front() {
            if !reached {
                self.blipto = Some(n.pos);
            }
        }
        self.frame_counter = 0;
        self.progress_quantum = 0.0;
        self.original_distance = self
            .nodes
            .front()
            .map_or(BIG_DISTANCE, |n| curr.distance(&n.pos));
    }

    /// `adjust_offset` — §3.15.9(c) 3–4 as A·R211 states them, once per
    /// physics quantum. Returns the GLOBAL offset the head node asks for this
    /// quantum (already capped), or `None` when there is no node, the node was
    /// reached, or it failed. **The counter law:** `frame_counter` is
    /// incremented and written back every quantum; the rolling window closes
    /// on the node's 5th quantum (`frame_counter + 1 ≥ 5`, the counter read
    /// before the increment); a window that passes (progress ≥ `F_EPSILON`
    /// and the ratio `(original − current) / accumulated / max_speed` ≥ 0.30)
    /// RESTARTS — counter 0, accumulated 0, `original_distance := current` —
    /// and keeps the node; one that fails while more than 0.20 m short drops
    /// the node, bumps `node_fail_counter` and returns with no offset; within
    /// 0.20 m the node is completed as reached. A cold manager
    /// (`original_distance` 999999) passes its first window on nothing, so a
    /// blocked node costs 5 quanta warm and the first one 10 cold: the blip
    /// (the same quantum as the 4th failure) lands on quantum 25 cold, 20
    /// warm. The cap is `2.0 × max_speed`; `MAX_INTERPOLATED_VELOCITY` 7.5
    /// is the FALLBACK when that product is below `F_EPSILON`, never a
    /// ceiling. `stuck` is `get_sticky_object_id() != 0` (§3.11.2(i)): a
    /// closing window restarts instead of failing while the creature is
    /// stuck.
    ///
    /// **Item QM1 (`physics/quantum.md` §3.3 step 10, `movement.md` §3.11,
    /// §3.11.1 (3)).** The early-outs, in the body's order, each leaving the
    /// caller's frame UNTOUCHED (the root motion survives): no head node;
    /// `contact` clear — *"an airborne body is never interpolated"* (`[im.gate_contact]`,
    /// the gate precedes the counter, so the window does not advance); a head
    /// within `DESIRED_DISTANCE` → `NodeCompleted(1)`; the window-close
    /// failure. **When it acts** the answer is the whole step FRAME —
    /// `Position::subtract2(node.p, m_position)`: the node's origin in the
    /// body's LOCAL frame scaled down to `speed·dt` when longer, and the node's
    /// rotation relative to the body's (`Frame::set_heading(0)` under
    /// `keep_heading`, so the step carries no rotation) — which the caller
    /// REPLACES its offset frame with (`Frame::operator=`, `[im.assign]`).
    pub fn adjust_offset(
        &mut self,
        curr: &Position,
        quantum: f32,
        max_speed: f32,
        stuck: bool,
        contact: bool,
    ) -> Option<Frame> {
        let Some(head) = self.nodes.front().copied() else {
            self.last = None;
            return None;
        };
        if !contact {
            self.last = None;
            return None;
        }
        let offset = curr.get_offset(&head.pos);
        let dist = offset.length();
        let mut rec = Adjust {
            distance: dist,
            step: 0.0,
            failed: false,
            reached: false,
            progress: None,
            node_fail_counter: self.node_fail_counter,
            frame_counter: self.frame_counter,
        };
        if !dist.is_finite() || dist < DESIRED_DISTANCE {
            rec.reached = true;
            self.node_completed(curr, true);
            rec.node_fail_counter = self.node_fail_counter;
            self.last = Some(rec);
            self.events.push(Event::Reached { distance: dist });
            return None;
        }
        // (c) 4: read, increment, write back — every quantum.
        let read = self.frame_counter;
        self.frame_counter = read + 1;
        self.progress_quantum += quantum;
        rec.frame_counter = self.frame_counter;
        if read + 1 >= WINDOW_QUANTA {
            let progress = self.original_distance - dist;
            let ratio = if self.progress_quantum > 0.0 {
                progress / self.progress_quantum / max_speed.max(1e-6)
            } else {
                0.0
            };
            rec.progress = Some(ratio);
            // §3.11.2(i) (A·R212): while stuck to something the window takes
            // the PASSING arm whatever the progress — a stuck creature is
            // never failed, never blipped, by the ladder.
            if stuck || (progress >= F_EPSILON && ratio >= FAILED_INTERPOLATION_PERCENTAGE) {
                // The window passes: restart it, keep the node.
                self.frame_counter = 0;
                self.progress_quantum = 0.0;
                self.original_distance = dist;
            } else if dist > MIN_DISTANCE_TO_REACH_POSITION {
                self.node_fail_counter += 1;
                rec.failed = true;
                self.node_completed(curr, false);
                rec.node_fail_counter = self.node_fail_counter;
                self.last = Some(rec);
                self.events.push(Event::Failed {
                    node_fail_counter: self.node_fail_counter,
                    ratio,
                    distance: dist,
                });
                return None;
            } else {
                // Within 0.20 m: `NodeCompleted(1)`, reached.
                rec.reached = true;
                self.node_completed(curr, true);
                rec.node_fail_counter = self.node_fail_counter;
                self.last = Some(rec);
                self.events.push(Event::Reached { distance: dist });
                return None;
            }
        }
        let mut speed = max_speed * MAX_INTERPOLATED_VELOCITY_MOD;
        if speed < F_EPSILON {
            speed = MAX_INTERPOLATED_VELOCITY;
        }
        let step = dist.min(speed * quantum);
        rec.step = step;
        self.last = Some(rec);
        // `Position::subtract2(node.p, m_position)`: the node expressed in the
        // body's frame — the origin across blocks, the rotation `q_me* ⊗ q_node`.
        let mut frame = Frame::subtract2(&head.pos.frame, &curr.frame);
        frame.origin = curr.frame.global_to_local_vec(offset / dist * step);
        if self.keep_heading {
            frame.set_heading(0.0);
        }
        Some(frame)
    }

    /// `InterpolationManager::UseTime`'s blip branch (`collision.md` §3.15.9
    /// (c) 5 as A·R215 states it): with `node_fail_counter > 3`, the position
    /// to `SetPositionSimple(pos, 1)` — the newest queued node, else
    /// `blipto_position`. **Nothing is cleared here**: the caller reports the
    /// placement's verdict through [`Self::blip_placed`], and only a placement
    /// that landed (`OK_SPE`) `StopInterpolating`s; a failed one leaves the
    /// counter at ≥ 4 and the queue standing, so the blip re-runs on the next
    /// quantum on the newest position while `adjust_offset` keeps walking the
    /// head node (§7.2 A2). Until QM1 the queue was drained before the
    /// placement ran, so a blip the spiral could not place left the creature
    /// planted with no node to walk.
    pub fn blip_target(&self) -> Option<Position> {
        if self.node_fail_counter < BLIP_FAIL_COUNT {
            return None;
        }
        self.tail().map(|n| n.pos).or(self.blipto)
    }

    /// The placement's verdict: `OK_SPE` → `StopInterpolating` (the queue
    /// drained, the counters zeroed, `original_distance := BIG_DISTANCE`,
    /// `blipto` cleared); anything else → return without it.
    pub fn blip_placed(&mut self, ok: bool) {
        if ok {
            self.stop();
            self.blipto = None;
        }
    }

    /// The pre-QM1 shape, kept for the unit tests that count blips: the blip
    /// target with interpolation stopped at once.
    #[cfg(test)]
    fn take_blip(&mut self) -> Option<Position> {
        let pos = self.blip_target()?;
        self.blip_placed(true);
        Some(pos)
    }
}

/// `ConstraintManager` — the leash (§3.15.9(c)): the length of every offset
/// since the last `ConstrainTo` accumulates, and the offset is scaled down
/// linearly from `start` to `max`, to zero past `max`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Constraint {
    pub accumulated: f32,
    pub start: f32,
    pub max: f32,
    pub active: bool,
}

impl Default for Constraint {
    fn default() -> Constraint {
        Constraint {
            accumulated: 0.0,
            start: 10.0,
            max: 50.0,
            active: false,
        }
    }
}

impl Constraint {
    /// `ConstrainTo(obj, obj's own position, start, max)` — on every received
    /// position: the budget resets.
    pub fn constrain_to(&mut self, start: f32, max: f32) {
        self.accumulated = 0.0;
        self.start = start;
        self.max = max;
        self.active = true;
    }

    /// `ConstrainTo(pos, start, max)` with the accumulator started at the body's
    /// straight-line DISTANCE from the received position (`movement.md` §3.11.2 (j), "The
    /// leash on the LOCAL player" 2, A·R284: `constraint_pos_offset :=
    /// Position::distance(pos, m_position)`, not 0) — the local player's arms (item LH1).
    /// Another object is constrained to its OWN position, so its start is 0
    /// ([`Self::constrain_to`]).
    pub fn constrain_to_at(&mut self, start: f32, max: f32, distance: f32) {
        self.constrain_to(start, max);
        self.accumulated = distance.max(0.0);
    }

    /// `ConstraintManager::adjust_offset` under `CONTACT`: `acc ≥ max` → the origin 0,
    /// `acc > start` → × `(max − acc) / (max − start)`; then the SCALED length added
    /// (§3.11.2 (j) LOCAL 2, item LH1 — the step falls linearly with the distance run and
    /// reaches 0 only at `max`).
    pub fn adjust(&mut self, offset: Vec3) -> Vec3 {
        if !self.active {
            return offset;
        }
        let scale = if self.accumulated >= self.max {
            0.0
        } else if self.accumulated > self.start {
            (self.max - self.accumulated) / (self.max - self.start)
        } else {
            1.0
        };
        let scaled = offset * scale;
        self.accumulated += scaled.length();
        scaled
    }

    /// The no-contact arm: nothing scaled, the length still accumulated (§3.11.2 (j)
    /// LOCAL 2: *"with or without contact, `acc += |origin|`"*).
    pub fn accumulate(&mut self, offset: Vec3) {
        if self.active {
            self.accumulated += offset.length();
        }
    }

    /// `ConstraintManager::IsFullyConstrained` — `acc > 0.9 × max` (a double 0.9); its
    /// only caller refuses a jump with `0x47` (§3.7.1 row 3).
    pub fn is_fully_constrained(&self) -> bool {
        self.active && f64::from(self.accumulated) > 0.9 * f64::from(self.max)
    }

    /// `UnConstrain` — only from `teleport_hook`.
    pub fn unconstrain(&mut self) {
        self.active = false;
        self.accumulated = 0.0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ac_types::frame::Frame;
    use ac_types::LandcellId;

    fn at(x: f32, y: f32) -> Position {
        Position::new(
            LandcellId(0x0102_0025),
            Frame::from_origin(Vec3::new(x, y, 0.0)),
        )
    }

    /// A·R211's counter law: a cold manager (`original_distance` 999999)
    /// passes its first five-quantum window on nothing, then every blocked
    /// node costs exactly five — failures on quanta 10 / 15 / 20 / 25 and the
    /// blip available in the 25th's own quantum.
    #[test]
    fn a_blocked_node_costs_five_quanta_warm_ten_cold_and_the_blip_is_the_25th() {
        let mut i = Interpolation::new();
        let me = at(0.0, 0.0);
        for k in 0..5 {
            assert_eq!(
                i.interpolate_to(&me, at(0.0, 1.0 + k as f32 * 0.01), false, 100.0),
                Received::Queued
            );
        }
        assert_eq!(i.len(), 5);
        let mut fails = Vec::new();
        let mut quanta = 0;
        while i.node_fail_counter < BLIP_FAIL_COUNT {
            // the body never moves: every quantum asks for an offset that is refused
            let _ = i.adjust_offset(&me, 1.0 / 30.0, 4.0, false, true);
            quanta += 1;
            if i.last.is_some_and(|a| a.failed) {
                fails.push(quanta);
            }
            assert!(quanta < 200, "never blipped");
        }
        assert_eq!(fails, vec![10, 15, 20, 25]);
        assert!(i.take_blip().is_some());
        assert!(i.is_empty());
        assert_eq!(i.original_distance, BIG_DISTANCE);
    }

    /// Warm from the start: a node that becomes the head through
    /// `NodeCompleted` carries the real `original_distance`, so the very first
    /// window on it fails — four blocked nodes after a reached one blip 20
    /// quanta after the reach.
    #[test]
    fn a_warm_queue_blips_twenty_quanta_after_the_last_reach() {
        let mut i = Interpolation::new();
        let me = at(0.0, 0.0);
        // the first node is 0.10 m off: its second window closes within 0.20 m
        // → reached (no motion here); the rest are blocked.
        i.interpolate_to(&me, at(0.0, 0.10), false, 100.0);
        for k in 0..4 {
            i.interpolate_to(&me, at(0.0, 1.0 + k as f32 * 0.01), false, 100.0);
        }
        let mut reached_at = None;
        let mut fails = Vec::new();
        let mut quanta = 0;
        while i.node_fail_counter < BLIP_FAIL_COUNT {
            let _ = i.adjust_offset(&me, 1.0 / 30.0, 4.0, false, true);
            quanta += 1;
            if i.last.is_some_and(|a| a.reached) && reached_at.is_none() {
                reached_at = Some(quanta);
            }
            if i.last.is_some_and(|a| a.failed) {
                fails.push(quanta);
            }
            assert!(quanta < 200, "never blipped");
        }
        assert_eq!(reached_at, Some(10));
        assert_eq!(fails, vec![15, 20, 25, 30]);
    }

    #[test]
    fn a_far_node_blips_at_once() {
        let mut i = Interpolation::new();
        let me = at(0.0, 0.0);
        assert_eq!(
            i.interpolate_to(&me, at(0.0, 21.0), false, 20.0),
            Received::QueuedBlip
        );
        assert_eq!(i.node_fail_counter, 4);
        assert_eq!(i.take_blip(), Some(at(0.0, 21.0)));
    }

    #[test]
    fn the_offset_is_capped_and_a_near_node_is_reached() {
        let mut i = Interpolation::new();
        let me = at(0.0, 0.0);
        i.interpolate_to(&me, at(0.0, 5.0), false, 100.0);
        let o = i.adjust_offset(&me, 1.0 / 30.0, 4.0, false, true).unwrap();
        // A·R211: the cap is 2.0 × max_speed — 7.5 is the fallback for a
        // mover with no speed, never a ceiling.
        assert!(
            (o.origin.length() - 8.0 / 30.0).abs() < 1e-5,
            "{}",
            o.origin.length()
        );
        let mut j = Interpolation::new();
        j.interpolate_to(&me, at(0.0, 5.0), false, 100.0);
        let o = j.adjust_offset(&me, 1.0 / 30.0, 0.0, false, true).unwrap();
        assert!(
            (o.origin.length() - 7.5 / 30.0).abs() < 1e-5,
            "{}",
            o.origin.length()
        );
        // QM1 (A4): no CONTACT, no step — the frame is left untouched and the
        // window does not advance.
        let mut k = Interpolation::new();
        k.interpolate_to(&me, at(0.0, 5.0), false, 100.0);
        assert!(k
            .adjust_offset(&me, 1.0 / 30.0, 4.0, false, false)
            .is_none());
        assert_eq!(k.frame_counter, 0);
        assert_eq!(
            i.interpolate_to(&at(0.0, 4.97), at(0.0, 5.0), false, 100.0),
            Received::Reached {
                apply_heading: true
            }
        );
    }

    #[test]
    fn the_leash_scales_linearly() {
        let mut c = Constraint::default();
        c.constrain_to(10.0, 50.0);
        let v = Vec3::new(1.0, 0.0, 0.0);
        for _ in 0..10 {
            assert_eq!(c.adjust(v), v);
        }
        c.accumulated = 30.0;
        assert!((c.adjust(v).x - 0.5).abs() < 1e-6);
        c.accumulated = 60.0;
        assert_eq!(c.adjust(v), Vec3::ZERO);
    }
}

//! **Item CO5c — `StickyManager`** (`movement.md` §3.11.2, A·R212): the OTHER
//! way a remote creature is walked — the one this shard drives attackers with.
//!
//! A sticky state is a second, independent walk beside the interpolation
//! queue (§3.11.2(l) 1): `PositionManager::adjust_offset` runs interpolation →
//! sticky → constraint into the SAME per-quantum offset frame, and
//! `PositionManager::UseTime` runs the sticky manager LAST (the timeout).
//! Everything the manager knows is client-local (§3.11.2(d)): armed inside
//! `StickTo` with the target's current position, refreshed by the target's own
//! voyeur send at most every 0.5 s and only when the target's led position
//! moved 0.5 m; nothing about it is on the wire after the `0xF74C`.
//!
//! Per quantum (§3.11.2(e)/(f)): `d = |Δ| − r_me − r_target − STICKY_RADIUS`
//! (planar), the offset is the unit direction toward the target times
//! `min(step, |d|)` WITH THE SIGN OF `d` (`step = 5 × max_speed × quantum`;
//! 15 m/s only when the mover has no speed), and the heading is SNAPPED to the
//! bearing — no turn rate. The offset goes through the ordinary transition
//! (§3.11.2(g)); a stick lasts exactly `STICKY_TIMEOUT` 1.0 s (§3.11.2(h)) and
//! is cleared by every row of (h)'s table.
//!
//! **Item QM1 (`physics/quantum.md` §3.3 step 11, §3.7 step 29, §7.1 W1,
//! §7.2 A14).** The steer is STORED into the caller's offset frame — three
//! `MOV`s into the origin and `Frame::set_heading(delta)` on the frame — never
//! added: whatever the interpolation step or the root motion wrote before it
//! is gone. The timeout is the WALL clock (`Timer::cur_time > deadline`), not
//! the object's simulated quanta: through a 2 s stall the stick is dead at the
//! first quantum after it.

use ac_types::position::Position;
use glam::Vec3;

/// `STICKY_RADIUS` — the stand-off outside the two bodies.
pub const STICKY_RADIUS: f32 = 0.3;
/// `STICKY_TIMEOUT` — a stick lasts this long from the `StickTo`, nothing
/// refreshes it.
pub const STICKY_TIMEOUT: f64 = 1.0;
/// `MAX_VELOCITY_MOD` — the steer's speed is this × the mover's max speed.
pub const MAX_VELOCITY_MOD: f32 = 5.0;
/// `MAX_VELOCITY` — the FALLBACK speed for a mover with no motion interpolator.
pub const MAX_VELOCITY: f32 = 15.0;
/// `UPDATE_RADIUS` — the voyeur resend threshold.
pub const UPDATE_RADIUS: f32 = 0.5;
/// `INTERPOLATE_TIME` — the voyeur's velocity lead.
pub const INTERPOLATE_TIME: f32 = 0.5;
/// `MIN_TARGETTING_QUANTUM` — the target's `HandleTargetting` runs at most this often.
pub const MIN_TARGETTING_QUANTUM: f64 = 0.5;
/// `TARGET_TIMEOUT_QUANTUM` — a target not updated for this long reports status 6.
pub const TARGET_TIMEOUT_QUANTUM: f64 = 10.0;
/// `F_EPSILON`.
pub const F_EPSILON: f32 = 0.0002;

/// Why a stick ended — §3.11.2(h)'s closed table.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unstick {
    /// `StickyManager::UseTime`, `cur_time > deadline`.
    Timeout,
    /// `unpack_movement`: any inbound movement payload, before it is decoded.
    MovementPayload,
    /// `MotionDone` on a pending record carrying `0x10000000`.
    MotionDone,
    /// `MoveToManager::PerformMovement` — a new MoveTo/TurnTo.
    PerformMovement,
    /// `exit_world` / `teleport_hook` / `HandleExitWorld`.
    ExitWorld,
    /// `HandleUpdateTarget` on a `TargetStatus` other than 1 (the 10 s status 6).
    TargetStatus,
    /// A new `StickTo` unsticks first.
    NewStick,
}

/// What one quantum's steer did (reporting; item CO5c's instrument).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Steer {
    /// `d`: centre separation − r_me − r_target − STICKY_RADIUS (signed).
    pub d: f32,
    /// The scalar applied: `min(step, |d|)` with `d`'s sign.
    pub scalar: f32,
    /// The bearing the heading was snapped to (compass degrees).
    pub bearing: f32,
    /// The steer used the cached position (the target was not resolvable).
    pub from_cache: bool,
}

/// What `StickyManager::adjust_offset` writes into the offset frame (item QM1,
/// §3.11.2 (e)/(f)): the planar steer in the body's LOCAL axes
/// (`globaltolocalvec`, `z := 0`) and the heading DELTA `normalise360(bearing −
/// my heading)` for `Frame::set_heading` on the offset frame.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SteerFrame {
    pub local_origin: Vec3,
    pub heading_delta: f32,
    pub bearing: f32,
}

/// The state changes the instrument prints (item CO5c).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Event {
    /// `StickTo`: armed at once with the target's position (or not, when the
    /// target could not be resolved).
    Stuck {
        target: u32,
        target_radius: f32,
        armed: bool,
    },
    /// The first steer, and every one whose `d` moved by more than a
    /// centimetre since the last printed one.
    Steer(Steer),
    /// The voyeur refreshed the cached target.
    Refreshed { moved: f32 },
    /// The stick ended.
    Unstuck(Unstick),
}

/// `StickyManager` (0x60 bytes in retail — §3.11.2(a)).
#[derive(Debug, Clone, PartialEq)]
pub struct Sticky {
    /// `sticky_object_id` — the target; the manager exists only while one is set.
    pub target: u32,
    /// `target_radius` — handed in by the producer (the target's part-array
    /// radius for a wire stick).
    pub target_radius: f32,
    /// The cached target `Position` (`+0x08`), written by the voyeur updates.
    pub cached: Option<Position>,
    /// `armed` — 0 until a status-1 update lands (retail: inside `StickTo`).
    pub armed: bool,
    /// `sticky_timeout_time` — `Timer::cur_time + STICKY_TIMEOUT` at the
    /// `StickTo` (its one writer); `UseTime` compares the WALL clock with it
    /// (item QM1, §3.11.2 (h) as A·R215 states it).
    pub deadline: f64,
    /// The last led position the target's voyeur feed sent to this manager
    /// (`UPDATE_RADIUS` is measured from it — the `VoyeurInfo`'s own).
    last_sent: Option<Vec3>,
    /// Seconds since the last `HandleUpdateTarget` (status 6 past 10 s — the
    /// voyeur's own `TargetManager::HandleTargetting`, on its own quantum).
    since_update: f64,
    /// The last quantum's steer, and the last one printed.
    pub last: Option<Steer>,
    last_printed_d: Option<f32>,
    pub events: Vec<Event>,
}

impl Sticky {
    /// `StickTo(gid, radius, height)` — the height is never read. Armed at
    /// once when the caller has the target's current position (retail's
    /// synchronous `AddVoyeur` first send, §3.11.2(d)); otherwise unarmed
    /// until a refresh lands.
    ///
    /// `now` is `Timer::cur_time` at the `StickTo`: the deadline is
    /// `now + STICKY_TIMEOUT`, on the wall clock (item QM1).
    pub fn stick_to(
        target: u32,
        target_radius: f32,
        target_pos: Option<Position>,
        now: f64,
    ) -> Sticky {
        let mut s = Sticky {
            target,
            target_radius,
            cached: target_pos,
            armed: target_pos.is_some(),
            deadline: now + STICKY_TIMEOUT,
            last_sent: target_pos.map(|p| p.frame.origin),
            since_update: 0.0,
            last: None,
            last_printed_d: None,
            events: Vec::new(),
        };
        s.events.push(Event::Stuck {
            target,
            target_radius,
            armed: s.armed,
        });
        s
    }

    pub fn is_stuck(&self) -> bool {
        self.target != 0
    }

    /// The TARGET's `HandleTargetting` send for this voyeur (§3.11.2(d); item
    /// QM1: `physics/quantum.md` §3.7 step 25 runs on the TARGET's quantum,
    /// after its own transition — the owner calls this at the target's slot
    /// once its `MIN_TARGETTING_QUANTUM` clock has passed). `pos` is the
    /// target's position and `vel` its `cached_velocity` (§7.2 A5 — the
    /// measured last-quantum displacement); the led position `pos + vel ×
    /// INTERPOLATE_TIME` is sent — the cache written, the manager armed — only
    /// when it moved more than `UPDATE_RADIUS` from the last one sent.
    pub fn voyeur_update(&mut self, pos: &Position, vel: Vec3) {
        let mut led = *pos;
        led.frame.origin += vel * INTERPOLATE_TIME;
        let moved = self
            .last_sent
            .map_or(f32::INFINITY, |l| (led.frame.origin - l).length());
        if moved > UPDATE_RADIUS {
            self.last_sent = Some(led.frame.origin);
            self.cached = Some(led);
            self.armed = true;
            self.since_update = 0.0;
            self.events.push(Event::Refreshed { moved });
        }
    }

    /// The VOYEUR's own `TargetManager::HandleTargetting` half (step 25 on
    /// this object's quantum): a target not updated for
    /// `TARGET_TIMEOUT_QUANTUM` is reported with status 6, which unsticks
    /// (§3.11.2 (d)/(h)).
    pub fn targetting(&mut self, quantum: f64) -> Option<Unstick> {
        self.since_update += quantum;
        if self.since_update >= TARGET_TIMEOUT_QUANTUM {
            Some(Unstick::TargetStatus)
        } else {
            None
        }
    }

    /// `StickyManager::adjust_offset` (§3.11.2(e)/(f)): the GLOBAL planar
    /// offset this quantum and the bearing to snap the heading to, or `None`
    /// while not stuck or not armed (the caller's frame untouched). `live` is
    /// the target's own position when the object is known
    /// (`GetObjectA(sticky_object_id)`), else the cached one is used.
    ///
    /// Item QM1: the answer is what the manager WRITES into the offset frame
    /// (`[sm.assign]`): the planar steer in the body's local axes and the
    /// heading delta — the caller stores them, replacing the interpolation
    /// step and the root motion written before (§7.1 W1).
    pub fn adjust_offset(
        &mut self,
        curr: &Position,
        my_radius: f32,
        quantum: f32,
        max_speed: f32,
        live: Option<&Position>,
    ) -> Option<SteerFrame> {
        if !self.is_stuck() || !self.armed {
            return None;
        }
        let from_cache = live.is_none();
        let target = *live.or(self.cached.as_ref())?;
        // `globaltolocalvec(get_offset(me, target))`, then `z := 0`.
        let mut dir = curr.frame.global_to_local_vec(curr.get_offset(&target));
        dir.z = 0.0;
        let len = dir.length();
        let planar = len.is_finite() && len >= F_EPSILON;
        // `cylinder_distance_no_z(r1, p1, r2, p2)` = |p2 − p1| − (r1 + r2); the
        // "no_z" is the absent height term.
        let d = len - (my_radius + self.target_radius) - STICKY_RADIUS;
        let mut speed = MAX_VELOCITY_MOD * max_speed;
        if speed < F_EPSILON {
            speed = MAX_VELOCITY;
        }
        let step = speed * quantum;
        let scalar = if step < d.abs() { step * d.signum() } else { d };
        let offset = if planar {
            dir / len * scalar
        } else {
            // A degenerate direction zeroes the whole offset; the heading work
            // still runs.
            Vec3::ZERO
        };
        let bearing = curr.heading(&target);
        // (f): `delta = heading(target) − my heading`, |delta| < F_EPSILON → 0,
        // below −F_EPSILON → + 360.
        let mut delta = bearing - curr.frame.heading();
        if delta.abs() < F_EPSILON {
            delta = 0.0;
        } else if delta < -F_EPSILON {
            delta += 360.0;
        }
        let steer = Steer {
            d,
            scalar: if planar { scalar } else { 0.0 },
            bearing,
            from_cache,
        };
        self.last = Some(steer);
        if self.last_printed_d.map_or(true, |p| (p - d).abs() > 0.01) {
            self.last_printed_d = Some(d);
            self.events.push(Event::Steer(steer));
        }
        Some(SteerFrame {
            local_origin: offset,
            heading_delta: delta,
            bearing,
        })
    }

    /// `StickyManager::UseTime` — LAST in the quantum: the timeout on the
    /// WALL clock, `Timer::cur_time > sticky_timeout_time` (`[smu.expiry]`).
    pub fn use_time(&mut self, cur_time: f64) -> Option<Unstick> {
        if !self.is_stuck() {
            return None;
        }
        if cur_time > self.deadline {
            Some(Unstick::Timeout)
        } else {
            None
        }
    }

    /// Drain the state changes since the last call (the instrument).
    pub fn take_events(&mut self) -> Vec<Event> {
        std::mem::take(&mut self.events)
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

    /// §3.15.9(i): a drudge at contact retreats the whole 0.3 m in one
    /// quantum to the 1.216 m equilibrium and holds.
    #[test]
    fn a_drudge_at_contact_retreats_to_equilibrium_in_one_quantum() {
        let player = at(0.0, 0.0);
        let mut s = Sticky::stick_to(0x5000_0001, 0.48, Some(player), 0.0);
        let me = at(0.0, 0.9158);
        let f = s
            .adjust_offset(&me, 0.436, 1.0 / 30.0, 4.0, Some(&player))
            .unwrap();
        // the body faces north (heading 0): local == global here
        let o = f.local_origin;
        assert!((s.last.unwrap().d + 0.3002).abs() < 1e-3, "{:?}", s.last);
        assert!((o.y - 0.3002).abs() < 1e-3, "{o:?}"); // straight back, the whole stand-off
        assert!((f.bearing - 180.0).abs() < 1e-3);
        assert!((f.heading_delta - 180.0).abs() < 1e-3);
        let me = at(0.0, 0.9158 + o.y);
        let o2 = s
            .adjust_offset(&me, 0.436, 1.0 / 30.0, 4.0, Some(&player))
            .unwrap()
            .local_origin;
        assert!(o2.length() < 1e-4, "holds at equilibrium: {o2:?}");
        assert!((me.frame.origin.y - 1.216).abs() < 1e-3);
    }

    /// A drudge 3 m out closes at the 0.6667 m step with the sign right.
    #[test]
    fn a_far_drudge_closes_at_five_times_max_speed() {
        let player = at(0.0, 0.0);
        let mut s = Sticky::stick_to(1, 0.48, Some(player), 0.0);
        let me = at(0.0, 3.0);
        let o = s
            .adjust_offset(&me, 0.436, 1.0 / 30.0, 4.0, Some(&player))
            .unwrap()
            .local_origin;
        assert!((o.y + 20.0 / 30.0).abs() < 1e-4, "{o:?}");
        // no speed at all: the 15 m/s fallback
        let o = s
            .adjust_offset(&me, 0.436, 1.0 / 30.0, 0.0, Some(&player))
            .unwrap()
            .local_origin;
        assert!((o.y + 15.0 / 30.0).abs() < 1e-4, "{o:?}");
    }

    #[test]
    fn the_stick_expires_on_the_wall_clock_and_the_voyeur_refreshes() {
        let player = at(0.0, 0.0);
        let mut s = Sticky::stick_to(1, 0.48, Some(player), 10.0);
        let q = 1.0 / 30.0;
        let mut quanta = 0;
        while s.use_time(10.0 + (quanta + 1) as f64 * q).is_none() {
            quanta += 1;
            assert!(quanta < 100);
        }
        assert_eq!(quanta + 1, 31); // the 31st quantum passes 1.0 s
                                    // QM1 (A14): the wall clock — after a 2 s stall the stick is dead at
                                    // the first quantum after it, whatever the object's own clock did.
        let mut s = Sticky::stick_to(1, 0.48, Some(player), 10.0);
        assert!(s.use_time(10.5).is_none());
        assert_eq!(s.use_time(12.533), Some(Unstick::Timeout));
        let mut s = Sticky::stick_to(1, 0.48, Some(player), 0.0);
        // the target's feed: a led position under UPDATE_RADIUS sends nothing
        s.voyeur_update(&at(0.3, 0.0), Vec3::ZERO);
        assert_eq!(s.cached, Some(player));
        // 3 m off → sent; the lead is the target's cached_velocity × 0.5 s
        s.voyeur_update(&at(3.0, 0.0), Vec3::new(4.0, 0.0, 0.0));
        assert_eq!(s.cached.map(|c| c.frame.origin.x), Some(5.0));
        // no update for 10 s → status 6
        let mut n = 0;
        while s.targetting(q).is_none() {
            n += 1;
            assert!(n < 400);
        }
        assert!((n as f64 * q - 10.0).abs() < 0.05);
    }
}

//! Ground rates: how an interpreted command becomes a local velocity and omega.
//! From `specs/physics/animation.md` §3.5/§3.7, with `movement.md` §3.5 for the jump
//! takeoff and the run-rate formula.
//!
//! # The contradiction this module resolves
//!
//! `movement.md` §3.5 presents `get_state_velocity` (walk 3.12 · speed, run 4.0 ·
//! speed) as *the* ground-speed law. `animation.md` §3.5/§3.7 shows it is not: ground
//! locomotion speed comes from the motion table's `MotionData` plus the animation's
//! per-frame root motion, and `get_state_velocity`'s only caller in the retail image is
//! the **jump takeoff**. Both specs record the contradiction and both name
//! `animation.md` as authoritative. So:
//!
//! * **run** — unchanged: the run animation covers exactly 4.000 m/s per unit speed in
//!   every stance, which is why `4·run_rate` was right all along;
//! * **walk** — style-dependent and never 3.12 (2.6017 m/s in NonCombat, 0.43–1.36 in
//!   the combat stances);
//! * **3.12 is still real** — it is the horizontal speed a *jump* leaves the ground
//!   with, so a player who jumps while walking really does accelerate at takeoff.
//!   Retail's own discontinuity, reproduced here rather than smoothed
//!   ([`state_velocity`]).
//!
//! # Where the table comes from, and what that costs
//!
//! [`STYLE_RATES`] transcribes `animation.md` §3.7 — rates computed by the RE recipe
//! from the human motion table `0x09000001` (the MTABLE DID every captured player's
//! `PhysicsDesc` carries), identical in the 2013 and 2015 portals. It is **spec data,
//! not DAT data**: a client that must move an arbitrary creature needs an `ac-dat`
//! MTABLE reader (`animation.md` §3.2) and the `add_motion`/`pos_frames` law of §3.5 to
//! derive rates for its own motion table. That reader is a separate roadmap item;
//! until it lands, [`ground_rate`] answers only for the styles the spec tabulates and
//! returns `None` — never a guess — for anything else. Recorded in `client/BACKLOG.md`.

use glam::Vec3;
use std::collections::BTreeMap;

use crate::command::command;
use crate::state::{consts, InterpretedMotionState};

/// The per-style ground rates of `animation.md` §3.7, per unit command speed.
/// Velocities are m/s in object-local axes (x = right, y = forward); `turn_omega` is
/// rad/s about local Z.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct StyleRates {
    pub style: u32,
    pub name: &'static str,
    pub walk: f32,
    /// `None` for the two styles that have no run cycle at all.
    pub run: Option<f32>,
    /// The *animation's* sidestep rate, before `adjust_motion`'s 1.248 factor.
    pub sidestep: f32,
    pub turn_omega: f32,
}

/// `TurnRight` has no root motion: the rotation is `MotionData.omega` (§3.7), the same
/// −1.5 rad/s ≈ 86°/s in every style.
pub const TURN_OMEGA: f32 = -1.5;

/// The §3.7 table, verbatim.
pub const STYLE_RATES: [StyleRates; 14] = [
    row(0x8000_003C, "HandCombat", 1.3043, Some(4.0), 0.5707),
    row(0x8000_003D, "NonCombat", 2.6017, Some(4.0), 1.2000),
    row(0x8000_003E, "SwordCombat", 1.3636, Some(4.0), 0.4861),
    row(0x8000_003F, "BowCombat", 1.1538, Some(4.0), 0.7572),
    row(0x8000_0040, "SwordShieldCombat", 1.3500, Some(4.0), 0.5966),
    row(0x8000_0041, "CrossbowCombat", 1.1538, Some(4.0), 0.8438),
    row(
        0x8000_0044,
        "TwoHandedSwordCombat",
        1.3636,
        Some(4.0),
        0.4861,
    ),
    row(0x8000_0046, "DualWieldCombat", 1.3636, Some(4.0), 0.4861),
    row(0x8000_0047, "ThrownWeaponCombat", 0.7269, Some(4.0), 0.4861),
    row(0x8000_0049, "Magic", 1.2146, Some(4.0), 0.9750),
    row(0x8000_00E8, "BowNoAmmo", 0.5769, None, 0.5048),
    row(0x8000_00E9, "CrossBowNoAmmo", 0.4286, None, 0.4688),
    row(0x8000_013B, "AtlatlCombat", 0.7269, Some(4.0), 0.4861),
    row(0x8000_013C, "ThrownShieldCombat", 0.7269, Some(4.0), 0.4861),
];

const fn row(
    style: u32,
    name: &'static str,
    walk: f32,
    run: Option<f32>,
    sidestep: f32,
) -> StyleRates {
    StyleRates {
        style,
        name,
        walk,
        run,
        sidestep,
        turn_omega: TURN_OMEGA,
    }
}

pub fn rates_for(style: u32) -> Option<&'static StyleRates> {
    STYLE_RATES.iter().find(|r| r.style == style)
}

/// A sequence contribution: local velocity (m/s) and omega (rad/s).
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Rate {
    /// `CSequence::velocity` — the MotionData's OWN six-float vector (§3.15.8),
    /// applied every step by `apply_physics`. Zero for every locomotion command
    /// in the shipped data; non-zero only for the two `SideStepRight` tables.
    pub velocity: Vec3,
    pub omega: Vec3,
    /// **Item DG3e (§3.15.8)** — the average ground rate the PLAYING animation's
    /// `pos_frames` integrate to over a full cycle (the old per-command
    /// "velocity"). It is the FALLBACK translation for an object with **no
    /// animation queue** — a unit test, or a hypothetical animation-less mover;
    /// production (the player and every creature) always has a `MotionInterp`
    /// with root motion attached and uses the per-frame `pos_frames` instead
    /// (`MotionInterp::step_root`, `PhysicsObj::update_position_internal`), so a
    /// rootless stance link moves the body zero.
    pub pos_frame_rate: Vec3,
}

impl Rate {
    pub const ZERO: Rate = Rate {
        velocity: Vec3::ZERO,
        omega: Vec3::ZERO,
        pos_frame_rate: Vec3::ZERO,
    };
}

/// The ground rate one interpreted slot contributes, at `speed` (§3.5's `add_motion`:
/// the whole thing scales linearly in the command speed, sign included).
///
/// `None` means "this (style, command) pair is not in the spec's table" — the caller
/// must not substitute zero, which would silently stand still.
pub fn ground_rate(style: u32, cmd: u32, speed: f32) -> Option<Rate> {
    // A cleared slot contributes nothing; `Ready` is the standing cycle and has no
    // root motion.
    if cmd == 0 || cmd == command::READY {
        return Some(Rate::ZERO);
    }
    let r = rates_for(style)?;
    let rate = match cmd {
        // **Item DG3e (§3.15.8)** — forward/backward translation is the PLAYING
        // animation's own `pos_frames` root motion (applied per frame by the
        // motion queue), NOT a per-command constant velocity. So `seq.velocity`
        // is ZERO for walk and run; the steady-state speed `r.walk`/`r.run` (the
        // CONFIRMED average the `pos_frames` integrate to over a cycle) goes in
        // `pos_frame_rate` — the FALLBACK for an object with no animation queue.
        // A rootless stance link therefore moves the body nothing.
        command::WALK_FORWARD => Rate {
            pos_frame_rate: Vec3::new(0.0, r.walk * speed, 0.0),
            ..Rate::ZERO
        },
        command::RUN_FORWARD => Rate {
            pos_frame_rate: Vec3::new(0.0, r.run? * speed, 0.0),
            ..Rate::ZERO
        },
        command::SIDE_STEP_RIGHT => Rate {
            velocity: Vec3::new(r.sidestep * speed, 0.0, 0.0),
            ..Rate::ZERO
        },
        command::TURN_RIGHT => Rate {
            omega: Vec3::new(0.0, 0.0, r.turn_omega * speed),
            ..Rate::ZERO
        },
        // Fallen/Dead/Falling are pose-only: no root motion, no omega.
        command::FALLEN | command::DEAD | command::FALLING => Rate::ZERO,
        _ => return None,
    };
    Some(rate)
}

/// The whole interpreted state's ground rate: the forward slot's cycle plus the
/// sidestep and turn contributions.
///
/// **Composition is additive, and it is CONFIRMED** (`animation.md` §3.6, A·R81 —
/// §5's "forward+turn composition" question is RESOLVED). `combine_motion(seq, motion,
/// speed)` scales the motion's velocity and omega by `speed` and calls
/// `CSequence::combine_physics`, which **adds** both vectors component-wise onto the
/// sequence's current velocity and omega — six additions, no replacement; only a
/// cycle's own `add_motion` replaces. So the ground rate of "run and turn at once" is
/// the cycle's velocity plus each active modifier's velocity × its speed, and the same
/// for omega: **additive and order-independent**, which is what this always did.
///
/// A curved run is therefore no longer a client reading (A·R81). (Straight motion — every segment the
/// `phys-track` parity check measures — never depended on it, which is why the
/// reading went unchecked for so long.)
pub fn state_rate(state: &InterpretedMotionState) -> Option<Rate> {
    let style = state.current_style;
    let f = ground_rate(style, state.forward_command, state.forward_speed)?;
    let s = ground_rate(style, state.sidestep_command, state.sidestep_speed)?;
    let t = ground_rate(style, state.turn_command, state.turn_speed)?;
    Some(Rate {
        velocity: f.velocity + s.velocity + t.velocity,
        omega: f.omega + s.omega + t.omega,
        pos_frame_rate: f.pos_frame_rate + s.pos_frame_rate + t.pos_frame_rate,
    })
}

/// `CMotionInterp::get_state_velocity` (`movement.md` §3.5) — **jump takeoff only**.
///
/// This is the constant-driven law, kept because `get_leave_ground_velocity` is its
/// one real caller: the horizontal velocity a jump leaves the ground with. Do not use
/// it for ground locomotion (see the module docs).
pub fn state_velocity(state: &InterpretedMotionState, run_rate: f32) -> Vec3 {
    let vx = if state.sidestep_command == command::SIDE_STEP_RIGHT {
        consts::SIDESTEP_ANIM_SPEED * state.sidestep_speed
    } else {
        0.0
    };
    let vy = match state.forward_command {
        command::WALK_FORWARD => consts::WALK_ANIM_SPEED * state.forward_speed,
        command::RUN_FORWARD => consts::RUN_ANIM_SPEED * state.forward_speed,
        _ => 0.0,
    };
    let mut v = Vec3::new(vx, vy, 0.0);
    // The cap is a **vector** cap applied after composing forward + sidestep (§4):
    // diagonal movement is not the naive sum.
    let cap = run_rate * consts::RUN_ANIM_SPEED;
    let len = v.length();
    if len > cap {
        v *= cap / len;
    }
    v
}

/// **Item DG3 — a creature's OWN table's ground rates.** [`STYLE_RATES`] is
/// the human table's §3.7 numbers; a creature moved by §3.8's machine needs
/// the same law (`animation.md` §3.5: rate = `MotionData.velocity` plus the
/// mean `pos_frames` delta times framerate, per unit speed, the omega
/// likewise) evaluated over ITS motion table and animations. The caller that
/// holds the DAT records builds this once per table (`acre::motions`);
/// the object reads it in [`crate::object::PhysicsObj::refresh_sequence`] in
/// place of the human table when it carries one.
///
/// Keyed by `(style, command)` for every cycle and every modifier the table
/// has, with the table's own fallbacks reproduced in [`RateTable::ground_rate`]
/// (`dat/motion.md` §3.6: a cycle falls back to the default style, a modifier
/// to the style-independent entry).
#[derive(Debug, Clone, Default)]
pub struct RateTable {
    pub default_style: u32,
    /// `(style, command)` → the cycle's rate per unit speed.
    pub cycles: BTreeMap<(u32, u32), Rate>,
    /// `(style, command)` → the modifier's rate per unit speed; style 0 is the
    /// style-independent entry.
    pub modifiers: BTreeMap<(u32, u32), Rate>,
}

impl RateTable {
    /// [`ground_rate`] over this table: a cleared slot or `Ready` is zero; a
    /// forward command is a cycle, a sidestep or turn a modifier; a command
    /// the table has no entry for moves nothing (§3.6: `GetObjectSequence`
    /// fails and the push is refused, so no root motion is added for it).
    pub fn ground_rate(&self, style: u32, cmd: u32, speed: f32) -> Rate {
        if cmd == 0 || cmd == command::READY {
            return Rate::ZERO;
        }
        // The table keys `MotionData` by the command's low-24 SERIAL
        // (`dat/motion.md` §3.2.1's `hash_key`), so a full command word is
        // masked before the lookup.
        let serial = cmd & 0xFFFF;
        let unit = match cmd {
            command::SIDE_STEP_RIGHT | command::TURN_RIGHT => self
                .modifiers
                .get(&(style, serial))
                .or_else(|| self.modifiers.get(&(0, serial)))
                .copied(),
            _ => self
                .cycles
                .get(&(style, serial))
                .or_else(|| self.cycles.get(&(self.default_style, serial)))
                .copied(),
        };
        let Some(u) = unit else {
            return Rate::ZERO;
        };
        Rate {
            velocity: u.velocity * speed,
            omega: u.omega * speed,
            pos_frame_rate: u.pos_frame_rate * speed,
        }
    }

    /// [`state_rate`] over this table: the three slots' rates, additive (§3.6).
    pub fn state_rate(&self, state: &InterpretedMotionState) -> Rate {
        let style = state.current_style;
        let f = self.ground_rate(style, state.forward_command, state.forward_speed);
        let s = self.ground_rate(style, state.sidestep_command, state.sidestep_speed);
        let t = self.ground_rate(style, state.turn_command, state.turn_speed);
        Rate {
            velocity: f.velocity + s.velocity + t.velocity,
            omega: f.omega + s.omega + t.omega,
            pos_frame_rate: f.pos_frame_rate + s.pos_frame_rate + t.pos_frame_rate,
        }
    }
}

/// `get_max_speed` (§3.5) = `run_rate · 4.0` — the §3.11 smoothing budget.
pub fn max_speed(run_rate: f32) -> f32 {
    run_rate * consts::RUN_ANIM_SPEED
}

/// `EncumbranceSystem::LoadMod` (§3.5).
pub fn load_mod(load: f32) -> f32 {
    if load < 1.0 {
        1.0
    } else if load < 2.0 {
        2.0 - load
    } else {
        0.0
    }
}

/// `MovementSystem::GetRunRate(load, run_skill, scaling)` (§3.5). The client passes
/// `scaling = 1.0`.
///
/// **The 800 test is exact equality** on the float-converted skill — a skill of 801
/// falls back to the formula (≈ 4.19), not 4.5. ACE generalises it to `>= 800`; the
/// binary does not, and the binary is the authority (§4).
pub fn run_rate(load: f32, run_skill: f32, scaling: f32) -> f32 {
    if run_skill == 800.0 {
        return 18.0 / 4.0;
    }
    ((run_skill / (200.0 + run_skill)) * 11.0 * load_mod(load) + 4.0) / scaling / 4.0
}

/// `MovementSystem::GetJumpHeight(load, jump_skill, extent, scaling)` (§3.7).
pub fn jump_height(load: f32, jump_skill: f32, extent: f32, _scaling: f32) -> f32 {
    let h = (jump_skill / (jump_skill + 1300.0) * 22.2 + 0.05) * load_mod(load) * extent;
    h.max(0.35)
}

/// The smallest jump extent the power bar reports (§3.7).
pub const MIN_JUMP_EXTENT: f32 = 0.001;

/// `get_jump_v_z` (§3.7): `√(19.6 · jump_height)` — 19.6 = 2·g with g = 9.8.
/// Below [`MIN_JUMP_EXTENT`] the takeoff is zero.
pub fn jump_v_z(extent: f32, height: f32) -> f32 {
    if extent < MIN_JUMP_EXTENT {
        return 0.0;
    }
    (19.6 * height).sqrt()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::InterpretedMotionState;

    #[test]
    fn every_style_runs_at_exactly_four_metres_per_second() {
        // animation.md §3.7: run is 4.0000 in every stance that has one.
        for r in STYLE_RATES {
            if let Some(run) = r.run {
                assert_eq!(run, 4.0, "{}", r.name);
            }
        }
    }

    #[test]
    fn no_style_walks_at_the_3_12_constant() {
        // The finding of animation.md §3.7, asserted so a regression toward the old
        // movement.md §3.5 reading fails loudly here.
        for r in STYLE_RATES {
            assert!(
                (r.walk - consts::WALK_ANIM_SPEED).abs() > 0.1,
                "{} walks at {} — the 3.12 constant is jump takeoff, not ground speed",
                r.name,
                r.walk
            );
        }
        assert_eq!(rates_for(command::NON_COMBAT).unwrap().walk, 2.6017);
    }

    #[test]
    fn run_scales_linearly_in_the_command_speed() {
        // DG3e (§3.15.8): the run's forward rate is `pos_frame_rate` (the
        // `pos_frames` average the queue applies per frame), NOT the six-float
        // `velocity`, which is zero for every locomotion command.
        let r = ground_rate(command::NON_COMBAT, command::RUN_FORWARD, 2.5).unwrap();
        assert_eq!(r.velocity, Vec3::ZERO);
        assert_eq!(r.pos_frame_rate, Vec3::new(0.0, 10.0, 0.0));
        // Sign included: a negative speed reverses the motion.
        let r = ground_rate(command::NON_COMBAT, command::RUN_FORWARD, -1.0).unwrap();
        assert_eq!(r.pos_frame_rate, Vec3::new(0.0, -4.0, 0.0));
    }

    #[test]
    fn a_style_outside_the_table_is_none_not_zero() {
        assert!(ground_rate(0x8000_0099, command::WALK_FORWARD, 1.0).is_none());
        // …and a style with no run cycle refuses the run command rather than walking.
        assert!(ground_rate(0x8000_00E8, command::RUN_FORWARD, 1.0).is_none());
        assert!(ground_rate(0x8000_00E8, command::WALK_FORWARD, 1.0).is_some());
    }

    #[test]
    fn turn_contributes_omega_and_no_translation() {
        let r = ground_rate(command::NON_COMBAT, command::TURN_RIGHT, 1.5).unwrap();
        assert_eq!(r.velocity, Vec3::ZERO);
        assert_eq!(r.omega, Vec3::new(0.0, 0.0, -2.25));
    }

    #[test]
    fn the_state_rate_composes_forward_and_turn_additively() {
        let s = InterpretedMotionState {
            forward_command: command::RUN_FORWARD,
            forward_speed: 2.0,
            turn_command: command::TURN_RIGHT,
            turn_speed: 1.0,
            ..Default::default()
        };
        let r = state_rate(&s).unwrap();
        // DG3e: the run's forward rate is `pos_frame_rate`; the turn's omega is
        // still applied every step. The six-float `velocity` is zero (no sidestep).
        assert_eq!(r.velocity, Vec3::ZERO);
        assert_eq!(r.pos_frame_rate, Vec3::new(0.0, 8.0, 0.0));
        assert_eq!(r.omega, Vec3::new(0.0, 0.0, -1.5));
    }

    #[test]
    fn run_rate_identities_from_the_spec() {
        assert!((run_rate(0.0, 0.0, 1.0) - 1.0).abs() < 1e-6);
        assert!(
            (run_rate(0.0, 800.0, 1.0) - 4.5).abs() < 1e-6,
            "the sentinel"
        );
        // Exact equality only: 801 falls back to the formula (§4) — 3.2005, well
        // under the sentinel's 4.5. (movement.md §3.5's parenthetical "≈ 4.19" for
        // skill 801 is arithmetically impossible under its own formula, whose supremum
        // is (11+4)/4 = 3.75; logged for the RE lane. The load-bearing claim — exact
        // equality, not ACE's `>=` — is what this asserts.)
        let r801 = run_rate(0.0, 801.0, 1.0);
        assert!((r801 - 3.2005).abs() < 1e-3, "{r801}");
        assert!(r801 < 3.75, "the formula's supremum");
        // Monotone in skill, and burden slows you down.
        assert!(run_rate(0.0, 300.0, 1.0) < run_rate(0.0, 400.0, 1.0));
        assert!(run_rate(1.5, 400.0, 1.0) < run_rate(0.0, 400.0, 1.0));
        assert!(
            (run_rate(2.0, 400.0, 1.0) - 1.0).abs() < 1e-6,
            "load ≥ 2 → 1.0"
        );
    }

    #[test]
    fn jump_takeoff_has_a_floor_at_the_0_35_height() {
        let h = jump_height(0.0, 0.0, 0.001, 1.0);
        assert_eq!(h, 0.35);
        // √(19.6·0.35) = 2.6192 — the value 6,790 corpus jumps carry exactly.
        assert!(
            (jump_v_z(0.5, h) - 2.6192).abs() < 1e-3,
            "{}",
            jump_v_z(0.5, h)
        );
        assert_eq!(jump_v_z(0.0005, h), 0.0);
    }

    #[test]
    fn the_state_velocity_cap_is_a_vector_cap() {
        let s = InterpretedMotionState {
            forward_command: command::RUN_FORWARD,
            forward_speed: 1.0,
            sidestep_command: command::SIDE_STEP_RIGHT,
            sidestep_speed: 3.0,
            ..Default::default()
        };
        // 4.0 forward + 3.75 right = 5.5 long, capped to run_rate·4 = 4.0.
        let v = state_velocity(&s, 1.0);
        assert!((v.length() - 4.0).abs() < 1e-4, "{v:?}");
    }

    #[test]
    fn a_backwards_running_jump_takes_off_at_backwards_times_run_rate() {
        // §4's "run applies to negative walk speeds too", on the one path where it is
        // capture-witnessed: `phys-track`'s jump group predicts this exactly from a run
        // rate measured on a *forward* jump in the same capture (−6.2037 at rate
        // 3.05905).
        let raw = crate::state::RawMotionState {
            current_holdkey: crate::command::HoldKey::Run,
            forward_command: command::WALK_BACKWARDS,
            ..Default::default()
        };
        let interp = crate::state::apply_raw_movement(&raw, 3.05905);
        // Still WalkForward, never RunForward — the `speed > 0` test.
        assert_eq!(interp.forward_command, command::WALK_FORWARD);
        let v = state_velocity(&interp, 3.05905);
        assert!((v.y - -6.2037).abs() < 1e-3, "{v:?}");
    }

    #[test]
    fn jump_takeoff_uses_the_3_12_constant_while_the_ground_used_2_6() {
        // The reproduced discontinuity of animation.md §3.7.
        let s = InterpretedMotionState {
            forward_command: command::WALK_FORWARD,
            forward_speed: 1.0,
            ..Default::default()
        };
        // DG3e: the ground walk rate is `pos_frame_rate` (applied per frame from
        // the walk `pos_frames`); the jump takeoff still reads the 3.12 constant.
        assert_eq!(state_rate(&s).unwrap().pos_frame_rate.y, 2.6017);
        assert_eq!(state_velocity(&s, 2.0).y, 3.12);
    }
}

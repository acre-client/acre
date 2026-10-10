//! The two motion states and the raw → interpreted transform. From
//! `specs/physics/movement.md` §3.3–§3.4.
//!
//! `RawMotionState` is what the player is pressing; `InterpretedMotionState` is what
//! the physics is actually doing. `CMotionInterp::apply_raw_movement` translates one
//! into the other: left-handed commands become their right-handed twins with negated
//! speed, walk-backwards becomes walk-forward × −0.65, and a held Run key turns
//! WalkForward into RunForward and multiplies by the character's run rate.

use crate::command::{command, HoldKey};

/// The seven speed constants (§3.5 table), script-extracted from both retail images by
/// the RE recipe.
pub mod consts {
    /// **Not the ground walk speed** — see [`super::super::rates`]. This constant is
    /// read by `get_state_velocity` only, i.e. the jump takeoff.
    pub const WALK_ANIM_SPEED: f32 = 3.12;
    /// The run speed unit, m/s per run_rate — and, per `animation.md` §3.7, exactly
    /// the ground rate the run animation covers.
    pub const RUN_ANIM_SPEED: f32 = 4.0;
    pub const SIDESTEP_ANIM_SPEED: f32 = 1.25;
    pub const BACKWARDS_FACTOR: f32 = 0.65;
    pub const SIDESTEP_FACTOR: f32 = 0.5;
    pub const RUN_TURN_FACTOR: f32 = 1.5;
    pub const MAX_SIDESTEP_ANIM_RATE: f32 = 3.0;
    /// The hard clamp in `CPhysicsObj::set_velocity`.
    pub const MAX_VELOCITY: f32 = 50.0;

    /// `adjust_motion`'s sidestep multiplier: `(walk/sidestep)·sidestep_factor`
    /// = 1.248 (§3.4). `animation.md` §3.7 confirms this factor still applies on top
    /// of the *style's* sidestep rate.
    pub const SIDESTEP_ADJUST: f32 = (WALK_ANIM_SPEED / SIDESTEP_ANIM_SPEED) * SIDESTEP_FACTOR;
}

/// One entry of a motion state's action list (§3.3): `{u16 command_index, u16 stamp
/// (bit 15 = autonomous), f32 speed}`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ActionEntry {
    pub command_index: u16,
    /// The low 15 bits of the action stamp.
    pub stamp: u16,
    /// Bit 15 of the stamp word.
    pub autonomous: bool,
    pub speed: f32,
}

impl ActionEntry {
    pub const AUTONOMOUS_BIT: u16 = 0x8000;
}

/// `RawMotionState` (§3.3) — what is pressed. Defaults are the ctor's.
#[derive(Debug, Clone, PartialEq)]
pub struct RawMotionState {
    pub current_holdkey: HoldKey,
    pub current_style: u32,
    pub forward_command: u32,
    pub forward_holdkey: HoldKey,
    pub forward_speed: f32,
    pub sidestep_command: u32,
    pub sidestep_holdkey: HoldKey,
    pub sidestep_speed: f32,
    pub turn_command: u32,
    pub turn_holdkey: HoldKey,
    pub turn_speed: f32,
    pub actions: Vec<ActionEntry>,
}

impl Default for RawMotionState {
    fn default() -> RawMotionState {
        RawMotionState {
            current_holdkey: HoldKey::None,
            current_style: command::NON_COMBAT,
            forward_command: command::READY,
            forward_holdkey: HoldKey::Invalid,
            forward_speed: 1.0,
            sidestep_command: 0,
            sidestep_holdkey: HoldKey::Invalid,
            sidestep_speed: 1.0,
            turn_command: 0,
            turn_holdkey: HoldKey::Invalid,
            turn_speed: 1.0,
            actions: Vec::new(),
        }
    }
}

/// `InterpretedMotionState` (§3.3) — what physics does: the same slots minus the hold
/// keys.
#[derive(Debug, Clone, PartialEq)]
pub struct InterpretedMotionState {
    pub current_style: u32,
    pub forward_command: u32,
    pub forward_speed: f32,
    pub sidestep_command: u32,
    pub sidestep_speed: f32,
    pub turn_command: u32,
    pub turn_speed: f32,
    pub actions: Vec<ActionEntry>,
}

impl Default for InterpretedMotionState {
    fn default() -> InterpretedMotionState {
        InterpretedMotionState {
            current_style: command::NON_COMBAT,
            forward_command: command::READY,
            forward_speed: 1.0,
            sidestep_command: 0,
            sidestep_speed: 1.0,
            turn_command: 0,
            turn_speed: 1.0,
            actions: Vec::new(),
        }
    }
}

/// `CMotionInterp::adjust_motion` (§3.4): the left→right / backwards→forward
/// normalisation, then `apply_run_to_command` when the resolved hold key is Run.
///
/// `run_rate` is the mover's run rate (§3.5) — from the weenie's `InqRunRate` where
/// the client has qualities, else the object's `my_run_rate` (which inbound MoveTo
/// messages carry, §3.10).
pub fn adjust_motion(command: u32, speed: f32, holdkey: HoldKey, run_rate: f32) -> (u32, f32) {
    let (mut command, mut speed) = match command {
        command::TURN_LEFT => (command::TURN_RIGHT, -speed),
        command::SIDE_STEP_LEFT => (command::SIDE_STEP_RIGHT, -speed * consts::SIDESTEP_ADJUST),
        command::SIDE_STEP_RIGHT => (command::SIDE_STEP_RIGHT, speed * consts::SIDESTEP_ADJUST),
        command::WALK_BACKWARDS => (command::WALK_FORWARD, speed * -consts::BACKWARDS_FACTOR),
        other => (other, speed),
    };

    if holdkey == HoldKey::Run {
        match command {
            command::WALK_FORWARD => {
                // Run applies to negative (backwards) speeds too, but the command
                // stays WalkForward there — the test is `speed > 0` (§4).
                if speed > 0.0 {
                    command = command::RUN_FORWARD;
                }
                speed *= run_rate;
            }
            command::TURN_RIGHT => speed *= consts::RUN_TURN_FACTOR,
            command::SIDE_STEP_RIGHT => {
                speed *= run_rate;
                let sign = if speed < 0.0 { -1.0 } else { 1.0 };
                if speed.abs() > consts::MAX_SIDESTEP_ANIM_RATE {
                    speed = sign * consts::MAX_SIDESTEP_ANIM_RATE;
                }
            }
            _ => {}
        }
    }
    (command, speed)
}

/// `CMotionInterp::apply_raw_movement` (§3.4): copy raw → interpreted, running
/// [`adjust_motion`] on each of the three slots with its resolved hold key.
pub fn apply_raw_movement(raw: &RawMotionState, run_rate: f32) -> InterpretedMotionState {
    let hk = |slot| HoldKey::resolve(slot, raw.current_holdkey);
    let (forward_command, forward_speed) = adjust_motion(
        raw.forward_command,
        raw.forward_speed,
        hk(raw.forward_holdkey),
        run_rate,
    );
    let (sidestep_command, sidestep_speed) = adjust_motion(
        raw.sidestep_command,
        raw.sidestep_speed,
        hk(raw.sidestep_holdkey),
        run_rate,
    );
    let (turn_command, turn_speed) = adjust_motion(
        raw.turn_command,
        raw.turn_speed,
        hk(raw.turn_holdkey),
        run_rate,
    );
    InterpretedMotionState {
        current_style: raw.current_style,
        forward_command,
        forward_speed,
        sidestep_command,
        sidestep_speed,
        turn_command,
        turn_speed,
        actions: raw.actions.clone(),
    }
}

/// `CMotionInterp::contact_allows_move` (§3.4): turning, `Falling 0x40000015` and
/// `Dead 0x40000011` are always allowed; anything else needs the object either not
/// gravity-bound or holding **both** CONTACT and ON_WALKABLE.
///
/// **Item RB2** — the ground test runs only under its two preconditions, the weenie's
/// `IsCreature()` (vtable `+0x2C`) and `GRAVITY_PS` (`movement.md` §3.7.1 (2) — the same
/// run; `remote-objects.md` §3.1 step 3: *"For a creature (`IsCreature`)
/// `contact_allows_move(forward)` is 0 …"*, *"A non-creature (a door) is never refused"*).
pub fn contact_allows_move(
    cmd: u32,
    creature: bool,
    gravity_bound: bool,
    contact: bool,
    on_walkable: bool,
) -> bool {
    match cmd {
        command::TURN_RIGHT | command::TURN_LEFT | command::FALLING | command::DEAD => true,
        _ => !creature || !gravity_bound || (contact && on_walkable),
    }
}

/// `CMotionInterp::motion_allows_jump(cmd)` (`movement.md` §3.7.2): **0x48**
/// for a command in the no-jump set, 0 otherwise. The set is stated PER BUILD
/// and this is the **11.6096** column (`$AC_INSTALL` is 11.6096): `Sanctuary
/// 0x10000057`, `[0x1000006F, 0x10000078]`, `[0x1000012B, 0x10000134]`,
/// `0x1000019B`, `Fallen 0x40000008`, `[0x40000016, 0x40000018]`,
/// `[0x4000001E, 0x40000039]`, `[0x41000012, 0x41000014]` — the
/// sitting/lying/emoting families. 11.4186 lacks `Sanctuary` and `0x1000019B`
/// and carries the emote block three lower (§3.2.1's index shift); that
/// column is not built here. Item JH2 (A·R200).
pub fn motion_allows_jump(cmd: u32) -> u32 {
    const NO_JUMP: &[(u32, u32)] = &[
        (command::SANCTUARY, command::SANCTUARY),
        (0x1000_006F, 0x1000_0078),
        (0x1000_012B, 0x1000_0134),
        (0x1000_019B, 0x1000_019B),
        (command::FALLEN, command::FALLEN),
        (0x4000_0016, 0x4000_0018),
        (0x4000_001E, 0x4000_0039),
        (0x4100_0012, 0x4100_0014),
    ];
    if NO_JUMP.iter().any(|&(lo, hi)| (lo..=hi).contains(&cmd)) {
        0x48
    } else {
        0
    }
}

/// `CMotionInterp::DoInterpretedMotion`'s stored `jump_error_code`
/// (`movement.md` §3.7.1 (4)): *"`motion_allows_jump(the motion being
/// queued)`, or, when that is 0 and the motion does not carry bit
/// `0x10000000`, `motion_allows_jump(the current forward command)`"*. The
/// value `add_to_queue` writes into the pending node the release's fourth arm
/// reads off the head. Item LG2 (U51).
pub fn queued_jump_error(cmd: u32, forward: u32) -> u32 {
    let own = motion_allows_jump(cmd);
    if own != 0 || cmd & crate::command::class::ACTION != 0 {
        own
    } else {
        motion_allows_jump(forward)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn motion_allows_jump_is_the_11_6096_column() {
        // Every stated range's two ends refuse; the neighbours outside them do not.
        for &(lo, hi) in &[
            (0x1000_0057u32, 0x1000_0057u32),
            (0x1000_006F, 0x1000_0078),
            (0x1000_012B, 0x1000_0134),
            (0x1000_019B, 0x1000_019B),
            (0x4000_0008, 0x4000_0008),
            (0x4000_0016, 0x4000_0018),
            (0x4000_001E, 0x4000_0039),
            (0x4100_0012, 0x4100_0014),
        ] {
            assert_eq!(motion_allows_jump(lo), 0x48, "{lo:#x}");
            assert_eq!(motion_allows_jump(hi), 0x48, "{hi:#x}");
            assert_eq!(motion_allows_jump(lo - 1), 0, "{:#x}", lo - 1);
            assert_eq!(motion_allows_jump(hi + 1), 0, "{:#x}", hi + 1);
        }
        // `Dead 0x40000011` is NOT in the set (A·R200's correction); neither are
        // Ready, the walk/run cycles, nor 11.4186's shifted emote block start.
        for c in [
            command::DEAD,
            command::READY,
            command::WALK_FORWARD,
            command::RUN_FORWARD,
            0x1000_0128,
        ] {
            assert_eq!(motion_allows_jump(c), 0, "{c:#x}");
        }
    }

    fn walking(hold: HoldKey) -> RawMotionState {
        RawMotionState {
            current_holdkey: hold,
            forward_command: command::WALK_FORWARD,
            ..Default::default()
        }
    }

    #[test]
    fn defaults_match_the_ctor() {
        let r = RawMotionState::default();
        assert_eq!(r.current_holdkey, HoldKey::None);
        assert_eq!(r.current_style, command::NON_COMBAT);
        assert_eq!(r.forward_command, command::READY);
        assert_eq!(r.forward_holdkey, HoldKey::Invalid);
        assert_eq!(r.forward_speed, 1.0);
        assert_eq!(r.sidestep_command, 0);
        assert_eq!(r.turn_command, 0);
    }

    #[test]
    fn run_turns_walk_forward_into_run_forward_and_scales_by_run_rate() {
        let i = apply_raw_movement(&walking(HoldKey::Run), 2.5);
        assert_eq!(i.forward_command, command::RUN_FORWARD);
        assert_eq!(i.forward_speed, 2.5);
    }

    #[test]
    fn walk_backwards_with_run_stays_walk_forward_but_still_scales() {
        // §4: the command stays WalkForward (the `speed > 0` test) yet run_rate applies.
        let raw = RawMotionState {
            current_holdkey: HoldKey::Run,
            forward_command: command::WALK_BACKWARDS,
            ..Default::default()
        };
        let i = apply_raw_movement(&raw, 2.0);
        assert_eq!(i.forward_command, command::WALK_FORWARD);
        assert!((i.forward_speed - (-0.65 * 2.0)).abs() < 1e-6, "{i:?}");
    }

    #[test]
    fn turn_left_becomes_turn_right_with_a_negated_speed() {
        let raw = RawMotionState {
            turn_command: command::TURN_LEFT,
            ..Default::default()
        };
        let i = apply_raw_movement(&raw, 1.0);
        assert_eq!(i.turn_command, command::TURN_RIGHT);
        assert_eq!(i.turn_speed, -1.0);
    }

    #[test]
    fn sidestep_left_negates_and_takes_the_1_248_factor() {
        let raw = RawMotionState {
            sidestep_command: command::SIDE_STEP_LEFT,
            ..Default::default()
        };
        let i = apply_raw_movement(&raw, 1.0);
        assert_eq!(i.sidestep_command, command::SIDE_STEP_RIGHT);
        assert!((i.sidestep_speed + 1.248).abs() < 1e-6, "{i:?}");
    }

    #[test]
    fn running_sidestep_clamps_at_the_anim_rate_keeping_its_sign() {
        let raw = RawMotionState {
            current_holdkey: HoldKey::Run,
            sidestep_command: command::SIDE_STEP_LEFT,
            ..Default::default()
        };
        // −1.248 × 3.0 = −3.744 → clamped to −3.0.
        let i = apply_raw_movement(&raw, 3.0);
        assert_eq!(i.sidestep_speed, -3.0);
    }

    #[test]
    fn running_turn_takes_the_turn_factor_not_the_run_rate() {
        let raw = RawMotionState {
            current_holdkey: HoldKey::Run,
            turn_command: command::TURN_RIGHT,
            ..Default::default()
        };
        let i = apply_raw_movement(&raw, 2.5);
        assert_eq!(i.turn_speed, 1.5);
    }

    #[test]
    fn a_slot_hold_key_overrides_the_state_hold_key() {
        let raw = RawMotionState {
            current_holdkey: HoldKey::Run,
            forward_command: command::WALK_FORWARD,
            forward_holdkey: HoldKey::None,
            ..Default::default()
        };
        let i = apply_raw_movement(&raw, 2.0);
        assert_eq!(i.forward_command, command::WALK_FORWARD);
        assert_eq!(i.forward_speed, 1.0);
    }

    #[test]
    fn turning_is_allowed_without_ground_contact_but_walking_is_not() {
        assert!(contact_allows_move(
            command::TURN_RIGHT,
            true,
            true,
            false,
            false
        ));
        assert!(!contact_allows_move(
            command::WALK_FORWARD,
            true,
            true,
            true,
            false
        ));
        assert!(contact_allows_move(
            command::WALK_FORWARD,
            true,
            true,
            true,
            true
        ));
        assert!(contact_allows_move(
            command::WALK_FORWARD,
            true,
            false,
            false,
            false
        ));
        // Item RB2: a non-creature is never refused.
        assert!(contact_allows_move(
            command::WALK_FORWARD,
            false,
            true,
            false,
            false
        ));
    }
}

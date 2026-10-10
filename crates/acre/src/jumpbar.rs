//! Item JH2 — the jump CHARGE and the "Height" bar: `ClientCombatSystem`'s
//! three jump verbs over the combat model and the motion driver
//! (`physics/movement.md` §3.7.3), and `gmPowerbarUI`'s three notice handlers
//! over the gameplay tree (`ui/panels.md` §6.11.1).
//!
//! The charge is *"wall-clock time over one constant, and nothing else"*:
//! `GetPowerBarLevel = clamp((Timer::cur_time − buildStartTime) / T, 0, 1)`,
//! `T` = 1.0 s, or 0.8 s when the interpreted `current_style` is
//! `DualWieldCombat` ([`ac_combat::power_bar_level`], the same function that
//! serves the attack bar). The key's start edge is [`commence_jump`], the end
//! edge [`do_jump`]; [`finish_jump`] is the cleanup `DoJump` runs on both arms
//! and the two cancel paths (`LoseKeyboardFocus`, the Escape ladder) run on
//! their own — a cancel costs the charge and sends no `Jump`.
//!
//! *"The extent IS the bar's level"*: `DoJump` reads the level once, raises it
//! to `MIN_JUMP_EXTENT` ([`jump_power_level`]), THEN runs `FinishJump` (which
//! zeroes the stamp — so the read must come first), and hands that float to
//! `CMotionInterp::jump`. No second curve, no rounding, no quantisation.
//!
//! The bar: `BeginPowerbar(mode)` = `SetState(<the mode's STATE>)` on the
//! panel root + latch + level 0 + show; `SetPowerbarLevel(mode, f32)` writes the
//! meter's IMMEDIATE `position` 0x69 when the mode is the latched one;
//! `FinishPowerbar(mode)` = clear + 0 + hide. One [`PowerBarUi`] serves both
//! layouts — `gmFloatyPowerBarUI` derives from `gmPowerbarUI` and overrides no
//! handler — so the classic HUD's `classic_floatypowerbar` root 0x10000612 is
//! bound here, with the classic 0x10000033 as the fallback.

use ac_combat::{CombatMode, CombatModel, PowerBarMode, PowerBarNotice};
use ac_physics::rates;
use ac_physics::PhysicsError;
use ac_proto::combat::CombatAction;
use ac_ui::panels::powerbar;
use ac_ui::tree::UiManager;

use crate::movement::{MoveDriver, Outgoing};

/// `classic_floatypowerbar` 0x21000072's root — `gmFloatyPowerBarUI`.
pub const FLOATY_ROOT: u32 = 0x1000_0612;
/// The element of `classic_gameplay` that hosts it by base reference
/// (`panels.md` §5.3.1 read order 3): in the built tree the outer reference's
/// id wins (`framework.md` §3.4), so THIS is the panel root the HUD drives.
pub const FLOATY_HOST: u32 = 0x1000_0613;
/// The 2013 element `m_RecklessnessField`, hidden unconditionally at `PostInit`.
pub const RECKLESSNESS_FIELD: u32 = 0x1000_05EE;

/// `GetJumpPowerLevel` (§3.7 / §3.7.3): `max(GetPowerBarLevel(), MIN_JUMP_EXTENT)`
/// — the one read `DoJump` makes, and what the Escape ladder reads. Reads no
/// vital. Zero when no build is in progress, so a tap is `0.001`.
pub fn jump_power_level(model: &CombatModel, now: f64) -> f32 {
    model.power_bar_level(now).max(rates::MIN_JUMP_EXTENT)
}

/// What `CommenceJump` produced, in send order: the `CancelAttack` an
/// auto-repeat attack in progress costs, the bar's notices, and the
/// `MoveToState` the charge posture sends *"at once, before any of the charge
/// has elapsed"* — `SendMovementEvent` is the LAST thing `CommenceJump` does.
#[derive(Debug, Default)]
pub struct Commenced {
    pub cancel: Option<CombatAction>,
    pub notices: Vec<PowerBarNotice>,
    pub outs: Vec<Outgoing>,
    /// `jump_pending` was already set: the repeat key-down was swallowed and
    /// nothing above was produced.
    pub swallowed: bool,
}

/// `ClientCombatSystem::CommenceJump` (§3.7.3) — the jump key's START edge.
/// In order: a repeat while `jump_pending` does nothing; `charge_jump` (the
/// motion interpolator's gate — 0x49 / 0x48 refuse here and the caller speaks
/// them); `Event_CancelAttack` for an auto-repeat attack; the bar's
/// `SetPowerbarLevel(<old>, 0)` / `jump_pending` / `PBM_JUMP` /
/// `BeginPowerbar` / `StartPowerBarBuild` (the stamp `buildStartTime = now`);
/// and finally the movement event. `load` is the character's `InqLoad`
/// (`inventory.md` §3.13), `now` the frame's one clock read.
pub fn commence_jump(
    model: &mut CombatModel,
    driver: &mut MoveDriver,
    load: f32,
    now: f64,
) -> Result<Commenced, PhysicsError> {
    if model.jump_pending() {
        return Ok(Commenced {
            swallowed: true,
            ..Default::default()
        });
    }
    let outs = driver.charge_jump(load)?;
    let cancel = model.on_movement_interrupt();
    model.set_style(driver.sim.obj.interpreted.current_style);
    let notices = model.commence_jump(now);
    Ok(Commenced {
        cancel,
        notices,
        outs,
        swallowed: false,
    })
}

/// `ClientCombatSystem::UseTime`'s `PBM_JUMP` arm (§3.7.3): once per tick
/// while the build is in progress, the level → `SetPowerbarLevel(PBM_JUMP,
/// level)` — *"the only thing that moves the bar"*. The stance is re-read
/// here because `GetPowerBarLevel` reads it on every call.
pub fn use_time(model: &mut CombatModel, driver: &MoveDriver, now: f64) -> Option<PowerBarNotice> {
    model.set_style(driver.sim.obj.interpreted.current_style);
    model.use_time_jump(now)
}

/// `FinishJump` (§3.7.3), both halves: the bar's (build cleared, stamp zeroed,
/// `FinishPowerbar(mode)`, `PBM_UNDEF`, `jump_pending` cleared — the model's)
/// and the motion interpolator's (`standing_longjump` cleared — the driver's).
pub fn finish_jump(model: &mut CombatModel, driver: &mut MoveDriver) -> Vec<PowerBarNotice> {
    driver.finish_jump();
    model.finish_jump()
}

/// What `DoJump(autonomous = true)` produced: the extent it read, the cleanup's
/// notices, and the jump's answer (the `Jump` event on success; the refusal
/// code on a non-zero ladder answer, with nothing about the body changed).
#[derive(Debug)]
pub struct Released {
    pub extent: f32,
    pub notices: Vec<PowerBarNotice>,
    pub jump: Result<Vec<Outgoing>, PhysicsError>,
}

/// `ClientCombatSystem::DoJump(autonomous = true)` (§3.7.3) — the jump key's END
/// edge: read `GetJumpPowerLevel` ONCE, then `FinishJump`, then
/// `CMotionInterp::jump(extent)` with that same float; on success the
/// `JumpPack` goes out. `jump_skill` and `load` are `InqJumpVelocity`'s
/// inputs (item JH1); the refusal ladder is `PhysicsObj::jump_is_allowed`.
pub fn do_jump(
    model: &mut CombatModel,
    driver: &mut MoveDriver,
    now: f64,
    jump_skill: Option<f32>,
    load: f32,
) -> Released {
    model.set_style(driver.sim.obj.interpreted.current_style);
    // The read comes FIRST: FinishJump zeroes the stamp.
    let extent = jump_power_level(model, now);
    let notices = finish_jump(model, driver);
    // §3.7.3: the key-up calls `DoJump(autonomous = true)` — a LITERAL at that call site,
    // not a state read — so the release always runs the local `CMotionInterp::jump`
    // (which cancels a running MoveTo itself, §3.7.1) and sends the `JumpPack`, whoever
    // holds control (item JM1; MJ1 branched on `controlled_by_server` here and sent only
    // `0xF7C9` after any server stance or swing).
    let jump = driver.jump(extent, jump_skill, load);
    Released {
        extent,
        notices,
        jump,
    }
}

/// The root STATE `RecvNotice_BeginPowerbar` enters for a mode (§6.11.1's
/// four looks): jump 0x10000042; advanced combat 0x10000043 (melee) or
/// 0x10000044 (missile, by `ClientCombatSystem::combatMode`); DDD 0x10000045.
/// `PBM_COMBAT` is `None` — the handler returns at once on it (the classic
/// attack bar is `gmCombatUI`'s own meter), and so is `PBM_UNDEF`.
pub fn state_for(mode: PowerBarMode, combat_mode: CombatMode) -> Option<u32> {
    match mode {
        PowerBarMode::Jump => Some(powerbar::STATE_JUMP),
        PowerBarMode::AdvancedCombat => Some(if combat_mode == CombatMode::Missile {
            powerbar::STATE_ADVANCED_MISSILE
        } else {
            powerbar::STATE_ADVANCED_MELEE
        }),
        PowerBarMode::Ddd => Some(powerbar::STATE_DDD),
        PowerBarMode::Combat | PowerBarMode::Undef => None,
    }
}

/// `gmPowerbarUI` (§6.11.1): the panel root and its meter in one gameplay
/// tree, and the latched mode. Built once by [`PowerBarUi::attach`]
/// (`PostInit`), driven by [`PowerBarUi::recv`].
#[derive(Debug, Clone, Copy)]
pub struct PowerBarUi {
    pub root: usize,
    pub meter: usize,
    latched: Option<PowerBarMode>,
}

impl PowerBarUi {
    /// `gmFloatyPowerBarUI::PostInit`: bind the root — the classic HUD's hosted
    /// floaty (element 0x10000613, the base reference to 0x10000612), else a
    /// tree built from the floaty layout itself — and its meter
    /// 0x10000034, and hide the 2013 `m_RecklessnessField` unconditionally.
    /// The root stays as the DAT authored it (`UICore_Element_hide` = 1: *"the
    /// bar does not exist on screen until `BeginPowerbar` shows it"*). `None`
    /// when the tree carries neither root.
    pub fn attach(mgr: &mut UiManager) -> Option<PowerBarUi> {
        // `panels.md` §5.3.11 (d) / §6.11.1 (A·R403, item WV1): only the FLOATY bar's
        // `PostInit` registers the three notices; the plain `gmPowerbarUI` (the SBOX's
        // `classic_powerbar` 0x10000044) registers none and is never driven or shown.
        let root = mgr
            .get_element(FLOATY_HOST)
            .or_else(|| mgr.get_element(FLOATY_ROOT))?;
        let meter = mgr.find_in_subtree(root, powerbar::METER)?;
        if let Some(r) = mgr.find_in_subtree(root, RECKLESSNESS_FIELD) {
            mgr.set_visible(r, false);
        }
        Some(PowerBarUi {
            root,
            meter,
            latched: None,
        })
    }

    pub fn latched(&self) -> Option<PowerBarMode> {
        self.latched
    }

    /// The three handlers, keyed on the notice's mode (§6.11.1's table):
    ///
    /// * `Begin(mode)` — `PBM_COMBAT` returns immediately; otherwise
    ///   `SetState(<the mode's STATE>)` on the root (`pass_to_children` carries
    ///   it into the meter, the fill child and the label — one call re-skins all
    ///   three), latch the mode, write the meter's level **0.0**, `SetVisible(true)`;
    /// * `SetLevel(mode, f)` — if `mode` is the latched one, write `f` to the
    ///   meter's immediate `position` 0x69; otherwise ignore;
    /// * `Finish(mode)` — if `mode` matches: clear the latch, write 0.0, hide.
    pub fn recv(&mut self, mgr: &mut UiManager, combat_mode: CombatMode, notice: PowerBarNotice) {
        match notice {
            PowerBarNotice::Begin(mode) => {
                let Some(state) = state_for(mode, combat_mode) else {
                    return;
                };
                mgr.set_state(self.root, state);
                self.latched = Some(mode);
                mgr.set_meter_position(self.meter, 0.0);
                mgr.set_visible(self.root, true);
            }
            PowerBarNotice::SetLevel(mode, level) => {
                if self.latched == Some(mode) {
                    mgr.set_meter_position(self.meter, level);
                }
            }
            PowerBarNotice::Finish(mode) => {
                if self.latched == Some(mode) {
                    self.latched = None;
                    mgr.set_meter_position(self.meter, 0.0);
                    mgr.set_visible(self.root, false);
                }
            }
        }
    }

    /// Feed a whole send-order batch (a `CommenceJump`'s three, a
    /// `FinishJump`'s one).
    pub fn recv_all(
        &mut self,
        mgr: &mut UiManager,
        combat_mode: CombatMode,
        notices: impl IntoIterator<Item = PowerBarNotice>,
    ) {
        for n in notices {
            self.recv(mgr, combat_mode, n);
        }
    }
}

/// The three refusal codes `DoJump` / `CommenceJump` SPEAK (§3.7.1: 0x24, 0x48
/// and 0x49 print their string-table message — its wording is an UNKNOWN there
/// — *"every other code is silent"*): the printed line, or `None` for silence.
pub fn refusal_line(e: &PhysicsError) -> Option<String> {
    match e {
        PhysicsError::JumpRefused(r) => match r.code() {
            0x24 => Some("cant_jump_in_air".to_string()),
            0x48 => Some("cant_jump_position".to_string()),
            0x49 => Some("cant_jump_load".to_string()),
            _ => None,
        },
        other => Some(format!("jump: {other}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_jump_power_level_floors_at_min_extent() {
        let m = CombatModel::new(None);
        // No build: GetPowerBarLevel is 0.0, the accessor raises it to 0.001.
        assert_eq!(jump_power_level(&m, 5.0), rates::MIN_JUMP_EXTENT);
        let mut m = CombatModel::new(None);
        m.start_power_build(10.0);
        assert_eq!(jump_power_level(&m, 10.5), 0.5);
        assert_eq!(
            jump_power_level(&m, 13.0),
            1.0,
            "holding past full does nothing"
        );
    }

    #[test]
    fn commence_and_finish_route_the_three_notices() {
        let mut m = CombatModel::new(None);
        assert!(!m.jump_pending());
        let n = m.commence_jump(100.0);
        assert_eq!(
            n,
            vec![
                PowerBarNotice::SetLevel(PowerBarMode::Undef, 0.0),
                PowerBarNotice::Begin(PowerBarMode::Jump),
                PowerBarNotice::SetLevel(PowerBarMode::Jump, 0.0),
            ]
        );
        assert!(m.jump_pending());
        assert_eq!(m.power_bar_mode(), PowerBarMode::Jump);
        assert_eq!(
            m.use_time_jump(100.25),
            Some(PowerBarNotice::SetLevel(PowerBarMode::Jump, 0.25))
        );
        let f = m.finish_jump();
        assert_eq!(f, vec![PowerBarNotice::Finish(PowerBarMode::Jump)]);
        assert!(!m.jump_pending());
        assert_eq!(m.power_bar_mode(), PowerBarMode::Undef);
        assert_eq!(m.use_time_jump(100.5), None, "no build after FinishJump");
        assert_eq!(m.power_bar_level(100.5), 0.0, "the stamp is zeroed");
    }

    #[test]
    fn the_state_pick_follows_the_mode() {
        assert_eq!(
            state_for(PowerBarMode::Jump, CombatMode::NonCombat),
            Some(powerbar::STATE_JUMP)
        );
        assert_eq!(state_for(PowerBarMode::Combat, CombatMode::Melee), None);
        assert_eq!(
            state_for(PowerBarMode::AdvancedCombat, CombatMode::Missile),
            Some(powerbar::STATE_ADVANCED_MISSILE)
        );
        assert_eq!(
            state_for(PowerBarMode::AdvancedCombat, CombatMode::Melee),
            Some(powerbar::STATE_ADVANCED_MELEE)
        );
        assert_eq!(
            state_for(PowerBarMode::Ddd, CombatMode::Melee),
            Some(powerbar::STATE_DDD)
        );
    }
}

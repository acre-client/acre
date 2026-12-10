//! Keys, mouse and the keymap: the physical-key bindings, the camera and movement keys, the
//! click / double-click / wheel handlers and the use / target verbs they reach (moved out of
//! `acre.rs` at the 2026-09-10 split, see [`super`]).

use crate::panels as bind;
use crate::play::app::App;
use crate::play::app::BODY;
use crate::play::hud::{
    punched, CHAT_CLOSE_BUTTON, CONTENT_SHELL, EXAM_CLOSE_BUTTON, LOGOUT_BUTTON,
};
use crate::play::inventory::{quickslot_key, quickslot_well, ItemDrag};

/// The chat type every `ItemHolder::UseObject` / `TargetCompatibleWithObject` line is pushed
/// at (`ui/panels.md` §6.23.7, A·R280) — the spew box's one type (§6.32).
const USE_LINE_TYPE: u32 = 0x1A;

/// `CInputManager`'s `sm_timeDoubleClick` / `sm_timeTap` / `sm_cxDblClick` / `sm_cyDblClick`
/// (`ui/framework.md` §3.11.1, item DBL1): read from Windows ONCE at startup —
/// `GetDoubleClickTime()`, half of it, `GetSystemMetrics(SM_C[XY]DOUBLECLK) / 2` — and held
/// for the process, as retail's statics are. Every production `Mouse` is built from this.
pub fn startup_mouse_timing() -> ac_ui::input::Timing {
    static TIMING: std::sync::OnceLock<ac_ui::input::Timing> = std::sync::OnceLock::new();
    *TIMING.get_or_init(|| {
        let (ms, cx, cy) = crate::play::win32::double_click_values();
        ac_ui::input::Timing::from_system(u64::from(ms), cx, cy)
    })
}

/// `SetAutoRun`'s two literals (`physics/movement.md` §3.9.1 (c) 3–4) and the Escape arm's
/// (§3.9.1 (e) #4), each through `SendNotice_DisplayStringInfo(0x1A)`: exact text, no period.
const AUTORUN_ON: &str = "AutoRun ON";
const AUTORUN_OFF: &str = "AutoRun OFF";
const ACTION_INTERRUPTED: &str = "Action interrupted";
use ac_dat::keymap::ControlSpec;
use ac_inventory::place;
use ac_physics::command::{command, HoldKey};
use ac_physics::state::RawMotionState;
use ac_render::cameraset::{self};
use ac_ui::input::{self, Notice};
use ac_ui::keymap::{activation, walk};
use ac_ui::panels;
use ac_ui::tree::UiManager;
use std::collections::HashMap;
use std::time::Instant;
use winit::event::ElementState;
use winit::keyboard::{KeyCode, PhysicalKey};

/// What a §3.15.3 step 7 / §6.23.4 confirmation dialog will do on a **Yes**.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PendingUse {
    /// `CM_Inventory::Event_UseEvent` — `0x0036`.
    Plain(u32),
    /// `CM_Inventory::Event_UseWithTargetEvent` — `0x0035`.
    WithTarget { source: u32, target: u32 },
}

/// The input-map ids (`types/enums.md` §11.3: the engine maps `0x00–0x10` and the game
/// maps `0x10000002–0x1000000D`, in §11.3's order), each with who registers it in the
/// world and at what priority (`ui/framework.md` §3.11.2b, A·R174).
pub mod input_map {
    /// `MovementCommands` — `CPlayerSystem::RegisterInputMaps` at session begin, 1000;
    /// the callback is the `CommandInterpreter`.
    pub const MOVEMENT_COMMANDS: u32 = 4;
    /// `CameraControls` — the `CameraManager` ctor, 1000, never released.
    pub const CAMERA_CONTROLS: u32 = 5;
    /// `CameraAlternateControls` — pushed at 2000 while action `0x3E` is held.
    pub const CAMERA_ALTERNATE_CONTROLS: u32 = 6;
    /// `SystemKeys` — `Client::InitUI`, priority −1, never released.
    pub const SYSTEM_KEYS: u32 = 0x10;
    /// `Combat` — `ClientCombatSystem` at session begin, 1000.
    pub const COMBAT: u32 = 0x1000_0002;
    /// `MeleeCombat` / `MissileCombat` / `MagicCombat` — registered when the combat
    /// mode BECOMES 2 / 4 / 8 and released at the next change; 1000, always the newest.
    pub const MELEE_COMBAT: u32 = 0x1000_0003;
    pub const MISSILE_COMBAT: u32 = 0x1000_0004;
    pub const MAGIC_COMBAT: u32 = 0x1000_0005;
    /// `Emotes` — `CPlayerSystem`, session begin, 1000; the `CommandInterpreter`.
    pub const EMOTES: u32 = 0x1000_0006;
    /// `ItemSelectionCommands` — `CPlayerSystem`, session begin, 1000;
    /// `CPlayerSystem::OnAction`.
    pub const ITEM_SELECTION_COMMANDS: u32 = 0x1000_0007;
    /// `CharacterOptionCommands` — the same; no shipped KEYMAP has a section for it.
    pub const CHARACTER_OPTION_COMMANDS: u32 = 0x1000_0008;
    /// `UICommands` — `ClientUISystem::OnBeginCharacterSession`, 1000 (§3.20.1).
    pub const UI_COMMANDS: u32 = 0x1000_0009;
    /// `ChatCommands` — `gmMainChatUI::PostInit`, 1000 (`panels.md` §5.4.6).
    pub const CHAT_COMMANDS: u32 = 0x1000_000A;
    /// `QuickslotCommands` — `ClientUISystem::OnBeginCharacterSession`, right after
    /// `UICommands`, 1000.
    pub const QUICKSLOT_COMMANDS: u32 = 0x1000_000C;
    /// `ToggleChatEntry` — `gmMainChatUI::PostInit`, 3010, above any focused text.
    pub const TOGGLE_CHAT_ENTRY: u32 = 0x1000_000D;
    /// `MouseCommands` — `UIElementManager::Init`, priority 0; the manager's `OnAction`
    /// (§3.12.1): `Select*` / `SelectDbl*` on buttons 0–2 (item MK1).
    pub const MOUSE_COMMANDS: u32 = 0x03;
    /// `TargetedUsage` — `ClientUISystem::SetTargetMode` / `UseObject` / `ExamineObject`,
    /// **2000**, live while a target mode is armed (§3.11.2b; §3.11.9, item MK2): buttons
    /// 0 / 1 `Click` → `SelectLeft` / `SelectRight`.
    pub const TARGETED_USAGE: u32 = 0x1000_000B;
    /// `ScrollableControls` — a `UIElement_Scrollable` / `Scrollbar` at its focus priority
    /// (§3.11.6): `ScrollUp` / `ScrollDown` on the wheel, consumed by nothing.
    pub const SCROLLABLE_CONTROLS: u32 = 0x0A;
}

/// The in-world layer list `FireInputEvent` walks for a KEYBOARD event with no text
/// focus — `ui/framework.md` §3.11.2b's table under its list law (descending
/// priority; at an equal priority the NEWEST registration first):
///
/// - 3010 `ToggleChatEntry`;
/// - 2000 `CameraAlternateControls` while the alternate-mode key is held
///   (`TargetedUsage`, also 2000 while a targeting cursor is armed, binds only mouse
///   buttons, so no keyboard event can reach it);
/// - 1000, newest first: the combat mode's own map (`SetCombatMode` registers it after
///   the session broadcast), then the seven session-begin maps, then `ChatCommands`
///   and `CameraControls` (built before the session). The order among those nine is
///   not stated and is moot — no two of them bind one control (§3.11.2b's
///   shared-control table);
/// - −1 `SystemKeys`.
///
/// `combat_mode` is the wire value; `NonCombat` (1) registers no mode map.
pub fn layers_in_world(alternate_held: bool, combat_mode: u32) -> Vec<u32> {
    use input_map::*;
    let mut v = vec![TOGGLE_CHAT_ENTRY];
    if alternate_held {
        v.push(CAMERA_ALTERNATE_CONTROLS);
    }
    match combat_mode {
        2 => v.push(MELEE_COMBAT),
        4 => v.push(MISSILE_COMBAT),
        8 => v.push(MAGIC_COMBAT),
        _ => {}
    }
    v.extend([
        UI_COMMANDS,
        QUICKSLOT_COMMANDS,
        COMBAT,
        ITEM_SELECTION_COMMANDS,
        CHARACTER_OPTION_COMMANDS,
        MOVEMENT_COMMANDS,
        EMOTES,
        CHAT_COMMANDS,
        CAMERA_CONTROLS,
        SYSTEM_KEYS,
    ]);
    v
}

/// The layers a key reaches while an editable text element has focus: the element's
/// `EatKeyboardInput` at `p − 10` = 2990 ends the walk, so only `ToggleChatEntry` at
/// 3010 outranks it (§3.11.2b: *"so the chat entry can always be dismissed"*). The
/// element's own `EditControls` / `CopyAndPasteControls` are this client's text-entry
/// code in [`App::on_key`].
pub const ABOVE_TEXT_FOCUS: [u32; 1] = [input_map::TOGGLE_CHAT_ENTRY];

/// The platform half of `m_ofsKey`: which physical key is which DirectInput scan
/// code. `types/enums.md` §11.6 makes a keyboard binding's key "a DIK scan code";
/// winit's `KeyCode` names a physical key position the same way a scan code does,
/// and each row pairs one with the §11.6.3 row of the same key.
/// `DIK_SYSRQ` — Print Screen (`ui/actions.md` §6.1): an ordinary bindable key.
pub const DIK_SYSRQ: u16 = 0xB7;

pub fn dik_of(code: KeyCode) -> Option<u16> {
    use KeyCode as K;
    Some(match code {
        K::Escape => 0x01,
        K::Digit1 => 0x02,
        K::Digit2 => 0x03,
        K::Digit3 => 0x04,
        K::Digit4 => 0x05,
        K::Digit5 => 0x06,
        K::Digit6 => 0x07,
        K::Digit7 => 0x08,
        K::Digit8 => 0x09,
        K::Digit9 => 0x0A,
        K::Digit0 => 0x0B,
        K::Minus => 0x0C,
        K::Equal => 0x0D,
        K::Backspace => 0x0E,
        K::Tab => 0x0F,
        K::KeyQ => 0x10,
        K::KeyW => 0x11,
        K::KeyE => 0x12,
        K::KeyR => 0x13,
        K::KeyT => 0x14,
        K::KeyY => 0x15,
        K::KeyU => 0x16,
        K::KeyI => 0x17,
        K::KeyO => 0x18,
        K::KeyP => 0x19,
        K::BracketLeft => 0x1A,
        K::BracketRight => 0x1B,
        K::Enter => 0x1C,
        K::ControlLeft => 0x1D,
        K::KeyA => 0x1E,
        K::KeyS => 0x1F,
        K::KeyD => 0x20,
        K::KeyF => 0x21,
        K::KeyG => 0x22,
        K::KeyH => 0x23,
        K::KeyJ => 0x24,
        K::KeyK => 0x25,
        K::KeyL => 0x26,
        K::Semicolon => 0x27,
        K::Quote => 0x28,
        K::Backquote => 0x29,
        K::ShiftLeft => 0x2A,
        K::Backslash => 0x2B,
        K::KeyZ => 0x2C,
        K::KeyX => 0x2D,
        K::KeyC => 0x2E,
        K::KeyV => 0x2F,
        K::KeyB => 0x30,
        K::KeyN => 0x31,
        K::KeyM => 0x32,
        K::Comma => 0x33,
        K::Period => 0x34,
        K::Slash => 0x35,
        // `ui/actions.md` §6.2 step 2: `GenerateKeyboardEvent` replaces scan `0x36` (Right
        // Shift) with `0x2A` — retail cannot tell the two Shift keys apart (item KB2).
        K::ShiftRight => 0x2A,
        K::NumpadMultiply => 0x37,
        K::AltLeft => 0x38,
        K::Space => 0x39,
        K::CapsLock => 0x3A,
        K::F1 => 0x3B,
        K::F2 => 0x3C,
        K::F3 => 0x3D,
        K::F4 => 0x3E,
        K::F5 => 0x3F,
        K::F6 => 0x40,
        K::F7 => 0x41,
        K::F8 => 0x42,
        K::F9 => 0x43,
        K::F10 => 0x44,
        K::NumLock => 0x45,
        K::ScrollLock => 0x46,
        K::Numpad7 => 0x47,
        K::Numpad8 => 0x48,
        K::Numpad9 => 0x49,
        K::NumpadSubtract => 0x4A,
        K::Numpad4 => 0x4B,
        K::Numpad5 => 0x4C,
        K::Numpad6 => 0x4D,
        K::NumpadAdd => 0x4E,
        K::Numpad1 => 0x4F,
        K::Numpad2 => 0x50,
        K::Numpad3 => 0x51,
        K::Numpad0 => 0x52,
        K::NumpadDecimal => 0x53,
        K::IntlBackslash => 0x56,
        K::F11 => 0x57,
        K::F12 => 0x58,
        K::F13 => 0x64,
        K::F14 => 0x65,
        K::F15 => 0x66,
        K::IntlYen => 0x7D,
        K::NumpadEqual => 0x8D,
        K::NumpadEnter => 0x9C,
        K::ControlRight => 0x9D,
        K::NumpadComma => 0xB3,
        K::NumpadDivide => 0xB5,
        K::PrintScreen => 0xB7,
        K::AltRight => 0xB8,
        K::Pause => 0xC5,
        K::Home => 0xC7,
        K::ArrowUp => 0xC8,
        K::PageUp => 0xC9,
        K::ArrowLeft => 0xCB,
        K::ArrowRight => 0xCD,
        K::End => 0xCF,
        K::ArrowDown => 0xD0,
        K::PageDown => 0xD1,
        K::Insert => 0xD2,
        K::Delete => 0xD3,
        K::SuperLeft => 0xDB,
        K::SuperRight => 0xDC,
        K::ContextMenu => 0xDD,
        _ => return None,
    })
}

/// `ClientUISystem::OnAction`'s Escape ladder ends in this toggle
/// (`framework.md` §3.16.5): the in-game options panel, through the same
/// path as F11's `ToggleOptionsPanel`.
pub const ESCAPE_TOGGLE: &str = "ToggleGameplayOptionsPanel";

/// The two bound actions `gmGamePlayUI::HandleKeyPress` answers with the
/// end-of-session flags (`panels.md` §6.19, `framework.md` §3.16.6). They are
/// the same body one flag apart, and Gameplay Options' two Exit buttons are
/// their DAT-side twins — one routed through §6.19's confirmation, one not.
pub const LOGOUT_ACTION: u32 = 0x1000_0026;

pub const EXITGAME_ACTION: u32 = 0x1000_0027;

/// PlayerOption `0x0A` Run as Default Movement (`options_` `0x400`, `ui/panels.md` §6.10.2
/// row 36 / item 8).
pub const RUN_AS_DEFAULT: u32 = 0x0A;

// -------------------------------------------------------------------------------------
// Input state
// -------------------------------------------------------------------------------------

#[derive(Default, Clone, Copy, PartialEq)]
pub struct MoveKeys {
    pub fwd: bool,
    pub back: bool,
    pub turn_l: bool,
    pub turn_r: bool,
    pub side_l: bool,
    pub side_r: bool,
    pub walk: bool,
    /// The mouse's turn — `render/camera.md` §3.5 arm 3 (`Input.UseMouseTurning`): a
    /// `Rotate`'s first argument and the speed, or none (`StopDrift`). Not a key. The
    /// argument is NOT a direction: 0 (`false`) → TurnLeft, 1 → TurnRight (A·R382).
    pub mouse_turn: Option<(bool, f32)>,
    /// The mouse's `WalkForward` — §3.10.1: `HandleSelectLeft` while mouse-look is active,
    /// or `MovePlayer`'s entry into mouse-look with the left button down. Not a key.
    pub mouse_fwd: bool,
    /// `ACCmdInterp::auto_run` (`physics/movement.md` §3.9.1 (c)): set by `SetAutoRun`, read
    /// by `ApplyCurrentMovement` (d) — the forward slot is autorun's, not the forward
    /// list's, while it is on. It is the interpreter's flag, not a key: a key release, the
    /// turn / sidestep keys, a jump and losing keyboard focus leave it alone.
    pub auto_run: bool,
    /// `MovementStop` replaced the forward slot with Ready while a forward key stayed in its
    /// list (§3.9.1 (g)): the key "does not resume" — its later release sends a state whose
    /// forward slot is already Ready. Cleared by the next forward-list add
    /// ([`MoveKeys::new_forward_movement`]) and by a re-apply from the lists' heads. Also
    /// set when a posture replaced the slot while a forward key stayed held (§3.9.2 (h):
    /// the release finds a slot that is not its command's and restores nothing).
    pub stop: bool,
    /// `ACCmdInterp::transient_state` (`physics/movement.md` §3.9.2 (e)): what keeps a posture
    /// held. Writers — the ctor (0); `AddCommand`: a command that lands on a list with bit
    /// `0x40000000` (the forward, turn and sidestep keys) → 0, a listless substate other than
    /// Ready (a stance, a held state) → 1; `SetAutoRun` on a change → 0. Readers —
    /// `ApplyCurrentMovement` issues Ready for an empty forward list only while it is 0.
    pub transient_state: bool,
}

impl MoveKeys {
    /// `HandleKeyboardCommand`'s autorun arm → `ToggleAutoRun` = `SetAutoRun(auto_run == 0, 1)`
    /// (`physics/movement.md` §3.9.1 (b)/(c)): the flag flipped whatever the key's phase.
    /// Answers the new value; the caller prints the line, re-applies and sends.
    pub fn toggle_auto_run(&mut self) -> bool {
        self.auto_run = !self.auto_run;
        self.auto_run
    }

    /// `ACCmdInterp::HandleNewForwardMovement` (§3.9.1 (e) #2, §3.9.2 (e)): anything added
    /// to the forward list, Stop, or a posture key — `SetAutoRun(0, 1)`. The stopped forward
    /// slot is the new head's again. Answers whether autorun WAS on (the caller prints
    /// `AutoRun OFF` and re-applies only then).
    pub fn new_forward_movement(&mut self) -> bool {
        let was = self.auto_run;
        self.auto_run = false;
        self.stop = false;
        was
    }

    /// `MovementStop` (§3.9.1 (g)): `AddCommand(Ready)` → [`MoveKeys::new_forward_movement`],
    /// then `MovePlayer(Ready, 1, 1.0, 0, 0)` — the forward slot becomes Ready; a forward key
    /// held through the press stays in its list and does not resume. Answers whether autorun
    /// was on.
    pub fn stop_forward(&mut self) -> bool {
        let was = self.new_forward_movement();
        self.stop = true;
        was
    }

    /// Whether the interpreter holds a movement: a list with a head, or autorun.
    pub fn moving(&self) -> bool {
        self.auto_run
            || self.mouse_fwd
            || self.mouse_turn.is_some()
            || ((self.fwd || self.back) && !self.stop)
            || self.turn_l
            || self.turn_r
            || self.side_l
            || self.side_r
    }

    /// The keys written over `base`, the body's current raw state (`movement.md` §3.9:
    /// input reaches the raw state through `MovePlayer` → `DoMotion`, **per slot**):
    /// the hold key and the forward / sidestep / turn slots are the keys'; the style
    /// and the action list are kept — so a key edge never drops a combat stance (item
    /// CS1). The hold key is `CommandInterpreter::SetHoldRun`'s (`ui/panels.md` §6.10.2 item
    /// 8, item OP5): the walk key is `hold_run`, and the effective run is **`hold_run XOR`
    /// Run as Default Movement** (`run_as_default`, PlayerOption `0x0A`) — ON (the seed)
    /// forward runs and the walk key walks, OFF the reverse. `hold_none` is the typing /
    /// `SetHoldRun(0)` case.
    ///
    /// `reapply` — `ApplyCurrentMovement` (§3.9.2 (e)): the forward slot is the list's head,
    /// or Ready for an empty list only while `transient_state` is 0 (a posture holds). A key
    /// EDGE (`MovePlayer` per slot, §3.9) touches only its own slot: with no forward key
    /// deciding, the slot keeps what it holds — a posture stays through a turn or sidestep
    /// press ((h) "Not an end") — and a locomotion command whose key is gone stops to Ready
    /// (`RemoveMotion`).
    ///
    /// `edge_from` — item EPS1 (U186): a key EDGE's `MovePlayer` issues ONE command, to its own
    /// slot (`render/camera.md` §3.10.2 (b) step 5; §3.9: `MovePlayer` → `DoMotion` mutates the
    /// raw state). With `Some(previous keys)` only the slots whose keys changed since then are
    /// written from the keys — forward (`fwd` / `back` / `mouse_fwd` / `stop` / `auto_run`),
    /// sidestep (`side_l` / `side_r`), turn (`turn_l` / `turn_r` / `mouse_turn`) — and every
    /// other slot stands as `base` holds it: a slot a `NukeCommand`-0 release left standing
    /// stays until its own list's next `MovePlayer` or a re-apply. `None` — a re-apply (every
    /// slot from the lists' heads) or no previous application — writes every slot.
    pub fn apply_to(
        &self,
        base: &RawMotionState,
        hold_none: bool,
        run_as_default: bool,
        reapply: bool,
        edge_from: Option<&MoveKeys>,
    ) -> RawMotionState {
        let d = RawMotionState::default();
        let mut r = RawMotionState {
            current_holdkey: if hold_none || self.walk == run_as_default {
                HoldKey::None
            } else {
                HoldKey::Run
            },
            current_style: base.current_style,
            actions: base.actions.clone(),
            ..d
        };
        let held_forward = !self.stop && (self.fwd || self.mouse_fwd || self.back);
        let locomotion = matches!(
            base.forward_command,
            command::WALK_FORWARD | command::WALK_BACKWARDS
        );
        if !self.auto_run && !held_forward {
            let keep = if reapply {
                self.transient_state
            } else {
                !locomotion
            };
            if keep {
                r.forward_command = base.forward_command;
                r.forward_speed = base.forward_speed;
                r.forward_holdkey = base.forward_holdkey;
            }
        }
        // `ApplyCurrentMovement` with `auto_run` set (`physics/movement.md` §3.9.1 (d)):
        // `MovePlayer(WalkForward 0x45000005, start, autorun_speed, 1, 1)` in place of the
        // forward list's head — a held W or X does not decide the slot; the turn and sidestep
        // lists are applied as always. Arguments 4 and 5 clear the SetHoldKey bit and pass
        // `hold_key_to_apply = Run`: the slot carries **`forward_holdkey` Run** (wire bit
        // `0x008`) and runs whatever `current_holdkey` says — Run as Default off, or the walk
        // key held, does not walk it. `autorun_speed` is 1.0 from a key (a key never supplies
        // one). A Stop's Ready holds the slot while its forward key stays in the list ((g)).
        if self.auto_run {
            r.forward_command = command::WALK_FORWARD;
            r.forward_holdkey = HoldKey::Run;
            r.forward_speed = 1.0;
        } else if held_forward {
            match (self.fwd || self.mouse_fwd, self.back) {
                (true, false) => r.forward_command = command::WALK_FORWARD,
                (false, true) => r.forward_command = command::WALK_BACKWARDS,
                _ => {}
            }
        }
        match (self.side_l, self.side_r) {
            (true, false) => r.sidestep_command = command::SIDE_STEP_LEFT,
            (false, true) => r.sidestep_command = command::SIDE_STEP_RIGHT,
            _ => {}
        }
        match (self.turn_l, self.turn_r) {
            (true, false) => r.turn_command = command::TURN_LEFT,
            (false, true) => r.turn_command = command::TURN_RIGHT,
            _ => {}
        }
        // §3.5 arm 3: the mouse's turn at `min(2·step, 1.5)`. While it runs the turn keys
        // are sidesteps (§3.10.1's exchange), so the slot is the mouse's alone.
        // CORRECTED A·R382 (item MT2): TurnLeft `0x6500000E` when `Rotate`'s first
        // argument is 0, TurnRight `0x6500000D` when it is non-zero — so with Invert
        // Mouselook Axes off a third-person right drag (argument 0) turns the body LEFT
        // (§3.10.2's worked example, rows 6–10, A·R385).
        if let Some((arg, speed)) = self.mouse_turn {
            r.turn_command = if arg {
                command::TURN_RIGHT
            } else {
                command::TURN_LEFT
            };
            r.turn_speed = speed;
        }
        if let Some(prev) = edge_from {
            let forward = |k: &MoveKeys| (k.fwd, k.back, k.mouse_fwd, k.stop, k.auto_run);
            if forward(prev) == forward(self) {
                r.forward_command = base.forward_command;
                r.forward_speed = base.forward_speed;
                r.forward_holdkey = base.forward_holdkey;
            }
            if (prev.side_l, prev.side_r) == (self.side_l, self.side_r) {
                r.sidestep_command = base.sidestep_command;
                r.sidestep_speed = base.sidestep_speed;
                r.sidestep_holdkey = base.sidestep_holdkey;
            }
            if (prev.turn_l, prev.turn_r, prev.mouse_turn)
                == (self.turn_l, self.turn_r, self.mouse_turn)
            {
                r.turn_command = base.turn_command;
                r.turn_speed = base.turn_speed;
                r.turn_holdkey = base.turn_holdkey;
            }
        }
        r
    }
}

/// `BookkeepCommandAndModifyIfNecessary`'s outputs for `MovePlayer` on the keyboard path
/// (`render/camera.md` §3.10.2 (b) "The keyboard path's arguments 4 and 5", A·R382 `[C780]`
/// with the A·R481 precision, item MOVEARG1): whether `HandleKeyboardCommand` reaches
/// `MovePlayer` at all, and with what arguments 4 and 5.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Bookkeep {
    /// `MovePlayer(cmd, start, speed, 0, hold_run)`: a press passes `0, 0` by value; a
    /// release whose list still has a head is rewritten by `NukeCommand` to the head
    /// (`start` := 1) with `CommandList::HeadIsMouse()` — **always 0** (A·R481: nothing
    /// ever makes a mouse list head) — and the head's `hold_run`, 0 for every key-made entry
    /// (`AddCommand(cmd, speed, 0, 0)`); a release that leaves its list empty passes `0, 0`
    /// with `start` 0. So argument 4 is 0 on every keyboard `MovePlayer`, and argument 5 is
    /// unread under it (the SetHoldKey bit `0x800` stays set, `physics/movement.md` §3.9.1
    /// (d)).
    MovePlayer,
    /// `NukeCommand` returned 0 — a release with no list, a failed `RemoveCommand`
    /// (`removed` false), `transient_state` ≠ 0, or autorun on with the forward list: **no
    /// `MovePlayer` at all**, only `SendMovementEvent`.
    SendOnly { removed: bool },
}

impl App {
    /// `ACCWeenieObject::InqRunRate` for THE player (`physics/movement.md` §3.5,
    /// A·R153): `CACQualities::InqRunRate` over the live sheet, registry and
    /// properties (`crate::inq`), handed to the body as the weenie's answer. It
    /// is a pure function of those stores, so setting it before every place a
    /// frame can (re)apply movement — the key edge and the physics frame here,
    /// a server movement or position in `on_event` — is asking it at the call.
    /// The motion reads it only on a re-apply, so a buff mid-run waits for one.
    pub fn refresh_player_run_rate(&mut self) {
        // Item LF4 — no body before the player's create: the `CommandInterpreter` is not active
        // without a player (`physics/movement.md` §3.9.1 (b) 1: "no player → nothing").
        if self.driver.is_none() {
            return;
        }
        let default = ac_object::PropertyStore::default();
        let rate = crate::inq::Qualities {
            sheet: self.session.sheet(),
            tables: &self.tables,
            props: self.session.player_properties().unwrap_or(&default),
            reg: self.session.enchantments(),
        }
        .inq_run_rate();
        self.driver.as_mut().expect(BODY).sim.obj.weenie_run_rate = rate;
    }

    /// `SetAttribute2nd`'s `BoundsCheck` on the player's current vital
    /// `current_id` (`types/character.md` §3.3.2): clamped to
    /// `InqAttribute2nd(current_id − 1, raw = 0)`, the vitae-reduced maximum.
    pub fn bounds_check_player_vital(&mut self, current_id: u32) {
        self.bounds_check_vital_inner(current_id);
    }

    /// `gmVitalsUI::Update` (`types/character.md` §3.3.2's complete trigger set: a
    /// player `Attribute_2nd` 1..6 quality change, or `RecvNotice_PlayerDescReceived`)
    /// — written through into the vitals bar (item DD1 stage 2).
    pub fn vitals_update(&mut self) {
        let Some(entry) = self.ui.text_props().map(|tp| tp.entry) else {
            return;
        };
        let default = ac_object::PropertyStore::default();
        crate::panels::VitalsBindings {
            sheet: self.session.sheet(),
            tables: &self.tables,
            props: self.session.player_properties().unwrap_or(&default),
            registry: self.session.enchantments(),
        }
        .update(&mut self.ui.gameplay, entry);
    }

    fn bounds_check_vital_inner(&mut self, current_id: u32) {
        let default = ac_object::PropertyStore::default();
        let max = crate::inq::Qualities {
            sheet: self.session.sheet(),
            tables: &self.tables,
            props: self.session.player_properties().unwrap_or(&default),
            reg: self.session.enchantments(),
        }
        .inq_attribute_2nd(ac_character::vital_maximum_id(current_id), false);
        if let Some(max) = max {
            self.session.bounds_check_vital(current_id, max);
        }
    }

    /// **Item FT6 — the input half of the frame** (`physics/frame.md` §3.7.2 W3 / W8f: the
    /// window messages and `GetInput`, before `SmartBox::UseTime`): `GetInput`'s tail and the
    /// held keys' edges into the driver (every edge is a MoveToState — §3.9). The quantum is
    /// [`Self::drive`], at its row inside the world tick.
    pub fn drive_input(&mut self) -> Result<(), String> {
        self.refresh_player_run_rate();
        // The one running `MediaMachine` program this client has (§6.1.1); it
        // resumes on the per-frame UI tick, exactly as global message 3 does.
        self.tick_sel_field_flash();
        // `GetInput`'s tail, once per frame (`ui/framework.md` §3.11.8, item OP2b). **Item
        // LF4:** before the player's create the interpreter is not active (`movement.md`
        // §3.9.1 (b) 1), so no key reaches a body.
        self.get_input_pointer();
        if self.driver.is_none() {
            return Ok(());
        }
        self.apply_movement_keys()
    }

    /// The held keys into the driver: a key edge, or a re-apply caller's
    /// `ApplyCurrentMovement` (the interpreter's take-back, W9j); then the 0.5 s throttle's
    /// due send.
    pub(crate) fn apply_movement_keys(&mut self) -> Result<(), String> {
        if self.driver.is_none() {
            return Ok(());
        }
        // A key edge (or the typing edge) — never a server-side raw change, which is not
        // input: the keys' snapshot is what is compared.
        // `LoseKeyboardFocus` clears the lists' keyboard entries and the hold keys and
        // re-applies; it writes no `auto_run` — autorun keeps running while typing
        // (`physics/movement.md` §3.9.1 (e) "Not a cancel").
        let keys = if self.typing {
            // Item EXT9: a host's held keys survive typing (only the player's are dropped).
            MoveKeys {
                auto_run: self.keys.auto_run,
                fwd: self.keys.fwd && self.host_keys[0],
                turn_l: self.keys.turn_l && self.host_keys[1],
                turn_r: self.keys.turn_r && self.host_keys[2],
                ..MoveKeys::default()
            }
        } else {
            self.keys
        };
        let snap = (keys, self.typing);
        // A re-apply caller (`ApplyCurrentMovement`) applies from the lists' heads even
        // with no edge; a key edge applies per slot (`MoveKeys::apply_to`).
        let reapply = std::mem::take(&mut self.reapply_pending);
        // §6.11.7 item 1: while dead no held key reaches the body — `MovePlayer` drops it
        // and `TakeControlFromServer` does not take control back.
        let mut sent = false;
        if (self.last_keys != Some(snap) || reapply) && !self.player_is_dead() {
            // `render/camera.md` §3.5 arm 3 / §3.10's zero arm: the mouse's turn is
            // applied on every call, the server told at most once per 0.5 s
            // (`m_LastServerMessage`). An edge that changed ONLY the mouse's turn, inside
            // the throttle, moves the body and sends nothing (item OP2).
            let held = self.movement_send_held
                && self.last_keys.is_some_and(|(k, t)| {
                    t == snap.1
                        && MoveKeys {
                            mouse_turn: snap.0.mouse_turn,
                            ..k
                        } == snap.0
                });
            // Item MOVEARG1 — a deferred `ApplyCurrentMovement` (a re-apply, or
            // `LoseKeyboardFocus`'s on the typing edge) is `MovePlayer` per slot: autorun's
            // `(…, 1, 1)`, the heads' and Ready's `(…, 0, 0)`; step 4's take-control once here
            // (`render/camera.md` §3.10.2 (b)). A key edge ran its own in `movement_action`.
            let lose_focus = self.typing && self.last_keys.is_some_and(|(_, t)| !t);
            if reapply || lose_focus {
                self.move_player_take_control(keys.auto_run, "ApplyCurrentMovement (frame)");
            }
            // Item EPS1 (U186): a key edge writes only the slots whose keys changed since the
            // last application; a re-apply (`LoseKeyboardFocus`'s included) writes every slot.
            let edge_from = match self.last_keys {
                Some((k, _)) if !reapply && !lose_focus => Some(k),
                _ => None,
            };
            self.last_keys = Some(snap);
            // Item EXT9: while a host holds keys the run hold stays (typing drops only the
            // player's hold — the owner saw the bot drop to a walk when the chat opened).
            let host_holding = self.host_keys.iter().any(|k| *k);
            let raw = keys.apply_to(
                &self.driver.as_ref().expect(BODY).raw_state(),
                self.typing && !host_holding,
                self.run_as_default(),
                reapply,
                edge_from.as_ref(),
            );
            // Item OUTB1: a held edge builds no `0xF61C`, so it leaves the §3.9.3 (b) 5 clock.
            let driver = self.driver.as_mut().expect(BODY);
            match if held {
                driver.apply_key_edge(&raw).map(|()| Vec::new())
            } else {
                driver.set_raw_state(raw)
            } {
                Ok(outs) if held => drop(outs),
                Ok(outs) => {
                    sent = true;
                    for o in outs {
                        let st = self.session.send_action(&o.payload);
                        self.emit(&st)?;
                    }
                }
                Err(e) => println!("set_raw_state: {e}"),
            }
        }
        self.movement_send_held = false;
        // The throttle's due send with no edge to carry it — §3.10's zero arm sends the
        // movement event once per 0.5 s whether or not a turn was running (item OP2).
        if std::mem::take(&mut self.movement_send_due) && !sent && !self.player_is_dead() {
            let raw = self.driver.as_mut().expect(BODY).raw_state();
            let o = self
                .driver
                .as_mut()
                .expect(BODY)
                .send_movement_event(&raw, "MoveToState (mouse turning)");
            let st = self.session.send_action(&o.payload);
            self.emit(&st)?;
        }
        Ok(())
    }

    /// **Item FT6** — one player step for a caller outside the frame (a capture, a probe
    /// leg): the input half, the quantum, then `CommandInterpreter::UseTime` (W9j) — the
    /// frame's own order for these three.
    pub fn drive_step(&mut self) -> Result<(), String> {
        self.cell_cache_use_time();
        self.drive_input()?;
        self.drive()?;
        self.command_interpreter_tick()
    }

    /// Item BC2 — the CELL cache's `UseTime` (`world/objects.md` §3.8.0, the clock): in the
    /// pass before its `ChangePosition` (W7's cache tick, ahead of `SmartBox::UseTime`).
    pub fn cell_cache_use_time(&mut self) {
        let now = self.now();
        self.land.use_time(self.dats.cells(), now);
    }

    /// **W9j — `CommandInterpreter::UseTime`** (`physics/frame.md` §3.7.2: after the quantum
    /// and the W9i drain): the take-back (item AR1), and its `ApplyCurrentMovement` re-send at
    /// once.
    pub fn command_interpreter_tick(&mut self) -> Result<(), String> {
        self.command_interpreter_use_time();
        self.apply_movement_keys()
    }

    /// **The quantum** (`physics/frame.md` §3.7.2's `CPhysics::UseTime` row, between W9d and
    /// W9e; item FT6): run one physics frame and send its yield. **Item LF4 — before the
    /// player's create** (`ui/frontend.md` §3.6.5.3 item 5): `CPhysics::UseTime`'s sweep keeps
    /// running with no world (`physics/frame.md` §3.4, A·R149) — the process sweep, which the
    /// body's `Sim` continues at the create.
    pub fn drive(&mut self) -> Result<(), String> {
        if self.driver.is_none() {
            self.sweep_delta = self.process_sweep.begin(self.now());
            if self.sweep_delta.is_some() {
                self.sweeps += 1;
            }
            return Ok(());
        }
        // B.2 / DG2: the body runs on the surface AS IT STANDS — the residency kept around it
        // (`ensure_cell`: its own cell and the visible set; `collision.md` §3.12), the sim's
        // snapshot brought to the residency's before the step (`MoveDriver::adopt_landscape`).
        let here = self.driver.as_mut().expect(BODY).position().objcell.raw();
        let d = self.dats.parts_mut();
        self.land
            .ensure_cell_on(d.mesh_cache, d.cells, &mut self.scene.lscape, here)?;
        self.driver
            .as_mut()
            .expect(BODY)
            .adopt_landscape(self.land.handle());
        // The frame's latched clock (`physics/frame.md` §3.4) — the same
        // instant the camera, the doors and portal space read this frame.
        let now = self.now();
        // `collision.md` §3.13: the doors around the body, posed for THIS tick,
        // on the surface the step below collides against. Before the frame, so
        // a leaf that has just moved is where the sweep finds it.
        self.player_step = None;
        // Item PH1: the `physics` stage named — everything above is `phys-pre`;
        // `update_doors` bills `phys-doors`, `phys-register`, `phys-step` and
        // `phys-bodies`; what follows here is the `physics` mark's own tail.
        self.stages.mark("phys-pre");
        self.update_doors(now);
        // Item CO5f: the player's step ran INSIDE the object sweep at his
        // GUID-bucket slot (`update_motions_and_bodies`); this is its report.
        // The fallback is the pre-login frame with no sweep to sit in.
        let stepped = match self.player_step.take() {
            Some(r) => r,
            None => self.driver.as_mut().expect(BODY).frame(now),
        };
        // Item HB1: the housing barrier's refusals of this frame's steps → §3.16.7's
        // effect on the player, and the handler's log lines.
        self.play_restriction_effects(now);
        // Item TOUCH1: the step's collision reports (§3.7.1), one line each.
        self.log_collision_reports();
        // The sweep gate's answer, handed to the camera lerp
        // (`render/camera.md` §3.4.1: `UpdateCamera` runs inside the sweep).
        self.sweep_delta = self.driver.as_mut().expect(BODY).sweep_delta();
        // Item PO1: the sweeps run so far — the per-tick writers' clock.
        if self.sweep_delta.is_some() {
            self.sweeps += 1;
        }
        // Item SA1 / SW4 — `physics/animation.md` §3.18 item 2: after the object loop, on a
        // sweep the gate opened, the whole static-animating list — each entry's whole step
        // (its anim half and its effects record) in one walk, in the sweep's effects tick
        // (the walk in `App::tick_particles`).
        // Item C1: the frames the body's sequence left this sweep and the
        // motions that completed (`animation.md` §3.4.2 step 2, §3.15.1).
        let ev = self
            .driver
            .as_mut()
            .expect(BODY)
            .sim
            .obj
            .take_motion_events();
        if !ev.is_empty() {
            self.on_motion_events(ev);
        }
        match stepped {
            Ok(outs) => {
                for o in outs {
                    if o.what.starts_with("AutonomousPosition") {
                        self.position_reports += 1;
                    }
                    let st = self.session.send_action(&o.payload);
                    self.emit(&st)?;
                }
            }
            Err(e) => println!("physics: {e}"),
        }
        // The Indoor-frame-time row: the sweep's own steps, as the sim sees
        // them — one line per position change, so the pop size and the hold
        // before it are numbers and not a feel.
        let body = self.player_world().to_array();
        if let Some(run) = self.frame_timing.as_mut().filter(|r| r.started.is_some()) {
            if let Some(step) = run.sim_body.observe(Instant::now(), body) {
                println!(
                    "body sim: step {:.3} m after {:.1} ms held (t={:.2} s)",
                    step.dist_m,
                    step.held_ms,
                    step.at_ms / 1000.0
                );
            }
        }
        Ok(())
    }

    /// The meta mode right now — `m_metaKeyMode` (`framework.md` §3.11.1): the masks of
    /// every live meta key whose control is held — the keyboard's, and the mouse's
    /// `DIMOFS_BUTTON3/4` rows (item MK1: the buttons are tracked on their edges).
    pub fn meta_mode(&self) -> u32 {
        let kb = self
            .kb_device_index(crate::keynames::DEVICE_KEYBOARD)
            .unwrap_or(0);
        let mouse = self.kb_device_index(crate::keynames::DEVICE_MOUSE);
        self.ui.keymap.meta_mode(|s| {
            s.sub() == 0
                && if s.device() == kb {
                    self.held_keys.contains(&s.key())
                } else if Some(s.device()) == mouse {
                    s.key()
                        .checked_sub(ac_ui::keymap::panel::MOUSE_BUTTON0)
                        .is_some_and(|n| self.held_buttons.contains(&n))
                } else {
                    false
                }
        })
    }

    /// [`layers_in_world`] for this frame's alternate-mode latch and combat mode.
    pub fn in_world_layers(&self) -> Vec<u32> {
        let mode = self.session.combat().combat_mode() as u32;
        layers_in_world(self.cam_set.alternate_mode, mode)
    }

    /// One keyboard edge through the live map over `layers` (`framework.md`
    /// §3.11.2–§3.11.3): [`walk`] keeps the strictly-best binding across every layer.
    /// The ACTIONMAP toggle type decides the edges — 1 / 4 / 5 start on the press and
    /// stop on the release, and a release ends the action its press started even if it
    /// matches nothing itself; 2 alternates start / stop per press; anything else fires
    /// once, on the press. The camera layers hear both edges and `camera_action`
    /// decides from §3.8's own types. Returns whether a binding took the key.
    pub fn keymap_key(&mut self, dik: u16, down: bool, layers: &[u32]) -> bool {
        if !down {
            if let Some((map, action)) = self.key_started.remove(&dik) {
                self.deliver_action(map, action, false);
                return true;
            }
        }
        let control = ControlSpec::new(0, 0, dik);
        let edge = if down {
            activation::DOWN
        } else {
            activation::UP
        };
        let Some((map, action)) = walk(
            &self.ui.keymap,
            layers,
            control,
            self.meta_mode(),
            edge,
            true,
        ) else {
            return false;
        };
        if !down {
            // A release whose press started nothing: taken, and nothing fires.
            return true;
        }
        if self.fire_action_start(map, action) {
            self.key_started.insert(dik, (map, action));
        }
        true
    }

    /// `FireActionEvent`'s press half (`framework.md` §3.11.3) for a matched `(map,
    /// action)`: the ACTIONMAP toggle type decides — 1 / 4 / 5 (and every camera action)
    /// start now and stop on the release; 2 alternates; 3 is one-shot. Returns whether the
    /// action awaits its stop (the caller remembers it against the control).
    pub fn fire_action_start(&mut self, map: u32, action: u32) -> bool {
        use input_map::*;
        let camera = map == CAMERA_CONTROLS || map == CAMERA_ALTERNATE_CONTROLS;
        let toggle = self
            .ui
            .action_map
            .as_ref()
            .map_or(3, |am| am.toggle_type(map, action));
        match toggle {
            _ if camera => {
                self.deliver_action(map, action, true);
                true
            }
            1 | 4 | 5 => {
                self.deliver_action(map, action, true);
                true
            }
            2 => {
                let on = !self.key_toggled.remove(&action);
                if on {
                    self.key_toggled.insert(action);
                }
                self.deliver_action(map, action, on);
                false
            }
            _ => {
                self.deliver_action(map, action, true);
                false
            }
        }
    }

    /// The layers a MOUSE event walks (`framework.md` §3.11.2b), highest priority first:
    /// `ToggleChatEntry` 3010; `ScrollableControls` (0xA) at the focus element's 3000 when
    /// that element is a `UIElement_Scrollable` / `Scrollbar` (§3.11.6); the in-world
    /// layers; `MouseCommands` (3) at 0 (`UIElementManager::Init`); `SystemKeys` at −1.
    /// Map 1 `EatKeyboardInput` never ends a mouse event's walk. `TargetedUsage`
    /// (0x1000000B) is registered at **2000** exactly while a target mode is live —
    /// `SetTargetMode` registers / unregisters it and `UseTime`'s deferred leave
    /// unregisters it (§3.11.9, item MK2). It shares 2000 with `CameraAlternateControls`,
    /// which binds no mouse button, so their order is moot.
    pub fn mouse_layers(&self) -> Vec<u32> {
        use input_map::*;
        let mut v = self.in_world_layers();
        // [DERIVED — `ScrollableControls` is live while this client's UI focus element is a
        // Text / ListBox / Button / Scrollbar (the §3.11.6 registrants: a Scrollable takes
        // focus on its `MouseDown`); this client's focus model stands for retail's. Item MK1.]
        let scrollable_focus = self.ui.gameplay.focus().is_some_and(|f| {
            matches!(
                self.ui.gameplay.elements[f].widget,
                ac_ui::tree::Widget::Text
                    | ac_ui::tree::Widget::ListBox
                    | ac_ui::tree::Widget::Button
                    | ac_ui::tree::Widget::Scrollbar
            )
        });
        if scrollable_focus {
            v.insert(1, SCROLLABLE_CONTROLS);
        }
        if self.target_mode != place::TargetMode::None {
            let at = v
                .iter()
                .position(|&m| m != TOGGLE_CHAT_ENTRY && m != SCROLLABLE_CONTROLS)
                .unwrap_or(v.len());
            v.insert(at, TARGETED_USAGE);
        }
        let at = v.iter().position(|&m| m == SYSTEM_KEYS).unwrap_or(v.len());
        v.insert(at, MOUSE_COMMANDS);
        v
    }

    /// `CInputManager_WIN32::GenerateMouseButtonEvent` (`framework.md` §3.11.1, item MK1):
    /// button `n` → key offset `n + 0x0C` on the mouse device; only edges fire. The
    /// activation is §3.11.1's synthesis (`Down` / `Up` + the double-click, nearby and tap
    /// halves), the event is offered to an armed key capture first (`panels.md` §6.33.5),
    /// then walked through the LIVE key map (§3.11.2) — no button is hard-coded.
    pub fn mouse_button_edge(&mut self, n: u16, down: bool) {
        let Some(mouse) = self.kb_device_index(crate::keynames::DEVICE_MOUSE) else {
            return;
        };
        if down {
            self.held_buttons.insert(n);
        } else {
            self.held_buttons.remove(&n);
        }
        // `MouseDownEvent` reads the input manager's stored point, not a moved event.
        self.mouse.cursor = (self.cursor.0 as i32, self.cursor.1 as i32);
        let now = self.now_ms();
        let act = self.mouse.activation_edge(usize::from(n), down, now);
        let control = ControlSpec::new(mouse, 0, ac_ui::keymap::panel::MOUSE_BUTTON0 + n);
        if n == 0 {
            // `mouseleft_down` (`render/camera.md` §3.10.2 (a)).
            self.select_left_held = down;
        }
        self.mouse_control_edge(control, act, down);
    }

    /// `GenerateMouseWheelEvent` (§3.11.1): the Z axis (offset 8), sub-control 1 (positive)
    /// / 2 (negative), as a synthetic button **down + up pair**, each through the path above.
    /// [DERIVED — one pair per wheel message (winit's `MouseWheel` event), whatever its
    /// delta; the per-message count is not stated. Item MK1.]
    pub fn mouse_wheel_event(&mut self, positive: bool) {
        let Some(mouse) = self.kb_device_index(crate::keynames::DEVICE_MOUSE) else {
            return;
        };
        let (sub, slot) = if positive {
            (1, ac_ui::input::WHEEL_UP_SLOT)
        } else {
            (2, ac_ui::input::WHEEL_DOWN_SLOT)
        };
        self.mouse.cursor = (self.cursor.0 as i32, self.cursor.1 as i32);
        let control = ControlSpec::new(mouse, sub, ac_ui::keymap::panel::MOUSE_WHEEL);
        for down in [true, false] {
            let now = self.now_ms();
            let act = self.mouse.activation_edge(slot, down, now);
            self.mouse_control_edge(control, act, down);
        }
    }

    /// One mouse-device edge: the key capture first, then the live map. A `MouseCommands`
    /// winner is `UIElementManager::OnAction` — `MouseDownEvent` / `MouseUpEvent` with the
    /// matched action (§3.12.1); any other map's callback gets `FireActionEvent`'s start /
    /// stop, exactly as a key's (§3.11.3).
    fn mouse_control_edge(&mut self, control: ControlSpec, act: u32, down: bool) {
        use input_map::*;
        if self.kb_capturing() {
            self.kb_key_hit(control, act, crate::keynames::DEVICE_MOUSE);
            return;
        }
        if !down {
            if let Some((map, action)) = self.mouse_started.remove(&control.0) {
                if map == MOUSE_COMMANDS || map == TARGETED_USAGE {
                    self.ui_mouse_up(action);
                } else {
                    self.deliver_action(map, action, false);
                }
                return;
            }
        }
        let layers = self.mouse_layers();
        let Some((map, action)) = walk(
            &self.ui.keymap,
            &layers,
            control,
            self.meta_mode(),
            act,
            false,
        ) else {
            return;
        };
        // §3.11.9: `ClientUISystem::OnAction`'s one 0x07 / 0x08 arm — a PRESS in a live
        // target mode latches the leave; press or release, the event goes on unchanged to
        // `UIElementManager::OnAction`, whose answer is the map's (item MK2).
        if map == TARGETED_USAGE && down && self.target_mode != place::TargetMode::None {
            self.leave_target_mode = true;
        }
        if map == MOUSE_COMMANDS || map == TARGETED_USAGE {
            if down {
                self.mouse_started.insert(control.0, (map, action));
                self.ui_mouse_down(action);
            } else {
                // A release whose press started nothing: `MouseUpEvent` with its own match.
                self.ui_mouse_up(action);
            }
            return;
        }
        if down && self.fire_action_start(map, action) {
            self.mouse_started.insert(control.0, (map, action));
        }
    }

    /// `UIElementManager::OnAction`'s start half for a `MouseCommands` action (§3.12.1 /
    /// §3.12.2), and the arms this client hangs on the 3-D view and the dialog layer.
    pub(crate) fn ui_mouse_down(&mut self, action: u32) {
        let at = (self.cursor.0 as i32, self.cursor.1 as i32);
        let base = input::fold_action(action);
        // `widgets.md` §4.9 (item CT2): the talk-focus popup is a ROOT shown on top of
        // everything — showing it activates it and any later activation closes it — so
        // while it is open it is offered the mouse before the dialog layer.
        if self.talk_focus_popup_press(at, action) {
            self.talk_focus.presses.insert(action);
            return;
        }
        self.talk_focus.presses.remove(&action);
        // `framework.md` §3.12.2 step 4 across the roots (items POP1 / POP2, §3.14.1.1): the
        // root under the cursor `Activate`s — the topmost dialog's when the press is on its
        // box, or anywhere under a modal one; else the gameplay root (the 3-D view is its
        // smartbox, `over_world`). That deactivates the old root: an open popup's 0x2A closes
        // it unless the cursor is over its menu (`widgets.md` §4.9.2 items 0 / 2 / 3), a
        // dialog stays open (§3.14.1.1 item 5).
        let root = match self.dialog_root_at(at) {
            Some(ctx) => crate::play::talkfocus::ActiveRoot::Dialog(ctx),
            None => crate::play::talkfocus::ActiveRoot::Gameplay,
        };
        self.activate_root(root);
        // §4.2: an open dialog is a fresh ROOT over the whole HUD and is offered the
        // mouse first; the modal law decides whether a miss falls through. Every press
        // button: §3.12.2 step 5 delivers right and middle to the dialog's element too,
        // so none of them reaches the gameplay tree under a dialog (item POP3).
        if self.dialogs.any_open() && self.dialog_input(at, action, false) {
            // The dialog holds this press; its release is the dialog's (item MC1).
            self.dialog_presses.insert(action);
            return;
        }
        self.dialog_presses.remove(&action);
        let n = self.mouse_press_action(action);
        // `panels.md` §6.1.3 item 3: the vitals root's press toggle (item VT1).
        if base == input::SELECT_LEFT {
            self.vitals_press(input::Button::Left);
        }
        // Over nothing but the manager root = the world.
        let over_world = self.over_world();
        self.handle_notices(n);
        if !over_world {
            return;
        }
        if base == input::SELECT_LEFT {
            // `panels.md` §6.24.1: the 3D view's press has TWO arms on the RAW action — 7
            // selects, 10 `SelectDblLeft` arms `sr_Use` (item EX4). Action 7 reaches the
            // pick only when `HandleSelectLeft` does not consume it (item OP2).
            if action != input::SELECT_LEFT || !self.handle_select_left(true) {
                self.world_press(action);
            }
        } else if base == input::SELECT_RIGHT {
            // `panels.md` §6.24.1: action 8 arms no pick; with `Input.UseMouseTurning` on
            // it is `CameraManager::ToggleMouseLook(1)` (`camera.md` §3.10.1, item OP2).
            self.right_press = true;
            if self.cam_set.use_mouse_turning {
                self.camera_toggle_mouse_look(true);
            }
        }
    }

    /// `UIElementManager::OnAction`'s stop half — `MouseUpEvent` (§3.12.3) and the 3-D
    /// view's release arms.
    pub(crate) fn ui_mouse_up(&mut self, action: u32) {
        let at = (self.cursor.0 as i32, self.cursor.1 as i32);
        let base = input::fold_action(action);
        // §3.12.3: a release goes where its PRESS went. The dialog takes only the
        // releases of the presses it took; every other release runs `MouseUpEvent`
        // even over a modal dialog — a double-click's server-opened box must not
        // strand the capture its second press set (item MC1).
        // The talk-focus popup's presses are its releases too (item CT2).
        if self.talk_focus.presses.remove(&action) {
            return;
        }
        if self.dialog_presses.remove(&action) {
            if self.dialogs.any_open() {
                self.dialog_input(at, action, true);
            }
            return;
        }
        let n = self.mouse_release_action(action);
        self.handle_notices(n);
        if base == input::SELECT_LEFT {
            // §6.24.1: `MouseUp` action 7 releases the interpreter's held state (item OP2).
            self.handle_select_left(false);
        }
        // `camera.md` §3.10.1: with `Input.UseMouseTurning` on the `SelectRight` release is
        // `ToggleMouseLook(0)` INSTEAD of the examine arm; off — `panels.md` §6.24.5 step 1 —
        // it arms `sr_Examine` when mouse-look is not active.
        if base == input::SELECT_RIGHT && std::mem::take(&mut self.right_press) {
            if self.cam_set.use_mouse_turning {
                self.camera_toggle_mouse_look(false);
            } else if !self.cam_set.mouselook_active {
                self.right_click_world();
            }
        }
    }

    fn mouse_press_action(&mut self, action: u32) -> Vec<Notice> {
        // Item UT2: the hot click's clock (`Timer::cur_time`).
        self.mouse.clock = self.now();
        let ui = &mut self.ui;
        let surfaces = &ui.surfaces;
        let punch = |m: &UiManager, i: usize, lx: i32, ly: i32| punched(surfaces, m, i, lx, ly);
        self.mouse.press_action(
            &mut ui.gameplay,
            ui.gameplay_root,
            action,
            &ui.input,
            &punch,
        )
    }

    fn mouse_release_action(&mut self, action: u32) -> Vec<Notice> {
        let ui = &mut self.ui;
        let surfaces = &ui.surfaces;
        let punch = |m: &UiManager, i: usize, lx: i32, ly: i32| punched(surfaces, m, i, lx, ly);
        self.mouse.release_action(
            &mut ui.gameplay,
            ui.gameplay_root,
            action,
            &ui.input,
            &punch,
        )
    }

    /// A matched action to the callback its map's registration names (§3.11.2b): the
    /// camera maps to `CameraManager`, `MovementCommands` to the `CommandInterpreter`,
    /// the chat maps to the main chat window, `UICommands` to `ClientUISystem::OnAction`,
    /// `QuickslotCommands` to §6.22.6's `UseShortcut`, `Combat` to
    /// `ClientCombatSystem`, `ItemSelectionCommands` / `CharacterOptionCommands` to
    /// `CPlayerSystem::OnAction` (`game_action`'s item arm). An action a callback does
    /// not consume — every one this client has no handler for: the emotes, the
    /// combat-mode verbs, `SystemKeys` — goes to §3.11.4's fan-out, §3.16.2's
    /// `key_press_event`, which names it.
    pub(crate) fn deliver_action(&mut self, map: u32, action: u32, start: bool) {
        use input_map::*;
        match map {
            CAMERA_CONTROLS | CAMERA_ALTERNATE_CONTROLS => {
                self.camera_action(action, start);
            }
            MOVEMENT_COMMANDS => self.movement_action(action, start),
            // `ACCmdInterp::OnAction` for map `Emotes` (`physics/movement.md` §3.9.2 (a)): the
            // 87 emote rows through the same hash; a miss goes on to the input handlers.
            EMOTES if start => match crate::play::emotekeys::motion_for(action) {
                Some(motion) => self.set_motion_key(motion),
                None => self.key_press_event(action),
            },
            // `ClientCombatSystem::OnAction` → `HandleCombatAction` in melee / missile — its
            // height keys take the RELEASE too (`messages-outbound.md` §3.9.3.1, item CB2).
            MELEE_COMBAT | MISSILE_COMBAT if self.combat_action(action, start) => {}
            _ if !start => {}
            // `CPlayerSystem::OnAction`'s targeting arms (`panels.md` §6.11.6.1, item CB4).
            ITEM_SELECTION_COMMANDS
                if {
                    let name = self.action_name(action);
                    self.selection_action(&name)
                } => {}
            // `panels.md` §6.4.2 (item SB1): `ClientCombatSystem::HandleMagicAction`'s 21.
            MAGIC_COMBAT if self.spellbar_action(action) => {}
            TOGGLE_CHAT_ENTRY => self.toggle_chat_entry(),
            // `ChatInterface::OnAction` (`ui/chat.md` §1.1): the window's own five
            // openers, by action.
            CHAT_COMMANDS => self.chat_action(action),
            // `ui/panels.md` §6.22.10 (item QS2): `ClientUISystem::OnAction` leaves these
            // unconsumed → `KeyPressEvent` → global 1 → `gmToolbarUI::ListenToGlobalMessage`:
            // while the stack-size entry has focus only Escape answers (no quickslot key does
            // anything); else the 36 well arms and `CreateShortcut`.
            QUICKSLOT_COMMANDS => {
                let name = self.action_name(action);
                if self.split_focused() {
                    // Nothing: the entry holds the focus.
                } else if let Some((w, use_)) = quickslot_key(&name) {
                    self.use_shortcut_as(w, use_);
                } else if name == "CreateShortcut" {
                    self.create_shortcut_key();
                } else {
                    self.key_press_event(action);
                }
            }
            COMBAT if self.action_name(action) == "CombatToggleCombat" => self.toggle_combat_mode(),
            // `CPlayerSystem::OnAction`'s option arms (`panels.md` §6.10.3, item OK1): every
            // `PlayerOption_*` key with an arm flips its option through the one setter and is
            // consumed; one without (ShowCloak) goes on to the fan-out below.
            CHARACTER_OPTION_COMMANDS
                if {
                    let name = self.action_name(action);
                    self.option_key(&name)
                } => {}
            UI_COMMANDS => match self.action_name(action).as_str() {
                // §3.20.2 / §3.16.5: the screenshot and the Escape ladder are
                // `OnAction`'s own arms.
                "CaptureScreenshot" => self.take_screenshot(),
                "EscapeKey" => self.escape_key(),
                // `ui/panels.md` §6.9.8 (item QS2): `ClientUISystem::OnAction`'s own arm — flip
                // `m_bRadarVisible` (read by nothing) and send `UpdateRadarVisibility`, whose
                // subscribers do nothing; consumed. Nothing hides, prints or saves.
                "ToggleRadarPanel" => self.radar_visible_flag = !self.radar_visible_flag,
                _ => self.key_press_event(action),
            },
            _ => self.key_press_event(action),
        }
    }

    /// The `CommandInterpreter`'s movement verbs this client drives: held keys into
    /// [`MoveKeys`], the jump's two edges, Autorun and Stop (`physics/movement.md` §3.9.1,
    /// `ui/framework.md` §3.11.10). The four stance actions have no handler in this client
    /// and go to the fan-out on their press.
    pub(crate) fn movement_action(&mut self, action: u32, start: bool) {
        // Item LF4 — no body before the player's create: the `CommandInterpreter` is not active
        // without a player (`physics/movement.md` §3.9.1 (b) 1: "no player → nothing").
        if self.driver.is_none() {
            return;
        }
        let name = self.action_name(action);
        // §3.11.10 / §3.9.1 (a): `ACCmdInterp::OnAction` pushes the constant 1 for `0x30`
        // and `0x2B` — never the event's `m_fStart` — so the type-2 toggle's phase is not
        // read: every Q press toggles, every S press stops.
        match name.as_str() {
            "MovementRunLock" => {
                self.autorun_key();
                return;
            }
            "MovementStop" => {
                self.stop_key();
                return;
            }
            _ => {}
        }
        // `CommandInterpreter::MovePlayer` asks `PlayerIsDead` first (`panels.md` §6.11.7
        // item 1): dead, the key is dropped and the dead arm runs. The jump is not a
        // `MovePlayer` command and is not gated here.
        let locomotion = matches!(
            name.as_str(),
            "MovementForward"
                | "MovementBackup"
                | "MovementTurnLeft"
                | "MovementTurnRight"
                | "MovementStrafeLeft"
                | "MovementStrafeRight"
                | "MovementWalkMode"
        );
        // `HandleKeyboardCommand` (`panels.md` §6.11.6.10 (b), item AR1; `render/camera.md`
        // §3.10.2 (b) [C780]): the six keyboard movement commands — not the walk-mode key
        // (`SetHoldRun`) and not the jump (`CommenceJump`) — make the handler's OWN
        // `TakeControlFromServer` call before `Bookkeep` on every PRESS, and on a release
        // only while self-controlled; a release while server-controlled goes straight to
        // `NukeCommand` and returns — no take-control, no `MovePlayer`, no send.
        let keyboard_command = locomotion && name != "MovementWalkMode";
        let mut nuke_release = false;
        if keyboard_command {
            if start || !self.driver.as_mut().expect(BODY).controlled_by_server() {
                self.take_control_from_server("a movement key");
            } else {
                nuke_release = true;
            }
        }
        if locomotion && self.player_is_dead() {
            self.move_player_dead();
            return;
        }
        // Item MOVEARG1 — `BookkeepCommandAndModifyIfNecessary`'s outputs, `MovePlayer`'s
        // arguments 4 and 5 (§3.10.2 (b), A·R382 [C780]): read off the lists BEFORE this
        // edge changes them.
        let bookkeep = if keyboard_command && !nuke_release {
            Some(self.bookkeep_command(name.as_str(), start))
        } else {
            None
        };
        // §3.9.1 (e) #2: a press that adds to the forward list (`AddCommand`) reaches
        // `HandleNewForwardMovement` — `AbortAutomaticAttack` (done by the take-back above),
        // then `SetAutoRun(0, 1)`: the line and a re-apply, only if autorun was on; then the
        // key's own command. A release only removes from the list: no cancel.
        if start && matches!(name.as_str(), "MovementForward" | "MovementBackup") {
            self.handle_new_forward_movement();
        }
        // §3.9.2 (e): `AddCommand` of a command that lands on a list with bit `0x40000000`
        // — the forward, turn and sidestep keys — writes `transient_state` = 0.
        if start && keyboard_command {
            self.keys.transient_state = false;
        }
        // `MovePlayer` step 4 (§3.10.2 (b)): the body's one `TakeControlFromServer` — option
        // on, and (argument 4 ≠ 0 or mouse-look active). The keyboard path's argument 4 is
        // 0 on a press AND on a release's re-issued head (`HeadIsMouse()` is always 0,
        // A·R481), so it fires only while mouse-look is active.
        let move_player = bookkeep == Some(Bookkeep::MovePlayer);
        if move_player {
            self.move_player_take_control(false, "MovePlayer: a movement key");
        }
        // `render/camera.md` §3.10.1, `MovePlayer`'s exchange (item OP2): while mouse-look is
        // active with mouse turning on, any command but a turn stops both turns — step 5,
        // so only when a `MovePlayer` runs.
        if move_player
            && self.mouse_turning_exchange()
            && matches!(
                name.as_str(),
                "MovementForward" | "MovementBackup" | "MovementStrafeLeft" | "MovementStrafeRight"
            )
        {
            self.keys.mouse_turn = None;
        }
        if bookkeep == Some(Bookkeep::SendOnly { removed: false }) {
            // A failed `RemoveCommand`: the key was not in its list (cleared by
            // `LoseKeyboardFocus` / `StopCompletely`), so nothing leaves it and no slot moves;
            // `SendMovementEvent` alone, below.
            self.send_movement_event_only("NukeCommand 0: the key was not in its list");
            return;
        }
        match name.as_str() {
            "MovementForward" => self.keys.fwd = start,
            "MovementBackup" => self.keys.back = start,
            "MovementTurnLeft" => self.move_player_turn(true, start),
            "MovementTurnRight" => self.move_player_turn(false, start),
            "MovementStrafeLeft" => self.keys.side_l = start,
            "MovementStrafeRight" => self.keys.side_r = start,
            "MovementWalkMode" => self.keys.walk = start,
            "MovementJump" => self.jump_edge(start),
            // §3.9.2 (a) 3: the default arm — the emote / posture hash (Ready, Crouch,
            // Sitting, Sleeping live in this map); one event per press (type 3).
            _ if start => match crate::play::emotekeys::motion_for(action) {
                Some(motion) => self.set_motion_key(motion),
                None => self.key_press_event(action),
            },
            _ => {}
        }
        if nuke_release {
            // The released key leaves its list; the frame must not send it.
            self.last_keys = Some((self.keys, self.typing));
        } else if let Some(Bookkeep::SendOnly { .. }) = bookkeep {
            // `NukeCommand` returned 0 after the entry left its list (`transient_state` ≠ 0,
            // or autorun on with the forward list): no `MovePlayer`, so the slot stands as
            // it is; `SendMovementEvent` alone.
            self.send_movement_event_only("NukeCommand 0: the slot stands");
        }
    }

    /// `BookkeepCommandAndModifyIfNecessary` (vslot `+0x18`) for one of the six keyboard
    /// movement commands (`render/camera.md` §3.10.2 (b), A·R382 `[C780]`, item MOVEARG1),
    /// read against the lists as they stand BEFORE this edge:
    ///
    /// - a press: `AddCommand(cmd, speed, 0, 0)` — the two words are passed by value and
    ///   never written → `MovePlayer(…, 0, 0)`;
    /// - a release: `NukeCommand`. The command's list exists (every one of the six has one),
    ///   `RemoveCommand` must find the entry (the key's own list membership — the forward /
    ///   sidestep booleans, the turn keys' own held state), `transient_state` must be 0 and
    ///   autorun must not own the forward list; then a list that still has a head rewrites
    ///   the call to the head (`start` := 1) — its `HeadIsMouse()` is always 0 (A·R481) and a
    ///   key-made head's `hold_run` is 0 — and a list left empty passes `0, 0`: the released
    ///   command stops. Either way the slot is rebuilt from the remaining key (the frame's
    ///   edge). Otherwise `NukeCommand` returns 0: no `MovePlayer` at all, only
    ///   `SendMovementEvent`.
    ///
    /// The lists here are the booleans: ours keeps one entry per key, so the head after a
    /// release is the other key of the same list.
    fn bookkeep_command(&self, name: &str, start: bool) -> Bookkeep {
        if start {
            return Bookkeep::MovePlayer;
        }
        let k = self.keys;
        let (in_list, forward_list) = match name {
            "MovementForward" => (k.fwd, true),
            "MovementBackup" => (k.back, true),
            "MovementTurnLeft" => (self.turn_key_l, false),
            "MovementTurnRight" => (self.turn_key_r, false),
            "MovementStrafeLeft" => (k.side_l, false),
            "MovementStrafeRight" => (k.side_r, false),
            _ => (false, false),
        };
        if !in_list {
            return Bookkeep::SendOnly { removed: false };
        }
        if k.transient_state || (k.auto_run && forward_list) {
            return Bookkeep::SendOnly { removed: true };
        }
        Bookkeep::MovePlayer
    }

    /// `CommandInterpreter::MovePlayer` step 4 (`render/camera.md` §3.10.2 (b), A·R315
    /// `[T1]` `[T2]`): the body's one `TakeControlFromServer` — **option on, and (argument 4
    /// ≠ 0 or mouse-look active)** → called, before any stop and before the command; with
    /// `Input.UseMouseTurning` off, `MovePlayer` never calls it. Every `MovePlayer` site goes
    /// through here (item MOVEARG1); `apply_hold_key` is the call's argument 4.
    pub fn move_player_take_control(&mut self, apply_hold_key: bool, why: &str) {
        if self.cam_set.use_mouse_turning && (apply_hold_key || self.cam_set.mouselook_active) {
            self.take_control_from_server(why);
        }
    }

    /// `HandleKeyboardCommand`'s tail with no `MovePlayer` (`NukeCommand` returned 0,
    /// `render/camera.md` §3.10.2 (b)): `SendMovementEvent` alone — the raw state as it
    /// stands, one `0xF61C`, and the frame's edge consumed so no slot is rebuilt from the
    /// changed lists.
    fn send_movement_event_only(&mut self, why: &str) {
        // Item EXT31: retail's `MovePlayer` applies a key edge at once, so the raw state this
        // sends already carries every earlier edge. Ours applies edges once per frame
        // (`apply_movement_keys`); an edge still pending here (a host's Forward release, then
        // its other releases in the same frame) is applied first. Before, the stale raw state
        // went out and the pending edge was marked applied: the body ran on after the stop
        // (owner, 2026-12-08: RynthNav ran past Holtburg Redoubt and into a building).
        if self.last_keys != Some((self.keys, self.typing)) {
            if let Err(e) = self.apply_movement_keys() {
                self.log(&format!("{why}: the pending key edge failed to apply: {e}"));
            }
        }
        self.last_keys = Some((self.keys, self.typing));
        let raw = self.driver.as_mut().expect(BODY).raw_state();
        let o = self
            .driver
            .as_mut()
            .expect(BODY)
            .send_movement_event(&raw, "MoveToState (no MovePlayer)");
        let st = self.session.send_action(&o.payload);
        let _ = self.emit(&st);
        self.log(&format!(
            "{why}: no MovePlayer — one MoveToState (forward {:#010x}, turn {:#010x}, sidestep {:#010x})",
            raw.forward_command, raw.turn_command, raw.sidestep_command
        ));
    }

    /// `HandleKeyboardCommand`'s autorun arm (`physics/movement.md` §3.9.1 (b)): the command
    /// is `AutoRun 0x090000C7` → `ToggleAutoRun` (c), then `SendMovementEvent` — one `0xF61C`
    /// — and return. No `controlled_by_server` test, no command list, no hold-key handling;
    /// `SetAutoRun`'s ON path is what takes control back (c) 3.
    fn autorun_key(&mut self) {
        // Item LF4 — no body before the player's create: the `CommandInterpreter` is not active
        // without a player (`physics/movement.md` §3.9.1 (b) 1: "no player → nothing").
        if self.driver.is_none() {
            return;
        }
        let on = !self.keys.auto_run;
        self.auto_run_and_send(on);
    }

    /// Item EXT33: a host's `SetAutoRun(on)` — the key arm's body for that value: `SetAutoRun`,
    /// then one `MoveToState` (§3.9.1 (b)/(c)). Nothing when there is no player or no change.
    pub(crate) fn host_set_auto_run(&mut self, on: bool) {
        if self.driver.is_none() || self.keys.auto_run == on {
            return;
        }
        self.auto_run_and_send(on);
    }

    fn auto_run_and_send(&mut self, on: bool) {
        self.set_auto_run(on, true);
        let raw = self.driver.as_mut().expect(BODY).raw_state();
        let o = self
            .driver
            .as_mut()
            .expect(BODY)
            .send_movement_event(&raw, "MoveToState (AutoRun)");
        let st = self.session.send_action(&o.payload);
        let _ = self.emit(&st);
        self.last_keys = Some((self.keys, self.typing));
        self.log(&format!(
            "MovementRunLock: AutoRun {} — one MoveToState (forward {:#010x}, forward_holdkey {:?})",
            if self.keys.auto_run { "ON" } else { "OFF" },
            raw.forward_command,
            raw.forward_holdkey
        ));
    }

    /// `MovementStop` (`physics/movement.md` §3.9.1 (g)): `SetMotion(Ready, 1)` through
    /// `HandleKeyboardCommand`'s ordinary path — `TakeControlFromServer`; `AddCommand(Ready)`
    /// → `HandleNewForwardMovement` (autorun off with its line and a re-apply); `MovePlayer
    /// (Ready, 1, 1.0, 0, 0)` → the forward slot Ready, the turn and sidestep slots untouched;
    /// `SendMovementEvent` — one `0xF61C`. Nothing on the release (type 3).
    fn stop_key(&mut self) {
        // Item LF4 — no body before the player's create: the `CommandInterpreter` is not active
        // without a player (`physics/movement.md` §3.9.1 (b) 1: "no player → nothing").
        if self.driver.is_none() {
            return;
        }
        self.take_control_from_server("MovementStop");
        // `MovePlayer` asks `PlayerIsDead` first (§6.11.7 item 1): the dead arm.
        if self.player_is_dead() {
            self.move_player_dead();
            return;
        }
        // `MovePlayer(Ready, 1, 1.0, 0, 0)`: argument 4 = 0, so step 4's take-control only
        // while mouse-look is active (`render/camera.md` §3.10.2 (b), item MOVEARG1).
        self.move_player_take_control(false, "MovePlayer: Stop");
        if self.keys.stop_forward() {
            self.add_text_to_scroll(AUTORUN_OFF, USE_LINE_TYPE, 0);
        }
        // `MovePlayer(Ready, 1, 1.0, 0, 0)`: the forward slot is Ready whatever it held — a
        // run, a posture — with the SetHoldKey bit set (`forward_holdkey` Invalid).
        // Item EPS1 (U186): the turn and sidestep slots stand unless a key edge the frame has
        // not applied yet is theirs.
        let edge_from = self.last_keys.map(|(k, _)| k);
        let mut raw = self.keys.apply_to(
            &self.driver.as_ref().expect(BODY).raw_state(),
            self.typing,
            self.run_as_default(),
            false,
            edge_from.as_ref(),
        );
        raw.forward_command = command::READY;
        raw.forward_speed = 1.0;
        raw.forward_holdkey = HoldKey::Invalid;
        match self.driver.as_mut().expect(BODY).set_raw_state(raw.clone()) {
            Ok(outs) => {
                for o in outs {
                    let st = self.session.send_action(&o.payload);
                    let _ = self.emit(&st);
                }
            }
            Err(e) => self.log(&format!("MovementStop: {e}")),
        }
        self.last_keys = Some((self.keys, self.typing));
        self.log(&format!(
            "MovementStop: the forward slot Ready — one MoveToState (forward {:#010x})",
            raw.forward_command
        ));
    }

    /// ONE "issue command `motion` as a key press" entry (`physics/movement.md` §3.9.2 (c)/(d),
    /// (j) 2): `SetMotion(motion, 1)` from a key, and chat `Pose`'s identical struct, both →
    /// `HandleKeyboardCommand(command, start = 1)`, speed 1.0:
    ///
    /// 3. `TakeControlFromServer` (an auto-repeat aborted; a server MoveTo reclaimed);
    /// 4. `AddCommand` by kind (e): a one-shot action — nothing; a held state or Crouch /
    ///    Sitting / Sleeping — `HandleNewForwardMovement` (autorun off with its line and a
    ///    re-apply) then `transient_state` = 1; Ready — the same, `transient_state` left;
    /// 6. `MovePlayer(cmd, 1, 1.0, 0, 0)` (f): dead → §3.9.1 (e) #8's arm; an ACTION first
    ///    `CommandInterpreter::StopCompletely` (one `0xF61C`); `DoMotion` — a refusal's code
    ///    becomes its `0x1A` line ([`crate::play::emotekeys::refusal_line`]), the rest silent;
    /// 7. `SendMovementEvent` — one `0xF61C` whatever `MovePlayer` answered.
    ///
    /// A posture that replaces a HELD forward key's slot leaves the key in its list (its
    /// release then stops nothing, (h): the crouch is kept, the run not restored).
    pub fn set_motion_key(&mut self, motion: u32) {
        // Item LF4 — no body before the player's create: the `CommandInterpreter` is not active
        // without a player (`physics/movement.md` §3.9.1 (b) 1: "no player → nothing").
        if self.driver.is_none() {
            return;
        }
        use ac_physics::command::class;
        let action = motion & class::ACTION != 0;
        self.take_control_from_server("SetMotion");
        if !action {
            if self.keys.new_forward_movement() {
                self.add_text_to_scroll(AUTORUN_OFF, USE_LINE_TYPE, 0);
                self.apply_current_movement();
            }
            if motion != command::READY {
                self.keys.transient_state = true;
            }
        }
        if self.player_is_dead() {
            self.move_player_dead();
            return;
        }
        // `MovePlayer(cmd, 1, 1.0, 0, 0)` (f): argument 4 = 0 — step 4's take-control only
        // while mouse-look is active (`render/camera.md` §3.10.2 (b), item MOVEARG1).
        self.move_player_take_control(false, "MovePlayer: SetMotion");
        if action {
            self.command_interpreter_stop_completely("an action");
        }
        let outs = match self.driver.as_mut().expect(BODY).do_motion(motion) {
            Ok(outs) => {
                if !action && motion != command::READY && (self.keys.fwd || self.keys.back) {
                    self.keys.stop = true;
                }
                self.log(&format!(
                    "SetMotion {motion:#010x}: {} — one MoveToState",
                    if action {
                        "an action queued"
                    } else {
                        "the forward slot"
                    }
                ));
                outs
            }
            Err(ac_physics::object::PhysicsError::MotionRefused { code }) => {
                if let Some(line) = crate::play::emotekeys::refusal_line(code) {
                    self.add_text_to_scroll(line, USE_LINE_TYPE, 0);
                }
                self.log(&format!(
                    "SetMotion {motion:#010x}: refused {code:#04x} — one MoveToState, unchanged"
                ));
                let raw = self.driver.as_mut().expect(BODY).raw_state();
                vec![self
                    .driver
                    .as_mut()
                    .expect(BODY)
                    .send_movement_event(&raw, "MoveToState (SetMotion refused)")]
            }
            Err(e) => {
                self.log(&format!("SetMotion {motion:#010x}: {e}"));
                let raw = self.driver.as_mut().expect(BODY).raw_state();
                vec![self
                    .driver
                    .as_mut()
                    .expect(BODY)
                    .send_movement_event(&raw, "MoveToState (SetMotion)")]
            }
        };
        for o in outs {
            let st = self.session.send_action(&o.payload);
            let _ = self.emit(&st);
        }
        self.last_keys = Some((self.keys, self.typing));
    }

    /// `ACCmdInterp::SetAutoRun(on, reapply)` (`physics/movement.md` §3.9.1 (c)): the same
    /// truth value → nothing at all; else the flag, and turning ON `TakeControlFromServer`
    /// (an auto-repeat attack aborted, a server MoveTo reclaimed) then `AutoRun ON`, turning
    /// OFF `AutoRun OFF` — each a literal at chat type `0x1A`, no period; `reapply` →
    /// `ApplyCurrentMovement`. Nothing is sent here: every caller's own send follows.
    pub fn set_auto_run(&mut self, on: bool, reapply: bool) {
        if self.keys.auto_run == on {
            return;
        }
        self.keys.auto_run = on;
        // `transient_state` = 0 on a change (§3.9.1 (c) 2, §3.9.2 (e)): a posture does not
        // survive the re-apply.
        self.keys.transient_state = false;
        if on {
            self.take_control_from_server("SetAutoRun(1)");
            self.add_text_to_scroll(AUTORUN_ON, USE_LINE_TYPE, 0);
        } else {
            self.add_text_to_scroll(AUTORUN_OFF, USE_LINE_TYPE, 0);
        }
        if reapply {
            self.apply_current_movement();
        }
    }

    /// `ACCmdInterp::HandleNewForwardMovement` (§3.9.1 (e) #2) from an App-side caller: the
    /// interpreter's flag through [`MoveKeys::new_forward_movement`], the line and the
    /// re-apply when autorun was on. (`AbortAutomaticAttack` is the caller's take-back.)
    fn handle_new_forward_movement(&mut self) {
        if self.keys.new_forward_movement() {
            self.add_text_to_scroll(AUTORUN_OFF, USE_LINE_TYPE, 0);
            self.apply_current_movement();
        }
    }

    /// `CommandInterpreter::ApplyCurrentMovement` (vslot `+0x1C`, §3.9.1 (c) 5 / (d)): the
    /// raw state rebuilt from the lists' heads — autorun's forward slot when the flag is on
    /// — and applied to the body; nothing sent (the caller's `SendMovementEvent` reports it).
    /// Autorun's `MovePlayer(…, 1, 1)` has argument 4 set, so `MovePlayer`'s own take-control
    /// runs with the option on; the heads' and Ready's `(…, 0, 0)` only while mouse-look is
    /// active (`render/camera.md` §3.10.2 (b), item MOVEARG1). The player dead →
    /// `MovePlayer`'s first test (§3.9.1 (e) #8).
    pub(crate) fn apply_current_movement(&mut self) {
        // Item LF4 — no body before the player's create: the `CommandInterpreter` is not active
        // without a player (`physics/movement.md` §3.9.1 (b) 1: "no player → nothing").
        if self.driver.is_none() {
            return;
        }
        if self.player_is_dead() {
            self.move_player_dead();
            return;
        }
        // `MovePlayer` per slot — step 4 once: autorun's arm passes argument 4 = 1, the
        // list heads and Ready pass 0 (`render/camera.md` §3.10.2 (b)).
        self.move_player_take_control(self.keys.auto_run, "ApplyCurrentMovement");
        // The lists' heads decide again: a Stop's or a posture's hold on the slot ends.
        self.keys.stop = false;
        let raw = self.keys.apply_to(
            &self.driver.as_ref().expect(BODY).raw_state(),
            self.typing,
            self.run_as_default(),
            true,
            None,
        );
        if let Err(e) = self.driver.as_mut().expect(BODY).apply_raw_state(raw) {
            self.log(&format!("ApplyCurrentMovement: {e}"));
        }
        // What the keys mean is applied: the frame has no edge left to send.
        self.last_keys = Some((self.keys, self.typing));
    }

    /// `CommandInterpreter::StopCompletely` (vslot `+0xBC`, `physics/movement.md` §3.9.1 (e)
    /// tail, §3.9.2 (f) 3): all three command lists cleared (mouse entries included),
    /// `SetAutoRun(0, 0)` — the line, no re-apply — `CMotionInterp::StopCompletely` (forward
    /// Ready at 1.0, sidestep 0, turn 0; the action list untouched and, (f), `forward_holdkey`
    /// LEFT — that state carries forward Ready with bit `0x008`), then one `0xF61C`.
    pub fn command_interpreter_stop_completely(&mut self, why: &str) {
        // Item LF4 — no body before the player's create: the `CommandInterpreter` is not active
        // without a player (`physics/movement.md` §3.9.1 (b) 1: "no player → nothing").
        if self.driver.is_none() {
            return;
        }
        // `transient_state`'s writers are the ctor, `AddCommand` and `SetAutoRun` only
        // (§3.9.2 (e)): the stop leaves it.
        self.keys = MoveKeys {
            auto_run: self.keys.auto_run,
            transient_state: self.keys.transient_state,
            ..MoveKeys::default()
        };
        // The turn keys' own entries go with the lists (item MOVEARG1: a later release finds
        // no entry — `RemoveCommand` fails, `render/camera.md` §3.10.2 (b)).
        self.turn_key_l = false;
        self.turn_key_r = false;
        self.set_auto_run(false, false);
        let base = self.driver.as_mut().expect(BODY).raw_state();
        let raw = RawMotionState {
            current_holdkey: base.current_holdkey,
            current_style: base.current_style,
            forward_holdkey: base.forward_holdkey,
            actions: base.actions.clone(),
            ..RawMotionState::default()
        };
        if let Err(e) = self
            .driver
            .as_mut()
            .expect(BODY)
            .apply_raw_state(raw.clone())
        {
            self.log(&format!("StopCompletely ({why}): {e}"));
        }
        let o = self
            .driver
            .as_mut()
            .expect(BODY)
            .send_movement_event(&raw, "MoveToState (StopCompletely)");
        let st = self.session.send_action(&o.payload);
        let _ = self.emit(&st);
        self.last_keys = Some((self.keys, self.typing));
        self.log(&format!(
            "StopCompletely ({why}): the lists cleared, one MoveToState (forward_holdkey {:?})",
            raw.forward_holdkey
        ));
    }

    /// `CommandInterpreter::MaybeStopCompletely` (vslot `+0xC0`, §3.9.1 (e) #5): `StopCompletely`
    /// unless server-controlled — a spell cast that goes out, an attack request.
    pub fn maybe_stop_completely(&mut self, why: &str) {
        // Item LF4 — no body before the player's create: the `CommandInterpreter` is not active
        // without a player (`physics/movement.md` §3.9.1 (b) 1: "no player → nothing").
        if self.driver.is_none() {
            return;
        }
        if self.driver.as_mut().expect(BODY).controlled_by_server() {
            return;
        }
        self.command_interpreter_stop_completely(why);
    }

    /// `ACCmdInterp::PlayerTeleported` (vslot `+0x74`, `physics/movement.md` §3.9.1 (e) #6):
    /// `SetAutoRun(0, 1)` then `SendMovementEvent` — one `0xF61C` on every teleport (portal,
    /// recall, `@teleloc`), carrying the re-applied state.
    pub fn player_teleported(&mut self) {
        // Item LF4 — no body before the player's create: the `CommandInterpreter` is not active
        // without a player (`physics/movement.md` §3.9.1 (b) 1: "no player → nothing").
        if self.driver.is_none() {
            return;
        }
        self.set_auto_run(false, true);
        let raw = self.driver.as_mut().expect(BODY).raw_state();
        let o = self
            .driver
            .as_mut()
            .expect(BODY)
            .send_movement_event(&raw, "MoveToState (PlayerTeleported)");
        let st = self.session.send_action(&o.payload);
        let _ = self.emit(&st);
        self.last_keys = Some((self.keys, self.typing));
    }

    /// `ACCmdInterp::UITogglesRun` (`ui/panels.md` §6.10.2 item 8): PlayerOption `0x0A` Run as
    /// Default Movement off the module; the seed (ON) before the module arrives.
    pub fn run_as_default(&self) -> bool {
        self.session
            .player_description()
            .and_then(|d| crate::panels::player_option_value(&d.module, RUN_AS_DEFAULT))
            .unwrap_or(true)
    }

    /// `ACCmdInterp::RecvNotice_PlayerOptionChanged(0x0A)` (§6.10.2 item 8, item OP5): the
    /// interpreter autonomous, `set_hold_run(option, 1)` on the player — the option ALONE,
    /// not XORed with a held walk key — and **no** MoveToState (the next movement event
    /// carries it). `UpdateToggleRun` is dead in retail and not built.
    pub fn run_as_default_changed(&mut self) {
        // Item LF4 — no body before the player's create: the `CommandInterpreter` is not active
        // without a player (`physics/movement.md` §3.9.1 (b) 1: "no player → nothing").
        if self.driver.is_none() {
            return;
        }
        let run = self.run_as_default();
        match self.driver.as_mut().expect(BODY).set_hold_run(run) {
            Ok(()) => self.log(&format!(
                "Run as Default Movement -> {}: set_hold_run({}) on the player, nothing sent",
                u8::from(run),
                u8::from(run)
            )),
            Err(e) => self.log(&format!("set_hold_run: {e}")),
        }
    }

    /// `render/camera.md` §3.10.1: `MovePlayer`'s exchange runs while mouse-look is active
    /// and `Input.UseMouseTurning` is on.
    pub fn mouse_turning_exchange(&self) -> bool {
        self.cam_set.use_mouse_turning && self.cam_set.mouselook_active
    }

    /// A turn key through `MovePlayer` (§3.10.1): in the exchange a `TurnRight` / `TurnLeft`
    /// press becomes the matching sidestep and its release stops it; otherwise it turns.
    /// The key's own held state is kept for the exchange's entry and exit.
    fn move_player_turn(&mut self, left: bool, start: bool) {
        if left {
            self.turn_key_l = start;
        } else {
            self.turn_key_r = start;
        }
        match (self.mouse_turning_exchange(), left) {
            (true, true) => self.keys.side_l = start,
            (true, false) => self.keys.side_r = start,
            (false, true) => self.keys.turn_l = start,
            (false, false) => self.keys.turn_r = start,
        }
    }

    /// `CameraSet::ToggleMouseLook`'s mouse-turning half (`render/camera.md` §3.10 /
    /// §3.10.1): with `Input.UseMouseTurning` on, `MovePlayer(0x0C0000C1, on, 1.0, 1, 1)`;
    /// on leaving, the stop, `ApplyCurrentMovement`, then `SendMovementEvent` (the next key
    /// edge applies and sends the state). Off, nothing.
    ///
    /// Entering: a held `TurnRight` stops and `SideStepRight` starts (`SideStepLeft` if that
    /// is the held sidestep); a held `TurnLeft` stops and `SideStepLeft` starts; with no
    /// turn key held and the left button down, `WalkForward` starts. Leaving: a turn key
    /// still held stops its sidestep and resumes its turn.
    pub fn mouse_look_toggled(&mut self, on: bool) {
        if !self.cam_set.use_mouse_turning {
            return;
        }
        // `MovePlayer(0x0C0000C1, …, 1, 1)`: argument 4 = 1, so `TakeControlFromServer`
        // runs before any stop or the command (`render/camera.md` §3.10.2 (b)).
        self.move_player_take_control(true, "MovePlayer: mouse-look");
        if on {
            if self.keys.turn_r {
                self.keys.turn_r = false;
                if !self.keys.side_l {
                    self.keys.side_r = true;
                }
            } else if self.keys.turn_l {
                self.keys.turn_l = false;
                self.keys.side_l = true;
            } else if self.select_left_held {
                self.keys.mouse_fwd = true;
            }
        } else {
            // `ApplyCurrentMovement` (§3.10.2 (a)) rebuilds movement from the HELD keys: with
            // no forward key and no autorun (`transient_state` 0 — this client has none) it
            // issues `Ready`, so the left button's walk — never a held key — stops; the
            // empty turn / sidestep lists stop the mouse's turn and the exchange's
            // sidesteps; held keys are re-applied — a Stop's stopped forward key with them.
            self.keys.mouse_fwd = false;
            self.keys.mouse_turn = None;
            self.keys.stop = false;
            self.reapply_pending = true;
            if self.turn_key_r {
                self.keys.side_r = false;
                self.keys.turn_r = true;
            }
            if self.turn_key_l {
                self.keys.side_l = false;
                self.keys.turn_l = true;
            }
        }
        self.movement_send_held = false;
        self.log(&format!(
            "MovePlayer(MouseLook 0x0C0000C1, {}): mouse turning — keys {:?}",
            u8::from(on),
            (
                self.keys.turn_l,
                self.keys.turn_r,
                self.keys.side_l,
                self.keys.side_r,
                self.keys.mouse_fwd
            )
        ));
    }

    /// `CommandInterpreter::HandleSelectLeft` (vslot `+0xD8`, `render/camera.md` §3.10.1):
    /// while mouse-look is active with mouse turning on, a `SelectLeft` press / release is
    /// `MovePlayer(WalkForward 0x45000005, start, 1.0, 1, 1)` + `SendMovementEvent`, and it is
    /// consumed. Otherwise it is not, and the 3-D view's own arm runs.
    pub fn handle_select_left(&mut self, start: bool) -> bool {
        if !self.mouse_turning_exchange() {
            return false;
        }
        if self.player_is_dead() {
            // `MovePlayer` asks `PlayerIsDead` first (`panels.md` §6.11.7 item 1).
            self.move_player_dead();
            return true;
        }
        // `MovePlayer(…, 1, 1)`: argument 4 = 1 — `TakeControlFromServer` before the command
        // (§3.10.2 (b)).
        self.move_player_take_control(true, "MovePlayer: the left button's walk");
        self.keys.mouse_fwd = start;
        // `MovePlayer(WalkForward, 1, …)` writes the forward slot itself: a Stop's Ready is
        // replaced (no list add, so no autorun cancel — §3.9.1 (e) names none).
        if start {
            self.keys.stop = false;
        }
        self.movement_send_held = false;
        true
    }

    /// `ACCmdInterp::TakeControlFromServer` (vtable `+0x68`, `panels.md` §6.11.6.10 (b),
    /// item AR1): `AbortAutomaticAttack` FIRST, unconditionally (`0x01B7` when any attack
    /// flag is set) — so on the wire the `0x01B7` precedes the key's `MoveToState` — then
    /// the base ([`crate::movement::MoveDriver::take_control_from_server`]).
    pub fn take_control_from_server(&mut self, why: &str) {
        // Item LF4 — no body before the player's create: the `CommandInterpreter` is not active
        // without a player (`physics/movement.md` §3.9.1 (b) 1: "no player → nothing").
        if self.driver.is_none() {
            return;
        }
        self.abort_automatic_attack(why);
        let dead = self.player_is_dead();
        match self.driver.as_mut().expect(BODY).take_control_from_server(dead) {
            Ok(true) => self.log(&format!(
                "TakeControlFromServer ({why}): the server's MoveTo cancelled locally (0x36), StopCompletely"
            )),
            Ok(false) => {}
            Err(e) => self.log(&format!("TakeControlFromServer: {e}")),
        }
    }

    /// `CommandInterpreter::LoseControlToServer` (vslot `+0x64`, `physics/movement.md` §3.9.1 (e)
    /// #7): `controlled_by_server = 1` (the driver's), `SetAutoRun(0, 0)` — the line, no
    /// re-apply, nothing sent — then `FinishJump` (§3.9's A·R323 CONTRADICTION: the tail `+0x50`
    /// is `ACCmdInterp::FinishJump`; its powerbar block is pending-guarded, so a cancel path's
    /// shape, [`App::cancel_jump_charge`]). Callers: the `0xF74C` / `0xF619` answer 1 and the
    /// player's first create's `NewPlayer` with a non-autonomous word (item PCRE2, §3.10
    /// ¶"Which path a carrier takes"); never the in-place re-create.
    pub fn lose_control_to_server(&mut self, why: &str) {
        let Some(d) = self.driver.as_mut() else {
            return;
        };
        d.lose_control_to_server();
        self.set_auto_run(false, false);
        self.cancel_jump_charge(&format!("FinishJump ({why}: LoseControlToServer)"));
    }

    /// `CommandInterpreter::UseTime` (`physics/movement.md` §3.8.1 item 2, one of
    /// `TakeControlFromServer`'s five callers): while server-controlled, once the server's
    /// motion has ended (no motions pending, no MoveTo running) and a movement key is
    /// held, take control.
    pub fn command_interpreter_use_time(&mut self) {
        // Item LF4 — no body before the player's create: the `CommandInterpreter` is not active
        // without a player (`physics/movement.md` §3.9.1 (b) 1: "no player → nothing").
        if self.driver.is_none() {
            return;
        }
        if !self.driver.as_mut().expect(BODY).controlled_by_server() || self.typing {
            return;
        }
        let k = self.keys;
        let held = k.fwd || k.back || k.turn_l || k.turn_r || k.side_l || k.side_r;
        if held
            && !self.driver.as_mut().expect(BODY).sim.obj.motions_pending()
            && self.driver.as_mut().expect(BODY).sim.moveto.is_idle()
        {
            self.take_control_from_server("input pending after the server's motion");
            // The held keys are the command lists' heads: `ApplyCurrentMovement`.
            self.keys.stop = false;
            self.reapply_pending = true;
            self.last_keys = None;
        }
    }

    /// `CommandInterpreter::PlayerIsDead` (slot `+0x78`, `panels.md` §6.11.7 item 1): the
    /// player's interpreted forward command is `Dead 0x40000011`. No timer — true exactly
    /// while the server's Dead motion is the body's, until the next own motion replaces it.
    pub fn player_is_dead(&self) -> bool {
        // Item LF4: no body → not dead (the interpreter is not active without a player).
        self.driver
            .as_ref()
            .is_some_and(|d| d.interpreted_forward() == command::DEAD)
    }

    /// `MovePlayer`'s dead arm (§6.11.7 item 1): the key is dropped, then
    /// `LoseKeyboardFocus` — the command lists' keyboard entries cleared (every held
    /// movement key here), `SetHoldRun(0)`, `hold_sidestep = 0`, the charged jump
    /// dropped (`movement.md` §3.7.3), and, autonomous and not server-controlled,
    /// `ApplyCurrentMovement` + `SendMovementEvent` (one `0xF61C` carrying the cleared
    /// state) — then `SetAutoRun(0, 0)` (`physics/movement.md` §3.9.1 (e) #8: the line, no
    /// re-apply — `LoseKeyboardFocus` wrote no `auto_run`, so its re-apply still ran autorun's
    /// forward slot; Q while dead prints `AutoRun ON` then `AutoRun OFF`).
    fn move_player_dead(&mut self) {
        // Item LF4 — no body before the player's create: the `CommandInterpreter` is not active
        // without a player (`physics/movement.md` §3.9.1 (b) 1: "no player → nothing").
        if self.driver.is_none() {
            return;
        }
        self.keys = MoveKeys {
            auto_run: self.keys.auto_run,
            ..MoveKeys::default()
        };
        // The lists' keyboard entries include the turn keys' own (item MOVEARG1).
        self.turn_key_l = false;
        self.turn_key_r = false;
        self.cancel_jump_charge("jump charge dropped: the player is dead (LoseKeyboardFocus)");
        // `SetHoldRun(0)`: the cleared state carries no hold key; the stance is kept.
        // `LoseKeyboardFocus` re-applies (`ApplyCurrentMovement`).
        let cleared = self.keys.apply_to(
            &self.driver.as_ref().expect(BODY).raw_state(),
            true,
            false,
            true,
            None,
        );
        let sent = !self.driver.as_mut().expect(BODY).controlled_by_server();
        if sent {
            let o = self
                .driver
                .as_mut()
                .expect(BODY)
                .send_movement_event(&cleared, "MoveToState (LoseKeyboardFocus)");
            let st = self.session.send_action(&o.payload);
            let _ = self.emit(&st);
        }
        self.set_auto_run(false, false);
        // What the (empty) keys mean from here: the lock's end applies nothing new.
        self.last_keys = Some((self.keys, self.typing));
        self.log(&format!(
            "movement key dropped: the player is dead (PlayerIsDead){}",
            if sent {
                " — the cleared state sent"
            } else {
                " — server-controlled, nothing sent"
            }
        ));
    }

    /// `InqJumpVelocity`'s two inputs for the local player, asked at the
    /// release like the run rate is asked at a re-apply. **Item PB3** — a failed inquiry
    /// (no stamina record, no SkillBase) is NOT skill 0 (`movement.md` §3.7.2, A·R375 #266):
    /// it answers no skill, and `get_jump_v_z` gives 0.0.
    /// Item EXT33: a charged jump released with a chosen motion — RynthCore's
    /// LaunchJumpWithMotion (UtilityBelt's Jumper): the forward / sidestep commands and speeds
    /// written straight into the body's interpreted state (no MoveToState), the player's own
    /// release ([`Self::do_jump`], whose velocity reads that state), then the channels it wrote
    /// cleared (forward back to Ready, sidestep to 0). Speeds are RynthCore's: forward `max/4`
    /// (shift 1.0), backward `-0.65 · max/4` (shift -1.0), sidestep `1.248 · max/4` (halved on
    /// shift, at most 3.0). `false` with no body or no charge pending.
    pub(crate) fn host_jump_with_motion(
        &mut self,
        shift: bool,
        forward: bool,
        backward: bool,
        left: bool,
        right: bool,
    ) -> bool {
        use ac_physics::command::command::{READY, RUN_FORWARD, SIDE_STEP_RIGHT, WALK_FORWARD};
        if !self.session.combat().jump_pending() {
            return false;
        }
        let Some(d) = self.driver.as_mut() else {
            return false;
        };
        // [DERIVED — host seam: EXT33, RynthCore's LaunchJumpWithMotion writes the motion
        // interpreter's fields directly; no retail player path sets a jump's motion so.]
        let num = ac_physics::rates::max_speed(d.sim.obj.inq_run_rate()) / 4.0;
        let st = &mut d.sim.obj.interpreted;
        if forward {
            st.forward_command = RUN_FORWARD;
            st.forward_speed = if shift { 1.0 } else { num };
        } else if backward {
            st.forward_command = WALK_FORWARD;
            st.forward_speed = if shift { -1.0 } else { -0.65 * num };
        } else {
            st.forward_command = READY;
        }
        if left || right {
            let mut s = num * 1.248;
            if shift {
                s *= 0.5;
            }
            let s = s.min(3.0);
            st.sidestep_command = SIDE_STEP_RIGHT;
            st.sidestep_speed = if right { s } else { -s };
        } else {
            st.sidestep_command = 0;
        }
        st.turn_command = 0;
        self.do_jump();
        if let Some(d) = self.driver.as_mut() {
            let st = &mut d.sim.obj.interpreted;
            if left || right {
                st.sidestep_command = 0;
            }
            if forward || backward {
                st.forward_command = READY;
            }
        }
        true
    }

    fn jump_inputs(&mut self) -> (f32, Option<f32>) {
        let default = ac_object::PropertyStore::default();
        let q = crate::inq::Qualities {
            sheet: self.session.sheet(),
            tables: &self.tables,
            props: self.session.player_properties().unwrap_or(&default),
            reg: self.session.enchantments(),
        };
        match q.inq_jump_inputs() {
            Some((load, skill)) => (load, Some(skill)),
            None => {
                println!("jump: InqJumpVelocity failed -- get_jump_v_z 0.0 (movement.md §3.7.2)");
                (q.inq_load(), None)
            }
        }
    }

    /// The input action `MovementJump 0x31`'s two edges (`movement.md` §3.7.3,
    /// `ACCmdInterp::OnAction`): the start edge is `CommenceJump`, the end edge
    /// `DoJump(autonomous = true)` — the autonomous flag is a literal there.
    fn jump_edge(&mut self, down: bool) {
        if down {
            self.commence_jump();
        } else {
            self.do_jump();
        }
    }

    /// `ClientCombatSystem::CommenceJump` (§3.7.3) through
    /// [`crate::jumpbar::commence_jump`]: the charge gate (0x49 / 0x48 spoken),
    /// the auto-repeat attack's `CancelAttack`, the bar's three notices, the
    /// stamp `buildStartTime = Timer::cur_time` (this frame's one clock read),
    /// and the charge posture's `MoveToState` last. A repeat key-down during a
    /// charge is swallowed.
    fn commence_jump(&mut self) {
        // Item LF4 — no body before the player's create: the `CommandInterpreter` is not active
        // without a player (`physics/movement.md` §3.9.1 (b) 1: "no player → nothing").
        if self.driver.is_none() {
            return;
        }
        let load = self.jump_load();
        let now = self.now();
        match crate::jumpbar::commence_jump(
            self.session.combat_mut(),
            self.driver.as_mut().expect(BODY),
            load,
            now,
        ) {
            Ok(c) => {
                if c.swallowed {
                    return;
                }
                if let Some(a) = c.cancel {
                    let st = self.session.send_combat_action(&a);
                    let _ = self.emit(&st);
                }
                self.recv_power_bar(c.notices);
                for o in c.outs {
                    let st = self.session.send_action(&o.payload);
                    let _ = self.emit(&st);
                }
            }
            Err(e) => {
                if let Some(line) = crate::jumpbar::refusal_line(&e) {
                    self.log(&line);
                }
            }
        }
    }

    /// `ClientCombatSystem::DoJump(true)` (§3.7.3) through
    /// [`crate::jumpbar::do_jump`]: `extent = max(GetPowerBarLevel, 0.001)`
    /// read ONCE and before `FinishJump`; `GetJumpHeight(load, jumpSkill,
    /// extent, 1.0)` over the CHARACTER's burden and Jump skill (item JH1);
    /// the `JumpPack` on success, the refusal spoken otherwise. A release with
    /// no charge pending (after an Escape or a focus loss) does nothing — §3.7.3
    /// states no `jump_pending` test on this arm either way; the pre-JH2
    /// guard stands and is a named UNKNOWN in the JH2 map.
    fn do_jump(&mut self) {
        // Item LF4 — no body before the player's create: the `CommandInterpreter` is not active
        // without a player (`physics/movement.md` §3.9.1 (b) 1: "no player → nothing").
        if self.driver.is_none() {
            return;
        }
        if !self.session.combat().jump_pending() {
            return;
        }
        let (load, skill) = self.jump_inputs();
        let now = self.now();
        let r = crate::jumpbar::do_jump(
            self.session.combat_mut(),
            self.driver.as_mut().expect(BODY),
            now,
            skill,
            load,
        );
        self.recv_power_bar(r.notices);
        match r.jump {
            Ok(outs) => {
                for o in outs {
                    // The release's answer, named in the run log (item JM1).
                    self.log(&format!(
                        "jump: sent {} {:#06x} (extent {:.3})",
                        o.what,
                        o.payload.opcode(),
                        r.extent
                    ));
                    let st = self.session.send_action(&o.payload);
                    let _ = self.emit(&st);
                }
            }
            Err(e) => {
                if let Some(line) = crate::jumpbar::refusal_line(&e) {
                    self.log(&line);
                }
            }
        }
    }

    /// `FinishJump` on a cancel path (`LoseKeyboardFocus`, the Escape ladder —
    /// §3.7.3): the charge is spent, the bar hides, no `Jump` is sent. Does
    /// nothing when no jump is pending; returns whether one was.
    pub fn cancel_jump_charge(&mut self, why: &str) -> bool {
        // Item LF4 — no body before the player's create: the `CommandInterpreter` is not active
        // without a player (`physics/movement.md` §3.9.1 (b) 1: "no player → nothing").
        if self.driver.is_none() {
            return false;
        }
        if !self.session.combat().jump_pending() {
            return false;
        }
        let notices = crate::jumpbar::finish_jump(
            self.session.combat_mut(),
            self.driver.as_mut().expect(BODY),
        );
        self.recv_power_bar(notices);
        self.log(why);
        true
    }

    /// `ClientCombatSystem::UseTime`'s `PBM_JUMP` arm (§3.7.3): the level once per
    /// tick while a build is in progress — `SetPowerbarLevel(PBM_JUMP, level)`,
    /// *"the only thing that moves the bar"* — each write marks the meter (item DD1).
    pub fn tick_jump_bar(&mut self) {
        // Item LF4 — no body before the player's create: the `CommandInterpreter` is not active
        // without a player (`physics/movement.md` §3.9.1 (b) 1: "no player → nothing").
        if self.driver.is_none() {
            return;
        }
        let now = self.now();
        if let Some(n) = crate::jumpbar::use_time(
            self.session.combat_mut(),
            self.driver.as_ref().expect(BODY),
            now,
        ) {
            self.recv_power_bar([n]);
        }
    }

    /// `gmPowerbarUI`'s handlers over the gameplay tree (`panels.md` §6.11.1),
    /// in send order; a redraw on the next frame.
    pub(crate) fn recv_power_bar(
        &mut self,
        notices: impl IntoIterator<Item = ac_combat::PowerBarNotice>,
    ) {
        // Item EXT33: a host hiding the power bar — gmPowerbarUI hears nothing. [DERIVED — host seam:
        // EXT33, RynthCore's SetPowerbarSuppressed no-ops the bar's three notices.]
        if self.host_powerbar_suppressed {
            return;
        }
        let combat_mode = self.session.combat().combat_mode();
        let notices: Vec<ac_combat::PowerBarNotice> = notices.into_iter().collect();
        // §6.11.3.1: `RecvNotice_BeginPowerbar`'s advanced-melee arm —
        // `SetVisible(skill 50 advancement ≥ 2)` on `m_RecklessnessField` `0x100005EE`
        // (item RC5); melee is the arm that picks `0x10000043` (not missile, §6.11.1).
        let melee_begin = combat_mode != ac_combat::CombatMode::Missile
            && notices.iter().any(|n| {
                *n == ac_combat::PowerBarNotice::Begin(ac_combat::PowerBarMode::AdvancedCombat)
            });
        let reckless = melee_begin && self.recklessness_trained();
        let Some(pb) = self.ui.power_bar.as_mut() else {
            return;
        };
        pb.recv_all(&mut self.ui.gameplay, combat_mode, notices);
        if melee_begin {
            if let Some(f) = self
                .ui
                .gameplay
                .find_in_subtree(pb.root, crate::jumpbar::RECKLESSNESS_FIELD)
            {
                self.ui.gameplay.set_visible(f, reckless);
            }
        }
        // `gmFloatyPowerBarUI::SetVisible` is a persisting one (`panels.md` §5.3.3 / §6.11.1,
        // A·R403, item WV1): a Begin / Finish rewrites window 13's stored Visibility.
        let root = pb.root;
        self.record_placement(root);
    }

    /// `InqLoad` for the charge gate's `CanJump` (§3.7.1 (5)).
    fn jump_load(&self) -> f32 {
        let default = ac_object::PropertyStore::default();
        crate::inq::Qualities {
            sheet: self.session.sheet(),
            tables: &self.tables,
            props: self.session.player_properties().unwrap_or(&default),
            reg: self.session.enchantments(),
        }
        .inq_load()
    }

    /// The camera action a physical key would fire right now, from the two camera
    /// layers of the live map — map 6 first while alternate mode is held.
    pub fn camera_key(&self, code: KeyCode) -> Option<u32> {
        use input_map::*;
        let control = ControlSpec::new(0, 0, dik_of(code)?);
        let meta = self.meta_mode();
        if self.cam_set.alternate_mode {
            if let Some(a) = self.ui.keymap.find_best_match(
                CAMERA_ALTERNATE_CONTROLS,
                control,
                meta,
                activation::DOWN,
            ) {
                return Some(a);
            }
        }
        self.ui
            .keymap
            .find_best_match(CAMERA_CONTROLS, control, meta, activation::DOWN)
    }

    /// `camera.md` §3.8's twelve ids against this install's InputActions table. The
    /// dispatch switches on §3.8's ids; if this install's enum mapper disagreed,
    /// every camera key would silently do nothing. A mismatch is reported, not
    /// repaired.
    pub fn check_camera_ids(&mut self) {
        for (id, name) in cameraset::CAMERA_ACTIONS {
            match self.ui.actions.id_for(name) {
                Some(a) if a == id => {}
                other => println!(
                    "camera.md §3.8: {name} is {id:#04x} in the spec but {other:?} in this \
                     install's InputActions table — the key will not reach OnAction"
                ),
            }
        }
    }

    /// A 0x19 click landed on an element. `OnAction` bubbles to the parent
    /// (§3.10): walk up from the hit until something answers — a Button's
    /// `click_action` (§4.4, only while still over), a window's X (close is
    /// hide, §5.3.4), else the content region's own clicks (tab headers,
    /// the Slots checkbox).
    /// `UIElement_ItemList::ListenToElementMessage`'s **0x1C, raw action 7**, in a live
    /// target mode (`panels.md` §6.26.3.1, §6.23.3; `framework.md` §3.11.9 item 6): the
    /// cell completes the mode on the PRESS, before any `UseTime` — on its `itemID`, or a
    /// spell cell's `spellID` (`ExecuteTargetModeForSpell`). The press's `TargetedUsage`
    /// arm already latched the leave (item MK2).
    pub fn item_list_target_press(&mut self, element: usize) -> bool {
        if self.target_mode == place::TargetMode::None {
            return false;
        }
        let at = (self.cursor.0 as i32, self.cursor.1 as i32);
        let done = match self.item_cell_at(element, at) {
            Some((_, _, Some(object))) => {
                self.execute_target_mode_for_item(object);
                true
            }
            _ => self.spellbook_cell_target_press(element, at),
        };
        if done {
            self.target_press_element = Some(element);
        }
        done
    }

    /// `panels.md` §6.20.7 (a) (A·R322, item GS2): the ItemList cell's **0x1C press** —
    /// `SelectLeft` (not in a target mode: [`App::item_list_target_press`] answered that
    /// press and selects nothing) and `SelectRight` both `SetSelectedObject(item, 0)` for a
    /// cell whose item id ≠ 0; `SelectRight` then `ExamineObject(item)`. The selection moves
    /// on the button going DOWN, so a press that becomes a drag has already selected its
    /// item. A hotbar well is an ItemList of one selectable cell (§6.22.10 step 4; §6.23.3's
    /// hotbar-click row, A·R341: `gmToolbarUI` has no 0x1C arm) and takes this arm like any
    /// other (item WELLSEL1). The Slots view's 24 cells ARE ItemLists (§6.20.4's slot table)
    /// and take it too (item EQ1); only the 3-D figure (`0x100001D6`, §6.28.4,
    /// `App::paperdoll_press`) answers its own press.
    pub fn item_list_select_press(&mut self, element: usize, action: u32) -> bool {
        let at = (self.cursor.0 as i32, self.cursor.1 as i32);
        let Some((_, _, Some(object))) = self.item_cell_at(element, at) else {
            return false;
        };
        if action == ac_ui::input::SELECT_RIGHT {
            // Element message 8: `SetSelectedObject(itemID, 0)` FIRST, then `ExamineObject`
            // (§6.24.5's surface table).
            crate::panels::smartbox::apply(
                crate::panels::smartbox::item_list_message(ac_ui::input::SELECT_RIGHT, object),
                self,
            );
            return true;
        }
        // `SetSelectedObject(itemID, 0)` — unconditional. The re-select of what is already
        // selected is absorbed by step 1 inside [`App::set_selected`], where retail absorbs
        // it too; the log line is skipped for the same reason.
        if self.selected.as_ref().map(|(g, _)| *g) != Some(object) {
            let name = self.object_name(object);
            self.log(&format!("selected: {name} ({object:#010x})"));
        }
        self.set_selected(Some(object));
        true
    }

    pub fn on_click(&mut self, element: usize, action: u32, over: bool, dbl: bool) {
        if action != input::SELECT_LEFT || !over {
            return;
        }
        // `ui/chat.md` §5.4's talk-focus menu button and §5.5's Chat options page
        // (its checkboxes, Apply, Reset, Defaults) — item CH3.
        // `ui/chat.md` §5.3.1: the main chat's Maximize button — item CH7.
        // `ui/chat.md` §5.1: the new-text indicator's click — item CH12.
        // `net/messages-outbound.md` §3.13.4: the fellowship Create button — item ED1 —
        // and the formed panel's six buttons — item FE2. `ui/panels.md` §6.5.2: the
        // allegiance panel's Swear / Break / Kick open their dialogs — item AL1.
        if self.talk_focus_menu_press(element)
            || self.chat_options_press(element)
            || self.spellbar_cast_press(element)
            || self.stance_button_press(element)
            || self.combat_option_box_press(element)
            || self.char_options_press(element)
            || self.option_row_press(element)
            || self.config_options_press(element)
            || self.keyboard_panel_press(element)
            || self.chat_maximize_press(element)
            || self.chat_indicator_press(element)
            || self.fellowship_create_press(element)
            || self.fellowship_button_press(element)
            || self.allegiance_button_press(element)
            || self.titles_button_press(element)
            || self.friends_button_press(element)
            || self.support_forms_press(element)
            || self.journal_button_press(element)
            || self.pagelist_button_press(element)
            || self.contracts_button_press(element)
            || self.squelch_button_press(element)
            || self.spellbook_filter_press(element)
            || self.spellbook_delete_press(element)
            || self.trade_button_press(element)
            || self.vendor_button_press(element)
            || self.ground_button_press(element)
            || self.salvage_button_press(element)
            || self.slumlord_button_press(element)
            || self.barber_button_press(element)
            || self.book_button_press(element)
            || self.combat_height_click(element)
            // Item EXT1 seam 4: a click no client handler claimed goes to the host.
            || self.ext.click(element, action, over, dbl)
        {
            return;
        }
        // §4.2/§6.18: a click on an item cell SELECTS the object it shows —
        // one selection for the whole client, the same one the toolbar names
        // and the split strip reads. There is **no deselect on a second
        // click**: §6.21.4 step 1 says `SetSelectedObject(id, force = 0)` with
        // `id == selectedID` does *nothing at all*, and §6.26.3.1's action-7
        // row spells the call exactly that way. This client used to clear the
        // selection here and call it "retail's toggle" with no citation;
        // settled against retail 2026-09-07 (the green frame STAYS) and
        // removed — board defect 59.
        let at = (self.cursor.0 as i32, self.cursor.1 as i32);
        // **The folded release of a double-click is not an ItemList event at all**
        // (board defects 62 + 63). `panels.md` §6.26.3.1:
        // `UIElement_ItemList::ListenToElementMessage` gates element message
        // **0x1C** and switches on the RAW action — 7 selects (or, in a target
        // mode, completes it), 10 is `ItemHolder::UseObject`. The 0x19 that
        // §3.13.2 broadcasts as the double-click's fallback carries the FOLDED
        // action 7, and retail's list never receives it, so the pair spends the
        // press on 10 and the release on nothing.
        //
        // This client runs its cell selection off the release instead, for
        // §6.18's consumption law (a travelled press is a drag, a still one falls
        // through to the click) — so without this guard the release re-enters the
        // action-7 arm and **consumes the target mode the press just armed, on the
        // very cell that armed it**. That is both halves of what was reported (defect 62):
        // double-clicking a healing kit appeared never to arm the mode (defect 62,
        // it armed and was eaten one event later), and the resolved target came
        // back as the kit itself (defect 63's second fault).
        //
        // Scoped to the list's own two arms: a **Button** really does receive the
        // fallback 0x19 (§4.4's click condition is press-then-release over the
        // element), so the bubble below still runs for a double-click's release.
        let list_event = !dbl;
        // Item MK2: this cell's PRESS completed a target mode (§6.26.3.1's 0x1C, raw
        // action 7 — [`App::item_list_target_press`]); retail's list has no release arm, so
        // the release selects nothing.
        if list_event && self.target_press_element == Some(element) {
            self.target_press_element = None;
            return;
        }
        // §6.23.3: an ItemList cell, the paperdoll figure and the fellow row all complete a
        // target mode on the PRESS ([`App::item_list_target_press`], `App::paperdoll_press`,
        // [`App::fellow_row_message`] off [`App::listbox_press`] — `framework.md` §3.11.9
        // item 6, item MK3); a fellow row's release does nothing.
        if list_event && self.fellow_row_at(element).is_some() {
            return;
        }
        // §6.4 / defect 71. Asked BEFORE `item_cell_at` because a spell cell
        // carries no object and the shared template's `FixedListSize` −1 would
        // otherwise make the whole list answer as one empty single cell. Its
        // action 7 selected on the PRESS (`panels.md` §6.4.1, item U1,
        // [`App::spellbook_cell_press`]); the list has no release arm.
        if list_event && self.spellbook_cell_at(element, at).is_some() {
            return;
        }
        // `panels.md` §6.4.2 (item SB1): a spell-bar row or the endowment well selects.
        if list_event && self.spellbar_press(element, ac_ui::input::SELECT_LEFT) {
            return;
        }
        // The `click_select` ListBoxes — squelch / vassal (`panels.md` §6.29), titles
        // (§6.27.4), friends (§6.30), the journal's Page List (`ui/journal.md` §5), contracts
        // (`ui/contracts.md` §5.1 / §5.10), components (§6.4.3.1), the spell body's
        // component strip (`types/appraisal.md` §3.17.5) — select on the PRESS
        // ([`App::listbox_press`], `framework.md` §3.12.5.1; item LISTSEL1): the list has no
        // release arm, so their rows' clicks do nothing here.
        // `panels.md` §6.20.7 (a): `UIElement_ItemList::ListenToElementMessage` has no
        // release (0x1D) or click (0x19) arm — the cell selected on its PRESS
        // ([`App::item_list_select_press`]); its click does nothing (item GS2).
        if let (true, Some((_, _, Some(_)))) = (list_event, self.item_cell_at(element, at)) {
            return;
        }
        // §6.2.3's last two arms — element message **1** from the raise or
        // raise-10 button. `MouseUp` on a still-over pressed Button is what
        // broadcasts it (`widgets.md` §4.4), so this is the CLICK, unlike the
        // row selection above it, which §6.2.3 puts on the 0x1C press.
        if self.stat_raise_press(element) {
            return;
        }
        let mut n = Some(element);
        while let Some(k) = n {
            // §6.12: a ghosted indicator shows its 0xD art and fires nothing.
            if self.indicator_states.get(&k) == Some(&bind::indicator::GHOSTED) {
                return;
            }
            // `framework.md` §4.1 (A·R31): a `UICore_Button_click_action` is
            // NOT a privileged path. `HandleButtonClick` fabricates an
            // `InputEvent` and calls `UIElementManager::ActionHandler`, so the
            // click re-enters §3.16.2 exactly where a real keypress does — the
            // game handlers first, then the visibility-toggle registry. Firing
            // only the toggle half is what left In-Game Help Files (click
            // action 0x7B, a game action) answering nothing.
            if let Some(a) = self.ui.input.click_action_of(&self.ui.gameplay, k) {
                self.key_press_event(a);
                return;
            }
            // `widgets.md` §4.4.1's parent role: message 0x19 from a DIRECT
            // child its parent declares as a tab element → `OpenTab(sender)`.
            // This is the whole tab row — every §5.2 nested Panel, the four
            // Options pages and Map/House included — and it replaces the
            // geometric header scan this client used to run over a
            // hand-listed subset of the panels.
            if let Some(wp) = self.ui.wprops {
                if ac_ui::panel::tab_click(&mut self.ui.gameplay, &wp, k).is_some() {
                    // The host's `Update` raised `0x2C`: delivered up its parents (item WG1).
                    self.deliver_element_messages();
                    self.after_ui_change();
                    return;
                }
            }
            let id = self.ui.gameplay.elements[k].desc.element_id;
            // `panels.md` §6.10.1: `gmGameplayOptionsUI::ListenToElementMessage`
            // — the five Gameplay Options buttons that author no click action.
            // A button with no class branch falls straight through to
            // `UIElement::ListenToElementMessage`, which is this walk continuing.
            if let Some(b) = panels::options::gameplay_class_handler(id) {
                self.gameplay_option_button(b);
                return;
            }
            // The magnifying glass `0x100001A5` (`panels.md` §6.25.4):
            // `selectedID ? ExamineObject(selectedID) : SetTargetMode(EXAMINE)` —
            // the forwarder's zero arm is that same mode. The button cannot see
            // the window, so it never closes it; a repeat re-sends the 0x00C8.
            if id == panels::toolbar::EXAMINE_BUTTON {
                self.examine_selected();
                return;
            }
            // §6.1's Use button, through the specced router: no selection
            // sends nothing.
            if id == panels::toolbar::USE_BUTTON {
                let selected = self.selected.as_ref().map(|(g, _)| *g);
                match bind::toolbar_button_input(selected, id) {
                    Some(bind::ToolbarSend::Use(_)) => self.use_selected(),
                    _ => self.log("nothing selected"),
                }
                return;
            }
            if id == LOGOUT_BUTTON {
                self.end_character_session();
                return;
            }
            if id == CHAT_CLOSE_BUTTON || id == EXAM_CLOSE_BUTTON {
                if let Some(w) = self.window_root_of(k) {
                    self.set_window_visible(w, false);
                }
                return;
            }
            n = self.ui.gameplay.elements[k].parent;
        }
        if let Some(shell) = self.ui.gameplay.get_element(CONTENT_SHELL) {
            if self.ui.gameplay.is_descendant(element, shell) {
                self.hud_click();
            }
        }
    }

    /// §3.13.2's **0x1A** on an element that opts in — the double-click gesture,
    /// and the third way an item gets equipped after the paperdoll drop and the
    /// hotbar key. Returns whether this element answered it; `false` sends the
    /// caller to §3.13.2's fallback, a second 0x19.
    ///
    /// The route is `world/inventory.md` §3.15's own opening sentence:
    /// `DetermineUseResult` "is the client's whole answer to *what does
    /// double-clicking this do?*", and §3.15.2's chain names the double-click
    /// beside the hotbar key as a caller of `ItemHolder::UseObject(object, 0, 0)`
    /// — the same entry point [`App::use_object`] already implements whole. So a
    /// weapon/orb/wand takes code 3 (or 8) and `AutoWield` with `allow_swap = 1`,
    /// which is what "and it removes whatever is wielded" means; a **wearable**
    /// takes code 4 and `AutoSort` with `allow_swap = 0`, so it equips into a FREE
    /// slot and never swaps — that asymmetry is §3.14.5's, not this route's, and
    /// nothing here may soften it. An item already wielded takes code 2 and stows.
    ///
    /// **It runs on the PRESS** (`framework.md` §3.13.3, A·R23 — this corrects
    /// what A12 shipped). The opt-in bit that gates element message 0x1A has one
    /// writer image-wide and it is the character-list row, so a gameplay
    /// double-click is never delivered as 0x1A at all: it rides the 0x1C press
    /// carrying the unfolded `SelectDblLeft`, which is what
    /// `UIElement_ItemList::ListenToElementMessage` switches on (raw 10 →
    /// `ItemHolder::UseObject`). The observable behaviour is the same; the event
    /// is one earlier and is the one retail uses.
    pub fn on_dbl_click(&mut self, element: usize, over: bool) -> bool {
        if !over {
            return false;
        }
        // A live target mode owns the next pick (§6.23.3); the first click of the
        // pair already completed and cleared it, so this is belt and braces.
        if self.target_mode != place::TargetMode::None {
            return false;
        }
        let at = (self.cursor.0 as i32, self.cursor.1 as i32);
        // `panels.md` §6.4.2: a spell-bar row / the endowment's raw 10 is `Cast()` (item SB1).
        if self.spellbar_press(element, ac_ui::input::SELECT_DBL_LEFT) {
            return true;
        }
        // `panels.md` §6.4.1: a spellbook row's raw 10 (item SP1).
        if let Some(spell) = self.spellbook_cell_at(element, at) {
            self.spellbook_row_action(spell, ac_ui::input::SELECT_DBL_LEFT);
            return true;
        }
        let Some((list, _, Some(object))) = self.item_cell_at(element, at) else {
            return false;
        };
        // `panels.md` §6.6.6: a vendor list's double-click is the panel's own (item VW1).
        if self.vendor_double_click(list, object) {
            return true;
        }
        // `panels.md` §6.34.4: the salvage list's double-click is `RemoveItem` (item SV1).
        if self.salvage_double_click(list, object) {
            return true;
        }
        // `panels.md` §6.26.3.1: `UIElement_ItemList` REFUSES action 0x0A on a
        // **container** list — unless the cell is the currently open ground
        // object, which this client has no window for — and on a vendor or
        // salvage list. So a double-click in the pack column never reaches
        // `UseObject`: its FIRST press already opened the pack through the
        // action-7 branch, and the second press does nothing. The
        // §6.26.3.2 "double-click a pack anywhere you own it" row is the
        // *grid*, not the column.
        // …unless the cell is the currently open ground object (item LT1).
        if object != self.session.ground_object()
            && self
                .ui
                .gameplay
                .get_element(list)
                .is_some_and(|l| ac_ui::draw::is_container_list(&self.ui.gameplay.elements[l]))
        {
            self.log(&format!(
                "double-click on the container list {list:#010x} is refused (§6.26.3.1);                  the press already opened {}",
                self.object_name(object)
            ));
            return false;
        }
        self.use_object(object);
        true
    }

    /// `UIElementManager::KeyPressEvent` (`framework.md` §3.16.2): a key's
    /// action is offered to the game handlers (global message 1) AND, then
    /// **unconditionally**, to the visibility-toggle registry — the two
    /// paths are independent, which is why a panel toggle fires even when a
    /// text field ate the same key.
    pub fn key_press_event(&mut self, action: u32) {
        let handled = self.game_action(action);
        if !self.ui.toggles.targets(action).is_empty() {
            self.toggle_action(action);
        } else if !handled {
            let name = self.action_name(action);
            self.log(&format!("{name}: no element registered for this action"));
        }
    }

    /// The game-side handlers a key action reaches (`ClientUISystem::OnAction`
    /// §3.16.5 and `CPlayerSystem::OnAction`'s ItemSelectionCommands, §6.18),
    /// joined by the DAT's own InputActions spelling. An action whose EFFECT
    /// no spec states is named and refused, never guessed at.
    pub fn game_action(&mut self, action: u32) -> bool {
        // §3.16.6 / `panels.md` §6.19: LOGOUT and EXITGAME are handled one layer
        // up, in `gmGamePlayUI::HandleKeyPress` — the SAME body, differing only
        // in the quit flag (written 0 for LOGOUT, set for EXITGAME). Neither
        // opens a dialog; that is Shift+Esc's instant logout, and Exit Game's.
        // Matched by ID, which is what §6.10.1 and §3.16.6 both state — the
        // enum mapper's spelling is incidental and must not gate the session.
        if action == LOGOUT_ACTION || action == EXITGAME_ACTION {
            self.handle_logout_key(action == EXITGAME_ACTION);
            return true;
        }
        let Some(name) = self
            .ui
            .actions
            .name_for(action)
            .map(|n| ac_types::cp1252::decode(n).into_owned())
        else {
            return false;
        };
        match name.as_str() {
            // §3.16.5: `USE` → `UseObject(selected)`, `SelectionExamine` →
            // the examination window's toggle (`panels.md` §6.25.4).
            "USE" => self.use_selected(),
            "SelectionExamine" => self.selection_examine(),
            // §6.18: `RecvNotice_SplitStack` — the cursor jumps into the
            // quantity field.
            "SelectionSplitStack" => self.focus_split_entry(),
            // §6.3's input half: the pick-up IS `PutItemInContainer` with the
            // player's own pack as the target (and §6.18 splits a partial).
            "SelectionPickUp" => self.pick_up_selected(),
            // "Select Previous Selection" — see [`App::select_previous`].
            "SelectionPreviousSelection" => self.select_previous(),
            // §6.21.1's three unbound ones (item IS1): the main-pack stow, the give to the
            // previous selection, the drop at the feet.
            "SelectionMoveToMainPack" => self.move_selected_to_main_pack(),
            "SelectionGive" => self.selection_place_in_3d(true),
            "SelectionDrop" => self.selection_place_in_3d(false),
            // §6.23.3's seventh completion: `SetTargetMode(NONE)` then
            // `TargetAcquired(playerID)`. `default.keymap` leaves it UNBOUND — it is
            // an action a player binds — so this is reached only through the action,
            // never through a fixed key.
            "SelectionSelf" => self.selection_self(),
            // §6.10.1: the In-Game Help Files button's click action 0x7B →
            // `ClientUISystem::OnAction` case 0x7B = `KeyStone::OpenHelp`. Only
            // the interface lives in `acclient.exe`, so what the viewer DOES is
            // outside every spec we have: named and refused, never guessed at.
            "ToggleHelp" => self.log(
                "In-Game Help Files: KeyStone::OpenHelp is outside acclient.exe (panels.md §6.10.1) — there is no help viewer to open",
            ),
            // `framework.md` §3.20.2: `0x7C`'s own compare opens the Keystone plugin manager,
            // outside acclient.exe like the help viewer — ADR 0005 D4 (item IS1).
            "TogglePluginManager" => self.log(
                "Display Plugin Manager: the Keystone plugin manager is outside acclient.exe (framework.md §3.20.2; ADR 0005 D4) — there is no manager to open",
            ),
            _ => return false,
        }
        true
    }

    /// `gmGamePlayUI::HandleKeyPress`'s LOGOUT / EXITGAME pair (§3.16.6,
    /// `panels.md` §6.19): both set confirmed + do-end with **no** dialog, and
    /// differ only in `m_shouldQuitOnLogout`.
    pub fn handle_logout_key(&mut self, quit: bool) {
        self.quit_on_logout = quit;
        self.confirm_logout();
    }

    pub fn action_name(&self, action: u32) -> String {
        self.ui
            .actions
            .name_for(action)
            .map(|n| ac_types::cp1252::decode(n).into_owned())
            .unwrap_or_else(|| format!("{action:#x}"))
    }

    /// `ClientUISystem::OnAction(EscapeKey)` (`framework.md` §3.16.5), the
    /// ladder: a charged jump aborts; a focused element defocuses (the
    /// typing branch of `on_key`); **a live target mode is cancelled**
    /// (`panels.md` §6.23.6); a selected target clears; otherwise,
    /// standing still, `ToggleGameplayOptionsPanel` fires through the SAME
    /// toggle path as F11 — Escape again closes it.
    pub fn escape_key(&mut self) {
        if self.cancel_jump_charge("jump aborted") {
            return;
        }
        // §6.23.6: target mode is the third rung — after the charging jump and the
        // focused text field (the typing branch of `on_key`), and **before** any
        // deselect. Only if the mode is already NONE does Escape reach the selection.
        if self.target_mode != place::TargetMode::None {
            self.set_target_mode(place::TargetMode::None, 0);
            self.log("target cancelled");
            return;
        }
        // `physics/movement.md` §3.9.1 (e) #4: Escape while moving, or while an auto-repeat
        // runs (no jump charging, no focused element — the rungs above) → `StopCompletely`,
        // then `Action interrupted` (type `0x1A`) if the player was moving; `panels.md`
        // §6.11.6.7 item 6: during a repeat it aborts and returns without deselecting —
        // the next Escape deselects.
        // [DERIVED — "was moving" is the interpreter's own state: a list with a head, or
        // autorun; §3.9.1 (e) #4 states the test's outcome, not its field. Wrong → the line's
        // presence on a posture or a server-driven walk.]
        let moving = self.keys.moving();
        let repeat = self.session.combat().repeat_attack_in_progress();
        if moving || repeat {
            if repeat {
                self.abort_automatic_attack("Escape");
            }
            self.command_interpreter_stop_completely("Escape");
            if moving {
                self.add_text_to_scroll(ACTION_INTERRUPTED, USE_LINE_TYPE, 0);
            }
            return;
        }
        if self.selected.is_some() {
            // §6.11.6.4: `targetWillinglyLost` — a deliberate deselect never retargets.
            self.target_willingly_lost = true;
            self.set_selected(None);
            return;
        }
        match self.ui.actions.id_for(ESCAPE_TOGGLE) {
            Some(a) => self.toggle_action(a),
            None => self.log(&format!("{ESCAPE_TOGGLE} is not in the InputActions table")),
        }
    }

    pub fn mouse_moved(&mut self, x: i32, y: i32) -> Vec<Notice> {
        // A Resizebar drag is `MouseMoveElement` → the window's own `ResizeTo` (item TEXT2):
        // a chat window's latches `IsAtVerticalEnd` before the base resize and follows after
        // it (`widgets.md` §4.5.5 item 8).
        let resize_latch = self
            .mouse
            .resizing()
            .and_then(|w| self.chat_resize_latch(w).map(|l| (w, l)));
        // `framework.md` §3.12.5 / §3.12.5.2: ONE hit test, topmost root first — a dialog
        // root under the cursor (`dialog_root_at`: its `blocks_clicks` box or button, or
        // anywhere under a modal root) is the hit, so nothing in the gameplay tree is
        // entered: its entered element gets `MouseOverTop(false)` (§3.12.6), the clear the
        // win32 leave runs (§3.12.4). Item DELF1 — the frontend's hole, the same here.
        let out = if self.dialog_root_at((x, y)).is_some() {
            self.mouse.mouse_leave_event()
        } else {
            let ui = &mut self.ui;
            let surfaces = &ui.surfaces;
            let punch = |m: &UiManager, i: usize, lx: i32, ly: i32| punched(surfaces, m, i, lx, ly);
            self.mouse.moved(
                &mut ui.gameplay,
                ui.gameplay_root,
                x,
                y,
                self.shift,
                &ui.input,
                &punch,
            )
        };
        // `SwitchMouseOver`'s `CheckCursor`, inside the move (item CURSOR1, `panels.md`
        // §6.23.2.1): W8f's move and W8c's `DoMouseUpdate` both come through here.
        self.check_cursor();
        if let Some((w, latch)) = resize_latch {
            if out
                .iter()
                .any(|n| matches!(n, Notice::Resized { element, .. } if *element == w))
            {
                self.chat_resize_follow(Some(latch));
            }
        }
        // `widgets.md` §4.5.4 item 10: the capture element's own `MouseMove` — a
        // chat log's or the entry's drag band follows the pointer.
        if let Some(c) = self.mouse.capture {
            self.chat_log_mouse_move(c);
            self.chat_entry_mouse_move(c);
            self.text_field_mouse_move(c);
        }
        // Item 10 on the Save As dialog's field (item OQ1): its drag band follows the pointer.
        self.kb_text_dialog_mouse((x, y), crate::play::frontend::CaretEdge::Move);
        // `widgets.md` §4.4.4 item 4 on the topmost dialog's Button-family elements: the over
        // bit, then `UpdateState_` (item POP4).
        self.dialog_mouse_move((x, y));
        // `framework.md` §3.12.4: with a potential drag armed, the move
        // handler tries `StartDragandDrop`, which applies the threshold.
        self.cursor = (x as f32, y as f32);
        // …and it stamps `m_lastMouseMoveTime` (§3.19.2): the tooltip delay
        // restarts on EVERY move, so a tooltip appears only after the pointer
        // has been still. `SwitchMouseOver` is the other half — `StopHover`'s
        // only caller — and it is applied where the notices are handled.
        let now = self.now();
        self.tooltips.mouse_moved(now);
        // Item TIPEXP1 — the move's hit test re-enters whatever is under the pointer (the world
        // wrapper included), ending §3.19.2's post-expiry drop.
        self.entered_dropped = false;
        self.start_item_drag();
        // `panels.md` §6.4.2 (item SB1): a spell drag's threshold and start.
        self.start_spell_drag();
        // §6.20.2: with the drag live, the cell under the cursor paints its
        // handler's answer before the player releases.
        self.update_drag_hover();
        self.update_spell_drag_hover();
        out
    }

    pub fn mouse_press(&mut self, b: input::Button) -> Vec<Notice> {
        let now = self.now_ms();
        // Item UT2: the hot click's clock (`Timer::cur_time`).
        self.mouse.clock = self.now();
        let ui = &mut self.ui;
        let surfaces = &ui.surfaces;
        let punch = |m: &UiManager, i: usize, lx: i32, ly: i32| punched(surfaces, m, i, lx, ly);
        let out = self.mouse.press(
            &mut ui.gameplay,
            ui.gameplay_root,
            b,
            now,
            &ui.input,
            &punch,
        );
        // The press re-runs the hit test: `SwitchMouseOver`'s `CheckCursor` (item CURSOR1).
        self.check_cursor();
        out
    }

    /// One wheel notch, and the WHOLE of what the client does with one — the body
    /// `WindowEvent::MouseWheel` runs, factored out so `--probe-ui` drives production's
    /// own path rather than a re-statement of it. (The row that used to assert "the
    /// camera did not zoom" called a `scroll_hovered` helper that never touched the
    /// camera in any version of this file: it could not have failed, and it did not
    /// notice the wheel-zoom it was named after. Board defect 67. That helper is
    /// gone — see the last paragraph.)
    ///
    /// **The wheel does nothing. That is the whole body, and it is deliberate.**
    ///
    /// Two halves, settled separately and both against a guess of mine:
    ///
    /// * *Zoom* is not on the wheel — `camera.md` §3.8.1: `DIMOFS_Z` appears **exactly
    ///   twice** across both KEYMAP records in both DAT sets, and neither is a camera
    ///   action. Zoom is the numpad ([`App::camera_zoom_key`]). Board defect 67.
    /// * *Scrolling* is not on the wheel either — board defect **68**, settled
    ///   2026-09-07 by rolling the wheel over a full pack in the **retail
    ///   client**: it does not scroll (a two-button-mouse era UI). Defect 8's fix over-reached when
    ///   it routed `ScrollUp`/`ScrollDown` to this body.
    ///
    /// **The binding that looked like a contradiction is explained, and it reaches
    /// further than the wheel.** `framework.md` §3.11.6 (A·R65) traces the whole path:
    /// the wheel really is bound to actions 5 and 6, and **nothing in the game consumes
    /// either action**. The action walks up the tree through `OnChildAction` (four
    /// overrides, all decoding only 0x1C–0x27), falls off the top, and reaches a `0x41`
    /// broadcast compared nowhere plus a visibility-toggle lookup that misses. The only
    /// body that reads 5/6 as "scroll" is the developer console, on a map no shipped
    /// `KEYMAP` binds. *"Everything else that scrolls does so through the scrollbar
    /// widget or the keyboard `EditControls` band, never through actions 5/6."*
    ///
    /// **So the keymap's OTHER route to the same two actions is gone too — board
    /// defect 73.** The `ScrollableControls` map binds Ctrl-Up / Ctrl-Down alongside
    /// the wheel, and defect 68 removed only the wheel, leaving a keyboard arm that was
    /// exactly as unfaithful. There is now no `ScrollUp`/`ScrollDown` consumer anywhere
    /// in this client — the routing helper both arms called is deleted rather than left
    /// callerless, so nothing can quietly re-wire itself to it. `ac_ui::input`'s
    /// [`ac_ui::input::ACTION_SCROLL_UP`] / `ACTION_SCROLL_DOWN` constants stay: they
    /// name §3.12.1's real action band, which is still part of the mouse vocabulary.
    ///
    /// **What survives is every route retail actually scrolls with** — `widgets.md`
    /// §4.8's bar gestures: the thumb drag, the page click, and the two end buttons.
    /// Those are untouched by defects 67, 68 and 73 alike, and are what `--probe-ui`'s
    /// scroll rows drive since 73 moved them off the dead action.
    pub fn wheel_notch(&mut self, _dy: f32) -> bool {
        false
    }

    /// The keymap's `ScrollUp` / `ScrollDown` arriving from the KEYBOARD —
    /// `default.keymap`'s `ScrollableControls` rows under modifier `0x2`,
    /// i.e. **Ctrl-Up / Ctrl-Down**. Factored out for exactly the reason
    /// [`App::wheel_notch`] is: so `--probe-ui` drives production's own body
    /// rather than a re-statement of it.
    ///
    /// **It does nothing. That is the whole body, and it is deliberate** —
    /// board defect 73, and the citation is [`App::wheel_notch`]'s last
    /// paragraph: `framework.md` §3.11.6 censuses every `OnAction` body in
    /// both retail images and finds **no consumer of actions 5 or 6 at all**.
    /// The wheel and these two keys are the same two dead actions reached by
    /// two different bindings, so removing one and keeping the other (which
    /// is where defect 68 left this client) was half a fix.
    ///
    /// The arm is kept, rather than deleted, so that the binding stays
    /// visible at the place a future lane would otherwise re-add a handler to
    /// — the same shape, and for the same reason, as the wheel's.
    ///
    /// Returns whether anything scrolled: always `false`.
    pub fn scroll_action_key(&mut self, _up: bool) -> bool {
        false
    }

    /// A quarter turn of orbit in one `Rotate` step — `--probe-ui`'s stand-in for the
    /// mouse gesture, driving §3.5's real verb rather than writing a field.
    ///
    /// A verb's step is `angle · rate` with `angle` = 8°, so the rate that makes one
    /// step a quarter turn is `(π/4) / angle`. The `stop` first is not decoration: it
    /// zeroes the shared rotate clock, so the step cannot be refused by §3.5's
    /// `cur_time − t_last >= F_EPSILON` gate because something earlier in the run
    /// happened to stamp it in the same instant.
    pub fn cam_orbit_quarter_turn(&mut self) {
        let now = self.now();
        let rate = std::f32::consts::FRAC_PI_4 / cameraset::CAMERA_ROTATE_ANGLE;
        self.cam_set.stop(cameraset::CAMERA_ROTATE_RIGHT);
        if let Some(t) = self.cam_set.rotate(now, false, false, rate, true) {
            self.apply_camera_turn(t);
        }
    }

    /// A `CameraControls` key going down or up (`camera.md` §3.8.1's twelve rows),
    /// delivered through [`App::camera_action`] so the ACTIONMAP's authored edge type
    /// decides how many events the press produces.
    ///
    /// Factored out for the same reason as [`App::wheel_notch`]: `--probe-ui` presses
    /// the key through *this* body, so its rows exercise production's path rather than
    /// a re-statement of it.
    ///
    /// Returns whether a camera action claimed the key.
    pub fn camera_key_event(&mut self, code: KeyCode, down: bool) -> bool {
        let Some(action) = self.camera_key(code) else {
            return false;
        };
        self.camera_action(action, down)
    }

    /// `CameraManager::ToggleMouseLook(on)` — the 3-D view's `SelectRight` press / release
    /// with `Input.UseMouseTurning` on (`render/camera.md` §3.10.1): the camera set's
    /// toggle, then its mouse-turning half.
    pub fn camera_toggle_mouse_look(&mut self, on: bool) {
        // `CameraSet::ToggleMouseLook` returns at once when the state already is `on`.
        let was = self.cam_set.mouselook_active;
        self.cam_set.toggle_mouse_look(on);
        if was != on {
            self.mouse_look_edge(on);
        }
    }

    /// A `ToggleMouseLook` edge after `mouselook_active` / `SetMouseLookActive` changed
    /// (`render/camera.md` §3.10.2 (a)): the input manager enters / leaves mouse-look mode
    /// (`+0x64`, `ui/framework.md` §3.17.6: the pointer hidden on entry, shown on leaving;
    /// `OnSwitchMouseMode`'s virtual button event stamps the last input, §3.11.8), then the
    /// mouse-turning half ([`App::mouse_look_toggled`]).
    ///
    /// `OnSwitchMouseMode` with `m_eMouseLookBehavior` = 1 (`mlb_Remember`) for the whole
    /// session (`render/camera.md` §3.10 (d), A·R382; item LR3): **entering** (only while the
    /// client is active) copies the pointer point into `m_ptMousePosBeforeMouseLookMode` and
    /// takes `SetCapture` on the count's 0 → 1; **leaving** restores that point (and, while
    /// active, `SetCursorPos` to it) and `ReleaseCapture` on 1 → 0 — the pointer reappears
    /// exactly where mouse-look began.
    pub fn mouse_look_edge(&mut self, on: bool) {
        self.in_mouse_look_mode = on;
        self.last_input_event = self.now();
        let active = self.gfx.as_ref().is_some_and(|g| g.window.has_focus());
        if on {
            if active {
                self.mouse_pos_before_mouse_look = self.cursor;
            }
            self.set_capture_count += 1;
            if self.set_capture_count == 1 {
                if let Some(g) = &self.gfx {
                    crate::play::win32::set_capture(&g.window);
                }
            }
        } else {
            let p = self.mouse_pos_before_mouse_look;
            self.cursor = p;
            self.pointer_prev = (p.0 as i32, p.1 as i32);
            if active {
                if let Some(g) = &self.gfx {
                    // Item LNXFS1: the pointer is placed in window pixels — the device
                    // position mapped back (the identity whenever no scale is active).
                    let (cx, cy) = crate::play::resolution::device_to_client(
                        Some(&g.back),
                        p.0 as i32,
                        p.1 as i32,
                    );
                    let _ = g
                        .window
                        .set_cursor_position(winit::dpi::PhysicalPosition::new(cx, cy));
                }
            }
            if self.set_capture_count > 0 {
                self.set_capture_count -= 1;
                if self.set_capture_count == 0 {
                    crate::play::win32::release_capture();
                }
            }
        }
        if let Some(g) = &self.gfx {
            g.window.set_cursor_visible(!on);
        }
        self.mouse_look_toggled(on);
    }

    /// `CInputManager_WIN32::GetInput`'s tail (`ui/framework.md` §3.11.8,
    /// `render/camera.md` §3.10.2 (c), item OP2b), once per frame: the stored client point
    /// against the previous one. Moved → stamp the last input; in mouse-look mode ONE
    /// `MouseLookHandler(x − px, y − py)` — all the motion since the last frame — then the
    /// point and the OS cursor to the display centre. Not moved, in mouse-look mode, and
    /// `cur_time > last input + 0.2` → `MouseLookHandler(0, 0)`. (Outside mouse-look the move
    /// handler is this client's per-event `mouse_moved`, unchanged.)
    pub fn get_input_pointer(&mut self) {
        let now = self.now();
        let point = (self.cursor.0 as i32, self.cursor.1 as i32);
        let prev = self.pointer_prev;
        let local = crate::scenetool::local_time();
        if point != prev {
            self.last_input_event = now;
            if self.in_mouse_look_mode {
                let (dx, dy) = ((point.0 - prev.0) as f32, (point.1 - prev.1) as f32);
                if let Some(t) = self.cam_set.mouse_look_handler(now, local, dx, dy) {
                    self.apply_camera_turn(t);
                }
                let (w, h) = self.ui.gameplay.display();
                let centre = (w / 2, h / 2);
                if let Some(g) = &self.gfx {
                    // Item LNXFS1: the warp is in window pixels — the device centre mapped
                    // back (the identity whenever no scale is active).
                    let (cx, cy) = crate::play::resolution::device_to_client(
                        Some(&g.back),
                        centre.0,
                        centre.1,
                    );
                    let _ = g
                        .window
                        .set_cursor_position(winit::dpi::PhysicalPosition::new(cx, cy));
                }
                self.cursor = (centre.0 as f32, centre.1 as f32);
            } else {
                // `CallMouseMoveHandler(x, y)` — ONE move per frame (§3.11.8, item MK1).
                let n = self.mouse_moved(point.0, point.1);
                self.handle_notices(n);
            }
            self.pointer_prev = (self.cursor.0 as i32, self.cursor.1 as i32);
        } else if self.in_mouse_look_mode && now > self.last_input_event + 0.2 {
            if let Some(t) = self.cam_set.mouse_look_handler(now, local, 0.0, 0.0) {
                self.apply_camera_turn(t);
            }
        }
    }

    pub fn mouse_release(&mut self, b: input::Button) -> Vec<Notice> {
        let now = self.now_ms();
        let ui = &mut self.ui;
        let surfaces = &ui.surfaces;
        let punch = |m: &UiManager, i: usize, lx: i32, ly: i32| punched(surfaces, m, i, lx, ly);
        let out = self.mouse.release(
            &mut ui.gameplay,
            ui.gameplay_root,
            b,
            now,
            &ui.input,
            &punch,
        );
        // The release re-runs the hit test: `SwitchMouseOver`'s `CheckCursor` (item CURSOR1).
        self.check_cursor();
        out
    }

    /// The hotbar well a physical key fires under the held modifiers — the live
    /// map's `QuickslotCommands` layer (`panels.md` §6.22.6).
    pub fn quickslot_key(&self, code: KeyCode) -> Option<i32> {
        let control = ControlSpec::new(0, 0, dik_of(code)?);
        let a = self.ui.keymap.find_best_match(
            input_map::QUICKSLOT_COMMANDS,
            control,
            self.meta_mode(),
            activation::DOWN,
        )?;
        quickslot_well(&self.action_name(a))
    }

    /// Every hotbar well the live map binds a key to, in well order.
    pub fn bound_quickslot_wells(&self) -> Vec<i32> {
        let mut wells: Vec<i32> = self
            .ui
            .keymap
            .section(input_map::QUICKSLOT_COMMANDS)
            .map(|s| {
                s.bindings
                    .iter()
                    .filter_map(|(_, a)| quickslot_well(&self.action_name(*a)))
                    .collect()
            })
            .unwrap_or_default();
        wells.sort_unstable();
        wells.dedup();
        wells
    }

    /// `ClientUISystem::ExecuteTargetModeForItem(object, mode)` @0x164B30 (§6.23.3) —
    /// the dispatcher every completing surface calls.
    ///
    /// It calls no `SetTargetMode` (A·R320): a mouse completion's press latched the leave
    /// and `ClientUISystem::UseTime` ends the mode (§3.11.9); the hotbar KEY clears it
    /// itself after this returns (`UseShortcut`), `SelectionSelf` before (item MK2).
    pub fn execute_target_mode_for_item(&mut self, object: u32) {
        self.execute_target_mode_for_item_in(object, self.target_mode);
    }

    /// [`App::execute_target_mode_for_item`] under a given `mode` — the `sr_TargetedUse`
    /// answer passes the mode its press latched, not the live one (`panels.md` §6.24.1,
    /// A·R320: the press's leave may have ended the live mode before the draw answers).
    pub fn execute_target_mode_for_item_in(&mut self, object: u32, mode: place::TargetMode) {
        match mode {
            place::TargetMode::UseTarget => self.target_acquired(object),
            place::TargetMode::Use => self.use_object(object),
            // §6.25.4: `CPlayerSystem::OnAction`'s pick arm clears the mode and
            // calls `ExamineObject` — one of its ten callers (§6.25.6).
            place::TargetMode::Examine => {
                // §6.24.5's table: the examine-target pick **selects first, then examines**.
                // On a miss it does neither (`examine_object(0)` would re-enter examine
                // target mode); the press's deferred leave ends the mode either way.
                crate::panels::smartbox::apply(
                    crate::panels::smartbox::examine_target_pick(object),
                    self,
                );
            }
            place::TargetMode::None => {}
        }
    }

    /// `ClientUISystem::SetTargetMode` @0x164940 (§6.23.1): it no-ops on an unchanged
    /// value, clears `m_bLeaveTargetMode`, (un)registers `TargetedUsage` at 2000 — here
    /// [`App::mouse_layers`] reads the mode — and ends in `UpdateCursorState`. There is no
    /// timeout: the `0x7D0` is the map's priority (A·R320, item MK2).
    pub fn set_target_mode(&mut self, mode: place::TargetMode, object: u32) {
        if self.target_mode == mode && self.targeting_object == object {
            return;
        }
        self.target_mode = mode;
        self.targeting_object = object;
        self.leave_target_mode = false;
    }

    /// `ClientUISystem::UseTime`'s target-mode block (`framework.md` §3.11.9 item 3): the
    /// latched leave → the mode 0, `TargetedUsage` unregistered, `UpdateCursorState`; then
    /// the flag 0. No chat line, nothing sent; `ItemHolder::targetingObject` is not its
    /// field (item MK2).
    pub fn client_ui_use_time(&mut self) {
        if std::mem::take(&mut self.leave_target_mode)
            && self.target_mode != place::TargetMode::None
        {
            self.target_mode = place::TargetMode::None;
        }
        // Item LO4 — §3.22.5.1 caller (e): the idle log-off arm.
        // [DERIVED — §3.22.5.1 (item LO4): its place in `ClientUISystem::UseTime` after the
        // target-mode leave is not stated.]
        self.idle_log_off_tick();
    }

    /// `ItemHolder::TargetAcquired(target)` @0x188EF0 (§6.23.4). `targetingObject` is
    /// cleared FIRST — it is consumed even if everything below refuses.
    pub fn target_acquired(&mut self, target: u32) {
        let source = self.targeting_object;
        self.targeting_object = 0;
        if source == 0 {
            return;
        }
        // PlayerOption `0x1A` off in a module that has not arrived: no item can be targeted
        // before the login `0x0013` carries it.
        let craft_dialog = self
            .session
            .player_description()
            .and_then(|d| crate::panels::player_option_value(&d.module, 0x1A))
            .unwrap_or(false);
        let step = {
            let types: HashMap<u32, u32> = self
                .session
                .objects()
                .map(|o| (o.gid.0, o.object_type))
                .collect();
            let item_type = move |id: u32| types.get(&id).copied().unwrap_or(0);
            // `tradeState` through the ONE reader (`App::trade_state_of`, its ledger row) — item
            // TR1 (this was a `0` stub while no trade could open).
            let trades: HashMap<u32, u32> = self
                .session
                .inventory()
                .objects()
                .map(|n| (n.id, self.trade_state_of(n.id)))
                .collect();
            let trade_state = move |id: u32| trades.get(&id).copied().unwrap_or(0);
            let hook = |_: u32| place::Hook::default();
            // The `_wcid` identity, for real. It used to be stubbed `false` on this
            // path because nothing here merged; §3.14.5b's ammo arm (A·R80) now reads
            // it -- a stub answers "different class" and swaps the quiver retail
            // refuses to swap.
            let wcids: HashMap<u32, u32> =
                self.session.objects().map(|o| (o.gid.0, o.wcid)).collect();
            let same_kind = move |a: u32, b: u32| match (wcids.get(&a), wcids.get(&b)) {
                (Some(&x), Some(&y)) => x != 0 && x == y,
                _ => false,
            };
            let ctx = self.place_ctx(&item_type, &trade_state, &hook, &same_kind);
            // `PlayerModule::UseCraftSuccessDialog` (PlayerOption `0x1A`, `panels.md` §6.23.4
            // step 4: off → the salvage confirmation; the Character page's row 13) — read
            // from the module the option page writes (item OP1).
            place::target_acquired(&ctx, source, target, craft_dialog)
        };
        let src_name = self.object_name(source);
        let tgt_name = self.object_name(target);
        match step {
            place::TargetStep::Gate(place::TargetGate::Silent) => {}
            place::TargetStep::Gate(place::TargetGate::Refused {
                message,
                source: a,
                target: b,
            }) => {
                let line = match b {
                    Some(b) => self.fill_refusal2(message, a, b),
                    None => self.fill_refusal(message, a),
                };
                self.last_refusal = Some((message, a));
                self.use_line(&line, USE_LINE_TYPE);
            }
            place::TargetStep::Gate(place::TargetGate::Ok { .. }) => {}
            // §6.23.4 step 3 / §6.23.7 row 11: the one use-path line at type 0 — the
            // chat windows, never the spew box.
            place::TargetStep::Retained => {
                self.use_line(place::MANA_STONE_RETAINED, 0);
            }
            place::TargetStep::Confirm(what) => {
                let text = match what {
                    place::TargetConfirm::ManaStone => {
                        format!("Drain the mana of {tgt_name} into {src_name}?")
                    }
                    place::TargetConfirm::Salvage => {
                        format!("Salvage {tgt_name} with {src_name}?")
                    }
                };
                self.raise_use_confirmation(text, PendingUse::WithTarget { source, target });
            }
            place::TargetStep::Send { on_creature, tail } => {
                // §6.23.5's narration is the success path's only output; the `0x0035`
                // is the caller's.
                let joiner = if on_creature { "on" } else { "with the" };
                self.use_line(
                    &format!("Using the {src_name} {joiner} {tgt_name}"),
                    USE_LINE_TYPE,
                );
                // Step 5: `0x0035`, `IncrementBusyCount` (the use arm of
                // `Session::send_item_action`), then `UsingItem(source, 1, 0)` — the tail item
                // USE3 built for the selection path, applied after the send (item PICK2).
                self.send_use_with_target(source, target);
                self.apply_use_outcome(source, tail);
            }
        }
    }

    /// `ItemHolder::UseObject(object, use_selection, suppress_classification)`
    /// @0x188A80 — §3.15.2's forwarding gate and §3.15.3's ladder, routed.
    ///
    /// Two specs meet here and a client needs both:
    ///
    /// - `world/inventory.md` **§3.15.1/§3.15.2** is the LOCAL answer: the four gates
    ///   of `DetermineUseResult`'s preamble, whose fallthrough is code **2**, then the
    ///   classify block. `UseObject` forwards codes **2…7** into `UsingItem`, so codes
    ///   2/3/4 run a §3.14 resolver — **using a wieldable EQUIPS it** and **using
    ///   something you are already wielding STOWS it**, which is retail's unequip and
    ///   was the A1 board's defect 18. Code 8 is deliberately NOT forwarded.
    /// - `net/messages-outbound.md` **§3.8.5** is the message: `0x0036 Use{object}`,
    ///   or `0x0035 UseWithTarget{source, target}`.
    ///
    /// **The forwarded codes do NOT emit their `0x0036` — §3.15.2a says so outright.**
    /// `UseObject`'s forward arm is eleven instructions ending in `RET`; it contains no
    /// send, and the function's two senders are called from code the arm never reaches.
    /// So on codes 2…7 the local answer is the whole answer.
    ///
    /// **Code 8 is the exception, and it goes the other way (§3.15.2, CORRECTED by
    /// A·R80).** It is outside the 2…7 gate, so it falls into §3.15.3's ladder and
    /// reaches step 7 — which sends the `0x0036` **and then** calls `UsingItem`, whose
    /// jump-table entry for 8 is `AutoWield(item, SLOT_SIDE_LEFT, …)`. A useable
    /// `BF_WIELD_LEFT` item is used *and* wielded left in one gesture. It replaces
    /// nothing; it rides after the Use.
    ///
    /// The send gate is `Session`'s, exactly as `messages-inbound.md` §3.8.4 describes
    /// it: `Use` and `UseWithTarget` *check* the gate but never arm it, so a use never
    /// blocks a later item action.
    pub fn use_object(&mut self, object: u32) {
        self.use_object_with(object, None)
    }

    /// **Item SX2 — every line of the use path, through the ONE funnel** (`ui/panels.md`
    /// §6.23.7): `UseObject`'s and `TargetCompatibleWithObject`'s sinks push `0x1A` before
    /// `SendNotice_DisplayStringInfo` → `AddTextToScroll(text, 0x1A, 1, 0)` — the spew box
    /// (§6.32); the mana stone's *"Retained"* is a narrow type-0 `AddTextToScroll`. The
    /// harness line is kept beside it for the probes that read it.
    pub fn use_line(&mut self, text: &str, chat_type: u32) {
        self.harness_lines.push(format!("{text}\n"));
        self.add_text_to_scroll(text, chat_type, 0);
    }

    /// `world/inventory.md` §3.15.3 item 8 (A·R280), in order: the player → no line;
    /// `BF_DOOR` → the door line; attackable while `NONCOMBAT` → the dove line; attackable
    /// in any other mode → no line; anything else → *"The %s cannot be used"*.
    fn not_useable_line(&self, object: u32) -> Option<&'static str> {
        if Some(object) == self.session.player_id().map(|i| i.0) {
            return None;
        }
        let bitfield = self
            .session
            .inventory()
            .get(object)
            .map_or(0, |_| self.session.object_bitfield(object));
        if bitfield & crate::doors::BF_DOOR != 0 {
            return Some(place::USE_DOOR_THAT_WAY);
        }
        if self.well_facts(object).is_some_and(|f| f.attackable) {
            let peace = self.session.combat().combat_mode() == ac_combat::CombatMode::NonCombat;
            return peace.then_some(place::USE_DOVE_FIRST);
        }
        Some(place::CANNOT_USE)
    }

    /// `UseObject(source, use_selection = 1)` with a selection (§3.15.3 item 6, A·R280 /
    /// A·R483): `TargetCompatibleWithObject(selection, source, quiet 0, narrate 1)` — a
    /// refusal line, or the *"Using the %s on / with the %s"* narration — then `0x0035`,
    /// `IncrementBusyCount` (the use arm of `Session::send_item_action`) and §3.15.2a's
    /// shared tail `UsingItem(source, 1, arg3)`: `tail` is its answer, applied after the
    /// send (the post-switch steps; a code-8 targeted item wields left) — item USE3.
    fn use_with_selection(&mut self, source: u32, target: u32, tail: place::UseOutcome) {
        let gate =
            self.hover_state(|ctx| place::target_compatible_with_object(ctx, target, source));
        match gate {
            place::TargetGate::Silent => {}
            place::TargetGate::Refused {
                message,
                source: a,
                target: b,
            } => {
                let line = match b {
                    Some(b) => self.fill_refusal2(message, a, b),
                    None => self.fill_refusal(message, a),
                };
                self.last_refusal = Some((message, a));
                self.use_line(&line, USE_LINE_TYPE);
            }
            place::TargetGate::Ok { on_creature } => {
                let joiner = if on_creature { "on" } else { "with the" };
                let line = format!(
                    "Using the {} {joiner} {}",
                    self.object_name(source),
                    self.object_name(target)
                );
                self.use_line(&line, USE_LINE_TYPE);
                self.send_use_with_target(source, target);
                self.apply_use_outcome(source, tail);
            }
        }
    }

    /// `UseObject` with `use_selection = 1` — §6.21's `SelectionUseSelected`. With a
    /// selection in hand the target mode is skipped entirely and the `0x0035` goes out
    /// on the spot (§6.23.1).
    pub fn use_object_with(&mut self, object: u32, selection: Option<u32>) {
        let name = self.object_name(object);
        // PlayerOption `0x2D` (no module yet: nothing can be used before the login `0x0013`).
        let confirm_volatile_rare = self
            .session
            .player_description()
            .and_then(|d| crate::panels::player_option_value(&d.module, 0x2D))
            .unwrap_or(false);
        // Step 2 — `IsPlayerReadyToMakeInventoryRequest(0)` asked of the session's real gate
        // state (`Session::inventory_request_gate`: `prevRequest ≠ IR_NONE` first, then
        // `attackInProgress`), carrying the line the GATE prints for a refusal — §3.8.10's
        // two, chosen in its order — item USE3.
        let not_ready = self
            .session
            .inventory_request_gate()
            .err()
            .map(|e| match e {
                crate::ItemGateError::AttackInProgress => place::refusal::WHILE_ATTACKING,
                _ => place::refusal::ONE_AT_A_TIME,
            });
        // Step 3 — `ClientUISystem::vendorID` (`+0x20`): the session's `VendorModel::vendor`,
        // stored by every `0x0062` (`Handle_VendorInfo`), cleared by `Session::close_vendor`
        // (the window's hide — `CloseVendor`, `SetGroundObject`'s close) and the end-of-session
        // reset. 0 when no vendor is open — item USE3.
        let open_vendor = self.session.vendor_model().vendor().unwrap_or(0);
        let (step, outcome_code, clock) = {
            let types: HashMap<u32, u32> = self
                .session
                .objects()
                .map(|o| (o.gid.0, o.object_type))
                .collect();
            let item_type = move |id: u32| types.get(&id).copied().unwrap_or(0);
            // `tradeState` through the ONE reader (`App::trade_state_of`, its ledger row) — item
            // TR1 (this was a `0` stub while no trade could open).
            let trades: HashMap<u32, u32> = self
                .session
                .inventory()
                .objects()
                .map(|n| (n.id, self.trade_state_of(n.id)))
                .collect();
            let trade_state = move |id: u32| trades.get(&id).copied().unwrap_or(0);
            let hook = |_: u32| place::Hook::default();
            // The `_wcid` identity, for real. It used to be stubbed `false` on this
            // path because nothing here merged; §3.14.5b's ammo arm (A·R80) now reads
            // it -- a stub answers "different class" and swaps the quiver retail
            // refuses to swap.
            let wcids: HashMap<u32, u32> =
                self.session.objects().map(|o| (o.gid.0, o.wcid)).collect();
            let same_kind = move |a: u32, b: u32| match (wcids.get(&a), wcids.get(&b)) {
                (Some(&x), Some(&y)) => x != 0 && x == y,
                _ => false,
            };
            let ctx = self.place_ctx(&item_type, &trade_state, &hook, &same_kind);
            let gate = place::UseGate {
                // Step 1 — the 0.2 s floor is `ItemHolder::UseObject`'s (`messages-outbound.md`
                // §3.8.10, on top of the send gate; `world/inventory.md` §3.15.3 step 1), kept by
                // ONE owner: `App::use_clock` (`m_timeLastUsed`), read and stamped inside
                // `place::use_object` against this call's `Timer::cur_time` — item USE2.
                cur_time: self.now(),
                // Steps 2 and 3 — fed above (item USE3).
                not_ready,
                open_vendor,
                selection,
                // `PlayerModule::ConfirmVolatileRareUse` (PlayerOption `0x2D`, `world/inventory.md`
                // §3.15.3 step 7; the Character page's row 14) — item OP1.
                confirm_volatile_rare,
            };
            // `ctx` borrows `self`; the clock is copied through the call and written back —
            // the field stays the one owner.
            let mut clock = self.use_clock;
            let step = place::use_object(&ctx, object, &gate, &mut clock, false);
            let code = place::determine_use_result(&ctx, object).code();
            (step, code, clock)
        };
        self.use_clock = clock;
        self.last_use_object = Some((object, outcome_code));
        match step {
            place::UseStep::Classified(outcome) => self.apply_use_outcome(object, outcome),
            place::UseStep::Dropped(why) => self.log(&format!("use {name}: {why}")),
            // Step 2 — the GATE's own line at `0x1A` (its sink, §3.8.10); `UseObject` adds no
            // line, sends nothing; the step-1 stamp stands.
            place::UseStep::NotReady(line) => {
                self.log(&format!("use {name}: not ready — the gate's own line"));
                self.use_line(line, USE_LINE_TYPE);
            }
            place::UseStep::Refused { message, subject } => {
                let line = self.fill_refusal(message, subject);
                self.last_refusal = Some((message, subject));
                self.use_line(&line, USE_LINE_TYPE);
            }
            place::UseStep::EnterTargetMode => {
                // §6.23.1's ONE setter, and the line it prints (§6.23.7 row 4).
                self.set_target_mode(place::TargetMode::UseTarget, object);
                self.use_line(&format!("Choose a target for the {name}"), USE_LINE_TYPE);
            }
            // `use_selection = 1` with a selection (§3.15.3 item 6, A·R280 / A·R483): the
            // §6.23.5 gate — its refusals and its narration — then `0x0035`,
            // `IncrementBusyCount` and the `UsingItem(object, 1, arg3)` tail.
            place::UseStep::UseWithTarget { target, tail } => {
                self.use_with_selection(object, target, tail);
            }
            place::UseStep::Confirm(what) => {
                let text = match what {
                    place::UseConfirm::PkAltar | place::UseConfirm::NpkAltar => {
                        format!("Use the {name}?")
                    }
                    place::UseConfirm::VolatileRare => {
                        format!("Really use the {name}? It will be consumed.")
                    }
                };
                self.raise_use_confirmation(text, PendingUse::Plain(object));
            }
            place::UseStep::Send(outcome) => {
                // §3.15.3 step 7 is a TRIPLE: the `0x0036`, `IncrementBusyCount` (the use
                // arm of `Session::send_item_action`, decremented by `0x01C7`), then
                // `UsingItem(object, 1, arg3)`. The last is why double-clicking a pack
                // opens it — a useable container classifies code 1 and reaches the send
                // rung, and §3.15's post-switch actions run "regardless of the code".
                self.send_use(object);
                self.apply_use_outcome(object, outcome);
                // …then `UseObject`'s `0x1A` line (A·R276, item LT2): "Approaching %s"
                // for a creature, else "Using the %s" — the spew box shows it.
                let creature = self
                    .session
                    .objects()
                    .find(|o| o.gid.0 == object)
                    .is_some_and(|o| o.object_type & 0x10 != 0);
                let line = if creature {
                    format!("Approaching {name}")
                } else {
                    format!("Using the {name}")
                };
                self.use_line(&line, USE_LINE_TYPE);
            }
            place::UseStep::NotUseable(outcome) => {
                // §3.15.3 step 8: `UsingItem(object, 0, arg3)` — which is how a
                // `BF_WIELD_LEFT` item reaches its off-hand wield at all — and then a
                // refusal naming the object.
                self.apply_use_outcome(object, outcome);
                // §3.15.3 item 8's five arms (A·R280), every line `0x1A`.
                if let Some(message) = self.not_useable_line(object) {
                    let line = self.fill_refusal(message, object);
                    self.use_line(&line, USE_LINE_TYPE);
                }
            }
        }
    }

    /// `CPlayerSystem::UsingItem`'s answer, applied: the §3.14 plan, the three local
    /// notices, and §3.15's two post-switch actions.
    pub fn apply_use_outcome(&mut self, object: u32, outcome: place::UseOutcome) {
        let name = self.object_name(object);
        let code = outcome.code;
        // §3.15's two post-switch actions. The first is LOCAL: `mOpenContainerID`
        // ([`App::open_contained_container`]). The second is
        // `ItemHolder::AttemptSetGroundObject` — `SetGroundObject(id, 1)` at the request
        // (item LT1, [`App::attempt_set_ground_object`]).
        if let Some(pack) = outcome.open_pack {
            self.open_contained_container(pack);
        }
        if let Some(g) = outcome.set_ground {
            self.attempt_set_ground_object(g);
        }
        match outcome.notice {
            // Code 5 — `AttemptToOpenTradeNegotiations`: `CM_Trade`'s band, gated on
            // peace mode, and the M11 trade model owns the send.
            Some(place::UseNotice::OpenTrade(p)) => {
                // `ClientTradeSystem::AttemptToOpenTradeNegotiations` (item TR1).
                self.trade_attempt_open(p);
                return;
            }
            // Code 6 — `SendNotice_OpenSalvagePanel(tool)` → `gmSalvageUI::OpenSalvagePanel`
            // (`panels.md` §6.34.1, item SV1): local, nothing on the wire.
            Some(place::UseNotice::OpenSalvagePanel(i)) => {
                self.log(&format!("use {name}: §3.15 code 6 — OpenSalvagePanel"));
                self.salvage_open(i);
                return;
            }
            // Code 7 — `CM_Game::SendNotice_BeginGame(item)` → `gmUIElement_MiniGameIndicator`
            // state 1 (`panels.md` §6.12): the lamp lights HERE, before any round trip (item
            // USE2). Local; nothing on the wire from this arm.
            Some(place::UseNotice::BeginGame(i)) => {
                self.minigame_begin_game(i);
                return;
            }
            None => {}
        }
        if outcome.plan.is_empty() {
            return;
        }
        let drag = ItemDrag {
            object,
            from_element: 0,
            from_cell: 0,
            press: (0, 0),
            icon: bind::drop::DragIcon {
                object,
                ..Default::default()
            },
            grab: (0, 0),
            cell: (0, 0),
            active: false,
            from_well: None,
        };
        self.log(&format!("use {name}: §3.15 code {}", code.code()));
        let sent = self.apply_plan(outcome.plan, &drag);
        // A forwarded code sends a §3.14 gesture, never a use — so `last_use_sent`
        // stays empty and `last_use_action` is where the gate looks. Defect 18's
        // observable is exactly this: press 2 must produce a `PutItemInContainer`
        // and NOT a `0x0036`.
        self.last_use_action = sent;
    }

    /// §3.15.3 step 7's / §6.23.4's confirmation, through the same §4.2 factory the
    /// logout dialog uses. One at a time, like `m_logoutContext`.
    pub fn raise_use_confirmation(&mut self, text: String, pending: PendingUse) {
        if self.use_confirm.is_some() {
            return;
        }
        let req =
            ac_ui::dialog::DialogRequest::confirmation(text).queued_on(ac_ui::dialog::NON_QUEUED);
        match self.make_dialog(req) {
            Ok(ctx) => {
                self.use_confirm = Some((ctx, pending));
                self.ui.fit_dialog(&mut self.dialogs, ctx);
            }
            Err(e) => self.log(&format!("use confirmation: {e:?}")),
        }
    }

    /// A right click in the 3D view **selects what it picked and then examines it**
    /// (`panels.md` §6.24.5, A·R187) — including the player himself, which is defect 20's
    /// other half.
    ///
    /// Reported 2026-09-16: retail selects and targets with both left and right click, and the
    /// right click adds the appraisal. Until EX3 this body ran the examine alone, so a
    /// right-click left the name line, the radar mark, the vitals and the action band on
    /// whatever was selected before. The select is not a second step here: it is
    /// [`crate::panels::smartbox::answer`]'s, the same body the left click and every other
    /// pointer surface run, and it is ordered by the same [`crate::panels::smartbox::apply`].
    ///
    /// Over nothing the answer is `Pointer::Nothing`: the ground does not clear the
    /// selection and does not enter examine target mode.
    pub fn right_click_world(&mut self) {
        self.world_pick(crate::partlight::sr::EXAMINE);
    }

    /// Left click in the 3D view: select the picked object — or, in a target mode,
    /// COMPLETE it on that object (§6.23.3's
    /// `UIElement_SmartBoxWrapper::HandleTargetedUseLeftClick`, the fourth of the
    /// six surfaces).
    pub fn click_select(&mut self) {
        let reason = if self.target_mode != place::TargetMode::None {
            crate::partlight::sr::TARGETED_USE
        } else {
            crate::partlight::sr::SELECT
        };
        self.world_pick(reason);
    }

    /// **Item PICK1 — a press's arm** (`panels.md` §6.24.1): the three press arms
    /// ([`App::click_select`], [`App::right_click_world`], [`App::dbl_click_world`]) are
    /// nothing but the reason they arm, and this is that arm — the ladder's guard and
    /// `FindObject` ([`App::arm_world_pick`]); an `sr_TargetedUse` arm latches the live
    /// `targetMode` beside it (A·R320). The answer arrives one world draw later (§6.24.3) and
    /// reaches [`App::world_pick_answered`] through the one handler.
    pub fn world_pick(&mut self, reason: u32) {
        let pending = self.smartbox_pick.reason;
        if reason == crate::partlight::sr::TARGETED_USE && pending < reason {
            self.smartbox_pick.latched_mode = Some(self.target_mode);
        }
        if self.arm_world_pick(reason) {
            return;
        }
        // Item AP3: a press that armed nothing is logged with its reason and cursor.
        let (x, y) = self.cursor;
        let why = if pending >= reason {
            format!("a pending pick of reason {pending} outranks it (§6.24.1's guard)")
        } else {
            "the cursor is outside the 3-D viewport (§3.9.1)".to_string()
        };
        self.log(&format!(
            "world pick (reason {reason}) at ({x:.0}, {y:.0}): not armed — {why}"
        ));
    }

    /// **`UIElement_SmartBoxWrapper::RecvNotice_SmartBoxObjectFound` for the 3D view —
    /// one body, every reason** (`panels.md` §6.24.4 steps 1–4, §6.24.5 over them).
    ///
    /// Until item EX4 the wrapper's arms were three separate bodies that each re-stated
    /// the pick, the blink and the answer, and the one that did not exist was the
    /// `sr_Use` arm. Retail has **one** handler, reached by every arming site, and the
    /// order of its steps is the whole subject of §6.24.4/§6.24.5 — so it is one body
    /// here too, and the three arms ([`App::click_select`], [`App::right_click_world`],
    /// [`App::dbl_click_world`]) are now nothing but the reason they arm.
    ///
    /// In the handler's own order:
    ///
    /// 1. the pick's answer, carrying step 1's acceptance filter (a drawn object the client
    ///    holds no weenie for answers `None`, exactly as a miss does — the reject rung's
    ///    `id 0`) — **item PICK1:** steps 1–2 run in [`App::smartbox_object_found`] before
    ///    this body, on the answer the world draw read back; `raw` is that answer, `id` the
    ///    same after the filter;
    /// 2. **step 2, the blink** ([`App::smartbox_found`]) — on EVERY answer, and not
    ///    ordered against step 3;
    /// 3. **step 3, the selection**, through [`crate::panels::smartbox::apply`] — the one
    ///    body that orders select-then-examine, shared with the item list, the paperdoll
    ///    and the examine-target pick;
    /// 4. **step 4, the dispatch by reason**: `sr_TargetedUse` completes the target mode
    ///    and writes no selection, `sr_Examine`'s examine is `apply`'s second half, and
    ///    `sr_Use` is [`crate::panels::smartbox::use_rung`].
    ///
    /// **A click on empty world does NOT clear the selection** (§6.24.5's "over
    /// nothing"): the handler's NON-ZERO test jumps past the select call, and that test
    /// reads no reason — it is as true of the left click as of the right.
    pub fn world_pick_answered(&mut self, reason: u32, raw: u32, id: Option<u32>) {
        let best = id.map(|g| (g, self.object_name(g)));
        if best.is_none() {
            self.log_world_pick_miss(reason, raw);
        }
        let picked = best.as_ref().map(|(g, _)| *g);
        let answer = crate::panels::smartbox::answer(reason, picked.unwrap_or(0));
        if let crate::panels::smartbox::Dispatch::TargetedUse(object) = answer.dispatch {
            // `sr_TargetedUse` is one of step 3's two exclusions, so this arm writes no
            // selection (§6.24.4 step 3). The mode is the one the press latched (A·R320), and
            // the latch is zeroed on every answer. `HandleTargetedUseLeftClick(0, latched mode)`
            // does nothing (§6.24.3.1, A·R490, item CURSOR2); the mode still ends, through the
            // press's deferred leave.
            let mode = self
                .smartbox_pick
                .latched_mode
                .take()
                .unwrap_or(self.target_mode);
            if object != 0 {
                self.execute_target_mode_for_item_in(object, mode);
            }
            return;
        }
        if let Some((gid, name)) = &best {
            let current = self.selected.as_ref().map_or(0, |(g, _)| *g);
            if crate::panels::smartbox::selection_changes(current, *gid) {
                self.log(&format!("selected: {name} ({gid:#010x})"));
            }
        }
        // Step 3 (and `sr_Examine`'s half of step 4).
        crate::panels::smartbox::apply(answer.pointer, self);
        // Step 4's `sr_Use` rung — `NotUse` for every other reason, so this is not an
        // arm on the double-click's path only: it is the rung, asked once.
        let rung = crate::panels::smartbox::use_rung(answer, |id| self.wielded_by_player(id));
        match rung {
            crate::panels::smartbox::UseRung::NotUse => {}
            // A miss: the `sr_Use` rung sits inside step 2's NON-ZERO branch, so an id 0 uses
            // nothing (§6.24.4 step 3's PRECISION, A·R490, item CURSOR2).
            crate::panels::smartbox::UseRung::Missed => {
                self.log("double-click on nothing: nothing used (§6.24.4 step 3, A·R490)")
            }
            // §6.24.4: *"unless the object's `_wielderID` is the player, in which case the
            // double-click is dropped"* — which is why you cannot double-click your own
            // drawn weapon out of your hand from the 3D view, while §3.15.1 gate 3 happily
            // unequips the same item from an inventory cell.
            crate::panels::smartbox::UseRung::WieldedByPlayer(id) => self.log(&format!(
                "double-click on {}: dropped — you are wielding it (§6.24.4 step 4's sr_Use rung)",
                self.object_name(id)
            )),
            crate::panels::smartbox::UseRung::Use(id) => self.use_object(id),
        }
    }

    /// **Item AP3** — a world click whose pick answered nothing, logged with its reason
    /// and cursor, and WHICH zero it was: no drawn mesh under the ray (§3.9.6's 0), or a
    /// drawn object the client holds no weenie for (§6.24.4 step 1's reject); a press
    /// outside the 3-D viewport arms nothing and is logged by [`App::world_pick`]. Until AP3
    /// a miss wrote nothing, so a click that went nowhere could not be told from a click that
    /// never fired. Once per click.
    fn log_world_pick_miss(&mut self, reason: u32, raw: u32) {
        let (x, y) = self.cursor;
        let why = if raw != 0 {
            format!("the ray met {raw:#010x}, which has no weenie (§6.24.4 step 1)")
        } else {
            "the ray met no drawn mesh (§3.9.6's 0)".to_string()
        };
        self.log(&format!(
            "world pick (reason {reason}) at ({x:.0}, {y:.0}): nothing — {why}"
        ));
    }

    /// **`UIElement_SmartBoxWrapper::MouseDown` (`panels.md` §6.24.1) — the 3D view's
    /// press, and both of its arms.** The action is the **raw** one the press matched
    /// (`ac_ui::input::Mouse::started_action`), which is what the `0x1C` carries:
    ///
    /// | action | guard | reason it arms |
    /// |---|---|---|
    /// | **7** `SelectLeft` | `< 2` | `sr_TargetedUse` if a target mode is live, else `sr_Select` |
    /// | **10** `SelectDblLeft` | `< 4` | **`sr_Use`** |
    ///
    /// Item EX4's whole missing link was that this body did not exist: the world's press
    /// went straight to [`App::click_select`] for **every** left press, so the second
    /// press of a double-click armed `sr_Select` where retail arms `sr_Use`, and nothing
    /// in this client ever reached `UseObject` from a pointer gesture in the 3D view. The
    /// raw `SelectDblLeft` was produced correctly all along (`framework.md` §3.12.1's
    /// band, `best_match`'s `MouseDblClick` row) and reached `handle_notices` as a
    /// `Notice::Down` on the gameplay root — where [`App::on_dbl_click`] answers item
    /// cells only and so returned false. Reported 2026-09-17: double-clicking to
    /// interact with anything that should take a double-click did nothing — doors, chests,
    /// NPCs.
    ///
    /// The table itself is [`crate::panels::smartbox::world_press_reason`] — including
    /// what it does NOT model and why (the `< 2` / `< 4` guards).
    pub fn world_press(&mut self, action: u32) {
        let live = self.target_mode != place::TargetMode::None;
        if let Some(reason) = crate::panels::smartbox::world_press_reason(action, live) {
            self.world_pick(reason);
        }
    }

    /// **A double-click in the 3D view Uses what it picked** — §6.24.1's action-10 row
    /// named, for the readers and the probes that want the gesture rather than the reason.
    /// The body is [`App::world_pick`]'s, with `sr_Use` as the reason.
    pub fn dbl_click_world(&mut self) {
        self.world_pick(crate::partlight::sr::USE);
    }

    /// `_wielderID == SmartBox::player_id` for one object — §6.24.4 step 4's `sr_Use`
    /// refusal, and nothing else. It is deliberately NOT §3.15.1 gate 3's test, which
    /// asks whether *nobody else* wields it (`0` or the player) and is the reason a
    /// wielded item classifies to the stow code 2; this one is true only of the player's
    /// own hands, so a stranger's drawn sword picked in the 3D view is not dropped.
    pub fn wielded_by_player(&self, object: u32) -> bool {
        let Some(me) = self.session.player_id().map(|i| i.0).filter(|&i| i != 0) else {
            return false;
        };
        self.session
            .inventory()
            .get(object)
            .is_some_and(|n| n.weenie.wielder_id == me)
    }

    /// The input action `SelectionSelf 0x1000002A` — the whole case, `panels.md`
    /// §6.21.1's correction note (A·R459), three arms on `targetMode`:
    ///
    /// - `USE_TARGET`: `SetTargetMode(NONE)`, then `TargetAcquired(playerID)`; the
    ///   selection is untouched (§6.23.3 — `TargetAcquired` reads the static
    ///   `targetingObject`, not the mode, so clearing first is harmless);
    /// - `EXAMINE`: `SetSelectedObject(playerID, 0)`, `SetTargetMode(NONE)`, then
    ///   `ExamineObject(playerID)` — the player is appraised;
    /// - anything else (`NONE`, `USE`): `SetSelectedObject(playerID, 0)` only; a
    ///   pending `USE` mode survives.
    ///
    /// **It never deselects** — no arm writes 0 to the selection.
    pub fn selection_self(&mut self) {
        let Some(me) = self.session.player_id().map(|i| i.0) else {
            return;
        };
        match self.target_mode {
            place::TargetMode::UseTarget => {
                self.selection_self_end_mode();
                self.target_acquired(me);
            }
            place::TargetMode::Examine => {
                self.set_selected(Some(me));
                self.selection_self_end_mode();
                self.examine_object(me);
            }
            _ => self.set_selected(Some(me)),
        }
    }

    /// `SetTargetMode(NONE)` as `SelectionSelf` calls it — the field and the flag;
    /// `targetingObject` stays for `TargetAcquired`, which reads it (§6.23.3).
    fn selection_self_end_mode(&mut self) {
        self.target_mode = place::TargetMode::None;
        self.leave_target_mode = false;
    }

    /// `ClientUISystem::UseObject(0)` @0x1649B0 — the **UseSelection** input action
    /// `0x10000025`, which is the toolbar's Use button and the `U` key. §6.23.1's
    /// first table row is the whole body, both arms:
    ///
    /// - **with a selection**: `ItemHolder::UseObject(selectedID, 0, 0)` — the
    ///   third-column note reads `0, 0`, so `use_selection` is **0** and the object
    ///   is the selection itself. A target-useable selection therefore enters
    ///   `TARGET_MODE_USE_TARGET` and asks for a target like any other use;
    /// - **with none**: `SetTargetMode(TARGET_MODE_USE)`, the mode whose completion
    ///   (§6.23.3) runs `UseObject` on whatever the next click names.
    ///
    /// **This used to pass `use_selection = 1` with the selection as its own
    /// target** — board defect 63, and it is where BOTH of that row's faults came
    /// from. `use_selection = 1` is the arm that skips the mode and sends
    /// `0x0035 UseWithTarget {item, selectedID}` on the spot; §6.23.1 names exactly
    /// one caller for it and in that caller `item` is not `selectedID`, so using the
    /// selection as its own target is not a reading of any sentence in §6.23. It
    /// sent `{kit, kit}`, which §6.23.5 row 7 refuses as *"Cannot use the %s with the
    /// %s"* — the kit named twice — and because that arm is not a completion surface
    /// it never touched `targetMode`, so a mode armed earlier stayed armed across
    /// every repeat. One body, both symptoms: *the mode is not cleared* and *the
    /// resolved target is the item itself*.
    pub fn use_selected(&mut self) {
        let Some((gid, _)) = self.selected.clone() else {
            // §6.23.1 row 1: fired with no selection, this IS the mode's setter.
            self.set_target_mode(place::TargetMode::Use, 0);
            // Ours, not retail's: §6.23.1 gives this arm a mode and no sentence,
            // and the visible answer in retail is the §6.23.2 cursor changing.
            self.log("target mode: USE — click what you want to use");
            return;
        };
        self.use_object_with(gid, None);
    }

    /// **`gmRadarUI::ListenToElementMessage`'s `0x19` arm** (`panels.md` §6.9.7) — a
    /// click on the radar SELECTS the blip under the cursor.
    ///
    /// Reported 2026-09-17: no targeting through the radar/compass. A·R190 closed the gap:
    /// the class overrides **no** pointer virtual and receives the framework's ordinary
    /// **click** message, which is why §6.9's census had no handler in it.
    ///
    /// The whole body, and it is short because retail's is:
    ///
    /// 1. the gate is `info->element == this` — so the arm is the RADAR's, and a click on
    ///    the LockUI button `0x10000619` (a separate element, §6.9.7's second row) can
    ///    never select. The face art and the four compass tokens are propertyless Fields
    ///    and pass their clicks *down* to the radar, so **the compass is not a second
    ///    surface**: a click on the ring or on a token glyph arrives here;
    /// 2. it spends [`App::radar_under_mouse`] — the latch the blip layer's own draw
    ///    wrote (`App::update_radar_under_mouse`), not a hit test run now;
    /// 3. the select is `smartbox::radar_click`'s `Pointer::Select`, applied through the
    ///    same [`crate::panels::smartbox::apply`] every other pointer surface uses — so
    ///    `set_selected`'s `force = 0` early-out, `SelectionChanged`, the name line, the
    ///    radar's own selection box, the 3D indicator and §6.25.2's re-appraise all
    ///    follow for free. **No examine and no use**: the radar is the one pointer
    ///    surface in §6.24.5's table that selects and never appraises.
    ///
    /// **No `over` test.** §3.13.2 gates the `0x19` on the action being in the element's
    /// own down set, not on the cursor still being inside it — so a press on the radar
    /// that drags off and releases still selects, on whatever the latch says by then.
    /// Every other surface in this client gates on `over` because §4.4's *Button* click
    /// condition does; the radar is not a Button.
    ///
    /// Returns whether this click was the radar's, so the caller stops.
    pub fn radar_click(&mut self, element: usize) -> bool {
        if self
            .ui
            .gameplay
            .get_element(crate::play::hud::RADAR_ELEMENT)
            != Some(element)
        {
            return false;
        }
        let pointer = crate::panels::smartbox::radar_click(self.radar_under_mouse);
        crate::panels::smartbox::apply(pointer, self);
        true
    }

    /// **`gmRadarUI::ListenToElementMessage`'s OTHER `0x19` row** (`panels.md` §6.9.7):
    /// on `info->idElement == 0x10000619`, the LockUI button, the arm is
    /// `PlayerModule::SetLockUI(!LockUI())` then
    /// `UIElementManager::BroadcastGlobalMessage(0xD, 0)`. The handler tests this row
    /// BEFORE the radar's own (`info->element == this`), so it is asked first.
    ///
    /// - `SetLockUI` writes the option into the local PlayerModule
    ///   (`CharacterOptions2` `0x01000000`, `types/enums.md` §9.4's ordinal `0x33`),
    ///   and LockUI is one of the twenty-one `IsAutoSaveOption` answers, so the flip
    ///   publishes itself as `0x0005 PlayerOptionChanged {0x33, value}` *instead of*
    ///   dirtying the module for the bulk `0x01A1` (`messages-outbound.md` §3.20,
    ///   §3.13.7);
    /// - global message `0xD` is *"LockUI changed"* (`framework.md` §4.1), answered by
    ///   the windows' `UpdateLockedStatus` (§5.3.2) — [`crate::play::hud::UiEnv::set_lock_ui`],
    ///   which reads the value just written.
    ///
    /// The button is an engine Button, so its click is §4.4's (released `over` it).
    /// Returns whether the click was the button's, so the caller stops.
    pub fn radar_lock_ui_click(&mut self, element: usize, over: bool) -> bool {
        if self
            .ui
            .gameplay
            .get_element(crate::play::hud::LOCK_UI_BUTTON)
            != Some(element)
        {
            return false;
        }
        if !over {
            return true;
        }
        self.toggle_lock_ui();
        true
    }

    /// `SetLockUI(!LockUI())` — the radar button's body (§6.9.7, item LG3) and
    /// `@lockui`'s (`ui/chat.md` §2 row 106), through the one `SetOption` path
    /// ([`App::set_option`]): the option flipped, the notice (`UpdateLockedStatus`), and
    /// `0x0005 {0x33, v}` (an auto-save option).
    pub fn toggle_lock_ui(&mut self) {
        let Some(desc) = self.session.player_description() else {
            return;
        };
        let locked = desc.module.options2 & crate::play::hud::OPTIONS2_LOCK_UI != 0;
        self.set_option(crate::play::hud::PLAYER_OPTION_LOCK_UI, !locked);
    }

    /// A right click that landed on the HUD: walk up for an item cell and examine
    /// the object in it (§3.2.1's second trigger). A right click over the 3D view is
    /// [`App::right_click_world`]'s.
    pub fn on_right_click(&mut self, element: usize) {
        let at = (self.cursor.0 as i32, self.cursor.1 as i32);
        // `UIOption_ActionKeyMap`'s `0x19` with 8 on a binding button (`panels.md` §6.33.8).
        if self.keyboard_panel_right_click(element) {
            return;
        }
        // `panels.md` §6.4.2: a spell-bar row's 8 / the endowment's 8 (item SB1).
        if self.spellbar_press(element, ac_ui::input::SELECT_RIGHT) {
            return;
        }
        // `panels.md` §6.4.1: a spellbook row's action 8 selects (item SP1).
        if let Some(spell) = self.spellbook_cell_at(element, at) {
            self.spellbook_row_action(spell, ac_ui::input::SELECT_RIGHT);
        }
        // An item cell's 8 selects and examines on its PRESS (`panels.md` §6.20.7 (a),
        // [`App::item_list_select_press`], item GS2); its click does nothing.
    }

    /// A winit key event — `CInputManager_WIN32::OnMessage` handing `WM_KEYDOWN` / `WM_KEYUP`
    /// to `GenerateKeyboardEvent` ([`App::generate_keyboard_event`]).
    pub fn on_key(&mut self, event: &winit::event::KeyEvent) {
        let down = event.state == ElementState::Pressed;
        let dik = match event.physical_key {
            PhysicalKey::Code(c) => dik_of(c),
            _ => None,
        };
        self.generate_keyboard_event(dik, down, event.repeat, Some(event));
    }

    /// `CInputManager_WIN32::GenerateKeyboardEvent` (`ui/actions.md` §6.2, `framework.md`
    /// §3.11.7 item 1; item KB2): an OS auto-repeat fires nothing; **a release of Print Screen
    /// `0xB7` fires a synthetic press first** (step 4), unconditionally; then the ordinary edge
    /// fires only when the key's recorded state changes (step 5). The key itself comes from
    /// [`dik_of`], which carries step 2's fold (Right Shift → `0x2A`). `event` is `None` for a
    /// synthetic edge: the characters and the text dialog read the winit event, and Print
    /// Screen produces no character.
    pub fn generate_keyboard_event(
        &mut self,
        dik: Option<u16>,
        down: bool,
        repeat: bool,
        event: Option<&winit::event::KeyEvent>,
    ) {
        if !down && !repeat && dik == Some(DIK_SYSRQ) {
            self.held_keys.insert(DIK_SYSRQ);
            self.key_edge(dik, true, true, None);
        }
        // `framework.md` §3.11.1: the meta state moves on every edge, whatever then
        // eats the key; step 5's `GetPreviousControlState` is the same record.
        let changed = match dik {
            Some(d) if down => self.held_keys.insert(d),
            Some(d) => self.held_keys.remove(&d),
            None => true,
        };
        self.key_edge(dik, down, !repeat && changed, event);
    }

    /// One key edge after `GenerateKeyboardEvent`'s filter. `fire` = §3.11.7 item 1's
    /// "fires the event" (not an OS repeat, and the recorded state changed). The text path
    /// still gets the OS repeats through `event`: its characters repeat at the OS rate (item 7).
    fn key_edge(
        &mut self,
        dik: Option<u16>,
        down: bool,
        fire: bool,
        event: Option<&winit::event::KeyEvent>,
    ) {
        // Item LO4 — `FireInputEvent` `+0x2C` stamps `m_ttLastInputEvent` on entry, for every
        // event that reaches it (`messages-outbound.md` §3.22.5.1, A·R423): a fired edge, never
        // the OS auto-repeat `GenerateKeyboardEvent` drops.
        if fire {
            self.last_input_event = self.now();
        }
        // `CInputManager_WIN32::FireInputEvent` offers every event to an armed key-hit
        // handler BEFORE any input map (`panels.md` §6.33.5 step 2, item KB1): the
        // keyboard panel's capture eats every key, both edges.
        if self.kb_capturing() {
            // The OS's auto-repeat is no DirectInput event: eaten, never offered.
            if let (true, Some(d), Some(kb)) = (
                fire,
                dik,
                self.kb_device_index(crate::keynames::DEVICE_KEYBOARD),
            ) {
                let act = if down {
                    ac_ui::keymap::activation::DOWN
                } else {
                    ac_ui::keymap::activation::UP
                };
                self.kb_key_hit(
                    ControlSpec::new(kb, 0, d),
                    act,
                    crate::keynames::DEVICE_KEYBOARD,
                );
            }
            return;
        }
        // The keyboard panel's Save As field (`widgets.md` §4.2.6: its map 9, item KB1).
        // [DERIVED — a synthetic edge (`event` None) skips the text dialog and the focused
        // field's own editing, which read the winit event: Print Screen makes no character and
        // neither shipped KEYMAP binds `0xB7` in maps 7 / 8 / 9 (`ui/actions.md` §6.1).]
        if let Some(ev) = event {
            if self.kb_text_dialog_key(ev) {
                return;
            }
        }
        // `framework.md` §3.11.7 item 2: `DeactivateActionKey` — a key-up ends the held
        // action it started, whatever mode the client is in now (item KR1).
        if !down {
            if let Some(d) = dik {
                self.key_repeat.release(u32::from(d));
            }
        }
        // A focused editable text element's `EatKeyboardInput` (2990) ends the walk,
        // so only the layers above it reach the key map (`framework.md` §3.11.2b) —
        // Tab's `ToggleChatEntry` at 3010 dismisses the chat entry mid-sentence, and a
        // release still ends what its press started.
        let field = self.text_field_focused().is_some();
        if (self.typing || field) && fire {
            if let Some(d) = dik {
                if self.keymap_key(d, down, &ABOVE_TEXT_FOCUS) {
                    return;
                }
            }
        }
        // A focused chat log's map 8 (`widgets.md` §4.5.4 item 14): Ctrl+C / Ctrl+Insert
        // copy its band.
        if down && fire && !self.typing && !field {
            if let Some(d) = dik {
                if self.chat_log_key(d) {
                    return;
                }
            }
        }
        // A focused editable Text swallows the keyboard (`widgets.md` §4.5.4 item 1, map 1
        // `EatKeyboardInput`): the chat entry — `ChatInterface::OnChildAction`'s eight
        // intercepts, then its own editing (`ui/chat.md` §1.2) — or any other field
        // (item ED1, `play::textfield`), through the one route.
        if self.typing || field {
            if !down {
                return;
            }
            if let Some(ev) = event {
                self.edit_control_key(ev);
            }
            return;
        }
        // The live key map (`types/enums.md` §11.6.2) over every layer §3.11.2b says is
        // registered in the world — there is no hardcoded key left. A DirectInput
        // binding is an edge, so the OS's auto-repeat is not an event.
        if fire {
            if let Some(d) = dik {
                // Item EXT1 seam 5: a registered hotkey takes the edge before the keymap.
                if self.ext.hotkey(d, down) {
                    return;
                }
                let layers = self.in_world_layers();
                self.keymap_key(d, down, &layers);
            }
        }
    }
}

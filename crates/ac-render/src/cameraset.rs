//! `render/camera.md` §3.0–§3.8 — retail's camera state machine: the viewer
//! **offset vector**, the six held-key verbs, the four view modes, and the
//! twelve-id `OnAction` dispatch.
//!
//! **Why this exists, and what it replaces.** Until board defect 77 this client
//! had a scalar chase distance and a fixed pitch, and A44 recorded — correctly —
//! that §3.5's constants are *not commensurate* with it, so it consumed the zoom
//! *binding* and left the zoom *law* alone. That note is now spent: **four of the
//! twelve actions are writes to an offset vector and cannot be expressed without
//! one.** `LookDown` sets `(0, −2.0, 0.75)`; map mode `(0, −450, 0.75)`; first
//! person `(0, 0.18, 0)`; and `InHead()` is §3.6's *value test* on that same
//! vector, which is what every mode-dependent arm of §3.5 branches on. A scalar
//! distance has nothing to compare. So the model itself moves here, and with it
//! §3.1's shipped pose — pivot `(0, 0, 1.5)`, offset `(0, −2.75, 0.825)` — whose
//! z of 0.825 is what puts §3.3.1 past its `z <= 0.75` knife-edge into
//! `LOOK_AT_PIVOT` and gives retail its ~16.7° downward pitch.
//!
//! **What is NOT here, said plainly rather than left to be discovered:**
//!
//! * **§3.3's align-to-slope arm** is built (item OP1): the caller pushes the pivot
//!   object's velocity into [`CameraSet::push_velocity`]'s ring on each camera step the
//!   arm runs, and hands the ring's mean and the contact plane to
//!   [`CameraSet::goal_tracking`] as a [`SlopeInput`].
//! * **§3.11's collision resolve.** `SmartBox::update_viewer` is a separate body
//!   on a separate clock and this client has never had it; the camera passes
//!   through walls, as it did before.
//! * **§3.9's registry** is the caller's: `Camera.Stiffness` reaches
//!   [`CameraSet::set_stiffness`] at install and on change, `.AdjustmentSpeed` is
//!   written into [`CameraSet::adjustment_speed`] and `.AlignToSlope` into
//!   [`CameraSet::align_to_slope`] (item OP1).
//! * **§3.10.1's four `Input.*` keys** are `CInputManager`'s members; this struct
//!   carries them as fields the caller writes at install and on every write of the
//!   key ([`CameraSet::mouse_look_sensitivity`], [`CameraSet::mouse_look_smoothing`],
//!   [`CameraSet::invert_mouse_look`], [`CameraSet::use_mouse_turning`]; item OP2), the
//!   way the three `Camera.*` fields are the registry's.
//!
//! Every constant below is §3.1's, quoted rather than re-derived — §3.1 is
//! explicit that they are literal `.rdata` tuning values, not computed ones.

use crate::camera::Pose;
use ac_types::frame::heading_of_xy;
use ac_types::position::Position;
use glam::{Quat, Vec3};

// -------------------------------------------------------------------------------------
// §3.1 — the fifteen tuning constants, one 60-byte `.rdata` table
// -------------------------------------------------------------------------------------

/// One zoom / pitch increment (§3.5).
pub const CAMERA_MOUSELOOK_INC: f32 = 0.2;
/// First-person look pitch, ± (§3.6).
pub const CAMERA_MOUSELOOK_LIMIT: f32 = 0.8;
/// Max |x| and |y| of the offset when zooming out.
pub const CAMERA_FAR_LIMIT: f32 = 10.0;
/// The orbit step, in degrees.
pub const CAMERA_ROTATE_DEGREES: f32 = 8.0;
/// The first-person **body** turn, in degrees.
pub const CAMERA_TURN_INCREMENT: f32 = 8.0;
/// Map-mode height, and the offset's max z.
pub const CAMERA_MAP_DISTANCE: f32 = 450.0;
/// First-person offset y.
pub const CAMERA_IN_HEAD_Y: f32 = 0.18;
/// First-person offset z.
pub const CAMERA_IN_HEAD_Z: f32 = 0.0;
/// Third-person offset y (behind), **before scale**.
pub const CAMERA_DEFAULT_Y: f32 = -2.5;
/// Third-person offset z (up), **before scale**.
pub const CAMERA_DEFAULT_Z: f32 = 0.75;
/// The pivot's height above the player's origin.
pub const CAMERA_DEFAULT_PIVOT_Z: f32 = 1.5;
/// Min |offset| when zooming in.
pub const CAMERA_MIN_CHAR_DIST: f32 = 0.5;
/// The player fade-out **starts** here (§3.7).
pub const CAMERA_MIN_CHAR_DIST2: f32 = 0.45;
/// The player is **fully** faded here (§3.7).
pub const CAMERA_MIN_CHAR_TRANS_DIST: f32 = 0.2;
/// Horizontal floor guard when pitching down.
pub const CAMERA_MIN_CHAR_GROUNDDIST: f32 = 1.2;

/// §3.1's one *derived* constant: a static initialiser computes
/// `pi / (180 / CAMERA_ROTATE_DEGREES)` into an uninitialised `.data` slot, i.e.
/// 8° in radians. Written as that expression rather than as `0.13962634` so the
/// derivation stays visible.
pub const CAMERA_ROTATE_ANGLE: f32 =
    std::f32::consts::PI / (180.0 / CAMERA_ROTATE_DEGREES as f64) as f32;

/// §3.2 — `m_rCameraAdjustmentSpeed`'s ctor default.
pub const CAMERA_ADJUSTMENT_SPEED: f32 = 40.0;
/// §3.2 — `t_stiffness` / `r_stiffness` / `m_rCameraStiffness`'s ctor default.
pub const CAMERA_DEFAULT_STIFFNESS: f32 = 0.45;

/// §3.1 — `gmGamePlayUI::UseTime` calls `CameraSet::SetScale(1.1f)` **every
/// frame**, guarded only by "a `CameraSet` exists", and `SetScale` is idempotent.
/// A permanent pin, and the whole visible difference between retail's ~16.7°
/// downward pitch and a level camera: at scale 1.0 the default offset's z is
/// exactly `CAMERA_DEFAULT_Z` and §3.3.1's inclusive `z <= 0.75` test returns
/// without `LOOK_AT_PIVOT`.
pub const CAMERA_SCALE: f32 = 1.1;

/// §3.5's rigid-stiffness threshold for `offset.z`. An inline literal
/// (`0xBFE66666`), not a named constant — quoted as one here so the two verbs
/// that test it cannot drift apart.
pub const CAMERA_RIGID_Z: f32 = -1.8;

// -------------------------------------------------------------------------------------
// §3.0 — `CameraTarget`, a bitset
// -------------------------------------------------------------------------------------

/// `LOOK_IN_DIRECTION` — aim along `direction`, in the pivot object's frame.
pub const LOOK_IN_DIRECTION: u32 = 1;
/// `LOOK_AT_OBJECT` — aim at the look-at object (combat tracking).
pub const LOOK_AT_OBJECT: u32 = 2;
/// `LOOK_AT_PIVOT` — aim at the pivot. This is where PITCH comes from.
pub const LOOK_AT_PIVOT: u32 = 4;
/// `ALIGN_WITH_PLANE` — take §3.3's slope arm.
pub const ALIGN_WITH_PLANE: u32 = 0x10;

// -------------------------------------------------------------------------------------
// §3.8 — the twelve action ids
// -------------------------------------------------------------------------------------

/// `CameraMoveToward` — zoom **in**.
pub const CAMERA_MOVE_TOWARD: u32 = 0x33;
/// `CameraMoveAway` — zoom **out**.
pub const CAMERA_MOVE_AWAY: u32 = 0x34;
/// `CameraRotateLeft`.
pub const CAMERA_ROTATE_LEFT: u32 = 0x35;
/// `CameraRotateRight`.
pub const CAMERA_ROTATE_RIGHT: u32 = 0x36;
/// `CameraRotateUp`.
pub const CAMERA_ROTATE_UP: u32 = 0x37;
/// `CameraRotateDown`.
pub const CAMERA_ROTATE_DOWN: u32 = 0x38;
/// `CameraViewDefault` — reset view.
pub const CAMERA_VIEW_DEFAULT: u32 = 0x39;
/// `CameraViewFirstPerson`.
pub const CAMERA_VIEW_FIRST_PERSON: u32 = 0x3A;
/// `CameraViewLookDown`.
pub const CAMERA_VIEW_LOOK_DOWN: u32 = 0x3B;
/// `CameraViewMapMode`.
pub const CAMERA_VIEW_MAP_MODE: u32 = 0x3C;
/// `CameraInstantMouseLook` — momentary, not a toggle (§3.8.2).
pub const CAMERA_INSTANT_MOUSE_LOOK: u32 = 0x3D;
/// `CameraActivateAlternateMode` — pushes input map 6, then falls through into
/// [`CAMERA_INSTANT_MOUSE_LOOK`].
pub const CAMERA_ACTIVATE_ALTERNATE_MODE: u32 = 0x3E;

/// The whole claimed set, in id order: §3.8's switch normalises by `−0x33` and
/// bounds against `0x0B`, so this is exactly twelve ids and **every** other
/// action — including all twenty `Internal_Camera*` (§3.8.4) — takes the
/// `return false` arm.
pub const CAMERA_ACTIONS: [(u32, &str); 12] = [
    (CAMERA_MOVE_TOWARD, "CameraMoveToward"),
    (CAMERA_MOVE_AWAY, "CameraMoveAway"),
    (CAMERA_ROTATE_LEFT, "CameraRotateLeft"),
    (CAMERA_ROTATE_RIGHT, "CameraRotateRight"),
    (CAMERA_ROTATE_UP, "CameraRotateUp"),
    (CAMERA_ROTATE_DOWN, "CameraRotateDown"),
    (CAMERA_VIEW_DEFAULT, "CameraViewDefault"),
    (CAMERA_VIEW_FIRST_PERSON, "CameraViewFirstPerson"),
    (CAMERA_VIEW_LOOK_DOWN, "CameraViewLookDown"),
    (CAMERA_VIEW_MAP_MODE, "CameraViewMapMode"),
    (CAMERA_INSTANT_MOUSE_LOOK, "CameraInstantMouseLook"),
    (
        CAMERA_ACTIVATE_ALTERNATE_MODE,
        "CameraActivateAlternateMode",
    ),
];

/// §3.8.2 — **the edge behaviour is authored, not coded.** `OnAction`'s arms look
/// inconsistent (the held verbs and the two mouselook actions test `m_fStart`, the
/// four view actions ignore it) and that is not an oversight: the discriminator is
/// the ACTIONMAP row's toggle type, which `CInputManager::FireActionEvent` reads to
/// decide **how many events a press produces**.
///
/// * type **1** — a start/stop pair per press.
/// * type **3** — one-shot: a single delivery with `m_fStart` set, so there is no
///   second edge to test.
///
/// A client that reads the *handler's shape* instead and fires the view actions on
/// both edges toggles look-down on and straight back off inside one keypress. That
/// is why this lives in a table an input layer consults, rather than as an `if` in
/// each arm.
///
/// Returns `None` for an id outside the twelve.
pub fn toggle_type(action: u32) -> Option<u32> {
    match action {
        CAMERA_VIEW_DEFAULT..=CAMERA_VIEW_MAP_MODE => Some(3),
        CAMERA_MOVE_TOWARD..=CAMERA_ROTATE_DOWN
        | CAMERA_INSTANT_MOUSE_LOOK
        | CAMERA_ACTIVATE_ALTERNATE_MODE => Some(1),
        _ => None,
    }
}

/// What a camera verb asks the *character* to do — §3.5's `Rotate` arms 2 and 3,
/// which are body motion rather than camera state. Returned to the caller because
/// the command interpreter is not this crate's to hold.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum CameraTurn {
    /// Arm 2, first person: there is no camera yaw — turn the **body** by
    /// `CAMERA_TURN_INCREMENT` degrees, through the command interpreter's
    /// "turn to heading" slot. Positive is a turn to the character's right
    /// (increasing compass heading).
    Body { degrees: f32 },
    /// Arm 3, `m_UseMouseTurning`: a real motion command at this speed — `left` is
    /// `Rotate`'s first argument, and §3.5 (CORRECTED A·R382) sends **TurnLeft
    /// `0x6500000E` when it is 0** (`left == false`) and **TurnRight `0x6500000D` when it
    /// is non-zero** (`left == true`). `send` is the 0.5 s throttle's
    /// answer (`m_LastServerMessage`): whether the server is told this time.
    Motion { left: bool, speed: f32, send: bool },
    /// Arm 3's dead zone (`|step| < 0.02`), and `MouseLookHandler`'s zero-delta arm
    /// (`StopDrift`, §3.10's correction), issue *stop turning* instead; `send` as above.
    /// `move_player`: arm 3's stop goes through `MovePlayer` (argument 4 = 1, so
    /// `TakeControlFromServer` runs first, §3.10.2 (b)); `StopDrift` does not.
    StopTurning { send: bool, move_player: bool },
}

/// `FilterMouseInput`'s state (§3.10): **file-static and shared**, not per-`CameraSet` —
/// `s_LastDeltaX` / `s_LastDeltaY` and `s_LastFilterRealLocalTime`.
static MOUSE_FILTER: std::sync::Mutex<(f32, f32, f64)> =
    std::sync::Mutex::new((0.0, 0.0, f64::NEG_INFINITY));

/// `FilterMouseInput(dx, dy, amount, &ox, &oy)` (§3.10): a one-tap IIR with a 0.25 s
/// staleness window, on `Timer::compute_local_time` (`local_now`), not `cur_time`.
/// Per axis: `avg = (last + cur) · 0.5` when the last call was within 0.25 s, else
/// `cur`; `out = avg · amount + cur · (1 − amount)`; the outs become the lasts.
/// The handler's `&dy', &dx'` is slot reuse only: x pairs with x, y with y (§3.10.2 (c),
/// A·R315 `[F1]`).
pub fn filter_mouse_input(dx: f32, dy: f32, amount: f32, local_now: f64) -> (f32, f32) {
    let mut st = MOUSE_FILTER.lock().unwrap_or_else(|e| e.into_inner());
    let fresh = local_now - st.2 <= 0.25;
    let (ax, ay) = if fresh {
        ((st.0 + dx) * 0.5, (st.1 + dy) * 0.5)
    } else {
        (dx, dy)
    };
    let ox = ax * amount + dx * (1.0 - amount);
    let oy = ay * amount + dy * (1.0 - amount);
    *st = (ox, oy, local_now);
    (ox, oy)
}

/// `CameraManager` + `CameraSet` (§3.0), as one struct.
///
/// Retail splits them — the manager owns the pose and the smoothing clock, the set
/// owns the mode flags and the held-key latches — but every path crosses the
/// boundary in both directions (`SetStiffness` writes the manager, `UpdateCamera`
/// reads the set), and this client has exactly one of each for the life of a
/// session. Keeping them apart would buy a boundary nothing observes; the field
/// names are the spec's on both sides so the halves stay identifiable.
///
/// The **smoothing** deliberately stays out: [`crate::camera::ChaseSmoothing`]
/// already owns §3.4 and §3.4.1 and is tested there. This struct produces §3.3's
/// *goal*; what chases it is that one's business.
#[derive(Debug, Clone, Copy)]
pub struct CameraSet {
    /// `SceneTool::m_FramesPerSecond`, written by the caller each frame (item LR3):
    /// §3.5's first-call seed is `t_last = cur_time − 1 / m_FramesPerSecond`. This crate
    /// cannot read `acre::scenetool`, so the App hands the value in.
    pub frames_per_second: f64,
    // --- `CameraManager` (§3.0 / §3.2) ---
    /// Translational stiffness, `[0, 1]`.
    pub t_stiffness: f32,
    /// Rotational stiffness, `[0, 1]`.
    pub r_stiffness: f32,
    /// The pivot point in the pivot object's frame.
    pub pivot_offset: Vec3,
    /// The look direction, **in the pivot object's frame**.
    pub direction: Vec3,
    /// The `CameraTarget` bitset (§3.3.1).
    pub target_status: u32,
    /// The camera's offset **in the look-heading frame** — the field this whole
    /// module exists to have.
    pub viewer_offset: Vec3,
    /// Registry `Camera.AdjustmentSpeed` (§3.9).
    pub adjustment_speed: f32,
    /// Registry `Camera.AlignToSlope` (§3.9) — §3.3's slope arm runs only while it is
    /// set and `target_status` carries `ALIGN_WITH_PLANE`.
    pub align_to_slope: bool,
    /// `old_velocities` / `old_velocity_num` (§3.0 / §3.3): the slope arm's five-slot
    /// ring of the pivot object's velocities, and how many are live.
    old_velocities: [Vec3; 5],
    old_velocity_num: usize,
    /// The ring's next slot.
    old_velocity_next: usize,
    /// `cm.scale`, pinned to [`CAMERA_SCALE`] by `gmGamePlayUI::UseTime`.
    pub scale: f32,

    // --- `CameraSet` (§3.0) ---
    /// `degrades_disabled` and `SmartBox`'s saved slot — `world/envcell.md`
    /// §3.13.4's reveal, written by three of this struct's own methods.
    /// See [`Degrades`] for why it lives here.
    pub degrades: Degrades,
    /// Look-down / map view is engaged.
    pub looking_down: bool,
    /// The look-down engaged is the 450 m one.
    pub in_map_mode: bool,
    /// Mouselook is held. §3.8.0: `UpdateCamera` returns on this **first**.
    pub mouselook_active: bool,
    /// Input map 6 (`CameraAlternateControls`) is pushed at priority 2000.
    pub alternate_mode: bool,
    /// A look-at object is set (`SetTargetForOffset`'s third test).
    pub targeting: bool,
    /// `cm.target_object_id` — the object `TrackTarget(id)` named (§3.12.1).
    pub target_object_id: u32,
    /// `cm.target_offset` — `(0, 0, 0.5)`, in the TARGET's frame (§3.12.1).
    pub target_offset: Vec3,
    /// `CInputManager::m_UseMouseTurning` (`+0x89`, `Input.UseMouseTurning`, §3.10.1) —
    /// *Turn your character with camera turning*: §3.5's arm 3 and the pitch step's
    /// `× 0.25` read it here; the caller reads it for the other consumers.
    pub use_mouse_turning: bool,
    /// `CInputManager::m_MouseLookSensitivity` (`+0x80`, `Input.MouseLookSensitivity`):
    /// `MouseLookHandler`'s `sens · 1/15` (§3.10.1). Seed 0.25.
    pub mouse_look_sensitivity: f32,
    /// `CInputManager::m_MouseLookSmoothingAmount` (`+0x84`): `FilterMouseInput`'s
    /// `amount`. Seed 0.0; no control.
    pub mouse_look_smoothing: f32,
    /// `CInputManager::m_InvertMouseLookYAxis` (`+0x88`): negates BOTH filtered deltas.
    pub invert_mouse_look: bool,

    /// The six held-key latches (§3.0's `+0x24`…`+0x38`).
    rot_left: bool,
    rot_right: bool,
    lower: bool,
    raise: bool,
    farther: bool,
    closer: bool,

    /// What `SetStiffness` last recorded — what every "restore" arm restores to.
    current_stiffness: f32,
    /// §3.10's per-axis six-event dead-zone counters.
    mouselook_x_extent: i16,
    mouselook_y_extent: i16,
    /// `LookDown`'s save/restore pair.
    lookdown_saved_offset: Vec3,
    lookdown_saved_target_dir: Vec3,

    /// The three "last applied" timestamps (§3.0). Note they are **per verb
    /// group**, not per verb: `Closer`/`Farther` share one, `Raise`/`Lower` one,
    /// the two `Rotate`s one. Zero means "unseeded" — that is what `Stop*` writes.
    t_last_rotate: f64,
    t_last_raise_or_lower: f64,
    t_last_zoom: f64,
    /// §3.5 arm 3's 0.5 s throttle on the "tell the server" call.
    last_server_message: f64,
}

/// §3.3's slope arm's inputs for one step: the ring's mean velocity
/// ([`CameraSet::push_velocity`]) and, when the pivot object is in contact, its contact
/// plane's normal.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SlopeInput {
    pub avg: Vec3,
    pub contact_normal: Option<Vec3>,
}

impl Default for CameraSet {
    fn default() -> Self {
        Self::new()
    }
}

impl CameraSet {
    /// §3.2's ctor defaults, then §3.1's `SetDefaultOffsets(1)` — which
    /// `CameraSet::CameraSet` runs before anything reads the manager, so the ctor's
    /// `viewer_offset = (0, −3, 0)` is never observable and is not written here.
    pub fn new() -> CameraSet {
        let mut cs = CameraSet {
            t_stiffness: CAMERA_DEFAULT_STIFFNESS,
            r_stiffness: CAMERA_DEFAULT_STIFFNESS,
            pivot_offset: Vec3::ZERO,
            direction: Vec3::Y,
            target_status: LOOK_IN_DIRECTION,
            viewer_offset: Vec3::ZERO,
            adjustment_speed: CAMERA_ADJUSTMENT_SPEED,
            align_to_slope: true,
            old_velocities: [Vec3::ZERO; 5],
            old_velocity_num: 0,
            old_velocity_next: 0,
            scale: CAMERA_SCALE,
            degrades: Degrades::default(),
            looking_down: false,
            in_map_mode: false,
            mouselook_active: false,
            alternate_mode: false,
            targeting: false,
            target_object_id: 0,
            target_offset: Vec3::ZERO,
            use_mouse_turning: false,
            mouse_look_sensitivity: 0.25,
            mouse_look_smoothing: 0.0,
            invert_mouse_look: false,
            rot_left: false,
            rot_right: false,
            lower: false,
            raise: false,
            farther: false,
            closer: false,
            current_stiffness: CAMERA_DEFAULT_STIFFNESS,
            mouselook_x_extent: 0,
            mouselook_y_extent: 0,
            lookdown_saved_offset: Vec3::ZERO,
            lookdown_saved_target_dir: Vec3::Y,
            t_last_rotate: 0.0,
            frames_per_second: 0.0,
            t_last_raise_or_lower: 0.0,
            t_last_zoom: 0.0,
            last_server_message: 0.0,
        };
        cs.set_default_offsets(0.0);
        cs
    }

    // ---- §3.6's mode test -----------------------------------------------------------

    /// §3.6 — **there is no mode enum.** First person is a *value test*:
    /// `viewer_offset == (0, CAMERA_IN_HEAD_Y, CAMERA_IN_HEAD_Z)`, compared with
    /// `==` on floats. Everything that cares asks this question, which is exactly
    /// why the offset vector had to become real before the modes could.
    pub fn in_head(&self) -> bool {
        self.viewer_offset == Vec3::new(0.0, CAMERA_IN_HEAD_Y, CAMERA_IN_HEAD_Z)
    }

    // ---- §3.3.1 ---------------------------------------------------------------------

    /// `SetTargetForOffset` — every verb that changes `viewer_offset` ends here. It
    /// **clears** the flags and re-derives them from the offset alone.
    ///
    /// The `0.75` in the last test is numerically `CAMERA_DEFAULT_Z`, and it is a
    /// knife-edge: at scale 1.0 the default offset's z is *exactly* 0.75, the
    /// inclusive test returns, and the camera looks dead level. At the shipped
    /// scale 1.1 it is 0.825, the test fails, `LOOK_AT_PIVOT` is set, and the
    /// camera pitches down `atan2(0.825, 2.75) ≈ 16.7°`.
    fn set_target_for_offset(&mut self) {
        self.target_status = 0;
        if self.looking_down {
            self.target_status = LOOK_IN_DIRECTION;
            return;
        }
        if self.in_head() {
            self.target_status = ALIGN_WITH_PLANE | LOOK_IN_DIRECTION;
            return;
        }
        if self.targeting {
            self.target_status = LOOK_AT_PIVOT | LOOK_AT_OBJECT;
            return;
        }
        let o = self.viewer_offset;
        if (-1.0..1.0).contains(&o.x) && o.y < 0.0 {
            self.target_status |= ALIGN_WITH_PLANE;
            if o.y < -0.5 && o.z >= -0.5 {
                self.target_status |= LOOK_IN_DIRECTION;
            }
            if (-0.5..=CAMERA_DEFAULT_Z).contains(&o.z) {
                return;
            }
        }
        self.target_status |= LOOK_AT_PIVOT;
    }

    /// `CameraSet::TrackTarget(id)` (§3.12.1): `0` clears `targeting`; otherwise
    /// `targeting`, `SetTargetObject(id, part −1)` and `target_offset = (0, 0, 0.5)`.
    /// Either way `SetTargetForOffset` re-derives the flags — so in first person and in
    /// look-down the flag stays set and does nothing (§3.3.1's order).
    pub fn track_target(&mut self, id: u32) {
        if id == 0 {
            self.targeting = false;
        } else {
            self.targeting = true;
            self.target_object_id = id;
            self.target_offset = Vec3::new(0.0, 0.0, 0.5);
        }
        self.set_target_for_offset();
    }

    /// `SetTargetDirection(v)` — the tail of `Rotate` / `Raise` / `Lower`. Writes
    /// the look direction and re-derives §3.3.1's flags, which is the general rule
    /// for anything that touched the offset.
    fn set_target_direction(&mut self, v: Vec3) {
        self.direction = v;
        self.set_target_for_offset();
    }

    // ---- §3.9's stiffness -----------------------------------------------------------

    /// The write half of `CameraSet::SetStiffness`, without recording
    /// `current_stiffness` — which is what the verbs' rigid flips want, since they
    /// restore *to* that value. §3.6: in first person only the rotational
    /// stiffness moves, because the eye must not lag the head.
    fn apply_stiffness(&mut self, s: f32) {
        if !(0.0..=1.0).contains(&s) {
            // §3.9: `SetTranslationalStiffness` / `SetRotationalStiffness` reject
            // anything outside `[0, 1]` and return 0, and `SetStiffness` only sets
            // the rotational one if the translational one was accepted.
            return;
        }
        if self.in_head() {
            self.r_stiffness = s;
            return;
        }
        self.t_stiffness = s;
        self.r_stiffness = s;
    }

    /// `CameraSet::SetStiffness` proper (§3.9) — records the value *and* writes it.
    pub fn set_stiffness(&mut self, s: f32) {
        if !(0.0..=1.0).contains(&s) {
            return;
        }
        self.current_stiffness = s;
        self.apply_stiffness(s);
    }

    /// §3.5: either zoom verb sets stiffness to **1.0 (rigid)** when the new
    /// `offset.z <= −1.8`, and back to `current_stiffness` above it.
    fn stiffness_for_z(&mut self) {
        let s = if self.viewer_offset.z <= CAMERA_RIGID_Z {
            1.0
        } else {
            self.current_stiffness
        };
        self.apply_stiffness(s);
    }

    // ---- §3.5's shared preamble -----------------------------------------------------

    /// The elapsed-time gate every verb shares: a first-call seed of
    /// `cur_time − 1 / SceneTool::m_FramesPerSecond` (§3.5), then a refusal until
    /// `cur_time − t_last >= F_EPSILON`. Returns the elapsed seconds and stamps the
    /// clock, or `None` for a refusal.
    fn tick(t_last: &mut f64, now: f64, fps: f64) -> Option<f32> {
        if *t_last == 0.0 {
            *t_last = now - 1.0 / fps;
        }
        let dt = now - *t_last;
        if dt < f64::from(f32::EPSILON) {
            return None;
        }
        *t_last = now;
        Some(dt as f32)
    }

    /// §3.5's step magnitude. A held key (`rate == 1.0`) takes the time term
    /// `dt · m_rCameraAdjustmentSpeed`; **when `rate != 1.0` the time term is
    /// replaced by the rate**, so a mouse delta is a fixed-size step and a held key
    /// a time-based one.
    fn step_of(&self, dt: f32, rate: f32) -> f32 {
        if rate == 1.0 {
            dt * self.adjustment_speed
        } else {
            rate
        }
    }

    // ---- §3.5's verbs ---------------------------------------------------------------

    /// `Closer(held, rate)` — zoom **in**. §3.5's zoom is a *geometric scale of the
    /// whole offset vector*, so it follows the current orbit direction rather than a
    /// fixed axis.
    pub fn closer(&mut self, now: f64, held: bool, rate: f32) {
        self.closer = held;
        // §3.5: `Closer` "does nothing at all in first person".
        if self.in_head() {
            return;
        }
        let Some(dt) = Self::tick(&mut self.t_last_zoom, now, self.frames_per_second) else {
            return;
        };
        let k = if rate == 1.0 {
            dt * self.adjustment_speed
        } else {
            1.0 / rate
        };
        let next = self.viewer_offset * (1.0 - k * CAMERA_MOUSELOOK_INC);
        // Refuse the step if the result would put |offset| under the floor.
        if next.length() < CAMERA_MIN_CHAR_DIST {
            return;
        }
        self.viewer_offset = next;
        self.stiffness_for_z();
        self.set_target_for_offset();
    }

    /// `Farther(held, rate)` — zoom **out**, and the one way out of first person.
    pub fn farther(&mut self, now: f64, held: bool, rate: f32) {
        self.farther = held;
        if self.in_head() {
            // §3.5: `Farther` from first person restores the pivot object and
            // `pivot_offset = (0,0,1.5)`, restores both stiffnesses to
            // `current_stiffness`, and puts the offset at the literal
            // `(0, −0.6, 0.5)` — noticeably tighter than the default pose.
            self.pivot_offset = Vec3::new(0.0, 0.0, CAMERA_DEFAULT_PIVOT_Z);
            self.t_stiffness = self.current_stiffness;
            self.r_stiffness = self.current_stiffness;
            self.viewer_offset = Vec3::new(0.0, -0.6, 0.5);
            self.set_target_for_offset();
            return;
        }
        let Some(dt) = Self::tick(&mut self.t_last_zoom, now, self.frames_per_second) else {
            return;
        };
        let k = if rate == 1.0 {
            dt * self.adjustment_speed
        } else {
            rate
        };
        let next = self.viewer_offset * (1.0 + k * CAMERA_MOUSELOOK_INC);
        if next.x.abs() > CAMERA_FAR_LIMIT
            || next.y.abs() > CAMERA_FAR_LIMIT
            || next.z > CAMERA_MAP_DISTANCE
        {
            return;
        }
        self.viewer_offset = next;
        self.stiffness_for_z();
        self.set_target_for_offset();
    }

    /// `Raise(held, rate)` — pitch the camera **up and over**, preserving `|offset|`.
    pub fn raise(&mut self, now: f64, held: bool, rate: f32) {
        self.raise = held;
        self.pitch_verb(now, true, rate);
    }

    /// `Lower(held, rate)` — pitch the camera **down**, preserving `|offset|`.
    pub fn lower(&mut self, now: f64, held: bool, rate: f32) {
        self.lower = held;
        self.pitch_verb(now, false, rate);
    }

    /// The body `Raise` and `Lower` share (§3.5). Three arms, chosen by mode.
    fn pitch_verb(&mut self, now: f64, up: bool, rate: f32) {
        let Some(dt) = Self::tick(&mut self.t_last_raise_or_lower, now, self.frames_per_second)
        else {
            return;
        };
        let mut step = self.step_of(dt, rate);
        if self.use_mouse_turning {
            // §3.5: the "Turn to Face Camera" option quarters the pitch step.
            step *= 0.25;
        }

        if self.in_head() {
            // §3.6/§3.5: in first person both pitch the *look*, not an offset —
            // and the sign is INVERTED against the third-person arm on purpose.
            // "Raise" raises the CAMERA, which in third person means looking down
            // at the character; the first-person equivalent of that is a look that
            // tips down. The spec writes it `∓CAMERA_MOUSELOOK_INC` for Raise/Lower
            // where the third-person pitch is `±angle*step`, and that asymmetry is
            // the behaviour, not a typo.
            let d = if up {
                -CAMERA_MOUSELOOK_INC
            } else {
                CAMERA_MOUSELOOK_INC
            };
            self.direction.z =
                (self.direction.z + d).clamp(-CAMERA_MOUSELOOK_LIMIT, CAMERA_MOUSELOOK_LIMIT);
            let dir = self.direction;
            self.set_target_direction(dir);
            return;
        }

        if self.looking_down {
            // §3.5: in look-down/map mode they instead PAN `offset.y`, bounded to
            // `(−(CAMERA_FAR_LIMIT − 0.2), 0.8]`.
            let d = if up {
                CAMERA_MOUSELOOK_INC
            } else {
                -CAMERA_MOUSELOOK_INC
            };
            self.viewer_offset.y =
                (self.viewer_offset.y + d).clamp(-(CAMERA_FAR_LIMIT - CAMERA_MOUSELOOK_INC), 0.8);
            self.set_target_for_offset();
            return;
        }

        // Third person: rotate the offset in pitch about the pivot, preserving |offset|.
        let o = self.viewer_offset;
        let r = o.length();
        if r < f32::EPSILON {
            return;
        }
        let head = heading_of_xy(o.x, o.y).to_radians();
        let pitch = (o.z / r).clamp(-1.0, 1.0).asin();
        let p2 = pitch + if up { 1.0 } else { -1.0 } * CAMERA_ROTATE_ANGLE * step;
        let next = Vec3::new(
            head.sin() * r * p2.cos(),
            head.cos() * r * p2.cos(),
            p2.sin() * r,
        );

        if up {
            // §3.5: `Raise` refuses the step if it would flip the sign of `offset.x`
            // or `offset.y` — the guard that stops the camera swinging over the top.
            if next.x * o.x < 0.0 || next.y * o.y < 0.0 {
                return;
            }
        } else {
            // §3.5: `Lower` refuses if the result would have
            // `x² + y² < CAMERA_MIN_CHAR_GROUNDDIST²` while `z < 0` — the guard that
            // stops it burrowing under the character.
            let ground = next.x * next.x + next.y * next.y;
            if ground < CAMERA_MIN_CHAR_GROUNDDIST * CAMERA_MIN_CHAR_GROUNDDIST && next.z < 0.0 {
                return;
            }
        }
        self.viewer_offset = next;
        // §3.5: `Lower` forces stiffness 1.0 once `z < −1.8`; `Raise` restores
        // `current_stiffness` once `z > −1.8`.
        if up {
            if next.z > CAMERA_RIGID_Z {
                self.apply_stiffness(self.current_stiffness);
            }
        } else if next.z < CAMERA_RIGID_Z {
            self.apply_stiffness(1.0);
        }
        self.set_target_direction(Vec3::Y);
    }

    /// `Rotate(left, held, rate, ignore_mouse_turn)` — yaw. Three arms, and only the
    /// first is camera state; the other two are body motion and are handed back.
    ///
    /// **The sign of arm 1 is not in the spec.** §3.5 says "rotate the offset about
    /// **Z** by `angle · step` radians" without a direction, and §3.10 fixes only the
    /// *input* end (`Rotate(left = (dx' > 0) == InHead())`). It was a coin flip, it
    /// was taken as `+θ`, and it was wrong.
    ///
    /// **CORRECTED 2026-09-09 (A2.1e).** The shipped numpad bindings 4 and 6 were
    /// reported reversed. So `left = 1` is `−θ` about `+Z`,
    /// which for a north-facing player walks the eye **west** — the camera swings to
    /// the character's **left**, and the view therefore yaws *right*. Two things
    /// agree with him and neither was noticed when the sign was guessed:
    ///
    /// * **The action names are about the CAMERA, not the view.** `CameraRotateLeft`
    ///   moves the camera left. Reading it as "yaw the view left" is what put numpad
    ///   4 and 6 the wrong way round.
    /// * **§3.10's inversion only makes sense this way.** The `== InHead()` term
    ///   gives first and third person *opposite* `left` for the same mouse motion,
    ///   and that is only coherent if arm 1 (which moves the CAMERA) and arms 2/3
    ///   (which turn the BODY) have opposite on-screen senses for the same flag —
    ///   which is exactly what this sign makes true. Under `+θ` the two persons
    ///   contradicted each other and nothing explained the inversion.
    ///
    /// Arm 2 is untouched: `left = 1` still turns the body **left** there. Arm 3 is
    /// not a "left" at all: §3.5 (CORRECTED A·R382) sends TurnRight `0x6500000D` on
    /// `left = 1` and TurnLeft `0x6500000E` on `left = 0` (item MT2).
    /// (This client's own right-drag orbit also called this body; item CAM1 deleted
    /// it — board defect 83, not retail's.)
    ///
    /// Still an RE gap on the *output* end — a human observation is what pins it, not
    /// a citation.
    pub fn rotate(
        &mut self,
        now: f64,
        left: bool,
        held: bool,
        rate: f32,
        ignore_mouse_turn: bool,
    ) -> Option<CameraTurn> {
        if left {
            self.rot_left = held;
        } else {
            self.rot_right = held;
        }
        let dt = Self::tick(&mut self.t_last_rotate, now, self.frames_per_second)?;
        let step = self.step_of(dt, rate);

        if self.use_mouse_turning && !ignore_mouse_turn {
            // Arm 3 — the mouselook path issues a real motion command rather than
            // moving the camera, with a dead zone and a 0.5 s throttle on the
            // "tell the server" call: the turn goes through `MovePlayer` on every call,
            // the tell at most once per 0.5 s (§3.10.2 (c)'s worked example, A·R315).
            let send = self.server_message_due(now);
            if step.abs() < 0.02 {
                return Some(CameraTurn::StopTurning {
                    send,
                    move_player: true,
                });
            }
            return Some(CameraTurn::Motion {
                left,
                speed: (2.0 * step).min(1.5),
                send,
            });
        }

        if self.in_head() {
            // Arm 2 — first person has no camera yaw: it turns the CHARACTER.
            return Some(CameraTurn::Body {
                degrees: if left {
                    -CAMERA_TURN_INCREMENT
                } else {
                    CAMERA_TURN_INCREMENT
                },
            });
        }

        // Arm 1 — the normal one. `left = 1` is −θ: the eye swings to the
        // character's LEFT (see the sign note above).
        let theta = if left { -1.0 } else { 1.0 } * CAMERA_ROTATE_ANGLE * step;
        self.viewer_offset = Quat::from_rotation_z(theta) * self.viewer_offset;
        self.set_target_direction(Vec3::Y);
        None
    }

    /// `StopCloser` / `StopFarther` / `StopRaising` / `StopLowering` /
    /// `StopRotating(left)` — §3.5: each clears its latch and **zeroes** the shared
    /// timestamp, so the next press re-seeds rather than resuming off a stale one.
    pub fn stop(&mut self, action: u32) {
        match action {
            CAMERA_MOVE_TOWARD => {
                self.closer = false;
                self.t_last_zoom = 0.0;
            }
            CAMERA_MOVE_AWAY => {
                self.farther = false;
                self.t_last_zoom = 0.0;
            }
            CAMERA_ROTATE_LEFT => {
                self.rot_left = false;
                self.t_last_rotate = 0.0;
            }
            CAMERA_ROTATE_RIGHT => {
                self.rot_right = false;
                self.t_last_rotate = 0.0;
            }
            CAMERA_ROTATE_UP => {
                self.raise = false;
                self.t_last_raise_or_lower = 0.0;
            }
            CAMERA_ROTATE_DOWN => {
                self.lower = false;
                self.t_last_raise_or_lower = 0.0;
            }
            _ => {}
        }
    }

    // ---- §3.6's modes ---------------------------------------------------------------

    /// `SetDefaultOffsets(1)` (§3.1) — the `CameraSet` ctor and the *Reset View*
    /// action. Note the two exits it takes first: it leaves look-down and it leaves
    /// first person, in that order.
    pub fn set_default_offsets(&mut self, now: f64) {
        if self.looking_down {
            self.look_down(false);
        }
        if self.in_head() {
            self.farther(now, false, 1.0);
        }
        let s = self.scale;
        self.pivot_offset = Vec3::new(0.0, 0.0, CAMERA_DEFAULT_PIVOT_Z);
        self.direction = Vec3::Y;
        self.t_stiffness = self.current_stiffness;
        self.r_stiffness = self.current_stiffness;
        self.viewer_offset = Vec3::new(0.0, CAMERA_DEFAULT_Y * s, CAMERA_DEFAULT_Z * s);
        self.set_target_for_offset();
    }

    /// `SetInHead()` (§3.6) — action `CameraViewFirstPerson`. Sets the
    /// **translational** stiffness rigid and leaves the rotational one alone, so the
    /// eye does not lag the head but the head still turns smoothly.
    pub fn set_in_head(&mut self) {
        if self.looking_down {
            self.look_down(false);
        }
        self.t_stiffness = 1.0;
        self.direction = Vec3::Y;
        self.viewer_offset = Vec3::new(0.0, CAMERA_IN_HEAD_Y, CAMERA_IN_HEAD_Z);
        self.set_target_for_offset();
    }

    /// `LookDown(on)` (§3.6) — a save/restore toggle, and the same body serves plain
    /// look-down and map mode: which offset it takes is read off `in_map_mode`.
    pub fn look_down(&mut self, on: bool) {
        if on {
            let was_in_head = self.in_head();
            self.lookdown_saved_offset = self.viewer_offset;
            self.lookdown_saved_target_dir = self.direction;
            self.direction = Vec3::new(0.0, 0.5, -1.8);
            self.viewer_offset = if self.in_map_mode {
                Vec3::new(0.0, -CAMERA_MAP_DISTANCE, CAMERA_DEFAULT_Z)
            } else {
                Vec3::new(0.0, -2.0, CAMERA_DEFAULT_Z)
            };
            self.looking_down = true;
            // §3.13.4: `LookDown(1)` calls `SmartBox::DisableDegrades(1)` (and
            // `DisableFogging(1)`) **while in map mode**. Written here rather
            // than only in `set_map_mode` because a `LookDown` that re-enters
            // while the examine viewport has cleared the flag must re-set it —
            // which a transition detector on `in_map_mode` would miss.
            if self.in_map_mode {
                self.degrades.disable_degrades(true);
            }
            if was_in_head {
                self.apply_stiffness(self.current_stiffness);
            }
        } else {
            self.viewer_offset = self.lookdown_saved_offset;
            self.direction = self.lookdown_saved_target_dir;
            self.looking_down = false;
            if self.in_map_mode {
                self.in_map_mode = false;
                self.apply_stiffness(self.current_stiffness);
                // ...and re-enable degrades (§3.13.4, A·R98). Fogging still has
                // no counterpart in this renderer.
                self.degrades.disable_degrades(false);
            }
        }
        self.set_target_for_offset();
    }

    /// `SetMapMode(on)` (§3.6) — look-down from 450 m, at rigid stiffness, with
    /// degrades and fogging off so the whole landscape draws.
    pub fn set_map_mode(&mut self, on: bool) {
        self.t_stiffness = 1.0;
        self.r_stiffness = 1.0;
        if on {
            self.in_map_mode = true;
            // §3.13.4: `SetMapMode(1)` calls `SmartBox::DisableDegrades(1)`.
            // Set BEFORE `look_down`, which reads `in_map_mode` for its own
            // arm; leaving map mode clears it inside `look_down(false)`.
            self.degrades.disable_degrades(true);
        }
        self.look_down(on);
        if on {
            self.viewer_offset.y = -CAMERA_MAP_DISTANCE;
            self.set_target_for_offset();
        }
    }

    /// `ToggleLookDown` (§3.6).
    pub fn toggle_look_down(&mut self) {
        self.look_down(!self.looking_down);
    }

    /// `ToggleMapMode` (§3.6).
    pub fn toggle_map_mode(&mut self) {
        self.set_map_mode(!self.in_map_mode);
    }

    /// `m_LastServerMessage`'s 0.5 s throttle (§3.5 arm 3, §3.10's zero arm): whether
    /// the server may be told now, and if so the stamp moves.
    fn server_message_due(&mut self, now: f64) -> bool {
        if now - self.last_server_message < 0.5 {
            return false;
        }
        self.last_server_message = now;
        true
    }

    /// `ToggleMouseLook(on)` (§3.10) — flips `mouselook_active` and zeroes the two
    /// extent counters on entry. §3.8.2: this is toggle type **1**, i.e. *momentary*
    /// — held, not latched — which is what "instant" in the action's name means.
    pub fn toggle_mouse_look(&mut self, on: bool) {
        self.mouselook_active = on;
        if on {
            self.mouselook_x_extent = 0;
            self.mouselook_y_extent = 0;
        }
    }

    // ---- §3.8's dispatch ------------------------------------------------------------

    /// `CameraManager::OnAction` (§3.8) — one MSVC jump-table switch whose bounds are
    /// the whole camera vocabulary. Returns whether the action was **consumed**.
    ///
    /// Three structural facts reproduced here, all byte-level in both retail images:
    ///
    /// * **`0x35` and `0x36` share one arm** — the jump table sends both to the same
    ///   address and the `left` flag is *computed* from the id, rather than there
    ///   being two arms. Same for `StopRotating`.
    /// * **`0x3E` falls through into `0x3D`** — there is no `RET` between the two
    ///   arms, so activating alternate mode also toggles mouselook, on both edges.
    /// * **Every arm returns `true` even with no camera set.** A camera action is
    ///   consumed pre-world too, so it never reaches the fan-out; only an id outside
    ///   `0x33..=0x3E` takes the `return false` arm. §3.8.3 closes the other side of
    ///   that: `CameraManager` is the sole callback for input maps 5 and 6 and the
    ///   only body in the image that decodes the band, so nothing can outbid it and
    ///   nothing else is listening.
    ///
    /// `start` is `m_fStart`. For a type-3 action there is no second edge — see
    /// [`toggle_type`]; the caller is what must not synthesise one.
    pub fn on_action(&mut self, now: f64, action: u32, start: bool) -> Option<CameraTurn> {
        match action {
            CAMERA_MOVE_TOWARD => {
                if start {
                    self.closer(now, true, 1.0);
                } else {
                    self.stop(action);
                }
            }
            CAMERA_MOVE_AWAY => {
                if start {
                    self.farther(now, true, 1.0);
                } else {
                    self.stop(action);
                }
            }
            CAMERA_ROTATE_LEFT | CAMERA_ROTATE_RIGHT => {
                let left = action == CAMERA_ROTATE_LEFT;
                if start {
                    return self.rotate(now, left, true, 1.0, true);
                }
                self.stop(action);
            }
            CAMERA_ROTATE_UP => {
                if start {
                    self.raise(now, true, 1.0);
                } else {
                    self.stop(action);
                }
            }
            CAMERA_ROTATE_DOWN => {
                if start {
                    self.lower(now, true, 1.0);
                } else {
                    self.stop(action);
                }
            }
            CAMERA_VIEW_DEFAULT => self.set_default_offsets(now),
            CAMERA_VIEW_FIRST_PERSON => self.set_in_head(),
            CAMERA_VIEW_LOOK_DOWN => self.toggle_look_down(),
            CAMERA_VIEW_MAP_MODE => self.toggle_map_mode(),
            CAMERA_INSTANT_MOUSE_LOOK => self.toggle_mouse_look(start),
            CAMERA_ACTIVATE_ALTERNATE_MODE => {
                // Push input map 6 at priority 2000 on start, release it on stop...
                self.alternate_mode = start;
                // ...and then FALL THROUGH into 0x3D.
                self.toggle_mouse_look(start);
            }
            _ => {}
        }
        None
    }

    /// Whether `on_action` would consume this id — §3.8's `−0x33` normalise against
    /// a bound of `0x0B`. Kept separate from [`CameraSet::on_action`]'s return, which
    /// carries a *turn*, so a caller can still route an unclaimed action onward.
    pub fn claims(action: u32) -> bool {
        (CAMERA_MOVE_TOWARD..=CAMERA_ACTIVATE_ALTERNATE_MODE).contains(&action)
    }

    // ---- §3.8.0's per-frame integration ---------------------------------------------

    /// `CameraSet::UpdateCamera`'s first job (§3.8.0): re-apply whichever of the six
    /// latches are held, **always with `rate = 1.0`**, in the fixed order
    /// **rotate → zoom → pitch**.
    ///
    /// **The mouselook gate, and it is easy to miss.** §3.8.0: this body calls the
    /// command interpreter's `GetMouseLookActive` (vtable `+0xD4`) as its **first**
    /// act and returns immediately when it is set. So while mouselook is held the six
    /// held-key verbs do nothing at all — the latches stay set and are simply never
    /// integrated — and the player fade (§3.7) stops updating with them, freezing
    /// translucency at whatever it last was. It looks like a bug and is not. The
    /// one-shot actions are unaffected: they run in the handler, not in this body.
    ///
    /// **On the order.** §3.5 says "rotate wins over zoom wins over pitch in that
    /// order" and §3.8.0 says "integrated ... in the fixed order rotate → zoom →
    /// pitch". Read here as *sequence*, not *precedence*: all held latches apply,
    /// earliest first, so a held orbit and a held zoom compose. The alternative
    /// reading — an if/else-if chain in which a held orbit suppresses a held zoom
    /// entirely — is not excluded by either sentence, and is flagged as a spec
    /// ambiguity rather than silently resolved.
    ///
    /// Note this is **not** the smoothing. Whatever the verbs wrote is a *goal*; the
    /// lerp toward it is [`crate::camera::ChaseSmoothing`], on §3.4.1's physics
    /// quantum.
    pub fn update(&mut self, now: f64) -> Option<CameraTurn> {
        if self.mouselook_active {
            return None;
        }
        let mut turn = None;
        if self.rot_left {
            turn = turn.or(self.rotate(now, true, true, 1.0, true));
        }
        if self.rot_right {
            turn = turn.or(self.rotate(now, false, true, 1.0, true));
        }
        if self.closer {
            self.closer(now, true, 1.0);
        }
        if self.farther {
            self.farther(now, true, 1.0);
        }
        if self.raise {
            self.raise(now, true, 1.0);
        }
        if self.lower {
            self.lower(now, true, 1.0);
        }
        turn
    }

    // ---- §3.3's goal ----------------------------------------------------------------

    /// §3.3's slope arm, from the ring's mean `avg` and the contact plane: `None` when it
    /// falls through to `LOOK_IN_DIRECTION` (a failed normalise, or `|avg.x|` or `|avg.y|`
    /// under `F_EPSILON` — standing still). Else `N` = the contact plane's normal in
    /// contact, otherwise the up axis of `set_vector_heading(avg)` with `avg.z *= 0.1`;
    /// `tangent = normalize(fwd − N (fwd·N))`, `fwd` the pivot object's forward; the arm
    /// adds `Frame{set_vector_heading(tangent)}.localtoglobalvec(direction)` under
    /// `LOOK_IN_DIRECTION`, else `tangent`.
    fn slope_look(&self, s: SlopeInput, to_world: Quat) -> Option<Vec3> {
        const F_EPSILON: f32 = ac_types::frame::F_EPSILON;
        let mut avg = s.avg.try_normalize()?;
        if avg.x.abs() < F_EPSILON || avg.y.abs() < F_EPSILON {
            return None;
        }
        let n = match s.contact_normal {
            Some(n) => n,
            None => {
                avg.z *= 0.1;
                let (yaw, pitch) = yaw_pitch_of(avg.try_normalize()?);
                (Quat::from_rotation_z(yaw) * Quat::from_rotation_x(pitch)) * Vec3::Z
            }
        };
        let fwd = to_world * Vec3::Y;
        let tangent = (fwd - n * fwd.dot(n)).try_normalize()?;
        if self.target_status & LOOK_IN_DIRECTION != 0 {
            let (yaw, pitch) = yaw_pitch_of(tangent);
            Some((Quat::from_rotation_z(yaw) * Quat::from_rotation_x(pitch)) * self.direction)
        } else {
            Some(tangent)
        }
    }

    /// `CameraManager::UpdateCamera(current) → goal` (§3.3) — where the follow model
    /// wants the camera right now, before §3.4 smooths anything.
    ///
    /// **The space (§3.13.1 items 2–6).** `player` is the pivot object's `Position`;
    /// the pivot is `QueryPivotPosition`'s — the player's block-local origin plus the
    /// rotated `pivot_offset`, in the PLAYER's block. `P = current.localtoglobal(pivot)`
    /// then re-expresses it in `current`'s block: one exact block delta, one add. The
    /// eye is pure Frame math off `P`, so it is in `current`'s block too, and the goal
    /// is **stamped with `current_cell`** — which is what makes §3.4's deadband a
    /// difference of two block-local origins (§3.13.3).
    ///
    /// `player_yaw` is this client's radian yaw (0 = north, positive
    /// counter-clockwise); the pivot object's frame is pure-Z for all locomotion, so
    /// `localtoglobalvec` reduces to a rotation about Z.
    ///
    /// The two-stage rotation is the part worth keeping exactly. The camera's
    /// **origin** comes from a frame built on `look`; its **rotation** may then be
    /// overridden by `LOOK_AT_PIVOT`, which re-aims at the pivot from wherever the
    /// offset put the eye. That second step is where the downward pitch comes from,
    /// and a client that builds the eye and then reuses the *first* look vector gets
    /// a level camera at the right position.
    ///
    /// The align-to-slope arm and the `LOOK_AT_OBJECT` arm are
    /// [`CameraSet::goal_tracking`]'s; this is it with neither input.
    pub fn goal(&self, player: &Position, current_cell: u32, player_yaw: f32) -> Pose {
        self.goal_tracking(player, current_cell, player_yaw, None, None)
    }

    /// Does §3.3's slope arm run this step — `m_bAlignCameraToSlope` and
    /// `target_status & ALIGN_WITH_PLANE`?
    pub fn slope_arm_active(&self) -> bool {
        self.align_to_slope && self.target_status & ALIGN_WITH_PLANE != 0
    }

    /// The slope arm's first two lines (§3.3): `v = pobj.get_velocity()` pushed into the
    /// five-slot ring (the oldest overwritten once it is full); answers the mean of the
    /// live entries. Called once per `UpdateCamera` that takes the arm.
    pub fn push_velocity(&mut self, v: Vec3) -> Vec3 {
        self.old_velocities[self.old_velocity_next] = v;
        self.old_velocity_next = (self.old_velocity_next + 1) % self.old_velocities.len();
        self.old_velocity_num = (self.old_velocity_num + 1).min(self.old_velocities.len());
        self.velocity_mean()
    }

    /// The mean of the ring's live entries (zero while it is empty).
    pub fn velocity_mean(&self) -> Vec3 {
        if self.old_velocity_num == 0 {
            return Vec3::ZERO;
        }
        let live = if self.old_velocity_num < self.old_velocities.len() {
            &self.old_velocities[..self.old_velocity_num]
        } else {
            &self.old_velocities[..]
        };
        live.iter().copied().sum::<Vec3>() / live.len() as f32
    }

    /// [`CameraSet::goal`] with §3.3's `LOOK_AT_OBJECT` arm (§3.12.1 step 1): `target` is
    /// the look-at object's `(objcell, origin, rotation)`. With the flag set, `T` = its
    /// origin plus `target_offset` in its own frame, rebased into `current`'s block, and
    /// `look = normalize(T − P)` — the player's facing plays no part; a target that is
    /// absent or coincident falls back to the player's forward. The eye frame is built on
    /// that look and `LOOK_AT_PIVOT` then aims the view at the pivot.
    pub fn goal_tracking(
        &self,
        player: &Position,
        current_cell: u32,
        player_yaw: f32,
        target: Option<(u32, Vec3, Quat)>,
        slope: Option<SlopeInput>,
    ) -> Pose {
        let to_world = Quat::from_rotation_z(player_yaw);
        // `QueryPivotPosition`: the pivot in the player's own block...
        let pivot_local = player.frame.origin + to_world * self.pivot_offset;
        // ...then `current.localtoglobal(pivot)`: delta-then-add into current's block.
        let pivot =
            ac_types::position::get_block_offset(current_cell, player.objcell.raw()) + pivot_local;
        let dir = to_world * self.direction;
        let look = dir.normalize_or_zero();
        let look = if look == Vec3::ZERO { Vec3::Y } else { look };
        let at_object = (self.target_status & LOOK_AT_OBJECT != 0)
            .then_some(target)
            .flatten()
            .map(|(cell, origin, rot)| {
                let t = ac_types::position::get_block_offset(current_cell, cell)
                    + origin
                    + rot * self.target_offset;
                (t - pivot).normalize_or_zero()
            })
            .filter(|v| *v != Vec3::ZERO);
        // `look = (0,0,0)`, `+= v` for `LOOK_AT_OBJECT`, then the slope arm or
        // `LOOK_IN_DIRECTION`, normalised; a failed normalise falls back to `direction`.
        let mut acc = at_object.unwrap_or(Vec3::ZERO);
        let slope_add = slope
            .filter(|_| self.slope_arm_active())
            .and_then(|s| self.slope_look(s, to_world));
        match slope_add {
            Some(add) => acc += add,
            None if self.target_status & LOOK_IN_DIRECTION != 0 => acc += dir,
            None => {}
        }
        let look = acc.try_normalize().unwrap_or(look);

        // `F = Frame{ origin = P, rotation = set_vector_heading(look) }`, then
        // `eye = F.localtoglobal(viewer_offset)`. `set_vector_heading` builds yaw
        // AND pitch (`pitch = asin(v.z)`), so a look that is tipped down tips the
        // whole offset frame with it — which is what makes look-down's
        // `(0, −2.0, 0.75)` land above the character rather than behind him.
        let (yaw, pitch) = yaw_pitch_of(look);
        let f = Quat::from_rotation_z(yaw) * Quat::from_rotation_x(pitch);
        let eye = pivot + f * self.viewer_offset;

        let look = if self.target_status & LOOK_AT_PIVOT != 0 {
            let v = (pivot - eye).normalize_or_zero();
            if v == Vec3::ZERO {
                look
            } else {
                v
            }
        } else {
            look
        };
        let (yaw, pitch) = yaw_pitch_of(look);
        Pose {
            cell: current_cell,
            pos: eye,
            yaw,
            pitch,
        }
    }

    // ---- §3.7's player fade ---------------------------------------------------------

    /// `CameraSet::UpdateCamera`'s second job (§3.7): how transparent the player's
    /// own model is. `1.0` means invisible (`render/material.md` §3.4:
    /// `alpha = 1 − translucency`), which is what the first-person arm wants.
    ///
    /// Written out, the third-person term is **0 at 0.45 m and 1 at 0.2 m or
    /// closer** — a linear fade over the last 0.25 m of approach. `viewer` is the
    /// **collision-resolved** camera, not the sought position, so the camera being
    /// shoved into the player's back by a wall fades him out too — the caller
    /// passes the drawn camera, which is §3.11's sweep's answer
    /// (`acre::worldframe::update_viewer`). Both are `Position`s and the
    /// distance is `Position::distance` — a block delta and block-local origins.
    pub fn translucency(&self, pivot: &Position, viewer: &Position) -> f32 {
        self.fade(pivot, viewer).unwrap_or(0.0)
    }

    /// §3.7.1 items 1 and 6 — which of `UpdateCamera`'s arms this frame takes.
    /// `Some(v)` is an UNGUARDED arm, written every frame: `1.0` in first person, or
    /// the band's `t` when `d < 0.45` (strict). `None` is the out-of-band arm, whose
    /// `0.0` the caller writes only when its static is `> 0`.
    ///
    /// Item 1's arithmetic: x87 extended precision with ONE `f32` store, so the
    /// quotient is taken in `f64` and rounded once; then the two clamps (`< 0 → 0`, `> 1 → 1`).
    /// `t` is exactly 1.0 at `d = 0.2` (the `0.2f − 0.2f` numerator) — the NoDraw arm.
    pub fn fade(&self, pivot: &Position, viewer: &Position) -> Option<f32> {
        if self.in_head() {
            return Some(1.0);
        }
        let d = viewer.distance(pivot);
        if d >= CAMERA_MIN_CHAR_DIST2 {
            return None;
        }
        let (near, far) = (
            f64::from(CAMERA_MIN_CHAR_TRANS_DIST),
            f64::from(CAMERA_MIN_CHAR_DIST2),
        );
        let t = (1.0 - (near - f64::from(d)) / (near - far)) as f32;
        Some(t.clamp(0.0, 1.0))
    }

    // ---- §3.10's mouse path ---------------------------------------------------------

    /// `MouseLookHandler(dx, dy)` (§3.10) — the mouse deltas the input manager
    /// forwards while mouselook is active, turned into `Rotate` / `Raise` / `Lower`
    /// calls at a *rate* rather than a time step.
    ///
    /// Copied exactly:
    ///
    /// * **The 1/15 scale** between the option's *Mouse Sensitivity* and the step.
    /// * **The six-event dead zone**: each axis needs its counter above 5 — the
    ///   *sixth* consecutive non-zero delta on that axis — before anything moves, and
    ///   a single zero delta resets it. A deliberate anti-twitch filter.
    /// * **The sign law** `left = (dx' > 0) == InHead()`, which inverts yaw between
    ///   first and third person.
    /// * **Invert negates both axes**, after the scale (§3.10.1).
    /// * The four `Input.*` fields are read here, live (item OP2): the filter's
    ///   `amount`, the sensitivity, invert, and mouse turning's zero-delta arm.
    ///   `local_now` is `Timer::compute_local_time` — the filter's clock, not `now`.
    pub fn mouse_look_handler(
        &mut self,
        now: f64,
        local_now: f64,
        dx: f32,
        dy: f32,
    ) -> Option<CameraTurn> {
        let mut turn = None;
        if dx == 0.0 && dy == 0.0 {
            // §3.10's correction (A·R307): with mouse turning off a (0, 0) event runs
            // NOTHING — no filter update, no extent reset. With it on: `StopDrift`, the
            // movement event at most once per 0.5 s, then on into the filter.
            if !self.use_mouse_turning {
                return None;
            }
            turn = Some(CameraTurn::StopTurning {
                move_player: false,
                send: self.server_message_due(now),
            });
        }
        let (fx, fy) = filter_mouse_input(dx, dy, self.mouse_look_smoothing, local_now);
        let mut sx = fx * self.mouse_look_sensitivity * (1.0 / 15.0);
        let mut sy = fy * self.mouse_look_sensitivity * (1.0 / 15.0);
        if self.invert_mouse_look {
            // BOTH axes, despite the name (§3.10: two `FCHS`).
            sx = -sx;
            sy = -sy;
        }
        if sx != 0.0 {
            self.mouselook_x_extent = self.mouselook_x_extent.saturating_add(1);
            if self.mouselook_x_extent > 5 {
                let left = (sx > 0.0) == self.in_head();
                turn = self.rotate(now, left, false, sx.abs(), false).or(turn);
            }
        } else {
            self.mouselook_x_extent = 0;
        }
        if sy != 0.0 {
            self.mouselook_y_extent = self.mouselook_y_extent.saturating_add(1);
            if self.mouselook_y_extent > 5 {
                if sy > 0.0 {
                    self.lower(now, false, sy);
                } else {
                    self.raise(now, false, sy.abs());
                }
            }
        } else {
            self.mouselook_y_extent = 0;
        }
        turn
    }
}

/// The `(yaw, pitch)` pair `Frame::set_vector_heading(v)` builds — yaw *and* pitch,
/// with `pitch = asin(v.z)` (`physics/frame.md` §3.5). Expressed in this client's
/// radian convention (0 = north, positive counter-clockwise) rather than as compass
/// degrees, because that is what [`Pose`] stores and what the renderer consumes.
fn yaw_pitch_of(v: Vec3) -> (f32, f32) {
    ((-v.x).atan2(v.y), v.z.clamp(-1.0, 1.0).asin())
}

// ---------------------------------------------------------------------------
// `degrades_disabled` — the one runtime switch that resurrects the objects
// `world/envcell.md` §3.13 says never draw, and the four things that write it.
//
// Implemented from §3.13.4 (A·R98). The global itself lives in the retail
// image at `0x4442E4` / `0x4452F4` with a `.data` init of 0 and has exactly
// six absolute references in each build, belonging to five functions:
// `GfxObjDegradeInfo::get_degrade` (the only READER),
// `SmartBox::DisableDegrades` (the setter), and three drivers.
//
// # The writers, and why they are not interchangeable
//
// * **`CameraSet::SetMapMode(1)`** and **`CameraSet::LookDown(1)` while in map
//   mode** call `DisableDegrades(1)`; leaving map mode calls
//   `DisableDegrades(0)`. `SetMapMode`'s caller set is closed at
//   `ToggleMapMode`, which `render/camera.md` §3.6/§3.14 binds to
//   `CameraViewMapMode` = 0x3C, **numpad Enter**. So overhead map mode is the
//   in-game reveal, on any account — press it in a training hall and the red
//   spawn-point marker appears.
// * **`CreatureMode::Render`** sets it for the duration of the examine-avatar
//   viewport, and **`SmartBox::SetNormalMode` restores a SAVED value**.
//
// That second pair is why [`Degrades::disable_degrades`] does not write
// [`Degrades::saved`] and [`Degrades::set_normal_mode`] does not read the live
// flag. **Witnessed on retail on 2026-09-10: with the examine panel
// open, map mode does NOT show the marker; close the panel and it appears.**
// The examine viewport's restore puts back a value map mode never wrote, so it
// clobbers map mode's 1 every frame the viewport draws. That is retail
// behaviour and this module reproduces it literally — it is not a bug to fix,
// and a model in which `SetNormalMode` restored the live value would be wrong
// in exactly the way the observation catches.
//
// # What it is NOT
//
// **Not the admin-vision mechanism.** `ACCWeenieObject::SetHiddenAdmin` sets
// bit `0x40` of a weenie's bitfield and has exactly one call site, inside
// `OnStatUpdated` — it is driven by a SERVER property on a SERVER object, and
// a DAT cell static has no `ACCWeenieObject` at all. There is no console
// command and no `@` command in this path either.

/// The `degrades_disabled` global and `SmartBox`'s saved slot, plus this
/// client's own debug toggle.
///
/// **Placement, said plainly**: retail's flag is a file-scope global and its
/// saved slot belongs to `SmartBox`, a class this client does not model. It is
/// carried on [`crate::cameraset::CameraSet`] because three of its four writers
/// are `CameraSet`'s own methods — that is where the state is reachable, not a
/// claim that retail keeps it there.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Degrades {
    /// The live global. `.data` init 0.
    disabled: bool,
    /// `SmartBox`'s saved slot. Nothing but [`Self::reset`] writes it in this
    /// client, for the same reason nothing between the two viewport calls
    /// writes it in retail — which is the whole content of the
    /// 2026-09-10 observation.
    saved: bool,
    /// **This client's own addition** (§3.13.5 step 4: *"the reveal is worth
    /// carrying as a documented debug toggle wired to the same global, so a
    /// developer can see what the DAT actually places"*).
    ///
    /// It is a separate field rather than a write to `disabled` so that turning
    /// it on cannot be clobbered by the examine viewport's restore — a debug
    /// aid that switches itself off when a panel opens is worse than none.
    debug_reveal: bool,
}

impl Degrades {
    /// What `GfxObjDegradeInfo::get_degrade` reads on its first instruction —
    /// the live flag, OR this client's debug toggle.
    pub fn disabled(&self) -> bool {
        self.disabled || self.debug_reveal
    }

    /// `SmartBox::DisableDegrades(on)` — the setter behind `CameraSet`'s three
    /// call sites. **It does not touch [`Self::saved`]**, which is what makes
    /// the examine viewport's restore clobber map mode.
    pub fn disable_degrades(&mut self, on: bool) {
        self.disabled = on;
    }

    /// `CreatureMode::Render`'s entry: the examine-avatar viewport draws with
    /// degrades off, so the doll shows what the DAT places.
    pub fn enter_viewport(&mut self) {
        self.disabled = true;
    }

    /// `SmartBox::SetNormalMode` — restores the **saved** value, not the one
    /// that was live on entry.
    pub fn set_normal_mode(&mut self) {
        self.disabled = self.saved;
    }

    /// `SmartBox::Reset` — clears it.
    pub fn reset(&mut self) {
        self.disabled = false;
        self.saved = false;
    }

    /// `world/envcell.md` §3.13.5 item 4's documented debug toggle, wired to retail's
    /// own `degrades_disabled` global (§3.13.2 step 1); off by default, as in retail.
    pub fn set_debug_reveal(&mut self, on: bool) {
        self.debug_reveal = on;
    }

    pub fn debug_reveal(&self) -> bool {
        self.debug_reveal
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ac_types::frame::Frame as AcFrame;
    use ac_types::LandcellId;

    /// Holtburg's block: the poses are block-local, so the cell only has to be
    /// the same on both sides.
    const CELL: u32 = 0xA9B4_0001;

    fn at(p: Vec3) -> Position {
        Position::new(LandcellId(CELL), AcFrame::from_origin(p))
    }

    const T: f64 = 100.0;
    /// One physics quantum — the largest `dt` a frame realistically hands a verb.
    const Q: f64 = 1.0 / 30.0;

    /// `CAMERA_DEFAULT_Z * 1.1` is `0.82500005`, not `0.825`: every offset comparison
    /// here is approximate on purpose, because §3.1's pose is a *product* and an `==`
    /// on it would be testing f32 rounding rather than the pose.
    fn near(a: Vec3, b: Vec3) -> bool {
        (a - b).length() < 1e-5
    }

    fn cs() -> CameraSet {
        let mut c = CameraSet::new();
        // Put every clock somewhere deterministic and far from the seed, so a test
        // that presses a key gets one known step rather than a session's worth.
        c.t_last_zoom = T;
        c.t_last_rotate = T;
        c.t_last_raise_or_lower = T;
        c
    }

    /// §3.1's shipped pose, the number that matters most in this file: the scale is
    /// **1.1**, so the default offset is `(0, −2.75, 0.825)` and not the raw
    /// `CAMERA_DEFAULT_*` pair. A client that skips the pin sits 0.075 m low and
    /// 0.25 m close — and lands on the wrong side of §3.3.1.
    #[test]
    fn the_default_pose_is_the_scaled_one() {
        let c = CameraSet::new();
        assert!(
            near(c.viewer_offset, Vec3::new(0.0, -2.75, 0.825)),
            "{:?}",
            c.viewer_offset
        );
        assert_eq!(c.pivot_offset, Vec3::new(0.0, 0.0, 1.5));
        assert_eq!(c.direction, Vec3::Y);
    }

    /// §3.3.1's knife-edge, both sides. At scale 1.0 the z is exactly
    /// `CAMERA_DEFAULT_Z`, the inclusive test returns, and there is no
    /// `LOOK_AT_PIVOT`; at the shipped 1.1 it is set. This is the whole difference
    /// between "looks like retail" and "looks flat", and it turns on a constant that
    /// lives three files away from the camera.
    #[test]
    fn the_zero_seven_five_knife_edge_decides_the_pitch() {
        let mut c = CameraSet::new();
        assert!(
            c.target_status & LOOK_AT_PIVOT != 0,
            "scale 1.1 must set LOOK_AT_PIVOT, got {:#x}",
            c.target_status
        );
        c.scale = 1.0;
        c.set_default_offsets(T);
        assert_eq!(c.viewer_offset.z, CAMERA_DEFAULT_Z);
        assert_eq!(
            c.target_status & LOOK_AT_PIVOT,
            0,
            "at scale 1.0 the inclusive z <= 0.75 test returns before LOOK_AT_PIVOT"
        );
    }

    /// ...and the pitch that knife-edge produces is a real ~16.7° down, measured off
    /// the goal rather than off the flags.
    #[test]
    fn the_default_goal_pitches_down_about_seventeen_degrees() {
        let c = CameraSet::new();
        let g = c.goal(&at(Vec3::ZERO), CELL, 0.0);
        // 2.75 m behind a north-facing player, eye 1.5 + 0.825 above his origin.
        assert!(
            (g.pos - Vec3::new(0.0, -2.75, 2.325)).length() < 1e-5,
            "{:?}",
            g.pos
        );
        let deg = g.pitch.to_degrees();
        assert!(
            (-17.5..-15.5).contains(&deg),
            "§3.3.1 says atan2(0.825, 2.75) ≈ −16.7°, got {deg}"
        );
        // ...and it is aimed at the pivot, which is what LOOK_AT_PIVOT means.
        assert!((g.yaw).abs() < 1e-5, "still facing north, got {}", g.yaw);
    }

    /// §3.6's first-person test is a float `==` on the offset, and `SetInHead` is
    /// what satisfies it. Nothing else in the model may.
    #[test]
    fn in_head_is_a_value_test_on_the_offset() {
        let mut c = cs();
        assert!(!c.in_head());
        c.set_in_head();
        assert!(c.in_head());
        assert_eq!(c.viewer_offset, Vec3::new(0.0, 0.18, 0.0));
        // §3.6: translational stiffness goes rigid, rotational is left alone.
        assert_eq!(c.t_stiffness, 1.0);
        assert_eq!(c.r_stiffness, CAMERA_DEFAULT_STIFFNESS);
        // The eye sits at the pivot, nudged forward by 0.18.
        let g = c.goal(&at(Vec3::ZERO), CELL, 0.0);
        assert!(
            (g.pos - Vec3::new(0.0, 0.18, 1.5)).length() < 1e-5,
            "{:?}",
            g.pos
        );
    }

    /// §3.5: `Closer` "does nothing at all in first person", and `Farther` is the
    /// way OUT of it — to the literal `(0, −0.6, 0.5)`, not to the default pose.
    #[test]
    fn farther_is_the_way_out_of_first_person() {
        let mut c = cs();
        c.set_in_head();
        c.closer(T + 1.0, true, 1.0);
        assert!(c.in_head(), "Closer moved the first-person offset");
        c.farther(T + 1.0, true, 1.0);
        assert_eq!(c.viewer_offset, Vec3::new(0.0, -0.6, 0.5));
        assert_eq!(c.pivot_offset.z, CAMERA_DEFAULT_PIVOT_Z);
    }

    /// §3.5's zoom is a **geometric scale of the whole offset vector**, so it follows
    /// the current orbit direction rather than a fixed axis — and a scalar chase
    /// distance cannot express that. One quantum at the default adjustment speed.
    #[test]
    fn zoom_scales_the_whole_offset_geometrically() {
        let mut c = cs();
        let before = c.viewer_offset;
        let dt = 1.0 / 30.0;
        c.closer(T + dt, true, 1.0);
        let k = dt as f32 * CAMERA_ADJUSTMENT_SPEED;
        let want = before * (1.0 - k * CAMERA_MOUSELOOK_INC);
        assert!(
            (c.viewer_offset - want).length() < 1e-5,
            "{:?}",
            c.viewer_offset
        );
        // Geometric means the DIRECTION is preserved exactly.
        assert!(c.viewer_offset.normalize().dot(before.normalize()).abs() > 0.9999);
    }

    /// §3.5's two zoom refusals, each at its own bound. `Closer` stops at
    /// `CAMERA_MIN_CHAR_DIST`; `Farther` stops on the component-wise
    /// `CAMERA_FAR_LIMIT`, and from the shipped default the **y** limit binds first,
    /// at a scale factor of `10 / 2.75 ≈ 3.64`.
    ///
    /// Note what is asserted and what is not. Both bounds are **refusals**, not
    /// clamps: the verb declines a step that would cross and leaves the offset where
    /// it was, so the reachable end sits short of the limit by up to one step. A test
    /// that demanded `(0, −10, 3.0)` exactly would be asserting the step size, not
    /// the guard — see [`the_zoom_step_crosses_the_whole_range_in_a_blink`] for what
    /// that step actually is.
    #[test]
    fn the_zoom_range_is_half_a_metre_out_to_the_y_limit() {
        let mut c = cs();
        let mut t = T;
        for _ in 0..2000 {
            t += Q;
            c.closer(t, true, 1.0);
        }
        assert!(
            c.viewer_offset.length() >= CAMERA_MIN_CHAR_DIST,
            "zoomed in past the floor: {:?}",
            c.viewer_offset
        );
        let mut c = cs();
        let dir = c.viewer_offset.normalize();
        let mut t = T;
        for _ in 0..2000 {
            t += Q;
            c.farther(t, true, 1.0);
        }
        assert!(
            c.viewer_offset.y.abs() <= CAMERA_FAR_LIMIT,
            "{:?}",
            c.viewer_offset
        );
        assert!(c.viewer_offset.x.abs() <= CAMERA_FAR_LIMIT);
        assert!(c.viewer_offset.z <= CAMERA_MAP_DISTANCE);
        // The y limit is the one that binds, and it binds within one step of 10.
        assert!(
            c.viewer_offset.y < -7.5,
            "y did not reach its limit: {:?}",
            c.viewer_offset
        );
        // ...and the direction never changed, because the step is geometric.
        assert!(c.viewer_offset.normalize().dot(dir) > 0.9999);
    }

    /// **A surprise in §3.5's arithmetic, recorded rather than smoothed over.** The
    /// step is `offset *= 1 ± dt · m_rCameraAdjustmentSpeed · CAMERA_MOUSELOOK_INC`
    /// with the shipped 40.0 and 0.2, i.e. a **13 % geometric change per frame at 60
    /// fps** — so a held numpad key crosses the entire 3.64× third-person range in
    /// about a sixth of a second, and a tap is most of the way.
    ///
    /// Every operand is §3.1's or §3.2's and none is derived, so this is implemented
    /// literally; but it is fast enough to read as a bug from the outside, and this
    /// test exists so that "the zoom snaps" is answered by the spec's own numbers
    /// rather than re-diagnosed. If a live comparison says retail is gentler, the
    /// disagreement is in one of those two constants or in the clock, and that is an
    /// RE question, not a tuning one.
    #[test]
    fn the_zoom_step_crosses_the_whole_range_in_a_blink() {
        let mut c = cs();
        let start = c.viewer_offset.length();
        let mut t = T;
        // A sixth of a second of held key at 60 fps.
        for _ in 0..10 {
            t += 1.0 / 60.0;
            c.farther(t, true, 1.0);
        }
        let grew = c.viewer_offset.length() / start;
        assert!(
            grew > 3.0,
            "§3.5's own operands give ~3.4x in 10 frames; got {grew}"
        );
    }

    /// §3.5: `Raise` / `Lower` rotate the offset in pitch **preserving |offset|**,
    /// which is the property that makes them an orbit rather than a lift.
    #[test]
    fn pitch_preserves_the_offset_length() {
        let mut c = cs();
        let r = c.viewer_offset.length();
        let mut t = T;
        for _ in 0..20 {
            t += 1.0 / 30.0;
            c.raise(t, true, 1.0);
        }
        assert!(
            (c.viewer_offset.length() - r).abs() < 1e-3,
            "{r} -> {}",
            c.viewer_offset.length()
        );
        assert!(c.viewer_offset.z > 0.825, "Raise must raise");
    }

    /// §3.5's two pitch guards, the ones that stop the camera swinging over the top
    /// and burrowing under the character. Both are refusals, so the test is that the
    /// offset STOPS somewhere legal rather than that it moves.
    #[test]
    fn the_pitch_guards_hold_both_ends() {
        let mut c = cs();
        let mut t = T;
        for _ in 0..500 {
            t += 1.0 / 30.0;
            c.raise(t, true, 1.0);
        }
        assert!(
            c.viewer_offset.y <= 0.0,
            "Raise flipped offset.y — the over-the-top guard did not hold: {:?}",
            c.viewer_offset
        );
        let mut c = cs();
        let mut t = T;
        for _ in 0..500 {
            t += 1.0 / 30.0;
            c.lower(t, true, 1.0);
        }
        let ground = c.viewer_offset.x * c.viewer_offset.x + c.viewer_offset.y * c.viewer_offset.y;
        assert!(
            ground >= CAMERA_MIN_CHAR_GROUNDDIST * CAMERA_MIN_CHAR_GROUNDDIST
                || c.viewer_offset.z >= 0.0,
            "Lower burrowed under the character: {:?}",
            c.viewer_offset
        );
    }

    /// §3.5's yaw arm 1: the offset turns about Z and `|offset|` is unchanged, so a
    /// full circle comes back to where it started.
    #[test]
    fn rotate_orbits_about_z() {
        let mut c = cs();
        let before = c.viewer_offset;
        c.rotate(T + Q, true, true, 1.0, true);
        let after = c.viewer_offset;
        assert!((after.length() - before.length()).abs() < 1e-5);
        assert!(
            (after.z - before.z).abs() < 1e-5,
            "an orbit is about Z, so z is untouched: {} -> {}",
            before.z,
            after.z
        );
        // A2.1e: `left = 1` is −θ, so a north-facing player's camera swings to his
        // LEFT — WEST, −x. See `CameraSet::rotate`'s sign note.
        assert!(
            after.x < 0.0,
            "left must swing the camera west, got {after:?}"
        );
        // …and the same statement one level down, where a user sees it. The offset
        // alone cannot tell a corrected sign from a flipped offset→world mapping;
        // the drawn pose can. A camera on the character's left looks back to his
        // right, so the VIEW yaws right — negative in this client's convention
        // (0 = north, positive counter-clockwise).
        let g = c.goal(&at(Vec3::ZERO), CELL, 0.0);
        assert!(
            g.pos.x < 0.0,
            "the eye is west of the character, got {:?}",
            g.pos
        );
        assert!(g.yaw < 0.0, "and the view yaws RIGHT, got {}", g.yaw);
        // The mirror, so the row cannot pass on "something moved": right is +θ.
        let mut d = cs();
        d.rotate(T + Q, false, true, 1.0, true);
        assert!(
            d.viewer_offset.x > 0.0,
            "right must swing the camera east, got {:?}",
            d.viewer_offset
        );
        assert!(
            d.goal(&at(Vec3::ZERO), CELL, 0.0).yaw > 0.0,
            "and the view yaws LEFT"
        );
    }

    /// §3.6's look-down puts the camera **above** the character looking down, and
    /// map mode puts it 450 m up — both out of one offset write, which is the reason
    /// this module exists.
    #[test]
    fn look_down_and_map_mode_are_offset_writes() {
        let mut c = cs();
        c.toggle_look_down();
        assert!(c.looking_down);
        assert_eq!(c.viewer_offset, Vec3::new(0.0, -2.0, 0.75));
        assert_eq!(c.direction, Vec3::new(0.0, 0.5, -1.8));
        // §3.3.1's first test: looking down is LOOK_IN_DIRECTION and nothing else.
        assert_eq!(c.target_status, LOOK_IN_DIRECTION);
        let g = c.goal(&at(Vec3::ZERO), CELL, 0.0);
        assert!(g.pos.z > 3.0, "look-down must be overhead, got {:?}", g.pos);
        assert!(g.pitch < -1.0, "and looking down, got {}", g.pitch);

        let mut c = cs();
        c.toggle_map_mode();
        assert!(c.in_map_mode && c.looking_down);
        assert_eq!(c.viewer_offset.y, -CAMERA_MAP_DISTANCE);
        assert_eq!(c.t_stiffness, 1.0);
        let g = c.goal(&at(Vec3::ZERO), CELL, 0.0);
        assert!(
            (400.0..470.0).contains(&g.pos.z),
            "map mode draws from ~450 m up, got {:?}",
            g.pos
        );
    }

    /// ...and both restore what they saved. `LookDown(0)` is the only path back, and
    /// leaving map mode clears the flag as well as the mode.
    #[test]
    fn look_down_restores_the_saved_pose() {
        let mut c = cs();
        let before = (c.viewer_offset, c.direction, c.target_status);
        c.toggle_look_down();
        c.toggle_look_down();
        assert_eq!((c.viewer_offset, c.direction, c.target_status), before);
        c.toggle_map_mode();
        c.toggle_map_mode();
        assert!(!c.in_map_mode && !c.looking_down);
        assert_eq!(c.viewer_offset, before.0);
    }

    /// **`world/envcell.md` §3.13.4: overhead map mode is the in-game reveal.**
    /// `SetMapMode(1)` calls `SmartBox::DisableDegrades(1)` and leaving map mode
    /// calls `DisableDegrades(0)`, so pressing numpad Enter in a training hall
    /// makes the red spawn-point marker appear on ANY account. Plain look-down
    /// is NOT the reveal — only the map-mode arm writes the flag.
    #[test]
    fn map_mode_is_the_degrade_reveal_and_plain_look_down_is_not() {
        let mut c = cs();
        assert!(!c.degrades.disabled());
        c.toggle_look_down();
        assert!(
            !c.degrades.disabled(),
            "plain look-down must not reveal -- §3.13.4's arm is `LookDown(1) WHILE IN MAP MODE`"
        );
        c.toggle_look_down();

        c.toggle_map_mode();
        assert!(c.in_map_mode && c.degrades.disabled());
        c.toggle_map_mode();
        assert!(
            !c.in_map_mode && !c.degrades.disabled(),
            "leaving map mode calls DisableDegrades(0)"
        );
    }

    /// The examine viewport's restore clobbers map mode's reveal (§3.13.4,
    /// witnessed on retail) — and `LookDown(1)` while still in map mode is the
    /// one arm that puts it back, which is why the write is in `look_down` and
    /// not only in `set_map_mode`.
    #[test]
    fn look_down_re_reveals_while_in_map_mode() {
        let mut c = cs();
        c.toggle_map_mode();
        c.degrades.enter_viewport();
        c.degrades.set_normal_mode();
        assert!(!c.degrades.disabled(), "the viewport restored the saved 0");
        assert!(c.in_map_mode, "...without leaving map mode");
        c.look_down(true);
        assert!(c.degrades.disabled());
    }

    /// §3.1: *Reset View* leaves look-down AND leaves first person, in that order,
    /// and lands on the shipped pose from either.
    #[test]
    fn reset_view_comes_back_from_every_mode() {
        for setup in [
            (|c: &mut CameraSet| c.toggle_map_mode()) as fn(&mut CameraSet),
            |c: &mut CameraSet| c.toggle_look_down(),
            |c: &mut CameraSet| c.set_in_head(),
        ] {
            let mut c = cs();
            setup(&mut c);
            c.set_default_offsets(T + Q);
            assert!(
                near(c.viewer_offset, Vec3::new(0.0, -2.75, 0.825)),
                "{:?}",
                c.viewer_offset
            );
            assert!(!c.looking_down && !c.in_map_mode && !c.in_head());
            assert!(c.target_status & LOOK_AT_PIVOT != 0);
        }
    }

    /// §3.8.2 — **the edge behaviour is authored.** The four view actions are
    /// one-shot, everything else is a start/stop pair. This is the table an input
    /// layer consults; the point of testing it is that reading the handler's shape
    /// instead gives the opposite answer for `0x39..=0x3C`.
    #[test]
    fn the_four_view_actions_are_one_shot() {
        for (id, name) in CAMERA_ACTIONS {
            let want = if (CAMERA_VIEW_DEFAULT..=CAMERA_VIEW_MAP_MODE).contains(&id) {
                3
            } else {
                1
            };
            assert_eq!(toggle_type(id), Some(want), "{name}");
        }
        assert_eq!(toggle_type(0x3F), None, "Internal_Camera* is not claimed");
        assert_eq!(toggle_type(0x32), None);
    }

    /// ...and the consequence §3.8.2 spells out: a client that fires a one-shot on
    /// both edges toggles look-down on and straight back off inside one keypress.
    #[test]
    fn firing_look_down_on_both_edges_would_cancel_itself() {
        let mut c = cs();
        c.on_action(T, CAMERA_VIEW_LOOK_DOWN, true);
        assert!(c.looking_down, "one press, one delivery, look-down engaged");
        // The stop edge a type-1 action would have produced:
        c.on_action(T, CAMERA_VIEW_LOOK_DOWN, false);
        assert!(
            !c.looking_down,
            "the arm ignores m_fStart, so a synthesised stop edge undoes it — which \
             is exactly why the input layer must read the toggle type"
        );
    }

    /// §3.8's claimed set is exactly twelve ids; every other action — including all
    /// twenty `Internal_Camera*` — takes the `return false` arm.
    #[test]
    fn the_claimed_set_is_exactly_twelve() {
        for id in 0u32..0x60 {
            let want = (0x33..=0x3E).contains(&id);
            assert_eq!(CameraSet::claims(id), want, "{id:#x}");
        }
        // §3.8.4: the twenty dev ids are un-bindable, not merely unbound — no arm.
        for id in 0x3F..=0x52 {
            assert!(!CameraSet::claims(id), "{id:#x} is Internal_Camera*");
        }
    }

    /// §3.8: `0x3E` falls through into `0x3D` — activating alternate mode also
    /// toggles mouselook, on both edges.
    #[test]
    fn alternate_mode_falls_through_into_mouselook() {
        let mut c = cs();
        c.on_action(T, CAMERA_ACTIVATE_ALTERNATE_MODE, true);
        assert!(c.alternate_mode && c.mouselook_active);
        c.on_action(T, CAMERA_ACTIVATE_ALTERNATE_MODE, false);
        assert!(!c.alternate_mode && !c.mouselook_active);
    }

    /// §3.8.0's gate, previously unrecorded and easy to read as a bug: while
    /// mouselook is held the six held-key verbs do NOTHING — the latches stay set and
    /// are simply never integrated.
    #[test]
    fn mouselook_freezes_the_held_verbs() {
        let mut c = cs();
        c.on_action(T + Q, CAMERA_MOVE_TOWARD, true);
        let after_press = c.viewer_offset;
        assert!(after_press.length() < 2.87, "the press itself took a step");
        c.toggle_mouse_look(true);
        c.update(T + 2.0 * Q);
        assert_eq!(
            c.viewer_offset, after_press,
            "the zoom latch was integrated while mouselook was held"
        );
        // ...and it resumes the moment mouselook lets go, latch still set.
        //
        // **The frozen interval is not lost, and that is deliberate.** The gate
        // returns before any verb runs, so no verb stamps its clock either: the first
        // call after release sees `dt` covering the whole freeze and takes it in one
        // step. Held long enough, `1 − dt·40·0.2` goes negative and the offset flips
        // through the origin. That is the literal reading of §3.8.0 + §3.5 and it is
        // left as it falls — inventing a clamp would be inventing. The freeze here is
        // one quantum for that reason: a longer one would be testing the pathology,
        // not the gate.
        c.toggle_mouse_look(false);
        c.update(T + 3.0 * Q);
        assert!(
            c.viewer_offset.length() < after_press.length(),
            "{:?} did not resume zooming in",
            c.viewer_offset
        );
    }

    /// §3.8.0: the six held verbs set a latch and are integrated per frame; the
    /// four view actions act immediately, in the handler, and never latch.
    #[test]
    fn held_verbs_latch_and_view_actions_do_not() {
        let mut c = cs();
        c.on_action(T, CAMERA_MOVE_AWAY, true);
        let a = c.viewer_offset;
        c.update(T + 1.0 / 30.0);
        assert!(
            c.viewer_offset.length() > a.length(),
            "the latch integrates"
        );
        c.on_action(T + 1.0, CAMERA_MOVE_AWAY, false);
        let b = c.viewer_offset;
        c.update(T + 2.0);
        assert_eq!(c.viewer_offset, b, "Stop* cleared the latch");
    }

    /// §3.7's fade, at both ends of the 0.25 m band and in first person.
    #[test]
    fn the_player_fade_is_a_quarter_metre_of_approach() {
        let mut c = cs();
        let p = Vec3::ZERO;
        assert_eq!(c.translucency(&at(p), &at(Vec3::new(0.0, 0.0, 3.0))), 0.0);
        assert_eq!(c.translucency(&at(p), &at(Vec3::new(0.0, 0.0, 0.45))), 0.0);
        assert!((c.translucency(&at(p), &at(Vec3::new(0.0, 0.0, 0.325))) - 0.5).abs() < 1e-3);
        assert_eq!(c.translucency(&at(p), &at(Vec3::new(0.0, 0.0, 0.2))), 1.0);
        assert_eq!(c.translucency(&at(p), &at(Vec3::new(0.0, 0.0, 0.1))), 1.0);
        c.set_in_head();
        assert_eq!(
            c.translucency(&at(p), &at(Vec3::new(0.0, 0.0, 3.0))),
            1.0,
            "first person is invisible however far the arithmetic says the eye is"
        );
    }

    /// §3.10's six-event dead zone: the SIXTH consecutive non-zero delta on an axis
    /// is the first that moves anything, and a single zero delta resets the count.
    #[test]
    fn the_mouselook_dead_zone_takes_six_events() {
        let mut c = cs();
        c.toggle_mouse_look(true);
        let before = c.viewer_offset;
        let mut t = T;
        for _ in 0..5 {
            t += 1.0 / 60.0;
            c.mouse_look_handler(t, t, 10.0, 0.0);
        }
        assert_eq!(
            c.viewer_offset, before,
            "five events must not move the camera"
        );
        t += 1.0 / 60.0;
        c.mouse_look_handler(t, t, 10.0, 0.0);
        assert_ne!(c.viewer_offset, before, "the sixth event moves it");
        // A zero delta on the axis resets it (a (0, 0) event is an early return with
        // mouse turning off — §3.10's correction).
        c.mouse_look_handler(t, t, 0.0, 1.0);
        let after = c.viewer_offset;
        for _ in 0..5 {
            t += 1.0 / 60.0;
            c.mouse_look_handler(t, t, 10.0, 0.0);
        }
        assert_eq!(c.viewer_offset, after, "the count restarted");
    }

    /// §3.5 arm 2: first person has no camera yaw — it turns the BODY, by
    /// `CAMERA_TURN_INCREMENT` per call, and the offset does not move.
    #[test]
    fn first_person_yaw_turns_the_body() {
        let mut c = cs();
        c.set_in_head();
        let before = c.viewer_offset;
        let turn = c.rotate(T + 1.0, true, true, 1.0, true);
        assert_eq!(
            turn,
            Some(CameraTurn::Body {
                degrees: -CAMERA_TURN_INCREMENT
            })
        );
        assert_eq!(c.viewer_offset, before);
    }

    /// §3.5's shared refusal: every verb declines until `cur_time − t_last` clears
    /// `F_EPSILON`, so two calls inside the same instant produce one step.
    #[test]
    fn a_verb_refuses_inside_the_same_instant() {
        let mut c = cs();
        c.closer(T + 1.0, true, 1.0);
        let once = c.viewer_offset;
        c.closer(T + 1.0, true, 1.0);
        assert_eq!(c.viewer_offset, once);
    }

    #[test]
    fn the_global_starts_clear() {
        assert!(!Degrades::default().disabled());
    }

    #[test]
    fn map_mode_reveals_and_leaving_it_hides_again() {
        let mut d = Degrades::default();
        d.disable_degrades(true);
        assert!(d.disabled());
        d.disable_degrades(false);
        assert!(!d.disabled());
    }

    /// **The retail observation of 2026-09-10** — the one this module exists
    /// to reproduce: with the examine panel open, map mode does NOT show the
    /// marker. `SetNormalMode` restores the SAVED value, which map mode never
    /// wrote.
    #[test]
    fn the_examine_viewport_clobbers_map_modes_reveal() {
        let mut d = Degrades::default();
        d.disable_degrades(true); // numpad Enter: map mode on
        assert!(d.disabled());
        d.enter_viewport(); // the examine avatar draws
        assert!(d.disabled());
        d.set_normal_mode(); // ...and restores the saved 0
        assert!(
            !d.disabled(),
            "the viewport's restore must clobber map mode's 1 -- retail, witnessed"
        );
    }

    /// The debug toggle is deliberately NOT the same field, so a panel opening
    /// cannot switch a developer's reveal off under them.
    #[test]
    fn the_debug_reveal_survives_the_viewport_restore() {
        let mut d = Degrades::default();
        d.set_debug_reveal(true);
        d.enter_viewport();
        d.set_normal_mode();
        assert!(d.disabled());
        d.set_debug_reveal(false);
        assert!(!d.disabled());
    }

    #[test]
    fn reset_clears_both_slots() {
        let mut d = Degrades::default();
        d.enter_viewport();
        d.reset();
        assert!(!d.disabled());
        d.set_normal_mode();
        assert!(!d.disabled());
    }
}

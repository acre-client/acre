//! Portal space — the layer between the world and everywhere else.
//! `specs/world/portalspace.md` (A·R87), whole.
//!
//! Retail shows a swirling tunnel after ENTER and before the world appears,
//! between a portal and its destination, and between a log-off and the
//! character list. What it *is* is a seven-state machine — `TeleportAnimState`
//! — living at the top of `gmSmartBoxUI::UseTime`, and this module is that
//! machine and nothing else: no widgets, no DAT, no socket, no renderer.
//!
//! **Portal space is the cell load with a scene in front of it** (§3.2). The
//! one state with no timer, `TAS_TUNNEL`, ends when the landblock finishes
//! loading — which is why [`Tick::teleport_in_progress`] is an input rather
//! than something this module derives, and why §9 step 3 says gating it on a
//! timer defeats the item.
//!
//! A caller drives it by building a [`Tick`] once per frame and applying the
//! [`Outcome`]:
//!
//! * install the scene (§3.6) when [`Outcome::install_scene`] is set;
//! * hide/show the world renderer on [`Outcome::hide_world`] /
//!   [`Outcome::show_world`] (`SmartBox::Hide()`);
//! * push [`Outcome::set_view_distance`] through [`set_vdst`] into the frame's
//!   FOV and near plane — the fade is a **lens ramp**, not an alpha and not a
//!   far plane (§3.5);
//! * play [`Outcome::sounds`], emit [`Outcome::scroll_line`] to chat channel
//!   [`PORTAL_SPACE_CHANNEL`], point the tunnel camera at
//!   [`Outcome::camera_roll_deg`];
//! * and send `0x00A1 LoginComplete` at the two sites the ladder exposes —
//!   [`Outcome::send_login_complete`] (the end of `TAS_WORLD_FADE_IN`) and
//!   [`Outcome::at_off`] (the arrival that never started a ladder). Both go
//!   through `Session::login_complete_tick`, whose arrival latch is what keeps
//!   them from double-firing (`messages-outbound.md` §3.7.4.2).
//!
//! What this module does NOT do, and where that is written down:
//!
//! * it does not draw. §3.6's scene is the caller's;
//! * it does not read the tunnel animation out of the DAT, and does not need
//!   to: the frame clock runs at [`TELEPORT_ANIM_FPS`] over
//!   `physics/animation.md` §3.5's node `[`[`TUNNEL_LOW_FRAME`]`, `
//!   [`TUNNEL_ANIM_FRAMES`]` − 1]`, and the record it indexes is `acre::tunnel`'s.
//!   B.4b closed the gap that used to be recorded here — the reader is
//!   `ac_dat::animation` and the pose is `ac_world::animpose`;
//! * it does not decide the log-off screen swap. §9 step 8: retail's log-off
//!   ladder **never finishes**, so the swap rides the server's 4-byte `0xF653`
//!   and the ladder is thrown away wherever it is.

/// `TRANSITION_VIEW_PLANE_DISTANCE` (§2) — the override FOV **distance** a fade
/// eases to. Not an alpha and not a far plane (§3.5, A·R96): it is the `d` of
/// `Render::set_vdst(d)`, `fovY = 2·atan(1/d)`, so at 0.001 the lens is at
/// 179.885°.
pub const TRANSITION_VIEW_PLANE_DISTANCE: f64 = 0.001;
/// `set_vdst`'s angle floor (§1.2.6) — a **different** address from
/// [`TRANSITION_VIEW_PLANE_DISTANCE`], the same value.
pub const SET_VDST_ANGLE_FLOOR: f64 = 0.001;
/// `set_vdst`'s near-plane threshold (§1.2.4): `znear = 0.1` while `d >= 0.4`.
pub const NEAR_PLANE_THRESHOLD: f32 = 0.4;
/// `set_vdst`'s near-plane factor (§1.2.4): `znear = 0.25 · d` below the threshold.
pub const NEAR_PLANE_FACTOR: f32 = 0.25;

/// What `Render::set_vdst(d)` hands the device (§3.5, §1.2.4): a FULL VERTICAL
/// angle in radians and the near plane that rides with it. No far plane —
/// `Render::zfar` is never touched by this path.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct VdstLens {
    /// `fovY = 2 · atan(1.0 / d)`, clamped to `[0.001, π]`.
    pub fov_y: f32,
    /// `0.1` when `d >= 0.4`, else `0.25 · d`.
    pub znear: f32,
}

/// `Render::set_vdst(d)` (§3.5 CORRECTED 2026-09-09, §1.2.4): the one consumer
/// of the override FOV distance, reached from `CreatureMode::Render`'s override
/// arm (the tunnel) and `SmartBox::RenderNormalMode`'s (the world).
///
/// ```text
/// fovY  = 2 · atan(1.0 / d)          # fpatan against a literal 1.0, then fadd st,st
/// fovY  = clamp(fovY, 0.001, π)
/// znear = d >= 0.4 ? 0.1 : 0.25 · d
/// SetFOVRad-path device setter(fovY)   # Render::zfar untouched
/// ```
///
/// At `d = 0.001` this is 179.885° with `znear` 0.00025 — a near-180° fisheye,
/// not a black screen. The maths is in f64 as the x87 body is, then narrowed
/// to the f32 fields retail stores.
pub fn set_vdst(d: f32) -> VdstLens {
    let fov = 2.0 * (1.0 / f64::from(d)).atan();
    let fov = fov.clamp(SET_VDST_ANGLE_FLOOR, std::f64::consts::PI);
    let znear = if d >= NEAR_PLANE_THRESHOLD {
        ZNEAR_PINNED
    } else {
        NEAR_PLANE_FACTOR * d
    };
    VdstLens {
        fov_y: fov as f32,
        znear,
    }
}

/// `Render::znear` as `SetFOVRad` pins it (§1.2.4) — the same 0.1 the whole
/// render path uses (`ac_render::convert::ZNEAR`).
pub const ZNEAR_PINNED: f32 = 0.1;

/// `SmartBox::GetOverrideFovDistance()` with no override armed (§3.5): the game
/// lens in `set_vdst`'s coordinate, `1.0 / tan(fovY / 2)` for exactly the
/// `fovY` of §1.2's third arm. This is what `BeginTeleportAnimation` captures
/// into `gameVDist`, and `set_vdst(override_fov_distance(fovY)).fov_y == fovY`
/// — the round trip is the identity, which is why the ladder can ease a scalar
/// from `gameVDist` to 0.001 and back and end where it started.
pub fn override_fov_distance(fov_y: f32) -> f64 {
    1.0 / (f64::from(fov_y) * 0.5).tan()
}

/// `SmartBox::m_bUseViewDistance` + `m_fViewDistFOV` (§3.5) after one tick's
/// [`Outcome`]: `SetOverrideFovDistance(true, x)` arms the override with `x`,
/// `SetOverrideFovDistance(false, 0.0)` releases it. Pure, so the frame path
/// and a gate keep the same override from the same outcomes.
pub fn apply_override(current: Option<f32>, o: &Outcome) -> Option<f32> {
    if let Some(v) = o.set_view_distance {
        Some(v)
    } else if o.clear_view_distance {
        None
    } else {
        current
    }
}
/// `TELEPORT_ANIM_MIN_CONTINUE_TIME` (§2) — `TAS_TUNNEL_CONTINUE`'s hard floor.
pub const TELEPORT_ANIM_MIN_CONTINUE_TIME: f64 = 2.0;
/// `TELEPORT_ANIM_MAX_CONTINUE_TIME` (§2) — its hard ceiling, which
/// **short-circuits** the frame test rather than gating it (§3.4).
pub const TELEPORT_ANIM_MAX_CONTINUE_TIME: f64 = 5.0;
/// `TELEPORT_ANIM_FADE_TIME` (§2) — each of the four fixed steps.
pub const TELEPORT_ANIM_FADE_TIME: f64 = 1.0;
/// `TELEPORT_ANIM_FPS` (§2) — the tunnel animation's framerate.
pub const TELEPORT_ANIM_FPS: f32 = 40.0;
/// §3.4's low frame-window edge, stored as **`0.1f` widened to f64** — the
/// operand at `0x3BD698`/`0x3BE808` is an f64 holding the f32 constant, so the
/// comparison is against `0.10000000149011612` and not against `0.1`.
pub const FRAME_WINDOW_LOW_ADD: f64 = 0.1f32 as f64;
/// §3.4's high frame-window edge, `0.3f` widened the same way.
pub const FRAME_WINDOW_HIGH_ADD: f64 = 0.3f32 as f64;
/// `2^-10` — every caller of `GetAnimLevel` multiplies its 0..1024 answer by
/// this (§3.5).
pub const ANIM_LEVEL_SCALE: f64 = 1.0 / 1024.0;
/// `LOG_OFF_DELAY_ANIM_TIME` — the 3.0 s delay **before** the ladder starts on
/// a log-off (§2; `net/messages-outbound.md` §3.22.5.1 owns it).
pub const LOG_OFF_DELAY_ANIM_TIME: f64 = 3.0;
/// The literal `mov edx,0x78` §3.4's `remaining` is measured back from.
///
/// **This is the client's own hard-coded constant, not the record's length.**
/// §8 recorded that whether `0x030005AC` really holds 120 frames *"was not read
/// from the DAT"*; `cargo xtask parity dat-anim` now reads it and asserts it, on
/// both sets — it does hold exactly 120 — so the two numbers coincide. They are
/// still different facts, and [`TUNNEL_ANIM_FRAMES`] is the other one.
pub const TUNNEL_FRAME_COUNT: u32 = 120;
/// `num_frames` of `0x030005AC`, **read from the portal** and asserted by
/// `dat-anim` on the 2015 and 2013 sets alike (`world/portals.md` §7: the record
/// is byte-identical between them).
///
/// It feeds the frame clock's `high_frame`, which is a different job from
/// [`TUNNEL_FRAME_COUNT`]'s.
pub const TUNNEL_ANIM_FRAMES: u32 = 120;
/// `set_sequence_animation(…, low_frame = 1, …)` (§3.3 step 3).
pub const TUNNEL_LOW_FRAME: u32 = 1;
/// §3.6: Setup `portalspace_background`, `GetDIDByEnum(0x10000001, map 7)`.
pub const TUNNEL_SETUP: u32 = 0x0200_0306;
/// §3.6: animation `portalspace_animation`, `GetDIDByEnum(0x10000002, map 7)`.
pub const TUNNEL_ANIMATION: u32 = 0x0300_05AC;
/// §1/§3.6: the `UIElement_Viewport` child of the SmartBox panel the tunnel is
/// drawn in. It is a panel child, **not** a full-screen overlay — which is why
/// every other window keeps drawing over portal space (§3.6).
pub const PORTAL_SPACE_VIEWPORT: u32 = 0x1000_0436;
/// §3.6: `CreatureMode::SetCameraPosition(0.24, -2.7, 0.88)`.
pub const TUNNEL_CAMERA_POS: [f32; 3] = [0.24, -2.7, 0.88];
/// §3.6: the one `DISTANT_LIGHT`'s direction.
pub const TUNNEL_LIGHT_DIR: [f32; 3] = [0.3, -1.9, 0.65];
/// §3.6: that light's intensity.
pub const TUNNEL_LIGHT_INTENSITY: f32 = 2.0;
/// `Sound_UI_EnterPortal`, played by `BeginTeleportAnimation` (§3.1).
pub const SOUND_UI_ENTER_PORTAL: u32 = 0x6A;
/// `Sound_UI_ExitPortal`, played at the 5 -> 6 edge (§3).
pub const SOUND_UI_EXIT_PORTAL: u32 = 0x6B;
/// §3.3's scroll line, verbatim.
pub const PORTAL_SPACE_TEXT: &str = "In Portal Space - Please Wait...";
/// The channel it goes to — `ECM_UI::SendNotice_DisplayStringInfo(0x1A, ...)`,
/// which reaches `ClientSystem::AddTextToScroll`, i.e. the **chat log** and not
/// an overlay (§3.3).
pub const PORTAL_SPACE_CHANNEL: u32 = 0x1A;
/// §3.3's `RandDouble(0.6, 1.8)` — the roll segment's duration, and so how often
/// the scroll line repeats.
pub const ROTATION_DURATION_MIN: f64 = 0.6;
/// The other end of the same draw.
pub const ROTATION_DURATION_MAX: f64 = 1.8;

/// `TeleportAnimState` (§3), in its own numeric order.
///
/// The ladder is `1 -> 2 -> 3 -> 4 -> 5 -> 6 -> 0`, but **nothing runs the
/// whole of it in practice**: an arrival starts at [`Tunnel`] and a log-off
/// never gets past [`TunnelFadeIn`] (§4.3).
///
/// [`Tunnel`]: TeleportAnimState::Tunnel
/// [`TunnelFadeIn`]: TeleportAnimState::TunnelFadeIn
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Default)]
#[repr(u8)]
pub enum TeleportAnimState {
    /// `TAS_OFF` — nothing running; the FOV override is cleared.
    #[default]
    Off = 0,
    /// `TAS_WORLD_FADE_OUT` — 1.0 s; only a log-off enters here.
    WorldFadeOut = 1,
    /// `TAS_TUNNEL_FADE_IN` — 1.0 s; the scene is installed on the way in.
    TunnelFadeIn = 2,
    /// `TAS_TUNNEL` — **indefinite**; left when the cell load clears.
    Tunnel = 3,
    /// `TAS_TUNNEL_CONTINUE` — 2.0..5.0 s, quantised by the animation (§3.4).
    TunnelContinue = 4,
    /// `TAS_TUNNEL_FADE_OUT` — 1.0 s.
    TunnelFadeOut = 5,
    /// `TAS_WORLD_FADE_IN` — 1.0 s; `0x00A1` goes out at its end.
    WorldFadeIn = 6,
}

impl TeleportAnimState {
    /// The states in which the tunnel scene is up (§3.3: "any of 2, 3, 4, 5").
    pub fn shows_tunnel(self) -> bool {
        matches!(
            self,
            TeleportAnimState::TunnelFadeIn
                | TeleportAnimState::Tunnel
                | TeleportAnimState::TunnelContinue
                | TeleportAnimState::TunnelFadeOut
        )
    }

    /// Whether any part of the ladder is running.
    pub fn is_running(self) -> bool {
        self != TeleportAnimState::Off
    }

    /// The short name a log line uses.
    pub fn name(self) -> &'static str {
        match self {
            TeleportAnimState::Off => "TAS_OFF",
            TeleportAnimState::WorldFadeOut => "TAS_WORLD_FADE_OUT",
            TeleportAnimState::TunnelFadeIn => "TAS_TUNNEL_FADE_IN",
            TeleportAnimState::Tunnel => "TAS_TUNNEL",
            TeleportAnimState::TunnelContinue => "TAS_TUNNEL_CONTINUE",
            TeleportAnimState::TunnelFadeOut => "TAS_TUNNEL_FADE_OUT",
            TeleportAnimState::WorldFadeIn => "TAS_WORLD_FADE_IN",
        }
    }
}

/// `UIGlobals`' 100-entry ease table (§3.5) — the **normalised cumulative
/// integral of a sine bump**, built once by `UIGlobals::Init` and read by
/// `UIGlobals::GetAnimLevel`.
///
/// ```text
/// for i in 0..=99:  table[i] = trunc( sin(i * 3.141592 * (1/99)) * 1024.0 )
/// total = sum(table)
/// acc = 0
/// for i in 0..=99:  acc += table[i] ; table[i] = (acc << 10) / total   # integer
/// ```
///
/// Three things are load-bearing and none of them survives a "close enough"
/// substitution:
///
/// 1. **the first constant is `3.141592`, a truncated pi, not `PI`** — a 1999
///    literal. `std::f64::consts::PI` moves entries in the middle by a unit or
///    two;
/// 2. the per-entry `trunc` and the integer `(acc << 10) / total` are what make
///    the table *not* `(1 - cos(pi t))/2`. It is within 0.00794 of that curve at
///    every entry (the gate pins the number) and equal to it nowhere in the
///    middle;
/// 3. the table is **100 entries** and reaches exactly `1024` at the last one,
///    which is what makes `level(1.0)` an exact 1.0 after the `2^-10` scale.
///
/// **One disagreement with the spec, recorded rather than tuned around.**
/// §3.5 offers `level(0.5) = 528/1024, not 512` as its illustration that the
/// table is not the ideal curve. Under the index rule the same section reads
/// out of the listing — `trunc(t x 99)`, the `_ftol2` with no `fadd [0.5]` in
/// front of it — `t = 0.5` indexes entry **49**, whose value is **512**; 528 is
/// entry **50**, i.e. `level(50/99)`. Both entries are in this table and the
/// gate pins both, so the *table* is confirmed by §3.5's own 0.008 claim; it is
/// the worked example that is off by one index. This module implements the
/// mechanism, not the example. Filed for RE.
#[derive(Debug, Clone)]
pub struct AnimLevels {
    table: [u16; 100],
}

impl Default for AnimLevels {
    fn default() -> AnimLevels {
        AnimLevels::build()
    }
}

impl AnimLevels {
    /// `UIGlobals::Init`'s two loops, verbatim.
    pub fn build() -> AnimLevels {
        // The 1999 literal. Not `std::f64::consts::PI` — the clippy lint that
        // wants it to be is exactly the substitution §3.5 forbids.
        #[allow(clippy::approx_constant)]
        const TRUNCATED_PI: f64 = 3.141592;
        let mut bump = [0i64; 100];
        for (i, b) in bump.iter_mut().enumerate() {
            *b = ((i as f64 * TRUNCATED_PI * (1.0 / 99.0)).sin() * 1024.0) as i64;
        }
        let total: i64 = bump.iter().sum();
        let mut table = [0u16; 100];
        let mut acc: i64 = 0;
        for (i, t) in table.iter_mut().enumerate() {
            acc += bump[i];
            // The integer division retail does, not a float one rounded after.
            *t = ((acc << 10) / total) as u16;
        }
        AnimLevels { table }
    }

    /// `UIGlobals::GetAnimLevel(float)` — clamp to `[0, 1]`, `trunc(t x 99)`,
    /// index the table. The answer is `0..=1024`; every caller scales it by
    /// [`ANIM_LEVEL_SCALE`].
    ///
    /// The body multiplies by **-99.0** and indexes backwards from the array
    /// pointer; the negation and the subtraction cancel, so this is the same
    /// function written forwards (§3.5). Truncation toward zero makes the two
    /// forms identical rather than merely close.
    pub fn level(&self, t: f32) -> u16 {
        // Written as the two substitutions the body performs — each compare
        // REPLACES the value with a literal rather than branching around the
        // maths — and not as `clamp`, which is what the lint wants and what
        // would hide that shape.
        #[allow(clippy::manual_clamp)]
        let t = if t < 0.0 {
            0.0
        } else if t > 1.0 {
            1.0
        } else {
            t
        };
        let i = (t * 99.0).trunc() as usize;
        self.table[i.min(99)]
    }

    /// `level(t)` already scaled by `2^-10` — the `0.0..=1.0` factor every fade
    /// actually multiplies by.
    pub fn eased(&self, t: f32) -> f64 {
        f64::from(self.level(t)) * ANIM_LEVEL_SCALE
    }

    /// The raw table, for the gate.
    pub fn table(&self) -> &[u16; 100] {
        &self.table
    }
}

/// The `RandDouble` draws §3.3's roll walk makes, behind a seam so a test can
/// script them.
///
/// **What is specced is the two ranges, not the generator** — §3.3 reads the
/// stack immediates `0.6`/`1.8` and `0.0`/`360.0` and does not say which
/// `RandDouble` body they reach. So a caller's real implementation is a
/// DERIVED choice; nothing downstream of it is observable except how fast the
/// camera wanders and how often the scroll line repeats.
pub trait PortalRandom {
    /// A double in `[lo, hi]`.
    fn rand_double(&mut self, lo: f64, hi: f64) -> f64;
}

/// One frame's worth of the world, as `gmSmartBoxUI::UseTime` sees it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Tick {
    /// The client clock, seconds. The same clock the stamps are taken on.
    pub now: f64,
    /// `SmartBox::teleport_in_progress()` (§3.2) — **derived, not a flag**:
    /// `player != 0 && position_update_complete == 0`. It stays true for the
    /// whole cell load, because the block that clears it sits under
    /// `cell_manager->blocking_for_cells`.
    pub teleport_in_progress: bool,
    /// `CPlayerSystem::logOffRequested` **and** `logOffRequestTime` already
    /// past (§3.1 entry A) — i.e. the 3.0 s `LOG_OFF_DELAY_ANIM_TIME` has run.
    pub log_off_due: bool,
    /// `SmartBox::GetOverrideFovDistance()` with no override armed —
    /// `1/tan(fovY/2)` of the game lens ([`override_fov_distance`]), captured
    /// into `gameVDist` when the ladder starts from `TAS_OFF` (§3.1). It is the
    /// game FOV in another coordinate, never a far plane (§3.5).
    pub world_view_distance: f64,
}

/// Everything one tick asks the caller to do. Empty when nothing happened,
/// which is the common case.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Outcome {
    /// Each state the ladder ENTERED this tick, in the order it entered them.
    /// More than one is legal and expected: §3 says a state entered by one
    /// block can be left by a later block in the same tick.
    pub entered: Vec<TeleportAnimState>,
    /// §3.3's six install steps are owed: build the scene, point the camera,
    /// show the viewport, hide the world. Set **once** per stay in the tunnel.
    pub install_scene: bool,
    /// `SmartBox::Hide()` — the world renderer stops drawing. Rides with
    /// [`Outcome::install_scene`], named separately because they are separate
    /// calls and the caller may own them in different places.
    pub hide_world: bool,
    /// The 5 -> 6 edge: portal space hidden, the world shown again.
    pub show_world: bool,
    /// `SetOverrideFovDistance(true, x)` — the override FOV distance for this
    /// frame, the `d` of [`set_vdst`]. The caller keeps it with
    /// [`apply_override`] and builds the frame's lens from it.
    pub set_view_distance: Option<f32>,
    /// `SetOverrideFovDistance(false, 0.0)` — the override is released
    /// entirely (the entry to `TAS_TUNNEL_CONTINUE`, and the end of the ladder).
    pub clear_view_distance: bool,
    /// Sound ids to play, in order.
    pub sounds: Vec<u32>,
    /// A new roll segment began, so [`PORTAL_SPACE_TEXT`] goes to the scroll.
    /// The first one is immediate — `BeginTeleportAnimation` zeroes both the
    /// segment's start and its duration, so the very first tunnel tick takes
    /// the "segment finished" arm (§3.3).
    pub scroll_line: bool,
    /// `CreatureMode::SetCameraDirection_Degrees((0, curAngle, 0))` — a ROLL
    /// about the camera's own look axis (§3.3.1, A·R177), never a yaw: the
    /// look direction is a constant; `curAngle` spins the picture about screen
    /// centre. `crate::tunnel::tunnel_camera` builds the frame from it.
    pub camera_roll_deg: f64,
    /// The `+0x62D` site: the end of `TAS_WORLD_FADE_IN`. Send `0x00A1`
    /// **through the ordering gate**, never raw.
    pub send_login_complete: bool,
    /// The `+0x672` site: the state is `TAS_OFF`, so an arrival that never
    /// started a ladder can complete. Also true on every idle tick, which is
    /// what drains §3.7.4.3's retry.
    pub at_off: bool,
}

impl Outcome {
    /// Whether this tick asks for anything at all.
    pub fn is_quiet(&self) -> bool {
        self.entered.is_empty()
            && !self.install_scene
            && !self.show_world
            && self.sounds.is_empty()
            && !self.scroll_line
            && !self.send_login_complete
    }
}

/// The ladder. One per client; `gmSmartBoxUI` owns retail's.
#[derive(Debug, Clone)]
pub struct PortalSpace {
    state: TeleportAnimState,
    /// `teleportTransitionStartTime` (+0x660) — the state's own stamp.
    transition_start: f64,
    /// `gameVDist` (+0x630) — the game lens as an override distance
    /// (`1/tan(fovY/2)`), saved on entry.
    game_vdist: f64,
    /// `teleportCurVDist` (+0x670) — the last value pushed through
    /// `SetOverrideFovDistance`.
    cur_vdist: f32,
    /// `CPlayerSystem::teleportInProgress` (+0x238) — the UI's own mirror,
    /// which the arrival arm compares SmartBox's derived answer against.
    ui_teleport_in_progress: bool,
    rot_start_time: f64,
    rot_duration: f64,
    rot_start_angle: f64,
    rot_end_angle: f64,
    rot_cur_angle: f64,
    /// Whether `m_pPortalSpace` is visible — the "install once" guard (§3.3).
    scene_visible: bool,
    /// `SetLogOffStarted()`'s latch (§3.1 entry A). `logOffRequested` and its
    /// time stay true for every tick after the 3.0 s delay, so without this the
    /// arm would re-`Begin` — restamping the ladder and replaying
    /// `Sound_UI_EnterPortal` — once a frame forever. The arm sets it; nothing
    /// in the ladder clears it, because a log-off does not come back.
    log_off_started: bool,
    /// When `set_sequence_animation`'s `CSequence::clear` last reset the
    /// tunnel's frame clock. `None` until the scene is installed.
    anim_epoch: Option<f64>,
}

impl Default for PortalSpace {
    fn default() -> PortalSpace {
        PortalSpace::new()
    }
}

impl PortalSpace {
    /// A ladder at `TAS_OFF` with nothing installed.
    pub fn new() -> PortalSpace {
        PortalSpace {
            state: TeleportAnimState::Off,
            transition_start: 0.0,
            game_vdist: 0.0,
            cur_vdist: 0.0,
            ui_teleport_in_progress: false,
            rot_start_time: 0.0,
            rot_duration: 0.0,
            rot_start_angle: 0.0,
            rot_end_angle: 0.0,
            rot_cur_angle: 0.0,
            scene_visible: false,
            log_off_started: false,
            anim_epoch: None,
        }
    }

    /// The current state.
    pub fn state(&self) -> TeleportAnimState {
        self.state
    }

    /// How long the current state has been up.
    pub fn elapsed(&self, now: f64) -> f64 {
        now - self.transition_start
    }

    /// Whether the tunnel scene is up.
    pub fn scene_visible(&self) -> bool {
        self.scene_visible
    }

    /// `gameVDist` — the view distance the world will be faded back to.
    pub fn game_view_distance(&self) -> f64 {
        self.game_vdist
    }

    /// The last view distance pushed through `SetOverrideFovDistance`.
    pub fn cur_view_distance(&self) -> f32 {
        self.cur_vdist
    }

    /// The tunnel camera's current `curAngle`, degrees — the ROLL about the
    /// look axis (§3.3.1).
    pub fn camera_roll_deg(&self) -> f64 {
        self.rot_cur_angle
    }

    /// `teleportObj.get_curr_frame_number()` (§3.4).
    ///
    /// The sequence was appended with `low_frame = 1` at
    /// [`TELEPORT_ANIM_FPS`] and loops, and `CSequence::clear` inside
    /// `set_sequence_animation` reset the clock when the scene was installed —
    /// so the phase at the moment `TAS_TUNNEL_CONTINUE` begins is set by **how
    /// long `TAS_TUNNEL` lasted**, which is the cell load. That is the whole
    /// reason portal space's length varies (§3.4).
    ///
    /// **The cycle is `physics/animation.md` §3.5's, not a modulo.**
    /// `AnimSequenceNode::set_animation_id` clamps `high_frame = −1` to
    /// `num_frames − 1`, so this node is `[low_frame, high_frame]` =
    /// `[1, 119]`; `update_internal` wraps when
    /// `floor(frame_number) > high_frame` and `advance_to_next_animation`
    /// reseeds `frame_number` from `get_starting_frame()` = `low_frame`
    /// forwards. So `frame_number` runs over `[1, 120)` and the drawn index
    /// `floor(frame_number)` over **1..=119** — 119 frames, **2.975 s**, and
    /// index 120 never occurs.
    ///
    /// **This is a correction, and it is worth stating plainly.** This function
    /// used to be `1 + (elapsed·40) mod 120`, which cycles 1..=120 in 3.000 s —
    /// `world/portalspace.md` §3.4's own aside *"120 frames at 40 fps = a 3.0 s
    /// loop"*. That aside is one frame out against §3.5's clamp, and the
    /// difference was invisible while nothing was posed off the number. It is
    /// not invisible now: `part_frame(120)` is `None` on a 120-frame record, and
    /// §3.10 says a `None` makes **every part keep its previous pose** — so the
    /// old cycle would have frozen the tunnel for one frame in every 120. The
    /// cost of the correction is that portal space's frame window recurs every
    /// 2.975 s instead of 3.000 s; §3.4's `[MIN, MAX]` band and §6's corpus mode
    /// are both far wider than 25 ms and neither moves.
    /// Whole animation frames advanced since the tunnel's epoch — `update_internal`'s
    /// crossings counted without the wrap (`None` before the epoch). Crossing number `k`
    /// leaves frame `TUNNEL_LOW_FRAME + k mod (TUNNEL_ANIM_FRAMES − TUNNEL_LOW_FRAME)`.
    pub fn tunnel_frames_elapsed(&self, now: f64) -> Option<i64> {
        let epoch = self.anim_epoch?;
        Some(((now - epoch) * f64::from(TELEPORT_ANIM_FPS)).floor() as i64)
    }

    pub fn tunnel_frame(&self, now: f64) -> f32 {
        let Some(epoch) = self.anim_epoch else {
            return TUNNEL_LOW_FRAME as f32;
        };
        let frames = ((now - epoch) * f64::from(TELEPORT_ANIM_FPS)).floor();
        // high_frame = num_frames - 1 (§3.5's `high_frame < 0` clamp).
        let span = f64::from(TUNNEL_ANIM_FRAMES - TUNNEL_LOW_FRAME);
        let phase = frames.rem_euclid(span);
        (f64::from(TUNNEL_LOW_FRAME) + phase) as f32
    }

    /// §3.4's `remaining`, seconds: `(u32)(120 - curr_frame) / FPS`.
    ///
    /// The subtraction is **loaded signed and fixed up by `+2^32` when
    /// negative** — read as unsigned — so a frame number past 120 produces a
    /// huge `remaining` that can never match the window. Reproduced, not
    /// "corrected".
    pub fn frames_remaining_secs(&self, now: f64) -> f64 {
        let d = (f64::from(TUNNEL_FRAME_COUNT) - f64::from(self.tunnel_frame(now))).trunc() as i64;
        let u = if d < 0 { d + (1i64 << 32) } else { d };
        u as f64 / f64::from(TELEPORT_ANIM_FPS)
    }

    /// `gmSmartBoxUI::BeginTeleportAnimation(state)` (§3.1).
    ///
    /// Captures `gameVDist` **only when the state was `TAS_OFF`**, so
    /// re-entering mid-ladder keeps the original world distance to fade back
    /// to; zeroes the four rotation doubles (which is what makes the first
    /// tunnel tick take the "segment finished" arm and emit the scroll line
    /// immediately); writes the state; stamps; plays `Sound_UI_EnterPortal`.
    fn begin(&mut self, state: TeleportAnimState, t: &Tick, out: &mut Outcome) {
        if self.state == TeleportAnimState::Off {
            self.game_vdist = t.world_view_distance;
        }
        self.rot_start_time = 0.0;
        self.rot_duration = 0.0;
        self.rot_start_angle = 0.0;
        self.rot_end_angle = 0.0;
        self.state = state;
        self.transition_start = t.now;
        out.entered.push(state);
        out.sounds.push(SOUND_UI_ENTER_PORTAL);
    }

    /// `gmSmartBoxUI::EndTeleportAnimation` (§3.1).
    ///
    /// **Its name is a lie: it is the entry to state 4.** It returns at once if
    /// the state is already `TAS_OFF`; otherwise it sets `TAS_TUNNEL_CONTINUE`,
    /// restamps, and *releases* the FOV override.
    fn end_teleport_animation(&mut self, t: &Tick, out: &mut Outcome) {
        if self.state == TeleportAnimState::Off {
            return;
        }
        self.state = TeleportAnimState::TunnelContinue;
        self.transition_start = t.now;
        out.entered.push(TeleportAnimState::TunnelContinue);
        out.clear_view_distance = true;
        out.set_view_distance = None;
    }

    /// One `gmSmartBoxUI::UseTime`.
    ///
    /// The whole machine is one `if` chain evaluated **in body order every
    /// tick** (§3), so more than one block can run in a single tick and a state
    /// entered by one can be left by a later one. The order here is the two
    /// entry arms (body `+0x034`, `+0x074`) and then §3's table order, which is
    /// what puts the `TAS_WORLD_FADE_IN` send (`+0x62D`) before the `TAS_OFF`
    /// site (`+0x672`) — the two offsets §3.7.4.2 pins. The interleaving of the
    /// middle blocks is not given by an offset in the spec and is taken from
    /// that table; nothing observable here depends on it, because each of the
    /// four fixed steps clamps its own ease at `t = 1.0`.
    pub fn tick(&mut self, t: &Tick, levels: &AnimLevels, rng: &mut dyn PortalRandom) -> Outcome {
        let mut out = Outcome::default();

        // --- entry A, body +0x034: the log-off arm. The TOP of the ladder, and
        // the only caller that ever runs it. `logOffRequested` and its time
        // already past; then `SetTeleportInProgress(true)`.
        if t.log_off_due && !self.log_off_started {
            self.begin(TeleportAnimState::WorldFadeOut, t, &mut out);
            self.ui_teleport_in_progress = true;
            self.log_off_started = true;
        }

        // --- entry B, body +0x074: the arrival arm. Fires on a DISAGREEMENT
        // between SmartBox's derived answer and the UI's own mirror.
        //
        // The `yes` branch writes the mirror (§4.1's trace: `SetTeleportInProgress(true)
        // ; BeginTeleportAnimation(TAS_TUNNEL)`); the `no` branch does NOT, which
        // is why §4.3 can say the log-off's standing disagreement "fires every
        // tick and does nothing" instead of resolving itself on the first one.
        if t.teleport_in_progress != self.ui_teleport_in_progress {
            if t.teleport_in_progress {
                self.ui_teleport_in_progress = true;
                // Skipping states 1 and 2 entirely: a login and a portal never
                // fade the world out, because there is nothing to fade out of.
                self.begin(TeleportAnimState::Tunnel, t, &mut out);
            } else if self.state == TeleportAnimState::Tunnel {
                self.end_teleport_animation(t, &mut out);
            }
        }

        // --- state 1: TAS_WORLD_FADE_OUT, exactly TELEPORT_ANIM_FADE_TIME.
        // The step runs on `elapsed >= K`, never on `< K` — `ah` bit 0 is C0,
        // set iff elapsed < K, and the JNZ SKIPS.
        if self.state == TeleportAnimState::WorldFadeOut
            && self.elapsed(t.now) >= TELEPORT_ANIM_FADE_TIME
        {
            self.state = TeleportAnimState::TunnelFadeIn;
            self.transition_start = t.now;
            out.entered.push(TeleportAnimState::TunnelFadeIn);
        }

        // --- state 2: TAS_TUNNEL_FADE_IN.
        if self.state == TeleportAnimState::TunnelFadeIn
            && self.elapsed(t.now) >= TELEPORT_ANIM_FADE_TIME
        {
            self.state = TeleportAnimState::Tunnel;
            self.transition_start = t.now;
            out.entered.push(TeleportAnimState::Tunnel);
        }

        // --- state 3: TAS_TUNNEL has no timer at all. It is left by the
        // arrival arm above, on the tick the cell load clears.

        // --- state 4: TAS_TUNNEL_CONTINUE (§3.4) — the only step with no fixed
        // length, and where almost all of portal space's duration lives.
        if self.state == TeleportAnimState::TunnelContinue {
            let elapsed = self.elapsed(t.now);
            if elapsed >= TELEPORT_ANIM_MIN_CONTINUE_TIME {
                let remaining = self.frames_remaining_secs(t.now);
                // MAX short-circuits the frame test rather than gating it.
                let ceiling = elapsed >= TELEPORT_ANIM_MAX_CONTINUE_TIME;
                let in_window = (TELEPORT_ANIM_FADE_TIME + FRAME_WINDOW_LOW_ADD) < remaining
                    && remaining < (TELEPORT_ANIM_FADE_TIME + FRAME_WINDOW_HIGH_ADD);
                if ceiling || in_window {
                    self.state = TeleportAnimState::TunnelFadeOut;
                    self.transition_start = t.now;
                    out.entered.push(TeleportAnimState::TunnelFadeOut);
                }
            }
        }

        // --- state 5: TAS_TUNNEL_FADE_OUT, and at its edge the swap back.
        if self.state == TeleportAnimState::TunnelFadeOut
            && self.elapsed(t.now) >= TELEPORT_ANIM_FADE_TIME
        {
            self.state = TeleportAnimState::WorldFadeIn;
            self.transition_start = t.now;
            out.entered.push(TeleportAnimState::WorldFadeIn);
            self.scene_visible = false;
            self.anim_epoch = None;
            out.show_world = true;
            out.sounds.push(SOUND_UI_EXIT_PORTAL);
        }

        // --- state 6, body +0x62D: TAS_WORLD_FADE_IN's edge. `0x00A1` goes out
        // HERE, then SetTeleportInProgress(false), TAS_OFF, and the override is
        // dropped entirely.
        if self.state == TeleportAnimState::WorldFadeIn
            && self.elapsed(t.now) >= TELEPORT_ANIM_FADE_TIME
        {
            out.send_login_complete = true;
            self.ui_teleport_in_progress = false;
            self.state = TeleportAnimState::Off;
            self.transition_start = t.now;
            out.entered.push(TeleportAnimState::Off);
            out.clear_view_distance = true;
            out.set_view_distance = None;
            self.cur_vdist = 0.0;
        }

        // --- the scene (§3.3), installed once while the state is any of 2..5
        // and the viewport is not already visible.
        if self.state.shows_tunnel() && !self.scene_visible {
            self.scene_visible = true;
            self.anim_epoch = Some(t.now);
            out.install_scene = true;
            out.hide_world = true;
        }

        // --- the roll walk (§3.3.1: curAngle rolls the picture about the look
        // axis) and the scroll line, every tick in those states.
        if self.state.shows_tunnel() {
            if self.rot_start_time + self.rot_duration > t.now {
                let progress = ((t.now - self.rot_start_time) / self.rot_duration) as f32;
                let level = levels.eased(progress);
                self.rot_cur_angle =
                    self.rot_start_angle + (self.rot_end_angle - self.rot_start_angle) * level;
            } else {
                // A new segment. `BeginTeleportAnimation` zeroed both fields, so
                // the FIRST tunnel tick lands here and the line is immediate.
                self.rot_cur_angle = self.rot_end_angle;
                self.rot_start_time = t.now;
                self.rot_duration = rng.rand_double(ROTATION_DURATION_MIN, ROTATION_DURATION_MAX);
                self.rot_start_angle = self.rot_cur_angle;
                self.rot_end_angle = rng.rand_double(0.0, 360.0);
                out.scroll_line = true;
            }
            out.camera_roll_deg = self.rot_cur_angle;
        }

        // --- the fade (§3.5). Not an alpha and not a far plane: `from + (to -
        // from) * level * 2^-10` pushed through SetOverrideFovDistance(true,
        // cur); the frame turns `cur` into a lens with `set_vdst`.
        if let Some((from, to)) = match self.state {
            TeleportAnimState::WorldFadeOut | TeleportAnimState::TunnelFadeOut => {
                Some((self.game_vdist, TRANSITION_VIEW_PLANE_DISTANCE))
            }
            TeleportAnimState::TunnelFadeIn | TeleportAnimState::WorldFadeIn => {
                Some((TRANSITION_VIEW_PLANE_DISTANCE, self.game_vdist))
            }
            _ => None,
        } {
            // A literal 1.0 REPLACES t when it is >= 1.0 — the clamp is a
            // substitution, not a branch around the maths.
            let mut p = (self.elapsed(t.now) / TELEPORT_ANIM_FADE_TIME) as f32;
            if p >= 1.0 {
                p = 1.0;
            }
            let cur = from + (to - from) * levels.eased(p);
            self.cur_vdist = cur as f32;
            out.set_view_distance = Some(self.cur_vdist);
            out.clear_view_distance = false;
        }

        // --- body +0x672: the TAS_OFF site. An arrival that never started a
        // ladder completes here, and this is also what drains §3.7.4.3's retry
        // once the ladder is over. The arrival latch is what stops it firing
        // twice for the arrival the +0x62D site just completed.
        out.at_off = self.state == TeleportAnimState::Off;

        out
    }

    /// Throw the ladder away wherever it is — §9 step 8.
    ///
    /// Retail's log-off ladder **never completes**: it needs at least 9.0 s
    /// from the request and the server answers `0xF653` in a median 5.1769 s,
    /// so the states past `TAS_TUNNEL_FADE_IN` are unreachable on that path
    /// (§4.3). A client must match that rather than the design — so the screen
    /// swap rides the server's answer and this is what the swap does to the
    /// ladder on its way out.
    pub fn abandon(&mut self) {
        *self = PortalSpace::new();
    }
}

#[cfg(test)]
mod tests;

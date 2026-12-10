//! The display size — `specs/ui/frontend.md` §3.2.1.
//!
//! Retail's pre-world screens present at 800×600 while the world runs at the
//! player's chosen resolution, and **the mode swap is not what does it**.
//! `UseNewMode` (§3.2) never touches the display; three code literals do, and
//! none of them is in `UIFlow`:
//!
//! | where | call | when |
//! |---|---|---|
//! | `gmClient::Init` | `ForceDisplayResolution(true, 800, 600)` | the body's **first** call, before a window exists |
//! | `gmGamePlayUI`'s constructor | `ForceDisplayResolution(false, 800, 600)` | before `SetupChildren`/`Show` |
//! | `gmGamePlayUI`'s destructor | `ForceDisplayResolution(true, 800, 600)`, iff `Device::m_bIsDone` is false | after the panel tree is torn down |
//!
//! Two consequences a client gets wrong if it models the swap instead:
//!
//! 1. **It is a RESOLUTION override, not a window size.** `LoadDisplayPreferences`
//!    fills the presentation from the player's stored preferences and then, under
//!    one `m_bUseForcedResolution` test, replaces exactly **two** fields — width
//!    and height. `FullScreen`, refresh rate, triple buffering, sync-to-refresh
//!    and antialiasing still come from the preferences. So a full-screen player
//!    gets the character list on a full-screen **800×600 mode**, and a client
//!    must not hardcode windowed. *(That arm is [NOT WITNESSED] — every retail
//!    capture we hold is windowed.)*
//! 2. **Resize-then-build, never the reverse.** §3.2 destroys the outgoing screen
//!    at step 2 and creates the incoming one at step 5, and both display changes
//!    sit inside `gmGamePlayUI`'s constructor and destructor — so the resize
//!    always lands *before* the incoming screen lays out. One law both ways: no
//!    screen is ever built against the wrong display. A client that resizes after
//!    building gets one frame of a mis-anchored screen retail never shows.
//!
//! And a third that is easy to conflate with the first: **AUTHORED 800×600 and
//! PRESENTED 800×600 are different facts.** Every pre-world layout is authored at
//! 800×600 and *nothing reads that field to set the display*; the two coincide on
//! these screens, which is exactly why a client tested only here cannot tell them
//! apart. [`PREWORLD`] is the presented size — the code literal — and the
//! authored size is the layout's own business.

/// The three code literals, all the same pair. `PUSH` immediates in the three
/// bodies above; no layout, property or preference supplies them.
pub const PREWORLD: (u32, u32) = (800, 600);

/// The hard floor under the preference itself: `LoadDisplayPreferences` returns
/// false — and **every caller aborts** — unless the packed `Display.Resolution`
/// (`(w<<16)|h`, `widgets.md` §4.11) is at least 800×600.
pub const FLOOR: (u32, u32) = (800, 600);

/// The windowed window style, for the record: `WS_CLIPCHILDREN | WS_CAPTION |
/// WS_SYSMENU | WS_MINIMIZEBOX`. **No `WS_THICKFRAME` and no
/// `WS_MAXIMIZEBOX`** — which is why retail's window cannot be dragged larger or
/// maximised, pre-world *or* in the world: the style comes from the preferences,
/// not from the mode. [`Presentation::resizable`] is that fact in the form winit
/// wants it.
pub const STYLE_WINDOWED: u32 = 0x02CA_0000;
/// The full-screen style: `WS_POPUP | WS_CLIPCHILDREN`.
pub const STYLE_FULLSCREEN: u32 = 0x8200_0000;

/// The player's stored display preferences — the half of them that reaches the
/// presentation. Refresh rate, triple buffering, sync-to-refresh and
/// antialiasing are preferences too and are equally *not* overridden by a force;
/// this client has no UI for them yet, so they are absent rather than modelled
/// as constants that would look like readings.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DisplayPreferences {
    /// `Display.Resolution`, unpacked. Subject to [`FLOOR`].
    pub resolution: (u32, u32),
    /// `FullScreen`. **Not** touched by a force: this is the field that puts the
    /// character list on a full-screen 800×600 mode for a full-screen player.
    pub full_screen: bool,
}

impl Default for DisplayPreferences {
    fn default() -> Self {
        DisplayPreferences {
            resolution: (1280, 720),
            full_screen: false,
        }
    }
}

impl DisplayPreferences {
    /// The packed form `widgets.md` §4.11 stores: `(w << 16) | h`.
    pub fn packed(&self) -> u32 {
        (self.resolution.0 << 16) | (self.resolution.1 & 0xFFFF)
    }

    /// Is this preference above §3.2.1's hard floor? A preference below it makes
    /// `LoadDisplayPreferences` return false and every caller abort — so a
    /// client that accepts one is accepting a state retail refuses to boot in.
    pub fn above_floor(&self) -> bool {
        self.resolution.0 >= FLOOR.0 && self.resolution.1 >= FLOOR.1
    }
}

/// Where `ChangePresentation`'s second `SetWindowPos` puts the window
/// (`ui/frontend.md` §3.2.1): the client size **grown by the frame metrics**,
/// then **centred and clamped into the work area** (`SPI_GETWORKAREA`).
///
/// `work` is the work area as `(x, y, w, h)`; `outer` is the window's OUTER size,
/// frame included — retail centres the grown rectangle, not the client area, and
/// a client that centres the client area sits half a title bar too high. Returns
/// the outer top-left.
///
/// The clamp is what makes it safe on a window as large as the screen: centring
/// alone would give a negative origin for a 2560×1440 window on a 2560×1440
/// monitor and push the title bar off the top, so the result is pinned to the
/// work-area origin whenever the window does not fit.
///
/// **[DERIVED — the work area itself.]** §3.2.1 names `SPI_GETWORKAREA`, which is
/// Win32; this client asks winit for the monitor and has no portable way to
/// subtract a taskbar. The caller passes the monitor rectangle, so on a screen
/// with a bottom taskbar our window sits about half its height lower than
/// retail's. The arithmetic below is the spec's; only the rectangle it is handed
/// is ours, and it is the whole of the divergence.
pub fn centre_in_work_area(work: (i32, i32, i32, i32), outer: (u32, u32)) -> (i32, i32) {
    let (wx, wy, ww, wh) = work;
    let (ow, oh) = (outer.0 as i32, outer.1 as i32);
    let x = wx + (ww - ow) / 2;
    let y = wy + (wh - oh) / 2;
    (x.max(wx), y.max(wy))
}

/// `RenderDevicePresentation` — what `LoadDisplayPreferences` fills and what the
/// window is then created or changed to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Presentation {
    pub width: u32,
    pub height: u32,
    pub full_screen: bool,
}

impl Presentation {
    /// The Win32 style literal this presentation is created with (§3.2.1).
    pub fn style(&self) -> u32 {
        if self.full_screen {
            STYLE_FULLSCREEN
        } else {
            STYLE_WINDOWED
        }
    }

    /// Whether the user can drag the window larger. Always **false**: the
    /// windowed style carries no `WS_THICKFRAME` and no `WS_MAXIMIZEBOX`, and
    /// that is a property of the style literal, not of which screen is up.
    pub fn resizable(&self) -> bool {
        false
    }

    pub fn size(&self) -> (u32, u32) {
        (self.width, self.height)
    }
}

/// `DoFrameSleep`'s ACTIVE arm, kernel32's `Sleep(0)` (`render/pipeline.md` §3.10.1.1 (1) step 4):
/// gives up the rest of the time slice; no limiter.
#[cfg(windows)]
fn sleep_zero() {
    // SAFETY: `Sleep` takes a plain count and touches no memory of ours.
    unsafe { windows_sys::Win32::System::Threading::Sleep(0) }
}

/// No kernel32 on this platform: the zero wait yields.
/// [DERIVED — platform: `render/pipeline.md` §3.10.1.1 (1) states Win32's `Sleep(0)`; another OS
/// yields through `std` — item PP3.]
#[cfg(not(windows))]
fn sleep_zero() {
    std::thread::yield_now();
}

/// `DoFrameSleep`'s inactive frame period, ms (`render/pipeline.md` §3.10.1, `[G] dfs.99`).
pub const INACTIVE_FRAME_MS: u64 = 99;

/// **Item PACE1** — the clock period retail's pad wakes on: **Windows' default timer period,
/// 15.625 ms (64 Hz)** — a platform constant, NOT a number in retail's binary
/// (`render/pipeline.md` §3.10.1.1 (2), (5); ADR 0005 D8). Retail never raises the period
/// outside a streaming movie, so its `Sleep(99 − elapsed)` ends on this grid: 7 ticks,
/// 109.375 ms, on a fast machine.
/// [DERIVED — platform: §3.10.1.1 (5) DECLARE — retail on a machine with another default (or
/// while a movie streams, at 1 ms) paces differently; ours pins the common default on every
/// backend and OS.]
pub const PLATFORM_TICK: std::time::Duration = std::time::Duration::from_nanos(15_625_000);

/// **Item PACE1** — how far short of the pad's end the high-resolution sleep stops before the
/// yield-spin finishes it (§3.10.1.1 CLIENT direction: *"`std::thread::sleep` to just short of
/// it, then yield-spin"*). Changes no wake time, only how much of the last millisecond spins.
/// [DERIVED — platform: §3.10.1.1 names the method, not the margin; one millisecond covers the
/// high-resolution waitable timer's late wake.]
const PAD_SPIN: std::time::Duration = std::time::Duration::from_millis(1);

/// **Item PACE1** — where an inactive pad ends, measured from the previous wake (`lastTime`),
/// given `elapsed` since it (`render/pipeline.md` §3.10.1.1 (1), (5)): `None` when `elapsed`
/// (whole ms, as `timeGetTime`'s difference) is ≥ 99 — the zero wait; else the request is
/// `r = 99 − elapsed` and the pad ends at the first point of the [`PLATFORM_TICK`] grid anchored
/// at the previous wake at or after `call + r`. Work under 10.4 ms → 7 ticks, 109.375 ms.
pub fn inactive_pad_end(elapsed: std::time::Duration) -> Option<std::time::Duration> {
    let elapsed_ms = elapsed.as_millis();
    if elapsed_ms >= u128::from(INACTIVE_FRAME_MS) {
        return None;
    }
    let request = std::time::Duration::from_millis(INACTIVE_FRAME_MS - elapsed_ms as u64);
    let tick = PLATFORM_TICK.as_nanos();
    let ticks = (elapsed + request).as_nanos().div_ceil(tick);
    Some(std::time::Duration::from_nanos((ticks * tick) as u64))
}

/// **Item PACE1** — wait until `deadline` on a high-resolution primitive, never on the process's
/// timer period (§3.10.1.1 CLIENT direction): `std::thread::sleep` (a high-resolution waitable
/// timer on Windows, `nanosleep` elsewhere) to [`PAD_SPIN`] short of it, then yield until it.
fn wait_until(deadline: std::time::Instant) {
    let left = deadline.saturating_duration_since(std::time::Instant::now());
    if let Some(coarse) = left.checked_sub(PAD_SPIN) {
        std::thread::sleep(coarse);
    }
    while std::time::Instant::now() < deadline {
        std::thread::yield_now();
    }
}

/// `Device`'s two display fields and the three calls that write them.
///
/// It owns no window: a caller asks it what the presentation should be and does
/// the resizing, which keeps §3.2.1's *decision* testable without a GPU.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Device {
    /// `m_bUseForcedResolution`.
    use_forced: bool,
    /// `m_nForcedWidth` / `m_nForcedHeight`. Written by **every** call including
    /// a release — the constructor's pair is stored and then unused, because it
    /// passes `false` and nothing reads the pair until the next force.
    forced: (u32, u32),
    /// `m_bIsDone` — the shutdown latch the destructor's re-force is guarded on,
    /// so leaving the world on the way out does not resize the window.
    is_done: bool,
    /// **Item FT7** — `Device::m_bIsActiveApp`, NEGATED so the default device is active:
    /// set by a focus loss or a minimize (`Deactivate`), cleared on activation.
    inactive: bool,
    /// **Item FT7** — `DoFrameSleep`'s `lastTime`: when the previous frame's sleep ended.
    frame_sleep_last: Option<std::time::Instant>,
    /// **Item FS2** — `Device::m_bToggleFullScreenMode` (`render/pipeline.md` §3.10.10 (5)):
    /// stored 1 by `WndProc`'s `WM_SYSKEYDOWN` / `VK_RETURN` arm, read and cleared once a
    /// frame by `DoEventLoop` after the message drain.
    toggle_full_screen_mode: bool,
    /// **Item FS2** — `Device::m_bAllowFullScreenMode`, NEGATED so the default device allows
    /// it (`.data` ships 1). Its only retail writer is `UIElement_Browser::SetVisible` (0
    /// while an embedded browser is visible), and this client has no embedded browser, so
    /// nothing writes it.
    forbid_full_screen_mode: bool,
    /// **Item EXT18** — a host's background pace: while set and the app is inactive, frames
    /// pad to this instead of retail's ~100 ms (`render/pipeline.md` §3.10.1.1). `None` (the
    /// default) is retail's pad. A bot steering or fighting in a background window needs
    /// more than nine frames a second; the player's own active window is never affected.
    background_pace: Option<std::time::Duration>,
    /// **Item EXT33** — a host's frame cap for the ACTIVE window (`None` = retail's `Sleep(0)`).
    foreground_pace: Option<std::time::Duration>,
}

impl Device {
    /// **Item EXT18** — a host asks for a background frame rate (`None` = retail's pad).
    pub fn set_background_pace(&mut self, fps: Option<u32>) {
        self.background_pace = fps
            .filter(|f| *f > 0)
            .map(|f| std::time::Duration::from_micros(1_000_000 / u64::from(f.min(240))));
    }

    /// **Item EXT33** — a host asks for a frame cap while the window is active (`None` = none, as
    /// retail: `Sleep(0)`, render/pipeline.md §3.10.1.1).
    pub fn set_foreground_pace(&mut self, fps: Option<u32>) {
        self.foreground_pace = fps
            .filter(|f| *f > 0)
            .map(|f| std::time::Duration::from_micros(1_000_000 / u64::from(f.min(240))));
    }

    pub fn new() -> Device {
        Device::default()
    }

    /// **Item FS2** — `WndProc`'s `WM_SYSKEYDOWN` arm with `wParam == VK_RETURN`
    /// (`render/pipeline.md` §3.10.10 (5)(a) step 3): the latch := 1. Called AFTER the key
    /// was forwarded to the input manager, for every such key-down — no `lParam` bit is
    /// tested, so an auto-repeat of a held Alt+Enter sets it again.
    pub fn set_toggle_full_screen_latch(&mut self) {
        self.toggle_full_screen_mode = true;
    }

    /// **Item FS2** — `DoEventLoop`'s block after the `PeekMessageA` drain (§3.10.10 (5)(b)
    /// `[D1]`): latch set, `Render::m_pRenderer` non-null AND `m_bIsActiveApp` →
    /// `Display.FullScreen` := `m_bAllowFullScreenMode` AND NOT `Display.FullScreen`, answered
    /// as `Some(new value)` for the caller to store in the preference's own byte; the latch is
    /// cleared on EVERY path, so a press while inactive (or before the renderer exists) is
    /// dropped, not deferred. `full_screen` is the preference as it stands.
    pub fn take_full_screen_toggle(&mut self, renderer: bool, full_screen: bool) -> Option<bool> {
        let latched = std::mem::take(&mut self.toggle_full_screen_mode);
        if latched && renderer && !self.inactive {
            Some(!self.forbid_full_screen_mode && !full_screen)
        } else {
            None
        }
    }

    /// `Device::m_bAllowFullScreenMode` (§3.2.1 / §3.10.10 (5)(d)).
    pub fn allow_full_screen_mode(&self) -> bool {
        !self.forbid_full_screen_mode
    }

    /// `Device::ForceDisplayResolution(force, w, h)`.
    ///
    /// Returns the presentation the device should now be at, or `None` when the
    /// call changes nothing — either because the preference is below [`FLOOR`]
    /// (every caller aborts) or because the device is already at the size this
    /// call would produce, which is the body's own early-out: *"a redundant
    /// force costs nothing"*.
    ///
    /// **One reading, stated rather than assumed.** §3.2.1 describes the
    /// early-out as "the device is already at the wanted size (it asks
    /// `RenderDevice` for the live width and height)". The *wanted* size is
    /// taken here to be the size the call will result in — the forced pair when
    /// forcing, the preference when releasing. The alternative reading (compare
    /// the live size against the pair in the arguments) would make
    /// `gmGamePlayUI`'s constructor a no-op, since it passes 800×600 while the
    /// device is at 800×600, and the world would never leave the pre-world size
    /// at all — which contradicts §3.2.1's own "the constructor releases the
    /// override, the display grows to the play resolution". If RE ever pins the
    /// comparison, this is the line it lands on.
    pub fn force_display_resolution(
        &mut self,
        force: bool,
        w: u32,
        h: u32,
        prefs: &DisplayPreferences,
        live: Option<(u32, u32)>,
    ) -> Option<Presentation> {
        self.forced = (w, h);
        self.use_forced = force;
        let want = self.load_display_preferences(prefs)?;
        if live == Some(want.size()) {
            return None;
        }
        Some(want)
    }

    /// `Device::LoadDisplayPreferences` — fill the presentation from the stored
    /// preferences, then, under one `m_bUseForcedResolution` test, replace
    /// **exactly two** fields.
    ///
    /// `None` is the body's `false` return, and §3.2.1 is explicit that every
    /// caller aborts on it.
    pub fn load_display_preferences(&self, prefs: &DisplayPreferences) -> Option<Presentation> {
        if !prefs.above_floor() {
            return None;
        }
        let mut p = Presentation {
            width: prefs.resolution.0,
            height: prefs.resolution.1,
            // Not overridden. Ever.
            full_screen: prefs.full_screen,
        };
        if self.use_forced {
            p.width = self.forced.0;
            p.height = self.forced.1;
        }
        Some(p)
    }

    /// `gmClient::Init`'s **first** call, before `Client::Init` has built a
    /// window: force 800×600, so `Device::Init` hands the already-overridden
    /// presentation straight to `CreateWindowExA`. There is no grow-then-shrink
    /// at boot — the window is *created* at 800×600 client size.
    pub fn gm_client_init(&mut self, prefs: &DisplayPreferences) -> Option<Presentation> {
        self.force_display_resolution(true, PREWORLD.0, PREWORLD.1, prefs, None)
    }

    /// `gmGamePlayUI`'s constructor: release the override **before**
    /// `SetupChildren`/`Show`, so the HUD is built against the play resolution
    /// and `widgets.md` §3.6's re-anchoring runs once, correctly.
    pub fn gameplay_ui_ctor(
        &mut self,
        prefs: &DisplayPreferences,
        live: Option<(u32, u32)>,
    ) -> Option<Presentation> {
        self.force_display_resolution(false, PREWORLD.0, PREWORLD.1, prefs, live)
    }

    /// `gmGamePlayUI`'s destructor: re-force 800×600 — **iff `m_bIsDone` is
    /// false**. The destructor *is* §3.2 step 2, so the display shrinks before
    /// the incoming selection screen is constructed at step 5; and the guard is
    /// why quitting from the world does not resize the window on the way out.
    pub fn gameplay_ui_dtor(
        &mut self,
        prefs: &DisplayPreferences,
        live: Option<(u32, u32)>,
    ) -> Option<Presentation> {
        if self.is_done {
            return None;
        }
        self.force_display_resolution(true, PREWORLD.0, PREWORLD.1, prefs, live)
    }

    /// `Device::Done()` — the epilogue's answer to its own element handler. Set
    /// it before tearing the world down and the destructor's re-force is
    /// skipped, which is the whole point of the guard.
    pub fn set_done(&mut self) {
        self.is_done = true;
    }

    pub fn is_done(&self) -> bool {
        self.is_done
    }

    /// **Item FT7** — `Device::m_bIsActiveApp` written: the window gained or lost the
    /// activation (a focus change; a minimize is `Deactivate`).
    pub fn set_active_app(&mut self, active: bool) {
        self.inactive = !active;
    }

    /// `Device::m_bIsActiveApp`.
    pub fn is_active_app(&self) -> bool {
        !self.inactive
    }

    /// **`Device::DoFrameSleep`** (`physics/frame.md` §3.7 W12, `render/pipeline.md`
    /// §3.10.1.1; items FT7, PACE1) — the frame's last call: **`Sleep(0)` while `m_bIsActiveApp`**
    /// (a yield, not a limiter); while inactive the frame is padded to `99 − elapsed` ms since the
    /// previous wake, the pad ending on retail's 64 Hz tick ([`inactive_pad_end`]: 7 ticks,
    /// 109.375 ms, ~9.14 fps in the background) whatever timer period this process runs at;
    /// `lastTime` is stamped AFTER the wait on both arms (§3.10.1.1 (1) step 5). Every frame loop
    /// calls it — the world's (`Client::UseTime`) and the pre-world screens' (`KeepUIAlive`) —
    /// and a focus loss, a minimise or a window drag is inactive alike.
    pub fn do_frame_sleep(&mut self) {
        if let (true, Some(pace)) = (self.inactive, self.background_pace) {
            // Item EXT18: the host's background pace in place of retail's pad.
            if let Some(last) = self.frame_sleep_last {
                if last.elapsed() < pace {
                    wait_until(last + pace);
                }
            }
        } else if self.inactive {
            if let Some(last) = self.frame_sleep_last {
                if let Some(end) = inactive_pad_end(last.elapsed()) {
                    wait_until(last + end);
                }
            }
        } else if let Some(pace) = self.foreground_pace {
            // Item EXT33: a host's cap for the active window.
            if let Some(last) = self.frame_sleep_last {
                if last.elapsed() < pace {
                    wait_until(last + pace);
                }
            }
        } else {
            sleep_zero();
        }
        self.frame_sleep_last = Some(std::time::Instant::now());
    }

    /// `m_bUseForcedResolution`.
    pub fn forcing(&self) -> bool {
        self.use_forced
    }

    /// `m_nForcedWidth` / `m_nForcedHeight`, whatever the last call stored.
    pub fn forced_pair(&self) -> (u32, u32) {
        self.forced
    }
}

/// **The precedence, and where it stops (item KM2b).** The preferences FILE is
/// the base — every registration seed when there is none (`ui/prefs.md` §2.2) —
/// and a CLI flag layers over it, the way retail's `-prefs` and its registry
/// variables layer. That is a rule about the STORE: what
/// `Display.Resolution`/`Display.FullScreen` are for this session, which is the
/// PLAY presentation and what shutdown writes back.
///
/// It is **not** the pre-world presentation. §3.2.1's force sits above the store
/// until `gmGamePlayUI`'s constructor releases it, and
/// [`Device::load_display_preferences`] is where the two meet: the forced pair
/// replaces exactly Width and Height, and every other field — `FullScreen` above
/// all — still comes from what this function resolved.
pub fn resolved(
    store: DisplayPreferences,
    cli_size: Option<(u32, u32)>,
    cli_full: Option<bool>,
) -> DisplayPreferences {
    DisplayPreferences {
        resolution: cli_size.unwrap_or(store.resolution),
        full_screen: cli_full.unwrap_or(store.full_screen),
    }
}

/// The player's stored **render** preferences — the half of `Render::
/// m_RenderPrefs` this client reads.
///
/// Two fields, and they are here rather than beside the loaders they feed for
/// the reason [`DisplayPreferences`] is: a preference is *stored state a
/// player chose*, not a parameter of a load. Keeping it in the lib is also
/// what makes it gateable — `xtask` reaches `crates/*/src/**` and reaches
/// nothing in a binary.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RenderPreferences {
    /// `Render.LandscapeDrawDistance` (`world/cells.md` §3.8) — **the outdoor
    /// load radius in landblocks**, used directly and never as an index. The
    /// shipped default is 8, so 17 × 17 = 289 blocks.
    pub landscape_draw_distance: i32,
    /// `Render.FieldOfView` (`world/portalspace.md` §1.2.1): a preference in
    /// DEGREES — static initialiser **90.0**, registered range 10..160 — held
    /// here as `SmartBox::m_fDefaultFovRadians` holds it, in **radians**
    /// (`SetDefaultFov` is `fld ; fmul π/180 ; fstp`). It is not the lens
    /// itself: [`Self::fov_y`] is.
    pub field_of_view: f32,
    /// `Render.LandscapeTextureDetail` (`ui/prefs.md`; `world/cells.md` §3.5.3;
    /// `render/pipeline.md` §3.7.2): the menu `VeryLow … VeryHigh` stores the
    /// REVERSED values `[4, 3, 2, 1, 0]`; seed **2** (Medium). Consumed by
    /// `Render::UpdateFromPreferences` as `ImgTex::fLandTextureScale =
    /// max(pref − 1, 0)` — the `ImageShift` index of the composited terrain
    /// surface's edge ([`Self::land_texture_scale`]). the reference ini holds 1
    /// (High = FULL_RES). Item WL1.
    pub landscape_texture_detail: u32,
    /// `Render.EnvironmentTextureDetail` (`ui/prefs.md`; `render/pipeline.md`
    /// §3.7.2; `dat/texture.md` §3.6 + §5): the same reversed five values,
    /// seed **1** (High). Its reader on the landscape path is
    /// `Render::ShouldDropHighDetail` — the high-detail SurfaceTexture slot is
    /// taken only when the high-res DAT is loaded AND this is 0 (VeryHigh),
    /// `world/cells.md` §7. the reference ini holds the seed.
    pub environment_texture_detail: u32,
    /// `Render.BuildingDetailTextures` (`ui/prefs.md`; `render/material.md` §3.7(c)):
    /// seed **True**, labelled *"Environment Detail Textures"*.
    /// `LScape::SetDetailTexturing(0, pref, pref, 0)` — building AND environment
    /// detail surfaces together, nothing else; their one visible effect is §3.7(j)'s
    /// inline draw inside a room mesh and a building shell. the reference ini holds the seed.
    pub building_detail_textures: bool,
    /// `Render.TextureFiltering` (`ui/prefs.md`; `render/pipeline.md` §3.7.1–
    /// §3.7.2): registered with 4 choices and a NULL values array, so the
    /// stored number is the choice INDEX — Bilinear 0, Trilinear 1 (seed),
    /// Sharp 2, Anisotropic 3 (the reference ini). `SetSamplerFilterMode`'s two
    /// rewrites and `BeginScene`'s per-frame bias read it. Item WL2.
    pub texture_filtering: u32,
    /// `Render.AutomaticDegrades` (`ui/prefs.md`; `world/envcell.md`
    /// §3.13.2.2): the adaptive degrade driver — registered seed **True**
    /// (`auto_update_deg_mul`'s `.data` byte); the reference ini holds False (the
    /// Config tab's Reset value). Item WL3.
    pub automatic_degrades: bool,
    /// `Render.GraphicsPerformance`: the manual LOD bias, −1 … +1, BSS seed
    /// 0.0 — what `get_degrade` reads when the driver is off.
    pub graphics_performance: f32,
    /// `Render.DegradeDistance`: metres subtracted from every part's viewer
    /// distance before the LOD thresholds, 0 … 100, seed 50.0.
    pub degrade_distance: f32,
    /// `Render.MultiPassAlpha` (`ui/prefs.md`, seed False): `render/material.md`
    /// §3.6 item 1's second clipmap pass. Applied as the process-wide
    /// `ac_render::material::multipass_alpha` by `Scene::update_from_preferences`.
    pub multipass_alpha: bool,
}

/// `Render.TextureFiltering`'s registered seed: 1, `Trilinear`.
pub const TEXTURE_FILTERING_DEFAULT: u32 = 1;

/// `Render.LandscapeTextureDetail`'s registered seed: 2, `Medium`.
pub const LANDSCAPE_TEXTURE_DETAIL_DEFAULT: u32 = 2;
/// `Render.EnvironmentTextureDetail`'s registered seed: 1, `High`.
pub const ENVIRONMENT_TEXTURE_DETAIL_DEFAULT: u32 = 1;
/// `Render.BuildingDetailTextures`' registered seed: True.
pub const BUILDING_DETAIL_TEXTURES_DEFAULT: bool = true;
/// The five registered values, `VeryLow … VeryHigh` (REVERSED).
pub const LANDSCAPE_TEXTURE_DETAIL_VALUES: [u32; 5] = [4, 3, 2, 1, 0];

/// `Render.FieldOfView`'s static initialiser, degrees (§1.2.1).
pub const FIELD_OF_VIEW_DEFAULT_DEG: f32 = 90.0;
/// `ui/widgets.md` §4.11's registered range for the preference, degrees.
pub const FIELD_OF_VIEW_RANGE_DEG: std::ops::RangeInclusive<f32> = 10.0..=160.0;

impl Default for RenderPreferences {
    fn default() -> Self {
        RenderPreferences {
            landscape_draw_distance: ac_world::lscape::LANDSCAPE_DRAW_DISTANCE_DEFAULT,
            field_of_view: FIELD_OF_VIEW_DEFAULT_DEG.to_radians(),
            landscape_texture_detail: LANDSCAPE_TEXTURE_DETAIL_DEFAULT,
            environment_texture_detail: ENVIRONMENT_TEXTURE_DETAIL_DEFAULT,
            building_detail_textures: BUILDING_DETAIL_TEXTURES_DEFAULT,
            texture_filtering: TEXTURE_FILTERING_DEFAULT,
            automatic_degrades: ac_render::lod::AUTOMATIC_DEGRADES_DEFAULT,
            graphics_performance: 0.0,
            degrade_distance: ac_render::lod::DEGRADE_DISTANCE_DEFAULT,
            multipass_alpha: false,
        }
    }
}

impl RenderPreferences {
    /// `Render`'s degrade globals at startup from the three preferences
    /// (`Render::Startup` overwrites each backing global from the store;
    /// `world/envcell.md` §3.13.2.2).
    pub fn lod(&self) -> ac_render::lod::Lod {
        ac_render::lod::Lod::new(
            self.automatic_degrades,
            self.graphics_performance,
            self.degrade_distance,
        )
    }

    /// `Render.AutomaticDegrades` from `0` / `1` (the ini's False / True).
    pub fn with_automatic_degrades(self, on: u32) -> Result<RenderPreferences, String> {
        match on {
            0 | 1 => Ok(RenderPreferences {
                automatic_degrades: on == 1,
                ..self
            }),
            _ => Err(format!(
                "{on} is not Render.AutomaticDegrades's 0 (False) or 1 (True)"
            )),
        }
    }

    /// `Render.GraphicsPerformance`, refused outside the slider's −1 … +1.
    pub fn with_graphics_performance(self, bias: f32) -> Result<RenderPreferences, String> {
        if !ac_render::lod::GRAPHICS_PERFORMANCE_RANGE.contains(&bias) {
            return Err(format!(
                "{bias} is outside Render.GraphicsPerformance's range {:?}",
                ac_render::lod::GRAPHICS_PERFORMANCE_RANGE
            ));
        }
        Ok(RenderPreferences {
            graphics_performance: bias,
            ..self
        })
    }

    /// `Render.DegradeDistance`, refused outside the slider's 0 … 100 m.
    pub fn with_degrade_distance(self, metres: f32) -> Result<RenderPreferences, String> {
        if !ac_render::lod::DEGRADE_DISTANCE_RANGE.contains(&metres) {
            return Err(format!(
                "{metres} is outside Render.DegradeDistance's range {:?}",
                ac_render::lod::DEGRADE_DISTANCE_RANGE
            ));
        }
        Ok(RenderPreferences {
            degrade_distance: metres,
            ..self
        })
    }

    /// **The lens** — `world/portalspace.md` §1.2 / `render/pipeline.md` §3.4:
    /// `SmartBox::RenderNormalMode` passes `m_fDefaultFovRadians / (aspect −
    /// 0.1)` to `Render::SetFOVRad`, and that scalar is `D3DXMatrixPerspectiveFovLH`'s
    /// `fovY` — a FULL VERTICAL angle in radians (§1.2.2, two witnesses). The
    /// tunnel's third arm is the same instructions (§1.2), so the world and the
    /// tunnel take one number from one function. At the shipped 90°: 72.973° at
    /// 4:3, **53.642°** at 16:9 (§1.2.5).
    ///
    /// `aspect` is the viewport's `w / h` (`ComputeAspectForViewport`'s
    /// square-pixel arm, §3.4).
    pub fn fov_y(&self, aspect: f32) -> f32 {
        self.field_of_view / (aspect - 0.1)
    }

    /// `Render.LandscapeTextureDetail` from a registered value, refused off the
    /// five-entry list (`ui/prefs.md`: the menu writes only `[4, 3, 2, 1, 0]`).
    pub fn with_landscape_texture_detail(self, detail: u32) -> Result<RenderPreferences, String> {
        if !LANDSCAPE_TEXTURE_DETAIL_VALUES.contains(&detail) {
            return Err(format!(
                "{detail} is not one of Render.LandscapeTextureDetail's values {:?} \
                 (VeryLow … VeryHigh, ui/prefs.md)",
                LANDSCAPE_TEXTURE_DETAIL_VALUES
            ));
        }
        Ok(RenderPreferences {
            landscape_texture_detail: detail,
            ..self
        })
    }

    /// `Render.EnvironmentTextureDetail` from a registered value, refused off
    /// the same five-entry list.
    pub fn with_environment_texture_detail(self, detail: u32) -> Result<RenderPreferences, String> {
        if !LANDSCAPE_TEXTURE_DETAIL_VALUES.contains(&detail) {
            return Err(format!(
                "{detail} is not one of Render.EnvironmentTextureDetail's values {:?} \
                 (VeryLow … VeryHigh, ui/prefs.md)",
                LANDSCAPE_TEXTURE_DETAIL_VALUES
            ));
        }
        Ok(RenderPreferences {
            environment_texture_detail: detail,
            ..self
        })
    }

    /// `Render.TextureFiltering` from its choice index, refused off the four.
    pub fn with_texture_filtering(self, index: u32) -> Result<RenderPreferences, String> {
        if ac_render::sampling::TextureFiltering::from_index(index).is_none() {
            return Err(format!(
                "{index} is not one of Render.TextureFiltering's choices 0 Bilinear / 1 Trilinear / \
                 2 Sharp / 3 Anisotropic (ui/prefs.md)"
            ));
        }
        Ok(RenderPreferences {
            texture_filtering: index,
            ..self
        })
    }

    /// What the texture path reads (`render/pipeline.md` §3.7.1–§3.7.2,
    /// `dat/texture.md` §3.6.1): the filtering choice and the environment
    /// detail's scale.
    pub fn texture_prefs(&self) -> ac_render::sampling::TexturePrefs {
        ac_render::sampling::TexturePrefs::from_preferences(
            self.texture_filtering,
            self.environment_texture_detail,
        )
        .expect("the store holds a registered index")
    }

    /// `Render::UpdateFromPreferences` → `ImgTex::fLandTextureScale`
    /// (`world/cells.md` §3.5.3, `render/pipeline.md` §3.7.2): the
    /// `ImageScaleType` the landscape merge bakes at.
    pub fn land_texture_scale(&self) -> ac_render::texmerge::ImageScale {
        ac_render::texmerge::ImageScale::from_landscape_texture_detail(
            self.landscape_texture_detail,
        )
    }

    /// The preference from a value in degrees, refused outside the registered
    /// range — the same shape as [`Self::with_draw_distance`].
    pub fn with_field_of_view_deg(self, degrees: f32) -> Result<RenderPreferences, String> {
        if !FIELD_OF_VIEW_RANGE_DEG.contains(&degrees) || !degrees.is_finite() {
            return Err(format!(
                "{degrees} is outside Render.FieldOfView's registered range {:?} degrees \
                 (portalspace.md §1.2.1)",
                FIELD_OF_VIEW_RANGE_DEG
            ));
        }
        Ok(RenderPreferences {
            field_of_view: degrees.to_radians(),
            ..self
        })
    }

    /// The preference from a choice the player made, refused unless it is one
    /// of the six shipped values.
    ///
    /// §3.8's list is a **choice list**, so a value off it is not a slider
    /// position retail could produce — and silently clamping one would put a
    /// landscape on screen that no retail client can show. The `Result` is
    /// what makes a wrong `--draw-distance` a message rather than a surprise.
    pub fn with_draw_distance(distance: i32) -> Result<RenderPreferences, String> {
        if !ac_world::lscape::LANDSCAPE_DRAW_DISTANCE_VALUES.contains(&distance) {
            return Err(format!(
                "{distance} is not one of Render.LandscapeDrawDistance's choices {:?} \
                 (cells.md §3.8)",
                ac_world::lscape::LANDSCAPE_DRAW_DISTANCE_VALUES
            ));
        }
        Ok(RenderPreferences {
            landscape_draw_distance: distance,
            ..RenderPreferences::default()
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// §3.8: the default is the *middle-ish* choice 8, and it is the value the
    /// six-entry list holds — asserted against the list rather than repeated,
    /// so a change to one cannot silently disagree with the other.
    #[test]
    fn the_shipped_draw_distance_is_a_choice_from_the_shipped_list() {
        let d = RenderPreferences::default().landscape_draw_distance;
        assert_eq!(d, 8);
        assert!(ac_world::lscape::LANDSCAPE_DRAW_DISTANCE_VALUES.contains(&d));
        assert_eq!(
            ac_world::lscape::LANDSCAPE_DRAW_DISTANCE_VALUES,
            [3, 5, 8, 11, 15, 25]
        );
    }

    /// `portalspace.md` §1.2.5's own table: 90° at 4:3 is 72.973°, at 16:9
    /// 53.642° — a full vertical angle, divided by (aspect − 0.1).
    #[test]
    fn the_lens_is_the_preference_over_aspect_minus_a_tenth() {
        let p = RenderPreferences::default();
        assert!((p.field_of_view.to_degrees() - 90.0).abs() < 1e-5);
        assert!((p.fov_y(4.0 / 3.0).to_degrees() - 72.973).abs() < 1e-3);
        assert!((p.fov_y(16.0 / 9.0).to_degrees() - 53.642).abs() < 1e-3);
        assert!(p.with_field_of_view_deg(9.0).is_err());
        assert!(p.with_field_of_view_deg(161.0).is_err());
        let wide = p.with_field_of_view_deg(120.0).unwrap();
        assert!((wide.field_of_view.to_degrees() - 120.0).abs() < 1e-4);
        assert_eq!(wide.landscape_draw_distance, p.landscape_draw_distance);
    }

    /// `ui/prefs.md`: the seed is 2 (Medium, HALF_RES merge sources), the
    /// registered values are the reversed five, the reference High (1) and VeryHigh
    /// (0) are both FULL_RES, and a value off the list is refused.
    #[test]
    fn landscape_texture_detail_is_the_registered_key() {
        use ac_render::texmerge::ImageScale;
        let p = RenderPreferences::default();
        assert_eq!(p.landscape_texture_detail, 2);
        assert_eq!(p.land_texture_scale(), ImageScale::HalfRes);
        for (v, scale) in [
            (0, ImageScale::FullRes),
            (1, ImageScale::FullRes),
            (2, ImageScale::HalfRes),
            (3, ImageScale::QuarterRes),
            (4, ImageScale::EighthRes),
        ] {
            let q = p
                .with_landscape_texture_detail(v)
                .expect("a registered value");
            assert_eq!(q.land_texture_scale(), scale);
            assert_eq!(q.landscape_draw_distance, p.landscape_draw_distance);
        }
        assert!(p.with_landscape_texture_detail(5).is_err());
        // The sibling key: seed 1 (High), same list.
        assert_eq!(p.environment_texture_detail, 1);
        assert_eq!(
            p.with_environment_texture_detail(0)
                .unwrap()
                .environment_texture_detail,
            0
        );
        assert!(p.with_environment_texture_detail(7).is_err());
        // `Render.TextureFiltering`: seed 1 Trilinear; the reference's 3 Anisotropic;
        // 4 is off the list.
        use ac_render::sampling::TextureFiltering;
        assert_eq!(p.texture_filtering, 1);
        assert_eq!(p.texture_prefs().filtering, TextureFiltering::Trilinear);
        assert_eq!(p.texture_prefs().env_scale, 0);
        assert_eq!(
            p.with_texture_filtering(3)
                .unwrap()
                .texture_prefs()
                .filtering,
            TextureFiltering::Anisotropic
        );
        assert!(p.with_texture_filtering(4).is_err());
    }

    /// A value off the choice list is refused, not clamped — including the
    /// old `DEFAULT_LOAD_RADIUS` of 1, which this replaces and which retail
    /// cannot express.
    #[test]
    fn a_draw_distance_off_the_choice_list_is_refused() {
        for good in [3, 5, 8, 11, 15, 25] {
            assert_eq!(
                RenderPreferences::with_draw_distance(good)
                    .expect("a shipped choice")
                    .landscape_draw_distance,
                good
            );
        }
        for bad in [0, 1, 2, 4, 9, 26, -1] {
            assert!(
                RenderPreferences::with_draw_distance(bad).is_err(),
                "{bad} was accepted"
            );
        }
    }

    fn prefs(w: u32, h: u32, full: bool) -> DisplayPreferences {
        DisplayPreferences {
            resolution: (w, h),
            full_screen: full,
        }
    }

    /// The boot force is the first thing that happens, and the window is
    /// therefore CREATED at 800×600 — no grow-then-shrink.
    #[test]
    fn the_boot_force_lands_before_the_window_exists() {
        let mut d = Device::new();
        let p = d
            .gm_client_init(&prefs(2560, 1440, false))
            .expect("the boot force yields a presentation");
        assert_eq!(p.size(), PREWORLD);
        assert!(d.forcing());
    }

    /// §3.2.1's headline: only WIDTH and HEIGHT are overridden. A full-screen
    /// player gets a full-screen 800×600 MODE, not a window.
    /// [NOT WITNESSED — every retail capture we hold is windowed.]
    #[test]
    fn a_force_overrides_exactly_two_fields() {
        let mut d = Device::new();
        let full = prefs(2560, 1440, true);
        let p = d.gm_client_init(&full).expect("presentation");
        assert_eq!(p.size(), PREWORLD, "the resolution is overridden");
        assert!(p.full_screen, "…and FullScreen is not");
        assert_eq!(p.style(), STYLE_FULLSCREEN);
        // The windowed player is the witnessed arm.
        let mut d = Device::new();
        let p = d.gm_client_init(&prefs(2560, 1440, false)).expect("p");
        assert!(!p.full_screen);
        assert_eq!(p.style(), STYLE_WINDOWED);
    }

    /// Neither style carries `WS_THICKFRAME` or `WS_MAXIMIZEBOX`.
    #[test]
    fn the_window_is_never_user_resizable() {
        let p = Presentation {
            width: 800,
            height: 600,
            full_screen: false,
        };
        assert!(!p.resizable());
        // WS_THICKFRAME (0x00040000) and WS_MAXIMIZEBOX (0x00010000) are absent.
        assert_eq!(STYLE_WINDOWED & 0x0005_0000, 0);
    }

    /// The hard floor: below 800×600 the load returns false and every caller
    /// aborts. A force cannot rescue it — the floor is under the *preference*.
    #[test]
    fn a_preference_below_the_floor_aborts_every_caller() {
        let mut d = Device::new();
        assert_eq!(d.gm_client_init(&prefs(640, 480, false)), None);
        assert_eq!(d.load_display_preferences(&prefs(800, 599, false)), None);
        assert_eq!(d.load_display_preferences(&prefs(799, 600, false)), None);
        assert!(d
            .load_display_preferences(&prefs(800, 600, false))
            .is_some());
        assert!(prefs(800, 600, false).above_floor());
    }

    /// §4.11's packing, both ways round.
    #[test]
    fn the_preference_packs_the_way_the_registry_stores_it() {
        assert_eq!(prefs(800, 600, false).packed(), (800 << 16) | 600);
        assert_eq!(prefs(2560, 1440, false).packed(), 0x0A00_05A0);
    }

    /// The whole round trip, in §3.2.1's order: boot forces; the gameplay
    /// constructor releases and the display GROWS before the HUD lays out; the
    /// destructor re-forces and it SHRINKS before the selection screen is built.
    #[test]
    fn the_round_trip_resizes_before_each_screen_is_built() {
        let p = prefs(2560, 1440, false);
        let mut d = Device::new();
        let boot = d.gm_client_init(&p).expect("boot");
        assert_eq!(boot.size(), (800, 600));

        let enter = d
            .gameplay_ui_ctor(&p, Some(boot.size()))
            .expect("the constructor releases the override");
        assert_eq!(enter.size(), (2560, 1440));
        assert!(!d.forcing());
        // …and the pair is still stored, unread, exactly as the body leaves it.
        assert_eq!(d.forced_pair(), PREWORLD);

        let leave = d
            .gameplay_ui_dtor(&p, Some(enter.size()))
            .expect("the destructor re-forces");
        assert_eq!(leave.size(), (800, 600));
        assert!(d.forcing());
    }

    /// "A redundant force costs nothing": a call that would land the device
    /// where it already is changes nothing.
    #[test]
    fn a_redundant_force_is_a_no_op() {
        let p = prefs(2560, 1440, false);
        let mut d = Device::new();
        d.gm_client_init(&p);
        assert_eq!(
            d.gameplay_ui_dtor(&p, Some((800, 600))),
            None,
            "already at 800x600"
        );
        d.gameplay_ui_ctor(&p, Some((800, 600)));
        assert_eq!(
            d.gameplay_ui_ctor(&p, Some((2560, 1440))),
            None,
            "already at the play size"
        );
    }

    /// The destructor's guard: shutting down does not resize on the way out.
    #[test]
    fn the_shutdown_latch_suppresses_the_destructors_reforce() {
        let p = prefs(2560, 1440, false);
        let mut d = Device::new();
        d.gm_client_init(&p);
        d.gameplay_ui_ctor(&p, Some((800, 600)));
        d.set_done();
        assert_eq!(
            d.gameplay_ui_dtor(&p, Some((2560, 1440))),
            None,
            "m_bIsDone is false is the guard; done means no resize"
        );
        assert!(!d.forcing(), "and the override is left released");
    }

    /// §3.2.1's placement: centred in the work area, and clamped to its origin
    /// when the window is at least as large as the screen.
    #[test]
    fn the_window_is_centred_and_clamped_into_the_work_area() {
        // An 800×600 client on a 2560×1440 screen, grown by a caption and two
        // fixed frames: the OUTER box is what gets centred.
        assert_eq!(
            centre_in_work_area((0, 0, 2560, 1440), (806, 639)),
            (877, 400)
        );
        // A work area that does not start at the origin carries its offset.
        assert_eq!(
            centre_in_work_area((100, 50, 2560, 1440), (806, 639)),
            (977, 450)
        );
        // As large as the screen: centring alone would be (0, 0) here and
        // NEGATIVE for anything larger, which is what puts a title bar off the
        // top. The clamp pins it to the work-area origin instead.
        assert_eq!(
            centre_in_work_area((0, 0, 2560, 1440), (2560, 1440)),
            (0, 0)
        );
        assert_eq!(
            centre_in_work_area((0, 0, 2560, 1440), (2576, 1479)),
            (0, 0)
        );
        assert_eq!(
            centre_in_work_area((100, 50, 2560, 1400), (2576, 1479)),
            (100, 50),
            "the clamp goes to the work area's own origin, not to the screen's"
        );
    }

    /// Item KM2b, the regression itself: KM2's precedence decides the STORE —
    /// the play presentation — and must not reach the pre-world one. With a
    /// store holding 2560×1440 and `--size 2560x1440`, the frontend's
    /// presentation is still 800×600, because the force sits above the store.
    #[test]
    fn the_cli_and_the_store_decide_the_play_size_not_the_preworld_one() {
        let store = prefs(2560, 1440, false);
        // No flag: the store is the whole answer.
        assert_eq!(resolved(store, None, None), store);
        // A flag layers over it, one field at a time.
        let r = resolved(store, Some((1280, 720)), None);
        assert_eq!(r.resolution, (1280, 720));
        assert!(!r.full_screen);
        assert!(resolved(store, None, Some(true)).full_screen);
        assert_eq!(resolved(store, None, Some(true)).resolution, (2560, 1440));
        // …and the pre-world presentation is 800×600 under every one of them.
        for cli in [None, Some((2560, 1440)), Some((1280, 720))] {
            let want = resolved(store, cli, None);
            let mut d = Device::new();
            assert_eq!(d.gm_client_init(&want).expect("boot").size(), PREWORLD);
        }
    }

    /// §3.2.1's own sentence: the force replaces exactly two fields, so a
    /// FULL-SCREEN preference reaches the pre-world presentation intact — a
    /// full-screen 800×600 mode, never a hardcoded window. This is the seed
    /// `ui/prefs.md` §3.2 ships (`Display.FullScreen` True), so it is the arm a
    /// fresh user-file folder takes.
    #[test]
    fn the_full_screen_preference_survives_the_force() {
        let store = prefs(2560, 1440, true);
        let mut d = Device::new();
        let boot = d.gm_client_init(&store).expect("boot");
        assert_eq!(boot.size(), PREWORLD);
        assert!(boot.full_screen, "the force replaces width and height only");
        // Item FS1 (U37): served as it stands — a full-screen 800×600 mode, the
        // pair never discarded (the KM2 regression) and never substituted.
        assert_eq!(boot.style(), STYLE_FULLSCREEN);
        // And the world entry the same way: the release yields the play size,
        // still full screen.
        let enter = d.gameplay_ui_ctor(&store, Some(PREWORLD)).expect("release");
        assert_eq!(enter.size(), (2560, 1440));
        assert!(enter.full_screen);
    }

    /// A pre-world layout is AUTHORED at 800×600 and nothing reads that field to    /// A pre-world layout is AUTHORED at 800×600 and nothing reads that field to
    /// set the display; this module is the presented size and knows nothing of
    /// any layout. The constant is here so the two never get conflated in code.
    #[test]
    fn the_presented_size_is_a_code_literal() {
        assert_eq!(PREWORLD, (800, 600));
        assert_eq!(FLOOR, PREWORLD);
    }
}

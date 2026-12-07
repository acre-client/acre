//! The Win32 half of `Device::ChangePresentation` and the window class —
//! `ui/frontend.md` §3.2.2 (A·R165), item PS3b.
//!
//! winit owns the window class and its resize call, and neither does what
//! retail's do: winit's `set_size` is `SetWindowPos(… SWP_ASYNCWINDOWPOS |
//! SWP_NOZORDER | SWP_NOREPOSITION | SWP_NOMOVE | SWP_NOACTIVATE)` — the old
//! client bits are COPIED into the enlarged window — and its class registers
//! `hbrBackground: 0`. Retail's second `SetWindowPos` passes **`SWP_NOCOPYBITS`
//! (0x100) and nothing else**, so the old bits are discarded; its class
//! `"Turbine Device Class"` carries `GetStockObject(BLACK_BRUSH)` with no
//! `CS_HREDRAW`/`CS_VREDRAW`, and `WM_ERASEBKGND` either paints nothing (device
//! ready, app active) or falls to `DefWindowProcA` and that black brush. The
//! one 60 Hz frame of the stretched selection screen (the recorded video, frame 94) is
//! the OS copy of those old bits.
//!
//! This module reaches the live window through its raw handle and does those
//! two things on it. No window is created and no device destroyed: retail's
//! swap is a `Reset` on the same `HWND`, and so is ours.

#[cfg(windows)]
mod imp {
    use windows_sys::Win32::Foundation::{HWND, RECT};
    use windows_sys::Win32::Graphics::Gdi::{GetStockObject, BLACK_BRUSH};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetClassLongPtrW, GetClientRect, GetWindowRect, SetClassLongPtrW, SetWindowPos,
        SystemParametersInfoW, GCLP_HBRBACKGROUND, HWND_NOTOPMOST, SPI_GETWORKAREA, SWP_NOCOPYBITS,
    };
    use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use winit::window::Window;

    /// §3.2.2: the move-and-size `SetWindowPos` passes `0x100` and nothing else.
    pub const RESIZE_FLAGS: u32 = SWP_NOCOPYBITS;

    /// `SetCapture(hwnd)` — mouse-look's 0 → 1 (`render/camera.md` §3.10 (d), item LR3).
    pub fn set_capture(window: &Window) {
        if let Some(h) = hwnd(window) {
            // SAFETY: `h` is the live window's HWND on its own (the UI) thread.
            unsafe {
                windows_sys::Win32::UI::Input::KeyboardAndMouse::SetCapture(h);
            }
        }
    }

    /// `ReleaseCapture()` — mouse-look's 1 → 0.
    pub fn release_capture() {
        // SAFETY: releases this thread's capture; no pointer is passed.
        unsafe {
            windows_sys::Win32::UI::Input::KeyboardAndMouse::ReleaseCapture();
        }
    }

    fn hwnd(window: &Window) -> Option<HWND> {
        match window.window_handle().ok()?.as_raw() {
            RawWindowHandle::Win32(h) => Some(h.hwnd.get() as HWND),
            _ => None,
        }
    }

    /// `Device::Deactivate`'s windowed arm (`render/pipeline.md` §3.10.10 (4), item PP3):
    /// `SetCursor(LoadCursorA(NULL, IDC_ARROW))` — the two calls, nothing kept.
    /// [DERIVED — platform: retail's `WM_SETCURSOR` arm is not stated; winit answers it with the
    /// window's cursor (ours, the game cursor), so the arrow lasts until the pointer next moves
    /// over the window.]
    pub fn set_arrow_cursor() {
        use windows_sys::Win32::UI::WindowsAndMessaging::{LoadCursorW, SetCursor, IDC_ARROW};
        // SAFETY: a stock system cursor (null instance), shared and never freed; `SetCursor`
        // takes the handle `LoadCursorW` returned.
        unsafe {
            SetCursor(LoadCursorW(std::ptr::null_mut(), IDC_ARROW));
        }
    }

    /// The window procedure winit installed, kept for the drag hook's pass-through.
    static NEXT_PROC: std::sync::atomic::AtomicIsize = std::sync::atomic::AtomicIsize::new(0);
    /// The last `WM_ENTERSIZEMOVE` / `WM_EXITSIZEMOVE` not yet taken: 0 none, 1 enter, 2 exit.
    static SIZE_MOVE: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);

    unsafe extern "system" fn size_move_proc(
        h: HWND,
        msg: u32,
        wparam: windows_sys::Win32::Foundation::WPARAM,
        lparam: windows_sys::Win32::Foundation::LPARAM,
    ) -> windows_sys::Win32::Foundation::LRESULT {
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            CallWindowProcW, WM_ENTERSIZEMOVE, WM_EXITSIZEMOVE,
        };
        match msg {
            WM_ENTERSIZEMOVE => SIZE_MOVE.store(1, std::sync::atomic::Ordering::Relaxed),
            WM_EXITSIZEMOVE => SIZE_MOVE.store(2, std::sync::atomic::Ordering::Relaxed),
            // `ui/frontend.md` §3.2.1 (A·R491 [F1], item WIN1): `Device::WndProc` takes the
            // focus on the four button-downs (0x201 / 0x204 / 0x207 / 0x20B), then falls into
            // its mouse-move handling — here, the pass-through to winit's procedure below.
            0x201 | 0x204 | 0x207 | 0x20B => {
                // SAFETY: `h` is this window's own HWND, on its own thread.
                unsafe {
                    windows_sys::Win32::UI::Input::KeyboardAndMouse::SetFocus(h);
                }
            }
            _ => {}
        }
        let next = NEXT_PROC.load(std::sync::atomic::Ordering::Relaxed);
        // SAFETY: `next` is the window's own procedure as `SetWindowLongPtrW` returned it,
        // installed before this one could run; the four arguments are passed through.
        unsafe {
            CallWindowProcW(
                std::mem::transmute::<isize, windows_sys::Win32::UI::WindowsAndMessaging::WNDPROC>(
                    next,
                ),
                h,
                msg,
                wparam,
                lparam,
            )
        }
    }

    /// The WndProc's `WM_ENTERSIZEMOVE` / `WM_EXITSIZEMOVE` arms (§3.10.10 (4), windowed:
    /// Deactivate / Activate; item PP3) and its button-down `SetFocus` (`ui/frontend.md`
    /// §3.2.1, item WIN1) — winit does none of them, so the window's procedure is chained once
    /// and every message passes through to winit's. Answers whether it was installed.
    pub fn hook_size_move(window: &Window) -> bool {
        use windows_sys::Win32::UI::WindowsAndMessaging::{SetWindowLongPtrW, GWLP_WNDPROC};
        let Some(h) = hwnd(window) else { return false };
        if NEXT_PROC.load(std::sync::atomic::Ordering::Relaxed) != 0 {
            return true;
        }
        // SAFETY: `h` is the live window's HWND on its own thread; `size_move_proc` has the
        // WNDPROC signature and forwards every message to the procedure this call returns,
        // which is stored before any message can reach the new one (same thread, no pump here).
        unsafe {
            let prev = SetWindowLongPtrW(h, GWLP_WNDPROC, size_move_proc as *const () as isize);
            NEXT_PROC.store(prev, std::sync::atomic::Ordering::Relaxed);
            prev != 0
        }
    }

    /// The drag edge since the last call: `Some(false)` = the drag began (Deactivate),
    /// `Some(true)` = it ended (Activate), `None` = neither.
    pub fn take_size_move() -> Option<bool> {
        match SIZE_MOVE.swap(0, std::sync::atomic::Ordering::Relaxed) {
            1 => Some(false),
            2 => Some(true),
            _ => None,
        }
    }

    /// `WNDCLASS.hbrBackground = GetStockObject(BLACK_BRUSH)` (§3.2.2, `[G11]`),
    /// set on the class of the live window. Answers whether the class now reads
    /// back the black brush, or `None` when the window has no Win32 handle.
    pub fn set_class_background_black(window: &Window) -> Option<bool> {
        let h = hwnd(window)?;
        // SAFETY: `h` is the live window's own HWND (taken from winit's handle
        // on this thread); the stock brush is process-lifetime and never freed;
        // `SetClassLongPtrW`/`GetClassLongPtrW` read and write one class slot.
        unsafe {
            let black = GetStockObject(BLACK_BRUSH);
            SetClassLongPtrW(h, GCLP_HBRBACKGROUND, black as isize);
            Some(GetClassLongPtrW(h, GCLP_HBRBACKGROUND) == black as usize)
        }
    }

    /// Whether the window's class currently carries the stock black brush.
    pub fn class_background_is_black(window: &Window) -> Option<bool> {
        let h = hwnd(window)?;
        // SAFETY: as above — two reads of process-lifetime objects.
        unsafe {
            Some(GetClassLongPtrW(h, GCLP_HBRBACKGROUND) == GetStockObject(BLACK_BRUSH) as usize)
        }
    }

    /// `Device::Init` rows 7–11 (`ui/frontend.md` §3.2.1 "Boot show and activation", A·R491,
    /// item WIN1): on the window just created, before the device exists and once only —
    /// `ShowWindow(SW_SHOWNORMAL)` (a literal; the launch show-state is never read),
    /// `UpdateWindow`, `SetForegroundWindow`, `SetActiveWindow`, then `SetWindowPos(windowed ?
    /// HWND_NOTOPMOST : HWND_TOPMOST, 0, 0, 0, 0, 0x153)` — no size, no move, no activate.
    /// Whether Windows' foreground lock grants the `SetForegroundWindow` is the OS's decision,
    /// as it is for retail; nothing here works around a refusal. Answers whether there was a
    /// Win32 handle to call them on.
    pub fn boot_show_and_activate(window: &Window, full_screen: bool) -> bool {
        use windows_sys::Win32::Graphics::Gdi::UpdateWindow;
        use windows_sys::Win32::System::Threading::GetCurrentProcessId;
        use windows_sys::Win32::UI::Input::KeyboardAndMouse::SetActiveWindow;
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            GetForegroundWindow, GetWindowThreadProcessId,
        };
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            SetForegroundWindow, ShowWindow, HWND_TOPMOST, SW_SHOWNORMAL,
        };
        let Some(h) = hwnd(window) else { return false };
        // SAFETY: `h` is the live window's HWND on its own (the UI) thread; the five calls
        // take the handle and literals only; the FGLOG1 reads take a handle and a local.
        let (granted, fg, fg_pid) = unsafe {
            ShowWindow(h, SW_SHOWNORMAL);
            UpdateWindow(h);
            let granted = SetForegroundWindow(h);
            SetActiveWindow(h);
            SetWindowPos(
                h,
                if full_screen {
                    HWND_TOPMOST
                } else {
                    HWND_NOTOPMOST
                },
                0,
                0,
                0,
                0,
                BOOT_ZORDER_FLAGS,
            );
            let fg = GetForegroundWindow();
            let mut fg_pid = 0u32;
            if !fg.is_null() {
                GetWindowThreadProcessId(fg, &mut fg_pid);
            }
            (granted, fg, fg_pid)
        };
        // Item FGLOG1 — a diagnostic line, no behaviour: did Windows grant the activation,
        // and who holds the foreground right after.
        let ours = fg == h;
        // SAFETY: no arguments; the calling process's id.
        let own_pid = unsafe { GetCurrentProcessId() };
        let holder = if ours {
            String::new()
        } else if fg.is_null() {
            " (no foreground window)".to_string()
        } else if fg_pid == own_pid {
            format!(" (foreground hwnd {fg:p} is another window of this process)")
        } else {
            format!(" (foreground hwnd {fg:p} belongs to pid {fg_pid})")
        };
        eprintln!(
            "boot activation (ui/frontend.md §3.2.1, FGLOG1): SetForegroundWindow returned {}, \
             foreground is ours: {ours}{holder}",
            if granted != 0 {
                "TRUE"
            } else {
                "FALSE (refused)"
            }
        );
        super::mark_boot_activation();
        true
    }

    /// Row 11's flag word: `SWP_NOSIZE | SWP_NOMOVE | SWP_NOACTIVATE | SWP_SHOWWINDOW |
    /// SWP_NOCOPYBITS` (§3.2.1).
    pub const BOOT_ZORDER_FLAGS: u32 = 0x153;
    /// `ChangePresentation`'s first `SetWindowPos` flag word: `SWP_NOSIZE | SWP_NOMOVE |
    /// SWP_NOZORDER | SWP_FRAMECHANGED` (§3.2.1, A·R491 [P1]).
    pub const FRAME_CHANGE_FLAGS: u32 = 0x27;

    /// `Device::ChangePresentation`'s first `SetWindowPos` (§3.2.1 / §3.2.2): after the
    /// restyle, `(HWND_NOTOPMOST, 0, 0, 0, 0, 0x27)` — the frame change, which moves and sizes
    /// nothing. Answers whether there was a Win32 handle.
    pub fn change_presentation_frame(window: &Window) -> bool {
        let Some(h) = hwnd(window) else { return false };
        // SAFETY: `h` is the live window's HWND on its own thread; handle and literals only.
        unsafe {
            SetWindowPos(h, HWND_NOTOPMOST, 0, 0, 0, 0, FRAME_CHANGE_FLAGS);
        }
        true
    }

    /// `Device::ChangePresentation`'s restyle word for a full-screen presentation
    /// (`ui/frontend.md` §3.2.2): `0x7F360000 + 0x12CA0000` = **`0x92000000`**
    /// (`WS_POPUP | WS_VISIBLE | WS_CLIPCHILDREN`) — §3.2.1's `0x82000000` plus `WS_VISIBLE`.
    pub const STYLE_FULL_SCREEN_VISIBLE: u32 = 0x9200_0000;

    /// The windowed style word the window carried when it was restyled full screen — winit's,
    /// written back when the presentation is windowed again (item FS1).
    static WINDOWED_STYLE: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(0);
    /// The window carries [`STYLE_FULL_SCREEN_VISIBLE`] (item FS1).
    static POPUP_STYLED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    /// The live presentation's `FullScreen` (`RenderDevice +0x10`): a mode
    /// [`set_display_mode`] set and has not given back.
    static MODE_SET: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    /// The primary display is in the presentation's mode right now (item FS2): cleared by
    /// [`suspend_display_mode`] while the full-screen window is deactivated, set again by
    /// [`resume_display_mode`].
    static MODE_APPLIED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    /// The presentation's mode `(w, h, hz)` as [`set_display_mode`] last set it — what
    /// [`resume_display_mode`] re-enters. Packed `w << 40 | h << 16 | hz`.
    static PRESENTATION_MODE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

    /// Whether the live presentation is full screen (item FS1).
    pub fn is_full_screen() -> bool {
        MODE_SET.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// `Device::ChangePresentation`'s `SetWindowLongA(GWL_STYLE, style)` for the full-screen
    /// arm (`ui/frontend.md` §3.2.2, item FS1): full screen → [`STYLE_FULL_SCREEN_VISIBLE`],
    /// every time, the windowed word saved first; windowed after full screen → the saved
    /// windowed word back. A windowed presentation that was windowed is winit's
    /// (`play::app::set_window_style_for`) and is not touched here. The caller's frame change
    /// ([`change_presentation_frame`]) makes it take. Answers whether there was a Win32 handle.
    pub fn restyle_full_screen(window: &Window, full_screen: bool) -> bool {
        use std::sync::atomic::Ordering::Relaxed;
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            GetWindowLongW, SetWindowLongW, GWL_STYLE,
        };
        let Some(h) = hwnd(window) else { return false };
        // SAFETY: `h` is the live window's HWND on its own thread; one style slot is read and
        // written.
        unsafe {
            if full_screen {
                if !POPUP_STYLED.swap(true, Relaxed) {
                    WINDOWED_STYLE.store(GetWindowLongW(h, GWL_STYLE), Relaxed);
                }
                SetWindowLongW(h, GWL_STYLE, STYLE_FULL_SCREEN_VISIBLE as i32);
            } else if POPUP_STYLED.swap(false, Relaxed) {
                SetWindowLongW(h, GWL_STYLE, WINDOWED_STYLE.load(Relaxed));
            }
        }
        true
    }

    /// The display-mode half of `ResetDevice`'s full-screen `Reset` (`ui/widgets.md`
    /// §4.11.4.1 "Full screen instead of windowed", `render/pipeline.md` §3.10.2; item FS1):
    /// `Some((w, h, hz))` changes the primary display (retail's default adapter) to the
    /// `w × h` 32-bit mode — the X8R8G8B8 mode `Display.Resolution` names — at `hz`
    /// (`Display.RefreshRate`; 0 = the display's default, as `FullScreen_RefreshRateInHz` 0
    /// is), through GDI's `ChangeDisplaySettingsExW(CDS_FULLSCREEN)`: a temporary mode, the
    /// desktop's own stays in the registry. `None` restores the desktop mode when one was
    /// set. `Err` carries the `DISP_CHANGE_*` code; nothing changed.
    /// [DERIVED — platform: retail's mode change is the D3D9 runtime's, inside
    /// `IDirect3DDevice9::Reset` with `Windowed` false; this client has no D3D9 device and
    /// changes the mode itself, before the swap chain is re-made at the mode's size.]
    pub fn set_display_mode(mode: Option<(u32, u32, u32)>) -> Result<(), i32> {
        use std::sync::atomic::Ordering::Relaxed;
        let Some((w, h, hz)) = mode else {
            if MODE_SET.swap(false, Relaxed) && MODE_APPLIED.swap(false, Relaxed) {
                restore_desktop_mode()?;
            }
            return Ok(());
        };
        apply_display_mode(w, h, hz)?;
        PRESENTATION_MODE.store(
            (u64::from(w) << 40) | (u64::from(h) << 16) | u64::from(hz),
            Relaxed,
        );
        MODE_SET.store(true, Relaxed);
        MODE_APPLIED.store(true, Relaxed);
        Ok(())
    }

    /// `ChangeDisplaySettingsExW(NULL, &{w, h, 32 bpp, hz}, CDS_FULLSCREEN)` — the primary
    /// display into the mode. `Err` carries the `DISP_CHANGE_*` code; nothing changed.
    fn apply_display_mode(w: u32, h: u32, hz: u32) -> Result<(), i32> {
        use windows_sys::Win32::Graphics::Gdi::{
            ChangeDisplaySettingsExW, CDS_FULLSCREEN, DEVMODEW, DISP_CHANGE_SUCCESSFUL,
            DM_BITSPERPEL, DM_DISPLAYFREQUENCY, DM_PELSHEIGHT, DM_PELSWIDTH,
        };
        // SAFETY: `DEVMODEW` is plain old data; all-zero is a valid value, and `dmSize` is set
        // before the call as the API requires.
        let mut dm: DEVMODEW = unsafe { std::mem::zeroed() };
        dm.dmSize = std::mem::size_of::<DEVMODEW>() as u16;
        dm.dmPelsWidth = w;
        dm.dmPelsHeight = h;
        dm.dmBitsPerPel = 32;
        dm.dmFields = DM_PELSWIDTH | DM_PELSHEIGHT | DM_BITSPERPEL;
        if hz != 0 {
            dm.dmDisplayFrequency = hz;
            dm.dmFields |= DM_DISPLAYFREQUENCY;
        }
        // SAFETY: null device = the primary display; `dm` is a live stack local the call
        // only reads.
        let r = unsafe {
            ChangeDisplaySettingsExW(
                std::ptr::null(),
                &dm,
                std::ptr::null_mut(),
                CDS_FULLSCREEN,
                std::ptr::null(),
            )
        };
        if r != DISP_CHANGE_SUCCESSFUL {
            return Err(r);
        }
        Ok(())
    }

    /// `ChangeDisplaySettingsExW(NULL, NULL, …)` — the primary display back to its registry
    /// (desktop) mode.
    fn restore_desktop_mode() -> Result<(), i32> {
        use windows_sys::Win32::Graphics::Gdi::{ChangeDisplaySettingsExW, DISP_CHANGE_SUCCESSFUL};
        // SAFETY: null device and null mode = the primary display back to its registry mode;
        // no pointer of ours is passed.
        let r = unsafe {
            ChangeDisplaySettingsExW(
                std::ptr::null(),
                std::ptr::null(),
                std::ptr::null_mut(),
                0,
                std::ptr::null(),
            )
        };
        if r != DISP_CHANGE_SUCCESSFUL {
            return Err(r);
        }
        Ok(())
    }

    /// Item FS2 — the D3D9 runtime's half of a full-screen focus loss (`render/pipeline.md`
    /// §3.10.10 (5)(f), CLIENT 6): the desktop's display mode given back while the
    /// presentation STAYS full screen (`is_full_screen` unchanged, the mode remembered for
    /// [`resume_display_mode`]). Answers whether a mode was applied to give back; a second
    /// call while suspended does nothing. A refused restore is said by the caller (`Err`).
    pub fn suspend_display_mode() -> Result<bool, i32> {
        use std::sync::atomic::Ordering::Relaxed;
        if !MODE_SET.load(Relaxed) || !MODE_APPLIED.swap(false, Relaxed) {
            return Ok(false);
        }
        restore_desktop_mode().map(|()| true)
    }

    /// Item FS2 — the runtime's `Reset` on re-activation (§3.10.10 (5)(f) step 4): the
    /// presentation's UNCHANGED mode re-entered. Answers whether a suspended mode was
    /// re-applied (the caller then presents the three black frames); nothing when the
    /// presentation is windowed or the mode is already up. `Err` carries `DISP_CHANGE_*`
    /// (the mode stays suspended; retail `exit(1)`s on a failed `Reset` — ADR 0005 D5 says
    /// it instead).
    pub fn resume_display_mode() -> Result<bool, i32> {
        use std::sync::atomic::Ordering::Relaxed;
        if !MODE_SET.load(Relaxed) || MODE_APPLIED.load(Relaxed) {
            return Ok(false);
        }
        let m = PRESENTATION_MODE.load(Relaxed);
        let (w, h, hz) = (
            (m >> 40) as u32,
            ((m >> 16) & 0xFF_FFFF) as u32,
            (m & 0xFFFF) as u32,
        );
        apply_display_mode(w, h, hz)?;
        MODE_APPLIED.store(true, Relaxed);
        Ok(true)
    }

    /// Item FS2 — the runtime's minimise of the focus window on a full-screen focus loss
    /// (§3.10.10 (5)(f): `WM_SIZE(SIZE_MINIMIZED)` then reaches retail's `Deactivate`):
    /// `ShowWindow(SW_MINIMIZE)`. Answers whether there was a Win32 handle.
    pub fn minimize_window(window: &Window) -> bool {
        use windows_sys::Win32::UI::WindowsAndMessaging::{ShowWindow, SW_MINIMIZE};
        let Some(h) = hwnd(window) else { return false };
        // SAFETY: `h` is the live window's HWND on its own thread; handle and a literal.
        unsafe {
            ShowWindow(h, SW_MINIMIZE);
        }
        true
    }

    /// `Device::ChangePresentation`'s second `SetWindowPos` (§3.2.2 `[G5]`):
    /// the client size grown by the frame, the window's CENTRE preserved
    /// (the outgoing presentation is windowed), clamped into `SPI_GETWORKAREA`
    /// (too wide → `work.left − frame`), `HWND_NOTOPMOST` (windowed), and
    /// **`SWP_NOCOPYBITS` alone** — the old client bits discarded, never copied.
    /// The frame metrics are the live window's own (`GetWindowRect −
    /// GetClientRect`), which for this window's fixed frame is what retail's
    /// `SM_CXFIXEDFRAME`/`SM_CYCAPTION` arithmetic produces.
    ///
    /// `at` (item AI1, ADR 0005 D7 `WindowStyle=Borderless`) replaces the
    /// centred-and-clamped place with that top-left; the size is unchanged.
    ///
    /// Item FS1 (U37, `ui/widgets.md` §4.11.4.1 "Full screen instead of windowed"): a
    /// FULL-SCREEN presentation is `HWND_TOPMOST` at the mode's size — the popup has no frame,
    /// and the window covers the primary display whose mode [`set_display_mode`] changed, at
    /// its origin (0, 0); `at` does not apply. When the OUTGOING presentation was full screen
    /// the windowed arm centres on `SM_CXSCREEN × SM_CYSCREEN` instead of the old rectangle
    /// (§3.2.2 `[G5]`), read after the display mode is restored.
    ///
    /// Answers the client size the window has afterwards, or `None` when there
    /// is no Win32 handle.
    pub fn change_presentation_resize(
        window: &Window,
        client_w: u32,
        client_h: u32,
        at: Option<(i32, i32)>,
        full_screen: bool,
        outgoing_full_screen: bool,
    ) -> Option<(u32, u32)> {
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            GetSystemMetrics, HWND_TOPMOST, SM_CXSCREEN, SM_CYSCREEN,
        };
        let h = hwnd(window)?;
        let mut wr = RECT {
            left: 0,
            top: 0,
            right: 0,
            bottom: 0,
        };
        let mut cr = RECT {
            left: 0,
            top: 0,
            right: 0,
            bottom: 0,
        };
        let mut work = RECT {
            left: 0,
            top: 0,
            right: 0,
            bottom: 0,
        };
        // SAFETY: `h` is the live window's HWND on its own thread; the three
        // RECTs are stack locals the calls fill; `SystemParametersInfoW` with
        // `SPI_GETWORKAREA` writes exactly one RECT.
        unsafe {
            if GetWindowRect(h, &mut wr) == 0 || GetClientRect(h, &mut cr) == 0 {
                return None;
            }
            if SystemParametersInfoW(SPI_GETWORKAREA, 0, (&mut work as *mut RECT).cast(), 0) == 0 {
                work = RECT {
                    left: 0,
                    top: 0,
                    right: i32::MAX / 2,
                    bottom: i32::MAX / 2,
                };
            }
            let frame_w = (wr.right - wr.left) - (cr.right - cr.left);
            let frame_h = (wr.bottom - wr.top) - (cr.bottom - cr.top);
            let frame_x = frame_w / 2;
            let w = client_w as i32 + frame_w;
            let hh = client_h as i32 + frame_h;
            if full_screen {
                // The mode's rectangle: the primary display's origin, W x H, topmost.
                SetWindowPos(
                    h,
                    HWND_TOPMOST,
                    0,
                    0,
                    client_w as i32,
                    client_h as i32,
                    RESIZE_FLAGS,
                );
                if GetClientRect(h, &mut cr) == 0 {
                    return None;
                }
                return Some((
                    (cr.right - cr.left).max(1) as u32,
                    (cr.bottom - cr.top).max(1) as u32,
                ));
            }
            // §3.2.2 `[G5]`: centred on the screen when the outgoing presentation was full
            // screen, else on the old window rectangle.
            let (cx, cy) = if outgoing_full_screen {
                (
                    GetSystemMetrics(SM_CXSCREEN) / 2,
                    GetSystemMetrics(SM_CYSCREEN) / 2,
                )
            } else {
                ((wr.left + wr.right) / 2, (wr.top + wr.bottom) / 2)
            };
            let mut x = cx - w / 2;
            let mut y = cy - hh / 2;
            // Clamp into the work area: past the right/bottom edge pull back;
            // wider than the area → `work.left − frame` (§3.2.2's own arm).
            if x + w > work.right {
                x = work.right - w;
            }
            if y + hh > work.bottom {
                y = work.bottom - hh;
            }
            if x < work.left {
                x = if w > work.right - work.left {
                    work.left - frame_x
                } else {
                    work.left
                };
            }
            if y < work.top {
                y = work.top;
            }
            // Item AI1 (ADR 0005 D7): a borderless window is placed at its monitor's
            // top-left, the same size, so a monitor-resolution client fits the screen.
            if let Some((ax, ay)) = at {
                (x, y) = (ax, ay);
            }
            SetWindowPos(h, HWND_NOTOPMOST, x, y, w, hh, RESIZE_FLAGS);
            if GetClientRect(h, &mut cr) == 0 {
                return None;
            }
            Some((
                (cr.right - cr.left).max(1) as u32,
                (cr.bottom - cr.top).max(1) as u32,
            ))
        }
    }
}

/// The edit control's three OS calls — `ui/widgets.md` §4.5.2 item 6 (the blink period)
/// and §4.5.4 item 6 (`Device::SendStringToClipboard` / `GetStringFromClipboard`).
#[cfg(windows)]
mod edit_imp {
    use windows_sys::Win32::Foundation::{GlobalFree, HWND};
    use windows_sys::Win32::System::DataExchange::{
        CloseClipboard, EmptyClipboard, GetClipboardData, IsClipboardFormatAvailable,
        OpenClipboard, SetClipboardData,
    };
    use windows_sys::Win32::System::Memory::{
        GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE, GMEM_ZEROINIT,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::GetCaretBlinkTime;
    use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use winit::window::Window;

    /// `CF_UNICODETEXT` — the wide branch (`Device::m_nOSVersion == 2`).
    const CF_UNICODETEXT: u32 = 13;

    fn hwnd(window: &Window) -> HWND {
        match window.window_handle().map(|h| h.as_raw()) {
            Ok(RawWindowHandle::Win32(h)) => h.hwnd.get() as HWND,
            _ => std::ptr::null_mut(),
        }
    }

    /// `GetCaretBlinkTime()` — the user's caret blink time in milliseconds, UNSIGNED.
    pub fn caret_blink_time_ms() -> u32 {
        // SAFETY: a parameterless user32 query with no out-pointers.
        unsafe { GetCaretBlinkTime() }
    }

    /// `Device::SendStringToClipboard(s)`: `GlobalAlloc(GMEM_MOVEABLE | GMEM_ZEROINIT)`
    /// of the wide string plus its terminator, `OpenClipboard(m_hWnd)`, `EmptyClipboard`,
    /// `SetClipboardData(CF_UNICODETEXT)`, `CloseClipboard`.
    pub fn send_string_to_clipboard(window: &Window, s: &str) {
        let wide: Vec<u16> = s.encode_utf16().chain(std::iter::once(0)).collect();
        let bytes = wide.len() * 2;
        // SAFETY: the block is `bytes` long and written only through the pointer
        // `GlobalLock` returned for it, before `GlobalUnlock`; ownership passes to the
        // clipboard on a successful `SetClipboardData` and is freed here otherwise. The
        // clipboard is opened and closed on this (the window's) thread.
        unsafe {
            let mem = GlobalAlloc(GMEM_MOVEABLE | GMEM_ZEROINIT, bytes);
            if mem.is_null() {
                return;
            }
            let p = GlobalLock(mem) as *mut u16;
            if p.is_null() {
                GlobalFree(mem);
                return;
            }
            std::ptr::copy_nonoverlapping(wide.as_ptr(), p, wide.len());
            GlobalUnlock(mem);
            if OpenClipboard(hwnd(window)) == 0 {
                GlobalFree(mem);
                return;
            }
            EmptyClipboard();
            if SetClipboardData(CF_UNICODETEXT, mem).is_null() {
                GlobalFree(mem);
            }
            CloseClipboard();
        }
    }

    /// `Device::GetStringFromClipboard`: `IsClipboardFormatAvailable(CF_UNICODETEXT)`,
    /// `OpenClipboard(m_hWnd)`, `GetClipboardData`, the wide string up to its
    /// terminator, `CloseClipboard`. `None` when the clipboard holds no text.
    pub fn get_string_from_clipboard(window: &Window) -> Option<String> {
        // SAFETY: the handle is the clipboard's own and is only read between
        // `GlobalLock` and `GlobalUnlock`, up to its NUL terminator, while the
        // clipboard is open on this thread.
        unsafe {
            if IsClipboardFormatAvailable(CF_UNICODETEXT) == 0 {
                return None;
            }
            if OpenClipboard(hwnd(window)) == 0 {
                return None;
            }
            let h = GetClipboardData(CF_UNICODETEXT);
            let mut out = None;
            if !h.is_null() {
                let p = GlobalLock(h) as *const u16;
                if !p.is_null() {
                    let mut n = 0usize;
                    while *p.add(n) != 0 {
                        n += 1;
                    }
                    out = Some(String::from_utf16_lossy(std::slice::from_raw_parts(p, n)));
                    GlobalUnlock(h);
                }
            }
            CloseClipboard();
            out
        }
    }
}

#[cfg(windows)]
pub use edit_imp::{caret_blink_time_ms, get_string_from_clipboard, send_string_to_clipboard};

/// Item LNXCLIP2: the character a keystroke types, as `WM_CHAR` would deliver it. Windows
/// turns Ctrl + a letter into its control character (Ctrl+V → 0x16), which
/// `CharacterHandler` refuses (`ui/widgets.md` §4.5.4), and winit passes that through.
/// Off Windows winit hands over the plain letter, so Ctrl+V pasted and then typed a 'v';
/// this restores the control character (Ctrl without Alt, ASCII letters only).
/// [DERIVED — platform: the § states Win32's `WM_CHAR` only; same characters reach the field.]
pub fn typed_char(c: char, ctrl: bool, alt: bool) -> char {
    if cfg!(not(windows)) && ctrl && !alt && c.is_ascii_alphabetic() {
        char::from(c as u8 & 0x1F)
    } else {
        c
    }
}

/// The `CInputManager` constructor's two queries — `ui/framework.md` §3.11.7 item 4
/// (item KR1): `SPI_GETKEYBOARDDELAY` (0x16) and `SPI_GETKEYBOARDSPEED` (0x0A), each
/// `None` when its query fails.
#[cfg(windows)]
mod input_imp {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        SystemParametersInfoA, SPI_GETKEYBOARDDELAY, SPI_GETKEYBOARDSPEED,
    };

    fn query(action: u32) -> Option<u32> {
        let mut v: u32 = 0;
        // SAFETY: both actions write exactly one UINT through `pvParam`, a stack local.
        let ok = unsafe { SystemParametersInfoA(action, 0, (&mut v as *mut u32).cast(), 0) };
        (ok != 0).then_some(v)
    }

    pub fn keyboard_repeat_values() -> (Option<u32>, Option<u32>) {
        (query(SPI_GETKEYBOARDDELAY), query(SPI_GETKEYBOARDSPEED))
    }

    /// `CInputManager`'s three startup reads — `ui/framework.md` §3.11.1 (item DBL1):
    /// `GetDoubleClickTime()`, `GetSystemMetrics(SM_CXDOUBLECLK)`,
    /// `GetSystemMetrics(SM_CYDOUBLECLK)`, as Windows answers them (the halving is the
    /// caller's, `ac_ui::input::Timing::from_system`).
    pub fn double_click_values() -> (u32, i32, i32) {
        use windows_sys::Win32::UI::Input::KeyboardAndMouse::GetDoubleClickTime;
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            GetSystemMetrics, SM_CXDOUBLECLK, SM_CYDOUBLECLK,
        };
        // SAFETY: three parameterless / index-only user32 queries with no out-pointers.
        unsafe {
            (
                GetDoubleClickTime(),
                GetSystemMetrics(SM_CXDOUBLECLK),
                GetSystemMetrics(SM_CYDOUBLECLK),
            )
        }
    }
}

#[cfg(windows)]
pub use input_imp::{double_click_values, keyboard_repeat_values};

/// The display's enumerated modes as `(width, height, bits per pixel)`, for
/// `Device::InitializeDisplayPreferences`' resolution list (`ui/widgets.md` §4.11.1,
/// item OP1). Retail walks the Direct3D adapter's modes; this client has no D3D9 device
/// and reads the primary display's through GDI's `EnumDisplaySettingsW`.
/// [DERIVED — the mode source; the filter, dedupe, order and the empty fallback are the
/// caller's, as stated]
#[cfg(windows)]
pub fn display_modes(_: Option<&winit::window::Window>) -> Vec<(u32, u32, u32)> {
    use windows_sys::Win32::Graphics::Gdi::{EnumDisplaySettingsW, DEVMODEW};
    let mut out = Vec::new();
    let mut i = 0u32;
    loop {
        // SAFETY: `DEVMODEW` is plain old data; all-zero is a valid value, and `dmSize`
        // is set before the call as the API requires.
        let mut dm: DEVMODEW = unsafe { std::mem::zeroed() };
        dm.dmSize = std::mem::size_of::<DEVMODEW>() as u16;
        // SAFETY: a null device name means the current display; `dm` is a live stack
        // local the call writes through.
        let ok = unsafe { EnumDisplaySettingsW(std::ptr::null(), i, &mut dm) };
        if ok == 0 {
            break;
        }
        out.push((dm.dmPelsWidth, dm.dmPelsHeight, dm.dmBitsPerPel));
        i += 1;
    }
    out
}

/// Item LNXRES1 — the resolution list off Windows, as `(w, h, 32)`: the window's current
/// monitor's `video_modes()` sizes (X11 lists the real modes; Wayland usually only the current
/// one), the monitor's own size, and [`STANDARD_SIZES`] that fit inside the monitor. No monitor
/// (no window yet, or none reported) → empty, the caller's stated fallback. The filter, dedupe
/// and pixel-count order stay the caller's (`resolution_entries`); nothing here puts the
/// monitor's size first. [DERIVED — platform: `ui/widgets.md` §4.11.1 states the D3D adapter's
/// `EnumAdapterModes` walk; this platform has no D3D9 adapter, and Wayland exposes no
/// switchable modes, so the standard sizes stand in for the modes a display would list.]
/// Item LNXRES2: the monitor is the window's current one, else the primary (always `None`
/// on Wayland), else the first available — `current_monitor()` is `None` until the window is
/// mapped, which is why the caller rebuilds the list once the window has one.
#[cfg(not(windows))]
pub fn display_modes(window: Option<&winit::window::Window>) -> Vec<(u32, u32, u32)> {
    let Some(m) = window.and_then(|w| {
        w.current_monitor()
            .or_else(|| w.primary_monitor())
            .or_else(|| w.available_monitors().next())
    }) else {
        return Vec::new();
    };
    let ms = m.size();
    let mut out: Vec<(u32, u32, u32)> = m
        .video_modes()
        .map(|v| (v.size().width, v.size().height, 32))
        .collect();
    out.push((ms.width, ms.height, 32));
    out.extend(
        STANDARD_SIZES
            .iter()
            .filter(|&&(w, h)| w <= ms.width && h <= ms.height)
            .map(|&(w, h)| (w, h, 32)),
    );
    out
}

/// Item LNXRES1: the standard sizes offered off Windows, those that fit the monitor.
#[cfg(not(windows))]
const STANDARD_SIZES: [(u32, u32); 19] = [
    (800, 600),
    (1024, 768),
    (1152, 864),
    (1280, 720),
    (1280, 800),
    (1280, 960),
    (1280, 1024),
    (1366, 768),
    (1440, 900),
    (1600, 900),
    (1600, 1200),
    (1680, 1050),
    (1920, 1080),
    (1920, 1200),
    (2560, 1080),
    (2560, 1440),
    (2560, 1600),
    (3440, 1440),
    (3840, 2160),
];

/// The full-screen presentation's W × H for the `w × h` preference: on Windows the mode of
/// that size is set (item FS1), so the pair is answered unchanged.
#[cfg(windows)]
pub fn full_screen_size(_: &winit::window::Window, w: u32, h: u32) -> (u32, u32) {
    (w, h)
}

/// Item LNXFS1 — off Windows the full-screen presentation is the preference's W × H too
/// (pre-world the forced 800 × 600): the window is the platform's borderless full screen at
/// the monitor's size, Wayland cannot change display modes, and `BackBuffer::flip` scales
/// the W × H frame to fill it, as the monitor scales retail's frame after its mode change
/// (`client/docs/LINUX-NOTES.md` round 2b T5). Supersedes LNXWIN1's native-size rule.
#[cfg(not(windows))]
pub fn full_screen_size(_: &winit::window::Window, w: u32, h: u32) -> (u32, u32) {
    (w, h)
}

/// Item FGLOG1 — when the boot activation ran, so the first focus events after it can be
/// timed against it.
static BOOT_ACTIVATION_AT: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
/// FGLOG1: the first gained (bit 0) and first lost (bit 1) `Focused` event have been logged.
static FOCUS_LOGGED: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);

fn mark_boot_activation() {
    let _ = BOOT_ACTIVATION_AT.set(std::time::Instant::now());
}

/// Item FGLOG1 — a diagnostic line, no behaviour: the first `Focused(true)` and the first
/// `Focused(false)` the window sees after the boot activation (`ui/frontend.md` §3.2.1), so a
/// focus taken away after a granted activation shows in the launch log.
pub fn note_focus_event(active: bool) {
    let bit = if active { 1 } else { 2 };
    if FOCUS_LOGGED.fetch_or(bit, std::sync::atomic::Ordering::Relaxed) & bit != 0 {
        return;
    }
    let after = BOOT_ACTIVATION_AT
        .get()
        .map(|t| format!("{} ms", t.elapsed().as_millis()))
        .unwrap_or_else(|| "? ms (no boot activation recorded)".to_string());
    eprintln!(
        "boot activation (ui/frontend.md §3.2.1, FGLOG1): first focus {} event, {after} after \
         the activation",
        if active { "GAINED" } else { "LOST" }
    );
}

#[cfg(windows)]
pub use imp::{
    boot_show_and_activate, change_presentation_frame, change_presentation_resize,
    class_background_is_black, hook_size_move, is_full_screen, minimize_window, release_capture,
    restyle_full_screen, resume_display_mode, set_arrow_cursor, set_capture,
    set_class_background_black, set_display_mode, suspend_display_mode, take_size_move,
    RESIZE_FLAGS,
};

#[cfg(not(windows))]
mod imp {
    use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
    use winit::window::{Fullscreen, Window};
    /// No Win32 on this platform: the flag word is reported as absent.
    pub const RESIZE_FLAGS: u32 = 0;
    /// Item LNXWIN1: whether the presentation is full screen — what [`set_display_mode`]
    /// last recorded, read by [`is_full_screen`].
    static MODE_SET: AtomicBool = AtomicBool::new(false);
    /// Item LNXWIN2: whether the window was last SENT to the platform's full screen
    /// ([`restyle_full_screen`] `true`, or [`change_presentation_resize`]'s Borderless fit) —
    /// what was asked, where winit's `fullscreen()` reports the last compositor configure,
    /// which lands later. A size request while this is set is the platform's to drop
    /// (LNXWIN1), so no pending size is kept for it.
    static PLATFORM_FS: AtomicBool = AtomicBool::new(false);
    /// Item LNXWIN2: the window was last sent to the platform's full screen.
    pub fn platform_full_screen_requested() -> bool {
        PLATFORM_FS.load(Relaxed)
    }
    pub fn set_class_background_black(_: &Window) -> Option<bool> {
        None
    }
    pub fn class_background_is_black(_: &Window) -> Option<bool> {
        None
    }
    /// Item LNXWIN1: no Win32 move-and-size on this platform, so `None` — the caller's
    /// `request_inner_size` fallback runs (item LNXWIN2: synchronous on Wayland, where a
    /// stateful configure makes it answer the old size and a later configure can override it;
    /// asynchronous on X11, where `Resized` finishes it) and the `Resized` event re-makes the
    /// swap chain at the client size the window got
    /// ([`crate::play::resolution::swap_chain_follows_window`]).
    /// ADR 0005 D7, windowed: a Borderless in-world window (`at` is `Some` exactly then)
    /// whose presentation equals its monitor's size goes to the platform's borderless full
    /// screen on that monitor — D7's "a monitor-resolution window fits the screen", and the
    /// one way Wayland places it. Any other windowed size stays an undecorated window whose
    /// position is the platform's (Wayland ignores `set_outer_position`; X11 honours it).
    /// Item LNXFS1, full screen: NO size request — the platform's full screen has the
    /// monitor's size (its configure lands later and `Resized` follows it); the client
    /// answered is the window's now, and the W × H presentation is scaled into it by
    /// `BackBuffer::flip`. [DERIVED — platform: §3.2.2 `[G5]`'s `SetWindowPos` placement is
    /// Win32's.]
    pub fn change_presentation_resize(
        window: &Window,
        client_w: u32,
        client_h: u32,
        at: Option<(i32, i32)>,
        full_screen: bool,
        _outgoing_full_screen: bool,
    ) -> Option<(u32, u32)> {
        if full_screen {
            let s = window.inner_size();
            return Some((s.width, s.height));
        }
        if at.is_some() {
            let monitor = window
                .current_monitor()
                .or_else(|| window.primary_monitor());
            let fits = monitor
                .as_ref()
                .is_some_and(|m| (m.size().width, m.size().height) == (client_w, client_h));
            if fits {
                PLATFORM_FS.store(true, Relaxed);
                window.set_fullscreen(Some(Fullscreen::Borderless(monitor)));
            }
        }
        None
    }
    /// Item LNXWIN1 — `Device::ChangePresentation`'s full-screen restyle through the platform
    /// layer: `true` → the platform's borderless full screen over the window's current
    /// monitor (`ui/frontend.md` §3.2.2's `0x92000000` is Win32's); `false` → the plain
    /// window back, when it was full screen (a Borderless-at-monitor-size window included, so
    /// the logout resize leaves full screen before the titled 800×600 comes back).
    /// [DERIVED — platform]
    pub fn restyle_full_screen(window: &Window, full_screen: bool) -> bool {
        if full_screen {
            PLATFORM_FS.store(true, Relaxed);
            window.set_fullscreen(Some(Fullscreen::Borderless(window.current_monitor())));
        } else if PLATFORM_FS.swap(false, Relaxed) || window.fullscreen().is_some() {
            window.set_fullscreen(None);
        }
        true
    }
    /// Item LNXWIN1 — no display-mode change on this platform (Wayland has none): entering
    /// full screen SUCCEEDS with no mode change, the window being [`restyle_full_screen`]'s
    /// borderless full screen, and the W × H presentation is scaled to it (item LNXFS1,
    /// `BackBuffer::flip`). `Some` records the state [`is_full_screen`] reads; `None` clears
    /// it. [DERIVED — platform, item FS1: the § states the D3D9 / Win32 mode change only.]
    pub fn set_display_mode(mode: Option<(u32, u32, u32)>) -> Result<(), i32> {
        MODE_SET.store(mode.is_some(), Relaxed);
        Ok(())
    }
    /// Whether the live presentation is full screen (item LNXWIN1; FS1's reader).
    pub fn is_full_screen() -> bool {
        MODE_SET.load(Relaxed)
    }
    /// No display mode off Windows (item FS1), so none to suspend (item FS2).
    pub fn suspend_display_mode() -> Result<bool, i32> {
        Ok(false)
    }
    /// No display mode off Windows (item FS1), so none to resume (item FS2).
    pub fn resume_display_mode() -> Result<bool, i32> {
        Ok(false)
    }
    /// Item FS2: the platform layer's minimise.
    pub fn minimize_window(window: &Window) -> bool {
        window.set_minimized(true);
        true
    }
    /// §3.2.1's boot show and activation through the platform layer's nearest calls: shown,
    /// focused (winit's `focus_window` — its synthetic Alt press is Windows-only), and the
    /// window level normal (windowed) or always-on-top (full screen). [DERIVED — platform,
    /// item WIN1: the § states Win32's calls only.]
    pub fn boot_show_and_activate(window: &Window, full_screen: bool) -> bool {
        use winit::window::WindowLevel;
        window.set_visible(true);
        window.focus_window();
        window.set_window_level(if full_screen {
            WindowLevel::AlwaysOnTop
        } else {
            WindowLevel::Normal
        });
        super::mark_boot_activation();
        true
    }
    /// No frame change on this platform (§3.2.1's 0x27 `SetWindowPos` is Win32's).
    pub fn change_presentation_frame(_: &Window) -> bool {
        false
    }
    /// No OS caret setting: Windows' stock 530 ms.
    pub fn caret_blink_time_ms() -> u32 {
        530
    }
    /// No OS keyboard-repeat setting on this platform: Windows' defaults (delay 1,
    /// speed 31 → 0.5 s, then 30/s). [DERIVED — item KR1: `framework.md` §3.11.7 item 4
    /// states the Windows queries and their defaults, nothing for another OS; the
    /// Windows defaults stand in. Visible effect: a held edit key repeats at the Windows
    /// default rate whatever this OS's own setting is.]
    pub fn keyboard_repeat_values() -> (Option<u32>, Option<u32>) {
        (Some(1), Some(31))
    }
    /// No OS double-click setting on this platform: Windows' defaults (500 ms;
    /// `SM_CXDOUBLECLK` / `SM_CYDOUBLECLK` 4 px). [DERIVED — platform, item DBL1:
    /// `framework.md` §3.11.1 states the Windows `GetDoubleClickTime` / `GetSystemMetrics`
    /// reads, nothing for another OS; the Windows defaults stand in. Visible effect: a
    /// double-click is judged by 500 ms / ±2 px whatever this OS's own setting is.]
    pub fn double_click_values() -> (u32, i32, i32) {
        (500, 4, 4)
    }
    /// No OS mouse capture on this platform (`render/camera.md` §3.10 (d)'s `SetCapture` is
    /// Win32's); the pointer is still remembered and restored.
    pub fn set_capture(_: &Window) {}
    pub fn release_capture() {}
    /// No Win32 arrow on this platform (§3.10.10 (4)'s `SetCursor` is Win32's).
    pub fn set_arrow_cursor() {}
    /// No `WM_ENTERSIZEMOVE` on this platform: a drag is not seen.
    pub fn hook_size_move(_: &Window) -> bool {
        false
    }
    pub fn take_size_move() -> Option<bool> {
        None
    }
    /// Item LNXCLIP1: the desktop's clipboard (X11, or Wayland through its data-control
    /// protocol), opened on first use and held for the life of the process — on X11 the
    /// copied text is served by its owner, so dropping the handle would drop the text.
    /// `None` when no clipboard can be opened (no display); copy and paste then do nothing,
    /// as before. [DERIVED — platform: the § states `Device::SendStringToClipboard` /
    /// `GetStringFromClipboard` over Win32's `CF_UNICODETEXT` only; same text, same moments.]
    fn clipboard() -> &'static std::sync::Mutex<Option<arboard::Clipboard>> {
        static CLIPBOARD: std::sync::OnceLock<std::sync::Mutex<Option<arboard::Clipboard>>> =
            std::sync::OnceLock::new();
        CLIPBOARD.get_or_init(|| {
            let c = arboard::Clipboard::new()
                .map_err(|e| eprintln!("clipboard: unavailable ({e})"))
                .ok();
            std::sync::Mutex::new(c)
        })
    }
    /// `Device::SendStringToClipboard` (item LNXCLIP1): the text replaces the clipboard's.
    pub fn send_string_to_clipboard(_: &Window, s: &str) {
        if let Ok(mut g) = clipboard().lock() {
            if let Some(c) = g.as_mut() {
                if let Err(e) = c.set_text(s) {
                    eprintln!("clipboard: copy failed ({e})");
                }
            }
        }
    }
    /// `Device::GetStringFromClipboard` (item LNXCLIP1): `None` when it holds no text.
    pub fn get_string_from_clipboard(_: &Window) -> Option<String> {
        clipboard().lock().ok()?.as_mut()?.get_text().ok()
    }
}

#[cfg(not(windows))]
pub use imp::{
    boot_show_and_activate, caret_blink_time_ms, change_presentation_frame,
    change_presentation_resize, class_background_is_black, double_click_values,
    get_string_from_clipboard, hook_size_move, is_full_screen, keyboard_repeat_values,
    minimize_window, platform_full_screen_requested, release_capture, restyle_full_screen,
    resume_display_mode, send_string_to_clipboard, set_arrow_cursor, set_capture,
    set_class_background_black, set_display_mode, suspend_display_mode, take_size_move,
    RESIZE_FLAGS,
};

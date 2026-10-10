//! Item OP4 — the in-game Resolution change, windowed (`ui/widgets.md` §4.11.4.1, A·R306):
//! the size change `Device::ChangePresentation` makes on the frame of the pick, the three
//! black presents, `RefreshEvent`, global 0x0E's `#auto` layout reload (`ui/panels.md`
//! §5.3.8), and the Menu's confirm-on-change — the modal Yes / No with its 10 → 0 countdown,
//! No or the timeout running the whole change back through `RestoreSavedValue`.
//!
//! Item FS1 (U37): full screen is served — the display-mode change of
//! [`change_presentation_window`]; ADR 0005 D5: a failure to enter it falls back to the window
//! and says so.
//!
//! Item FS2 (`render/pipeline.md` §3.10.10 (5), CLIENT 5–6): Alt+Enter — the `WndProc` latch
//! ([`is_alt_enter_down`]), `DoEventLoop`'s once-a-frame block after the drain
//! ([`do_event_loop_full_screen_toggle`]) writing the preference itself, which the same frame's
//! preference diff carries through the one presentation-change body; and losing activation
//! while full screen ([`full_screen_deactivate`] / [`full_screen_activate`]).

use crate::play::app::App;
use winit::event::{ElementState, KeyEvent};
use winit::keyboard::{KeyCode, PhysicalKey};

/// `DIALOG_CONFIRM_TIME` — the dialog's `0xC6` duration, seconds.
pub const DIALOG_CONFIRM_TIME: f64 = 10.0;

/// The Menu's confirm-on-change state (`SetConfirmChange(1)`, §4.11.4.1 steps 1, 4–6).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ResolutionConfirm {
    /// Global message 3 registered at the pick; the counter's value.
    Ticks(u32),
    /// The ConfirmationDialog is up: its context, `expiry`, and the last `cur_time` it
    /// re-rendered at.
    Open {
        context: u32,
        expiry: f64,
        last: f64,
    },
}

/// `ID_Option_ConfirmChange` lives in table `0x10000004` (DAT `0x23000004`).
const CONFIRM_TABLE: u32 = 0x2300_0004;

impl App {
    /// `UIOption_Menu::HandleDialogAndNotices(1)` with both confirm bytes set (§4.11.4.1
    /// step 1): the dialog is deferred — global message 3 is registered and counted.
    pub fn resolution_picked(&mut self) {
        if !matches!(
            self.resolution_confirm,
            Some(ResolutionConfirm::Open { .. })
        ) {
            self.resolution_confirm = Some(ResolutionConfirm::Ticks(0));
            // The Menu's `RegisterForGlobalMessage(3)` for its two-tick count (item FT1).
            self.ui_register(crate::play::uitick::ClientListener::ResolutionMenu);
        }
    }

    /// The Menu's `ListenToGlobalMessage(3)` and the dialog's duration tick (§4.11.4.1 steps
    /// 4–5): on the second tick after the pick, `HandleDialog`; then every tick whose
    /// `cur_time` advanced re-renders `time = trunc(expiry − now)` while `now ≤ expiry`, and
    /// the first tick past it cancels (`0x92` false).
    pub fn tick_resolution_confirm(&mut self) {
        let now = self.now();
        match self.resolution_confirm {
            None => {}
            Some(ResolutionConfirm::Ticks(n)) => {
                let n = n + 1;
                if n > 1 {
                    self.resolution_confirm = None;
                    self.open_resolution_confirm(now);
                } else {
                    self.resolution_confirm = Some(ResolutionConfirm::Ticks(n));
                }
            }
            Some(ResolutionConfirm::Open {
                context,
                expiry,
                last,
            }) => {
                if now <= last {
                    return;
                }
                if now <= expiry {
                    let text = self.confirm_change_text((expiry - now).trunc() as i64);
                    self.dialogs.set_text(context, &text);
                    self.resolution_confirm = Some(ResolutionConfirm::Open {
                        context,
                        expiry,
                        last: now,
                    });
                } else {
                    // `CancelDialog` → `RecvNotice_CloseDialog` with `0x92` false.
                    self.close_dialog(context, ac_ui::dialog::DialogResult::No);
                }
            }
        }
    }

    /// `UIOption::HandleDialog` (§4.11.4.1 step 4): type 1, queue 1, the text, duration
    /// 10.0 s, modal. `Dialog::SetData` renders `time = trunc(expiry − start)` = 10.
    fn open_resolution_confirm(&mut self, now: f64) {
        let expiry = DIALOG_CONFIRM_TIME + now;
        let text = self.confirm_change_text((expiry - now).trunc() as i64);
        let req = ac_ui::dialog::DialogRequest::confirmation(text)
            .queued_on(ac_ui::dialog::NON_QUEUED)
            .modal();
        match self.make_dialog(req) {
            Ok(context) => {
                self.ui.fit_dialog(&mut self.dialogs, context);
                self.resolution_confirm = Some(ResolutionConfirm::Open {
                    context,
                    expiry,
                    last: now,
                });
            }
            Err(e) => self.log(&format!("ID_Option_ConfirmChange dialog: {e:?}")),
        }
    }

    /// `ID_Option_ConfirmChange` with its Int variable `time`.
    fn confirm_change_text(&self, time: i64) -> String {
        let var = ac_dat::stringtable::compute_str_hash(b"time");
        self.ui
            .strings
            .get_named(CONFIRM_TABLE, "ID_Option_ConfirmChange")
            .map(|e| e.render(|id| (id == var).then(|| time.to_string())))
            .unwrap_or_else(|| format!("ID_Option_ConfirmChange ({time})"))
    }

    /// `UIOption::RecvNotice_CloseDialog` for the Resolution row (§4.11.4.1 step 6): Yes keeps
    /// the new mode; No / the timeout → `RestoreSavedValue` (`current = saved`,
    /// `Apply(false)`, `Refresh`) — the next frame's diff runs the change back. Then, for
    /// both answers, `m_pOCH` slot 1 = `PlayerOptionPage::OnOptionChangeConfirmed(row,
    /// answer)` (item OPT1, A·R374; `ui/chat.md` §5.5.2 item 7): on Yes only the page's
    /// `SaveCurrentValues` (`+0x138` — `SaveToServer(false)`, every row `m_saved =
    /// m_current`, so the new mode is the row's saved value), then on both
    /// `OnOptionChanged(row)` — Apply / Reset `0xD` after a Yes. Answers whether the context
    /// was this dialog's.
    pub fn resolution_confirm_result(&mut self, context: u32, yes: bool) -> bool {
        let Some(ResolutionConfirm::Open { context: c, .. }) = self.resolution_confirm else {
            return false;
        };
        if c != context {
            return false;
        }
        self.resolution_confirm = None;
        if yes {
            self.log("Resolution: confirmed — SaveCurrentValues");
            self.config_options_save_current_values();
        } else {
            self.log("Resolution: not confirmed — RestoreSavedValue");
            self.config_restore_saved_value("Display.Resolution");
        }
        self.config_options_on_option_changed();
        true
    }

    /// The presentation half of `Device::ChangePresentation` (§4.11.4.1 step 2): the size
    /// from `Display.Resolution` (windowed, clamped to the desktop in both dimensions when
    /// wider or taller; full screen, the display mode of that size — item FS1), the window
    /// and swap chain re-sized, the depth target and overlay re-made, then
    /// `OnDeviceDisplayModeChange`'s three black presents. Answers whether the size or the
    /// full-screen state changed.
    pub fn resize_presentation(&mut self) -> bool {
        let store = &self.args.preferences;
        let packed = store.u32("Display.Resolution").unwrap_or(0);
        let (w, h) = (packed >> 16, packed & 0xFFFF);
        if w < 800 || h < 600 {
            // `LoadDisplayPreferences` refuses below the floor: nothing changes.
            return false;
        }
        let full_screen = store.bool("Display.FullScreen").unwrap_or(false);
        let refresh = store.u32("Display.RefreshRate").unwrap_or(0);
        // The play presentation the next screen swap restores (`ui/frontend.md` §3.2.1).
        self.args.full_screen = full_screen;
        let Some(g) = &mut self.gfx else { return false };
        let target = if full_screen {
            (w, h)
        } else {
            screen_clamped(&g.window, w, h)
        };
        let changed = target != (g.config.width, g.config.height)
            || full_screen != crate::play::win32::is_full_screen();
        let mut refused = None;
        if changed {
            refused = present_gfx_at(g, w, h, full_screen, refresh);
            // The play size the next screen swap restores (`ui/frontend.md` §3.2.2).
            self.args.width = g.config.width;
            self.args.height = g.config.height;
        } else {
            g.back.configure(&g.surface, &g.device);
        }
        if let Some(code) = refused {
            // ADR 0005 D5: full screen never crashes — the window instead, said.
            self.log(&format!(
                "prefs: Display.FullScreen — the {w}x{h} display mode was refused \
                 (DISP_CHANGE {code}): served windowed (ADR 0005 D5)"
            ));
        }
        self.three_black_frames();
        changed
    }

    /// **`gmGamePlayUI`'s destructor's re-force on the QUIT edge** (`panels.md` §6.7.7 item 9
    /// (c), item ALLEG2): `ForceDisplayResolution(true, 800, 600)` unless `Device::m_bIsDone`,
    /// after `CleanUpGameUI` and before `gmEpilogueUI`'s constructor — the same body
    /// `Frontend::leave_world` runs on the character-select edge (item AI2's pre-world style
    /// first, then the resize, then the three black presents). Nothing on the quit path sets
    /// `m_bIsDone` before the swap; the close button's does (item BK2), and never reaches here.
    pub(crate) fn gameplay_ui_dtor_display(&mut self) {
        let restyled = !self.device.is_done()
            && self
                .gfx
                .as_ref()
                .is_some_and(|g| crate::play::app::set_window_style_for(&g.window, false));
        let live = self.gfx.as_ref().map(|g| (g.config.width, g.config.height));
        let prefs = self.args.display_preferences();
        let resize = self.device.gameplay_ui_dtor(&prefs, live).or_else(|| {
            restyled
                .then(|| self.device.load_display_preferences(&prefs))
                .flatten()
        });
        let Some(p) = resize else { return };
        let refresh = self
            .args
            .preferences
            .u32("Display.RefreshRate")
            .unwrap_or(0);
        let Some(g) = self.gfx.as_mut() else { return };
        let refused = present_gfx_at(g, p.width, p.height, p.full_screen, refresh);
        if let Some(code) = refused {
            // ADR 0005 D5: full screen never crashes — the window instead, said.
            self.log(&format!(
                "display: the {}x{} display mode was refused (DISP_CHANGE {code}) — presenting \
                 in a window (ADR 0005 D5)",
                p.width, p.height
            ));
        }
        self.three_black_frames();
    }

    /// `RenderDeviceD3D::OnDeviceDisplayModeChange`'s tail (`ui/frontend.md` §3.2.2's
    /// CONTRADICTION note) — [`present_three_black_frames`], the one body.
    fn three_black_frames(&mut self) {
        let Some(g) = &self.gfx else { return };
        present_three_black_frames(&g.surface, &g.device, &g.queue, &g.back, &g.window);
    }
}

/// Item FS2 — `WndProc`'s `WM_SYSKEYDOWN` (0x104) arm with `wParam == VK_RETURN`
/// (`render/pipeline.md` §3.10.10 (5)(a) step 3): a key-down of Enter — the main key or the
/// numpad's, both `VK_RETURN` — while Alt is held (Windows posts `WM_SYSKEYDOWN` for a key
/// pressed with Alt down). No `lParam` bit is tested, so an auto-repeat of the held pair
/// counts again; a release (`WM_SYSKEYUP`) never. Not a keymap action: the key test is
/// hard-coded here as it is in `WndProc`.
pub fn is_alt_enter_down(event: &KeyEvent, alt_held: bool) -> bool {
    alt_held
        && event.state == ElementState::Pressed
        && matches!(
            event.physical_key,
            PhysicalKey::Code(KeyCode::Enter | KeyCode::NumpadEnter)
        )
}

/// Item FS2 — `DoEventLoop`'s block after the `PeekMessageA` drain, once a frame
/// (§3.10.10 (5)(b) `[D1]`; CLIENT 5): [`crate::display::Device::take_full_screen_toggle`]
/// decides (renderer exists AND app active → `allowed AND NOT Display.FullScreen`; the latch
/// cleared on every path), and the answer is stored to **the preference itself** —
/// `Display.FullScreen`'s own registered value, not through the Config page's `SetValue`
/// callback — so it persists at shutdown's save and the same frame's
/// `Render::UpdateFromPreferences` diff carries it through `Device::ChangePresentation`.
/// No screen, portal-space or dialog is tested. Answers the value written, if one was.
pub fn do_event_loop_full_screen_toggle(
    device: &mut crate::display::Device,
    renderer: bool,
    store: &mut crate::prefs::Preferences,
) -> Option<bool> {
    let full_screen = store.bool("Display.FullScreen").unwrap_or(false);
    let v = device.take_full_screen_toggle(renderer, full_screen)?;
    store.set("Display.FullScreen", crate::prefs::Value::Bool(v));
    Some(v)
}

/// Item FS2 — losing activation while full screen, the D3D9 RUNTIME's half
/// (`render/pipeline.md` §3.10.10 (5)(f), CLIENT 6). Retail's own code only `Deactivate`s
/// (its caller did that); the runtime, which retail does not opt out of
/// (no `D3DCREATE_NOWINDOWCHANGES`), minimises the focus window and restores the desktop's
/// display mode, and the device is lost. This client sets the mode itself (FS1), so its
/// graphics API does nothing of the kind: the two are done here, in that order's visible
/// result — the desktop's mode back, the window minimised. Nothing is restyled or
/// repositioned; the presentation stays full screen.
/// [DERIVED — platform: the runtime's behaviour is INFERRED in the § (its documented
/// contract, not the image), reproduced as the § describes it; the window's state while
/// minimised is the runtime's and Windows', UNKNOWN there — ours keeps the `0x92000000`
/// style, `HWND_TOPMOST` and the mode's rectangle, as a later `Reset` would find them.]
pub fn full_screen_deactivate(window: &winit::window::Window) {
    match crate::play::win32::suspend_display_mode() {
        Ok(true) => {
            crate::play::win32::minimize_window(window);
        }
        Ok(false) => {}
        Err(code) => println!(
            "display: the desktop's mode was not restored on deactivation (DISP_CHANGE {code})"
        ),
    }
}

/// Item FS2 — re-activation of the full-screen window (§3.10.10 (5)(f) steps 3–4, CLIENT 6):
/// retail's `Activate` ran (the caller's), then the lost device's `TestCooperativeLevel` →
/// `Reset` with the UNCHANGED presentation re-enters the mode and
/// `OnDeviceDisplayModeChange` puts three black frames on screen. `ChangePresentation` does
/// not run on this path: no restyle, no `SetWindowPos`. A refused mode is said (ADR 0005 D5;
/// retail `exit(1)`s) and the presentation is left where the desktop mode put it.
pub fn full_screen_activate(
    surface: &wgpu::Surface<'static>,
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    back: &BackBuffer,
    window: &winit::window::Window,
) {
    match crate::play::win32::resume_display_mode() {
        Ok(true) => present_three_black_frames(surface, device, queue, back, window),
        Ok(false) => {}
        Err(code) => println!(
            "display: the full-screen mode was not re-entered on activation (DISP_CHANGE {code}) \
             — the window stays on the desktop's mode (ADR 0005 D5)"
        ),
    }
}

/// The in-world `Device::ChangePresentation` at `w × h` on the play window: the window half
/// ([`change_presentation_window`]), then the swap chain, back buffer, overlay and depth
/// target re-made at the result. Answers the refused display mode's code (ADR 0005 D5). The
/// caller presents the three black frames.
fn present_gfx_at(
    g: &mut crate::play::app::Gfx,
    w: u32,
    h: u32,
    full_screen: bool,
    refresh: u32,
) -> Option<i32> {
    let c = change_presentation_window(&g.window, w, h, full_screen, refresh);
    let (w, h) = c.size;
    let got = match c.client {
        Some((gw, gh)) => (gw, gh),
        None => {
            let want = winit::dpi::PhysicalSize::new(w, h);
            let s = g
                .window
                .request_inner_size(want)
                .unwrap_or_else(|| g.window.inner_size());
            crate::play::app::centre_window(&g.window);
            (s.width, s.height)
        }
    };
    // Item VB2 (§3.10.5.2 CLIENT (2)): the presentation — and so the back buffer, the
    // depth target, the overlay and the UI display — is W x H; the swap chain is the
    // client area the window got.
    g.config.width = w;
    g.config.height = h;
    g.back = BackBuffer::new(&g.device, &g.config, got);
    g.back.configure(&g.surface, &g.device);
    g.overlay = crate::play::app::Overlay::new(
        &g.device,
        crate::play::app::Overlay::target_format(g.config.format),
        g.config.width,
        g.config.height,
    );
    g.depth = ac_render::renderer::create_depth_target(&g.device, g.config.width, g.config.height);
    c.refused
}

/// What [`change_presentation_window`] did.
pub struct WindowChange {
    /// The presentation's W × H after it: full screen, the mode's; windowed, screen-clamped
    /// (§3.10.5.2 (2)).
    pub size: (u32, u32),
    /// Whether the display is now in the presentation's full-screen mode.
    pub full_screen: bool,
    /// The client size the window got, or `None` without a Win32 handle (the caller sizes it
    /// through winit).
    pub client: Option<(u32, u32)>,
    /// A full-screen presentation whose display mode was refused (ADR 0005 D5): the
    /// `DISP_CHANGE_*` code. It was served windowed.
    pub refused: Option<i32>,
}

/// Item FS1 (U37) — `Device::ChangePresentation`'s window and display half
/// (`ui/frontend.md` §3.2.2, `ui/widgets.md` §4.11.4.1 step 2 and "Full screen instead of
/// windowed"), in its order: the restyle (`0x92000000` full screen; the windowed word back
/// after full screen), the frame-change `SetWindowPos`, the `Reset`'s display mode (full
/// screen: the primary display to `w × h` at `refresh` Hz; windowed after full screen: the
/// desktop's mode back), then the move-and-size — `HWND_TOPMOST` at the mode's size, or
/// windowed, screen-clamped and centred (on the screen when the outgoing presentation was
/// full screen). The caller re-makes the swap chain at the result and presents the three
/// black frames. A refused mode is served windowed (ADR 0005 D5 — retail `exit(1)`s).
pub fn change_presentation_window(
    window: &winit::window::Window,
    w: u32,
    h: u32,
    full_screen: bool,
    refresh: u32,
) -> WindowChange {
    use crate::play::win32;
    let outgoing = win32::is_full_screen();
    win32::restyle_full_screen(window, full_screen);
    win32::change_presentation_frame(window);
    let mut refused = None;
    let full = if full_screen {
        match win32::set_display_mode(Some((w, h, refresh))) {
            Ok(()) => true,
            Err(code) => {
                refused = Some(code);
                win32::restyle_full_screen(window, false);
                win32::change_presentation_frame(window);
                // A mode set before stays set no longer: the desktop's back.
                let _ = win32::set_display_mode(None);
                false
            }
        }
    } else {
        if let Err(code) = win32::set_display_mode(None) {
            println!("display: the desktop's mode was not restored (DISP_CHANGE {code})");
        }
        false
    };
    let size = if full {
        (w, h)
    } else {
        screen_clamped(window, w, h)
    };
    let at = if full {
        None
    } else {
        crate::play::app::borderless_origin(window)
    };
    let client = win32::change_presentation_resize(window, size.0, size.1, at, full, outgoing);
    WindowChange {
        size,
        full_screen: full,
        client,
        refused,
    }
}

/// The lost device, repaired (`render/pipeline.md` §3.10.10 (2) and CLIENT 3, item PP3): wgpu's
/// `SurfaceError::Lost` / `Outdated` on acquire is retail's `D3DERR_DEVICELOST`, and the surface
/// re-configured is `TestCooperativeLevel` → `Reset`; then `OnDeviceDisplayModeChange`'s three
/// black presents, as after every reset. The frame's update has already run — only its draw,
/// which has no image to draw into, is missed.
pub fn reset_lost_surface(
    surface: &wgpu::Surface<'static>,
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    back: &BackBuffer,
    window: &winit::window::Window,
) {
    back.configure(surface, device);
    present_three_black_frames(surface, device, queue, back, window);
}

/// `RenderDeviceD3D::OnDeviceDisplayModeChange`'s tail (`ui/frontend.md` §3.2.2's
/// CONTRADICTION note, A·R306): three times `Clear(7, RGBA(0, 0, 0, 1), z 1.0)`, `Flip`,
/// `Sleep(1)`, through the device itself — no `EndFrame`, so no frame-rate entry. Run by
/// EVERY `Device::ChangePresentation` (A·R376, item PS1): the in-game resolution change
/// and both screen swaps ([`crate::play::app::apply_presentation`]).
///
/// Item VB2: the clear is of the back buffer, flipped 1:1 as every frame is
/// ([`BackBuffer::flip`]).
pub fn present_three_black_frames(
    surface: &wgpu::Surface<'static>,
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    back: &BackBuffer,
    window: &winit::window::Window,
) {
    let format = back.surface_config.format;
    for _ in 0..3 {
        let frame = match surface.get_current_texture() {
            Ok(f) => f,
            Err(_) => {
                back.configure(surface, device);
                continue;
            }
        };
        let view = crate::play::app::Overlay::attachment_view(&back.texture, format);
        let mut encoder = device.create_command_encoder(&Default::default());
        {
            let _pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("mode-change-black"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
            });
        }
        back.flip(&mut encoder, &frame.texture);
        queue.submit([encoder.finish()]);
        window.pre_present_notify();
        frame.present();
        crate::present_log::present(
            back.texture.width(),
            back.texture.height(),
            true,
            "mode-change-black",
        );
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
}

/// **Item VB2 — the back buffer** (`render/pipeline.md` §3.10.5.2 CLIENT (2)–(4), A·R462):
/// `SetupPresentation`'s `BackBufferWidth × BackBufferHeight` is the presentation's W × H and
/// the client rectangle never enters. Every frame draws into [`BackBuffer::texture`], a W × H
/// target of the swap chain's own format; the swap chain itself is the window's client size
/// ([`BackBuffer::surface_config`]), because a Vulkan swap chain's extent must equal the
/// client area and wgpu's D3D12 swap chain stretches.
/// [`BackBuffer::flip`] is `Flip`'s `Present(src = dest = (0, 0, W, H))`: a 1:1 copy into the
/// client area, the rows and columns past it not shown, never scaled.
pub struct BackBuffer {
    /// The W × H frame — `RenderDevice::m_pFrameBufferSurface`; `GetDisplayWidth/Height`.
    pub texture: wgpu::Texture,
    /// The swap chain's configuration: the presentation's `config` at the client size.
    pub surface_config: wgpu::SurfaceConfiguration,
}

impl BackBuffer {
    /// The W × H back buffer of `config` (`config.width × config.height` IS the presentation)
    /// over a window whose client area is `client`.
    pub fn new(
        device: &wgpu::Device,
        config: &wgpu::SurfaceConfiguration,
        client: (u32, u32),
    ) -> BackBuffer {
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("back-buffer"),
            size: wgpu::Extent3d {
                width: config.width.max(1),
                height: config.height.max(1),
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: config.format,
            // The passes draw into it; `flip` and the brightness ramp (item OP4) copy from it.
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &config.view_formats,
        });
        let mut surface_config = config.clone();
        surface_config.width = client.0.max(1);
        surface_config.height = client.1.max(1);
        BackBuffer {
            texture,
            surface_config,
        }
    }

    /// The window's client size the swap chain is configured at.
    pub fn client(&self) -> (u32, u32) {
        (self.surface_config.width, self.surface_config.height)
    }

    /// The swap chain (re)configured at the client size — `ResetDevice` for the surface.
    pub fn configure(&self, surface: &wgpu::Surface<'static>, device: &wgpu::Device) {
        surface.configure(device, &self.surface_config);
    }

    /// `RenderDeviceD3D::Flip`, windowed (§3.10.5.2): `Present(src = dest = (0, 0, W, H))`.
    /// The back buffer is copied 1:1 into `target` (the acquired swap-chain image) from the
    /// top-left; where the client area is smaller, the rows / columns past it are not shown;
    /// where it is larger, the rest of the client area is black (the class brush, §3.2.2
    /// `[G11]` — retail's present leaves it untouched).
    pub fn flip(&self, encoder: &mut wgpu::CommandEncoder, target: &wgpu::Texture) {
        // [DERIVED — item VB2: D3D9 presents the back buffer itself with a source/dest
        // rectangle; wgpu has no present rectangle, so the frame is one W x H texture copied
        // into the swap-chain image before `present` — one extra full-frame copy per frame.]
        let (w, h) = (self.texture.width(), self.texture.height());
        let (cw, ch) = (target.width(), target.height());
        if cw > w || ch > h {
            let view = target.create_view(&Default::default());
            let _pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("flip-uncovered"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
            });
        }
        encoder.copy_texture_to_texture(
            self.texture.as_image_copy(),
            target.as_image_copy(),
            wgpu::Extent3d {
                width: w.min(cw),
                height: h.min(ch),
                depth_or_array_layers: 1,
            },
        );
    }
}

/// §3.10.5.2's back-buffer clamp: windowed, `Startup` / `ResetDevice` replace **both** W and H
/// with the screen's when either axis exceeds it — the in-game change and every
/// `ChangePresentation` (item VB2).
pub fn screen_clamped(window: &winit::window::Window, w: u32, h: u32) -> (u32, u32) {
    // [DERIVED — the desktop is the window's current monitor (winit), where retail reads
    // `GetSystemMetrics(SM_CXSCREEN / SM_CYSCREEN)`, the primary display.]
    if let Some(m) = window.current_monitor() {
        let d = m.size();
        if w > d.width || h > d.height {
            return (d.width, d.height);
        }
    }
    (w, h)
}

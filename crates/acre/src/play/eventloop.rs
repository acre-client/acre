//! The winit event loop under `acre.ini`'s `DisplayBackend` (ADR 0005 D7, item LNXBACK1;
//! `client/docs/LINUX-NOTES.md` "Display backend on Linux").
//!
//! Retail has one window system; a Linux desktop may offer two, and winit picks one at
//! `EventLoop::new()` (Wayland when the session sets `WAYLAND_DISPLAY` / `WAYLAND_SOCKET`,
//! else X11). `Auto` keeps that pick; `X11` / `Wayland` force one through winit's
//! event-loop builder. Both of the client's event loops are made here, so the one log
//! line below names the path every Linux report is about. On Windows the setting is read
//! and ignored: `EventLoop::new()`, as before.

use winit::event_loop::EventLoop;

use crate::acreini::{self, DisplayBackend};

/// The client's event loop, under the installed `DisplayBackend`
/// ([`acreini::display_backend`]). Off Windows, prints `display backend: <X11|Wayland>
/// (<why>)` — `acre.ini` for a forced one, `auto: …` naming the variable winit's pick
/// turned on.
pub fn create() -> Result<EventLoop<()>, String> {
    let setting = acreini::display_backend();
    imp::create(setting)
}

// winit's free-Unix target list (its own gate), as item LNXICON1 used it.
#[cfg(any(
    target_os = "linux",
    target_os = "dragonfly",
    target_os = "freebsd",
    target_os = "netbsd",
    target_os = "openbsd"
))]
mod imp {
    use super::*;
    use winit::platform::wayland::{EventLoopBuilderExtWayland, EventLoopExtWayland};
    use winit::platform::x11::EventLoopBuilderExtX11;

    /// Set and non-empty — winit's test for the two Wayland variables.
    fn env_set(name: &str) -> bool {
        std::env::var_os(name).is_some_and(|v| !v.is_empty())
    }

    pub fn create(setting: DisplayBackend) -> Result<EventLoop<()>, String> {
        let mut builder = EventLoop::builder();
        match setting {
            DisplayBackend::Auto => {}
            DisplayBackend::X11 => {
                builder.with_x11();
            }
            DisplayBackend::Wayland => {
                builder.with_wayland();
            }
        }
        let event_loop = builder.build().map_err(|e| e.to_string())?;
        let used = if event_loop.is_wayland() {
            "Wayland"
        } else {
            "X11"
        };
        let why = match setting {
            DisplayBackend::Auto if env_set("WAYLAND_DISPLAY") => "auto: WAYLAND_DISPLAY set",
            DisplayBackend::Auto if env_set("WAYLAND_SOCKET") => "auto: WAYLAND_SOCKET set",
            DisplayBackend::Auto => "auto: no WAYLAND_DISPLAY",
            DisplayBackend::X11 | DisplayBackend::Wayland => "acre.ini",
        };
        println!("display backend: {used} ({why})");
        Ok(event_loop)
    }
}

#[cfg(not(any(
    target_os = "linux",
    target_os = "dragonfly",
    target_os = "freebsd",
    target_os = "netbsd",
    target_os = "openbsd"
)))]
mod imp {
    use super::*;

    /// Windows (and any other target): winit's one backend, the setting ignored.
    pub fn create(_setting: DisplayBackend) -> Result<EventLoop<()>, String> {
        EventLoop::new().map_err(|e| e.to_string())
    }
}

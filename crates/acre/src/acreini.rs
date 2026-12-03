//! `acre.ini` — this client's own settings, the ones retail does not have
//! (`docs/adr/0005-deliberate-divergences.md` D7, item AI1).
//!
//! `acre-UserPreferences.ini` stays an exact mirror of retail's rows; every
//! setting retail lacks lives here, in the same folder (`ui/prefs.md` §2.2's one
//! folder, [`crate::userfiles`]), and each key is declared in D7. Read once at
//! start-up: a missing file or key is its default, an unknown key is ignored, and
//! the file is written (header + defaults) when it does not exist. An existing file
//! is only ever given the commented header at its top (item CHERR1): the
//! player's own lines are never rewritten.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use crate::userfiles::Host;

/// D7's file name, beside `acre-UserPreferences.ini`.
/// [DERIVED — ADR 0005 D7 names the file, its keys and their values, not the file's shape
/// (`Key=value` lines, no section, keys and values matched case-insensitively) nor the
/// borderless window's place (its monitor's top-left, `play::app::borderless_origin`).]
pub const FILE: &str = "acre.ini";

/// D7 `GraphicsBackend` — which native API wgpu runs on (Windows). Retail has no
/// such choice (D3D9 only). `ACRE_WGPU_BACKEND` still overrides it for diagnosis
/// (`ac_render::backend::backends`). Default `Vulkan` (D7 amended 2026-10-05).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum GraphicsBackend {
    Dx12,
    #[default]
    Vulkan,
}

/// D7 `WindowStyle`. `Retail` (the default) is retail's titled, non-resizable
/// window whose client area is the preference's W × H (`render/pipeline.md`
/// §3.10.5.2); `Borderless` is no title bar or border at the same W × H, so a
/// monitor-resolution window fits the screen without full screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum WindowStyle {
    #[default]
    Retail,
    Borderless,
}

/// D7 `DisplayBackend` (item LNXBACK1) — the window system acre talks to off Windows,
/// where a desktop may offer two. `Auto` (the default) is winit's own pick: Wayland when
/// the session sets `WAYLAND_DISPLAY` / `WAYLAND_SOCKET`, else X11; `Wayland` / `X11`
/// force one. Parsed on every platform, read only off Windows
/// (`play::eventloop::create`). Retail has no such choice (Win32 only).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DisplayBackend {
    #[default]
    Auto,
    Wayland,
    X11,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct AcreIni {
    pub graphics_backend: GraphicsBackend,
    pub window_style: WindowStyle,
    pub display_backend: DisplayBackend,
}

/// One `acre.ini` key: its name, its values, the index of its default, a one-line
/// meaning, and how a value lands in [`AcreIni`]. [`KEYS`] is the only list of keys:
/// the reader matches against it and the header is printed from it, so a new key is
/// a new row here and nothing else.
pub struct Key {
    pub name: &'static str,
    pub values: &'static [&'static str],
    pub default: usize,
    pub meaning: &'static str,
    set: fn(&mut AcreIni, usize),
}

/// Every D7 key, in header order.
pub const KEYS: &[Key] = &[
    Key {
        name: "GraphicsBackend",
        values: &["Vulkan", "DX12"],
        default: 0,
        meaning: "the native graphics API the renderer runs on (Windows); retail is D3D9 only",
        set: |ini, i| ini.graphics_backend = [GraphicsBackend::Vulkan, GraphicsBackend::Dx12][i],
    },
    Key {
        name: "WindowStyle",
        values: &["Retail", "Borderless"],
        default: 0,
        meaning: "Borderless: no title bar, the monitor's top-left, game window only",
        set: |ini, i| ini.window_style = [WindowStyle::Retail, WindowStyle::Borderless][i],
    },
    Key {
        name: "DisplayBackend",
        values: &["Auto", "Wayland", "X11"],
        default: 0,
        meaning: "Linux only: the window system acre talks to; Auto is winit's pick (Wayland                   when WAYLAND_DISPLAY is set, else X11); if the window comes up wrong on                   Wayland, set DisplayBackend=X11",
        set: |ini, i| {
            ini.display_backend =
                [DisplayBackend::Auto, DisplayBackend::Wayland, DisplayBackend::X11][i]
        },
    },
];

/// The header's first line (item CHERR1). A file whose top is not the current
/// header gets it inserted above everything it holds ([`with_header`]).
pub const HEADER_TITLE: &str = "; acre.ini — acre's own settings; retail's settings live in \
     acre-UserPreferences.ini; see ADR 0005 D7";

/// The commented header: [`HEADER_TITLE`], then `; <Key> = <values> default <default>
/// — <meaning>` per [`KEYS`] row, CRLF-terminated like the rest of the file.
pub fn header_text() -> String {
    let mut out = format!("{HEADER_TITLE}\r\n");
    for k in KEYS {
        out.push_str(&format!(
            "; {} = {} default {} — {}\r\n",
            k.name,
            k.values.join(" | "),
            k.values[k.default],
            k.meaning
        ));
    }
    out
}

/// `text` with the current header at its top, or `None` when it already starts with
/// it. An older header there (the title line and the `; <Key> = … default …` lines
/// directly under it) is replaced; every other byte of `text` is kept as it was.
pub fn with_header(text: &str) -> Option<String> {
    let header = header_text();
    if text.starts_with(&header) {
        return None;
    }
    let mut rest = text;
    if rest.lines().next().map(str::trim_end) == Some(HEADER_TITLE) {
        let mut first = true;
        while let Some(line) = rest.split_inclusive('\n').next() {
            let key_line = line
                .trim_end()
                .strip_prefix("; ")
                .and_then(|l| l.split_once(" = "))
                .is_some_and(|(k, v)| {
                    k.chars().all(|c| c.is_ascii_alphanumeric()) && v.contains(" default ")
                });
            if !(first || key_line) {
                break;
            }
            first = false;
            rest = &rest[line.len()..];
        }
    }
    Some(header + rest)
}

impl AcreIni {
    /// `Key=value` lines; `[sections]`, `;`/`#` comments, unknown keys and
    /// unrecognised values are ignored (the key keeps its default).
    pub fn parse(text: &str) -> AcreIni {
        let mut ini = AcreIni::default();
        for line in text.lines() {
            let line = line.trim();
            if line.is_empty() || line.starts_with(';') || line.starts_with('#') {
                continue;
            }
            let Some((k, v)) = line.split_once('=') else {
                continue;
            };
            let (k, v) = (k.trim(), v.trim());
            let Some(key) = KEYS.iter().find(|key| k.eq_ignore_ascii_case(key.name)) else {
                continue;
            };
            match key.values.iter().position(|x| v.eq_ignore_ascii_case(x)) {
                Some(i) => (key.set)(&mut ini, i),
                None => println!(
                    "{FILE}: {} = {v:?} is not {} — {}",
                    key.name,
                    key.values.join(" | "),
                    key.values[key.default]
                ),
            }
        }
        ini
    }

    /// The file written when none exists: the header, then every key at its default.
    pub fn defaults_text() -> String {
        let mut out = header_text();
        for k in KEYS {
            out.push_str(&format!("{}={}\r\n", k.name, k.values[k.default]));
        }
        out
    }
}

/// Read `acre.ini` from the user-file folder `dir`, writing the defaults when the
/// file does not exist and inserting the header at the top of one that lacks it (its
/// keys, values and comments kept byte for byte; a file that is not UTF-8 is read but
/// never rewritten). Never touches `acre-UserPreferences.ini`.
pub fn load(host: &dyn Host, dir: &Path) -> (PathBuf, AcreIni) {
    let path = dir.join(FILE);
    if !host.exists(&path) {
        if let Err(e) = host.write(&path, AcreIni::defaults_text().as_bytes()) {
            println!("{FILE}: {}: {e}", path.display());
        }
        return (path, AcreIni::default());
    }
    match host.read(&path) {
        Ok(bytes) => {
            let Ok(text) = std::str::from_utf8(&bytes) else {
                return (path, AcreIni::parse(&String::from_utf8_lossy(&bytes)));
            };
            if let Some(updated) = with_header(text) {
                if let Err(e) = host.write(&path, updated.as_bytes()) {
                    println!("{FILE}: {}: {e}", path.display());
                }
            }
            (path, AcreIni::parse(text))
        }
        Err(e) => {
            println!("{FILE}: {}: {e}", path.display());
            (path, AcreIni::default())
        }
    }
}

static WINDOW_STYLE: OnceLock<WindowStyle> = OnceLock::new();
static DISPLAY_BACKEND: OnceLock<DisplayBackend> = OnceLock::new();

/// Make `ini` the process's settings: the backend to `ac_render::backend` (before
/// any device exists), the window style to [`window_style`] and the display backend
/// to [`display_backend`] (before any event loop exists). The first call wins.
pub fn install(ini: AcreIni) {
    ac_render::backend::set_preferred(match ini.graphics_backend {
        GraphicsBackend::Dx12 => wgpu::Backends::DX12,
        GraphicsBackend::Vulkan => wgpu::Backends::VULKAN,
    });
    let _ = WINDOW_STYLE.set(ini.window_style);
    let _ = DISPLAY_BACKEND.set(ini.display_backend);
}

/// The installed `DisplayBackend` (item LNXBACK1); `Auto` when nothing was installed
/// (a capture, a probe binary).
pub fn display_backend() -> DisplayBackend {
    DISPLAY_BACKEND.get().copied().unwrap_or_default()
}

/// The installed `WindowStyle`; `Retail` when nothing was installed (a capture,
/// a probe binary).
pub fn window_style() -> WindowStyle {
    WINDOW_STYLE.get().copied().unwrap_or_default()
}

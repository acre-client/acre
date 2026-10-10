//! acre's own icon on the window and its taskbar button (item ICON1).
//!
//! Retail's `Device::Init` loads its icon with `LoadIconA` and registers it as
//! the window class's icon (`ui/frontend.md` §3.2.1 boot path row 3, `[G11]`).
//! Ours is acre's rusted emblem, not retail's — declared at `ICO` (ADR 0005
//! D3's identity). The same `.ico` is the exe's resource 1 (`build.rs`), which is
//! what Explorer shows; this module puts it on the live window, where winit
//! registers a class with no icon.
//!
//! The `.ico` carries frames at 16, 20, 24, 32, 40, 48, 64, 128 and 256 px,
//! each a PNG (ICON2: 20, 24 and 40 are the system's sizes at 125–250 %
//! scale). The title bar (`ICON_SMALL`) and the taskbar (`ICON_BIG`) each take
//! the smallest frame at least as large as the system's size for that slot —
//! what `LoadImage(…, LR_DEFAULTSIZE)` picks from a resource — so neither is a
//! 256 px picture shrunk by the window manager.

use winit::window::Icon;

/// The icon file, embedded (also the exe resource, `build.rs`). acre's rusted
/// emblem, not retail's `LoadIconA` icon. [DERIVED — ADR 0005 D3, item ICON1.]
const ICO: &[u8] = include_bytes!("../../assets/acre.ico");

/// Each frame of the `.ico` as (edge in px, PNG bytes). An `.ico` stores 256 as
/// 0 in its one-byte width. Frames that are not square or not PNG are skipped.
fn frames(ico: &[u8]) -> Vec<(u32, &[u8])> {
    let le16 = |o: usize| ico.get(o..o + 2).map(|b| u16::from_le_bytes([b[0], b[1]]));
    let le32 = |o: usize| {
        ico.get(o..o + 4)
            .map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    };
    // ICONDIR: reserved 0, type 1 (icon), count.
    if le16(0) != Some(0) || le16(2) != Some(1) {
        return Vec::new();
    }
    let count = le16(4).unwrap_or(0) as usize;
    let mut out = Vec::with_capacity(count);
    for i in 0..count {
        // ICONDIRENTRY, 16 bytes: width, height, …, size at +8, offset at +12.
        let e = 6 + 16 * i;
        let (Some(&w), Some(&h), Some(size), Some(off)) =
            (ico.get(e), ico.get(e + 1), le32(e + 8), le32(e + 12))
        else {
            break;
        };
        let edge = |b: u8| if b == 0 { 256 } else { u32::from(b) };
        let Some(png) = ico.get(off as usize..off as usize + size as usize) else {
            continue;
        };
        if w == h && png.starts_with(b"\x89PNG") {
            out.push((edge(w), png));
        }
    }
    out
}

/// The frame for a slot of `want` px: the smallest at least that large, else
/// the largest there is.
fn pick<'a>(frames: &[(u32, &'a [u8])], want: u32) -> Option<&'a [u8]> {
    frames
        .iter()
        .filter(|(e, _)| *e >= want)
        .min_by_key(|(e, _)| *e)
        .or_else(|| frames.iter().max_by_key(|(e, _)| *e))
        .map(|(_, png)| *png)
}

fn decode(png: &[u8]) -> Option<Icon> {
    let (w, h, rgba) = ac_render::png::decode_rgba(png).ok()?;
    Icon::from_rgba(rgba, w, h).ok()
}

/// The system's (small, big) icon edges: `SM_CXSMICON` and `SM_CXICON`, which
/// follow the display's scale.
#[cfg(windows)]
fn slot_sizes() -> (u32, u32) {
    use windows_sys::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_CXICON, SM_CXSMICON};
    // SAFETY: GetSystemMetrics reads a system value; no pointer is passed.
    let (s, b) = unsafe { (GetSystemMetrics(SM_CXSMICON), GetSystemMetrics(SM_CXICON)) };
    (
        u32::try_from(s).ok().filter(|&v| v > 0).unwrap_or(16),
        u32::try_from(b).ok().filter(|&v| v > 0).unwrap_or(32),
    )
}

/// Off Windows there is one window icon; the window manager scales it, so it
/// is the largest frame.
#[cfg(not(windows))]
fn slot_sizes() -> (u32, u32) {
    (256, 256)
}

/// The (title bar, taskbar) icons for the window being created. Either is
/// `None` only if the embedded file does not decode, and the window then keeps
/// the system's default — the client never fails to start over its icon.
pub fn window_icons() -> (Option<Icon>, Option<Icon>) {
    let all = frames(ICO);
    let (small, big) = slot_sizes();
    (
        pick(&all, small).and_then(decode),
        pick(&all, big).and_then(decode),
    )
}

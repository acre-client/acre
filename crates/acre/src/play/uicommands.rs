//! Item UC1 — the UI commands' receivers: `gmGamePlayUI`'s layout file
//! (`ui/panels.md` §5.3.8, the bytes in [`crate::layoutfile`]) and `gmSmartBoxUI`'s frame-rate
//! meter (`world/envcell.md` §3.13.2.2 'The meter itself'). `@lockui`'s answers are
//! [`crate::play::hud::UiEnv::set_lock_ui`].

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};

use super::app::App;
use crate::layoutfile;

/// `fShowFramerate` — one BSS byte, zero at process start, flipped by `DoFrameRate` and
/// referenced nowhere else: never saved, never re-sent (`envcell.md` §3.13.2.2). Process-wide,
/// so a relogin keeps it while the new SmartBox UI has forgotten its pointer (the stated
/// quirk: the next `@framerate` then sends *false* and it takes a second one).
pub static SHOW_FRAMERATE: AtomicBool = AtomicBool::new(false);

/// The meter Text (`envcell.md` §3.13.2.2: type 12, a child of the SmartBox layout's root).
pub const FPS_DISPLAY: u32 = 0x1000_0047;
/// `compute_str_hash("ID_SmartBox_FPS")` in STRING_TABLE `0x23000001`, and its two variables'
/// hashes (`"fps"`, `"deg"`).
pub const ID_SMARTBOX_FPS: u32 = 0x0DCF_FF73;
pub const FPS_TABLE: u32 = 0x2300_0001;
pub const VAR_FPS: u32 = 0x0000_6D73;
pub const VAR_DEG: u32 = 0x0000_6AB7;
/// Both `AddVariable_Float`s pass precision 2.
const METER_PRECISION: u16 = 2;

impl App {
    /// `DoFrameRate`: `fShowFramerate` flipped (`SETE`) and sent.
    pub fn do_frame_rate(&mut self) {
        let show = !SHOW_FRAMERATE.load(Ordering::Relaxed);
        SHOW_FRAMERATE.store(show, Ordering::Relaxed);
        self.recv_notice_set_framerate_display(show);
    }

    /// `gmSmartBoxUI::RecvNotice_SetFramerateDisplay`: `true` binds child `0x10000047` (a
    /// Text, else nothing), fills it once and shows it; `false` hides the kept pointer and
    /// forgets it.
    pub fn recv_notice_set_framerate_display(&mut self, show: bool) {
        if show {
            let Some(i) = self.ui.gameplay.get_element(FPS_DISPLAY) else {
                return;
            };
            if self.ui.gameplay.elements[i].widget != ac_ui::tree::Widget::Text {
                return;
            }
            self.fps_display = Some(i);
            self.update_fps_meter();
            self.ui.gameplay.set_visible(i, true);
            self.log("@framerate: the meter is shown");
        } else if let Some(i) = self.fps_display.take() {
            self.ui.gameplay.set_visible(i, false);
            self.log("@framerate: the meter is hidden");
        }
    }

    /// `gmSmartBoxUI::UseTime`'s last act, every UI tick (global 3): the meter refilled while
    /// the pointer is kept.
    pub fn smartbox_use_time_meter(&mut self) {
        if self.fps_display.is_some() {
            self.update_fps_meter();
        }
    }

    /// `gmSmartBoxUI::UpdateFPSMeter`: `ID_SmartBox_FPS` rebuilt with `fps` =
    /// `Render::GetFramerate()` (the 20-frame mean, [`crate::scenetool`]) and `deg` = the bias
    /// `get_degrade` uses, both through `NumToString(v, 2, grouping, base −1)`, and set on the
    /// Text — a new string every call.
    pub fn update_fps_meter(&mut self) {
        let Some(i) = self.fps_display else {
            return;
        };
        let fps = f64::from(crate::scenetool::frames_per_second());
        let deg = f64::from(crate::degrade::lod().bias());
        let num = |v: f64| {
            self.ui
                .language
                .as_ref()
                .map(|li| li.num_to_string(v, METER_PRECISION, true, 0xFFFF))
                .unwrap_or_default()
        };
        let (fps, deg) = (num(fps), num(deg));
        let Some(text) = self.ui.strings.get(FPS_TABLE, ID_SMARTBOX_FPS).map(|e| {
            e.render(|id| match id {
                VAR_FPS => Some(fps.clone()),
                VAR_DEG => Some(deg.clone()),
                _ => None,
            })
        }) else {
            return;
        };
        let entry = self.ui.text_entry;
        crate::chargen::set_text_literal(&mut self.ui.gameplay, i, entry, &text);
    }

    /// `gmGamePlayUI::CreateScreenLayoutPath` under ADR 0005 D3 (`panels.md` §5.3.8's path
    /// table; the folder `ui/prefs.md` §2.2). `None` = no folder, or a name that would leave it.
    pub fn screen_layout_path(&self, name: &str) -> Option<PathBuf> {
        let dir = &self.args.user_files.as_ref()?.dir;
        let world = self.session.world_name().unwrap_or_default().to_string();
        let character = self
            .session
            .player_id()
            .and_then(|p| self.name_parts(p.raw()))
            .map(|(n, ..)| n)
            .unwrap_or_default();
        let root = self.ui.gameplay.elements[self.ui.gameplay_root].rect;
        let file = layoutfile::file_name(name, &world, &character, root.w, root.h);
        layoutfile::path_in(dir, &file)
    }

    /// `gmGamePlayUI::SaveScreenLayout(name)` (`RecvNotice_SaveUI`): the 16 windows' SCREEN
    /// boxes, open or not, written in table order. A failed open writes nothing; nothing is
    /// printed either way.
    pub fn save_screen_layout(&mut self, name: &str) {
        let Some(path) = self.screen_layout_path(name) else {
            return;
        };
        let mut rects = [(0, 0, 0, 0); 16];
        for (slot, (_, id)) in rects.iter_mut().zip(layoutfile::WINDOWS) {
            if let Some(i) = self.ui.gameplay.get_element(id) {
                let r = self.ui.gameplay.abs_rect(i);
                *slot = (r.x, r.y, r.w, r.h);
            }
        }
        let bytes = layoutfile::compose(&rects);
        match std::fs::write(&path, &bytes) {
            Ok(()) => self.log(&format!(
                "layout file: saved {} ({} bytes)",
                path.display(),
                bytes.len()
            )),
            Err(e) => self.log(&format!("layout file: {}: {e}", path.display())),
        }
    }

    /// `gmGamePlayUI::LoadScreenLayout(name)`: a missing file returns 0 and does nothing;
    /// otherwise every line that parses is applied ([`App::apply_screen_layout`]) and it
    /// returns 1 at end of file.
    pub fn load_screen_layout(&mut self, name: &str) -> bool {
        match self.read_screen_layout(name) {
            Some(lines) => {
                self.apply_screen_layout(&lines);
                true
            }
            None => false,
        }
    }

    /// The file's parsed lines, or `None` when there is no file to open.
    pub fn read_screen_layout(&mut self, name: &str) -> Option<Vec<layoutfile::Line>> {
        let path = self.screen_layout_path(name)?;
        let bytes = std::fs::read(&path).ok()?;
        let lines = layoutfile::parse(&bytes);
        self.log(&format!(
            "layout file: read {} ({} line(s) apply)",
            path.display(),
            lines.len()
        ));
        Some(lines)
    }

    /// Each line re-boxes its window — `ResizeTo(W, H)` then `MoveTo(X, Y)` — through the
    /// window's own path: the resize clamps to the authored min/max, the move to the parent
    /// through the window class's own `MoveTo` (`framework.md` §3.15.6 item 1, item ANCHOR1 —
    /// `gmFloatyChatUI`'s does not clamp), and both persist into the PlayerModule as any move
    /// does (§5.3.3). Visibility is never touched; a window without a line stays where it is;
    /// a repeated tag applies twice.
    pub fn apply_screen_layout(&mut self, lines: &[layoutfile::Line]) {
        for &(k, x, y, w, h) in lines {
            let Some(e) = self.ui.gameplay.get_element(layoutfile::WINDOWS[k].1) else {
                continue;
            };
            self.resize_window(e, w, h);
            self.ui.gameplay.move_to(e, x, y);
            self.record_placement(e);
        }
        // Item VP1 (§5.3.9 item 4): the `<SBOX>` line's two calls move the viewport.
        self.note_game_viewport("layout file");
    }
}

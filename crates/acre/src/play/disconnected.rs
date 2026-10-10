//! **Item NW2** — `gmDisconnectedUI`, the DISCONNECTED screen (`ui/frontend.md` §3.4.2, A·R410;
//! mode `0x10000002`, layout `0x21000002`). Four bodies enter it, all through
//! `QueueUIModeWithError`: `RecvNotice_ServerDied`, §3.4.1's nine `ID_CHAR_ERROR_*` codes,
//! `Handle_AccountBooted` and `Handle_AccountBanned`. A one-message, one-button screen: the
//! message is written ONCE, by `SetErrorMsg`, before the first show; the button "Quit Game"
//! goes to EPILOGUE and is the only way off; no key does anything; there is no way back to
//! character selection.

use crate::play::frontend::Frontend;
use crate::play::hud::{apply_hide_defaults, UiEnv};
use ac_ui::draw::{build_draw_list, DrawCtx, DrawItem, TextProps};
use ac_ui::tree::UiManager;

/// Layout `0x21000002` (enum `0x10000003` → the layout that holds the root).
pub const LAYOUT: u32 = 0x2100_0002;
/// The root, `m_disconnectedField` (Field, 800 × 600).
pub const ROOT: u32 = 0x1000_0416;
/// `m_errorText` — the message; no authored text.
pub const ERROR_TEXT: u32 = 0x1000_0417;
/// "Quit Game" — message 1 → EPILOGUE.
pub const QUIT_GAME: u32 = 0x1000_0418;

/// `gmDisconnectedUI` (§3.4.2): the tree and `m_errorText`.
pub struct Disconnected {
    pub mgr: UiManager,
    pub root: usize,
    /// `+0xA0` `m_errorText` — `GetChildRecursive(0x10000417)` cast to a Text; `None` when the
    /// element is missing.
    error_text: Option<usize>,
}

impl Disconnected {
    /// The constructor (§3.4.2), in its order: `CreateAndAddRootElement(0x10000003,
    /// 0x10000416)`; `GetChildRecursive(0x10000417)` → `m_errorText`; nothing else — no
    /// message registration, no global message, no input map.
    pub fn build(ui: &UiEnv, display: (u32, u32)) -> Result<Disconnected, String> {
        let mut mgr = UiManager::new();
        // Item FT8: one global-message table (`framework.md` §4.1).
        mgr.share_global_table(&ui.global_table);
        mgr.register_engine_widgets();
        ac_ui::panels::register_game_widgets(&mut mgr);
        let root = mgr
            .create_root_by_did(&ui.set, LAYOUT, ROOT)
            .map_err(|e| format!("disconnected: {e}"))?;
        apply_hide_defaults(&mut mgr, ui.hide_prop);
        mgr.set_display(display.0 as i32, display.1 as i32);
        let error_text = mgr.get_element(ERROR_TEXT);
        Ok(Disconnected {
            mgr,
            root,
            error_text,
        })
    }

    /// `gmDisconnectedUI::SetErrorMsg` (vtable `+0x3C`): nothing when `m_errorText` is null;
    /// otherwise `UIElement_Text::SetStringInfo(message)` — the only write to `0x10000417`.
    pub fn set_error_msg(&mut self, ui: &UiEnv, message: &str) {
        let (Some(el), Some(tp)) = (self.error_text, TextProps::from_master(&ui.mp)) else {
            return;
        };
        self.mgr.set_text(el, tp.entry, message);
    }
}

impl Frontend {
    /// §3.2 step 5 + step 6 for DISCONNECTED: the screen, then `SetErrorMsg` with the queued
    /// `StringInfo`, before the first show.
    pub fn build_disconnected(&mut self, display: (u32, u32), message: Option<&str>) {
        match Disconnected::build(&self.ui, display) {
            Ok(mut d) => {
                if let Some(m) = message {
                    println!("  {m}");
                    d.set_error_msg(&self.ui, m);
                }
                self.disconnected = Some(d);
            }
            Err(e) => self.fatal = Some(e),
        }
    }

    /// The screen's draw list (every value is in the tree).
    pub fn disconnected_items(&self) -> Option<Vec<DrawItem>> {
        let d = self.disconnected.as_ref()?;
        let ctx = DrawCtx {
            origin: (0, 0),
            text_props: TextProps::from_master(&self.ui.mp),
            strings: Some(&self.ui.strings),
            cell_chrome: None,
            scopes: &[],
            alpha_of: None,
        };
        Some(build_draw_list(
            &d.mgr,
            d.root,
            &ac_ui::binding::NoBindings,
            &ctx,
        ))
    }
}

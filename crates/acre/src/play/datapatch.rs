//! **Item LS2** — `gmDataPatchUI`, the data-patch ("connecting") screen (`ui/frontend.md` §3.6,
//! layout `0x21000000`): the boot mode. Two readouts that do not work alike — the connect
//! meter is a two-position indicator driven by `UseTime`, the patch meter and caption are
//! driven by the DDD events (`CDDDStatusPlugin::OnDDDEvent`, §3.6.5) — and one exit, to
//! INTRO, once both levels are full and the character set has arrived.

use crate::flow::mode;
use crate::play::frontend::Frontend;
use crate::play::hud::{apply_hide_defaults, UiEnv};
use ac_ui::binding::{Bindings, MeterValue};
use ac_ui::draw::{build_draw_list, DrawCtx, DrawItem, TextProps};
use ac_ui::tree::UiManager;

/// Layout `0x21000000` (`patch`).
pub const LAYOUT: u32 = 0x2100_0000;
/// The root, `m_datapatchField`.
pub const ROOT: u32 = 0x1000_041A;
/// Cancel → EPILOGUE (§3.4).
pub const CANCEL: u32 = 0x1000_041C;
/// `m_connectMeter`.
pub const CONNECT_METER: u32 = 0x1000_041E;
/// `m_patchMeter`.
pub const PATCH_METER: u32 = 0x1000_041F;
/// `m_connectText` — state only (§3.6.3).
pub const CONNECT_TEXT: u32 = 0x1000_0420;
/// `m_patchText` — every DDD message (§3.6.5).
pub const PATCH_TEXT: u32 = 0x1000_0421;

/// The connect caption's three states (§3.6.3): `f <= 0.0`, `0 < f < 1`, `f >= 1.0`.
pub const STATE_CONNECT_PROGRESS: u32 = 0x0000_0001;
pub const STATE_CONNECTING: u32 = 0x1000_003B;
pub const STATE_CONNECTED: u32 = 0x1000_003C;

/// The captions' string table (§3.6.5.1).
pub const STRINGS: u32 = 0x2300_0002;
/// `token_percent` = `hash("percent")`, `token_total` = `hash("total")` (§3.6.5.1).
pub const TOKEN_PERCENT: u32 = 0x06C8_9C24;
pub const TOKEN_TOTAL: u32 = 0x007B_6A7C;

/// "Not known yet" (§3.6.2's `m_expected` seed).
const EXPECTED_UNKNOWN: u32 = 0xFFFF_FFFF;

/// `gmDataPatchUI` (§3.6.2): the tree and the fields its code writes.
pub struct DataPatch {
    pub mgr: UiManager,
    pub root: usize,
    connect_text: Option<usize>,
    /// `m_fConnectLevel` / `m_fPatchLevel`, seeded −1.0 so the constructor's two zeroes
    /// are real writes (§3.6.2).
    pub connect_level: f32,
    pub patch_level: f32,
    /// `m_expected` / `m_recieved`.
    expected: u32,
    received: u32,
    /// The patch Text's `StringInfo`, once a DDD event set one; `None` shows the
    /// authored state-0 `Update progress`.
    pub patch_caption: Option<String>,
    /// The plugin is on the client's list (`AddDDDStatusPlugin`) until arm 4 removes it.
    pub registered: bool,
}

impl DataPatch {
    /// The constructor (§3.6.2, §3.6.6 items 1–3): the root and its children, the
    /// seeds, then `SetConnectLevel(0.0)` and the open-coded `SetPatchLevel(0.0)`.
    pub fn build(ui: &UiEnv, display: (u32, u32)) -> Result<DataPatch, String> {
        let mut mgr = UiManager::new();
        // Item FT8: one global-message table (`framework.md` §4.1).
        mgr.share_global_table(&ui.global_table);
        mgr.register_engine_widgets();
        ac_ui::panels::register_game_widgets(&mut mgr);
        let root = mgr
            .create_root_by_did(&ui.set, LAYOUT, ROOT)
            .map_err(|e| format!("datapatch: {e}"))?;
        apply_hide_defaults(&mut mgr, ui.hide_prop);
        mgr.set_display(display.0 as i32, display.1 as i32);
        let connect_text = mgr.get_element(CONNECT_TEXT);
        let mut d = DataPatch {
            mgr,
            root,
            connect_text,
            connect_level: -1.0,
            patch_level: -1.0,
            expected: EXPECTED_UNKNOWN,
            received: 0,
            patch_caption: None,
            registered: true,
        };
        d.set_connect_level(0.0);
        d.set_patch_level(0.0);
        Ok(d)
    }

    /// `SetConnectLevel` (§3.6.3): the equality guard, the store (the meter's
    /// `goal_position` reads it through [`DataPatchBindings`]), then the connect Text's
    /// `SetState` by band.
    pub fn set_connect_level(&mut self, f: f32) -> bool {
        if f == self.connect_level {
            return false;
        }
        self.connect_level = f;
        // The meter's `goal_position`, written through (item DD1 stage 2).
        for m in self.mgr.find_all(CONNECT_METER) {
            self.mgr.set_meter_position(m, f.clamp(0.0, 1.0));
        }
        let state = if f <= 0.0 {
            STATE_CONNECT_PROGRESS
        } else if f < 1.0 {
            STATE_CONNECTING
        } else {
            STATE_CONNECTED
        };
        if let Some(el) = self.connect_text {
            self.mgr.set_state(el, state);
        }
        true
    }

    /// `SetPatchLevel` (§3.6.3): the equality guard and the store; no Text.
    pub fn set_patch_level(&mut self, f: f32) -> bool {
        if f == self.patch_level {
            return false;
        }
        self.patch_level = f;
        for m in self.mgr.find_all(PATCH_METER) {
            self.mgr.set_meter_position(m, f.clamp(0.0, 1.0));
        }
        true
    }
}

/// The two meters' `goal_position` (0x66) and the patch Text's `StringInfo`. Smoothing and
/// direction are the engine defaults (§3.6.1): the position is the goal, filled left→right.
pub struct DataPatchBindings<'a> {
    pub screen: &'a DataPatch,
}

impl Bindings for DataPatchBindings<'_> {
    fn meter(&self, element_id: u32) -> Option<MeterValue> {
        let f = match element_id {
            CONNECT_METER => self.screen.connect_level,
            PATCH_METER => self.screen.patch_level,
            _ => return None,
        };
        // The level as a float, drawn as is (item SD1: it was rounded to parts-per-thousand).
        Some(MeterValue::of_fraction(f.clamp(0.0, 1.0)))
    }

    fn text(&self, element_id: u32) -> Option<String> {
        match element_id {
            PATCH_TEXT => self.screen.patch_caption.clone(),
            _ => None,
        }
    }
}

impl Frontend {
    /// `gmDataPatchUI`'s construction, at the boot swap.
    pub fn build_datapatch(&mut self, display: (u32, u32)) {
        match DataPatch::build(&self.ui, display) {
            Ok(d) => {
                self.datapatch = Some(d);
                self.log_datapatch("built: connect 0.0, patch 0.0");
            }
            Err(e) => self.fatal = Some(e),
        }
    }

    /// `gmDataPatchUI::UseTime` (§3.6.4), on the UI tick: (a) the connect meter fills the
    /// moment `currServerRecID_` is set; (b) the disk-space poll is skipped (§3.6.6 item
    /// 7); (c) both levels `>= 1.0` and the character set arrived → INTRO.
    pub fn datapatch_use_time(&mut self) {
        let connected = self.session.current_server_set();
        let received_set = self.flow.persistant().received_set();
        let Some(d) = self.datapatch.as_mut() else {
            return;
        };
        if d.connect_level < 1.0 && connected && d.set_connect_level(1.0) {
            self.log_datapatch("SetConnectLevel(1.0)");
        }
        let Some(d) = self.datapatch.as_ref() else {
            return;
        };
        if d.connect_level >= 1.0 && d.patch_level >= 1.0 && received_set {
            self.flow.queue_ui_mode(mode::INTRO);
        }
    }

    /// `gmDataPatchUI::OnDDDEvent(event, value)` (§3.6.5): arms 1–5, a `CMP EAX,5` over a
    /// six-entry table; 6 and 7 are ignored. Every text goes to `m_patchText`.
    pub fn datapatch_ddd_event(&mut self, event: u32, value: u32) {
        let caption = |ui: &UiEnv, key: &str, percent: Option<i32>, total: Option<u32>| {
            ui.strings.get_named(STRINGS, key).map(|e| {
                e.render(|tok| match tok {
                    TOKEN_PERCENT => percent.map(|p| p.to_string()),
                    TOKEN_TOTAL => total.map(|t| t.to_string()),
                    _ => None,
                })
            })
        };
        let Some(d) = self.datapatch.as_mut() else {
            return;
        };
        if !d.registered {
            return;
        }
        let text = match event {
            // 0 `DDD_PatchtimeInterrogation` — raised by nothing; 1 `DDD_RegionSet` — the
            // shared exit, a no-op.
            0 if d.expected == EXPECTED_UNKNOWN => {
                caption(&self.ui, "ID_DataPatch_Interrogation", None, None)
            }
            // 2 `DDD_PatchtimePending`: shown only while `m_expected` is unknown.
            2 if d.expected == EXPECTED_UNKNOWN => {
                caption(&self.ui, "ID_DataPatch_Waiting", None, Some(value))
            }
            // 3 `DDD_PatchtimeBegin`.
            3 => {
                d.expected = value;
                caption(&self.ui, "ID_DataPatch_Patching", None, None)
            }
            // 4 `DDD_PatchtimeEnd`: de-register, normalise, full, done.
            4 => {
                d.registered = false;
                if d.expected == EXPECTED_UNKNOWN {
                    d.expected = 0;
                }
                d.received = d.expected;
                d.set_patch_level(1.0);
                caption(&self.ui, "ID_DataPatch_PatchingDone", None, None)
            }
            // 5 `DDD_DataDownloaded`: the progress line.
            5 => {
                d.received = d.received.wrapping_add(value);
                if d.expected == EXPECTED_UNKNOWN {
                    return;
                }
                let fraction = if d.expected == 0 {
                    1.0
                } else {
                    d.received as f32 / d.expected as f32
                };
                d.set_patch_level(fraction.clamp(0.0, 1.0));
                let percent = (d.patch_level * 100.0) as i32;
                let total = d.expected >> 10;
                caption(
                    &self.ui,
                    "ID_DataPatch_PatchProgress",
                    Some(percent),
                    Some(total),
                )
            }
            _ => None,
        };
        let Some(d) = self.datapatch.as_mut() else {
            return;
        };
        if let Some(t) = text {
            // The patch Text's `SetText(StringInfo)`, written through (item DD1 stage 2).
            if let Some(tp) = TextProps::from_master(&self.ui.mp) {
                for e in d.mgr.find_all(PATCH_TEXT) {
                    d.mgr.set_prop_marked(
                        e,
                        tp.entry,
                        ac_dat::uilayout::PropValue::String(ac_types::cp1252::encode(&t)),
                    );
                }
            }
            d.patch_caption = Some(t);
        }
        self.log_datapatch(&format!("DDD event {event} (value {value:#x})"));
    }

    /// The page's draw list.
    pub fn datapatch_items(&self) -> Option<Vec<DrawItem>> {
        let d = self.datapatch.as_ref()?;
        let ctx = DrawCtx {
            origin: (0, 0),
            text_props: TextProps::from_master(&self.ui.mp),
            strings: Some(&self.ui.strings),
            cell_chrome: None,
            scopes: &[],
            alpha_of: None,
        };
        // Every value is written into the tree (item DD1 stage 2).
        Some(build_draw_list(
            &d.mgr,
            d.root,
            &ac_ui::binding::NoBindings,
            &ctx,
        ))
    }

    /// One log line with both readouts as the screen will draw them.
    fn log_datapatch(&self, what: &str) {
        let Some(d) = self.datapatch.as_ref() else {
            return;
        };
        let ctx = DrawCtx {
            origin: (0, 0),
            text_props: TextProps::from_master(&self.ui.mp),
            strings: Some(&self.ui.strings),
            cell_chrome: None,
            scopes: &[],
            alpha_of: None,
        };
        let connect = d
            .connect_text
            .and_then(|el| ac_ui::draw::authored_text(&ctx, &d.mgr.elements[el]));
        let patch = d.patch_caption.clone().or_else(|| {
            d.mgr
                .get_element(PATCH_TEXT)
                .and_then(|el| ac_ui::draw::authored_text(&ctx, &d.mgr.elements[el]))
        });
        println!(
            "datapatch: t={:.3} {what} — connect {:.1} {:?}, patch {:.1} {:?}",
            self.t0.elapsed().as_secs_f64(),
            d.connect_level,
            connect,
            d.patch_level,
            patch
        );
    }
}

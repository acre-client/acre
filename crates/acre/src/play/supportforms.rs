//! The Report Abuse and Urgent Assistance forms — `ui/panels.md` §6.41 (A·R402), item AB1.
//!
//! Two three-page side panels (PanelID 1 `gmAbuseUI`, layout `0x21000018`; PanelID 14
//! `gmUrgentAssistanceUI`, layout `0x2100001F`). Each page is a frame whose property `59` is 0
//! in exactly one of the panel's three states, so `SetState` on the panel IS the page turn —
//! [`App::support_form_page`] writes the panel root's state and nothing else. The panels are
//! reached by their keymap toggles (`ui/actions.md` rows 134 / 141: `0x10000003` / `0x1000000B`,
//! §6.41 as CORRECTED by A·R417), through the generic
//! `DoVisibilityToggleAction`. The text-entry releasers (messages `0x12` / `0x44`) are
//! `play::releasers` (§6.29, item FE5); the abuse answer (`0x4B8`–`0x4BA`) is
//! `App::abuse_report_response` there.

use ac_proto::chat::ChatAction;
use ac_proto::outbound::ActionPayload;
use ac_proto::PString;
use ac_ui::tree::STATE_GHOSTED;

use super::app::App;
use super::releasers::{abuse, urgent};

/// `gmAbuseUI` — PanelID 1, its three states and its buttons (§6.41's first table).
pub mod abuse_form {
    pub const PANEL_ID: u32 = 1;
    /// The panel's root — the element carrying ToggleAbusePanel (§6.41); its state is the page.
    pub const ROOT: u32 = 0x1000_00FB;
    /// The warning page `0x100000FF`.
    pub const STATE_WARNING: u32 = 0x1000_0008;
    /// The two boxes `0x10000103`.
    pub const STATE_FORM: u32 = 0x1000_0009;
    /// The result Text `0x1000010A`.
    pub const STATE_RESULT: u32 = 0x1000_000A;
    pub const REPORT_BUTTON: u32 = 0x1000_0102;
    pub const CANCEL_BUTTON: u32 = 0x1000_0101;
    pub const DONE_BUTTON: u32 = 0x1000_010C;
}

/// `gmUrgentAssistanceUI` — PanelID 14, its three states and its buttons (§6.41's second table).
pub mod urgent_form {
    pub const PANEL_ID: u32 = 14;
    /// The panel's root — the element carrying ToggleUrgentAssistancePanel (§6.41).
    pub const ROOT: u32 = 0x1000_01B3;
    /// The warning `0x100001B4`.
    pub const STATE_WARNING: u32 = 0x1000_000E;
    /// The entry `0x100001B8`.
    pub const STATE_ENTRY: u32 = 0x1000_000F;
    /// *"Your message has been sent. …"* `0x100001BE`.
    pub const STATE_SENT: u32 = 0x1000_0010;
    pub const OK_BUTTON: u32 = 0x1000_01B7;
    pub const CANCEL_BUTTON: u32 = 0x1000_01B6;
    pub const DONE_BUTTON: u32 = 0x1000_01C0;
}

/// `0x400` — the Help channel (`net/messages-outbound.md` §3.13).
const HELP_CHANNEL: u32 = 0x400;

impl App {
    fn form_hits(&self, element: usize, id: u32) -> bool {
        self.ui
            .index_of(id)
            .is_some_and(|b| b == element || self.ui.gameplay.is_descendant(element, b))
    }

    /// `SetState(state)` on the form's panel — the page turn (§6.41): the panel's ROOT element
    /// (`0x100000FB` / `0x100001B3`, the one whose states hide the pages), found by its id —
    /// never the docked container's PanelID child, whose own desc may not hold the three states
    /// (an unknown state folds to 0, `framework.md` §3.4; item FX4).
    fn support_form_page(&mut self, root: u32, state: u32) {
        if let Some(e) = self.ui.index_of(root) {
            self.ui.gameplay.set_state(e, state);
        }
    }

    fn form_button_state(&mut self, id: u32, state: u32) {
        if let Some(e) = self.ui.index_of(id) {
            self.ui.gameplay.set_button_state(e, state);
        }
    }

    fn form_field(&self, id: u32) -> String {
        self.text_field_text(id).unwrap_or_default().to_string()
    }

    fn form_set_field(&mut self, id: u32, text: String) {
        if let Some(e) = self.ui.index_of(id) {
            self.set_field_text(e, text);
        }
    }

    /// Message 1 from either form's buttons. Answers whether `element` was one of them.
    pub fn support_forms_press(&mut self, element: usize) -> bool {
        use abuse_form as a;
        use urgent_form as u;
        // Report Abuse.
        if self.form_hits(element, a::REPORT_BUTTON) {
            self.support_form_page(a::ROOT, a::STATE_FORM);
            self.abuse_handle_selection();
            return true;
        }
        if self.form_hits(element, abuse::SUBMIT) {
            self.report_abuse();
            return true;
        }
        if self.form_hits(element, a::CANCEL_BUTTON) || self.form_hits(element, a::DONE_BUTTON) {
            self.abuse_reset();
            return true;
        }
        // Urgent Assistance.
        if self.form_hits(element, u::OK_BUTTON) {
            self.support_form_page(u::ROOT, u::STATE_ENTRY);
            return true;
        }
        if self.form_hits(element, urgent::SUBMIT) {
            self.urgent_assistance_send();
            return true;
        }
        if self.form_hits(element, u::CANCEL_BUTTON) || self.form_hits(element, u::DONE_BUTTON) {
            self.urgent_assistance_cancel();
            return true;
        }
        false
    }

    /// `gmAbuseUI::HandleSelection`: the world selection — not the player, existing, and a
    /// player (`IsPlayer`, weenie vtable `+0x10`) — has its `NAME_APPROPRIATE` name written
    /// into the name box. Otherwise the box is left as it is.
    fn abuse_handle_selection(&mut self) {
        let sel = self.selected.as_ref().map_or(0, |(g, _)| *g);
        let me = self.session.player_id().map_or(0, |p| p.0);
        if sel == 0 || sel == me || !self.world_is_player(sel) {
            return;
        }
        let name = self.object_name(sel);
        self.form_set_field(abuse::NAME_BOX, name);
    }

    /// `gmAbuseUI::ReportAbuse` (§6.41): either box empty → *"Please specify character and
    /// complaint."* at chat type `0x1A`, nothing sent, the page stays; else `0x0140
    /// AbuseLogRequest {name, 1, complaint}`, then `SetState(0x1000000A)` and
    /// `SetPageThreeText(ID_Abuse_PageThree_WaitText)`. The answer `0x4B8`–`0x4BA` replaces
    /// that line (`App::abuse_report_response`).
    fn report_abuse(&mut self) {
        let name = self.form_field(abuse::NAME_BOX);
        let complaint = self.form_field(abuse::COMPLAINT_BOX);
        if name.is_empty() || complaint.is_empty() {
            self.add_text_to_scroll("Please specify character and complaint.", 0x1A, 0);
            return;
        }
        self.log(&format!(
            "-> 0x0140 AbuseLogRequest {name:?} 1 ({} chars)",
            complaint.len()
        ));
        self.send_payload(&ActionPayload::AbuseLogRequest {
            name: PString::new(&name),
            code: 1,
            text: PString::new(&complaint),
        });
        self.support_form_page(abuse_form::ROOT, abuse_form::STATE_RESULT);
        self.abuse_result_text = self
            .ui
            .strings
            .get_named(
                crate::panels::launched::UI_TABLE,
                "ID_Abuse_PageThree_WaitText",
            )
            .map(|e| e.render(|_| None));
        let t = self.abuse_result_text.clone();
        self.write_text_by_id(abuse::RESULT_TEXT, t);
    }

    /// `gmAbuseUI::Reset` (§6.41, A·R417, item AB2) — the one body Cancel `0x10000101` and
    /// Done `0x1000010C` call, in order: hide the panel; empty the name box, then the
    /// complaint box; Continue to `0xD`; the panel to the warning page `0x10000008`. The
    /// result Text `0x1000010B` is NOT touched (it keeps page three's last line). Nothing else
    /// resets the form — the toggle's hide / re-show keeps the page and both boxes.
    fn abuse_reset(&mut self) {
        self.ui.set_panel_visible(abuse_form::PANEL_ID, false);
        self.form_set_field(abuse::NAME_BOX, String::new());
        self.form_set_field(abuse::COMPLAINT_BOX, String::new());
        self.form_button_state(abuse::SUBMIT, STATE_GHOSTED);
        self.support_form_page(abuse_form::ROOT, abuse_form::STATE_WARNING);
    }

    /// The urgent form's Continue (§6.41): a non-empty entry → `0x0147 ChannelBroadcast
    /// {0x400 Help, text}` — the message a typed Help broadcast sends — then
    /// `SetState(0x10000010)`; an empty entry → nothing.
    fn urgent_assistance_send(&mut self) {
        let text = self.form_field(urgent::ENTRY);
        if text.is_empty() {
            return;
        }
        self.log(&format!(
            "-> 0x0147 ChannelBroadcast 0x400 Help ({} chars)",
            text.len()
        ));
        self.send_payload(&ActionPayload::Chat(ChatAction::ChannelBroadcast {
            channel: HELP_CHANNEL,
            message: PString::new(&text),
        }));
        self.support_form_page(urgent_form::ROOT, urgent_form::STATE_SENT);
    }

    /// The urgent form's Cancel and Done (§6.41): hide, clear the entry, Continue to `0xD`,
    /// `SetState(0x1000000E)`.
    fn urgent_assistance_cancel(&mut self) {
        self.ui.set_panel_visible(urgent_form::PANEL_ID, false);
        self.form_set_field(urgent::ENTRY, String::new());
        self.form_button_state(urgent::SUBMIT, STATE_GHOSTED);
        self.support_form_page(urgent_form::ROOT, urgent_form::STATE_WARNING);
    }
}

//! The server confirmation band's gameplay dialog — `ui/panels.md` §6.19 "the server
//! confirmation band", item CD1.
//!
//! `ClientUISystem::Handle_Character__ConfirmationRequest` is a seven-case switch
//! (`types/enums.md` §10.5): type 1 goes to the allegiance panel (`play::allegiance`),
//! type 4 to the fellowship panel, and types 2 / 3 / 5 / 6 / 7 to the five
//! `CM_Character::SendNotice_*_ConfirmationRequest` notices — "plain text-plus-two-buttons
//! dialogs". Only three call sites answer `0x0275` (`net/messages-outbound.md` §3.17.7):
//! the allegiance and fellowship closes (types 1 and 4) and
//! `gmGamePlayUI::CloseGameplayConfirmationDialog`, "the generic one — the NPC path", so
//! the five land on `gmGamePlayUI::MakeGameplayConfirmationDialog`:
//! `{0x8E = 1, 0xAC modal = true, 0xC5 text}`, queue default 2. On close, type 1 + the
//! gameplay context → `Event_ConfirmationResponse(type, server_context, yes)` and the
//! latch clears.

use ac_proto::interact::{confirmation, InteractAction};
use ac_proto::outbound::ActionPayload;
use ac_ui::dialog::{DialogRequest, DialogResult};

use super::app::App;

/// `gmGamePlayUI`'s gameplay-confirmation latch: the open dialog's context and the
/// server's `(type, context)` it answers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GameplayConfirm {
    /// The `DialogFactory` context of the open dialog.
    pub dialog: u32,
    /// The `0x0274`'s `type` word, echoed unchanged.
    pub kind: i32,
    /// The `0x0274`'s `context` word, echoed unchanged.
    pub server_context: u32,
}

/// Does `kind` reach `MakeGameplayConfirmationDialog` (the five `CM_Character` notices)?
pub fn is_gameplay_confirmation(kind: i32) -> bool {
    matches!(
        kind,
        confirmation::ALTER_SKILL
            | confirmation::ALTER_ATTRIBUTE
            | confirmation::CRAFT_INTERACTION
            | confirmation::USE_AUGMENTATION
            | confirmation::YESNO
    )
}

/// `ui/panels.md` §6.19.1 (b) step 2: types 2, 3, 5 and 6 show the server's text followed by
/// the one literal `" Continue?"` (`PStringBase<char>::operator+`, the server's text on the
/// left); type 7 shows it unchanged.
pub fn gameplay_confirmation_text(kind: i32, text: &str) -> String {
    if kind == confirmation::YESNO {
        text.to_string()
    } else {
        format!("{text} Continue?")
    }
}

impl App {
    /// The five `gmGamePlayUI` receivers for a `0x0274` of type 2 / 3 / 5 / 6 / 7
    /// (`ui/panels.md` §6.19.1 (b), item CD2): **first, unconditionally**, the server's context
    /// and the type go into the latch (`+0xC0` / `+0xBC`); then the text; then
    /// `MakeGameplayConfirmationDialog`, which opens nothing while `+0xB8` holds a box.
    ///
    /// So a second question over an open box (§6.19.1 (e)) is not shown but TAKES OVER the
    /// answer target: the player keeps seeing the first text, a click answers the second, and
    /// the first is never answered. Otherwise the request is `{0x8E = 1, 0xAC modal, 0xC5}`,
    /// queue 2, the DAT's Yes / No.
    pub fn make_gameplay_confirmation(&mut self, kind: i32, server_context: u32, text: &str) {
        if let Some(held) = self.gameplay_confirm.as_mut() {
            let (old_kind, old_context) = (held.kind, held.server_context);
            held.kind = kind;
            held.server_context = server_context;
            self.log(&format!(
                "confirmation: type {kind} ctx {server_context} arrived over the open box (type {old_kind} ctx {old_context}) — not shown; the latch now answers it (§6.19.1 (e))"
            ));
            return;
        }
        let text = gameplay_confirmation_text(kind, text);
        let req = DialogRequest::confirmation(text.as_str()).modal();
        match self.make_dialog(req) {
            Ok(dialog) => {
                self.gameplay_confirm = Some(GameplayConfirm {
                    dialog,
                    kind,
                    server_context,
                });
                self.ui.fit_dialog(&mut self.dialogs, dialog);
                self.log(&format!(
                    "confirmation: type {kind} ctx {server_context} — {text:?} (dialog {dialog})"
                ));
            }
            Err(e) => self.log(&format!("confirmation dialog: {e:?}")),
        }
    }

    /// `gmGamePlayUI::RecvNotice_CloseDialog` → `CloseGameplayConfirmationDialog`
    /// (§6.19): the gameplay context answers `0x0275 {type, server_context, yes}` both
    /// ways and the latch clears. Answers whether `context` was the gameplay dialog.
    pub fn gameplay_confirm_close_dialog(&mut self, context: u32, yes: bool) -> bool {
        let Some(held) = self.gameplay_confirm.filter(|c| c.dialog == context) else {
            return false;
        };
        self.gameplay_confirm = None;
        let p = ActionPayload::Interact(InteractAction::ConfirmationResponse {
            kind: held.kind,
            context: held.server_context,
            accepted: u32::from(yes),
        });
        self.log(&format!(
            "confirmation: dialog {context} answered {yes} → {p:?}"
        ));
        self.send_payload(&p);
        true
    }

    /// `gmGamePlayUI::RecvNotice_AbortConfirmationRequest` (`0x0276`, §6.19.1 (d)): only when
    /// BOTH the type and the server's context equal the latch's — then `CloseDialog` on the box,
    /// whose close broadcast still matches the latch and so answers **`0x0275 {type, ctx, 0}`**
    /// at once (the box's data has no `0x92`: missing = No); then the latch clears. Any other
    /// pair does nothing; an abort after the answer finds the latch empty.
    ///
    /// A box still WAITING in queue 2 (behind a non-modal queue-2 box — an invite, a swear, a
    /// slumlord or a callback question) when its abort arrives is `panels.md` §6.19.1 (g) row 1:
    /// retail's `CloseDialog` sends the `0x5FC` notice and `gmGamePlayUI::RecvNotice_CloseDialog`
    /// reads `0x8E` first — a FAULT, so there is no `0x0275` and no behaviour past it to copy.
    /// [DERIVED — ruling of 2026-10-08: parity copies jank, never a crash — the shared close body's waiting arm drops the entry with NO notice, so no `0x0275 {type, ctx, 0}` goes out (CD2's reading sent one); the latch is zeroed below; items CD2 / POP11]
    pub fn gameplay_abort_confirmation(&mut self, kind: i32, server_context: u32) {
        let Some(held) = self
            .gameplay_confirm
            .filter(|c| c.kind == kind && c.server_context == server_context)
        else {
            return;
        };
        self.log(&format!(
            "confirmation: 0x0276 {{{kind}, {server_context}}} closes dialog {} (§6.19.1 (d))",
            held.dialog
        ));
        self.close_dialog(held.dialog, DialogResult::No);
        self.gameplay_confirm = None;
    }
}

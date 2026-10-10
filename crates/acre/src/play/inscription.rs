//! The item INSCRIPTION on the examination window — `ui/panels.md` §6.25.9 and
//! `net/messages-outbound.md` §3.23 (A·R242), item ED2.
//!
//! Three elements of the item body: the inscription Text `0x1000013E` (an editable Text on
//! the ONE edit route, `play::textfield`), the signature Text `0x1000013F` and the Field
//! `0x10000137` behind both. `SetInscription` writes them on every appraisal (item 1),
//! `SetInscriptionEditableState` decides whether the Text types (item 2), a press on the
//! read-only field says why (item 3), focus gained previews the signature (item 4), and
//! focus LOST is the commit — `0x00BF` iff the text changed (item 6).

use ac_object::AppraisalProfile;
use ac_proto::outbound::ActionPayload;
use ac_proto::wire::PString;
use ac_ui::panels::examination as ex;

use super::app::App;
use super::textfield::{narrow, widen};

/// `L"<Inscribe here>"` — item 1 step 4's placeholder.
pub const PLACEHOLDER: &str = "<Inscribe here>";
/// The Text's state while it shows the placeholder (item 1 step 1).
pub const STATE_PLACEHOLDER: u32 = 0x1000_0050;
/// The Text's state while it shows a text (item 1 step 4, item 4).
const STATE_TEXT: u32 = 1;
/// `PublicWeenieDesc._bitfield` `BF_INSCRIBABLE` (`world/inventory.md`).
const BF_INSCRIBABLE: u32 = 0x2;
/// `HookAppraisal_BF` `BF_INSCRIBABLE` (`types/appraisal.md` §3.7).
const HOOK_INSCRIBABLE: u32 = 0x1;
/// `ClientSystem::AddTextToScroll`'s type for item 3's lines.
const REASON_TYPE: u32 = 0x1A;

/// `ItemExamineUI`'s inscription members: `cur_objid` (+4), `m_scribe_name` (+0x94),
/// `m_scribe_account` (+0x98), `m_old_inscription` (+0x9C), and the signature Text's
/// current text.
#[derive(Debug, Default, Clone)]
pub struct Inscription {
    pub cur_objid: u32,
    pub scribe_name: String,
    pub scribe_account: String,
    pub old_inscription: String,
    pub signature: String,
}

impl App {
    /// The examined weenie's `PublicWeenieDesc._bitfield`, when the object resolves.
    fn weenie_bitfield(&self, object: u32) -> Option<u32> {
        self.session
            .objects()
            .find(|o| o.gid.0 == object)
            .map(|o| self.session.object_bitfield(o.gid.0))
    }

    /// `ItemExamineUI::SetInscription(profile)` (item 1), from `SetAppraiseInfo`.
    pub fn set_inscription(&mut self, object: u32, profile: &AppraisalProfile) {
        let (Some(text), Some(sig)) = (
            self.ui.index_of(ex::ITEM_INSCRIPTION),
            self.ui.index_of(ex::ITEM_INSCRIPTION_SIGNATURE),
        ) else {
            return;
        };
        self.inscription.cur_objid = object;
        // 1. The Text → 0x10000050 and cleared; the signature cleared; the three strings "".
        self.ui.gameplay.set_state(text, STATE_PLACEHOLDER);
        self.set_field_text(text, String::new());
        self.inscription.signature.clear();
        self.inscription_signature_write();
        self.inscription.scribe_name.clear();
        self.inscription.scribe_account.clear();
        self.inscription.old_inscription.clear();
        // 2. Inscribable: a hook's hook profile bit, else the weenie's own bit.
        // [DERIVED — `ACCWeenieObject::IsHook()` (vslot +0x74) is not stated; read as "the
        // profile carries a hook profile".]
        let inscribable = match &profile.hook {
            Some(h) => h.bitfield & HOOK_INSCRIBABLE != 0,
            None => self
                .weenie_bitfield(object)
                .is_some_and(|b| b & BF_INSCRIBABLE != 0),
        };
        if inscribable {
            // 4. Strings 8 ScribeName, 7 Inscription, 23 ScribeAccount.
            let string = |id: u32| {
                profile
                    .props
                    .strings
                    .get(&id)
                    .map(|p| widen(&p.0))
                    .unwrap_or_default()
            };
            let scribe = string(8);
            let inscription = string(7);
            let account = string(23);
            if scribe.is_empty() {
                self.set_field_text(text, PLACEHOLDER.to_string());
            } else if !inscription.is_empty() {
                self.ui.gameplay.set_state(text, STATE_TEXT);
                self.set_field_text(text, inscription.clone());
                let mut s = format!("--{scribe}");
                if self.player_is_psr() && !account.is_empty() {
                    s.push_str(&format!(" <{account}>"));
                }
                self.inscription.signature = s;
                self.inscription_signature_write();
            }
            // [DERIVED — the members' writes at item 1 are not listed; they follow from
            // item 6's stated consequences ("leaving the field unchanged sends nothing"):
            // `m_scribe_name` / `m_scribe_account` / `m_old_inscription` := strings 8 / 23 / 7.]
            self.inscription.scribe_name = scribe;
            self.inscription.scribe_account = account;
            self.inscription.old_inscription = inscription;
        }
        // 3 / 5. Hidden when not inscribable, shown when it is.
        self.ui.gameplay.set_visible(text, inscribable);
        self.ui.gameplay.set_visible(sig, inscribable);
        // 6.
        self.set_inscription_editable_state();
    }

    /// Whether the scribe is this player: `_stricmp` against the player's own name.
    fn scribe_is_me(&self) -> bool {
        self.inscription
            .scribe_name
            .eq_ignore_ascii_case(&self.char_name)
    }

    /// `gmExaminationUI::RecvNotice_ServerSaysMoveItem` (item 2's second caller): the
    /// examined object moved — picking it up re-decides. Heard on the same four answers
    /// and the notify-flagged descriptor the vivid indicator hears
    /// ([`crate::panels::vivid::set_selected_reruns`]).
    pub fn inscription_hears(&mut self, ev: &crate::Event) {
        use ac_proto::answers::ItemAnswer as A;
        let cur = self.inscription.cur_objid;
        if cur == 0 {
            return;
        }
        let moved = match ev {
            crate::Event::ItemAnswer { answer, .. } => match answer.as_ref() {
                A::ServerSaysContainId { item, .. } | A::WieldObject { item, .. } => *item == cur,
                A::RemoveObject { object } | A::PutObjectIn3D { object } => *object == cur,
                _ => false,
            },
            crate::Event::DescriptorMovedItem { object, .. } => object.0 == cur,
            _ => false,
        };
        if moved {
            self.set_inscription_editable_state();
        }
    }

    /// `ItemExamineUI::SetInscriptionEditableState` (item 2): EDITABLE iff the weenie
    /// resolves AND carries `BF_INSCRIBABLE` AND ((no scribe, or the scribe is you) AND
    /// it is owned by you — OR you are a PSR). Editable → 0x16 and 0x27 both 1 on the
    /// Text and the background NOT mouse-visible; else both 0 and the background takes the
    /// press.
    pub fn set_inscription_editable_state(&mut self) {
        let (Some(text), Some(bg)) = (
            self.ui.index_of(ex::ITEM_INSCRIPTION),
            self.ui.index_of(ex::ITEM_INSCRIPTION_BG),
        ) else {
            return;
        };
        let cur = self.inscription.cur_objid;
        let editable = self
            .weenie_bitfield(cur)
            .is_some_and(|b| b & BF_INSCRIBABLE != 0)
            && (((self.inscription.scribe_name.is_empty() || self.scribe_is_me())
                && self.owned_by_player(cur))
                || self.player_is_psr());
        for spelling in [&b"UICore_Text_editable"[..], b"UICore_Text_selectable"] {
            if let Some(n) = self.ui.mp.name_id(spelling) {
                // `SetEditable` / `SetSelectable` → `MakeRootDirtyHere` (`widgets.md` §3.1.2).
                self.ui.gameplay.set_prop_marked(
                    text,
                    n,
                    ac_dat::uilayout::PropValue::Bool(editable),
                );
            }
        }
        if self.ensure_text_field(text) {
            if let Some(f) = self.text_fields.fields.get_mut(&text) {
                f.edit.editable = editable;
                f.edit.selectable = editable;
            }
        }
        self.ui.gameplay.elements[bg].mouse_visible_req = !editable;
    }

    /// `ItemExamineUI::HandleInscriptionMousePresses` (item 3): element message 0x1C with
    /// action 7 on the background `0x10000137` — the Text is read-only, so one line at
    /// `0x1A` says why. Answers whether `element` was the background.
    pub fn inscription_press(&mut self, element: usize, action: u32) -> bool {
        if self.ui.gameplay.elements[element].desc.element_id != ex::ITEM_INSCRIPTION_BG
            || action != ac_ui::input::SELECT_LEFT
        {
            return false;
        }
        let Some(text) = self.ui.index_of(ex::ITEM_INSCRIPTION) else {
            return true;
        };
        if self.text_bool(text, b"UICore_Text_editable") {
            return true;
        }
        const NOT_IN_INVENTORY: &str = "Item must be in your inventory to inscribe.";
        let cur = self.inscription.cur_objid;
        let line = if !self.inscription.scribe_name.is_empty() {
            if self.scribe_is_me() {
                Some(NOT_IN_INVENTORY.to_string())
            } else {
                Some(format!(
                    "Only {} can change the inscription",
                    self.inscription.scribe_name
                ))
            }
        } else {
            match self.weenie_bitfield(cur) {
                None => Some(NOT_IN_INVENTORY.to_string()),
                Some(b) if b & BF_INSCRIBABLE == 0 => {
                    Some("This item is not inscribable.".to_string())
                }
                Some(_) => {
                    let wielded = self
                        .session
                        .inventory()
                        .get(cur)
                        .is_some_and(|n| n.weenie.location != 0);
                    (!wielded).then(|| NOT_IN_INVENTORY.to_string())
                }
            }
        };
        if let Some(l) = line {
            self.add_text_to_scroll(&l, REASON_TYPE, 0);
        }
        true
    }

    /// `ItemExamineUI::HandleInscriptionGainingFocus` (item 4): no scribe → the Text to
    /// state 1 and cleared (the placeholder goes); always, the signature = `--` + YOUR name.
    pub fn inscription_gaining_focus(&mut self) {
        let Some(text) = self.ui.index_of(ex::ITEM_INSCRIPTION) else {
            return;
        };
        if self.inscription.scribe_name.is_empty() {
            self.ui.gameplay.set_state(text, STATE_TEXT);
            self.set_field_text(text, String::new());
        }
        self.inscription.signature = format!("--{}", self.char_name);
        self.inscription_signature_write();
    }

    /// `ItemExamineUI::HandleInscriptionLosingFocus` (item 6) — THE COMMIT: `cur_objid` 0 →
    /// nothing; the plain text narrowed to 8-bit; `0x00BF {cur_objid, text}` iff (the text
    /// is not empty OR there is a scribe) AND it differs from `m_old_inscription`; an empty
    /// text → the placeholder back and the scribe cleared, else the scribe is you;
    /// `m_old_inscription` := the text.
    pub fn inscription_losing_focus(&mut self) {
        let cur = self.inscription.cur_objid;
        let Some(text_el) = self.ui.index_of(ex::ITEM_INSCRIPTION) else {
            return;
        };
        if cur == 0 {
            return;
        }
        let bytes = narrow(
            self.text_field_text(ex::ITEM_INSCRIPTION)
                .unwrap_or_default(),
        );
        let text = widen(&bytes);
        let send = (!text.is_empty() || !self.inscription.scribe_name.is_empty())
            && text != self.inscription.old_inscription;
        if send {
            self.log(&format!("inscription: {cur:#010x} {text:?} → 0x00BF"));
            self.send_payload(&ActionPayload::SetInscription {
                object: cur,
                inscription: PString(bytes),
            });
        }
        if text.is_empty() {
            self.ui.gameplay.set_state(text_el, STATE_PLACEHOLDER);
            self.set_field_text(text_el, PLACEHOLDER.to_string());
            self.inscription.signature.clear();
            self.inscription_signature_write();
            self.inscription.scribe_name.clear();
            self.inscription.scribe_account.clear();
        } else {
            self.inscription.scribe_name = self.char_name.clone();
        }
        self.inscription.old_inscription = text;
    }
}

impl App {
    /// The signature Text `0x1000013F` ← `inscription.signature` (`SetText`, item DD1 stage 2).
    fn inscription_signature_write(&mut self) {
        let sig = self.inscription.signature.clone();
        self.write_text_by_id(
            ac_ui::panels::examination::ITEM_INSCRIPTION_SIGNATURE,
            Some(sig),
        );
    }
}

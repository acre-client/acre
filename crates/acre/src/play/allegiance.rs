//! The allegiance panel's confirmation dialogs — `ui/panels.md` §6.5.2 (A·R248), item AL1.
//!
//! Swear, Break and Kick send nothing when clicked. Each opens a LOCAL yes/no dialog
//! (`{0x8E = 1, 0xC5 = text}`: not modal, queue 2, the DAT's Yes / No) and only the Yes
//! reaches the wire (`net/messages-outbound.md` §3.14.4). The fourth maker answers an
//! incoming swear (`0x0274` type 1 → `0x0275`), the panel's only use of that band.
//! Every dialog goes through the ONE dialog path: `App::dialogs` + `App::close_dialog`.

use ac_dat::stringtable::VarValue;
use ac_proto::allegiance::AllegianceAction;
use ac_proto::interact::InteractAction;
use ac_proto::outbound::ActionPayload;
use ac_types::ObjectId;
use ac_ui::dialog::{DialogRequest, DialogResult};
use ac_ui::panels::allegiance as ids;

use super::app::App;
use crate::panels::launched;

/// `ConfirmationType` 1, `ALLEGIANCE_SWEAR_CONFIRM` (`types/enums.md` §10.5).
pub const ALLEGIANCE_SWEAR_CONFIRM: i32 = 1;

/// `PropertyInt 30` AllegianceRank — `UpdatePlayerData`'s `InqInt(0x1E)` (§6.5, A·R531).
const ALLEGIANCE_RANK_INT: u32 = 0x1E;

/// `gmAllegianceUI`'s dialog fields (§6.5.2 item 1). A context is `Some` while its
/// dialog is up; the latches hold what the maker remembered when it opened.
#[derive(Debug, Clone, Copy, Default)]
pub struct AllegianceDialogs {
    /// `+0x648 m_swearContext`.
    pub swear: Option<u32>,
    /// `+0x64C m_acceptSwearContext`.
    pub accept: Option<u32>,
    /// `+0x650 m_breakContext`.
    pub break_: Option<u32>,
    /// `+0x654 m_kickContext`.
    pub kick: Option<u32>,
    /// `+0x608 m_iidPossibleNewPatron` — the swear latch.
    pub possible_new_patron: u32,
    /// `+0x60C m_iidPossibleKickedVassal` — the kick latch.
    pub possible_kicked_vassal: u32,
    /// `+0x610 m_uiAcceptSwearServerContextID` — the server's `0x0274` context.
    pub accept_server_context: u32,
}

impl App {
    /// `gmAllegianceUI::ListenToElementMessage`, message 1 (§6.5.2 item 2): the click
    /// on Swear / Break / Kick runs its maker and stores nothing. Answers whether
    /// `element` is one of the three (a ghosted one never gets here, §4.4.3).
    pub fn allegiance_button_press(&mut self, element: usize) -> bool {
        let mut n = Some(element);
        let id = loop {
            let Some(k) = n else {
                return false;
            };
            let id = self.ui.gameplay.elements[k].desc.element_id;
            if matches!(id, ids::SWEAR_BUTTON | ids::BREAK_BUTTON | ids::KICK_BUTTON) {
                break id;
            }
            n = self.ui.gameplay.elements[k].parent;
        };
        match id {
            ids::SWEAR_BUTTON => self.make_swear_confirmation(),
            ids::BREAK_BUTTON => self.make_break_confirmation(),
            _ => self.make_kick_confirmation(),
        };
        true
    }

    /// The UI-table string `key` with its one variable `PLAYER` = `name` (§6.5.2 item 3:
    /// `ID_Player`, `compute_str_hash("PLAYER")`).
    fn allegiance_text(&self, key: &str, name: &str) -> String {
        let strings = launched::Strings {
            tables: &self.ui.strings,
            fmt: &self.ui.number_format,
        };
        let name = name.to_string();
        strings.ui(key, &move |v| {
            (v == "PLAYER").then(|| VarValue::Str(name.clone()))
        })
    }

    /// §6.5.2 item 3's request `{0x8E = 1, 0xC5 = text}` through
    /// `DialogFactory::MakeDialogInCurrentUI`: no modal, no queue (queue 2), no
    /// topmost, no duration, the DAT's Yes / No. The context, or `None` if none opened.
    fn open_allegiance_dialog(&mut self, text: String) -> Option<u32> {
        let req = DialogRequest::confirmation(text);
        let ctx = match self.make_dialog(req) {
            Ok(ctx) => ctx,
            Err(e) => {
                self.log(&format!("allegiance dialog: {e:?}"));
                return None;
            }
        };
        self.ui.fit_dialog(&mut self.dialogs, ctx);
        Some(ctx)
    }

    /// The tree record's bare `_name` for `id` (Break's and Kick's substitution —
    /// §6.5.2 item 3, not `GetFullName`).
    fn allegiance_record_name(&self, id: ObjectId) -> Option<String> {
        let tree = self.session.allegiance().tree()?;
        let name = tree.data(id)?.data.name.text().into_owned();
        (!name.is_empty()).then_some(name)
    }

    /// `MakeSwearConfirmationDialog`: guard 1 the context; guard 2 the world
    /// selection's `GetObjectName(selectedID, NAME_APPROPRIATE)`, read now; the latch
    /// `m_iidPossibleNewPatron = selectedID` once the dialog is open.
    fn make_swear_confirmation(&mut self) -> bool {
        if self.allegiance_dialogs.swear.is_some() {
            return false;
        }
        let Some(selected) = self.selected.as_ref().map(|(gid, _)| *gid) else {
            return false;
        };
        if self.name_parts(selected).is_none() {
            return false;
        }
        let name = self.object_name(selected);
        if name.is_empty() {
            return false;
        }
        let text = self.allegiance_text("ID_Allegiance_SwearConfirmation", &name);
        let Some(ctx) = self.open_allegiance_dialog(text) else {
            return false;
        };
        self.allegiance_dialogs.swear = Some(ctx);
        self.allegiance_dialogs.possible_new_patron = selected;
        self.log(&format!("allegiance: swear to {name}? (ctx {ctx})"));
        true
    }

    /// `MakeBreakConfirmationDialog`: the patron is `GetPatron(me)` of the stored tree;
    /// no patron (or no name) opens nothing; nothing is remembered.
    fn make_break_confirmation(&mut self) -> bool {
        if self.allegiance_dialogs.break_.is_some() {
            return false;
        }
        let a = self.session.allegiance();
        let Some(patron) = a.tree().and_then(|t| t.patron(a.player_id())) else {
            return false;
        };
        let Some(name) = self.allegiance_record_name(patron) else {
            return false;
        };
        let text = self.allegiance_text("ID_Allegiance_BreakConfirmation", &name);
        let Some(ctx) = self.open_allegiance_dialog(text) else {
            return false;
        };
        self.allegiance_dialogs.break_ = Some(ctx);
        self.log(&format!("allegiance: break from {name}? (ctx {ctx})"));
        true
    }

    /// `MakeKickConfirmationDialog`: `GetData(m_iidSelectedVassal)`; a vassal not in
    /// the tree opens nothing; the latch `m_iidPossibleKickedVassal` once it is open.
    fn make_kick_confirmation(&mut self) -> bool {
        if self.allegiance_dialogs.kick.is_some() {
            return false;
        }
        let vassal = self.vassal_selected.unwrap_or(0);
        let Some(name) = self.allegiance_record_name(ObjectId(vassal)) else {
            return false;
        };
        let text = self.allegiance_text("ID_Allegiance_KickConfirmation", &name);
        let Some(ctx) = self.open_allegiance_dialog(text) else {
            return false;
        };
        self.allegiance_dialogs.kick = Some(ctx);
        self.allegiance_dialogs.possible_kicked_vassal = vassal;
        self.log(&format!("allegiance: kick {name}? (ctx {ctx})"));
        true
    }

    /// `RecvNotice_SwearAllegianceRequest` → `MakeAcceptSwearConfirmationDialog(name,
    /// context)` (§6.5.2 item 6): `0x0274` of type 1. The guard is the accept context
    /// only (no name guard); the latch is the server's context.
    pub fn recv_swear_allegiance_request(&mut self, name: &str, context: u32) {
        if self.allegiance_dialogs.accept.is_some() {
            return;
        }
        let text = self.allegiance_text("ID_Allegiance_AcceptSwearConfirmation", name);
        let Some(ctx) = self.open_allegiance_dialog(text) else {
            return;
        };
        self.allegiance_dialogs.accept = Some(ctx);
        self.allegiance_dialogs.accept_server_context = context;
        self.log(&format!(
            "allegiance: {name} would swear to us (server ctx {context})"
        ));
    }

    /// `RecvNotice_AbortConfirmationRequest(type, context)` (§6.5.2 item 5): type 1 only;
    /// the context word is never compared. `CloseDialog` on the accept dialog runs the
    /// close broadcast FIRST — which still matches the accept context and so answers
    /// `0x0275 {1, ctx, 0}` — then the two fields clear and `UpdateSwearButton` runs
    /// (ours: every compose's `sync_social`). An accept box still WAITING behind another
    /// queue-2 box is `panels.md` §6.19.1 (g) row 2 (retail faults): the shared body's waiting
    /// arm drops it with no notice — no `0x0275` — and the fields clear below (item POP11).
    pub fn recv_abort_confirmation_request(&mut self, kind: i32, _context: u32) {
        if kind != ALLEGIANCE_SWEAR_CONFIRM {
            return;
        }
        if let Some(ctx) = self.allegiance_dialogs.accept {
            self.close_dialog(ctx, DialogResult::No);
        }
        self.allegiance_dialogs.accept = None;
        self.allegiance_dialogs.accept_server_context = 0;
    }

    /// `gmAllegianceUI::~gmAllegianceUI` (§6.5.2 item 5, items ALLEG1 / ALLEG2): FIRST
    /// `UnRegisterAllNoticeHandlers` on its notice sub-object (`+0x5F8`), THEN
    /// `DialogFactory::CloseDialog` on all four contexts in field order, each zeroed after its
    /// close. Its own `RecvNotice_CloseDialog` hears none of them, so nothing is sent (A·R507
    /// [A4]). A·R519 CORRECTED (§6.5.2 item 5, §6.7.7 item 9 (d); item ALLEG3): this is not
    /// where an open box is answered — the gameplay screen's `Reset`
    /// ([`App::ui_main_framework_reset`]) already closed every open one through this panel's
    /// live handler (an incoming-swear box: `0x0275 {1, ctx, 0}`), so the four fields are zero
    /// here and the closes find nothing. A zero context is `CloseDialog(0)`, a no-op
    /// (`frontend.md` §6.5's note).
    pub fn allegiance_panel_destroyed(&mut self) {
        self.allegiance_notices_registered = false;
        if let Some(ctx) = self.allegiance_dialogs.swear {
            self.close_dialog(ctx, DialogResult::No);
        }
        self.allegiance_dialogs.swear = None;
        if let Some(ctx) = self.allegiance_dialogs.accept {
            self.close_dialog(ctx, DialogResult::No);
        }
        self.allegiance_dialogs.accept = None;
        if let Some(ctx) = self.allegiance_dialogs.break_ {
            self.close_dialog(ctx, DialogResult::No);
        }
        self.allegiance_dialogs.break_ = None;
        if let Some(ctx) = self.allegiance_dialogs.kick {
            self.close_dialog(ctx, DialogResult::No);
        }
        self.allegiance_dialogs.kick = None;
    }

    /// `gmAllegianceUI::Update`'s panel writes (`ui/panels.md` §6.5, A·R81; item DD1 stage
    /// 2): the allegiance name, your followers and rank (the buffed text + state
    /// `0x10000014` when your `Int 30` differs from your record's rank, A·R531 / item
    /// ALLEGP1); `UpdateMonarchData` /
    /// `UpdatePatronData` (the names, the merged PATRON/MONARCH caption, the followers, your
    /// own `_cp_tithed` in the XP row, the XP sub-field `SetVisible(1)` only for a merged
    /// patron-monarch, the block ghosted `0xD` while that character is offline); and
    /// `UpdateVassalsData` (one row per vassal in wire order: name, XP, the "(Offline)"
    /// child `SetVisible(!IsLoggedIn)`).
    pub fn allegiance_panel_write(&mut self) {
        use crate::panels::held::{self, Held};
        use ac_ui::binding::{Bindings, Scope};
        use ac_ui::panels::allegiance as a;
        let Some(entry) = self.ui.text_props().map(|tp| tp.entry) else {
            return;
        };
        let model = self.session.allegiance();
        let b = crate::panels::AllegiancePanelBindings { model };
        let n = b.vassals().len();
        self.ui.sync_list(a::VASSAL_LIST, n);
        let b = crate::panels::AllegiancePanelBindings {
            model: self.session.allegiance(),
        };
        let g = &self.ui.gameplay;
        let Some(host) = g.get_element(super::hud::SUB_ALLEGIANCE) else {
            return;
        };
        let mut w = Vec::new();
        let mut shows: Vec<(usize, bool)> = Vec::new();
        // `UpdatePlayerData`'s rank (§6.5, A·R531): `Q` = your `Int 30`, pre-set 0. Read
        // stored, as every `InqInt` here is: the int enchantment pass is a no-op unless the
        // Enchantable filter lists 30, and `types/character.md` §3.3.2 does not give its
        // int list (spec silent; this client builds no int pass anywhere).
        let q = self
            .session
            .player_properties()
            .and_then(|p| p.ints.get(&ALLEGIANCE_RANK_INT).copied())
            .unwrap_or(0);
        if let Some((text, state)) = b.player_rank(q) {
            held::each(g, host, a::PLAYER_RANK, Held::Text(Some(text)), &mut w);
            for i in g.find_all_in_subtree(host, a::PLAYER_RANK) {
                w.push((i, Held::State(state)));
            }
        } else {
            held::each(g, host, a::PLAYER_RANK, Held::Text(None), &mut w);
        }
        for id in [
            a::ALLEGIANCE_NAME,
            a::PLAYER_FOLLOWERS,
            a::MONARCH_LABEL,
            a::MONARCH_NAME,
            a::MONARCH_FOLLOWERS,
            a::PATRON_NAME,
        ] {
            held::each(g, host, id, Held::Text(b.text(id)), &mut w);
        }
        for field in [a::MONARCH_FIELD, a::PATRON_FIELD] {
            let sc = Scope {
                host: field,
                index: 0,
                outer: 0,
            };
            for f in g.find_all_in_subtree(host, field) {
                held::each(
                    g,
                    f,
                    a::XP_VALUE,
                    Held::Text(b.text_in(sc, a::XP_VALUE)),
                    &mut w,
                );
                for i in g.find_all_in_subtree(f, a::XP_FIELD) {
                    shows.push((i, !b.hidden_in(sc, a::XP_FIELD)));
                }
                for id in [
                    a::MONARCH_LABEL,
                    a::MONARCH_NAME,
                    a::MONARCH_FOLLOWERS,
                    a::PATRON_LABEL,
                    a::PATRON_NAME,
                ] {
                    for i in g.find_all_in_subtree(f, id) {
                        let st = b
                            .state_in(sc, id)
                            .unwrap_or(g.elements[i].desc.default_state);
                        w.push((i, Held::State(st)));
                    }
                }
            }
        }
        if let Some(list) = g.find_in_subtree(host, a::VASSAL_LIST) {
            for (index, &r) in g.list_items(list).iter().enumerate() {
                let sc = Scope {
                    host: a::VASSAL_LIST,
                    index,
                    outer: 0,
                };
                for id in [a::ROW_NAME, a::ROW_XP] {
                    held::each(g, r, id, Held::Text(b.text_in(sc, id)), &mut w);
                }
                for i in g.find_all_in_subtree(r, a::ROW_STATUS) {
                    shows.push((i, !b.hidden_in(sc, a::ROW_STATUS)));
                }
            }
        }
        held::apply(&mut self.ui.gameplay, entry, w);
        for (i, v) in shows {
            self.ui.gameplay.set_visible(i, v);
        }
    }

    /// `gmAllegianceUI::RecvNotice_CloseDialog` for a type-1 dialog (§6.5.2 item 4): the
    /// first of swear, accept, break, kick whose context matches. Answers whether one
    /// did. No arm touches the panel.
    pub fn allegiance_close_dialog(&mut self, context: u32, yes: bool) -> bool {
        let d = &mut self.allegiance_dialogs;
        let payload = if d.swear == Some(context) {
            let patron = d.possible_new_patron;
            d.swear = None;
            d.possible_new_patron = 0;
            yes.then_some(ActionPayload::Allegiance(
                AllegianceAction::SwearAllegiance {
                    patron: ObjectId(patron),
                },
            ))
        } else if d.accept == Some(context) {
            let server = d.accept_server_context;
            d.accept = None;
            d.accept_server_context = 0;
            // It answers both ways.
            Some(ActionPayload::Interact(
                InteractAction::ConfirmationResponse {
                    kind: ALLEGIANCE_SWEAR_CONFIRM,
                    context: server,
                    accepted: u32::from(yes),
                },
            ))
        } else if d.break_ == Some(context) {
            d.break_ = None;
            // `GetPatron(me)` asked AGAIN, now; the id is not tested (0 if lost).
            yes.then(|| {
                let a = self.session.allegiance();
                let patron = a.tree().and_then(|t| t.patron(a.player_id()));
                ActionPayload::Allegiance(AllegianceAction::BreakAllegiance {
                    target: patron.unwrap_or(ObjectId(0)),
                })
            })
        } else if d.kick == Some(context) {
            let vassal = d.possible_kicked_vassal;
            d.kick = None;
            d.possible_kicked_vassal = 0;
            yes.then_some(ActionPayload::Allegiance(
                AllegianceAction::BreakAllegiance {
                    target: ObjectId(vassal),
                },
            ))
        } else {
            return false;
        };
        if let Some(p) = payload {
            self.log(&format!(
                "allegiance: dialog {context} answered {yes} → {p:?}"
            ));
            self.send_payload(&p);
        } else {
            self.log(&format!(
                "allegiance: dialog {context} answered No — nothing sent"
            ));
        }
        true
    }
}

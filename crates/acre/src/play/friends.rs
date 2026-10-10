//! The Social tab's friends and squelch pages — `ui/panels.md` §6.30 (`gmFriendsUI`) and
//! §6.31 (`gmSquelchUI`), A·R253; item FR1.
//!
//! **Friends.** The panel owns a `FriendDataList` (the wire's records verbatim) and a
//! ListBox whose rows are a separate display built from it. Both are kept here, on the
//! App, whether the page is shown or not — retail's `PostInit` subscribes the panel to the
//! friends notice and it updates while hidden. The five `0x0021` update types act on the
//! model and the rows exactly as §6.30's table; nothing is printed for any of them (the
//! lines are the server's `0xF7E0`). Add and Remove change nothing locally — the answer
//! does; `@friends remove -all` is the one local clear.
//!
//! **Squelch.** The rows are the installed `SquelchDB`'s CHARACTER table only (an account
//! squelch rides it with its account word set), rebuilt on every `0x01F4`. Every panel
//! send carries object 0 and chat type 1; nothing changes until the next `0x01F4`.

use std::cmp::Ordering;

use ac_proto::chat::ChatAction;
use ac_proto::friends::{update_type, FriendAction, FriendData, FriendsUpdate};
use ac_proto::outbound::ActionPayload;
use ac_proto::PString;
use ac_ui::panels::{friends as fids, squelch as sids};
use ac_ui::tree::{ListBoxMessage, ListBoxPress, STATE_GHOSTED};

use super::app::App;
use super::releasers::LIST_CAP;
use super::textfield::{narrow, widen};
use super::titles::wcscmp;

/// PlayerOption `0x27 AppearOffline` — the page's `UIOption_Checkbox` (§6.30).
pub const APPEAR_OFFLINE: u32 = 0x27;

/// Weenie errors the panel shows itself (`ui/chat.md` §3.8.1's rows).
const ERR_FRIENDS_FULL: u32 = 0x561;
const ERR_NOT_A_FRIEND: u32 = 0x563;

/// One friends row: `AddFriendDisplay(name, id, online)`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FriendRow {
    pub id: u32,
    pub name: String,
    pub online: bool,
}

/// `m_friendsList` and the ListBox's rows, top to bottom.
#[derive(Debug, Clone, Default)]
pub struct FriendsPanel {
    pub model: Vec<FriendData>,
    pub rows: Vec<FriendRow>,
}

/// `gmFriendsUI::FindSortedInsertPosition(name, online)` (§6.30): an online row goes
/// before the first offline row or the first online row it precedes; an offline row skips
/// the online rows and goes before the first offline row it precedes; else the end.
/// "Precedes" is `wcscmp(new, row) < 0` — an equal name goes after.
pub fn friend_insert_position(rows: &[FriendRow], name: &str, online: bool) -> usize {
    rows.iter()
        .position(|r| {
            let precedes = wcscmp(name, &r.name) == Ordering::Less;
            if online {
                !r.online || precedes
            } else {
                !r.online && precedes
            }
        })
        .unwrap_or(rows.len())
}

/// `SquelchInfo::IsEmpty`: no bit set in 0…0x7F.
fn squelch_info_empty(info: &ac_proto::SquelchInfo) -> bool {
    !(0..0x80).any(|b| info.squelch_msgs.bit(b))
}

/// `gmSquelchUI::RefreshSquelchDisplay`'s rows off an installed database (§6.31): the
/// character table in its stored order, stopping at the first EMPTY entry, each row placed
/// by `wcscmp` on its name (no grouping); `true` = the entry's account word is non-zero.
pub fn squelch_rows(db: &ac_proto::SquelchDb) -> Vec<(String, bool)> {
    let mut rows: Vec<(String, bool)> = Vec::new();
    for (_, info) in &db.characters {
        if squelch_info_empty(info) {
            break;
        }
        let name = widen(&info.name.0);
        let at = rows
            .iter()
            .position(|(r, _)| wcscmp(&name, r) == Ordering::Less)
            .unwrap_or(rows.len());
        rows.insert(at, (name, info.is_zone != 0));
    }
    rows
}

impl App {
    fn social_button(&mut self, id: u32, on: bool) {
        if let Some(e) = self.ui.index_of(id) {
            self.ui
                .gameplay
                .set_button_state(e, if on { 1 } else { STATE_GHOSTED });
        }
    }

    fn hits(&self, element: usize, id: u32) -> bool {
        self.ui
            .index_of(id)
            .is_some_and(|b| b == element || self.ui.gameplay.is_descendant(element, b))
    }

    /// The selected row's index in the list `list_id`.
    fn selected_row(&self, list_id: u32) -> Option<usize> {
        let list = self.ui.index_of(list_id)?;
        let row = self.ui.gameplay.listbox_selected(list)?;
        self.ui
            .gameplay
            .list_items(list)
            .iter()
            .position(|&r| r == row)
    }

    /// Re-clone one row per entry of a list (a rebuild drops the selection); `keep` puts
    /// the selection back on that row index.
    fn social_rows_rebuild(&mut self, list_id: u32, count: usize, keep: Option<usize>) {
        let (Some(wp), Some(list)) = (self.ui.wprops, self.ui.index_of(list_id)) else {
            return;
        };
        match self
            .ui
            .gameplay
            .listbox_set_items(&self.ui.set, &wp, list, count)
        {
            Ok(rows) => {
                self.ui.list_counts.insert(list_id, count);
                if let Some(r) = keep.and_then(|i| rows.get(i).copied()) {
                    self.ui.gameplay.listbox_select(&wp, list, Some(r));
                }
            }
            Err(e) => self.log(&format!("social list {list_id:#x} did not build: {e}")),
        }
        self.social_rows_write(list_id);
    }

    /// The rows' displayed name and state, written into the fresh row clones (item DD1
    /// stage 2): each row's name Text gets its text (`AddItem`'s row build) and its state —
    /// friends `0x10000054` online / `0x10000055` offline (§6.30), squelch account /
    /// character (§6.31) — which the authored `pass_to_children` hands the status / type
    /// child as well.
    fn social_rows_write(&mut self, list_id: u32) {
        use crate::panels::held::{self, Held};
        let (Some(entry), Some(list)) = (
            self.ui.text_props().map(|tp| tp.entry),
            self.ui.index_of(list_id),
        ) else {
            return;
        };
        let g = &self.ui.gameplay;
        let mut w = Vec::new();
        for (i, &r) in g.list_items(list).iter().enumerate() {
            let (name, state, name_id, child_id) = if list_id == fids::FRIENDS_LIST {
                let Some(f) = self.friends_panel.rows.get(i) else {
                    break;
                };
                let st = if f.online {
                    fids::STATE_ONLINE
                } else {
                    fids::STATE_OFFLINE
                };
                (f.name.clone(), st, fids::ROW_NAME, fids::ROW_STATUS)
            } else if list_id == sids::SQUELCH_LIST {
                let Some((n, account)) = self.squelch_panel_rows.get(i) else {
                    break;
                };
                let st = if *account {
                    sids::STATE_ACCOUNT
                } else {
                    sids::STATE_CHARACTER
                };
                (n.clone(), st, sids::ROW_NAME, sids::ROW_TYPE)
            } else {
                return;
            };
            held::each(g, r, name_id, Held::Text(Some(name)), &mut w);
            held::each(g, r, name_id, Held::State(state), &mut w);
            held::each(g, r, child_id, Held::State(state), &mut w);
        }
        held::apply(&mut self.ui.gameplay, entry, w);
    }

    // ------------------------------------------------------------------ friends

    /// `AddFriendDisplay`: one row at its sorted place. Answers the row's index.
    fn add_friend_display(&mut self, f: &FriendData) -> usize {
        let name = widen(&f.name.0);
        let online = f.online != 0;
        let at = friend_insert_position(&self.friends_panel.rows, &name, online);
        self.friends_panel.rows.insert(
            at,
            FriendRow {
                id: f.id,
                name,
                online,
            },
        );
        at
    }

    /// The row index that holds `id`, after a rebuild, for a remembered selection.
    fn friend_row_of(&self, id: u32) -> Option<usize> {
        self.friends_panel.rows.iter().position(|r| r.id == id)
    }

    /// Every `0x0021` the session holds, delivered in order (`RecvNotice_UpdateFriendsList`).
    pub fn friends_drain(&mut self) {
        for u in self.session.take_friends_updates() {
            self.friends_notice(&u);
        }
    }

    /// `gmFriendsUI::RecvNotice_UpdateFriendsList` — §6.30's five update types.
    pub fn friends_notice(&mut self, u: &FriendsUpdate) {
        let first = u.friends.first();
        match (u.update_type, first) {
            (update_type::FULL_LIST, _) => {
                self.friends_panel.model = u.friends.clone();
                self.friends_panel.rows.clear();
                for f in &u.friends {
                    self.add_friend_display(f);
                }
                let n = self.friends_panel.rows.len();
                self.social_rows_rebuild(fids::FRIENDS_LIST, n, None);
                self.friends_update_buttons();
            }
            (update_type::ADDED, Some(f)) => {
                // Inserted at the head, no duplicate test; one row added — the
                // selection stays on the row it was on.
                let sel = self.selected_row(fids::FRIENDS_LIST);
                self.friends_panel.model.insert(0, f.clone());
                let at = self.add_friend_display(f);
                let keep = sel.map(|i| if i >= at { i + 1 } else { i });
                let n = self.friends_panel.rows.len();
                self.social_rows_rebuild(fids::FRIENDS_LIST, n, keep);
                self.friends_update_buttons();
            }
            (update_type::REMOVED | update_type::REMOVED_ALT, Some(f)) => {
                // The LAST model entry equal by id AND name (`FriendData::operator==`).
                if let Some(i) = self
                    .friends_panel
                    .model
                    .iter()
                    .rposition(|m| m.id == f.id && m.name == f.name)
                {
                    self.friends_panel.model.remove(i);
                }
                // Selection cleared; the first row with the id deleted.
                if let Some(i) = self.friend_row_of(f.id) {
                    self.friends_panel.rows.remove(i);
                }
                let n = self.friends_panel.rows.len();
                self.social_rows_rebuild(fids::FRIENDS_LIST, n, None);
                self.friends_update_buttons();
            }
            (update_type::STATUS_CHANGED, Some(f)) => {
                // The model is untouched. The selected row remembered, the id's row
                // deleted, a fresh row added (it re-sorts), the remembered row re-selected;
                // no `UpdateButtons`. [DERIVED — when the remembered row IS the deleted one,
                // retail's re-select is §6.30 UNKNOWN (ii): ours leaves nothing selected.]
                let sel = self.selected_row(fids::FRIENDS_LIST);
                let deleted = self.friend_row_of(f.id);
                let remembered = sel
                    .filter(|&s| Some(s) != deleted)
                    .and_then(|s| self.friends_panel.rows.get(s).cloned());
                if let Some(i) = deleted {
                    self.friends_panel.rows.remove(i);
                }
                self.add_friend_display(f);
                let keep =
                    remembered.and_then(|r| self.friends_panel.rows.iter().position(|x| *x == r));
                let n = self.friends_panel.rows.len();
                self.social_rows_rebuild(fids::FRIENDS_LIST, n, keep);
            }
            _ => {}
        }
    }

    /// `gmFriendsUI::UpdateButtons` (§6.29 / §6.30): Remove `1` iff a row is selected;
    /// Send Tell `1` iff a row is selected and it is online; Add `1` iff the model is under
    /// the cap — whatever the name entry holds.
    pub fn friends_update_buttons(&mut self) {
        let sel = self
            .selected_row(fids::FRIENDS_LIST)
            .and_then(|i| self.friends_panel.rows.get(i).cloned());
        let under = self.friends_panel.model.len() < LIST_CAP;
        self.social_button(fids::REMOVE_BUTTON, sel.is_some());
        self.social_button(fids::SEND_TELL_BUTTON, sel.is_some_and(|r| r.online));
        self.social_button(fids::ADD_BUTTON, under);
    }

    /// Messages `0x12` / `0x44` from the name entry, while under the cap: Add `0xD` when
    /// the entry is empty, else `1`.
    pub fn friends_name_edited(&mut self) {
        if self.friends_panel.model.len() < LIST_CAP {
            let empty = self
                .text_field_text(fids::NAME_ENTRY)
                .map_or(true, str::is_empty);
            self.social_button(fids::ADD_BUTTON, !empty);
        }
    }

    /// `gmFriendsUI::Request_AddFriend(name)`: at the cap weenie error `0x561` and nothing
    /// sent; else `0x0018 {name}` exactly as typed. Nothing changes locally.
    fn request_add_friend(&mut self, name: &str) {
        if self.friends_panel.model.len() >= LIST_CAP {
            self.chat_failure(ERR_FRIENDS_FULL, "");
            return;
        }
        self.log(&format!("-> 0x0018 AddFriend {name:?}"));
        self.send_payload(&ActionPayload::Friends(FriendAction::AddFriend {
            name: PString(narrow(name)),
        }));
    }

    fn clear_entry(&mut self, id: u32) {
        if let Some(e) = self.ui.index_of(id) {
            self.set_field_text(e, String::new());
        }
    }

    /// Message 1 from the friends page's buttons and the Appear Offline checkbox.
    /// Answers whether `element` was one of them.
    pub fn friends_button_press(&mut self, element: usize) -> bool {
        if self.hits(element, fids::ADD_BUTTON) {
            let typed = self
                .text_field_text(fids::NAME_ENTRY)
                .unwrap_or_default()
                .to_string();
            self.request_add_friend(&typed);
            self.clear_entry(fids::NAME_ENTRY);
            self.social_button(fids::ADD_BUTTON, false);
            return true;
        }
        if self.hits(element, fids::REMOVE_BUTTON) {
            let sel = self
                .selected_row(fids::FRIENDS_LIST)
                .and_then(|i| self.friends_panel.rows.get(i).cloned());
            if let Some(r) = sel {
                self.log(&format!(
                    "-> 0x0017 RemoveFriend {:#010x} ({})",
                    r.id, r.name
                ));
                self.send_payload(&ActionPayload::Friends(FriendAction::RemoveFriend {
                    friend_id: r.id,
                }));
            }
            return true;
        }
        if self.hits(element, fids::SEND_TELL_BUTTON) {
            let sel = self
                .selected_row(fids::FRIENDS_LIST)
                .and_then(|i| self.friends_panel.rows.get(i).cloned());
            if let Some(r) = sel {
                self.start_tell(&r.name);
            }
            return true;
        }
        if self.hits(element, fids::APPEAR_OFFLINE_CHECKBOX) {
            let value = !self.player_option(APPEAR_OFFLINE);
            self.set_option(APPEAR_OFFLINE, value);
            return true;
        }
        false
    }

    /// The friends list's messages 4 / `0x43` — raised on the PRESS by the ListBox's own
    /// `SetSelectedItem` ([`App::listbox_press`], LISTSEL1): the row selected by the list, then
    /// `UpdateButtons`. Answers whether `p` is the friends list's.
    pub fn friends_row_message(&mut self, p: &ListBoxPress, _m: ListBoxMessage) -> bool {
        if Some(p.list) != self.ui.index_of(fids::FRIENDS_LIST) {
            return false;
        }
        self.friends_update_buttons();
        true
    }

    /// `DoFriends` (`ui/chat.md` §2 rows 75–77) with the panel's four notices (§6.30).
    pub fn friends_command(&mut self, argv: &[String]) {
        let rest = |from: usize| argv.get(from..).map(|a| a.join(" ")).unwrap_or_default();
        match argv.first().map(|a| a.to_ascii_lowercase()).as_deref() {
            Some("add") => {
                if argv.len() < 2 {
                    self.chat_reply(
                        "You must specify the name of the friend you wish to add.",
                        ac_social::chat::ERROR_CHAT_TYPE,
                    );
                } else {
                    self.request_add_friend(&rest(1));
                }
            }
            Some("remove") => {
                if argv.get(1).map(String::as_str) == Some("-all") {
                    self.friends_remove_all();
                } else if argv.len() >= 2 {
                    self.friends_remove_named(&rest(1));
                } else {
                    // §2 row 75 (A·R379): no name → this line at `0x1A`, nothing sent.
                    self.chat_reply(
                        "You must specify the name of the friend you wish to remove.",
                        ac_social::chat::ERROR_CHAT_TYPE,
                    );
                }
            }
            Some("online") => self.friends_display(true),
            None => self.friends_display(false),
            // `@friends old` (`ui/chat.md` §2.1 row 75): `SendFriendsCommand(0, "")` — the
            // 12-byte `0xF7CD` on queue 2 (`messages-outbound.md` §3.27, item OL1).
            Some("old") => {
                let step = self.session.send_friends_command(0, "");
                let _ = self.emit(&step);
                self.log("-> 0xF7CD FriendsCommand (0, \"\") on queue 2");
            }
            Some(_) => self.chat_reply(
                "Invalid friends command specified.",
                ac_social::chat::ERROR_CHAT_TYPE,
            ),
        }
    }

    /// `@friends remove <name>`: the MODEL walked; each stored name, any leading `+`
    /// stripped, `_stricmp` against the argument; the first match sends `0x0017`, no match
    /// shows weenie error `0x563`.
    fn friends_remove_named(&mut self, name: &str) {
        let want = narrow(name);
        let hit = self.friends_panel.model.iter().find(|f| {
            let stored = f.name.0.strip_prefix(b"+").unwrap_or(&f.name.0);
            stored.eq_ignore_ascii_case(&want)
        });
        match hit.map(|f| f.id) {
            Some(id) => {
                self.log(&format!("-> 0x0017 RemoveFriend {id:#010x} ({name})"));
                self.send_payload(&ActionPayload::Friends(FriendAction::RemoveFriend {
                    friend_id: id,
                }));
            }
            None => self.chat_failure(ERR_NOT_A_FRIEND, ""),
        }
    }

    /// `@friends remove -all`: `0x0025` FIRST, then the model and the ListBox emptied
    /// locally, then the line at chat type 0 — no answer is awaited.
    fn friends_remove_all(&mut self) {
        self.log("-> 0x0025 ClearFriends");
        self.send_payload(&ActionPayload::Friends(FriendAction::ClearFriends));
        self.friends_panel.model.clear();
        self.friends_panel.rows.clear();
        self.social_rows_rebuild(fids::FRIENDS_LIST, 0, None);
        self.chat_reply("Your friends list has been cleared.\n", 0);
    }

    /// `RecvNotice_ChatCommand_DisplayFriends(online_only)`: the rows in display order.
    fn friends_display(&mut self, online_only: bool) {
        if self.friends_panel.model.is_empty() {
            self.chat_reply("Your friends list is empty!\n", 0);
            return;
        }
        self.chat_reply("Your friends:\n", 0);
        let lines: Vec<String> = self
            .friends_panel
            .rows
            .iter()
            .filter(|r| r.online || !online_only)
            .map(|r| {
                if r.online {
                    format!("  {} (Online)\n", r.name)
                } else {
                    format!("  {}\n", r.name)
                }
            })
            .collect();
        if lines.is_empty() {
            self.chat_reply("  You have no friends that are online.\n", 0);
        }
        for l in lines {
            self.chat_reply(&l, 0);
        }
    }

    // ------------------------------------------------------------------ squelch

    /// `gmSquelchUI::RefreshSquelchDisplay` — run by `UpdateSquelchPanel`, which every
    /// installed `0x01F4` raises: flush, selection cleared, one row per listed entry,
    /// `UpdateButtons`.
    pub fn squelch_refresh(&mut self) {
        self.squelch_panel_rows = squelch_rows(self.session.chat().squelch().database());
        let n = self.squelch_panel_rows.len();
        self.social_rows_rebuild(sids::SQUELCH_LIST, n, None);
        self.squelch_update_buttons();
    }

    /// Message 1 from the squelch page's three buttons (§6.31, `messages-outbound.md`
    /// §3.12.3.1). Answers whether `element` was one of them.
    pub fn squelch_button_press(&mut self, element: usize) -> bool {
        for (id, account) in [
            (sids::SQUELCH_CHARACTER_BUTTON, false),
            (sids::SQUELCH_ACCOUNT_BUTTON, true),
        ] {
            if self.hits(element, id) {
                let typed = self
                    .text_field_text(sids::NAME_ENTRY)
                    .unwrap_or_default()
                    .to_string();
                self.squelch_send(true, account, &typed);
                self.clear_entry(sids::NAME_ENTRY);
                self.social_button(id, false);
                return true;
            }
        }
        if self.hits(element, sids::REMOVE_BUTTON) {
            let sel = self
                .selected_row(sids::SQUELCH_LIST)
                .and_then(|i| self.squelch_panel_rows.get(i).cloned());
            if let Some((name, account)) = sel {
                self.squelch_send(false, account, &name);
            }
            return true;
        }
        false
    }

    /// `0x0058 {add, 0, name, 1}` or `0x0059 {add, name}` — the name narrowed, as typed.
    fn squelch_send(&mut self, add: bool, account: bool, name: &str) {
        let add = u32::from(add);
        let payload = if account {
            self.log(&format!("-> 0x0059 ModifyAccountSquelch {add} {name:?}"));
            ChatAction::ModifyAccountSquelch {
                add,
                account: PString(narrow(name)),
            }
        } else {
            self.log(&format!(
                "-> 0x0058 ModifyCharacterSquelch {add} 0 {name:?} 1"
            ));
            ChatAction::ModifyCharacterSquelch {
                add,
                object: ac_types::ObjectId(0),
                name: PString(narrow(name)),
                chat_type: 1,
            }
        };
        self.send_payload(&ActionPayload::Chat(payload));
    }
}

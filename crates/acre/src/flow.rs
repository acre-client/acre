//! The UI-mode machine — `specs/ui/frontend.md` §3 — and `UIPersistantData` (§4).
//!
//! Retail's `UIFlow` is a singleton owning a registry of **eight** UI modes, a
//! pointer to the one `UIMainFramework` currently up, and a queued "next mode"
//! word. Nothing switches screens synchronously: a screen calls
//! `QueueUIMode(id)`, which only writes a field, and the swap happens on the
//! next per-frame tick (§3.1). The outgoing framework is **destroyed** and the
//! incoming one constructed (§3.2) — screens do not persist. The one thing that
//! does is [`UiPersistantData`] (§4), which is how a fresh `CharacterSet`
//! reaches whatever screen is up.
//!
//! This module is the machine only: it owns no widgets, no DAT and no socket.
//! A caller drives it by calling [`UiFlow::queue_ui_mode`] whenever a screen
//! asks for a swap and [`UiFlow::commit_on_tick`] exactly once per frame, then
//! builds/destroys its own screen objects from the returned [`Swap`]. That
//! keeps §3.1's whole law — *any code may queue a mode at any time; at most one
//! swap happens per frame, at the tick* — in one testable place.

use ac_proto::CharacterSet;
use ac_types::ObjectId;

/// The eight mode ids, in `gmUIFlow::gmUIFlow`'s **registration order**
/// (§3.3). The ids are NOT the layout enum space — §3's first practical
/// consequence is that every one of them is also a valid `UILAYOUT` enum
/// naming a *different* layout, so the two must never be mixed.
pub mod mode {
    /// `gmDataPatchUI` — layout enum `0x10000001` (§3.6). The boot mode.
    pub const DATAPATCH: u32 = 0x1000_0003;
    /// `gmIntroUI` — layout enum `0x10000002` (§3.7).
    pub const INTRO: u32 = 0x1000_0001;
    /// `gmCharacterManagementUI` — layout enum `0x10000005` (§5).
    pub const CHARACTERMANAGEMENT: u32 = 0x1000_000A;
    /// `gmGamePlayUI` — layout enum `0x10000006` (`panels.md` §5.1).
    pub const GAMEPLAY: u32 = 0x1000_0008;
    /// `gmEpilogueUI` — layout enum `0x10000037` (§3.5).
    pub const EPILOGUE: u32 = 0x1000_0009;
    /// `gmDisconnectedUI` — layout enum `0x10000003` (§3.4).
    pub const DISCONNECTED: u32 = 0x1000_0002;
    /// `gmCharGenMainUI` — layout enum `0x10000039` (§6).
    pub const CHARGEN: u32 = 0x1000_000B;
    /// `gmCreditsUI` — layout enum `0x10000004`.
    pub const CREDITS: u32 = 0x1000_0005;
}

/// §3.3's table, in registration order. `gmUIFlow`'s constructor is the only
/// place it is populated, and [`UiFlow::commit_on_tick`] reproduces
/// `UseNewMode`'s first act: a mode with no row in this table swaps nothing.
pub const REGISTERED: [u32; 8] = [
    mode::DATAPATCH,
    mode::INTRO,
    mode::CHARACTERMANAGEMENT,
    mode::GAMEPLAY,
    mode::EPILOGUE,
    mode::DISCONNECTED,
    mode::CHARGEN,
    mode::CREDITS,
];

/// A mode's short name, for logs and gate output.
pub fn mode_name(id: u32) -> &'static str {
    match id {
        mode::DATAPATCH => "DATAPATCH",
        mode::INTRO => "INTRO",
        mode::CHARACTERMANAGEMENT => "CHARACTERMANAGEMENT",
        mode::GAMEPLAY => "GAMEPLAY",
        mode::EPILOGUE => "EPILOGUE",
        mode::DISCONNECTED => "DISCONNECTED",
        mode::CHARGEN => "CHARGEN",
        mode::CREDITS => "CREDITS",
        0 => "(none)",
        _ => "(unregistered)",
    }
}

/// One edge of §3.4's transition graph: the screen that queues it, the trigger,
/// and the mode queued.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Edge {
    pub from: u32,
    pub trigger: &'static str,
    pub to: u32,
}

/// §3.4's **whole** transition graph, and it is closed: `UIFramework::QueueUIMode`
/// has exactly 18 rel32 call sites image-wide in both builds, and the only other
/// entries are the boot (one direct call to `UIFlow::QueueUIMode`) and the two
/// error paths — [`UiFlow::recv_notice_server_died`] and
/// [`UiFlow::recv_notice_character_error`], both of which reach
/// `QueueUIModeWithError`.
///
/// The boot row's `from` is 0: nothing is up when `gmUIFlow`'s constructor runs.
/// **A swap this table does not name does not exist** — [`UiFlow::queue_ui_mode`]
/// refuses one rather than performing a transition retail cannot perform.
pub const EDGES: [Edge; 19] = [
    Edge {
        from: 0,
        trigger: "gmUIFlow ctor (boot)",
        to: mode::DATAPATCH,
    },
    Edge {
        from: mode::DATAPATCH,
        trigger: "UseTime: both levels 1.0",
        to: mode::INTRO,
    },
    Edge {
        from: mode::DATAPATCH,
        trigger: "element 0x1000041C (cancel)",
        to: mode::EPILOGUE,
    },
    Edge {
        from: mode::INTRO,
        trigger: "NextFrame: splash list ran out",
        to: mode::CHARACTERMANAGEMENT,
    },
    Edge {
        from: mode::INTRO,
        trigger: "element message 0x10000001 (skip)",
        to: mode::CHARACTERMANAGEMENT,
    },
    Edge {
        from: mode::INTRO,
        trigger: "CharacterHandler: ESC",
        to: mode::CHARACTERMANAGEMENT,
    },
    Edge {
        from: mode::INTRO,
        trigger: "OnAction: start-edge 0x27 EscapeKey",
        to: mode::CHARACTERMANAGEMENT,
    },
    Edge {
        from: mode::INTRO,
        trigger: "ctor: splash array absent or empty",
        to: mode::CHARACTERMANAGEMENT,
    },
    Edge {
        from: mode::CREDITS,
        trigger: "ScrollText: credits reached the end",
        to: mode::CHARACTERMANAGEMENT,
    },
    Edge {
        from: mode::CREDITS,
        trigger: "OnAction: any action",
        to: mode::CHARACTERMANAGEMENT,
    },
    Edge {
        from: mode::CHARACTERMANAGEMENT,
        trigger: "element 0x100003A0 Create Character",
        to: mode::CHARGEN,
    },
    Edge {
        from: mode::CHARACTERMANAGEMENT,
        trigger: "element 0x100003A3 CREDITS",
        to: mode::CREDITS,
    },
    Edge {
        from: mode::CHARACTERMANAGEMENT,
        trigger: "RecvNotice_CloseDialog: exit confirmed",
        to: mode::EPILOGUE,
    },
    Edge {
        from: mode::CHARACTERMANAGEMENT,
        trigger: "RecvNotice_BeginEnterWorld",
        to: mode::GAMEPLAY,
    },
    Edge {
        from: mode::CHARGEN,
        trigger: "RecvNotice_BeginEnterWorld",
        to: mode::GAMEPLAY,
    },
    Edge {
        from: mode::CHARGEN,
        trigger: "Update: new character not in the arriving set",
        to: mode::CHARACTERMANAGEMENT,
    },
    Edge {
        from: mode::CHARGEN,
        trigger: "RecvNotice_CloseDialog: Exit confirmed",
        to: mode::CHARACTERMANAGEMENT,
    },
    Edge {
        from: mode::GAMEPLAY,
        trigger: "Update: character set arrived in-world",
        to: mode::CHARACTERMANAGEMENT,
    },
    Edge {
        from: mode::GAMEPLAY,
        trigger: "EndSession / UseTime: the logout ladder",
        to: mode::EPILOGUE,
    },
];

/// The one edge out of `gmDisconnectedUI` (§3.4). Kept beside [`EDGES`] rather
/// than in it only so the 19-row census above stays literally §3.4's table plus
/// its boot row; it is an ordinary `UIFramework::QueueUIMode` site like the rest.
pub const DISCONNECTED_EXIT: Edge = Edge {
    from: mode::DISCONNECTED,
    trigger: "element 0x10000418 (the only button)",
    to: mode::EPILOGUE,
};

/// Is `from → to` a transition retail can perform?
///
/// The error paths (§3.4) are the two edges no screen queues: any mode may be
/// left for DISCONNECTED by `RecvNotice_ServerDied`, and
/// `RecvNotice_CharacterError` routes to CHARACTERMANAGEMENT or DISCONNECTED
/// from wherever the client happens to be.
pub fn is_legal_edge(from: u32, to: u32) -> bool {
    if from == mode::EPILOGUE {
        // §3.5: nothing transitions out of the epilogue — not even an error
        // notice, because entering the mode has already ended the session.
        return false;
    }
    if to == mode::DISCONNECTED || to == mode::CHARACTERMANAGEMENT {
        // Reachable from anywhere through QueueUIModeWithError (§3.4/§3.4.1).
        return true;
    }
    EDGES.iter().any(|e| e.from == from && e.to == to)
        || (DISCONNECTED_EXIT.from == from && DISCONNECTED_EXIT.to == to)
}

/// §3.4.1's routing of a `0xF659 CharacterError` code. Twelve codes fall
/// through to one shared tail that queues CHARACTERMANAGEMENT; nine take their
/// own arm to DISCONNECTED; two queue nothing.
pub fn character_error_mode(code: u32) -> Option<u32> {
    match code {
        // LOGOFF, DELETE, and the ten ENTER_GAME_* codes that share one tail.
        0x05 | 0x06 | 0x0B | 0x0C | 0x0D | 0x0F | 0x10 | 0x11 | 0x12 | 0x13 | 0x14 | 0x17 => {
            Some(mode::CHARACTERMANAGEMENT)
        }
        // LOGON, ACCOUNT_LOGON, SERVER_CRASH, ACCOUNT_IN_USE, ACCOUNT_INVALID,
        // ACCOUNT_DOESNT_EXIST, ENTER_GAME_PLAYER_ACCOUNT_MISSING,
        // LOGON_SERVER_FULL, SUBSCRIPTION_EXPIRED.
        0x01 | 0x03 | 0x04 | 0x08 | 0x09 | 0x0A | 0x0E | 0x15 | 0x18 => Some(mode::DISCONNECTED),
        // UNDEF (0x00) and LOGGED_ON (0x02) queue nothing.
        _ => None,
    }
}

/// The string-table key §3.4.1 resolves for a routed code: `ID_CHAR_ERROR_<name>`
/// in string table enum `0x10000002`, looked up at runtime by hash. There are
/// **20** literals for **21** routed codes, because `SERVER_CRASH` and
/// `ACCOUNT_IN_USE` share one arm and one message.
pub fn character_error_string_key(code: u32) -> Option<&'static str> {
    Some(match code {
        0x01 => "ID_CHAR_ERROR_LOGON",
        0x03 => "ID_CHAR_ERROR_ACCOUNT_LOGON",
        // The shared arm: SERVER_CRASH (0x04) and ACCOUNT_IN_USE (0x08).
        0x04 | 0x08 => "ID_CHAR_ERROR_SERVER_CRASH",
        0x05 => "ID_CHAR_ERROR_LOGOFF",
        0x06 => "ID_CHAR_ERROR_DELETE",
        0x09 => "ID_CHAR_ERROR_ACCOUNT_INVALID",
        0x0A => "ID_CHAR_ERROR_ACCOUNT_DOESNT_EXIST",
        0x0B => "ID_CHAR_ERROR_ENTER_GAME_GENERIC",
        0x0C => "ID_CHAR_ERROR_ENTER_GAME_STRESS_ACCOUNT",
        0x0D => "ID_CHAR_ERROR_ENTER_GAME_CHARACTER_IN_WORLD",
        0x0E => "ID_CHAR_ERROR_ENTER_GAME_PLAYER_ACCOUNT_MISSING",
        0x0F => "ID_CHAR_ERROR_ENTER_GAME_CHARACTER_NOT_OWNED",
        0x10 => "ID_CHAR_ERROR_ENTER_GAME_CHARACTER_IN_WORLD_SERVER",
        0x11 => "ID_CHAR_ERROR_ENTER_GAME_OLD_CHARACTER",
        0x12 => "ID_CHAR_ERROR_ENTER_GAME_CORRUPT_CHARACTER",
        0x13 => "ID_CHAR_ERROR_ENTER_GAME_START_SERVER_DOWN",
        0x14 => "ID_CHAR_ERROR_ENTER_GAME_COULDNT_PLACE_CHARACTER",
        0x15 => "ID_CHAR_ERROR_LOGON_SERVER_FULL",
        0x17 => "ID_CHAR_ERROR_ENTER_GAME_CHARACTER_LOCKED",
        0x18 => "ID_CHAR_ERROR_SUBSCRIPTION_EXPIRED",
        _ => return None,
    })
}

/// What a caller must do this frame: destroy `from`'s screen, then create
/// `to`'s, then hand it `error` before showing it (§3.2 steps 6 and 7).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Swap {
    /// The mode that was up, or 0 at boot.
    pub from: u32,
    pub to: u32,
    /// `_nextText`, moved out. `SetErrorMsg` is delivered **before** the first
    /// `Show(true)`, and only `gmCharacterManagementUI` and `gmDisconnectedUI`
    /// override that virtual, so only those two can ever display it.
    pub error: Option<String>,
}

/// `UIPersistantData` (§4) — the one object that survives a swap.
///
/// **One field, two jobs**: [`Self::selected_avatar`] is written by the selection
/// screen when a row is picked (`SelectCharacter`, which writes both it and the
/// screen's own `m_iidSelectedCharacter`), and it is what the *next*
/// character-management screen starts from. A client that keeps two separate
/// fields will diverge the moment a screen swap happens between the two.
///
/// §4.1 (A·R169) closes the census of its readers and writers — five sites, all
/// in memory: the constructor and `ResetPreviouslySelectedCharacterSlot` write
/// a literal 0, `SelectCharacter` writes the picked gid, the screen's
/// constructor reads it into `m_iidSelectedCharacter`, and
/// `CloseDeleteCharacterDialog` reads it for `CPlayerSystem::DeleteCharacter`.
/// **`EnterGame` does NOT read it** — world entry passes the SCREEN's field to
/// `LogOnCharacter`; the persistant gid is the delete path's. **Nothing loads
/// it from disk**: no preference (`prefs.md` §3's 43 keys hold no character
/// key), no registry. The fresh-process seed is zero, and that is why a cold
/// launch selects by the server's order (§5.3.1), not by a memory.
#[derive(Debug, Clone, Default)]
pub struct UiPersistantData {
    /// `_charSet` at +0x04 — the last received list, in WIRE order (§5.3.1:
    /// `UnPack` only appends; it is never sorted — the screen sorts its rows).
    char_set: Option<CharacterSet>,
    /// `_receivedSet` at +0x48 — false until the first `0xF658` arrives.
    received_set: bool,
    /// `m_iidSelectedAvatar` at +0x4C. `None` is the constructor's literal 0.
    pub selected_avatar: Option<ObjectId>,
}

impl UiPersistantData {
    /// `UIPersistantData::UIPersistantData` (§4.1): `_receivedSet` = 0,
    /// `m_iidSelectedAvatar` = 0. It makes exactly two calls and neither reads
    /// a file, a preference or the registry; this constructor takes no input
    /// for the same reason, and no other writer of `selected_avatar` exists
    /// outside the selection screen's `SelectCharacter` and reset arms.
    pub fn new() -> UiPersistantData {
        UiPersistantData::default()
    }

    /// `UIPersistantData::RecvNotice_CharacterSet` — assign the set and set
    /// `_receivedSet`. Retail then calls the flow's `Update`, which tail-jumps
    /// the current screen's `Update()`: the arrival of a character list drives
    /// an *immediate, out-of-band* update on whatever screen is up, and that is
    /// how both screens learn the list changed. The caller does that half,
    /// because the screens are its objects; this returns `true` to say the
    /// update is owed.
    pub fn recv_notice_character_set(&mut self, set: CharacterSet) -> bool {
        self.char_set = Some(set);
        self.received_set = true;
        true
    }

    /// `_receivedSet`.
    pub fn received_set(&self) -> bool {
        self.received_set
    }

    pub fn char_set(&self) -> Option<&CharacterSet> {
        self.char_set.as_ref()
    }
}

/// `UIFlow` (§3.1). Five fields matter; three of them are here (`_curUI` is the
/// caller's screen object, since it is the caller that constructs and destroys
/// it, which is exactly what §3.2 step 2 makes it).
#[derive(Debug, Default)]
pub struct UiFlow {
    /// `_curMode` at +0x8C.
    cur_mode: u32,
    /// `_nextMode` at +0x90 — **0 means nothing queued**.
    next_mode: u32,
    /// `_nextText` at +0x9C — a `StringInfo` carried into the next screen.
    next_text: Option<String>,
    persistant: UiPersistantData,
    /// Every swap this process has committed, newest last — the log a live gate
    /// reads. Not retail state.
    history: Vec<Swap>,
}

impl UiFlow {
    /// `gmUIFlow::gmUIFlow` — register the eight frameworks, then queue the boot
    /// mode. **The client boots into `gmDataPatchUI`**, not into the intro
    /// (§3.3).
    pub fn new() -> UiFlow {
        let mut f = UiFlow::default();
        f.queue_ui_mode(mode::DATAPATCH);
        f
    }

    /// `UIFlow::QueueUIMode(id)` — exactly three things: zero `_nextMode`, reset
    /// `_nextText`, then store `id`. It touches `_curMode` not at all and
    /// performs **no** swap; a screen that queues a mode keeps running for the
    /// rest of the frame. A second call in the same frame silently overwrites
    /// the first — last writer wins, and the first mode is never entered.
    ///
    /// Returns `false` and queues nothing when §3.4's closed graph does not name
    /// the edge. [DERIVED] That is not retail behaviour (retail has no such check — it has
    /// no such *call site*); it is this client refusing to invent one, and a
    /// refusal here is a bug in the caller, not in the machine.
    pub fn queue_ui_mode(&mut self, id: u32) -> bool {
        if !is_legal_edge(self.cur_mode, id) {
            return false;
        }
        self.next_mode = 0;
        self.next_text = None;
        self.next_mode = id;
        true
    }

    /// `UIFlow::QueueUIModeWithError(mode, StringInfo)` — the only entry that
    /// sets `_nextText`. It has zero direct callers in retail and is invoked
    /// through the flow's Interface vtable by exactly two bodies, both on
    /// `gmUIFlow`: [`Self::recv_notice_server_died`] and
    /// [`Self::recv_notice_character_error`].
    pub fn queue_ui_mode_with_error(&mut self, id: u32, text: impl Into<String>) -> bool {
        if !self.queue_ui_mode(id) {
            return false;
        }
        self.next_text = Some(text.into());
        true
    }

    /// `gmUIFlow::RecvNotice_ServerDied` — queue DISCONNECTED with
    /// `ID_NetErr_ConnectionLost`, but **first compare both `_curMode` and
    /// `_nextMode` against DISCONNECTED** and do nothing if either already is.
    /// Its retail callers are `ClientNet::ProcessOptionalHeader`,
    /// `ClientNet::RemoveConnection` and two arms of `CPlayerSystem::UseTime`
    /// (a request timeout and a link-status timeout), so the guard is
    /// load-bearing.
    pub fn recv_notice_server_died(&mut self, message: impl Into<String>) -> bool {
        if self.cur_mode == mode::DISCONNECTED || self.next_mode == mode::DISCONNECTED {
            return false;
        }
        self.queue_ui_mode_with_error(mode::DISCONNECTED, message)
    }

    /// `gmUIFlow::RecvNotice_CharacterError(charError)` — §3.4.1's jump table.
    /// `message` is the caller's resolution of
    /// [`character_error_string_key`]; two codes queue nothing at all.
    pub fn recv_notice_character_error(&mut self, code: u32, message: Option<String>) -> bool {
        let Some(to) = character_error_mode(code) else {
            return false;
        };
        match message {
            Some(m) => self.queue_ui_mode_with_error(to, m),
            None => self.queue_ui_mode(to),
        }
    }

    /// `UIFlow::ListenToGlobalMessage` — the per-frame tick, global message 3,
    /// which runs `UseNewMode` only when `_nextMode != 0`. Call this **once per
    /// frame** and act on the answer.
    ///
    /// `UseNewMode` looks `_nextMode` up in the create-fn table and, if there is
    /// no row, **returns having changed nothing** — the queued word is left
    /// standing, which is what the body does. Otherwise the fields move in
    /// §3.2's order and the caller performs steps 1, 2, 5, 6 and 7 on its own
    /// screen object.
    pub fn commit_on_tick(&mut self) -> Option<Swap> {
        if self.next_mode == 0 {
            return None;
        }
        if !REGISTERED.contains(&self.next_mode) {
            return None;
        }
        let swap = Swap {
            from: self.cur_mode,
            to: self.next_mode,
            error: self.next_text.take(),
        };
        self.cur_mode = self.next_mode;
        self.next_mode = 0;
        self.history.push(swap.clone());
        Some(swap)
    }

    pub fn cur_mode(&self) -> u32 {
        self.cur_mode
    }

    pub fn next_mode(&self) -> u32 {
        self.next_mode
    }

    /// §3.5: `QueueUIMode(EPILOGUE)` is the exit, and nothing transitions out of
    /// it — merely *entering* the mode ends the session, because the log-off is
    /// in `gmEpilogueUI`'s constructor.
    pub fn is_terminal(mode_id: u32) -> bool {
        mode_id == mode::EPILOGUE
    }

    pub fn persistant(&self) -> &UiPersistantData {
        &self.persistant
    }

    pub fn persistant_mut(&mut self) -> &mut UiPersistantData {
        &mut self.persistant
    }

    /// Every committed swap, oldest first.
    pub fn history(&self) -> &[Swap] {
        &self.history
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// §3.3: eight modes, and the constructor queues DATAPATCH.
    #[test]
    fn boots_into_the_data_patch_screen() {
        let mut f = UiFlow::new();
        assert_eq!(f.cur_mode(), 0, "nothing is up before the first tick");
        assert_eq!(f.next_mode(), mode::DATAPATCH);
        let swap = f
            .commit_on_tick()
            .expect("the boot swap commits on the tick");
        assert_eq!(swap.from, 0);
        assert_eq!(swap.to, mode::DATAPATCH);
        assert_eq!(f.cur_mode(), mode::DATAPATCH);
        assert_eq!(f.next_mode(), 0);
        assert!(
            f.commit_on_tick().is_none(),
            "one swap per queue, not per frame"
        );
    }

    /// §3.3's eight ids are distinct, and §3.4's graph names only registered
    /// modes. The count is the spec's own: eight frameworks, 18 QueueUIMode
    /// sites plus the boot.
    #[test]
    fn the_graph_is_closed_over_the_eight_registered_modes() {
        assert_eq!(REGISTERED.len(), 8);
        let mut seen = REGISTERED.to_vec();
        seen.sort_unstable();
        seen.dedup();
        assert_eq!(seen.len(), 8, "the eight mode ids are distinct");
        assert_eq!(EDGES.len(), 19, "§3.4's table: 18 sites + the boot");
        for e in EDGES.iter().chain(std::iter::once(&DISCONNECTED_EXIT)) {
            assert!(
                e.from == 0 || REGISTERED.contains(&e.from),
                "{} is not a registered mode",
                mode_name(e.from)
            );
            assert!(
                REGISTERED.contains(&e.to),
                "{} is not registered",
                mode_name(e.to)
            );
        }
    }

    /// §3.4: DISCONNECTED appears nowhere in the QueueUIMode census — it is
    /// reachable only through the error entry.
    #[test]
    fn disconnected_is_queued_by_no_screen() {
        assert!(!EDGES.iter().any(|e| e.to == mode::DISCONNECTED));
        let mut f = UiFlow::new();
        f.commit_on_tick();
        assert!(f.recv_notice_server_died("ID_NetErr_ConnectionLost"));
        assert_eq!(f.next_mode(), mode::DISCONNECTED);
        let swap = f.commit_on_tick().expect("swap");
        assert_eq!(swap.error.as_deref(), Some("ID_NetErr_ConnectionLost"));
    }

    /// The `RecvNotice_ServerDied` guard: it compares BOTH `_curMode` and
    /// `_nextMode`, and does nothing if either already is DISCONNECTED.
    #[test]
    fn server_died_is_guarded_on_both_mode_words() {
        let mut f = UiFlow::new();
        f.commit_on_tick();
        assert!(f.recv_notice_server_died("first"));
        assert!(!f.recv_notice_server_died("second"), "guarded on _nextMode");
        f.commit_on_tick();
        assert!(!f.recv_notice_server_died("third"), "guarded on _curMode");
    }

    /// §3.1: a second queue in the same frame silently overwrites the first,
    /// and the first mode is never entered. It also resets `_nextText`.
    #[test]
    fn last_writer_wins_within_one_frame() {
        let mut f = UiFlow::new();
        f.commit_on_tick();
        f.queue_ui_mode(mode::INTRO);
        f.queue_ui_mode(mode::EPILOGUE);
        let swap = f.commit_on_tick().expect("swap");
        assert_eq!(swap.to, mode::EPILOGUE, "INTRO was never entered");
        assert_eq!(f.history().len(), 2);
    }

    #[test]
    fn a_second_queue_clears_the_error_text() {
        let mut f = UiFlow::new();
        f.commit_on_tick();
        f.queue_ui_mode(mode::INTRO);
        f.commit_on_tick();
        f.queue_ui_mode_with_error(mode::CHARACTERMANAGEMENT, "boom");
        f.queue_ui_mode(mode::CHARACTERMANAGEMENT);
        assert_eq!(f.commit_on_tick().expect("swap").error, None);
    }

    /// §3.4: a swap the graph does not name does not exist.
    #[test]
    fn an_unnamed_edge_is_refused() {
        let mut f = UiFlow::new();
        f.commit_on_tick(); // DATAPATCH is up
        assert!(
            !f.queue_ui_mode(mode::CHARGEN),
            "DATAPATCH → CHARGEN is not an edge"
        );
        assert_eq!(f.next_mode(), 0);
        assert!(f.queue_ui_mode(mode::INTRO), "DATAPATCH → INTRO is");
    }

    /// §3.5: the epilogue is not a screen you leave.
    #[test]
    fn nothing_transitions_out_of_the_epilogue() {
        assert!(UiFlow::is_terminal(mode::EPILOGUE));
        assert!(!EDGES.iter().any(|e| e.from == mode::EPILOGUE));
        assert!(!is_legal_edge(mode::EPILOGUE, mode::GAMEPLAY));
    }

    /// §3.4.1's census: 12 codes to CHARACTERMANAGEMENT, 9 to DISCONNECTED,
    /// 2 that queue nothing — and 20 distinct literals for the 21 routed codes.
    #[test]
    fn the_character_error_table_routes_twelve_nine_and_two() {
        let to_mgmt = (0u32..=0x18)
            .filter(|c| character_error_mode(*c) == Some(mode::CHARACTERMANAGEMENT))
            .count();
        let to_disc = (0u32..=0x18)
            .filter(|c| character_error_mode(*c) == Some(mode::DISCONNECTED))
            .count();
        assert_eq!((to_mgmt, to_disc), (12, 9));
        assert_eq!(character_error_mode(0x00), None, "UNDEF queues nothing");
        assert_eq!(character_error_mode(0x02), None, "LOGGED_ON queues nothing");
        let mut keys: Vec<&str> = (0u32..=0x18)
            .filter(|c| character_error_mode(*c).is_some())
            .map(|c| character_error_string_key(c).expect("a routed code has a literal"))
            .collect();
        assert_eq!(keys.len(), 21, "21 routed codes");
        keys.sort_unstable();
        keys.dedup();
        assert_eq!(
            keys.len(),
            20,
            "SERVER_CRASH and ACCOUNT_IN_USE share one message"
        );
    }

    /// §4: one field, two jobs — the selected gid survives a swap, and it is
    /// what the next character-management screen starts from (§4.1: world
    /// entry passes the SCREEN's copy; the delete path reads this one).
    /// §4.1's seed: a fresh flow's persistant gid is 0 — the constructor takes
    /// no input, so there is nothing for a "last character" to be loaded from.
    #[test]
    fn the_persistant_data_survives_a_swap() {
        let mut f = UiFlow::new();
        f.commit_on_tick();
        assert!(!f.persistant().received_set());
        assert_eq!(
            f.persistant().selected_avatar,
            None,
            "§4.1: the fresh-process seed is a literal zero"
        );
        assert_eq!(UiPersistantData::new().selected_avatar, None);
        let set = CharacterSet {
            status: 0,
            characters: Vec::new(),
            deleted: Vec::new(),
            num_allowed: 5,
            account: ac_proto::wire::PString(b"tester".to_vec()),
            use_turbine_chat: 0,
            has_throne_of_destiny: 1,
        };
        assert!(f.persistant_mut().recv_notice_character_set(set));
        f.persistant_mut().selected_avatar = Some(ObjectId(0x5000_0001));
        f.queue_ui_mode(mode::INTRO);
        f.commit_on_tick();
        f.queue_ui_mode(mode::CHARACTERMANAGEMENT);
        f.commit_on_tick();
        assert!(f.persistant().received_set());
        assert_eq!(f.persistant().selected_avatar, Some(ObjectId(0x5000_0001)));
    }
}

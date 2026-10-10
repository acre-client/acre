//! Character selection — `gmCharacterManagementUI`, `specs/ui/frontend.md` §5.
//!
//! This module is the screen's *logic*: the element map (§5.1/§5.2), the row
//! build, its fallback candidate and its sort (§5.3 steps 4–7), the selection
//! ladder (§5.3 step 8), `UpdateButtons` (§5.3), and §5.5's client law about
//! the character count. It holds no widgets — `acre` owns the `UiManager`
//! tree and calls these to decide what the tree should say — so the part that
//! decides which character you enter the world as is testable without a DAT, a
//! window or a shard.
//!
//! The list is built entirely in code from `UIPersistantData::_charSet`; the DAT
//! contributes only the row template (§5.3). **The set stays in WIRE order**
//! (§5.3.1, A·R169): `CharacterSet::UnPack` only appends, a "slot" IS a wire
//! index, and the alphabetical sort reorders only what is *drawn* — the row a
//! fresh launch selects is chosen BEFORE that sort, in the order the server sent.

use ac_proto::inbound::{CharacterIdentity, CharacterSet};
use ac_types::ObjectId;

/// §5.1's element map. Layout enum `0x10000005` = `charactermanagement` = DID
/// **`0x21000004`**; the layout has **two** top-level elements — the panel root
/// and the list's row template, which is a *sibling* of the root rather than a
/// child.
pub mod element {
    /// The root panel (`CreateAndAddRootElement(0x10000005, 0x1000039A)`).
    pub const ROOT: u32 = 0x1000_039A;
    /// Text — the world name (§5.4).
    pub const WORLD_NAME: u32 = 0x1000_039B;
    /// The container hosting the list.
    pub const LIST_HOST: u32 = 0x1000_039C;
    /// The ListBox — `m_charListField`. Selection arrives as message 4.
    pub const CHARACTER_LIST: u32 = 0x1000_039D;
    /// Button `RESTORE` — `m_pRestoreCharacterButton`.
    pub const RESTORE: u32 = 0x1000_039E;
    /// Button `DELETE` — `m_pDeleteCharacterButton`.
    pub const DELETE: u32 = 0x1000_039F;
    /// Button `Create Character` — `m_pCreateCharacterButton`.
    pub const CREATE: u32 = 0x1000_03A0;
    /// Button `ENTER` — `m_pEnterGameButton`.
    pub const ENTER: u32 = 0x1000_03A2;
    /// Button `CREDITS`.
    pub const CREDITS: u32 = 0x1000_03A3;
    /// Button `EXIT`.
    pub const EXIT: u32 = 0x1000_03A4;
    /// The ListBox's entry template — the layout's own **second root**.
    pub const ROW_TEMPLATE: u32 = 0x1000_03A5;
}

/// The layout DID `charactermanagement` resolves to (`panels.md` §3).
pub const LAYOUT: u32 = 0x2100_0004;

/// The ListBox's own authored properties (§5.1): `_max_rows` = **20**, which is
/// also the hard floor step 3's row height computes against.
pub const MAX_ROWS: i32 = 20;

/// The element attribute a row carries its character's gid in (§5.3 step 4) —
/// an instance-id property, read back by the selection arm of
/// `ListenToElementMessage`.
pub const ROW_GID_ATTRIBUTE: u32 = 0x1000_0009;

/// The attribute set on the newly selected row and cleared on the previous one
/// (§5.2, the list's message-4 arm). §5.1.1 names it:
/// **`UICore_Button_highlighted`**, `widgets.md` §4.4's property 0x0E.
///
/// It is a PROPERTY, not a state id, and the difference is the whole of the row
/// highlight: `UpdateState_` computes `highlighted ? 6 : 1`, so setting the bit
/// is what puts the row in state 6 and clearing it is what puts it back in
/// state 1. A client that calls `SetState(0x0E)` -- which this one did until
/// A2.1c -- enters a state no strip authors and draws no highlight at all.
pub const ROW_HIGHLIGHT_ATTRIBUTE: u32 = 0x0E;

/// The two states §5.1.1's three highlight strips author for a SELECTED row:
/// 6 (selected) and 7 (selected + rollover). Together the 6/7 set is the
/// 160x18 gold-outlined plate the retail capture shows.
pub const STATE_SELECTED: u32 = 6;
pub const STATE_SELECTED_ROLLOVER: u32 = 7;

/// `UpdateState_` (`widgets.md` §4.4) for a list row: `highlighted ? 6 : 1`,
/// +1 for rollover.
///
/// The un-highlight works because the strips have **no state 1** and their base
/// state authors an `Image` with DID 0 (`ClearImage`, `widgets.md` §3.5), so
/// `SetState(1)` falls through §3.4's unknown-id rule to state 0 and wipes the
/// plate. That DID-0 base is load-bearing: drop it and deselecting leaves the
/// last highlight on screen.
pub fn row_state(highlighted: bool, rollover: bool) -> u32 {
    let base = if highlighted {
        STATE_SELECTED
    } else {
        STATE_ENABLED
    };
    base + u32::from(rollover)
}

/// `UIElement::SetState` values `UpdateButtons` drives (§5.3): **1 = enabled**,
/// **0x0D = disabled**. `0x0D` is `ac_ui::tree::STATE_GHOSTED`, named here as
/// the spec names it so the two readings can be compared.
pub const STATE_ENABLED: u32 = 1;
pub const STATE_DISABLED: u32 = 0x0D;

/// §5.3 step 4's colour for a row that is pending delete: property `0x19` set to
/// (1, 0, 0, 1) inside `0x1B` — **red**.
pub const GREYED_ROW_COLOUR: [f32; 4] = [1.0, 0.0, 0.0, 1.0];

/// §5.5: `CPlayerSystem::Handle_Login__CharacterSet` constructs its
/// `CharacterSet` with `numAllowedCharacters_` **defaulted to 5**.
pub const DEFAULT_NUM_ALLOWED: u32 = 5;

/// §5.5's one fix-up: **if `numAllowedCharacters_` unpacked as −1, it becomes
/// 20 (0x14)**. Every other value stands, including a zero.
pub fn num_allowed_fixup(unpacked: u32) -> u32 {
    if unpacked == u32::MAX {
        20
    } else {
        unpacked
    }
}

/// §5.5: the same handler sets `m_accountHasThroneofDestiny` **unconditionally
/// true** — it does *not* read the set's own `has_throne_of_destiny` word. A
/// client that reads the payload here will be right by accident against a
/// server that sets it and wrong against one that does not.
pub const ACCOUNT_HAS_THRONE_OF_DESTINY: bool = true;

/// One built row of the list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Row {
    pub gid: ObjectId,
    pub name: String,
    /// `GetGreyedOutFor(slot)` non-zero — the character is pending delete.
    pub greyed: bool,
    /// The character's index in the **live** set as the server sent it — the
    /// WIRE position, which §5.3.1 says a "slot" IS: `CharacterSet::GetGID(i)`
    /// is a plain `m_data[i].gid` load, `GetSlot(gid)` the matching linear
    /// scan, and `UnPack` only ever appends. It is the row's identity through
    /// this module's two ordering passes (the sort moves the row on screen; the
    /// slot does not change), the coordinate step 8's first rung compares
    /// against, and what `SelectCharacter` pushes into `CharGenState::SetSlot`.
    pub slot: usize,
}

/// `wcscmp` — §5.3 step 6's comparator. It compares **UTF-16 code units**, not
/// UTF-8 bytes, which differs from Rust's `str` ordering above the BMP (a
/// surrogate pair sorts below U+E000 in UTF-16 and above it in UTF-8). Character
/// names never reach there, but the client's rule is the one implemented.
pub fn wcscmp(a: &str, b: &str) -> std::cmp::Ordering {
    a.encode_utf16().cmp(b.encode_utf16())
}

/// `RebuildCharacterList` step 4 (§5.3): one row per entry of the **live**
/// set — the pending-delete list `delSet_` is *not* iterated — in the order the
/// set arrived in. Row *i* carries wire entry *i*'s gid (§5.3.1 "what a client
/// must build" 2); nothing here reorders.
pub fn wire_rows(set: &CharacterSet) -> Vec<Row> {
    set.characters
        .iter()
        .enumerate()
        .map(|(slot, c): (usize, &CharacterIdentity)| Row {
            gid: c.gid,
            name: c.name.text().to_string(),
            greyed: c.seconds_greyed_out != 0,
            slot,
        })
        .collect()
}

/// `RebuildCharacterList` step 5 (§5.3, A·R169) — the fallback candidate,
/// picked **before any reordering**, over the rows in the order [`wire_rows`]
/// built them: seed with row 0, then walk from index 0 and stop at the first
/// row whose gid is non-zero and whose `GetGreyedOutFor(slot)` is 0; a row with
/// no gid is skipped without ending the walk, and if every row is greyed the
/// seed (row 0 — wire entry 0) stands. An empty list has no candidate.
///
/// Retail keeps the *element pointer*; this client keeps the row's identity,
/// its wire `slot`, which the sort cannot change — so steps 6 and 7 move the
/// row on screen without changing which row was chosen (§5.3.1: *"sorting never
/// changes which gid is selected"*).
pub fn fallback_candidate(wire: &[Row]) -> Option<usize> {
    let seed = wire.first()?.slot;
    Some(
        wire.iter()
            .find(|r| r.gid.0 != 0 && !r.greyed)
            .map_or(seed, |r| r.slot),
    )
}

/// `RebuildCharacterList` steps 6 and 7 (§5.3): sort the DRAWN rows
/// alphabetically by their Text with `wcscmp`, then move every greyed row to
/// the end. It reorders what is drawn; it does not reorder `_charSet`, and it
/// runs *after* step 5's candidate is held.
///
/// This is the one place the client *does* reorder a server list; contrast
/// `world/inventory.md`'s container ordering law (A·R16), where it never does.
pub fn sort_rows(rows: &mut [Row]) {
    // Step 6: a bubble pass comparing the rows' Text — alphabetical by name,
    // not server order. A stable sort reproduces a bubble pass exactly.
    rows.sort_by(|a, b| wcscmp(&a.name, &b.name));
    // Step 7: a second pass moves every greyed row to the end, keeping the
    // alphabetical order within each group.
    rows.sort_by_key(|r| r.greyed);
}

/// The drawn list: steps 4, 6 and 7 together. What is on screen, in screen
/// order — NOT the coordinate step 5 or step 8's first rung use; those are
/// `Row::slot`.
pub fn build_rows(set: &CharacterSet) -> Vec<Row> {
    let mut rows = wire_rows(set);
    sort_rows(&mut rows);
    rows
}

/// **Which set is the tree showing?** — the fingerprint a screen records when it
/// builds its rows. (It was compared against every frame's set while `Update` ran
/// per frame; `Update` runs once per arrival now and rebuilds each time — §3.2
/// CORRECTED, A·R515, item POP8.)
///
/// It is everything [`build_rows`] reads and nothing else: the gid, the name and
/// the greyed flag, in the SET's own order (the rows are re-ordered by §5.3
/// steps 5 and 6 and would never match). A fingerprint of gids alone cannot see
/// a **restore** — which changes no gid and no count, only one identity's
/// `secondsGreyedOut` (`net/messages-inbound.md` §3.21.1) — and a client that
/// cannot see it leaves the restored row red at the end of the list until the
/// next login. It cannot see a rename either, for the same reason.
pub fn char_set_fingerprint(set: &CharacterSet) -> Vec<(ObjectId, String, bool)> {
    set.characters
        .iter()
        .map(|c| (c.gid, c.name.text().to_string(), c.seconds_greyed_out != 0))
        .collect()
}

/// §5.3 step 3's row height: `max(listHeight / max(numAllowedCharacters, count),
/// listHeight / 20)` — the **LARGER** of the two terms, so 20 is a *ceiling* on
/// rows-per-page (a row is never shorter than a twentieth of the list), not a
/// floor. Returns `None` when the list has no height to divide, which is the
/// caller's cue to leave the template's own size alone.
///
/// It was a `min` until A·R78 (`878a9c3`) re-read the select byte-for-byte:
/// both branches are a signed `CMP`/`JL`/`LEA` pair keeping the larger value.
/// The wrong sense was not a rounding nit — on a live account (11 allowed, 8
/// characters, a 320 px list) it gave 16 px where retail draws **29**, and the
/// pitch of the list was visibly half retail's from the moment the screen first
/// drew at `7e61c67`.
pub fn row_height(list_height: i32, num_allowed: u32, count: usize) -> Option<i32> {
    if list_height <= 0 {
        return None;
    }
    let share = num_allowed.max(count as u32).max(1) as i32;
    Some((list_height / share).max(list_height / MAX_ROWS))
}

/// §5.3 step 8 — the three-rung ladder, taken in this order, first hit wins,
/// over the DRAWN rows (`rows` is in screen order; the answer is a screen
/// index for `SetSelectedItem`):
///
/// 1. the row whose **build-loop index** equalled the char-gen state's slot —
///    `Row::slot`, a wire index (§5.3.1: rung 1's comparison of the build-loop
///    index against the char-gen slot is the same coordinate), never an index
///    into the sorted list;
/// 2. else the row whose gid matched the remembered selection
///    (`m_iidSelectedCharacter`, latched at step 1);
/// 3. else step 5's candidate, [`fallback_candidate`]'s wire slot — which on a
///    fresh launch is the rung that fires (§5.3.1: the char-gen slot is −1 and
///    the remembered gid 0), so the first non-greyed entry of the server's set
///    is selected wherever the alphabetical sort drew it.
///
/// `slot` is `CharGenState`'s, and step 1 has just reset it to −1
/// (`ResetPreviouslySelectedCharacterSlot`), so on every rebuild that does not
/// come back from creation it is `None`.
pub fn choose_selection(
    rows: &[Row],
    slot: Option<usize>,
    remembered: Option<ObjectId>,
    fallback: Option<usize>,
) -> Option<usize> {
    if let Some(s) = slot {
        if let Some(i) = rows.iter().position(|r| r.slot == s) {
            return Some(i);
        }
    }
    if let Some(gid) = remembered {
        if let Some(i) = rows.iter().position(|r| r.gid == gid) {
            return Some(i);
        }
    }
    let f = fallback?;
    rows.iter().position(|r| r.slot == f)
}

/// What `UpdateButtons` (§5.3) says about the five buttons it drives.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ButtonStates {
    /// **ENTER**: enabled iff a row is selected and it is not greyed.
    pub enter_enabled: bool,
    /// **DELETE**: the same condition.
    pub delete_enabled: bool,
    /// **RESTORE vs DELETE**: exactly one is *visible*. Restore is shown iff a
    /// row is selected and it **is** greyed; otherwise Delete is.
    pub restore_visible: bool,
    pub delete_visible: bool,
    /// **Create Character**: disabled iff `set_.count >= numAllowedCharacters`.
    pub create_enabled: bool,
}

impl ButtonStates {
    pub fn compute(rows: &[Row], selected: Option<usize>, num_allowed: u32) -> ButtonStates {
        let row = selected.and_then(|i| rows.get(i));
        let live = row.is_some_and(|r| !r.greyed);
        let greyed = row.is_some_and(|r| r.greyed);
        ButtonStates {
            enter_enabled: live,
            delete_enabled: live,
            restore_visible: greyed,
            delete_visible: !greyed,
            create_enabled: (rows.len() as u32) < num_allowed,
        }
    }

    /// The `SetState` word for an enabled/disabled Button (§5.3).
    pub fn state(enabled: bool) -> u32 {
        if enabled {
            STATE_ENABLED
        } else {
            STATE_DISABLED
        }
    }
}

/// The screen's live state: the rows, which one is picked, and the gid that
/// picking one writes into `UIPersistantData::m_iidSelectedAvatar`.
#[derive(Debug, Default, Clone)]
pub struct CharacterList {
    /// The drawn rows, in screen order (§5.3 steps 6 and 7 applied).
    pub rows: Vec<Row>,
    /// `m_iSelectedCharacterIndex` — a screen index into `rows`.
    pub selected: Option<usize>,
    pub num_allowed: u32,
    /// Step 5's candidate, held as the row's identity (its wire slot) across
    /// the sort — retail's element pointer. Kept so a reader can see which row
    /// rung 3 would name; `rebuild` is its one writer.
    pub fallback_slot: Option<usize>,
}

impl CharacterList {
    /// `RebuildCharacterList` (§5.3) in full, in the spec's order: remember
    /// the selection and reset it (1), rebuild the rows in wire order (4),
    /// hold the fallback candidate BEFORE any reordering (5), sort what is
    /// drawn (6, 7), then select by step 8's ladder. Answers the gid the new
    /// selection names, so the caller can do what `SetSelectedItem(row,
    /// bNotify = true)` does through `SelectCharacter` — write
    /// `m_iidSelectedAvatar` — which §4 insists is one field, not two.
    ///
    /// **`remembered` is `UIPersistantData::m_iidSelectedAvatar`, and it is the
    /// caller's to supply — never this struct's own `selected`.** §5.3 step 1
    /// says "remember the currently selected gid"; §4 says the gid of record is
    /// the persistant field, and that *"a client that keeps two separate fields
    /// will diverge the moment a screen swap happens between the two."* This is
    /// that moment: §3.2 step 2 **destroys** the outgoing screen, so the list
    /// coming back from the world is a *fresh* `CharacterList` whose own
    /// `selected` is `None`. Reading it here is reading the field that did not
    /// survive, and step 8's second rung then never fires — which is exactly
    /// what put the player back on row 0 after playing `Rare` (A2.1e).
    ///
    /// On a fresh process `remembered` is `None` (§4.1's literal-zero seed, never
    /// loaded from disk) and the char-gen slot is −1, so the ladder falls to
    /// rung 3 — the first non-greyed entry **in the server's order** (§5.3.1).
    /// Until CS1 this rung walked the SORTED rows and picked the alphabetically
    /// first live name, which is why a fresh launch never landed on the
    /// character the shard had sent first.
    pub fn rebuild(
        &mut self,
        set: &CharacterSet,
        remembered: Option<ObjectId>,
    ) -> Option<ObjectId> {
        // Step 1: remember the currently selected gid, then reset the selection.
        self.selected = None;
        self.num_allowed = num_allowed_fixup(set.num_allowed);
        // Step 4: the rows, in wire order.
        let mut rows = wire_rows(set);
        // Step 5: the candidate, before any reordering, held by identity.
        self.fallback_slot = fallback_candidate(&rows);
        // Steps 6 and 7: what is drawn is sorted; the candidate is not moved.
        sort_rows(&mut rows);
        self.rows = rows;
        // Step 8. The char-gen slot is None here: step 1 has just cleared it and
        // only the creation screen writes it.
        self.selected = choose_selection(&self.rows, None, remembered, self.fallback_slot);
        self.selected_gid()
    }

    pub fn selected_gid(&self) -> Option<ObjectId> {
        self.selected.and_then(|i| self.rows.get(i)).map(|r| r.gid)
    }

    pub fn selected_name(&self) -> Option<&str> {
        self.selected
            .and_then(|i| self.rows.get(i))
            .map(|r| r.name.as_str())
    }

    /// `SelectCharacter(gid)` — find the row by its `0x10000009` attribute and
    /// record it. Returns the row index, or `None` for a gid that is not in the
    /// list.
    pub fn select_gid(&mut self, gid: ObjectId) -> Option<usize> {
        let i = self.rows.iter().position(|r| r.gid == gid)?;
        self.selected = Some(i);
        Some(i)
    }

    pub fn select_row(&mut self, index: usize) -> Option<ObjectId> {
        let gid = self.rows.get(index)?.gid;
        self.selected = Some(index);
        Some(gid)
    }

    pub fn buttons(&self) -> ButtonStates {
        ButtonStates::compute(&self.rows, self.selected, self.num_allowed)
    }

    /// The `EnterGame()` gate: the two element arms that call it — ENTER
    /// (message 1) and a row's double-click (message **0x1A**) — reach it only
    /// with a live selection, because `UpdateButtons` has ghosted ENTER without
    /// one and a greyed row cannot be entered.
    pub fn may_enter(&self) -> bool {
        self.buttons().enter_enabled
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ac_proto::wire::PString;

    fn set(names: &[(&str, u32)], num_allowed: u32) -> CharacterSet {
        CharacterSet {
            status: 0,
            characters: names
                .iter()
                .enumerate()
                .map(|(i, (n, grey))| CharacterIdentity {
                    gid: ObjectId(0x5000_0001 + i as u32),
                    name: PString(n.as_bytes().to_vec()),
                    seconds_greyed_out: *grey,
                })
                .collect(),
            deleted: Vec::new(),
            num_allowed,
            account: PString(b"tester".to_vec()),
            use_turbine_chat: 0,
            has_throne_of_destiny: 0,
        }
    }

    /// §5.3 step 6: alphabetical by name, NOT server order.
    #[test]
    fn the_list_is_alphabetical_not_server_order() {
        let s = set(&[("Rowan", 0), ("Armor", 0), ("+Ashen Keeper", 0)], 5);
        let rows = build_rows(&s);
        let names: Vec<&str> = rows.iter().map(|r| r.name.as_str()).collect();
        assert_eq!(names, ["+Ashen Keeper", "Armor", "Rowan"]);
    }

    /// §5.3 step 7: a second pass moves every greyed row to the end, and the
    /// alphabetical order survives inside each group.
    #[test]
    fn greyed_rows_go_to_the_end() {
        let s = set(&[("Zed", 0), ("Ann", 60), ("Bob", 0), ("Abe", 30)], 5);
        let rows = build_rows(&s);
        let names: Vec<&str> = rows.iter().map(|r| r.name.as_str()).collect();
        assert_eq!(names, ["Bob", "Zed", "Abe", "Ann"]);
        assert_eq!(rows.iter().filter(|r| r.greyed).count(), 2);
    }

    /// §5.3 step 4: the pending-delete list `delSet_` is not iterated.
    #[test]
    fn the_pending_delete_list_is_not_a_source_of_rows() {
        let mut s = set(&[("Live", 0)], 5);
        s.deleted = set(&[("Gone", 0)], 5).characters;
        assert_eq!(build_rows(&s).len(), 1);
    }

    /// §5.3 step 3, worked, in the sense A·R78 corrected: the two terms are
    /// combined with a **max**, so 20 is a CEILING on rows per page.
    #[test]
    fn the_row_height_takes_the_larger_term_so_twenty_is_a_ceiling() {
        // A 400-px list, five allowed, two characters: 400/5 = 80 beats
        // 400/20 = 20, so a row is 80 px — the old `min` said 20.
        assert_eq!(row_height(400, 5, 2), Some(80));
        // More characters than the ceiling: the twentieth wins and the list
        // scrolls rather than shrinking rows past 1/20 of its height.
        assert_eq!(row_height(400, 40, 40), Some(20));
        // a live account's numbers, which is where the wrong sense showed:
        // 11 allowed, 8 characters, a 320 px list -> max(29, 16) = 29.
        assert_eq!(row_height(320, 11, 8), Some(29));
        assert_eq!(row_height(0, 5, 2), None);
    }

    /// §5.5: −1 becomes 20; everything else stands.
    #[test]
    fn the_character_count_fixup_is_minus_one_to_twenty() {
        assert_eq!(num_allowed_fixup(u32::MAX), 20);
        assert_eq!(num_allowed_fixup(5), 5);
        assert_eq!(num_allowed_fixup(0), 0);
        assert_eq!(DEFAULT_NUM_ALLOWED, 5);
    }

    /// §5.3 step 8's ladder, all three rungs, with step 5's candidate.
    #[test]
    fn the_selection_ladder_prefers_slot_then_gid_then_the_candidate() {
        let s = set(&[("Ann", 30), ("Bob", 0), ("Cid", 0)], 5);
        let wire = wire_rows(&s);
        // Step 5: Ann (wire 0) is greyed, so the candidate is Bob, wire 1.
        let fallback = fallback_candidate(&wire);
        assert_eq!(fallback, Some(1));
        let rows = build_rows(&s);
        // The rows draw as Bob, Cid, Ann.
        assert_eq!(choose_selection(&rows, None, None, fallback), Some(0));
        let cid = rows[1].gid;
        assert_eq!(choose_selection(&rows, None, Some(cid), fallback), Some(1));
        // Rung 1 compares the WIRE index, never a screen index: slot 2 is Cid,
        // drawn on screen row 1 — not screen row 2, which is Ann.
        assert_eq!(
            choose_selection(&rows, Some(2), Some(cid), fallback),
            Some(1)
        );
        assert_eq!(rows[1].name, "Cid");
        // A slot past the set falls through the ladder.
        assert_eq!(choose_selection(&rows, Some(9), None, fallback), Some(0));
        // A remembered gid that has left the account falls through to the
        // candidate rather than selecting nothing.
        assert_eq!(
            choose_selection(&rows, None, Some(ObjectId(0xDEAD)), fallback),
            Some(0)
        );
        // No candidate (an empty set) selects nothing.
        assert_eq!(choose_selection(&[], None, None, None), None);
    }

    /// §5.3 step 5's walk: a row with no gid is skipped without ending the
    /// walk; if every row is greyed the seed — row 0, wire entry 0 — stands;
    /// an empty list has no candidate.
    #[test]
    fn the_candidate_skips_a_zero_gid_and_keeps_row_zero_when_all_are_greyed() {
        let mut s = set(&[("Nil", 0), ("Ann", 30), ("Bob", 0)], 5);
        s.characters[0].gid = ObjectId(0);
        assert_eq!(fallback_candidate(&wire_rows(&s)), Some(2), "Bob, wire 2");
        let all_grey = set(&[("Zed", 30), ("Ann", 30)], 5);
        assert_eq!(fallback_candidate(&wire_rows(&all_grey)), Some(0), "wire 0");
        let mut list = CharacterList::default();
        // §5.3.1: "If every entry is greyed, it is wire entry 0" — Zed, which
        // the sort draws second.
        assert_eq!(
            list.rebuild(&all_grey, None),
            Some(all_grey.characters[0].gid)
        );
        assert_eq!(list.selected_name(), Some("Zed"));
        assert_eq!(list.selected, Some(1), "drawn after Ann");
        assert!(!list.may_enter(), "selected, and still not enterable");
        assert_eq!(fallback_candidate(&[]), None);
    }

    /// §5.3.1's worked example (§9 `[LCM1]`), through the production list
    /// build: a server sends `Rowan, Ackbar, Zeph, Bael(greyed), Corin`, none
    /// selected before.
    #[test]
    fn the_worked_example_selects_rowan_the_third_row_on_a_fresh_launch() {
        let s = set(
            &[
                ("Rowan", 0),
                ("Ackbar", 0),
                ("Zeph", 0),
                ("Bael", 60),
                ("Corin", 0),
            ],
            11,
        );
        let rowan = s.characters[0].gid;
        let ackbar = s.characters[1].gid;
        let zeph = s.characters[2].gid;
        let corin = s.characters[4].gid;
        let mut list = CharacterList::default();
        // Fresh: rung 3. Step 6 draws Ackbar, Bael, Corin, Rowan, Zeph; step 7
        // pushes Bael to the end; step 8 selects Rowan — the THIRD row.
        assert_eq!(list.rebuild(&s, None), Some(rowan));
        let names: Vec<&str> = list.rows.iter().map(|r| r.name.as_str()).collect();
        assert_eq!(names, ["Ackbar", "Corin", "Rowan", "Zeph", "Bael"]);
        assert_eq!(list.selected, Some(2));
        assert_eq!(
            list.fallback_slot,
            Some(0),
            "wire index 0, held by identity"
        );
        // After the player picks Zeph and swaps screens, rung 2 fires.
        assert_eq!(list.rebuild(&s, Some(zeph)), Some(zeph));
        assert_eq!(list.selected_name(), Some("Zeph"));
        // From a char-gen slot: Corin is wire 4, drawn on screen row 1.
        assert_eq!(
            choose_selection(&list.rows, Some(4), Some(zeph), list.fallback_slot),
            Some(1)
        );
        assert_eq!(list.rows[1].gid, corin);
        // Had Rowan been greyed, the answer would be Ackbar (wire index 1).
        let mut greyed = s.clone();
        greyed.characters[0].seconds_greyed_out = 3600;
        assert_eq!(list.rebuild(&greyed, None), Some(ackbar));
        assert_eq!(list.selected_name(), Some("Ackbar"));
    }

    /// §5.3.1's invariant: sorting never changes which gid is selected. The
    /// fresh-launch choice computed over the rows in WIRE order equals the one
    /// the production build makes over the SORTED rows, on every set here —
    /// including the ones where the alphabetically first live name is not the
    /// wire-first live entry, which is where the pre-CS1 rung 3 went wrong.
    #[test]
    fn sorting_never_changes_which_gid_is_selected() {
        let sets = [
            set(&[("Rowan", 0), ("Ackbar", 0), ("Zeph", 0)], 5),
            set(&[("Zeph", 30), ("Rowan", 0), ("Ackbar", 0)], 5),
            set(&[("Validus", 0), ("Valdeus", 0)], 5),
            set(&[("b", 0), ("a", 30), ("c", 0), ("A", 0)], 5),
            set(&[("Only", 30)], 5),
            set(&[], 5),
        ];
        for s in &sets {
            let wire = wire_rows(s);
            let unsorted =
                choose_selection(&wire, None, None, fallback_candidate(&wire)).map(|i| wire[i].gid);
            let mut list = CharacterList::default();
            let sorted = list.rebuild(s, None);
            assert_eq!(unsorted, sorted, "{:?}", wire);
            // And the rule as §5.3.1 states it, in words: the first wire entry
            // whose cooldown is 0, else wire entry 0.
            let stated = s
                .characters
                .iter()
                .find(|c| c.seconds_greyed_out == 0)
                .or(s.characters.first())
                .map(|c| c.gid);
            assert_eq!(sorted, stated, "{:?}", wire);
        }
    }

    /// §5.3's `UpdateButtons`: Restore and Delete are never both visible, and
    /// Create closes at the account's limit.
    #[test]
    fn update_buttons_shows_exactly_one_of_restore_and_delete() {
        let rows = build_rows(&set(&[("Ann", 30), ("Bob", 0)], 2));
        // Bob (live) selected.
        let b = ButtonStates::compute(&rows, Some(0), 2);
        assert!(b.enter_enabled && b.delete_enabled);
        assert!(b.delete_visible && !b.restore_visible);
        assert!(!b.create_enabled, "2 characters, 2 allowed");
        // Ann (greyed) selected.
        let a = ButtonStates::compute(&rows, Some(1), 5);
        assert!(!a.enter_enabled && !a.delete_enabled);
        assert!(a.restore_visible && !a.delete_visible);
        assert!(a.create_enabled);
        // Nothing selected.
        let n = ButtonStates::compute(&rows, None, 5);
        assert!(!n.enter_enabled && !n.delete_enabled);
        assert!(!n.restore_visible && n.delete_visible);
        assert_eq!(ButtonStates::state(true), STATE_ENABLED);
        assert_eq!(ButtonStates::state(false), STATE_DISABLED);
        assert_eq!(STATE_DISABLED, ac_ui::tree::STATE_GHOSTED);
    }

    /// A rebuild keeps the character you had picked, even though the row index
    /// moves — §5.3 step 8's second rung is what makes a fresh `0xF658` after a
    /// logout land you back on the same name.
    #[test]
    fn a_rebuild_keeps_the_selected_character_across_a_reorder() {
        let mut list = CharacterList::default();
        list.rebuild(&set(&[("Ann", 0), ("Bob", 0)], 5), None);
        list.select_gid(ObjectId(0x5000_0002)).expect("Bob");
        assert_eq!(list.selected_name(), Some("Bob"));
        // The server re-sends with a new character ahead of Bob alphabetically.
        let mut next = set(&[("Ann", 0), ("Bob", 0)], 5);
        next.characters.push(CharacterIdentity {
            gid: ObjectId(0x5000_0009),
            name: PString(b"Aaron".to_vec()),
            seconds_greyed_out: 0,
        });
        let gid = list.rebuild(&next, list.selected_gid());
        assert_eq!(gid, Some(ObjectId(0x5000_0002)));
        assert_eq!(list.selected_name(), Some("Bob"));
        assert_eq!(
            list.selected,
            Some(2),
            "the row moved; the character did not"
        );
    }

    /// A2.1e, and the one the reorder test above could not see: coming back
    /// from the world the screen is a **fresh** object (§3.2 step 2 destroys the
    /// outgoing one), so the only thing that can remember which character
    /// played is `UIPersistantData::m_iidSelectedAvatar` (§4). A list that
    /// re-reads its own `selected` here has nothing to read and falls through
    /// step 8 to the candidate — the player, back from `Rare`, on `Armor`.
    ///
    /// The two `assert`s are the two rungs, in the order that discriminates: the
    /// remembered character is NOT the one the "first live row" rung would pick.
    #[test]
    fn a_fresh_list_re_selects_the_character_that_just_played() {
        let s = set(&[("Armor", 0), ("Rowan", 0), ("Rare", 0)], 5);
        // `Rare` sorts last of the three, so row 0 is `Armor` — the answer a
        // client with no memory gives, and the one reported.
        let played = s.characters[2].gid;
        let mut fresh = CharacterList::default();
        assert_eq!(
            fresh.rebuild(&s, None),
            Some(s.characters[0].gid),
            "with nothing remembered, step 8's third rung: the wire-first live row"
        );
        assert_eq!(fresh.selected_name(), Some("Armor"));

        let mut returned = CharacterList::default();
        assert_eq!(
            returned.rebuild(&s, Some(played)),
            Some(played),
            "the gid that survived the swap re-selects its row"
        );
        assert_eq!(returned.selected_name(), Some("Rare"));
        assert!(returned.may_enter(), "and ENTER is live on it");
    }

    /// §5.1.1: the row highlight IS the Button vocabulary. `highlighted ? 6
    /// : 1`, +1 for rollover -- and 0x0E is the PROPERTY that decides it, never
    /// a state id to enter.
    #[test]
    fn the_row_highlight_is_the_button_state_vocabulary() {
        assert_eq!(row_state(true, false), 6);
        assert_eq!(row_state(true, true), 7);
        assert_eq!(row_state(false, false), 1, "the un-highlight is state 1");
        assert_eq!(row_state(false, true), 2);
        assert_eq!(ROW_HIGHLIGHT_ATTRIBUTE, 0x0E);
        assert_ne!(
            row_state(true, false),
            ROW_HIGHLIGHT_ATTRIBUTE,
            "the property id is not a state id"
        );
    }

    /// §5.2: a greyed row can be clicked but cannot be entered — and on an
    /// all-greyed account step 5's seed selects wire entry 0 anyway (§5.3.1),
    /// which `UpdateButtons` then shows RESTORE for.
    #[test]
    fn a_greyed_row_cannot_enter_the_world() {
        let mut list = CharacterList::default();
        list.rebuild(&set(&[("Ann", 30)], 5), None);
        assert_eq!(list.selected, Some(0), "step 5's seed: row 0, greyed");
        assert!(!list.may_enter());
        assert!(list.buttons().restore_visible);
        list.select_row(0).expect("the row exists and is clickable");
        assert!(!list.may_enter());
    }
}

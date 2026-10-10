//! What a pick ANSWER is spent on — `UIElement_SmartBoxWrapper::RecvNotice_SmartBoxObjectFound`
//! steps 3 and 4 (`ui/panels.md` §6.24.4) and §6.24.5's law over them: **the select runs
//! first, and the examine is in addition to it.**
//!
//! Reported 2026-09-16 against retail: ours appraised a player or NPC on a right click
//! without selecting it; retail selects and targets with both left and right click, and
//! the right click adds the appraisal. A·R187 read it out of both images: in the handler the
//! `SetSelectedObject(id, 0)` call sits at body +0xDE and `ExamineObject(id)` at +0x13A, and
//! exactly three tests skip the select — `reason < sr_Select`, `== sr_Drop`,
//! `== sr_TargetedUse` — none of which `sr_Examine` is. **Every execution that reaches the
//! examine call has already run the select call.**
//!
//! Three things live here rather than in `App`, because five surfaces share them and a
//! per-surface copy is how the order drifts apart again:
//!
//! 1. [`answer`] — §6.24.4 steps 3 + 4 for one pick answer, whatever armed it;
//! 2. [`Pointer`] + [`apply`] — the select/examine PAIR in retail's order, which the item
//!    list, the paperdoll and the examine-target pick run as well as the 3D view (§6.24.5's
//!    surface table). `apply` is the only body that orders the two calls;
//! 3. [`selection_changes`] — §6.21.4 step 1's `force = 0` early-out, the reason a repeat
//!    right-click on the object already selected broadcasts no `SelectionChanged` while its
//!    examine still runs.
//!
//! **Over nothing (the ground) is not a clear.** §6.24.5: a miss answers `id 0` and the
//! handler's NON-ZERO test at +0x88 jumps past *both* calls, so a click on empty ground
//! neither selects, deselects, examines, nor enters examine target mode. That test is in the
//! one handler and is therefore reason-independent: it is as true of the LEFT click as of the
//! right, which is why [`answer`] applies it to `sr_Select` too.

use crate::partlight::sr;

/// §6.24.4 step 4's dispatch for the reasons that are not the examine — the arms this
/// module does not order, handed back to the caller to run as it always has.
///
/// `sr_Examine` is deliberately absent: its dispatch is the second half of [`Pointer`],
/// because it is the one arm whose ORDER against the selection is the subject of §6.24.5.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Dispatch {
    /// `sr_None`, `sr_MouseOver`, `sr_Select` — step 3 and nothing beyond it.
    Nothing,
    /// `sr_Use` 4 — `ItemHolder::UseObject(selectedID, 0, 0)`.
    Use(u32),
    /// `sr_Drop` 5 — `ItemHolder::AttemptPlaceIn3D(dragged, id, 1)`.
    Drop(u32),
    /// `sr_Drag` 6 — the drag-begin rung and its five guards.
    Drag(u32),
    /// `sr_TargetedUse` 7 — `HandleTargetedUseLeftClick(id, latched mode)`.
    TargetedUse(u32),
}

/// The select/examine pair one POINTER surface runs, in body order. Retail has no name for
/// this; the shape is §6.24.5's surface table, whose every row is one of these four.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pointer {
    /// Neither call — the ground (`id 0`), a reason below `sr_Select`, `sr_Drop`,
    /// `sr_TargetedUse`, a doll press on a black pixel.
    Nothing,
    /// `SetSelectedObject(id, 0)` alone: the left click, the paperdoll's message 7.
    Select(u32),
    /// `SetSelectedObject(id, 0)` **then** `ExamineObject(id)` — the right click, the item
    /// list's message 8, the paperdoll's message 8, the examine-target pick.
    SelectThenExamine(u32),
    /// `ExamineObject(id)` with no selection write — `gmSpellcastingUI`'s component cell,
    /// *"the only right-click surface in the client that appraises without selecting"*.
    ExamineOnly(u32),
}

/// One pick answer's consumption: the pair, and the dispatch the caller still owns.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Answer {
    pub pointer: Pointer,
    pub dispatch: Dispatch,
}

impl Answer {
    /// §6.24.4 step 4's `sr_Use` rung, resolved: **the object `ItemHolder::UseObject`
    /// is called on is the SELECTION step 3 just wrote**, not the raw picked id —
    /// *"Note it uses the selection step 3 just wrote, not the raw id."* On every
    /// accepted pick those are the same number, because step 3 wrote the pick's own id;
    /// this body exists so that the one case where they differ cannot be written by
    /// accident.
    ///
    /// **`None` on a miss: nothing is used.** Step 3 and step 4's `sr_Use` rung both sit
    /// inside step 2's NON-ZERO branch (§6.24.4 step 3's PRECISION, A·R490), so an id 0
    /// selects nothing and uses nothing — the stale selection is never read. (Item EX4's
    /// STOP, closed by A·R490; item CURSOR2.)
    pub fn use_object(&self) -> Option<u32> {
        match (self.dispatch, self.pointer) {
            (Dispatch::Use(_), Pointer::Select(id) | Pointer::SelectThenExamine(id)) => Some(id),
            _ => None,
        }
    }
}

/// `RecvNotice_SmartBoxObjectFound` steps 3 + 4 for one answer (`panels.md` §6.24.4), with
/// §6.24.5's NON-ZERO jump over the select/examine pair.
///
/// `id` is the ACCEPTED id — step 1's filter is the pick's own (a drawn object the client
/// holds no weenie for answers `0`, as a miss does), and step 2's blink is
/// `App::smartbox_found`, which runs on EVERY answer and is not ordered against these.
///
/// **`id 0`** (§6.24.4 step 3's PRECISION, A·R490): the selection, the examine and the
/// `sr_Use` rung sit inside step 2's NON-ZERO branch, so the zero rule is applied to
/// [`Pointer`] and [`Answer::use_object`]; the `sr_Drop` / `sr_Drag` / `sr_TargetedUse` rungs
/// run on any id, so a zero id still reaches the caller's dispatch (§6.24.3.1).
pub fn answer(reason: u32, id: u32) -> Answer {
    // Step 3's three skips, then §6.24.5's NON-ZERO test. `sr_Examine` is none of the
    // three, which is the whole of A·R187.
    let selects = reason >= sr::SELECT && reason != sr::DROP && reason != sr::TARGETED_USE;
    let pointer = match (id, selects, reason) {
        (0, _, _) => Pointer::Nothing,
        (id, true, sr::EXAMINE) => Pointer::SelectThenExamine(id),
        (id, true, _) => Pointer::Select(id),
        // `sr_Drop` and `sr_TargetedUse` write no selection, and neither examines.
        (_, false, _) => Pointer::Nothing,
    };
    let dispatch = match reason {
        sr::USE => Dispatch::Use(id),
        sr::DROP => Dispatch::Drop(id),
        sr::DRAG => Dispatch::Drag(id),
        sr::TARGETED_USE => Dispatch::TargetedUse(id),
        _ => Dispatch::Nothing,
    };
    Answer { pointer, dispatch }
}

/// **§6.24.1's `MouseDown` rows for the 3D view** — which reason a raw mouse action arms
/// on `UIElement_SmartBoxWrapper`, and the whole of what a press there can arm:
///
/// | action | guard | reason |
/// |---|---|---|
/// | **7** `SelectLeft` | `< 2` | `sr_TargetedUse` when `ClientUISystem::targetMode` is live (it latches the mode alongside), else `sr_Select` |
/// | **10** `SelectDblLeft` | `< 4` | **`sr_Use`** |
///
/// Everything else answers `None`: *"`MouseDown` action **8** is the mouse-look toggle,
/// not a pick"* (the examine is armed on the RELEASE, §6.24.1's `MouseUp` row, which
/// `App::right_click_world` runs), 11/12 reach no arm, and `sr_Drop`/`sr_Drag` are armed
/// by the drag-and-drop path rather than by a raw button.
///
/// The action is the **raw** one. That is the whole of `framework.md` §3.13.3 applied
/// here: `MouseDown` broadcasts the `0x1C` unfolded, so `SelectDblLeft` (10) survives to
/// this table, and a client that folded first — or waited for the `0x1A` that no gameplay
/// element receives — could not tell the two rows apart.
///
/// **The guards are the arm's** (item PICK1): `< 2` and `< 4` refuse an arm whose reason a
/// *pending* pick already outranks — a geometric pick is answered one world draw later
/// (§6.24.3) and step 6 resets the reason only then. `App::arm_world_pick` holds the
/// pending reason and applies the guard; this table is the reason each row arms.
pub fn world_press_reason(action: u32, target_mode_live: bool) -> Option<u32> {
    match action {
        ac_ui::input::SELECT_LEFT if target_mode_live => Some(sr::TARGETED_USE),
        ac_ui::input::SELECT_LEFT => Some(sr::SELECT),
        ac_ui::input::SELECT_DBL_LEFT => Some(sr::USE),
        _ => None,
    }
}

/// What §6.24.4 step 4's `sr_Use` rung decided — [`use_rung`]'s answer, and the whole of
/// what a double-click in the 3D view can do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UseRung {
    /// The answer's reason is not `sr_Use`: this rung is not the one that fires.
    NotUse,
    /// `id 0`: the rung sits inside step 2's NON-ZERO branch, so nothing is used (A·R490);
    /// see [`Answer::use_object`].
    Missed,
    /// *"unless the object's `_wielderID` is the player, in which case the double-click
    /// is dropped"*. The object has **already been selected** by step 3 when this
    /// answers — the drop is step 4's, not step 3's.
    WieldedByPlayer(u32),
    /// `ItemHolder::UseObject(selectedID, 0, 0)` — `world/inventory.md` §3.15's ladder,
    /// on the id step 3 just wrote.
    Use(u32),
}

/// **§6.24.4 step 4's `sr_Use` rung, as one decision** — the body the 3D view's
/// double-click runs after [`apply`] has done step 3.
///
/// `wielded_by_player` answers `_wielderID == SmartBox::player_id` for one object
/// (`App::wielded_by_player`; the gate's recorder answers the same question off a table).
/// It is asked **only** about the id step 3 selected, which is why it takes an id rather
/// than a set.
pub fn use_rung(answer: Answer, wielded_by_player: impl Fn(u32) -> bool) -> UseRung {
    if !matches!(answer.dispatch, Dispatch::Use(_)) {
        return UseRung::NotUse;
    }
    match answer.use_object() {
        None => UseRung::Missed,
        Some(id) if wielded_by_player(id) => UseRung::WieldedByPlayer(id),
        Some(id) => UseRung::Use(id),
    }
}

/// `UIElement_ItemList::ListenToElementMessage`'s two selection rungs (§6.24.5's table):
/// message **8** selects and then examines, message **7** selects.
///
/// `action` is the FOLDED action (`ac_ui::input::fold_action`), which is what the element
/// message number means here: 7 `SelectLeft`, 8 `SelectRight`.
pub fn item_list_message(action: u32, object: u32) -> Pointer {
    match (action, object) {
        (_, 0) => Pointer::Nothing,
        (ac_ui::input::SELECT_RIGHT, id) => Pointer::SelectThenExamine(id),
        (ac_ui::input::SELECT_LEFT, id) => Pointer::Select(id),
        _ => Pointer::Nothing,
    }
}

/// **`gmRadarUI::ListenToElementMessage`'s `0x19` arm** (`panels.md` §6.9.7) — the radar's
/// row of §6.24.5's surface table, and the **only pointer surface in the client that
/// selects and never examines**.
///
/// It takes the LATCH, not a cursor and not an action, because that is the whole of what
/// the handler reads:
///
/// * **the latch** is `m_iidObjectUnderMouse`, written during the blip layer's own draw
///   (`ac_ui::draw::radar_object_under_mouse`) and merely *spent* here — *"the click
///   consumes the latch of the last `DrawObjects` pass, not a hit test run at click
///   time"*;
/// * **no action.** *"The button is never read: left, right and middle click all select,
///   identically"* — the `0x19` arm does not touch `dwParam1` anywhere. So a **right**
///   click on a blip selects **without** appraising, which is the radar's exception to
///   §6.24.5, and a **double**-click is simply a second `0x19` → a second select. The
///   class has no `0x1C` arm and does not set §3.13.3's opt-in bit, so the unfolded
///   `SelectDblLeft` that reaches `ItemHolder::UseObject` everywhere else is never seen
///   here: **a radar double-click never uses anything**;
/// * **no examine, no pick pipeline.** `ExamineObject`'s address does not occur in the
///   handler in either image, and neither `SmartBox::FindObject` nor `set_found_object` is
///   reached — the radar already holds the id, so §6.24's `SearchReason` machinery is not
///   involved and no `sr_*` reason is ever set. That is why this body answers a
///   [`Pointer`] and takes no reason.
///
/// A **zero** latch — a click on empty radar — is `Pointer::Nothing`: `TEST EAX,EAX; JE`
/// jumps past the call, so it does **not** clear the selection. Same shape as the 3D
/// ground click (§6.24.5's "over nothing").
///
/// The select is `SetSelectedObject(id, 0)`, so §6.24.5's `force = 0` early-out applies:
/// clicking the blip already selected broadcasts no `SelectionChanged` and costs nothing.
pub fn radar_click(latch: u32) -> Pointer {
    match latch {
        0 => Pointer::Nothing,
        id => Pointer::Select(id),
    }
}

/// The pick that COMPLETES examine target mode — §6.24.5's table row
/// *"`CPlayerSystem::OnAction`'s pick arm, `targetMode == TARGET_MODE_EXAMINE`: selects
/// first, then examines (and clears the mode)"*. The mode is the caller's to clear; it is
/// cleared whatever this answers, because §6.23.3's closing sentence holds for every
/// completing surface.
pub fn examine_target_pick(object: u32) -> Pointer {
    match object {
        0 => Pointer::Nothing,
        id => Pointer::SelectThenExamine(id),
    }
}

/// `gmSpellcastingUI::ListenToElementMessage`'s component cell, element message **8** —
/// §6.24.5's single exception: it appraises **without** selecting.
///
/// No surface in this client calls it yet: our spell-component rows resolve to no object id
/// (the client's UNBUILT-stated ledger, row U45). It is here because the exception is a
/// statement about this
/// module's subject — a reader who finds the other four surfaces here and not this one will
/// conclude the rule is universal, which is exactly the mistake §6.25.8 rule 3 made.
pub fn spell_component_cell(object: u32) -> Pointer {
    match object {
        0 => Pointer::Nothing,
        id => Pointer::ExamineOnly(id),
    }
}

/// `gmPaperDollUI::ListenToElementMessage`'s `0x1C` rungs as a [`Pointer`]
/// (`panels::doll_pick::paperdoll_press` decides WHICH rung; this is only the shape).
/// `None` is the target-mode completion, which is not a select/examine pair at all.
pub fn doll_pointer(press: crate::panels::doll_pick::DollPress) -> Option<Pointer> {
    use crate::panels::doll_pick::DollPress;
    match press {
        DollPress::Nothing => Some(Pointer::Nothing),
        DollPress::Select(id) => Some(Pointer::Select(id)),
        DollPress::SelectAndExamine(id) => Some(Pointer::SelectThenExamine(id)),
        DollPress::CompleteTargetMode(_) => None,
    }
}

/// What a surface does with the answer — the two calls, and nothing else. `App` implements
/// it over its real `set_selected` / `examine_object`; the gate implements it over a
/// recorder, so both run [`apply`] itself rather than two copies of the order.
pub trait PointerSurface {
    /// `ACCWeenieObject::SetSelectedObject(id, force = 0)`.
    fn select(&mut self, id: u32);
    /// `ClientUISystem::ExamineObject(id)`.
    fn examine(&mut self, id: u32);
}

/// **The one body that orders the two calls** (§6.24.5 statement 2: select, then examine).
///
/// Every pointer surface in the client runs this — the 3D view, the item list, the
/// paperdoll, the examine-target pick — so "the right-click selects first" is structural
/// here rather than four coincidences.
pub fn apply<S: PointerSurface>(pointer: Pointer, s: &mut S) {
    match pointer {
        Pointer::Nothing => {}
        Pointer::Select(id) => s.select(id),
        Pointer::SelectThenExamine(id) => {
            s.select(id);
            s.examine(id);
        }
        Pointer::ExamineOnly(id) => s.examine(id),
    }
}

/// §6.21.4 step 1: `SetSelectedObject(id, force)` with `force == 0` and an **unchanged** id
/// takes an early-out that broadcasts no `SelectionChanged` — *"re-right-clicking the object
/// already selected costs nothing on the selection side. The examine still runs."*
///
/// `current` and `id` are both raw ids, `0` for none.
pub fn selection_changes(current: u32, id: u32) -> bool {
    current != id
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A recorder that is only a tape of the two calls, in the order [`apply`] made them.
    #[derive(Default)]
    struct Tape(Vec<String>);
    impl PointerSurface for Tape {
        fn select(&mut self, id: u32) {
            self.0.push(format!("select {id:#x}"));
        }
        fn examine(&mut self, id: u32) {
            self.0.push(format!("examine {id:#x}"));
        }
    }
    fn tape(p: Pointer) -> Vec<String> {
        let mut t = Tape::default();
        apply(p, &mut t);
        t.0
    }

    /// §6.24.4 step 3's set, read as a table: the reasons that select are `sr_Select`,
    /// **`sr_Examine`**, `sr_Use` and `sr_Drag` — `sr_Drop` and `sr_TargetedUse` are the
    /// two exclusions, and everything below `sr_Select` never reaches the call.
    #[test]
    fn step_3s_select_set_is_examine_select_use_and_drag() {
        const ID: u32 = 0x8000_0042;
        let selects = |r| {
            matches!(
                answer(r, ID).pointer,
                Pointer::Select(_) | Pointer::SelectThenExamine(_)
            )
        };
        assert!(!selects(sr::NONE));
        assert!(
            !selects(sr::MOUSE_OVER),
            "an sr_MouseOver answer selects nothing"
        );
        assert!(selects(sr::SELECT));
        assert!(selects(sr::EXAMINE), "A·R187: the right-click SELECTS");
        assert!(selects(sr::USE));
        assert!(!selects(sr::DROP), "sr_Drop is one of the three skips");
        assert!(selects(sr::DRAG));
        assert!(!selects(sr::TARGETED_USE), "sr_TargetedUse is the other");
    }

    /// §6.24.5 statement 2: the examine answer runs BOTH calls, select first. The order is
    /// the assertion — a client that examines and then selects passes every count.
    #[test]
    fn the_examine_answer_selects_first_and_then_examines() {
        const ID: u32 = 0x8000_0042;
        assert_eq!(
            answer(sr::EXAMINE, ID).pointer,
            Pointer::SelectThenExamine(ID)
        );
        assert_eq!(
            tape(Pointer::SelectThenExamine(ID)),
            ["select 0x80000042", "examine 0x80000042"]
        );
    }

    /// Statement 5: the left click adds no examine of its own — it selects and then fails
    /// every dispatch compare.
    #[test]
    fn the_left_click_selects_and_examines_nothing() {
        const ID: u32 = 0x8000_0042;
        let a = answer(sr::SELECT, ID);
        assert_eq!(a.pointer, Pointer::Select(ID));
        assert_eq!(a.dispatch, Dispatch::Nothing);
        assert_eq!(tape(a.pointer), ["select 0x80000042"]);
    }

    /// **Over nothing.** `id 0` jumps past both calls, for EVERY reason: a right click on
    /// the ground does not clear the selection, does not examine and does not enter examine
    /// target mode — and neither does a left click, because the test is in the one handler
    /// and reads no reason.
    #[test]
    fn a_miss_neither_selects_nor_deselects_nor_examines() {
        for r in [sr::SELECT, sr::EXAMINE, sr::USE, sr::DRAG, sr::MOUSE_OVER] {
            assert_eq!(answer(r, 0).pointer, Pointer::Nothing, "reason {r}");
            assert!(tape(answer(r, 0).pointer).is_empty(), "reason {r}");
        }
    }

    /// The dispatch arms this module hands back keep their id, zero included: §6.24.5 pins
    /// the NON-ZERO jump past the select and examine calls and says nothing about these.
    #[test]
    fn the_other_dispatches_are_unchanged_by_the_zero_rule() {
        assert_eq!(
            answer(sr::TARGETED_USE, 0).dispatch,
            Dispatch::TargetedUse(0)
        );
        assert_eq!(answer(sr::DROP, 0).dispatch, Dispatch::Drop(0));
        assert_eq!(answer(sr::USE, 7).dispatch, Dispatch::Use(7));
        assert_eq!(answer(sr::DRAG, 7).dispatch, Dispatch::Drag(7));
    }

    /// §6.24.5's surface table, the four rows this client has plus the exception.
    #[test]
    fn the_surface_table() {
        const ID: u32 = 0x8000_0042;
        use ac_ui::input::{SELECT_LEFT, SELECT_RIGHT};
        assert_eq!(
            item_list_message(SELECT_RIGHT, ID),
            Pointer::SelectThenExamine(ID)
        );
        assert_eq!(item_list_message(SELECT_LEFT, ID), Pointer::Select(ID));
        assert_eq!(examine_target_pick(ID), Pointer::SelectThenExamine(ID));
        assert_eq!(examine_target_pick(0), Pointer::Nothing);
        // The one surface that appraises without selecting.
        assert_eq!(spell_component_cell(ID), Pointer::ExamineOnly(ID));
        assert_eq!(tape(spell_component_cell(ID)), ["examine 0x80000042"]);
        // The paperdoll: message 8 both, message 7 select only.
        use crate::panels::doll_pick::DollPress;
        assert_eq!(
            doll_pointer(DollPress::SelectAndExamine(ID)),
            Some(Pointer::SelectThenExamine(ID))
        );
        assert_eq!(
            doll_pointer(DollPress::Select(ID)),
            Some(Pointer::Select(ID))
        );
        assert_eq!(doll_pointer(DollPress::CompleteTargetMode(ID)), None);
    }

    /// §6.24.1's two `MouseDown` rows for the 3D view, and the actions that arm nothing.
    #[test]
    fn the_world_press_arms_use_on_the_raw_double_click() {
        use ac_ui::input::{
            SELECT_DBL_LEFT, SELECT_DBL_RIGHT, SELECT_LEFT, SELECT_MID, SELECT_RIGHT,
        };
        assert_eq!(world_press_reason(SELECT_LEFT, false), Some(sr::SELECT));
        assert_eq!(
            world_press_reason(SELECT_LEFT, true),
            Some(sr::TARGETED_USE),
            "a live target mode latches alongside the arm"
        );
        assert_eq!(
            world_press_reason(SELECT_DBL_LEFT, false),
            Some(sr::USE),
            "the raw action 10 is the whole of the 3D double-click"
        );
        assert_eq!(world_press_reason(SELECT_DBL_LEFT, true), Some(sr::USE));
        // 8 on the PRESS is the mouse-look toggle; the examine is armed on the release.
        assert_eq!(world_press_reason(SELECT_RIGHT, false), None);
        assert_eq!(world_press_reason(SELECT_DBL_RIGHT, false), None);
        assert_eq!(world_press_reason(SELECT_MID, false), None);
    }

    /// §6.24.4 step 4's `sr_Use` rung: the id is the SELECTION's, the player's own wielded
    /// item is dropped **after** it has been selected, a miss uses nothing (A·R490), and
    /// every other reason leaves the rung alone.
    #[test]
    fn step_4s_use_rung() {
        const ID: u32 = 0x8000_0042;
        let a = answer(sr::USE, ID);
        assert_eq!(
            a.pointer,
            Pointer::Select(ID),
            "sr_Use selects, never examines"
        );
        assert_eq!(a.dispatch, Dispatch::Use(ID));
        assert_eq!(a.use_object(), Some(ID), "the id step 3 wrote");
        assert_eq!(use_rung(a, |_| false), UseRung::Use(ID));
        assert_eq!(
            use_rung(a, |i| i == ID),
            UseRung::WieldedByPlayer(ID),
            "your own wielded item: the use is dropped, the select already ran"
        );
        assert_eq!(tape(a.pointer), ["select 0x80000042"]);
        // A miss: step 3 never ran, so there is no selection for step 4 to read.
        let miss = answer(sr::USE, 0);
        assert_eq!(miss.use_object(), None);
        assert_eq!(use_rung(miss, |_| false), UseRung::Missed);
        // Every other reason.
        for r in [
            sr::NONE,
            sr::MOUSE_OVER,
            sr::SELECT,
            sr::EXAMINE,
            sr::DROP,
            sr::DRAG,
            sr::TARGETED_USE,
        ] {
            assert_eq!(
                use_rung(answer(r, ID), |_| true),
                UseRung::NotUse,
                "reason {r} must not reach the use"
            );
        }
    }

    /// §6.21.4 step 1's `force = 0` early-out — the reason a repeat right-click sends ONE
    /// `0x00C8` where a right-click that changes the selection sends two.
    #[test]
    fn re_selecting_the_same_id_changes_nothing() {
        assert!(!selection_changes(0x42, 0x42));
        assert!(selection_changes(0x42, 0x43));
        assert!(selection_changes(0, 0x43));
        assert!(selection_changes(0x42, 0), "a clear is a change");
    }
}

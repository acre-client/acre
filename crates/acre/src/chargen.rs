//! Character creation — `gmCharGenMainUI`, `specs/ui/frontend.md` §6.1–§6.12.
//!
//! This module is the screen's *logic*: the shell's element map and its page
//! machine (§6.1/§6.2), the shell↔heritage tab coupling (§6.16), and one view
//! model per page (§6.7–§6.12). It holds no widgets and no DAT handle —
//! `acre` owns the `UiManager` tree and calls these to decide what the
//! tree should say — so the part that decides which page is up, which button
//! is lit and what every line reads is testable without a window or a shard.
//!
//! **Every page is a view over one [`CharGenState`]** (§6.6). The state does
//! the arithmetic — the credit budgets, `ApplyTemplate`, `FitTemplateToCharacter`,
//! the skill prices — and nothing here re-derives any of it. The one exception
//! the spec itself names is the profession page's three derived vitals (§6.8:
//! "computed in the page, not read from the state"), and they are computed
//! through `CharGenState`'s own `health`/`stamina`/`mana` so there is still one
//! copy of the rule.
//!
//! ## What is deliberately absent
//!
//! The create wire is A2.2c: `GetCharGenResult`, the checksum, the `PENDING`
//! latch and the name re-entry (§6.13, §6.4, §6.5, §7) are not here, and
//! neither is `0xF7D9`. [`shell_press`] answers the Finish button with
//! [`Action::Finish`] and the caller logs it.
//!
//! The appearance page's live 3D view is absent by the roadmap's own decision
//! (§6.14 step 7: "it can be built last with a blank viewport without blocking
//! a create") — [`appearance`] carries the whole element map, the nine spinner
//! rows and §6.10.1's swatch arithmetic, and the Viewport draws nothing.

use ac_character::chargen::{CharGenState, CharGenTables};
use ac_dat::chargen::CharGenData;
use ac_object::enums::SkillAdvancementClass;

/// The layout DID `chargen_master` resolves to (§6.1): layout enum
/// `0x10000039` = DID **`0x21000038`**.
pub const LAYOUT: u32 = 0x2100_0038;

/// §6.1's element map — the shell only. Each page's ids are in its own module.
pub mod element {
    /// The root (`CreateAndAddRootElement(0x10000039, 0x100003CC)`).
    pub const ROOT: u32 = 0x1000_03CC;
    /// The backdrop panel.
    pub const BACKDROP: u32 = 0x1000_03CD;
    /// The progress bar — layout `0x21000039` `chargen_progress`, and the six
    /// tab Buttons' host.
    pub const PROGRESS: u32 = 0x1000_03CE;
    /// The main menu — layout `0x2100003A` `chargen_mainmenu`, and the six
    /// menu Buttons' host.
    pub const MAIN_MENU: u32 = 0x1000_03CF;
    /// The master page — the six page slots' host, and the element
    /// `SetProgressState` drives to one of `0x10000025`..`0x1000002A`.
    pub const MASTER_PAGE: u32 = 0x1000_03D0;

    /// The six tab Buttons the progress bar contributes, in page order.
    pub const TAB_HERITAGE: u32 = 0x1000_03EF;
    pub const TAB_PROFESSION: u32 = 0x1000_03F0;
    pub const TAB_SKILLS: u32 = 0x1000_03F1;
    pub const TAB_APPEARANCE: u32 = 0x1000_03F2;
    pub const TAB_TOWN: u32 = 0x1000_03F3;
    pub const TAB_SUMMARY: u32 = 0x1000_03F4;

    /// The six menu Buttons. `BACK`/`NEXT`/`FINISH` are art only; `HELP`
    /// carries click action `0x7B ToggleHelp`.
    pub const BACK: u32 = 0x1000_03C6;
    pub const NEXT: u32 = 0x1000_03C7;
    pub const FINISH: u32 = 0x1000_03C8;
    pub const HELP: u32 = 0x1000_03C9;
    pub const EXIT: u32 = 0x1000_03CA;
    pub const RANDOM: u32 = 0x1000_03CB;
}

/// §6.1: `Help`'s `UICore_Button_click_action` — `0x7B ToggleHelp`.
pub const HELP_CLICK_ACTION: u32 = 0x7B;

/// §6.3.1: `0x27 EscapeKey`, the other arm of the creator's one global-message
/// listener — an arm nothing feeds: no shipped layer live in the creator binds plain Escape
/// (§6.3.1 CORRECTED, A·R514; item POP7).
pub const ESCAPE_ACTION: u32 = 0x27;

/// §6.3.1's `ID_CharGen_ExitWarning` — the ASCII literal `DoExit` hashes at
/// its call site against table enum `0x10000002` (STRING_TABLE `0x23000002`).
pub const EXIT_WARNING_KEY: &str = "ID_CharGen_ExitWarning";
/// `MakeRandomizeWarningDialog`'s key (`ui/frontend.md` §6.18.1, table `0x23000002`).
pub const RANDOMIZE_WARNING_KEY: &str = "ID_CharGen_RandomizeWarning";

/// `gmCharGenMainUI::ListenToGlobalMessage` (§6.3.1) — the whole of the
/// creator's keyboard.
///
/// **The creator has no `OnAction` and registers no input map**: the PDB's
/// complete `?OnAction@` set does not contain `gmCharGenMainUI`, and unlike
/// `gmIntroUI` its constructor never names `ICIDM::s_cidm`. What it registers
/// instead is `RegisterForGlobalMessage(this, 1)`, the key-action broadcast
/// `UIElementManager::KeyPressEvent` raises for every action on the start
/// edge, and the listener is **0x2F bytes with exactly two compares**. There
/// is no per-page arm: the listener is the SHELL, so this answers identically
/// on all six pages.
///
/// The contrast that shows it is deliberate is one screen over:
/// `gmCharacterManagementUI::OnAction` consumes `0x27` as an *action*. The
/// creator never sees an action at all.
///
/// **And no key reaches this listener either** (§6.3.1 CORRECTED, A·R514; item POP7):
/// global message 1 is raised only for an action a LIVE layer bound and whose matched
/// callback did not consume it. The three plain-Escape bindings are map 7 (live only
/// while an editable Text holds the focus, and that Text consumes `0x27`), map 9 (the
/// intro, credits and selection screens, each destroyed before the creator is built) and
/// `UICommands` (a character session only — also the ONLY `0x7B` F1 binding). So in
/// retail Escape in the creator does nothing (an attribute value drops its focus), F1
/// nothing; only the Exit button raises the warning. The table below is the listener's
/// own, kept as the spec states it; the client feeds it nothing.
pub fn listen_to_global_message(action: u32) -> Option<Action> {
    match action {
        ESCAPE_ACTION => Some(Action::Exit),
        HELP_CLICK_ACTION => Some(Action::ToggleHelp),
        _ => None,
    }
}

/// `ECGProgress` (§6.2). **`ECG_HERTAGE` is the PDB's own spelling.**
pub mod progress {
    pub const INVALID: u32 = 0;
    pub const HERITAGE: u32 = 1;
    pub const PROFESSION: u32 = 2;
    pub const SKILLS: u32 = 3;
    pub const APPEARANCE: u32 = 4;
    pub const TOWN: u32 = 5;
    pub const SUMMARY: u32 = 6;
    /// The six real pages, in order.
    pub const ALL: [u32; 6] = [HERITAGE, PROFESSION, SKILLS, APPEARANCE, TOWN, SUMMARY];
}

/// One of §6.1's six page slots: the slot element, the layout and base element
/// it is built from, the game-widget class it is cast to, the tab that selects
/// it, and the master-page state that shows it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PageSlot {
    pub progress: u32,
    pub name: &'static str,
    pub slot: u32,
    pub base_layout: u32,
    pub base_element: u32,
    /// `panels.md` §4's 84-row registry id the slot is cast to.
    pub widget_class: u32,
    pub tab: u32,
    /// The `UIElement::SetState` value the master page takes for this page.
    pub master_state: u32,
}

/// §6.1's page table and §6.2's six master-page states, in page order.
///
/// **None of these six layouts has a `UILAYOUT` DID-mapper row** — like
/// `framework.md` §3.3's other base-only layouts they are reachable only by
/// base reference, so a client that enumerates screens from the mapper never
/// loads them. Building the shell root builds all six, because the slots name
/// them as bases.
pub const PAGES: [PageSlot; 6] = [
    PageSlot {
        progress: progress::HERITAGE,
        name: "heritage",
        slot: 0x1000_03D1,
        base_layout: 0x2100_0046,
        base_element: 0x1000_03BD,
        widget_class: 0x1000_0039,
        tab: element::TAB_HERITAGE,
        master_state: 0x1000_0025,
    },
    PageSlot {
        progress: progress::PROFESSION,
        name: "profession",
        slot: 0x1000_03D2,
        base_layout: 0x2100_0047,
        base_element: 0x1000_03D7,
        widget_class: 0x1000_003A,
        tab: element::TAB_PROFESSION,
        master_state: 0x1000_0026,
    },
    PageSlot {
        progress: progress::SKILLS,
        name: "skills",
        slot: 0x1000_03D3,
        base_layout: 0x2100_0048,
        base_element: 0x1000_03F5,
        widget_class: 0x1000_003B,
        tab: element::TAB_SKILLS,
        master_state: 0x1000_0027,
    },
    PageSlot {
        progress: progress::APPEARANCE,
        name: "appearance",
        slot: 0x1000_03D4,
        base_layout: 0x2100_0049,
        base_element: 0x1000_03A6,
        widget_class: 0x1000_003C,
        tab: element::TAB_APPEARANCE,
        master_state: 0x1000_0028,
    },
    PageSlot {
        progress: progress::TOWN,
        name: "town",
        slot: 0x1000_03D5,
        base_layout: 0x2100_004A,
        base_element: 0x1000_0407,
        widget_class: 0x1000_003D,
        tab: element::TAB_TOWN,
        master_state: 0x1000_0029,
    },
    PageSlot {
        progress: progress::SUMMARY,
        name: "summary",
        slot: 0x1000_03D6,
        base_layout: 0x2100_004B,
        base_element: 0x1000_03FE,
        widget_class: 0x1000_003E,
        tab: element::TAB_SUMMARY,
        master_state: 0x1000_002A,
    },
];

/// The `PageSlot` for a progress word, or `None` for `ECG_INVALID` and
/// anything outside 1..=6.
pub fn page(progress: u32) -> Option<&'static PageSlot> {
    PAGES.iter().find(|p| p.progress == progress)
}

/// §6.2: the tab Button of the page that is up goes into state **6**.
pub const TAB_STATE_SELECTED: u32 = 6;
/// …and every other tab back to its authored default, **1**. (The DAT gives
/// each tab states 1, 3 and 6 — enabled, rollover and selected.)
pub const TAB_STATE_ENABLED: u32 = 1;

/// §6.2: the two Olthoi heritage groups, whose Profession, Skills and Town
/// tabs are hidden and whose page requests are remapped past them.
pub const OLTHOI_SOLDIER: u32 = 0x0C;
pub const OLTHOI_SPITTER: u32 = 0x0D;

/// §6.2's Olthoi test, by heritage group.
pub fn is_olthoi(heritage_group: u32) -> bool {
    heritage_group == OLTHOI_SOLDIER || heritage_group == OLTHOI_SPITTER
}

/// The three tabs the Olthoi override hides (§6.2), which are also the three
/// §6.16's heritage clicks show and hide directly.
pub const OLTHOI_HIDDEN_TABS: [u32; 3] = [
    element::TAB_PROFESSION,
    element::TAB_SKILLS,
    element::TAB_TOWN,
];

/// Which way `SetProgressState` was reached, because §6.2's remap answers
/// differently in each direction.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction {
    Forward,
    Back,
}

impl Direction {
    /// The direction a move from `current` to `requested` is.
    ///
    /// **DERIVED (SILENT).** §6.2 states the remap as "going forward … going
    /// back …" and does not say how `SetProgressState` learns which; the shell
    /// reaches it from *next* (`state + 1`), *back* (`state − 1`) and a tab
    /// click, so comparing the requested page against the one that is up
    /// reproduces both stated arms exactly. It can only differ from retail on
    /// a *tab* click that lands on a hidden tab, which the override makes
    /// unreachable. If this is wrong, an Olthoi character reaches the wrong
    /// page from a tab that cannot be clicked.
    pub fn between(current: u32, requested: u32) -> Direction {
        if requested < current {
            Direction::Back
        } else {
            Direction::Forward
        }
    }
}

/// §6.2's Olthoi remap: with an Olthoi heritage, Profession/Skills and Town
/// are not pages an Olthoi character has, so a request for one lands on the
/// next page in the direction of travel.
///
/// Forward: Profession/Skills → Appearance, Town → Summary.
/// Back: Profession/Skills → Heritage, Town → Appearance.
/// Every other request stands, and with a non-Olthoi heritage nothing moves.
pub fn remap(requested: u32, dir: Direction, olthoi: bool) -> u32 {
    if !olthoi {
        return requested;
    }
    match (requested, dir) {
        (progress::PROFESSION | progress::SKILLS, Direction::Forward) => progress::APPEARANCE,
        (progress::TOWN, Direction::Forward) => progress::SUMMARY,
        (progress::PROFESSION | progress::SKILLS, Direction::Back) => progress::HERITAGE,
        (progress::TOWN, Direction::Back) => progress::APPEARANCE,
        _ => requested,
    }
}

/// What `SetProgressState` leaves on screen (§6.2), as one value a caller can
/// apply to a tree in any order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShellView {
    /// The page that ended up showing — the *remapped* one.
    pub page: u32,
    /// The master page's state.
    pub master_state: u32,
    /// Per §6.1's page table: the slot that is shown, and the five hidden.
    pub shown_slot: u32,
    /// Each tab's (element, visible, state).
    pub tabs: [(u32, bool, u32); 6],
    /// `next` is shown on every page but Summary; `finish` only on Summary.
    pub next_visible: bool,
    pub finish_visible: bool,
}

/// `SetProgressState(page)` (§6.2), in its stated order: hide all six pages,
/// show *next*, hide *finish*, enable all six tabs — then the Olthoi override,
/// the master-page state, the page's own show, its tab into state 6, and on
/// Summary alone the next/finish swap.
pub fn set_progress_state(requested: u32, dir: Direction, heritage_group: u32) -> ShellView {
    let olthoi = is_olthoi(heritage_group);
    let page_id = remap(requested, dir, olthoi);
    let slot = page(page_id).unwrap_or(&PAGES[0]);
    let mut tabs = [(0u32, true, TAB_STATE_ENABLED); 6];
    for (i, p) in PAGES.iter().enumerate() {
        let hidden = olthoi && OLTHOI_HIDDEN_TABS.contains(&p.tab);
        let state = if p.progress == page_id {
            TAB_STATE_SELECTED
        } else {
            TAB_STATE_ENABLED
        };
        tabs[i] = (p.tab, !hidden, state);
    }
    ShellView {
        page: page_id,
        master_state: slot.master_state,
        shown_slot: slot.slot,
        tabs,
        next_visible: page_id != progress::SUMMARY,
        finish_visible: page_id == progress::SUMMARY,
    }
}

/// §6.16: a heritage click bubbles to the shell, which shows or hides the
/// three middle tabs **immediately**, without waiting for the next
/// `SetProgressState` to work the override out.
///
/// `Some(true)` shows them, `Some(false)` hides them, and `None` is the
/// element that reaches neither block. **`0x100005F1` Lugian is in neither
/// group** — its click sets the heritage like any other and leaves the three
/// tabs showing whatever they were showing, so choosing an Olthoi heritage and
/// then Lugian leaves them hidden until the page changes. That is retail
/// behaviour: twelve of the thirteen buttons carry the toggle and the
/// thirteenth does not, and a client that "tidies" it diverges.
pub fn heritage_tab_toggle(element_id: u32) -> Option<bool> {
    if element_id == heritage::LUGIAN_BUTTON {
        return None;
    }
    let h = heritage::BUTTONS.iter().find(|(e, _)| *e == element_id)?.1;
    Some(!is_olthoi(h))
}

/// What a press on the shell asks for. The caller owns the state and the
/// tree; this only says which arm of §6.2's element handler was reached.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    /// A tab, or *next*/*back* — go to this page in this direction.
    Goto(u32, Direction),
    /// *back* on Heritage, and the Exit button: `DoExit`.
    Exit,
    /// *finish* on Summary: `DoFinish` — A2.2c's sender.
    Finish,
    /// The Random button, on whichever page is up (§6.6.1's six arms).
    Random(u32),
    /// `Help` — click action `0x7B ToggleHelp`.
    ToggleHelp,
}

/// §6.2's element handler for the shell's own twelve Buttons: the six tabs,
/// back, next, finish, Help, Exit and Random. `None` for anything else — a
/// page's own button is the page's.
///
/// *back* is `state − 1`, **or `DoExit` at Heritage**; *next* is `state + 1`
/// while `state < 6`; *finish* is `DoFinish` **only on Summary**.
pub fn shell_press(element_id: u32, current: u32) -> Option<Action> {
    if let Some(p) = PAGES.iter().find(|p| p.tab == element_id) {
        return Some(Action::Goto(
            p.progress,
            Direction::between(current, p.progress),
        ));
    }
    match element_id {
        element::BACK => Some(if current <= progress::HERITAGE {
            Action::Exit
        } else {
            Action::Goto(current - 1, Direction::Back)
        }),
        element::NEXT => {
            (current < progress::SUMMARY).then(|| Action::Goto(current + 1, Direction::Forward))
        }
        element::FINISH => (current == progress::SUMMARY).then_some(Action::Finish),
        element::EXIT => Some(Action::Exit),
        element::RANDOM => Some(Action::Random(current)),
        element::HELP => Some(Action::ToggleHelp),
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// §6.7 — the heritage page
// ---------------------------------------------------------------------------

/// The heritage page — `gmCGHeritagePage`, layout `0x21000046` (§6.7).
pub mod heritage {
    /// The backdrop, driven to one of **thirteen** states.
    pub const BACKDROP: u32 = 0x1000_03BE;
    /// The description Text, rebuilt from appended fragments on every
    /// `Update`.
    pub const DESCRIPTION: u32 = 0x1000_03C4;

    /// §6.7's thirteen Buttons, `(element, heritage group)`.
    pub const BUTTONS: [(u32, u32); 13] = [
        (0x1000_03BF, 1),  // Aluvian
        (0x1000_03C1, 2),  // Gharu'ndim
        (0x1000_03C2, 3),  // Sho
        (0x1000_03C3, 4),  // Viamontian (ToD)
        (0x1000_0590, 5),  // Umbraen
        (0x1000_05A9, 6),  // Gear Knight
        (0x1000_05E8, 7),  // Aun Tumerok
        (0x1000_05F1, 8),  // Lugian
        (0x1000_05C4, 9),  // Empyrean
        (0x1000_0591, 10), // Penumbraen
        (0x1000_05BF, 11), // Undead
        (0x1000_05C7, 12), // Olthoi Soldier
        (0x1000_05C8, 13), // Olthoi Spitter
    ];

    /// §6.16's thirteenth button — the one in neither toggle group.
    pub const LUGIAN_BUTTON: u32 = 0x1000_05F1;

    /// §6.7: every Button's unselected state, and the chosen one's.
    pub const STATE_UNSELECTED: u32 = 0x1000_0016;
    pub const STATE_SELECTED: u32 = 0x1000_0017;

    /// §6.7: **Viamontian alone is gated** on Throne of Destiny here — without
    /// it the page opens the shell's ToD warning dialog and changes *nothing*.
    /// The other eight expansion heritages have no gate on this page.
    pub const TOD_GATED: u32 = 4;

    /// §6.7.1's thirteen backdrop states.
    ///
    /// **They are NOT in heritage order past the four originals** — A·R84's
    /// table hands `0x10000058`..`0x10000060` out in the order 5, 10, 6, 11, 9,
    /// 12, 13, 7, 8, so "bind by the table, not by an offset".
    ///
    /// A2.2b shipped the offset (`0x10000058 + (h - 5)`) and its gate could not
    /// see it: the gate asserted thirteen states that were all AUTHORED and all
    /// DISTINCT, and a permutation of the right nine satisfies both. Five of
    /// the nine expansion heritages drew the wrong backdrop. The gate now
    /// checks the table itself.
    pub fn backdrop_state(heritage_group: u32) -> Option<u32> {
        Some(match heritage_group {
            1..=4 => 0x1000_0021 + (heritage_group - 1),
            5 => 0x1000_0058,
            6 => 0x1000_005A,
            7 => 0x1000_005F,
            8 => 0x1000_0060,
            9 => 0x1000_005C,
            10 => 0x1000_0059,
            11 => 0x1000_005B,
            12 => 0x1000_005D,
            13 => 0x1000_005E,
            _ => return None,
        })
    }

    /// The `STRING_TABLE` every PRE-WORLD key resolves against (§5.2.1):
    /// table enum `0x10000002` `UI_Pregame` = STRING_TABLE **`0x23000002`**.
    ///
    /// **Not `0x23000001`** — that is enum `0x10000001` (`UI`), the in-world
    /// HUD's table, and a pre-world key asked there comes back
    /// `gsMissingString`. Each of §5.2.1's seven `ID_CharacterManagement_*`
    /// keys hashes onto a live entry here **and in no other shipped table**, so
    /// a client that gets the table wrong fails loudly rather than rendering
    /// the wrong sentence. That is why A2.1e's exit dialog came up blank.
    pub const STRINGS: u32 = 0x2300_0002;

    /// §6.7.1's three heritage-INDEPENDENT fragments, pushed in this order
    /// before either jump table.
    pub const STARTING_SKILLS_HEADER: &str = "ID_CharGen_Heritage_StartingSkills_Header";
    pub const STARTING_SKILLS: &str = "ID_CharGen_Heritage_StartingSkills";
    pub const BONUS_SKILLS_HEADER: &str = "ID_CharGen_Heritage_BonusSkills_Trained_Header";

    /// §6.7.1's per-heritage bonus-skill line — the description key with
    /// `_BonusSkills_Trained` appended, on the same 13-arm table (arms 5 and 10
    /// share an address, so Penumbraen shares Umbraen's here too).
    pub fn bonus_skills_key(heritage_group: u32) -> Option<String> {
        description_key(heritage_group).map(|k| format!("{k}_BonusSkills_Trained"))
    }

    /// §6.7.1's five fragments, in the order `Update` appends them:
    /// starting-skills header, starting skills, bonus header, this heritage's
    /// bonus line, **a newline**, the description.
    ///
    /// The two `*WithFont` arguments differ between the headers `(0, 1)` and
    /// the three body fragments `(0, 0)` — and **§6.7.2 establishes what they
    /// select**: see [`FRAGMENT_COLOR_INDEX`].
    pub fn description_fragments(heritage_group: u32) -> Option<[String; 6]> {
        let bonus = bonus_skills_key(heritage_group)?;
        let desc = description_key(heritage_group)?;
        Some([
            STARTING_SKILLS_HEADER.to_string(),
            STARTING_SKILLS.to_string(),
            BONUS_SKILLS_HEADER.to_string(),
            bonus,
            String::new(),
            desc.to_string(),
        ])
    }

    /// §6.7.2: the `UICore_Text_font_colors` **INDEX** each of the six
    /// fragments is appended with — the second `long` of
    /// `AppendStringInfoWithFont(si, a, b)`.
    ///
    /// The two `long`s are **array indices into the element's own authored
    /// arrays**, not a font DID and not an ARGB value: `a` indexes
    /// `UICore_Text_fonts` (0x1A) and `b` indexes BOTH
    /// `UICore_Text_font_colors` (0x1B) and `UICore_Text_tag_font_colors`
    /// (0x1D). `0x100003C4` authors two colours — index 0 white
    /// `0xFFFFFFFF`, index 1 green `0xFF00FF00` — so `(0, 1)` on the two
    /// HEADERS picks green and `(0, 0)` on the three body fragments picks
    /// white.
    ///
    /// **Nothing in the code chooses green.** The element carries the palette
    /// and the call site carries the index, which is why this table is indices
    /// and the client never names a colour: the draw walk resolves each index
    /// against the element's own array, and an index the array does not carry
    /// is a silent no-op that leaves the previous colour standing.
    ///
    /// Fragment 4 is the bare newline `Update` appends between the bonus line
    /// and the description; it carries the body's index because it is appended
    /// by the same `(0, 0)` call.
    pub const FRAGMENT_COLOR_INDEX: [u32; 6] = [1, 0, 1, 0, 0, 0];

    /// §6.7.1's six rendered fragments paired with §6.7.2's six indices, in
    /// `Update`'s own append order — which is what the description Text is
    /// bound as.
    ///
    /// The empty fragment (index 4) is `Update`'s bare newline, so it renders
    /// as one rather than as nothing.
    pub fn fragment_spans(rendered: &[String; 6]) -> Vec<ac_ui::binding::TextSpan> {
        rendered
            .iter()
            .zip(FRAGMENT_COLOR_INDEX)
            .map(|(t, idx)| {
                let text = if t.is_empty() { "\n" } else { t.as_str() };
                ac_ui::binding::TextSpan::new(text, idx)
            })
            .collect()
    }

    /// The key of a heritage's own description paragraph, by heritage group —
    /// **§6.7.1's table, and every token is an ASCII literal in the image**.
    ///
    /// A2.2b bound these by hashing a candidate token and checking the
    /// paragraph named the right heritage, because §6.7 named none of them; two
    /// were four-character tokens picked out of ~30 arithmetic hash collisions
    /// each, and this lane said the hash was evidence and the spelling was not.
    /// **A·R84 confirms both**: `GaruText` and `AunTText` "are what retail
    /// actually typed". The reading is unchanged; it is now sourced.
    ///
    /// **Penumbraen (10) shares Umbraen's (5)** — literally: arms 5 and 10 of
    /// the image's jump table are the same address, and `ID_CharGen_ShadText`
    /// names *"The UMBRAEN and PENUMBRAEN"*. Written for two heritages.
    pub fn description_key(heritage_group: u32) -> Option<&'static str> {
        Some(match heritage_group {
            1 => "ID_CharGen_AluvianText",
            2 => "ID_CharGen_GaruText",
            3 => "ID_CharGen_ShoText",
            4 => "ID_CharGen_ViaText",
            5 | 10 => "ID_CharGen_ShadText",
            6 => "ID_CharGen_GearText",
            7 => "ID_CharGen_AunTText",
            8 => "ID_CharGen_LugText",
            9 => "ID_CharGen_EmpText",
            11 => "ID_CharGen_UndText",
            12 => "ID_CharGen_OlthoiText",
            13 => "ID_CharGen_OlthoiAcidText",
            _ => return None,
        })
    }
}

// ---------------------------------------------------------------------------
// §6.8 — the profession page
// ---------------------------------------------------------------------------

/// The profession page — `gmCGProfessionPage`, layout `0x21000047` (§6.8).
pub mod profession {
    /// The page's own state host, driven by `template_`.
    pub const HOST: u32 = 0x1000_03D8;
    /// The description Text, also keyed on `template_`.
    pub const DESCRIPTION: u32 = 0x1000_03E0;
    /// The four derived Texts.
    pub const CREDITS: u32 = 0x1000_03E2;
    pub const HEALTH: u32 = 0x1000_03E3;
    pub const STAMINA: u32 = 0x1000_03E4;
    pub const MANA: u32 = 0x1000_03E5;

    /// §6.8.2: **those four ids are LABEL HOSTS, not the value Texts.** Each is
    /// based on a template in the shared layout `0x2100004C`; the HOST carries
    /// a `UICore_Text_entry` (the caption, out of STRING_TABLE `0x23000002`)
    /// and the template carries exactly one Text CHILD, which is what
    /// `InitializePage` binds and `UpdateAttributeValues` writes:
    ///
    /// | host | caption | value child |
    /// |---|---|---|
    /// | `0x100003E2` | `Attribute\n Credits` — two lines, the `\n` is in the string | [`CREDITS_VALUE`] |
    /// | `0x100003E3` | `Health` | [`VITAL_VALUE`] |
    /// | `0x100003E4` | `Stamina` | [`VITAL_VALUE`] |
    /// | `0x100003E5` | `Mana` | [`VITAL_VALUE`] |
    ///
    /// A client that binds the four HOSTS as the value Texts overwrites the
    /// caption with the number and draws no labels at all — which is exactly
    /// what ours did, and exactly the retail-vs-ours difference the reported frames
    /// show. The three vitals share ONE child id, so the values must be bound
    /// under a binding [`super::SCOPES`] scope keyed on the host, never by
    /// element id.
    pub const CREDITS_VALUE: u32 = 0x1000_02F1;
    pub const VITAL_VALUE: u32 = 0x1000_02F3;

    /// §6.8.3: the profession line art is the page's own seven-state host, one
    /// **Image** media per state (media type 5, draw-mode word 3) — and the
    /// Custom state's DID is **zero**, which is `ClearImage`, so Custom draws
    /// nothing at all.
    ///
    /// The element is authored at `(321, 59, 427, 527)`, which overlaps the
    /// description frame and all six attribute rows completely, and **no
    /// element of `0x21000047` authors a z**. So §3.3's ordering falls through
    /// to read order ascending in the one band — art **1**, frame **10**, rows
    /// **15**–**20** — and retail paints the illustration FIRST with everything
    /// else over it. A client whose art appears *through* the slider column is
    /// drawing its siblings in the wrong order, not blending wrongly.
    pub fn state_image(state: u32) -> Option<u32> {
        Some(match state {
            0x1000_002B => 0x0000_0000, // Custom — DID 0 is ClearImage
            0x1000_002C => 0x0600_4D59, // Bow Hunter
            0x1000_002D => 0x0600_4D5A, // Life Caster
            0x1000_002E => 0x0600_4D5B, // War Mage
            0x1000_002F => 0x0600_4D5C, // Wayfarer
            0x1000_0030 => 0x0600_4D5D, // Soldier
            0x1000_0031 => 0x0600_4D5E, // Swashbuckler
            _ => return None,
        })
    }

    /// §6.8's seven Buttons, `(element, template index)`. **The layout's row
    /// order is not the template index** — Swashbuckler is authored last and
    /// is template 2.
    pub const BUTTONS: [(u32, i32); 7] = [
        (0x1000_03D9, 0), // Custom  (the DAT's "Adventurer")
        (0x1000_03DA, 1), // Bow Hunter
        (0x1000_03DB, 3), // Life Caster
        (0x1000_03DC, 4), // War Mage
        (0x1000_03DD, 5), // Wayfarer
        (0x1000_03DE, 6), // Soldier
        (0x1000_03DF, 2), // Swashbuckler
    ];

    /// §6.8: the label retail's template-0 Button carries, and the one the
    /// summary page reads back. The CHAR_GEN record stores the same row as
    /// *Adventurer*.
    pub const CUSTOM_LABEL: &str = "Custom";

    /// The Buttons' two states — the same pair the heritage page uses.
    pub const STATE_UNSELECTED: u32 = 0x1000_0016;
    pub const STATE_SELECTED: u32 = 0x1000_0017;

    /// §6.8: the host's seven states, keyed on `template_` — in LAYOUT order,
    /// so Swashbuckler (2) is `0x10000031`, the last.
    pub fn host_state(template: i32) -> Option<u32> {
        let row = BUTTONS.iter().position(|(_, t)| *t == template)?;
        Some(0x1000_002B + row as u32)
    }

    /// The description key for a template, keyed the same way.
    ///
    /// Same evidence and same caveat as [`super::heritage::description_key`]:
    /// §6.8 says only "one of seven `ID_CharGen_*Text` strings", so each token
    /// here is one whose hash lands on the entry of table `0x23000002` that
    /// describes that profession. `CustomText` is retail's Custom row, which
    /// the CHAR_GEN record calls *Adventurer*.
    pub fn description_key(template: i32) -> Option<&'static str> {
        Some(match template {
            0 => "ID_CharGen_CustomText",
            1 => "ID_CharGen_BowText",
            2 => "ID_CharGen_SwashText",
            3 => "ID_CharGen_LifeText",
            4 => "ID_CharGen_WarText",
            5 => "ID_CharGen_WayText",
            6 => "ID_CharGen_SoldierText",
            _ => return None,
        })
    }

    /// §6.8's six attribute rows, `(element, ATTRIBUTE id)`. **The array is
    /// indexed by ATTRIBUTE id, and the two middle rows are crossed against
    /// the layout's read order**: the layout lists Coordination before
    /// Quickness (that is the on-screen order) and the enum is Strength,
    /// Endurance, Quickness, Coordination, Focus, Self. Bind by explicit id or
    /// the two swap.
    pub const ROWS: [(u32, u32); 6] = [
        (0x1000_03E6, 1), // Strength
        (0x1000_03E7, 2), // Endurance
        (0x1000_03E8, 4), // Coordination
        (0x1000_03E9, 3), // Quickness
        (0x1000_03EA, 5), // Focus
        (0x1000_03EB, 6), // Self
    ];

    /// §6.8.1: **the attribute's name is a hard-coded ASCII literal in the
    /// image**, copied by `CharGenState::GetAttributeName` out of one packed
    /// `.rdata` blob. It is NOT a string-table key and NOT the DAT tooltip:
    /// nothing in the DAT anywhere carries these six labels, and
    /// `GetAttributeName` makes no calls at all — no hash, no `StringInfo`, no
    /// table. **The attribute names are the one part of this screen retail
    /// never localized**, so a parity client hard-codes the six English words.
    ///
    /// A2.2b left the six sliders unlabelled and filed the gap rather than
    /// typing these; A·R84 is the answer, and the answer is to type them.
    pub fn attribute_name(attribute: u32) -> Option<&'static str> {
        Some(match attribute {
            1 => "Strength",
            2 => "Endurance",
            3 => "Quickness",
            4 => "Coordination",
            5 => "Focus",
            6 => "Self",
            _ => return None,
        })
    }

    /// §6.8's tooltip `StringInfo` ids on the `0x100002ED` CHILD — **the
    /// attribute's DESCRIPTION, a whole sentence, not its name** — and the
    /// table they name **by raw DID**, not by an enum.
    ///
    /// A2.2b looked for a tooltip one level up, on the ROW, and found nothing;
    /// §6.8.1 says outright that the row authors no tooltip and no text, "which
    /// is exactly what happened".
    pub fn attribute_tooltip_sid(attribute: u32) -> Option<u32> {
        Some(match attribute {
            1 => 0x0659_2518,
            2 => 0x06FE_CF05,
            3 => 0x02B8_F5C3,
            4 => 0x04D1_159E,
            5 => 0x06CE_87F3,
            6 => 0x036B_87F6,
            _ => return None,
        })
    }

    /// A row's four children — one id each, because every row is a clone of
    /// the same base.
    pub const ROW_PADLOCK: u32 = 0x1000_02EC;
    pub const ROW_NAME: u32 = 0x1000_02ED;
    pub const ROW_SCROLLBAR: u32 = 0x1000_02EE;
    pub const ROW_VALUE: u32 = 0x1000_02EF;

    /// §6.8: the padlock and the Scrollbar take `0x10000019` locked and
    /// `0x10000018` unlocked.
    pub const STATE_UNLOCKED: u32 = 0x1000_0018;
    pub const STATE_LOCKED: u32 = 0x1000_0019;

    /// §6.8: the value Text commits clamped to **10..100**.
    pub const VALUE_MIN: i32 = 10;
    pub const VALUE_MAX: i32 = 100;

    /// §6.8's live-tracking rule: while the value Text is being *edited*
    /// (messages `0x12`/`0x44`) the sibling Scrollbar's position attribute
    /// `0x85` is set to `clamp(value × 0.01, 0.1, 1.0)` so the slider follows
    /// typing **without committing**.
    pub const SCROLLBAR_POSITION_PROP: u32 = 0x85;

    /// The same rule as a number.
    pub fn scrollbar_position(value: i32) -> f32 {
        (value as f32 * 0.01).clamp(0.1, 1.0)
    }

    /// §6.8's focus-loss commit reads the value Text's text as a number (item CG1).
    /// [DERIVED — §6.8 says the text is "parsed" and clamped to 10..100, not how: leading
    /// ASCII whitespace, an optional sign, then decimal digits up to the first non-digit (a C
    /// `atoi` reading); no digits reads 0, which the clamp turns into 10]
    pub fn parse_value(text: &str) -> i32 {
        let t = text.trim_start();
        let (neg, rest) = match t.as_bytes().first() {
            Some(b'-') => (true, &t[1..]),
            Some(b'+') => (false, &t[1..]),
            _ => (false, t),
        };
        let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
        let v = digits.parse::<i64>().unwrap_or(0).min(i64::from(i32::MAX)) as i32;
        if neg {
            -v
        } else {
            v
        }
    }

    /// §6.8's Scrollbar commit: message 10's reported position, **floored at
    /// 10**, becomes the attribute.
    pub fn scrollbar_commit(reported: i32) -> i32 {
        reported.max(VALUE_MIN)
    }

    /// The same commit, from the element message the widget actually sends.
    ///
    /// `widgets.md` §4.8 (A·R12's correction) says message `0xA`'s `dwParam1`
    /// is **`trunc(p · 1000)`** — per-mille — while §6.8 says the attribute is
    /// *"the reported position, floored at 10"* and clamps the row's value
    /// field to **10..100**. Per-mille cannot be the attribute directly: at
    /// `p = 0.1` it is 100, and the value field's own ceiling is 100.
    ///
    /// [DERIVED — the ÷10.] §6.8 does not say in what units the page reads the
    /// position. The scaling is taken from §6.8's OWN INVERSE, which it does
    /// state: editing the value writes the bar's `0x85` as
    /// `clamp(value × 0.01, 0.1, 1.0)`, so `p = value / 100` and therefore
    /// `value = p × 100`. That is `trunc(p·1000) / 10`, which equals
    /// `trunc(p·100)` exactly for non-negative `p`, so the two readings of
    /// "the reported position" agree to the integer and only the units are
    /// inferred. Wrong → every drag lands 10x high and is clamped to 100,
    /// which is VISIBLE rather than silent. Handed back to RE as a §6.8
    /// question: does `gmCGProfessionPage` divide `dwParam1` by ten, or read
    /// `position` 0x86 itself?
    pub fn attribute_from_message(param_permille: u32) -> i32 {
        scrollbar_commit((param_permille / 10) as i32).min(VALUE_MAX)
    }
}

// ---------------------------------------------------------------------------
// §6.9 — the skills page
// ---------------------------------------------------------------------------

/// The skills page — `gmCGSkillsPage`, layout `0x21000048` (§6.9).
pub mod skills {
    /// The one `ListBox` that does all the work, and its Scrollbar.
    pub const LIST: u32 = 0x1000_03F7;
    pub const SCROLLBAR: u32 = 0x1000_03F8;
    /// The info box the list's selection message 4 fills.
    pub const INFO_TITLE: u32 = 0x1000_03FB;
    pub const INFO_BODY: u32 = 0x1000_03FC;
    /// §6.8.2: the credits readout has the SAME shape as the profession
    /// page's four — a label host whose own `UICore_Text_entry` draws
    /// *"Available Skill Credits"* (sid `0x008DDE02`), with the number in its
    /// value child. The page binds the child with a single `GetChildRecursive`
    /// from the page root because there is only one on the page; here it is
    /// bound under the host's scope, for the same reason the vitals are.
    pub const CREDITS_HOST: u32 = 0x1000_03F9;
    pub const CREDITS: u32 = 0x1000_02F3;

    /// Entry template 0 — a category header. Its text and tooltip go into this
    /// child Text.
    pub const HEADER_TEXT: u32 = 0x1000_02F6;

    /// Entry template 1 — a skill row, and its **seven** children, left to
    /// right, at the x/w §6.9's table gives (`0x300` icon 0/26, `0x301` name
    /// 37/200, `0x302` score 255/34, `0x303` raise cost 325/34, `0x304` raise
    /// 346/30, `0x305` lower 373/30, `0x306` lower gain 403/34).
    ///
    /// **This map was WRONG for four of six ids until A·R97** (§6.9.1's
    /// opening note): A·R38 wrote it without reading `DoSkillRecords`, the
    /// binder, and A·R89 inherited the element→field pairing wholesale while
    /// correcting only the ROLE of the score. The binder looks its six
    /// children up in DAT read order — `0x301`, `0x302`, `0x303`, `0x306`,
    /// `0x305`, `0x304` — and stores five of them into `tagSkillRecord` **out
    /// of id order**, and that reordering is the whole of the old error. The
    /// two things that should have stopped it: a skill name cannot draw in a
    /// 34 px column, and retail's own screenshot reads *name / score / raise
    /// cost / arrows / lower gain* left to right. Ours printed the cost in the
    /// 200-px name column and clipped *"Armor Tinkering"* to *"Arm"*.
    /// The row's icon host — widget type 3, no text, nothing binds it.
    pub const ROW_ICON: u32 = 0x1000_0300;
    /// The skill NAME. **The one child with no `tagSkillRecord` field**,
    /// because it never changes: the binder writes it once, in place, and
    /// nothing writes it again for the life of the row.
    pub const ROW_NAME: u32 = 0x1000_0301;
    /// The skill SCORE — `pSkillLevelText`. A NUMBER, `%d`, written first and
    /// unconditionally, before `saCurClass` is looked at.
    pub const ROW_SCORE: u32 = 0x1000_0302;
    /// The RAISE COST in credits — `pUpCostText`, 999-guarded.
    pub const ROW_RAISE_COST: u32 = 0x1000_0303;
    pub const ROW_RAISE: u32 = 0x1000_0304;
    pub const ROW_LOWER: u32 = 0x1000_0305;
    /// The LOWER GAIN — `pDownCostText`, the credits refunded.
    pub const ROW_LOWER_GAIN: u32 = 0x1000_0306;

    /// The element attribute a row carries its skill id in — an instance-id
    /// attribute, the same mechanism the selection screen's rows use for the
    /// character gid (§5.3).
    pub const ROW_SKILL_ATTRIBUTE: u32 = 0x1000_000A;

    /// §6.9.1's two Button states, **read off the affordability compare** and
    /// never from the template's default (which is [`STATE_UNAVAILABLE`]).
    pub const STATE_AVAILABLE: u32 = 0x1000_001B;
    pub const STATE_UNAVAILABLE: u32 = 0x1000_001A;

    /// §6.9.1 part 4 **step 0** — the state `gmCGSkillsPage::DoSkillRecords`
    /// pushes onto a skill row as it adds it, and the whole answer to *"what
    /// colour is a row that has never been selected"*.
    ///
    /// The page has exactly **two** `AddItemFromTemplateList` call sites and
    /// exactly **one** `CALL dword ptr [reg+0x9C]` in its entire body, and the
    /// call sits on the template-index-**1** site — `PUSH 1` @0x00481A58
    /// (11.6096 @0x00481E18) — so every SKILL row enters state 1 as it is
    /// added and the four section HEADERS get nothing. The row's state 1 is
    /// empty and `pass_to_children`, so the four Texts take `0xFFA3A3A3` from
    /// their own base `0x100002FE`; and it closes the loop with the selection
    /// pair, because `item_normal_state` is 1 too — a row selected and then
    /// left returns to exactly the ink it was seeded with.
    pub const ROW_SEED_STATE: u32 = 1;

    /// §6.9.1's sentinel guard: `CMP EAX,0x3E7` then `JL`, so **only a cost
    /// strictly less than 999 is printed** and 999 or more draws the *empty
    /// string* — the else-arm's operand is the address of a wide NUL.
    ///
    /// This is what retail shows where ours printed the DAT's own sentinels:
    /// Salvaging **999**, Armor Tinkering **1003**. Note the direction — 999
    /// itself is blanked, 998 is printed.
    pub const COST_SENTINEL: i32 = 999;

    /// The guard as a string. A negative cost is §6.6.3's *"unpriced"* — the
    /// skill is named by neither the heritage nor the `SKILL_TABLE` — and must
    /// never reach a screen as a number either.
    pub fn cost_text(cost: i32) -> String {
        // Written as the two tests §6.9.1 and §6.6.3 each state — the `JL`
        // against 999 and the "-1 is unpriced" refusal — rather than as one
        // range, so each has its own reason at its own comparison.
        #[allow(clippy::manual_range_contains)]
        if cost < 0 || cost >= COST_SENTINEL {
            String::new()
        } else {
            cost.to_string()
        }
    }

    /// §6.9's four category headers, in build order.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
    pub enum Category {
        Specialized,
        Trained,
        UseableUntrained,
        UnuseableUntrained,
    }

    impl Category {
        pub const ALL: [Category; 4] = [
            Category::Specialized,
            Category::Trained,
            Category::UseableUntrained,
            Category::UnuseableUntrained,
        ];

        /// The header's label KEY (`frontend.md` §6.9, A·R376/A·R377):
        /// `DoSkillRecords` sets each header's label from STRING_TABLE
        /// `0x23000002` by key, in this order — they read "Specialized
        /// Skills", "Trained Skills", "Useable Untrained Skills", "Unuseable
        /// Untrained Skills". Not a compiled literal: the summary page's
        /// `SKILL_SECTION_HEADERS` are (§6.12.1); this page's are the table's.
        pub fn key(self) -> &'static str {
            match self {
                Category::Specialized => "ID_CharGen_Specialized",
                Category::Trained => "ID_CharGen_Trained",
                Category::UseableUntrained => "ID_CharGen_UseableUntrained",
                Category::UnuseableUntrained => "ID_CharGen_UnuseableUntrained",
            }
        }

        /// The header's tooltip key — its label key's `_Tooltip` twin (§6.9).
        pub fn tooltip_key(self) -> String {
            format!("{}_Tooltip", self.key())
        }
    }

    /// §6.9's sort key: the class picks the header, and an **untrained** row is
    /// split by the skill's `_min_level` — **below 2 ⇒ Useable Untrained,
    /// otherwise Unuseable Untrained**.
    ///
    /// The split is why §6.12.1 warns that a client keying the sections off
    /// `SKILL_ADVANCEMENT_CLASS` alone renders three sections instead of four:
    /// the last two share class 1.
    pub fn category_of(class: u32, min_level: u32) -> Category {
        match class {
            3 => Category::Specialized,
            2 => Category::Trained,
            _ if min_level < 2 => Category::UseableUntrained,
            _ => Category::UnuseableUntrained,
        }
    }

    /// §6.9.2's two bonus lines — wide literals **in the image**, not DAT
    /// strings, and **two spaces before the `+`** in both. A client that
    /// composes them at runtime or takes them from a string table will get the
    /// spacing wrong, which is why they are typed here character for
    /// character.
    pub const TRAINING_BONUS: &str = "Training Bonus  +5\n";
    pub const SPECIALIZATION_BONUS: &str = "Specialization Bonus  +10\n";

    /// §6.9.2's TITLE (`0x100003FB`): the record's `strName`, then the SCORE
    /// in the wide format `" (%d)\n"` — leading space, parentheses, trailing
    /// newline. So retail's *"Two Handed Combat (7)"* is the name plus its
    /// **score**, not its cost and not its class.
    ///
    /// (The element authors `UICore_Text_one_line`, so the trailing newline is
    /// inert; it is written anyway because the string is the string.)
    pub fn info_title(name: &str, score: i32) -> String {
        format!("{name} ({score})\n")
    }

    /// §6.9.2's BODY (`0x100003FC`), appended in this order and **nothing
    /// else**: `strDesc`, a newline, ONE bonus line or none on the class
    /// ladder (`CMP 2` then `CMP 3` — anything else, UNTRAINED included, adds
    /// nothing), `strFormula`, a closing newline.
    pub fn info_body(description: &str, class: u32, formula: &str) -> String {
        let bonus = match class {
            2 => TRAINING_BONUS,
            3 => SPECIALIZATION_BONUS,
            _ => "",
        };
        format!("{description}\n{bonus}{formula}\n")
    }

    /// §6.9.2's `MakeSkillFormula` — built **in code from the skill's
    /// `SKILL_TABLE` row**, not from a DAT string; there is no string-id for
    /// it.
    ///
    /// The complete literal set §6.9.2 gives is `"Formula : "`, `"("`, `")"`,
    /// `" + "`, `"(%u x %s)"`, `" / %u"` and `" +%u"`, and the section pins
    /// two branch rules: the multiplier form is reached only when the
    /// multiplier is **greater than 1** (which is why retail's
    /// *"Formula : (Strength + Coordination) / 3"* shows bare attribute
    /// names), and the `" / %u"` divisor is skipped when the divisor **is 1**.
    ///
    /// The field→term binding is `types/character.md` §3.3's, not a guess:
    /// `Calculate(a1, a2) = floor((_x·a1 + _y·a2 + _w) / _z + 0.5)`, so `_x`
    /// and `_y` are the two multipliers, `_w` the flat bonus and `_z` the
    /// divisor. §6.9.2 says outright that its own pass did not read the
    /// binding and tells a client to confirm it against `dat/*`'s SkillBase,
    /// which is what this citation is.
    ///
    /// Two things §6.9.2 does NOT pin, both marked below.
    pub fn skill_formula(f: &ac_dat::charsheet::SkillFormula) -> String {
        // A term: the bare attribute name, or the `"(%u x %s)"` form when the
        // multiplier is > 1. An attribute id outside 1..=6 has no name and so
        // no term at all.
        let term = |mult: u32, attr: u32| -> Option<String> {
            let name = super::profession::attribute_name(attr)?;
            Some(if mult > 1 {
                format!("({mult} x {name})")
            } else {
                name.to_string()
            })
        };
        let mut out = String::from("Formula : (");
        if let Some(t) = term(f.x, f.attr1) {
            out.push_str(&t);
        }
        // **[DERIVED — SILENT.]** §6.9.2 gives `" + "` as "between the two
        // attribute terms" and pins no guard on it, so what suppresses the
        // second term when there is no second attribute is not stated. This
        // gates on `_attr2 == 0`, which `dat/charsheet`'s own reading of the
        // record calls "no second term". Of retail's 38 skills **10 have
        // `_attr2 == 0`** and **none** has `_attr2 != 0` with `_y == 0`, so a
        // guard on the multiplier instead would be indistinguishable on
        // shipped data — and an UNGUARDED reading would render
        // *"Formula : (Quickness + )"* for Run, which retail plainly does not.
        // Wrong → ten skills' info boxes read differently from retail's, and
        // nothing offline can tell.
        if let Some(t) = term(f.y, f.attr2) {
            out.push_str(" + ");
            out.push_str(&t);
        }
        out.push(')');
        if f.z != 1 {
            out.push_str(&format!(" / {}", f.z));
        }
        // **[DERIVED — SILENT.]** The `" +%u"` flat-bonus term has no pinned
        // guard either. It is skipped at 0 here because retail's own rendered
        // string, quoted in §6.9.2, ends at the divisor — and `_w` is **0 for
        // all 38 retail skills**, so an unguarded term would append `" +0"` to
        // every skill in the game. Wrong → every info box carries a stray
        // `+0`; visible, but only to an eye on retail.
        if f.w != 0 {
            out.push_str(&format!(" +{}", f.w));
        }
        out
    }
}

// ---------------------------------------------------------------------------
// §6.10 — the appearance page
// ---------------------------------------------------------------------------

/// The appearance page — `gmCGAppearancePage`, layout `0x21000049`
/// (§6.10/§6.10.1).
///
/// The page's live 3D view is A2.2b's stated omission (§6.14 step 7): the
/// Viewport is built and left blank, which does not block a create. Everything
/// else — the nine spinner rows, the wrap rules, the swatch arithmetic and the
/// odd-row-out — is here.
pub mod appearance {
    /// The two gender Buttons. **Female is the first element.**
    pub const GENDER_FEMALE: u32 = 0x1000_03A7;
    pub const GENDER_MALE: u32 = 0x1000_03A8;
    /// The two mode Buttons.
    pub const MODE_FACE: u32 = 0x1000_03A9;
    pub const MODE_CLOTHES: u32 = 0x1000_03AA;
    /// The gradient circle, the shade Scrollbar and the Viewport.
    pub const GRADIENT: u32 = 0x1000_030E;
    pub const SHADE: u32 = 0x1000_0321;
    pub const VIEWPORT: u32 = 0x1000_03BB;
    /// The rotate/zoom Buttons.
    pub const ROTATE_LEFT: u32 = 0x1000_0323;
    pub const ROTATE_RIGHT: u32 = 0x1000_0324;
    pub const ZOOM_IN: u32 = 0x1000_0325;
    pub const ZOOM_OUT: u32 = 0x1000_0326;
    /// The two arrow Buttons **every** spinner row shares — they identify the
    /// row from the element they were clicked inside.
    pub const ARROW_LEFT: u32 = 0x1000_030A;
    pub const ARROW_RIGHT: u32 = 0x1000_030B;

    /// The nine colour swatches and the nine pointers that mark the current
    /// choice, in slot order.
    pub const SWATCHES: [u32; 9] = [
        0x1000_030F,
        0x1000_0310,
        0x1000_0311,
        0x1000_0312,
        0x1000_0313,
        0x1000_0314,
        0x1000_0315,
        0x1000_0316,
        0x1000_0317,
    ];
    pub const POINTERS: [u32; 9] = [
        0x1000_0318,
        0x1000_0319,
        0x1000_031A,
        0x1000_031B,
        0x1000_031C,
        0x1000_031D,
        0x1000_031E,
        0x1000_031F,
        0x1000_0320,
    ];

    /// Which spinner group a row belongs to — the two are mutually exclusive.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum Group {
        Face,
        Clothes,
    }

    /// One of §6.10's nine spinner rows.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub struct Part {
        /// `EParts`, 1..9.
        pub id: u32,
        pub element: u32,
        pub group: Group,
        /// The §6.10.1 probe index this row's swatch colour is sampled at.
        pub probe: u32,
    }

    /// §6.10's row table, indexed by `EParts` 1..9, with §6.10.1's probes.
    pub const PARTS: [Part; 9] = [
        Part {
            id: 1,
            element: 0x1000_03AF,
            group: Group::Face,
            probe: 0xD0,
        },
        Part {
            id: 2,
            element: 0x1000_03B0,
            group: Group::Face,
            probe: 0x103,
        },
        Part {
            id: 3,
            element: 0x1000_03B1,
            group: Group::Face,
            probe: 0xB0,
        },
        Part {
            id: 4,
            element: 0x1000_03B2,
            group: Group::Face,
            probe: 0xB0,
        },
        Part {
            id: 5,
            element: 0x1000_03B3,
            group: Group::Face,
            probe: 0xB0,
        },
        Part {
            id: 6,
            element: 0x1000_03B5,
            group: Group::Clothes,
            probe: 0x520,
        },
        Part {
            id: 7,
            element: 0x1000_03B6,
            group: Group::Clothes,
            probe: 0x520,
        },
        Part {
            id: 8,
            element: 0x1000_03B7,
            group: Group::Clothes,
            probe: 0x520,
        },
        Part {
            id: 9,
            element: 0x1000_03B8,
            group: Group::Clothes,
            probe: 0x520,
        },
    ];

    /// `EParts 2` — **the eyes row, the odd one out**, and three bodies say so
    /// independently (§6.10.1): its swatch skips the PalSet average and reads
    /// one palette directly, its gradient disk is the flat plug, its shade
    /// Scrollbar is hidden, and `SetShade` routes it to the default and stores
    /// nothing.
    pub const EYES: u32 = 2;

    /// §6.10.1's three composed-palette bands: `(offset, length)`.
    pub const BAND_SKIN: (u32, u32) = (0x000, 0xC0);
    pub const BAND_HAIR: (u32, u32) = (0x0C0, 0x40);
    pub const BAND_EYES: (u32, u32) = (0x100, 0x40);

    /// §6.10.1: `PalSet::GetPaletteID(shade)` — `trunc((num_pals − 1e−6) ×
    /// shade)`, and **the epsilon is not decoration**: at `shade == 1.0` it
    /// lands on `num_pals − 1`, where the obvious `trunc(num_pals × shade)`
    /// reads one past the array. Invalid unless `0.0 <= shade <= 1.0`.
    pub fn palette_index_for_shade(num_pals: u32, shade: f64) -> Option<usize> {
        if !(0.0..=1.0).contains(&shade) || num_pals == 0 {
            return None;
        }
        Some(((f64::from(num_pals) - 1e-6) * shade) as usize)
    }

    /// §6.10.1: a swatch colour is the **average, over every palette in that
    /// choice's PalSet, of that palette's colour at the row's probe index** —
    /// unsigned and truncating, per channel.
    ///
    /// The eyes row does not go through this: it is one `GetColorFromPal` on
    /// the eye palette itself at `0x103`.
    pub fn average_swatch(colors: &[u32]) -> Option<(u8, u8, u8)> {
        if colors.is_empty() {
            return None;
        }
        let n = colors.len() as u32;
        let (mut r, mut g, mut b) = (0u32, 0u32, 0u32);
        for &argb in colors {
            r += (argb >> 16) & 0xFF;
            g += (argb >> 8) & 0xFF;
            b += argb & 0xFF;
        }
        Some(((r / n) as u8, (g / n) as u8, (b / n) as u8))
    }

    /// §6.10's wrap rule: modular in both directions; a row that wraps `through_none` cycles
    /// `−1, 0, …, n−1` — which §6.10.2 (d) (A·R336, CORRECTING §6.10) says is headgear ALONE.
    pub fn wrap(current: i32, count: i32, delta: i32, through_none: bool) -> i32 {
        if count <= 0 {
            return if through_none { -1 } else { 0 };
        }
        let lo = if through_none { -1 } else { 0 };
        let span = count - lo;
        let mut v = current + delta;
        while v < lo {
            v += span;
        }
        while v >= count {
            v -= span;
        }
        v
    }

    /// §6.10: the shade Scrollbar reports **0..1000** and the page converts it
    /// with `× 0.001` clamped to 0..1 — `widgets.md` §4.8's thousandths.
    pub fn shade_from_scrollbar(reported: i32) -> f64 {
        (f64::from(reported) * 0.001).clamp(0.0, 1.0)
    }

    /// §6.10's camera placement, by heritage: `(y, z)`.
    pub fn camera(heritage_group: u32) -> (f32, f32) {
        match heritage_group {
            12 => (-1.85, 1.85),
            13 => (-3.05, 2.75),
            7 => (-0.85, 1.65),
            _ => (-0.55, 1.65),
        }
    }
}

// ---------------------------------------------------------------------------
// §6.11 — the town page
// ---------------------------------------------------------------------------

/// The town page — `gmCGTownPage`, layout `0x2100004A` (§6.11).
pub mod town {
    /// The description Text.
    ///
    /// **This id is not unique in the page's subtree** — the four town Buttons
    /// each carry a child Text with the same `0x10000409`, so a lookup by id
    /// alone finds whichever the walk reaches first. Resolve it as the
    /// description only by taking the one that is *not* inside a Button.
    pub const DESCRIPTION: u32 = 0x1000_0409;
    /// The page's own heading Text, which takes the same four states the page
    /// does.
    pub const HEADING: u32 = 0x1000_0408;

    /// §6.11's four Buttons: `(element, ETown, startArea)`. **`ETown` is
    /// `startArea + 1`** — the page adds one on the way in and subtracts one
    /// on the way out, and it is `startArea` that reaches the wire.
    pub const BUTTONS: [(u32, u32, i32); 4] = [
        (0x1000_040D, 1, 0), // Holtburg
        (0x1000_040F, 2, 1), // Shoushi
        (0x1000_040E, 3, 2), // Yaraq
        (0x1000_040B, 4, 3), // Sanamar (ToD)
    ];

    /// §6.11: the selected Button goes to state 6 and the others to 1.
    pub const STATE_SELECTED: u32 = 6;
    pub const STATE_ENABLED: u32 = 1;

    /// §6.11's four page states, by `startArea`.
    pub fn page_state(start_area: i32) -> Option<u32> {
        Some(match start_area {
            0 => 0x1000_0034, // Holtburg
            3 => 0x1000_0035, // Sanamar
            2 => 0x1000_0036, // Yaraq
            1 => 0x1000_0037, // Shoushi
            _ => return None,
        })
    }

    /// §6.11: Sanamar is gated on Throne of Destiny exactly the way
    /// Viamontian is — without it the page shows the shell's ToD dialog and
    /// re-selects the town the state already holds.
    pub const TOD_GATED: i32 = 3;

    /// §6.11's how-to line, appended after EVERY town description.
    pub const HOW_TO: &str = "ID_CharGen_TownHowTo";

    /// The description key of a start area (§6.11's 4-arm table, indexed by
    /// `ETown − 1`).
    ///
    /// **The fifth start area, `OlthoiLair`, has no Button and no description**
    /// — the record ships five and the page can only express four; index 4 is
    /// reachable only through an Olthoi heritage's own primary list.
    ///
    /// A2.2b left Holtburg out because `ID_CharGen_HoltburgText` does not
    /// resolve; A·R84's table names it `ID_CharGen_HoltText`, which does.
    pub fn description_key(start_area: i32) -> Option<&'static str> {
        Some(match start_area {
            0 => "ID_CharGen_HoltText",
            1 => "ID_CharGen_ShoushiText",
            2 => "ID_CharGen_YaraqText",
            3 => "ID_CharGen_SanamarText",
            _ => return None,
        })
    }

    /// §6.11: **the Text is two strings, not one.** `SetTownString` renders the
    /// description and the how-to, then appends the how-to onto the
    /// description through `sprintf_append(L"\n\n%s\n", howTo)` — so the
    /// description comes first, a blank line, then the how-to, then a newline.
    pub fn town_text(description: &str, how_to: &str) -> String {
        format!("{description}\n\n{how_to}\n")
    }

    /// The **name** key of a start area — these four all resolve, and the
    /// summary page's `Starting Town: ` line reads one.
    pub fn name_key(start_area: i32) -> Option<&'static str> {
        Some(match start_area {
            0 => "ID_CharGen_Holtburg",
            1 => "ID_CharGen_Shoushi",
            2 => "ID_CharGen_Yaraq",
            3 => "ID_CharGen_Sanamar",
            _ => return None,
        })
    }
}

// ---------------------------------------------------------------------------
// §6.12 — the summary page
// ---------------------------------------------------------------------------

/// The summary page — `gmCGSummaryPage`, layout `0x2100004B`
/// (§6.12/§6.12.1).
pub mod summary {
    /// The summary `ListBox` and its Scrollbar.
    pub const LIST: u32 = 0x1000_0400;
    pub const SCROLLBAR: u32 = 0x1000_0401;
    /// The one editable field in the whole wizard.
    pub const NAME: u32 = 0x1000_0402;
    /// The two flag Texts — DAT states rather than code.
    pub const ADMIN: u32 = 0x1000_0403;
    pub const ENVOY: u32 = 0x1000_0494;
    /// The how-to Text and the second (animated) Viewport.
    pub const HOWTO: u32 = 0x1000_0404;
    pub const VIEWPORT: u32 = 0x1000_0406;

    /// §6.12: a name entry commits only if its buffer length is at most
    /// `0x21` — **a length that includes the terminator, so 32 characters**.
    /// A longer entry is reverted to the stored name and refused with
    /// `ID_CharGen_NameTooLong`.
    pub const NAME_MAX_CHARS: usize = 32;

    /// §6.12.2: the key `gmCGSummaryPage::Update` seeds the name field from —
    /// an ASCII literal in both images, hashed at the call site, in table enum
    /// `0x10000002` = STRING_TABLE `0x23000002`.
    ///
    /// The table stores it **escaped**, `\[ Name \]`, because `[` and `]` are
    /// marker characters in `dat/stringmeta.md`'s meta-language; the renderer
    /// emits the brackets. **This is the seed §6.4's trim exists for**: `[`,
    /// `]` and space are exactly the characters `[ Name ]` is made of outside
    /// its word, so an untouched field trims to `Name` — which is why the
    /// refusal is keyed on the "a name was entered" latch and not on the
    /// trimmed text being empty. Nothing in the layout seeds it:
    /// `0x10000402` authors no `UICore_Text_entry` in either DAT set, so a
    /// client whose field starts empty is missing this step, not a DAT string.
    pub const NAME_PROMPT_KEY: &str = "ID_CharGen_NamePrompt";

    /// §6.12.2's tail of `Update`, as the two things the field ends up with:
    /// **the text it draws, and whether it is `SelectAll`'d.**
    ///
    /// Step 2 is the latch — `if (m_bNameEntered == false)` — so the seed and
    /// the `SelectAll` (step 5) happen together or not at all, and once the
    /// user types anything `Update` never touches the text again. Answering
    /// both in one function is what keeps a caller from seeding without
    /// selecting, which is what this client did: retail draws `[ Name ]` with
    /// the band over it so **the first keystroke replaces the whole seed**,
    /// and ours drew it plain.
    pub fn name_field(entered: bool, name: &str, prompt: &str) -> (String, bool) {
        if entered {
            (name.to_string(), false)
        } else {
            (prompt.to_string(), true)
        }
    }
    /// Its hash, for a gate that wants to resolve it without hashing.
    pub const NAME_PROMPT_HASH: u32 = 0x03C7_E934;

    /// §6.12.1's three entry templates, in the `ListBox`'s own template order.
    pub const TEMPLATE_LINE: usize = 0;
    pub const TEMPLATE_HEADER: usize = 1;
    pub const TEMPLATE_PAIR: usize = 2;

    /// Template 0's root and its one Text.
    pub const LINE_ROOT: u32 = 0x1000_02F8;
    pub const LINE_TEXT: u32 = 0x1000_02F9;
    /// Template 1's root and its one Text — the yellow one, which is what
    /// makes a header look like one.
    pub const HEADER_ROOT: u32 = 0x1000_02FA;
    pub const HEADER_TEXT: u32 = 0x1000_00FE;
    /// Template 2's root and its label/value pair.
    pub const PAIR_ROOT: u32 = 0x1000_02FB;
    pub const PAIR_LABEL: u32 = 0x1000_02FC;
    pub const PAIR_VALUE: u32 = 0x1000_02FD;

    /// §6.12.1's three colours, ARGB.
    pub const LINE_COLOUR: u32 = 0xFFFF_FFFF;
    pub const HEADER_COLOUR: u32 = 0xFFFF_FF00;
    pub const PAIR_COLOUR: u32 = 0xFFA3_A3A3;

    /// One built row: which template, and what goes in it.
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub enum Row {
        /// Template 0 — one white line, the label followed by the value.
        Line(String),
        /// Template 1 — a yellow header.
        Header(String),
        /// Template 2 — a grey label and a right-aligned value.
        Pair(String, String),
    }

    /// §6.12.1's ten attribute rows, in index order: six attributes, then the
    /// three computed vitals, then Skill Credits. **Ten rows under one header,
    /// not six**, and the labels are compiled English literals, not string
    /// ids — nothing translates them.
    pub const ATTRIBUTE_ROW_LABELS: [&str; 10] = [
        "Strength",
        "Endurance",
        "Coordination",
        "Quickness",
        "Focus",
        "Self",
        "Health",
        "Stamina",
        "Mana",
        "Skill Credits",
    ];

    /// The six ATTRIBUTE ids the first six of those rows read, in the same
    /// order — **Coordination before Quickness**, which is `4, 3`, not `3, 4`.
    pub const ATTRIBUTE_ROW_IDS: [u32; 6] = [1, 2, 4, 3, 5, 6];

    /// §6.12.1's four leading labels, in order.
    pub const HEAD_LABELS: [&str; 4] =
        ["Profession: ", "Gender: ", "Heritage: ", "Starting Town: "];

    /// §6.12.1's `Attributes` header and its four skill-section headers.
    pub const ATTRIBUTES_HEADER: &str = "Attributes";
    pub const SKILL_SECTION_HEADERS: [&str; 4] = [
        "Specialized Skills",
        "Trained Skills",
        "Useable Untrained Skills",
        "Unuseable Untrained Skills",
    ];

    // -- §6.12.2's how-to paragraph ----------------------------------------

    /// §6.12.2: `gmCGSummaryPage::SetHowToText` fills `0x10000404` by
    /// **concatenating three** `0x23000002` strings — head, an example-name
    /// paragraph chosen by heritage and sex, tail — resolved with `InqString`
    /// and appended in that order, then written with one `SetText`.
    ///
    /// The concatenation happens **in code**: a client that binds one
    /// StringInfo to the element is short two thirds of the paragraph, which
    /// is why ours drew an empty box.
    pub const HOWTO_HEAD_KEY: &str = "ID_CharGen_SummaryHowTo";
    pub const HOWTO_HEAD_HASH: u32 = 0x03C0_369F;
    pub const HOWTO_TAIL_KEY: &str = "ID_CharGen_SummaryHowToEnd";
    pub const HOWTO_TAIL_HASH: u32 = 0x036A_0844;

    /// The stem of the middle key, off §6.12.2's **13-entry jump table on
    /// `mHeritageGroup − 1`**. Two pairs of heritages share a jump-table
    /// slot and therefore share a paragraph: **Umbraen (5) and Penumbraen
    /// (10)** both take `Shad`, and **both Olthoi (12, 13)** take `Olthoi`.
    /// So there are 22 keys, not 26.
    ///
    /// `AunT` for the Tumerok is the literal in the binary, not a typo.
    const HOWTO_NAME_STEMS: [&str; 13] = [
        "Alu", "Gharu", "Sho", "Via", "Shad", "Gear", "AunT", "Lug", "Emp", "Shad", "Und",
        "Olthoi", "Olthoi",
    ];

    /// §6.12.2's sex compare, and the only place the client makes it:
    /// `CMP mGender,2` / `JNZ` takes the **male** key, and the fall-through —
    /// `mGender == 2` — the female one. So 2 is female and *everything else*,
    /// not just 1, is male.
    pub const GENDER_FEMALE: u32 = 2;

    /// The middle key for a heritage and a sex, or `None` for a heritage
    /// outside **1..=13** — `LEA EAX,[heritage-1]` / `CMP EAX,0xC` / `JA`
    /// skips the whole selection, and [`howto_text`] then draws the opening
    /// line alone.
    pub fn howto_names_key(heritage: u32, gender: u32) -> Option<String> {
        let stem = HOWTO_NAME_STEMS.get(heritage.checked_sub(1)? as usize)?;
        let sex = if gender == GENDER_FEMALE {
            "Female"
        } else {
            "Male"
        };
        Some(format!("ID_CharGen_{stem}{sex}Names"))
    }

    /// §6.12.2's whole body: resolve the three keys through `lookup` and
    /// append them head, names, tail.
    ///
    /// **The two failure arms are the same arm.** A heritage outside 1..=13
    /// leaves the middle `StringInfo` default-constructed, `InqString` fails,
    /// and the code *branches past the remaining appends* — so a missing
    /// middle paragraph loses the TAIL as well, and the box shows only the
    /// opening line. Modelled here rather than papered over, because the two
    /// obvious wrong readings (skip the middle and keep the tail; draw
    /// nothing at all) are both plausible from §6.12.2's prose alone.
    pub fn howto_text(
        heritage: u32,
        gender: u32,
        lookup: impl Fn(&str) -> Option<String>,
    ) -> String {
        let head = lookup(HOWTO_HEAD_KEY).unwrap_or_default();
        let Some(names) = howto_names_key(heritage, gender).and_then(|k| lookup(&k)) else {
            return head;
        };
        let tail = lookup(HOWTO_TAIL_KEY).unwrap_or_default();
        format!("{head}{names}{tail}")
    }
}

// ---------------------------------------------------------------------------
// The shell as a live object
// ---------------------------------------------------------------------------

/// The creation screen's own state: which page is up, and the shared
/// [`CharGenState`] every page is a view over.
///
/// The state is created by [`Shell::new`], which runs §6.6.1's
/// `RandomizeCharacter` **before any page is built** — so a freshly opened
/// creation screen is always showing a randomized character, never a blank
/// one.
pub struct Shell {
    pub state: CharGenState,
    /// The page that is up. `SetProgressState(ECG_HERTAGE)` runs at the end of
    /// the constructor, so this starts at [`progress::HERITAGE`].
    pub page: u32,
    /// `m_accountHasThroneofDestiny` (§5.5) — the gate on Viamontian and
    /// Sanamar, and the fourth face of §6.6.1's heritage roll.
    pub has_throne_of_destiny: bool,
    /// §6.16's immediate toggle, as it currently stands. `SetProgressState`
    /// overwrites it on the next page change.
    pub middle_tabs_visible: bool,
}

impl Shell {
    /// `gmCharGenMainUI::gmCharGenMainUI` — build the state, randomize the
    /// character, and land on Heritage (§6.1).
    /// `prior` is `CPlayerSystem`'s one `ClientCharGenState` (`ui/frontend.md` §6.6, item
    /// PS1) when an earlier creator session left it — its fields `Reset` does not touch
    /// (`slot`, `name`) carry; `None` constructs it (the ctor's first and only run).
    pub fn new(
        tables: &CharGenTables,
        rng: &mut dyn ac_character::chargen::CharGenRandom,
        has_throne_of_destiny: bool,
        slot: i32,
        prior: Option<CharGenState>,
    ) -> Shell {
        let mut state = prior.unwrap_or_else(|| CharGenState::new(tables, rng));
        state.randomize_character(tables, has_throne_of_destiny, rng);
        state.slot = slot;
        let middle_tabs_visible = !is_olthoi(state.heritage_group);
        Shell {
            state,
            page: progress::HERITAGE,
            has_throne_of_destiny,
            middle_tabs_visible,
        }
    }

    /// The view §6.2's `SetProgressState` leaves, for the page that is up.
    pub fn view(&self) -> ShellView {
        set_progress_state(self.page, Direction::Forward, self.state.heritage_group)
    }

    /// Apply an [`Action::Goto`], returning the page actually landed on.
    pub fn goto(&mut self, requested: u32, dir: Direction) -> u32 {
        let v = set_progress_state(requested, dir, self.state.heritage_group);
        self.page = v.page;
        self.middle_tabs_visible = !is_olthoi(self.state.heritage_group);
        v.page
    }
}

/// §6.6.1's Random arms, one per page — **only the Summary arm is the whole
/// character**, and it sits behind the shell's own warning dialog.
///
/// Town's arm is the one that does *not* use the heritage's primary start-area
/// list: it rolls `0..2` (`0..3` with the expansion) directly.
pub fn do_random(
    shell: &mut Shell,
    tables: &CharGenTables,
    rng: &mut dyn ac_character::chargen::CharGenRandom,
    clothes_mode: bool,
) {
    let tod = shell.has_throne_of_destiny;
    match shell.page {
        progress::HERITAGE => {
            shell.state.randomize_heritage_group(tables, tod, rng);
        }
        // `RandomizeTemplate` applies the template itself (§6.6.1.1); the
        // table's "then `UpdateToDefaultAttributes`" is the page's repaint.
        progress::PROFESSION => shell.state.randomize_template(tables, rng),
        progress::SKILLS => shell.state.randomize_skills(tables, rng),
        // §6.6.1's table (item CG1): `RandomizeAppearance(0)` on the face modes,
        // `RandomizeClothing(1)` on the Clothes mode — one or the other, by the page's mode.
        progress::APPEARANCE => {
            if clothes_mode {
                shell.state.randomize_clothing(tables, rng, true);
            } else {
                shell.state.randomize_appearance(tables, rng);
            }
        }
        progress::TOWN => {
            let n = if tod { 4 } else { 3 };
            shell.state.set_start_area(rng.rand_int(n));
        }
        progress::SUMMARY => shell.state.randomize_character(tables, tod, rng),
        _ => {}
    }
}

// ---------------------------------------------------------------------------
// The page view models
// ---------------------------------------------------------------------------

/// The heritage page's `Update()` (§6.7), as values.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HeritageView {
    /// Every Button's state — unselected but for the chosen one.
    pub buttons: Vec<(u32, u32)>,
    pub backdrop_state: Option<u32>,
    /// The description Text's key, `None` for a heritage §6.7 does not
    /// describe.
    pub description_key: Option<&'static str>,
}

/// §6.7's `Update()`.
pub fn heritage_view(state: &CharGenState) -> HeritageView {
    HeritageView {
        buttons: heritage::BUTTONS
            .iter()
            .map(|(e, h)| {
                (
                    *e,
                    if *h == state.heritage_group {
                        heritage::STATE_SELECTED
                    } else {
                        heritage::STATE_UNSELECTED
                    },
                )
            })
            .collect(),
        backdrop_state: heritage::backdrop_state(state.heritage_group),
        description_key: heritage::description_key(state.heritage_group),
    }
}

/// The profession page's repaint (§6.8), as values.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProfessionView {
    pub buttons: Vec<(u32, u32)>,
    pub host_state: Option<u32>,
    pub description_key: Option<&'static str>,
    /// The four derived Texts, in element order.
    pub credits: i32,
    pub health: i32,
    pub stamina: i32,
    pub mana: i32,
    /// Per row: `(element, ATTRIBUTE id, value, locked)`.
    pub rows: Vec<(u32, u32, i32, bool)>,
}

/// §6.8's repaint. `FitTemplateToCharacter` is re-run by the caller *before*
/// this — the page runs it after every repaint so the profession highlight
/// follows the sliders — and this reads `template_` as it then stands.
pub fn profession_view(state: &CharGenState) -> ProfessionView {
    ProfessionView {
        buttons: profession::BUTTONS
            .iter()
            .map(|(e, t)| {
                (
                    *e,
                    if *t == state.template {
                        profession::STATE_SELECTED
                    } else {
                        profession::STATE_UNSELECTED
                    },
                )
            })
            .collect(),
        host_state: profession::host_state(state.template),
        description_key: profession::description_key(state.template),
        credits: state.remaining_atrb_credits,
        health: state.health(),
        stamina: state.stamina(),
        mana: state.mana(),
        rows: profession::ROWS
            .iter()
            .map(|(e, id)| {
                (
                    *e,
                    *id,
                    state.attribute(*id).unwrap_or(0),
                    state.is_locked(*id),
                )
            })
            .collect(),
    }
}

/// One row of the skills page's list (§6.9).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkillRow {
    pub skill: u32,
    pub name: String,
    pub description: String,
    /// §6.9.2's `strFormula` — filled by `MakeSkillFormula` at the top of
    /// `ShowSkillsText`, from the skill's own `SKILL_TABLE` row.
    pub formula: String,
    pub category: skills::Category,
    pub class: u32,
    /// The two cost Texts, as the state prices them — **not** re-derived from
    /// the heritage override's subtraction (§6.9: "a client should implement
    /// the state's rule … not re-implement the subtraction").
    pub trained_cost: i32,
    pub specialized_cost: i32,
    /// §6.9.1 item 1: `0x10000302` is the skill **SCORE** —
    /// `%d` of `GetSkillScore`, written unconditionally before the class is
    /// even looked at. It is **not** the advancement class and never carries
    /// the word *"Trained"*.
    ///
    /// An `i32` and not an `Option`: §6.9.1.1's three early returns are each a
    /// **0**, and `SetSkillText` prints it. There is no blank cell here — the
    /// blank is the raise-cost column's 999 guard, one child to the right.
    pub score: i32,
    /// Whether the state's own setter would accept a raise from here — which
    /// is §6.9.1's affordability compare, asked of the one code path that
    /// decides it rather than re-derived beside it.
    pub can_raise: bool,
    /// …and a lower. §6.9.1 calls these `bUntrainable` / `bUnspecializable`
    /// depending on the class; they are one question to the same setter.
    pub can_lower: bool,
}

impl SkillRow {
    /// §6.9.1's class table, as the two cost texts the row actually draws.
    ///
    /// | class | `0x10000303` raise cost | `0x10000306` lower gain |
    /// |---|---|---|
    /// | 1 UNTRAINED | `trained`, **guarded** | the literal `0` |
    /// | 2 TRAINED | `specialized − trained`, **guarded** | `trained` |
    /// | 3 SPECIALIZED | the literal `0` (no guard) | `specialized − trained` |
    ///
    /// **Anything else returns without touching the row** — §6.9.1's fourth
    /// arm — so an `Undef` skill keeps whatever the template last drew, which
    /// here is nothing.
    pub fn cost_texts(&self) -> Option<(String, String)> {
        let spec_gain = self.specialized_cost.saturating_sub(self.trained_cost);
        Some(match self.class {
            1 => (skills::cost_text(self.trained_cost), "0".to_string()),
            2 => (
                skills::cost_text(spec_gain),
                skills::cost_text(self.trained_cost),
            ),
            // The SPECIALIZED arm's raise cost is the constant 0 and has NO
            // guard, which is why it is written out rather than routed through
            // `cost_text`.
            3 => ("0".to_string(), skills::cost_text(spec_gain)),
            _ => return None,
        })
    }

    /// The two Buttons' states (§6.9.1). Untrained can never lower and
    /// specialized can never raise, whatever the credits say.
    pub fn button_states(&self) -> Option<(u32, u32)> {
        let on = |b: bool| {
            if b {
                skills::STATE_AVAILABLE
            } else {
                skills::STATE_UNAVAILABLE
            }
        };
        match self.class {
            1 => Some((on(self.can_raise), skills::STATE_UNAVAILABLE)),
            2 => Some((on(self.can_raise), on(self.can_lower))),
            3 => Some((skills::STATE_UNAVAILABLE, on(self.can_lower))),
            _ => None,
        }
    }

    /// The score as §6.9.1 formats it: the wide `L"%d"`, one integer, no word
    /// and no suffix — and **unconditional**. §6.9.1.1's three failure tails
    /// return 0, so an Unuseable Untrained row draws `0` rather than nothing.
    pub fn score_text(&self) -> String {
        self.score.to_string()
    }
}

/// §6.9's list: one row per SKILL_TABLE entry, grouped under the four headers
/// and sorted by name inside each.
///
/// The sort is `wcscmp` on the wide name — an ordinal comparison, which is
/// what `str`'s own `Ord` is.
pub fn skill_rows(state: &CharGenState, tables: &CharGenTables) -> Vec<SkillRow> {
    let mut rows: Vec<SkillRow> = tables
        .skills
        .skills
        .iter()
        .map(|(id, base)| {
            let class = state
                .skill_level(*id)
                .unwrap_or(SkillAdvancementClass::Undef) as u32;
            let trained_cost = state.skill_trained_cost(tables, *id);
            let specialized_cost = state.skill_specialized_cost(tables, *id);
            let credits = state.remaining_skill_credits;
            // §6.9.1's affordability compare, verbatim: untrained pays the
            // trained cost, trained pays the DIFFERENCE, specialized cannot
            // raise at all. An unpriced (-1) cost is not affordable.
            let can_raise = match class {
                1 => trained_cost >= 0 && credits >= trained_cost,
                2 => {
                    specialized_cost >= 0
                        && trained_cost >= 0
                        && credits >= specialized_cost - trained_cost
                }
                _ => false,
            };
            // `ui/frontend.md` §6.9.3 (A·R339, item CG1): `DoSkillRecords`'s two
            // flags — `bUntrainable` = the (heritage-first) trained cost ≠ 0 and
            // `bUnspecializable` = the specialised cost ≠ 0, both meaning "CAN be
            // lowered". A TRAINED row lowers only with the first, a SPECIALIZED
            // row only with the second; a locked row's arrow draws the dim
            // unavailable state (`0x1000001A`), not hidden.
            let can_lower = match class {
                2 => lower_flags(trained_cost, specialized_cost).0,
                3 => lower_flags(trained_cost, specialized_cost).1,
                _ => false,
            };
            SkillRow {
                skill: *id,
                name: base.name_lossy(),
                description: base.description_lossy(),
                formula: skills::skill_formula(&base.formula),
                category: skills::category_of(class, base.min_level),
                class,
                trained_cost,
                specialized_cost,
                score: state.skill_score(tables, *id),
                can_raise,
                can_lower,
            }
        })
        .collect();
    rows.sort_by(|a, b| a.category.cmp(&b.category).then(a.name.cmp(&b.name)));
    rows
}

/// §6.12.1's whole list, top to bottom.
///
/// `heritage_name`, `gender_name`, `profession_name` and `town_name` are the
/// display strings the caller resolves — the four leading lines are a label
/// plus a value, and the labels are the compiled literals of
/// [`summary::HEAD_LABELS`].
pub fn summary_rows(
    state: &CharGenState,
    tables: &CharGenTables,
    profession_name: &str,
    gender_name: &str,
    heritage_name: &str,
    town_name: &str,
) -> Vec<summary::Row> {
    use summary::Row;
    let mut out = Vec::new();
    for (label, value) in
        summary::HEAD_LABELS
            .iter()
            .zip([profession_name, gender_name, heritage_name, town_name])
    {
        out.push(Row::Line(format!("{label}{value}")));
    }
    out.push(Row::Header(summary::ATTRIBUTES_HEADER.to_string()));
    let derived = [state.health(), state.stamina(), state.mana()];
    for (i, label) in summary::ATTRIBUTE_ROW_LABELS.iter().enumerate() {
        let value = match i {
            0..=5 => state.attribute(summary::ATTRIBUTE_ROW_IDS[i]).unwrap_or(0),
            6..=8 => derived[i - 6],
            _ => state.remaining_skill_credits,
        };
        out.push(Row::Pair(label.to_string(), value.to_string()));
    }
    let rows = skill_rows(state, tables);
    for (i, header) in summary::SKILL_SECTION_HEADERS.iter().enumerate() {
        out.push(Row::Header(header.to_string()));
        let want = skills::Category::ALL[i];
        for r in rows.iter().filter(|r| r.category == want) {
            // The value column takes an integer and the label takes text
            // (§6.12.1). The integer is the skill's SCORE — the same
            // `GetSkillScore` number §6.9.1 puts in the skills page's
            // `0x10000303`, which is what makes retail's rows read
            // `Arcane Lore 38` and `Jump 105`. This used to be left empty
            // because §6.12 does not name it; §6.9.1 names the function, and
            // the two pages show one character's one skill.
            out.push(summary::Row::Pair(r.name.clone(), r.score_text()));
        }
    }
    out
}

/// The display name of a heritage, as the CHAR_GEN record carries it (§6.7:
/// "the same names the CHAR_GEN record carries for keys 1..13").
pub fn heritage_name(chargen: &CharGenData, heritage_group: u32) -> String {
    chargen
        .heritage(heritage_group)
        .map(|h| ac_types::cp1252::decode(trim_nul(&h.name)).into_owned())
        .unwrap_or_default()
}

/// The display name of a template, from the same record — in index order
/// *Adventurer, Bow Hunter, Swashbuckler, Life Caster, War Mage, Wayfarer,
/// Soldier*, which is §6.8's independent confirmation that retail's "Custom"
/// is the DAT's "Adventurer".
///
/// **This is the DAT's name and is NOT what the screen shows for template 0.**
/// §6.8's profession Button is labelled *Custom* and §6.12's summary reads
/// *Custom* beside it; the DAT's *Adventurer* is the same row under its
/// stored name. Callers that put a template name in front of the player go
/// through [`template_display_name`].
pub fn template_name(chargen: &CharGenData, heritage_group: u32, template: i32) -> String {
    if template < 0 {
        return String::new();
    }
    chargen
        .heritage(heritage_group)
        .and_then(|h| h.templates.get(template as usize))
        .map(|t| ac_types::cp1252::decode(trim_nul(&t.name)).into_owned())
        .unwrap_or_default()
}

/// The name of a template **as the screen shows it** (§6.8): template 0 is
/// *Custom*, and every other index is the CHAR_GEN record's own name.
///
/// The summary page read the DAT name and so printed *Adventurer* where
/// retail prints *Custom* — the two are one row, and §6.8 says so outright:
/// "retail's 'Custom' is the DAT's 'Adventurer'". The profession page never
/// had the bug because its seven Buttons carry their labels in the layout.
pub fn template_display_name(chargen: &CharGenData, heritage_group: u32, template: i32) -> String {
    if template == 0 {
        return profession::CUSTOM_LABEL.to_string();
    }
    template_name(chargen, heritage_group, template)
}

/// The display name of a start area, from the same record.
pub fn start_area_name(chargen: &CharGenData, start_area: i32) -> String {
    if start_area < 0 {
        return String::new();
    }
    chargen
        .start_areas
        .get(start_area as usize)
        .map(|s| ac_types::cp1252::decode(trim_nul(&s.name)).into_owned())
        .unwrap_or_default()
}

/// The display name of a gender, from the `(heritage, gender)` record.
pub fn gender_name(chargen: &CharGenData, heritage_group: u32, gender: u32) -> String {
    chargen
        .heritage(heritage_group)
        .and_then(|h| h.genders.get(gender))
        .map(|s| ac_types::cp1252::decode(trim_nul(&s.name)).into_owned())
        .unwrap_or_default()
}

fn trim_nul(b: &[u8]) -> &[u8] {
    match b.iter().position(|&x| x == 0) {
        Some(i) => &b[..i],
        None => b,
    }
}

// ---------------------------------------------------------------------------
// The list shapes, and the one read-through source both the screen and the
// gate bind through
// ---------------------------------------------------------------------------

/// One line of the skills page's `ListBox` (§6.9): the list is the four
/// category headers with their rows under them, so a line is one or the other
/// and its `entry_templates` index follows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SkillLine {
    /// Entry template **0** — a category header.
    Header(skills::Category),
    /// Entry template **1** — a skill row.
    Skill(SkillRow),
}

impl SkillLine {
    /// The `AddItemFromTemplateList` index this line is cloned from.
    pub fn template(&self) -> usize {
        match self {
            SkillLine::Header(_) => 0,
            SkillLine::Skill(_) => 1,
        }
    }
}

/// §6.9.1 part 4 **step 0** (A·R104): seed each SKILL row's state as the page
/// adds it — and nothing else's.
///
/// **This is a PAGE behaviour, not a ListBox one**, and the distinction is the
/// whole point of the correction. A generic per-row seed inside
/// `UIElement_ListBox` would be wrong twice over: it would ink the four section
/// headers as well, and every other list in the game seeds its rows its own way
/// (`panels.md` §6.2.2's `UpdateSelection`, for one). The engine's
/// `AddItemFromTemplateList`, both `AddItem` overloads and `InsertItem` push
/// **no** state at all — `CALL [reg+0x9C]` count is 0 in every one of them, in
/// both images. This function is what replaced `ac_ui::tree::UiManager::
/// listbox_seed_item_states`, the past-the-spec stand-in the client invented
/// while §6.9.1 still called state 1 the row Text's `default_state`.
///
/// Call it **before** the selection is pushed: retail seeds at add time and
/// selects afterwards, so seeding last would overwrite the selected row's
/// state 6 with 1.
///
/// `rows` are `listbox_set_items_from`'s own return, so they pair positionally
/// with `lines` — the same pairing the caller uses for the skill-id attribute.
pub fn seed_skill_row_states(
    mgr: &mut ac_ui::tree::UiManager,
    rows: &[usize],
    lines: &[SkillLine],
) {
    for (&row, line) in rows.iter().zip(lines) {
        if matches!(line, SkillLine::Skill(_)) {
            mgr.set_state(row, skills::ROW_SEED_STATE);
        }
    }
}

/// §6.9's list, top to bottom: each of the four headers followed by the rows
/// that sort under it. `UpdateSkillEntry` re-inserts a moved row under its new
/// header in name order, which is the same list this rebuilds.
pub fn skill_lines(state: &CharGenState, tables: &CharGenTables) -> Vec<SkillLine> {
    let rows = skill_rows(state, tables);
    let mut out = Vec::with_capacity(rows.len() + 4);
    for c in skills::Category::ALL {
        out.push(SkillLine::Header(c));
        for r in rows.iter().filter(|r| r.category == c) {
            out.push(SkillLine::Skill(r.clone()));
        }
    }
    out
}

/// The read-through source every creation page binds through
/// (`ac_ui::binding::Bindings`).
///
/// It holds resolved *strings*, not state: the page views above decide what
/// each element says and this only answers the draw walk. Both `acre` and
/// the `chargen-pages` gate build one, so the gate reads the same values the
/// screen draws rather than a second spelling of them.
#[derive(Debug, Default, Clone)]
pub struct PageBindings {
    /// element id → text.
    texts: std::collections::HashMap<u32, String>,
    /// element id → coloured RUNS. §6.7.2's heritage description is the only
    /// user on this screen: its five fragments carry two different
    /// `UICore_Text_font_colors` INDICES, which a single string cannot express.
    /// A `Some` answer here wins over [`PageBindings::texts`] for that element.
    spans: std::collections::HashMap<u32, Vec<ac_ui::binding::TextSpan>>,
    /// (list host, row index, element id) → text.
    scoped: std::collections::HashMap<(u32, usize, u32), String>,
}

impl PageBindings {
    pub fn new() -> PageBindings {
        PageBindings::default()
    }

    pub fn set(&mut self, element_id: u32, text: impl Into<String>) {
        self.texts.insert(element_id, text.into());
    }

    /// Bind an element as coloured runs (§6.7.2). Each span's `color` is a
    /// **`UICore_Text_font_colors` index**, resolved against the element's own
    /// authored array at draw time — never a packed colour.
    pub fn set_spans(&mut self, element_id: u32, spans: Vec<ac_ui::binding::TextSpan>) {
        self.spans.insert(element_id, spans);
    }

    /// The runs a given element will draw, for a gate that wants the indices
    /// without composing pixels.
    pub fn get_spans(&self, element_id: u32) -> Option<&[ac_ui::binding::TextSpan]> {
        self.spans.get(&element_id).map(Vec::as_slice)
    }

    pub fn set_in(&mut self, host: u32, index: usize, element_id: u32, text: impl Into<String>) {
        self.scoped.insert((host, index, element_id), text.into());
    }

    /// What a given element will draw, for a gate that wants the value
    /// without composing pixels.
    pub fn get(&self, element_id: u32) -> Option<&str> {
        self.texts.get(&element_id).map(String::as_str)
    }

    pub fn get_in(&self, host: u32, index: usize, element_id: u32) -> Option<&str> {
        self.scoped
            .get(&(host, index, element_id))
            .map(String::as_str)
    }

    /// Write every text this page binds into the tree (item DD1 stage 2): a flat id to
    /// every element carrying it, a span list likewise, a scoped `(list, row, id)` to that
    /// row clone's element — each through the marking setters. An element `old` wrote
    /// and this one does not gets its written text taken away (the authored one shows),
    /// which is what "nothing bound" drew.
    pub fn write_into(&self, old: &PageBindings, mgr: &mut ac_ui::tree::UiManager, entry: u32) {
        use crate::panels::held::{self, Held};
        let mut w = Vec::new();
        for (id, t) in &self.texts {
            held::each_all(mgr, *id, Held::Text(Some(t.clone())), &mut w);
        }
        for id in old.texts.keys().filter(|id| !self.texts.contains_key(id)) {
            held::each_all(mgr, *id, Held::Text(None), &mut w);
        }
        for (id, s) in &self.spans {
            held::each_all(mgr, *id, Held::Spans(Some(s.clone())), &mut w);
        }
        for id in old.spans.keys().filter(|id| !self.spans.contains_key(id)) {
            held::each_all(mgr, *id, Held::Spans(None), &mut w);
        }
        // A ListBox host scopes its row `index`; one of the five §6.8.2 LABEL hosts is no
        // list, and scopes its own subtree at index 0 ([`SCOPES`]). Without that arm every
        // label host's value — Attribute Credits, Health, Stamina, Mana and the skills page's
        // Available Skill Credits — was never written (item CG1).
        let row_of = |mgr: &ac_ui::tree::UiManager, host: u32, index: usize| {
            mgr.find_all(host)
                .into_iter()
                .filter_map(|l| {
                    if mgr.elements[l].widget == ac_ui::tree::Widget::ListBox {
                        mgr.list_items(l).get(index).copied()
                    } else {
                        (index == 0).then_some(l)
                    }
                })
                .collect::<Vec<usize>>()
        };
        for ((host, index, id), t) in &self.scoped {
            for r in row_of(mgr, *host, *index) {
                held::each(mgr, r, *id, Held::Text(Some(t.clone())), &mut w);
            }
        }
        for (host, index, id) in old.scoped.keys().filter(|k| !self.scoped.contains_key(k)) {
            for r in row_of(mgr, *host, *index) {
                held::each(mgr, r, *id, Held::Text(None), &mut w);
            }
        }
        held::apply(mgr, entry, w);
    }

    /// Bind §6.12.1's whole summary list — one call, because the row shapes
    /// and the element ids belong together.
    pub fn bind_summary(&mut self, rows: &[summary::Row]) {
        for (i, r) in rows.iter().enumerate() {
            match r {
                summary::Row::Line(t) => self.set_in(summary::LIST, i, summary::LINE_TEXT, t),
                summary::Row::Header(t) => self.set_in(summary::LIST, i, summary::HEADER_TEXT, t),
                summary::Row::Pair(l, v) => {
                    self.set_in(summary::LIST, i, summary::PAIR_LABEL, l);
                    self.set_in(summary::LIST, i, summary::PAIR_VALUE, v);
                }
            }
        }
    }

    /// Bind §6.9's list — the four headers and every skill row's five texts.
    /// `lookup` resolves a header's key in STRING_TABLE `0x23000002`.
    pub fn bind_skills(&mut self, lines: &[SkillLine], lookup: impl Fn(&str) -> String) {
        for (i, l) in lines.iter().enumerate() {
            match l {
                SkillLine::Header(c) => {
                    self.set_in(skills::LIST, i, skills::HEADER_TEXT, lookup(c.key()))
                }
                SkillLine::Skill(r) => {
                    self.set_in(skills::LIST, i, skills::ROW_NAME, &r.name);
                    // §6.9.1 item 1: the SCORE, `%d`, unconditionally and
                    // before the class is even looked at. This used to be the
                    // advancement class's WORD, which is what put "Trained" in
                    // retail's *Skill Level* column.
                    self.set_in(skills::LIST, i, skills::ROW_SCORE, r.score_text());
                    // …and the two cost cells, which are class-dependent and
                    // are NOT "the trained cost" and "the specialized cost".
                    // §6.9.1's fourth arm — any other class — returns without
                    // touching the row, so nothing is bound and the template's
                    // own emptiness stands.
                    if let Some((raise, gain)) = r.cost_texts() {
                        self.set_in(skills::LIST, i, skills::ROW_RAISE_COST, raise);
                        self.set_in(skills::LIST, i, skills::ROW_LOWER_GAIN, gain);
                    }
                }
            }
        }
    }
}

// `class_word` is gone. §6.9.1: `0x10000302` is the skill SCORE and never the
// advancement class's word — §6.9's own earlier wording ("the training level")
// was wrong and "invited exactly that", which is what this client did. The
// four words have no other reader on this screen, so they are deleted rather
// than left as an unused temptation. The cost guard moved to
// `skills::cost_text`, where §6.9.1's 999 sentinel lives beside it.

impl ac_ui::binding::Bindings for PageBindings {
    fn meter(&self, _element_id: u32) -> Option<ac_ui::MeterValue> {
        None
    }

    fn text(&self, element_id: u32) -> Option<String> {
        self.texts.get(&element_id).cloned()
    }

    fn text_indexed(&self, element_id: u32) -> Option<Vec<ac_ui::binding::TextSpan>> {
        self.spans.get(&element_id).cloned()
    }

    fn text_in(&self, scope: ac_ui::Scope, element_id: u32) -> Option<String> {
        self.scoped
            .get(&(scope.host, scope.index, element_id))
            .cloned()
    }
}

/// Retail's `SetText` on a creation Text, as the DAT's own mechanism: an
/// **instance `UICore_Text_entry`** carrying a literal.
///
/// This is how the two shared-id Texts on this screen are written — §6.8's six
/// attribute rows all clone one base, so their value Texts are six tree
/// elements with the ONE id `0x100002EF`, and §6.11's description shares
/// `0x10000409` with a label inside every town Button. An element-id binding
/// cannot tell any of them apart; an instance property is per element and
/// cannot be confused. `panels.md`'s option checkboxes take the same route for
/// the same reason.
///
/// `entry` is `UICore_Text_entry`'s name id. Any entry this function wrote
/// before is replaced, so a repaint does not grow the property list.
pub fn set_text_literal(mgr: &mut ac_ui::tree::UiManager, idx: usize, entry: u32, text: &str) {
    let si = ac_dat::uilayout::StringInfo {
        override_byte: 0,
        literal: Some(text.encode_utf16().collect()),
        string_id: 0,
        table_id: 0,
        debug: None,
        variables: ac_dat::uilayout::IHash {
            bucket_index: 0,
            entries: Vec::new(),
        },
    };
    mgr.set_prop_marked(idx, entry, ac_dat::uilayout::PropValue::StringInfo(si));
}

/// The same, pointing at a STRING_TABLE entry by key rather than carrying a
/// literal — which is what the DAT paragraphs are.
pub fn set_text_from_table(
    mgr: &mut ac_ui::tree::UiManager,
    idx: usize,
    entry: u32,
    table: u32,
    key: &str,
) {
    let si = ac_dat::uilayout::StringInfo {
        override_byte: 0,
        literal: None,
        string_id: ac_dat::stringtable::compute_str_hash(key.as_bytes()),
        table_id: table,
        debug: None,
        variables: ac_dat::uilayout::IHash {
            bucket_index: 0,
            entries: Vec::new(),
        },
    };
    mgr.set_prop_marked(idx, entry, ac_dat::uilayout::PropValue::StringInfo(si));
}

/// The two `ListBox` hosts a creation compose has to declare as draw scopes
/// (`ac_ui::binding::Scope`), so a cloned row's Texts reach
/// [`PageBindings::text_in`] rather than the element-id map.
/// Element ids that open a binding [`ac_ui::Scope`] for their subtree.
///
/// The two lists scope their rows by index; the five label hosts (§6.8.2)
/// scope at index 0 and are here because **three of them share one value-child
/// id** — `0x100002F3` is Health's, Stamina's, Mana's *and* the skills page's
/// credits child. Bound by element id they would collide; bound under the
/// host they cannot.
pub const SCOPES: [u32; 7] = [
    skills::LIST,
    summary::LIST,
    profession::CREDITS,
    profession::HEALTH,
    profession::STAMINA,
    profession::MANA,
    skills::CREDITS_HOST,
];

// ---------------------------------------------------------------------------
// Input — what a click on a page does to the shared state
// ---------------------------------------------------------------------------

/// The CRT's own `rand()` — `seed = seed * 214013 + 2531011; (seed >> 16) &
/// 0x7FFF` — because §6.6.1.1 says every roll on this screen is that function
/// and the four derived forms `CharGenRandom` already builds on it.
///
/// `RollDice(low, high)` is **DERIVED (SILENT)**: §6.6.1 gives its signature
/// and that it is inclusive at both ends, not its body. The modulo below is
/// the obvious reading; it can only differ from retail in the *distribution*
/// of a heritage or gender roll, which no gate can see (§6.6.1.1: "two clients
/// never roll alike and no gate can compare a roll").
pub struct CrtRandom(u32);

impl CrtRandom {
    pub fn new(seed: u32) -> CrtRandom {
        CrtRandom(seed)
    }

    /// Seeded from the wall clock, the way a process seeds `srand` once.
    pub fn from_clock() -> CrtRandom {
        let n = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos() as u32)
            .unwrap_or(1);
        CrtRandom(n)
    }
}

impl ac_character::chargen::CharGenRandom for CrtRandom {
    fn rand(&mut self) -> i32 {
        self.0 = self.0.wrapping_mul(214_013).wrapping_add(2_531_011);
        ((self.0 >> 16) & 0x7FFF) as i32
    }
    fn roll_dice(&mut self, low: u32, high: u32) -> u32 {
        if high <= low {
            return low;
        }
        low + (self.rand() as u32) % (high - low + 1)
    }
}

/// What a page click asks the shell for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PagePress {
    /// The element belongs to no page arm this screen implements.
    None,
    /// The state changed; repaint.
    Repaint,
    /// The click needs Throne of Destiny and the account has not got it — the
    /// page opens **the shell's** ToD warning dialog and changes *nothing*
    /// (§6.7 for Viamontian, §6.11 for Sanamar).
    ThroneOfDestiny,
}

/// §6.7's and §6.11's button arms, and §6.10's gender/mode buttons — every
/// page press that is a plain "set this and repaint".
///
/// The skills page's raise/lower and the profession page's rows need a row
/// identity the tree carries, so they are their own entry points below.
pub fn page_press(
    shell: &mut Shell,
    tables: &CharGenTables,
    rng: &mut dyn ac_character::chargen::CharGenRandom,
    element_id: u32,
) -> PagePress {
    match shell.page {
        progress::HERITAGE => {
            let Some((_, h)) = heritage::BUTTONS.iter().find(|(e, _)| *e == element_id) else {
                return PagePress::None;
            };
            // §6.7: Viamontian alone is gated here, and a refusal changes
            // NOTHING — not even the selection.
            if *h == heritage::TOD_GATED && !shell.has_throne_of_destiny {
                return PagePress::ThroneOfDestiny;
            }
            shell.state.set_heritage_group(tables, *h, rng);
            // §6.16: the click also reaches the shell, which moves the three
            // middle tabs immediately — except from Lugian, which reaches
            // neither block and leaves them as they were.
            if let Some(show) = heritage_tab_toggle(element_id) {
                shell.middle_tabs_visible = show;
            }
            PagePress::Repaint
        }
        progress::PROFESSION => {
            let Some((_, t)) = profession::BUTTONS.iter().find(|(e, _)| *e == element_id) else {
                return PagePress::None;
            };
            // §6.8: `SetTemplate(index)` then re-apply — clear locks →
            // `FitTemplateToCharacter` → repaint. `ApplyTemplate` is what
            // clears the locks and writes the six attributes.
            shell.state.set_template(*t);
            shell.state.apply_template(tables);
            shell.state.fit_template_to_character(tables);
            PagePress::Repaint
        }
        progress::APPEARANCE => {
            let g = match element_id {
                appearance::GENDER_MALE => 1,
                appearance::GENDER_FEMALE => 2,
                _ => return PagePress::None,
            };
            shell.state.set_gender(tables, g);
            PagePress::Repaint
        }
        progress::TOWN => {
            let Some((_, _, a)) = town::BUTTONS.iter().find(|(e, _, _)| *e == element_id) else {
                return PagePress::None;
            };
            // §6.11: Sanamar is gated exactly the way Viamontian is — the page
            // shows the dialog and re-selects the town the state already holds.
            if *a == town::TOD_GATED && !shell.has_throne_of_destiny {
                return PagePress::ThroneOfDestiny;
            }
            shell.state.set_start_area(*a);
            PagePress::Repaint
        }
        _ => PagePress::None,
    }
}

/// §6.8's one commit helper: **refuse to spend more than
/// `GetAbsRemainingCredits` allows**, write through the matching setter **with
/// balancing on**, and repaint.
///
/// The ceiling is `current + GetAbsRemainingCredits(id)` — §6.6.2 defines that
/// as "how far attribute *k* may rise" — intersected with the value Text's own
/// 10..100 clamp. **DERIVED (SILENT):** §6.8 says the helper "refuses to spend
/// more than `GetAbsRemainingCredits` allows" without saying whether it clamps
/// or drops the edit; clamping is what makes the slider stop at the budget
/// rather than snap back, which is what retail's slider does.
pub fn commit_attribute(state: &mut CharGenState, id: u32, value: i32) -> bool {
    let Some(current) = state.attribute(id) else {
        return false;
    };
    let ceiling = current.saturating_add(state.abs_remaining_credits(id));
    let v = value.clamp(profession::VALUE_MIN, profession::VALUE_MAX.min(ceiling));
    state.set_attribute(id, v, true)
}

/// §6.8's padlock: toggle, and the padlock and the Scrollbar follow.
pub fn toggle_lock(state: &mut CharGenState, id: u32) {
    let was = state.is_locked(id);
    state.set_locked(id, !was);
}

/// §6.9's raise and lower, through the state's own `SetSkillLevel` — which
/// refunds the current class's price, charges the new one's, and **writes only
/// if the balance stays ≥ 0**. That refusal is the whole of the "if the
/// remaining credits cover it" test, so the page must not re-implement it.
///
/// Returns whether anything moved.
pub fn raise_skill(state: &mut CharGenState, tables: &CharGenTables, skill: u32) -> bool {
    let Some(class) = state.skill_level(skill) else {
        return false;
    };
    let next = match class as u32 {
        1 => SkillAdvancementClass::Trained,
        2 => SkillAdvancementClass::Specialized,
        _ => return false,
    };
    state.set_skill_level(tables, skill, next)
}

/// `ui/frontend.md` §6.9.3 item 1: the row's `(bUntrainable, bUnspecializable)` — true means
/// the row CAN be lowered from Trained / from Specialized. Both come from the costs the row
/// carries, which are heritage-first (§6.9's override): a trained cost of 0 locks it Trained
/// (Arcane Lore, Magic Defense, Jump, Run, Loyalty, Salvaging on retail data).
pub fn lower_flags(trained_cost: i32, specialized_cost: i32) -> (bool, bool) {
    (trained_cost != 0, specialized_cost != 0)
}

/// `gmCGSkillsPage::DecreaseSkillLevel` (§6.9.3 item 3): a SPECIALIZED row steps to Trained
/// only if `bUnspecializable`, a TRAINED row to Untrained only if `bUntrainable`; anything else
/// changes nothing — no credits move, no dialog, no text (the click still selects the row,
/// and the caller's repaint rewrites every row and the meter to what they were).
pub fn lower_skill(state: &mut CharGenState, tables: &CharGenTables, skill: u32) -> bool {
    let Some(class) = state.skill_level(skill) else {
        return false;
    };
    let (untrainable, unspecializable) = lower_flags(
        state.skill_trained_cost(tables, skill),
        state.skill_specialized_cost(tables, skill),
    );
    let next = match class as u32 {
        3 if unspecializable => SkillAdvancementClass::Trained,
        2 if untrainable => SkillAdvancementClass::Untrained,
        _ => return false,
    };
    state.set_skill_level(tables, skill, next)
}

/// §6.10's spinner arrows: step one of the nine rows by ±1, wrapping the way
/// [`appearance::wrap`] does — modular, and **through −1 for the four
/// clothing rows**, where −1 is "none".
///
/// The choice count comes straight from the `(heritage, gender)` record, so it
/// is per heritage and per gender and a client must not hard-code it.
pub fn spin_part(state: &mut CharGenState, tables: &CharGenTables, part: u32, delta: i32) -> bool {
    let Some(h) = tables.chargen.heritage(state.heritage_group) else {
        return false;
    };
    let Some(sex) = h.genders.get(state.gender) else {
        return false;
    };
    let (count, current): (i32, i32) = match part {
        1 => (sex.hair_styles.len() as i32, state.hair_style),
        2 => (sex.eye_strips.len() as i32, state.eyes_strip),
        3 => (sex.nose_strips.len() as i32, state.nose_strip),
        4 => (sex.mouth_strips.len() as i32, state.mouth_strip),
        // §6.10: "skin's shade is the only thing its row changes".
        5 => return false,
        6 => (sex.headgear.len() as i32, state.headgear_style),
        7 => (sex.shirts.len() as i32, state.shirt_style),
        8 => (sex.pants.len() as i32, state.trousers_style),
        9 => (sex.footwear.len() as i32, state.footwear_style),
        _ => return false,
    };
    // §6.10.2 (d) (A·R336, item CG2): ONLY headgear wraps through −1 ("none"); shirt, trousers
    // and footwear wrap 0..n−1 like the face rows. `delta` 0 is (b) 1's row click: the current
    // choice clamped into range without stepping — ≥ n → 0, < 0 → n−1, headgear keeps −1.
    let none = part == 6;
    let v = if delta == 0 {
        if current >= count {
            0
        } else if current < 0 && !(none && current == -1) {
            count - 1
        } else {
            current
        }
    } else {
        appearance::wrap(current, count, delta, none)
    };
    match part {
        1 => state.hair_style = v,
        2 => state.eyes_strip = v,
        3 => state.nose_strip = v,
        4 => state.mouth_strip = v,
        6 => state.set_headgear_style(tables, v),
        7 => state.set_shirt_style(tables, v),
        8 => state.set_trousers_style(tables, v),
        9 => state.set_footwear_style(tables, v),
        _ => return false,
    }
    true
}

/// §6.10.1's `SetShade` jump table: **nine cases, seven distinct arms**. Nose,
/// mouth and skin share ONE arm — all three face rows write the same skin
/// shade, so moving the slider on the nose row changes the skin — and the eyes
/// row routes to the default and stores nothing.
pub fn set_shade(state: &mut CharGenState, part: u32, shade: f64) -> bool {
    match part {
        1 => state.hair_shade = shade,
        // EParts 2 — the eyes — has no shade at all.
        2 => return false,
        3..=5 => state.skin_shade = shade,
        6 => state.headgear_shade = shade,
        7 => state.shirt_shade = shade,
        8 => state.trousers_shade = shade,
        9 => state.footwear_shade = shade,
        _ => return false,
    }
    true
}

#[cfg(test)]
mod tests;

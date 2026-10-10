//! The selection screen's name indicator FOLLOWS the selected row.
//!
//! `ui/frontend.md` §5.3 step 8 picks a row and §5.2's message-4 arm moves the
//! highlight to the row that was clicked: the row entered takes state 6 (the
//! gold plate, §5.1.1) and the row left goes back to state 1, which the strips
//! do not author and so falls to the DID-0 base and wipes the plate.
//!
//! Reported 2026-09-10 21:50: *the indicator does not follow the selected
//! character; after exiting to character select it shows on the name once,
//! then re-selecting any other name stops it indicating at all.* Worked at
//! A2's close (`204e600`). The `charselect-art` gate could not see it because
//! its [P2] check calls `set_state` on a row by hand — this drives the SAME
//! path the shell does: the real mouse dispatcher, the rollover look, and the
//! three `Frontend::handle_notices` arms a click on a row goes through
//! (`Enter`/`Leave` → `Mouse::button_mouse_over`, `Click` → `row_of` → `select_row`).
//!
//! Needs the real interface DAT; with `$AC_INSTALL` unset it skips.

use ac_proto::inbound::{CharacterIdentity, CharacterSet};
use ac_proto::wire::PString;
use ac_types::ObjectId;
use ac_ui::draw::{build_draw_list, DrawCtx, TextProps};
use ac_ui::input::{Button, Mouse, Notice, Timing};
use ac_ui::tree::{ListBoxMessage, UiManager};
use acre::charselect;
use acre::display::PREWORLD;
use acre::play::frontend::{CharManagement, CharManagementBindings};
use acre::play::hud::{punched, UiEnv};

fn load() -> Option<UiEnv> {
    let install = std::env::var("AC_INSTALL").ok()?;
    let mut ui = UiEnv::open(std::path::Path::new(&install)).ok()?;
    // The pre-world screens compose at the presented size (§3.2.1).
    ui.display = PREWORLD;
    Some(ui)
}

fn character(gid: u32, name: &str) -> CharacterIdentity {
    CharacterIdentity {
        gid: ObjectId(gid),
        name: PString::new(name),
        seconds_greyed_out: 0,
    }
}

fn three() -> CharacterSet {
    CharacterSet {
        status: 0,
        characters: vec![
            character(0x5000_0001, "Alder"),
            character(0x5000_0002, "Brann"),
            character(0x5000_0003, "Ceryn"),
        ],
        deleted: Vec::new(),
        num_allowed: 11,
        account: PString::new("probe"),
        use_turbine_chat: 0,
        has_throne_of_destiny: 0,
    }
}

/// The three `Frontend` fields a click on the list touches, and the arms of
/// `Frontend::handle_notices` that touch them — written out here line for
/// line so the test exercises the shell's routing and not a stand-in.
struct Shell {
    ui: UiEnv,
    screen: CharManagement,
    mouse: Mouse,
    /// `UIPersistantData::m_iidSelectedAvatar` (§4).
    selected_avatar: Option<ObjectId>,
    now_ms: u64,
}

impl Shell {
    fn build(ui: UiEnv) -> Shell {
        let screen = CharManagement::build(&ui, PREWORLD).expect("charactermanagement");
        Shell {
            ui,
            screen,
            mouse: Mouse::new(Timing::default()),
            selected_avatar: None,
            now_ms: 0,
        }
    }

    /// `Frontend::update_char_management`'s rebuild arm.
    fn show(&mut self, set: &CharacterSet) {
        let remembered = self.selected_avatar;
        self.screen.rebuild(&self.ui, set, remembered);
        self.selected_avatar = self.screen.list.selected_gid();
    }

    /// §3.2 steps 1 and 2 as `Frontend::tick_flow` does them on the way back
    /// to CHARACTERMANAGEMENT: the screen is DESTROYED and rebuilt, the mouse
    /// is fresh.
    fn exit_to_select(&mut self, set: &CharacterSet) {
        self.screen = CharManagement::build(&self.ui, PREWORLD).expect("charactermanagement");
        self.mouse = Mouse::new(Timing::default());
        self.show(set);
    }

    /// `Frontend::handle_notices`, the three arms a row press reaches.
    fn handle(&mut self, notices: Vec<Notice>) {
        for n in notices {
            match n {
                // Item WG1 — `MouseOverTop`: the over bit, then `UpdateState_`.
                Notice::Enter { element } => {
                    self.mouse
                        .button_mouse_over(&mut self.screen.mgr, element, true)
                }
                Notice::Leave { element } => {
                    self.mouse
                        .button_mouse_over(&mut self.screen.mgr, element, false)
                }
                // `Frontend::frontend_listbox_press` (`framework.md` §3.12.5.1, item LISTSEL1):
                // the list's own `click_select` press selects the row NOW — message 4 is the
                // screen's `select_row` arm (`frontend.md` §5.2); a release selects nothing.
                Notice::Down { element, action } => {
                    let Some(wp) = self.ui.wprops else { continue };
                    let at = self.mouse.cursor;
                    let Some(p) = self.screen.mgr.listbox_press(&wp, element, at, action) else {
                        continue;
                    };
                    if !p.messages.contains(&ListBoxMessage::SelectionChanged) {
                        continue;
                    }
                    // `Frontend::select_row`.
                    if let Some(gid) = self.screen.list.select_row(p.index) {
                        self.screen.highlight(gid);
                        self.screen.apply_buttons();
                        self.selected_avatar = Some(gid);
                    }
                }
                _ => {}
            }
        }
    }

    fn moved(&mut self, x: i32, y: i32) {
        let surfaces = &self.ui.surfaces;
        let punch = |m: &UiManager, i: usize, lx: i32, ly: i32| punched(surfaces, m, i, lx, ly);
        let n = self.mouse.moved(
            &mut self.screen.mgr,
            self.screen.root,
            x,
            y,
            false,
            &self.ui.input,
            &punch,
        );
        self.handle(n);
    }

    /// `Frontend::synth_click` without the dialog layer (none is open here).
    fn click(&mut self, x: i32, y: i32) {
        self.moved(x, y);
        self.now_ms += 700;
        let surfaces = &self.ui.surfaces;
        let punch = |m: &UiManager, i: usize, lx: i32, ly: i32| punched(surfaces, m, i, lx, ly);
        let n = self.mouse.press(
            &mut self.screen.mgr,
            self.screen.root,
            Button::Left,
            self.now_ms,
            &self.ui.input,
            &punch,
        );
        self.handle(n);
        self.now_ms += 40;
        let surfaces = &self.ui.surfaces;
        let punch = |m: &UiManager, i: usize, lx: i32, ly: i32| punched(surfaces, m, i, lx, ly);
        let n = self.mouse.release(
            &mut self.screen.mgr,
            self.screen.root,
            Button::Left,
            self.now_ms,
            &self.ui.input,
            &punch,
        );
        self.handle(n);
    }

    /// The centre of row `i`'s Text — where a hand clicks a name.
    fn row_centre(&self, i: usize) -> (i32, i32) {
        let row = self.screen.rows[i];
        let text = self.screen.text_child(row).unwrap_or(row);
        let r = self.screen.mgr.abs_rect(text);
        (r.x + r.w / 2, r.y + r.h / 2)
    }

    /// Click row `i`, then move the pointer off the list the way a hand does
    /// after choosing — to the middle of the screen's empty right half.
    ///
    /// `widgets.md` §4.4 in between: with the pointer still on the name the
    /// checked row wears the CHECKED ROLLOVER (7), and the plain checked look
    /// (6) once it leaves — `UpdateState_` is `highlighted ? 6 : 1`, +1 over.
    fn select(&mut self, i: usize) {
        let (x, y) = self.row_centre(i);
        self.click(x, y);
        let row = self.screen.rows[i];
        assert_eq!(
            self.screen.mgr.elements[row].cur_state,
            charselect::STATE_SELECTED_ROLLOVER,
            "§4.4: the clicked row under the pointer is checked+rollover"
        );
        self.moved(PREWORLD.0 as i32 - 40, PREWORLD.1 as i32 / 2);
        assert_eq!(
            self.screen.mgr.elements[row].cur_state,
            charselect::STATE_SELECTED,
            "§4.4: the pointer leaving a checked row leaves it checked"
        );
    }

    /// The rows whose plate is DRAWN — gold pixels in the row's own box on the
    /// composed frame — as row indices. The pixels, not the state word: a
    /// state that never reaches the strips is the defect this is about.
    fn indicated(&mut self) -> Vec<usize> {
        let items = {
            let scopes = [charselect::element::CHARACTER_LIST];
            let ctx = DrawCtx {
                origin: (0, 0),
                text_props: TextProps::from_master(&self.ui.mp),
                strings: Some(&self.ui.strings),
                cell_chrome: None,
                scopes: &scopes,
                alpha_of: None,
            };
            let b = CharManagementBindings {
                screen: &self.screen,
                world_name: "",
            };
            build_draw_list(&self.screen.mgr, self.screen.root, &b, &ctx)
        };
        let frame = self.ui.compose_canvas(&items, &mut |_, _| None);
        let w = PREWORLD.0 as i32;
        let mut out = Vec::new();
        for (i, &row) in self.screen.rows.iter().enumerate() {
            let r = self.screen.mgr.abs_rect(row);
            let mut gold = 0usize;
            for y in r.y..r.y + r.h {
                for x in r.x..r.x + r.w {
                    let at = ((y * w + x) * 4) as usize;
                    let px = &frame[at..at + 4];
                    // A·R77's gold predicate, as `charselect-art` [P1] has it.
                    if px[3] > 0 && px[0] > 150 && px[1] > 90 && px[2] < 90 {
                        gold += 1;
                    }
                }
            }
            if gold > 100 {
                out.push(i);
            }
        }
        out
    }

    fn selected_index(&self) -> Option<usize> {
        self.screen.list.selected
    }
}

/// §5.3 step 8 then §5.2: the plate is on the chosen row and ONLY that row,
/// after the first show, after each click, and after clicking back.
#[test]
fn the_indicator_follows_the_selected_row() {
    let Some(ui) = load() else {
        eprintln!("skip: AC_INSTALL unset or DAT missing");
        return;
    };
    let set = three();
    let mut sh = Shell::build(ui);
    sh.show(&set);
    assert_eq!(
        sh.screen.rows.len(),
        3,
        "three live characters make three rows"
    );
    let first = sh
        .selected_index()
        .expect("step 8 selects step 5's candidate: the wire-first non-greyed row");
    assert_eq!(
        sh.indicated(),
        vec![first],
        "the first show indicates the chosen row"
    );

    // Select each of the OTHER rows in turn, then come back — every step is a
    // leaving row and an entering row, and the plate has to move with it.
    let order: Vec<usize> = (0..3).filter(|&i| i != first).chain([first]).collect();
    for &i in &order {
        sh.select(i);
        assert_eq!(sh.selected_index(), Some(i), "the click selected row {i}");
        assert_eq!(
            sh.indicated(),
            vec![i],
            "after selecting row {i} the plate is on row {i} and nowhere else"
        );
    }
}

/// The observed shape: exit to the selection screen (the screen is destroyed
/// and rebuilt, the remembered gid re-selected), then re-select other names.
#[test]
fn the_indicator_survives_an_exit_to_select_and_a_reselect() {
    let Some(ui) = load() else {
        eprintln!("skip: AC_INSTALL unset or DAT missing");
        return;
    };
    let set = three();
    let mut sh = Shell::build(ui);
    sh.show(&set);
    let first = sh.selected_index().expect("step 8 selects a row");
    let other = (first + 1) % 3;
    // Choose a different character before leaving, the way a player does,
    // and hover the ENTER button — the pointer's last stop before a swap.
    sh.select(other);
    assert_eq!(sh.indicated(), vec![other]);
    if let Some(e) = sh.screen.mgr.get_element(charselect::element::ENTER) {
        let r = sh.screen.mgr.abs_rect(e);
        sh.moved(r.x + r.w / 2, r.y + r.h / 2);
    }

    // Back from wherever: the screen is rebuilt and step 8's second rung
    // re-selects the remembered character (A2.1e).
    sh.exit_to_select(&set);
    assert_eq!(
        sh.selected_index(),
        Some(other),
        "step 8 rung 2 re-selects the remembered gid after the rebuild"
    );
    assert_eq!(sh.indicated(), vec![other], "and the plate is on it");

    // Now re-select each other name; the plate must follow every time.
    for i in (0..3).filter(|&i| i != other).chain([other]) {
        sh.select(i);
        assert_eq!(sh.selected_index(), Some(i));
        assert_eq!(
            sh.indicated(),
            vec![i],
            "after the exit-to-select, selecting row {i} indicates row {i}"
        );
    }
}

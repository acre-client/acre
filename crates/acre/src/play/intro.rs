//! **Item LS1** — `gmIntroUI`, the intro / splash screen (`ui/frontend.md` §3.7, layout
//! `0x21000001`). The screen is a playlist: the root's `UI_Intro_StateArray` is queued once
//! at construction and drained by `NextFrame`; each state's MediaMachine program
//! (`widgets.md` §3.5, [`ac_ui::media`]) carries the timing and ends in the
//! `Message(0x1000000D)` that advances. Nothing here is on a timer of its own.

use crate::flow::mode;
use crate::play::frontend::Frontend;
use crate::play::hud::{apply_hide_defaults, UiEnv};
use ac_dat::uilayout::PropValue;
use ac_ui::draw::{build_draw_list, DrawCtx, DrawItem, TextProps};
use ac_ui::tree::UiManager;
use std::collections::VecDeque;

/// Layout `0x21000001` (`intro`).
pub const LAYOUT: u32 = 0x2100_0001;
/// The root, `m_introField`.
pub const ROOT: u32 = 0x1000_0419;
/// The advance: every splash program's closing `Message` (§3.7.4).
pub const MSG_NEXT_FRAME: u32 = 0x1000_000D;
/// The skip (§3.7.4).
pub const MSG_SKIP: u32 = 0x1000_0001;
/// `EscapeKey` (map 9) — the one action that skips rather than advances (§3.7.5).
pub const ACTION_ESCAPE: u32 = 0x27;
/// `AcceptInput` (map 9's ENTER) — an advance (§3.7.5).
pub const ACTION_ACCEPT_INPUT: u32 = 0x25;

/// `gmIntroUI` — the root and `m_listStates`.
pub struct Intro {
    pub mgr: UiManager,
    pub root: usize,
    /// `m_listStates : List<unsigned long>` — filled once, drained by `NextFrame`.
    pub list_states: VecDeque<u32>,
    /// The Movie media's `MovieTheatre` and the element it draws into (item MV2).
    pub theatre: Option<(usize, crate::movie::Theatre)>,
}

impl Intro {
    /// The constructor's first half (§3.7.2 / §3.7.7 steps 1–2): build root `0x10000419`
    /// from the layout and queue the root's `UI_Intro_StateArray`, in record order. The
    /// open-coded `NextFrame` is [`Frontend::intro_next_frame`], run by the caller.
    pub fn build(ui: &UiEnv, display: (u32, u32)) -> Result<Intro, String> {
        let mut mgr = UiManager::new();
        // Item FT8: one global-message table (`framework.md` §4.1).
        mgr.share_global_table(&ui.global_table);
        mgr.register_engine_widgets();
        ac_ui::panels::register_game_widgets(&mut mgr);
        let root = mgr
            .create_root_by_did(&ui.set, LAYOUT, ROOT)
            .map_err(|e| format!("intro: {e}"))?;
        apply_hide_defaults(&mut mgr, ui.hide_prop);
        mgr.set_display(display.0 as i32, display.1 as i32);
        // Every element of this page is driven by the §3.4/§3.5 entry: the root's four
        // states are pure broadcasts and its two children answer them with programs.
        for el in 0..mgr.elements.len() {
            mgr.adopt_media_machine(el);
        }
        // `InqProperty(UI_Intro_StateArray)` on the root; each element's `InqEnum`. A
        // failed read skips the loop and the list stays empty.
        let mut list_states = VecDeque::new();
        if let Some(name) = ui.mp.name_id(b"UI_Intro_StateArray") {
            if let Some(PropValue::Array(items)) = mgr.elements[root].inq_property(name) {
                for p in items {
                    if let Some(PropValue::Enum(id)) = p.value {
                        list_states.push_back(id);
                    }
                }
            }
        }
        Ok(Intro {
            mgr,
            root,
            list_states,
            theatre: None,
        })
    }
}

impl Frontend {
    /// The screen's clock (the frontend's one timeline, as the tooltip reads it).
    fn intro_now(&self) -> f64 {
        self.t0.elapsed().as_secs_f64()
    }

    /// `gmIntroUI`'s construction (§3.7.7 steps 1–4), at the mode swap.
    pub fn build_intro(&mut self, display: (u32, u32)) {
        match Intro::build(&self.ui, display) {
            Ok(i) => {
                println!(
                    "intro: {} splash state(s) queued {:08x?} (UI_Intro_StateArray)",
                    i.list_states.len(),
                    i.list_states
                );
                self.intro = Some(i);
                // The constructor open-codes `NextFrame`: the first splash appears now,
                // and an empty list leaves at once.
                self.intro_next_frame();
                self.intro_drain();
            }
            Err(e) => {
                // No page to play is the constructor's empty-list arm.
                println!("intro: {e} — nothing to play");
                self.flow.queue_ui_mode(mode::CHARACTERMANAGEMENT);
            }
        }
    }

    /// `gmIntroUI::NextFrame` (§3.7.4): pop the next state id and `SetState` it on the
    /// root; an empty list queues CHARACTERMANAGEMENT.
    pub fn intro_next_frame(&mut self) {
        let now = self.intro_now();
        let hide = self.ui.hide_prop;
        let Some(i) = self.intro.as_mut() else {
            return;
        };
        let Some(id) = i.list_states.pop_front() else {
            self.flow.queue_ui_mode(mode::CHARACTERMANAGEMENT);
            return;
        };
        println!("intro: t={now:.3} SetState({id:#010x}) on the root");
        let root = i.root;
        i.mgr.media_set_state(root, id, now, hide);
        // A skip: the next state's `Reset` runs `Cleanup`, whose Movie desc destructor
        // releases the theatre — picture and sound stop at once (§3.7.3.2).
        self.intro_release_skipped_theatre();
    }

    /// The theatre whose element's machine no longer waits on it (a state change reset it)
    /// is released now.
    fn intro_release_skipped_theatre(&mut self) {
        let Some(i) = self.intro.as_mut() else {
            return;
        };
        let skipped = i
            .theatre
            .as_ref()
            .is_some_and(|(el, _)| !i.mgr.media_movie_waiting(*el));
        if skipped {
            if let Some((_, t)) = i.theatre.take() {
                println!(
                    "movie: {} released by a state change at clock {:.3} s (picture and sound stopped) — {}",
                    t.name,
                    t.clock(),
                    t.summary()
                );
            }
        }
    }

    /// `MD_Data_Movie::Update` for the screen's Movie entries (item MV2): a new request opens
    /// a theatre against the install directory (a failure is the missing case — the entry
    /// finishes at once and the machine runs on); a playing one is polled, and finishes at
    /// the end of both streams.
    fn intro_movies(&mut self) {
        let dir = self.args.install.clone();
        let Some(i) = self.intro.as_mut() else {
            return;
        };
        for (el, id, name) in std::mem::take(&mut i.mgr.media_movies) {
            match crate::movie::Theatre::open(&dir, &name) {
                Ok(t) => {
                    println!(
                        "movie: {name} on {id:#010x} — {}x{}, {} frames, audio {:.4} s; playing",
                        t.width(),
                        t.height(),
                        t.frame_count(),
                        t.audio_duration()
                    );
                    i.theatre = Some((el, t));
                }
                Err(e) => {
                    println!(
                        "movie: {name} on {id:#010x} — cannot be built ({e}); the machine advances"
                    );
                    i.mgr.media_movie_finished(el);
                }
            }
        }
        let mut done = None;
        if let Some((el, t)) = i.theatre.as_mut() {
            match t.update() {
                // A new frame: §3.7.3.2 "The draw" — the element's surface LOCKED and the
                // frame copied 1:1 into its top-left (item FX9).
                Ok(true) => {
                    write_frame(&mut i.mgr, *el, t);
                }
                Ok(false) => {}
                Err(e) => {
                    println!("movie: {} — {e}; stopped", t.name);
                    t.finished = true;
                }
            }
            if t.finished {
                done = Some(*el);
            }
        }
        if let Some(el) = done {
            if let Some((_, t)) = i.theatre.take() {
                println!("movie: {} finished — {}", t.name, t.summary());
            }
            i.mgr.media_movie_finished(el);
        }
    }

    /// `ListenToElementMessage` over every message the programs broadcast since the last
    /// drain, and the Movie notes for the log. A `NextFrame` can enter a program that
    /// reaches its `Message` at once (a Movie with no theatre), so drain until quiet.
    pub fn intro_drain(&mut self) {
        for _ in 0..64 {
            let Some(i) = self.intro.as_mut() else {
                return;
            };
            for n in i.mgr.media_notes.drain(..) {
                println!("intro: {n}");
            }
            let msgs = std::mem::take(&mut i.mgr.media_messages);
            if msgs.is_empty() {
                return;
            }
            for (_, _, msg) in msgs {
                self.intro_element_message(msg);
            }
        }
    }

    /// `gmIntroUI::ListenToElementMessage` (§3.7.4): `0x1000000D` → `NextFrame`;
    /// `0x10000001` → CHARACTERMANAGEMENT. Anything else chains to the base, which does
    /// nothing here.
    pub fn intro_element_message(&mut self, msg: u32) {
        match msg {
            MSG_NEXT_FRAME => self.intro_next_frame(),
            MSG_SKIP => {
                self.flow.queue_ui_mode(mode::CHARACTERMANAGEMENT);
            }
            _ => {}
        }
    }

    /// The per-frame UI tick for the screen's machines (global message 3), then the drain.
    pub fn tick_intro(&mut self) {
        let now = self.intro_now();
        let hide = self.ui.hide_prop;
        if let Some(i) = self.intro.as_mut() {
            i.mgr.tick_media(now, hide);
        }
        self.intro_release_skipped_theatre();
        self.intro_movies();
        self.intro_drain();
    }

    /// `gmIntroUI::OnAction` (§3.7.4), on an action's START edge only: `EscapeKey` →
    /// CHARACTERMANAGEMENT, anything else → `NextFrame`; both consume.
    pub fn intro_on_action(&mut self, action: u32) {
        if action == ACTION_ESCAPE {
            self.flow.queue_ui_mode(mode::CHARACTERMANAGEMENT);
        } else {
            self.intro_next_frame();
            self.intro_drain();
        }
    }

    /// `gmIntroUI::CharacterHandler` (§3.7.4): ESC (`0x1B`) queues CHARACTERMANAGEMENT
    /// **and falls through** into the `NextFrame` tail; any other character advances.
    pub fn intro_character(&mut self, c: char) {
        if c == '\u{1b}' {
            self.flow.queue_ui_mode(mode::CHARACTERMANAGEMENT);
        }
        self.intro_next_frame();
        self.intro_drain();
    }

    /// The page's draw list: each element that owns a surface is drawn at the opacity its
    /// last Fade wrote (`SetMaterialOpacity`), else the material default.
    pub fn intro_items(&self) -> Option<Vec<DrawItem>> {
        let i = self.intro.as_ref()?;
        let opacity = |id: u32| {
            let el = i.mgr.get_element(id)?;
            i.mgr.elements[el].media.as_ref()?.opacity
        };
        let ctx = DrawCtx {
            origin: (0, 0),
            text_props: TextProps::from_master(&self.ui.mp),
            strings: Some(&self.ui.strings),
            cell_chrome: None,
            scopes: &[],
            alpha_of: Some(&opacity),
        };
        Some(build_draw_list(
            &i.mgr,
            i.root,
            &ac_ui::binding::NoBindings,
            &ctx,
        ))
    }
}

/// **Item FX9 — `ui/frontend.md` §3.7.3.2 "The draw":** the texture renderer is bound to the
/// owner element's UI surface (its object, held only while the element is visible); on each
/// sample it LOCKS that surface and copies the frame **1:1 into its top-left** — the decoder's
/// rows top-down (MV2 already turned the DIB's bottom-up rows), to `A8R8G8B8` with alpha
/// forced to 0xFF. No scaling; a surface smaller than the video refuses the sample; no object
/// (the element not visible) writes nothing. The element is then drawn as any surfaced element
/// — under a dialog or a tooltip, as retail's is.
fn write_frame(mgr: &mut ac_ui::tree::UiManager, el: usize, t: &crate::movie::Theatre) {
    let (vw, vh) = (t.width(), t.height());
    let Some((px, (sw, sh))) = mgr.lock_object_surface(el) else {
        return;
    };
    if (sw.max(0) as usize) < vw || (sh.max(0) as usize) < vh {
        // `E_UNEXPECTED`: the sample is refused.
        return;
    }
    let sw = sw as usize;
    for y in 0..vh {
        for x in 0..vw {
            let s = (y * vw + x) * 3;
            let d = (y * sw + x) * 4;
            if s + 3 > t.dec.rgb.len() || d + 4 > px.len() {
                continue;
            }
            px[d..d + 3].copy_from_slice(&t.dec.rgb[s..s + 3]);
            px[d + 3] = 0xFF;
        }
    }
    mgr.mark_object_rect(
        el,
        ac_ui::draw::Rect {
            x: 0,
            y: 0,
            w: vw as i32,
            h: vh as i32,
        },
    );
}

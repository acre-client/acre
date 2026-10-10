//! `widgets.md` §3.5 — the MediaMachine program — for the elements that run one.
//!
//! A state's media list is a **sequential program**: `Reset` sets the program counter to
//! 0 and runs `Update`, which executes entries in order; a handler returning false
//! SUSPENDS the machine on the per-frame UI tick and it resumes at the same entry next
//! frame. §3.4 is the entry: `SetState` resolves the state (unknown → 0), does nothing at
//! all when the resolved id equals the current one (fold-then-compare), diffs the
//! effective properties (`UICore_Element_hide` flipping per state is how show/hide
//! styling works), and `Reset`s the machine only when the entered state carries media —
//! **a state with NO media leaves the previous image in place**.
//!
//! **Every op is built** (items CH12, LS1, SN1, WG1, LK1): Movie (1), Alpha (2), Anim (3), Cursor
//! (4), Image (5), Jump (6), Message (7), Pause (8), Sound (9 — queued on
//! `UiManager::media_sounds` for the screen's engine), State (10) and Fade (11). The control
//! items follow `dat/uilayout.md` §3.6.1 (A·R428): Jump `{index, p}` re-runs the item at the
//! index in the same `Update`; Message `{msgID, p}`; Pause `{min, max}` seconds; State
//! `{stateID, p}` always FALSE; each fires when `RollDice(0, 1) ≤ p`.
//!
//! **Movie** (`frontend.md` §3.7.3.2, item MV2): `MD_Data_Movie::Update` builds a theatre on
//! its first run and polls it after. The machine raises the request on
//! [`UiManager::media_movies`] and waits, suspended, until the screen that plays it calls
//! [`UiManager::media_movie_finished`] — at the stream's end, or at once when the theatre
//! cannot be built (the missing-file case advances). A `Reset` (the next state — a skip)
//! clears the wait, and the screen drops its theatre.
//!
//! This client's tree otherwise draws a state's media list whole every compose
//! (`crate::draw`'s `emit_media`); an element that runs a machine draws the machine's
//! region image instead ([`MediaMachine::image`]); its drawn state is the one entered (item WG1).

use ac_dat::uilayout::{MediaDesc, PropValue};

use crate::tree::UiManager;

/// One element's §3.5 machine.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct MediaMachine {
    /// The state whose media list the program counter walks (the last state entered
    /// that carried media — §3.4 step 3).
    pub program: u32,
    pc: usize,
    /// The region image the last Image op set (`SetImageByDID(file, drawMode)`), as
    /// (surface, layout draw-mode word). A state with no media leaves it in place.
    pub image: Option<(u32, u32)>,
    /// A Pause op's `endTime`, set on its first entry.
    pause_end: Option<f64>,
    /// A Fade op's start time, set on its first entry.
    fade_start: Option<f64>,
    /// An Anim op's start time, set on its first entry (item WG1).
    anim_start: Option<f64>,
    /// The region's alpha image the last Alpha op set (`SetAlphaImageByDID`; `None` =
    /// cleared). No pixel reads it (`widgets.md` §3.1.2's alpha-media row). Item WG1.
    pub alpha: Option<u32>,
    /// The element cursor the last Cursor op set (`UIElement::SetCursor(did, hotX, hotY)`;
    /// `None` = `UnSetCursor`) — `framework.md` §3.17.4's one writer. Item WG1.
    pub cursor: Option<(u32, i32, i32)>,
    /// The material opacity the last Fade wrote (`UIObject::SetMaterialOpacity`); `None`
    /// until one runs (the material default, 1.0).
    pub opacity: Option<f32>,
    /// Suspended on the UI tick (a Pause not yet reached).
    suspended: bool,
    /// A Movie entry's theatre: `Some(false)` requested / playing, `Some(true)` finished.
    pub movie: Option<bool>,
}

impl MediaMachine {
    /// Whether the machine waits on the UI tick.
    pub fn suspended(&self) -> bool {
        self.suspended
    }
}

impl UiManager {
    /// Make `el` a machine-driven element: from now on it draws its §3.5 region image
    /// and the state it was put in — nothing while it sits in its unstyled state 0.
    pub fn adopt_media_machine(&mut self, el: usize) {
        if self.elements[el].media.is_none() {
            self.elements[el].media = Some(MediaMachine::default());
            // Item UM4: the machine's image (none yet) is the region's from now on.
            self.relink(el);
        }
    }

    /// `UIElement::Initialize` entering the element's default state (`widgets.md` §3.2 /
    /// §3.5) for an element the caller builds at runtime: adopt a machine and `Reset` it
    /// on the state the element was created in, when that state carries media — the
    /// program starts NOW (a spew-box row's 5-s Pause, `panels.md` §6.32). Answers whether
    /// anything drawn changed.
    pub fn media_initialize(&mut self, el: usize, now: f64, hide: u32) -> bool {
        self.adopt_media_machine(el);
        let id = self.elements[el].cur_state;
        if state_media(&self.elements[el], id).is_empty() {
            return false;
        }
        if let Some(m) = self.elements[el].media.as_mut() {
            m.program = id;
            m.pc = 0;
            m.pause_end = None;
            m.fade_start = None;
            m.anim_start = None;
            m.suspended = false;
            m.movie = None;
        }
        self.media_update(el, now, hide)
    }

    /// `UIElement::SetState(id)` (`widgets.md` §3.4) for a subtree that holds machine-driven
    /// elements, at time `now` (seconds). `hide` is `UICore_Element_hide`'s name id. In
    /// order: resolve in the element's own desc (unknown → state 0), fold, then compare —
    /// equal does nothing at all; step 1, relay the CALLER's id to every child when the
    /// entered state passes to children (through this same body, so a child's machine
    /// Resets too); step 2, the `hide` half of the property diff; step 3, `Reset` only
    /// when the entered state carries media (state 0's list is the base desc's). Answers
    /// whether anything drawn changed.
    pub fn media_set_state(&mut self, el: usize, state: u32, now: f64, hide: u32) -> bool {
        let id = if self.elements[el].desc.states.get(state).is_some() {
            state
        } else {
            0
        };
        if id == self.elements[el].cur_state {
            return false;
        }
        let hide_before = self.media_hide(el, hide);
        self.write_state(el, id);
        let mut changed = true;
        let pass = if id == 0 {
            self.elements[el].desc.base.pass_to_children
        } else {
            self.elements[el]
                .desc
                .states
                .get(id)
                .is_some_and(|s| s.pass_to_children)
        };
        if pass {
            let kids = self.elements[el].children.clone();
            for c in kids {
                changed |= self.media_set_state(c, state, now, hide);
            }
        }
        let hide_after = self.media_hide(el, hide);
        if hide_after != hide_before {
            self.set_visible(el, !hide_after);
        }
        if !state_media(&self.elements[el], id).is_empty() {
            if let Some(m) = self.elements[el].media.as_mut() {
                m.program = id;
                m.pc = 0;
                m.pause_end = None;
                m.fade_start = None;
                m.suspended = false;
                m.movie = None;
            }
            self.media_update(el, now, hide);
        }
        changed
    }

    /// The element's effective `hide` under the name id the caller resolved.
    fn media_hide(&self, el: usize, hide: u32) -> bool {
        if hide == crate::tree::ELEMENT_HIDE {
            return self.effective_hide(el);
        }
        matches!(
            self.elements[el].inq_property(hide),
            Some(PropValue::Bool(true))
        )
    }

    /// One `Random::RollDice(0.0, 1.0)` (`dat/uilayout.md` §3.6.1): the CRT `rand()`
    /// (`seed·214013 + 2531011`, bits 16–30) over 32767; a control item fires when roll ≤ p.
    /// [DERIVED — the generator is unstated; see [`UiManager::media_rand`].]
    fn media_roll(&mut self) -> f32 {
        self.media_rand = self
            .media_rand
            .wrapping_mul(214_013)
            .wrapping_add(2_531_011);
        ((self.media_rand >> 16) & 0x7FFF) as f32 / 32767.0
    }

    /// The per-frame UI tick (global message 3) for the machines subscribed to it —
    /// id 3's `Media` listeners, never a walk of the tree (`physics/frame.md` §3.7.3, item
    /// FT1). Answers whether anything drawn changed.
    pub fn tick_media(&mut self, now: f64, hide: u32) -> bool {
        let mut changed = false;
        // Item FT8: the one table holds every tree's machines; this manager's only.
        for l in self.gm_listeners(crate::globalmsg::TICK) {
            if let crate::globalmsg::Listener::Media(tree, el) = l {
                if tree == self.tree_id {
                    changed |= self.media_tick(el, now, hide);
                }
            }
        }
        changed
    }

    /// One machine's message-3 call (`MediaMachine::ListenToGlobalMessage` → `Update`).
    pub fn media_tick(&mut self, el: usize, now: f64, hide: u32) -> bool {
        if el >= self.elements.len() {
            return false;
        }
        self.media_update(el, now, hide)
    }

    /// `MediaMachine::Update` (§3.7.3: *"unsubscribes first and re-subscribes only if it is
    /// not finished"*): the entries run from the program counter until one suspends or the
    /// list ends; a suspended machine is id 3's listener until its next call.
    fn media_update(&mut self, el: usize, now: f64, hide: u32) -> bool {
        use crate::globalmsg::{Listener, TICK};
        self.gm_unregister(TICK, Listener::Media(self.tree_id, el));
        let changed = self.media_update_run(el, now, hide);
        // Item UM4: an Image / Anim op is a `SetImageByDID` — its link is made here.
        self.relink(el);
        if self.elements[el]
            .media
            .as_ref()
            .is_some_and(|m| m.suspended)
        {
            self.gm_register(TICK, Listener::Media(self.tree_id, el));
        }
        changed
    }

    /// The body of `MediaMachine::Update`: execute entries from the program counter until one
    /// suspends or the list ends.
    fn media_update_run(&mut self, el: usize, now: f64, hide: u32) -> bool {
        let mut changed = false;
        loop {
            // `SetImageByDID` marks the element's box on EVERY call, the same DID
            // included (`widgets.md` §3.1.2's state-change row).
            let image_op = matches!(
                self.elements[el].media.as_ref().and_then(|m| state_media(
                    &self.elements[el],
                    m.program
                )
                .get(m.pc)),
                Some(MediaDesc::Image { .. } | MediaDesc::Anim { .. })
            );
            if image_op {
                self.make_root_dirty_here(el);
            }
            let Some(m) = self.elements[el].media.as_ref() else {
                return changed;
            };
            let op = state_media(&self.elements[el], m.program)
                .get(m.pc)
                .cloned();
            let Some(op) = op else {
                if let Some(m) = self.elements[el].media.as_mut() {
                    m.suspended = false;
                }
                return changed;
            };
            let m = self.elements[el].media.as_mut().expect("checked above");
            match op {
                // 5 Image: `SetImageByDID(file, drawMode)` (INVALID → `ClearImage`);
                // continue.
                MediaDesc::Image { surface, draw_mode } => {
                    let next = (surface != 0).then_some((surface, draw_mode));
                    changed |= m.image != next;
                    m.image = next;
                    m.pc += 1;
                }
                // 2 Alpha: `SetAlphaImageByDID(file)` (INVALID → clear); continue (item WG1).
                MediaDesc::Alpha { surface } => {
                    m.alpha = (surface != 0).then_some(surface);
                    m.pc += 1;
                }
                // 3 Anim: t = (now − start) / duration clamped to [0, 1]; frame =
                // floor(t·(n − 1)); `SetImageByDID(frames[frame], drawMode)`; false until t = 1,
                // then reset and continue (item WG1).
                MediaDesc::Anim {
                    duration_bits,
                    draw_mode,
                    frames,
                } => {
                    let dur = f32::from_bits(duration_bits);
                    let start = *m.anim_start.get_or_insert(now);
                    let t = if dur <= 0.0 {
                        1.0
                    } else {
                        (((now - start) / f64::from(dur)) as f32).clamp(0.0, 1.0)
                    };
                    if !frames.is_empty() {
                        let f = ((t * (frames.len() - 1) as f32).floor() as usize)
                            .min(frames.len() - 1);
                        let next = Some((frames[f], draw_mode));
                        changed |= m.image != next;
                        m.image = next;
                    }
                    if t < 1.0 {
                        m.suspended = true;
                        return changed;
                    }
                    m.anim_start = None;
                    m.pc += 1;
                }
                // 4 Cursor: `SetCursor(file, hotspot)` / `UnSetCursor`; continue (item WG1).
                MediaDesc::Cursor {
                    surface,
                    hot_x,
                    hot_y,
                } => {
                    m.cursor = (surface != 0).then_some((surface, hot_x, hot_y));
                    m.pc += 1;
                }
                // 8 Pause: `endTime = now + uniform(min, max)` on first entry; false
                // until reached.
                MediaDesc::Pause { a, b } => {
                    let (lo, hi) = (f32::from_bits(a), f32::from_bits(b));
                    if m.pause_end.is_none() && lo != hi {
                        let u = self.media_roll();
                        let m = self.elements[el].media.as_mut().expect("checked above");
                        m.pause_end = Some(now + f64::from(lo) + f64::from(hi - lo) * f64::from(u));
                    }
                    let m = self.elements[el].media.as_mut().expect("checked above");
                    let end = *m.pause_end.get_or_insert(now + f64::from(lo));
                    if now < end {
                        m.suspended = true;
                        return changed;
                    }
                    m.pause_end = None;
                    m.pc += 1;
                }
                // 10 State: with probability p, owner `SetState(stateID)` — which
                // re-enters §3.4 and Resets this machine when that state has media;
                // suspend.
                // 10 State (`dat/uilayout.md` §3.6.1, A·R428; item LK1): `{m_stateID, p}` — roll ≤ p
                // → the owner's `SetState(stateID)`; **always FALSE**: the item never advances the
                // program, so it runs again next tick unless the `SetState` Reset the machine.
                MediaDesc::State { a, b } => {
                    let p = f32::from_bits(b);
                    if let Some(m) = self.elements[el].media.as_mut() {
                        m.suspended = true;
                    }
                    if self.media_roll() <= p {
                        return self.media_set_state(el, a, now, hide) || changed;
                    }
                    return changed;
                }
                // 11 Fade: material opacity = start + (end − start)·t over the duration;
                // false until t = 1.
                MediaDesc::Fade { a, b, c } => {
                    let (from, to, dur) = (f32::from_bits(a), f32::from_bits(b), f32::from_bits(c));
                    let start = *m.fade_start.get_or_insert(now);
                    let t = if dur <= 0.0 {
                        1.0
                    } else {
                        (((now - start) / f64::from(dur)) as f32).clamp(0.0, 1.0)
                    };
                    let o = from + (to - from) * t;
                    changed |= m.opacity != Some(o);
                    m.opacity = Some(o);
                    if t < 1.0 {
                        m.suspended = true;
                        return changed;
                    }
                    m.fade_start = None;
                    m.pc += 1;
                }
                // 1 Movie: only while the element is visible. First run: the theatre is
                // requested; then the machine waits on it (false) until the screen says it
                // has finished — its end, or its failure to build — and runs on.
                MediaDesc::Movie { filename, .. } => {
                    if !self.elements[el].visible {
                        if let Some(m) = self.elements[el].media.as_mut() {
                            m.suspended = true;
                        }
                        return changed;
                    }
                    let state = self.elements[el].media.as_ref().and_then(|m| m.movie);
                    match state {
                        None => {
                            let name = ac_types::cp1252::decode(&filename).into_owned();
                            let id = self.elements[el].desc.element_id;
                            self.media_movies.push((el, id, name));
                            if let Some(m) = self.elements[el].media.as_mut() {
                                m.movie = Some(false);
                                m.suspended = true;
                            }
                            return changed;
                        }
                        Some(false) => {
                            if let Some(m) = self.elements[el].media.as_mut() {
                                m.suspended = true;
                            }
                            return changed;
                        }
                        Some(true) => {
                            if let Some(m) = self.elements[el].media.as_mut() {
                                m.movie = None;
                                m.pc += 1;
                            }
                        }
                    }
                }
                // 7 Message: if visible, with probability p, `BroadcastElementMessage(msgID)`;
                // false while hidden.
                // 7 Message (`dat/uilayout.md` §3.6.1, A·R428; item LK1): `{m_messageID, p}` — FALSE
                // while bit 17 of the owner's flags is clear (its `Initialize` has not run); then
                // roll ≤ p → `BroadcastElementMessage(owner, msgID)`; TRUE. Every element this
                // client runs a machine on has finished its creation, so the wait never holds.
                MediaDesc::Message { a, b } => {
                    if let Some(m) = self.elements[el].media.as_mut() {
                        m.pc += 1;
                    }
                    let p = f32::from_bits(b);
                    if self.media_roll() <= p {
                        let id = self.elements[el].desc.element_id;
                        self.media_messages.push((el, id, a));
                    }
                }
                // 6 Jump (`dat/uilayout.md` §3.6.1, A·R428; item LK1): `{m_jumpItemIndex, p}` — roll
                // ≤ p → the cursor := index − 1; always TRUE, so the item AT the index runs next, in
                // this same `Update` (else the item after the Jump). An index past the end ends
                // the program. Retail's two: `[Anim, Jump{0, 1.0}]` — the animation forever.
                MediaDesc::Jump {
                    state: index,
                    ms: p_bits,
                } => {
                    let p = f32::from_bits(p_bits);
                    let fire = self.media_roll() <= p;
                    if let Some(m) = self.elements[el].media.as_mut() {
                        m.pc = if fire { index as usize } else { m.pc + 1 };
                    }
                }
                // 9 Sound: `MediaMachine::Update_Sound` (`audio/sound.md` §3.7.3) plays and
                // continues — queued for the screen's sound engine (item SN1).
                MediaDesc::Sound { did, sound_type } => {
                    m.pc += 1;
                    self.media_sounds.push((el, did, sound_type));
                }
            }
        }
    }
}

impl UiManager {
    /// `MovieTheatre::HasFinishedPlaying` answered true, or the theatre could not be built:
    /// the waiting Movie entry runs on at the next UI tick.
    pub fn media_movie_finished(&mut self, el: usize) {
        if let Some(m) = self.elements[el].media.as_mut() {
            if m.movie == Some(false) {
                m.movie = Some(true);
                m.suspended = true;
                self.gm_register(
                    crate::globalmsg::TICK,
                    crate::globalmsg::Listener::Media(self.tree_id, el),
                );
            }
        }
    }

    /// Whether `el`'s machine is still waiting on its theatre (a `Reset` clears it — a skip).
    pub fn media_movie_waiting(&self, el: usize) -> bool {
        self.elements[el]
            .media
            .as_ref()
            .is_some_and(|m| m.movie == Some(false))
    }
}

/// **Item UM4 — the media links at their writes** (`ui/widgets.md` §3.2: a region holds ONE
/// image — `SetImageByDID` takes the new record and releases the old, `ClearImage` releases it;
/// §3.5: a state's Image / Anim op is a `SetImageByDID`; `world/memory.md` S12: a UI medium's
/// record stays *"while an element holds them"*, M1: live while linked). Each write that
/// changes what an element holds posts the change here, in order — `(did, true)` a link made,
/// `(did, false)` one released; the screen's media cache applies them (`acquire` / `release`).
/// One journal per UI: it rides the shared table ([`crate::globalmsg::GlobalListenerTable`]).
#[derive(Debug, Default, Clone)]
pub struct LinkJournal {
    ops: Vec<(u32, bool)>,
    /// Item UM5: the Texts' glyph lists, replaced or released, in order.
    glyphs: Vec<GlyphPost>,
}

impl LinkJournal {
    /// The posted links and releases since the last call, in order.
    pub fn take(&mut self) -> Vec<(u32, bool)> {
        std::mem::take(&mut self.ops)
    }

    /// **Item UM5** — the glyph lists posted since the last call, in order.
    pub fn take_glyphs(&mut self) -> Vec<GlyphPost> {
        std::mem::take(&mut self.glyphs)
    }

    /// Move `other`'s posts to the end of this journal (a tree joining the one table).
    pub fn append(&mut self, mut other: LinkJournal) {
        self.ops.append(&mut other.ops);
        self.glyphs.append(&mut other.glyphs);
    }

    fn post(&mut self, did: u32, link: bool) {
        self.ops.push((did, link));
    }

    /// A destroyed holder's release of `did`.
    pub(crate) fn release(&mut self, did: u32) {
        self.post(did, false);
    }

    /// A Text's glyph list replaced (`text: Some`) or released.
    pub(crate) fn post_glyphs(&mut self, post: GlyphPost) {
        self.glyphs.push(post);
    }
}

/// `UICore_Text_entry` (0x17) — the MASTER_PROPERTY name id of a Text's text (`ui/panels.md`
/// §6's "You" row: `UICore_Text_entry` (`0x17`)); a write of it is `SetText`.
pub const TEXT_ENTRY: u32 = 0x17;

/// **Item UM5** — the text a Text's glyph list is laid out from, as its write left it: the
/// characters, or an authored string-table `StringInfo` the screen resolves through its tables.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GlyphText {
    Chars(String),
    Info(ac_dat::uilayout::StringInfo),
}

/// **Item UM5** — one holder's glyph list at its write (`world/memory.md` S12.1 item 5 (ii):
/// every laid-out glyph links its font — `Glyph::SetFont`, or the fallback 0x40000018 for a
/// character the font lacks — and releases it in `~Glyph`). `holder` names the element (its
/// tree and slot); non-empty `runs` replace its list — per run `(font, text)`, one glyph per
/// character laid out in that font, the screen's FONT cache deciding each glyph's font from
/// the character maps: a Text's one run, an ItemList's cell texts (item UM6) — and empty
/// `runs` release it (the element destroyed, its text gone).
#[derive(Debug, Clone)]
pub struct GlyphPost {
    pub holder: u64,
    pub runs: Vec<(u32, GlyphText)>,
}

/// **Item UM5** — the runs `el`'s glyph list is laid out from, each with its font: a Text's (a
/// Button, a Field, the option checkbox — [`crate::draw::is_text_class`]) own written runs, else
/// its `UICore_Text_entry` under its state, in the font it holds ([`font_holds`]'s); an
/// ItemList's cell texts as its cells' write left them (item UM6,
/// [`crate::tree::UiElement::cell_texts`]). Every production draw shows these same texts: no
/// draw-time binding answers a text, a row or a cell text (item UM6's census). A dead element
/// and an empty text have no glyphs.
fn glyph_source(el: &crate::tree::UiElement) -> Vec<(u32, GlyphText)> {
    if el.dead {
        return Vec::new();
    }
    let mut out: Vec<(u32, GlyphText)> = text_glyph_source(el).into_iter().collect();
    out.extend(
        el.cell_texts
            .iter()
            .map(|(f, t)| (*f, GlyphText::Chars(t.clone()))),
    );
    out
}

/// A Text's one run ([`glyph_source`]).
fn text_glyph_source(el: &crate::tree::UiElement) -> Option<(u32, GlyphText)> {
    use crate::tree::Widget;
    if !crate::draw::is_text_class(el.widget) {
        return None;
    }
    let spans = match el.widget {
        Widget::Text | Widget::Field => el.spans.as_ref(),
        _ => None,
    };
    let text = match spans {
        Some(s) => GlyphText::Chars(s.iter().map(|r| r.text.as_str()).collect()),
        None => match crate::draw::prop_in(el, el.cur_state, TEXT_ENTRY)? {
            PropValue::StringInfo(si) => match crate::draw::string_info_text_with(si, None) {
                Some(t) => GlyphText::Chars(t),
                None => GlyphText::Info(si.clone()),
            },
            PropValue::String(s) => GlyphText::Chars(ac_types::cp1252::decode(s).into_owned()),
            _ => return None,
        },
    };
    if text == GlyphText::Chars(String::new()) {
        return None;
    }
    let font = crate::draw::font_in(el, el.cur_state, TEXT_FONT, TEXT_FONTS)
        .unwrap_or_else(|| crate::draw::unnamed_font(el.widget));
    Some((font, text))
}

/// The journal's name for slot `idx` of tree `tree` (a glyph list's holder).
pub(crate) fn glyph_holder(tree: u32, idx: usize) -> u64 {
    (u64::from(tree) << 32) | idx as u64
}

/// **Item UM4** — the RenderSurfaces `el` holds as a region (`widgets.md` §3.2's `m_image`,
/// one image): a runtime `SetImage`; a code-set content icon or region image (the DIDs its
/// composite is made from, [`crate::binding::IconComposite::sources`]); else the image its
/// media put up — the machine's, or the last Image of the media-bearing state's list (state 0's
/// the base desc's), the entered state's choice `crate::draw` makes. A dead element holds
/// nothing. An Alpha medium's surface is not fetched by this client (`crate::draw`).
fn image_holds(el: &crate::tree::UiElement, out: &mut Vec<u32>) {
    if el.dead {
        return;
    }
    if let Some((surface, _)) = el.runtime_image {
        out.push(surface);
    }
    if let Some(ri) = &el.region_image {
        out.extend(ri.layers.sources(ri.surface));
    }
    if let Some(icon) = &el.icon {
        out.extend(icon.layers.sources(icon.surface));
    }
    // A code-set image (or a `ClearImage`) is the region's one image: the media's is not held
    // under it.
    if el.region_image.is_some() || el.icon.is_some() || el.icon_cleared {
        return;
    }
    if let Some(m) = &el.media {
        if let Some((surface, _)) = m.image {
            out.push(surface);
        }
        return;
    }
    let cur = el.cur_state;
    // §3.4 step 3 (item MEDST1): an entered state with an empty list — state 0's is the
    // base desc's — keeps the previous image.
    let shown = if state_media(el, cur).is_empty() {
        el.media_state
    } else {
        cur
    };
    let media = match el.desc.states.get(shown) {
        Some(st) if shown != 0 && !st.media.is_empty() => &st.media[..],
        _ => &el.desc.base.media[..],
    };
    if let Some(surface) = media.iter().rev().find_map(|m| match m {
        MediaDesc::Image { surface, .. } => Some(*surface),
        _ => None,
    }) {
        out.push(surface);
    }
}

/// `UICore_Text_font` (0x18, DATAFILE) and `UICore_Text_fonts` (0x1A, its array) — the
/// MASTER_PROPERTY name ids (`ui/frontend.md` §6.7.2's `SetFontDIDHelper` row; `widgets.md`
/// §4.5), which the draw resolves by spelling (`crate::draw::TextProps`).
pub const TEXT_FONT: u32 = 0x18;
pub const TEXT_FONTS: u32 = 0x1A;

/// **Item UM3** — the FONT `el` holds (`world/memory.md` S12.1 item 5 (i)):
/// `UIElement_Text::m_curFontObj`, one link — a Text's (a Button is a Text, `widgets.md` §4.4;
/// a Field is drawn as one) current font: its chain's font under its
/// state ([`crate::draw::font_in`], `DoFontReset` → `SetFontDIDHelper`), else the constructor's
/// seed `Default` 0x40000002 (item UM5, [`crate::draw::unnamed_font`]). [DERIVED — declared] ours
/// draws a ListBox's or Menu's bound rows and a game widget's bound label as the element's own
/// text (retail's rows and labels are Text elements holding their fonts), so those kinds hold
/// their font or [`crate::draw::STAND_IN_FONT`], and any other element whose chain names a font
/// holds it. A dead element holds nothing. The per-glyph links (item 5 (ii)) are the Text's
/// glyph list ([`glyph_source`], item UM5).
fn font_holds(el: &crate::tree::UiElement, out: &mut Vec<u32>) {
    use crate::tree::Widget;
    if el.dead {
        return;
    }
    let own = crate::draw::font_in(el, el.cur_state, TEXT_FONT, TEXT_FONTS);
    let draws_text = matches!(
        el.widget,
        Widget::Text | Widget::Field | Widget::Button | Widget::ListBox | Widget::Menu
    ) || matches!(el.widget, Widget::Game(_));
    match own {
        Some(f) => out.push(f),
        None if draws_text => out.push(crate::draw::unnamed_font(el.widget)),
        None => {}
    }
}

impl UiManager {
    /// **Item UM4 — `SetImageByDID` / `ClearImage`'s link half, at the write.** Bring `idx`'s
    /// links to what it holds now — its region image ([`image_holds`]) plus its ItemList cells'
    /// ([`crate::tree::UiElement::cell_links`]) and (item UM3) its font ([`font_holds`]) —
    /// posting each link gained and each released to the one journal (the screen routes a
    /// FONT DID to the FONT cache, a RenderSurface to RENDERSURFACE). Called by every write
    /// that changes what an element holds: the content icon, a region image, a runtime image, a
    /// state entry, the machine's Image / Anim op, an ItemList's cell write, a font property
    /// write, creation and destruction. A write that changes nothing posts nothing. Item UM5:
    /// also a Text's text write (`SetText`, its runs), which re-lays its glyph list.
    pub(crate) fn relink(&mut self, idx: usize) {
        self.relink_glyphs(idx);
        let el = &self.elements[idx];
        let mut want = Vec::new();
        image_holds(el, &mut want);
        font_holds(el, &mut want);
        if !el.dead {
            want.extend_from_slice(&el.cell_links);
        }
        want.sort_unstable();
        if want == el.links {
            return;
        }
        let old = std::mem::replace(&mut self.elements[idx].links, want);
        let new = &self.elements[idx].links;
        let mut t = self.global_listeners.borrow_mut();
        // The two sorted lists merged: a DID on one side only is a link made or released (a
        // DID held twice — two cells showing it — is two links).
        let (mut i, mut j) = (0, 0);
        while i < old.len() || j < new.len() {
            match (old.get(i), new.get(j)) {
                (Some(a), Some(b)) if a == b => {
                    i += 1;
                    j += 1;
                }
                (Some(a), Some(b)) if b < a => {
                    t.links.post(*b, true);
                    j += 1;
                }
                (Some(a), _) => {
                    t.links.post(*a, false);
                    i += 1;
                }
                (None, Some(b)) => {
                    t.links.post(*b, true);
                    j += 1;
                }
                (None, None) => break,
            }
        }
    }

    /// **Item UM5 — `RecalculateGlyphList`'s links, at the write** (`world/memory.md` S12.1
    /// item 5 (ii)): when the text or the font `idx`'s glyphs are laid out from changed, the new
    /// list is posted — its glyphs linked by the screen, the old list's released — and a Text
    /// that has none any more (destroyed, its text cleared) posts its release. Unchanged posts
    /// nothing.
    fn relink_glyphs(&mut self, idx: usize) {
        let want = glyph_source(&self.elements[idx]);
        if want == self.elements[idx].glyphs {
            return;
        }
        let post = GlyphPost {
            holder: glyph_holder(self.tree_id, idx),
            runs: want.clone(),
        };
        self.elements[idx].glyphs = want;
        self.global_listeners.borrow_mut().links.post_glyphs(post);
    }
}

/// The media list of `id` in `el`'s own desc — state 0's is the base desc's.
pub(crate) fn state_media(el: &crate::tree::UiElement, id: u32) -> &[MediaDesc] {
    if id == 0 {
        return &el.desc.base.media;
    }
    el.desc.states.get(id).map_or(&[], |s| &s.media[..])
}

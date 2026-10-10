//! **Item CE1** — `gmCreditsUI`, the credits screen (`ui/frontend.md` §3.8, layout
//! `0x21000003`, A·R75). Reached only by §3.4's CREDITS button. Two computed roots chosen by a
//! modifier key at construction (§3.8.3), no media anywhere: the text is the root's string
//! table appended line by line, and the whole clock is one authored float (§3.8.5). The text
//! scrolls up by an absolute position against the wall clock (§3.8.7), and the picture column
//! follows the text's measured delta (§3.8.6).

use crate::flow::mode;
use crate::play::frontend::Frontend;
use crate::play::hud::{apply_hide_defaults, UiEnv};
use ac_dat::uilayout::{BaseProperty, ElementDesc, IHash, PropValue, StateDesc};
use ac_ui::draw::{build_draw_list, DrawCtx, DrawItem, TextProps};
use ac_ui::tree::{SizeBounds, UiManager, Widget};

/// Layout `0x21000003` — UILAYOUT enum `0x10000004` `credits` (§3.8.2).
pub const LAYOUT: u32 = 0x2100_0003;
/// The default picture root; the alternate is `+ b` (§3.8.3).
pub const PICTURE_ROOT: u32 = 0x1000_0413;
/// The default text root; the alternate is `+ 2b` (§3.8.3).
pub const TEXT_ROOT: u32 = 0x1000_0410;
/// The id `CreateAndAddPicture` gives each picture element (§3.8.6); the layout's own
/// `0x10000415` root is dead authoring and is never read.
pub const PICTURE_ELEMENT: u32 = 0x1000_0415;
/// Widget class 3, Field (§3.8.6).
const FIELD_TYPE: u32 = 3;
/// `SetMediaImage(did, 1)`: layout word 1, Blit_Normal (`widgets.md` §3.5).
const BLIT_NORMAL_WORD: u32 = 1;
/// `MakePleaseWaitDialog`'s string: `ID_Wait_PleaseWait` in string-table enum `0x10000001`
/// (`0x23000001`, §3.8.7).
const WAIT_TABLE: u32 = 0x2300_0001;
const WAIT_KEY: &str = "ID_Wait_PleaseWait";
/// `UI_Credits_Duration` absent → 1.0 (§3.8.5 step 6).
const DEFAULT_DURATION: f32 = 1.0;

/// `gmCreditsUI` (§3.8.1): the two roots in one manager, and the thirteen fields that are
/// read. `m_lastX` / `m_lastY` / `m_alternate` are dead and not kept.
pub struct Credits {
    pub mgr: UiManager,
    /// `m_pictureField` — the left root.
    pub picture_field: usize,
    /// `m_textField` — the right root.
    pub text_field: usize,
    /// `m_textArea` — the scrolling Text, `None` when the cast failed.
    pub text_area: Option<usize>,
    /// `m_waitContext` — the dialog `MakePleaseWaitDialog` made (§3.8.7).
    pub wait_context: Option<u32>,
    /// `m_lastPicture` — the cursor into the picture array.
    pub last_picture: u32,
    /// `m_pictureProp`'s array, as DIDs, and `m_numPictures`.
    pub pictures_prop: Vec<u32>,
    pub num_pictures: u32,
    /// `m_duration` (s) and `m_endTime` (absolute; seeded −1.0).
    pub duration: f32,
    pub end_time: f64,
    /// `m_aPictureElements`, in array order (the order §3.8.6's swap-remove leaves).
    pub picture_elements: Vec<usize>,
    /// Registered for global message 3 (§3.8.5 step 1) — the tick's second driver.
    pub message3: bool,
    /// The laid-out text the draw holds, for `RecalculateGlyphList`.
    text: String,
    /// `L` — the string loop's counter at its stop (lines + 1, §3.8.5 step 6).
    pub loop_counter: u32,
}

/// `UIElement::GetScreenY0` / `GetScreenY1` — the element's screen rows, `Box2D`'s inclusive
/// corners.
fn screen_y0(mgr: &UiManager, el: usize) -> i32 {
    mgr.abs_rect(el).y
}

fn screen_y1(mgr: &UiManager, el: usize) -> i32 {
    let r = mgr.abs_rect(el);
    r.y + r.h - 1
}

impl Credits {
    /// The constructor (§3.8.3–§3.8.4): the modifier branch, both roots, `m_textArea` from the
    /// root's `UI_Credits_TextArea`, `m_endTime = −1.0`. `Initialize` is
    /// [`Frontend::credits_initialize`], run by the caller; the one input map (map 9 at 3000)
    /// is the frontend's key arm.
    pub fn build(ui: &UiEnv, display: (u32, u32), alternate: bool) -> Result<Credits, String> {
        let b = u32::from(alternate);
        let mut mgr = UiManager::new();
        // Item FT8: one global-message table (`framework.md` §4.1).
        mgr.share_global_table(&ui.global_table);
        mgr.register_engine_widgets();
        ac_ui::panels::register_game_widgets(&mut mgr);
        let picture_field = mgr
            .create_root_by_did(&ui.set, LAYOUT, PICTURE_ROOT + b)
            .map_err(|e| format!("credits picture root: {e}"))?;
        let text_field = mgr
            .create_root_by_did(&ui.set, LAYOUT, TEXT_ROOT + 2 * b)
            .map_err(|e| format!("credits text root: {e}"))?;
        apply_hide_defaults(&mut mgr, ui.hide_prop);
        mgr.set_display(display.0 as i32, display.1 as i32);
        // Steps 1–2: `InqProperty(UI_Credits_TextArea)` → `InqEnum` → `GetChildRecursive` →
        // `DynamicCast(12)` — a Text, or nothing.
        let text_area = ui
            .mp
            .name_id(b"UI_Credits_TextArea")
            .and_then(|n| match mgr.elements[text_field].inq_property(n) {
                Some(PropValue::Enum(id)) => Some(*id),
                _ => None,
            })
            .and_then(|id| mgr.find_in_subtree(text_field, id))
            .filter(|&e| mgr.elements[e].widget == Widget::Text);
        Ok(Credits {
            mgr,
            picture_field,
            text_field,
            text_area,
            wait_context: None,
            last_picture: 0,
            pictures_prop: Vec::new(),
            num_pictures: 0,
            duration: 0.0,
            end_time: -1.0,
            picture_elements: Vec::new(),
            message3: false,
            text: String::new(),
            loop_counter: 0,
        })
    }

    /// `GetNextPictureID` (§3.8.6): the invalid DataID with no pictures, else the entry at the
    /// cursor, and the cursor advances modulo the count.
    fn next_picture_id(&mut self) -> u32 {
        if self.num_pictures == 0 {
            return 0;
        }
        let id = self
            .pictures_prop
            .get(self.last_picture as usize)
            .copied()
            .unwrap_or(0);
        self.last_picture = (self.last_picture + 1) % self.num_pictures;
        id
    }
}

impl Frontend {
    /// `m_textArea`'s `m_iScrollableHeight` after `RecalculateGlyphList` at its current width:
    /// the wrapped extent plus the margins (`widgets.md` §4.8.3 item 10), laid out in the font
    /// and box the draw uses.
    fn credits_scrollable_height(&mut self) -> Option<i32> {
        let c = self.credits.as_ref()?;
        let ta = c.text_area?;
        let style = {
            let ctx = DrawCtx {
                origin: (0, 0),
                text_props: TextProps::from_master(&self.ui.mp),
                strings: Some(&self.ui.strings),
                cell_chrome: None,
                scopes: &[],
                alpha_of: None,
            };
            ac_ui::draw::resolve_text_style(&ctx, &c.mgr.elements[ta])
        };
        let width = c.mgr.elements[ta].rect.w;
        let text = c.text.clone();
        let atlas = self.ui.font(style.font?)?;
        let fb = ac_ui::text::fallback_for(&atlas, &text, |d| self.ui.font(d));
        let [ml, mr, mt, mb] = style.margins;
        let list = ac_ui::caret::GlyphList::build(
            ac_ui::text::GlyphFonts::new(&atlas, fb.as_deref()),
            &text,
            (width - ml - mr).max(1),
            !style.one_line,
        );
        Some(list.lines.iter().map(|l| l.height).sum::<i32>() + mt + mb)
    }

    /// `gmCreditsUI`'s construction at the mode swap (§3.8.3–§3.8.5): read Ctrl, Alt and Shift
    /// once, as the input manager holds them, build, `Initialize`.
    pub fn build_credits(&mut self, display: (u32, u32)) {
        let (ctrl, alt, shift) = self.left_meta;
        let alternate = ctrl && alt && !shift;
        match Credits::build(&self.ui, display, alternate) {
            Ok(c) => {
                println!(
                    "credits: {} roll (LCtrl {ctrl}, LAlt {alt}, LShift {shift}); text area {:?}",
                    if alternate { "alternate" } else { "default" },
                    c.text_area.map(|t| c.mgr.elements[t].desc.element_id)
                );
                self.credits = Some(c);
                self.credits_initialize();
            }
            Err(e) => {
                // No screen to run: nothing would ever scroll or leave.
                println!("credits: {e}");
            }
        }
    }

    /// `gmCreditsUI::Initialize` (§3.8.5).
    fn credits_initialize(&mut self) {
        let now = self.clock.compute_time();
        let mp = &self.ui.mp;
        let (Some(table_n), Some(dur_n), Some(pics_n), Some(entry_n)) = (
            mp.name_id(b"UI_Credits_StringTable"),
            mp.name_id(b"UI_Credits_Duration"),
            mp.name_id(b"UI_Credits_PictureArray"),
            mp.name_id(b"UICore_Text_entry"),
        ) else {
            return;
        };
        let Some(c) = self.credits.as_mut() else {
            return;
        };
        let Some(ta) = c.text_area else { return };
        // 1. Message 3 — the per-frame tick.
        c.message3 = true;
        // 2. The root's string table; a miss or the invalid DataID returns here.
        let table = match c.mgr.elements[c.text_field].inq_property(table_n) {
            Some(PropValue::DataFile(d)) if *d != 0 => *d,
            _ => return,
        };
        // 3. `ID_Credits1`, `ID_Credits2`, … until the first miss — nothing counts the table.
        let mut n = 1u32;
        let mut text = String::new();
        while let Some(s) = self.ui.strings.get_named(table, &format!("ID_Credits{n}")) {
            text.push_str(&s.render(|_| None));
            n += 1;
        }
        let c = self.credits.as_mut().expect("built");
        c.loop_counter = n;
        c.text = text.clone();
        c.mgr.set_text(ta, entry_n, &text);
        // 4. The text starts one full screen down.
        let h = c.mgr.elements[c.text_field].rect.h;
        let w = c.mgr.elements[c.text_field].rect.w;
        c.mgr.move_to(ta, 0, h);
        // 5. ResizeTo(W, 0) → RecalculateGlyphList → ResizeTo(W, m_iScrollableHeight).
        let bounds = SizeBounds::from_master(&self.ui.mp);
        c.mgr.resize_to(ta, w, 0, bounds);
        let t = self.credits_scrollable_height().unwrap_or(0);
        let c = self.credits.as_mut().expect("built");
        c.mgr.resize_to(ta, w, t, bounds);
        // 6. `m_duration = S · (H + T) / (H + T/L)`, the deadline absolute.
        let s = match c.mgr.elements[c.text_field].inq_property(dur_n) {
            Some(PropValue::Float(bits)) => f32::from_bits(*bits),
            _ => DEFAULT_DURATION,
        };
        let (hf, tf, lf) = (f64::from(h), f64::from(t), f64::from(c.loop_counter));
        c.duration = (f64::from(s) * (hf + tf) / (hf + tf / lf)) as f32;
        c.end_time = now + f64::from(c.duration);
        // 7. The picture array and its count; no picture element yet.
        if let Some(PropValue::Array(items)) = c.mgr.elements[c.picture_field].inq_property(pics_n)
        {
            c.pictures_prop = items
                .iter()
                .filter_map(|p: &BaseProperty| match p.value {
                    Some(PropValue::DataFile(d)) => Some(d),
                    _ => None,
                })
                .collect();
        }
        c.num_pictures = c.pictures_prop.len() as u32;
        println!(
            "credits: table {table:#010x}, {} strings (L = {}), H {h}, T {t}, S {s}, duration {:.3} s, {} pictures",
            c.loop_counter - 1,
            c.loop_counter,
            c.duration,
            c.num_pictures
        );
    }

    /// `gmCreditsUI::Update` = `ScrollPictures(ScrollText())` (§3.8.9), once per frame.
    /// [DERIVED — `client/docs/04-DERIVED.md`: retail reaches `Update` twice a frame (the flow
    /// and its own message-3 listener); §3.8.10 permits one, the second being a no-op except at
    /// the exit instant, whose order §3.8.9 leaves UNKNOWN]
    pub fn tick_credits(&mut self) {
        if self.credits.as_ref().is_some_and(|c| c.message3) {
            let delta = self.credits_scroll_text();
            self.credits_scroll_pictures(delta);
        }
    }

    /// `ScrollText` (§3.8.7): the clock and the exit.
    fn credits_scroll_text(&mut self) -> i32 {
        let now = self.clock.compute_time();
        let Some(c) = self.credits.as_ref() else {
            return 0;
        };
        let Some(ta) = c.text_area else { return 0 };
        let mut p = if c.duration == 0.0 {
            1.0
        } else {
            1.0 - (c.end_time - now) / f64::from(c.duration)
        };
        // `p = min(p, 1.0); p = max(p, 0.0)` — in that order (a NaN leaves as 1.0, where a
        // clamp would keep it).
        #[allow(clippy::manual_clamp)]
        {
            p = p.min(1.0).max(0.0);
        }
        // `RecalculateGlyphList`, every tick.
        let t = self.credits_scrollable_height().unwrap_or(0);
        let c = self.credits.as_mut().expect("checked");
        let h = c.mgr.elements[c.text_field].rect.h;
        let travel = f64::from(h + t);
        let y = h - (travel * p) as i32;
        let delta = screen_y0(&c.mgr, ta) - y;
        c.mgr.move_to(ta, 0, y);
        if p == 1.0 {
            c.message3 = false;
            self.credits_please_wait();
            self.flow.queue_ui_mode(mode::CHARACTERMANAGEMENT);
            return 0;
        }
        delta
    }

    /// `ScrollPictures(delta)` (§3.8.6), retail's sequence including its swap-remove.
    fn credits_scroll_pictures(&mut self, delta: i32) {
        let Some(c) = self.credits.as_ref() else {
            return;
        };
        if c.picture_elements.is_empty() {
            self.credits_add_picture();
        } else {
            let c = self.credits.as_mut().expect("checked");
            for &el in &c.picture_elements.clone() {
                let y = screen_y0(&c.mgr, el) - delta;
                c.mgr.move_to(el, 0, y);
            }
            // 3. The top picture wholly above the screen → remove index 0 BY SWAP, then
            // `AddToDeleteQueue` it.
            let top = c.picture_elements[0];
            if screen_y1(&c.mgr, top) < 0 {
                let last = c.picture_elements.pop().expect("non-empty");
                if !c.picture_elements.is_empty() {
                    c.picture_elements[0] = last;
                }
                c.mgr.remove_from_parent(top);
            }
        }
        // 4. The bottom-of-array picture's top edge above the root's lower edge → one more.
        let Some(c) = self.credits.as_ref() else {
            return;
        };
        if let Some(&last) = c.picture_elements.last() {
            let h = c.mgr.elements[c.picture_field].rect.h;
            if screen_y0(&c.mgr, last) < h {
                self.credits_add_picture();
            }
        }
    }

    /// `CreateAndAddPicture` (§3.8.6): a stack desc with only the id and type 3, a child of
    /// the picture root, placed under the array's last element (or one past the root's
    /// bottom), the next picture bound Blit_Normal and the element sized to the image.
    fn credits_add_picture(&mut self) {
        let Some(c) = self.credits.as_mut() else {
            return;
        };
        fn empty_ih<V>() -> IHash<V> {
            IHash {
                bucket_index: 0,
                entries: Vec::new(),
            }
        }
        let desc = ElementDesc {
            base: StateDesc {
                state_id: 0,
                pass_to_children: false,
                flags: 0,
                properties: empty_ih(),
                media: Vec::new(),
            },
            read_order: 0,
            element_id: PICTURE_ELEMENT,
            etype: FIELD_TYPE,
            base_element: 0,
            base_layout: 0,
            default_state: 0,
            x: 0,
            y: 0,
            width: 0,
            height: 0,
            z_level: 0,
            edges: [0; 4],
            states: empty_ih(),
            children: empty_ih(),
        };
        let Ok(el) = c
            .mgr
            .create_child_in(&self.ui.set, c.picture_field, &desc, LAYOUT)
        else {
            return;
        };
        let y = match c.picture_elements.last() {
            None => c.mgr.elements[c.picture_field].rect.h + 1,
            Some(&last) => screen_y1(&c.mgr, last) + 1,
        };
        c.mgr.move_to(el, 0, y);
        let did = c.next_picture_id();
        c.mgr
            .set_media_image_for_state(el, did, BLIT_NORMAL_WORD, 0);
        let (w, h) = match self.ui.surface(did) {
            Some(ac_dat::texture::DecodedImage::Rgba { width, height, .. }) => (width, height),
            Some(ac_dat::texture::DecodedImage::Jpeg(b)) => {
                ac_dat::jpeg::dimensions(&b).unwrap_or((0, 0))
            }
            None => (0, 0),
        };
        let bounds = SizeBounds::from_master(&self.ui.mp);
        let c = self.credits.as_mut().expect("checked");
        c.mgr.resize_to(el, w as i32, h as i32, bounds);
        c.mgr.make_root_dirty_here(el);
        c.picture_elements.push(el);
    }

    /// `MakePleaseWaitDialog` (§3.8.7): type 2 over *"Please wait ..."*, its context into
    /// `m_waitContext` (a second call overwrites it, as retail's does).
    fn credits_please_wait(&mut self) {
        let text = self
            .ui
            .strings
            .get_named(WAIT_TABLE, WAIT_KEY)
            .map(|e| e.render(|_| None))
            .unwrap_or_default();
        let ctx = self.make_latched_dialog(
            ac_ui::dialog::DialogRequest::wait(text),
            "credits please-wait",
        );
        if let Some(c) = self.credits.as_mut() {
            c.wait_context = ctx;
        }
    }

    /// `gmCreditsUI::OnAction` (§3.8.8): consumes every action, reads nothing off it.
    pub fn credits_on_action(&mut self) {
        if let Some(c) = self.credits.as_mut() {
            c.message3 = false;
        }
        self.credits_please_wait();
        self.flow.queue_ui_mode(mode::CHARACTERMANAGEMENT);
    }

    /// `~gmCreditsUI` (§3.8.10): both roots go with the object; `CloseDialog(m_waitContext)`.
    pub fn teardown_credits(&mut self) {
        if let Some(c) = self.credits.take() {
            if let Some(ctx) = c.wait_context {
                let display = self.dialog_display();
                let before = self.open_dialog_contexts();
                let _ =
                    self.dialogs
                        .close(&self.ui.set, display, ctx, ac_ui::dialog::DialogResult::No);
                // The wait box's root hide (`framework.md` §3.14.1.1 item 5; item POP6).
                self.dialog_roots_changed(&before);
            }
        }
    }

    /// The screen's draw list: the picture root, then the text root.
    pub fn credits_items(&self) -> Option<Vec<DrawItem>> {
        let c = self.credits.as_ref()?;
        let ctx = DrawCtx {
            origin: (0, 0),
            text_props: TextProps::from_master(&self.ui.mp),
            strings: Some(&self.ui.strings),
            cell_chrome: None,
            scopes: &[],
            alpha_of: None,
        };
        let mut items = build_draw_list(&c.mgr, c.picture_field, &ac_ui::binding::NoBindings, &ctx);
        items.extend(build_draw_list(
            &c.mgr,
            c.text_field,
            &ac_ui::binding::NoBindings,
            &ctx,
        ));
        Some(items)
    }
}

//! The barber — `gmBarberUI`, `ui/barber.md` (A·R466 / A·R467), item BARBER1.
//!
//! The panel is `classic_smartbox`'s child `0x10000598` (layout `0x21000068` `classic_barber`),
//! authored hidden; ONLY the arrival of `0x0075` StartBarber shows it (§1): `InitializePage` with
//! the payload's words (§3 — the creator's `CharGenState` randomized, the player's heritage and
//! gender, a new `gmCG3DView`, the heritage arms, §2.1's seven lookups, the option row), the
//! view's `Update`, `SetVisible(1)`. The rows, the colour wheel and the preview are the creator's
//! own machinery ([`crate::play::appearance::WheelHost`], [`crate::play::cgview::CgView`],
//! [`crate::chargen::spin_part`]); the lookups, the generator and Apply's tables are
//! [`ac_character::barber`]. Apply (§5 / §5.1): the local effects, then `0x0311` only when the
//! generator succeeded, then hide; Cancel hides and sends nothing. There is no close button.

use ac_character::barber::{self as law, BarberWords};
use ac_character::chargen::{CharGenState, CharGenTables, ClothingRecords};
use ac_proto::outbound::ActionPayload;
use ac_ui::tree::{STATE_CHECKED, STATE_GHOSTED, STATE_NORMAL};

use super::app::App;
use crate::play::appearance::{ColourWheel, WheelHost, EYES, HAIR, MOUTH, NOSE, SKIN};
use crate::play::cgview::{CgView, PREVIEW_HEADING, ROTATE_PERIOD};

/// `classic_smartbox`'s child `0x10000598` — the barber panel instance (§1, `panels.md` §5.3).
pub const PANEL: u32 = 0x1000_0598;
/// The five part rows **Hair Style / Eyes / Nose / Mouth / Skin** (`m_pHairSpin` …
/// `m_pSkinSpin`, §3), by `EParts` − 1.
pub const ROWS: [u32; 5] = [
    0x1000_059E,
    0x1000_059F,
    0x1000_05A0,
    0x1000_05A1,
    0x1000_05A2,
];
/// The Viewport `m_pViewport` (type `0xD`, §3).
pub const VIEWPORT: u32 = 0x1000_059B;
/// `m_pRotateClockButton` / `m_pRotateCounterClockButton` (§3).
pub const ROTATE_CLOCK: u32 = 0x1000_05A4;
pub const ROTATE_COUNTER_CLOCK: u32 = 0x1000_05A5;
/// `m_pOption{1,2,3}Checkbox` (§3) — only the first is ever shown.
pub const OPTIONS: [u32; 3] = [0x1000_05C9, 0x1000_05CA, 0x1000_05CB];
/// `m_pCancelButton` / `m_pApplyButton` (§3).
pub const CANCEL: u32 = 0x1000_05A7;
pub const APPLY: u32 = 0x1000_05A6;
/// The option-row keys' table (§3 step 6: keys in `0x23000001`).
const OPTION_STRINGS: u32 = 0x2300_0001;
/// §3 step 3's camera, and step 4's for Gear Knight / Olthoi.
pub const CAMERA: [f32; 3] = [0.0, -0.65, 1.7];
pub const CAMERA_GEAR_OLTHOI: [f32; 3] = [0.0, -0.8, 1.5];
/// §3 step 6: Apply / Cancel's positions with the option row shown, and without it.
const APPLY_AT: [(i32, i32); 2] = [(352, 298), (352, 274)];
const CANCEL_AT: [(i32, i32); 2] = [(232, 298), (232, 274)];
/// §3 step 4: the Skin row moved up for Gear Knight / Olthoi.
const SKIN_ROW_GEAR_Y: i32 = 88;

/// The `CHAR_GEN` record and the CLOTHING records the creator state and its preview read —
/// loaded on the first `0x0075` (the creator's own loaders, [`crate::play::frontend`]).
pub struct BarberData {
    pub cg: ac_dat::chargen::CharGenData,
    pub clothing: ac_character::chargen::ClothingColourTables,
    pub records: ClothingRecords,
}

/// `gmBarberUI`'s members.
#[derive(Default)]
pub struct BarberPanel {
    pub data: Option<BarberData>,
    /// The shared `CharGenState` (§3 step 1) — the creator's type.
    pub state: Option<CharGenState>,
    /// `m_tColorWheel[9]` and its selection (§3, the creator's [`ColourWheel`]).
    pub colour: ColourWheel,
    /// The `gmCG3DView` on the Viewport — a new one per arrival (§3 step 3).
    pub view: CgView,
    /// The previous preview draw's clock (the sequence's advance).
    pub view_clock: Option<f64>,
    /// The rotation (§4): +1 clockwise, −1 counter-clockwise, 0 stopped; and the clock its
    /// per-tick step is measured from.
    pub rotate: i32,
    pub rotate_clock: f64,
    /// The CRT `rand()` `RandomizeCharacter` rolls through (the creator's).
    pub rng: Option<crate::chargen::CrtRandom>,
}

/// The heritages whose Nose / Mouth rows hide and whose rows relabel (§3 step 4).
fn gear_or_olthoi(heritage: u32) -> bool {
    matches!(
        heritage,
        law::GEAR_KNIGHT | law::OLTHOI | law::OLTHOI_SPITTER
    )
}

impl App {
    /// The panel's element, when the gameplay tree has it.
    fn barber_root(&self) -> Option<usize> {
        self.ui.index_of(PANEL)
    }

    fn barber_el(&self, id: u32) -> Option<usize> {
        let root = self.barber_root()?;
        self.ui.gameplay.find_in_subtree(root, id)
    }

    /// Whether the panel shows.
    pub fn barber_shown(&self) -> bool {
        self.barber_root()
            .is_some_and(|i| self.ui.gameplay.is_shown(i))
    }

    /// The player's own `PropertyInt` (`0xBC` heritage, `0x71` gender — §2).
    fn barber_player_int(&self, id: u32) -> u32 {
        self.session
            .player_properties()
            .and_then(|p| p.ints.get(&id).copied())
            .and_then(|v| u32::try_from(v).ok())
            .unwrap_or(0)
    }

    /// The `CHAR_GEN` record and the CLOTHING records, loaded once.
    fn barber_load(&mut self) -> bool {
        if self.barber.data.is_some() {
            return true;
        }
        let install = self.args.install.clone();
        match crate::play::frontend::load_chargen_record(&install) {
            Ok(cg) => {
                let (clothing, records) =
                    crate::play::frontend::load_clothing_colour_tables(&install, &cg);
                self.barber.data = Some(BarberData {
                    cg,
                    clothing,
                    records,
                });
                true
            }
            Err(e) => {
                self.log(&format!("barber: {e} — the panel cannot open"));
                false
            }
        }
    }

    /// The panel's [`WheelHost`] for one call (the gameplay tree, scoped to the panel).
    fn barber_with_wheel<R>(&mut self, f: impl FnOnce(&mut WheelHost<'_, '_>) -> R) -> Option<R> {
        let scope = self.barber_root()?;
        let data = self.barber.data.as_ref()?;
        let state = self.barber.state.as_mut()?;
        let tables = CharGenTables {
            chargen: &data.cg,
            skills: &self.tables.skills,
            clothing: Some(&data.clothing),
        };
        let mut host = WheelHost {
            mgr: &mut self.ui.gameplay,
            scope: Some(scope),
            cw: &mut self.barber.colour,
            state,
            tables: &tables,
            portal: &mut self.ui.portal,
            scroll: self.ui.wprops.map(|w| w.scroll),
        };
        Some(f(&mut host))
    }

    /// `SetSelection(part)` on the barber's wheel (§4 row 1, `ui/frontend.md` §6.10.1's code).
    fn barber_set_selection(&mut self, part: u32) {
        self.barber_with_wheel(|w| w.set_selection(part, &ROWS));
    }

    /// The preview's `gmCG3DView::Update` (`ui/frontend.md` §6.17.2).
    pub fn barber_view_update(&mut self) {
        let (Some(data), Some(state)) = (self.barber.data.as_ref(), self.barber.state.as_ref())
        else {
            return;
        };
        let tables = CharGenTables {
            chargen: &data.cg,
            skills: &self.tables.skills,
            clothing: Some(&data.clothing),
        };
        self.barber
            .view
            .update(state, &tables, &data.records, &mut self.dats);
    }

    /// `RecvNotice_StartBarberNotice` (§1 step 3): `InitializePage(words)`, the view's `Update`,
    /// `SetVisible(1)`.
    pub fn barber_start(&mut self, words: BarberWords) {
        if self.barber_root().is_none() {
            self.log("barber: 0x0075 — the gameplay tree has no 0x10000598");
            return;
        }
        if !self.barber_load() {
            return;
        }
        self.barber_initialize_page(&words);
        self.barber_view_update();
        if let Some(i) = self.barber_root() {
            self.ui.gameplay.set_visible(i, true);
        }
        self.log(&format!(
            "barber: 0x0075 — shown (heritage {}, gender {})",
            self.barber_player_int(crate::panels::prop_ints::HERITAGE_GROUP),
            self.barber_player_int(crate::panels::prop_ints::GENDER)
        ));
    }

    /// `gmBarberUI::InitializePage` (§3 steps 1–6, §2.1).
    fn barber_initialize_page(&mut self, words: &BarberWords) {
        let heritage = self.barber_player_int(crate::panels::prop_ints::HERITAGE_GROUP);
        let gender = self.barber_player_int(crate::panels::prop_ints::GENDER);
        // 1. the shared state randomized (`RandomizeCharacter(true)`), headgear −1, then the
        // player's gender and heritage (`ui/frontend.md` §6.10.4's table: gender before
        // `SetHeritageGroup`). `SetupParts` sizes the rows — the counts are the record's.
        {
            let Some(data) = self.barber.data.as_ref() else {
                return;
            };
            let tables = CharGenTables {
                chargen: &data.cg,
                skills: &self.tables.skills,
                clothing: Some(&data.clothing),
            };
            let rng = self
                .barber
                .rng
                .get_or_insert_with(crate::chargen::CrtRandom::from_clock);
            let state = self
                .barber
                .state
                .get_or_insert_with(|| CharGenState::new(&tables, rng));
            state.randomize_character(&tables, true, rng);
            state.set_headgear_style(&tables, -1);
            state.set_gender(&tables, gender);
            state.set_heritage_group(&tables, heritage, rng);
        }
        // 2. the skin row's arrows ghosted — skin is chosen on the wheel only.
        self.barber_ghost_arrows(SKIN, true);
        // 3. a new `gmCG3DView`: heading 180, the camera, the doll's light, sharp mode.
        let gear = gear_or_olthoi(heritage);
        self.barber.view = CgView::default();
        self.barber.view_clock = None;
        self.barber.rotate = 0;
        if let (Some(data), Some(state)) = (self.barber.data.as_ref(), self.barber.state.as_ref()) {
            let tables = CharGenTables {
                chargen: &data.cg,
                skills: &self.tables.skills,
                clothing: Some(&data.clothing),
            };
            self.barber.view.initialize(state, &tables);
        }
        self.barber.view.set_player_heading(PREVIEW_HEADING);
        // 4. Gear Knight / Olthoi: their camera, Nose and Mouth hidden, Skin up to y 88, the
        // rows relabelled, the Eyes arrows ghosted.
        self.barber
            .view
            .set_camera(if gear { CAMERA_GEAR_OLTHOI } else { CAMERA });
        if gear {
            for part in [NOSE, MOUTH] {
                if let Some(i) = self.barber_el(ROWS[part as usize - 1]) {
                    self.ui.gameplay.set_visible(i, false);
                }
            }
            if let Some(i) = self.barber_el(ROWS[SKIN as usize - 1]) {
                let x = self.ui.gameplay.elements[i].rect.x;
                self.ui.gameplay.move_to(i, x, SKIN_ROW_GEAR_Y);
            }
            let prefix = if heritage == law::GEAR_KNIGHT {
                "ID_CharGen_GearText_"
            } else {
                "ID_CharGen_OlthoiText_"
            };
            for (part, suffix) in [
                (HAIR, "HairButton"),
                (EYES, "EyesButton"),
                (SKIN, "SkinButton"),
            ] {
                let text =
                    crate::play::frontend::CharGen::text(&self.ui, &format!("{prefix}{suffix}"));
                self.barber_set_text(ROWS[part as usize - 1], &text);
            }
            self.barber_ghost_arrows(EYES, true);
        }
        // 5. the seven lookups (§2.1), then each row selected — hair, eyes, nose, mouth, hair.
        if let (Some(data), Some(state)) = (self.barber.data.as_ref(), self.barber.state.as_mut()) {
            let tables = CharGenTables {
                chargen: &data.cg,
                skills: &self.tables.skills,
                clothing: Some(&data.clothing),
            };
            let dats = &mut self.dats;
            law::apply_lookups(state, &tables, words, |d| {
                crate::play::cgview::load_palset(dats, ac_types::DataId::new(d))
            });
        }
        for part in [HAIR, EYES, NOSE, MOUTH, HAIR] {
            self.barber_set_selection(part);
        }
        // 6. the option row.
        let row = law::option_row(heritage, words);
        for (k, id) in OPTIONS.iter().enumerate() {
            if let Some(i) = self.barber_el(*id) {
                self.ui.gameplay.set_visible(i, k == 0 && row.is_some());
            }
        }
        if let Some((key, on)) = row {
            let text = self
                .ui
                .strings
                .get_named(OPTION_STRINGS, key)
                .map(|e| e.render(|_| None))
                .unwrap_or_default();
            self.barber_set_text(OPTIONS[0], &text);
            if let Some(i) = self.barber_el(OPTIONS[0]) {
                self.ui
                    .gameplay
                    .set_button_state(i, if on { STATE_CHECKED } else { STATE_NORMAL });
            }
            if matches!(heritage, law::UNDEAD | law::UMBRAEN | law::PENUMBRAEN) {
                self.barber.view.alternate_setup = words.did(14);
            }
        }
        let k = usize::from(row.is_none());
        for (id, at) in [(APPLY, APPLY_AT[k]), (CANCEL, CANCEL_AT[k])] {
            if let Some(i) = self.barber_el(id) {
                self.ui.gameplay.move_to(i, at.0, at.1);
            }
        }
    }

    /// `SetText` on one of the panel's elements, in its authored look.
    fn barber_set_text(&mut self, id: u32, text: &str) {
        let (Some(e), Some(entry)) = (self.barber_el(id), self.ui.text_props().map(|t| t.entry))
        else {
            return;
        };
        self.ui.gameplay.set_text(e, entry, text);
    }

    /// A row's two arrows ghosted (`UICore_Button_ghosted` `0xD`).
    fn barber_ghost_arrows(&mut self, part: u32, ghost: bool) {
        let Some(row) = self.barber_el(ROWS[part as usize - 1]) else {
            return;
        };
        for arrow in [
            crate::chargen::appearance::ARROW_LEFT,
            crate::chargen::appearance::ARROW_RIGHT,
        ] {
            if let Some(a) = self.ui.gameplay.find_in_subtree(row, arrow) {
                self.ui
                    .gameplay
                    .set_button_state(a, if ghost { STATE_GHOSTED } else { STATE_NORMAL });
            }
        }
    }

    /// The part (`EParts` 1..5) whose row holds `element`.
    fn barber_part_of(&self, element: usize) -> Option<u32> {
        ROWS.iter().enumerate().find_map(|(k, id)| {
            let r = self.barber_el(*id)?;
            (r == element || self.ui.gameplay.is_descendant(element, r)).then_some(k as u32 + 1)
        })
    }

    /// `gmBarberUI::ListenToElementMessage` message 1 (§4). Answers whether `element` was the
    /// panel's.
    pub fn barber_button_press(&mut self, element: usize) -> bool {
        if !self.barber_shown() {
            return false;
        }
        let id = self.ui.gameplay.elements[element].desc.element_id;
        let own = |app: &App, id: u32| {
            app.barber_el(id)
                .is_some_and(|b| b == element || app.ui.gameplay.is_descendant(element, b))
        };
        if own(self, APPLY) {
            self.barber_apply();
            return true;
        }
        if own(self, CANCEL) {
            // Cancel: `SetVisible(0)`; nothing is sent.
            self.barber_hide();
            self.log("barber: Cancel — hidden, nothing sent");
            return true;
        }
        if own(self, ROTATE_CLOCK) || own(self, ROTATE_COUNTER_CLOCK) {
            let dir = if own(self, ROTATE_CLOCK) { 1 } else { -1 };
            if self.barber.rotate == dir {
                self.barber.rotate = 0;
            } else {
                self.barber.rotate = dir;
                self.barber.rotate_clock = self.now();
            }
            return true;
        }
        if own(self, OPTIONS[0]) {
            self.barber_option_clicked();
            return true;
        }
        // A colour spot — only while k < the current part's colour count.
        if let Some(k) = crate::chargen::appearance::SWATCHES
            .iter()
            .position(|s| *s == id)
            .filter(|_| {
                self.barber_root()
                    .is_some_and(|r| self.ui.gameplay.is_descendant(element, r))
            })
        {
            if (k as i32) < self.barber.colour.colors {
                self.barber_with_wheel(|w| w.set_color(k as i32));
                self.barber_view_update();
            }
            return true;
        }
        // A part row, or one of its arrows: the arrow steps the row (wrapping), then re-select.
        let Some(part) = self.barber_part_of(element) else {
            return false;
        };
        let step = if id == crate::chargen::appearance::ARROW_LEFT {
            Some(-1)
        } else if id == crate::chargen::appearance::ARROW_RIGHT {
            Some(1)
        } else {
            None
        };
        if let (Some(d), Some(data), Some(state)) =
            (step, self.barber.data.as_ref(), self.barber.state.as_mut())
        {
            if part == SKIN {
                return true;
            }
            let tables = CharGenTables {
                chargen: &data.cg,
                skills: &self.tables.skills,
                clothing: Some(&data.clothing),
            };
            crate::chargen::spin_part(state, &tables, part, d);
        }
        self.barber_set_selection(part);
        self.barber_view_update();
        true
    }

    /// The shade scrollbar's message 10 (§4): `SetShade(value × 0.001` clamped to [0, 1]`)`.
    pub fn barber_scrolled(&mut self, element: usize, param: u32) -> bool {
        if !self.barber_shown()
            || self.barber_el(crate::chargen::appearance::SHADE) != Some(element)
        {
            return false;
        }
        let v = (f64::from(param) * 0.001).clamp(0.0, 1.0);
        self.barber_with_wheel(|w| w.set_shade(v));
        self.barber_view_update();
        true
    }

    /// The option checkbox's arm (§4, §5.1's preview rule): re-pick the preview body for the
    /// box's state from `GetSetupID`; the result, when not 0, becomes the alternate setup.
    fn barber_option_clicked(&mut self) {
        let box_on = self.barber_option_on();
        let (Some(data), Some(state)) = (self.barber.data.as_ref(), self.barber.state.as_ref())
        else {
            return;
        };
        let tables = CharGenTables {
            chargen: &data.cg,
            skills: &self.tables.skills,
            clothing: Some(&data.clothing),
        };
        let current = state.get_setup_id(&tables);
        let s = law::preview_setup(state.heritage_group, state.gender, box_on, current);
        if s != 0 {
            self.barber.view.alternate_setup = s;
            self.barber_view_update();
        }
    }

    /// The option box's state — on = state 6 (the Button's highlighted attribute).
    fn barber_option_on(&self) -> bool {
        self.barber_el(OPTIONS[0])
            .is_some_and(|i| self.ui.gameplay.elements[i].highlighted)
    }

    /// `SetVisible(0)` — Apply's and Cancel's exit.
    fn barber_hide(&mut self) {
        if let Some(i) = self.barber_root() {
            self.ui.gameplay.set_visible(i, false);
        }
        self.barber.rotate = 0;
    }

    /// **Apply** (§5 / §5.1), in the body's order: the hair textures, the Empyrean motion table,
    /// the setup table with the particle / script effects, then the generator and — only if it
    /// succeeded — `0x0311`; the panel hides either way.
    fn barber_apply(&mut self) {
        let box_on = self.barber_option_on();
        // Step 3 — word 14 and the script, from `GetSetupID` (§5.1's table).
        let (heritage, gender, setup, script) =
            match (self.barber.data.as_ref(), self.barber.state.as_ref()) {
                (Some(data), Some(state)) => {
                    let tables = CharGenTables {
                        chargen: &data.cg,
                        skills: &self.tables.skills,
                        clothing: Some(&data.clothing),
                    };
                    let (h, g) = (state.heritage_group, state.gender);
                    let (setup, script) =
                        law::apply_setup(h, g, box_on, state.get_setup_id(&tables));
                    (h, g, setup, script)
                }
                _ => {
                    self.barber_hide();
                    return;
                }
            };
        let me = self.session.player_id().map(|p| p.0);
        // Step 4 — the local effects on the player's own object.
        if let Some(me) = me {
            if heritage == law::EMPYREAN {
                self.set_player_motion_table(me, law::empyrean_motion_table(gender, box_on));
            }
            if matches!(heritage, law::UNDEAD | law::UMBRAEN | law::PENUMBRAEN) {
                for c in self.effects.destroy_particle_manager(me) {
                    self.apply_effect_change(c);
                }
                if script != 0 {
                    let now = self.now();
                    self.effects
                        .play_script(&mut self.dats.portal(), me, script, now);
                }
            }
        }
        // Step 1 + 5 — the generator, then the send only if it succeeded.
        let generated = {
            let data = self.barber.data.as_ref();
            let state = self.barber.state.as_ref();
            match (data, state) {
                (Some(data), Some(state)) => {
                    let tables = CharGenTables {
                        chargen: &data.cg,
                        skills: &self.tables.skills,
                        clothing: Some(&data.clothing),
                    };
                    let dats = &mut self.dats;
                    law::generate_base_appearance_data(state, &tables, |d| {
                        crate::play::cgview::load_palset(dats, ac_types::DataId::new(d))
                    })
                    .map(|a| law::finish_words(state, &tables, &a, setup, box_on))
                }
                _ => None,
            }
        };
        match generated {
            Some(w) => {
                self.log(&format!(
                    "-> 0x0311 FinishBarber {:08x?} {} {}",
                    w.dids, w.option1, w.option2
                ));
                self.send_payload(&ActionPayload::FinishBarber {
                    dids: w.dids,
                    option1: w.option1,
                    option2: w.option2,
                });
            }
            None => self.log("barber: Apply — the generation failed; nothing sent"),
        }
        self.barber_hide();
    }

    /// The panel's global message 3 (§4): while turning, the heading moves 360° per 3.0 s,
    /// wrapped to [0, 360].
    pub fn barber_tick(&mut self) {
        if self.barber.rotate == 0 {
            return;
        }
        let now = self.now();
        let b = &mut self.barber;
        let elapsed = now - b.rotate_clock;
        b.rotate_clock = now;
        let step = (elapsed / ROTATE_PERIOD * 360.0) as f32;
        let mut h = b.view.heading + b.rotate as f32 * step;
        if h < 0.0 {
            h += 360.0;
        }
        if h > 360.0 {
            h -= 360.0;
        }
        b.view.set_player_heading(h);
    }

    /// The barber Viewport's hole for this frame (`ui/widgets.md` §4.7): the scene made or
    /// kept, ticked and aimed at the element's box. `false` when the panel is hidden or the
    /// scene is empty (no render, no clear — the panel shows).
    pub fn barber_prepare_view(&mut self, format: wgpu::TextureFormat, target: (u32, u32)) -> bool {
        let Some(el) = self.barber_el(VIEWPORT) else {
            return false;
        };
        if !self.ui.gameplay.is_shown(el) {
            return false;
        }
        let now = self.now();
        let prefs = self.render_prefs().texture_prefs();
        let fog = self.atmos.fog.ui_scene_state();
        let Some(g) = self.gfx.as_ref() else {
            return false;
        };
        let dt = self.barber.view_clock.map_or(0.0, |t| (now - t) as f32);
        self.barber.view_clock = Some(now);
        let view = &mut self.barber.view;
        view.advance(dt);
        if !view.prepare(&mut self.dats, &g.device, &g.queue, prefs, format, fog, now) {
            return false;
        }
        // The model is made from a Setup with no sequence (`Initialize` / `Update`), so no
        // animation hook fires; nothing to sound.
        view.sounds.clear();
        // Item TEXV1: the preview's script hook 23 / 24 into the one registry; this frame's
        // totals to its renderer.
        for (g, u, v) in view.take_tex_velocities() {
            self.atmos.gfx_velocities.add(g, u, v);
        }
        view.set_uv_deltas(&self.atmos.uv_deltas());
        let r = self.ui.gameplay.abs_rect(el);
        let full = (r.x, r.y, r.w.max(1), r.h.max(1));
        let Some(part) = crate::play::doll::hole_part(full, target) else {
            return false;
        };
        view.aim(&g.queue, full, part);
        true
    }
}

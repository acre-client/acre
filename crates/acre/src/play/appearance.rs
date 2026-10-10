//! The creator's Appearance page — `gmCGAppearancePage`, `ui/frontend.md` §6.10 / §6.10.1 /
//! §6.10.2 (A·R336), item CG2.
//!
//! Nine spinner rows (`EParts` 1..9: hair, eyes, nose, mouth, skin, headgear, shirt, trousers,
//! footwear) in two exclusive groups (Face, Clothes); a row is selected by clicking it or either
//! arrow (`SetSelection`), which rebuilds the nine-slot colour wheel (§6.10.1's averages), draws
//! the swatches and the gradient disk, and puts the part's shade on the bar. The page's half of
//! the 3-D preview (§6.17.3: the zoom, the rotation, where Start / Stop run) is at the bottom;
//! the view itself is [`crate::play::cgview`] (item CG3). `InitializePage`'s once-per-creator gender flip
//! (`SetGender`, §6.10.4) is item CG4's.
//!
//! **One wheel, two pages** (§6.10.1's warning; `ui/barber.md` §4, item BARBER1): `gmBarberUI`'s
//! `SetSelection` / `DoColorSpots` / `DoGradDisk` / `SetColor` / `SetShade` are the same code
//! against the same wheel layout, so the bodies are [`WheelHost`]'s — the creator and the barber
//! ([`crate::play::barber`]) each hand it their own tree, rows and state.

use ac_character::chargen::{CharGenState, CharGenTables, ClothingSlot};
use ac_dat::container::Container;
use ac_types::DataId;
use ac_ui::binding::{IconComposite, RegionImage};
use ac_ui::input::ScrollProps;
use ac_ui::tree::UiManager;

use super::frontend::Frontend;
use crate::chargen;

/// §6.10.2 (c): the gender and mode Buttons' two states — the heritage page's.
pub const STATE_LIT: u32 = 0x1000_0017;
pub const STATE_UNLIT: u32 = 0x1000_0016;
/// §6.10.2 (a)/(c): the two spinner groups.
pub const GROUP_FACE: u32 = 0x1000_03AE;
pub const GROUP_CLOTHES: u32 = 0x1000_03B4;
/// `m_iHoldheadgear`'s constructor value (§6.10.2 (c)).
pub const HOLD_NONE: i32 = -999;
/// A row's two looks (§6.10.2 (a)): 1 not selected, 6 selected.
const ROW_UNSELECTED: u32 = 1;
const ROW_SELECTED: u32 = 6;
/// §6.10.1's four UIASSET pictures (`dat/didmapper.md` §3.4, DB type 0x0C), by enum.
const UIASSET_COLOR_BULLET: u32 = 0x1000_000D;
const UIASSET_COLOR_RING: u32 = 0x1000_000E;
const UIASSET_COLOR_EMPTY: u32 = 0x1000_000F;
const UIASSET_GRADIENT_PLUG: u32 = 0x1000_0010;

pub const HAIR: u32 = 1;
pub const EYES: u32 = 2;
pub const NOSE: u32 = 3;
pub const MOUTH: u32 = 4;
pub const SKIN: u32 = 5;
pub const HEADGEAR: u32 = 6;

/// Heritage groups §6.10.2 (a)/(c) branches on.
const GEAR_KNIGHT: u32 = 6;
const OLTHOI_SOLDIER: u32 = 12;
const OLTHOI_SPITTER: u32 = 13;

/// The colour wheel's members — `m_tColorWheel[9]` and the selection they show (§6.10.1), the
/// same in `gmCGAppearancePage` and `gmBarberUI`.
#[derive(Debug, Clone, Default)]
pub struct ColourWheel {
    /// `SetSelection`'s part (`EParts`), 0 before the first.
    pub selected: u32,
    /// The selected part's colour count (`m_tChoices[part].iNumColors`).
    pub colors: i32,
    /// The pointer shown (`SetColor`'s index), `None` before one.
    pub pointer: Option<usize>,
    /// The nine-slot colour wheel of the selected part (§6.10.1), packed `0xRRGGBB`.
    pub wheel: [u32; 9],
    /// The four UIASSET pictures, resolved on first use.
    pub assets: Option<[Option<u32>; 4]>,
}

/// The page's own members (`gmCGAppearancePage`, §6.10.2).
#[derive(Debug, Clone)]
pub struct AppearancePage {
    /// The colour wheel ([`ColourWheel`]).
    pub colour: ColourWheel,
    /// `m_iHoldheadgear` (+0x674): the hat Face mode took off.
    pub hold_headgear: i32,
    /// `m_LastHeritageGroup` (+0x6F0).
    /// [DERIVED — §6.10.2 (f): the constructor never writes it and its first read is
    /// `InitializePage`'s `Update`; retail reads whatever the allocation held. Ours starts at 0.]
    pub last_heritage: u32,
    /// `Update`'s three written row labels (part, text) — the page's repaint writes them.
    pub labels: Vec<(u32, String)>,
    /// §6.17.3 (item CG3): `m_bZoomedIn`, and the camera's current / start / target positions
    /// (the direction is (0, 0, 0) throughout).
    pub zoomed_in: bool,
    pub cam_current: [f32; 3],
    pub cam_start: [f32; 3],
    pub cam_target: [f32; 3],
    /// The armed 0.6 s move: `Some(None)` is the −0.1 sentinel the first tick turns into
    /// `Some(Some(start))`.
    pub zoom_move: Option<Option<f64>>,
    /// The rotation: +1 heading increasing (`0x10000323`), −1 decreasing (`0x10000324`), 0 off;
    /// and the clock its per-frame step is measured from.
    pub rotate: i32,
    pub rotate_clock: f64,
}

impl Default for AppearancePage {
    fn default() -> Self {
        AppearancePage {
            colour: ColourWheel::default(),
            hold_headgear: HOLD_NONE,
            last_heritage: 0,
            labels: Vec::new(),
            zoomed_in: false,
            cam_current: [0.0; 3],
            cam_start: [0.0; 3],
            cam_target: [0.0; 3],
            zoom_move: None,
            rotate: 0,
            rotate_clock: 0.0,
        }
    }
}

fn slot_of(part: u32) -> Option<ClothingSlot> {
    match part {
        6 => Some(ClothingSlot::Headgear),
        7 => Some(ClothingSlot::Shirt),
        8 => Some(ClothingSlot::Trousers),
        9 => Some(ClothingSlot::Footwear),
        _ => None,
    }
}

/// `ClientCharGenState::GetColorFromPal(palDID, i)` (§6.10.1): the palette's colour `i`; a palette
/// that will not load answers 0.
/// [DERIVED — `Palette::get_color32` has no bounds check and every caller owes the range test;
/// an index past the palette reads 0 here]
fn color_from_pal(portal: &mut Container<ac_dat::container::DatFile>, pal: u32, i: u32) -> u32 {
    let Ok(Some(e)) = portal.lookup(DataId(pal)) else {
        return 0;
    };
    let Ok(bytes) = portal.read(&e) else { return 0 };
    ac_dat::texture::Palette::parse(&bytes)
        .ok()
        .and_then(|p| p.colors.get(i as usize).copied())
        .unwrap_or(0)
}

/// A PalSet's palettes (`PalSet::GetPaletteID_Integral` over `[0, num_pals)`).
fn palset_palettes(portal: &mut Container<ac_dat::container::DatFile>, set: u32) -> Vec<u32> {
    let Ok(Some(e)) = portal.lookup(DataId(set)) else {
        return Vec::new();
    };
    let Ok(bytes) = portal.read(&e) else {
        return Vec::new();
    };
    ac_dat::texture::PalSet::parse(&bytes)
        .map(|s| s.palettes.iter().map(|d| d.0).collect())
        .unwrap_or_default()
}

/// §6.10.1's swatch colour: the average, over every palette of the PalSet, of that palette's
/// colour at the row's probe index — each channel summed and divided unsigned (truncating).
fn palset_average(portal: &mut Container<ac_dat::container::DatFile>, set: u32, probe: u32) -> u32 {
    let pals = palset_palettes(portal, set);
    if pals.is_empty() {
        return 0;
    }
    let (mut r, mut g, mut b) = (0u32, 0u32, 0u32);
    for p in &pals {
        let argb = color_from_pal(portal, *p, probe);
        r += (argb >> 16) & 0xFF;
        g += (argb >> 8) & 0xFF;
        b += argb & 0xFF;
    }
    let n = pals.len() as u32;
    ((r / n) << 16) | ((g / n) << 8) | (b / n)
}

/// The wheel's host for one call — `gmCGAppearancePage`'s or `gmBarberUI`'s: the tree the
/// wheel's elements live in, the state its colours read and write, the DAT the swatches sample.
/// The bodies are the ones both classes call (§6.10.1's four `GetColorFromPal` call sites);
/// the 3-D view's `Update` that ends `SetColor` / `SetShade` is the caller's.
pub struct WheelHost<'a, 't> {
    pub mgr: &'a mut UiManager,
    /// The subtree the wheel's elements are found under — `None` for the creator's own tree,
    /// the barber's root in the gameplay tree.
    pub scope: Option<usize>,
    pub cw: &'a mut ColourWheel,
    pub state: &'a mut CharGenState,
    pub tables: &'a CharGenTables<'t>,
    pub portal: &'a mut Container<ac_dat::container::DatFile>,
    /// The Scrollbar's properties (`SetShade`'s bar write); `None` before they are read.
    pub scroll: Option<ScrollProps>,
}

impl WheelHost<'_, '_> {
    fn el(&self, id: u32) -> Option<usize> {
        match self.scope {
            Some(root) => self.mgr.find_in_subtree(root, id),
            None => self.mgr.get_element(id),
        }
    }

    /// The four UIASSET pictures (`ColorBullet`, `ColorRing`, `ColorEmpty`, `GradientPlug`),
    /// through the master map → the UIASSET mapper (`dat/didmapper.md` §3.4).
    pub fn assets(&mut self) -> [Option<u32>; 4] {
        if let Some(a) = self.cw.assets {
            return a;
        }
        let map = ac_dat::didmapper::mapper(self.portal, ac_dat::didmapper::MAP_UIASSET);
        let get = |id: u32| map.as_ref().and_then(|m| m.did_for(id));
        let a = [
            get(UIASSET_COLOR_BULLET),
            get(UIASSET_COLOR_RING),
            get(UIASSET_COLOR_EMPTY),
            get(UIASSET_GRADIENT_PLUG),
        ];
        self.cw.assets = Some(a);
        a
    }

    /// `SetSelection(part)` (§6.10.2 (b)): store; state 1 on the previous row, 6 on the new
    /// (`rows[part − 1]` is the part's row element); hide the nine pointers, show the nine swatch
    /// regions; rebuild the wheel (§6.10.1); the part's colour count; `DoColorSpots`; eyes → the
    /// plug disk and the shade bar HIDDEN, every other part → the ring disk, the bar shown and
    /// `SetShade(the part's shade)`; last `SetColor(the part's current colour)`.
    pub fn set_selection(&mut self, part: u32, rows: &[u32]) {
        let assets = self.assets();
        let row = |h: &Self, p: u32| {
            p.checked_sub(1)
                .and_then(|k| rows.get(k as usize))
                .and_then(|id| h.el(*id))
        };
        let prev = self.cw.selected;
        if prev != 0 && prev != part {
            if let Some(r) = row(self, prev) {
                self.mgr.set_button_state(r, ROW_UNSELECTED);
            }
        }
        if let Some(r) = row(self, part) {
            self.mgr.set_button_state(r, ROW_SELECTED);
        }
        // The part's colour sources.
        self.cw.selected = part;
        let st = &*self.state;
        let sex = st
            .heritage(self.tables)
            .and_then(|h| h.genders.get(st.gender));
        let probe = chargen::appearance::PARTS[part as usize - 1].probe;
        // (count, per-colour source: a PalSet to average, or for eyes a Palette read once).
        let (count, sources, is_palette, current, shade): (i32, Vec<u32>, bool, i32, Option<f64>) =
            match (part, sex) {
                (HAIR, Some(s)) => (
                    s.hair_colors.len() as i32,
                    s.hair_colors.iter().map(|d| d.0).collect(),
                    false,
                    st.hair_color.max(0),
                    Some(st.hair_shade),
                ),
                (EYES, Some(s)) => (
                    s.eye_colors.len() as i32,
                    s.eye_colors.iter().map(|d| d.0).collect(),
                    true,
                    st.eye_color,
                    None,
                ),
                (NOSE | MOUTH | SKIN, Some(s)) => {
                    (1, vec![s.skin_pal_set.0], false, 0, Some(st.skin_shade))
                }
                (6..=9, Some(_)) => {
                    let slot = slot_of(part).expect("6..=9");
                    let sc = st.slot_colors(slot);
                    let (colour, shade) = match slot {
                        ClothingSlot::Headgear => (st.headgear_color, st.headgear_shade),
                        ClothingSlot::Shirt => (st.shirt_color, st.shirt_shade),
                        ClothingSlot::Trousers => (st.trousers_color, st.trousers_shade),
                        ClothingSlot::Footwear => (st.footwear_color, st.footwear_shade),
                    };
                    (
                        sc.count,
                        (0..sc.count).filter_map(|i| sc.palset(i)).collect(),
                        false,
                        colour,
                        Some(shade),
                    )
                }
                _ => (0, Vec::new(), false, 0, None),
            };
        self.cw.colors = count;
        // Pointers hidden, swatch regions shown.
        for (sw, pt) in chargen::appearance::SWATCHES
            .iter()
            .zip(chargen::appearance::POINTERS.iter())
        {
            if let Some(i) = self.el(*pt) {
                self.mgr.set_visible(i, false);
            }
            if let Some(i) = self.el(*sw) {
                self.mgr.set_visible(i, true);
            }
        }
        self.cw.pointer = None;
        // The wheel.
        let mut wheel = [0u32; 9];
        for (i, src) in sources.iter().take(9).enumerate() {
            wheel[i] = if is_palette {
                color_from_pal(self.portal, *src, probe) & 0xFF_FFFF
            } else {
                palset_average(self.portal, *src, probe)
            };
        }
        self.cw.wheel = wheel;
        // `DoColorSpots`: all nine slots — the recoloured bullet under the count, `ColorEmpty`
        // past it — each built off-screen and made the swatch region's ONE image (`ClearImage` +
        // `SetImage`, §6.10.1's destination table, A·R364), which the region draws under its
        // authored word-3 `Blit_4Alpha`.
        let [bullet, _, empty, _] = assets;
        for (i, sw) in chargen::appearance::SWATCHES.iter().enumerate() {
            let Some(e) = self.el(*sw) else {
                continue;
            };
            let image = if (i as i32) < count {
                bullet.map(|s| RegionImage {
                    surface: s,
                    layers: IconComposite::ColorSwatch(wheel[i]),
                })
            } else {
                empty.map(|s| RegionImage {
                    surface: s,
                    layers: IconComposite::Picture,
                })
            };
            self.mgr.set_region_image(e, image);
        }
        // The shade bar: hidden for eyes, else shown.
        if let Some(bar) = self.el(chargen::appearance::SHADE) {
            self.mgr.set_visible(bar, part != EYES);
        }
        if let Some(sh) = shade {
            if part != EYES {
                self.set_shade(sh);
            }
        }
        self.set_color(current);
    }

    /// `SetColor(i)` (§6.10.2 (e)): hide the old pointer, show `0x10000318 + i`, store `i` and write
    /// the state — hair `hairColor`, eyes `eyeColor`, the four clothing parts their `*Color`; nose,
    /// mouth and skin store nothing — then `DoGradDisk(plug = the part is eyes)`.
    pub fn set_color(&mut self, i: i32) {
        let assets = self.assets();
        let part = self.cw.selected;
        if let Some(old) = self.cw.pointer {
            if let Some(e) = self.el(chargen::appearance::POINTERS[old]) {
                self.mgr.set_visible(e, false);
            }
        }
        if let Some(e) = usize::try_from(i)
            .ok()
            .filter(|&k| k < 9)
            .and_then(|k| chargen::appearance::POINTERS.get(k))
            .and_then(|p| self.el(*p))
        {
            self.mgr.set_visible(e, true);
            self.cw.pointer = usize::try_from(i).ok();
        }
        let st = &mut *self.state;
        match part {
            HAIR => st.hair_color = i,
            EYES => st.eye_color = i,
            _ => {
                if let Some(slot) = slot_of(part) {
                    *st.slot_color_mut(slot) = i;
                }
            }
        }
        // `DoGradDisk(plug)`: the flat plug for eyes, else the ring × the current swatch colour —
        // built off-screen and made the disk region's ONE image (§6.10.1's destination table,
        // A·R364), drawn under its authored word-3 `Blit_4Alpha` over the ring frame
        // `0x1000030D` (static DAT art, read order 1, drawn first).
        let [_, ring, _, plug] = assets;
        let colour = usize::try_from(i)
            .ok()
            .and_then(|k| self.cw.wheel.get(k).copied())
            .unwrap_or(0);
        let image = if part == EYES {
            plug.map(|s| RegionImage {
                surface: s,
                layers: IconComposite::Picture,
            })
        } else {
            ring.map(|s| RegionImage {
                surface: s,
                layers: IconComposite::ColorRing(colour),
            })
        };
        if let Some(g) = self.el(chargen::appearance::GRADIENT) {
            self.mgr.set_region_image(g, image);
        }
    }

    /// `SetShade(v)` (§6.10.1, §6.10.2 (e)): the bar's position, then the state's per-part shade —
    /// hair `hairShade`; nose, mouth and skin one shared `skinShade`; eyes nothing; the clothing
    /// parts their `*Shade`.
    pub fn set_shade(&mut self, v: f64) {
        if let (Some(bar), Some(sp)) = (self.el(chargen::appearance::SHADE), self.scroll) {
            ac_ui::input::scroll_commit(self.mgr, bar, &sp, v as f32);
        }
        let st = &mut *self.state;
        match self.cw.selected {
            HAIR => st.hair_shade = v,
            NOSE | MOUTH | SKIN => st.skin_shade = v,
            6 => st.headgear_shade = v,
            7 => st.shirt_shade = v,
            8 => st.trousers_shade = v,
            9 => st.footwear_shade = v,
            _ => {}
        }
    }
}

/// The creator's nine row elements, by `EParts` − 1 (§6.10).
fn creator_rows() -> [u32; 9] {
    chargen::appearance::PARTS.map(|p| p.element)
}

impl Frontend {
    /// The creator's [`WheelHost`] for one call (its own tree, the shell's state).
    fn with_wheel<R>(&mut self, f: impl FnOnce(&mut WheelHost<'_, '_>) -> R) -> Option<R> {
        let c = self.chargen.as_mut()?;
        let tables = ac_character::chargen::CharGenTables {
            chargen: &c.cg,
            skills: &self.tables.skills,
            clothing: Some(&c.clothing),
        };
        let mut host = WheelHost {
            mgr: &mut c.mgr,
            scope: None,
            cw: &mut c.appearance.colour,
            state: &mut c.shell.state,
            tables: &tables,
            portal: &mut self.ui.portal,
            scroll: self.ui.wprops.map(|w| w.scroll),
        };
        Some(f(&mut host))
    }

    /// `SetSelection(part)` (§6.10.2 (b)) on the creator's wheel ([`WheelHost::set_selection`]);
    /// also writes `m_LastHeritageGroup` (§6.10.2 (f)). `SetShade` / `SetColor` end in the 3-D
    /// view's `Update` (§6.17.4).
    pub fn appearance_set_selection(&mut self, part: u32) {
        let rows = creator_rows();
        self.with_wheel(|w| w.set_selection(part, &rows));
        if let Some(c) = self.chargen.as_mut() {
            c.appearance.last_heritage = c.shell.state.heritage_group;
        }
        self.appearance_view_update();
    }

    /// `SetColor(i)` (§6.10.2 (e)) on the creator's wheel, then the 3-D view's `Update` (§6.17.4).
    pub fn appearance_set_color(&mut self, i: i32) {
        self.with_wheel(|w| w.set_color(i));
        self.appearance_view_update();
    }

    /// `SetShade(v)` (§6.10.1, §6.10.2 (e)) on the creator's wheel, then the 3-D view's `Update`
    /// (§6.17.4).
    pub fn appearance_set_shade(&mut self, v: f64) {
        self.with_wheel(|w| w.set_shade(v));
        self.appearance_view_update();
    }

    /// `gmCGAppearancePage::InitializePage` (§6.10, §6.10.2 (c)): the skin arrows ghosted (once,
    /// never unghosted); Face mode entered — which holds and removes the rolled hat, so a player
    /// who never opens Clothes creates a hatless character — and `Update`.
    /// The 3-D view's opening state first (§6.17.3); after `SetChoice(FACE)`, the gender flip
    /// (§6.10.4 (d), item CG4).
    pub fn appearance_initialize_page(&mut self) {
        // §6.17.3 (item CG3): the view made, the camera on the face position, heading 180,
        // `m_bZoomedIn` 0 — `SetChoice(Face)` below then zooms in and stops the animation.
        if let Some(c) = self.chargen.as_mut() {
            let tables = ac_character::chargen::CharGenTables {
                chargen: &c.cg,
                skills: &self.tables.skills,
                clothing: Some(&c.clothing),
            };
            c.appearance_view.initialize(&c.shell.state, &tables);
            let face = crate::play::cgview::face_camera(c.shell.state.heritage_group);
            c.appearance.cam_current = face;
            c.appearance_view.set_camera(face);
            c.appearance_view
                .set_player_heading(crate::play::cgview::PREVIEW_HEADING);
            c.appearance.zoomed_in = false;
        }
        if let Some(c) = self.chargen.as_mut() {
            if let Some(skin) = c.mgr.get_element(chargen::appearance::PARTS[4].element) {
                for arrow in [
                    chargen::appearance::ARROW_LEFT,
                    chargen::appearance::ARROW_RIGHT,
                ] {
                    if let Some(a) = c.mgr.find_in_subtree(skin, arrow) {
                        c.mgr.set_button_state(a, ac_ui::tree::STATE_GHOSTED);
                    }
                }
            }
        }
        self.appearance_set_choice(false);
        self.appearance_set_selection(HAIR);
        // §6.10.4 (d) (item CG4): `SetGender` with the OTHER gender — 1 → 2, 2 → 1, anything else
        // no call. `InitializePage`'s one caller is the creator's construction, so the rolled
        // gender flips once per creator, before any page is seen, after Face mode held the hat.
        if let Some(c) = self.chargen.as_mut() {
            let other = match c.shell.state.gender {
                1 => Some(2),
                2 => Some(1),
                _ => None,
            };
            if let Some(g) = other {
                let tables = ac_character::chargen::CharGenTables {
                    chargen: &c.cg,
                    skills: &self.tables.skills,
                    clothing: Some(&c.clothing),
                };
                c.shell.state.set_gender(&tables, g);
            }
        }
        self.appearance_update();
    }

    /// `gmCGAppearancePage::Update` (§6.10.2 (a), (c), (f)): the Gear-Knight randomize edge, the
    /// gender pair's lit states, the three written row labels, and the heritage arms (Gear / Olthoi
    /// hide the Clothes Button and the Nose / Mouth rows, move Skin to (0, 90), ghost the Eyes
    /// arrows, and re-enter Face mode on Hair; every other heritage shows the three, puts Skin back
    /// at (0, 180) and unghosts the Eyes arrows).
    pub fn appearance_update(&mut self) {
        let (heritage, last) = match self.chargen.as_ref() {
            Some(c) => (c.shell.state.heritage_group, c.appearance.last_heritage),
            None => return,
        };
        let olthoi = heritage == OLTHOI_SOLDIER || heritage == OLTHOI_SPITTER;
        let gear_like = heritage == GEAR_KNIGHT || olthoi;
        // (f): into Gear, or out of Gear to anything but Olthoi.
        let into_gear = heritage == GEAR_KNIGHT && last != GEAR_KNIGHT;
        let out_of_gear = !gear_like && last == GEAR_KNIGHT;
        if into_gear || out_of_gear {
            if let Some(c) = self.chargen.as_mut() {
                let tables = ac_character::chargen::CharGenTables {
                    chargen: &c.cg,
                    skills: &self.tables.skills,
                    clothing: Some(&c.clothing),
                };
                c.shell.state.randomize_appearance(&tables, &mut c.rng);
                c.shell.state.randomize_clothing(&tables, &mut c.rng, true);
            }
        }
        // Olthoi's `Update` branch does not write the field (its `SetSelection` does).
        if !olthoi {
            if let Some(c) = self.chargen.as_mut() {
                c.appearance.last_heritage = heritage;
            }
        }
        let labels = self.appearance_labels(heritage);
        if let Some(c) = self.chargen.as_mut() {
            use chargen::appearance as ap;
            // (c): the gender pair, from `mGender` — 2 Female, 1 Male; any other touches neither.
            let gender = c.shell.state.gender;
            let (f, m) = match gender {
                2 => (Some(STATE_LIT), Some(STATE_UNLIT)),
                1 => (Some(STATE_UNLIT), Some(STATE_LIT)),
                _ => (None, None),
            };
            for (id, st) in [(ap::GENDER_FEMALE, f), (ap::GENDER_MALE, m)] {
                if let (Some(i), Some(s)) = (c.mgr.get_element(id), st) {
                    c.mgr.set_state(i, s);
                }
            }
            // (a): the three written labels — the repaint writes them, font 0 / colour index 1.
            c.appearance.labels = labels.to_vec();
            // (c): the heritage arms.
            let show = !gear_like;
            if let Some(i) = c.mgr.get_element(ap::MODE_CLOTHES) {
                c.mgr.set_visible(i, show);
            }
            for part in [NOSE, MOUTH] {
                if let Some(i) = c.mgr.get_element(ap::PARTS[part as usize - 1].element) {
                    c.mgr.set_visible(i, show);
                }
            }
            if let Some(i) = c.mgr.get_element(ap::PARTS[SKIN as usize - 1].element) {
                c.mgr.move_to(i, 0, if show { 180 } else { 90 });
            }
            if let Some(eyes) = c.mgr.get_element(ap::PARTS[EYES as usize - 1].element) {
                for arrow in [ap::ARROW_LEFT, ap::ARROW_RIGHT] {
                    if let Some(a) = c.mgr.find_in_subtree(eyes, arrow) {
                        let st = if show {
                            ac_ui::tree::STATE_NORMAL
                        } else {
                            ac_ui::tree::STATE_GHOSTED
                        };
                        c.mgr.set_button_state(a, st);
                    }
                }
            }
        }
        if gear_like {
            self.appearance_set_choice(false);
            self.appearance_set_selection(HAIR);
        }
        // §6.17.3 (item CG3): the current and target camera snapped to the face position, the
        // view's `Update`, `SetCamera(target)`, then Start if zoomed out, else Stop.
        if let Some(c) = self.chargen.as_mut() {
            let face = crate::play::cgview::face_camera(heritage);
            c.appearance.cam_current = face;
            c.appearance.cam_target = face;
        }
        self.appearance_view_update();
        if let Some(c) = self.chargen.as_mut() {
            c.appearance_view.set_camera(c.appearance.cam_target);
            if let Some(d) = c.dats.as_mut() {
                if c.appearance.zoomed_in {
                    c.appearance_view.stop_animation(d);
                } else {
                    c.appearance_view.start_animation(d);
                }
            }
        }
        self.chargen_repaint();
    }

    /// §6.10.2 (a)'s three written labels for a heritage: Hair (`ID_CharGen_HairStyle`, Gear
    /// `ID_CharGen_GearText_HairButton`, Olthoi `ID_CharGen_OlthoiText_HairButton`), Eyes and Skin.
    /// [DERIVED — §6.10.2 (a) names the Hair keys; for Eyes (`Eyes` / Gear `Trim Color`) and Skin
    /// (`Skin` / Gear `Gear Color` / Olthoi `Markings`) it states the English text and not the
    /// key, so those five are the stated texts as literals]
    fn appearance_labels(&self, heritage: u32) -> [(u32, String); 3] {
        let olthoi = heritage == OLTHOI_SOLDIER || heritage == OLTHOI_SPITTER;
        let gear = heritage == GEAR_KNIGHT;
        let hair_key = if gear {
            "ID_CharGen_GearText_HairButton"
        } else if olthoi {
            "ID_CharGen_OlthoiText_HairButton"
        } else {
            "ID_CharGen_HairStyle"
        };
        let hair = super::frontend::CharGen::text(&self.ui, hair_key);
        let eyes = if gear { "Trim Color" } else { "Eyes" };
        let skin = if gear {
            "Gear Color"
        } else if olthoi {
            "Markings"
        } else {
            "Skin"
        };
        [
            (HAIR, hair),
            (EYES, eyes.to_string()),
            (SKIN, skin.to_string()),
        ]
    }

    /// `SetChoice(mode)` (§6.10.2 (c)): hide BOTH groups, light the chosen Button (0x17) and the
    /// other 0x16, show the chosen group. Face takes the hat off (`m_iHoldheadgear` =
    /// `headgearStyle`, `SetHeadgearStyle(−1)`); Clothes puts it back while
    /// `−2 < hold < numHeadgearChoices`.
    pub fn appearance_set_choice(&mut self, clothes: bool) {
        let Some(c) = self.chargen.as_mut() else {
            return;
        };
        use chargen::appearance as ap;
        for g in [GROUP_FACE, GROUP_CLOTHES] {
            if let Some(i) = c.mgr.get_element(g) {
                c.mgr.set_visible(i, false);
            }
        }
        let (lit, unlit) = if clothes {
            (ap::MODE_CLOTHES, ap::MODE_FACE)
        } else {
            (ap::MODE_FACE, ap::MODE_CLOTHES)
        };
        if let Some(i) = c.mgr.get_element(lit) {
            c.mgr.set_state(i, STATE_LIT);
        }
        if let Some(i) = c.mgr.get_element(unlit) {
            c.mgr.set_state(i, STATE_UNLIT);
        }
        if let Some(i) = c
            .mgr
            .get_element(if clothes { GROUP_CLOTHES } else { GROUP_FACE })
        {
            c.mgr.set_visible(i, true);
        }
        c.clothes_mode = clothes;
        let tables = ac_character::chargen::CharGenTables {
            chargen: &c.cg,
            skills: &self.tables.skills,
            clothing: Some(&c.clothing),
        };
        let st = &mut c.shell.state;
        if clothes {
            let hold = c.appearance.hold_headgear;
            let n = st
                .heritage(&tables)
                .and_then(|h| h.genders.get(st.gender))
                .map_or(0, |s| s.headgear.len() as i32);
            if -2 < hold && hold < n {
                st.set_headgear_style(&tables, hold);
            }
        } else {
            c.appearance.hold_headgear = st.headgear_style;
            st.set_headgear_style(&tables, -1);
        }
        // §6.17.3 (item CG3): Face zooms in, Clothes zooms out.
        if clothes {
            self.appearance_zoom_out();
        } else {
            self.appearance_zoom_in();
        }
    }

    /// A click on the page (§6.10.2 (b), (c), (e)). Answers whether it was the page's.
    pub fn appearance_click(&mut self, element: usize) -> bool {
        let (id, page) = match self.chargen.as_ref() {
            Some(c) => (c.mgr.elements[element].desc.element_id, c.shell.page),
            None => return false,
        };
        if page != chargen::progress::APPEARANCE {
            return false;
        }
        use chargen::appearance as ap;
        // (c) the mode Buttons.
        if id == ap::MODE_FACE || id == ap::MODE_CLOTHES {
            let clothes = id == ap::MODE_CLOTHES;
            self.appearance_set_choice(clothes);
            self.appearance_set_selection(if clothes { HEADGEAR } else { HAIR });
            self.chargen_repaint();
            return true;
        }
        // §6.17.3 (item CG3): the zoom pair and the two rotate toggles.
        match id {
            crate::play::cgview::ZOOM_IN => {
                self.appearance_zoom_in();
                return true;
            }
            crate::play::cgview::ZOOM_OUT => {
                self.appearance_zoom_out();
                return true;
            }
            crate::play::cgview::ROTATE_UP => {
                self.appearance_rotate(1);
                return true;
            }
            crate::play::cgview::ROTATE_DOWN => {
                self.appearance_rotate(-1);
                return true;
            }
            _ => {}
        }
        // (e) a swatch — accepted only while its index < the row's colour count.
        if let Some(i) = ap::SWATCHES.iter().position(|s| *s == id) {
            let n = self
                .chargen
                .as_ref()
                .map_or(0, |c| c.appearance.colour.colors);
            if (i as i32) < n {
                self.appearance_set_color(i as i32);
                self.chargen_repaint();
            }
            return true;
        }
        let Some(part) = self.chargen.as_ref().and_then(|c| c.part_of(element)) else {
            return false;
        };
        let arrow = if id == ap::ARROW_LEFT {
            Some(-1)
        } else if id == ap::ARROW_RIGHT {
            Some(1)
        } else {
            None
        };
        if let Some(c) = self.chargen.as_mut() {
            let tables = ac_character::chargen::CharGenTables {
                chargen: &c.cg,
                skills: &self.tables.skills,
                clothing: Some(&c.clothing),
            };
            match arrow {
                // (b) 2: an arrow steps its row (the skin row has no arrow arm).
                Some(d) if part != SKIN => {
                    chargen::spin_part(&mut c.shell.state, &tables, part, d);
                }
                Some(_) => return true,
                // (b) 1: a click on the row clamps its current choice into range, no step.
                None => {
                    chargen::spin_part(&mut c.shell.state, &tables, part, 0);
                }
            }
        }
        self.appearance_set_selection(part);
        self.chargen_repaint();
        true
    }

    /// The shade bar's message 10 (§6.10.2 (e)): `dwParam1` unsigned × 0.001, clamped to 0..1.
    pub fn appearance_scrolled(&mut self, element: usize, param: u32) -> bool {
        let is_bar = self.chargen.as_ref().is_some_and(|c| {
            c.shell.page == chargen::progress::APPEARANCE
                && c.mgr.elements[element].desc.element_id == chargen::appearance::SHADE
        });
        if !is_bar {
            return false;
        }
        let v = (f64::from(param) * 0.001).clamp(0.0, 1.0);
        self.appearance_set_shade(v);
        self.chargen_repaint();
        true
    }

    // ---- the 3-D preview (`ui/frontend.md` §6.17, A·R337, item CG3) ------------------------

    /// The Appearance page's `gmCG3DView::Update` (§6.17.2).
    pub fn appearance_view_update(&mut self) {
        let Some(c) = self.chargen.as_mut() else {
            return;
        };
        let Some(d) = c.dats.as_mut() else { return };
        let tables = ac_character::chargen::CharGenTables {
            chargen: &c.cg,
            skills: &self.tables.skills,
            clothing: Some(&c.clothing),
        };
        c.appearance_view
            .update(&c.shell.state, &tables, &c.records, d);
    }

    /// `gmCGAppearancePage::ZoomIn` (§6.17.3): already zoomed in → only re-light its own Button
    /// (state 6); else the current camera into *start*, *target* the face column, the 0.6 s move
    /// armed (the sentinel), its Button 6 and the other 1, the flag set, `StopAnimation`.
    pub fn appearance_zoom_in(&mut self) {
        self.appearance_zoom(true);
    }

    /// `gmCGAppearancePage::ZoomOut` (§6.17.3): the mirror — the body column, `StartAnimation`.
    pub fn appearance_zoom_out(&mut self) {
        self.appearance_zoom(false);
    }

    fn appearance_zoom(&mut self, zoom_in: bool) {
        use crate::play::cgview as v;
        let Some(c) = self.chargen.as_mut() else {
            return;
        };
        let (own, other) = if zoom_in {
            (v::ZOOM_IN, v::ZOOM_OUT)
        } else {
            (v::ZOOM_OUT, v::ZOOM_IN)
        };
        if let Some(i) = c.mgr.get_element(own) {
            c.mgr.set_state(i, ROW_SELECTED);
        }
        if c.appearance.zoomed_in == zoom_in {
            return;
        }
        let heritage = c.shell.state.heritage_group;
        c.appearance.cam_start = c.appearance.cam_current;
        c.appearance.cam_target = if zoom_in {
            v::face_camera(heritage)
        } else {
            v::body_camera(heritage)
        };
        c.appearance.zoom_move = Some(None);
        if let Some(i) = c.mgr.get_element(other) {
            c.mgr.set_state(i, ROW_UNSELECTED);
        }
        c.appearance.zoomed_in = zoom_in;
        if let Some(d) = c.dats.as_mut() {
            if zoom_in {
                c.appearance_view.stop_animation(d);
            } else {
                c.appearance_view.start_animation(d);
            }
        }
    }

    /// A rotate Button's click (§6.17.3): the direction already turning stops; otherwise the other
    /// rotate Button to state 1, the direction stored, the clock restarted.
    pub fn appearance_rotate(&mut self, dir: i32) {
        use crate::play::cgview as v;
        let now = self.clock.t0.elapsed().as_secs_f64();
        let Some(c) = self.chargen.as_mut() else {
            return;
        };
        if c.appearance.rotate == dir {
            c.appearance.rotate = 0;
            return;
        }
        let other = if dir > 0 {
            v::ROTATE_DOWN
        } else {
            v::ROTATE_UP
        };
        if let Some(i) = c.mgr.get_element(other) {
            c.mgr.set_state(i, ROW_UNSELECTED);
        }
        c.appearance.rotate = dir;
        c.appearance.rotate_clock = now;
    }

    /// The page's global message 3 (§6.17.3): the zoom's lerp
    /// `start + (target − start) × min(elapsed / 0.6, 1)` through `SetCamera`, disarmed at the
    /// end; then the rotation, `elapsed / 3.0 × 360°` per frame, wrapped into [0, 360].
    pub fn appearance_view_tick(&mut self) {
        use crate::play::cgview as v;
        let now = self.clock.t0.elapsed().as_secs_f64();
        let Some(c) = self.chargen.as_mut() else {
            return;
        };
        let a = &mut c.appearance;
        if let Some(mv) = a.zoom_move {
            let start = mv.unwrap_or(now);
            a.zoom_move = Some(Some(start));
            let t = ((now - start) / v::ZOOM_SECONDS).min(1.0) as f32;
            for k in 0..3 {
                a.cam_current[k] = a.cam_start[k] + (a.cam_target[k] - a.cam_start[k]) * t;
            }
            c.appearance_view.set_camera(a.cam_current);
            if t >= 1.0 {
                a.zoom_move = None;
            }
        }
        if a.rotate != 0 {
            let elapsed = now - a.rotate_clock;
            a.rotate_clock = now;
            let step = (elapsed / v::ROTATE_PERIOD * 360.0) as f32;
            let mut h = c.appearance_view.heading + a.rotate as f32 * step;
            if h < 0.0 {
                h += 360.0;
            }
            if h > 360.0 {
                h -= 360.0;
            }
            c.appearance_view.set_player_heading(h);
        }
    }

    /// `gmCGSummaryPage::InitializePage`'s view (§6.17.3): `Initialize`, the camera at
    /// (0, −2.5, 0.95), heading 180, `StartAnimation` — the one start the Summary ever gets.
    pub fn summary_initialize_view(&mut self) {
        let Some(c) = self.chargen.as_mut() else {
            return;
        };
        let tables = ac_character::chargen::CharGenTables {
            chargen: &c.cg,
            skills: &self.tables.skills,
            clothing: Some(&c.clothing),
        };
        c.summary_view.initialize(&c.shell.state, &tables);
        c.summary_view.set_camera([0.0, -2.5, 0.95]);
        c.summary_view
            .set_player_heading(crate::play::cgview::PREVIEW_HEADING);
        if let Some(d) = c.dats.as_mut() {
            c.summary_view.start_animation(d);
        }
    }

    /// `gmCGSummaryPage::Update`'s view (§6.17.3): the camera by heritage (the body column), then
    /// `gmCG3DView::Update` — the animation is never restarted (§6.17.4).
    pub fn summary_view_update(&mut self) {
        let Some(c) = self.chargen.as_mut() else {
            return;
        };
        c.summary_view.set_camera(crate::play::cgview::body_camera(
            c.shell.state.heritage_group,
        ));
        let Some(d) = c.dats.as_mut() else { return };
        let tables = ac_character::chargen::CharGenTables {
            chargen: &c.cg,
            skills: &self.tables.skills,
            clothing: Some(&c.clothing),
        };
        c.summary_view
            .update(&c.shell.state, &tables, &c.records, d);
    }

    /// The shown creator page's Viewport hole for this frame (`ui/widgets.md` §4.7; item DV2):
    /// its sequence advanced by the time since the previous draw, its scene made or kept and
    /// ticked ([`crate::play::cgview::CgView::prepare`]), and aimed at the element's screen box
    /// in a `target`-sized frame of `format`. Answers the element whose scene the frame draws;
    /// `None` when no creator page with a view shows, or the scene is empty (§4.7: no render,
    /// no clear — the panel shows).
    pub fn chargen_view_hole(
        &mut self,
        format: wgpu::TextureFormat,
        target: (u32, u32),
    ) -> Option<u32> {
        use crate::play::cgview as v;
        let now = self.clock.t0.elapsed().as_secs_f64();
        let prefs = self
            .args
            .render_preferences()
            .unwrap_or_default()
            .texture_prefs();
        let g = self.gfx.as_ref()?;
        let c = self.chargen.as_mut()?;
        let dt = c.view_clock.map_or(0.0, |t| (now - t) as f32);
        c.view_clock = Some(now);
        let (id, view) = match c.shell.page {
            chargen::progress::APPEARANCE => (v::VIEWPORT_APPEARANCE, &mut c.appearance_view),
            chargen::progress::SUMMARY => (v::VIEWPORT_SUMMARY, &mut c.summary_view),
            _ => return None,
        };
        let el = c.mgr.get_element(id)?;
        if !c.mgr.is_shown(el) {
            return None;
        }
        let r = c.mgr.abs_rect(el);
        let full = (r.x, r.y, r.w.max(1), r.h.max(1));
        view.advance(dt);
        let d = c.dats.as_mut()?;
        let fog = self.clock.atmosphere.fog.ui_scene_state();
        // `Timer::cur_time` for `CreatureMode::Render`'s `update_position` (item DE1).
        let cur = self.clock.timer.cur_time();
        if !view.prepare(d, &g.device, &g.queue, prefs, format, fog, cur) {
            return None;
        }
        // Item UT1 — the model's sound hooks, under the scene-camera listener (§4.7.2).
        let fired = std::mem::take(&mut view.sounds);
        // Item TEXV1: the preview model's script hook 23 / 24 into the process registry
        // (`ProcessClock::atmosphere`, `render/sky.md` §3.6.2), and this frame's totals to
        // its renderer.
        for (g, u, v) in view.take_tex_velocities() {
            self.clock.atmosphere.gfx_velocities.add(g, u, v);
        }
        view.set_uv_deltas(&self.clock.atmosphere.uv_deltas());
        // Item UT2: the model is `makeObject(setup, 0, 1)` — its table is the Setup's.
        let setup = view.model;
        if let Some(sound) = self.ui.sound.as_mut() {
            for (hooks, eye, model) in fired {
                crate::play::sound::play_viewport_hooks(
                    sound,
                    &mut crate::play::sound::records_of(&mut self.ui.portal),
                    hooks,
                    eye,
                    model,
                    setup,
                    id,
                );
            }
        }
        let part = crate::play::doll::hole_part(full, target)?;
        view.aim(&g.queue, full, part);
        Some(id)
    }

    /// The scene a creator Viewport element draws (the frame's composite asks per hole).
    pub fn chargen_view(&self, element: u32) -> Option<&dyn crate::play::doll::ViewportScene> {
        use crate::play::cgview as v;
        let c = self.chargen.as_ref()?;
        match element {
            v::VIEWPORT_APPEARANCE => Some(&c.appearance_view as _),
            v::VIEWPORT_SUMMARY => Some(&c.summary_view as _),
            _ => None,
        }
    }
}

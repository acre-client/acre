//! The barber's appearance core — `ui/barber.md` §2.1 / §5.1 and `dat/chargen.md` §5.4
//! (A·R466 / A·R467), item BARBER1.
//!
//! Three pure pieces over the `CHAR_GEN` record, each with its own CLIENT paragraph:
//!
//! * the **seven `ACCharGenData::*FromID` lookups** the panel opens on (§2.1) — each returns 0
//!   (or shade 0.0) on `INVALID_DID` and on a miss, the first match wins, shades are
//!   **(i + 1) / n**; the missing-entry cases retail leaves unguarded are guarded ("no match");
//! * **`GenerateBaseAppearanceData`** (§5.4) — the eight face choices into the eleven DIDs of a
//!   `CharAppearanceData`, failing only when a PalSet will not load. Its one consumer is the
//!   barber's Apply; the creator sends indices (`0xF656`) and must not call it;
//! * Apply's **setup / script / motion-table tables** and the option checkbox's **preview rule**
//!   (§5.1).
//!
//! The state they read and write is the creator's own [`CharGenState`] — one state type for the
//! creator and the barber (§2.1's CLIENT line).

use ac_dat::chargen::SexCg;
use ac_dat::clothing::{ObjDesc, TextureMapChange};
use ac_dat::texture::PalSet;

use crate::chargen::{CharGenState, CharGenTables};

/// `BALD_TEXTURE` (§2.1): word 3 equal to it makes the player `bald`.
pub const BALD_TEXTURE: u32 = 0x0500_10B7;

/// The Undead setup globals (§5.1, by name).
pub const UNDEAD_MALE_SKELETON_SETUP: u32 = 0x0200_1A9C;
pub const UNDEAD_FEMALE_SKELETON_SETUP: u32 = 0x0200_1AA0;
pub const UNDEAD_MALE_SKELETON_NOFLAME_SETUP: u32 = 0x0200_1A9E;
pub const UNDEAD_FEMALE_SKELETON_NOFLAME_SETUP: u32 = 0x0200_1A9F;
pub const UNDEAD_MALE_ZOMBIE_SETUP: u32 = 0x0200_1A9D;
pub const UNDEAD_FEMALE_ZOMBIE_SETUP: u32 = 0x0200_1AA1;
pub const UNDEAD_MALE_ZOMBIE_NOFLAME_SETUP: u32 = 0x0200_1A96;
pub const UNDEAD_FEMALE_ZOMBIE_NOFLAME_SETUP: u32 = 0x0200_1AA2;
/// The Umbraen (Shadowbound) and Penumbraen crown / no-crown setups (§5.1).
pub const UMBRAEN_MALE_CROWN_SETUP: u32 = 0x0200_196F;
pub const UMBRAEN_FEMALE_CROWN_SETUP: u32 = 0x0200_1970;
pub const UMBRAEN_MALE_NOCROWN_SETUP: u32 = 0x0200_1A5F;
pub const UMBRAEN_FEMALE_NOCROWN_SETUP: u32 = 0x0200_1A5E;
pub const PENUMBRAEN_MALE_CROWN_SETUP: u32 = 0x0200_196E;
pub const PENUMBRAEN_FEMALE_CROWN_SETUP: u32 = 0x0200_196D;
pub const PENUMBRAEN_MALE_NOCROWN_SETUP: u32 = 0x0200_1A5D;
pub const PENUMBRAEN_FEMALE_NOCROWN_SETUP: u32 = 0x0200_1A5C;
/// `Empyrean{Male,Female}MotionDID` — the box on (Suppress Levitation), and the float tables
/// `Empyrean{Male,Female}FloatMotionDID` — the box off (§5.1 step 4).
pub const EMPYREAN_MALE_MOTION: u32 = 0x0900_020E;
pub const EMPYREAN_FEMALE_MOTION: u32 = 0x0900_020D;
pub const EMPYREAN_MALE_FLOAT_MOTION: u32 = 0x0900_020B;
pub const EMPYREAN_FEMALE_FLOAT_MOTION: u32 = 0x0900_020A;

/// The heritages the barber branches on (§3, §5.1).
pub const UMBRAEN: u32 = 5;
pub const GEAR_KNIGHT: u32 = 6;
pub const EMPYREAN: u32 = 9;
pub const PENUMBRAEN: u32 = 10;
pub const UNDEAD: u32 = 11;
pub const OLTHOI: u32 = 12;
pub const OLTHOI_SPITTER: u32 = 13;

/// §2.1 `skeleton`: word 14 is one of the four skeleton setups.
pub const SKELETON_SETUPS: [u32; 4] = [
    UNDEAD_MALE_SKELETON_SETUP,
    UNDEAD_MALE_SKELETON_NOFLAME_SETUP,
    UNDEAD_FEMALE_SKELETON_SETUP,
    UNDEAD_FEMALE_SKELETON_NOFLAME_SETUP,
];
/// §5.1's *zombie* set, whatever the gender.
pub const ZOMBIE_SETUPS: [u32; 4] = [
    UNDEAD_MALE_ZOMBIE_SETUP,
    UNDEAD_MALE_ZOMBIE_NOFLAME_SETUP,
    UNDEAD_FEMALE_ZOMBIE_SETUP,
    UNDEAD_FEMALE_ZOMBIE_NOFLAME_SETUP,
];
/// §3's "the four `UNDEAD_*_NOFLAME_SETUP`" — the Undead option box starts on.
pub const UNDEAD_NOFLAME_SETUPS: [u32; 4] = [
    UNDEAD_MALE_SKELETON_NOFLAME_SETUP,
    UNDEAD_FEMALE_SKELETON_NOFLAME_SETUP,
    UNDEAD_MALE_ZOMBIE_NOFLAME_SETUP,
    UNDEAD_FEMALE_ZOMBIE_NOFLAME_SETUP,
];
/// `dat/chargen.md` §5.4 step 3: the skeleton flag of the GENERATOR — the two flame skeleton
/// setups only (a hair style's `alternateSetup`).
pub const FLAME_SKELETON_SETUPS: [u32; 2] =
    [UNDEAD_MALE_SKELETON_SETUP, UNDEAD_FEMALE_SKELETON_SETUP];

/// The sixteen words of `0x0075` StartBarber / `0x0311` FinishBarber (§2, §5): fourteen DIDs,
/// then two `i32`s, in the wire order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct BarberWords {
    pub dids: [u32; 14],
    pub option1: i32,
    pub option2: i32,
}

impl BarberWords {
    /// Word `n` (1-based, §2's numbering) of the fourteen DIDs.
    pub fn did(&self, n: usize) -> u32 {
        self.dids[n - 1]
    }
}

/// `CharAppearanceData` (`dat/chargen.md` §5.4): eleven DIDs, every one `INVALID_DID` (0) from
/// the constructor.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct CharAppearanceData {
    pub base_palette: u32,
    pub head_object: u32,
    pub eyes_texture: u32,
    pub nose_texture: u32,
    pub mouth_texture: u32,
    pub default_eyes_texture: u32,
    pub default_nose_texture: u32,
    pub default_mouth_texture: u32,
    pub hair_palette: u32,
    pub eyes_palette: u32,
    pub skin_palette: u32,
}

/// `ObjDesc::GetTextureMapChange(n)` (§5.4): the n-th entry as the DAT stores it, or none.
fn tm(desc: &ObjDesc, n: usize) -> Option<&TextureMapChange> {
    desc.tm_changes.get(n)
}

/// The female column of §5.1's tables — gender 2 (§5 step 4: "female iff gender 2").
fn female(gender: u32) -> bool {
    gender == 2
}

// ---- §2.1: the seven lookups ------------------------------------------------------------------

/// `GetHairIndexFromID(heritage, gender, head, bald)`: the first style whose AnimPartChange entry 0
/// has `part_id` == `head` and whose `bald` byte == `bald`; else 0; 0 at once for `INVALID_DID`.
/// [DERIVED — a style with no AnimPartChange is "no match" (§2.1: guard what retail reads
/// unguarded; every retail style carries one)]
pub fn hair_index_from_id(sex: &SexCg, head: u32, bald: bool) -> i32 {
    if head == 0 {
        return 0;
    }
    sex.hair_styles
        .iter()
        .position(|h| {
            h.bald == bald
                && h.obj_desc
                    .ap_changes
                    .first()
                    .is_some_and(|a| a.part_id.raw() == head)
        })
        .map_or(0, |i| i as i32)
}

/// The strip lookups' entry: 1 with `skeleton`, else 0 (§2.1).
fn strip_entry(skeleton: bool) -> usize {
    usize::from(skeleton)
}

/// `GetEyeStripIndexFromID(heritage, gender, eyes, skeleton, bald)`: in `objDesc_Bald` when
/// `bald` else `objDesc`, entry (`skeleton` ? 1 : 0)'s `new_tex_id` == `eyes`; first index, else 0.
/// [DERIVED — a missing entry is "no match" (§2.1's CLIENT guard)]
pub fn eye_strip_index_from_id(sex: &SexCg, eyes: u32, skeleton: bool, bald: bool) -> i32 {
    if eyes == 0 {
        return 0;
    }
    sex.eye_strips
        .iter()
        .position(|e| {
            let desc = if bald { &e.obj_desc_bald } else { &e.obj_desc };
            tm(desc, strip_entry(skeleton)).is_some_and(|t| t.new_tex.raw() == eyes)
        })
        .map_or(0, |i| i as i32)
}

/// `GetNoseStripIndexFromID` / `GetMouthStripIndexFromID` — one body over a `FaceStrip_CG` list:
/// entry (`skeleton` ? 1 : 0)'s `new_tex_id` == `tex`; first index, else 0.
/// [DERIVED — a missing entry is "no match" (§2.1's CLIENT guard)]
pub fn face_strip_index_from_id(
    strips: &[ac_dat::chargen::FaceStripCg],
    tex: u32,
    skeleton: bool,
) -> i32 {
    if tex == 0 {
        return 0;
    }
    strips
        .iter()
        .position(|s| {
            tm(&s.obj_desc, strip_entry(skeleton)).is_some_and(|t| t.new_tex.raw() == tex)
        })
        .map_or(0, |i| i as i32)
}

/// `GetSkinShadeFromID`: entry `i` of the skin PalSet == `skin` → **(i + 1) / n**; not found →
/// i = n → (n + 1) / n; `INVALID_DID` → 0.0.
/// [DERIVED — §2.1: the PalSet pointer is not null-checked in retail; a PalSet that will not load
/// (or is empty) answers 0.0 here rather than reproduce the fault]
pub fn skin_shade_from_id(skin_pal_set: Option<&PalSet>, skin: u32) -> f64 {
    if skin == 0 {
        return 0.0;
    }
    let Some(set) = skin_pal_set.filter(|s| !s.palettes.is_empty()) else {
        return 0.0;
    };
    let n = set.palettes.len();
    let i = set
        .palettes
        .iter()
        .position(|p| p.raw() == skin)
        .unwrap_or(n);
    (i as f64 + 1.0) / n as f64
}

/// `GetHairColorFromID`: each `mHairColorList[k]` PalSet in turn, its entries `i`; entry == `hair`
/// → (k, (i + 1) / n of that PalSet); not found anywhere (or `INVALID_DID`) → (0, 0.0).
/// [DERIVED — a PalSet that will not load is skipped (§2.1: not null-checked in retail)]
pub fn hair_color_from_id(
    sex: &SexCg,
    hair: u32,
    mut palset: impl FnMut(u32) -> Option<PalSet>,
) -> (i32, f64) {
    if hair == 0 {
        return (0, 0.0);
    }
    for (k, set) in sex.hair_colors.iter().enumerate() {
        let Some(set) = palset(set.raw()) else {
            continue;
        };
        let n = set.palettes.len();
        if let Some(i) = set.palettes.iter().position(|p| p.raw() == hair) {
            return (k as i32, (i as f64 + 1.0) / n as f64);
        }
    }
    (0, 0.0)
}

/// `GetEyeColorFromID`: the first index of `mEyeColorList` (PALETTE ids) equal to `eyes`; else 0.
pub fn eye_color_from_id(sex: &SexCg, eyes: u32) -> i32 {
    if eyes == 0 {
        return 0;
    }
    sex.eye_colors
        .iter()
        .position(|d| d.raw() == eyes)
        .map_or(0, |i| i as i32)
}

/// The index clamp after each row lookup (§2.1, `[A4]`): ≥ the row's count → 0; < 0 → count − 1.
pub fn clamp_row(index: i32, count: usize) -> i32 {
    let n = count as i32;
    if index >= n {
        0
    } else if index < 0 {
        n - 1
    } else {
        index
    }
}

/// `InitializePage` step 5 (§2.1 / §3): `bald`, `skeleton`, then the seven lookups — hair, eyes,
/// nose, mouth, hair colour + shade, skin shade, eye colour — written into the creator's state.
/// The four row indices are clamped the spinner way. Nothing is written without a heritage and a
/// gender record.
pub fn apply_lookups(
    state: &mut CharGenState,
    tables: &CharGenTables,
    words: &BarberWords,
    mut palset: impl FnMut(u32) -> Option<PalSet>,
) {
    let Some(sex) = tables
        .chargen
        .heritage(state.heritage_group)
        .and_then(|h| h.genders.get(state.gender))
    else {
        return;
    };
    let bald = words.did(3) == BALD_TEXTURE;
    let skeleton = SKELETON_SETUPS.contains(&words.did(14));
    state.hair_style = clamp_row(
        hair_index_from_id(sex, words.did(2), bald),
        sex.hair_styles.len(),
    );
    state.eyes_strip = clamp_row(
        eye_strip_index_from_id(sex, words.did(5), skeleton, bald),
        sex.eye_strips.len(),
    );
    state.nose_strip = clamp_row(
        face_strip_index_from_id(&sex.nose_strips, words.did(7), skeleton),
        sex.nose_strips.len(),
    );
    state.mouth_strip = clamp_row(
        face_strip_index_from_id(&sex.mouth_strips, words.did(9), skeleton),
        sex.mouth_strips.len(),
    );
    let (k, shade) = hair_color_from_id(sex, words.did(12), &mut palset);
    state.hair_color = k;
    state.hair_shade = shade;
    let skin_set = palset(sex.skin_pal_set.raw());
    state.skin_shade = skin_shade_from_id(skin_set.as_ref(), words.did(11));
    state.eye_color = eye_color_from_id(sex, words.did(13));
}

// ---- dat/chargen.md §5.4: GenerateBaseAppearanceData --------------------------------------------

/// The texture pair of one strip ObjDesc (§5.4 steps 4–5): with the skeleton flag entry 1 if
/// present, else entry 0; without it entry 0. `(new, old)`, or (0, 0) with no entry.
fn strip_pair(desc: &ObjDesc, skeleton: bool) -> (u32, u32) {
    let t = if skeleton {
        tm(desc, 1).or_else(|| tm(desc, 0))
    } else {
        tm(desc, 0)
    };
    t.map_or((0, 0), |t| (t.new_tex.raw(), t.old_tex.raw()))
}

/// `ACCharGenData::GenerateBaseAppearanceData` (§5.4): the face choices of the state (its
/// `ACCharGenResult`'s eight face fields and two shades) into a `CharAppearanceData`. `None` is
/// retail's 0 — a PalSet (skin, or the chosen hair colour) that will not load.
/// [DERIVED — retail range-checks no index (the caller owes it); an index outside its list, or no
/// heritage / gender record, answers `None` here (nothing sent) rather than read past the list]
pub fn generate_base_appearance_data(
    state: &CharGenState,
    tables: &CharGenTables,
    mut palset: impl FnMut(u32) -> Option<PalSet>,
) -> Option<CharAppearanceData> {
    let s = tables
        .chargen
        .heritage(state.heritage_group)?
        .genders
        .get(state.gender)?;
    let at = |v: i32| usize::try_from(v).ok();
    let mut out = CharAppearanceData {
        // 1. the base.
        base_palette: s.base_palette.raw(),
        ..Default::default()
    };
    // 2. the hair style: head = its AnimPartChange entry 0's part, 0 for Gear Knight.
    let h = s.hair_styles.get(at(state.hair_style)?)?;
    if let Some(a) = h.obj_desc.ap_changes.first() {
        if state.heritage_group != GEAR_KNIGHT {
            out.head_object = a.part_id.raw();
        }
    }
    // 3. the skeleton flag — the hair style's alternate setup is a flame skeleton setup.
    let skeleton = FLAME_SKELETON_SETUPS.contains(&h.alternate_setup.raw());
    // 4. eyes — the bald variant when the style is bald.
    let e = s.eye_strips.get(at(state.eyes_strip)?)?;
    let eyes = if h.bald {
        &e.obj_desc_bald
    } else {
        &e.obj_desc
    };
    (out.eyes_texture, out.default_eyes_texture) = strip_pair(eyes, skeleton);
    // 5. nose and mouth.
    let n = s.nose_strips.get(at(state.nose_strip)?)?;
    (out.nose_texture, out.default_nose_texture) = strip_pair(&n.obj_desc, skeleton);
    let m = s.mouth_strips.get(at(state.mouth_strip)?)?;
    (out.mouth_texture, out.default_mouth_texture) = strip_pair(&m.obj_desc, skeleton);
    // 6. skin: the PalSet must load; `GetPaletteID(skinShade)`, invalid → 0.
    let skin = palset(s.skin_pal_set.raw())?;
    out.skin_palette = skin
        .palette_for_shade(state.skin_shade)
        .map_or(0, |d| d.raw());
    // 7. hair colour: the PalSet must load.
    let hair_set = s.hair_colors.get(at(state.hair_color)?)?;
    let hair = palset(hair_set.raw())?;
    out.hair_palette = hair
        .palette_for_shade(state.hair_shade)
        .map_or(0, |d| d.raw());
    // 8. eye colour: the PALETTE directly.
    out.eyes_palette = s.eye_colors.get(at(state.eye_color)?)?.raw();
    Some(out)
}

// ---- §5.1: Apply's tables and the option checkbox's preview rule --------------------------------

/// §5.1 step 3 — word 14 and the script played, by heritage, gender and the option box, from
/// `GetSetupID`'s `current`. `(setup, script)`; script 0 is "none" (`INVALID_DID`, nothing played).
pub fn apply_setup(heritage: u32, gender: u32, box_on: bool, current: u32) -> (u32, u32) {
    let f = female(gender);
    let pick = |m: (u32, u32), w: (u32, u32)| if f { w } else { m };
    match heritage {
        UNDEAD => {
            let zombie = ZOMBIE_SETUPS.contains(&current);
            match (zombie, box_on) {
                (false, false) => pick(
                    (UNDEAD_MALE_SKELETON_SETUP, 0x3300_12D4),
                    (UNDEAD_FEMALE_SKELETON_SETUP, 0x3300_12D5),
                ),
                (false, true) => pick(
                    (UNDEAD_MALE_SKELETON_NOFLAME_SETUP, 0),
                    (UNDEAD_FEMALE_SKELETON_NOFLAME_SETUP, 0),
                ),
                (true, false) => pick(
                    (UNDEAD_MALE_ZOMBIE_SETUP, 0x3300_12D3),
                    (UNDEAD_FEMALE_ZOMBIE_SETUP, 0x3300_12D6),
                ),
                (true, true) => pick(
                    (UNDEAD_MALE_ZOMBIE_NOFLAME_SETUP, 0),
                    (UNDEAD_FEMALE_ZOMBIE_NOFLAME_SETUP, 0),
                ),
            }
        }
        UMBRAEN if box_on => pick(
            (UMBRAEN_MALE_NOCROWN_SETUP, 0x3300_12BB),
            (UMBRAEN_FEMALE_NOCROWN_SETUP, 0x3300_12BA),
        ),
        UMBRAEN => pick(
            (UMBRAEN_MALE_CROWN_SETUP, 0x3300_1256),
            (UMBRAEN_FEMALE_CROWN_SETUP, 0x3300_1257),
        ),
        PENUMBRAEN if box_on => pick(
            (PENUMBRAEN_MALE_NOCROWN_SETUP, 0),
            (PENUMBRAEN_FEMALE_NOCROWN_SETUP, 0),
        ),
        PENUMBRAEN => pick(
            (PENUMBRAEN_MALE_CROWN_SETUP, 0x3300_1255),
            (PENUMBRAEN_FEMALE_CROWN_SETUP, 0x3300_1254),
        ),
        _ => (current, 0),
    }
}

/// §5.1 step 4, Empyrean: the motion table — box on `Empyrean*MotionDID`, off the float tables.
pub fn empyrean_motion_table(gender: u32, box_on: bool) -> u32 {
    match (female(gender), box_on) {
        (false, true) => EMPYREAN_MALE_MOTION,
        (true, true) => EMPYREAN_FEMALE_MOTION,
        (false, false) => EMPYREAN_MALE_FLOAT_MOTION,
        (true, false) => EMPYREAN_FEMALE_FLOAT_MOTION,
    }
}

/// §5.1's option checkbox preview arm: from `GetSetupID`'s `current`, box **on** — Undead: its
/// no-flame (skeleton → skeleton no-flame, zombie → zombie no-flame, the gender's pair);
/// Umbraen / Penumbraen: the gender's no-crown; box **off** — `current` itself. Empyrean and every
/// other heritage: `current` unchanged.
pub fn preview_setup(heritage: u32, gender: u32, box_on: bool, current: u32) -> u32 {
    if !box_on {
        return current;
    }
    let f = female(gender);
    let pick = |m: u32, w: u32| if f { w } else { m };
    match heritage {
        UNDEAD if ZOMBIE_SETUPS.contains(&current) => pick(
            UNDEAD_MALE_ZOMBIE_NOFLAME_SETUP,
            UNDEAD_FEMALE_ZOMBIE_NOFLAME_SETUP,
        ),
        UNDEAD => pick(
            UNDEAD_MALE_SKELETON_NOFLAME_SETUP,
            UNDEAD_FEMALE_SKELETON_NOFLAME_SETUP,
        ),
        UMBRAEN => pick(UMBRAEN_MALE_NOCROWN_SETUP, UMBRAEN_FEMALE_NOCROWN_SETUP),
        PENUMBRAEN => pick(
            PENUMBRAEN_MALE_NOCROWN_SETUP,
            PENUMBRAEN_FEMALE_NOCROWN_SETUP,
        ),
        _ => current,
    }
}

/// §3's option row: the label key (in `0x23000001`) and whether the box starts on (state 6), by
/// heritage; `None` — every other heritage — hides all three option rows.
pub fn option_row(heritage: u32, words: &BarberWords) -> Option<(&'static str, bool)> {
    let setup = words.did(14);
    match heritage {
        EMPYREAN => Some(("ID_Barber_Empyrean_Earthbound", words.option1 != 0)),
        UNDEAD => Some((
            "ID_Barber_Undead_NoFlame",
            UNDEAD_NOFLAME_SETUPS.contains(&setup),
        )),
        UMBRAEN => Some((
            "ID_Barber_Shadow_NoCrown",
            [UMBRAEN_MALE_NOCROWN_SETUP, UMBRAEN_FEMALE_NOCROWN_SETUP].contains(&setup),
        )),
        PENUMBRAEN => Some((
            "ID_Barber_Shadow_NoCrown",
            [
                PENUMBRAEN_MALE_NOCROWN_SETUP,
                PENUMBRAEN_FEMALE_NOCROWN_SETUP,
            ]
            .contains(&setup),
        )),
        _ => None,
    }
}

/// §5 — the sixteen `0x0311` words, in order: the generator's eleven, the hair style's
/// TextureMapChange entry 0 (0 / 0 for heritages 6, 12, 13), word 14 `setup`, option 1 = 1 iff
/// an Empyrean with the box on, option 2 = 0.
pub fn finish_words(
    state: &CharGenState,
    tables: &CharGenTables,
    a: &CharAppearanceData,
    setup: u32,
    box_on: bool,
) -> BarberWords {
    let (hair_new, hair_old) = match state.heritage_group {
        GEAR_KNIGHT | OLTHOI | OLTHOI_SPITTER => (0, 0),
        _ => tables
            .chargen
            .heritage(state.heritage_group)
            .and_then(|h| h.genders.get(state.gender))
            .zip(usize::try_from(state.hair_style).ok())
            .and_then(|(s, i)| s.hair_styles.get(i))
            .and_then(|h| tm(&h.obj_desc, 0))
            .map_or((0, 0), |t| (t.new_tex.raw(), t.old_tex.raw())),
    };
    BarberWords {
        dids: [
            a.base_palette,
            a.head_object,
            hair_new,
            hair_old,
            a.eyes_texture,
            a.default_eyes_texture,
            a.nose_texture,
            a.default_nose_texture,
            a.mouth_texture,
            a.default_mouth_texture,
            a.skin_palette,
            a.hair_palette,
            a.eyes_palette,
            setup,
        ],
        option1: i32::from(state.heritage_group == EMPYREAN && box_on),
        option2: 0,
    }
}

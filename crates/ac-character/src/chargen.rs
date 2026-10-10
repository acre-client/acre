//! `CharGenState` — the shared state of the six creation pages,
//! `../specs/ui/frontend.md` §6.6.
//!
//! **All six pages read and write one object**, and five of the six are thin
//! views over it: §6.14 step 5 says to build this before any page exists,
//! because *"the arithmetic is where parity is won or lost."* This module is
//! that arithmetic and nothing else — no widgets, no layout, no wire. It sits
//! on `ac-dat` (the CHAR_GEN record and the SKILL_TABLE) and `ac-object` (the
//! `SKILL_ADVANCEMENT_CLASS` enum) exactly the way [`crate::sheet`] does, and
//! adds **no decode**.
//!
//! ## The five things A·R79 corrected, and why each one bites
//!
//! A2.2a shipped this module with four DERIVED readings against a §6.6 that
//! named four bodies and gave none of them. A·R79 read all four out of both
//! images and found a fifth nobody had asked. Every one of them was wrong the
//! first time, so they are stated here rather than buried at their call sites:
//!
//! 1. **`SetHeritageGroup` is the re-seed, and it does five more things**
//!    (§6.6.2). It re-seeds `totalAtrbCredits` and recomputes the attribute
//!    remainder *against the attributes as they stand* — they are not reset —
//!    resets `totalSkillCredits` **and** `remainingSkillCredits` outright, and
//!    then runs [`CharGenState::apply_template`],
//!    [`CharGenState::randomize_start_area`],
//!    [`CharGenState::constrain_all_by_heritage`] and the four style
//!    re-applies. So a heritage change **re-applies the profession and
//!    re-rolls the town**. `Reset` zeroes all four budgets and passes 0 to
//!    this setter, which re-seeds nothing.
//! 2. **The sub-rolls are `RandInt`, not `RollDice`** (§6.6.1.1) — zero-based,
//!    with the field's *current* value excluded, headgear over `count + 1`
//!    (−1 = bare is a legal value) and templates over `1..count−1` (index 0,
//!    Custom, is never rolled). [`CharGenRandom`] is that arithmetic.
//! 3. **`totalNumSkills` is the constructor's**: one plus the highest
//!    SKILL_TABLE key — **55** on retail data, not the table's 38 entries
//!    (§6.6.5). [`CharGenState::skill_levels`] is a flat array of that length;
//!    index 0 and the sixteen key gaps stay `Undef` forever, and §6.13's
//!    payload carries all 55.
//! 4. **`ApplyTemplate` guards both skill lists**: the normal list goes
//!    through `SetSkillLevel`, so it inherits the same `balance < 0` refusal
//!    the primary list is charged under (§6.6.4). Nothing in it can drive the
//!    remainder negative.
//! 5. **`ResetSkillLevels` does not untrain everything** (§6.6.3). A skill
//!    whose trained cost is ≤ 0 comes back **Trained**; on retail data six do,
//!    for every heritage — 14 Arcane Lore (the heritage override) and 15, 22,
//!    24, 36, 40 (SKILL_TABLE cost 0). A client that resets to Untrained shows
//!    six wrong rows and ships the wrong payload.
//!
//! ## The two things §6.14 says to get right early
//!
//! 1. **The attribute array is indexed by ATTRIBUTE id, not layout order.**
//!    The enum is Strength 1, Endurance 2, **Quickness 3, Coordination 4**,
//!    Focus 5, Self 6; the profession page lists Coordination *before*
//!    Quickness, and the CHAR_GEN templates store declaration order too
//!    (`dat/chargen.md` §4.2). Everything here takes an **id**
//!    ([`CharGenState::attribute`], [`CharGenState::set_attribute`]) and the
//!    two middle ones cannot swap.
//! 2. **The balance rotation's cursor is MODULE-STATIC** (§6.6.2). Where a
//!    call stops is where the next one starts, across characters — so it is a
//!    process global here too ([`balance_cursor`]), not a field. A client that
//!    keeps it per-state diverges from retail after the first balance.
//!
//! ## What is deliberately absent
//!
//! §6.15 (A·R52) enumerated the dead fields, so this state does not carry
//! them: `method`, `advancedMethod`, `spellKnown`, `linkingWord`, `password`
//! (never written, never read, **not even zeroed by the constructor**), the
//! four `*Frozen` flags (`RandomizeCharacter` sets three as its last three
//! instructions and nothing anywhere reads any of the four), `setupChanged`
//! and `animID`. `setupID` is next to them and is genuinely live — the
//! appearance viewport draws that model — so it *is* here.
//!
//! The palette machinery is absent for a different reason: `trueFacePal`, the
//! four `*PaletteTemplateIDs` / `*PalSetIDs` arrays and the four
//! `num*Colors` counts belong to `ClientCharGenState` and to §6.10.1's colour
//! rules, which the appearance page (A2.2b) owns. Where §6.6.1.1 orders a
//! palette hook between two rolls, the order is kept and the hook is a
//! comment.

use std::sync::atomic::{AtomicUsize, Ordering};

use ac_dat::chargen::{CharGenData, HeritageGroup, SexCg, TemplateCg};
use ac_dat::charsheet::SkillTable;
use ac_object::enums::SkillAdvancementClass;
use ac_types::DataId;

/// The two DAT tables the creation state reads. Bundled, and **borrowed**:
/// retail's `CharGenState` caches the CHAR_GEN pointer for its lifetime, but
/// [`crate::sheet`] already establishes the shape this crate uses — the state
/// owns no table and every method that needs one takes it.
#[derive(Debug, Clone, Copy)]
pub struct CharGenTables<'a> {
    /// `0x0E000002`, fetched once by UNIQUEDB enum `0x0E` (`dat/chargen.md`).
    pub chargen: &'a CharGenData,
    /// `0x0E000004`, the fallback for a skill the heritage does not override
    /// (§6.6.3 / `dat/chargen.md` §4.1).
    pub skills: &'a SkillTable,
    /// The CLOTHING records the four style setters read (`ui/frontend.md` §6.10.3), by DID,
    /// already walked into hash order ([`clothing_candidates`]). `None`, or a DID absent from
    /// the map, is `StoreColorInformation`'s "the record will not load": count 0.
    pub clothing: Option<&'a ClothingColourTables>,
}

/// One CLOTHING record's palette templates as `StoreColorInformation` walks them
/// (`ui/frontend.md` §6.10.3): `(key, subpalEffects[0].palSet)` for every template with at least
/// one subpal effect, in the template hash's **in-memory order**. Membership in the gender's
/// `mClothingColorsList` is tested per call.
pub type ClothingColourTables = std::collections::HashMap<u32, Vec<(u32, u32)>>;

/// §6.10.3's walk order over `_paletteTemplatesHash`: bucket = `key % table_size` (the DAT
/// header's `table_size` as-is), buckets 0 upward, each chain head first — `add` inserts at the
/// head, so within a bucket the DAT's stored order reversed. Templates with no subpal effect are
/// skipped (they are never kept).
pub fn clothing_candidates(table: &ac_dat::clothing::ClothingTable) -> Vec<(u32, u32)> {
    let size = table.template_table_size.max(1);
    let mut order: Vec<(usize, u32, u32)> = table
        .templates
        .iter()
        .enumerate()
        .filter_map(|(i, (key, t))| t.subpal_effects.first().map(|e| (i, *key, e.pal_set.0)))
        .collect();
    order.sort_by(|a, b| (a.1 % size).cmp(&(b.1 % size)).then(b.0.cmp(&a.0)));
    order.into_iter().map(|(_, k, p)| (k, p)).collect()
}

/// A clothing slot's colour lists (`ui/frontend.md` §6.10.3): `num*Colors`, the kept template
/// keys (`*PaletteTemplateIDs`) and their PalSets (`*PalSetIDs`). A style of −1 zeroes the count
/// and leaves both arrays as they were (every reader is guarded by the count).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SlotColors {
    pub count: i32,
    pub templates: Vec<u32>,
    pub palsets: Vec<u32>,
}

impl SlotColors {
    /// §6.13's payload word: `0 ≤ colour < count ? templates[colour] : 0`.
    pub fn template_for(&self, colour: i32) -> u32 {
        if colour >= 0 && colour < self.count {
            self.templates.get(colour as usize).copied().unwrap_or(0)
        } else {
            0
        }
    }

    /// `Get*PalSetID(i)` — the swatch PalSet for colour `i`, guarded by the count.
    pub fn palset(&self, i: i32) -> Option<u32> {
        (i >= 0 && i < self.count)
            .then(|| self.palsets.get(i as usize).copied())
            .flatten()
    }
}

/// The four clothing slots, in `EParts` order 6..9.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClothingSlot {
    Headgear,
    Shirt,
    Trousers,
    Footwear,
}

/// §6.6.2: every attribute starts at, and never goes below, **10**.
pub const ATTRIBUTE_FLOOR: i32 = 10;

/// The six ATTRIBUTE ids, in id order. Distinct from [`BALANCE_ROTATION`],
/// which is an *order* — anywhere the job is "all six", say so with this.
pub const ATTRIBUTE_IDS: [u32; 6] = [1, 2, 3, 4, 5, 6];

/// §6.6.2's fixed rotation, as ATTRIBUTE **ids**: Strength, Endurance,
/// **Coordination, Quickness**, Focus, Self.
///
/// Numerically this is the same sequence as [`crate::sheet::ATTRIBUTE_ROW_ORDER`]
/// and `ac_dat::chargen::TEMPLATE_ATTRIBUTE_IDS`, and they are **three
/// different facts** that happen to coincide: the character sheet's on-screen
/// row order (`character.md` §3.7), this record's field declaration order
/// (`chargen.md` §4.2), and the order `BalanceAttributes` walks
/// (`frontend.md` §6.6.2). Sharing one constant would assert they must move
/// together, which nothing says. `rotation_matches_the_other_two_orders`
/// pins the coincidence instead, so a future divergence shows up as a failing
/// test rather than as silently-wrong arithmetic.
pub const BALANCE_ROTATION: [u32; 6] = [1, 2, 4, 3, 5, 6];

/// §6.6.4: below this the fitted template becomes 0, Custom. "The cutoff is a
/// named constant in the image."
pub const FIT_CUTOFF: f64 = 0.75;

/// §6.6.4: the three terms' exponents.
const FIT_ATTR_EXP: f64 = 2.5;
const FIT_TRAINED_EXP: f64 = 3.0;
const FIT_PRIMARY_EXP: f64 = 3.5;

/// §6.6.4: what each third contributes when its input list or sum is empty.
const FIT_ATTR_EMPTY: f64 = 0.25;
const FIT_TRAINED_EMPTY: f64 = 0.30;
const FIT_PRIMARY_EMPTY: f64 = 0.45;

/// §6.6.4: index 0 — the Adventurer/Custom row — is never scored, and is what
/// `FitTemplateToCharacter` falls back to below [`FIT_CUTOFF`].
pub const TEMPLATE_CUSTOM: i32 = 0;

/// §6.6.2: `Reset` leaves `template_` at **−1**, not 0 — "no template", which
/// is the value `ApplyTemplate` refuses to apply and `ConstrainAllByHeritage`
/// falls back to when the new heritage has fewer templates. Distinct from
/// [`TEMPLATE_CUSTOM`], which is a real row on the profession page.
pub const TEMPLATE_NONE: i32 = -1;

/// §6.6.1.1: "after `Reset` every style and colour is −1", which is what makes
/// the sub-rolls' exclusions exclude nothing on a fresh character.
pub const STYLE_NONE: i32 = -1;

/// §6.6.1.1: the CRT `rand()`'s inclusive maximum. Both the `>> 15` of
/// [`CharGenRandom::rand_int`] and the `1/32767` of
/// [`CharGenRandom::rand_real`] are read off it, and they are **not** the same
/// constant — the shift divides by 32768, the shade divides by 32767.
pub const RAND_MAX: i32 = 32767;

/// §6.6.3 / `dat/chargen.md` §4.1: neither the heritage nor the SKILL_TABLE
/// prices this skill. `GetSkillTrainedCost` returns −1 and so do we; a client
/// must not let it into arithmetic, where it would *grant* credits.
pub const COST_UNPRICED: i32 = -1;

/// §6.15.3: `Reset` seeds `setupID` to this, and `SetHeritageGroup` adopts the
/// heritage record's value on a change. Five call sites in three callers read
/// it; it is the model the appearance viewport draws.
pub const RESET_SETUP_ID: DataId = DataId(0x0200_0054);

/// §6.6.1: a start area outside the heritage's own primary list leaves
/// `startArea` at this.
pub const START_AREA_NONE: i32 = -1;

/// §6.6.1: `RandomizeCharacter` rolls the heritage `1..=3`, or `1..=4` with
/// Throne of Destiny. **None of heritages 5..13 can ever come up at random.**
const RANDOM_HERITAGE_MAX: u32 = 3;
const RANDOM_HERITAGE_MAX_TOD: u32 = 4;

/// §6.6.4 / §6.6.1.1: the two Olthoi heritages, which have exactly one
/// template and whose `template_` is forced to 0 by `ApplyTemplate`.
const OLTHOI_SOLDIER: u32 = 12;
const OLTHOI_SPITTER: u32 = 13;

/// §6.6.1.1: `RandomizeSkills` draws at most this many times before it falls
/// through to the greedy pass.
const RANDOM_SKILL_DRAWS: u32 = 100;

/// §6.6.2: the balance rotation's cursor is a **module-level static** — where
/// it stops is where the next call starts, and a new character does not reset
/// it. Process-global here for the same reason it is in retail; there is one
/// creation screen per client.
static BALANCE_CURSOR: AtomicUsize = AtomicUsize::new(0);

/// Read the module-static rotation cursor (§6.6.2). Exposed so a test can
/// observe the carry-over that makes this state module-level rather than
/// per-character.
pub fn balance_cursor() -> usize {
    BALANCE_CURSOR.load(Ordering::Relaxed) % BALANCE_ROTATION.len()
}

/// Set the module-static rotation cursor (§6.6.2). Retail has no such setter —
/// the static simply starts at its zero-initialised value — and this exists so
/// a test can pin a starting point without depending on what ran before it.
pub fn set_balance_cursor(v: usize) {
    BALANCE_CURSOR.store(v % BALANCE_ROTATION.len(), Ordering::Relaxed);
}

fn slot(id: u32) -> Option<usize> {
    (1..=6).contains(&id).then(|| id as usize - 1)
}

/// §6.6.1 and §6.6.1.1: the two generators creation draws on, and the four
/// derived forms built on the second.
///
/// **They are different functions.** `Random::RollDice(1, n)` rolls the
/// heritage and the gender and nothing else; every list pick inside the six
/// sub-randomisers is `RandInt`, over the CRT's own `rand()`. The state owns
/// no generator (retail's does not either — `rand()` is process-global), so
/// this is the seam: a page supplies the real one, a test supplies a scripted
/// one, and every roll below is reproducible from the `rand()` sequence.
pub trait CharGenRandom {
    /// `Random::RollDice(low, high)` — **inclusive** both ends (§6.6.1).
    fn roll_dice(&mut self, low: u32, high: u32) -> u32;

    /// The CRT `rand()`, `0..=32767` ([`RAND_MAX`]). The three forms below are
    /// built on it exactly the way the image builds them.
    fn rand(&mut self) -> i32;

    /// `RandInt(n)` = `(rand() × n) >> 15` (§6.6.1.1) — a value in `0..n−1`,
    /// **zero-based**.
    ///
    /// The image is `IMUL` then `CDQ / AND edx,0x7FFF / ADD / SAR 15`, which
    /// is the signed divide-by-32768 idiom: it truncates *toward zero*, not
    /// toward −∞. Written out here rather than as `>> 15` so that a negative
    /// product behaves the way retail's does; with `rand() ≥ 0` and the small
    /// `n` every caller passes, the two agree.
    fn rand_int(&mut self, n: i32) -> i32 {
        let p = self.rand().wrapping_mul(n);
        p.wrapping_add((p >> 31) & RAND_MAX) >> 15
    }

    /// `RandInt(n, exclude)` (§6.6.1.1): **0 outright when `n <= 1`**, whatever
    /// `exclude` is; otherwise the same draw, repeated until it differs from
    /// `exclude`. So with `n ≥ 2` and a current value in range, a page's Random
    /// button always changes the thing it rolls.
    fn rand_int_excl(&mut self, n: i32, exclude: i32) -> i32 {
        if n <= 1 {
            return 0;
        }
        loop {
            let v = self.rand_int(n);
            if v != exclude {
                return v;
            }
        }
    }

    /// `GetRandomReal` — `rand() × (1/32767)` (§6.6.1.1), a double in `[0, 1]`
    /// at 1/32767 steps. Note the divisor: 32767, where [`Self::rand_int`]
    /// divides by 32768.
    fn rand_real(&mut self) -> f64 {
        f64::from(self.rand()) * (1.0 / f64::from(RAND_MAX))
    }
}

/// `CharGenState` (§6.6) — the fields the six pages actually touch.
#[derive(Debug, Clone, PartialEq)]
pub struct CharGenState {
    /// §6.6: the DAT key; every page reads it. **0 means "no heritage"** —
    /// `Reset` leaves it there (§6.6.2's `h = 0` arm), and every sub-randomiser
    /// refuses to run against it.
    pub heritage_group: u32,
    /// §6.6: the DAT sub-key, 1 = Male, 2 = Female; 0 after `Reset`.
    pub gender: u32,
    /// §6.15.3: live, unlike its two neighbours.
    pub setup_id: DataId,

    /// §6.10: appearance indices. Written and read by the appearance page
    /// only; carried here because they are `CharGenState`'s fields and the
    /// create payload (§6.13) reads them. All −1 after a `Reset`
    /// ([`STYLE_NONE`]).
    pub eyes_strip: i32,
    pub nose_strip: i32,
    pub mouth_strip: i32,
    pub hair_style: i32,
    pub hair_color: i32,
    pub eye_color: i32,
    /// headgear, shirt, trousers, footwear — style then colour. A headgear
    /// style of −1 is **bare-headed**, and §6.6.1.1's roll can produce it.
    pub headgear_style: i32,
    pub headgear_color: i32,
    pub shirt_style: i32,
    pub shirt_color: i32,
    pub trousers_style: i32,
    pub trousers_color: i32,
    pub footwear_style: i32,
    pub footwear_color: i32,
    /// §6.6: `skinShade`, `hairShade`, then the four clothing shades.
    pub skin_shade: f64,
    pub hair_shade: f64,
    pub headgear_shade: f64,
    pub shirt_shade: f64,
    pub trousers_shade: f64,
    pub footwear_shade: f64,
    /// §6.10.3's per-slot colour lists, written by the four `Set*Style` setters.
    pub headgear_colors: SlotColors,
    pub shirt_colors: SlotColors,
    pub trousers_colors: SlotColors,
    pub footwear_colors: SlotColors,

    /// §6.8: the profession, which is also the template **index** — or
    /// [`TEMPLATE_NONE`] for "none", which is what `Reset` leaves.
    pub template: i32,
    /// §6.6.2: indexed by ATTRIBUTE id − 1. Private so nothing can index it
    /// by layout order.
    attributes: [i32; 6],
    /// §6.6.2 `bAttribLocked`, same indexing.
    locked: [bool; 6],
    pub total_atrb_credits: i32,
    pub remaining_atrb_credits: i32,

    /// §6.6.5: **one plus the highest SKILL_TABLE key** — 55 on retail data,
    /// over 38 entries. Written by the constructor and by nothing else;
    /// `Reset` never touches it.
    pub total_num_skills: i32,
    /// §6.6.3/§6.6.5: the per-skill advancement class, a flat array of
    /// [`Self::total_num_skills`] entries **indexed by skill id**. Index 0 and
    /// the sixteen key gaps are never written by anything and keep the
    /// constructor's `Undef`; §6.13 step 2 ships the array as it stands.
    pub skill_levels: Vec<SkillAdvancementClass>,
    pub total_skill_credits: i32,
    pub remaining_skill_credits: i32,

    /// §6.12: the one editable field in the wizard. Trimming and the two
    /// refusals are `DoFinish`'s (§6.4), not this state's.
    pub name: String,
    /// §6.11: an index into the record's start-area list, or
    /// [`START_AREA_NONE`].
    pub start_area: i32,
    /// §6.6: written by the selection screen, read by `DoFinish`.
    pub slot: i32,
    /// §6.13: written **only on the admin branches**; there is no path that
    /// sets `create_as_envoy` without `create_as_admin`.
    pub create_as_admin: bool,
    pub create_as_envoy: bool,
}

impl CharGenState {
    /// The constructor (§6.6.5), in its own order — which matters.
    ///
    /// It fetches CHAR_GEN and the SKILL_TABLE, calls `Reset` **once while the
    /// skill array is still NULL** (so that `Reset`'s `ResetSkillLevels` is
    /// guarded out and nothing comes back Trained), then walks the table's
    /// hash for `totalNumSkills = highest key + 1`, allocates the array at
    /// that length and fills it with `Undef`.
    ///
    /// So a freshly constructed state is **all `Undef`, heritage 0, every
    /// budget 0** — not a playable character. §6.6.1's `RandomizeCharacter` is
    /// what makes one, and the shell runs it before any page is built.
    pub fn new(tables: &CharGenTables, rng: &mut dyn CharGenRandom) -> CharGenState {
        let mut s = CharGenState {
            heritage_group: 0,
            gender: 0,
            setup_id: RESET_SETUP_ID,
            eyes_strip: STYLE_NONE,
            nose_strip: STYLE_NONE,
            mouth_strip: STYLE_NONE,
            hair_style: STYLE_NONE,
            hair_color: STYLE_NONE,
            eye_color: STYLE_NONE,
            headgear_style: STYLE_NONE,
            headgear_color: STYLE_NONE,
            shirt_style: STYLE_NONE,
            shirt_color: STYLE_NONE,
            trousers_style: STYLE_NONE,
            trousers_color: STYLE_NONE,
            footwear_style: STYLE_NONE,
            footwear_color: STYLE_NONE,
            skin_shade: 0.0,
            hair_shade: 0.0,
            headgear_shade: 0.0,
            shirt_shade: 0.0,
            trousers_shade: 0.0,
            footwear_shade: 0.0,
            headgear_colors: SlotColors::default(),
            shirt_colors: SlotColors::default(),
            trousers_colors: SlotColors::default(),
            footwear_colors: SlotColors::default(),
            template: TEMPLATE_NONE,
            attributes: [ATTRIBUTE_FLOOR; 6],
            locked: [false; 6],
            total_atrb_credits: 0,
            remaining_atrb_credits: 0,
            total_num_skills: 0,
            skill_levels: Vec::new(),
            total_skill_credits: 0,
            remaining_skill_credits: 0,
            name: String::new(),
            start_area: START_AREA_NONE,
            slot: 0,
            create_as_admin: false,
            create_as_envoy: false,
        };
        // `Reset` first, against the empty array -- the ctor's own order.
        s.reset(tables, rng);
        s.total_num_skills = total_num_skills(tables.skills);
        s.skill_levels = vec![SkillAdvancementClass::Undef; s.total_num_skills.max(0) as usize];
        s
    }

    /// `CharGenState::Reset` (§6.6.2/§6.6.3): **zero all four budget fields**,
    /// clear the locks, put the six attributes back on their floor, leave
    /// `template_` and `startArea` at −1 and every style and colour at −1, then
    /// `SetHeritageGroup(0)` and `SetGender(0)`.
    ///
    /// It re-seeds **nothing** — the heritage-0 arm of the setter does not read
    /// a record — and it never writes `totalNumSkills` (§6.6.5): that is the
    /// constructor's, once, for the life of the state.
    ///
    /// `ApplyDefaultTemplate` runs last in retail. Its body is not in §6.6, and
    /// with the heritage at 0 there is nothing it can observably do — every
    /// template path is guarded on a real heritage — so it is not modelled
    /// here. `atrbMin` / `atrbMax` (10 / 100) are seeded here in retail too;
    /// §6.8's page owns both bounds and nothing in this state reads them.
    pub fn reset(&mut self, tables: &CharGenTables, rng: &mut dyn CharGenRandom) {
        self.total_atrb_credits = 0;
        self.remaining_atrb_credits = 0;
        self.total_skill_credits = 0;
        self.remaining_skill_credits = 0;
        self.attributes = [ATTRIBUTE_FLOOR; 6];
        self.locked = [false; 6];
        self.template = TEMPLATE_NONE;
        self.start_area = START_AREA_NONE;
        self.setup_id = RESET_SETUP_ID;
        self.eyes_strip = STYLE_NONE;
        self.nose_strip = STYLE_NONE;
        self.mouth_strip = STYLE_NONE;
        self.hair_style = STYLE_NONE;
        self.hair_color = STYLE_NONE;
        self.eye_color = STYLE_NONE;
        self.headgear_style = STYLE_NONE;
        self.headgear_color = STYLE_NONE;
        self.shirt_style = STYLE_NONE;
        self.shirt_color = STYLE_NONE;
        self.trousers_style = STYLE_NONE;
        self.trousers_color = STYLE_NONE;
        self.footwear_style = STYLE_NONE;
        self.footwear_color = STYLE_NONE;
        self.set_heritage_group(tables, 0, rng);
        self.set_gender(tables, 0);
    }

    /// The heritage record this state is on (`ACCharGenData::GetHG`).
    pub fn heritage<'a>(&self, tables: &CharGenTables<'a>) -> Option<&'a HeritageGroup> {
        tables.chargen.heritage(self.heritage_group)
    }

    /// The `(heritage, gender)` record every sub-randomiser fetches — `None`
    /// unless **both** are non-zero (§6.6.1.1).
    fn sex<'a>(&self, tables: &CharGenTables<'a>) -> Option<&'a SexCg> {
        if self.heritage_group == 0 || self.gender == 0 {
            return None;
        }
        self.heritage(tables)?.genders.get(self.gender)
    }

    /// `CharGenState::SetGender(g)` (`ui/frontend.md` §6.10.4 (a), A·R345, item CG4): write
    /// `mGender` — the only field it writes itself (no Setup, MotionTable, sound, palette or
    /// scale) — then [`Self::constrain_all_by_gender`], the palette hook, and the four
    /// `Set*Style` calls with the CURRENT styles (each re-reads its CLOTHING table from the new
    /// gender's list and re-clamps its colour, §6.10.3).
    ///
    /// The six callers (§6.10.4 (d)): the Appearance page's Female (2) / Male (1) Buttons, its
    /// `InitializePage` flip (the OTHER gender, once per creator), `RandomizeCharacter`
    /// (`RollDice(1, 2)`), `Reset` (0 → the zero arm), and the barber (not built).
    pub fn set_gender(&mut self, tables: &CharGenTables, gender: u32) {
        self.gender = gender;
        self.constrain_all_by_gender(tables);
        // then UpdateTrueFacePal (the palette hook, §6.10.1)
        self.set_headgear_style(tables, self.headgear_style);
        self.set_shirt_style(tables, self.shirt_style);
        self.set_trousers_style(tables, self.trousers_style);
        self.set_footwear_style(tables, self.footwear_style);
    }

    /// `CharGenState::ConstrainAllByGender()` (§6.10.4 (b)). With a heritage and a gender: the
    /// fourteen clamps in order, one rule — `field ≥ count → count − 1`, else untouched, a SIGNED
    /// compare (a −1 is always kept, nothing is raised). The strips and the hair style against the
    /// new gender's lists; the eye and hair colours the same (the palette hook only when clamped);
    /// each clothing style through its own setter; each clothing colour against the colour count
    /// the state holds AT THAT MOMENT — so a hat held by Face mode (count 0) turns any colour ≥ 0
    /// into −1. No skin row, no shade touched.
    ///
    /// With heritage 0 or gender 0 (the zero arm): the three strips, the hair and eye colours,
    /// the hair style and the four clothing colours −1; the six shades −1.0; the four
    /// `Set*Style(−1)`.
    pub fn constrain_all_by_gender(&mut self, tables: &CharGenTables) {
        fn over(v: i32, n: usize) -> Option<i32> {
            let n = n as i32;
            (v >= n).then_some(n - 1)
        }
        let Some(sex) = self.sex(tables) else {
            self.eyes_strip = STYLE_NONE;
            self.nose_strip = STYLE_NONE;
            self.mouth_strip = STYLE_NONE;
            self.skin_shade = -1.0; // then UpdateTrueFacePal
            self.hair_shade = -1.0; // then UpdateTrueFacePal
            self.hair_color = STYLE_NONE; // then UpdateTrueFacePal
            self.eye_color = STYLE_NONE; // then UpdateTrueFacePal
            self.hair_style = STYLE_NONE;
            self.headgear_color = STYLE_NONE;
            self.headgear_shade = -1.0;
            self.shirt_color = STYLE_NONE;
            self.shirt_shade = -1.0;
            self.trousers_color = STYLE_NONE;
            self.trousers_shade = -1.0;
            self.footwear_color = STYLE_NONE;
            self.footwear_shade = -1.0;
            self.set_headgear_style(tables, STYLE_NONE);
            self.set_shirt_style(tables, STYLE_NONE);
            self.set_trousers_style(tables, STYLE_NONE);
            self.set_footwear_style(tables, STYLE_NONE);
            return;
        };
        // 1–4: the three strips and the hair style.
        if let Some(v) = over(self.eyes_strip, sex.eye_strips.len()) {
            self.eyes_strip = v;
        }
        if let Some(v) = over(self.nose_strip, sex.nose_strips.len()) {
            self.nose_strip = v;
        }
        if let Some(v) = over(self.mouth_strip, sex.mouth_strips.len()) {
            self.mouth_strip = v;
        }
        if let Some(v) = over(self.hair_style, sex.hair_styles.len()) {
            self.hair_style = v;
        }
        // 5–6: the eye and hair colours (the palette hook only when clamped).
        if let Some(v) = over(self.eye_color, sex.eye_colors.len()) {
            self.eye_color = v; // then UpdateTrueFacePal
        }
        if let Some(v) = over(self.hair_color, sex.hair_colors.len()) {
            self.hair_color = v; // then UpdateTrueFacePal
        }
        // 7–14: each clothing style through its setter, then its colour against the count the
        // state holds now.
        if let Some(v) = over(self.headgear_style, sex.headgear.len()) {
            self.set_headgear_style(tables, v);
        }
        if let Some(v) = over(
            self.headgear_color,
            self.headgear_colors.count.max(0) as usize,
        ) {
            self.headgear_color = v;
        }
        if let Some(v) = over(self.shirt_style, sex.shirts.len()) {
            self.set_shirt_style(tables, v);
        }
        if let Some(v) = over(self.shirt_color, self.shirt_colors.count.max(0) as usize) {
            self.shirt_color = v;
        }
        if let Some(v) = over(self.trousers_style, sex.pants.len()) {
            self.set_trousers_style(tables, v);
        }
        if let Some(v) = over(
            self.trousers_color,
            self.trousers_colors.count.max(0) as usize,
        ) {
            self.trousers_color = v;
        }
        if let Some(v) = over(self.footwear_style, sex.footwear.len()) {
            self.set_footwear_style(tables, v);
        }
        if let Some(v) = over(
            self.footwear_color,
            self.footwear_colors.count.max(0) as usize,
        ) {
            self.footwear_color = v;
        }
    }

    /// `SetHeritageGroup(h)` (§6.6.2) — **the re-seed, and five more things**.
    ///
    /// `mHeritageGroup` is written first, before the record is looked at. For
    /// `h ≠ 0` the record's `setupID` is adopted and then, in order:
    ///
    /// 1. `totalAtrbCredits` from the record, and `remainingAtrbCredits`
    ///    recomputed as that total minus **the six attributes as they stand** —
    ///    they are not reset, so switching a spent 330-point character to
    ///    Olthoi Soldier leaves the remainder deeply negative until step 3;
    /// 2. `totalSkillCredits` **and** `remainingSkillCredits` both set to the
    ///    record's count — the skill remainder is reset outright;
    /// 3. [`Self::apply_template`] — so a heritage change **re-applies the
    ///    profession**; with `template_ = −1` or gender 0 it only clears locks;
    /// 4. [`Self::randomize_start_area`] — the town is **re-rolled** from the
    ///    new heritage's own list;
    /// 5. [`Self::constrain_all_by_heritage`];
    /// 6. the palette hook and the four `Set*Style` re-applies.
    ///
    /// For `h = 0` — only `Reset` passes it — nothing is re-seeded and step 5's
    /// zero arm does the work. Returns false for a non-zero key the record does
    /// not carry.
    pub fn set_heritage_group(
        &mut self,
        tables: &CharGenTables,
        key: u32,
        rng: &mut dyn CharGenRandom,
    ) -> bool {
        if key == 0 {
            self.heritage_group = 0;
        } else {
            let Some(h) = tables.chargen.heritage(key) else {
                return false;
            };
            self.heritage_group = key;
            if h.setup_id != self.setup_id {
                self.setup_id = h.setup_id;
            }
            // 1. the attribute budget, against the attributes as they stand
            self.total_atrb_credits = h.num_attribute_credits;
            self.update_remaining_atrb_credits();
            // 2. BOTH skill fields, from the same value
            self.total_skill_credits = h.num_skill_credits;
            self.remaining_skill_credits = h.num_skill_credits;
        }
        self.apply_template(tables); // 3
        self.randomize_start_area(tables, rng); // 4
        self.constrain_all_by_heritage(tables); // 5
                                                // 6. the palette hook, then the four Set*Style re-applies -- which in
                                                // retail rebuild the palette-template / palset arrays and the four
                                                // colour counts for the new heritage (all §6.10.1's, none of them
                                                // here).
        self.set_headgear_style(tables, self.headgear_style);
        self.set_shirt_style(tables, self.shirt_style);
        self.set_trousers_style(tables, self.trousers_style);
        self.set_footwear_style(tables, self.footwear_style);
        true
    }

    /// `ConstrainAllByHeritage` (§6.6.2 step 5): clamp `template_` below the
    /// record's template count (else [`TEMPLATE_NONE`]), recompute the skill
    /// remainder from scratch, and run [`Self::reset_skill_levels`] if that went
    /// negative.
    ///
    /// Its "the new total is smaller than the old" arm is unreachable from
    /// `SetHeritageGroup`, which has just set the two equal.
    ///
    /// The **zero arm** — no heritage — is what gives `Reset` its end state:
    /// both totals 0, the attribute remainder −Σ(attributes), the skill
    /// remainder 0, `template_` −1, the name emptied, `startArea` −1.
    pub fn constrain_all_by_heritage(&mut self, tables: &CharGenTables) {
        let Some(n) = self.heritage(tables).map(|h| h.templates.len() as i32) else {
            self.total_atrb_credits = 0;
            self.update_remaining_atrb_credits();
            self.total_skill_credits = 0;
            self.remaining_skill_credits = 0;
            self.template = TEMPLATE_NONE;
            self.name.clear();
            self.start_area = START_AREA_NONE;
            return;
        };
        // §6.10.4 (d): right after fetching the heritage, the fourteen gender clamps against the
        // NEW heritage's record for the unchanged gender (item CG4).
        self.constrain_all_by_gender(tables);
        if self.template >= n {
            self.template = TEMPLATE_NONE;
        }
        self.update_remaining_skill_credits(tables);
        if self.remaining_skill_credits < 0 {
            self.reset_skill_levels(tables);
        }
    }

    // ---- §6.6.2 attribute credits -----------------------------------------

    /// The value of an ATTRIBUTE **id** (1..=6).
    pub fn attribute(&self, id: u32) -> Option<i32> {
        slot(id).map(|i| self.attributes[i])
    }

    /// Whether an attribute's padlock is down (§6.8).
    pub fn is_locked(&self, id: u32) -> bool {
        slot(id).is_some_and(|i| self.locked[i])
    }

    /// The padlock toggle (§6.8): the padlock and the Scrollbar change state
    /// and `bAttribLocked[i]` follows.
    pub fn set_locked(&mut self, id: u32, locked: bool) {
        if let Some(i) = slot(id) {
            self.locked[i] = locked;
        }
    }

    /// `GetAbsRemainingCredits(k)` — **how far attribute `k` may rise**
    /// (§6.6.2): `totalAtrbCredits` minus, for each of the six, its current
    /// value if it is *locked* or is *k* itself, and **10** otherwise. So an
    /// unlocked attribute is treated as spendable down to its floor.
    pub fn abs_remaining_credits(&self, id: u32) -> i32 {
        let Some(k) = slot(id) else { return 0 };
        let spent: i32 = (0..6)
            .map(|i| {
                if self.locked[i] || i == k {
                    self.attributes[i]
                } else {
                    ATTRIBUTE_FLOOR
                }
            })
            .sum();
        self.total_atrb_credits - spent
    }

    /// `SetStrength(v, balance)` and its five siblings (§6.6.2), by ATTRIBUTE
    /// id: **refuse to raise** when [`Self::abs_remaining_credits`] for that
    /// attribute is 0, write the value, optionally run
    /// [`Self::balance_attributes`], and finally recompute
    /// `remainingAtrbCredits` as the total minus the sum of the six.
    ///
    /// Note what is *not* here: no clamp. §6.6.2 says an attribute "never goes
    /// below 10", but the setter it describes does not enforce that — the
    /// **page** does (§6.8: the Scrollbar's reported position is floored at 10
    /// and the typed value is committed clamped to 10..100), and
    /// `BalanceAttributes` only ever decrements an attribute that is already
    /// above 10. Clamping here as well would be an invention, and one that
    /// would silently disagree with retail for any caller that is not the
    /// page.
    pub fn set_attribute(&mut self, id: u32, value: i32, balance: bool) -> bool {
        let Some(k) = slot(id) else { return false };
        if value > self.attributes[k] && self.abs_remaining_credits(id) == 0 {
            return false;
        }
        self.attributes[k] = value;
        if balance {
            self.balance_attributes(id);
        }
        self.update_remaining_atrb_credits();
        true
    }

    /// `BalanceAttributes(k)` (§6.6.2): spend the overdraft by walking the
    /// other five in [`BALANCE_ROTATION`], decrementing each unlocked
    /// attribute that is above 10 by one and skipping `k` itself.
    ///
    /// **The cursor is the module static** — this call starts where the last
    /// one stopped and leaves it wherever it stops, so the same edit applied
    /// twice does not necessarily take from the same attributes.
    ///
    /// The loop stops when a full lap of six takes nothing, which is what
    /// makes it terminate when everything eligible is already at the floor.
    pub fn balance_attributes(&mut self, id: u32) {
        let Some(k) = slot(id) else { return };
        let mut cursor = balance_cursor();
        let mut overdraft = self.attributes.iter().sum::<i32>() - self.total_atrb_credits;
        while overdraft > 0 {
            let mut took = false;
            for _ in 0..BALANCE_ROTATION.len() {
                let i = slot(BALANCE_ROTATION[cursor]).expect("rotation holds ids 1..=6");
                cursor = (cursor + 1) % BALANCE_ROTATION.len();
                if i != k && !self.locked[i] && self.attributes[i] > ATTRIBUTE_FLOOR {
                    self.attributes[i] -= 1;
                    overdraft -= 1;
                    took = true;
                    break;
                }
            }
            if !took {
                break;
            }
        }
        set_balance_cursor(cursor);
    }

    /// §6.6.2's last step: `totalAtrbCredits` minus the sum of the six.
    pub fn update_remaining_atrb_credits(&mut self) {
        self.remaining_atrb_credits = self.total_atrb_credits - self.attributes.iter().sum::<i32>();
    }

    // ---- §6.6.3 skill credits ---------------------------------------------

    /// `ACCharGenData::GetSkillTrainedCost` (§6.6.3 / `chargen.md` §4.1): the
    /// **heritage's** own list first — on a hit that entry's cost is returned
    /// outright, and the `SkillBase` cost is never consulted — then the
    /// SKILL_TABLE, then [`COST_UNPRICED`].
    ///
    /// The real function takes a gender too and never consults it. That is a
    /// dead parameter a client "must not fix into a lookup key", so this one
    /// does not take it.
    pub fn skill_trained_cost(&self, tables: &CharGenTables, skill: u32) -> i32 {
        if let Some(o) = self
            .heritage(tables)
            .and_then(|h| h.skill_override(skill as i32))
        {
            return o.normal_cost;
        }
        tables
            .skills
            .get(skill)
            .map_or(COST_UNPRICED, |b| b.trained_cost as i32)
    }

    /// `ACCharGenData::GetSkillSpecializedCost` — the same rule, the other
    /// column.
    pub fn skill_specialized_cost(&self, tables: &CharGenTables, skill: u32) -> i32 {
        if let Some(o) = self
            .heritage(tables)
            .and_then(|h| h.skill_override(skill as i32))
        {
            return o.primary_cost;
        }
        tables
            .skills
            .get(skill)
            .map_or(COST_UNPRICED, |b| b.specialized_cost as i32)
    }

    /// What one advancement class costs for one skill. Untrained is free;
    /// specialising costs the **specialise** cost outright, which is why
    /// trained → specialised charges the difference (§6.9).
    pub fn skill_price(
        &self,
        tables: &CharGenTables,
        skill: u32,
        class: SkillAdvancementClass,
    ) -> i32 {
        match class {
            SkillAdvancementClass::Undef | SkillAdvancementClass::Untrained => 0,
            SkillAdvancementClass::Trained => self.skill_trained_cost(tables, skill),
            SkillAdvancementClass::Specialized => self.skill_specialized_cost(tables, skill),
        }
    }

    /// `CharGenState::GetSkillScore(skill)` — `ui/frontend.md` **§6.9.1.1**,
    /// the whole body.
    ///
    /// One function feeds all four consumers a closed census of both images
    /// finds: the skills page's binder, the row score `0x10000302`, the info
    /// box's title `" (%d)"` (§6.9.2) and the summary page's skill rows
    /// (§6.12.1). There is no second, term-free scorer anywhere, so a client
    /// that fixes this fixes all four.
    ///
    /// Three early returns, all landing on the same `XOR EAX,EAX` — and each
    /// is a **0 that the row prints**, not a blank, because `SetSkillText`
    /// `%d`-formats the result unconditionally before it even looks at the
    /// class:
    ///
    /// 1. the `SKILL_TABLE` has no row for `skill`;
    /// 2. **`class < row._min_level`** — a *signed* compare against
    ///    `SkillBase::_min_level`, which is a `SKILL_ADVANCEMENT_CLASS` and not
    ///    a character level. On retail data every row carries `_min_level` 1 or
    ///    2, so in practice an UNTRAINED skill whose `_min_level` is 2 scores 0
    ///    whatever the attributes are — §6.9's **Unuseable Untrained**
    ///    section. The two are *independent tests on one field* that coincide
    ///    on retail data: this implements the compare, **not** "zero if the row
    ///    sorted into the fourth section";
    /// 3. `_formula._z == 0`, the DAT formula's own failure return.
    ///
    /// Otherwise it is `SkillFormula::Calculate` over this state's attributes
    /// — `GetAttribute` is a six-arm jump table on the ATTRIBUTE **id**, whose
    /// order is not the field order (3 = Quickness, 4 = Coordination) and which
    /// returns **0** outside 1..6, the arm the 13 single-attribute rows take
    /// because they author `_attr2 = 0`. [`Self::attribute`] is that map and
    /// this indexes nothing itself.
    ///
    /// …plus the **class term**: `+5` Trained, `+10` Specialized, nothing for
    /// Untrained or Undef. Those are the same two numbers §6.9.2's info box
    /// spells out as *"Training Bonus  +5"* / *"Specialization Bonus  +10"* —
    /// the box explains the term, the score carries it. A class of 2 or 3 that
    /// is still below `_min_level` never reaches here; step 2 has returned.
    ///
    /// **This replaces the bare formula this client used to run** — the
    /// past-the-spec reading that stood in while §6.9.1 gave only the format.
    /// That one was 5 low on every Trained row, 10 low on every Specialized,
    /// and printed a number in every Unuseable Untrained row where retail
    /// prints 0.
    pub fn skill_score(&self, tables: &CharGenTables, skill: u32) -> i32 {
        // 1. the row must exist.
        let Some(base) = tables.skills.get(skill) else {
            return 0;
        };
        // 2. the class, then the `_min_level` gate. An id outside
        //    `0..totalNumSkills` reads Undef (0), which is below every
        //    `_min_level` retail ships.
        let class = self
            .skill_level(skill)
            .unwrap_or(SkillAdvancementClass::Undef);
        if (class as u32 as i32) < base.min_level as i32 {
            return 0;
        }
        // 3. the formula, over `GetAttribute` of its two attribute ids.
        let f = &base.formula;
        let attr = |id: u32| self.attribute(id).unwrap_or(0).max(0) as u32;
        let Some(v) = f.calculate(attr(f.attr1), attr(f.attr2)) else {
            return 0;
        };
        v + match class {
            SkillAdvancementClass::Trained => 5,
            SkillAdvancementClass::Specialized => 10,
            _ => 0,
        }
    }

    /// The advancement class a skill is currently at — `None` for an id
    /// outside `0..totalNumSkills`, which is exactly `SetSkillLevel`'s range
    /// check (§6.6.5). An id *inside* the range that no skill owns reads
    /// `Undef`, and stays there.
    pub fn skill_level(&self, skill: u32) -> Option<SkillAdvancementClass> {
        self.skill_levels.get(skill as usize).copied()
    }

    /// `ResetSkillLevels` (§6.6.3) — **not "every skill untrained"**.
    ///
    /// Sets `remainingSkillCredits = totalSkillCredits` and then, provided the
    /// array is allocated and there is a heritage, prices every id in
    /// `1..totalNumSkills` through the two cost functions and writes:
    ///
    /// | costs | class |
    /// |---|---|
    /// | either < 0 (unpriced) | **left alone** — a gap keeps `Undef` |
    /// | trained > 0 | Untrained |
    /// | trained ≤ 0 < specialised | **Trained** |
    /// | both ≤ 0 | Specialised |
    ///
    /// The remainder is not charged for any of them — they cost nothing. On
    /// retail data six skills come back **Trained** for every heritage: 14
    /// Arcane Lore through the CHAR_GEN override, and 15 Magic Defense, 22
    /// Jump, 24 Run, 36 Loyalty, 40 Salvaging through the SKILL_TABLE.
    ///
    /// Retail's guard is `mGender != -1` — **not** `!= 0`, so this body runs
    /// for gender 0 while `ApplyTemplate`, which calls it, does not. With
    /// `gender` unsigned here that comparison can never fail, so only the array
    /// and the heritage are checked.
    pub fn reset_skill_levels(&mut self, tables: &CharGenTables) {
        self.remaining_skill_credits = self.total_skill_credits;
        if self.skill_levels.is_empty() || self.heritage_group == 0 {
            return;
        }
        for id in 1..self.total_num_skills {
            let trained = self.skill_trained_cost(tables, id as u32);
            let specialized = self.skill_specialized_cost(tables, id as u32);
            if trained < 0 || specialized < 0 {
                continue;
            }
            self.skill_levels[id as usize] = if trained > 0 {
                SkillAdvancementClass::Untrained
            } else if specialized > 0 {
                SkillAdvancementClass::Trained
            } else {
                SkillAdvancementClass::Specialized
            };
        }
    }

    /// `SetSkillLevel(skill, class)` (§6.6.3): refuses out-of-range skills and
    /// classes outside 1..3, **refunds** the current class's price, charges
    /// the new class's, and writes only if the balance stays ≥ 0.
    ///
    /// An unpriceable skill ([`COST_UNPRICED`]) is refused rather than
    /// charged: a negative price would *grant* credits. That is also what
    /// keeps §6.6.5's sixteen key gaps out of the arithmetic — the range check
    /// admits them, the pricers do not.
    ///
    /// §6.6.4: `ApplyTemplate`'s **normal** list goes through here, so it
    /// inherits this refusal.
    pub fn set_skill_level(
        &mut self,
        tables: &CharGenTables,
        skill: u32,
        class: SkillAdvancementClass,
    ) -> bool {
        if class == SkillAdvancementClass::Undef {
            return false;
        }
        let Some(current) = self.skill_level(skill) else {
            return false;
        };
        let refund = self.skill_price(tables, skill, current);
        let charge = self.skill_price(tables, skill, class);
        if refund < 0 || charge < 0 {
            return false;
        }
        let balance = self.remaining_skill_credits + refund - charge;
        if balance < 0 {
            return false;
        }
        self.skill_levels[skill as usize] = class;
        self.remaining_skill_credits = balance;
        true
    }

    /// `UpdateRemainingSkillCredits()` (§6.6.3): recompute from scratch —
    /// `totalSkillCredits` minus the price of every skill currently trained or
    /// specialised.
    pub fn update_remaining_skill_credits(&mut self, tables: &CharGenTables) {
        let spent: i32 = self
            .skill_levels
            .iter()
            .enumerate()
            .map(|(id, class)| self.skill_price(tables, id as u32, *class).max(0))
            .sum();
        self.remaining_skill_credits = self.total_skill_credits - spent;
    }

    // ---- §6.6.4 templates --------------------------------------------------

    /// §6.8: a profession Button writes the template index; the caller then
    /// re-applies (clear locks → fit → repaint).
    pub fn set_template(&mut self, index: i32) {
        self.template = index;
    }

    /// The template record this state is on.
    pub fn template_record<'a>(&self, tables: &CharGenTables<'a>) -> Option<&'a TemplateCg> {
        if self.template < 0 {
            return None;
        }
        self.heritage(tables)?.templates.get(self.template as usize)
    }

    /// `ApplyTemplate()` (§6.6.4): clear all six attribute locks, force
    /// `template_ = 0` for the two Olthoi heritages, and then — **only** with a
    /// heritage, a gender and a template — copy the template's six attributes
    /// with balancing off, run [`Self::reset_skill_levels`], train the *normal*
    /// list through [`Self::set_skill_level`] and specialise the *primary* list
    /// inline.
    ///
    /// **Both lists are guarded** (A·R79): the normal list inherits
    /// `SetSkillLevel`'s own `balance < 0` refusal, the primary list carries
    /// the same test inline. Nothing here can drive the remainder negative; a
    /// template that overran its budget would simply lose its last skills.
    ///
    /// The two arms differ in two small ways, and both are kept: the primary
    /// arm never goes through `SetSkillLevel` (its class is always 3, so there
    /// is no class check), and a primary skill the normal list has just trained
    /// is refunded **at the trained price** before being charged the
    /// specialised one.
    pub fn apply_template(&mut self, tables: &CharGenTables) {
        self.locked = [false; 6];
        if matches!(self.heritage_group, OLTHOI_SOLDIER | OLTHOI_SPITTER) {
            self.template = TEMPLATE_CUSTOM;
        }
        if self.heritage_group == 0 || self.gender == 0 || self.template == TEMPLATE_NONE {
            return;
        }
        let Some(t) = self.template_record(tables).cloned() else {
            return;
        };
        for id in ATTRIBUTE_IDS {
            if let Some(v) = t.attribute(id) {
                self.set_attribute(id, v, false);
            }
        }
        self.reset_skill_levels(tables);
        for s in &t.normal_skills {
            self.set_skill_level(tables, *s as u32, SkillAdvancementClass::Trained);
        }
        for s in &t.primary_skills {
            let id = *s as u32;
            let Some(current) = self.skill_level(id) else {
                continue;
            };
            let refund = self.skill_price(tables, id, current);
            let charge = self.skill_specialized_cost(tables, id);
            if refund < 0 || charge < 0 {
                continue;
            }
            let balance = self.remaining_skill_credits + refund - charge;
            if balance < 0 {
                continue;
            }
            self.skill_levels[id as usize] = SkillAdvancementClass::Specialized;
            self.remaining_skill_credits = balance;
        }
    }

    /// `FitTemplateToCharacter()` (§6.6.4) — the inverse, and what makes the
    /// profession page's highlight follow manual edits. Scores **every
    /// template from index 1 onward** (index 0, the Adventurer/Custom row, is
    /// never scored) as the sum of three thirds, takes the highest, and
    /// writes 0 (Custom) when the best is below [`FIT_CUTOFF`]. Returns the
    /// winning score.
    pub fn fit_template_to_character(&mut self, tables: &CharGenTables) -> f64 {
        let Some(h) = self.heritage(tables) else {
            self.template = TEMPLATE_CUSTOM;
            return 0.0;
        };
        let mut best = 0.0f64;
        let mut best_idx = TEMPLATE_CUSTOM;
        for (idx, t) in h.templates.iter().enumerate().skip(1) {
            let score = self.template_score(t);
            if score > best {
                best = score;
                best_idx = idx as i32;
            }
        }
        self.template = if best < FIT_CUTOFF {
            TEMPLATE_CUSTOM
        } else {
            best_idx
        };
        best
    }

    /// One template's fit score (§6.6.4's three thirds). Public because the
    /// profession page displays nothing else about it, and because a score is
    /// far easier to test than the assignment it drives.
    pub fn template_score(&self, t: &TemplateCg) -> f64 {
        // attributes: pow(sum min(char, tmpl) / sum tmpl, 2.5) / 3
        let sum_t: i32 = t.attributes.iter().sum();
        let attr = if sum_t == 0 {
            FIT_ATTR_EMPTY
        } else {
            let sum_min: i32 = ATTRIBUTE_IDS
                .iter()
                .filter_map(|id| Some(self.attribute(*id)?.min(t.attribute(*id)?)))
                .sum();
            (f64::from(sum_min) / f64::from(sum_t)).powf(FIT_ATTR_EXP) / 3.0
        };

        // trained: pow(matched / n, 3.0) / 3, matched = the template's normal
        // skills the character has at trained OR BETTER.
        let n = t.normal_skills.len();
        let trained = if n == 0 {
            FIT_TRAINED_EMPTY
        } else {
            let matched = t
                .normal_skills
                .iter()
                .filter(|s| {
                    self.skill_level(**s as u32)
                        .is_some_and(|c| c >= SkillAdvancementClass::Trained)
                })
                .count();
            (matched as f64 / n as f64).powf(FIT_TRAINED_EXP) / 3.0
        };

        // primary: pow(score / 2n, 3.5) / 3, score = 1 per trained and 2 per
        // specialised primary skill.
        let m = t.primary_skills.len();
        let primary = if m == 0 {
            FIT_PRIMARY_EMPTY
        } else {
            let score: u32 = t
                .primary_skills
                .iter()
                .map(|s| match self.skill_level(*s as u32) {
                    Some(SkillAdvancementClass::Trained) => 1,
                    Some(SkillAdvancementClass::Specialized) => 2,
                    _ => 0,
                })
                .sum();
            (f64::from(score) / (2 * m) as f64).powf(FIT_PRIMARY_EXP) / 3.0
        };

        attr + trained + primary
    }

    // ---- §6.8's derived values, which §6.12.1's summary reads --------------

    /// §6.8: **Health is `Endurance × 0.5`** (the constant is in the image).
    /// Computed in the page rather than stored — offered here because
    /// §6.12.1's ten attribute rows include it and the summary page has no
    /// other source.
    pub fn health(&self) -> i32 {
        self.attribute(2).unwrap_or(0) / 2
    }

    /// §6.8: Stamina is Endurance.
    pub fn stamina(&self) -> i32 {
        self.attribute(2).unwrap_or(0)
    }

    /// §6.8: Mana is Self.
    pub fn mana(&self) -> i32 {
        self.attribute(6).unwrap_or(0)
    }

    // ---- §6.6.1 a fresh screen is always a random character ---------------

    /// `RandomizeCharacter(accountHasThroneOfDestiny)` (§6.6.1), in order:
    /// `Reset`; `RollDice(1, 3|4)` into [`Self::set_heritage_group`];
    /// `RollDice(1, 2)` into [`Self::set_gender`]; appearance; headgear, shirt,
    /// trousers, footwear; template; start area.
    ///
    /// **The order matters twice.** The heritage is set while the gender is
    /// still 0, so the `ApplyTemplate` inside `SetHeritageGroup` does nothing
    /// but clear the locks — the template is applied for real only by
    /// [`Self::randomize_template`]. And `RandomizeStartArea` runs **twice**,
    /// once inside the heritage setter and once at the end; both from the
    /// heritage's own list, so the second roll replaces the first.
    ///
    /// The four `*Frozen` flags retail sets as its last three instructions are
    /// §6.15's dead fields and are not carried.
    ///
    /// Two consequences §6.6.1 says a client must not miss, both implemented
    /// exactly: **only the four original heritages are ever rolled** (none of
    /// 5..13 can come up, and Viamontian only with the expansion), and **the
    /// start area is rolled from the heritage's own `mPrimaryStartAreaList`**,
    /// validated against the record's list, leaving [`START_AREA_NONE`] on a
    /// value outside it.
    pub fn randomize_character(
        &mut self,
        tables: &CharGenTables,
        throne_of_destiny: bool,
        rng: &mut dyn CharGenRandom,
    ) {
        self.reset(tables, rng);
        self.randomize_heritage_group(tables, throne_of_destiny, rng);
        self.set_gender(tables, rng.roll_dice(1, 2));
        self.randomize_appearance(tables, rng);
        self.randomize_headgear(tables, rng, false);
        self.randomize_shirt(tables, rng);
        self.randomize_trousers(tables, rng);
        self.randomize_footwear(tables, rng);
        self.randomize_template(tables, rng);
        self.randomize_start_area(tables, rng);
    }

    /// `RandomizeHeritageGroup(ToD)` (§6.6.1) — the heritage page's Random
    /// arm, and `RandomizeCharacter`'s second step. `RollDice(1, 3)`, or
    /// `1..=4` with the expansion.
    pub fn randomize_heritage_group(
        &mut self,
        tables: &CharGenTables,
        throne_of_destiny: bool,
        rng: &mut dyn CharGenRandom,
    ) -> bool {
        let max = if throne_of_destiny {
            RANDOM_HERITAGE_MAX_TOD
        } else {
            RANDOM_HERITAGE_MAX
        };
        let key = rng.roll_dice(1, max);
        self.set_heritage_group(tables, key, rng)
    }

    /// `RandomizeAppearance` (§6.6.1.1): the three face strips, the skin and
    /// hair shades, the hair and eye colours, then the hair style — each list
    /// pick `RandInt(count, the field's current value)`, each shade
    /// `rand()/32767`, and **any pick whose list is empty skipped**.
    ///
    /// Retail's body takes an argument that selects a `GetRandomInt(7, …)` arm
    /// for the hair style. **That arm is dead** — all four call sites in either
    /// image pass 0 — so it is not modelled and this method takes no argument.
    ///
    /// The palette hook (`UpdateTrueFacePal`, §6.10.1) fires after each shade
    /// and after each of the two colours; the order is kept below as comments,
    /// because the state this module carries has no palette to update.
    pub fn randomize_appearance(&mut self, tables: &CharGenTables, rng: &mut dyn CharGenRandom) {
        let Some(sex) = self.sex(tables) else { return };
        if !sex.eye_strips.is_empty() {
            self.eyes_strip = rng.rand_int_excl(sex.eye_strips.len() as i32, self.eyes_strip);
        }
        if !sex.nose_strips.is_empty() {
            self.nose_strip = rng.rand_int_excl(sex.nose_strips.len() as i32, self.nose_strip);
        }
        if !sex.mouth_strips.is_empty() {
            self.mouth_strip = rng.rand_int_excl(sex.mouth_strips.len() as i32, self.mouth_strip);
        }
        self.skin_shade = rng.rand_real(); // then UpdateTrueFacePal
        self.hair_shade = rng.rand_real(); // then UpdateTrueFacePal
        if !sex.hair_colors.is_empty() {
            self.hair_color = rng.rand_int_excl(sex.hair_colors.len() as i32, self.hair_color);
            // then UpdateTrueFacePal
        }
        if !sex.eye_colors.is_empty() {
            self.eye_color = rng.rand_int_excl(sex.eye_colors.len() as i32, self.eye_color);
            // then UpdateTrueFacePal
        }
        if !sex.hair_styles.is_empty() {
            self.hair_style = rng.rand_int_excl(sex.hair_styles.len() as i32, self.hair_style);
        }
    }

    /// `RandomizeHeadgear(arg)` (§6.6.1.1) — **the odd one of the four**.
    ///
    /// It rolls over `count + 1` values and sets the style to `result − 1`, so
    /// **−1, bare-headed, is one of the outcomes**. `exclude_current` is
    /// retail's argument: `RandomizeCharacter` passes 0 (no exclusion — a fresh
    /// character may keep what it has), `RandomizeClothing` passes 1, so the
    /// appearance page's Random always changes the hat.
    pub fn randomize_headgear(
        &mut self,
        tables: &CharGenTables,
        rng: &mut dyn CharGenRandom,
        exclude_current: bool,
    ) {
        let Some(sex) = self.sex(tables) else { return };
        let n = sex.headgear.len() as i32 + 1;
        let v = if exclude_current {
            rng.rand_int_excl(n, self.headgear_style + 1)
        } else {
            rng.rand_int(n)
        };
        self.set_headgear_style(tables, v - 1);
        // `numHeadgearColors`, as the setter just wrote it (§6.10.3).
        let colors = self.headgear_colors.count;
        if colors != 0 {
            self.headgear_color = rng.rand_int_excl(colors, self.headgear_color);
        }
        self.headgear_shade = rng.rand_real();
    }

    /// `RandomizeShirt` (§6.6.1.1): `SetShirtStyle(RandInt(count, shirtStyle))`,
    /// then the colour with the current colour excluded, then the shade.
    pub fn randomize_shirt(&mut self, tables: &CharGenTables, rng: &mut dyn CharGenRandom) {
        let Some(sex) = self.sex(tables) else { return };
        let v = rng.rand_int_excl(sex.shirts.len() as i32, self.shirt_style);
        self.set_shirt_style(tables, v);
        // `numShirtColors`, as the setter just wrote it (§6.10.3).
        self.shirt_color = rng.rand_int_excl(self.shirt_colors.count, self.shirt_color);
        self.shirt_shade = rng.rand_real();
    }

    /// `RandomizeTrousers` — the same shape as [`Self::randomize_shirt`].
    pub fn randomize_trousers(&mut self, tables: &CharGenTables, rng: &mut dyn CharGenRandom) {
        let Some(sex) = self.sex(tables) else { return };
        let v = rng.rand_int_excl(sex.pants.len() as i32, self.trousers_style);
        self.set_trousers_style(tables, v);
        // `numTrousersColors`, as the setter just wrote it (§6.10.3).
        self.trousers_color = rng.rand_int_excl(self.trousers_colors.count, self.trousers_color);
        self.trousers_shade = rng.rand_real();
    }

    /// `RandomizeFootwear` — the same shape as [`Self::randomize_shirt`].
    pub fn randomize_footwear(&mut self, tables: &CharGenTables, rng: &mut dyn CharGenRandom) {
        let Some(sex) = self.sex(tables) else { return };
        let v = rng.rand_int_excl(sex.footwear.len() as i32, self.footwear_style);
        self.set_footwear_style(tables, v);
        // `numFootwearColors`, as the setter just wrote it (§6.10.3).
        self.footwear_color = rng.rand_int_excl(self.footwear_colors.count, self.footwear_color);
        self.footwear_shade = rng.rand_real();
    }

    /// `RandomizeClothing(arg)` (§6.6.1.1): headgear — **with the argument** —
    /// then shirt, trousers, footwear. The appearance page passes 1 at all
    /// three of its call sites.
    pub fn randomize_clothing(
        &mut self,
        tables: &CharGenTables,
        rng: &mut dyn CharGenRandom,
        exclude_current: bool,
    ) {
        self.randomize_headgear(tables, rng, exclude_current);
        self.randomize_shirt(tables, rng);
        self.randomize_trousers(tables, rng);
        self.randomize_footwear(tables, rng);
    }

    /// `RandomizeTemplate` (§6.6.1.1) — the profession page's Random arm.
    ///
    /// The two Olthoi heritages write `template_ = 1` and let `ApplyTemplate`
    /// force it back to 0. Everything else rolls **only if the heritage has
    /// more than one template**: `RandInt(count − 1, template_ − 1) + 1`, so
    /// **index 0 (Custom) is never rolled** and the current template is
    /// excluded — the pool is 1..6 on retail data.
    pub fn randomize_template(&mut self, tables: &CharGenTables, rng: &mut dyn CharGenRandom) {
        if self.heritage_group == 0 || self.gender == 0 {
            return;
        }
        if matches!(self.heritage_group, OLTHOI_SOLDIER | OLTHOI_SPITTER) {
            self.template = 1;
            self.apply_template(tables);
            return;
        }
        let n = self
            .heritage(tables)
            .map_or(0, |h| h.templates.len() as i32);
        if n <= 1 {
            return;
        }
        self.template = rng.rand_int_excl(n - 1, self.template - 1) + 1;
        if self.template != TEMPLATE_NONE {
            self.apply_template(tables);
        }
    }

    /// `RandomizeStartArea` (§6.6.1.1): `mPrimaryStartAreaList[RandInt(count,
    /// −1)]` — **−1 excludes nothing**, unlike every other sub-roll — validated
    /// against the record's start-area count, leaving [`START_AREA_NONE`] on a
    /// value outside it.
    ///
    /// The only sub-randomiser that needs the heritage alone; it runs from
    /// `SetHeritageGroup` while the gender is still 0.
    pub fn randomize_start_area(&mut self, tables: &CharGenTables, rng: &mut dyn CharGenRandom) {
        if self.heritage_group == 0 {
            return;
        }
        let Some(h) = self.heritage(tables) else {
            return;
        };
        if h.primary_start_areas.is_empty() {
            return;
        }
        let i = rng.rand_int_excl(h.primary_start_areas.len() as i32, -1);
        let pick = h.primary_start_areas[i as usize] as i32;
        self.start_area = if pick >= 0 && (pick as usize) < tables.chargen.start_areas.len() {
            pick
        } else {
            START_AREA_NONE
        };
    }

    /// `SetStartArea(v)` (§6.11) — the town page's four Buttons, and the town
    /// page's Random arm, which rolls `RandInt(3)` (or `RandInt(4)` with the
    /// expansion) **directly over 0..2 / 0..3, not from the heritage's primary
    /// list** (§6.6.1). The two are different rolls and this is the setter both
    /// end at.
    pub fn set_start_area(&mut self, v: i32) {
        self.start_area = v;
    }

    /// `RandomizeSkills` (§6.6.1.1) — the skills page's Random arm.
    ///
    /// [`Self::reset_skill_levels`], then up to 100 draws of
    /// `RandInt(totalNumSkills)`: an **untrained** pick is trained only on an
    /// odd iteration, a **trained** pick is specialised on any — both through
    /// [`Self::set_skill_level`], so both inherit its refusal — stopping as soon
    /// as the remainder reaches 0. Then a greedy ascending pass over
    /// `1..totalNumSkills` spends what is left: train an untrained skill if its
    /// trained cost fits, specialise a trained one if refund + specialised cost
    /// fits. Both arms are `SetSkillLevel`'s exact arithmetic, which is why the
    /// image's inline stores need no separate model here.
    ///
    /// The parity is the loop counter's low bit (`TEST bl,1`), counted from the
    /// first draw as iteration 0 — so the *second*, *fourth*, … draws are the
    /// ones that may train. Nothing observable outside a matched `rand()`
    /// stream distinguishes that from the other phase.
    pub fn randomize_skills(&mut self, tables: &CharGenTables, rng: &mut dyn CharGenRandom) {
        if self.heritage_group == 0 || self.gender == 0 {
            return;
        }
        self.reset_skill_levels(tables);
        for i in 0..RANDOM_SKILL_DRAWS {
            if self.remaining_skill_credits == 0 {
                break;
            }
            let id = rng.rand_int(self.total_num_skills) as u32;
            match self.skill_level(id) {
                Some(SkillAdvancementClass::Untrained) if i % 2 == 1 => {
                    self.set_skill_level(tables, id, SkillAdvancementClass::Trained);
                }
                Some(SkillAdvancementClass::Trained) => {
                    self.set_skill_level(tables, id, SkillAdvancementClass::Specialized);
                }
                _ => {}
            }
        }
        for id in 1..self.total_num_skills {
            match self.skill_level(id as u32) {
                Some(SkillAdvancementClass::Untrained) => {
                    self.set_skill_level(tables, id as u32, SkillAdvancementClass::Trained);
                }
                Some(SkillAdvancementClass::Trained) => {
                    self.set_skill_level(tables, id as u32, SkillAdvancementClass::Specialized);
                }
                _ => {}
            }
        }
    }

    // ---- the four style setters (`ui/frontend.md` §6.10.3) ----------------------

    /// `Set{Headgear,Shirt,Trousers,Footwear}Style(style)` — one body four times
    /// (`ui/frontend.md` §6.10.3, item CG2):
    ///
    /// 1. `num*Colors = 0`; without a heritage and a gender, store the style and stop;
    /// 2. `style == −1`: store −1 and stop — the count stays 0, both arrays keep their contents;
    /// 3. otherwise `StoreColorInformation(the style's clothingTable)`, then the colour clamp —
    ///    headgear first raises a negative colour to 0, all four lower a colour `≥ count` to
    ///    `count − 1` — then store the style.
    pub fn set_clothing_style(&mut self, tables: &CharGenTables, slot: ClothingSlot, style: i32) {
        self.slot_colors_mut(slot).count = 0;
        let Some(sex) = self.sex(tables) else {
            *self.slot_style_mut(slot) = style;
            return;
        };
        if style == -1 {
            *self.slot_style_mut(slot) = -1;
            return;
        }
        let list = match slot {
            ClothingSlot::Headgear => &sex.headgear,
            ClothingSlot::Shirt => &sex.shirts,
            ClothingSlot::Trousers => &sex.pants,
            ClothingSlot::Footwear => &sex.footwear,
        };
        // [DERIVED — §6.10.3 indexes `m*List[style]` unguarded; a style past this gender's list
        // (reachable only through a gender change, whose constraints are not stated — CG1's STOP)
        // is read here as a record that will not load: count 0]
        let did = usize::try_from(style)
            .ok()
            .and_then(|i| list.get(i))
            .map(|st| st.clothing_table.0);
        *self.slot_colors_mut(slot) = store_color_information(tables, did, sex);
        let count = self.slot_colors_mut(slot).count;
        let colour = self.slot_color_mut(slot);
        if slot == ClothingSlot::Headgear && *colour < 0 {
            *colour = 0;
        }
        if *colour >= count {
            *colour = count - 1;
        }
        *self.slot_style_mut(slot) = style;
    }

    /// `SetHeadgearStyle(v)` — [`Self::set_clothing_style`].
    pub fn set_headgear_style(&mut self, tables: &CharGenTables, v: i32) {
        self.set_clothing_style(tables, ClothingSlot::Headgear, v);
    }

    /// `SetShirtStyle(v)` — [`Self::set_clothing_style`].
    pub fn set_shirt_style(&mut self, tables: &CharGenTables, v: i32) {
        self.set_clothing_style(tables, ClothingSlot::Shirt, v);
    }

    /// `SetTrousersStyle(v)` — [`Self::set_clothing_style`].
    pub fn set_trousers_style(&mut self, tables: &CharGenTables, v: i32) {
        self.set_clothing_style(tables, ClothingSlot::Trousers, v);
    }

    /// `SetFootwearStyle(v)` — [`Self::set_clothing_style`].
    pub fn set_footwear_style(&mut self, tables: &CharGenTables, v: i32) {
        self.set_clothing_style(tables, ClothingSlot::Footwear, v);
    }

    /// A slot's colour lists.
    pub fn slot_colors(&self, slot: ClothingSlot) -> &SlotColors {
        match slot {
            ClothingSlot::Headgear => &self.headgear_colors,
            ClothingSlot::Shirt => &self.shirt_colors,
            ClothingSlot::Trousers => &self.trousers_colors,
            ClothingSlot::Footwear => &self.footwear_colors,
        }
    }

    fn slot_colors_mut(&mut self, slot: ClothingSlot) -> &mut SlotColors {
        match slot {
            ClothingSlot::Headgear => &mut self.headgear_colors,
            ClothingSlot::Shirt => &mut self.shirt_colors,
            ClothingSlot::Trousers => &mut self.trousers_colors,
            ClothingSlot::Footwear => &mut self.footwear_colors,
        }
    }

    fn slot_style_mut(&mut self, slot: ClothingSlot) -> &mut i32 {
        match slot {
            ClothingSlot::Headgear => &mut self.headgear_style,
            ClothingSlot::Shirt => &mut self.shirt_style,
            ClothingSlot::Trousers => &mut self.trousers_style,
            ClothingSlot::Footwear => &mut self.footwear_style,
        }
    }

    /// A slot's current colour index (`*Color`).
    pub fn slot_color_mut(&mut self, slot: ClothingSlot) -> &mut i32 {
        match slot {
            ClothingSlot::Headgear => &mut self.headgear_color,
            ClothingSlot::Shirt => &mut self.shirt_color,
            ClothingSlot::Trousers => &mut self.trousers_color,
            ClothingSlot::Footwear => &mut self.footwear_color,
        }
    }
}

/// `StoreColorInformation(clothingDID, &count, &templates, &palsets, sex)` (§6.10.3): count 0;
/// both arrays freed; the CLOTHING record, and if it will not load, stop with count 0; then the
/// template hash walked in its in-memory order ([`clothing_candidates`]), keeping a template that
/// has a subpal effect AND whose key is in the gender's `mClothingColorsList` — the list decides
/// membership only, never the order.
fn store_color_information(tables: &CharGenTables, did: Option<u32>, sex: &SexCg) -> SlotColors {
    let mut out = SlotColors::default();
    let Some(cands) = did.and_then(|d| tables.clothing.and_then(|m| m.get(&d))) else {
        return out;
    };
    for &(key, palset) in cands {
        if sex.clothing_colors.contains(&key) {
            out.templates.push(key);
            out.palsets.push(palset);
            out.count += 1;
        }
    }
    out
}

/// §6.6.5: `totalNumSkills` is **one plus the highest SKILL_TABLE key**, over
/// the table's whole hash — 55 on retail data, where the 38 entries are keyed
/// 6..54. An empty table gives 0, and then nothing has a skill array.
pub fn total_num_skills(table: &SkillTable) -> i32 {
    table
        .skills
        .iter()
        .map(|(id, _)| *id as i32)
        .max()
        .map_or(0, |m| m + 1)
}

/// `GetCharGenResult()` (`ui/frontend.md` §6.13) — the state as the create
/// payload.
///
/// **Three of the copies are not straight assignments**, and §6.13 exists
/// because a client that fills `ACCharGenResult` from its page state gets all
/// three wrong:
///
/// 1. **The four clothing colours are translated.** The state holds a colour
///    *index* per slot; the payload gets a palette-template **id**, guarded by
///    that slot's colour count. The six shades pass through unchanged.
/// 2. **The skill array is copied at `totalNumSkills`** — 55 on retail data,
///    not the SKILL_TABLE's 38 entries — so the 17 slots no skill id owns ship
///    as `Undef`, and six of the rest are already `Trained` after any reset.
///    That is [`CharGenState::skill_levels`] as it stands; nothing is filtered.
/// 3. **`classID` is a weenie class id from the WCLASSID map**, chosen by
///    heritage and the admin flag. It is the CALLER's, because the map is a
///    DAT the state does not hold — `ac_proto::chargen::wclassid::row` names
///    the enum row to look up and `::retail_id` says what retail's map answers.
///
/// The attribute order is `CG_Pack`'s, which is the on-screen order and **not**
/// ATTRIBUTE-id order: Strength, Endurance, **Coordination (id 4), Quickness
/// (id 3)**, Focus, Self. Reading them by position would swap the middle pair.
///
/// **The clothing colour words** (`ui/frontend.md` §6.10.3, item CG2): each is the slot's
/// `*PaletteTemplateIDs[colour]` when `0 ≤ colour < num*Colors`, else 0 — the per-style arrays
/// the four setters built in the template hash's order, so a style of −1 (count 0) sends 0.
pub fn get_char_gen_result(
    state: &CharGenState,
    tables: &CharGenTables,
    class_id: u32,
) -> ac_proto::chargen::CharGenResult {
    let _ = tables;
    let attr = |id: u32| state.attribute(id).unwrap_or(ATTRIBUTE_FLOOR);
    ac_proto::chargen::CharGenResult {
        heritage_group: state.heritage_group,
        gender: state.gender,
        eyes_strip: state.eyes_strip,
        nose_strip: state.nose_strip,
        mouth_strip: state.mouth_strip,
        hair_color: state.hair_color,
        eye_color: state.eye_color,
        hair_style: state.hair_style,
        headgear_style: state.headgear_style,
        headgear_color: state.headgear_colors.template_for(state.headgear_color),
        shirt_style: state.shirt_style,
        shirt_color: state.shirt_colors.template_for(state.shirt_color),
        trousers_style: state.trousers_style,
        trousers_color: state.trousers_colors.template_for(state.trousers_color),
        footwear_style: state.footwear_style,
        footwear_color: state.footwear_colors.template_for(state.footwear_color),
        skin_shade: state.skin_shade,
        hair_shade: state.hair_shade,
        headgear_shade: state.headgear_shade,
        shirt_shade: state.shirt_shade,
        trousers_shade: state.trousers_shade,
        footwear_shade: state.footwear_shade,
        template_num: state.template,
        strength: attr(1),
        endurance: attr(2),
        // The two the on-screen order crosses.
        coordination: attr(4),
        quickness: attr(3),
        focus: attr(5),
        self_: attr(6),
        slot: state.slot,
        class_id,
        // Step 2: the array AS IT STANDS, at `totalNumSkills`.
        skill_advancement_classes: state.skill_levels.iter().map(|c| *c as u32).collect(),
        name: ac_proto::wire::PString::new(&state.name),
        // §6.11 leaves `startArea` at −1 when the heritage's own list could not
        // supply one; it reaches the wire as it stands rather than being
        // silently repaired here, because a repair would hide the state bug.
        start_area: state.start_area as u32,
        is_admin: i32::from(state.create_as_admin),
        is_envoy: i32::from(state.create_as_envoy),
    }
}

/// §6.12: a name entry commits only if its buffer length is at most `0x21` —
/// **a length that includes the terminator, so 32 characters**. A longer entry
/// is reverted to the stored name and refused with `ID_CharGen_NameTooLong`; it
/// is not truncated.
pub const NAME_MAX_CHARS: usize = 32;

/// `DoFinish`'s trim (`ui/frontend.md` §6.4 step 1): take the name out of the
/// state, **trim the characters `[`, `]` and space from both ends**, and write
/// it back.
///
/// It is a trim of a SET of three characters at both ends, not a `trim()` — a
/// name like `[GM] Bob` loses the bracket, the letters, the bracket and the
/// space in one pass from the left, which is the point of the bracket
/// characters being in the set at all.
pub fn trim_name(name: &str) -> String {
    name.trim_matches(|c| c == '[' || c == ']' || c == ' ')
        .to_string()
}

/// §6.4's two refusals, as one answer. `DoFinish` refuses with a dialog rather
/// than a send when the summary page never had a name entered, or when the
/// **trimmed** name is one character long.
///
/// Note which way round the second is: it is the length AFTER the trim, so a
/// name of `[a]` trims to one character and is refused.
///
/// **DERIVED (VISIBLE) — the zero-length case.** §6.4 says "one character
/// long" and says nothing about zero, but zero is reachable: §6.12 commits any
/// **non-empty** entry, so an entry of three spaces is stored and trims away to
/// nothing. This refuses it with the same dialog, on the reading that
/// `ID_CharGen_NoNameWarning` ("You must enter a name for this character!") is
/// the sentence for it. Wrong → the client sends an empty name and the server
/// answers, which is a visible outcome rather than a silent one.
pub fn name_is_refused(entered: bool, trimmed: &str) -> bool {
    !entered || trimmed.chars().count() <= 1
}

/// `HUMAN_SETUP_ID` (`ui/frontend.md` §6.17.1): `gmCG3DView`'s constructor value of
/// `m_SetupID`, and the Setup both preview views fall back to when the state gives none.
pub const HUMAN_SETUP_ID: u32 = 0x0200_0001;

/// The preview's CLOTHING records by DID — what `Style_CG.clothingTable` names (§6.17.2 step 7.3).
pub type ClothingRecords = std::collections::HashMap<u32, ac_dat::clothing::ClothingTable>;

impl CharGenState {
    /// `CharGenState::GetSetupID` (`ui/frontend.md` §6.17.2 step 1, A·R337 — it CORRECTS
    /// §6.15.3): with a heritage and a gender, the chosen hair style's `alternateSetup` unless
    /// that is `INVALID_DID` (0), otherwise `Sex_CG.setup` (also when `hairStyle` is −1); the
    /// state's own `setupID` only while heritage or gender is 0.
    pub fn get_setup_id(&self, tables: &CharGenTables) -> u32 {
        let Some(sex) = self.sex(tables) else {
            return self.setup_id.0;
        };
        usize::try_from(self.hair_style)
            .ok()
            .and_then(|i| sex.hair_styles.get(i))
            .map(|h| h.alternate_setup.0)
            .filter(|&d| d != 0)
            .unwrap_or(sex.setup.0)
    }

    /// `GetBaldState` (§6.17.2 step 7.4): the chosen hair style's `bald` byte
    /// (`dat/chargen.md` §5.1 `HairStyle_CG`); no style → not bald.
    pub fn bald_state(&self, tables: &CharGenTables) -> bool {
        self.sex(tables)
            .zip(usize::try_from(self.hair_style).ok())
            .and_then(|(sex, i)| sex.hair_styles.get(i))
            .is_some_and(|h| h.bald)
    }

    /// `gmCG3DView::Update` step 7 (`ui/frontend.md` §6.17.2): the preview model's ObjDesc,
    /// composed fresh in the stated order — the base palette + `Sex_CG.objDesc`; the hair style's;
    /// headgear, trousers, shirt, footwear through `ClothingTable::BuildObjDesc(setup,
    /// template(colour), ShadePackage(shade))`; the eye (bald variant when bald), nose and mouth
    /// strips; then the skin (`skinPalSet` at `skinShade`, 0 / 0xC0 — always), hair
    /// (`mHairColorList[hairColor]` at `hairShade`, 0xC0 / 0x40) and eye (`mEyeColorList[eyeColor]`
    /// directly, 0x100 / 0x40) sub-palettes. A piece whose index is −1 is skipped. `None` without a
    /// heritage and a gender (`Update` then does nothing).
    ///
    /// [DERIVED — §6.17.2 says `+=` "appends its three change lists"; the entries go through the
    /// model's §3.6 `Add*` rules (`dat/clothing.md`), the only composition the model has. On
    /// these records the two differ only if a later piece repeats an earlier piece's part /
    /// texture / range, where both leave the later entry the one applied.]
    pub fn preview_obj_desc(
        &self,
        tables: &CharGenTables,
        setup: u32,
        records: &ClothingRecords,
        mut palset: impl FnMut(DataId) -> Option<ac_dat::texture::PalSet>,
    ) -> Option<ac_dat::clothing::ObjDesc> {
        use ac_dat::clothing::{ObjDesc, ShadePackage, Subpalette};
        let sex = self.sex(tables)?;
        let pick = |v: i32| usize::try_from(v).ok();
        let append = |out: &mut ObjDesc, d: &ObjDesc| {
            for s in &d.subpalettes {
                out.add_subpalette(*s);
            }
            for t in &d.tm_changes {
                out.add_texture_map_change(*t);
            }
            for a in &d.ap_changes {
                out.add_anim_part_change(*a);
            }
        };
        // 1. the base palette and the base body.
        let mut out = ObjDesc {
            palette_id: Some(sex.base_palette),
            ..Default::default()
        };
        append(&mut out, &sex.obj_desc);
        // 2. the hair style.
        if let Some(h) = pick(self.hair_style).and_then(|i| sex.hair_styles.get(i)) {
            append(&mut out, &h.obj_desc);
        }
        // 3. headgear, trousers, shirt, footwear — that order.
        for (slot, list, style, colour, shade) in [
            (
                ClothingSlot::Headgear,
                &sex.headgear,
                self.headgear_style,
                self.headgear_color,
                self.headgear_shade,
            ),
            (
                ClothingSlot::Trousers,
                &sex.pants,
                self.trousers_style,
                self.trousers_color,
                self.trousers_shade,
            ),
            (
                ClothingSlot::Shirt,
                &sex.shirts,
                self.shirt_style,
                self.shirt_color,
                self.shirt_shade,
            ),
            (
                ClothingSlot::Footwear,
                &sex.footwear,
                self.footwear_style,
                self.footwear_color,
                self.footwear_shade,
            ),
        ] {
            let Some(st) = pick(style).and_then(|i| list.get(i)) else {
                continue;
            };
            let Some(table) = records.get(&st.clothing_table.0) else {
                continue;
            };
            let key = self.slot_colors(slot).template_for(colour);
            // A build that fails (a template or PalSet that does not resolve) leaves the
            // entries it had already appended — `BuildObjDesc` writes into the same desc.
            let _ = ac_dat::clothing::build_obj_desc(
                table,
                DataId(setup),
                key,
                &ShadePackage::splat(shade),
                &mut palset,
                &mut out,
            );
        }
        // 4. the eye strip (bald variant when bald), the nose strip, the mouth strip.
        if let Some(e) = pick(self.eyes_strip).and_then(|i| sex.eye_strips.get(i)) {
            append(
                &mut out,
                if self.bald_state(tables) {
                    &e.obj_desc_bald
                } else {
                    &e.obj_desc
                },
            );
        }
        if let Some(n) = pick(self.nose_strip).and_then(|i| sex.nose_strips.get(i)) {
            append(&mut out, &n.obj_desc);
        }
        if let Some(m) = pick(self.mouth_strip).and_then(|i| sex.mouth_strips.get(i)) {
            append(&mut out, &m.obj_desc);
        }
        // 5. the three sub-palettes: skin always, hair and eyes by their index.
        let mut shaded = |set: DataId, shade: f64| palset(set)?.palette_for_shade(shade);
        if let Some(skin) = shaded(sex.skin_pal_set, self.skin_shade) {
            out.add_subpalette(Subpalette {
                sub_id: skin,
                offset: 0,
                num_colors: 0xC0,
            });
        }
        if let Some(set) = pick(self.hair_color).and_then(|i| sex.hair_colors.get(i)) {
            if let Some(hair) = shaded(*set, self.hair_shade) {
                out.add_subpalette(Subpalette {
                    sub_id: hair,
                    offset: 0xC0,
                    num_colors: 0x40,
                });
            }
        }
        if let Some(eye) = pick(self.eye_color).and_then(|i| sex.eye_colors.get(i)) {
            out.add_subpalette(Subpalette {
                sub_id: *eye,
                offset: 0x100,
                num_colors: 0x40,
            });
        }
        Some(out)
    }
}

#[cfg(test)]
mod tests;

/// `ACCharGenData::FormatName(char*)` (`net/messages-outbound.md` §3.13.3.1, A·R242) over
/// a byte string: (1) trailing spaces removed; (2) at most the first 32 bytes; (3) the
/// character filter — each byte judged against its ORIGINAL neighbours; (4) the case
/// classes; (5) plain ASCII ±0x20. Nothing is refused: a name the filter empties is `""`.
/// Item ED2 applies it on the fellowship Create.
pub fn format_name(input: &[u8]) -> Vec<u8> {
    const CAP: usize = 32;
    let letter = |b: u8| b.is_ascii_alphabetic();
    // A byte ≥ 0x80 is "letter-ish" to the apostrophe / hyphen tests, never a letter.
    let letterish = |b: u8| letter(b) || b >= 0x80;
    // 1. Trailing spaces.
    let mut end = input.len();
    while end > 0 && input[end - 1] == b' ' {
        end -= 1;
    }
    // 2. The cap.
    let b = &input[..end.min(CAP)];
    let n = b.len();
    // 3. The filter: `prev` is the input byte before (kept or not), `next` the input
    //    byte after — NUL past the end or the cap.
    let mut kept = Vec::with_capacity(n);
    for i in 0..n {
        let c = b[i];
        let prev = if i > 0 { Some(b[i - 1]) } else { None };
        let next = b.get(i + 1).copied().unwrap_or(0);
        let keep = if letter(c) {
            true
        } else if c == b' ' {
            !(i == 0 || prev == Some(b' ') || i == n - 1)
        } else if c == b'\'' {
            i != 0 && prev != Some(b'\'') && (prev.is_some_and(letterish) || letterish(next))
        } else if c == b'-' {
            prev.is_some_and(letterish) && (letterish(next) || next == b'-')
        } else {
            false
        };
        if keep {
            kept.push(c);
        }
    }
    // 4. The case classes over the kept string.
    #[derive(Clone, Copy, PartialEq)]
    enum Case {
        Upper,
        Lower,
        Keep,
    }
    let k = kept.len();
    let mut class = vec![Case::Lower; k];
    let sep = |b: u8| matches!(b, b' ' | b'\'' | b'-');
    for i in 1..k {
        if sep(kept[i - 1]) {
            class[i] = Case::Keep;
        }
    }
    let starts = std::iter::once(0).chain((1..k).filter(|&i| sep(kept[i - 1])));
    for ws in starts {
        let word = &kept[ws..];
        let has = |p: &[u8]| word.len() >= p.len() && word[..p.len()].eq_ignore_ascii_case(p);
        let mut mark = |at: usize| {
            if at < k {
                class[at] = Case::Keep;
            }
        };
        if [&b"De"[..], b"Di", b"Du", b"Le", b"La", b"Mc"]
            .iter()
            .any(|p| has(p))
        {
            mark(ws + 2);
        }
        if [&b"Mac"[..], b"Von", b"Van"].iter().any(|p| has(p)) {
            mark(ws + 3);
        }
        if has(b"Fitz") {
            mark(ws + 4);
        }
    }
    // A whole run of letter-ish bytes made only of uppercase I / V / X is UPPER.
    let mut i = 0;
    while i < k {
        if !letterish(kept[i]) {
            i += 1;
            continue;
        }
        let s = i;
        while i < k && letterish(kept[i]) {
            i += 1;
        }
        if kept[s..i].iter().all(|b| matches!(b, b'I' | b'V' | b'X')) {
            class[s..i].fill(Case::Upper);
        }
    }
    if k > 0 {
        class[0] = Case::Upper;
    }
    // 5. The apply.
    kept.iter()
        .zip(class)
        .map(|(&b, c)| match c {
            Case::Upper if b.is_ascii_lowercase() => b - 0x20,
            Case::Lower if b.is_ascii_uppercase() => b + 0x20,
            _ => b,
        })
        .collect()
}

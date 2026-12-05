//! The examination window's ITEM panel — `types/appraisal.md` §3.13's 27
//! `Appraisal_Show*` builders, §3.14's `AddItemInfo`, and §3.15's formatters.
//!
//! **What this module is.** `ItemExamineUI::SetAppraiseInfo` runs 27 builders in
//! a fixed order and every line they produce is appended to ONE Text — the
//! display Text `0x1000013C` (§3.12). This module is that dispatcher and those
//! builders: it takes an [`AppraisalProfile`] and an [`Env`] of the lookups the
//! builders reach outside the profile, and returns the finished body as
//! [`TextSpan`]s, so `acre::panels::examine` can hand it straight to the
//! Text binding.
//!
//! **The three laws it is built on.**
//!
//! 1. **§3.14 — every line goes through `AddItemInfo(text, colour,
//!    single_newline)`.** The separator is chosen by the third argument, the
//!    very first line of a fresh panel gets none, and "fresh" is measured in
//!    GLYPHS (`more than one glyph`), not in lines. [`Body::add`] is that method
//!    verbatim.
//! 2. **§3.14.1 — the second argument is a `UICore_Text_font_colors` INDEX**,
//!    never a colour and never a font (§4.18). 0 = the stat carries no
//!    enchantment, 1 = the enchantment bitfield's HIGH half is set for it, 2 =
//!    the low half alone. [`colour_of`] is the three-line rule every enchantable
//!    stat computes it with, and only four builders ever pass anything but 0.
//! 3. **§4.14 — the examination window is NOT translated.** Every literal below
//!    is a C string compiled into retail's own image; the one exception is
//!    `ShowDescription`'s augmentation line (§3.14.2), which is a `StringInfo`
//!    and is the only place this module asks for a string table.
//!
//! **Two of the panel's lines are not a builder's** (§4.19): the blank line
//! after `ShowSet`/`ShowRatings` when either wrote, and `"This item cannot be
//! sold."`. They come from the dispatcher, and [`item_body`] emits them there.
//!
//! **What is not here, and why.** Every `[DERIVED]` note below marks a place
//! where §3.13.1's "Emits" column gives the literal but not the branch, or names
//! a helper `specs/` does not specify. They are listed one by one in
//! `client/BACKLOG.md` under A13 and handed back as RE questions; nothing here
//! is invented silently.

use ac_object::appraisal::AppraisalProfile;
use ac_object::store::PropertyStore;
use ac_ui::binding::TextSpan;

/// `AddItemInfo`'s third argument: **paragraph** — a blank line before this one.
pub const PARA: bool = false;
/// `AddItemInfo`'s third argument: **line** — a single newline before this one.
pub const LINE: bool = true;

/// §3.14.1's three colour indices. They are indices into the display Text's
/// `UICore_Text_font_colors`, which `widgets.md` §4.5 measures as
/// `[normal, green, red]`.
pub mod colour {
    /// The stat carries no enchantment — the Text's own colour.
    pub const NONE: u32 = 0;
    /// `mod_high_font`: the bitfield's high half is set (raised → green).
    pub const HIGH: u32 = 1;
    /// `mod_low_font`: the low half named the stat, the high half did not
    /// (lowered → red).
    pub const LOW: u32 = 2;
    /// §3.16.6's FOURTH entry: the appraisal FAILED (`success == 0`). Only the
    /// examination window's attribute row template `0x10000166` authors it
    /// (`0xFFFFFF00`, yellow); on the character sheet's three-entry array it is
    /// out of range and `SetFontColorHelper` leaves the colour unchanged.
    pub const FAILED: u32 = 3;
}

/// §3.14.1's rule, written once: an `Inq*EnchantmentMod` that **failed** is
/// index 0, one that returned **zero** is `mod_low_font`, anything else is
/// `mod_high_font`. `ac-object`'s accessors return `None` for the failure and
/// the masked high half otherwise, so this is the same three-way test.
pub fn colour_of(modifier: Option<u32>) -> u32 {
    match modifier {
        None => colour::NONE,
        Some(0) => colour::LOW,
        Some(_) => colour::HIGH,
    }
}

// ---------------------------------------------------------------- §3.14 ----

/// The display Text as the builders fill it — `AddItemInfo`'s target.
#[derive(Debug, Clone, Default)]
pub struct Body {
    spans: Vec<TextSpan>,
    /// How many glyphs the Text holds. §3.14 step 1 tests **more than one**,
    /// not "non-empty", so this counts characters rather than lines.
    glyphs: usize,
}

impl Body {
    pub fn new() -> Body {
        Body::default()
    }

    /// `ItemExamineUI::AddItemInfo(text, colour, single_newline)` (§3.14).
    pub fn add(&mut self, text: &str, colour: u32, single_newline: bool) {
        let mut run = String::new();
        if self.glyphs > 1 {
            run.push_str(if single_newline { "\n" } else { "\n\n" });
        }
        run.push_str(text);
        self.glyphs += run.chars().count();
        self.spans.push(TextSpan::new(run, colour));
    }

    /// A line in the panel's default colour.
    pub fn line(&mut self, text: &str) {
        self.add(text, colour::NONE, LINE);
    }

    /// A line after a blank one, in the panel's default colour.
    pub fn para(&mut self, text: &str) {
        self.add(text, colour::NONE, PARA);
    }

    pub fn is_empty(&self) -> bool {
        self.spans.is_empty()
    }

    /// The finished runs, for the indexed-colour Text binding.
    pub fn spans(self) -> Vec<TextSpan> {
        self.spans
    }

    /// The finished body as one string — what the panel would read if every
    /// line took the same colour. Tests and the `--probe-ui` log use it.
    pub fn text(&self) -> String {
        self.spans.iter().map(|s| s.text.as_str()).collect()
    }
}

// ----------------------------------------------------------------- env -----

/// What a builder reads that is **not** in the profile. Retail's builders reach
/// the weenie object, the player's own skills and enchantment registry, the DAT
/// skill/spell tables and the string table; this is that reach, narrowed to what
/// §3.13.1 actually names, with every method defaulting to "I don't have it" so
/// a test env is three lines.
pub trait Env {
    /// `SkillSystem::InqSkillName` — `Unknown Skill` when it fails (§3.13.1
    /// row 14 says so in as many words).
    fn skill_name(&self, _id: u32) -> Option<String> {
        None
    }
    /// `ClientMagicSystem::GetSpellName`.
    fn spell_name(&self, _id: u32) -> Option<String> {
        None
    }
    /// `ClientMagicSystem::GetSpellDescription`.
    fn spell_description(&self, _id: u32) -> Option<String> {
        None
    }
    /// A heritage display name — `AppraisalSystem::InqHeritageGroupDisplayName`
    /// (§3.15.10): `EnumMapper 0x2200000B` **with the three in-code overrides
    /// applied** ([`heritage_override`]).
    fn heritage_name(&self, _id: u32) -> Option<String> {
        None
    }
    /// `AppraisalSystem::InqMaterialName` (`world/inventory.md` GetObjectName step 3): the
    /// `0x27000000` MaterialType table, `_` → space. Row 27's material word and gem names.
    fn material_name(&self, _id: u32) -> Option<String> {
        None
    }
    /// A creature-type display name —
    /// `AppraisalSystem::InqCreatureDisplayName` (§3.15.10): `EnumMapper
    /// 0x2200000E`'s 102 identifier-shaped rows with **every `_` replaced by a
    /// space**. A missing row returns `None` and the noun stays empty.
    fn creature_type_name(&self, _id: u32) -> Option<String> {
        None
    }
    /// The PLAYER's **buffed** Shield skill (id 48) and whether it is Specialized
    /// -- the two inputs §3.13.2's `Effective Shield Level` line needs. That line is
    /// UNCONDITIONAL (A·R80: there is no "has the skill" test), so `(0, false)` is a
    /// real answer and not an absence: an untrained player sees the line.
    fn shield_skill(&self) -> (i32, bool) {
        (0, false)
    }
    /// §3.13's "valid locations" mask, picked by `SetAppraiseInfo` before the
    /// builders run: the hooked item's when the profile carries a hook profile,
    /// else the weenie's own (`types/enums.md` §5.2 `INVENTORY_LOC`).
    fn valid_locations(&self) -> u32 {
        0
    }
    /// `PublicWeenieDesc::_priority` — the coverage mask `types/enums.md` §5.3
    /// turns into the `Covers …` line.
    fn clothing_priority(&self) -> u32 {
        0
    }
    /// The weenie's own `(items, containers)` capacities (§3.13.1 row 20).
    fn capacities(&self) -> (Option<i32>, Option<i32>) {
        (None, None)
    }
    /// Is the appraised item the player's own? `ShowCraftsman` prints only when
    /// it is **not**.
    fn is_own_item(&self) -> bool {
        false
    }
    /// The item's own `AMMO_TYPE` (`PublicWeenieDesc::_ammoType`) — the other
    /// half of §3.13.1 row 6's ammunition lines, for an item that is not on a
    /// housing hook.
    fn ammo_type(&self) -> Option<u32> {
        None
    }
    /// Seconds still to run on the item's cooldown: the player's
    /// `OnCooldown(cooldown_id + 0x8000)` answer (§3.15.11's cooldown pair item 2),
    /// `None` when not on cooldown.
    fn cooldown_remaining(&self, _cooldown_id: i32) -> Option<f64> {
        None
    }
    /// §3.14.2's ONE string-table line: `ID_Examine_Item_AugmentationCost` from
    /// `STRING_TABLE 0x23000001` with `value` as its single variable.
    fn augmentation_cost_line(&self, _value: i64) -> Option<String> {
        None
    }
    /// A gender display name — `AppraisalSystem::InqGenderDisplayName`
    /// (§3.15.10): `EnumMapper 0x2200000A`, no fix-ups. §3.16.5 line 1's first
    /// word.
    fn gender_name(&self, _id: u32) -> Option<String> {
        None
    }
    /// `CharacterTitleTable::GetCharacterTitleFromID` — §3.16.5 line 2's FIRST
    /// rung: `EnumMapper 0x10000006` maps the id to a symbolic key, whose hash
    /// is the row in string table `0x2300000E`. `None` is a real answer here
    /// and not a shrug: it is what makes `String 5` a fallback.
    fn character_title(&self, _id: u32) -> Option<String> {
        None
    }
    /// The **examined** object's `PublicWeenieDesc._bitfield` — §3.16.5 line 3's
    /// only source, and the one thing in this trait that must not be the local
    /// player's. `None` models retail's null `cur_weenobj`, where the line is
    /// not written at all.
    fn examined_bitfield(&self) -> Option<u32> {
        None
    }
}

/// An env that knows nothing — every builder that needs a lookup skips its line.
pub struct NoEnv;
impl Env for NoEnv {}

// ------------------------------------------------------------- readers -----

fn int(p: &PropertyStore, id: u32) -> Option<i32> {
    p.ints.get(&id).copied()
}
fn int64(p: &PropertyStore, id: u32) -> Option<i64> {
    p.int64s.get(&id).copied()
}
fn boolean(p: &PropertyStore, id: u32) -> Option<bool> {
    p.bools.get(&id).map(|v| *v != 0)
}
fn float(p: &PropertyStore, id: u32) -> Option<f64> {
    p.floats.get(&id).copied()
}
fn string(p: &PropertyStore, id: u32) -> Option<String> {
    p.strings
        .get(&id)
        .map(|s| crate::panels::examine::cp1252(&s.0))
}
fn data_id(p: &PropertyStore, id: u32) -> Option<u32> {
    p.data_ids.get(&id).copied()
}

// -------------------------------------------------------------- §3.16.5 ----

/// The property ids §3.16.5's three lines read. Named here because the section
/// is emphatic that **which** of `Int 188` and `Int 2` is read is load-bearing,
/// and a bare `2` at a call site cannot say so.
pub mod identity {
    /// `PropertyInt 113` **Gender** — always read.
    pub const GENDER: u32 = 113;
    /// `PropertyInt 188` **HeritageGroup** — always read.
    pub const HERITAGE_GROUP: u32 = 188;
    /// `PropertyInt 2` **CreatureType** — read **only when the heritage came
    /// back 0**. The corpus carries it in all 623,928 character-panel responses,
    /// including the 605,968 that also carry a heritage, so the gate is not
    /// defensive: a client that reads whichever it finds prints `Human` on every
    /// player.
    pub const CREATURE_TYPE: u32 = 2;
    /// `PropertyInt 261` **CharacterTitleId** — line 2's first rung.
    pub const CHARACTER_TITLE: u32 = 261;
    /// `PropertyString 5` — ACE's `Template`, retail's profession noun. Line 2's
    /// second rung, read **only when the first did not write**.
    pub const PROFESSION: u32 = 5;
}

/// §3.16.5's three phrases, as the examine panel's own compiled wide literals.
///
/// The character sheet says the same three words and **does not share these**:
/// it hashes `ID_StatManagement_Header_PKStatus_*` into `STRING_TABLE
/// 0x23000001` at runtime, where the panel pushes literals. Two vocabularies,
/// one English rendering — so a client that binds one string table to both is
/// wrong about localization while looking right on screen.
pub const PK: &str = "Player Killer";
pub const PK_LITE: &str = "Player Killer Lite";
pub const NON_PK: &str = "Non-Player Killer";

/// The character header's three lines (`types/appraisal.md` §3.16.5).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct IdentityLines {
    /// `0x10000150` — heritage / sex. **Always written**, empty included: the
    /// helper's return value is discarded and `SetText` runs unconditionally, so
    /// this line goes blank rather than stale.
    pub heritage: String,
    /// `0x10000151` — title, else profession. `None` when NEITHER rung wrote,
    /// which is the one line that keeps the previous examination's text.
    pub title: Option<String>,
    /// `0x10000152` — PK status. `None` only when there is no weenie for the
    /// examined object, which §3.11's dispatcher makes unreachable on the normal
    /// path.
    pub pk: Option<&'static str>,
}

/// `CharExamineUI::SetAppraiseInfo`'s first ~700 bytes: the three identity
/// Texts (`types/appraisal.md` §3.16.5).
pub fn identity_lines(p: &AppraisalProfile, env: &dyn Env) -> IdentityLines {
    IdentityLines {
        heritage: gender_heritage_display(p, env),
        title: identity_title(p, env),
        pk: pk_line(env),
    }
}

/// `AppraisalSystem::InqGenderHeritageDisplay(gender, heritage, creature, &out)`
/// — line 1's three-argument composition.
///
/// Three things a client gets wrong by reading it as "join what you have":
/// the `" "` is appended **only when the gender word was written**, so a
/// genderless profile yields the bare noun and never a leading space; a noun
/// that fails to resolve returns early with whatever the gender left in `out`,
/// rather than falling through to the other arm; and `Int 2` is read **only**
/// when `Int 188` came back 0.
fn gender_heritage_display(p: &AppraisalProfile, env: &dyn Env) -> String {
    let gender = int(&p.props, identity::GENDER).unwrap_or(0);
    let heritage = int(&p.props, identity::HERITAGE_GROUP).unwrap_or(0);
    // The one read that is CONDITIONAL — behind a `CMP`/`JNZ` in both images.
    let creature = match heritage {
        0 => int(&p.props, identity::CREATURE_TYPE).unwrap_or(0),
        _ => 0,
    };
    // `out` is emptied unconditionally first; the gender word SETS it rather
    // than appending, because it is always the first word.
    let mut out = String::new();
    let mut gendered = false;
    if gender != 0 {
        if let Some(w) = env.gender_name(gender as u32) {
            out = w;
            gendered = true;
        }
    }
    let noun = if heritage != 0 {
        env.heritage_name(heritage as u32)
    } else if creature != 0 {
        env.creature_type_name(creature as u32)
    } else {
        // Neither arm is entered at all — the line is the gender word alone.
        return out;
    };
    match noun {
        // The early return: `out` keeps the gender word and nothing is appended.
        None => out,
        Some(w) => {
            if gendered {
                out.push(' ');
            }
            out.push_str(&w);
            out
        }
    }
}

/// Line 2's **fallback ladder into one Text** — not two alternatives chosen by
/// content. `Int 261` through the title table first; `String 5` only when that
/// was absent *or* its two-hop lookup failed, which in retail is a flag byte the
/// title branch sets. `None` when neither wrote, and then retail touches the
/// Text at all — see [`IdentityLines::title`].
///
/// The order is proven in the code and **unwitnessed on the wire**: the two
/// properties never co-occur in 623,928 corpus responses, so a client that
/// reversed the ladder would pass every capture comparison and still be wrong.
fn identity_title(p: &AppraisalProfile, env: &dyn Env) -> Option<String> {
    if let Some(id) = int(&p.props, identity::CHARACTER_TITLE) {
        if let Some(t) = env.character_title(id as u32) {
            return Some(t);
        }
    }
    string(&p.props, identity::PROFESSION)
}

/// Line 3 — **not a profile field at all**. It asks the EXAMINED object's own
/// weenie: `IsPK` (`BF_PLAYER_KILLER`), else `IsPKLite`
/// (`BF_PKLITE_PKSTATUS`), else the third phrase.
///
/// This corrects `ui/panels.md` §6.2.1, which had it reading off an appraisal
/// profile. It also cannot share the character sheet's implementation, which
/// resolves the **local player** through `SmartBox` and would answer the
/// viewer's own PK status for every stranger they examine.
fn pk_line(env: &dyn Env) -> Option<&'static str> {
    let bits = env.examined_bitfield()?;
    Some(if bits & ac_inventory::place::bf::PLAYER_KILLER != 0 {
        PK
    } else if bits & ac_inventory::place::bf::PKLITE_PKSTATUS != 0 {
        PK_LITE
    } else {
        NON_PK
    })
}

// ---------------------------------------------------------------- §3.15 ----

/// §3.15.1: render the integer and insert thousands separators.
pub fn with_separators(n: i64) -> String {
    let neg = n < 0;
    let digits = n.unsigned_abs().to_string();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    if neg {
        format!("-{out}")
    } else {
        out
    }
}

/// C's `%.<sig>g` — §3.15 is explicit that these formats go through the MSVC
/// CRT, and `%g` is significant DIGITS with the trailing zeros and any trailing
/// point removed, not Rust's `{:.n}` decimal places. Row 6's damage line is
/// `%.3g`, so a 14.4 minimum prints `14.4` and not `14.400`.
pub fn fmt_g(v: f64, sig: usize) -> String {
    let sig = sig.max(1);
    if v == 0.0 {
        return "0".into();
    }
    let exp = v.abs().log10().floor() as i32;
    let mut out = if exp < -4 || exp >= sig as i32 {
        format!("{:.*e}", sig - 1, v)
    } else {
        format!("{:.*}", (sig as i32 - 1 - exp).max(0) as usize, v)
    };
    if out.contains('.') && !out.contains('e') {
        while out.ends_with('0') {
            out.pop();
        }
        if out.ends_with('.') {
            out.pop();
        }
    }
    out
}

/// §3.15 item 10 `CombatSystem::GetElementalModPKModifier(v)` = `(v − 1)·k + 1`
/// — it re-scales a multiplier's distance from 1 by a constant. **`k` is the
/// one number in §3.15 that differs between builds: 0.25 in 11.4186 and 0.50 in
/// 11.6096** (§4.22), and this client targets 11.6096.
pub const ELEMENTAL_MOD_PK: f64 = 0.50;

/// The ` vs. Players: %s.` half of §3.13.1 row 17's caster block: the
/// ` vs. Monsters:` multiplier damped by [`ELEMENTAL_MOD_PK`].
pub fn elemental_mod_pk(v: f64) -> f64 {
    (v - 1.0) * ELEMENTAL_MOD_PK + 1.0
}

/// §3.15 item 6 `LockpickSuccessPercentToString`: nine bands over a signed
/// percentage. A **negative** percent writes nothing at all — which is why
/// retail's "can't tell" line is the MISSING-resistance line and not the
/// unbandable-percent one (§3.13.1 row 21).
pub fn lockpick_adjective(percent: i32) -> Option<&'static str> {
    Some(match percent {
        p if p < 0 => return None,
        0 => "impossible",
        1..=4 => "ridiculously difficult",
        5..=14 => "extremely difficult",
        15..=34 => "quite difficult",
        35..=49 => "difficult",
        50..=69 => "challenging",
        70..=84 => "mildly challenging",
        85..=94 => "easy",
        _ => "trivial",
    })
}

/// `AppraisalSystem::InqAttributeName` — §3.15.10's compiled six-arm switch.
/// Anything else returns false, and the noun stays empty.
pub fn attribute_name(id: i32) -> Option<&'static str> {
    Some(match id {
        1 => "Strength",
        2 => "Endurance",
        3 => "Quickness",
        4 => "Coordination",
        5 => "Focus",
        6 => "Self",
        _ => return None,
    })
}

/// `AppraisalSystem::InqAttribute2ndName` — §3.15.10's other six-arm switch.
/// Note the interleaving: the odd ids are the MAXIMA.
pub fn secondary_attribute_name(id: i32) -> Option<&'static str> {
    Some(match id {
        1 => "Maximum Health",
        2 => "Health",
        3 => "Maximum Stamina",
        4 => "Stamina",
        5 => "Maximum Mana",
        6 => "Mana",
        _ => return None,
    })
}

/// §3.15.10's three in-code heritage overrides, applied **before** the mapper is
/// ever opened: 2 → `Gharu'ndim` (the DAT says `Gharundim`), 5 → `Umbraen` (the
/// DAT says `Shadowbound`), 13 → `Olthoi` (the DAT says `OlthoiAcid`). Nothing
/// else is overridden — 12 keeps the DAT's own `Olthoi`, so **12 and 13 both
/// display as `Olthoi`**.
pub fn heritage_override(id: u32) -> Option<&'static str> {
    Some(match id {
        2 => "Gharu'ndim",
        5 => "Umbraen",
        13 => "Olthoi",
        _ => return None,
    })
}

/// §3.15.9's kind ids — the PDB enum `WieldRequirement`, thirteen members,
/// `Invalid` plus twelve live values. Kept as constants rather than an enum
/// because **law 5** is that everything outside 1…12 renders nothing, and an
/// `enum` would invite a catch-all arm that prints a placeholder instead.
pub mod wield_requirement {
    pub const INVALID: i32 = 0;
    pub const SKILL: i32 = 1;
    pub const RAW_SKILL: i32 = 2;
    pub const ATTRIB: i32 = 3;
    pub const RAW_ATTRIB: i32 = 4;
    pub const SECONDARY_ATTRIB: i32 = 5;
    pub const RAW_SECONDARY_ATTRIB: i32 = 6;
    pub const LEVEL: i32 = 7;
    pub const TRAINING: i32 = 8;
    pub const INTSTAT: i32 = 9;
    pub const BOOLSTAT: i32 = 10;
    pub const CREATURE_TYPE: i32 = 11;
    pub const HERITAGE_TYPE: i32 = 12;
}

/// The four sentence shapes §3.15.9's 12-entry byte index table
/// `[0,0,0,0,0,0,0,1,0,0,2,3]` picks between (indexed by `kind - 1`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RequirementSentence {
    /// `Wield requires %s %d` — the noun then the triple's `value`.
    NounValue,
    /// `Wield requires %s %s` — the **training word first**, the noun second.
    /// Law 6: `value == 3` gives `specialized`, everything else `trained`;
    /// law 7: the FOURTH triple capitalises the word.
    TrainingNoun,
    /// `Wield requires %s type`.
    NounType,
    /// `Wield requires %s race`.
    NounRace,
}

/// §3.15.9's sentence table. `None` is law 5 — kind 0, and anything above 12,
/// skips the `AddItemInfo` entirely rather than printing a placeholder.
pub fn requirement_sentence(kind: i32) -> Option<RequirementSentence> {
    use wield_requirement as k;
    use RequirementSentence::*;
    Some(match kind {
        k::SKILL
        | k::RAW_SKILL
        | k::ATTRIB
        | k::RAW_ATTRIB
        | k::SECONDARY_ATTRIB
        | k::RAW_SECONDARY_ATTRIB
        | k::LEVEL
        | k::INTSTAT
        | k::BOOLSTAT => NounValue,
        k::TRAINING => TrainingNoun,
        k::CREATURE_TYPE => NounType,
        k::HERITAGE_TYPE => NounRace,
        _ => return None,
    })
}

/// `GetAppraisalStringFromRequirements(kind, prop, value, out)` — §3.15.9's
/// noun half, with §3.15.10's four sources behind it.
///
/// Four of the seven laws live here and each is a way to get the panel wrong:
///
/// - **law 1** — the `base ` prefix is seeded *before* the dispatch, by three
///   explicit comparisons against 2, 4 and 6, and the arm then appends its
///   noun. It is not a range test and it reaches no other kind;
/// - **law 2** — kind 8 (TRAINING) shares kind 1's arm: it resolves a *skill*
///   name, never a training-state name. The training word is the caller's;
/// - **law 3** — kinds 11 and 12 read the triple's **THIRD** int (`value`);
///   every other live kind reads its second (`prop`);
/// - **law 4** — kinds 9/10 are not a generic property lookup. The arm seeds
///   `unknown quality` and substitutes only for ids **287 / 288 / 289**.
///
/// `None` is "the noun could not be resolved" — an empty noun, which §3.15.10
/// says a missed lookup leaves behind. The wield path does **not** substitute
/// `Unknown Skill` (that is §3.13.1 row 14's usage-limit line, not this one).
pub fn requirement_noun(kind: i32, prop: i32, value: i32, env: &dyn Env) -> Option<String> {
    use wield_requirement as k;
    // Law 1: the prefix, seeded before the dispatch.
    let prefix = if kind == k::RAW_SKILL || kind == k::RAW_ATTRIB || kind == k::RAW_SECONDARY_ATTRIB
    {
        "base "
    } else {
        ""
    };
    let noun: String = match kind {
        // Law 2: 8 shares 1's arm.
        k::SKILL | k::RAW_SKILL | k::TRAINING => env.skill_name(prop as u32)?,
        k::ATTRIB | k::RAW_ATTRIB => attribute_name(prop)?.to_string(),
        k::SECONDARY_ATTRIB | k::RAW_SECONDARY_ATTRIB => {
            secondary_attribute_name(prop)?.to_string()
        }
        k::LEVEL => "level".to_string(),
        // Law 4: a three-id society test, not a property lookup.
        k::INTSTAT | k::BOOLSTAT => match prop {
            287 => "Standing with the Celestial Hand".to_string(),
            288 => "Standing with the Eldrytch Web".to_string(),
            289 => "Standing with the Radiant Blood".to_string(),
            _ => "unknown quality".to_string(),
        },
        // Law 3: these two read the THIRD int.
        k::CREATURE_TYPE => env.creature_type_name(value as u32)?,
        k::HERITAGE_TYPE => env.heritage_name(value as u32)?,
        _ => return None,
    };
    Some(format!("{prefix}{noun}"))
}

/// §3.15.2 `ModifierToString`: `%c%d%%` over `|1.0 − v| × 100`, the sign `+`
/// when `v >= 1.0` and `-` below.
///
/// **It ROUNDS.** §3.15.2's table gives the magnitude as
/// `(int)(|1.0 − v| × 100 + 0.5)` — an `fadd` of `0.5` before `_ftol2`, and the
/// *only* arithmetic difference between this body and
/// [`small_modifier_to_string`]'s. A17 read the truncation without the addend
/// and pinned `1.15 → +14%` in a test; retail prints `+15%`, because 14.999…
/// + 0.5 truncates to 15. [CONFIRMED — §3.15.2, both images, §6.7 `[M1]`.]
pub fn modifier_to_string(v: f64) -> String {
    let sign = if v >= 1.0 { '+' } else { '-' };
    format!("{sign}{}%", ((1.0 - v).abs() * 100.0 + 0.5) as i64)
}

/// §3.15.2 `SmallModifierToString`: `%c%.1lf%%` over the same quantity.
pub fn small_modifier_to_string(v: f64) -> String {
    let sign = if v >= 1.0 { '+' } else { '-' };
    format!("{sign}{:.1}%", (1.0 - v).abs() * 100.0)
}

/// The eight armour resistances in §4.15's **DISPLAY** order — which is neither
/// the `ArmorProfile` wire order (§3.5) nor the struct order. Each row is
/// `(prefix, the warning a NEGATIVE multiplier prints instead of a band)`, and
/// the third column is the `PropertyFloat` whose enchantment bitfield colours
/// the line (§3.9's `ArmorEnchantment_BFIndex`).
pub const RESISTANCES: [(&str, &str, u32); 8] = [
    (
        "Slashing: ",
        "Your armor will rend and slash you if hit.",
        13,
    ),
    (
        "Piercing: ",
        "Your armor will cave in and pierce you if hit.",
        14,
    ),
    (
        "Bludgeoning: ",
        "Your armor will shatter and bruise you if hit.",
        15,
    ),
    ("Fire: ", "Your armor is flammable.", 17),
    ("Cold: ", "Your armor is unnaturally cold.", 16),
    ("Acid: ", "Your armor itches and burns your skin.", 18),
    ("Electric: ", "Your armor is extremely conductive.", 19),
    ("Nether: ", "Your armor is infused with shadow.", 165),
];

/// §3.15.3's seven bands, with cut points at 0.0, 0.4, 0.8, 1.2, 1.6 and 2.0.
/// `No` is the ≈ 0 case; 1.0 — an unmodified resistance — lands in `Average`,
/// which is what fixes the banding against the cut points.
pub fn resistance_band(m: f64) -> &'static str {
    match m {
        v if v <= 0.0 => "No",
        v if v < 0.4 => "Poor",
        v if v < 0.8 => "Below Average",
        v if v < 1.2 => "Average",
        v if v < 1.6 => "Above Average",
        v if v < 2.0 => "Excellent",
        _ => "Unparalleled",
    }
}

/// §3.15.3 `DamageResistanceToString(type, armour_level, mod, out)` — one
/// armour line. A negative multiplier replaces the band with that type's
/// warning sentence.
///
/// **`armour_level` reaches the output (A·R80).** After the band — or after the
/// warning — the function appends `sprintf("  (%.0f)", armour_level × mod)`, with
/// **two leading spaces**, the product formed as a float and printed as a rounded
/// integer. So a row reads `Slashing: Above Average  (150)`, and the warning arm and
/// the `No` arm carry the number too. (This ignored `armour_level` entirely until
/// A·R80 read the body: every armour row in the examine window was missing its
/// number.)
pub fn damage_resistance_to_string(index: usize, armour_level: i32, m: f64) -> String {
    let (prefix, warning, _) = RESISTANCES[index];
    let body = if m < 0.0 { warning } else { resistance_band(m) };
    // `%.0f`, which is round-half-to-even in the CRT and in Rust alike — not
    // `f64::round`'s half-away-from-zero.
    format!("{prefix}{body}  ({:.0})", f64::from(armour_level) * m)
}

/// §3.15.7 `WeaponTimeToString`.
pub fn weapon_time_to_string(t: i32) -> &'static str {
    match t {
        t if t < 11 => "Very Fast",
        t if t < 31 => "Fast",
        t if t <= 49 => "Average",
        t if t < 80 => "Slow",
        _ => "Very Slow",
    }
}

/// §3.15.8 `InqWorkmanshipAdjective`'s eleven entries, index 0 first.
pub const WORKMANSHIP: [&str; 11] = [
    "",
    "Poorly ",
    "Well-",
    "Finely ",
    "Exquisitely ",
    "Magnificent",
    "Nearly flawless",
    "Flawless",
    "Utterly flawless",
    "Incomparable",
    "Priceless",
];

/// `InqWorkmanshipAdjective(index, out, cut)` (§3.15.8) — the clamped table entry
/// **plus the suffix the function appends itself**.
///
/// For indices **0–4** it appends `crafted` when its third argument is 0 and `cut`
/// otherwise, and **every caller in the image passes 0** (both `ShowTinkeringInfo`
/// calls and `ShowDescription`) — so `cut` has no live caller and is not modelled.
/// From 5 up the table entry stands alone. That is what makes the line read
/// `Well-crafted (2)`, `Poorly crafted (1)`, `crafted (0)` at index 0, and
/// `Flawless (7)` from 5 up.
///
/// (This took the adjective "as the table spells it" until A·R80, which dropped
/// `crafted` off the low five and printed a bare `Well-` — the suffix is the
/// function's, not the caller's.)
pub fn workmanship_adjective(n: i32) -> String {
    let i = n.clamp(0, 10) as usize;
    let adj = WORKMANSHIP.get(i).copied().unwrap_or("");
    if i <= 4 {
        format!("{adj}crafted")
    } else {
        adj.to_string()
    }
}

/// §3.15.6 `LockpickSuccessPercentToString`'s nine adjectives, easiest last.
pub const LOCKPICK_ADJECTIVES: [&str; 9] = [
    "impossible",
    "ridiculously difficult",
    "extremely difficult",
    "quite difficult",
    "difficult",
    "challenging",
    "mildly challenging",
    "easy",
    "trivial",
];

/// §3.13.1 row 6's weapon-class suffixes, `PropertyInt 353` = 1 … 10 in the
/// order §3.13.1 lists them.
pub const WEAPON_CLASS: [&str; 10] = [
    " (Unarmed Weapon)",
    " (Sword)",
    " (Axe)",
    " (Mace)",
    " (Spear)",
    " (Dagger)",
    " (Staff)",
    " (Bow)",
    " (Crossbow)",
    " (Thrown)",
];

/// `types/enums.md` §5.3: the nine coverage labels, in the order the client
/// tests them, each over the underwear|outerwear pair of the same body part.
pub const COVERAGE: [(&str, u32); 9] = [
    ("Head", 0x0000_4000),
    ("Chest", 0x0000_0008 | 0x0000_0400),
    ("Abdomen", 0x0000_0010 | 0x0000_0800),
    ("Upper Arms", 0x0000_0020 | 0x0000_1000),
    ("Lower Arms", 0x0000_0040 | 0x0000_2000),
    ("Hands", 0x0000_8000),
    ("Upper Legs", 0x0000_0002 | 0x0000_0100),
    ("Lower Legs", 0x0000_0004 | 0x0000_0200),
    ("Feet", 0x0001_0000),
];

/// `types/enums.md` §5.5: the equipment-set id space, ids 4 … 130. The eight
/// ids inside the range that reach no literal (34, 42–48) are simply absent,
/// which is exactly how retail behaves — they share the out-of-range target.
pub const SETS: &[(i32, &str)] = &[
    (4, "Carraida's Benediction"),
    (5, "Noble Relic"),
    (6, "Ancient Relic"),
    (7, "Alduressa Relic"),
    (8, "Shou-jen"),
    (9, "Empyrean Rings"),
    (10, "Arm, Mind, Heart"),
    (11, "Coat of Perfect Light"),
    (12, "Leggings of Perfect Light"),
    (13, "Soldier's"),
    (14, "Adept's"),
    (15, "Archer's"),
    (16, "Defender's"),
    (17, "Tinker's"),
    (18, "Crafter's"),
    (19, "Hearty"),
    (20, "Dexterous"),
    (21, "Wise"),
    (22, "Swift"),
    (23, "Hardened"),
    (24, "Reinforced"),
    (25, "Interlocking"),
    (26, "Flame Proof"),
    (27, "Acid Proof"),
    (28, "Cold Proof"),
    (29, "Lightning Proof"),
    (30, "Dedication"),
    (31, "Gladiatorial Clothing"),
    (32, "Ceremonial Clothing"),
    (33, "Protective Clothing"),
    (35, "Sigil of Defense"),
    (36, "Sigil of Destruction"),
    (37, "Sigil of Fury"),
    (38, "Sigil of Growth"),
    (39, "Sigil of Vigor"),
    (40, "Heroic Protector"),
    (41, "Heroic Destroyer"),
    (49, "Weave of Alchemy"),
    (50, "Weave of Arcane Lore"),
    (51, "Weave of Armor Tinkering"),
    (52, "Weave of Assess Person"),
    (53, "Weave of Light Weapons"),
    (54, "Weave of Missile Weapons"),
    (55, "Weave of Cooking"),
    (56, "Weave of Creature Enchantment"),
    (57, "Weave of Missile Weapons"),
    (58, "Weave of Finesse Weapons"),
    (59, "Weave of Deception"),
    (60, "Weave of Fletching"),
    (61, "Weave of Healing"),
    (62, "Weave of Item Enchantment"),
    (63, "Weave of Item Tinkering"),
    (64, "Weave of Leadership"),
    (65, "Weave of Life Magic"),
    (66, "Weave of Loyalty"),
    (67, "Weave of Light Weapons"),
    (68, "Weave of Magic Defense"),
    (69, "Weave of Magic Item Tinkering"),
    (70, "Weave of Mana Conversion"),
    (71, "Weave of Melee Defense"),
    (72, "Weave of Missile Defense"),
    (73, "Weave of Salvaging"),
    (74, "Weave of Light Weapons"),
    (75, "Weave of Light Weapons"),
    (76, "Weave of Heavy Weapons"),
    (77, "Weave of Missile Weapons"),
    (78, "Weave of Two Handed Combat"),
    (79, "Weave of Light Weapons"),
    (80, "Weave of Void Magic"),
    (81, "Weave of War Magic"),
    (82, "Weave of Weapon Tinkering"),
    (83, "Weave of Assess Creature"),
    (84, "Weave of Dirty Fighting"),
    (85, "Weave of Dual Wield"),
    (86, "Weave of Recklessness"),
    (87, "Weave of Shield"),
    (88, "Weave of Sneak Attack"),
    (89, "Shou-jen Shozoku"),
    (90, "Weave of Summoning"),
    (91, "Shrouded Soul"),
    (92, "Darkened Mind"),
    (93, "Clouded Spirit"),
    (94, "Minor Stinging Shrouded Soul"),
    (95, "Minor Sparking Shrouded Soul"),
    (96, "Minor Smoldering Shrouded Soul"),
    (97, "Minor Shivering Shrouded Soul"),
    (98, "Minor Stinging Darkened Mind"),
    (99, "Minor Sparking Darkened Mind"),
    (100, "Minor Smoldering Darkened Mind"),
    (101, "Minor Shivering Darkened Mind"),
    (102, "Minor Stinging Clouded Spirit"),
    (103, "Minor Sparking Clouded Spirit"),
    (104, "Minor Smoldering Clouded Spirit"),
    (105, "Minor Shivering Clouded Spirit"),
    (106, "Major Stinging Shrouded Soul"),
    (107, "Major Sparking Shrouded Soul"),
    (108, "Major Smoldering Shrouded Soul"),
    (109, "Major Shivering Shrouded Soul"),
    (110, "Major Stinging Darkened Mind"),
    (111, "Major Sparking Darkened Mind"),
    (112, "Major Smoldering Darkened Mind"),
    (113, "Major Shivering Darkened Mind"),
    (114, "Major Stinging Clouded Spirit"),
    (115, "Major Sparking Clouded Spirit"),
    (116, "Major Smoldering Clouded Spirit"),
    (117, "Major Shivering Clouded Spirit"),
    (118, "Blackfire Stinging Shrouded Soul"),
    (119, "Blackfire Sparking Shrouded Soul"),
    (120, "Blackfire Smoldering Shrouded Soul"),
    (121, "Blackfire Shivering Shrouded Soul"),
    (122, "Blackfire Stinging Darkened Mind"),
    (123, "Blackfire Sparking Darkened Mind"),
    (124, "Blackfire Smoldering Darkened Mind"),
    (125, "Blackfire Shivering Darkened Mind"),
    (126, "Blackfire Stinging Clouded Spirit"),
    (127, "Blackfire Sparking Clouded Spirit"),
    (128, "Blackfire Smoldering Clouded Spirit"),
    (129, "Blackfire Shivering Clouded Spirit"),
    (130, "Shimmering Shadows"),
];

pub fn set_name(id: i32) -> Option<&'static str> {
    SETS.iter().find(|(k, _)| *k == id).map(|(_, n)| *n)
}

// ---------------------------------------------------- INVENTORY_LOC bits ---

/// `types/enums.md` §5.2 — re-exported from the crate that owns the bitmask
/// (`ac_inventory::enums::inventory_loc`), never restated here.
pub use ac_inventory::enums::inventory_loc::{
    ARMOR_LOC, CLOTHING_LOC, MELEE_WEAPON_LOC, MISSILE_AMMO_LOC, MISSILE_WEAPON_LOC, SHIELD_LOC,
};

/// `WEAPON_LOC` (`types/enums.md` 5.2) - melee | missile | two-handed, the band
/// 3.13.2 gates Speed and Range on. `HELD_LOC` is deliberately NOT in it: a caster
/// gets no speed line.
pub const WEAPON_LOC: u32 = 0x0250_0000;

/// `F_EPSILON` - the client's own float slop, the operand of 3.13.2's range test.
/// The range form of the damage line is taken only when `weapon_damage - min`
/// exceeds it, so a nonzero variance on zero damage still prints the scalar form.
pub const F_EPSILON: f64 = 0.0002f32 as f64;

/// `MISSILE_RANGE_CAP` — §3.13.2's ceiling on the missile range estimate, in yards.
pub const MISSILE_RANGE_CAP: f64 = 85.0;

/// §3.13.2's missile range estimate, exactly (A·R376): `pow(v, 2.0) × (1/9.8) × 1.094`
/// in doubles — flat-ground `v²/g` metres in yards — capped at 85.0; at or above 10 the
/// shown number is `trunc(yards)` less `trunc(yards) mod 5` (84.9 → 80, 85.0 → 85), below
/// 10 it is `ceil(yards)` (3.2 → 4).
pub fn missile_range_yards(max_velocity: f64) -> i32 {
    let yards = (max_velocity.powf(2.0) * 0.102_040_816_326_53 * 1.094).min(MISSILE_RANGE_CAP);
    if yards >= 10.0 {
        let t = yards.trunc() as i32;
        t - t % 5
    } else {
        yards.ceil() as i32
    }
}

// -------------------------------------------------------------- §3.13 ------

/// The 27 builders of §3.13, in the running order §6.4 `[A2]` reads out of the
/// dispatcher's own call sequence, plus the two lines the dispatcher emits
/// itself (§4.19).
///
/// `has_value_text` / `has_burden_text` are §3.13's two predicates: the value
/// and burden builders run **iff the layout gave the panel no dedicated Text**
/// for them. Only the docked `0x2100001C` authors them (§3.13.3, A·R461); in the
/// floaty window a parity client draws, these two run and open the body.
pub fn item_body(
    p: &AppraisalProfile,
    env: &dyn Env,
    has_value_text: bool,
    has_burden_text: bool,
) -> Body {
    let mut b = Body::new();
    if !has_value_text {
        show_value_info(&mut b, p);
    }
    if !has_burden_text {
        show_burden_info(&mut b, p);
    }
    show_tinkering_info(&mut b, p);
    let wrote_set = show_set(&mut b, p);
    let wrote_ratings = show_ratings(&mut b, p);
    // §4.19: the dispatcher's own blank line, when either of the two builders
    // that RETURN a value said it wrote something.
    if wrote_set || wrote_ratings {
        b.add("", colour::NONE, LINE);
    }
    show_weapon_and_armor_data(&mut b, p, env);
    show_defense_mod_data(&mut b, p);
    show_armor_mods(&mut b, p);
    show_short_magic_info(&mut b, p, env);
    show_special_properties(&mut b, p, env);
    show_usage(&mut b, p);
    show_level_limit_info(&mut b, p);
    show_wield_requirements(&mut b, p, env);
    show_usage_limit_info(&mut b, p, env);
    show_item_level_info(&mut b, p);
    show_activation_requirements(&mut b, p, env);
    show_caster_data(&mut b, p);
    show_boost_value(&mut b, p);
    show_heal_kit_values(&mut b, p);
    show_capacity(&mut b, p, env);
    show_lock_appraise_info(&mut b, p);
    show_mana_stone_info(&mut b, p);
    show_remaining_uses(&mut b, p);
    show_craftsman(&mut b, p, env);
    // §4.19: the dispatcher's second line — `PropertyBool 69` present AND false.
    if boolean(&p.props, 69) == Some(false) {
        b.add("This item cannot be sold.", colour::NONE, LINE);
    }
    show_rare_info(&mut b, p);
    show_magic_info(&mut b, p, env);
    show_description(&mut b, p, env);
    b
}

/// 1 — `Appraisal_ShowValueInfo`. `Int 19`.
pub fn show_value_info(b: &mut Body, p: &AppraisalProfile) {
    match int(&p.props, 19) {
        Some(v) => b.line(&format!("Value: {}", with_separators(v.into()))),
        None => b.line("Value: ???"),
    }
}

/// 2 — `Appraisal_ShowBurdenInfo`. `Int 5`.
pub fn show_burden_info(b: &mut Body, p: &AppraisalProfile) {
    match int(&p.props, 5) {
        Some(v) => b.line(&format!("Burden: {}", with_separators(v.into()))),
        None => b.line("Burden: Unknown"),
    }
}

/// 3 — `Appraisal_ShowTinkeringInfo`. `Int 171`, `String 39`, `String 40`,
/// `Int 105`, `Int 170`.
pub fn show_tinkering_info(b: &mut Body, p: &AppraisalProfile) {
    let mut wrote = false;
    if let Some(n) = int(&p.props, 171) {
        let s = if n == 1 { "" } else { "s" };
        b.line(&format!("This item has been tinkered {n} time{s}."));
        wrote = true;
    }
    if let Some(who) = string(&p.props, 39) {
        b.line(&format!("Last tinkered by {who}."));
        wrote = true;
    }
    if let Some(who) = string(&p.props, 40) {
        b.line(&format!("Imbued by {who}."));
        wrote = true;
    }
    if let Some(w) = int(&p.props, 105) {
        match int(&p.props, 170) {
            // **The salvage form DIVIDES (§3.15.8, A·R80).** `Int 105` on a salvage
            // bag is a workmanship *sum*, not a workmanship: the line divides it by
            // `Int 170` — the count of items salvaged — as floats, prints the
            // quotient as the `%0.2f`, and uses that quotient **rounded half-up**
            // (`+0.5`, `_ftol2` — an `FADD` the decompiler drops) as the adjective
            // index. Printing the raw `Int 105` here read a sum as a grade.
            Some(salvaged) => {
                let ratio = f64::from(w) / f64::from(salvaged);
                let adj = workmanship_adjective((ratio + 0.5) as i32);
                b.line(&format!(
                    "Workmanship: {adj} ({ratio:0.2})\n\nSalvaged from {salvaged} items."
                ));
            }
            None => b.line(&format!("Workmanship: {} ({w})", workmanship_adjective(w))),
        }
        wrote = true;
    }
    if wrote {
        b.add("", colour::NONE, LINE);
    }
}

/// 4 — `Appraisal_ShowSet`. `Int 265`, through §3.15.5's literal table.
/// Returns whether it wrote, which is half of §4.19's blank line.
pub fn show_set(b: &mut Body, p: &AppraisalProfile) -> bool {
    let Some(name) = int(&p.props, 265).and_then(set_name) else {
        return false;
    };
    b.line(&format!("Set: {name}"));
    true
}

/// The ratings of §3.13.1 row 5, in the order that row lists them. The four
/// 2015 additions are inserted where §4.21 says the rework put them — before
/// `Heal Boost`.
const RATINGS: [(u32, &str); 13] = [
    (370, "Dam"),
    (371, "Dam Resist"),
    (372, "Crit"),
    (374, "Crit Dam"),
    (373, "Crit Resist"),
    (375, "Crit Dam Resist"),
    (383, "Overpower%"),
    (384, "Overpower Reduction%"),
    (388, "PK Dam"),
    (389, "PK Dam Resist"),
    (376, "Heal Boost"),
    (378, "Nether Resist"),
    (377, "Life Resist"),
];

/// 5 — `Appraisal_ShowRatings`. Returns whether it wrote (§4.19).
pub fn show_ratings(b: &mut Body, p: &AppraisalProfile) -> bool {
    let parts: Vec<String> = RATINGS
        .iter()
        .filter_map(|(id, label)| match int(&p.props, *id) {
            Some(v) if v > 0 => Some(format!("{label} {v}")),
            _ => None,
        })
        .collect();
    let vitality = int(&p.props, 379).filter(|v| *v > 0);
    if parts.is_empty() && vitality.is_none() {
        return false;
    }
    if !parts.is_empty() {
        b.line(&format!("Ratings: {}.", parts.join(", ")));
    }
    if let Some(v) = vitality {
        b.line(&format!("This item adds {v} Vitality."));
    }
    b.add("", colour::NONE, LINE);
    true
}

/// 6 — `Appraisal_ShowWeaponAndArmorData`: the shield block, the weapon block,
/// the ammunition lines and the clothing-priority line.
pub fn show_weapon_and_armor_data(b: &mut Body, p: &AppraisalProfile, env: &dyn Env) {
    let loc = env.valid_locations();
    let armor_colour = colour_of(p.int_enchantment_mod(28));

    // **Nothing in any ready slot (§3.13.2):** `valid_locations & 0x3F00000 == 0`
    // (`READY_SLOT_LOC`) → ONLY the clothing-priority line, and only when the word
    // touches the wear band `0x8007FFF` (`CLOTHING_LOC | ARMOR_LOC`). The shield,
    // weapon and ammunition blocks below are the ready-slot arm's, and that arm
    // writes no clothing line.
    if loc & ac_inventory::enums::READY_SLOT_LOC == 0 {
        if loc & (CLOTHING_LOC | ARMOR_LOC) != 0 {
            clothing_priority_line(b, env);
        }
        return;
    }

    // The shield block runs iff the item's own `valid_locations` carries
    // `SHIELD_LOC`, which `SetAppraiseInfo` resolves for the builders (the hooked
    // item's word when the object is a hook) before running them. **Was a client reading;
    // §3.13.2 CONFIRMS it** — of the four readings A·R80 checked in this builder it
    // is the one that was already right.
    if loc & SHIELD_LOC != 0 {
        match int(&p.props, 28) {
            Some(al) => {
                b.add(&format!("Base Shield Level: {al}"), armor_colour, LINE);
                // **`Effective Shield Level` is UNCONDITIONAL (§3.13.2, A·R80).**
                // There is no "has the skill" test in the body at all: an untrained
                // player sees the line with a halved untrained value. The number is
                // `min(Int 28, skill)`, where `skill` is the player's **buffed**
                // Shield skill **halved unless it is Specialized** (`sac < 3` — the
                // `SAR 1` is on everything below Specialized, untrained included).
                // Colour 0, not the armour colour: only the base line is coloured.
                let (skill, specialised) = env.shield_skill();
                let effective = if specialised { skill } else { skill / 2 };
                b.add(
                    &format!(
                        "Effective Shield Level : {} (with Shield skill)",
                        al.min(effective)
                    ),
                    colour::NONE,
                    LINE,
                );
            }
            None => b.line("Shield Level: Unknown"),
        }
    }

    // §3.13.2's own definition, and the whole block below turns on it:
    // **"launcher" means `valid_locations & MISSILE_WEAPON_LOC` AND an ammo type
    // other than `AMMO_NONE`.** A bow with no ammo type is not one; neither is the
    // arrow, which carries `MISSILE_AMMO_LOC` instead.
    let ammo_type = p
        .hook
        .map(|h| h.ammo_type)
        .filter(|a| *a != 0)
        .or_else(|| env.ammo_type().filter(|a| *a != 0));
    let launcher = loc & MISSILE_WEAPON_LOC != 0 && ammo_type.is_some();

    if let Some(w) = &p.weapon {
        // `Skill: <name>` + the weapon-class suffix from `Int 353`.
        if let Some(name) = env.skill_name(w.weapon_skill) {
            let suffix = int(&p.props, 353)
                .and_then(|c| WEAPON_CLASS.get((c - 1).clamp(0, 9) as usize).copied())
                .filter(|_| int(&p.props, 353).is_some_and(|c| (1..=10).contains(&c)))
                .unwrap_or("");
            b.line(&format!("Skill: {name}{suffix}"));
        }

        // **The damage line, field by field (§3.13.2, A·R80).** Four of this
        // block's rules were wrong before it: the `%.4g` threshold, the launcher's
        // prefix and empty type clause, the epsilon test, and `Damage Modifier` on
        // every weapon rather than only a launcher.
        //
        // The colour is `IntEnchantmentMod 44` and, when THAT is absent,
        // `FloatEnchantmentMod 22` — a fallback, not an alternative.
        let damage_colour = colour_of(p.int_enchantment_mod(44).or(p.float_enchantment_mod(22)));
        // The prefix, and the type clause the launcher drops entirely.
        let prefix = if launcher {
            "Damage Bonus: "
        } else {
            "Damage: "
        };
        let ty = if launcher {
            String::new()
        } else {
            let name = ac_combat::DamageType(w.damage_type).appraisal_name();
            if name.is_empty() {
                ", unknown type".to_string()
            } else {
                format!(", {name}")
            }
        };
        if w.weapon_damage < 0 {
            // `%s%s` with `Unknown` — no type clause, whichever prefix is in play.
            b.add(&format!("{prefix}Unknown"), damage_colour, LINE);
        } else {
            // `min` is the variance applied to the maximum, as a double. The RANGE
            // form is taken only when the two ends actually differ by more than
            // `F_EPSILON`, so a weapon with a nonzero variance and zero damage
            // prints the scalar form — which `damage_variance > 0.0` did not.
            let min = (1.0 - w.damage_variance) * f64::from(w.weapon_damage);
            if f64::from(w.weapon_damage) - min > F_EPSILON {
                // `%.4g` at or above 10.0, `%.3g` below — so `123.4 - 200` keeps its
                // four significant figures instead of collapsing to `123`.
                let sig = if min >= 10.0 { 4 } else { 3 };
                b.add(
                    &format!("{prefix}{} - {}{ty}", fmt_g(min, sig), w.weapon_damage),
                    damage_colour,
                    LINE,
                );
            } else {
                b.add(
                    &format!("{prefix}{}{ty}", w.weapon_damage),
                    damage_colour,
                    LINE,
                );
            }
        }

        if let Some(bonus) = int(&p.props, 204).filter(|v| *v > 0) {
            let ety = ac_combat::DamageType(w.damage_type).appraisal_name();
            b.line(&format!("Elemental Damage Bonus: {bonus}, {ety}."));
        }

        // **`Damage Modifier` is a LAUNCHER line only**, and its number is the
        // profile's own `damage_mod` — not `PropertyFloat 63`, which is only what
        // colours it.
        if launcher {
            let mod_colour = colour_of(p.float_enchantment_mod(63));
            if p.success == 0 {
                b.line("Damage Modifier: Unknown");
            } else {
                b.add(
                    &format!("Damage Modifier: {}.", modifier_to_string(w.damage_mod)),
                    mod_colour,
                    LINE,
                );
            }
        }

        // **Speed and Range run only for something held in a weapon hand** —
        // `valid_locations & WEAPON_LOC 0x2500000`. Off a launcher's ammunition,
        // which carries neither bit, retail prints no speed at all.
        if loc & WEAPON_LOC != 0 {
            let time_colour = colour_of(p.int_enchantment_mod(49));
            let missile = loc & MISSILE_WEAPON_LOC != 0;
            // The `Unknown` arm is `weapon_time < 0`, not `== 0`: a genuinely
            // instant weapon has a speed and a band (`Very Fast`).
            if w.weapon_time < 0 {
                b.line("Speed:  Unknown");
                if missile {
                    b.line("Range:  Unknown");
                }
            } else {
                b.add(
                    &format!(
                        "Speed: {} ({})",
                        weapon_time_to_string(w.weapon_time),
                        w.weapon_time
                    ),
                    time_colour,
                    LINE,
                );
                // …and for a missile weapon, `Range: %d yds.%s` off `max_velocity`
                // (§3.13.2, A·R376), with ` (based on STRENGTH 100)` when
                // `max_velocity_estimated`. The § names no colour source for this
                // line (row 6's reads carry none), so it takes colour 0.
                if missile {
                    let suffix = if w.max_velocity_estimated != 0 {
                        " (based on STRENGTH 100)"
                    } else {
                        ""
                    };
                    b.line(&format!(
                        "Range: {} yds.{suffix}",
                        missile_range_yards(w.max_velocity)
                    ));
                }
            }
        }

        // `Bonus to Attack Skill: %s%d%%.` — **only when `weapon_offense != 1.0`
        // and not a launcher**. A neutral multiplier prints nothing at all, which
        // is most weapons; this printed `+0%` on every one of them.
        #[allow(clippy::float_cmp)] // §3.13.2's gate is an exact `!= 1.0`, not a
        // tolerance: the field is a wire double and 1.0 is its neutral value, so a
        // slop window here would silently swallow a real +0% the server sent.
        let bonus_to_attack = w.weapon_offense != 1.0 && !launcher;
        if bonus_to_attack {
            let off_colour = colour_of(p.float_enchantment_mod(62));
            b.add(
                &format!(
                    "Bonus to Attack Skill: {}.",
                    modifier_to_string(w.weapon_offense)
                ),
                off_colour,
                LINE,
            );
        }
    }

    // The ammunition lines, both directions, off the hook profile's AMMO_TYPE
    // when the item is on a hook and the item's own otherwise (resolved above).
    // §3.13.1 row 6 names "the hooked item's ammo type"; for an item that is
    // NOT on a hook the same lines read the weenie's own `_ammoType`, which is
    // the only place that word lives (`ac_proto::PublicWeenieDesc`).
    if let Some(ammo) = ammo_type {
        let launcher = loc & MISSILE_WEAPON_LOC != 0;
        let line = match (ammo, launcher) {
            (0x1, true) => Some("Uses arrows as ammunition."),
            (0x2, true) => Some("Uses quarrels as ammunition."),
            (0x4, true) => Some("Uses atlatl darts as ammunition."),
            (0x1, false) => Some("Used as ammunition by bows."),
            (0x2, false) => Some("Used as ammunition by crossbows."),
            (0x4, false) => Some("Used as ammunition by atlatls."),
            _ => None,
        };
        if let Some(l) = line.filter(|_| loc & (MISSILE_WEAPON_LOC | MISSILE_AMMO_LOC) != 0) {
            b.line(l);
        }
    }
}

/// Row 6's clothing-priority line (`types/enums.md` §5.3) — written only by
/// §3.13.2's nothing-in-any-ready-slot arm.
fn clothing_priority_line(b: &mut Body, env: &dyn Env) {
    let priority = env.clothing_priority();
    if priority != 0 {
        let parts: Vec<&str> = COVERAGE
            .iter()
            .filter(|(_, bits)| priority & bits != 0)
            .map(|(label, _)| *label)
            .collect();
        if !parts.is_empty() {
            b.line(&format!("Covers {}", parts.join(", ")));
        }
    }
}

/// 7 — `Appraisal_ShowDefenseModData`. Each line only when the float is present
/// AND not exactly 1.0.
pub fn show_defense_mod_data(b: &mut Body, p: &AppraisalProfile) {
    for (id, label) in [(29u32, "Melee"), (149, "Missile"), (150, "Magic")] {
        let Some(v) = float(&p.props, id) else {
            continue;
        };
        if v == 1.0 {
            continue;
        }
        b.add(
            &format!("Bonus to {label} Defense: {}.", small_modifier_to_string(v)),
            colour_of(p.float_enchantment_mod(id)),
            LINE,
        );
    }
}

/// 8 — `Appraisal_ShowArmorMods`. Runs only with an `ArmorProfile` AND
/// `Int 28 > 0`; the eight resistances take §4.15's DISPLAY order.
pub fn show_armor_mods(b: &mut Body, p: &AppraisalProfile) {
    let Some(a) = &p.armor else { return };
    let Some(level) = int(&p.props, 28).filter(|l| *l > 0) else {
        return;
    };
    b.add(
        &format!("\nArmor Level: {level}"),
        colour_of(p.int_enchantment_mod(28)),
        LINE,
    );
    // The display order, against the profile's own fields.
    let m = [
        a.mod_vs_slash,
        a.mod_vs_pierce,
        a.mod_vs_bludgeon,
        a.mod_vs_fire,
        a.mod_vs_cold,
        a.mod_vs_acid,
        a.mod_vs_electric,
        a.mod_vs_nether,
    ];
    for (i, v) in m.iter().enumerate() {
        b.add(
            &damage_resistance_to_string(i, level, f64::from(*v)),
            colour_of(p.float_enchantment_mod(RESISTANCES[i].2)),
            LINE,
        );
    }
}

/// 9 — `Appraisal_ShowShortMagicInfo`. sep=para.
pub fn show_short_magic_info(b: &mut Body, p: &AppraisalProfile, env: &dyn Env) {
    let Some(spells) = &p.spells else { return };
    if p.success == 0 {
        b.para("Spells: unknown.");
        return;
    }
    let names: Vec<String> = spells.iter().filter_map(|s| env.spell_name(*s)).collect();
    if names.is_empty() {
        return;
    }
    b.para(&format!("Spells: {}", names.join(", ")));
}

/// §3.15.11: the five int properties row 10 ORs into one 32-bit word, read in
/// this order. A property that is absent contributes nothing, and a word of
/// zero skips all fifteen names below AND the `cannot be further imbued` line.
pub const IMBUE_SOURCES: [u32; 5] = [179, 303, 304, 305, 306];

/// §3.15.11's fifteen bits, in **EMISSION** order — which is not bit order:
/// `Nether Rending` (bit 14) is emitted between `Acid Rending` (bit 6) and
/// `Cold Rending` (bit 7). Bit 13 and bits 15–30 are unused. The last two are
/// compiled as sign tests rather than masks, which is why they are bit 7 and
/// bit 31. **None of these fifteen names has a property id of its own** — that
/// is the whole of why the old row's 29 names could not pair with its 24 ids.
pub const IMBUE_NAMES: [(u32, &str); 15] = [
    (0x0000_0001, "Critical Strike"),
    (0x0000_0002, "Crippling Blow"),
    (0x0000_0004, "Armor Rending"),
    (0x0000_0008, "Slash Rending"),
    (0x0000_0010, "Pierce Rending"),
    (0x0000_0020, "Bludgeon Rending"),
    (0x0000_0040, "Acid Rending"),
    (0x0000_4000, "Nether Rending"),
    (0x0000_0080, "Cold Rending"),
    (0x0000_0100, "Lightning Rending"),
    (0x0000_0200, "Fire Rending"),
    (0x0000_0400, "+1 Melee Defense"),
    (0x0000_0800, "+1 Missile Defense"),
    (0x0000_1000, "+1 Magic Defense"),
    (0x8000_0000, "Phantasmal"),
];

/// 10 — `Appraisal_ShowSpecialProperties`: the carry limit, the cooldown, the
/// cleave line, the comma-joined `Properties:` line and the two sentences that
/// follow it.
///
/// **Defect 25(b), closed against §3.15.11 — and the finding is that there is
/// NO id↔name pairing to give.** §3.13.1 row 10 lists 24 ids and 29 names;
/// A13 paired them positionally, A17 measured live that four of those pairings
/// were wrong and suppressed the four — which traded a wrong entry for a
/// missing one and was itself still the defect, because all three of its
/// counter-examples do print something in retail. The counts never could line
/// up, because the line is **three mechanisms stacked in one builder**:
///
/// 1. a **bitfield of 15 names** OR'd out of *five* int properties
///    (`Int 179, 303, 304, 305, 306`) — none of the fifteen has an id of its
///    own, and the whole block is skipped when the word is zero;
/// 2. **two enum lookups** (`Int 114` → `AttunedStatusToString`, `Int 33` →
///    `BondedStatusToString`) — precisely the two names the old row carried
///    with no id beside them;
/// 3. **thirteen independent arms**, one property each.
///
/// Everything is appended through retail's `AppendHelper`, which prepends
/// `", "` when the accumulator is non-empty, so the line is a comma join in
/// emission order and an arm that does not fire contributes nothing — not an
/// empty slot. `Multi-Strike` is emitted **before** the bitfield; every other
/// arm after it. The three live counter-examples now answer:
/// a trophy Hairpin (`Int 114 = 1`, `Int 33 = 1`) is `Attuned, Bonded`,
/// a Cloak (`Int 36 = 9999`) is `Unenchantable`, a girth (`Bool 100 = 1`) is
/// `Dyeable`.
///
/// Four corrections ride with it: the line has **no trailing period** (the old
/// row's ` .` was never in the binary); `This item cannot be further imbued.`
/// is gated on **the OR'd word**, not on any property of its own;
/// `This item is tethered to the left side.` is `Bool 130` (which A13 had as
/// *Biting Strike*); and the trailing blank line is emitted only when at least
/// one of those three lines was written.
///
/// `Int 166` is the slayer clause (A·R376), the line's first entry — not the
/// `Armor Rending` A13 hung on it, which is bit 2 of the bitfield; `Int 179` is a
/// bitfield source, not the slayer. The cooldown pair is `Cooldown When Used:` /
/// `Cooldown Remaining:` through `DeltaTimeToString` (APTXT1).
///
/// The **unenchantable sentinel**, and it is one value read from two ends.
/// `types/appraisal.md` §3.15.11 tests `Int 36 >= 9999` (signed) to append the
/// word `Unenchantable` to the item panel's `Properties:` line and never reads
/// the number; §3.16.4 carries the same 9999 as a **bias added to an armour
/// level**, so a `10110` on the wire is an unenchantable 111 and must print
/// `*111`. Two mechanisms, one constant — named once so a future edit to
/// either cannot silently move only one of them.
pub const UNENCHANTABLE: i32 = 9999;

/// [CONFIRMED — §3.15.11, both images, §6.8 `[I1]`–`[I5]`.]
pub fn show_special_properties(b: &mut Body, p: &AppraisalProfile, env: &dyn Env) {
    let props = &p.props;
    // The leading blank line — **unconditional** (§3.13.1's row-10 paragraph, A·R480, item
    // UIRES1): `AddItemInfo("", 0, 1)` is the builder's first call, with no branch before
    // it; §3.14 makes it a `"\n"` whenever the Text already holds more than one glyph.
    b.add("", colour::NONE, LINE);

    if let Some(n) = int(props, 279) {
        // The carry line is preceded by a SECOND `AddItemInfo("", 0, 1)` of its own.
        b.add("", colour::NONE, LINE);
        b.line(&format!("You can only carry {n} of these items."));
    }
    // **The cooldown pair (§3.15.11, A·R376).** (1) `Float 167` present →
    // `Cooldown When Used: ` + `DeltaTimeToString(trunc(Float 167))`, appended
    // straight to the Text (not `AddItemInfo`, but the same `"\n"`-when-more-than-
    // one-glyph rule, default font and colour — which is what `line` writes).
    // (2) Still inside (1): `Int 280` present → the player's `OnCooldown(Int 280 +
    // 0x8000)`, asked by the caller before the env was built (the walk removes an
    // expired entry); time left → `Cooldown Remaining: ` + `DeltaTimeToString(
    // trunc(remaining))`, colour 0, sep line; then, whenever `Int 280` was present,
    // one blank line.
    if let Some(full) = float(props, 167) {
        b.line(&format!(
            "Cooldown When Used: {}",
            crate::journal::delta_time_to_string(full.trunc() as i64)
        ));
        if let Some(id) = int(props, 280) {
            if let Some(left) = env.cooldown_remaining(id) {
                b.add(
                    &format!(
                        "Cooldown Remaining: {}",
                        crate::journal::delta_time_to_string(left.trunc() as i64)
                    ),
                    colour::NONE,
                    LINE,
                );
            }
            b.add("", colour::NONE, LINE);
        }
    }
    // (3) `Int 292 > 1` → the cleave line **and a blank line** — gated on `> 1`,
    // not on presence.
    if let Some(n) = int(props, 292).filter(|n| *n > 1) {
        b.line(&format!("Cleave: {n} enemies in front arc."));
        b.add("", colour::NONE, LINE);
    }

    let mut parts: Vec<String> = Vec::new();

    // **The slayer clause (§3.15.11, A·R376)** — the one arm BEFORE `Multi-Strike`,
    // so the line's first entry when it fires: `Int 166` resolved through
    // `InqCreatureDisplayName` → `<creature name> slayer`, except creature type 31,
    // which appends the bare literal `Bael'Zharon's Hate`. Unresolvable → nothing.
    if let Some(t) = int(props, 166) {
        if let Some(name) = env.creature_type_name(t as u32) {
            parts.push(if t == 31 {
                "Bael'Zharon's Hate".into()
            } else {
                format!("{name} slayer")
            });
        }
    }

    // Arm 1, and the only one emitted BEFORE the bitfield. The guard is
    // `enums.md` §6.5's `MultiStrike_AttackType` composite, exactly.
    if int(props, 47).is_some_and(|v| v as u32 & ac_combat::AttackType::MULTI_STRIKE.0 != 0) {
        parts.push("Multi-Strike".into());
    }

    // The bitfield. Five ints OR'd into one word; absent contributes nothing;
    // a zero word skips all fifteen. The EMISSION order is not the bit order —
    // `Nether Rending` (bit 14) sits between `Acid Rending` and `Cold Rending`.
    let imbued = IMBUE_SOURCES
        .iter()
        .filter_map(|id| int(props, *id))
        .fold(0u32, |w, v| w | v as u32);
    if imbued != 0 {
        for (mask, name) in IMBUE_NAMES {
            if imbued & mask != 0 {
                parts.push(name.into());
            }
        }
    }

    // The thirteen independent arms, in emission order. Five of them
    // (`Float 136/147/155/157/159`) test PRESENCE and discard the number.
    if float(props, 159).is_some() {
        parts.push("Magic Absorbing".into());
    }
    // Signed `cmp value, 0x270F` / `jl` — so `>= 9999`, and this is what the
    // Cloak's 9,999 actually says. The SAME sentinel names the same thing in
    // the character panel's armour rows, where it rides as a +9999 BIAS on a
    // number that is then printed (`types/appraisal.md` §3.16.4) — one
    // constant so the two readings cannot drift apart.
    if int(props, 36).is_some_and(|v| v >= UNENCHANTABLE) {
        parts.push("Unenchantable".into());
    }
    // `AttunedStatusToString` writes `Attuned` iff `0 < value < 3`; anything
    // else returns false and NOTHING is appended.
    if int(props, 114).is_some_and(|v| v > 0 && v < 3) {
        parts.push("Attuned".into());
    }
    // `BondedStatusToString` — a three-arm chain; everything else returns false.
    if let Some(name) = int(props, 33).and_then(|v| match v {
        -2 => Some("Destroyed on Death"),
        -1 => Some("Dropped on Death"),
        1 => Some("Bonded"),
        _ => None,
    }) {
        parts.push(name.into());
    }
    if boolean(props, 91) == Some(true) {
        parts.push("Retained".into());
    }
    for (id, name) in [
        (136u32, "Crushing Blow"),
        (147, "Biting Strike"),
        (155, "Armor Cleaving"),
    ] {
        if float(props, id).is_some() {
            parts.push(name.into());
        }
    }
    // The one entry that is not a literal: BOTH must be present, and the `%s`
    // is `DamageTypeToString(Int 263)` — `Float 157`'s value is discarded.
    if let (Some(_), Some(t)) = (float(props, 157), int(props, 263)) {
        parts.push(format!(
            "Resistance Cleaving: {}",
            ac_combat::DamageType(t as u32).appraisal_name()
        ));
    }
    if data_id(props, 55).is_some() {
        parts.push("Cast on Strike".into());
    }
    if boolean(props, 99) == Some(true) {
        parts.push("Ivoryable".into());
    }
    if boolean(props, 100) == Some(true) {
        parts.push("Dyeable".into());
    }

    // The test is on the ACCUMULATED STRING, not on any property: an empty
    // accumulator emits no line at all. And there is no trailing period.
    let mut wrote_tail = false;
    if !parts.is_empty() {
        b.line(&format!("Properties: {}", parts.join(", ")));
        wrote_tail = true;
    }
    // Gated on the OR'd word — the same word the fifteen names come from.
    if imbued != 0 {
        b.line("This item cannot be further imbued.");
        wrote_tail = true;
    }
    if boolean(props, 130) == Some(true) {
        b.line("This item is tethered to the left side.");
        wrote_tail = true;
    }
    // The trailing blank belongs to those three lines only.
    if wrote_tail {
        b.add("", colour::NONE, LINE);
    }
}

/// 11 — `Appraisal_ShowUsage`. `String 14`, verbatim. sep=para.
pub fn show_usage(b: &mut Body, p: &AppraisalProfile) {
    if let Some(s) = string(&p.props, 14) {
        b.para(&s);
    }
}

/// 12 — `Appraisal_ShowLevelLimitInfo`. `Int 86` / `Int 87` / `String 38`.
pub fn show_level_limit_info(b: &mut Body, p: &AppraisalProfile) {
    match (int(&p.props, 86), int(&p.props, 87)) {
        (Some(lo), Some(hi)) if lo == hi => {
            b.para(&format!("Restricted to characters of Level {lo}."))
        }
        (Some(lo), Some(hi)) => {
            b.para(&format!("Restricted to characters of Levels {lo} to {hi}."))
        }
        (Some(lo), None) => b.para(&format!(
            "Restricted to characters of Level {lo} or greater."
        )),
        (None, Some(hi)) => b.para(&format!("Restricted to characters of Level {hi} or below.")),
        (None, None) => {}
    }
    if let Some(d) = string(&p.props, 38) {
        b.para(&format!("Destination: {d}"));
    }
}

/// The four wield-requirement TRIPLES, in the order §3.13.1 row 13 lists
/// them: `(kind, prop, value)` PropertyInt ids. The fourth is the one law 7
/// singles out — it capitalises the training word where the first three do not.
pub const WIELD_TRIPLES: [(u32, u32, u32); 4] = [
    (158, 159, 160),
    (270, 271, 272),
    (273, 274, 275),
    (276, 277, 278),
];

/// 13 — `Appraisal_ShowWieldRequirements`.
///
/// The four `(Int 158/159/160)`-shaped triples are §3.15.9's, consumed whole by
/// A·R24: [`requirement_sentence`] picks the shape, [`requirement_noun`] the
/// noun. Three things a reader gets wrong by default and this does not — kinds
/// 11/12 read the triple's THIRD int, kinds 9/10 are a three-id society test,
/// and **kind 0 prints nothing** (retail sends it 1,004 times in the corpus, so
/// it is a live path; a placeholder would be *less* faithful than silence).
///
/// **A triple is all-or-nothing**: all three PropertyInts must be present or the
/// clause is skipped outright (§4 note 23).
///
/// **The heritage line reads `Int 324`, not `Int 26`.** A·R24's rewrite of row
/// 13 says so in as many words — *"`Wield requires <heritage>` from `Int 324`"*
/// — which leaves `Int 26`, the row's other named input, as the Throne of
/// Destiny flag. The A13 client had the two the other way round, from the
/// A·R22 version of the row that named both inputs and neither source.
/// [DERIVED — `Int 26`'s role is by elimination from row 13's input list; the
/// row states only where the heritage comes from. **Untestable live**: across
/// the two reference characters' 36 and 77 pack items, not one carries either
/// int, so nothing on the wire can contradict or confirm the swap.]
pub fn show_wield_requirements(b: &mut Body, p: &AppraisalProfile, env: &dyn Env) {
    if boolean(&p.props, 85) == Some(true) {
        let who = string(&p.props, 25).unwrap_or_else(|| "the original owner".into());
        b.line(&format!("Wield requires {who}"));
    }
    if int(&p.props, 26).is_some_and(|v| v != 0) {
        b.line("Use requires Throne of Destiny.");
    }
    if let Some(h) = int(&p.props, 324).and_then(|id| env.heritage_name(id as u32)) {
        b.line(&format!("Wield requires {h}"));
    }
    for (i, (kind_id, prop_id, value_id)) in WIELD_TRIPLES.into_iter().enumerate() {
        let (Some(kind), Some(prop), Some(value)) = (
            int(&p.props, kind_id),
            int(&p.props, prop_id),
            int(&p.props, value_id),
        ) else {
            continue;
        };
        // Law 5 first: an unknown kind never reaches the noun.
        let Some(shape) = requirement_sentence(kind) else {
            continue;
        };
        let Some(noun) = requirement_noun(kind, prop, value, env) else {
            continue;
        };
        let line = match shape {
            RequirementSentence::NounValue => format!("Wield requires {noun} {value}"),
            RequirementSentence::TrainingNoun => {
                // Law 6: the word comes from `value`, not from a name table —
                // SKILL_ADVANCEMENT_CLASS 3 is Specialized. Law 7: the FOURTH
                // triple capitalises it, and both builds do, so it is retail
                // behaviour rather than a typo to normalise away.
                let word = match (value == 3, i == 3) {
                    (true, false) => "specialized",
                    (true, true) => "Specialized",
                    (false, false) => "trained",
                    (false, true) => "Trained",
                };
                format!("Wield requires {word} {noun}")
            }
            RequirementSentence::NounType => format!("Wield requires {noun} type"),
            RequirementSentence::NounRace => format!("Wield requires {noun} race"),
        };
        b.line(&line);
    }
}

/// 14 — `Appraisal_ShowUsageLimitInfo`. Each line preceded by its own blank.
pub fn show_usage_limit_info(b: &mut Body, p: &AppraisalProfile, env: &dyn Env) {
    let skill = |id: i32| {
        env.skill_name(id as u32)
            .unwrap_or_else(|| "Unknown Skill".into())
    };
    if let Some(l) = int(&p.props, 369) {
        b.add("", colour::NONE, LINE);
        b.line(&format!("Use requires level {l}."));
    }
    if let (Some(s), Some(n)) = (int(&p.props, 366), int(&p.props, 367)) {
        b.add("", colour::NONE, LINE);
        b.line(&format!("Use requires {} of at least {n}.", skill(s)));
    }
    if let Some(s) = int(&p.props, 368) {
        b.add("", colour::NONE, LINE);
        b.line(&format!("Use requires specialized {}.", skill(s)));
    }
}

/// 15 — `Appraisal_ShowItemLevelInfo`. `Int64 5`, `Int 319`, `Int 320`,
/// `Int64 4`, `Int 352`.
pub fn show_item_level_info(b: &mut Body, p: &AppraisalProfile) {
    if let (Some(l), Some(max)) = (int(&p.props, 319), int(&p.props, 320)) {
        b.line(&format!("Item Level: {l} / {max}"));
        if let (Some(xp), Some(total)) = (int64(&p.props, 5), int64(&p.props, 4)) {
            // §3.15 item 9 `ExperienceSystem::XPToString`: `%I64d` through
            // `GetNumberFormatA` with `NumDigits = 0`, `Grouping = 3` and `,`
            // as the thousands separator — the grouped integer with no
            // decimals, which is exactly [`with_separators`]. A·R24 turned this
            // from [DERIVED] into the specified rendering; the one thing it
            // adds is that the separators are the SYSTEM's, and this client
            // fixes them at retail's `,`/`.` rather than reading the locale.
            b.line(&format!(
                "Item XP: {} / {}",
                with_separators(xp),
                with_separators(total)
            ));
        }
        b.add("", colour::NONE, LINE);
    }
    if int(&p.props, 352) == Some(2) {
        if let Some(d) = int(&p.props, 176) {
            b.line(&format!(
                "This cloak has a chance to reduce an incoming attack by {d} damage."
            ));
            b.add("", colour::NONE, LINE);
        }
    }
}

/// 16 — `Appraisal_ShowActivationRequirements`. sep=para.
///
/// `types/appraisal.md` §3.13.1 row 16 (CONFIRMED, §6.5 `[A7]`): no kind field — six
/// fixed sources joined with `, `: `Arcane Lore: %d` (`Int 109`), `Allegiance Rank: %d`
/// (`Int 110`), the heritage name (`Int 188`), then up to three `%s: %d` clauses — skill
/// (`Int 115` value, `Int 176` id), attribute (`Int 258` value, `Int 257` id), secondary
/// attribute (`Int 260` value, `Int 259` id) — each requiring BOTH ints, a strictly
/// positive value, and a name lookup that succeeds (EXA1, 2026-12-05: the skill clause —
/// "Missile Defense: 273" — was missing).
pub fn show_activation_requirements(b: &mut Body, p: &AppraisalProfile, env: &dyn Env) {
    // A·R540: nothing at all when the appraisal failed.
    if p.success == 0 {
        return;
    }
    let mut parts: Vec<String> = Vec::new();
    if let Some(v) = int(&p.props, 109).filter(|v| *v > 0) {
        parts.push(format!("Arcane Lore: {v}"));
    }
    if let Some(v) = int(&p.props, 110).filter(|v| *v > 0) {
        parts.push(format!("Allegiance Rank: {v}"));
    }
    if let Some(h) = int(&p.props, 188)
        .filter(|id| *id != 0)
        .and_then(|id| env.heritage_name(id as u32))
    {
        parts.push(h);
    }
    // The three `%s: %d` clauses, each only with both of its ints, a positive value and a
    // name that resolves.
    if let (Some(v), Some(id)) = (int(&p.props, 115), int(&p.props, 176)) {
        if v > 0 {
            if let Some(name) = env.skill_name(id as u32) {
                parts.push(format!("{name}: {v}"));
            }
        }
    }
    if let (Some(v), Some(id)) = (int(&p.props, 258), int(&p.props, 257)) {
        if v > 0 {
            if let Some(name) = attribute_name(id) {
                parts.push(format!("{name}: {v}"));
            }
        }
    }
    if let (Some(v), Some(id)) = (int(&p.props, 260), int(&p.props, 259)) {
        if v > 0 {
            if let Some(name) = secondary_attribute_name(id) {
                parts.push(format!("{name}: {v}"));
            }
        }
    }
    // A·R540: the literal and the `, ` join and NOTHING after the last clause (no
    // period), sep LINE — directly under the wield line.
    if !parts.is_empty() {
        b.line(&format!("Activation requires {}", parts.join(", ")));
    }
    if boolean(&p.props, 94) == Some(true) {
        let who = string(&p.props, 25).unwrap_or_else(|| "the original owner".into());
        b.line(&format!("This item can only be activated by {who}."));
    }
}

/// 17 — `Appraisal_ShowCasterData`.
///
/// **Defect 25(a), closed against §3.15.2.1 — and the conversion is in THIS
/// CALLER, not in a formatter.** A17's measurement was right and its diagnosis
/// was not: `Float 29` (row 7) and `Float 144` (row 17) really are in different
/// value spaces, but the answer is not "§3.15's other formatter". There is no
/// third formatter and no `reduction` wording — both bodies compute the same
/// `|1.0 − v| × 100`. §3.15.2.1 names the two spaces instead:
///
/// | space | neutral | example | reaches the formatter as |
/// |---|---|---|---|
/// | multiplier | `1.0` | `Float 29`, `Float 152` | itself |
/// | bonus | `0.0` | `Float 144` | `v + 1.0`, applied here |
///
/// So this builder lifts `Float 144` out of bonus space and hands it to the
/// **integer** [`modifier_to_string`]: `0.09` → `1.09` → `+9%`. The `-91.0%`
/// A17 saw is exactly what reading a bonus in multiplier space through the
/// decimal formatter produces.
///
/// Two more things §3.13.1 row 17 now carries that the old row did not:
/// the formatter **rounds** (see [`modifier_to_string`]), and this line has
/// **no `!= 1.0` guard** — unlike row 7, presence alone prints, so a
/// present-and-zero `Float 144` prints `+0%` rather than nothing. That is
/// reproduced deliberately, not suppressed as noise.
/// [CONFIRMED — §3.15.2.1 + §3.13.1 row 17, both images, §6.7.]
pub fn show_caster_data(b: &mut Body, p: &AppraisalProfile) {
    if let Some(v) = float(&p.props, 144) {
        // §3.15.2.1: bonus space in, multiplier space out. No `!= 1.0` guard.
        b.add(
            &format!("Bonus to Mana Conversion: {}.", modifier_to_string(v + 1.0)),
            colour_of(p.float_enchantment_mod(144)),
            PARA,
        );
    }
    // The elemental-caster block. §3.15 item 10 gives the modifier A·R24
    // recovered: ` vs. Players:` is ` vs. Monsters:` re-scaled by
    // `(v − 1)·k + 1` with k = 0.50 in 11.6096 — see [`ELEMENTAL_MOD_PK`], and
    // §4.22 for why a client that hard-codes 0.25 is wrong by a factor of two
    // on the deviation.
    if let (Some(v), Some(t)) = (float(&p.props, 152), int(&p.props, 45)) {
        let ty = ac_combat::DamageType(t as u32).appraisal_name();
        let ty = if ty.is_empty() { "unknown".into() } else { ty };
        b.add(
            &format!("Damage bonus for {ty} spells:"),
            colour_of(p.float_enchantment_mod(152)),
            PARA,
        );
        // §4 note 17: the two formatters share one static buffer, so retail
        // consumes each before formatting the next. Formatting into owned
        // Strings makes that unrepresentable rather than merely observed.
        b.line(&format!(" vs. Monsters: {}.", small_modifier_to_string(v)));
        b.line(&format!(
            " vs. Players: {}.",
            small_modifier_to_string(elemental_mod_pk(v))
        ));
    }
}

/// 18 — `Appraisal_ShowBoostValue`. `Int 90` boost, `Int 89` vital id.
/// Suppressed for a healing kit (which `Float 100` marks).
pub fn show_boost_value(b: &mut Body, p: &AppraisalProfile) {
    if float(&p.props, 100).is_some() {
        return;
    }
    let (Some(boost), Some(vital)) = (int(&p.props, 90), int(&p.props, 89)) else {
        return;
    };
    let what = match vital {
        2 => "Health",
        4 => "Stamina",
        6 => "Mana",
        _ => return,
    };
    let verb = if boost < 0 { "Depletes" } else { "Restores" };
    let n = boost.abs();
    let how = if vital == 4 { "consumed" } else { "used" };
    b.para(&format!("{verb} {n} {what} when {how}."));
}

/// 19 — `Appraisal_ShowHealKitValues`. `Int 90`, `Float 100`.
pub fn show_heal_kit_values(b: &mut Body, p: &AppraisalProfile) {
    let Some(bonus) = float(&p.props, 100) else {
        return;
    };
    if let Some(v) = int(&p.props, 90) {
        b.para(&format!("Bonus to Healing Skill: {v}"));
    }
    b.line(&format!("Restoration Bonus: {}%", (bonus * 100.0) as i64));
}

/// 20 — `Appraisal_ShowCapacity`. Suppressed for a hooked item.
pub fn show_capacity(b: &mut Body, p: &AppraisalProfile, env: &dyn Env) {
    if p.hook.is_some() {
        return;
    }
    match env.capacities() {
        (Some(i), Some(c)) => b.para(&format!("Can hold up to {i} items and {c} containers.")),
        (Some(i), None) => b.para(&format!("Can hold up to {i} items.")),
        (None, Some(c)) => b.para(&format!("Can hold up to {c} containers.")),
        (None, None) => {}
    }
    if let (Some(used), Some(max)) = (int(&p.props, 174), int(&p.props, 175)) {
        b.para(&format!("{used} of {max} pages full."));
    }
}

/// 21 — `Appraisal_ShowLockAppraiseInfo`. `Bool 3`, `Int 38`, `Int 173`.
///
/// A·R24 settled both halves, and the A13 client had each of them wrong.
///
/// **The lock.** `Bool 3` present makes this a lock, and a locked one takes
/// **exactly one of three outcomes** (§3.13.1 row 21): no `Int 38` at all →
/// `You can't tell how hard the lock is to pick.`; `Int 38` with a bandable
/// `Int 173` → `The lock looks %s to pick (Resistance %d).`; `Int 38` with
/// `Int 173` absent **or negative** → *nothing further*. So the "can't tell"
/// line is the MISSING-RESISTANCE line, not the unbandable-percent one — the
/// A13 client printed it for every locked object because §3.15 item 6's cut
/// points were not yet recovered.
///
/// **The lockpick.** `Bool 3` ABSENT is the lockpick branch, and its bonus is
/// `Int 38` — not `Int 173`, which is the lock's success percent. Exactly 0
/// prints nothing; a positive value carries an explicit `+`.
pub fn show_lock_appraise_info(b: &mut Body, p: &AppraisalProfile) {
    match boolean(&p.props, 3) {
        Some(locked) => {
            b.para(if locked { "Locked" } else { "Unlocked" });
            if !locked {
                return;
            }
            match int(&p.props, 38) {
                None => b.para("You can't tell how hard the lock is to pick."),
                Some(resistance) => {
                    if let Some(adj) = int(&p.props, 173).and_then(lockpick_adjective) {
                        b.para(&format!(
                            "The lock looks {adj} to pick (Resistance {resistance})."
                        ));
                    }
                }
            }
        }
        None => {
            // The lockpick's own bonus. `Int 38 == 0` writes nothing.
            match int(&p.props, 38) {
                Some(v) if v > 0 => b.para(&format!("Bonus to Lockpick Skill: +{v}")),
                Some(v) if v < 0 => b.para(&format!("Bonus to Lockpick Skill: {v}")),
                _ => {}
            }
        }
    }
}

/// 22 — `Appraisal_ShowManaStoneInfo`. Only for an item with NO spell list.
pub fn show_mana_stone_info(b: &mut Body, p: &AppraisalProfile) {
    if p.spells.is_some() {
        return;
    }
    if let Some(v) = int(&p.props, 107) {
        b.line(&format!("Stored Mana: {v}"));
    }
    if let Some(v) = float(&p.props, 87) {
        b.line(&format!("Efficiency: {}%", (v * 100.0) as i64));
    }
    if let Some(v) = float(&p.props, 137) {
        b.line(&format!("Chance of Destruction: {}%", (v * 100.0) as i64));
    }
}

/// 23 — `Appraisal_ShowRemainingUses`. Note the TWO spaces in the last two
/// literals — §3.13.1 row 23 calls them out.
pub fn show_remaining_uses(b: &mut Body, p: &AppraisalProfile) {
    if let Some(n) = int(&p.props, 193) {
        let s = if n == 1 { "key" } else { "keys" };
        b.line(&format!("Contains {n} {s}."));
    }
    if boolean(&p.props, 63) == Some(true) {
        b.line("Number of uses remaining:  Unlimited");
    } else if let Some(n) = int(&p.props, 92) {
        b.line(&format!("Number of uses remaining: {n}"));
    }
}

/// 24 — `Appraisal_ShowCraftsman`. Only when the item is NOT the player's own
/// and is not owner-restricted.
pub fn show_craftsman(b: &mut Body, p: &AppraisalProfile, env: &dyn Env) {
    if env.is_own_item() || boolean(&p.props, 85) == Some(true) {
        return;
    }
    if boolean(&p.props, 94) == Some(true) {
        return;
    }
    if let Some(who) = string(&p.props, 25) {
        b.line(&format!("Created by {who}."));
    }
}

/// 25 — `Appraisal_ShowRareInfo`. `Bool 108`, `Int 17`. sep=para.
///
/// A·R24 recovered both formats; they were never unrecoverable — the A·R22
/// scan that "could not resolve" them was skipping five bytes past a false
/// `0x68`, which is the same shape as the `false E8` trap (§5). The timer
/// sentence's **two `%d` are fed the literal 3**, not a property, so the line
/// always reads "3 minutes" twice.
pub fn show_rare_info(b: &mut Body, p: &AppraisalProfile) {
    if boolean(&p.props, 108) == Some(true) {
        b.para(
            "This rare item has a timer restriction of 3 minutes. You will not be able to use \
             another rare item with a timer within 3 minutes of using this one.",
        );
    }
    if let Some(n) = int(&p.props, 17) {
        b.para(&format!("Rare #{n}"));
    }
}

/// 26 — `Appraisal_ShowMagicInfo`, `types/appraisal.md` §3.13.1 row 26 and its paragraph
/// (A·R539, EXA1). Each spell-list word is a `0x80000000` flag over a 31-bit id: unflagged →
/// the `Spell Descriptions:` block, flagged (an active enchantment) → the `Enchantments:\n`
/// block; names and descriptions are asked with the flag removed. The stat lines come FIRST
/// and only when an unflagged id exists, each skipped when its property is absent.
pub fn show_magic_info(b: &mut Body, p: &AppraisalProfile, env: &dyn Env) {
    const FLAG: u32 = 0x8000_0000;
    let Some(spells) = &p.spells else {
        return;
    };
    if p.success == 0 {
        b.para("Spells: unknown.");
        return;
    }
    if spells.is_empty() {
        return;
    }
    // One pass builds the two strings; nothing is printed yet.
    let mut descriptions = String::from("Spell Descriptions:");
    let mut enchantments = String::from("Enchantments:\n");
    let (mut plain_seen, mut flagged_seen) = (false, false);
    for word in spells {
        let id = *word & !FLAG;
        let entry = format!(
            "\n~ {}: {}",
            env.spell_name(id).unwrap_or_default(),
            env.spell_description(id).unwrap_or_default()
        );
        if *word & FLAG != 0 {
            enchantments.push_str(&entry);
            flagged_seen = true;
        } else {
            descriptions.push_str(&entry);
            plain_seen = true;
        }
    }
    if plain_seen {
        if let Some(v) = int(&p.props, 106) {
            b.line(&format!("Spellcraft: {v}."));
        }
        if let (Some(cur), Some(max)) = (int(&p.props, 107), int(&p.props, 108)) {
            b.line(&format!("Mana: {cur} / {max}."));
        }
        if let Some(rate) = float(&p.props, 5) {
            // trunc(abs(1.0 / Float 5) + 0.5); the division is unguarded in retail.
            let n = ((1.0 / rate).abs() + 0.5).trunc() as i64;
            b.line(&format!("Mana Cost: 1 point per {n} seconds."));
        } else if let Some(cost) = int(&p.props, 117) {
            if cost > 0 {
                b.para(&format!(
                    "Mana Cost: {cost}.\n(Can be reduced by the Mana Conversion skill)"
                ));
            } else {
                b.para(&format!("Mana Cost: {cost}."));
            }
        }
        b.para(&descriptions);
    }
    if flagged_seen {
        b.para(&enchantments);
    }
}

/// 27 — `Appraisal_ShowDescription`: the expiry line, the long description, the
/// portal restrictions, and §3.14.2's one string-table line.
pub fn show_description(b: &mut Body, p: &AppraisalProfile, env: &dyn Env) {
    // The expiry line.
    // Row 27's every call is sep LINE (A·R540's census).
    if int(&p.props, 267).is_some_and(|v| v <= 0) {
        b.line("This item is in the act of disintegrating.");
    } else if let Some(secs) = int(&p.props, 267) {
        b.line(&format!("This item expires in {}", expiry(i64::from(secs))));
    }

    // The description block (`types/appraisal.md` §3.13.1 row 27, A·R540): `String 16`
    // present → base = `String 52` if present, else `String 16`, decorated when `Int 172`
    // is present; absent → `String 15` verbatim (never decorated). Either way one blank
    // line above it. Presence only: an empty string still appends.
    if let Some(s16) = string(&p.props, 16) {
        let mut base = string(&p.props, 52).unwrap_or(s16);
        let mut prefix = String::new();
        let mut suffix = String::new();
        if let Some(d) = int(&p.props, 172) {
            if d & 1 != 0 {
                if let Some(w) = int(&p.props, 105) {
                    prefix.push_str(&workmanship_adjective(w));
                    prefix.push(' ');
                }
            }
            // No bit of `Int 172` gates the material (the binary tests none).
            if let Some(m) = int(&p.props, 131).filter(|m| *m > 0) {
                let name = env.material_name(m as u32).unwrap_or_default();
                prefix.push_str(&name);
                prefix.push(' ');
                if !name.is_empty() && base.contains(&name) {
                    base = base.replace(&name, "").trim().to_string();
                }
            }
            if d & 4 != 0 {
                if let (Some(count), Some(gem)) = (int(&p.props, 177), int(&p.props, 178)) {
                    let name = env.material_name(gem as u32).unwrap_or_default();
                    let gems = if count == 1 {
                        name
                    } else {
                        pluralized_gem_name(gem, &name)
                    };
                    suffix = format!(", set with {count} {gems}");
                }
            }
        }
        b.line("");
        b.line(&format!("{prefix}{base}{suffix}"));
    } else if let Some(s15) = string(&p.props, 15) {
        b.line("");
        b.line(&s15);
    }

    // The portal restrictions (`String 15` is read only on the arm above, A·R540).
    for (id, line) in [
        (111u32, "Player Killers may not use this portal.\n"),
        (0, ""),
    ] {
        if id == 0 {
            continue;
        }
        if let Some(v) = int(&p.props, id) {
            // The three PK clauses share `Int 111`'s value space, which
            // `types/enums.md` does not name. Only the "cannot be recalled"
            // pair below is determined. RE gap, A13.
            let _ = v;
            let _ = line;
        }
    }
    // §3.14.2: the panel's ONLY string-table line.
    if let Some(v) = int64(&p.props, 3) {
        if let Some(line) = env.augmentation_cost_line(v) {
            b.add(&line, colour::NONE, LINE);
        }
    }
}

/// `InqPluralizedGemName` (§3.13.1 row 27, A·R540): 38 → `Rubies`; 11, 24, 27, 29, 32, 36,
/// 37, 40, 45, 46 → `pieces of <name>`; 26 and 49 → name + `es`; 28 → the name; else + `s`.
fn pluralized_gem_name(id: i32, name: &str) -> String {
    match id {
        38 => "Rubies".into(),
        11 | 24 | 27 | 29 | 32 | 36 | 37 | 40 | 45 | 46 => format!("pieces of {name}"),
        26 | 49 => format!("{name}es"),
        28 => name.to_string(),
        _ => format!("{name}s"),
    }
}

/// §3.13.1 row 27's duration: `%d years, `, `%d days, `, `%d hours, `,
/// `%d minutes, `, `%d seconds.` — each part only when it is non-zero.
fn expiry(seconds: i64) -> String {
    let mut out = String::new();
    let mut rest = seconds;
    for (n, label) in [
        (31_536_000i64, "years"),
        (86_400, "days"),
        (3_600, "hours"),
        (60, "minutes"),
    ] {
        let v = rest / n;
        if v > 0 {
            out.push_str(&format!("{v} {label}, "));
            rest -= v * n;
        }
    }
    out.push_str(&format!("{rest} seconds."));
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use ac_proto::wire::PString;

    fn profile(ints: &[(u32, i32)]) -> AppraisalProfile {
        let mut p = AppraisalProfile::default();
        for (id, v) in ints {
            p.props.ints.insert(*id, *v);
        }
        p
    }

    /// §3.14: the FIRST line of a fresh panel gets no separator; after that the
    /// third argument picks one newline or two.
    #[test]
    fn add_item_info_separates_exactly_as_3_14_says() {
        let mut b = Body::new();
        b.add("first", 0, LINE);
        b.add("second", 0, LINE);
        b.add("third", 0, PARA);
        assert_eq!(b.text(), "first\nsecond\n\nthird");
    }

    /// §3.14's step 1 tests MORE THAN ONE GLYPH, not "non-empty": a one-glyph
    /// panel still takes no separator.
    #[test]
    fn the_separator_test_is_a_glyph_count() {
        let mut b = Body::new();
        b.add("x", 0, LINE);
        b.add("y", 0, LINE);
        assert_eq!(b.text(), "xy");
    }

    /// §3.14.1's three-way law, which is the whole colour half of this module.
    #[test]
    fn the_colour_index_is_the_three_way_enchantment_test() {
        assert_eq!(colour_of(None), colour::NONE);
        assert_eq!(colour_of(Some(0)), colour::LOW);
        assert_eq!(colour_of(Some(0x0002_0000)), colour::HIGH);
    }

    /// §3.15.1.
    #[test]
    fn value_and_burden_carry_thousands_separators() {
        let mut b = Body::new();
        show_value_info(&mut b, &profile(&[(19, 1_234_567)]));
        assert_eq!(b.text(), "Value: 1,234,567");
        let mut b = Body::new();
        show_value_info(&mut b, &profile(&[]));
        assert_eq!(b.text(), "Value: ???");
        let mut b = Body::new();
        show_burden_info(&mut b, &profile(&[]));
        assert_eq!(b.text(), "Burden: Unknown");
    }

    /// C's `%g` is significant digits with trailing zeros stripped — the damage
    /// line's `%.3g` prints `14.4`, not Rust's `{:.3}` = `14.400`.
    #[test]
    fn fmt_g_is_c_percent_g_not_decimal_places() {
        assert_eq!(fmt_g(14.4, 3), "14.4");
        assert_eq!(fmt_g(6.75, 3), "6.75");
        assert_eq!(fmt_g(9.0, 3), "9");
        assert_eq!(fmt_g(123.456, 3), "123");
        assert_eq!(fmt_g(0.0, 3), "0");
    }

    /// §3.15.2's two modifiers, their shared sign rule, and the ONE arithmetic
    /// difference between the two bodies: `ModifierToString` has an `fadd` of
    /// `0.5` before `_ftol2`, so it **rounds to nearest** where
    /// `SmallModifierToString` does not.
    ///
    /// A17 read the truncation without the addend and pinned `1.15 → +14%`
    /// here on the reasoning that 1.15 is 14.999… in binary. The premise is
    /// right and the conclusion was wrong: 14.999… + 0.5 truncates to **15**,
    /// so retail prints `+15%`. Same for `0.9`, which is `-10%`, not `-9%`.
    #[test]
    fn the_two_modifier_formatters_match_3_15_2() {
        assert_eq!(modifier_to_string(1.25), "+25%");
        assert_eq!(modifier_to_string(1.15), "+15%");
        assert_eq!(modifier_to_string(0.9), "-10%");
        assert_eq!(small_modifier_to_string(1.055), "+5.5%");
        // §3.15.2's own worked pair, one formatter each.
        assert_eq!(modifier_to_string(1.09), "+9%");
        assert_eq!(modifier_to_string(0.95), "-5%");
        assert_eq!(small_modifier_to_string(1.09), "+9.0%");
        assert_eq!(small_modifier_to_string(0.95), "-5.0%");
    }

    /// Defect 25(a): §3.15.2.1's two value spaces. The conversion is in the
    /// CALLER — `ShowCasterData` lifts `Float 144` out of bonus space with its
    /// own `+ 1.0` and hands it to the INTEGER formatter, so the Orb's `0.09`
    /// is `+9%`. And row 17 has **no `!= 1.0` guard**: a present-and-zero
    /// `Float 144` prints `+0%`, which is reproduced, not suppressed.
    #[test]
    fn the_mana_conversion_bonus_is_lifted_into_multiplier_space() {
        let mut b = Body::new();
        show_caster_data(&mut b, &AppraisalProfile::default());
        assert_eq!(b.text(), "", "absent Float 144 prints nothing");

        for (v, want) in [
            (0.09_f64, "Bonus to Mana Conversion: +9%."),
            (0.0, "Bonus to Mana Conversion: +0%."),
            (0.15, "Bonus to Mana Conversion: +15%."),
        ] {
            let mut p = AppraisalProfile::default();
            p.props.floats.insert(144, v);
            let mut b = Body::new();
            show_caster_data(&mut b, &p);
            assert_eq!(b.text(), want, "Float 144 = {v}");
        }

        // Row 7's `Float 29` stays in multiplier space and stays on the
        // decimal formatter — the two spaces are what makes them differ.
        let mut p = AppraisalProfile::default();
        p.props.floats.insert(29, 1.15);
        let mut b = Body::new();
        show_defense_mod_data(&mut b, &p);
        assert_eq!(b.text(), "Bonus to Melee Defense: +15.0%.");
    }

    /// §3.15.3's bands, pinned at the one value that fixes the cut points: an
    /// unmodified resistance (1.0) is *Average*.
    #[test]
    fn resistance_bands_put_one_point_zero_in_average() {
        assert_eq!(resistance_band(0.0), "No");
        assert_eq!(resistance_band(1.0), "Average");
        assert_eq!(resistance_band(2.5), "Unparalleled");
        // §3.15.3 (A·R80): `armour_level × mod` is appended after the band OR the
        // warning, with TWO leading spaces and `%.0f`. Both arms carry it.
        assert_eq!(
            damage_resistance_to_string(3, 200, -0.5),
            "Fire: Your armor is flammable.  (-100)"
        );
        assert_eq!(
            damage_resistance_to_string(0, 150, 1.0),
            "Slashing: Average  (150)"
        );
        // The spec's own row: `Slashing: Above Average  (150)`.
        assert_eq!(
            damage_resistance_to_string(0, 100, 1.5),
            "Slashing: Above Average  (150)"
        );
        // The `No` arm carries it too.
        assert_eq!(
            damage_resistance_to_string(1, 240, 0.0),
            "Piercing: No  (0)"
        );
    }

    /// §4.15: the DISPLAY order is fire before cold, which is neither the wire
    /// order nor the struct order.
    #[test]
    fn the_armour_display_order_puts_fire_before_cold() {
        let mut p = AppraisalProfile::default();
        p.props.ints.insert(28, 200);
        p.armor = Some(ac_object::appraisal::ArmorProfile {
            mod_vs_slash: 1.0,
            mod_vs_pierce: 1.0,
            mod_vs_bludgeon: 1.0,
            mod_vs_cold: 0.0,
            mod_vs_fire: 2.5,
            mod_vs_acid: 1.0,
            mod_vs_nether: 1.0,
            mod_vs_electric: 1.0,
        });
        let mut b = Body::new();
        show_armor_mods(&mut b, &p);
        let t = b.text();
        let fire = t.find("Fire: Unparalleled").expect("fire line");
        let cold = t.find("Cold: No").expect("cold line");
        assert!(fire < cold, "fire must print before cold:\n{t}");
        assert!(t.starts_with("\nArmor Level: 200"));
    }

    /// §3.15.7's four cut points.
    #[test]
    fn weapon_speed_bands() {
        assert_eq!(weapon_time_to_string(10), "Very Fast");
        assert_eq!(weapon_time_to_string(30), "Fast");
        assert_eq!(weapon_time_to_string(49), "Average");
        assert_eq!(weapon_time_to_string(79), "Slow");
        assert_eq!(weapon_time_to_string(80), "Very Slow");
    }

    /// `types/enums.md` §5.5: 119 ids reach a literal, and the eight inside the
    /// range that do not (34, 42–48) behave like an unknown id.
    #[test]
    fn the_equipment_set_table_is_the_119_named_ids() {
        assert_eq!(SETS.len(), 119);
        assert_eq!(set_name(4), Some("Carraida's Benediction"));
        assert_eq!(set_name(130), Some("Shimmering Shadows"));
        for id in [34, 42, 43, 44, 45, 46, 47, 48, 3, 131] {
            assert_eq!(set_name(id), None, "id {id} must reach no literal");
        }
    }

    /// §4.19: the blank line and the "cannot be sold" line come from the
    /// DISPATCHER, not from any of the 27.
    #[test]
    fn the_dispatcher_emits_its_own_two_lines() {
        let mut p = profile(&[(19, 5), (5, 10), (265, 5)]);
        p.props.bools.insert(69, 0);
        let text = item_body(&p, &NoEnv, false, false).text();
        assert!(text.contains("Set: Noble Relic"), "{text}");
        assert!(text.contains("This item cannot be sold."), "{text}");
    }

    /// §3.13: retail's layout authors dedicated value/burden Texts, so those
    /// two builders do NOT run and the body opens on the next one.
    #[test]
    fn the_value_and_burden_builders_are_skipped_when_the_layout_has_the_texts() {
        let p = profile(&[(19, 5), (5, 10)]);
        assert!(item_body(&p, &NoEnv, true, true).text().is_empty());
        assert!(item_body(&p, &NoEnv, false, false)
            .text()
            .starts_with("Value: 5\nBurden: 10"));
    }

    /// The whole point of the colour half: an enchanted armour level prints in
    /// index 1 and a lowered one in index 2, while everything else prints in 0.
    #[test]
    fn only_the_enchantable_stats_carry_a_colour_index() {
        let mut p = profile(&[(28, 200)]);
        p.armor = Some(ac_object::appraisal::ArmorProfile {
            mod_vs_slash: 1.0,
            mod_vs_pierce: 1.0,
            mod_vs_bludgeon: 1.0,
            mod_vs_cold: 1.0,
            mod_vs_fire: 1.0,
            mod_vs_acid: 1.0,
            mod_vs_nether: 1.0,
            mod_vs_electric: 1.0,
        });
        // The armour bitfield's LOW half names ARMOR_LEVEL, the high half does
        // not: index 2.
        p.armor_enchantments = Some(0x0000_0001);
        let mut b = Body::new();
        show_armor_mods(&mut b, &p);
        let spans = b.spans();
        assert_eq!(spans[0].color, colour::LOW);
        // High half set too: index 1.
        p.armor_enchantments = Some(0x0001_0001);
        let mut b = Body::new();
        show_armor_mods(&mut b, &p);
        assert_eq!(b.spans()[0].color, colour::HIGH);
    }

    /// §3.13.1 row 23's two-space literals are two spaces.
    #[test]
    fn the_unlimited_uses_line_keeps_its_double_space() {
        let mut p = AppraisalProfile::default();
        p.props.bools.insert(63, 1);
        let mut b = Body::new();
        show_remaining_uses(&mut b, &p);
        assert_eq!(b.text(), "Number of uses remaining:  Unlimited");
    }

    // ---------------------------------------------------- A·R73 / §3.16.5 ----

    /// The three lookups §3.16.5 needs, plus a settable weenie bitfield.
    struct IdEnv {
        bitfield: Option<u32>,
        /// Which title ids the mapper carries. §3.16.5's reachable hole is an id
        /// the DAT does NOT carry, so this has to be able to miss.
        title: Option<(u32, &'static str)>,
    }
    impl Default for IdEnv {
        fn default() -> IdEnv {
            IdEnv {
                bitfield: Some(0),
                title: Some((190, "Adventurer")),
            }
        }
    }
    impl Env for IdEnv {
        fn gender_name(&self, id: u32) -> Option<String> {
            match id {
                1 => Some("Male".to_string()),
                2 => Some("Female".to_string()),
                _ => None,
            }
        }
        fn heritage_name(&self, id: u32) -> Option<String> {
            heritage_override(id)
                .map(str::to_string)
                .or_else(|| (id == 1).then(|| "Aluvian".to_string()))
        }
        fn creature_type_name(&self, id: u32) -> Option<String> {
            match id {
                14 => Some("Human".to_string()),
                21 => Some("Golem".to_string()),
                31 => Some("Phyntos Wasp".to_string()),
                _ => None,
            }
        }
        fn character_title(&self, id: u32) -> Option<String> {
            self.title
                .and_then(|(k, v)| (k == id).then(|| v.to_string()))
        }
        fn examined_bitfield(&self) -> Option<u32> {
            self.bitfield
        }
    }

    fn id_profile(ints: &[(u32, i32)], strings: &[(u32, &str)]) -> AppraisalProfile {
        let mut p = AppraisalProfile::default();
        for (id, v) in ints {
            p.props.ints.insert(*id, *v);
        }
        for (id, v) in strings {
            p.props.strings.insert(*id, ac_proto::wire::PString::new(v));
        }
        p
    }

    /// §3.16.5's own corpus table: the four joint-presence shapes that actually
    /// occur in 623,928 character-panel responses, each rendered.
    ///
    /// Row 1 is the one that matters most — `Int 2` is present in **every** one
    /// of the 623,928, including all 605,968 that carry a heritage. A client
    /// that reads whichever of the two it finds prints `Male Human` for every
    /// player in the game.
    #[test]
    fn line_one_is_the_corpus_four_shapes() {
        let e = IdEnv::default();
        // 488,034: a player, titled. Heritage wins; Int 2 is NOT read.
        let p = id_profile(&[(113, 1), (188, 1), (2, 14), (261, 190)], &[]);
        assert_eq!(gender_heritage_display(&p, &e), "Male Aluvian");
        // 117,934: an NPC with a profession. Same line 1.
        let p = id_profile(&[(113, 1), (188, 1), (2, 14)], &[(5, "Barkeeper")]);
        assert_eq!(gender_heritage_display(&p, &e), "Male Aluvian");
        // 17,827: the creature-type arm ALONE — no gender, so no leading space.
        let p = id_profile(&[(2, 21)], &[(5, "Grocer")]);
        assert_eq!(gender_heritage_display(&p, &e), "Golem");
        // 133: gender + creature type.
        let p = id_profile(&[(113, 1), (2, 21)], &[(5, "Grocer")]);
        assert_eq!(gender_heritage_display(&p, &e), "Male Golem");
    }

    /// The three ways line 1 degrades, each in the direction a client gets wrong
    /// by writing `[gender, noun].join(" ")`.
    #[test]
    fn line_one_degrades_three_ways() {
        let e = IdEnv::default();
        // Nothing at all: the line is written EMPTY, never left stale.
        assert_eq!(gender_heritage_display(&id_profile(&[], &[]), &e), "");
        // A noun that does not resolve returns EARLY with the gender word — it
        // does not fall through to the other arm, and `Int 2` was never read.
        let p = id_profile(&[(113, 2), (188, 99), (2, 14)], &[]);
        assert_eq!(gender_heritage_display(&p, &e), "Female");
        // A gender that does not resolve leaves the bare noun, with no space.
        let p = id_profile(&[(113, 9), (188, 1)], &[]);
        assert_eq!(gender_heritage_display(&p, &e), "Aluvian");
    }

    /// Line 2 is a LADDER, not a choice: the title is tried first and `String 5`
    /// only answers when it did not write. The two never co-occur on the wire,
    /// so this order is unwitnessed by any capture and provable only here.
    #[test]
    fn line_two_prefers_the_title_and_falls_back_to_the_profession() {
        let e = IdEnv::default();
        // Both present (never happens on the wire): the TITLE wins.
        let p = id_profile(&[(261, 190)], &[(5, "Barkeeper")]);
        assert_eq!(identity_title(&p, &e), Some("Adventurer".to_string()));
        // Title absent: the profession.
        let p = id_profile(&[], &[(5, "Barkeeper")]);
        assert_eq!(identity_title(&p, &e), Some("Barkeeper".to_string()));
        // §3.16.5's reachable hole: the id is PRESENT and the DAT cannot resolve
        // it, so the fallback runs — the flag is set by the title branch, not by
        // the property's presence.
        let p = id_profile(&[(261, 4242)], &[(5, "Barkeeper")]);
        assert_eq!(identity_title(&p, &e), Some("Barkeeper".to_string()));
        // …and with neither, NOTHING is written — which is what lets the Text
        // keep a previous examination's value.
        assert_eq!(identity_title(&id_profile(&[(261, 4242)], &[]), &e), None);
    }

    /// Line 3 reads the EXAMINED object's weenie bits, and its ladder asks
    /// `IsPK` before `IsPKLite` — an object carrying both says `Player Killer`.
    #[test]
    fn line_three_is_the_examined_weenie_and_pk_beats_pk_lite() {
        use ac_inventory::place::bf;
        let pk = |bits: Option<u32>| {
            pk_line(&IdEnv {
                bitfield: bits,
                ..Default::default()
            })
        };
        assert_eq!(pk(Some(0)), Some(NON_PK));
        assert_eq!(pk(Some(bf::PLAYER_KILLER)), Some(PK));
        assert_eq!(pk(Some(bf::PKLITE_PKSTATUS)), Some(PK_LITE));
        assert_eq!(pk(Some(bf::PLAYER_KILLER | bf::PKLITE_PKSTATUS)), Some(PK));
        // No weenie: the line is not written at all — not "Non-Player Killer".
        assert_eq!(pk(None), None);
    }

    // ------------------------------------------------- A·R24 / §3.15.9 ----

    /// A tiny env with the two DAT-backed nouns §3.15.10 needs.
    struct KindEnv;
    impl Env for KindEnv {
        fn skill_name(&self, id: u32) -> Option<String> {
            (id == 7).then(|| "Melee Defense".to_string())
        }
        fn creature_type_name(&self, id: u32) -> Option<String> {
            (id == 31).then(|| "Phyntos Wasp".to_string())
        }
        fn heritage_name(&self, id: u32) -> Option<String> {
            heritage_override(id)
                .map(str::to_string)
                .or_else(|| (id == 1).then(|| "Aluvian".to_string()))
        }
    }

    /// One triple, in the FIRST slot, rendered.
    fn wield(kind: i32, prop: i32, value: i32) -> String {
        let p = profile(&[(158, kind), (159, prop), (160, value)]);
        let mut b = Body::new();
        show_wield_requirements(&mut b, &p, &KindEnv);
        b.text()
    }

    /// §3.15.9's three load-bearing laws, each in the direction that a reader
    /// gets wrong by default.
    #[test]
    fn the_requirement_kind_obeys_its_three_traps() {
        // Law 3: kinds 11 and 12 read the triple's THIRD int. `prop` is a
        // decoy here — keyed on `prop` this would resolve nothing.
        assert_eq!(
            wield(wield_requirement::CREATURE_TYPE, 999, 31),
            "Wield requires Phyntos Wasp type"
        );
        assert_eq!(
            wield(wield_requirement::HERITAGE_TYPE, 999, 1),
            "Wield requires Aluvian race"
        );
        // Law 4: 9/10 are a three-id society test, not a property lookup.
        assert_eq!(
            wield(wield_requirement::INTSTAT, 288, 1),
            "Wield requires Standing with the Eldrytch Web 1"
        );
        assert_eq!(
            wield(wield_requirement::BOOLSTAT, 290, 1),
            "Wield requires unknown quality 1"
        );
        // Law 5: kind 0 prints NOTHING — retail sends it 1,004 times in the
        // corpus, so a placeholder here is less faithful than silence.
        assert_eq!(wield(wield_requirement::INVALID, 7, 300), "");
        assert_eq!(wield(13, 7, 300), "");
    }

    /// Laws 1, 2, 6 and 7 — the prefix, the shared arm, the training word and
    /// the fourth triple's capital.
    #[test]
    fn the_requirement_prefix_arm_and_training_word() {
        // Law 1: `base ` reaches only 2, 4 and 6.
        assert_eq!(
            wield(wield_requirement::SKILL, 7, 300),
            "Wield requires Melee Defense 300"
        );
        assert_eq!(
            wield(wield_requirement::RAW_SKILL, 7, 300),
            "Wield requires base Melee Defense 300"
        );
        assert_eq!(
            wield(wield_requirement::ATTRIB, 3, 290),
            "Wield requires Quickness 290"
        );
        assert_eq!(
            wield(wield_requirement::RAW_ATTRIB, 3, 290),
            "Wield requires base Quickness 290"
        );
        assert_eq!(
            wield(wield_requirement::SECONDARY_ATTRIB, 1, 100),
            "Wield requires Maximum Health 100"
        );
        assert_eq!(
            wield(wield_requirement::RAW_SECONDARY_ATTRIB, 1, 100),
            "Wield requires base Maximum Health 100"
        );
        assert_eq!(
            wield(wield_requirement::LEVEL, 0, 180),
            "Wield requires level 180"
        );
        // Laws 2 and 6: TRAINING resolves a SKILL name, and the word comes
        // from `value` — 3 is Specialized, everything else trained. The word
        // goes FIRST, the opposite order from every other kind.
        assert_eq!(
            wield(wield_requirement::TRAINING, 7, 3),
            "Wield requires specialized Melee Defense"
        );
        assert_eq!(
            wield(wield_requirement::TRAINING, 7, 2),
            "Wield requires trained Melee Defense"
        );
        // Law 7: the FOURTH triple capitalises the word, and only it.
        let p = profile(&[(276, wield_requirement::TRAINING), (277, 7), (278, 3)]);
        let mut b = Body::new();
        show_wield_requirements(&mut b, &p, &KindEnv);
        assert_eq!(b.text(), "Wield requires Specialized Melee Defense");
    }

    /// §4 note 23: a triple is all-or-nothing.
    #[test]
    fn an_incomplete_triple_emits_nothing() {
        let p = profile(&[(158, wield_requirement::SKILL), (159, 7)]);
        let mut b = Body::new();
        show_wield_requirements(&mut b, &p, &KindEnv);
        assert_eq!(b.text(), "");
    }

    /// Row 13's other correction: the heritage line reads `Int 324` and the
    /// Throne of Destiny flag is `Int 26`. The A13 client had them swapped, so
    /// this asserts them in BOTH directions on the same profile.
    #[test]
    fn the_heritage_line_reads_324_and_the_tod_flag_reads_26() {
        let p = profile(&[(26, 1), (324, 2)]);
        let mut b = Body::new();
        show_wield_requirements(&mut b, &p, &KindEnv);
        // 324 = 2 is Gharu'ndim through §3.15.10's in-code override; 26 = 1
        // is the flag. Read the other way round this would say
        // "Wield requires Aluvian" and print no ToD line at all.
        assert_eq!(
            b.text(),
            "Use requires Throne of Destiny.\nWield requires Gharu'ndim"
        );
    }

    /// §3.15 item 6's nine bands, at every cut point the body's own `cmp`
    /// immediates give — and the negative case, which writes NOTHING.
    #[test]
    fn the_lockpick_ladder_bands_at_its_cut_points() {
        assert_eq!(lockpick_adjective(-1), None);
        for (p, want) in [
            (0, "impossible"),
            (1, "ridiculously difficult"),
            (4, "ridiculously difficult"),
            (5, "extremely difficult"),
            (14, "extremely difficult"),
            (15, "quite difficult"),
            (34, "quite difficult"),
            (35, "difficult"),
            (49, "difficult"),
            (50, "challenging"),
            (69, "challenging"),
            (70, "mildly challenging"),
            (84, "mildly challenging"),
            (85, "easy"),
            (94, "easy"),
            (95, "trivial"),
            (1000, "trivial"),
        ] {
            assert_eq!(lockpick_adjective(p), Some(want), "percent {p}");
        }
    }

    /// Row 21's three outcomes for a LOCKED lock, and the lockpick branch —
    /// which reads `Int 38`, not `Int 173`.
    #[test]
    fn the_lock_takes_exactly_one_of_three_outcomes() {
        let locked = |ints: &[(u32, i32)]| {
            let mut p = profile(ints);
            p.props.bools.insert(3, 1);
            let mut b = Body::new();
            show_lock_appraise_info(&mut b, &p);
            b.text()
        };
        // No resistance at all — the "can't tell" line IS the missing-`Int 38`
        // line, which is the correction A·R24 made to the A13 reading.
        assert_eq!(
            locked(&[]),
            "Locked\n\nYou can't tell how hard the lock is to pick."
        );
        // Resistance and a bandable percent.
        assert_eq!(
            locked(&[(38, 400), (173, 60)]),
            "Locked\n\nThe lock looks challenging to pick (Resistance 400)."
        );
        // Resistance but a NEGATIVE percent: nothing further, and in
        // particular NOT the "can't tell" line.
        assert_eq!(locked(&[(38, 400), (173, -1)]), "Locked");
        assert_eq!(locked(&[(38, 400)]), "Locked");
        // The lockpick branch: `Bool 3` absent, the bonus is `Int 38`, and 0
        // prints nothing.
        let pick = |v: i32| {
            let p = profile(&[(38, v)]);
            let mut b = Body::new();
            show_lock_appraise_info(&mut b, &p);
            b.text()
        };
        assert_eq!(pick(12), "Bonus to Lockpick Skill: +12");
        assert_eq!(pick(-3), "Bonus to Lockpick Skill: -3");
        assert_eq!(pick(0), "");
    }

    /// Row 25: both formats, and the trap that the timer sentence's two `%d`
    /// are fed the literal 3 rather than a property.
    #[test]
    fn the_rare_lines_are_a_constant_three_and_a_number() {
        let mut p = profile(&[(17, 47)]);
        p.props.bools.insert(108, 1);
        let mut b = Body::new();
        show_rare_info(&mut b, &p);
        assert_eq!(
            b.text(),
            "This rare item has a timer restriction of 3 minutes. You will not be able to use \
             another rare item with a timer within 3 minutes of using this one.\n\nRare #47"
        );
    }

    /// §3.15 item 10 / §4.22: the PK half is the monster half damped by k, and
    /// **k is 0.50 in 11.6096** — a client that hard-codes 11.4186's 0.25 is
    /// wrong by a factor of two on the deviation.
    #[test]
    fn the_caster_block_damps_the_pk_line_by_one_half() {
        let mut p = AppraisalProfile::default();
        p.props.floats.insert(152, 1.20);
        p.props.ints.insert(45, 0x10);
        let mut b = Body::new();
        show_caster_data(&mut b, &p);
        let t = b.text();
        assert!(t.contains(" vs. Monsters: +20.0%."), "{t}");
        // (1.20 − 1)·0.5 + 1 = 1.10
        assert!(t.contains(" vs. Players: +10.0%."), "{t}");
        assert!((elemental_mod_pk(1.20) - 1.10).abs() < 1e-9);
    }

    /// Defect 25(b): §3.15.11's three live counter-examples, which are the
    /// whole point — each of them printed a WRONG name under A13's positional
    /// pairing and then NOTHING under A17's stop-gap, and each has a real
    /// answer. Note the absent trailing period.
    #[test]
    fn the_three_counter_examples_print_their_real_properties() {
        // A trophy Hairpin: the two ENUM LOOKUPS, and nothing else.
        let hairpin = profile(&[(114, 1), (33, 1)]);
        let mut b = Body::new();
        show_special_properties(&mut b, &hairpin, &NoEnv);
        assert_eq!(b.text(), "Properties: Attuned, Bonded\n");

        // A Cloak: `Int 36 = 9999` is the `>= 9999` guard, never a
        // multi-strike count.
        let cloak = profile(&[(36, 9999)]);
        let mut b = Body::new();
        show_special_properties(&mut b, &cloak, &NoEnv);
        assert_eq!(b.text(), "Properties: Unenchantable\n");

        // A girth / a pair of pants.
        let mut girth = AppraisalProfile::default();
        girth.props.bools.insert(100, 1);
        let mut b = Body::new();
        show_special_properties(&mut b, &girth, &NoEnv);
        assert_eq!(b.text(), "Properties: Dyeable\n");
    }

    /// §3.15.11's bitfield: fifteen names with no ids of their own, OR'd out
    /// of five properties, emitted in an order that is NOT the bit order —
    /// `Nether Rending` sits between `Acid Rending` and `Cold Rending`. The
    /// non-zero word is also what gates `cannot be further imbued`.
    #[test]
    fn the_imbue_bitfield_is_five_ints_ord_into_one_word() {
        // Split across two of the five sources, and one bit set twice.
        let p = profile(&[(179, 0x0040), (304, 0x4080), (306, 0x0040)]);
        let mut b = Body::new();
        show_special_properties(&mut b, &p, &NoEnv);
        assert_eq!(
            b.text(),
            "Properties: Acid Rending, Nether Rending, Cold Rending\n\
             This item cannot be further imbued.\n"
        );

        // A word of zero skips all fifteen AND the imbue sentence.
        let p = profile(&[(179, 0), (100, 0)]);
        let mut b = Body::new();
        show_special_properties(&mut b, &p, &NoEnv);
        assert_eq!(b.text(), "");

        // Bit 31 is a sign test, and it still reaches `Phantasmal`.
        let p = profile(&[(305, -0x8000_0000i64 as i32)]);
        let mut b = Body::new();
        show_special_properties(&mut b, &p, &NoEnv);
        assert!(
            b.text().contains("Properties: Phantasmal"),
            "{:?}",
            b.text()
        );
    }

    /// The full emission order of §3.15.11, end to end: `Multi-Strike` BEFORE
    /// the bitfield, the thirteen arms after it, then the two sentences and
    /// the trailing blank. `Int 166` reaches no arm at all.
    #[test]
    fn row_ten_emits_in_3_15_11_order() {
        let mut p = profile(&[
            (47, 0x0020),  // a MultiStrike_AttackType bit
            (303, 0x0001), // Critical Strike
            (36, 9999),
            (114, 2),
            (33, -1),
            (263, 0x0002), // with Float 157 -> Resistance Cleaving: Piercing
            (166, 1),      // in row 10's id LIST and in no arm
        ]);
        p.props.floats.insert(159, 0.5);
        p.props.floats.insert(136, 0.5);
        p.props.floats.insert(147, 0.5);
        p.props.floats.insert(155, 0.5);
        p.props.floats.insert(157, 0.5);
        p.props.bools.insert(91, 1);
        p.props.bools.insert(99, 1);
        p.props.bools.insert(100, 1);
        p.props.bools.insert(130, 1);
        p.props.data_ids.insert(55, 0x1234);
        let mut b = Body::new();
        show_special_properties(&mut b, &p, &NoEnv);
        assert_eq!(
            b.text(),
            "Properties: Multi-Strike, Critical Strike, Magic Absorbing, \
             Unenchantable, Attuned, Dropped on Death, Retained, Crushing Blow, \
             Biting Strike, Armor Cleaving, Resistance Cleaving: Piercing, \
             Cast on Strike, Ivoryable, Dyeable\n\
             This item cannot be further imbued.\n\
             This item is tethered to the left side.\n"
        );
        assert!(
            !b.text().contains("Armor Rending"),
            "Int 166 reaches no arm"
        );
    }

    /// The arms that return false rather than a name, and the guards that are
    /// not mere presence: `AttunedStatusToString` wants `0 < v < 3`,
    /// `BondedStatusToString` has exactly three arms, `Int 36` is `>= 9999`,
    /// and the cleave line is `> 1`.
    #[test]
    fn row_tens_guards_refuse_out_of_range_values() {
        for (id, v) in [(114u32, 0), (114, 3), (33, 0), (33, 2), (36, 9998)] {
            let p = profile(&[(id, v)]);
            let mut b = Body::new();
            show_special_properties(&mut b, &p, &NoEnv);
            assert_eq!(b.text(), "", "Int {id} = {v} must emit nothing");
        }
        let mut b = Body::new();
        show_special_properties(&mut b, &profile(&[(292, 1)]), &NoEnv);
        assert_eq!(b.text(), "", "Cleave is gated on > 1");
        let mut b = Body::new();
        show_special_properties(&mut b, &profile(&[(292, 2)]), &NoEnv);
        // Row 10 ends with its trailing blank (A·R540: the empty line-separated append after
        // the properties), as the tether case below already expects.
        assert_eq!(b.text(), "Cleave: 2 enemies in front arc.\n");
        // `Bool 130` is the TETHER, not Biting Strike, and it can stand alone.
        let mut p = AppraisalProfile::default();
        p.props.bools.insert(130, 1);
        let mut b = Body::new();
        show_special_properties(&mut b, &p, &NoEnv);
        assert_eq!(b.text(), "This item is tethered to the left side.\n");
    }

    /// §4.5's CP-1252 prose reaches the body intact (the long description is
    /// the commonest string on the wire), and verbatim: A·R540 found no collapse of blank
    /// lines in row 27's body (the old "blank-collapsed" has no counterpart).
    #[test]
    fn the_long_description_is_cp1252_and_verbatim() {
        let mut p = AppraisalProfile::default();
        p.props.strings.insert(
            16,
            PString(vec![b'a', 0x92, b'b', b'\n', b'\n', b'\n', b'c']),
        );
        let mut b = Body::new();
        show_description(&mut b, &p, &NoEnv);
        assert_eq!(b.text(), "a\u{2019}b\n\n\nc");
    }

    /// A weapon `Env`: the two questions row 6 asks about the ITEM
    /// (`valid_locations`, `ammo_type`) and the one it asks about the PLAYER.
    #[derive(Default, Clone, Copy)]
    struct WeaponEnv {
        loc: u32,
        ammo: Option<u32>,
        shield: (i32, bool),
    }
    impl Env for WeaponEnv {
        fn valid_locations(&self) -> u32 {
            self.loc
        }
        fn ammo_type(&self) -> Option<u32> {
            self.ammo
        }
        fn shield_skill(&self) -> (i32, bool) {
            self.shield
        }
    }

    fn weapon(damage: i32, variance: f64) -> ac_object::appraisal::WeaponProfile {
        ac_object::appraisal::WeaponProfile {
            damage_type: 0,
            weapon_time: 0,
            weapon_skill: 0,
            weapon_damage: damage,
            damage_variance: variance,
            damage_mod: 1.0,
            weapon_length: 0.0,
            max_velocity: 0.0,
            weapon_offense: 1.0,
            max_velocity_estimated: 0,
        }
    }

    fn row6(p: &AppraisalProfile, env: &dyn Env) -> String {
        let mut b = Body::new();
        show_weapon_and_armor_data(&mut b, p, env);
        b.text()
    }

    /// §3.13.2's damage line, on its own two worked numbers: **`12.5 - 25` prints as
    /// `12.5`, and `123.4 - 200` as `123.4` (not `123`)**. The second is the whole of
    /// the `%.4g` correction — three significant figures round 123.4 to an integer
    /// and four do not — and the threshold is `min >= 10.0`.
    #[test]
    fn the_damage_range_takes_four_significant_figures_at_ten_and_above() {
        // MELEE alone, not the whole band: `WEAPON_LOC` is melee|missile|two-handed,
        // so a `loc` of `WEAPON_LOC` is also a MISSILE weapon and draws a Range line.
        let held = WeaponEnv {
            loc: MELEE_WEAPON_LOC,
            ..WeaponEnv::default()
        };
        let mut p = AppraisalProfile {
            success: 1,
            // 25 at variance 0.5 → min 12.5, which is ≥ 10.0: `%.4g`.
            weapon: Some(weapon(25, 0.5)),
            ..AppraisalProfile::default()
        };
        assert!(
            row6(&p, &held).contains("Damage: 12.5 - 25, unknown type"),
            "{}",
            row6(&p, &held)
        );

        // 200 at variance 0.383 → min 123.4. This is the discriminating case:
        // `%.3g` prints `123`.
        p.weapon = Some(weapon(200, 0.383));
        assert!(
            row6(&p, &held).contains("Damage: 123.4 - 200"),
            "{}",
            row6(&p, &held)
        );

        // Below 10.0 it really is `%.3g`: 9 at variance 0.5 → min 4.5.
        p.weapon = Some(weapon(9, 0.5));
        assert!(
            row6(&p, &held).contains("Damage: 4.5 - 9"),
            "{}",
            row6(&p, &held)
        );
    }

    /// The other three damage-line corrections, each on the case that shows it: the
    /// `F_EPSILON` test, the launcher's prefix and empty type clause, and
    /// `Damage Modifier` being a **launcher line only**.
    #[test]
    fn the_damage_line_epsilon_launcher_and_unknown_arms() {
        // MELEE alone, not the whole band: `WEAPON_LOC` is melee|missile|two-handed,
        // so a `loc` of `WEAPON_LOC` is also a MISSILE weapon and draws a Range line.
        let held = WeaponEnv {
            loc: MELEE_WEAPON_LOC,
            ..WeaponEnv::default()
        };
        let launcher = WeaponEnv {
            loc: MISSILE_WEAPON_LOC,
            ammo: Some(1),
            ..WeaponEnv::default()
        };
        // **The epsilon.** A nonzero variance on ZERO damage has `max − min == 0`,
        // which is not `> F_EPSILON`, so it takes the SCALAR form. A gate on
        // `variance > 0.0` alone took the range form and printed `0 - 0`.
        let mut p = AppraisalProfile {
            success: 1,
            weapon: Some(weapon(0, 0.5)),
            ..AppraisalProfile::default()
        };
        assert!(
            row6(&p, &held).contains("Damage: 0, unknown type"),
            "{}",
            row6(&p, &held)
        );

        // **`weapon_damage < 0` is `Unknown`**, and no type clause rides with it.
        p.weapon = Some(weapon(-1, 0.5));
        let out = row6(&p, &held);
        assert!(out.contains("Damage: Unknown"), "{out}");
        assert!(!out.contains("unknown type"), "{out}");

        // **A launcher takes `Damage Bonus: ` and NO type clause**, and its
        // `Damage Modifier` line appears.
        p.weapon = Some(weapon(25, 0.0));
        let out = row6(&p, &launcher);
        assert!(out.contains("Damage Bonus: 25"), "{out}");
        assert!(!out.contains("unknown type"), "no type clause: {out}");
        assert!(out.contains("Damage Modifier: +0%."), "{out}");

        // …and a NON-launcher has no `Damage Modifier` line at all. That is the
        // correction: it used to print on every weapon.
        assert!(
            !row6(&p, &held).contains("Damage Modifier"),
            "{}",
            row6(&p, &held)
        );

        // `success == 0` replaces the launcher's line with `Unknown`.
        p.success = 0;
        assert!(
            row6(&p, &launcher).contains("Damage Modifier: Unknown"),
            "{}",
            row6(&p, &launcher)
        );
    }

    /// §3.13.2: **Speed and Range run only inside `WEAPON_LOC`**, the `Unknown` arm is
    /// `weapon_time < 0` (not `== 0`), and **`Bonus to Attack Skill` needs
    /// `weapon_offense != 1.0` and a non-launcher**.
    #[test]
    fn speed_is_weapon_loc_only_and_the_attack_bonus_is_not_neutral() {
        // MELEE alone, not the whole band: `WEAPON_LOC` is melee|missile|two-handed,
        // so a `loc` of `WEAPON_LOC` is also a MISSILE weapon and draws a Range line.
        let held = WeaponEnv {
            loc: MELEE_WEAPON_LOC,
            ..WeaponEnv::default()
        };
        let missile = WeaponEnv {
            loc: MISSILE_WEAPON_LOC,
            ammo: Some(1),
            ..WeaponEnv::default()
        };
        let mut p = AppraisalProfile {
            success: 1,
            weapon: Some(weapon(10, 0.0)),
            ..AppraisalProfile::default()
        };

        // Ammunition carries `MISSILE_AMMO_LOC`, not `WEAPON_LOC`: no speed line.
        let ammo = WeaponEnv {
            loc: MISSILE_AMMO_LOC,
            ..WeaponEnv::default()
        };
        assert!(!row6(&p, &ammo).contains("Speed"), "{}", row6(&p, &ammo));

        // In a weapon hand it prints — and a `weapon_time` of 0 is `Very Fast (0)`,
        // not `Unknown`, which is what the `!= 0` test used to produce.
        assert!(
            row6(&p, &held).contains("Speed: Very Fast (0)"),
            "{}",
            row6(&p, &held)
        );

        // Negative is the `Unknown` arm, with `Range:  Unknown` beside it for a
        // missile weapon and not for anything else. Note the two spaces in both.
        let mut slow = weapon(10, 0.0);
        slow.weapon_time = -1;
        p.weapon = Some(slow);
        let out = row6(&p, &held);
        assert!(out.contains("Speed:  Unknown"), "{out}");
        assert!(!out.contains("Range"), "not a missile weapon: {out}");
        assert!(
            row6(&p, &missile).contains("Range:  Unknown"),
            "{}",
            row6(&p, &missile)
        );

        // The attack bonus: silent at the neutral 1.0, printed off it.
        p.weapon = Some(weapon(10, 0.0));
        assert!(
            !row6(&p, &held).contains("Bonus to Attack Skill"),
            "{}",
            row6(&p, &held)
        );
        let mut keen = weapon(10, 0.0);
        keen.weapon_offense = 1.09;
        p.weapon = Some(keen);
        assert!(
            row6(&p, &held).contains("Bonus to Attack Skill: +9%."),
            "{}",
            row6(&p, &held)
        );
        // …and never for a launcher, however far off 1.0 it is.
        assert!(
            !row6(&p, &missile).contains("Bonus to Attack Skill"),
            "{}",
            row6(&p, &missile)
        );
    }

    /// §3.13.2's shield block: `Effective Shield Level` is **UNCONDITIONAL**, and its
    /// number is `min(Int 28, skill)` where `skill` is the buffed Shield skill
    /// **halved unless Specialized**. An untrained player sees the line.
    #[test]
    fn the_effective_shield_level_is_unconditional_and_halved_below_specialized() {
        let mut p = AppraisalProfile::default();
        p.props.ints.insert(28, 200);

        // Untrained, skill 0: the line still prints, at min(200, 0) = 0. There is no
        // "has the skill" test in the body at all.
        let out = row6(
            &p,
            &WeaponEnv {
                loc: SHIELD_LOC,
                ..WeaponEnv::default()
            },
        );
        assert!(out.contains("Base Shield Level: 200"), "{out}");
        assert!(
            out.contains("Effective Shield Level : 0 (with Shield skill)"),
            "unconditional: {out}"
        );

        // Trained 300 → halved to 150, which is under the armour level.
        let trained = WeaponEnv {
            loc: SHIELD_LOC,
            shield: (300, false),
            ..WeaponEnv::default()
        };
        assert!(
            row6(&p, &trained).contains("Effective Shield Level : 150 (with Shield skill)"),
            "{}",
            row6(&p, &trained)
        );
        // Specialized 300 → NOT halved, so `Int 28` is the binding half of the min.
        let spec = WeaponEnv {
            loc: SHIELD_LOC,
            shield: (300, true),
            ..WeaponEnv::default()
        };
        assert!(
            row6(&p, &spec).contains("Effective Shield Level : 200 (with Shield skill)"),
            "{}",
            row6(&p, &spec)
        );
    }

    /// §3.15 item 8: **the adjective carries `crafted` itself** for indices 0–4, and
    /// the SALVAGE form divides `Int 105` by `Int 170`.
    #[test]
    fn workmanship_appends_crafted_and_the_salvage_form_divides() {
        // The spec's own three spellings, plus the index-5-and-up arm.
        assert_eq!(workmanship_adjective(2), "Well-crafted");
        assert_eq!(workmanship_adjective(1), "Poorly crafted");
        assert_eq!(workmanship_adjective(0), "crafted");
        assert_eq!(workmanship_adjective(7), "Flawless");
        assert_eq!(workmanship_adjective(99), "Priceless", "clamped at 10");

        let line = |ints: &[(u32, i32)]| {
            let mut p = AppraisalProfile::default();
            for (id, v) in ints {
                p.props.ints.insert(*id, *v);
            }
            let mut b = Body::new();
            show_tinkering_info(&mut b, &p);
            b.text()
        };
        // The plain form: the raw `Int 105` is both the index and the number.
        assert!(
            line(&[(105, 2)]).contains("Workmanship: Well-crafted (2)"),
            "{}",
            line(&[(105, 2)])
        );
        // The salvage form: 21 workmanship over 10 items is 2.10, and the adjective
        // index is that quotient rounded half-up → 2 → `Well-crafted`. Printing the
        // raw 21 read a SUM as a grade and clamped it to `Priceless`.
        let out = line(&[(105, 21), (170, 10)]);
        assert!(out.contains("Workmanship: Well-crafted (2.10)"), "{out}");
        assert!(out.contains("Salvaged from 10 items."), "{out}");
        // The half-up step, where truncation would disagree: 25/10 = 2.50 → 3 →
        // `Finely crafted`.
        let out = line(&[(105, 25), (170, 10)]);
        assert!(out.contains("Workmanship: Finely crafted (2.50)"), "{out}");
    }
}

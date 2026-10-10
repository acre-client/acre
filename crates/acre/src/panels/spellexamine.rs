//! The examination window's spell body `0x10000153` — `SpellExamineUI::ExamineSpell(id)`
//! (`types/appraisal.md` §3.17.2 / §3.17.3, A·R460).
//!
//! [`fill`] is the body's whole content as one value, computed from the spell table, the
//! player's skill ranks and the formula this account would burn. Nothing here comes from an
//! `AppraisalProfile` and nothing reaches the wire (§3.17.6). The app writes the result into
//! the elements (`play::spellexamine`); the held-or-missing overlay is §3.17.4's and is
//! re-run there on the component tracker's notice.

use super::appraise::with_separators;
use ac_magic::book::{Spell, SpellBook};
use ac_magic::formula::Formula;
use ac_magic::School;

/// `RADAR_OUTDOOR_RADIUS` — §3.17.3 step 7's range cap, metres.
pub const RANGE_CAP: f32 = 75.0;
/// `METERS_PER_YARD` — the range line's divisor.
pub const METERS_PER_YARD: f64 = 0.9144;
/// The duration's minutes multiplier, the double `0x3F91111111111111` (1/60) — step 6.
pub const PER_MINUTE: u64 = 0x3F91_1111_1111_1111;
/// `m_componentListX` / `m_componentListW` after the constructor: the ListBox's own
/// authored `x` and width (134, 32 on retail, §3.17.2).
pub const LIST_X: i32 = 134;
pub const LIST_W: i32 = 32;
/// The five spaces before a component's name in the display Text (step 10).
pub const COMPONENT_INDENT: &str = "     ";

/// One component row of the strip — template `0x1000032E` (step 10).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ComponentIcon {
    /// Property `0x10000010` on the row — the SCID.
    pub scid: u32,
    /// The component table's `_iconID`, drawn through `GetSpellComponentIcon`.
    pub icon: u32,
}

/// What `SpellExamineUI::ExamineSpell` writes, element by element.
#[derive(Debug, Clone, PartialEq)]
pub struct SpellPanel {
    pub spell: u32,
    /// The window's name Text `0x1000012D` — `InqName`, as is.
    pub name: String,
    /// `0x1000015E`.
    pub school: String,
    /// `0x10000160`.
    pub mana: String,
    /// `0x10000161`; `None` = the Text stays cleared.
    pub duration: Option<String>,
    /// `0x10000162`; `None` = the Text is cleared.
    pub range: Option<String>,
    /// `0x10000163` — the description, then the `COMPONENTS:` block.
    pub display: String,
    /// `0x1000015F` — `GetSpellIcon(id)`'s icon DID; `None` leaves the Field empty.
    pub icon: Option<u32>,
    /// The ListBox `0x1000032D`'s rows, formula-slot order.
    pub components: Vec<ComponentIcon>,
    /// `GetNumSpellComponents` — the strip's cell count for the move / resize (it counts
    /// slots, not the rows actually made).
    pub slots: usize,
}

/// `CSpellBase::SchoolEnumToName` behind `"School: "` — step 4; anything outside 1..5 is
/// `None`.
pub fn school_text(school: u32) -> String {
    let name = School::from_raw(school).map_or("None", School::name);
    format!("School: {name}")
}

/// `SetManaText(_base_mana, _mana_mod)` — step 5: `"0"` when the base is ≤ 0, else the
/// base with `InsertCommas`; `" + %d per target"` (plain `%d`) when the mod is > 0.
pub fn mana_text(base: i32, per_target: i32) -> String {
    let n = match base <= 0 {
        true => "0".to_string(),
        false => with_separators(i64::from(base)),
    };
    let mut s = format!("Mana: {n}");
    if per_target > 0 {
        s.push_str(&format!(" + {per_target} per target"));
    }
    s
}

/// `CSpellBase::InqDuration` — step 6: the sub-spell's `+8` double for `EnchantmentSpell`,
/// `FellowshipEnchantmentSpell` (`_duration`) and `PortalSummonSpell` (`_portal_lifetime`);
/// −1.0 (`INVALID_TIME`) for the other classes.
pub fn inq_duration(spell: &Spell) -> f64 {
    use ac_dat::spell::MetaSpellTail;
    match spell.base.meta_spell.tail {
        MetaSpellTail::Enchantment { duration, .. } => duration,
        MetaSpellTail::PortalSummon { portal_lifetime } => portal_lifetime,
        MetaSpellTail::None => -1.0,
    }
}

/// Step 6's line: none for `d ≤ 0` (−1.0 included); `%u sec.` with `d` truncated under
/// 60 s; else `%u min.` of `d × (1/60)` truncated — the multiply, not a division.
pub fn duration_text(d: f64) -> Option<String> {
    if d <= 0.0 {
        return None;
    }
    Some(match d < 60.0 {
        true => format!("Duration: {} sec.", d.trunc() as u32),
        false => format!(
            "Duration: {} min.",
            (d * f64::from_bits(PER_MINUTE)).trunc() as u32
        ),
    })
}

/// `DetermineSpellRange` — step 7. `level(skill)` is `InqSkillLevel` on the player's
/// qualities (ranks only: `_init_level + _level_from_pp`, an absent skill 0). A school
/// outside 1..5 (skill 0) takes the largest of the five levels.
pub fn spell_range(spell: &Spell, level: &dyn Fn(u32) -> u32) -> f32 {
    let lv = match spell.school() {
        Some(s) => level(s.skill_id()),
        None => [
            School::War,
            School::Life,
            School::Item,
            School::Creature,
            School::Void,
        ]
        .into_iter()
        .map(|s| level(s.skill_id()))
        .max()
        .unwrap_or(0),
    };
    let r = spell.base.base_range_mod * lv as f32 + spell.base.base_range_constant;
    if r > RANGE_CAP {
        RANGE_CAP
    } else {
        r
    }
}

/// Step 7's line: cleared for 0, else `Range: %.1f yds.` of `r / METERS_PER_YARD`.
/// [DERIVED — §3.17.3 does not state the division's precision; `%.1f` takes a double, so
/// the single `r` is widened and divided in double.]
pub fn range_text(r: f32) -> Option<String> {
    (r != 0.0).then(|| format!("Range: {:.1} yds.", f64::from(r) / METERS_PER_YARD))
}

/// `SpellExamineUI::AddItemInfo` — step 8: with more than one glyph already in the Text, a
/// `"\n"` first, then the line (plain `AppendText`, no font or colour index).
pub fn add_item_info(text: &mut String, line: &str) {
    if text.chars().count() > 1 {
        text.push('\n');
    }
    text.push_str(line);
}

/// Step 10's strip: `x = m_componentListX − (m_componentListW / 2) × (n − 1)` (integer
/// halving), width `m_componentListW × n` — `n` cells centred on the authored cell's centre.
/// `None` for `n == 0` (the move and resize sit inside `n > 0`'s arm).
pub fn strip_box(n: usize) -> Option<(i32, i32)> {
    let n = i32::try_from(n).ok().filter(|&n| n > 0)?;
    Some((LIST_X - (LIST_W / 2) * (n - 1), LIST_W * n))
}

/// `SpellExamineUI::ExamineSpell(id)` steps 1–10 as data. `None` for id 0 or a spell the
/// table does not hold. `formula` is `GetAppropriateSpellFormula`'s answer for this player
/// (`dat/spell.md` §3.9); `icon` is `GetSpellIcon`'s.
pub fn fill(
    book: &SpellBook,
    id: u32,
    formula: &Formula,
    level: &dyn Fn(u32) -> u32,
    icon: Option<u32>,
) -> Option<SpellPanel> {
    if id == 0 {
        return None;
    }
    let spell = book.spell(id)?;
    let mut display = String::new();
    add_item_info(&mut display, &spell.desc);
    let slots = formula.num_components();
    let mut components = Vec::new();
    if slots > 0 {
        add_item_info(&mut display, "\nCOMPONENTS:");
        for &scid in formula.comps.iter().take(slots) {
            // No record, or `_iconID == INVALID_DID` (0) → the slot is skipped entirely.
            let Some(c) = book.component(scid).filter(|c| c.icon.raw() != 0) else {
                continue;
            };
            components.push(ComponentIcon {
                scid,
                icon: c.icon.raw(),
            });
            add_item_info(&mut display, &format!("{COMPONENT_INDENT}{}", c.name));
        }
    }
    Some(SpellPanel {
        spell: id,
        name: spell.name.clone(),
        school: school_text(spell.base.school),
        mana: mana_text(spell.base.base_mana, spell.base.mana_mod),
        duration: duration_text(inq_duration(spell)),
        range: range_text(spell_range(spell, level)),
        display,
        icon,
        components,
        slots,
    })
}

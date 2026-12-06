//! The floaty examination window's content (`ui/panels.md` §5.3.1 window **7**,
//! `types/appraisal.md` §3.2/§3.11/§3.12–§3.17).
//!
//! `gmExaminationUI::SetAppraiseInfo` drops the response, picks the panel, and
//! hands the profile to that panel's own `SetAppraiseInfo`, which fills it
//! **once**. [`ExamineView::new`] is that moment: it runs §3.13's 27 builders
//! (`super::appraise`) and §3.16's row sweep right there, and stores what they
//! produced. That is not a second source of truth — the profile is immutable for
//! as long as the window shows it, and the next `0x00C9` builds a new view, which
//! is exactly retail's lifecycle.
//!
//! What each of the three §3.12 bodies gets:
//!
//! * **the item panel** `0x1000012E` — the display Text `0x1000013C` takes every
//!   line the 27 builders produced, as `TextSpan`s carrying §3.14.1's colour
//!   INDEX. The floaty window drawn here authors no value/burden Texts and no
//!   item icon (§3.13.3, A·R461), so `Value:` / `Burden:` are the body's first
//!   two lines; the docked layout's Texts `0x10000138`/`0x10000139` would take
//!   §3.13.3.1's own two strings instead.
//! * **the creature/character panel** `0x10000140` — the level Text
//!   `0x1000014C` from `PropertyInt 25`, the InfoRegion rows on `0x10000149`
//!   from the creature block (§3.6), and §3.16's two-column rows on the
//!   extra-info ListBox `0x10000335`.
//! * **the spell panel** `0x10000153` — [`show_spell_body`], reached by
//!   `ExamineSpell` (§3.17.1); its content is `super::spellexamine` (§3.17.3).

use ac_object::appraisal::{AppraisalProfile, ExaminePanel, TITLE_STRING};
use ac_object::store::PropertyStore;
use ac_ui::binding::{Bindings, Scope, TextSpan};
use ac_ui::panels::examination as ex;

use super::appraise::{self, colour, colour_of, Env};

/// `PropertyInt 25` — `Level`, the creature panel's level Text (§3.16).
const LEVEL_INT: u32 = 25;

/// One two-column row of the creature/character panel —
/// `AddLineToMiscInfo(label, value, colour)` (§3.16): the label goes into the
/// row template's `0x1000012A` and the value into `0x1000012B`, both through
/// the same indexed `SetTextWithFont` as §3.14. A row with two empty strings is
/// the panel's blank separator.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MiscRow {
    pub label: String,
    pub value: String,
    /// §3.14.1's `UICore_Text_font_colors` index.
    pub colour: u32,
}

impl MiscRow {
    fn new(label: impl Into<String>, value: impl Into<String>, colour: u32) -> MiscRow {
        MiscRow {
            label: label.into(),
            value: value.into(),
            colour,
        }
    }
    fn blank() -> MiscRow {
        MiscRow::default()
    }
}

/// What the window is displaying: `gmExaminationUI`'s currently-displayed
/// object, its profile, and everything the panel's `SetAppraiseInfo` built from
/// it.
#[derive(Debug, Clone)]
pub struct ExamineView {
    pub object: u32,
    /// The name the entry stream gave the object — §3.11's title fallback.
    pub known_name: String,
    pub profile: Box<AppraisalProfile>,
    /// §3.13's finished item body, in §3.14.1's colour indices.
    pub body: Vec<TextSpan>,
    /// The dedicated value/burden Texts, when the layout authors them.
    pub value_text: Option<String>,
    pub burden_text: Option<String>,
    /// §3.16.6's level Text `0x1000014C`: `Int 25` as `%d`, `???` when it is
    /// `< 1`; with **no creature block** `SetLevelValueText` is never reached
    /// and the Text keeps the previous appraisal's value — `None` here means
    /// "nothing has written it yet" and the element keeps its authored text.
    pub level_text: Option<String>,
    /// §3.16.6's nine InfoRegion rows (`0x10000149`) — six attributes, then
    /// health, stamina, mana — re-`Update`d on EVERY appraisal, successful or
    /// not. With no creature block every row returns without touching its
    /// Text, so the previous view's rows are carried.
    pub stat_rows: Vec<MiscRow>,
    /// §3.16's two-column rows on the extra-info ListBox `0x10000335`.
    pub misc_rows: Vec<MiscRow>,
    /// §3.16.5's three character-header Texts.
    pub identity: appraise::IdentityLines,
    /// §3.16's creature header `0x1000014E`: `InqCreatureDisplayName(Int 2)`
    /// (§3.15.10, `_` → space). `None` when the profile carries no `Int 2` or the
    /// mapper has no row — see [`ExamineBindings`]'s `text` for that case.
    pub creature_name: Option<String>,
    /// §3.16.1 (A·R376): the character panel's allegiance-name Text `0x1000053A`
    /// (`+0x9C`). Written only inside the allegiance block (`Int 30 > 0`):
    /// `ClearAllText`, then `String 47` when present. Outside it nothing touches
    /// the Text, so the previous view's value is carried (`None` = never written).
    pub allegiance_name: Option<String>,
}

impl ExamineView {
    /// The panel's own `SetAppraiseInfo`: choose the panel, run the builders,
    /// sweep the rows. `has_value_text` / `has_burden_text` are §3.13's two
    /// predicates — whether the resolved layout gave the panel a dedicated Text
    /// for each. Only the docked `0x2100001C` gives them (§3.13.3); in the floaty
    /// window those two builders run and their lines open the body.
    /// `carried` is what the previous view leaves on screen when this profile
    /// does not write it — the **stale values** retail keeps because its panel
    /// objects outlive any one appraisal. §3.16.5 line 2: a single
    /// `CharExamineUI` and **no code path clears `0x10000151`**, so when neither
    /// `Int 261` nor `String 5` writes, the Text keeps the previous
    /// examination's profession (the other two lines do not have it — line 1's
    /// `SetText` is unconditional and line 3's null arm is unreachable through
    /// §3.11's dispatcher). §3.16.6: with no creature block `SetLevelValueText`
    /// is never called and the nine rows return before touching their Texts.
    /// Reproducing all three is the parity requirement.
    pub fn new(
        object: u32,
        known_name: String,
        profile: Box<AppraisalProfile>,
        env: &dyn Env,
        has_value_text: bool,
        has_burden_text: bool,
        carried: Carried,
    ) -> ExamineView {
        let body = appraise::item_body(&profile, env, has_value_text, has_burden_text);
        let (value_text, burden_text) = dedicated_texts(&profile, has_value_text, has_burden_text);
        // §3.16.6 "what else the resisted path changes" 1: the level Text is
        // behind an `InqCreature` gate. With a creature block, `Int 25` (a
        // missing one reads 0) goes through `SetLevelValueText`; without one
        // the call is skipped and the Text keeps what it held.
        let level_text = match profile.creature.is_some() {
            true => Some(level_value_text(
                int(&profile.props, LEVEL_INT).unwrap_or(0),
            )),
            false => carried.level,
        };
        let stat_rows = stat_rows(&profile).unwrap_or(carried.stat_rows);
        let misc_rows = misc_rows(&profile, env);
        let mut identity = appraise::identity_lines(&profile, env);
        identity.title = identity.title.or(carried.title);
        let creature_name =
            int(&profile.props, CREATURE_TYPE_INT).and_then(|t| env.creature_type_name(t as u32));
        let allegiance_name = match profile.panel() == ac_object::appraisal::ExaminePanel::Character
            && allegiance_block_runs(&profile.props)
        {
            true => Some(string_of(&profile.props, 47).unwrap_or_default()),
            false => carried.allegiance_name,
        };
        ExamineView {
            object,
            known_name,
            profile,
            body: body.spans(),
            value_text,
            burden_text,
            level_text,
            stat_rows,
            misc_rows,
            identity,
            creature_name,
            allegiance_name,
        }
    }

    /// §3.11's three-way panel law, straight off the profile.
    pub fn panel(&self) -> ExaminePanel {
        self.profile.panel()
    }

    /// §3.11: `PropertyString 52` when the profile carries it, otherwise the
    /// object's own name from the client's object store.
    pub fn title(&self) -> String {
        string_of(&self.profile.props, TITLE_STRING).unwrap_or_else(|| self.known_name.clone())
    }

    /// What the name Text `0x1000012D` ends up showing (§3.11, A·R531): the
    /// [`ExamineView::title`] above is written first, then `CharExamineUI::SetAppraiseInfo`
    /// overwrites it unconditionally for a character with `AllegianceData::GetFullName` of
    /// `Int 30` / `Int 188` / `Int 113` (each 0 when absent) and the `NAME_APPROPRIATE`
    /// name (the `+` already stripped): `"<rank title> <name>"`, or the bare name when
    /// `GetTitle` fails (rank outside 1..10). `String 52` never survives for a character.
    pub fn displayed_title(&self) -> String {
        if self.panel() != ExaminePanel::Character {
            return self.title();
        }
        let p = &self.profile.props;
        let rank = int(p, 30).unwrap_or(0);
        let hg = int(p, 188).unwrap_or(0);
        let gender = int(p, 113).unwrap_or(0);
        let title = match (u16::try_from(rank), u8::try_from(hg), u8::try_from(gender)) {
            (Ok(r), Ok(h), Ok(g)) => ac_social::allegiance_title(r, h, g),
            _ => None,
        };
        match title {
            Some(t) => format!("{t} {}", self.known_name),
            None => self.known_name.clone(),
        }
    }

    /// The item body as one string — the `--probe-ui` log and the tests read it.
    pub fn body_text(&self) -> String {
        self.body.iter().map(|s| s.text.as_str()).collect()
    }

    /// What the next view inherits from this one — see [`ExamineView::new`].
    pub fn carried(&self) -> Carried {
        Carried {
            title: self.identity.title.clone(),
            level: self.level_text.clone(),
            stat_rows: self.stat_rows.clone(),
            allegiance_name: self.allegiance_name.clone(),
        }
    }
}

/// The creature body's Texts that a profile can leave UNWRITTEN, and which then
/// keep the previous appraisal's value on screen (retail's panel objects are
/// process-static and nothing resets them): §3.16.5 line 2's profession, and
/// §3.16.6's level Text and nine rows behind their `GetCreature` null test.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Carried {
    pub title: Option<String>,
    pub level: Option<String>,
    pub stat_rows: Vec<MiscRow>,
    /// §3.16.1's allegiance-name Text, untouched when the block does not run.
    pub allegiance_name: Option<String>,
}

/// `SetLevelValueText` (§3.16.6): `???` when the value is **< 1** — a signed
/// test, so a missing `Int 25` (read as 0) lands there — else `%d`.
fn level_value_text(level: i32) -> String {
    match level < 1 {
        true => "???".into(),
        false => level.to_string(),
    }
}

/// `MulDiv(n, a, b)` — the OS helper §3.16.6 names for the percentage:
/// `(n·a + b/2) / b`, i.e. **round half away from zero**, not truncation.
/// 341/342 renders `100 %`; only `cur == 0` renders `0 %`. Unreachable with
/// `b == 0` from the vital row (the zero test sends the row to `???` first).
pub fn mul_div(n: u32, a: u32, b: u32) -> u32 {
    let (n, a, b) = (u64::from(n), u64::from(a), u64::from(b));
    u32::try_from((n * a + b / 2) / b).unwrap_or(u32::MAX)
}

/// §3.13: the value and burden lines are emitted **exactly once, one way or the
/// other**. When the layout authors the Texts (the docked `0x2100001C` only), this is
/// where they go, in §3.13.3.1's own format — `ItemExamineUI::SetValueText` /
/// `SetBurdenText`, NOT the body builders' strings: `Value: ` + commas(`Int 19`) or
/// `Value: ???`; commas(`Int 5`) + ` Burden Units` or `Unknown Burden`.
fn dedicated_texts(
    p: &AppraisalProfile,
    has_value_text: bool,
    has_burden_text: bool,
) -> (Option<String>, Option<String>) {
    let value = has_value_text.then(|| match int(&p.props, 19) {
        Some(v) => format!("Value: {}", appraise::with_separators(v.into())),
        None => "Value: ???".to_string(),
    });
    let burden = has_burden_text.then(|| match int(&p.props, 5) {
        Some(v) => format!("{} Burden Units", appraise::with_separators(v.into())),
        None => "Unknown Burden".to_string(),
    });
    (value, burden)
}

/// §3.16.6's row inventory: the nine `InfoRegion` rows `BasicCreatureExamineUI`'s
/// constructor registers, in **construction** order — the stat ids run 1, 2,
/// **4, 3**, 5, 6, so the screen reads Strength, Endurance, Coordination,
/// Quickness, Focus, Self. (A client registering by ascending id swaps the
/// middle two labels.) Labels come from `SkillSystem::InqAttributeName` at
/// construction and are never rewritten by an appraisal.
const ATTRIBUTE_ROWS: [(u32, &str); 6] = [
    (1, "Strength"),
    (2, "Endurance"),
    (4, "Coordination"),
    (3, "Quickness"),
    (5, "Focus"),
    (6, "Self"),
];

/// §3.16.6's three `Attribute2ndInfoRegion` rows: the CURRENT id each is
/// constructed with (the maximum is `cur − 1`, one `DEC`), and `bShowPercent` —
/// a single constructor argument, and **health is the only row that gets a
/// `true`**.
const VITAL_ROWS: [(u32, &str, bool); 3] = [
    (2, "Health", true),
    (4, "Stamina", false),
    (6, "Mana", false),
];

/// `BasicCreatureExamineUI::SetAppraiseInfo`'s row sweep (§3.16.6): every one of
/// the nine rows is re-`Update`d through the **`AppraisalProfile`** overload on
/// every appraisal, successful or not — the no-creature-block jump lands *on*
/// the sweep, not past it. `None` is that arm: `GetCreature` null makes every
/// row return **without touching its Text**, so the caller keeps the previous
/// rows rather than clearing the list.
///
/// An attribute row: the out param is pre-zeroed and `InqAttribute`'s return
/// **discarded**, so the text is chosen by the VALUE — `0` → `???`, else a bare
/// `%d` — and an absent `Packed_Attributes` block is the same row as a genuine
/// zero. A vital row: `InqAttribute2nd` returns `SETNZ` of the field, so either
/// half of the pair reading zero is `???`; otherwise the four arms on
/// (`success`, `bShowPercent`). The colour is decided separately and
/// **`success == 0` wins first** — index 3 before any enchantment bit is read;
/// otherwise §3.14.1's law off the enchantment word, keyed on the MAXIMUM for a
/// vital (the only one `Enchantment_BFIndex` has a bit for, §3.9).
fn stat_rows(p: &AppraisalProfile) -> Option<Vec<MiscRow>> {
    let c = p.creature.as_ref()?;
    let failed = p.success == 0;
    let colour = |modifier: Option<u32>| match failed {
        true => colour::FAILED,
        false => colour_of(modifier),
    };
    let mut rows = Vec::with_capacity(9);
    for (id, name) in ATTRIBUTE_ROWS {
        let value = c.attribute(id).unwrap_or(0);
        let text = match value {
            0 => "???".to_string(),
            v => v.to_string(),
        };
        rows.push(MiscRow::new(
            name,
            text,
            colour(c.attribute_enchantment_mod(id)),
        ));
    }
    for (cur_id, name, show_percent) in VITAL_ROWS {
        let max_id = cur_id - 1;
        let cur = c.vital(cur_id).unwrap_or(0);
        let max = c.vital(max_id).unwrap_or(0);
        // The four arms, and the `???` join's two inbound edges: either half of
        // the pair zero, or `success == 0` with `bShowPercent` false. The
        // literals are §3.16.6's, `%%` rendering one `%` with the space before
        // it as written — and **no spaces around the slash**.
        let text = match (cur != 0 && max != 0, !failed, show_percent) {
            (false, _, _) => "???".to_string(),
            (true, true, true) => format!("{cur}/{max} ({} %)", mul_div(100, cur, max)),
            (true, true, false) => format!("{cur}/{max}"),
            (true, false, true) => format!("{} %", mul_div(100, cur, max)),
            (true, false, false) => "???".to_string(),
        };
        rows.push(MiscRow::new(
            name,
            text,
            colour(c.vital_enchantment_mod(max_id)),
        ));
    }
    Some(rows)
}

/// §3.16's rating rows. `CreatureExamineUI` adds up to three from
/// `Int 307, 308, 313, 314, 315, 316, 323, 350, 351` — a `Dmg/CritDmg` label
/// against `%Rating: %d/%d`, a second against `%Resist: %d/%d`, and a
/// `DoT/Life:` row — preceded by a blank row and followed by another when it
/// wrote any.
///
/// **One blank before the BLOCK**, the same reading [`armour_rows`] takes, from
/// the same sentence of §3.16.1. [INFERRED, and the weaker half of the pair: the
/// armour block's spacing is measured off a retail shot, this one is not — no
/// reference shot carries more than a single rating row, so nothing witnesses
/// whether a second would be preceded by a blank of its own.]
///
/// §4.16: the two `%R` are **invalid conversions**, and the MSVC CRT emits the
/// character that follows the `%`, so the rendered rows read `Rating: a/b` and
/// `Resist: a/b`. The stray `%` is in retail's literal, not in the output.
fn misc_rows(p: &AppraisalProfile, env: &dyn Env) -> Vec<MiscRow> {
    match p.panel() {
        ac_object::appraisal::ExaminePanel::Item => Vec::new(),
        ac_object::appraisal::ExaminePanel::Creature => rating_rows(p, false),
        ac_object::appraisal::ExaminePanel::Character => character_rows(p, env),
    }
}

/// §3.16.1's row list for `CharExamineUI`, in the body's own program order.
/// The three rating rows are shared with the creature panel and sit in the
/// middle of it, exactly where §3.16 puts them.
///
/// **What is here and what is deliberately not.** §3.16.1 reads every LABEL out
/// of the body and tags the label↔property pairing `[DERIVED]`; where it names
/// a property and a format, the row is built. The two rows that used to be
/// missing here — the three `AL:` armour rows and the `* = Unenchantable`
/// note — are §3.16.4's, and both now land: the nine properties are
/// `Packed_ArmorLevels`, the star means **unenchantable** (not "enchanted",
/// which is the correction A·R70 made to §3.16.1), and the note is **one**
/// emission site reached unconditionally, not two branches.
///
/// The three header Texts (`0x10000150` heritage/sex, `0x10000151` title or profession,
/// `0x10000152` PK) are not rows: they are §3.16.5's identity lines
/// ([`appraise::identity_lines`], [`ExamineView::identity`]).
fn character_rows(p: &AppraisalProfile, env: &dyn Env) -> Vec<MiscRow> {
    let props = &p.props;
    let mut rows: Vec<MiscRow> = Vec::new();
    macro_rules! row {
        ($label:expr, $value:expr $(,)?) => {
            rows.push(MiscRow::new($label, $value, 0))
        };
    }

    // 1 — `Society:`. `Int 281` is the rank; `Int 287/288/289` are the three
    // society standings, and §3.15.9 law 4 uses the same three ids.
    let society = [
        (287u32, "Celestial Hand"),
        (288, "Eldrytch Web"),
        (289, "Radiant Blood"),
    ]
    .into_iter()
    .find(|(id, _)| int(props, *id).is_some());
    if let Some(rank) = int(props, 281) {
        let name = society.map(|(_, n)| n).unwrap_or("???");
        row!("Society:", format!("{name}{}", society_rank_suffix(rank)));
    }

    // 2–5 — the allegiance block, §3.16.1 (A·R376): it runs only when
    // `Int 30` > 0; `String 47` is the allegiance-name Text, not a row
    // (`ExamineView::allegiance_name`); the rows are chosen on `String 21`
    // (monarch) and `String 35` (patron), compared byte for byte
    // (`PStringBase<char>::operator==`).
    if allegiance_block_runs(props) {
        let raw = |id: u32| props.strings.get(&id).map(|s| s.0.as_slice());
        match (raw(21), raw(35)) {
            // No monarch string: this character IS the monarch, and the
            // follower count (`Int 35`, absent or negative → 0) is the row's VALUE.
            (None, _) => {
                let f = int(props, 35).unwrap_or(0).max(0);
                row!(
                    "Alleg. Monarch:",
                    format!("{f} Follower{}", if f == 1 { "" } else { "s" }),
                );
            }
            (Some(m), None) => row!("Monarch:", cp1252(m)),
            (Some(m), Some(pa)) if m == pa => row!("Monarch/Patron:", cp1252(m)),
            (Some(m), Some(pa)) => {
                row!("Monarch:", cp1252(m));
                row!("Patron:", cp1252(pa));
            }
        }
    }

    // 6–8 — §3.16.4's three armour rows. They sit between the allegiance
    // block and the ratings, in the body's own program order.
    rows.extend(armour_rows(p));

    // 9–11 — the same rating rows as the creature panel, with §3.16.2's two 2015 rows
    // in the CHARACTER order (`PK Dmg/Res` then `Overpower %`).
    rows.extend(rating_rows(p, true));

    // 12–18.
    if let Some(v) = string_of(props, 10) {
        row!("Fellowship:", v);
    }
    if let Some(v) = string_of(props, 43) {
        row!("Arrived in Dereth:", v);
    }
    // §3.16.1 row 14: `DeltaTimeToString` of `trunc(Int 125)` (`types/appraisal.md`
    // §3.15.11, A·R376) — no year unit, so a five-year-old character reads `60mo 25d …`.
    if let Some(v) = int(props, 125) {
        row!(
            "Time in Dereth:",
            crate::journal::delta_time_to_string(i64::from(v)),
        );
    }
    if let Some(v) = int(props, 181) {
        row!("Chess Rank:", v.to_string());
    }
    if let Some(v) = int(props, 192) {
        row!("Fishing Skill:", v.to_string());
    }
    if let Some(v) = int(props, 43) {
        // §3.16.1 row 17: the literal `Has never died` when the count is < 1.
        row!(
            "Deaths:",
            if v < 1 {
                "Has never died".to_string()
            } else {
                v.to_string()
            },
        );
    }
    if let Some(v) = int(props, 262) {
        row!("Titles Earned:", v.to_string());
    }
    // §3.16.2 (A·R32): the 2015 body appends `Enlightenment:` `%d` from `Int 390` after
    // `Titles Earned:`, immediately before the note — the character panel only (item EN1).
    // Gated on presence alone (`ui/enlightenment.md` §4.1): every player appraisal carries
    // `Int 390`, so an unenlightened player reads `Enlightenment: 0`.
    if let Some(v) = int(props, 390) {
        row!("Enlightenment:", v.to_string());
    }
    // The trailing `* = Unenchantable` note (§3.16.1's last entry, §3.16.4).
    // ONE emission site at the very end of the body, and **unconditional** —
    // both the normal fall-through and the no-creature-block early-out land on
    // it, so a character with no armour rows still gets the note. §3.16.1 puts
    // the literal in the LABEL column and leaves the value empty, which is
    // where the table puts every other literal it quotes.
    row!("* = Unenchantable", "");
    let _ = env;
    rows
}

/// §3.16.4's three `AL:` rows — **the character panel's alone**; a monster
/// shows none, and the NPC in defect 76's report gets them only because
/// §3.11 routes it to this panel.
///
/// The source is `Packed_ArmorLevels` (§3.3 bit `0x4000`): nine `i32` in the
/// order head, chest, groin, bicep, wrist, hand, thigh, shin, foot, read as
/// plain members and taken three at a time. The whole block is skipped when all
/// nine are `<= 0` — which §3.3's writer makes the same thing as the block being
/// absent, since it only sets the bit when at least one level is non-zero.
///
/// **The blank separator is ONE, before the block — not one before each row.**
/// §3.16.1 says "the three `AL:` rows … each carry a blank separator row before
/// them", which this client first read as *per row*, and the three rows then
/// drew double-spaced. [OBSERVED — measured off the retail shot
/// `screenshots/side-by-side/appraisal-npc/…162318.png`: the label baselines run
/// **768, 788, 808** with the `* = Unenchantable` note at **828** — four
/// consecutive rows at the list's own 20 px pitch, no gaps. The leading blank is
/// real and stays: `Mana` sits at 698, so `Head` is 70 px below it in retail and
/// in ours, which is row **1** of the misc list rather than row 0.]
fn armour_rows(p: &AppraisalProfile) -> Vec<MiscRow> {
    let Some(al) = p.armor_levels else {
        return Vec::new();
    };
    if al.iter().all(|v| *v <= 0) {
        return Vec::new();
    }
    // One blank, before the block.
    let mut rows = vec![MiscRow::blank()];
    for (label, [a, b, c]) in [
        ("Head/Chest/Groin", [al[0], al[1], al[2]]),
        ("Bicep/Wrist/Hand", [al[3], al[4], al[5]]),
        ("Thigh/Shin/Foot", [al[6], al[7], al[8]]),
    ] {
        rows.push(MiscRow::new(
            label,
            format!(
                "AL: {}/{}/{}",
                armour_level_text(a),
                armour_level_text(b),
                armour_level_text(c)
            ),
            0,
        ));
    }
    rows
}

/// §3.16.4's per-component format, and the part a client gets wrong: the
/// unenchantable flag rides the wire as a **+9999 bias on the value itself**,
/// so an unenchantable 111-point piece arrives as `10110` and must print
/// `*111`. Printing the raw number shows `10110`.
///
/// The `* = Unenchantable` note at the foot of the panel is what this star
/// refers to; §3.16.1's older "`*%d` when enchanted" reading was backwards and
/// contradicted that note. The sentinel is [`appraise::UNENCHANTABLE`], shared
/// with §3.15.11's `Int 36` test so the two cannot drift.
fn armour_level_text(level: i32) -> String {
    match level >= appraise::UNENCHANTABLE {
        true => format!("*{}", level - appraise::UNENCHANTABLE),
        false => level.to_string(),
    }
}

/// §3.16's society rank suffix ladder — five ranks, each a ` ~ ` and a word.
/// A rank outside 1…5 adds nothing.
fn society_rank_suffix(rank: i32) -> &'static str {
    match rank {
        1 => " ~ Initiate",
        2 => " ~ Adept",
        3 => " ~ Knight",
        4 => " ~ Lord",
        5 => " ~ Master",
        _ => "",
    }
}

/// The rating block (§3.16), with §3.16.2's two 2015 rows (A·R32, item EN1) between the
/// second `Dmg/CritDmg` and `DoT/Life:`: `PK Dmg/Res` `%Rating: %d/%d` (`Int 381/382`) and
/// `Overpower %` `+%d/-%d` (`Int 386/387`) — `Overpower %` **then** `PK Dmg/Res` in the
/// creature panel, the other order in the character panel (`character`). Each 2015 row is
/// gated on VALUE (§3.16.2, A·R376): the slots are pre-zeroed and the `InqInt` results
/// ignored, so the row shows when either value of its pair is > 0 (signed), and an absent
/// partner prints `0`.
fn rating_rows(p: &AppraisalProfile, character: bool) -> Vec<MiscRow> {
    if p.creature.is_none() {
        return Vec::new();
    }
    let props = &p.props;
    let pair = |a: u32, b: u32| match (int(props, a), int(props, b)) {
        (None, None) => None,
        (x, y) => Some((x.unwrap_or(0), y.unwrap_or(0))),
    };
    let mut rows = Vec::new();
    if let Some((d, c)) = pair(307, 314) {
        rows.push(MiscRow::new("Dmg/CritDmg", format!("Rating: {d}/{c}"), 0));
    }
    if let Some((d, c)) = pair(308, 315) {
        rows.push(MiscRow::new("Dmg/CritDmg", format!("Resist: {d}/{c}"), 0));
    }
    let pair_2015 = |a: u32, b: u32| {
        let (x, y) = (int(props, a).unwrap_or(0), int(props, b).unwrap_or(0));
        (x > 0 || y > 0).then_some((x, y))
    };
    // §4.16's invalid `%R` again: `%Rating: %d/%d` renders `Rating: a/b`.
    let pk =
        pair_2015(381, 382).map(|(d, r)| MiscRow::new("PK Dmg/Res", format!("Rating: {d}/{r}"), 0));
    let overpower =
        pair_2015(386, 387).map(|(o, r)| MiscRow::new("Overpower %", format!("+{o}/-{r}"), 0));
    let (first, second) = if character {
        (pk, overpower)
    } else {
        (overpower, pk)
    };
    rows.extend(first);
    rows.extend(second);
    if let Some((d, l)) = pair(316, 323) {
        rows.push(MiscRow::new("DoT/Life:", format!("{d}/{l}"), 0));
    }
    if rows.is_empty() {
        return rows;
    }
    // The block's own separators: one before, one after. The trailing one is
    // §3.16.1's "a trailing blank row when it wrote any", which is why the
    // emptiness test has to come first.
    rows.insert(0, MiscRow::blank());
    rows.push(MiscRow::blank());
    rows
}

/// §3.16.1 (A·R376): the allegiance block runs only when `Int 30` (allegiance
/// rank) is > 0.
fn allegiance_block_runs(props: &PropertyStore) -> bool {
    int(props, 30).unwrap_or(0) > 0
}

/// §3.16: the creature header's source, `Int 2` (CreatureType).
const CREATURE_TYPE_INT: u32 = 2;

fn int(props: &PropertyStore, id: u32) -> Option<i32> {
    props.ints.get(&id).copied()
}

fn string_of(props: &PropertyStore, id: u32) -> Option<String> {
    props.strings.get(&id).map(|s| cp1252(&s.0))
}

/// `types/appraisal.md` §4.5: appraisal strings are `PStringBase<char>` and their
/// bytes are **Windows-ANSI, not ASCII** — 21 distinct bytes >= 0x7F appear across
/// 4.87 M captured values, and "decoding as UTF-8 mangles them". This is the first
/// place in the client that puts one on screen, so it is the first place that has to
/// care.
///
/// The mapping is CP-1252: 0x00–0x7F and 0xA0–0xFF are their own code points
/// (Latin-1), and 0x80–0x9F are the punctuation CP-1252 puts in the C1 range (five of
/// those 32 slots are undefined and fall back to Latin-1).
/// [DERIVED — §4.5 names the codepage as its own reading ("the client is a Windows
/// ANSI application and the observed bytes read as CP-1252 punctuation"); no codepage
/// is named in the binary.]
pub fn cp1252(bytes: &[u8]) -> String {
    const C1: [char; 32] = [
        '\u{20AC}', '\u{81}', '\u{201A}', '\u{192}', '\u{201E}', '\u{2026}', '\u{2020}',
        '\u{2021}', '\u{2C6}', '\u{2030}', '\u{160}', '\u{2039}', '\u{152}', '\u{8D}', '\u{17D}',
        '\u{8F}', '\u{90}', '\u{2018}', '\u{2019}', '\u{201C}', '\u{201D}', '\u{2022}', '\u{2013}',
        '\u{2014}', '\u{2DC}', '\u{2122}', '\u{161}', '\u{203A}', '\u{153}', '\u{9D}', '\u{17E}',
        '\u{178}',
    ];
    bytes
        .iter()
        .map(|&b| match b {
            0x80..=0x9F => C1[(b - 0x80) as usize],
            _ => char::from(b),
        })
        .collect()
}

/// The live [`Env`] the app hands the builders: the DAT skill and spell tables,
/// the portal's heritage `EnumMapper`, the UI string table, and the handful of
/// weenie/player facts §3.13.1 names.
///
/// **A·R24 closed all three of the lookups this used to be missing** — the
/// creature-type display name (§3.13.1 row 10's slayer clause and §3.16's
/// `Int 2` header), the wield requirement KIND enum behind §3.15.4, and the
/// lockpick ladder's cut points (§3.15 item 6). The first two are DAT enum
/// mappers and arrive here; the third is a pure band table in `appraise`.
pub struct AppraiseEnv<'a> {
    pub tables: &'a ac_character::Tables,
    pub spells: &'a ac_magic::SpellBook,
    pub heritage: Option<&'a ac_dat::enummapper::EnumMapper>,
    /// `EnumMapper 0x2200000A` Gender — §3.16.5 line 1's first word.
    pub gender: Option<&'a ac_dat::enummapper::EnumMapper>,
    /// §3.16.5 line 2's first rung, already resolved by the caller: the
    /// `CharacterTitle` mapper AND the string table its tokens hash into are
    /// both DAT handles this crate does not hold, so the two-hop walk is a
    /// closure like the character sheet's.
    pub character_title: &'a dyn Fn(u32) -> Option<String>,
    /// The EXAMINED object's `PublicWeenieDesc._bitfield` — §3.16.5 line 3's
    /// only source. `None` when the client has no weenie for it.
    pub examined_bitfield: Option<u32>,
    /// `EnumMapper 0x2200000E` CreatureType, 102 rows — §3.15.10's third
    /// display mapper.
    pub creature_types: Option<&'a ac_dat::enummapper::EnumMapper>,
    pub strings: super::launched::Strings<'a>,
    /// The player's buffed Shield skill and whether it is Specialized -- the two
    /// inputs §3.13.2's UNCONDITIONAL `Effective Shield Level` line takes.
    pub shield_skill: (i32, bool),
    pub valid_locations: u32,
    pub clothing_priority: u32,
    pub capacities: (Option<i32>, Option<i32>),
    pub own: bool,
    pub ammo_type: Option<u32>,
    /// `(Int 280, remaining)` — the player's `OnCooldown(Int 280 + 0x8000)` answer for
    /// the appraised item, asked by the caller (the walk removes an expired entry, so it
    /// needs the session mutably) only where §3.15.11 asks it: `Float 167` and `Int 280`
    /// both present.
    pub cooldown: Option<(i32, f64)>,
    /// The `0x27000000` MaterialType names (`_` → space), row 27's material word and gems.
    pub material_names: &'a std::collections::HashMap<u32, String>,
}

impl Env for AppraiseEnv<'_> {
    fn skill_name(&self, id: u32) -> Option<String> {
        self.tables.skills.get(id).map(|s| s.name_lossy())
    }
    fn spell_name(&self, id: u32) -> Option<String> {
        self.spells.spell(id).map(|s| s.name.clone())
    }
    fn spell_description(&self, id: u32) -> Option<String> {
        self.spells.spell(id).map(|s| s.desc.clone())
    }
    /// §3.15.10: the three in-code overrides are applied **before** the mapper
    /// is opened, so they answer even where the DAT has no row — and 12 keeps
    /// the DAT's own `Olthoi`, which is why 12 and 13 both display as `Olthoi`.
    fn material_name(&self, id: u32) -> Option<String> {
        self.material_names.get(&id).cloned()
    }
    fn heritage_name(&self, id: u32) -> Option<String> {
        if let Some(over) = appraise::heritage_override(id) {
            return Some(over.to_string());
        }
        let m = self.heritage?;
        m.name_for(id)
            .map(|b| ac_types::cp1252::decode(b).into_owned())
    }
    /// §3.15.10's `InqCreatureDisplayName`: the mapper's identifier-shaped rows
    /// with **every `_` replaced by a space** — the fix-up sits outside the DAT,
    /// so a client that only reads the mapper prints `Phyntos_Wasp`.
    fn creature_type_name(&self, id: u32) -> Option<String> {
        let m = self.creature_types?;
        m.name_for(id)
            .map(|b| ac_types::cp1252::decode(b).replace('_', " "))
    }
    /// §3.15.10's `InqGenderDisplayName`: the mapper alone, no fix-ups — unlike
    /// its two neighbours, which each carry one.
    fn gender_name(&self, id: u32) -> Option<String> {
        let m = self.gender?;
        m.name_for(id)
            .map(|b| ac_types::cp1252::decode(b).into_owned())
    }
    fn character_title(&self, id: u32) -> Option<String> {
        (self.character_title)(id)
    }
    fn examined_bitfield(&self) -> Option<u32> {
        self.examined_bitfield
    }
    fn shield_skill(&self) -> (i32, bool) {
        self.shield_skill
    }
    fn valid_locations(&self) -> u32 {
        self.valid_locations
    }
    fn clothing_priority(&self) -> u32 {
        self.clothing_priority
    }
    fn capacities(&self) -> (Option<i32>, Option<i32>) {
        self.capacities
    }
    fn is_own_item(&self) -> bool {
        self.own
    }
    fn cooldown_remaining(&self, cooldown_id: i32) -> Option<f64> {
        self.cooldown
            .filter(|(id, _)| *id == cooldown_id)
            .map(|(_, left)| left)
    }
    fn ammo_type(&self) -> Option<u32> {
        self.ammo_type
    }
    /// §3.14.2's one string-table line. The entry carries two fragments around
    /// ONE variable, so every name answers with the same value — which is what
    /// makes this robust against not knowing that variable's spelling.
    fn augmentation_cost_line(&self, value: i64) -> Option<String> {
        let text = self.strings.ui("ID_Examine_Item_AugmentationCost", &|_| {
            Some(ac_dat::stringtable::VarValue::Int(value))
        });
        (!text.is_empty()).then_some(text)
    }
}

/// The window's read-through source. It stores nothing: every draw reads the
/// view the app is holding, which is the profile the server last sent, already
/// turned into lines by the builders that ran when it arrived.
pub struct ExamineBindings<'a> {
    pub view: Option<&'a ExamineView>,
}

impl ExamineBindings<'_> {
    /// The row a list scope addresses. Both of the creature body's lists use
    /// `widgets.md` §4.6's row template, so they are told apart by the LIST id.
    fn row(&self, scope: Scope) -> Option<&MiscRow> {
        let v = self.view?;
        match scope.host {
            ex::CREATURE_LIST => v.stat_rows.get(scope.index),
            ex::CREATURE_LIST2 => v.misc_rows.get(scope.index),
            _ => None,
        }
    }
}

impl Bindings for ExamineBindings<'_> {
    fn meter(&self, _element_id: u32) -> Option<ac_ui::binding::MeterValue> {
        None
    }

    fn text(&self, element_id: u32) -> Option<String> {
        let view = self.view?;
        match element_id {
            ex::TITLE => Some(view.displayed_title()),
            ex::ITEM_VALUE => view.value_text.clone(),
            ex::ITEM_BURDEN => view.burden_text.clone(),
            // §3.16.6: `None` until an appraisal with a creature block has
            // written it — the element keeps its authored text, as retail's
            // never-called `SetLevelValueText` leaves it.
            ex::CREATURE_VALUES => view.level_text.clone(),
            // The creature/character header: one Text where there is only a
            // name, the three-Text block for a character. Both Fields sit at the
            // same origin and the app shows one of them.
            //
            // §3.16 reads the CREATURE header's one Text from the display
            // name — `InqCreatureDisplayName(Int 2)`, §3.15.10's mapper with
            // `_` → space (item AP2); the CHARACTER header's three are
            // §3.16.5's own lines and share nothing with it.
            // [DERIVED — §3.16 does not state what the Text shows when the
            // profile carries no `Int 2` or the mapper has no row (written
            // empty, or left alone); §3.11's title is kept for that case]
            ex::CREATURE_NAME => Some(view.creature_name.clone().unwrap_or_else(|| view.title())),
            ex::CREATURE_FOOTER => view.allegiance_name.clone(),
            ex::CHARACTER_LINE1 => Some(view.identity.heritage.clone()),
            ex::CHARACTER_LINE2 => view.identity.title.clone(),
            ex::CHARACTER_LINE3 => view.identity.pk.map(str::to_string),
            _ => None,
        }
    }

    /// §3.14: the item body is the ONE place in this client whose text carries
    /// per-line colour indices.
    fn text_indexed(&self, element_id: u32) -> Option<Vec<TextSpan>> {
        let view = self.view?;
        (element_id == ex::ITEM_TEXT).then(|| view.body.clone())
    }

    fn text_in(&self, scope: Scope, element_id: u32) -> Option<String> {
        let row = self.row(scope)?;
        match element_id {
            ex::ROW_LABEL => Some(row.label.clone()),
            ex::ROW_VALUE => Some(row.value.clone()),
            _ => None,
        }
    }

    /// §3.16's rows carry the same colour index as everything else, and the
    /// value column is the one that shows it (`widgets.md` §4.6).
    fn text_indexed_in(&self, scope: Scope, element_id: u32) -> Option<Vec<TextSpan>> {
        let row = self.row(scope)?;
        (element_id == ex::ROW_VALUE).then(|| vec![TextSpan::new(row.value.clone(), row.colour)])
    }

    fn rows(&self, _element_id: u32) -> Vec<String> {
        Vec::new()
    }
}

/// §3.12's panel switch: the elements a panel's `Show` touches, and nothing else.
/// The three sibling bodies are alternatives (exactly one shown), and inside the
/// shared creature/character body `CreatureExamineUI::Show` / `CharExamineUI::Show`
/// reveal **their own header** — `0x1000014D` or `0x1000014F`, the one-byte
/// `+0x78`/`+0x7C` split — and the two are mutually exclusive (§3.16.3).
///
/// The right-hand column — the "Character"/"Level" labels `0x1000014A`/`0x1000014B`
/// and the level Text `0x1000014C` — is NOT here: both layouts author it as a direct
/// child of the body, a sibling of the two headers, and no `Show` touches it, so it
/// keeps its authored state for a creature exactly as for a character (item DG1:
/// a creature-only hide here was the missing monster level; retail's Young
/// Banderling shows `Character / Level / 8`).
pub fn examine_body_toggles(panel: ExaminePanel) -> [(u32, bool); 5] {
    let body = match panel {
        ExaminePanel::Item => ex::ITEM_BODY,
        ExaminePanel::Creature | ExaminePanel::Character => ex::CREATURE_BODY,
    };
    [
        (ex::ITEM_BODY, body == ex::ITEM_BODY),
        (ex::CREATURE_BODY, body == ex::CREATURE_BODY),
        (ex::SPELL_BODY, body == ex::SPELL_BODY),
        (ex::CREATURE_HEADER_ONE, panel == ExaminePanel::Creature),
        (ex::CREATURE_HEADER_THREE, panel == ExaminePanel::Character),
    ]
}

/// `gmExaminationUI::ExamineSpell`'s switch (`types/appraisal.md` §3.17, §3.12): the spell
/// body `0x10000153` shown, the item and creature bodies hidden. The spell sub-UI's `Show`
/// reveals its base Field and nothing else (§3.12), so neither creature header is touched.
pub fn show_spell_body(ui: &mut ac_ui::tree::UiManager) {
    for (id, on) in [
        (ex::ITEM_BODY, false),
        (ex::CREATURE_BODY, false),
        (ex::SPELL_BODY, true),
    ] {
        if let Some(i) = ui.get_element(id) {
            ui.set_visible(i, on);
        }
    }
}

/// Apply [`examine_body_toggles`] to the gameplay tree — what `App` runs on every
/// `0x00C9`, and what `parity examine-rows` `[H]` runs over the real tree.
pub fn show_examine_body(ui: &mut ac_ui::tree::UiManager, panel: ExaminePanel) {
    for (id, on) in examine_body_toggles(panel) {
        if let Some(i) = ui.get_element(id) {
            ui.set_visible(i, on);
        }
    }
}

// ---- the request pairing and the two triggers (`ui/panels.md` §6.25.4–§6.25.8) ----

/// `gmExaminationUI`'s two request fields — `awaiting_appraisal_ID` (+0x614) and
/// `current_appraisal_ID` (+0x618), `ui/panels.md` §6.25.5. Zero is "none" in
/// both, as in retail. This is the whole of the state the examine exchange keeps
/// (`types/appraisal.md` §3.2.1); the pixels the window shows are the app's
/// [`ExamineView`], which a re-examine does NOT drop — only `current` goes.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ExamineRequests {
    pub awaiting: u32,
    pub current: u32,
}

/// What one `gmExaminationUI::RecvNotice_ExamineObject(id)` asks of the caller:
/// raise the busy count (only when nothing was outstanding) and send a fresh
/// `0x00C8 IdentifyObject` for `object`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ExamineSend {
    pub raise_busy: bool,
    pub object: u32,
}

/// What `gmExaminationUI::ExamineSpell`'s cancel asks of the caller (§3.17.1 step 1).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SpellCancel {
    /// `awaiting` was non-zero — `DecrementBusyCount`.
    pub awaited: bool,
    /// `awaiting` or `current` was non-zero — `Event_Appraise(0)`.
    pub send: bool,
}

/// Which arm of `gmExaminationUI::SetAppraiseInfo`'s drop rule a `0x00C9` takes
/// (`types/appraisal.md` §3.11, `ui/panels.md` §6.25.5).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AnswerArm {
    /// Neither `awaiting` nor `current` — ignored outright.
    Dropped,
    /// Matches `current` only (the poll's own answers): refill, never show.
    Refill,
    /// Answers `awaiting`: `awaiting` cleared, the busy count dropped, refill,
    /// and the one `SetVisible(true)` — the only thing that shows the window.
    RefillAndShow,
}

impl ExamineRequests {
    /// `gmExaminationUI::RecvNotice_ExamineObject(id)` @0xAB7B0 — §6.25.5's four
    /// steps in order: (1) busy count raised iff `awaiting` was 0; (2)
    /// `awaiting = id`; (3) `Event_Appraise(id)` → a fresh `0x00C8`, every time —
    /// a repeat is re-sent, never swallowed; (4) `current = 0`.
    pub fn examine(&mut self, id: u32) -> ExamineSend {
        let raise_busy = self.awaiting == 0;
        self.awaiting = id;
        self.current = 0;
        ExamineSend {
            raise_busy,
            object: id,
        }
    }

    /// `SetAppraiseInfo`'s drop rule. It accepts a response only when the id
    /// matches `awaiting` or `current`; the show flag is set on the `awaiting`
    /// arm alone, which also clears `awaiting` and drops the busy count
    /// (`types/appraisal.md` §3.11). Either accepting arm leaves the answered id
    /// as the currently displayed one — `current`, which is what the name means.
    pub fn answer(&mut self, id: u32) -> AnswerArm {
        if id == self.awaiting {
            self.awaiting = 0;
            self.current = id;
            AnswerArm::RefillAndShow
        } else if id == self.current {
            AnswerArm::Refill
        } else {
            AnswerArm::Dropped
        }
    }

    /// `gmExaminationUI::ExamineSpell` step 1 (`types/appraisal.md` §3.17.1, §3.2.3): the
    /// awaited and the displayed object both cleared. The caller drops the busy count when
    /// one was awaited, and sends `0x00C8 {object 0}` only when one was awaited **or**
    /// displayed — with both already 0, no cancel is sent.
    pub fn examine_spell(&mut self) -> SpellCancel {
        let cancel = SpellCancel {
            awaited: self.awaiting != 0,
            send: self.awaiting != 0 || self.current != 0,
        };
        self.awaiting = 0;
        self.current = 0;
        cancel
    }

    /// The outstanding request, for the log and the probes.
    pub fn awaiting(&self) -> Option<u32> {
        (self.awaiting != 0).then_some(self.awaiting)
    }
}

/// `gmExaminationUI::UseTime`'s 0.75 s re-assess poll (`types/appraisal.md` §3.2.2):
/// the interval it adds to `Timer::cur_time` after each re-send. [CONFIRMED — §3.2.2's
/// `[A7]` reads the double out of both images.]
pub const POLL_INTERVAL: f64 = 0.75;

/// The inputs `gmExaminationUI::UseTime` tests (§3.2.2). `window` is the panel's own
/// `IsVisible()`; `current` is `current_appraisal_ID` — the poll re-sends for the
/// displayed object, and `ui/panels.md` §6.25.5 says it falls silent while a
/// re-examine has zeroed it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PollInputs {
    pub window: bool,
    pub now: f64,
    pub next_update: f64,
    pub noncombat: bool,
    pub panel: Option<ExaminePanel>,
    pub current: u32,
}

/// §3.2.2's four gates, all of them: visible, `next_update` passed, the combat mode not
/// `NONCOMBAT_COMBAT_MODE`, the creature or character panel active — plus a displayed
/// object (§6.25.5; §3.2.3 makes `0x00C8 {0}` the cancel path's alone, so the poll
/// never sends it). `Some(object)` = re-send `0x00C8` for it and set
/// `next_update = now + POLL_INTERVAL`; the poll touches neither the busy count nor
/// `awaiting` (§3.2.1 is `RecvNotice_ExamineObject`'s alone), so its answer takes
/// §3.11's `current` arm — a refill that never shows the window.
pub fn poll(p: PollInputs) -> Option<u32> {
    let panel = matches!(
        p.panel,
        Some(ExaminePanel::Creature | ExaminePanel::Character)
    );
    // [DERIVED — `current == 0` is tested with the four gates, so a silent tick leaves
    // `next_update` alone; §6.25.5 says only that the poll falls silent (item AS1).]
    (p.window && p.now >= p.next_update && !p.noncombat && panel && p.current != 0)
        .then_some(p.current)
}

/// The two arms of `ClientUISystem::OnAction`'s `SelectionExamine` case
/// (§6.25.4). Both report the action handled.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyArm {
    /// `SetVisible(false)` on the window, and nothing else.
    Close,
    /// `ClientUISystem::ExamineObject(selectedID)` — `selectedID` may be 0.
    Examine,
}

/// §6.25.4 steps 2–3: `window` is the element `0x100005F7`'s own visible bit
/// (`framework.md` §3.16.4, not the ancestor walk), or `None` when no such
/// element exists. **Nothing else is an input** — no selection, no `awaiting`,
/// no `current`: the close tests the window and nothing else.
pub fn key_arm(window: Option<bool>) -> KeyArm {
    match window {
        Some(true) => KeyArm::Close,
        _ => KeyArm::Examine,
    }
}

/// `ClientUISystem::ExamineObject(id)` @0x164A10 — a forwarder (§6.25.5): a
/// non-zero id is `CM_Examine::SendNotice_ExamineObject(id)`, zero is
/// `SetTargetMode(TARGET_MODE_EXAMINE)`. It touches no window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExamineObjectArm {
    Notice(u32),
    TargetMode,
}

pub fn examine_object_arm(id: u32) -> ExamineObjectArm {
    match id {
        0 => ExamineObjectArm::TargetMode,
        id => ExamineObjectArm::Notice(id),
    }
}

/// What `gmExaminationUI::RecvNotice_SelectionChanged` does with one selection change
/// (§6.25.2) — the subscriber that makes an OPEN examine window follow the selection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SelChange {
    /// One of the two gates refused: the window is closed, or the panel's own
    /// re-entrancy guard is down.
    Nothing,
    /// `selectedID != 0` → `ClientUISystem::ExamineObject(selectedID)`, the ordinary
    /// §3.2.1 path — so a right-click that CHANGES the selection with the window open
    /// appraises twice, this one and the wrapper's own (§6.24.5's closing note).
    Examine(u32),
    /// The selection was CLEARED → `SetVisible(false)` on the panel root.
    Close,
}

/// §6.25.2's two gates, then its two arms, in body order. `window_open` is the panel's own
/// `UIElement::IsVisible()` (the real ancestor walk); `guard` is
/// `m_examineNewlySelectedItem`, §6.25.3's **re-entrancy guard and not a preference** —
/// down only while the spell panel makes its own selection.
pub fn selection_changed_arm(window_open: bool, guard: bool, now: u32) -> SelChange {
    if !window_open || !guard {
        return SelChange::Nothing;
    }
    match now {
        0 => SelChange::Close,
        id => SelChange::Examine(id),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ac_proto::wire::PString;
    use appraise::NoEnv;

    fn profile(strings: &[(u32, &str)], creature: bool) -> Box<AppraisalProfile> {
        let mut p = AppraisalProfile {
            // A SUCCESSFUL appraisal unless a test says otherwise (§3.16.6's
            // `success == 0` arm repaints every row).
            success: 1,
            ..AppraisalProfile::default()
        };
        for (id, s) in strings {
            p.props.strings.insert(*id, PString::new(s));
        }
        if creature {
            p.creature = Some(ac_object::appraisal::CreatureAppraisalProfile {
                header: 0,
                health: 90,
                max_health: 120,
                attributes: None,
                enchantments: None,
            });
        }
        Box::new(p)
    }

    fn view(p: Box<AppraisalProfile>) -> ExamineView {
        ExamineView::new(
            0x8000_0001,
            "Academy Cestus".into(),
            p,
            &NoEnv,
            true,
            true,
            Carried::default(),
        )
    }

    /// A creature block carrying every attribute and vital — the successful
    /// shape (`Packed_Attributes` set).
    fn creature_block(enchantments: Option<u32>) -> ac_object::appraisal::CreatureAppraisalProfile {
        ac_object::appraisal::CreatureAppraisalProfile {
            header: 0x8 | u32::from(enchantments.is_some()),
            health: 90,
            max_health: 120,
            attributes: Some(ac_object::appraisal::CreatureAttributes {
                strength: 100,
                endurance: 110,
                quickness: 120,
                coordination: 130,
                focus: 140,
                self_: 150,
                stamina: 60,
                mana: 70,
                max_stamina: 80,
                max_mana: 90,
            }),
            enchantments,
        }
    }

    /// §3.11: `PropertyString 52` wins; without it the object's own name does.
    #[test]
    fn the_title_is_string_52_then_the_objects_own_name() {
        let v = view(profile(&[(1, "Academy Cestus")], false));
        assert_eq!(v.title(), "Academy Cestus");
        let v = view(profile(
            &[(1, "Academy Cestus"), (52, "Superb Cestus")],
            false,
        ));
        assert_eq!(v.title(), "Superb Cestus");
    }

    /// §3.16.5 line 2's carryover, which is a retail defect reproduced on
    /// purpose: retail has one `CharExamineUI` behind the window and no code
    /// path clears `0x10000151`, so a profile that writes neither rung leaves
    /// the PREVIOUS examination's profession on screen. The other two lines do
    /// not do this, and the test says so in the same breath — line 1 is written
    /// empty rather than left stale.
    #[test]
    fn line_two_carries_over_and_line_one_does_not() {
        let barkeep = ExamineView::new(
            1,
            "x".into(),
            profile(&[(5, "Barkeeper")], true),
            &NoEnv,
            true,
            true,
            Carried::default(),
        );
        assert_eq!(barkeep.identity.title.as_deref(), Some("Barkeeper"));
        // A second examination with neither rung: the Text keeps the old value…
        let next = ExamineView::new(
            2,
            "y".into(),
            profile(&[], true),
            &NoEnv,
            true,
            true,
            barkeep.carried(),
        );
        assert_eq!(next.identity.title.as_deref(), Some("Barkeeper"));
        // …while line 1 goes BLANK, because its SetText is unconditional.
        assert_eq!(next.identity.heritage, "");
        // And with no carryover in hand there is simply nothing to draw.
        let fresh = ExamineView::new(
            3,
            "z".into(),
            profile(&[], true),
            &NoEnv,
            true,
            true,
            Carried::default(),
        );
        assert_eq!(fresh.identity.title, None);
    }

    /// §3.11's three-way panel law.
    #[test]
    fn the_panel_follows_the_creature_profile_and_the_two_character_keys() {
        assert_eq!(view(profile(&[], false)).panel(), ExaminePanel::Item);
        assert_eq!(view(profile(&[], true)).panel(), ExaminePanel::Creature);
        assert_eq!(
            view(profile(&[(5, "Human")], true)).panel(),
            ExaminePanel::Character
        );
    }

    /// The body is now the 27 builders' output, in §3.13's running order —
    /// `ShowUsage` (11) before `ShowDescription` (27), which is the opposite of
    /// the property-id order the placeholder used.
    #[test]
    fn the_body_is_the_builders_output_in_their_running_order() {
        let v = view(profile(
            &[
                (1, "Academy Cestus"),
                (16, "A cestus of the Academy."),
                (52, "Superb Cestus"),
                (14, "Wield to fight."),
            ],
            false,
        ));
        let text = v.body_text();
        let usage = text.find("Wield to fight.").expect("ShowUsage line");
        // `types/appraisal.md` §3.13.1 row 27 (A·R540): with `String 16` present the
        // description line's `<base>` is `String 52` when present, else `String 16` — so
        // this profile (16 AND 52) prints `Superb Cestus`, and `String 16`'s own text is
        // not printed at all.
        let desc = text.find("Superb Cestus").expect("ShowDescription line");
        assert!(
            !text.contains("A cestus of the Academy."),
            "String 52 replaces String 16 as the base:\n{text}"
        );
        assert!(usage < desc, "builder order, not id order:\n{text}");
        let b = ExamineBindings { view: Some(&v) };
        assert_eq!(b.text(ex::TITLE).as_deref(), Some("Superb Cestus"));
        assert!(b.text_indexed(ex::ITEM_TEXT).is_some());
        assert!(b.text(0x1234_5678).is_none());
    }

    /// §3.13: with the layout's own value/burden Texts present, those two lines
    /// go THERE and not into the body — and the body keeps every other line.
    #[test]
    fn value_and_burden_go_to_their_own_texts_when_the_layout_has_them() {
        let mut p = AppraisalProfile::default();
        p.props.ints.insert(19, 250);
        p.props.ints.insert(5, 45);
        let v = ExamineView::new(
            1,
            "x".into(),
            Box::new(p.clone()),
            &NoEnv,
            true,
            true,
            Carried::default(),
        );
        // §3.13.3.1 (A·R461): the docked Texts' own format — the burden number first.
        assert_eq!(v.value_text.as_deref(), Some("Value: 250"));
        assert_eq!(v.burden_text.as_deref(), Some("45 Burden Units"));
        assert!(!v.body_text().contains("Value:"), "{}", v.body_text());
        // The floaty window (no such Texts) puts the builders' two lines in the body.
        let v = ExamineView::new(
            1,
            "x".into(),
            Box::new(p),
            &NoEnv,
            false,
            false,
            Carried::default(),
        );
        assert!(v.value_text.is_none());
        assert!(v.body_text().starts_with("Value: 250\nBurden: 45"));
    }

    /// §4.5: the strings are Windows-ANSI. The right single quote (0x92) and the
    /// NBSP (0xA0) are two of the 21 high bytes the corpus carries, and UTF-8 would
    /// mangle both.
    #[test]
    fn appraisal_prose_is_decoded_as_cp1252_not_utf8() {
        let raw = PString(vec![b'I', b't', 0x92, b's', 0xA0, b'h', b'i', 0x85]);
        let mut p = AppraisalProfile::default();
        p.props.strings.insert(16, raw.clone());
        let v = view(Box::new(p));
        assert!(v.body_text().contains("It\u{2019}s\u{A0}hi\u{2026}"));
        // The same bytes are not valid UTF-8 at all, so a lossy decode loses them.
        assert!(std::str::from_utf8(&raw.0).is_err());
    }

    /// §3.16: the creature rows are the creature block's own numbers under
    /// §8.3's names, in §4.6's row order, and they reach the row template's two
    /// columns through a list SCOPE.
    #[test]
    fn the_creature_rows_are_two_column_info_region_rows() {
        let mut p = profile(&[], false);
        p.props.ints.insert(LEVEL_INT, 12);
        p.creature = Some(creature_block(None));
        let v = view(p);
        assert_eq!(v.level_text.as_deref(), Some("12"));
        let labels: Vec<&str> = v.stat_rows.iter().map(|r| r.label.as_str()).collect();
        assert_eq!(
            labels,
            [
                "Strength",
                "Endurance",
                "Coordination",
                "Quickness",
                "Focus",
                "Self",
                "Health",
                "Stamina",
                "Mana"
            ]
        );
        // §3.16.6's construction order is 1,2,4,3,5,6 — coordination before
        // quickness.
        assert_eq!(v.stat_rows[2].value, "130");
        assert_eq!(v.stat_rows[3].value, "120");
        // The health row alone carries the percentage on a success, and no
        // arm puts spaces around the slash.
        assert_eq!(v.stat_rows[6].value, "90/120 (75 %)");
        assert_eq!(v.stat_rows[7].value, "60/80");
        assert_eq!(v.stat_rows[8].value, "70/90");
        let b = ExamineBindings { view: Some(&v) };
        let sc = Scope {
            host: ex::CREATURE_LIST,
            index: 0,
            outer: 0,
        };
        assert_eq!(b.text_in(sc, ex::ROW_LABEL).as_deref(), Some("Strength"));
        assert_eq!(b.text_in(sc, ex::ROW_VALUE).as_deref(), Some("100"));
    }

    /// Board defect 38: the creature block's attribute rows take
    /// `types/appraisal.md` §3.14.1's **three**-way colour index, and the
    /// discriminator is the enchantment word's LOW half. An unenchanted
    /// attribute must land on 0 (the panel's own colour), not on 2 — which is
    /// the "lowered" red, and is what a client reading only the high half paints
    /// every attribute on an un-buffed character.
    #[test]
    fn an_unenchanted_attribute_is_not_painted_lowered() {
        let mut p = profile(&[], false);
        // Strength (bit 1) raised, Endurance (bit 2) lowered, the rest untouched.
        // Max health (bit 0x40) is raised too, and its three "current" twins have
        // no bit at all.
        p.creature = Some(creature_block(Some(0x0041_0043)));
        let v = view(p);
        let by: Vec<(&str, u32)> = v
            .stat_rows
            .iter()
            .map(|r| (r.label.as_str(), r.colour))
            .collect();
        assert_eq!(
            by,
            [
                ("Strength", appraise::colour::HIGH),
                ("Endurance", appraise::colour::LOW),
                ("Coordination", appraise::colour::NONE),
                ("Quickness", appraise::colour::NONE),
                ("Focus", appraise::colour::NONE),
                ("Self", appraise::colour::NONE),
                ("Health", appraise::colour::HIGH),
                ("Stamina", appraise::colour::NONE),
                ("Mana", appraise::colour::NONE),
            ]
        );
        // A profile with no enchantment word at all is entirely uncoloured.
        let mut q = profile(&[], false);
        q.creature = Some(ac_object::appraisal::CreatureAppraisalProfile {
            header: 0,
            health: 1,
            max_health: 1,
            attributes: None,
            enchantments: None,
        });
        assert!(view(q)
            .stat_rows
            .iter()
            .all(|r| r.colour == appraise::colour::NONE));
    }

    /// §3.12 / item DG1: a panel switch toggles the three bodies and the two
    /// headers only — the "Character"/"Level" column is a body child that no `Show`
    /// touches, so a creature shows its level exactly as a character does.
    #[test]
    fn the_panel_switch_never_touches_the_level_column() {
        use ac_object::appraisal::ExaminePanel as P;
        let column = [
            ex::CREATURE_LABEL_CHARACTER,
            ex::CREATURE_LABEL_LEVEL,
            ex::CREATURE_VALUES,
        ];
        for panel in [P::Item, P::Creature, P::Character] {
            let t = examine_body_toggles(panel);
            assert!(!t.iter().any(|(e, _)| column.contains(e)), "{panel:?}");
            assert_eq!(
                t.iter()
                    .filter(|(e, on)| ex::BODIES.contains(e) && *on)
                    .count(),
                1
            );
        }
        let on = |p, e| examine_body_toggles(p).iter().any(|&(x, v)| x == e && v);
        assert!(
            on(P::Creature, ex::CREATURE_HEADER_ONE) && !on(P::Creature, ex::CREATURE_HEADER_THREE)
        );
        assert!(
            on(P::Character, ex::CREATURE_HEADER_THREE)
                && !on(P::Character, ex::CREATURE_HEADER_ONE)
        );
    }

    /// §3.16.6 "what else the resisted path changes" 1: the level Text's two
    /// arms. With a creature block, `Int 25 < 1` (a missing one reads 0) is
    /// `???`; with NO creature block `SetLevelValueText` is never called and
    /// the Text keeps the previous appraisal's level — there is no reset.
    #[test]
    fn the_level_text_has_two_arms_and_no_reset() {
        let mut p = profile(&[], true);
        p.props.ints.insert(LEVEL_INT, 188);
        let first = view(p);
        assert_eq!(first.level_text.as_deref(), Some("188"));
        // A missing `Int 25` and a `0` both land on the `< 1` arm.
        assert_eq!(view(profile(&[], true)).level_text.as_deref(), Some("???"));
        let mut z = profile(&[], true);
        z.props.ints.insert(LEVEL_INT, 0);
        assert_eq!(view(z).level_text.as_deref(), Some("???"));
        // An ITEM after the character: the Text keeps 188.
        let item = ExamineView::new(
            2,
            "y".into(),
            profile(&[], false),
            &NoEnv,
            true,
            true,
            first.carried(),
        );
        assert_eq!(item.level_text.as_deref(), Some("188"));
        // …and so do the nine rows, untouched.
        assert_eq!(item.stat_rows, first.stat_rows);
        // Before anything has written it there is nothing to draw.
        assert_eq!(view(profile(&[], false)).level_text, None);
    }

    /// §3.16.6, the live witness (EX2): a RESISTED appraisal keeps every one of
    /// the nine rows — `???` by VALUE on the six attributes (the block is absent,
    /// so each reads 0), `100 %` on the health row (the only `bShowPercent`),
    /// `???` on stamina and mana (their pairs are zeroed away) — and paints all
    /// nine with colour index 3 before any enchantment bit is read.
    #[test]
    fn a_resisted_appraisal_keeps_all_nine_rows_as_retail_shows_them() {
        let mut p = profile(&[(5, "Female Penumbraen")], false);
        p.success = 0;
        p.creature = Some(ac_object::appraisal::CreatureAppraisalProfile {
            header: 0x1,
            health: 342,
            max_health: 342,
            attributes: None,
            // ACE sends the word as zero on a resist; the colour-3 arm has
            // already won, so even a SET bit here changes nothing.
            enchantments: Some(0x0001_0001),
        });
        let v = view(p);
        let rows: Vec<(&str, &str, u32)> = v
            .stat_rows
            .iter()
            .map(|r| (r.label.as_str(), r.value.as_str(), r.colour))
            .collect();
        let f = appraise::colour::FAILED;
        assert_eq!(
            rows,
            [
                ("Strength", "???", f),
                ("Endurance", "???", f),
                ("Coordination", "???", f),
                ("Quickness", "???", f),
                ("Focus", "???", f),
                ("Self", "???", f),
                ("Health", "100 %", f),
                ("Stamina", "???", f),
                ("Mana", "???", f),
            ]
        );
        // The same profile SUCCEEDING: the block is still absent, so the six
        // attributes and the two zeroed pairs stay `???` by value, the health
        // row takes the success+percent literal, and the colour law is the
        // enchantment word's again (max health raised → green).
        let mut q = profile(&[(5, "Female Penumbraen")], false);
        q.creature = Some(ac_object::appraisal::CreatureAppraisalProfile {
            header: 0x1,
            health: 342,
            max_health: 342,
            attributes: None,
            enchantments: Some(0x0040_0040),
        });
        let v = view(q);
        assert_eq!(v.stat_rows[0].value, "???");
        assert_eq!(v.stat_rows[0].colour, appraise::colour::NONE);
        assert_eq!(v.stat_rows[6].value, "342/342 (100 %)");
        assert_eq!(v.stat_rows[6].colour, appraise::colour::HIGH);
        assert_eq!(v.stat_rows[7].value, "???");
        assert_eq!(v.stat_rows[8].value, "???");
    }

    /// §3.16.6's rounding: `MulDiv(100, cur, max)` rounds half away from
    /// zero — 341/342 is `100 %`, only `cur == 0` is `0 %` (and that row is
    /// `???` before the division is reached).
    #[test]
    fn the_percentage_is_muldiv_not_truncation() {
        assert_eq!(mul_div(100, 341, 342), 100);
        assert_eq!(mul_div(100, 1, 200), 1); // 0.5 → 1
        assert_eq!(mul_div(100, 1, 201), 0); // 0.4975 → 0
        assert_eq!(mul_div(100, 90, 120), 75);
        let mut p = profile(&[], false);
        p.creature = Some(ac_object::appraisal::CreatureAppraisalProfile {
            header: 0,
            health: 341,
            max_health: 342,
            attributes: None,
            enchantments: None,
        });
        assert_eq!(view(p).stat_rows[6].value, "341/342 (100 %)");
        // Either half of a pair at zero is `???`, on a SUCCESS too.
        let mut z = profile(&[], false);
        z.creature = Some(ac_object::appraisal::CreatureAppraisalProfile {
            header: 0,
            health: 0,
            max_health: 342,
            attributes: None,
            enchantments: None,
        });
        assert_eq!(view(z).stat_rows[6].value, "???");
    }

    /// §3.16.6's construction order and current ids are the character sheet's
    /// (`03-CANON.md`: `ATTRIBUTE_ROW_ORDER` / `VITAL_ROW_IDS`, `types/character.md`
    /// §3.7) — two spec sections, one row set; the labels here are the
    /// examination window's own.
    #[test]
    fn the_row_tables_agree_with_the_character_sheets() {
        assert_eq!(
            ATTRIBUTE_ROWS.map(|(id, _)| id),
            ac_character::sheet::ATTRIBUTE_ROW_ORDER
        );
        assert_eq!(
            VITAL_ROWS.map(|(id, _, _)| id),
            ac_character::sheet::VITAL_ROW_IDS
        );
    }

    /// §3.16.6 rule 2: the `???` test is the VALUE, never the header flag — an
    /// attribute that really is 0 on a SUCCESSFUL appraisal with the block
    /// present reads `???` too.
    #[test]
    fn a_genuine_zero_attribute_reads_unknown_on_a_success() {
        let mut p = profile(&[], false);
        let mut c = creature_block(None);
        c.attributes.as_mut().expect("block").quickness = 0;
        p.creature = Some(c);
        let v = view(p);
        assert_eq!(v.stat_rows[3].label, "Quickness");
        assert_eq!(v.stat_rows[3].value, "???");
        assert_eq!(v.stat_rows[2].value, "130");
    }

    /// §4.16: `"%Rating: %d/%d"` really does begin with an invalid conversion,
    /// and the CRT emits the character that follows the `%` — so the row reads
    /// `Rating: a/b` with no stray percent sign.
    #[test]
    fn the_rating_rows_lose_their_invalid_conversion() {
        let mut p = AppraisalProfile {
            creature: Some(ac_object::appraisal::CreatureAppraisalProfile {
                header: 0,
                health: 1,
                max_health: 1,
                attributes: None,
                enchantments: None,
            }),
            ..Default::default()
        };
        p.props.ints.insert(307, 5);
        p.props.ints.insert(314, 7);
        let v = view(Box::new(p));
        let vals: Vec<&str> = v.misc_rows.iter().map(|r| r.value.as_str()).collect();
        assert!(vals.contains(&"Rating: 5/7"), "{vals:?}");
        assert!(!v.misc_rows.iter().any(|r| r.value.contains('%')));
        // Each rating row is preceded by a blank separator row, and a trailing
        // blank closes the block.
        assert!(v.misc_rows.first().is_some_and(|r| r.label.is_empty()));
        assert!(v.misc_rows.last().is_some_and(|r| r.label.is_empty()));
    }

    /// A window with nothing displayed binds nothing at all — the panel is not a
    /// second source of truth with a default of its own.
    #[test]
    fn an_empty_window_binds_nothing() {
        let b = ExamineBindings { view: None };
        assert!(b.text(ex::TITLE).is_none());
        assert!(b.text_indexed(ex::ITEM_TEXT).is_none());
        assert!(b
            .text_in(
                Scope {
                    host: ex::CREATURE_LIST,
                    index: 0,
                    outer: 0
                },
                ex::ROW_LABEL
            )
            .is_none());
    }
    /// §3.16.1's character rows, in the body's own program order — and the two
    /// traps in it: rows 2–5 are ALTERNATIVES (one name serving both roles
    /// gives the combined label, not a pair), and row 17 prints the literal
    /// `Has never died` when the count is below 1 rather than a 0.
    #[test]
    fn the_character_panel_builds_3_16_1s_rows() {
        let mut p = profile(&[], false);
        p.creature = Some(ac_object::appraisal::CreatureAppraisalProfile {
            header: 0,
            health: 1,
            max_health: 1,
            attributes: None,
            enchantments: None,
        });
        // `Int 261` alone makes it the CHARACTER panel (§3.11).
        p.props.ints.insert(261, 5);
        p.props.ints.insert(281, 3);
        p.props.ints.insert(288, 1);
        p.props.ints.insert(181, 1200);
        p.props.ints.insert(192, 310);
        p.props.ints.insert(43, 0);
        p.props.ints.insert(262, 42);
        p.props
            .strings
            .insert(10, PString(b"The Fellowship".to_vec()));
        let rows: Vec<(String, String)> = misc_rows(&p, &appraise::NoEnv)
            .into_iter()
            .map(|r| (r.label, r.value))
            .collect();
        assert_eq!(
            rows,
            vec![
                ("Society:".into(), "Eldrytch Web ~ Knight".into()),
                ("Fellowship:".into(), "The Fellowship".into()),
                ("Chess Rank:".into(), "1200".into()),
                ("Fishing Skill:".into(), "310".into()),
                ("Deaths:".into(), "Has never died".into()),
                ("Titles Earned:".into(), "42".into()),
                // §3.16.4: ONE emission site at the end of the body, reached
                // unconditionally — this character has no armour rows and
                // still gets the note.
                ("* = Unenchantable".into(), String::new()),
            ]
        );
        // §3.16.1 (A·R376): `String 47` is the allegiance-name Text, never a
        // row; with `Int 30` > 0 and different monarch / patron strings the
        // block emits the `Monarch:` / `Patron:` pair.
        p.props.ints.insert(30, 1);
        p.props.strings.insert(47, PString(b"Both".to_vec()));
        p.props.strings.insert(21, PString(b"Mon".to_vec()));
        p.props.strings.insert(35, PString(b"Pat".to_vec()));
        let labels: Vec<String> = misc_rows(&p, &appraise::NoEnv)
            .into_iter()
            .map(|r| r.label)
            .collect();
        assert!(!labels.contains(&"Monarch/Patron:".to_string()));
        assert!(labels.contains(&"Monarch:".to_string()));
        assert!(labels.contains(&"Patron:".to_string()));
    }

    /// §3.16.1 rows 2–5, the live witness (EX2): "one name serving both roles"
    /// is ONE `Monarch/Patron:` row — retail showed `Monarch/Patron: Grey
    /// Haven` for a character whose monarch is also the patron, and ours printed
    /// the `Monarch:` / `Patron:` pair. Different names keep the pair.
    #[test]
    fn one_name_serving_both_roles_is_one_monarch_patron_row() {
        let rows = |m: &str, pa: &str| -> Vec<(String, String)> {
            let mut p = profile(&[(5, "Female Penumbraen"), (21, m), (35, pa)], true);
            p.props.ints.insert(30, 1);
            misc_rows(&p, &appraise::NoEnv)
                .into_iter()
                .filter(|r| r.label.starts_with("Monarch") || r.label.starts_with("Patron"))
                .map(|r| (r.label, r.value))
                .collect()
        };
        assert_eq!(
            rows("Grey Haven", "Grey Haven"),
            [("Monarch/Patron:".to_string(), "Grey Haven".to_string())]
        );
        assert_eq!(
            rows("Grey Haven", "Someone Else"),
            [
                ("Monarch:".to_string(), "Grey Haven".to_string()),
                ("Patron:".to_string(), "Someone Else".to_string()),
            ]
        );
    }

    // ---- `ui/panels.md` §6.25.4–§6.25.8: the rows, through the decision code
    // the app's key, button, target-mode and 0x00C9 paths all call ----

    /// §6.25.4: the key with the window visible takes the CLOSE arm whatever the
    /// pairing holds and whatever is selected — `key_arm` is handed the window's
    /// own bit and nothing else, so no object can be compared. Hidden or absent →
    /// the examine arm.
    #[test]
    fn the_examine_key_closes_a_visible_window_comparing_no_object() {
        assert_eq!(key_arm(Some(true)), KeyArm::Close);
        assert_eq!(key_arm(Some(false)), KeyArm::Examine);
        assert_eq!(key_arm(None), KeyArm::Examine);
    }

    /// §6.25.5: a hidden-window examine sends a 0x00C8 and shows nothing; only
    /// the 0x00C9 answering `awaiting` shows the window; one matching only
    /// `current` (the poll's) refills without showing; one matching neither is
    /// dropped — so a server that never answers never opens the window.
    #[test]
    fn only_the_answer_to_awaiting_shows_the_window() {
        let mut r = ExamineRequests::default();
        assert_eq!(
            r.examine(0x8000_0001),
            ExamineSend {
                raise_busy: true,
                object: 0x8000_0001
            }
        );
        assert_eq!(
            r,
            ExamineRequests {
                awaiting: 0x8000_0001,
                current: 0
            }
        );
        assert_eq!(r.answer(0x8000_0002), AnswerArm::Dropped);
        assert_eq!(r.answer(0x8000_0001), AnswerArm::RefillAndShow);
        assert_eq!(
            r,
            ExamineRequests {
                awaiting: 0,
                current: 0x8000_0001
            }
        );
        assert_eq!(r.answer(0x8000_0001), AnswerArm::Refill);
    }

    /// §6.25.5 steps 1–4: a repeat (the button, a second right click) is a FRESH
    /// 0x00C8 — never swallowed while one is outstanding — the busy count rises
    /// on the first of a burst only, and `current` is cleared, so the old
    /// displayed id's answers are dropped until the new answer lands.
    #[test]
    fn a_repeat_re_sends_raises_busy_once_and_clears_current() {
        let mut r = ExamineRequests {
            awaiting: 0,
            current: 0x10,
        };
        assert!(r.examine(0x10).raise_busy);
        assert_eq!(r.current, 0);
        assert_eq!(
            r.examine(0x10),
            ExamineSend {
                raise_busy: false,
                object: 0x10
            }
        );
        assert!(!r.examine(0x20).raise_busy);
        assert_eq!(r.answer(0x10), AnswerArm::Dropped);
        assert_eq!(r.answer(0x20), AnswerArm::RefillAndShow);
    }

    /// §6.25.4/§6.25.5: the button with nothing selected, and the key's open arm
    /// with nothing selected, both reach `ExamineObject(0)` — examine target mode.
    #[test]
    fn examine_object_zero_is_examine_target_mode() {
        assert_eq!(examine_object_arm(0), ExamineObjectArm::TargetMode);
        assert_eq!(examine_object_arm(0x5), ExamineObjectArm::Notice(0x5));
    }

    /// A character profile carrying `Packed_ArmorLevels`.
    fn armoured(levels: [i32; 9]) -> AppraisalProfile {
        let mut p = AppraisalProfile {
            creature: Some(ac_object::appraisal::CreatureAppraisalProfile {
                header: 0,
                health: 1,
                max_health: 1,
                attributes: None,
                enchantments: None,
            }),
            armor_levels: Some(levels),
            ..Default::default()
        };
        // `Int 261` is one of §3.11's two character keys.
        p.props.ints.insert(261, 5);
        p
    }

    /// §3.16.4: nine `i32` in head, chest, groin, bicep, wrist, hand, thigh,
    /// shin, foot order, three per row — and the rows sit BEFORE the ratings in
    /// program order.
    ///
    /// **ONE blank separator, before the block.** §3.16.1's "the three `AL:`
    /// rows … each carry a blank separator row before them" was first read here
    /// as *per row*, and the panel drew them double-spaced; a live comparison caught it, and
    /// the retail shot measures the three labels at 768 / 788 / 808 with the
    /// note at 828 — four consecutive rows at the list's 20 px pitch. The
    /// leading blank is real: `Mana` is at 698, so `Head` is 70 px below it in
    /// retail and in ours, which is row 1 rather than row 0.
    #[test]
    fn the_three_armour_rows_are_consecutive_after_one_blank() {
        let p = armoured([1, 2, 3, 4, 5, 6, 7, 8, 9]);
        let rows: Vec<(String, String)> = misc_rows(&p, &appraise::NoEnv)
            .into_iter()
            .map(|r| (r.label, r.value))
            .collect();
        assert_eq!(
            rows,
            vec![
                (String::new(), String::new()),
                ("Head/Chest/Groin".into(), "AL: 1/2/3".into()),
                ("Bicep/Wrist/Hand".into(), "AL: 4/5/6".into()),
                ("Thigh/Shin/Foot".into(), "AL: 7/8/9".into()),
                ("* = Unenchantable".into(), String::new()),
            ]
        );
    }

    /// The rating block takes the same reading of the same sentence: one blank
    /// before it, the rows consecutive, and §3.16.1's trailing blank when it
    /// wrote anything — which is why the emptiness test comes first.
    #[test]
    fn the_rating_rows_are_consecutive_between_two_blanks() {
        let mut p = armoured([0, 0, 0, 0, 0, 0, 0, 0, 0]);
        p.armor_levels = None;
        for (id, v) in [(307u32, 5i32), (314, 6), (308, 7), (315, 8)] {
            p.props.ints.insert(id, v);
        }
        let rows: Vec<(String, String)> = misc_rows(&p, &appraise::NoEnv)
            .into_iter()
            .map(|r| (r.label, r.value))
            .collect();
        let blank = (String::new(), String::new());
        assert_eq!(rows[0], blank);
        assert_eq!(rows[1], ("Dmg/CritDmg".into(), "Rating: 5/6".into()));
        assert_eq!(rows[2], ("Dmg/CritDmg".into(), "Resist: 7/8".into()));
        assert_eq!(rows[3], blank);
    }

    /// The correction A·R70 made, and the one a client gets wrong: the star
    /// means **unenchantable** and rides as a **+9999 bias on the value**, so
    /// `10110` prints `*111` and not `10110`.
    #[test]
    fn an_unenchantable_component_prints_the_star_and_subtracts_the_bias() {
        assert_eq!(armour_level_text(111), "111");
        assert_eq!(armour_level_text(10110), "*111");
        // The sentinel itself is `>= 9999`, so a bare 9999 is an unenchantable
        // ZERO — the same signed test §3.15.11 makes on `Int 36`.
        assert_eq!(armour_level_text(9999), "*0");
        assert_eq!(armour_level_text(9998), "9998");
        assert_eq!(appraise::UNENCHANTABLE, 9999);
        let p = armoured([10110, 0, 0, 0, 0, 0, 0, 0, 0]);
        let values: Vec<String> = misc_rows(&p, &appraise::NoEnv)
            .into_iter()
            .map(|r| r.value)
            .collect();
        assert!(values.contains(&"AL: *111/0/0".to_string()), "{values:?}");
    }

    /// §3.16.4: the block is skipped when all nine are `<= 0` — which §3.3's
    /// writer makes the same thing as the block being absent. The note is NOT
    /// skipped with it.
    #[test]
    fn the_armour_block_is_skipped_when_every_level_is_zero() {
        for p in [armoured([0; 9]), armoured([-1; 9])] {
            let labels: Vec<String> = misc_rows(&p, &appraise::NoEnv)
                .into_iter()
                .map(|r| r.label)
                .collect();
            assert!(!labels.iter().any(|l| l.starts_with("Head/")), "{labels:?}");
            assert!(labels.contains(&"* = Unenchantable".to_string()));
        }
    }

    /// §3.16.4: the rows are the CHARACTER panel's alone — a monster gets
    /// none, and gets no note either.
    #[test]
    fn a_creature_panel_shows_no_armour_rows_and_no_note() {
        let mut p = armoured([100; 9]);
        p.props.ints.remove(&261);
        assert_eq!(p.panel(), ExaminePanel::Creature);
        let rows = misc_rows(&p, &appraise::NoEnv);
        assert!(rows.is_empty(), "{rows:?}");
    }
}

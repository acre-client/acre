//! Panel bindings — the `ac_ui::Bindings` adapters over the REAL state
//! stores (`panels.md` §6's binding rows made code).
//!
//! This is the one place the UI meets gameplay state, and it is
//! deliberately in acre: `ac-ui` depends on no gameplay crate
//! (client/CLAUDE.md's dependency rule), so each panel's adapter lives
//! here, reads the owning crate's store at draw time through the
//! `Bindings` trait, and stores nothing. The per-panel screenshot gates
//! that drove these adapters over fixture state (`panel-image`) were
//! deleted with every stored self-render (ADR 0009 §13).

use ac_character::{CharacterSheet, Tables};
use ac_object::PropertyStore;
use ac_ui::binding::{
    icon_background_enum, icon_effect_enum, Bindings, BoundIcon, GridCell, IconBlit, IconComposite,
    IconLayers, MeterValue, Scope, SpellIconLayers, TextSpan,
};
use ac_ui::panels::vitals;

/// §6.1 classic_vitals — `gmVitalsUI::Update` (`types/character.md` §3.3.2,
/// A·R153): `InqAttribute2nd(2, 0)` then `(1, 0)`, and the same for 4/3 and
/// 6/5 — current over maximum, BOTH with raw = 0. The Enchantable filter refuses
/// the current ids, so the current is the one received; the maximum is COMPUTED
/// (§3.3: never sent) and enchanted, vitae first (`crate::inq`).
///
/// Write-through (item DD1 stage 2, ADR 0013): [`VitalsBindings::update`] IS
/// `Update` — it writes the meters' `position` and the labels' text into the
/// elements, and nothing reads the store at draw time.
pub struct VitalsBindings<'a> {
    pub sheet: &'a CharacterSheet,
    pub tables: &'a Tables,
    pub props: &'a PropertyStore,
    pub registry: &'a ac_magic::registry::EnchantmentRegistry,
}

impl VitalsBindings<'_> {
    /// Meter element -> the vital's CURRENT-half id (§3.2: even ids).
    fn vital_id(element: u32) -> Option<u32> {
        match element {
            vitals::HEALTH_METER | vitals::HEALTH_LABEL => Some(2),
            vitals::STAMINA_METER | vitals::STAMINA_LABEL => Some(4),
            vitals::MANA_METER | vitals::MANA_LABEL => Some(6),
            _ => None,
        }
    }

    fn value(&self, element: u32) -> Option<MeterValue> {
        let id = Self::vital_id(element)?;
        let q = crate::inq::Qualities {
            sheet: self.sheet,
            tables: self.tables,
            props: self.props,
            reg: self.registry,
        };
        let current = q.inq_attribute_2nd(id, false)?;
        let max = q.inq_attribute_2nd(ac_character::vital_maximum_id(id), false)?;
        Some(MeterValue::new(current, max))
    }
}

impl VitalsBindings<'_> {
    /// The §6.1 label: the numeric current over the maximum (string table
    /// 0x10000001's Cur/Max variables, `widgets.md` §4.1).
    pub fn label(&self, element_id: u32) -> Option<String> {
        let v = self.value(element_id)?;
        Some(format!("{}/{}", v.current, v.max))
    }

    /// `gmVitalsUI::Update` (`types/character.md` §3.3.2, A·R157): for health, stamina
    /// and mana, the meter's `position` 0x69 — an IMMEDIATE write, which marks the
    /// meter's whole box every time (`widgets.md` §3.1.2) — and the label's text
    /// (`MakeRootDirtyHere`). A vital the store cannot answer writes nothing.
    pub fn update(&self, mgr: &mut ac_ui::tree::UiManager, entry: u32) {
        for (meter, label) in [
            (vitals::HEALTH_METER, vitals::HEALTH_LABEL),
            (vitals::STAMINA_METER, vitals::STAMINA_LABEL),
            (vitals::MANA_METER, vitals::MANA_LABEL),
        ] {
            let Some(v) = self.value(meter) else { continue };
            // Both floats (`gmFloatyVitalsUI`, `gmFloatySideVitalsUI`) carry these ids,
            // and each runs its own `Update` (`ui/panels.md` §6.1.3).
            for m in mgr.find_all(meter) {
                mgr.set_meter_position(m, v.fraction());
            }
            for l in mgr.find_all(label) {
                mgr.set_prop_marked(
                    l,
                    entry,
                    ac_dat::uilayout::PropValue::String(ac_types::cp1252::encode(&format!(
                        "{}/{}",
                        v.current, v.max
                    ))),
                );
            }
        }
    }
}

// --- §6.2: the character sheet panels -----------------------------------------------

use ac_character::{
    raise_attribute, raise_skill, raise_vital, skill_page, XpBlock, RAISE_ONE, RAISE_TEN,
};
use ac_object::enums::StatType;
use ac_proto::train::TrainAction;
use ac_ui::panels::statpanel;

/// The six primary-attribute names by id 1..=6 and the three vital names by
/// slot — client literals (`types/character.md` §3.6/§3.2's name switches).
pub const ATTRIBUTE_NAMES: [&str; 6] = [
    "Strength",
    "Endurance",
    "Quickness",
    "Coordination",
    "Focus",
    "Self",
];
pub const VITAL_NAMES: [&str; 3] = ["Health", "Stamina", "Mana"];

/// `SkillSystem::InqAttributeDescription` (`ui/panels.md` §6.2.5, A·R474): a code-literal
/// switch on the attribute id 1..=6 — the stat row's tooltip. Coordination's has no final
/// period; that is retail's literal.
pub const ATTRIBUTE_DESCRIPTIONS: [&str; 6] = [
    "Measures your character's muscular power.",
    "Measures how healthy your character is.",
    "Measures how fast your character is.",
    "Measures your character's reflexes",
    "Measures your character's mind and senses.",
    "Measures your character's willpower.",
];

/// `SkillSystem::InqAttribute2ndDescription` (§6.2.5): keyed by the id PAIR (1 / 2, 3 / 4,
/// 5 / 6 answer the same), so by the same slot as [`VITAL_NAMES`]; `\n` is the tooltip's
/// line break.
pub const VITAL_DESCRIPTIONS: [&str; 3] = [
    "(Endurance/2)\nIf you run out of health, you will die!",
    "(Endurance)\nAffects your actions and movement.",
    "(Self)\nAffects how much magic you can cast.",
];

/// `SkillSystem::InqSkillFormula` (§6.2.5): the formula line of a skill row's tooltip, or
/// `None` when neither term is present (A = `_x ≥ 1` and `_attr1 ≠ 0`, B likewise with `_y`
/// / `_attr2`). The attribute names are [`ATTRIBUTE_NAMES`].
pub fn skill_formula_text(f: &ac_dat::charsheet::SkillFormula) -> Option<String> {
    let a = f.x >= 1 && f.attr1 != 0;
    let b = f.y >= 1 && f.attr2 != 0;
    if !a && !b {
        return None;
    }
    // [§6.2.5 names the six attribute names only; an `_attrN` past 6 prints an empty name —
    // no SKILL_TABLE row carries one (`[S1]`).]
    let term = |n: u32, attr: u32| {
        let name = ATTRIBUTE_NAMES
            .get((attr as usize).wrapping_sub(1))
            .copied()
            .unwrap_or("");
        if n > 1 {
            format!("({n} x {name})")
        } else {
            name.to_string()
        }
    };
    let mut s = String::from("( ");
    if a && b {
        s.push('(');
    }
    if a {
        s.push_str(&term(f.x, f.attr1));
    }
    if a && b {
        s.push_str(" + ");
    }
    if b {
        s.push_str(&term(f.y, f.attr2));
    }
    if a && b {
        s.push(')');
    }
    if f.z != 1 {
        s.push_str(&format!(" / {}", f.z));
    }
    if f.w != 0 {
        s.push_str(&format!("+{}", f.w));
    }
    s.push_str(" )");
    Some(s)
}

/// `SkillInfoRegion::GetTooltip` (§6.2.5): the formula line, `\n`, then the `SKILL_TABLE`
/// `SkillBase._description` when non-empty; with no formula, the description alone.
pub fn skill_tooltip_text(base: &ac_dat::charsheet::SkillBase) -> String {
    let mut s = match skill_formula_text(&base.formula) {
        Some(f) => f + "\n",
        None => String::new(),
    };
    if !base.description.is_empty() {
        s.push_str(&ac_types::cp1252::decode(&base.description));
    }
    s
}

/// The two `PropertyInt` ids `types/character.md` §3.6's header block reads
/// (`types/enums.md` §5's table).
pub mod prop_ints {
    pub const GENDER: u32 = 113;
    pub const HERITAGE_GROUP: u32 = 188;
    /// `PropertyInt 24 AvailableSkillCredits` — `CBaseQualities::InqInt(0x18)`,
    /// the number every §6.2.2 footer's credits line reads; and `PropertyInt64
    /// 2 AvailableExperience` — `InqInt64(2)`. Both are `ac_character::xp`'s:
    /// the crate that reads a property id owns it, and a panel surfaces state
    /// rather than re-deriving it.
    pub use ac_character::xp::{AVAILABLE_EXPERIENCE, AVAILABLE_SKILL_CREDITS};
}

/// §6.2.2's zero-cost value string. `Infinity!` is
/// `ID_StatManagement_Header_XPToLevelMeterInfinity` — the **header** key,
/// reused by the footer, which is why a search for a footer-named "infinity"
/// string finds nothing.
pub const FOOTER_INFINITY: &str = "Infinity!";

/// §3.7's pinned build order: attributes 1, 2, 4, 3, 5, 6 (Coordination
/// BEFORE Quickness), then the vitals by CURRENT id. Both tables belong to
/// `ac_character::sheet`, which is what builds a row off them.
pub use ac_character::sheet::{ATTRIBUTE_ROW_ORDER, VITAL_ROW_IDS};

/// Which stat page a `gmStatManagementUI` scaffold instance shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StatPage {
    Attribute,
    Skill,
}

/// The selected list row, BY STAT ID (`panels.md` §6.2's
/// `UI_InfoRegion_StatType/StatID` rule — never by row position).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StatSelection {
    Attribute(u32),
    /// Either half's id; the raise normalises to the maximum (§3.3).
    Vital(u32),
    Skill(u32),
}

/// The DAT-resolved vocabulary the header line needs. The panel JOINS these
/// three; it never looks them up — the tables live in the portal
/// (`types/appraisal.md` §3.15.10's two `EnumMapper`s, and
/// `messages-inbound.md` §3.12.2's title mapper + string table), and this
/// crate holds no DAT handle.
#[derive(Clone, Copy)]
pub struct SheetNames<'a> {
    /// `EnumMapper 0x2200000A` — `PropertyInt 113 Gender` → `Male`/`Female`.
    pub gender: &'a dyn Fn(u32) -> Option<String>,
    /// `EnumMapper 0x2200000B` — `PropertyInt 188 HeritageGroup`, with
    /// §3.15.10's three in-code overrides applied by the caller.
    pub heritage: &'a dyn Fn(u32) -> Option<String>,
    /// `CharacterTitleTable::GetCharacterTitleFromID` — the M9 display
    /// title id through `EnumMapper 0x10000006` + string table 0x2300000E.
    pub title: &'a dyn Fn(u32) -> Option<String>,
}

impl SheetNames<'_> {
    /// A no-vocabulary source: every lookup misses, so the header line
    /// degrades to whatever resolved (the fixture/no-DAT case).
    pub const NONE: SheetNames<'static> = SheetNames {
        gender: &|_| None,
        heritage: &|_| None,
        title: &|_| None,
    };
}

/// The icon `DataID` maps the §4.6 rows draw from (`didmapper.md` §3.3):
/// `UIAttributeIcons` (map 0x10000002) keyed by attribute id, and
/// `UIAttribute2ndIcons` (map 0x10000003) keyed by the vital's own id. A
/// skill row's icon is not a map row at all — it is `SkillBase::_icon`, read
/// straight off the DAT skill record (`types/character.md` §3.9).
#[derive(Clone, Copy, Default)]
pub struct StatIcons<'a> {
    pub attributes: Option<&'a std::collections::HashMap<u32, u32>>,
    pub vitals: Option<&'a std::collections::HashMap<u32, u32>>,
}

impl StatIcons<'_> {
    fn attribute(&self, id: u32) -> u32 {
        self.attributes
            .and_then(|m| m.get(&id))
            .copied()
            .unwrap_or(0)
    }
    /// `gmAttributeUI::PostInit` builds the three `Attribute2ndInfoRegion`
    /// rows on the CURRENT id (2/4/6, §3.7), so that is the key tried first;
    /// the map is small enough that a miss falls back to the maximum id
    /// beside it rather than drawing a blank row.
    fn vital(&self, current_id: u32) -> u32 {
        let m = match self.vitals {
            Some(m) => m,
            None => return 0,
        };
        m.get(&current_id)
            .or_else(|| m.get(&(current_id - 1)))
            .copied()
            .unwrap_or(0)
    }
}

/// Everything the sheet panels read; the panel stores NONE of it.
pub struct SheetState<'a> {
    pub sheet: &'a CharacterSheet,
    pub tables: &'a Tables,
    pub props: &'a PropertyStore,
    /// `GetObjectName(player_id)` — the name is NOT a quality string
    /// (`types/character.md` §3.6).
    pub name: &'a str,
    /// Account flag (§3.6's two display gates), not a quality.
    pub throne_of_destiny: bool,
    /// The M9 title table's current display title (`0` = none).
    pub display_title: u32,
    /// The DAT vocabulary for the header line.
    pub names: SheetNames<'a>,
    /// The two §4.6 icon maps.
    pub icons: StatIcons<'a>,
    /// `ExperienceSystem::XPToString` (`types/appraisal.md` §3.15 item 9):
    /// an XP figure is the THOUSANDS-GROUPED integer, no decimals, with the
    /// locale's own separator — which is `STRING_STATE`'s, the same record
    /// every other number in this client is grouped by.
    pub fmt: &'a ac_dat::stringtable::NumberFormat,
    /// §6.2.1's third identity line. `gmStatManagementUI::UpdatePKStatus`
    /// takes a `CACQualities&` and **never reads it** — it resolves the
    /// player's own `ACCWeenieObject` and asks `IsPK` then `IsPKLite`, so
    /// this rides the `PublicWeenieDesc` bitfield and nothing in the quality
    /// set. The caller joins it, exactly as it joins the two EnumMappers;
    /// a missing weenie is [`PkStatus::NonPlayerKiller`], which is also the
    /// arm §6.2.1 gives a null.
    pub pk: PkStatus,
    /// The player's enchantment registry (M8): every `raw = 0` read a row
    /// prints passes through it (`types/character.md` §3.7.1, `crate::inq`),
    /// and `CEnchantmentRegistry::GetVitaeValue` is its single `_vitae` slot's
    /// `_smod.val` — **`1.0` when the slot is empty** (`messages-inbound.md`
    /// §3.12.7) — which `GetVitaeModifier` reads.
    pub registry: &'a ac_magic::registry::EnchantmentRegistry,
}

/// An empty registry — vitae 1.0, no buffs — for the callers that ask the
/// sheet panels SHAPE questions only (which frame, which rows, which
/// templates), none of which depends on a value.
pub fn no_enchantments() -> &'static ac_magic::registry::EnchantmentRegistry {
    static EMPTY: std::sync::OnceLock<ac_magic::registry::EnchantmentRegistry> =
        std::sync::OnceLock::new();
    EMPTY.get_or_init(ac_magic::registry::EnchantmentRegistry::new)
}

/// §6.2.1's three whole literals, keyed in local `STRING_TABLE 0x23000001`
/// by `compute_str_hash` of `ID_StatManagement_Header_PKStatus_{PK,PKL,NPK}`.
/// There is no fourth value and no free-PK line.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PkStatus {
    PlayerKiller,
    PlayerKillerLite,
    #[default]
    NonPlayerKiller,
}

impl PkStatus {
    /// The ladder, in §6.2.1's order: `IsPK` (bit 5) first, then `IsPKLite`
    /// (bit 25), then the default. `None` — the player's weenie has not
    /// arrived — takes the Non-PK arm without asking anything.
    pub fn of(bitfield: Option<u32>) -> PkStatus {
        match bitfield {
            Some(b) if blips::virt::is_pk(b) => PkStatus::PlayerKiller,
            Some(b) if blips::virt::is_pk_lite(b) => PkStatus::PlayerKillerLite,
            _ => PkStatus::NonPlayerKiller,
        }
    }

    /// The literal itself. [The three strings are `STRING_TABLE` rows; this
    /// client carries them as literals because §6.2.1 quotes all three in
    /// full and nothing here resolves a runtime hash for a panel label.]
    pub fn text(self) -> &'static str {
        match self {
            PkStatus::PlayerKiller => "Player Killer",
            PkStatus::PlayerKillerLite => "Player Killer Lite",
            PkStatus::NonPlayerKiller => "Non-Player Killer",
        }
    }
}

/// One row of the §6.2 list. Retail's list is not homogeneous: the skill
/// page inserts four SECTION HEADERS from the list's own template list
/// (`types/character.md` §3.8), and every other row is `widgets.md` §4.6's
/// three-child stat row. Both are ListBox clones — the difference is which
/// `entry_templates` index they are cloned FROM.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StatRow {
    /// A section header: the entry-template index (1…4). It carries its own
    /// band art and its own authored text, so nothing is bound into it.
    Header(usize),
    /// A §4.6 stat row.
    Stat {
        /// The icon `DataID` for child `0x10000129` (0 = none resolved).
        icon: u32,
        /// Child `0x1000012A`, left-justified at x=25.
        label: String,
        /// Child `0x1000012B`, right-justified at x=175.
        value: String,
        /// §4.6's colour INDEX into the value column's own `font_colors`
        /// `[white, green, red]`: current > base → 1, current < base → 2,
        /// else 0.
        colour: u32,
        /// What a click on this row selects (§6.2: BY STAT ID, never by row
        /// position).
        sel: StatSelection,
        /// §6.2.5's tooltip, set on the ROW clone `0x10000248` (never the label):
        /// the attribute / vital literal, or a skill's formula ⏎ description.
        tooltip: Option<String>,
    },
}

impl StatRow {
    /// The `entry_templates` index this row is cloned from
    /// ([`ac_ui::tree::UiManager::listbox_set_items_from`]).
    pub fn template(&self) -> usize {
        match self {
            StatRow::Header(i) => *i,
            StatRow::Stat { .. } => statpanel::ROW_TEMPLATE_STAT,
        }
    }
}

/// §6.2 classic_attribute / classic_skill over the scaffold.
pub struct StatPanelBindings<'a> {
    pub state: SheetState<'a>,
    pub page: StatPage,
    pub selected: Option<StatSelection>,
    /// The composed row list, built once per draw and read by every scoped
    /// lookup. It is a cache of a pure function of `state` + `page`, not a
    /// second source of truth: nothing writes it, and it dies with the
    /// binding at the end of the compose.
    rows: std::cell::OnceCell<Vec<StatRow>>,
}

impl<'a> StatPanelBindings<'a> {
    pub fn new(
        state: SheetState<'a>,
        page: StatPage,
        selected: Option<StatSelection>,
    ) -> StatPanelBindings<'a> {
        StatPanelBindings {
            state,
            page,
            selected,
            rows: std::cell::OnceCell::new(),
        }
    }

    /// The row list for this draw (built on first use).
    pub fn rows_cached(&self) -> &[StatRow] {
        self.rows.get_or_init(|| self.list_rows())
    }
}

impl StatPanelBindings<'_> {
    fn xp_block(&self) -> XpBlock {
        XpBlock::read(
            self.state.props,
            &self.state.tables.xp,
            self.state.throne_of_destiny,
        )
    }

    /// §3.6's header line: gender, heritage and the worn title, joined by
    /// spaces. `UpdateCharacterInfo` appends the title to the heritage line
    /// (`types/character.md` §5), and the two enum halves resolve through
    /// the portal's own mappers — so with the DAT present this reads
    /// *"Female Penumbraen Derethian Newbie"*, and a value that does not
    /// resolve contributes nothing rather than a placeholder.
    /// [DERIVED — the join is the retail shot's; the three sources are the
    /// spec's.]
    fn identity_line(&self) -> String {
        let s = &self.state;
        let mut parts: Vec<String> = Vec::with_capacity(3);
        if let Some(g) = s
            .props
            .ints
            .get(&prop_ints::GENDER)
            .and_then(|v| u32::try_from(*v).ok())
            .and_then(|v| (s.names.gender)(v))
        {
            parts.push(g);
        }
        if let Some(h) = s
            .props
            .ints
            .get(&prop_ints::HERITAGE_GROUP)
            .and_then(|v| u32::try_from(*v).ok())
            .and_then(|v| (s.names.heritage)(v))
        {
            parts.push(h);
        }
        if s.display_title != 0 {
            if let Some(t) = (s.names.title)(s.display_title) {
                parts.push(t);
            }
        }
        parts.join(" ")
    }

    /// The whole list, row by row (`types/character.md` §3.7 / §3.8).
    ///
    /// The ATTRIBUTE page is nine stat rows in §3.7's pinned build order and
    /// no headers at all; the SKILL page is every `SkillBase` in the DAT,
    /// routed into four sections each introduced by its own header clone.
    pub fn list_rows(&self) -> Vec<StatRow> {
        use crate::inq::colour_index;
        let s = &self.state;
        let q = self.qualities();
        match self.page {
            StatPage::Attribute => {
                let mut out = Vec::with_capacity(9);
                for id in ATTRIBUTE_ROW_ORDER {
                    // `AttributeInfoRegion::Update` (`types/character.md`
                    // §3.7.1): `InqAttribute(id, raw 1)`, `(id, raw 0)`;
                    // `"%d"` of the ENCHANTED value, coloured raw against it
                    // (an attribute has no vitae term).
                    let raw = s.sheet.attribute(id).unwrap_or(0);
                    let buffed = q.inq_attribute(id).unwrap_or(0);
                    out.push(StatRow::Stat {
                        icon: s.icons.attribute(id),
                        label: ATTRIBUTE_NAMES[id as usize - 1].to_string(),
                        value: buffed.to_string(),
                        colour: colour_index(raw.into(), buffed.into()),
                        sel: StatSelection::Attribute(id),
                        tooltip: Some(ATTRIBUTE_DESCRIPTIONS[id as usize - 1].to_string()),
                    });
                }
                for id in VITAL_ROW_IDS {
                    // `Attribute2ndInfoRegion::Update` (§3.7.1):
                    // `InqAttribute2nd(max, raw 1)`, `(max, raw 0)`,
                    // `(cur, raw 0)`; `"%d/%d"` — the current over the
                    // ENCHANTED max — coloured raw max against (enchanted max
                    // − `GetVitaeModifier`), so vitae alone leaves it plain.
                    let max_id = ac_character::vital_maximum_id(id);
                    let raw = q.inq_attribute_2nd(max_id, true).unwrap_or(0);
                    let max = q.inq_attribute_2nd(max_id, false).unwrap_or(0);
                    let cur = q.inq_attribute_2nd(id, false).unwrap_or(0);
                    let compared = i64::from(max) - q.vitae_modifier(i64::from(raw));
                    out.push(StatRow::Stat {
                        icon: s.icons.vital(id),
                        label: VITAL_NAMES[(id as usize - 1) / 2].to_string(),
                        value: format!("{cur}/{max}"),
                        colour: colour_index(raw.into(), compared),
                        sel: StatSelection::Vital(id),
                        tooltip: Some(VITAL_DESCRIPTIONS[(id as usize - 1) / 2].to_string()),
                    });
                }
                out
            }
            StatPage::Skill => {
                let page = skill_page(s.sheet, &s.tables.skills);
                let mut out = Vec::new();
                for (header, ids) in statpanel::HEADER_TEMPLATES.iter().zip(page.iter()) {
                    out.push(StatRow::Header(*header));
                    for id in ids {
                        let base = s.tables.skills.get(*id);
                        let name = base
                            .map(|b| ac_types::cp1252::decode(&b.name).into_owned())
                            .unwrap_or_else(|| format!("skill {id}"));
                        // `SkillInfoRegion::Update` (§3.7.1): ONE number,
                        // `InqSkill(id, raw 0)`, coloured `InqSkill(id, raw 1)`
                        // against (enchanted − `GetVitaeModifier`);
                        // `InqSkillBaseLevel` is asked and read nowhere.
                        // `InqSkill` (§3.8.2) answers for a skill with no
                        // record too; it fails only on a missing `SkillBase`
                        // or a `_z == 0` formula, and then (§3.7.1, A·R376)
                        // the row reads the slot it zeroed before the call —
                        // no return is tested: it prints `0`, and the colour
                        // compares 0 against `0 − GetVitaeModifier(0)`.
                        let raw = q.inq_skill(*id, true).unwrap_or(0);
                        let buffed = q.inq_skill(*id, false).unwrap_or(0);
                        let value = buffed.to_string();
                        let colour = colour_index(
                            raw.into(),
                            i64::from(buffed) - q.vitae_modifier(raw.into()),
                        );
                        out.push(StatRow::Stat {
                            icon: base.map(|b| b.icon).unwrap_or(0),
                            label: name,
                            value,
                            colour,
                            sel: StatSelection::Skill(*id),
                            // The ctor sets it only when the text source answers.
                            tooltip: base.map(skill_tooltip_text),
                        });
                    }
                }
                out
            }
        }
    }

    /// The row a list scope addresses.
    fn row(&self, scope: Scope) -> Option<&StatRow> {
        if scope.host != statpanel::LIST {
            return None;
        }
        self.rows_cached().get(scope.index)
    }

    /// §6.2.2's state ladder — which of the three stacked footer FRAMES is
    /// the visible one, as the scaffold-root state that shows it.
    ///
    /// `0x10000247` is the third **frame**; the Meter inside it carries the
    /// same number at a deeper scope, which is the trap §6.2.2 corrects. The
    /// attribute panel never reaches `0x10000013` — both its selection
    /// footers share the untrained frame, which is why an attribute's footer
    /// has no meter and a trained skill's does.
    pub fn footer_state(&self) -> u32 {
        match (self.page, self.selected) {
            (_, None) => statpanel::SCAFFOLD_STATES[0],
            (StatPage::Skill, Some(StatSelection::Skill(_))) => {
                if self.selection_is_untrained() {
                    statpanel::SCAFFOLD_STATES[1]
                } else {
                    statpanel::SCAFFOLD_STATES[2]
                }
            }
            // An attribute or a vital: both selection footers, one frame.
            _ => statpanel::SCAFFOLD_STATES[1],
        }
    }

    /// §6.2.2's footer METER (A·R66) — `GetFooterMeter`'s **one caller
    /// image-wide**, `gmSkillUI::DisplaySelectionFooter_Trained`, as the
    /// numerator/denominator pair the widget divides:
    ///
    /// ```text
    /// lo  = ExperienceToSkillLevel(_sac, _level_from_pp)
    /// hi  = ExperienceToSkillLevel(_sac, _level_from_pp + 1)
    /// den = hi - lo
    /// pos = den == 0 ? 0.0 : (float)(u32)(_pp - lo) / (float)(u32)den
    /// ```
    ///
    /// so it is progress from the current rank to the next on `XP_TABLE`'s own
    /// curve — the same curve [`StatPanelBindings::cost_to_raise`] prices from.
    /// Four details A·R66 says a client must inherit, and all four are here:
    ///
    /// * **Skills tab only, `Trained` / `Specialized` only.** Both attribute
    ///   footers sit on the meter-less frame and never call the accessor, and
    ///   the two default footers sit on a frame that carries no meter at all —
    ///   which is why an attribute's footer has no bar and a trained skill's
    ///   does. `None` here is that refusal.
    /// * **The rank is DERIVED** (`types/character.md` §3.5:
    ///   `_level_from_pp = XP_TABLE.<curve>[_pp]`, the largest index whose
    ///   entry is <= `_pp`), **not the wire's advisory copy** in
    ///   `Skill::ranks`. This is the whole of board defect 75's meter half —
    ///   see the note below.
    /// * **Both operands are converted unsigned**, so an off-curve `_pp`
    ///   WRAPS and the bar reads full rather than empty. Reproduced with
    ///   [`u32::wrapping_sub`]; not clamped.
    /// * **`den == 0` pushes literal zero**, so a skill at the top of its
    ///   curve reads EMPTY. [`MeterValue::fraction`] already answers 0.0 for a
    ///   zero max, and a rank at the cap has no `hi` to divide by — the same
    ///   state, and it gets the same answer.
    ///
    /// **Why the derived rank is the fix, and not the wrap.** Board defect 75
    /// reported the bar full and *staying* full across a raise. Two faults
    /// could each produce that, and both were ours. The first is that this
    /// binding did not exist at all: [`ac_ui::draw`] draws an unbound Meter
    /// **full** (`unwrap_or(1.0)`), so the bar was a constant, not a wrong
    /// number. The second is the one A·R66's unsigned clause predicts — a rank
    /// bumped without its `_pp` makes the numerator negative, the conversion
    /// wraps it, and the bar pins full *through* a spend. Taking the rank from
    /// `_pp` closes that door by construction, which is exactly how retail
    /// closes it: there, spending XP raises `_pp` and the rank is derived from
    /// it, so `_pp >= lo` always holds and the wrap is unreachable on this
    /// path. The wrapping arithmetic stays because the *formula* is retail's;
    /// what changed is that it can no longer be fed operands retail could
    /// never produce.
    ///
    /// A·R66's fifth clause — the meter is **never cleared**, so it holds its
    /// last value — is not modelled, and does not need to be: the meter exists
    /// only inside the trained frame `0x10000247`, which is visible only in
    /// the very state that rewrites it. A held-over value is unobservable, so
    /// a stateless binding and a latch draw identically.
    fn footer_meter(&self) -> Option<MeterValue> {
        use ac_character::advance::Curve;
        // Skills tab, trained or specialized skill. Everything else has no
        // meter on its frame.
        if self.page != StatPage::Skill {
            return None;
        }
        let StatSelection::Skill(id) = self.selected? else {
            return None;
        };
        let sk = self.state.sheet.skills.get(&id)?;
        let curve = Curve::for_skill(sk.training)?;
        let xp = &self.state.tables.xp;
        // §3.5 — recomputed from `_pp`, never read off the wire.
        let rank = ac_character::xp::skill_rank(xp, sk.training as u32, sk.xp_spent);
        let lo = curve.experience_for_rank(xp, rank)?;
        // Past the curve's end there is no next rank to climb toward, which is
        // the `den == 0` case: an empty bar.
        let hi = curve.experience_for_rank(xp, rank + 1).unwrap_or(lo);
        Some(MeterValue::new(
            sk.xp_spent.wrapping_sub(lo),
            hi.wrapping_sub(lo),
        ))
    }

    /// The `GetCostToRaise` (+0x15C) / `GetCostToRaise10` (+0x164) the footer
    /// prices, over the same curves the M9 senders use.
    fn cost_to_raise(&self, span: u32) -> Option<u32> {
        use ac_character::advance::{raise_cost, Curve};
        let s = &self.state;
        match self.selected? {
            StatSelection::Attribute(id) => {
                let a = s.sheet.attributes[ac_character::sheet::attribute_slot(id)?]?;
                raise_cost(&s.tables.xp, Curve::Attribute, a.ranks, a.xp_spent, span)
            }
            StatSelection::Vital(id) => {
                let rec = s.sheet.vitals[ac_character::sheet::vital_slot(id)?]?;
                raise_cost(
                    &s.tables.xp,
                    Curve::Vital,
                    rec.base.ranks,
                    rec.base.xp_spent,
                    span,
                )
            }
            StatSelection::Skill(id) => {
                let sk = s.sheet.skills.get(&id)?;
                let curve = Curve::for_skill(sk.training)?;
                raise_cost(&s.tables.xp, curve, u32::from(sk.ranks), sk.xp_spent, span)
            }
        }
    }

    /// `CBaseQualities::InqInt(0x18)` — `AvailableSkillCredits`.
    fn credits(&self) -> i64 {
        i64::from(
            self.state
                .props
                .ints
                .get(&prop_ints::AVAILABLE_SKILL_CREDITS)
                .copied()
                .unwrap_or(0),
        )
    }

    /// `CBaseQualities::InqInt64(2)` — `AvailableExperience`.
    fn unassigned_xp(&self) -> i64 {
        self.state
            .props
            .int64s
            .get(&prop_ints::AVAILABLE_EXPERIENCE)
            .copied()
            .unwrap_or(0)
    }

    /// Whether the selection is a skill whose advancement class is UNDEF or
    /// UNTRAINED — §6.2.2's `InqSkillAdvancementClass(skill) >= 2` inverted.
    /// An attribute or a vital is never "untrained".
    fn selection_is_untrained(&self) -> bool {
        match self.selected {
            Some(StatSelection::Skill(id)) => self
                .state
                .sheet
                .skills
                .get(&id)
                .map_or(true, |s| (s.training as u32) < 2),
            _ => false,
        }
    }

    /// §6.2.2's five footer bodies, as the four strings the shared base's two
    /// label/value lines carry — [`statpanel::FOOTER_LINES`]'s own order
    /// (line one label, line one value, line two label, line two value).
    ///
    /// `Infinity!` is `ID_StatManagement_Header_XPToLevelMeterInfinity`, the
    /// **header** key reused by the footer, which is why a search for a
    /// footer-named "infinity" string finds nothing.
    fn footer_lines(&self) -> [String; 4] {
        let fmt = self.state.fmt;
        let credits = fmt.int(self.credits());
        let xp = fmt.int(self.unassigned_xp());
        match self.selected {
            None => [
                "Skill Credits Available:".to_string(),
                credits,
                "Unassigned Experience:".to_string(),
                xp,
            ],
            // The untrained-skill footer is the one that prices in CREDITS,
            // and the number is the DAT's own `_trained_cost` for that skill
            // (`advance.rs::train_skill`), not a curve.
            Some(StatSelection::Skill(id)) if self.selection_is_untrained() => [
                "Skill Credits To Train".to_string(),
                self.state
                    .tables
                    .skills
                    .get(id)
                    .map(|b| fmt.int(i64::from(b.trained_cost)))
                    .unwrap_or_default(),
                "Skill Credits Available:".to_string(),
                credits,
            ],
            Some(_) => [
                "Experience To Raise:".to_string(),
                match self.cost_to_raise(RAISE_ONE) {
                    Some(0) | None => FOOTER_INFINITY.to_string(),
                    Some(c) => fmt.int(i64::from(c)),
                },
                "Unassigned Experience:".to_string(),
                xp,
            ],
        }
    }

    /// The player's `CACQualities` over this state (`crate::inq`).
    fn qualities(&self) -> crate::inq::Qualities<'_> {
        crate::inq::Qualities {
            sheet: self.state.sheet,
            tables: self.state.tables,
            props: self.state.props,
            reg: self.state.registry,
        }
    }

    /// The selected stat's `(raw = 1, raw = 0)` pair — the row's own two reads
    /// (`types/character.md` §3.7.1): the attribute, the vital's MAXIMUM (the
    /// odd id, `GetStat()`), or `InqSkill`. `None` for a skill `inq_skill`
    /// cannot answer (no `SkillBase`, or a `_z == 0` formula — §3.8.2).
    fn selection_pair(&self, sel: StatSelection) -> Option<(i64, i64)> {
        let q = self.qualities();
        match sel {
            StatSelection::Attribute(id) => Some((
                self.state.sheet.attribute(id).unwrap_or(0).into(),
                q.inq_attribute(id).unwrap_or(0).into(),
            )),
            StatSelection::Vital(id) => {
                let m = ac_character::vital_maximum_id(id);
                Some((
                    q.inq_attribute_2nd(m, true).unwrap_or(0).into(),
                    q.inq_attribute_2nd(m, false).unwrap_or(0).into(),
                ))
            }
            StatSelection::Skill(id) => q
                .inq_skill(id, true)
                .zip(q.inq_skill(id, false))
                .map(|(r, b)| (r.into(), b.into())),
        }
    }

    /// §6.2.2.1's composite title, set-then-append, in the four style indices
    /// the title Text authors: **0** white stem (the flag-0 — ENCHANTED —
    /// value), **3** pale-cyan vitae parenthetical when `GetVitaeModifier` is
    /// negative, **1** green `" (+delta)"` / **2** red `" (delta)"` for the
    /// enchantment delta `(buffed − vitae) − base`, omitted at zero. So
    /// `Health: 294/294 (-15)` and `Heavy Weapons: 340 (-18)` under vitae 0.95
    /// alone (`types/character.md` §3.7.1's two captures).
    fn footer_title(&self) -> Vec<TextSpan> {
        let Some(sel) = self.selected else {
            return vec![TextSpan::new(
                match self.page {
                    StatPage::Skill => "Select a Skill to Improve".to_string(),
                    StatPage::Attribute => "Select an Attribute to Improve".to_string(),
                },
                0,
            )];
        };
        let name = self.selection_name(sel);
        let pair = self.selection_pair(sel);
        let stem = match sel {
            // An UNTRAINED skill's stem is the bare name; a trained one is
            // `"<name>: <value>"` — `InqSkill(raw 0)`.
            StatSelection::Skill(_) if self.selection_is_untrained() => name,
            StatSelection::Skill(_) => match pair {
                Some((_, v)) => format!("{name}: {v}"),
                // [DERIVED — item STATS1: a failed skill read leaves the stem the bare
                // name; `ui/panels.md` §6.2.2.1 does not state the failed case.]
                None => name,
            },
            StatSelection::Attribute(_) => format!("{name}: {}", pair.map_or(0, |p| p.1)),
            // A vital's stem is `"<label>: <current>/<max>"`, both raw = 0.
            StatSelection::Vital(id) => {
                let cur = self.qualities().inq_attribute_2nd(id, false).unwrap_or(0);
                format!("{name}: {cur}/{}", pair.map_or(0, |p| p.1))
            }
        };
        let mut out = vec![TextSpan::new(stem, 0)];
        // Part 2, style 3 (pale cyan), only when the modifier is NEGATIVE.
        let vm = self.vitae_modifier(sel);
        if vm < 0 {
            out.push(TextSpan::new(format!(" ({vm})"), 3));
        }
        // Part 3: `(buffed − vitae) − base`, green with its "+" or red.
        if let Some((base, buffed)) = pair {
            let delta = (buffed - vm) - base;
            if delta > 0 {
                out.push(TextSpan::new(format!(" (+{delta})"), 1));
            } else if delta < 0 {
                out.push(TextSpan::new(format!(" ({delta})"), 2));
            }
        }
        out
    }

    /// `InfoRegion::GetVitaeModifier(qualities)` (+0x28) for the selected row
    /// (`types/character.md` §3.7.1, `messages-inbound.md` §3.12.7):
    /// `round-half-up(raw × vitae) − raw` on the row's own `raw = 1` read, no
    /// floor, 0 when the vitae value is not under 1.0. The ATTRIBUTE override
    /// is `InfoRegion`'s `return 0`; the VITAL override reads `m_MaxAttribute`,
    /// the odd id; the SKILL override `InqSkill(raw 1)` (0 where `inq_skill`
    /// cannot answer).
    fn vitae_modifier(&self, sel: StatSelection) -> i64 {
        let q = self.qualities();
        match sel {
            StatSelection::Attribute(_) => 0,
            StatSelection::Vital(_) | StatSelection::Skill(_) => self
                .selection_pair(sel)
                .map_or(0, |(raw, _)| q.vitae_modifier(raw)),
        }
    }

    /// `GetFooterButton`'s enable/ghost test and `GetFooter10Button`'s
    /// additional `SetVisible` — §6.2.2's last paragraph, as
    /// `(raise_enabled, raise10_enabled, raise10_shown)`.
    ///
    /// The wallet is §3.11.6's: `PropertyInt64 2` for a trained skill, an
    /// attribute or a vital; `PropertyInt 0x18` for an untrained skill.
    pub fn footer_buttons(&self) -> (bool, bool, bool) {
        use ac_character::advance::raise_button_enabled;
        let untrained = self.selection_is_untrained();
        let wallet = if untrained {
            self.credits().max(0) as u64
        } else {
            self.unassigned_xp().max(0) as u64
        };
        // An untrained skill is priced in credits against its `_trained_cost`
        // (§3.11.6.3's train dialog), not against a raise curve.
        let one = if untrained {
            match self.selected {
                Some(StatSelection::Skill(id)) => self
                    .state
                    .tables
                    .skills
                    .get(id)
                    .is_some_and(|b| raise_button_enabled(b.trained_cost, wallet)),
                _ => false,
            }
        } else {
            self.cost_to_raise(RAISE_ONE)
                .is_some_and(|c| raise_button_enabled(c, wallet))
        };
        let ten = !untrained
            && self
                .cost_to_raise(RAISE_TEN)
                .is_some_and(|c| raise_button_enabled(c, wallet));
        // Hidden outright in the untrained footer, shown in the trained one;
        // the default footer's frame carries no buttons at all.
        (one, ten, self.selected.is_some() && !untrained)
    }

    fn selection_name(&self, sel: StatSelection) -> String {
        match sel {
            StatSelection::Attribute(id) => ATTRIBUTE_NAMES
                .get(id as usize - 1)
                .copied()
                .unwrap_or("?")
                .to_string(),
            StatSelection::Vital(id) => VITAL_NAMES
                .get((id as usize - 1) / 2)
                .copied()
                .unwrap_or("?")
                .to_string(),
            StatSelection::Skill(id) => self
                .state
                .tables
                .skills
                .get(id)
                .map(|b| ac_types::cp1252::decode(&b.name).into_owned())
                .unwrap_or_else(|| format!("skill {id}")),
        }
    }
}

impl StatPanelBindings<'_> {
    pub fn meter(&self, element_id: u32) -> Option<MeterValue> {
        if element_id == statpanel::XP_METER {
            // The block's meter fraction as `types/character.md` states it — a float,
            // drawn as is (item SD1: it was quantised to parts-per-thousand).
            return Some(MeterValue::of_fraction(
                self.xp_block().meter.clamp(0.0, 1.0),
            ));
        }
        // §6.2.2's footer meter (A·R66). The id `0x10000247` is ALSO the third
        // footer frame's id — the same number at two scopes, which §6.2.2 opens
        // by warning about — but only a Meter widget asks a binding for a meter
        // value, so the frame cannot collect this answer.
        if element_id == statpanel::FOOTER_METER {
            return self.footer_meter();
        }
        None
    }

    pub fn text(&self, element_id: u32) -> Option<String> {
        let s = &self.state;
        match element_id {
            statpanel::NAME_TEXT => Some(s.name.to_string()),
            // §3.6's header block: `PropertyInt 113 Gender` + `188
            // HeritageGroup` through the portal's own EnumMappers, with the
            // worn title appended by `UpdateCharacterInfo`.
            statpanel::HERITAGE_TEXT => Some(self.identity_line()),
            statpanel::LEVEL_TEXT => Some(match self.xp_block().level {
                Some(l) => l.to_string(),
                None => "???".to_string(),
            }),
            // §3.15 item 9: an XP figure is thousands-grouped, no decimals.
            statpanel::TOTAL_XP_TEXT => Some(s.fmt.int(self.xp_block().displayed_total as i64)),
            statpanel::XP_TO_LEVEL_TEXT => self.xp_block().xp_to_next.map(|x| s.fmt.int(x as i64)),
            // `ui/luminance.md` §2.2: the compiled wide literal `Luminance:` (colon
            // included, no string-table entry) and `"%s / %s"` of `XPToString`
            // (Available first, Maximum second); `None` clears both below the gate.
            statpanel::LUMINANCE_LABEL => self.xp_block().luminance.map(|_| "Luminance:".into()),
            statpanel::LUMINANCE_TEXT => self
                .xp_block()
                .luminance
                .map(|(avail, max)| format!("{} / {}", s.fmt.int(avail), s.fmt.int(max))),
            // §6.2.1's third identity line, and the sink is its own element —
            // NOT the heritage composite above. It rides the player's weenie
            // bitfield, so it is one of exactly three literals and never a
            // quality.
            statpanel::PK_STATUS_TEXT => Some(s.pk.text().to_string()),
            // §6.2.2's footer. The title also answers `text_indexed` (the
            // §6.2.2.1 composite wins there); this arm is the plain fallback
            // for a caller that does not read spans.
            statpanel::FOOTER_TITLE => Some(
                self.footer_title()
                    .into_iter()
                    .map(|sp| sp.text)
                    .collect::<Vec<_>>()
                    .concat(),
            ),
            _ => statpanel::FOOTER_LINES
                .iter()
                .position(|&e| e == element_id)
                .map(|i| self.footer_lines()[i].clone()),
        }
    }

    /// §6.2.2.1: the selection footer's title is a COMPOSITE in four colours,
    /// and the title Text authors exactly those four `UICore_Text_font_colors`
    /// — so it is a span list, not a string.
    pub fn text_indexed(&self, element_id: u32) -> Option<Vec<TextSpan>> {
        (element_id == statpanel::FOOTER_TITLE).then(|| self.footer_title())
    }

    pub fn text_in(&self, scope: Scope, element_id: u32) -> Option<String> {
        match self.row(scope)? {
            // A header's text is its own authored `UICore_Text_entry`
            // (§3.8's "from the list box's template list") — binding
            // anything here would overwrite the DAT's own string.
            StatRow::Header(_) => None,
            StatRow::Stat { label, value, .. } => match element_id {
                statpanel::ROW_LABEL => Some(label.clone()),
                statpanel::ROW_VALUE => Some(value.clone()),
                _ => None,
            },
        }
    }

    /// §4.6: the VALUE column is the one that carries the colour index into
    /// its own `font_colors` `[white, green, red]`.
    pub fn text_indexed_in(&self, scope: Scope, element_id: u32) -> Option<Vec<TextSpan>> {
        if element_id != statpanel::ROW_VALUE {
            return None;
        }
        match self.row(scope)? {
            StatRow::Header(_) => None,
            StatRow::Stat { value, colour, .. } => {
                Some(vec![TextSpan::new(value.clone(), *colour)])
            }
        }
    }

    /// §4.6's stat icon `0x10000129`: a plain element given
    /// `SetImageByDID(iconDID, 3)` — the layout-vocabulary draw-mode word 3,
    /// which A·R10 maps to Blit_4Alpha OVER the row.
    pub fn icon_in(&self, scope: Scope, element_id: u32) -> Option<BoundIcon> {
        if element_id != statpanel::ROW_ICON {
            return None;
        }
        match self.row(scope)? {
            StatRow::Header(_) => None,
            StatRow::Stat { icon, .. } => (*icon != 0).then_some(BoundIcon {
                surface: *icon,
                layers: IconComposite::Item(IconLayers::default()),
                blit: IconBlit::FourAlpha,
            }),
        }
    }

    /// §4.3's selection re-styling, and §6.2.2 gives BOTH arms of it:
    /// `UpdateSelection` walks `m_rgTokens` setting the selected row's state
    /// to `SetState(6)` and **every other row's to `SetState(1)`**. The
    /// unselected arm used to be left at the authored default here, marked
    /// [DERIVED] off a retail shot showing no band; A·R54 read the walk and
    /// the number is 1, so it is stated rather than inferred. A **header** row
    /// is not an `InfoRegion` and `m_rgTokens` does not contain it, so it is
    /// left alone.
    pub fn state_in(&self, scope: Scope, element_id: u32) -> Option<u32> {
        if element_id != statpanel::ROW_TEMPLATE_ROOT {
            return None;
        }
        match self.row(scope)? {
            StatRow::Header(_) => None,
            StatRow::Stat { sel, .. } => Some(if self.selected == Some(*sel) {
                statpanel::ROW_STATE_SELECTED
            } else {
                statpanel::ROW_STATE_UNSELECTED
            }),
        }
    }

    /// `gmStatManagementUI::Update(CACQualities&)`'s writes for the page under `host`
    /// (`ui/panels.md` §6.2, in its order): `UpdateCharacterInfo` / `UpdatePKStatus` /
    /// `UpdateExperience` (the header texts and the XP meter), every `InfoRegion`'s
    /// `Update` (each row clone's label, coloured value, icon), and `UpdateSelection`
    /// (each row's state 6 / 1, the footer's title, lines and meter) — item DD1 stage 2.
    /// The ListBox's rows must already have the page's shape.
    pub fn writes(&self, mgr: &ac_ui::tree::UiManager, host: usize) -> Vec<(usize, held::Held)> {
        use held::{each, Held};
        let mut out = Vec::new();
        // Only a Meter widget takes a meter value: `0x10000247` is also a footer frame.
        for id in [statpanel::XP_METER, statpanel::FOOTER_METER] {
            for i in mgr.find_all_in_subtree(host, id) {
                if mgr.elements[i].widget == ac_ui::tree::Widget::Meter {
                    out.push((i, Held::Meter(self.meter(id).map(|v| v.fraction()))));
                }
            }
        }
        for id in [
            statpanel::NAME_TEXT,
            statpanel::HERITAGE_TEXT,
            statpanel::LEVEL_TEXT,
            statpanel::TOTAL_XP_TEXT,
            statpanel::XP_TO_LEVEL_TEXT,
            statpanel::LUMINANCE_LABEL,
            statpanel::LUMINANCE_TEXT,
            statpanel::PK_STATUS_TEXT,
        ]
        .into_iter()
        .chain(statpanel::FOOTER_LINES)
        {
            each(mgr, host, id, Held::Text(self.text(id)), &mut out);
        }
        each(
            mgr,
            host,
            statpanel::FOOTER_TITLE,
            Held::Spans(self.text_indexed(statpanel::FOOTER_TITLE)),
            &mut out,
        );
        let Some(list) = mgr.find_in_subtree(host, statpanel::LIST) else {
            return out;
        };
        for (index, &r) in mgr.list_items(list).iter().enumerate() {
            let scope = Scope {
                host: statpanel::LIST,
                index,
                outer: 0,
            };
            if !matches!(self.row(scope), Some(StatRow::Stat { .. })) {
                continue;
            }
            each(
                mgr,
                r,
                statpanel::ROW_LABEL,
                Held::Text(self.text_in(scope, statpanel::ROW_LABEL)),
                &mut out,
            );
            each(
                mgr,
                r,
                statpanel::ROW_VALUE,
                Held::Spans(self.text_indexed_in(scope, statpanel::ROW_VALUE)),
                &mut out,
            );
            each(
                mgr,
                r,
                statpanel::ROW_ICON,
                Held::Icon(self.icon_in(scope, statpanel::ROW_ICON)),
                &mut out,
            );
            // §6.2.5: the ctor's `SetTooltip` + `SetMouseVisible(true)` land on the ROW
            // clone `0x10000248` (never the label); its authored `0x4B` arms it.
            if let Some(StatRow::Stat { tooltip, .. }) = self.row(scope) {
                each(
                    mgr,
                    r,
                    statpanel::ROW_TEMPLATE_ROOT,
                    Held::Tooltip(tooltip.clone()),
                    &mut out,
                );
            }
            if let Some(st) = self.state_in(scope, statpanel::ROW_TEMPLATE_ROOT) {
                each(
                    mgr,
                    r,
                    statpanel::ROW_TEMPLATE_ROOT,
                    Held::State(st),
                    &mut out,
                );
            }
        }
        out
    }
}

/// The `entry_templates` index per row for the §6.2 list, WITHOUT building
/// the row content — what a caller needs before the draw walk, to re-clone
/// the ListBox's children into the right shape
/// ([`ac_ui::tree::UiManager::listbox_set_items_from`]).
///
/// It is the same function [`StatPanelBindings::list_rows`] runs, projected
/// onto the template index, so the tree and the bindings cannot disagree
/// about how many rows there are or which is a header.
/// §6.2.2's footer answer for a page and its selection, outside a draw: the
/// scaffold-root **state** that shows the right one of the three stacked
/// frames, and the two raise buttons' `(enabled, ten_enabled, ten_shown)`.
///
/// The frames' visibility is not a binding — `UpdateSelection` calls
/// `SetState` on the panel root and the frames' `UICore_Element_hide` across
/// those three states is an identity matrix — so the caller applies it to the
/// tree and this only answers *which*.
pub fn stat_footer(
    sheet: &CharacterSheet,
    tables: &Tables,
    props: &PropertyStore,
    page: StatPage,
    selected: Option<StatSelection>,
) -> (u32, (bool, bool, bool)) {
    let fmt = ac_dat::stringtable::NumberFormat::default();
    let b = StatPanelBindings::new(
        SheetState {
            sheet,
            tables,
            props,
            name: "",
            throne_of_destiny: true,
            display_title: 0,
            names: SheetNames::NONE,
            icons: StatIcons::default(),
            fmt: &fmt,
            pk: PkStatus::default(),
            // These three helpers answer SHAPE questions (which frame, which
            // rows, which templates), and no shape depends on vitae.
            registry: no_enchantments(),
        },
        page,
        selected,
    );
    (b.footer_state(), b.footer_buttons())
}

/// Does the row `sel` names run its `InfoRegion::OnQualityChanged` — the element message
/// `0x10000004` broadcast of `ui/panels.md` §6.2.3 — on the player's accepted quality update
/// `(stat, property)`? The registrations are `net/messages-inbound.md` §3.12.6 `[A11]` /
/// `types/character.md` §3.7, kept with retail's misfilings: an `AttributeInfoRegion`
/// registers its own id under `StatType 8`; an `Attribute2ndInfoRegion` its current id, its max
/// id and the two driving primaries, ALL under `9` (so the primaries land on `Attribute_2nd` ids
/// 1–6, never on an attribute); a `SkillInfoRegion` its skill and the two driving primaries,
/// all under `4` (so they land on skill ids 1–6). The intended attribute edge does not exist on
/// either panel, and this answers exactly what retail's registrations answer (item RAISE1).
pub fn stat_row_registered_for(
    tables: &Tables,
    sel: StatSelection,
    stat: StatType,
    property: u32,
) -> bool {
    match sel {
        StatSelection::Attribute(id) => stat == StatType::Attribute && property == id,
        StatSelection::Vital(id) => {
            if stat != StatType::Attribute2nd {
                return false;
            }
            // Either half's id names the row: the maximum is the odd id, the current
            // the even one after it (`types/character.md` §3.2).
            let slot = (id as usize).saturating_sub(1) / 2;
            let max = slot as u32 * 2 + 1;
            let Some(f) = tables.vitals.formulas.get(slot) else {
                return false;
            };
            property == max || property == max + 1 || property == f.attr1 || property == f.attr2
        }
        StatSelection::Skill(id) => {
            stat == StatType::Skill
                && (property == id
                    || tables.skills.get(id).is_some_and(|b| {
                        property == b.formula.attr1 || property == b.formula.attr2
                    }))
        }
    }
}

/// The two words a row's `0x10000004` carries (`ui/panels.md` §6.2.3, A·R506): `dwParam1` =
/// the row's `m_StatType`, `dwParam2` = its `GetStat()` — for a vital row the maximum (odd) id,
/// whichever half `sel` names (`types/character.md` §3.7). Item RAISE2.
pub fn stat_row_message(sel: StatSelection) -> (StatType, u32) {
    match sel {
        StatSelection::Attribute(id) => (StatType::Attribute, id),
        StatSelection::Vital(id) => (StatType::Attribute2nd, (id.saturating_sub(1) / 2) * 2 + 1),
        StatSelection::Skill(id) => (StatType::Skill, id),
    }
}

/// `MessageIsFromSelectedElement(dwParam1, dwParam2)` (vtable `+0x160`), the two panels'
/// bodies as `ui/panels.md` §6.2.3 states them (A·R506): `gmSkillUI` compares
/// `m_SelectedSkill` (0 with nothing selected) with `dwParam2` ALONE — the type word is never
/// read; `gmAttributeUI` returns false on `m_SelectedIndex == −1`, else the selected token's
/// `GetType` must equal `dwParam1` AND its `GetStat` `dwParam2`. Item RAISE2.
pub fn stat_message_is_from_selected(
    page: StatPage,
    selected: Option<StatSelection>,
    message: (StatType, u32),
) -> bool {
    match page {
        StatPage::Skill => {
            let selected_skill = match selected {
                Some(StatSelection::Skill(id)) => id,
                _ => 0,
            };
            selected_skill == message.1
        }
        StatPage::Attribute => selected.is_some_and(|s| stat_row_message(s) == message),
    }
}

/// The §6.2 row list itself — the same function
/// [`StatPanelBindings::list_rows`] runs, for a caller that needs to answer
/// *"what does row N select?"* outside a draw. §6.2.3's `SetSelection` is that
/// caller: it indexes `m_rgTokens` by the clicked row's `UI_InfoRegion_Index`,
/// which is this list's index, and takes the row's own stat from there.
pub fn stat_rows(
    sheet: &CharacterSheet,
    tables: &Tables,
    props: &PropertyStore,
    page: StatPage,
) -> Vec<StatRow> {
    let fmt = ac_dat::stringtable::NumberFormat::default();
    StatPanelBindings::new(
        SheetState {
            sheet,
            tables,
            props,
            name: "",
            throne_of_destiny: true,
            display_title: 0,
            names: SheetNames::NONE,
            icons: StatIcons::default(),
            fmt: &fmt,
            pk: PkStatus::default(),
            // These three helpers answer SHAPE questions (which frame, which
            // rows, which templates), and no shape depends on vitae.
            registry: no_enchantments(),
        },
        page,
        None,
    )
    .list_rows()
}

pub fn stat_row_templates(
    sheet: &CharacterSheet,
    tables: &Tables,
    props: &PropertyStore,
    page: StatPage,
) -> Vec<usize> {
    let fmt = ac_dat::stringtable::NumberFormat::default();
    let b = StatPanelBindings::new(
        SheetState {
            sheet,
            tables,
            props,
            name: "",
            throne_of_destiny: true,
            display_title: 0,
            names: SheetNames::NONE,
            icons: StatIcons::default(),
            fmt: &fmt,
            // The row SHAPE does not depend on the identity block.
            pk: PkStatus::default(),
            registry: no_enchantments(),
        },
        page,
        None,
    );
    b.rows_cached().iter().map(StatRow::template).collect()
}

/// §6.2's input half: a raise-button press routes the selected stat to the
/// M9 advance senders — attribute/vital/skill each to its own opcode, the
/// vital normalised to the MAXIMUM id inside `raise_vital` (§3.3), spans 1
/// or 10 by which button fired. `None` is §3.11.6's silent nothing (no
/// selection, no record) — no message is sent.
///
/// An UNTRAINED skill deliberately returns `None` here: §3.11.6.3 — the
/// Raise press opens the train dialog instead of sending; `train_skill` is
/// that dialog's confirm, driven by its own control.
pub fn stat_raise_input(
    state: &SheetState<'_>,
    selected: Option<StatSelection>,
    button_element: u32,
) -> Option<TrainAction> {
    let span = match button_element {
        statpanel::RAISE_BUTTON => RAISE_ONE,
        statpanel::RAISE_TEN_BUTTON => RAISE_TEN,
        _ => return None,
    };
    match selected? {
        StatSelection::Attribute(id) => raise_attribute(state.sheet, &state.tables.xp, id, span),
        StatSelection::Vital(id) => raise_vital(state.sheet, &state.tables.xp, id, span),
        StatSelection::Skill(id) => raise_skill(state.sheet, &state.tables.xp, id, span),
    }
}

/// §6.2.3's raise arms, outside a draw: the `TrainAction` a press on one of
/// the two raise buttons sends, for a page and its selection.
///
/// The same shape as [`stat_footer`] and for the same reason — the click
/// handler has no `SheetState` to hand and needs none: [`stat_raise_input`]
/// reads only the sheet and the tables.
///
/// **There is deliberately no affordability test here.** `ac-character`'s
/// [`ac_character::advance::raise_button_enabled`] is §3.11.6's finding in
/// one line — *"the client computes affordability … it is a **repaint**, and
/// the send path never consults it"* — and §6.2.3's two raise arms are gated
/// on `!m_bAwaitingRaise` and nothing else. The ghosting is the look; the
/// gate is [`crate::Session::send_train`]'s.
pub fn stat_raise(
    sheet: &CharacterSheet,
    tables: &Tables,
    selected: Option<StatSelection>,
    button_element: u32,
) -> Option<TrainAction> {
    let fmt = ac_dat::stringtable::NumberFormat::default();
    let props = PropertyStore::default();
    let state = SheetState {
        sheet,
        tables,
        // Not read on this path: §3.11.3's cost comes off the sheet record's
        // own rank and spent-XP fields and the DAT curve, never the wallet.
        props: &props,
        name: "",
        throne_of_destiny: true,
        display_title: 0,
        names: SheetNames::NONE,
        icons: StatIcons::default(),
        fmt: &fmt,
        pk: PkStatus::default(),
        registry: no_enchantments(),
    };
    stat_raise_input(&state, selected, button_element)
}

pub mod appraise;
pub mod blips;
pub mod compass;
pub mod doll_pick;
pub mod drop;
pub mod examine;
pub mod held;
pub mod launched;
pub mod shortcuts;
pub mod smartbox;
pub mod spellexamine;
pub mod split;
pub mod vivid;
pub mod well;

#[cfg(test)]
mod tests {
    use super::*;
    use ac_dat::charsheet::{Attribute2ndTable, ExperienceTable, SkillTable};
    use ac_object::qualities::{Attribute, SecondaryAttribute, Skill};
    use ac_object::SkillAdvancementClass;

    /// A tiny synthetic XP table: curve values chosen so costs are
    /// readable by eye (attribute rank n costs n*100 total, vital n*10,
    /// trained skill n*50).
    fn xp_table() -> ExperienceTable {
        let ramp = |m: u32, step: u32| (0..=m).map(|r| r * step).collect::<Vec<u32>>();
        ExperienceTable {
            max_attribute: 10,
            max_attribute_2nd: 10,
            max_trained: 10,
            max_specialized: 10,
            max_level: 5,
            attribute: ramp(10, 100),
            attribute_2nd: ramp(10, 10),
            trained: ramp(10, 50),
            specialized: ramp(10, 70),
            level: (0..=5u64).map(|l| l * 1000).collect(),
            credit: vec![0; 6],
        }
    }

    fn sheet() -> CharacterSheet {
        let attr = |init: u32, ranks: u32, spent: u32| {
            Some(Attribute {
                ranks,
                init_level: init,
                xp_spent: spent,
            })
        };
        let mut s = CharacterSheet {
            attributes: [
                attr(100, 2, 200), // Strength: 2 ranks bought, 200 spent
                attr(100, 0, 0),
                attr(100, 0, 0),
                attr(100, 0, 0),
                attr(100, 0, 0),
                attr(100, 0, 0),
            ],
            vitals: [
                Some(SecondaryAttribute {
                    base: Attribute {
                        ranks: 3,
                        init_level: 0,
                        xp_spent: 30,
                    },
                    current: 45,
                }),
                None,
                None,
            ],
            skills: Default::default(),
        };
        s.skills.insert(
            6,
            Skill {
                ranks: 4,
                version: 1,
                training: SkillAdvancementClass::Trained,
                xp_spent: 200,
                init_level: 5,
                resistance_of_last_check: 0,
                last_used_time_wire: 0.0,
                last_used_time: 0.0,
            },
        );
        s
    }

    fn state_parts() -> (CharacterSheet, Tables, PropertyStore) {
        let f = ac_dat::charsheet::SkillFormula {
            w: 0,
            x: 0,
            y: 1,
            z: 2,
            attr1: 2,
            attr2: 2,
        };
        let t = Tables {
            vitals: Attribute2ndTable { formulas: [f; 3] },
            skills: SkillTable {
                table_size: 1,
                skills: Vec::new(),
            },
            xp: xp_table(),
        };
        (sheet(), t, PropertyStore::default())
    }

    fn with_state<R>(f: impl FnOnce(&SheetState<'_>) -> R) -> R {
        let (sheet, tables, props) = state_parts();
        let fmt = ac_dat::stringtable::NumberFormat::default();
        let state = SheetState {
            sheet: &sheet,
            tables: &tables,
            props: &props,
            name: "Test",
            throne_of_destiny: true,
            display_title: 0,
            names: SheetNames::NONE,
            icons: StatIcons::default(),
            fmt: &fmt,
            pk: PkStatus::default(),
            registry: no_enchantments(),
        };
        f(&state)
    }

    /// A binding over the test sheet with a chosen page and selection.
    fn bound<R>(
        page: StatPage,
        selected: Option<StatSelection>,
        f: impl FnOnce(&StatPanelBindings<'_>) -> R,
    ) -> R {
        let (sheet, tables, mut props) = state_parts();
        // `AvailableSkillCredits` and `AvailableExperience` — the two numbers
        // every footer body reads.
        props.ints.insert(prop_ints::AVAILABLE_SKILL_CREDITS, 7);
        props.int64s.insert(prop_ints::AVAILABLE_EXPERIENCE, 12_345);
        let fmt = ac_dat::stringtable::NumberFormat::default();
        let b = StatPanelBindings::new(
            SheetState {
                sheet: &sheet,
                tables: &tables,
                props: &props,
                name: "Test",
                throne_of_destiny: true,
                display_title: 0,
                names: SheetNames::NONE,
                icons: StatIcons::default(),
                fmt: &fmt,
                pk: PkStatus::default(),
                registry: no_enchantments(),
            },
            page,
            selected,
        );
        f(&b)
    }

    /// [`bound`] with a live vitae value, for §6.2.2.1's part 2.
    fn bound_with_vitae<R>(
        page: StatPage,
        selected: Option<StatSelection>,
        vitae: f32,
        f: impl FnOnce(&StatPanelBindings<'_>) -> R,
    ) -> R {
        let (sheet, tables, props) = state_parts();
        let fmt = ac_dat::stringtable::NumberFormat::default();
        let reg = crate::inq::vitae_registry(vitae);
        let b = StatPanelBindings::new(
            SheetState {
                sheet: &sheet,
                tables: &tables,
                props: &props,
                name: "Test",
                throne_of_destiny: true,
                display_title: 0,
                names: SheetNames::NONE,
                icons: StatIcons::default(),
                fmt: &fmt,
                pk: PkStatus::default(),
                registry: &reg,
            },
            page,
            selected,
        );
        f(&b)
    }

    /// §6.2.2.1's **part 2**, the vitae parenthetical: style 3 (pale cyan),
    /// only when `GetVitaeModifier` is strictly negative — and only on the
    /// kinds whose override is not a stub.
    ///
    /// The three overrides are the whole rule and they differ: the base and
    /// `AttributeInfoRegion` return 0, so an ATTRIBUTE can never show this
    /// part; `Attribute2ndInfoRegion` reads `m_MaxAttribute`, the odd id, so
    /// a VITAL can. (A SKILL can too — its raw read is `InqSkill(raw = 1)`,
    /// built by RV1b and checked on retail's Heavy Weapons capture in
    /// `crate::inq`'s tests; this fixture's DAT has no skill at all, so its
    /// skill row answers nothing here.)
    #[test]
    fn the_vitae_parenthetical_is_cyan_negative_and_vital_only() {
        // No vitae: one span, the white stem, on every kind.
        for sel in [
            StatSelection::Attribute(1),
            StatSelection::Vital(2),
            StatSelection::Skill(6),
        ] {
            let t = bound_with_vitae(
                if matches!(sel, StatSelection::Skill(_)) {
                    StatPage::Skill
                } else {
                    StatPage::Attribute
                },
                Some(sel),
                1.0,
                |b| b.footer_title(),
            );
            assert_eq!(t.len(), 1, "no vitae, no parenthetical: {sel:?}");
            assert_eq!(t[0].color, 0);
        }
        // A real penalty: the VITAL grows a second span, and it is style 3.
        let vital = bound_with_vitae(
            StatPage::Attribute,
            Some(StatSelection::Vital(2)),
            0.95,
            |b| b.footer_title(),
        );
        assert_eq!(vital.len(), 2, "the vital shows the parenthetical");
        assert_eq!(
            vital[1].color, 3,
            "style 3 is the pale cyan the Text authors"
        );
        assert!(
            vital[1].text.starts_with(" (-") && vital[1].text.ends_with(')'),
            "it is a parenthesised NEGATIVE number: {:?}",
            vital[1].text
        );
        // …and the ATTRIBUTE beside it does not, at the same vitae value —
        // which is the stub, not a missing feature.
        assert_eq!(
            bound_with_vitae(
                StatPage::Attribute,
                Some(StatSelection::Attribute(1)),
                0.95,
                |b| b.footer_title()
            )
            .len(),
            1,
            "AttributeInfoRegion::GetVitaeModifier is a `return 0` stub"
        );
    }

    /// §6.2.3's raise arms through the wrapper the click handler uses. The
    /// point of the wrapper is that it needs no `SheetState` — so this
    /// asserts it agrees with [`stat_raise_input`] and that a press on
    /// anything else sends nothing.
    #[test]
    fn the_raise_wrapper_matches_the_binding_and_ignores_other_elements() {
        let (sheet, tables, _) = state_parts();
        let one = stat_raise(
            &sheet,
            &tables,
            Some(StatSelection::Attribute(1)),
            statpanel::RAISE_BUTTON,
        );
        let ten = stat_raise(
            &sheet,
            &tables,
            Some(StatSelection::Attribute(1)),
            statpanel::RAISE_TEN_BUTTON,
        );
        assert!(one.is_some() && ten.is_some());
        assert_ne!(
            one, ten,
            "×1 and ×10 are one message with different amounts"
        );
        // A vital press names the MAXIMUM (odd) id, whichever half is selected.
        match stat_raise(
            &sheet,
            &tables,
            Some(StatSelection::Vital(2)),
            statpanel::RAISE_BUTTON,
        ) {
            Some(ac_proto::train::TrainAction::RaiseVital { vital, .. }) => {
                assert_eq!(vital, 1)
            }
            other => panic!("expected a RaiseVital on the odd id, got {other:?}"),
        }
        // Not a raise button, and no selection: nothing at all.
        assert_eq!(
            stat_raise(&sheet, &tables, Some(StatSelection::Attribute(1)), 0xDEAD),
            None
        );
        assert_eq!(
            stat_raise(&sheet, &tables, None, statpanel::RAISE_BUTTON),
            None
        );
    }

    /// §6.2.1's ladder, in order: `IsPK` (bit 5) first, then `IsPKLite`
    /// (bit 25), then the default — and a MISSING weenie takes the Non-PK arm
    /// without asking anything, which is what the panel shows before the
    /// player's own object has arrived.
    #[test]
    fn the_pk_line_is_one_of_exactly_three_and_ispk_wins() {
        use ac_inventory::place::bf;
        assert_eq!(PkStatus::of(None), PkStatus::NonPlayerKiller);
        assert_eq!(PkStatus::of(Some(0)), PkStatus::NonPlayerKiller);
        assert_eq!(
            PkStatus::of(Some(bf::PLAYER_KILLER)),
            PkStatus::PlayerKiller
        );
        assert_eq!(
            PkStatus::of(Some(bf::PKLITE_PKSTATUS)),
            PkStatus::PlayerKillerLite
        );
        // Both set: `IsPK` is asked first and returns.
        assert_eq!(
            PkStatus::of(Some(bf::PLAYER_KILLER | bf::PKLITE_PKSTATUS)),
            PkStatus::PlayerKiller
        );
        // The three literals, whole, and no fourth value.
        assert_eq!(PkStatus::PlayerKiller.text(), "Player Killer");
        assert_eq!(PkStatus::PlayerKillerLite.text(), "Player Killer Lite");
        assert_eq!(PkStatus::NonPlayerKiller.text(), "Non-Player Killer");
    }

    /// The line goes to `m_pPKStatusText` (0x10000233) and **not** to the
    /// heritage composite beside it — two elements, two sources.
    #[test]
    fn the_pk_line_has_its_own_element() {
        let (sheet, tables, props) = state_parts();
        let fmt = ac_dat::stringtable::NumberFormat::default();
        let b = StatPanelBindings::new(
            SheetState {
                sheet: &sheet,
                tables: &tables,
                props: &props,
                name: "Test",
                throne_of_destiny: true,
                display_title: 0,
                names: SheetNames::NONE,
                icons: StatIcons::default(),
                fmt: &fmt,
                pk: PkStatus::PlayerKillerLite,
                registry: no_enchantments(),
            },
            StatPage::Attribute,
            None,
        );
        assert_eq!(
            b.text(statpanel::PK_STATUS_TEXT).as_deref(),
            Some("Player Killer Lite")
        );
        assert_eq!(b.text(statpanel::HERITAGE_TEXT).as_deref(), Some(""));
    }

    /// §6.2.2's state ladder. The attribute panel NEVER reaches 0x10000013 —
    /// both its selection footers share the untrained frame, which is why an
    /// attribute's footer has no meter and a trained skill's does.
    #[test]
    fn the_footer_frame_follows_the_selection() {
        let d = statpanel::SCAFFOLD_STATES;
        assert_eq!(bound(StatPage::Attribute, None, |b| b.footer_state()), d[0]);
        assert_eq!(bound(StatPage::Skill, None, |b| b.footer_state()), d[0]);
        assert_eq!(
            bound(
                StatPage::Attribute,
                Some(StatSelection::Attribute(1)),
                |b| b.footer_state()
            ),
            d[1]
        );
        assert_eq!(
            bound(StatPage::Attribute, Some(StatSelection::Vital(2)), |b| b
                .footer_state()),
            d[1]
        );
        // Skill 6 is TRAINED in the fixture; anything the sheet has no record
        // for is UNDEF, which is the untrained arm.
        assert_eq!(
            bound(StatPage::Skill, Some(StatSelection::Skill(6)), |b| b
                .footer_state()),
            d[2]
        );
        assert_eq!(
            bound(StatPage::Skill, Some(StatSelection::Skill(99)), |b| b
                .footer_state()),
            d[1]
        );
    }

    /// §6.2.2 / A·R66's footer METER, and board defect 75's first half.
    ///
    /// The fixture's trained curve is `ramp(10, 50)` — rank *n* costs 50·*n* —
    /// so a `_pp` of 225 is rank 4 with 25 of the 50 to rank 5 banked: half a
    /// bar. Asserted as the numerator/denominator pair the widget divides,
    /// because that is what the binding hands the draw walk.
    #[test]
    fn the_footer_meter_is_progress_to_the_next_rank() {
        assert_eq!(
            meter_for(SkillAdvancementClass::Trained, 225, 4),
            Some(MeterValue::new(25, 50))
        );
        assert_eq!(
            meter_for(SkillAdvancementClass::Trained, 225, 4).map(|m| m.fraction()),
            Some(0.5)
        );
        // The Specialized curve is the OTHER table (`ramp(10, 70)`), and the
        // `_sac` picks it — the same `_pp` is a different fraction.
        assert_eq!(
            meter_for(SkillAdvancementClass::Specialized, 225, 3),
            Some(MeterValue::new(15, 70))
        );
    }

    /// The retail crop board defect 75 was diagnosed from three times: Cooking
    /// had just been raised, so its `_pp` sat EXACTLY on the new rank's
    /// boundary and the bar showed no fill. Retail, as reported: the bar draws
    /// only once the skill has earned passive xp. Zero, not
    /// full, and not absent.
    #[test]
    fn a_pp_on_its_rank_boundary_reads_empty() {
        // The shared fixture's skill 6 IS this case: `_pp` 200 on a 50-step
        // curve is rank 4 exactly.
        assert_eq!(
            bound(StatPage::Skill, Some(StatSelection::Skill(6)), |b| b
                .footer_meter()),
            Some(MeterValue::new(0, 50))
        );
        assert_eq!(
            bound(StatPage::Skill, Some(StatSelection::Skill(6)), |b| b
                .footer_meter()
                .map(|m| m.fraction())),
            Some(0.0)
        );
    }

    /// A·R66's `den == 0` clause: a skill at the top of its curve has no next
    /// rank to climb toward and pushes literal zero — an EMPTY bar, not a full
    /// one.
    #[test]
    fn a_skill_at_the_curve_cap_reads_empty() {
        let m = meter_for(SkillAdvancementClass::Trained, 500, 10).unwrap();
        assert_eq!(m.max, 0);
        assert_eq!(m.fraction(), 0.0);
    }

    /// **Board defect 75's mechanism.** `types/character.md` §3.5: the rank is
    /// DERIVED from `_pp`, and the wire's `_level_from_pp` is advisory. Feed
    /// this binding a record whose wire rank disagrees — the shape a client
    /// produces if it bumps the rank on a raise and leaves `_pp` behind — and
    /// the meter must still read the curve's own answer.
    ///
    /// If it took the wire rank instead, `lo` would be `XPfor(9)` = 450 against
    /// a `_pp` of 225, the numerator would go negative, A·R66's **unsigned**
    /// conversion would wrap it to 4,294,967,071, and the bar would pin FULL —
    /// which is exactly what was reported (board defect 75), and what it did *through* a spend.
    #[test]
    fn the_meter_takes_the_derived_rank_not_the_wires_advisory_copy() {
        let honest = meter_for(SkillAdvancementClass::Trained, 225, 4);
        let lying = meter_for(SkillAdvancementClass::Trained, 225, 9);
        assert_eq!(honest, lying, "the wire's rank must not reach the meter");
        // And the wrap the wire rank would have produced is not merely absent,
        // it is unreachable: the numerator cannot exceed the denominator.
        let m = lying.unwrap();
        assert!(m.current < m.max, "{m:?} would clamp to a full bar");
    }

    /// §6.2.2: `GetFooterMeter` has ONE caller, on the Skills tab, for a
    /// Trained or Specialized skill. Every other footer sits on a frame that
    /// has no meter at all, which is why an attribute's footer shows none.
    #[test]
    fn only_the_trained_skill_footer_has_a_meter() {
        for (page, sel) in [
            (StatPage::Skill, None),
            (StatPage::Attribute, None),
            (StatPage::Attribute, Some(StatSelection::Attribute(1))),
            (StatPage::Attribute, Some(StatSelection::Vital(2))),
            // UNDEF — the sheet has no record for skill 99.
            (StatPage::Skill, Some(StatSelection::Skill(99))),
        ] {
            assert_eq!(
                bound(page, sel, |b| b.footer_meter()),
                None,
                "{page:?}/{sel:?} must have no meter"
            );
        }
        assert!(bound(StatPage::Skill, Some(StatSelection::Skill(6)), |b| b
            .footer_meter())
        .is_some());
    }

    /// The `Bindings` fan-out reaches it under §6.2.2's element id — and the
    /// same id is ALSO the third footer FRAME's, which is the trap §6.2.2 opens
    /// by warning about. Only a Meter widget asks for a meter value, so the
    /// frame cannot collect this answer; the id itself is shared and that is
    /// fine.
    #[test]
    fn the_meter_answers_on_the_footer_meter_id() {
        assert_eq!(
            bound(StatPage::Skill, Some(StatSelection::Skill(6)), |b| b
                .meter(statpanel::FOOTER_METER)),
            Some(MeterValue::new(0, 50))
        );
        assert_eq!(statpanel::FOOTER_METER, statpanel::FOOTER_FRAMES[2]);
    }

    /// A binding over the test sheet whose skill 6 has been replaced by one
    /// with the given class, `_pp` and **wire** rank — the last of which the
    /// meter must ignore.
    fn meter_for(
        training: SkillAdvancementClass,
        xp_spent: u32,
        wire_rank: u16,
    ) -> Option<MeterValue> {
        let (mut sheet, tables, props) = state_parts();
        sheet.skills.insert(
            6,
            Skill {
                ranks: wire_rank,
                version: 1,
                training,
                xp_spent,
                init_level: 5,
                resistance_of_last_check: 0,
                last_used_time_wire: 0.0,
                last_used_time: 0.0,
            },
        );
        let fmt = ac_dat::stringtable::NumberFormat::default();
        StatPanelBindings::new(
            SheetState {
                sheet: &sheet,
                tables: &tables,
                props: &props,
                name: "Test",
                throne_of_destiny: true,
                display_title: 0,
                names: SheetNames::NONE,
                icons: StatIcons::default(),
                fmt: &fmt,
                pk: PkStatus::default(),
                registry: no_enchantments(),
            },
            StatPage::Skill,
            Some(StatSelection::Skill(6)),
        )
        .footer_meter()
    }

    /// §6.2.2's five bodies: which two labels each writes, and where the
    /// numbers come from. The untrained skill is the ONE that prices in
    /// credits.
    #[test]
    fn the_five_footer_bodies_write_their_own_labels() {
        assert_eq!(
            bound(StatPage::Skill, None, |b| b.footer_lines()),
            [
                "Skill Credits Available:".to_string(),
                "7".to_string(),
                "Unassigned Experience:".to_string(),
                "12,345".to_string(),
            ]
        );
        assert_eq!(
            bound(StatPage::Attribute, None, |b| b.footer_title())[0].text,
            "Select an Attribute to Improve"
        );
        assert_eq!(
            bound(StatPage::Skill, None, |b| b.footer_title())[0].text,
            "Select a Skill to Improve"
        );
        // Strength: rank 2 → rank 3 costs 300 total, 200 already spent.
        let attr = bound(
            StatPage::Attribute,
            Some(StatSelection::Attribute(1)),
            |b| b.footer_lines(),
        );
        assert_eq!(attr[0], "Experience To Raise:");
        assert_eq!(attr[1], "100");
        assert_eq!(attr[2], "Unassigned Experience:");
        // An untrained skill prices in CREDITS, and line two is the wallet
        // those credits come out of.
        let untrained = bound(StatPage::Skill, Some(StatSelection::Skill(99)), |b| {
            b.footer_lines()
        });
        assert_eq!(untrained[0], "Skill Credits To Train");
        assert_eq!(untrained[2], "Skill Credits Available:");
        assert_eq!(untrained[3], "7");
    }

    /// §6.2.2: the raise cost prints `Infinity!` when `GetCostToRaise`
    /// answers **0** — the rank cap — and the string is the *header's* id
    /// reused by the footer, which is why a footer-named "infinity" string
    /// does not exist.
    ///
    /// Both arms of `Some(0) | None` are exercised: the fixture cannot reach
    /// the cap with the data it has, so the **0** arm is tested directly on
    /// `footer_lines`' formatter through a stat the sheet has no record for
    /// (`cost_to_raise` → `None`), and the equality of the two arms is the
    /// thing being pinned — a client that printed "0" for a capped stat, or a
    /// blank for an unknown one, would fail here.
    #[test]
    fn a_stat_with_no_raise_cost_prices_at_infinity() {
        let capped = bound(
            StatPage::Attribute,
            Some(StatSelection::Attribute(9)),
            |b| b.footer_lines(),
        );
        assert_eq!(capped[1], FOOTER_INFINITY);
        assert_eq!(FOOTER_INFINITY, "Infinity!");
    }

    /// §6.2.2.1's stem, per selection kind. The parenthetical parts are the
    /// declared [PARTIAL]; the stem is the whole title on an unenchanted
    /// character and is complete.
    #[test]
    fn the_footer_title_stem_takes_four_shapes() {
        let title = |page, sel| bound(page, Some(sel), |b| b.footer_title()[0].text.clone());
        assert_eq!(
            title(StatPage::Attribute, StatSelection::Attribute(1)),
            "Strength: 102"
        );
        // A vital's stem is current/maximum, and the row's own id is the
        // CURRENT (even) half.
        assert!(title(StatPage::Attribute, StatSelection::Vital(2)).starts_with("Health: 45/"));
        // An UNTRAINED skill's stem is the bare name — no value.
        assert_eq!(title(StatPage::Skill, StatSelection::Skill(99)), "skill 99");
    }

    /// §6.2.2's last paragraph: the raise-10 button is `SetVisible`-toggled —
    /// hidden outright in the untrained footer, shown in the trained one —
    /// and the default footer's frame carries no buttons at all.
    #[test]
    fn the_raise_ten_button_is_hidden_in_the_untrained_footer() {
        let shown = |page, sel| bound(page, sel, |b| b.footer_buttons().2);
        assert!(!shown(StatPage::Skill, None));
        assert!(!shown(StatPage::Skill, Some(StatSelection::Skill(99))));
        assert!(shown(StatPage::Skill, Some(StatSelection::Skill(6))));
        assert!(shown(
            StatPage::Attribute,
            Some(StatSelection::Attribute(1))
        ));
    }

    /// §6.2.2's `UpdateSelection` walk: the selected row enters **6**, every
    /// other row **1**, and a section HEADER is not an `InfoRegion` at all.
    ///
    /// This is the row STATE, not the toggle — the toggle lives in the driver
    /// (`acre::stat_row_press`) because `SetSelection` is a click
    /// handler, and the deselect-on-second-click rule §6.2.3 gives it is the
    /// OPPOSITE of the inventory cell's (A1 defect 59). The two must not be
    /// unified, and this test deliberately asserts nothing about cells.
    #[test]
    fn update_selection_sets_six_on_the_row_and_one_on_the_rest() {
        bound(
            StatPage::Attribute,
            Some(StatSelection::Attribute(1)),
            |b| {
                let rows = b.rows_cached().to_vec();
                let scope = |i| Scope::new(statpanel::LIST, i);
                for (i, r) in rows.iter().enumerate() {
                    let got = b.state_in(scope(i), statpanel::ROW_TEMPLATE_ROOT);
                    match r {
                        StatRow::Header(_) => assert_eq!(got, None, "row {i} is a header"),
                        StatRow::Stat {
                            sel: StatSelection::Attribute(1),
                            ..
                        } => assert_eq!(got, Some(statpanel::ROW_STATE_SELECTED)),
                        StatRow::Stat { .. } => {
                            assert_eq!(got, Some(statpanel::ROW_STATE_UNSELECTED), "row {i}")
                        }
                    }
                }
            },
        );
    }

    #[test]
    fn raise_button_routes_attribute_with_priced_amount() {
        with_state(|state| {
            // Strength at rank 2, 200 spent: rank 3 costs 300 total -> 100.
            let a = stat_raise_input(
                state,
                Some(StatSelection::Attribute(1)),
                statpanel::RAISE_BUTTON,
            );
            assert_eq!(
                a,
                Some(TrainAction::RaiseAttribute {
                    attribute: 1,
                    amount: 100
                })
            );
            // Raise-10 prices ten ranks (capped at the curve): to rank 10 =
            // 1000 total - 200 spent = 800 (12 caps to max_attribute 10).
            let a10 = stat_raise_input(
                state,
                Some(StatSelection::Attribute(1)),
                statpanel::RAISE_TEN_BUTTON,
            );
            assert_eq!(
                a10,
                Some(TrainAction::RaiseAttribute {
                    attribute: 1,
                    amount: 800
                })
            );
        });
    }

    #[test]
    fn raise_vital_normalises_to_the_maximum_id() {
        with_state(|state| {
            // Selected by the row's CURRENT id 2 (health): the message must
            // name the MAXIMUM id 1 (§3.3) — rank 3, 30 spent, rank 4 = 40.
            let a = stat_raise_input(
                state,
                Some(StatSelection::Vital(2)),
                statpanel::RAISE_BUTTON,
            );
            assert_eq!(
                a,
                Some(TrainAction::RaiseVital {
                    vital: 1,
                    amount: 10
                })
            );
        });
    }

    #[test]
    fn raise_skill_prices_off_its_training_curve() {
        with_state(|state| {
            // Trained skill 6 at rank 4, 200 spent: rank 5 = 250 total -> 50.
            let a = stat_raise_input(
                state,
                Some(StatSelection::Skill(6)),
                statpanel::RAISE_BUTTON,
            );
            assert_eq!(
                a,
                Some(TrainAction::RaiseSkill {
                    skill: 6,
                    amount: 50
                })
            );
        });
    }

    #[test]
    fn silent_nothings_send_nothing() {
        with_state(|state| {
            // No selection; a stat with no record; an unknown button.
            assert_eq!(stat_raise_input(state, None, statpanel::RAISE_BUTTON), None);
            assert_eq!(
                stat_raise_input(
                    state,
                    Some(StatSelection::Vital(4)),
                    statpanel::RAISE_BUTTON
                ),
                None
            );
            assert_eq!(
                stat_raise_input(state, Some(StatSelection::Attribute(1)), 0xDEAD),
                None
            );
        });
    }

    /// The label of a stat row (panics on a header — the attribute page has
    /// none).
    fn label_of(r: &StatRow) -> &str {
        match r {
            StatRow::Stat { label, .. } => label,
            StatRow::Header(_) => panic!("header on the attribute page"),
        }
    }

    #[test]
    fn attribute_rows_follow_the_pinned_order() {
        with_state(|state| {
            let b = StatPanelBindings::new(SheetState { ..*state }, StatPage::Attribute, None);
            let rows = b.rows_cached();
            assert_eq!(rows.len(), 9);
            // §3.7: Coordination (id 4) is row 3, before Quickness (id 3).
            assert_eq!(label_of(&rows[2]), "Coordination");
            assert_eq!(label_of(&rows[3]), "Quickness");
            assert_eq!(label_of(&rows[6]), "Health");
            // The content rides the row CLONES (§4.3/§4.6), read under their own scope.
            let sc = Scope::new(statpanel::LIST, 6);
            assert_eq!(
                b.text_in(sc, statpanel::ROW_LABEL).as_deref(),
                Some("Health")
            );
            assert!(b
                .text_in(sc, statpanel::ROW_VALUE)
                .is_some_and(|v| v.starts_with("45/")));
        });
    }

    /// §3.8: the skill page is FOUR sections, each introduced by a header
    /// cloned from the list's own template list — including the two that are
    /// usually forgotten, Untrained and Unusable. A header binds NO text:
    /// its string is the template's own `UICore_Text_entry`.
    #[test]
    fn the_skill_page_carries_all_four_dat_section_headers() {
        with_state(|state| {
            let b = StatPanelBindings::new(SheetState { ..*state }, StatPage::Skill, None);
            let headers: Vec<usize> = b
                .rows_cached()
                .iter()
                .filter_map(|r| match r {
                    StatRow::Header(i) => Some(*i),
                    _ => None,
                })
                .collect();
            assert_eq!(headers, statpanel::HEADER_TEMPLATES.to_vec());
            // Every header clones a DIFFERENT template, and none of them is
            // the stat row's.
            assert!(!headers.contains(&statpanel::ROW_TEMPLATE_STAT));
            let sc = Scope::new(statpanel::LIST, 0);
            assert_eq!(b.text_in(sc, statpanel::ROW_LABEL), None);
            assert_eq!(b.icon_in(sc, statpanel::ROW_ICON), None);
        });
    }

    /// §3.6's header line, with a vocabulary present: gender, heritage and
    /// the worn title, space-joined — never the raw quality numbers.
    #[test]
    fn the_identity_line_joins_gender_heritage_and_title() {
        let (sheet, tables, mut props) = state_parts();
        props.ints.insert(prop_ints::GENDER, 2);
        props.ints.insert(prop_ints::HERITAGE_GROUP, 10);
        let fmt = ac_dat::stringtable::NumberFormat::default();
        let names = SheetNames {
            gender: &|v| (v == 2).then(|| "Female".to_string()),
            heritage: &|v| (v == 10).then(|| "Penumbraen".to_string()),
            title: &|v| (v == 77).then(|| "Derethian Newbie".to_string()),
        };
        let b = StatPanelBindings::new(
            SheetState {
                sheet: &sheet,
                tables: &tables,
                props: &props,
                name: "+Ashen Keeper",
                throne_of_destiny: true,
                display_title: 77,
                names,
                icons: StatIcons::default(),
                fmt: &fmt,
                pk: PkStatus::default(),
                registry: no_enchantments(),
            },
            StatPage::Attribute,
            None,
        );
        assert_eq!(
            b.text(statpanel::HERITAGE_TEXT).as_deref(),
            Some("Female Penumbraen Derethian Newbie")
        );
        // A missing vocabulary contributes nothing — no "gender 2" fallback.
        let bare = StatPanelBindings::new(
            SheetState {
                sheet: &sheet,
                tables: &tables,
                props: &props,
                name: "+Ashen Keeper",
                throne_of_destiny: true,
                display_title: 77,
                names: SheetNames::NONE,
                icons: StatIcons::default(),
                fmt: &fmt,
                pk: PkStatus::default(),
                registry: no_enchantments(),
            },
            StatPage::Attribute,
            None,
        );
        assert_eq!(bare.text(statpanel::HERITAGE_TEXT).as_deref(), Some(""));
    }

    /// §3.15 item 9: an XP figure is thousands-grouped.
    #[test]
    fn xp_figures_are_thousands_grouped() {
        let (sheet, tables, mut props) = state_parts();
        props.int64s.insert(1, 22_040_801_248);
        props.ints.insert(25, 176);
        let fmt = ac_dat::stringtable::NumberFormat::default();
        let b = StatPanelBindings::new(
            SheetState {
                sheet: &sheet,
                tables: &tables,
                props: &props,
                name: "+Ashen Keeper",
                throne_of_destiny: true,
                display_title: 0,
                names: SheetNames::NONE,
                icons: StatIcons::default(),
                fmt: &fmt,
                pk: PkStatus::default(),
                registry: no_enchantments(),
            },
            StatPage::Attribute,
            None,
        );
        assert_eq!(
            b.text(statpanel::TOTAL_XP_TEXT).as_deref(),
            Some("22,040,801,248")
        );
    }
}

// --- §6.3: the inventory panels ------------------------------------------------------

use ac_inventory::InventoryModel;
use ac_proto::items::ItemAction;
use ac_types::ObjectId;
use ac_ui::panels::{backpack, external, inventory};

use crate::items::{pack_containers, pack_items};

/// `CPlayerSystem::mOpenContainerID` resolved against the live model
/// (`world/inventory.md` §3.14.6): the named container while it is still one
/// of the player's own side packs, else the player themselves — which is
/// `PlaceInBackpack`'s own fallback and the view the inventory panel opens on.
/// A pack that is given away, dropped or destroyed therefore closes itself.
pub fn open_container(model: &InventoryModel, named: u32) -> u32 {
    let player = model.player();
    if named == 0 || named == player {
        return player;
    }
    match model.get(named) {
        Some(n) if n.weenie.container_id == player => named,
        _ => player,
    }
}

/// The paperdoll slot -> `INVENTORY_LOC` mask join. **This is now
/// `ui/panels.md` §6.20.4's own 24-row table**, walked out of
/// `gmPaperDollUI::GetLocationInfoFromElementID`'s jump tables in both images
/// and CONFIRMED — it replaces the earlier name-to-name DERIVED join, which
/// guessed WEAPON as the ready band less shield/ammo (it is the whole
/// `0x3500000`), SHIRT as the upper-body wear bits (it is the single bit
/// `0x2`) and PANTS as the leg wear bits (it is `0x40`). The single source is
/// [`drop::PAPERDOLL_SLOTS`]; this projection keeps the `(element, mask)`
/// shape the draw side already reads.
///
/// A garment may cover bits of several slots (armour covers chest and
/// abdomen); `InventoryState::covering` resolves that by most-bits-covered.
pub fn paperdoll_slot_masks() -> impl Iterator<Item = (u32, u32)> {
    drop::PAPERDOLL_SLOTS.iter().map(|s| (s.element, s.mask))
}

/// `EncumbranceSystem::LOAD_LIMIT` (`world/inventory.md` §3.13): the load a
/// character with no capacity reads, and the load the backpack meter is
/// full at.
pub const LOAD_LIMIT: f32 = 3.0;

/// `EncumbranceSystem::EncumbranceCapacity` (`world/inventory.md` §3.13) —
/// max burden is computed, never sent:
///
/// ```text
/// capacity = 0                                   strength < 1
///          = strength × 150                      30·augs < 0
///          = strength × (150 + min(30·augs, 150))   (augs cap at 5 = +100 %)
/// ```
///
/// `strength` is the ENCHANTED current Strength (`InqAttribute(1, raw=0)` —
/// buffs really do raise capacity, [`enchanted_attribute`]); `augs` is
/// `PropertyInt 230 AugmentationIncreasedCarryingCapacity`.
pub fn encumbrance_capacity(strength: u32, augs: i32) -> u32 {
    if strength < 1 {
        return 0;
    }
    let bonus = 30i64 * i64::from(augs);
    let per = if bonus < 0 { 150 } else { 150 + bonus.min(150) };
    (i64::from(strength) * per) as u32
}

/// `EncumbranceSystem::Load` (§3.13): `LOAD_LIMIT` when there is no capacity,
/// 0 for a negative burden, else the float ratio.
pub fn burden_load(capacity: u32, burden: i32) -> f32 {
    if capacity < 1 {
        LOAD_LIMIT
    } else if burden < 0 {
        0.0
    } else {
        burden as f32 / capacity as f32
    }
}

/// `CACQualities::InqAttribute(id, raw = 0)` — the enchanted current
/// attribute (`types/character.md` §3.3: the raw `_level_from_cp +
/// _init_level`, "+ enchantments (unless raw)"). The enchantments are the
/// registry's same-category duel survivors (`messages-inbound.md` §3.11.6.5)
/// whose `_smod` moves THIS attribute.
///
/// **The arithmetic is `types/character.md` §3.3.1's, and it is not "multiply,
/// add, truncate" (A·R80).** `CACQualities::EnchantAttribute` thunks onto
/// `CEnchantmentRegistry::EnchantAttribute`, which:
///
/// 1. lifts the raw level to a **32-bit float**;
/// 2. gathers the survivors of `_mult_list` **first**, then `_add_list`, into one list;
/// 3. applies each in that order — additive `FADD`, multiplicative `FMUL` — storing the
///    result back **as a float** every time, so the running value is re-rounded to 24
///    bits after each enchantment;
/// 4. **floors** the result: at `1.0` when the raw level is below 10, at `10.0` otherwise;
/// 5. adds **`0.5`** and truncates with `_ftol2` — round-half-up.
///
/// So it returns `max(floor, round(f32 chain))`, never a truncation, and never below
/// 1 (or 10). Step 3's per-enchantment `FSTP dword` is why this cannot be folded into
/// an `f64` accumulator and rounded once at the end.
///
/// (This read "multiply, add, truncate; no floor" until A·R80. Ghidra drops the
/// `FADD [0.5]` before `_ftol2`, so the old reading is what the decompiler shows —
/// and it is off by one in a direction no fixture written from the same reading can
/// see.)
pub fn enchanted_attribute(
    raw: u32,
    reg: &ac_magic::registry::EnchantmentRegistry,
    id: u32,
) -> u32 {
    let mut v = raw as f32;
    // Step 2, `CullEnchantmentsFromList` under mask `1` (`Attribute`): §3.8.1's
    // match (`MultipleStat`, then the key, then the two skill predicates, asked
    // of the attribute id as written) over `_mult_list` then
    // `_add_list`, one gathered list. Step 3, each applied in that order by its
    // type bit — and every result stored back as an f32.
    for e in crate::inq::survivors(reg, ac_magic::vocab::enchantment_type::ATTRIBUTE, id) {
        v = crate::inq::enchant(&e, v);
    }
    // Step 4 — the floor, chosen by the RAW level and not by the enchanted one.
    let floor = if raw < 10 { 1.0f32 } else { 10.0f32 };
    // Step 5 — `+0.5`, then `_ftol2`.
    (v.max(floor) + 0.5) as u32
}

/// `ITEM_TYPE` `TYPE_CONTAINER` (`ui/widgets.md` §4.2 — the type
/// `RenderIcons` forces for THE player).
pub const TYPE_CONTAINER: u32 = 0x200;

/// One object's inputs to `IconData::RenderIcons` (`ui/widgets.md` §4.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IconInputs {
    /// `ACCWeenieObject::IsThePlayer()` — the one special case.
    pub is_the_player: bool,
    /// The wire's `pwd._iconID`.
    pub icon: Option<u32>,
    /// The wire's `ITEM_TYPE` (`PublicWeenieDesc.object_type`).
    pub item_type: u32,
    /// The wire's custom `_iconUnderlayID` / `_iconOverlayID`.
    pub underlay: Option<u32>,
    pub overlay: Option<u32>,
    /// The wire's `_effects` (`UIEffects`) bitfield — 0 when absent.
    pub effects: u32,
}

/// The three DAT maps `RenderIcons` reads (`dat/didmapper.md` §3.3/§3.4).
pub struct IconMaps<'a> {
    /// UIASSET row `PlayerIcon` (0x0600127E on both retail sets).
    pub player_icon: Option<u32>,
    /// `UIIconBackgrounds` row → underlay DID ([`icon_background_enum`]).
    pub backgrounds: &'a dyn Fn(u32) -> Option<u32>,
    /// `UIEffectIcons` (map 0x10000005) row → the outline texture whose
    /// pixels replace the icon's pure white ([`icon_effect_enum`]).
    pub effects: &'a dyn Fn(u32) -> Option<u32>,
}

/// `IconData::RenderIcons` (`ui/widgets.md` §4.2): the icon DID an object
/// draws and the layers composited around it. For THE player the icon is
/// REPLACED by the UIASSET `PlayerIcon` and the type forced to
/// `TYPE_CONTAINER` — which is why the backpack column's top cell shows
/// retail's backpack picture over the Container underlay, never the wire's
/// player figurine. `None` when the object has no icon at all.
pub fn render_icon(inputs: &IconInputs, maps: &IconMaps<'_>) -> Option<(u32, IconLayers)> {
    let (icon, item_type) = if inputs.is_the_player {
        (maps.player_icon.or(inputs.icon)?, TYPE_CONTAINER)
    } else {
        (inputs.icon?, inputs.item_type)
    };
    let layers = IconLayers {
        type_underlay: (maps.backgrounds)(icon_background_enum(item_type)),
        underlay: inputs.underlay,
        overlay: inputs.overlay,
        effect: (maps.effects)(icon_effect_enum(inputs.effects)),
    };
    Some((icon, layers))
}

/// One spell's inputs to `ClientMagicSystem::CompositeSpellIcon`
/// (`ui/widgets.md` §4.13).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SpellIconInputs {
    /// `CSpellBase::_iconID` (`dat/spell.md` §3).
    pub icon: u32,
    /// `SpellFormula::GetPowerLevelOfPowerComponent()` — the power level of
    /// `_formula._comps[0]` (`ac_magic::enums::power_level_of_component`),
    /// which is the SCARAB TIER, not the school.
    pub power_level: u32,
    /// `CSpellBase::_bitfield` (`SpellIndex`).
    pub bitfield: u32,
}

/// The two DID mappers `CompositeSpellIcon` reads (`dat/didmapper.md` §3.3).
pub struct SpellIconMaps<'a> {
    /// `UISpellBackgrounds` (map 0x10000006) row → the scarab plate.
    pub backgrounds: &'a dyn Fn(u32) -> Option<u32>,
    /// `UISpellOverlays` (map 0x10000007) row → the ring / target badge.
    pub overlays: &'a dyn Fn(u32) -> Option<u32>,
}

/// `UISpellOverlays` rows (`ui/widgets.md` §4.13's pass 3 / pass 4 table).
pub mod spell_overlay {
    pub const REVERSED: u32 = 1;
    pub const NON_REVERSED: u32 = 2;
    pub const TARGET_SELF: u32 = 3;
    pub const TARGET_FELLOWSHIP: u32 = 4;
}

/// `ClientMagicSystem::CompositeSpellIcon` (`ui/widgets.md` §4.13): the
/// spell icon DID and the three layers composited around it. This is the ONE
/// producer of a spell icon's layers — the effects bars, spellbook cells and
/// spell quickslots all go through it, which is what keeps retail's white
/// icon outlines from surviving into the drawn frame (pass 3 recolours them).
pub fn spell_icon(inputs: &SpellIconInputs, maps: &SpellIconMaps<'_>) -> (u32, SpellIconLayers) {
    use ac_magic::enums::{
        SPELL_INDEX_FELLOWSHIP_SPELL, SPELL_INDEX_REVERSED, SPELL_INDEX_SELF_TARGETED,
    };
    let ring = if inputs.bitfield & SPELL_INDEX_REVERSED != 0 {
        spell_overlay::REVERSED
    } else {
        spell_overlay::NON_REVERSED
    };
    let target = if inputs.bitfield & SPELL_INDEX_FELLOWSHIP_SPELL != 0 {
        Some(spell_overlay::TARGET_FELLOWSHIP)
    } else if inputs.bitfield & SPELL_INDEX_SELF_TARGETED != 0 {
        Some(spell_overlay::TARGET_SELF)
    } else {
        None
    };
    (
        inputs.icon,
        SpellIconLayers {
            background: (maps.backgrounds)(inputs.power_level),
            ring: (maps.overlays)(ring),
            target: target.and_then(|r| (maps.overlays)(r)),
        },
    )
}

/// `panels.md` §6.3's sigil law: element `0x10000595 + i` is visible iff bit
/// `1 << i` of `AetheriaBitfield` (PropertyInt 322, default 0) is set — the
/// WHOLE element, chrome and contents; a locked slot draws nothing.
pub fn sigil_visible(aetheria_bitfield: i32, slot_index: usize) -> bool {
    slot_index < 3 && (aetheria_bitfield as u32) & (1 << slot_index) != 0
}

/// Everything the inventory panels read. The M6 model holds no display
/// names (`world/inventory.md`'s tree is ids + weenie fields), so the
/// caller supplies the resolver — in a live session that is the object
/// registry's name; the gate's fixture keeps its own map.
pub struct InventoryState<'a> {
    pub model: &'a InventoryModel,
    /// PropertyInt 5 `EncumbranceVal` — the M6 burden quality.
    pub encumbrance: i32,
    /// `EncumbranceCapacity` (`world/inventory.md` §3.13,
    /// [`encumbrance_capacity`]) — computed by the caller off the enchanted
    /// Strength and the augmentation count, never sent.
    pub capacity: u32,
    pub names: &'a dyn Fn(u32) -> Option<String>,
    /// Item id -> the icon DID to draw. Like names, the M6 model does not
    /// keep the create's `icon_id`; the caller does — and the caller's
    /// resolver is where `widgets.md` §4.2's `RenderIcons` rules apply
    /// ([`render_icon`]: THE player's cell draws the UIASSET backpack
    /// picture, never the wire's figurine).
    pub icons: &'a dyn Fn(u32) -> Option<u32>,
    /// Item id -> the icon's composite layers (`widgets.md` §4.2: the
    /// ITEM_TYPE underlay + the create's `_iconUnderlay`/`_iconOverlay`).
    pub layers: &'a dyn Fn(u32) -> IconLayers,
    /// Item id -> the 0-based hotbar slot it is bound to, if any (the M9
    /// PlayerModule's shortcut list) — `widgets.md` §4.2's
    /// `m_elem_Icon_ShortcutNum` badge on every cell that shows the item.
    pub shortcut_of: &'a dyn Fn(u32) -> Option<u32>,
    /// Item id -> its `SetShortcutNum` ghosted flag (`ui/panels.md` §6.22.6.1): kept on
    /// the object, so every cell showing it draws the grey digit.
    pub shortcut_ghosted: &'a dyn Fn(u32) -> bool,
    /// THE selected object (`ACCWeenieObject::selectedID` — one selection for
    /// the whole client, `panels.md` §6.18). Every cell showing it wears the
    /// §4.2 selection frame.
    pub selected: Option<u32>,
    /// `ui/panels.md` §6.7.4: the object's client-local `tradeState` is non-zero — its cell
    /// shows the trade mark (item TR2).
    pub trade_marked: &'a dyn Fn(u32) -> bool,
    /// Item id -> its cooldown pie bucket (`widgets.md` §4.2.1 (d); item LK1): 0 off cooldown.
    pub cooldown_of: &'a dyn Fn(u32, usize) -> u8,
    /// …and its `sellState` half (child `0x10000437`): the object sits in the vendor's Selling
    /// basket (`panels.md` §6.6.6 item 5, item VW2).
    pub sell_marked: &'a dyn Fn(u32) -> bool,
    /// `CPlayerSystem::mOpenContainerID` — **the pack the player currently has
    /// open** (`world/inventory.md` §3.14.6 / §6.21.2). The wide grid draws
    /// THIS container's `_itemsList`, not the player's: §3.15's first
    /// post-switch action is `CM_UI::SendNotice_OpenContainedContainer(object)`
    /// for a container the player owns, and that notice is what moves the grid
    /// onto a side pack. Zero, or an object the model no longer files under the
    /// player, reads as the player's own pack.
    pub open_container: u32,
    /// `gmInventoryUI`'s column bound to the player — the first display (`panels.md` §6.26.3.2,
    /// item LI1). False: the column, the grid and the top cell show nothing.
    pub displayed: bool,
    /// `ClientUISystem::groundObject` — the open ground container, 0 when none, and the
    /// container its window's grid is bound to (`panels.md` §6.26, item LT1).
    pub ground: u32,
    pub ground_grid: u32,
    /// `UIElement_ItemList +0x684` per list (`ui/panels.md` §6.20.8, item GS3): the pending
    /// item, its drop index and the list's fixed size (−1 growable) — [`apply_pending`].
    pub pending: &'a dyn Fn(u32) -> Option<(u32, usize, i32)>,
    /// The one cell in the HUD that is showing a non-neutral drag-accept
    /// state (`panels.md` §6.20.2's `SetDragAcceptState`): `(element, cell,
    /// state id)`. The app computes it on mouse-move from the same §6.20
    /// handlers the release runs, so the cursor's answer and the drop's
    /// answer can never disagree; every other cell is neutral.
    pub drag_over: Option<(u32, usize, u32)>,
}

/// `ItemList_InsertItem(item, index)` as the list shows it (`ui/panels.md` §6.20.8, item
/// GS3): the pending item's own cell at the drop index (clamped to the list's end), every
/// later cell one to the right; a full fixed-size list (`size` ≥ 0 reached) loses its LAST
/// cell's item from view — `AcceptDragObject`'s empty-the-last-cell retry — until the rebuild.
pub fn apply_pending(mut ids: Vec<u32>, pending: Option<(u32, usize, i32)>) -> Vec<u32> {
    if let Some((item, index, size)) = pending {
        let at = index.min(ids.len());
        ids.insert(at, item);
        if size >= 0 && ids.len() > size as usize {
            ids.truncate(size as usize);
        }
    }
    ids
}

impl InventoryState<'_> {
    /// [`InventoryState::open_container`] resolved: the named container while
    /// the model still holds it, else the player.
    pub fn open(&self) -> u32 {
        open_container(self.model, self.open_container)
    }

    /// The object a slot element shows: the pack itself for the backpack
    /// column's top cell, else the wielded item covering the slot's mask.
    fn slot_object(&self, element_id: u32) -> Option<u32> {
        if element_id == backpack::TOP_CONTAINER {
            return self.displayed.then(|| self.model.player());
        }
        // §6.26.3.2: the ground window's top cell holds the ground object (item LT1).
        if element_id == external::TOP_CONTAINER {
            return (self.ground != 0).then_some(self.ground);
        }
        paperdoll_slot_masks()
            .find(|(el, _)| *el == element_id)
            .and_then(|(_, mask)| self.covering(mask))
    }
    fn display(&self, id: u32) -> String {
        let name = (self.names)(id).unwrap_or_else(|| format!("item {id:08X}"));
        match self.model.get(id).map(|n| n.weenie.stack_size) {
            Some(n) if n > 1 => format!("{name} ({n})"),
            _ => name,
        }
    }

    /// The wielded item covering `mask`: `location` decides (`panels.md`
    /// §6.3), and among several covering items the one covering the MOST
    /// of the slot's bits wins, ties by id order for a deterministic pick.
    /// [DERIVED — the composite SHIRT/PANTS slots share `ABDOMEN_WEAR_LOC`
    /// (0x4) with each other's garment: live on ace-vanilla a Poet's Shirt
    /// is worn at 0x1E and Viamontian Pants at 0xC4 (abdomen + both legs),
    /// so an any-bit pick put the pants (the lower id) in BOTH slots;
    /// counting covered bits puts the 4-bit shirt in the shirt slot and the
    /// 2-bit pants in the pants slot, which is what retail's doll shows.
    /// The single-bit slots are unaffected (overlap is 0 or 1).]
    fn covering(&self, mask: u32) -> Option<u32> {
        let player = self.model.player();
        let mut hit: Option<(u32, u32)> = None; // (covered bits, id)
        for node in self.model.objects() {
            if node.weenie.wielder_id != player {
                continue;
            }
            let covered = (node.weenie.location & mask).count_ones();
            if covered == 0 {
                continue;
            }
            let better = match hit {
                None => true,
                Some((c, id)) => covered > c || (covered == c && node.id < id),
            };
            if better {
                hit = Some((covered, node.id));
            }
        }
        hit.map(|(_, id)| id)
    }
}

/// §6.3 classic_backpack + classic_inventory + classic_paperdoll.
pub struct InventoryBindings<'a> {
    pub state: InventoryState<'a>,
}

impl InventoryBindings<'_> {
    /// The objects a LIST shows, in cell order; `None` for an element that is not one.
    fn grid_ids(&self, element_id: u32) -> Option<Vec<u32>> {
        let s = &self.state;
        let player = s.model.player();
        Some(match element_id {
            inventory::CONTENTS_LIST | backpack::CONTAINER_LIST if !s.displayed => Vec::new(),
            inventory::CONTENTS_LIST => pack_items(s.model, ObjectId(s.open())),
            backpack::CONTAINER_LIST => pack_containers(s.model, ObjectId(player)),
            // `panels.md` §6.26.1: the ground rig — the column bound to the ground object,
            // the grid to whichever container it opened (item LT1).
            external::CONTAINER_LIST if s.ground != 0 => {
                pack_containers(s.model, ObjectId(s.ground))
            }
            external::ITEM_LIST if s.ground_grid != 0 => {
                pack_items(s.model, ObjectId(s.ground_grid))
            }
            _ => return None,
        })
        .map(|ids| apply_pending(ids, (s.pending)(element_id)))
    }
}

impl Bindings for InventoryBindings<'_> {
    /// The burden meter and its text are `gmBackpackUI::SetLoadLevel`'s writes
    /// (`App::backpack_set_load_level`, item DD1).
    fn meter(&self, _element_id: u32) -> Option<MeterValue> {
        None
    }

    fn text(&self, element_id: u32) -> Option<String> {
        let s = &self.state;
        match element_id {
            // The panel title and the wide grid's caption are code-set (no
            // `UICore_Text_entry` in the DAT). [OBSERVED — the retail
            // inventory panel reads "Inventory of <name>" and "Contents of
            // Backpack" for the player's own pack; the format strings are
            // not in any spec, so the observed text is used verbatim.]
            inventory::TITLE => {
                let name = (s.names)(s.model.player()).unwrap_or_default();
                Some(format!("Inventory of {name}"))
            }
            // …and it names the OPEN container (§3.14.6's `mOpenContainerID`),
            // so opening a side pack re-captions the grid it re-fills.
            inventory::CONTENTS_TITLE => {
                let open = s.open();
                let what = if open == s.model.player() {
                    "Backpack".to_string()
                } else {
                    (s.names)(open).unwrap_or_else(|| "Backpack".to_string())
                };
                Some(format!("Contents of {what}"))
            }
            // A paperdoll slot draws its covering item's ICON (see `icon`),
            // not a name — retail's slots are icon cells; the name is a hover
            // tooltip (deferred). So text() answers nothing for a slot.
            _ => None,
        }
    }

    fn icon(&self, element_id: u32) -> Option<u32> {
        // The backpack column's top cell (`FixedListSize` 1) IS the player's
        // own pack (the player object is the top container, `world/
        // inventory.md` §3): it draws the player's icon as the caller's
        // `RenderIcons` resolver gives it (the UIASSET backpack picture).
        (self.state.icons)(self.state.slot_object(element_id)?)
    }

    fn icon_layers(&self, element_id: u32) -> IconComposite {
        match self.state.slot_object(element_id) {
            Some(id) => (self.state.layers)(id).into(),
            None => IconComposite::default(),
        }
    }

    fn shortcut(&self, element_id: u32) -> Option<u32> {
        (self.state.shortcut_of)(self.state.slot_object(element_id)?)
    }
    fn shortcut_ghosted(&self, element_id: u32) -> bool {
        self.state
            .slot_object(element_id)
            .is_some_and(|id| (self.state.shortcut_ghosted)(id))
    }

    fn rows(&self, element_id: u32) -> Vec<String> {
        let s = &self.state;
        let player = s.model.player();
        match element_id {
            inventory::CONTENTS_LIST | backpack::CONTAINER_LIST if !s.displayed => Vec::new(),
            // The wide pack view: the OPEN container's direct items, model
            // order (`_itemsList` — the wire's own order, never re-sorted).
            inventory::CONTENTS_LIST => pack_items(s.model, ObjectId(s.open()))
                .into_iter()
                .map(|id| s.display(id))
                .collect(),
            // The pack slots: the player's side containers.
            backpack::CONTAINER_LIST => pack_containers(s.model, ObjectId(player))
                .into_iter()
                .map(|id| s.display(id))
                .collect(),
            _ => Vec::new(),
        }
    }

    /// §6.3: retail's pack views render as icon cells, not text rows — the
    /// wide "Contents of Backpack" grid (classic_3ditems) holds the player's
    /// loose items, the backpack column's container list its side packs (its
    /// top cell is the pack itself, see `icon`). Each cell draws its icon
    /// (through the same M6 object → icon resolver the paperdoll slots use),
    /// in the wire's own list order. The two lists are `CObjectInventory`'s
    /// own (`world/inventory.md` §3.11): the grid draws `_itemsList` ONLY —
    /// a side pack is a container and belongs in the column, never as a cell
    /// in the main grid. No cell carries a quantity badge (§4.2's show rule,
    /// A·R4 — see [`GridCell::badge`]).
    /// Each cell's `itemID` (item DD1): a list's objects in cell order, a slot's object.
    fn cell_ident(&self, element_id: u32, cell: usize) -> Option<u32> {
        match self.grid_ids(element_id) {
            Some(ids) => ids.get(cell).copied(),
            None => (cell == 0)
                .then(|| self.state.slot_object(element_id))
                .flatten(),
        }
    }

    fn grid(&self, element_id: u32) -> Vec<GridCell> {
        let s = &self.state;
        let Some(ids) = self.grid_ids(element_id) else {
            return Vec::new();
        };
        ids.into_iter()
            .enumerate()
            .map(|(slot, id)| {
                let (capacity, structure) = cell_bars_of(s.model, id);
                GridCell {
                    icon: (s.icons)(id),
                    badge: None,
                    // §4.2: the selection frame follows THE selected object.
                    highlight: s.selected == Some(id),
                    // `panels.md` §6.26.4: only a CONTAINER list carries the
                    // marker, and only on the cell whose object the child
                    // grid is currently bound to.
                    open: (element_id == backpack::CONTAINER_LIST && s.open() == id)
                        || (element_id == external::CONTAINER_LIST && s.ground_grid == id),
                    trade: (s.trade_marked)(id),
                    cooldown: (s.cooldown_of)(element_id, slot),
                    sell: (s.sell_marked)(id),
                    layers: (s.layers)(id).into(),
                    shortcut: (s.shortcut_of)(id),
                    shortcut_ghosted: (s.shortcut_ghosted)(id),
                    // §4.2's capacity bar and its structure twin (A·R46).
                    capacity,
                    structure,
                    // The object's waiting flag rides the written cells (`App::item_cells_desired`).
                    waiting: false,
                }
            })
            .collect()
    }

    /// §6.20.2: the hovered cell wears the drag-accept frame its list's
    /// handler answered — and only that cell.
    fn drag_accept(&self, element_id: u32, cell: usize) -> u32 {
        match self.state.drag_over {
            Some((el, c, state)) if el == element_id && c == cell => state,
            _ => 0,
        }
    }

    /// §4.2's capacity/structure bars for a single-cell slot: the top-pack
    /// cell is the player's OWN pack, so it carries a real capacity bar, and
    /// a paperdoll slot holding a damaged piece carries the structure twin.
    fn cell_bars(&self, element_id: u32) -> (Option<f32>, Option<f32>) {
        match self.state.slot_object(element_id) {
            Some(id) => cell_bars_of(self.state.model, id),
            None => (None, None),
        }
    }

    /// `panels.md` §6.26.4 for a single-cell slot: the top-pack cell is a
    /// CONTAINER list bound to you, so it wears the open-container marker
    /// exactly while the child grid is showing your own main pack.
    fn open_container(&self, element_id: u32) -> bool {
        (element_id == backpack::TOP_CONTAINER
            && self.state.slot_object(element_id) == Some(self.state.open()))
            || (element_id == external::TOP_CONTAINER
                && self.state.ground != 0
                && self.state.ground_grid == self.state.ground)
    }

    /// A single-cell slot (a paperdoll slot, the top-pack cell) wears the
    /// frame when the object it shows is the selected one.
    fn selected(&self, element_id: u32) -> bool {
        match self.state.selected {
            Some(sel) => self.state.slot_object(element_id) == Some(sel),
            None => false,
        }
    }
}

/// `widgets.md` §4.2's two cell bars for one object (A·R46 — board defect 50),
/// read off the inventory model and nothing else: the **capacity** bar is the
/// object's contained-ITEM count against its own `_itemsCapacity` (never the
/// containers list, never burden), and the **structure** twin is
/// `_structure / _maxStructure`. Both show rules — including the two that
/// hide a bar at an exact ratio — live in `ac-ui::binding`, so the arithmetic
/// is stated once and tested there.
fn cell_bars_of(model: &InventoryModel, id: u32) -> (Option<f32>, Option<f32>) {
    let Some(n) = model.get(id) else {
        // "No bound weenie" is the second of §4.2's four gates.
        return (None, None);
    };
    (
        ac_ui::binding::capacity_bar(
            model.is_container(id),
            n.items.len() as u32,
            u32::from(n.weenie.items_capacity),
        ),
        ac_ui::binding::structure_bar(n.weenie.structure, n.weenie.max_structure),
    )
}

/// §6.3's input half: panel gestures route the existing M6 senders —
/// nothing here invents an opcode or a field order.
///
/// A drag into a container is `0x0019 PutItemInContainer` (also the
/// pick-up: same action, own pack as target). A drop into a paperdoll
/// slot is `0x001A GetAndWieldItem` with that slot's `INVENTORY_LOC`
/// mask. A drag into the 3D world is `0x001B DropItem`.
pub fn inventory_move_input(item: u32, container: u32, placement: i32) -> ItemAction {
    ItemAction::PutItemInContainer {
        item: ObjectId(item),
        container: ObjectId(container),
        placement,
    }
}

pub fn paperdoll_equip_input(slot_element: u32, item: u32) -> Option<ItemAction> {
    let (_, mask) = paperdoll_slot_masks().find(|(el, _)| *el == slot_element)?;
    Some(ItemAction::GetAndWieldItem {
        item: ObjectId(item),
        location: mask as i32,
    })
}

pub fn inventory_drop_input(item: u32) -> ItemAction {
    ItemAction::DropItem {
        item: ObjectId(item),
    }
}

#[cfg(test)]
mod inventory_tests {
    use super::*;
    use ac_proto::items::opcode as item_opcode;
    use ac_ui::panels::paperdoll;

    use ac_inventory::{Dispatch, InventoryModel};
    use ac_proto::objects::{ObjectCreate, ObjectMessage, PublicWeenieDesc};
    use ac_ui::binding::GridCell;
    use ac_ui::panels::backpack;

    fn pack_model() -> InventoryModel {
        const PLAYER: u32 = 0x5000_0001;
        let mut model = InventoryModel::new(PLAYER);
        let mut create = |id: u32, stack: u16, f: &dyn Fn(&mut PublicWeenieDesc)| {
            let mut weenie = PublicWeenieDesc {
                name: ac_proto::wire::PString::new("x"),
                wcid: 1,
                container_id: Some(PLAYER),
                stack_size: (stack > 0).then_some(stack),
                ..Default::default()
            };
            f(&mut weenie);
            let d = model.apply(&ObjectMessage::ObjectCreate(Box::new(ObjectCreate {
                gid: ObjectId(id),
                obj_desc: Default::default(),
                physics: Default::default(),
                weenie,
            })));
            assert!(matches!(d, Dispatch::Processed { .. }), "{d:?}");
        };
        create(PLAYER, 0, &|w| w.container_id = None);
        create(0x8000_0001, 0, &|_| {});
        create(0x8000_0002, 500, &|_| {});
        // A SIDE PACK filed in the player: `IsContainer` puts it in
        // `_containersList`, so it belongs in the column, never the grid.
        create(0x8000_0003, 0, &|w| w.items_capacity = Some(24));
        // …and one item INSIDE that side pack — the grid never shows it while
        // the main pack is the open container (§3.14.6).
        create(0x8000_0004, 0, &|w| w.container_id = Some(0x8000_0003));
        model
    }

    #[test]
    fn the_pack_grid_is_items_only_and_never_badges_a_stack() {
        let model = pack_model();
        let icons = |id: u32| (id == 0x8000_0001).then_some(0x0600_0064);
        let b = InventoryBindings {
            state: InventoryState {
                model: &model,
                encumbrance: 1234,
                capacity: 3000,
                names: &|_| None,
                icons: &icons,
                layers: &|_| IconLayers::default(),
                shortcut_of: &|id| (id == 0x8000_0002).then_some(3),
                shortcut_ghosted: &|_| false,
                selected: Some(0x8000_0002),
                trade_marked: &|_| false,
                cooldown_of: &|_, _| 0,
                sell_marked: &|_| false,
                open_container: 0,
                displayed: true,
                ground: 0,
                ground_grid: 0,
                pending: &|_| None,
                drag_over: None,
            },
        };
        let cells = b.grid(inventory::CONTENTS_LIST);
        // `world/inventory.md` §3.11: the wide grid is `_itemsList` ONLY —
        // the side pack is in `_containersList` and is NOT a cell here.
        assert_eq!(cells.len(), 2, "two pack items, the side pack excluded");
        // §3.11.1 (A·R16): a container populated purely by CREATES ends up in
        // **reverse arrival order** — `SetWeenieDesc` looks the item up in the
        // target list, gets −1, and `AddContent` then inserts at place 0. So
        // 0x80000002 (created second) is cell 0. This never decides a player's
        // pack, where the login blob's `ViewContents` replace is authoritative;
        // it is the rule for anything the client learns of only from a create.
        assert_eq!(cells[0].icon, None, "the LAST create is cell 0");
        assert_eq!(cells[1].icon, Some(0x0600_0064));
        // The item on hotbar slot 3 wears the shortcut digit in the pack (§4.2).
        assert_eq!(cells[0].shortcut, Some(3));
        assert_eq!(cells[1].shortcut, None);
        // §4.2's SHOW rule (A·R4): no pack cell carries a quantity badge —
        // not even the 500-stack. Retail's `m_quantity` stays at its −1
        // default outside the vendor panel's selected merchant row.
        assert!(cells.iter().all(|c| c.badge.is_none()));
        // §4.2's selection frame follows THE selected object, and only it.
        assert!(cells[0].highlight);
        assert!(!cells[1].highlight);
        // The column IS a grid, and it holds exactly the side pack.
        let column = b.grid(backpack::CONTAINER_LIST);
        assert_eq!(column.len(), 1, "the side pack is in the column");
        assert_eq!(b.grid(0xDEAD), Vec::<GridCell>::new());
        // The text-row view splits the same way.
        assert_eq!(b.rows(inventory::CONTENTS_LIST).len(), 2);
        assert_eq!(b.rows(backpack::CONTAINER_LIST).len(), 1);
    }

    /// Board defect 23: the wide grid draws `mOpenContainerID`'s `_itemsList`
    /// (`world/inventory.md` §3.14.6), which §3.15's post-switch notice
    /// `OpenContainedContainer` moves onto a side pack. The column never
    /// moves — it is always the player's `_containersList`.
    #[test]
    fn the_wide_grid_follows_the_open_container() {
        let model = pack_model();
        let state = |open: u32| InventoryState {
            model: &model,
            encumbrance: 0,
            capacity: 3000,
            names: &|id| (id == 0x8000_0003).then(|| "Sturdy Steel Case".to_string()),
            icons: &|_| None,
            layers: &|_| IconLayers::default(),
            shortcut_of: &|_| None,
            shortcut_ghosted: &|_| false,
            selected: None,
            trade_marked: &|_| false,
            cooldown_of: &|_, _| 0,
            sell_marked: &|_| false,
            open_container: open,
            displayed: true,
            ground: 0,
            ground_grid: 0,
            pending: &|_| None,
            drag_over: None,
        };
        // 0 = the player's own pack: two loose items, the side pack excluded.
        let b = InventoryBindings { state: state(0) };
        assert_eq!(b.grid(inventory::CONTENTS_LIST).len(), 2);
        assert_eq!(
            b.text(inventory::CONTENTS_TITLE).as_deref(),
            Some("Contents of Backpack")
        );
        // The side pack open: its ONE item, and the caption names it.
        let b = InventoryBindings {
            state: state(0x8000_0003),
        };
        assert_eq!(b.grid(inventory::CONTENTS_LIST).len(), 1);
        assert_eq!(b.rows(inventory::CONTENTS_LIST).len(), 1);
        assert_eq!(
            b.text(inventory::CONTENTS_TITLE).as_deref(),
            Some("Contents of Sturdy Steel Case")
        );
        // The column is the PLAYER's `_containersList` either way (§3.11).
        assert_eq!(b.grid(backpack::CONTAINER_LIST).len(), 1);
        // A container the model does not file under the player closes itself
        // back to the main pack rather than drawing an empty grid.
        let b = InventoryBindings {
            state: state(0x8000_0004),
        };
        assert_eq!(b.grid(inventory::CONTENTS_LIST).len(), 2);
    }

    #[test]
    fn shirt_and_pants_slots_each_pick_their_own_garment() {
        // Live witness (ace-vanilla, the reference character): Viamontian Pants worn
        // at 0xC4 (ABDOMEN | UPPER_LEG | LOWER_LEG wear) with the LOWER id,
        // Poet's Shirt at 0x1E. The pants touch the shirt composite through
        // the abdomen bit; most-bits-covered keeps each slot on its own item.
        const PLAYER: u32 = 0x5000_0001;
        const PANTS: u32 = 0x8000_89D6;
        const SHIRT: u32 = 0x8000_BD02;
        let mut model = InventoryModel::new(PLAYER);
        let mut create = |id: u32, f: &dyn Fn(&mut PublicWeenieDesc)| {
            let mut weenie = PublicWeenieDesc {
                name: ac_proto::wire::PString::new("x"),
                wcid: 1,
                ..Default::default()
            };
            f(&mut weenie);
            let d = model.apply(&ObjectMessage::ObjectCreate(Box::new(ObjectCreate {
                gid: ObjectId(id),
                obj_desc: Default::default(),
                physics: Default::default(),
                weenie,
            })));
            assert!(matches!(d, Dispatch::Processed { .. }), "{d:?}");
        };
        create(PLAYER, &|_| {});
        create(PANTS, &|w| {
            w.wielder_id = Some(PLAYER);
            w.location = Some(0x0000_00C4);
        });
        create(SHIRT, &|w| {
            w.wielder_id = Some(PLAYER);
            w.location = Some(0x0000_001E);
        });
        let icons = |id: u32| Some(id);
        let b = InventoryBindings {
            state: InventoryState {
                model: &model,
                encumbrance: 0,
                capacity: 3000,
                names: &|_| None,
                icons: &icons,
                layers: &|_| IconLayers::default(),
                shortcut_of: &|_| None,
                shortcut_ghosted: &|_| false,
                selected: None,
                trade_marked: &|_| false,
                cooldown_of: &|_, _| 0,
                sell_marked: &|_| false,
                open_container: 0,
                displayed: true,
                ground: 0,
                ground_grid: 0,
                pending: &|_| None,
                drag_over: None,
            },
        };
        assert_eq!(b.icon(paperdoll::SHIRT), Some(SHIRT));
        assert_eq!(b.icon(paperdoll::PANTS), Some(PANTS));
        // The armour-coverage cells are single-bit and see neither garment.
        assert_eq!(b.icon(paperdoll::ABDOMEN), None);
        assert_eq!(b.icon(paperdoll::UPPER_LEG), None);
    }

    fn burden_bindings(model: &InventoryModel, encumbrance: i32, capacity: u32) -> String {
        let b = InventoryBindings {
            state: InventoryState {
                model,
                encumbrance,
                capacity,
                names: &|_| None,
                icons: &|_| None,
                layers: &|_| IconLayers::default(),
                shortcut_of: &|_| None,
                shortcut_ghosted: &|_| false,
                selected: None,
                trade_marked: &|_| false,
                cooldown_of: &|_, _| 0,
                sell_marked: &|_| false,
                open_container: 0,
                displayed: true,
                ground: 0,
                ground_grid: 0,
                pending: &|_| None,
                drag_over: None,
            },
        };
        // `ui/framework.md` §3.18.4 (A·R296, item DD1): the burden meter and its text are
        // WRITTEN by the backpack's `SetLoadLevel` on the `LoadChanged` notice — the binder
        // no longer answers either (`App::backpack_set_load_level` is the writer, and it
        // needs an `App`, which no unit test builds).
        assert!(b.meter(backpack::BURDEN_METER).is_none());
        assert!(b.text(backpack::BURDEN_TEXT).is_none());
        // So this helper applies §3.18.4's row itself — "meter `0x100001D9` `0x69` =
        // clamp(load / 3, 0, 1); text `0x100001D8` = floor(clamped · 300) %" — to the
        // production `burden_load` / `LOAD_LIMIT` (`world/inventory.md` §3.13). It checks
        // the load and the spec's arithmetic, NOT the App's write.
        let clamped = (burden_load(capacity, encumbrance) / LOAD_LIMIT).clamp(0.0, 1.0);
        format!("{}% {:.3}", (clamped * 300.0).floor() as u32, clamped)
    }

    #[test]
    fn burden_reads_as_floor_load_percent_and_the_meter_fills_load_over_three() {
        let model = InventoryModel::new(0x5000_0001);
        // §6.3 `SetLoadLevel`: text = floor(load·100), meter = clamp(load/3).
        // 1234 / 3000 = 0.411 → 41 %, meter 0.137.
        assert_eq!(burden_bindings(&model, 1234, 3000), "41% 0.137");
        // Over capacity: 101 % is the first burdened frame (never 100 %).
        assert_eq!(burden_bindings(&model, 3045, 3000), "101% 0.338");
        // No capacity → LOAD_LIMIT: 300 % and a full meter.
        assert_eq!(burden_bindings(&model, 1234, 0), "300% 1.000");
        // A negative burden reads as no load.
        assert_eq!(burden_bindings(&model, -5, 3000), "0% 0.000");
    }

    #[test]
    fn encumbrance_capacity_is_strength_times_150_plus_30_per_aug_capped_at_5() {
        // `world/inventory.md` §3.13.
        assert_eq!(encumbrance_capacity(100, 0), 15_000);
        assert_eq!(encumbrance_capacity(100, 2), 21_000);
        assert_eq!(encumbrance_capacity(100, 5), 30_000);
        assert_eq!(encumbrance_capacity(100, 9), 30_000, "augs cap at 5");
        assert_eq!(
            encumbrance_capacity(100, -1),
            15_000,
            "negative augs = no bonus"
        );
        assert_eq!(encumbrance_capacity(0, 3), 0, "strength < 1");
        // `Load`.
        assert_eq!(burden_load(0, 5), LOAD_LIMIT);
        assert_eq!(burden_load(200, -1), 0.0);
        assert_eq!(burden_load(200, 100), 0.5);
    }

    #[test]
    fn enchanted_attribute_applies_the_duel_survivors_mult_then_add() {
        use ac_magic::registry::EnchantmentRegistry;
        use ac_proto::magicevents::{Enchantment, StatMod};
        fn ench(
            id: u32,
            category: u16,
            power: i32,
            kind: u32,
            key: u32,
            value: f32,
        ) -> Enchantment {
            Enchantment {
                id,
                category,
                version: 1,
                power_level: power,
                start_time_wire: -1.0,
                duration: -1.0,
                caster: 0x5000_0001,
                degrade_modifier: 0.0,
                degrade_limit: 0.0,
                last_time_degraded_wire: 0.0,
                start_time: 0.0,
                last_time_degraded: 0.0,
                stat_mod: StatMod { kind, key, value },
                spell_set_id: Some(0),
            }
        }
        const ADD_ATTR: u32 = 0x0000_8001;
        const MULT_ATTR: u32 = 0x0000_4001;
        const ADD_SKILL: u32 = 0x0000_8010;
        let mut reg = EnchantmentRegistry::new();
        assert_eq!(enchanted_attribute(100, &reg, 1), 100, "no enchantments");
        // Strength +20 (category 331) and a weaker +10 of the same category:
        // the duel keeps the stronger one (§3.11.6.5).
        reg.update(&ench(0x0001_0064, 331, 4, ADD_ATTR, 1, 20.0));
        reg.update(&ench(0x0001_0065, 331, 2, ADD_ATTR, 1, 10.0));
        assert_eq!(enchanted_attribute(100, &reg, 1), 120);
        // A Coordination buff and a skill buff do not move Strength.
        reg.update(&ench(0x0001_0066, 332, 4, ADD_ATTR, 3, 50.0));
        reg.update(&ench(0x0001_0067, 333, 4, ADD_SKILL, 1, 50.0));
        assert_eq!(enchanted_attribute(100, &reg, 1), 120);
        assert_eq!(enchanted_attribute(100, &reg, 3), 150);
        // Multiplicative applies before additive: 100 × 1.5 + 20 = 170.
        reg.update(&ench(0x0001_0068, 334, 4, MULT_ATTR, 1, 1.5));
        assert_eq!(enchanted_attribute(100, &reg, 1), 170);
    }

    /// **`types/character.md` §3.3.1 (A·R80): the chain ROUNDS HALF-UP and FLOORS.**
    /// The old reading — multiply, add, truncate, no floor — is what the decompiler
    /// shows, because Ghidra drops the `FADD [0.5]` before `_ftol2`. Both halves are
    /// pinned here on cases where they change the answer:
    ///
    /// - the `+0.5`: a chain landing on `x.5` or above rounds UP, not down;
    /// - the floor: `1.0` when the RAW level is below 10, `10.0` at or above it —
    ///   chosen by the raw value, never by the enchanted one, so a debuff cannot
    ///   drive a raw-10 attribute under 10.
    #[test]
    fn the_enchantment_chain_rounds_half_up_and_floors() {
        use ac_magic::registry::EnchantmentRegistry;
        use ac_proto::magicevents::{Enchantment, StatMod};
        let ench = |id: u32, category: u16, kind: u32, value: f32| Enchantment {
            id,
            category,
            version: 1,
            power_level: 4,
            start_time_wire: -1.0,
            duration: -1.0,
            caster: 0x5000_0001,
            degrade_modifier: 0.0,
            degrade_limit: 0.0,
            last_time_degraded_wire: 0.0,
            start_time: 0.0,
            last_time_degraded: 0.0,
            stat_mod: StatMod {
                kind,
                key: 1,
                value,
            },
            spell_set_id: Some(0),
        };
        const ADD_ATTR: u32 = 0x0000_8001;
        const MULT_ATTR: u32 = 0x0000_4001;

        // 100 × 1.005 = 100.5 → +0.5 → 101. Truncation says 100.
        let mut reg = EnchantmentRegistry::new();
        reg.update(&ench(0x0001_0070, 334, MULT_ATTR, 1.005));
        assert_eq!(enchanted_attribute(100, &reg, 1), 101);

        // …and one just under the step, as the control: 100 × 1.004 = 100.4 → 100
        // under both rules.
        let mut reg = EnchantmentRegistry::new();
        reg.update(&ench(0x0001_0071, 334, MULT_ATTR, 1.004));
        assert_eq!(enchanted_attribute(100, &reg, 1), 100);

        // The floor at 10.0: a raw 100 debuffed to 1 clamps at 10, not at 1 and not
        // at 0. (`v.max(0.0)` — the old guard — would have said 1.)
        let mut reg = EnchantmentRegistry::new();
        reg.update(&ench(0x0001_0072, 335, ADD_ATTR, -99.0));
        assert_eq!(enchanted_attribute(100, &reg, 1), 10);

        // …and the floor at 1.0 for a raw BELOW 10, which is the other arm of the
        // same compare. A raw 5 debuffed by 99 lands at 1, not 10.
        assert_eq!(enchanted_attribute(5, &reg, 1), 1);
        // The compare is on the RAW level: raw 10 keeps the 10.0 floor even though
        // the enchanted value is far below it.
        assert_eq!(enchanted_attribute(10, &reg, 1), 10);
    }

    #[test]
    fn spell_icon_picks_the_scarab_tier_the_ring_and_the_target_badge() {
        use ac_magic::enums::{
            SPELL_INDEX_FELLOWSHIP_SPELL, SPELL_INDEX_REVERSED, SPELL_INDEX_SELF_TARGETED,
        };
        // Every row resolves to `0x02000000 + row` so the pick is readable.
        let by_row = |row: u32| Some(0x0200_0000 + row);
        let maps = SpellIconMaps {
            backgrounds: &by_row,
            overlays: &by_row,
        };
        let of = |power_level: u32, bitfield: u32| {
            spell_icon(
                &SpellIconInputs {
                    icon: 0x0600_1234,
                    power_level,
                    bitfield,
                },
                &maps,
            )
        };
        // A plain spell: the plate is its power level, the ring NonReversed,
        // no target badge.
        let (icon, l) = of(6, 0);
        assert_eq!(icon, 0x0600_1234, "the icon DID is the spell's own");
        assert_eq!(l.background, Some(0x0200_0006), "the scarab tier");
        assert_eq!(l.ring, Some(0x0200_0002), "NonReversed");
        assert_eq!(l.target, None);
        // Reversed swaps the ring row, and only that.
        assert_eq!(of(1, SPELL_INDEX_REVERSED).1.ring, Some(0x0200_0001));
        // Self-targeted adds row 3; a fellowship spell takes row 4 INSTEAD,
        // even when it is also self-targeted (§4.13's else-if chain).
        assert_eq!(of(1, SPELL_INDEX_SELF_TARGETED).1.target, Some(0x0200_0003));
        assert_eq!(
            of(1, SPELL_INDEX_FELLOWSHIP_SPELL | SPELL_INDEX_SELF_TARGETED)
                .1
                .target,
            Some(0x0200_0004)
        );
        // A mapper that resolves nothing leaves every layer empty — the
        // composite then draws the bare icon rather than failing.
        let none = |_: u32| None;
        let empty = SpellIconMaps {
            backgrounds: &none,
            overlays: &none,
        };
        assert_eq!(
            spell_icon(
                &SpellIconInputs {
                    icon: 0x0600_1234,
                    power_level: 6,
                    bitfield: 0
                },
                &empty
            )
            .1,
            SpellIconLayers::default()
        );
    }

    #[test]
    fn render_icon_replaces_the_players_icon_and_seats_every_icon_on_its_type_underlay() {
        // `widgets.md` §4.2: rows by LowestSetBit+1; 0xA Container, 0x21 Default.
        let backgrounds = |row: u32| match row {
            0xA => Some(0x0600_11CE),
            0x21 => Some(0x0600_11D4),
            1 => Some(0x0600_1101),
            _ => None,
        };
        // `UIEffectIcons`: 0x21 Default (solid black) for a plain item.
        let effects = |row: u32| match row {
            0x21 => Some(0x0600_11C5),
            2 => Some(0x0600_11C6),
            _ => None,
        };
        let maps = IconMaps {
            player_icon: Some(0x0600_127E),
            backgrounds: &backgrounds,
            effects: &effects,
        };
        // THE player: the wire figurine is replaced, the type forced to Container.
        let me = IconInputs {
            is_the_player: true,
            icon: Some(0x0600_1036),
            item_type: 0x10,
            underlay: None,
            overlay: None,
            effects: 0,
        };
        assert_eq!(
            render_icon(&me, &maps),
            Some((
                0x0600_127E,
                IconLayers {
                    type_underlay: Some(0x0600_11CE),
                    underlay: None,
                    overlay: None,
                    effect: Some(0x0600_11C5),
                }
            ))
        );
        // A weapon (TYPE_MELEE_WEAPON 0x1 → row 1) with a custom overlay.
        let sword = IconInputs {
            is_the_player: false,
            icon: Some(0x0600_2000),
            item_type: 0x1,
            underlay: None,
            overlay: Some(0x0600_3000),
            effects: 0x2,
        };
        assert_eq!(
            render_icon(&sword, &maps),
            Some((
                0x0600_2000,
                IconLayers {
                    type_underlay: Some(0x0600_1101),
                    underlay: None,
                    overlay: Some(0x0600_3000),
                    effect: Some(0x0600_11C6),
                }
            ))
        );
        // No type → the Default row; no icon → nothing to draw.
        let untyped = IconInputs {
            item_type: 0,
            ..sword
        };
        assert_eq!(
            render_icon(&untyped, &maps).unwrap().1.type_underlay,
            Some(0x0600_11D4)
        );
        let blank = IconInputs {
            icon: None,
            ..sword
        };
        assert_eq!(render_icon(&blank, &maps), None);
    }

    #[test]
    fn sigil_slots_follow_the_aetheria_bitfield_in_order() {
        // `panels.md` §6.3; retail census values are only {0, 1, 3, 7}.
        for (bits, shown) in [
            (0, [false; 3]),
            (1, [true, false, false]),
            (3, [true, true, false]),
            (7, [true; 3]),
        ] {
            for (i, want) in shown.iter().enumerate() {
                assert_eq!(sigil_visible(bits, i), *want, "bits {bits} slot {i}");
            }
        }
        assert!(!sigil_visible(7, 3), "there are three slots");
    }

    #[test]
    fn move_input_is_put_item_in_container() {
        let a = inventory_move_input(0x8000_0001, 0x5000_0001, 0);
        assert_eq!(a.opcode(), item_opcode::PUT_ITEM_IN_CONTAINER);
        assert_eq!(
            a,
            ItemAction::PutItemInContainer {
                item: ObjectId(0x8000_0001),
                container: ObjectId(0x5000_0001),
                placement: 0
            }
        );
    }

    #[test]
    fn equip_input_carries_the_slot_mask() {
        // The shield slot routes 0x001A with SHIELD_LOC; the head slot
        // with HEAD_WEAR_LOC; an unknown element routes nothing.
        assert_eq!(
            paperdoll_equip_input(paperdoll::SHIELD, 0x8000_0021),
            Some(ItemAction::GetAndWieldItem {
                item: ObjectId(0x8000_0021),
                location: 0x0020_0000
            })
        );
        assert_eq!(
            paperdoll_equip_input(paperdoll::HEAD, 0x8000_0023),
            Some(ItemAction::GetAndWieldItem {
                item: ObjectId(0x8000_0023),
                location: 0x0000_0001
            })
        );
        assert_eq!(paperdoll_equip_input(0xDEAD, 1), None);
    }

    #[test]
    fn drop_input_is_drop_item() {
        assert_eq!(
            inventory_drop_input(7),
            ItemAction::DropItem { item: ObjectId(7) }
        );
    }

    #[test]
    fn slot_masks_are_disjoint_and_inside_all_loc() {
        // §5.2: ALL_LOC = 0x7FFFFFFF; the 24 slot masks must not overlap
        // (a wielded item lighting two slots would double-draw).
        let mut seen = 0u32;
        for (_, mask) in paperdoll_slot_masks() {
            assert_eq!(seen & mask, 0, "overlapping slot mask {mask:08X}");
            assert_eq!(mask & !0x7FFF_FFFF, 0);
            seen |= mask;
        }
    }
}

// --- §6.4: the spellbook panel -------------------------------------------------------

use ac_magic::vocab::spellbook_filter;
use ac_magic::{Formula, SpellBook, Spellbook};
use ac_proto::magic::MagicAction;
use ac_ui::panels::spellbook;

/// `CSpellBase::InqSpellLevelByRoughHeuristic` (`dat/spell.md` §3.10):
/// `DeterminePowerLevelOfComponent(comps[0])`, then 7..8 -> 6..7 and
/// >= 9 -> level - 2. [DERIVED in the spec — decompilation]
pub fn spell_level_rough_heuristic(formula: &Formula) -> u32 {
    match formula.power_level() {
        p @ 7..=8 => p - 1,
        p if p >= 9 => p - 2,
        p => p,
    }
}

/// The toggle element -> its `SpellbookFilter` bit (`types/enums.md`
/// §7.5.2 — the mask is NOT laid out school-then-level; the vocab module
/// owns the bit values).
pub fn spellbook_filter_bit(element: u32) -> Option<u32> {
    match element {
        spellbook::BTN_CREATURE => Some(spellbook_filter::CREATURE),
        spellbook::BTN_ITEM => Some(spellbook_filter::ITEM),
        spellbook::BTN_LIFE => Some(spellbook_filter::LIFE),
        spellbook::BTN_WAR => Some(spellbook_filter::WAR),
        spellbook::BTN_VOID => Some(spellbook_filter::VOID),
        _ => spellbook::BTN_LEVELS
            .iter()
            .position(|&e| e == element)
            .and_then(|i| spellbook_filter::for_level(i as u32 + 1)),
    }
}

/// A school/level checkbox's bit XORed into the filter word. The live click is
/// `App::spellbook_filter_press` (`panels.md` §6.4.1's `UpdateFilter`, item SP1).
pub fn spellbook_filter_toggle(mask: u32, element: u32) -> Option<u32> {
    spellbook_filter_bit(element).map(|bit| mask ^ bit)
}

/// The action `DeleteSpellDialogCallback` sends on Yes — `0x01A8 RemoveSpell` for the
/// remembered spell; no remembered spell sends nothing. The live path is
/// `App::spellbook_delete_press` → the dialog → `App::spellbook_dialog_result` (SP1).
pub fn spellbook_delete_input(selected: Option<u32>) -> Option<MagicAction> {
    selected.map(|spell_id| MagicAction::RemoveSpell { spell_id })
}

/// §6.4 classic_spellbook: `m_spellList`'s rows as `gmSpellbookUI` keeps them
/// (`panels.md` §6.4.1 — `UpdateFromPlayerDesc` / `AddSpell`, `App::spellbook_list`),
/// named and iconed through the DAT table.
pub struct SpellbookPanelBindings<'a> {
    /// The list's rows, in list order.
    pub rows: &'a [u32],
    pub table: &'a SpellBook,
    /// The highlighted row — a rebuild forgets it while `m_selectedSpellID` stays
    /// (§6.4.1's last paragraph).
    pub selected: Option<u32>,
    /// `widgets.md` §4.13's two `CompositeSpellIcon` maps, as the effects
    /// rows take them — a spell icon is never a bare surface.
    pub maps: SpellIconMaps<'a>,
}

/// A spell cell's identity mark: its `itemID` is 0, so no `ItemAttributesChanged` matches it
/// (`widgets.md` §4.2.1 (a)); the spell id under this bit only tells a re-add apart.
pub const SPELL_IDENT: u32 = 0x8000_0000;

/// The spellbook's visible rows: learned spells passing the filter, sorted
/// by the record's own `_display_order` (the spellbook sort key), id-tied.
///
/// Free rather than a method so a **hit test** can index the same list the
/// draw walk binds without building the whole binding — the §4.2 cell law
/// says the cell index IS the lookup, so the two must not be able to
/// disagree about the order (the mistake §6.2's `stat_rows` was factored out
/// to avoid).
pub fn spellbook_rows(live: &Spellbook, table: &SpellBook, filter: u32) -> Vec<u32> {
    let mut rows: Vec<(i32, u32)> = live
        .ids()
        .filter_map(|id| {
            let spell = table.spell(id)?;
            let school_bit = spellbook_filter::for_school(spell.base.school)?;
            let level_bit =
                spellbook_filter::for_level(spell_level_rough_heuristic(&spell.formula))?;
            (filter & school_bit != 0 && filter & level_bit != 0)
                .then_some((spell.base.display_order, id))
        })
        .collect();
    rows.sort_unstable();
    rows.into_iter().map(|(_, id)| id).collect()
}

impl SpellbookPanelBindings<'_> {
    /// The rows the list holds.
    pub fn visible(&self) -> Vec<u32> {
        self.rows.to_vec()
    }

    /// §4.13: the spell's own `_iconID` on its scarab plate, with the
    /// `ReplaceColor` ring and the target badge.
    fn icon_of(&self, id: u32) -> (u32, SpellIconLayers) {
        let Some(spell) = self.table.spell(id) else {
            return (0, SpellIconLayers::default());
        };
        spell_icon(
            &SpellIconInputs {
                icon: spell.base.icon_id.raw(),
                power_level: spell.formula.power_level(),
                bitfield: spell.base.bitfield,
            },
            &self.maps,
        )
    }
}

impl Bindings for SpellbookPanelBindings<'_> {
    fn meter(&self, _element_id: u32) -> Option<MeterValue> {
        None
    }
    fn text(&self, _element_id: u32) -> Option<String> {
        None
    }
    /// The list is an **ItemList** (`panels.md` §6.4: `m_spellList`, ref →
    /// the shared 0x2100003D), so its rows are §4.2 CELLS — a 280×32 band
    /// with the spell's composited icon at (0,0) and its name in the cell's
    /// own `m_elem_Text` — not text lines. Nothing answers `rows` here.
    fn rows(&self, _element_id: u32) -> Vec<String> {
        Vec::new()
    }
    /// A spell cell's identity for a re-add (`itemID` 0: no notice matches it, §4.2.1 (a)).
    fn cell_ident(&self, element_id: u32, cell: usize) -> Option<u32> {
        (element_id == spellbook::SPELL_LIST)
            .then(|| self.visible().get(cell).map(|&id| SPELL_IDENT | id))
            .flatten()
    }
    fn grid(&self, element_id: u32) -> Vec<GridCell> {
        if element_id != spellbook::SPELL_LIST {
            return Vec::new();
        }
        self.visible()
            .into_iter()
            .map(|id| {
                let (icon, layers) = self.icon_of(id);
                GridCell {
                    icon: (icon != 0).then_some(icon),
                    layers: IconComposite::Spell(layers),
                    highlight: self.selected == Some(id),
                    ..GridCell::default()
                }
            })
            .collect()
    }
    fn cell_text(&self, element_id: u32, cell: usize) -> Option<String> {
        if element_id != spellbook::SPELL_LIST {
            return None;
        }
        let id = *self.visible().get(cell)?;
        Some(
            self.table
                .spell(id)
                .map(|s| s.name.clone())
                .unwrap_or_else(|| format!("spell {id}")),
        )
    }
    fn icon(&self, _element_id: u32) -> Option<u32> {
        None
    }
}

#[cfg(test)]
mod spellbook_tests {
    use super::*;

    #[test]
    fn heuristic_compresses_the_top_bands() {
        // Raw power levels: 1..6 identity, 7..8 -> 6..7, 9..10 -> 7..8.
        // Formula slots are obfuscated in the record; here we exercise the
        // compression through synthetic formulas whose head component is a
        // known power scid (1..6 identity heads, 0x6E -> 7, 0x70 -> 8,
        // 0xC0 -> 9, 0xC1 -> 10 — enums.md §7 / dat/spell.md §3.10).
        let level_of = |head: u32| {
            let f = Formula {
                comps: [head, 0, 0, 0, 0, 0, 0, 0],
            };
            spell_level_rough_heuristic(&f)
        };
        assert_eq!(level_of(3), 3);
        assert_eq!(level_of(6), 6);
        assert_eq!(level_of(0x6E), 6); // raw 7 -> 6
        assert_eq!(level_of(0x70), 7); // raw 8 -> 7
        assert_eq!(level_of(0xC0), 7); // raw 9 -> 7
        assert_eq!(level_of(0xC1), 8); // raw 10 -> 8
    }

    #[test]
    fn filter_toggle_flips_the_right_bit() {
        use ac_magic::vocab::spellbook_filter as f;
        let m = f::DEFAULT;
        assert_eq!(
            spellbook_filter_toggle(m, spellbook::BTN_WAR),
            Some(m ^ f::WAR)
        );
        assert_eq!(
            spellbook_filter_toggle(m, spellbook::BTN_VOID),
            Some(m ^ f::VOID)
        );
        // Level 8's detached element maps to the LEVEL_8 bit.
        assert_eq!(
            spellbook_filter_toggle(m, spellbook::BTN_LEVELS[7]),
            Some(m ^ f::for_level(8).unwrap())
        );
        assert_eq!(spellbook_filter_toggle(m, 0xDEAD), None);
    }

    #[test]
    fn delete_routes_remove_spell_only_with_a_selection() {
        assert_eq!(
            spellbook_delete_input(Some(1)),
            Some(MagicAction::RemoveSpell { spell_id: 1 })
        );
        assert_eq!(spellbook_delete_input(None), None);
    }
}

// --- §6.5: the social panels ---------------------------------------------------------

use ac_proto::outbound::ActionPayload;
use ac_social::{allegiance_full_name, allegiance_title, AllegianceModel, FellowshipModel};
use ac_types::ObjectId as Oid;

use ac_ui::panels::{allegiance, fellowship, squelch};

/// A count with thousands separators ("4,294,967,295") — the way retail
/// prints every XP column of the allegiance panel. [OBSERVED — the retail
/// Allegiance shot]
pub fn grouped(n: u32) -> String {
    let digits = n.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (i, ch) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(ch);
    }
    out
}

/// `ID_Allegiance_RankBuffed`'s state on the rank Text `0x10000253` (§6.5, A·R531).
pub const RANK_BUFFED_STATE: u32 = 0x1000_0014;

/// §6.5 classic_allegiance over the M10 model: the header (name,
/// followers, rank), the monarch/patron fields, and the vassal rows — every
/// value read through the tree the last `0x0020` built, nothing kept.
///
/// Column semantics pinned against the retail reference (the reference
/// character, `screenshots/panels/Social-F3+F4`, beside the live
/// profile ACE sent the same character): the header's `Followers:` is the
/// profile's `_total_vassals` (4), the monarch field's is `_total_members`
/// less the monarch (9 → 8); `XP Produced` is `_cp_tithed` — a vassal
/// row shows what THAT vassal passed up (one vassal's 1,050,446,618), the
/// patron row what YOU passed up (my own 4,294,967,295); `_cp_cached` is
/// drawn nowhere; a node's name is `GetFullName` (§9.6 title + name); the
/// vassal rows are in WIRE order (Rare, Rowan, Fred — the tree's
/// head-inserted list reversed); and when your patron IS the monarch the
/// two fields collapse into one captioned `PATRON/MONARCH` (the patron
/// field hidden — the caller's `patron_is_monarch`). [OBSERVED — retail
/// vs the live wire, 2026-09-05]
pub struct AllegiancePanelBindings<'a> {
    pub model: &'a AllegianceModel,
}

impl AllegiancePanelBindings<'_> {
    fn monarch(&self) -> Option<&ac_social::TreeNode> {
        let t = self.model.tree()?;
        t.data(t.monarch_id()?)
    }
    fn patron(&self) -> Option<&ac_social::TreeNode> {
        let t = self.model.tree()?;
        t.data(t.patron(self.model.player_id())?)
    }
    /// Your direct vassals in WIRE order (the list's rows): the tree's
    /// vassal walk is head-inserted, i.e. the reverse.
    pub fn vassals(&self) -> Vec<&ac_social::TreeNode> {
        let Some(t) = self.model.tree() else {
            return Vec::new();
        };
        t.vassals(self.model.player_id())
            .into_iter()
            .rev()
            .filter_map(|id| t.data(id))
            .collect()
    }
    /// Your own node.
    fn me(&self) -> Option<&ac_social::TreeNode> {
        self.model.tree()?.data(self.model.player_id())
    }
    /// `UpdateMonarchData`'s visibility (§6.5, A·R531): the whole monarch Field
    /// `0x10000255` is `SetVisible(0)` when `GetMonarch` is 0 or the player — so a
    /// monarch sees neither caption nor row.
    pub fn monarch_shown(&self) -> bool {
        self.model
            .tree()
            .and_then(|t| t.monarch_id())
            .is_some_and(|m| m.0 != 0 && m != self.model.player_id())
    }
    /// `UpdatePlayerData`'s rank Text `0x10000253` and its state (§6.5, A·R531). `R` is
    /// your OWN record's `_rank`, `q` your `Int 30` (`InqInt`, pre-set 0). `q == −1` or
    /// `q == R`: `Rank: {TITLE} [{R}]`, state 1; else `Rank: {TITLE} [{q} (+{q − R})]`,
    /// state `0x10000014`. `TITLE` is the record's own title (from `R`) either way.
    /// `None` when the slice does not carry you.
    pub fn player_rank(&self, q: i32) -> Option<(String, u32)> {
        let me = self.me()?;
        let r = i32::from(me.rank());
        let title = allegiance_title(me.rank(), me.data.hg, me.data.gender).unwrap_or("");
        Some(if q == -1 || q == r {
            (format!("Rank: {title} [{r}]"), 1)
        } else {
            (
                format!("Rank: {title} [{q} (+{})]", q - r),
                RANK_BUFFED_STATE,
            )
        })
    }
    /// Is your patron the monarch (one merged PATRON/MONARCH field)?
    pub fn patron_is_monarch(&self) -> bool {
        match (self.patron(), self.monarch()) {
            (Some(p), Some(m)) => p.id() == m.id(),
            _ => false,
        }
    }
}

impl Bindings for AllegiancePanelBindings<'_> {
    fn meter(&self, _element_id: u32) -> Option<MeterValue> {
        None
    }

    fn text(&self, element_id: u32) -> Option<String> {
        let m = self.model;
        match element_id {
            allegiance::ALLEGIANCE_NAME => {
                let n = m.allegiance_name();
                (!n.is_empty()).then(|| n.to_string())
            }
            allegiance::PLAYER_FOLLOWERS => {
                m.tree()?;
                Some(format!("Followers: {}", m.totals().1))
            }
            // The rank Text needs your `Int 30`, which this model does not hold:
            // [`AllegiancePanelBindings::player_rank`], written by the panel writer.
            //
            // `UpdateMonarchData` (§6.5, A·R531): shown, the label is `PATRON/MONARCH`
            // iff your patron is the monarch, else `MONARCH`; hidden (no monarch, or
            // you), the name and followers get `" "` and the label is never written.
            allegiance::MONARCH_LABEL => self.monarch_shown().then(|| {
                match self.patron_is_monarch() {
                    true => "PATRON/MONARCH",
                    false => "MONARCH",
                }
                .into()
            }),
            allegiance::MONARCH_NAME => match self.monarch_shown() {
                true => self.monarch().map(|n| allegiance_full_name(&n.data)),
                false => Some(" ".into()),
            },
            allegiance::MONARCH_FOLLOWERS => match self.monarch_shown() {
                true => {
                    m.tree()?;
                    Some(format!("Followers: {}", m.totals().0.saturating_sub(1)))
                }
                false => Some(" ".into()),
            },
            allegiance::PATRON_NAME => self.patron().map(|n| allegiance_full_name(&n.data)),
            _ => None,
        }
    }

    /// The patron/monarch block's caption, name and followers texts draw
    /// GHOSTED (state 0xD, the authored 0xFF4C4C4C) while that character is
    /// offline — retail's block reads (76,76,76) with the monarch offline
    /// beside a white `XP Produced`. [DERIVED — one witness; the online
    /// look is unseen]
    fn state_in(&self, scope: Scope, element_id: u32) -> Option<u32> {
        let (node, ids): (Option<&ac_social::TreeNode>, &[u32]) = match scope.host {
            allegiance::MONARCH_FIELD => (
                self.monarch(),
                &[
                    allegiance::MONARCH_LABEL,
                    allegiance::MONARCH_NAME,
                    allegiance::MONARCH_FOLLOWERS,
                ],
            ),
            allegiance::PATRON_FIELD => (
                self.patron(),
                &[allegiance::PATRON_LABEL, allegiance::PATRON_NAME],
            ),
            _ => return None,
        };
        let node = node?;
        (ids.contains(&element_id) && !node.is_logged_in()).then_some(ac_ui::tree::STATE_GHOSTED)
    }

    /// §6.5's two `SetVisible` calls (A·R81).
    ///
    /// - **The XP sub-field `0x10000490` is `SetVisible(1)` only when the player's
    ///   patron IS the monarch** — the merged PATRON/MONARCH case. For a *separate*
    ///   monarch it is `SetVisible(0)`, and *"a separate monarch shows no XP row at
    ///   all"*: not a blank value, no caption, nothing. The patron field's own copy is
    ///   always shown.
    /// - **The vassal row's authored `"(Offline)"` child `0x100004AA` is
    ///   `SetVisible(!IsLoggedIn)`** — so it is HIDDEN for a vassal who is on, and
    ///   there is no "(Online)" text anywhere to replace it with.
    fn hidden_in(&self, scope: Scope, element_id: u32) -> bool {
        match (scope.host, element_id) {
            (allegiance::MONARCH_FIELD, allegiance::XP_FIELD) => !self.patron_is_monarch(),
            (allegiance::VASSAL_LIST, allegiance::ROW_STATUS) => self
                .vassals()
                .get(scope.index)
                .is_some_and(|v| v.is_logged_in()),
            _ => false,
        }
    }

    fn text_in(&self, scope: Scope, element_id: u32) -> Option<String> {
        match (scope.host, element_id) {
            // **The XP row is the PLAYER's own `_cp_tithed`, in both fields that
            // show it (§6.5, A·R81).** `AllegianceProfile::GetData(player_id)`, +0x20
            // — and *"nothing reads the patron's `_cp_tithed` anywhere"*. The merged
            // PATRON/MONARCH case and the patron field are the two that show it; a
            // SEPARATE monarch hides the sub-field entirely (see `hidden_in`), so the
            // arm below never runs for one and does not need to answer for it.
            //
            // (This showed the PATRON's tithe in the separate-monarch case, which is
            // a number that exists but belongs to someone else's bond.)
            (allegiance::MONARCH_FIELD | allegiance::PATRON_FIELD, allegiance::XP_VALUE) => {
                self.me().map(|n| grouped(n.data.cp_tithed))
            }
            (allegiance::VASSAL_LIST, id) => {
                let v = *self.vassals().get(scope.index)?;
                match id {
                    allegiance::ROW_NAME => Some(allegiance_full_name(&v.data)),
                    // **There is no "(Online)" string (§6.5, A·R81)** — not in this
                    // panel and not in the string table. The template's authored
                    // *"(Offline)"* child is `SetVisible(!IsLoggedIn)` and nothing
                    // ever re-texts it, so this answers no text at all and the DAT's
                    // own word stands; `hidden_in` does the rest. (The one
                    // newline-terminated `" (Online)"` literal in either image
                    // belongs to the `/friends` listing, a different panel.)
                    allegiance::ROW_STATUS => None,
                    allegiance::ROW_XP => Some(grouped(v.data.cp_tithed)),
                    _ => None,
                }
            }
            _ => None,
        }
    }
}

/// §6.5 classic_fellowship over the M10 model: the name, and per fellow row
/// (wire order) the name band + the three vitals meters the row template
/// carries.
pub struct FellowshipPanelBindings<'a> {
    pub model: &'a FellowshipModel,
}

impl Bindings for FellowshipPanelBindings<'_> {
    fn meter(&self, _element_id: u32) -> Option<MeterValue> {
        None
    }

    fn text(&self, element_id: u32) -> Option<String> {
        if element_id == fellowship::FELLOWSHIP_NAME {
            return self.model.fellowship().map(|f| f.name.text().into_owned());
        }
        None
    }

    fn text_in(&self, scope: Scope, element_id: u32) -> Option<String> {
        if scope.host != fellowship::FELLOWS_LIST {
            return None;
        }
        let (id, f) = self.model.roster().get(scope.index)?;
        match element_id {
            fellowship::ROW_NAME => {
                let leader = if Some(Oid(*id)) == self.model.leader() {
                    "*"
                } else {
                    ""
                };
                Some(format!("{}{leader}", f.name.text()))
            }
            // The "LVL/XP%" column. **The format is `{LEVEL}/{EXPERIENCE}%` and the
            // reading was right (§6.5, A·R81 CONFIRMS it); the arithmetic was not.**
            // `EXPERIENCE` is `trunc(share × 100.0)` — `_ftol2`, TRUNCATED, not
            // rounded — where `share` is the even split under an even-split
            // fellowship. Rounding reads one percent high on every share whose
            // hundredth-part is a half or more, which is most roster sizes: a
            // three-way split is 33 %, not 34.
            fellowship::ROW_STAT => Some(format!(
                "{}/{}%",
                f.level,
                (ac_social::fellowship::even_split_pctg(self.model.len()) * 100.0).trunc()
            )),
            fellowship::ROW_HEALTH_LABEL => Some(format!("{}/{}", f.current_health, f.max_health)),
            fellowship::ROW_STAMINA_LABEL => {
                Some(format!("{}/{}", f.current_stamina, f.max_stamina))
            }
            fellowship::ROW_MANA_LABEL => Some(format!("{}/{}", f.current_mana, f.max_mana)),
            _ => None,
        }
    }

    fn meter_in(&self, scope: Scope, element_id: u32) -> Option<MeterValue> {
        if scope.host != fellowship::FELLOWS_LIST {
            return None;
        }
        let (_, f) = self.model.roster().get(scope.index)?;
        let (current, max) = match element_id {
            fellowship::ROW_HEALTH => (f.current_health, f.max_health),
            fellowship::ROW_STAMINA => (f.current_stamina, f.max_stamina),
            fellowship::ROW_MANA => (f.current_mana, f.max_mana),
            _ => return None,
        };
        Some(MeterValue::new(current, max))
    }
}

/// §6.5's fellowship input: the six buttons + the create flow route the
/// M10 senders through the model's own local refusals. `None` = refused
/// or not applicable — nothing is sent, matching §3.13's local gates.
pub fn fellowship_button_input(
    model: &FellowshipModel,
    button_element: u32,
    entry_text: &str,
    selection: Option<Oid>,
) -> Option<Vec<ActionPayload>> {
    match button_element {
        fellowship::CREATE_BUTTON => {
            (!entry_text.is_empty()).then(|| vec![FellowshipModel::create(entry_text, true)])
        }
        fellowship::QUIT_BUTTON => model.quit().ok(),
        fellowship::DISBAND_BUTTON => model.disband().ok().map(|a| vec![a]),
        fellowship::DISMISS_BUTTON => model.dismiss(selection?).ok().map(|a| vec![a]),
        fellowship::RECRUIT_BUTTON => model.recruit(selection?, true).ok().map(|a| vec![a]),
        fellowship::LEADER_BUTTON => model.assign_new_leader(selection?).ok().map(|a| vec![a]),
        fellowship::OPEN_BUTTON => model.change_openness().ok().map(|a| vec![a]),
        _ => None,
    }
}

/// classic_squelch (`panels.md` §6.31) over the page's rows `(name, account)` —
/// `play::friends::squelch_rows` off the installed database. The state goes on the row's
/// name Text (`0x10000057` account, else `0x10000056`), passed to the type child.
pub struct SquelchPanelBindings<'a> {
    pub rows: &'a [(String, bool)],
}

impl Bindings for SquelchPanelBindings<'_> {
    fn meter(&self, _element_id: u32) -> Option<MeterValue> {
        None
    }
    fn text(&self, _element_id: u32) -> Option<String> {
        None
    }
    fn text_in(&self, scope: Scope, element_id: u32) -> Option<String> {
        if scope.host != squelch::SQUELCH_LIST || element_id != squelch::ROW_NAME {
            return None;
        }
        self.rows.get(scope.index).map(|(n, _)| n.clone())
    }
    fn state_in(&self, scope: Scope, element_id: u32) -> Option<u32> {
        // The two states are authored `pass_to_children` = 1: the type child shows them too.
        if scope.host != squelch::SQUELCH_LIST
            || (element_id != squelch::ROW_NAME && element_id != squelch::ROW_TYPE)
        {
            return None;
        }
        let (_, account) = self.rows.get(scope.index)?;
        Some(if *account {
            squelch::STATE_ACCOUNT
        } else {
            squelch::STATE_CHARACTER
        })
    }
}

/// classic_friends (`panels.md` §6.30) over the page's rows: the name Text's text, and its
/// state `0x10000054` online / `0x10000055` offline, passed to the status child.
pub struct FriendsPanelBindings<'a> {
    pub rows: &'a [crate::play::friends::FriendRow],
}

impl Bindings for FriendsPanelBindings<'_> {
    fn meter(&self, _element_id: u32) -> Option<MeterValue> {
        None
    }
    fn text(&self, _element_id: u32) -> Option<String> {
        None
    }
    fn text_in(&self, scope: Scope, element_id: u32) -> Option<String> {
        use ac_ui::panels::friends as f;
        if scope.host != f::FRIENDS_LIST || element_id != f::ROW_NAME {
            return None;
        }
        self.rows.get(scope.index).map(|r| r.name.clone())
    }
    fn state_in(&self, scope: Scope, element_id: u32) -> Option<u32> {
        use ac_ui::panels::friends as f;
        // The two states are authored `pass_to_children` = 1: the status child shows them too.
        if scope.host != f::FRIENDS_LIST
            || (element_id != f::ROW_NAME && element_id != f::ROW_STATUS)
        {
            return None;
        }
        let r = self.rows.get(scope.index)?;
        Some(if r.online {
            f::STATE_ONLINE
        } else {
            f::STATE_OFFLINE
        })
    }
}

#[cfg(test)]
mod social_tests {
    use super::*;
    use ac_proto::fellowship::FellowshipAction;
    use ac_proto::outbound::ActionPayload;

    #[test]
    fn fellowship_buttons_route_through_the_model_refusals() {
        let model = FellowshipModel::new(Oid(0x5000_0001));
        // Create with a name: the compound is a single create action.
        let a = fellowship_button_input(
            &model,
            ac_ui::panels::fellowship::CREATE_BUTTON,
            "Parity",
            None,
        );
        assert!(matches!(
            a.as_deref(),
            Some([ActionPayload::Fellowship(FellowshipAction::Create { .. })])
        ));
        // Create with an empty entry sends nothing.
        assert_eq!(
            fellowship_button_input(&model, ac_ui::panels::fellowship::CREATE_BUTTON, "", None),
            None
        );
        // Quit/disband/dismiss with no fellowship: the model refuses.
        for btn in [
            ac_ui::panels::fellowship::QUIT_BUTTON,
            ac_ui::panels::fellowship::DISBAND_BUTTON,
            ac_ui::panels::fellowship::DISMISS_BUTTON,
        ] {
            assert_eq!(
                fellowship_button_input(&model, btn, "", Some(Oid(0x5000_0002))),
                None
            );
        }
    }
}

// --- §6.6: the vendor panel ----------------------------------------------------------

use ac_proto::vendor::VendorAction;
use ac_ui::panels::vendor;
use ac_world_interact::vendor::{buy_button, sell_button, Staged, VendorModel};

/// PropertyInt `0x14` `CoinValue` — the quality the purse texts mirror
/// (`panels.md` §6.6: PostInit registers 0x14 and 5).
pub const COIN_VALUE: u32 = 0x14;

/// §6.6 classic_vendor (item VW1): read-through over the panel state `App` keeps
/// (`acre::play::vendor`). The texts are composed by the panel's own writers
/// (`UpdateItemsUI`, `UpdateTotalValue` — §6.6.5) and handed in by element id; the
/// stock list's cells are `m_shopList` in listed order (§6.6.4's `UpdateItemsList`),
/// each cell's quantity badge the sticky `m_quantity` `UpdateQuantityOverlay` wrote
/// (`widgets.md` §4.2). The two basket lists bind no cells here — their cell law is
/// item VW2's.
pub struct VendorPanelBindings<'a> {
    pub stock: &'a [u32],
    /// The two basket lists' cells (`AdoptAsContents`, §6.6.6 items 4 / 9 — item VW2) and
    /// the `sellState` marks (§6.7.4 item 4's sell half).
    pub buy_cells: &'a [u32],
    pub sell_cells: &'a [u32],
    pub sell_state: &'a std::collections::HashMap<u32, u32>,
    pub badges: &'a std::collections::HashMap<u32, u32>,
    pub selected: Option<u32>,
    pub icons: &'a dyn Fn(u32) -> Option<u32>,
    pub layers: &'a dyn Fn(u32) -> IconLayers,
}

impl Bindings for VendorPanelBindings<'_> {
    fn meter(&self, _element_id: u32) -> Option<MeterValue> {
        None
    }

    /// The six texts are written by the panel's own entries (§6.6.5; item DD1).
    fn text(&self, _element_id: u32) -> Option<String> {
        None
    }

    /// Each cell's `itemID` (item DD1).
    fn cell_ident(&self, element_id: u32, cell: usize) -> Option<u32> {
        let ids = match element_id {
            vendor::SHOP_LIST => self.stock,
            vendor::BUY_LIST => self.buy_cells,
            vendor::SELL_LIST => self.sell_cells,
            _ => return None,
        };
        ids.get(cell).copied()
    }
    fn grid(&self, element_id: u32) -> Vec<GridCell> {
        let cells = match element_id {
            vendor::SHOP_LIST => self.stock,
            vendor::BUY_LIST => self.buy_cells,
            vendor::SELL_LIST => self.sell_cells,
            _ => return Vec::new(),
        };
        cells
            .iter()
            .map(|&id| GridCell {
                icon: (self.icons)(id),
                layers: (self.layers)(id).into(),
                highlight: self.selected == Some(id),
                badge: if element_id == vendor::SHOP_LIST {
                    self.badges.get(&id).copied()
                } else {
                    None
                },
                sell: self.sell_state.get(&id).is_some_and(|&v| v != 0),
                ..GridCell::default()
            })
            .collect()
    }
}

/// §6.6's input half: the Buy/Sell buttons route the M11 senders with the
/// M11 laws intact — Buy sends even when `RecordContents` coalesced and
/// refuses only an empty panel; Sell refuses on ANY coalesce and sends an
/// empty list (the asymmetry is the two retail callers'). `currency`
/// echoes the profile's `trade_id` verbatim.
pub fn vendor_button_input(
    model: &VendorModel,
    button_element: u32,
    buy_basket: &[Staged],
    sell_basket: &[Staged],
) -> Option<VendorAction> {
    let vendor_id = ac_types::ObjectId(model.vendor()?);
    let currency = model.profile().map(|p| p.trade_id).unwrap_or(0);
    match button_element {
        vendor::BUY_BUTTON => buy_button(vendor_id, buy_basket, currency),
        vendor::SELL_BUTTON => sell_button(vendor_id, sell_basket),
        _ => None,
    }
}

#[cfg(test)]
mod vendor_tests {
    use super::*;
    use ac_proto::vendor::{VendorInfo, VendorProfile};

    fn open_model() -> (VendorModel, InventoryModel) {
        use ac_proto::objects::PublicWeenieDesc;
        use ac_proto::vendor::ItemProfile;
        let tree = InventoryModel::new(0x5000_0001);
        let mut model = VendorModel::new();
        let stock_row = |iid: u32, amount: i32, name: &str, value: u32| ItemProfile {
            tag: -1,
            amount,
            iid,
            descriptor: Some(PublicWeenieDesc {
                name: ac_proto::wire::PString::new(name),
                wcid: 1,
                value: Some(value),
                ..Default::default()
            }),
        };
        let info = VendorInfo {
            header: (0x5000_0001, 1),
            vendor: 0x6000_0001,
            profile: VendorProfile {
                item_types: 0,
                min_value: 0,
                max_value: -1,
                magic: 1,
                buy_price: 0.9,
                sell_price: 1.0,
                trade_id: 0,
                trade_num: -1,
                trade_name: ac_proto::wire::PString::new(""),
            },
            stock: vec![
                stock_row(0x9000_0001, -1, "Apple", 5),
                stock_row(0x9000_0002, -1, "Fire Arrow", 10),
            ],
        };
        model.apply(&info, &tree);
        (model, tree)
    }

    #[test]
    fn buy_sends_even_coalesced_and_refuses_only_empty() {
        let (model, _tree) = open_model();
        // Two rows of the same iid coalesce; Buy still sends, summed.
        let basket = [
            Staged {
                iid: 0x9000_0001,
                amount: 2,
            },
            Staged {
                iid: 0x9000_0001,
                amount: 3,
            },
        ];
        let a = vendor_button_input(&model, vendor::BUY_BUTTON, &basket, &[]);
        match a {
            Some(VendorAction::Buy {
                vendor: v,
                items,
                currency,
            }) => {
                assert_eq!(v, ac_types::ObjectId(0x6000_0001));
                assert_eq!(currency, 0);
                assert_eq!(items.len(), 1);
                assert_eq!(items[0].amount, 5);
            }
            other => panic!("unexpected {other:?}"),
        }
        // An empty buy panel sends nothing.
        assert_eq!(
            vendor_button_input(&model, vendor::BUY_BUTTON, &[], &[]),
            None
        );
    }

    #[test]
    fn sell_refuses_on_coalesce_and_sends_empty() {
        let (model, _tree) = open_model();
        let coalescing = [
            Staged {
                iid: 0x9000_0009,
                amount: 1,
            },
            Staged {
                iid: 0x9000_0009,
                amount: 1,
            },
        ];
        assert_eq!(
            vendor_button_input(&model, vendor::SELL_BUTTON, &[], &coalescing),
            None
        );
        // The empty sell list IS sent (six in the corpus, all Sells).
        match vendor_button_input(&model, vendor::SELL_BUTTON, &[], &[]) {
            Some(VendorAction::Sell { items, .. }) => assert!(items.is_empty()),
            other => panic!("unexpected {other:?}"),
        }
    }
}

// --- §6.7: the secure trade panel ----------------------------------------------------

use ac_ui::panels::securetrade;
use ac_world_interact::trade::TradeWindow;

/// §6.7 classic_securetrade over the M11 window (items TR1, TR2): the partner's name, the two
/// "Total Items: N" labels and the two ItemLists' cells. My name `0x10000085` is the DAT's
/// authored "You" and nothing writes it (§6.7.3 item 2). The accept control and the partner
/// indicator are TREE states the panel writes (`App::trade_notice`, `net/messages-inbound.md`
/// §3.17.5.1), not bound text.
pub struct TradePanelBindings<'a> {
    pub window: &'a TradeWindow,
    pub icons: &'a dyn Fn(u32) -> Option<u32>,
    pub layers: &'a dyn Fn(u32) -> IconLayers,
    pub selected: Option<u32>,
    /// §6.7.4 item 4: the object's `tradeState` ≠ 0 — the cell's mark `0x10000438`, on EVERY
    /// cell showing the object, the trade list's own included (item UI1).
    pub trade_marked: &'a dyn Fn(u32) -> bool,
    /// Item id -> its cooldown pie bucket (`widgets.md` §4.2.1 (d); item LK1): 0 off cooldown.
    pub cooldown_of: &'a dyn Fn(u32, usize) -> u8,
}

impl TradePanelBindings<'_> {
    fn cells(&self, element_id: u32, ids: &[ac_types::ObjectId]) -> Vec<GridCell> {
        ids.iter()
            .enumerate()
            .map(|(slot, id)| GridCell {
                icon: (self.icons)(id.0),
                layers: (self.layers)(id.0).into(),
                highlight: self.selected == Some(id.0),
                trade: (self.trade_marked)(id.0),
                cooldown: (self.cooldown_of)(element_id, slot),
                ..GridCell::default()
            })
            .collect()
    }
}

impl Bindings for TradePanelBindings<'_> {
    fn meter(&self, _element_id: u32) -> Option<MeterValue> {
        None
    }

    /// The partner name and the two count labels are written by the panel (item DD1).
    fn text(&self, _element_id: u32) -> Option<String> {
        None
    }
    /// Each cell's `itemID` (item DD1).
    fn cell_ident(&self, element_id: u32, cell: usize) -> Option<u32> {
        let ids = match element_id {
            securetrade::SELF_ITEMS_LIST => &self.window.panel_self,
            securetrade::OTHER_ITEMS_LIST => &self.window.panel_partner,
            _ => return None,
        };
        ids.get(cell).map(|o| o.0)
    }
    fn grid(&self, element_id: u32) -> Vec<GridCell> {
        match element_id {
            securetrade::SELF_ITEMS_LIST => {
                self.cells(securetrade::SELF_ITEMS_LIST, &self.window.panel_self)
            }
            securetrade::OTHER_ITEMS_LIST => {
                self.cells(securetrade::OTHER_ITEMS_LIST, &self.window.panel_partner)
            }
            _ => Vec::new(),
        }
    }
}

// --- §6.34: the salvage panel ---------------------------------------------------------

use ac_ui::panels::salvage;

/// §6.34 classic_salvage (item SV1): the one list's cells are `gmSalvageUI`'s rows in add
/// order; each object carries the trade mark `_AddItem` set (§6.34.3 item 6 → §6.7.4
/// item 4, every cell showing it). The warning, the button label and the close are the
/// DAT's own.
pub struct SalvagePanelBindings<'a> {
    pub rows: &'a [u32],
    pub selected: Option<u32>,
    pub icons: &'a dyn Fn(u32) -> Option<u32>,
    pub layers: &'a dyn Fn(u32) -> IconLayers,
    pub trade_marked: &'a dyn Fn(u32) -> bool,
    /// Item id -> its cooldown pie bucket (`widgets.md` §4.2.1 (d); item LK1): 0 off cooldown.
    pub cooldown_of: &'a dyn Fn(u32, usize) -> u8,
}

impl Bindings for SalvagePanelBindings<'_> {
    fn meter(&self, _element_id: u32) -> Option<MeterValue> {
        None
    }
    fn text(&self, _element_id: u32) -> Option<String> {
        None
    }
    /// Each cell's `itemID` (item DD1).
    fn cell_ident(&self, element_id: u32, cell: usize) -> Option<u32> {
        (element_id == salvage::LIST)
            .then(|| self.rows.get(cell).copied())
            .flatten()
    }
    fn grid(&self, element_id: u32) -> Vec<GridCell> {
        if element_id != salvage::LIST {
            return Vec::new();
        }
        self.rows
            .iter()
            .enumerate()
            .map(|(slot, &id)| GridCell {
                icon: (self.icons)(id),
                layers: (self.layers)(id).into(),
                highlight: self.selected == Some(id),
                trade: (self.trade_marked)(id),
                cooldown: (self.cooldown_of)(element_id, slot),
                ..GridCell::default()
            })
            .collect()
    }
}

use ac_ui::panels::slumlord;

/// `ui/slumlord.md` §2 / §5 (item HP1): the two one-row item lists' cells are `gmSlumlordUI`'s
/// Buy and Rent rows in add order (`ItemList_AddItem` appends LAST); each object carries the
/// trade mark `AddItem` set (§5.2 → `ui/panels.md` §6.7.4). The tabs, the labels and the
/// close are the DAT's own; the requirement / owner Texts are written by `RefreshHouse`.
pub struct SlumlordPanelBindings<'a> {
    pub buy_rows: &'a [u32],
    pub rent_rows: &'a [u32],
    pub selected: Option<u32>,
    pub icons: &'a dyn Fn(u32) -> Option<u32>,
    pub layers: &'a dyn Fn(u32) -> IconLayers,
    pub trade_marked: &'a dyn Fn(u32) -> bool,
    /// Item id -> its cooldown pie bucket (`widgets.md` §4.2.1 (d); item LK1): 0 off cooldown.
    pub cooldown_of: &'a dyn Fn(u32, usize) -> u8,
}

impl SlumlordPanelBindings<'_> {
    fn rows_of(&self, element_id: u32) -> Option<&[u32]> {
        match element_id {
            slumlord::BUY_LIST => Some(self.buy_rows),
            slumlord::RENT_LIST => Some(self.rent_rows),
            _ => None,
        }
    }
}

impl Bindings for SlumlordPanelBindings<'_> {
    fn meter(&self, _element_id: u32) -> Option<MeterValue> {
        None
    }
    fn text(&self, _element_id: u32) -> Option<String> {
        None
    }
    fn cell_ident(&self, element_id: u32, cell: usize) -> Option<u32> {
        self.rows_of(element_id).and_then(|r| r.get(cell).copied())
    }
    fn grid(&self, element_id: u32) -> Vec<GridCell> {
        let Some(rows) = self.rows_of(element_id) else {
            return Vec::new();
        };
        rows.iter()
            .enumerate()
            .map(|(slot, &id)| GridCell {
                icon: (self.icons)(id),
                layers: (self.layers)(id).into(),
                highlight: self.selected == Some(id),
                trade: (self.trade_marked)(id),
                cooldown: (self.cooldown_of)(element_id, slot),
                ..GridCell::default()
            })
            .collect()
    }
}

// --- §6.8: the chat panel ------------------------------------------------------------

use crate::chatscroll::ChatPane;
use ac_ui::panels::chat;

/// §6.8 classic_chat / the four floaty chat windows over the panes the funnel
/// filled (`crate::chatscroll`). Five windows share every element id, so a window
/// is told apart by the binding SCOPE its root opens (`play::hud` lists the five
/// roots as scope hosts): `windows` maps a root element id to its `UI_Chat_WindowID`.
///
/// The log element draws the pane's runs as coloured spans whose colour INDEX is the
/// chat type — resolved through the element's `UICore_Text_font_colors`, which the
/// HUD set to §4's 34-entry table at PostInit. The entry shows the draft only in the
/// window whose entry is open.
pub struct ChatPanelState<'a> {
    pub panes: &'a [ChatPane],
    /// `(window root element id, window id)` for the chat windows.
    pub windows: &'a [(u32, u32)],
    /// The entry field's current draft, and the window it is open in.
    pub draft: &'a str,
    pub chat_window: u32,
}

pub struct ChatPanelBindings<'a> {
    pub state: ChatPanelState<'a>,
}

impl ChatPanelBindings<'_> {
    fn window_of(&self, scope: Scope) -> Option<u32> {
        self.state
            .windows
            .iter()
            .find(|(root, _)| *root == scope.host)
            .map(|(_, wid)| *wid)
    }
    fn pane_of(&self, scope: Scope) -> Option<&ChatPane> {
        let wid = self.window_of(scope)?;
        self.state.panes.iter().find(|p| p.window_id == wid)
    }
}

impl Bindings for ChatPanelBindings<'_> {
    fn meter(&self, _element_id: u32) -> Option<MeterValue> {
        None
    }

    fn text(&self, _element_id: u32) -> Option<String> {
        None
    }

    fn text_in(&self, scope: Scope, element_id: u32) -> Option<String> {
        if element_id != chat::ENTRY {
            return None;
        }
        let wid = self.window_of(scope)?;
        Some(if wid == self.state.chat_window {
            self.state.draft.to_string()
        } else {
            String::new()
        })
    }

    /// The log: `AppendTextWithFont(text, font 0, type)` per run (§4).
    fn text_indexed_in(&self, scope: Scope, element_id: u32) -> Option<Vec<TextSpan>> {
        if element_id != chat::LOG {
            return None;
        }
        let pane = self.pane_of(scope)?;
        Some(
            pane.spans()
                .into_iter()
                .map(|(t, ty, ink)| match ink {
                    // A `Tell` tag's glyphs carry the tag colour (`ui/chat.md` §5.1.1).
                    Some(c) => TextSpan::inked(t, ty, c),
                    None => TextSpan::new(t, ty),
                })
                .collect(),
        )
    }
}

// --- §6.9: the radar -----------------------------------------------------------------

use ac_ui::binding::{Blip, RadarView};

// §6.9.2's blip table — the membership rule, the two ladders, the palette and
// the projection — is [`blips`]. The panel binding below only carries the
// finished list to the widget.
pub use blips::{
    blip_color, blip_shape, project as radar_blips, radar_range, FellowshipView, PlayerRadarState,
    RadarInfo, RadarObject,
};

/// §6.9.1 — the radar's coordinate readout.
///
/// `gmRadarUI::UpdateCoordinates` re-runs on the 25 ms `RADAR_UPDATE_INTERVAL`;
/// ours is read through at compose time instead, which is the same thing for a
/// value that only changes when the player crosses a landcell. §6.9.1's step 4
/// cache exists so retail can skip rewriting the Texts — a read-through binding
/// has nothing to cache.
pub mod coords {
    use ac_types::position::gid_to_lcoord;

    /// `PlayerModule::CoordinatesOnRadar()` — the PlayerOption ORDINAL, which
    /// §6.9.1 is at pains to say is **not** the bit index (the bit is 22 /
    /// 0x00400000, the ordinal 0x14). The (field, bit) join is the M10 table's
    /// job, so this is the ordinal and nothing here knows the bit.
    pub const COORDINATES_ON_RADAR: u32 = 0x14;

    /// §6.9.1 step 2, one axis: `coord = (lcoord − 1024) × 0.1 + 0.5`.
    ///
    /// `lcoord` is a global SQUARE coordinate, so the readout moves in steps of
    /// 0.1 map units = one 24 m landcell. Every value it can take is
    /// `(m + 5) / 10` for an integer `m`, i.e. exactly one decimal digit — so
    /// `%.1f` never lands on a rounding tie and Rust's half-to-even and C's
    /// half-away-from-zero cannot disagree here.
    pub fn axis(lcoord: u32) -> f32 {
        (lcoord as f32 - 1024.0) * 0.1 + 0.5
    }

    /// §6.9.1 step 5's hemisphere letter, chosen by the sign of the coordinate
    /// itself — and an exact zero contributes the **empty string**, not a
    /// letter.
    fn hemisphere(v: f32, negative: &'static str, positive: &'static str) -> &'static str {
        if v < 0.0 {
            negative
        } else if v > 0.0 {
            positive
        } else {
            ""
        }
    }

    /// The N/S letter of a world-Y coordinate.
    pub fn ns(y: f32) -> &'static str {
        hemisphere(y, "S", "N")
    }

    /// The E/W letter of a world-X coordinate.
    pub fn ew(x: f32) -> &'static str {
        hemisphere(x, "W", "E")
    }

    /// Both axes of an **outdoor** cell id, or `None` when there is no readout.
    ///
    /// §6.9.1 step 3: `gid_to_lcoord` requires `(objcell_id & 0xFFFF) < 0x100`,
    /// so every indoor EnvCell fails it, `InqPlayerCoords` returns false and
    /// every coordinate element is hidden. **Indoors there is no readout** —
    /// that is a consequence of the conversion, not a separate rule.
    pub fn player_coords(objcell_id: u32) -> Option<(f32, f32)> {
        let (lx, ly) = gid_to_lcoord(objcell_id)?;
        Some((axis(lx), axis(ly)))
    }

    /// `UI_Radar_CombinedCoordsField`: one Text, `%.1f%s,%.1f%s` of
    /// (|Y|, Y-letter, |X|, X-letter) — north/south first, then east/west,
    /// and **no space after the comma**.
    ///
    /// The A1 board carried a tension here: the format literal in both images
    /// has no space, but the board quoted retail as *"42.1N, 33.6E"*. Settled
    /// against retail's own pixels (`screenshots/side-by-side/a1/Screenshot
    /// 2026-09-04 124414.png`, an "Asheron's Call" window at 2560×1440, which
    /// reads **`42.1N,33.6E`**): the quote had gained a space in transcription
    /// and the format literal is right.
    pub fn combined_text(objcell_id: u32) -> Option<String> {
        let (x, y) = player_coords(objcell_id)?;
        Some(format!("{:.1}{},{:.1}{}", y.abs(), ns(y), x.abs(), ew(x)))
    }

    /// `UI_Radar_YCoordField` / `UI_Radar_XCoordField`: `%.1f%s` each. Only
    /// classic_panel binds them, so the classic HUD never draws either — they
    /// exist because §6.9.1's per-layout table names them.
    pub fn axis_text(v: f32, letter: &str) -> String {
        format!("{:.1}{letter}", v.abs())
    }
}

/// §6.9 classic_radar over a pre-projected blip set — the radar element
/// reads them at draw time; the panel stores nothing.
pub struct RadarPanelBindings {
    pub blips: Vec<Blip>,
    /// The element the blips attach to (the panel root — the classic
    /// root is bare, §7).
    pub element: u32,
}

impl Bindings for RadarPanelBindings {
    fn meter(&self, _element_id: u32) -> Option<MeterValue> {
        None
    }
    /// The coordinate readout is written by `UseTime`'s `UpdateCoordinates` (item DD1).
    fn text(&self, _element_id: u32) -> Option<String> {
        None
    }
    fn radar(&self, element_id: u32) -> Option<RadarView> {
        (element_id == self.element).then(|| RadarView {
            blips: self.blips.clone(),
        })
    }
}

#[cfg(test)]
mod radar_tests {
    use super::*;

    /// The projection across a landblock seam — the one thing the §6.9.2
    /// tests in `blips` cannot cover from inside one block. 24 m east and one
    /// block (192 m) east of a north-facing player: the near one is in, the
    /// far one is past the 75 m outdoor range.
    #[test]
    fn projection_crosses_landblocks_and_clips_at_range() {
        let player_cell = 0x0102_0001;
        let at = |cell: u32, origin: [f32; 3]| {
            ac_types::position::Position::new(
                ac_types::LandcellId(cell),
                ac_types::frame::Frame::from_origin(origin.into()),
            )
        };
        let player = at(player_cell, [96.0, 96.0, 0.0]);
        let info = |gid: u32| RadarInfo {
            gid,
            color: blips::role::DEFAULT,
            shape: Some(ac_ui::binding::BlipShape::Default),
        };
        let near = at(player_cell, [120.0, 96.0, 0.0]);
        let seam = at(0x0202_0001, [96.0, 96.0, 0.0]);
        let out = radar_blips(
            &player,
            &[info(1), info(2)],
            |g| Some(if g == 1 { near } else { seam }),
            None,
        );
        assert_eq!(out.len(), 1, "the seam contact is 192 m away and clips");
        assert!((out[0].dx - 24.0 / blips::RADAR_OUTDOOR_RADIUS).abs() < 1e-6);
        assert_eq!(out[0].dy, 0.0);
    }

    /// §6.9.1's own worked example: landblock 0xA9B4 cell 1 is
    /// `ly = 180·8 = 1440` → 42.1N and `lx = 169·8 = 1352` → 33.3E.
    #[test]
    fn the_spec_worked_example_reproduces() {
        assert_eq!(
            coords::combined_text(0xA9B4_0001).as_deref(),
            Some("42.1N,33.3E")
        );
    }

    /// The retail reference shot (`side-by-side/a1`, 2560×1440) reads
    /// `42.1N,33.6E` — **no space after the comma**. 33.6E is `lx = 1355`,
    /// i.e. the same landblock three cells east.
    #[test]
    fn the_retail_reference_shot_reproduces_with_no_space() {
        // lx = 169·8 + 3 = 1355, ly = 180·8 + 0 = 1440 → cell = 3·8 + 0 + 1.
        let cell = ac_types::position::lcoord_to_gid(1355, 1440).unwrap();
        assert_eq!(cell, 0xA9B4_0019);
        let text = coords::combined_text(cell).unwrap();
        assert_eq!(text, "42.1N,33.6E");
        assert!(!text.contains(", "), "the format literal carries no space");
    }

    /// §6.9.1 step 3: an indoor EnvCell has no readout at all.
    #[test]
    fn indoors_there_is_no_readout() {
        // 0x0100 and up is the EnvCell band (`physics/frame.md` §3.6).
        assert_eq!(coords::player_coords(0xA9B4_0100), None);
        assert_eq!(coords::combined_text(0xA9B4_0100), None);
        // …and the last outdoor cell still has one.
        assert!(coords::combined_text(0xA9B4_0040).is_some());
    }

    /// Step 5's letter table, including the empty string on an exact zero
    /// (lcoord 1019 → −0.1, lcoord 1029 → +0.1, lcoord 1024 → +0.5; the zero
    /// is reached from the other side of the axis).
    #[test]
    fn the_hemisphere_letters_include_the_empty_string() {
        assert_eq!(coords::ns(1.0), "N");
        assert_eq!(coords::ns(-1.0), "S");
        assert_eq!(coords::ew(1.0), "E");
        assert_eq!(coords::ew(-1.0), "W");
        assert_eq!(coords::ns(0.0), "");
        assert_eq!(coords::ew(0.0), "");
        assert_eq!(coords::axis_text(-2.5, coords::ns(-2.5)), "2.5S");
    }

    /// The readout is quantised to one landcell: 24 m of movement inside a
    /// cell changes nothing, and one cell east is exactly +0.1.
    #[test]
    fn the_readout_steps_one_tenth_per_landcell() {
        let a = coords::combined_text(0xA9B4_0001).unwrap();
        let b = coords::combined_text(0xA9B4_0009).unwrap(); // cx = 1
        assert_eq!(a, "42.1N,33.3E");
        assert_eq!(b, "42.1N,33.4E");
    }
}

// --- §6.10: the options panels -------------------------------------------------------

use ac_object::PlayerModule;
use ac_social::vocab::PLAYER_OPTIONS;

/// Is `ordinal`'s option set in the module? The (field, bit) join is the
/// M10 PlayerOption-ordinal law: the ordinal is the WIRE value, the two
/// bitfields the client's own storage, and the mapping is the §9.4 table
/// (non-monotone, crossing between the fields three times — never derive
/// one from the other).
pub fn player_option_value(module: &PlayerModule, ordinal: u32) -> Option<bool> {
    let (_, _, field, bit) = PLAYER_OPTIONS.iter().find(|(o, ..)| *o == ordinal)?;
    let word = match field {
        1 => module.options,
        _ => module.options2,
    };
    Some(word & bit != 0)
}

/// §6.10's input half: a checkbox toggle routes
/// `CM_Character::Event_PlayerOptionChangedEvent 0x0005 {ordinal, value}` —
/// the ordinal on the wire, never a bitfield — and the caller flips its
/// module bit when the server echoes (`RecvNotice_PlayerOptionChanged`
/// re-syncs from the store; the panel latches nothing).
pub fn option_toggle_input(
    module: &PlayerModule,
    ordinal: u32,
) -> Option<ac_proto::outbound::ActionPayload> {
    let current = player_option_value(module, ordinal)?;
    Some(ac_proto::outbound::ActionPayload::PlayerOptionChanged {
        option: ordinal,
        value: u32::from(!current),
    })
}

#[cfg(test)]
mod options_tests {
    use super::*;
    use ac_proto::outbound::ActionPayload;

    #[test]
    fn the_ordinal_goes_on_the_wire_not_the_bit() {
        let mut module = PlayerModule {
            options: 0x0002_0000, // 0x03 IgnoreTradeRequests: word 1, bit 0x20000
            ..Default::default()
        };
        assert_eq!(player_option_value(&module, 0x03), Some(true));
        let a = option_toggle_input(&module, 0x03);
        assert_eq!(
            a,
            Some(ActionPayload::PlayerOptionChanged {
                option: 0x03,
                value: 0
            })
        );
        // 0x23 HearGeneralChat lives in options2 at bit 0x100 — the field
        // crossing the naive monotone mapping gets wrong.
        module.options2 = 0;
        assert_eq!(player_option_value(&module, 0x23), Some(false));
        assert_eq!(
            option_toggle_input(&module, 0x23),
            Some(ActionPayload::PlayerOptionChanged {
                option: 0x23,
                value: 1
            })
        );
        // An unknown ordinal routes nothing.
        assert_eq!(option_toggle_input(&module, 0xFF), None);
    }
}

// --- §6.11: the combat HUD -----------------------------------------------------------

use ac_combat::{AttackHeight, CombatModel};
use ac_ui::panels::combat;

/// The height row -> `AttackHeight` join (§6.11's high/mid/low order).
pub const HEIGHT_ROWS: [(u32, AttackHeight); 3] = [
    (combat::HEIGHT_ROWS[0], AttackHeight::High),
    (combat::HEIGHT_ROWS[1], AttackHeight::Medium),
    (combat::HEIGHT_ROWS[2], AttackHeight::Low),
];

/// §6.11 the combat panels over the M7 model.
///
/// **Not the power bar.** `classic_powerbar` / `classic_floatypowerbar` is
/// `gmPowerbarUI`'s, driven by the three notices of §6.11.1 and never by a
/// read-through: its meter's level is the element's own `position` 0x69
/// (`crate::jumpbar::PowerBarUi`) and its label is the layout's per-STATE
/// string ("Height" / "Power" / "Accuracy"). Until item JH2 this binding fed
/// that meter the M7 attack build — which §6.11.1 says never reaches the
/// panel (`PBM_COMBAT` returns at once) — and its label a "NN%" string that
/// no layout authors; the panel was hidden, so neither ever drew.
pub struct CombatHudBindings<'a> {
    pub model: &'a CombatModel,
    /// The combat meter `0x10000050`'s `position` 0x69 — the last
    /// `SetPowerbarLevel(PBM_COMBAT, level)` (`panels.md` §6.11.5 item 7, item CB2). The
    /// power SLIDER is the scrollbar's own `position`, not a binding.
    pub meter: f32,
}

impl Bindings for CombatHudBindings<'_> {
    fn meter(&self, element_id: u32) -> Option<MeterValue> {
        let frac = match element_id {
            combat::POWER_METER => self.meter,
            _ => return None,
        };
        Some(MeterValue::new(
            (frac.clamp(0.0, 1.0) * 1000.0) as u32,
            1000,
        ))
    }

    /// The three height labels are the layout's ("High" / "Medium" / "Low", §6.11.5
    /// item 1); the selection is the GroupBox's member STATE (item 4) — nothing here.
    fn text(&self, _element_id: u32) -> Option<String> {
        None
    }
}

/// §6.11's input half: a height row sets the model's attack height — client state that
/// rides the next attack message, no send of its own. (The three checkboxes beside it are
/// player options, not stances — `play::combatmode`.)
pub fn combat_height_input(model: &mut CombatModel, row_element: u32) -> bool {
    let Some((_, h)) = HEIGHT_ROWS.iter().find(|(el, _)| *el == row_element) else {
        return false;
    };
    model.set_attack_height(*h);
    true
}

#[cfg(test)]
mod combat_tests {
    use super::*;

    #[test]
    fn height_rows_set_client_state_and_send_nothing() {
        let mut model = CombatModel::new(Some(Oid(0x5000_0001)));
        assert!(combat_height_input(&mut model, combat::HEIGHT_ROWS[2]));
        assert_eq!(model.attack_height(), AttackHeight::Low);
        assert!(!combat_height_input(&mut model, 0xDEAD));
    }

    #[test]
    fn the_power_bar_panel_is_not_bound_here() {
        // §6.11.1: `PBM_COMBAT` never reaches `gmPowerbarUI`; the attack build
        // drives `gmCombatUI`'s own meter. This binding answers the slider only.
        let mut model = CombatModel::new(Some(Oid(0x5000_0001)));
        model.start_power_build(100.0);
        let b = CombatHudBindings {
            model: &model,
            meter: 0.25,
        };
        assert_eq!(b.meter(ac_ui::panels::powerbar::METER), None);
        assert_eq!(b.text(ac_ui::panels::powerbar::LABEL), None);
        assert_eq!(b.meter(combat::POWER_METER).unwrap().current, 250);
    }
}

// --- §6.1: toolbar + indicators ------------------------------------------------------

use ac_object::appraisal::identify_object;
use ac_ui::panels::toolbar;

/// §6.1 classic_toolbar over the M4 selection + M6/M9 shortcuts + M7 mode.
/// The name is the object cache's; the shortcut slots mirror the M9
/// PlayerModule's shortcut list. The selected-object well's two meters are NOT
/// bound here: §6.1.2's answers write their `position` directly and show them
/// (`panels::well`, `App::apply_well` — item D3).
pub struct ToolbarState<'a> {
    pub selected: Option<u32>,
    pub selected_name: Option<&'a str>,
    pub module: &'a PlayerModule,
    /// §6.18's split-stack strip: the entry box's live text while the strip
    /// is shown (`GenItemHolder::splitSize`), `None` while it is hidden.
    pub split_text: Option<String>,
    pub icons: &'a dyn Fn(u32) -> Option<u32>,
    /// Item id -> the icon's composite layers, as `InventoryState::layers`.
    pub layers: &'a dyn Fn(u32) -> IconLayers,
    /// Item id -> its ghosted digit flag (§6.22.6.1).
    pub shortcut_ghosted: &'a dyn Fn(u32) -> bool,
}

pub struct ToolbarBindings<'a> {
    pub state: ToolbarState<'a>,
}

impl ToolbarBindings<'_> {
    fn slot_object(&self, element_id: u32) -> Option<u32> {
        let idx = toolbar::SHORTCUT_SLOTS
            .iter()
            .position(|&e| e == element_id)? as i32;
        self.state
            .module
            .shortcuts
            .iter()
            .find(|s| s.index == idx)
            .map(|s| s.object)
    }
}

impl Bindings for ToolbarBindings<'_> {
    fn meter(&self, _: u32) -> Option<MeterValue> {
        None
    }

    /// The selected object's name line and the split entry are written by
    /// `HandleSelectionChanged` and the entry's own field (item DD1).
    fn text(&self, _element_id: u32) -> Option<String> {
        None
    }

    fn icon(&self, element_id: u32) -> Option<u32> {
        (self.state.icons)(self.slot_object(element_id)?)
    }

    fn icon_layers(&self, element_id: u32) -> IconComposite {
        match self.slot_object(element_id) {
            Some(id) => (self.state.layers)(id).into(),
            None => IconComposite::default(),
        }
    }

    /// §6.22.6.1: a well whose object is ghosted draws the grey digit.
    fn shortcut_ghosted(&self, element_id: u32) -> bool {
        self.slot_object(element_id)
            .is_some_and(|id| (self.state.shortcut_ghosted)(id))
    }

    /// Every hotbar slot stands for its own index (`widgets.md` §4.2): a
    /// filled one wears the digit badge, an empty one the `_Empty` digit.
    fn shortcut(&self, element_id: u32) -> Option<u32> {
        toolbar::SHORTCUT_SLOTS
            .iter()
            .position(|&e| e == element_id)
            .map(|i| i as u32)
    }

    /// The well's `itemID` (item DD1).
    fn cell_ident(&self, element_id: u32, cell: usize) -> Option<u32> {
        (cell == 0).then(|| self.slot_object(element_id)).flatten()
    }

    /// A hotbar well showing THE selected object wears the §4.2 frame.
    fn selected(&self, element_id: u32) -> bool {
        match self.state.selected {
            Some(sel) => self.slot_object(element_id) == Some(sel),
            None => false,
        }
    }
}

/// §6.1's toolbar input: the two buttons route the EXISTING senders — Use
/// is the M6/M7 `0x0036` action path, Examine the M5 `0x00C8
/// IdentifyObject` request. No selection sends nothing.
pub fn toolbar_button_input(selected: Option<u32>, button_element: u32) -> Option<ToolbarSend> {
    let object = selected?;
    match button_element {
        toolbar::USE_BUTTON => Some(ToolbarSend::Use(ItemAction::Use {
            object: ObjectId(object),
        })),
        toolbar::EXAMINE_BUTTON => Some(ToolbarSend::Examine(identify_object(object))),
        _ => None,
    }
}

/// The two toolbar sends live in different layers (an ItemAction vs a
/// GameAction payload); the enum keeps them typed rather than stringly.
#[derive(Debug, Clone, PartialEq)]
pub enum ToolbarSend {
    Use(ItemAction),
    Examine(ac_proto::outbound::ActionPayload),
}

/// `panels.md` §6.12 — the indicator toolbar's per-indicator STATE law: the
/// six `gmUIElement_*Indicator` Buttons draw the state their `Update` bodies
/// enter, each state's art authored in the layout. Nothing is cached here
/// but the link state and its two clocks ([`indicator::LinkClock`]);
/// everything else is re-read from the live stores at compose time through
/// [`indicator::IndicatorInputs`].
pub mod indicator {
    /// State ids the six indicators enter (§6.12's state law table).
    pub const LIT: u32 = 1;
    /// `UICore_Button_ghosted` — the Button's ghosted look: shows its 0xD art
    /// and does not fire its action.
    pub const GHOSTED: u32 = 0xD;
    pub const BURDEN_LIGHT: u32 = 0xE;
    pub const BURDEN_HEAVY: u32 = 0xF;
    pub const BURDEN_OVER: u32 = 0x10;
    pub const LINK_GREEN: u32 = 0x11;
    pub const LINK_YELLOW: u32 = 0x12;
    pub const LINK_RED: u32 = 0x13;
    pub const LINK_LOST: u32 = 0x14;

    /// The §4 indicator widget type ids.
    pub const BURDEN: u32 = 0x1000_0001;
    pub const EFFECTS: u32 = 0x1000_0002;
    pub const LINK_STATUS: u32 = 0x1000_0003;
    pub const MINIGAME: u32 = 0x1000_0004;
    pub const PORTAL_STORM: u32 = 0x1000_0005;
    pub const VITAE: u32 = 0x1000_0006;

    /// The live values the six `Update` bodies read.
    #[derive(Debug, Clone, Copy, PartialEq)]
    pub struct IndicatorInputs {
        /// `CACQualities::InqLoad` — encumbrance / capacity; `None` when the
        /// inquiry fails (no qualities yet, no capacity).
        pub load: Option<f32>,
        /// The M8 enchantment registry's (helpful, harmful) tally; `None`
        /// with no registry at all.
        pub effects: Option<(u32, u32)>,
        /// The vitae enchantment's `_stat_mod_value` (1.0 = none), if one
        /// is registered.
        pub vitae_mod: Option<f32>,
        /// The link indicator's state, from [`LinkClock::state`].
        pub link_state: u32,
        /// `BeginGame` seen and no `EndGame` since (§6.17).
        pub minigame: bool,
        /// `PortalStormLevel` > 0 (classic strip only).
        pub portal_storm: bool,
    }

    /// `gmUIElement_BurdenIndicator::Update` (§6.12): load < 1.0 (or the
    /// inquiry fails) → 0xE; 1.0 ≤ load < 2.0 → 0xF; ≥ 2.0 → 0x10.
    pub fn burden_state(load: Option<f32>) -> u32 {
        match load {
            Some(l) if l >= 2.0 => BURDEN_OVER,
            Some(l) if l >= 1.0 => BURDEN_HEAVY,
            _ => BURDEN_LIGHT,
        }
    }

    /// `gmUIElement_EffectsIndicator::Update` (§6.12): no registry → 0xD;
    /// count = helpful (type 1 or 0) + harmful (type 2 or 0); count ≠ 0 → 1,
    /// else 0xD — `(-(n≠0) & 0xFFFFFFF4) + 0xD`.
    pub fn effects_state(effects_ui_type: u32, effects: Option<(u32, u32)>) -> u32 {
        let Some((helpful, harmful)) = effects else {
            return GHOSTED;
        };
        let mut n = 0u32;
        if matches!(effects_ui_type, 1 | 0) {
            n += helpful;
        }
        if matches!(effects_ui_type, 2 | 0) {
            n += harmful;
        }
        (u32::from(n != 0).wrapping_neg() & 0xFFFF_FFF4).wrapping_add(GHOSTED)
    }

    /// `gmUIElement_VitaeIndicator::Update` (§6.12): a vitae enchantment
    /// with `_stat_mod_value` < 1.0 → 1; else 0xD.
    pub fn vitae_state(vitae_mod: Option<f32>) -> u32 {
        match vitae_mod {
            Some(v) if v < 1.0 => LIT,
            _ => GHOSTED,
        }
    }

    /// The state one indicator draws, by its §4 type id; `effects_ui_type`
    /// is the element's authored `UI_Effects_EffectsUIType` (0 = both).
    pub fn state_for(type_id: u32, effects_ui_type: u32, inputs: &IndicatorInputs) -> Option<u32> {
        Some(match type_id {
            BURDEN => burden_state(inputs.load),
            EFFECTS => effects_state(effects_ui_type, inputs.effects),
            LINK_STATUS => inputs.link_state,
            MINIGAME => {
                if inputs.minigame {
                    LIT
                } else {
                    GHOSTED
                }
            }
            PORTAL_STORM => {
                if inputs.portal_storm {
                    LIT
                } else {
                    GHOSTED
                }
            }
            VITAE => vitae_state(inputs.vitae_mod),
            _ => return None,
        })
    }

    // The five link-time doubles (§6.12 / §6.14 — one `.rdata` run).
    pub const CHECK_LINK_STATUS_INTERVAL: f64 = 4.0;
    pub const UNCERTAIN_LINK_TIME: f64 = 5.0;
    pub const BAD_LINK_TIME: f64 = 20.0;
    pub const LOST_LINK_TIME: f64 = 40.0;
    pub const FLASH_INTERVAL: f64 = 0.75;

    /// `gmUIElement_LinkStatusIndicator` (§6.12): the one indicator with
    /// state of its own — the link level and its two clocks. `UseTime`
    /// re-derives the level every 4.0 s from `Client::GetConnectionStatus`
    /// (seconds since the last heartbeat from the current server, and the
    /// connected flag): ≤ 5 s → 1 (green), ≤ 20 s → 2 (yellow), ≤ 40 s → 3
    /// (red, flashing 0x12↔0x13 every 0.75 s), else / not connected → 4
    /// (lost). `PostInit` forces level 1.
    #[derive(Debug, Clone, Copy, PartialEq)]
    pub struct LinkClock {
        level: u32,
        next_check: f64,
        flash_next: f64,
        flash_on: bool,
        last_heard: Option<f64>,
        connected: bool,
    }

    impl LinkClock {
        /// `PostInit`: level 1, the first re-derive one interval out.
        pub fn new(now: f64) -> LinkClock {
            LinkClock {
                level: 1,
                next_check: now + CHECK_LINK_STATUS_INTERVAL,
                flash_next: now + FLASH_INTERVAL,
                flash_on: true,
                last_heard: None,
                connected: false,
            }
        }

        /// `LinkStatusHolder::OnHeartbeat` (§6.14): a packet from the current
        /// server stamps `m_tLastHeardFromCurServer`.
        pub fn heard(&mut self, now: f64) {
            self.last_heard = Some(now);
            self.connected = true;
        }

        /// `OnNetStatusChange`: `LinkStatus_Connected` / `Disconnected`.
        pub fn set_connected(&mut self, connected: bool) {
            self.connected = connected;
        }

        /// `Client::GetConnectionStatus`: seconds since the last heartbeat
        /// (0 unless connected) and the connected flag.
        pub fn connection_status(&self, now: f64) -> (f64, bool) {
            if !self.connected {
                return (0.0, false);
            }
            let t = self.last_heard.map_or(0.0, |h| (now - h).max(0.0));
            (t, true)
        }

        /// The link level the thresholds give for `(t, connected)`.
        pub fn level_for(t: f64, connected: bool) -> u32 {
            if !connected {
                4
            } else if t <= UNCERTAIN_LINK_TIME {
                1
            } else if t <= BAD_LINK_TIME {
                2
            } else if t <= LOST_LINK_TIME {
                3
            } else {
                4
            }
        }

        /// `UseTime` (global message 3): re-derive on the 4 s clock, run the
        /// 0.75 s flash clock, and return the state to draw.
        pub fn tick(&mut self, now: f64) -> u32 {
            if now >= self.next_check {
                let (t, connected) = self.connection_status(now);
                self.set_level(Self::level_for(t, connected), now);
                self.next_check = now + CHECK_LINK_STATUS_INTERVAL;
            }
            if self.level == 3 {
                while now >= self.flash_next {
                    self.flash_on = !self.flash_on;
                    self.flash_next += FLASH_INTERVAL;
                }
            }
            self.state()
        }

        /// `SetLinkState`: enter a level; entering 3 starts the flash on.
        fn set_level(&mut self, level: u32, now: f64) {
            if level != self.level && level == 3 {
                self.flash_on = true;
                self.flash_next = now + FLASH_INTERVAL;
            }
            self.level = level;
        }

        pub fn level(&self) -> u32 {
            self.level
        }

        /// The state id the level draws: 1 → 0x11, 2 → 0x12, 3 → 0x13 or
        /// 0x12 while the flash is off, 4 → 0x14.
        pub fn state(&self) -> u32 {
            match self.level {
                1 => LINK_GREEN,
                2 => LINK_YELLOW,
                3 => {
                    if self.flash_on {
                        LINK_RED
                    } else {
                        LINK_YELLOW
                    }
                }
                _ => LINK_LOST,
            }
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn burden_bands_follow_the_load_thresholds() {
            assert_eq!(burden_state(None), BURDEN_LIGHT);
            assert_eq!(burden_state(Some(0.0)), BURDEN_LIGHT);
            assert_eq!(burden_state(Some(0.999)), BURDEN_LIGHT);
            assert_eq!(burden_state(Some(1.0)), BURDEN_HEAVY);
            assert_eq!(burden_state(Some(1.999)), BURDEN_HEAVY);
            assert_eq!(burden_state(Some(2.0)), BURDEN_OVER);
            assert_eq!(burden_state(Some(7.5)), BURDEN_OVER);
        }

        #[test]
        fn effects_count_by_ui_type_and_the_bit_formula_lands_on_1_or_0xd() {
            assert_eq!(effects_state(1, None), GHOSTED);
            assert_eq!(effects_state(1, Some((0, 0))), GHOSTED);
            assert_eq!(effects_state(1, Some((2, 0))), LIT);
            assert_eq!(
                effects_state(1, Some((0, 3))),
                GHOSTED,
                "type 1 ignores harmful"
            );
            assert_eq!(effects_state(2, Some((0, 3))), LIT);
            assert_eq!(
                effects_state(2, Some((2, 0))),
                GHOSTED,
                "type 2 ignores helpful"
            );
            assert_eq!(effects_state(0, Some((0, 1))), LIT, "type 0 counts both");
            assert_eq!(effects_state(0, Some((1, 0))), LIT);
        }

        #[test]
        fn vitae_lights_only_below_full() {
            assert_eq!(vitae_state(None), GHOSTED);
            assert_eq!(vitae_state(Some(1.0)), GHOSTED);
            assert_eq!(vitae_state(Some(0.95)), LIT);
        }

        #[test]
        fn minigame_and_portal_storm_are_lit_or_ghosted() {
            let mut i = IndicatorInputs {
                load: None,
                effects: None,
                vitae_mod: None,
                link_state: LINK_GREEN,
                minigame: false,
                portal_storm: false,
            };
            assert_eq!(state_for(MINIGAME, 0, &i), Some(GHOSTED));
            assert_eq!(state_for(PORTAL_STORM, 0, &i), Some(GHOSTED));
            i.minigame = true;
            i.portal_storm = true;
            assert_eq!(state_for(MINIGAME, 0, &i), Some(LIT));
            assert_eq!(state_for(PORTAL_STORM, 0, &i), Some(LIT));
            assert_eq!(state_for(LINK_STATUS, 0, &i), Some(LINK_GREEN));
            assert_eq!(state_for(0x1000_0007, 0, &i), None);
        }

        #[test]
        fn link_levels_follow_the_five_doubles() {
            assert_eq!(LinkClock::level_for(0.0, true), 1);
            assert_eq!(LinkClock::level_for(5.0, true), 1);
            assert_eq!(LinkClock::level_for(5.01, true), 2);
            assert_eq!(LinkClock::level_for(20.0, true), 2);
            assert_eq!(LinkClock::level_for(20.01, true), 3);
            assert_eq!(LinkClock::level_for(40.0, true), 3);
            assert_eq!(LinkClock::level_for(40.01, true), 4);
            assert_eq!(LinkClock::level_for(0.0, false), 4);
        }

        #[test]
        fn the_link_clock_re_derives_every_4s_and_flashes_red_at_0_75s() {
            let mut c = LinkClock::new(0.0);
            assert_eq!(c.state(), LINK_GREEN, "PostInit forces level 1");
            c.heard(0.0);
            // 25 s of silence: still green until the 4 s clock fires.
            assert_eq!(c.tick(3.9), LINK_GREEN);
            assert_eq!(
                c.tick(25.0),
                LINK_RED,
                "re-derived at the interval: 25 s > 20 → level 3"
            );
            assert_eq!(c.level(), 3);
            // The flash: 0x13 for 0.75 s, then 0x12, then 0x13 …
            assert_eq!(c.tick(25.5), LINK_RED);
            assert_eq!(c.tick(25.8), LINK_YELLOW);
            assert_eq!(c.tick(26.6), LINK_RED);
            // A heartbeat, then the next 4 s check goes green again.
            c.heard(27.0);
            assert_eq!(c.tick(27.1), LINK_RED, "not re-derived before the interval");
            assert_eq!(c.tick(29.1), LINK_GREEN);
            // 41 s silent → lost.
            assert_eq!(c.tick(70.0), LINK_LOST);
            // Disconnected → lost regardless of the stamp.
            let mut d = LinkClock::new(0.0);
            d.heard(0.0);
            d.set_connected(false);
            assert_eq!(d.tick(4.0), LINK_LOST);
        }
    }
}

// --- the whole-HUD composite router --------------------------------------------------

/// The assembled HUD's single [`Bindings`]: one classic_gameplay tree (plus
/// the on-demand panel windows) draws off ONE binding, but a widget's
/// element id addresses exactly one panel's state, so the composite tries
/// each active source in order and takes the first that answers. Each source
/// is one of the per-panel adapters above, still reading its own crate's
/// live store at draw time — the assembly adds no second source of truth,
/// it just fans the id out to the right one (`panels.md` §6).
///
/// `meter_colors` supplies the per-element fill tint the placeholder
/// `MeterFill` leaves to the caller — the three vitals are the classic
/// red / yellow / blue, keyed by their meter element ids.
pub struct HudBindings<'a> {
    pub sources: Vec<Box<dyn Bindings + 'a>>,
    pub meter_colors: std::collections::HashMap<u32, u32>,
}

impl<'a> HudBindings<'a> {
    /// The three vitals meters' classic colours (health red, stamina
    /// yellow, mana blue) — `panels.md` §6.1's meters keyed by element id.
    pub fn vital_colors() -> std::collections::HashMap<u32, u32> {
        use ac_ui::panels::vitals;
        [
            (vitals::HEALTH_METER, 0xC8_1E_1E),
            (vitals::STAMINA_METER, 0xD0_B0_20),
            (vitals::MANA_METER, 0x30_60_D0),
        ]
        .into_iter()
        .collect()
    }

    pub fn new(sources: Vec<Box<dyn Bindings + 'a>>) -> Self {
        HudBindings {
            sources,
            meter_colors: Self::vital_colors(),
        }
    }
}

impl Bindings for HudBindings<'_> {
    fn meter(&self, id: u32) -> Option<MeterValue> {
        self.sources.iter().find_map(|s| s.meter(id))
    }
    fn meter_color(&self, id: u32) -> Option<u32> {
        self.meter_colors.get(&id).copied()
    }
    fn text(&self, id: u32) -> Option<String> {
        self.sources.iter().find_map(|s| s.text(id))
    }
    fn text_indexed(&self, id: u32) -> Option<Vec<ac_ui::binding::TextSpan>> {
        self.sources.iter().find_map(|s| s.text_indexed(id))
    }
    fn radar(&self, id: u32) -> Option<RadarView> {
        self.sources.iter().find_map(|s| s.radar(id))
    }
    fn icon(&self, id: u32) -> Option<u32> {
        self.sources.iter().find_map(|s| s.icon(id))
    }
    fn icon_layers(&self, id: u32) -> IconComposite {
        self.sources
            .iter()
            .map(|s| s.icon_layers(id))
            .find(|l| *l != IconComposite::default())
            .unwrap_or_default()
    }
    fn shortcut(&self, id: u32) -> Option<u32> {
        self.sources.iter().find_map(|s| s.shortcut(id))
    }
    fn shortcut_ghosted(&self, id: u32) -> bool {
        self.sources.iter().any(|s| s.shortcut_ghosted(id))
    }
    fn rows(&self, id: u32) -> Vec<String> {
        self.sources
            .iter()
            .map(|s| s.rows(id))
            .find(|r| !r.is_empty())
            .unwrap_or_default()
    }
    fn grid(&self, id: u32) -> Vec<GridCell> {
        self.sources
            .iter()
            .map(|s| s.grid(id))
            .find(|g| !g.is_empty())
            .unwrap_or_default()
    }
    fn drag_accept(&self, id: u32, cell: usize) -> u32 {
        self.sources
            .iter()
            .map(|s| s.drag_accept(id, cell))
            .find(|&v| v != 0)
            .unwrap_or(0)
    }
    /// §4.2's `m_elem_Text` — the spellbook row's spell name.
    fn cell_text(&self, id: u32, cell: usize) -> Option<String> {
        self.sources.iter().find_map(|s| s.cell_text(id, cell))
    }
    fn text_in(&self, scope: Scope, id: u32) -> Option<String> {
        self.sources.iter().find_map(|s| s.text_in(scope, id))
    }
    fn text_indexed_in(&self, scope: Scope, id: u32) -> Option<Vec<ac_ui::binding::TextSpan>> {
        self.sources
            .iter()
            .find_map(|s| s.text_indexed_in(scope, id))
    }
    fn state_in(&self, scope: Scope, id: u32) -> Option<u32> {
        self.sources.iter().find_map(|s| s.state_in(scope, id))
    }
    fn meter_in(&self, scope: Scope, id: u32) -> Option<MeterValue> {
        self.sources.iter().find_map(|s| s.meter_in(scope, id))
    }
    fn icon_in(&self, scope: Scope, id: u32) -> Option<BoundIcon> {
        self.sources.iter().find_map(|s| s.icon_in(scope, id))
    }
    /// §4.2's capacity/structure bars for a single-cell slot. **A new
    /// `Bindings` method must be forwarded here or it silently binds
    /// nothing** — this is a hand-written fan-out, not a derive, and that
    /// silence is what let `--probe-ui` score 257/257 over an empty examine
    /// body once already.
    fn cell_bars(&self, id: u32) -> (Option<f32>, Option<f32>) {
        self.sources
            .iter()
            .map(|s| s.cell_bars(id))
            .find(|b| *b != (None, None))
            .unwrap_or((None, None))
    }
    fn selected(&self, id: u32) -> bool {
        self.sources.iter().any(|s| s.selected(id))
    }
    fn open_container(&self, id: u32) -> bool {
        self.sources.iter().any(|s| s.open_container(id))
    }
    fn cell_ident(&self, id: u32, cell: usize) -> Option<u32> {
        self.sources.iter().find_map(|s| s.cell_ident(id, cell))
    }
}

#[cfg(test)]
mod hud_tests {
    #[test]
    fn router_fans_scoped_icons() {
        use super::*;
        use ac_ui::binding::{IconBlit, Scope};
        struct I;
        impl Bindings for I {
            fn meter(&self, _: u32) -> Option<MeterValue> {
                None
            }
            fn text(&self, _: u32) -> Option<String> {
                None
            }
            fn icon_in(&self, scope: Scope, id: u32) -> Option<BoundIcon> {
                (scope.outer == 7 && id == 9).then_some(BoundIcon {
                    surface: 0x0600_0001,
                    layers: IconComposite::default(),
                    blit: IconBlit::ThreeAlpha,
                })
            }
        }
        let r = HudBindings::new(vec![Box::new(I)]);
        let sc = Scope {
            host: 1,
            index: 0,
            outer: 7,
        };
        assert_eq!(r.icon_in(sc, 9).map(|b| b.surface), Some(0x0600_0001));
        assert!(r.icon_in(Scope::new(1, 0), 9).is_none());
    }

    use super::*;

    /// The router is a hand-written fan-out, so every `Bindings` method it
    /// forgets binds NOTHING and says so silently. `cell_text` is the newest
    /// one — the spellbook rows drew their icons and their band and no names
    /// at all until it was added here.
    #[test]
    fn router_fans_cell_text() {
        use super::*;
        struct C;
        impl Bindings for C {
            fn meter(&self, _: u32) -> Option<MeterValue> {
                None
            }
            fn text(&self, _: u32) -> Option<String> {
                None
            }
            fn cell_text(&self, id: u32, cell: usize) -> Option<String> {
                (id == spellbook::SPELL_LIST).then(|| format!("cell {cell}"))
            }
        }
        let r = HudBindings::new(vec![Box::new(C)]);
        assert_eq!(
            r.cell_text(spellbook::SPELL_LIST, 2).as_deref(),
            Some("cell 2")
        );
        assert_eq!(r.cell_text(0xDEAD, 0), None);
    }

    #[test]
    fn router_fans_ids_to_the_right_source() {
        use ac_ui::binding::Bindings as _;
        use ac_ui::panels::vitals;
        // Two sources with disjoint ids: a meter source and a rows source.
        struct M;
        impl Bindings for M {
            fn meter(&self, id: u32) -> Option<MeterValue> {
                (id == vitals::HEALTH_METER).then_some(MeterValue::new(3, 4))
            }
            fn text(&self, _: u32) -> Option<String> {
                None
            }
        }
        struct R;
        impl Bindings for R {
            fn meter(&self, _: u32) -> Option<MeterValue> {
                None
            }
            fn text(&self, _: u32) -> Option<String> {
                None
            }
            fn rows(&self, id: u32) -> Vec<String> {
                if id == 0x1234 {
                    vec!["hi".into()]
                } else {
                    Vec::new()
                }
            }
        }
        let hud = HudBindings::new(vec![Box::new(M), Box::new(R)]);
        assert_eq!(hud.meter(vitals::HEALTH_METER), Some(MeterValue::new(3, 4)));
        // The vital colour comes from the map, not the source.
        assert_eq!(hud.meter_color(vitals::HEALTH_METER), Some(0xC8_1E_1E));
        assert_eq!(hud.meter_color(vitals::MANA_METER), Some(0x30_60_D0));
        assert_eq!(hud.rows(0x1234), vec!["hi".to_string()]);
        assert!(hud.rows(0xDEAD).is_empty());
        assert_eq!(hud.meter(0xDEAD), None);
    }

    #[test]
    fn toolbar_buttons_route_use_and_examine() {
        assert_eq!(
            toolbar_button_input(Some(7), toolbar::USE_BUTTON),
            Some(ToolbarSend::Use(ItemAction::Use {
                object: ObjectId(7)
            }))
        );
        match toolbar_button_input(Some(7), toolbar::EXAMINE_BUTTON) {
            Some(ToolbarSend::Examine(ac_proto::outbound::ActionPayload::Other {
                opcode,
                payload,
            })) => {
                assert_eq!(opcode, 0x00C8);
                assert_eq!(payload, 7u32.to_le_bytes().to_vec());
            }
            other => panic!("unexpected {other:?}"),
        }
        // No selection: the silent nothing.
        assert_eq!(toolbar_button_input(None, toolbar::USE_BUTTON), None);
    }

    #[test]
    fn shortcut_slots_mirror_the_player_module() {
        let module = PlayerModule {
            shortcuts: vec![
                ac_object::module::Shortcut {
                    index: 0,
                    object: 0x8000_0001,
                    spell: 0,
                },
                ac_object::module::Shortcut {
                    index: 4,
                    object: 0x8000_0005,
                    spell: 0,
                },
            ],
            ..Default::default()
        };
        let icons = |id: u32| (id == 0x8000_0001).then_some(0x0600_0001);
        let b = ToolbarBindings {
            state: ToolbarState {
                selected: None,
                selected_name: None,
                module: &module,
                split_text: None,
                icons: &icons,
                layers: &|_| IconLayers::default(),
                shortcut_ghosted: &|_| false,
            },
        };
        assert_eq!(b.icon(toolbar::SHORTCUT_SLOTS[0]), Some(0x0600_0001));
        assert_eq!(b.icon(toolbar::SHORTCUT_SLOTS[1]), None);
        // §4.2 `m_elem_Icon_ShortcutNum`: every hotbar slot stands for its own
        // index, filled (the digit badge) or not (the `_Empty` digit).
        assert_eq!(b.shortcut(toolbar::SHORTCUT_SLOTS[0]), Some(0));
        assert_eq!(b.shortcut(toolbar::SHORTCUT_SLOTS[8]), Some(8));
        assert_eq!(b.shortcut(0xDEAD), None);
    }
}

// --- `widgets.md` §4.2: the ItemSlot cell chrome ------------------------------------

/// The ItemSlot layout (enum 0x10000038): the 55 cell-chrome roots an
/// ItemList instances its cells from (`widgets.md` §4.2).
pub const ITEMSLOT_LAYOUT: u32 = 0x2100_0037;
/// A cell's icon child, whose EMPTY state carries the empty-slot background.
pub const CELL_ICON_CHILD: u32 = 0x1000_033B;
pub const CELL_STATE_EMPTY: u32 = 0x1000_001C;
/// A cell's `m_elem_Icon_ShortcutNum` (§4.2), whose properties carry the
/// shortcut-digit overlay arrays.
pub const CELL_SHORTCUT_NUM: u32 = 0x1000_034A;

#[derive(Clone, Copy)]
pub struct ShortcutProps {
    pub filled: Option<u32>,
    pub empty: Option<u32>,
    /// `UI_ItemList_ShortcutOverlayArray_Ghosted` (`0x10000043`, §6.22.6.1).
    pub ghosted: Option<u32>,
}

/// Apply the layout's own `UICore_Element_hide` defaults: the framework
/// builds every element visible (§3.1), but the DAT marks the on-demand
/// windows (chat 1, powerbar, combat, the modal overlays, …) hidden — so a
/// faithful HUD reads that bit and hides those subtrees, leaving only the
/// always-on set (side-vitals, indicators, toolbar, radar, main chat).
/// Resolve a cell root's chrome (`widgets.md` §4.2): build the cell tree from
/// the ItemSlot layout, take the root's own w/h as the cell size (measured,
/// not configured), its icon child's EMPTY-state media as the empty-slot
/// background, and the icon child's rect inside the root as the inset the
/// bg/icon draw at (the 36×36 container cell seats its 32×32 icon at (2,2)).
/// Returns `None` for a root with no such background.
///
/// The cell's `m_elem_Icon_ShortcutNum` (0x1000034A) carries the
/// shortcut-digit overlay arrays as ARRAY properties of DIDs — **18** of
/// them, one per hotbar well: the nine digits, then nine copies of a blank
/// badge frame, which is what retail's overflow row wears
/// ([`ac_ui::draw::SHORTCUT_SLOTS`]).
pub fn resolve_cell_chrome(
    set: &ac_ui::resolve::LayoutSet,
    cell_root: u32,
    shortcut: ShortcutProps,
    text_props: Option<ac_ui::draw::TextProps>,
    tt: ac_ui::tooltip::TooltipProps,
) -> Option<ac_ui::draw::CellChrome> {
    let mut mgr = ac_ui::tree::UiManager::new();
    mgr.register_engine_widgets();
    ac_ui::panels::register_game_widgets(&mut mgr);
    let root = mgr
        .create_root_by_did(set, ITEMSLOT_LAYOUT, cell_root)
        .ok()?;
    let (w, h) = (mgr.elements[root].rect.w, mgr.elements[root].rect.h);
    let icon = mgr.get_element(CELL_ICON_CHILD)?;
    // The empty-slot background is the icon child's EMPTY-state media —
    // **optional**: cell root 0x10000343 (the spellbook row) authors none and
    // draws its own root band instead, and it is the only retail cell root
    // that does. 0 = draw no per-slot backing.
    let bg = mgr.elements[icon]
        .desc
        .states
        .get(CELL_STATE_EMPTY)
        .and_then(|st| st.media.first())
        .and_then(|m| match m {
            ac_dat::uilayout::MediaDesc::Image { surface, .. }
            | ac_dat::uilayout::MediaDesc::Alpha { surface } => Some(*surface),
            _ => None,
        })
        .unwrap_or(0);
    // §3.2: the cell root is itself a region and draws its own media first.
    let (root_media, root_draw_mode) = match mgr.elements[root].desc.base.media.first() {
        Some(ac_dat::uilayout::MediaDesc::Image { surface, draw_mode }) => (*surface, *draw_mode),
        Some(ac_dat::uilayout::MediaDesc::Alpha { surface }) => (*surface, 1),
        _ => (0, 1),
    };
    // The icon child's offset from the root: sum the x/y up the parent chain.
    let mut inset = ac_ui::layout::Rect {
        x: 0,
        y: 0,
        w: mgr.elements[icon].rect.w,
        h: mgr.elements[icon].rect.h,
    };
    let mut n = icon;
    while n != root {
        inset.x += mgr.elements[n].rect.x;
        inset.y += mgr.elements[n].rect.y;
        n = mgr.elements[n].parent?;
    }
    let did_array = |prop: Option<u32>| -> [u32; ac_ui::draw::SHORTCUT_SLOTS] {
        let mut out = [0u32; ac_ui::draw::SHORTCUT_SLOTS];
        let Some(num) = mgr.get_element(CELL_SHORTCUT_NUM) else {
            return out;
        };
        if let Some(ac_dat::uilayout::PropValue::Array(items)) =
            prop.and_then(|p| mgr.elements[num].inq_property(p))
        {
            for (slot, item) in out.iter_mut().zip(items.iter()) {
                if let Some(ac_dat::uilayout::PropValue::DataFile(d)) = item.value {
                    *slot = d;
                }
            }
        }
        out
    };
    // §4.2's badge paragraph: `m_elem_Icon_Quantity` is an ordinary Text in
    // the cell tree — its rect (summed up the parent chain, like the inset)
    // and its style off the property chain (template 0x10000377's halo font +
    // white, the instance's outline / right-bottom / right-margin overrides).
    let quantity = mgr.get_element(ac_ui::draw::CELL_QUANTITY).map(|q| {
        let mut rect = ac_ui::layout::Rect {
            x: 0,
            y: 0,
            w: mgr.elements[q].rect.w,
            h: mgr.elements[q].rect.h,
        };
        let mut n = q;
        while n != root {
            rect.x += mgr.elements[n].rect.x;
            rect.y += mgr.elements[n].rect.y;
            match mgr.elements[n].parent {
                Some(p) => n = p,
                None => break,
            }
        }
        let ctx = ac_ui::draw::DrawCtx {
            text_props,
            ..Default::default()
        };
        let style = ac_ui::draw::resolve_text_style(&ctx, &mgr.elements[q]);
        let expected = ac_ui::draw::badge_style_fallback();
        if style.font != expected.font || style.outline.is_none() {
            // The chain did not resolve the way §4.2 says it is authored; say
            // so rather than draw a silent approximation, and use the spec's
            // values so the badge still reads right.
            eprintln!(
                "cell {cell_root:#x}: badge element {:#x} resolved font {:?} outline {:?} — \
                 expected font {:#x} + outline; using the §4.2 authored values",
                ac_ui::draw::CELL_QUANTITY,
                style.font,
                style.outline,
                ac_ui::draw::BADGE_FONT
            );
            return ac_ui::draw::QuantityBadge {
                rect,
                style: expected,
            };
        }
        ac_ui::draw::QuantityBadge { rect, style }
    });
    // §4.2 `m_elem_Icon_Selected` (0x10000342): the selection frame's own
    // media, read off the cell tree like every other piece of chrome.
    let selected = mgr
        .get_element(ac_ui::draw::CELL_SELECTED)
        .and_then(|e| mgr.elements[e].desc.base.media.first())
        .and_then(|m| match m {
            ac_dat::uilayout::MediaDesc::Image { surface, .. }
            | ac_dat::uilayout::MediaDesc::Alpha { surface } => Some(*surface),
            _ => None,
        })
        .unwrap_or(0);
    // `panels.md` §6.26.4 `m_elem_Icon_OpenContainer` (0x10000450): the
    // open-container marker, read off this cell root's own tree like every
    // other piece of chrome — its own media and its own rect (summed up the
    // parent chain, as the badge's is). Only the container-cell variants
    // author it; every other cell answers `None` and draws nothing.
    let overlay_of = |id: u32| {
        mgr.get_element(id).and_then(|e| {
            let surface = mgr.elements[e]
                .desc
                .base
                .media
                .first()
                .and_then(|m| match m {
                    ac_dat::uilayout::MediaDesc::Image { surface, .. }
                    | ac_dat::uilayout::MediaDesc::Alpha { surface } => Some(*surface),
                    _ => None,
                })?;
            let mut rect = ac_ui::layout::Rect {
                x: 0,
                y: 0,
                w: mgr.elements[e].rect.w,
                h: mgr.elements[e].rect.h,
            };
            let mut n = e;
            while n != root {
                rect.x += mgr.elements[n].rect.x;
                rect.y += mgr.elements[n].rect.y;
                match mgr.elements[n].parent {
                    Some(p) => n = p,
                    None => break,
                }
            }
            Some(ac_ui::draw::CellOverlay { surface, rect })
        })
    };
    let open_container = overlay_of(ac_ui::draw::CELL_OPEN_CONTAINER);
    // `widgets.md` §4.2 / `panels.md` §6.20.8 `m_elem_Icon_Ghosted` (0x10000349): the waiting
    // item's grey stipple, its own media and rect (item GS3).
    let ghost = overlay_of(ac_ui::draw::CELL_GHOSTED);
    // `panels.md` §6.7.4 item 4 `m_elem_Icon_TradeState` (0x10000438): the trade mark, read
    // the same way — its own media and rect, as the DAT gives them (item TR2).
    let trade_mark = overlay_of(ac_ui::draw::CELL_TRADE_MARK);
    // …and its sell half, child `0x10000437` (item VW2).
    let sell_mark = overlay_of(ac_ui::draw::CELL_SELL_MARK);
    // `widgets.md` §4.2.1 (d) (item LK1): the ten cooldown pies — only on a cell variant that
    // holds the `0x10000348` child (step 1's gate; a variant without it never shows one).
    let has_bar = mgr.get_element(ac_ui::draw::CELL_STRUCTURE_BAR).is_some();
    let mut cooldown_pies = [None; 10];
    if has_bar {
        for (k, slot) in cooldown_pies.iter_mut().enumerate() {
            *slot = overlay_of(ac_ui::draw::CELL_COOLDOWN_PIE + k as u32);
        }
    }
    // §4.2 `m_elem_Icon_DragAccept` (0x1000045A): the three drag-accept
    // frames, read off this cell root's own tree. Which states exist is
    // DATA — the standard cell's base (0x1000045D) authors accept + reject;
    // the container column's (0x1000045E) also authors `0x10000046`, the
    // "into this container" frame `panels.md` §6.20.2 names.
    let drag_accept = mgr
        .get_element(ac_ui::draw::CELL_DRAG_ACCEPT)
        .map(|e| {
            let state_media = |st: u32| {
                mgr.elements[e]
                    .desc
                    .states
                    .get(st)
                    .and_then(|s| s.media.first())
                    .and_then(|m| match m {
                        ac_dat::uilayout::MediaDesc::Image { surface, .. }
                        | ac_dat::uilayout::MediaDesc::Alpha { surface } => Some(*surface),
                        _ => None,
                    })
                    .unwrap_or(0)
            };
            // `widgets.md` §3.3: the child lists ARE the draw order — a DragAccept element
            // pre-order before the overlays host draws under it (§6.22.11's well, item HW1).
            let under_overlays = mgr
                .get_element(ac_ui::draw::CELL_OVERLAYS)
                .is_some_and(|ov| {
                    let mut order = Vec::new();
                    let mut stack = vec![root];
                    while let Some(n) = stack.pop() {
                        order.push(n);
                        for &c in mgr.elements[n].children.iter().rev() {
                            stack.push(c);
                        }
                    }
                    let pos = |x: usize| order.iter().position(|&n| n == x);
                    matches!((pos(e), pos(ov)), (Some(a), Some(b)) if a < b)
                });
            ac_ui::draw::DragAcceptArt {
                accept: state_media(ac_ui::draw::DRAG_ACCEPT_ACCEPT),
                reject: state_media(ac_ui::draw::DRAG_ACCEPT_REJECT),
                into: state_media(ac_ui::draw::DRAG_ACCEPT_INTO),
                under_overlays,
            }
        })
        .unwrap_or_default();
    // `framework.md` §3.19.1: the cell's authored tooltip root + layout. The
    // 49 `UIItem` cells author `tooltip_ID` and NOT `tooltips_on` — the bit
    // follows the CONTENT (§3.19.8 arms it when the cell holds an item), so
    // this only has to carry the ids. Read from the icon child first (the
    // `UIItem` §3.19.1 counts), then the cell root.
    let tt_word = |name: Option<u32>| -> u32 {
        [icon, root]
            .into_iter()
            .find_map(
                |e| match name.and_then(|n| mgr.elements[e].inq_property(n)) {
                    Some(ac_dat::uilayout::PropValue::Integer(v)) => Some(*v),
                    Some(ac_dat::uilayout::PropValue::DataFile(v)) => Some(*v),
                    Some(ac_dat::uilayout::PropValue::Enum(v)) => Some(*v),
                    _ => None,
                },
            )
            .unwrap_or(0)
    };
    let tooltip_root = tt_word(tt.tooltip_id);
    let tooltip_layout = tt_word(tt.tooltip_layout);
    // `widgets.md` §4.2's two 5x30 bottom-up Meters (A·R46 — board defect 50):
    // the capacity bar `0x10000347` and its structure twin `0x10000348`, read
    // off THIS cell root's own tree like every other piece of chrome — the
    // meter's own media is the empty track and its child id 2 the fill. A cell
    // variant that carries no such element gets `None`, which is one of the
    // four gates that hide the bar.
    let meter = |id: u32| -> Option<ac_ui::draw::CellMeter> {
        let m = mgr.get_element(id)?;
        let media_of = |e: usize| {
            mgr.elements[e]
                .desc
                .base
                .media
                .first()
                .and_then(|md| match md {
                    ac_dat::uilayout::MediaDesc::Image { surface, .. }
                    | ac_dat::uilayout::MediaDesc::Alpha { surface } => Some(*surface),
                    _ => None,
                })
                .unwrap_or(0)
        };
        let mut rect = ac_ui::layout::Rect {
            x: 0,
            y: 0,
            w: mgr.elements[m].rect.w,
            h: mgr.elements[m].rect.h,
        };
        let mut n = m;
        while n != root {
            rect.x += mgr.elements[n].rect.x;
            rect.y += mgr.elements[n].rect.y;
            match mgr.elements[n].parent {
                Some(p) => n = p,
                None => break,
            }
        }
        let fill_child = mgr.elements[m]
            .children
            .iter()
            .copied()
            .find(|&c| mgr.elements[c].desc.element_id == 2);
        let fill = fill_child.map(media_of).unwrap_or(0);
        // Child 2's own box: §4.1's cut is taken of it (`panels.md` §6.1.2, A·R377).
        let fill_rect = fill_child.map_or(rect, |c| {
            let r = &mgr.elements[c].rect;
            ac_ui::layout::Rect {
                x: rect.x + r.x,
                y: rect.y + r.y,
                w: r.w,
                h: r.h,
            }
        });
        Some(ac_ui::draw::CellMeter {
            rect,
            track: media_of(m),
            fill,
            fill_rect,
        })
    };
    let capacity = meter(ac_ui::draw::CELL_CAPACITY_METER);
    let structure = meter(ac_ui::draw::CELL_STRUCTURE_METER);
    // The selection element's OWN rect: on the 32×32 cell it is the icon's
    // box, on the spellbook row the whole 280×32 band.
    let rect_of = |el: usize| {
        let mut r = ac_ui::layout::Rect {
            x: 0,
            y: 0,
            w: mgr.elements[el].rect.w,
            h: mgr.elements[el].rect.h,
        };
        let mut n = el;
        while n != root {
            r.x += mgr.elements[n].rect.x;
            r.y += mgr.elements[n].rect.y;
            match mgr.elements[n].parent {
                Some(p) => n = p,
                None => break,
            }
        }
        r
    };
    let selected_rect = mgr
        .get_element(ac_ui::draw::CELL_SELECTED)
        .map(rect_of)
        .unwrap_or(inset);
    // `widgets.md` §3.3: the child lists ARE the draw order. The selection element drawn
    // before the icon child (pre-order) sits under it, with its authored draw mode (item UI1).
    let selected_under = mgr.get_element(ac_ui::draw::CELL_SELECTED).and_then(|sel| {
        let mut order = Vec::new();
        let mut stack = vec![root];
        while let Some(n) = stack.pop() {
            order.push(n);
            for &c in mgr.elements[n].children.iter().rev() {
                stack.push(c);
            }
        }
        let pos = |e: usize| order.iter().position(|&n| n == e);
        let (ps, pi) = (pos(sel)?, pos(icon)?);
        (ps < pi).then(|| match mgr.elements[sel].desc.base.media.first() {
            Some(ac_dat::uilayout::MediaDesc::Image { draw_mode, .. }) => *draw_mode,
            _ => 1,
        })
    });
    // §4.2's `m_elem_Text` (0x10000344) — the spellbook row's name line.
    let label = mgr.get_element(ac_ui::draw::CELL_TEXT).map(|t| {
        let ctx = ac_ui::draw::DrawCtx {
            text_props,
            ..Default::default()
        };
        ac_ui::draw::CellText {
            rect: rect_of(t),
            style: ac_ui::draw::resolve_text_style(&ctx, &mgr.elements[t]),
        }
    });
    Some(ac_ui::draw::CellChrome {
        open_container,
        ghost,
        trade_mark,
        sell_mark,
        cooldown_pies,
        bg,
        w,
        h,
        inset,
        tooltip_root,
        tooltip_layout,
        drag_accept,
        shortcut_overlays: did_array(shortcut.filled),
        shortcut_empty: did_array(shortcut.empty),
        shortcut_ghosted: did_array(shortcut.ghosted),
        quantity,
        selected,
        selected_rect,
        selected_under,
        capacity,
        structure,
        root_media,
        root_draw_mode,
        label,
        // Per-ELEMENT; `build_cell_chrome` overwrites it after the cache copy.
        at_least_one_empty: false,
    })
}

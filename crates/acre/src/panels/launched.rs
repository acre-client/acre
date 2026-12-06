//! The status toolbar's launched windows (`panels.md` §6.13–§6.16):
//! Character Information, Link Status, the two effects bars, Vitae — the
//! text each `Update` body builds and the `Bindings` adapters that surface
//! it. Every input is a store the finale crates already own (the M9 sheet
//! and PropertyInts, the M6 encumbrance, the M8 registry + spell table, the
//! M2 transport counters); nothing here is a second source of truth beyond
//! the per-window UI state the spec itself names (`m_currentVitae`, the
//! selected effect, the 5 s refresh clock).
//!
//! Strings come from the UI string table 0x23000001 (and the Calendar table
//! 0x23000006 for durations) by the RUNTIME hash of each `ID_*` literal
//! (`stringtable.md` §3.4) and render through `TableString::render_vars`
//! with the typed variables the spec names.

use std::collections::{BTreeMap, VecDeque};

use ac_character::sheet::attribute_slot;
use ac_character::CharacterSheet;
use ac_dat::stringtable::{compute_str_hash, NumberFormat, TableString, VarValue};
use ac_magic::{EnchantmentRegistry, SpellBook};
use ac_ui::binding::{Bindings, BoundIcon, IconBlit, MeterValue, Scope, SpellIconLayers};
use ac_ui::draw::StringTables;
use ac_ui::panels::{characterinfo, effects, linkstatus, vitae};

/// The UI string table (`panels.md` §7: table enum 0x10000001).
pub const UI_TABLE: u32 = 0x2300_0001;
/// The Calendar string table (table enum 2) — `ID_DurationFormat`.
pub const CALENDAR_TABLE: u32 = 0x2300_0006;

/// String-table access with the number rules of the STRING_STATE record.
#[derive(Clone, Copy)]
pub struct Strings<'a> {
    pub tables: &'a StringTables,
    pub fmt: &'a NumberFormat,
}

impl Strings<'_> {
    fn entry(&self, table: u32, key: &str) -> Option<&TableString> {
        self.tables.get(table, compute_str_hash(key.as_bytes()))
    }

    /// Render a UI-table string by its `ID_*` literal, with `vars` answering
    /// each `{VARIABLE}` by NAME (the variable ids are the same hash). A key the
    /// table does not hold (or a table not held) renders as `StringInfo::GetString`
    /// does — the `<string table error; token: 0x%08X tableDID: 0x%08X>` placeholder
    /// with the key's hash and the table DID (`dat/stringmeta.md` §3.1.1):
    /// `ID_CharacterInfo_Augmentation_Resist_Nether`, in no shipped set, prints
    /// `<string table error; token: 0x047F8CA2 tableDID: 0x23000001>` on the
    /// character-info page as retail does (`ui/panels.md` §6.13, A·R501; item STR1).
    pub fn ui(&self, key: &str, vars: &dyn Fn(&str) -> Option<VarValue>) -> String {
        self.render(UI_TABLE, key, vars)
    }

    pub fn render(&self, table: u32, key: &str, vars: &dyn Fn(&str) -> Option<VarValue>) -> String {
        let Some(e) = self.entry(table, key) else {
            // §3.1.1: the placeholder is written before the key is looked up; `gsMissingString`
            // / `gsMissingTable` leave it, and the accessor returns it untested.
            return ac_dat::stringmeta::error_placeholder(compute_str_hash(key.as_bytes()), table);
        };
        let text = e.render_vars(self.fmt, |id| {
            VAR_NAMES
                .iter()
                .find(|n| compute_str_hash(n.as_bytes()) == id)
                .and_then(|n| vars(n))
        });
        // Some table strings carry the two-character `\n` (see
        // `ac_ui::draw::string_info_text`); these carry real breaks. Both
        // render as line breaks.
        text.replace("\\n", "\n")
    }
}

/// Every `{VARIABLE}` name the §6.13–§6.16 (and §6.5.2) strings use (the ids in the
/// records are `compute_str_hash` of these).
const VAR_NAMES: &[&str] = &[
    "DATE",
    "DURATION",
    "DEATHS",
    "RESIST",
    "REGEN",
    "STRENGTH",
    "ENDURANCE",
    "COORDINATION",
    "QUICKNESS",
    "FOCUS",
    "SELF",
    "CHESS",
    "FISHING",
    "MASTERY",
    "NUM_AUGMENTATIONS",
    "ENLIGHTENMENT",
    "BURDEN",
    "PENALTY",
    "ADDITIONAL_LOAD",
    "PACKET_LOSS",
    "PING",
    "PERCENT",
    "EXPERIENCE",
    "YEARS",
    "MONTHS",
    "WEEKS",
    "DAYS",
    "HOURS",
    "MINUTES",
    "SECONDS",
    // `ui/panels.md` §6.5.2 item 3: the allegiance dialogs' `ID_Player`
    // (`compute_str_hash("PLAYER")` = `0x05506DA2`) — item AL1.
    "PLAYER",
    // `ui/panels.md` §6.7.2: the trade panel's `ID_SecureTrade_TotalItemsLabel` variable
    // (`compute_str_hash("ITEMS")` = `0x004E8A23`) — item TR2.
    "ITEMS",
];

fn one_var(name: &'static str, v: VarValue) -> impl Fn(&str) -> Option<VarValue> {
    move |n| (n == name).then(|| v.clone())
}

pub fn no_vars(_: &str) -> Option<VarValue> {
    None
}

// ---------------------------------------------------------------- §6.13 ---

/// PropertyInt ids the Character Information text reads (`enums.md`).
pub mod prop {
    pub const ENCUMBRANCE_VAL: u32 = 5;
    pub const LEVEL: u32 = 25;
    pub const NUM_DEATHS: u32 = 43;
    pub const CREATION_TIMESTAMP: u32 = 98;
    pub const AGE: u32 = 125;
    pub const VITAE_CP_POOL: u32 = 129;
    pub const DEATH_LEVEL: u32 = 139;
    pub const CHESS_RANK: u32 = 181;
    pub const FAKE_FISHING_SKILL: u32 = 192;
    pub const AUG_CARRYING_CAPACITY: u32 = 230;
    pub const MELEE_MASTERY: u32 = 354;
    pub const RANGED_MASTERY: u32 = 355;
    pub const SUMMONING_MASTERY: u32 = 362;
}

/// `EncumbranceSystem::LoadMod(load)` (§6.13): 1.0 below 1.0, `2 − load` up
/// to 2.0, 0.0 at or above.
pub fn load_mod(load: f32) -> f32 {
    if load < 1.0 {
        1.0
    } else if load < 2.0 {
        2.0 - load
    } else {
        0.0
    }
}

/// `UpdateEnduranceInfo`'s RESIST word from s = Str + End.
pub fn resist_word(s: u32) -> &'static str {
    match s {
        0..=200 => "None",
        201..=260 => "Poor",
        261..=320 => "Mediocre",
        321..=380 => "Hardy",
        381..=440 => "Resilient",
        _ => "Indomitable",
    }
}

/// `UpdateEnduranceInfo`'s REGEN word from r = Str + 2·End.
pub fn regen_word(r: u32) -> &'static str {
    match r {
        0..=200 => "None",
        201..=346 => "Poor",
        347..=470 => "Mediocre",
        471..=580 => "Hardy",
        581..=690 => "Resilient",
        _ => "Indomitable",
    }
}

/// `UpdateAugmentations`' mastery literals (client literals, not table
/// text): melee 1–7 + 11, ranged 8–10 + 12, summoning 1–3.
pub fn melee_mastery_name(v: i32) -> &'static str {
    match v {
        1 => "Unarmed Weapons",
        2 => "Swords",
        3 => "Axes",
        4 => "Maces",
        5 => "Spears",
        6 => "Daggers",
        7 => "Staves",
        11 => "Two Handed Weapons",
        _ => "Unknown",
    }
}

pub fn ranged_mastery_name(v: i32) -> &'static str {
    match v {
        8 => "Bows",
        9 => "Crossbows",
        10 => "Thrown Weapons",
        12 => "Magical Spells",
        _ => "Unknown",
    }
}

pub fn summoning_mastery_name(v: i32) -> &'static str {
    match v {
        1 => "Primalist",
        2 => "Necromancer",
        3 => "Naturalist",
        _ => "Unknown",
    }
}

/// How one augmentation line scales its `{NUM_AUGMENTATIONS}` (§6.13's
/// walk table).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AugScale {
    /// The value as stored.
    Plain,
    /// Base/spec pair split at 5: base = min(v, 5); spec = v − 5 when > 5.
    SplitAtFive(&'static str),
    Times(i32),
    /// Fixed text, no variable.
    Fixed,
}

/// The 60-line augmentation walk in code order: (PropertyInt, string key
/// without the `ID_CharacterInfo_` prefix, scale).
const AUG_WALK: &[(u32, &str, AugScale)] = &[
    (
        333,
        "Luminance_Base_Damage",
        AugScale::SplitAtFive("Luminance_Spec_Damage"),
    ),
    (
        334,
        "Luminance_Base_Reduction",
        AugScale::SplitAtFive("Luminance_Spec_Reduction"),
    ),
    (
        335,
        "Luminance_Base_Crit_Damage",
        AugScale::SplitAtFive("Luminance_Spec_Crit_Damage"),
    ),
    (
        336,
        "Luminance_Base_Crit_Reduction",
        AugScale::SplitAtFive("Luminance_Spec_Crit_Reduction"),
    ),
    (338, "Luminance_Base_Surge_Chance", AugScale::Plain),
    (339, "Luminance_Base_Mana_Use", AugScale::Times(5)),
    (340, "Luminance_Base_Mana_Gain", AugScale::Times(5)),
    (342, "Luminance_Base_Healing", AugScale::Plain),
    (343, "Luminance_Base_Skilled_Craft", AugScale::Plain),
    (344, "Luminance_Spec_Skilled_Spec", AugScale::Times(2)),
    (365, "Luminance_Base_All_Skills", AugScale::Plain),
    (218, "Augmentation_Attribute_Strength", AugScale::Plain),
    (219, "Augmentation_Attribute_Endurance", AugScale::Plain),
    (220, "Augmentation_Attribute_Coordination", AugScale::Plain),
    (221, "Augmentation_Attribute_Quickness", AugScale::Plain),
    (222, "Augmentation_Attribute_Focus", AugScale::Plain),
    (223, "Augmentation_Attribute_Self", AugScale::Plain),
    (240, "Augmentation_Resist_Slash", AugScale::Plain),
    (241, "Augmentation_Resist_Pierce", AugScale::Plain),
    (242, "Augmentation_Resist_Blunt", AugScale::Plain),
    (243, "Augmentation_Resist_Acid", AugScale::Plain),
    // No string in either DAT set (§6.13, A·R501): retail appends the placeholder
    // `<string table error; token: 0x047F8CA2 tableDID: 0x23000001>` — so does this walk.
    (327, "Augmentation_Resist_Nether", AugScale::Plain),
    (244, "Augmentation_Resist_Fire", AugScale::Plain),
    (245, "Augmentation_Resist_Frost", AugScale::Plain),
    (246, "Augmentation_Resist_Lightning", AugScale::Plain),
    (224, "Augmentation_Spec_Salvaging", AugScale::Fixed),
    (225, "Augmentation_Spec_ItemTinkering", AugScale::Fixed),
    (226, "Augmentation_Spec_ArmorTinkering", AugScale::Fixed),
    (227, "Augmentation_Spec_MagicItemTinkering", AugScale::Fixed),
    (228, "Augmentation_Spec_WeaponTinkering", AugScale::Fixed),
    (293, "Augmentation_Spec_Gearcraft", AugScale::Fixed),
    (229, "Augmentation_ExtraPackSlot", AugScale::Fixed),
    (
        230,
        "Augmentation_IncreasedCarryingCapacity",
        AugScale::Plain,
    ),
    (231, "Augmentation_LessDeathItemLoss", AugScale::Plain),
    (232, "Augmentation_SpellsRemainPastDeath", AugScale::Fixed),
    (233, "Augmentation_CriticalDefense", AugScale::Fixed),
    (234, "Augmentation_BonusXP", AugScale::Fixed),
    (235, "Augmentation_BonusSalvage", AugScale::Plain),
    (236, "Augmentation_BonusImbueChance", AugScale::Fixed),
    (237, "Augmentation_FasterRegen", AugScale::Plain),
    (238, "Augmentation_IncreasedSpellDuration", AugScale::Plain),
    (294, "Augmentation_Infused_CreatureMagic", AugScale::Fixed),
    (295, "Augmentation_Infused_ItemMagic", AugScale::Fixed),
    (296, "Augmentation_Infused_LifeMagic", AugScale::Fixed),
    (297, "Augmentation_Infused_WarMagic", AugScale::Fixed),
    (328, "Augmentation_Infused_VoidMagic", AugScale::Fixed),
    (300, "Augmentation_SkilledMelee", AugScale::Fixed),
    (301, "Augmentation_SkilledMissile", AugScale::Fixed),
    (302, "Augmentation_SkilledMagic", AugScale::Fixed),
    (309, "Augmentation_DamageBonus", AugScale::Fixed),
    (310, "Augmentation_DamageResist", AugScale::Fixed),
    (298, "Augmentation_CriticalExpertise", AugScale::Fixed),
    (299, "Augmentation_CriticalPower", AugScale::Fixed),
    (326, "Augmentation_JackOfAllTrades", AugScale::Fixed),
];

/// The live values `gmCharacterInfoUI::Update(CACQualities)` reads.
pub struct CharInfoInputs<'a> {
    /// The player's PropertyInts (`PropertyStore::ints`).
    pub ints: &'a BTreeMap<u32, i32>,
    /// The M9 sheet — `InqAttribute(n, raw)` and each record's `_init_level`.
    pub sheet: &'a CharacterSheet,
    /// `InqLoad`: encumbrance / capacity, `None` when the inquiry fails.
    pub load: Option<f32>,
    /// `EncumbranceCapacity(enchanted Strength, augs)` — the M6 value.
    pub capacity: u32,
}

/// `gmCharacterInfoUI::Update(CACQualities)` (§6.13): six blocks in code
/// order, a literal "\n" between each.
pub fn character_info_text(inp: &CharInfoInputs<'_>, strings: Strings<'_>) -> String {
    let int = |id: u32| inp.ints.get(&id).copied();
    let mut blocks: Vec<String> = Vec::with_capacity(6);

    // 1 — UpdatePlayerBirthAgeDeaths.
    let mut b = String::new();
    if let Some(ts) = int(prop::CREATION_TIMESTAMP) {
        let date = format_local_datetime(i64::from(ts));
        b.push_str(&strings.ui(
            "ID_CharacterInfo_Birth",
            &one_var("DATE", VarValue::Str(date)),
        ));
    }
    if let Some(age) = int(prop::AGE) {
        let dur = query_duration(i64::from(age), strings);
        b.push_str(&strings.ui(
            "ID_CharacterInfo_Played",
            &one_var("DURATION", VarValue::Str(dur)),
        ));
    }
    let deaths = int(prop::NUM_DEATHS).unwrap_or(0);
    b.push_str(&match deaths {
        0 => strings.ui("ID_CharacterInfo_Deaths_None", &no_vars),
        1 => strings.ui("ID_CharacterInfo_Deaths_One", &no_vars),
        2 => strings.ui("ID_CharacterInfo_Deaths_Two", &no_vars),
        n => strings.ui(
            "ID_CharacterInfo_Deaths_Many",
            &one_var("DEATHS", VarValue::Int(i64::from(n))),
        ),
    });
    // `ui/enlightenment.md` §4.2 (11.6096): after the deaths line, `Int 390` present and
    // `> 0` → `ID_CharacterInfo_Enlightenment_Tiers` with the Int variable `ENLIGHTENMENT`.
    if let Some(tiers) = int(ac_character::ENLIGHTENMENT).filter(|v| *v > 0) {
        b.push_str(&strings.ui(
            "ID_CharacterInfo_Enlightenment_Tiers",
            &one_var("ENLIGHTENMENT", VarValue::Int(i64::from(tiers))),
        ));
    }
    blocks.push(b);

    // 2 — UpdateEnduranceInfo: the un-enchanted current levels.
    let str_raw = inp.sheet.attribute(1).unwrap_or(0);
    let end_raw = inp.sheet.attribute(2).unwrap_or(0);
    let resist = resist_word(str_raw + end_raw).to_string();
    let regen = regen_word(str_raw + 2 * end_raw).to_string();
    blocks.push(strings.ui("ID_CharacterInfo_Resists", &move |n| match n {
        "RESIST" => Some(VarValue::Str(resist.clone())),
        "REGEN" => Some(VarValue::Str(regen.clone())),
        _ => None,
    }));

    // 3 — UpdateInnateAttributeInfo: the records' `_init_level`.
    let innate = |id: u32| -> i64 {
        attribute_slot(id)
            .and_then(|s| inp.sheet.attributes[s])
            .map_or(0, |a| i64::from(a.init_level))
    };
    let innates = [
        ("STRENGTH", innate(1)),
        ("ENDURANCE", innate(2)),
        ("COORDINATION", innate(4)),
        ("QUICKNESS", innate(3)),
        ("FOCUS", innate(5)),
        ("SELF", innate(6)),
    ];
    blocks.push(strings.ui("ID_CharacterInfo_Innates", &move |n| {
        innates
            .iter()
            .find(|(name, _)| *name == n)
            .map(|(_, v)| VarValue::Int(*v))
    }));

    // 4 — UpdateFakeSkills: chess default 1400, fishing default 0.
    let chess = i64::from(int(prop::CHESS_RANK).unwrap_or(1400));
    let fishing = i64::from(int(prop::FAKE_FISHING_SKILL).unwrap_or(0));
    let mut b = strings.ui(
        "ID_CharacterInfo_Chess",
        &one_var("CHESS", VarValue::Int(chess)),
    );
    b.push_str(&strings.ui(
        "ID_CharacterInfo_Fishing",
        &one_var("FISHING", VarValue::Int(fishing)),
    ));
    blocks.push(b);

    // 5 — UpdateAugmentations.
    let mut b = String::new();
    for (id, key, name) in [
        (
            prop::MELEE_MASTERY,
            "ID_CharacterInfo_Mastery_Melee",
            melee_mastery_name as fn(i32) -> &'static str,
        ),
        (
            prop::RANGED_MASTERY,
            "ID_CharacterInfo_Mastery_Ranged",
            ranged_mastery_name,
        ),
        (
            prop::SUMMONING_MASTERY,
            "ID_CharacterInfo_Mastery_Summoning",
            summoning_mastery_name,
        ),
    ] {
        if let Some(v) = int(id).filter(|v| *v > 0) {
            b.push_str(&strings.ui(key, &one_var("MASTERY", VarValue::Str(name(v).to_string()))));
        }
    }
    b.push_str(&strings.ui("ID_CharacterInfo_Luminance_Header", &no_vars));
    for (id, key, scale) in AUG_WALK {
        let Some(v) = int(*id).filter(|v| *v > 0) else {
            continue;
        };
        let line = |key: &str, n: i64| {
            strings.ui(
                &format!("ID_CharacterInfo_{key}"),
                &one_var("NUM_AUGMENTATIONS", VarValue::Int(n)),
            )
        };
        match scale {
            AugScale::Plain => b.push_str(&line(key, i64::from(v))),
            AugScale::Times(k) => b.push_str(&line(key, i64::from(v * k))),
            AugScale::Fixed => b.push_str(&line(key, i64::from(v))),
            AugScale::SplitAtFive(spec) => {
                b.push_str(&line(key, i64::from(v.min(5))));
                if v > 5 {
                    b.push_str(&line(spec, i64::from(v - 5)));
                }
            }
        }
    }
    blocks.push(b);

    // 6 — UpdateLoad.
    let mut b = String::new();
    let load = inp.load.unwrap_or(0.0);
    if load < 1.0 {
        b.push_str(&strings.ui("ID_CharacterInfo_Load_None", &no_vars));
    } else {
        let burden = i64::from(int(prop::ENCUMBRANCE_VAL).unwrap_or(0)) - i64::from(inp.capacity);
        let penalty = i64::from((10 - (load_mod(load) * 10.0).trunc() as i32) * 10);
        b.push_str(
            &strings.ui("ID_CharacterInfo_Load_Burdened", &move |n| match n {
                "BURDEN" => Some(VarValue::Int(burden)),
                "PENALTY" => Some(VarValue::Int(penalty)),
                _ => None,
            }),
        );
    }
    let augs = int(prop::AUG_CARRYING_CAPACITY).unwrap_or(0);
    if augs > 0 {
        // `ui/augmentations.md` §3 / §5 (A·R360): `20·n` as an INT, then a float variable of
        // precision 0 — `by 40%.`, never `40.00`.
        let extra = f64::from(20 * augs);
        b.push_str(
            &strings.ui("ID_CharacterInfo_Load_Augmentations", &move |n| match n {
                "NUM_AUGMENTATIONS" => Some(VarValue::Int(i64::from(augs))),
                "ADDITIONAL_LOAD" => Some(VarValue::Float(extra, 0)),
                _ => None,
            }),
        );
    }
    blocks.push(b);

    blocks.join("\n")
}

/// `TimeUtils::QueryDuration(seconds)` (§6.13): the seven unit splits, each
/// a UInt variable when non-zero else the EMPTY string, through the
/// Calendar table's `ID_DurationFormat`. The rendering's leading separator
/// is trimmed (the retail line "You have played for 1 week 5 days …" shows
/// no double space).
pub fn query_duration(seconds: i64, strings: Strings<'_>) -> String {
    const UNITS: [(&str, i64); 7] = [
        ("YEARS", 31_536_000),
        ("MONTHS", 2_592_000),
        ("WEEKS", 604_800),
        ("DAYS", 86_400),
        ("HOURS", 3_600),
        ("MINUTES", 60),
        ("SECONDS", 1),
    ];
    let mut rest = seconds.max(0);
    let mut parts: Vec<(&str, i64)> = Vec::with_capacity(7);
    for (name, div) in UNITS {
        parts.push((name, rest / div));
        rest %= div;
    }
    let text = strings.render(CALENDAR_TABLE, "ID_DurationFormat", &move |n| {
        parts.iter().find(|(name, _)| *name == n).map(|(_, v)| {
            if *v != 0 {
                VarValue::Int(*v)
            } else {
                VarValue::Str(String::new())
            }
        })
    });
    text.trim_start().to_string()
}

/// `strftime("%c")` of `localtime(CreationTimestamp)` as the retail client
/// shows it under Windows' English regional settings: "8/6/2026 1:04:08 PM"
/// (short date + long time, no zero padding, 12-hour clock). [DERIVED — the
/// retail Character Information shot; the spec names the call, not the
/// locale's pattern.]
pub fn format_local_datetime(unix: i64) -> String {
    let (y, mo, d, h, mi, s) = local_time(unix);
    let (h12, ampm) = match h {
        0 => (12, "AM"),
        1..=11 => (h, "AM"),
        12 => (12, "PM"),
        _ => (h - 12, "PM"),
    };
    format!("{mo}/{d}/{y} {h12}:{mi:02}:{s:02} {ampm}")
}

/// Civil date of a Unix timestamp in the machine's local zone (retail's
/// `localtime`); UTC where no zone conversion is available. `(year, month,
/// day, hour, minute, second)`. Also the console log's file stamp (CL1).
pub(crate) fn local_time(unix: i64) -> (i64, u32, u32, u32, u32, u32) {
    #[cfg(windows)]
    {
        if let Some(t) = win_local_time(unix) {
            return t;
        }
    }
    #[cfg(unix)]
    {
        if let Some(t) = unix_local_time(unix) {
            return t;
        }
    }
    civil_from_unix(unix)
}

/// Item LNXLOG1: the Unix arm of [`local_time`] — `localtime_r` (the C runtime's
/// `localtime`, which the spec names, in its reentrant form), so the console log's
/// file stamp and header are local time off Windows too. `None` where the
/// conversion fails (a timestamp outside `time_t`, no zone data), and the caller
/// falls back to UTC as the Windows arm does.
#[cfg(unix)]
fn unix_local_time(unix: i64) -> Option<(i64, u32, u32, u32, u32, u32)> {
    let t: libc::time_t = libc::time_t::try_from(unix).ok()?;
    // SAFETY: `tm` is a plain-old-data out-parameter the call fills; `t` is a
    // live stack value passed by pointer; the reentrant form writes no shared
    // buffer (the C runtime reads the zone itself on the first call).
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    if unsafe { libc::localtime_r(&t, &mut tm) }.is_null() {
        return None;
    }
    Some((
        i64::from(tm.tm_year) + 1900,
        u32::try_from(tm.tm_mon + 1).ok()?,
        u32::try_from(tm.tm_mday).ok()?,
        u32::try_from(tm.tm_hour).ok()?,
        u32::try_from(tm.tm_min).ok()?,
        u32::try_from(tm.tm_sec).ok()?,
    ))
}

#[cfg(windows)]
fn win_local_time(unix: i64) -> Option<(i64, u32, u32, u32, u32, u32)> {
    use windows_sys::Win32::Foundation::{FILETIME, SYSTEMTIME};
    use windows_sys::Win32::System::Time::{FileTimeToSystemTime, SystemTimeToTzSpecificLocalTime};
    // FILETIME: 100 ns ticks since 1601-01-01.
    let ticks = unix.checked_add(11_644_473_600)?.checked_mul(10_000_000)?;
    if ticks < 0 {
        return None;
    }
    let ft = FILETIME {
        dwLowDateTime: ticks as u32,
        dwHighDateTime: (ticks >> 32) as u32,
    };
    let mut utc: SYSTEMTIME = unsafe { std::mem::zeroed() };
    let mut local: SYSTEMTIME = unsafe { std::mem::zeroed() };
    // SAFETY: both structs are plain-old-data out-parameters the calls
    // fill; `FILETIME` is passed by pointer to a live stack value; a null
    // time-zone pointer selects the current zone, as documented.
    let ok = unsafe {
        FileTimeToSystemTime(&ft, &mut utc) != 0
            && SystemTimeToTzSpecificLocalTime(std::ptr::null(), &utc, &mut local) != 0
    };
    ok.then(|| {
        (
            i64::from(local.wYear),
            u32::from(local.wMonth),
            u32::from(local.wDay),
            u32::from(local.wHour),
            u32::from(local.wMinute),
            u32::from(local.wSecond),
        )
    })
}

/// Proleptic Gregorian civil date from Unix seconds (UTC).
fn civil_from_unix(unix: i64) -> (i64, u32, u32, u32, u32, u32) {
    let days = unix.div_euclid(86_400);
    let secs = unix.rem_euclid(86_400);
    // Howard Hinnant's days→civil.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let y = if m <= 2 { y + 1 } else { y };
    (
        y,
        m,
        d,
        (secs / 3600) as u32,
        ((secs % 3600) / 60) as u32,
        (secs % 60) as u32,
    )
}

/// §6.13 over the live stores: the one Text the six blocks fill.
pub struct CharInfoBindings<'a> {
    pub inputs: CharInfoInputs<'a>,
    pub strings: Strings<'a>,
}

impl Bindings for CharInfoBindings<'_> {
    fn meter(&self, _element_id: u32) -> Option<MeterValue> {
        None
    }
    fn text(&self, element_id: u32) -> Option<String> {
        (element_id == characterinfo::TEXT).then(|| character_info_text(&self.inputs, self.strings))
    }
}

// ---------------------------------------------------------------- §6.14 ---

/// **`ClientNet::ProcessConnection`'s snapshot cadence (§6.14, A·R81).** It takes a
/// snapshot of the current server's receiver whenever `local_time −
/// localtimeLastHeartbeat_ ≥ 2.0 s` — the datagrams sent / retransmitted / received /
/// NAKed since the *previous* snapshot — and zeroes the counters afterwards.
pub const LINK_SNAPSHOT_SECS: f64 = 2.0;
/// **The ring depth: `CAverager<ushort, 40>`, one ring per count** (four of them, at
/// +0x48 / +0xA8 / +0x108 / +0x168 inside the 0x218-byte `CLinkStatusAverages`). The
/// oldest slot is evicted once 40 are held.
///
/// So the four totals the ratio uses span the last **40 snapshots — 80 s or more**,
/// not ten one-second buckets. **The string's "last 10 sec" is prose**, and believing
/// it is what produced the old reading.
pub const LINK_AVERAGER_SLOTS: usize = 40;
/// `gmLinkStatusUI` refresh while visible.
pub const LINK_REFRESH_SECS: f64 = 5.0;
/// `RequestPing` cadence.
pub const PING_INTERVAL_SECS: f64 = 120.0;

/// The transport's per-datagram counters — the `LinkStatusHolder` averages the Link
/// Status text reads (§6.14).
///
/// **Snapshots, not seconds (A·R81).** Counts accumulate as datagrams arrive; every
/// [`LINK_SNAPSHOT_SECS`] the four accumulators are pushed into their own
/// [`LINK_AVERAGER_SLOTS`]-deep ring and zeroed, and the ratio is taken over the
/// rings. Two consequences the ten-one-second-buckets reading got wrong in opposite
/// directions: the window is **80 s or more**, not 10 s; and a quiet link does not
/// age its history out at all, because an idle period still produces snapshots but a
/// *stalled* one does not (the cadence is driven by `ProcessConnection`, which runs
/// with the connection).
///
/// Counts since the last snapshot are **not** in the ratio — retail's snapshot is
/// what moves them into the rings, so a datagram is invisible to the string until the
/// next one fires.
#[derive(Debug, Clone, Default)]
pub struct LinkStats {
    /// The four rings, oldest-evicted-first. Index by [`Datagram`].
    rings: [VecDeque<u32>; 4],
    /// Counts since the previous snapshot.
    pending: [u32; 4],
    /// `localtimeLastHeartbeat_` — when the previous snapshot was taken.
    last_snapshot: Option<f64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Datagram {
    Received,
    Sent,
    /// A RequestRetransmit we sent (a NAK).
    Nak,
    /// A verbatim resend we answered the server's NAK with.
    Retransmit,
}

impl LinkStats {
    /// `ClientNet::ProcessConnection`'s snapshot: due once `now` is
    /// [`LINK_SNAPSHOT_SECS`] past the last one. Pushes each pending count into its
    /// own ring, evicts the oldest slot past [`LINK_AVERAGER_SLOTS`], and zeroes.
    fn snapshot_if_due(&mut self, now: f64) {
        match self.last_snapshot {
            None => {
                // The first call only stamps the clock — there is no "since the
                // previous snapshot" yet.
                self.last_snapshot = Some(now);
            }
            Some(t) if now - t >= LINK_SNAPSHOT_SECS => {
                for (ring, count) in self.rings.iter_mut().zip(self.pending) {
                    ring.push_back(count);
                    if ring.len() > LINK_AVERAGER_SLOTS {
                        ring.pop_front();
                    }
                }
                self.pending = [0; 4];
                self.last_snapshot = Some(now);
            }
            _ => {}
        }
    }

    pub fn record(&mut self, now: f64, what: Datagram) {
        self.snapshot_if_due(now);
        self.pending[what as usize] += 1;
    }

    /// `CLinkStatusAverages::GetAveragePacketLoss()` = 2·(NAKed +
    /// retransmitted) / (received + sent) over the window, 0 when the
    /// denominator is ≤ 0 — the raw ratio the string prints.
    pub fn packet_loss(&mut self, now: f64) -> f64 {
        self.snapshot_if_due(now);
        let mut sums = [0u64; 4];
        for (i, ring) in self.rings.iter().enumerate() {
            sums[i] = ring.iter().map(|v| u64::from(*v)).sum();
        }
        packet_loss_ratio(sums[0], sums[1], sums[2], sums[3])
    }

    /// How many snapshots the rings currently hold — 0…[`LINK_AVERAGER_SLOTS`].
    pub fn snapshots(&self) -> usize {
        self.rings[0].len()
    }
}

/// The §6.14 formula over four totals.
pub fn packet_loss_ratio(rx: u64, tx: u64, nak: u64, retx: u64) -> f64 {
    let denom = rx + tx;
    if denom == 0 {
        0.0
    } else {
        2.0 * (nak + retx) as f64 / denom as f64
    }
}

/// `gmLinkStatusUI::Update` (§6.14): the five strings; `{PACKET_LOSS}` a
/// float, `{PING}` the round trip in ms or "????" before a reply. [DERIVED —
/// the ping renders as a whole number of ms ("217 ms" in the retail shot)
/// while the loss keeps two decimals ("0.00%"); the spec calls both floats.]
pub fn link_status_text(strings: Strings<'_>, packet_loss: f64, ping_ms: Option<f64>) -> String {
    let mut t = strings.ui("ID_LinkStatus_Info", &no_vars);
    t.push_str(&strings.ui("ID_LinkStatus_Colors", &no_vars));
    t.push_str(&strings.ui("ID_LinkStatus_Disconnect", &no_vars));
    t.push_str(&strings.ui(
        "ID_LinkStatus_PacketLoss",
        &one_var("PACKET_LOSS", VarValue::Float(packet_loss, 2)),
    ));
    let ping = match ping_ms {
        Some(ms) if ms >= 0.0 => VarValue::Int(ms.round() as i64),
        _ => VarValue::Str("????".to_string()),
    };
    t.push_str(&strings.ui("ID_LinkStatus_Ping", &one_var("PING", ping)));
    t
}

/// The window's own clocks (§6.14): `m_nextUpdateTime` (5 s while visible),
/// `m_bPleaseRequestPing` (the visibility flip) and `m_lastPingRequestTime`
/// (120 s). The round trip is measured **entirely here** — neither
/// `0x01E9 RequestPing` nor `0x01EA ReturnPing` carries a byte
/// (`messages-outbound.md`/`messages-inbound.md` §3.19) — so the clock stamps
/// the send and [`LinkStatusClock::recv_ping`] subtracts on the reply.
///
/// "????" is what the text prints until the first reply lands, and only that:
/// retail shows a real figure a few seconds after the window opens. (§6.14's
/// prose calling "????" a normal steady state rests on a corpus census and is
/// queued as an RE correction; the message behaviour here is what the section's
/// own `Update` / `RecvNotice_Ping` paragraphs specify.)
#[derive(Debug, Clone, Default)]
pub struct LinkStatusClock {
    text: String,
    next_update: Option<f64>,
    /// `m_pingRoundTripTime × 1000` — the figure the text prints, in ms.
    pub ping_ms: Option<f64>,
    /// `m_bPleaseRequestPing`: set by the visibility flip, consumed by the
    /// next `Update`.
    please_request: bool,
    /// `m_lastPingRequestTime`.
    last_request: Option<f64>,
    was_visible: bool,
}

impl LinkStatusClock {
    /// The ping half of `gmLinkStatusUI::Update` (§6.14), split out so the
    /// caller can put the request on the wire outside the compose borrow:
    /// returns **true** when `CM_Character::Event_RequestPing` (`0x01E9`) is
    /// owed — once on the visibility flip, then whenever 120.0 s have passed
    /// since the last request. Stamps `m_lastPingRequestTime` when it does.
    pub fn ping_due(&mut self, now: f64, visible: bool) -> bool {
        if !visible {
            self.was_visible = false;
            return false;
        }
        if !self.was_visible {
            self.was_visible = true;
            self.please_request = true;
        }
        #[allow(clippy::unnecessary_map_or)] // MSRV 1.80: no `is_none_or`
        let stale = self
            .last_request
            .map_or(true, |t| now - t >= PING_INTERVAL_SECS);
        if !(self.please_request || stale) {
            return false;
        }
        self.please_request = false;
        self.last_request = Some(now);
        true
    }

    /// `RecvNotice_Ping` (§6.14): the reply carries nothing, so the round trip
    /// is `now − m_lastPingRequestTime`, in ms. A reply with no outstanding
    /// request is ignored rather than timed from zero.
    pub fn recv_ping(&mut self, now: f64) {
        let Some(sent) = self.last_request else {
            return;
        };
        self.ping_ms = Some(((now - sent) * 1000.0).max(0.0));
        // The window refreshes on the notice; the 5 s clock restarts from here.
        self.next_update = None;
    }

    /// Message 0x18 visibility + `ListenToGlobalMessage`: rebuild at once
    /// when shown, then every 5.0 s; hidden, keep the last text.
    /// Answers whether the text was rebuilt (item DD1 stage 2: the caller writes it).
    pub fn tick(
        &mut self,
        now: f64,
        visible: bool,
        stats: &mut LinkStats,
        strings: Strings<'_>,
    ) -> bool {
        if !visible {
            self.next_update = None;
            return false;
        }
        #[allow(clippy::unnecessary_map_or)] // MSRV 1.80: no `is_none_or`
        let due = self.next_update.map_or(true, |t| now >= t);
        if due {
            self.text = link_status_text(strings, stats.packet_loss(now), self.ping_ms);
            self.next_update = Some(now + LINK_REFRESH_SECS);
        }
        due
    }
    pub fn text(&self) -> &str {
        &self.text
    }
}

pub struct LinkStatusBindings<'a> {
    pub text: &'a str,
}

impl Bindings for LinkStatusBindings<'_> {
    fn meter(&self, _element_id: u32) -> Option<MeterValue> {
        None
    }
    fn text(&self, element_id: u32) -> Option<String> {
        (element_id == linkstatus::TEXT && !self.text.is_empty()).then(|| self.text.to_string())
    }
}

// ---------------------------------------------------------------- §6.15 ---

/// One row of an effects window (`EffectInfoRegion`).
#[derive(Debug, Clone, PartialEq)]
pub struct EffectRow {
    pub spell_id: u16,
    pub name: String,
    pub icon: u32,
    /// The §4.13 composite's layers for this spell's icon — resolved by the
    /// caller's `spell_icon` (the DID mappers live outside this crate).
    pub layers: SpellIconLayers,
    /// `GetDuration`: `_start_time + _duration − now`; `None` when the
    /// enchantment is permanent (−1.0).
    pub remaining: Option<f64>,
}

/// `SpellEffectMatchesUIType` (§6.15): type 1 ⇔ the spell's `Beneficial`
/// bit (SpellIndex 0x4); type 2 ⇔ not.
pub fn effect_matches_ui_type(ui_type: u32, beneficial: bool) -> bool {
    match ui_type {
        1 => beneficial,
        2 => !beneficial,
        _ => true,
    }
}

/// `EffectInfoRegion::Update(double)` (§6.15, A·R541): the DOUBLE below 0.0 → "" (tested
/// before truncation, so −0.5 is blank, not "0:00"); else s = trunc(seconds), under an hour
/// "%d:%02d" (minutes, seconds), else "%d:%02d:%02d".
pub fn duration_text(seconds: f64) -> String {
    if seconds < 0.0 {
        return String::new();
    }
    let s = seconds.trunc() as i64;
    if s / 3600 == 0 {
        format!("{}:{:02}", s / 60, s % 60)
    } else {
        format!("{}:{:02}:{:02}", s / 3600, (s % 3600) / 60, s % 60)
    }
}

/// `RebuildList` (§6.15): the duel SURVIVORS (`EnchantmentRegistry::in_effect`, one row per
/// spell category, the stronger layer — A·R541, BUFFLIST1) whose spell passes the window's
/// type, inserted ascending by spell NAME (a byte-wise `strcmp`). A surpassed layer never
/// shows; the row's timer is the winner's own.
/// The remaining time is the record's STORED start (rebased when its message was read,
/// §3.11.2) + its duration − `now`.
/// `spell_layers(spell_id)` is `crate::panels::spell_icon`'s answer for that
/// spell (`widgets.md` §4.13) — the scarab plate, the `ReplaceColor` ring
/// that recolours retail's white icon outline, and the target badge.
pub fn effect_rows(
    registry: &EnchantmentRegistry,
    spells: &SpellBook,
    ui_type: u32,
    now: f64,
    spell_layers: &dyn Fn(u16) -> SpellIconLayers,
) -> Vec<EffectRow> {
    let mut rows: Vec<EffectRow> = Vec::new();
    for e in &registry.in_effect() {
        if !e.spell_id_is_resolvable() {
            continue;
        }
        let Some(spell) = spells.spell(u32::from(e.spell_id())) else {
            continue;
        };
        let beneficial = spell.has_flag(ac_magic::enums::SPELL_INDEX_BENEFICIAL);
        if !effect_matches_ui_type(ui_type, beneficial) {
            continue;
        }
        let row = EffectRow {
            spell_id: e.spell_id(),
            name: spell.name.clone(),
            icon: spell.base.icon_id.raw(),
            layers: spell_layers(e.spell_id()),
            remaining: EnchantmentRegistry::remaining_stored(e, now),
        };
        // GetSortedInsertionPlace: before the first row whose name compares
        // greater, else at the end.
        let at = rows
            .iter()
            .position(|r| r.name.as_bytes() > row.name.as_bytes())
            .unwrap_or(rows.len());
        rows.insert(at, row);
    }
    rows
}

/// One effects window's draw-time state (§6.15): its rows, its selection,
/// and whether the SpellDuration option shows the value column.
pub struct EffectsWindow<'a> {
    pub root: u32,
    pub rows: Vec<EffectRow>,
    pub selected: Option<u16>,
    pub show_duration: bool,
    pub spells: &'a SpellBook,
}

impl EffectsWindow<'_> {
    /// `UpdateSelection`'s info text: no rows → NO SPELLS; a selection →
    /// name + "\n\n" + description; else SELECT A SPELL.
    pub fn info_text(&self, strings: Strings<'_>) -> String {
        if self.rows.is_empty() {
            return strings.ui("ID_Effects_Info_NoSpells", &no_vars);
        }
        match self
            .selected
            .and_then(|id| self.rows.iter().find(|r| r.spell_id == id))
            .and_then(|r| self.spells.spell(u32::from(r.spell_id)))
        {
            Some(spell) => format!("{}\n\n{}", spell.name, spell.desc),
            None => strings.ui("ID_Effects_Info_SelectASpell", &no_vars),
        }
    }
}

/// Both effects windows over the M8 registry.
pub struct EffectsBindings<'a> {
    pub windows: Vec<EffectsWindow<'a>>,
    pub strings: Strings<'a>,
}

impl EffectsBindings<'_> {
    fn window(&self, root: u32) -> Option<&EffectsWindow<'_>> {
        self.windows.iter().find(|w| w.root == root)
    }
    /// The row a list scope addresses: `outer` names the window, `index`
    /// the row.
    fn row(&self, scope: Scope) -> Option<(&EffectsWindow<'_>, &EffectRow)> {
        if scope.host != effects::LIST {
            return None;
        }
        let w = self.window(scope.outer)?;
        Some((w, w.rows.get(scope.index)?))
    }
}

impl Bindings for EffectsBindings<'_> {
    fn meter(&self, _element_id: u32) -> Option<MeterValue> {
        None
    }
    fn text(&self, _element_id: u32) -> Option<String> {
        None
    }
    fn text_in(&self, scope: Scope, element_id: u32) -> Option<String> {
        if element_id == effects::INFO_TEXT {
            return self.window(scope.host).map(|w| w.info_text(self.strings));
        }
        let (w, row) = self.row(scope)?;
        match element_id {
            effects::ROW_NAME => Some(row.name.clone()),
            effects::ROW_VALUE => Some(match row.remaining {
                Some(r) if w.show_duration => duration_text(r),
                _ => String::new(),
            }),
            _ => None,
        }
    }
    fn state_in(&self, scope: Scope, element_id: u32) -> Option<u32> {
        if element_id != effects::ROW_ROOT {
            return None;
        }
        let (w, row) = self.row(scope)?;
        Some(if w.selected == Some(row.spell_id) {
            effects::ROW_STATE_SELECTED
        } else {
            effects::ROW_STATE_NORMAL
        })
    }
    fn icon_in(&self, scope: Scope, element_id: u32) -> Option<BoundIcon> {
        if element_id != effects::ROW_ICON {
            return None;
        }
        let (_, row) = self.row(scope)?;
        // `GetSpellIcon` (§4.13): the spell's `_iconID` composited on its
        // scarab plate, its white outline recoloured by the `ReplaceColor`
        // ring. The finished 32×32 meets the row's icon Field with
        // Blit_3Alpha (§6.15) — pass 1 made it opaque, so that is a paste.
        Some(BoundIcon {
            surface: row.icon,
            layers: row.layers.into(),
            blit: IconBlit::ThreeAlpha,
        })
    }
}

// ---------------------------------------------------------------- §6.16 ---

/// `VitaeSystem::VitaeCPPoolThreshold(v, L)` (§6.16) =
/// trunc((2.5·L^2.5 + 20)·v^5 + 0.5).
pub fn vitae_cp_pool_threshold(vitae: f64, level: u32) -> i64 {
    ((2.5 * f64::from(level).powf(2.5) + 20.0) * vitae.powi(5) + 0.5).trunc() as i64
}

/// `gmVitaeUI::Update` (§6.16): p = 100 − trunc(vitae·100); p ≤ 0 → the
/// full-strength line, else the three vitae strings with
/// EXPERIENCE = threshold(vitae, DeathLevel ∨ Level) − VitaeCpPool.
pub fn vitae_text(strings: Strings<'_>, vitae: f64, ints: &BTreeMap<u32, i32>) -> String {
    let p = 100 - (vitae * 100.0).trunc() as i64;
    if p <= 0 {
        return strings.ui("ID_Vitae_Text_Full", &no_vars);
    }
    let level = ints
        .get(&prop::DEATH_LEVEL)
        .or_else(|| ints.get(&prop::LEVEL))
        .copied()
        .unwrap_or(0)
        .max(0) as u32;
    let pool = i64::from(ints.get(&prop::VITAE_CP_POOL).copied().unwrap_or(0));
    let xp = vitae_cp_pool_threshold(vitae, level) - pool;
    let mut t = strings.ui("ID_Vitae_Text_Vitae", &one_var("PERCENT", VarValue::Int(p)));
    t.push_str(&strings.ui(
        "ID_Vitae_Text_Skills",
        &one_var("PERCENT", VarValue::Int(p)),
    ));
    t.push_str(&strings.ui(
        "ID_Vitae_Text_Experience",
        &one_var("EXPERIENCE", VarValue::Int(xp)),
    ));
    t
}

/// `gmVitaeUI`'s remembered `m_currentVitae` (§6.16), and the two notices that
/// write it. It starts at 1.0; **`PlayerDescReceived` refreshes it** from the
/// login blob, so the character's standing vitae is already remembered before
/// any change is judged and a login never pops the window. After that a
/// `VitaeChanged` value LOWER than the remembered one, while the window is
/// hidden, pops it open (a death); either way the value is remembered.
///
/// The login blob can land on any of three socket pumps (the connect loop, the
/// pre-world screens, the world), so the refresh keys on the session's count of
/// blobs received rather than on one pump's event stream: [`Self::frame`]
/// answers a new blob before it judges the value.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct VitaeWatch {
    pub current: f32,
    /// The session's `player_descriptions_received` as of the last refresh.
    pub descriptions_seen: u64,
}

impl Default for VitaeWatch {
    fn default() -> Self {
        VitaeWatch {
            current: 1.0,
            descriptions_seen: 0,
        }
    }
}

/// `CACQualities::GetVitaeValue()` (§6.16): the registry's `_vitae`
/// `_stat_mod_value`, 1.0 when the slot is empty — the one read both notices
/// and the window's text make.
pub fn registry_vitae(registry: &EnchantmentRegistry) -> f32 {
    ac_character::advance::vitae::value(registry.vitae())
}

impl VitaeWatch {
    /// `RecvNotice_PlayerDescReceived` @ 0xA7700: remember the login blob's
    /// vitae. Pops nothing.
    pub fn player_desc_received(&mut self, registry: &EnchantmentRegistry) {
        self.current = registry_vitae(registry);
    }

    /// `RecvNotice_VitaeChanged` @ 0xA7720: `true` when the window must be
    /// shown (`SetPanelVisibility(15, true)`) — hidden AND lower than the
    /// remembered value. Then the value is remembered.
    pub fn vitae_changed(&mut self, registry: &EnchantmentRegistry, window_hidden: bool) -> bool {
        let vitae = registry_vitae(registry);
        let pop = window_hidden && vitae < self.current;
        self.current = vitae;
        pop
    }

    /// One frame's notices, in retail's order: a login blob the watch has not
    /// yet seen is `PlayerDescReceived` (remember its vitae), then the
    /// registry's value is judged as `VitaeChanged`. `descriptions` is
    /// `Session::player_descriptions_received`.
    pub fn frame(
        &mut self,
        descriptions: u64,
        registry: &EnchantmentRegistry,
        window_hidden: bool,
    ) -> bool {
        if descriptions != self.descriptions_seen {
            self.descriptions_seen = descriptions;
            self.player_desc_received(registry);
        }
        self.vitae_changed(registry, window_hidden)
    }
}

pub struct VitaeBindings<'a> {
    pub vitae: f64,
    pub ints: &'a BTreeMap<u32, i32>,
    pub strings: Strings<'a>,
}

impl Bindings for VitaeBindings<'_> {
    fn meter(&self, _element_id: u32) -> Option<MeterValue> {
        None
    }
    fn text(&self, element_id: u32) -> Option<String> {
        (element_id == vitae::TEXT).then(|| vitae_text(self.strings, self.vitae, self.ints))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ac_dat::stringtable::IHash;
    use ac_dat::stringtable::StringTable;

    fn w(s: &str) -> Vec<u16> {
        s.encode_utf16().collect()
    }

    /// A table entry as the DAT stores it: a line break in a fragment below is written
    /// `\n` in this file for readability and stored here as the TWO characters `\` `n` —
    /// `dat/stringmeta.md` §3.9's escape (the retail census: `\n` is the escape shipped
    /// 4,635 times). It has to be the escape: §3.1's pipeline is meta-render →
    /// `StripMetaLetters` (which right-trims WHITESPACE, §3.9) → `UnescapeString`, so a raw
    /// LF at a string's end would be trimmed where the stored escape survives to become
    /// the break.
    fn entry(frags: &[&str], vars: &[&str]) -> TableString {
        TableString {
            redirect: 0,
            strings: frags.iter().map(|f| w(&f.replace('\n', "\\n"))).collect(),
            variables: vars
                .iter()
                .map(|v| compute_str_hash(v.as_bytes()))
                .collect(),
            var_names_flag: false,
            var_names: Vec::new(),
            key: 0,
            table_did: 0,
        }
    }

    /// The UI + Calendar tables as the English DAT stores the §6.13–§6.16
    /// strings (fragments dumped from the 2015 set).
    fn tables() -> StringTables {
        let mut ui: Vec<(u32, TableString)> = Vec::new();
        let mut add = |key: &str, frags: &[&str], vars: &[&str]| {
            ui.push((compute_str_hash(key.as_bytes()), entry(frags, vars)));
        };
        add(
            "ID_CharacterInfo_Birth",
            &["You were born on ", ".\n"],
            &["DATE"],
        );
        add(
            "ID_CharacterInfo_Played",
            &["You have played for ", ".\n"],
            &["DURATION"],
        );
        add(
            "ID_CharacterInfo_Deaths_None",
            &["You have never died!\n"],
            &[],
        );
        add(
            "ID_CharacterInfo_Deaths_One",
            &["You have died only once!\n"],
            &[],
        );
        add(
            "ID_CharacterInfo_Deaths_Two",
            &["You have died twice.\n"],
            &[],
        );
        add(
            "ID_CharacterInfo_Deaths_Many",
            &["You have died ", " times.\n"],
            &["DEATHS"],
        );
        add(
            "ID_CharacterInfo_Resists",
            &[
                "Natural Resistances: ",
                "\nDrain Resistances: ",
                "\nRegeneration Bonus: ",
                "\n",
            ],
            &["RESIST", "RESIST", "REGEN"],
        );
        add(
            "ID_CharacterInfo_Innates",
            &[
                "Innate Strength: ",
                "\nInnate Endurance: ",
                "\nInnate Coordination: ",
                "\nInnate Quickness: ",
                "\nInnate Focus: ",
                "\nInnate Self: ",
                "\n",
            ],
            &[
                "STRENGTH",
                "ENDURANCE",
                "COORDINATION",
                "QUICKNESS",
                "FOCUS",
                "SELF",
            ],
        );
        add(
            "ID_CharacterInfo_Chess",
            &["Chess Rank: ", "\n"],
            &["CHESS"],
        );
        add(
            "ID_CharacterInfo_Fishing",
            &["Fishing Skill: ", "\n"],
            &["FISHING"],
        );
        add(
            "ID_CharacterInfo_Mastery_Melee",
            &["Your melee mastery is ", ".\n"],
            &["MASTERY"],
        );
        add(
            "ID_CharacterInfo_Mastery_Ranged",
            &["Your ranged mastery is ", ".\n\n"],
            &["MASTERY"],
        );
        add(
            "ID_CharacterInfo_Mastery_Summoning",
            &["Your summoning mastery is ", ".\n\n"],
            &["MASTERY"],
        );
        add(
            "ID_CharacterInfo_Luminance_Header",
            &["Luminance Augmentations:\n\n"],
            &[],
        );
        add(
            "ID_CharacterInfo_Luminance_Base_Damage",
            &[
                "Aura of Valor. Your Damage Rating is increased by ",
                ".\n\n",
            ],
            &["NUM_AUGMENTATIONS"],
        );
        add(
            "ID_CharacterInfo_Luminance_Spec_Damage",
            &[
                "Aura of Destruction. Your Seer grants you an increase to Damage Rating of ",
                ".\n\n",
            ],
            &["NUM_AUGMENTATIONS"],
        );
        add(
            "ID_CharacterInfo_Luminance_Base_Mana_Use",
            &["Aura of Mana Flow. The mana consumption of your items is decreased by a rating of ", ".\n\n"],
            &["NUM_AUGMENTATIONS"],
        );
        add(
            "ID_CharacterInfo_Augmentation_Attribute_Strength",
            &[
                "You have augmented your Innate Strength ",
                " {time[1]|times}.\n\n",
            ],
            &["NUM_AUGMENTATIONS"],
        );
        add(
            "ID_CharacterInfo_Augmentation_BonusXP",
            &["You have augmented your ability to learn from your experiences.\n\n"],
            &[],
        );
        add(
            "ID_CharacterInfo_Load_None",
            &["You are not overburdened at this time.\n"],
            &[],
        );
        add(
            "ID_CharacterInfo_Load_Burdened",
            &[
                "You are currently overburdened by ",
                " burden units. This is reducing your Run, Jump, Melee Defense and Missile Defense skills by ",
                "%.\n",
            ],
            &["BURDEN", "PENALTY"],
        );
        add(
            "ID_CharacterInfo_Load_Augmentations",
            &[
                "You have been augmented ",
                " times with the Might of the Seventh Mule. This has increased your carrying capacity by ",
                "%.\n",
            ],
            &["NUM_AUGMENTATIONS", "ADDITIONAL_LOAD"],
        );
        add(
            "ID_LinkStatus_Info",
            &["The Link Indicator shows the current status of your connection to the game servers."],
            &[],
        );
        add(
            "ID_LinkStatus_Colors",
            &["\n\nGREEN = your link is good.\nYELLOW = no packets for at least 5 sec.\nRED = no packets for at least 20 sec."],
            &[],
        );
        add(
            "ID_LinkStatus_Disconnect",
            &["\n\nIf approximately forty seconds pass without receiving a packet, you will be disconnected from the server."],
            &[],
        );
        add(
            "ID_LinkStatus_PacketLoss",
            &["\n\n\nPacket loss for the last 10 sec: ", "%"],
            &["PACKET_LOSS"],
        );
        add(
            "ID_LinkStatus_Ping",
            &[
                "\n\nRoundtrip Ping time to Server: ",
                " ms\n(Includes Internet latency)",
            ],
            &["PING"],
        );
        add("ID_Effects_Info_NoSpells", &["NO SPELLS"], &[]);
        add("ID_Effects_Info_SelectASpell", &["SELECT A SPELL"], &[]);
        add(
            "ID_Vitae_Text_Full",
            &["Your Vitae, or life force, is at full strength."],
            &[],
        );
        add(
            "ID_Vitae_Text_Vitae",
            &[
                "Due to your recent death, you have temporarily lost ",
                "% of your Vitae, or life force.",
            ],
            &["PERCENT"],
        );
        add(
            "ID_Vitae_Text_Skills",
            &["\n\nThis means that your health, stamina, mana, and skills are temporarily reduced by ", "%.  A reduction of less than 15% will not hinder you much, but beware losing much more than that."],
            &["PERCENT"],
        );
        add(
            "ID_Vitae_Text_Experience",
            &[
                "\n\nYou will regain 1% of your Vitae once you earn ",
                " more experience.",
            ],
            &["EXPERIENCE"],
        );
        let cal = vec![(
            compute_str_hash(b"ID_DurationFormat"),
            entry(
                &[
                    "#1:",
                    "#1:{ year[1!b]| years[!b]}#2:{ [!b]}#2:",
                    "#2:{ month[1!b]| months[!b]}#3:{ [!b]}#3:",
                    "#3:{ week[1!b]| weeks[!b]}#4:{ [!b]}#4:",
                    "#4:{ day[1!b]| days[!b]}#5:{ [!b]}#5:",
                    "#5:{ hour[1!b]| hours[!b]}#6:{ [!b]}#6:",
                    "#6:{ minute[1!b]| minutes[!b]}#7:{ [!b]}#7:",
                    "#7:{ second[1!b]| seconds[!b]}",
                ],
                &[
                    "YEARS", "MONTHS", "WEEKS", "DAYS", "HOURS", "MINUTES", "SECONDS",
                ],
            ),
        )];
        let mut st = StringTables::new();
        for (did, entries) in [(UI_TABLE, ui), (CALENDAR_TABLE, cal)] {
            st.insert(
                did,
                StringTable {
                    did,
                    version: 1,
                    strings: IHash {
                        bucket_index: 0,
                        entries,
                    },
                },
            );
        }
        st
    }

    fn sheet_with(init: [u32; 6], ranks: [u32; 6]) -> CharacterSheet {
        use ac_object::qualities::Attribute;
        let mut s = CharacterSheet::new();
        for i in 0..6 {
            s.attributes[i] = Some(Attribute {
                ranks: ranks[i],
                init_level: init[i],
                xp_spent: 0,
            });
        }
        s
    }

    #[test]
    fn played_duration_matches_the_retail_line() {
        let t = tables();
        let fmt = NumberFormat::default();
        let s = Strings {
            tables: &t,
            fmt: &fmt,
        };
        // 1 week 5 days 2 hours 52 minutes 29 seconds.
        let secs = 604_800 + 5 * 86_400 + 2 * 3_600 + 52 * 60 + 29;
        assert_eq!(
            query_duration(secs, s),
            "1 week 5 days 2 hours 52 minutes 29 seconds"
        );
        assert_eq!(query_duration(1, s), "1 second");
        assert_eq!(query_duration(0, s), "");
    }

    #[test]
    fn character_info_blocks_in_code_order() {
        let t = tables();
        let fmt = NumberFormat::default();
        let s = Strings {
            tables: &t,
            fmt: &fmt,
        };
        let mut ints = BTreeMap::new();
        ints.insert(prop::AGE, 90);
        ints.insert(prop::NUM_DEATHS, 34);
        ints.insert(218, 1); // Strength augmented once → "time"
        ints.insert(333, 7); // Aura of Valor split: base 5, spec 2
        ints.insert(339, 3); // Mana Flow ×5 → 15
        ints.insert(234, 1); // BonusXP fixed
        ints.insert(327, 2); // Nether: no string → the placeholder (§6.13, A·R501)
                             // Raw Str 100 (init 10 + 90 ranks) + End 100 → s = 200 "None",
                             // r = 300 "Poor".
        let sheet = sheet_with([10, 10, 10, 10, 10, 10], [90, 90, 0, 0, 0, 0]);
        let inputs = CharInfoInputs {
            ints: &ints,
            sheet: &sheet,
            load: Some(0.5),
            capacity: 1000,
        };
        let text = character_info_text(&inputs, s);
        let want = "You have played for 1 minute 30 seconds.\nYou have died 34 times.\n\
                    \nNatural Resistances: None\nDrain Resistances: None\nRegeneration Bonus: Poor\n\
                    \nInnate Strength: 10\nInnate Endurance: 10\nInnate Coordination: 10\nInnate Quickness: 10\nInnate Focus: 10\nInnate Self: 10\n\
                    \nChess Rank: 1,400\nFishing Skill: 0\n\
                    \nLuminance Augmentations:\n\n\
                    Aura of Valor. Your Damage Rating is increased by 5.\n\n\
                    Aura of Destruction. Your Seer grants you an increase to Damage Rating of 2.\n\n\
                    Aura of Mana Flow. The mana consumption of your items is decreased by a rating of 15.\n\n\
                    You have augmented your Innate Strength 1 time.\n\n\
                    <string table error; token: 0x047F8CA2 tableDID: 0x23000001>\
                    You have augmented your ability to learn from your experiences.\n\n\
                    \nYou are not overburdened at this time.\n";
        assert_eq!(text, want);
    }

    #[test]
    fn overburdened_load_block_and_the_thresholds() {
        let t = tables();
        let fmt = NumberFormat::default();
        let s = Strings {
            tables: &t,
            fmt: &fmt,
        };
        let mut ints = BTreeMap::new();
        ints.insert(prop::ENCUMBRANCE_VAL, 1500);
        ints.insert(prop::AUG_CARRYING_CAPACITY, 2);
        let sheet = sheet_with([10; 6], [0; 6]);
        let inputs = CharInfoInputs {
            ints: &ints,
            sheet: &sheet,
            load: Some(1.5),
            capacity: 1000,
        };
        let text = character_info_text(&inputs, s);
        // LoadMod(1.5) = 0.5 → PENALTY = (10 − 5)·10 = 50; BURDEN = 500;
        // ADDITIONAL_LOAD = 20·n = 40, "added as a float variable with **precision 0**, so
        // it renders `20`, `40`, … (never `40.00`)" — `ui/augmentations.md` §3 (A·R360).
        assert!(
            text.ends_with(
                "You are currently overburdened by 500 burden units. This is reducing your Run, Jump, \
                 Melee Defense and Missile Defense skills by 50%.\nYou have been augmented 2 times with \
                 the Might of the Seventh Mule. This has increased your carrying capacity by 40%.\n"
            ),
            "{text}"
        );
        assert_eq!(load_mod(0.99), 1.0);
        assert_eq!(load_mod(1.25), 0.75);
        assert_eq!(load_mod(2.0), 0.0);
        assert_eq!(resist_word(200), "None");
        assert_eq!(resist_word(201), "Poor");
        assert_eq!(resist_word(320), "Mediocre");
        assert_eq!(resist_word(441), "Indomitable");
        assert_eq!(regen_word(346), "Poor");
        assert_eq!(regen_word(690), "Resilient");
        assert_eq!(melee_mastery_name(11), "Two Handed Weapons");
        assert_eq!(ranged_mastery_name(12), "Magical Spells");
        assert_eq!(summoning_mastery_name(3), "Naturalist");
        assert_eq!(summoning_mastery_name(9), "Unknown");
    }

    #[test]
    fn civil_date_and_the_locale_pattern() {
        // 2026-08-06 13:04:08 UTC.
        assert_eq!(civil_from_unix(1_786_021_448), (2026, 8, 6, 13, 4, 8));
        assert_eq!(civil_from_unix(0), (1970, 1, 1, 0, 0, 0));
        // The pattern (zone-independent parts): 12-hour clock, no padding.
        let s = format_local_datetime(1_786_021_448);
        assert!(
            s.starts_with("8/6/2026 ") || s.starts_with("8/7/2026 "),
            "{s}"
        );
        assert!(s.ends_with(" AM") || s.ends_with(" PM"), "{s}");
    }

    #[test]
    fn link_status_text_and_packet_loss() {
        let t = tables();
        let fmt = NumberFormat::default();
        let s = Strings {
            tables: &t,
            fmt: &fmt,
        };
        let text = link_status_text(s, 0.0, None);
        assert!(text.contains("Packet loss for the last 10 sec: 0.00%"));
        assert!(
            text.ends_with("Roundtrip Ping time to Server: ???? ms\n(Includes Internet latency)")
        );
        let text = link_status_text(s, 12.5, Some(217.4));
        assert!(text.contains("12.50%"));
        assert!(text.contains("Server: 217 ms"));
        assert_eq!(packet_loss_ratio(0, 0, 0, 0), 0.0);
        assert_eq!(packet_loss_ratio(60, 40, 5, 5), 0.2);

        // **§6.14's window is 40 SNAPSHOTS at 2 s, not ten one-second buckets
        // (A·R81).** The string's "last 10 sec" is prose, and taking it literally is
        // what produced the old reading.
        let mut stats = LinkStats::default();
        // One datagram pair a second for 20 s, plus one resend near the end.
        for i in 0..20 {
            stats.record(f64::from(i), Datagram::Received);
            stats.record(f64::from(i), Datagram::Sent);
        }
        stats.record(19.5, Datagram::Retransmit);
        // ~10 snapshots have fired (one per 2 s), and NOT 20 — the cadence is the
        // snapshot's, not the datagram's.
        let taken = stats.snapshots();
        assert!((9..=10).contains(&taken), "snapshots taken: {taken}");
        // **Counts since the last snapshot are NOT in the ratio.** The resend at 19.5
        // lands in the pending accumulator; the last snapshot fired at 18.0 and the
        // next is not due until 20.0, so at 19.9 the string still reads zero loss.
        // Retail's snapshot is what moves a count into the rings, so a datagram is
        // invisible until the next one fires — a real latency, not a rounding.
        assert_eq!(stats.packet_loss(19.9), 0.0, "still pending at 19.9");
        // One snapshot later it is in, and the whole run is still inside 40 slots.
        let loss = stats.packet_loss(20.5);
        assert!(loss > 0.0 && loss < 0.1, "loss over the rings: {loss}");
        // …and at 32 s it has NOT rolled out, which is the whole correction: the old
        // ten-second window dropped it and read 0.0 here.
        assert!(stats.packet_loss(32.0) > 0.0, "40 × 2 s is 80 s, not 10");

        // The eviction really happens, at 40 and not before. One snapshot carrying a
        // resend, then 40 empty ones: the first is gone and the ratio is 0.
        let mut aged = LinkStats::default();
        aged.record(0.0, Datagram::Received);
        aged.record(0.0, Datagram::Sent);
        aged.record(0.0, Datagram::Retransmit);
        for i in 1..=41 {
            aged.packet_loss(f64::from(i) * LINK_SNAPSHOT_SECS);
        }
        assert_eq!(aged.snapshots(), LINK_AVERAGER_SLOTS);
        assert_eq!(aged.packet_loss(100.0), 0.0, "the oldest slot is evicted");

        let mut stats = LinkStats::default();
        let mut clock = LinkStatusClock::default();
        clock.tick(0.0, false, &mut stats, s);
        assert_eq!(clock.text(), "");
        stats.record(1.0, Datagram::Received);
        clock.tick(1.0, true, &mut stats, s);
        assert!(clock.text().contains("0.00%"));
        let first = clock.text().to_string();
        stats.record(2.0, Datagram::Retransmit);
        clock.tick(3.0, true, &mut stats, s);
        assert_eq!(clock.text(), first, "no refresh inside 5 s");
        clock.tick(6.5, true, &mut stats, s);
        // The RAW ratio prints (2·1 / 1 = 2.00), as §6.14 says.
        assert!(
            clock.text().contains("2.00%"),
            "refreshed after 5 s: {}",
            clock.text()
        );
        // Hidden again: the clock stops; shown, it rebuilds at once.
        clock.tick(7.0, false, &mut stats, s);
        stats.record(7.5, Datagram::Received);
        // The tick is at 9.0, not 8.0, and the reason is §6.14's snapshot cadence
        // (A·R81): at 8.0 the datagram recorded at 7.5 is still in the pending
        // accumulator — the last snapshot fired at 6.5 — so the ratio would not have
        // moved. 9.0 crosses the 2 s boundary, the count reaches its ring, and the
        // denominator grows to 2. **The clock's own 5 s refresh is not what gates
        // this**; the hidden→shown flip rebuilds at once either way.
        clock.tick(9.0, true, &mut stats, s);
        assert!(clock.text().contains("1.00%"), "{}", clock.text());
    }

    #[test]
    fn effect_duration_column_and_type_filter() {
        // A·R541: the sign is tested on the double BEFORE truncation — −0.5 is blank.
        assert_eq!(duration_text(-0.5), "");
        assert_eq!(duration_text(-1.5), "");
        assert_eq!(duration_text(59.9), "0:59");
        assert_eq!(duration_text(3599.0), "59:59");
        assert_eq!(duration_text(3600.0), "1:00:00");
        assert_eq!(duration_text(64_842.0), "18:00:42");
        assert!(effect_matches_ui_type(1, true));
        assert!(!effect_matches_ui_type(1, false));
        assert!(effect_matches_ui_type(2, false));
        assert!(!effect_matches_ui_type(2, true));
        assert!(effect_matches_ui_type(0, true) && effect_matches_ui_type(0, false));
    }

    #[test]
    fn vitae_threshold_and_text() {
        // (2.5·50^2.5 + 20)·0.95^5 + 0.5 → (2.5·17677.67 + 20) = 44214.17 ×
        // 0.77378 = 34212.34 → +0.5 → trunc = 34212.
        let v = vitae_cp_pool_threshold(0.95, 50);
        assert_eq!(v, 34_212);
        // (2.5 + 20)·1 + 0.5 = 23.0.
        assert_eq!(vitae_cp_pool_threshold(1.0, 1), 23);
        let t = tables();
        let fmt = NumberFormat::default();
        let s = Strings {
            tables: &t,
            fmt: &fmt,
        };
        let mut ints = BTreeMap::new();
        assert_eq!(
            vitae_text(s, 1.0, &ints),
            "Your Vitae, or life force, is at full strength."
        );
        ints.insert(prop::LEVEL, 50);
        ints.insert(prop::VITAE_CP_POOL, 213);
        let text = vitae_text(s, 0.95, &ints);
        assert!(text
            .starts_with("Due to your recent death, you have temporarily lost 5% of your Vitae"));
        assert!(text.contains("reduced by 5%."));
        assert!(
            text.ends_with("once you earn 33,999 more experience."),
            "{text}"
        );
        // DeathLevel wins over Level when present.
        ints.insert(prop::DEATH_LEVEL, 1);
        let text = vitae_text(s, 0.95, &ints);
        assert!(
            text.ends_with("once you earn -196 more experience."),
            "{text}"
        );

        let mut watch = VitaeWatch::default();
        let reg = crate::inq::vitae_registry;
        assert!(!watch.vitae_changed(&EnchantmentRegistry::new(), true));
        assert!(
            watch.vitae_changed(&reg(0.95), true),
            "a loss while hidden pops the window"
        );
        assert!(
            !watch.vitae_changed(&reg(0.95), true),
            "the same value again does not"
        );
        assert!(
            !watch.vitae_changed(&reg(0.90), false),
            "a loss while shown does nothing"
        );
        assert!(
            !watch.vitae_changed(&reg(0.96), true),
            "recovery never pops"
        );
    }

    /// The live witness (2026-09-16): our Vitae window opened on every login;
    /// retail's does not. §6.16: `m_currentVitae` starts at 1.0 and
    /// `PlayerDescReceived` refreshes it, so the login blob's vitae is already
    /// remembered when the first `VitaeChanged` is judged; a death (a LOWER
    /// value) pops the window, a recovery does not. The window's text then
    /// reads the new value: p = 100 − trunc(vitae·100), EXPERIENCE =
    /// VitaeCPPoolThreshold(vitae, DeathLevel ∨ Level) − VitaeCpPool.
    #[test]
    fn the_login_blob_is_remembered_so_only_a_death_pops_the_vitae_window() {
        let reg = crate::inq::vitae_registry;
        let mut watch = VitaeWatch::default();
        // The login blob (the session's first), vitae 0.85, the window hidden:
        // the frame refreshes first, then judges — nothing opens.
        assert!(
            !watch.frame(1, &reg(0.85), true),
            "a login with standing vitae opens nothing"
        );
        assert!(!watch.frame(1, &reg(0.85), true));
        // Without the refresh, the same blob against the initial 1.0 is a "loss"
        // — the login pop reported.
        assert!(VitaeWatch::default().vitae_changed(&reg(0.85), true));
        // A death: 0.85 → 0.80 pops it.
        assert!(watch.frame(1, &reg(0.80), true), "a death opens the window");
        let t = tables();
        let fmt = NumberFormat::default();
        let s = Strings {
            tables: &t,
            fmt: &fmt,
        };
        let mut ints = BTreeMap::new();
        ints.insert(prop::LEVEL, 117);
        ints.insert(prop::VITAE_CP_POOL, 1_000);
        let vitae = f64::from(registry_vitae(&reg(0.80)));
        let text = vitae_text(s, vitae, &ints);
        assert!(
            text.contains("temporarily lost 20% of your Vitae"),
            "{text}"
        );
        assert!(text.contains("reduced by 20%."), "{text}");
        // trunc((2.5·117^2.5 + 20)·0.8^5 + 0.5) − 1000.
        let owed = vitae_cp_pool_threshold(vitae, 117) - 1_000;
        let expect = ((2.5 * 117f64.powf(2.5) + 20.0) * vitae.powi(5) + 0.5).trunc() as i64 - 1_000;
        assert_eq!(owed, expect);
        assert!(
            text.ends_with(&format!("once you earn {} more experience.", fmt.int(owed))),
            "{text}"
        );
        // Closed by the player, then a partial recovery: a rise never pops.
        assert!(!watch.frame(1, &reg(0.81), true), "a rise opens nothing");
        // Exit to Character, then a relogin after another death elsewhere: the
        // second blob carries 0.75 and is remembered, not judged against 0.81.
        assert!(
            !watch.frame(2, &reg(0.75), true),
            "a relogin's blob refreshes again"
        );
    }
}

//! The combat text — `ui/chat.md` §3.13 (A·R243): every combat event that prints, its
//! sentence and its chat type.
//!
//! Of the ten combat opcodes (`net/messages-inbound.md` §3.9) exactly six reach
//! `AddTextToScroll` (§3.13.1): the four notifications `0x01B1`–`0x01B4`, the folded
//! victim/killer pair `0x01AC`/`0x01AD`, and `0x019E` for a bystander. `0x01A7`, `0x01B8`
//! and `0x01C0` print nothing. One event, one line (§3.13.2 item 1): [`combat_line`] is a
//! pure function of the decoded message, and the caller hands its [`CombatLine`] to the
//! one funnel (`ClientSystem::AddTextToScroll`, §3.1) with window 0 — after asking the
//! global squelch of type 6 when [`CombatLine::squelch_gated`] (§3.13.2 item 3).
//!
//! Every word is the client's own `.rdata` literal as §3.13.5–§3.13.7 list them; none
//! comes from a DAT string table.

use ac_proto::combatevents::CombatEvent;

use crate::enums::{severity, BodyPart, DamageType, Severity};

/// `0x16` Combat_Self — "you hit" and "you missed" (§3.13.10: `colorLightRed`).
pub const COMBAT_SELF: u32 = 0x16;
/// `0x15` Combat_Enemy — "you were hit" and "you evaded" (§3.13.10: `colorDarkRed`).
pub const COMBAT_ENEMY: u32 = 0x15;
/// `0` Default — the server's kill / death sentences (§3.13.10: `colorGreen`).
pub const DEFAULT_TYPE: u32 = 0;
/// Message type **6 "Combat"** — the type the four notifications' squelch gate asks
/// (`IsSquelched(0, "", 6)`), which is NOT the type they print at (§3.13.2 item 3).
pub const COMBAT_SQUELCH_TYPE: u32 = 6;
/// The client's own combat refusals print at `0x1A`, the error type (§3.13.8).
pub const REFUSAL_TYPE: u32 = 0x1A;
/// `ClientCombatSystem::ExecuteAttack` / `StartAttackRequest` with no valid attack
/// target (§3.13.8) — the sentence for [`crate::AttackRequest::NoTarget`].
pub const NO_TARGET: &str = "You must select a valid combat target before attacking";

/// One line for the funnel: the built sentence (closing `\n` included — §3.1 step 2
/// strips it), the type it prints at, and whether the global squelch of type 6 is asked
/// first (the four notifications; never the kill / death lines).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CombatLine {
    pub text: String,
    pub chat_type: u32,
    pub squelch_gated: bool,
}

/// The line one combat event prints, or `None` for the events that print nothing
/// (§3.13.1) and for an empty kill / death sentence (§3.13.9). `player` is
/// `SmartBox::player_id` — `0x019E` prints only when it is neither the victim nor the
/// killer.
pub fn combat_line(ev: &CombatEvent, player: Option<u32>) -> Option<CombatLine> {
    let gated = |text: String, chat_type: u32| {
        Some(CombatLine {
            text,
            chat_type,
            squelch_gated: true,
        })
    };
    let verbatim = |text: &str| {
        (!text.is_empty()).then(|| CombatLine {
            text: text.to_string(),
            chat_type: DEFAULT_TYPE,
            squelch_gated: false,
        })
    };
    match ev {
        CombatEvent::AttackerNotification {
            defender,
            damage_type,
            percent,
            damage,
            critical,
            conditions,
        } => gated(
            you_hit(
                &defender.text(),
                *damage_type,
                *percent,
                *damage,
                *critical,
                *conditions,
            ),
            COMBAT_SELF,
        ),
        CombatEvent::DefenderNotification {
            attacker,
            damage_type,
            percent,
            damage,
            body_part,
            critical,
            conditions,
        } => gated(
            you_were_hit(
                &attacker.text(),
                *damage_type,
                *percent,
                *damage,
                *body_part,
                *critical,
                *conditions,
            ),
            COMBAT_ENEMY,
        ),
        CombatEvent::EvasionAttackerNotification { defender } => gated(
            format!("{} evaded your attack.\n", defender.text()),
            COMBAT_SELF,
        ),
        CombatEvent::EvasionDefenderNotification { attacker } => {
            gated(format!("You evaded {}!\n", attacker.text()), COMBAT_ENEMY)
        }
        CombatEvent::VictimNotification { message }
        | CombatEvent::KillerNotification { message } => verbatim(&message.text()),
        CombatEvent::PlayerKilled {
            message,
            victim,
            killer,
        } => {
            let me = player.unwrap_or(0);
            if me == *victim || me == *killer {
                return None;
            }
            verbatim(&message.text())
        }
        CombatEvent::AttackDone { .. }
        | CombatEvent::CombatCommenceAttack
        | CombatEvent::UpdateHealth { .. } => None,
    }
}

/// `0x01B1` (§3.13.3): *prefix* `You %s %s for %d point%s of %sdamage!` [*tail*].
fn you_hit(
    defender: &str,
    damage_type: u32,
    percent: f64,
    damage: u32,
    critical: u32,
    conditions: u64,
) -> String {
    // Only the low dword of `conditions` is tested.
    let c = conditions as u32;
    let mut s = String::new();
    if critical != 0 {
        s.push_str("Critical hit!  ");
    }
    if c & 8 != 0 {
        s.push_str("Overpower! ");
    }
    if c & 4 != 0 {
        s.push_str("Sneak Attack! ");
    }
    if c & 2 != 0 {
        s.push_str("Recklessness! ");
    }
    let (verb, _) = hit_adjectives(damage_type, percent);
    s.push_str(&format!(
        "You {verb} {defender} for {damage} point{} of {}damage!",
        plural(damage),
        damage_word(damage_type)
    ));
    if c & 1 != 0 {
        s.push_str(
            " Your target's Critical Protection augmentation allows them to avoid your critical hit!",
        );
    }
    s.push('\n');
    s
}

/// `0x01B2` (§3.13.4): *prefix* *attacker* *verb₃* ` your ` *part* ` for ` … [*tail*].
/// The chain's `you` form is taken only when the part word is empty, which
/// [`BodyPart::label`] never is — so it is not reachable and not built.
fn you_were_hit(
    attacker: &str,
    damage_type: u32,
    percent: f64,
    damage: u32,
    body_part: u32,
    critical: u32,
    conditions: u64,
) -> String {
    let c = conditions as u32;
    let mut s = String::new();
    if critical != 0 {
        s.push_str("Critical hit! ");
    }
    if c & 8 != 0 {
        s.push_str("Overpower! ");
    }
    if c & 4 != 0 {
        s.push_str("Sneak Attack! ");
    }
    if c & 2 != 0 {
        s.push_str("Reckless! ");
    }
    let (_, verb) = hit_adjectives(damage_type, percent);
    s.push_str(&format!(
        "{attacker} {verb} your {} for {damage} point{} of {}damage!",
        part_word(body_part),
        plural(damage),
        damage_word(damage_type)
    ));
    if c & 1 != 0 {
        s.push_str(" Your Critical Protection augmentation allows you to avoid a critical hit!");
    }
    s.push('\n');
    s
}

fn plural(damage: u32) -> &'static str {
    if damage == 1 {
        ""
    } else {
        "s"
    }
}

/// `CombatSystem::InqCombatHitAdjectives(damage_type, percent)` (§3.13.5): the
/// (first-person, third-person) verb. A negative `percent` writes no word (both empty);
/// a type outside the nine is `hit` / `hits` in every band. Five types store both words;
/// the other four store the first person and build the third by appending `s`.
pub fn hit_adjectives(damage_type: u32, percent: f64) -> (String, String) {
    let Some(band) = severity(percent) else {
        return (String::new(), String::new());
    };
    let i = match band {
        Severity::Slightest => 0,
        Severity::Moderate => 1,
        Severity::Heavy => 2,
        Severity::Devastating => 3,
    };
    const SLASH: [(&str, &str); 4] = [
        ("scratch", "scratches"),
        ("cut", "cuts"),
        ("slash", "slashes"),
        ("mangle", "mangles"),
    ];
    const BLUDGEON: [(&str, &str); 4] = [
        ("graze", "grazes"),
        ("bash", "bashes"),
        ("smash", "smashes"),
        ("crush", "crushes"),
    ];
    const FIRE: [(&str, &str); 4] = [
        ("singe", "singes"),
        ("scorch", "scorches"),
        ("burn", "burns"),
        ("incinerate", "incinerates"),
    ];
    const ELECTRIC: [(&str, &str); 4] = [
        ("spark", "sparks"),
        ("shock", "shocks"),
        ("jolt", "jolts"),
        ("blast", "blasts"),
    ];
    const PIERCE: [&str; 4] = ["nick", "stab", "impale", "gore"];
    const COLD: [&str; 4] = ["numb", "chill", "frost", "freeze"];
    const ACID: [&str; 4] = ["blister", "sear", "corrode", "dissolve"];
    const HEALTH: [&str; 4] = ["drain", "exhaust", "siphon", "deplete"];
    const NETHER: [&str; 4] = ["scar", "twist", "wither", "eradicate"];
    let both = |t: &[(&str, &str); 4]| (t[i].0.to_string(), t[i].1.to_string());
    let plus_s = |t: &[&str; 4]| (t[i].to_string(), format!("{}s", t[i]));
    match DamageType(damage_type) {
        DamageType::SLASH => both(&SLASH),
        DamageType::PIERCE => plus_s(&PIERCE),
        DamageType::BLUDGEON => both(&BLUDGEON),
        DamageType::COLD => plus_s(&COLD),
        DamageType::FIRE => both(&FIRE),
        DamageType::ACID => plus_s(&ACID),
        DamageType::ELECTRIC => both(&ELECTRIC),
        DamageType::HEALTH => plus_s(&HEALTH),
        DamageType::NETHER => plus_s(&NETHER),
        _ => ("hit".to_string(), "hits".to_string()),
    }
}

/// *dtype* (§3.13.6): `AppraisalSystem::DamageTypeToString` lower-cased (`_strlwr`) plus
/// one space, or nothing when the type has no word.
fn damage_word(damage_type: u32) -> String {
    let w = DamageType(damage_type).appraisal_name();
    if w.is_empty() {
        w
    } else {
        format!("{} ", w.to_ascii_lowercase())
    }
}

/// *part* (§3.13.7): `BodyPartToString` then `EmapToDisplay::LowerCaseRemoveUnderscores`
/// — `_` → space, lower-cased (`LOWER_LEG` → `lower leg`).
fn part_word(body_part: u32) -> String {
    BodyPart(body_part)
        .label()
        .replace('_', " ")
        .to_ascii_lowercase()
}

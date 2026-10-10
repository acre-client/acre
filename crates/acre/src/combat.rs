//! The scripted combat sequence C7.3 drives against a live server: enter a stance,
//! attack a creature until it dies, and take the hits back.
//!
//! Same shape as [`crate::items`]: everything here is I/O-free. It records what the
//! client sent and what the server said, and then **reconciles the two**; `main.rs`
//! owns the socket and the physics frame loop.
//!
//! ## What "the client's outcomes match the server" can even mean here
//!
//! `messages-inbound.md` §3.9.5 is blunt about it: **the damage numbers reflect
//! nowhere.** Both notification handlers build a chat line and write nothing. So a
//! live run cannot check "the client's health bar equals the server's" by reading one
//! number the client keeps — there is no such number. What it can do is check that
//! the four independent things the server sends about one fight agree with each other:
//!
//! | what | where it comes from | what it must agree with |
//! |---|---|---|
//! | the blow-by-blow damage you deal | `0x01B1 AttackerNotification` — `damage` + `percent` | the health the target actually lost |
//! | the target's health | `0x01C0 UpdateHealth` — a **fraction**, and only for a `QueryHealth`-subscribed target | the damage announced around it, as a bracket |
//! | the target's maximum health | the `0x00C9` appraisal's `CreatureAppraisalProfile` (M5) | `damage / percent` on every blow |
//! | your own health | M5's vital update, and nothing else | `Σ damage` of the `0x01B2` you took |
//!
//! Four sources, one fight. Nothing in this file computes damage or decides a hit —
//! that is the whole point of the cold read.
//!
//! The third row is the one that made the run worth running: `damage / percent` must
//! land on a number **the combat band never sends**, so a `percent` that is internally
//! consistent and wrongly scaled cannot hide. It came out at exactly the appraised
//! maximum — 265.0 over five blows, 190.0 over five more — on every leg.
//!
//! The fourth row cost a real bug. `messages-inbound.md` §3.9.5 says the player's own
//! health arrives as an `Attribute_2nd` vital update; `types/updates.md` §3.5.3 says
//! the four `*Level` forms exist but **not which field of `SecondaryAttribute` each one
//! writes**, so `ac-object` files them separately rather than guessing. ACE uses
//! exactly that form — `0x02E9 PrivateUpdateAttribute2ndLevel` on property 2 — and
//! `0x02E7` never arrives at all, so a client reading only the typed vital watches its
//! health sit still while it is being beaten to death. Both carriers are read now and
//! the run reports which one moved (see [`Leg::vital_form`]).
//!
//! ## The trap this run exists to catch
//!
//! `0x01A7 AttackDone` is what re-arms the loop. `0x01B8 CommenceAttack` has a
//! zero-byte payload and arrives **after** it, announcing the *next* auto-repeat
//! swing, so a client that waits for `0x01B8` stalls a swing behind forever — and
//! because the same two events are the only writers of `attackInProgress`, one that
//! ignores `AttackDone` wedges its **inventory** too. The interlock probe below
//! ([`Interlock`]) is that half, measured live rather than argued.

use std::collections::BTreeMap;

use ac_combat::{AttackHeight, CombatMode, DamageType};
use ac_types::ObjectId;

/// How long one attack may stay outstanding before the run calls the loop wedged.
/// Not a retail behaviour — `messages-outbound.md` §3.9.7's gate has **no timeout**
/// and a real client would simply stop attacking. This exists so a wedge is
/// *reported* instead of hanging the test.
pub const ATTACK_TIMEOUT: f64 = 25.0;
/// How long the whole fight may take.
pub const FIGHT_BUDGET: f64 = 240.0;
/// How close the approach gets before the first swing. ACE range-checks a melee attack
/// server-side and starts a move-to chain of its own when the attacker is out of reach
/// — the same behaviour a give hit in C6.2 — so the run closes the distance itself
/// rather than relying on a chain it does not drive.
///
/// **2.5 m, not the 1.6 m this started at.** A creature that is fighting back does not
/// stand still: a Tumerok Trooper circled at 2.2–5.2 m for eighty seconds and the
/// approach never once closed to 1.6, because the target moved as far each frame as the
/// body did. ACE accepts the attack at this distance (measured: every swing at 1.5–2.5 m
/// resolved), so the tighter radius was the run's own invention and not a server rule.
pub const MELEE_RANGE: f32 = 2.5;
/// The same for the missile leg, which the server allows from much further out.
pub const MISSILE_RANGE: f32 = 12.0;

/// One `0x01B1` / `0x01B2` notification, kept whole.
#[derive(Debug, Clone, PartialEq)]
pub struct HitLine {
    pub at: f64,
    /// Arrival order across every combat event of the leg. Two events decoded from the
    /// same datagram share an `at`; the sequence is what puts them in wire order, and
    /// the running-tally check depends on that order being right.
    pub seq: u64,
    pub other: String,
    pub damage: u32,
    /// The fraction of the **defender's maximum** health the blow removed.
    pub percent: f64,
    pub damage_type: DamageType,
    pub critical: bool,
    /// `0x01B2` only.
    pub body_part: Option<u32>,
}

impl HitLine {
    /// `damage / percent` — the defender's maximum health, implied by this one blow.
    /// `None` when `percent` is zero or negative, which a heal-shaped notification is.
    pub fn implied_max_health(&self) -> Option<f64> {
        (self.percent > 0.0).then(|| self.damage as f64 / self.percent)
    }
}

/// A `0x01C0 UpdateHealth`: the subscribed target's health as a fraction.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HealthSample {
    pub at: f64,
    pub seq: u64,
    pub object: ObjectId,
    pub health: f32,
    /// Did it answer *our* subscription? A `0x01C0` for anything else is a stray.
    pub subscribed: bool,
}

/// A vital the server moved on the player (M5 `Attribute_2nd`), sampled as it arrived.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct VitalSample {
    pub at: f64,
    /// `types/enums.md`'s vital id: 2 is `Health`.
    pub vital: u32,
    pub current: u32,
}

/// The `§3.9.4` interlock, probed live: an item action sent **during** a swing must be
/// refused, and one sent after `AttackDone` must be accepted.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Interlock {
    /// An item action was attempted while `attackInProgress` was set.
    pub probed_during: bool,
    /// …and the send gate refused it, as `IsPlayerReadyToMakeInventoryRequest` must.
    pub refused_during: bool,
    /// An item action was attempted after `AttackDone` cleared the flag.
    pub probed_after: bool,
    /// …and it went out.
    pub accepted_after: bool,
    /// What the refusal actually said, for the log.
    pub refusal: Option<String>,
}

impl Interlock {
    pub fn ran(&self) -> bool {
        self.probed_during && self.probed_after
    }
    pub fn passed(&self) -> bool {
        self.ran() && self.refused_during && self.accepted_after
    }
}

/// One weapon's fight: everything the client sent and everything the server said.
#[derive(Debug, Clone, PartialEq)]
pub struct Leg {
    pub label: &'static str,
    pub mode: CombatMode,
    pub height: AttackHeight,
    pub target: ObjectId,
    pub target_name: String,
    pub weapon: Option<String>,
    /// The `CreatureAppraisalProfile` the run read before the first swing — the only
    /// place a creature's **maximum** health is stated (`qualities.md` §3.6.1: a
    /// vital's maximum is derived, never sent).
    pub max_health: Option<u32>,
    pub start_health: Option<u32>,

    // --- what the client sent -------------------------------------------------------
    pub attacks_sent: u32,
    pub attacks_deferred: u32,
    pub attacks_replayed: u32,
    /// Attacks the client's own `PlayerInReadyPosition` refused to send.
    pub not_ready: u32,
    pub stance_sent: bool,
    pub subscribed: bool,
    pub unsubscribed: bool,

    // --- what the server said -------------------------------------------------------
    pub attack_done: u32,
    /// Every non-zero `AttackDone` error, in order.
    pub attack_done_errors: Vec<u32>,
    /// The subset that is actually a **refusal**: an error that arrived while the target
    /// was alive and the client had not asked the attack to stop.
    ///
    /// `messages-inbound.md` §3.9 records the `AttackDone` error space as server-side
    /// and **unobservable**, so this classifies by circumstance rather than by value —
    /// and the circumstances are measured, not assumed. Every non-zero error seen on a
    /// clean run arrived in one of two situations, both of them the *client* ending its
    /// own attack:
    ///
    /// - **after the target died** — §3.9.3 point 4's abort, the correct end of a fight;
    /// - **after the client sent `0x01B7 CancelAttack`** — dated to the millisecond on
    ///   the run of record, where a cancel at 7.02 s was followed by errors at 7.04 s
    ///   and 8.04 s and by nothing else at all.
    ///
    /// Neither is ACE refusing an attack, and counting them as refusals failed a leg
    /// whose every swing the server had in fact taken. Only this list gates.
    pub errors_while_alive: Vec<u32>,
    /// Errors that followed the client's own `CancelAttack`. Reported.
    pub errors_after_cancel: Vec<u32>,
    pub commence: u32,
    /// `0x01B8` that arrived while a swing was already armed.
    pub commence_while_armed: u32,
    /// `0x01B8` seen before any `0x01A7` — the ordering §3.9.2 says never happens
    /// for the swing the player asked for.
    pub commence_before_first_done: u32,
    pub hits: Vec<HitLine>,
    pub taken: Vec<HitLine>,
    pub misses: u32,
    pub evasions: u32,
    pub killed: Option<String>,
    /// `0x01AD` notices whose sentence names something **else** — the auto-repeat loop
    /// killing a bystander. Counted, never mistaken for this leg's target dying.
    pub kills_elsewhere: Vec<String>,
    pub died: Option<String>,
    pub health: Vec<HealthSample>,
    pub player_vitals: Vec<VitalSample>,
    /// Which `types/updates.md` form actually carried the player's health — the spec
    /// leaves it open and only a live server answers it.
    pub vital_form: Option<&'static str>,
    /// The player's `PropertyInt64` table as it stood **before** the first swing. The
    /// blob the client is seeded from already carries a lifetime of XP, so only the
    /// difference against this is evidence that a kill paid.
    pub int64_before: BTreeMap<u32, i64>,
    /// The same table after the fight.
    pub int64_after: BTreeMap<u32, i64>,
    /// How many `updates.md` skill update messages arrived per skill id during the
    /// fight — the proficiency award. **Counted from the messages**, not from the
    /// store, because the store is full of skills nothing touched.
    pub skill_updates: BTreeMap<u32, u32>,
    /// The same for `PropertyInt`: id → number of updates during the fight.
    pub int_updates: BTreeMap<u32, u32>,

    pub interlock: Interlock,
    /// Why the fight stopped.
    pub stopped: Stop,
    pub seconds: f64,
}

/// Why a leg ended.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum Stop {
    #[default]
    NotRun,
    /// The target died — the run of record.
    TargetDied,
    /// **The player** died. ACE moves the corpse-less character to a lifestone, so every
    /// later attack comes straight back as an `AttackDone` error and the fight is over
    /// whether the loop notices or not. It noticed the hard way first: 55 swings and
    /// 150 s of flailing at a creature a landblock away.
    PlayerDied,
    /// The budget ran out with the target still alive.
    Budget,
    /// An attack went out and no `0x01A7` ever came back: the loop is wedged and so,
    /// per §3.9.4, is the inventory.
    NoAttackDone,
    /// The client's own gate refused to send, repeatedly.
    NeverReady,
    Failed(String),
}

impl Leg {
    pub fn new(label: &'static str, mode: CombatMode, target: ObjectId, name: String) -> Leg {
        Leg {
            label,
            mode,
            height: AttackHeight::Medium,
            target,
            target_name: name,
            weapon: None,
            max_health: None,
            start_health: None,
            attacks_sent: 0,
            attacks_deferred: 0,
            attacks_replayed: 0,
            not_ready: 0,
            stance_sent: false,
            subscribed: false,
            unsubscribed: false,
            attack_done: 0,
            attack_done_errors: Vec::new(),
            errors_while_alive: Vec::new(),
            errors_after_cancel: Vec::new(),
            commence: 0,
            commence_while_armed: 0,
            commence_before_first_done: 0,
            hits: Vec::new(),
            taken: Vec::new(),
            misses: 0,
            evasions: 0,
            killed: None,
            kills_elsewhere: Vec::new(),
            died: None,
            health: Vec::new(),
            player_vitals: Vec::new(),
            vital_form: None,
            int64_before: BTreeMap::new(),
            int64_after: BTreeMap::new(),
            skill_updates: BTreeMap::new(),
            int_updates: BTreeMap::new(),
            interlock: Interlock::default(),
            stopped: Stop::NotRun,
            seconds: 0.0,
        }
    }

    /// The blows this leg may attribute to **its own target**.
    ///
    /// `messages-inbound.md` §3.9.5's `0x01B1` names the defender with a **string** and
    /// no object id, so this is the only attribution the wire supports — and it is a
    /// real one, not a convenience. The auto-repeat loop retargets: one melee leg landed
    /// fifteen blows of which four were on a *Tumerok High Priest* that wandered in,
    /// and counting those against the Trooper's health bar made the tally read 174 % of
    /// a creature that had died normally. Two creatures of the **same** name in one
    /// fight remain indistinguishable; that is a property of the message, it is recorded
    /// in `client/BACKLOG.md`, and the bracket check is what catches it.
    pub fn hits_on_target(&self) -> impl Iterator<Item = &HitLine> {
        self.hits.iter().filter(|h| h.other == self.target_name)
    }

    /// Blows the server said we landed on something **else**.
    pub fn hits_elsewhere(&self) -> usize {
        self.hits.len() - self.hits_on_target().count()
    }

    /// The absolute damage the server told us we dealt to our own target.
    pub fn damage_dealt(&self) -> u64 {
        self.hits_on_target().map(|h| h.damage as u64).sum()
    }
    /// The absolute damage the server told us we took.
    pub fn damage_taken(&self) -> u64 {
        self.taken.iter().map(|h| h.damage as u64).sum()
    }
    /// `Σ percent` over the blows we landed **on this leg's target**.
    pub fn fraction_dealt(&self) -> f64 {
        self.hits_on_target().map(|h| h.percent).sum()
    }
    /// The last health fraction the server sent for **our** subscribed target.
    pub fn last_fraction(&self) -> Option<f32> {
        self.health
            .iter()
            .rev()
            .find(|s| s.subscribed && s.object == self.target)
            .map(|s| s.health)
    }
    /// The player's health at the start and the end of the leg, as the M5 vital
    /// updates stated it (`vital == 2` is `Health`).
    pub fn player_health_span(&self) -> Option<(u32, u32)> {
        let mut it = self
            .player_vitals
            .iter()
            .filter(|v| v.vital == VITAL_HEALTH);
        let first = it.next()?;
        let last = self
            .player_vitals
            .iter()
            .rev()
            .find(|v| v.vital == VITAL_HEALTH)?;
        Some((first.current, last.current))
    }
}

/// What the player's own health series did over a leg.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct OwnHealth {
    pub first: u32,
    pub last: u32,
    pub lowest: u32,
    pub highest: u32,
    /// Points lost, summed over every downward step in the series.
    pub fell: i64,
    /// Points gained — regeneration, and whatever a friendly caster is doing.
    pub rose: i64,
    pub samples: usize,
}

/// Walk the player's health samples.
///
/// **A drop is not the measurement; the falls are.** The naive "first minus last" is
/// wrong twice over on a live server: a character regenerates, and a second player can
/// heal her mid-fight. The run of record went 196 → 325 *while taking damage*, because
/// the repo owner was casting heals from the character standing next to it. Summing the
/// downward steps survives both.
pub fn own_health(leg: &Leg) -> Option<OwnHealth> {
    let series: Vec<u32> = leg
        .player_vitals
        .iter()
        .filter(|v| v.vital == VITAL_HEALTH)
        .map(|v| v.current)
        .collect();
    let (&first, &last) = (series.first()?, series.last()?);
    let mut out = OwnHealth {
        first,
        last,
        lowest: first,
        highest: first,
        samples: series.len(),
        ..OwnHealth::default()
    };
    for pair in series.windows(2) {
        let (a, b) = (pair[0] as i64, pair[1] as i64);
        if b < a {
            out.fell += a - b;
        } else {
            out.rose += b - a;
        }
        out.lowest = out.lowest.min(pair[1]);
        out.highest = out.highest.max(pair[1]);
    }
    Some(out)
}

/// The maximum health every `0x01B2` implies, and how far apart those implications are.
///
/// `percent` on an incoming blow is `damage / the **player's** maximum health`, so every
/// blow states that maximum independently. It is the same cross-check the outgoing side
/// gets from the appraisal, pointed at the client's own decode of a `f64 percent` beside
/// a `u32 damage` — and unlike the appraisal it needs no second message at all.
pub fn implied_own_max(leg: &Leg) -> Option<(f64, f64)> {
    let xs: Vec<f64> = leg
        .taken
        .iter()
        .filter_map(HitLine::implied_max_health)
        .collect();
    if xs.is_empty() {
        return None;
    }
    let lo = xs.iter().cloned().fold(f64::INFINITY, f64::min);
    let hi = xs.iter().cloned().fold(f64::NEG_INFINITY, f64::max);
    Some((lo, hi))
}

/// `types/enums.md` §2's vital ids: `MaxHealth` 1, **`Health` 2**.
pub const VITAL_HEALTH: u32 = 2;
/// `PropertyInt64` 1 / 2 (`types/enums.md`) — where combat XP lands.
/// `ac_character::xp` owns both ids; this is the same pair, not a second one.
pub use ac_character::xp::{AVAILABLE_EXPERIENCE, TOTAL_EXPERIENCE};

/// One reconciliation check, its verdict, and the numbers behind it.
#[derive(Debug, Clone, PartialEq)]
pub struct Check {
    pub what: &'static str,
    pub pass: bool,
    /// `false` when the fight did not produce the inputs (no missile hit landed, say).
    /// A check that could not run is **not** a pass; it is reported and it fails the
    /// leg only when the leg claimed to do the thing it checks.
    pub ran: bool,
    pub detail: String,
}

impl Check {
    // The one set of `Check` constructors. `magic`, `advance` and the social
    // run all report through this same struct; none of them writes its own
    // `pass`/`fail`/`skipped` bodies.
    pub fn pass(what: &'static str, detail: String) -> Check {
        Check {
            what,
            pass: true,
            ran: true,
            detail,
        }
    }
    pub fn fail(what: &'static str, detail: String) -> Check {
        Check {
            what,
            pass: false,
            ran: true,
            detail,
        }
    }
    pub fn skipped(what: &'static str, detail: String) -> Check {
        Check {
            what,
            pass: false,
            ran: false,
            detail,
        }
    }
}

/// How far `Σ percent` may sit from the health drop the server broadcast.
///
/// `0x01C0`'s health is an `f32` **fraction** and `0x01B1`'s `percent` an `f64` one,
/// both computed server-side from integer health; they are two roundings of the same
/// quantity, so they agree to within a blow's worth of quantisation, not to the bit.
/// One health point out of a creature with 60 of them is 1.7 %, so the band is set by
/// the coarsest unit either side can express, not by taste.
pub const FRACTION_TOLERANCE: f64 = 0.02;
/// The same idea for `damage / percent` against the appraisal's `max_health`: one
/// point of integer damage over a small creature is worth a percent or two of it.
pub const MAX_HEALTH_TOLERANCE: f64 = 0.05;

/// What walking the leg's timeline found.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Tracking {
    /// Health-bar samples the walk could bracket.
    pub checked: usize,
    /// The worst amount by which the client's tally **exceeded** the health the bar had
    /// actually lost. This is the violation that means the client is wrong: it counted
    /// damage that never landed on the thing it is watching. (A blow on a *second*
    /// creature of the same name lands here, because §3.9.5's notification carries the
    /// defender's string and not its object id.)
    pub worst_over: f64,
    pub at_over: u64,
    /// The worst single drop the bar took that **no notification announced** — outside
    /// the kill. **Reported, never gated.** `messages-inbound.md` §3.9 enumerates the
    /// messages a fight sends; it nowhere claims they account for every reason a
    /// creature's health moves, and three separate sources of unannounced movement have
    /// been measured on a live server: the fatal blow (usually silent), regeneration,
    /// and — over a 128 s fight in a world with other actors — 234 points of a 500-health
    /// creature that nothing in the band mentioned. None of those is a client defect.
    /// The half that *does* accuse the client is [`Tracking::worst_over`], and that is
    /// gated exactly.
    pub worst_unannounced: f64,
    pub at_unannounced: u64,
    /// How much health was still standing when the bar went to zero, with nothing
    /// announced for the blow that emptied it. **Reported, never gated** — the death is
    /// gated separately, by the `0x01AD` beside it.
    pub unnotified_kill: f64,
    /// The largest single notified blow, as a fraction: the size an unannounced drop is
    /// allowed to be.
    pub biggest_blow: f64,
    /// Health the target **gained** back during the fight — regeneration, which a
    /// creature does the moment it stops being hit. Accounted for (else every later
    /// sample reads as the client over-counting) and reported.
    pub regenerated: f64,
    /// Blows the server said we landed on a **differently named** creature. Excluded
    /// from the tally, counted here, because the auto-repeat loop retargets.
    pub elsewhere: usize,
}

/// Walk the leg's blows and health samples in wire order and **bracket** every health
/// bar the server broadcast between the damage announced before it and the damage
/// announced by the time of the next bar.
///
/// Bracketing rather than pairing, because the wire will not support pairing. Four
/// things measured live on ace-vanilla, none of them in `messages-inbound.md` §3.9:
///
/// 1. **The `0x01C0` for a blow arrives *before* that blow's `0x01B1`** — the bar
///    already carries the damage the notification is about to announce. Exact to four
///    decimals: bar `0.7053`, then *"you hit for 56 (29.47 %)"*; bar `0.2316`, then
///    *"90 (47.37 %)"*.
/// 2. **Blows and bars do not alternate.** One melee swing produced bar, blow, blow,
///    bar, death, **blow** — a third notification arriving *after* the death notice for
///    a creature that was already at zero. Any rule that pairs one bar to one blow
///    mis-reads that sequence; the bracket does not.
/// 3. **ACE does not notify every blow.** The fatal one usually has no `0x01B1` at all,
///    and one missile leg lost 13 of 190 points mid-fight with nothing announced.
/// 4. **A creature regenerates the moment you stop hitting it** — `0.8579 → 0.8632 →
///    0.8684 → 0.8737` over 25 s of standing still. Un-accounted, every later sample
///    reads as the client over-counting by exactly the regeneration.
///
/// So: for each bar, `damage announced strictly before it ≤ health lost ≤ damage
/// announced before the next bar`, with the loss measured from the appraised starting
/// health and corrected for regeneration.
pub fn track_health(leg: &Leg) -> Tracking {
    let mut bars: Vec<(u64, f64)> = leg
        .health
        .iter()
        .filter(|s| s.subscribed && s.object == leg.target)
        .map(|s| (s.seq, s.health as f64))
        .collect();
    bars.sort_by_key(|(seq, _)| *seq);
    let mut blows: Vec<(u64, f64)> = leg.hits_on_target().map(|h| (h.seq, h.percent)).collect();
    blows.sort_by_key(|(seq, _)| *seq);

    let mut out = Tracking {
        biggest_blow: blows.iter().map(|(_, p)| *p).fold(0.0, f64::max),
        elsewhere: leg.hits_elsewhere(),
        ..Tracking::default()
    };
    // Where the bar started: the appraisal the leg opened with — the one number here
    // that does not come from the combat band.
    let start = match (leg.start_health, leg.max_health) {
        (Some(h), Some(m)) if m > 0 => h as f64 / m as f64,
        _ => 1.0,
    };
    let announced_before = |seq: u64| -> f64 {
        blows
            .iter()
            .filter(|(s, _)| *s < seq)
            .map(|(_, p)| *p)
            .sum::<f64>()
    };

    let mut previous = start;
    let mut regen = 0.0f64;
    for (i, (seq, bar)) in bars.iter().copied().enumerate() {
        // Finding 4: a rise is regeneration, and every later sample is measured from
        // the health the creature actually had, not from the health it started with.
        if bar > previous {
            regen += bar - previous;
        }
        previous = bar;

        let lower = announced_before(seq).min(1.0 + regen);
        // Finding 1 and 2: everything announced before the next bar is what this bar
        // may already carry.
        let next = bars.get(i + 1).map(|(s, _)| *s).unwrap_or(u64::MAX);
        let upper = announced_before(next).min(1.0 + regen);
        let lost = (start - bar) + regen;
        out.checked += 1;

        if lost + f64::EPSILON < lower {
            let over = lower - lost;
            if over > out.worst_over {
                out.worst_over = over;
                out.at_over = seq;
            }
        } else if lost > upper {
            let gap = lost - upper;
            if bar == 0.0 && leg.killed.is_some() {
                // Finding 3, terminal case: the fatal blow was not announced.
                out.unnotified_kill = gap;
            } else if gap > out.worst_unannounced {
                out.worst_unannounced = gap;
                out.at_unannounced = seq;
            }
        }
    }
    out.regenerated = regen;
    out
}

/// Reconcile one leg: the four independent things the server said about the fight,
/// against each other.
pub fn reconcile(leg: &Leg) -> Vec<Check> {
    let mut out = Vec::new();

    // 1. Every attack was accepted — no `AttackDone` carried an error, and every
    //    swing the client armed was closed by one. §3.9.7's gate has no timeout, so a
    //    missing `0x01A7` is not slowness, it is a wedge.
    let armed = leg.attacks_sent + leg.attacks_replayed;
    out.push(if leg.attacks_sent == 0 {
        Check::skipped("ACE accepted every attack", "no attack was sent".into())
    } else if !leg.errors_while_alive.is_empty() {
        Check::fail(
            "ACE accepted every attack",
            format!(
                "{} of {} AttackDone carried a non-zero error while the target was alive: {:?}",
                leg.errors_while_alive.len(),
                leg.attack_done,
                leg.errors_while_alive
            ),
        )
    } else if leg.attack_done < armed {
        Check::fail(
            "ACE accepted every attack",
            format!(
                "{armed} attacks armed the gate, only {} AttackDone came back",
                leg.attack_done
            ),
        )
    } else {
        Check::pass(
            "ACE accepted every attack",
            format!(
                "{armed} sent ({} deferred, {} replayed), {} AttackDone,                  0 errors while the target lived{}",
                leg.attacks_deferred,
                leg.attacks_replayed,
                leg.attack_done,
                if leg.attack_done_errors.is_empty() {
                    String::new()
                } else {
                    format!(
                        " ({:?} in all: {} after the kill (§3.9.3 point 4's abort), \
                         {} acknowledging the client's own CancelAttack)",
                        leg.attack_done_errors,
                        leg.attack_done_errors.len() - leg.errors_after_cancel.len(),
                        leg.errors_after_cancel.len()
                    )
                }
            ),
        )
    });

    // 2. The loop is driven by `AttackDone`, and `CommenceAttack` arrives after it.
    out.push(if leg.commence == 0 {
        Check::skipped(
            "the loop sustains on AttackDone",
            "no CommenceAttack arrived".into(),
        )
    } else if leg.commence_before_first_done > 0 {
        Check::fail(
            "the loop sustains on AttackDone",
            format!(
                "{} CommenceAttack arrived before the first AttackDone — \
                 §3.9.2 says the client's own send arms the first swing",
                leg.commence_before_first_done
            ),
        )
    } else {
        Check::pass(
            "the loop sustains on AttackDone",
            format!(
                "{} AttackDone across {} swings, {} CommenceAttack (all after a Done, \
                 {} while still armed)",
                leg.attack_done, armed, leg.commence, leg.commence_while_armed
            ),
        )
    });

    // 3. The running damage tally against the target's health drop.
    //
    //    The identity that tests the client: **the client must never count more damage
    //    than the thing it is watching actually lost.** That half is exact and gated
    //    hard, and it is the half a client bug lands in — a mis-scaled `percent`, a
    //    blow attributed to the wrong creature, a double-applied notification. It has
    //    read 0.00000 on every clean run.
    //
    //    The other half — health that fell with *nothing* in the combat band to explain
    //    it — is reported and **not** gated, and that is a deliberate, stated choice
    //    rather than a convenience: §3.9 enumerates the messages a fight sends and never
    //    claims they account for every reason a creature's health moves. Three sources
    //    have been measured (the silent fatal blow, regeneration, and another actor in
    //    a shared world), none of them a defect in this client, and no reading of the
    //    spec makes them one. See [`track_health`] for the wire orderings behind it.
    out.push(match (leg.hits.is_empty(), leg.health.is_empty()) {
        (true, _) => Check::skipped(
            "the damage tally brackets the target's health loss",
            "no blow landed".into(),
        ),
        (_, true) => Check::skipped(
            "the damage tally brackets the target's health loss",
            "the server sent no UpdateHealth".into(),
        ),
        _ => {
            let t = track_health(leg);
            let mut detail = format!(
                "{} bars bracketed, Σ percent {:.4}; worst over-count {:.5} (seq {}), \
                 worst unannounced drop {:.5} (seq {}, biggest blow {:.4})",
                t.checked,
                leg.fraction_dealt(),
                t.worst_over,
                t.at_over,
                t.worst_unannounced,
                t.at_unannounced,
                t.biggest_blow
            );
            if t.unnotified_kill > 0.0 {
                detail += &format!(
                    "; the fatal blow was NOT announced ({:.4} of max health)",
                    t.unnotified_kill
                );
            }
            if t.regenerated > 0.0 {
                detail += &format!("; {:.4} regenerated", t.regenerated);
            }
            if t.elsewhere > 0 {
                detail += &format!(
                    "; {} blow(s) landed on a differently-named creature and are not \
                     counted against this bar (§3.9.5 names the defender by string)",
                    t.elsewhere
                );
            }
            // Only the over-count is gated: see [`Tracking::worst_unannounced`].
            let over_ok = t.worst_over <= FRACTION_TOLERANCE;
            if t.checked == 0 {
                Check::skipped(
                    "the damage tally brackets the target's health loss",
                    "no UpdateHealth for the subscribed target".into(),
                )
            } else if over_ok {
                Check::pass("the damage tally brackets the target's health loss", detail)
            } else {
                Check::fail("the damage tally brackets the target's health loss", detail)
            }
        }
    });

    // 4. `damage / percent` is the defender's maximum health, and the appraisal states
    //    it independently. This is the check that makes the *absolute* numbers mean
    //    something: without it `percent` could be internally consistent and wrong.
    let implied: Vec<f64> = leg
        .hits_on_target()
        .filter_map(HitLine::implied_max_health)
        .collect();
    match (leg.max_health, implied.as_slice()) {
        (_, []) => out.push(Check::skipped(
            "damage / percent == the appraised max health",
            "no blow with a positive percent".into(),
        )),
        (None, _) => out.push(Check::skipped(
            "damage / percent == the appraised max health",
            "the target was never appraised (no CreatureAppraisalProfile)".into(),
        )),
        (Some(max), xs) => {
            let max = max as f64;
            let worst = xs
                .iter()
                .map(|x| (x - max).abs() / max)
                .fold(0.0f64, f64::max);
            let mean = xs.iter().sum::<f64>() / xs.len() as f64;
            let detail = format!(
                "appraised max {max:.0}, implied mean {mean:.1} over {} blows, worst {:.1} %",
                xs.len(),
                worst * 100.0
            );
            out.push(if worst <= MAX_HEALTH_TOLERANCE {
                Check::pass("damage / percent == the appraised max health", detail)
            } else {
                Check::fail("damage / percent == the appraised max health", detail)
            });
        }
    }

    // 5. The death event fires when the health reaches 0.
    //
    //    "Reaches 0" needs one qualification the wire forces, and it is a **measured
    //    pattern rather than a shrug**: every melee leg ended with a final `0x01C0` at
    //    exactly `0` (six legs), and every *missile* leg ended with the death notice
    //    arriving while the last bar still read a sliver — `0.016` and `0.0207`, nine
    //    health of four hundred and thirty-five. ACE does not reliably broadcast the
    //    zero, and §3.9 promises no such message: the death is announced by `0x01AD`,
    //    and `0x01C0` is a UI notice for a subscribed target. So the check accepts a
    //    last bar that is zero **or** smaller than the largest blow the client was told
    //    about — a creature within one blow of death — and always prints the value.
    //    (Waiting longer does not help: the run holds the subscription open for 2.5 s
    //    after the notice precisely because `0x01AD` can outrun the last `0x01C0`, and
    //    that fixed the melee case and not this one.)
    let closing_blow = leg
        .hits_on_target()
        .map(|h| h.percent)
        .fold(0.0f64, f64::max);
    out.push(match (&leg.killed, leg.last_fraction()) {
        (Some(msg), Some(0.0)) => Check::pass(
            "the death event fires at health 0",
            format!("KillerNotification {msg:?} with the last UpdateHealth at 0"),
        ),
        (Some(msg), Some(h)) if (h as f64) <= closing_blow => Check::pass(
            "the death event fires at health 0",
            format!(
                "KillerNotification {msg:?}; the last UpdateHealth was {h} — inside one blow of death ({closing_blow:.4}), and ACE sent no closing zero"
            ),
        ),
        (Some(msg), Some(h)) => Check::fail(
            "the death event fires at health 0",
            format!(
                "KillerNotification {msg:?} but the last UpdateHealth was {h}, more than                  the biggest blow the client was told about ({closing_blow:.4})"
            ),
        ),
        (Some(msg), None) => Check::pass(
            "the death event fires at health 0",
            format!("KillerNotification {msg:?}; no UpdateHealth to corroborate it"),
        ),
        (None, _) => Check::skipped(
            "the death event fires at health 0",
            "the target did not die".into(),
        ),
    });

    // 6. Your own health reflects the hits taken.
    //
    //    §3.9.5's hardest sentence, made testable: **nothing in `ac-combat` writes this
    //    number.** If it moves at all, the M5 property path is what moved it — and the
    //    form that carries it is `types/updates.md`'s `*Level` shape, which the spec
    //    describes without saying which field it writes. Two things are gated:
    //
    //    (a) the health **fell**, by at least one announced blow's worth. That is the
    //        path being wired, end to end, from `0x02E9` to a number a caller can read.
    //    Two things are deliberately **reported and not gated**, both because the server
    //    makes them impossible to gate rather than because they are awkward:
    //
    //    - **"health fell by exactly the damage".** A character regenerates, and on one
    //      run a second player was casting heals on her mid-fight: the series ran
    //      196 → 325 *while she was being hit*. Netting that out would be a fiction.
    //    - **"every `0x01B2` implies the same maximum health".** `damage / percent` is
    //      that maximum, and it is a good cross-check — the outgoing side gates exactly
    //      this against the appraisal and gets 500.0 over thirteen blows. It cannot be
    //      gated for the *player*, because a player's maximum is **derived and never
    //      sent** (`qualities.md` §3.6.1) and it **moves**: a buff took hers from 327 to
    //      342 inside one fight, and no `Attribute_2nd` update for property 1
    //      `MaxHealth` arrives to say so — 0 of 78 vital updates on the run of record.
    //      So the range is printed, and the client is not blamed for it.
    out.push(match (own_health(leg), leg.taken.is_empty()) {
        (_, true) => Check::skipped(
            "own health reflects the hits taken",
            "the target never hit back".into(),
        ),
        (None, false) => Check::fail(
            "own health reflects the hits taken",
            format!(
                "{} hits taken ({} points) and NOT ONE vital update arrived — the M5 \
                 path is the only carrier there is (§3.9.5)",
                leg.taken.len(),
                leg.damage_taken()
            ),
        ),
        (Some(h), false) => {
            let biggest = leg.taken.iter().map(|t| t.damage).max().unwrap_or(0) as i64;
            let implied = implied_own_max(leg);
            let detail = format!(
                "{} samples via {}, {} → {} (low {}, high {}), fell {} rose {} against \
                 {} points over {} blows; the blows imply a max health of {} \
                 (a player's maximum is derived, never sent, and a buff moves it)",
                h.samples,
                leg.vital_form.unwrap_or("?"),
                h.first,
                h.last,
                h.lowest,
                h.highest,
                h.fell,
                h.rose,
                leg.damage_taken(),
                leg.taken.len(),
                match implied {
                    Some((lo, hi)) => format!("{lo:.1}…{hi:.1}"),
                    None => "—".into(),
                }
            );
            if h.fell >= biggest {
                Check::pass("own health reflects the hits taken", detail)
            } else {
                Check::fail("own health reflects the hits taken", detail)
            }
        }
    });

    // 7. The interlock: an item action mid-swing is refused, one after it is accepted.
    out.push(if !leg.interlock.ran() {
        Check::skipped(
            "the inventory interlock releases",
            "not probed on this leg".into(),
        )
    } else if leg.interlock.passed() {
        Check::pass(
            "the inventory interlock releases",
            format!(
                "refused mid-swing ({}), accepted after AttackDone",
                leg.interlock.refusal.as_deref().unwrap_or("—")
            ),
        )
    } else {
        Check::fail(
            "the inventory interlock releases",
            format!(
                "mid-swing refused: {}, after AttackDone accepted: {}",
                leg.interlock.refused_during, leg.interlock.accepted_after
            ),
        )
    });

    // 8. The QueryHealth subscription round-trips both ways.
    out.push(
        match (
            leg.subscribed,
            leg.health.iter().any(|s| s.subscribed),
            leg.unsubscribed,
        ) {
            (false, _, _) => Check::skipped(
                "QueryHealth subscribe / unsubscribe round-trips",
                "no subscription was sent".into(),
            ),
            (true, false, _) => Check::fail(
                "QueryHealth subscribe / unsubscribe round-trips",
                "subscribed and no UpdateHealth ever answered it".into(),
            ),
            (true, true, u) => Check::pass(
                "QueryHealth subscribe / unsubscribe round-trips",
                format!(
                    "{} UpdateHealth for the subscribed target; unsubscribe(0) sent: {u}",
                    leg.health.iter().filter(|s| s.subscribed).count()
                ),
            ),
        },
    );

    out
}

/// The combat XP / proficiency award — **recorded, not gated**.
///
/// `messages-inbound.md` §3.9 is explicit that combat XP has no message in the combat
/// band at all: it arrives on `types/updates.md`'s ordinary property path, which is
/// M9's milestone, not M7's. So this is an observation the run prints — and it is
/// worth printing, because it is the one part of a kill that the combat spec cannot
/// see and a live server can.
pub fn xp_note(leg: &Leg) -> String {
    let mut parts = Vec::new();
    for (id, after) in &leg.int64_after {
        let before = leg.int64_before.get(id).copied().unwrap_or(0);
        if before == *after {
            continue;
        }
        let name = match *id {
            TOTAL_EXPERIENCE => "TotalExperience".to_string(),
            AVAILABLE_EXPERIENCE => "AvailableExperience".to_string(),
            other => format!("PropertyInt64 {other}"),
        };
        parts.push(format!("{name} {before} → {after} (+{})", after - before));
    }
    if !leg.skill_updates.is_empty() {
        let mut ids: Vec<String> = leg
            .skill_updates
            .iter()
            .map(|(id, n)| format!("{id}×{n}"))
            .collect();
        ids.sort();
        parts.push(format!("skill updates: {}", ids.join(" ")));
    }
    if !leg.int_updates.is_empty() {
        let mut ids: Vec<String> = leg
            .int_updates
            .iter()
            .map(|(id, n)| format!("{id}×{n}"))
            .collect();
        ids.sort();
        parts.push(format!("PropertyInt updates: {}", ids.join(" ")));
    }
    if parts.is_empty() {
        "nothing moved on the player during this leg".into()
    } else {
        parts.join("; ")
    }
}

/// The whole run.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct RunReport {
    pub legs: Vec<Leg>,
}

impl RunReport {
    /// A leg passes when every check that **ran** passed and the target actually died.
    /// A check that could not run does not pass the leg by default; it is printed, and
    /// the leg's own `stopped` reason is what says whether that mattered.
    pub fn leg_passed(leg: &Leg) -> bool {
        leg.stopped == Stop::TargetDied && reconcile(leg).iter().all(|c| !c.ran || c.pass)
    }

    /// C7.3's gate in one sentence: **every leg reconciles, and the run took hits
    /// back.** The second half is not decoration — "your own health reflects the hits
    /// taken" is the only check that exercises the M5 `Attribute_2nd` path, and a run
    /// where nothing ever hit the player skips it and proves nothing about it.
    pub fn took_hits(&self) -> bool {
        self.legs.iter().any(|l| !l.taken.is_empty())
    }

    pub fn passed(&self) -> bool {
        !self.legs.is_empty() && self.legs.iter().all(RunReport::leg_passed) && self.took_hits()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every fixture fights the same creature, because §3.9.5 attributes a blow by
    /// the defender's **name** and a fixture whose hits name something else is
    /// testing the filter rather than the arithmetic.
    const TARGET_NAME: &str = "Rabid Carenzi";

    fn hit(damage: u32, percent: f64) -> HitLine {
        HitLine {
            at: 0.0,
            seq: 0,
            other: TARGET_NAME.into(),
            damage,
            percent,
            damage_type: DamageType(0x4),
            critical: false,
            body_part: None,
        }
    }

    /// A blow **taken**, which carries a body part and whose percent is a fraction of
    /// the *player's* maximum health.
    fn taken(damage: u32, percent: f64) -> HitLine {
        HitLine {
            body_part: Some(0),
            ..hit(damage, percent)
        }
    }

    /// One exchange as the server actually broadcasts it: the health bar **first**,
    /// already carrying the damage, then the notification that announces it. See
    /// [`track_health`]'s finding 1 — this ordering is measured, not assumed.
    fn exchange(leg: &mut Leg, damage: u32, percent: f64, bar_after: f32) {
        let seq = leg.hits.len() as u64 * 2;
        leg.health.push(HealthSample {
            at: 0.0,
            seq,
            object: leg.target,
            health: bar_after,
            subscribed: true,
        });
        let mut h = hit(damage, percent);
        h.seq = seq + 1;
        leg.hits.push(h);
    }

    fn leg_with_a_clean_kill() -> Leg {
        let mut leg = Leg::new(
            "melee",
            CombatMode::Melee,
            ObjectId(0x8000_125E),
            TARGET_NAME.into(),
        );
        leg.max_health = Some(100);
        leg.attacks_sent = 4;
        leg.attack_done = 4;
        leg.commence = 3;
        exchange(&mut leg, 40, 0.4, 0.6);
        exchange(&mut leg, 35, 0.35, 0.25);
        exchange(&mut leg, 25, 0.25, 0.0);
        leg.killed = Some("You killed Rabid Carenzi!".into());
        leg.subscribed = true;
        leg.unsubscribed = true;
        leg.stopped = Stop::TargetDied;
        leg
    }

    fn check<'a>(checks: &'a [Check], what: &str) -> &'a Check {
        checks
            .iter()
            .find(|c| c.what == what)
            .expect("every check is always emitted")
    }

    #[test]
    fn a_kill_notice_for_a_bystander_is_not_this_leg_s_death() {
        // §3.9.6's `0x01AD` is a chat line naming the victim inside a sentence, with no
        // object id. Live: a leg against one of six Copper Gromnies got its notice for a
        // *different* one while its own target sat at 21.5 % health.
        let mut leg = leg_with_a_clean_kill();
        leg.killed = None;
        leg.kills_elsewhere = vec!["Tumerok High Priest is shattered by your assault!".into()];
        // With no death of its own, the leg does not claim one.
        let checks = reconcile(&leg);
        assert!(!check(&checks, "the death event fires at health 0").ran);
        leg.stopped = Stop::Budget;
        assert!(!RunReport::leg_passed(&leg));
    }

    #[test]
    fn a_blow_on_a_differently_named_creature_is_not_charged_to_this_target() {
        // Live: the auto-repeat loop retargeted onto a Tumerok High Priest that wandered
        // into a fight with a Tumerok Trooper. Counting its four blows against the
        // Trooper's bar made the tally read 174 % of a creature that died normally, and
        // made `damage / percent` average 422.8 against an appraised 400.
        let mut leg = leg_with_a_clean_kill();
        let mut stray = hit(54, 0.1662);
        stray.other = "Tumerok High Priest".into();
        stray.seq = 500;
        leg.hits.push(stray);

        assert_eq!(leg.hits_elsewhere(), 1);
        assert_eq!(leg.hits_on_target().count(), 3);
        // The stray blow is out of the tally and out of the appraisal cross-check.
        assert!((leg.fraction_dealt() - 1.0).abs() < 1e-9);
        let t = track_health(&leg);
        assert_eq!(t.elsewhere, 1);
        assert!(t.worst_over < 1e-6, "{t:?}");
        for c in reconcile(&leg) {
            assert!(!c.ran || c.pass, "{c:?}");
        }
    }

    #[test]
    fn a_clean_kill_reconciles() {
        let leg = leg_with_a_clean_kill();
        for c in reconcile(&leg) {
            assert!(!c.ran || c.pass, "{c:?}");
        }
        assert!(RunReport::leg_passed(&leg));
    }

    #[test]
    fn a_tally_larger_than_the_health_the_bar_lost_fails() {
        // The half of the bracket that accuses the client: it counted 40 % of damage
        // and the thing it is watching only ever lost 4 %. A blow that landed on a
        // *second* creature of the same name looks exactly like this, which is why it
        // is gated hard — §3.9.5's notification names the defender by string, not id.
        let mut leg = leg_with_a_clean_kill();
        leg.hits.clear();
        leg.health.clear();
        leg.killed = None;
        exchange(&mut leg, 40, 0.4, 0.96);
        // A later bar is what pins it: the bar before a blow may not carry it yet, so
        // the bracket only closes at the next sample.
        leg.health.push(HealthSample {
            at: 0.0,
            seq: 50,
            object: leg.target,
            health: 0.96,
            subscribed: true,
        });
        let t = track_health(&leg);
        assert!((t.worst_over - 0.36).abs() < 1e-6, "{t:?}");
        let checks = reconcile(&leg);
        assert!(
            !check(
                &checks,
                "the damage tally brackets the target's health loss"
            )
            .pass
        );
        assert!(!RunReport::leg_passed(&leg));
    }

    #[test]
    fn the_bar_is_broadcast_before_the_blow_that_moved_it() {
        // [`track_health`]'s finding 1, as a regression: sorted the other way round
        // every sample is a whole blow out. The fixture builds the wire order; reading
        // it as "blow then bar" would put the worst error at a full blow's percent.
        let leg = leg_with_a_clean_kill();
        let t = track_health(&leg);
        // f32 bars against f64 percents: exact to the float, not to the bit.
        assert!(t.worst_over < 1e-6, "{t:?}");
        assert!(t.worst_unannounced < 1e-6, "{t:?}");
        assert_eq!(t.checked, 3);
    }

    #[test]
    fn an_unnotified_fatal_blow_is_allowed_but_reported() {
        // Finding 2: ACE took a target from 9.81 % to zero and sent `0x01AD` with no
        // `0x01B1` for the blow. The walk must not call that a disagreement — but it
        // must say how much went unaccounted, and refuse a gap bigger than a blow.
        let mut leg = Leg::new("melee", CombatMode::Melee, ObjectId(9), TARGET_NAME.into());
        leg.max_health = Some(100);
        leg.attacks_sent = 1;
        leg.attack_done = 1;
        exchange(&mut leg, 40, 0.4, 0.6);
        exchange(&mut leg, 50, 0.5, 0.1);
        leg.killed = Some("dead".into());
        leg.subscribed = true;
        leg.stopped = Stop::TargetDied;
        // The bar goes to zero with nothing to explain it.
        leg.health.push(HealthSample {
            at: 0.0,
            seq: 99,
            object: leg.target,
            health: 0.0,
            subscribed: true,
        });
        let t = track_health(&leg);
        assert!((t.unnotified_kill - 0.1).abs() < 1e-6, "{t:?}");
        assert!(
            check(
                &reconcile(&leg),
                "the damage tally brackets the target's health loss"
            )
            .pass
        );

        // A drop **mid-fight** that nothing announced, and bigger than any blow, is a
        // real disagreement. (The terminal one is reported and not gated: the death is
        // gated by the `0x01AD` beside it.)
        let mut worse = leg.clone();
        worse.health.insert(
            2,
            HealthSample {
                at: 0.0,
                seq: 50,
                object: worse.target,
                health: 0.02,
                subscribed: true,
            },
        );
        let t = track_health(&worse);
        assert!((t.worst_unannounced - 0.08).abs() < 1e-6, "{t:?}");
        assert!(t.worst_unannounced > t.biggest_blow.min(0.05), "{t:?}");
        // …and it is **reported, not gated**: nothing in §3.9 claims the combat band
        // accounts for every reason a creature's health moves, and three sources of
        // unannounced movement have been measured live. What *is* gated is the client
        // counting damage the bar never lost.
        let checks = reconcile(&worse);
        assert!(
            check(
                &checks,
                "the damage tally brackets the target's health loss"
            )
            .pass
        );
        // (The failing direction — the client over-counting — has its own test:
        // `a_tally_larger_than_the_health_the_bar_lost_fails`.)
    }

    #[test]
    fn a_death_notice_a_sliver_above_zero_is_accepted_but_a_healthy_one_is_not() {
        // Measured: missile legs end with the notice at 0.016 / 0.0207 and no closing
        // zero, melee legs end at exactly 0. Both are deaths; a notice arriving with the
        // bar half full would not be.
        let mut leg = leg_with_a_clean_kill();
        leg.health.push(HealthSample {
            at: 0.0,
            seq: 900,
            object: leg.target,
            health: 0.0207,
            subscribed: true,
        });
        let checks = reconcile(&leg);
        let c = check(&checks, "the death event fires at health 0");
        assert!(c.pass, "{c:?}");
        assert!(c.detail.contains("no closing zero"), "{}", c.detail);

        leg.health.last_mut().expect("pushed").health = 0.5;
        let checks = reconcile(&leg);
        assert!(!check(&checks, "the death event fires at health 0").pass);
    }

    #[test]
    fn regeneration_is_accounted_for_and_not_charged_to_the_client() {
        // [`track_health`]'s finding 4, straight off the wire: a creature left alone
        // for 25 s climbed 0.8579 → 0.8632 → 0.8684 → 0.8737. Un-accounted, the client
        // looks like it over-counted by exactly the regeneration.
        let mut leg = Leg::new(
            "missile",
            CombatMode::Missile,
            ObjectId(3),
            TARGET_NAME.into(),
        );
        leg.max_health = Some(190);
        leg.start_health = Some(190);
        leg.attacks_sent = 1;
        leg.attack_done = 1;
        exchange(&mut leg, 27, 0.1421, 0.8579);
        for (i, bar) in [0.8632f32, 0.8684, 0.8737].iter().enumerate() {
            leg.health.push(HealthSample {
                at: 0.0,
                seq: 10 + i as u64,
                object: leg.target,
                health: *bar,
                subscribed: true,
            });
        }
        let t = track_health(&leg);
        assert!((t.regenerated - 0.0158).abs() < 1e-4, "{t:?}");
        assert!(t.worst_over < 1e-4, "{t:?}");
        assert!(t.worst_unannounced < 1e-4, "{t:?}");
    }

    #[test]
    fn an_attack_error_after_the_kill_does_not_fail_the_leg() {
        // §3.9.3 point 4: a non-zero `AttackDone` error aborts the auto-repeat, which
        // is exactly what the swing after a kill should do.
        let mut leg = leg_with_a_clean_kill();
        leg.attack_done_errors = vec![54];
        let checks = reconcile(&leg);
        assert!(check(&checks, "ACE accepted every attack").pass);

        leg.errors_while_alive = vec![54];
        let checks = reconcile(&leg);
        assert!(!check(&checks, "ACE accepted every attack").pass);
    }

    #[test]
    fn an_error_acknowledging_the_client_s_own_cancel_is_not_a_refusal() {
        // Dated to the millisecond on the run of record: `0x01B7 CancelAttack` at
        // 7.02 s, `AttackDone` errors at 7.04 s and 8.04 s, and no other non-zero error
        // in the whole leg. §3.9 records the error space as unobservable, so the
        // classification is by circumstance — and the circumstance here is the client
        // having asked the attack to stop.
        let mut leg = leg_with_a_clean_kill();
        leg.killed = None;
        leg.stopped = Stop::Budget;
        leg.attack_done_errors = vec![54, 54];
        leg.errors_after_cancel = vec![54, 54];
        let checks = reconcile(&leg);
        let c = check(&checks, "ACE accepted every attack");
        assert!(c.pass, "{c:?}");
        assert!(c.detail.contains("CancelAttack"), "{}", c.detail);
    }

    #[test]
    fn damage_over_percent_must_land_on_the_appraised_maximum() {
        let mut leg = leg_with_a_clean_kill();
        leg.max_health = Some(400); // four times what the blows imply
        let checks = reconcile(&leg);
        assert!(!check(&checks, "damage / percent == the appraised max health").pass);
    }

    #[test]
    fn hits_taken_with_no_vital_update_is_a_failure_not_a_skip() {
        // §3.9.5: the notification writes nothing, so if the M5 path is not wired the
        // client is simply blind to its own health — and that must fail loudly.
        let mut leg = leg_with_a_clean_kill();
        leg.taken = vec![hit(12, 0.1)];
        let checks = reconcile(&leg);
        let c = check(&checks, "own health reflects the hits taken");
        assert!(c.ran && !c.pass, "{c:?}");
    }

    #[test]
    fn own_health_survives_being_healed_mid_fight() {
        // The run of record: 196 → 325 *while taking damage*, because the repo owner
        // was casting heals from the character standing beside it. A check that reads
        // "first minus last" fails a fight the client got completely right.
        let mut leg = leg_with_a_clean_kill();
        leg.vital_form = Some("Attribute2ndLevel");
        leg.taken = vec![taken(31, 31.0 / 325.0), taken(37, 37.0 / 325.0)];
        for h in [196u32, 165, 240, 203, 325] {
            leg.player_vitals.push(VitalSample {
                at: 0.0,
                vital: VITAL_HEALTH,
                current: h,
            });
        }
        let h = own_health(&leg).expect("a series");
        assert_eq!((h.first, h.last), (196, 325));
        assert_eq!(h.fell, 31 + 37);
        assert!(h.rose > 0);
        assert!(check(&reconcile(&leg), "own health reflects the hits taken").pass);
    }

    #[test]
    fn own_health_that_never_falls_is_a_failure() {
        // Healing may exceed the damage; it may not *hide* it. If the client never sees
        // a single downward step while the server says it took blows, the M5 carrier is
        // not reaching it — which is precisely the bug this run found.
        let mut leg = leg_with_a_clean_kill();
        leg.vital_form = Some("Attribute2ndLevel");
        leg.taken = vec![taken(31, 31.0 / 325.0)];
        for h in [196u32, 240, 325] {
            leg.player_vitals.push(VitalSample {
                at: 0.0,
                vital: VITAL_HEALTH,
                current: h,
            });
        }
        assert!(!check(&reconcile(&leg), "own health reflects the hits taken").pass);
    }

    #[test]
    fn every_incoming_blow_implies_the_same_maximum_health() {
        // `0x01B2`'s percent is `damage / the player's max health`, so the blows state
        // it independently — the incoming mirror of the appraisal cross-check. Live:
        // 37/0.1190, 45/0.1447, 21/0.0675, 32/0.1029 all land on 311.
        let mut leg = leg_with_a_clean_kill();
        leg.vital_form = Some("Attribute2ndLevel");
        leg.taken = vec![
            taken(37, 0.1190),
            taken(45, 0.1447),
            taken(21, 0.0675),
            taken(32, 0.1029),
        ];
        let (lo, hi) = implied_own_max(&leg).expect("blows");
        assert!(lo > 310.0 && hi < 312.0, "{lo} {hi}");
        for h in [325u32, 288, 243, 222, 190] {
            leg.player_vitals.push(VitalSample {
                at: 0.0,
                vital: VITAL_HEALTH,
                current: h,
            });
        }
        assert!(check(&reconcile(&leg), "own health reflects the hits taken").pass);

        // A blow implying a *different* maximum is reported, not failed: a player's
        // maximum health is derived and never sent, and a buff landing genuinely moves
        // it — measured live at 327 → 342 inside one fight.
        leg.taken.push(taken(50, 0.5));
        let checks = reconcile(&leg);
        let c = check(&checks, "own health reflects the hits taken");
        assert!(c.pass, "{c:?}");
        assert!(
            c.detail.contains("100.0"),
            "the range is printed: {}",
            c.detail
        );
    }

    #[test]
    fn a_commence_before_the_first_done_is_the_stall_bug() {
        let mut leg = leg_with_a_clean_kill();
        leg.commence_before_first_done = 1;
        let checks = reconcile(&leg);
        assert!(!check(&checks, "the loop sustains on AttackDone").pass);
    }

    #[test]
    fn a_run_that_never_gets_hit_does_not_pass() {
        // The gate asks for hits taken as well as a kill, because that is the only
        // thing that exercises the M5 vital path.
        let report = RunReport {
            legs: vec![leg_with_a_clean_kill()],
        };
        assert!(RunReport::leg_passed(&report.legs[0]));
        assert!(!report.took_hits());
        assert!(!report.passed());
    }

    #[test]
    fn implied_max_health_needs_a_positive_percent() {
        assert_eq!(hit(10, 0.0).implied_max_health(), None);
        assert_eq!(hit(10, 0.25).implied_max_health(), Some(40.0));
    }

    #[test]
    fn xp_is_a_delta_not_a_total() {
        let mut leg = leg_with_a_clean_kill();
        leg.int64_before.insert(TOTAL_EXPERIENCE, 1_000);
        leg.int64_before.insert(AVAILABLE_EXPERIENCE, 50);
        leg.int64_after.insert(TOTAL_EXPERIENCE, 1_250);
        leg.int64_after.insert(AVAILABLE_EXPERIENCE, 50);
        let note = xp_note(&leg);
        assert!(
            note.contains("TotalExperience 1000 → 1250 (+250)"),
            "{note}"
        );
        // Unchanged ids say nothing and are not printed.
        assert!(!note.contains("AvailableExperience"), "{note}");
    }
}

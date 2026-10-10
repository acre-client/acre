//! The live magic run (C8.4) — what the run recorded, and what it means.
//!
//! `acre --magic` drives three casts of the three shapes `messages-outbound.md`
//! §3.10.3 distinguishes against a live ACEmulator, and this module is the
//! bookkeeping and the reconciliation. It computes nothing about magic: every number
//! here is something the server said, folded in arrival order, and every check is a
//! comparison between two things the server said.
//!
//! ## What is actually being tested, and why it needs a server
//!
//! The corpus proved the *shapes* — 1,450,061 outbound cast actions and 26,018,422
//! inbound magic-band messages, all byte-exact (C8.2/C8.3). Four claims are outside
//! what any capture can settle, and they are what this run is for:
//!
//! 1. **War-spell damage routes through §3.9's combat events**, not through anything
//!    in the magic band. The corpus's casters are buffers — 418 of 1,450,057 casts had
//!    a combat notification anywhere near them — so §3.10.8's routing claim rests on a
//!    dispatch reading. Here the damage is *made* to happen and then reconciled with
//!    C7's own tracker ([`crate::combat::track_health`]), unchanged.
//! 2. **Mana is reflected, never subtracted.** `ac-magic` deliberately contains no
//!    mana arithmetic; the only way to know the vital moves is to watch M5's
//!    `Attribute_2nd` path while casting.
//! 3. **The registry survives a relogin**, because §3.11.8's login set *replaces* and
//!    there is no full-registry event to resync with if it does not.
//! 4. **Expiry is server-driven only** (§3.11.7). The negative claim — that the client
//!    never drops a buff on its own clock — is only observable where a local countdown
//!    actually reaches zero and the entry is still there afterwards. That is
//!    [`ExpiryWatch`], and it is why the run casts a **short** spell it does not
//!    otherwise need.
//!
//! And one thing the run found rather than tested: **a recall is a *targeted* cast**.
//! Every `PortalRecall` in the pinned DAT carries `SpellIndex::SelfTargeted`, so
//! §3.10.3's site 1 fires and the message is `0x004A` at the caster's own id. The
//! untargeted `0x0048` sender belongs to the 272 formula-target-type-0 spells, which a
//! character does not learn — the corpus's 23,485 `0x0048` casts are those, not recalls.
//!
//! ## The one thing a reader of the output must not misread
//!
//! **A `0x028A` refusal is normal.** 77 % of real casts are refused, three quarters of
//! those with code 29, because the client has no cast gate and the server serialises
//! what it is sent (§3.10.7). A leg with refusals in it is not a failing leg; a leg
//! whose casts were never *answered* is.

use std::collections::BTreeMap;

use ac_magic::registry::{EnchantmentRegistry, UpdateOutcome};
use ac_magic::vocab::{route, weenie_error, Slot};
use ac_proto::magicevents::Enchantment;
use ac_types::ObjectId;

pub use crate::combat::Check;

/// How far a duration may drift across the relogin before it counts as a
/// disagreement, on top of the time the character was logged out.
///
/// The two ends are sampled by two different processes: the first from the registry as
/// it stood when the client sent `LogOff`, the second from the `0x0013` the server
/// packs on the next login. Everything between — ACE's own save, the handshake, the
/// DDD exchange — is real time this client does not measure, and the second snapshot's
/// records are stamped when *entry completes* rather than when the blob arrived a
/// second or two earlier, which biases their countdowns upwards by that much. Ten
/// seconds covers both; it is sampling slack, not a tolerance on the protocol.
pub const RELOGIN_SLACK: f64 = 10.0;

/// Which of §3.10.3's shapes a leg is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LegKind {
    /// A **targeted** war spell at a creature: `0x004A`, and the damage comes back on
    /// §3.9's combat band.
    War,
    /// A self-buff — a **targeted** cast at the caster's own id (§3.10.3 site 1), the
    /// case a re-implementation gets wrong by sending `0x0048`.
    Buff,
    /// The same shape as [`LegKind::Buff`], cast only to make something expire inside
    /// the run: the shortest-duration enchantment the character knows.
    Probe,
    /// A recall — the character translocates.
    ///
    /// **Not an untargeted cast, and that is a finding rather than a choice.** Every
    /// `PortalRecall` in the pinned DAT carries `SpellIndex::SelfTargeted`, so
    /// §3.10.3's site 1 fires before site 3 is ever reached and the recall goes out as
    /// `0x004A` at the caster's own id — the same shape as a self-buff. `0x0048` is
    /// reached only by a spell whose *formula target type* is 0, and those are the 272
    /// proc-style spells (`Exploding Magma`, `Searing Disc`, …) that a character does
    /// not learn.
    Recall,
}

impl LegKind {
    pub fn name(self) -> &'static str {
        match self {
            LegKind::War => "war",
            LegKind::Buff => "buff",
            LegKind::Probe => "probe",
            LegKind::Recall => "recall",
        }
    }
}

/// Why a leg ended.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum Stop {
    #[default]
    Ran,
    /// The leg could not run at all — no spell of that shape, no target, no send.
    Failed(String),
}

/// One enchantment record the run watched arrive.
#[derive(Debug, Clone, PartialEq)]
pub struct Landed {
    pub at: f64,
    pub key: u32,
    pub spell_id: u16,
    pub layer: u16,
    pub category: u16,
    pub power_level: i32,
    pub duration: f64,
    pub start_time_wire: f64,
    pub kind: u32,
    pub slot: Option<Slot>,
    pub stat_key: u32,
    pub stat_value: f32,
    pub outcome: UpdateOutcome,
    /// Did the **read-side** duel (§3.11.6.5) leave this record standing for its
    /// category? Filled in by the run right after the record is applied. `None` for a
    /// record whose slot has no list (vitae).
    pub effective: Option<bool>,
    /// When it did not: the record that beat it, as `(spell id, power level)`. Losing
    /// the duel is the registry working — **both** entries stay in the list and the
    /// loser comes back if the winner is removed — so this is reported, not failed.
    pub duel_winner: Option<(u16, i32)>,
}

impl Landed {
    pub fn from_record(at: f64, e: &Enchantment, outcome: UpdateOutcome) -> Landed {
        Landed {
            at,
            key: e.id,
            spell_id: e.spell_id(),
            layer: e.layer(),
            category: e.category,
            power_level: e.power_level,
            duration: e.duration,
            start_time_wire: e.start_time_wire,
            kind: e.stat_mod.kind,
            slot: route(e.stat_mod.kind),
            stat_key: e.stat_mod.key,
            stat_value: e.stat_mod.value,
            outcome,
            effective: None,
            duel_winner: None,
        }
    }
}

/// One cast the run drove, and everything the server said around it.
#[derive(Debug, Clone)]
pub struct Leg {
    pub kind: LegKind,
    pub spell_id: u32,
    pub spell_name: String,
    pub school: String,
    pub spell_type: String,
    /// The DAT's own `MetaSpell` duration for an enchantment spell, which is what the
    /// server's `_duration` should agree with.
    pub dat_duration: Option<f64>,
    pub target: Option<ObjectId>,
    pub target_name: String,
    /// What `ac_magic::cast::decide` returned, as one line.
    pub decision: String,
    /// The opcode it chose — `0x004A` or `0x0048`, and 0 when it refused.
    pub opcode: u32,
    pub sent: u32,
    /// Casts closed by a `0x01C7 UseDone` (§3.10.9's only terminator).
    pub closed: u32,
    /// `0x028A`/`0x028B` codes seen inside the leg's windows, with counts.
    pub refusals: BTreeMap<u32, u32>,
    pub fizzles: u32,
    pub spoke: u32,
    /// `0xF7E0 TextboxString` on the **magic** channel — the line that carries a war
    /// spell's damage number. C8.4 measured that ACE announces spell damage *only*
    /// this way: not one `0x01B1 AttackerNotification` arrived for a kill made with
    /// Flame Bolt.
    pub result_lines: u32,
    pub launched: u32,
    pub exploded: u32,
    pub self_fizzles: u32,
    /// `(t, mana)` — every reading of the player's own Mana vital during the leg.
    pub mana: Vec<(f64, u32)>,
    pub landed: Vec<Landed>,
    /// `(t, key, which slot it came out of)` for every removal the server sent.
    pub removals: Vec<(f64, u32, Option<Slot>)>,
    pub teleports: u32,
    pub block_before: u32,
    pub block_after: u32,
    /// The war leg's C7 bookkeeping — the same [`crate::combat::Leg`] a melee fight
    /// fills, fed by the same folder, so the damage reconciliation is C7's and not a
    /// second implementation of it.
    pub fight: Option<crate::combat::Leg>,
    pub stopped: Stop,
    pub seconds: f64,
}

impl Leg {
    pub fn new(kind: LegKind) -> Leg {
        Leg {
            kind,
            spell_id: 0,
            spell_name: String::new(),
            school: String::new(),
            spell_type: String::new(),
            dat_duration: None,
            target: None,
            target_name: String::new(),
            decision: String::new(),
            opcode: 0,
            sent: 0,
            closed: 0,
            refusals: BTreeMap::new(),
            fizzles: 0,
            spoke: 0,
            result_lines: 0,
            launched: 0,
            exploded: 0,
            self_fizzles: 0,
            mana: Vec::new(),
            landed: Vec::new(),
            removals: Vec::new(),
            teleports: 0,
            block_before: 0,
            block_after: 0,
            fight: None,
            stopped: Stop::Ran,
            seconds: 0.0,
        }
    }

    /// The largest fall the Mana vital took inside the leg. Falls are summed rather
    /// than netted: mana regenerates, exactly like health in C7, so netting a fall
    /// against the regeneration that follows it hides the cast that paid.
    pub fn mana_spent(&self) -> u32 {
        self.mana
            .windows(2)
            .map(|w| w[0].1.saturating_sub(w[1].1))
            .sum()
    }

    pub fn mana_span(&self) -> Option<(u32, u32)> {
        Some((self.mana.first()?.1, self.mana.last()?.1))
    }

    /// Records this leg's own cast added (its low 16 bits name the spell).
    pub fn own_landed(&self) -> impl Iterator<Item = &Landed> {
        let want = (self.spell_id & 0xFFFF) as u16;
        self.landed.iter().filter(move |l| l.spell_id == want)
    }

    pub fn refusal_line(&self) -> String {
        if self.refusals.is_empty() {
            return "none".to_string();
        }
        self.refusals
            .iter()
            .map(|(code, n)| {
                format!(
                    "{code}{}x{n}",
                    match *code {
                        weenie_error::FIZZLED => " (FIZZLED)",
                        weenie_error::NO_COMPONENTS => " (components)",
                        weenie_error::NOT_ENOUGH_MANA => " (mana)",
                        weenie_error::PROJECTILE_MISLAUNCHED => " (mislaunch)",
                        weenie_error::UNPREPARED => " (unprepared)",
                        29 => " (busy)",
                        _ => "",
                    }
                )
            })
            .collect::<Vec<_>>()
            .join(", ")
    }
}

// -------------------------------------------------------------------------------------
// The registry, across a relogin
// -------------------------------------------------------------------------------------

/// One registry entry, flattened for comparison.
#[derive(Debug, Clone, PartialEq)]
pub struct Entry {
    pub key: u32,
    pub slot: Slot,
    pub spell_id: u16,
    pub layer: u16,
    pub category: u16,
    pub power_level: i32,
    pub duration: f64,
    pub kind: u32,
    pub stat_key: u32,
    pub stat_value: f32,
    /// Seconds left on the local countdown, `None` for a permanent record. **Display
    /// only** (§3.11.7) — nothing acts on it, and the relogin check reads it as
    /// evidence rather than as state.
    pub remaining: Option<f64>,
}

/// The whole registry at one instant.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Snapshot {
    pub entries: Vec<Entry>,
}

impl Snapshot {
    /// Flatten `reg`. `stamps` maps a record's key to the session clock it was
    /// **unpacked** at, which is the value §3.11.2's two `f64` offsets are rebased
    /// against — the wire carries an offset, not a timestamp, so a record alone cannot
    /// say when it started and the caller has to have stamped it.
    pub fn of(reg: &EnchantmentRegistry, stamps: &BTreeMap<u32, f64>, now: f64) -> Snapshot {
        let mut entries = Vec::new();
        for (slot, list) in [
            (Slot::Multiplicative, reg.multiplicative()),
            (Slot::Additive, reg.additive()),
            (Slot::Cooldown, reg.cooldowns()),
        ] {
            for e in list {
                entries.push(Snapshot::entry(slot, e, stamps, now));
            }
        }
        if let Some(v) = reg.vitae() {
            entries.push(Snapshot::entry(Slot::Vitae, v, stamps, now));
        }
        entries.sort_by_key(|e| e.key);
        Snapshot { entries }
    }

    fn entry(slot: Slot, e: &Enchantment, stamps: &BTreeMap<u32, f64>, now: f64) -> Entry {
        Entry {
            key: e.id,
            slot,
            spell_id: e.spell_id(),
            layer: e.layer(),
            category: e.category,
            power_level: e.power_level,
            duration: e.duration,
            kind: e.stat_mod.kind,
            stat_key: e.stat_mod.key,
            stat_value: e.stat_mod.value,
            remaining: stamps
                .get(&e.id)
                .and_then(|at| EnchantmentRegistry::remaining(e, *at, now)),
        }
    }

    pub fn get(&self, key: u32) -> Option<&Entry> {
        self.entries.iter().find(|e| e.key == key)
    }

    pub fn keys(&self) -> Vec<u32> {
        self.entries.iter().map(|e| e.key).collect()
    }
}

/// What the relogin comparison found.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Relogin {
    /// Seconds between the snapshot taken at logoff and the one taken at login.
    pub offline: f64,
    pub before: usize,
    pub after: usize,
    /// Keys the client held at logoff that the server did not send back.
    pub lost: Vec<u32>,
    /// Keys the server sent back that the client did not hold — a buff applied by
    /// something else, or one the client dropped.
    pub gained: Vec<u32>,
    /// Keys whose fixed fields disagree, with the disagreement.
    pub changed: Vec<String>,
    /// Keys whose remaining duration is outside `[before - offline - slack, before +
    /// slack]`, with the numbers.
    pub drifted: Vec<String>,
    /// `(key, before, after)` for every entry the check could time on both sides.
    pub timed: Vec<(u32, f64, f64)>,
}

/// Compare two snapshots taken `offline` seconds apart.
///
/// The fixed fields must be **equal**: a duration, a category, a stat key and a stat
/// value are the server's own numbers and it is re-sending the same record. Only the
/// countdown may move, and only downwards by at most the time that passed — which is
/// itself a measurement worth printing, because whether ACE decays an enchantment
/// while its owner is logged out is not something `specs/` says.
pub fn compare(before: &Snapshot, after: &Snapshot, offline: f64) -> Relogin {
    let mut out = Relogin {
        offline,
        before: before.entries.len(),
        after: after.entries.len(),
        ..Relogin::default()
    };
    for e in &before.entries {
        match after.get(e.key) {
            None => out.lost.push(e.key),
            Some(f) => {
                if e.duration.to_bits() != f.duration.to_bits()
                    || e.category != f.category
                    || e.kind != f.kind
                    || e.stat_key != f.stat_key
                    || e.stat_value.to_bits() != f.stat_value.to_bits()
                    || e.slot != f.slot
                    || e.power_level != f.power_level
                {
                    out.changed.push(format!(
                        "{:#010x}: {} dur {} cat {} kind {:#010x} key {} val {} \
                         -> {} dur {} cat {} kind {:#010x} key {} val {}",
                        e.key,
                        e.slot.name(),
                        e.duration,
                        e.category,
                        e.kind,
                        e.stat_key,
                        e.stat_value,
                        f.slot.name(),
                        f.duration,
                        f.category,
                        f.kind,
                        f.stat_key,
                        f.stat_value,
                    ));
                }
                if let (Some(b), Some(a)) = (e.remaining, f.remaining) {
                    out.timed.push((e.key, b, a));
                    if a > b + RELOGIN_SLACK || a < b - offline - RELOGIN_SLACK {
                        out.drifted.push(format!(
                            "{:#010x}: {b:.1}s left at logoff, {a:.1}s at login, \
                             {offline:.1}s offline",
                            e.key
                        ));
                    }
                }
            }
        }
    }
    for f in &after.entries {
        if before.get(f.key).is_none() {
            out.gained.push(f.key);
        }
    }
    out
}

// -------------------------------------------------------------------------------------
// §3.11.7: expiry is the server's
// -------------------------------------------------------------------------------------

/// One entry the run watched run out of local time.
///
/// The claim being tested is a **negative** one — that the client never removes an
/// enchantment on its own clock — so what is recorded is the window in which it could
/// have and did not: from the moment the countdown crossed zero to the moment the
/// server's removal actually arrived (or the end of the run).
#[derive(Debug, Clone, PartialEq)]
pub struct ExpiryWatch {
    pub key: u32,
    pub spell: String,
    pub duration: f64,
    /// The session clock when the countdown first read `<= 0`.
    pub crossed_zero_at: f64,
    /// The last clock at which the entry was still in the registry with a countdown
    /// at or below zero.
    pub last_seen_at: f64,
    /// Samples taken with the countdown at or below zero, all of them with the entry
    /// still present.
    pub samples_after_zero: u32,
    /// When a **removal message** took it, if one did.
    pub removed_at: Option<f64>,
    /// True if the entry ever vanished from the registry with no removal message
    /// having arrived for it — the defect this watch exists to catch.
    pub vanished_unbidden: bool,
}

impl ExpiryWatch {
    /// How long the entry outlived its own countdown.
    pub fn survived(&self) -> f64 {
        self.removed_at.unwrap_or(self.last_seen_at) - self.crossed_zero_at
    }
}

/// One enchantment watched from the record that created it to the message that took it
/// away — the measurement behind §3.11.7 whether or not the strong form arises.
#[derive(Debug, Clone, PartialEq)]
pub struct Lifecycle {
    pub key: u32,
    pub spell: String,
    pub duration: f64,
    /// The session clock at which the **local** countdown reaches zero.
    pub zero_at: f64,
    /// When a removal message actually took it.
    pub removed_at: Option<f64>,
}

impl Lifecycle {
    /// Seconds by which the server's removal **preceded** the local countdown reaching
    /// zero. Positive means the server got there first — which is what makes the strong
    /// form of §3.11.7's check unobservable on a server that behaves this way, and is
    /// therefore worth printing rather than hiding.
    pub fn margin(&self) -> Option<f64> {
        self.removed_at.map(|r| self.zero_at - r)
    }
}

// -------------------------------------------------------------------------------------
// The run
// -------------------------------------------------------------------------------------

#[derive(Debug, Clone, Default)]
pub struct Run {
    pub legs: Vec<Leg>,
    pub relogin: Option<Relogin>,
    pub watch: Vec<ExpiryWatch>,
    /// Every enchantment the run saw arrive, with the removal that ended it.
    pub lifecycles: Vec<Lifecycle>,
    /// How many entries left the registry because a message said so.
    pub removed_by_message: u32,
    /// Magic-band messages whose `WOrderHdr` iid was not the local player.
    pub not_ours: u32,
}

// The three verdicts, through `combat::Check`'s own constructors — this
// module reports in that struct and does not carry a second copy of its
// bodies.
fn pass(what: &'static str, detail: String) -> Check {
    Check::pass(what, detail)
}
fn fail(what: &'static str, detail: String) -> Check {
    Check::fail(what, detail)
}
fn skipped(what: &'static str, detail: String) -> Check {
    Check::skipped(what, detail)
}

/// The checks one leg supports.
pub fn reconcile(leg: &Leg) -> Vec<Check> {
    let mut out = Vec::new();

    // 1. ACE took the cast. **Not** "ACE liked it": a `0x028A` refusal is the normal
    //    case (§3.10.7), and the thing that would mean the client is wrong is a cast
    //    the server never answered at all — §3.10.9's `0x01C7` is the only terminator
    //    there is, and it has no timeout to hide behind.
    out.push(if leg.sent == 0 {
        skipped(
            "ACE accepted every cast",
            format!("nothing sent: {}", leg.decision),
        )
    } else if leg.closed < leg.sent {
        fail(
            "ACE accepted every cast",
            format!(
                "{} cast{} sent, only {} closed by a UseDone (refusals: {})",
                leg.sent,
                if leg.sent == 1 { "" } else { "s" },
                leg.closed,
                leg.refusal_line()
            ),
        )
    } else {
        pass(
            "ACE accepted every cast",
            format!(
                "{} sent on {:#06x}, {} closed by a UseDone; refusals {} ({} fizzle{}); \
                 spoke {}, launch {}, explode {}",
                leg.sent,
                leg.opcode,
                leg.closed,
                leg.refusal_line(),
                leg.fizzles,
                if leg.fizzles == 1 { "" } else { "s" },
                leg.spoke,
                leg.launched,
                leg.exploded
            ),
        )
    });

    // 2. Mana, through M5 and nowhere else. `ac-magic` subtracts nothing; if the vital
    //    moved, it moved because an `Attribute_2nd` update said so.
    let spent = leg.mana_spent();
    out.push(match leg.mana_span() {
        _ if leg.sent == 0 => skipped("mana drops through M5's vitals", "no cast".into()),
        None => skipped("mana drops through M5's vitals", "no mana reading".into()),
        Some((first, last)) if spent > 0 => pass(
            "mana drops through M5's vitals",
            format!(
                "{first} -> {last} over {} readings, {spent} spent (falls summed, \
                 not netted -- mana regenerates)",
                leg.mana.len()
            ),
        ),
        Some((first, last)) => fail(
            "mana drops through M5's vitals",
            format!(
                "mana never fell: {first} -> {last} over {} readings",
                leg.mana.len()
            ),
        ),
    });

    match leg.kind {
        LegKind::War => war_checks(leg, &mut out),
        LegKind::Buff | LegKind::Probe => buff_checks(leg, &mut out),
        LegKind::Recall => recall_checks(leg, &mut out),
    }
    out
}

fn war_checks(leg: &Leg, out: &mut Vec<Check>) {
    let Some(fight) = &leg.fight else {
        out.push(skipped(
            "the war spell reaches the target through §3.9",
            "no combat bookkeeping".into(),
        ));
        return;
    };
    let hits: Vec<_> = fight.hits_on_target().collect();
    let damage: u32 = hits.iter().map(|h| h.damage).sum();
    let bars: Vec<f32> = fight
        .health
        .iter()
        .filter(|s| s.subscribed && s.object == fight.target)
        .map(|s| s.health)
        .collect();
    // 3. §3.10.8's routing claim, live: what a cast does to a creature comes back on
    //    the **combat** band, decoded by C7's path, and nothing in the magic band
    //    carries it. Which of §3.9's carriers show up is measured, not assumed — and
    //    the measurement is the finding: ACE sends **no `0x01B1`** for spell damage.
    //    The health bar and the kill notice carry the whole of it, and the damage
    //    *number* arrives as a `0xF7E0` chat line on the magic channel instead.
    out.push(if bars.is_empty() && hits.is_empty() && fight.killed.is_none() {
        fail(
            "the war spell reaches the target through §3.9",
            format!(
                "nothing on the combat band named the target across {} casts ({} refusals)",
                leg.sent,
                leg.refusal_line()
            ),
        )
    } else {
        pass(
            "the war spell reaches the target through §3.9",
            format!(
                "{} health bars (0x01C0), {} attacker notifications (0x01B1) for {damage}                  damage, {} kill notice (0x01AD) — all C7's decode, none of it the magic                  band; the damage number itself came as {} magic chat line(s) (0xF7E0)",
                bars.len(),
                hits.len(),
                if fight.killed.is_some() { "a" } else { "no" },
                leg.result_lines
            ),
        )
    });

    // 4. C7's own bracket, unchanged — where there is anything to bracket. With no
    //    `0x01B1` at all the identity is vacuous, and saying so is worth more than a
    //    pass computed over an empty sum.
    let t = crate::combat::track_health(fight);
    out.push(if hits.is_empty() {
        skipped(
            "the damage tally brackets the target's health loss",
            format!(
                "ACE announced no 0x01B1 for a spell at all, so there is no tally to                  bracket: {} bars fell {:.4} with nothing announced",
                t.checked, t.worst_unannounced
            ),
        )
    } else if t.worst_over > crate::combat::FRACTION_TOLERANCE {
        fail(
            "the damage tally brackets the target's health loss",
            format!(
                "over-counted by {:.5} of max health at event {} ({} bars checked)",
                t.worst_over, t.at_over, t.checked
            ),
        )
    } else {
        pass(
            "the damage tally brackets the target's health loss",
            format!(
                "{} bars checked, worst over-count {:.5}; unannounced {:.5} (reported,                  not gated), regenerated {:.4}",
                t.checked, t.worst_over, t.worst_unannounced, t.regenerated
            ),
        )
    });

    // 5. The health actually fell. A cast that lands and a creature that loses health
    //    are two claims, and the second is the one M5 owns.
    out.push(
        match (bars.first(), bars.iter().cloned().fold(f32::NAN, f32::min)) {
            (Some(first), low) if low < *first => pass(
                "the target's health falls",
                format!(
                    "{:.4} -> {:.4} over {} bars{}",
                    first,
                    low,
                    bars.len(),
                    match &fight.killed {
                        Some(k) => format!("; killed: {k:?}"),
                        None => "; the target lived".to_string(),
                    }
                ),
            ),
            (Some(first), low) => fail(
                "the target's health falls",
                format!("{first:.4} -> {low:.4} over {} bars", bars.len()),
            ),
            (None, _) => skipped("the target's health falls", "no health bar arrived".into()),
        },
    );
}

fn buff_checks(leg: &Leg, out: &mut Vec<Check>) {
    let own: Vec<&Landed> = leg.own_landed().collect();
    // 6. An enchantment landed, and it is the one that was cast.
    out.push(if leg.sent == 0 {
        skipped(
            "an AddEnchantment lands with a real duration",
            "no cast".into(),
        )
    } else if own.is_empty() {
        fail(
            "an AddEnchantment lands with a real duration",
            format!(
                "{} cast{} of spell {} produced no enchantment record for it ({} others \
                 landed; refusals {})",
                leg.sent,
                if leg.sent == 1 { "" } else { "s" },
                leg.spell_id,
                leg.landed.len(),
                leg.refusal_line()
            ),
        )
    } else {
        let l = own.last().expect("non-empty");
        let dat = match leg.dat_duration {
            Some(d) if (d - l.duration).abs() < 0.5 => {
                format!(", equal to the DAT's own {d}s")
            }
            Some(d) => format!(", against the DAT's {d}s"),
            None => String::new(),
        };
        if l.duration > 0.0 && l.outcome != UpdateOutcome::Discarded {
            pass(
                "an AddEnchantment lands with a real duration",
                format!(
                    "spell {} layer {} category {} for {}s{dat}; {:?} into the {} list, \
                     power {}",
                    l.spell_id,
                    l.layer,
                    l.category,
                    l.duration,
                    l.outcome,
                    l.slot.map(|s| s.name()).unwrap_or("(discarded)"),
                    l.power_level
                ),
            )
        } else {
            fail(
                "an AddEnchantment lands with a real duration",
                format!(
                    "duration {} outcome {:?} -- a permanent or discarded record is not \
                     what a buff cast produces",
                    l.duration, l.outcome
                ),
            )
        }
    });

    // 7. The stat mod is real, and the read side has an answer for its category.
    //    §3.11.6.5's duel runs at **read** time, and a fresh weak buff losing to a
    //    stronger one already on the character is the registry working, not failing:
    //    both records live in the list, and the loser comes back when the winner is
    //    removed. So the check gates on the record being in its list with a real stat
    //    mod, and *reports* which of the two the duel keeps. (Measured live: Strength
    //    Self I lost to the Strength VII the character was already carrying.)
    out.push(match own.last() {
        None => skipped("the stat mod applies", "no record landed".into()),
        Some(l) if l.stat_value == 0.0 => fail(
            "the stat mod applies",
            format!("stat key {} moves by 0.0", l.stat_key),
        ),
        Some(l) if l.slot.is_none() => fail(
            "the stat mod applies",
            format!(
                "the parity gate discarded the record: _smod.type {:#010x} sets an even                  number of the three routing bits",
                l.kind
            ),
        ),
        Some(l) => pass(
            "the stat mod applies",
            format!(
                "kind {:#010x} -> {} list, key {} by {}{}",
                l.kind,
                l.slot.map(|s| s.name()).unwrap_or("?"),
                l.stat_key,
                l.stat_value,
                match (l.effective, l.duel_winner) {
                    (Some(true), _) => ", and it wins its category at read time".to_string(),
                    (Some(false), Some((spell, power))) => format!(
                        ", and the read-time duel keeps spell {spell} (power {power}) over                          this one (power {}) — both stay in the list, §3.11.6.5",
                        l.power_level
                    ),
                    _ => String::new(),
                }
            ),
        ),
    });
}

fn recall_checks(leg: &Leg, out: &mut Vec<Check>) {
    // 8. The sender is the one §3.10.3's four sites pick **for this spell**, and the run
    //    says which — because the answer is not the one the roadmap expected. See
    //    [`LegKind::Recall`]: a recall is `SelfTargeted`, so site 1 fires first.
    out.push(match leg.opcode {
        _ if leg.sent == 0 => skipped("the recall's sender is §3.10.3's", leg.decision.clone()),
        ac_proto::magic::opcode::CAST_UNTARGETED_SPELL => pass(
            "the recall's sender is §3.10.3's",
            format!(
                "{} -> 0x0048, site 3: the spell is not SelfTargeted and its formula target                  type is 0",
                leg.spell_name
            ),
        ),
        ac_proto::magic::opcode::CAST_TARGETED_SPELL => pass(
            "the recall's sender is §3.10.3's",
            format!(
                "{} -> 0x004A at the caster's own id, site 1: the spell carries                  SpellIndex::SelfTargeted, which is tested BEFORE the formula target type.                  Every PortalRecall in the pinned DAT does, so a recall is not an                  untargeted cast at all",
                leg.spell_name
            ),
        ),
        other => fail(
            "the recall's sender is §3.10.3's",
            format!("{other:#06x} is neither cast sender: {}", leg.decision),
        ),
    });
    out.push(if leg.sent == 0 {
        skipped("the character translocates", "no cast".into())
    } else if leg.teleports > 0 || leg.block_before != leg.block_after {
        pass(
            "the character translocates",
            format!(
                "landblock {:#06x} -> {:#06x}, {} teleport signal{}",
                leg.block_before,
                leg.block_after,
                leg.teleports,
                if leg.teleports == 1 { "" } else { "s" }
            ),
        )
    } else {
        fail(
            "the character translocates",
            format!(
                "still in landblock {:#06x} after {} cast{} (refusals {})",
                leg.block_after,
                leg.sent,
                if leg.sent == 1 { "" } else { "s" },
                leg.refusal_line()
            ),
        )
    });
}

/// The checks that belong to the run rather than to one cast.
pub fn run_checks(run: &Run) -> Vec<Check> {
    let mut out = Vec::new();

    // 9. §3.11.8: the registry the server re-sends at login is the registry the client
    //    held at logoff. This is the check that matters most for a *stateful* tree —
    //    there is no full-registry event (`0x02C4` has zero wire witnesses), so a
    //    client that drifts here has no way back.
    out.push(match &run.relogin {
        None => skipped(
            "the enchantment registry matches the server across a relogin",
            "the relogin was not run".into(),
        ),
        Some(r) if !r.lost.is_empty() || !r.gained.is_empty() => fail(
            "the enchantment registry matches the server across a relogin",
            format!(
                "{} entries at logoff, {} at login; {} lost {:?}, {} gained {:?}",
                r.before,
                r.after,
                r.lost.len(),
                r.lost,
                r.gained.len(),
                r.gained
            ),
        ),
        Some(r) if !r.changed.is_empty() => fail(
            "the enchantment registry matches the server across a relogin",
            format!("{} entries disagree: {:?}", r.changed.len(), r.changed),
        ),
        Some(r) if !r.drifted.is_empty() => fail(
            "the enchantment registry matches the server across a relogin",
            format!(
                "{} countdowns outside the offline window: {:?}",
                r.drifted.len(),
                r.drifted
            ),
        ),
        Some(r) => pass(
            "the enchantment registry matches the server across a relogin",
            format!(
                "{} entries, key for key, {:.1}s offline; {} timed{}",
                r.before,
                r.offline,
                r.timed.len(),
                match r.timed.first() {
                    Some((k, b, a)) => format!(
                        " (e.g. {k:#010x}: {b:.1}s -> {a:.1}s, so the server {} it \
                         while logged out)",
                        if *a < b - 1.0 { "decayed" } else { "held" }
                    ),
                    None => String::new(),
                }
            ),
        ),
    });

    // 10. §3.11.7, the half that can always be checked: **an enchantment leaves the
    //     registry only because a message said so.** Every lifecycle the run watched
    //     ended on a `0x02C3`, or the check fails naming the entries that simply went.
    let vanished: Vec<&ExpiryWatch> = run.watch.iter().filter(|w| w.vanished_unbidden).collect();
    let ended: Vec<&Lifecycle> = run
        .lifecycles
        .iter()
        .filter(|l| l.removed_at.is_some())
        .collect();
    out.push(if !vanished.is_empty() {
        fail(
            "nothing leaves the registry without a message",
            format!(
                "{} entr{} left the registry with no removal message: {:?}",
                vanished.len(),
                if vanished.len() == 1 { "y" } else { "ies" },
                vanished.iter().map(|w| w.key).collect::<Vec<_>>()
            ),
        )
    } else if run.lifecycles.is_empty() {
        skipped(
            "nothing leaves the registry without a message",
            "no enchantment arrived during the run".into(),
        )
    } else {
        pass(
            "nothing leaves the registry without a message",
            format!(
                "{} enchantment(s) watched from the record that made them, {} ended,                  every one on a removal message ({} removals in all); margins                  (local zero - server remove): {}",
                run.lifecycles.len(),
                ended.len(),
                run.removed_by_message,
                if ended.is_empty() {
                    "none ended yet".to_string()
                } else {
                    ended
                        .iter()
                        .map(|l| format!("{:+.1}s", l.margin().unwrap_or(0.0)))
                        .collect::<Vec<_>>()
                        .join(", ")
                }
            ),
        )
    });

    // 11. The strong form, and the one the roadmap names: a countdown that has run to
    //     zero is **not** a removal, and the entry is still there. It only arises when
    //     the server's own removal is later than the client's countdown, which on this
    //     oracle it usually is not — so a run that does not see it says so, with the
    //     measured margins, rather than passing on a technicality.
    out.push(if !vanished.is_empty() {
        fail(
            "a buff whose local bar reached zero is still there",
            "an entry vanished with no message -- see the check above".into(),
        )
    } else if run.watch.is_empty() {
        skipped(
            "a buff whose local bar reached zero is still there",
            format!(
                "no countdown reached zero with the entry still present: the server's                  removal arrived FIRST on all {} lifecycle(s) that ended{}. The client                  expired nothing either way -- that is the check above, which does gate.",
                ended.len(),
                if ended.is_empty() {
                    String::new()
                } else {
                    format!(
                        ", by {}",
                        ended
                            .iter()
                            .map(|l| format!("{:.1}s", l.margin().unwrap_or(0.0)))
                            .collect::<Vec<_>>()
                            .join(" / ")
                    )
                }
            ),
        )
    } else {
        let w = &run.watch[0];
        pass(
            "a buff whose local bar reached zero is still there",
            format!(
                "{} ({}s) read 0 at t={:.1}s and was still in the registry {:.1}s later \
                 over {} samples; the server's remove {}",
                w.spell,
                w.duration,
                w.crossed_zero_at,
                w.survived(),
                w.samples_after_zero,
                match w.removed_at {
                    Some(t) => format!("arrived at t={t:.1}s"),
                    None => "never arrived inside the run".to_string(),
                }
            ),
        )
    });
    out
}

impl Run {
    pub fn leg_passed(leg: &Leg) -> bool {
        matches!(leg.stopped, Stop::Ran) && reconcile(leg).iter().all(|c| !c.ran || c.pass)
    }

    /// C8.4's gate: **all three shapes reconcile, and the registry survives the
    /// relogin.** The probe leg is part of the first half — it is a cast like any
    /// other — and the expiry observation is part of the second.
    pub fn passed(&self) -> bool {
        !self.legs.is_empty()
            && self.legs.iter().all(Run::leg_passed)
            && run_checks(self).iter().all(|c| !c.ran || c.pass)
            && self.legs.iter().any(|l| l.kind == LegKind::War)
            && self.legs.iter().any(|l| l.kind == LegKind::Buff)
            && self.legs.iter().any(|l| l.kind == LegKind::Recall)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ac_proto::magicevents::StatMod;

    fn ench(id: u32, duration: f64, kind: u32) -> Enchantment {
        Enchantment {
            id,
            category: 331,
            version: 1,
            power_level: 4,
            start_time_wire: -1.0,
            duration,
            caster: 0x5000_0001,
            degrade_modifier: 0.0,
            degrade_limit: 0.0,
            last_time_degraded_wire: 0.0,
            start_time: 0.0,
            last_time_degraded: 0.0,
            stat_mod: StatMod {
                kind,
                key: 1,
                value: 20.0,
            },
            spell_set_id: Some(0),
        }
    }

    /// `0x00008000 | 0x00000001` — Additive, moving an Attribute.
    const ADD_ATTRIBUTE: u32 = 0x0000_8001;

    #[test]
    fn a_snapshot_times_entries_against_the_clock_they_were_unpacked_at() {
        let mut reg = EnchantmentRegistry::new();
        reg.update(&ench(0x0001_0064, 300.0, ADD_ATTRIBUTE));
        let stamps = BTreeMap::from([(0x0001_0064, 10.0)]);
        // Unpacked at t=10 with start_time_wire -1: started at 9, runs to 309.
        let snap = Snapshot::of(&reg, &stamps, 100.0);
        assert_eq!(snap.entries.len(), 1);
        let left = snap.entries[0].remaining.expect("temporary");
        assert!((left - 209.0).abs() < 1e-6, "{left}");
        assert_eq!(snap.entries[0].slot, Slot::Additive);
    }

    #[test]
    fn a_permanent_entry_has_no_countdown_and_never_drifts() {
        let mut reg = EnchantmentRegistry::new();
        reg.update(&ench(0x0001_0065, -1.0, ADD_ATTRIBUTE));
        let stamps = BTreeMap::from([(0x0001_0065, 0.0)]);
        let a = Snapshot::of(&reg, &stamps, 0.0);
        let b = Snapshot::of(&reg, &stamps, 5_000.0);
        assert_eq!(a.entries[0].remaining, None);
        let r = compare(&a, &b, 30.0);
        assert!(r.drifted.is_empty() && r.changed.is_empty() && r.lost.is_empty());
    }

    #[test]
    fn the_relogin_check_allows_the_offline_gap_and_nothing_more() {
        let mut reg = EnchantmentRegistry::new();
        reg.update(&ench(0x0001_0064, 300.0, ADD_ATTRIBUTE));
        let stamps = BTreeMap::from([(0x0001_0064, 0.0)]);
        let before = Snapshot::of(&reg, &stamps, 0.0);
        // The server decayed it by exactly the offline time: fine.
        let decayed = Snapshot::of(&reg, &stamps, 20.0);
        assert!(compare(&before, &decayed, 20.0).drifted.is_empty());
        // The same decay with no offline time to account for it is a drift.
        let far = Snapshot::of(&reg, &stamps, 60.0);
        assert_eq!(compare(&before, &far, 1.0).drifted.len(), 1);
    }

    #[test]
    fn a_changed_fixed_field_fails_even_when_the_key_is_the_same() {
        let stamps = BTreeMap::new();
        let mut a = EnchantmentRegistry::new();
        a.update(&ench(0x0001_0064, 300.0, ADD_ATTRIBUTE));
        let mut b = EnchantmentRegistry::new();
        let mut other = ench(0x0001_0064, 300.0, ADD_ATTRIBUTE);
        other.stat_mod.value = 30.0;
        b.update(&other);
        let r = compare(
            &Snapshot::of(&a, &stamps, 0.0),
            &Snapshot::of(&b, &stamps, 0.0),
            0.0,
        );
        assert_eq!(r.changed.len(), 1, "{r:?}");
    }

    #[test]
    fn a_leg_that_sent_nothing_skips_rather_than_passes() {
        let leg = Leg::new(LegKind::Buff);
        let checks = reconcile(&leg);
        assert!(checks.iter().all(|c| !c.ran));
        // And a leg whose checks all merely *skipped* still passes the leg — the
        // run-level gate is what insists all three shapes ran.
        assert!(Run::leg_passed(&leg));
        assert!(!Run::default().passed());
    }

    #[test]
    fn mana_falls_are_summed_not_netted() {
        let mut leg = Leg::new(LegKind::Buff);
        leg.mana = vec![(0.0, 100), (1.0, 80), (2.0, 90), (3.0, 70)];
        // 20 + 20, and the 10 of regeneration in the middle is not subtracted.
        assert_eq!(leg.mana_spent(), 40);
        assert_eq!(leg.mana_span(), Some((100, 70)));
    }

    #[test]
    fn an_entry_that_vanishes_with_no_message_fails_the_expiry_check() {
        let watch = ExpiryWatch {
            key: 0x0001_0064,
            spell: "Strength Self I".into(),
            duration: 30.0,
            crossed_zero_at: 40.0,
            last_seen_at: 41.0,
            samples_after_zero: 3,
            removed_at: None,
            vanished_unbidden: true,
        };
        let run = Run {
            watch: vec![watch],
            ..Run::default()
        };
        let checks = run_checks(&run);
        let c = checks
            .iter()
            .find(|c| c.what.starts_with("a buff whose local bar"))
            .expect("the expiry check");
        assert!(c.ran && !c.pass, "{c:?}");
    }
}

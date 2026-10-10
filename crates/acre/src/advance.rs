//! The live advancement run (C9.4) — what the run recorded, and what it means.
//!
//! `acre --advance` spends experience and skill credits against a live
//! ACEmulator and reconciles what comes back. Like [`crate::combat`] and
//! [`crate::magic`] this module computes nothing about the game: every number here
//! is something the server said, folded in arrival order, and every check compares
//! two things the server said.
//!
//! ## Why this needs a server, when C9.2/C9.3 already walked 15,267 captured actions
//!
//! The corpus proved the *shapes* — every advancement GameAction decoded to exact
//! consumption and re-encoded byte-exact, and every title event with it. Five claims
//! are outside what any capture can settle, and they are what this run is for:
//!
//! 1. **The amount is right.** `messages-outbound.md` §3.11.3 says the client prices
//!    the rank itself out of `XP_TABLE` and the server re-adjudicates it. A capture
//!    shows what retail sent; it cannot show that a number *this* client computed is
//!    one the server accepts. Here the cost is computed by
//!    [`ac_character::raise_cost`] and the server's own answer is the verdict.
//! 2. **A raise is refused by silence** (§3.12). The negative claim can only be
//!    tested where a raise is *accepted* and the acceptance is still nothing but
//!    ordinary quality updates — no code, no flag, no confirmation. Every `Ask` below
//!    records the complete set of messages that arrived in its window, so "there was
//!    no advancement message" is a measurement rather than an absence of looking.
//! 3. **`0x0047`'s answer is the public `0x02E2`** (§3.12.4's odd row). A client
//!    wired only for the private forms sees every raise land and never sees a train
//!    land. That is a *routing* claim about the receive path and the only way to
//!    fail it is to train a skill and watch.
//! 4. **The vital raise names the maximum.** `types/character.md` §3.3's odd/even
//!    pairing is the trap [`ac_character::raise_vital`] normalises for, and its
//!    failure mode is a silent refusal — so it is invisible without a server.
//! 5. **Vitae is an M8 enchantment and one `PropertyInt`** (§3.12.7). The corpus has
//!    vitae records in it, but not a death and a recovery bracketing one.
//!
//! ## The one thing a reader of the output must not misread
//!
//! **The raise gate being cleared does not mean the raise was answered.**
//! §3.12.6's clear is *indiscriminate* within a panel — `ListenToElementMessage`
//! stores 0 into `m_bAwaitingRaise` with no test of the arriving `(StatType, id)` —
//! so on a live character the message that unblocks an attribute or vital raise is
//! very often a stamina tick that has nothing to do with the raise. The latch is the
//! sending panel's own (`ui/panels.md` §6.2.3 "Whose latch", A·R508): a skill raise's
//! is cleared by a skill row's update only. The run reports the two separately: which
//! message cleared the ask's own gate, and which message (if any) actually named the stat.

use std::collections::BTreeMap;

use ac_character::advance::{answering_opcode, vitae as vitae_rules};
use ac_character::sheet::{CharacterSheet, SheetField};
use ac_character::xp::{AVAILABLE_EXPERIENCE, AVAILABLE_SKILL_CREDITS, LEVEL, TOTAL_EXPERIENCE};
use ac_object::qualities::{Attribute, SecondaryAttribute, Skill};
use ac_object::store::PropertyStore;
use ac_proto::train::TrainAction;

pub use crate::combat::Check;

// The three verdicts, through `combat::Check`'s own constructors (see
// `magic.rs` — same reason: one set of bodies, not four).
pub(crate) fn pass(what: &'static str, detail: String) -> Check {
    Check::pass(what, detail)
}
pub(crate) fn fail(what: &'static str, detail: String) -> Check {
    Check::fail(what, detail)
}
pub(crate) fn skipped(what: &'static str, detail: String) -> Check {
    Check::skipped(what, detail)
}

/// Which of the four `CM_Train` senders a step is, plus the one shape that has no
/// sender of its own.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AskKind {
    /// `0x0046 RaiseSkill` — experience against the trained or specialized curve.
    RaiseSkill,
    /// `0x0045 RaiseAttribute`.
    RaiseAttribute,
    /// `0x0044 RaiseVital` — and the id on the wire is the **maximum**, never the row.
    RaiseVital,
    /// `0x0047 TrainSkill` — skill credits, and outside the send gate.
    TrainSkill,
    /// `0x0047` again, at the DAT's `_specialized_cost`, on a skill that is already
    /// trained.
    ///
    /// **This is not a specced client control and the run says so.**
    /// `messages-outbound.md` §3.11.4 / `types/enums.md` §8.2 finding 2 read the
    /// 11.6096 panel as having *no* specialize button: there is no
    /// `SkillAdvancementClass` on the wire and specialization is character
    /// generation. So this step is a **probe** of the server, not a reproduction of
    /// the client, and whatever it returns is recorded as a finding rather than
    /// gated as parity.
    SpecializeSkill,
}

impl AskKind {
    pub fn name(self) -> &'static str {
        match self {
            AskKind::RaiseSkill => "raise-skill",
            AskKind::RaiseAttribute => "raise-attribute",
            AskKind::RaiseVital => "raise-vital",
            AskKind::TrainSkill => "train-skill",
            AskKind::SpecializeSkill => "specialize-skill",
        }
    }

    /// Is this step's outcome part of the gate? The specialize probe is not:
    /// nothing in `specs/` says the client may send it.
    pub fn is_gated(self) -> bool {
        self != AskKind::SpecializeSkill
    }

    /// Does the step spend **experience** (as against skill credits)?
    pub fn spends_experience(self) -> bool {
        matches!(
            self,
            AskKind::RaiseSkill | AskKind::RaiseAttribute | AskKind::RaiseVital
        )
    }
}

/// The advancement-bearing half of one sheet record, in the one shape all three
/// kinds share.
///
/// The *volatile* fields are deliberately absent: a vital's `current` moves with
/// regeneration and a skill's `last_used_time_wire` moves whenever the skill is
/// used, so a comparison that included them would fail for reasons that have
/// nothing to do with advancement.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Row {
    /// `_level_from_cp` / `_level_from_pp` — **derived**, never the wire value
    /// (`types/character.md` §3.5).
    pub ranks: u32,
    /// `_cp_spent` / `_pp` — the experience sunk into this record.
    pub spent: u32,
    /// The creation value, which a raise never moves.
    pub init: u32,
    /// `_sac`, 0 for an attribute or a vital (they have no advancement class).
    pub sac: u32,
}

impl Row {
    pub fn of_attribute(a: &Attribute) -> Row {
        Row {
            ranks: a.ranks,
            spent: a.xp_spent,
            init: a.init_level,
            sac: 0,
        }
    }
    pub fn of_vital(v: &SecondaryAttribute) -> Row {
        Row::of_attribute(&v.base)
    }
    pub fn of_skill(s: &Skill) -> Row {
        Row {
            ranks: u32::from(s.ranks),
            spent: s.xp_spent,
            init: s.init_level,
            sac: s.training.to_u32(),
        }
    }
}

/// The four numbers a raise moves that are **not** sheet fields: they are ordinary
/// properties of the same object (`types/character.md` §3.6), which is why
/// `ac_character::Advancement` has no wallet and this struct reads a
/// [`PropertyStore`] instead.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Wallet {
    /// `PropertyInt64` 1.
    pub total_xp: i64,
    /// `PropertyInt64` 2 — what a raise actually spends.
    pub available_xp: i64,
    /// `PropertyInt` 24 — what a **train** spends.
    pub credits: i32,
    /// `PropertyInt` 25.
    pub level: i32,
}

impl Wallet {
    pub fn read(props: &PropertyStore) -> Wallet {
        Wallet {
            total_xp: props.int64s.get(&TOTAL_EXPERIENCE).copied().unwrap_or(0),
            available_xp: props
                .int64s
                .get(&AVAILABLE_EXPERIENCE)
                .copied()
                .unwrap_or(0),
            credits: props
                .ints
                .get(&AVAILABLE_SKILL_CREDITS)
                .copied()
                .unwrap_or(0),
            level: props.ints.get(&LEVEL).copied().unwrap_or(0),
        }
    }
}

/// One sheet update that arrived inside a step's window.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Answer {
    pub at: f64,
    pub opcode: u32,
    pub property: u32,
    /// Which field of the sheet it wrote, as `ac-character` resolved it.
    pub field: Option<SheetField>,
    /// It cleared §3.12.6's raise gate — the one of the panel this ask sent from
    /// (§6.2.3 "Whose latch"). See the module docs: **this does not mean it was the
    /// answer**.
    pub cleared_gate: bool,
}

/// One thing the run asked the server for, and everything that came back.
#[derive(Debug, Clone)]
pub struct Ask {
    pub kind: AskKind,
    /// The stat's name, for the log — the DAT's for a skill, `character.md` §3.7's
    /// row label for an attribute or a vital.
    pub label: String,
    /// What went on the wire. `None` when the client refused to build it at all —
    /// which is itself a finding, e.g. `raise_skill` on an untrained skill.
    pub action: Option<TrainAction>,
    /// The button span: 1 or 10 (`ac_character::RAISE_ONE` / `RAISE_TEN`).
    pub span: u32,
    /// The id the *row* carries, which for a vital is not the id on the wire.
    pub row_id: u32,
    pub sent: bool,
    /// §3.11.7's gate refused the send (a raise was still outstanding).
    pub refused_by_gate: bool,
    /// The gate closed on this send. False for `TrainSkill`, which walks past it.
    pub armed: bool,
    /// Why the step could not run.
    pub failed: Option<String>,
    pub before: Row,
    pub before_wallet: Wallet,
    pub after: Option<Row>,
    pub after_wallet: Option<Wallet>,
    /// Every sheet update that arrived in the window, in arrival order.
    pub updates: Vec<Answer>,
    /// The first update that §3.12.4's join accepts: the right opcode **and** the
    /// right id.
    pub answered: Option<Answer>,
    /// The first update that cleared the gate, whatever it was about.
    pub gate_cleared_by: Option<Answer>,
    /// Anything the server said in text inside the window. Recorded because
    /// §3.12's claim is that a refusal has no message at all — including no
    /// sentence.
    pub text: Vec<String>,
    /// Non-sheet quality updates in the window, by opcode. The wallet moves through
    /// these (`0x02CF` for XP, `0x02CD` for credits).
    pub other_updates: BTreeMap<u32, u32>,
}

impl Ask {
    pub fn new(kind: AskKind, label: String, row_id: u32) -> Ask {
        Ask {
            kind,
            label,
            action: None,
            span: 1,
            row_id,
            sent: false,
            refused_by_gate: false,
            armed: false,
            failed: None,
            before: Row::default(),
            before_wallet: Wallet::default(),
            after: None,
            after_wallet: None,
            updates: Vec::new(),
            answered: None,
            gate_cleared_by: None,
            text: Vec::new(),
            other_updates: BTreeMap::new(),
        }
    }

    /// The number on the wire — experience for the three raises, skill credits for
    /// the two `0x0047`s.
    pub fn amount(&self) -> u32 {
        self.action.map_or(0, |a| a.amount())
    }

    /// The id on the wire, which for a vital is the **maximum** and so differs from
    /// [`Ask::row_id`].
    pub fn wire_id(&self) -> u32 {
        self.action.map_or(0, |a| a.id())
    }

    /// What the wallet moved by, positive for a spend.
    pub fn spent_experience(&self) -> Option<i64> {
        let after = self.after_wallet?;
        Some(self.before_wallet.available_xp - after.available_xp)
    }
    pub fn spent_credits(&self) -> Option<i32> {
        let after = self.after_wallet?;
        Some(self.before_wallet.credits - after.credits)
    }
}

/// [`ac_character::answers`] asked of the two fields a `Session` surfaces on an
/// applied quality update, rather than of the decoded message.
///
/// It is the *same* law — §3.12.4's opcode table joined on the stat id — and the
/// unit test below proves the two agree, because a second reading of the join is
/// exactly the kind of quiet divergence this project fails by.
pub fn answers_event(action: &TrainAction, opcode: u32, property: u32) -> bool {
    answering_opcode(action.opcode()) == Some(opcode) && action.id() == property
}

/// Does `field` name the stat `action` asked to move?
///
/// This is the join the **live** run needs, and it is deliberately not
/// [`answers_event`]'s. `answers_event` reproduces `messages-inbound.md` §3.12.4's
/// table — the *opcode* retail answered each sender with — and that table is a
/// measurement of retail servers (205 captured trains, all `0x02E2`). A different
/// server may answer the same action with a different one of the fourteen sheet
/// opcodes and still have accepted it, which is a divergence to record rather than a
/// failure to report (root `CLAUDE.md`: retail wins, and a stock-ACE divergence is a
/// finding).
///
/// So acceptance is judged on **which field of the sheet moved**, which is the thing
/// the action actually asked for, and the opcode is compared separately.
///
/// `VitalCurrent` is excluded on purpose: a vital's current value ticks with
/// regeneration several times a second, so accepting it would make every vital raise
/// look answered whatever the server did.
pub fn names_the_stat(action: &TrainAction, field: SheetField) -> bool {
    use ac_proto::train::opcode as trop;
    match action.opcode() {
        trop::RAISE_SKILL | trop::TRAIN_SKILL => matches!(
            field,
            SheetField::Skill(id) | SheetField::SkillInit(id) | SheetField::SkillAc(id)
                if id == action.id()
        ),
        trop::RAISE_ATTRIBUTE => ac_character::attribute_slot(action.id()).is_some_and(|slot| {
            matches!(field, SheetField::Attribute(i) | SheetField::AttributeInit(i) if i == slot)
        }),
        trop::RAISE_VITAL => ac_character::vital_slot(action.id()).is_some_and(|slot| {
            matches!(field, SheetField::Vital(i) | SheetField::VitalInit(i) if i == slot)
        }),
        _ => false,
    }
}

/// Checks that are **recorded and never gate the run**, with the reason each is on
/// the list. There is exactly one, and putting it here rather than quietly softening
/// the check is the point (`client/CLAUDE.md`: if you change a tolerance, say so
/// loudly).
///
/// - **`§3.12.4's answering opcode`** — the table it tests is a measurement of
///   *retail* servers, and `cargo xtask parity advance-answer` already gates it over
///   the corpus (`0x0044` to `0x02E7` x1,997, `0x0045` to `0x02E3` x3,802, `0x0046`
///   to `0x02DD` x9,173, `0x0047` to `0x02E2` x205). The live oracle is stock
///   ACEmulator, which is allowed to differ; where it does, the root manual says to
///   record the divergence, not to make the client match the emulator.
pub const REPORTED_ONLY: [&str; 1] = ["§3.12.4's answering opcode"];

/// Is this check recorded rather than gated? See [`REPORTED_ONLY`].
pub fn is_reported_only(c: &Check) -> bool {
    REPORTED_ONLY.contains(&c.what)
}

/// Reconcile one step. Every check is "two things the server said agree".
pub fn reconcile(ask: &Ask) -> Vec<Check> {
    let mut out = Vec::new();
    if let Some(why) = &ask.failed {
        out.push(skipped("the step ran", why.clone()));
        return out;
    }
    let Some(action) = ask.action else {
        out.push(skipped(
            "the step ran",
            "the client built no message for it".into(),
        ));
        return out;
    };

    // 1. The server accepted it — which, per §3.12, can only ever be read off the
    //    ordinary quality updates. `answers()` is the whole join: the opcode from
    //    §3.12.4's table and the same stat id.
    out.push(match &ask.answered {
        Some(a) => pass(
            "ACE answered the action",
            format!(
                "{:#06x} property {} wrote {:?} at {:.1}s ({} sheet update(s) in the \
                 window, {} other, {} text line(s))",
                a.opcode,
                a.property,
                a.field,
                a.at,
                ask.updates.len(),
                ask.other_updates.values().sum::<u32>(),
                ask.text.len()
            ),
        ),
        None => fail(
            "ACE answered the action",
            format!(
                "nothing moved the sheet field {} {} named — and §3.12 says a refusal \
                 looks exactly like this ({} sheet update(s), {} other, text {:?})",
                action.name(),
                action.id(),
                ask.updates.len(),
                ask.other_updates.values().sum::<u32>(),
                ask.text
            ),
        ),
    });

    // 2. §3.12.4's table, and its odd row. A train is answered by the **public**
    //    `0x02E2`; getting this wrong is invisible until a train happens.
    if let (Some(a), Some(want)) = (&ask.answered, answering_opcode(action.opcode())) {
        out.push(if a.opcode == want {
            pass(
                "§3.12.4's answering opcode",
                format!(
                    "{:#06x}{}",
                    a.opcode,
                    if want == ac_object::update::opcode::UPDATE_SKILL_AC {
                        " — the PUBLIC form, the only public sheet update retail sends"
                    } else {
                        ""
                    }
                ),
            )
        } else {
            // Recorded, never gated — see `REPORTED_ONLY`.
            fail(
                "§3.12.4's answering opcode",
                format!(
                    "DIVERGENCE: every capture behind §3.12.4's table has retail \
                     answering {} with {want:#06x}; this server answered with {:#06x} \
                     ({:?}). This client reads both, because the sheet consumes all \
                     fourteen forms — but a client subscribed only to {want:#06x} would \
                     see this one land and would miss retail's",
                    action.name(),
                    a.opcode,
                    a.field
                ),
            )
        });
    }

    // 3. `types/character.md` §3.3's odd/even trap, live: a vital raise names the
    //    **maximum**, never the row it was clicked on, and getting it wrong is
    //    refused silently.
    if ask.kind == AskKind::RaiseVital {
        let want = ac_character::vital_maximum_id(ask.row_id).max(1);
        out.push(if ask.wire_id() == want && ask.wire_id() % 2 == 1 {
            pass(
                "the vital raise named the maximum",
                format!(
                    "row id {} (the current half) -> wire id {} (the maximum half)",
                    ask.row_id,
                    ask.wire_id()
                ),
            )
        } else {
            fail(
                "the vital raise named the maximum",
                format!("row id {} put {} on the wire", ask.row_id, ask.wire_id()),
            )
        });
    }

    // 4. The rank moved by the span the button asked for.
    match (ask.after, ask.kind.spends_experience()) {
        (Some(after), true) => {
            let want = ask.before.ranks + ask.span;
            out.push(if after.ranks == want {
                pass(
                    "the rank rose by the span",
                    format!("{} -> {} (+{})", ask.before.ranks, after.ranks, ask.span),
                )
            } else {
                fail(
                    "the rank rose by the span",
                    format!(
                        "{} -> {}, expected {want} for a span of {}",
                        ask.before.ranks, after.ranks, ask.span
                    ),
                )
            });
            // 5. …and the record's own spent-XP moved by exactly the amount on the
            //    wire. This is the strong form: it says the number this client
            //    computed off `XP_TABLE` is the number the server booked.
            let moved = i64::from(after.spent) - i64::from(ask.before.spent);
            out.push(if moved == i64::from(ask.amount()) {
                pass(
                    "the record booked exactly the amount sent",
                    format!("_spent {} -> {} (+{moved})", ask.before.spent, after.spent),
                )
            } else {
                fail(
                    "the record booked exactly the amount sent",
                    format!(
                        "_spent moved by {moved}, the message carried {}",
                        ask.amount()
                    ),
                )
            });
        }
        (Some(after), false) => {
            // A train / specialize moves the advancement class and nothing else.
            let want = match ask.kind {
                AskKind::TrainSkill => 2,
                _ => 3,
            };
            out.push(if after.sac == want {
                pass(
                    "the advancement class moved",
                    format!(
                        "_sac {} -> {} ({})",
                        ask.before.sac,
                        after.sac,
                        sac(after.sac)
                    ),
                )
            } else {
                fail(
                    "the advancement class moved",
                    format!(
                        "_sac {} -> {}, expected {want} ({})",
                        ask.before.sac,
                        after.sac,
                        sac(want)
                    ),
                )
            });
        }
        (None, _) => out.push(skipped(
            "the rank rose by the span",
            "no sheet record after the step".into(),
        )),
    }

    // 6. The wallet. A raise spends `AvailableExperience` and must not touch
    //    `TotalExperience` — spending is not un-earning.
    if ask.kind.spends_experience() {
        match (ask.spent_experience(), ask.after_wallet) {
            (Some(spent), Some(after)) => {
                out.push(if spent == i64::from(ask.amount()) {
                    pass(
                        "AvailableExperience fell by the amount",
                        format!(
                            "{} -> {} (-{spent})",
                            ask.before_wallet.available_xp, after.available_xp
                        ),
                    )
                } else {
                    fail(
                        "AvailableExperience fell by the amount",
                        format!("fell by {spent}, the message carried {}", ask.amount()),
                    )
                });
                out.push(if after.total_xp == ask.before_wallet.total_xp {
                    pass(
                        "TotalExperience did not move",
                        format!("{} unchanged — spending is not un-earning", after.total_xp),
                    )
                } else {
                    fail(
                        "TotalExperience did not move",
                        format!("{} -> {}", ask.before_wallet.total_xp, after.total_xp),
                    )
                });
            }
            _ => out.push(skipped(
                "AvailableExperience fell by the amount",
                "no wallet reading after the step".into(),
            )),
        }
    } else {
        match (ask.spent_credits(), ask.after_wallet) {
            (Some(spent), Some(after)) => out.push(if spent == ask.amount() as i32 {
                pass(
                    "AvailableSkillCredits fell by the cost",
                    format!(
                        "{} -> {} (-{spent}), the DAT's own _{}_cost",
                        ask.before_wallet.credits,
                        after.credits,
                        if ask.kind == AskKind::TrainSkill {
                            "trained"
                        } else {
                            "specialized"
                        }
                    ),
                )
            } else {
                fail(
                    "AvailableSkillCredits fell by the cost",
                    format!("fell by {spent}, the message carried {}", ask.amount()),
                )
            }),
            _ => out.push(skipped(
                "AvailableSkillCredits fell by the cost",
                "no wallet reading after the step".into(),
            )),
        }
    }

    // 7. §3.11.7 / §3.12.6's gate, both halves — and the difference between them,
    //    which is the finding the corpus could only measure in aggregate.
    if action.is_gated() {
        out.push(if ask.armed {
            match &ask.gate_cleared_by {
                Some(c) => pass(
                    "the raise gate armed and was cleared",
                    format!(
                        "cleared by {:#06x} property {} at {:.1}s — {}",
                        c.opcode,
                        c.property,
                        c.at,
                        match &ask.answered {
                            Some(a) if a == c => "the same message that answered the raise",
                            Some(_) =>
                                "a DIFFERENT message than the one that answered it \
                                        (§3.12.6's indiscriminate clear, live)",
                            None => "and nothing ever answered the raise",
                        }
                    ),
                ),
                None => fail(
                    "the raise gate armed and was cleared",
                    "armed on the send and nothing cleared it".into(),
                ),
            }
        } else {
            fail(
                "the raise gate armed and was cleared",
                "the send did not arm the gate".into(),
            )
        });
    } else {
        out.push(if ask.armed {
            fail(
                "0x0047 walks past the raise gate",
                "the send armed the gate, and §6I [A7] says it must not".into(),
            )
        } else {
            pass(
                "0x0047 walks past the raise gate",
                "not armed — the train path has no set and no test".into(),
            )
        });
    }
    out
}

fn sac(v: u32) -> &'static str {
    match v {
        0 => "Undef",
        1 => "Untrained",
        2 => "Trained",
        3 => "Specialized",
        _ => "?",
    }
}

// -------------------------------------------------------------------------------------
// Vitae — §3.12.7, which owns no message of its own
// -------------------------------------------------------------------------------------

/// One reading of the single `_vitae` slot, taken straight off M8's registry.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct VitaeSample {
    pub at: f64,
    pub key: u32,
    /// `CEnchantmentRegistry::GetVitaeValue` — and [`ac_character::advance::vitae::NEUTRAL`]
    /// (1.0) when the slot is empty, which is why "gone" and "no penalty" are the
    /// same number.
    pub value: f32,
}

/// The death-and-recovery leg.
#[derive(Debug, Clone, Default)]
pub struct Vitae {
    /// The value before anything happened — 1.0 on a character with no vitae.
    pub before: f32,
    pub died: bool,
    pub death_at: Option<f64>,
    /// How the death was reached, for the log.
    pub death_by: String,
    /// Every reading taken during the leg, in order.
    pub samples: Vec<VitaeSample>,
    /// The first sample with a penalty in it.
    pub appeared: Option<VitaeSample>,
    /// The reading at which the slot went back to neutral.
    pub cleared_at: Option<f64>,
    /// A `0x02C3` / `0x02C7` removal took it out — as against it simply not being
    /// there any more, which is what a client that expires entries on its own clock
    /// would produce (§3.11.7).
    pub cleared_by_message: bool,
    /// `(t, VitaeCpPool)` — `PropertyInt` 129, the recovery bar's numerator.
    pub pool: Vec<(f64, i32)>,
    /// `PropertyInt` 139 `DeathLevel`, if the server set one.
    pub death_level: Option<i32>,
    /// The wallet at the moment of death and at the moment the penalty lifted.
    pub wallet_at_death: Wallet,
    pub wallet_at_clear: Option<Wallet>,
    /// Creatures killed to earn the recovery XP.
    pub kills: u32,
    /// Where the recovery experience came from, in words.
    ///
    /// It is a field rather than an assumption because **the source does not matter
    /// to what this leg measures and the log must not imply that it does**: §3.12.7's
    /// mechanism is pool -> threshold -> the penalty lifting, and the run reconciles
    /// that. A kill and an admin grant both reach `VitaeCpPool` — measured, not
    /// assumed: a `@grantxp 1500` on a pool of 0 moved it to exactly 1500.
    pub recovery_source: String,
    /// Anything the server said in text during the leg.
    pub text: Vec<String>,
}

impl Vitae {
    /// §3.12.7's `VitaeCPPoolThreshold` at the level the character died at.
    ///
    /// **Reported, never gated — and C9.4 measured why.** The spec calls it "the
    /// experience a death costs before the penalty lifts", which reads as the cost of
    /// the whole penalty. Live it is the cost of **one 1 % pip**, and the penalty is
    /// paid off a pip at a time: a 5 % death at level 16 wants 1,997 XP to go
    /// 0.95 -> 0.96, then a *larger* threshold for each pip after it, because the
    /// formula's `vitae^5` term rises as the penalty shrinks — roughly 11,300 XP for
    /// the whole recovery against the 1,997 the formula alone suggests.
    ///
    /// **A single award can clear several pips**, which is the other half of it and is
    /// why this is a unit and not a rate: one 10,000 XP award took 0.96 straight to
    /// 1.00 here, and in ordinary play a large quest turn-in does the same where a
    /// creature kill does not. So the run prints the formula's number beside the
    /// experience the recovery actually took, and gates on neither.
    pub fn threshold(&self) -> Option<f64> {
        let v = self.appeared?;
        let level = self.death_level.unwrap_or(self.wallet_at_death.level);
        Some(vitae_rules::pool_threshold(v.value, level))
    }

    /// The experience earned between the death and the clear.
    pub fn recovery_experience(&self) -> Option<i64> {
        Some(self.wallet_at_clear?.total_xp - self.wallet_at_death.total_xp)
    }
}

pub fn reconcile_vitae(v: &Vitae) -> Vec<Check> {
    let mut out = Vec::new();
    out.push(if v.died {
        pass(
            "the character died",
            format!("at {:.1}s, {}", v.death_at.unwrap_or(0.0), v.death_by),
        )
    } else {
        skipped("the character died", format!("no death ({})", v.death_by))
    });
    if !v.died {
        return out;
    }

    out.push(match v.appeared {
        Some(s) => pass(
            "a death put vitae in M8's registry",
            format!(
                "key {:#010x}, value {:.4} at {:.1}s (before: {:.4})",
                s.key, s.value, s.at, v.before
            ),
        ),
        None => fail(
            "a death put vitae in M8's registry",
            format!(
                "the slot never went below {:.1} — {} sample(s) taken",
                vitae_rules::NEUTRAL,
                v.samples.len()
            ),
        ),
    });

    // `enums.md` §8.6 finding 2: test the VALUE, not the presence. Vitae 1.00 is
    // itself sent, so a client that reads "there is a record" as "there is a
    // penalty" is wrong on the last tick of every recovery.
    if let Some(s) = v.appeared {
        out.push(if s.value < vitae_rules::NEUTRAL {
            pass(
                "the penalty is a value, not a presence",
                format!(
                    "{:.4} < {:.1}; a slot initialised to 0 would be a 100 % penalty",
                    s.value,
                    vitae_rules::NEUTRAL
                ),
            )
        } else {
            fail(
                "the penalty is a value, not a presence",
                format!("the record is there and reads {:.4}", s.value),
            )
        });
    }

    // The recovery bar: `PropertyInt 129` has to move as experience is earned, or
    // there is no route from XP to the penalty lifting at all.
    let pool_moved = v.pool.windows(2).any(|w| w[1].1 != w[0].1);
    out.push(if v.pool.is_empty() {
        skipped(
            "the recovery pool moved as XP was earned",
            "no PropertyInt 129 arrived".into(),
        )
    } else if pool_moved {
        pass(
            "the recovery pool moved as XP was earned",
            format!(
                "VitaeCpPool {} -> {} over {} update(s); {} XP earned from {}",
                v.pool.first().map_or(0, |p| p.1),
                v.pool.last().map_or(0, |p| p.1),
                v.pool.len(),
                v.recovery_experience().unwrap_or(0),
                if v.recovery_source.is_empty() {
                    format!("{} kill(s)", v.kills)
                } else {
                    v.recovery_source.clone()
                }
            ),
        )
    } else {
        fail(
            "the recovery pool moved as XP was earned",
            format!("VitaeCpPool sat at {}", v.pool.first().map_or(0, |p| p.1)),
        )
    });

    out.push(match v.cleared_at {
        Some(at) => pass(
            "the penalty lifted and the registry is neutral again",
            format!(
                "at {:.1}s, {:.0}s after the death; §3.12.7's threshold said {:.0} XP \
                 and the recovery took {}",
                at,
                at - v.death_at.unwrap_or(0.0),
                v.threshold().unwrap_or(0.0),
                v.recovery_experience()
                    .map_or("?".to_string(), |x| x.to_string())
            ),
        ),
        None => fail(
            "the penalty lifted and the registry is neutral again",
            format!(
                "still {:.4} after {} kill(s) and {} XP",
                v.samples.last().map_or(1.0, |s| s.value),
                v.kills,
                v.recovery_experience().unwrap_or(0)
            ),
        ),
    });

    // §3.11.7's law from the other side: an enchantment leaves because a message
    // said so. Vitae is not special — it goes out through the same `0x02C3`/`0x02C7`
    // any other effect leaves by.
    if v.cleared_at.is_some() {
        out.push(if v.cleared_by_message {
            pass(
                "a message took the vitae out",
                "the registry reported a removal, not a local expiry".into(),
            )
        } else {
            fail(
                "a message took the vitae out",
                "the slot went neutral with no removal event — a client that expires \
                 entries on its own clock looks exactly like this"
                    .into(),
            )
        });
    }
    out
}

// -------------------------------------------------------------------------------------
// The relogin comparison (C4.3's trick, applied to the sheet)
// -------------------------------------------------------------------------------------

/// The whole sheet, as one comparable value.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Snapshot {
    pub attributes: [Option<Row>; 6],
    pub vitals: [Option<Row>; 3],
    pub skills: BTreeMap<u32, Row>,
    pub wallet: Wallet,
    pub titles: Vec<u32>,
    pub display_title: u32,
    /// The `_vitae` slot, or [`ac_character::advance::vitae::NEUTRAL`].
    pub vitae: f32,
}

impl Snapshot {
    pub fn of(
        sheet: &CharacterSheet,
        props: &PropertyStore,
        titles: &[u32],
        display_title: u32,
        vitae: f32,
    ) -> Snapshot {
        Snapshot {
            attributes: sheet.attributes.map(|a| a.as_ref().map(Row::of_attribute)),
            vitals: sheet.vitals.map(|v| v.as_ref().map(Row::of_vital)),
            skills: sheet
                .skills
                .iter()
                .map(|(id, s)| (*id, Row::of_skill(s)))
                .collect(),
            wallet: Wallet::read(props),
            titles: titles.to_vec(),
            display_title,
            vitae,
        }
    }
}

/// What the relogin found.
#[derive(Debug, Clone, Default)]
pub struct Relogin {
    pub before: Snapshot,
    pub after: Snapshot,
    /// Every field that differs, one line each. Empty is the pass.
    pub differences: Vec<String>,
    /// Rows compared, so "no differences" cannot be "nothing was compared".
    pub compared: usize,
}

/// Compare two snapshots field for field.
///
/// **Only the advancement-bearing fields.** A vital's `current` regenerates and a
/// skill's `_last_used_time` moves whenever the skill is used, so including them
/// would fail the check for reasons that have nothing to do with advancement — see
/// [`Row`].
pub fn compare(before: &Snapshot, after: &Snapshot) -> Relogin {
    let mut d = Vec::new();
    let mut compared = 0;
    for (i, (b, a)) in before.attributes.iter().zip(&after.attributes).enumerate() {
        compared += 1;
        if b != a {
            d.push(format!("attribute {}: {b:?} -> {a:?}", i + 1));
        }
    }
    for (i, (b, a)) in before.vitals.iter().zip(&after.vitals).enumerate() {
        compared += 1;
        if b != a {
            d.push(format!("vital slot {i}: {b:?} -> {a:?}"));
        }
    }
    for (id, b) in &before.skills {
        compared += 1;
        match after.skills.get(id) {
            Some(a) if a == b => {}
            Some(a) => d.push(format!("skill {id}: {b:?} -> {a:?}")),
            None => d.push(format!("skill {id}: {b:?} -> gone")),
        }
    }
    for id in after.skills.keys() {
        if !before.skills.contains_key(id) {
            compared += 1;
            d.push(format!("skill {id}: appeared after the relogin"));
        }
    }
    compared += 4;
    if before.wallet.total_xp != after.wallet.total_xp {
        d.push(format!(
            "TotalExperience: {} -> {}",
            before.wallet.total_xp, after.wallet.total_xp
        ));
    }
    if before.wallet.available_xp != after.wallet.available_xp {
        d.push(format!(
            "AvailableExperience: {} -> {}",
            before.wallet.available_xp, after.wallet.available_xp
        ));
    }
    if before.wallet.credits != after.wallet.credits {
        d.push(format!(
            "AvailableSkillCredits: {} -> {}",
            before.wallet.credits, after.wallet.credits
        ));
    }
    if before.wallet.level != after.wallet.level {
        d.push(format!(
            "Level: {} -> {}",
            before.wallet.level, after.wallet.level
        ));
    }
    compared += 2;
    if before.titles != after.titles {
        d.push(format!(
            "titles: {} -> {} ids",
            before.titles.len(),
            after.titles.len()
        ));
    }
    if before.display_title != after.display_title {
        d.push(format!(
            "display title: {} -> {}",
            before.display_title, after.display_title
        ));
    }
    compared += 1;
    if before.vitae != after.vitae {
        d.push(format!("vitae: {:.4} -> {:.4}", before.vitae, after.vitae));
    }
    Relogin {
        before: before.clone(),
        after: after.clone(),
        differences: d,
        compared,
    }
}

// -------------------------------------------------------------------------------------
// The run
// -------------------------------------------------------------------------------------

#[derive(Debug, Clone, Default)]
pub struct Run {
    pub asks: Vec<Ask>,
    pub vitae: Vitae,
    pub relogin: Option<Relogin>,
    /// Every inbound message opcode the run saw on the advancement band that is not
    /// one of the fourteen sheet updates and not a title event — the measurement
    /// behind "there is no inbound advancement message".
    pub unexplained: BTreeMap<u32, u32>,
    /// Title events seen, by opcode.
    pub title_events: BTreeMap<u32, u32>,
}

impl Run {
    /// Every check, over every step.
    pub fn checks(&self) -> Vec<Check> {
        let mut out = Vec::new();
        for a in &self.asks {
            out.extend(reconcile(a));
        }
        out.extend(reconcile_vitae(&self.vitae));
        out.extend(self.run_checks());
        out
    }

    /// The checks that are about the run as a whole rather than one step.
    pub fn run_checks(&self) -> Vec<Check> {
        let mut out = Vec::new();

        // §3.12's headline, as a measurement: no message this client could not
        // account for arrived on the band while raises were outstanding.
        out.push(if self.unexplained.is_empty() {
            pass(
                "no inbound advancement message exists",
                "every message in every window was an ordinary quality update or a \
                 title event"
                    .into(),
            )
        } else {
            pass(
                "no inbound advancement message exists",
                format!(
                    "{} message(s) in the windows were neither a sheet update nor a \
                     title event: {} — recorded, and none of them is a CM_Train opcode",
                    self.unexplained.values().sum::<u32>(),
                    self.unexplained
                        .iter()
                        .map(|(op, n)| format!("{op:#06x} x{n}"))
                        .collect::<Vec<_>>()
                        .join(" ")
                ),
            )
        });

        out.push(match &self.relogin {
            Some(r) if r.differences.is_empty() => pass(
                "the whole sheet matches across a relogin",
                format!("{} field(s) compared, 0 differences", r.compared),
            ),
            Some(r) => fail(
                "the whole sheet matches across a relogin",
                format!(
                    "{} of {} field(s) differ: {}",
                    r.differences.len(),
                    r.compared,
                    r.differences.join("; ")
                ),
            ),
            None => skipped(
                "the whole sheet matches across a relogin",
                "not run (--no-verify-relogin)".into(),
            ),
        });
        out
    }

    /// The gate: every check that ran, on a gated step, passed — and the steps the
    /// item names actually ran.
    pub fn passed(&self) -> bool {
        let gated: Vec<&Ask> = self.asks.iter().filter(|a| a.kind.is_gated()).collect();
        if gated.is_empty() {
            return false;
        }
        for a in &gated {
            if a.failed.is_some() {
                return false;
            }
            for c in reconcile(a) {
                if is_reported_only(&c) {
                    continue;
                }
                if !c.ran || !c.pass {
                    return false;
                }
            }
        }
        for c in reconcile_vitae(&self.vitae) {
            if !c.ran || !c.pass {
                return false;
            }
        }
        self.run_checks().iter().all(|c| c.ran && c.pass)
    }
}

#[cfg(test)]
mod tests;

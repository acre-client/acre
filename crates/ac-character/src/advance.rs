//! Advancement — `messages-outbound.md` §3.11 (the four raise/train actions) and
//! `messages-inbound.md` §3.12 (what comes back, which is almost nothing).
//!
//! This module is the **reflect** half of the sheet: [`crate::sheet`] holds what the
//! character *is*, and this holds what the client may *ask for* and how it learns the
//! answer. Like the rest of `ac-character` it adds no decode — the four actions are
//! [`ac_proto::train`]'s and the two title messages are [`ac_proto::titles`]'.
//!
//! ## The one thing a re-implementation must be told plainly
//!
//! > **There is no inbound advancement message, and a raise is refused by silence.**
//!
//! `CM_Train` has a send half and no receive half: walking every case of
//! `ProcessNetBlobData`'s switch in both builds reaches none of its five bodies
//! (§3.12). A raise is confirmed by the ordinary `types/updates.md` quality updates
//! and by **nothing else**, and there is no message — no code, no flag, no text the
//! client parses meaning from — that says a raise was refused. So:
//!
//! - **Never compute the outcome.** The raised rank, the new maximum, the spent XP and
//!   the spent credits all arrive as M5 property updates; this crate subtracts nothing
//!   and predicts nothing. [`XpBlock`](crate::XpBlock) reads the wallet out of the
//!   object's own `PropertyStore` *after* the server moved it, which is why
//!   [`Advancement`] cannot reach a `PropertyStore` at all — the type system carries
//!   the rule.
//! - **Never wait for a positive answer.** A client that blocks until a raise is
//!   confirmed blocks forever on a refusal. [`RaiseGate`] reproduces retail's gate,
//!   including a deadline, because §3.12.5's advice is exactly this: gate with a
//!   timeout, or do not gate at all — never gate on an answer that may not come.
//!
//! ## …and the one thing that *is* client-side arithmetic, because the wire demands it
//!
//! `amount` is **not** a rank count. §3.11.3: the client prices the rank itself, out of
//! `XP_TABLE`, and puts the number of experience points on the wire; the server then
//! re-adjudicates it. There is no way to send a legal raise without computing that
//! number, so [`raise_cost`] exists and is the *only* advancement arithmetic here. It
//! is deliberately not wired to anything that can refuse to send:
//!
//! - **Affordability gates the BUTTON, not the SEND** (§3.11.6's finding). The footer
//!   repaint reads `PropertyInt 24 AvailableSkillCredits` or `PropertyInt64 2
//!   AvailableExperience` and enables or disables the control;
//!   `Raise{,10}Selection` re-call the cost getter and hand the number straight to the
//!   sender without looking at either wallet. So [`raise_button_enabled`] is a *paint*
//!   query and the four constructors never call it. A client that simply sends what
//!   the player clicked is protocol-correct.
//! - The corpus agrees the pricing is right: read back against `XP_TABLE`'s curves,
//!   **100 %** of the 2,061 captured vital raises and **100 %** of the 3,809 attribute
//!   raises are an exact curve difference, with spans bimodal at 1 and 10 — the ×1 and
//!   ×10 buttons, visible in the numbers. `RaiseSkill` matches at 91.9 %, and the
//!   residue is expected: a skill whose `_pp` was moved by a quest or emote award sits
//!   *between* two curve entries, so its real cost is not a difference of two entries.
//!
//! ## What each raise gets answered by (§3.12.4)
//!
//! | Raise | The answer | Note |
//! |---|---|---|
//! | `0x0044 RaiseVital` | `0x02E7 PrivateUpdateAttribute2nd` | the whole record |
//! | `0x0045 RaiseAttribute` | `0x02E3 PrivateUpdateAttribute` | the whole record |
//! | `0x0046 RaiseSkill` | `0x02DD PrivateUpdateSkill` | the whole record |
//! | `0x0047 TrainSkill` | **`0x02E2 UpdateSkillAC` — PUBLIC** | a different shape |
//!
//! The last row is the trap, and it is [`answering_opcode`]'s reason to exist:
//! `0x02E2` is the **only public** sheet update retail ever sends, and it carries an
//! extra `u32 object_id` before the property id. A client that subscribes only to the
//! private forms — the reasonable reading of 9.1 — sees every raise land and **never
//! sees a train land**.
//!
//! Verified by `cargo xtask parity advance-action` + `advance-answer`.

use ac_dat::charsheet::{ExperienceTable, SkillTable};
use ac_object::enums::{SkillAdvancementClass, StatType};
use ac_object::qualities::Enchantment;
use ac_object::update::{opcode, QualityUpdate};
use ac_proto::titles::{TitleAction, TitleEvent};
use ac_proto::train::{opcode as trop, TrainAction};

use crate::sheet::{vital_is_maximum, CharacterSheet, SheetField};
use crate::xp::AVAILABLE_SKILL_CREDITS;

/// The two button spans §3.11.3 reads straight off the wire: the Raise button is one
/// rank and the Raise-10 button is ten, in **one message**. There is no repeat count,
/// no second opcode and no second sender — the ×10 button is a second *call site*.
pub const RAISE_ONE: u32 = 1;
pub const RAISE_TEN: u32 = 10;

// --- §3.11.3: the price of the next rank ---------------------------------------------

/// Which of `XP_TABLE`'s four cost curves a raise is priced against.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Curve {
    /// `0x0045`'s — `_attribute_table`.
    Attribute,
    /// `0x0044`'s — `_attribute2nd_table`.
    Vital,
    /// `0x0046`'s, when the skill's own `_sac` is `2 Trained`.
    TrainedSkill,
    /// `0x0046`'s, when it is `3 Specialized`.
    SpecializedSkill,
}

impl Curve {
    /// The curve a skill is priced against — **chosen by the skill's own `_sac`**.
    /// `None` for `Undef` and `Untrained`: `enums.md` §8.2 is explicit that only two
    /// of the four advancement classes have an XP curve at all, and everything else
    /// falls out of both `ExperienceSystem` converters returning rank 0 and cost
    /// `0xFFFFFFFF`. An untrained skill has no next rank to buy — it has a *train*.
    pub fn for_skill(sac: SkillAdvancementClass) -> Option<Curve> {
        match sac {
            SkillAdvancementClass::Trained => Some(Curve::TrainedSkill),
            SkillAdvancementClass::Specialized => Some(Curve::SpecializedSkill),
            _ => None,
        }
    }

    /// `XP_TABLE`'s per-kind maximum rank — `GetMaxAttributeLevel` and its three
    /// siblings, the max-level words at the head of the record.
    pub fn max_rank(self, xp: &ExperienceTable) -> u32 {
        match self {
            Curve::Attribute => xp.max_attribute,
            Curve::Vital => xp.max_attribute_2nd,
            Curve::TrainedSkill => xp.max_trained,
            Curve::SpecializedSkill => xp.max_specialized,
        }
    }

    /// `ExperienceSystem::ExperienceTo*Level` — the experience the curve requires to
    /// *be* rank `n`. `None` past the curve's end.
    pub fn experience_for_rank(self, xp: &ExperienceTable, rank: u32) -> Option<u32> {
        let table = match self {
            Curve::Attribute => &xp.attribute,
            Curve::Vital => &xp.attribute_2nd,
            Curve::TrainedSkill => &xp.trained,
            Curve::SpecializedSkill => &xp.specialized,
        };
        table.get(rank as usize).copied()
    }
}

/// §3.11.3's cost: `ExperienceTo<Kind>Level(rank + span) − <spent so far>`, **clamped
/// so the jump never crosses the curve's own maximum**.
///
/// `rank` is the record's derived rank (`_level_from_cp` / `_level_from_pp`) and
/// `spent` its `_cp_spent` / `_pp`. At the cap the target equals the current rank and
/// the difference is **0**, which is exactly what every cost getter returns there —
/// and why [`raise_button_enabled`] disables the control rather than this function
/// refusing. The send path itself does not re-check (§3.11.6.5), and the corpus shows
/// 0 of 15,267 amounts at zero because the *button* was never clickable.
///
/// `None` only when the curve cannot answer for the target rank at all.
pub fn raise_cost(
    xp: &ExperienceTable,
    curve: Curve,
    rank: u32,
    spent: u32,
    span: u32,
) -> Option<u32> {
    let target = rank.saturating_add(span).min(curve.max_rank(xp));
    let required = curve.experience_for_rank(xp, target)?;
    Some(required.saturating_sub(spent))
}

/// §3.11.6's finding, and the whole of what "the client computes affordability" means:
/// it is a **repaint**, and the send path never consults it.
///
/// `wallet` is `PropertyInt64 2 AvailableExperience` for a trained skill or an
/// attribute, and `PropertyInt 24 AvailableSkillCredits` for an untrained one — the
/// compare is a full 64-bit unsigned one for XP. A cost of 0 is the rank cap and also
/// disables the button.
pub fn raise_button_enabled(cost: u32, wallet: u64) -> bool {
    cost != 0 && wallet >= u64::from(cost)
}

// --- the four senders ----------------------------------------------------------------

/// Build a `0x0045 RaiseAttribute` for `id` (1–6), spending `span` ranks' worth.
///
/// `None` when the sheet holds no record for that id — §3.11.6's first two silent
/// nothings, "nothing is selected" and "the player description is not loaded", which
/// send no message at all rather than sending a zero.
pub fn raise_attribute(
    sheet: &CharacterSheet,
    xp: &ExperienceTable,
    id: u32,
    span: u32,
) -> Option<TrainAction> {
    let a = sheet.attributes[crate::sheet::attribute_slot(id)?]?;
    let amount = raise_cost(xp, Curve::Attribute, a.ranks, a.xp_spent, span)?;
    Some(TrainAction::RaiseAttribute {
        attribute: id,
        amount,
    })
}

/// Build a `0x0044 RaiseVital`. **`id` may be either half of the pair and the message
/// always names the maximum** — `types/character.md` §3.3's odd id — because that is
/// what `InfoRegion::GetStat` returns and what 2,061 of 2,061 captured messages carry.
/// The row's *label* comes from the current id; the raise does not.
///
/// This normalisation is the single most valuable line in the module: a client that
/// passes the row's own (even) id straight through has asked to buy ranks of a
/// quantity that has none, and the server will refuse it — silently.
pub fn raise_vital(
    sheet: &CharacterSheet,
    xp: &ExperienceTable,
    id: u32,
    span: u32,
) -> Option<TrainAction> {
    let slot = crate::sheet::vital_slot(id)?;
    let rec = sheet.vitals[slot]?;
    let maximum_id = if vital_is_maximum(id) { id } else { id - 1 };
    let amount = raise_cost(xp, Curve::Vital, rec.base.ranks, rec.base.xp_spent, span)?;
    Some(TrainAction::RaiseVital {
        vital: maximum_id,
        amount,
    })
}

/// Build a `0x0046 RaiseSkill`.
///
/// `None` when the character has no record for the skill **or** when its advancement
/// class has no curve — an untrained skill is not raised, it is *trained*, and
/// §3.11.6.3 is emphatic that pressing Raise on one emits **no `0x0046`**: it opens
/// the train dialog instead. [`train_skill`] is that other path.
pub fn raise_skill(
    sheet: &CharacterSheet,
    xp: &ExperienceTable,
    id: u32,
    span: u32,
) -> Option<TrainAction> {
    let sk = sheet.skills.get(&id)?;
    let curve = Curve::for_skill(sk.training)?;
    let amount = raise_cost(xp, curve, u32::from(sk.ranks), sk.xp_spent, span)?;
    Some(TrainAction::RaiseSkill { skill: id, amount })
}

/// Build a `0x0047 TrainSkill` — the untrained → trained transition, and **the only
/// advancement-class transition this client can request** (§3.11.4 / `enums.md`
/// §8.2 finding 2: there is no `SkillAdvancementClass` on the wire and no specialize
/// control anywhere in the in-game panel; specialization is character generation).
///
/// The credit count is the DAT's `SkillBase::_trained_cost` for that very skill, read
/// out of `SKILL_TABLE` — **not** experience, despite sitting at the same offset as
/// [`raise_skill`]'s amount and being filled by the same virtual in retail. All 206
/// captured `0x0047`s equal their skill's `_trained_cost`, over 32 distinct pairs.
///
/// `None` when the DAT does not name the skill. A zero cost is *returned*, not
/// suppressed: `enums.md` §8.2 says a zero-cost skill is trained from creation, so it
/// is never the subject of a train — but that is a fact about which skills reach here,
/// not a rule this function may invent.
pub fn train_skill(skills: &SkillTable, id: u32) -> Option<TrainAction> {
    Some(TrainAction::TrainSkill {
        skill: id,
        credits: skills.get(id)?.trained_cost,
    })
}

// --- §3.11.7 + §3.12.6: the send gate -------------------------------------------------

/// `gmStatManagementUI::m_bAwaitingRaise` — one outstanding **raise** at a time, and
/// `0x0047` is outside it.
///
/// Three things about it are easy to get wrong and all three are reproduced here:
///
/// 1. **`TrainSkill` is not gated.** §6I `[A7]` asserts the absence of any set or test
///    in the train path, which is the falsifiable form of the claim. [`RaiseGate::arm`]
///    therefore consults [`TrainAction::is_gated`] rather than arming on everything.
/// 2. **The clear is indiscriminate — within its panel.** `InfoRegion::OnQualityChanged`
///    broadcasts element message `0x10000004` and `ListenToElementMessage` stores 0 into
///    the flag *immediately* after the compare, with **no test of the arriving
///    `(StatType, id)`** — so any of the panel's rows' quality change unblocks its
///    buttons, including one for a stat the player never touched. The message reaches
///    only the broadcasting row's OWN panel (`ui/panels.md` §6.2.3 "Whose latch",
///    A·R508): on a live character the first update to arrive is usually `0x02E9` as
///    stamina regenerates, which unblocks the attribute panel and not the skills
///    panel — the corpus sees `0x02E9` clear a latch 1,616 times of 15,267.
/// 3. **Nothing else can clear it.** The complete access set across both images is four
///    setters, one clear, two tests and one ctor init — which is what makes "there is
///    no refusal path" a *read* rather than an absence of evidence.
///
/// There are **two** of these, one per [`StatPanel`], held by [`Advancement`]: `+0x634`
/// is a `gmStatManagementUI` member and `gmAttributeUI` / `gmSkillUI` are two instances
/// that never share one (§6.2.3 "Whose latch"; item RAISE3).
///
/// [`RaiseGate::deadline`] is this crate's addition and it is not retail's: §3.12.5
/// says a client should gate with a timeout or not gate at all, because a refused
/// raise is answered by silence. Set it to `None` for the protocol-correct
/// no-gate-at-all behaviour.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct RaiseGate {
    /// `Some(armed_at)` while a raise is outstanding, in the caller's own clock.
    armed_at: Option<f64>,
    /// Seconds after which an unanswered raise stops blocking. `None` reproduces
    /// retail exactly — and retail can block forever on a refusal.
    pub deadline: Option<f64>,
}

impl RaiseGate {
    /// Retail's gate: no deadline, blocked until *some* registered row changes.
    pub fn retail() -> RaiseGate {
        RaiseGate {
            armed_at: None,
            deadline: None,
        }
    }

    /// §3.12.5's recommended shape: the same gate, but an unanswered raise stops
    /// blocking after `seconds`.
    pub fn with_deadline(seconds: f64) -> RaiseGate {
        RaiseGate {
            armed_at: None,
            deadline: Some(seconds),
        }
    }

    /// May a click be dispatched? The two tests in `ListenToElementMessage` gate the
    /// Raise and Raise-10 buttons **only**; the click is *dropped*, not queued —
    /// there is no retry.
    pub fn can_send(&self, now: f64) -> bool {
        match (self.armed_at, self.deadline) {
            (None, _) => true,
            (Some(at), Some(d)) => now - at >= d,
            (Some(_), None) => false,
        }
    }

    pub fn is_armed(&self) -> bool {
        self.armed_at.is_some()
    }

    /// Arm on a send. Returns whether the gate closed — **false for `TrainSkill`**,
    /// which walks past it.
    pub fn arm(&mut self, action: &TrainAction, now: f64) -> bool {
        if !action.is_gated() {
            return false;
        }
        self.armed_at = Some(now);
        true
    }

    /// The server's answer, or anything that looks like it. **No id is tested** — this
    /// is retail's own indiscriminate clear, reproduced deliberately.
    ///
    /// The `StatType` filter is not a narrowing of that: it is *which rows exist*. Only
    /// the attribute, vital and skill panels register a `QualityRegistrar` handler, so
    /// only their three stat types can raise `0x10000004` at all. WHICH panel's latch
    /// a stat type reaches is [`StatPanel::of_stat`]; [`Advancement::apply_update`]
    /// routes there, so a caller holding one gate per panel calls this on the right one.
    pub fn clear_on_quality_change(&mut self, stat: StatType) -> bool {
        if !REGISTERED_STAT_TYPES.contains(&stat) {
            return false;
        }
        self.armed_at = None;
        true
    }
}

/// The two `gmStatManagementUI` instances, each with its own `m_bAwaitingRaise`
/// (`ui/panels.md` §6.2.3 "Whose latch", A·R508; item RAISE3): `gmAttributeUI`
/// (`0x10000225`, the six attribute rows and the three vital rows) and `gmSkillUI`
/// (`0x1000022E`, the skill rows). A row's `0x10000004` bubbles row → list box
/// `0x1000023D` → its own panel root and no further stat panel is on the chain, so a
/// skill row's update reaches only `gmSkillUI`'s latch and an attribute or vital row's
/// only `gmAttributeUI`'s; a raise sets only the latch of the panel whose footer sent it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum StatPanel {
    /// `gmAttributeUI` — attributes and vitals.
    Attribute,
    /// `gmSkillUI` — skills.
    Skill,
}

impl StatPanel {
    pub const ALL: [StatPanel; 2] = [StatPanel::Attribute, StatPanel::Skill];

    /// The panel whose footer sends `action`, and whose latch its trained arm sets
    /// (§6.2.3 "The raise side is just as local"): `RaiseAttribute` / `RaiseVital` are
    /// `gmAttributeUI::Raise{,10}Selection`, `RaiseSkill` is `gmSkillUI`'s. `None` for
    /// `TrainSkill` — `0x0047` sets no latch anywhere (§3.11.7).
    pub fn of_action(action: &TrainAction) -> Option<StatPanel> {
        match action {
            TrainAction::RaiseVital { .. } | TrainAction::RaiseAttribute { .. } => {
                Some(StatPanel::Attribute)
            }
            TrainAction::RaiseSkill { .. } => Some(StatPanel::Skill),
            TrainAction::TrainSkill { .. } => None,
        }
    }

    /// The panel whose rows register under `stat` (`net/messages-inbound.md` §3.12.6's
    /// table, [`REGISTERED_STAT_TYPES`]): only an `AttributeInfoRegion` files under
    /// `StatType 8`, only an `Attribute2ndInfoRegion` under `9` — both `gmAttributeUI`'s
    /// rows — and only a `SkillInfoRegion` under `4` — `gmSkillUI`'s. So the stat type
    /// of an accepted update names the one panel whose row can broadcast `0x10000004`
    /// for it, which is the row → parent route of §6.2.3 steps 1–3. `None` for a stat
    /// type no row registers.
    pub fn of_stat(stat: StatType) -> Option<StatPanel> {
        match stat {
            StatType::Attribute | StatType::Attribute2nd => Some(StatPanel::Attribute),
            StatType::Skill => Some(StatPanel::Skill),
            _ => None,
        }
    }

    fn index(self) -> usize {
        match self {
            StatPanel::Attribute => 0,
            StatPanel::Skill => 1,
        }
    }
}

/// §3.12.6's table: the three `StatType`s whose changes can reach
/// `InfoRegion::OnQualityChanged`, because they are the only ones any panel row files
/// a `QualityRegistrar` tag under.
///
/// > **The dependency edge those tags were meant to create does not exist.** A vital
/// > row registers its two driving primaries under `StatType 9 Attribute_2nd` and a
/// > skill row registers its two under `StatType 4 Skill` — five `9`s and zero `8`s on
/// > the vital row, five `4`s and zero `8`s on the skill row. So the hooks meant to
/// > repaint a maximum when its driving *attribute* moves land on vital and skill ids
/// > 1–6 instead, and only `AttributeInfoRegion` ever registers under `8`. A parity
/// > client should register that dependency on `StatType 8` where retail meant to, and
/// > should expect retail's own panel to lag by one event if compared field for field.
pub const REGISTERED_STAT_TYPES: [StatType; 3] =
    [StatType::Skill, StatType::Attribute, StatType::Attribute2nd];

// --- §3.12.4: what answers a raise ----------------------------------------------------

/// The quality-update opcode that answers a raise (§3.12.4's table). `None` for
/// anything that is not one of the four `CM_Train` opcodes.
///
/// **`0x0047`'s answer is the odd one out and it is the trap in this whole band**:
/// `0x02E2 UpdateSkillAC` is the *public* form — the only public sheet update retail
/// ever sends — and it carries an extra `u32 object_id` before the property id, so it
/// is a different **parse**, not just a different opcode. A client wired only for the
/// private forms sees every raise land and never sees a train land.
pub fn answering_opcode(raise_opcode: u32) -> Option<u32> {
    Some(match raise_opcode {
        trop::RAISE_VITAL => opcode::PRIVATE_UPDATE_ATTRIBUTE_2ND,
        trop::RAISE_ATTRIBUTE => opcode::PRIVATE_UPDATE_ATTRIBUTE,
        trop::RAISE_SKILL => opcode::PRIVATE_UPDATE_SKILL,
        trop::TRAIN_SKILL => opcode::UPDATE_SKILL_AC,
        _ => return None,
    })
}

/// Does `m` look like the answer to `action`? The opcode from [`answering_opcode`] and
/// the same stat id — which is all a client can ask, since **nothing in the message
/// says "this is a raise answer"** (§3.12.4). Even a `true` here is inference: the
/// server may have moved that stat for its own reasons.
pub fn answers(action: &TrainAction, m: &QualityUpdate) -> bool {
    answering_opcode(action.opcode()) == Some(m.opcode) && action.id() == m.property
}

// --- §3.12.2 / §3.12.3: the title table ------------------------------------------------

/// What one title message did, reported so a caller can repaint without diffing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TitleChange {
    /// `0x0029` — the whole list was **replaced**, and this is how many it now holds.
    Replaced(usize),
    /// `0x002B` added a title the table did not have.
    Added { title: u32, worn: bool },
    /// `0x002B` named one it already had. The add is a **no-op**, not a second row —
    /// `RecvNotice_AddCharacterTitle` walks the list and inserts only if absent.
    AlreadyHeld { title: u32, worn: bool },
}

/// `CharacterTitleTable` — the titles a character has earned and the one they wear.
///
/// Ids only: the wire carries bare `u32`s and the display text needs two DAT hops
/// (`EnumMapper 0x10000006` → a string key → string table `0x10000007`, and the string
/// table is in the *language* dat, not the portal). Resolving one is M12 localization
/// work; a client without the DAT can render a list of numbers and nothing else. The
/// space is **not dense** — 873 ids with 22 gaps below the maximum — so an unknown id
/// is unnameable, never out of range (`enums.md` §8.5.2).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TitleTable {
    display: u32,
    titles: Vec<u32>,
}

impl TitleTable {
    pub fn new() -> TitleTable {
        TitleTable::default()
    }

    /// The title currently worn. `0` is `ID_CharacterTitle_Invalid` — "none" — and it
    /// is the only id with no display string.
    pub fn display(&self) -> u32 {
        self.display
    }

    /// Every title earned, in arrival order.
    pub fn titles(&self) -> &[u32] {
        &self.titles
    }

    pub fn contains(&self, title: u32) -> bool {
        self.titles.contains(&title)
    }

    /// Apply one inbound title message.
    ///
    /// The two cases are genuinely different verbs and the distinction is the whole
    /// reason `0x0029` is not optional: **`0x0029` REPLACES** (it is a login message,
    /// volunteered by the server, arriving in 2,015 of the 2,018 captures that carry a
    /// `PlayerDescription`) while **`0x002B` ADDS unconditionally** and only
    /// *optionally* wears. A client that implements only the second starts every
    /// session empty and never recovers.
    pub fn apply(&mut self, e: &TitleEvent) -> TitleChange {
        match e {
            TitleEvent::CharacterTitleTable {
                display_title,
                titles,
                ..
            } => {
                self.titles = titles.clone();
                self.display = *display_title;
                // §3.12.2: retail's display title is always in its own list — 4,193
                // of 4,193 — but the client does not require it, and neither does
                // this: `RecvNotice_SetDisplayCharacterTitle` inserts an unknown one
                // rather than rejecting it, so an unlisted worn title must show as
                // worn and as owned.
                if *display_title != 0 && !self.titles.contains(display_title) {
                    self.titles.push(*display_title);
                }
                TitleChange::Replaced(self.titles.len())
            }
            TitleEvent::AddOrSetCharacterTitle {
                title,
                set_as_display,
            } => {
                let worn = *set_as_display != 0;
                // The flag gates the WEAR and nothing else: `{title, 0}` still adds.
                let held = self.contains(*title);
                if !held {
                    self.titles.push(*title);
                }
                if worn {
                    self.display = *title;
                }
                if held {
                    TitleChange::AlreadyHeld {
                        title: *title,
                        worn,
                    }
                } else {
                    TitleChange::Added {
                        title: *title,
                        worn,
                    }
                }
            }
        }
    }

    /// Ask the server to wear `title` — the outbound `0x002C`, which has **no send
    /// gate of any kind**.
    ///
    /// It does not change the table: the server answers with a `0x002B` carrying
    /// `set_as_display = 1`, and those 17 answers are the *only* 1s in the whole
    /// retail corpus. Reflect, do not predict.
    pub fn request_display(&self, title: u32) -> TitleAction {
        TitleAction::SetDisplayCharacterTitle { title }
    }
}

// --- §3.12.7: vitae, which is an M8 enchantment and one PropertyInt --------------------

/// Vitae has **no message of its own** — everything here reads M8's registry slot and
/// the property store, and rebuilds neither.
pub mod vitae {
    use super::Enchantment;

    /// `CEnchantmentRegistry::GetVitaeValue` returns **`1.0f`** when the single
    /// `_vitae` slot is empty. So "no vitae" and "vitae 1.0" are the same number, and
    /// **a client that initialises it to 0 applies a 100 % penalty to every skill**.
    pub const NEUTRAL: f32 = 1.0;

    /// `PropertyInt` **129 `VitaeCpPool`** — the recovery bar. Vitae's *recovery* is a
    /// `0x02CD PrivateUpdateInt`, 23,087 of them in the corpus, and not an enchantment
    /// refresh.
    pub const CP_POOL: u32 = 129;
    /// `PropertyInt` **139 `DeathLevel`**, which the bar prefers over `25 Level`.
    pub const DEATH_LEVEL: u32 = 139;

    /// The value in the registry's single `_vitae` slot, or [`NEUTRAL`].
    ///
    /// Hand it `EnchantmentRegistry::vitae()` — M8 already routes the `0x00800000`
    /// bit to that slot, spares it from both purges, and removes it through the same
    /// `0x02C3` / `0x02C7` any other effect leaves by. Nothing is rebuilt here.
    pub fn value(slot: Option<&Enchantment>) -> f32 {
        slot.map_or(NEUTRAL, |e| e.stat_mod.value)
    }

    /// Is there a penalty? **Test the value, not the presence** (`enums.md` §8.6
    /// finding 2): vitae `1.00` — no penalty at all — is itself sent, 419 times in the
    /// corpus, because the record lives on while the pool drains.
    pub fn is_penalty(slot: Option<&Enchantment>) -> bool {
        value(slot) < NEUTRAL
    }

    /// `InfoRegion::GetVitaeModifier` — the number the panel subtracts before colouring
    /// a row: the **raw** stat run through the vitae record and the raw one taken back
    /// off, so it is negative, and **only when the value is strictly under 1.0**.
    ///
    /// Vitae's `_smod.type` carries the Multiplicative bit, so `Enchantment::Enchant`
    /// multiplies (`messages-inbound.md` §3.11.2's `+56` row). The vital override reads
    /// the **odd** `Attribute_2nd` id — the maximum — never the current one.
    ///
    /// The difference is returned exactly; §3.12.7 names the terms and no rounding, so
    /// none is invented here.
    pub fn modifier(slot: Option<&Enchantment>, raw: u32) -> f32 {
        let v = value(slot);
        if v >= NEUTRAL {
            return 0.0;
        }
        raw as f32 * v - raw as f32
    }

    /// The same modifier as an **integer**, which is the form the sheet prints:
    ///
    /// ```text
    /// trunc(f32(raw × vitae) + 0.5) − raw
    /// ```
    ///
    /// **Both the width and the rounding are pinned (A·R80, §3.12.7).** The raw stat
    /// is stored as a **32-bit float**, `Enchantment::Enchant` multiplies it by the
    /// vitae value and stores a **float** product, and only then is the **double
    /// `0.5`** added and `_ftol2` run. So it is round-half-up of a single-precision
    /// product, **not** a truncation — raw 200 under vitae `0.9f` is **−20**, not −21.
    ///
    /// (This truncated an `f64` product until A·R80, which made `0.9f32`'s own
    /// representation error — 0.899999976… — visible as an off-by-one on every round
    /// number. Ghidra drops the `FADD [0.5]` before `_ftol2`, so a "truncate" taken
    /// from a decompile is always a suspect round-half-up.)
    ///
    /// Takes the value rather than the slot because both callers already hold it
    /// (`GetVitaeValue`'s 1.0-for-empty is [`value`]'s job). Zero unless the value
    /// is strictly under 1.0, which is §3.12.7's own guard.
    pub fn modifier_rounded(vitae: f32, raw: i64) -> i64 {
        if vitae >= NEUTRAL {
            return 0;
        }
        // The product is formed and stored as an f32; `+0.5` is a double, and
        // `_ftol2` truncates toward zero.
        let product = f64::from(raw as f32 * vitae);
        (product + 0.5).trunc() as i64 - raw
    }

    /// `VitaeCPPoolThreshold` — the experience a death costs before the penalty lifts:
    ///
    /// ```text
    /// (level^2.5 × 2.5 + 20) × vitae^5 + 0.5
    /// ```
    ///
    /// All five constants are §3.12.7's, read out of the image.
    pub fn pool_threshold(vitae: f32, level: i32) -> f64 {
        let level = f64::from(level.max(0));
        (level.powf(2.5) * 2.5 + 20.0) * f64::from(vitae).powi(5) + 0.5
    }

    /// What the recovery bar draws: `threshold − VitaeCpPool`, with `pool` read from
    /// `PropertyInt` [`CP_POOL`] and `level` from [`DEATH_LEVEL`] falling back to
    /// `25 Level` — never recomputed locally, because the pool only moves when the
    /// server says so.
    pub fn experience_owed(vitae: f32, level: i32, pool: i32) -> f64 {
        (pool_threshold(vitae, level) - f64::from(pool)).max(0.0)
    }
}

// --- the whole reflect layer, in one place --------------------------------------------

/// The advancement state a client actually holds: the two panels' send gates and the
/// title table.
///
/// **There is deliberately no wallet and no XP figure here**, and no way to reach a
/// `PropertyStore` from this type. `TotalExperience`, `AvailableExperience`,
/// `AvailableSkillCredits` and `Level` are ordinary properties of the same object,
/// moved by `0x02CF` / `0x02CD` and read through [`crate::XpBlock`]. A field here
/// would be the second source of truth that lets a client subtract a cost locally and
/// drift the first time a raise is refused — which it cannot even detect.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Advancement {
    /// One `m_bAwaitingRaise` per [`StatPanel`] (`ui/panels.md` §6.2.3 "Whose latch",
    /// A·R508; item RAISE3), indexed by [`StatPanel::index`] — read through
    /// [`Advancement::gate`] / [`Advancement::gate_for`].
    gates: [RaiseGate; 2],
    pub titles: TitleTable,
}

/// What [`Advancement::apply_update`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UpdateEffect {
    /// The sheet field the message wrote, if it was one of the fourteen.
    pub field: Option<SheetField>,
    /// The panel whose raise buttons this message unblocked (§3.12.6's indiscriminate
    /// clear, routed to the broadcasting row's own panel — §6.2.3 "Whose latch").
    /// **`Some` does not mean this was the answer to the outstanding raise** —
    /// nothing on the wire says that, and the single wire witness of the difference is
    /// in the corpus.
    pub cleared_gate: Option<StatPanel>,
}

impl Advancement {
    pub fn new() -> Advancement {
        Advancement {
            gates: [RaiseGate::retail(); 2],
            titles: TitleTable::new(),
        }
    }

    /// `panel`'s own `m_bAwaitingRaise`.
    pub fn gate(&self, panel: StatPanel) -> &RaiseGate {
        &self.gates[panel.index()]
    }

    pub fn gate_mut(&mut self, panel: StatPanel) -> &mut RaiseGate {
        &mut self.gates[panel.index()]
    }

    /// The latch the panel sending `action` tests and sets — `None` for `TrainSkill`,
    /// which no latch covers (§3.11.7).
    pub fn gate_for(&self, action: &TrainAction) -> Option<&RaiseGate> {
        StatPanel::of_action(action).map(|p| self.gate(p))
    }

    /// §6.2.3's click arm for `action`'s own panel: dispatched only while THAT panel's
    /// latch is clear; the other panel's latch is not consulted. A train is always sent.
    pub fn can_send(&self, action: &TrainAction, now: f64) -> bool {
        match self.gate_for(action) {
            Some(g) => g.can_send(now),
            None => true,
        }
    }

    /// Arm the sending panel's latch on a raise; a train arms nothing. Returns whether a
    /// latch closed.
    pub fn arm(&mut self, action: &TrainAction, now: f64) -> bool {
        match StatPanel::of_action(action) {
            Some(p) => self.gate_mut(p).arm(action, now),
            None => false,
        }
    }

    /// Send-side bookkeeping: arm the sending panel's gate for a raise, leave every
    /// gate alone for a train. Returns the action unchanged so it can be chained into
    /// a send.
    pub fn sending(&mut self, action: TrainAction, now: f64) -> TrainAction {
        self.arm(&action, now);
        action
    }

    /// Reflect one quality update: write the sheet, then clear the gate of the panel
    /// whose row broadcast it.
    ///
    /// The order matters and is retail's: `CACQualities::Set*` runs first, then
    /// `QualityRegistrar::CallChangeHandler` → `InfoRegion::OnQualityChanged` →
    /// element message `0x10000004` → the flag. A client that clears first and applies
    /// second can paint an enabled button over a stale row.
    ///
    /// The route (§6.2.3 "Whose latch" steps 1–5): the broadcast goes to the row alone
    /// and bubbles to the row's own panel, which clears ITS `+0x634` with no test of
    /// `idElement` and no test of visibility — so [`StatPanel::of_stat`] picks the
    /// latch, and a hidden panel's rows still clear it.
    ///
    /// **Nothing here touches an XP total.** The wallet falls because a separate
    /// `0x02CF PrivateUpdateInt64` said so, and applying that is `ac-object`'s job.
    pub fn apply_update(
        &mut self,
        m: &QualityUpdate,
        sheet: &mut CharacterSheet,
        xp: &ExperienceTable,
    ) -> UpdateEffect {
        let field = sheet.apply(m, xp);
        let stat = m.stat_type();
        let cleared =
            StatPanel::of_stat(stat).filter(|p| self.gate_mut(*p).clear_on_quality_change(stat));
        UpdateEffect {
            field,
            cleared_gate: cleared,
        }
    }

    /// Reflect one title message.
    pub fn apply_title(&mut self, e: &TitleEvent) -> TitleChange {
        self.titles.apply(e)
    }
}

/// `PropertyInt` 24 `AvailableSkillCredits`, re-exported at this module's level
/// because it is the untrained-skill footer's wallet (§3.11.6) and a reader of this
/// module should not have to know it lives with the XP block.
pub const SKILL_CREDIT_WALLET: u32 = AVAILABLE_SKILL_CREDITS;

#[cfg(test)]
mod tests;

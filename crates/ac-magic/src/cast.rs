//! Casting — the message the client decides to send, and the sequence it reads back.
//!
//! `specs/net/messages-outbound.md` §3.10 (the send path and its six refusals) and
//! `specs/net/messages-inbound.md` §3.10 (what the server sends between that message
//! and the end of the cast).
//!
//! ## The send half: everything interesting happens *before* the message
//!
//! The wire carries a spell id and at most a target. Everything else — the components,
//! the formula, the target type — is read out of the spell DAT and used only to decide
//! **whether to send at all**, and **which of the two senders** to use. [`decide`] is
//! that whole decision, and it returns a [`CastDecision`] rather than a message,
//! because five of its seven outcomes are *"send nothing"*.
//!
//! Three things a re-implementation gets wrong by default:
//!
//! - **A self-buff is a TARGETED cast at your own id**, not an untargeted one. Site 1
//!   of §3.10.3's four is the common case for the whole Life/Creature buff school.
//!   `0x0048` is only for spells whose *formula target type* is 0 — 24 of the 905
//!   spells the corpus casts, against 881 that are only ever targeted and **0 that
//!   appear under both opcodes**.
//! - **Targeting is fixed per spell, not per moment.** A client that decides
//!   targeted-vs-untargeted from "is something selected?" disagrees with retail on 24
//!   spells.
//! - **Components are required only if the SERVER says so** — `PropertyBool` 68
//!   `SpellComponentsRequired`, off the player's own qualities. A client that
//!   hard-codes "components required" is wrong on any server that clears the bit. And
//!   when the bit *is* set, the send path walks the obfuscated formula: 8.1's decode
//!   is load-bearing here, not just in the spellbook UI.
//!
//! And one thing that reaches the wire but is not a magic message: **every cast stops
//! the player first** (`MaybeStopCompletely`), which surfaces as §3.5.1's `MoveToState`
//! `0xF61C` immediately *before* the cast. [`CastDecision::stops_movement`] says so; a
//! capture-driven test that expects a bare cast will see the stop first.
//!
//! ## The reflect half: there is no cast message, and no cast gate
//!
//! `ac-proto::magicevents` explains the first. The second matters here: **casting
//! neither refuses nor defers a second request**, unlike §3.8's inventory gate and
//! §3.9's attack gate. The client will happily emit a second cast before the first is
//! answered — 77.6 % of captured casts were — and an outstanding cast does not block
//! inventory actions or attacks. [`CastModel`] therefore holds a **queue of open
//! casts**, not a single slot, and offers no `may_send` predicate at all. Adding one
//! would change the traffic away from retail.
//!
//! The consequence is that the client cannot tell you a cast finished except by
//! watching for the generic `0x01C7 UseDone`, which is shared with item uses: 446,773
//! of the 1,882,765 on the wire close no cast at all. [`CastModel::note_use_done`]
//! closes the oldest open cast **only if one is open**.
//!
//! Verified by `cargo xtask parity magic-action magic-event`.

use ac_proto::answers::ItemAnswer;
use ac_proto::combatevents::CombatEvent;
use ac_proto::magic::MagicAction;
use ac_proto::magicevents::{CastEffect, MagicEvent};
use ac_types::ObjectId;

use crate::book::SpellBook;
use crate::enums::SPELL_INDEX_SELF_TARGETED;
use crate::vocab::{chat_type, pscript, weenie_error};

// --- the send path -----------------------------------------------------------------

/// What the client knows about itself when it decides to cast (§3.10.4).
///
/// Every field is something the *server* told it or the player did; nothing here is
/// derived from the spell.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Caster {
    /// The player's own object id, or `None` before `PlayerCreate` has named it — the
    /// `SmartBox`-less state §3.10.3's site 2 degrades to an untargeted cast in.
    pub player: Option<ObjectId>,
    /// `ACCWeenieObject::selectedID`, 0 for nothing selected.
    pub selected: Option<ObjectId>,
    /// What the client knows of the selected object — `None` when its weenie is missing
    /// (`ui/panels.md` §6.4.2.1 row 4). Read by site 4's compatibility test.
    pub selected_facts: Option<TargetFacts>,
    /// **`PropertyBool` 68 `SpellComponentsRequired`**, read off the player's own
    /// qualities. A *server-sent* quality — see the module docs.
    pub components_required: bool,
    /// What [`crate::Spell::appropriate_formula`] reads off the player (`dat/spell.md` §3.9).
    pub formula: crate::book::FormulaInputs,
}

/// Why the client sent nothing (§3.10.4). Each carries the sentence the real client
/// prints, because that sentence is how a live run tells the refusals apart.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CastRefusal {
    /// 1. `CSpellTable::InqSpellBase` returned nothing. **Silent** — no sentence.
    UnknownSpell,
    /// 3. *"You do not have all of this spell's components"*.
    MissingComponents,
    /// 4. *"You must select a suitable target before casting this spell"*.
    NoTarget,
    /// 5. `ObjectCompatibleWithSpell` said no (§3.10.4 point 5, the rule
    ///    `ui/panels.md` §6.4.2.1's nine rows — [`object_compatible_with_spell_target_type`]).
    ///    `CastSpell` asks with `quiet = 0`, so the row's line prints at `0x1A`.
    IncompatibleTarget(Incompatible),
}

impl CastRefusal {
    /// The client's own sentence, or `None` for the ones that fail silently — and for
    /// [`Incompatible::CannotCastOn`], whose line names the target ([`Self::line`]).
    pub fn sentence(self) -> Option<&'static str> {
        match self {
            CastRefusal::UnknownSpell => None,
            CastRefusal::IncompatibleTarget(why) => why.sentence(),
            CastRefusal::MissingComponents => {
                Some("You do not have all of this spell's components")
            }
            CastRefusal::NoTarget => {
                Some("You must select a suitable target before casting this spell")
            }
        }
    }

    /// The line the client prints at `0x1A` for this refusal, `target_name` filling
    /// §6.4.2.1's *"This spell cannot be cast on %s"*.
    pub fn line(self, target_name: &str) -> Option<String> {
        match self {
            CastRefusal::IncompatibleTarget(why) => why.line(target_name),
            other => other.sentence().map(str::to_string),
        }
    }
}

/// What `ObjectCompatibleWithSpellTargetType` reads off the object (`ui/panels.md`
/// §6.4.2.1 rows 5–8) — the caller's, because the objects live in the session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TargetFacts {
    /// `InqType()` — `PublicWeenieDesc.object_type`, the `ITEM_TYPE` word (row 6).
    pub object_type: u32,
    /// `_stackSize` (row 5); 1 for an object that is not a stack.
    pub stack_size: u32,
    /// `IsPlayer` (row 7).
    pub is_player: bool,
    /// `_bitfield & BF_ATTACKABLE 0x10` (row 7).
    pub attackable: bool,
    /// `_pet_owner`, 0 for none (row 8).
    pub pet_owner: u32,
}

/// Which of §6.4.2.1's rows refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Incompatible {
    /// Row 1: target type 0, an object named.
    RequiresNoTarget,
    /// Row 2: a target type, object 0.
    RequiresTarget,
    /// Row 3: the player, and the spell lacks the `0x8107` exemption.
    SelfTarget,
    /// Row 4: the object's weenie is missing. **Silent.**
    Unknown,
    /// Row 5: `_stackSize ≥ 2`.
    Stack,
    /// Rows 6–8: the type fails, not a player and not attackable, or a pet.
    CannotCastOn,
    /// Row 9: the player's own weenie is missing. **Silent.**
    NoPlayer,
}

impl Incompatible {
    /// The row's fixed line, or `None` (silent, or the `%s` line of rows 6–8).
    pub fn sentence(self) -> Option<&'static str> {
        match self {
            Incompatible::RequiresNoTarget => Some("This spell would require no target"),
            Incompatible::RequiresTarget => Some("This spell would require a target"),
            Incompatible::SelfTarget => Some("You cannot cast this spell upon yourself"),
            Incompatible::Stack => Some("Cannot cast spell on a stack of items."),
            Incompatible::Unknown | Incompatible::CannotCastOn | Incompatible::NoPlayer => None,
        }
    }

    /// The row's line with the object's name filled in, or `None` for a silent row.
    pub fn line(self, target_name: &str) -> Option<String> {
        match self {
            Incompatible::CannotCastOn => {
                Some(format!("This spell cannot be cast on {target_name}"))
            }
            other => other.sentence().map(str::to_string),
        }
    }
}

/// `ClientMagicSystem::ObjectCompatibleWithSpellTargetType(object, target_type, quiet)`
/// (`ui/panels.md` §6.4.2.1, A·R262) — the ONE rule: `CastSpell`'s site 4 asks it with
/// its lines on (§3.10.4 point 5), the Cast tooltip quietly. The rows in order; the
/// first that fails answers.
pub fn object_compatible_with_spell_target_type(
    target_type: u32,
    object: u32,
    player: Option<ObjectId>,
    facts: Option<TargetFacts>,
) -> Result<(), Incompatible> {
    use crate::enums::TYPE_REDIRECTABLE_ITEM_ENCHANTMENT_TARGET as REDIRECTABLE;
    // 1, 2.
    if target_type == 0 {
        return if object == 0 {
            Ok(())
        } else {
            Err(Incompatible::RequiresNoTarget)
        };
    }
    if object == 0 {
        return Err(Incompatible::RequiresTarget);
    }
    // 3.
    if target_type & REDIRECTABLE == 0 && player.is_some_and(|p| p.raw() == object) {
        return Err(Incompatible::SelfTarget);
    }
    // 4.
    let Some(f) = facts else {
        return Err(Incompatible::Unknown);
    };
    // 5.
    if f.stack_size >= 2 {
        return Err(Incompatible::Stack);
    }
    // 6.
    if target_type & f.object_type == 0 && target_type & REDIRECTABLE == 0 {
        return Err(Incompatible::CannotCastOn);
    }
    // 7.
    if !f.is_player && !f.attackable {
        return Err(Incompatible::CannotCastOn);
    }
    // 8.
    if f.pet_owner != 0 {
        return Err(Incompatible::CannotCastOn);
    }
    // 9.
    if player.is_none() {
        return Err(Incompatible::NoPlayer);
    }
    Ok(())
}

/// The outcome of `CastSpell` (§3.10.3 + §3.10.4).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CastDecision {
    /// Send this. **`stops_movement` is true for every one**: `FreeHandsAndCastSpell`
    /// opens with `MaybeStopCompletely`, so a `MoveToState` goes out first.
    Send(MagicAction),
    /// Send nothing, for this reason.
    Refuse(CastRefusal),
}

impl CastDecision {
    pub fn action(self) -> Option<MagicAction> {
        match self {
            CastDecision::Send(a) => Some(a),
            CastDecision::Refuse(_) => None,
        }
    }

    /// §3.10.4's last paragraph: a cast that is *sent* stops the player first, and
    /// that stop surfaces as `MoveToState 0xF61C` — a movement message, not a magic
    /// one. Marked DERIVED in the spec (that it always produces one), so it is
    /// reported here rather than asserted anywhere.
    pub fn stops_movement(self) -> bool {
        matches!(self, CastDecision::Send(_))
    }
}

/// `ClientMagicSystem::CastSpell` — the single funnel every cast in the client passes
/// through, minus the spellbar-slot branch the UI owns.
///
/// The order is the client's own, and it matters: the spell must load before anything
/// else is asked of it, and the component check precedes the target check.
///
/// What is **not** here, deliberately:
///
/// - **The spellbar-slot-holds-an-item branch** (§3.10.4 point 6). That check happens
///   in `gmSpellcastingUI::Cast` *before* the spell id is even read, and it emits
///   §3.8.5's `Use 0x0036` instead — an item action, not a magic one. It belongs to
///   the UI layer that owns the slot, not to the cast funnel.
/// - **Any gate on a pending cast.** There is none (§3.10.7).
pub fn decide(
    book: &SpellBook,
    caster: &Caster,
    spell_id: u32,
    held: &dyn Fn(u32) -> bool,
) -> CastDecision {
    // 1. The spell must load. An unknown id returns silently and sends nothing.
    let Some(spell) = book.spell(spell_id) else {
        return CastDecision::Refuse(CastRefusal::UnknownSpell);
    };

    // 2/3. Components, but only if the server says so -- and then every one must be
    //      held, walking `GetAppropriateSpellFormula`'s list (§3.9). This is where 8.1's
    //      obfuscated formula decode is load-bearing: a
    //      formula that fails to decrypt yields component ids nobody owns.
    if caster.components_required {
        let formula = spell.appropriate_formula(&caster.formula);
        for &scid in formula.components() {
            if !held(scid) {
                return CastDecision::Refuse(CastRefusal::MissingComponents);
            }
        }
    }

    // §3.10.3's four send sites, in order.
    if spell.has_flag(SPELL_INDEX_SELF_TARGETED) {
        // Sites 1 and 2. A self-buff is a TARGETED cast at your own id; with no player
        // object yet, a zero target degrades to the untargeted sender.
        return CastDecision::Send(MagicAction::cast(
            caster.player.unwrap_or(ObjectId(0)),
            spell_id,
        ));
    }
    if spell.target_type() == crate::enums::TYPE_SELF {
        // Site 3: the direct `Event_CastUntargetedSpell` call. This is the ONLY route
        // to `0x0048` for a spell that is not self-targeted, and it is a property of
        // the spell's formula -- never of whether something is selected.
        return CastDecision::Send(MagicAction::CastUntargetedSpell { spell_id });
    }
    // Site 4: a targeted spell needs a selection (§3.10.4 point 4), and the selection
    // must be compatible (point 5, `ui/panels.md` §6.4.2.1) — else nothing is sent.
    let Some(target) = caster.selected.filter(|s| s.raw() != 0) else {
        return CastDecision::Refuse(CastRefusal::NoTarget);
    };
    if let Err(why) = object_compatible_with_spell_target_type(
        spell.target_type(),
        target.raw(),
        caster.player,
        caster.selected_facts,
    ) {
        return CastDecision::Refuse(CastRefusal::IncompatibleTarget(why));
    }
    CastDecision::Send(MagicAction::CastTargetedSpell { target, spell_id })
}

// --- the reflect path ----------------------------------------------------------------

/// One cast the client has sent and the server has not yet closed.
#[derive(Debug, Clone, PartialEq)]
pub struct OpenCast {
    pub action: MagicAction,
    /// `0x028A` / `0x028B` codes seen inside this cast's window, in arrival order.
    pub refusals: Vec<u32>,
    /// The `0x02BB` words, if the cast spoke. Only 28.1 % do: a refused cast never
    /// speaks, and `FastCast` spells have no words.
    pub spoke: bool,
    /// A `0xF7E0` result line arrived.
    pub result_line: bool,
    /// `PS_Launch` / `PS_Explode` were seen on *some* object during the window. The
    /// q10 effects carry no "this is yours" marker except the `gid`, so this is the
    /// world's traffic unless the caller filters by the player's own id.
    pub launched: bool,
    pub exploded: bool,
    /// A `PS_Fizzle` on the **player's own** object — the fizzle's animation.
    pub self_fizzle: bool,
    /// A §3.9 combat notification landed inside the window: war-spell damage, decoded
    /// by `ac-combat`'s own path and never re-decoded here.
    pub combat_events: u32,
}

impl OpenCast {
    fn new(action: MagicAction) -> OpenCast {
        OpenCast {
            action,
            refusals: Vec::new(),
            spoke: false,
            result_line: false,
            launched: false,
            exploded: false,
            self_fizzle: false,
            combat_events: 0,
        }
    }

    /// **The fizzle, as the client should read it**: `0x028A` with `error == 1026`.
    ///
    /// Not the `PS_Fizzle` animation, which arrives on the other dispatcher and
    /// requires knowing the player's own object id — 91.5 % of fizzles carry both, and
    /// this is the half that does not need the id.
    pub fn fizzled(&self) -> bool {
        self.refusals.contains(&weenie_error::FIZZLED)
    }

    /// Was this cast refused at all? **77 % of real casts are**, three quarters of
    /// those with code 29 because the client has no cast gate. Normal, not an error.
    pub fn refused(&self) -> bool {
        !self.refusals.is_empty()
    }
}

/// How a cast ended (`CastModel::note_use_done`).
#[derive(Debug, Clone, PartialEq)]
pub struct ClosedCast {
    pub cast: OpenCast,
    /// `UseDone.result`. **Almost always 0, even when the cast was refused** — the
    /// refusal is the separate, earlier `0x028A`. A client that reads only this sees
    /// every cast succeed.
    pub result: u32,
}

/// The client's view of its own casts (§3.10.9).
///
/// **A queue, not a slot.** §3.10.7: there is no cast gate, so several casts can be
/// outstanding at once, and a server message belongs to the oldest one still awaiting
/// its `UseDone`. This model holds exactly what the client can know and computes
/// nothing: it never rolls a fizzle, never subtracts mana, and never expires anything.
#[derive(Debug, Clone, Default)]
pub struct CastModel {
    open: std::collections::VecDeque<OpenCast>,
    /// The local player's object id, once `0xF746 PlayerCreate` has named it. Without
    /// it a `PS_Fizzle` cannot be attributed, which is why the `0x028A 1026` reading
    /// is the better one.
    player: Option<ObjectId>,
    /// `0x01C7` arrivals with nothing open — §3.8's item uses, counted rather than
    /// mistaken for a cast (446,773 of 1,882,765 on the wire).
    pub use_done_with_no_cast: u64,
    /// Casts sent while an earlier one was still unanswered — 77.6 % of real ones.
    pub sent_while_outstanding: u64,
}

impl CastModel {
    pub fn new() -> CastModel {
        CastModel::default()
    }

    /// `0xF746 PlayerCreate` named the local player.
    pub fn set_player(&mut self, player: ObjectId) {
        self.player = Some(player);
    }
    pub fn player(&self) -> Option<ObjectId> {
        self.player
    }

    /// How many casts are outstanding. **Never a send gate** — it is here to be
    /// measured, not consulted (§3.10.7).
    pub fn outstanding(&self) -> usize {
        self.open.len()
    }

    /// The client sent a cast. `RemoveSpell` is not one and opens no window.
    pub fn note_sent(&mut self, action: MagicAction) {
        if !action.is_cast() {
            return;
        }
        if !self.open.is_empty() {
            self.sent_while_outstanding += 1;
        }
        self.open.push_back(OpenCast::new(action));
    }

    /// The cast a server message belongs to: **the oldest still awaiting its
    /// `UseDone`** (§6H `[C]`'s attribution rule).
    fn current(&mut self) -> Option<&mut OpenCast> {
        self.open.front_mut()
    }

    /// One decoded §3.10 magic-band message. Returns `true` if it was attributed to an
    /// open cast.
    pub fn note_event(&mut self, ev: &MagicEvent) -> bool {
        let Some(cast) = self.current() else {
            return false;
        };
        match ev {
            MagicEvent::WeenieError { error } => cast.refusals.push(*error),
            MagicEvent::WeenieErrorWithString { error, .. } => cast.refusals.push(*error),
            // A cast's words are `chat_type` 0x11; the same opcode carries ordinary
            // speech and emotes, which are not this cast's.
            MagicEvent::HearSpeech { chat_type: t, .. } if *t == chat_type::MAGIC_CASTING => {
                cast.spoke = true
            }
            MagicEvent::TextboxString { chat_type: t, .. } if *t == chat_type::MAGIC => {
                cast.result_line = true
            }
            _ => return false,
        }
        true
    }

    /// One q10 effect (§3.10.5). The `gid` is the only thing that says whose it is, so
    /// `PS_Fizzle` is attributed **only** when it names the local player.
    pub fn note_effect(&mut self, e: &CastEffect) -> bool {
        let player = self.player;
        let Some(cast) = self.current() else {
            return false;
        };
        let CastEffect::PlayScriptType { gid, script, .. } = e else {
            return false;
        };
        match *script {
            pscript::PS_LAUNCH => cast.launched = true,
            pscript::PS_EXPLODE => cast.exploded = true,
            pscript::PS_FIZZLE if player.is_some_and(|p| p.raw() == *gid) => {
                cast.self_fizzle = true
            }
            _ => return false,
        }
        true
    }

    /// A §3.9 combat notification arrived — war-spell damage or a death.
    ///
    /// **The event is `ac-combat`'s and is not re-decoded here**: it arrives already
    /// typed, and all this does is attribute it to the cast in flight. §3.10.8's
    /// routing claim rests on the dispatch having no magic case that touches damage,
    /// not on this count, which the corpus makes tiny (418 casts) because its casters
    /// are buffers.
    pub fn note_combat_event(&mut self, _ev: &CombatEvent) -> bool {
        match self.current() {
            Some(cast) => {
                cast.combat_events += 1;
                true
            }
            None => false,
        }
    }

    /// `0x01C7 UseDone` — **the terminator, and not a magic message**.
    ///
    /// Closes the oldest open cast, or counts an item use if nothing is open. This is
    /// the whole of "never key *cast done* on `0x01C7`": the opcode alone does not
    /// say, and `result` is 0 even for a refused cast.
    pub fn note_use_done(&mut self, result: u32) -> Option<ClosedCast> {
        match self.open.pop_front() {
            Some(cast) => Some(ClosedCast { cast, result }),
            None => {
                self.use_done_with_no_cast += 1;
                None
            }
        }
    }

    /// Convenience for a caller already decoding §3.8's answers: routes `0x01C7` here
    /// and ignores everything else in that band.
    pub fn note_answer(&mut self, a: &ItemAnswer) -> Option<ClosedCast> {
        match a {
            ItemAnswer::UseDone { result } => self.note_use_done(*result),
            _ => None,
        }
    }
}

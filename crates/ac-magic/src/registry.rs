//! `CEnchantmentRegistry` — the live enchantment registry.
//!
//! `specs/net/messages-inbound.md` §3.11, driven by `ac-proto::magicevents`' eight
//! events and seeded by the login `0x0013 PlayerDescription`
//! (`types/qualities.md` §3.6.5, decoded by `ac-object`).
//!
//! ## The registry is not a message-local list
//!
//! It is a sub-object of the `CACQualities` blob, and **the login packet delivers the
//! whole thing while the eight events amend it thereafter**. A client that implements
//! the events but not the login set starts every session empty and never recovers; a
//! client that implements the login set but not the events shows a snapshot frozen at
//! login. [`EnchantmentRegistry::replace_from_login`] is the first half and
//! [`EnchantmentRegistry::apply`] the second.
//!
//! ## The five laws a re-implementation gets wrong by default
//!
//! 1. **Do NOT de-duplicate by category on insert.** Two enchantments of the same
//!    `_spell_category` — Strength III and Strength VI — *both live in the registry*.
//!    The choice happens at **read** time ([`EnchantmentRegistry::effective`]), per
//!    category, and the loser is still there when the winner is removed. A client that
//!    de-dups on insert drops the weaker buff permanently, and it does not come back.
//! 2. **An add is refresh / restack / insert, tried in that order** — and *restack is
//!    the common path*, not refresh: the server almost always bumps the key's high
//!    half, so exact-key refresh is the rarest of the three (5,119 against 49,707
//!    restacks and 205,659 inserts). The restack test is gated on **both** durations
//!    being strictly positive, which is what makes a permanent record never restack
//!    and never displace one.
//! 3. **Expiry is server-driven ONLY.** The transitive closure of all eight
//!    dispatchers is 185 functions and the *only* one that reads the clock is
//!    `Enchantment::UnPack`, rebasing the two offsets as it parses. An enchantment
//!    leaves the registry **only** because a message said so. A local timer will
//!    desynchronise, and there is no resync: `0x02C4` is never sent, so the only way
//!    back is a fresh `0x0013`. [`EnchantmentRegistry::remaining`] exists for the
//!    countdown a UI *draws*; nothing here consumes it.
//! 4. **A purge does not empty the registry.** Both purges walk the mult and add
//!    lists **only**, and skip anything permanent — so cooldowns survive, and so does
//!    vitae. Dying gives you vitae and the purge that comes with the death must not
//!    remove it.
//! 5. **A removal key removes at most ONE entry**, searched vitae → cooldown → mult →
//!    add and stopping at the first hit. A key that matches nothing is not an error;
//!    88.8 % of captured keys name something the model holds, and 95.1 % once the
//!    registry was seeded from a login set — the residue is captures that opened
//!    mid-session, not a defect in the law.
//!
//! Verified by `cargo xtask parity magic-event`.

use std::collections::BTreeMap;

use ac_proto::magicevents::{Enchantment, MagicEvent};

use crate::book::SpellBook;
use crate::enums::SPELL_INDEX_BENEFICIAL;
use crate::vocab::{route, Slot};

/// What an arriving record did to the registry (§3.11.6.2), reported so a caller — and
/// the parity census — can tell the three paths apart without inspecting the lists.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum UpdateOutcome {
    /// The parity gate refused it: **silently discarded**, no list, no error, no line.
    Discarded,
    /// One or more entries with the **whole same `_id`** were overwritten. The walk
    /// does not stop at the first.
    Refreshed,
    /// The first live entry sharing the **low 16 bits** was overwritten — the server
    /// bumped the layer and this is the same buff again.
    Restacked,
    /// Inserted at the **head** of its list.
    Inserted,
    /// Overwrote the single vitae slot, unconditionally.
    Vitae,
}

/// Which slot a removal key hit, if any (§3.11.6.3).
pub type RemovalHit = Option<Slot>;

/// `CEnchantmentRegistry` — three lists and one slot.
///
/// The field order is the **pack** order `qualities.md` §3.6.5 uses and §3.11.6 names:
/// mult, add, cooldown, *then* vitae, even though vitae's header bit is lower.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct EnchantmentRegistry {
    mult: Vec<Enchantment>,
    add: Vec<Enchantment>,
    cooldown: Vec<Enchantment>,
    vitae: Option<Enchantment>,
    /// The two running counts. Recomputed, never carried — see
    /// [`EnchantmentRegistry::recount`].
    helpful: u32,
    harmful: u32,
    /// The DAT spell table's `CSpellBase::_bitfield` (+0x18) per spell id — what
    /// `UpdateSpellTotals` reads to file an entry helpful or harmful (`enums.md` §7.5.1
    /// finding 16). Handed in by [`EnchantmentRegistry::set_spell_table`]; item EF1.
    spell_bits: BTreeMap<u32, u32>,
}

impl EnchantmentRegistry {
    pub fn new() -> EnchantmentRegistry {
        EnchantmentRegistry::default()
    }

    pub fn multiplicative(&self) -> &[Enchantment] {
        &self.mult
    }
    pub fn additive(&self) -> &[Enchantment] {
        &self.add
    }
    pub fn cooldowns(&self) -> &[Enchantment] {
        &self.cooldown
    }

    /// **`CEnchantmentRegistry::OnCooldown(key, &remaining)`** (`types/appraisal.md` §3.13.2
    /// item 2, `ui/widgets.md` §4.2.1 (d); item LK1): the cooldown list's entry whose
    /// `id & 0xFFFF` equals `key & 0xFFFF`; remaining = `duration + start_time − now`. Remaining
    /// ≤ 0 → the entry is REMOVED from the list and the answer is "not on cooldown" (`None`);
    /// else `Some(remaining)`. The one place a duration is evaluated against the clock.
    pub fn on_cooldown(&mut self, key: u32, now: f64) -> Option<f64> {
        let i = self
            .cooldown
            .iter()
            .position(|e| e.id & 0xFFFF == key & 0xFFFF)?;
        let e = &self.cooldown[i];
        let remaining = e.duration + e.start_time - now;
        if remaining <= 0.0 {
            self.cooldown.remove(i);
            return None;
        }
        Some(remaining)
    }
    pub fn vitae(&self) -> Option<&Enchantment> {
        self.vitae.as_ref()
    }
    /// The helpful / harmful tally, recomputed from the **mult and add lists only** —
    /// cooldowns and vitae are in neither total (§3.11.8).
    pub fn counts(&self) -> (u32, u32) {
        (self.helpful, self.harmful)
    }

    /// Hand the registry the DAT spell table the tally files by (`enums.md` §7.5.1:
    /// `UpdateSpellTotals` reads `CSpellBase::_bitfield`, never the record), and recount.
    pub fn set_spell_table(&mut self, book: &SpellBook) {
        self.set_spell_bits(book.spells().map(|s| (s.id, s.base.bitfield)));
    }

    /// Empty every slot and both counts, keeping the spell table (a DAT, not the
    /// character's state) — what a return to character selection does to the registry.
    pub fn clear(&mut self) {
        let spell_bits = std::mem::take(&mut self.spell_bits);
        *self = EnchantmentRegistry {
            spell_bits,
            ..EnchantmentRegistry::default()
        };
    }

    /// [`EnchantmentRegistry::set_spell_table`] from bare `(spell id, _bitfield)` pairs.
    pub fn set_spell_bits(&mut self, bits: impl IntoIterator<Item = (u32, u32)>) {
        self.spell_bits = bits.into_iter().collect();
        self.recount();
    }

    /// Every entry the registry holds, in pack order.
    pub fn all(&self) -> impl Iterator<Item = &Enchantment> {
        self.mult
            .iter()
            .chain(&self.add)
            .chain(&self.cooldown)
            .chain(self.vitae.iter())
    }

    pub fn len(&self) -> usize {
        self.mult.len() + self.add.len() + self.cooldown.len() + usize::from(self.vitae.is_some())
    }
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// The list a slot names. **`None` for `Vitae`**, which is a single record and not
    /// a list at all — the one asymmetry in §3.11.6's shape, made explicit here so no
    /// caller can silently get the mult list instead.
    fn list(&self, slot: Slot) -> Option<&Vec<Enchantment>> {
        match slot {
            Slot::Multiplicative => Some(&self.mult),
            Slot::Additive => Some(&self.add),
            Slot::Cooldown => Some(&self.cooldown),
            Slot::Vitae => None,
        }
    }

    fn list_mut(&mut self, slot: Slot) -> Option<&mut Vec<Enchantment>> {
        match slot {
            Slot::Multiplicative => Some(&mut self.mult),
            Slot::Additive => Some(&mut self.add),
            Slot::Cooldown => Some(&mut self.cooldown),
            Slot::Vitae => None,
        }
    }

    // --- §3.11.6.2: add, refresh, restack --------------------------------------------

    /// Apply one arriving record (§3.11.6.1 + §3.11.6.2).
    ///
    /// Routing comes first and **can drop the record entirely** — that is
    /// [`UpdateOutcome::Discarded`], and it is the branch a client omits because no
    /// real server exercises it.
    pub fn update(&mut self, e: &Enchantment) -> UpdateOutcome {
        let Some(slot) = route(e.stat_mod.kind) else {
            return UpdateOutcome::Discarded;
        };
        if slot == Slot::Vitae {
            // Outside all of it: the single slot is overwritten unconditionally.
            self.vitae = Some(*e);
            return UpdateOutcome::Vitae;
        }

        // 1. Refresh: EVERY entry whose whole `_id` matches. The walk does not stop
        //    at the first, so a list that somehow holds two takes both.
        let Some(list) = self.list_mut(slot) else {
            return UpdateOutcome::Discarded;
        };
        let mut refreshed = false;
        for slot_e in list.iter_mut() {
            if slot_e.id == e.id {
                *slot_e = *e;
                refreshed = true;
            }
        }
        if refreshed {
            return UpdateOutcome::Refreshed;
        }

        // 2. Restack: the FIRST entry sharing the low 16 bits — but only when BOTH
        //    durations are strictly positive. A permanent record never restacks and
        //    never displaces one; it always falls through to the insert.
        if e.duration > 0.0 {
            if let Some(slot_e) = list
                .iter_mut()
                .find(|x| x.spell_id() == e.spell_id() && x.duration > 0.0)
            {
                *slot_e = *e;
                return UpdateOutcome::Restacked;
            }
        }

        // 3. Insert at the HEAD, and bump the helpful/harmful count.
        list.insert(0, *e);
        self.recount();
        UpdateOutcome::Inserted
    }

    // --- §3.11.6.3: removal ------------------------------------------------------------

    /// Remove **at most one** entry named by `key`, searched in the fixed order
    /// **vitae (exact `_id`) → cooldown → mult → add** and stopping at the first hit.
    ///
    /// Returns which slot it came out of, or `None` — a key that matches nothing is
    /// not an error, and 11.2 % of captured keys legitimately match nothing because
    /// the capture opened after the enchantment was applied.
    pub fn remove(&mut self, key: u32) -> RemovalHit {
        if self.vitae.is_some_and(|v| v.id == key) {
            self.vitae = None;
            self.recount();
            return Some(Slot::Vitae);
        }
        for slot in [Slot::Cooldown, Slot::Multiplicative, Slot::Additive] {
            let list = self
                .list_mut(slot)
                .expect("the three list slots are not Vitae");
            if let Some(i) = list.iter().position(|e| e.id == key) {
                list.remove(i);
                self.recount();
                return Some(slot);
            }
        }
        None
    }

    // --- §3.11.6.4: the purges ---------------------------------------------------------

    /// `0x02C6 PurgeEnchantments` — drop every **temporary** entry from the mult and
    /// add lists. Returns how many went.
    ///
    /// It does **not** empty the registry, it does **not** clear vitae, and it does
    /// **not** reset cooldowns.
    pub fn purge(&mut self) -> usize {
        self.purge_lists(false)
    }

    /// `0x0312 PurgeBadEnchantments` — the same walk, sparing anything the *record*
    /// flags `Beneficial` (§7.5.1's wire bit, not the spell table's).
    pub fn purge_bad(&mut self) -> usize {
        self.purge_lists(true)
    }

    fn purge_lists(&mut self, spare_beneficial: bool) -> usize {
        let before = self.mult.len() + self.add.len();
        for list in [&mut self.mult, &mut self.add] {
            list.retain(|e| {
                // Permanent survives either purge -- the marker is compared by bit
                // pattern, because the client compares against a global holding -1.0.
                e.is_permanent()
                    || (spare_beneficial
                        && e.stat_mod.kind & crate::vocab::enchantment_type::BENEFICIAL != 0)
            });
        }
        self.recount();
        before - (self.mult.len() + self.add.len())
    }

    // --- §3.11.8: the login set ---------------------------------------------------------

    /// Seed the whole registry from a login `0x0013 PlayerDescription`.
    ///
    /// **This REPLACES, slot by slot — it does not merge.** A header bit that is clear
    /// *destroys* the slot it names, and a bit that is set refills it through an
    /// unpacker whose first action is to flush what is there. So a second
    /// `PlayerDescription` in one session leaves the registry holding exactly what the
    /// blob carried and nothing else; a client that unions the two doubles every entry.
    ///
    /// Pass `None` for a slot the header bit left clear. The tally is **recomputed**,
    /// not carried — over the mult and add lists only.
    ///
    /// `cur_time` is `Timer::cur_time` at the moment the PlayerDescription is read: every
    /// record is rebased with it as it lands (`net/messages-inbound.md` §3.11.2, item ES1).
    pub fn replace_from_login(
        &mut self,
        mult: Option<&[Enchantment]>,
        add: Option<&[Enchantment]>,
        cooldown: Option<&[Enchantment]>,
        vitae: Option<&Enchantment>,
        cur_time: f64,
    ) {
        let stamped = |l: Option<&[Enchantment]>| -> Vec<Enchantment> {
            l.unwrap_or(&[])
                .iter()
                .map(|e| {
                    let mut e = *e;
                    e.rebase(cur_time);
                    e
                })
                .collect()
        };
        self.mult = stamped(mult);
        self.add = stamped(add);
        self.cooldown = stamped(cooldown);
        self.vitae = vitae.map(|e| {
            let mut e = *e;
            e.rebase(cur_time);
            e
        });
        self.recount();
    }

    /// §3.11.8: zero both running counts and recount by walking **the mult and add
    /// lists only**. A client keeping such a tally must do the same or it will drift.
    ///
    /// Each entry is filed the way `UpdateSpellTotals` files it (`enums.md` §7.5.1
    /// finding 16, item EF1): mask `_id` to its low 16 bits, reject `0x8000` and up
    /// (a rejected id is invisible in the counts), and read the **DAT** spell's
    /// `SpellIndex::Beneficial 0x4` — set → helpful, clear → harmful. The record's
    /// wire `Beneficial_EnchantmentType 0x02000000` is the bad-purge's test alone
    /// ([`EnchantmentRegistry::purge_bad`]); the two bits disagree on live servers.
    ///
    /// STATED (`net/messages-inbound.md` §3.11.6.3 "The tally, precisely", A·R500; item
    /// PCRE3 closes EF1's STOP): a resolvable id the table does not hold is in neither total,
    /// in or out (`GetSpellBase` null → return 0), and the vitae slot is outside the tally in,
    /// out and on the recount — this recount matches both.
    fn recount(&mut self) {
        let (mut helpful, mut harmful) = (0u32, 0u32);
        for e in self.mult.iter().chain(&self.add) {
            if !e.spell_id_is_resolvable() {
                continue;
            }
            match self.spell_bits.get(&u32::from(e.spell_id())) {
                Some(bits) if bits & SPELL_INDEX_BENEFICIAL != 0 => helpful += 1,
                Some(_) => harmful += 1,
                None => {}
            }
        }
        self.helpful = helpful;
        self.harmful = harmful;
    }

    // --- driving it from the wire --------------------------------------------------------

    /// Apply one decoded §3.11 event. Returns `None` for a message outside the eight.
    ///
    /// `0x02C3`/`0x02C7` and `0x02C5`/`0x02C8` land here identically: **Remove and
    /// Dispel are one code path**, and the flag that separates them only decides
    /// whether the client writes *"… has expired."* to the chat scroll
    /// (`MagicEvent::removal_is_announced`). The registry effect is the same.
    ///
    /// `cur_time` is `Timer::cur_time` when the message is read: each applied record is
    /// rebased with it before it lands (§3.11.2's `Enchantment::UnPack`, item ES1).
    pub fn apply(&mut self, ev: &MagicEvent, cur_time: f64) -> Option<RegistryEffect> {
        match ev {
            MagicEvent::MagicUpdateEnchantment(_)
            | MagicEvent::MagicUpdateMultipleEnchantments(_) => Some(RegistryEffect::Updated(
                ev.applied()
                    .iter()
                    .map(|e| {
                        let mut e = *e;
                        e.rebase(cur_time);
                        self.update(&e)
                    })
                    .collect(),
            )),
            MagicEvent::MagicRemoveEnchantment { .. }
            | MagicEvent::MagicDispelEnchantment { .. }
            | MagicEvent::MagicRemoveMultipleEnchantments(_)
            | MagicEvent::MagicDispelMultipleEnchantments(_) => Some(RegistryEffect::Removed(
                // In wire order, once per key.
                ev.removal_keys().iter().map(|k| self.remove(*k)).collect(),
            )),
            MagicEvent::MagicPurgeEnchantments => Some(RegistryEffect::Purged(self.purge())),
            MagicEvent::MagicPurgeBadEnchantments => Some(RegistryEffect::Purged(self.purge_bad())),
            _ => None,
        }
    }

    // --- §3.11.6.5: reading it back ------------------------------------------------------

    /// The same-category duel, run at **read** time over one list (§3.11.6.5).
    ///
    /// Per `_spell_category`, keep one: **the incumbent wins iff its `_power_level` is
    /// greater, or the power levels are equal and its `_start_time` is later.**
    /// Otherwise the challenger replaces it.
    ///
    /// The whole point is that this happens *here* and not at insert time: the loser
    /// is still in the list, so when the winner is removed the loser comes back, as it
    /// does in the real client. The duel is reachable only from the two read-side
    /// walkers and never from the update path.
    ///
    /// The `_start_time` comparison uses the **wire** value, which is legitimate
    /// because both sides were rebased by the same `Timer::cur_time`: adding a
    /// constant to both sides of a `>` changes nothing.
    /// `CEnchantmentRegistry::GetEnchantmentsInEffect` (`ui/panels.md` §6.15 "The row set",
    /// `net/messages-inbound.md` §3.11.6.5, A·R541): `_mult_list` then `_add_list`, each head
    /// to tail (never the cooldowns, never vitae), every entry duelled into ONE shared list
    /// keyed on `_spell_category` — the incumbent wins iff its `_power_level` is greater, or
    /// equal with a strictly later `_start_time`; otherwise (a full tie included) it is
    /// removed and the candidate appended at the tail. Caster, duration and source list are
    /// never read. The effects panel's rows are these survivors.
    pub fn in_effect(&self) -> Vec<Enchantment> {
        let mut out: Vec<Enchantment> = Vec::new();
        for candidate in self.mult.iter().chain(&self.add) {
            match out.iter().position(|w| w.category == candidate.category) {
                None => out.push(*candidate),
                Some(i) => {
                    let incumbent = out[i];
                    let incumbent_wins = incumbent.power_level > candidate.power_level
                        || (incumbent.power_level == candidate.power_level
                            && incumbent.start_time > candidate.start_time);
                    if !incumbent_wins {
                        out.remove(i);
                        out.push(*candidate);
                    }
                }
            }
        }
        out
    }

    pub fn effective(&self, slot: Slot) -> Vec<Enchantment> {
        let Some(list) = self.list(slot) else {
            // Vitae is one record; there is nothing to duel.
            return self.vitae.iter().copied().collect();
        };
        let mut winners: Vec<Enchantment> = Vec::new();
        for challenger in list {
            match winners
                .iter_mut()
                .find(|w| w.category == challenger.category)
            {
                None => winners.push(*challenger),
                Some(incumbent) => {
                    let incumbent_wins = incumbent.power_level > challenger.power_level
                        || (incumbent.power_level == challenger.power_level
                            && incumbent.start_time > challenger.start_time);
                    if !incumbent_wins {
                        *incumbent = *challenger;
                    }
                }
            }
        }
        winners
    }

    /// `CEnchantmentRegistry::CullEnchantmentsFromList(list, mask, id, out)`, called on
    /// `_mult_list` then `_add_list` into ONE `out` (`types/character.md` §3.3.1 step 2,
    /// §3.8.1's match table, A·R376) — what all three stat passes apply. Each list is
    /// walked once, in order; a record is kept when `_smod.type & mask` is non-zero
    /// **and** it is `MultipleStat` (`_smod.key` not read), or `_smod.key == id`, or
    /// [`affects_attack_skills`] / [`affects_defense_skills`] holds for `id` — tested in
    /// that order. Each kept record duels what is already gathered, same
    /// `_spell_category` (§3.11.6.5, the [`Self::effective`] law), so a `_add_list`
    /// record duels the multipliers gathered before it.
    pub fn cull(&self, mask: u32, id: u32) -> Vec<Enchantment> {
        use crate::vocab::{affects_attack_skills, affects_defense_skills, enchantment_type as t};
        let mut out: Vec<Enchantment> = Vec::new();
        for e in self.mult.iter().chain(&self.add) {
            let kind = e.stat_mod.kind;
            let kept = kind & mask != 0
                && (kind & t::MULTIPLE_STAT != 0
                    || e.stat_mod.key == id
                    || affects_attack_skills(kind, id)
                    || affects_defense_skills(kind, id));
            if !kept {
                continue;
            }
            match out.iter_mut().find(|w| w.category == e.category) {
                None => out.push(*e),
                Some(incumbent) => {
                    let incumbent_wins = incumbent.power_level > e.power_level
                        || (incumbent.power_level == e.power_level
                            && incumbent.start_time > e.start_time);
                    if !incumbent_wins {
                        *incumbent = *e;
                    }
                }
            }
        }
        out
    }

    /// The seconds left on an entry, for a UI countdown **only**.
    ///
    /// `unpacked_at` is the `Timer::cur_time` the record was *parsed* at — the value
    /// §3.11.2's two `f64` offsets are rebased against, and the only reason the caller
    /// must supply it: the wire carries an offset, not a timestamp, so a record alone
    /// cannot say when it started.
    ///
    /// `None` for a permanent one. **Nothing in this crate consumes this, and nothing
    /// may**: §3.11.7 is explicit that an enchantment leaves the registry only because
    /// a message said so, and a client that expires a buff on this number will
    /// desynchronise with no way to resync. The one place the real client evaluates a
    /// duration against the clock is `CEnchantmentRegistry::OnCooldown`, which walks
    /// the cooldown list for two UI widgets and sends nothing.
    pub fn remaining(e: &Enchantment, unpacked_at: f64, now: f64) -> Option<f64> {
        if e.is_permanent() {
            None
        } else {
            Some(e.start_time_at(unpacked_at) + e.duration - now)
        }
    }

    /// [`EnchantmentRegistry::remaining`] off the STORED stamp — the record's own
    /// [`Enchantment::start_time`], rebased when it was read (item ES1): `start + duration −
    /// now`. What the effects windows show.
    pub fn remaining_stored(e: &Enchantment, now: f64) -> Option<f64> {
        if e.is_permanent() {
            None
        } else {
            Some(e.start_time + e.duration - now)
        }
    }
}

/// What one §3.11 event did (`EnchantmentRegistry::apply`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RegistryEffect {
    /// One outcome per record in the message, in wire order.
    Updated(Vec<UpdateOutcome>),
    /// One hit-or-miss per key, in wire order.
    Removed(Vec<RemovalHit>),
    /// How many entries the purge dropped.
    Purged(usize),
}

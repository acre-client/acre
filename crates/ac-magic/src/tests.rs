//! The M8 wire-layer laws, one test per finding.
//!
//! `vocab.rs` carries the vocabulary's own tests; these are the two stateful trees —
//! the enchantment registry (`messages-inbound.md` §3.11) and the spellbook quality
//! (§3.10.7) — plus the send path and the cast-sequence reflection (§3.10).
//!
//! Everything here is unit-scale and needs no fixtures. The corpus-scale evidence is
//! `cargo xtask parity magic-action magic-event`.

use ac_proto::answers::ItemAnswer;
use ac_proto::magic::MagicAction;
use ac_proto::magicevents::{CastEffect, Enchantment, MagicEvent, StatMod, INVALID_TIME};
use ac_proto::wire::PString;
use ac_types::ObjectId;

use crate::cast::{CastModel, CastRefusal};
use crate::registry::{EnchantmentRegistry, RegistryEffect, UpdateOutcome};
use crate::spellbook::{Spellbook, SpellbookChange};
use crate::vocab::{chat_type, enchantment_type as t, pscript, weenie_error, Slot};

// --- builders -------------------------------------------------------------------------

/// A record with an explicit key, family, routing word, power and duration. Everything
/// a §3.11.6 law turns on and nothing else.
fn e(id: u32, category: u16, kind: u32, power: i32, duration: f64) -> Enchantment {
    Enchantment {
        id,
        category,
        version: 1,
        power_level: power,
        start_time_wire: 0.0,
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
            value: 10.0,
        },
        spell_set_id: Some(0),
    }
}

/// `_id` from its two halves, the way the server builds it.
fn key(layer: u16, spell: u16) -> u32 {
    ((layer as u32) << 16) | spell as u32
}

/// The commonest routing word on the wire: Beneficial · Additive · SingleStat ·
/// Attribute (76,290 records).
const ADD: u32 = 0x0200_9001;
/// Beneficial · Multiplicative · SingleStat · Float (68,777 records).
const MULT: u32 = 0x0200_5008;
/// Cooldown, and nothing else (9,774 records).
const COOL: u32 = t::COOLDOWN;
/// The one vitae word (2,883 records).
const VITAE: u32 = 0x00A0_6012;

// --- §3.11.6.2: add / refresh / restack ------------------------------------------------

#[test]
fn an_add_inserts_one_enchantment_at_its_layer() {
    let mut r = EnchantmentRegistry::new();
    assert_eq!(
        r.update(&e(key(1, 0x0823), 331, ADD, 4, 1800.0)),
        UpdateOutcome::Inserted
    );
    assert_eq!(r.additive().len(), 1);
    assert_eq!(r.multiplicative().len(), 0);
    assert_eq!(r.cooldowns().len(), 0);
    assert!(r.vitae().is_none());
    assert_eq!(r.additive()[0].layer(), 1);
    assert_eq!(r.additive()[0].spell_id(), 0x0823);
    // Inserted at the HEAD: a second, different spell goes in front.
    r.update(&e(key(1, 0x0824), 332, ADD, 4, 1800.0));
    assert_eq!(r.additive()[0].spell_id(), 0x0824);
    assert_eq!(r.len(), 2);
}

#[test]
fn a_refresh_updates_duration_in_place_and_does_not_grow_the_list() {
    // Path 1: EVERY entry whose whole `_id` matches is overwritten.
    let mut r = EnchantmentRegistry::new();
    r.update(&e(key(1, 0x0823), 331, ADD, 4, 1800.0));
    assert_eq!(
        r.update(&e(key(1, 0x0823), 331, ADD, 4, 3600.0)),
        UpdateOutcome::Refreshed
    );
    assert_eq!(r.additive().len(), 1, "a refresh must not insert");
    assert_eq!(r.additive()[0].duration, 3600.0);
}

#[test]
fn a_restack_replaces_the_live_copy_when_the_server_bumps_the_layer() {
    // Path 2, and §3.11.6.2's point: the server almost always bumps the high half, so
    // this -- not the exact-key refresh -- is what keeps one live copy of a spell.
    // Measured: 49,707 restacks against 5,119 refreshes.
    let mut r = EnchantmentRegistry::new();
    r.update(&e(key(1, 0x0823), 331, ADD, 4, 1800.0));
    assert_eq!(
        r.update(&e(key(2, 0x0823), 331, ADD, 4, 1800.0)),
        UpdateOutcome::Restacked
    );
    assert_eq!(r.additive().len(), 1, "the layer bump is the SAME buff");
    assert_eq!(r.additive()[0].layer(), 2);
}

#[test]
fn a_permanent_record_never_restacks_and_never_displaces_one() {
    // The duration condition on step 2 is the subtle one, and slightly over half the
    // traffic is permanent -- so getting it wrong collapses half the registry.
    let mut r = EnchantmentRegistry::new();
    r.update(&e(key(1, 0x0823), 331, ADD, 4, INVALID_TIME));

    // An arriving permanent takes path 3 even though a same-spell entry is present.
    assert_eq!(
        r.update(&e(key(2, 0x0823), 331, ADD, 4, INVALID_TIME)),
        UpdateOutcome::Inserted
    );
    assert_eq!(
        r.additive().len(),
        2,
        "permanents pile up rather than displace"
    );

    // And an arriving TEMPORARY does not displace a permanent either: the incumbent's
    // own duration must be strictly positive too.
    assert_eq!(
        r.update(&e(key(3, 0x0823), 331, ADD, 4, 1800.0)),
        UpdateOutcome::Inserted
    );
    assert_eq!(r.additive().len(), 3);
}

#[test]
fn the_parity_gate_discards_a_record_into_nothing_at_all() {
    // §3.11.6.1: an even count of {Cooldown, Additive, Multiplicative} -- no list, no
    // slot, no error, no chat line. No real server sends one, which is exactly why a
    // client that omits the gate looks right forever.
    let mut r = EnchantmentRegistry::new();
    for kind in [
        t::ADDITIVE | t::MULTIPLICATIVE | t::SINGLE_STAT | t::INT, // two
        t::BENEFICIAL | t::SINGLE_STAT | t::SKILL,                 // none
    ] {
        assert_eq!(
            r.update(&e(key(1, 0x0823), 331, kind, 4, 60.0)),
            UpdateOutcome::Discarded
        );
    }
    assert!(r.is_empty(), "a discarded record reached a list");
}

#[test]
fn routing_puts_each_record_in_the_slot_its_type_word_names() {
    let mut r = EnchantmentRegistry::new();
    assert_eq!(
        r.update(&e(key(1, 1), 1, ADD, 1, 60.0)),
        UpdateOutcome::Inserted
    );
    assert_eq!(
        r.update(&e(key(1, 2), 2, MULT, 1, 60.0)),
        UpdateOutcome::Inserted
    );
    assert_eq!(
        r.update(&e(key(1, 0x8001), 3, COOL, 1, 60.0)),
        UpdateOutcome::Inserted
    );
    assert_eq!(
        r.update(&e(key(0, 0x029A), 4, VITAE, 1, 60.0)),
        UpdateOutcome::Vitae
    );
    assert_eq!(r.additive().len(), 1);
    assert_eq!(r.multiplicative().len(), 1);
    assert_eq!(r.cooldowns().len(), 1);
    assert!(r.vitae().is_some());
    // The vitae slot is a single record, overwritten unconditionally -- no list, no
    // refresh test, no restack test.
    assert_eq!(
        r.update(&e(key(0, 0x029A), 4, VITAE, 9, 120.0)),
        UpdateOutcome::Vitae
    );
    assert_eq!(r.vitae().unwrap().power_level, 9);
    assert_eq!(r.len(), 4);
}

// --- §3.11.6.3: removal -----------------------------------------------------------------

#[test]
fn a_remove_drops_exactly_that_spell_and_nothing_else() {
    let mut r = EnchantmentRegistry::new();
    r.update(&e(key(1, 0x0823), 331, ADD, 4, 1800.0));
    r.update(&e(key(1, 0x0824), 332, ADD, 4, 1800.0));
    r.update(&e(key(1, 0x0825), 333, MULT, 4, 1800.0));

    assert_eq!(r.remove(key(1, 0x0823)), Some(Slot::Additive));
    assert_eq!(r.additive().len(), 1);
    assert_eq!(r.additive()[0].spell_id(), 0x0824);
    assert_eq!(r.multiplicative().len(), 1);
    // A key that matches nothing is not an error.
    assert_eq!(r.remove(key(9, 0x0823)), None);
    assert_eq!(r.len(), 2);
}

#[test]
fn the_whole_dword_is_the_identity_so_a_layer_bump_is_a_different_key() {
    // §3.11.3: "compare 32 bits or you will remove the wrong entry."
    let mut r = EnchantmentRegistry::new();
    r.update(&e(key(1, 0x0823), 331, ADD, 4, INVALID_TIME));
    r.update(&e(key(2, 0x0823), 331, ADD, 4, INVALID_TIME));
    assert_eq!(r.additive().len(), 2);
    assert_eq!(r.remove(key(2, 0x0823)), Some(Slot::Additive));
    assert_eq!(r.additive().len(), 1);
    assert_eq!(
        r.additive()[0].layer(),
        1,
        "a 16-bit compare removed the wrong one"
    );
}

#[test]
fn removal_searches_vitae_then_cooldown_then_mult_then_add_and_stops() {
    // The order is fixed and a key removes at most one entry. Give the same key to
    // every slot and check each removal comes out of the next one down the order.
    let k = key(0, 0x0100);
    let mut r = EnchantmentRegistry::new();
    r.update(&e(k, 1, ADD, 1, 60.0));
    r.update(&e(k, 1, MULT, 1, 60.0));
    r.update(&e(k, 1, COOL, 1, 60.0));
    r.update(&e(k, 1, VITAE, 1, 60.0));
    assert_eq!(r.len(), 4);
    assert_eq!(r.remove(k), Some(Slot::Vitae));
    assert_eq!(r.remove(k), Some(Slot::Cooldown));
    assert_eq!(r.remove(k), Some(Slot::Multiplicative));
    assert_eq!(r.remove(k), Some(Slot::Additive));
    assert_eq!(r.remove(k), None);
}

#[test]
fn remove_and_dispel_do_the_same_thing_to_the_registry() {
    // §3.11.4: one code path; the flag only changes whether the client speaks.
    let k = key(1, 0x0823);
    let mut a = EnchantmentRegistry::new();
    let mut b = EnchantmentRegistry::new();
    for r in [&mut a, &mut b] {
        r.update(&e(k, 331, ADD, 4, 1800.0));
    }
    a.apply(&MagicEvent::MagicRemoveEnchantment { key: k }, 0.0);
    b.apply(&MagicEvent::MagicDispelEnchantment { key: k }, 0.0);
    assert_eq!(a, b);
    assert!(a.is_empty());

    assert_eq!(
        MagicEvent::MagicRemoveEnchantment { key: k }.removal_is_announced(),
        Some(true)
    );
    assert_eq!(
        MagicEvent::MagicDispelEnchantment { key: k }.removal_is_announced(),
        Some(false)
    );
}

#[test]
fn a_key_list_runs_once_per_key_in_wire_order() {
    let mut r = EnchantmentRegistry::new();
    r.update(&e(key(1, 1), 1, ADD, 1, 60.0));
    r.update(&e(key(1, 2), 2, MULT, 1, 60.0));
    let effect = r
        .apply(
            &MagicEvent::MagicDispelMultipleEnchantments(vec![key(1, 2), key(9, 9), key(1, 1)]),
            0.0,
        )
        .expect("an enchantment event");
    assert_eq!(
        effect,
        RegistryEffect::Removed(vec![Some(Slot::Multiplicative), None, Some(Slot::Additive)])
    );
    assert!(r.is_empty());
}

// --- §3.11.6.4: the purges ----------------------------------------------------------------

#[test]
fn a_purge_spares_the_cooldowns_vitae_and_everything_permanent() {
    // Three things a client will otherwise get wrong: a purge does not empty the
    // registry, does not clear vitae (dying GIVES you vitae, and the purge that comes
    // with the death must not remove it), and does not reset cooldowns.
    let mut r = EnchantmentRegistry::new();
    r.update(&e(key(1, 1), 1, ADD, 1, 60.0)); // temporary add
    r.update(&e(key(1, 2), 2, ADD, 1, INVALID_TIME)); // permanent add
    r.update(&e(key(1, 3), 3, MULT, 1, 60.0)); // temporary mult
    r.update(&e(key(1, 0x8001), 4, COOL, 1, 60.0)); // cooldown
    r.update(&e(key(0, 0x029A), 5, VITAE, 1, 60.0)); // vitae

    assert_eq!(r.purge(), 2);
    assert_eq!(r.additive().len(), 1, "the permanent add survived");
    assert!(r.additive()[0].is_permanent());
    assert_eq!(r.multiplicative().len(), 0);
    assert_eq!(r.cooldowns().len(), 1, "a purge does not reset cooldowns");
    assert!(r.vitae().is_some(), "a purge does not clear vitae");
}

#[test]
fn purge_bad_spares_the_records_own_beneficial_bit_and_the_plain_purge_does_not() {
    // §7.5.1: the bit the purge asks is the WIRE one (0x02000000), not
    // `SpellIndex::Beneficial` (0x4) on the spell table.
    let harmful = ADD & !t::BENEFICIAL;
    assert_ne!(ADD & t::BENEFICIAL, 0);
    assert_eq!(harmful & t::BENEFICIAL, 0);

    let mut bad = EnchantmentRegistry::new();
    let mut all = EnchantmentRegistry::new();
    for r in [&mut bad, &mut all] {
        r.update(&e(key(1, 1), 1, ADD, 1, 60.0)); // beneficial
        r.update(&e(key(1, 2), 2, harmful, 1, 60.0)); // not
    }
    assert_eq!(bad.purge_bad(), 1);
    assert_eq!(bad.additive().len(), 1);
    assert_ne!(bad.additive()[0].stat_mod.kind & t::BENEFICIAL, 0);

    assert_eq!(all.purge(), 2);
    assert!(all.is_empty());
}

// --- §3.11.6.5: the read-time duel ----------------------------------------------------------

#[test]
fn the_same_category_duel_is_read_time_so_the_loser_comes_back() {
    // The practical consequence of NOT de-duplicating on insert: when the stronger
    // buff is removed the weaker one returns, as it does in the real client. A client
    // that de-dups at insert loses it forever.
    let mut r = EnchantmentRegistry::new();
    let weak = e(key(1, 0x0100), 331, ADD, 3, INVALID_TIME);
    let strong = e(key(1, 0x0101), 331, ADD, 6, INVALID_TIME);
    r.update(&weak);
    r.update(&strong);
    assert_eq!(r.additive().len(), 2, "both live in the registry");

    let winners = r.effective(Slot::Additive);
    assert_eq!(winners.len(), 1, "one per category at read time");
    assert_eq!(winners[0].power_level, 6);

    r.remove(strong.id);
    let winners = r.effective(Slot::Additive);
    assert_eq!(winners.len(), 1);
    assert_eq!(
        winners[0].power_level, 3,
        "the weaker buff did not come back"
    );
}

#[test]
fn the_duel_breaks_a_power_tie_on_the_later_start_time() {
    let mut r = EnchantmentRegistry::new();
    let mut older = e(key(1, 0x0100), 331, ADD, 5, INVALID_TIME);
    older.start_time_wire = -100.0;
    older.rebase(0.0);
    let mut newer = e(key(1, 0x0101), 331, ADD, 5, INVALID_TIME);
    newer.start_time_wire = -1.0;
    newer.rebase(0.0);
    r.update(&older);
    r.update(&newer);
    let winners = r.effective(Slot::Additive);
    assert_eq!(winners.len(), 1);
    assert_eq!(winners[0].start_time_wire, -1.0);
    // Different categories never duel at all.
    let mut r2 = EnchantmentRegistry::new();
    r2.update(&e(key(1, 0x0100), 331, ADD, 5, INVALID_TIME));
    r2.update(&e(key(1, 0x0101), 332, ADD, 5, INVALID_TIME));
    assert_eq!(r2.effective(Slot::Additive).len(), 2);
}

// --- §3.11.8: the login set -------------------------------------------------------------------

#[test]
fn the_login_set_rebuilds_the_whole_registry_and_replaces_rather_than_merges() {
    // A header bit that is CLEAR destroys the slot it names; a bit that is SET refills
    // it through an unpacker that flushes first. A client that unions the two doubles
    // every entry.
    let mut r = EnchantmentRegistry::new();
    r.update(&e(key(1, 1), 1, ADD, 1, 60.0));
    r.update(&e(key(1, 2), 2, MULT, 1, 60.0));
    r.update(&e(key(1, 0x8001), 3, COOL, 1, 60.0));
    r.update(&e(key(0, 0x029A), 4, VITAE, 1, 60.0));
    assert_eq!(r.len(), 4);

    let add = [e(key(5, 9), 9, ADD, 1, 60.0)];
    r.replace_from_login(None, Some(&add), None, None, 0.0);
    assert_eq!(r.additive().len(), 1);
    assert_eq!(r.additive()[0].layer(), 5);
    assert_eq!(r.multiplicative().len(), 0, "a clear bit DESTROYS its slot");
    assert_eq!(r.cooldowns().len(), 0);
    assert!(r.vitae().is_none());
    assert_eq!(r.len(), 1, "the login set replaced, it did not merge");
}

#[test]
fn the_helpful_harmful_tally_is_recomputed_over_the_mult_and_add_lists_only() {
    // §3.11.8: cooldowns and vitae are in neither total, and the counts are recounted
    // rather than carried -- so a client keeping a running delta will drift.
    // Item EF1 (`enums.md` §7.5.1 finding 16): each entry is filed by the DAT spell's
    // `SpellIndex::Beneficial 0x4`, never the record's wire bit -- spell 1 arrives
    // WITHOUT the wire bit and spell 2 WITH it, and the table decides both.
    use crate::enums::SPELL_INDEX_BENEFICIAL as DAT_BENEFICIAL;
    let wire_harmful = ADD & !t::BENEFICIAL;
    let mut r = EnchantmentRegistry::new();
    r.set_spell_bits([
        (1, DAT_BENEFICIAL),
        (2, 0),
        (3, DAT_BENEFICIAL),
        (0x029A, 0),
    ]);
    r.update(&e(key(1, 1), 1, wire_harmful, 1, 60.0));
    r.update(&e(key(1, 2), 2, ADD, 1, 60.0));
    r.update(&e(key(1, 3), 3, MULT, 1, 60.0));
    r.update(&e(key(1, 0x8001), 4, COOL, 1, 60.0));
    r.update(&e(key(0, 0x029A), 5, VITAE, 1, 60.0));
    assert_eq!(r.counts(), (2, 1));
    r.remove(key(1, 2));
    assert_eq!(r.counts(), (2, 0));
    // The cooldown and vitae never entered either total.
    r.remove(key(1, 0x8001));
    r.remove(key(0, 0x029A));
    assert_eq!(r.counts(), (2, 0));
}

#[test]
fn expiry_is_never_local_the_countdown_is_only_a_number() {
    // §3.11.7: the registry has no clock. `remaining` is display arithmetic and
    // nothing in this crate consumes it -- an entry leaves only because a message
    // said so.
    let temp = e(key(1, 1), 1, ADD, 1, 60.0);
    let perm = e(key(1, 2), 2, ADD, 1, INVALID_TIME);
    let mut r = EnchantmentRegistry::new();
    r.update(&temp);
    r.update(&perm);

    // Unpacked at t=1000, now t=2000: the temporary one is long "over".
    assert_eq!(
        EnchantmentRegistry::remaining(&temp, 1000.0, 2000.0),
        Some(-940.0)
    );
    assert_eq!(EnchantmentRegistry::remaining(&perm, 1000.0, 2000.0), None);
    // …and it is still in the registry, because nothing removed it.
    assert_eq!(r.len(), 2);
}

// --- §3.10.7: the spellbook quality ------------------------------------------------------------

#[test]
fn the_spellbook_adds_and_removes_and_a_remove_of_an_unheld_spell_is_not_an_error() {
    let mut b = Spellbook::new();
    assert_eq!(
        b.apply(&MagicEvent::MagicUpdateSpell { spell_id: 2083 }),
        Some(SpellbookChange::Learned(2083))
    );
    assert!(b.knows(2083));
    assert_eq!(
        b.apply(&MagicEvent::MagicUpdateSpell { spell_id: 2083 }),
        Some(SpellbookChange::Relearned(2083))
    );
    assert_eq!(b.len(), 1);
    assert_eq!(
        b.apply(&MagicEvent::MagicRemoveSpell { spell_id: 2083 }),
        Some(SpellbookChange::Forgotten(2083))
    );
    assert!(!b.knows(2083));
    assert_eq!(
        b.apply(&MagicEvent::MagicRemoveSpell { spell_id: 2083 }),
        Some(SpellbookChange::NotHeld(2083))
    );
    // An enchantment message is not the spellbook's.
    assert_eq!(b.apply(&MagicEvent::MagicPurgeEnchantments), None);
}

#[test]
fn the_spellbook_is_seeded_from_the_login_blobs_own_map() {
    // §3.10.7: the spellbook is a QUALITY. Seeding from the blob's map is what stops
    // this being a second source of truth beside it.
    use ac_object::qualities::SpellBookPage;
    let mut login = std::collections::BTreeMap::new();
    login.insert(
        157u32,
        SpellBookPage::Retail {
            casting_likelihood: 0.0,
        },
    );
    login.insert(
        2083u32,
        SpellBookPage::Retail {
            casting_likelihood: 0.0,
        },
    );
    let mut b = Spellbook::from_login(&login);
    assert_eq!(b.len(), 2);
    assert!(b.knows(157) && b.knows(2083));
    b.remove(157);
    assert_eq!(b.ids().collect::<Vec<_>>(), vec![2083]);
}

// --- §3.10.3 / §3.10.4: the send path --------------------------------------------------------

/// A one-spell book built through `ac-dat`'s own record type, so the send path is
/// asked of a real [`crate::Spell`] rather than a stand-in.
mod send {
    use super::*;
    use crate::cast::{decide, CastDecision, Caster};
    use crate::enums::SPELL_INDEX_SELF_TARGETED;
    use crate::SpellBook;
    use ac_dat::spell::{MetaSpell, MetaSpellTail, SpellBase, SpellComponentTable, SpellTable};

    /// Nibble-swap, the on-disk string obfuscation (`spell.md` §3.8).
    fn swap(s: &str) -> Vec<u8> {
        s.bytes().map(|b| b.rotate_left(4)).collect()
    }

    /// A spell whose formula's terminating talisman gives `target_type`, and whose
    /// `_bitfield` is `flags`. The formula slots are stored `id + key`, so they are
    /// encrypted here exactly as the DAT stores them.
    ///
    /// **The talisman goes in slot 4, and slots 0..=4 must all be non-zero.**
    /// `GetTargetingType` scans from slot **5** while non-zero and classifies the slot
    /// *before* the one that stopped it, so a five-component formula is classified by
    /// slot 4 — and `SpellFormula::Complete` (slots 0..=4 non-zero) is what makes the
    /// spell read its formula rather than answer 0 (`ui/panels.md` §6.4.2.2 (d)). A fixture with
    /// fewer than five slots silently exercises the other branch.
    fn spell(id: u32, flags: u32, talisman: u32, lead: &[u32; 4]) -> SpellBase {
        let name = swap("S");
        let desc = swap("D");
        let key = crate::formula_key(&name, &desc);
        let mut slots = [0u32; 8];
        for (i, &c) in lead.iter().enumerate() {
            slots[i] = c.wrapping_add(key);
        }
        slots[4] = talisman.wrapping_add(key);
        SpellBase {
            name,
            desc,
            school: 2,
            icon_id: ac_types::DataId(0),
            category: 331,
            bitfield: flags,
            base_mana: 10,
            base_range_constant: 0.0,
            base_range_mod: 0.0,
            power: 1,
            spell_economy_mod: 1.0,
            formula_version: 1,
            component_loss: 0.0,
            meta_spell: MetaSpell {
                spell_type: 1,
                spell_id: id,
                tail: MetaSpellTail::None,
            },
            comps: slots,
            caster_effect: 0,
            target_effect: 0,
            fizzle_effect: 0,
            recovery_interval: 0.0,
            recovery_amount: 0.0,
            display_order: 0,
            non_component_target_type: 0,
            mana_mod: 0,
        }
    }

    fn book(spells: Vec<(u32, SpellBase)>) -> SpellBook {
        SpellBook::new(
            SpellTable {
                table_size: 0x2000,
                spells,
                set_bucket_size_index: 1,
                sets: Vec::new(),
            },
            SpellComponentTable {
                table_size: 0x100,
                components: Vec::new(),
            },
        )
    }

    const ME: ObjectId = ObjectId(0x5000_0001);
    const OTHER: ObjectId = ObjectId(0x5000_0002);
    /// Ashwood Talisman -- `TYPE_ITEM_ENCHANTABLE_TARGET`, i.e. non-zero, i.e. targeted.
    const ASHWOOD: u32 = 0x39;
    /// Elder Talisman -- the one talisman that maps to 0, which is what "untargeted"
    /// means.
    const ELDER: u32 = 0x3A;

    fn caster(selected: Option<ObjectId>) -> Caster {
        Caster {
            player: Some(ME),
            selected,
            selected_facts: selected.map(|_| crate::cast::TargetFacts {
                object_type: !0,
                stack_size: 1,
                is_player: false,
                attackable: true,
                pet_owner: 0,
            }),
            components_required: false,
            formula: Default::default(),
        }
    }

    fn always_held(_: u32) -> bool {
        true
    }

    #[test]
    fn a_self_buff_is_a_targeted_cast_at_your_own_id() {
        // §3.10.3 site 1, the common case for the whole Life/Creature buff school --
        // and the default mistake is to send 0x0048 for it.
        let b = book(vec![(
            157,
            spell(157, SPELL_INDEX_SELF_TARGETED, ELDER, &[1, 2, 3, 4]),
        )]);
        assert_eq!(
            decide(&b, &caster(None), 157, &always_held),
            CastDecision::Send(MagicAction::CastTargetedSpell {
                target: ME,
                spell_id: 157
            })
        );
    }

    #[test]
    fn a_self_buff_with_no_player_object_yet_degrades_to_untargeted() {
        // §3.10.3 site 2: no SmartBox, so the target is 0, and a zero target is
        // exactly what routes to the untargeted sender.
        let b = book(vec![(
            157,
            spell(157, SPELL_INDEX_SELF_TARGETED, ELDER, &[1, 2, 3, 4]),
        )]);
        let c = Caster {
            player: None,
            ..caster(None)
        };
        assert_eq!(
            decide(&b, &c, 157, &always_held),
            CastDecision::Send(MagicAction::CastUntargetedSpell { spell_id: 157 })
        );
    }

    #[test]
    fn targeting_is_fixed_per_spell_not_by_whether_something_is_selected() {
        // §3.10.3: 881 spells only ever targeted, 24 only ever untargeted, 0 under
        // both. A client that decides from the selection disagrees on 24 spells.
        let b = book(vec![
            (1, spell(1, 0, ELDER, &[1, 2, 3, 4])), // formula target type 0 -> site 3
            (2, spell(2, 0, ASHWOOD, &[1, 2, 3, 4])), // non-zero -> site 4
        ]);
        // The untargeted one stays untargeted even with a selection.
        assert_eq!(
            decide(&b, &caster(Some(OTHER)), 1, &always_held),
            CastDecision::Send(MagicAction::CastUntargetedSpell { spell_id: 1 })
        );
        // The targeted one needs one, and refuses without.
        assert_eq!(
            decide(&b, &caster(Some(OTHER)), 2, &always_held),
            CastDecision::Send(MagicAction::CastTargetedSpell {
                target: OTHER,
                spell_id: 2
            })
        );
        assert_eq!(
            decide(&b, &caster(None), 2, &always_held),
            CastDecision::Refuse(CastRefusal::NoTarget)
        );
    }

    #[test]
    fn an_unknown_spell_id_sends_nothing_and_says_nothing() {
        let b = book(vec![(157, spell(157, 0, ASHWOOD, &[1, 2, 3, 4]))]);
        let d = decide(&b, &caster(Some(OTHER)), 999, &always_held);
        assert_eq!(d, CastDecision::Refuse(CastRefusal::UnknownSpell));
        assert_eq!(d.action(), None);
        assert!(
            !d.stops_movement(),
            "a refused cast never reached FreeHands…"
        );
        assert_eq!(CastRefusal::UnknownSpell.sentence(), None);
    }

    #[test]
    fn components_are_checked_only_when_the_server_says_they_are() {
        // §3.10.4 point 2: `PropertyBool` 68 is a SERVER-SENT quality. A client that
        // hard-codes "components required" is wrong on any server that clears it.
        let b = book(vec![(157, spell(157, 0, ASHWOOD, &[1, 2, 3, 4]))]);
        let none_held = |_: u32| false;

        let mut c = caster(Some(OTHER));
        c.components_required = false;
        assert!(matches!(
            decide(&b, &c, 157, &none_held),
            CastDecision::Send(_)
        ));

        c.components_required = true;
        assert_eq!(
            decide(&b, &c, 157, &none_held),
            CastDecision::Refuse(CastRefusal::MissingComponents)
        );
        assert_eq!(
            decide(&b, &c, 157, &always_held).action(),
            Some(MagicAction::CastTargetedSpell {
                target: OTHER,
                spell_id: 157
            })
        );
    }

    #[test]
    fn the_component_check_walks_the_decrypted_formula() {
        // §3.10.4 point 3: 8.1's obfuscated decode is load-bearing ON THE SEND PATH,
        // not just in the spellbook UI -- so the ids the check asks about must be the
        // decrypted ones, never the stored `id + key` words.
        let b = book(vec![(157, spell(157, 0, ASHWOOD, &[1, 2, 3, 4]))]);
        let s = b.spell(157).unwrap();
        assert_eq!(s.formula.components(), &[1, 2, 3, 4, ASHWOOD]);
        assert_ne!(s.base.comps[0], 1, "the stored slot really is encrypted");

        let asked = std::cell::RefCell::new(Vec::new());
        let mut c = caster(Some(OTHER));
        c.components_required = true;
        let _ = decide(&b, &c, 157, &|scid| {
            asked.borrow_mut().push(scid);
            true
        });
        assert_eq!(*asked.borrow(), vec![1, 2, 3, 4, ASHWOOD]);
    }

    #[test]
    fn a_cast_that_is_sent_stops_the_player_first() {
        // §3.10.4's last paragraph: `MaybeStopCompletely`, which surfaces as a
        // `MoveToState 0xF61C` immediately BEFORE the cast -- so a capture-driven test
        // expecting a bare cast sees the stop first. DERIVED, hence reported.
        let b = book(vec![(
            157,
            spell(157, SPELL_INDEX_SELF_TARGETED, ELDER, &[1, 2, 3, 4]),
        )]);
        assert!(decide(&b, &caster(None), 157, &always_held).stops_movement());
    }
}

// --- §3.10: the cast sequence, reflected ---------------------------------------------------

fn cast(spell_id: u32) -> MagicAction {
    MagicAction::CastTargetedSpell {
        target: ObjectId(0x5000_0002),
        spell_id,
    }
}

#[test]
fn there_is_no_cast_gate_so_several_casts_can_be_outstanding() {
    // §3.10.7: casting neither refuses nor defers. 77.6 % of real casts were sent
    // while an earlier one was unanswered -- adding a gate changes the traffic.
    let mut m = CastModel::new();
    m.note_sent(cast(1));
    m.note_sent(cast(2));
    m.note_sent(cast(3));
    assert_eq!(m.outstanding(), 3);
    assert_eq!(m.sent_while_outstanding, 2);
    // They close oldest-first.
    assert_eq!(m.note_use_done(0).unwrap().cast.action, cast(1));
    assert_eq!(m.note_use_done(0).unwrap().cast.action, cast(2));
    assert_eq!(m.outstanding(), 1);
}

#[test]
fn remove_spell_opens_no_cast_window() {
    // It is a `CM_Magic` sender on the same frame and it is not a cast.
    let mut m = CastModel::new();
    m.note_sent(MagicAction::RemoveSpell { spell_id: 157 });
    assert_eq!(m.outstanding(), 0);
}

#[test]
fn a_use_done_with_nothing_open_is_an_item_use_not_a_cast() {
    // §3.10.2: 446,773 of 1,882,765 `0x01C7` on the wire close no cast at all. A
    // client that treats every one as "my cast finished" ends casts it never started.
    let mut m = CastModel::new();
    assert!(m.note_use_done(0).is_none());
    assert_eq!(m.use_done_with_no_cast, 1);
    assert!(m.note_answer(&ItemAnswer::UseDone { result: 0 }).is_none());
    assert_eq!(m.use_done_with_no_cast, 2);
}

#[test]
fn the_fizzle_is_an_error_code_and_the_terminator_still_reads_zero() {
    // §3.10.3: the fizzle is `0x028A` with error 1026 -- not a flag, not a field, not
    // an opcode. And §3.10.2: the UseDone that closes it carries 0, so a client
    // reading only `UseDone.result` sees every cast succeed.
    let mut m = CastModel::new();
    m.note_sent(cast(157));
    assert!(m.note_event(&MagicEvent::WeenieError {
        error: weenie_error::FIZZLED
    }));
    let closed = m.note_use_done(0).expect("a cast was open");
    assert!(closed.cast.fizzled());
    assert!(closed.cast.refused());
    assert_eq!(
        closed.result, 0,
        "the refusal is the separate, earlier 0x028A"
    );
}

#[test]
fn a_refusal_with_code_29_is_normal_traffic_and_not_a_fizzle() {
    // 89.3 % of all `0x028A` -- the server serialising casts the client never gated.
    let mut m = CastModel::new();
    m.note_sent(cast(157));
    m.note_event(&MagicEvent::WeenieError {
        error: weenie_error::TOO_BUSY,
    });
    let closed = m.note_use_done(0).unwrap();
    assert!(closed.cast.refused());
    assert!(!closed.cast.fizzled());
    assert!(!weenie_error::CLIENT_OWNED.contains(&weenie_error::TOO_BUSY));
}

#[test]
fn the_fizzle_animation_is_attributed_only_when_it_names_the_local_player() {
    // §3.10.9: the statement and the animation of one event arrive on two different
    // dispatchers, and the q10 one carries no "this is yours" marker but the gid.
    // 91.5 % of fizzles carry both; the `0x028A` reading is the one that needs no id.
    let mine = 0x5000_0001;
    let mut m = CastModel::new();
    m.note_sent(cast(157));
    // With no PlayerCreate seen yet, even the player's own fizzle cannot be claimed.
    assert!(!m.note_effect(&CastEffect::PlayScriptType {
        gid: mine,
        script: pscript::PS_FIZZLE,
        speed: 1.0
    }));

    m.set_player(ObjectId(mine));
    assert!(m.note_effect(&CastEffect::PlayScriptType {
        gid: mine,
        script: pscript::PS_FIZZLE,
        speed: 1.0
    }));
    // Somebody else's fizzle is not ours.
    let mut m2 = CastModel::new();
    m2.set_player(ObjectId(mine));
    m2.note_sent(cast(157));
    assert!(!m2.note_effect(&CastEffect::PlayScriptType {
        gid: 0x5000_00FF,
        script: pscript::PS_FIZZLE,
        speed: 1.0
    }));
    assert!(!m2.note_use_done(0).unwrap().cast.self_fizzle);
}

#[test]
fn only_the_magic_chat_types_belong_to_a_cast() {
    // §3.10.4: `0x02BB` is the general local-speech message and spellcasting is its
    // dominant use -- 93.1 % at 0x11, against plain speech and emotes that are not
    // this cast's.
    let mut m = CastModel::new();
    m.note_sent(cast(157));
    assert!(!m.note_event(&MagicEvent::HearSpeech {
        words: PString::new("hello"),
        speaker: PString::new("Xy"),
        speaker_id: 1,
        chat_type: chat_type::SPEECH,
    }));
    assert!(m.note_event(&MagicEvent::HearSpeech {
        words: PString::new("Malar Ealoi"),
        speaker: PString::new("Xy"),
        speaker_id: 1,
        chat_type: chat_type::MAGIC_CASTING,
    }));
    assert!(m.note_event(&MagicEvent::TextboxString {
        text: PString::new("You cast …"),
        chat_type: chat_type::MAGIC,
    }));
    let c = m.note_use_done(0).unwrap().cast;
    assert!(c.spoke && c.result_line);
}

#[test]
fn a_server_message_belongs_to_the_oldest_cast_still_awaiting_its_use_done() {
    // §6H [C]'s attribution rule, which is what makes a windowed measurement of an
    // ungated sender well-defined at all.
    let mut m = CastModel::new();
    m.note_sent(cast(1));
    m.note_sent(cast(2));
    m.note_event(&MagicEvent::WeenieError { error: 1026 });
    let first = m.note_use_done(0).unwrap();
    assert_eq!(first.cast.action, cast(1));
    assert!(first.cast.fizzled());
    let second = m.note_use_done(0).unwrap();
    assert_eq!(second.cast.action, cast(2));
    assert!(!second.cast.fizzled());
}

#[test]
fn war_spell_damage_is_attributed_but_never_re_decoded_here() {
    // §3.10.8: damage and death route through §3.9's own events. This model counts
    // them and reads not one of their fields.
    use ac_proto::combatevents::CombatEvent;
    let mut m = CastModel::new();
    m.note_sent(cast(157));
    assert!(m.note_combat_event(&CombatEvent::AttackerNotification {
        defender: PString::new("Drudge"),
        damage_type: 2,
        percent: 0.5,
        damage: 40,
        critical: 0,
        conditions: 0,
    }));
    assert_eq!(m.note_use_done(0).unwrap().cast.combat_events, 1);
}

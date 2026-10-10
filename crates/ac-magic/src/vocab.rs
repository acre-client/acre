//! The **wire-side** half of the magic vocabulary — `specs/types/enums.md` §7.4
//! (the enchantment words) and §7.5 (the three things called a filter), plus the
//! handful of numbers `messages-{in,out}bound.md` §3.10/§3.11 name that belong to no
//! other module.
//!
//! [`crate::enums`] is the DAT-side half (§7.1–§7.3): schools, `SpellType`,
//! `SpellIndex`, the component id spaces. Nothing in there crosses the wire. Every
//! constant *here* does.
//!
//! ## What §7.4/§7.5 make non-obvious, and this module therefore makes explicit
//!
//! - **`_smod.type` routes the record, and it can silently discard it.** An arriving
//!   enchantment is accepted only if an **odd** number of {`Cooldown`, `Additive`,
//!   `Multiplicative`} is set — none of the three, or exactly two, and the record goes
//!   nowhere: no list, no slot, no error, no chat line. Not one of the 262,919
//!   captured records fails the gate, so a client that omits it looks correct forever
//!   and then disagrees silently with a server that gets a flag wrong.
//!   [`enchantment_type::is_accepted`] is that gate; [`route`] is the four-way test
//!   behind it, and its **order is Vitae, Cooldown, Multiplicative, Additive**, first
//!   match wins — a record flagged both Vitae and Additive is vitae.
//! - **The stat-kind byte is a mask, not a singleton — but only once.** 429,593 of
//!   442,250 records set exactly one of the eight; the **2,883 that set two are all
//!   vitae** (`SecondAtt | Skill`), because vitae moves a secondary attribute *and*
//!   every skill. A validator that requires a named singleton rejects every vitae
//!   record.
//! - **A cooldown carries no stat kind at all** — `0x01000000` alone, no
//!   Additive/Multiplicative, no Beneficial. It reaches its list only because the
//!   parity gate counts `Cooldown` as one of the three.
//! - **There are two `Beneficial` flags and they are not the same bit.**
//!   [`enchantment_type::BENEFICIAL`] (`0x02000000`) lives on the *record* and is what
//!   `0x0312 PurgeBad` spares; `SpellIndex::Beneficial` (`0x4`, [`crate::enums`])
//!   lives on the *spell table* and is what the effects panel and the helpful/harmful
//!   counts ask. A client that keeps one "beneficial" boolean will either purge the
//!   wrong entries or file them under the wrong tab.
//! - **`AffectsAttackSkills` / `AffectsDefenseSkills` are each a bit test AND a skill
//!   whitelist**, and neither list includes the two enchantment skills even though a
//!   cast is charged to them.
//! - **`SpellbookFilter` is not laid out school-then-level.** Void's bit sits *above*
//!   the nine level bits, so `mask & 0xF` is not "the schools" and a client that packs
//!   its own word in school order sends a mask retail reads as level filters.
//! - **`PScriptType` has no label strings in either build**, so the vocabulary is a
//!   *shape*: 156 members over `0x00..=0xAD` with a hole at `0x78..=0x89`. Every one
//!   of the 13,650,897 captured `0xF755` values is a member.

// --- §7.4: `EnchantmentTypeEnum` — `_smod.type`, at `Enchantment + 0x44` --------------

/// The `_smod.type` bits. Every one of the 28 distinct values on the wire decomposes
/// into these and nothing else (§7.4's table).
pub mod enchantment_type {
    // The stat kinds — `StatTypes_EnchantmentType` is `0xFF`, the OR of eight
    // singletons, and what `_smod.key` indexes.
    pub const ATTRIBUTE: u32 = 0x0000_0001;
    pub const SECOND_ATT: u32 = 0x0000_0002;
    pub const INT: u32 = 0x0000_0004;
    pub const FLOAT: u32 = 0x0000_0008;
    pub const SKILL: u32 = 0x0000_0010;
    pub const BODY_DAMAGE: u32 = 0x0000_0020;
    pub const BODY_DAMAGE_VARIANCE: u32 = 0x0000_0040;
    pub const BODY_ARMOR_VALUE: u32 = 0x0000_0080;
    /// The union of the eight above — a **mask**, and the vitae records set two of it.
    pub const STAT_TYPES: u32 = 0x0000_00FF;

    /// One quality, named by `_smod.key`.
    pub const SINGLE_STAT: u32 = 0x0000_1000;
    /// A family of qualities — every skill, every armour slot.
    pub const MULTIPLE_STAT: u32 = 0x0000_2000;

    /// Goes to `_mult_list`; `_smod.val` **multiplies** the quality.
    pub const MULTIPLICATIVE: u32 = 0x0000_4000;
    /// Goes to `_add_list`; `_smod.val` is **added** to the quality.
    pub const ADDITIVE: u32 = 0x0000_8000;

    /// `Enchantment::AffectsAttackSkills`' bit — and see [`super::affects_attack_skills`],
    /// because the bit alone is not the predicate.
    pub const ATTACK_SKILLS: u32 = 0x0001_0000;
    /// `Enchantment::AffectsDefenseSkills`' bit.
    pub const DEFENSE_SKILLS: u32 = 0x0002_0000;

    /// Seen only on the vitae records (`0x00A06012`).
    pub const ADDITIVE_DEGRADE: u32 = 0x0020_0000;

    /// Goes to the single `_vitae` slot.
    pub const VITAE: u32 = 0x0080_0000;
    /// Goes to `_cooldown_list`.
    pub const COOLDOWN: u32 = 0x0100_0000;
    /// **The record's own "is this a buff"** — what `0x0312 PurgeBadEnchantments`
    /// spares. Not `SpellIndex::Beneficial`, which is a different bit on a different
    /// structure read by different code (§7.5.1).
    pub const BENEFICIAL: u32 = 0x0200_0000;

    /// §3.11.6.1's gate, as the client's own three-term XOR over bits 24, 15 and 14:
    /// **an arriving enchantment is accepted only if an ODD number of `Cooldown`,
    /// `Additive` and `Multiplicative` is set.**
    ///
    /// Anything else — none of the three, or exactly two — is **silently discarded**.
    /// Zero of 262,919 captured records fail it, which is exactly why it is easy to
    /// leave out and impossible to notice missing.
    pub fn is_accepted(kind: u32) -> bool {
        let n = (kind & COOLDOWN != 0) as u32
            + (kind & ADDITIVE != 0) as u32
            + (kind & MULTIPLICATIVE != 0) as u32;
        n % 2 == 1
    }

    /// The union of every bit §7.4's decomposition names. A value outside this is a
    /// bit the spec does not know; §9.4 `[B1]` fails only on one outside `0xFF` in the
    /// stat byte, so this is offered as a *report*, not a decoder gate.
    pub const KNOWN: u32 = STAT_TYPES
        | SINGLE_STAT
        | MULTIPLE_STAT
        | MULTIPLICATIVE
        | ADDITIVE
        | ATTACK_SKILLS
        | DEFENSE_SKILLS
        | ADDITIVE_DEGRADE
        | VITAE
        | COOLDOWN
        | BENEFICIAL;
}

/// Which of `CEnchantmentRegistry`'s three lists (or its one slot) a record belongs
/// to (§3.11.6.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Slot {
    /// The single `_vitae` record, not a list. Overwritten unconditionally.
    Vitae,
    Cooldown,
    Multiplicative,
    Additive,
}

impl Slot {
    pub fn name(self) -> &'static str {
        match self {
            Slot::Vitae => "vitae",
            Slot::Cooldown => "cooldown",
            Slot::Multiplicative => "mult",
            Slot::Additive => "add",
        }
    }
}

/// §3.11.6.1: route a record by `_smod.type`, **behind the parity gate**.
///
/// `None` is the silent discard — no list, no slot, no error, no chat line. The four
/// tests are in the order the client makes them, **Vitae → Cooldown → Multiplicative
/// → Additive, first match wins**, which is why a record flagged both Vitae and
/// Additive is vitae and not additive.
///
/// **This is the client's rule, and it is not ACE's.** ACE routes by inspecting the
/// *spell*; the client routes purely on these four bits. The two agree on every
/// captured record — but only the client's rule can discard, so only the client's
/// rule reproduces retail when a server gets a flag wrong.
pub fn route(kind: u32) -> Option<Slot> {
    use enchantment_type as t;
    if !t::is_accepted(kind) {
        return None;
    }
    if kind & t::VITAE != 0 {
        Some(Slot::Vitae)
    } else if kind & t::COOLDOWN != 0 {
        Some(Slot::Cooldown)
    } else if kind & t::MULTIPLICATIVE != 0 {
        Some(Slot::Multiplicative)
    } else if kind & t::ADDITIVE != 0 {
        Some(Slot::Additive)
    } else {
        // Unreachable behind the parity gate: an odd count of the three means at
        // least one is set. Stated rather than `unwrap`ped so the invariant is
        // legible where it is relied on.
        None
    }
}

/// §7.4 finding 14: `Enchantment::AffectsAttackSkills` is **both** a bit test and a
/// skill-id whitelist. 199 records of 442,250 set one of the two bits.
///
/// Neither list includes 31 `CreatureEnchantment` or 32 `ItemEnchantment` — the client
/// does not count either enchantment school as an attack skill, even though
/// `InqSkillForSpell` charges casts to them.
pub const ATTACK_SKILL_IDS: [u32; 9] = [33, 34, 41, 43, 44, 45, 46, 47, 49];
/// The other half of finding 14. Disjoint from [`ATTACK_SKILL_IDS`].
pub const DEFENSE_SKILL_IDS: [u32; 4] = [6, 7, 15, 48];

/// `Enchantment::AffectsAttackSkills` — the bit **and** the whitelist.
pub fn affects_attack_skills(kind: u32, skill_id: u32) -> bool {
    kind & enchantment_type::ATTACK_SKILLS != 0 && ATTACK_SKILL_IDS.contains(&skill_id)
}

/// `Enchantment::AffectsDefenseSkills` — likewise.
pub fn affects_defense_skills(kind: u32, skill_id: u32) -> bool {
    kind & enchantment_type::DEFENSE_SKILLS != 0 && DEFENSE_SKILL_IDS.contains(&skill_id)
}

/// `EnchantmentVersion`: **two members and one value** — `Newest` and `SpellSetID` are
/// both `1`, so the enum's only real content is "≥ 1 means the `spell_set_id` tail is
/// present". Every one of the 442,250 captured records carries version 1.
pub const ENCHANTMENT_VERSION_NEWEST: u16 = 1;
/// The same number under its other name, kept because §7.4 requires the two members to
/// be equal and a reader meeting only one of them would not know that.
pub const ENCHANTMENT_VERSION_SPELL_SET_ID: u16 = 1;

// --- §7.5: the three things called a filter -------------------------------------------

/// §7.5.2 — the only filter that crosses the wire, on
/// `CM_Character::Event_SpellbookFilterEvent` (`0x0286`).
///
/// **The mask is not laid out school-then-level**: `VOID` sits *above* the nine level
/// bits, so the five school bits are not a contiguous field and `mask & 0xF` is not
/// "the schools" (finding 17). Every one of the 1,731 captured masks is a subset of
/// [`spellbook_filter::DEFAULT`].
pub mod spellbook_filter {
    pub const CREATURE: u32 = 0x0001;
    pub const ITEM: u32 = 0x0002;
    pub const LIFE: u32 = 0x0004;
    pub const WAR: u32 = 0x0008;
    pub const LEVEL_1: u32 = 0x0010;
    pub const LEVEL_2: u32 = 0x0020;
    pub const LEVEL_3: u32 = 0x0040;
    pub const LEVEL_4: u32 = 0x0080;
    pub const LEVEL_5: u32 = 0x0100;
    pub const LEVEL_6: u32 = 0x0200;
    pub const LEVEL_7: u32 = 0x0400;
    pub const LEVEL_8: u32 = 0x0800;
    pub const LEVEL_9: u32 = 0x1000;
    /// Above the level bits, not beside the other schools.
    pub const VOID: u32 = 0x2000;

    /// `Default_SpellbookFilter` — exactly the OR of the fourteen singletons.
    pub const DEFAULT: u32 = 0x3FFF;

    /// The bit that filters a school, by `_school` (`enums.md` §7.1). Note the
    /// numbering is the schools' own, not this mask's order.
    pub fn for_school(school: u32) -> Option<u32> {
        match school {
            1 => Some(WAR),
            2 => Some(LIFE),
            3 => Some(ITEM),
            4 => Some(CREATURE),
            5 => Some(VOID),
            _ => None,
        }
    }

    /// The bit for a spell level 1..9 — the level being
    /// `InqSpellLevelByRoughHeuristic`'s, a computed value with no stored field
    /// anywhere and nothing on the wire (finding 19).
    pub fn for_level(level: u32) -> Option<u32> {
        (1..=9).contains(&level).then(|| LEVEL_1 << (level - 1))
    }
}

// --- the numbers §3.10 / §3.11 name that belong to no other module ---------------------

/// §3.10.3's five refusal codes — the ones the client renders with **its own** UTF-16
/// literal, each occurring exactly once in each image, which is what ties the case to
/// the sentence without a symbol table.
pub mod weenie_error {
    /// *"You don't have all the components for this spell."* — nothing was cast.
    /// The server re-checks the components the client already checked before sending,
    /// and refuses 82,215 casts the client thought it could pay for.
    pub const NO_COMPONENTS: u32 = 1024;
    /// *"You don't have enough Mana to cast this spell."* — nothing was cast.
    pub const NOT_ENOUGH_MANA: u32 = 1025;
    /// **THE FIZZLE** — *"Your spell fizzled."* The cast ran, the mana is gone, the
    /// spell did not take. It is not a flag on any message, not a field, and not an
    /// opcode of its own: it is this code on `0x028A`.
    pub const FIZZLED: u32 = 1026;
    /// *"Your projectile spell mislaunched!"* — a War/Void cast whose projectile
    /// failed.
    pub const PROJECTILE_MISLAUNCHED: u32 = 1028;
    /// *"You are unprepared to cast a spell"* — the cast never started.
    pub const UNPREPARED: u32 = 1034;

    /// **The dominant refusal is none of the five: it is 29**, 89.3 % of all
    /// `0x028A`, and it is the *server* serialising casts the client never gated.
    /// It falls below `HandleFailureEvent`'s jump table and takes the shared default,
    /// so the client renders it through the by-number string table.
    ///
    /// A parity client must expect to be refused: three casts in four are answered
    /// `0x028A 29` → `0x01C7 0`, and that is **normal**. Treating it as a failure is
    /// wrong; so is adding a client-side cast gate to avoid it — retail has none, and
    /// adding one changes the traffic.
    pub const TOO_BUSY: u32 = 29;

    /// The five the client owns a sentence for.
    pub const CLIENT_OWNED: [u32; 5] = [
        NO_COMPONENTS,
        NOT_ENOUGH_MANA,
        FIZZLED,
        PROJECTILE_MISLAUNCHED,
        UNPREPARED,
    ];
}

/// `eChatTypes`, the four values §3.10 measures.
pub mod chat_type {
    /// Plain local speech.
    pub const SPEECH: u32 = 0x02;
    /// `eTextTypeMagic` — the cast's **result** line on `0xF7E0`.
    pub const MAGIC: u32 = 0x07;
    pub const EMOTE: u32 = 0x0C;
    /// `eTextTypeMagicCastingChannel` — the cast's **words** on `0x02BB`, 93.1 % of
    /// all captured `HearSpeech`.
    pub const MAGIC_CASTING: u32 = 0x11;
}

/// `PScriptType`, the `script` field of `0xF755 PlayScriptType` (§3.10.5).
///
/// **Neither build carries label strings for it**, so the vocabulary is read from the
/// 11.4186 PDB as a *shape* — **156 members over `0x00..=0xAD` with a hole at
/// `0x78..=0x89`** — and then gated on the wire, where every one of the 13,650,897
/// captured values over 128 distinct ids is a member. The corpus being 11.6096-era,
/// that is the evidence the 2015 build uses the same space.
pub mod pscript {
    /// A projectile spell has been launched.
    pub const PS_LAUNCH: i32 = 0x04;
    /// It has arrived.
    pub const PS_EXPLODE: i32 = 0x05;
    /// **The animation of the fizzle** `0x028A 1026` states — the statement and the
    /// picture of one event, arriving on two different dispatchers. A client may key
    /// on either; the `0x028A` is the better choice, because it does not require
    /// knowing the player's own object id.
    pub const PS_FIZZLE: i32 = 0x51;
    /// A portal or recall spell's two ends.
    pub const PS_PORTAL_ENTRY: i32 = 0x52;
    pub const PS_PORTAL_EXIT: i32 = 0x53;

    /// The top of the space.
    pub const MAX: i32 = 0xAD;
    /// The hole, inclusive at both ends.
    pub const HOLE: std::ops::RangeInclusive<i32> = 0x78..=0x89;
    /// How many members the shape leaves: `0xAE - 18`.
    pub const MEMBER_COUNT: usize = 156;

    /// Is `v` a `PScriptType` member? The shape, not a table — there is no table to
    /// have, in either image.
    pub fn is_member(v: i32) -> bool {
        (0..=MAX).contains(&v) && !HOLE.contains(&v)
    }
}

/// §3.10.4 point 2: `AreSpellComponentsRequired` reads **`PropertyBool` 68
/// `SpellComponentsRequired`** off the player's own `PlayerDesc` qualities.
///
/// It is a *server-sent quality*, so whether the client enforces components at all is
/// the server's call — a client that hard-codes "components required" is wrong on any
/// server that clears the bit.
pub const PROPERTY_BOOL_SPELL_COMPONENTS_REQUIRED: u32 = 68;

/// §3.10.6: entering spellcasting stance is `0x0053 ChangeCombatMode` with
/// `combat_mode = 8` (MAGIC) — the **same** message `messages-outbound.md` §3.9.4
/// specifies, with the same no-op suppression and the same `notify=false` path.
///
/// M8 adds cast actions, **not** a second stance message. Reuse `ac-combat`'s sender;
/// this constant exists so nobody re-derives the number. In the captures the stance is
/// entered 29,033 times against 1,450,057 casts — one entry per ~49 casts, which is
/// what "enter the stance once, cast from it many times" looks like on the wire.
pub const COMBAT_MODE_MAGIC: u32 = 8;

#[cfg(test)]
mod tests {
    use super::*;
    use enchantment_type as t;

    /// §7.4's own table — every distinct `_smod.type` on the wire, with the count and
    /// the bits §7.4 names for it. Used to check the decomposition, the parity gate
    /// and the routing all at once against real values rather than invented ones.
    const OBSERVED: [(u32, u64); 28] = [
        (0x0200_9010, 122_478),
        (0x0200_9001, 76_290),
        (0x0200_5008, 68_777),
        (0x0200_9004, 58_623),
        (0x0200_9008, 32_001),
        (0x0000_9004, 13_701),
        (0x0000_5008, 13_036),
        (0x0200_A080, 11_319),
        (0x0100_0000, 9_774),
        (0x0200_9002, 9_195),
        (0x0000_9010, 8_171),
        (0x0000_9001, 7_251),
        (0x0000_A080, 5_170),
        (0x00A0_6012, 2_883),
        (0x0200_5002, 1_971),
        (0x0000_5002, 690),
        (0x0000_9002, 355),
        (0x0001_8010, 126),
        (0x0000_9008, 98),
        (0x0000_5001, 74),
        (0x0200_A001, 74),
        (0x0002_8010, 73),
        (0x0200_A010, 40),
        (0x0000_6010, 28),
        (0x0200_5010, 27),
        (0x0000_A001, 20),
        (0x0000_5010, 3),
        (0x0000_A010, 2),
    ];

    #[test]
    fn every_observed_type_word_decomposes_into_named_bits() {
        // §7.4: 28 distinct values, every one a subset of the enum's union.
        for (v, _) in OBSERVED {
            assert_eq!(
                v & !t::KNOWN,
                0,
                "{v:#010x} carries a bit §7.4 does not name"
            );
        }
    }

    #[test]
    fn the_parity_gate_drops_none_of_the_observed_values() {
        // §6I [C] gates this at 0 of 262,919: a real server never sends a record the
        // real client discards. The gate exists for the one that does.
        for (v, _) in OBSERVED {
            assert!(t::is_accepted(v), "{v:#010x} would be silently discarded");
        }
        // …and it really does discard. Two of the three, and none of the three:
        assert!(!t::is_accepted(
            t::ADDITIVE | t::MULTIPLICATIVE | t::SINGLE_STAT | t::INT
        ));
        assert!(!t::is_accepted(t::BENEFICIAL | t::SINGLE_STAT | t::SKILL));
        assert!(!t::is_accepted(0));
        // All three set is odd, so it is accepted — the rule is parity, not "exactly one".
        assert!(t::is_accepted(
            t::ADDITIVE | t::MULTIPLICATIVE | t::COOLDOWN
        ));
    }

    #[test]
    fn routing_reproduces_the_measured_per_list_totals() {
        // §3.11.6.1: additive 211,584, multiplicative 39,178, cooldown 9,723,
        // vitae 2,434 over the 262,919 `0x02C2` records. §7.4's table is the same
        // population plus the login sets, so the *shape* is what is checked here:
        // that summing the observed type words by route gives §7.4's own split.
        let mut add = 0u64;
        let mut mult = 0u64;
        let mut cool = 0u64;
        let mut vitae = 0u64;
        for (v, n) in OBSERVED {
            match route(v) {
                Some(Slot::Additive) => add += n,
                Some(Slot::Multiplicative) => mult += n,
                Some(Slot::Cooldown) => cool += n,
                Some(Slot::Vitae) => vitae += n,
                None => panic!("{v:#010x} routed nowhere"),
            }
        }
        // §7.4's table read by route: the cooldown row is the single `0x01000000`,
        // and the vitae row the single `0x00A06012`.
        assert_eq!(cool, 9_774);
        assert_eq!(vitae, 2_883);
        assert_eq!(mult, 68_777 + 13_036 + 1_971 + 690 + 74 + 28 + 27 + 3);
        assert_eq!(
            add + mult + cool + vitae,
            OBSERVED.iter().map(|x| x.1).sum()
        );
    }

    #[test]
    fn vitae_wins_over_the_flags_it_also_carries() {
        // The one vitae word on the wire also sets Multiplicative (and
        // Additive_Degrade, which is a *different* bit from Additive -- 0x00200000
        // against 0x8000, and reading §7.4's "Additive_Degrade" column as "Additive"
        // is the obvious misread). First match wins and the order is Vitae first, so
        // a client testing Multiplicative first files every vitae record in the
        // mult list.
        let vitae = 0x00A0_6012;
        assert_ne!(vitae & t::MULTIPLICATIVE, 0);
        assert_ne!(vitae & t::ADDITIVE_DEGRADE, 0);
        assert_eq!(vitae & t::ADDITIVE, 0);
        assert_eq!(route(vitae), Some(Slot::Vitae));
    }

    #[test]
    fn a_cooldown_carries_no_stat_kind_at_all() {
        // §7.4 finding 13: `0x01000000` alone. All 9,774 look exactly like this and
        // no other record does.
        let cooldown = t::COOLDOWN;
        assert_eq!(cooldown & t::STAT_TYPES, 0);
        assert_eq!(
            cooldown & (t::ADDITIVE | t::MULTIPLICATIVE | t::BENEFICIAL),
            0
        );
        assert_eq!(route(cooldown), Some(Slot::Cooldown));
    }

    #[test]
    fn the_stat_byte_is_a_mask_and_only_vitae_sets_two_bits() {
        // §7.4 finding 12: 429,593 records set exactly one of the eight; the 2,883
        // that set two are all vitae (`SecondAtt | Skill` = 0x12). A validator that
        // requires a named singleton rejects every vitae record.
        for (v, _) in OBSERVED {
            let kinds = v & t::STAT_TYPES;
            let n = kinds.count_ones();
            if n > 1 {
                assert_eq!(
                    v & t::VITAE,
                    t::VITAE,
                    "{v:#010x} sets two kinds and is not vitae"
                );
                assert_eq!(kinds, t::SECOND_ATT | t::SKILL);
            }
        }
    }

    #[test]
    fn the_two_beneficial_flags_are_different_bits() {
        // §7.5.1 finding 16: the purge asks the RECORD, the UI and the running totals
        // ask the SPELL TABLE. One boolean for both purges the wrong entries.
        assert_ne!(t::BENEFICIAL, crate::enums::SPELL_INDEX_BENEFICIAL);
        assert_eq!(t::BENEFICIAL, 0x0200_0000);
        assert_eq!(crate::enums::SPELL_INDEX_BENEFICIAL, 0x0000_0004);
    }

    #[test]
    fn the_attack_and_defense_skill_sets_are_disjoint_and_exclude_the_enchantment_schools() {
        // §7.4 finding 14. 31 CreatureEnchantment / 32 ItemEnchantment are in neither,
        // even though `InqSkillForSpell` charges casts to them.
        for a in ATTACK_SKILL_IDS {
            assert!(!DEFENSE_SKILL_IDS.contains(&a));
        }
        for s in [31u32, 32] {
            assert!(!ATTACK_SKILL_IDS.contains(&s));
            assert!(!DEFENSE_SKILL_IDS.contains(&s));
        }
        // The bit alone is not the predicate, and neither is the id alone.
        assert!(affects_attack_skills(0x0001_8010, 34));
        assert!(!affects_attack_skills(0x0001_8010, 6));
        assert!(!affects_attack_skills(0x0000_8010, 34));
        assert!(affects_defense_skills(0x0002_8010, 15));
        assert!(!affects_defense_skills(0x0002_8010, 34));
    }

    #[test]
    fn the_spellbook_filter_is_not_laid_out_school_then_level() {
        use spellbook_filter as f;
        // §7.5.2 finding 17: Void sits above the nine level bits.
        const { assert!(f::VOID > f::LEVEL_9) };
        assert_ne!(
            f::DEFAULT & 0xF,
            f::CREATURE | f::ITEM | f::LIFE | f::WAR | f::VOID
        );
        // The default is exactly the OR of the fourteen singletons.
        let all = f::CREATURE
            | f::ITEM
            | f::LIFE
            | f::WAR
            | f::VOID
            | (1..=9)
                .map(|l| f::for_level(l).unwrap())
                .fold(0, |a, b| a | b);
        assert_eq!(all, f::DEFAULT);
        assert_eq!(f::for_school(5), Some(f::VOID));
        assert_eq!(f::for_school(0), None);
        assert_eq!(f::for_level(10), None);
        assert_eq!(f::for_level(0), None);
    }

    #[test]
    fn pscript_is_a_shape_with_exactly_156_members() {
        // §3.10.5: 156 members over 0x00..=0xAD with a hole at 0x78..=0x89, and no
        // label strings in either build to check them against.
        let n = (0..=pscript::MAX)
            .filter(|v| pscript::is_member(*v))
            .count();
        assert_eq!(n, pscript::MEMBER_COUNT);
        for v in [
            pscript::PS_LAUNCH,
            pscript::PS_EXPLODE,
            pscript::PS_FIZZLE,
            pscript::PS_PORTAL_ENTRY,
            pscript::PS_PORTAL_EXIT,
        ] {
            assert!(pscript::is_member(v), "{v:#x}");
        }
        assert!(!pscript::is_member(0x78));
        assert!(!pscript::is_member(0x89));
        assert!(pscript::is_member(0x77));
        assert!(pscript::is_member(0x8A));
        assert!(!pscript::is_member(0xAE));
        assert!(!pscript::is_member(-1));
    }

    #[test]
    fn the_version_enums_two_members_are_one_value() {
        // §7.4: `Newest` and `SpellSetID` are both 1, so the enum's only content is
        // "≥ 1 means the tail is present".
        assert_eq!(ENCHANTMENT_VERSION_NEWEST, ENCHANTMENT_VERSION_SPELL_SET_ID);
    }
}

//! Magic — the spellbook layer.
//!
//! Implemented strictly from `../specs/dat/spell.md` (roadmap 8.1) and
//! `../specs/types/enums.md` §7 (roadmap 8.5). The record *layouts* live in
//! `ac-dat::spell`; this crate is everything that turns those bytes into a
//! spell: the obfuscation, the vocabulary, and the queries the send path asks.
//!
//! ## The one thing to understand first
//!
//! **A spell's component list is obfuscated on disk, and so are its name and
//! description — and every one of those failures is silent.** The strings are
//! stored nibble-swapped, and the eight formula slots are stored as `id + key`
//! where the key is a hash of *the same record's own* two strings. A reader
//! that skips the swap gets mojibake **and** a formula that decrypts to
//! nothing, and the two failures look unrelated. [`text`] and [`formula_key`]
//! are that one place.
//!
//! ## What the specs make non-obvious, and this crate therefore makes explicit
//!
//! - **The string hash adds a *signed* char.** Nibble-swapping pushes roughly
//!   half of every string's bytes above `0x7F`, so an unsigned accumulator
//!   produces a different key for most spells and resolves essentially none of
//!   them — while still looking like working code.
//! - **The two moduli are not interchangeable.** The *description* hash is
//!   reduced by `0xBEADCF45` and the *name* hash by `0x12107680`. Swapping them
//!   is the obvious mistake and also resolves nothing.
//! - **There is no components → spell-id inversion, here or in the client.**
//!   6,078 spells share only 3,100 distinct component lists, so a sequence
//!   names a *family*, not a spell — and a cast sends an **id** anyway. This
//!   layer resolves a spell's OWN components for the send path
//!   ([`SpellBook::resolve`]), never the reverse.
//! - **The terminating talisman decides whether a spell is targeted.** Fourteen
//!   of the fifteen talismans map to an `ITEM_TYPE` mask; the Elder Talisman
//!   maps to `0`, and `0` is what "untargeted" means. `Formula::targeting_type`
//!   classifies *the slot before the one that stopped the scan*, which is the
//!   client's own off-by-one and is load-bearing.
//! - **SCID is not WCID.** A formula slot holds the component table's key; the
//!   object in your pack has a weenie class id, and the two are joined by
//!   DAT-resident maps the client image does not contain. Nothing here
//!   converts between them.
//!
//! ## Deliberately absent
//!
//! - **The per-caster formula re-roll** (`spell.md` §3.9 —
//!   `InqCustomizedSpellFormula` / `RandomizeVersion1/2/3`). It rewrites only
//!   taper slots, and §3.9 states its exact expressions only by reference to an
//!   RE-lane tool rather than in the spec text — so implementing it from `specs/`
//!   alone is not possible today. `InqScarabOnlyFormula` (the Infused
//!   augmentation's arm, item AG1) IS built: [`Spell::appropriate_formula`].
//! - **Mana and spell-level arithmetic the spec does not state as a formula.** Mana is
//!   reflected through M5's `Attribute_2nd` vital updates; nothing here subtracts it.
//!
//! ## The wire layer (C8.2 / C8.3)
//!
//! [`cast`] is the send path and the cast-sequence reflection, [`registry`] the
//! enchantment registry, [`spellbook`] the spellbook quality, and [`vocab`] the
//! wire-side vocabulary the three speak. Three rules run through all of them and are
//! worth stating once, here, where a reader meets them first:
//!
//! - **The client never rolls a fizzle.** Success is *decoded*, not decided — the
//!   fizzle is `0x028A WeenieError` with `error == 1026`, and there is no cast message
//!   at all (`ac_proto::magicevents`).
//! - **Mana is reflected, never subtracted locally.** It arrives as an
//!   `Attribute_2nd` key-6 update on M5's path.
//! - **Enchantment expiry is server-driven only.** Durations are carried for a
//!   *display* countdown; dropping a buff on a local timer desynchronises with no way
//!   to resync, because the full-registry event is never sent.

pub mod book;
pub mod cast;
pub mod enums;
pub mod formula;
pub mod registry;
pub mod spellbook;
pub mod text;
pub mod vocab;

#[cfg(test)]
mod tests;

pub use book::{Component, Spell, SpellBook};
pub use cast::{
    decide, object_compatible_with_spell_target_type, CastDecision, CastModel, CastRefusal, Caster,
    ClosedCast, Incompatible, OpenCast, TargetFacts,
};
pub use enums::{
    power_level_of_component, target_type_from_component_id, ComponentCategory, ComponentType,
    School, SpellType, SPELL_INDEX_KNOWN,
};
pub use formula::{decrypt, formula_key, Formula, DESC_MODULUS, NAME_MODULUS};
pub use registry::{EnchantmentRegistry, RegistryEffect, RemovalHit, UpdateOutcome};
pub use spellbook::{Spellbook, SpellbookChange};
pub use text::{compute_hash, text, unswap};
pub use vocab::{
    affects_attack_skills, affects_defense_skills, chat_type, enchantment_type, pscript, route,
    spellbook_filter, weenie_error, Slot, COMBAT_MODE_MAGIC,
    PROPERTY_BOOL_SPELL_COMPONENTS_REQUIRED,
};

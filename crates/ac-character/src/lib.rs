//! The character sheet — attributes, vitals, skills and the XP block.
//!
//! Implemented strictly from `../specs/types/character.md` (9.1). This crate adds
//! **no decode**: every byte it handles was already decoded by `ac-object` at M5.
//! What it adds is the *interpretation* M5 deliberately refused to guess —
//! `ac_object::registry`'s own note says the four `*Level` / `*AC` update forms are
//! "recorded in their own id-keyed maps, exactly as sent" because "the wire ids make
//! it genuinely ambiguous". `character.md` resolves that ambiguity by reading the
//! client, and this crate is that resolution.
//!
//! ## The three things it settles
//!
//! 1. **The six `Attribute_2nd` ids are three `(max, current)` pairs, odd then
//!    even** (§3.2): 1 Maximum Health / 2 Health, 3 Maximum Stamina / 4 Stamina,
//!    5 Maximum Mana / 6 Mana — and *both halves of one vital live in one
//!    [`ac_object::SecondaryAttribute`]*. So [`vital_slot`] collapses two ids onto
//!    one record and [`vital_is_maximum`] says which half of it the id names.
//! 2. **What each update form writes** (§3.4). All four `*Level` forms write an
//!    `_init_level` — except `UpdateAttribute2ndLevel`, which writes `_init_level`
//!    for an odd id and `_current_level` for an even one, and is by a wide margin
//!    the most common message on the wire. `SetSkillAC` writes `_sac` **and
//!    recomputes the rank**.
//! 3. **Rank is derived, not stored** (§3.5). `Attribute::ranks`,
//!    `SecondaryAttribute::base.ranks` and `Skill::ranks` are all functions of the
//!    XP spent and the `XP_TABLE` curve. A client that stores the wire value and
//!    never recomputes it drifts the first time a `SkillAC` message arrives, which
//!    is why [`CharacterSheet::apply`] takes the table.
//!
//! ## Two things it deliberately does not do
//!
//! - **A vital's maximum is never stored** (§3.3): it is computed from the primary
//!   attributes through a DAT formula, plus the record's own ranks and init, plus
//!   `PropertyInt 379` for health. [`CharacterSheet::vital_maximum`] computes it;
//!   there is no field to read, and this crate offers none.
//! - **`CACQualities::InqSkill` — the *effective* skill level — is absent.** §3.8
//!   gives its terms, but two of them are open: which skill belongs to which
//!   augmentation group is `enums.md` work §5 leaves unresolved, and the
//!   enchantment term is M8's arithmetic over the live registry. [`skill_level`]
//!   (`InqSkillLevel`, "your skill is N") and [`skill_base_level`] (the `SkillBase`
//!   formula over the attributes alone) are both exact and are what this crate
//!   answers instead. Approximating the third would be the "plausible-looking
//!   approximation" the project fails to.
//!
//! ## Verified by
//!
//! `cargo xtask parity character-sheet` — the three DAT tables out of the installed
//! portal, and the retail partition's whole property stream replayed through a real
//! [`CharacterSheet`], with every accepted update read back through the id map and
//! the pairing discriminated against all five wrong slot assignments.

pub mod advance;
pub mod barber;
pub mod chargen;
pub mod sheet;
pub mod xp;

pub use advance::{
    answering_opcode, answers, raise_attribute, raise_button_enabled, raise_cost, raise_skill,
    raise_vital, train_skill, vitae, Advancement, Curve, RaiseGate, StatPanel, TitleChange,
    TitleTable, UpdateEffect, RAISE_ONE, RAISE_TEN, REGISTERED_STAT_TYPES,
};
pub use chargen::{
    balance_cursor, set_balance_cursor, CharGenState, CharGenTables, ATTRIBUTE_FLOOR,
    BALANCE_ROTATION, COST_UNPRICED, FIT_CUTOFF, START_AREA_NONE, TEMPLATE_CUSTOM,
};
pub use sheet::{
    attribute_slot, skill_base_level, skill_level, skill_page, skill_section,
    vital_assignment_violations, vital_is_maximum, vital_maximum_id, vital_slot, CharacterSheet,
    SheetField, Tables, ATTRIBUTE_ROW_ORDER, SPEC_ASSIGNMENT, VITAL_ASSIGNMENTS, VITAL_ROW_IDS,
};
pub use xp::{skill_rank, XpBlock, ENLIGHTENMENT, LUMINANCE_LEVEL_GATE, XP_METER_INFINITY_LEVEL};

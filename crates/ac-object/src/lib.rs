//! The property / qualities model — a game object's mutable state, and the messages
//! that change it.
//!
//! Implemented strictly from `../specs/types/`: `qualities.md` (5.1) for the typed
//! property tables, their packed containers, the full `CACQualities` blob and its
//! sub-objects, `PlayerModule` and the one `PropertyCollection` archive on the wire;
//! `updates.md` (5.2) for the 46 messages that mutate one property of one object;
//! `enums.md` for the vocabulary; and `appraisal.md` (5.3) for the assess exchange
//! and the flag-gated profiles it answers with. No gameplay meaning lives here —
//! what a property *does* is M6–M12, one subsystem at a time.
//!
//! ## What the spec makes non-obvious, and this crate therefore makes explicit
//!
//! - **Wire order is not bit order**, twice: `CBaseQualities` packs Int64 second, and
//!   `CEnchantmentRegistry` packs vitae last. `CACQualities` has a third such
//!   reordering. Each was found by an exact-consumption failure on real captures.
//! - **Three doubles are rebased against `Timer::cur_time` as they unpack**, and
//!   asymmetrically — the skill subtracts, both enchantment times add. This crate
//!   keeps the **wire** value in a `_wire` field and offers the rebasing as a method,
//!   because for the skill one, which end is absolute is an open question.
//! - **`CACQualities`' second `u32` is a DataID**, not ACE's "has health" boolean:
//!   the corpus carries values no boolean could hold.
//! - **The public string update carries its ids backwards** and retail's own client
//!   read them the other way and dropped the message. `update` parses the wire order.
//! - **Six sub-objects have no known layout** and are refused rather than guessed.
//! - **The appraisal profile's fifteen blocks are a third wire-order trap**, and
//!   `ArmorProfile`/`WeaponProfile` transpose two field pairs *inside* themselves —
//!   the one family of mistakes a consumption gate cannot catch, since the byte
//!   count is right either way. See `appraisal`.
//!
//! ## Verified by
//!
//! `cargo xtask parity types-qualities types-update types-appraisal` — the whole
//! 4.T1 corpus decoded to exact consumption against the specs' own runs of record —
//! and, for appraisal, a live `/assess` round-trip against the vanilla ACE oracle
//! (`acre-headless --assess`, `appraisal.md` §6.3).

pub mod appraisal;
pub mod description;
pub mod enums;
pub mod module;
pub mod packed;
pub mod qualities;
pub mod registry;
pub mod store;
pub mod update;

pub use appraisal::{
    AppraisalProfile, AppraisalResponse, AppraiseDone, ArmorProfile, CreatureAppraisalProfile,
    ExaminePanel, HookAppraisalProfile, IdentifyObject, WeaponProfile,
};
pub use description::{ContentProfile, InventoryPlacement, PlayerDescription};
pub use enums::{
    AttributeId, EnginePropertyType, PropertyKind, SkillAdvancementClass, SkillCategory, StatType,
    VitalId,
};
pub use module::{PlayerModule, PropertyArchive, StringInfo};
pub use qualities::{
    AcQualities, Attribute, AttributeCache, BaseQualities, CreationProfile, Enchantment,
    EnchantmentRegistry, GenericQualities, SecondaryAttribute, Skill, SpellBookPage, StatMod,
};
pub use registry::{ApplyOutcome, ObjectRegistry, TimeStamper, WeenieObject};
pub use store::{Position, PropertyStore, PropertyValue};
pub use update::{QualityUpdate, QualityValue, UpdateAction};

/// Why a decode or an apply refused to continue.
///
/// The retail client is far more permissive than this: `PackObj::VERIFY_ADDR` is an
/// upper bound, never a "consumed exactly" check, and nothing in the client requires
/// a payload to be fully consumed (`qualities.md` §4.3). A *client* implementation
/// should still check exactly — that is the only way to notice a layout mistake, and
/// it is what the parity harness rests on.
#[derive(Debug, thiserror::Error, PartialEq)]
pub enum ObjectError {
    #[error(transparent)]
    Codec(#[from] ac_proto::wire::CodecError),
    #[error("{what}: PackableHashTable header {header:#010x} is out of bounds")]
    BadTableHeader { what: &'static str, header: u32 },
    #[error("{what}: PackableHashTable duplicate key {key}")]
    DuplicateKey { what: &'static str, key: u32 },
    #[error("{what} header {header:#010x} carries undefined bits {bad:#010x}")]
    UndefinedHeaderBits {
        what: &'static str,
        header: u32,
        bad: u32,
    },
    /// A sub-object whose own minimum-size gate is bigger than the bytes left.
    /// `appraisal.md` §4.10: retail checks these against the whole message length,
    /// so it reads past the end of a truncated message; a parity client checks the
    /// remainder, which is what this reports.
    #[error("{what} needs {need} bytes and {have} remain")]
    ShortSubObject {
        what: &'static str,
        need: usize,
        have: usize,
    },
    /// A sub-object the spec marks UNKNOWN. Retail never sends these, so a message
    /// that carries one fails loudly instead of silently mis-parsing.
    #[error("{what} has no specified layout -- refusing to guess it")]
    Unspecified { what: &'static str },
    #[error("{what}: {got} is not a defined value")]
    BadEnum { what: &'static str, got: u32 },
    #[error("opcode {opcode:#010x} is not one this decoder handles")]
    UnknownOpcode { opcode: u32 },
    #[error("archive entry key {key:#010x} != property name {name:#010x}")]
    ArchiveKeyMismatch { key: u32, name: u32 },
    #[error("engine property {id:#010x} has no descriptor in the spec -- unknown byte count")]
    UnknownEngineProperty { id: u32 },
}

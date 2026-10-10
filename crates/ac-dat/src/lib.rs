//! DAT container + typed record readers.
//!
//! Implemented strictly from `../specs/dat/`. This crate owns parsing only: no I/O
//! policy, no caching decisions — callers decide what to read and when.
//!
//! Currently: the container itself (`specs/dat/container.md`) — header, block chains,
//! BTree directory; the DataId space (`specs/dat/dataid.md`) — type divining and
//! portal/cell/highres/local file routing; and the texture-path records
//! (`specs/dat/texture.md`) — SurfaceTexture, RenderSurface, Palette, pixel formats,
//! decoded to raw pixels; and the GfxObj mesh record (`specs/dat/gfxobj.md`) —
//! surface refs, vertex array, physics/drawing polygon sections, and the embedded
//! BSP trees' structural layout, parsed to a plain mesh struct; and the
//! per-landblock cell records (`specs/dat/landblock.md`) — the LandBlock terrain
//! grid and the LandBlockInfo statics/buildings/restrictions; and the RegionDesc
//! record (`specs/dat/region.md`) — the height table, terrain/scene tables, and
//! the sky/sound/calendar/misc sections around them; and the two magic
//! singletons (`specs/dat/spell.md`) -- SPELL_TABLE and SPELLCOMPONENT_TABLE,
//! parsed and re-encoded byte-exact, with the obfuscated strings and formula
//! slots left exactly as stored (un-swapping and decryption are `ac-magic`'s,
//! §3.8); and the three character-sheet singletons (`specs/types/character.md`
//! §3.3/§3.9) -- ATTRIBUTE_2ND_TABLE, SKILL_TABLE and XP_TABLE, with the vital
//! base formulas keyed by the ODD `Attribute_2nd` ids and the XP curves' rank
//! lookup, which is what makes `character.md` §3.5's derived-field law
//! computable (the sheet that reads them is `ac-character`'s). and the
//! interface-DAT family (`specs/dat/uilayout.md`, `stringtable.md`,
//! `font.md`) -- UI_LAYOUT + MASTER_PROPERTY (typed property values whose
//! shapes the master table chooses), STRING_TABLE + STRING_STATE +
//! `compute_str_hash`, and FONT, all parsed to exact consumption and
//! re-encoded byte-exact (the widget engine over them is `ac-ui`'s). Other
//! record contents belong to later `specs/dat/` items and are deliberately
//! absent. Item COMP1 added the record decode step (`specs/dat/compression.md`):
//! a `comp_` entry is inflated by `Container::read` (`compression`).
//!
//! A2.2a added the `CHAR_GEN` singleton (`specs/dat/chargen.md`) -- the one
//! record character creation reads: five start areas, thirteen heritages with
//! their credit budgets, skill-cost overrides and profession templates, and a
//! per-(heritage, gender) appearance model whose embedded `ObjDesc`s are the
//! wire ones, byte for byte. Parsed to exact consumption and re-encoded
//! byte-exact; the arithmetic over it is `ac-character`'s.
//!
//! The 12.3 appearance layer added: the SURFACE record
//! (`specs/render/material.md` §3.1–§3.3's data half — type vocabulary,
//! solid-vs-textured dispatch, the translucency laws), the PalSet record +
//! shade-selection law (`specs/dat/palette.md` §3.2/§3.3), and the CLOTHING
//! record with the BuildObjDesc / ObjDesc-composition / palette-substitution
//! laws (`specs/dat/clothing.md`). What a surface *does* at the device — the
//! binding law, lighting, the alpha pass — is `ac-render`'s.

pub mod animation;
pub mod chargen;
pub mod charsheet;
pub mod chatpose;
pub mod clothing;
pub mod combattable;
pub mod compression;
pub mod container;
pub mod container_write;
pub mod contract;
mod cursor;
pub mod dbproperties;
pub mod degrade;
pub mod did;
pub mod didmapper;
pub mod dxt;
pub mod enummapper;
pub mod envcell;
pub mod font;
pub mod gfxobj;
pub mod jpeg;
pub mod keymap;
pub mod landblock;
pub mod motion;
pub mod particles;
pub mod region;
pub mod scene;
pub mod setup;
pub mod soundtable;
pub mod spell;
pub mod stringmeta;
pub mod stringtable;
pub mod surface;
pub mod taboo;
pub mod texture;
pub mod uilayout;
mod uiprims;
pub mod wave;

pub use animation::{
    AnimError, AnimFrame, AnimHook, Animation, HookPayload, ANIM_DID_HIGH, ANIM_DID_LOW,
    FLAG_HAS_HOOKS, FLAG_POS_FRAMES,
};
pub use chargen::{
    CharGenData, ChargenError, EyesStripCg, FaceStripCg, HairStyleCg, HeritageGroup, SexCg,
    SkillCg, StartArea, StartPosition, StyleCg, TemplateCg, CHAR_GEN_DID, TEMPLATE_ATTRIBUTE_IDS,
};
pub use charsheet::{
    Attribute2ndTable, ExperienceTable, SheetTableError, SkillBase, SkillFormula, SkillTable,
};
pub use clothing::{
    CloObjectEffect, CloPaletteTemplate, CloSubpalEffect, CloTextureEffect, ClothingError,
    ClothingTable, ObjDesc as RuntimeObjDesc, ShadePackage,
};
pub use combattable::{
    CombatManeuver, CombatManeuverTable, CombatTableError, COMBAT_TABLE_DID_BASE,
};
pub use container::{
    mark_thread_census_worker, take_dat_reads, take_dat_reads_worker, Container, DatError,
    DatSource, DiskFileInfo, Entry, Node,
};
pub use container_write::SaveOutcome;
pub use degrade::{DegradeError, DegradeInfo, DegradeLevel, DegradeState, DEGRADE_DID_BASE};
pub use didmapper::EnumIdMap;
pub use enummapper::{EnumMapper, EnumMapperChain};
pub use envcell::{CellPortal, CellStruct, EnvCell, EnvError, Environment, StaticObject};
pub use font::{CharMap, Font, GlyphDesc};
pub use gfxobj::{GfxError, GfxObj};
pub use landblock::{LandBlock, LandBlockInfo, LbError};
pub use particles::{
    ParticleEmitterInfo, ParticleError, ParticleType, PhysicsScript, PhysicsScriptTable,
    ScriptAndMod, ScriptHook,
};
pub use region::{RegionDesc, RegionError};
pub use scene::{ObjectDesc, Scene, SceneError};
pub use setup::{SetupError, SetupModel};
pub use soundtable::{SoundData, SoundTable, SoundTableData, SoundTableError};
pub use spell::{
    MetaSpell, MetaSpellTail, SpellBase, SpellComponentBase, SpellComponentTable, SpellError,
    SpellSet, SpellSetTier, SpellTable,
};
pub use stringtable::{compute_str_hash, LanguageInfo, StringTable, TableString};
pub use surface::{SurfaceBase, SurfaceError, SurfaceRecord};
pub use texture::{
    DecodedImage, PalSet, Palette, PixelFormat, RenderSurface, SurfaceTexture, TexError,
};
pub use uilayout::{
    BaseProperty, ElementDesc, LayoutDesc, MasterProperty, MediaDesc, PropValue, PropertyDesc,
    StateDesc, StringInfo,
};
pub use uiprims::{IHash, UiDatError, BUCKET_PRIMES};
pub use wave::{Wave, WaveError, WaveFormat};

//! The client-side world model: what a parsed DAT record *means* as drawable
//! geometry, and how a landblock's pieces assemble into world space.
//!
//! Implemented strictly from `../specs/world/` (plus the record layouts the
//! specs consume from `../specs/dat/`). This crate is CPU-only: it builds
//! vertex/index buffers, texture-selection descriptors, and world transforms;
//! it owns no GPU resources and no I/O policy beyond pulling records through
//! `ac-dat`.
//!
//! Currently: the GfxObj triangle-list mesh construction and Setup part
//! assembly (`specs/world/objects.md`); the outdoor-landblock terrain mesh,
//! per-cell terrain-texture selection, and LandBlockInfo static/building world
//! placement (`specs/world/cells.md`); and a loader composing them into one
//! drawable block. EnvCell/indoor geometry, reduced-LOD terrain, scene
//! scatter, and animation are deliberately absent (out of scope of those
//! specs' current sections).
//!
//! Since B.3 it also holds `lscape` — the outdoor landblock **residency**
//! table (`specs/world/portals.md` §4): which blocks are loaded around the
//! player, where the load point is, and what is dropped when it moves. That
//! is policy over the loader above it, not new geometry.

pub mod animpose;
pub mod assembly;
pub mod block;
pub mod buildings;
pub mod collide;
pub mod dbocache;
pub mod doors;
pub mod draworder;
pub mod envcell;
pub mod envcoll;
pub mod inview;
pub mod lscape;
pub mod mesh;
pub mod motionqueue;
pub mod partcoll;
pub mod physgeom;
pub mod pick;
pub mod pview;
pub mod registration;
pub mod scenery;
pub mod seq;
pub mod sky;
pub mod terrain;
pub mod texmerge;

use ac_dat::DatError;
use ac_types::DataId;
use thiserror::Error;

/// Errors from composing records into a drawable block.
#[derive(Debug, Error)]
pub enum WorldError {
    #[error("container: {0}")]
    Dat(#[from] DatError),
    #[error("gfxobj: {0}")]
    Gfx(#[from] ac_dat::GfxError),
    #[error("setup: {0}")]
    Setup(#[from] ac_dat::SetupError),
    #[error("landblock: {0}")]
    Lb(#[from] ac_dat::LbError),
    #[error("envcell: {0}")]
    Env(ac_dat::envcell::EnvError),
    #[error("scene: {0}")]
    Scene(ac_dat::scene::SceneError),
    #[error("degrade: {0}")]
    Degrade(ac_dat::degrade::DegradeError),
    #[error("animation: {0}")]
    Anim(#[from] ac_dat::AnimError),
    #[error("mesh: {0}")]
    Mesh(#[from] mesh::MeshError),
    #[error("assembly: {0}")]
    Assemble(#[from] assembly::AssembleError),
    #[error("terrain: {0}")]
    Terrain(#[from] terrain::TerrainError),
    /// A record another record points at is not in the file that must hold it.
    #[error("0x{:08X}: referenced record does not resolve", .0.raw())]
    MissingDid(DataId),
    /// The DID handed to the block loader is not a `0xBXBYFFFF` LandBlock.
    #[error("0x{:08X}: not a LandBlock DID", .0.raw())]
    NotALandBlock(DataId),
    /// The DID handed to the cell manager is not a `0xXXYY0100..=0xXXYYFFFD`
    /// EnvCell (`world/envcell.md` §3.1).
    #[error("0x{:08X}: not an EnvCell DID", .0.raw())]
    NotAnEnvCell(DataId),
    /// §3.1: the cell lies at or past its block's `LandBlockInfo::num_cells`.
    /// A few retail blocks carry orphan EnvCell records there and the client
    /// never loads them, so this is a refusal and not a lookup failure.
    #[error("0x{:08X}: past its block's LandBlockInfo num_cells -- an orphan record the client never loads", .0.raw())]
    OrphanEnvCell(DataId),
    /// §3.7: `cell_struct` indexes past the Environment's array. Retail's
    /// `get_cellstruct` is a bare `cells + i` with no bounds check; this is that
    /// bounds check.
    #[error("0x{:08X}: cellstruct index {} is past the environment's array", .0.raw(), .1)]
    MissingCellStruct(DataId, u16),
}

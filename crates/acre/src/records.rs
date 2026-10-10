//! **Item HH13c — `world/objects.md` §3.8.0's `DBOCache`, per record type.**
//!
//! **Item PF8 (2026-09-29):** the module itself moved to
//! [`ac_world::dbocache`] so the world crate's own stores — the GFXOBJ
//! records (`MeshCache`), the CELL and ENVIRONMENT records (`CellManager`) —
//! follow the same rule as the SETUP / PALETTE caches the draw thread keeps
//! here. This path re-exports it whole, so every `crate::records::*` reader
//! (and `xtask`'s `acre::records::*`) is unchanged.

pub use ac_world::dbocache::*;

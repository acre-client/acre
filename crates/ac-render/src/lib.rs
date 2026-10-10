//! wgpu rendering for the client: draws what `ac-world` hands it.
//!
//! Implemented strictly from `../specs/render/pipeline.md` (frame-assembly
//! conventions) on top of `ac-world`'s verified geometry and `ac-dat`'s
//! verified texture decode. This crate owns **no** world/DAT logic — it
//! consumes built vertex buffers, texture-selection descriptors, and world
//! transforms, and turns them into frames.
//!
//! The one load-bearing idea (pipeline.md §1/§4): AC world is X-east/Y-north/
//! Z-up right-handed; wgpu's clip space equals D3D9's (X-right/Y-up NDC,
//! z ∈ [0,1]); the two meet through a single Y↔Z axis swap applied at exactly
//! one boundary — [`convert`]. No other module converts coordinates.
//!
//! Currently: outdoor terrain + LBI statics for one loaded block, a free-fly
//! camera, and a headless render-to-texture capture (the roadmap-3 screenshot
//! gate's mechanism). The 12.3 appearance layer landed: statics draw their
//! real surfaces — the CSurface binding law ([`material`],
//! `specs/render/material.md` §3.3–§3.6: solid/textured/clipmap, blend
//! classes, the translucency alpha, the two deferred alpha lists flushed
//! clip-first in insertion order), the static-light burn-in ([`lighting`],
//! `specs/render/lighting.md` §3.2/§3.4), and the appearance-override
//! application ([`appearance`], `specs/dat/clothing.md` §3.7–§3.8). Still
//! absent, stated in the ledger: the detail-texture pass (material.md §3.7),
//! the composited terrain surface (cells.md §3.5), and the day-cycle
//! sun/ambient values (region-scoped; pinned placeholders in [`statics`]).

/// The `wgpu` this crate is built against, re-exported so a consumer names
/// device types without having to pin the same version itself.
pub use wgpu;

pub mod appearance;
pub mod backend;
pub mod camera;
pub mod cameraset;
pub mod convert;
pub mod fog;
pub mod gamma;
pub mod headless;
pub mod lighting;
pub mod lod;
pub mod material;
pub mod passbinds;
pub mod pipelines;
pub mod png;
pub mod portalstamp;
pub mod renderer;
pub mod resources;
pub mod sampling;
pub mod space;
pub mod statics;
pub mod terrain;
pub mod texmerge;
pub mod texture;
pub mod upload;

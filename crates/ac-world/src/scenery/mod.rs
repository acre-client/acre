//! Procedural scenery — `specs/world/scenery.md`.
//!
//! Scenery is **generated, never stored**: a landblock record carries no trees.
//! At the moment a block loads at full detail, the generator walks its 9 × 9
//! terrain **vertex** grid, asks the region tables which Scene each vertex
//! names, and rolls a deterministic position hash per object to decide whether
//! it appears, where, which way it faces and how big it is (§1).
//!
//! Two structural facts shape this module:
//!
//! - **The output is not a separate list.** §3.7 step 6 puts every scene
//!   object into the block's ordinary `static_objects` array, the same one the
//!   LandBlockInfo statics go into. There is no scenery list, no scenery pass
//!   and no scenery draw call, so this module produces placements and the
//!   block loader appends them.
//! - **It runs on nine blocks, ever.** §3.2 gates the whole generator on
//!   `side_cell_count == 8`, which `cells.md` §3.8 says is the 3 × 3 around
//!   the load point at any load radius. A client that generates for the whole
//!   resident set pays 200× at radius 25 and does not match retail (§4).

pub mod generate;
pub mod hash;
pub mod place;
pub mod road;

pub use generate::{
    adjust_scene_obj_height, get_land_scenes, scene_obj_height, BuildingCells, NoBuildings,
    Rejected, SceneSource, SceneryObject, SceneryReport, FULL_DETAIL_CELLS,
};

//! A landscape building's doorways: the holes in its shell, and the rooms
//! behind them.
//!
//! `world/portals.md` §4.3 (i) and §5.4, roadmap B.11 / B.12. `doors.rs` is the
//! COLLISION side of the same records — which doorway a body can walk through —
//! and this is the DRAWING side. One `CBldPortal` array, two consumers, and
//! §5.4 says so in as many words: *"the same array, indexed the same way, is the
//! door for collision and the door for drawing."*
//!
//! # What a doorway is, on the drawing side
//!
//! A building's model carries `PORT` nodes in its **drawing** BSP
//! (`dat/gfxobj.md` §3.6 — 623 of them in the 2015 set, and only in drawing
//! trees). Each one lists `(polygon index, portal_index)` pairs, and §5.4 names
//! the referent of the second: **an index into that building's own `CBldPortal`
//! array**. So a `PORT` pair is a *pairing* — this polygon of this mesh IS that
//! entry of that building's portal table — and [`building_portals`] is the
//! function that resolves it, once per building, into the world-space form
//! [`crate::pview::construct_view_from_building`] walks.
//!
//! # The polygon is not part of the shell's drawn mesh
//!
//! §4.3 (h): retail's doorway polygon is drawn by `DrawPortalPolyInternal` with
//! **alpha 0** — invisible — and its production job is to stamp the depth
//! buffer, *"a client that fills a doorway with an opaque colour is
//! implementing the debug path."* With §4.3 (i)'s *"a hole in the shell"* that
//! settles where the polygon does NOT belong: the mesh that draws the shell.
//! [`crate::mesh::build_mesh`] takes it out, and its doc comment carries the
//! measurement that decided it — **46 of Holtburg's 50 doorway polygons would
//! have been invisible by accident and four would not**, so leaving them in
//! seals four doorways.
//!
//! # What this module does NOT decide
//!
//! Which cells are resident. [`building_view_cells`] names the set a block's
//! doorways can reach — the `CBldPortal`'s `other_cell_id` **and** its
//! `stab_list`, which is §5.4's `add_views(bld->num_stabs, bld->stab_list)` —
//! and the caller loads what it wants of it. Retail resolves both through
//! `CEnvCell::GetVisible`, whose outdoor population `specs/` does not establish
//! (`pview::construct_view_from_building` declares that substitution).

use crate::block::{BuildingPortals, CellSource, PortalSource};
use crate::envcoll::EnvPoly;
use crate::pview::BuildingPortal;
use crate::WorldError;
use ac_dat::gfxobj::{BspNode, BspPortal};
use ac_dat::landblock::{LandBlock, LandBlockInfo};
use ac_types::DataId;

/// A drawing BSP's `PORT` nodes as the CHAIN `CGfxObj::InitLoad` collapses it
/// into before the first frame — `world/portals.md` §5.2 and §5.3.1 (a).
///
/// `BSPNODE::DetachPortalsAndPurgeNodes` handles a node's `pos_node` arm, then
/// its `neg_node` arm; each arm recurses into the child first and appends the
/// child to the array afterwards when its tag is `PORT`, so the array is the
/// post-order (pos subtree, neg subtree, self) of every `PORT` node below the
/// root, the root excluded. `LinkPortalNodeChain` then threads `root →
/// array[n−1] → … → array[0]`. The root keeps its own tag: a `PORT` root is the
/// chain's first node, an interior root emits nothing and hands on (§5.3.1 (b)),
/// and a `LEAF` root has no chain. Built once per building at load; the per-frame
/// emission over it is [`crate::pview::emission_order`].
pub fn port_chain(root: &BspNode) -> Vec<&BspPortal> {
    fn detach<'a>(n: &'a BspNode, array: &mut Vec<&'a BspPortal>) {
        let (pos, neg) = match n {
            BspNode::Interior(i) => (i.pos.as_deref(), i.neg.as_deref()),
            BspNode::Portal(p) => (Some(&*p.pos), Some(&*p.neg)),
            BspNode::Leaf(_) => return,
        };
        for child in [pos, neg].into_iter().flatten() {
            detach(child, array);
            if let BspNode::Portal(p) = child {
                array.push(p);
            }
        }
    }
    let mut array = Vec::new();
    detach(root, &mut array);
    let mut chain = Vec::with_capacity(array.len() + 1);
    if let BspNode::Portal(p) = root {
        chain.push(p);
    }
    chain.extend(array.into_iter().rev());
    chain
}

/// One building's doorways in **world** space (`portals.md` §5.4).
///
/// `bld` is the building as `landblock.md` §3.6 placed it — the model DID, the
/// block-local frame [`crate::block::statics_placed`] carries, and the `CBldPortal`
/// array. `block` is the block word its 16-bit cell references expand against.
///
/// A `portal_index` outside the array is **skipped and not an error**: §4.5's
/// census says every building model supplies a `PORT` node for every one of its
/// portals and the index set is exactly `{0 … num_portals−1}` (6,979/6,979,
/// both data sets), so a miss here is data this client has never seen rather
/// than a case to invent behaviour for.
pub fn building_portals<P: PortalSource>(
    portal: &mut P,
    bld: &BuildingPortals,
    block: u32,
) -> Result<Vec<BuildingPortal>, WorldError> {
    let mut out = Vec::new();
    let Some(g) = portal.gfxobj(bld.did)? else {
        return Ok(out);
    };
    let Some(drawing) = g.drawing.as_ref() else {
        return Ok(out);
    };
    // §5.3.1 (a): the chain, in chain order; inside a node its pairs in stored
    // order — the order every later consumer takes the doorways in.
    let chain = port_chain(&drawing.bsp);
    let pairs = chain.iter().enumerate().flat_map(|(slot, node)| {
        node.drawing
            .iter()
            .flat_map(|d| d.portal_polys.iter().copied())
            .map(move |pair| (slot, node, pair))
    });
    for (slot, node, (poly_index, portal_index)) in pairs {
        let Some(bp) = bld.portals.get(portal_index as usize) else {
            continue;
        };
        let Some(poly) = drawing.polygons.get(poly_index as usize) else {
            continue;
        };
        // The hole, in the building's block: the model's own polygon under the
        // building's block-local placement frame. Same transform the room mesh
        // takes (the block delta to the viewer is the walk's, per frame), and
        // the plane is re-derived from the transformed corners by the SAME
        // `make_plane` rule the collision side uses, so a rotated building
        // cannot end up with a plane from one frame and corners from another.
        let verts: Vec<[f32; 3]> = poly
            .vertex_ids
            .iter()
            .filter_map(|i| g.vertices.get(*i as usize))
            .map(|v| {
                let r = crate::assembly::rotate(bld.frame.quat, v.origin);
                [
                    r[0] + bld.frame.origin[0],
                    r[1] + bld.frame.origin[1],
                    r[2] + bld.frame.origin[2],
                ]
            })
            .collect();
        if verts.len() < 3 {
            continue;
        }
        let plane = EnvPoly::from_verts(verts.clone());
        out.push(BuildingPortal {
            cell: bld.cell,
            // §3.8.1(f): `init_buildings` resolves the building's cell with
            // `adjust_to_outside` on its own origin — one sort cell, stored at
            // `set_cell_id` (item BLD1: `BuildingPortals::sort_cell`).
            building: bld.sort_cell,
            normal: plane.as_ref().map(|q| q.normal).unwrap_or([0.0; 3]),
            d: plane.as_ref().map(|q| q.d).unwrap_or(0.0),
            verts,
            node: slot as u16,
            node_normal: node.plane.normal,
            node_d: node.plane.d,
            part_quat: bld.frame.quat,
            part_origin: bld.frame.origin,
            // `BldPortal::portal_side()` is already un-inverted by the record
            // reader and answers "side 1", which is `NEGATIVE`.
            side_negative: bp.portal_side(),
            other_cell_id: (block << 16) | u32::from(bp.other_cell_low),
            other_portal_id: bp.other_portal_id,
            stabs: bp
                .stabs
                .iter()
                .map(|s| (block << 16) | u32::from(*s))
                .collect(),
        });
    }
    Ok(out)
}

/// Every interior cell one block's building doorways can put on screen: each
/// `CBldPortal`'s `other_cell_id` and its whole `stab_list`.
///
/// This is the DRAWING set and it is deliberately wider than
/// [`crate::doors::building_transit_cells`]'s, which is the COLLISION set: a
/// body walks through the doorway into one cell, while a viewer looking through
/// it sees that cell **and everything §5.4's `add_views` gave a view level to**.
/// Two questions of one record; keeping them apart is what stops a renderer
/// silently narrowing what physics may enter, or physics widening what draws.
pub fn building_view_cells<C: CellSource>(
    cell: &mut C,
    block: u32,
) -> Result<Vec<u32>, WorldError> {
    let mut out: Vec<u32> = Vec::new();
    let lb_did = DataId::new((block << 16) | 0xFFFF);
    let Some(bytes) = cell.record(lb_did)? else {
        return Ok(out);
    };
    let lb = LandBlock::parse(&bytes)?;
    if !lb.has_info() {
        return Ok(out);
    }
    let Some(ib) = cell.record(lb.info_did())? else {
        return Ok(out);
    };
    let lbi = LandBlockInfo::parse(&ib)?;
    for b in &lbi.buildings {
        // Item U189: a building whose origin projects to no cell of the block is
        // destroyed before `add_to_stablist` (`world/scenery.md` §3.4 step 6,
        // `crossing.md` §1.5 step 13) — its stabs are in no block's stablist.
        if crate::block::building_sort_cell(lb_did.raw(), b.frame.origin).is_none() {
            continue;
        }
        for p in &b.portals {
            for id in std::iter::once(p.other_cell_low).chain(p.stabs.iter().copied()) {
                let id = lbi.cell_did(id).raw();
                if !out.contains(&id) {
                    out.push(id);
                }
            }
        }
    }
    out.sort_unstable();
    Ok(out)
}

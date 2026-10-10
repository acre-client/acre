//! `world/envcell.md` §6 as unit tests: the hand-walked worked example
//! `0x7F0301AD` (the cell a new ACE character spawns in), the field-table
//! arithmetic, the portal flag algebra, and the two align-4 pads.
//!
//! The full-population round trip lives in the `dat-envcell` parity check —
//! these pin the rules a synthetic record can pin, and the byte counts the
//! spec states in prose.

use super::*;
use crate::gfxobj::{BspInterior, BspLeaf, LeafPhysics, Plane, Sphere};

fn f(v: f32) -> [u8; 4] {
    v.to_le_bytes()
}

fn push_frame(o: &mut Vec<u8>, origin: [f32; 3], quat: [f32; 4]) {
    for v in origin.iter().chain(&quat) {
        o.extend_from_slice(&f(*v));
    }
}

/// §6's hex dump, byte for byte: 4 + 44 + 6 + 2 + 2 + 28 + 16 + 116 + 4 + 960
/// = 1,150. The five visible-cell words the spec prints, then filler; the two
/// static DIDs it prints, then filler.
fn worked_example() -> Vec<u8> {
    let mut o = Vec::new();
    o.extend_from_slice(&0x7F03_01ADu32.to_le_bytes()); // own DID
    o.extend_from_slice(&2u32.to_le_bytes()); // flags: statics present
    o.extend_from_slice(&0x7F03_01ADu32.to_le_bytes()); // cell_id
    o.push(3); // num_surfaces
    o.push(2); // num_portals
    o.extend_from_slice(&58u16.to_le_bytes()); // num_visible_cells
    for s in [0x0374u16, 0x0373, 0x0034] {
        o.extend_from_slice(&s.to_le_bytes());
    }
    o.extend_from_slice(&0x01C9u16.to_le_bytes()); // environment
    o.extend_from_slice(&0u16.to_le_bytes()); // cell_struct
    push_frame(&mut o, [10.0, -30.0, 0.0], [-4.371_139e-8, 0.0, 0.0, -1.0]);
    // portal 0: flags 0x2, polygon 12 -> 0x7F0301B4, other portal 0
    for w in [0x0002u16, 12, 0x01B4, 0] {
        o.extend_from_slice(&w.to_le_bytes());
    }
    // portal 1: flags 0x3, polygon 13 -> 0x7F0302E2, other portal 0
    for w in [0x0003u16, 13, 0x02E2, 0] {
        o.extend_from_slice(&w.to_le_bytes());
    }
    let mut visible = vec![0x01B4u16, 0x01B0, 0x01B6, 0x02E6, 0x02E2];
    while visible.len() < 58 {
        visible.push(0x0100 + visible.len() as u16);
    }
    for v in &visible {
        o.extend_from_slice(&v.to_le_bytes());
    }
    o.extend_from_slice(&30u32.to_le_bytes()); // num_static_objects
    let statics: [(u32, [f32; 3]); 2] = [
        (0x0100_022B, [10.388, -25.102, 3.857]),
        (0x0100_00A3, [14.821, -30.015, 4.165]),
    ];
    for i in 0..30 {
        let (did, origin) = statics
            .get(i)
            .copied()
            .unwrap_or((0x0100_1C81, [1.0, 2.0, 3.0]));
        o.extend_from_slice(&did.to_le_bytes());
        push_frame(&mut o, origin, [1.0, 0.0, 0.0, 0.0]);
    }
    o
}

#[test]
fn worked_example_parses_field_for_field_and_is_1150_bytes() {
    let bytes = worked_example();
    assert_eq!(bytes.len(), 1_150, "§6's own byte accounting");
    let cell = EnvCell::parse(&bytes).expect("§6's record parses");

    assert_eq!(cell.id.raw(), 0x7F03_01AD);
    assert_eq!(cell.flags, FLAG_STATIC_OBJECTS);
    assert_eq!(cell.cell_id, 0x7F03_01AD);
    assert_eq!(cell.block(), 0x7F03_0000);
    assert_eq!(cell.surfaces, [0x0374, 0x0373, 0x0034]);
    // §3.2 field 7: the low words are Surface DIDs under 0x08000000.
    assert_eq!(cell.surface_did(0).unwrap().raw(), 0x0800_0374);
    assert_eq!(cell.surface_did(2).unwrap().raw(), 0x0800_0034);
    assert!(cell.surface_did(3).is_none());
    assert_eq!(cell.environment_did().raw(), 0x0D00_01C9);
    assert_eq!(cell.cell_struct, 0);
    assert_eq!(cell.position.origin, [10.0, -30.0, 0.0]);
    assert_eq!(cell.portals.len(), 2);
    assert_eq!(cell.visible_cells.len(), 58);
    // §3.5: expanded with the cell_id field's block word.
    assert_eq!(cell.visible_cell_did(0).unwrap().raw(), 0x7F03_01B4);
    assert_eq!(cell.visible_cell_did(4).unwrap().raw(), 0x7F03_02E2);
    let statics = cell.static_objects.as_ref().expect("flags bit 1 is set");
    assert_eq!(statics.len(), 30);
    assert_eq!(statics[0].id.raw(), 0x0100_022B);
    assert_eq!(statics[1].frame.origin, [14.821, -30.015, 4.165]);
    assert_eq!(cell.restriction_obj, None);

    // §3.2: pack_size is the arithmetic form of the same table.
    assert_eq!(cell.pack_size(), 1_150);
    assert_eq!(cell.encode(), bytes, "§6's primary oracle: byte-exact");
}

#[test]
fn portal_flag_algebra_is_the_specs_including_the_inverted_side_bit() {
    let cell = EnvCell::parse(&worked_example()).unwrap();
    let block = cell.block();

    // §6: "portal 0: flags 0x2 (exact_match 0, portal_side 0)".
    let p0 = cell.portals[0];
    assert!(!p0.exact_match());
    assert!(
        !p0.portal_side(),
        "bit 1 is INVERTED into portal_side (§3.4)"
    );
    assert!(!p0.opens_to_nowhere());
    assert_eq!(p0.polygon_id, 12);
    assert_eq!(p0.other_cell_id(block), 0x7F03_01B4);

    // §6: "portal 1: flags 0x3 (exact_match 1, portal_side 0)".
    let p1 = cell.portals[1];
    assert!(p1.exact_match());
    assert!(!p1.portal_side());
    assert_eq!(p1.other_cell_id(block), 0x7F03_02E2);

    // §3.4: with bit 1 CLEAR, portal_side is set — the inversion both ways.
    let clear = CellPortal {
        flags: 0,
        polygon_id: 0,
        other_cell_low: 0x0101,
        other_portal_id: 0,
    };
    assert!(clear.portal_side());
    assert_eq!(clear.other_cell_id(block), 0x7F03_0101);

    // §3.4: bit 2 forces other_cell_id to 0xFFFFFFFF and the stored low word
    // is discarded -- but still re-encoded.
    let nowhere = CellPortal {
        flags: PORTAL_NOWHERE,
        polygon_id: 7,
        other_cell_low: 0x0BAD,
        other_portal_id: -1,
    };
    assert!(nowhere.opens_to_nowhere());
    assert_eq!(nowhere.other_cell_id(block), 0xFFFF_FFFF);
}

#[test]
fn an_undefined_flag_bit_is_refused_in_both_words() {
    let mut bytes = worked_example();
    bytes[4] = 0x06; // flags 0x6 -- bit 2 is read by nothing and set by nothing
    assert_eq!(EnvCell::parse(&bytes), Err(EnvError::UndefinedFlag(6)));

    let mut bytes = worked_example();
    // portal 0's flag word sits after DID 4 + flags 4 + cell_id 4 + the three
    // counts 4 + 6 surfaces + 2 environment + 2 cell_struct + 28 frame = 54.
    bytes[54] = 0x0A;
    assert_eq!(
        EnvCell::parse(&bytes),
        Err(EnvError::UndefinedPortalFlag(0x0A))
    );
}

#[test]
fn a_record_must_be_consumed_exactly() {
    let mut bytes = worked_example();
    bytes.push(0);
    assert_eq!(
        EnvCell::parse(&bytes),
        Err(EnvError::Surplus {
            consumed: 1_150,
            have: 1_151
        })
    );
    let short = &worked_example()[..1_149];
    assert!(matches!(
        EnvCell::parse(short),
        Err(EnvError::Truncated { .. })
    ));
}

#[test]
fn the_two_optional_tails_are_keyed_off_the_flag_bits() {
    // No statics, no restriction: §3.2's stated 48-byte minimum record.
    let mut o = Vec::new();
    o.extend_from_slice(&0x7F03_0100u32.to_le_bytes());
    o.extend_from_slice(&0u32.to_le_bytes());
    o.extend_from_slice(&0x7F03_0100u32.to_le_bytes());
    o.push(0);
    o.push(0);
    o.extend_from_slice(&0u16.to_le_bytes());
    o.extend_from_slice(&1u16.to_le_bytes());
    o.extend_from_slice(&0u16.to_le_bytes());
    push_frame(&mut o, [0.0; 3], [1.0, 0.0, 0.0, 0.0]);
    assert_eq!(o.len(), 48, "§3.2's minimum record");
    let cell = EnvCell::parse(&o).unwrap();
    assert_eq!(cell.static_objects, None);
    assert_eq!(cell.restriction_obj, None);
    assert_eq!(cell.pack_size(), 48);
    assert_eq!(cell.encode(), o);

    // flags bit 3 alone: a four-byte restriction IID and no static count.
    o[4] = 0x08;
    o.extend_from_slice(&0x5000_000Du32.to_le_bytes());
    let cell = EnvCell::parse(&o).unwrap();
    assert_eq!(cell.static_objects, None);
    assert_eq!(cell.restriction_obj, Some(0x5000_000D));
    assert_eq!(cell.pack_size(), 52);
    assert_eq!(cell.encode(), o);
}

/// §3.3: bit 1 is derived from the list, not carried — a writer cannot emit a
/// flags word that disagrees with the arrays it describes.
#[test]
fn encode_derives_the_presence_bits_but_passes_bit_0_through() {
    let mut cell = EnvCell::parse(&worked_example()).unwrap();
    cell.flags = FLAG_SEEN_OUTSIDE; // lie about bit 1 while keeping the list
    let out = cell.encode();
    let flags = u32::from_le_bytes(out[4..8].try_into().unwrap());
    assert_eq!(flags, FLAG_SEEN_OUTSIDE | FLAG_STATIC_OBJECTS);

    cell.static_objects = None;
    cell.restriction_obj = Some(1);
    let out = cell.encode();
    let flags = u32::from_le_bytes(out[4..8].try_into().unwrap());
    assert_eq!(flags, FLAG_SEEN_OUTSIDE | FLAG_RESTRICTION);
}

fn plane(d: f32) -> Plane {
    Plane {
        normal: [0.0, 0.0, 1.0],
        d,
    }
}

fn sphere() -> Sphere {
    Sphere {
        center: [1.0, 2.0, 3.0],
        radius: 4.0,
    }
}

fn interior(tag: &[u8; 4], sph: Option<Sphere>, polys: Option<Vec<u16>>) -> BspNode {
    BspNode::Interior(BspInterior {
        tag: *tag,
        plane: plane(1.5),
        pos: None,
        neg: None,
        sphere: sph,
        poly_indices: polys,
    })
}

/// One environment record with one cellstruct, hand-sized: the three trees
/// under their three different rules, and both align-4 pads non-trivial.
fn one_cellstruct_environment() -> Environment {
    Environment {
        id: DataId::new(0x0D00_01C9),
        cellstructs: vec![CellStruct {
            cellstruct_id: 0,
            vertices: vec![Vertex {
                vert_id: 0,
                origin: [5.0, -5.0, 6.0],
                normal: [-0.707_09, 0.707_09, 0.0],
                uvs: vec![[2.5, 0.0], [0.5, 0.0]],
            }],
            polygons: vec![Polygon {
                poly_id: 0,
                stippling: 0,
                sides_type: 0,
                pos_surface: 2,
                neg_surface: 0xFFFF,
                vertex_ids: vec![0, 0, 0],
                pos_uv_indices: Some(vec![0, 1, 0]),
                neg_uv_indices: None,
            }],
            // One id -> a 2-byte pad before the cell BSP.
            portal_polygon_ids: vec![0],
            // §3.10: BPFL reaches no arm -- childless -- and a CELL_BSP node
            // has no tail at all.
            cell_bsp: interior(b"BPFL", None, None),
            physics_polygons: vec![],
            // §3.10: a PHYSICS_BSP leaf carries solid + sphere + polygons.
            physics_bsp: BspNode::Leaf(BspLeaf {
                leaf_index: 3,
                physics: Some(LeafPhysics {
                    solid: 1,
                    sphere: sphere(),
                    poly_indices: vec![],
                }),
            }),
            // §3.10: a DRAWING_BSP interior node carries sphere + polygon list.
            drawing_bsp: Some(interior(b"BPOL", Some(sphere()), Some(vec![0]))),
        }],
    }
}

#[test]
fn an_environment_record_round_trips_with_the_three_tree_rules() {
    let env = one_cellstruct_environment();
    let bytes = env.encode();
    // 8 header + cellstruct: 16 counts + 8 vertex-array header + 32 vertex
    // (16 + 2 UV pairs) + 21 polygon (12 + 3x2 vertex ids + 3 UV indices)
    // + 2 portal id + 2 pad + 4 cell-BSP tag + 16 plane
    // + 4 LEAF tag + 4 index + 4 solid + 16 sphere + 4 count
    // + 4 has_drawing + 4 tag + 16 plane + 16 sphere + 4 count + 2 index
    // + 2 pad.
    assert_eq!(bytes.len(), 8 + 191 + 1);
    assert_eq!(bytes.len() % 4, 0, "§3.7: the trailing pad aligns to 4");
    let back = Environment::parse(&bytes).expect("round trip");
    assert_eq!(back, env);
    assert_eq!(back.encode(), bytes);
    assert!(back.cellstruct(0).is_some());
    assert!(
        back.cellstruct(1).is_none(),
        "the bounds check the client lacks"
    );
}

/// §3.10/§4: the same bytes decode differently under a different tree type.
/// Giving the cell tree a sphere it does not have desynchronises the parse.
#[test]
fn the_cell_tree_has_no_tail_and_adding_one_desyncs() {
    let bytes = one_cellstruct_environment().encode();
    let mut with_sphere = bytes.clone();
    // Splice 16 bytes of sphere in after the cell BSP's plane: the parse must
    // no longer land on the record's end.
    let at = bytes.len() - 48;
    with_sphere.splice(at..at, std::iter::repeat_n(0u8, 16));
    assert!(
        Environment::parse(&with_sphere).is_err(),
        "a cell-BSP tail is not silently absorbed"
    );
}

#[test]
fn a_non_zero_align_pad_is_refused() {
    let mut bytes = one_cellstruct_environment().encode();
    // The trailing pad is the last byte (the length assertion above pins it).
    let last = bytes.len() - 1;
    bytes[last] = 0xFF;
    assert!(matches!(
        Environment::parse(&bytes),
        Err(EnvError::NonZeroPad { .. })
    ));
}

#[test]
fn has_drawing_bsp_accepts_only_zero_and_one() {
    let mut env = one_cellstruct_environment();
    env.cellstructs[0].drawing_bsp = None;
    let bytes = env.encode();
    let back = Environment::parse(&bytes).unwrap();
    assert_eq!(back.cellstructs[0].drawing_bsp, None);
    assert_eq!(back.encode(), bytes);

    // The flag word sits 4 bytes before the (now absent) tree, i.e. before the
    // trailing pad. Find it by rebuilding with a bad value.
    let mut bad = bytes.clone();
    let flag_at = bytes.len() - 4 - (bytes.len() % 4);
    bad[flag_at] = 2;
    assert!(matches!(
        Environment::parse(&bad),
        Err(EnvError::BadDrawingBspFlag(_)) | Err(EnvError::Truncated { .. })
    ));
}

/// §3.4/§4: `get_portal` searches by `poly_id`; it is not `polygons[id]`.
#[test]
fn portal_polygon_searches_by_poly_id_not_by_index() {
    let mut cs = one_cellstruct_environment().cellstructs.remove(0);
    // Two polygons whose poly_ids do NOT equal their indices, with only the
    // second in the portal list.
    let base = cs.polygons[0].clone();
    cs.polygons = vec![
        Polygon {
            poly_id: 13,
            ..base.clone()
        },
        Polygon {
            poly_id: 12,
            ..base
        },
    ];
    cs.portal_polygon_ids = vec![1];
    // The portal list holds index 1, whose poly_id is 12 -- so a lookup for 12
    // finds it and a lookup for 13 (index 0, not a portal) does not.
    assert!(cs.portal_polygon(12).is_some());
    assert!(
        cs.portal_polygon(13).is_none(),
        "a polygon outside the portal list is not a portal, however it is indexed"
    );
}

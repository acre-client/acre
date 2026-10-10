//! Synthetic records assembled purely from `chargen.md`'s layout tables.
//! Nothing here comes from retail data — the real record is the `dat-chargen`
//! parity check's job (§6 `[D2]`/`[D3]`).

use super::*;

// ---- builders --------------------------------------------------------------

fn cu(v: u32) -> Vec<u8> {
    let mut o = Vec::new();
    put_cu32(&mut o, v);
    o
}

fn pstr(s: &str) -> Vec<u8> {
    let mut o = cu(s.len() as u32);
    o.extend_from_slice(s.as_bytes());
    o
}

fn le(v: u32) -> Vec<u8> {
    v.to_le_bytes().to_vec()
}

fn i(v: i32) -> Vec<u8> {
    v.to_le_bytes().to_vec()
}

/// A minimal `ObjDesc` body **without** the leading alignment — the caller
/// pads. Zero subpalettes, so no base palette word (§3.7.3).
fn objdesc_empty() -> Vec<u8> {
    vec![OBJDESC_VERSION, 0, 0, 0]
}

/// One subpalette, one texture swap, one part swap — every packed-DID site.
fn objdesc_full() -> Vec<u8> {
    let mut o = vec![OBJDESC_VERSION, 1, 1, 1];
    o.extend_from_slice(&0x0123_u16.to_le_bytes()); // base palette 0x04000123
    o.extend_from_slice(&0x0456_u16.to_le_bytes()); // subpal 0x04000456
    o.push(2); // offset  -> 16 slots
    o.push(0); // 0 count -> 256 units -> 2048 slots
    o.push(7); // tm part_index
    o.extend_from_slice(&0x0011_u16.to_le_bytes());
    o.extend_from_slice(&0x0022_u16.to_le_bytes());
    o.push(3); // ap part_index
               // 0x010047F6 — §3.2's own witness: 0x47F6 is >= 0x4000, so LONG form.
    o.extend_from_slice(&0x8000_u16.to_le_bytes());
    o.extend_from_slice(&0x47F6_u16.to_le_bytes());
    o
}

fn pad4(o: &mut Vec<u8>) {
    while o.len() % 4 != 0 {
        o.push(0);
    }
}

/// A whole record: one start area with one position, one heritage keyed 1 with
/// one template, one skill override and one gender.
fn record(objdesc: &[u8]) -> Vec<u8> {
    let mut o = Vec::new();
    o.extend(le(CHAR_GEN_DID));
    o.extend(le(CHAR_GEN_DID));

    // one start area
    o.extend(cu(1));
    o.extend(pstr("Holtburg"));
    o.extend(cu(1));
    o.extend(le(0x0102_0304)); // objcell
    for f in [1.0f32, 2.0, 3.0, 1.0, 0.0, 0.0, 0.0] {
        o.extend_from_slice(&f.to_le_bytes());
    }

    // heritage ihash: bucket index, count, key
    o.push(0);
    o.extend(cu(1));
    o.extend(le(1));
    o.extend(pstr("Aluvian"));
    o.extend(le(0x0600_0001)); // iconImage
    o.extend(le(0x0200_0001)); // setupID
    o.extend(le(0x0200_0002)); // environmentSetupID
    o.extend(i(330));
    o.extend(i(52));
    o.extend(cu(1)); // primary start areas
    o.extend(le(0));
    o.extend(cu(0)); // secondary
    o.extend(cu(1)); // skills
    o.extend(i(14));
    o.extend(i(0));
    o.extend(i(2));
    o.extend(cu(1)); // templates
    o.extend(pstr("Adventurer"));
    o.extend(le(0x0600_0002));
    o.extend(le(0x1234));
    for a in [10i32, 10, 10, 10, 10, 10] {
        o.extend(i(a));
    }
    o.extend(cu(0)); // normal skills
    o.extend(cu(0)); // primary skills

    // gender ihash
    o.push(0);
    o.extend(cu(1));
    o.extend(le(1));
    o.extend(pstr("Male"));
    o.extend(i(100));
    for d in [
        0x0200_0001u32,
        0x2000_0001,
        0x0600_0003,
        0x0400_0001,
        0x0F00_0001,
        0x3400_0001,
        0x0900_0001,
        0x3000_0001,
    ] {
        o.extend(le(d));
    }
    pad4(&mut o);
    o.extend_from_slice(objdesc);
    pad4(&mut o);
    o.extend(cu(1)); // hair colours (PALSET)
    o.extend(le(0x0F00_0002));
    o.extend(cu(0)); // hair styles
    o.extend(cu(1)); // eye colours (PALETTE)
    o.extend(le(0x0400_0002));
    o.extend(cu(0)); // eye strips
    o.extend(cu(0)); // nose
    o.extend(cu(0)); // mouth
    for _ in 0..4 {
        o.extend(cu(0)); // headgear / shirt / pants / footwear
    }
    o.extend(cu(1)); // clothing colours
    o.extend(le(9));
    o
}

// ---- the grammar -----------------------------------------------------------

#[test]
fn record_parses_to_exact_consumption_and_re_encodes_byte_exact() {
    for od in [objdesc_empty(), objdesc_full()] {
        let bytes = record(&od);
        let cg = CharGenData::parse(&bytes).expect("parse");
        assert_eq!(cg.encode().expect("encode"), bytes);
    }
}

#[test]
fn the_header_is_the_did_twice_and_the_third_word_is_the_start_area_count() {
    let bytes = record(&objdesc_empty());
    let cg = CharGenData::parse(&bytes).unwrap();
    assert_eq!(cg.did.0, CHAR_GEN_DID);
    assert_eq!(cg.did_again.0, CHAR_GEN_DID);
    // §3.1: no data-category word. The third thing serialized is the
    // start-area count -- and it is a `cu32`, so for a count below 0x80 that
    // is ONE byte at offset 8, not a dword. A category word would push it out.
    assert_eq!(bytes[8], 1);
    assert_eq!(cg.start_areas.len(), 1);
}

#[test]
fn a_second_header_did_that_disagrees_is_refused() {
    let mut bytes = record(&objdesc_empty());
    bytes[4..8].copy_from_slice(&0x0E00_0003u32.to_le_bytes());
    assert!(matches!(
        CharGenData::parse(&bytes),
        Err(ChargenError::WrongDataId { .. })
    ));
}

#[test]
fn a_trailing_byte_fails_exact_consumption() {
    // §6: "a wrong field width would leave a remainder" — so a remainder is
    // an error, never a shrug.
    let mut bytes = record(&objdesc_empty());
    bytes.push(0);
    assert!(matches!(
        CharGenData::parse(&bytes),
        Err(ChargenError::Surplus { .. })
    ));
}

#[test]
fn sabotaging_one_array_count_is_caught() {
    // The eye-colour count is the last cu32 before a 4-byte DID; widening it
    // by one must run off the end rather than parse into a shifted record.
    let bytes = record(&objdesc_empty());
    let at = bytes.len() - 1 - 4 - 4 * 5 - 4; // clothing colour value, back over the tail
    let mut broken = bytes.clone();
    broken[at] = 0x7F;
    let r = CharGenData::parse(&broken);
    assert!(
        r.is_err() || r.unwrap() != CharGenData::parse(&bytes).unwrap(),
        "a mutated count must not read back as the same record"
    );
}

// ---- §3.2 the ObjDesc wrapper ----------------------------------------------

#[test]
fn the_objdesc_is_four_byte_aligned_inside_the_record() {
    // The wrapper aligns before the version byte; the record's fields ahead of
    // it are not word-aligned, so this is the pad the reader must consume.
    let bytes = record(&objdesc_full());
    let v = bytes
        .windows(4)
        .position(|w| w == [OBJDESC_VERSION, 1, 1, 1])
        .expect("the ObjDesc body is in the record");
    assert_eq!(v % 4, 0, "ObjDesc starts on a 4-byte boundary");
    let cg = CharGenData::parse(&bytes).unwrap();
    let sex = &cg.heritages.get(1).unwrap().genders.get(1).unwrap();
    assert_eq!(sex.obj_desc.subpalettes.len(), 1);
    assert_eq!(sex.obj_desc.tm_changes.len(), 1);
    assert_eq!(sex.obj_desc.ap_changes.len(), 1);
    assert_eq!(sex.obj_desc_count(), 1);
}

#[test]
fn a_non_zero_alignment_pad_is_refused() {
    let bytes = record(&objdesc_full());
    let v = bytes
        .windows(4)
        .position(|w| w == [OBJDESC_VERSION, 1, 1, 1])
        .unwrap();
    // The byte before the version is a pad byte in this fixture.
    assert_eq!(bytes[v - 1], 0);
    let mut broken = bytes;
    broken[v - 1] = 0xAB;
    assert!(matches!(
        CharGenData::parse(&broken),
        Err(ChargenError::NonZeroPad { .. })
    ));
}

#[test]
fn a_wrong_objdesc_version_is_refused() {
    let mut od = objdesc_empty();
    od[0] = 0x10;
    let bytes = record(&od);
    assert!(matches!(
        CharGenData::parse(&bytes),
        Err(ChargenError::BadObjDescVersion(0x10))
    ));
}

#[test]
fn the_packed_did_writer_uses_the_long_form_from_0x4000() {
    // §3.2: the READER splits on bit 15, the WRITER on 0x4000, so
    // [0x4000, 0x7FFF] is representable twice and retail writes it long.
    // 0x010047F6 is the spec's own witness — the id that failed its round trip.
    let mut o = Vec::new();
    put_packed_did(&mut o, DataId(0x0100_47F6), did_base::GFX_OBJ).unwrap();
    assert_eq!(o, vec![0x00, 0x80, 0xF6, 0x47], "long form, four bytes");

    // 0x3FFF is the last short one.
    let mut o = Vec::new();
    put_packed_did(&mut o, DataId(0x0100_3FFF), did_base::GFX_OBJ).unwrap();
    assert_eq!(o, vec![0xFF, 0x3F]);

    // Both read back to what was written.
    for id in [0x0100_47F6u32, 0x0100_3FFF, 0x0100_0000, 0x0103_FFFF] {
        let mut o = Vec::new();
        put_packed_did(&mut o, DataId(id), did_base::GFX_OBJ).unwrap();
        let mut c = Cur { b: &o, off: 0 };
        assert_eq!(packed_did(&mut c, did_base::GFX_OBJ).unwrap().0, id);
        assert_eq!(c.left(), 0);
    }
}

#[test]
fn the_shortest_legal_form_would_not_be_byte_exact() {
    // The bug §3.2 records: a re-packer that shortens 0x47F6 to two bytes
    // still READS BACK correctly, and is still wrong. This test pins that the
    // short encoding of the same value is a different byte string, so the
    // round-trip in the parity check is a real discriminator.
    let short = 0x47F6u16.to_le_bytes();
    let mut long = Vec::new();
    put_packed_did(&mut long, DataId(0x0100_47F6), did_base::GFX_OBJ).unwrap();
    assert_ne!(&long[..], &short[..]);
    let mut c = Cur { b: &short, off: 0 };
    assert_eq!(
        packed_did(&mut c, did_base::GFX_OBJ).unwrap().0,
        0x0100_47F6,
        "the short form reads back the same value — which is why only a \
         byte-exact re-encode catches it"
    );
}

// ---- the model's own laws --------------------------------------------------

#[test]
fn template_attributes_are_indexed_by_attribute_id_not_slot() {
    // §4.2 / §6.14: declaration order is S, E, **C, Q**, F, Sf while the
    // ATTRIBUTE enum is S, E, **Q, C**, F, Sf. The two middle ones cross.
    let t = TemplateCg {
        name: b"Bow Hunter".to_vec(),
        icon_image: DataId(0),
        title_id: 0,
        attributes: [40, 30, 100, 100, 50, 10],
        normal_skills: vec![],
        primary_skills: vec![],
    };
    assert_eq!(TEMPLATE_ATTRIBUTE_IDS, [1, 2, 4, 3, 5, 6]);
    assert_eq!(t.attribute(1), Some(40)); // Strength
    assert_eq!(t.attribute(2), Some(30)); // Endurance
    assert_eq!(t.attribute(3), Some(100)); // Quickness — slot 3, not slot 2
    assert_eq!(t.attribute(4), Some(100)); // Coordination — slot 2
    assert_eq!(t.attribute(5), Some(50));
    assert_eq!(t.attribute(6), Some(10));
    assert_eq!(t.attribute(0), None);
    assert_eq!(t.attribute(7), None);

    // Swashbuckler is the row where a slot/id confusion actually shows: its
    // coordination and quickness differ.
    let sw = TemplateCg {
        attributes: [100, 40, 100, 50, 20, 20],
        ..t
    };
    assert_eq!(sw.attribute(4), Some(100), "coordination");
    assert_eq!(sw.attribute(3), Some(50), "quickness");
}

#[test]
fn a_heritage_skill_override_replaces_rather_than_discounts() {
    // §4.1: on a hit the entry's cost is returned outright.
    let bytes = record(&objdesc_empty());
    let cg = CharGenData::parse(&bytes).unwrap();
    let hg = cg.heritage(1).unwrap();
    let o = hg.skill_override(14).expect("Arcane Lore override");
    assert_eq!((o.normal_cost, o.primary_cost), (0, 2));
    assert!(hg.skill_override(1).is_none());
}

#[test]
fn subpalette_wire_units_round_trip_including_the_zero_means_256_case() {
    use crate::clothing::Subpalette;
    for (off, n) in [(0u8, 0u8), (0, 1), (2, 0), (255, 255), (0, 32)] {
        let s = Subpalette::from_wire_units(DataId(0x0400_0001), off, n);
        assert_eq!(s.wire_units(), Some((off, n)), "({off}, {n})");
    }
    // 0 means 256 units, i.e. the whole 2048-slot palette space.
    let full = Subpalette::from_wire_units(DataId(0x0400_0001), 0, 0);
    assert_eq!((full.offset, full.num_colors), (0, 2048));
    assert!(full.is_full_palette());
    // A range that is not a whole unit of 8 has no wire form.
    let odd = Subpalette {
        sub_id: DataId(0x0400_0001),
        offset: 3,
        num_colors: 8,
    };
    assert_eq!(odd.wire_units(), None);
}

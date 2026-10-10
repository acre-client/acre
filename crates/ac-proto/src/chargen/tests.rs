//! `messages-outbound.md` §3.22 and `messages-inbound.md` §3.21 — the four
//! things a fixture can prove without a shard: the field plan, the size
//! formula, the 19-term checksum, and the answer table's two collapses.

use super::*;

/// A payload with a distinct value in every field, so a mis-ordered write in
/// `CG_Pack` cannot land on an equal neighbour and pass.
fn sample() -> CharGenResult {
    CharGenResult {
        heritage_group: 2,
        gender: 1,
        eyes_strip: 3,
        nose_strip: 4,
        mouth_strip: 5,
        hair_color: 6,
        eye_color: 7,
        hair_style: 8,
        headgear_style: -1,
        headgear_color: 0x0400_0011,
        shirt_style: 9,
        shirt_color: 0x0400_0012,
        trousers_style: 10,
        trousers_color: 0x0400_0013,
        footwear_style: 11,
        footwear_color: 0x0400_0014,
        skin_shade: 0.25,
        hair_shade: 0.5,
        headgear_shade: 0.125,
        shirt_shade: 0.75,
        trousers_shade: 1.0,
        footwear_shade: 0.0,
        template_num: 4,
        strength: 50,
        endurance: 40,
        coordination: 30,
        quickness: 20,
        focus: 100,
        self_: 90,
        slot: 3,
        class_id: 1,
        // Retail's shape: 55 entries, most of them Undef.
        skill_advancement_classes: {
            let mut v = vec![0u32; 55];
            v[14] = 2;
            v[15] = 2;
            v[22] = 2;
            v[24] = 2;
            v[36] = 2;
            v[40] = 2;
            v[6] = 3;
            v
        },
        name: PString::new("Testcharacter"),
        start_area: 1,
        is_admin: 0,
        is_envoy: 0,
    }
}

#[test]
fn the_pack_round_trips_field_for_field() {
    let g = sample();
    let mut w = Writer::new();
    g.pack(&mut w);
    let bytes = w.into_inner();
    let mut r = Reader::new(&bytes);
    let (back, version, checksum) = CharGenResult::unpack(&mut r).expect("unpacks");
    r.finish().expect("exact consumption");
    assert_eq!(
        version,
        CharGenResult::VERSION,
        "§3.22.2: version is ALWAYS 1"
    );
    assert_eq!(back, g);
    assert_eq!(checksum, g.checksum());
}

#[test]
fn get_pack_size_is_the_real_length() {
    // §3.22.2: `0xAC + 4*numSkills + packed name`, written as the image writes
    // it — a `0x9C` base scaled by numSkills, plus `0x10` after the name.
    for name in ["A", "Testcharacter", "0123456789012345678901234567890"] {
        for skills in [0usize, 1, 38, 55] {
            let mut g = sample();
            g.name = PString::new(name);
            g.skill_advancement_classes = vec![0; skills];
            let mut w = Writer::new();
            g.pack(&mut w);
            let n = w.into_inner().len();
            assert_eq!(
                g.pack_size(),
                n,
                "GetPackSize disagrees with CG_Pack for name {name:?} / {skills} skills"
            );
            // …and the `0xAC` the spec quotes IS the two halves added: the
            // 0x9C before the name and the 0x10 after it.
            assert_eq!(n, 0xAC + 4 * skills + (2 + name.len()).div_ceil(4) * 4);
        }
    }
}

#[test]
fn the_checksum_is_nineteen_terms_and_not_a_sum_of_everything() {
    let g = sample();
    // Hand-computed from §3.22.2's list, in its order.
    let want: i32 =
        2 + 1 + 3 + 4 + 5 + 6 + 7 + 8 + (-1) + 9 + 10 + 11 + 4 + 50 + 40 + 30 + 20 + 100 + 90;
    assert_eq!(g.checksum(), want);

    // Every field the checksum must NOT see. Change one at a time; the sum
    // holds. A client that sums "everything" is rejected by the server, and
    // this is the test that would catch it.
    let excluded: [fn(&mut CharGenResult); 10] = [
        |g| g.headgear_color = 0xDEAD_BEEF,
        |g| g.shirt_color = 0xDEAD_BEEF,
        |g| g.trousers_color = 0xDEAD_BEEF,
        |g| g.footwear_color = 0xDEAD_BEEF,
        |g| g.skin_shade = 0.99,
        |g| g.slot = 7,
        |g| g.class_id = 0xA9D8,
        |g| g.name = PString::new("Somebodyelse"),
        |g| g.start_area = 3,
        |g| g.is_admin = 1,
    ];
    for (i, mutate) in excluded.iter().enumerate() {
        let mut h = sample();
        mutate(&mut h);
        assert_eq!(
            h.checksum(),
            want,
            "field {i} reached the checksum and must not"
        );
    }
    // …and every field it MUST see.
    let included: [fn(&mut CharGenResult); 19] = [
        |g| g.heritage_group += 1,
        |g| g.gender += 1,
        |g| g.eyes_strip += 1,
        |g| g.nose_strip += 1,
        |g| g.mouth_strip += 1,
        |g| g.hair_color += 1,
        |g| g.eye_color += 1,
        |g| g.hair_style += 1,
        |g| g.headgear_style += 1,
        |g| g.shirt_style += 1,
        |g| g.trousers_style += 1,
        |g| g.footwear_style += 1,
        |g| g.template_num += 1,
        |g| g.strength += 1,
        |g| g.endurance += 1,
        |g| g.coordination += 1,
        |g| g.quickness += 1,
        |g| g.focus += 1,
        |g| g.self_ += 1,
    ];
    for (i, mutate) in included.iter().enumerate() {
        let mut h = sample();
        mutate(&mut h);
        assert_eq!(
            h.checksum(),
            want + 1,
            "term {i} is missing from the checksum"
        );
    }
}

#[test]
fn a_bare_headed_character_carries_minus_one_and_it_reaches_the_checksum() {
    // §3.22.2: the style is SIGNED and −1 is bare-headed — a real outcome of
    // §6.6.1.1's `count + 1` roll, and it is one of the nineteen terms.
    let mut g = sample();
    g.headgear_style = -1;
    let with_none = g.checksum();
    g.headgear_style = 0;
    assert_eq!(g.checksum(), with_none + 1);
}

#[test]
fn the_message_is_opcode_then_account_then_payload() {
    let g = sample();
    let account = PString::new("acct_2");
    let msg = char_gen_result(&account, &g);
    let mut r = Reader::new(&msg);
    assert_eq!(r.u32().unwrap(), 0xF656);
    assert_eq!(r.pstring().unwrap(), account);
    let (back, _, _) = CharGenResult::unpack(&mut r).expect("unpacks");
    r.finish().expect("exact consumption");
    assert_eq!(back, g);
}

#[test]
fn delete_carries_the_slot_and_restore_carries_the_gid() {
    // The asymmetry §3.22.3/§3.22.4 exist to record: delete is BY SLOT, restore
    // is BY GID, and a client that swaps them removes the wrong character.
    let msg = delete_character(&PString::new("acct_2"), 3);
    let mut r = Reader::new(&msg);
    assert_eq!(r.u32().unwrap(), 0xF655);
    assert_eq!(r.pstring().unwrap(), PString::new("acct_2"));
    assert_eq!(r.i32().unwrap(), 3);
    r.finish().expect("no tail");

    let msg = admin_restore_character(ac_types::ObjectId(0x5000_0050));
    assert_eq!(msg.len(), 16, "§3.22.4: both corpus witnesses are 16 bytes");
    let mut r = Reader::new(&msg);
    assert_eq!(r.u32().unwrap(), 0xF7D9);
    assert_eq!(r.u32().unwrap(), 0x5000_0050);
    assert_eq!(r.pstring().unwrap().0.len(), 0, "the name is always empty");
    assert_eq!(
        r.pstring().unwrap().0.len(),
        0,
        "the account is always empty"
    );
    r.finish().expect("no tail");
}

#[test]
fn five_and_six_collapse_and_everything_unknown_is_undef() {
    use verification as v;
    assert_eq!(verification_notice(v::OK), v::OK);
    assert_eq!(verification_notice(v::NAME_IN_USE), v::NAME_IN_USE);
    assert_eq!(verification_notice(v::NAME_BANNED), v::NAME_BANNED);
    assert_eq!(verification_notice(v::CORRUPT), v::CORRUPT);
    // The collapse: wire 6 is DATABASE_DOWN in the enum and posts CORRUPT.
    assert_eq!(verification_notice(v::DATABASE_DOWN), v::CORRUPT);
    assert_eq!(
        verification_notice(v::ADMIN_PRIVILEGE_DENIED),
        v::ADMIN_PRIVILEGE_DENIED
    );
    // §6.5: the posted set is CLOSED at {0,1,3,4,5,7}. Nothing may produce 2
    // (the client-side latch, never on the wire) or 6.
    for code in 0..64u32 {
        let n = verification_notice(code);
        assert!(
            matches!(n, 0 | 1 | 3 | 4 | 5 | 7),
            "code {code} posted {n}, which is outside the closed set"
        );
    }
    assert_eq!(
        verification_notice(2),
        v::UNDEF,
        "PENDING is not a wire code"
    );
}

#[test]
fn the_class_id_table_is_heritage_and_the_admin_flag() {
    use wclassid as w;
    // §6.13 step 3, both columns.
    assert_eq!(w::retail_id(12, false), 0xA9D8);
    assert_eq!(w::retail_id(12, true), 0xA9E6);
    assert_eq!(w::retail_id(13, false), 0xA9D9);
    assert_eq!(w::retail_id(13, true), 0xA9E5);
    for h in [1u32, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11] {
        assert_eq!(w::retail_id(h, false), 1, "heritage {h} is HUMAN");
        assert_eq!(w::retail_id(h, true), 4, "heritage {h} admin is ADMIN");
    }
    // The rows are what a client looks up; the ids are what the map answers.
    // Six distinct rows, six distinct ids.
    let rows: std::collections::BTreeSet<u32> = [12u32, 13, 1]
        .iter()
        .flat_map(|h| [w::row(*h, false), w::row(*h, true)])
        .collect();
    assert_eq!(rows.len(), 6);
}

//! `ui/frontend.md` §6.1–§6.12, the parts that need no DAT.
//!
//! Everything here is a rule the spec states in words and this module turns
//! into a table: the page machine, the Olthoi override in both directions,
//! §6.16's twelve-of-thirteen toggle, the two crossed attribute rows, the
//! out-of-order Swashbuckler, §6.11's `ETown = startArea + 1`, and §6.10.1's
//! two arithmetic rules. The gate that needs the real layouts and the real
//! strings is `cargo xtask parity chargen-pages`.

use super::*;

#[test]
fn the_six_pages_are_the_six_states_in_order() {
    // §6.1's page table against §6.2's `0x10000025`..`0x1000002A`, and every
    // slot/tab/layout distinct.
    assert_eq!(PAGES.len(), 6);
    for (i, p) in PAGES.iter().enumerate() {
        assert_eq!(p.progress, progress::ALL[i]);
        assert_eq!(p.master_state, 0x1000_0025 + i as u32);
        assert_eq!(p.slot, 0x1000_03D1 + i as u32);
        assert_eq!(p.tab, 0x1000_03EF + i as u32);
        assert_eq!(p.base_layout, 0x2100_0046 + i as u32);
        assert_eq!(p.widget_class, 0x1000_0039 + i as u32);
    }
}

#[test]
fn next_and_back_walk_the_six_and_back_stops_at_exit() {
    // §6.2's handler: back is `state - 1` **or `DoExit` at Heritage**, next is
    // `state + 1` while `state < 6`, finish is Summary-only.
    assert_eq!(
        shell_press(element::BACK, progress::HERITAGE),
        Some(Action::Exit)
    );
    assert_eq!(
        shell_press(element::BACK, progress::PROFESSION),
        Some(Action::Goto(progress::HERITAGE, Direction::Back))
    );
    assert_eq!(
        shell_press(element::NEXT, progress::TOWN),
        Some(Action::Goto(progress::SUMMARY, Direction::Forward))
    );
    // At Summary next does nothing at all and finish is live.
    assert_eq!(shell_press(element::NEXT, progress::SUMMARY), None);
    assert_eq!(
        shell_press(element::FINISH, progress::SUMMARY),
        Some(Action::Finish)
    );
    // …and finish is dead everywhere else, which is what keeps a half-built
    // character off the wire.
    for p in progress::ALL.iter().filter(|p| **p != progress::SUMMARY) {
        assert_eq!(shell_press(element::FINISH, *p), None, "finish on page {p}");
    }
}

#[test]
fn next_is_hidden_only_on_summary_and_finish_only_there() {
    for p in progress::ALL {
        let v = set_progress_state(p, Direction::Forward, 1);
        assert_eq!(v.next_visible, p != progress::SUMMARY);
        assert_eq!(v.finish_visible, p == progress::SUMMARY);
        assert_eq!(v.page, p);
        // Exactly one tab in state 6, and it is this page's.
        let lit: Vec<u32> = v
            .tabs
            .iter()
            .filter(|(_, _, s)| *s == TAB_STATE_SELECTED)
            .map(|(e, _, _)| *e)
            .collect();
        assert_eq!(lit, vec![page(p).unwrap().tab]);
    }
}

#[test]
fn a_non_olthoi_heritage_shows_all_six_tabs_and_remaps_nothing() {
    for h in [1u32, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11] {
        let v = set_progress_state(progress::TOWN, Direction::Forward, h);
        assert_eq!(v.page, progress::TOWN, "heritage {h}");
        assert!(v.tabs.iter().all(|(_, vis, _)| *vis), "heritage {h}");
    }
}

#[test]
fn the_olthoi_override_hides_three_tabs_and_remaps_in_both_directions() {
    // §6.2, both Olthoi heritages, both directions.
    for h in [OLTHOI_SOLDIER, OLTHOI_SPITTER] {
        let v = set_progress_state(progress::HERITAGE, Direction::Forward, h);
        let hidden: Vec<u32> = v
            .tabs
            .iter()
            .filter(|(_, vis, _)| !*vis)
            .map(|(e, _, _)| *e)
            .collect();
        assert_eq!(hidden, OLTHOI_HIDDEN_TABS.to_vec(), "heritage {h}");

        for req in [progress::PROFESSION, progress::SKILLS] {
            assert_eq!(remap(req, Direction::Forward, true), progress::APPEARANCE);
            assert_eq!(remap(req, Direction::Back, true), progress::HERITAGE);
        }
        assert_eq!(
            remap(progress::TOWN, Direction::Forward, true),
            progress::SUMMARY
        );
        assert_eq!(
            remap(progress::TOWN, Direction::Back, true),
            progress::APPEARANCE
        );
        // The three pages an Olthoi character DOES have are never remapped.
        for req in [progress::HERITAGE, progress::APPEARANCE, progress::SUMMARY] {
            assert_eq!(remap(req, Direction::Forward, true), req);
            assert_eq!(remap(req, Direction::Back, true), req);
        }
    }
}

#[test]
fn an_olthoi_walk_is_heritage_appearance_summary_both_ways() {
    // The remap composed: pressing *next* three times and *back* three times
    // has to visit exactly the three pages the tabs left standing.
    let mut page = progress::HERITAGE;
    let mut seen = vec![page];
    for _ in 0..2 {
        let Some(Action::Goto(req, dir)) = shell_press(element::NEXT, page) else {
            panic!("next refused on {page}");
        };
        page = set_progress_state(req, dir, OLTHOI_SOLDIER).page;
        seen.push(page);
    }
    assert_eq!(
        seen,
        vec![progress::HERITAGE, progress::APPEARANCE, progress::SUMMARY]
    );
    let mut back = vec![page];
    for _ in 0..2 {
        let Some(Action::Goto(req, dir)) = shell_press(element::BACK, page) else {
            panic!("back refused on {page}");
        };
        page = set_progress_state(req, dir, OLTHOI_SOLDIER).page;
        back.push(page);
    }
    assert_eq!(
        back,
        vec![progress::SUMMARY, progress::APPEARANCE, progress::HERITAGE]
    );
    // …and at Heritage, back leaves the screen.
    assert_eq!(shell_press(element::BACK, page), Some(Action::Exit));
}

#[test]
fn twelve_heritage_buttons_toggle_the_tabs_and_lugian_does_not() {
    // §6.16: ten show, two hide, and `0x100005F1` Lugian is in NEITHER group.
    let mut show = 0;
    let mut hide = 0;
    for (e, h) in heritage::BUTTONS {
        match heritage_tab_toggle(e) {
            Some(true) => show += 1,
            Some(false) => hide += 1,
            None => assert_eq!(e, heritage::LUGIAN_BUTTON, "heritage {h}"),
        }
    }
    assert_eq!((show, hide), (10, 2));
    assert_eq!(heritage_tab_toggle(heritage::LUGIAN_BUTTON), None);
    // The elements the two blocks move are the three middle tabs.
    assert_eq!(OLTHOI_HIDDEN_TABS, [0x1000_03F0, 0x1000_03F1, 0x1000_03F3]);
}

#[test]
fn thirteen_heritages_have_thirteen_backdrop_states_and_twelve_descriptions() {
    let mut states = Vec::new();
    for (_, h) in heritage::BUTTONS {
        states.push(heritage::backdrop_state(h).expect("every heritage has a backdrop state"));
    }
    assert_eq!(states.len(), 13);
    let mut sorted = states.clone();
    sorted.sort_unstable();
    sorted.dedup();
    assert_eq!(sorted.len(), 13, "the thirteen backdrop states must differ");
    // §6.7.1's TABLE, heritage by heritage. **The nine expansion states are
    // not in heritage order** — `0x58`..`0x60` are handed out 5, 10, 6, 11, 9,
    // 12, 13, 7, 8 — and A2.2b shipped `0x58 + (h − 5)` instead, which is a
    // permutation of the same nine. Five heritages drew the wrong backdrop, and
    // neither this test nor the `chargen-pages` gate could see it: both asked
    // only that the thirteen states were AUTHORED and DISTINCT, which a
    // permutation satisfies. Written out one row at a time now, because that is
    // the only shape a wrong permutation fails.
    let want: [(u32, u32); 13] = [
        (1, 0x1000_0021),
        (2, 0x1000_0022),
        (3, 0x1000_0023),
        (4, 0x1000_0024),
        (5, 0x1000_0058),
        (6, 0x1000_005A),
        (7, 0x1000_005F),
        (8, 0x1000_0060),
        (9, 0x1000_005C),
        (10, 0x1000_0059),
        (11, 0x1000_005B),
        (12, 0x1000_005D),
        (13, 0x1000_005E),
    ];
    for (h, state) in want {
        assert_eq!(
            heritage::backdrop_state(h),
            Some(state),
            "heritage {h}'s backdrop state"
        );
    }
    assert_eq!(heritage::backdrop_state(0), None);
    assert_eq!(heritage::backdrop_state(14), None);

    // §6.7: thirteen heritages, TWELVE string pairs — Penumbraen's is
    // Umbraen's. This is retail behaviour, not a gap.
    let mut keys: Vec<&str> = (1..=13)
        .map(|h| heritage::description_key(h).expect("every heritage is described"))
        .collect();
    assert_eq!(keys[9], keys[4], "Penumbraen shares Umbraen's description");
    keys.sort_unstable();
    keys.dedup();
    assert_eq!(keys.len(), 12);
}

#[test]
fn the_profession_rows_are_indexed_by_attribute_id_with_the_middle_two_crossed() {
    // §6.8: the layout lists Coordination before Quickness; the enum is
    // Strength, Endurance, Quickness, Coordination, Focus, Self.
    let ids: Vec<u32> = profession::ROWS.iter().map(|(_, id)| *id).collect();
    assert_eq!(ids, vec![1, 2, 4, 3, 5, 6]);
    // The elements ARE in layout order, which is what makes the crossing
    // invisible to anything that binds by position.
    let els: Vec<u32> = profession::ROWS.iter().map(|(e, _)| *e).collect();
    assert_eq!(
        els,
        vec![
            0x1000_03E6,
            0x1000_03E7,
            0x1000_03E8,
            0x1000_03E9,
            0x1000_03EA,
            0x1000_03EB
        ]
    );
    // …and it is the same order the summary's ten rows read (§6.12.1).
    assert_eq!(ids, summary::ATTRIBUTE_ROW_IDS.to_vec());
}

#[test]
fn swashbuckler_is_template_two_and_the_last_state() {
    // §6.8: `EProfession` and the template index are the same number, and the
    // layout's row order is not it.
    let templates: Vec<i32> = profession::BUTTONS.iter().map(|(_, t)| *t).collect();
    assert_eq!(templates, vec![0, 1, 3, 4, 5, 6, 2]);
    assert_eq!(profession::host_state(2), Some(0x1000_0031));
    assert_eq!(profession::host_state(0), Some(0x1000_002B));
    assert_eq!(profession::host_state(6), Some(0x1000_0030));
    assert_eq!(profession::host_state(-1), None);
    assert_eq!(profession::host_state(7), None);
    // Seven templates, seven distinct states, seven distinct descriptions.
    let mut states: Vec<u32> = templates
        .iter()
        .map(|t| profession::host_state(*t).unwrap())
        .collect();
    states.sort_unstable();
    states.dedup();
    assert_eq!(states.len(), 7);
    let mut keys: Vec<&str> = templates
        .iter()
        .map(|t| profession::description_key(*t).unwrap())
        .collect();
    keys.sort_unstable();
    keys.dedup();
    assert_eq!(keys.len(), 7);
}

#[test]
fn the_attribute_value_field_clamps_and_the_slider_tracks_typing() {
    // §6.8: the Scrollbar's reported position is FLOORED at 10; the value
    // Text's edit sets the slider to `clamp(value * 0.01, 0.1, 1.0)` without
    // committing.
    assert_eq!(profession::scrollbar_commit(0), 10);
    assert_eq!(profession::scrollbar_commit(10), 10);
    assert_eq!(profession::scrollbar_commit(55), 55);
    assert!((profession::scrollbar_position(5) - 0.1).abs() < 1e-6);
    assert!((profession::scrollbar_position(50) - 0.5).abs() < 1e-6);
    assert!((profession::scrollbar_position(300) - 1.0).abs() < 1e-6);
}

#[test]
fn the_untrained_split_is_min_level_not_the_advancement_class() {
    // §6.9 / §6.12.1: Useable and Unuseable Untrained BOTH match class 1, and
    // the split is `_min_level` below 2. A client keying off the class alone
    // renders three sections instead of four.
    use skills::Category;
    assert_eq!(skills::category_of(3, 0), Category::Specialized);
    assert_eq!(skills::category_of(2, 9), Category::Trained);
    assert_eq!(skills::category_of(1, 0), Category::UseableUntrained);
    assert_eq!(skills::category_of(1, 1), Category::UseableUntrained);
    assert_eq!(skills::category_of(1, 2), Category::UnuseableUntrained);
    // An `Undef` entry (index 0 and §6.6.5's sixteen key gaps) is not a
    // trained thing, so it sorts with the untrained rows rather than crashing.
    assert_eq!(skills::category_of(0, 0), Category::UseableUntrained);
    // The four headers are in build order.
    assert_eq!(
        Category::ALL.map(|c| c.key()),
        [
            "ID_CharGen_Specialized",
            "ID_CharGen_Trained",
            "ID_CharGen_UseableUntrained",
            "ID_CharGen_UnuseableUntrained"
        ]
    );
}

#[test]
fn etown_is_start_area_plus_one_and_the_fifth_area_has_no_button() {
    // §6.11: the page adds one on the way in and subtracts one on the way
    // out, and it is `startArea` that reaches the wire.
    for (_, etown, area) in town::BUTTONS {
        assert_eq!(etown as i32, area + 1);
        assert!(town::page_state(area).is_some());
    }
    // The four page states are NOT in button order — Sanamar is second.
    assert_eq!(town::page_state(0), Some(0x1000_0034));
    assert_eq!(town::page_state(3), Some(0x1000_0035));
    assert_eq!(town::page_state(2), Some(0x1000_0036));
    assert_eq!(town::page_state(1), Some(0x1000_0037));
    // Start area 4 — OlthoiLair — has no Button, no page state and no
    // description. A client that hard-codes four start areas creates Olthoi
    // characters in Holtburg.
    assert!(town::BUTTONS.iter().all(|(_, _, a)| *a != 4));
    assert_eq!(town::page_state(4), None);
    assert_eq!(town::name_key(4), None);
}

#[test]
fn the_summary_list_is_nineteen_fixed_rows_before_a_single_skill() {
    // §6.12.1: four template-0 lines, one template-1 header, TEN template-2
    // rows (not six), then four skill sections.
    assert_eq!(summary::HEAD_LABELS.len(), 4);
    assert_eq!(summary::ATTRIBUTE_ROW_LABELS.len(), 10);
    assert_eq!(summary::SKILL_SECTION_HEADERS.len(), 4);
    assert_eq!(summary::ATTRIBUTE_ROW_LABELS[9], "Skill Credits");
    // The three computed rows sit between the six attributes and the credits.
    assert_eq!(
        &summary::ATTRIBUTE_ROW_LABELS[6..9],
        &["Health", "Stamina", "Mana"]
    );
    // Four sections, one per category, in the same order as the skills page's
    // four header keys (`ID_CharGen_<words>`, the label "<words> Skills").
    for (i, c) in skills::Category::ALL.iter().enumerate() {
        let words = summary::SKILL_SECTION_HEADERS[i].trim_end_matches(" Skills");
        assert_eq!(format!("ID_CharGen_{}", words.replace(' ', "")), c.key());
    }
}

#[test]
fn the_palset_shade_index_never_runs_off_the_end() {
    // §6.10.1: `trunc((num_pals - 1e-6) * shade)`. The epsilon is the whole
    // point — the obvious `trunc(num_pals * shade)` reads one past the array
    // at full shade.
    assert_eq!(appearance::palette_index_for_shade(8, 1.0), Some(7));
    assert_eq!(appearance::palette_index_for_shade(8, 0.0), Some(0));
    assert_eq!(appearance::palette_index_for_shade(8, 0.5), Some(3));
    assert_eq!(appearance::palette_index_for_shade(1, 1.0), Some(0));
    // Out of range is refused, not clamped.
    assert_eq!(appearance::palette_index_for_shade(8, 1.0001), None);
    assert_eq!(appearance::palette_index_for_shade(8, -0.0001), None);
    assert_eq!(appearance::palette_index_for_shade(0, 0.5), None);
}

#[test]
fn a_swatch_is_the_truncating_average_of_its_palset() {
    // §6.10.1: unsigned, truncating, per channel.
    assert_eq!(
        appearance::average_swatch(&[0xFF00_0000, 0xFF00_0002]),
        Some((0, 0, 1))
    );
    assert_eq!(
        appearance::average_swatch(&[0xFFFF_FFFF]),
        Some((255, 255, 255))
    );
    assert_eq!(appearance::average_swatch(&[]), None);
}

#[test]
fn only_the_clothing_rows_wrap_through_none() {
    // §6.10: modular in both directions, except that the four clothing rows
    // wrap through -1 — "none", which is how headgear is removed.
    assert_eq!(appearance::wrap(0, 3, -1, false), 2);
    assert_eq!(appearance::wrap(2, 3, 1, false), 0);
    assert_eq!(appearance::wrap(0, 3, -1, true), -1);
    assert_eq!(appearance::wrap(-1, 3, -1, true), 2);
    assert_eq!(appearance::wrap(2, 3, 1, true), -1);
    assert_eq!(appearance::wrap(-1, 3, 1, true), 0);
    // A row whose list is empty has nothing to wrap through.
    assert_eq!(appearance::wrap(0, 0, 1, false), 0);
    assert_eq!(appearance::wrap(0, 0, 1, true), -1);
}

#[test]
fn the_eyes_row_is_the_odd_one_and_its_probe_is_in_the_eye_band() {
    // §6.10.1: every probe index sits inside its feature's own band of the
    // composed palette, and the eyes row is the one that skips the average.
    let by_id = |id: u32| *appearance::PARTS.iter().find(|p| p.id == id).unwrap();
    assert_eq!(by_id(appearance::EYES).probe, 0x103);
    let (o, l) = appearance::BAND_EYES;
    assert!((o..o + l).contains(&by_id(appearance::EYES).probe));
    let (o, l) = appearance::BAND_HAIR;
    assert!((o..o + l).contains(&by_id(1).probe));
    let (o, l) = appearance::BAND_SKIN;
    for id in [3, 4, 5] {
        assert!((o..o + l).contains(&by_id(id).probe), "part {id}");
    }
    // The four clothing rows share one probe outside all three bands.
    for id in 6..=9 {
        assert_eq!(by_id(id).probe, 0x520);
        assert_eq!(by_id(id).group, appearance::Group::Clothes);
    }
    for id in 1..=5 {
        assert_eq!(by_id(id).group, appearance::Group::Face);
    }
    // Nine rows, nine swatches, nine pointers.
    assert_eq!(appearance::PARTS.len(), 9);
    assert_eq!(appearance::SWATCHES.len(), 9);
    assert_eq!(appearance::POINTERS.len(), 9);
}

#[test]
fn the_shade_scrollbar_is_thousandths() {
    // §6.10: the bar reports 0..1000 and the page multiplies by 0.001,
    // clamped — `widgets.md` §4.8's convention.
    assert!((appearance::shade_from_scrollbar(0) - 0.0).abs() < 1e-9);
    assert!((appearance::shade_from_scrollbar(1000) - 1.0).abs() < 1e-9);
    assert!((appearance::shade_from_scrollbar(250) - 0.25).abs() < 1e-9);
    assert!((appearance::shade_from_scrollbar(-5) - 0.0).abs() < 1e-9);
    assert!((appearance::shade_from_scrollbar(5000) - 1.0).abs() < 1e-9);
}

#[test]
fn the_appearance_camera_is_placed_by_heritage() {
    // §6.10: the two Olthoi heritages and heritage 7 each get their own, and
    // everything else shares one.
    assert_eq!(appearance::camera(12), (-1.85, 1.85));
    assert_eq!(appearance::camera(13), (-3.05, 2.75));
    assert_eq!(appearance::camera(7), (-0.85, 1.65));
    for h in [1u32, 2, 3, 4, 5, 6, 8, 9, 10, 11] {
        assert_eq!(appearance::camera(h), (-0.55, 1.65), "heritage {h}");
    }
}

#[test]
fn the_shell_answers_only_its_own_twelve_buttons() {
    // A page's own button is the page's — the shell handler must not claim
    // one. The heritage page's thirteen and the town page's four are the two
    // that sit closest to the shell's ids.
    for (e, _) in heritage::BUTTONS {
        assert_eq!(shell_press(e, progress::HERITAGE), None, "{e:#010x}");
    }
    for (e, _, _) in town::BUTTONS {
        assert_eq!(shell_press(e, progress::TOWN), None, "{e:#010x}");
    }
    assert_eq!(
        shell_press(element::HELP, progress::HERITAGE),
        Some(Action::ToggleHelp)
    );
    assert_eq!(
        shell_press(element::RANDOM, progress::TOWN),
        Some(Action::Random(progress::TOWN))
    );
    assert_eq!(
        shell_press(element::EXIT, progress::SUMMARY),
        Some(Action::Exit)
    );
}

// ---- A·R84: the three string silences, consumed -------------------------

#[test]
fn every_attribute_has_a_hard_coded_english_name() {
    // §6.8.1: `GetAttributeName` copies one of six literals out of `.rdata`
    // and makes no calls at all — no hash, no `StringInfo`, no string table.
    // These are the one part of the screen retail never localized.
    assert_eq!(profession::attribute_name(1), Some("Strength"));
    assert_eq!(profession::attribute_name(2), Some("Endurance"));
    assert_eq!(profession::attribute_name(3), Some("Quickness"));
    assert_eq!(profession::attribute_name(4), Some("Coordination"));
    assert_eq!(profession::attribute_name(5), Some("Focus"));
    assert_eq!(profession::attribute_name(6), Some("Self"));
    assert_eq!(profession::attribute_name(0), None);
    assert_eq!(profession::attribute_name(7), None);
    // The on-screen row order crosses the middle pair, and the NAMES have to
    // cross with it: the third row down is Coordination, ATTRIBUTE 4.
    let on_screen: Vec<&str> = profession::ROWS
        .iter()
        .map(|(_, id)| profession::attribute_name(*id).expect("named"))
        .collect();
    assert_eq!(
        on_screen,
        vec![
            "Strength",
            "Endurance",
            "Coordination",
            "Quickness",
            "Focus",
            "Self"
        ]
    );
    // Six rows, six distinct tooltip sids, and the tooltip is the DESCRIPTION
    // sentence rather than the name (§6.8.1).
    let mut sids: Vec<u32> = (1..=6)
        .map(|id| profession::attribute_tooltip_sid(id).expect("has a tooltip"))
        .collect();
    sids.sort_unstable();
    sids.dedup();
    assert_eq!(sids.len(), 6);
}

#[test]
fn the_heritage_description_is_five_fragments_and_penumbraen_shares_two() {
    // §6.7.1: three heritage-independent fragments, then this heritage's bonus
    // line, a newline, and its description — in that order.
    let f = heritage::description_fragments(1).expect("Aluvian");
    assert_eq!(f[0], heritage::STARTING_SKILLS_HEADER);
    assert_eq!(f[1], heritage::STARTING_SKILLS);
    assert_eq!(f[2], heritage::BONUS_SKILLS_HEADER);
    assert_eq!(f[3], "ID_CharGen_AluvianText_BonusSkills_Trained");
    assert_eq!(f[4], "", "the fifth fragment is a bare newline");
    assert_eq!(f[5], "ID_CharGen_AluvianText");
    // Arms 5 and 10 of BOTH jump tables are the same address, so Penumbraen
    // shares Umbraen's bonus line as well as its description.
    assert_eq!(
        heritage::description_fragments(10),
        heritage::description_fragments(5)
    );
    // …and no other pair does.
    for a in 1..=13u32 {
        for b in (a + 1)..=13u32 {
            if (a, b) == (5, 10) {
                continue;
            }
            assert_ne!(
                heritage::description_fragments(a),
                heritage::description_fragments(b),
                "heritages {a} and {b} must not share a description"
            );
        }
    }
    assert_eq!(heritage::description_fragments(14), None);
}

#[test]
fn the_town_text_is_the_description_then_a_blank_line_then_the_how_to() {
    // §6.11: `sprintf_append(L"\n\n%s\n", howTo)` onto the description — the
    // description FIRST, the how-to LAST, a blank line between.
    assert_eq!(town::town_text("Desc.", "How to."), "Desc.\n\nHow to.\n");
    // All four towns are described, and Holtburg is the one A2.2b could not
    // name (`ID_CharGen_HoltText`, not `HoltburgText`).
    assert_eq!(town::description_key(0), Some("ID_CharGen_HoltText"));
    let mut keys: Vec<&str> = (0..4)
        .map(|a| town::description_key(a).expect("described"))
        .collect();
    keys.sort_unstable();
    keys.dedup();
    assert_eq!(keys.len(), 4);
    // The fifth start area still has none — it has no Button either.
    assert_eq!(town::description_key(4), None);
}

#[test]
fn the_summary_how_to_is_three_keys_joined_in_code() {
    // §6.12.2: head + one of 22 heritage x sex example-name paragraphs +
    // tail, appended in that order and written with ONE `SetText`. A client
    // that binds a single StringInfo draws a third of the paragraph.
    let lookup = |k: &str| Some(format!("<{k}>"));
    assert_eq!(
        summary::howto_text(1, 1, lookup),
        "<ID_CharGen_SummaryHowTo><ID_CharGen_AluMaleNames><ID_CharGen_SummaryHowToEnd>"
    );
    // The sex compare is `mGender == 2` -> FEMALE, everything else male —
    // not `gender == 1` -> male, which agrees on the two values a page can
    // produce and disagrees on every other.
    assert_eq!(
        summary::howto_names_key(1, 2).unwrap(),
        "ID_CharGen_AluFemaleNames"
    );
    assert_eq!(
        summary::howto_names_key(1, 1).unwrap(),
        "ID_CharGen_AluMaleNames"
    );
    assert_eq!(
        summary::howto_names_key(1, 0).unwrap(),
        "ID_CharGen_AluMaleNames"
    );
    assert_eq!(
        summary::howto_names_key(1, 7).unwrap(),
        "ID_CharGen_AluMaleNames"
    );
    // The two shared jump-table slots: 10 takes 5's arm and 13 takes 12's, so
    // there are 22 keys over 13 heritages x 2 sexes, not 26.
    for g in [1, 2] {
        assert_eq!(
            summary::howto_names_key(10, g),
            summary::howto_names_key(5, g)
        );
        assert_eq!(
            summary::howto_names_key(13, g),
            summary::howto_names_key(12, g)
        );
    }
    let all: std::collections::BTreeSet<String> = (1..=13u32)
        .flat_map(|h| [1u32, 2].map(move |g| (h, g)))
        .filter_map(|(h, g)| summary::howto_names_key(h, g))
        .collect();
    assert_eq!(all.len(), 22);
    // `AunT` for the Tumerok is the literal in the binary.
    assert_eq!(
        summary::howto_names_key(7, 1).unwrap(),
        "ID_CharGen_AunTMaleNames"
    );
    // Outside 1..=13 the jump is skipped, `InqString` fails on a
    // default-constructed StringInfo, and the code branches PAST the
    // remaining appends — so the tail goes too and the box shows the opening
    // line alone.
    assert_eq!(summary::howto_names_key(0, 1), None);
    assert_eq!(summary::howto_names_key(14, 1), None);
    assert_eq!(
        summary::howto_text(14, 1, lookup),
        "<ID_CharGen_SummaryHowTo>"
    );
    // …and the same arm when the key exists but the table cannot answer it.
    assert_eq!(
        summary::howto_text(1, 1, |k| (k == summary::HOWTO_HEAD_KEY)
            .then(|| "head".into())),
        "head"
    );
}

/// §6.9.2's `MakeSkillFormula`, over the two shapes retail's `SKILL_TABLE`
/// actually contains plus the two the literal set implies but the table does
/// not carry.
#[test]
fn the_skill_formula_is_built_from_the_skill_table_row() {
    use ac_dat::charsheet::SkillFormula;
    let f = |w, x, y, z, attr1, attr2| SkillFormula {
        w,
        x,
        y,
        z,
        attr1,
        attr2,
    };
    // Retail's own quoted string, §6.9.2: two bare attribute terms (both
    // multipliers are 1, so the `"(%u x %s)"` form is jumped past) and a
    // divisor of 3.
    assert_eq!(
        skills::skill_formula(&f(0, 1, 1, 3, 1, 4)),
        "Formula : (Strength + Coordination) / 3"
    );
    // `Run` — one attribute (`_attr2 == 0`, 10 of retail's 38 skills) and
    // `_z == 1`, which is the divisor's own pinned skip. Both terms absent.
    assert_eq!(
        skills::skill_formula(&f(0, 1, 0, 1, 3, 0)),
        "Formula : (Quickness)"
    );
    // The multiplier form, which no shipped skill reaches: strictly greater
    // than 1, so 1 stays bare and 2 does not.
    assert_eq!(
        skills::skill_formula(&f(0, 2, 1, 2, 5, 6)),
        "Formula : ((2 x Focus) + Self) / 2"
    );
    // …and the flat bonus, which no shipped skill reaches either (`_w` is 0
    // for all 38).
    assert_eq!(
        skills::skill_formula(&f(7, 1, 0, 1, 2, 0)),
        "Formula : (Endurance) +7"
    );
}

/// §6.9.2's two Texts, spelled out — including the two spaces before the `+`
/// in both bonus lines and the closing newline on each string.
#[test]
fn the_info_box_is_the_name_the_score_and_five_body_parts() {
    assert_eq!(
        skills::info_title("Two Handed Combat", 7),
        "Two Handed Combat (7)\n"
    );
    // 1 UNTRAINED adds no bonus line at all — the ladder is `CMP 2` then
    // `CMP 3`, and anything else falls past both.
    assert_eq!(
        skills::info_body("desc", 1, "Formula : (Strength)"),
        "desc\nFormula : (Strength)\n"
    );
    assert_eq!(
        skills::info_body("desc", 2, "F"),
        "desc\nTraining Bonus  +5\nF\n"
    );
    assert_eq!(
        skills::info_body("desc", 3, "F"),
        "desc\nSpecialization Bonus  +10\nF\n"
    );
    // The two literals are the image's, two spaces and all.
    assert!(skills::TRAINING_BONUS.contains("Bonus  +5"));
    assert!(skills::SPECIALIZATION_BONUS.contains("Bonus  +10"));
}

/// §6.9.1's id→role map after A·R97 — the four ids that were wrong, pinned by
/// the column each belongs to. A skill NAME cannot draw in the 34-px column
/// `0x10000302` sits in, which is what the old map did.
#[test]
fn the_skill_row_ids_are_a_r97s_map() {
    assert_eq!(skills::ROW_ICON, 0x1000_0300);
    assert_eq!(skills::ROW_NAME, 0x1000_0301);
    assert_eq!(skills::ROW_SCORE, 0x1000_0302);
    assert_eq!(skills::ROW_RAISE_COST, 0x1000_0303);
    assert_eq!(skills::ROW_RAISE, 0x1000_0304);
    assert_eq!(skills::ROW_LOWER, 0x1000_0305);
    assert_eq!(skills::ROW_LOWER_GAIN, 0x1000_0306);
}

/// §6.3.1: the creator has no `OnAction` and no input map — it answers global
/// message 1, with exactly two compares. The table is the listener's own; **no key
/// feeds it** (§6.3.1 CORRECTED, A·R514; item POP7): the client routes no Escape to it,
/// so Escape in the creator does nothing and `DoExit` is the Exit button's alone.
#[test]
fn the_listener_table_has_two_arms_and_the_exit_button_runs_do_exit() {
    assert_eq!(
        listen_to_global_message(ESCAPE_ACTION),
        Some(Action::Exit),
        "the listener's 0x27 arm is DoExit (never fed: no live layer binds Escape)"
    );
    assert_eq!(
        listen_to_global_message(HELP_CLICK_ACTION),
        Some(Action::ToggleHelp),
        "0x7B ToggleHelp -> KeyStone::OpenHelp"
    );
    // "anything else — ignored, the body falls to its RET." Two compares, not
    // a table: `0x26` and `0x28` sit either side of Escape and must miss.
    for a in [0u32, 1, 0x26, 0x28, 0x7A, 0x7C, 0xFFFF] {
        assert_eq!(listen_to_global_message(a), None, "action {a:#x}");
    }
    // §6.2/§6.3.1: the Exit button and *back* on Heritage reach the SAME
    // function `DoExit`, on every page — so both raise the warning and
    // neither leaves.
    assert_eq!(
        shell_press(element::EXIT, progress::HERITAGE),
        Some(Action::Exit)
    );
    assert_eq!(
        shell_press(element::EXIT, progress::SUMMARY),
        Some(Action::Exit)
    );
    assert_eq!(
        shell_press(element::BACK, progress::HERITAGE),
        Some(Action::Exit)
    );
    // …and *back* anywhere else is a page move, not an exit.
    assert_eq!(
        shell_press(element::BACK, progress::SKILLS),
        Some(Action::Goto(progress::PROFESSION, Direction::Back))
    );
}

/// §6.12.2: the seed and the `SelectAll` are inside ONE latch, so a caller
/// cannot get one without the other.
#[test]
fn the_name_field_is_seeded_and_selected_together() {
    assert_eq!(
        summary::name_field(false, "ignored", "[ Name ]"),
        ("[ Name ]".to_string(), true)
    );
    // Once anything is typed the latch is set and `Update` never touches the
    // text again — and the band goes with it.
    assert_eq!(
        summary::name_field(true, "Tamsin", "[ Name ]"),
        ("Tamsin".to_string(), false)
    );
}

//! `frontend.md` §6.6's arithmetic, over a synthetic CHAR_GEN record built
//! from `chargen.md` §4's own tables. The real record is `dat-chargen`'s job.
//!
//! Every expected number below is either stated in the spec (330/52, 60/68,
//! the seven templates' attributes, the 0.75 cutoff, the three exponents and
//! the three empty-list constants) or computed by hand from a formula the
//! spec states, and the computation is written out where that is the case.
//!
//! The fixture models retail's **shape** rather than its size, and two shapes
//! matter for A·R79. The skill table is keyed with a gap and a top key of 44,
//! so `totalNumSkills` is 45 over five entries — the same "one plus the
//! highest key, not the entry count" law that makes it 55 over 38 on retail
//! data (§6.6.5). And two skills cost **0 to train** for the two reasons
//! retail's six do: 14 Arcane Lore through the heritage's CHAR_GEN override,
//! 44 through the SKILL_TABLE itself — so `ResetSkillLevels` must leave
//! exactly those two Trained (§6.6.3).

use super::*;
use ac_dat::chargen::{
    EyesStripCg, FaceStripCg, HairStyleCg, HeritageGroup, SexCg, SkillCg, StartArea, StartPosition,
    StyleCg, TemplateCg,
};
use ac_dat::charsheet::{SkillBase, SkillFormula};
use ac_dat::clothing::ObjDesc;
use ac_dat::CharGenData;
use ac_dat::IHash;

// ---- fixtures --------------------------------------------------------------

/// The four skills the templates below use, plus Arcane Lore (14) — whose
/// `SkillBase` costs are `chargen.md` §4.1's own 4 / 6, so the heritage
/// override can be seen replacing them — plus 44, which the table itself
/// prices at 0 to train.
fn skill_table() -> SkillTable {
    let base = |trained_cost: u32, specialized_cost: u32| SkillBase {
        description: b"d".to_vec(),
        name: b"n".to_vec(),
        icon: 0,
        trained_cost,
        specialized_cost,
        category: 1,
        chargen_use: 1,
        min_level: 1,
        formula: SkillFormula {
            w: 0,
            x: 1,
            y: 0,
            z: 2,
            attr1: 1,
            attr2: 0,
        },
        upper_bound: 0.0,
        lower_bound: 0.0,
        learn_mod: 0.0,
    };
    SkillTable {
        table_size: 8,
        skills: vec![
            (14, base(4, 6)), // Arcane Lore — the overridden one
            (40, base(6, 10)),
            (41, base(4, 8)),
            (42, base(2, 4)),
            (43, base(8, 12)),
            // §6.6.3's other cause: free to train, not free to specialise.
            (44, base(0, 8)),
        ],
    }
}

/// §6.6.3: the ids the fixture's data leaves **Trained** after every
/// `ResetSkillLevels` — 14 through the heritage override, 44 through the
/// table. Retail's list is six long for exactly these two reasons.
const FREE_TO_TRAIN: [u32; 2] = [14, 44];

fn template(name: &str, attrs: [i32; 6], normal: &[i32], primary: &[i32]) -> TemplateCg {
    TemplateCg {
        name: name.as_bytes().to_vec(),
        icon_image: DataId(0),
        title_id: 0,
        attributes: attrs,
        normal_skills: normal.to_vec(),
        primary_skills: primary.to_vec(),
    }
}

fn style(name: &str) -> StyleCg {
    StyleCg {
        name: name.as_bytes().to_vec(),
        clothing_table: DataId(0),
        weenie_default: 0,
    }
}

/// One `(heritage, gender)` record with list counts chosen to be distinct, so
/// a roll that reaches for the wrong list is visible: 3 eye strips, 2 nose, 4
/// mouth, 2 hair colours, 3 eye colours, 5 hair styles, **2 headgear** (a pool
/// of 3, §6.6.1.1), 3 shirts, 2 trousers, 2 footwear, 4 clothing colours.
fn sex() -> SexCg {
    let hair = HairStyleCg {
        icon_image: DataId(0),
        bald: false,
        alternate_setup: DataId(0),
        obj_desc: ObjDesc::default(),
    };
    let eyes = EyesStripCg {
        icon_image: DataId(0),
        icon_image_bald: DataId(0),
        obj_desc: ObjDesc::default(),
        obj_desc_bald: ObjDesc::default(),
    };
    let face = FaceStripCg {
        icon_image: DataId(0),
        obj_desc: ObjDesc::default(),
    };
    SexCg {
        name: b"Male".to_vec(),
        scaling: 100,
        setup: DataId(0),
        sound_table: DataId(0),
        icon_image: DataId(0),
        base_palette: DataId(0),
        skin_pal_set: DataId(0),
        physics_table: DataId(0),
        motion_table: DataId(0),
        combat_table: DataId(0),
        obj_desc: ObjDesc::default(),
        hair_colors: vec![DataId(1), DataId(2)],
        hair_styles: vec![hair; 5],
        eye_colors: vec![DataId(1), DataId(2), DataId(3)],
        eye_strips: vec![eyes; 3],
        nose_strips: vec![face.clone(); 2],
        mouth_strips: vec![face; 4],
        headgear: vec![style("hat"), style("helm")],
        shirts: vec![style("a"), style("b"), style("c")],
        pants: vec![style("a"), style("b")],
        footwear: vec![style("a"), style("b")],
        clothing_colors: vec![1, 2, 3, 4],
    }
}

fn heritage(
    name: &str,
    attr_credits: i32,
    skill_credits: i32,
    primary_areas: &[u32],
    templates: Vec<TemplateCg>,
) -> HeritageGroup {
    HeritageGroup {
        name: name.as_bytes().to_vec(),
        icon_image: DataId(0),
        setup_id: DataId(0x0200_0001),
        environment_setup_id: DataId(0),
        num_attribute_credits: attr_credits,
        num_skill_credits: skill_credits,
        primary_start_areas: primary_areas.to_vec(),
        secondary_start_areas: vec![],
        // §4.1: retail gives every heritage exactly this one entry.
        skills: vec![SkillCg {
            skill_num: 14,
            normal_cost: 0,
            primary_cost: 2,
        }],
        templates,
        genders: IHash {
            bucket_index: 0,
            entries: vec![(1, sex()), (2, sex())],
        },
    }
}

/// Two heritages: 1 Aluvian (330/52, seven templates) and 12 Olthoi (60/68,
/// one) — the two rows of §4 that differ.
fn chargen_data() -> CharGenData {
    // §4.2's seven, with the skill lists this fixture needs on three of them.
    let templates = vec![
        template("Adventurer", [10, 10, 10, 10, 10, 10], &[], &[]),
        template("Bow Hunter", [40, 30, 100, 100, 50, 10], &[40, 41], &[42]),
        template("Swashbuckler", [100, 40, 100, 50, 20, 20], &[42], &[43]),
        template("Life Caster", [40, 50, 10, 30, 100, 100], &[43], &[41]),
        template("War Mage", [50, 40, 10, 30, 100, 100], &[41], &[43]),
        template("Wayfarer", [30, 30, 100, 100, 60, 10], &[42], &[40]),
        template("Soldier", [100, 60, 100, 50, 10, 10], &[43], &[40]),
    ];
    // Only index 0 carries empty skill lists (§4.2) -- which is exactly what
    // makes it score 1.0 on the empty-list constants and is why §6.6.4 never
    // scores it.
    let olthoi = vec![template("Ripper", [10, 10, 10, 10, 10, 10], &[], &[])];
    CharGenData {
        did: DataId(0x0E00_0002),
        did_again: DataId(0x0E00_0002),
        start_areas: vec![
            area("Holtburg"),
            area("Shoushi"),
            area("Yaraq"),
            area("Sanamar"),
            area("OlthoiLair"),
        ],
        heritages: IHash {
            bucket_index: 0,
            entries: vec![
                (1, heritage("Aluvian", 330, 52, &[0], templates.clone())),
                (2, heritage("Gharu'ndim", 330, 52, &[2], templates.clone())),
                (3, heritage("Sho", 330, 52, &[1], templates.clone())),
                (4, heritage("Viamontian", 330, 52, &[3], templates)),
                (12, heritage("Olthoi", 60, 68, &[4], olthoi)),
            ],
        },
    }
}

fn area(name: &str) -> StartArea {
    StartArea {
        name: name.as_bytes().to_vec(),
        positions: vec![StartPosition {
            objcell_id: 1,
            origin: [0.0; 3],
            quat: [1.0, 0.0, 0.0, 0.0],
        }],
    }
}

/// §6.6.1/§6.6.1.1's two generators, scripted. `rand()` hands back the next
/// value of its queue, so every `RandInt` below is exact; running either queue
/// dry panics rather than inventing a draw, which is what makes "this roll
/// consumes no `rand()`" a testable claim.
struct Scripted {
    rand: Vec<i32>,
    dice: Vec<u32>,
    ri: usize,
    di: usize,
}

impl Scripted {
    fn new(rand: &[i32], dice: &[u32]) -> Scripted {
        Scripted {
            rand: rand.to_vec(),
            dice: dice.to_vec(),
            ri: 0,
            di: 0,
        }
    }
    /// A generator nothing is allowed to draw from.
    fn none() -> Scripted {
        Scripted::new(&[], &[])
    }
    fn drawn(&self) -> usize {
        self.ri
    }
}

impl CharGenRandom for Scripted {
    fn roll_dice(&mut self, low: u32, high: u32) -> u32 {
        let v = *self
            .dice
            .get(self.di)
            .unwrap_or_else(|| panic!("the scripted RollDice queue ran dry"));
        self.di += 1;
        assert!((low..=high).contains(&v), "{v} is outside {low}..={high}");
        v
    }
    fn rand(&mut self) -> i32 {
        let v = *self
            .rand
            .get(self.ri)
            .unwrap_or_else(|| panic!("the scripted rand() queue ran dry"));
        self.ri += 1;
        v
    }
}

/// The `rand()` value that makes `RandInt(n)` return `want` — the inverse of
/// `(rand() × n) >> 15`, so a test can say which index it wants rather than
/// which raw draw produces it.
fn rand_for(n: i32, want: i32) -> i32 {
    let v = (32768 * want + n - 1) / n;
    assert_eq!(
        (v * n) >> 15,
        want,
        "no rand() draw yields {want} out of {n}"
    );
    v
}

struct Fixture {
    cg: CharGenData,
    sk: SkillTable,
}

impl Fixture {
    fn new() -> Fixture {
        Fixture {
            cg: chargen_data(),
            sk: skill_table(),
        }
    }
    fn tables(&self) -> CharGenTables<'_> {
        CharGenTables {
            chargen: &self.cg,
            skills: &self.sk,
            clothing: None,
        }
    }
    /// A state on Aluvian, male — `RandomizeCharacter`'s first two steps and
    /// nothing else. Neither step draws: every heritage in the fixture has one
    /// primary start area, and `RandInt(1, −1)` returns 0 without a `rand()`.
    fn state(&self) -> CharGenState {
        let mut r = Scripted::none();
        let mut s = CharGenState::new(&self.tables(), &mut r);
        assert!(s.set_heritage_group(&self.tables(), 1, &mut r));
        s.set_gender(&self.tables(), 1);
        s
    }
}

/// §6.10.3's CLOTHING side for the fixture: every `style(..)` names the same
/// record, and this is that record's template hash **already walked into hash
/// order** (what [`CharGenTables::clothing`] holds), as `(key, palSet)`. Key 7
/// is in the record but NOT in the gender's `clothing_colors` `[1, 2, 3, 4]`,
/// so `StoreColorInformation` must drop it: every style offers exactly the
/// four colours, `*PaletteTemplateIDs == [1, 2, 3, 4]`. Without this map a
/// style's record "will not load" and its colour count is 0.
fn clothing_colours() -> ClothingColourTables {
    let mut m = ClothingColourTables::new();
    m.insert(
        style("any").clothing_table.0,
        vec![
            (1, 0x0F00_0001),
            (2, 0x0F00_0002),
            (7, 0x0F00_0007),
            (3, 0x0F00_0003),
            (4, 0x0F00_0004),
        ],
    );
    m
}

/// The rotation cursor is a process-global by design (§6.6.2), so the tests
/// that read it serialise and pin their own starting point.
static CURSOR_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

// ---- §6.6.5 the constructor ------------------------------------------------

#[test]
fn the_constructor_sizes_the_array_by_max_key_plus_one_and_fills_it_undef() {
    // §6.6.5: "one plus the HIGHEST key", not the entry count. Six entries,
    // top key 44 -> 45 slots, of which 39 belong to no skill at all.
    let f = Fixture::new();
    let s = CharGenState::new(&f.tables(), &mut Scripted::none());
    assert_eq!(total_num_skills(&f.sk), 45);
    assert_eq!(s.total_num_skills, 45);
    assert_eq!(s.skill_levels.len(), 45);
    assert!(
        s.skill_levels
            .iter()
            .all(|c| *c == SkillAdvancementClass::Undef),
        "the ctor calls Reset while the array is still NULL, so nothing is \
         written and every slot -- including index 0 and every key gap -- is \
         UNDEF"
    );
}

#[test]
fn a_constructed_state_has_no_heritage_and_four_zero_budgets() {
    // §6.6.2: Reset zeroes all four and passes 0 to SetHeritageGroup, whose
    // zero arm re-seeds nothing. A fresh state is not a playable character.
    let f = Fixture::new();
    let s = CharGenState::new(&f.tables(), &mut Scripted::none());
    assert_eq!(s.heritage_group, 0);
    assert_eq!(s.gender, 0);
    assert_eq!(s.total_atrb_credits, 0);
    assert_eq!(s.total_skill_credits, 0);
    assert_eq!(s.remaining_skill_credits, 0);
    // the zero arm's attribute remainder is -sum(attributes) = -60
    assert_eq!(s.remaining_atrb_credits, -60);
    assert_eq!(s.template, TEMPLATE_NONE, "-1, not 0 (Custom)");
    assert_eq!(s.start_area, START_AREA_NONE);
    assert_eq!(s.headgear_style, STYLE_NONE);
    assert_eq!(s.hair_color, STYLE_NONE);
}

// ---- §6.6.2 the re-seed ----------------------------------------------------

#[test]
fn set_heritage_group_reseeds_both_budgets_against_the_attributes_as_they_stand() {
    // §6.6.2 step 1: the attributes are NOT reset, so the remainder is the new
    // total minus whatever is already spent.
    let f = Fixture::new();
    let t = f.tables();
    let mut r = Scripted::none();
    let mut s = f.state();
    s.set_attribute(1, 100, false);
    assert_eq!(s.remaining_atrb_credits, 330 - (100 + 10 * 5));

    // Sho, with the template still -1, so step 3 has nothing to re-apply and
    // step 1's arithmetic is what the state ends on.
    assert!(s.set_heritage_group(&t, 3, &mut r));
    assert_eq!(s.total_atrb_credits, 330);
    assert_eq!(s.attribute(1), Some(100), "no attribute is written");
    assert_eq!(s.remaining_atrb_credits, 180);
}

#[test]
fn switching_to_olthoi_soldier_shows_sixty_sixty_eight_and_rerolls_the_town() {
    // The row the whole item exists for: A2.2a's state gave an Olthoi Soldier
    // 330/52 because nothing re-seeded (§6.6.2), and never re-rolled the town.
    let f = Fixture::new();
    let t = f.tables();
    let mut r = Scripted::none();
    let mut s = f.state();
    assert_eq!((s.total_atrb_credits, s.total_skill_credits), (330, 52));
    assert_eq!(s.start_area, 0, "Aluvian's own primary list");

    assert!(s.set_heritage_group(&t, 12, &mut r));
    assert_eq!(s.total_atrb_credits, 60);
    assert_eq!(s.total_skill_credits, 68);
    assert_eq!(
        s.start_area, 4,
        "step 4 re-rolls the town from the NEW heritage's list"
    );
    // and step 3 is what rescues the attribute remainder: ApplyTemplate forces
    // Custom for an Olthoi heritage and re-copies that template's six
    // attributes, so any overdraft step 1 leaves is transient here.
    assert_eq!(s.template, TEMPLATE_CUSTOM);
    assert_eq!(s.attribute(1), Some(ATTRIBUTE_FLOOR));
    assert_eq!(s.remaining_atrb_credits, 0, "60 - 6x10");
    assert!(!s.set_heritage_group(&t, 7, &mut r), "not in this record");
}

#[test]
fn the_skill_remainder_is_reset_outright_by_a_heritage_change() {
    // §6.6.2 step 2: BOTH skill fields take the record's count. The spend is
    // then re-derived by the ApplyTemplate + ConstrainAllByHeritage that
    // follow -- here the template is -1, so nothing is re-spent.
    let f = Fixture::new();
    let t = f.tables();
    let mut r = Scripted::none();
    let mut s = f.state();
    s.reset_skill_levels(&t);
    assert!(s.set_skill_level(&t, 40, SkillAdvancementClass::Trained));
    assert_eq!(s.remaining_skill_credits, 52 - 6);

    assert!(s.set_heritage_group(&t, 3, &mut r));
    assert_eq!(s.total_skill_credits, 52);
    assert_eq!(
        s.remaining_skill_credits, 46,
        "step 2 resets the remainder to the full 52 outright -- which is what \
         the ApplyTemplate between them spends against -- and step 5 then \
         re-derives it from the skill levels, which the setter never touches"
    );
    assert_eq!(s.skill_level(40), Some(SkillAdvancementClass::Trained));
}

#[test]
fn a_heritage_change_reapplies_the_profession() {
    // §6.6.2 step 3. A2.2a's state never called ApplyTemplate here, so a
    // heritage switch left the previous heritage's attributes in place.
    let f = Fixture::new();
    let t = f.tables();
    let mut r = Scripted::none();
    let mut s = f.state();
    s.set_template(6); // Soldier: 100/60/100/50/10/10 in declaration order
    s.apply_template(&t);
    assert_eq!(s.attribute(1), Some(100));

    // Sho has the same seven templates, so index 6 survives the constrain and
    // is re-applied -- the attributes are rewritten from the template, not
    // carried.
    s.set_attribute(1, 40, false);
    assert!(s.set_heritage_group(&t, 3, &mut r));
    assert_eq!(s.template, 6);
    assert_eq!(s.attribute(1), Some(100), "step 3 re-applied the template");
}

#[test]
fn constrain_drops_a_template_the_new_heritage_does_not_have() {
    // §6.6.2 step 5: Olthoi has one template, so index 6 cannot survive; and
    // ApplyTemplate has already forced Custom for heritage 12 anyway.
    let f = Fixture::new();
    let t = f.tables();
    let mut r = Scripted::none();
    let mut s = f.state();
    s.set_template(6);
    s.apply_template(&t);
    assert!(s.set_heritage_group(&t, 12, &mut r));
    assert_eq!(s.template, TEMPLATE_CUSTOM);
}

// ---- §6.6.3 ResetSkillLevels ----------------------------------------------

#[test]
fn reset_skill_levels_leaves_the_zero_cost_skills_trained() {
    // The fifth correction, and the one nobody asked for: "every skill
    // untrained" was wrong. Trained cost <= 0 comes back TRAINED.
    let f = Fixture::new();
    let t = f.tables();
    let mut s = f.state();
    s.reset_skill_levels(&t);

    let trained: Vec<u32> = (0..s.total_num_skills as u32)
        .filter(|id| s.skill_level(*id) == Some(SkillAdvancementClass::Trained))
        .collect();
    assert_eq!(
        trained, FREE_TO_TRAIN,
        "14 by the override, 44 by the table"
    );
    assert!(
        (0..s.total_num_skills as u32)
            .all(|id| s.skill_level(id) != Some(SkillAdvancementClass::Specialized)),
        "nothing is free to SPECIALISE, so nothing comes back Specialised"
    );
    // The priced-but-not-free ones are Untrained; everything the table does
    // not hold keeps the constructor's UNDEF and is never written.
    assert_eq!(s.skill_level(40), Some(SkillAdvancementClass::Untrained));
    assert_eq!(s.skill_level(0), Some(SkillAdvancementClass::Undef));
    assert_eq!(s.skill_level(20), Some(SkillAdvancementClass::Undef));
    // and they cost nothing: the remainder is the whole budget.
    assert_eq!(s.remaining_skill_credits, 52);
}

#[test]
fn reset_skill_levels_needs_a_heritage_and_an_allocated_array() {
    // §6.6.3's two guards -- which is why `Reset` itself, whose
    // SetHeritageGroup(0) runs with the heritage already zeroed, leaves the
    // array exactly as it found it.
    let f = Fixture::new();
    let t = f.tables();
    let mut r = Scripted::none();
    let mut s = f.state();
    s.reset_skill_levels(&t);
    assert_eq!(s.skill_level(14), Some(SkillAdvancementClass::Trained));

    s.reset(&t, &mut r);
    assert_eq!(s.heritage_group, 0);
    assert_eq!(
        s.skill_level(14),
        Some(SkillAdvancementClass::Trained),
        "Reset does not rewrite the skill array -- the heritage is 0 by then"
    );
}

// ---- §6.6.2 attribute credits ----------------------------------------------

#[test]
fn abs_remaining_counts_locked_attributes_at_their_value_and_others_at_ten() {
    let f = Fixture::new();
    let mut s = f.state();
    // All at the floor: 330 - (10 for k itself + 10 x 5) = 270.
    assert_eq!(s.abs_remaining_credits(1), 270);

    s.set_attribute(2, 100, false);
    // Endurance is UNLOCKED, so it counts as 10 even though it is 100:
    // 330 - (10 + 10x5) = 270 still.
    assert_eq!(s.abs_remaining_credits(1), 270);

    s.set_locked(2, true);
    // Now it counts at its value: 330 - (10 + 100 + 10x4) = 180.
    assert_eq!(s.abs_remaining_credits(1), 180);

    // For k itself the current value is used whether locked or not.
    s.set_locked(2, false);
    assert_eq!(s.abs_remaining_credits(2), 330 - (100 + 10 * 5));
}

#[test]
fn a_raise_is_refused_only_when_the_attribute_has_no_headroom_left() {
    let f = Fixture::new();
    let mut s = f.state();
    // Drive strength to its ceiling: 330 - 50 = 280.
    assert!(s.set_attribute(1, 280, false));
    assert_eq!(s.abs_remaining_credits(1), 0);
    assert!(!s.set_attribute(1, 281, false), "no headroom -> refused");
    assert_eq!(s.attribute(1), Some(280));
    // Lowering is always allowed -- the guard is on a RAISE.
    assert!(s.set_attribute(1, 270, false));
    assert_eq!(s.attribute(1), Some(270));
}

#[test]
fn balance_walks_the_rotation_and_leaves_the_cursor_where_it_stopped() {
    let _g = CURSOR_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let f = Fixture::new();
    let mut s = f.state();
    set_balance_cursor(0);
    // Spend the whole budget: 330 = 100+100+100+10+10+10 by id 1,2,3.
    s.set_attribute(1, 100, false);
    s.set_attribute(2, 100, false);
    s.set_attribute(3, 100, false);
    assert_eq!(s.remaining_atrb_credits, 0);

    // Now raise Focus by 30 with balancing on: the rotation must take 30
    // points off the others, skipping Focus itself.
    s.set_attribute(5, 40, true);
    assert_eq!(s.remaining_atrb_credits, 0, "the overdraft is spent");
    assert_eq!(s.attribute(5), Some(40));
    let sum: i32 = (1..=6).filter_map(|id| s.attribute(id)).sum();
    assert_eq!(sum, 330);
}

#[test]
fn the_rotation_cursor_is_module_static_so_the_same_edit_twice_takes_differently() {
    let _g = CURSOR_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let f = Fixture::new();

    let take_one = |start: usize| -> [i32; 6] {
        set_balance_cursor(start);
        let mut s = f.state();
        s.set_attribute(1, 100, false);
        s.set_attribute(2, 100, false);
        s.set_attribute(3, 100, false);
        s.set_attribute(5, 11, true); // one point of overdraft
        [1, 2, 3, 4, 5, 6].map(|id| s.attribute(id).unwrap())
    };
    // Starting the rotation at Strength takes from Strength; starting it at
    // Endurance takes from Endurance. Same edit, different result.
    assert_ne!(take_one(0), take_one(1));
    // And the cursor is left where it stopped, not reset by a new character.
    set_balance_cursor(3);
    let mut s = f.state();
    assert_eq!(balance_cursor(), 3, "a fresh state does not reset it");
    s.set_attribute(1, 100, false);
}

#[test]
fn balance_skips_locked_attributes_and_the_floor_and_terminates() {
    let _g = CURSOR_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let f = Fixture::new();
    let mut s = f.state();
    set_balance_cursor(0);
    s.set_attribute(2, 100, false);
    s.set_locked(2, true);
    // Everything else is at the floor and Endurance is locked, so a raise
    // that overdraws can take nothing at all -- and must still terminate.
    s.set_attribute(1, 300, true);
    assert_eq!(s.attribute(2), Some(100), "locked, so untouched");
    assert_eq!(s.attribute(3), Some(ATTRIBUTE_FLOOR));
    assert_eq!(s.attribute(1), Some(300));
}

#[test]
fn rotation_matches_the_other_two_orders_that_happen_to_agree() {
    assert_eq!(BALANCE_ROTATION, crate::sheet::ATTRIBUTE_ROW_ORDER);
    assert_eq!(BALANCE_ROTATION, ac_dat::chargen::TEMPLATE_ATTRIBUTE_IDS);
}

// ---- §6.6.3 skill credits --------------------------------------------------

#[test]
fn the_heritage_override_replaces_the_skillbase_cost_rather_than_discounting_it() {
    // §4.1: retail's one entry is {14 Arcane Lore, trained 0, specialised 2}
    // against the SkillBase's own 4 / 6. So on retail data Arcane Lore is free
    // to train for everyone and cheap to specialise.
    let f = Fixture::new();
    let t = f.tables();
    let s = f.state();
    assert_eq!(s.skill_trained_cost(&t, 14), 0);
    assert_eq!(s.skill_specialized_cost(&t, 14), 2);
    // A skill with no override falls back to the table.
    assert_eq!(s.skill_trained_cost(&t, 40), 6);
    assert_eq!(s.skill_specialized_cost(&t, 40), 10);
    // Neither has it -> -1.
    assert_eq!(s.skill_trained_cost(&t, 999), COST_UNPRICED);
    assert_eq!(s.skill_specialized_cost(&t, 999), COST_UNPRICED);
}

#[test]
fn set_skill_level_refunds_then_charges_and_writes_only_if_the_balance_holds() {
    let f = Fixture::new();
    let t = f.tables();
    let mut s = f.state();
    s.reset_skill_levels(&t);
    assert_eq!(s.remaining_skill_credits, 52);

    assert!(s.set_skill_level(&t, 40, SkillAdvancementClass::Trained));
    assert_eq!(s.remaining_skill_credits, 52 - 6);

    // Trained -> Specialized refunds 6 and charges 10: a net 4.
    assert!(s.set_skill_level(&t, 40, SkillAdvancementClass::Specialized));
    assert_eq!(s.remaining_skill_credits, 52 - 10);

    // And back down refunds the whole specialise cost.
    assert!(s.set_skill_level(&t, 40, SkillAdvancementClass::Untrained));
    assert_eq!(s.remaining_skill_credits, 52);

    // Out-of-range class and out-of-range skill are both refused; so is an id
    // inside the range that no skill owns -- by the pricers, not the range
    // check (§6.6.5).
    assert!(!s.set_skill_level(&t, 40, SkillAdvancementClass::Undef));
    assert!(!s.set_skill_level(&t, 999, SkillAdvancementClass::Trained));
    assert!(!s.set_skill_level(&t, 20, SkillAdvancementClass::Trained));
    assert_eq!(s.skill_level(20), Some(SkillAdvancementClass::Undef));
}

#[test]
fn a_purchase_that_would_overdraw_is_refused_outright() {
    let f = Fixture::new();
    let t = f.tables();
    let mut s = f.state();
    s.reset_skill_levels(&t);
    s.total_skill_credits = 8;
    s.update_remaining_skill_credits(&t);
    assert_eq!(s.remaining_skill_credits, 8);
    assert!(s.set_skill_level(&t, 41, SkillAdvancementClass::Trained)); // 4
    assert_eq!(s.remaining_skill_credits, 4);
    assert!(
        !s.set_skill_level(&t, 43, SkillAdvancementClass::Trained),
        "8 would leave -4"
    );
    assert_eq!(s.skill_level(43), Some(SkillAdvancementClass::Untrained));
    assert_eq!(s.remaining_skill_credits, 4, "a refusal changes nothing");
}

#[test]
fn update_remaining_recomputes_from_scratch() {
    let f = Fixture::new();
    let t = f.tables();
    let mut s = f.state();
    s.reset_skill_levels(&t);
    s.skill_levels[40] = SkillAdvancementClass::Specialized; // 10
    s.skill_levels[41] = SkillAdvancementClass::Trained; // 4
    s.skill_levels[14] = SkillAdvancementClass::Trained; // 0, overridden
    s.remaining_skill_credits = 12345;
    s.update_remaining_skill_credits(&t);
    assert_eq!(s.remaining_skill_credits, 52 - 14);
}

// ---- §6.6.4 templates ------------------------------------------------------

#[test]
fn apply_template_writes_attributes_by_id_trains_the_normal_list_and_specialises_the_primary() {
    let f = Fixture::new();
    let t = f.tables();
    let mut s = f.state();
    s.set_locked(3, true);
    s.set_template(1); // Bow Hunter
    s.apply_template(&t);

    // Locks cleared.
    assert!((1..=6).all(|id| !s.is_locked(id)));
    // §4.2 Bow Hunter is S40 E30 C100 Q100 F50 Sf10 in DECLARATION order, so
    // by id: 1->40, 2->30, 4->100, 3->100, 5->50, 6->10.
    assert_eq!(s.attribute(1), Some(40));
    assert_eq!(s.attribute(2), Some(30));
    assert_eq!(s.attribute(4), Some(100));
    assert_eq!(s.attribute(3), Some(100));
    assert_eq!(s.attribute(5), Some(50));
    assert_eq!(s.attribute(6), Some(10));
    assert_eq!(s.remaining_atrb_credits, 0, "the seven templates spend 330");

    assert_eq!(s.skill_level(40), Some(SkillAdvancementClass::Trained));
    assert_eq!(s.skill_level(41), Some(SkillAdvancementClass::Trained));
    assert_eq!(s.skill_level(42), Some(SkillAdvancementClass::Specialized));
    assert_eq!(s.skill_level(43), Some(SkillAdvancementClass::Untrained));
    // and the ResetSkillLevels inside it leaves the free two Trained.
    for id in FREE_TO_TRAIN {
        assert_eq!(s.skill_level(id), Some(SkillAdvancementClass::Trained));
    }
    // 6 + 4 trained, 4 specialised; the free two cost nothing.
    assert_eq!(s.remaining_skill_credits, 52 - 6 - 4 - 4);
}

#[test]
fn apply_template_resets_the_previous_pick_rather_than_adding_to_it() {
    let f = Fixture::new();
    let t = f.tables();
    let mut s = f.state();
    s.set_template(1);
    s.apply_template(&t);
    s.set_template(2); // Swashbuckler: trains 42, specialises 43
    s.apply_template(&t);
    assert_eq!(s.skill_level(40), Some(SkillAdvancementClass::Untrained));
    assert_eq!(s.skill_level(41), Some(SkillAdvancementClass::Untrained));
    assert_eq!(s.skill_level(42), Some(SkillAdvancementClass::Trained));
    assert_eq!(s.skill_level(43), Some(SkillAdvancementClass::Specialized));
    assert_eq!(s.remaining_skill_credits, 52 - 2 - 12);
}

#[test]
fn apply_template_guards_the_normal_list_too() {
    // The fourth correction (§6.6.4): the normal list goes through
    // SetSkillLevel, so it inherits the balance<0 refusal. A2.2a's state
    // trained it unconditionally and could write a negative remainder.
    let f = Fixture::new();
    let t = f.tables();
    let mut s = f.state();
    s.set_template(1); // trains 40 (6) and 41 (4), specialises 42 (4)
    s.total_skill_credits = 8; // room for 40 but not for 41
    s.apply_template(&t);
    assert_eq!(s.skill_level(40), Some(SkillAdvancementClass::Trained));
    assert_eq!(
        s.skill_level(41),
        Some(SkillAdvancementClass::Untrained),
        "the second normal skill is REFUSED, not charged"
    );
    assert!(
        s.remaining_skill_credits >= 0,
        "nothing in ApplyTemplate can drive the remainder negative"
    );
}

#[test]
fn apply_template_forces_custom_for_the_two_olthoi_heritages() {
    let f = Fixture::new();
    let t = f.tables();
    let mut r = Scripted::none();
    let mut s = f.state();
    s.set_heritage_group(&t, 12, &mut r);
    s.set_template(4);
    s.apply_template(&t);
    assert_eq!(s.template, TEMPLATE_CUSTOM);
}

#[test]
fn apply_template_only_clears_the_locks_without_a_gender_or_a_template() {
    // §6.6.1's order depends on this: RandomizeCharacter sets the heritage
    // while the gender is still 0, so the ApplyTemplate inside
    // SetHeritageGroup must not touch attributes or skills.
    let f = Fixture::new();
    let t = f.tables();
    let mut r = Scripted::none();
    let mut s = CharGenState::new(&f.tables(), &mut r);
    assert!(s.set_heritage_group(&t, 1, &mut r));
    assert_eq!(s.gender, 0);
    assert_eq!(s.attribute(1), Some(ATTRIBUTE_FLOOR));
    assert!(s
        .skill_levels
        .iter()
        .all(|c| *c == SkillAdvancementClass::Undef));

    // and with a gender but template -1 it is still only the locks.
    s.set_gender(&t, 1);
    s.set_locked(2, true);
    s.apply_template(&t);
    assert!(!s.is_locked(2));
    assert!(s
        .skill_levels
        .iter()
        .all(|c| *c == SkillAdvancementClass::Undef));
}

#[test]
fn fit_scores_the_three_thirds_and_index_zero_is_never_scored() {
    let f = Fixture::new();
    let t = f.tables();
    let mut s = f.state();
    s.set_template(1);
    s.apply_template(&t);
    // An exact Bow Hunter scores 1.0: every attribute matches (so the first
    // third is 1^2.5/3), both normal skills are trained (1^3/3) and the one
    // primary skill is specialised (2/2 ^3.5 /3).
    let score = s.fit_template_to_character(&t);
    assert!((score - 1.0).abs() < 1e-9, "{score}");
    assert_eq!(s.template, 1);

    // Index 0 has empty lists and a zero attribute sum only in the sense that
    // §4.2 gives it the floor everywhere -- it is never scored regardless.
    let adventurer = &f.cg.heritages.get(1).unwrap().templates[0];
    let unscored = s.template_score(adventurer);
    assert!(
        unscored > 0.0,
        "it would score {unscored} if anything scored it"
    );
}

#[test]
fn fit_falls_to_custom_below_the_cutoff() {
    let f = Fixture::new();
    let t = f.tables();
    let mut s = f.state();
    // Six floors and no skills: every template's attribute third is tiny and
    // both skill thirds are 0, so nothing reaches 0.75.
    s.reset_skill_levels(&t);
    let score = s.fit_template_to_character(&t);
    assert!(score < FIT_CUTOFF, "{score}");
    assert_eq!(s.template, TEMPLATE_CUSTOM);
}

#[test]
fn the_three_empty_list_constants_sum_to_one() {
    // 0.25 + 0.30 + 0.45 = 1.0 -- a template with nothing to compare scores a
    // perfect fit, which is why index 0 (the only such row) is excluded.
    assert!((FIT_ATTR_EMPTY + FIT_TRAINED_EMPTY + FIT_PRIMARY_EMPTY - 1.0).abs() < 1e-12);
}

#[test]
fn the_primary_term_counts_two_for_specialised_and_one_for_trained() {
    let f = Fixture::new();
    let t = f.tables();
    let mut s = f.state();
    s.reset_skill_levels(&t);
    let bow = f.cg.heritages.get(1).unwrap().templates[1].clone();

    // 42 trained: score 1 of 2 -> (0.5)^3.5 / 3.
    s.set_skill_level(&t, 42, SkillAdvancementClass::Trained);
    let trained_only = s.template_score(&bow);
    // 42 specialised: score 2 of 2 -> 1/3.
    s.set_skill_level(&t, 42, SkillAdvancementClass::Specialized);
    let specialised = s.template_score(&bow);
    let delta = specialised - trained_only;
    let expected = (1.0f64 / 3.0) - 0.5f64.powf(FIT_PRIMARY_EXP) / 3.0;
    assert!((delta - expected).abs() < 1e-12, "{delta} vs {expected}");
}

#[test]
fn the_trained_term_counts_trained_or_better() {
    let f = Fixture::new();
    let t = f.tables();
    let mut s = f.state();
    s.reset_skill_levels(&t);
    let bow = f.cg.heritages.get(1).unwrap().templates[1].clone();
    s.set_skill_level(&t, 40, SkillAdvancementClass::Trained);
    s.set_skill_level(&t, 41, SkillAdvancementClass::Trained);
    let both_trained = s.template_score(&bow);
    s.set_skill_level(&t, 41, SkillAdvancementClass::Specialized);
    let one_specialised = s.template_score(&bow);
    assert!(
        (both_trained - one_specialised).abs() < 1e-12,
        "specialised counts the same as trained in the SECOND third"
    );
}

#[test]
fn health_is_half_endurance_stamina_is_endurance_mana_is_self() {
    let f = Fixture::new();
    let mut s = f.state();
    s.set_attribute(2, 61, false);
    s.set_attribute(6, 40, false);
    assert_eq!(s.health(), 30, "61/2 truncates");
    assert_eq!(s.stamina(), 61);
    assert_eq!(s.mana(), 40);
}

// ---- §6.6.1.1 the two generators -------------------------------------------

#[test]
fn rand_int_is_zero_based_and_divides_by_32768() {
    // (rand() x n) >> 15, so the whole 0..32767 range maps onto 0..n-1.
    let mut r = Scripted::new(&[0, 16383, 16384, 32767], &[]);
    assert_eq!(r.rand_int(2), 0);
    assert_eq!(r.rand_int(2), 0, "16383*2 = 32766, still under 32768");
    assert_eq!(r.rand_int(2), 1);
    assert_eq!(r.rand_int(2), 1, "the top draw never overruns");
}

#[test]
fn rand_int_with_an_exclusion_answers_zero_for_a_single_element_list() {
    // The n <= 1 arm returns 0 WITHOUT drawing -- which is what makes an
    // Olthoi heritage, with one or two of everything, roll deterministically.
    let mut r = Scripted::none();
    assert_eq!(r.rand_int_excl(1, 0), 0);
    assert_eq!(r.rand_int_excl(0, 7), 0);
    assert_eq!(r.drawn(), 0, "neither call touched rand()");
}

#[test]
fn rand_int_with_an_exclusion_redraws_until_it_differs() {
    // Two draws land on the excluded value and are discarded; the third is
    // the answer. A page's Random therefore always changes what it rolls.
    let want_1 = rand_for(3, 1);
    let want_2 = rand_for(3, 2);
    let mut r = Scripted::new(&[want_1, want_1, want_2], &[]);
    assert_eq!(r.rand_int_excl(3, 1), 2);
    assert_eq!(r.drawn(), 3);
}

#[test]
fn a_shade_divides_by_32767_not_32768() {
    let mut r = Scripted::new(&[0, 32767], &[]);
    assert_eq!(r.rand_real(), 0.0);
    assert_eq!(r.rand_real(), 1.0, "the top draw is exactly 1.0");
}

// ---- §6.6.1.1 the sub-rolls ------------------------------------------------

#[test]
fn the_headgear_pool_is_one_larger_than_the_list_and_minus_one_is_bare() {
    // §6.6.1.1's headgear arm: RandInt(count + 1) - 1, so with two hats the
    // pool is {-1, 0, 1} and -1 (bare-headed) is a legal outcome.
    let f = Fixture::new();
    let clothing = clothing_colours();
    let t = CharGenTables {
        clothing: Some(&clothing),
        ..f.tables()
    };
    let mut s = f.state();
    // Bare-headed: §6.10.3 step 2 -- `style == -1` leaves the colour count 0 and
    // touches no colour -- and §6.6.1.1 draws the headgear colour only "if the
    // count is non-zero". So this roll is TWO draws, style and shade, and the
    // colour stays at Reset's -1.
    let mut r = Scripted::new(&[rand_for(3, 0), 0], &[]);
    s.randomize_headgear(&t, &mut r, false);
    assert_eq!(s.headgear_style, -1, "index 0 of the +1 pool is bare");
    assert_eq!(s.headgear_colors.count, 0, "no hat, no colours");
    assert_eq!(s.headgear_color, -1, "no colour is drawn for a count of 0");
    assert_eq!(s.headgear_shade, 0.0);
    assert_eq!(
        r.drawn(),
        2,
        "style and shade -- the colour draw is skipped"
    );

    // and the top of the pool is the last real hat, never one past it.
    let mut r = Scripted::new(&[rand_for(3, 2), rand_for(4, 3), 32767], &[]);
    s.randomize_headgear(&t, &mut r, false);
    assert_eq!(s.headgear_style, 1);
    assert_eq!(s.headgear_color, 3);
    assert_eq!(s.headgear_shade, 1.0);
}

#[test]
fn the_headgear_argument_is_what_excludes_the_current_hat() {
    // RandomizeCharacter passes 0 (no exclusion), RandomizeClothing passes 1.
    let f = Fixture::new();
    let clothing = clothing_colours();
    let t = CharGenTables {
        clothing: Some(&clothing),
        ..f.tables()
    };
    let mut s = f.state();
    s.set_headgear_style(&t, 1);
    assert_eq!(s.headgear_colors.count, 4, "§6.10.3: the style's own list");
    s.headgear_color = 0;

    // arg 0: the current hat may come back.
    let mut r = Scripted::new(&[rand_for(3, 2), rand_for(4, 1), 0], &[]);
    s.randomize_headgear(&t, &mut r, false);
    assert_eq!(s.headgear_style, 1, "unchanged, and no redraw happened");
    assert_eq!(r.drawn(), 3, "style, colour, shade -- nothing rejected");

    assert_eq!(s.headgear_color, 1);

    // arg 1: the exclusion is style + 1, so the same draw is discarded. The
    // redraw lands on a real hat (pool index 1 -> style 0) so that its colour
    // count is non-zero and the colour IS drawn -- a redraw onto bare-headed
    // would draw no colour at all (§6.6.1.1 "if the count is non-zero";
    // §6.10.3 step 2).
    let mut r = Scripted::new(
        &[
            rand_for(3, 2), // the current hat: rejected
            rand_for(3, 1),
            rand_for(4, 1), // the current colour: rejected
            rand_for(4, 2),
            0,
        ],
        &[],
    );
    s.randomize_headgear(&t, &mut r, true);
    assert_eq!(s.headgear_style, 0);
    assert_eq!(
        s.headgear_color, 2,
        "the colour excludes the current one too"
    );
    assert_eq!(
        r.drawn(),
        5,
        "one style draw and one colour draw were rejected"
    );
}

#[test]
fn the_three_clothing_randomisers_are_one_shape() {
    // SetXStyle(RandInt(count, xStyle)), then the colour with the current
    // colour excluded, then the shade -- three draws each, over three
    // DIFFERENT list counts (3 shirts, 2 trousers, 2 footwear, 4 colours).
    // The colour count is `numXColors` as the style setter just built it from
    // the style's CLOTHING record (§6.10.3) -- 4 for every fixture style.
    let f = Fixture::new();
    let clothing = clothing_colours();
    let t = CharGenTables {
        clothing: Some(&clothing),
        ..f.tables()
    };
    let mut s = f.state();
    let mut r = Scripted::new(
        &[
            rand_for(3, 2),
            rand_for(4, 1),
            0, // shirt
            rand_for(2, 1),
            rand_for(4, 2),
            32767, // trousers
            rand_for(2, 0),
            rand_for(4, 3),
            0, // footwear
        ],
        &[],
    );
    s.randomize_shirt(&t, &mut r);
    s.randomize_trousers(&t, &mut r);
    s.randomize_footwear(&t, &mut r);
    assert_eq!((s.shirt_style, s.shirt_color, s.shirt_shade), (2, 1, 0.0));
    assert_eq!(
        (s.trousers_style, s.trousers_color, s.trousers_shade),
        (1, 2, 1.0)
    );
    assert_eq!(
        (s.footwear_style, s.footwear_color, s.footwear_shade),
        (0, 3, 0.0)
    );
    assert_eq!(r.drawn(), 9);
}

#[test]
fn the_template_roll_never_lands_on_index_zero() {
    // RandInt(count - 1, template_ - 1) + 1 over seven templates: the pool is
    // 1..6, and Custom (0) is unreachable.
    let f = Fixture::new();
    let t = f.tables();
    let mut s = f.state();
    for want in 0..6 {
        s.set_template(TEMPLATE_NONE);
        let mut r = Scripted::new(&[rand_for(6, want)], &[]);
        s.randomize_template(&t, &mut r);
        assert_eq!(s.template, want + 1);
        assert_ne!(s.template, TEMPLATE_CUSTOM);
    }
}

#[test]
fn the_template_roll_excludes_the_current_template_and_skips_a_single_pool() {
    let f = Fixture::new();
    let t = f.tables();
    let mut s = f.state();
    s.set_template(3);
    // template_ - 1 = 2 is excluded, so the first draw is discarded.
    let mut r = Scripted::new(&[rand_for(6, 2), rand_for(6, 4)], &[]);
    s.randomize_template(&t, &mut r);
    assert_eq!(s.template, 5);
    assert_eq!(r.drawn(), 2);

    // Olthoi: one template, so the count arm never runs -- 1 is written and
    // ApplyTemplate forces it back to 0.
    let mut r = Scripted::none();
    assert!(s.set_heritage_group(&t, 12, &mut r));
    s.randomize_template(&t, &mut r);
    assert_eq!(s.template, TEMPLATE_CUSTOM);
    assert_eq!(r.drawn(), 0);
}

#[test]
fn the_start_area_roll_excludes_nothing() {
    // RandInt(count, -1): -1 is out of 0..count-1, so no draw is ever
    // rejected -- the one sub-roll that may return what it already had.
    let f = Fixture::new();
    let mut cg = chargen_data();
    // give Aluvian two primary areas so the roll is observable
    cg.heritages.entries[0].1.primary_start_areas = vec![2, 3];
    let sk = skill_table();
    let t = CharGenTables {
        chargen: &cg,
        skills: &sk,
        clothing: None,
    };
    let mut r = Scripted::new(&[rand_for(2, 1)], &[]);
    let mut s = CharGenState::new(&t, &mut r);
    s.heritage_group = 1;
    s.start_area = 3;
    s.randomize_start_area(&t, &mut r);
    assert_eq!(s.start_area, 3, "the same value, kept -- nothing excluded");
    assert_eq!(r.drawn(), 1);
    let _ = f;
}

#[test]
fn a_start_area_outside_the_records_list_leaves_minus_one() {
    let mut cg = chargen_data();
    cg.heritages.entries[0].1.primary_start_areas = vec![99];
    let sk = skill_table();
    let t = CharGenTables {
        chargen: &cg,
        skills: &sk,
        clothing: None,
    };
    let mut r = Scripted::none();
    let mut s = CharGenState::new(&t, &mut r);
    assert!(s.set_heritage_group(&t, 1, &mut r));
    assert_eq!(s.start_area, START_AREA_NONE);
}

#[test]
fn the_appearance_rolls_take_each_list_count_and_exclude_the_current_value() {
    // Order and counts both matter: 3 eye strips, 2 nose, 4 mouth, two
    // shades, 2 hair colours, 3 eye colours, 5 hair styles.
    let f = Fixture::new();
    let t = f.tables();
    let mut s = f.state();
    let mut r = Scripted::new(
        &[
            rand_for(3, 2),
            rand_for(2, 1),
            rand_for(4, 3),
            0,
            32767,
            rand_for(2, 1),
            rand_for(3, 2),
            rand_for(5, 4),
        ],
        &[],
    );
    s.randomize_appearance(&t, &mut r);
    assert_eq!((s.eyes_strip, s.nose_strip, s.mouth_strip), (2, 1, 3));
    assert_eq!((s.skin_shade, s.hair_shade), (0.0, 1.0));
    assert_eq!((s.hair_color, s.eye_color, s.hair_style), (1, 2, 4));
    assert_eq!(r.drawn(), 8, "eight draws, in that order");
}

// ---- §6.6.1 RandomizeCharacter ---------------------------------------------

#[test]
fn only_the_four_original_heritages_are_ever_rolled() {
    let f = Fixture::new();
    let t = f.tables();
    let mut s = f.state();
    // RollDice(1, 3) without the expansion -- the Scripted generator asserts
    // the bound, so a 4 here would panic.
    let mut r = Scripted::new(&vec![0; 64], &[3, 1]);
    s.randomize_character(&t, false, &mut r);
    assert_eq!(s.heritage_group, 3);
    assert_eq!(s.gender, 1);

    let mut r = Scripted::new(&vec![0; 64], &[4, 2]);
    s.randomize_character(&t, true, &mut r);
    assert_eq!(s.heritage_group, 4, "Viamontian only with the expansion");
    assert_eq!(s.gender, 2);
}

#[test]
fn randomize_character_sets_the_heritage_while_the_gender_is_still_zero() {
    // §6.6.1's first consequence: the ApplyTemplate inside SetHeritageGroup
    // cannot apply anything, so the template is applied for real only by
    // RandomizeTemplate -- after which the six free-to-train skills are
    // Trained and a real template is in place.
    let f = Fixture::new();
    let t = f.tables();
    let mut s = f.state();
    let mut r = Scripted::new(&vec![0; 64], &[1, 1]);
    s.randomize_character(&t, false, &mut r);
    assert_eq!(s.heritage_group, 1);
    assert_eq!(s.gender, 1);
    assert!(s.template >= 1, "never Custom: {}", s.template);
    for id in FREE_TO_TRAIN {
        assert_eq!(s.skill_level(id), Some(SkillAdvancementClass::Trained));
    }
    assert_eq!(s.start_area, 0, "rolled from Aluvian's own list");
    assert!(s.remaining_skill_credits >= 0);
}

#[test]
fn randomize_resets_before_it_rolls_so_nothing_survives_a_reroll() {
    let f = Fixture::new();
    let t = f.tables();
    let mut s = f.state();
    s.name.push_str("Kept");
    s.set_attribute(1, 200, false);
    let mut r = Scripted::new(&vec![0; 64], &[1, 1]);
    s.randomize_character(&t, false, &mut r);
    assert_eq!(s.name, "", "Reset empties the name through the zero arm");
    assert_ne!(s.attribute(1), Some(200));
}

// ---- §6.6.1.1 RandomizeSkills ----------------------------------------------

#[test]
fn randomize_skills_spends_the_budget_and_never_overdraws() {
    let f = Fixture::new();
    let t = f.tables();
    let mut s = f.state();
    s.set_template(1);
    s.apply_template(&t);
    // 200 draws' worth of raw values; the greedy pass finishes the job.
    let mut r = Scripted::new(&vec![12345; 256], &[]);
    s.randomize_skills(&t, &mut r);
    assert!(
        s.remaining_skill_credits >= 0,
        "every write goes through SetSkillLevel's refusal"
    );
    // The greedy ascending pass spends what the draws left: with 52 credits
    // and five priced skills, nothing affordable may remain untrained.
    let cheapest = [40u32, 41, 42, 43]
        .iter()
        .filter(|id| s.skill_level(**id) == Some(SkillAdvancementClass::Untrained))
        .map(|id| s.skill_trained_cost(&t, *id))
        .min();
    if let Some(c) = cheapest {
        assert!(
            c > s.remaining_skill_credits,
            "the greedy pass left {c} affordable with {} in hand",
            s.remaining_skill_credits
        );
    }
}

// ---- §6.13 the create payload ----------------------------------------------

#[test]
fn the_payload_translates_the_four_clothing_colours_to_palette_template_ids() {
    // §6.13 step 1: the state holds an INDEX per slot; the payload gets
    // `<slot>PaletteTemplateIDs[index]`. The fixture's list is [1, 2, 3, 4]
    // (`chargen.md` row 22: palette-template ids, not DIDs), so an index of 2
    // must ship as 3 and not as 2.
    //
    // §6.10.3 (A·R336): the per-slot arrays are built by the four style
    // setters -- the style's CLOTHING template hash, filtered by
    // `mClothingColorsList`, in hash order -- so each slot needs a style whose
    // record loads. The fixture's record also holds key 7, which the gender's
    // list does not, and which must therefore never be shipped.
    let f = Fixture::new();
    let clothing = clothing_colours();
    let t = CharGenTables {
        clothing: Some(&clothing),
        ..f.tables()
    };
    let mut s = f.state();
    s.set_headgear_style(&t, 0);
    s.set_shirt_style(&t, 0);
    s.set_trousers_style(&t, 0);
    s.set_footwear_style(&t, 0);
    assert_eq!(s.shirt_colors.templates, vec![1, 2, 3, 4]);
    s.headgear_color = 0;
    s.shirt_color = 1;
    s.trousers_color = 2;
    s.footwear_color = 3;
    let g = get_char_gen_result(&s, &t, 1);
    assert_eq!(
        (
            g.headgear_color,
            g.shirt_color,
            g.trousers_color,
            g.footwear_color
        ),
        (1, 2, 3, 4)
    );
    // …and the guard: an index past the count ships 0, not the index — which
    // would otherwise reach the server as a palette-template id.
    let mut s = f.state();
    s.set_shirt_style(&t, 0);
    s.set_footwear_style(&t, 0);
    s.shirt_color = 99;
    s.footwear_color = -1;
    let g = get_char_gen_result(&s, &t, 1);
    assert_eq!((g.shirt_color, g.footwear_color), (0, 0));
    // …and §6.10.3's "a style of −1 (count 0) always sends colour 0": the
    // headgear and trousers were never given a style on this state.
    s.trousers_color = 2;
    let g = get_char_gen_result(&s, &t, 1);
    assert_eq!((g.headgear_color, g.trousers_color), (0, 0));
}

#[test]
fn the_payload_ships_the_whole_skill_array_gaps_and_all() {
    // §6.13 step 2 / §6.6.5: `totalNumSkills` entries, NOT the table's entry
    // count, with every id no skill owns left Undef. The fixture is 45 over
    // six entries; retail is 55 over 38.
    let f = Fixture::new();
    let mut s = f.state();
    s.reset_skill_levels(&f.tables());
    let g = get_char_gen_result(&s, &f.tables(), 1);
    assert_eq!(
        g.skill_advancement_classes.len(),
        s.total_num_skills as usize
    );
    assert_eq!(g.skill_advancement_classes.len(), 45);
    // The two zero-trained-cost skills come back Trained (§6.6.3), and they
    // are ON the wire — a client that shipped only the ids it knows would drop
    // them and change the character.
    assert_eq!(g.skill_advancement_classes[14], 2);
    assert_eq!(g.skill_advancement_classes[44], 2);
    // …and the gaps are Undef, not Untrained.
    assert_eq!(g.skill_advancement_classes[0], 0);
    assert_eq!(g.skill_advancement_classes[1], 0);
}

#[test]
fn the_payload_crosses_coordination_and_quickness_the_way_cg_pack_does() {
    // `CG_Pack`'s order is the ON-SCREEN order (§6.8): Strength, Endurance,
    // **Coordination (id 4), Quickness (id 3)**, Focus, Self. Reading the six
    // by position out of an id-indexed array swaps the middle pair, and the
    // checksum would still balance — so only distinct values catch it.
    let f = Fixture::new();
    let mut s = f.state();
    for (id, v) in [(1, 11), (2, 22), (3, 33), (4, 44), (5, 55), (6, 66)] {
        assert!(s.set_attribute(id, v, false));
    }
    let g = get_char_gen_result(&s, &f.tables(), 1);
    assert_eq!(g.strength, 11);
    assert_eq!(g.endurance, 22);
    assert_eq!(g.coordination, 44, "coordination is ATTRIBUTE 4");
    assert_eq!(g.quickness, 33, "quickness is ATTRIBUTE 3");
    assert_eq!(g.focus, 55);
    assert_eq!(g.self_, 66);
}

#[test]
fn the_admin_flags_are_zero_on_an_ordinary_create() {
    // §6.13: `isAdmin`/`isEnvoy` are written only on the admin branches, and
    // there is no path that sets the envoy flag on its own.
    let f = Fixture::new();
    let g = get_char_gen_result(&f.state(), &f.tables(), 1);
    assert_eq!((g.is_admin, g.is_envoy), (0, 0));
}

#[test]
fn the_payload_round_trips_through_cg_pack_with_its_checksum() {
    // The two halves meeting: what §6.13 builds, §3.22.2 packs, and the
    // 19-term checksum reproduces on the way back.
    use ac_proto::wire::{Reader, Writer};
    let f = Fixture::new();
    let mut s = f.state();
    s.name = "Testcharacter".to_string();
    s.slot = 4;
    let g = get_char_gen_result(&s, &f.tables(), 1);
    let mut w = Writer::new();
    g.pack(&mut w);
    let bytes = w.into_inner();
    assert_eq!(bytes.len(), g.pack_size());
    let mut r = Reader::new(&bytes);
    let (back, version, checksum) =
        ac_proto::chargen::CharGenResult::unpack(&mut r).expect("unpacks");
    r.finish().expect("exact consumption");
    assert_eq!(version, 1);
    assert_eq!(back, g);
    assert_eq!(checksum, g.checksum());
}

// ---- §6.4 the two refusals and the trim ------------------------------------

#[test]
fn do_finish_trims_brackets_and_spaces_from_both_ends() {
    // §6.4 step 1: the characters `[`, `]` and space, from BOTH ends — a set,
    // not a `trim()`, which is why an admin decoration comes off in one pass.
    assert_eq!(trim_name("  Bob  "), "Bob");
    assert_eq!(trim_name("[Bob]"), "Bob");
    assert_eq!(trim_name("[ Bob ]"), "Bob");
    assert_eq!(trim_name("Bob"), "Bob");
    // The inside is untouched: only the ends are trimmed.
    assert_eq!(trim_name("[Bo b]"), "Bo b");
    assert_eq!(trim_name("Bo[b"), "Bo[b");
}

#[test]
fn a_one_character_name_is_refused_after_the_trim_not_before() {
    // §6.4 step 2's two refusals, and the order matters: the length is the
    // TRIMMED one, so `[a]` is a three-character entry that refuses.
    assert!(name_is_refused(false, "Bob"), "never entered");
    assert!(name_is_refused(true, &trim_name("[a]")), "trims to one");
    assert!(name_is_refused(true, &trim_name("   ")), "trims to nothing");
    assert!(!name_is_refused(true, &trim_name("[Bo]")));
    assert!(!name_is_refused(true, "Bob"));
}

//! The XP block (`character.md` §3.6) and §3.5's skill-rank dispatch.

use ac_dat::charsheet::ExperienceTable;
use ac_object::store::PropertyStore;

/// §3.6: at this level the XP-to-level line is replaced by the string-table entry
/// `..._XPToLevelMeterInfinity` instead of a number, for an account without Throne
/// of Destiny.
pub const XP_METER_INFINITY_LEVEL: i32 = 126;
/// §3.6: the luminance line is drawn only at or above this level.
pub const LUMINANCE_LEVEL_GATE: i32 = 200;

/// `PropertyInt64` **1** `TotalExperience`.
pub const TOTAL_EXPERIENCE: u32 = 1;
/// `PropertyInt64` **2** `AvailableExperience` — the raise footers' wallet (9.2),
/// **not** read by the XP block.
pub const AVAILABLE_EXPERIENCE: u32 = 2;
/// `PropertyInt64` **6** `AvailableLuminance`.
pub const AVAILABLE_LUMINANCE: u32 = 6;
/// `PropertyInt64` **7** `MaximumLuminance`.
pub const MAXIMUM_LUMINANCE: u32 = 7;
/// `PropertyInt` **24** `AvailableSkillCredits`.
pub const AVAILABLE_SKILL_CREDITS: u32 = 24;
/// `PropertyInt` **25** `Level`.
pub const LEVEL: u32 = 25;
/// `PropertyInt` **379** — the health-only term of §3.3's maximum.
pub const MAX_HEALTH_BONUS: u32 = 379;
/// `PropertyInt` **390** `Enlightenment` (11.6096 only, §3.3.2 / §3.8, A·R153):
/// `2 ×` it joins Maximum Health's sum and `1 ×` it a non-Untrained skill's,
/// each when positive, before the enchantment pass — so vitae scales it.
pub const ENLIGHTENMENT: u32 = 390;

/// `ExperienceSystem::SkillLevelFromExperience` (§3.5): only `Trained` and
/// `Specialized` have a curve at all; every other advancement class is rank 0
/// whatever the XP says.
pub fn skill_rank(xp: &ExperienceTable, sac: u32, xp_spent: u32) -> u32 {
    match sac {
        2 => xp.trained_rank(xp_spent),
        3 => xp.specialized_rank(xp_spent),
        _ => 0,
    }
}

/// The header's XP block — `gmStatManagementUI::UpdateExperience` (§3.6).
///
/// `Level` and `TotalExperience` are two views of one number, joined by
/// `XP_TABLE.level`; the client reads both and does not recompute one from the
/// other, so [`XpBlock::level`] is what the server said and
/// [`XpBlock::level_from_experience`] is what the curve says. They agree on every
/// character in the retail corpus, which is one of the parity check's gates.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct XpBlock {
    pub total: i64,
    /// What the header prints. Without Throne of Destiny a total whose **high
    /// dword is non-zero is clamped to `0xFFFFFFFF`** before display (§3.6).
    pub displayed_total: u64,
    /// `None` when the property is absent, which the header renders as `???`.
    pub level: Option<i32>,
    /// The curve's own reading of `total`.
    pub level_from_experience: u32,
    /// `XP_TABLE.level[level + 1] - total`. `None` past the curve's end, and
    /// `None` when [`XpBlock::unbounded`] has replaced the line with a string.
    pub xp_to_next: Option<u64>,
    /// §3.6's first Throne-of-Destiny gate: at level 126 without ToD the
    /// XP-to-level line is `..._XPToLevelMeterInfinity`, not a number.
    pub unbounded: bool,
    /// The meter fraction, `0.0` when there is no band to divide by (§4.7 — the
    /// client sets 0.0 rather than dividing by zero).
    pub meter: f32,
    /// `(available, maximum)`, and **only** when level >= 200 with a non-zero
    /// maximum; otherwise the label and the value are both cleared (§3.6).
    pub luminance: Option<(i64, i64)>,
}

impl XpBlock {
    /// Read the block out of a property store. `throne_of_destiny` is an account
    /// flag, not a quality: it gates the two display rules and nothing else.
    pub fn read(props: &PropertyStore, xp: &ExperienceTable, throne_of_destiny: bool) -> XpBlock {
        let total = props.int64s.get(&TOTAL_EXPERIENCE).copied().unwrap_or(0);
        let level = props.ints.get(&LEVEL).copied();

        let displayed_total = match u64::try_from(total) {
            Ok(t) if throne_of_destiny || t >> 32 == 0 => t,
            Ok(_) => u64::from(u32::MAX),
            Err(_) => 0,
        };
        let unbounded = !throne_of_destiny && level == Some(XP_METER_INFINITY_LEVEL);

        let here = level
            .filter(|l| *l >= 0)
            .and_then(|l| xp.experience_for_level(l as u32));
        let next = level
            .filter(|l| *l >= 0)
            .and_then(|l| xp.experience_for_level(l as u32 + 1));
        let unsigned_total = u64::try_from(total).unwrap_or(0);
        let xp_to_next = if unbounded {
            None
        } else {
            next.map(|n| n.saturating_sub(unsigned_total))
        };
        let meter = match (here, next) {
            (Some(h), Some(n)) if n > h => {
                (unsigned_total.saturating_sub(h) as f64 / (n - h) as f64) as f32
            }
            _ => 0.0,
        };

        let maximum = props.int64s.get(&MAXIMUM_LUMINANCE).copied().unwrap_or(0);
        let luminance =
            (level.is_some_and(|l| l >= LUMINANCE_LEVEL_GATE) && maximum != 0).then(|| {
                (
                    props.int64s.get(&AVAILABLE_LUMINANCE).copied().unwrap_or(0),
                    maximum,
                )
            });

        XpBlock {
            total,
            displayed_total,
            level,
            level_from_experience: xp.level_for_experience(total),
            xp_to_next,
            unbounded,
            meter,
            luminance,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ac_object::store::PropertyValue;

    /// A four-level curve is enough to exercise every branch of the block.
    fn table() -> ExperienceTable {
        ExperienceTable {
            max_attribute: 1,
            max_attribute_2nd: 1,
            max_trained: 2,
            max_specialized: 2,
            max_level: 3,
            attribute: vec![0, 10],
            attribute_2nd: vec![0, 20],
            trained: vec![0, 30, 90],
            specialized: vec![0, 15, 45],
            level: vec![0, 100, 300, 700],
            credit: vec![0, 1, 1, 2],
        }
    }

    fn props(ints: &[(u32, i32)], int64s: &[(u32, i64)]) -> PropertyStore {
        let mut p = PropertyStore::new();
        for (id, v) in ints {
            p.set(*id, PropertyValue::Int(*v));
        }
        for (id, v) in int64s {
            p.set(*id, PropertyValue::Int64(*v));
        }
        p
    }

    /// §3.5: only Trained and Specialized have a curve; the other two classes are
    /// rank 0 however much XP the record carries.
    #[test]
    fn only_trained_and_specialized_have_a_curve() {
        let t = table();
        assert_eq!(skill_rank(&t, 2, 95), 2);
        assert_eq!(skill_rank(&t, 3, 95), 2);
        assert_eq!(skill_rank(&t, 1, 95), 0, "Untrained has no curve");
        assert_eq!(skill_rank(&t, 0, 95), 0, "Undef has no curve");
        // The two curves are different tables, not one scaled.
        assert_eq!(skill_rank(&t, 2, 20), 0);
        assert_eq!(skill_rank(&t, 3, 20), 1);
    }

    #[test]
    fn the_meter_divides_the_band_the_level_names() {
        let t = table();
        let b = XpBlock::read(&props(&[(LEVEL, 1)], &[(TOTAL_EXPERIENCE, 200)]), &t, true);
        assert_eq!(b.level, Some(1));
        assert_eq!(b.level_from_experience, 1);
        assert_eq!(b.xp_to_next, Some(100));
        assert!((b.meter - 0.5).abs() < 1e-6);
        assert_eq!(b.luminance, None);
    }

    /// §4.7: `Level` can be absent, and the meter is then 0.0 rather than a
    /// division by zero.
    #[test]
    fn an_absent_level_is_not_a_division_by_zero() {
        let t = table();
        let b = XpBlock::read(&props(&[], &[(TOTAL_EXPERIENCE, 200)]), &t, true);
        assert_eq!(b.level, None);
        assert_eq!(b.xp_to_next, None);
        assert_eq!(b.meter, 0.0);
        // The curve still reads the total, which is what the header would need to
        // print `???` beside a real meter.
        assert_eq!(b.level_from_experience, 1);
    }

    /// §3.6's two Throne-of-Destiny gates.
    #[test]
    fn the_two_throne_of_destiny_gates() {
        let t = table();
        let big = 0x1_0000_0001i64;
        let without = XpBlock::read(
            &props(&[(LEVEL, 126)], &[(TOTAL_EXPERIENCE, big)]),
            &t,
            false,
        );
        assert_eq!(without.displayed_total, u64::from(u32::MAX));
        assert!(without.unbounded);
        assert_eq!(
            without.xp_to_next, None,
            "the line is a string, not a number"
        );

        let with = XpBlock::read(
            &props(&[(LEVEL, 126)], &[(TOTAL_EXPERIENCE, big)]),
            &t,
            true,
        );
        assert_eq!(with.displayed_total, big as u64);
        assert!(!with.unbounded);
    }

    /// The luminance line needs **both** halves of its gate.
    #[test]
    fn luminance_needs_level_200_and_a_maximum() {
        let t = table();
        let full = &[
            (TOTAL_EXPERIENCE, 700),
            (AVAILABLE_LUMINANCE, 40),
            (MAXIMUM_LUMINANCE, 100),
        ];
        let shown = XpBlock::read(&props(&[(LEVEL, 275)], full), &t, true);
        assert_eq!(shown.luminance, Some((40, 100)));

        let low = XpBlock::read(&props(&[(LEVEL, 199)], full), &t, true);
        assert_eq!(low.luminance, None, "below the level gate");

        let no_max = XpBlock::read(
            &props(
                &[(LEVEL, 275)],
                &[(AVAILABLE_LUMINANCE, 40), (MAXIMUM_LUMINANCE, 0)],
            ),
            &t,
            true,
        );
        assert_eq!(no_max.luminance, None, "a zero maximum clears the row");
    }
}

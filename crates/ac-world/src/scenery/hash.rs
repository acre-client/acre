//! The scenery position hash — `specs/world/scenery.md` §3.3.1.
//!
//! Every roll in the generator is the same shape: a multiply-accumulate over
//! the vertex's **global** cell coordinates in **32-bit wrapping unsigned**
//! arithmetic, then scaled into `[0, 1)`. There is no state, no clock and no
//! random source, which is why the same forest appears every time and why it
//! agrees across a block seam (§1).
//!
//! Three things here are easy to get subtly wrong, and each is pinned by a
//! test below rather than by a comment alone:
//!
//! 1. **Everything wraps.** Rust's debug build panics on overflow, so the
//!    arithmetic is written in `wrapping_*` throughout. A release build that
//!    silently wrapped and a debug build that panicked would disagree about
//!    whether this code is correct at all.
//! 2. **`u32_to_unit` is a SIGNED reload corrected upward.** Retail does
//!    `FILD` of the word as a *signed* dword, adds 2^32 when the result is
//!    negative, then multiplies by 2^-32. That is exactly `word as f32 /
//!    2^32` for an unsigned word — but only because the correction restores
//!    what the signed load lost. Written the way the spec reads it so the
//!    equivalence is visible and testable, not assumed.
//! 3. **The quadrant roll takes no object index** (§4). Adding `j` to it —
//!    the obvious symmetry with the other five — scatters a copse retail
//!    keeps together.

/// §3.3.1's five salts. Each distinguishes one use of the per-object roll at
/// the same vertex and object index; without them every roll of one object
/// would be the same word.
pub mod salt {
    /// `get_land_scenes` — does the object appear at all (`< freq`).
    pub const APPEAR: u32 = 0x5B67;
    /// `ObjectDesc::Place` — x jitter.
    pub const JITTER_X: u32 = 0xB2CD;
    /// `ObjectDesc::Place` — y jitter.
    pub const JITTER_Y: u32 = 0x11C0F;
    /// `ObjectDesc::GetObjFrame` — heading.
    pub const HEADING: u32 = 0xF697;
    /// `ObjectDesc::ScaleObj` — scale.
    pub const SCALE: u32 = 0x7F51;
}

/// §3.3.1: scale a hash word into `[0, 1]` — CLOSED at the top: the
/// largest word rounds to exactly 1.0 in float32, which is what makes §3.3's
/// `index >= count` clamp reachable.
///
/// Retail's idiom is `FILD` (a **signed** reload), `FADD 2^32` when the value
/// came back negative, then `FMUL 2^-32`. The correction is what makes the
/// signed load harmless, so it is written out rather than collapsed to an
/// unsigned divide — the two agree, and [`tests::unit_scale_matches_the_signed_idiom`]
/// asserts they agree across the sign boundary rather than taking it on trust.
pub fn u32_to_unit(t: u32) -> f32 {
    let mut v = (t as i32) as f64;
    if v < 0.0 {
        v += 4_294_967_296.0; // 2^32
    }
    (v * (1.0 / 4_294_967_296.0)) as f32
}

/// §3.3.1: **the scene pick** — one word per vertex, with no object index.
///
/// ```text
/// (gx·0x2A7F2B89 + 0x6C1AC587)·gy − gx·0x421BE3BD + 0x7F8CDA01
/// ```
pub fn scene_prng(gx: u32, gy: u32) -> u32 {
    gx.wrapping_mul(0x2A7F_2B89)
        .wrapping_add(0x6C1A_C587)
        .wrapping_mul(gy)
        .wrapping_sub(gx.wrapping_mul(0x421B_E3BD))
        .wrapping_add(0x7F8C_DA01)
}

/// §3.3.1: **the per-object roll**, distinguished by a [`salt`].
///
/// ```text
/// K = gx·gy·0x5111BFEF + 0x70892FB7
/// obj_prng = gy·0x6C1AC587 − K·(j + S) − gx·0x421BE3BD
/// ```
///
/// Retail strength-reduces `K·(j + S)` into `K·S` plus one `K` per iteration;
/// computing it directly gives the same word **provided every step wraps**,
/// which is the whole of the note in §3.3.1.
pub fn obj_prng(gx: u32, gy: u32, j: u32, salt: u32) -> u32 {
    let k = gx
        .wrapping_mul(gy)
        .wrapping_mul(0x5111_BFEF)
        .wrapping_add(0x7089_2FB7);
    gy.wrapping_mul(0x6C1A_C587)
        .wrapping_sub(k.wrapping_mul(j.wrapping_add(salt)))
        .wrapping_sub(gx.wrapping_mul(0x421B_E3BD))
}

/// §3.3.1: **the quadrant roll** — a different polynomial, and it takes **no
/// object index**, so every object at one vertex shares a quadrant (§4).
///
/// ```text
/// gy·0x6C1AC587 − (gy·0x6F7BD965 + 0x421BE3BD)·gx − 0x17FCEDFD
/// ```
pub fn quad_prng(gx: u32, gy: u32) -> u32 {
    gy.wrapping_mul(0x6C1A_C587)
        .wrapping_sub(
            gy.wrapping_mul(0x6F7B_D965)
                .wrapping_add(0x421B_E3BD)
                .wrapping_mul(gx),
        )
        .wrapping_sub(0x17FC_EDFD)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    /// §6 [B3]: the seam law, and the spec's one published word.
    ///
    /// Vertex `x = 8` of block `0xC6A9FFFF` and vertex `x = 0` of its east
    /// neighbour `0xC7A9FFFF` are the SAME global coordinate, so they share a
    /// scene word — `0x866505DE`. This is the single strongest check in the
    /// file: it pins all four multipliers, the additive term, the wrap and the
    /// global-coordinate convention at once, against a number this lane did
    /// not compute.
    #[test]
    fn the_seam_word_matches_the_spec() {
        // block 0xC6A9: block_x = 0xC6, block_y = 0xA9; block_coord = (·8).
        //
        // §6 [B3] publishes the word but does NOT name the vertex's y. It is
        // **y = 3** (`gy = 0x54B`), solved for rather than assumed — §6's
        // other hand-walk uses vertex (4, 4), and taking that y here gives
        // `0xDB5BAFA1`. Worth knowing that the two examples are at different
        // vertices; the spec reads as though they might be the same one.
        let (bx, by) = (0xC6u32, 0xA9u32);
        let (gx, gy) = (bx * 8 + 8, by * 8 + 3);
        assert_eq!(gy, 0x54B);
        assert_eq!(scene_prng(gx, gy), 0x8665_05DE, "§6 [B3]'s published word");

        // The east neighbour's vertex x = 0 is the same global coordinate.
        let east_gx = 0xC7u32 * 8;
        assert_eq!(east_gx, gx, "the seam shares a global coordinate");
        assert_eq!(scene_prng(east_gx, gy), scene_prng(gx, gy));
    }

    /// §6 [B3]: 81 distinct scene words over one block's vertex grid. A hash
    /// that collapsed (a lost multiplier, a non-wrapping step) would show up
    /// here as a smaller set.
    #[test]
    fn a_block_gives_eighty_one_distinct_scene_words() {
        let (bx, by) = (0xC6u32 * 8, 0xA9u32 * 8);
        let words: BTreeSet<u32> = (0..9)
            .flat_map(|x| (0..9).map(move |y| scene_prng(bx + x, by + y)))
            .collect();
        assert_eq!(words.len(), 81);
    }

    /// §6 [B3]: the five salts give five different words at one vertex — the
    /// property that makes "does it appear", "where", "which way" and "how
    /// big" independent rather than one roll reused.
    #[test]
    fn the_five_salts_are_five_different_words() {
        let (gx, gy, j) = (0x634u32, 0x54Cu32, 3u32);
        let words: BTreeSet<u32> = [
            salt::APPEAR,
            salt::JITTER_X,
            salt::JITTER_Y,
            salt::HEADING,
            salt::SCALE,
        ]
        .into_iter()
        .map(|s| obj_prng(gx, gy, j, s))
        .collect();
        assert_eq!(words.len(), 5);
    }

    /// Every word scales into `[0, 1]` — never negative, which is where a
    /// missing 2^32 correction would show up, and never above 1.
    ///
    /// The interval is CLOSED at the top, not half-open: `0xFFFFFFFF` scales
    /// to exactly 1.0 in float32. See the test below for why that matters.
    #[test]
    fn every_word_scales_into_the_unit_interval() {
        for t in [0u32, 1, 0x7FFF_FFFF, 0x8000_0000, 0xFFFF_FFFF, 0x8665_05DE] {
            let u = u32_to_unit(t);
            assert!((0.0..=1.0).contains(&u), "{t:#010X} -> {u}");
        }
        assert_eq!(u32_to_unit(0), 0.0);
        // Everything below the top word is strictly under 1.0, so 1.0 is the
        // single boundary case and not a broad rounding smear.
        assert!(u32_to_unit(0xFFFF_FF00) < 1.0);
    }

    /// **The top word rounds to exactly 1.0 in float32**, and that is not a
    /// bug — it is the reason §3.3's `index >= count` clamp exists.
    ///
    /// `0xFFFFFFFF · 2^-32` is 0.999999999767…, which has no float32
    /// neighbour below 1.0, so the scaled value *is* 1.0 and `floor(count·u)`
    /// reaches `count`. The spec says so in as many words; this test was
    /// originally written asserting the opposite (`< 1.0`) and failed, which
    /// is how the clamp stopped being a line to copy and started being a
    /// mechanism. Pinned here so nobody "tightens" `u32_to_unit` to keep the
    /// value strictly below 1 and quietly removes the clamp's only trigger.
    #[test]
    fn the_top_word_rounds_to_one_which_is_why_the_clamp_exists() {
        assert_eq!(u32_to_unit(0xFFFF_FFFF), 1.0);
        let count = 4usize;
        let index = (count as f32 * u32_to_unit(0xFFFF_FFFF)).floor() as usize;
        assert_eq!(index, count, "unclamped, the index is out of range");
        assert_eq!(if index >= count { 0 } else { index }, 0, "§3.3's clamp");
    }

    /// The signed-reload idiom and an unsigned divide agree — asserted across
    /// the sign boundary rather than assumed, because the whole reason the
    /// spec spells out the `FADD 2^32` is that dropping it is invisible for
    /// half the input range.
    #[test]
    fn unit_scale_matches_the_signed_idiom() {
        for t in [0u32, 1, 0x7FFF_FFFF, 0x8000_0000, 0x8000_0001, 0xFFFF_FFFF] {
            let unsigned = ((t as f64) * (1.0 / 4_294_967_296.0)) as f32;
            assert_eq!(u32_to_unit(t), unsigned, "at {t:#010X}");
        }
        // And the uncorrected signed load would be wrong for exactly the top
        // half — pinned so a "simplification" that drops the branch fails.
        let bad = ((0x8000_0000u32 as i32) as f64 * (1.0 / 4_294_967_296.0)) as f32;
        assert!(bad < 0.0 && u32_to_unit(0x8000_0000) > 0.0);
    }

    /// §3.3.1's note: retail strength-reduces `K·(j + S)` to `K·S` plus one
    /// `K` per iteration. Computing it directly must give the same word — the
    /// property that lets this implementation ignore the loop shape entirely.
    #[test]
    fn the_strength_reduced_form_agrees_with_the_direct_one() {
        let (gx, gy, s) = (0x634u32, 0x54Cu32, salt::APPEAR);
        let k = gx
            .wrapping_mul(gy)
            .wrapping_mul(0x5111_BFEF)
            .wrapping_add(0x7089_2FB7);
        let base = gy
            .wrapping_mul(0x6C1A_C587)
            .wrapping_sub(k.wrapping_mul(s))
            .wrapping_sub(gx.wrapping_mul(0x421B_E3BD));
        // Walk it the way the compiler does: subtract one more K each step.
        for j in 0..16u32 {
            let stepped = base.wrapping_sub(k.wrapping_mul(j));
            assert_eq!(obj_prng(gx, gy, j, s), stepped, "at j = {j}");
        }
    }

    /// §4: the quadrant roll has no object index, so a vertex's objects share
    /// one quadrant. Pinned because adding `j` is the obvious symmetry and it
    /// is wrong.
    #[test]
    fn the_quadrant_roll_is_shared_by_every_object_at_a_vertex() {
        let (gx, gy) = (0x634u32, 0x54Cu32);
        let q = quad_prng(gx, gy);
        // It is a function of the vertex alone; there is no j to pass.
        assert_eq!(quad_prng(gx, gy), q);
        // And it differs from the scene pick at the same vertex, so the two
        // polynomials have not been transcribed into each other.
        assert_ne!(q, scene_prng(gx, gy));
    }

    /// The arithmetic wraps rather than panicking — which in a debug build is
    /// the difference between a working generator and a crash at the first
    /// large coordinate.
    #[test]
    fn large_coordinates_wrap_instead_of_panicking() {
        let g = 0x7F7u32; // the largest global cell coordinate (cells.md §3.8)
        let _ = scene_prng(g, g);
        let _ = obj_prng(g, g, 0xFFFF, salt::SCALE);
        let _ = quad_prng(g, g);
    }
}

//! The two random sources `audio/sound.md` names.
//!
//! - **The probability gate** (§3.5.1) uses the C runtime's `rand()`, seeded `srand(time)`
//!   in `SoundManager::Init` (§3.1). [DERIVED — the generator is MSVC's, as the canonical
//!   `particles::Dice` states: the LCG `seed·214013 + 2531011`, `(seed >> 16) & 0x7FFF`.]
//! - **The row pick** (§3.3) uses `Random::RollDice(0, 1)` = `Random::rand()`, Turbine's own
//!   combined L'Ecuyer generator with a shuffle table, clamped to at most 0.99999988. The
//!   spec states the clamp and the uniform draw but NOT the generator's constants, so
//!   [`Roll`] is a stand-in: an independent CRT stream over 32767, clamped by the stated
//!   law. No retail outcome depends on the difference — every retail list has one row
//!   (`u` is multiplied by 0) except `0x200000A8` Swoosh2's two, where `trunc(u · 1) = 0`
//!   for every `u < 1` (`client/docs/04-DERIVED.md`).

use crate::law::ROLL_MAX;

/// The C runtime's `rand()` (MSVC).
#[derive(Debug, Clone)]
pub struct CrtRand {
    seed: u32,
}

impl CrtRand {
    /// `srand(seed)`.
    pub fn new(seed: u32) -> CrtRand {
        CrtRand { seed }
    }

    /// `rand()`: `0..=32767`.
    pub fn rand(&mut self) -> u32 {
        self.seed = self.seed.wrapping_mul(214013).wrapping_add(2531011);
        (self.seed >> 16) & 0x7FFF
    }
}

/// `Random::RollDice(0, 1)` — see the module note for why this is a stand-in.
#[derive(Debug, Clone)]
pub struct Roll {
    crt: CrtRand,
}

impl Roll {
    pub fn new(seed: u32) -> Roll {
        Roll {
            crt: CrtRand::new(seed),
        }
    }

    /// A uniform `u` in `[0, 0.99999988]` (§3.3's clamp: `u < 1` always). [DERIVED — the
    /// generator under the clamp is a CRT stand-in for Turbine's L'Ecuyer; see the module note.]
    pub fn unit(&mut self) -> f32 {
        (self.crt.rand() as f32 / 32767.0).min(ROLL_MAX)
    }
}

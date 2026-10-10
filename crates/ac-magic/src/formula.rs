//! The component-list obfuscation and the predicates read off the result —
//! `specs/dat/spell.md` §3.8 step 3 and §3.10.
//!
//! A spell's eight formula slots are stored as `id + key`, where the key is
//! derived from *the same record's own* name and description. The obfuscation
//! is a speed bump, not a secret — but it is one that fails silently, so every
//! part of it is stated here as an algorithm and pinned by a test.
//!
//! **The relation is one-way.** There is no inverse in this module because
//! there is none in the client and the data could not support one: 6,078 spells
//! share only 3,100 distinct component lists in the 2013 portal. A component
//! sequence names a *family*, not a spell — and `CastSpell` sends an **id**
//! anyway (§1/§4). This layer resolves a spell's OWN components for the send
//! path; it never goes backwards.

use crate::enums::{power_level_of_component, target_type_from_component_id};
use crate::text::{compute_hash, unswap};
use ac_dat::spell::FORMULA_SLOTS;

/// §3.8 step 3: the modulus the **description** hash is reduced by.
pub const DESC_MODULUS: u32 = 0xBEAD_CF45;
/// §3.8 step 3: the modulus the **name** hash is reduced by.
pub const NAME_MODULUS: u32 = 0x1210_7680;

/// §3.8 step 3: `hash(desc) % 0xBEADCF45 + hash(name) % 0x12107680`, added with
/// u32 wrap-around.
///
/// Both arguments are the **stored** (nibble-swapped) bytes, exactly as
/// `ac-dat` holds them; the un-swap happens inside, because doing it outside is
/// how a caller ends up hashing the wrong string.
///
/// The pairing is written the way §3.8 states it — description with
/// `0xBEADCF45`, name with `0x12107680`. It costs nothing to be faithful, but
/// note that **neither reduction can ever fire**: `compute_hash` folds its
/// accumulator to 28 bits after every byte, so it returns at most `0x0FFFFFFF`
/// and both moduli are larger. §3.8 warns that swapping them "produces a key
/// that resolves nothing"; arithmetically it is a no-op. Recorded in
/// `client/docs/03-BACKLOG.md` as a spec-text correction, not acted on here.
pub fn formula_key(name_stored: &[u8], desc_stored: &[u8]) -> u32 {
    let desc = compute_hash(&unswap(desc_stored)) % DESC_MODULUS;
    let name = compute_hash(&unswap(name_stored)) % NAME_MODULUS;
    desc.wrapping_add(name)
}

/// §3.8 step 3: `SpellFormula::Decrypt` — `slot -= key` for non-zero slots.
///
/// A zero slot is an *empty* slot and is deliberately not decremented, which is
/// why a component id can never be 0.
pub fn decrypt(stored: &[u32; FORMULA_SLOTS], key: u32) -> Formula {
    let mut comps = [0u32; FORMULA_SLOTS];
    for (out, &slot) in comps.iter_mut().zip(stored.iter()) {
        *out = if slot == 0 { 0 } else { slot.wrapping_sub(key) };
    }
    Formula { comps }
}

/// A decrypted component list: eight SCID slots, trailing zeros for the unused
/// ones.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Formula {
    pub comps: [u32; FORMULA_SLOTS],
}

impl Formula {
    /// §3.10 `SpellFormula::Complete` — slots 0..4 all non-zero. Every retail
    /// spell is Complete; when it is not, callers fall back to the spell's
    /// `_non_component_target_type`.
    pub fn complete(&self) -> bool {
        self.comps[..5].iter().all(|&c| c != 0)
    }

    /// §3.10 `GetNumSpellComponents` — the count of non-zero slots.
    pub fn num_components(&self) -> usize {
        self.comps.iter().filter(|&&c| c != 0).count()
    }

    /// The occupied prefix — a spell's own components, in cast order. This is
    /// the send path's view of the formula.
    pub fn components(&self) -> &[u32] {
        let n = self
            .comps
            .iter()
            .position(|&c| c == 0)
            .unwrap_or(FORMULA_SLOTS);
        &self.comps[..n]
    }

    /// §3.10 `SpellFormula::GetTargetingType` — scan slots 5, 6, 7 while
    /// non-zero, stop at the first zero (or at 8), and classify **the slot
    /// before the one that stopped it**.
    ///
    /// The off-by-one is the routine's, and it is what makes the *terminating
    /// talisman* — not the first or the last component — decide the target
    /// type.
    pub fn targeting_type(&self) -> u32 {
        let mut i = 5;
        while i < FORMULA_SLOTS && self.comps[i] != 0 {
            i += 1;
        }
        target_type_from_component_id(self.comps[i - 1])
    }

    /// §3.10 `IsUntargeted` — exactly "the targeting type came back 0".
    pub fn is_untargeted(&self) -> bool {
        self.targeting_type() == crate::enums::TYPE_SELF
    }

    /// §3.10 `GetPowerLevelOfPowerComponent` —
    /// `DeterminePowerLevelOfComponent(comps[0])`. 0 means the head is not a
    /// power component; no retail spell has one.
    pub fn power_level(&self) -> u32 {
        power_level_of_component(self.comps[0])
    }

    /// §3.9 `CSpellBase::InqScarabOnlyFormula` — the formula an Infused augmentation or
    /// an owned school focus casts with (`ui/augmentations.md` §2): the survivor walk reads
    /// slots 0..7 and **stops at the first zero slot**, keeping the ids in
    /// `{1..6, 0x6E, 0x6F, 0x70, 0xC0, 0xC1}` compacted to the front; then Prismatic Taper
    /// `0xBC` 1–4 times by the strongest surviving power level (1 → 1, 2 → 2, 3 / 4 / 7 → 3,
    /// 5 / 6 / 8 / 9 / 10 → 4). Every write is `SetComponent(n++, id)`, which refuses an index
    /// ≥ 8, so tapers land only as far as slot 7 and the surplus is dropped (23 spells).
    /// Chorizite `0x6F` survives and rates 0 (§4) — copied, not corrected.
    pub fn scarab_only(&self) -> Formula {
        let mut comps = [0u32; FORMULA_SLOTS];
        let mut n = 0;
        let mut strongest = 0;
        for &c in self.comps.iter().take_while(|&&c| c != 0) {
            if matches!(c, 1..=6 | 0x6E | 0x6F | 0x70 | 0xC0 | 0xC1) {
                comps[n] = c;
                n += 1;
                strongest = strongest.max(power_level_of_component(c));
            }
        }
        // Every retail formula keeps a rated scarab (§3.9 `[D3]`), so the `_` arm is never
        // taken on retail data.
        let tapers = match strongest {
            1 => 1,
            2 => 2,
            3 | 4 | 7 => 3,
            5 | 6 | 8..=10 => 4,
            _ => 0,
        };
        for slot in comps.iter_mut().skip(n).take(tapers) {
            *slot = crate::enums::SCID_PRISMATIC_TAPER;
        }
        Formula { comps }
    }

    /// §3.9 `InqCustomizedSpellFormula(name)` = the stored formula then
    /// `RandomizeForName(name, _formula_version)`: versions 1 / 2 / 3 rewrite only taper
    /// slots as `0x3F + x % 12`; any other version is the stored formula. `h` is
    /// `compute_hash(account name)` over the plain name. Every `+` / `*` wraps to u32 and
    /// every `/` / `%` is unsigned — §3.9's three expressions, transcribed.
    pub fn customized(&self, version: u32, h: u32) -> Formula {
        const T: u32 = crate::enums::LOWEST_TAPER_ID;
        let mut out = *self;
        let c = self.comps;
        match version {
            1 => {
                let n = c.iter().filter(|&&x| x != 0).count() as u8;
                // ONE variable: a guard below overwrites it and it stays overwritten.
                let mut z = c[0];
                let i = if n > 5 { 2 } else { 1 };
                let a = c[i];
                let j = if n > 6 { i + 2 } else { i + 1 };
                let at = |k: usize| if k < FORMULA_SLOTS { c[k] } else { 0 };
                let b = at(j);
                let d = at(j + 1);
                let k = if n > 7 { j + 3 } else { j + 2 };
                let e = at(k);
                if n > 5 {
                    if a.wrapping_add(z) == 0 {
                        z = 1;
                    }
                    let x = b
                        .wrapping_add(z)
                        .wrapping_add(e)
                        .wrapping_add(a.wrapping_mul(2))
                        .wrapping_add(d);
                    out.comps[1] = T.wrapping_add(x % 12);
                }
                if n > 6 {
                    let t = b.wrapping_add(d);
                    if z.wrapping_add(t) == 0 {
                        z = 1;
                    }
                    let q = (h % 0x13_D573) / t.wrapping_add(z);
                    let m = e
                        .wrapping_add(t.wrapping_mul(2))
                        .wrapping_add(a)
                        .wrapping_add(z);
                    out.comps[3] = T.wrapping_add(q.wrapping_mul(m) % 12);
                }
                if n > 7 {
                    if e.wrapping_add(z) == 0 {
                        z = 1;
                    }
                    let q = (h % 0x13_D573) / e.wrapping_add(z);
                    let m = b
                        .wrapping_add(z)
                        .wrapping_add(a)
                        .wrapping_add(d)
                        .wrapping_add(e.wrapping_mul(2));
                    out.comps[6] = T.wrapping_add(q.wrapping_mul(m) % 12);
                }
            }
            2 => {
                let s3 = c[7]
                    .wrapping_add(c[0])
                    .wrapping_add(c[0].wrapping_mul(2))
                    .wrapping_add(c[5].wrapping_mul(2).wrapping_mul(c[4]))
                    .wrapping_add(c[2])
                    .wrapping_add(c[1]);
                out.comps[3] = T.wrapping_add(s3 % 12);
                // The divisor is unguarded in retail: a zero would fault the client, and no
                // retail formula makes it zero (§3.9). Rust's `/` panics the same way.
                let div = c[7].wrapping_mul(c[1]).wrapping_add(c[4].wrapping_mul(2));
                let m = c[7]
                    .wrapping_add(c[2].wrapping_mul(3).wrapping_mul(c[0]))
                    .wrapping_add(c[5].wrapping_mul(2))
                    .wrapping_add(c[4]);
                out.comps[6] = T.wrapping_add(((h % 0x13_D573) / div).wrapping_mul(m) % 12);
            }
            3 => {
                let u2 = c[0].wrapping_add(h % 0x13_D573) % 12;
                let u3 = c[1].wrapping_add(h % 0x4_AEFD) % 12;
                let u4 = c[2].wrapping_add(h % 0x9_6A7F) % 12;
                let u5 = c[4].wrapping_add(h % 0x10_0A03) % 12;
                let u6 = c[5].wrapping_add(h % 0xE_B2EF) % 12;
                let u7 = c[7].wrapping_add(h % 0x12_1E7D) % 12;
                let m = u6.wrapping_mul(u4);
                let s3 = (u5 + 1)
                    .wrapping_mul(u7)
                    .wrapping_add(u3.wrapping_mul(u2))
                    .wrapping_add(m)
                    .wrapping_add(u6)
                    .wrapping_add(u5)
                    .wrapping_add(u4)
                    .wrapping_add(u3)
                    .wrapping_add(u2);
                out.comps[3] = T.wrapping_add(s3 % 12);
                let inner = m
                    .wrapping_mul(u3)
                    .wrapping_mul(u2)
                    .wrapping_add(7)
                    .wrapping_mul(u5)
                    .wrapping_add(1)
                    .wrapping_mul(u7);
                let s6 = m
                    .wrapping_mul(11)
                    .wrapping_add(u6)
                    .wrapping_add(u3.wrapping_mul(5).wrapping_mul(u2))
                    .wrapping_add(inner)
                    .wrapping_add((h % 0x6_5039) % 12)
                    .wrapping_add(u5)
                    .wrapping_add(u4)
                    .wrapping_add(u3)
                    .wrapping_add(u2);
                out.comps[6] = T.wrapping_add(s6 % 12);
            }
            _ => {}
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn swap(s: &str) -> Vec<u8> {
        s.bytes().map(|b| b.rotate_left(4)).collect()
    }

    /// §3.8's worked example, byte-verifiable against spell 1 of both retail
    /// portals: name, description, stored slots, key, and the five ids.
    #[test]
    fn the_pinned_worked_example_reproduces() {
        let name = swap("Strength Other I");
        let desc = swap("Increases the target's Strength by 10 points.");
        let key = formula_key(&name, &desc);
        assert_eq!(key, 0x1A75_BFF7);

        let stored = [
            0x1A75_BFF8,
            0x1A75_BFFE,
            0x1A75_C018,
            0x1A75_C023,
            0x1A75_C028,
            0,
            0,
            0,
        ];
        let f = decrypt(&stored, key);
        assert_eq!(f.comps, [1, 7, 33, 44, 49, 0, 0, 0]);
        assert_eq!(f.components(), &[1, 7, 33, 44, 49]);
        assert!(f.complete());
        assert_eq!(f.num_components(), 5);
        assert_eq!(f.power_level(), 1, "Lead Scarab");
        // Slot 5 is zero, so the scan stops at 5 and classifies slot 4 --
        // Poplar Talisman, a creature target.
        assert_eq!(f.targeting_type(), crate::enums::TYPE_CREATURE);
        assert!(!f.is_untargeted());
    }

    /// Both moduli are larger than `compute_hash` can ever return, so neither
    /// reduction can fire — see the module note. The constants are pinned
    /// anyway (a typo that lowered one *would* bite) and the bound is asserted
    /// rather than assumed.
    #[test]
    fn neither_modulus_can_fire_because_the_hash_is_twenty_eight_bit() {
        assert_eq!(DESC_MODULUS, 0xBEAD_CF45);
        assert_eq!(NAME_MODULUS, 0x1210_7680);
        const HASH_MAX: u32 = 0x0FFF_FFFF;
        assert!(DESC_MODULUS.min(NAME_MODULUS) > HASH_MAX);
        // The fold masks the accumulator to 28 bits after every byte, so this
        // holds for any input, not just the ones tried here.
        for s in [
            &b""[..],
            b"Strength Other I",
            b"Increases the target's Strength by 10 points.",
            &[0xFFu8; 64],
            &[0xA7u8; 512],
        ] {
            assert!(compute_hash(s) <= 0x0FFF_FFFF, "{s:?}");
        }
        let name = swap("Strength Other I");
        let desc = swap("Increases the target's Strength by 10 points.");
        let moduli_swapped = (compute_hash(&unswap(&desc)) % NAME_MODULUS)
            .wrapping_add(compute_hash(&unswap(&name)) % DESC_MODULUS);
        assert_eq!(
            moduli_swapped,
            formula_key(&name, &desc),
            "swapping the moduli is a no-op -- client/docs/03-BACKLOG.md"
        );
    }

    /// §3.8: an empty slot is left alone, so no decrypted id is ever 0 by
    /// accident and the trailing zeros survive.
    #[test]
    fn zero_slots_are_not_decremented() {
        let f = decrypt(&[100, 0, 0, 0, 0, 0, 0, 0], 99);
        assert_eq!(f.comps, [1, 0, 0, 0, 0, 0, 0, 0]);
        assert_eq!(f.num_components(), 1);
        assert!(!f.complete());
    }

    /// §3.10: the targeting scan's off-by-one, at all four occupancies retail
    /// actually produces.
    #[test]
    fn targeting_classifies_the_slot_before_the_scan_stopped() {
        // 5 slots: stops at 5, classifies slot 4.
        let f = Formula {
            comps: [1, 2, 3, 4, 57, 0, 0, 0],
        };
        assert_eq!(
            f.targeting_type(),
            crate::enums::TYPE_ITEM_ENCHANTABLE_TARGET
        );
        // 6 slots: stops at 6, classifies slot 5.
        let f = Formula {
            comps: [1, 2, 3, 4, 5, 59, 0, 0],
        };
        assert_eq!(f.targeting_type(), crate::enums::TYPE_PORTAL_MAGIC_TARGET);
        // 7 slots: stops at 7, classifies slot 6.
        let f = Formula {
            comps: [1, 2, 3, 4, 5, 6, 49, 0],
        };
        assert_eq!(f.targeting_type(), crate::enums::TYPE_CREATURE);
        // 8 slots: runs off the end, classifies slot 7.
        let f = Formula {
            comps: [1, 2, 3, 4, 5, 6, 7, 58],
        };
        assert!(f.is_untargeted(), "Elder Talisman");
    }
}

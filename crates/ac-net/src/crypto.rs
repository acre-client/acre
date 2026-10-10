//! Checksum encryption — `specs/net/crypto.md`.
//!
//! The only ciphertext on the wire is one 32-bit XOR of the checksum's fragment-sum on
//! sequenced packets. Each direction of a connection holds one ISAAC-32 generator built
//! from a 32-bit seed delivered in the login `ConnectRequest`; keys are consumed one
//! per sequenced packet in ascending `seqID_` order (draw #1 ↔ seqID 2), retransmits
//! reuse their original seqID's key, and gap keys are pre-drawn so the generator
//! advances exactly once per distinct seqID whatever the arrival order (§3.6).

use std::collections::BTreeMap;

const GOLDEN_RATIO: u32 = 0x9E37_79B9;

/// Bob Jenkins' ISAAC (RANDSIZL = 8 → 256-word blocks) with AC's seeding (§3.4):
/// the key array is **all zero** and the seed lives in `randa/randb/randc`, which —
/// unlike stock ISAAC — `randinit` does not clear. A stock implementation seeded
/// through `randrsl` produces a different keystream and fails on the first packet (§4).
pub struct Isaac {
    mm: [u32; 256],
    rsl: [u32; 256],
    a: u32,
    b: u32,
    c: u32,
    /// `randcnt`: pre-decremented on pop, so the block is consumed `rsl[255] … rsl[0]` (§4).
    cnt: usize,
}

impl Isaac {
    pub fn new(seed: u32) -> Isaac {
        let mut isaac = Isaac {
            mm: [0; 256],
            rsl: [0; 256], // the ISAAC "key" is all zero (§3.4 step 1)
            a: seed,
            b: seed,
            c: seed,
            cnt: 0,
        };
        isaac.randinit();
        isaac
    }

    /// `randinit(flag = true)` — golden-ratio mix, two folding passes, one block (§3.4).
    /// `randa/randb/randc` keep the seed throughout.
    fn randinit(&mut self) {
        let mut x = [GOLDEN_RATIO; 8];
        for _ in 0..4 {
            shuffle(&mut x);
        }
        // Pass 1: fold randrsl (all zero here) into the mix and write randmem.
        for i in (0..256).step_by(8) {
            for (xj, &r) in x.iter_mut().zip(&self.rsl[i..i + 8]) {
                *xj = xj.wrapping_add(r);
            }
            shuffle(&mut x);
            self.mm[i..i + 8].copy_from_slice(&x);
        }
        // Pass 2: fold randmem into itself.
        for i in (0..256).step_by(8) {
            for (xj, &m) in x.iter_mut().zip(&self.mm[i..i + 8]) {
                *xj = xj.wrapping_add(m);
            }
            shuffle(&mut x);
            self.mm[i..i + 8].copy_from_slice(&x);
        }
        self.isaac_block();
        self.cnt = 256;
    }

    /// Regenerate the 256-word block — the standard two-halves step with
    /// `ind(x) = mm[(x >> 2) & 0xFF]` (§3.4). The first call after seeding uses
    /// `a = b = c = seed`, which is how the seed enters the keystream.
    fn isaac_block(&mut self) {
        self.c = self.c.wrapping_add(1);
        let mut a = self.a;
        let mut b = self.b.wrapping_add(self.c);
        for i in 0..256usize {
            let x = self.mm[i];
            a = match i & 3 {
                0 => a ^ (a << 13),
                1 => a ^ (a >> 6),
                2 => a ^ (a << 2),
                _ => a ^ (a >> 16),
            };
            a = a.wrapping_add(self.mm[(i + 128) & 0xFF]);
            let y = self.mm[(x >> 2) as usize & 0xFF]
                .wrapping_add(a)
                .wrapping_add(b);
            self.mm[i] = y;
            b = self.mm[(y >> 10) as usize & 0xFF].wrapping_add(x);
            self.rsl[i] = b;
        }
        self.a = a;
        self.b = b;
    }

    /// Pop the next keystream word (`GetNextCryptoSeed` / the pop inside
    /// `EncryptData`): pre-decrement `randcnt`, refill when it hits 0 (§3.4).
    pub fn next_word(&mut self) -> u32 {
        if self.cnt == 0 {
            self.isaac_block();
            self.cnt = 0xFF;
            return self.rsl[0xFF];
        }
        self.cnt -= 1;
        self.rsl[self.cnt]
    }
}

/// The standard ISAAC 8-word mix, in the §3.4 order.
fn shuffle(x: &mut [u32; 8]) {
    let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = *x;
    a ^= b << 11;
    d = d.wrapping_add(a);
    b = b.wrapping_add(c);
    b ^= c >> 2;
    e = e.wrapping_add(b);
    c = c.wrapping_add(d);
    c ^= d << 8;
    f = f.wrapping_add(c);
    d = d.wrapping_add(e);
    d ^= e >> 16;
    g = g.wrapping_add(d);
    e = e.wrapping_add(f);
    e ^= f << 10;
    h = h.wrapping_add(e);
    f = f.wrapping_add(g);
    f ^= g >> 4;
    a = a.wrapping_add(f);
    g = g.wrapping_add(h);
    g ^= h << 8;
    b = b.wrapping_add(g);
    h = h.wrapping_add(a);
    h ^= a >> 9;
    c = c.wrapping_add(h);
    a = a.wrapping_add(b);
    *x = [a, b, c, d, e, f, g, h];
}

/// One direction's per-packet key schedule (§3.6): purely positional — the *n*-th
/// sequenced packet gets the *n*-th keystream word, with draw #1 pairing with seqID 2
/// (`highestIDSent_` starts at 1 and is pre-incremented). Keys for seqIDs passed over
/// in a gap are pre-drawn and cached (the receive-side `AddNakked` behaviour), and a
/// cached key is returned again for a retransmit without advancing the generator.
pub struct KeySchedule {
    gen: Isaac,
    /// The seqID the next fresh draw pairs with. Starts at 2; advances with the
    /// skip-0 wraparound rule (`transport.md` §3.7).
    next_seq: u32,
    /// Keys drawn so far, by seqID. Pruned by [`KeySchedule::release_through`].
    cache: BTreeMap<u32, u32>,
}

impl KeySchedule {
    pub fn new(seed: u32) -> KeySchedule {
        KeySchedule {
            gen: Isaac::new(seed),
            next_seq: 2,
            cache: BTreeMap::new(),
        }
    }

    /// The key for sequenced packet `seq`, drawing forward (and caching every id
    /// passed over) as needed. `None` for seqID 0 (never encrypted), for seqID 1
    /// before any wraparound, and for an id already pruned by
    /// [`KeySchedule::release_through`].
    pub fn key_for(&mut self, seq: u32) -> Option<u32> {
        if seq == 0 {
            return None;
        }
        // Draw up through `seq` if it is at or ahead of the next fresh position
        // (modular compare, §3.7).
        while !crate::seq::seq_newer(self.next_seq, seq) {
            let key = self.gen.next_word();
            self.cache.insert(self.next_seq, key);
            self.next_seq = crate::seq::next_seq_id(self.next_seq);
        }
        self.cache.get(&seq).copied()
    }

    /// Drop cached keys for `seq` and everything older (mirrors the sent-packet /
    /// NAK-set pruning on a cumulative ack, `transport.md` §3.8).
    pub fn release_through(&mut self, seq: u32) {
        self.cache.retain(|&id, _| crate::seq::seq_newer(id, seq));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// crypto.md §6 hand-walk: `ISAAC(IncomingSeed = 0x2799faf0)` draw #1 = 0xD257FD23.
    const HW_SEED: u32 = 0x2799_FAF0;
    const HW_DRAW1: u32 = 0xD257_FD23;

    #[test]
    fn handwalk_first_draw() {
        assert_eq!(Isaac::new(HW_SEED).next_word(), HW_DRAW1);
    }

    #[test]
    fn keystream_crosses_block_boundaries() {
        // 600 words spans three 256-word blocks; the refill path must not repeat the
        // block (word 256 ≠ word 0 would be a weak but real regression guard).
        let mut gen = Isaac::new(HW_SEED);
        let words: Vec<u32> = (0..600).map(|_| gen.next_word()).collect();
        assert_eq!(words[0], HW_DRAW1);
        assert_ne!(words[256], words[0]);
        assert_ne!(words[512], words[256]);
    }

    #[test]
    fn schedule_is_positional_from_seq_2() {
        let mut raw = Isaac::new(HW_SEED);
        let draws: Vec<u32> = (0..5).map(|_| raw.next_word()).collect();
        let mut ks = KeySchedule::new(HW_SEED);
        // k(seqID N) is draw #(N−1): draw #1 ↔ seqID 2.
        assert_eq!(ks.key_for(2), Some(draws[0]));
        assert_eq!(ks.key_for(3), Some(draws[1]));
        assert_eq!(ks.key_for(4), Some(draws[2]));
    }

    #[test]
    fn gap_keys_are_predrawn_and_reused_for_retransmits() {
        let mut raw = Isaac::new(HW_SEED);
        let draws: Vec<u32> = (0..6).map(|_| raw.next_word()).collect();
        let mut ks = KeySchedule::new(HW_SEED);
        // seqIDs 2 and 3 lost; 5 arrives first — 2, 3, 4 must be pre-drawn.
        assert_eq!(ks.key_for(5), Some(draws[3]));
        // The retransmits of 2 and 3 get their original keys, drawing nothing...
        assert_eq!(ks.key_for(2), Some(draws[0]));
        assert_eq!(ks.key_for(3), Some(draws[1]));
        // ...so the next new id still lines up positionally.
        assert_eq!(ks.key_for(6), Some(draws[4]));
        // A duplicate retransmit of an already-delivered id also reuses its key.
        assert_eq!(ks.key_for(5), Some(draws[3]));
    }

    #[test]
    fn seq_zero_never_has_a_key() {
        assert_eq!(KeySchedule::new(HW_SEED).key_for(0), None);
    }

    #[test]
    fn seq_one_has_no_key_before_wraparound() {
        // The first sequenced packet is seqID 2; asking for 1 must not desync the
        // stream by drawing (§4 — the off-by-one gotcha).
        let mut ks = KeySchedule::new(HW_SEED);
        assert_eq!(ks.key_for(1), None);
        assert_eq!(ks.key_for(2), Some(Isaac::new(HW_SEED).next_word()));
    }

    #[test]
    fn release_through_prunes_but_keys_keep_flowing() {
        let mut ks = KeySchedule::new(HW_SEED);
        let k5 = ks.key_for(5);
        ks.release_through(4);
        assert_eq!(ks.key_for(3), None); // pruned — the store no longer answers for it
        assert_eq!(ks.key_for(5), k5); // newer than the flush id: retained
    }
}

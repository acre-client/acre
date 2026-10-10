//! **Item MM5 — the DXT mip codec, bit-exact** (`specs/dat/dxt-codec.md`, A·R447; §7 CONFIRMED by
//! A·R449 against D3DX's own DLL): what `D3DXFilterTexture(tex, NULL, D3DX_DEFAULT, 0x00070005)`
//! does to a DXT1 / DXT3 / DXT5 texture's bytes — §3.1's decode of level *i−1*, §3.3's 2×2 box
//! average, §3.2's block assembly and §3.7's re-encode into level *i* — and the cascade that
//! makes a record's chain from its level 0 (`dat/texture.md` §3.6.1 (g)).
//!
//! **The arithmetic (§3.0).** Retail runs the x87 at 53-bit precision, round-to-nearest, which
//! is binary64 bit for bit: every unmarked op here is an `f64` op, every `float` store is
//! `as f32`. Inside D3DX's round-toward-zero windows every op rounds toward zero and every
//! store truncates: the [`Rz`] ops `mulz` / `addz` / `subz` / `divz` and the truncating store
//! `f32z`. Two arms compute them (item DXO1): [`Emulated`], built from `f64::mul_add` exactly
//! as §3.0 states, and on a CPU with AVX-512F [`HardRz`], each op one instruction with the
//! rounding toward zero in the instruction itself — the same IEEE operation, so the same value
//! for every operand. The association and the order of every sum are the spec's; nothing is
//! reordered, vectorised or fused. §4 forbids any other BC encoder; there is none here.

// §3.7.2 writes `not dot > 0`, `not (S0·0.5 < a)`: the negated comparisons are kept as the spec
// states them.
#![allow(clippy::neg_cmp_op_on_partial_ord)]

/// §3.1's decode constants, binary32 as given.
const K31: u32 = 0x3D04_2108;
const K63: u32 = 0x3C82_0821;
const K13: u32 = 0x3EAA_AAAB;
const K23: u32 = 0x3F2A_AAAB;
const K15: u32 = 0x3D88_8889;
const K255: u32 = 0x3B80_8081;
const K7: u32 = 0x3E12_4925;
const K5: u32 = 0x3E4C_CCCD;
/// §3.4: `LUM` = (0.2125/0.7154, 1, 0.0721/0.7154) and `LINV`, as the `.data` words hold them.
const LUM: [u32; 3] = [0x3E98_1530, 0x3F80_0000, 0x3DCE_6734];
const LINV: [u32; 3] = [0x4057_762E, 0x3F80_0000, 0x411E_C1DD];
/// §3.5's constants: `FLT_MIN`, `1/4096`, `ε` = (0.25/64)².
const FLT_MIN: u32 = 0x0080_0000;
const INV_4096: u32 = 0x3980_0000;
const EPSILON: u32 = 0x3780_0000;
/// §3.7.2's `1/256` and `1/64`.
const INV_256: u32 = 0x3B80_0000;
const INV_64: u32 = 0x3C80_0000;
/// §3.7.2 OptimizeAlpha's tables: the 6-step fifths and the 8-step sevenths, whose `pD8` ends
/// in **8/7** (`0x3F924925`), not 1.
const PC6: [u32; 6] = [
    0x3F80_0000,
    0x3F4C_CCCD,
    0x3F19_999A,
    0x3ECC_CCCD,
    0x3E4C_CCCD,
    0,
];
const PD6: [u32; 6] = [
    0,
    0x3E4C_CCCD,
    0x3ECC_CCCD,
    0x3F19_999A,
    0x3F4C_CCCD,
    0x3F80_0000,
];
const PC8: [u32; 8] = [
    0x3F80_0000,
    0x3F5B_6DB7,
    0x3F36_DB6E,
    0x3F12_4925,
    0x3EDB_6DB7,
    0x3E92_4925,
    0x3E12_4925,
    0,
];
const PD8: [u32; 8] = [
    0,
    0x3E12_4925,
    0x3E92_4925,
    0x3EDB_6DB7,
    0x3F12_4925,
    0x3F36_DB6E,
    0x3F5B_6DB7,
    0x3F92_4925,
];

/// A binary32 constant, widened exactly.
fn k(bits: u32) -> f64 {
    f32::from_bits(bits) as f64
}

/// One ulp toward zero (a nonzero finite value).
#[inline(always)]
fn toward_zero(x: f64) -> f64 {
    if x == 0.0 {
        x
    } else {
        f64::from_bits(x.to_bits() - 1)
    }
}

/// §3.0 `f32(x)`: a `float` store, round to nearest.
#[inline(always)]
fn f32n(x: f64) -> f32 {
    x as f32
}

/// §3.0's round-toward-zero ops: `a ·z b`, `a +z b`, `a −z b`, `a /z b` (binary64, rounded toward
/// zero) and `f32z(x)` (a truncating `float` store). Every window below is generic over the arm
/// that computes them; the two arms answer the same value for every operand (item DXO1's map).
trait Rz: Copy {
    fn mulz(self, a: f64, b: f64) -> f64;
    fn addz(self, a: f64, b: f64) -> f64;
    fn subz(self, a: f64, b: f64) -> f64;
    fn divz(self, a: f64, b: f64) -> f64;
    fn f32z(self, x: f64) -> f32;
}

/// §3.0's construction, as the spec writes it: RZ binary64 from the correctly rounded `f64` op and
/// its exact error term (`f64::mul_add` / TwoSum), the truncating store from the nearest one.
#[derive(Clone, Copy)]
struct Emulated;

impl Rz for Emulated {
    /// `p = a·b; e = a.mul_add(b, −p)`; a nonzero `e` of the other sign steps `p` toward zero.
    #[inline(always)]
    fn mulz(self, a: f64, b: f64) -> f64 {
        let p = a * b;
        let e = a.mul_add(b, -p);
        if e != 0.0 && (e < 0.0) != (p < 0.0) {
            toward_zero(p)
        } else {
            p
        }
    }

    /// TwoSum's error term, same rule.
    #[inline(always)]
    fn addz(self, a: f64, b: f64) -> f64 {
        let s = a + b;
        let bb = s - a;
        let e = (a - (s - bb)) + (b - bb);
        if e != 0.0 && (e < 0.0) != (s < 0.0) {
            toward_zero(s)
        } else {
            s
        }
    }

    #[inline(always)]
    fn subz(self, a: f64, b: f64) -> f64 {
        self.addz(a, -b)
    }

    /// `q = a/b; r = (−q).mul_add(b, a)`; a nonzero `r` with `sign(r)·sign(b) ≠ sign(q)` steps `q`
    /// toward zero.
    #[inline(always)]
    fn divz(self, a: f64, b: f64) -> f64 {
        let q = a / b;
        let r = (-q).mul_add(b, a);
        if r != 0.0 && ((r < 0.0) != (b < 0.0)) != (q < 0.0) {
            toward_zero(q)
        } else {
            q
        }
    }

    /// `y = x as f32`; a `y` larger in magnitude than `x` steps one ulp toward zero.
    #[inline(always)]
    fn f32z(self, x: f64) -> f32 {
        let y = x as f32;
        if (y as f64).abs() > x.abs() {
            f32::from_bits(y.to_bits() - 1)
        } else {
            y
        }
    }
}

/// **Item DXO1 — the same ops as single instructions:** AVX-512's static rounding (`{rz-sae}`,
/// the EVEX rounding-control field = round toward zero) on the scalar `VMULSD` / `VADDSD` /
/// `VSUBSD` / `VDIVSD` and the `VCVTSD2SS` store. Each is IEEE 754's binary64 (binary32) operation
/// under roundTowardZero — the value §3.0's construction computes — with the rounding taken from
/// the instruction, so `MXCSR` and every op outside a window are untouched. The field is private:
/// [`HardRz::detect`] is the only constructor, and it answers `Some` only on a CPU (and OS) that
/// runs AVX-512F.
#[cfg(target_arch = "x86_64")]
#[derive(Clone, Copy)]
struct HardRz(());

#[cfg(target_arch = "x86_64")]
impl HardRz {
    fn detect() -> Option<HardRz> {
        std::arch::is_x86_feature_detected!("avx512f").then_some(HardRz(()))
    }
}

/// One `{rz-sae}` instruction `$op dst, a, b`. SAFETY (every use): a `HardRz` exists only when
/// `is_x86_feature_detected!("avx512f")` held, so the EVEX instruction is defined on this CPU; it
/// reads and writes only the named xmm registers (no memory, no stack, no flags, no `MXCSR`).
#[cfg(target_arch = "x86_64")]
macro_rules! rz_op {
    ($op:literal, $a:expr, $b:expr) => {{
        let o: f64;
        // SAFETY: see `rz_op!`.
        unsafe {
            core::arch::asm!(
                concat!($op, " {o}, {a}, {b}, {{rz-sae}}"),
                o = lateout(xmm_reg) o,
                a = in(xmm_reg) $a,
                b = in(xmm_reg) $b,
                options(pure, nomem, nostack, preserves_flags),
            );
        }
        o
    }};
}

#[cfg(target_arch = "x86_64")]
impl Rz for HardRz {
    #[inline(always)]
    fn mulz(self, a: f64, b: f64) -> f64 {
        rz_op!("vmulsd", a, b)
    }

    #[inline(always)]
    fn addz(self, a: f64, b: f64) -> f64 {
        rz_op!("vaddsd", a, b)
    }

    #[inline(always)]
    fn subz(self, a: f64, b: f64) -> f64 {
        rz_op!("vsubsd", a, b)
    }

    #[inline(always)]
    fn divz(self, a: f64, b: f64) -> f64 {
        rz_op!("vdivsd", a, b)
    }

    #[inline(always)]
    fn f32z(self, x: f64) -> f32 {
        let o: f32;
        // SAFETY: see `rz_op!`.
        unsafe {
            core::arch::asm!(
                "vcvtsd2ss {o}, {x}, {x}, {{rz-sae}}",
                o = lateout(xmm_reg) o,
                x = in(xmm_reg) x,
                options(pure, nomem, nostack, preserves_flags),
            );
        }
        o
    }
}

/// §3.0 `int(x)`: `FISTP` under chop — truncate toward zero.
fn int(x: f64) -> i32 {
    x as i32
}

/// The three DXT formats §3.7 encodes (DXT2 / DXT4 are not specified — §5).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Dxt {
    Dxt1,
    Dxt3,
    Dxt5,
}

impl Dxt {
    /// The record's `PixelFormatID` (`dat/texture.md` §3.5) → the codec, `None` for any other
    /// format (DXT2 / DXT4 included).
    pub fn from_format(id: u32) -> Option<Dxt> {
        match id {
            0x3154_5844 => Some(Dxt::Dxt1),
            0x3354_5844 => Some(Dxt::Dxt3),
            0x3554_5844 => Some(Dxt::Dxt5),
            _ => None,
        }
    }

    /// Bytes per 4×4 block.
    pub fn block_bytes(self) -> usize {
        match self {
            Dxt::Dxt1 => 8,
            Dxt::Dxt3 | Dxt::Dxt5 => 16,
        }
    }

    /// A `w × h` level's byte length: `⌈w/4⌉·⌈h/4⌉` blocks.
    pub fn level_bytes(self, w: u32, h: u32) -> usize {
        w.div_ceil(4) as usize * h.div_ceil(4) as usize * self.block_bytes()
    }
}

/// One texel as D3DX holds it: `D3DXCOLOR` (`float r, g, b, a`).
type Texel = [f32; 4];

/// §3.1 `Decode565`: no shift-replicate, no /255; `a = 1`.
fn decode565(w: u16) -> Texel {
    let w = w as u32;
    [
        f32n(((w >> 11) & 31) as f64 * k(K31)),
        f32n(((w >> 5) & 63) as f64 * k(K63)),
        f32n((w & 31) as f64 * k(K31)),
        1.0,
    ]
}

/// §3.1 `DecodeColour` — DecodeDXT1, and the colour half of DXT3 / DXT5 with the SAME
/// 3-colour rule.
fn decode_colour(b: &[u8]) -> [Texel; 16] {
    let w0 = u16::from_le_bytes([b[0], b[1]]);
    let w1 = u16::from_le_bytes([b[2], b[3]]);
    let c0 = decode565(w0);
    let c1 = decode565(w1);
    let mut c2 = [0f32; 4];
    let mut c3 = [0f32; 4];
    if w0 <= w1 {
        for ch in 0..4 {
            c2[ch] = f32n((c1[ch] as f64 - c0[ch] as f64) * 0.5 + c0[ch] as f64);
        }
        // c3 = transparent black.
    } else {
        for ch in 0..4 {
            let d = c1[ch] as f64 - c0[ch] as f64;
            c2[ch] = f32n(d * k(K13) + c0[ch] as f64);
            c3[ch] = if ch == 0 {
                f32n(d * k(K23) + c0[ch] as f64)
            } else {
                // g, b, a: the difference was stored to a float first.
                f32n(f32n(d) as f64 * k(K23) + c0[ch] as f64)
            };
        }
    }
    let palette = [c0, c1, c2, c3];
    let sel = u32::from_le_bytes([b[4], b[5], b[6], b[7]]);
    std::array::from_fn(|t| palette[((sel >> (2 * t)) & 3) as usize])
}

/// §3.1: one block of `kind` → its 16 texels, `t = 4·row + col`.
fn decode_block(kind: Dxt, b: &[u8]) -> [Texel; 16] {
    match kind {
        Dxt::Dxt1 => decode_colour(b),
        Dxt::Dxt3 => {
            let mut px = decode_colour(&b[8..16]);
            let lo = u32::from_le_bytes([b[0], b[1], b[2], b[3]]);
            let hi = u32::from_le_bytes([b[4], b[5], b[6], b[7]]);
            for (t, p) in px.iter_mut().enumerate() {
                let n = (if t < 8 { lo } else { hi }) >> (4 * (t & 7)) & 15;
                p[3] = f32n(n as f64 * k(K15));
            }
            px
        }
        Dxt::Dxt5 => {
            let mut px = decode_colour(&b[8..16]);
            let a0 = f32n(b[0] as f64 * k(K255));
            let a1 = f32n(b[1] as f64 * k(K255));
            let mut tab = [0f32; 8];
            tab[0] = a0;
            tab[1] = a1;
            if b[0] > b[1] {
                for i in 1..=6usize {
                    tab[i + 1] = f32n(((7 - i) as f64 * a0 as f64 + i as f64 * a1 as f64) * k(K7));
                }
            } else {
                for i in 1..=4usize {
                    tab[i + 1] = f32n(((5 - i) as f64 * a0 as f64 + i as f64 * a1 as f64) * k(K5));
                }
                tab[6] = 0.0;
                tab[7] = 1.0;
            }
            // The 48-bit LE integer at +2, read as 24 + 24.
            let lo = u32::from_le_bytes([b[2], b[3], b[4], 0]) as u64;
            let hi = u32::from_le_bytes([b[5], b[6], b[7], 0]) as u64;
            let bits = lo | hi << 24;
            for (t, p) in px.iter_mut().enumerate() {
                p[3] = tab[((bits >> (3 * t)) & 7) as usize];
            }
            px
        }
    }
}

/// §3.1 over a whole level: `w × h` texels, row-major (the block grid's texels past the edge
/// are not kept).
fn decode_level(kind: Dxt, w: u32, h: u32, bytes: &[u8]) -> Vec<Texel> {
    let (w, h) = (w as usize, h as usize);
    let (bw, bh) = (w.div_ceil(4), h.div_ceil(4));
    let bb = kind.block_bytes();
    let mut out = vec![[0f32; 4]; w * h];
    for by in 0..bh {
        for bx in 0..bw {
            let px = decode_block(kind, &bytes[(by * bw + bx) * bb..][..bb]);
            for row in 0..4 {
                for col in 0..4 {
                    let (x, y) = (bx * 4 + col, by * 4 + row);
                    if x < w && y < h {
                        out[y * w + x] = px[4 * row + col];
                    }
                }
            }
        }
    }
    out
}

/// §3.3 `BltBox2D`'s generic arm: the 2×2 average of a `w × h` level into
/// `max(1, w/2) × max(1, h/2)`, in the binary's addition order with its three float spills.
/// A 1-wide (1-high) source reads its one column (row) twice; an odd dimension > 1 never
/// reads its last column (row).
fn box_average(src: &[Texel], w: u32, h: u32) -> (u32, u32, Vec<Texel>) {
    let (ow, oh) = ((w / 2).max(1), (h / 2).max(1));
    let w = w as usize;
    let mut out = Vec::with_capacity(ow as usize * oh as usize);
    for y in 0..oh as usize {
        let (r0, r1) = if h == 1 { (0, 0) } else { (2 * y, 2 * y + 1) };
        for x in 0..ow as usize {
            let (c0, c1) = if w == 1 { (0, 0) } else { (2 * x, 2 * x + 1) };
            let p00 = src[r0 * w + c0];
            let p01 = src[r0 * w + c1];
            let p10 = src[r1 * w + c0];
            let p11 = src[r1 * w + c1];
            let v = |p: Texel, ch: usize| p[ch] as f64;
            let r = f32n(
                f32n(f32n(v(p01, 0) + v(p00, 0) + v(p10, 0)) as f64 + v(p11, 0)) as f64 * 0.25,
            );
            let g = f32n(f32n(v(p01, 1) + v(p00, 1) + v(p10, 1) + v(p11, 1)) as f64 * 0.25);
            let b = f32n((f32n(v(p01, 2) + v(p00, 2)) as f64 + v(p10, 2) + v(p11, 2)) * 0.25);
            let a = f32n(
                (f32n(f32n(v(p01, 3) + v(p00, 3)) as f64 + v(p10, 3)) as f64 + v(p11, 3)) * 0.25,
            );
            out.push([r, g, b, a]);
        }
    }
    (ow, oh, out)
}

/// §3.5 OptimizeRGB: the colour endpoints of `p` (§3.4's luminance-weighted `Q`) for `steps`
/// (3 or 4).
fn optimize_rgb<R: Rz>(r: R, p: &[[f32; 3]; 16], steps: usize) -> ([f32; 3], [f32; 3]) {
    let (pc, pd): (&[f64], &[f64]) = if steps == 3 {
        (&[1.0, 0.5, 0.0], &[0.0, 0.5, 1.0])
    } else {
        (&[1.0, k(K23), k(K13), 0.0], &[0.0, k(K13), k(K23), 1.0])
    };
    // 1. The min / max box, X seeded at LUM, strict per channel.
    let mut x: [f32; 3] = [
        f32::from_bits(LUM[0]),
        f32::from_bits(LUM[1]),
        f32::from_bits(LUM[2]),
    ];
    let mut y = [0f32; 3];
    for q in p {
        for ch in 0..3 {
            if q[ch] < x[ch] {
                x[ch] = q[ch];
            }
            if q[ch] > y[ch] {
                y[ch] = q[ch];
            }
        }
    }
    // 2.
    let ab_r = f32n(y[0] as f64 - x[0] as f64) as f64;
    let ab_g = f32n(y[1] as f64 - x[1] as f64) as f64;
    let ab_b = y[2] as f64 - x[2] as f64;
    let f_ab = (ab_b * ab_b + ab_g * ab_g) + ab_r * ab_r;
    if f_ab < k(FLT_MIN) {
        return (x, y);
    }
    let f_abf = f32n(f_ab);
    let inv = 1.0 / f_ab;
    let dir = [
        f32n(ab_r * inv) as f64,
        f32n(ab_g * inv) as f64,
        f32n(inv * ab_b) as f64,
    ];
    let mid: [f64; 3] = std::array::from_fn(|ch| f32n((y[ch] as f64 + x[ch] as f64) * 0.5) as f64);
    // 3. The four diagonals; f0 stays in the register.
    let mut f0 = 0f64;
    let (mut f1, mut f2, mut f3) = (0f32, 0f32, 0f32);
    for q in p {
        let pr = f32n((q[0] as f64 - mid[0]) * dir[0]) as f64;
        let pg = f32n((q[1] as f64 - mid[1]) * dir[1]) as f64;
        let pb = (q[2] as f64 - mid[2]) * dir[2];
        let u = (pg + pb) + pr;
        f0 += u * u;
        let u = (pg + pr) - pb;
        f1 = f32n(u * u + f1 as f64);
        let rg = pr - pg;
        let u = rg + pb;
        f2 = f32n(u * u + f2 as f64);
        let u = rg - pb;
        f3 = f32n(u * u + f3 as f64);
    }
    let mut best = 0;
    let mut cur = f0;
    for (kk, f) in [f1, f2, f3].into_iter().enumerate() {
        if cur < f as f64 {
            cur = f as f64;
            best = kk + 1;
        }
    }
    if best & 2 != 0 {
        std::mem::swap(&mut x[1], &mut y[1]);
    }
    if best & 1 != 0 {
        std::mem::swap(&mut x[2], &mut y[2]);
    }
    // 4.
    if (f_abf as f64) < k(INV_4096) {
        return (x, y);
    }
    // 5. The Newton passes — a round-toward-zero window.
    let f_steps = (steps - 1) as f64;
    for _ in 0..8 {
        let mut s = [[0f32; 3]; 4];
        for (kk, row) in s.iter_mut().enumerate().take(steps) {
            for ch in 0..3 {
                row[ch] = r.f32z(r.addz(x[ch] as f64 * pc[kk], y[ch] as f64 * pd[kk]));
            }
        }
        let dr = r.subz(y[0] as f64, x[0] as f64);
        let dg = r.f32z(r.subz(y[1] as f64, x[1] as f64)) as f64;
        let db = r.subz(y[2] as f64, x[2] as f64);
        let len = r.addz(r.addz(r.mulz(db, db), r.mulz(dg, dg)), r.mulz(dr, dr));
        if len < k(INV_4096) {
            break;
        }
        let sc = r.divz(f_steps, len);
        let d = [
            r.f32z(r.mulz(sc, dr)) as f64,
            r.f32z(r.mulz(dg, sc)) as f64,
            r.f32z(r.mulz(sc, db)) as f64,
        ];
        let (mut d2x, mut d2y) = (0f32, 0f32);
        let (mut dx, mut dy) = ([0f32; 3], [0f32; 3]);
        for q in p {
            let (qr, qg, qb) = (q[0] as f64, q[1] as f64, q[2] as f64);
            let dot = r.addz(
                r.addz(
                    r.mulz(r.subz(qg, x[1] as f64), d[1]),
                    r.mulz(r.subz(qr, x[0] as f64), d[0]),
                ),
                r.mulz(r.subz(qb, x[2] as f64), d[2]),
            );
            // No `dot <= 0` guard (§3.6): a negative index never occurs on a retail record; a
            // non-retail one meeting it takes k = 0, as §4 allows.
            let kk = if dot < f_steps {
                int(r.f32z(r.addz(r.f32z(dot) as f64, 0.5)) as f64).max(0) as usize
            } else {
                steps - 1
            };
            let er = r.subz(s[kk][0] as f64, qr);
            let eg = r.f32z(r.subz(s[kk][1] as f64, qg)) as f64;
            let eb = r.subz(s[kk][2] as f64, qb);
            let fc = pc[kk] * 0.125;
            let fd = pd[kk] * 0.125;
            d2x = r.f32z(r.addz(r.mulz(fc, pc[kk]), d2x as f64));
            dx = [
                r.f32z(r.addz(r.mulz(fc, er), dx[0] as f64)),
                r.f32z(r.addz(r.mulz(fc, eg), dx[1] as f64)),
                r.f32z(r.addz(r.mulz(fc, eb), dx[2] as f64)),
            ];
            d2y = r.f32z(r.addz(r.mulz(fd, pd[kk]), d2y as f64));
            dy = [
                r.f32z(r.addz(r.mulz(fd, er), dy[0] as f64)),
                r.f32z(r.addz(r.mulz(eg, fd), dy[1] as f64)),
                r.f32z(r.addz(r.mulz(fd, eb), dy[2] as f64)),
            ];
        }
        if d2x > 0.0 {
            let f = r.divz(-1.0, d2x as f64);
            x = [
                r.f32z(r.addz(r.mulz(dx[0] as f64, f), x[0] as f64)),
                r.f32z(r.addz(r.mulz(dx[1] as f64, f), x[1] as f64)),
                r.f32z(r.addz(r.mulz(f, dx[2] as f64), x[2] as f64)),
            ];
        }
        if d2y > 0.0 {
            let f = r.divz(-1.0, d2y as f64);
            y = [
                r.f32z(r.addz(r.mulz(dy[0] as f64, f), y[0] as f64)),
                r.f32z(r.addz(r.mulz(dy[1] as f64, f), y[1] as f64)),
                r.f32z(r.addz(r.mulz(f, dy[2] as f64), y[2] as f64)),
            ];
        }
        let eps = k(EPSILON);
        if dx
            .iter()
            .chain(dy.iter())
            .all(|&v| r.mulz(v as f64, v as f64) < eps)
        {
            break;
        }
    }
    (x, y)
}

/// §3.4 step 5 `Encode565`: clamp to [0, 1], then (chop) `int(r.f32z(v·31 + 0.5))` per channel.
fn encode565<R: Rz>(r: R, v: [f32; 3]) -> u16 {
    let c = |x: f32| {
        if x < 0.0 {
            0.0
        } else if x > 1.0 {
            1.0
        } else {
            x as f64
        }
    };
    let q = |x: f32, n: f64| int(r.f32z(r.addz(r.mulz(c(x), n), 0.5)) as f64) as u32;
    let (r5, g6, b5) = (q(v[0], 31.0), q(v[1], 63.0), q(v[2], 31.0));
    (r5 << 11 | g6 << 5 | b5) as u16
}

/// §3.4 EncodeBC1 — the colour half of every block. `colour_key` is DXT1's 1, DXT3 / DXT5's 0;
/// the dither argument is 0 on the mip path (§3.2) and has no arm here.
fn encode_bc1<R: Rz>(r: R, px: &[Texel; 16], colour_key: bool) -> [u8; 8] {
    let lum = [k(LUM[0]), k(LUM[1]), k(LUM[2])];
    let linv = [k(LINV[0]), k(LINV[1]), k(LINV[2])];
    // 1.
    let steps = if colour_key {
        let n = px.iter().filter(|p| p[3] < 0.5).count();
        if n == 16 {
            return [0x00, 0x00, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF];
        }
        if n > 0 {
            3
        } else {
            4
        }
    } else {
        4
    };
    // 2. Quantise — a round-toward-zero window.
    let mut q = [[0f32; 3]; 16];
    for (t, p) in px.iter().enumerate() {
        let qr = int(r.f32z(r.addz(r.mulz(p[0] as f64, 31.0), 0.5)) as f64);
        let qg = int(r.f32z(r.addz(r.mulz(p[1] as f64, 63.0), 0.5)) as f64);
        let qb = int(r.f32z(r.addz(r.mulz(p[2] as f64, 31.0), 0.5)) as f64);
        q[t] = [
            r.f32z(r.mulz(r.f32z(r.mulz(qr as f64, k(K31))) as f64, lum[0])),
            r.f32z(r.mulz(r.f32z(r.mulz(qg as f64, k(K63))) as f64, lum[1])),
            // qb·K31 is NOT stored first.
            r.f32z(r.mulz(r.mulz(qb as f64, k(K31)), lum[2])),
        ];
    }
    // 3.
    let (a, b) = optimize_rgb(r, &q, steps);
    // 4.
    let c: [f32; 3] = std::array::from_fn(|ch| f32n(a[ch] as f64 * linv[ch]));
    let d: [f32; 3] = std::array::from_fn(|ch| f32n(b[ch] as f64 * linv[ch]));
    // 5.
    let wa = encode565(r, c);
    let wb = encode565(r, d);
    // 6.
    if steps == 4 && wa == wb {
        let [l0, l1] = wa.to_le_bytes();
        return [l0, l1, l0, l1, 0, 0, 0, 0];
    }
    // 7.
    let da = decode565(wa);
    let db = decode565(wb);
    let a2: [f32; 3] = std::array::from_fn(|ch| f32n(da[ch] as f64 * lum[ch]));
    let b2: [f32; 3] = std::array::from_fn(|ch| f32n(db[ch] as f64 * lum[ch]));
    // 8. 4 colours: c0 > c1; 3 colours: c0 <= c1 — the decoder's rule.
    let (c0, c1, s0, s1) = if (steps == 3) == (wa <= wb) {
        (wa, wb, a2, b2)
    } else {
        (wb, wa, b2, a2)
    };
    // 9. The interpolated steps are not read by the index loop (it projects); only the
    // difference is.
    let dd: [f64; 3] = std::array::from_fn(|ch| s1[ch] as f64 - s0[ch] as f64);
    let map: &[u32] = if steps == 3 {
        &[0, 2, 1]
    } else {
        &[0, 2, 3, 1]
    };
    // 10.
    let dr = f32n(dd[0]) as f64;
    let db_ = f32n(dd[2]) as f64;
    let dg = dd[1];
    let f_steps = (steps - 1) as f64;
    let scale = if wa != wb {
        f_steps / ((db_ * db_ + dg * dg) + dr * dr)
    } else {
        0.0
    };
    let dir = [
        f32n(dr * scale) as f64,
        f32n(scale * dg) as f64,
        f32n(scale * db_) as f64,
    ];
    // 11. The index — a round-toward-zero window; the RAW texels, weighted.
    let mut dw = 0u32;
    for p in px {
        let idx = if steps == 3 && p[3] < 0.5 {
            3
        } else {
            let cr = r.f32z(r.mulz(lum[0], p[0] as f64)) as f64;
            let cg = r.f32z(r.mulz(lum[1], p[1] as f64)) as f64;
            let cb = r.f32z(r.mulz(lum[2], p[2] as f64)) as f64;
            let dot = r.addz(
                r.addz(
                    r.mulz(r.subz(cb, s0[2] as f64), dir[2]),
                    r.mulz(r.subz(cg, s0[1] as f64), dir[1]),
                ),
                r.mulz(r.subz(cr, s0[0] as f64), dir[0]),
            );
            if dot <= 0.0 {
                0
            } else if dot >= f_steps {
                1
            } else {
                map[int(r.f32z(r.addz(dot, 0.5)) as f64) as usize]
            }
        };
        dw = idx << 30 | dw >> 2;
    }
    let mut out = [0u8; 8];
    out[0..2].copy_from_slice(&c0.to_le_bytes());
    out[2..4].copy_from_slice(&c1.to_le_bytes());
    out[4..8].copy_from_slice(&dw.to_le_bytes());
    out
}

/// §3.7.2 OptimizeAlpha: the DXT5 alpha endpoints of `p` for `steps` (6 or 8). The residual is
/// `point − step` — D3DX's sign, so each move goes the wrong way; the bounds keep it finite.
fn optimize_alpha<R: Rz>(r: R, p: &[f32; 16], steps: usize) -> (f32, f32) {
    // The tables widened once (the 6-step rows padded; only `k < steps` is read).
    let (mut pc, mut pd) = ([0f64; 8], [0f64; 8]);
    let (tc, td): (&[u32], &[u32]) = if steps == 6 {
        (&PC6, &PD6)
    } else {
        (&PC8, &PD8)
    };
    for kk in 0..steps {
        pc[kk] = k(tc[kk]);
        pd[kk] = k(td[kk]);
    }
    // 1.
    let (mut x, mut y) = (1f32, 0f32);
    if steps == 8 {
        for &v in p {
            if v < x {
                x = v;
            }
            if v > y {
                y = v;
            }
        }
    } else {
        for &v in p {
            if v < x && v > 0.0 {
                x = v;
            }
            if v > y && v < 1.0 {
                y = v;
            }
        }
        if x == y {
            y = 1.0;
        }
    }
    // 2. A round-toward-zero window.
    let f_steps = (steps - 1) as f64;
    for _ in 0..8 {
        let w = r.subz(y as f64, x as f64);
        if w < k(INV_256) {
            break;
        }
        let s = r.f32z(r.divz(f_steps, w)) as f64;
        let mut st = [0f64; 8];
        for kk in 0..steps {
            st[kk] = r.f32z(r.addz(y as f64 * pd[kk], x as f64 * pc[kk])) as f64;
        }
        let (mut dx, mut dy, mut d2x, mut d2y) = (0f32, 0f32, 0f32, 0f32);
        for &v in p {
            let v = v as f64;
            let dot = r.mulz(r.subz(v, x as f64), s);
            let kk = if !(dot > 0.0) {
                if steps == 6 && !(x as f64 * 0.5 < v) {
                    continue;
                }
                0
            } else if !(dot < f_steps) {
                if steps == 6 && r.mulz(r.addz(y as f64, 1.0), 0.5) <= v {
                    continue;
                }
                steps - 1
            } else {
                int(r.f32z(r.addz(dot, 0.5)) as f64) as usize
            };
            let e = r.subz(v, st[kk]);
            dx = r.f32z(r.addz(r.mulz(e, pc[kk]), dx as f64));
            d2x = r.f32z(r.addz(r.mulz(pc[kk], pc[kk]), d2x as f64));
            dy = r.f32z(r.addz(r.mulz(e, pd[kk]), dy as f64));
            d2y = r.f32z(r.addz(r.mulz(pd[kk], pd[kk]), d2y as f64));
        }
        if d2x > 0.0 {
            x = r.f32z(r.subz(x as f64, r.divz(dx as f64, d2x as f64)));
        }
        if d2y > 0.0 {
            y = r.f32z(r.subz(y as f64, r.divz(dy as f64, d2y as f64)));
        }
        if x > y {
            std::mem::swap(&mut x, &mut y);
        }
        if r.mulz(dx as f64, dx as f64) < k(INV_64) && r.mulz(dy as f64, dy as f64) < k(INV_64) {
            break;
        }
    }
    // 3. (nearest)
    (x.clamp(0.0, 1.0), y.clamp(0.0, 1.0))
}

/// §3.7.1 DXT3: the alpha nibbles (chop), then the colour half with no colour key.
fn encode_dxt3<R: Rz>(r: R, px: &[Texel; 16]) -> [u8; 16] {
    let mut dword = [0u32; 2];
    for (t, p) in px.iter().enumerate() {
        let q = int(r.f32z(r.addz(r.mulz(p[3] as f64, 15.0), 0.5)) as f64) as u32;
        dword[t >> 3] = dword[t >> 3] >> 4 | q.wrapping_shl(28);
    }
    let mut out = [0u8; 16];
    out[0..4].copy_from_slice(&dword[0].to_le_bytes());
    out[4..8].copy_from_slice(&dword[1].to_le_bytes());
    out[8..16].copy_from_slice(&encode_bc1(r, px, false));
    out
}

/// §3.7.2 DXT5: the alpha quantise (chop) with texel 0's RAW alpha seeding the min / max, the
/// colour half, the 6- or 8-step fit and the index loop.
fn encode_dxt5<R: Rz>(r: R, px: &[Texel; 16]) -> [u8; 16] {
    let mut out = [0u8; 16];
    // 1.
    let (mut f_min, mut f_max) = (px[0][3], px[0][3]);
    let mut fa = [0f32; 16];
    for (t, p) in px.iter().enumerate() {
        let q = int(r.f32z(r.addz(r.mulz(p[3] as f64, 255.0), 0.5)) as f64);
        let xv = q as f64 * k(K255);
        fa[t] = r.f32z(xv);
        if xv < f_min as f64 {
            f_min = r.f32z(xv);
        } else if xv > f_max as f64 {
            f_max = r.f32z(xv);
        }
    }
    // 2.
    out[8..16].copy_from_slice(&encode_bc1(r, px, false));
    // 3.
    if f_min == 1.0 {
        out[0] = 0xFF;
        out[1] = 0xFF;
        return out;
    }
    // 4.
    let steps = if f_min == 0.0 || f_max == 1.0 { 6 } else { 8 };
    // 5.
    let (a, b) = optimize_alpha(r, &fa, steps);
    // 6. (chop) the bytes; (nearest) their values.
    let ba = (int(r.f32z(r.addz(r.mulz(a as f64, 255.0), 0.5)) as f64) & 0xFF) as u8;
    let bb = (int(r.f32z(r.addz(r.mulz(b as f64, 255.0), 0.5)) as f64) & 0xFF) as u8;
    let av = ba as f64 * k(K255);
    let bv = bb as f64 * k(K255);
    // 7.
    if steps == 8 && ba == bb {
        out[0] = ba;
        out[1] = bb;
        return out;
    }
    let (s0, s1, map): (f64, f64, &[u32]) = if steps == 6 {
        out[0] = ba;
        out[1] = bb;
        (f32n(av) as f64, f32n(bv) as f64, &[0, 2, 3, 4, 5, 1])
    } else {
        out[0] = bb;
        out[1] = ba;
        (f32n(bv) as f64, f32n(av) as f64, &[0, 2, 3, 4, 5, 6, 7, 1])
    };
    // 8.
    let f_steps = (steps - 1) as f64;
    let scale = if s1 != s0 {
        f32n(f_steps / (s1 - s0)) as f64
    } else {
        0.0
    };
    // 9. A round-toward-zero window per half.
    for h in 0..2 {
        let mut dw = 0u32;
        for p in &px[8 * h..8 * h + 8] {
            let a = p[3] as f64;
            let dot = r.mulz(r.subz(a, s0), scale);
            let idx = if !(dot > 0.0) {
                if steps == 6 && !(s0 * 0.5 < a) {
                    6
                } else {
                    0
                }
            } else if !(dot < f_steps) {
                if steps == 6 && r.mulz(r.addz(s1, 1.0), 0.5) <= a {
                    7
                } else {
                    1
                }
            } else {
                map[int(r.f32z(r.addz(dot, 0.5)) as f64) as usize]
            };
            dw = idx << 21 | dw >> 3;
        }
        out[2 + 3 * h..5 + 3 * h].copy_from_slice(&dw.to_le_bytes()[..3]);
    }
    out
}

/// §3.7: one block of 16 texels → its encoded bytes, appended to `out`.
fn encode_block<R: Rz>(r: R, kind: Dxt, px: &[Texel; 16], out: &mut Vec<u8>) {
    match kind {
        Dxt::Dxt1 => out.extend_from_slice(&encode_bc1(r, px, true)),
        Dxt::Dxt3 => out.extend_from_slice(&encode_dxt3(r, px)),
        Dxt::Dxt5 => out.extend_from_slice(&encode_dxt5(r, px)),
    }
}

/// §3.2's block assembly over a `w × h` level of texels: 16 per block, `t = 4·row + col`; a
/// block past the right / bottom edge is completed by the fill map `{0, 0, 0, 1}` — each valid
/// row's missing columns first (ascending), then the missing rows. The RZ arm is chosen once per
/// level: the single-instruction one where the CPU has it, §3.0's construction everywhere else.
fn encode_level(kind: Dxt, w: u32, h: u32, texels: &[Texel]) -> Vec<u8> {
    #[cfg(target_arch = "x86_64")]
    if let Some(r) = HardRz::detect() {
        return encode_level_with(r, kind, w, h, texels);
    }
    encode_level_with(Emulated, kind, w, h, texels)
}

/// [`encode_level`] with its RZ arm.
fn encode_level_with<R: Rz>(r: R, kind: Dxt, w: u32, h: u32, texels: &[Texel]) -> Vec<u8> {
    const FILL: [usize; 4] = [0, 0, 0, 1];
    let (w, h) = (w as usize, h as usize);
    let (bw, bh) = (w.div_ceil(4), h.div_ceil(4));
    let mut out = Vec::with_capacity(bw * bh * kind.block_bytes());
    for by in 0..bh {
        for bx in 0..bw {
            let vc = (w - bx * 4).min(4);
            let vr = (h - by * 4).min(4);
            let mut px = [[0f32; 4]; 16];
            for row in 0..vr {
                for col in 0..vc {
                    px[4 * row + col] = texels[(by * 4 + row) * w + bx * 4 + col];
                }
                for col in vc..4 {
                    px[4 * row + col] = px[4 * row + FILL[col]];
                }
            }
            for row in vr..4 {
                for col in 0..4 {
                    px[4 * row + col] = px[4 * FILL[row] + col];
                }
            }
            encode_block(r, kind, &px, &mut out);
        }
    }
    out
}

/// One cascade step (`dat/texture.md` §3.6.1 (g), §4): level *i* from level *i−1*'s ENCODED
/// bytes — decoded (§3.1), box-averaged (§3.3), encoded (§3.2 + §3.7). Answers the new
/// level's `(width, height, bytes)`.
pub fn next_level(kind: Dxt, w: u32, h: u32, bytes: &[u8]) -> (u32, u32, Vec<u8>) {
    let texels = decode_level(kind, w, h, bytes);
    let (ow, oh, avg) = box_average(&texels, w, h);
    (ow, oh, encode_level(kind, ow, oh, &avg))
}

/// `dat/texture.md` §3.6.1 (i)'s cut `EPS` (`0x3727C5AC`, ≈ 1e-5): a weight at or below it is
/// not emitted.
const TRI_EPS: u32 = 0x3727_C5AC;

/// **Item MM9 — `dat/texture.md` §3.6.1 (i)'s `Table(N, M, wrap)`** (`FUN_005eec1f`): per source
/// index `u`, its `(destination index, f32 weight)` entries, in emission order. Every register op
/// is a binary64 op and every `f32(…)` a round-to-nearest store (`dat/dxt-codec.md` §3.0).
fn triangle_table(n: u32, m: u32, wrap: bool) -> Vec<Vec<(usize, f32)>> {
    let f_m = m as f64;
    let f_n = n as f32 as f64;
    let q = m as f64 / n as f64;
    let scale = q as f32 as f64;
    let inv = (0.5 / q) as f32 as f64;
    let eps = f32::from_bits(TRI_EPS);
    let mut cur: i64 = 0;
    let mut rows = Vec::with_capacity(n as usize);
    for u in 0..n as i64 {
        let mut row: Vec<(usize, f32)> = Vec::new();
        let mut acc: f32 = 0.0;
        for j in 0..2i64 {
            let src = (j + u) as f64 - 0.5;
            let mut p = src * scale;
            let mut dmin = p as f32 as f64;
            let mut dmax = (scale + p) as f32 as f64;
            if !wrap {
                if p < 0.0 {
                    p = 0.0;
                    dmin = 0.0;
                }
                if dmax > f_m {
                    dmax = f_m;
                }
            }
            // `floorf`, then `_ftol2`.
            let mut k = (p as f32).floor() as i64;
            while (k as f64) < dmax {
                let mut d1 = (k + 1) as f64;
                let mut d0 = k as f64;
                let t = if k < 0 {
                    k + m as i64
                } else if k >= m as i64 {
                    k - m as i64
                } else {
                    k
                };
                if t != cur {
                    if acc > eps {
                        row.push((cur as usize, acc));
                    }
                    acc = 0.0;
                    cur = t;
                }
                if d0 < dmin {
                    d0 = dmin;
                }
                if d1 > dmax {
                    d1 = dmax;
                }
                let mut w = if !wrap && src < 0.0 {
                    1.0
                } else if !wrap && !(src + 1.0 < f_n) {
                    0.0
                } else {
                    (d1 + d0) * inv - src
                };
                if j == 1 {
                    w = 1.0 - w;
                }
                acc = f32n((d1 - d0) * w + acc as f64);
                k += 1;
            }
        }
        if acc > eps {
            row.push((cur as usize, acc));
        }
        rows.push(row);
    }
    rows
}

/// **Item MM9 — `dat/texture.md` §3.6.1 (i)'s triangle resample** (`D3DXTex::CBlt::BltTriangle2D`,
/// the filter word `0x00070005`: no wrap on either axis): the `w × h` level's decode (§3.1), each
/// source texel spread by `TX = Table(w, w2)` × `TY = Table(h, h2)` into the `w2 × h2` result —
/// `out = f32(t · S + out)` with `t = wx · wy` exact, in source row order then `u` order then the
/// rows' entry order — each channel clamped to `[0, 1]` (the DXT codec's `CCodec +8` arm), then
/// encoded (§3.2 + §3.7). One step from the full-size level, never a cascade.
fn triangle_level(kind: Dxt, w: u32, h: u32, bytes: &[u8], w2: u32, h2: u32) -> Vec<u8> {
    let tx = triangle_table(w, w2, false);
    let ty = triangle_table(h, h2, false);
    let src = decode_level(kind, w, h, bytes);
    let w2u = w2 as usize;
    let mut out = vec![[0f32; 4]; w2u * h2 as usize];
    for (y, row_y) in ty.iter().enumerate() {
        let s_row = &src[y * w as usize..(y + 1) * w as usize];
        for (u, s) in s_row.iter().enumerate() {
            for &(d, wy) in row_y {
                for &(c, wx) in &tx[u] {
                    let t = wx as f64 * wy as f64;
                    let o = &mut out[d * w2u + c];
                    for ch in 0..4 {
                        o[ch] = f32n(t * s[ch] as f64 + o[ch] as f64);
                    }
                }
            }
        }
    }
    // Each finished row's clamp: x < 0 → 0, x ≥ 1 → 1 (a row's texels take no write after its
    // last source row, so clamping them all here is the same values).
    for o in &mut out {
        for v in o.iter_mut() {
            *v = v.clamp(0.0, 1.0);
        }
    }
    encode_level(kind, w2, h2, &out)
}

/// **Item MM9 — `dat/texture.md` §3.6.1 (i): the reduced level 0** of a `w × h` record's blocks at
/// `(w2, h2)` (from (a)), by the first arm of `CBlt::Blt`'s order that takes it: the same size →
/// the DAT's blocks copied (`BltSame`); each axis exactly halved (or 1 → 1) → one
/// decode → §3.3 box → encode (`BltBox2D`, [`next_level`]); any other ratio → the triangle
/// resample (`BltTriangle2D`). Always from the full-size level, in one step.
pub fn reduced_level0(kind: Dxt, w: u32, h: u32, bytes: &[u8], w2: u32, h2: u32) -> Vec<u8> {
    if (w2, h2) == (w, h) {
        return bytes.to_vec();
    }
    let halved = |n: u32, m: u32| m == n >> 1 || (n == 1 && m == 1);
    if halved(w, w2) && halved(h, h2) {
        return next_level(kind, w, h, bytes).2;
    }
    triangle_level(kind, w, h, bytes, w2, h2)
}

/// The record's chain: `levels` levels (`dat/texture.md` §3.6.1 (b), ≤ 4), level 0 = `level0`
/// byte for byte, each later one made from the one just made.
pub fn chain(kind: Dxt, w: u32, h: u32, level0: &[u8], levels: u32) -> Vec<Vec<u8>> {
    let mut out = vec![level0.to_vec()];
    let (mut cw, mut ch) = (w, h);
    for _ in 1..levels {
        let (nw, nh, next) = next_level(kind, cw, ch, out.last().expect("level 0"));
        out.push(next);
        (cw, ch) = (nw, nh);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn portal() -> Option<crate::Container<crate::container::DatFile>> {
        let install = std::env::var("AC_INSTALL").ok()?;
        crate::Container::open(&std::path::Path::new(&install).join("client_portal.dat")).ok()
    }

    /// SHA-256 (FIPS 180-4), for the §7 digests — no dependency.
    fn sha256(data: &[u8]) -> [u8; 32] {
        const K: [u32; 64] = [
            0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
            0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
            0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
            0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
            0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
            0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
            0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
            0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
            0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
            0xc67178f2,
        ];
        let mut hs: [u32; 8] = [
            0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
            0x5be0cd19,
        ];
        let mut msg = data.to_vec();
        msg.push(0x80);
        while msg.len() % 64 != 56 {
            msg.push(0);
        }
        msg.extend_from_slice(&((data.len() as u64) * 8).to_be_bytes());
        for chunk in msg.chunks(64) {
            let mut w = [0u32; 64];
            for i in 0..16 {
                w[i] = u32::from_be_bytes(chunk[4 * i..4 * i + 4].try_into().unwrap());
            }
            for i in 16..64 {
                let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
                let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
                w[i] = w[i - 16]
                    .wrapping_add(s0)
                    .wrapping_add(w[i - 7])
                    .wrapping_add(s1);
            }
            let mut v = hs;
            for i in 0..64 {
                let s1 = v[4].rotate_right(6) ^ v[4].rotate_right(11) ^ v[4].rotate_right(25);
                let ch = (v[4] & v[5]) ^ (!v[4] & v[6]);
                let t1 = v[7]
                    .wrapping_add(s1)
                    .wrapping_add(ch)
                    .wrapping_add(K[i])
                    .wrapping_add(w[i]);
                let s0 = v[0].rotate_right(2) ^ v[0].rotate_right(13) ^ v[0].rotate_right(22);
                let maj = (v[0] & v[1]) ^ (v[0] & v[2]) ^ (v[1] & v[2]);
                let t2 = s0.wrapping_add(maj);
                v = [
                    t1.wrapping_add(t2),
                    v[0],
                    v[1],
                    v[2],
                    v[3].wrapping_add(t1),
                    v[4],
                    v[5],
                    v[6],
                ];
            }
            for i in 0..8 {
                hs[i] = hs[i].wrapping_add(v[i]);
            }
        }
        let mut out = [0u8; 32];
        for i in 0..8 {
            out[4 * i..4 * i + 4].copy_from_slice(&hs[i].to_be_bytes());
        }
        out
    }

    fn hex(b: &[u8]) -> String {
        b.iter().map(|x| format!("{x:02x}")).collect()
    }

    /// **`dat/dxt-codec.md` §7's worked rows — CONFIRMED (A·R449: `d3dx9_24.dll` and
    /// `d3dx9_31.dll` write the same bytes; every level of all 2,103 retail DXT records matched
    /// the spec, 6,309 / 6,309).** The module run on the three records' level 0 (read from
    /// `$AC_INSTALL`'s `client_portal.dat`, the 2015 set): each level's SHA-256 (first 16 hex)
    /// and its block (0,0). Skipped without `$AC_INSTALL`.
    #[test]
    fn section_7_worked_rows() {
        let Some(mut p) = portal() else {
            return;
        };
        type Row = (usize, &'static str, &'static str);
        let records: [(u32, Dxt, &[Row]); 3] = [
            (
                0x0600_3C97,
                Dxt::Dxt1,
                &[
                    (0, "d24e6b8a1ae5ba96", "8120675aaa6a6262"),
                    (1, "2999cc2bfc538478", "7194a220bf8df555"),
                    (2, "66e217160f52e019", "a86a0008b2bfff55"),
                    (3, "b17708a99a4c314c", "c76a82102f555fba"),
                ],
            ),
            (
                0x0600_6992,
                Dxt::Dxt3,
                &[
                    (1, "414a5ec60b822d6b", "ffffffffffffffff0c63c7398989fdbd"),
                    (2, "ae1e9a0a5199aeac", "ffffffffffffffffaa524529022aaa56"),
                    (3, "0a1852a0d64203bc", "ffffffff4d440b00694a210800aa5757"),
                ],
            ),
            (
                0x0600_3789,
                Dxt::Dxt5,
                &[
                    (1, "930ea4702ed9b827", "ffff00000000000065310429f0f05050"),
                    (2, "0513f3ece6ccbaa7", "ffff000000000000a641c3208ebefefe"),
                    (3, "c44af1c8467ecca3", "ffff0000000000006539e320f27ef676"),
                ],
            ),
        ];
        for (did, kind, rows) in records {
            let e = p.lookup(ac_types::DataId(did)).unwrap().unwrap();
            let rs = crate::texture::RenderSurface::parse(&p.read(&e).unwrap()).unwrap();
            assert_eq!(Dxt::from_format(rs.format.id), Some(kind), "{did:#010x}");
            let levels = chain(kind, rs.width, rs.height, &rs.data, 4);
            for &(level, sha, block) in rows {
                let bytes = &levels[level];
                let got_sha = &hex(&sha256(bytes))[..16];
                let got_block = hex(&bytes[..kind.block_bytes()]);
                assert_eq!(
                    (got_sha, got_block.as_str()),
                    (sha, block),
                    "{did:#010x} level {level}"
                );
            }
        }
    }
}

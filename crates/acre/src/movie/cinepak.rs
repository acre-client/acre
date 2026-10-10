//! The Cinepak (`cvid`) decoder as `turbine_logo_ac.avi` uses it — `media/cinepak.md`
//! (A·R281), §3.8's order: per frame the 10-byte header; per strip the 12-byte header, the
//! relative-y placement, the codebook inheritance on flag bit 0 = 0; per chunk a full or
//! selective codebook load (12-bit entries) or a vector chunk (0x30 / 0x31 / 0x32) into a
//! persistent RGB frame buffer; the pad byte skipped. Big-endian throughout (§3). Only what
//! the file uses is built (§1: no 8-bit books, no absolute strip y, no palette).

/// One codebook entry: a 2×2 luma patch (top-left, top-right, bottom-left, bottom-right)
/// and one signed U / V (§3.4).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Entry {
    pub y: [u8; 4],
    pub u: i8,
    pub v: i8,
}

/// One strip index's two books, kept across frames (§3.3).
#[derive(Debug, Clone)]
pub struct Books {
    pub v4: [Entry; 256],
    pub v1: [Entry; 256],
}

impl Default for Books {
    fn default() -> Self {
        Books {
            v4: [Entry::default(); 256],
            v1: [Entry::default(); 256],
        }
    }
}

/// §3.6: `R = Y + 2V`, `G = Y − trunc(U/2) − V`, `B = Y + 2U`, each clamped to 0..255 —
/// Rust's `/` on integers truncates toward zero, as the rule requires.
pub fn yuv_to_rgb(y: u8, u: i8, v: i8) -> [u8; 3] {
    let (y, u, v) = (i32::from(y), i32::from(u), i32::from(v));
    let c = |x: i32| x.clamp(0, 255) as u8;
    [c(y + 2 * v), c(y - u / 2 - v), c(y + 2 * u)]
}

fn be16(b: &[u8], at: usize) -> Result<usize, String> {
    b.get(at..at + 2)
        .map(|s| usize::from(u16::from_be_bytes([s[0], s[1]])))
        .ok_or_else(|| format!("short read at {at}"))
}

fn be24(b: &[u8], at: usize) -> Result<usize, String> {
    b.get(at..at + 3)
        .map(|s| (usize::from(s[0]) << 16) | (usize::from(s[1]) << 8) | usize::from(s[2]))
        .ok_or_else(|| format!("short read at {at}"))
}

fn be32(b: &[u8], at: usize) -> Result<u32, String> {
    b.get(at..at + 4)
        .map(|s| u32::from_be_bytes([s[0], s[1], s[2], s[3]]))
        .ok_or_else(|| format!("short read at {at}"))
}

fn entry(b: &[u8], at: usize) -> Result<Entry, String> {
    let s = b
        .get(at..at + 6)
        .ok_or_else(|| format!("short entry at {at}"))?;
    Ok(Entry {
        y: [s[0], s[1], s[2], s[3]],
        u: s[4] as i8,
        v: s[5] as i8,
    })
}

/// The decoder: §3.8 step 1's state.
#[derive(Debug, Clone)]
pub struct Cinepak {
    pub width: usize,
    pub height: usize,
    /// One book pair per strip index (this file: 3).
    pub strips: Vec<Books>,
    /// The persistent frame buffer, RGB24, rows top-down (§3.1).
    pub rgb: Vec<u8>,
}

/// The mask-bit stream of §3.5: a 32-bit word read in place whenever a bit is needed and
/// the current word is spent; bits most-significant first.
struct Bits {
    word: u32,
    left: u32,
}

impl Bits {
    fn bit(&mut self, b: &[u8], at: &mut usize) -> Result<bool, String> {
        if self.left == 0 {
            self.word = be32(b, *at)?;
            *at += 4;
            self.left = 32;
        }
        self.left -= 1;
        Ok(self.word >> self.left & 1 != 0)
    }
}

impl Cinepak {
    pub fn new(width: usize, height: usize) -> Cinepak {
        Cinepak {
            width,
            height,
            strips: Vec::new(),
            rgb: vec![0; width * height * 3],
        }
    }

    /// Decode one `00dc` payload into [`Self::rgb`] (§3.8 step 2), in file order.
    pub fn decode_frame(&mut self, f: &[u8]) -> Result<(), String> {
        let flags = *f.first().ok_or("empty frame")?;
        let len = be24(f, 1)?;
        let strips = be16(f, 8)?;
        if len != f.len() {
            return Err(format!("frame length {len} ≠ chunk {}", f.len()));
        }
        if self.strips.len() < strips {
            self.strips.resize(strips, Books::default());
        }
        let mut at = 10;
        let mut y0 = 0usize;
        for i in 0..strips {
            let id = f[at];
            let slen = be24(f, at + 1)?;
            let (top, bottom) = (be16(f, at + 4)?, be16(f, at + 8)?);
            if !matches!(id, 0x10 | 0x11) {
                return Err(format!("strip {i}: id {id:#04x}"));
            }
            // §3.2's relative form: a zero top y starts at the previous strip's bottom and
            // runs the header's bottom y rows. The absolute form is not in the file.
            if top != 0 {
                return Err(format!("strip {i}: absolute top y {top} is not built"));
            }
            let (sy, sh) = (y0, bottom);
            y0 += bottom;
            // §3.3: flag bit 0 = 0 → strip i > 0 starts from strip i − 1's books.
            if flags & 1 == 0 && i > 0 {
                self.strips[i] = self.strips[i - 1].clone();
            }
            let send = at + slen;
            if send > f.len() {
                return Err(format!("strip {i} runs past the frame"));
            }
            let mut c = at + 12;
            while c + 4 <= send {
                let cid = f[c];
                let clen = be24(f, c + 1)?;
                if clen < 4 || c + clen > send {
                    return Err(format!("strip {i}: chunk {cid:#04x} length {clen}"));
                }
                let body = &f[c + 4..c + clen];
                match cid {
                    0x20 => self.load_full(i, true, body)?,
                    0x22 => self.load_full(i, false, body)?,
                    0x21 => self.load_selective(i, true, body)?,
                    0x23 => self.load_selective(i, false, body)?,
                    0x30..=0x32 => {
                        let used = self.vectors(i, cid, body, sy, sh)?;
                        // §3.2: a residue of 0 or exactly 1 (the pad byte) and nothing else.
                        if body.len() - used > 1 {
                            return Err(format!(
                                "strip {i}: vector chunk {cid:#04x} leaves {} bytes",
                                body.len() - used
                            ));
                        }
                    }
                    _ => return Err(format!("strip {i}: chunk id {cid:#04x} is not built")),
                }
                c += clen;
            }
            at = send;
        }
        Ok(())
    }

    /// §3.4 full load: entries 0, 1, 2 … until the payload runs out (or 256); the rest KEPT.
    fn load_full(&mut self, s: usize, v4: bool, b: &[u8]) -> Result<(), String> {
        let book = if v4 {
            &mut self.strips[s].v4
        } else {
            &mut self.strips[s].v1
        };
        for (i, e) in b.chunks_exact(6).take(256).enumerate() {
            book[i] = entry(e, 0)?;
        }
        Ok(())
    }

    /// §3.4 selective load: a u32 mask at every multiple of 32, bits MSB first, a 1 reads an
    /// entry into index i; stop when the payload is exhausted.
    fn load_selective(&mut self, s: usize, v4: bool, b: &[u8]) -> Result<(), String> {
        let book = if v4 {
            &mut self.strips[s].v4
        } else {
            &mut self.strips[s].v1
        };
        let mut at = 0;
        let mut mask = 0u32;
        for (i, slot) in book.iter_mut().enumerate() {
            if i % 32 == 0 {
                if at + 4 > b.len() {
                    break;
                }
                mask = be32(b, at)?;
                at += 4;
            }
            if mask & (0x8000_0000 >> (i % 32)) != 0 {
                if at + 6 > b.len() {
                    break;
                }
                *slot = entry(b, at)?;
                at += 6;
            }
        }
        Ok(())
    }

    fn put(&mut self, x: usize, y: usize, e: Entry, q: usize) {
        let o = (y * self.width + x) * 3;
        self.rgb[o..o + 3].copy_from_slice(&yuv_to_rgb(e.y[q], e.u, e.v));
    }

    /// §3.5: the strip's 4×4 blocks in raster order. Answers the bytes consumed.
    fn vectors(
        &mut self,
        s: usize,
        cid: u8,
        b: &[u8],
        sy: usize,
        sh: usize,
    ) -> Result<usize, String> {
        let mut at = 0;
        let mut bits = Bits { word: 0, left: 0 };
        let (w, rows) = (self.width, sh);
        for by in (0..rows).step_by(4) {
            for bx in (0..w).step_by(4) {
                let v4 = match cid {
                    0x30 => bits.bit(b, &mut at)?,
                    0x31 => {
                        if !bits.bit(b, &mut at)? {
                            continue; // skipped: the previous frame's pixels stay
                        }
                        bits.bit(b, &mut at)?
                    }
                    _ => false, // 0x32: V1 only
                };
                let (x0, y0) = (bx, sy + by);
                if v4 {
                    let idx = b.get(at..at + 4).ok_or("short V4 indices")?;
                    let books = &self.strips[s];
                    let es = [
                        books.v4[usize::from(idx[0])],
                        books.v4[usize::from(idx[1])],
                        books.v4[usize::from(idx[2])],
                        books.v4[usize::from(idx[3])],
                    ];
                    at += 4;
                    // Quarters TL, TR, BL, BR; each its entry's own 2×2 patch.
                    for (qi, e) in es.iter().enumerate() {
                        let (qx, qy) = (x0 + (qi & 1) * 2, y0 + (qi >> 1) * 2);
                        for p in 0..4 {
                            self.put(qx + (p & 1), qy + (p >> 1), *e, p);
                        }
                    }
                } else {
                    let i = *b.get(at).ok_or("short V1 index")?;
                    at += 1;
                    let e = self.strips[s].v1[usize::from(i)];
                    // Each Y fills a 2×2 quarter; every pixel takes e's U and V.
                    for py in 0..4 {
                        for px in 0..4 {
                            let q = (py >> 1) * 2 + (px >> 1);
                            self.put(x0 + px, y0 + py, e, q);
                        }
                    }
                }
            }
        }
        Ok(at)
    }
}

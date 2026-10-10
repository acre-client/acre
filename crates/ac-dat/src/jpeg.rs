//! Baseline JFIF decode — `specs/dat/texture.md` §3.6's one open requirement.
//!
//! > **JPEG:** decoded by the bundled Intel JPEG Library at load; must yield 3
//! > channels (R8G8B8). A reimplementation needs a baseline JFIF decoder for
//! > these 79 records.
//!
//! This is that decoder. It is deliberately a *decoder*, not a dependency: the
//! rest of `ac-dat` reads its records with no crate outside `thiserror`, and a
//! JPEG the client cannot decode is a black screen, not a degraded one — the
//! character-selection background (`ui/frontend.md` §5.1.1) is a single 800×600
//! `CUSTOM_RAW_JPEG` and every pixel of that screen but the widgets comes out of
//! it.
//!
//! **Scope is baseline sequential Huffman, and everything else is an error**
//! rather than a silent approximation: progressive (SOF2), arithmetic coding
//! (SOF9/SOF10) and 12-bit precision are refused by name. Retail's 79 records
//! are baseline — the loader is the Intel JPEG Library at its default settings —
//! so a refusal here means the input is not one of them.
//!
//! **Two things here are choices, not readings**, and are named so they are not
//! mistaken for spec:
//!
//! - **Chroma upsampling is nearest-neighbour replication.** `texture.md` does
//!   not say which of IJL's upsamplers ran, and no capture pins a subsampled
//!   record's edge pixels. Replication is what a plain baseline decoder does;
//!   libjpeg's *fancy* (triangular) upsampling would differ by a few units on
//!   chroma edges. If a fidelity gate ever cares, this is the line to revisit.
//! - **The IDCT is a straightforward separable float transform.** Any conforming
//!   IDCT differs from any other by ±1 unit; that is inside the JPEG standard's
//!   own accuracy allowance and below what a colour-band gate can see.

use thiserror::Error;

#[derive(Debug, Error, PartialEq, Eq)]
pub enum JpegError {
    #[error("not a JFIF stream: no SOI marker")]
    NotJpeg,
    #[error("truncated at byte {0}")]
    Truncated(usize),
    #[error("unsupported: {0} — this decoder is baseline sequential only (§3.6)")]
    Unsupported(&'static str),
    #[error("bad {0}")]
    Malformed(&'static str),
    #[error("component {0} names quantization table {1}, which the stream never defined")]
    MissingQuantTable(u8, usize),
    #[error("scan names Huffman table {0} class {1}, which the stream never defined")]
    MissingHuffTable(usize, usize),
    #[error("no SOF: the stream defines no frame")]
    NoFrame,
    #[error("no SOS: the stream defines no scan")]
    NoScan,
}

type Result<T> = std::result::Result<T, JpegError>;

/// A decoded image: 8-bit samples, rows top-to-bottom, `components` channels
/// interleaved, no row padding. `components` is 1 (greyscale) or 3 (R8G8B8) —
/// §3.6's "must yield 3 channels" is the retail case, and a 1-component stream
/// is expanded by the caller if it wants RGB.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Image {
    pub width: u32,
    pub height: u32,
    pub components: usize,
    pub data: Vec<u8>,
}

impl Image {
    /// RGBA8 in the shape `DecodedImage::Rgba` wants — greyscale expanded,
    /// alpha fully opaque (a JPEG carries none).
    pub fn to_rgba(&self) -> Vec<u8> {
        let n = (self.width as usize) * (self.height as usize);
        let mut out = vec![0u8; n * 4];
        match self.components {
            1 => {
                for i in 0..n {
                    let v = self.data[i];
                    out[i * 4] = v;
                    out[i * 4 + 1] = v;
                    out[i * 4 + 2] = v;
                    out[i * 4 + 3] = 0xFF;
                }
            }
            _ => {
                for i in 0..n {
                    out[i * 4] = self.data[i * 3];
                    out[i * 4 + 1] = self.data[i * 3 + 1];
                    out[i * 4 + 2] = self.data[i * 3 + 2];
                    out[i * 4 + 3] = 0xFF;
                }
            }
        }
        out
    }
}

/// The stream's own dimensions, read from the SOF marker without decoding a
/// single block.
///
/// `texture.md` §4: a RAW_JPEG record stores width = height = 0, so this is the
/// **only** place a JPEG surface's size comes from. A caller that needs to know
/// how big the picture is before deciding to decode it — a gate asserting
/// §5.1.1's 800×600 background, say — asks here.
pub fn dimensions(b: &[u8]) -> Result<(u32, u32)> {
    let mut p = start(b)?;
    loop {
        let (marker, seg, next) = segment(b, p)?;
        match marker {
            // SOF0/SOF1: baseline / extended sequential Huffman.
            0xC0 | 0xC1 => {
                if seg.len() < 5 {
                    return Err(JpegError::Malformed("SOF"));
                }
                // seg[0..2] is the length; then precision, height, width.
                return Ok((be16(seg, 5) as u32, be16(seg, 3) as u32));
            }
            0xC2 => return Err(JpegError::Unsupported("progressive JPEG (SOF2)")),
            0xC3 => return Err(JpegError::Unsupported("lossless JPEG (SOF3)")),
            0xC9..=0xCB => return Err(JpegError::Unsupported("arithmetic coding")),
            0xD9 => return Err(JpegError::NoFrame),
            _ => p = next,
        }
    }
}

/// Decode a complete baseline JFIF stream.
pub fn decode(b: &[u8]) -> Result<Image> {
    Decoder::new(b)?.run()
}

// ---------------------------------------------------------------------------
// Marker walking
// ---------------------------------------------------------------------------

fn be16(b: &[u8], at: usize) -> u16 {
    u16::from(b[at]) << 8 | u16::from(b[at + 1])
}

/// The offset just past SOI.
fn start(b: &[u8]) -> Result<usize> {
    if b.len() < 2 || b[0] != 0xFF || b[1] != 0xD8 {
        return Err(JpegError::NotJpeg);
    }
    Ok(2)
}

/// The marker at or after `p`, its payload (length bytes included, so index 0 is
/// the high byte of the length), and the offset of the next marker.
///
/// Markers may be preceded by any number of `0xFF` fill bytes, which is legal
/// and which retail streams do use between segments.
fn segment(b: &[u8], mut p: usize) -> Result<(u8, &[u8], usize)> {
    while p < b.len() && b[p] == 0xFF {
        p += 1;
    }
    if p >= b.len() {
        return Err(JpegError::Truncated(p));
    }
    let marker = b[p];
    p += 1;
    // The standalone markers carry no length.
    if marker == 0xD9 || (0xD0..=0xD7).contains(&marker) || marker == 0x01 {
        return Ok((marker, &[], p));
    }
    if p + 2 > b.len() {
        return Err(JpegError::Truncated(p));
    }
    let len = be16(b, p) as usize;
    if len < 2 || p + len > b.len() {
        return Err(JpegError::Truncated(p));
    }
    Ok((marker, &b[p..p + len], p + len))
}

// ---------------------------------------------------------------------------
// Huffman
// ---------------------------------------------------------------------------

/// One DHT table, in the canonical "counts per length + values" form the
/// standard stores, expanded into the min/max-code arrays a bit-at-a-time
/// decoder walks.
#[derive(Debug, Clone, Default)]
struct HuffTable {
    /// `mincode[l]` / `maxcode[l]` for code length `l + 1`; `maxcode` is −1 when
    /// no code of that length exists.
    mincode: [i32; 16],
    maxcode: [i32; 16],
    /// Index into `values` of the first code of length `l + 1`.
    valptr: [usize; 16],
    values: Vec<u8>,
}

impl HuffTable {
    fn build(counts: &[u8; 16], values: Vec<u8>) -> HuffTable {
        let mut t = HuffTable {
            values,
            ..Default::default()
        };
        let mut code: i32 = 0;
        let mut k = 0usize;
        for (l, &n) in counts.iter().enumerate() {
            t.valptr[l] = k;
            t.mincode[l] = code;
            code += i32::from(n);
            k += n as usize;
            t.maxcode[l] = if n == 0 { -1 } else { code - 1 };
            code <<= 1;
        }
        t
    }
}

/// The entropy-coded-segment bit reader: MSB first, `0xFF00` unstuffed, and a
/// marker treated as an endless run of zero bits (which is what lets a stream
/// whose last block needs a few more bits than it stored still decode).
struct BitReader<'a> {
    b: &'a [u8],
    p: usize,
    bits: u32,
    n: u32,
    /// Set once a non-stuffed marker has been reached.
    at_marker: bool,
}

impl<'a> BitReader<'a> {
    fn new(b: &'a [u8], p: usize) -> BitReader<'a> {
        BitReader {
            b,
            p,
            bits: 0,
            n: 0,
            at_marker: false,
        }
    }

    fn fill(&mut self) {
        while self.n <= 24 {
            let byte = if self.at_marker || self.p >= self.b.len() {
                0
            } else {
                let v = self.b[self.p];
                if v == 0xFF {
                    let next = self.b.get(self.p + 1).copied().unwrap_or(0xD9);
                    if next == 0x00 {
                        self.p += 2;
                        0xFF
                    } else {
                        // A real marker: stop consuming and feed zeroes.
                        self.at_marker = true;
                        0
                    }
                } else {
                    self.p += 1;
                    v
                }
            };
            self.bits |= u32::from(byte) << (24 - self.n);
            self.n += 8;
        }
    }

    fn bit(&mut self) -> u32 {
        if self.n == 0 {
            self.fill();
        }
        let v = self.bits >> 31;
        self.bits <<= 1;
        self.n -= 1;
        v
    }

    fn take(&mut self, count: u32) -> u32 {
        let mut v = 0;
        for _ in 0..count {
            v = (v << 1) | self.bit();
        }
        v
    }

    fn decode(&mut self, t: &HuffTable) -> Result<u8> {
        let mut code = self.bit() as i32;
        for l in 0..16 {
            if t.maxcode[l] >= 0 && code <= t.maxcode[l] {
                let i = t.valptr[l] + (code - t.mincode[l]) as usize;
                return t
                    .values
                    .get(i)
                    .copied()
                    .ok_or(JpegError::Malformed("Huffman code outside its table"));
            }
            code = (code << 1) | self.bit() as i32;
        }
        Err(JpegError::Malformed("Huffman code longer than 16 bits"))
    }

    /// The standard's `EXTEND`: `s` raw bits, sign-extended into the two ranges
    /// a JPEG magnitude category covers.
    fn receive_extend(&mut self, s: u8) -> i32 {
        if s == 0 {
            return 0;
        }
        let v = self.take(u32::from(s)) as i32;
        if v < (1 << (s - 1)) {
            v - (1 << s) + 1
        } else {
            v
        }
    }

    /// Skip to just past the next RSTn marker, and reset the bit buffer.
    fn restart(&mut self) {
        self.bits = 0;
        self.n = 0;
        self.at_marker = false;
        while self.p + 1 < self.b.len() {
            if self.b[self.p] == 0xFF && (0xD0..=0xD7).contains(&self.b[self.p + 1]) {
                self.p += 2;
                return;
            }
            self.p += 1;
        }
        self.p = self.b.len();
    }
}

// ---------------------------------------------------------------------------
// The frame
// ---------------------------------------------------------------------------

const ZIGZAG: [usize; 64] = [
    0, 1, 8, 16, 9, 2, 3, 10, 17, 24, 32, 25, 18, 11, 4, 5, 12, 19, 26, 33, 40, 48, 41, 34, 27, 20,
    13, 6, 7, 14, 21, 28, 35, 42, 49, 56, 57, 50, 43, 36, 29, 22, 15, 23, 30, 37, 44, 51, 58, 59,
    52, 45, 38, 31, 39, 46, 53, 60, 61, 54, 47, 55, 62, 63,
];

#[derive(Debug, Clone)]
struct Component {
    id: u8,
    /// Sampling factors.
    h: usize,
    v: usize,
    /// Quantization table selector.
    tq: usize,
    /// Huffman selectors, filled by SOS.
    td: usize,
    ta: usize,
    dc_pred: i32,
    /// The component's own sample plane, `stride` wide.
    stride: usize,
    rows: usize,
    plane: Vec<u8>,
}

struct Decoder<'a> {
    b: &'a [u8],
    qt: [Option<[u16; 64]>; 4],
    dc: [Option<HuffTable>; 4],
    ac: [Option<HuffTable>; 4],
    comps: Vec<Component>,
    width: u32,
    height: u32,
    hmax: usize,
    vmax: usize,
    restart_interval: usize,
    /// Set by an Adobe APP14 marker; transform 2 means YCCK/CMYK, which is not
    /// baseline RGB and is refused rather than guessed at.
    adobe_transform: Option<u8>,
}

impl<'a> Decoder<'a> {
    fn new(b: &'a [u8]) -> Result<Decoder<'a>> {
        start(b)?;
        Ok(Decoder {
            b,
            qt: Default::default(),
            dc: Default::default(),
            ac: Default::default(),
            comps: Vec::new(),
            width: 0,
            height: 0,
            hmax: 1,
            vmax: 1,
            restart_interval: 0,
            adobe_transform: None,
        })
    }

    fn run(mut self) -> Result<Image> {
        let mut p = start(self.b)?;
        let mut scanned = false;
        loop {
            let (marker, seg, next) = segment(self.b, p)?;
            match marker {
                0xD8 => p = next,
                0xC4 => {
                    self.read_dht(seg)?;
                    p = next;
                }
                0xDB => {
                    self.read_dqt(seg)?;
                    p = next;
                }
                0xDD => {
                    if seg.len() < 4 {
                        return Err(JpegError::Malformed("DRI"));
                    }
                    self.restart_interval = be16(seg, 2) as usize;
                    p = next;
                }
                0xC0 | 0xC1 => {
                    self.read_sof(seg)?;
                    p = next;
                }
                0xC2 => return Err(JpegError::Unsupported("progressive JPEG (SOF2)")),
                0xC3 | 0xC5 | 0xC6 | 0xC7 => {
                    return Err(JpegError::Unsupported("a non-sequential SOF"))
                }
                0xC9 | 0xCA | 0xCB | 0xCD | 0xCE | 0xCF => {
                    return Err(JpegError::Unsupported("arithmetic coding"))
                }
                0xEE => {
                    // APP14 "Adobe": the colour transform lives at offset 13 of
                    // the payload (2 length + 5 "Adobe" + 2 + 2 + 2).
                    if seg.len() >= 14 && &seg[2..7] == b"Adobe" {
                        self.adobe_transform = Some(seg[13]);
                    }
                    p = next;
                }
                0xDA => {
                    p = self.read_sos(seg, next)?;
                    scanned = true;
                }
                0xD9 => break,
                _ => p = next,
            }
            if p >= self.b.len() {
                break;
            }
        }
        if self.comps.is_empty() {
            return Err(JpegError::NoFrame);
        }
        if !scanned {
            return Err(JpegError::NoScan);
        }
        self.finish()
    }

    fn read_dqt(&mut self, seg: &[u8]) -> Result<()> {
        let mut i = 2;
        while i < seg.len() {
            let pq = seg[i] >> 4;
            let tq = (seg[i] & 0x0F) as usize;
            i += 1;
            if tq >= 4 {
                return Err(JpegError::Malformed("DQT table id"));
            }
            let mut t = [0u16; 64];
            for z in 0..64 {
                let v = match pq {
                    0 => {
                        if i >= seg.len() {
                            return Err(JpegError::Malformed("DQT"));
                        }
                        let v = u16::from(seg[i]);
                        i += 1;
                        v
                    }
                    1 => {
                        if i + 1 >= seg.len() {
                            return Err(JpegError::Malformed("DQT"));
                        }
                        let v = be16(seg, i);
                        i += 2;
                        v
                    }
                    _ => return Err(JpegError::Malformed("DQT precision")),
                };
                t[ZIGZAG[z]] = v;
            }
            self.qt[tq] = Some(t);
        }
        Ok(())
    }

    fn read_dht(&mut self, seg: &[u8]) -> Result<()> {
        let mut i = 2;
        while i < seg.len() {
            let class = (seg[i] >> 4) as usize;
            let id = (seg[i] & 0x0F) as usize;
            i += 1;
            if id >= 4 || class >= 2 {
                return Err(JpegError::Malformed("DHT selector"));
            }
            if i + 16 > seg.len() {
                return Err(JpegError::Malformed("DHT"));
            }
            let mut counts = [0u8; 16];
            counts.copy_from_slice(&seg[i..i + 16]);
            i += 16;
            let total: usize = counts.iter().map(|&c| c as usize).sum();
            if i + total > seg.len() {
                return Err(JpegError::Malformed("DHT values"));
            }
            let values = seg[i..i + total].to_vec();
            i += total;
            let t = HuffTable::build(&counts, values);
            if class == 0 {
                self.dc[id] = Some(t);
            } else {
                self.ac[id] = Some(t);
            }
        }
        Ok(())
    }

    fn read_sof(&mut self, seg: &[u8]) -> Result<()> {
        if seg.len() < 8 {
            return Err(JpegError::Malformed("SOF"));
        }
        if seg[2] != 8 {
            return Err(JpegError::Unsupported(
                "a sample precision other than 8 bits",
            ));
        }
        self.height = be16(seg, 3) as u32;
        self.width = be16(seg, 5) as u32;
        let n = seg[7] as usize;
        if n == 0 || n > 4 {
            return Err(JpegError::Malformed("SOF component count"));
        }
        if self.width == 0 || self.height == 0 {
            return Err(JpegError::Malformed("SOF dimensions"));
        }
        if seg.len() < 8 + n * 3 {
            return Err(JpegError::Malformed("SOF components"));
        }
        self.comps.clear();
        for c in 0..n {
            let o = 8 + c * 3;
            let h = (seg[o + 1] >> 4) as usize;
            let v = (seg[o + 1] & 0x0F) as usize;
            if !(1..=4).contains(&h) || !(1..=4).contains(&v) {
                return Err(JpegError::Malformed("SOF sampling factor"));
            }
            self.comps.push(Component {
                id: seg[o],
                h,
                v,
                tq: (seg[o + 2] & 0x0F) as usize,
                td: 0,
                ta: 0,
                dc_pred: 0,
                stride: 0,
                rows: 0,
                plane: Vec::new(),
            });
        }
        self.hmax = self.comps.iter().map(|c| c.h).max().unwrap_or(1);
        self.vmax = self.comps.iter().map(|c| c.v).max().unwrap_or(1);
        let mcus_x = (self.width as usize).div_ceil(8 * self.hmax);
        let mcus_y = (self.height as usize).div_ceil(8 * self.vmax);
        for c in &mut self.comps {
            c.stride = mcus_x * c.h * 8;
            c.rows = mcus_y * c.v * 8;
            c.plane = vec![0u8; c.stride * c.rows];
        }
        Ok(())
    }

    /// Decode one entropy-coded segment. Returns the offset of the marker that
    /// ended it, so `run` continues walking from there.
    fn read_sos(&mut self, seg: &[u8], data_at: usize) -> Result<usize> {
        if self.comps.is_empty() {
            return Err(JpegError::NoFrame);
        }
        if seg.len() < 3 {
            return Err(JpegError::Malformed("SOS"));
        }
        let ns = seg[2] as usize;
        if ns == 0 || seg.len() < 3 + ns * 2 + 3 {
            return Err(JpegError::Malformed("SOS"));
        }
        // A baseline stream has exactly one scan covering every component; a
        // scan naming fewer is the non-interleaved form this decoder does not
        // implement (retail's records do not use it).
        if ns != self.comps.len() {
            return Err(JpegError::Unsupported("a non-interleaved scan"));
        }
        let mut order: Vec<usize> = Vec::with_capacity(ns);
        for s in 0..ns {
            let o = 3 + s * 2;
            let id = seg[o];
            let idx = self
                .comps
                .iter()
                .position(|c| c.id == id)
                .ok_or(JpegError::Malformed("SOS component id"))?;
            self.comps[idx].td = (seg[o + 1] >> 4) as usize;
            self.comps[idx].ta = (seg[o + 1] & 0x0F) as usize;
            order.push(idx);
        }
        let mcus_x = (self.width as usize).div_ceil(8 * self.hmax);
        let mcus_y = (self.height as usize).div_ceil(8 * self.vmax);

        let mut r = BitReader::new(self.b, data_at);
        for c in &mut self.comps {
            c.dc_pred = 0;
        }
        let mut until_restart = self.restart_interval;
        for my in 0..mcus_y {
            for mx in 0..mcus_x {
                if self.restart_interval > 0 && until_restart == 0 {
                    r.restart();
                    for c in &mut self.comps {
                        c.dc_pred = 0;
                    }
                    until_restart = self.restart_interval;
                }
                for &ci in &order {
                    let (h, v, tq, td, ta) = {
                        let c = &self.comps[ci];
                        (c.h, c.v, c.tq, c.td, c.ta)
                    };
                    let q =
                        self.qt[tq].ok_or(JpegError::MissingQuantTable(self.comps[ci].id, tq))?;
                    for by in 0..v {
                        for bx in 0..h {
                            let dc = self.dc[td]
                                .as_ref()
                                .ok_or(JpegError::MissingHuffTable(td, 0))?;
                            let t = r.decode(dc)?;
                            let diff = r.receive_extend(t);
                            self.comps[ci].dc_pred += diff;
                            let mut block = [0i32; 64];
                            block[0] = self.comps[ci].dc_pred * i32::from(q[0]);
                            let ac = self.ac[ta]
                                .as_ref()
                                .ok_or(JpegError::MissingHuffTable(ta, 1))?;
                            let mut k = 1usize;
                            while k < 64 {
                                let rs = r.decode(ac)?;
                                let s = rs & 0x0F;
                                let run = (rs >> 4) as usize;
                                if s == 0 {
                                    if run != 15 {
                                        break; // EOB
                                    }
                                    k += 16;
                                    continue;
                                }
                                k += run;
                                if k >= 64 {
                                    return Err(JpegError::Malformed("AC coefficient index"));
                                }
                                let z = ZIGZAG[k];
                                block[z] = r.receive_extend(s) * i32::from(q[z]);
                                k += 1;
                            }
                            let ox = (mx * h + bx) * 8;
                            let oy = (my * v + by) * 8;
                            let stride = self.comps[ci].stride;
                            idct_into(&block, &mut self.comps[ci].plane, stride, ox, oy);
                        }
                    }
                }
                until_restart = until_restart.saturating_sub(1);
            }
        }
        // Walk forward to the marker that ends the scan, skipping stuffed
        // 0xFF00 and any restart markers the reader did not consume.
        let mut p = r.p.max(data_at);
        while p + 1 < self.b.len() {
            if self.b[p] == 0xFF {
                let m = self.b[p + 1];
                if m != 0x00 && !(0xD0..=0xD7).contains(&m) {
                    return Ok(p);
                }
            }
            p += 1;
        }
        Ok(self.b.len())
    }

    /// Upsample, colour-convert and crop to the frame's real size.
    fn finish(self) -> Result<Image> {
        let w = self.width as usize;
        let h = self.height as usize;
        let n = self.comps.len();
        if n == 2 || n > 3 {
            return Err(JpegError::Unsupported(
                "a component count other than 1 (greyscale) or 3 (YCbCr)",
            ));
        }
        if let Some(2) = self.adobe_transform {
            return Err(JpegError::Unsupported("an Adobe YCCK/CMYK transform"));
        }
        // A 3-component JFIF stream is YCbCr unless an Adobe marker says the
        // components are already RGB (transform 0 with component ids 'R','G','B').
        let already_rgb = n == 3
            && self.adobe_transform == Some(0)
            && self.comps[0].id == b'R'
            && self.comps[1].id == b'G'
            && self.comps[2].id == b'B';

        let sample = |c: &Component, x: usize, y: usize| -> u8 {
            // Nearest-neighbour chroma upsampling (see the module note).
            let sx = (x * c.h / self.hmax).min(c.stride.saturating_sub(1));
            let sy = (y * c.v / self.vmax).min(c.rows.saturating_sub(1));
            c.plane[sy * c.stride + sx]
        };

        let mut out = vec![0u8; w * h * if n == 1 { 1 } else { 3 }];
        for y in 0..h {
            for x in 0..w {
                if n == 1 {
                    out[y * w + x] = sample(&self.comps[0], x, y);
                    continue;
                }
                let a = f32::from(sample(&self.comps[0], x, y));
                let b = f32::from(sample(&self.comps[1], x, y));
                let c = f32::from(sample(&self.comps[2], x, y));
                let (r, g, bl) = if already_rgb {
                    (a, b, c)
                } else {
                    let cb = b - 128.0;
                    let cr = c - 128.0;
                    (
                        a + 1.402 * cr,
                        a - 0.344_136 * cb - 0.714_136 * cr,
                        a + 1.772 * cb,
                    )
                };
                let o = (y * w + x) * 3;
                out[o] = clamp8(r);
                out[o + 1] = clamp8(g);
                out[o + 2] = clamp8(bl);
            }
        }
        Ok(Image {
            width: self.width,
            height: self.height,
            components: if n == 1 { 1 } else { 3 },
            data: out,
        })
    }
}

fn clamp8(v: f32) -> u8 {
    if v <= 0.0 {
        0
    } else if v >= 255.0 {
        255
    } else {
        (v + 0.5) as u8
    }
}

/// A separable float IDCT of one dequantized 8×8 block, level-shifted by +128
/// and written into `plane` at (`ox`, `oy`).
fn idct_into(block: &[i32; 64], plane: &mut [u8], stride: usize, ox: usize, oy: usize) {
    // cos((2x+1) u pi / 16) * (u == 0 ? 1/sqrt2 : 1) / 2, precomputed once.
    const C: [[f32; 8]; 8] = idct_basis();
    let mut tmp = [0f32; 64];
    // Rows.
    for y in 0..8 {
        for x in 0..8 {
            let mut s = 0f32;
            for u in 0..8 {
                let v = block[y * 8 + u];
                if v != 0 {
                    s += v as f32 * C[x][u];
                }
            }
            tmp[y * 8 + x] = s;
        }
    }
    // Columns.
    for x in 0..8 {
        for (y, cy) in C.iter().enumerate() {
            let mut s = 0f32;
            for (u, c) in cy.iter().enumerate() {
                s += tmp[u * 8 + x] * c;
            }
            let v = clamp8(s + 128.0);
            let (px, py) = (ox + x, oy + y);
            if py * stride + px < plane.len() && px < stride {
                plane[py * stride + px] = v;
            }
        }
    }
}

/// `C[x][u]` — the IDCT basis, evaluated at compile time so the transform costs
/// no trig at run time.
const fn idct_basis() -> [[f32; 8]; 8] {
    // `const fn` cannot call `cos`, so the table is the standard one written
    // out: C[x][u] = alpha(u)/2 * cos((2x+1)u*pi/16), alpha(0)=1/sqrt(2).
    // Values are the exact IEEE-754 nearest doubles rounded to f32.
    [
        [
            0.353_553_38,
            0.490_392_64,
            0.461_939_77,
            0.415_734_8,
            0.353_553_38,
            0.277_785_12,
            0.191_341_71,
            0.097_545_16,
        ],
        [
            0.353_553_38,
            0.415_734_8,
            0.191_341_71,
            -0.097_545_16,
            -0.353_553_38,
            -0.490_392_64,
            -0.461_939_77,
            -0.277_785_12,
        ],
        [
            0.353_553_38,
            0.277_785_12,
            -0.191_341_71,
            -0.490_392_64,
            -0.353_553_38,
            0.097_545_16,
            0.461_939_77,
            0.415_734_8,
        ],
        [
            0.353_553_38,
            0.097_545_16,
            -0.461_939_77,
            -0.277_785_12,
            0.353_553_38,
            0.415_734_8,
            -0.191_341_71,
            -0.490_392_64,
        ],
        [
            0.353_553_38,
            -0.097_545_16,
            -0.461_939_77,
            0.277_785_12,
            0.353_553_38,
            -0.415_734_8,
            -0.191_341_71,
            0.490_392_64,
        ],
        [
            0.353_553_38,
            -0.277_785_12,
            -0.191_341_71,
            0.490_392_64,
            -0.353_553_38,
            -0.097_545_16,
            0.461_939_77,
            -0.415_734_8,
        ],
        [
            0.353_553_38,
            -0.415_734_8,
            0.191_341_71,
            0.097_545_16,
            -0.353_553_38,
            0.490_392_64,
            -0.461_939_77,
            0.277_785_12,
        ],
        [
            0.353_553_38,
            -0.490_392_64,
            0.461_939_77,
            -0.415_734_8,
            0.353_553_38,
            -0.277_785_12,
            0.191_341_71,
            -0.097_545_16,
        ],
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The basis table is written out rather than computed, so it is checked
    /// against the formula it claims to be — a mistyped constant would tint
    /// every decoded pixel and nothing else would notice.
    #[test]
    fn the_idct_basis_is_the_formula() {
        for x in 0..8usize {
            for u in 0..8usize {
                let alpha = if u == 0 { 1.0 / 2f64.sqrt() } else { 1.0 };
                let want = alpha / 2.0
                    * ((2.0 * x as f64 + 1.0) * u as f64 * std::f64::consts::PI / 16.0).cos();
                let got = f64::from(idct_basis()[x][u]);
                assert!(
                    (want - got).abs() < 1e-6,
                    "C[{x}][{u}]: want {want}, got {got}"
                );
            }
        }
    }

    /// A DC-only block is a flat block at `dc/8 + 128`.
    #[test]
    fn a_dc_only_block_is_flat() {
        let mut b = [0i32; 64];
        b[0] = 8 * 64; // 64 units of DC -> +64 over the level shift
        let mut plane = vec![0u8; 64];
        idct_into(&b, &mut plane, 8, 0, 0);
        assert!(plane.iter().all(|&v| v == plane[0]), "{plane:?}");
        assert_eq!(plane[0], 192);
    }

    /// `EXTEND`: category 1 is {−1, 1}, category 3 is {−7..−4, 4..7}.
    #[test]
    fn receive_extend_covers_both_halves_of_a_category() {
        // Bits 0,1 at category 1 -> -1, 1.
        let mut r = BitReader::new(&[0b0100_0000], 0);
        assert_eq!(r.receive_extend(1), -1);
        assert_eq!(r.receive_extend(1), 1);
        // Category 3: 000 -> -7, 111 -> 7, 100 -> 4 — both halves of the
        // range and the boundary between them.
        let mut r = BitReader::new(&[0b0001_1110, 0b0000_0000], 0);
        assert_eq!(r.receive_extend(3), -7);
        assert_eq!(r.receive_extend(3), 7);
        assert_eq!(r.receive_extend(3), 4);
    }

    /// `0xFF00` is a stuffed literal `0xFF`; a real marker feeds zeroes rather
    /// than running off the end.
    #[test]
    fn the_bit_reader_unstuffs_and_stops_at_a_marker() {
        let mut r = BitReader::new(&[0xFF, 0x00, 0xFF, 0xD9], 0);
        assert_eq!(r.take(8), 0xFF);
        assert_eq!(r.take(8), 0, "past the EOI marker the stream reads as zero");
        assert!(r.at_marker);
    }

    /// A canonical DHT: two codes of length 2, one of length 3.
    #[test]
    fn the_huffman_table_walks_canonical_codes() {
        let mut counts = [0u8; 16];
        counts[1] = 2; // two 2-bit codes: 00, 01
        counts[2] = 1; // one 3-bit code: 100
        let t = HuffTable::build(&counts, vec![0xAA, 0xBB, 0xCC]);
        let mut r = BitReader::new(&[0b0001_1000, 0x00], 0);
        assert_eq!(r.decode(&t).unwrap(), 0xAA); // 00
        assert_eq!(r.decode(&t).unwrap(), 0xBB); // 01
        assert_eq!(r.decode(&t).unwrap(), 0xCC); // 100
    }

    fn header(w: u16, h: u16, sof: u8) -> Vec<u8> {
        let mut v = vec![0xFF, 0xD8, 0xFF, sof, 0x00, 0x11, 0x08];
        v.extend_from_slice(&h.to_be_bytes());
        v.extend_from_slice(&w.to_be_bytes());
        v.push(3);
        for id in 1..=3u8 {
            v.extend_from_slice(&[id, 0x11, 0]);
        }
        v
    }

    /// §4: a RAW_JPEG record stores 0×0, so the size comes from the stream.
    #[test]
    fn dimensions_come_from_the_sof_marker() {
        assert_eq!(dimensions(&header(800, 600, 0xC0)).unwrap(), (800, 600));
        assert_eq!(dimensions(&[]), Err(JpegError::NotJpeg));
    }

    /// §3.6 is baseline; everything else is refused by name rather than
    /// approximated.
    #[test]
    fn progressive_and_arithmetic_are_refused_by_name() {
        assert_eq!(
            dimensions(&header(8, 8, 0xC2)),
            Err(JpegError::Unsupported("progressive JPEG (SOF2)"))
        );
        assert_eq!(
            dimensions(&header(8, 8, 0xC9)),
            Err(JpegError::Unsupported("arithmetic coding"))
        );
    }

    /// A complete, hand-built 8×8 greyscale stream: one DQT of all-ones, a DC
    /// table with the single code `0` -> category 2, an AC table whose single
    /// code `0` is EOB, and one MCU carrying DC diff `+2` (bits `01 10`).
    #[test]
    fn a_minimal_baseline_stream_decodes() {
        let mut v = vec![0xFF, 0xD8];
        // DQT, table 0, all coefficients 1.
        v.extend_from_slice(&[0xFF, 0xDB, 0x00, 0x43, 0x00]);
        v.extend(std::iter::repeat(1u8).take(64));
        // SOF0: 8x8, one component, 1x1 sampling, quant table 0.
        v.extend_from_slice(&[0xFF, 0xC0, 0x00, 0x0B, 0x08, 0, 8, 0, 8, 1, 1, 0x11, 0x00]);
        // DHT class 0 id 0: one 1-bit code -> value 2 (magnitude category 2).
        let mut dht = vec![0xFF, 0xC4, 0x00, 0x00, 0x00];
        let mut counts = [0u8; 16];
        counts[0] = 1;
        dht.extend_from_slice(&counts);
        dht.push(2);
        let len = (dht.len() - 2) as u16;
        dht[2..4].copy_from_slice(&len.to_be_bytes());
        v.extend_from_slice(&dht);
        // DHT class 1 id 0: one 1-bit code -> value 0 (EOB).
        let mut dht = vec![0xFF, 0xC4, 0x00, 0x00, 0x10];
        dht.extend_from_slice(&counts);
        dht.push(0);
        let len = (dht.len() - 2) as u16;
        dht[2..4].copy_from_slice(&len.to_be_bytes());
        v.extend_from_slice(&dht);
        // SOS: one component, DC table 0 / AC table 0.
        v.extend_from_slice(&[0xFF, 0xDA, 0x00, 0x08, 0x01, 0x01, 0x00, 0x00, 0x3F, 0x00]);
        // Entropy data: DC code `0`, two magnitude bits `10` (= +2), then AC
        // code `0` (EOB). Bits: 0 10 0 -> 0100 0000.
        v.push(0b0100_0000);
        v.extend_from_slice(&[0xFF, 0xD9]);

        let img = decode(&v).expect("the stream decodes");
        assert_eq!((img.width, img.height, img.components), (8, 8, 1));
        // DC 2, quant 1 -> 2; the flat level is 2 * 0.353553^2 * 8... which the
        // transform works out as 2/8 + 128 = 128 (rounded).
        assert!(img.data.iter().all(|&v| v == img.data[0]), "a flat block");
        assert_eq!(img.data[0], 128);
        // RGBA expansion of a greyscale image is opaque grey.
        let rgba = img.to_rgba();
        assert_eq!(rgba.len(), 8 * 8 * 4);
        assert_eq!(&rgba[0..4], &[128, 128, 128, 255]);
    }
}

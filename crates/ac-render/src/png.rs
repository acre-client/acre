//! A minimal PNG encoder for captures: 8-bit RGBA, filter 0 on every row, one
//! zlib stream compressed by `miniz_oxide` (pure Rust, item SD2 — ADR 0005 D6:
//! the player's screenshot is a real, lossless PNG; a stored-block stream made
//! every 2560x1440 capture 14.7 MB).
//!
//! [`decode_rgba`] reads back what [`encode_rgba`] writes (a debug capture; no
//! stored reference exists, ADR 0009 §13) and the frames of acre's own icon
//! (item ICON1) — 8-bit RGBA, no interlace, any of the five row filters, any
//! zlib stream (so the older stored-block captures still read). It is not a
//! general PNG reader and errors honestly on anything else.

/// `miniz_oxide`'s level: 6 is zlib's own default trade of size for time.
const LEVEL: u8 = 6;

/// Encode tightly packed RGBA8 rows (top-to-bottom) as a PNG file image.
pub fn encode_rgba(width: u32, height: u32, rgba: &[u8]) -> Vec<u8> {
    assert_eq!(rgba.len(), (width * height * 4) as usize);

    // Raw scanline stream: filter byte 0 (None) before each row.
    let stride = (width * 4) as usize;
    let mut raw = Vec::with_capacity(rgba.len() + height as usize);
    for row in rgba.chunks_exact(stride) {
        raw.push(0);
        raw.extend_from_slice(row);
    }

    // zlib: header, deflate stream, adler32 — all three from `miniz_oxide`.
    let z = miniz_oxide::deflate::compress_to_vec_zlib(&raw, LEVEL);

    let mut png = Vec::with_capacity(z.len() + 128);
    png.extend_from_slice(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]);
    let mut ihdr = Vec::with_capacity(13);
    ihdr.extend_from_slice(&width.to_be_bytes());
    ihdr.extend_from_slice(&height.to_be_bytes());
    // bit depth 8, color type 6 (RGBA), deflate, filter 0, no interlace.
    ihdr.extend_from_slice(&[8, 6, 0, 0, 0]);
    chunk(&mut png, b"IHDR", &ihdr);
    chunk(&mut png, b"IDAT", &z);
    chunk(&mut png, b"IEND", &[]);
    png
}

/// Decode an 8-bit RGBA PNG (what [`encode_rgba`] writes, or the icon's frames)
/// to (width, height, tightly packed RGBA8 rows). Supports only that shape:
/// 8-bit RGBA, no interlace, one zlib stream across the IDATs; each row's
/// filter (None, Sub, Up, Average, Paeth — PNG §9) is undone.
pub fn decode_rgba(png: &[u8]) -> Result<(u32, u32, Vec<u8>), String> {
    let sig = [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
    if png.len() < 8 || png[..8] != sig {
        return Err("not a PNG".into());
    }
    let be32 = |b: &[u8]| u32::from_be_bytes(b.try_into().unwrap());

    // Walk chunks: IHDR, concatenated IDAT payloads, IEND.
    let (mut width, mut height) = (0u32, 0u32);
    let mut idat = Vec::new();
    let mut pos = 8usize;
    while pos + 8 <= png.len() {
        let len = be32(&png[pos..pos + 4]) as usize;
        let tag = &png[pos + 4..pos + 8];
        let data = png
            .get(pos + 8..pos + 8 + len)
            .ok_or("truncated chunk data")?;
        match tag {
            b"IHDR" => {
                if len != 13 {
                    return Err("bad IHDR length".into());
                }
                width = be32(&data[0..4]);
                height = be32(&data[4..8]);
                if data[8..13] != [8, 6, 0, 0, 0] {
                    return Err("unsupported PNG shape (want 8-bit RGBA, no interlace)".into());
                }
            }
            b"IDAT" => idat.extend_from_slice(data),
            b"IEND" => break,
            _ => {}
        }
        pos += 12 + len; // len + tag + data + crc
    }
    if width == 0 || height == 0 {
        return Err("missing or empty IHDR".into());
    }

    if idat.len() < 2 || idat[0] & 0x0F != 8 {
        return Err("not a zlib stream".into());
    }
    let raw = miniz_oxide::inflate::decompress_to_vec_zlib(&idat)
        .map_err(|e| format!("zlib stream does not inflate: {e:?}"))?;

    // Undo each row's filter against the row above (zero above the first) and
    // the pixel to the left (4 bytes back; zero at the row's start).
    let stride = (width * 4) as usize;
    if raw.len() != (stride + 1) * height as usize {
        return Err("scanline stream length mismatch".into());
    }
    let mut rgba = vec![0u8; stride * height as usize];
    for (y, row) in raw.chunks_exact(stride + 1).enumerate() {
        let (done, rest) = rgba.split_at_mut(y * stride);
        let prior = if y == 0 {
            None
        } else {
            Some(&done[(y - 1) * stride..])
        };
        let out = &mut rest[..stride];
        for i in 0..stride {
            let a = if i >= 4 { out[i - 4] } else { 0 };
            let b = prior.map_or(0, |p| p[i]);
            let c = match prior {
                Some(p) if i >= 4 => p[i - 4],
                _ => 0,
            };
            let x = row[1 + i];
            out[i] = match row[0] {
                0 => x,
                1 => x.wrapping_add(a),
                2 => x.wrapping_add(b),
                3 => x.wrapping_add(((u16::from(a) + u16::from(b)) / 2) as u8),
                4 => x.wrapping_add(paeth(a, b, c)),
                _ => return Err("unknown row filter".into()),
            };
        }
    }
    Ok((width, height, rgba))
}

/// PNG §9.4's Paeth predictor: whichever of left, above, upper-left is nearest
/// to `a + b - c`, ties in that order.
fn paeth(a: u8, b: u8, c: u8) -> u8 {
    let p = i16::from(a) + i16::from(b) - i16::from(c);
    let (pa, pb, pc) = (
        (p - i16::from(a)).abs(),
        (p - i16::from(b)).abs(),
        (p - i16::from(c)).abs(),
    );
    if pa <= pb && pa <= pc {
        a
    } else if pb <= pc {
        b
    } else {
        c
    }
}

fn chunk(out: &mut Vec<u8>, tag: &[u8; 4], data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    out.extend_from_slice(tag);
    out.extend_from_slice(data);
    let mut crc = Crc32::new();
    crc.update(tag);
    crc.update(data);
    out.extend_from_slice(&crc.finish().to_be_bytes());
}

/// CRC-32 (IEEE, the PNG/zip polynomial) — also what `cells.md` §3.5.8's
/// bake rows are taken with.
pub struct Crc32(u32);

impl Default for Crc32 {
    fn default() -> Self {
        Self::new()
    }
}

impl Crc32 {
    pub fn new() -> Self {
        Self(0xFFFF_FFFF)
    }
    pub fn update(&mut self, data: &[u8]) {
        for &byte in data {
            let mut c = (self.0 ^ u32::from(byte)) & 0xFF;
            for _ in 0..8 {
                c = if c & 1 != 0 {
                    0xEDB8_8320 ^ (c >> 1)
                } else {
                    c >> 1
                };
            }
            self.0 = (self.0 >> 8) ^ c;
        }
    }
    pub fn finish(&self) -> u32 {
        !self.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The CRC-32 of "IEND" is the well-known 0xAE426082.
    #[test]
    fn checksum_vectors() {
        let mut c = Crc32::new();
        c.update(b"IEND");
        assert_eq!(c.finish(), 0xAE42_6082);
    }

    /// A 2×2 image survives a structural walk: signature, IHDR dims, chunk
    /// framing, and the zlib stream inflates back to the filtered scanlines.
    #[test]
    fn roundtrip_structure() {
        let rgba: Vec<u8> = (0..16).collect();
        let png = encode_rgba(2, 2, &rgba);
        assert_eq!(&png[..8], &[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]);
        assert_eq!(&png[12..16], b"IHDR");
        assert_eq!(u32::from_be_bytes(png[16..20].try_into().unwrap()), 2);
        assert_eq!(u32::from_be_bytes(png[20..24].try_into().unwrap()), 2);
        // IDAT payload: one zlib stream of 18 bytes inflated
        // (2 filter bytes + 16 pixel bytes).
        let idat_len = u32::from_be_bytes(png[33..37].try_into().unwrap()) as usize;
        assert_eq!(&png[37..41], b"IDAT");
        let raw = miniz_oxide::inflate::decompress_to_vec_zlib(&png[41..41 + idat_len]).unwrap();
        assert_eq!(raw.len(), 18);
        assert_eq!(raw[0], 0); // first filter byte
        assert_eq!(&raw[1..9], &rgba[..8]); // first scanline
    }

    /// decode(encode(x)) == x, small and past one 64 KiB window.
    #[test]
    fn decode_roundtrip() {
        for (w, h) in [(2u32, 2u32), (128, 130)] {
            let rgba: Vec<u8> = (0..w * h * 4).map(|i| (i * 7 % 251) as u8).collect();
            let png = encode_rgba(w, h, &rgba);
            let (dw, dh, back) = decode_rgba(&png).unwrap();
            assert_eq!((dw, dh), (w, h));
            assert_eq!(back, rgba);
        }
    }

    /// Foreign shapes are rejected, not misread.
    #[test]
    fn decode_rejects_foreign() {
        assert!(decode_rgba(b"not a png").is_err());
        let mut png = encode_rgba(2, 2, &(0..16).collect::<Vec<u8>>());
        png[24] = 16; // claim 16-bit depth
        assert!(decode_rgba(&png).unwrap_err().contains("unsupported"));
    }
}

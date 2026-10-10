//! FONT — bitmap font records and glyph descriptors.
//!
//! Implemented from `specs/dat/font.md` (§ references below). STRICT: exact
//! consumption and byte-exact re-encoding; the glyph run is 11 bytes packed
//! per descriptor (§4 — padding to 12 desynchronizes after the first glyph).

use crate::cursor::Cur;
use crate::uiprims::done;
pub use crate::uiprims::UiDatError;

type Result<T> = std::result::Result<T, UiDatError>;

/// §3.1: one 11-byte glyph descriptor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GlyphDesc {
    pub unicode: u16,
    /// Glyph cell position on the foreground surface.
    pub offset_x: u16,
    pub offset_y: u16,
    pub width: u8,
    pub height: u8,
    pub h_before: i8,
    pub h_after: i8,
    pub v_before: i8,
}

/// §3.1: one FONT record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Font {
    pub did: u32,
    pub max_char_height: u32,
    pub max_char_width: u32,
    pub glyphs: Vec<GlyphDesc>,
    pub h_border: u32,
    pub v_border: u32,
    pub baseline_offset: i32,
    /// RenderSurface DID (glyph alpha/ink); never 0 in retail.
    pub fg_surface: u32,
    /// RenderSurface DID, or 0 (no background layer).
    pub bg_surface: u32,
}

impl Font {
    pub fn parse(b: &[u8]) -> Result<Self> {
        let mut c = Cur { b, off: 0 };
        let did = c.u32()?;
        let max_char_height = c.u32()?;
        let max_char_width = c.u32()?;
        let n = c.u32()? as usize;
        let mut glyphs = Vec::with_capacity(n.min(1 << 20));
        for _ in 0..n {
            glyphs.push(GlyphDesc {
                unicode: c.u16()?,
                offset_x: c.u16()?,
                offset_y: c.u16()?,
                width: c.u8()?,
                height: c.u8()?,
                h_before: c.u8()? as i8,
                h_after: c.u8()? as i8,
                v_before: c.u8()? as i8,
            });
        }
        let h_border = c.u32()?;
        let v_border = c.u32()?;
        let baseline_offset = c.u32()? as i32;
        let fg_surface = c.u32()?;
        let bg_surface = c.u32()?;
        done(&c)?;
        Ok(Font {
            did,
            max_char_height,
            max_char_width,
            glyphs,
            h_border,
            v_border,
            baseline_offset,
            fg_surface,
            bg_surface,
        })
    }

    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(36 + self.glyphs.len() * 11);
        out.extend_from_slice(&self.did.to_le_bytes());
        out.extend_from_slice(&self.max_char_height.to_le_bytes());
        out.extend_from_slice(&self.max_char_width.to_le_bytes());
        out.extend_from_slice(&(self.glyphs.len() as u32).to_le_bytes());
        for g in &self.glyphs {
            out.extend_from_slice(&g.unicode.to_le_bytes());
            out.extend_from_slice(&g.offset_x.to_le_bytes());
            out.extend_from_slice(&g.offset_y.to_le_bytes());
            out.push(g.width);
            out.push(g.height);
            out.push(g.h_before as u8);
            out.push(g.h_after as u8);
            out.push(g.v_before as u8);
        }
        out.extend_from_slice(&self.h_border.to_le_bytes());
        out.extend_from_slice(&self.v_border.to_le_bytes());
        out.extend_from_slice(&(self.baseline_offset as u32).to_le_bytes());
        out.extend_from_slice(&self.fg_surface.to_le_bytes());
        out.extend_from_slice(&self.bg_surface.to_le_bytes());
        out
    }

    /// §3.2: the derived character map — glyph index per code point over
    /// `[min, max]`, later glyphs overwriting earlier duplicates, presence
    /// resolved by re-checking `unicode` (slot 0 is ambiguous by itself).
    /// Fails on an empty run, as the client's load does. [DERIVED]
    pub fn char_map(&self) -> Result<CharMap> {
        let min = self.glyphs.iter().map(|g| g.unicode).min();
        let max = self.glyphs.iter().map(|g| g.unicode).max();
        let (Some(min), Some(max)) = (min, max) else {
            return Err(UiDatError::Font("empty glyph run fails load (§3.2)".into()));
        };
        let mut slots = vec![0u16; usize::from(max - min) + 1];
        for (i, g) in self.glyphs.iter().enumerate() {
            slots[usize::from(g.unicode - min)] = i as u16;
        }
        Ok(CharMap { min, slots })
    }
}

/// The load-time unicode -> glyph-index map (§3.2).
#[derive(Debug, Clone)]
pub struct CharMap {
    min: u16,
    slots: Vec<u16>,
}

impl CharMap {
    /// The glyph index for a code point, or `None` — resolved by re-checking
    /// the mapped glyph's own `unicode`, never by a sentinel (§4).
    pub fn glyph_index(&self, font: &Font, unicode: u16) -> Option<usize> {
        let slot = self
            .slots
            .get(usize::from(unicode.checked_sub(self.min)?))?;
        let idx = usize::from(*slot);
        (font.glyphs.get(idx)?.unicode == unicode).then_some(idx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn glyph(unicode: u16) -> GlyphDesc {
        GlyphDesc {
            unicode,
            offset_x: 1,
            offset_y: 2,
            width: 3,
            height: 4,
            h_before: -1,
            h_after: 1,
            v_before: 0,
        }
    }

    #[test]
    fn round_trip_packed_11_bytes() {
        let f = Font {
            did: 0x4000_0000,
            max_char_height: 12,
            max_char_width: 10,
            glyphs: vec![glyph(65), glyph(67)],
            h_border: 1,
            v_border: 1,
            baseline_offset: -2,
            fg_surface: 0x0600_0001,
            bg_surface: 0,
        };
        let bytes = f.encode();
        // 6 header/tail words * 4 + 4 (count) + 2 glyphs * 11
        assert_eq!(bytes.len(), 16 + 2 * 11 + 20);
        assert_eq!(Font::parse(&bytes).unwrap(), f);
    }

    #[test]
    fn char_map_gap_and_duplicate() {
        // §3.2: gap inside [min,max] maps to slot 0 but fails the re-check;
        // a duplicate code point resolves to the LATER glyph.
        let f = Font {
            did: 0,
            max_char_height: 0,
            max_char_width: 0,
            glyphs: vec![glyph(65), glyph(67), glyph(65)],
            h_border: 0,
            v_border: 0,
            baseline_offset: 0,
            fg_surface: 1,
            bg_surface: 0,
        };
        let m = f.char_map().unwrap();
        assert_eq!(m.glyph_index(&f, 65), Some(2)); // later overwrites
        assert_eq!(m.glyph_index(&f, 66), None); // gap: slot 0, re-check fails
        assert_eq!(m.glyph_index(&f, 67), Some(1));
        assert_eq!(m.glyph_index(&f, 64), None); // below min
    }
}

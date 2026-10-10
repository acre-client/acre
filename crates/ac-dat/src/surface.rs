//! The SURFACE record (DB_TYPE 0x0D, class `CSurface`) — the data half of
//! `specs/render/material.md` §3.1–§3.3.
//!
//! A drawable surface is a type bit-field, then *either* one packed ARGB
//! `color_value` (solid) *or* a SurfaceTexture DID + optional Palette DID
//! (textured/clipmap), then three floats. **There is no leading DID** —
//! `CSurface::Serialize` writes fields only (§3.1/§4), so the record is
//! exactly 20 (solid) or 24 (textured) bytes.
//!
//! The parser enforces the spec's record laws as errors (the §6 gate holds
//! them over every retail record in both portals): the §3.2 bit vocabulary
//! (no unknown bits, exactly one base-kind bit), DID ranges, translucency in
//! [0, 1], and the 0x10-iff-translucent law in both directions (§3.1/§3.3 —
//! retail stores the bit exactly when translucency > 0; the client's own
//! F_EPSILON re-derivation at load is `ac-render::material`'s job). What a
//! surface *does* at draw time (the binding law, §3.4) is `ac-render`'s.

use crate::cursor::{Cur, Short};
use ac_types::DataId;

/// §3.1/scope: SURFACE DIDs.
pub const SURFACE_DID_FIRST: u32 = 0x0800_0000;
pub const SURFACE_DID_LAST: u32 = 0x0800_FFFF;
/// SurfaceTexture DID family (`dat/texture.md` §3.2 scope).
const ST_DID_FIRST: u32 = 0x0500_0000;
const ST_DID_LAST: u32 = 0x05FF_FFFF;
/// Palette DID range (`dat/texture.md` §3.3).
const PAL_DID_FIRST: u32 = 0x0400_0000;
const PAL_DID_LAST: u32 = 0x0400_FFFF;

// §3.2 type bits. Names for 0x100/0x200/0x10000 are DERIVED from their blend
// behaviour (the PDB has no enum); the dispatch behaviour is CONFIRMED.
/// Solid colour base — `color_value` is the whole surface.
pub const TYPE_SOLID: u32 = 0x1;
/// Textured base (base1 texture map).
pub const TYPE_TEXTURED: u32 = 0x2;
/// Clipmap: textured + alpha-tested (cut-out).
pub const TYPE_CLIPMAP: u32 = 0x4;
/// Translucent — surface alpha = 1 − translucency; stored AND derivable (§3.3).
pub const TYPE_TRANSLUCENT: u32 = 0x10;
/// Blend class alpha: SRCALPHA / INVSRCALPHA (or ONE with additive).
pub const TYPE_ALPHA: u32 = 0x100;
/// Blend class inverse alpha — retail-unwitnessed; the branch exists (§3.2).
pub const TYPE_INV_ALPHA: u32 = 0x200;
/// Blend modifier additive (destination ONE; disables fog alpha).
pub const TYPE_ADDITIVE: u32 = 0x1_0000;
/// Detail-surface marker — runtime only, never stored (§3.2/§3.7).
pub const TYPE_DETAIL: u32 = 0x2_0000;

/// §3.2: every retail record's type is inside this set; the parser rejects
/// any other bit (the §6 gate law).
pub const TYPE_WITNESSED: u32 =
    TYPE_SOLID | TYPE_TEXTURED | TYPE_CLIPMAP | TYPE_TRANSLUCENT | TYPE_ALPHA | TYPE_ADDITIVE;
/// The three base-kind bits — exactly one is set in every retail record.
pub const TYPE_BASE_MASK: u32 = TYPE_SOLID | TYPE_TEXTURED | TYPE_CLIPMAP;

#[derive(Debug, thiserror::Error, PartialEq)]
pub enum SurfaceError {
    #[error("record needs {need} bytes at offset {off}, has {have}")]
    Truncated {
        off: usize,
        need: usize,
        have: usize,
    },
    #[error("record is {have} bytes, the §3.1 layout says exactly {want}")]
    WrongSize { want: usize, have: usize },
    #[error("type 0x{0:08X} has bits outside the §3.2 witnessed vocabulary")]
    UnknownTypeBits(u32),
    #[error("type 0x{0:08X}: not exactly one base-kind bit of solid/textured/clipmap (§3.2)")]
    BaseKind(u32),
    #[error("texture DID 0x{0:08X} outside the SurfaceTexture range (§3.1)")]
    TextureDidOutOfRange(u32),
    #[error("palette DID 0x{0:08X} neither 0 nor in the Palette range (§3.1)")]
    PaletteDidOutOfRange(u32),
    #[error("translucency {0} outside [0, 1] (§6)")]
    TranslucencyRange(f32),
    #[error("bit 0x10 set={bit_set}, translucency {translucency} -- the §3.1/§3.3 iff law")]
    TranslucencyBitLaw { bit_set: bool, translucency: f32 },
}

impl From<Short> for SurfaceError {
    fn from(s: Short) -> Self {
        SurfaceError::Truncated {
            off: s.off,
            need: s.need,
            have: s.have,
        }
    }
}

/// §3.1: the field at 0x04 — dispatched by `(type & 6)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SurfaceBase {
    /// `(type & 6) == 0`: packed 0xAARRGGBB. The stored alpha byte is dead at
    /// draw time (replaced by the translucency-derived alpha, §3.4/§4) but
    /// kept verbatim for byte-exact re-encode.
    Color(u32),
    /// `(type & 6) != 0`: SurfaceTexture DID + Palette DID or none (0 on disk).
    Textured {
        texture: DataId,
        palette: Option<DataId>,
    },
}

/// One stored SURFACE record (§3.1). Runtime fields (`handler`, `base1map`,
/// …) are not in the record; they are `ac-render::material`'s.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SurfaceRecord {
    /// §3.2 bit-field; dispatches [`SurfaceBase`].
    pub type_bits: u32,
    pub base: SurfaceBase,
    /// 0.0–1.0; bit 0x10 is stored iff this is > 0 (§3.1/§3.3).
    pub translucency: f32,
    /// Emissive strength (`render/lighting.md` consumes).
    pub luminosity: f32,
    /// Diffuse multiplier (sunlight-modulated at bind, §3.4).
    pub diffuse: f32,
}

impl SurfaceRecord {
    /// Parse the container's stored bytes for one SURFACE record — no DBObj
    /// envelope, exactly 20 or 24 bytes (§3.1), record laws enforced.
    pub fn parse(b: &[u8]) -> Result<Self, SurfaceError> {
        let mut c = Cur { b, off: 0 };
        let type_bits = c.u32()?;
        if type_bits & !TYPE_WITNESSED != 0 {
            return Err(SurfaceError::UnknownTypeBits(type_bits));
        }
        if (type_bits & TYPE_BASE_MASK).count_ones() != 1 {
            return Err(SurfaceError::BaseKind(type_bits));
        }
        let base = if type_bits & 6 == 0 {
            SurfaceBase::Color(c.u32()?)
        } else {
            let tex = c.u32()?;
            if !(ST_DID_FIRST..=ST_DID_LAST).contains(&tex) {
                return Err(SurfaceError::TextureDidOutOfRange(tex));
            }
            let pal = c.u32()?;
            let palette = if pal == 0 {
                None
            } else if (PAL_DID_FIRST..=PAL_DID_LAST).contains(&pal) {
                Some(DataId::new(pal))
            } else {
                return Err(SurfaceError::PaletteDidOutOfRange(pal));
            };
            SurfaceBase::Textured {
                texture: DataId::new(tex),
                palette,
            }
        };
        let translucency = c.f32()?;
        let luminosity = c.f32()?;
        let diffuse = c.f32()?;
        if c.left() != 0 {
            return Err(SurfaceError::WrongSize {
                want: c.off,
                have: b.len(),
            });
        }
        if !(0.0..=1.0).contains(&translucency) {
            return Err(SurfaceError::TranslucencyRange(translucency));
        }
        let bit_set = type_bits & TYPE_TRANSLUCENT != 0;
        if bit_set != (translucency > 0.0) {
            return Err(SurfaceError::TranslucencyBitLaw {
                bit_set,
                translucency,
            });
        }
        Ok(Self {
            type_bits,
            base,
            translucency,
            luminosity,
            diffuse,
        })
    }

    /// Re-encode through the §3.1 layout — byte-exact against the retail
    /// bytes the record was parsed from.
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(24);
        out.extend_from_slice(&self.type_bits.to_le_bytes());
        match self.base {
            SurfaceBase::Color(c) => out.extend_from_slice(&c.to_le_bytes()),
            SurfaceBase::Textured { texture, palette } => {
                out.extend_from_slice(&texture.raw().to_le_bytes());
                out.extend_from_slice(&palette.map_or(0, |p| p.raw()).to_le_bytes());
            }
        }
        for f in [self.translucency, self.luminosity, self.diffuse] {
            out.extend_from_slice(&f.to_bits().to_le_bytes());
        }
        out
    }

    /// §3.2/§6: solid base class.
    pub fn is_solid(&self) -> bool {
        self.type_bits & TYPE_SOLID != 0
    }

    /// §3.2/§6: clipmap base class (alpha-tested cut-out).
    pub fn is_clipmap(&self) -> bool {
        self.type_bits & TYPE_CLIPMAP != 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn textured_bytes(type_bits: u32, tex: u32, pal: u32, t: f32, l: f32, d: f32) -> Vec<u8> {
        let mut b = Vec::new();
        for w in [type_bits, tex, pal, t.to_bits(), l.to_bits(), d.to_bits()] {
            b.extend_from_slice(&w.to_le_bytes());
        }
        b
    }

    /// §3.1: a textured record is 24 bytes, fields in order, and re-encodes
    /// byte-exact.
    #[test]
    fn textured_roundtrip() {
        let b = textured_bytes(TYPE_TEXTURED, 0x0500_1234, 0x0400_0021, 0.0, 0.5, 1.0);
        let r = SurfaceRecord::parse(&b).unwrap();
        assert_eq!(
            r.base,
            SurfaceBase::Textured {
                texture: DataId::new(0x0500_1234),
                palette: Some(DataId::new(0x0400_0021)),
            }
        );
        assert_eq!(r.diffuse, 1.0);
        assert_eq!(r.encode(), b);
    }

    /// §3.1: a solid record is 20 bytes; the color word (dead alpha byte
    /// included) survives the round trip verbatim.
    #[test]
    fn solid_roundtrip() {
        let mut b = Vec::new();
        for w in [
            TYPE_SOLID,
            0x7F33_4455,
            0f32.to_bits(),
            0f32.to_bits(),
            1f32.to_bits(),
        ] {
            b.extend_from_slice(&w.to_le_bytes());
        }
        let r = SurfaceRecord::parse(&b).unwrap();
        assert_eq!(r.base, SurfaceBase::Color(0x7F33_4455));
        assert!(r.is_solid());
        assert_eq!(r.encode(), b);
    }

    /// §3.2: unknown bits and a missing/doubled base-kind bit are rejected.
    #[test]
    fn vocabulary_enforced() {
        let b = textured_bytes(TYPE_TEXTURED | 0x8, 0x0500_0001, 0, 0.0, 0.0, 1.0);
        assert_eq!(
            SurfaceRecord::parse(&b),
            Err(SurfaceError::UnknownTypeBits(TYPE_TEXTURED | 0x8))
        );
        let b = textured_bytes(TYPE_TEXTURED | TYPE_CLIPMAP, 0x0500_0001, 0, 0.0, 0.0, 1.0);
        assert_eq!(
            SurfaceRecord::parse(&b),
            Err(SurfaceError::BaseKind(TYPE_TEXTURED | TYPE_CLIPMAP))
        );
    }

    /// §3.1/§3.3: bit 0x10 iff translucency > 0, both directions.
    #[test]
    fn translucency_iff_law() {
        let b = textured_bytes(TYPE_TEXTURED, 0x0500_0001, 0, 0.25, 0.0, 1.0);
        assert!(matches!(
            SurfaceRecord::parse(&b),
            Err(SurfaceError::TranslucencyBitLaw { bit_set: false, .. })
        ));
        let b = textured_bytes(
            TYPE_TEXTURED | TYPE_TRANSLUCENT,
            0x0500_0001,
            0,
            0.25,
            0.0,
            1.0,
        );
        let r = SurfaceRecord::parse(&b).unwrap();
        assert_eq!(r.translucency, 0.25);
        assert_eq!(r.encode(), b);
        let b = textured_bytes(
            TYPE_TEXTURED | TYPE_TRANSLUCENT,
            0x0500_0001,
            0,
            0.0,
            0.0,
            1.0,
        );
        assert!(matches!(
            SurfaceRecord::parse(&b),
            Err(SurfaceError::TranslucencyBitLaw { bit_set: true, .. })
        ));
    }

    /// Surplus and truncation are errors, never partial parses.
    #[test]
    fn exact_consumption() {
        let mut b = textured_bytes(TYPE_TEXTURED, 0x0500_0001, 0, 0.0, 0.0, 1.0);
        b.push(0);
        assert_eq!(
            SurfaceRecord::parse(&b),
            Err(SurfaceError::WrongSize { want: 24, have: 25 })
        );
        assert!(matches!(
            SurfaceRecord::parse(&b[..20]),
            Err(SurfaceError::Truncated { .. })
        ));
    }
}

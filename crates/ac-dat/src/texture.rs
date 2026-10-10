//! Texture-path records: SurfaceTexture, RenderSurface, Palette, pixel formats.
//!
//! Implemented from `specs/dat/texture.md` (§ references below). Scope is decode
//! to raw pixels only — no GPU upload, no rendering, and no mip synthesis (mip
//! chains are never stored; the client synthesizes ≤ 4 levels at load, §3.6).
//!
//! Callers hand each parser the container's stored bytes for one record. Records
//! are tightly packed — the client's serializer alignment is disabled for DAT
//! archives (§3.1) — so nothing here ever aligns; SurfaceTexture's count and
//! level fields really do sit at offsets 9 and 13 (§4). SurfaceTexture and
//! RenderSurface carry the category u32 after the leading DID; Palette does not.
//!
//! Presentation choices this module makes, which are NOT spec claims (the spec
//! ends at channel masks; how to widen to RGBA8 is ours to pick, stated here so
//! the parity digests are reproducible):
//! - masked channels widen to 8 bits by bit replication;
//! - a format without an alpha mask decodes opaque (A = 0xFF); alpha-only
//!   formats (A8, LSCAPE_ALPHA) decode with R = G = B = 0;
//! - DXT interpolants use the integer arithmetic written at `bc1_colors` /
//!   `bc3_alpha`;
//! - RAW_JPEG records return the stored JFIF stream undecoded: pixel-decoding
//!   JPEG needs a baseline JFIF decoder (§3.6) — a dependency/ADR decision,
//!   deliberately out of scope for this crate.

use ac_types::DataId;

/// §3.2: source-level DIDs are RenderSurface DataIds.
const RS_DID_FIRST: u32 = 0x0600_0000;
const RS_DID_LAST: u32 = 0x07FF_FFFF;
/// Scope/§3.3: default-palette DIDs.
const PAL_DID_FIRST: u32 = 0x0400_0000;
const PAL_DID_LAST: u32 = 0x0400_FFFF;

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum TexError {
    #[error("record is {have} bytes, needs at least {need} for its fixed fields")]
    Truncated { need: usize, have: usize },
    #[error("record is {have} bytes, layout says exactly {want} (§3.2-§3.4 size laws)")]
    WrongSize { want: u64, have: usize },
    #[error("{0} source levels -- the client handles only 1 or 2 (§3.2)")]
    BadLevelCount(u32),
    #[error("source level 0x{0:08X} outside the RenderSurface DID range (§3.2)")]
    LevelDidOutOfRange(u32),
    #[error("pixel format id 0x{0:08X} not in the accept set -- undecodable, reject (§3.5)")]
    UnknownFormat(u32),
    #[error(
        "depth format 0x{0:02X}: accepted by the client but the spec states only \"16/32\" \
         for its bpp, so the size law cannot be checked -- rejected pending an RE-lane item"
    )]
    DepthFormatUnspecced(u32),
    #[error("imageSize {image_size} != {width}x{height} x {bpp}bpp/8 (§3.3)")]
    SizeFormula {
        width: u32,
        height: u32,
        bpp: u32,
        image_size: u32,
    },
    #[error("RAW_JPEG record stores {width}x{height}, retail stores 0x0 (§3.3, §4)")]
    JpegDimsNonzero { width: u32, height: u32 },
    #[error("RAW_JPEG stream: {0}")]
    Jpeg(#[from] crate::jpeg::JpegError),
    #[error("default palette DID 0x{0:08X} outside the Palette DID range (§3.3)")]
    PaletteDidOutOfRange(u32),
    #[error("paletted format needs a palette to decode (§3.6)")]
    MissingPalette,
    #[error("pixel index {index} outside the {colors}-color palette (§3.6)")]
    IndexOutOfPalette { index: u32, colors: usize },
    #[error("signed format 0x{0:02X} (V8U8): color conversion is unspecced -- undecodable here")]
    SignedFormatUndecodable(u32),
    #[error("{width}x{height} not a multiple of 4 -- DXT decodes whole 4x4 blocks (§3.5)")]
    NonBlockDims { width: u32, height: u32 },
    #[error("decode consumed {consumed} bytes of {have} -- §6 makes this a failure")]
    DecodeSize { consumed: u64, have: usize },
}

type Result<T> = std::result::Result<T, TexError>;

// §3.5 flag bits, from `PixelFormatDesc::SetFormat`.
pub const PF_COLOR: u32 = 0x01;
pub const PF_ALPHA: u32 = 0x02;
pub const PF_FOURCC: u32 = 0x04;
pub const PF_SIGNED: u32 = 0x08;
pub const PF_SIZE_NOT_DERIVABLE: u32 = 0x10;
pub const PF_PALETTED: u32 = 0x40;

/// One row of the §3.5 pixel-format table. Masks apply to the pixel read as a
/// little-endian integer of `bpp` bits.
#[derive(Debug, PartialEq, Eq)]
pub struct PixelFormat {
    pub id: u32,
    pub name: &'static str,
    /// Bits per texel. `None` only for the depth formats, whose per-id bpp the
    /// spec states just as "16/32" — records with them are rejected (§3.5).
    pub bpp: Option<u32>,
    pub r_mask: u32,
    pub g_mask: u32,
    pub b_mask: u32,
    pub a_mask: u32,
    pub flags: u32,
}

impl PixelFormat {
    pub fn is_paletted(&self) -> bool {
        self.flags & PF_PALETTED != 0
    }
    pub fn is_fourcc(&self) -> bool {
        self.flags & PF_FOURCC != 0
    }
    pub fn is_jpeg(&self) -> bool {
        self.flags & PF_SIZE_NOT_DERIVABLE != 0
    }
    pub fn is_signed(&self) -> bool {
        self.flags & PF_SIGNED != 0
    }
}

/// The §3.5 accept set, transcribed row for row. Any id not present here is
/// undecodable and rejected — including the D3D pass-through values `SetFormat`
/// itself rejects.
#[rustfmt::skip]
static FORMATS: [PixelFormat; 34] = [
    PixelFormat { id: 0x14, name: "R8G8B8",       bpp: Some(24), r_mask: 0xFF0000, g_mask: 0x00FF00, b_mask: 0x0000FF, a_mask: 0, flags: PF_COLOR },
    PixelFormat { id: 0x15, name: "A8R8G8B8",     bpp: Some(32), r_mask: 0xFF0000, g_mask: 0x00FF00, b_mask: 0x0000FF, a_mask: 0xFF00_0000, flags: PF_COLOR | PF_ALPHA },
    PixelFormat { id: 0x16, name: "X8R8G8B8",     bpp: Some(32), r_mask: 0xFF0000, g_mask: 0x00FF00, b_mask: 0x0000FF, a_mask: 0, flags: PF_COLOR },
    PixelFormat { id: 0x17, name: "R5G6B5",       bpp: Some(16), r_mask: 0xF800, g_mask: 0x07E0, b_mask: 0x001F, a_mask: 0, flags: PF_COLOR },
    PixelFormat { id: 0x18, name: "X1R5G5B5",     bpp: Some(16), r_mask: 0x7C00, g_mask: 0x03E0, b_mask: 0x001F, a_mask: 0, flags: PF_COLOR },
    PixelFormat { id: 0x19, name: "A1R5G5B5",     bpp: Some(16), r_mask: 0x7C00, g_mask: 0x03E0, b_mask: 0x001F, a_mask: 0x8000, flags: PF_COLOR | PF_ALPHA },
    PixelFormat { id: 0x1A, name: "A4R4G4B4",     bpp: Some(16), r_mask: 0x0F00, g_mask: 0x00F0, b_mask: 0x000F, a_mask: 0xF000, flags: PF_COLOR | PF_ALPHA },
    PixelFormat { id: 0x1C, name: "A8",           bpp: Some(8),  r_mask: 0, g_mask: 0, b_mask: 0, a_mask: 0xFF, flags: PF_ALPHA },
    PixelFormat { id: 0x1E, name: "X4R4G4B4",     bpp: Some(16), r_mask: 0x0F00, g_mask: 0x00F0, b_mask: 0x000F, a_mask: 0, flags: PF_COLOR },
    PixelFormat { id: 0x1F, name: "A2B10G10R10",  bpp: Some(32), r_mask: 0x3FF, g_mask: 0xF_FC00, b_mask: 0x3FF0_0000, a_mask: 0xC000_0000, flags: PF_COLOR | PF_ALPHA },
    PixelFormat { id: 0x20, name: "A8B8G8R8",     bpp: Some(32), r_mask: 0xFF, g_mask: 0xFF00, b_mask: 0xFF_0000, a_mask: 0xFF00_0000, flags: PF_COLOR | PF_ALPHA },
    PixelFormat { id: 0x21, name: "X8B8G8R8",     bpp: Some(32), r_mask: 0xFF, g_mask: 0xFF00, b_mask: 0xFF_0000, a_mask: 0, flags: PF_COLOR },
    PixelFormat { id: 0x23, name: "A2R10G10B10",  bpp: Some(32), r_mask: 0x3FF0_0000, g_mask: 0xF_FC00, b_mask: 0x3FF, a_mask: 0xC000_0000, flags: PF_COLOR | PF_ALPHA },
    PixelFormat { id: 0x29, name: "P8",           bpp: Some(8),  r_mask: 0, g_mask: 0, b_mask: 0, a_mask: 0, flags: PF_PALETTED },
    PixelFormat { id: 0x3C, name: "V8U8",         bpp: Some(16), r_mask: 0xFF00, g_mask: 0xFF, b_mask: 0, a_mask: 0, flags: PF_COLOR | PF_SIGNED },
    // Depth formats: accepted with flags 2 and bpp "16/32" (§3.5) — per-id bpp
    // unstated, so `bpp: None` and the parser rejects records carrying them.
    PixelFormat { id: 0x46, name: "D16_LOCKABLE", bpp: None, r_mask: 0, g_mask: 0, b_mask: 0, a_mask: 0, flags: PF_ALPHA },
    PixelFormat { id: 0x47, name: "D32",          bpp: None, r_mask: 0, g_mask: 0, b_mask: 0, a_mask: 0, flags: PF_ALPHA },
    PixelFormat { id: 0x49, name: "D15S1",        bpp: None, r_mask: 0, g_mask: 0, b_mask: 0, a_mask: 0, flags: PF_ALPHA },
    PixelFormat { id: 0x4B, name: "D24S8",        bpp: None, r_mask: 0, g_mask: 0, b_mask: 0, a_mask: 0, flags: PF_ALPHA },
    PixelFormat { id: 0x4D, name: "D24X8",        bpp: None, r_mask: 0, g_mask: 0, b_mask: 0, a_mask: 0, flags: PF_ALPHA },
    PixelFormat { id: 0x4F, name: "D24X4S4",      bpp: None, r_mask: 0, g_mask: 0, b_mask: 0, a_mask: 0, flags: PF_ALPHA },
    PixelFormat { id: 0x50, name: "D16",          bpp: None, r_mask: 0, g_mask: 0, b_mask: 0, a_mask: 0, flags: PF_ALPHA },
    PixelFormat { id: 0x65, name: "INDEX16",      bpp: Some(16), r_mask: 0, g_mask: 0, b_mask: 0, a_mask: 0, flags: PF_PALETTED },
    PixelFormat { id: 0xF0, name: "CUSTOM_R8G8B8A8", bpp: Some(32), r_mask: 0xFF00_0000, g_mask: 0xFF_0000, b_mask: 0xFF00, a_mask: 0xFF, flags: PF_COLOR | PF_ALPHA },
    PixelFormat { id: 0xF1, name: "CUSTOM_A8B8G8R8", bpp: Some(32), r_mask: 0xFF, g_mask: 0xFF00, b_mask: 0xFF_0000, a_mask: 0xFF00_0000, flags: PF_COLOR | PF_ALPHA },
    PixelFormat { id: 0xF2, name: "CUSTOM_B8G8R8",   bpp: Some(24), r_mask: 0xFF, g_mask: 0xFF00, b_mask: 0xFF_0000, a_mask: 0, flags: PF_COLOR },
    PixelFormat { id: 0xF3, name: "LSCAPE_R8G8B8",   bpp: Some(24), r_mask: 0xFF_0000, g_mask: 0xFF00, b_mask: 0xFF, a_mask: 0, flags: PF_COLOR },
    PixelFormat { id: 0xF4, name: "LSCAPE_ALPHA",    bpp: Some(8),  r_mask: 0, g_mask: 0, b_mask: 0, a_mask: 0xFF, flags: PF_ALPHA },
    PixelFormat { id: 0x1F4, name: "RAW_JPEG",       bpp: None, r_mask: 0, g_mask: 0, b_mask: 0, a_mask: 0, flags: PF_COLOR | PF_SIZE_NOT_DERIVABLE },
    // DXT bpp is per-texel: 4 for DXT1, 8 for DXT2-5 (§3.3).
    PixelFormat { id: 0x3154_5844, name: "DXT1", bpp: Some(4), r_mask: 0, g_mask: 0, b_mask: 0, a_mask: 0, flags: PF_FOURCC },
    PixelFormat { id: 0x3254_5844, name: "DXT2", bpp: Some(8), r_mask: 0, g_mask: 0, b_mask: 0, a_mask: 0, flags: PF_FOURCC },
    PixelFormat { id: 0x3354_5844, name: "DXT3", bpp: Some(8), r_mask: 0, g_mask: 0, b_mask: 0, a_mask: 0, flags: PF_FOURCC },
    PixelFormat { id: 0x3454_5844, name: "DXT4", bpp: Some(8), r_mask: 0, g_mask: 0, b_mask: 0, a_mask: 0, flags: PF_FOURCC },
    PixelFormat { id: 0x3554_5844, name: "DXT5", bpp: Some(8), r_mask: 0, g_mask: 0, b_mask: 0, a_mask: 0, flags: PF_FOURCC },
];

/// Look up a `PixelFormatID` in the accept set (§3.5).
pub fn pixel_format(id: u32) -> Option<&'static PixelFormat> {
    FORMATS.iter().find(|f| f.id == id)
}

fn u32_at(b: &[u8], o: usize) -> u32 {
    u32::from_le_bytes(b[o..o + 4].try_into().expect("4 bytes"))
}

/// §3.2 SurfaceTexture record (class `ImgTex`): a header plus 1 or 2
/// RenderSurface DIDs — detail alternatives, not mip levels.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SurfaceTexture {
    pub id: DataId,
    /// 0 in every retail record; meaning unknown (§5).
    pub category: u32,
    /// Always 2 in retail; written as the constant 2, ignored on load (§3.2).
    pub type_byte: u8,
    /// Source levels: `[high detail]` or `[high detail, standard]` (§3.2/§3.6).
    pub levels: Vec<DataId>,
}

impl SurfaceTexture {
    /// Parse a stored record. Size must be exactly `13 + 4n` with n ∈ {1, 2}
    /// (§3.2); the count and level words are unaligned by design (§4).
    pub fn parse(b: &[u8]) -> Result<Self> {
        if b.len() < 13 {
            return Err(TexError::Truncated {
                need: 13,
                have: b.len(),
            });
        }
        let n = u32_at(b, 0x09);
        if !matches!(n, 1 | 2) {
            return Err(TexError::BadLevelCount(n));
        }
        let want = 13 + 4 * u64::from(n);
        if b.len() as u64 != want {
            return Err(TexError::WrongSize {
                want,
                have: b.len(),
            });
        }
        let levels = (0..n as usize)
            .map(|k| {
                let raw = u32_at(b, 0x0D + 4 * k);
                if !(RS_DID_FIRST..=RS_DID_LAST).contains(&raw) {
                    return Err(TexError::LevelDidOutOfRange(raw));
                }
                Ok(DataId::new(raw))
            })
            .collect::<Result<Vec<_>>>()?;
        Ok(Self {
            id: DataId::new(u32_at(b, 0x00)),
            category: u32_at(b, 0x04),
            type_byte: b[0x08],
            levels,
        })
    }

    /// §3.6: the high-detail surface — slot 0 always.
    pub fn high_detail(&self) -> DataId {
        self.levels[0]
    }

    /// §3.6: the surface used when the renderer drops high detail — slot 1 when
    /// present, else slot 0.
    pub fn standard_detail(&self) -> DataId {
        *self.levels.last().expect("parser admits 1 or 2 levels")
    }
}

/// §3.4 Palette record: a flat array of 0xAARRGGBB colors.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Palette {
    pub id: DataId,
    pub colors: Vec<u32>,
}

impl Palette {
    /// Parse a stored record. Size must be exactly `8 + 4 × num_colors` (§3.4).
    pub fn parse(b: &[u8]) -> Result<Self> {
        if b.len() < 8 {
            return Err(TexError::Truncated {
                need: 8,
                have: b.len(),
            });
        }
        let n = u32_at(b, 0x04);
        let want = 8 + 4 * u64::from(n);
        if b.len() as u64 != want {
            return Err(TexError::WrongSize {
                want,
                have: b.len(),
            });
        }
        let colors = (0..n as usize).map(|k| u32_at(b, 8 + 4 * k)).collect();
        Ok(Self {
            id: DataId::new(u32_at(b, 0x00)),
            colors,
        })
    }

    /// The colors as the client sees them after load: a 256-color palette is
    /// expanded 8× — each color replicated into 8 consecutive slots (§3.4,
    /// `Palette::InitLoad`; legal on disk, never observed in retail).
    pub fn effective_colors(&self) -> std::borrow::Cow<'_, [u32]> {
        if self.colors.len() == 0x100 {
            let mut out = Vec::with_capacity(0x800);
            for &c in &self.colors {
                out.extend([c; 8]);
            }
            std::borrow::Cow::Owned(out)
        } else {
            std::borrow::Cow::Borrowed(&self.colors)
        }
    }
}

/// A decoded surface.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DecodedImage {
    /// RGBA8, rows top-to-bottom, no row padding (§3.3), `width * height * 4` bytes.
    Rgba {
        width: u32,
        height: u32,
        data: Vec<u8>,
    },
    /// A RAW_JPEG record's stored bytes: a complete JFIF stream whose real
    /// dimensions live in the stream (§3.3). Not pixel-decoded here (§3.6).
    Jpeg(Vec<u8>),
}

/// §3.3 RenderSurface record: the actual bitmap.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RenderSurface {
    pub id: DataId,
    /// 0–10 observed; meaning unknown (§5).
    pub category: u32,
    /// Texels. 0 for RAW_JPEG (real dimensions come from the JPEG stream).
    pub width: u32,
    pub height: u32,
    pub format: &'static PixelFormat,
    /// Pixel data, rows top-to-bottom, no row padding.
    pub data: Vec<u8>,
    /// Default palette — present iff the format is P8 or INDEX16 (§3.3). Keyed
    /// off the format id, never off record-size arithmetic (§4).
    pub palette_did: Option<DataId>,
}

impl RenderSurface {
    /// Parse a stored record. Size must be exactly `24 + imageSize` (+4 when
    /// paletted), and for every format but RAW_JPEG the size law
    /// `imageSize == width × height × bpp / 8` must hold (§3.3).
    pub fn parse(b: &[u8]) -> Result<Self> {
        if b.len() < 0x18 {
            return Err(TexError::Truncated {
                need: 0x18,
                have: b.len(),
            });
        }
        let width = u32_at(b, 0x08);
        let height = u32_at(b, 0x0C);
        let fmt_id = u32_at(b, 0x10);
        let image_size = u32_at(b, 0x14);

        let format = pixel_format(fmt_id).ok_or(TexError::UnknownFormat(fmt_id))?;
        if format.is_jpeg() {
            // §3.3/§4: JPEG is exempt from the size law and stores 0×0 dims.
            if width != 0 || height != 0 {
                return Err(TexError::JpegDimsNonzero { width, height });
            }
        } else {
            let bpp = format.bpp.ok_or(TexError::DepthFormatUnspecced(fmt_id))?;
            let want = u64::from(width) * u64::from(height) * u64::from(bpp) / 8;
            if u64::from(image_size) != want {
                return Err(TexError::SizeFormula {
                    width,
                    height,
                    bpp,
                    image_size,
                });
            }
        }

        let tail = if format.is_paletted() { 4u64 } else { 0 };
        let want = 0x18 + u64::from(image_size) + tail;
        if b.len() as u64 != want {
            return Err(TexError::WrongSize {
                want,
                have: b.len(),
            });
        }
        let data = b[0x18..0x18 + image_size as usize].to_vec();
        let palette_did = if format.is_paletted() {
            let raw = u32_at(b, 0x18 + image_size as usize);
            if !(PAL_DID_FIRST..=PAL_DID_LAST).contains(&raw) {
                return Err(TexError::PaletteDidOutOfRange(raw));
            }
            Some(DataId::new(raw))
        } else {
            None
        };

        Ok(Self {
            id: DataId::new(u32_at(b, 0x00)),
            category: u32_at(b, 0x04),
            width,
            height,
            format,
            data,
            palette_did,
        })
    }

    /// Decode to raw pixels. `palette` is required for P8/INDEX16 — normally the
    /// record's `palette_did` target, unless the consumer swaps one in (§3.6).
    /// `transparent_low_indices` is `ImgTex::CopyIntoData`'s optional rule:
    /// palette index < 8 decodes fully transparent (§3.6) — a caller-requested
    /// convention, not part of the record format, so it defaults off.
    ///
    /// A decode that would consume the wrong number of bytes or index outside
    /// the palette is an error, never a partial image (§6).
    pub fn decode(
        &self,
        palette: Option<&Palette>,
        transparent_low_indices: bool,
    ) -> Result<DecodedImage> {
        let f = self.format;
        if f.is_jpeg() {
            return Ok(DecodedImage::Jpeg(self.data.clone()));
        }
        if f.is_signed() {
            return Err(TexError::SignedFormatUndecodable(f.id));
        }
        let bpp = f.bpp.ok_or(TexError::DepthFormatUnspecced(f.id))?;

        let data = if f.is_paletted() {
            let palette = palette.ok_or(TexError::MissingPalette)?;
            self.decode_paletted(palette, transparent_low_indices)?
        } else if f.is_fourcc() {
            self.decode_dxt()?
        } else {
            self.decode_linear(bpp)?
        };
        Ok(DecodedImage::Rgba {
            width: self.width,
            height: self.height,
            data,
        })
    }

    /// [`Self::decode`], with a RAW_JPEG record's stream also turned into
    /// pixels — always `DecodedImage::Rgba`, never `::Jpeg`.
    ///
    /// The split is `texture.md` §3.6's own: the record format stores an
    /// undecoded JFIF stream, so [`Self::decode`] hands it back verbatim and
    /// stays a pure record reader; the *client* decodes it at load, which is
    /// what the retail loader does through the bundled Intel JPEG Library.
    /// Every consumer that wants pixels — the UI surface cache, a gate — calls
    /// this one, and a JPEG the decoder refuses is an error here rather than a
    /// silently missing image.
    ///
    /// The record's stored 0×0 dimensions are NOT the image's: §4 exempts JPEG
    /// from the size law and the real size comes from the stream's SOF marker,
    /// so the returned `width`/`height` are the stream's.
    pub fn decode_rgba(
        &self,
        palette: Option<&Palette>,
        transparent_low_indices: bool,
    ) -> Result<DecodedImage> {
        match self.decode(palette, transparent_low_indices)? {
            DecodedImage::Jpeg(stream) => {
                let img = crate::jpeg::decode(&stream)?;
                Ok(DecodedImage::Rgba {
                    width: img.width,
                    height: img.height,
                    data: img.to_rgba(),
                })
            }
            other => Ok(other),
        }
    }

    /// Linear masked formats: each texel is a little-endian integer of `bpp`
    /// bits; channels come out through the §3.5 masks.
    fn decode_linear(&self, bpp: u32) -> Result<Vec<u8>> {
        let f = self.format;
        let bytes_px = (bpp / 8) as usize;
        let n = self.width as usize * self.height as usize;
        let consumed = (n * bytes_px) as u64;
        if consumed != self.data.len() as u64 {
            return Err(TexError::DecodeSize {
                consumed,
                have: self.data.len(),
            });
        }
        let chans = [f.r_mask, f.g_mask, f.b_mask, f.a_mask].map(Channel::from_mask);
        let mut out = Vec::with_capacity(n * 4);
        for px in self.data.chunks_exact(bytes_px) {
            let v = px
                .iter()
                .rev()
                .fold(0u32, |acc, &b| (acc << 8) | u32::from(b));
            for (i, ch) in chans.iter().enumerate() {
                out.push(match ch {
                    Some(c) => c.extract(v),
                    // Presentation choice: absent color channels are 0, absent
                    // alpha is opaque.
                    None if i == 3 => 0xFF,
                    None => 0x00,
                });
            }
        }
        Ok(out)
    }

    /// P8 (u8 indices) / INDEX16 (u16 LE indices): output is `ARGB[index]`
    /// verbatim (§3.6). Retail indices stay within the 2048-color palette; any
    /// index outside it is an error here (the client does no bounds check).
    fn decode_paletted(&self, palette: &Palette, transparent_low: bool) -> Result<Vec<u8>> {
        let idx_bytes = if self.format.id == 0x29 { 1usize } else { 2 };
        let n = self.width as usize * self.height as usize;
        let consumed = (n * idx_bytes) as u64;
        if consumed != self.data.len() as u64 {
            return Err(TexError::DecodeSize {
                consumed,
                have: self.data.len(),
            });
        }
        let colors = palette.effective_colors();
        let mut out = Vec::with_capacity(n * 4);
        for px in self.data.chunks_exact(idx_bytes) {
            let index = if idx_bytes == 1 {
                u32::from(px[0])
            } else {
                u32::from(u16::from_le_bytes([px[0], px[1]]))
            };
            if index as usize >= colors.len() {
                return Err(TexError::IndexOutOfPalette {
                    index,
                    colors: colors.len(),
                });
            }
            if transparent_low && index < 8 {
                out.extend_from_slice(&[0, 0, 0, 0]);
            } else {
                let c = colors[index as usize];
                out.extend_from_slice(&argb_to_rgba(c));
            }
        }
        Ok(out)
    }

    /// DXT1/2/3/4/5 = BC1/BC2/BC2/BC3/BC3: 4×4 texel blocks in row-major block
    /// order (§3.5). DXT2/DXT4 carry premultiplied alpha — a semantic tag, the
    /// block layout is identical.
    /// A FourCC record's block shape against its stored bytes — [`Self::decode`]'s own
    /// refusals for DXT, without decoding (item MM2: a client that keeps the record
    /// compressed checks it at load, where the decode used to).
    pub fn check_dxt(&self) -> Result<()> {
        let (w, h) = (self.width, self.height);
        if w % 4 != 0 || h % 4 != 0 {
            return Err(TexError::NonBlockDims {
                width: w,
                height: h,
            });
        }
        let block_bytes = if self.format.id == 0x3154_5844 {
            8usize
        } else {
            16
        };
        let consumed = ((w / 4) as usize * (h / 4) as usize * block_bytes) as u64;
        if consumed != self.data.len() as u64 {
            return Err(TexError::DecodeSize {
                consumed,
                have: self.data.len(),
            });
        }
        Ok(())
    }

    fn decode_dxt(&self) -> Result<Vec<u8>> {
        let (w, h) = (self.width, self.height);
        if w % 4 != 0 || h % 4 != 0 {
            return Err(TexError::NonBlockDims {
                width: w,
                height: h,
            });
        }
        let bc1 = self.format.id == 0x3154_5844;
        let bc3 = matches!(self.format.id, 0x3454_5844 | 0x3554_5844);
        let block_bytes = if bc1 { 8usize } else { 16 };
        let (bw, bh) = ((w / 4) as usize, (h / 4) as usize);
        let consumed = (bw * bh * block_bytes) as u64;
        if consumed != self.data.len() as u64 {
            return Err(TexError::DecodeSize {
                consumed,
                have: self.data.len(),
            });
        }

        let mut out = vec![0u8; w as usize * h as usize * 4];
        for by in 0..bh {
            for bx in 0..bw {
                let blk = &self.data[(by * bw + bx) * block_bytes..][..block_bytes];
                let color_blk = &blk[block_bytes - 8..];
                // §3.5 BC1 rule: 4-color iff c0 > c1, else 3-color + transparent.
                let colors = bc1_colors(color_blk, bc1);
                let sel = u32::from_le_bytes(color_blk[4..8].try_into().expect("4 bytes"));
                for ty in 0..4usize {
                    for tx in 0..4usize {
                        let t = ty * 4 + tx;
                        let mut px = colors[(sel >> (2 * t) & 3) as usize];
                        if !bc1 {
                            px[3] = if bc3 {
                                bc3_alpha(&blk[0..8], t)
                            } else {
                                // BC2: 16 × 4-bit explicit alpha, nibble t of
                                // the 64-bit little-endian word (§3.5).
                                let a64 = u64::from_le_bytes(blk[0..8].try_into().expect("8"));
                                (((a64 >> (4 * t)) & 0xF) as u8) * 17
                            };
                        }
                        let (x, y) = (bx * 4 + tx, by * 4 + ty);
                        let o = (y * w as usize + x) * 4;
                        out[o..o + 4].copy_from_slice(&px);
                    }
                }
            }
        }
        Ok(out)
    }
}

/// One §3.5 channel mask, precomputed for extraction. Masks are contiguous.
struct Channel {
    shift: u32,
    width: u32,
}

impl Channel {
    fn from_mask(mask: u32) -> Option<Self> {
        (mask != 0).then(|| Self {
            shift: mask.trailing_zeros(),
            width: mask.count_ones(),
        })
    }

    /// Widen to 8 bits by bit replication (presentation choice, see module doc).
    fn extract(&self, v: u32) -> u8 {
        let x = (v >> self.shift) & ((1u32 << self.width) - 1);
        let w = self.width;
        if w >= 8 {
            return (x >> (w - 8)) as u8;
        }
        let mut out = 0u32;
        let mut bits = 0;
        while bits < 8 {
            out = (out << w) | x;
            bits += w;
        }
        (out >> (bits - 8)) as u8
    }
}

/// §3.4/§3.6: a palette color is 0xAARRGGBB; output color is the entry verbatim.
fn argb_to_rgba(c: u32) -> [u8; 4] {
    [(c >> 16) as u8, (c >> 8) as u8, c as u8, (c >> 24) as u8]
}

/// BC1 color block: two RGB565 endpoints then 2-bit selectors. 4-color mode iff
/// c0 > c1 (as raw u16), else 3-color + transparent (§3.5). `allow_3color` is
/// false for BC2/BC3 blocks in spirit only — the same stated rule is applied,
/// but the "transparent" 4th color keeps RGB 0 and lets the alpha block rule.
fn bc1_colors(blk: &[u8], bc1: bool) -> [[u8; 4]; 4] {
    let c0 = u16::from_le_bytes([blk[0], blk[1]]);
    let c1 = u16::from_le_bytes([blk[2], blk[3]]);
    let p0 = rgb565(c0);
    let p1 = rgb565(c1);
    let mix = |a: [u8; 4], wa: u32, b: [u8; 4], wb: u32, div: u32| -> [u8; 4] {
        let m = |i: usize| ((u32::from(a[i]) * wa + u32::from(b[i]) * wb) / div) as u8;
        [m(0), m(1), m(2), 0xFF]
    };
    if c0 > c1 {
        [p0, p1, mix(p0, 2, p1, 1, 3), mix(p0, 1, p1, 2, 3)]
    } else {
        let transparent = if bc1 { [0, 0, 0, 0] } else { [0, 0, 0, 0xFF] };
        [p0, p1, mix(p0, 1, p1, 1, 2), transparent]
    }
}

fn rgb565(c: u16) -> [u8; 4] {
    let r = Channel {
        shift: 11,
        width: 5,
    }
    .extract(u32::from(c));
    let g = Channel { shift: 5, width: 6 }.extract(u32::from(c));
    let b = Channel { shift: 0, width: 5 }.extract(u32::from(c));
    [r, g, b, 0xFF]
}

/// BC3 alpha block: two u8 endpoints, then 16 × 3-bit selectors in a 48-bit
/// little-endian word. a0 > a1: 6 interpolants; else 4 interpolants + 0 + 255 (§3.5).
fn bc3_alpha(blk: &[u8], t: usize) -> u8 {
    let (a0, a1) = (u32::from(blk[0]), u32::from(blk[1]));
    let mut bits = 0u64;
    for (i, &b) in blk[2..8].iter().enumerate() {
        bits |= u64::from(b) << (8 * i);
    }
    let k = (bits >> (3 * t) & 7) as u32;
    let v = match (k, a0 > a1) {
        (0, _) => a0,
        (1, _) => a1,
        (k, true) => ((8 - k) * a0 + (k - 1) * a1) / 7,
        (6, false) => 0,
        (7, false) => 255,
        (k, false) => ((6 - k) * a0 + (k - 1) * a1) / 5,
    };
    v as u8
}

/// PalSet record (`specs/dat/palette.md` §3.2, DB_TYPE 0x18, DIDs
/// 0x0F000000–0x0F00FFFF): a named, ordered list of Palette DIDs — the shade
/// ramps clothing/chargen select from (§3.3; `dat/clothing.md` §3.4 consumes).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PalSet {
    pub id: DataId,
    /// Ordered Palette DIDs; `num_pals ≥ 1` in every retail record.
    pub palettes: Vec<DataId>,
}

impl PalSet {
    /// Parse a stored record. Size must be exactly `8 + 4 × num_pals` (§3.2);
    /// every listed DID must be in the Palette range.
    pub fn parse(b: &[u8]) -> Result<Self> {
        if b.len() < 8 {
            return Err(TexError::Truncated {
                need: 8,
                have: b.len(),
            });
        }
        let n = u32_at(b, 0x04);
        let want = 8 + 4 * u64::from(n);
        if b.len() as u64 != want {
            return Err(TexError::WrongSize {
                want,
                have: b.len(),
            });
        }
        let palettes = (0..n as usize)
            .map(|k| {
                let raw = u32_at(b, 8 + 4 * k);
                if !(PAL_DID_FIRST..=PAL_DID_LAST).contains(&raw) {
                    return Err(TexError::PaletteDidOutOfRange(raw));
                }
                Ok(DataId::new(raw))
            })
            .collect::<Result<Vec<_>>>()?;
        Ok(Self {
            id: DataId::new(u32_at(b, 0x00)),
            palettes,
        })
    }

    /// Re-encode through the §3.2 layout — byte-exact.
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(8 + 4 * self.palettes.len());
        out.extend_from_slice(&self.id.raw().to_le_bytes());
        out.extend_from_slice(&(self.palettes.len() as u32).to_le_bytes());
        for p in &self.palettes {
            out.extend_from_slice(&p.raw().to_le_bytes());
        }
        out
    }

    /// §3.3 `PalSet::GetPaletteID(v)` — shade → palette DID. Rejects (→
    /// `None`, retail's INVALID_DID) an empty list, NaN, v < 0.0 or v > 1.0
    /// (v == 1.0 is accepted); then
    /// `index = trunc_toward_zero(v · (num_pals − 1e-6))` — the literal 1e-6
    /// keeps v = 1.0 in range, mapping [0, 1] onto 0..n−1 in equal bins.
    pub fn palette_for_shade(&self, v: f64) -> Option<DataId> {
        if self.palettes.is_empty() || v.is_nan() || !(0.0..=1.0).contains(&v) {
            return None;
        }
        let index = (v * (self.palettes.len() as f64 - 1e-6)) as usize;
        Some(self.palettes[index])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // ---- builders: synthetic records assembled purely from the spec's layout
    // claims (§3.2-§3.4). Nothing here comes from retail data.

    fn st_bytes(id: u32, category: u32, type_byte: u8, levels: &[u32]) -> Vec<u8> {
        let mut b = Vec::new();
        b.extend_from_slice(&id.to_le_bytes());
        b.extend_from_slice(&category.to_le_bytes());
        b.push(type_byte);
        b.extend_from_slice(&(levels.len() as u32).to_le_bytes());
        for l in levels {
            b.extend_from_slice(&l.to_le_bytes());
        }
        b
    }

    fn rs_bytes(
        id: u32,
        category: u32,
        w: u32,
        h: u32,
        fmt: u32,
        data: &[u8],
        palette: Option<u32>,
    ) -> Vec<u8> {
        let mut b = Vec::new();
        b.extend_from_slice(&id.to_le_bytes());
        b.extend_from_slice(&category.to_le_bytes());
        b.extend_from_slice(&w.to_le_bytes());
        b.extend_from_slice(&h.to_le_bytes());
        b.extend_from_slice(&fmt.to_le_bytes());
        b.extend_from_slice(&(data.len() as u32).to_le_bytes());
        b.extend_from_slice(data);
        if let Some(p) = palette {
            b.extend_from_slice(&p.to_le_bytes());
        }
        b
    }

    fn pal_bytes(id: u32, colors: &[u32]) -> Vec<u8> {
        let mut b = Vec::new();
        b.extend_from_slice(&id.to_le_bytes());
        b.extend_from_slice(&(colors.len() as u32).to_le_bytes());
        for c in colors {
            b.extend_from_slice(&c.to_le_bytes());
        }
        b
    }

    fn rgba_of(img: DecodedImage) -> Vec<u8> {
        match img {
            DecodedImage::Rgba { data, .. } => data,
            DecodedImage::Jpeg(_) => panic!("expected pixels"),
        }
    }

    // ---- SurfaceTexture (§3.2)

    #[test]
    fn surfacetexture_two_level_parses_at_unaligned_offsets() {
        // n sits at offset 9, levels at 13 (§4) — any parser that aligns to 4
        // reads garbage here and fails.
        let b = st_bytes(0x0500_0DAF, 0, 2, &[0x0600_1000, 0x0700_0001]);
        assert_eq!(b.len(), 21); // §7 example: two-level records are 21 bytes
        let st = SurfaceTexture::parse(&b).unwrap();
        assert_eq!(st.id, DataId::new(0x0500_0DAF));
        assert_eq!(st.category, 0);
        assert_eq!(st.type_byte, 2);
        assert_eq!(st.levels.len(), 2);
        assert_eq!(st.high_detail(), DataId::new(0x0600_1000));
        assert_eq!(st.standard_detail(), DataId::new(0x0700_0001));
    }

    #[test]
    fn surfacetexture_one_level_standard_is_slot_zero() {
        let st = SurfaceTexture::parse(&st_bytes(0x0500_0001, 0, 2, &[0x0600_0000])).unwrap();
        assert_eq!(st.standard_detail(), DataId::new(0x0600_0000));
    }

    #[test]
    fn surfacetexture_type_byte_is_read_but_not_validated() {
        // §3.2: the load path reads and ignores it, so 7 must parse.
        let st = SurfaceTexture::parse(&st_bytes(0x0500_0001, 0, 7, &[0x0600_0000])).unwrap();
        assert_eq!(st.type_byte, 7);
    }

    #[test]
    fn surfacetexture_rejects_bad_level_counts() {
        // The client handles only 1 or 2 (§3.2).
        let b = st_bytes(0x0500_0001, 0, 2, &[]);
        assert_eq!(SurfaceTexture::parse(&b), Err(TexError::BadLevelCount(0)));
        let b = st_bytes(0x0500_0001, 0, 2, &[0x0600_0000, 0x0600_0001, 0x0600_0002]);
        assert_eq!(SurfaceTexture::parse(&b), Err(TexError::BadLevelCount(3)));
    }

    #[test]
    fn surfacetexture_size_is_byte_exact() {
        let mut b = st_bytes(0x0500_0001, 0, 2, &[0x0600_0000]);
        b.push(0xCD); // trailing garbage must be rejected, not ignored
        assert!(matches!(
            SurfaceTexture::parse(&b),
            Err(TexError::WrongSize { want: 17, .. })
        ));
        let b = st_bytes(0x0500_0001, 0, 2, &[0x0600_0000, 0x0600_0001]);
        assert!(matches!(
            SurfaceTexture::parse(&b[..19]),
            Err(TexError::WrongSize { want: 21, .. })
        ));
        assert!(matches!(
            SurfaceTexture::parse(&b[..8]),
            Err(TexError::Truncated { .. })
        ));
    }

    #[test]
    fn surfacetexture_levels_must_be_rendersurface_dids() {
        let b = st_bytes(0x0500_0001, 0, 2, &[0x0500_0002]);
        assert_eq!(
            SurfaceTexture::parse(&b),
            Err(TexError::LevelDidOutOfRange(0x0500_0002))
        );
        let b = st_bytes(0x0500_0001, 0, 2, &[0x0800_0000]);
        assert_eq!(
            SurfaceTexture::parse(&b),
            Err(TexError::LevelDidOutOfRange(0x0800_0000))
        );
    }

    // ---- Palette (§3.4)

    #[test]
    fn palette_parses_and_size_is_byte_exact() {
        let b = pal_bytes(0x0400_10AF, &[0xFF11_2233, 0x0000_0000]);
        let p = Palette::parse(&b).unwrap();
        assert_eq!(p.id, DataId::new(0x0400_10AF));
        assert_eq!(p.colors, vec![0xFF11_2233, 0x0000_0000]);

        let mut b = pal_bytes(0x0400_0001, &[0]);
        b.push(0);
        assert!(matches!(
            Palette::parse(&b),
            Err(TexError::WrongSize { want: 12, .. })
        ));
    }

    #[test]
    fn palette_disk_bytes_are_bgra() {
        // §3.4: 0xAARRGGBB stored little-endian is B, G, R, A on disk.
        let b = pal_bytes(0x0400_0001, &[0xAABB_CCDD]);
        assert_eq!(&b[8..12], &[0xDD, 0xCC, 0xBB, 0xAA]);
    }

    #[test]
    fn palette_256_expands_8x() {
        // §3.4: each color replicated into 8 consecutive slots.
        let colors: Vec<u32> = (0..256u32).collect();
        let p = Palette::parse(&pal_bytes(0x0400_0001, &colors)).unwrap();
        let eff = p.effective_colors();
        assert_eq!(eff.len(), 2048);
        assert_eq!(eff[0..8], [0; 8]);
        assert_eq!(eff[8], 1);
        assert_eq!(eff[2047], 255);
        // Any other count passes through untouched.
        let p = Palette::parse(&pal_bytes(0x0400_0001, &[1, 2, 3])).unwrap();
        assert_eq!(p.effective_colors().len(), 3);
    }

    // ---- RenderSurface parsing (§3.3)

    #[test]
    fn rendersurface_a8r8g8b8_roundtrips() {
        // One pixel, ARGB 0x11223344 stored LE: B, G, R, A.
        let b = rs_bytes(0x0600_105F, 6, 1, 1, 0x15, &[0x44, 0x33, 0x22, 0x11], None);
        let rs = RenderSurface::parse(&b).unwrap();
        assert_eq!(rs.id, DataId::new(0x0600_105F));
        assert_eq!(rs.category, 6);
        assert_eq!((rs.width, rs.height), (1, 1));
        assert_eq!(rs.format.name, "A8R8G8B8");
        assert_eq!(rs.palette_did, None);
        let px = rgba_of(rs.decode(None, false).unwrap());
        assert_eq!(px, vec![0x22, 0x33, 0x44, 0x11]);
    }

    #[test]
    fn rendersurface_size_law_is_enforced() {
        // imageSize must equal w*h*bpp/8 exactly (§3.3): 2x2 A8R8G8B8 wants 16.
        let b = rs_bytes(0x0600_0001, 0, 2, 2, 0x15, &[0u8; 12], None);
        assert_eq!(
            RenderSurface::parse(&b),
            Err(TexError::SizeFormula {
                width: 2,
                height: 2,
                bpp: 32,
                image_size: 12
            })
        );
        // Right imageSize but surplus record bytes: byte-exact size law.
        let mut b = rs_bytes(0x0600_0001, 0, 1, 1, 0x15, &[0u8; 4], None);
        b.push(0xCD);
        assert!(matches!(
            RenderSurface::parse(&b),
            Err(TexError::WrongSize { want: 28, .. })
        ));
    }

    #[test]
    fn rendersurface_rejects_unknown_and_unspecced_formats() {
        let b = rs_bytes(0x0600_0001, 0, 1, 1, 0x22, &[0u8; 4], None);
        assert_eq!(RenderSurface::parse(&b), Err(TexError::UnknownFormat(0x22)));
        // Depth formats are in the client's accept set but their per-id bpp is
        // unspecced ("16/32", §3.5) — rejected explicitly, not misparsed.
        let b = rs_bytes(0x0600_0001, 0, 1, 1, 0x4B, &[0u8; 4], None);
        assert_eq!(
            RenderSurface::parse(&b),
            Err(TexError::DepthFormatUnspecced(0x4B))
        );
    }

    #[test]
    fn rendersurface_v8u8_parses_but_does_not_decode() {
        let b = rs_bytes(0x0600_0001, 0, 1, 1, 0x3C, &[0x12, 0x34], None);
        let rs = RenderSurface::parse(&b).unwrap();
        assert_eq!(rs.format.name, "V8U8");
        assert_eq!(
            rs.decode(None, false),
            Err(TexError::SignedFormatUndecodable(0x3C))
        );
    }

    #[test]
    fn rendersurface_jpeg_stores_zero_dims_and_skips_the_size_law() {
        let stream = [0xFF, 0xD8, 0x00, 0x01, 0x02, 0xFF, 0xD9];
        let b = rs_bytes(0x0600_6290, 0, 0, 0, 0x1F4, &stream, None);
        let rs = RenderSurface::parse(&b).unwrap();
        assert_eq!(rs.format.name, "RAW_JPEG");
        assert_eq!(
            rs.decode(None, false).unwrap(),
            DecodedImage::Jpeg(stream.to_vec())
        );
        // Nonzero stored dims are a §4 violation for JPEG.
        let b = rs_bytes(0x0600_6290, 0, 640, 480, 0x1F4, &stream, None);
        assert_eq!(
            RenderSurface::parse(&b),
            Err(TexError::JpegDimsNonzero {
                width: 640,
                height: 480
            })
        );
    }

    // ---- linear formats (§3.5 masks)

    #[test]
    fn r8g8b8_is_three_bytes_per_pixel_opaque() {
        // Two pixels: LE bytes are B, G, R. No alpha mask → opaque out.
        let b = rs_bytes(
            0x0600_0001,
            0,
            2,
            1,
            0x14,
            &[0x33, 0x22, 0x11, 0xCC, 0xBB, 0xAA],
            None,
        );
        let px = rgba_of(
            RenderSurface::parse(&b)
                .unwrap()
                .decode(None, false)
                .unwrap(),
        );
        assert_eq!(px, vec![0x11, 0x22, 0x33, 0xFF, 0xAA, 0xBB, 0xCC, 0xFF]);
    }

    #[test]
    fn r5g6b5_replicates_bits() {
        // 0xF800 = full red; 0x8410 = r 16, g 32, b 16 exercising replication:
        // 5-bit 16 → 132, 6-bit 32 → 130.
        let b = rs_bytes(0x0600_0001, 0, 2, 1, 0x17, &[0x00, 0xF8, 0x10, 0x84], None);
        let px = rgba_of(
            RenderSurface::parse(&b)
                .unwrap()
                .decode(None, false)
                .unwrap(),
        );
        assert_eq!(px, vec![255, 0, 0, 255, 132, 130, 132, 255]);
    }

    #[test]
    fn a4r4g4b4_replicates_nibbles() {
        // 0x1234: A=1→17, R=2→34, G=3→51, B=4→68.
        let b = rs_bytes(0x0600_0001, 0, 1, 1, 0x1A, &[0x34, 0x12], None);
        let px = rgba_of(
            RenderSurface::parse(&b)
                .unwrap()
                .decode(None, false)
                .unwrap(),
        );
        assert_eq!(px, vec![34, 51, 68, 17]);
    }

    #[test]
    fn a8_is_alpha_only() {
        let b = rs_bytes(0x0600_0001, 0, 2, 1, 0x1C, &[0x00, 0x80], None);
        let px = rgba_of(
            RenderSurface::parse(&b)
                .unwrap()
                .decode(None, false)
                .unwrap(),
        );
        assert_eq!(px, vec![0, 0, 0, 0x00, 0, 0, 0, 0x80]);
    }

    #[test]
    fn lscape_r8g8b8_masks_match_r8g8b8() {
        // §3.5: 0xF3 carries the same masks as 0x14, byte order and all.
        let data = [0x33, 0x22, 0x11];
        let a = rs_bytes(0x0600_0001, 0, 1, 1, 0x14, &data, None);
        let b = rs_bytes(0x0600_0001, 0, 1, 1, 0xF3, &data, None);
        assert_eq!(
            rgba_of(
                RenderSurface::parse(&a)
                    .unwrap()
                    .decode(None, false)
                    .unwrap()
            ),
            rgba_of(
                RenderSurface::parse(&b)
                    .unwrap()
                    .decode(None, false)
                    .unwrap()
            ),
        );
    }

    // ---- paletted formats (§3.3 tail, §3.6 application)

    #[test]
    fn p8_requires_tail_and_palette_and_bounds_checks() {
        // Missing 4-byte palette tail → wrong size (24 + 1 + 4 = 29).
        let no_tail = rs_bytes(0x0600_0001, 0, 1, 1, 0x29, &[0], None);
        assert!(matches!(
            RenderSurface::parse(&no_tail),
            Err(TexError::WrongSize { want: 29, .. })
        ));
        // Tail outside the Palette DID range is rejected.
        let bad = rs_bytes(0x0600_0001, 0, 1, 1, 0x29, &[0], Some(0x0500_0000));
        assert_eq!(
            RenderSurface::parse(&bad),
            Err(TexError::PaletteDidOutOfRange(0x0500_0000))
        );

        let b = rs_bytes(0x0600_0001, 0, 2, 1, 0x29, &[1, 9], Some(0x0400_0001));
        let rs = RenderSurface::parse(&b).unwrap();
        assert_eq!(rs.palette_did, Some(DataId::new(0x0400_0001)));
        assert_eq!(rs.decode(None, false), Err(TexError::MissingPalette));

        let pal = Palette::parse(&pal_bytes(0x0400_0001, &[0xFF00_0000; 10])).unwrap();
        // Index 9 < 10 decodes; a 4-color palette makes index 9 an error (§6).
        assert!(rs.decode(Some(&pal), false).is_ok());
        let small = Palette::parse(&pal_bytes(0x0400_0001, &[0; 4])).unwrap();
        assert_eq!(
            rs.decode(Some(&small), false),
            Err(TexError::IndexOutOfPalette {
                index: 9,
                colors: 4
            })
        );
    }

    #[test]
    fn index16_reads_u16_le_indices_verbatim() {
        // Palette entry 0x0102 is ARGB 0xAABBCCDD.
        let mut colors = vec![0u32; 0x800];
        colors[0x0102] = 0xAABB_CCDD;
        let pal = Palette::parse(&pal_bytes(0x0400_0001, &colors)).unwrap();
        let b = rs_bytes(0x0600_0001, 0, 1, 1, 0x65, &[0x02, 0x01], Some(0x0400_0001));
        let px = rgba_of(
            RenderSurface::parse(&b)
                .unwrap()
                .decode(Some(&pal), false)
                .unwrap(),
        );
        assert_eq!(px, vec![0xBB, 0xCC, 0xDD, 0xAA]);
    }

    #[test]
    fn low_index_transparency_is_opt_in() {
        // §3.6: index < 8 → fully transparent, only when the caller asks.
        let pal = Palette::parse(&pal_bytes(0x0400_0001, &[0xFFAA_BBCC; 16])).unwrap();
        let b = rs_bytes(0x0600_0001, 0, 2, 1, 0x29, &[7, 8], Some(0x0400_0001));
        let rs = RenderSurface::parse(&b).unwrap();
        let plain = rgba_of(rs.decode(Some(&pal), false).unwrap());
        assert_eq!(plain, vec![0xAA, 0xBB, 0xCC, 0xFF, 0xAA, 0xBB, 0xCC, 0xFF]);
        let masked = rgba_of(rs.decode(Some(&pal), true).unwrap());
        assert_eq!(masked, vec![0, 0, 0, 0, 0xAA, 0xBB, 0xCC, 0xFF]);
    }

    // ---- DXT (§3.5)

    /// BC1 color block: endpoints red (0xF800) and blue (0x001F), selectors
    /// 0,1,2,3 for the first row, 0 for the rest.
    fn bc1_block_4color() -> [u8; 8] {
        [0x00, 0xF8, 0x1F, 0x00, 0xE4, 0x00, 0x00, 0x00]
    }

    #[test]
    fn dxt1_four_color_mode() {
        // c0 > c1 → 4-color: red, blue, (2r+b)/3, (r+2b)/3 (§3.5).
        let b = rs_bytes(0x0600_0001, 0, 4, 4, 0x3154_5844, &bc1_block_4color(), None);
        let rs = RenderSurface::parse(&b).unwrap(); // imageSize law: 4*4*4/8 = 8
        let px = rgba_of(rs.decode(None, false).unwrap());
        assert_eq!(&px[0..4], &[255, 0, 0, 255]);
        assert_eq!(&px[4..8], &[0, 0, 255, 255]);
        assert_eq!(&px[8..12], &[170, 0, 85, 255]);
        assert_eq!(&px[12..16], &[85, 0, 170, 255]);
        assert_eq!(&px[16..20], &[255, 0, 0, 255]); // second row: selector 0
    }

    #[test]
    fn dxt1_three_color_mode_has_a_transparent_index() {
        // c0 <= c1 → 3-color + transparent: blue, red, midpoint, clear (§3.5).
        let blk = [0x1F, 0x00, 0x00, 0xF8, 0xE4, 0x00, 0x00, 0x00];
        let b = rs_bytes(0x0600_0001, 0, 4, 4, 0x3154_5844, &blk, None);
        let px = rgba_of(
            RenderSurface::parse(&b)
                .unwrap()
                .decode(None, false)
                .unwrap(),
        );
        assert_eq!(&px[0..4], &[0, 0, 255, 255]);
        assert_eq!(&px[4..8], &[255, 0, 0, 255]);
        assert_eq!(&px[8..12], &[127, 0, 127, 255]);
        assert_eq!(&px[12..16], &[0, 0, 0, 0]);
    }

    #[test]
    fn dxt3_explicit_alpha_nibbles() {
        // Alpha nibbles: texel 0 = 0x8 → 136, texel 1 = 0xF → 255 (LE nibble order).
        let mut blk = [0u8; 16];
        blk[0] = 0xF8;
        blk[8..16].copy_from_slice(&bc1_block_4color());
        let b = rs_bytes(0x0600_0001, 0, 4, 4, 0x3354_5844, &blk, None);
        let px = rgba_of(
            RenderSurface::parse(&b)
                .unwrap()
                .decode(None, false)
                .unwrap(),
        );
        assert_eq!(&px[0..4], &[255, 0, 0, 136]);
        assert_eq!(&px[4..8], &[0, 0, 255, 255]);
        assert_eq!(px[11], 0); // remaining nibbles are 0 → transparent
    }

    #[test]
    fn dxt5_interpolated_alpha_both_modes() {
        // Two blocks (8x4). Block A: a0=200 > a1=100, texel 0 selector 2 →
        // (6*200 + 100)/7 = 185. Block B: a0=100 <= a1=200, texel 0 selector 6
        // → 0, texel 1 selector 7 → 255, others selector 0 → 100.
        let mut data = [0u8; 32];
        data[0] = 200;
        data[1] = 100;
        data[2] = 0x02; // 3-bit selectors, texel 0 = 2
        data[8..16].copy_from_slice(&bc1_block_4color());
        data[16] = 100;
        data[17] = 200;
        data[18] = 0x3E; // texel 0 = 0b110, texel 1 = 0b111
        data[24..32].copy_from_slice(&bc1_block_4color());
        let b = rs_bytes(0x0600_0001, 0, 8, 4, 0x3554_5844, &data, None);
        let px = rgba_of(
            RenderSurface::parse(&b)
                .unwrap()
                .decode(None, false)
                .unwrap(),
        );
        assert_eq!(px[3], 185);
        assert_eq!(px[7], 200); // block A texel 1: selector 0 → a0
        assert_eq!(px[16 + 3], 0); // block B texel 0
        assert_eq!(px[20 + 3], 255); // block B texel 1
        assert_eq!(px[24 + 3], 100); // block B texel 2: selector 0 → a0
    }

    #[test]
    fn dxt_decode_needs_whole_blocks() {
        // 2x2 DXT1 satisfies the size law (2*2*4/8 = 2 bytes) but cannot form a
        // 4x4 block; the decode refuses rather than inventing texels.
        let b = rs_bytes(0x0600_0001, 0, 2, 2, 0x3154_5844, &[0xAB, 0xCD], None);
        let rs = RenderSurface::parse(&b).unwrap();
        assert_eq!(
            rs.decode(None, false),
            Err(TexError::NonBlockDims {
                width: 2,
                height: 2
            })
        );
    }

    #[test]
    fn format_table_covers_the_observed_set() {
        // Every format the spec marks Observed must be present and decodable
        // machinery-wise (§3.5); a couple of reject cases pin the boundary.
        for id in [
            0x14,
            0x15,
            0x17,
            0x1A,
            0x1C,
            0x29,
            0x65,
            0xF3,
            0xF4,
            0x1F4,
            0x3154_5844,
            0x3354_5844,
            0x3554_5844,
        ] {
            assert!(pixel_format(id).is_some(), "0x{id:X} missing");
        }
        // SetFormat's reject set stays rejected: A8P8 (0x28), L8 (0x32), YUY2.
        for id in [0x28, 0x32, 0x3259_5559, 0x00, 0x7FFF_FFFF] {
            assert!(pixel_format(id).is_none(), "0x{id:X} wrongly accepted");
        }
    }

    /// palette.md §3.2/§3.3: PalSet parses byte-exact and the selection law
    /// hits the endpoint identities — v = 0.0 → entry 0, v = 1.0 → entry n−1
    /// (the 1e-6 epsilon), out-of-domain shades rejected.
    #[test]
    fn palset_roundtrip_and_selection() {
        let mut b = Vec::new();
        for w in [0x0F00_0042u32, 3, 0x0400_0001, 0x0400_0002, 0x0400_0003] {
            b.extend_from_slice(&w.to_le_bytes());
        }
        let ps = PalSet::parse(&b).unwrap();
        assert_eq!(ps.encode(), b);
        assert_eq!(ps.palette_for_shade(0.0), Some(DataId::new(0x0400_0001)));
        assert_eq!(ps.palette_for_shade(1.0), Some(DataId::new(0x0400_0003)));
        // Equal bins: 0.5 · (3 − 1e-6) truncates to 1.
        assert_eq!(ps.palette_for_shade(0.5), Some(DataId::new(0x0400_0002)));
        assert_eq!(ps.palette_for_shade(-0.01), None);
        assert_eq!(ps.palette_for_shade(1.01), None);
        assert_eq!(ps.palette_for_shade(f64::NAN), None);
        // Size law: a surplus byte is rejected.
        b.push(0);
        assert!(matches!(PalSet::parse(&b), Err(TexError::WrongSize { .. })));
    }
}

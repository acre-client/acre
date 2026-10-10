//! Resolving a terrain base-texture DID to RGBA8 pixels for upload, and a
//! terrain alpha map (`PFID_CUSTOM_LSCAPE_ALPHA`, cells.md §3.5.7) to its one
//! byte per texel.
//!
//! The chain (texture.md §3.2/§3.3/§3.6): a `SurfaceTexture` (0x05…) record
//! lists RenderSurface detail levels; `ImgTex::GetSurfaceDID` takes slot [1]
//! when `Render::ShouldDropHighDetail` says so, else slot [0] (with one level,
//! [0] unconditionally) — [`SurfaceLevel`]. The
//! `RenderSurface` (0x06…) decodes to RGBA8 top-to-bottom rows — paletted
//! formats through their default palette record (0x04…). The palette-index<8
//! transparency rule is a caller-requested convention (texture.md §3.6) that
//! terrain base textures do not use, so it stays off.

use ac_dat::texture::{DecodedImage, Palette, RenderSurface, SurfaceTexture};
use ac_dat::DatSource;
use ac_types::DataId;
use thiserror::Error;

#[derive(Debug, Error)]
pub enum TextureError {
    #[error("container: {0}")]
    Dat(#[from] ac_dat::DatError),
    #[error("texture: {0}")]
    Tex(#[from] ac_dat::TexError),
    #[error("0x{0:08X}: referenced record does not resolve")]
    MissingDid(u32),
    /// RAW_JPEG stores an undecoded JFIF stream (texture.md §3.6); nothing in
    /// the terrain path is JPEG, so hitting one is an error, not a fallback.
    #[error("0x{0:08X}: RAW_JPEG surface not supported in the terrain path")]
    Jpeg(u32),
    /// cells.md §3.5.7: a terrain alpha map is `PFID_CUSTOM_LSCAPE_ALPHA`
    /// (0xF4, 8 bpp, one channel) — anything else is not an alpha map.
    #[error("0x{0:08X}: alpha map is pixel format 0x{1:02X}, not PFID_CUSTOM_LSCAPE_ALPHA (0xF4)")]
    NotAlpha(u32, u32),
}

/// A terrain alpha map: one byte per texel, rows top-to-bottom — the
/// coverage of what is ALREADY in the merge buffer (cells.md §3.5.7: 0 hands
/// the texel to the new layer, 0xFF keeps the ground).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AlphaMap {
    pub width: u32,
    pub height: u32,
    pub data: Vec<u8>,
}

/// cells.md §3.5.7: `PFID_CUSTOM_LSCAPE_ALPHA`'s pixel-format id.
pub const PFID_CUSTOM_LSCAPE_ALPHA: u32 = 0xF4;

/// Load one alpha-map SurfaceTexture DID from the portal, at the level
/// `GetSurfaceDID` chooses, as its raw bytes — the format is checked, nothing
/// is widened.
pub fn load_alpha_map<P: DatSource>(
    portal: &mut P,
    did: DataId,
    level: SurfaceLevel,
) -> Result<AlphaMap, TextureError> {
    load_alpha_map_routed(&mut PortalPool::portal_only(portal), did, level)
}

/// [`load_alpha_map`] with every read through the portal POOL.
pub fn load_alpha_map_routed<P: DatSource>(
    pool: &mut PortalPool<'_, P>,
    did: DataId,
    level: SurfaceLevel,
) -> Result<AlphaMap, TextureError> {
    let st = SurfaceTexture::parse(&pool_record(pool, did)?)?;
    let rs = RenderSurface::parse(&pool_record(pool, level.did_of(&st))?)?;
    if rs.format.id != PFID_CUSTOM_LSCAPE_ALPHA {
        return Err(TextureError::NotAlpha(rs.id.raw(), rs.format.id));
    }
    Ok(AlphaMap {
        width: rs.width,
        height: rs.height,
        data: rs.data,
    })
}

/// texture.md §3.6 *"Level selection"* — `ImgTex::GetSurfaceDID`: with two
/// source levels, `[1]` when the renderer says to drop high detail, else
/// `[0]`; with one level, `[0]` unconditionally. `world/cells.md` §7 names the
/// predicate for a TexMerge input: level 0 only when the high-res DAT is
/// present **and** `Render.EnvironmentTextureDetail == 0`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SurfaceLevel {
    /// `ShouldDropHighDetail` false: slot 0.
    HighDetail,
    /// `ShouldDropHighDetail` true: slot 1 (slot 0 of a one-level texture).
    Standard,
}

impl SurfaceLevel {
    /// `GetSurfaceDID` over a parsed SurfaceTexture.
    pub fn did_of(self, st: &SurfaceTexture) -> DataId {
        match self {
            SurfaceLevel::HighDetail => st.high_detail(),
            SurfaceLevel::Standard => st.standard_detail(),
        }
    }
}

/// A decoded RGBA8 image, rows top-to-bottom.
#[derive(Debug, Clone)]
pub struct RgbaImage {
    pub width: u32,
    pub height: u32,
    pub data: Vec<u8>,
}

/// `CLCache::GetDiskController`'s portal POOL (`dat/dataid.md` §3.3):
/// `client_portal.dat` and the high-resolution slot `m_DatFiles[3]`. A portal-type
/// read probes the highres file's directory first (`DiskController::IsMember`, a
/// lookup) and falls back to the portal; with no file opened into the slot the probe
/// simply fails. Only a SurfaceTexture's level-0 RenderSurface ever resolves there
/// (`dat/dataid.md` §3.3.1: the file holds RenderSurfaces only).
pub struct PortalPool<'a, P: DatSource> {
    pub portal: &'a mut P,
    pub highres: Option<&'a mut P>,
}

impl<'a, P: DatSource> PortalPool<'a, P> {
    /// The pool with nothing in the highres slot.
    pub fn portal_only(portal: &'a mut P) -> Self {
        PortalPool {
            portal,
            highres: None,
        }
    }

    /// One record, routed by `ac_dat::did::route_with_highres`; `None` when neither
    /// file holds it (or the DID is unroutable — `GetDiskController`'s NULL).
    pub fn read(&mut self, did: DataId) -> Result<Option<Vec<u8>>, ac_dat::DatError> {
        let hit = match self.highres.as_deref_mut() {
            Some(h) => h.lookup(did)?,
            None => None,
        };
        let q = ac_dat::did::QualifiedDataId::bare(did);
        match ac_dat::did::route_with_highres(q, |_| hit.is_some()) {
            Some(ac_dat::did::DatFileIndex::Highres) => match (self.highres.as_deref_mut(), hit) {
                (Some(h), Some(e)) => Ok(Some(h.read(&e)?)),
                _ => Ok(None),
            },
            Some(_) => match self.portal.lookup(did)? {
                Some(e) => Ok(Some(self.portal.read(&e)?)),
                None => Ok(None),
            },
            None => Ok(None),
        }
    }
}

fn pool_record<P: DatSource>(
    pool: &mut PortalPool<'_, P>,
    did: DataId,
) -> Result<Vec<u8>, TextureError> {
    pool.read(did)?.ok_or(TextureError::MissingDid(did.raw()))
}

/// Load one SurfaceTexture DID from the portal to RGBA8, at the high-detail
/// level (slot 0).
pub fn load_surface_texture<P: DatSource>(
    portal: &mut P,
    did: DataId,
) -> Result<RgbaImage, TextureError> {
    load_surface_texture_at(portal, did, SurfaceLevel::HighDetail)
}

/// Load one SurfaceTexture DID from the portal to RGBA8 at the level
/// `GetSurfaceDID` chooses.
pub fn load_surface_texture_at<P: DatSource>(
    portal: &mut P,
    did: DataId,
    level: SurfaceLevel,
) -> Result<RgbaImage, TextureError> {
    load_surface_texture_routed(&mut PortalPool::portal_only(portal), did, level)
}

/// [`load_surface_texture_at`] with every read through the portal POOL.
pub fn load_surface_texture_routed<P: DatSource>(
    pool: &mut PortalPool<'_, P>,
    did: DataId,
    level: SurfaceLevel,
) -> Result<RgbaImage, TextureError> {
    let st = SurfaceTexture::parse(&pool_record(pool, did)?)?;
    let rs = RenderSurface::parse(&pool_record(pool, level.did_of(&st))?)?;
    let palette = match rs.palette_did {
        Some(p) => Some(Palette::parse(&pool_record(pool, p)?)?),
        None => None,
    };
    match rs.decode(palette.as_ref(), false)? {
        DecodedImage::Rgba {
            width,
            height,
            data,
        } => Ok(RgbaImage {
            width,
            height,
            data,
        }),
        DecodedImage::Jpeg(_) => Err(TextureError::Jpeg(rs.id.raw())),
    }
}

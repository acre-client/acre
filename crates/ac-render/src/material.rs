//! The CSurface material layer — `specs/render/material.md` §3.3–§3.6.
//!
//! This module turns a SURFACE record into what the device needs: the
//! load-completion law (`CSurface::InitEnd`, §3.3 — texture resolve, palette
//! adopt, the paletted→RGBA bake with the clipmap transparency rule, the
//! 0x10 OR-in), the **binding law** (`D3DPolyRender::SetSurface`, §3.4 — the
//! blend dispatch, the clipmap alpha-test refs, the translucency-derived
//! alpha, the depth-write law), the **subset mask byte** (`ConstructMesh`,
//! §3.5) and the **defer decision** (`DrawMesh`, §3.6). The two deferred
//! lists themselves live with the draw code (`statics`).
//!
//! Config-registry values are pinned at their §3.4/§3.6 defaults
//! (`AlphaDelayMask` 0x0E, alpha-test refs 100/200) — the spec fixes the
//! laws, the defaults are re-read constants, and a parity screenshot must pin
//! them (§4). `Render.MultiPassAlpha` is a player PREFERENCE, not a config
//! value: [`multipass_alpha`] holds the player's (item LG4).

use crate::texture::RgbaImage;
use crate::texture::{PortalPool, SurfaceLevel};
use ac_dat::surface::{self, SurfaceBase, SurfaceRecord};
use ac_dat::texture::{DecodedImage, Palette, PixelFormat, RenderSurface, SurfaceTexture};
use ac_dat::DatSource;
use ac_types::DataId;
use std::collections::HashMap;
use thiserror::Error;

/// §3.4: the alpha-test reference when the bound texture kept a palette
/// (`RenderD3D.256AlphaTestRef` default).
pub const ALPHA_TEST_REF_PALETTED: u8 = 100;
/// §3.4: the reference for non-paletted (DXT/linear) textures
/// (`RenderD3D.DDSAlphaTestRef` default).
pub const ALPHA_TEST_REF_DDS: u8 = 200;
/// §3.6: `s_AlphaDelayMask` default — defer blend-class + translucent +
/// clipmap; stippled-only subsets always draw inline.
pub const ALPHA_DELAY_MASK_DEFAULT: u8 = 0x0E;
/// §3.6: both deferred lists are fixed arrays of 3,000 entries; overflow
/// subsets are silently not drawn that frame.
pub const ALPHA_LIST_CAP: usize = 3000;

#[derive(Debug, Error)]
pub enum MaterialError {
    #[error("container: {0}")]
    Dat(#[from] ac_dat::DatError),
    #[error("surface record: {0}")]
    Surface(#[from] ac_dat::SurfaceError),
    #[error("texture record: {0}")]
    Tex(#[from] ac_dat::TexError),
    #[error("0x{0:08X}: referenced record does not resolve")]
    MissingDid(u32),
    #[error("0x{0:08X}: RAW_JPEG surface not supported in the world draw path")]
    Jpeg(u32),
}

/// clothing.md §3.7–§3.8: the per-part appearance override a material load
/// consults — the copy-on-write clone's *effect*, without mutating any
/// shared record. Both maps key by ORIGINAL ids, matching retail's
/// `GetOriginalTextureMapID`/`GetOriginalPaletteID` scans.
#[derive(Debug, Clone, Copy, Default)]
pub struct SurfaceOverride<'a> {
    /// `SetTextureMap`: original SurfaceTexture DID → replacement.
    pub texture_swaps: Option<&'a HashMap<u32, DataId>>,
    /// `SetPalette`/`UsePalette`: the ObjDesc base palette id and the
    /// modified 2048-colour palette (clothing.md §3.6/§3.8). Applied when
    /// this surface's adopted palette equals the base id — the part-level
    /// `GetOriginalPaletteID` match surfaced at the surface (a stated
    /// simplification; the part-level join is not specced further).
    pub palette: Option<(DataId, &'a [u32], Option<DataId>)>,
}

/// **Item MM2 — one texture's ONE CPU copy, in the device format** (`world/memory.md` §3.6
/// M2, §3.1 (b)): what `ImgTex`'s system copy holds. The DAT record's bytes are moved in at
/// load (no second copy, §3.1 step 1); nothing decoded is kept beside it (X1). The device
/// copy is made from it at first draw: a DXT chain as its own encoded levels
/// (`sampling::upload_dxt_chain`, item MM7), a 32-bit record's levels from
/// [`TexBits::device_levels`].
#[derive(Debug)]
pub enum TexBits {
    /// A FourCC (DXT) record: its FULL chain, compressed (`dat/texture.md` §3.6.1 (b)/(c)/(g),
    /// item MM5) — level 0 the DAT's blocks byte for byte, each later level D3DX's re-encode of
    /// the box average of the decoded level above (`ac_dat::dxt`, `dat/dxt-codec.md`).
    Compressed(DxtChain),
    /// 32-bit texels: a paletted record's expansion at the source size (§3.1 step 5,
    /// `ImgTex::Combine`), or a linear record's texels in the device's 32-bit format.
    Expanded(RgbaImage),
    /// **Item MM8** — a paletted (P8 / INDEX16) record's INDEX bits, as the SURFACETEXTURE
    /// record keeps them (`world/memory.md` §3.1 step 5: *"keeps its CPU index bits (no
    /// SCRATCH surface for those formats)"*): never uploaded — the consuming surface holds the
    /// COMBINED texture instead and releases this record, which parks on the SURFACETEXTURE
    /// free list with these bits until the FIFO destroys it.
    Indexed(RenderSurface),
}

/// **Item MM3 — the texture RECORD: its one CPU copy and its one device copy**
/// (`world/memory.md` §3.6 M2 / M3, §3.1 step 6): `ImgTex` holds `m_pSystemMemTexture` and
/// `m_pRenderTexture` side by side, so the device copy belongs to the texture, not to whichever
/// renderer draws it. Every renderer that draws this record shares [`TexRecord::device`]; S9's
/// two use stamps are the resource's, on it too.
///
/// **Item MM11** (`dat/texture.md` §3.6.1 (j)): the record links itself into the one resource list
/// ([`crate::resources`]) and the texture-detail flush purges it there; its mutable half is
/// [`TexCore`], shared with that list.
#[derive(Debug)]
pub struct TexRecord {
    core: std::sync::Arc<TexCore>,
    /// **Item MM10** — a COMBINED texture's `m_TextureCode`: its word in `texture_table`, and
    /// the table, so the record's destructor leaves the table (`world/memory.md` §3.1 step 7:
    /// *"A combined texture is destroyed in the call that drops its last link"* — the `Arc`'s last
    /// drop runs this `Drop`). `None` for every other record (code 0).
    combined: Option<CombinedLink>,
    /// Item MM11: the record's entry in `s_Resources` — unlinked when the record dies.
    _link: crate::resources::ResourceLink,
}

/// **Item MM11 — what a whole-list purge reaches on a texture record** (`dat/texture.md`
/// §3.6.1 (j) items 2 / 5 / 6, `render/pipeline.md` §3.10.5.1 (c)): the CPU copy (`m_pSystemMemTexture`;
/// `None` once the walk freed its texels), the device copy, the lost flag (+0x08), the
/// `fCurrentTextureScale` the CPU copy was built at, and — a non-paletted DAT texture — the
/// RenderSurface record it was loaded from (the level `GetSurfaceDID` chose at load, never
/// re-picked: item 7).
#[derive(Debug)]
pub struct TexCore {
    cpu: std::sync::RwLock<Option<std::sync::Arc<TexBits>>>,
    pub device: DeviceCopy,
    lost: std::sync::atomic::AtomicBool,
    scale: std::sync::atomic::AtomicU32,
    source: Option<DataId>,
    /// The record is FourCC (DXT) — fixed at load; a rebuild re-reads the same record.
    fourcc: bool,
}

impl TexCore {
    /// The CPU copy — `None` while its texels are freed (lost, not yet drawn). No lock is held
    /// past this call.
    pub fn bits(&self) -> Option<std::sync::Arc<TexBits>> {
        self.cpu
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    fn set_bits(&self, bits: Option<TexBits>) {
        let old = std::mem::replace(
            &mut *self
                .cpu
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
            bits.map(std::sync::Arc::new),
        );
        drop(old);
    }

    /// The `fCurrentTextureScale` the CPU copy was built at — what its device copy is reduced by.
    pub fn scale(&self) -> u32 {
        self.scale.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// The record's lost flag (+0x08).
    pub fn is_lost(&self) -> bool {
        self.lost.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// The record is a FourCC (DXT) texture.
    pub fn is_fourcc(&self) -> bool {
        self.fourcc
    }

    /// The record holds a paletted texture's INDEX bits (item MM8).
    pub fn is_indexed(&self) -> bool {
        matches!(self.bits().as_deref(), Some(TexBits::Indexed(_)))
    }

    /// The CPU copy's bytes (the store census; 0 while freed).
    pub fn bytes(&self) -> usize {
        self.bits().map_or(0, |b| b.bytes())
    }

    /// The texture's stored dimensions (0 × 0 while freed).
    pub fn size(&self) -> (u32, u32) {
        self.bits().map_or((0, 0), |b| b.size())
    }

    /// **Step 2 of the flush — `ImgTex::PurgeResource` and its copies' own entries**
    /// (`dat/texture.md` §3.6.1 (j) item 2 with A·R456's correction): the device copy released;
    /// a non-paletted DAT texture's CPU copy's texels freed (the empty record stays); a combined
    /// texture keeps its expansion — [DERIVED — ours: retail destroys it at its last link and
    /// re-makes it in step 3 (item 3); this client's expansion is the source-size 32-bit image,
    /// the scale applied at the upload (item MM9's 32-bit arm), so step 3's re-make is its scale
    /// and its device copy, `remake_combined`]; an indexed record has no copy to free. Marked lost.
    pub(crate) fn purge(&self) -> bool {
        self.device.release();
        if self.source.is_some() {
            self.set_bits(None);
        }
        self.lost.store(true, std::sync::atomic::Ordering::Relaxed);
        true
    }

    /// Step 3's handler-2 arm, `CreateCombinedTexture` at a table miss: the combined texture made
    /// again at the `fCurrentTextureScale` the arm just stored (item 3), synchronously; its device
    /// copy is made from it at its next draw.
    pub(crate) fn remake_combined(&self) {
        self.device.release();
        self.scale
            .store(texture_scale(), std::sync::atomic::Ordering::Relaxed);
        self.lost.store(false, std::sync::atomic::Ordering::Relaxed);
    }

    /// **`ImgTex::GetD3DTexture` on a lost record → `ImgTex::RestoreResource`** (§3.6.1 (j) item
    /// 5): the same RenderSurface record re-read from the DAT, then `CreateD3DTexture` builds
    /// the new CPU copy at `fCurrentTextureScale` **as it stands at that moment** (nothing on the
    /// draw chain writes it). A record with no source (combined, indexed) is only un-marked.
    pub fn restore_if_lost(&self) {
        if !self.is_lost() {
            return;
        }
        if let Some(did) = self.source {
            let scale = texture_scale();
            match rebuild_plain(did) {
                Ok(bits) => {
                    self.scale
                        .store(scale, std::sync::atomic::Ordering::Relaxed);
                    self.set_bits(Some(bits));
                }
                Err(e) => println!("texture {:#010x}: restore failed: {e}", did.raw()),
            }
        }
        self.lost.store(false, std::sync::atomic::Ordering::Relaxed);
    }
}

/// The combined texture's place in the table (item MM10).
#[derive(Debug)]
struct CombinedLink {
    word: u64,
    table: std::sync::Weak<
        std::sync::Mutex<std::collections::HashMap<u64, std::sync::Weak<TexRecord>>>,
    >,
}

impl TexRecord {
    /// A record with no DAT source of its own (a combined expansion, an indexed record, a
    /// synthetic texture), built at the live `fCurrentTextureScale`.
    pub fn new(bits: TexBits) -> TexRecord {
        TexRecord::with_source(bits, None)
    }

    /// A non-paletted DAT texture loaded from RenderSurface `source` (item MM11: what a lost
    /// record is rebuilt from at its next draw).
    pub fn from_dat(bits: TexBits, source: DataId) -> TexRecord {
        TexRecord::with_source(bits, Some(source))
    }

    fn with_source(bits: TexBits, source: Option<DataId>) -> TexRecord {
        let fourcc = matches!(bits, TexBits::Compressed(_));
        let core = std::sync::Arc::new(TexCore {
            fourcc,
            cpu: std::sync::RwLock::new(Some(std::sync::Arc::new(bits))),
            device: DeviceCopy::new(),
            lost: std::sync::atomic::AtomicBool::new(false),
            scale: std::sync::atomic::AtomicU32::new(texture_scale()),
            source,
        });
        let _link = crate::resources::ResourceLink::texture(&core);
        TexRecord {
            core,
            combined: None,
            _link,
        }
    }

    /// The shared half the resource list holds.
    pub fn core(&self) -> &std::sync::Arc<TexCore> {
        &self.core
    }
}

impl Drop for TexRecord {
    /// `~ImgTex` (`world/memory.md` §3.1 step 7, A·R454): a non-zero texture code leaves
    /// `texture_table` under its word — inside the release that dropped the last link, no tick.
    fn drop(&mut self) {
        if let Some(link) = self.combined.take() {
            if let Some(table) = link.table.upgrade() {
                if let Ok(mut t) = table.lock() {
                    // The entry is this record's (its `Weak` has no strong holder left); a word
                    // re-made by a newer texture after this one died is not ours to remove.
                    if t.get(&link.word).is_some_and(|w| w.strong_count() == 0) {
                        t.remove(&link.word);
                    }
                }
            }
        }
    }
}

impl std::ops::Deref for TexRecord {
    type Target = TexCore;
    fn deref(&self) -> &TexCore {
        &self.core
    }
}

/// **Item MM3 — M3's device copy, on the texture record** (`world/memory.md` §3.1 step 6,
/// S9 / S10): made lazily by the first draw that binds the texture (`ImgTex::GetD3DTexture`),
/// whichever renderer it is; kept until S10 purges it or the record dies. `made` counts the
/// copies made, so a renderer's bind group over an older copy is known stale.
#[derive(Debug)]
pub struct DeviceCopy {
    view: std::sync::Mutex<Option<wgpu::TextureView>>,
    made: std::sync::atomic::AtomicU64,
    /// S9 `m_TimeUsed` — `f64` bits of the clock at the last use.
    time_used: std::sync::atomic::AtomicU64,
    /// S9 `m_FrameUsed` — the device frame stamp at the last use.
    frame_used: std::sync::atomic::AtomicU64,
}

impl DeviceCopy {
    fn new() -> DeviceCopy {
        DeviceCopy {
            view: std::sync::Mutex::new(None),
            made: std::sync::atomic::AtomicU64::new(0),
            time_used: std::sync::atomic::AtomicU64::new(0f64.to_bits()),
            frame_used: std::sync::atomic::AtomicU64::new(u64::MAX),
        }
    }

    /// `Get2DTextureD3D`'s restamp: S9's two stamps take this use's clock.
    pub fn stamp(&self, now: f64, frame: u64) {
        use std::sync::atomic::Ordering::Relaxed;
        self.time_used.store(now.to_bits(), Relaxed);
        self.frame_used.store(frame, Relaxed);
    }

    /// The device copy with the count of copies made so far (its identity), `None` when there is
    /// none (first draw, purged by S10, or released by a whole-list purge).
    pub fn current(&self) -> Option<(wgpu::TextureView, u64)> {
        let slot = self.view.lock().expect("device copy");
        slot.clone()
            .map(|v| (v, self.made.load(std::sync::atomic::Ordering::Relaxed)))
    }

    /// Item MM11: install a device copy made with no lock held (the caller read the CPU copy
    /// first); a copy already there is kept. Answers the live copy and its identity.
    pub fn install(&self, view: wgpu::TextureView) -> (wgpu::TextureView, u64) {
        use std::sync::atomic::Ordering::Relaxed;
        let mut slot = self.view.lock().expect("device copy");
        if slot.is_none() {
            *slot = Some(view);
            self.made.fetch_add(1, Relaxed);
        }
        let view = slot.clone().expect("installed above");
        (view, self.made.load(Relaxed))
    }

    /// Item MM11: the whole-list purge's release of the device copy, whatever its use stamps.
    fn release(&self) {
        let old = self.view.lock().expect("device copy").take();
        drop(old);
    }

    /// The live copy's identity, `None` when there is no device copy.
    pub fn live(&self) -> Option<u64> {
        let slot = self.view.lock().expect("device copy");
        slot.as_ref()
            .map(|_| self.made.load(std::sync::atomic::Ordering::Relaxed))
    }

    /// S10's per-resource test (`PurgeOldResources`): drop the device copy when it exists, is
    /// not used this `frame`, is of non-zero size (`bytes`) and was last used MORE than `age`
    /// seconds before `now`. Answers whether it was dropped.
    pub fn purge_if_old(&self, now: f64, frame: u64, age: f64, bytes: usize) -> bool {
        use std::sync::atomic::Ordering::Relaxed;
        let mut slot = self.view.lock().expect("device copy");
        if slot.is_none() || bytes == 0 || self.frame_used.load(Relaxed) == frame {
            return false;
        }
        if now - f64::from_bits(self.time_used.load(Relaxed)) <= age {
            return false;
        }
        *slot = None;
        true
    }
}

/// **Item MM5 — a DXT texture's CPU copy: the whole chain, in the record's own format**
/// (`dat/texture.md` §3.6.1 (b)/(g), `world/memory.md` §3.6 M2). Built once, at the record's
/// load, by the cascade: level `i` from level `i−1`'s encoded bytes ([`ac_dat::dxt::chain`]).
#[derive(Debug)]
pub struct DxtChain {
    /// The RenderSurface the chain was made from.
    pub id: DataId,
    pub format: &'static PixelFormat,
    /// Level 0's dimensions; level `i` is `max(1, w >> i) × max(1, h >> i)`. **Item MM9:** the
    /// REDUCED size `(w', h')` of §3.6.1 (a) at the texture scale the chain was built under.
    pub width: u32,
    pub height: u32,
    /// `levels = min(4, ⌊log2 max(w,h)⌋ + 1)` (§3.6.1 (b)) for DXT1 / DXT3 / DXT5. [DERIVED —
    /// spec silent] level 0 alone for DXT2 / DXT4, whose encoders `dat/dxt-codec.md` §5 does not
    /// specify (no retail record).
    pub levels: Vec<Vec<u8>>,
}

impl DxtChain {
    /// §3.6.1 (g): the chain of a FourCC record already checked by `check_dxt`, at the live
    /// `fCurrentTextureScale` ([`texture_scale`]). At scale 0 the record's bits become level 0
    /// (moved, not copied). **Item MM9 — §3.6.1 (i)** at a scale `s ≠ 0`: `(w', h')` by (a)
    /// (the shift, the 8-texel floor capped at the record's own size); level 0 by (i)'s arms
    /// from the full-size DAT level in ONE step ([`ac_dat::dxt::reduced_level0`]: the blocks
    /// copied at the same size, the codec's box once at an exact half, the triangle resample at
    /// any other ratio); levels 1..n by the cascade from it, (b)'s count on `(w', h')`. Only
    /// the reduced chain is kept: the full-size bits are dropped here.
    pub fn build(rs: RenderSurface) -> DxtChain {
        DxtChain::build_at(rs, texture_scale())
    }

    /// [`Self::build`] at `scale` — the value of `fCurrentTextureScale` read once by the caller.
    pub fn build_at(rs: RenderSurface, scale: u32) -> DxtChain {
        let (mut width, mut height) = (rs.width, rs.height);
        let levels = match ac_dat::dxt::Dxt::from_format(rs.format.id) {
            Some(kind) => {
                let (w2, h2, n) = crate::sampling::mip_levels(rs.width, rs.height, scale, true);
                let level0 =
                    ac_dat::dxt::reduced_level0(kind, rs.width, rs.height, &rs.data, w2, h2);
                (width, height) = (w2, h2);
                let mut chain = ac_dat::dxt::chain(kind, w2, h2, &level0, n);
                chain[0] = if (w2, h2) == (rs.width, rs.height) {
                    rs.data
                } else {
                    level0
                };
                chain
            }
            None => vec![rs.data],
        };
        DxtChain {
            id: rs.id,
            format: rs.format,
            width,
            height,
            levels,
        }
    }

    /// Level `i`'s dimensions.
    pub fn level_size(&self, i: usize) -> (u32, u32) {
        ((self.width >> i).max(1), (self.height >> i).max(1))
    }

    /// Level `i` as 32-bit texels for the device upload — the record's DXT decode over the
    /// level's whole blocks, cropped to its size (a 2×2 or 1×1 level is one partial block).
    fn decode_level(&self, i: usize) -> RgbaImage {
        let (w, h) = self.level_size(i);
        let level = RenderSurface {
            id: self.id,
            category: 0,
            width: w.div_ceil(4) * 4,
            height: h.div_ceil(4) * 4,
            format: self.format,
            data: self.levels[i].clone(),
            palette_did: None,
        };
        let Ok(DecodedImage::Rgba { width, data, .. }) = level.decode(None, false) else {
            unreachable!("a chain level is whole blocks of a format `check_dxt` passed")
        };
        let mut out = Vec::with_capacity(w as usize * h as usize * 4);
        for row in data.chunks(width as usize * 4).take(h as usize) {
            out.extend_from_slice(&row[..w as usize * 4]);
        }
        RgbaImage {
            width: w,
            height: h,
            data: out,
        }
    }
}

impl TexBits {
    /// The device copy's levels as 32-bit texels, at `fCurrentTextureScale = scale`
    /// (`world/memory.md` §3.1 step 6: the whole chain to the device at first draw) — a 32-bit
    /// record's. **Item MM7:** a DXT chain goes up as its own bytes
    /// (`sampling::upload_dxt_chain`); its levels are decoded here only for that function's
    /// `None` arms (no BC on the device — the declared fallback — or DXT2 / DXT4). **Item
    /// MM9:** a DXT1 / DXT3 / DXT5 chain is already at its scale (§3.6.1 (i), [`DxtChain::build`]),
    /// so its levels are decoded as they stand. DXT2 / DXT4 (the spec-silent arm declared on
    /// [`DxtChain::levels`]: `dat/dxt-codec.md` §5 states no encoder) keep the decoded box
    /// halving at a non-zero scale (`sampling::mip_chain`).
    pub fn device_levels(&self, scale: u32) -> Vec<RgbaImage> {
        match self {
            // An indexed record is never drawn (§3.1 step 5's bail); nothing goes to the device.
            TexBits::Indexed(_) => Vec::new(),
            // Item GS2: a one-level non-FourCC texture — its device copy carries the autogen
            // chain (`dat/texture.md` §3.6.1 (c′)); the CPU copy stays one level.
            TexBits::Expanded(img) => {
                let mut chain = crate::sampling::mip_chain(img, scale, false);
                let subs = crate::sampling::autogen_sublevels(&chain[0]);
                chain.extend(subs);
                chain
            }
            TexBits::Compressed(c) => {
                if ac_dat::dxt::Dxt::from_format(c.format.id).is_some() {
                    (0..c.levels.len()).map(|i| c.decode_level(i)).collect()
                } else {
                    crate::sampling::mip_chain(&c.decode_level(0), scale, true)
                }
            }
        }
    }

    /// The texture's stored dimensions.
    pub fn size(&self) -> (u32, u32) {
        match self {
            TexBits::Indexed(rs) => (rs.width, rs.height),
            TexBits::Expanded(img) => (img.width, img.height),
            TexBits::Compressed(c) => (c.width, c.height),
        }
    }

    /// The CPU copy's bytes (the store census) — a DXT chain's every level.
    pub fn bytes(&self) -> usize {
        match self {
            TexBits::Indexed(rs) => rs.data.len(),
            TexBits::Expanded(img) => img.data.len(),
            TexBits::Compressed(c) => c.levels.iter().map(Vec::len).sum(),
        }
    }
}

/// **Item MM5 (MM4's pointer) — the SURFACETEXTURE record cache** (`world/memory.md` §3.2 S1:
/// 100 / 400; §3.1 steps 2–3): one `ImgTex` per SurfaceTexture DID — its CPU copy and its
/// device copy ([`TexRecord`]) — linked by every surface that names it (the `Arc` is the link),
/// parked when the last lets go. **Item MM8:** a paletted one is a record here too, as its
/// INDEX bits ([`TexBits::Indexed`]) — released by the surface the moment its combined texture
/// is made (§3.1 step 5), so it parks at once and the FIFO destroys it.
pub type TextureStore = ac_world::dbocache::ArcCache<std::sync::Arc<TexRecord>>;

/// A new [`TextureStore`] at S1's SURFACETEXTURE numbers.
pub fn texture_store() -> TextureStore {
    TextureStore::new(ac_world::dbocache::SURFACETEXTURE)
}

/// **Item MM8 — `ImgTex::texture_table`** (`world/memory.md` §3.1 step 5, S5 (c)/(d)): the
/// COMBINED textures — one 32-bit expansion per (palette DID, image DID) pair, at the source
/// size — refcounted by the surfaces that hold them (their `Arc`s) and destroyed at the last
/// release (the `Arc`'s drop): **no cache maintainer, no FIFO**, as the composites (A·R366 /
/// TC1). The table itself holds only a `Weak`; a dead entry leaves it at [`Self::prune`] (step
/// 7's `~ImgTex` leaving `texture_table`), run with the frame's cache tick.
///
/// **The key (A·R454, item MM10):** ONE 64-bit word — low dword the palette's DID, high dword
/// the image `ImgTex`'s SURFACETEXTURE DID — formed only for a palette with a cache maintainer
/// (a DB PALETTE record). Nothing else is in it: not `clip`, not the texture scale, not a
/// format — a hit returns the first maker's texture unchanged. A record's `Drop` leaves the table
/// in the release that dropped its last link (step 7); nothing is pruned on a tick.
#[derive(Default)]
pub struct CombinedTable {
    table: std::sync::Arc<
        std::sync::Mutex<std::collections::HashMap<u64, std::sync::Weak<TexRecord>>>,
    >,
    /// How many expansions were made (misses) and how many surfaces took a live one (hits).
    pub made: u64,
    pub shared: u64,
}

impl CombinedTable {
    /// `texture_table`'s word: palette DID low, image (SURFACETEXTURE) DID high.
    pub fn word(palette: DataId, image: DataId) -> u64 {
        u64::from(palette.raw()) | (u64::from(image.raw()) << 32)
    }

    /// `CreateCombinedTexture` for a palette WITH a maintainer: the live texture under the word
    /// (AddRef'd — the `Arc` clone) whatever the caller's clip or scale, else `make`'s, entered
    /// under the word with its texture code set so its destructor leaves the table.
    pub fn get_or_combine<E>(
        &mut self,
        palette: DataId,
        image: DataId,
        make: impl FnOnce() -> Result<TexRecord, E>,
    ) -> Result<std::sync::Arc<TexRecord>, E> {
        let word = Self::word(palette, image);
        // The lookup under the lock; the lock is not held across `make` (FX11's class) nor
        // across a drop that could run a record's destructor.
        let live = self
            .table
            .lock()
            .ok()
            .and_then(|t| t.get(&word).and_then(std::sync::Weak::upgrade));
        if let Some(live) = live {
            self.shared += 1;
            return Ok(live);
        }
        let mut rec = make()?;
        rec.combined = Some(CombinedLink {
            word,
            table: std::sync::Arc::downgrade(&self.table),
        });
        let rec = std::sync::Arc::new(rec);
        if let Ok(mut t) = self.table.lock() {
            t.insert(word, std::sync::Arc::downgrade(&rec));
        }
        self.made += 1;
        Ok(rec)
    }

    /// The pairs with a live texture (the census) — every entry, since a record's destructor
    /// removes its own.
    pub fn live(&self) -> usize {
        self.table.lock().map_or(0, |t| t.len())
    }
}

/// What a surface's pixels are after load completion (§3.3).
#[derive(Debug, Clone)]
pub enum MaterialKind {
    /// Solid colour: the record's `color_value`. The stored alpha byte is
    /// dead — the bind replaces it with the translucency alpha (§3.4/§4).
    Solid { color: u32 },
    /// Textured/clipmap: the texture's ONE CPU copy (item MM2, [`TexBits`]) — paletted
    /// formats expanded at load with the index<8 transparency rule when clipmap (§3.3's
    /// `CreateCombinedTexture`), DXT kept compressed. Shared by every clone of the
    /// material. `palette_kept` selects the §3.4 alpha-test ref (100 paletted / 200 DDS).
    Textured {
        /// Item MM3: the record (CPU copy + the shared device copy).
        bits: std::sync::Arc<TexRecord>,
        palette_kept: bool,
        /// The record is FourCC (DXT) — the one class that gets a mip chain
        /// at upload (`texture.md` §3.6.1(c); a paletted record is expanded to
        /// 32-bit first and never is).
        fourcc: bool,
    },
}

/// One loaded surface, ready to bind (§3.3's completed CSurface).
/// `world/envcell.md` §3.11.1 row 2: `TEST byte [surface+0x58],0x6` — the
/// surface's image bits, `BASE1_IMAGE 0x2 | BASE1_CLIPMAP 0x4` (`material.md`
/// §3.2). Non-zero means textured; zero means a solid colour, which a cell and a
/// building shell never draw.
pub const TYPE_IMAGE_BITS: u32 = 0x6;

#[derive(Debug, Clone)]
pub struct Material {
    /// Type bits after InitEnd (0x10 OR-ed in from translucency, §3.3).
    pub type_bits: u32,
    pub kind: MaterialKind,
    pub translucency: f32,
    pub luminosity: f32,
    pub diffuse: f32,
    /// The surface RECORD this material is, when it is the record unmodified
    /// — `Some(did)` from [`load_material`] (no appearance override applied),
    /// `None` for a dressed part's retargeted/re-paletted surface and for a
    /// synthetic material. `world/objects.md` §3.8: a surface is a shared
    /// record applied at draw; two objects (a tree in two landblocks, HH3c)
    /// naming the same record share ONE device texture, keyed on this.
    pub record: Option<DataId>,
    /// **Item MM11** — the surface's link in `s_Resources` (`world/memory.md` S9), shared by
    /// every clone of this material (one `CSurface`), unlinked when the last goes; `None` for a
    /// synthetic material.
    pub surface: Option<std::sync::Arc<crate::resources::ResourceLink>>,
}

impl Material {
    /// §3.4: `curr_alpha` — trunc((1 − translucency) · 255); 255 when not
    /// translucent (identical, since translucency is then 0).
    pub fn draw_alpha(&self) -> u8 {
        ((1.0 - self.translucency) * 255.0) as u8
    }

    /// §3.5: the subset mask byte, first match: blend-class (2), clipmap
    /// (8), translucent (4), else 0; bit 0 = the subset's stipple promotion.
    pub fn subset_mask(&self, stippled: bool) -> u8 {
        let mut m = if self.type_bits & 0x10300 != 0 {
            2
        } else if self.type_bits & surface::TYPE_CLIPMAP != 0 {
            8
        } else if self.type_bits & surface::TYPE_TRANSLUCENT != 0 {
            4
        } else {
            0
        };
        if stippled {
            m |= 1;
        }
        m
    }

    /// §3.4: the device state this surface binds (see [`BindState`]).
    pub fn bind_state(&self, force_alpha: bool) -> BindState {
        let palette_kept = matches!(
            self.kind,
            MaterialKind::Textured {
                palette_kept: true,
                ..
            }
        );
        bind_state(self.type_bits, self.translucency, palette_kept, force_alpha)
    }
}

/// §3.4's outcome for one subset draw: blend factors (None = opaque
/// replace), the alpha-test reference when testing, the depth-write law,
/// and `curr_alpha`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BindState {
    pub blend: Option<(wgpu::BlendFactor, wgpu::BlendFactor)>,
    pub alpha_test_ref: Option<u8>,
    pub depth_write: bool,
    pub draw_alpha: u8,
}

/// §3.4's bound-material arm (CORRECTED by A·R178): with a `CMaterial` bound
/// whose `has_alpha` is set — every particle part holding a translucency
/// (`render/particles.md` §3.6) — `SetSurface` forces SRCALPHA/INVSRCALPHA
/// (blend on, alpha test off, depth write off) **iff** the surface was not
/// already blending or was alpha-testing. A surface that already blends
/// without an alpha test keeps the pair its own class chose — the additive
/// `T & 0x10000` variants included, so the portal's twelve motes SUM.
pub fn bound_material_forces_alpha(bs: &BindState) -> bool {
    bs.blend.is_none() || bs.alpha_test_ref.is_some()
}

/// §3.4 in order: the blend dispatch on 0x100/0x200/0x10000 (first match,
/// `forceAlpha` takes the alpha row), the clipmap alpha test (skipped under
/// `forceAlpha`; an otherwise-opaque clipmap blends ONE/INVSRCALPHA), the
/// translucent forcing (not-already-blending or alpha-testing → plain
/// SRCALPHA/INVSRCALPHA, test dropped), and depth-write ON unless the
/// surface blends *without* alpha test.
pub fn bind_state(
    type_bits: u32,
    translucency: f32,
    palette_kept: bool,
    force_alpha: bool,
) -> BindState {
    use wgpu::BlendFactor as F;
    let t = type_bits;
    let additive_dst = |dst: F| {
        if t & surface::TYPE_ADDITIVE != 0 {
            F::One
        } else {
            dst
        }
    };

    let mut blend = if t & surface::TYPE_ALPHA != 0 || force_alpha {
        Some((F::SrcAlpha, additive_dst(F::OneMinusSrcAlpha)))
    } else if t & surface::TYPE_INV_ALPHA != 0 {
        Some((F::OneMinusSrcAlpha, additive_dst(F::SrcAlpha)))
    } else if t & surface::TYPE_ADDITIVE != 0 {
        Some((F::One, F::One))
    } else {
        None
    };

    let mut alpha_test_ref = None;
    if t & surface::TYPE_CLIPMAP != 0 && !force_alpha {
        alpha_test_ref = Some(if palette_kept {
            ALPHA_TEST_REF_PALETTED
        } else {
            ALPHA_TEST_REF_DDS
        });
        if blend.is_none() {
            blend = Some((F::One, F::OneMinusSrcAlpha));
        }
    }

    let draw_alpha = ((1.0 - translucency) * 255.0) as u8;
    if t & surface::TYPE_TRANSLUCENT != 0 && (blend.is_none() || alpha_test_ref.is_some()) {
        blend = Some((F::SrcAlpha, F::OneMinusSrcAlpha));
        alpha_test_ref = None;
    }

    BindState {
        blend,
        alpha_test_ref,
        depth_write: !(blend.is_some() && alpha_test_ref.is_none()),
        draw_alpha,
    }
}

/// `Render.MultiPassAlpha` (`ui/prefs.md`: a registered Bool, seed False) —
/// retail registers a bare pointer to the live variable and `D3DPolyRender::
/// DrawMesh` reads it on every call (§3.6 item 1), so it is one process-wide
/// value, not a parameter of a scene. Written from the player's preferences
/// (`acre`'s `Scene::update_from_preferences`); read by
/// [`multipass_alpha`], which `SceneParams::default()` takes.
static MULTIPASS_ALPHA: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// **Item MM9 — `ImgTex::fCurrentTextureScale`** (`dat/texture.md` §3.6.1 (a)): the shift a
/// texture is loaded at, a process-wide static (`.bss`, 0 until a writer stores it), read when a
/// texture's CPU copy is built ([`DxtChain::build`], [`TexRecord::new`], [`TexCore::restore_if_lost`]).
/// **Item MM11 (§3.6.1 (j)): no preference writes it.** Exactly four bodies store it —
/// `SetTextureAndPalette` (a paletted surface's load: [`combine_paletted`]), `RestorePalShiftSurface`
/// and `RestoreLostSurface` (the flush's restore walk, [`crate::resources::restore_lost_resources`]),
/// and `CreateLScapeTexture` (every landscape composite: `acre`'s `Dats::bake_surface`).
static TEXTURE_SCALE: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

/// The live `fCurrentTextureScale`.
pub fn texture_scale() -> u32 {
    TEXTURE_SCALE.load(std::sync::atomic::Ordering::Relaxed)
}

/// Store `fCurrentTextureScale` — called only by the four writers named on [`TEXTURE_SCALE`].
pub fn set_texture_scale(s: u32) {
    TEXTURE_SCALE.store(s, std::sync::atomic::Ordering::Relaxed);
}

/// **Item MM11 — `fClipmapTextureScale`, `fRGBATextureScale`, `fIndexedTextureScale`**
/// (`render/pipeline.md` §3.10.5.1 (b) step 3, `dat/texture.md` §3.6.1 (j)): one value,
/// `max(EnvironmentTextureDetail − 1, 0)`, stored only by `UpdateFromPreferences`
/// ([`set_environment_scales`]); read only by the writers of `fCurrentTextureScale`
/// (`fLandTextureScale` is `texmerge::LandSurf`'s, read only by TexMerge).
static CLIPMAP_SCALE: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
static RGBA_SCALE: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
static INDEXED_SCALE: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

/// `UpdateFromPreferences` step 3: the environment preference's one value into the clipmap,
/// RGBA and indexed scales — the only store to them.
pub fn set_environment_scales(e: u32) {
    use std::sync::atomic::Ordering::Relaxed;
    CLIPMAP_SCALE.store(e, Relaxed);
    RGBA_SCALE.store(e, Relaxed);
    INDEXED_SCALE.store(e, Relaxed);
}

/// `fClipmapTextureScale`.
pub fn clipmap_texture_scale() -> u32 {
    CLIPMAP_SCALE.load(std::sync::atomic::Ordering::Relaxed)
}

/// `fRGBATextureScale` — read only by `RestoreLostSurface`'s handler-1 / 4 arm.
pub fn rgba_texture_scale() -> u32 {
    RGBA_SCALE.load(std::sync::atomic::Ordering::Relaxed)
}

/// `fIndexedTextureScale`.
pub fn indexed_texture_scale() -> u32 {
    INDEXED_SCALE.load(std::sync::atomic::Ordering::Relaxed)
}

/// A record read through the portal pool (`dat/dataid.md` §3.3's routing), `None` when no file
/// holds it.
pub type TextureSource = dyn Fn(DataId) -> Option<Vec<u8>> + Send + Sync;

/// **Item MM11** — the DAT a lost texture's RenderSurface is re-read from at its next draw
/// (`ImgTex::RestoreResource`, §3.6.1 (j) item 5): set by `acre` when its DAT files open.
static TEXTURE_SOURCE: std::sync::RwLock<Option<std::sync::Arc<TextureSource>>> =
    std::sync::RwLock::new(None);

/// Set the DAT [`TEXTURE_SOURCE`] reads through.
pub fn set_texture_source(source: std::sync::Arc<TextureSource>) {
    *TEXTURE_SOURCE
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(source);
}

/// `ImgTex::RestoreResource` → `CreateD3DTexture` for a non-paletted DAT texture: RenderSurface
/// `did` re-read and its CPU copy built at the live `fCurrentTextureScale` (the source's handle is
/// cloned out of its lock before the read).
fn rebuild_plain(did: DataId) -> Result<TexBits, MaterialError> {
    let source = TEXTURE_SOURCE
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone()
        .ok_or(MaterialError::MissingDid(did.raw()))?;
    let bytes = source(did).ok_or(MaterialError::MissingDid(did.raw()))?;
    build_plain(RenderSurface::parse(&bytes)?)
}

/// `CreateD3DTexture`'s CPU copy of a non-paletted record: a FourCC record's chain (item MM5 /
/// MM9, the decode's refusals taken here), anything else its 32-bit texels.
fn build_plain(rs: RenderSurface) -> Result<TexBits, MaterialError> {
    if rs.format.is_fourcc() {
        rs.check_dxt()?;
        return Ok(TexBits::Compressed(DxtChain::build(rs)));
    }
    match rs.decode(None, false)? {
        DecodedImage::Rgba {
            width,
            height,
            data,
        } => Ok(TexBits::Expanded(RgbaImage {
            width,
            height,
            data,
        })),
        DecodedImage::Jpeg(_) => Err(MaterialError::Jpeg(rs.id.raw())),
    }
}

/// The live `Render.MultiPassAlpha` value.
pub fn multipass_alpha() -> bool {
    MULTIPASS_ALPHA.load(std::sync::atomic::Ordering::Relaxed)
}

/// Store `Render.MultiPassAlpha` — the preference's one writer.
pub fn set_multipass_alpha(on: bool) {
    MULTIPASS_ALPHA.store(on, std::sync::atomic::Ordering::Relaxed);
}

/// §3.6 `DrawMesh`'s per-subset decision: where does this subset draw?
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DrawRoute {
    /// Opaque pass, immediately.
    Inline,
    /// The clip list — flushed first, through §3.4 with `forceAlpha =
    /// overrideClipmapSetting = false` (item 2 as corrected by A·R216).
    ClipList,
    /// The alpha list — flushed second.
    AlphaList,
    /// §3.6 item 1 (`Render.MultiPassAlpha` on, mask bit 8): appended to the
    /// clip list with `overrideClipmapSetting = true` AND fallen through into
    /// the inline draw — drawn inline (alpha-tested, depth-written), then again
    /// from the clip list with `forceAlpha`.
    InlineAndClip,
}

/// §3.6: `MultiPassAlpha` + mask bit 8 → inline AND the clip list (item 1);
/// else `mask & s_AlphaDelayMask` → clip list iff bit 8 else alpha list; else
/// inline — all behind §3.7(j)'s gate: while a detail surface is armed
/// (`detail_window`) the subset draws inline before either list is considered.
pub fn draw_route(
    mask: u8,
    alpha_delay_mask: u8,
    multipass_alpha: bool,
    detail_window: bool,
) -> DrawRoute {
    if detail_window {
        return DrawRoute::Inline;
    }
    if multipass_alpha && mask & 8 != 0 {
        return DrawRoute::InlineAndClip;
    }
    if mask & alpha_delay_mask != 0 {
        if mask & 8 != 0 {
            DrawRoute::ClipList
        } else {
            DrawRoute::AlphaList
        }
    } else {
        DrawRoute::Inline
    }
}

fn record<P: DatSource>(dat: &mut P, did: DataId) -> Result<Vec<u8>, MaterialError> {
    match dat.lookup(did)? {
        Some(e) => Ok(dat.read(&e)?),
        None => Err(MaterialError::MissingDid(did.raw())),
    }
}

/// §3.3 `CSurface::InitEnd(SurfaceInitLoading)`: complete a parsed SURFACE
/// record into a bindable [`Material`] — resolve the texture (through any
/// appearance retarget), adopt the surface's own palette else the texture's
/// default (through any appearance palette substitution), bake paletted
/// pixels to RGBA with the clipmap transparency rule, and OR bit 0x10 in
/// when translucency > ε.
pub fn complete_surface<P: DatSource>(
    portal: &mut P,
    did: DataId,
    rec: &SurfaceRecord,
    over: SurfaceOverride<'_>,
) -> Result<Material, MaterialError> {
    complete_surface_routed(
        &mut PortalPool::portal_only(portal),
        SurfaceLevel::Standard,
        did,
        rec,
        over,
    )
}

/// [`complete_surface`] through the portal POOL (`dat/dataid.md` §3.3's routing) at
/// the level `ImgTex::GetSurfaceDID` chooses (`dat/texture.md` §3.6).
pub fn complete_surface_routed<P: DatSource>(
    pool: &mut PortalPool<'_, P>,
    level: SurfaceLevel,
    did: DataId,
    rec: &SurfaceRecord,
    over: SurfaceOverride<'_>,
) -> Result<Material, MaterialError> {
    complete_surface_stored(pool, level, did, rec, over, None, None)
}

/// [`complete_surface_routed`] with the texture taken through the SURFACETEXTURE record cache
/// when one is given (item MM5): a texture already in memory is linked, not rebuilt; a new
/// non-paletted one is loaded into it.
pub fn complete_surface_stored<P: DatSource>(
    pool: &mut PortalPool<'_, P>,
    level: SurfaceLevel,
    did: DataId,
    rec: &SurfaceRecord,
    over: SurfaceOverride<'_>,
    mut textures: Option<&mut TextureStore>,
    mut combined: Option<&mut CombinedTable>,
) -> Result<Material, MaterialError> {
    // Item MM11 — the `CSurface` constructor links the surface into `s_Resources` before its
    // load completes (and so before any texture `InitEnd` makes); its restore arm is set below,
    // by the handler the load ends in.
    let link = std::sync::Arc::new(crate::resources::ResourceLink::surface());
    // The record identity survives only an EMPTY override (HH3c): a texture
    // retarget or a shift palette makes pixels the record does not hold.
    let shared_record = (over.texture_swaps.is_none() && over.palette.is_none()).then_some(did);
    let mut type_bits = rec.type_bits;
    if rec.translucency > 0.0 {
        type_bits |= surface::TYPE_TRANSLUCENT;
    }
    // Handler 2's arm (§3.6.1 (j) item 3): the clipmap scale for type bit 0x4, else the indexed.
    let pal_shift = |kind: &MaterialKind| match kind {
        MaterialKind::Textured { bits, .. } => crate::resources::SurfaceRestore::PalShift {
            clipmap: rec.is_clipmap(),
            texture: std::sync::Arc::clone(bits.core()),
        },
        MaterialKind::Solid { .. } => crate::resources::SurfaceRestore::Untextured,
    };
    let kind = match rec.base {
        SurfaceBase::Color(color) => {
            link.set_restore(crate::resources::SurfaceRestore::Untextured);
            MaterialKind::Solid { color }
        }
        SurfaceBase::Textured { texture, palette } => {
            // §3.7 SetTextureMap: retarget by ORIGINAL texture id.
            let effective = over
                .texture_swaps
                .and_then(|m| m.get(&texture.raw()).copied())
                .unwrap_or(texture);
            // Item MM5 — `DBObj::Get` of the SURFACETEXTURE: a record in memory is linked.
            // Item MM8: an INDEXED record in memory (held or parked) is the paletted path's
            // source — its index bits are combined below, no DAT read for the texture.
            let mut parked_indexed: Option<std::sync::Arc<TexRecord>> = None;
            if let Some(store) = textures.as_deref_mut() {
                if store.holds(effective.raw()) {
                    let bits = store
                        .get_or_load(effective.raw(), || Ok::<_, MaterialError>(None))?
                        .cloned()
                        .expect("a held record");
                    if bits.is_indexed() {
                        parked_indexed = Some(bits);
                    } else {
                        // A record in memory is a non-paletted DAT texture (handler 1) — lost or
                        // not; a lost one is rebuilt at its next draw (item MM11).
                        let fourcc = bits.is_fourcc();
                        link.set_restore(crate::resources::SurfaceRestore::Database);
                        return Ok(Material {
                            type_bits,
                            kind: MaterialKind::Textured {
                                bits,
                                palette_kept: false,
                                fourcc,
                            },
                            translucency: rec.translucency,
                            luminosity: rec.luminosity,
                            diffuse: rec.diffuse,
                            record: shared_record,
                            surface: Some(link),
                        });
                    }
                }
            }
            // Item MM8: the paletted record's index bits — the parked record's, or the DAT's.
            if let Some(indexed) = parked_indexed {
                let held = indexed.bits();
                let Some(TexBits::Indexed(rs)) = held.as_deref() else {
                    unreachable!("matched Indexed above")
                };
                let kind = combine_paletted(
                    pool,
                    rs,
                    effective,
                    palette,
                    &over,
                    rec,
                    combined.as_deref_mut(),
                )?;
                link.set_restore(pal_shift(&kind));
                // The surface holds the COMBINED texture; its link on the indexed record is let
                // go here (`SetTextureAndPalette` releases the indexed `ImgTex`): it stays parked.
                drop(held);
                drop(indexed);
                return Ok(Material {
                    type_bits,
                    kind,
                    translucency: rec.translucency,
                    luminosity: rec.luminosity,
                    diffuse: rec.diffuse,
                    record: shared_record,
                    surface: Some(link),
                });
            }
            let st = SurfaceTexture::parse(&pool_record(pool, effective)?)?;
            // `dat/texture.md` §3.6 *"Level selection"*: `ImgTex::GetSurfaceDID`
            // takes slot 1 of a two-level texture whenever `ShouldDropHighDetail`
            // is true — always, unless the high-res DAT is loaded AND
            // `Render.EnvironmentTextureDetail` is 0 — and the read goes through
            // the pool (`dat/dataid.md` §3.3: a highres member from slot 3).
            let level_did = level.did_of(&st);
            let level_bytes = pool_record(pool, level_did)?;
            let rs = RenderSurface::parse(&level_bytes)?;
            let palette_kept = rs.format.is_paletted();
            let fourcc = !palette_kept && rs.format.is_fourcc();
            if palette_kept {
                // Item MM8 — §3.1 step 5: the indexed SURFACETEXTURE record enters the store with
                // its index bits (`DBObj::Get`, item MM11: before the combined texture it feeds),
                // then the combined texture for the (palette, image) pair, shared; the indexed
                // record is released at once (it parks at the frame's end).
                let indexed =
                    link_texture(textures, effective, TexRecord::new(TexBits::Indexed(rs)));
                let held = indexed.bits();
                let Some(TexBits::Indexed(rs)) = held.as_deref() else {
                    unreachable!("an indexed record holds its index bits")
                };
                let kind = combine_paletted(pool, rs, effective, palette, &over, rec, combined)?;
                link.set_restore(pal_shift(&kind));
                drop(held);
                drop(indexed);
                kind
            } else {
                // Item MM2 — `world/memory.md` §3.1 (b): a DXT record is kept in the device
                // format, its bits moved in (the DAT copy is not kept beside it); the decode's
                // refusals are taken here, at load (item MM5: with its whole chain). Item MM11:
                // the record keeps the RenderSurface it was loaded from — what a whole-list purge
                // rebuilds it from at its next draw (handler 1).
                let bits = TexRecord::from_dat(build_plain(rs)?, level_did);
                link.set_restore(crate::resources::SurfaceRestore::Database);
                MaterialKind::Textured {
                    bits: link_texture(textures, effective, bits),
                    palette_kept,
                    fourcc,
                }
            }
        }
    };
    Ok(Material {
        type_bits,
        kind,
        translucency: rec.translucency,
        luminosity: rec.luminosity,
        diffuse: rec.diffuse,
        record: shared_record,
        surface: Some(link),
    })
}

/// **Item MM8 — `ImgTex::Combine` for one surface** (`world/memory.md` §3.1 step 5;
/// `dat/texture.md` §3.6.1): the adopted palette (§3.3 step 2 — the surface's own, else the
/// texture's; §3.8's shift palette replaces the ObjDesc base's colours), the expansion to
/// 32-bit at the source size with the index-<8 rule exactly when the surface is a clipmap
/// (§3.3 step 3), shared through `combined` by `texture_table`'s word when the palette is a DB
/// record (item MM10: the adopted palette, or `makeModifiedPalette`'s cached-palette arm); a
/// composed ObjDesc palette has no maintainer and its combine is the surface's own
/// (`world/memory.md` §3.1 step 7's `custom_texture_table`, A·R454).
fn combine_paletted<P: DatSource>(
    pool: &mut PortalPool<'_, P>,
    rs: &RenderSurface,
    image: DataId,
    palette: Option<DataId>,
    over: &SurfaceOverride<'_>,
    rec: &SurfaceRecord,
    combined: Option<&mut CombinedTable>,
) -> Result<MaterialKind, MaterialError> {
    let adopted = palette.or(rs.palette_did);
    // Item MM10 (`world/memory.md` §3.1 step 7, A·R454): the palette's identity in the table is
    // its DB record — the surface's adopted palette, or the ObjDesc's when `makeModifiedPalette`
    // handed the cached DB palette back (one full subpalette at offset 0); a COMPOSED ObjDesc
    // palette has no maintainer, so its combine is its own (`custom_texture_table`: never
    // searched, every combine a new texture living with its surface).
    let (pal, db_palette) = match (adopted, over.palette) {
        (Some(a), Some((base, colors, db))) if a == base => (
            Palette {
                id: db.unwrap_or(a),
                colors: colors.to_vec(),
            },
            db,
        ),
        (Some(a), _) => (Palette::parse(&pool_record(pool, a)?)?, Some(a)),
        (None, _) => return Err(MaterialError::MissingDid(0)),
    };
    let expand = || -> Result<TexRecord, MaterialError> {
        match rs.decode(Some(&pal), rec.is_clipmap())? {
            DecodedImage::Rgba {
                width,
                height,
                data,
            } => Ok(TexRecord::new(TexBits::Expanded(RgbaImage {
                width,
                height,
                data,
            }))),
            DecodedImage::Jpeg(_) => Err(MaterialError::Jpeg(rs.id.raw())),
        }
    };
    // Item MM11 — `CSurface::SetTextureAndPalette` (`dat/texture.md` §3.6.1 (j), the writers'
    // table): `fCurrentTextureScale` := the clipmap scale when type bit 0x4, else the indexed
    // scale, then `CreateCombinedTexture` — a miss builds the expansion at that value.
    set_texture_scale(if rec.is_clipmap() {
        clipmap_texture_scale()
    } else {
        indexed_texture_scale()
    });
    let bits = match (combined, db_palette) {
        (Some(table), Some(pdid)) => table.get_or_combine(pdid, image, expand)?,
        _ => std::sync::Arc::new(expand()?),
    };
    Ok(MaterialKind::Textured {
        bits,
        palette_kept: true,
        fourcc: false,
    })
}

/// Item MM5: the new texture record `bits` of SurfaceTexture `did`, entered in the record cache
/// when there is one (the caller's `Arc` its first link), else held by the surface alone.
fn link_texture(
    textures: Option<&mut TextureStore>,
    did: DataId,
    bits: TexRecord,
) -> std::sync::Arc<TexRecord> {
    let bits = std::sync::Arc::new(bits);
    match textures {
        Some(store) => store
            .get_or_load(did.raw(), || {
                Ok::<_, std::convert::Infallible>(Some(bits.clone()))
            })
            .map(|r| r.cloned().expect("loaded"))
            .unwrap_or(bits),
        None => bits,
    }
}

/// Load one SURFACE DID to a completed [`Material`] (§3.1 parse + §3.3
/// completion) with no appearance override — the world-statics path.
pub fn load_material<P: DatSource>(portal: &mut P, did: DataId) -> Result<Material, MaterialError> {
    load_material_with(portal, did, SurfaceOverride::default())
}

/// [`load_material`] under a part's appearance override (clothing.md
/// §3.7/§3.8): the same record, completed through the texture retarget and
/// shift-palette substitution `complete_surface` applies.
pub fn load_material_with<P: DatSource>(
    portal: &mut P,
    did: DataId,
    over: SurfaceOverride<'_>,
) -> Result<Material, MaterialError> {
    let rec = SurfaceRecord::parse(&record(portal, did)?)?;
    complete_surface(portal, did, &rec, over)
}

/// [`load_material_with`] through the portal POOL at the renderer's level — the
/// production path (`acre::scene::Dats`).
pub fn load_material_routed<P: DatSource>(
    pool: &mut PortalPool<'_, P>,
    level: SurfaceLevel,
    did: DataId,
    over: SurfaceOverride<'_>,
) -> Result<Material, MaterialError> {
    load_material_stored(pool, level, did, over, None, None)
}

/// [`load_material_routed`] through the SURFACETEXTURE record cache (item MM5) — the world's
/// shared surfaces (`acre::scene::Dats`).
pub fn load_material_stored<P: DatSource>(
    pool: &mut PortalPool<'_, P>,
    level: SurfaceLevel,
    did: DataId,
    over: SurfaceOverride<'_>,
    textures: Option<&mut TextureStore>,
    combined: Option<&mut CombinedTable>,
) -> Result<Material, MaterialError> {
    let rec = SurfaceRecord::parse(&pool_record(pool, did)?)?;
    complete_surface_stored(pool, level, did, &rec, over, textures, combined)
}

/// One record through the pool; a miss is the DID's absence.
fn pool_record<P: DatSource>(
    pool: &mut PortalPool<'_, P>,
    did: DataId,
) -> Result<Vec<u8>, MaterialError> {
    pool.read(did)?.ok_or(MaterialError::MissingDid(did.raw()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use ac_dat::surface as s;
    use wgpu::BlendFactor as F;

    /// §3.4's dispatch table, row by row: opaque, alpha, alpha+additive,
    /// inverse-alpha, additive-alone, and the forceAlpha override.
    #[test]
    fn blend_dispatch_rows() {
        let bs = |t| bind_state(t, 0.0, false, false);
        assert_eq!(bs(s::TYPE_TEXTURED).blend, None);
        assert!(bs(s::TYPE_TEXTURED).depth_write);
        assert_eq!(bs(s::TYPE_TEXTURED).draw_alpha, 255);

        let a = bs(s::TYPE_TEXTURED | s::TYPE_ALPHA);
        assert_eq!(a.blend, Some((F::SrcAlpha, F::OneMinusSrcAlpha)));
        assert!(
            !a.depth_write,
            "blends without alpha test -> no depth write"
        );

        let add = bs(s::TYPE_TEXTURED | s::TYPE_ALPHA | s::TYPE_ADDITIVE);
        assert_eq!(add.blend, Some((F::SrcAlpha, F::One)));

        let inv = bs(s::TYPE_TEXTURED | s::TYPE_INV_ALPHA);
        assert_eq!(inv.blend, Some((F::OneMinusSrcAlpha, F::SrcAlpha)));

        let pure_add = bs(s::TYPE_TEXTURED | s::TYPE_ADDITIVE);
        assert_eq!(pure_add.blend, Some((F::One, F::One)));

        // forceAlpha takes the alpha row whatever the bits.
        let forced = bind_state(s::TYPE_TEXTURED, 0.0, false, true);
        assert_eq!(forced.blend, Some((F::SrcAlpha, F::OneMinusSrcAlpha)));
    }

    /// §3.4 clipmap: alpha test at 100 (paletted) / 200 (DDS), the
    /// otherwise-opaque blend ONE/INVSRCALPHA, depth-write kept ON; under
    /// forceAlpha the test is skipped and it simply blends.
    #[test]
    fn clipmap_law() {
        let c = bind_state(s::TYPE_CLIPMAP, 0.0, true, false);
        assert_eq!(c.alpha_test_ref, Some(ALPHA_TEST_REF_PALETTED));
        assert_eq!(c.blend, Some((F::One, F::OneMinusSrcAlpha)));
        assert!(c.depth_write, "alpha-tested surfaces keep depth write");

        let dds = bind_state(s::TYPE_CLIPMAP, 0.0, false, false);
        assert_eq!(dds.alpha_test_ref, Some(ALPHA_TEST_REF_DDS));

        let forced = bind_state(s::TYPE_CLIPMAP, 0.0, true, true);
        assert_eq!(forced.alpha_test_ref, None);
        assert_eq!(forced.blend, Some((F::SrcAlpha, F::OneMinusSrcAlpha)));
        assert!(!forced.depth_write);
    }

    /// §3.4 translucent: alpha = trunc((1−t)·255); a not-already-blending or
    /// alpha-testing surface is forced to plain SRCALPHA/INVSRCALPHA with
    /// the test dropped; an already-blending one keeps its blend.
    #[test]
    fn translucency_law() {
        let t = bind_state(s::TYPE_TEXTURED | s::TYPE_TRANSLUCENT, 0.25, false, false);
        assert_eq!(t.draw_alpha, 191); // trunc(0.75 * 255)
        assert_eq!(t.blend, Some((F::SrcAlpha, F::OneMinusSrcAlpha)));
        assert!(!t.depth_write);

        let clip = bind_state(s::TYPE_CLIPMAP | s::TYPE_TRANSLUCENT, 0.5, true, false);
        assert_eq!(clip.alpha_test_ref, None, "translucency drops the test");
        assert_eq!(clip.blend, Some((F::SrcAlpha, F::OneMinusSrcAlpha)));

        let keep = bind_state(
            s::TYPE_TEXTURED | s::TYPE_ALPHA | s::TYPE_ADDITIVE | s::TYPE_TRANSLUCENT,
            0.5,
            false,
            false,
        );
        assert_eq!(keep.blend, Some((F::SrcAlpha, F::One)), "already blending");
        assert_eq!(keep.draw_alpha, 127);
    }

    /// §3.5: the mask byte's first-match order (blend-class over clipmap
    /// over translucent) and the stipple bit.
    #[test]
    fn subset_mask_law() {
        let m = |t, st| {
            Material {
                type_bits: t,
                kind: MaterialKind::Solid { color: 0 },
                translucency: 0.0,
                luminosity: 0.0,
                diffuse: 1.0,
                record: None,
                surface: None,
            }
            .subset_mask(st)
        };
        assert_eq!(m(s::TYPE_TEXTURED, false), 0);
        assert_eq!(m(s::TYPE_TEXTURED, true), 1);
        assert_eq!(m(s::TYPE_CLIPMAP, false), 8);
        assert_eq!(m(s::TYPE_TEXTURED | s::TYPE_TRANSLUCENT, false), 4);
        assert_eq!(m(s::TYPE_TEXTURED | s::TYPE_ALPHA, false), 2);
        // Blend-class wins over clipmap and translucent (0x10300 first).
        assert_eq!(
            m(s::TYPE_CLIPMAP | s::TYPE_ALPHA | s::TYPE_TRANSLUCENT, true),
            3
        );
        assert_eq!(m(s::TYPE_CLIPMAP | s::TYPE_ADDITIVE, false), 2);
    }

    /// §3.6: the defer decision under the default mask — stippled-only
    /// subsets inline, clipmaps to the clip list, blend/translucent to the
    /// alpha list; MultiPassAlpha routes bit-8 inline AND to the clip list.
    #[test]
    fn draw_route_law() {
        let d = ALPHA_DELAY_MASK_DEFAULT;
        assert_eq!(draw_route(0, d, false, false), DrawRoute::Inline);
        assert_eq!(draw_route(1, d, false, false), DrawRoute::Inline);
        assert_eq!(draw_route(8, d, false, false), DrawRoute::ClipList);
        assert_eq!(draw_route(9, d, false, false), DrawRoute::ClipList);
        assert_eq!(draw_route(2, d, false, false), DrawRoute::AlphaList);
        assert_eq!(draw_route(4, d, false, false), DrawRoute::AlphaList);
        assert_eq!(draw_route(8, d, true, false), DrawRoute::InlineAndClip);
        // A mask the config excludes draws inline.
        assert_eq!(draw_route(2, 0x08, false, false), DrawRoute::Inline);
        // §3.7(j): inside a detail window nothing defers, MultiPassAlpha included.
        assert_eq!(draw_route(8, d, true, true), DrawRoute::Inline);
        assert_eq!(draw_route(2, d, false, true), DrawRoute::Inline);
    }
}

//! The per-cell terrain surface, BAKED: `specs/world/cells.md` §3.5.2 (the
//! cache on the code word), §3.5.3 (`TexMerge::MakeNewSurface` — the output
//! edge, the preference shift, the process-wide staging buffer, the re-bake
//! in place on a preference change), §3.5.4 steps 4–6 (`CopyAndTile` →
//! `TileCSI`, then the merges, in order), §3.5.7 (`ImgTex::MergeTexture` —
//! the pixel bake, its two arms by the replication factor) and §3.5.9 (the
//! sources load at ONE level, at their own DAT size, whatever the edge). The
//! *selection* — which base, which alpha maps, which rotations — is
//! `ac_world::texmerge::surface_recipe`; this module turns a recipe into
//! pixels.
//!
//! One bitmap per distinct code word, shared by every land cell that carries
//! it (§3.5.2): [`LandSurf`] holds the decoded merge SOURCES (the 33 base
//! textures and the 8 alpha maps, `TerrainTex::InitEnd`'s load-on-first-use)
//! and the staging buffer, and bakes a surface on demand; the baked surfaces
//! themselves are keyed on the code word by the caller (`acre::scene`'s
//! per-landscape texture map and `TerrainRenderer`'s device textures, both
//! released per block — `CLandBlockStruct::RemoveSurfaces`).
//!
//! **The six edges (A·R141).** `edge = (1024 >> ImageShift[fLandTextureScale])
//! / scale` is 1024, 512, 256, 128, 64 or 16 (§3.5.3's table); the sources
//! are 512² at every one of them (§3.5.9), so below full detail `TileCSI`'s
//! copies overrun the surface into the staging buffer's slack and the visible
//! base is ONE untiled copy of the texture's top-left `edge²` corner shifted
//! down `q = 512 / edge` rows with the top `q` rows duplicated (§3.5.4), and
//! `MergeTexture`'s subsample arm point-samples the whole alpha map while the
//! overlay texture is CROPPED to its top-left `edge²` corner (§3.5.7). Retail's
//! 1999 jank, reproduced not fixed: the staging buffer is modelled as the flat
//! `base_tex_size²` dword array it is, and every copy is the unclipped,
//! unscaled `memcpy` the spec describes.
//!
//! [DERIVED — platform] **Channel order is a platform mapping, not a behaviour.** Retail's staging
//! buffer is `B, G, R, X` per texel (§3.5.3) and the surface is
//! `PFID_X8R8G8B8`; this client bakes straight into the RGBA8 order its
//! upload takes. The blend is per channel and identical whichever way the
//! three bytes are laid out; the fourth byte is copied verbatim by the base
//! copy (`TileCSI` moves whole dwords) and never touched by the merge
//! (§3.5.7). §3.5.8's CRC-32s are over retail's byte order, so a reader of
//! them swaps R and B back (`visible_bgrx`).

use crate::texture::{
    load_alpha_map_routed, load_surface_texture_routed, AlphaMap, PortalPool, RgbaImage,
    SurfaceLevel, TextureError,
};
use ac_dat::DatSource;
use ac_dat::RegionDesc;
use ac_types::DataId;
use ac_world::texmerge::{surface_recipe, Rot, SurfaceRecipe, TexMergeError as RecipeError};
use std::collections::HashMap;
use std::sync::Arc;
use thiserror::Error;

/// §3.5.3: `ImgTex::min_tex_size` — the output edge is clamped up to it (with
/// `base_tex_size` 1024 it never bites: the smallest shipped edge is 16).
pub const MIN_TEX_SIZE: u32 = 8;

/// §3.5.3: `ImgTex::ImageShift = {0, 1, 2, 4}`, indexed by `ImageScaleType` —
/// the last entry is 4, not 3.
pub const IMAGE_SHIFT: [u32; 4] = [0, 1, 2, 4];

/// §3.5.3 / `render/pipeline.md` §3.7.2: `ImgTex::fLandTextureScale`, an
/// `ImageScaleType` — the index into [`IMAGE_SHIFT`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ImageScale {
    FullRes = 0,
    HalfRes = 1,
    QuarterRes = 2,
    EighthRes = 3,
}

impl ImageScale {
    /// `Render::UpdateFromPreferences`: `Render.LandscapeTextureDetail == 0 ?
    /// FULL_RES : detail − HALF_RES` (`HALF_RES == 1`). The registered values
    /// are `[4, 3, 2, 1, 0]` for VeryLow … VeryHigh (`ui/prefs.md`), so 0
    /// (VeryHigh) and 1 (High) are the SAME setting, FULL_RES; the shipped
    /// default 2 (Medium) is HALF_RES.
    pub fn from_landscape_texture_detail(detail: u32) -> ImageScale {
        match detail.saturating_sub(1) {
            0 => ImageScale::FullRes,
            1 => ImageScale::HalfRes,
            2 => ImageScale::QuarterRes,
            _ => ImageScale::EighthRes,
        }
    }

    /// The `ImageShift` entry.
    pub fn shift(self) -> u32 {
        IMAGE_SHIFT[self as usize]
    }
}

/// §3.5.3: `edge = (base_tex_size >> ImageShift[fLandTextureScale]) / scale`,
/// clamped up to [`MIN_TEX_SIZE`]. `lod_scale` is the code word's scale
/// nibble (1 or 4). With retail's 1024 that is 1024/512/256/64 at scale 1 and
/// 256/128/64/16 at scale 4.
pub fn surface_edge(base_tex_size: u32, scale: ImageScale, lod_scale: u32) -> u32 {
    let edge = (base_tex_size >> scale.shift()) / lod_scale.max(1);
    edge.max(MIN_TEX_SIZE)
}

#[derive(Debug, Error)]
pub enum TexMergeError {
    #[error("selection: {0}")]
    Recipe(#[from] RecipeError),
    #[error("alpha map 0x{did:08X}: {source}")]
    AlphaLoad { did: u32, source: TextureError },
    /// §3.5.7 assumes the layer texture and its alpha map are the same size
    /// (the map's stride is the base texture's width). Every retail input is
    /// 512×512; a mismatch is refused rather than read out of bounds.
    #[error(
        "layer texture 0x{tex:08X} ({tw}×{th}) and alpha map 0x{alpha:08X} ({aw}×{ah}) differ in size — \
         §3.5.7 assumes them equal"
    )]
    SizeMismatch {
        tex: u32,
        tw: u32,
        th: u32,
        alpha: u32,
        aw: u32,
        ah: u32,
    },
}

/// The decoded merge sources, the staging buffer and the preference shift —
/// retail's `LandSurf` plus `ImgTex::fLandTextureScale` plus
/// `TexMerge::tex_data`, per region. Base textures and alpha maps are decoded
/// on first use and kept (`TerrainTex::InitEnd`); a base texture that fails
/// to load is remembered as absent and bakes the green fill (§3.5.3: *"a
/// `CopyCSI` with no texture fills it with the dword `0x0000FF00`"*).
pub struct LandSurf {
    scale: ImageScale,
    /// `ImgTex::GetSurfaceDID`'s level for every merge source (§3.5.9 /
    /// `dat/texture.md` §3.6: level 0 only when the high-res DAT is present
    /// AND `Render.EnvironmentTextureDetail == 0`).
    level: SurfaceLevel,
    /// Bumped when the texture-detail flush's restore walk has re-baked the resident
    /// composites (`TexMerge::RestoreSurface`, §3.5.3; item MM11 — [`Self::rebaked`]): the
    /// device re-uploads them. A store to the scale or the level re-bakes nothing.
    bake_gen: u64,
    bases: HashMap<u32, Option<Arc<RgbaImage>>>,
    alphas: HashMap<u32, Arc<AlphaMap>>,
    /// `TexMerge::tex_data`: `base_tex_size² · 4` bytes whatever the edge —
    /// the slack past `edge²` is where a reduced edge's overrunning copies
    /// land (§3.5.3, §3.5.4). Sized on the first bake.
    tex_data: Vec<u8>,
}

/// Item BR1: the per-stage observer §3.5.8's CRC rows take (`None` in production).
type StageObserver<'a> = dyn FnMut(usize, &RgbaImage) + 'a;

impl LandSurf {
    /// At `scale`, loading the STANDARD level of every merge source — the arm
    /// `ShouldDropHighDetail` takes with no high-res DAT open, which this
    /// client never opens (`dat/dataid.md` §3.3: `LoadHighResDat` is opt-in).
    pub fn new(scale: ImageScale) -> LandSurf {
        LandSurf {
            scale,
            level: SurfaceLevel::Standard,
            bake_gen: 1,
            bases: HashMap::new(),
            alphas: HashMap::new(),
            tex_data: Vec::new(),
        }
    }

    /// `ImgTex::fLandTextureScale` as set.
    pub fn scale(&self) -> ImageScale {
        self.scale
    }

    /// The SurfaceTexture level the merge sources load at.
    pub fn level(&self) -> SurfaceLevel {
        self.level
    }

    /// The bake generation: a surface baked under an older one is stale
    /// (§3.5.3's re-bake in place).
    pub fn bake_gen(&self) -> u64 {
        self.bake_gen
    }

    /// `Render::ShouldDropHighDetail` for the TexMerge inputs (§3.5.9): the
    /// high-detail slot only when the high-res DAT is loaded AND
    /// `Render.EnvironmentTextureDetail == 0` (VeryHigh). **Item MM11**
    /// (`dat/texture.md` §3.6.1 (j) item 7): read at a source's load only — a
    /// source already decoded keeps the level it was loaded at, and nothing is
    /// re-baked here.
    pub fn set_level(&mut self, highres_loaded: bool, environment_texture_detail: u32) {
        self.level = if highres_loaded && environment_texture_detail == 0 {
            SurfaceLevel::HighDetail
        } else {
            SurfaceLevel::Standard
        };
    }

    /// `Render::UpdateFromPreferences`' write of `fLandTextureScale` (§3.5.3) —
    /// the store alone. **Item MM11** (`dat/texture.md` §3.6.1 (j) items 4 / 8):
    /// a resident composite reaches the new edge only through the flush's
    /// `TexMerge::RestoreSurface`; one made afterwards reads it at creation.
    /// Answers whether the value changed.
    pub fn set_scale(&mut self, scale: ImageScale) -> bool {
        if scale == self.scale {
            return false;
        }
        self.scale = scale;
        true
    }

    /// Item MM11 — the flush's restore walk re-baked the resident composites:
    /// a new generation, so the device re-uploads them.
    pub fn rebaked(&mut self) {
        self.bake_gen += 1;
    }

    /// How many base textures / alpha maps are decoded.
    pub fn sources_loaded(&self) -> (usize, usize) {
        (self.bases.len(), self.alphas.len())
    }

    fn base<P: DatSource>(
        &mut self,
        pool: &mut PortalPool<'_, P>,
        did: DataId,
    ) -> Option<Arc<RgbaImage>> {
        if let Some(b) = self.bases.get(&did.raw()) {
            return b.clone();
        }
        let img = load_surface_texture_routed(pool, did, self.level)
            .ok()
            .map(Arc::new);
        self.bases.insert(did.raw(), img.clone());
        img
    }

    fn alpha<P: DatSource>(
        &mut self,
        pool: &mut PortalPool<'_, P>,
        did: DataId,
    ) -> Result<Arc<AlphaMap>, TexMergeError> {
        if let Some(a) = self.alphas.get(&did.raw()) {
            return Ok(a.clone());
        }
        let a = Arc::new(
            load_alpha_map_routed(pool, did, self.level).map_err(|source| {
                TexMergeError::AlphaLoad {
                    did: did.raw(),
                    source,
                }
            })?,
        );
        self.alphas.insert(did.raw(), a.clone());
        Ok(a)
    }

    /// `TexMerge::MakeNewSurface(code, scale)` (§3.5.3) + `FillTempTexBuffer`
    /// (§3.5.4): the finished surface for one code word, `edge × edge` RGBA8.
    /// `TexMerge::RestoreSurface` is the same call: the edge recomputed from
    /// the CURRENT `fLandTextureScale` and the scale nibble read back out of
    /// the code (`code >> 28`).
    pub fn make_new_surface<P: DatSource>(
        &mut self,
        portal: &mut P,
        region: &RegionDesc,
        code: u32,
    ) -> Result<RgbaImage, TexMergeError> {
        self.make_new_surface_unobserved(&mut PortalPool::portal_only(portal), region, code)
    }

    /// [`Self::make_new_surface`] reporting the VISIBLE `edge²` texels after
    /// the base and after each layer (stage 0 = the base) — what §3.5.8's
    /// CRC-32 rows are taken over (in retail's byte order, [`visible_bgrx`]).
    pub fn make_new_surface_stages<P: DatSource>(
        &mut self,
        portal: &mut P,
        region: &RegionDesc,
        code: u32,
        on_stage: impl FnMut(usize, &RgbaImage),
    ) -> Result<RgbaImage, TexMergeError> {
        self.make_new_surface_stages_routed(
            &mut PortalPool::portal_only(portal),
            region,
            code,
            on_stage,
        )
    }

    /// [`Self::make_new_surface`] with every source read through the portal POOL
    /// (`dat/dataid.md` §3.3) — the production bake (`acre::scene::Dats`).
    pub fn make_new_surface_routed<P: DatSource>(
        &mut self,
        pool: &mut PortalPool<'_, P>,
        region: &RegionDesc,
        code: u32,
    ) -> Result<RgbaImage, TexMergeError> {
        self.make_new_surface_unobserved(pool, region, code)
    }

    /// **Item BR1 — `[DERIVED — platform]`** (`client/docs/04-DERIVED.md`): the bake with
    /// no stage observer. §3.5.4's merge is unchanged; what is skipped is the copy of the
    /// visible `edge²` texels after the base and after every layer, which exists only for
    /// [`Self::make_new_surface_stages`]' caller (§3.5.8's per-stage CRC rows) — the
    /// production bake handed it a closure that did nothing, and paid one `edge² · 4`
    /// copy per stage for it.
    fn make_new_surface_unobserved<P: DatSource>(
        &mut self,
        pool: &mut PortalPool<'_, P>,
        region: &RegionDesc,
        code: u32,
    ) -> Result<RgbaImage, TexMergeError> {
        let edge = surface_edge(
            region.land_surf.base_tex_size,
            self.scale,
            ac_world::texmerge::code_scale(code),
        );
        let recipe = match surface_recipe(region, code) {
            Ok(r) => r,
            // **Item ST2 (U8)** — `world/cells.md` §3.5.4 (A·R381): a `FindTerrainAlpha`
            // miss hands back the bare `CSurface` (no `base1map`, `color_value`
            // 0xFFFFFFFF); the terrain's `SetSurface` null arm binds
            // `SetSolidColorTextureColor(0xFF << 24 | 0xFFFFFF)` — the cell draws OPAQUE
            // WHITE, modulated by its vertex light. Unreachable on retail data (§3.5.5).
            Err(ac_world::texmerge::TexMergeError::TerrainAlphaMiss { .. }) => {
                return Ok(RgbaImage {
                    width: edge,
                    height: edge,
                    data: vec![0xFF; (edge * edge * 4) as usize],
                })
            }
            Err(e) => return Err(e.into()),
        };
        self.fill(pool, region.land_surf.base_tex_size, &recipe, edge, None)
    }

    fn make_new_surface_stages_routed<P: DatSource>(
        &mut self,
        pool: &mut PortalPool<'_, P>,
        region: &RegionDesc,
        code: u32,
        on_stage: impl FnMut(usize, &RgbaImage),
    ) -> Result<RgbaImage, TexMergeError> {
        let recipe = surface_recipe(region, code)?;
        let edge = surface_edge(
            region.land_surf.base_tex_size,
            self.scale,
            ac_world::texmerge::code_scale(code),
        );
        self.fill_temp_tex_buffer(
            pool,
            region.land_surf.base_tex_size,
            &recipe,
            edge,
            on_stage,
        )
    }

    /// §3.5.4 steps 4–6 over a recipe in the staging buffer: the base copy
    /// (`TileCSI`), then each layer's merge in list order; the first `edge²`
    /// texels read back as the surface.
    pub fn fill_temp_tex_buffer<P: DatSource>(
        &mut self,
        pool: &mut PortalPool<'_, P>,
        base_tex_size: u32,
        recipe: &SurfaceRecipe,
        edge: u32,
        mut on_stage: impl FnMut(usize, &RgbaImage),
    ) -> Result<RgbaImage, TexMergeError> {
        self.fill(pool, base_tex_size, recipe, edge, Some(&mut on_stage))
    }

    /// [`Self::fill_temp_tex_buffer`]'s body; `on_stage` `None` takes no stage copy.
    fn fill<P: DatSource>(
        &mut self,
        pool: &mut PortalPool<'_, P>,
        base_tex_size: u32,
        recipe: &SurfaceRecipe,
        edge: u32,
        mut on_stage: Option<&mut StageObserver<'_>>,
    ) -> Result<RgbaImage, TexMergeError> {
        let staging_len = (base_tex_size as usize * base_tex_size as usize * 4)
            .max(edge as usize * edge as usize * 4);
        if self.tex_data.len() != staging_len {
            self.tex_data = vec![0; staging_len];
        }
        let base = self.base(pool, recipe.base.tex);
        let mut tex_data = std::mem::take(&mut self.tex_data);
        tile_csi(&mut tex_data, edge, base.as_deref(), recipe.base.tex_tiling);
        if let Some(f) = on_stage.as_mut() {
            f(0, &visible(&tex_data, edge));
        }
        let mut result = Ok(());
        for (i, layer) in recipe.layers.iter().enumerate() {
            let Some(src) = self.base(pool, layer.tex.tex) else {
                // `TerrainTex::InitEnd` failed: the layer has no texture to
                // merge. §3.5.7 states the merge over a loaded texture only;
                // nothing to paint, so the layer contributes nothing.
                continue;
            };
            let alpha = match self.alpha(pool, layer.alpha) {
                Ok(a) => a,
                Err(e) => {
                    result = Err(e);
                    break;
                }
            };
            if let Err(e) = merge_texture(
                &mut tex_data,
                edge,
                &src,
                layer.tex.tex,
                &alpha,
                layer.alpha,
                layer.rot,
            ) {
                result = Err(e);
                break;
            }
            if let Some(f) = on_stage.as_mut() {
                f(i + 1, &visible(&tex_data, edge));
            }
        }
        let out = visible(&tex_data, edge);
        self.tex_data = tex_data;
        result.map(|_| out)
    }
}

/// The first `edge²` texels of the staging buffer — what `CreateLScapeTexture`
/// copies out (§3.5.3).
pub fn visible(tex_data: &[u8], edge: u32) -> RgbaImage {
    let n = edge as usize * edge as usize * 4;
    RgbaImage {
        width: edge,
        height: edge,
        data: tex_data[..n].to_vec(),
    }
}

/// The same texels in retail's `B, G, R, X` byte order — the bytes §3.5.8's
/// CRC-32 rows are over.
pub fn visible_bgrx(img: &RgbaImage) -> Vec<u8> {
    let mut out = img.data.clone();
    for px in out.chunks_exact_mut(4) {
        px.swap(0, 2);
    }
    out
}

/// §3.5.4 step 4, `CopyAndTile` → `ImgTex::CopyCSI` → `TileCSI`, as bytes:
/// copy `(c, r)` (`c` outer, `r` inner) starts at texel `c·src_w + r·src_h·edge`
/// and lays `src_h` rows of `src_w` texels on a stride of `edge`, whole dwords
/// out of the source read as a flat array, unscaled and unclipped — the
/// destination row stride is the surface's `edge` whatever the source size,
/// so below full detail the copies overrun into the staging slack and the
/// last writer wins (the closed form: one untiled copy of the top-left
/// `edge²` corner shifted down `q = src_w / edge` rows, the top `q` rows
/// duplicated). With no texture, the dword `0x0000FF00` in every visible
/// texel (§3.5.3). A write past the buffer's end is dropped: the buffer is
/// `base_tex_size²` texels, which every retail copy fits.
pub fn tile_csi(tex_data: &mut [u8], edge: u32, src: Option<&RgbaImage>, tiling: u32) {
    let edge = edge as usize;
    let Some(src) = src else {
        for px in tex_data[..edge * edge * 4].chunks_exact_mut(4) {
            // B = 0, G = 0xFF, R = 0, X = 0 — in this buffer's RGBA order.
            px.copy_from_slice(&[0, 0xFF, 0, 0]);
        }
        return;
    };
    let sw = src.width as usize;
    let sh = src.height as usize;
    let texels = tex_data.len() / 4;
    for c in 0..tiling as usize {
        for r in 0..tiling as usize {
            let start = c * sw + r * sh * edge;
            for row in 0..sh {
                let at = start + row * edge;
                if at >= texels {
                    break;
                }
                let n = sw.min(texels - at);
                tex_data[at * 4..(at + n) * 4]
                    .copy_from_slice(&src.data[row * sw * 4..(row * sw + n) * 4]);
            }
        }
    }
}

/// §3.5.7's per-texel blend: `a == 0 → s`, `a >= 0xFF → d`, else
/// `(s·(0x100 − a) + d·a) >> 8` with `a > 0x80 → a + 1`, on one channel.
#[inline]
pub fn blend_channel(s: u8, d: u8, a: u8) -> u8 {
    if a == 0 {
        return s;
    }
    if a == 0xFF {
        return d;
    }
    let mut a = a as u32;
    if a > 0x80 {
        a += 1;
    }
    ((s as u32 * (0x100 - a) + d as u32 * a) >> 8) as u8
}

/// The alpha-map walk for one rotation (§3.5.7): the start texel and the
/// per-column / per-row strides, over a map of `w × h` — ROT_0 `(+1, +W)`,
/// ROT_90 start `W−1` `(+W, −1)`, ROT_180 start `W·H−1` `(−1, −W)`, ROT_270
/// start `(H−1)·W` `(−W, +1)`.
pub fn rotation_walk(rot: Rot, w: usize, h: usize) -> (isize, isize, isize) {
    let (w, h) = (w as isize, h as isize);
    match rot {
        Rot::Rot0 => (0, 1, w),
        Rot::Rot90 => (w - 1, w, -1),
        Rot::Rot180 => (w * h - 1, -1, -w),
        Rot::Rot270 => ((h - 1) * w, -w, 1),
    }
}

/// §3.5.7's arm: `rep = edge / alpha_w` (1 when `alpha_w ≥ edge`), `step =
/// alpha_w / edge` (1 when `alpha_w ≤ edge`); the magnify arm runs iff
/// `rep > 1`.
pub fn merge_arm(edge: u32, alpha_w: u32) -> (bool, u32, u32) {
    let rep = if alpha_w >= edge { 1 } else { edge / alpha_w };
    let step = if alpha_w <= edge { 1 } else { alpha_w / edge };
    (rep > 1, rep, step)
}

/// §3.5.7 `ImgTex::MergeTexture(dst, edge, edge, src, tiling, alpha, rot)` over
/// the staging buffer's first `edge²` texels: one byte of the alpha map per
/// destination texel — the coverage of what is ALREADY in the buffer — never
/// filtered. Magnify arm (`rep > 1`): each alpha texel covers `rep × rep`
/// destination texels and the layer texture TILES (`x & (src_w − 1)`, row
/// counter modulo `src_h`). Subsample arm: the alpha pointer advances by
/// `column_step · step` per texel and `row_step · step` per row (the whole
/// map, point-sampled), while the LAYER pointer advances one texel per
/// destination texel and its own width per row with no wrap — cropped to its
/// top-left `edge²` corner, not minified. The rotation is the
/// transposed/reversed walk of [`rotation_walk`], with the map's stride taken
/// as the BASE texture's width. Only bytes 0/1/2 are written.
pub fn merge_texture(
    tex_data: &mut [u8],
    edge: u32,
    src: &RgbaImage,
    src_did: DataId,
    alpha: &AlphaMap,
    alpha_did: DataId,
    rot: Rot,
) -> Result<(), TexMergeError> {
    if alpha.width != src.width || alpha.height != src.height {
        return Err(TexMergeError::SizeMismatch {
            tex: src_did.raw(),
            tw: src.width,
            th: src.height,
            alpha: alpha_did.raw(),
            aw: alpha.width,
            ah: alpha.height,
        });
    }
    let (magnify, rep, step) = merge_arm(edge, alpha.width);
    let (rep, step) = (rep as usize, step as usize);
    let edge = edge as usize;
    let sw = src.width as usize;
    let sh = src.height as usize;
    let (start, dx_step, dy_step) = rotation_walk(rot, sw, sh);
    for y in 0..edge {
        let (ay, sy) = if magnify {
            (y / rep, y % sh)
        } else {
            (y * step, y)
        };
        let arow = start + ay as isize * dy_step;
        let srow = &src.data[sy * sw * 4..(sy + 1) * sw * 4];
        let drow = &mut tex_data[y * edge * 4..(y + 1) * edge * 4];
        for x in 0..edge {
            let (ax, sx) = if magnify {
                (x / rep, x & (sw - 1))
            } else {
                (x * step, x)
            };
            let ai = arow + ax as isize * dx_step;
            let a = alpha.data[ai as usize];
            // Item BR1: `blend_channel`'s two end arms taken for the whole texel —
            // `a == 0xFF` keeps `d`, `a == 0` writes `s` — the same bytes, without
            // the per-channel call (the maps are mostly one or the other).
            if a == 0xFF {
                continue;
            }
            let s = &srow[sx * 4..sx * 4 + 3];
            let d = &mut drow[x * 4..x * 4 + 3];
            if a == 0 {
                d.copy_from_slice(s);
                continue;
            }
            for c in 0..3 {
                d[c] = blend_channel(s[c], d[c], a);
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn solid(w: u32, h: u32, rgb: [u8; 3]) -> RgbaImage {
        let mut data = Vec::with_capacity((w * h * 4) as usize);
        for _ in 0..w * h {
            data.extend_from_slice(&[rgb[0], rgb[1], rgb[2], 0xFF]);
        }
        RgbaImage {
            width: w,
            height: h,
            data,
        }
    }

    fn px(img: &RgbaImage, x: u32, y: u32) -> [u8; 4] {
        let i = ((y * img.width + x) * 4) as usize;
        img.data[i..i + 4].try_into().unwrap()
    }

    /// A `w × h` texture whose texel (x, y) is `[x as u8, y as u8, (x ^ y) as u8, 0xFF]`.
    fn coords(w: u32, h: u32) -> RgbaImage {
        let mut data = Vec::with_capacity((w * h * 4) as usize);
        for y in 0..h {
            for x in 0..w {
                data.extend_from_slice(&[x as u8, y as u8, (x ^ y) as u8, 0xFF]);
            }
        }
        RgbaImage {
            width: w,
            height: h,
            data,
        }
    }

    /// §3.5.3's full table: the six edges and nothing else.
    #[test]
    fn surface_edge_is_the_shift_over_the_scale() {
        for (detail, edge1, edge4) in [
            (0, 1024, 256),
            (1, 1024, 256),
            (2, 512, 128),
            (3, 256, 64),
            (4, 64, 16),
        ] {
            let s = ImageScale::from_landscape_texture_detail(detail);
            assert_eq!(surface_edge(1024, s, 1), edge1, "detail {detail}");
            assert_eq!(surface_edge(1024, s, 4), edge4, "detail {detail}");
        }
        assert_eq!(surface_edge(16, ImageScale::EighthRes, 4), MIN_TEX_SIZE);
        assert_eq!(IMAGE_SHIFT, [0, 1, 2, 4]);
    }

    /// `pipeline.md` §3.7.2 / `ui/prefs.md`: `[4, 3, 2, 1, 0]` for VeryLow …
    /// VeryHigh, `detail == 0 ? FULL_RES : detail − 1` — 0 and 1 are the same
    /// setting; the seed 2 (Medium) is HALF_RES.
    #[test]
    fn preference_to_scale() {
        assert_eq!(
            ImageScale::from_landscape_texture_detail(0),
            ImageScale::FullRes
        );
        assert_eq!(
            ImageScale::from_landscape_texture_detail(1),
            ImageScale::FullRes
        );
        assert_eq!(
            ImageScale::from_landscape_texture_detail(2),
            ImageScale::HalfRes
        );
        assert_eq!(
            ImageScale::from_landscape_texture_detail(3),
            ImageScale::QuarterRes
        );
        assert_eq!(
            ImageScale::from_landscape_texture_detail(4),
            ImageScale::EighthRes
        );
        // Item MM11: the preference's store moves no generation; the flush's re-bake does.
        let mut ls = LandSurf::new(ImageScale::HalfRes);
        let g = ls.bake_gen();
        assert!(!ls.set_scale(ImageScale::HalfRes));
        assert!(ls.set_scale(ImageScale::FullRes));
        assert_eq!(ls.bake_gen(), g);
        ls.rebaked();
        assert_eq!(ls.bake_gen(), g + 1);
    }

    /// §3.5.7's blend on the hinge values: 0 hands the texel to the new
    /// layer, 0xFF keeps the ground, 0x80 is an exact half, and the `a + 1`
    /// bias above 0x80 makes 0xFE almost all ground.
    #[test]
    fn blend_hinges() {
        assert_eq!(blend_channel(200, 10, 0), 200);
        assert_eq!(blend_channel(200, 10, 0xFF), 10);
        assert_eq!(
            blend_channel(200, 100, 0x80),
            ((200u32 * 128 + 100 * 128) >> 8) as u8
        );
        // a = 0xFE → 0xFF after the bias: (s·1 + d·255) >> 8.
        assert_eq!(blend_channel(0, 255, 0xFE), ((255u32 * 255) >> 8) as u8);
        // Equal source and ground come out EXACT at every alpha: `(s·(256−a) +
        // d·a) >> 8` with s == d is s·256 >> 8 — a `/255` or an unbiased
        // shift would drift.
        for a in [1u8, 0x7F, 0x80, 0x81, 0xFE] {
            assert_eq!(blend_channel(255, 255, a), 255, "a = {a:#x}");
            assert_eq!(blend_channel(37, 37, a), 37, "a = {a:#x}");
        }
    }

    /// `TileCSI` at full detail: 2 × 2 copies of the source across the
    /// surface, whole dwords (the fourth byte comes with the texel); with no
    /// source, the green dword.
    #[test]
    fn tile_csi_at_full_detail_tiles_two_by_two() {
        let src = coords(8, 8);
        let mut buf = vec![0u8; 16 * 16 * 4];
        tile_csi(&mut buf, 16, Some(&src), 2);
        let v = visible(&buf, 16);
        for y in 0..16u32 {
            for x in 0..16u32 {
                assert_eq!(px(&v, x, y), px(&src, x % 8, y % 8), "({x},{y})");
            }
        }
        tile_csi(&mut buf, 16, None, 2);
        assert!(visible(&buf, 16)
            .data
            .chunks_exact(4)
            .all(|p| p == [0, 0xFF, 0, 0]));
    }

    /// `TileCSI` below full detail (§3.5.4's closed form, re-derived here
    /// from the byte model at every shipped ratio): the visible base is the
    /// source's top-left `edge²` corner shifted DOWN `q = src_w / edge` rows
    /// with the top `q` rows duplicated — and at `q` past the surface, no
    /// shift at all.
    #[test]
    fn tile_csi_below_full_detail_shifts_the_corner_down_q_rows() {
        // A 64² source standing in for retail's 512² (the ratios are what
        // matter): edges 64 (1:1, q = 1), 32 (q = 2), 16 (q = 4), 8 (q = 8),
        // 2 (q = 32 > edge: the c = 1 copy misses the surface).
        let src = coords(64, 64);
        let staging = 128 * 128 * 4; // base_tex_size² for a 64² source tiled 2×2
        for edge in [64u32, 32, 16, 8, 2] {
            let mut buf = vec![0u8; staging];
            tile_csi(&mut buf, edge, Some(&src), 2);
            let v = visible(&buf, edge);
            let q = 64 / edge;
            for y in 0..edge {
                for x in 0..edge {
                    let want = if q < edge && y >= q {
                        px(&src, x, y - q)
                    } else {
                        px(&src, x, y)
                    };
                    assert_eq!(px(&v, x, y), want, "edge {edge} at ({x},{y})");
                }
            }
        }
    }

    /// The four rotation walks send the map's own NW corner (index 0) where
    /// §3.5.7 says: ROT_90 to the cell's SW, ROT_180 to its SE, ROT_270 to
    /// its NE — one quarter turn per step, `SW→SE→NE→NW`.
    #[test]
    fn rotation_walk_corners() {
        let (w, h) = (4usize, 4usize);
        let at = |rot: Rot, x: usize, y: usize| {
            let (s, dx, dy) = rotation_walk(rot, w, h);
            s + x as isize * dx + y as isize * dy
        };
        let find0 = |rot: Rot| {
            for y in 0..h {
                for x in 0..w {
                    if at(rot, x, y) == 0 {
                        return (x, y);
                    }
                }
            }
            unreachable!()
        };
        assert_eq!(find0(Rot::Rot0), (0, 0), "NW stays NW");
        assert_eq!(find0(Rot::Rot90), (0, h - 1), "NW → SW");
        assert_eq!(find0(Rot::Rot180), (w - 1, h - 1), "NW → SE");
        assert_eq!(find0(Rot::Rot270), (w - 1, 0), "NW → NE");
        for rot in Rot::ALL {
            let mut seen = vec![false; w * h];
            for y in 0..h {
                for x in 0..w {
                    let i = at(rot, x, y);
                    assert!((0..(w * h) as isize).contains(&i));
                    assert!(!seen[i as usize]);
                    seen[i as usize] = true;
                }
            }
        }
    }

    /// §3.5.7's arm table: magnify iff `rep > 1`; `step` for the rest.
    #[test]
    fn merge_arm_by_replication_factor() {
        assert_eq!(merge_arm(1024, 512), (true, 2, 1));
        assert_eq!(merge_arm(512, 512), (false, 1, 1));
        assert_eq!(merge_arm(256, 512), (false, 1, 2));
        assert_eq!(merge_arm(128, 512), (false, 1, 4));
        assert_eq!(merge_arm(64, 512), (false, 1, 8));
        assert_eq!(merge_arm(16, 512), (false, 1, 32));
    }

    /// The magnify arm (alpha 2×2 under a 4×4 surface, texture 2×2 tiled):
    /// each alpha texel covers a 2×2 destination block; alpha 0 hands the
    /// block to the layer, 0xFF keeps the ground, and the layer texture
    /// tiles with `x & (w − 1)` / `y mod h`.
    #[test]
    fn merge_magnify_arm() {
        let ground = solid(2, 2, [10, 10, 10]);
        let mut buf = vec![0u8; 4 * 4 * 4];
        tile_csi(&mut buf, 4, Some(&ground), 2);
        let mut layer = solid(2, 2, [200, 0, 0]);
        layer.data[4 * 3..4 * 3 + 3].copy_from_slice(&[0, 200, 0]); // texel (1,1) green
        let alpha = AlphaMap {
            width: 2,
            height: 2,
            // NW 0 (paint), NE 0xFF (keep), SW 0x80 (half), SE 0xFF (keep)
            data: vec![0, 0xFF, 0x80, 0xFF],
        };
        merge_texture(
            &mut buf,
            4,
            &layer,
            DataId::new(1),
            &alpha,
            DataId::new(2),
            Rot::Rot0,
        )
        .unwrap();
        let dst = visible(&buf, 4);
        assert_eq!(px(&dst, 0, 0), [200, 0, 0, 0xFF]);
        assert_eq!(px(&dst, 1, 1), [0, 200, 0, 0xFF]);
        assert_eq!(px(&dst, 2, 0), [10, 10, 10, 0xFF]);
        assert_eq!(px(&dst, 3, 1), [10, 10, 10, 0xFF]);
        assert_eq!(px(&dst, 0, 2), [105, 5, 5, 0xFF]);
        // The fourth byte is never touched by the merge.
        assert!(dst.data.chunks_exact(4).all(|p| p[3] == 0xFF));
    }

    /// The magnify arm at ROT_90: the alpha's NW texel (index 0) now covers
    /// the cell's SW block.
    #[test]
    fn merge_rotation_moves_the_alpha() {
        let ground = solid(2, 2, [10, 10, 10]);
        let mut buf = vec![0u8; 4 * 4 * 4];
        tile_csi(&mut buf, 4, Some(&ground), 2);
        let layer = solid(2, 2, [200, 0, 0]);
        let alpha = AlphaMap {
            width: 2,
            height: 2,
            data: vec![0, 0xFF, 0xFF, 0xFF],
        };
        merge_texture(
            &mut buf,
            4,
            &layer,
            DataId::new(1),
            &alpha,
            DataId::new(2),
            Rot::Rot90,
        )
        .unwrap();
        let dst = visible(&buf, 4);
        assert_eq!(px(&dst, 0, 3), [200, 0, 0, 0xFF], "SW painted");
        assert_eq!(px(&dst, 0, 0), [10, 10, 10, 0xFF], "NW kept");
        assert_eq!(px(&dst, 3, 3), [10, 10, 10, 0xFF], "SE kept");
    }

    /// The subsample arm (alpha 4×4 over a 2×2 surface): the alpha is stepped
    /// by 2 on both axes — the whole map, point-sampled — while the layer
    /// texture is walked one texel per destination texel on its own width:
    /// cropped to its top-left corner, not minified.
    #[test]
    fn merge_subsample_arm_crops_the_layer() {
        let mut buf = vec![0u8; 16 * 4];
        for px in buf[..2 * 2 * 4].chunks_exact_mut(4) {
            px.copy_from_slice(&[10, 10, 10, 0xFF]);
        }
        let layer = coords(4, 4);
        let mut alpha = AlphaMap {
            width: 4,
            height: 4,
            data: vec![0xFF; 16],
        };
        alpha.data[0] = 0; // alpha (0,0) → destination (0,0)
        alpha.data[2 * 4 + 2] = 0; // alpha (2,2) → destination (1,1)
        alpha.data[5] = 0; // alpha (1,1) is skipped by the step
        merge_texture(
            &mut buf,
            2,
            &layer,
            DataId::new(1),
            &alpha,
            DataId::new(2),
            Rot::Rot0,
        )
        .unwrap();
        let dst = visible(&buf, 2);
        assert_eq!(px(&dst, 0, 0), [0, 0, 0, 0xFF], "layer texel (0,0)");
        assert_eq!(
            px(&dst, 1, 1),
            [1, 1, 0, 0xFF],
            "layer texel (1,1), not (2,2)"
        );
        assert_eq!(px(&dst, 1, 0), [10, 10, 10, 0xFF]);
        assert_eq!(px(&dst, 0, 1), [10, 10, 10, 0xFF]);
        // Under a rotation both steps are multiplied by `step`: ROT_180 at
        // step 2 reads alpha (3,3), (1,3), (3,1), (1,1) — every rotation still
        // covers the whole map exactly once.
        let mut buf = vec![0u8; 16 * 4];
        for px in buf[..2 * 2 * 4].chunks_exact_mut(4) {
            px.copy_from_slice(&[10, 10, 10, 0xFF]);
        }
        let mut alpha = AlphaMap {
            width: 4,
            height: 4,
            data: vec![0xFF; 16],
        };
        alpha.data[3 * 4 + 3] = 0; // read by destination (0,0) under ROT_180
        merge_texture(
            &mut buf,
            2,
            &layer,
            DataId::new(1),
            &alpha,
            DataId::new(2),
            Rot::Rot180,
        )
        .unwrap();
        let dst = visible(&buf, 2);
        assert_eq!(px(&dst, 0, 0), [0, 0, 0, 0xFF]);
        assert_eq!(px(&dst, 1, 1), [10, 10, 10, 0xFF]);
        // A layer texture and alpha map of different sizes are refused.
        let small = AlphaMap {
            width: 2,
            height: 2,
            data: vec![0; 4],
        };
        assert!(matches!(
            merge_texture(
                &mut buf,
                2,
                &layer,
                DataId::new(1),
                &small,
                DataId::new(2),
                Rot::Rot0
            ),
            Err(TexMergeError::SizeMismatch { .. })
        ));
    }

    /// `visible_bgrx` swaps R and B and leaves the fourth byte.
    #[test]
    fn bgrx_is_the_swap() {
        let img = RgbaImage {
            width: 1,
            height: 1,
            data: vec![1, 2, 3, 4],
        };
        assert_eq!(visible_bgrx(&img), vec![3, 2, 1, 4]);
    }
}

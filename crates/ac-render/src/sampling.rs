//! Sampler states and mip chains — `render/pipeline.md` §3.7.1–§3.7.2 and
//! `dat/texture.md` §3.6.1 (A·R131, item WL2).
//!
//! **The sampler.** `SetDefaultD3DStates` writes one block to every sampler:
//! ADDRESSU/V WRAP, ADDRESSW CLAMP, MAG/MIN LINEAR, MIP POINT as a baseline,
//! MIPMAPLODBIAS 0 (overwritten per frame), MAXMIPLEVEL 0, MAXANISOTROPY = the
//! device cap, SRGBTEXTURE 0 — the texture is sampled AS STORED, no sRGB
//! decode. The POINT baseline never reaches drawn geometry: `SetSurface` and
//! `SetDetailSurfaceInternal` raise every drawn subset to (LINEAR, LINEAR,
//! LINEAR) — trilinear — and `SetSamplerFilterMode` rewrites that request by
//! the preference: LINEAR min/mag → ANISOTROPIC iff `Render.TextureFiltering`
//! is 3 and the caps allow; LINEAR mip → POINT iff it is 0. `BeginScene` then
//! writes ONE mip LOD bias to all sixteen samplers every frame: −1.4 iff the
//! preference is 2 (Sharp), else `RenderD3D.MipmapLODBias` = 0.0 (a dead knob).
//! Stage 0's addressing is the only per-stage difference (WRAP on a stippled
//! subset, else CLAMP — `material.md` §3.4/§3.5) and stays with the caller.
//!
//! **The mip chain** (`texture.md` §3.6.1) is synthesized at load, by D3DX,
//! only for a FourCC (DXT) surface: the stored dimensions are right-shifted by
//! `fCurrentTextureScale` (the ENVIRONMENT texture-detail preference's scale
//! for ordinary surfaces, 0 at the seed) with a reduced dimension raised back
//! to `min_tex_size` 8 (only when the shift is non-zero), then `levels =
//! min(4, ⌊log2 max(w,h)⌋ + 1)`; every other format gets ONE level (a paletted
//! record is expanded to 32-bit first and so is never FourCC). The filter is
//! `D3DX_FILTER_BOX | MIRROR` for level 0's load and for every level below.
//! **Item MM5:** a DXT texture's levels are D3DX's — built on the CPU copy at
//! load by `ac_dat::dxt` (`dat/dxt-codec.md`), held in
//! `material::TexBits::Compressed`; no level is made on the device.
//!
//! **[DERIVED — platform] Platform mappings, declared (ADR 0009 §4's class):**
//! - wgpu's `SamplerDescriptor` has no LOD-bias field; the per-frame bias is
//!   a uniform the shaders apply through `textureSampleBias` — the same LOD
//!   offset, applied at the sample instead of the sampler.
//! - `D3DCAPS9.MaxAnisotropy` is the adapter's; wgpu fixes the reachable
//!   maximum at 16 ([`MAX_ANISOTROPY`]) and needs mag/min/mip all LINEAR
//!   under anisotropy — which is exactly the retail request.
//!
//! **Item MM7 — the device copy is the CPU copy's format** (`world/memory.md` §3.1 step 6:
//! `UpdateTexture`, a same-format copy; §3.6 M2 / M3): a DXT1 / DXT3 / DXT5 record's chain goes
//! up as `Bc1` / `Bc2` / `Bc3RgbaUnorm` (linear, as `D3DFMT_DXTn` are), each level's ENCODED
//! bytes as they sit in the CPU copy ([`upload_dxt_chain`]); `Rgba8Unorm` is the paletted and
//! linear 32-bit records' device format only (§3.5 (f)). [DERIVED — platform (item MM7): an
//! adapter without `TEXTURE_COMPRESSION_BC` gets each DXT level decoded to `Rgba8Unorm` for the
//! upload — the pre-MM7 copy; every desktop D3D12 / Vulkan / Metal adapter has the feature.]
//!
//! **Item MM9:** a DXT1 / DXT3 / DXT5 texture at a non-zero `fCurrentTextureScale` is reduced
//! as §3.6.1 (i) states, on the CPU copy at load (`material::DxtChain::build`,
//! `ac_dat::dxt::reduced_level0`). [`box_halve`] / [`mip_chain`] remain for the one arm the spec
//! does not state — a DXT2 / DXT4 record at a non-zero scale — and for a one-level texture's
//! reduction (`material::TexBits::device_levels`).
//!
//! **Item GS2 — the DEVICE chain of a one-level texture** (`dat/texture.md` §3.6.1 (c′), A·R462;
//! §3.6.1 (c)'s "one level" is the SYSTEM copy's): every one-level non-FourCC texture — the
//! terrain composite (`renderer::upload_texture`), the combined / 32-bit records
//! (`TexBits::device_levels`) — goes to the device with [`autogen_sublevels`]' chain to 1×1,
//! remade from level 0 at every upload; FourCC (DXT) keeps its CPU chain. The ground is sampled
//! with this module's descriptor (§3.7.1 CORRECTION: LINEAR/LINEAR/LINEAR, anisotropy only at
//! TextureFiltering 3, bias 0 / −1.4 at Sharp through the shader).

use crate::texture::RgbaImage;

/// `Render.TextureFiltering`'s four choices, stored as the choice INDEX
/// (`ui/prefs.md`; `pipeline.md` §3.7.2). Seed 1, Trilinear.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum TextureFiltering {
    Bilinear = 0,
    #[default]
    Trilinear = 1,
    Sharp = 2,
    Anisotropic = 3,
}

impl TextureFiltering {
    /// The registered choice index → the choice; `None` off the list.
    pub fn from_index(i: u32) -> Option<TextureFiltering> {
        Some(match i {
            0 => TextureFiltering::Bilinear,
            1 => TextureFiltering::Trilinear,
            2 => TextureFiltering::Sharp,
            3 => TextureFiltering::Anisotropic,
            _ => return None,
        })
    }
}

/// §3.7.1: the `−1.4f` literal (`0xBFB33333`) — the client's one sharpening
/// constant.
pub const SHARP_LOD_BIAS: f32 = -1.4;

/// wgpu's reachable `anisotropy_clamp` maximum — the platform's
/// `D3DCAPS9.MaxAnisotropy`.
pub const MAX_ANISOTROPY: u16 = 16;

/// `texture.md` §3.6.1: `ImgTex::min_tex_size`, the floor a REDUCED dimension
/// is raised back to (only when the shift is non-zero).
pub const MIN_TEX_SIZE: u32 = 8;

/// `texture.md` §3.6.1(b): the constant ceiling on the level count.
pub const MAX_MIP_LEVELS: u32 = 4;

/// What the texture path reads out of `Render::m_RenderPrefs`: the filtering
/// choice and `fCurrentTextureScale` for ordinary world surfaces (the
/// ENVIRONMENT detail's `max(pref − 1, 0)`, an `ImageScaleType` 0..3 — the
/// dimensions are shifted by that VALUE, §3.6.1(a); the landscape's
/// `ImageShift` table is the composite's own, `ac_render::texmerge`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct TexturePrefs {
    pub filtering: TextureFiltering,
    /// `max(EnvironmentTextureDetail − 1, 0)`, 0..3 — the environment preference's scale value.
    /// **Item MM11:** no upload reads it; a texture's device copy is reduced by the
    /// `fCurrentTextureScale` its CPU copy was built at (`material::TexCore::scale`).
    pub env_scale: u32,
}

impl Default for TexturePrefs {
    /// The registered seeds: Trilinear; `Render.EnvironmentTextureDetail` 1 →
    /// scale 0.
    fn default() -> Self {
        TexturePrefs {
            filtering: TextureFiltering::Trilinear,
            env_scale: 0,
        }
    }
}

impl TexturePrefs {
    /// `Render::UpdateFromPreferences` for this path: the filtering index and
    /// `max(environment_detail − 1, 0)` (clamped to EIGHTH_RES 3).
    pub fn from_preferences(
        texture_filtering: u32,
        environment_texture_detail: u32,
    ) -> Option<Self> {
        Some(TexturePrefs {
            filtering: TextureFiltering::from_index(texture_filtering)?,
            env_scale: environment_texture_detail.saturating_sub(1).min(3),
        })
    }

    /// A stable key for the pipeline-family cache: the filtering choice and
    /// the scale — two renderers under different preferences must not share
    /// samplers.
    pub fn key(self) -> u64 {
        (self.filtering as u64) | ((self.env_scale as u64) << 8)
    }

    /// `BeginScene`'s per-frame mip LOD bias on all sixteen samplers: `−1.4`
    /// iff Sharp, else `RenderD3D.MipmapLODBias` = 0.0 (never loaded).
    pub fn lod_bias(self) -> f32 {
        if self.filtering == TextureFiltering::Sharp {
            SHARP_LOD_BIAS
        } else {
            0.0
        }
    }

    /// The sampler a drawn subset is sampled with (§3.7.1's block after
    /// `SetSurface`'s trilinear request and `SetSamplerFilterMode`'s two
    /// rewrites), for one stage-0 addressing mode (WRAP or CLAMP; W is CLAMP
    /// always).
    pub fn sampler_descriptor(
        self,
        address: wgpu::AddressMode,
        label: &'static str,
    ) -> wgpu::SamplerDescriptor<'static> {
        let (mip, anisotropy) = match self.filtering {
            TextureFiltering::Bilinear => (wgpu::FilterMode::Nearest, 1),
            TextureFiltering::Trilinear | TextureFiltering::Sharp => (wgpu::FilterMode::Linear, 1),
            TextureFiltering::Anisotropic => (wgpu::FilterMode::Linear, MAX_ANISOTROPY),
        };
        wgpu::SamplerDescriptor {
            label: Some(label),
            address_mode_u: address,
            address_mode_v: address,
            address_mode_w: wgpu::AddressMode::ClampToEdge,
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            mipmap_filter: mip,
            lod_min_clamp: 0.0,
            lod_max_clamp: 32.0,
            compare: None,
            anisotropy_clamp: anisotropy,
            border_color: None,
        }
    }
}

/// `texture.md` §3.6.1(a)+(b): the reduced dimensions and the level count
/// for a surface of `w × h` at `fCurrentTextureScale = scale`, FourCC or not.
/// `(reduced_w, reduced_h, levels)`.
pub fn mip_levels(w: u32, h: u32, scale: u32, fourcc: bool) -> (u32, u32, u32) {
    let reduce = |d: u32| {
        if scale == 0 {
            d
        } else {
            (d >> scale).max(MIN_TEX_SIZE).min(d)
        }
    };
    let (rw, rh) = (reduce(w), reduce(h));
    if !fourcc {
        return (rw, rh, 1);
    }
    // A literal halving loop seeded at 1, clamped against the constant 4.
    let mut levels = 1;
    let mut m = rw.max(rh);
    while m > 1 {
        m >>= 1;
        levels += 1;
    }
    (rw, rh, levels.min(MAX_MIP_LEVELS))
}

/// `texture.md` §3.6.1(f): the accounted size — `bpp·w·h/8` for level 0 plus
/// a quarter per extra level.
pub fn accounted_bytes(level0_bytes: u32, levels: u32) -> u32 {
    let mut total = level0_bytes;
    let mut l = level0_bytes;
    for _ in 1..levels {
        l /= 4;
        total += l;
    }
    total
}

/// One BOX halving: each output texel is the mean of its 2×2 source block,
/// rounded half up. An odd dimension halves to `max(1, d / 2)` with the last
/// row/column's block reading the mirrored neighbour (`MIRROR`); no retail
/// DXT surface is odd.
pub fn box_halve(img: &RgbaImage) -> RgbaImage {
    let (w, h) = (img.width as usize, img.height as usize);
    let (ow, oh) = ((w / 2).max(1), (h / 2).max(1));
    let mut data = vec![0u8; ow * oh * 4];
    let at = |x: usize, y: usize| {
        let x = x.min(w - 1);
        let y = y.min(h - 1);
        &img.data[(y * w + x) * 4..(y * w + x) * 4 + 4]
    };
    for y in 0..oh {
        for x in 0..ow {
            // MIRROR: a source index past the edge reflects back.
            let mirror = |i: usize, n: usize| if i < n { i } else { 2 * n - 1 - i };
            let (x0, x1) = (mirror(2 * x, w), mirror(2 * x + 1, w));
            let (y0, y1) = (mirror(2 * y, h), mirror(2 * y + 1, h));
            let px = [at(x0, y0), at(x1, y0), at(x0, y1), at(x1, y1)];
            for c in 0..4 {
                let sum: u32 = px.iter().map(|p| p[c] as u32).sum();
                data[(y * ow + x) * 4 + c] = ((sum + 2) / 4) as u8;
            }
        }
    }
    RgbaImage {
        width: ow as u32,
        height: oh as u32,
        data,
    }
}

/// The whole chain for one decoded surface: level 0 at the reduced
/// dimensions (`D3DXLoadSurfaceFromSurface` with BOX|MIRROR — a `scale`-fold
/// halving of the record), then `levels − 1` halvings (`D3DXFilterTexture`).
pub fn mip_chain(img: &RgbaImage, scale: u32, fourcc: bool) -> Vec<RgbaImage> {
    let (rw, rh, levels) = mip_levels(img.width, img.height, scale, fourcc);
    let mut level0 = img.clone();
    while level0.width > rw || level0.height > rh {
        level0 = box_halve(&level0);
    }
    let mut chain = vec![level0];
    for _ in 1..levels {
        let next = box_halve(chain.last().expect("level 0"));
        chain.push(next);
    }
    chain
}

/// **Item GS2 — a one-level non-FourCC texture's DEVICE chain** (`dat/texture.md` §3.6.1 (c′),
/// A·R462; `world/memory.md` M4): retail creates that device copy `D3DUSAGE_AUTOGENMIPMAP`, so the
/// driver makes its sublevels from level 0 and remakes them on every `UpdateTexture`. D3D9 states
/// neither the kernel nor the depth; the CLIENT line's closest stated contract is `Levels = 0`
/// (every level down to 1×1) under the default `D3DTEXF_LINEAR` autogen filter, each level the
/// 2×2 average of the one above ([`box_halve`]). [DERIVED — the stated contract, not retail's
/// driver bits (the GS2 ledger row).] `level0` is the CPU copy's one level at its scale; the
/// CPU copy itself stays one level (M2 / M4) — this returns levels 1.. only, made at upload and
/// dropped once written. Every adapter takes the chain: wgpu has no `CANAUTOGENMIPMAP` cap to
/// fail and no `D3DOK_NOAUTOGEN` format refusal.
pub fn autogen_sublevels(level0: &RgbaImage) -> Vec<RgbaImage> {
    let mut subs: Vec<RgbaImage> = Vec::new();
    loop {
        let last = subs.last().unwrap_or(level0);
        if last.width <= 1 && last.height <= 1 {
            return subs;
        }
        let next = box_halve(last);
        subs.push(next);
    }
}

/// Upload one world surface as its chain: `Rgba8Unorm` — sampled AS STORED
/// (SRGBTEXTURE 0), never sRGB-decoded — with `mip_level_count` = the chain's
/// length, level 0 at the reduced dimensions. **Item GS2:** a one-level non-FourCC texture's
/// chain is level 0 + [`autogen_sublevels`].
pub fn upload_world_texture(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    label: &str,
    chain: &[&RgbaImage],
) -> wgpu::Texture {
    let level0 = chain[0];
    let texture = device.create_texture(&wgpu::TextureDescriptor {
        label: Some(label),
        size: wgpu::Extent3d {
            width: level0.width,
            height: level0.height,
            depth_or_array_layers: 1,
        },
        mip_level_count: chain.len() as u32,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba8Unorm,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
    });
    for (level, img) in chain.iter().enumerate() {
        queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &texture,
                mip_level: level as u32,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            &img.data,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(img.width * 4),
                rows_per_image: Some(img.height),
            },
            wgpu::Extent3d {
                width: img.width,
                height: img.height,
                depth_or_array_layers: 1,
            },
        );
    }
    texture
}

/// **Item MM7 — a DXT texture's device copy: the chain itself** (`world/memory.md` §3.1 step 6,
/// §3.6 M2 / M3; `dat/dxt-codec.md` §4: the chain's bytes are retail's). A texture in the
/// record's block format (`Bc1RgbaUnorm` for DXT1, `Bc2` DXT3, `Bc3` DXT5) with the chain's
/// level count, each level written as the CPU copy holds it — whole 4×4 blocks, a level below
/// 4 texels one partial block — no decode. The chain is at its texture scale already (item MM9,
/// §3.6.1 (i)). `None` (the caller decodes) for a DXT2 / DXT4 record (the spec-silent arm of
/// [`crate::material::TexBits::device_levels`]), or a device without
/// `TEXTURE_COMPRESSION_BC` (the declared fallback, module doc).
pub fn upload_dxt_chain(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    label: &str,
    chain: &crate::material::DxtChain,
    scale: u32,
) -> Option<wgpu::Texture> {
    let kind = ac_dat::dxt::Dxt::from_format(chain.format.id)?;
    // Item MM9: the chain is already at its texture scale (§3.6.1 (i), `DxtChain::build`).
    let _ = scale;
    if !device
        .features()
        .contains(wgpu::Features::TEXTURE_COMPRESSION_BC)
    {
        return None;
    }
    let format = match kind {
        ac_dat::dxt::Dxt::Dxt1 => wgpu::TextureFormat::Bc1RgbaUnorm,
        ac_dat::dxt::Dxt::Dxt3 => wgpu::TextureFormat::Bc2RgbaUnorm,
        ac_dat::dxt::Dxt::Dxt5 => wgpu::TextureFormat::Bc3RgbaUnorm,
    };
    let block = kind.block_bytes() as u32;
    let texture = device.create_texture(&wgpu::TextureDescriptor {
        label: Some(label),
        size: wgpu::Extent3d {
            width: chain.width,
            height: chain.height,
            depth_or_array_layers: 1,
        },
        mip_level_count: chain.levels.len() as u32,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
    });
    for (level, bytes) in chain.levels.iter().enumerate() {
        let (w, h) = chain.level_size(level);
        let (bw, bh) = (w.div_ceil(4), h.div_ceil(4));
        queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &texture,
                mip_level: level as u32,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            bytes,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(bw * block),
                rows_per_image: Some(bh),
            },
            // The level's physical size: whole blocks.
            wgpu::Extent3d {
                width: bw * 4,
                height: bh * 4,
                depth_or_array_layers: 1,
            },
        );
    }
    Some(texture)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `texture.md` §3.6.1's worked row: DXT1 128×128 → 4 levels
    /// (128/64/32/16), 8,192 + 2,048 + 512 + 128 = 10,880 B; the INDEX16
    /// 64×128 surface, expanded to 32-bit, gets one level. And the clamp: a
    /// 1024² DXT surface is still 4 levels; an 8×8 one is 4 too (the census:
    /// every retail DXT surface reaches the clamp).
    #[test]
    fn the_tavern_wall_and_the_ceiling() {
        assert_eq!(mip_levels(128, 128, 0, true), (128, 128, 4));
        assert_eq!(accounted_bytes(8192, 4), 10_880);
        assert_eq!(mip_levels(64, 128, 0, false), (64, 128, 1));
        assert_eq!(mip_levels(1024, 1024, 0, true), (1024, 1024, 4));
        assert_eq!(mip_levels(8, 8, 0, true), (8, 8, 4));
        assert_eq!(mip_levels(4, 4, 0, true), (4, 4, 3));
        // §3.6.1(a): the shift reduces first; a reduced dimension below 8 is
        // raised back to 8 but never above the surface's own size.
        assert_eq!(mip_levels(128, 32, 3, true), (16, 8, 4));
        assert_eq!(mip_levels(4, 4, 3, true), (4, 4, 3));
        assert_eq!(mip_levels(64, 128, 1, false), (32, 64, 1));
    }

    /// §3.7.1/§3.7.2: the four preference arms as sampler descriptors, and
    /// the per-frame bias.
    #[test]
    fn the_four_filtering_arms() {
        let d = |f: TextureFiltering| {
            TexturePrefs {
                filtering: f,
                env_scale: 0,
            }
            .sampler_descriptor(wgpu::AddressMode::Repeat, "t")
        };
        for f in [
            TextureFiltering::Bilinear,
            TextureFiltering::Trilinear,
            TextureFiltering::Sharp,
            TextureFiltering::Anisotropic,
        ] {
            let s = d(f);
            assert_eq!(s.mag_filter, wgpu::FilterMode::Linear);
            assert_eq!(s.min_filter, wgpu::FilterMode::Linear);
            assert_eq!(s.address_mode_u, wgpu::AddressMode::Repeat);
            assert_eq!(s.address_mode_w, wgpu::AddressMode::ClampToEdge);
            assert_eq!(s.lod_min_clamp, 0.0);
        }
        assert_eq!(
            d(TextureFiltering::Bilinear).mipmap_filter,
            wgpu::FilterMode::Nearest
        );
        assert_eq!(
            d(TextureFiltering::Trilinear).mipmap_filter,
            wgpu::FilterMode::Linear
        );
        assert_eq!(
            d(TextureFiltering::Sharp).mipmap_filter,
            wgpu::FilterMode::Linear
        );
        assert_eq!(
            d(TextureFiltering::Anisotropic).anisotropy_clamp,
            MAX_ANISOTROPY
        );
        assert_eq!(d(TextureFiltering::Trilinear).anisotropy_clamp, 1);
        let bias = |f| {
            TexturePrefs {
                filtering: f,
                env_scale: 0,
            }
            .lod_bias()
        };
        assert_eq!(bias(TextureFiltering::Sharp), SHARP_LOD_BIAS);
        assert_eq!(bias(TextureFiltering::Trilinear), 0.0);
        assert_eq!(bias(TextureFiltering::Anisotropic), 0.0);
        assert_eq!(bias(TextureFiltering::Bilinear), 0.0);
        assert_eq!(
            TexturePrefs::default(),
            TexturePrefs::from_preferences(1, 1).unwrap()
        );
        assert_eq!(TexturePrefs::from_preferences(3, 4).unwrap().env_scale, 3);
        assert!(TexturePrefs::from_preferences(4, 1).is_none());
    }

    /// The box halving: a 2×2 block's mean, rounded half up, per channel.
    #[test]
    fn box_halving_is_the_block_mean() {
        let img = RgbaImage {
            width: 4,
            height: 2,
            data: vec![
                0, 0, 0, 255, 2, 0, 0, 255, 10, 20, 30, 255, 10, 20, 30, 255, //
                1, 0, 0, 255, 3, 0, 0, 255, 10, 20, 30, 255, 12, 24, 32, 255,
            ],
        };
        let h = box_halve(&img);
        assert_eq!((h.width, h.height), (2, 1));
        // (0 + 2 + 1 + 3) / 4 = 1.5 → 2 (half up); the alpha stays 255.
        assert_eq!(&h.data[0..4], &[2, 0, 0, 255]);
        assert_eq!(&h.data[4..8], &[11, 21, 31, 255]);
        let chain = mip_chain(&img, 0, true);
        assert_eq!(chain.len(), 3, "4×2 → 2×1 → 1×1");
        assert_eq!((chain[2].width, chain[2].height), (1, 1));
        assert_eq!(mip_chain(&img, 0, false).len(), 1);
    }
}

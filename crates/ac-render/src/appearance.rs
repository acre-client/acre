//! Appearance application — `specs/dat/clothing.md` §3.7–§3.8: how an
//! `ObjDesc` (built by `ac_dat::clothing::build_obj_desc`, or converted from
//! the wire) mutates what a `CPartArray`'s parts draw.
//!
//! Retail order is **parts, then textures, then palettes**, then a re-bake
//! of every affected surface (§3.7). Retail mutates copy-on-write *clones*
//! of the shared surfaces (§3.8 `CopySurfaces` — a red-shirted player never
//! tints every other user of the mesh); this client gets the same isolation
//! structurally: nothing here mutates a record — the outcome is a
//! [`PartAppearance`] per part that `material::complete_surface` consults at
//! load, so shared records and mesh caches stay untouched.
//!
//! The palette pass builds **one** modified palette
//! (`make_modified_palette`, §3.6/§3.8) shared by every part; retail hands
//! it to parts whose `GetOriginalPaletteID()` matches the ObjDesc's base —
//! here the match happens per *surface* (adopted palette == base id) inside
//! the material load. [DERIVED — `dat/clothing.md` §3.8 step 3 states the PART-level
//! join; what a part's `GetOriginalPaletteID` returns is not stated — `04-DERIVED.md`]

use ac_dat::clothing::{make_modified_palette, ClothingError, ObjDesc};
use ac_dat::texture::Palette;
use ac_types::DataId;
use std::collections::HashMap;
use std::sync::Arc;

/// The ObjDesc shift palette: its base palette id, the modified 2048 colours, and the DB palette
/// `makeModifiedPalette` handed back when it did (item MM10).
pub type ShiftPalette = (DataId, Vec<u32>, Option<DataId>);

/// One part's appearance after an ObjDesc lands: the (possibly swapped)
/// model, the texture retarget map by ORIGINAL texture id, and the shared
/// shift palette (base palette id + modified colours).
#[derive(Debug, Clone, Default)]
pub struct PartAppearance {
    /// `Some(new GfxObj)` when an AnimPartChange re-pointed this part.
    pub gfx: Option<DataId>,
    /// §3.7 `SetTextureMap`: original SurfaceTexture DID → replacement.
    pub texture_swaps: HashMap<u32, DataId>,
    /// §3.8: the ObjDesc base palette id and the one modified palette,
    /// shared across parts (`InitPals` allocates once per part-array). The third word (item
    /// MM10, `world/memory.md` §3.1 step 7 A·R454): `Some(did)` when `makeModifiedPalette`
    /// handed back the cached DB palette `did` itself (ONE subpalette at offset 0 covering 0x800
    /// colours) — a palette WITH a cache maintainer, so its combines go to the shared
    /// `texture_table`; `None` for a composed palette (no maintainer: every combine its own).
    pub shift_palette: Option<Arc<ShiftPalette>>,
}

/// §3.7 `CPartArray::DoObjDescChanges` in order — parts, textures, palettes
/// — producing one [`PartAppearance`] per part of an `num_parts`-part setup.
/// Out-of-range part indices fail that entry without stopping the loop
/// (retail's `SetPart`/`SetTextureMap` behave the same); `fetch_palette`
/// resolves Palette DIDs for the substitution pass. The §3.7 restore-
/// before-apply law is structural here: each call starts from defaults, so
/// overrides never stack across updates.
pub fn apply_obj_desc<F>(
    num_parts: usize,
    desc: &ObjDesc,
    mut fetch_palette: F,
) -> Result<Vec<PartAppearance>, ClothingError>
where
    F: FnMut(DataId) -> Option<Palette>,
{
    let mut parts = vec![PartAppearance::default(); num_parts];

    // 1. parts.
    for ap in &desc.ap_changes {
        if let Some(p) = parts.get_mut(ap.part_index as usize) {
            p.gfx = Some(ap.part_id);
        }
    }
    // 2. textures.
    for tm in &desc.tm_changes {
        if let Some(p) = parts.get_mut(tm.part_index as usize) {
            p.texture_swaps.insert(tm.old_tex.raw(), tm.new_tex);
        }
    }
    // 3. palettes: one modified palette, matched later by original palette
    // id at the surface (§3.8 — parts whose original palette differs are
    // untouched even if their textures were swapped).
    if let (Some(base_id), false) = (desc.palette_id, desc.subpalettes.is_empty()) {
        let base = fetch_palette(base_id).ok_or(ClothingError::MissingPalette(base_id.raw()))?;
        let colors = make_modified_palette(&base, &desc.subpalettes, &mut fetch_palette)?;
        // Item MM10: `makeModifiedPalette`'s DB-palette arm (`world/memory.md` §3.1 step 7).
        let db_palette = match desc.subpalettes.as_slice() {
            [only] if only.is_full_palette() => Some(only.sub_id),
            _ => None,
        };
        let shared = Arc::new((base_id, colors, db_palette));
        for p in &mut parts {
            p.shift_palette = Some(shared.clone());
        }
    }
    Ok(parts)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ac_dat::clothing::{AnimPartChange, Subpalette, TextureMapChange};

    fn palette(id: u32, fill: u32) -> Palette {
        Palette {
            id: DataId::new(id),
            colors: vec![fill; 0x800],
        }
    }

    /// §3.7: parts then textures then palettes; out-of-range indices skip
    /// without stopping; the one modified palette is shared by every part.
    #[test]
    fn application_order_and_sharing() {
        let mut desc = ObjDesc {
            palette_id: Some(DataId::new(0x0400_0010)),
            ..Default::default()
        };
        desc.add_anim_part_change(AnimPartChange {
            part_index: 1,
            part_id: DataId::new(0x0100_0042),
        });
        desc.add_anim_part_change(AnimPartChange {
            part_index: 99, // out of range: fails the entry, not the call
            part_id: DataId::new(0x0100_0043),
        });
        desc.add_texture_map_change(TextureMapChange {
            part_index: 0,
            old_tex: DataId::new(0x0500_0001),
            new_tex: DataId::new(0x0500_0002),
        });
        desc.add_subpalette(Subpalette {
            sub_id: DataId::new(0x0400_0020),
            offset: 8,
            num_colors: 8,
        });

        let fetch = |did: DataId| match did.raw() {
            0x0400_0010 => Some(palette(0x0400_0010, 0x1111_1111)),
            0x0400_0020 => Some(palette(0x0400_0020, 0x2222_2222)),
            _ => None,
        };
        let parts = apply_obj_desc(2, &desc, fetch).unwrap();
        assert_eq!(parts.len(), 2);
        assert_eq!(parts[0].gfx, None);
        assert_eq!(parts[1].gfx, Some(DataId::new(0x0100_0042)));
        assert_eq!(
            parts[0].texture_swaps.get(&0x0500_0001),
            Some(&DataId::new(0x0500_0002))
        );
        // One shared modified palette: base overlaid by the range.
        let sp0 = parts[0].shift_palette.as_ref().unwrap();
        let sp1 = parts[1].shift_palette.as_ref().unwrap();
        assert!(Arc::ptr_eq(sp0, sp1), "InitPals allocates once (§3.8)");
        assert_eq!(sp0.0, DataId::new(0x0400_0010));
        assert_eq!(sp0.1[7], 0x1111_1111);
        assert_eq!(sp0.1[8], 0x2222_2222);
        assert_eq!(sp0.1[16], 0x1111_1111);
    }

    /// No palette pass without a base palette or without subpalettes.
    #[test]
    fn palette_pass_gating() {
        let fetch = |_did: DataId| -> Option<Palette> { panic!("must not fetch") };
        let desc = ObjDesc::default();
        let parts = apply_obj_desc(1, &desc, fetch).unwrap();
        assert!(parts[0].shift_palette.is_none());

        let mut with_subs = ObjDesc::default();
        with_subs.add_subpalette(Subpalette {
            sub_id: DataId::new(0x0400_0020),
            offset: 0,
            num_colors: 8,
        });
        // subpalettes but no base palette id: nothing to overlay.
        let parts = apply_obj_desc(1, &with_subs, fetch).unwrap();
        assert!(parts[0].shift_palette.is_none());
    }
}

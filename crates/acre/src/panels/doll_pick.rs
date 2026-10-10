//! Picking a worn item OFF the 3D paperdoll — `ui/panels.md` §6.28 (A·R163).
//!
//! **It is not a 3D pick.** `gmPaperDollUI` never reaches `SmartBox::find_object`; the
//! doll's hit test is a flat 2D colour-keyed click map, and what it answers is an
//! `INVENTORY_LOC` mask, not a part index. Three steps:
//!
//! 1. [`ClickMap`] — UIASSET row `0x1000000C` → DID `0x06004D8B`, a 100 × 214
//!    RenderSurface built ONCE (`CreateClickMap` at `PostInit`), never scaled, sampled
//!    against the drag-mask element `0x100001D6`'s screen origin (§6.28.1);
//! 2. [`mask_for_color`] — the nine `RGBAColor_HitTest` keys, exact match, no early exit
//!    (§6.28.2);
//! 3. `ac_inventory::place::upper_inv_obj` — the top layer, or the player (§6.28.3).
//!
//! [`paperdoll_press`] is what `gmPaperDollUI::ListenToElementMessage` does with a
//! `0x1C` press on the drag mask (§6.28.4); the HUD's `Notice::Down` arm calls it and
//! applies the answer.

use ac_dat::didmapper::{MAP_UIASSET, UIASSET_PAPERDOLL_HIT_TEST};
use ac_dat::texture::{DecodedImage, RenderSurface};
use ac_dat::Container;
use ac_inventory::model::InventoryModel;
use ac_types::DataId;
use ac_ui::input;
use ac_ui::tree::UiManager;

use crate::panels::drop::DOLL_DRAG_MASK;

/// `RGBAColor::operator==`'s per-channel tolerance: `F_EPSILON` = 0.0002
/// (`world/portals.md` §8.1(b)).
pub const F_EPSILON: f32 = 0.0002;

/// `½` in the three dark keys: `0x80 / 255`.
const HALF: f32 = 128.0 / 255.0;

/// §6.28.2's nine `RGBAColor_HitTest` constants `(r, g, b, a)`, in ladder order, and the
/// `INVENTORY_LOC` mask each rung writes (the region's `CLOTHING_LOC` bit | its
/// `ARMOR_LOC` bit).
pub const HIT_TEST: [([f32; 4], u32); 9] = [
    ([0.0, 0.0, 1.0, 1.0], 0x0001),  // head — blue
    ([0.0, 1.0, 0.0, 1.0], 0x0202),  // chest — green
    ([1.0, 0.0, 0.0, 1.0], 0x0404),  // abdomen — red
    ([0.0, 1.0, 1.0, 1.0], 0x0808),  // upper arm — cyan
    ([1.0, 0.0, 1.0, 1.0], 0x1010),  // lower arm — magenta
    ([1.0, 1.0, 0.0, 1.0], 0x2040),  // upper leg — yellow
    ([0.0, 0.0, HALF, 1.0], 0x4080), // lower leg — navy
    ([0.0, HALF, 0.0, 1.0], 0x0020), // hand — dark green
    ([HALF, 0.0, 0.0, 1.0], 0x0100), // foot — maroon
];

/// §6.28.2's ladder: every rung runs and the LAST match wins — the nine keys are
/// mutually exclusive, but the ladder is not a first-match one. A colour matching none
/// (every black pixel) answers 0.
pub fn mask_for_color(c: [f32; 4]) -> u32 {
    let mut mask = 0;
    for (key, m) in HIT_TEST {
        if (0..4).all(|i| (c[i] - key[i]).abs() < F_EPSILON) {
            mask = m;
        }
    }
    mask
}

/// `gmPaperDollUI`'s offscreen click map (§6.28.1): never drawn, never scaled.
#[derive(Debug, Clone)]
pub struct ClickMap {
    pub width: u32,
    pub height: u32,
    rgba: Vec<u8>,
}

impl ClickMap {
    /// `CreateClickMap`: `GetDIDByEnum(0x1000000C, 7)` and the RenderSurface it names.
    /// `None` when the row or the record is absent — `GetPaperDollItemUnderMouse`
    /// then answers 0 for every press.
    pub fn load(portal: &mut Container<ac_dat::container::DatFile>) -> Option<ClickMap> {
        let did = ac_dat::didmapper::did_by_enum(portal, MAP_UIASSET, UIASSET_PAPERDOLL_HIT_TEST)?;
        let e = portal.lookup(DataId(did)).ok()??;
        let rs = RenderSurface::parse(&portal.read(&e).ok()?).ok()?;
        ClickMap::from_surface(&rs)
    }

    pub fn from_surface(rs: &RenderSurface) -> Option<ClickMap> {
        match rs.decode_rgba(None, false).ok()? {
            DecodedImage::Rgba {
                width,
                height,
                data,
            } => Some(ClickMap {
                width,
                height,
                rgba: data,
            }),
            _ => None,
        }
    }

    /// `SurfaceWindow::GetColorFromPoint`: a negative coordinate, or one at or past the
    /// width/height, is refused; otherwise the pixel through `RGBAColor::SetColor32`
    /// (each channel × 1/255). Alpha is 1.0: §6.28.8's UNKNOWN is only which opaque
    /// 32-bit format the device gives the surface, and the spec states that sampling
    /// the 24-bpp source's RGB directly gives the same nine answers.
    pub fn color_at(&self, x: i32, y: i32) -> Option<[f32; 4]> {
        if x < 0 || y < 0 || x as u32 >= self.width || y as u32 >= self.height {
            return None;
        }
        let i = ((y as u32 * self.width + x as u32) * 4) as usize;
        let px = self.rgba.get(i..i + 4)?;
        let c = |b: u8| f32::from(b) * (1.0 / 255.0);
        Some([c(px[0]), c(px[1]), c(px[2]), 1.0])
    }

    /// The `INVENTORY_LOC` mask at a click-map pixel — 0 for a refusal or a black pixel.
    pub fn mask_at(&self, x: i32, y: i32) -> u32 {
        self.color_at(x, y).map_or(0, mask_for_color)
    }
}

/// What the pick reads: the click map and the player's own inventory.
#[derive(Clone, Copy)]
pub struct DollPick<'a> {
    pub map: Option<&'a ClickMap>,
    pub model: &'a InventoryModel,
}

/// `gmPaperDollUI::GetPaperDollItemUnderMouse(x, y)` (§6.28.2): 0 when the drag mask or
/// the click map is absent; otherwise the window point minus the **drag mask's** screen
/// origin (not the viewport's), the colour ladder, and `GetUpperInvObj`.
pub fn doll_item_under(mgr: &UiManager, pick: &DollPick<'_>, at: (i32, i32)) -> u32 {
    let (Some(mask_el), Some(map)) = (mgr.get_element(DOLL_DRAG_MASK), pick.map) else {
        return 0;
    };
    let r = mgr.abs_rect(mask_el);
    let mask = map.mask_at(at.0 - r.x, at.1 - r.y);
    ac_inventory::place::upper_inv_obj(pick.model, mask)
}

/// What a press on the doll figure does (§6.28.4's table).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DollPress {
    /// Not the drag mask, not action 7/8, or the pick answered 0 (a black pixel).
    Nothing,
    /// Action 7 with a target mode live: `ExecuteTargetModeForItem(GetPlayerID(), mode)`
    /// — the pick must still have hit a region.
    CompleteTargetMode(u32),
    /// Action 7: `ACCWeenieObject::SetSelectedObject(item, 0)`.
    Select(u32),
    /// Action 8: `SetSelectedObject(item, 0)` then `ClientUISystem::ExamineObject(item)`.
    SelectAndExamine(u32),
}

/// `gmPaperDollUI::ListenToElementMessage`'s `0x1C` rungs (§6.28.4): the press, not the
/// release, on element `0x100001D6`, with raw action 7 `SelectLeft` or 8 `SelectRight`.
/// `at` is the input manager's CURRENT cursor, which is what the `0x1C` rung samples.
pub fn paperdoll_press(
    mgr: &UiManager,
    element: usize,
    action: u32,
    at: (i32, i32),
    pick: &DollPick<'_>,
    target_mode_live: bool,
) -> DollPress {
    if mgr.elements.get(element).map(|e| e.desc.element_id) != Some(DOLL_DRAG_MASK) {
        return DollPress::Nothing;
    }
    if action != input::SELECT_LEFT && action != input::SELECT_RIGHT {
        return DollPress::Nothing;
    }
    let item = doll_item_under(mgr, pick, at);
    if item == 0 {
        return DollPress::Nothing;
    }
    match action {
        input::SELECT_LEFT if target_mode_live => {
            DollPress::CompleteTargetMode(pick.model.player())
        }
        input::SELECT_LEFT => DollPress::Select(item),
        _ => DollPress::SelectAndExamine(item),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// §6.28.2's nine keys each answer their own mask, black answers 0, and the nine
    /// masks union to exactly `0x7FFF` — the whole wear band but the cloak.
    #[test]
    fn the_nine_keys_answer_their_masks_and_union_to_0x7fff() {
        let mut union = 0;
        for (key, m) in HIT_TEST {
            assert_eq!(mask_for_color(key), m, "{key:?}");
            union |= m;
        }
        assert_eq!(union, 0x7FFF);
        assert_eq!(
            0x0800_7FFF & !union,
            0x0800_0000,
            "WEAR_BAND minus the union is CLOAK_LOC"
        );
        assert_eq!(mask_for_color([0.0, 0.0, 0.0, 1.0]), 0, "black");
        // A byte off a key is not a key.
        assert_eq!(mask_for_color([0.0, 0.0, 254.0 / 255.0, 1.0]), 0);
    }

    /// `GetColorFromPoint` refuses a negative point or one at or past the size.
    #[test]
    fn the_map_refuses_out_of_bounds() {
        let map = ClickMap {
            width: 2,
            height: 1,
            rgba: vec![0, 0, 255, 255, 128, 0, 0, 255],
        };
        assert_eq!(map.mask_at(0, 0), 0x0001);
        assert_eq!(map.mask_at(1, 0), 0x0100);
        for (x, y) in [(-1, 0), (0, -1), (2, 0), (0, 1)] {
            assert_eq!(map.mask_at(x, y), 0, "({x}, {y})");
        }
    }
}

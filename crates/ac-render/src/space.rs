//! The render path's coordinate space — `render/camera.md` §3.13 (A·R115).
//!
//! *There is no global coordinate anywhere in the retail client.* Every stage
//! of the render path holds a `Position`: an `objcell_id` plus a frame whose
//! origin is measured from **that cell's landblock origin**. The view matrix's
//! translation is `−G·o` with `o` the viewer's block-local origin, and every
//! drawn thing's offset is
//!
//! > `off = (obj_block − viewer_block)·192 + obj_frame_origin`
//!
//! formed in that order: the block delta as an exact integer subtract on
//! `block·8` cell indices lifted once and scaled once by 24, then ONE f32 add
//! per component against the object's own block-local origin (§3.13.2). The
//! absolute coordinate is never formed, never stored and never rounded — and
//! §3.13.2 point 5 says why the algebraically identical
//! "absolute-then-subtract" is not the same number: its intermediate rounds at
//! the world's magnitude, 3.9 mm at Holtburg.
//!
//! This module is where the client says that once. [`block_delta`] is the block
//! term ([`ac_types::position::get_block_offset`], the mechanism the spec
//! names); [`object_offset`] is the whole of `off`. The statics shader, the
//! terrain shader and the portal stamps consume the same delta per block, per
//! frame, from a table the renderer rebuilds against `Render::viewer_pos`'s
//! cell every frame — not on a cell change (§3.13.5, §3.13.7 point 3).

use ac_types::position::get_block_offset;

/// `LandDefs::block_length` — 192 m, 8 squares of 24.
pub const BLOCK_LENGTH: f32 = 192.0;

/// §3.13.1: *"Nothing in the pipeline ever sees a number larger than the draw
/// distance plus 192."* The largest shipped `Render.LandscapeDrawDistance`
/// choice is 25 landblocks (`world/cells.md` §3.8), so this is the loosest
/// bound the spec's sentence allows; a coordinate past it is an absolute that
/// leaked onto the render path, and [`check_render_coord`] refuses it in a
/// debug build.
pub const MAX_RENDER_COORD: f32 = (25.0 + 1.0) * BLOCK_LENGTH;

/// `LandDefs::get_block_offset(viewer, obj)` as the render path uses it
/// (§3.13.2 point 3, the sense pinned at the call site: the viewer's cell
/// first, the object's second): the offset of `cell`'s landblock origin from
/// `viewer_cell`'s. Exactly `k·192` per axis, zero within one landblock.
pub fn block_delta(viewer_cell: u32, cell: u32) -> [f32; 3] {
    get_block_offset(viewer_cell, cell).to_array()
}

/// §3.13.2's `off`: the block delta, then one add per component against the
/// object's block-local origin — `frameContext.object_offset`, the translation
/// row of `ModelToWorld` (`pipeline.md` §3.2).
pub fn object_offset(viewer_cell: u32, cell: u32, origin: [f32; 3]) -> [f32; 3] {
    let d = block_delta(viewer_cell, cell);
    let off = [d[0] + origin[0], d[1] + origin[1], d[2] + origin[2]];
    check_render_coord(off);
    off
}

/// **A frame taken into another landblock's space** — [`object_offset`] on the
/// origin, the rotation untouched, because §3.13.2's `off` is a translation and
/// a landblock is not rotated relative to its neighbour.
///
/// This is the statement every POSE writer owes (item BD-A). A device slot's
/// model matrix is block-local to the block that slot was uploaded in
/// (`ac_render::statics::DrawItem::block`, which the per-frame delta table then
/// converts against the viewer); an object's live `Position`, however, is
/// block-local to the cell it now stands in. The two are the same number only
/// while the object has not crossed a landblock, so a writer that hands the
/// live frame straight to the device draws the object exactly `k·192` m from
/// its body the moment it does.
///
/// Measured, before this existed (`cargo xtask bd-probe`): a tracked creature
/// walking north out of `0xA9B3` into `0xA9B4` was posed **192.000 m** away by
/// `App::pose_doors`' per-frame motion write, and stayed there until the next
/// 250 ms rebuild rebased her. Every other pose path — the player's body, the
/// movers', an emitter's owner pose — open-coded this same rebase correctly;
/// that one forgot it. Hence one function, named, with the contract in its
/// doc: `pose_block` is the block the DEVICE holds the slot in, `cell` the cell
/// `frame` is measured in.
pub fn frame_in_block(
    pose_block: u32,
    cell: u32,
    frame: &ac_dat::setup::Frame,
) -> ac_dat::setup::Frame {
    ac_dat::setup::Frame {
        origin: object_offset(pose_block, cell, frame.origin),
        quat: frame.quat,
    }
}

/// The magnitude invariant, in a debug build: no coordinate handed to a view
/// matrix, a model matrix or a vertex/uniform buffer may exceed
/// [`MAX_RENDER_COORD`]. A release build pays nothing.
#[inline]
pub fn check_render_coord(v: [f32; 3]) {
    debug_assert!(
        v.iter().all(|c| c.abs() <= MAX_RENDER_COORD),
        "render-path coordinate {v:?} exceeds ±{MAX_RENDER_COORD} m: an absolute world \
         coordinate reached the draw (camera.md §3.13)"
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    /// §3.13.2 point 1: a delta of `k` blocks is exactly `k·192`, to the bit,
    /// across the whole grid — and the same landblock is NO offset.
    #[test]
    fn the_block_delta_is_exact_and_zero_within_a_block() {
        assert_eq!(block_delta(0xA9B4_0001, 0xA9B4_0040), [0.0; 3]);
        assert_eq!(block_delta(0xA9B4_0001, 0xA9B4_0164), [0.0; 3]);
        assert_eq!(block_delta(0xA9B4_0001, 0xAAB4_0001), [192.0, 0.0, 0.0]);
        assert_eq!(block_delta(0xA9B4_0001, 0xA9B3_0001), [0.0, -192.0, 0.0]);
        assert_eq!(
            block_delta(0x0000_0001, 0xFEFE_0001),
            [254.0 * 192.0, 254.0 * 192.0, 0.0]
        );
        // Every k in the grid is an exact multiple: f32 holds 254·192 = 48,768
        // exactly, and every smaller multiple of 192 too.
        for k in 0..=254u32 {
            let want = k as f32 * 192.0;
            assert_eq!(block_delta(0x0000_0001, (k << 24) | 1)[0], want);
            assert_eq!(block_delta(0x0000_0001, (k << 16) | 1)[1], want);
        }
    }

    /// §3.13.2 point 4: `off` is the delta plus the block-local origin, and
    /// the arithmetic is one add — so an origin of exactly 0 gives the delta
    /// back to the bit, and an origin in `[0, 192)` never rounds at the world's
    /// magnitude.
    #[test]
    fn the_offset_is_delta_then_add() {
        assert_eq!(
            object_offset(0xA9B4_0001, 0xAAB4_0001, [0.0; 3]),
            [192.0, 0.0, 0.0]
        );
        let o = [100.123_45f32, 50.5, 94.005];
        assert_eq!(object_offset(0xA9B4_0001, 0xA9B4_0022, o), o);
        assert_eq!(
            object_offset(0xA9B4_0001, 0xAAB4_0001, o),
            [192.0 + o[0], o[1], o[2]]
        );
    }

    /// Item BD-A: a frame rebased into the block a device slot is held in is
    /// the same POINT — so rebasing and then measuring from the viewer gives
    /// the live cell's answer back, whichever block the slot was uploaded in.
    /// That identity is the whole contract, and the 192 m defect was its
    /// violation.
    #[test]
    fn a_rebased_frame_is_the_same_world_point() {
        let live_cell = 0xA9B4_0021;
        let upload = 0xA9B3_0028;
        let viewer = 0xA9B3_0027;
        let f = ac_dat::setup::Frame {
            origin: [108.0, 4.0, 104.0],
            quat: [1.0, 0.0, 0.0, 0.0],
        };
        // Measured from the viewer through the LIVE cell...
        let direct = object_offset(viewer, live_cell, f.origin);
        // ...and through the UPLOAD block after the rebase: the same point.
        let rebased = frame_in_block(upload, live_cell, &f);
        assert_eq!(object_offset(viewer, upload, rebased.origin), direct);
        // The rotation is carried untouched, and a rebase within one block is
        // the identity.
        assert_eq!(rebased.quat, f.quat);
        assert_eq!(frame_in_block(live_cell, live_cell, &f).origin, f.origin);
    }
}

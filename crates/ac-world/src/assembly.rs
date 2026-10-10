//! Setup part assembly and the exact placement transform
//! (`specs/world/objects.md` §3.6–§3.7).
//!
//! A Setup is drawn part by part; each part's pose is its placement `AFrame`
//! composed with the object's own frame and scale via `Frame::combine`. The
//! resting pose uses placement key **0**, present in every retail Setup.

use ac_dat::setup::{Frame, SetupModel};
use ac_types::DataId;
use thiserror::Error;

#[derive(Debug, Error)]
pub enum AssembleError {
    /// §3.6: key 0 is the resting pose and exists in every retail record; a
    /// record without it has no static pose to assemble.
    #[error("no placement key 0")]
    MissingPlacementZero,
}

/// One part of an assembled Setup: the GfxObj to draw and its placement frame
/// in the object's local space (§3.6).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PartPlacement {
    pub gfx: DataId,
    pub frame: Frame,
}

/// A Setup reduced to its resting pose: per part, GfxObj DID + placement-0
/// AFrame. In object-local space (identity object frame, unit scale) a part's
/// transform is exactly this AFrame (§3.6).
#[derive(Debug, Clone, PartialEq)]
pub struct SetupAssembly {
    pub id: DataId,
    pub parts: Vec<PartPlacement>,
}

/// The placement key a freshly built part array holds — `CPartArray::CreateSetup`
/// / `CreateMesh` / `InitObjectEnd` all call `SetPlacementFrame(0x65)`
/// (`world/objects.md` §3.6.1, §3.9.1). **It is the key every DAT static draws
/// at** (A·R158: LBI objects, scenery, cell statics, buildings — nothing on those
/// paths re-poses), the fallback pose of a `MOVEMENT`-arm create under its
/// animation (`inventory.md` §3.9), and the pose the examine box is MEASURED in
/// before `CreatureMode::AddObject` switches the avatar alone to key 0. 2,295 of
/// the 5,935 retail setups pose differently at the two keys.
pub const PLACEMENT_MEASURE: u32 = 0x65;

/// Assemble the resting pose from placement key 0 (§3.6). The placement's
/// frame count structurally equals the part count (setup.md §3.4).
pub fn assemble(s: &SetupModel) -> Result<SetupAssembly, AssembleError> {
    assemble_at(s, 0)
}

/// Assemble at an arbitrary placement key, with retail's own fallback:
/// `CPartArray::SetPlacementFrame` looks the key up and, **when it is absent,
/// falls back to key 0** (`world/objects.md` §3.9.1). Every retail setup carries
/// key 0, so the fallback always resolves.
pub fn assemble_at(s: &SetupModel, key: u32) -> Result<SetupAssembly, AssembleError> {
    let placement = s
        .placement_frames
        .iter()
        .find(|p| p.key == key)
        .or_else(|| s.placement_frames.iter().find(|p| p.key == 0))
        .ok_or(AssembleError::MissingPlacementZero)?;
    Ok(SetupAssembly {
        id: s.id,
        parts: s
            .parts
            .iter()
            .zip(&placement.frames)
            .map(|(&gfx, &frame)| PartPlacement { gfx, frame })
            .collect(),
    })
}

/// §3.7: the Hamilton product `a · b` on (w, x, y, z) quaternions.
pub fn quat_mul(a: [f32; 4], b: [f32; 4]) -> [f32; 4] {
    let [aw, ax, ay, az] = a;
    let [bw, bx, by, bz] = b;
    [
        aw * bw - ax * bx - ay * by - az * bz,
        aw * bx + ax * bw + ay * bz - az * by,
        aw * by - ax * bz + ay * bw + az * bx,
        aw * bz + ax * by - ay * bx + az * bw,
    ]
}

/// §3.7: the rotation matrix `Frame::cache` builds from a unit quaternion
/// (`m_fl2gv`, applied as `v' = R·v`, right-handed, column vector).
pub fn rotation_matrix(q: [f32; 4]) -> [[f32; 3]; 3] {
    let [w, x, y, z] = q;
    [
        [
            1.0 - 2.0 * (y * y + z * z),
            2.0 * (x * y - w * z),
            2.0 * (x * z + w * y),
        ],
        [
            2.0 * (x * y + w * z),
            1.0 - 2.0 * (x * x + z * z),
            2.0 * (y * z - w * x),
        ],
        [
            2.0 * (x * z - w * y),
            2.0 * (y * z + w * x),
            1.0 - 2.0 * (x * x + y * y),
        ],
    ]
}

/// Rotate `v` by the unit quaternion `q` through `R(q)` (§3.7).
pub fn rotate(q: [f32; 4], v: [f32; 3]) -> [f32; 3] {
    let r = rotation_matrix(q);
    [
        r[0][0] * v[0] + r[0][1] * v[1] + r[0][2] * v[2],
        r[1][0] * v[0] + r[1][1] * v[1] + r[1][2] * v[2],
        r[2][0] * v[0] + r[2][1] * v[1] + r[2][2] * v[2],
    ]
}

/// §3.7: `Frame::combine` (scale overload) —
/// `origin = R(Oq) · (s ⊙ Ao) + Oo`, `quat = Oq · Aq`.
pub fn combine(object: &Frame, part: &Frame, scale: [f32; 3]) -> Frame {
    let scaled = [
        scale[0] * part.origin[0],
        scale[1] * part.origin[1],
        scale[2] * part.origin[2],
    ];
    let rotated = rotate(object.quat, scaled);
    Frame {
        origin: [
            rotated[0] + object.origin[0],
            rotated[1] + object.origin[1],
            rotated[2] + object.origin[2],
        ],
        quat: quat_mul(object.quat, part.quat),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const UNIT: [f32; 3] = [1.0, 1.0, 1.0];

    fn close(a: [f32; 3], b: [f32; 3]) -> bool {
        a.iter().zip(b).all(|(x, y)| (x - y).abs() < 1e-6)
    }

    /// §3.6: with an identity object frame and unit scale, a part's transform
    /// is exactly its placement AFrame.
    #[test]
    fn identity_object_frame_is_placement() {
        let part = Frame {
            origin: [1.0, 2.0, 3.0],
            quat: [0.5, 0.5, 0.5, 0.5],
        };
        let out = combine(&Frame::IDENTITY, &part, UNIT);
        assert_eq!(out, part);
    }

    /// A 90° rotation about +Z (w = cos 45°, z = sin 45°) maps +X to +Y under
    /// the right-handed `R(q)`.
    #[test]
    fn rotation_matrix_convention() {
        let s = std::f32::consts::FRAC_1_SQRT_2;
        let v = rotate([s, 0.0, 0.0, s], [1.0, 0.0, 0.0]);
        assert!(close(v, [0.0, 1.0, 0.0]), "{v:?}");
    }

    /// Composition order: the object rotation applies to the (scaled) part
    /// origin, then the object origin translates.
    #[test]
    fn combine_composes_in_order() {
        let s = std::f32::consts::FRAC_1_SQRT_2;
        let object = Frame {
            origin: [10.0, 0.0, 0.0],
            quat: [s, 0.0, 0.0, s], // 90° about +Z
        };
        let part = Frame {
            origin: [2.0, 0.0, 0.0],
            quat: [1.0, 0.0, 0.0, 0.0],
        };
        let out = combine(&object, &part, [2.0, 1.0, 1.0]);
        // scale ⊙ origin = (4,0,0); rotated → (0,4,0); translated → (10,4,0).
        assert!(close(out.origin, [10.0, 4.0, 0.0]), "{:?}", out.origin);
        assert!(
            out.quat
                .iter()
                .zip([s, 0.0, 0.0, s])
                .all(|(a, b)| (a - b).abs() < 1e-6),
            "{:?}",
            out.quat
        );
    }

    /// Hamilton product sanity: i · j = k in (w, x, y, z) layout.
    #[test]
    fn hamilton_ij_is_k() {
        let k = quat_mul([0.0, 1.0, 0.0, 0.0], [0.0, 0.0, 1.0, 0.0]);
        assert_eq!(k, [0.0, 0.0, 0.0, 1.0]);
    }

    #[test]
    fn missing_placement_zero_errors() {
        use ac_dat::gfxobj::Sphere;
        use ac_dat::setup::Placement;
        let zero_sphere = Sphere {
            center: [0.0; 3],
            radius: 0.0,
        };
        let s = SetupModel {
            id: DataId::new(0x0200_0001),
            flags: 0,
            parts: vec![DataId::new(0x0100_0001)],
            parent_index: None,
            default_scale: None,
            holding_locations: vec![],
            connection_points: vec![],
            placement_frames: vec![Placement {
                key: 5,
                frames: vec![Frame::IDENTITY],
            }],
            cylspheres: vec![],
            spheres: vec![],
            height: 0.0,
            radius: 0.0,
            step_up_height: 0.0,
            step_down_height: 0.0,
            sorting_sphere: zero_sphere,
            selection_sphere: zero_sphere,
            lights: vec![],
            default_anim: None,
            default_script: None,
            default_mtable: None,
            default_stable: None,
            default_phstable: None,
        };
        assert!(matches!(
            assemble(&s),
            Err(AssembleError::MissingPlacementZero)
        ));
    }
}

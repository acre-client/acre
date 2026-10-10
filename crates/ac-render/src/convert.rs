//! The single AC-world → device convention boundary (`specs/render/pipeline.md`).
//!
//! AC world space is X-east, Y-north, Z-up, **right-handed** (cells.md §3.1);
//! the device wants a Y-up **left-handed** view space. Retail bridges the two
//! with exactly one trick — swapping the Y and Z axes — baked consistently
//! into its world and view matrices (pipeline.md §1/§3.2/§3.3). wgpu's clip
//! space is identical to D3D9's here (X-right/Y-up NDC, z ∈ [0,1], §4), so
//! this module reproduces retail's matrices in glam's column-vector form:
//! model matrices stay AC-native, the view matrix carries the one Y↔Z swap,
//! and the projection is a left-handed zero-to-one perspective
//! (`glam::Mat4::perspective_lh`, the spec's named equivalent of
//! `D3DXMatrixPerspectiveFovLH`).
//!
//! Nothing else in the client converts coordinates. If a Y↔Z swap appears
//! anywhere outside this file, it is a bug (§4: swapping in one matrix but
//! not the other mirrors the world).
//!
//! The tests transcribe the spec's exact row-vector D3D matrix tables
//! (§3.2–§3.4) and assert this module's clean form reproduces their product,
//! mirroring the spec's own §6 oracle checks.

use ac_dat::setup::Frame;
use glam::{Mat4, Quat, Vec3};

/// §3.4: retail hard-pins the near plane; `zfar` and FOV are runtime values.
pub const ZNEAR: f32 = 0.1;

/// The frame's quaternion as glam (glam is (x, y, z, w); Frame stores
/// (w, x, y, z), setup.md §3.3).
fn quat(f: &Frame) -> Quat {
    Quat::from_xyzw(f.quat[1], f.quat[2], f.quat[3], f.quat[0])
}

/// §1/§3.2–§3.3: the one Y↔Z axis swap bridging AC's Z-up right-handed world
/// and the device's Y-up left-handed view basis. A reflection (det −1),
/// its own inverse.
pub fn swap_yz() -> Mat4 {
    Mat4::from_cols_array(&[
        1.0, 0.0, 0.0, 0.0, //
        0.0, 0.0, 1.0, 0.0, //
        0.0, 1.0, 0.0, 0.0, //
        0.0, 0.0, 0.0, 1.0,
    ])
}

/// §3.2: ModelToWorld in **AC-native** axes — `world = R(q)·(s ⊙ model) + off`.
///
/// **The frame is BLOCK-LOCAL** (`render/camera.md` §3.13): its origin is
/// measured from the object's own landblock origin, and `off` — the block
/// delta to the viewer's landblock, added to that origin — is formed by the
/// renderer per frame ([`crate::space::object_offset`], the statics shader).
/// No caller hands this an absolute; the space this matrix's translation is
/// in is the space the view matrix's translation is in, the viewer's block.
/// The retail matrix is exactly this with the device Y↔Z swap applied; here
/// the swap lives once in [`view_from_world`] instead, which §6's
/// chain-equivalence check proves is the same product.
pub fn model_to_world_ac(world: &Frame, scale: [f32; 3]) -> Mat4 {
    Mat4::from_translation(Vec3::from(world.origin))
        * Mat4::from_quat(quat(world))
        * Mat4::from_scale(Vec3::from(scale))
}

/// One point of a model, taken into AC world space through the same
/// scale-then-rotate-then-translate [`model_to_world_ac`] builds — the scalar
/// form, for a caller that wants a point and not a matrix.
///
/// `world/envcell.md` §3.13.2.1(a)'s anchor is exactly this applied to the
/// GfxObj's `sort_center`: `p.frame.m_fl2gv · (gfxobj_scale ⊙ sort_center) +
/// p.frame.m_fOrigin`.
pub fn model_point_to_world_ac(world: &Frame, scale: [f32; 3], p: [f32; 3]) -> [f32; 3] {
    let local = Vec3::new(p[0] * scale[0], p[1] * scale[1], p[2] * scale[2]);
    (Vec3::from(world.origin) + quat(world) * local).to_array()
}

/// §3.3: WorldToView from the viewer Frame — take the point into viewer-local
/// AC coordinates (`m_fl2gv` is global→local, §3.1: `local = R(q)ᵀ·(p − o)`),
/// then the single Y↔Z swap lands it in the device's Y-up left-handed view
/// space (X right, Y up, Z forward/into-screen).
///
/// `viewer` is `Render::viewer_pos.frame`, **block-local**: `o` is the eye's
/// origin measured from the viewer's own landblock (`camera.md` §3.13.1 item
/// 13 — `update_viewpoint(Position&)` copies the frame and calls no
/// conversion). Everything this matrix is applied to is in the same space.
pub fn view_from_world(viewer: &Frame) -> Mat4 {
    swap_yz()
        * Mat4::from_quat(quat(viewer).conjugate())
        * Mat4::from_translation(-Vec3::from(viewer.origin))
}

/// §3.4: ViewToClip — the left-handed `[0,1]`-depth perspective
/// (`D3DXMatrixPerspectiveFovLH`). `fov_y` is **vertical**, radians,
/// `0 < fov_y < π`; `aspect` = viewport w/h (square pixels, §3.4); znear is
/// pinned at [`ZNEAR`]; `zfar` is the runtime view distance.
pub fn view_to_clip(fov_y: f32, aspect: f32, zfar: f32) -> Mat4 {
    view_to_clip_near(fov_y, aspect, ZNEAR, zfar)
}

/// `D3DXMatrixPerspectiveFovLH(fovY, aspect, zn, zf)` with the near plane a
/// parameter — `Render::set_vdst` moves it (`world/portalspace.md` §1.2.4:
/// `0.1` while its argument `d >= 0.4`, `0.25·d` below), so the portal-space
/// fade cannot go through the pinned [`ZNEAR`] above.
pub fn view_to_clip_near(fov_y: f32, aspect: f32, znear: f32, zfar: f32) -> Mat4 {
    Mat4::perspective_lh(fov_y, aspect, znear, zfar)
}

/// The frame's rotation alone, as a matrix — for transforming *normals* of a
/// placed thing into world orientation. Deliberately ignores scale: retail's
/// static normals are stored per-vertex (objects.md §3.3) and the placeholder
/// shading that consumes them predates any specced lighting model, so the
/// principled choice for a rigid placement is rotation-only (a non-uniform
/// scale's inverse-transpose correction belongs to the future lighting item).
pub fn model_rotation(world: &Frame) -> Mat4 {
    Mat4::from_quat(quat(world))
}

/// The full model→clip matrix for one drawn thing.
pub fn model_view_projection(
    world: &Frame,
    scale: [f32; 3],
    viewer: &Frame,
    fov_y: f32,
    aspect: f32,
    zfar: f32,
) -> Mat4 {
    view_to_clip(fov_y, aspect, zfar) * view_from_world(viewer) * model_to_world_ac(world, scale)
}

/// The six world-space clip planes of a view-projection, each `(n, d)` packed as
/// a `Vec4` with `n·p + d >= 0` **inside** — the rows of the transposed matrix
/// combined the usual way, then normalised so `n·p + d` is a signed distance.
///
/// Its consumer is `render/pipeline.md` §3.9.3's **view-cone reject**, as far as
/// this client can honestly state it: `Render::viewconeCheck`'s own cone math is
/// an acknowledged UNKNOWN in §5 of that spec, so what is reproduced is the
/// property §3.9.3 *asserts* — a mesh the reject refuses is never tested, so
/// "off-screen and behind-the-camera geometry cannot be picked", which is also
/// "what keeps §3.9.5's unbounded ray honest".
///
/// The near plane is the load-bearing one and it is specced outright (§3.3's
/// world-space near-clip plane, normal = camera forward, `d = −(o·Yaxis) − znear`
/// — the same plane this extraction produces). Without it a mesh **behind the
/// camera** answers a NEGATIVE `t`, because §3.9.5's sphere test has no
/// in-front-of-origin test, and therefore wins every depth compare. The other
/// five planes cost nothing in behaviour — the ray lies inside the frustum, so it
/// cannot reach a sphere lying wholly outside it — and they are what makes a
/// per-pixel pick cheap. [STATED — `render/pipeline.md` §3.9.9 (A·R63)]
pub fn frustum_planes(vp: Mat4) -> [glam::Vec4; 6] {
    let r = vp.transpose();
    let (x, y, z, w) = (r.x_axis, r.y_axis, r.z_axis, r.w_axis);
    // left, right, bottom, top from `w ± axis`; near is `z` alone (device depth
    // is [0,1], §3.4, so the near plane is `z >= 0`); far is `w − z`.
    [w + x, w - x, w + y, w - y, z, w - z].map(|p| {
        let n = p.truncate().length();
        if n > 0.0 {
            p / n
        } else {
            p
        }
    })
}

/// **A portal view's plane set** — `render/pipeline.md` §3.9.10: each vertex of
/// the screen-space view polygon is unprojected through the D3D matrices to a
/// direction from the eye (`u = (2·sx/W − 1)/P._11`, `v = −(2·sy/H − 1)/P._22`,
/// `dir = (u, v, 1) · inverse(V)` — here the same frustum taken through the
/// inverse of the view-projection at the near and far depths), plane *i* is
/// `N = cross(dir[i+1], dir[i])`, normalised when `max(|N|) ≥ F_EPSILON` and
/// left as it is otherwise, `d = −N·viewpoint`; the **near plane** comes first
/// — normal the viewer's forward, `d = −(o·N) − znear` (§3.9.9). Every plane is
/// oriented to hold the polygon's own centre ray, which is the sense
/// `viewconeCheck` reads (`v < −r` ⇒ OUTSIDE).
///
/// `poly` is in viewport pixels, x right / y down, over a `w × h` viewport;
/// `world_to_clip` and `viewpoint` are in the viewer's block space.
pub fn region_planes(
    poly: &[[f32; 2]],
    w: f32,
    h: f32,
    world_to_clip: Mat4,
    viewpoint: Vec3,
) -> Vec<glam::Vec4> {
    const F_EPSILON: f32 = 0.0002;
    let inv = world_to_clip.inverse();
    let dir_of = |sx: f32, sy: f32| -> Vec3 {
        let x = 2.0 * sx / w - 1.0;
        let y = 1.0 - 2.0 * sy / h;
        let near = inv.project_point3(Vec3::new(x, y, 0.0));
        let far = inv.project_point3(Vec3::new(x, y, 1.0));
        far - near
    };
    let dirs: Vec<Vec3> = poly.iter().map(|p| dir_of(p[0], p[1])).collect();
    if dirs.len() < 3 {
        return Vec::new();
    }
    let centre: Vec3 = dirs.iter().copied().sum::<Vec3>() / dirs.len() as f32;
    let forward = dir_of(w * 0.5, h * 0.5).normalize_or_zero();
    let mut out = Vec::with_capacity(dirs.len() + 1);
    out.push(glam::Vec4::new(
        forward.x,
        forward.y,
        forward.z,
        -viewpoint.dot(forward) - ZNEAR,
    ));
    for i in 0..dirs.len() {
        let a = dirs[i];
        let b = dirs[(i + 1) % dirs.len()];
        let mut n = b.cross(a);
        if n.abs().max_element() >= F_EPSILON {
            n = n.normalize();
        }
        if n.dot(centre) < 0.0 {
            n = -n;
        }
        out.push(glam::Vec4::new(n.x, n.y, n.z, -n.dot(viewpoint)));
    }
    out
}

/// `Render::viewconeCheck` (`render/pipeline.md` §3.9.9) over one view's
/// plane set: `false` when any plane puts the whole sphere outside (`v < −r`),
/// `true` for a straddle or a clear — the whole mesh is then drawn.
pub fn view_accepts(planes: &[glam::Vec4], centre: Vec3, radius: f32) -> bool {
    planes
        .iter()
        .all(|p| p.truncate().dot(centre) + p.w >= -radius)
}

/// `Render::viewconeCheck`'s three answers (`render/pipeline.md` §3.9.9):
/// `OUTSIDE` 0, `PARTIALLY_INSIDE` 1, `ENTIRELY_INSIDE` 2.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ViewCone {
    Outside,
    PartiallyInside,
    EntirelyInside,
}

/// `Render::viewconeCheck(sphere)` in full (`render/pipeline.md` §3.9.9) — the
/// textbook sphere-vs-plane walk with the sphere's own radius as the slack:
/// per plane `v = N·c + d`; `v < −r` on any one plane returns `OUTSIDE` at
/// once (strict, no epsilon); `v <= r` marks a straddle (a tie straddles);
/// the return is `PARTIALLY_INSIDE` if anything straddled and
/// `ENTIRELY_INSIDE` otherwise. `centre` is the sphere's centre in the
/// viewer's LANDBLOCK frame (world axes) and both it and `radius` already
/// carry `Render::object_scale`.
pub fn viewcone_check(planes: &[glam::Vec4], centre: Vec3, radius: f32) -> ViewCone {
    let mut straddles = false;
    for p in planes {
        let v = p.truncate().dot(centre) + p.w;
        if v < -radius {
            return ViewCone::Outside;
        }
        if v <= radius {
            straddles = true;
        }
    }
    if straddles {
        ViewCone::PartiallyInside
    } else {
        ViewCone::EntirelyInside
    }
}

/// **The default view's plane set** — what `Render::set_default_view` →
/// `copy_view(window, NULL, 0)` → `set_view` publishes (`render/pipeline.md`
/// §3.9.10, the NULL arm; `ui/panels.md` §6.9.6 step 4, A·R172): five planes,
/// the near plane first, then the four viewport edges.
///
/// * The **near plane** is `Render::viewer_world_space.CY` (§3.9.9): `N` = the
///   viewer frame's FORWARD row (`Yaxis`), `d = −(viewpoint · N) − znear`,
///   `znear` = [`ZNEAR`]. There is no far plane.
/// * The NULL arm writes the four screen corners **(0, H), (W, H), (W, 0),
///   (0, 0)** plus a wrap-around copy of the first, from the render device's
///   own width and height; each is unprojected through the D3D matrices
///   (`ScreenToViewTransform`: pixel EDGES to NDC ∓1 — no half-pixel, the
///   ray's is the skewed one), and plane *i* is `N = cross(dir[i+1], dir[i])`,
///   normalised when `max(|N|) ≥ F_EPSILON` and left as it is otherwise,
///   `d = −N·viewpoint`. The operand order is retail's; nothing re-orients a
///   plane (the test module pins that each side plane holds the centre ray).
///
/// `viewpoint` and the returned planes are in the viewer's block space, the
/// space `world_to_clip` maps.
pub fn default_view_planes(
    viewer_forward: Vec3,
    viewpoint: Vec3,
    w: f32,
    h: f32,
    world_to_clip: Mat4,
) -> [glam::Vec4; 5] {
    const F_EPSILON: f32 = 0.0002;
    let inv = world_to_clip.inverse();
    let dir_of = |sx: f32, sy: f32| -> Vec3 {
        let x = 2.0 * sx / w - 1.0;
        let y = 1.0 - 2.0 * sy / h;
        let near = inv.project_point3(Vec3::new(x, y, 0.0));
        let far = inv.project_point3(Vec3::new(x, y, 1.0));
        far - near
    };
    let corners = [[0.0, h], [w, h], [w, 0.0], [0.0, 0.0], [0.0, h]];
    let dirs: Vec<Vec3> = corners.iter().map(|c| dir_of(c[0], c[1])).collect();
    let near = glam::Vec4::new(
        viewer_forward.x,
        viewer_forward.y,
        viewer_forward.z,
        -viewpoint.dot(viewer_forward) - ZNEAR,
    );
    let side = |i: usize| {
        let mut n = dirs[i + 1].cross(dirs[i]);
        if n.abs().max_element() >= F_EPSILON {
            n = n.normalize();
        }
        glam::Vec4::new(n.x, n.y, n.z, -n.dot(viewpoint))
    };
    [near, side(0), side(1), side(2), side(3)]
}

/// True when the sphere lies **entirely** outside one of [`frustum_planes`]'s
/// planes — i.e. the view cone rejects it.
pub fn sphere_outside(planes: &[glam::Vec4; 6], centre: Vec3, radius: f32) -> bool {
    planes
        .iter()
        .any(|p| p.truncate().dot(centre) + p.w < -radius)
}

#[cfg(test)]
mod tests {
    use super::*;
    use glam::Vec4;

    /// §3.9.10's NULL arm: the four corners in retail's order, `N =
    /// cross(dir[i+1], dir[i])` with NO re-orientation, hold the centre ray —
    /// the operand order's sense is the inward one — and the near plane is
    /// the forward row at `znear`.
    #[test]
    fn the_default_view_planes_hold_the_centre_ray_unflipped() {
        let (w, h) = (2560.0, 1440.0);
        let eye = Vec3::new(90.0, 184.0, 97.0);
        // Facing north (+Y), up +Z: AC's viewer frame is the identity.
        let view = view_from_world(&ac_dat::setup::Frame {
            origin: eye.to_array(),
            quat: [1.0, 0.0, 0.0, 0.0],
        });
        let vp = view_to_clip(1.178_129_4, w / h, 1000.0) * view;
        let planes = default_view_planes(Vec3::Y, eye, w, h, vp);
        let ahead = eye + Vec3::Y * 10.0;
        for (k, p) in planes.iter().enumerate() {
            let v = p.truncate().dot(ahead) + p.w;
            assert!(
                v > 0.0,
                "plane {k} {p:?} must hold a point 10 m ahead: v = {v}"
            );
            assert!(
                (p.truncate().length() - 1.0).abs() < 1e-4,
                "normalised: {p:?}"
            );
        }
        // The near plane: forward, d = −(o·N) − znear → v = 10 − 0.1 ahead.
        let v = planes[0].truncate().dot(ahead) + planes[0].w;
        assert!((v - (10.0 - ZNEAR)).abs() < 1e-4, "near plane v = {v}");
        // Behind the eye: outside the near plane only.
        let behind = eye - Vec3::Y * 5.0;
        assert_eq!(viewcone_check(&planes, behind, 0.5), ViewCone::Outside);
        // A point on the near plane's far side but within r of it straddles
        // (a tie straddles: v == r).
        let tie = eye + Vec3::Y * (ZNEAR + 0.5);
        assert_eq!(viewcone_check(&planes, tie, 0.5), ViewCone::PartiallyInside);
        // Well inside every plane: ENTIRELY_INSIDE.
        assert_eq!(
            viewcone_check(&planes, ahead, 0.5),
            ViewCone::EntirelyInside
        );
        // `v < −r` is STRICT: v == −r is a straddle, not OUTSIDE.
        let on_edge = [Vec4::new(1.0, 0.0, 0.0, 0.0)];
        assert_eq!(
            viewcone_check(&on_edge, Vec3::new(-0.5, 0.0, 0.0), 0.5),
            ViewCone::PartiallyInside
        );
        assert_eq!(
            viewcone_check(&on_edge, Vec3::new(-0.5001, 0.0, 0.0), 0.5),
            ViewCone::Outside
        );
    }

    // ---- Exact retail matrices, transcribed from the spec's row-vector
    // row-major tables (pipeline.md §3.2/§3.3/§3.4). Row-vector convention:
    // clip = [v 1] · M2W · W2V · V2C.

    type RowMat = [[f64; 4]; 4];

    fn mul_row(a: &RowMat, b: &RowMat) -> RowMat {
        let mut o = [[0.0; 4]; 4];
        for (i, row) in a.iter().enumerate() {
            for j in 0..4 {
                o[i][j] = (0..4).map(|k| row[k] * b[k][j]).sum();
            }
        }
        o
    }

    fn apply_row(v: [f64; 4], m: &RowMat) -> [f64; 4] {
        let mut o = [0.0; 4];
        for (j, out) in o.iter_mut().enumerate() {
            *out = (0..4).map(|k| v[k] * m[k][j]).sum();
        }
        o
    }

    /// §3.1: `m_fl2gv` (global→local, row-major) = R(q)ᵀ from the standard
    /// body→world quaternion matrix.
    fn m_fl2gv(q: [f32; 4]) -> [f64; 9] {
        let (w, x, y, z) = (q[0] as f64, q[1] as f64, q[2] as f64, q[3] as f64);
        // R(q), row-major (objects.md §3.7); then transpose.
        let r = [
            1.0 - 2.0 * (y * y + z * z),
            2.0 * (x * y - w * z),
            2.0 * (x * z + w * y),
            2.0 * (x * y + w * z),
            1.0 - 2.0 * (x * x + z * z),
            2.0 * (y * z - w * x),
            2.0 * (x * z - w * y),
            2.0 * (y * z + w * x),
            1.0 - 2.0 * (x * x + y * y),
        ];
        [r[0], r[3], r[6], r[1], r[4], r[7], r[2], r[5], r[8]]
    }

    /// §3.2 table: ModelToWorld from the frame `m = m_fl2gv`, per-axis scale,
    /// and AC-world offset — Y↔Z swap in cols 2/3 and row 4.
    fn d3d_model_to_world(frame: &Frame, s: [f32; 3], off: [f32; 3]) -> RowMat {
        let m = m_fl2gv(frame.quat);
        let (sx, sy, sz) = (s[0] as f64, s[1] as f64, s[2] as f64);
        [
            [m[0] * sx, m[2] * sx, m[1] * sx, 0.0],
            [m[3] * sy, m[5] * sy, m[4] * sy, 0.0],
            [m[6] * sz, m[8] * sz, m[7] * sz, 0.0],
            [off[0] as f64, off[2] as f64, off[1] as f64, 1.0],
        ]
    }

    /// §3.3 table: WorldToView from the viewer `m = m_fl2gv` and
    /// `t = −G·o` (globaltolocal of the world origin).
    fn d3d_world_to_view(viewer: &Frame) -> RowMat {
        let m = m_fl2gv(viewer.quat);
        let o = [
            viewer.origin[0] as f64,
            viewer.origin[1] as f64,
            viewer.origin[2] as f64,
        ];
        let t = [
            -(m[0] * o[0] + m[1] * o[1] + m[2] * o[2]),
            -(m[3] * o[0] + m[4] * o[1] + m[5] * o[2]),
            -(m[6] * o[0] + m[7] * o[1] + m[8] * o[2]),
        ];
        [
            [m[0], m[6], m[3], 0.0],
            [m[2], m[8], m[5], 0.0],
            [m[1], m[7], m[4], 0.0],
            [t[0], t[2], t[1], 1.0],
        ]
    }

    /// §3.4 table: `D3DXMatrixPerspectiveFovLH` (LH, `[0,1]` depth).
    fn d3d_view_to_clip(fov_y: f64, aspect: f64, zn: f64, zf: f64) -> RowMat {
        let ys = 1.0 / (fov_y / 2.0).tan();
        let xs = ys / aspect;
        [
            [xs, 0.0, 0.0, 0.0],
            [0.0, ys, 0.0, 0.0],
            [0.0, 0.0, zf / (zf - zn), 1.0],
            [0.0, 0.0, -zn * zf / (zf - zn), 0.0],
        ]
    }

    /// A deterministic xorshift PRNG so the sweep needs no dependency.
    struct Rng(u64);
    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0
        }
        fn f32(&mut self, lo: f32, hi: f32) -> f32 {
            lo + (self.next() >> 40) as f32 / (1u64 << 24) as f32 * (hi - lo)
        }
        fn unit_quat(&mut self) -> [f32; 4] {
            let q = [
                self.f32(-1.0, 1.0),
                self.f32(-1.0, 1.0),
                self.f32(-1.0, 1.0),
                self.f32(-1.0, 1.0),
            ];
            let n = q.iter().map(|c| c * c).sum::<f32>().sqrt();
            [q[0] / n, q[1] / n, q[2] / n, q[3] / n]
        }
    }

    /// §6 check 1 (chain equivalence): over random object + viewer frames,
    /// scales, offsets, and projection scalars, the clean glam form equals the
    /// exact retail row-vector matrix product.
    #[test]
    fn chain_matches_exact_retail_matrices() {
        let mut rng = Rng(0x5EED_CAFE_F00D_0001);
        let mut worst = 0.0f32;
        for _ in 0..2000 {
            let obj = Frame {
                origin: [
                    rng.f32(-200.0, 200.0),
                    rng.f32(-200.0, 200.0),
                    rng.f32(-200.0, 200.0),
                ],
                quat: rng.unit_quat(),
            };
            let scale = [rng.f32(0.1, 4.0), rng.f32(0.1, 4.0), rng.f32(0.1, 4.0)];
            let viewer = Frame {
                origin: [
                    rng.f32(-200.0, 200.0),
                    rng.f32(-200.0, 200.0),
                    rng.f32(-200.0, 200.0),
                ],
                quat: rng.unit_quat(),
            };
            let fov = rng.f32(0.3, 2.5);
            let aspect = rng.f32(0.5, 2.5);
            let zfar = rng.f32(10.0, 5000.0);
            let v = [
                rng.f32(-50.0, 50.0),
                rng.f32(-50.0, 50.0),
                rng.f32(-50.0, 50.0),
            ];

            // Exact retail chain, row-vector.
            let exact = mul_row(
                &mul_row(
                    &d3d_model_to_world(&obj, scale, obj.origin),
                    &d3d_world_to_view(&viewer),
                ),
                &d3d_view_to_clip(fov as f64, aspect as f64, ZNEAR as f64, zfar as f64),
            );
            let want = apply_row([v[0] as f64, v[1] as f64, v[2] as f64, 1.0], &exact);

            // Clean form, column-vector. §3.2's `off` is the placement origin,
            // which model_to_world_ac takes from the frame itself.
            let got = model_view_projection(&obj, scale, &viewer, fov, aspect, zfar)
                * Vec4::new(v[0], v[1], v[2], 1.0);

            for (g, w) in [got.x, got.y, got.z, got.w].iter().zip(want) {
                let denom = w.abs().max(1.0) as f32;
                worst = worst.max((g - w as f32).abs() / denom);
            }
        }
        assert!(worst < 2e-4, "worst relative error {worst}");
    }

    /// §6 check 2: the projection maps view depth zn→0, zf→1, monotone
    /// between (LH, `[0,1]`).
    #[test]
    fn depth_maps_to_zero_one() {
        let p = view_to_clip(1.0, 1.5, 800.0);
        let ndc = |z: f32| {
            let c = p * Vec4::new(0.0, 0.0, z, 1.0);
            c.z / c.w
        };
        assert!((ndc(ZNEAR)).abs() < 1e-6);
        assert!((ndc(800.0) - 1.0).abs() < 1e-6);
        let mid = ndc(400.0);
        assert!(mid > 0.0 && mid < 1.0);
    }

    /// §6 check 4 (worked example): viewer at (100,100,2) facing north
    /// (identity quat — camera local +Y = forward = world north), a point
    /// 10 m north / 1 m up is in front (w>0), horizontally centred, above
    /// centre (NDC y-up), depth in (0,1). With the oracle's scalars
    /// (fov 1.0, aspect 1.0, zfar 1000) the printed values reproduce.
    #[test]
    fn worked_example() {
        let viewer = Frame {
            origin: [100.0, 100.0, 2.0],
            quat: [1.0, 0.0, 0.0, 0.0],
        };
        let world = Frame {
            origin: [100.0, 110.0, 3.0],
            quat: [1.0, 0.0, 0.0, 0.0],
        };
        let clip = model_view_projection(&world, [1.0; 3], &viewer, 1.0, 1.0, 1000.0)
            * Vec4::new(0.0, 0.0, 0.0, 1.0);
        assert!(clip.w > 0.0);
        assert!((clip.w - 10.0).abs() < 1e-4);
        let ndc = [clip.x / clip.w, clip.y / clip.w, clip.z / clip.w];
        assert!(ndc[0].abs() < 1e-6, "centred x, got {}", ndc[0]);
        assert!((ndc[1] - 0.1830).abs() < 1e-3, "up y, got {}", ndc[1]);
        assert!((ndc[2] - 0.9901).abs() < 1e-3, "depth, got {}", ndc[2]);
    }

    /// The reject's whole point: a mesh BEHIND the camera is refused. Without
    /// this, `render/pipeline.md` §3.9.5's sphere test (which has no
    /// in-front-of-origin test) answers a negative `t` for it, and a negative
    /// `t` wins every depth compare in §3.9.6.
    #[test]
    fn the_view_cone_refuses_what_is_behind_the_camera() {
        // Camera at the origin looking north (+Y), 60 deg vertical, 16:9.
        let viewer = Frame {
            origin: [0.0, 0.0, 0.0],
            quat: [1.0, 0.0, 0.0, 0.0],
        };
        let vp = view_to_clip(60f32.to_radians(), 16.0 / 9.0, 1000.0) * view_from_world(&viewer);
        let planes = frustum_planes(vp);
        // 10 m in front: inside.
        assert!(!sphere_outside(&planes, Vec3::new(0.0, 10.0, 0.0), 1.0));
        // 10 m behind: outside, and it stays outside for any radius that does
        // not reach back across the near plane.
        assert!(sphere_outside(&planes, Vec3::new(0.0, -10.0, 0.0), 1.0));
        assert!(sphere_outside(&planes, Vec3::new(0.0, -10.0, 0.0), 9.0));
        // A sphere big enough to straddle the camera is NOT rejected — the cone
        // test is about the sphere, and §3.9.5's own `c > 0` is what refuses a
        // mesh that encloses the viewpoint.
        assert!(!sphere_outside(&planes, Vec3::new(0.0, -10.0, 0.0), 11.0));
    }

    /// Far off to one side is refused; the same object straight ahead is not.
    #[test]
    fn the_view_cone_refuses_what_is_off_screen() {
        let viewer = Frame {
            origin: [0.0, 0.0, 0.0],
            quat: [1.0, 0.0, 0.0, 0.0],
        };
        let vp = view_to_clip(60f32.to_radians(), 16.0 / 9.0, 1000.0) * view_from_world(&viewer);
        let planes = frustum_planes(vp);
        assert!(sphere_outside(&planes, Vec3::new(500.0, 10.0, 0.0), 1.0));
        assert!(sphere_outside(&planes, Vec3::new(0.0, 10.0, 500.0), 1.0));
        assert!(!sphere_outside(&planes, Vec3::new(0.0, 10.0, 0.0), 1.0));
        // …and beyond zfar.
        assert!(sphere_outside(&planes, Vec3::new(0.0, 5000.0, 0.0), 1.0));
    }

    /// §3.3 basis check: camera-local +X→view +X, +Y (forward)→view +Z,
    /// +Z (up)→view +Y.
    #[test]
    fn view_basis() {
        let mut rng = Rng(0xBA515_C4EC4);
        for _ in 0..200 {
            let viewer = Frame {
                origin: [
                    rng.f32(-10.0, 10.0),
                    rng.f32(-10.0, 10.0),
                    rng.f32(-10.0, 10.0),
                ],
                quat: rng.unit_quat(),
            };
            let v = view_from_world(&viewer);
            let q = super::quat(&viewer);
            let o = Vec3::from(viewer.origin);
            // A point 1 unit along camera-local +Y (forward) from the origin.
            let fwd = v * (o + q * Vec3::Y).extend(1.0);
            assert!((fwd.truncate() - Vec3::Z).length() < 1e-4);
            let up = v * (o + q * Vec3::Z).extend(1.0);
            assert!((up.truncate() - Vec3::Y).length() < 1e-4);
            let right = v * (o + q * Vec3::X).extend(1.0);
            assert!((right.truncate() - Vec3::X).length() < 1e-4);
        }
    }
}

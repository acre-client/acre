//! `Frame` — the AC pose: a unit quaternion, its cached global→local matrix, and an
//! origin. Implemented from `specs/physics/frame.md` §3.1–§3.3 and §3.5.
//!
//! Two traps the spec calls out and this module encodes structurally:
//!
//! * **memory order ≠ wire order.** In memory the quaternion comes first; on the wire
//!   the origin does ([`Frame::unpack`]/[`Frame::pack`], §3.2). The quaternion is
//!   `(w, x, y, z)` in both — never `(x, y, z, w)`, which is why this file carries its
//!   own [`Quat`] instead of `glam::Quat`.
//! * **`m_fl2gv` is `R(q)ᵀ`, i.e. global→local** (§3.2). `local_to_global_vec` is the
//!   transpose product. Getting the direction backwards silently mirrors every motion.
//!
//! Coordinates are AC-native throughout: +X east, +Y north, +Z up, right-handed, metres
//! (§3.1). There is no axis swap anywhere in physics — that belongs to the renderer.

/// Re-exported: [`Frame::origin`] is one, so a caller with no `glam` of its
/// own can still build and read frames.
pub use glam::Vec3;

/// `F_EPSILON` (§3.4 constant table) — the pervasive float epsilon, read from both
/// retail images by the RE recipe.
pub const F_EPSILON: f32 = 0.0002;

/// The unit-quaternion gate of `Frame::IsValid` (§3.2): `|‖q‖² − 1| ≤ 5·F_EPSILON`.
pub const UNIT_GATE: f32 = 5.0 * F_EPSILON;

/// `|a − b|` of two stored f32 values, taken in f64 — retail's equality bodies subtract in
/// x87 precision (`physics/movement.md` §3.9.3 (b) 6), and an f32 subtraction would round
/// first.
fn delta(a: f32, b: f32) -> f64 {
    (f64::from(a) - f64::from(b)).abs()
}

/// A quaternion in the client's own `(w, x, y, z)` order (§3.2).
///
/// Products are Hamilton products (§3.3). Equality is **componentwise** and therefore
/// sign-significant, exactly like `Frame::is_quaternion_equal`: `q` and `−q` are the
/// same rotation but compare unequal (§4). Nothing here sign-normalizes.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Quat {
    pub w: f32,
    pub x: f32,
    pub y: f32,
    pub z: f32,
}

impl Quat {
    pub const IDENTITY: Quat = Quat {
        w: 1.0,
        x: 0.0,
        y: 0.0,
        z: 0.0,
    };

    pub const fn new(w: f32, x: f32, y: f32, z: f32) -> Quat {
        Quat { w, x, y, z }
    }

    /// Wire/array order `(w, x, y, z)`.
    pub const fn from_array(q: [f32; 4]) -> Quat {
        Quat {
            w: q[0],
            x: q[1],
            y: q[2],
            z: q[3],
        }
    }

    pub const fn to_array(self) -> [f32; 4] {
        [self.w, self.x, self.y, self.z]
    }

    pub fn norm_sq(self) -> f32 {
        self.w * self.w + self.x * self.x + self.y * self.y + self.z * self.z
    }

    pub fn dot(self, o: Quat) -> f32 {
        self.w * o.w + self.x * o.x + self.y * o.y + self.z * o.z
    }

    pub fn conjugate(self) -> Quat {
        Quat::new(self.w, -self.x, -self.y, -self.z)
    }

    /// `−q` — the same rotation with the opposite sign. Named `negated` rather than
    /// `neg` because it is deliberately **not** `std::ops::Neg`: the client's own
    /// comparisons are sign-significant (§4) and an operator would invite writing
    /// `-q == q` sites that read as no-ops.
    pub fn negated(self) -> Quat {
        Quat::new(-self.w, -self.x, -self.y, -self.z)
    }

    /// `1/√(w²+x²+y²+z²)` scaling, as `Frame::set_rotate` performs it (§3.2).
    /// `None` when the quaternion is degenerate (zero or non-finite).
    pub fn normalized(self) -> Option<Quat> {
        let n2 = self.norm_sq();
        if !n2.is_finite() || n2 <= 0.0 {
            return None;
        }
        let s = 1.0 / n2.sqrt();
        let q = Quat::new(self.w * s, self.x * s, self.y * s, self.z * s);
        q.is_finite().then_some(q)
    }

    /// Hamilton product `self ⊗ other` (§3.3). Not `std::ops::Mul`: quaternion
    /// multiplication is not commutative and the spec's formulas name the operand
    /// order explicitly, so a spelled-out call is what keeps `qa ⊗ qb` auditable.
    pub fn hamilton(self, o: Quat) -> Quat {
        Quat {
            w: self.w * o.w - self.x * o.x - self.y * o.y - self.z * o.z,
            x: self.w * o.x + self.x * o.w + self.y * o.z - self.z * o.y,
            y: self.w * o.y - self.x * o.z + self.y * o.w + self.z * o.x,
            z: self.w * o.z + self.x * o.y - self.y * o.x + self.z * o.w,
        }
    }

    /// `p = (cos(θ/2), sin(θ/2)·axis)` from an axis-angle vector whose length is the
    /// angle in radians (§3.3's `rotate`/`grotate` builder). `None` for a no-op
    /// increment: `|v|² < F_EPSILON²`.
    pub fn from_axis_angle_vector(v: Vec3) -> Option<Quat> {
        let len_sq = v.length_squared();
        if len_sq < F_EPSILON * F_EPSILON || !len_sq.is_finite() {
            return None;
        }
        let angle = len_sq.sqrt();
        let axis = v / angle;
        let h = angle * 0.5;
        let s = h.sin();
        Some(Quat::new(h.cos(), axis.x * s, axis.y * s, axis.z * s))
    }

    pub fn is_finite(self) -> bool {
        self.w.is_finite() && self.x.is_finite() && self.y.is_finite() && self.z.is_finite()
    }

    /// `Frame::is_quaternion_equal` (§3.3): componentwise `|Δ| < F_EPSILON` (strict), **not**
    /// sign-invariant; each difference taken wider than f32 (retail's x87) on the stored
    /// f32 values (`physics/movement.md` §3.9.3 (b) 6, A·R479).
    pub fn is_equal(self, o: Quat) -> bool {
        let eps = f64::from(F_EPSILON);
        delta(self.w, o.w) < eps
            && delta(self.x, o.x) < eps
            && delta(self.y, o.y) < eps
            && delta(self.z, o.z) < eps
    }

    /// `Frame::close_rotation(a, b, tol)` (§3.3): componentwise with a caller tolerance.
    pub fn close(self, o: Quat, tol: f32) -> bool {
        (self.w - o.w).abs() < tol
            && (self.x - o.x).abs() < tol
            && (self.y - o.y).abs() < tol
            && (self.z - o.z).abs() < tol
    }
}

/// A pose: unit quaternion + cached `m_fl2gv` + origin (§3.2).
///
/// The quaternion is private because the invariant "unit, and the matrix matches it"
/// is what every other method depends on; it is established by [`Frame::set_rotate`],
/// which is the only writer (and which, like retail, **silently keeps the previous
/// rotation** when handed an invalid quaternion — §4).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Frame {
    quat: Quat,
    /// Row-major 3×3 = `R(q)ᵀ`: `m_fl2gv · v` takes a **global** vector to local.
    m_fl2gv: [f32; 9],
    pub origin: Vec3,
}

impl Default for Frame {
    fn default() -> Frame {
        Frame::IDENTITY
    }
}

impl Frame {
    pub const IDENTITY: Frame = Frame {
        quat: Quat::IDENTITY,
        m_fl2gv: [1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0],
        origin: Vec3::ZERO,
    };

    /// Build a frame, normalizing and validating the quaternion (`set_rotate`, §3.2).
    /// `None` when the quaternion fails [`Frame::is_valid`] — a caller that must not
    /// invent a pose should surface that, not substitute identity.
    pub fn new(origin: Vec3, quat: Quat) -> Option<Frame> {
        let mut f = Frame {
            origin,
            ..Frame::IDENTITY
        };
        f.set_rotate(quat).then_some(f)
    }

    pub fn from_origin(origin: Vec3) -> Frame {
        Frame {
            origin,
            ..Frame::IDENTITY
        }
    }

    pub fn quat(&self) -> Quat {
        self.quat
    }

    /// `m_fl2gv`, row-major (§3.2). Public for verification code that checks the
    /// cache against an independent quaternion reference.
    pub fn matrix(&self) -> [f32; 9] {
        self.m_fl2gv
    }

    /// `Frame::set_rotate` (§3.2): normalize, validate, cache. Returns `false` and
    /// **leaves the frame's rotation untouched** on failure, as retail does.
    pub fn set_rotate(&mut self, q: Quat) -> bool {
        let Some(q) = q.normalized() else {
            return false;
        };
        if !self.origin.is_finite() || !q.is_finite() || (q.norm_sq() - 1.0).abs() > UNIT_GATE {
            return false;
        }
        self.quat = q;
        self.cache();
        true
    }

    /// `Frame::IsValid` (§3.2): no NaN in origin or quat, and the 0.001 unit gate.
    pub fn is_valid(&self) -> bool {
        Frame::quat_is_valid(self.origin, self.quat)
    }

    /// The `IsValid` test on raw (unnormalized) wire values — what `Frame::UnPack`
    /// applies before it will accept a frame at all.
    pub fn quat_is_valid(origin: Vec3, q: Quat) -> bool {
        origin.is_finite() && q.is_finite() && (q.norm_sq() - 1.0).abs() <= UNIT_GATE
    }

    /// `Frame::cache` (§3.2): expand the quaternion into `m_fl2gv = R(q)ᵀ`.
    fn cache(&mut self) {
        let Quat { w, x, y, z } = self.quat;
        let (x2, y2, z2) = (2.0 * x, 2.0 * y, 2.0 * z);
        self.m_fl2gv = [
            1.0 - y * y2 - z * z2,
            x * y2 + w * z2,
            x * z2 - w * y2,
            x * y2 - w * z2,
            1.0 - x * x2 - z * z2,
            y * z2 + w * x2,
            x * z2 + w * y2,
            y * z2 - w * x2,
            1.0 - x * x2 - y * y2,
        ];
    }

    /// `m_fl2gv · v` — a **global** vector expressed in this frame's local axes.
    pub fn global_to_local_vec(&self, v: Vec3) -> Vec3 {
        let m = &self.m_fl2gv;
        Vec3::new(
            m[0] * v.x + m[1] * v.y + m[2] * v.z,
            m[3] * v.x + m[4] * v.y + m[5] * v.z,
            m[6] * v.x + m[7] * v.y + m[8] * v.z,
        )
    }

    /// `m_fl2gvᵀ · v` = `R(q) · v` — a **local** vector expressed in global axes.
    pub fn local_to_global_vec(&self, v: Vec3) -> Vec3 {
        let m = &self.m_fl2gv;
        Vec3::new(
            m[0] * v.x + m[3] * v.y + m[6] * v.z,
            m[1] * v.x + m[4] * v.y + m[7] * v.z,
            m[2] * v.x + m[5] * v.y + m[8] * v.z,
        )
    }

    /// `Frame::get_vector_heading` (§3.5): local +Y in world = `(m[3], m[4], m[5])`.
    pub fn forward(&self) -> Vec3 {
        Vec3::new(self.m_fl2gv[3], self.m_fl2gv[4], self.m_fl2gv[5])
    }

    /// `Frame::get_heading` (§3.5): compass degrees, 0 = north, 90 = east, clockwise,
    /// range [0, 360).
    pub fn heading(&self) -> f32 {
        heading_of_xy(self.m_fl2gv[3], self.m_fl2gv[4])
    }

    /// `Frame::set_heading(deg)` (`physics/frame.md` §3.5.4, A·R133): VOID, and it
    /// always writes — `set_vector_heading((sin θ, cos θ, fz))` with `fz` the
    /// CURRENT forward's raw z (`m_fl2gv[5]`). It keeps that z component, not the
    /// pitch: `set_vector_heading` normalises, so a pitched frame FLATTENS (new
    /// pitch `atan(fz)` for `fz = sin(old pitch)`) and its roll is destroyed. On a
    /// level frame the result is the pure-Z `q = (cos(θ/2), 0, 0, −sin(θ/2))`.
    /// The body's two `+0.0·(…)` terms multiply a `.rdata` `0.0f` and add nothing.
    pub fn set_heading(&mut self, degrees: f32) {
        let fz = self.m_fl2gv[5];
        let r = degrees as f64 * (std::f64::consts::PI / 180.0);
        self.set_vector_heading(Vec3::new(r.sin() as f32, r.cos() as f32, fz));
    }

    /// `Frame::set_vector_heading(v)` (`physics/frame.md` §3.5.1, A·R133): an
    /// Euler rebuild `euler_set_rotate(asin(u.z), 0, −heading, order 0)` of the
    /// WHOLE rotation from `v` alone — no roll, nothing of the old rotation kept,
    /// the origin untouched. A vector shorter than `F_EPSILON` changes nothing.
    ///
    /// [DERIVED] The angle arithmetic runs in `f64` where retail's x87 body runs in the
    /// FPU's extended precision against `.rdata` doubles (`fmod`/`asin` are the
    /// CRT's `_CIfmod`/`_CIasin`), and the three angles are handed on as the
    /// `float`s `euler_set_rotate` takes.
    pub fn set_vector_heading(&mut self, v: Vec3) {
        let Some(u) = normalize_f(v) else {
            return;
        };
        let (ux, uy, uz) = (u.x as f64, u.y as f64, u.z as f64);
        let heading = (450.0 - uy.atan2(ux).to_degrees()) % 360.0;
        let yaw = -heading * (std::f64::consts::PI / 180.0);
        let pitch = uz.asin().to_degrees() * (std::f64::consts::PI / 180.0);
        self.euler_set_rotate(pitch as f32, 0.0, yaw as f32, 0);
    }

    /// `Frame::euler_set_rotate(x, y, z, order)` (§3.5.2): Shoemake's
    /// `Eul_ToQuat` transcribed whole — the order peeled into
    /// `(i, j, k, h, n, s, f)` through `EulSafe = {0,1,2,0}` /
    /// `EulNext = {1,2,0,1}` — then `set_rotate(w, a[0], a[1], a[2])`.
    /// Order 0 (`EulOrdXYZs`) is `qZ(z) ⊗ qY(y) ⊗ qX(x)`.
    pub fn euler_set_rotate(&mut self, x: f32, y: f32, z: f32, order: u32) {
        const EUL_SAFE: [usize; 4] = [0, 1, 2, 0];
        const EUL_NEXT: [usize; 4] = [1, 2, 0, 1];
        let mut o = order;
        let f = o & 1;
        o >>= 1;
        let s = o & 1;
        o >>= 1;
        let n = (o & 1) as usize;
        o >>= 1;
        let i = EUL_SAFE[(o & 3) as usize];
        let j = EUL_NEXT[i + n];
        let k = EUL_NEXT[i + 1 - n];
        let (mut x, mut y, mut z) = (x as f64, y as f64, z as f64);
        if f == 1 {
            std::mem::swap(&mut x, &mut z);
        }
        if n == 1 {
            y = -y;
        }
        let (ti, tj, th) = (x * 0.5, y * 0.5, z * 0.5);
        let (ci, cj, ch) = (ti.cos(), tj.cos(), th.cos());
        let (si, sj, sh) = (ti.sin(), tj.sin(), th.sin());
        let (cc, cs, sc, ss) = (ci * ch, ci * sh, si * ch, si * sh);
        let mut a = [0.0f64; 3];
        let w = if s == 1 {
            a[i] = cj * (cs + sc);
            a[j] = sj * (cc + ss);
            a[k] = sj * (cs - sc);
            cj * (cc - ss)
        } else {
            a[i] = cj * sc - sj * cs;
            a[j] = cj * ss + sj * cc;
            a[k] = cj * cs - sj * sc;
            cj * cc + sj * ss
        };
        if n == 1 {
            a[j] = -a[j];
        }
        self.set_rotate(Quat::new(w as f32, a[0] as f32, a[1] as f32, a[2] as f32));
    }

    /// `Frame::rotate_around_axis_to_vector(axis, v)` (§3.5.3): keep row
    /// `axis` of `m_fl2gv` (the world image of that local axis), swing row
    /// `succ[axis]` (`succ = {2, 0, 1}`) onto `v`'s component perpendicular to
    /// it, rebuild the third as `w × a`, and recover the quaternion through
    /// [`Frame::cache_quaternion`] — retail's defect and all. A parallel `v`
    /// reuses the row already there (a no-op); `|w·a| > 5·F_EPSILON` returns
    /// with the frame untouched. `v`'s length never reaches the result.
    pub fn rotate_around_axis_to_vector(&mut self, axis: usize, v: Vec3) {
        const SUCC: [usize; 3] = [2, 0, 1];
        let row = |m: &[f32; 9], r: usize| Vec3::new(m[3 * r], m[3 * r + 1], m[3 * r + 2]);
        let mut m = self.m_fl2gv;
        let a = row(&m, axis);
        let b = SUCC[axis];
        let c = SUCC[b];
        let w = normalize_f(v - a * a.dot(v)).unwrap_or_else(|| row(&m, b));
        if w.dot(a).abs() > 5.0 * F_EPSILON {
            return;
        }
        let x = w.cross(a);
        m[3 * b..3 * b + 3].copy_from_slice(&w.to_array());
        m[3 * c..3 * c + 3].copy_from_slice(&x.to_array());
        self.cache_quaternion(&m);
    }

    /// `Frame::cache_quaternion(M)` (§3.5.5): matrix → quaternion →
    /// `set_rotate`. The trace branch is exact; **the largest-diagonal branch
    /// reproduces retail's defect** — `FSUB` at the three sites where the
    /// mathematics wants a sum, entered when `4w² ≤ F_EPSILON` (within 0.81° of
    /// a half turn), which snaps a near-180° frame onto its dominant axis. A
    /// client that "fixed" it would disagree with retail on exactly those
    /// billboards.
    pub fn cache_quaternion(&mut self, m: &[f32; 9]) {
        const NXT: [usize; 3] = [1, 2, 0];
        let md = |r: usize, c: usize| m[3 * r + c] as f64;
        let tr = md(0, 0) + md(1, 1) + md(2, 2) + 1.0;
        let (w, a) = if tr > F_EPSILON as f64 {
            let s = tr.sqrt();
            let h = 0.5 / s;
            (
                0.25 / h,
                [
                    (md(1, 2) - md(2, 1)) * h,
                    (md(2, 0) - md(0, 2)) * h,
                    (md(0, 1) - md(1, 0)) * h,
                ],
            )
        } else {
            let mut i = 0;
            if md(1, 1) > md(0, 0) {
                i = 1;
            }
            if md(2, 2) > md(i, i) {
                i = 2;
            }
            let j = NXT[i];
            let k = NXT[j];
            let s = (md(i, i) - md(j, j) - md(k, k) + 1.0).sqrt();
            let mut a = [0.0f64; 3];
            a[i] = 0.5 * s;
            let h = if s > F_EPSILON as f64 { 0.5 / s } else { s };
            let w = (md(j, k) - md(k, j)) * h;
            // RETAIL: differences, where `(m[3i+j] + m[3j+i])` and
            // `(m[3i+k] + m[3k+i])` are meant (§3.5.5 — reproduce, do not fix).
            a[j] = (md(i, j) - md(j, i)) * h;
            a[k] = (md(i, k) - md(k, i)) * h;
            (w, a)
        };
        self.set_rotate(Quat::new(w as f32, a[0] as f32, a[1] as f32, a[2] as f32));
    }

    /// `combine(a, b)` (§3.3) — "b expressed in a's frame":
    /// `origin = a.origin + R(qa)·b.origin`, `q = qa ⊗ qb`.
    pub fn combine(a: &Frame, b: &Frame) -> Frame {
        let mut out = Frame {
            origin: a.origin + a.local_to_global_vec(b.origin),
            ..*a
        };
        out.set_rotate(a.quat.hamilton(b.quat));
        out
    }

    /// `subtract2(a, b)` (§3.3) — "a expressed in b": the inverse of [`Frame::combine`].
    pub fn subtract2(a: &Frame, b: &Frame) -> Frame {
        let mut out = Frame {
            origin: b.global_to_local_vec(a.origin - b.origin),
            ..*b
        };
        out.set_rotate(b.quat.conjugate().hamilton(a.quat));
        out
    }

    /// `Frame::rotate` (§3.3): axis-angle increment about a **local** axis.
    pub fn rotate(&mut self, v: Vec3) {
        self.grotate(self.local_to_global_vec(v));
    }

    /// `Frame::grotate` (§3.3): the same increment about a **global** axis. The
    /// increment left-multiplies: `q ← p ⊗ q`.
    pub fn grotate(&mut self, v: Vec3) {
        if let Some(p) = Quat::from_axis_angle_vector(v) {
            self.set_rotate(p.hamilton(self.quat));
        }
    }

    /// `Frame::interpolate_origin` (§3.3): straight lerp.
    pub fn interpolate_origin(a: &Frame, b: &Frame, t: f32) -> Vec3 {
        a.origin * (1.0 - t) + b.origin * t
    }

    /// `Frame::interpolate_rotation` (§3.3): shortest-arc slerp with the linear
    /// fallbacks, result renormalized through `set_rotate` (so the fallback is nlerp).
    pub fn interpolate_rotation(a: &Frame, b: &Frame, t: f32) -> Quat {
        let qa = a.quat;
        let mut qb = b.quat;
        let mut dot = qa.dot(qb);
        if dot < 0.0 {
            qb = qb.negated();
            dot = -dot;
        }
        let (wa, wb) = if 1.0 - dot <= F_EPSILON {
            (1.0 - t, t)
        } else {
            let theta = dot.clamp(-1.0, 1.0).acos();
            let s = theta.sin();
            let wa = ((1.0 - t) * theta).sin() / s;
            let wb = (t * theta).sin() / s;
            if !(0.0..=1.0).contains(&wa) || !(0.0..=1.0).contains(&wb) {
                (1.0 - t, t)
            } else {
                (wa, wb)
            }
        };
        Quat::new(
            qa.w * wa + qb.w * wb,
            qa.x * wa + qb.x * wb,
            qa.y * wa + qb.y * wb,
            qa.z * wa + qb.z * wb,
        )
        .normalized()
        .unwrap_or(qa)
    }

    /// `Frame::is_equal` (§3.3, PRECISION A·R479): the origin FIRST through
    /// `Vector3Math::AreEqual(…, F_EPSILON)` — per axis `|Δ| ≤ ε`, **inclusive** — then
    /// `is_quaternion_equal` (`|Δ| < ε`, strict); sign-significant, like retail. Each
    /// difference is taken wider than f32 (retail's x87) on the stored f32 values.
    pub fn is_equal(&self, o: &Frame) -> bool {
        let eps = f64::from(F_EPSILON);
        delta(self.origin.x, o.origin.x) <= eps
            && delta(self.origin.y, o.origin.y) <= eps
            && delta(self.origin.z, o.origin.z) <= eps
            && self.quat.is_equal(o.quat)
    }

    /// `Frame::Pack` (§3.2): 28 bytes, **origin first**, then `(w, x, y, z)`.
    pub fn pack(&self) -> [f32; 7] {
        [
            self.origin.x,
            self.origin.y,
            self.origin.z,
            self.quat.w,
            self.quat.x,
            self.quat.y,
            self.quat.z,
        ]
    }

    /// `Frame::UnPack` (§3.2): the same 28 bytes, **rejecting** a frame that fails
    /// `IsValid` — an invalid frame fails the whole unpack, it is not clamped.
    pub fn unpack(v: [f32; 7]) -> Option<Frame> {
        let origin = Vec3::new(v[0], v[1], v[2]);
        let quat = Quat::new(v[3], v[4], v[5], v[6]);
        if !Frame::quat_is_valid(origin, quat) {
            return None;
        }
        Frame::new(origin, quat)
    }
}

/// The §3.1/§3.5 compass formula on a forward vector's XY projection:
/// `fmod(450 − degrees(atan2(y, x)), 360)`.
pub fn heading_of_xy(x: f32, y: f32) -> f32 {
    (450.0 - y.atan2(x).to_degrees()) % 360.0
}

/// `Vector3::normalize` as §3.5.1 point 4 reads it: FAILS — `None` — on a
/// vector shorter than `F_EPSILON`, and the caller then changes nothing.
fn normalize_f(v: Vec3) -> Option<Vec3> {
    let len = v.length();
    if len < F_EPSILON || !len.is_finite() {
        None
    } else {
        Some(v / len)
    }
}

/// `AC1Legacy::Vector3::get_heading(v)` (§3.5.4; `world/scenery.md` §3.6): the
/// z component ZEROED first, then normalised — a vector with no XY part fails
/// the normalise and the answer is a literal **0.0**, due north — then the §3.5
/// compass bearing of what is left.
pub fn vector_get_heading(v: Vec3) -> f32 {
    match normalize_f(Vec3::new(v.x, v.y, 0.0)) {
        Some(u) => heading_of_xy(u.x, u.y),
        None => 0.0,
    }
}

/// The pure-Z orientation for a compass heading (§3.5's `set_vector_heading`
/// reduction): `q = (cos(φ/2), 0, 0, sin(φ/2))`, `φ = −radians(heading)`.
pub fn quat_for_heading(degrees: f32) -> Quat {
    let phi = -degrees.to_radians();
    Quat::new((phi * 0.5).cos(), 0.0, 0.0, (phi * 0.5).sin())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An independent reference rotation `R(q)·v`, written from the quaternion
    /// definition rather than from `cache`'s expansion, so the cache check is not a
    /// tautology (frame.md §6 [C]).
    fn rotate_ref(q: Quat, v: Vec3) -> Vec3 {
        let qv = Quat::new(0.0, v.x, v.y, v.z);
        let r = q.hamilton(qv).hamilton(q.conjugate());
        Vec3::new(r.x, r.y, r.z)
    }

    fn q_norm(w: f32, x: f32, y: f32, z: f32) -> Quat {
        Quat::new(w, x, y, z).normalized().unwrap()
    }

    #[test]
    fn cache_is_the_transpose_of_the_rotation() {
        // m_fl2gv·v must equal R(q)ᵀ·v, i.e. local_to_global_vec must equal R(q)·v.
        for (w, x, y, z) in [
            (1.0, 0.0, 0.0, 0.0),
            (
                std::f32::consts::FRAC_1_SQRT_2,
                0.0,
                0.0,
                std::f32::consts::FRAC_1_SQRT_2,
            ),
            (0.5, 0.5, 0.5, 0.5),
            (0.2, -0.3, 0.6, 0.1),
        ] {
            let f = Frame::new(Vec3::ZERO, q_norm(w, x, y, z)).unwrap();
            for v in [Vec3::X, Vec3::Y, Vec3::Z, Vec3::new(1.0, -2.0, 3.0)] {
                let got = f.local_to_global_vec(v);
                let want = rotate_ref(f.quat(), v);
                assert!(
                    (got - want).length() < 1e-5,
                    "local_to_global {got:?} != {want:?}"
                );
            }
        }
    }

    #[test]
    fn forward_is_local_y_in_world() {
        let f = Frame::new(Vec3::ZERO, quat_for_heading(90.0)).unwrap();
        // Heading 90 = east: forward should be +X.
        let fwd = f.forward();
        assert!((fwd - Vec3::X).length() < 1e-5, "{fwd:?}");
        assert!((f.heading() - 90.0).abs() < 1e-3, "{}", f.heading());
    }

    #[test]
    fn heading_round_trips_over_the_circle() {
        for deg in 0..360 {
            let deg = deg as f32;
            let f = Frame::new(Vec3::ZERO, quat_for_heading(deg)).unwrap();
            let back = f.heading();
            let err = (back - deg).abs().min(360.0 - (back - deg).abs());
            assert!(err < 1e-2, "heading {deg} round-tripped to {back}");
        }
    }

    #[test]
    fn combine_and_subtract2_are_inverse() {
        let a = Frame::new(Vec3::new(3.0, -4.0, 5.0), q_norm(0.3, 0.1, -0.2, 0.9)).unwrap();
        let b = Frame::new(Vec3::new(-1.0, 2.0, 0.5), q_norm(0.8, 0.2, 0.4, -0.1)).unwrap();
        let c = Frame::combine(&a, &b);
        let back = Frame::subtract2(&c, &a);
        assert!((back.origin - b.origin).length() < 1e-3, "{back:?}");
        assert!(back.quat().close(b.quat(), 1e-3), "{back:?} vs {b:?}");
    }

    #[test]
    fn set_rotate_keeps_the_old_rotation_on_a_bad_quat() {
        let mut f = Frame::new(Vec3::ZERO, quat_for_heading(45.0)).unwrap();
        let before = f.quat();
        assert!(!f.set_rotate(Quat::new(0.0, 0.0, 0.0, 0.0)));
        assert_eq!(f.quat(), before);
        assert!(!f.set_rotate(Quat::new(f32::NAN, 0.0, 0.0, 1.0)));
        assert_eq!(f.quat(), before);
    }

    #[test]
    fn unpack_rejects_a_non_unit_quaternion() {
        // Just outside the 0.001 gate: ‖q‖² = 1.0011.
        let s = 1.0011f32.sqrt();
        assert!(Frame::unpack([0.0, 0.0, 0.0, s, 0.0, 0.0, 0.0]).is_none());
        // Just inside it.
        let s = 1.0009f32.sqrt();
        assert!(Frame::unpack([0.0, 0.0, 0.0, s, 0.0, 0.0, 0.0]).is_some());
    }

    #[test]
    fn pack_is_origin_first_and_wire_order() {
        let f = Frame::new(Vec3::new(1.0, 2.0, 3.0), quat_for_heading(0.0)).unwrap();
        let p = f.pack();
        assert_eq!(&p[0..3], &[1.0, 2.0, 3.0]);
        assert_eq!(p[3], 1.0); // qw first among the quaternion words
    }

    #[test]
    fn quaternion_equality_is_sign_significant() {
        let q = quat_for_heading(37.0);
        assert!(q.is_equal(q));
        assert!(!q.is_equal(q.negated()));
    }

    #[test]
    fn rotate_about_local_z_turns_the_heading() {
        let mut f = Frame::new(Vec3::ZERO, quat_for_heading(0.0)).unwrap();
        // −1.5 rad/s for 0.2 s about local Z (the NonCombat TurnRight omega).
        f.rotate(Vec3::new(0.0, 0.0, -1.5 * 0.2));
        // Negative Z rotation is clockwise in AC compass terms: heading increases.
        let want = (-1.5f32 * 0.2).to_degrees().abs();
        assert!((f.heading() - want).abs() < 1e-2, "{}", f.heading());
    }

    #[test]
    fn axis_angle_increment_is_a_noop_below_epsilon() {
        assert!(Quat::from_axis_angle_vector(Vec3::new(1e-5, 0.0, 0.0)).is_none());
        assert!(Quat::from_axis_angle_vector(Vec3::new(1e-3, 0.0, 0.0)).is_some());
    }

    fn assert_quat(got: Quat, want: [f32; 4], tol: f32) {
        let g = got.to_array();
        for (a, b) in g.iter().zip(want) {
            assert!((a - b).abs() <= tol, "got {g:?}, want {want:?}");
        }
    }

    /// §3.5.1 point 4: straight up and straight down are not special-cased —
    /// `FPATAN(+0, +0)` is +0, the heading comes out 90°, and the quaternions
    /// are exactly these.
    #[test]
    fn set_vector_heading_straight_up_and_down() {
        let mut f = Frame::IDENTITY;
        f.set_vector_heading(Vec3::Z);
        assert_quat(f.quat(), [0.5, 0.5, -0.5, -0.5], 1e-6);
        // (+0, +0, −1): `-Vec3::Z` would carry NEGATIVE zeros, and
        // `FPATAN(−0, −0)` is −π — a different heading, retail's too.
        let mut f = Frame::IDENTITY;
        f.set_vector_heading(Vec3::new(0.0, 0.0, -1.0));
        assert_quat(f.quat(), [0.5, -0.5, 0.5, -0.5], 1e-6);
    }

    /// §3.5.1: local +Y lands on `normalize(v)`, the roll is zero, the origin
    /// is kept and a vector shorter than `F_EPSILON` changes nothing at all.
    #[test]
    fn set_vector_heading_points_the_forward_and_keeps_the_origin() {
        let o = Vec3::new(3.0, -4.0, 5.0);
        let mut f = Frame::new(o, quat_for_heading(123.0)).unwrap();
        let v = Vec3::new(-0.3, 0.8, 0.45);
        f.set_vector_heading(v);
        assert!((f.forward() - v.normalize()).length() < 2e-6);
        let local_x = f.local_to_global_vec(Vec3::X);
        assert!(local_x.z.abs() < 1e-6, "roll {}", local_x.z);
        assert_eq!(f.origin, o);
        let before = f;
        f.set_vector_heading(Vec3::new(1e-4, 0.0, 0.0));
        assert_eq!(f, before);
    }

    /// `euler_set_rotate(x, y, z, 0)` = `qZ(z) ⊗ qY(y) ⊗ qX(x)` (§3.5.2).
    #[test]
    fn euler_order_zero_is_z_y_x_about_fixed_axes() {
        let (x, y, z) = (0.4f32, -0.7f32, 1.9f32);
        let qa = |ax: Vec3, t: f32| {
            Quat::new(
                (t / 2.0).cos(),
                ax.x * (t / 2.0).sin(),
                ax.y * (t / 2.0).sin(),
                ax.z * (t / 2.0).sin(),
            )
        };
        let want = qa(Vec3::Z, z)
            .hamilton(qa(Vec3::Y, y))
            .hamilton(qa(Vec3::X, x));
        let mut f = Frame::IDENTITY;
        f.euler_set_rotate(x, y, z, 0);
        assert_quat(f.quat(), want.to_array(), 1e-6);
    }

    /// §3.5.4: `set_heading` on a level frame is the pure-Z quaternion with a
    /// NEGATIVE z (the scenery worked row's 90° included); on a pitched frame it
    /// keeps the forward's raw z and so FLATTENS it — 45° → 35.26° → 30.00° →
    /// 26.57°, `atan(fz)` each call — destroys the roll, and never refuses.
    #[test]
    // The spec's own printed digits, kept verbatim.
    #[allow(clippy::excessive_precision)]
    fn set_heading_replaces_and_flattens() {
        let mut f = Frame::IDENTITY;
        f.set_heading(90.0);
        assert_quat(f.quat(), [0.70710677, 0.0, 0.0, -0.70710677], 1e-6);
        let t = 123f32.to_radians();
        let mut f = Frame::IDENTITY;
        f.set_heading(123.0);
        assert_quat(
            f.quat(),
            [(t / 2.0).cos(), 0.0, 0.0, -(t / 2.0).sin()],
            2e-6,
        );
        // A 45° pitch (about local x) after a 20° roll (about local y, the
        // forward): the forward is (0, cos 45°, sin 45°).
        let h = |deg: f32| (deg.to_radians() / 2.0).sin_cos();
        let (sp, cp) = h(45.0);
        let (sr, cr) = h(20.0);
        let q = Quat::new(cp, sp, 0.0, 0.0).hamilton(Quat::new(cr, 0.0, sr, 0.0));
        let mut f = Frame::new(Vec3::new(1.0, 2.0, 3.0), q).unwrap();
        for want in [35.264390f32, 30.0, 26.565051] {
            let fz = f.forward().z;
            f.set_heading(0.0);
            let pitch = f.forward().z.asin().to_degrees();
            assert!(
                (pitch - fz.atan().to_degrees()).abs() < 1e-4,
                "{pitch} vs atan({fz})"
            );
            assert!((pitch - want).abs() < 1e-3, "{pitch} vs {want}");
            assert!(
                f.local_to_global_vec(Vec3::X).z.abs() < 1e-6,
                "the roll survived"
            );
            assert!(
                f.forward().x.abs() < 1e-6 && f.forward().y > 0.0,
                "not facing north"
            );
        }
        assert_eq!(f.origin, Vec3::new(1.0, 2.0, 3.0));
    }

    /// `AC1Legacy::Vector3::get_heading` (§3.5.4): z zeroed, then the bearing;
    /// nothing in the XY plane — either sign of zero — is a literal 0.0.
    #[test]
    // The spec's own printed digits, kept verbatim.
    #[allow(clippy::excessive_precision)]
    fn vector_get_heading_is_xy_only_and_north_when_flat() {
        assert!((vector_get_heading(Vec3::new(1.0, 0.0, 5.0)) - 90.0).abs() < 1e-5);
        assert!((vector_get_heading(Vec3::new(0.0, 1.0, -5.0)) - 0.0).abs() < 1e-5);
        assert!((vector_get_heading(Vec3::new(-1.0, 0.0, 0.3)) - 270.0).abs() < 1e-4);
        assert_eq!(vector_get_heading(Vec3::new(0.0, 0.0, 1.0)), 0.0);
        assert_eq!(vector_get_heading(Vec3::new(-0.0, -0.0, -1.0)), 0.0);
        // The scenery worked row's negated normal (§3.6): due east.
        let n = Vec3::new(-0.1643990, 0.0, 0.9863939);
        assert!((vector_get_heading(-n) - 90.0).abs() < 1e-4);
    }

    /// **A·R133's worked billboard** (`world/envcell.md` §3.13.1a, recipe
    /// `frame_heading.py` [C2]): Setup `0x020004B0` part 1 — a mode-5 foliage
    /// card whose local +Z is (0.6644640, −0.6644632, −0.3420209) — at
    /// `viewer_heading = (0, 1, 0)`.
    #[test]
    // The spec's own printed digits (A·R133 [C2]), kept verbatim.
    #[allow(clippy::excessive_precision)]
    fn the_worked_mode_5_billboard() {
        let mut f = Frame::new(
            Vec3::ZERO,
            Quat::new(0.52991599, 0.31347600, 0.75679803, -0.21949799),
        )
        .unwrap();
        let up = f.local_to_global_vec(Vec3::Z);
        assert!(
            (up - Vec3::new(0.6644640, -0.6644632, -0.3420209)).length() < 2e-6,
            "{up:?}"
        );
        f.rotate_around_axis_to_vector(2, Vec3::Y);
        assert_quat(
            f.quat(),
            [0.48673257, 0.18509260, 0.79796737, -0.30344725],
            2e-6,
        );
        // The kept axis stays where it was (§3.5.3: the row moves by ≤ 1.8e-6).
        assert!((f.local_to_global_vec(Vec3::Z) - up).length() < 2e-6);
    }

    /// §3.5.3's two guards: `v` along the kept axis reuses the row already
    /// there, which leaves the rotation where it was.
    #[test]
    // The spec's own printed digits (A·R133 [C2]), kept verbatim.
    #[allow(clippy::excessive_precision)]
    fn rotate_around_axis_parallel_is_a_no_op() {
        let q = Quat::new(0.52991599, 0.31347600, 0.75679803, -0.21949799);
        let mut f = Frame::new(Vec3::ZERO, q).unwrap();
        let a = f.local_to_global_vec(Vec3::Z);
        f.rotate_around_axis_to_vector(2, a * 3.0);
        assert_quat(f.quat(), f32x4(q), 2e-6);
    }

    fn f32x4(q: Quat) -> [f32; 4] {
        q.normalized().unwrap().to_array()
    }

    /// §3.5.5: the trace branch inverts `cache` exactly; the largest-diagonal
    /// branch is retail's DEFECT, reproduced. A half turn about
    /// `normalize(2, 1, 0)` — `w = 0`, so the trace is 0 ≤ `F_EPSILON` — has
    /// the symmetric matrix `[[0.6, 0.8, 0], [0.8, −0.6, 0], [0, 0, −1]]`;
    /// the sum form recovers `(0, 0.894, 0.447, 0)`, retail's differences
    /// collapse both off-axis terms to 0 and the rotation SNAPS onto x.
    #[test]
    fn cache_quaternion_reproduces_the_half_turn_defect() {
        let mut f = Frame::IDENTITY;
        f.cache_quaternion(&[0.6, 0.8, 0.0, 0.8, -0.6, 0.0, 0.0, 0.0, -1.0]);
        assert_quat(f.quat(), [0.0, 1.0, 0.0, 0.0], 1e-6);
        let exact = [0.0, 2.0 / 5f32.sqrt(), 1.0 / 5f32.sqrt(), 0.0];
        assert!((f.quat().y - exact[2]).abs() > 0.4, "the defect was fixed");
        // The trace branch: an ordinary frame round-trips.
        let q = quat_for_heading(37.0);
        let g = Frame::new(Vec3::ZERO, q).unwrap();
        let mut h = Frame::IDENTITY;
        h.cache_quaternion(&g.matrix());
        assert_quat(h.quat(), q.to_array(), 1e-6);
    }
}

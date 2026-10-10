//! The static-animating object — `physics/animation.md` §3.18 (A·R224): a DAT
//! static whose Setup carries a `default_anim`.
//!
//! One node, `AnimData{anim = default_anim, low 0, high −1, framerate 30.0}` — the
//! three literals are `CPartArray::InitDefaults`' own stores, not the ANIM record's —
//! starting on frame 0, its own `first_cyclic` (item 1, item 4). Once per physics
//! sweep, after the object loop, `CPhysicsObj::animate_static_object` takes ONE step
//! of the whole elapsed time (item 2, item 3): `CSequence::update(delta, NULL)` —
//! the frame clock and the crossed frames' hooks, no `pos_frames`, no
//! `apply_physics` — then `Frame::grotate(m_position.frame, m_omegaVector)`, the
//! object turned by `|ω|` radians PER STEP about `ω̂` through its own origin (the
//! vector unscaled by `delta`: retail's own rate quirk, item 5), then the parts
//! re-posed on `part_frames[floor(frame_number)]`, and only then `process_hooks` —
//! so a `SetOmegaHook` (the only non-wire writer of ω) turns the object from the
//! NEXT step. Nothing translates, nothing ends but the object (item 6).
//!
//! The clock is [`ac_world::seq::Sequence`] (§3.5, the one `CSequence`) and the
//! pose is [`ac_world::animpose::pose`] (§3.10's `UpdateParts`) — no second copy of
//! either law here.

use std::sync::Arc;

use ac_dat::animation::{AnimHook, Animation, HookPayload};
use ac_dat::setup::Frame;
use ac_physics::time::{F_EPSILON, HUGE_QUANTUM, MIN_QUANTUM};
use ac_types::DataId;
use ac_world::seq::{SeqNode, Sequence};
use glam::{Quat, Vec3};

/// `CPartArray::InitDefaults`' hard-coded framerate for a `default_anim` node
/// (§3.18 item 1) — every static's default animation plays at 30 frames per second
/// of physics time whatever its record says.
pub const DEFAULT_ANIM_FRAMERATE: f32 = 30.0;

/// One registered static-animating object: its sequence, its own clock
/// (`update_time`), its `m_omegaVector` and its `m_position.frame` — block-local to
/// the block the static was placed in.
#[derive(Debug, Clone)]
pub struct StaticAnim {
    pub anim: Arc<Animation>,
    pub seq: Sequence,
    /// `CPhysicsObj::update_time` — seeded `cur_time` by `InitObjectBegin`.
    pub update_time: f64,
    /// `m_omegaVector` — zero from the constructor; only `SetOmegaHook` writes it
    /// for a static (§3.18 item 5).
    pub omega: [f32; 3],
    /// `m_position.frame`: `grotate` turns its quaternion; the origin never moves.
    pub frame: Frame,
    /// The object scale `Frame::combine` takes (`world/objects.md` §3.6).
    pub scale: [f32; 3],
    /// **Item TEXV1** — the hooks `CSequence::execute_hooks` queued on the owner this
    /// step (§3.18 item 3: every hook of each crossed frame, `direction` 0 or +1), less
    /// the `SetOmegaHook` the stepper applies itself. The owner's `process_hooks` is its
    /// effects record's: the caller takes these onto it after every step.
    pub hooks: Vec<AnimHook>,
}

/// What one [`StaticAnim::step`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stepped {
    /// No step: `delta ≤ F_EPSILON`, `< MIN_QUANTUM` or a discarded HUGE gap.
    No,
    /// A step: the parts were re-posed.
    Posed,
}

impl StaticAnim {
    /// §3.18 item 1 + item 4: the one node over `anim`'s whole range
    /// (`set_animation_id` turns the −1 into `num_frames − 1`), `frame_number := 0`,
    /// `update_time := now`. `None` for an animation with no frames.
    pub fn new(
        did: DataId,
        anim: Arc<Animation>,
        frame: Frame,
        scale: [f32; 3],
        now: f64,
    ) -> Option<StaticAnim> {
        let n = anim.num_frames();
        if n == 0 {
            return None;
        }
        let node = SeqNode {
            anim: did,
            low: 0,
            high: n as i32 - 1,
            framerate: DEFAULT_ANIM_FRAMERATE,
        };
        Some(StaticAnim {
            anim,
            seq: Sequence::new(vec![node], 0)?,
            update_time: now,
            omega: [0.0; 3],
            frame,
            scale,
            hooks: Vec::new(),
        })
    }

    /// The parts posed on the sequence's current frame (`get_curr_animframe` →
    /// `UpdateParts`): the build pose is frame 0 (§3.18 item 4). `parts` holds the
    /// current per-part frames and is read as well as written (§3.10's laws 3/4).
    pub fn pose(&self, parts: &mut [Frame]) {
        ac_world::animpose::pose(
            &self.frame,
            &self.anim,
            self.seq.frame_number(),
            self.scale,
            parts,
        );
    }

    /// `CPhysicsObj::animate_static_object` (§3.18 item 3) at `Timer::cur_time =
    /// now`, for an object with a cell and a part array.
    pub fn step(&mut self, now: f64, parts: &mut [Frame]) -> Stepped {
        let delta = now - self.update_time;
        if delta <= F_EPSILON {
            self.update_time = now;
            return Stepped::No;
        }
        if delta < MIN_QUANTUM {
            // Nothing stored: the remainder rides into the next step.
            return Stepped::No;
        }
        if delta > HUGE_QUANTUM {
            // The gap is discarded.
            self.update_time = now;
            return Stepped::No;
        }
        // `CPartArray::Update(delta, NULL)`: the clock and the crossed frames.
        let crossings = self.seq.update_crossings(delta as f32);
        grotate(&mut self.frame, self.omega);
        self.pose(parts);
        // `process_hooks`, after this step's spin and re-pose: the queued hooks of
        // every frame left, `direction` 0 or +1 (`eh.direction`).
        for c in crossings {
            let Some(f) = self.anim.part_frame(c.frame) else {
                continue;
            };
            for h in &f.hooks {
                if h.direction != 0 && h.direction != c.dir {
                    continue;
                }
                // `SetOmegaHook::Execute` → `CPhysicsObj::set_omega(&axis, 1)`; every other
                // hook is the owner's effects record's to run (item TEXV1).
                if let HookPayload::SetOmega { axis } = h.payload {
                    self.omega = axis;
                } else {
                    self.hooks.push(h.clone());
                }
            }
        }
        self.update_time = now;
        Stepped::Posed
    }
}

/// `Frame::grotate(frame, ω)` (§3.18 item 5): nothing when `|ω|² < F_EPSILON²`;
/// else `angle = |ω|` radians — as given, unscaled — about `ω̂`, pre-multiplied:
/// `q := (cos(angle/2), ω̂·sin(angle/2)) ⊗ q`, a turn about the world axis through
/// the object's own origin. The origin is not touched.
pub fn grotate(frame: &mut Frame, omega: [f32; 3]) {
    let w = Vec3::from_array(omega);
    let eps = F_EPSILON as f32;
    if w.length_squared() < eps * eps {
        return;
    }
    let angle = w.length();
    let r = Quat::from_axis_angle(w / angle, angle);
    let [qw, qx, qy, qz] = frame.quat;
    let q = r * Quat::from_xyzw(qx, qy, qz, qw);
    frame.quat = [q.w, q.x, q.y, q.z];
}

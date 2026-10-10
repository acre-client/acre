//! Gravity-bound dynamics have a body: a free-standing object with `GRAVITY_PS`
//! is simulated by the physics tick until it stands (`physics/collision.md`
//! §3.1–§3.2, §3.7, §3.10; `net/messages-inbound.md` §3.7.10 *"the vectors are
//! integrated by the physics tick"*).
//!
//! `world/inventory.md` §3.9: a create with `parent_id == 0` and a position
//! runs `enter_world(pos)` — `collision.md` §3.10: `SetPosition` with
//! `PLACEMENT`, and *"a `SetPosition` onto air leaves the object falling"*.
//! §3.1: the collision body is the setup's sphere list (≤ 2, scaled by
//! `m_scale`), or `dummy_sphere` `{(0,0,0.1), r 0.1}` with no list; step
//! heights `step_up`/`step_down` × `scale.z`, default 0.01 with no setup. §3.2:
//! `calc_acceleration` puts `(0, 0, −9.8)` on a gravity-bound object that is
//! not standing, and `UpdatePhysicsInternal` integrates it every step; §3.5–§3.7
//! land it on the terrain, a cell's own polygons or a cell static (§3.12 —
//! the desk is furniture). **Item NS1 (correcting LG2's U23):** a Setup with no
//! spheres — a cylsphere-only one (the Holtburg sign `0x020006EF`, the Shoushi
//! signs, the Cooking Forge `0x0200124B`) included — NEVER TRANSLATES:
//! `physics/quantum.md` §3.4 Arm A `[uoi.nosphere]` (`GetNumSphere() == 0`, or no
//! part array) adopts the rotation, discards the translation, zeroes
//! `cached_velocity` and never runs `transition`. §3.15.10(a)'s *"one-radius
//! `dummy_sphere` at scale 1.0 when the object has no `CPartArray` or no
//! spheres"* is the TRANSITION's sphere (and `SetPosition`'s, §3.10) —
//! `Body::for_transition` — not the per-quantum move's: LG2 had handed the dummy
//! sphere to the body itself, so a sign the shard creates in the air fell to the
//! ground. Its cylspheres are its geometry as a TARGET, on the shadow list
//! (`acre::shadows`), scaled there (§3.8.1's A/B, `intersects_sphere`).
//!
//! Retail never shows this at login: the server's `0xF748` rest lands before
//! the first frame (`dyn-rest`, `messages-inbound.md` §3.7.6), and a received
//! position goes through `MoveOrTeleport`'s gates ([`Bodies::receive_position`],
//! item MO1: the interpolation queue, or a placement at gates 3 / 5). Our ACE shard sends no
//! rest at all (measured 2026-09-10), so on it this body IS the floating
//! Bruised Apple: created at z 1.5 with `GRAVITY_PS`, retail's own wire says
//! it rests at 0.944 — the sphere's bottom on the desk top at 0.920.
//!
//! The player is not here (`MoveDriver` is his body); a door is not here (it
//! has no gravity of its own and `acre::doors` owns it); a child hangs off
//! its parent (`animation.md` §3.14) and is never simulated on its own.
//!
//! **Item MS1 — a MISSILE is an ordinary object and rides this tick.**
//! `collision.md` §3.14: a thrown weapon / arrow / spell projectile is one
//! `0xF745` carrying `VELOCITY` (and `OMEGA`), `MISSILE_PS`, and NO movement —
//! its create's velocity → `set_velocity` → ACTIVE, and §3.2 integrates the
//! arc. It is admitted here whether or not it carries `GRAVITY_PS` (a
//! zero-velocity gravity stalactite falls; a gravity-less spell projectile
//! flies straight). It seeds the create velocity (never zeroed), applies the
//! create `OMEGA` as a global tumble or noses along its path (`ALIGNPATH`,
//! §3.14.2, `PhysicsObj::missile_*`), path-clips at the first hit (`MISSILE_PS`
//! → `PATH_CLIPPED`, §3.14.3), and on that hit clears `MISSILE|ALIGNPATH|
//! PATHCLIPPED` once, zeroes the velocity, and plays its stored `default_script`
//! if `SCRIPTED_COLLISION_PS` (§3.14.4). The client deletes nothing (§3.14.5).

use std::collections::BTreeMap;

use ac_dat::setup::SetupModel;
use ac_physics::collide::{Body, Landscape, Sphere};
use ac_physics::object::{state_bits, transient};
use ac_physics::PhysicsObj;
use ac_types::Position;
use glam::Vec3;

use crate::motions::PlaceOutcome;

/// Why an object is not simulated.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refusal {
    /// `GRAVITY_PS` clear — nothing to integrate.
    NoGravity,
    /// No Setup record resolves.
    NoSetup,
}

/// One simulated object.
#[derive(Debug)]
pub struct FallingBody {
    pub id: u32,
    pub obj: PhysicsObj,
    scratch: Vec<f64>,
    /// `KnownObject::position_updates` last read — a newer count is one `0xF748`
    /// for [`Bodies::receive_position`] (`MoveOrTeleport`'s gates, item MO1).
    pub placed_at_update: u32,
    /// Ticks the body has been stationary on a walkable (§3.7's contact) —
    /// what a report reads to say "landed".
    pub landed: bool,
    /// Where the body was placed from, and where it came to rest — the two
    /// numbers a live report prints.
    pub placed_z: f32,
    /// **Item MS1** — this body is a MISSILE (`state & MISSILE_PS`): it seeds a
    /// launch velocity, path-clips, and clears its bits on the first hit.
    pub missile: bool,
    /// **Item MS1** — the create's `default_script` (`PScriptType`), played out
    /// of the object's own `PETABLE` on impact when `SCRIPTED_COLLISION_PS`.
    pub default_script: Option<u32>,
    /// **Item MS1** — the missile has hit and cleared its bits (once, §3.14.4).
    pub hit: bool,
    /// **Item OB1** — its placement failed, or its cell is not on the collision
    /// surface: NO cell (`remote-objects.md` §3.5) — `update_object` returns at once,
    /// so it neither falls nor moves until it is placed again. Item OBJM4 (§3.5
    /// PRECISION A·R485): nor is it filed on the surface or drawn (`App::
    /// update_motions_and_bodies`' rows, the dynamics snapshot).
    pub unplaced: bool,
}

/// Every gravity body the client simulates.
#[derive(Default)]
pub struct Bodies {
    bodies: BTreeMap<u32, FallingBody>,
    refused: BTreeMap<u32, Refusal>,
    /// Bodies stepped and moved this tick — and, item OBJM4 (`remote-objects.md` §3.5
    /// PRECISION A·R485), every body a PLACEMENT adopted: the placed spot is the one
    /// position the directory, the filing and the draw read from the placing call on.
    moved: Vec<(u32, Position)>,
    /// **Item OBJM4** — the bodies a placement ran on this tick (adopted or refused), in
    /// order: `objmaint::run`'s cell-list event (`SetPositionInternal`).
    adopted: Vec<u32>,
    /// **Item OBJM4** — bumped whenever a placement flips a body's `unplaced`.
    unplaced_rev: u64,
    /// **Item MS1** — missiles that hit this tick and carry a `default_script`:
    /// `(gid, script)`, for the App to play through the effects world (§3.14.4).
    impacts: Vec<(u32, u32)>,
    /// **Item TOUCH3** — the OTHER objects a gravity body's mirror missile arm handed a
    /// `play_default_script` (§3.15.5); each owes ITS stored `default_script`, resolved by
    /// the App. A gravity body never un-hides and no `collide_object[]` entry is a missile,
    /// so this stays empty — drained each step all the same, never a hold.
    mirror_plays: Vec<u32>,
}

/// **The one body builder for every simulated object** — a gravity body here,
/// a tracked creature (`acre::motions`); the player's is the same law over
/// the human Setup (`Body::player()`, asserted against the DAT). `collision.md`
/// §3.1: the setup's sphere list (≤ 2) scaled by `m_scale`; step heights the
/// setup's × `scale.z`, `0.01` with no setup. A Setup with NO spheres (or no
/// Setup) is a sphere-less body — `GetNumSphere() == 0` — and keeps its EMPTY
/// list: `quantum.md` §3.4 Arm A reads exactly that (item NS1); the
/// `dummy_sphere` of §3.15.10(a) / §3.10 is substituted by `Body::for_transition`
/// where a transition or a placement is built, never here (LG2's U23 put it
/// here, and the Shoushi signs fell).
pub fn body_of(setup: Option<&SetupModel>, scale: f32) -> Body {
    let Some(s) = setup else {
        return Body {
            spheres: Vec::new(),
            ..Body::dummy()
        };
    };
    let spheres: Vec<Sphere> = s
        .spheres
        .iter()
        .take(2)
        .map(|sp| Sphere {
            center: Vec3::from(sp.center) * scale,
            radius: sp.radius * scale,
        })
        .collect();
    Body {
        spheres,
        step_up_height: s.step_up_height * scale,
        step_down_height: s.step_down_height * scale,
    }
}

impl Bodies {
    pub fn new() -> Bodies {
        Bodies::default()
    }

    pub fn len(&self) -> usize {
        self.bodies.len()
    }

    pub fn is_empty(&self) -> bool {
        self.bodies.is_empty()
    }

    pub fn get(&self, id: u32) -> Option<&FallingBody> {
        self.bodies.get(&id)
    }

    pub fn iter(&self) -> impl Iterator<Item = &FallingBody> {
        self.bodies.values()
    }

    pub fn refusal(&self, id: u32) -> Option<Refusal> {
        self.refused.get(&id).copied()
    }

    pub fn forget(&mut self, id: u32) {
        self.bodies.remove(&id);
        self.refused.remove(&id);
    }

    /// Item TOUCH1 — `CPhysicsObj::leave_world`'s first call, `report_collision_end(1)`
    /// (`world/portalspace.md` §8.1.2a's census), on the body about to be forgotten.
    pub fn leave_world(&mut self, id: u32, resolve: &mut dyn FnMut(u32) -> Option<u32>) {
        if let Some(b) = self.bodies.get_mut(&id) {
            b.obj.report_collision_end(true, resolve);
            b.obj.collision_reports.clear();
        }
    }

    /// **Item OBJM3** — the integrated half of [`crate::motions::Motions::
    /// reenter_visibility`]: the lost-cell drain's `prepare_to_enter_world` (U149) and
    /// `SetPosition(m_position, 0x11)` at the body's STORED position (`world/objects.md`
    /// §3.8.1; `physics/collision.md` §3.10 (3)) — the create's placement body.
    pub fn reenter_visibility(
        &mut self,
        id: u32,
        land: &dyn Landscape,
        now: f64,
    ) -> Option<PlaceOutcome> {
        let b = self.bodies.get_mut(&id)?;
        b.obj.prepare_to_enter_world(now);
        // Item OBJM4: a lost body has no cell; a refused re-entry leaves it so.
        let was = b.unplaced;
        b.unplaced = true;
        let pos = b.obj.position;
        let out = Self::place(
            b,
            pos,
            land,
            "Bodies reenter_visibility (the lost-cell drain, SetPosition 0x11)",
        );
        Self::note_placement(
            &mut self.adopted,
            &mut self.moved,
            &mut self.unplaced_rev,
            b,
            was,
            out,
        );
        Some(out)
    }

    /// **Item OBJM4** — one placement's bookkeeping (`remote-objects.md` §3.5 PRECISION
    /// A·R485): an adopted placement's spot goes to the directory on this call (`moved`),
    /// the body is an adopted position for the cell list (`adopted`), and a flipped
    /// `unplaced` moves the snapshot's revision.
    fn note_placement(
        adopted: &mut Vec<u32>,
        moved: &mut Vec<(u32, Position)>,
        unplaced_rev: &mut u64,
        b: &FallingBody,
        was_unplaced: bool,
        out: PlaceOutcome,
    ) {
        if out.placed_cell().is_some() {
            moved.push((b.id, b.obj.position));
        }
        adopted.push(b.id);
        if b.unplaced != was_unplaced {
            *unplaced_rev += 1;
        }
    }

    /// **Item OBJM4** — the body has no cell (its placement refused or never run; §3.5).
    pub fn unplaced(&self, id: u32) -> bool {
        self.bodies.get(&id).is_some_and(|b| b.unplaced)
    }

    /// **Item OBJM4** — the `unplaced` set's revision (a dynamics-snapshot input).
    pub fn unplaced_rev(&self) -> u64 {
        self.unplaced_rev
    }

    /// **Item OBJM4** — the bodies a placement ran on since the last take, in order.
    pub fn take_adopted(&mut self) -> Vec<u32> {
        std::mem::take(&mut self.adopted)
    }

    /// The body's own position (`m_position`), if `id` is a gravity body.
    pub fn position(&self, id: u32) -> Option<Position> {
        self.bodies.get(&id).map(|b| b.obj.position)
    }

    /// **Item OBJM3** — the integrated half of [`crate::motions::Motions::
    /// reenter_repositioned`]: a lost body's `0xF748` takes `MoveOrTeleport`'s gate 3 on its
    /// own call — `prepare_to_enter_world` (U149) and the placement at the received `to`,
    /// consuming the directory's `0xF748` count `updates` (§3.8.1 A·R381 [P]).
    pub fn reenter_repositioned(
        &mut self,
        id: u32,
        to: Position,
        updates: u32,
        land: &dyn Landscape,
        now: f64,
    ) -> Option<PlaceOutcome> {
        let b = self.bodies.get_mut(&id)?;
        b.placed_at_update = updates;
        b.obj.prepare_to_enter_world(now);
        if let Some(i) = b.obj.interp.as_mut() {
            i.stop();
        }
        let was = b.unplaced;
        b.unplaced = true;
        let out = Self::place(
            b,
            to,
            land,
            "Bodies 0xF748 on a lost object (MoveOrTeleport gate 3, SetPositionInternal on the call)",
        );
        Self::note_placement(
            &mut self.adopted,
            &mut self.moved,
            &mut self.unplaced_rev,
            b,
            was,
            out,
        );
        Some(out)
    }

    /// **Item OBJM3** — `store_position(the requested position)` for a lost body whose new
    /// cell is not live (`physics/collision.md` §3.10 (3)); the drain reads it.
    pub fn store_position(&mut self, id: u32, pos: Position) {
        if let Some(b) = self.bodies.get_mut(&id) {
            b.obj.position = pos;
        }
    }

    /// The positions the last [`Bodies::step`] moved, for the directory.
    pub fn take_moved(&mut self) -> Vec<(u32, Position)> {
        std::mem::take(&mut self.moved)
    }

    /// **Item MS1** — the missiles that hit this tick and owe a `default_script`.
    pub fn take_impacts(&mut self) -> Vec<(u32, u32)> {
        std::mem::take(&mut self.impacts)
    }

    /// **Item TOUCH3** — the OTHER objects a gravity body's mirror missile arm owes a
    /// `default_script` play (§3.15.5), oldest first.
    pub fn take_mirror_plays(&mut self) -> Vec<u32> {
        std::mem::take(&mut self.mirror_plays)
    }

    /// **Item RJ1** — `messages-inbound.md` §3.7.10's apply on a gravity body:
    /// `CPhysicsObj::set_velocity(velocity, 1)` (the 50 m/s clamp,
    /// `jumped_this_frame`, ACTIVE) then `set_omega(omega, 1)`, a bare store of
    /// the body's omega (`missile_omega` is `m_omegaVector`, step 14's
    /// `grotate`). Nothing else; the tick integrates them.
    pub fn vector_update(&mut self, id: u32, velocity: Vec3, omega: Vec3) {
        if let Some(b) = self.bodies.get_mut(&id) {
            b.obj.set_velocity(velocity);
            b.obj.missile_omega = omega;
        }
    }

    /// **Item MS1** — is this object a tracked missile in flight?
    pub fn is_missile(&self, id: u32) -> bool {
        self.bodies.get(&id).is_some_and(|b| b.missile && !b.hit)
    }

    /// **Item SCALE1 — `CPhysicsObj::SetScaleStatic(v)` on a gravity body** (a `ScaleHook`,
    /// `physics/animation.md` §3.4.4 type 0): `m_scale` := v and the body read again at it —
    /// `collision.md` §3.1's spheres × `m_scale`, step heights × `scale.z` — through the ONE
    /// builder. `setup` is read only when the scale changed. Returns whether the body is held.
    pub fn set_scale(
        &mut self,
        id: u32,
        scale: f32,
        setup: &mut dyn FnMut() -> Option<SetupModel>,
    ) -> bool {
        let Some(b) = self.bodies.get_mut(&id) else {
            return false;
        };
        if b.obj.scale != scale {
            b.obj.scale = scale;
            b.obj.body = body_of(setup().as_ref(), scale);
        }
        true
    }

    /// A free-standing object seen by the tick: give it a body (once), or
    /// re-place the one it has when the wire sent a newer position.
    /// `position_updates` is the directory's `0xF748` count for the object.
    #[allow(clippy::too_many_arguments)]
    pub fn observe(
        &mut self,
        id: u32,
        state: u32,
        position: Position,
        position_updates: u32,
        scale: f32,
        setup: &mut dyn FnMut() -> Option<SetupModel>,
        friction: Option<f32>,
        elasticity: Option<f32>,
        velocity: Option<[f32; 3]>,
        omega: Option<[f32; 3]>,
        default_script: Option<u32>,
        land: &dyn Landscape,
        now: f64,
        weenie: ac_physics::collide::Weenie,
        teleport_ts: u16,
    ) -> bool {
        if self.bodies.contains_key(&id) {
            // Item MO1: a newer wire position is `Bodies::receive_position`'s —
            // `MoveOrTeleport`'s gates, never a re-place here.
            return true;
        }
        if self.refused.contains_key(&id) {
            return false;
        }
        let missile = state & state_bits::MISSILE != 0;
        if !missile && state & state_bits::GRAVITY == 0 {
            self.refused.insert(id, Refusal::NoGravity);
            return false;
        }
        // The Setup is read once, here — never per tick for a tracked or a
        // refused object.
        let setup = setup();
        let body = body_of(setup.as_ref(), scale);
        let mut obj = PhysicsObj::standing(position, now);
        // Item OB1 — `remote-objects.md` §3.1 step 2 / `collision.md` §3.15.1: the
        // object's own id and weenie BEFORE it is placed, so the placement's object
        // walk skips the mover itself and reads its `OBJECTINFO` bits.
        obj.id = id;
        obj.weenie = weenie;
        // Item DP1 (`movement.md` §3.4): a created object's weenie, not the player's.
        obj.weenie_is_the_player = Some(false);
        obj.state = state;
        obj.scale = scale;
        obj.body = body;
        obj.friction = friction.unwrap_or(ac_physics::collide::consts::DEFAULT_FRICTION);
        obj.elasticity = elasticity.unwrap_or(ac_physics::collide::consts::DEFAULT_ELASTICITY);
        let mut b = FallingBody {
            id,
            obj,
            scratch: Vec::new(),
            placed_at_update: position_updates,
            landed: false,
            placed_z: position.frame.origin.z,
            missile,
            default_script,
            hit: false,
            // Item OBJM4: no cell until the create's placement adopts one (a missile is
            // not placed here — MS1's arm — and keeps its wire cell).
            unplaced: !missile,
        };
        if missile {
            // §3.14.1/§3.14.6: `set_velocity` seeds the launch velocity and
            // makes the object ACTIVE (even at zero velocity, the stalactite);
            // it is AIRBORNE (no contact) and integrates §3.2's arc. `OMEGA`
            // tumbles it, unless `ALIGNPATH` noses it along its path (disjoint).
            b.obj.position = position;
            b.obj.velocity = velocity.map(Vec3::from).unwrap_or(Vec3::ZERO);
            b.obj.missile_align = state & state_bits::ALIGNPATH != 0;
            b.obj.missile_omega = if b.obj.missile_align {
                Vec3::ZERO
            } else {
                omega.map(Vec3::from).unwrap_or(Vec3::ZERO)
            };
            b.obj.transient = transient::ACTIVE;
            b.obj.contact_plane = None;
            b.obj.sliding_normal = None;
            b.obj.calc_acceleration();
        } else {
            let out = Self::place(&mut b, position, land, "Bodies (the create's enter_world)");
            Self::note_placement(
                &mut self.adopted,
                &mut self.moved,
                &mut self.unplaced_rev,
                &b,
                true,
                out,
            );
            // **Item RB2 — `collision.md` §3.10.1 (c) 1**: the create's velocity —
            // `set_description` writes it (step 3, ahead of `enter_world`'s placement, which
            // reads no velocity, `remote-objects.md` §3.2) and the object integrates it every
            // quantum (§3.2): gravity only while not standing, friction while on walkable
            // ground. A create in mid-air with a vertical velocity FALLS at it; one the
            // placement seated rests by §3.2's rest law.
            if let Some(v) = velocity {
                b.obj.velocity = Vec3::from(v);
            }
            // Item GS1 (`collision.md` §3.10.1 "log, per dropped item, the create /
            // 0xF748 stamps and the arm taken"): the create's `update_times[4]`.
            println!(
                "body: {id:#010x} create — teleport_ts {teleport_ts} stored; velocity {:?} (written by set_description, integrated from the placed spot — §3.10.1 (c) 1)",
                velocity
            );
        }
        self.bodies.insert(id, b);
        true
    }

    /// **Item MO1 — one `0xF748` for a simulated body: `CPhysicsObj::MoveOrTeleport`**
    /// (`physics/movement.md` §3.11 "The five gates"; `remote-objects.md` §3.5, §4). A missile
    /// is an ordinary object (`collision.md` §3.14.2: the client integrates the flight, the
    /// `0xF748`s are corrections) and takes the same gates — none is dropped for being a
    /// missile. A repeated read (the update count unchanged) does nothing. Gate 3: no cell →
    /// the teleport arm's placement. Gate 4: `has_contact == 0` → DROPPED. Gate 5:
    /// `player_distance ≥ MAX_PHYSICS_DISTANCE` → `StopInterpolating` + `SetPositionSimple`.
    /// Else `InterpolateTo(pos, IsMovingTo() = 0)` + `ConstrainTo` — the queue is walked by
    /// the body's own quanta (`adjust_offset`, only while `CONTACT`, `quantum.md` A4) and
    /// the fail ladder's blip. **Gates 1–2 (item GS1, `collision.md` §3.10.1 (c) 3):** the
    /// teleport stamp is compared in the directory (`Directory::record_position_update`) —
    /// an OLDER stamp never reaches here; a NEWER one arrives as `teleport_newer` and takes
    /// the teleport arm, `SetPosition(0x1012)`: a placement at the new spot, **no slide**.
    /// The `0xF748`'s velocity is never read for a non-player (§3.10.1 (c) 2).
    #[allow(clippy::too_many_arguments)]
    pub fn receive_position(
        &mut self,
        id: u32,
        position: Position,
        position_updates: u32,
        has_contact: bool,
        teleport_newer: bool,
        teleport_ts: u16,
        land: &dyn Landscape,
    ) {
        let Some(b) = self.bodies.get_mut(&id) else {
            return;
        };
        if b.placed_at_update == position_updates {
            return;
        }
        b.placed_at_update = position_updates;
        let what = if b.missile && !b.hit {
            "missile"
        } else {
            "body"
        };
        let o = position.frame.origin;
        let from = b.obj.position.distance(&position);
        // Gate 2 (a newer teleport stamp) and gate 3 (no cell) share the teleport arm.
        if teleport_newer || b.unplaced {
            let arm = if teleport_newer {
                "Bodies 0xF748 (MoveOrTeleport gate 2, newer teleport stamp)"
            } else {
                "Bodies 0xF748 (MoveOrTeleport gate 3, no cell)"
            };
            if let Some(i) = b.obj.interp.as_mut() {
                i.stop();
            }
            println!(
                "{what}: {id:#010x} 0xF748 teleport_ts {teleport_ts} NEWER → teleport arm, SetPosition(0x1012) at {:#010x} [{:.3} {:.3} {:.3}], {from:.3} m from the body — a snap, no slide{}",
                position.objcell.raw(),
                o.x,
                o.y,
                o.z,
                if b.unplaced { " (no cell)" } else { "" }
            );
            let was = b.unplaced;
            let out = Self::place(b, position, land, arm);
            Self::note_placement(
                &mut self.adopted,
                &mut self.moved,
                &mut self.unplaced_rev,
                b,
                was,
                out,
            );
            return;
        }
        if !has_contact {
            println!(
                "{what}: {id:#010x} 0xF748 teleport_ts {teleport_ts} not newer, has_contact 0 → dropped (MoveOrTeleport gate 4)"
            );
            return;
        }
        // Item RB2 — `quantum.md` §3.1 (A·R380 #351): the object's own `player_distance`, the
        // ctor's FLT_MAX before its first sweep; never a distance computed here.
        let far = b.obj.player_distance;
        if far >= ac_physics::time::MAX_PHYSICS_DISTANCE {
            if let Some(i) = b.obj.interp.as_mut() {
                i.stop();
            }
            let was = b.unplaced;
            let out = Self::place(
                b,
                position,
                land,
                "Bodies 0xF748 (MoveOrTeleport gate 5, >= 96 m)",
            );
            Self::note_placement(
                &mut self.adopted,
                &mut self.moved,
                &mut self.unplaced_rev,
                b,
                was,
                out,
            );
            return;
        }
        let curr = b.obj.position;
        let cell = curr.objcell.raw();
        b.obj.constraint.constrain_to(
            ac_physics::object::start_constraint_distance(false, cell),
            ac_physics::object::max_constraint_distance(false, cell),
        );
        let blip = ac_physics::object::autonomy_blip_distance(false, cell);
        let i = b
            .obj
            .interp
            .get_or_insert_with(ac_physics::interp::Interpolation::new);
        let gate = match i.interpolate_to(&curr, position, false, blip) {
            ac_physics::interp::Received::Reached { apply_heading } => {
                if apply_heading {
                    b.obj.position.frame.set_heading(position.frame.heading());
                }
                "reached"
            }
            ac_physics::interp::Received::Queued => "queued",
            ac_physics::interp::Received::QueuedBlip => "queued-blip",
        };
        println!(
            "{what}: {id:#010x} 0xF748 teleport_ts {teleport_ts} not newer, contact → InterpolateTo {gate} at {:#010x} [{:.3} {:.3} {:.3}], {:.3} m from the body, contact {} — the one retail slide (§3.10.1 (c) 3)",
            position.objcell.raw(),
            o.x,
            o.y,
            o.z,
            curr.distance(&position),
            b.obj.contact()
        );
    }

    /// `SetPosition` PLACEMENT (§3.10 step 4): the position adopted, the
    /// contact evaluated where it stands — onto air leaves it falling. Item OBJM4
    /// (`remote-objects.md` §3.5 PRECISION A·R485): a refused placement writes nothing —
    /// a body with no cell stays with none (`unplaced`), one with a cell keeps it; the
    /// adopted spot is what the caller hands the directory ([`Self::note_placement`]).
    fn place(
        b: &mut FallingBody,
        position: Position,
        land: &dyn Landscape,
        caller: &str,
    ) -> PlaceOutcome {
        // Item RC1 — `physics/remote-objects.md` §3.1 steps 4–5 / §5: every parentless
        // server object's placement is the ONE collision-aware placement (the
        // environment probe with the push-out, the spot and the spiral, the ground
        // snap, the contact seeding) — the creatures' create and every blip alike.
        // Item OB1 — §3.5: a failed placement, or a cell the surface does not hold,
        // leaves NO cell: not falling, not moving, until it is placed again.
        if !crate::motions::cell_held(land, &position) {
            b.obj.position = position;
            b.obj.velocity = Vec3::ZERO;
            b.unplaced = true;
            crate::motions::log_unheld(caller, b.id, b.obj.state, &position);
            return PlaceOutcome::NoCell;
        }
        let rep = b.obj.set_position_simple(position, Some(land));
        crate::motions::log_placement(caller, b.id, b.obj.state, &rep);
        if !rep.free {
            return PlaceOutcome::Refused;
        }
        b.obj.velocity = Vec3::ZERO;
        b.obj.transient = transient::ACTIVE;
        b.obj.contact_plane = None;
        b.obj.sliding_normal = None;
        b.landed = false;
        b.placed_z = b.obj.position.frame.origin.z;
        b.unplaced = false;
        // The placement's contact evaluation is `CheckPositionInternal`'s
        // (§3.10), not a `validate_transition`: §3.7's stationary-fall ladder
        // counts VALIDATIONS that did not land, and a body placed in the air
        // has had none yet. Left counted, the zero-offset placement plus the
        // first falling step — which by §3.2 moves nothing — would reach 2
        // and kill the velocity before the body ever moved.
        b.obj.transient &= !(transient::STATIONARY_FALL
            | transient::STATIONARY_STOP
            | transient::STATIONARY_STUCK);
        b.obj.calc_acceleration();
        PlaceOutcome::Placed(b.obj.position.objcell.raw())
    }

    /// The bodies-only walk the xtask harnesses run (no creatures, no player): every body
    /// through [`Bodies::step_one`] in GUID-bucket order (`collision.md` §3.15.6). Production
    /// never calls it — there each body is an entry of the one sweep (Item SW2,
    /// `Motions::step_sweep`).
    pub fn step(&mut self, now: f64, land: &dyn Landscape) {
        let mut ids = self.ids();
        ids.sort_by_key(|g| (crate::motions::Motions::bucket(*g), *g));
        for id in ids {
            let _ = self.step_one(id, now, land, None);
        }
    }

    /// Is `id` one of the gravity bodies (Item SW2: an entry of the one sweep)?
    pub fn contains(&self, id: u32) -> bool {
        self.bodies.contains_key(&id)
    }

    /// The bodies' ids — the sweep's body entries (Item SW2).
    pub fn ids(&self) -> Vec<u32> {
        self.bodies.keys().copied().collect()
    }

    /// **Item SW2 — one body's `update_object` at its slot of the one sweep**
    /// (`physics/quantum.md` §1 item 1 / §3.0): on `land` as the sweep left it at this slot,
    /// with `player` the player's position at this slot. Returns where it stood before and
    /// after and its velocity; `None` when it was not stepped (no cell, a step error).
    pub fn step_one(
        &mut self,
        id: u32,
        now: f64,
        land: &dyn Landscape,
        player: Option<Position>,
    ) -> Option<(Position, Position, Vec3)> {
        let b = self.bodies.get_mut(&id)?;
        {
            // Item OB1 — §3.5: no cell, `update_object` returns at once.
            if b.unplaced {
                return None;
            }
            let before = b.obj.position;
            let placements = b.obj.placements;
            let was_missile = b.obj.state & state_bits::MISSILE != 0;
            // QM1 (`quantum.md` §3.1): the gates, the player vector and
            // `set_active(1)` every sweep — a resting item is re-activated and
            // deactivates itself again in `UpdatePhysicsInternal`'s rest arm.
            b.obj.update_object_gates(player.as_ref(), now, true);
            if b.obj
                .update_object_with(now, &mut b.scratch, Some(land), |_, _, _| Ok(()))
                .is_err()
            {
                return None;
            }
            // Item TOUCH1: its collision reports (§3.7.1) go to no slot — dropped here.
            b.obj.collision_reports.clear();
            // Item MO1: the quantum's placement is §5's blip (the fail ladder).
            if b.obj.placements != placements {
                if let Some(pl) = b.obj.last_placement {
                    crate::motions::log_placement(
                        "the quantum's blip (Bodies, SetPositionSimple 0x1012)",
                        b.id,
                        b.obj.state,
                        &pl,
                    );
                }
            }
            // **Item TOUCH2** (§3.14.4): the folded `DoCollision` body's
            // `play_default_script` calls — from step 23's environment report or a
            // missile's Atk report, each under the body's own `SCRIPTED_COLLISION_PS` —
            // owe its stored `default_script`, one play per call.
            let plays = b.obj.take_default_script_plays();
            if let Some(sc) = b.default_script {
                for _ in 0..plays {
                    self.impacts.push((b.id, sc));
                }
            }
            // Item TOUCH3: the mirror's missile arm plays the OTHER's script (§3.15.5).
            self.mirror_plays
                .extend(b.obj.take_mirror_default_script_plays());
            // **Item MS1 — first contact** (§3.14.4): the report that stopped a
            // flying missile cleared `MISSILE|ALIGNPATH|PATHCLIPPED` (inside the gated
            // `report_environment_collision` / `report_object_collision`, item TOUCH2);
            // the spent body then zeroes its velocity (`INELASTIC_PS`), keeps `GRAVITY`
            // and behaves as an ordinary body (falls, settles); the client deletes nothing.
            if b.missile && !b.hit && was_missile && b.obj.state & state_bits::MISSILE == 0 {
                b.obj.velocity = Vec3::ZERO;
                b.obj.missile_omega = Vec3::ZERO;
                b.obj.calc_acceleration();
                b.hit = true;
            }
            let standing = b.obj.on_walkable() && b.obj.velocity.length_squared() <= 0.0;
            if standing {
                b.landed = true;
            }
            let after = b.obj.position;
            let vel = b.obj.velocity;
            if after.objcell != before.objcell || after.frame.origin != before.frame.origin {
                self.moved.push((b.id, after));
            }
            Some((before, after, vel))
        }
    }
}

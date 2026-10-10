//! Item DE1 — a `CreatureMode` viewport's particles (`ui/widgets.md` §4.7.2, A·R349): the
//! paperdoll, the examine avatar and the creator view carry their model's Setup
//! `default_script` emitters, simulated by the world's [`EffectsWorld`] and drawn through the
//! world's emitter objects ([`particle_dyn_scene`], [`particle_part_terms`]) in the scene's own
//! renderer. Nothing here is a second particle system: it is the viewport's scene holding
//! the same objects.
//!
//! - **The plays.** `makeObject(setup, 0, 1)` → `InitDefaults` plays the Setup's
//!   `default_script_id` once; `makeObject(const CPhysicsObj*)` (the paperdoll's and the
//!   examine avatar's copy) then plays it a SECOND time, queued behind the first
//!   ([`ModelMade::Copy`]). The creator's model is a plain `makeObject(s, 0, 1)`
//!   ([`ModelMade::Setup`]). The copy takes nothing from the source's children or effects.
//! - **The flag.** `m_bExaminationObject` is set on the model (`MorphToExistingObject`, or
//!   `gmCG3DView::Update` step 5) and reaches each emitter through `set_parent`, so the
//!   emitter is filed in the scene's id-less cell and `ShouldDrawParticles` never culls it.
//! - **The tick.** `CreatureMode::Render` → `update_position` on every scene object, once per
//!   drawn frame: `MIN_QUANTUM ≤ Δt ≤ HUGE_QUANTUM` (`Δt = Timer::cur_time − update_time`) runs
//!   `UpdateScripts` / `UpdateParticles` on `PhysicsTimer::curr_time = Timer::cur_time`; a gap
//!   past `HUGE_QUANTUM` only resets `update_time`.
//! - **The draw.** `Render` sets `degrades_disabled`, so `UpdateObjCell` picks level 0 and its
//!   mode — a billboard for these sprites — aimed at the scene camera.

use crate::particles::{Change, EffectsWorld, OwnerPose};
use crate::play::effects::{particle_dyn_scene, particle_part_terms, OwnerUpload};
use crate::scene::Dats;
use ac_dat::setup::Frame;
use ac_physics::time::{HUGE_QUANTUM, MIN_QUANTUM};
use ac_render::statics::StaticsRenderer;
use ac_types::position::Position;
use ac_types::{DataId, LandcellId};
use glam::{Mat4, Vec3};
use std::collections::HashMap;

/// The viewport's model in its own [`EffectsWorld`] — the scene holds one object with effects.
const MODEL_KEY: u32 = 1;

/// Synthetic keys for the emitters' objects — never a server gid.
const EMITTER_KEY_BASE: u32 = 0xFFFD_0000;

/// How the viewport's model was made (`ui/widgets.md` §4.7.2 (1)).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModelMade {
    /// `makeObject(setup, 0, 1)`: `InitDefaults` plays the default script once (the creator).
    Setup,
    /// `makeObject(const CPhysicsObj*)`: the same, then `play_script_internal(default_script)`
    /// again after `MorphToExistingObject` (the paperdoll, the examine avatar).
    Copy,
}

/// One emitter's object in the viewport's renderer.
#[derive(Debug, Clone, Copy)]
struct EmitterObject {
    object: usize,
    slots: usize,
}

/// A viewport model's scripts and particles.
pub struct ViewEffects {
    effects: EffectsWorld,
    objects: HashMap<(u32, u32), EmitterObject>,
    /// `CPhysicsObj::update_time`.
    update_time: f64,
    next_key: u32,
    parts: Vec<(Mat4, Mat4)>,
    visible: Vec<(bool, f32)>,
    /// **Item UT1** — the model's sound hooks this tick fired (`widgets.md` §4.7.2: they play,
    /// with the `SoundManager` listener swapped to the scene camera); drained by the App.
    sounds: Vec<crate::particles::HookSound>,
    /// **Item TEXV1** — the model's hook 23 / 24 registrations this tick `(GfxObj, u, v)`
    /// (`physics/animation.md` §3.4.5: into the ONE process registry, which the owner
    /// holds); drained with [`Self::take_tex_velocities`].
    tex_velocities: Vec<(DataId, f32, f32)>,
    /// The model Setup's part GfxObjs (`part→gfxobj[0]->id`) — the registry's keys.
    part_gfx: Vec<DataId>,
    /// **Item SCALE1** — the model's `m_scale` as a `ScaleHook` of its own scripts last wrote
    /// it (`Change::Scale` on `MODEL_KEY`, `physics/animation.md` §3.4.4 type 0); `None`
    /// until one fires. The owner ([`crate::play::doll::Doll::prepare`]) composes the clone
    /// at it.
    model_scale: Option<f32>,
}

impl ViewEffects {
    /// Item TEXV1: the hook 23 / 24 registrations fired since the last drain.
    pub fn take_tex_velocities(&mut self) -> Vec<(DataId, f32, f32)> {
        std::mem::take(&mut self.tex_velocities)
    }

    /// The sound hooks fired since the last drain (item UT1).
    pub fn take_sounds(&mut self) -> Vec<crate::particles::HookSound> {
        std::mem::take(&mut self.sounds)
    }

    /// The model made at `now` (`Timer::cur_time`): its Setup's `default_script_id` played as
    /// `made` says, and `m_bExaminationObject` set. A Setup with no default script makes an
    /// empty set.
    pub fn new(dats: &mut Dats, setup: u32, made: ModelMade, now: f64) -> ViewEffects {
        let mut effects = EffectsWorld::new();
        let part_gfx = dats
            .setup(DataId::new(setup))
            .map(|s| s.parts.clone())
            .unwrap_or_default();
        let script = dats
            .setup(DataId::new(setup))
            .and_then(|s| s.default_script)
            .map(|d| d.raw())
            .filter(|d| *d != 0);
        if let Some(did) = script {
            let mut portal = dats.portal();
            effects.object_created(&mut portal, MODEL_KEY, Some(did), now);
            if made == ModelMade::Copy {
                effects.play_script(&mut portal, MODEL_KEY, did, now);
            }
            effects.set_examination(MODEL_KEY);
        }
        ViewEffects {
            effects,
            objects: HashMap::new(),
            update_time: now,
            next_key: 0,
            parts: Vec::new(),
            visible: Vec::new(),
            sounds: Vec::new(),
            tex_velocities: Vec::new(),
            part_gfx,
            model_scale: None,
        }
    }

    /// Whether the scene has anything that changes from one draw to the next — a script
    /// still queued, an emitter alive, or an `FPHook` ramp still running on the model's
    /// translucency (item CLONE1).
    pub fn is_live(&self) -> bool {
        self.effects
            .objects
            .values()
            .any(|o| !o.scripts.is_empty() || !o.emitters.is_empty() || !o.fp_hooks.is_empty())
    }

    /// Item CLONE1 (U81) — `MorphToExistingObject(src)`'s translucency run on the copy
    /// (`render/camera.md` §3.7.1 item 2 (e)): both words from the source's floor, then the
    /// `!= 0.0 → max → push` tail over the model's `parts` parts. The paperdoll's and the
    /// examine avatar's model only ([`ModelMade::Copy`]).
    pub fn morph_to_existing_object(&mut self, src_floor: f32, src_scale: f32, parts: usize) {
        self.effects.resize_parts(MODEL_KEY, parts);
        self.effects
            .morph_to_existing_object(MODEL_KEY, src_floor, src_scale);
    }

    /// Item SCALE1 — the model's `m_scale` as its own `ScaleHook` last wrote it; `None` while
    /// none has (the morph's copy of the source stands).
    pub fn model_scale(&self) -> Option<f32> {
        self.model_scale
    }

    /// The model's part terms `(translucency, NoDraw)` as its record holds them — the
    /// morph's push and every later translucency hook of its own scripts — sized to `parts`.
    /// `None` while the model has no record (the constructor's state: nothing to push).
    pub fn model_part_terms(&mut self, parts: usize) -> Option<Vec<(f32, bool)>> {
        self.effects.appearance(MODEL_KEY)?;
        self.effects.resize_parts(MODEL_KEY, parts);
        let a = self.effects.appearance(MODEL_KEY)?;
        Some(
            a.parts
                .iter()
                .map(|p| (p.translucency, p.no_draw))
                .collect(),
        )
    }

    /// Item CLONE2 — the model's part `(luminosity, diffuse)` as its record holds them: what
    /// hook types 3–6 of its own scripts wrote (`physics/animation.md` §3.4.4), sized to
    /// `parts` — the world's `push_appearances` reads the same two fields. `None` while the
    /// model has no record.
    pub fn model_part_lighting(&mut self, parts: usize) -> Option<Vec<(f32, f32)>> {
        self.effects.appearance(MODEL_KEY)?;
        self.effects.resize_parts(MODEL_KEY, parts);
        let a = self.effects.appearance(MODEL_KEY)?;
        Some(a.parts.iter().map(|p| (p.luminosity, p.diffuse)).collect())
    }

    /// The emitters alive now: `(id, part_index, the emitter object's origin, live motes)` —
    /// what a check prints.
    pub fn emitters(&self) -> Vec<(u32, i32, [f32; 3], u32)> {
        self.effects
            .emitters()
            .map(|(_, e)| (e.id, e.part_index, e.frame.origin, e.num_particles()))
            .collect()
    }

    /// `CreatureMode::Render`'s `update_position` for the model, then its emitters' objects
    /// posed in `renderer`. `frame` is the model's frame and `parts` its parts' posed frames
    /// (both in the scene's cell 0); `now` is `Timer::cur_time`.
    #[allow(clippy::too_many_arguments)]
    pub fn update(
        &mut self,
        dats: &mut Dats,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        renderer: &mut StaticsRenderer,
        now: f64,
        frame: Frame,
        parts: &[Frame],
    ) {
        let dt = now - self.update_time;
        if dt > HUGE_QUANTUM {
            self.update_time = now;
        } else if dt >= MIN_QUANTUM {
            self.update_time = now;
            let poses = HashMap::from([(
                MODEL_KEY,
                OwnerPose {
                    cell: 0,
                    frame,
                    parts: parts.to_vec(),
                    // Unread: the examination flag answers `ShouldDrawParticles` first.
                    viewer_distance: 0.0,
                    cell_in_view: Some(true),
                },
            )]);
            let changes = {
                let mut portal = dats.portal();
                self.effects.tick(&mut portal, now, now, &poses)
            };
            for c in changes {
                self.apply(dats, device, queue, renderer, frame, c);
            }
        }
        for (&(gid, id), eo) in &self.objects {
            let Some(e) = self
                .effects
                .objects
                .get(&gid)
                .and_then(|o| o.emitters.get(&id))
            else {
                continue;
            };
            particle_part_terms(e, eo.slots, &mut self.parts, &mut self.visible);
            renderer.set_particle_object(
                device,
                queue,
                eo.object,
                &self.parts,
                e.frame.origin,
                &self.visible,
            );
        }
    }

    fn apply(
        &mut self,
        dats: &mut Dats,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        renderer: &mut StaticsRenderer,
        frame: Frame,
        c: Change,
    ) {
        match c {
            Change::EmitterCreated {
                gid,
                id,
                sprite,
                max_particles,
            } => {
                self.add_object(
                    dats,
                    device,
                    queue,
                    renderer,
                    frame,
                    (gid, id),
                    sprite,
                    max_particles,
                );
            }
            Change::EmitterDestroyed { gid, id } => {
                if let Some(eo) = self.objects.remove(&(gid, id)) {
                    renderer.remove_object(eo.object);
                }
            }
            // Item UT1 — `widgets.md` §4.7.2: `CreatureMode::Render` swaps the `SoundManager`
            // listener to the scene camera around `update_position`, so the hook PLAYS — held
            // here for the App, which owns the sound manager (`App::play_viewport_sounds`).
            Change::Sound { sound, .. } => self.sounds.push(sound),
            // Item TEXV1 — hook 23 / 24 on the model: every part's GfxObj, or the one, for the
            // process registry (the owner drains it; `physics/animation.md` §3.4.5).
            Change::TextureVelocity { part, u, v, .. } => match part {
                None => self
                    .tex_velocities
                    .extend(self.part_gfx.iter().map(|g| (*g, u, v))),
                Some(p) => {
                    if let Some(g) = self.part_gfx.get(p as usize) {
                        self.tex_velocities.push((*g, u, v));
                    }
                }
            },
            // Item RW1: the viewport draws its emitter object whole (no cell lists).
            Change::PartShadow { .. } => {}
            // Item SCALE1 — hook type 0 on the model: `SetScaleStatic(v)` — its `m_scale`
            // (the owner's word a later ramp starts from, and what the owner composes the
            // clone at); its part array is the owner's renderer (`Doll::prepare`).
            Change::Scale { scale, .. } => {
                self.model_scale = Some(scale);
                if let Some(a) = self.effects.appearance(MODEL_KEY) {
                    let mut owner = a.owner;
                    owner.scale = scale;
                    self.effects.set_owner(MODEL_KEY, owner);
                }
            }
        }
    }
}

impl ViewEffects {
    /// `ParticleEmitter::SetInfo` → `makeParticleObject` (`render/particles.md` §3.3) in the
    /// viewport's renderer: the world's emitter object, filed in the scene's cell —
    /// `recalc_cross_cells`' id-0 arm gives it ONE shadow there.
    #[allow(clippy::too_many_arguments)]
    fn add_object(
        &mut self,
        dats: &mut Dats,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        renderer: &mut StaticsRenderer,
        frame: Frame,
        (gid, id): (u32, u32),
        sprite: u32,
        max_particles: u32,
    ) {
        let owner = OwnerUpload {
            objcell: 0,
            frame,
            cells: vec![0],
        };
        self.next_key = self.next_key.wrapping_add(1);
        let key = EMITTER_KEY_BASE | (self.next_key & 0xFFFF);
        let (built, degrade) =
            match particle_dyn_scene(dats, &owner, sprite, max_particles, key, None, None) {
                Ok(b) => b,
                Err(e) => {
                    println!("viewport emitter {id:#x}: {e}");
                    return;
                }
            };
        self.effects.set_degrade_distance(gid, id, degrade);
        let object = renderer.next_object();
        renderer.add_scene(device, queue, &built.scene);
        renderer.set_object_particle(object, true);
        let slots = max_particles.max(1) as usize;
        for part in 0..slots {
            renderer.set_part_nodraw(object, part, true);
        }
        self.objects
            .insert((gid, id), EmitterObject { object, slots });
    }

    /// The same model drawn by a NEW renderer (this client rebuilds a viewport's renderer when
    /// the model's appearance or the rect changes; retail keeps the one object and re-dresses
    /// it): every live emitter's object filed again, the simulation untouched.
    pub fn rebind(
        &mut self,
        dats: &mut Dats,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        renderer: &mut StaticsRenderer,
        frame: Frame,
    ) {
        self.objects.clear();
        let live: Vec<(u32, u32, u32, u32)> = self
            .effects
            .emitters()
            .map(|(gid, e)| (gid, e.id, e.sprite(), e.max_particles() as u32))
            .collect();
        for (gid, id, sprite, max_particles) in live {
            self.add_object(
                dats,
                device,
                queue,
                renderer,
                frame,
                (gid, id),
                sprite,
                max_particles,
            );
        }
    }
}

/// `DrawObjCellForDummies` → `UpdateObjCell` for a viewport's scene: every slot re-measured
/// from the scene camera with `degrades_disabled` set (`CreatureMode::Render`), so each part
/// takes level 0 and that level's mode — a billboard for a sprite — then the draw frames
/// written.
pub fn update_viewport_degrades(renderer: &mut StaticsRenderer, queue: &wgpu::Queue, eye: Frame) {
    let [w, x, y, z] = eye.quat;
    let o = Vec3::from(eye.origin);
    let viewer = Position::new(
        LandcellId(0),
        ac_types::frame::Frame::new(o, ac_types::frame::Quat::new(w, x, y, z))
            .unwrap_or_else(|| ac_types::frame::Frame::from_origin(o)),
    );
    renderer.update_degrades(&viewer, &ac_render::lod::Lod::default().frame(true));
    renderer.flush_draw_frames(queue);
}

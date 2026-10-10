//! **Item WX3 — the sky objects' scripts** (`render/particles.md` §3.10, `render/sky.md`
//! §3.13). A sky Setup is made by `GameSky::MakeObject` → `makeObject(did, 0, 0)` — a
//! STATIC — whose `InitDefaults` plays the Setup's `default_script_id` (the SkyObject's
//! `default_pes_object` names the same script and is never read). The object is ticked by
//! the static-animating walk, not the object table: here, the one `EffectsWorld` tick, on
//! the same physics quantum, under an owner key of its own. Its emitters are CHILDREN filed
//! in the SKY cell: their particles are drawn by the sky passes — pass 0 through the
//! parent's child list, pass 1 through the after-cell's part list — never by the world's
//! lists ([`crate::worldframe::SkyParticle`]).

use crate::particles::{max_degrade_distance, Change, OwnerPose};
use crate::play::app::App;
use crate::worldframe::{SkyParticle, SkyParticles};
use ac_dat::setup::Frame;
use ac_types::position::get_block_offset;
use ac_types::DataId;
use ac_world::block::{StaticKind, StaticPlacement};
use glam::{Quat, Vec3};
use std::collections::HashMap;

/// **Item SC1 — the sky cells' key** (`render/pipeline.md` §3.10.6.1(g.1), `render/particles.md`
/// §3.10 item 3): the DataId both sky cells hold. Born **0** in the process and never reset
/// between worlds; its ONE writer is `GameSky::UpdatePosition`, reached only through
/// `set_viewer` while the landscape is loaded and the sky exists ([`App::sky_set_viewer`]),
/// and `TeleportPlayer` ([`App::sky_teleport`]). Every sky card copies it at its emission
/// (`AddPartToShadowCells`).
static SKY_CELL_KEY: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

/// The sky cells' key as the last `UpdatePosition` left it (0 before the process's first).
pub fn sky_cell_key() -> u32 {
    SKY_CELL_KEY.load(std::sync::atomic::Ordering::Relaxed)
}

/// Synthetic owner keys for sky objects in the one `EffectsWorld` — never a server gid,
/// never a static's ([`crate::play::effects::STATIC_KEY_BASE`]) or an emitter object's.
pub const SKY_KEY_BASE: u32 = 0xFFFD_0000;

/// Is `key` a sky object's owner key?
pub fn is_sky_key(key: u32) -> bool {
    key & 0xFFFF_0000 == SKY_KEY_BASE
}

/// One live emitter of a sky object's.
#[derive(Debug, Clone)]
pub struct SkyEmitter {
    /// Which creation this is: a re-created emitter id is a new generation.
    pub generation: u64,
    pub sprite: u32,
    /// Per slot, the particle's emission ([`crate::particles::Particle::serial`]) and the
    /// sky cells' KEY it was stamped with — `AddPartToShadowCells` writes
    /// `part.pos.objcell_id := [[obj + 0x90] + 0x28]` at emission, and
    /// `set_cell_id_recursive` never re-stamps an emitter's parts (§3.10 item 3,
    /// `pipeline.md` §3.10.6.1(g.1) item 1), so a particle is drawn — and tested by the
    /// cone — relative to that id for its life (item SC1).
    births: Vec<Option<(u64, u32)>>,
}

/// The sky's half of the script host.
#[derive(Debug, Clone, Default)]
pub struct SkyEffects {
    /// A sky object (by `CelestialObject::serial`) → its owner key.
    pub key_of: HashMap<u64, u32>,
    /// The inverse.
    pub serial_of: HashMap<u32, u64>,
    next_key: u32,
    /// Every live emitter of a sky object, by `(owner key, emitter id)`.
    pub emitters: HashMap<(u32, u32), SkyEmitter>,
    next_generation: u64,
    /// A sky Setup's part frames (its own, `makeObject` at identity), per DID.
    part_frames: HashMap<u32, Vec<Frame>>,
    /// A sprite GfxObj's `GetMaxDegradeDistance`, per DID.
    degrade: HashMap<u32, f32>,
    /// The particle slots, for the sky passes — item RW5: written on the sweep (and on a
    /// change of the viewer's block), never per frame.
    pub particles: SkyParticles,
    /// **Item RW5** — the viewer's landblock the last write carried the slots into.
    pub drawn_block: u32,
}

impl App {
    /// **The sky's `makeObject` → `InitDefaults`** (§3.10 item 1): every live sky Setup
    /// whose Setup carries a `default_script_id` gets an owner key and plays it at its
    /// make; a sky object `CreateDeletePhysicsObjects` destroyed (a rollover's tail, a
    /// weather flip, a re-make) leaves with its particles, scripts and hooks
    /// (`CPhysicsObj::Destroy`, item 8). A re-made object is a new serial, so its script
    /// replays from t 0 (§3.13).
    pub fn sky_effects_diff(&mut self) {
        let now = self.now();
        let live: Vec<(u64, u32)> = self
            .atmos
            .lscape_time
            .sky
            .objects
            .iter()
            .flatten()
            .filter(|o| ac_dat::did::divine_type(o.gfx) == ac_dat::did::DB_TYPE_SETUP)
            .map(|o| (o.serial, o.gfx.raw()))
            .collect();
        let gone: Vec<u64> = self
            .sky_fx
            .key_of
            .keys()
            .filter(|s| !live.iter().any(|(l, _)| l == *s))
            .copied()
            .collect();
        for serial in gone {
            let Some(key) = self.sky_fx.key_of.remove(&serial) else {
                continue;
            };
            self.sky_fx.serial_of.remove(&key);
            for c in self.effects.object_left(key) {
                self.apply_effect_change(c);
            }
            println!(
                "sky-fx: sky object #{serial} ({key:#010x}) destroyed — its scripts and particles with it"
            );
        }
        for (serial, setup) in live {
            if self.sky_fx.key_of.contains_key(&serial) {
                continue;
            }
            let Some(script) = self.default_script_of(setup) else {
                continue;
            };
            self.sky_fx.next_key = self.sky_fx.next_key.wrapping_add(1);
            let key = SKY_KEY_BASE | (self.sky_fx.next_key & 0xFFFF);
            self.sky_fx.key_of.insert(serial, key);
            self.sky_fx.serial_of.insert(key, serial);
            println!(
                "sky-fx: sky object #{serial} (setup {setup:#010x}) InitDefaults plays its default script {script:#010x} at t={now:.3} — the static-animating walk ({key:#010x})"
            );
            self.init_defaults_play(key, script, now);
        }
    }

    /// A sky object's frames THIS tick (§3.10 items 3–4): `GameSky::UpdatePosition`'s
    /// origin (`render/sky.md` §3.4(b)) with the sky tick's quaternion, in the VIEWER's
    /// cell (the sky cell is re-keyed to it every viewer update); the parts through the
    /// Setup's own frames; `CYpt` from the viewer; `IsInView` the constant 1 (the sky
    /// cell is a `CEnvCell`).
    pub fn sky_owner_pose(&mut self, key: u32) -> Option<OwnerPose> {
        let serial = *self.sky_fx.serial_of.get(&key)?;
        let o = self
            .atmos
            .lscape_time
            .sky
            .objects
            .iter()
            .flatten()
            .find(|o| o.serial == serial)?
            .clone();
        let cam_pos = self.cam.pos;
        let f = ac_world::sky::update_position(&o, cam_pos);
        let q = f.quat();
        let oq = Quat::from_xyzw(q.x, q.y, q.z, q.w);
        let oo = f.origin;
        let frame = Frame {
            origin: oo.to_array(),
            quat: [q.w, q.x, q.y, q.z],
        };
        let parts = self
            .sky_part_frames(o.gfx.raw())
            .iter()
            .map(|p| {
                let pq = Quat::from_xyzw(p.quat[1], p.quat[2], p.quat[3], p.quat[0]);
                let wq = oq * pq;
                Frame {
                    origin: (oo + oq * Vec3::from_array(p.origin)).to_array(),
                    quat: [wq.w, wq.x, wq.y, wq.z],
                }
            })
            .collect();
        Some(OwnerPose {
            cell: self.cam.cell,
            frame,
            parts,
            viewer_distance: (oo - cam_pos).length(),
            cell_in_view: Some(true),
        })
    }

    /// A sky Setup's part frames at identity, read once per DID.
    fn sky_part_frames(&mut self, setup: u32) -> Vec<Frame> {
        if let Some(v) = self.sky_fx.part_frames.get(&setup) {
            return v.clone();
        }
        let placement = StaticPlacement {
            did: DataId::new(setup),
            kind: StaticKind::Setup,
            cell: 0,
            frame: Frame::IDENTITY,
        };
        let v: Vec<Frame> = {
            let d = self.dats.parts_mut();
            d.mesh_cache.instantiate(d.portal, &placement)
        }
        .map(|i| i.parts.iter().map(|p| p.frame).collect())
        .unwrap_or_default();
        self.sky_fx.part_frames.insert(setup, v.clone());
        v
    }

    /// [`App::apply_effect_change`]'s arm for a sky object's emitter (§3.10 item 3): the
    /// emitter child joins the SKY cell — nothing is uploaded to the world's lists; the
    /// sky passes build its particle slots. The sprite's degrade record gives it its
    /// `degrade_distance` (§3.3, `GetMaxDegradeDistance`).
    pub fn sky_effect_change(&mut self, c: Change) {
        match c {
            // Routed to `App::play_hook_sound` (item SN2) / `App::set_texture_velocity` (item
            // TEXV1) / `App::set_object_scale` (item SCALE1; a sky key: `04-DERIVED.md` U197)
            // before this arm.
            Change::Sound { .. } | Change::TextureVelocity { .. } | Change::Scale { .. } => {}
            // Item RW1: a sky emitter's slots are drawn by the sky passes from the emitter
            // itself (§3.10 item 4) — no world cell list holds them.
            Change::PartShadow { .. } => {}
            Change::EmitterCreated {
                gid,
                id,
                sprite,
                max_particles,
            } => {
                let degrade = self.sky_sprite_degrade(sprite);
                self.effects.set_degrade_distance(gid, id, degrade);
                self.sky_fx.next_generation += 1;
                let generation = self.sky_fx.next_generation;
                println!(
                    "sky-fx: emitter {id:#x} on {gid:#010x} (sky object #{}) at t={:.3}: sprite {sprite:#010x}, {max_particles} slots, degrade {degrade:.1} m",
                    self.sky_fx.serial_of.get(&gid).copied().unwrap_or(0),
                    self.now()
                );
                self.sky_fx.emitters.insert(
                    (gid, id),
                    SkyEmitter {
                        generation,
                        sprite,
                        births: Vec::new(),
                    },
                );
            }
            Change::EmitterDestroyed { gid, id } => {
                if self.sky_fx.emitters.remove(&(gid, id)).is_some() {
                    println!(
                        "sky-fx: emitter {id:#x} on {gid:#010x} deleted at t={:.3}",
                        self.now()
                    );
                }
            }
        }
    }

    fn sky_sprite_degrade(&mut self, sprite: u32) -> f32 {
        if let Some(d) = self.sky_fx.degrade.get(&sprite) {
            return *d;
        }
        let placement = StaticPlacement {
            did: DataId::new(sprite),
            kind: StaticKind::GfxObj,
            cell: 0,
            frame: Frame::IDENTITY,
        };
        let d = {
            let d = self.dats.parts_mut();
            d.mesh_cache.instantiate(d.portal, &placement)
        }
        .ok()
        .and_then(|i| {
            i.parts
                .first()
                .map(|p| max_degrade_distance(p.degrade.as_deref()))
        })
        .unwrap_or_else(|| max_degrade_distance(None));
        self.sky_fx.degrade.insert(sprite, d);
        d
    }

    /// The sky particle slots (`render/particles.md` §3.6's per-part state: frame, uniform
    /// scale, translucency; a free slot, a culled emitter or `t == 1.0` NoDraw), each carried
    /// into the viewer's block from the id it was STAMPED with at emission — the sky cells'
    /// key then, [`sky_cell_key`] — through `get_block_offset`, its zero-id arm included
    /// (`pipeline.md` §3.10.6.1(g) item 3, (g.1) items 1 and 5, item SC1). **Item RW5**
    /// (`render/pipeline.md` §3.10.9 (f) 5): the particles' writes are the ≤ 30 Hz sweep's,
    /// so this runs on a sweep — and when the viewer's block changes, the one input of the
    /// carry that moves between sweeps — never per frame.
    pub fn update_sky_particle_draws(&mut self) {
        let viewer_cell = self.cam.cell;
        let sky_key = sky_cell_key();
        let mut draws = Vec::new();
        let SkyEffects {
            emitters,
            serial_of,
            ..
        } = &mut self.sky_fx;
        for (&(key, id), em) in emitters.iter_mut() {
            let Some(&owner) = serial_of.get(&key) else {
                continue;
            };
            let Some(e) = self
                .effects
                .objects
                .get(&key)
                .and_then(|o| o.emitters.get(&id))
            else {
                continue;
            };
            let slots = e.slots();
            em.births.resize(slots.len(), None);
            for (i, slot) in slots.iter().enumerate() {
                let mut draw = SkyParticle {
                    owner,
                    emitter: id,
                    generation: em.generation,
                    slot: i,
                    sprite: DataId::new(em.sprite),
                    frame: Frame::IDENTITY,
                    scale: 1.0,
                    trans: 1.0,
                    visible: false,
                };
                match slot {
                    Some(p) => {
                        let born = match em.births[i] {
                            Some((serial, c)) if serial == p.serial => c,
                            _ => {
                                em.births[i] = Some((p.serial, sky_key));
                                sky_key
                            }
                        };
                        let shift = get_block_offset(viewer_cell, born);
                        draw.frame = Frame {
                            origin: (Vec3::from_array(p.frame.origin) + shift).to_array(),
                            quat: p.frame.quat,
                        };
                        draw.scale = p.scale;
                        draw.trans = p.trans;
                        draw.visible = !e.no_draw && p.trans < 1.0;
                    }
                    None => em.births[i] = None,
                }
                draws.push(draw);
            }
        }
        draws.sort_by_key(|d| (d.owner, d.emitter, d.slot));
        self.sky_fx.particles = SkyParticles {
            sweep: self.sky_fx.particles.sweep + 1,
            parts: std::sync::Arc::new(draws),
        };
        self.sky_fx.drawn_block = viewer_cell >> 16;
    }

    /// **Item RW5** — the sky's particle slots emptied (no effects object left), as one write.
    pub fn clear_sky_particles(&mut self) {
        if !self.sky_fx.particles.parts.is_empty() {
            self.sky_fx.particles = SkyParticles {
                sweep: self.sky_fx.particles.sweep + 1,
                parts: std::sync::Arc::new(Vec::new()),
            };
        }
    }

    /// Item SC1 — the sky cells' keying armed (split from the slots' write by item RW5: it
    /// is per frame, the slots are the sweep's).
    pub fn arm_sky_key(&mut self) {
        // Item SC1 — `pipeline.md` §3.10.6.1(g.1) item 3: a world's sky is built, and its
        // first cards stamped, before the world's first keying; from the end of the first
        // frame the sky holds objects, `set_viewer` keys it. [DERIVED — retail's first keying
        // came ~892 frames after the stamps (its world draw starts later); this keys on the
        // stamps' own frame. Only a card emitted inside that gap could differ]
        if self
            .atmos
            .lscape_time
            .sky
            .objects
            .iter()
            .flatten()
            .next()
            .is_some()
        {
            self.sky_key_armed = true;
        }
    }

    /// **Item SC1 — `SmartBox::set_viewer` → `LScape::set_sky_position` →
    /// `GameSky::UpdatePosition`'s `SetDID`** (`pipeline.md` §3.10.6.1(g.1) item 2): the sky
    /// cells take the viewer's cell id — only while the landscape is loaded and this world's
    /// sky exists (`loaded_cell_id` and `sky` non-zero). Both of our `set_viewer`s call it.
    pub fn sky_set_viewer(&mut self, viewer_cell: u32) {
        if self.sky_key_armed && self.scene.lscape.load_point().is_some() {
            SKY_CELL_KEY.store(viewer_cell, std::sync::atomic::Ordering::Relaxed);
        }
    }

    /// **Item SC1 — `SmartBox::TeleportPlayer`** (`pipeline.md` §3.10.6.1(g.1) item 4): a
    /// teleport into a different landblock runs `UpdatePosition` FIRST (the key := the new
    /// cell), then `release_all` / `GameSky::SetInactive` destroys the sky objects, and the
    /// rebuild's cards are stamped with the new cell. A same-landblock teleport rebuilds
    /// nothing.
    pub fn sky_teleport(&mut self, from_cell: u32, to_cell: u32) {
        if from_cell >> 16 == to_cell >> 16 {
            return;
        }
        SKY_CELL_KEY.store(to_cell, std::sync::atomic::Ordering::Relaxed);
        let n = self.atmos.release_sky();
        self.log(&format!(
            "sky: TeleportPlayer {from_cell:#010x} -> {to_cell:#010x} — the sky cells keyed first, then SetInactive, {n} sky object(s) destroyed"
        ));
    }
}

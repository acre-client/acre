//! Scene, camera, cells and portal space — the world half of the binary's wiring: the chase
//! camera and its actions, the landblock / dynamics rebuilds, door poses, the tunnel (moved out
//! of `acre.rs` at the 2026-09-10 split, see [`super`]).

use crate::panels as bind;
use crate::play::app::{App, BODY};
use crate::play::doll::creature_mode_light;
use crate::play::pick::build_pick_set;
use crate::scene::{load_indoor_scene, load_scene};
use crate::Session;
use ac_dat::did::{divine_type, DB_TYPE_SETUP};
use ac_render::camera::Pose;
use ac_render::cameraset::{self, CameraSet, CameraTurn};
use ac_render::convert;
use ac_render::statics::{SkyParams, StaticsRenderer};
use ac_types::frame::Frame as AcFrame;
use ac_types::position::{is_outdoor_cell, Position};

/// **Item PF8 — one resident dynamic's links on its records** (`App::dyn_holds`):
/// the `Arc`s of its parts' GfxObj meshes (every LOD level's) and of the
/// surfaces its upload batch named. Holding them IS the link
/// (`ac_world::dbocache::Held`); dropping the hold is the release.
pub struct DynHold {
    pub meshes: Vec<std::sync::Arc<ac_world::mesh::TriMesh>>,
    pub materials: std::sync::Arc<Vec<std::sync::Arc<ac_render::material::Material>>>,
}

impl DynHold {
    /// The instance's part meshes, level 0 and every LOD level.
    pub fn of(inst: &ac_world::block::StaticInstance) -> DynHold {
        let mut meshes = Vec::with_capacity(inst.parts.len());
        for p in &inst.parts {
            meshes.push(p.mesh.clone());
            meshes.extend(p.lods.iter().flatten().cloned());
        }
        DynHold {
            meshes,
            materials: std::sync::Arc::new(Vec::new()),
        }
    }
}
use ac_types::{DataId, LandcellId};
use ac_ui::draw::Rect;
use ac_world::block::{block_origin, PortalSource};
use glam::{Mat4, Vec3};
use std::collections::HashMap;
use std::time::Duration;

/// One door's pose for the device: `(gid, pose key, `DrawItem::object` index,
/// per-part transforms)` — see [`App::door_pose_writes`].
pub type DoorPoseWrite = (u32, (u32, u64), usize, Vec<(Mat4, Mat4)>);

/// How long an unattended run waits for `world/portalspace.md`'s ladder before
/// it gives up and says where the ladder got to. See
/// [`App::await_portal_space`] for why it is a margin and not a tuning knob.
pub const PORTAL_SPACE_WAIT_MS: u64 = 15_000;

/// **Item DS1 — one object's shadow registration as the tick filed it**: what the doors'
/// re-solidify probe reads for a body (`collision.md` §3.13.2 (1)).
#[derive(Debug, Clone)]
pub struct ShadowBody {
    pub id: u32,
    pub state: u32,
    pub setup: Option<u32>,
    pub scale: f32,
    pub pos: ac_types::Position,
    pub cells: Vec<u32>,
}

/// **Item SC3 — one object's registration on the persistent per-cell lists** (`world/cells.md`
/// §3.8.3): what it was filed under (its shadow key — the cell, frame, words, Setup and scale
/// the registration reads) and the cells it was filed in. Unchanged key → nothing re-filed.
#[derive(Debug, Clone)]
pub struct ShadowReg {
    pub key: String,
    pub cells: Vec<u32>,
}

/// The registration key of a [`crate::shadows::Shadow`]: every input of `shadow_cells` and
/// `dyn_object` (`{:?}` of the struct — exact, bit for bit, through the float formatting).
/// [DERIVED — item FX7: a body re-files whenever any input word changes; `cells.md` §3.8.3
/// says once per accepted move (`calc_cross_cells`) — a changed input with no move re-files.]
fn shadow_key(sh: &crate::shadows::Shadow) -> String {
    format!("{sh:?}")
}

/// **Item MO1 — what the dynamics snapshot reads, as revisions** (`world/objects.md`
/// §3.8.1: retail has one resident store, so a write is visible on the next draw).
/// [DERIVED] Ours keeps a SNAPSHOT of that store (the device list) plus these revisions,
/// and re-takes it on the frame any of them moves — never on a timer:
/// * the object directory's and the inventory tree's revisions (their one write paths,
///   `acre::directory` / `ac_inventory::nodes`),
/// * the lost set's (`ObjectMaint::revision`),
/// * the landscape generation and the cell cache's population (the residency
///   `park_lost` / `null_cells` / the registration read — `follow_static_events`'s key),
/// * the building cells, and the player's own cell (his regroup / reblock, and
///   [`crate::scene::DYN_RANGE`]'s centre).
#[derive(Debug, Clone, PartialEq)]
pub struct DynInputs {
    directory: (u64, u64),
    lost: u64,
    /// Item OBJM4: the `unplaced` sets' revisions (`Motions`, `Bodies`) — a body with no
    /// cell is not drawn (`remote-objects.md` §3.5 PRECISION A·R485).
    unplaced: (u64, u64),
    landscape_gen: u64,
    /// Item PF8: the cell table's revision, not its count.
    cells: u64,
    buildings: std::collections::BTreeSet<u32>,
    player_cell: u32,
}

/// The world camera's far plane: `Render::zfar`, a CONSTANT 4000.0 that nothing
/// in the world path ever writes (`render/pipeline.md` §3.4, A·R142) — the
/// daylight edge of the world is fog, not this plane (`render/lighting.md`
/// §3.8.5). The FOV is not a constant: it is the
/// `Render.FieldOfView` preference over the viewport's aspect
/// ([`App::fov_y`], `world/portalspace.md` §1.2 / `render/pipeline.md` §3.4),
/// and the projection and `render/pipeline.md` §3.9.2's selection ray must be
/// built off the SAME frustum: a ray that disagrees with the draw by a fraction
/// of a degree picks a different object (board defect 61).
pub const WORLD_ZFAR: f32 = 4000.0;

/// `world/portalspace.md` §3.6's one `DISTANT_LIGHT`, in this renderer's terms.
///
/// Portal space is a `CreatureMode` scene, so `ui/widgets.md` §4.7.1 (A·R346) states its light
/// exactly as it does the paperdoll's: the triple `(0.3, −1.9, 0.65)` normalised is the way the
/// light travels, `u = (0.1478, −0.9358, 0.3201)`, toward the camera and upward; white × 2.0;
/// ambient `0x4C`. A camera roll does not move it.
pub fn tunnel_light() -> SkyParams {
    creature_mode_light(
        crate::portalspace::TUNNEL_LIGHT_DIR,
        crate::portalspace::TUNNEL_LIGHT_INTENSITY,
    )
}

/// The tunnel scene, uploaded once per stay in portal space.
///
/// It is drawn in the WORLD pass rather than through the Viewport widget's
/// offscreen hole, because `SmartBox::Hide()` has already stopped the world
/// drawing and this client hides the whole `classic_smartbox` subtree
/// ([`SMARTBOX_3D`]) so the world can show through the transparent HUD. Retail's
/// tunnel is a child element of that same subtree, so "where the world was" and
/// "inside the smartbox panel" are the same pixels here. The rect is read off
/// element [`acre::portalspace::PORTAL_SPACE_VIEWPORT`] when the DAT
/// resolves it and falls back to the game viewport when it does not — see
/// [`App::tunnel_rect`].
pub struct Tunnel {
    pub renderer: StaticsRenderer,
    /// The scene, its animation and the pose it is holding —
    /// `acre::tunnel`, in the LIB so `portal-tunnel-spin` renders the same
    /// types production does.
    pub model: crate::tunnel::Tunnel,
    /// The animation frame index last pushed to the device, so a frame that
    /// lands on the same one costs no upload. `physics/animation.md` §3.10:
    /// the pose is a step function of `frame_number`, so between two render
    /// frames inside one animation frame there is nothing to write.
    pub posed_at: Option<i64>,
    /// The crossings already executed (`PortalSpace::tunnel_frames_elapsed`) — the
    /// tunnel object's animation hooks fire as its frames are crossed (item PT1).
    pub hooks_at: Option<i64>,
}

/// `RandDouble` for §3.3's roll walk (§3.3.1).
///
/// **DERIVED.** §3.3 reads the two ranges off the stack immediates and does not
/// say which generator body they reach, so this is a choice, not a reading:
/// a 64-bit xorshift, seeded once. Nothing downstream of it is observable
/// except how fast the tunnel camera wanders and how often the scroll line
/// repeats — both of which §3.3 bounds by the ranges themselves.
pub struct PortalRng(pub u64);

impl PortalRng {
    pub(crate) fn new() -> PortalRng {
        PortalRng(0x2545_F491_4F6C_DD1D)
    }
}

impl crate::portalspace::PortalRandom for PortalRng {
    fn rand_double(&mut self, lo: f64, hi: f64) -> f64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        // 53 bits into [0, 1], then the range. Inclusive at both ends, as
        // `RandDouble(lo, hi)` is written.
        let u = (x >> 11) as f64 / ((1u64 << 53) - 1) as f64;
        lo + (hi - lo) * u
    }
}

impl App {
    /// Keep `collision.md` §3.13's dynamic objects on the collision surface.
    ///
    /// Three things, once per physics frame:
    ///
    /// 1. **Take on any door the world has told us about.** `BF_DOOR` in the
    ///    create's `PublicWeenieDesc` is the whole definition (§3.13), and
    ///    [`acre::doors::Doors::observe`] refuses anything without it, so
    ///    this sweeps the object directory rather than hooking one event — a
    ///    door can also arrive by `UpdateObject`, and a re-created one must not
    ///    lose its swing.
    /// 2. **Advance the clocks**, but only while something is actually moving.
    ///    A shut door's geometry does not change, and rebuilding it every frame
    ///    would re-place every triangle in the block for nothing.
    /// 3. **Hand the geometry over** and refresh the driver's landscape handle,
    ///    which is [`Landscapes::set_dynamics`]' job precisely so this cannot
    ///    forget it.
    ///
    /// The rebuild condition is deliberately "was anything swinging *before*
    /// the step", not after: a leaf that finishes its swing this tick still
    /// needs the final pose published, and a condition that asks afterwards
    /// would leave the door one frame short of open forever.
    pub fn update_doors(&mut self, now: f64) {
        let before = self.doors.len();
        // The object directory hands back borrowed rows and `observe` needs the
        // portal container; collect the fields first so neither borrow outlives
        // the other.
        type DoorRow = (
            u32,
            u32,
            u32,
            u32,
            [f32; 3],
            [f32; 4],
            f32,
            Option<u32>,
            Option<u32>,
            Option<u16>,
        );
        // **Item PH2 — one sweep.** `CPhysics::UseTime` walks the object table
        // only when `delta ≥ MIN_QUANTUM` (`physics/frame.md` §3.4); the doors,
        // the creatures and the directory walk below follow the PLAYER's sim
        // gate (`Sim::sweep_due`, peeked before his own frame latches it) —
        // the doors' separate clock is gone. A rendered frame between sweeps
        // reads the table as the last sweep left it.
        let swept = self.driver.as_mut().expect(BODY).sim.sweep_due(now);
        let rows: Vec<DoorRow> = if !swept {
            Vec::new()
        } else {
            self.session
                .objects()
                .filter(|o| self.session.object_bitfield(o.gid.0) & crate::doors::BF_DOOR != 0)
                .filter_map(|o| {
                    let p = o.position?;
                    Some((
                        o.gid.0,
                        self.session.object_bitfield(o.gid.0),
                        o.state,
                        p.objcell_id,
                        p.origin,
                        p.quat,
                        o.scale.unwrap_or(1.0),
                        o.setup_id,
                        o.mtable_id,
                        o.forward_index,
                    ))
                })
                .collect()
        };
        for (id, bitfield, state, cell, origin, quat, scale, setup_id, mtable_id, fwd) in rows {
            // Item ST5: a new door's part array is built off the ONE SETUP / GFXOBJ store.
            let d = self.dats.parts_mut();
            self.doors.observe(
                d.portal,
                d.mesh_cache,
                id,
                bitfield,
                state,
                cell,
                ac_dat::setup::Frame { origin, quat },
                scale,
                setup_id,
                mtable_id,
                fwd,
            );
        }
        // A door with a pending re-solidify (`CHECK_ETHEREAL_TS`, §3.13.1 step
        // 5) is stepped too: its clear is retried every tick until the body
        // has left the doorway, swing or no swing.
        let swinging = self
            .doors
            .iter()
            .any(|d| d.swinging() || d.check_ethereal());
        // [DERIVED — item FX7: doors enter the sweep only while one swings or re-solidifies,
        // on one shared clock reset to now while none does; `quantum.md` §1 item 1 runs
        // `update_object` on every door every sweep — a still door's is the no-move arm (a clock
        // advance and nothing else), which the reset clock reproduces.]
        // Item MO1 — `physics/quantum.md` §1 items 1–2 / §3.1 step 4: a door is an
        // object in the one per-frame sweep — gated at `MIN_QUANTUM`, its own clock
        // laddered (≤ F_EPSILON resync, > HUGE_QUANTUM discarded, > MAX_QUANTUM in
        // 0.2 s chunks with the ≤ MIN_QUANTUM tail carried) — never one render-dt
        // step clamped to 0.5 s. A near object's clock advances every sweep, so
        // while no door swings the clock simply keeps pace.
        let mut quanta = std::mem::take(&mut self.doors_quanta);
        if swept && swinging {
            self.doors_clock.plan(now, &mut quanta);
        } else {
            quanta.clear();
            if swept {
                self.doors_clock = ac_physics::time::Stepper::new(now);
            }
        }
        // Item SW2 — `quantum.md` §1 item 1 / `collision.md` §3.15.6: a door is an ordinary
        // entry of the ONE sweep, stepped at its slot (`update_motions_and_bodies`); only a
        // created / removed door is filed before it (its create placed it in its cell).
        self.doors_stepping = !quanta.is_empty();
        self.doors_quanta = quanta;
        if self.doors.len() != before && self.patch_door_shadows() {
            self.land.refresh_handle();
            self.driver
                .as_mut()
                .expect(BODY)
                .set_landscape(self.land.handle());
        }
        self.update_motions_and_bodies(now, swept);
    }

    /// **Item SC3 — the doors' entries on the persistent per-cell lists** (`world/cells.md`
    /// §3.8.3): a door whose entry (its cell, its words, its posed shapes) changed is re-filed,
    /// one that left removed. Answers whether anything was patched. Item OBJM3: a LOST door
    /// has no cell (`leave_visibility`'s `remove_shadows_from_cells` + `leave_cell(0)`,
    /// `world/objects.md` §3.8.1), so its entry leaves the surface and returns with it.
    fn patch_door_shadows(&mut self) -> bool {
        let mut fresh: std::collections::HashMap<u32, (u32, ac_physics::collide::DynObject)> =
            std::collections::HashMap::new();
        for (cell, list) in self.doors.dynamics(&self.dyn_records) {
            for o in list {
                if self.objmaint.is_lost(o.id) {
                    continue;
                }
                fresh.insert(o.id, (cell, o));
            }
        }
        let mut changed = false;
        let gone: Vec<u32> = self
            .door_shadow_regs
            .keys()
            .filter(|id| !fresh.contains_key(id))
            .copied()
            .collect();
        for id in gone {
            if let Some((cell, _)) = self.door_shadow_regs.remove(&id) {
                self.land.patch_dynamic(id, &[cell], &[], None);
                changed = true;
            }
        }
        for (id, (cell, o)) in fresh {
            if self.door_shadow_regs.get(&id) == Some(&(cell, o.clone())) {
                continue;
            }
            let old: Vec<u32> = self
                .door_shadow_regs
                .get(&id)
                .map(|(c, _)| vec![*c])
                .unwrap_or_default();
            self.land.patch_dynamic(id, &old, &[cell], Some(&o));
            self.door_shadow_regs.insert(id, (cell, o));
            changed = true;
        }
        changed
    }

    /// **Item DS1 — the doors' re-solidify probe** (`collision.md` §3.13.2): each door's
    /// own shadow cells (its standing membership, the one the draw files it by), and
    /// every body that could stand in one — the last tick's shadow registrations (the
    /// player, the remote players, creatures, items, missiles) plus the doors
    /// themselves — with its spheres placed at its position.
    fn door_probe(&mut self) -> crate::doors::DoorProbe {
        let land = self.land.handle();
        let doors: Vec<ShadowBody> = self
            .doors
            .iter()
            .filter_map(|d| {
                let o = self.session.object(d.id)?;
                Some(ShadowBody {
                    id: d.id,
                    state: d.dyn_state(),
                    setup: o.setup_id,
                    scale: d.scale[0],
                    pos: ac_types::Position::new(
                        ac_types::LandcellId(d.cell),
                        ac_physics::collide::frame_of(d.frame.origin, d.frame.quat),
                    ),
                    cells: Vec::new(),
                })
            })
            .collect();
        let mut door_cells = std::collections::BTreeMap::new();
        let mut candidates = Vec::new();
        for mut b in doors {
            let (bitfield, object_type) = self.session.object(b.id).map_or((0, 0), |o| {
                (self.session.object_bitfield(o.gid.0), o.object_type)
            });
            let q = b.pos.frame.quat();
            let sh = crate::shadows::Shadow {
                id: b.id,
                state: b.state,
                weenie: ac_physics::collide::Weenie::from_create(bitfield, object_type),
                parent: false,
                cell: b.pos.objcell.raw(),
                frame: ac_dat::setup::Frame {
                    origin: b.pos.frame.origin.to_array(),
                    quat: [q.w, q.x, q.y, q.z],
                },
                scale: b.scale,
                setup: b.setup,
            };
            b.cells = crate::scene::shadow_cells(&mut self.dats, &*land, &sh, false);
            door_cells.insert(b.id, b.cells.clone());
            candidates.push(b);
        }
        let any: std::collections::BTreeSet<u32> = door_cells.values().flatten().copied().collect();
        candidates.extend(
            self.shadow_bodies
                .iter()
                .filter(|b| b.cells.iter().any(|c| any.contains(c)))
                .cloned(),
        );
        let bodies = candidates
            .into_iter()
            .filter(|b| b.cells.iter().any(|c| any.contains(c)))
            .map(|b| {
                let setup = b
                    .setup
                    .and_then(|s| self.dats.setup(ac_types::DataId::new(s)))
                    .map(|s| (*s).clone());
                // `collision.md` §3.13.2 step 4: the other body's transition is
                // built with its Setup spheres or, with none, `dummy_sphere` at
                // scale 1.0 — `Body::for_transition` (item NS1).
                let body = crate::bodies::body_of(setup.as_ref(), b.scale).for_transition();
                let spheres = body
                    .spheres
                    .iter()
                    .map(|s| ac_physics::collide::Sphere {
                        center: b.pos.frame.origin + b.pos.frame.local_to_global_vec(s.center),
                        radius: s.radius,
                    })
                    .collect();
                crate::doors::ProbeBody {
                    id: b.id,
                    state: b.state,
                    cell: b.pos.objcell.raw(),
                    cells: b.cells,
                    spheres,
                }
            })
            .collect();
        crate::doors::DoorProbe {
            player: self.player_position(),
            bodies,
            door_cells,
        }
    }

    /// **Item PH1** — `CObjectMaint`'s visibility half, once a frame after the
    /// crossing ([`crate::objmaint`]): the live cells are the draw side's own
    /// (`LScape`'s full-detail core, and the interior cells the scene holds
    /// visible — the indoor frame's stab set and the core's building
    /// interiors); every unparented, positioned object but the player is
    /// seen at the cell the sweep holds it in. A released or no-cell object
    /// stops simulating (`Motions::leave_visibility`) and is kept out of the
    /// sweep; a drained one steps again; a due one is deleted through the
    /// server's `ObjectDelete` body (`Session::delete_object`) and its
    /// teardown event.
    pub fn maintain_objects(&mut self) {
        // `CObjectMaint::UseTime`'s first arm: the 1.0 s `visible_object_table` rebuild
        // (`ui/panels.md` §6.9.9's table; item TC2).
        self.radar_set_use_time();
        let now = self.now();
        let me = self.session.player_id().map(|i| i.0).unwrap_or(0);
        // Item FT2b: the residency is taken only on a frame whose `ChangePosition` changed it
        // (the crossing's event); the position arms run off the frame's adoptions.
        let avail = self
            .objmaint
            .take_residency_due()
            .then(|| crate::objmaint::Available::of(&self.scene.lscape, self.visible_cell_table()));
        if avail.is_some() {
            // Item FT3: the same event re-homes the statics' kept poses and re-checks the
            // parked cell statics' emitters. Item SW3: re-built on the next sweep, at this
            // event's queue — not looked up per sweep.
            for key in self.static_owner_of.keys() {
                if let Some(o) = self.effects.objects.get_mut(key) {
                    o.pose = None;
                }
            }
            self.owed_static_poses = self.static_owner_of.keys().copied().collect();
            self.emitter_residency_due = true;
        }
        let (r, torn) = crate::objmaint::run(
            &mut self.objmaint,
            &mut self.session,
            &mut self.motions,
            &mut self.bodies,
            me,
            avail.as_ref(),
            now,
        );
        self.adopted_positions = r.adopted.clone();
        for ev in torn {
            if let Err(e) = self.on_event(&ev) {
                println!("objmaint: {e}");
            }
        }
        // Item OBJM3 — `store_position(the requested position)` (`collision.md` §3.10 (3)):
        // a lost object whose `0xF748` found no live cell keeps the RECEIVED position as its
        // `m_position`, which the drain's `SetPosition(m_position, 0x11)` reads.
        for &g in &r.stored {
            if let Some(p) = self.session.object(g).and_then(|o| o.position) {
                let pos = crate::scene::placed_position(&p);
                self.motions.store_position(g, pos);
                self.bodies.store_position(g, pos);
            }
        }
        // Item OBJM3 — a door that left visibility leaves its cells on that call
        // (`leave_visibility`'s `remove_shadows_from_cells`, `objects.md` §3.8.1), and one the
        // drain or a write returned re-enters them: the doors' entries are patched now, so the
        // placements below probe the surface the doors stand on.
        let door_event = r
            .released
            .iter()
            .chain(&r.no_cell)
            .chain(&r.reentered)
            .chain(&r.repositioned)
            .any(|g| self.doors.contains(*g));
        if door_event && self.patch_door_shadows() {
            self.land.refresh_handle();
            if let Some(d) = self.driver.as_mut() {
                d.set_landscape(self.land.handle());
            }
        }
        // Item RECALL1 / OBJM3 (`collision.md` §3.10 (3), `objects.md` §3.8.1): each object the
        // drain re-entered runs its own `SetPosition(m_position, 0x11)` and is back in its cells
        // WITH its shadows on that call; then each lost object a `0xF748` re-positioned into a
        // live cell, on its `SetPositionInternal` (the drain is `ChangePosition`'s, before the
        // net blobs — `portalspace.md` §4.4 (2)). Before the quantum and before the player's own
        // `reenter_visibility` placement in `update_viewer`.
        if !r.reentered.is_empty() {
            self.reenter_and_file(&r.reentered, Reentry::Drain);
        }
        if !r.repositioned.is_empty() {
            self.reenter_and_file(&r.repositioned, Reentry::Repositioned);
        }
        if !(r.released.is_empty()
            && r.no_cell.is_empty()
            && r.reentered.is_empty()
            && r.repositioned.is_empty()
            && r.destroy.is_empty())
        {
            println!(
                "objmaint: {} left the core / {} entered, {} interior cell(s) left / {} entered — {} released, {} with no live cell, {} back from the lost cell, {} re-positioned into a live cell, {} deleted after 25 s; {} lost, {} in the directory",
                r.blocks_left,
                r.blocks_entered,
                r.env_left,
                r.env_entered,
                r.released.len(),
                r.no_cell.len(),
                r.reentered.len(),
                r.repositioned.len(),
                r.destroy.len(),
                self.objmaint.lost_count(),
                self.session.objects().count(),
            );
        }
    }

    /// **Item TP1e — `CPartArray::InitLights`** (`render/lighting.md` §3.1,
    /// §3.2.1(b), §3.4.2(b)): each placed object that is LIT (`LIGHTING_ON_PS`)
    /// registers its Setup lights with its own cell, tagged by its `STATIC_PS`
    /// bit — the static/dynamic discriminator and nothing else. An unlit object
    /// registers nothing (no LIGHTLIST at all).
    pub fn register_object_lights<D: std::borrow::Borrow<crate::scene::DynInstance>>(
        &mut self,
        instances: &[D],
    ) {
        for d in instances {
            let d = d.borrow();
            // Item LE1: the Setup's lights are kept whatever the bit, and the
            // object's `LIGHTING_ON_PS` is the one `set_state` / `SetLightHook`
            // edge holds (`object_lit`) — first seen here, at the create's
            // `set_description` → `set_state`.
            // Item LE2: the Setup's own lights (offset, colour), composed with the
            // object's frame each time it moves — never the add-time composition.
            let setup_lights = if d.inst.lights.is_empty() {
                Vec::new()
            } else {
                self.dats
                    .setup(d.inst.placement.did)
                    .map(|s| s.lights.clone())
                    .unwrap_or_default()
            };
            self.object_setup_lights
                .insert(d.gid, (setup_lights, d.inst.scale));
            let word = self.object_state_word(d.gid);
            self.object_lit
                .entry(d.gid)
                .or_insert((word, word & ac_inventory::enums::LIGHTING_ON_PS != 0));
            self.apply_light_registration(d.gid);
        }
    }

    /// The object's `PhysicsState` as `set_state` last received it: the tree's word
    /// (a `0xF74B SetState` writes it — the same word SF2's NODRAW edge reads), else
    /// the directory's create word.
    pub fn object_state_word(&self, gid: u32) -> u32 {
        session_object_state(&self.session, gid).unwrap_or(0)
    }

    /// Item TOUCH1: `CObjectMaint::GetObjectA` for every id the PLAYER's collision table
    /// holds — the state words a sweep he drives himself (`set_hidden`, `teleport_hook`,
    /// `exit_world`) resolves its partners through (`physics/collision.md` §3.7.1).
    pub fn player_table_states(&self) -> HashMap<u32, u32> {
        self.driver
            .as_ref()
            .map_or_else(Vec::new, |d| d.sim.obj.collision_table_ids())
            .into_iter()
            .filter_map(|id| session_object_state(&self.session, id).map(|s| (id, s)))
            .collect()
    }

    /// Item TOUCH1: the player's collision reports since the last take, one log line each
    /// (`physics/collision.md` §3.7.1 / §3.15.5: what retail handed to the weenie slots,
    /// whose bodies are `mov eax,1 ; ret 4` and `ret 4` — nothing on the wire). `where_`
    /// names the sweep's caller.
    pub fn log_player_collision_reports(&mut self, where_: &str) {
        let Some(me) = self.session.player_id().map(|p| p.0) else {
            return;
        };
        let now = self.now();
        let reports = self
            .driver
            .as_mut()
            .map_or_else(Vec::new, |d| d.sim.obj.take_collision_reports());
        for r in reports {
            println!("{}", collision_report_line(now, me, r, where_));
        }
    }

    /// **Item PST1 — the player's `set_state(word)`** (`physics/remote-objects.md` §3.1
    /// step 3, §3.7; `physics/collision.md` §3.1, §3.14.5): his `PhysicsState` is the
    /// SERVER's word — the create's (`set_description`, after the movement), then every
    /// `0xF74B` / re-create for his gid — never the constructor's default. The same word
    /// a creature takes ([`Self::object_state_word`]) through the same body
    /// ([`ac_physics::object::PhysicsObj::set_state`]); applied on a change.
    pub fn apply_player_state_word(&mut self, carrier: &str) {
        let Some(me) = self.session.player_id().map(|i| i.0) else {
            return;
        };
        let word = self.object_state_word(me);
        let Some(d) = self.driver.as_mut() else {
            return;
        };
        let old = d.sim.obj.state;
        if old == word {
            return;
        }
        d.sim.obj.set_state(word);
        println!(
            "set_state (the player): {me:#010x} {old:#010x} -> {word:#010x} — {carrier} (remote-objects.md §3.1 step 3, §3.7)"
        );
    }

    /// `CPartArray::InitLights` / `DestroyLights` for one object from its
    /// `LIGHTING_ON_PS` (`object_lit`): lit with Setup lights → its LIGHTLIST
    /// registered with its cell, tagged by `STATIC_PS`; otherwise none. `true` when
    /// the registration changed.
    fn apply_light_registration(&mut self, gid: u32) -> bool {
        let lit = self.object_lit.get(&gid).is_some_and(|(_, l)| *l);
        let lights = self.object_lights_now(gid);
        if !lit || lights.is_empty() {
            return self.object_light_regs.remove(&gid).is_some();
        }
        let word = self.object_state_word(gid);
        let entry = (word & ac_inventory::enums::STATIC_PS != 0, lights);
        if self.object_light_regs.get(&gid) == Some(&entry) {
            return false;
        }
        self.object_light_regs.insert(gid, entry);
        true
    }

    /// **Item LE2 — the object's LIGHTLIST at its CURRENT frame** (`render/lighting.md`
    /// §3.2.1(d)): every `set_frame` writes each LIGHTOBJ's frame := the object's world
    /// frame (`CPartArray::SetFrame` → `LIGHTLIST::set_frame`), the `LIGHTINFO` offset
    /// combined once by `insert_light`; `enter_cell` / `leave_cell` move the lights with
    /// the object's cell. So each light is `combine(the object's frame now, its offset,
    /// scale)` in the object's cell now — a tracked creature's drawn sim frame, else its
    /// entry's (MS2's mover pass keeps a flying bolt's current every frame).
    pub fn object_lights_now(&self, gid: u32) -> Vec<ac_world::block::BlockLight> {
        let Some((lights, scale)) = self.object_setup_lights.get(&gid) else {
            return Vec::new();
        };
        if lights.is_empty() {
            return Vec::new();
        }
        let _ = scale;
        let Some((cell, frame)) = self.object_frame_now(gid) else {
            return Vec::new();
        };
        // Item LE3 — §3.2 step 3: `Frame::combine(placement, light.offset)` — the
        // object's scale is NOT applied to the offset.
        lights
            .iter()
            .map(|l| ac_world::block::BlockLight {
                light_type: l.light_type,
                cell,
                frame: ac_world::assembly::combine(&frame, &l.offset, [1.0; 3]),
                color: l.rgb(),
                intensity: l.intensity,
                falloff: l.falloff,
            })
            .collect()
    }

    /// **Item LE3 — the object's `m_position` NOW** (`render/lighting.md` §3.2.1(d):
    /// every `set_frame` carries the LIGHTLIST): a tracked creature's sim, else a
    /// simulated body's (a flying bolt — its position every physics step), else the
    /// directory's (the create's, then every `0xF748`), else the dynamics entry's.
    /// Before LE3 a bolt's light read the dynamics ENTRY, refreshed only on a
    /// refile — it sat where the bolt was registered until a cell change.
    fn object_frame_now(&self, gid: u32) -> Option<(u32, ac_dat::setup::Frame)> {
        if let Some(m) = self.motions.get(gid) {
            return Some((m.cell, m.frame));
        }
        let from_pos = |p: &ac_types::position::Position| {
            let q = p.frame.quat();
            (
                p.objcell.raw(),
                ac_dat::setup::Frame {
                    origin: p.frame.origin.to_array(),
                    quat: [q.w, q.x, q.y, q.z],
                },
            )
        };
        if let Some(b) = self.bodies.get(gid) {
            return Some(from_pos(&b.obj.position));
        }
        if let Some(p) = self
            .session
            .objects()
            .find(|o| o.gid.0 == gid)
            .and_then(|o| o.position)
            .filter(|p| p.objcell_id != 0)
        {
            return Some((
                p.objcell_id,
                ac_dat::setup::Frame {
                    origin: p.origin,
                    quat: p.quat,
                },
            ));
        }
        self.dyn_entries
            .iter()
            .find(|e| e.gid == gid)
            .map(|e| (e.objcell, e.frame))
    }

    /// **Item LE3 — `CPartArray::InitLights` at the CREATE** (`render/lighting.md`
    /// §3.2.1(b): `set_description` → `set_state(word)` → `InitLights` when the
    /// word carries `LIGHTING_ON_PS`). Every object the directory holds is seen once:
    /// its Setup's lights and its word recorded, and a lit one registered at once —
    /// not when the dynamics list first admits it (a bolt was admitted ~10 m into
    /// its flight).
    pub fn register_created_lights(&mut self) {
        let fresh: Vec<(u32, u32, f32, u32)> = self
            .session
            .objects()
            .filter(|o| !self.object_setup_lights.contains_key(&o.gid.0))
            .filter_map(|o| Some((o.gid.0, o.setup_id?, o.scale.unwrap_or(1.0), o.state)))
            .collect();
        for (gid, setup, scale, _) in fresh {
            let lights = self
                .dats
                .setup(ac_types::DataId::new(setup))
                .map(|s| s.lights.clone())
                .unwrap_or_default();
            let has = !lights.is_empty();
            self.object_setup_lights.insert(gid, (lights, [scale; 3]));
            if !has {
                continue;
            }
            let word = self.object_state_word(gid);
            self.object_lit
                .entry(gid)
                .or_insert((word, word & ac_inventory::enums::LIGHTING_ON_PS != 0));
            if self.apply_light_registration(gid) {
                self.fold_object_lights();
            }
        }
    }

    /// **Item LE1 — `CPhysicsObj::set_state`'s LIGHTING edge** (`render/lighting.md`
    /// §3.2.1(b)): every frame, for every dynamic object, the server's word against
    /// the one last seen — `set_state` XORs old against new and runs `InitLights` /
    /// `DestroyLights` ONLY on a change of `LIGHTING_ON_PS 0x800` (NODRAW and HIDDEN
    /// never touch a light) — then every `SetLightHook` the scripts ran
    /// (`set_lights(on, 0)`, which sets the bit itself). The dynamic list's object
    /// half is refolded when a registration changed, so the room darkens on the
    /// frame the word or the hook arrives. The one path beside SF2's NODRAW edge
    /// (`push_state_nodraw`).
    pub fn state_lighting_edges(&mut self, events: &[u32]) {
        let mut changed = false;
        // Item PD1 — `render/lighting.md` §3.2.1(b): `set_state` is an EDGE, applied when
        // the word ARRIVES — the objects the session queued with a changed word this step
        // (both carriers), never a per-frame scan of every recorded word. Item LE3: any
        // object whose word is recorded (from its create), admitted or not.
        let mut gids: Vec<u32> = events
            .iter()
            .copied()
            .filter(|g| self.object_lit.contains_key(g))
            .collect();
        gids.dedup();
        for gid in gids {
            let word = self.object_state_word(gid);
            let Some(&(old, lit)) = self.object_lit.get(&gid) else {
                continue;
            };
            if old == word {
                continue;
            }
            let mut now_lit = lit;
            let edge = (old ^ word) & ac_inventory::enums::LIGHTING_ON_PS != 0;
            if edge {
                now_lit = word & ac_inventory::enums::LIGHTING_ON_PS != 0;
            }
            self.object_lit.insert(gid, (word, now_lit));
            let has_lights = self
                .object_setup_lights
                .get(&gid)
                .is_some_and(|(l, _)| !l.is_empty());
            if has_lights {
                println!(
                    "set_state: {gid:#010x} word {old:#x} -> {word:#x}: {}",
                    if !edge {
                        "LIGHTING_ON_PS unchanged — no light call".to_string()
                    } else if now_lit {
                        "LIGHTING_ON_PS set — InitLights".to_string()
                    } else {
                        "LIGHTING_ON_PS cleared — DestroyLights".to_string()
                    }
                );
            }
            if edge && self.apply_light_registration(gid) {
                changed = true;
            }
        }
        for (gid, on) in std::mem::take(&mut self.effects.light_hooks) {
            let Some(entry) = self.object_lit.get_mut(&gid) else {
                continue;
            };
            if entry.1 == on {
                continue;
            }
            entry.1 = on;
            println!(
                "SetLightHook: {gid:#010x} set_lights({}) — {}",
                u32::from(on),
                if on { "InitLights" } else { "DestroyLights" }
            );
            if self.apply_light_registration(gid) {
                changed = true;
            }
        }
        // Item LE2: a lit object that moved carries its lights with it — the frame
        // and the cell of every registration, re-read each frame (§3.2.1(d)).
        // Item LE3: every LIT object with Setup lights — a registration that found
        // no frame yet is retried here until it does.
        let lit: Vec<u32> = self
            .object_lit
            .iter()
            .filter(|(g, (_, on))| {
                *on && self
                    .object_setup_lights
                    .get(g)
                    .is_some_and(|(l, _)| !l.is_empty())
            })
            .map(|(g, _)| *g)
            .collect();
        for gid in lit {
            if self.apply_light_registration(gid) {
                changed = true;
                // Item LE3 — the per-frame instrument while a missile's light is
                // on: the light's origin against the body's drawn position.
                if let (Some(b), Some((_, lights))) =
                    (self.bodies.get(gid), self.object_light_regs.get(&gid))
                {
                    let bp = b.obj.position;
                    if let Some(l) = lights.first() {
                        println!(
                            "light-follow: {gid:#010x} body {:#010x} [{:.2} {:.2} {:.2}] light {:#010x} [{:.2} {:.2} {:.2}]",
                            bp.objcell.raw(),
                            bp.frame.origin.x,
                            bp.frame.origin.y,
                            bp.frame.origin.z,
                            l.cell,
                            l.frame.origin[0],
                            l.frame.origin[1],
                            l.frame.origin[2],
                        );
                    }
                }
            }
        }
        if changed {
            self.fold_object_lights();
        }
    }

    /// The two world lists' object halves from the registrations, in gid order:
    /// `STATIC_PS` entries to the static list (folded in at the next crossing,
    /// §3.6.1's cadence), the rest to the dynamic list (armed every frame,
    /// [`App::arm_room_lights`]). Prints the dynamic half on a change (the
    /// instrument TP1e measured with).
    pub fn fold_object_lights(&mut self) {
        let (mut stat, mut dyn_) = (Vec::new(), Vec::new());
        let mut owners: Vec<String> = Vec::new();
        for (gid, (is_static, lights)) in &self.object_light_regs {
            if *is_static {
                stat.extend(lights.iter().copied());
                continue;
            }
            dyn_.extend(lights.iter().copied());
            for l in lights {
                let o = l.frame.origin;
                owners.push(format!(
                    "{gid:#010x} in {:#010x} at [{:.2} {:.2} {:.2}] rgb ({:.0},{:.0},{:.0}) i {} range {:.1}",
                    l.cell,
                    o[0],
                    o[1],
                    o[2],
                    l.color[0] * 255.0,
                    l.color[1] * 255.0,
                    l.color[2] * 255.0,
                    l.intensity,
                    l.falloff * ac_render::lighting::RANGE_ADJUST_DEFAULT
                ));
            }
        }
        if dyn_ != self.scene.object_dyn_lights {
            println!(
                "lights: the dynamic list's object half — {} light(s): {}",
                owners.len(),
                owners.join("; ")
            );
        }
        self.scene.object_lights = stat;
        self.scene.object_dyn_lights = dyn_;
    }

    /// `CEnvCell::visible_cell_table` as this client holds it (`render/lighting.md`
    /// §3.4.2(c), §3.4.5(a) as corrected by A·R219): the core's building interiors
    /// (`crossing.md` §1.5, W1) and, indoors, the entered cell's stab set.
    pub fn visible_cell_table(&self) -> std::collections::BTreeSet<u32> {
        let mut t = self.scene.buildings.cells.clone();
        if let Some(i) = self.scene.indoor.as_ref() {
            t.extend(i.cells.iter().copied());
        }
        t
    }

    /// One non-player body's shadow inputs (item CO2's row → [`crate::shadows::Shadow`]): its
    /// pose is a tracked creature's sim position, else the directory's placed position.
    #[allow(clippy::too_many_arguments)]
    fn body_shadow(
        &self,
        id: u32,
        state: u32,
        bitfield: u32,
        object_type: u32,
        wire: &ac_proto::objects::Position,
        scale: f32,
        setup: Option<u32>,
    ) -> (Position, crate::shadows::Shadow) {
        let pos = self
            .motions
            .position(id)
            .unwrap_or_else(|| crate::scene::placed_position(wire));
        let q = pos.frame.quat();
        let sh = crate::shadows::Shadow {
            id,
            state,
            weenie: ac_physics::collide::Weenie::from_create(bitfield, object_type),
            parent: false,
            cell: pos.objcell.raw(),
            frame: ac_dat::setup::Frame {
                origin: pos.frame.origin.to_array(),
                quat: [q.w, q.x, q.y, q.z],
            },
            scale,
            setup,
        };
        (pos, sh)
    }

    /// **`add_shadows_to_cells(cell_array)` for one non-player body** (`collision.md`
    /// §3.8.1(g); items QM2 / SC3 / ST7c) — the ONE filing body, run by the sweep and by
    /// W9d's lost-cell drain (item RECALL1). Its key unchanged → nothing re-filed; else its
    /// cells are re-derived, its old entries removed and its shape (from its RECORD, `world/
    /// objects.md` §3.6) filed in each. Answers the cells and how many were filed now. The
    /// caller refreshes the landscape handle once after its patches.
    fn file_body_shadow(
        &mut self,
        sh: &crate::shadows::Shadow,
        base_land: &dyn ac_physics::collide::Landscape,
    ) -> (Vec<u32>, usize) {
        // Item ST7c: the body collides through its RECORD (`world/objects.md` §3.6); one
        // with no record yet (created since the frame's dynamics rebuild) is filed
        // under a key that re-files it once the record exists.
        let key = if self.dyn_records.contains_key(&sh.id) {
            shadow_key(sh)
        } else {
            format!("{}|no record", shadow_key(sh))
        };
        if let Some(g) = self.shadow_regs.get(&sh.id).filter(|g| g.key == key) {
            return (g.cells.clone(), 0);
        }
        let cells = crate::scene::shadow_cells(&mut self.dats, base_land, sh, false);
        let old = self
            .shadow_regs
            .remove(&sh.id)
            .map(|g| g.cells)
            .unwrap_or_default();
        // Item ST7c: the arm reads the OBJECT's record (its one part array).
        let obj = self.shadows.dyn_object(self.dyn_records.get(&sh.id), sh);
        self.land.patch_dynamic(sh.id, &old, &cells, obj.as_ref());
        self.shadow_regs.insert(
            sh.id,
            ShadowReg {
                key,
                cells: cells.clone(),
            },
        );
        let filed = cells.len();
        (cells, filed)
    }

    /// **Items RECALL1 / OBJM3 — each returning object's own `SetPositionInternal`: placed,
    /// then filed, on its call** (`physics/collision.md` §3.10 (3): the drain runs
    /// `reenter_visibility` = `prepare_to_enter_world` + `SetPosition(m_position, 0x11)`;
    /// `world/objects.md` §3.8.1, A·R381 [P]: `SetPositionInternal` with the cell found
    /// enters it on that call — `add_shadows_to_cells`). `Reentry::Drain`: the lost-cell
    /// drain, at the stored position; `Reentry::Repositioned`: a lost object's `0xF748`, at
    /// the received one (`movement.md` §3.11.1 gate 3). One object after another, in the
    /// list's order: each placement probes the surface with the objects before it already
    /// filed. A tracked body places through `Motions`, a gravity body through `Bodies` (the
    /// create's placement body); an object neither simulates is not placed at its create
    /// either and is filed at its directory position. Run at W9d, so the quantum and the
    /// player's `update_viewer` placement (`play::world::App::player_reenter_visibility`) read
    /// a surface the returned objects are already on. An object with no record (parked by a
    /// create into a cell that was not yet live, so never drawn) gets its part array made
    /// here first — `makeObject`'s, which retail holds from the create. Doors keep their own
    /// filing (`patch_door_shadows`).
    fn reenter_and_file(&mut self, gids: &[u32], how: Reentry) {
        let me = self.session.player_id().map(|i| i.0).unwrap_or(0);
        let now = self.now();
        let placed: Vec<u32> = gids
            .iter()
            .copied()
            .filter(|&g| g != me)
            .filter(|&g| self.session.object_bitfield(g) & crate::doors::BF_DOOR == 0)
            .filter(|&g| {
                self.session
                    .object(g)
                    .and_then(|o| o.position)
                    .is_some_and(|p| p.objcell_id != 0)
            })
            .collect();
        if placed.is_empty() {
            return;
        }
        let missing: std::collections::BTreeSet<u32> = placed
            .iter()
            .copied()
            .filter(|g| !self.dyn_records.contains_key(g))
            .collect();
        if let Some(driver) = self.driver.as_ref().filter(|_| !missing.is_empty()) {
            let entries: Vec<crate::scene::DynEntry> = crate::scene::dyn_snapshot_in(
                &self.session,
                driver,
                self.scene.indoor.as_ref(),
                &self.scene.buildings.cells,
                true,
            )
            .into_iter()
            .filter(|e| e.attach.is_none() && missing.contains(&e.gid))
            .collect();
            crate::scene::sync_dynamics(&mut self.dats, &mut self.dyn_records, &entries, |_| false);
        }
        let mut filed = 0usize;
        let (mut refused, mut relost) = (0usize, 0usize);
        for &g in &placed {
            let land = self.land.handle();
            let Some((wire, updates)) = self
                .session
                .object(g)
                .and_then(|o| Some((o.position?, o.position_updates)))
            else {
                continue;
            };
            let tracked = self.motions.get(g).is_some();
            let outcome: Option<crate::motions::PlaceOutcome> = match how {
                Reentry::Drain => {
                    if tracked {
                        self.motions.reenter_visibility(g, &*land, now)
                    } else {
                        self.bodies.reenter_visibility(g, &*land, now)
                    }
                }
                Reentry::Repositioned => {
                    let to = crate::scene::placed_position(&wire);
                    if tracked {
                        self.motions
                            .reenter_repositioned(g, to, updates, &*land, now)
                    } else {
                        self.bodies
                            .reenter_repositioned(g, to, updates, &*land, now)
                    }
                }
            };
            // Item OBJM4 (`objects.md` §3.8.1 "The drain's order, and a refused re-entry";
            // `remote-objects.md` §3.5 PRECISION, A·R485): what the placement left decides
            // what is filed.
            let listed_cell = match outcome {
                // Adopted whole on the call: in this cell, with its shadows below. A gravity
                // body's placed spot goes to the directory NOW, so the filing and the draw
                // read it (`set_frame` → `CPartArray::SetFrame` + `add_shadows_to_cells` on
                // the same transition).
                Some(crate::motions::PlaceOutcome::Placed(cell)) => {
                    self.adopt_body_moves();
                    cell
                }
                // Refused (`handle_all_collisions`, return 2 / 4): nothing written. The
                // record is already freed and the delete cancelled, so the object is in the
                // table and nowhere else — no cell, no shadows, not drawn, no physics —
                // until the server's next position (`MoveOrTeleport` gate 3) or its 0xF747.
                Some(crate::motions::PlaceOutcome::Refused) => {
                    refused += 1;
                    println!(
                        "objmaint: {g:#010x} re-entry REFUSED — in no cell, no lost record, no pending delete; not filed or drawn until the server's next position"
                    );
                    continue;
                }
                // The requested cell is not on the surface: `SetPositionInternal`'s no-cell
                // arm — `prepare_to_leave_visibility` (a fresh 25 s delete) + `GotoLostCell`
                // under the same id: a NEW record, waiting for that id's next initialisation,
                // not revisited in this walk.
                Some(crate::motions::PlaceOutcome::NoCell) => {
                    let cell = match how {
                        Reentry::Drain => self
                            .motions
                            .position(g)
                            .or_else(|| self.bodies.position(g))
                            .map_or(wire.objcell_id, |p| p.objcell.raw()),
                        Reentry::Repositioned => wire.objcell_id,
                    };
                    let kids = crate::objmaint::children_of(&self.session, g);
                    self.objmaint.leave_visibility(g, cell, now, &kids);
                    self.motions.leave_visibility(g);
                    relost += 1;
                    println!(
                        "objmaint: {g:#010x} re-entry found no cell at {cell:#010x} — lost again under it (a new record, a fresh 25 s delete)"
                    );
                    continue;
                }
                // Neither simulated: not placed at its create either; filed at its
                // directory position, in that cell.
                None => wire.objcell_id,
            };
            self.objmaint.change_cell(g, listed_cell);
            // `add_shadows_to_cells` on the same call: the ONE filing body at the pose the
            // placement left (a tracked body's sim; a gravity body's placed spot, now in the
            // directory; any other's directory position, as the sweep files it), and the
            // handle refreshed so the next object's probe sees it.
            let Some(o) = self.session.object(g) else {
                continue;
            };
            let Some(wire) = o.position else {
                continue;
            };
            let (state, object_type, setup, scale) =
                (o.state, o.object_type, o.setup_id, o.scale.unwrap_or(1.0));
            let bitfield = self.session.object_bitfield(g);
            let sh = self
                .body_shadow(g, state, bitfield, object_type, &wire, scale, setup)
                .1;
            filed += self.file_body_shadow(&sh, &*land).1;
            self.land.refresh_handle();
        }
        if let Some(d) = self.driver.as_mut() {
            d.set_landscape(self.land.handle());
        }
        println!(
            "objmaint: {} {} — placed and filed one by one in record order, {} shadow registration(s), {} record(s) made, {} refused (nowhere), {} lost again (no cell)",
            placed.len(),
            match how {
                Reentry::Drain => "back from the lost cell (reenter_visibility, SetPosition 0x11)",
                Reentry::Repositioned => "lost object(s) re-positioned by 0xF748 (gate 3 on the call)",
            },
            filed,
            missing.len(),
            refused,
            relost
        );
    }

    /// **Item OBJM4 — a gravity body's adopted position into the directory** (`physics/
    /// remote-objects.md` §3.5 PRECISION A·R485: `set_frame` → `CPartArray::SetFrame`; one
    /// position from the placing call on): every body a step moved or a placement adopted
    /// since the last take ([`crate::bodies::Bodies::take_moved`]) — run after the sweep and
    /// right after a drain's / a lost object's placement, before its shadows are filed.
    fn adopt_body_moves(&mut self) {
        for (id, pos) in self.bodies.take_moved() {
            let q = pos.frame.quat();
            self.session.set_object_position(
                id,
                ac_proto::objects::Position {
                    objcell_id: pos.objcell.raw(),
                    origin: pos.frame.origin.to_array(),
                    quat: [q.w, q.x, q.y, q.z],
                },
            );
        }
    }
}

/// **Item OBJM3** — which call re-enters an object at W9d ([`App::reenter_and_file`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Reentry {
    /// `InitObjCell`'s drain: `reenter_visibility`, at the stored position.
    Drain,
    /// A lost object's `0xF748`: `SetPositionInternal`, at the received position.
    Repositioned,
}

impl App {
    /// PL1: the two other per-object physics halves, on the same tick as the
    /// doors. (1) `acre::motions` — every free-standing, non-door, non-player
    /// object whose create took the `MOVEMENT` arm plays the cycle the wire
    /// named (`physics/movement.md` §3.10, `animation.md` §3.6/§3.10). (2)
    /// `acre::bodies` — every free-standing object with `GRAVITY_PS` is a
    /// body the tick integrates until it stands (`collision.md` §3.2, §3.10);
    /// its position is written back to the directory as retail's step writes
    /// `m_position`, so the draw and the pick follow it.
    pub fn update_motions_and_bodies(&mut self, now: f64, swept: bool) {
        self.stages.mark("phys-doors");
        let me = self.session.player_id().map(|i| i.0).unwrap_or(0);
        struct Row {
            id: u32,
            state: u32,
            /// Item CO2: the create's `_bitfield` and `object_type` — the
            /// weenie's five predicates (§3.15.3).
            bitfield: u32,
            object_type: u32,
            pos: ac_proto::objects::Position,
            updates: u32,
            scale: f32,
            setup_id: Option<u32>,
            mtable_id: Option<u32>,
            style: Option<u16>,
            movement_arm: bool,
            /// The create's payload body (any type, item PCRE3), carried only until
            /// the creature is tracked (item C4: `Motions::observe_body` seeds her
            /// queue from it).
            motion_body: Option<ac_proto::movement::MovementBody>,
            friction: Option<f32>,
            elasticity: Option<f32>,
            velocity: Option<[f32; 3]>,
            omega: Option<[f32; 3]>,
            default_script: Option<u32>,
            has_contact: bool,
            /// Item GS1: the last `0xF748` taken carried a NEWER teleport stamp —
            /// `MoveOrTeleport` gate 2, the teleport arm (a placement, no slide).
            teleport_newer: bool,
            /// Item GS1: the object's `update_times[4]`, for the log.
            teleport_ts: u16,
        }
        // Item PH2: the object table is read on the sweep alone (`frame.md`
        // §3.4 — `for obj in object_hash` runs iff `delta ≥ 1/30 s`); a frame
        // with no sweep neither snapshots the directory nor re-registers a
        // body — every list stands as the last sweep left it (`cells.md`
        // §3.8.3: the lists are persistent between sweeps).
        let rows: Vec<Row> = if !swept {
            Vec::new()
        } else {
            self.session
                .objects()
                .filter(|o| {
                    o.gid.0 != me
                        && self.session.object_bitfield(o.gid.0) & crate::doors::BF_DOOR == 0
                })
                .filter(|o| {
                    self.session
                        .inventory()
                        .get(o.gid.0)
                        .map_or(true, |n| n.parent.is_none())
                })
                // Item PH1: a lost object has no shadows and is not simulated
                // (`leave_visibility`, `objects.md` §3.8.1). Item LOSTPOS1 (§3.8.1,
                // A·R381 [P]): this swallows nothing retail applies — W9d's pass
                // (`objmaint::run`, before this quantum) already ran a lost object's
                // adopted `0xF748` at its RECEIVED cell; one found live is out of the
                // lost table and its row reaches gate 3's placement on this sweep, and
                // one still lost is lost again under the new cell, unseated.
                .filter(|o| !self.objmaint.is_lost(o.gid.0))
                // Item PU1: nor a taken one — `inventory.md` §3.3's `leave_world`
                // removes it from its cell.
                .filter(|o| !self.session.left_world(o.gid.0))
                .filter_map(|o| {
                    let pos = o.position?;
                    if pos.objcell_id == 0 {
                        return None;
                    }
                    Some(Row {
                        id: o.gid.0,
                        state: o.state,
                        bitfield: self.session.object_bitfield(o.gid.0),
                        object_type: o.object_type,
                        pos,
                        updates: o.position_updates,
                        scale: o.scale.unwrap_or(1.0),
                        setup_id: o.setup_id,
                        mtable_id: o.mtable_id,
                        style: o.style_index,
                        movement_arm: o.movement_arm,
                        motion_body: if o.movement_arm && self.motions.get(o.gid.0).is_none() {
                            o.movement_body.clone()
                        } else {
                            None
                        },
                        friction: o.friction,
                        elasticity: o.elasticity,
                        velocity: o.velocity,
                        omega: o.omega,
                        default_script: o.default_script,
                        // DG9 (§3.11.1 gate 4): the last `0xF748`'s `has_contact`
                        // flag; a non-contact position is dropped, not interpolated.
                        has_contact: o.last_position_update.map_or(true, |(_, c)| c),
                        teleport_newer: o.last_position_teleport_newer,
                        teleport_ts: o.teleport_ts,
                    })
                })
                .collect()
        };
        let retargets: Vec<(u32, Position)> = rows
            .iter()
            .map(|r| (r.id, crate::scene::placed_position(&r.pos)))
            .collect();
        // Item CO2 — §3.15: every one of these rows is a SHADOW OBJECT in its
        // cell, on the one list the door is on, whatever it is. The list is
        // rebuilt every tick because a creature's pose is her sim's this tick
        // (`Motions::position`), and it is set BEFORE the creatures step so
        // their own walks test it (§3.15.7 point 12) — the player's body
        // included (§3.15.6: the ring forms around HIM).
        let rows_swept = rows.len();
        let mut registered_cells = 0usize;
        if swept {
            // Item SC3 — `cells.md` §3.8.3: the lists are PERSISTENT; a body is re-filed only
            // when its registration inputs changed (`calc_cross_cells` once per accepted move),
            // one that left is removed, a new one added. Doors the same, by their entry.
            self.patch_door_shadows();
            // `CObjCell::init_objects` at a grab (`cells.md` §3.10(i)): a non-static object
            // that is not completely visible — a registered cell not on the surface — runs
            // `recalc_cross_cells` again; every other registration stands.
            if self.land.residency_gen() != self.shadow_regs_gen {
                self.shadow_regs_gen = self.land.residency_gen();
                let land = &self.land;
                for g in self.shadow_regs.values_mut() {
                    if !g.cells.iter().all(|c| land.resident(*c)) {
                        g.key.clear();
                    }
                }
            }
            let mut seen: std::collections::HashSet<u32> = std::collections::HashSet::new();
            // **Item QM2 — `add_shadows_to_cells(cell_array)`, not one cell**
            // (`collision.md` §3.8.1(g): *"`add_shadows_to_cells(array)` … for
            // every entry whose cell pointer is non-NULL: `CObjCell::
            // add_shadow_object` appends it to the cell's `shadow_object_list`"*
            // — §3.9's collision loop reads exactly that list; §3.8.1(h) is the
            // array, `ac_physics::collide::dynamic_cells`). Until QM2 a body was
            // registered in its `objcell` ALONE, so a mover whose walk touched the
            // neighbouring cell never saw it: indoors, where a room is a few
            // metres across, two bodies either side of a cell boundary were
            // invisible to each other and a step walked straight through. The
            // DRAW side already used the same array (`worldframe::set_dynamic_cells`
            // via `scene::body_cells`); the COLLISION side did not.
            let base_land = self.land.handle();
            // Item DS1: the registrations this tick files, kept for the doors' probe.
            self.shadow_bodies.clear();
            for r in &rows {
                // Item OBJM4 — `remote-objects.md` §3.5 PRECISION (A·R485): a body whose
                // placement was refused, or none has run yet, has NO cell — shadows are added
                // only on the adopting call, so it is in no cell's shadow list (not collided
                // with) until a later placement succeeds. Left out of `seen`, a stale
                // registration leaves the surface below (`remove_shadows_from_cells`).
                if self.motions.unplaced(r.id) || self.bodies.unplaced(r.id) {
                    continue;
                }
                let (pos, sh) = self.body_shadow(
                    r.id,
                    r.state,
                    r.bitfield,
                    r.object_type,
                    &r.pos,
                    r.scale,
                    r.setup_id,
                );
                seen.insert(r.id);
                let (cells, filed) = self.file_body_shadow(&sh, &*base_land);
                registered_cells += filed;
                self.shadow_bodies.push(ShadowBody {
                    id: r.id,
                    state: r.state,
                    setup: r.setup_id,
                    scale: r.scale,
                    pos,
                    cells,
                });
            }
            // The local player: §3.15.3's four `OBJECTINFO` bits off his own
            // weenie for HIS walk, and his body on the list for everyone else's.
            let me_weenie = self.player_weenie(me);
            self.driver.as_mut().expect(BODY).sim.obj.id = me;
            self.driver.as_mut().expect(BODY).sim.obj.weenie = me_weenie;
            // Item DP1 (`movement.md` §3.4): his weenie `IsThePlayer`.
            self.driver
                .as_mut()
                .expect(BODY)
                .sim
                .obj
                .weenie_is_the_player = Some(true);
            // Item HB1 (`collision.md` §3.16.2–§3.16.3): the barrier's two mover reads —
            // his PWD `_monarch` and `CanBypassMoveRestrictions()` off his `_bitfield`
            // (the create's word, then Bool 25's `SetCellBarrierImmune`).
            let (me_monarch, me_bypass) = self
                .session
                .objects()
                .find(|o| o.gid.0 == me)
                .map(|o| {
                    (
                        o.monarch.unwrap_or(0),
                        crate::can_bypass_move_restrictions(self.session.object_bitfield(o.gid.0)),
                    )
                })
                .unwrap_or((0, false));
            self.driver.as_mut().expect(BODY).sim.obj.monarch = me_monarch;
            self.driver
                .as_mut()
                .expect(BODY)
                .sim
                .obj
                .bypass_move_restrictions = me_bypass;
            let me_pos = self.driver.as_mut().expect(BODY).position();
            let me_setup = self
                .session
                .objects()
                .find(|o| o.gid.0 == me)
                .and_then(|o| o.setup_id);
            // Item QM2: the player is registered the same way — every cell his
            // sorting sphere reaches, so a creature stepping in the next cell sees
            // him (§3.15.6: the ring forms around HIM).
            // Item PB3: his shadow body from the SAME Setup as his registration.
            let me_setup_model = me_setup.and_then(|s| self.dats.setup(ac_types::DataId::new(s)));
            let me_body = crate::shadows::Shadows::player(
                me,
                me_weenie,
                &me_pos,
                me_setup_model.as_deref(),
                self.driver.as_mut().expect(BODY).sim.obj.scale,
            );
            let me_sh = crate::shadows::Shadow {
                id: me,
                state: 0,
                weenie: me_weenie,
                parent: false,
                cell: me_pos.objcell.raw(),
                frame: {
                    let q = me_pos.frame.quat();
                    ac_dat::setup::Frame {
                        origin: me_pos.frame.origin.to_array(),
                        quat: [q.w, q.x, q.y, q.z],
                    }
                },
                scale: self.driver.as_mut().expect(BODY).sim.obj.scale,
                setup: me_setup,
            };
            seen.insert(me);
            let me_key = format!("{:?}|{me_body:?}", me_sh);
            let me_cells = match self.shadow_regs.get(&me) {
                Some(g) if g.key == me_key => g.cells.clone(),
                _ => {
                    let cells =
                        crate::scene::shadow_cells(&mut self.dats, &*base_land, &me_sh, false);
                    let old = self
                        .shadow_regs
                        .remove(&me)
                        .map(|g| g.cells)
                        .unwrap_or_default();
                    self.land.patch_dynamic(me, &old, &cells, Some(&me_body));
                    self.shadow_regs.insert(
                        me,
                        ShadowReg {
                            key: me_key,
                            cells: cells.clone(),
                        },
                    );
                    registered_cells += cells.len();
                    cells
                }
            };
            self.shadow_bodies.push(ShadowBody {
                id: me,
                state: self.driver.as_mut().expect(BODY).sim.obj.state,
                setup: me_setup,
                scale: self.driver.as_mut().expect(BODY).sim.obj.scale,
                pos: me_pos,
                cells: me_cells,
            });
            // Objects that left the table leave their cells (`remove_shadows_from_cells`).
            let gone: Vec<u32> = self
                .shadow_regs
                .keys()
                .filter(|id| !seen.contains(id))
                .copied()
                .collect();
            for id in gone {
                if let Some(g) = self.shadow_regs.remove(&id) {
                    self.land.patch_dynamic(id, &g.cells, &[], None);
                }
            }
            // Item HB1: the house objects the barrier can find (`collision.md` §3.16.3
            // step 5) — every held object's owner / DB / pscript, rebuilt only when the
            // directory's house state moved (a create, a teardown, `0x0248`, the
            // property updates); the handle refresh below carries it with the dynamics.
            if self.session.house_rev() != self.house_rev_seen {
                self.house_rev_seen = self.session.house_rev();
                self.land.set_houses(self.session.house_access_map());
            }
            self.land.refresh_handle();
            self.driver
                .as_mut()
                .expect(BODY)
                .set_landscape(self.land.handle());
        }
        let me_pos = self.driver.as_mut().expect(BODY).position();
        let land = self.land.handle();
        // Item FX10: the tracked bodies' placements this frame read THE loaded landscape
        // (`world/cells.md` §3.8.1) — the one the bodies below are placed on.
        self.motions.set_landscape(&land);
        for r in rows {
            let frame = ac_dat::setup::Frame {
                origin: r.pos.origin,
                quat: r.pos.quat,
            };
            if r.movement_arm {
                let first = self.motions.get(r.id).is_none();
                // Item RB2 — `remote-objects.md` §3.1 step 2: the weenie is attached BEFORE
                // `set_description`, so the create's movement meets `IsCreature`.
                self.motions.set_weenie(
                    r.id,
                    ac_physics::collide::Weenie::from_create(r.bitfield, r.object_type),
                );
                // Item PCRE2 — `set_description` writes +0xCC := the create's autonomous word
                // BEFORE it applies the payload (§3.10's fresh row, A·R498).
                let autonomous = self
                    .session
                    .objects()
                    .find(|o| o.gid.0 == r.id)
                    .is_some_and(|o| o.movement_autonomous);
                self.motions.set_create_autonomous(r.id, autonomous);
                // Item PCRE3 — §3.10 ¶"A type 6–9 create body…" (b): a MoveToObject /
                // TurnToObject target resolved as on `0xF74C`; an unheld gid takes the
                // decoder's own fallback.
                let target = match (&r.motion_body, first) {
                    (Some(body), true) => self.movement_target(body),
                    _ => None,
                };
                let d = self.dats.parts_mut();
                self.motions.observe_body(
                    &mut crate::motions::Records {
                        portal: d.portal,
                        cache: d.mesh_cache,
                    },
                    r.id,
                    r.pos.objcell_id,
                    frame,
                    r.scale,
                    r.setup_id,
                    r.mtable_id,
                    r.style,
                    r.motion_body.as_ref(),
                    target,
                    now,
                );
                // Item PP1: what a newly tracked creature (a corpse's create
                // included) was seeded from — the recorded kills measure the standing
                // corpses with it.
                if first && self.motions.get(r.id).is_some() {
                    let note = self
                        .session
                        .objects()
                        .find(|o| o.gid.0 == r.id)
                        .and_then(|o| o.movement_note.clone())
                        .unwrap_or_default();
                    println!(
                        "motion: {:#010x} tracked from its create — {note}; applied style {:?} forward {:?}",
                        r.id,
                        self.motions.get(r.id).map(|m| m.style),
                        self.motions.get(r.id).map(|m| m.command)
                    );
                }
                // Item RC4 — `remote-objects.md` §3.1 step 2: the weenie is made and
                // attached BEFORE `set_description` and `enter_world`, so the placement's
                // `OBJECTINFO::init` reads IS_PLAYER / IS_PK / IS_PKLITE / IS_IMPENETRABLE
                // off it (`collision.md` §3.15.3) — a player arriving on a player is not
                // spiralled clear of him (the exemption).
                self.motions.set_weenie(
                    r.id,
                    ac_physics::collide::Weenie::from_create(r.bitfield, r.object_type),
                );
                // Item HB1: a remote PLAYER's own transition tests the barrier too
                // (§3.16.3 reads IS_PLAYER off any mover) — her `_monarch` and bypass.
                let monarch = self
                    .session
                    .objects()
                    .find(|o| o.gid.0 == r.id)
                    .and_then(|o| o.monarch)
                    .unwrap_or(0);
                self.motions.set_barrier_identity(
                    r.id,
                    monarch,
                    crate::can_bypass_move_restrictions(r.bitfield),
                );
                // Item BL1: her `PhysicsState` is the server's word (the tree's —
                // the create's, then each `0xF74B`), never the constructor's default.
                // Item RC3: the create's `autonomous` word is her
                // `last_move_was_autonomous` (`movement.md` §3.10); her placement's
                // `HitGround` re-applies her interpreted state either way (§3.4,
                // item DP1: her weenie is not the player's). Item PCRE2: written by `observe`,
                // before her create's movement.
                let word = self.object_state_word(r.id);
                self.motions.set_state(r.id, word);
                // Item RC1 — `remote-objects.md` §3.1 steps 4–5: a parentless create is
                // PLACED (`enter_world(1)`, `PLACEMENT | SLIDE`) after `set_description`
                // (movement under the ctor state, then the server's word) and before it
                // goes live. Item OB1: `enter_world` prints the one `placement:` line
                // (caller, requested → placed, the push-out, the snap, the ring, why the
                // spot was refused, contact, pass / fail, the word).
                if first && self.motions.get(r.id).is_some() {
                    let land = self.land.handle();
                    let _ = self.motions.enter_world(r.id, &*land);
                }
                // Item CO5b: the jam instrument names her and prints for her
                // within 4 m of the player (into the per-launch console log).
                self.motions.jam_log = true;
                self.motions.trace_steps = self.args.trace_steps;
                let name = self.object_name(r.id);
                self.motions.set_name(r.id, &name);
                // DG3b/DG9: §3.11/§3.11.1 — a new `0xF748` is a node to walk
                // toward (applying its heading unless a node runs) or a blip;
                // dropped without contact, placed whole beyond 96 m.
                self.motions.receive_position(
                    r.id,
                    r.pos.objcell_id,
                    frame,
                    r.updates,
                    r.has_contact,
                    r.teleport_newer,
                    me_pos,
                );
            }
            // A body is placed from the wire's position; the directory holds
            // the body's own position while it falls, so the wire's update
            // count is what says "a NEW position arrived".
            // HH12b: the guard is taken per body, inside the closure, so no
            // lock is held across the observe loop.
            // Item HH13c: through the SETUP `DBOCache` — a hit for a record
            // the dynamics tick already linked.
            let dats = &mut self.dats;
            let mut setup = || {
                dats.setup(ac_types::DataId::new(r.setup_id?))
                    .map(|s| (*s).clone())
            };
            // Item OB1 — ONE PhysicsObj per object: a tracked object's body is its
            // motion sim (`remote-objects.md` §3.1 steps 4–5 place it once). Before
            // OB1 every GRAVITY object ALSO got a body here — a second PhysicsObj with
            // id 0 and the default weenie, placed a second time (its own tracked body
            // refused its spot, so it spiralled; the chest's then fell 118.8 m) and
            // written into the directory the draw read.
            if self.motions.get(r.id).is_some() {
                self.bodies.forget(r.id);
                continue;
            }
            let placed = crate::scene::placed_position(&r.pos);
            self.bodies.observe(
                r.id,
                r.state,
                placed,
                r.updates,
                r.scale,
                &mut setup,
                r.friction,
                r.elasticity,
                r.velocity,
                r.omega,
                r.default_script,
                &*land,
                now,
                ac_physics::collide::Weenie::from_create(r.bitfield, r.object_type),
                r.teleport_ts,
            );
            // Item MO1: a newer `0xF748` for the body — `MoveOrTeleport`'s gates
            // (a missile included: `collision.md` §3.14.2's corrections); item GS1
            // adds gate 2's teleport arm.
            self.bodies.receive_position(
                r.id,
                placed,
                r.updates,
                r.has_contact,
                r.teleport_newer,
                r.teleport_ts,
                &*land,
            );
        }
        // Item DG3: `HandleUpdateTarget` (§3.8) — re-aim every creature whose
        // MoveToObject follows an object this frame's positions moved (the
        // player and every creature), before she is stepped.
        let me_pos = self.player_position();
        self.motions.retarget(
            me,
            me_pos,
            self.driver.as_mut().expect(BODY).sim.obj.cached_velocity,
        );
        for (id, pos) in retargets {
            // Item PB3 — the target's `cached_velocity` (§3.8.3 (f)): its simulated body's.
            let vel = self
                .motions
                .cached_velocity(id)
                .or_else(|| self.bodies.get(id).map(|b| b.obj.cached_velocity))
                .unwrap_or(glam::Vec3::ZERO);
            self.retarget_approaches(id, pos, vel);
        }
        // Item CO2 — §3.15.7 point 12: the creatures walk on the collision
        // surface as it stands this tick (the surface the player's driver
        // holds, dynamics included), where their cell is resident.
        {
            let l = self.land.handle();
            let resident = |cell: u32| {
                ac_physics::collide::Landscape::cell(&*l, cell).is_some()
                    || ac_physics::collide::Landscape::env_cell(&*l, cell).is_some()
            };
            self.motions.adopt_landscape(&land, &resident);
        }
        // Item C4/DG3: every tracked creature's MoveTo machine + queue + sequence
        // clocked on its own stepper; the hooks her crossed frames raise go to
        // the effects world's pass 2 as the player's do (`on_motion_events`).
        // Item CO5c: the player as a sticky target — his velocity is the
        // voyeur's half-second lead. Item PB3: his radius is `CPartArray::GetRadius`, the
        // Setup's cylinder × scale (`movement.md` §3.8.2 (c)).
        let me_vel = self.driver.as_mut().expect(BODY).sim.obj.cached_velocity;
        let me_r = self
            .part_array_of(me)
            .map_or(0.0, |p| p.setup_radius * p.scale);
        self.motions.set_player(me, me_pos, me_vel, me_r);
        // Item RS1: the selected object's `0xF748`s / `0xF74C`s print at any range.
        self.motions
            .set_selected(self.selected.as_ref().map(|(g, _)| *g));
        if swept {
            self.sweep_counts = crate::objmaint::SweepCounts {
                directory: self.session.objects().count(),
                swept: rows_swept,
                registered_cells,
                tracked: self.motions.len(),
                bodies: self.bodies.len(),
                lost: self.objmaint.lost_count(),
                player_ms: 0.0,
            };
        }
        self.stages.mark("phys-register");
        // **Item CO5f — one sweep, the GUID-bucket order, the player
        // interleaved** (`collision.md` §3.15.6, §3.15.9(f) 15): the local
        // player's `update_object` runs at HIS slot in the same order as every
        // creature's — not after them all. `drive()` takes the report from
        // `player_step`. Without a player id (pre-login) the creatures step alone.
        // **Item SW2 — every entry of the one sweep**: the gravity bodies and the doors join
        // the creatures and the player in the GUID-bucket order on the ONE creation sequence
        // (`quantum.md` §1 item 1, `collision.md` §3.15.6) — no pass before or after it.
        let doors_stepping = swept && self.doors_stepping;
        // Item OBJM3 — a LOST gravity body has no cell: `update_object` returns at once
        // (`world/portalspace.md` §4.4 (4) / (6)) until the drain or a write re-enters it.
        let mut others = if swept {
            let mut ids = self.bodies.ids();
            ids.retain(|g| !self.objmaint.is_lost(*g));
            ids
        } else {
            Vec::new()
        };
        if doors_stepping {
            others.extend(self.doors.ids());
        }
        let order = {
            let session = &self.session;
            self.motions
                .sweep_order((me != 0).then_some(me), &others, &|g| session.create_seq(g))
        };
        let probe0 = doors_stepping.then(|| self.door_probe());
        let quanta = self.doors_quanta.clone();
        let door_regs: std::collections::HashMap<u32, u32> = self
            .door_shadow_regs
            .iter()
            .map(|(id, (c, _))| (*id, *c))
            .collect();
        let base_land = self.land.handle();
        let cam_target = self
            .cam_set
            .targeting
            .then_some(self.cam_set.target_object_id);
        if swept {
            self.camera_target_at_slot = None;
        }
        let hooks = {
            let App {
                motions,
                driver,
                player_step,
                bodies,
                doors,
                session,
                camera_target_at_slot,
                dyn_records,
                ..
            } = self;
            let driver = driver.as_mut().expect(BODY);
            let mut player_verdict: Option<(Position, Position, ac_physics::object::StepVerdict)> =
                None;
            let mut player_ms = 0.0f64;
            let mut entry = |id: u32,
                             m: &crate::motions::Motions,
                             walk: &crate::motions::WalkSoFar|
             -> crate::motions::EntryStep {
                if id == me {
                    let before = driver.sim.obj.position;
                    // Item CO5h (§3.15.6): the entries stepped before his slot, where they
                    // NOW stand — the same overlay each creature's own step walks on (SW2:
                    // bodies moved and doors re-posed included).
                    let base = driver.sim.land.clone();
                    if !walk.is_empty() && !m.pre_co5h_stale_player_surface {
                        if let Some(b) = base.as_ref() {
                            driver.sim.land = Some(walk.overlay(b.clone()));
                        }
                    }
                    let t_player = std::time::Instant::now();
                    let r = driver.frame(now);
                    player_ms += t_player.elapsed().as_secs_f64() * 1000.0;
                    driver.sim.land = base;
                    let after = driver.sim.obj.position;
                    let vel = driver.sim.obj.cached_velocity;
                    let stepped = r.is_ok() && driver.sweep_delta().is_some();
                    if stepped {
                        player_verdict = Some((before, after, driver.sim.obj.last_step));
                    }
                    *player_step = Some(r);
                    // Item SW2 — `PlayerPhysicsUpdatedCallback` at his slot: `UpdateCamera`'s
                    // target as it stands HERE (a creature tracked, else the directory's
                    // position with the moves made earlier in the sweep).
                    if let Some(t) = cam_target {
                        *camera_target_at_slot = match m.position(t) {
                            Some(p) => {
                                let q = p.frame.quat();
                                Some((
                                    p.objcell.raw(),
                                    p.frame.origin,
                                    glam::Quat::from_xyzw(q.x, q.y, q.z, q.w),
                                ))
                            }
                            None => session.object(t).and_then(|o| o.position).map(|p| {
                                let moved: glam::Vec3 = walk
                                    .moves
                                    .iter()
                                    .filter(|mv| mv.0 == t)
                                    .map(|mv| mv.3)
                                    .sum();
                                let [w, x, y, z] = p.quat;
                                (
                                    walk.moves
                                        .iter()
                                        .rev()
                                        .find(|mv| mv.0 == t)
                                        .map_or(p.objcell_id, |mv| mv.2),
                                    glam::Vec3::from_array(p.origin) + moved,
                                    glam::Quat::from_xyzw(x, y, z, w),
                                )
                            }),
                        };
                    }
                    return crate::motions::EntryStep::Moved { before, after, vel };
                }
                if bodies.contains(id) {
                    // Item SW2 — a gravity body's `update_object` at its slot, on the surface
                    // the earlier entries left, the player where he stands at this slot.
                    let land = walk.overlay(base_land.clone());
                    return match bodies.step_one(id, now, &*land, m.player_pos()) {
                        Some((before, after, vel)) => {
                            crate::motions::EntryStep::Moved { before, after, vel }
                        }
                        None => crate::motions::EntryStep::Nothing,
                    };
                }
                if let (true, Some(p0)) = (doors.contains(id), probe0.as_ref()) {
                    // Item SW2 — a door's quanta at its slot: its probe sees the bodies moved
                    // before it and the player where he stands here; its new pose replaces its
                    // entry for every entry after it.
                    let probe = p0.walked(&walk.moves, m.player_pos());
                    // Item ST7c: each quantum's `UpdateParts` writes the door's RECORD.
                    for &q in &quanta {
                        doors.step_one(id, q as f32, &probe, dyn_records);
                    }
                    return crate::motions::EntryStep::Replaced(ac_physics::collide::ReplacedDyn {
                        id,
                        old_cell: door_regs.get(&id).copied(),
                        new: doors.entry_of(id, dyn_records),
                    });
                }
                crate::motions::EntryStep::Nothing
            };
            // Item PH2: the creatures step inside the one sweep; the player's own
            // frame runs every rendered frame (his sim carries the gate itself).
            let hooks = motions.step_sweep(now, swept, &order, (me != 0).then_some(me), &mut entry);
            // Item CO5h: the player's own verdict beside the creatures' lines.
            if let Some((before, after, v)) = player_verdict {
                motions.jam_player_step(now, &before, &after, &v);
            }
            (hooks, player_ms)
        };
        let (hooks, player_ms) = hooks;
        self.sweep_counts.player_ms = player_ms;
        for (gid, hooks) in hooks {
            self.effects.queue_anim_hooks(gid, hooks);
        }
        self.stages.mark("phys-step");
        // Item SW2: the doors stepped at their slots — their hooks onto the one anim-hook
        // queue (Item DH1, §3.4.2 steps 2–3), their new poses re-filed on the lists.
        if doors_stepping {
            for (gid, hooks) in self.doors.take_hooks() {
                self.effects.queue_anim_hooks(gid, hooks);
            }
            if self.patch_door_shadows() {
                self.land.refresh_handle();
                self.driver
                    .as_mut()
                    .expect(BODY)
                    .set_landscape(self.land.handle());
            }
        }
        self.player_sticky(now);
        self.adopt_body_moves();
        // MS1 (§3.14.4): a scripted missile that hit this tick plays its stored
        // `default_script` (a `PScriptType`) out of its own `PETABLE`, in its
        // own cell — the same table lookup `set_hidden` uses.
        // Item TOUCH2: every body's folded-`DoCollision` call, not missiles only — the
        // gravity bodies' (their create's script), then the creatures' and the player's
        // (the directory's stored `default_script`), one play per call.
        // Item TOUCH3 (§3.15.5): and the OTHER object a mirror's missile arm handed its
        // `+0x54` — an un-hide's `report_collision_start` re-reading a recorded gid whose
        // live word is a scripted missile — plays ITS stored script out of ITS `PETABLE`.
        let mut impacts = self.bodies.take_impacts();
        let mut owed = self.motions.take_default_script_plays();
        owed.extend(self.bodies.take_mirror_plays());
        if let (Some(me), Some(d)) = (self.session.player_id(), self.driver.as_mut()) {
            for _ in 0..d.sim.obj.take_default_script_plays() {
                owed.push(me.0);
            }
            owed.extend(d.sim.obj.take_mirror_default_script_plays());
        }
        for gid in owed {
            let stored = self.session.object(gid).and_then(|o| o.default_script);
            if let Some(pscript) = stored {
                impacts.push((gid, pscript));
            }
        }
        for (gid, pscript) in impacts {
            let obj = self.session.objects().find(|o| o.gid.0 == gid);
            let table_did = obj.and_then(|o| o.phstable_id).filter(|d| *d != 0);
            let Some(table_did) = table_did else { continue };
            // SF2 (`collision.md` §3.14.4): `play_default_script` =
            // `GetScript(default_script, default_script_intensity)` — the wire's pair.
            // Item MO1 — `render/particles.md` §3.2.2 (A·R292): a create (or a
            // re-describe) WITHOUT field 19 stores 0.0 — `UnPack`'s else arm writes it and
            // `set_description` copies it unconditionally — and 0.0 is an ordinary ask:
            // `GetScript` returns the key's FIRST entry (mod ≥ 0.0). No "play nothing" arm.
            let intensity = obj.and_then(|o| o.default_script_intensity).unwrap_or(0.0);
            let script = self
                .effects
                .records
                .table(&mut self.dats.portal(), table_did)
                .and_then(|t| t.get_script(pscript, intensity));
            self.log(&format!(
                "impact {gid:#010x}: play_default_script type {pscript:#x} @ {intensity} → {:?}",
                script.map(|d| format!("{:#010x}", d.raw()))
            ));
            if let Some(script) = script {
                self.effects
                    .play_script(&mut self.dats.portal(), gid, script.raw(), now);
            }
        }
        self.stages.mark("phys-bodies");
    }

    /// Item TOUCH1 — the player's collision reports of this frame's steps (step 23's
    /// `track_object_collision` / `report_collision_end(0)`, `physics/collision.md` §3.7,
    /// §3.7.1), logged; every creature's and missile's are cleared at its own step.
    pub fn log_collision_reports(&mut self) {
        self.log_player_collision_reports("step 23");
    }

    /// **The housing barrier's effect on the refused player** — `ACCWeenieObject::
    /// CanMoveInto`'s refuse tail (`physics/collision.md` §3.16.3 step 6, §3.16.7,
    /// item HB1), once per refused `check_entry_restrictions` call the sim
    /// recorded: if `_pscript ≠ 0` and the `CPlayerModule` exists and PlayerOption
    /// `0x16` DisableHouseRestrictionEffects is OFF — `intensity = clamp(0.1 · |v|,
    /// 0, 1)` (`GetGlobalVelocity` succeeds for every mover with a physics object,
    /// so the 0.5 fallback is unreachable here) — then `PlayScript(_pscript,
    /// intensity)` → `CPhysicsObj::play_script` → the MOVER's own
    /// `PhysicsScriptTable` (`GetScript`: the first entry whose `mod ≥ intensity`)
    /// → the one script queue. A mover with no table plays nothing. The
    /// `CreateBlockingParticleHook` in every ladder script (emitter id `0x7B5`)
    /// is what caps the bursts to one live at a time (`EffectsWorld` refuses it).
    /// The option changes only this: the refusal itself is unchanged.
    pub fn play_restriction_effects(&mut self, now: f64) {
        for line in self.session.take_house_notes() {
            self.log(&line);
        }
        // The local player's refusals, then every tracked remote player's (the
        // same refuse tail runs in HER `CanMoveInto` call on retail).
        let mut refusals: Vec<(u32, ac_physics::collide::transition::RestrictionRefusal)> =
            Vec::new();
        if let Some(me) = self.session.player_id().map(|p| p.0) {
            refusals.extend(
                self.driver
                    .as_mut()
                    .expect(BODY)
                    .sim
                    .obj
                    .take_restriction_refusals()
                    .into_iter()
                    .map(|r| (me, r)),
            );
        }
        refusals.extend(self.motions.take_restriction_refusals());
        if refusals.is_empty() {
            return;
        }
        let module_exists = self.session.player_description().is_some();
        let suppressed = self.player_option(0x16);
        for (gid, r) in refusals {
            let intensity = (0.1 * r.speed).clamp(0.0, 1.0);
            if r.unknown_house {
                self.log(&format!(
                    "barrier: {gid:#010x} refused at house {:#010x} — object not held (§3.16.3 step 5), no effect",
                    r.house
                ));
                continue;
            }
            if r.pscript == 0 || !module_exists || suppressed {
                self.log(&format!(
                    "barrier: {gid:#010x} refused by house {:#010x} pscript {:#x} |v| {:.3} — no effect (pscript 0 / no module / option 0x16 on)",
                    r.house, r.pscript, r.speed
                ));
                continue;
            }
            let table_did = self
                .session
                .object(gid)
                .and_then(|o| o.phstable_id)
                .filter(|d| *d != 0);
            let script = table_did.and_then(|did| {
                self.effects
                    .records
                    .table(&mut self.dats.portal(), did)
                    .and_then(|t| t.get_script(u32::from(r.pscript), intensity))
            });
            self.log(&format!(
                "barrier: {gid:#010x} refused by house {:#010x} pscript {:#x} |v| {:.3} intensity {intensity:.3} → {}",
                r.house,
                r.pscript,
                r.speed,
                script.map_or("no script".to_string(), |d| format!("{:#010x}", d.raw()))
            ));
            if let Some(script) = script {
                self.effects
                    .play_script(&mut self.dats.portal(), gid, script.raw(), now);
            }
        }
    }

    // ---- scene ----------------------------------------------------------------------

    /// The player's `Position` this frame — `CPhysicsObj::m_position`, the
    /// cell and a BLOCK-LOCAL frame (`camera.md` §3.13.1 item 1). This is what
    /// the camera, the draw and the pick read; nothing on the render path forms
    /// a world coordinate from it.
    pub fn player_position(&self) -> Position {
        self.body().position()
    }

    /// The body's position, `None` before the player's create (item LF4).
    pub fn body_position(&self) -> Option<Position> {
        self.driver.as_ref().map(|d| d.position())
    }

    /// The player's WORLD-MAP point — `block_origin + origin` — for the probe
    /// legs' distance prints and steering ONLY (`--probe-door`, `--probe-seam`,
    /// the threshold leg), which compare it against map points they build the
    /// same way. **Never a render-path quantity**: `render/camera.md` §3.13 —
    /// the client draws, picks and sweeps in `Position`s and relates two blocks
    /// by `get_block_offset` alone. See [`App::player_position`].
    pub fn player_world(&self) -> Vec3 {
        let p = self.body().position();
        let o = block_origin(DataId::new(p.objcell.raw()));
        Vec3::new(
            o[0] + p.frame.origin.x,
            o[1] + p.frame.origin.y,
            p.frame.origin.z,
        )
    }

    /// The player's stored render preferences (`Render::m_RenderPrefs`): the
    /// draw distance and the field of view.
    pub fn render_prefs(&self) -> crate::display::RenderPreferences {
        self.args.render_preferences().unwrap_or_default()
    }

    /// **The lens** — `Render.FieldOfView / (aspect − 0.1)`, a full vertical
    /// angle in radians (`world/portalspace.md` §1.2, `render/pipeline.md`
    /// §3.4). The world's projection, the pick ray and the tunnel all take it
    /// from here (§1.2: *"the tunnel's lens and the world's lens are one
    /// number"*).
    pub fn fov_y(&self, aspect: f32) -> f32 {
        self.render_prefs().fov_y(aspect)
    }

    /// **The frame's lens** — [`crate::worldframe::lens`] over this frame's
    /// override state: §1.2's game lens, or `Render::set_vdst` of the distance
    /// the ladder's fade is holding (§3.5). Every projection this App builds
    /// — the world plan, the pick ray, the tunnel, the captures — takes it from
    /// here, so the fade opens the SAME lens on all of them and the ray still
    /// agrees with the draw (board defect 61).
    pub fn lens(&self, aspect: f32) -> crate::worldframe::Lens {
        crate::worldframe::lens(&self.render_prefs(), self.override_fov_distance, aspect)
    }

    /// `SmartBox::GetOverrideFovDistance()` with no override armed
    /// (`portalspace.md` §3.5): the game lens over the game viewport's aspect
    /// as `1/tan(fovY/2)` — what `BeginTeleportAnimation` captures into
    /// `gameVDist` and what the fade eases back to.
    pub fn game_fov_distance(&self) -> f64 {
        let v = self.ui.game_viewport();
        let aspect = v.w.max(1) as f32 / v.h.max(1) as f32;
        crate::portalspace::override_fov_distance(self.fov_y(aspect))
    }

    /// `panels.md` §6.9.4's whole frame of `VividTargetIndicator` — **for the
    /// frame `plan` drew**: which of the twelve `VividIndicators` surfaces to
    /// draw, where, and in what colour. **It writes the five real elements** (item RC5,
    /// §6.9.4: `OnDraw` `MoveTo`s / `ResizeTo`s the container `0x10000038` — its four
    /// corner children follow their anchors — or moves the pointer `0x10000045`, installs
    /// each tinted image with `SetImage`, and writes both visibilities), and returns the
    /// same pictures as items for `--probe-ui` (one computation). On `Invalid_OSS` /
    /// `ObjectNotFound_OSS` (no box) it touches neither element.
    ///
    /// §6.9.6: the rectangle is a **per-rendered-frame product of the world
    /// pass** (`SmartBox::RenderNormalMode`, straight after `FlushAlphaList`,
    /// hands `OnDraw` `GetObjectBoundingBox`'s answer through the targetting
    /// callback), taken from the same `Render::viewer_pos` the pass drew every
    /// object against — never from the UI tick's camera. So this takes the
    /// frame's plan, and [`App::draw_ui_frame`] runs it once per drawn
    /// frame after the plan is taken (item SI1; before it the rectangle was
    /// composed at the HUD's 5 Hz cadence off a one-frame-stale matrix, which
    /// is the bounce reported).
    ///
    /// The gate is two switches and either one closes it: the PlayerOption
    /// `VividTargetingIndicator` (ordinal 0x0E) and the widget's own
    /// `m_bEnabled`, which for us is "there is a selection at all". Then
    /// `SetSelected`'s filter (§6.9.6.1(a), item D2): the player, anything the
    /// player owns, anything IN_CONTAINER — three refusals, OR-ed.
    pub fn vivid_items_for(
        &mut self,
        plan: &crate::worldframe::FramePlan,
    ) -> Vec<ac_ui::draw::DrawItem> {
        use bind::vivid::elements as ve;
        let g = &self.ui.gameplay;
        let (Some(container), Some(pointer)) = (g.get_element(ve::BOX), g.get_element(ve::POINTER))
        else {
            return Vec::new();
        };
        // Both elements hidden — the disabled / display-off / target-0 row of §6.9.6's
        // visibility table (item RC5: `OnDraw` writes both on every frame it handles).
        // The clear itself hides them too, with no frame (item PIPS2, [`App::vivid_hide_both`]).
        let hide_both = |app: &mut Self| app.vivid_hide_both();
        let Some(target) = self.selected.as_ref().map(|(g, _)| *g) else {
            hide_both(self);
            return Vec::new();
        };
        let enabled = self
            .session
            .player_description()
            .and_then(|d| {
                bind::player_option_value(&d.module, bind::vivid::OPTION_VIVID_TARGETING_INDICATOR)
            })
            .unwrap_or(false);
        if !enabled {
            hide_both(self);
            return Vec::new();
        }
        // §6.9.6.1(a): `SmartBox::target_object_id` is `SetSelected`'s FILTERED
        // id, re-run on the events it names ([`App::vivid_set_selected`]); 0
        // hides both elements before any projection.
        if self.vivid_target != target {
            hide_both(self);
            return Vec::new();
        }
        // `ObjectNotFound_OSS` / `Invalid_OSS`: `OnDraw` touches neither element —
        // they keep the last frame's place and visibility (§6.9.6, item RC5).
        let Some(bb) = self.bounding_box_for(plan, target) else {
            return Vec::new();
        };
        // The colour is `gmRadarUI::GetBlipColor(selectedID)` VERBATIM — the
        // same ladder the radar's blips run, on the same object. Not a fork.
        let color = self.vivid_color(target);
        let viewport = self.ui.game_viewport();
        // The elements' boxes are parent-relative: the SBOX is their parent (§6.9.4).
        let origin = self.ui.gameplay.elements[container]
            .parent
            .map(|p| self.ui.gameplay.abs_rect(p))
            .map_or((0, 0), |r| (r.x, r.y));
        let draw = bind::vivid::on_draw(viewport, bb.target);
        let mut out = Vec::new();
        match draw {
            // `ObjectOnscreen_OSS`: `MoveTo` + `ResizeTo` the container (its four
            // corner-anchored children follow), `SetVisible(1)`; the pointer `SetVisible(0)`.
            bind::vivid::Indicator::OnScreen { boxed, arrows } => {
                self.ui
                    .gameplay
                    .move_to(container, boxed.x - origin.0, boxed.y - origin.1);
                let bounds = self.ui.input.bounds;
                self.ui
                    .gameplay
                    .resize_to(container, boxed.w, boxed.h, bounds);
                for (el, (rect, ind)) in ve::CORNERS.iter().zip(arrows) {
                    let Some(i) = self.ui.gameplay.find_in_subtree(container, *el) else {
                        continue;
                    };
                    let did = self.ui.vivid_indicators.get(&ind).copied();
                    self.ui
                        .gameplay
                        .set_runtime_image(i, did.map(|d| (d, color)));
                    if let Some(did) = did {
                        out.push(ac_ui::draw::DrawItem::Tinted {
                            element: *el,
                            rect,
                            surface: did,
                            color,
                            clip: None,
                        });
                    }
                }
                self.ui.gameplay.set_visible(container, true);
                self.ui.gameplay.set_visible(pointer, false);
            }
            // `ObjectOffscreen_OSS`: the container `SetVisible(0)`; the pointer's image by
            // bearing, `MoveTo` (the clamp), `SetVisible(1)`.
            bind::vivid::Indicator::OffScreen { rect, indicator } => {
                self.ui.gameplay.set_visible(container, false);
                let did = self.ui.vivid_indicators.get(&indicator).copied();
                self.ui
                    .gameplay
                    .set_runtime_image(pointer, did.map(|d| (d, color)));
                self.ui
                    .gameplay
                    .move_to(pointer, rect.x - origin.0, rect.y - origin.1);
                self.ui.gameplay.set_visible(pointer, true);
                if let Some(did) = did {
                    out.push(ac_ui::draw::DrawItem::Tinted {
                        element: ve::POINTER,
                        rect,
                        surface: did,
                        color,
                        clip: None,
                    });
                }
            }
        }
        out
    }

    /// One `gmRadarUI::UpdateCompassTokens` tick (`panels.md` §6.9.5), whole —
    /// the ring's ONLY writer, so `--probe-ui` exercises production by calling
    /// this rather than by re-deriving the placement beside it.
    ///
    /// `heading` is `CPhysicsObj::get_heading` in degrees (0 = world north,
    /// clockwise) — the widget's own source, **not** the blips' player-space
    /// transform. The body is skipped whole while it is bit-identical to the
    /// cached value, so the ring repaints on a turn while the blips run at every
    /// tick.
    pub fn update_compass(&mut self, heading_deg: f32) {
        let Some(moves) = self.ui.compass.update(heading_deg) else {
            return;
        };
        for (element, x, y) in moves {
            if let Some(i) = self.ui.gameplay.get_element(element) {
                self.ui.gameplay.move_to(i, x, y);
            }
        }
    }

    /// `SetSelected`'s colour: `gmRadarUI::GetBlipColor(selectedID)`, run over
    /// the same live state the radar's own ladder reads. UNDIMMED — the
    /// brightness rule belongs to `DrawObjects`, not to `GetBlipColor`.
    pub fn vivid_color(&self, target: u32) -> u32 {
        let me = self.session.player_id().map(|i| i.0).unwrap_or(0);
        // Item UIFRAME1: keyed reads of the object table (this runs every drawn frame a target
        // is selected), not scans.
        let my_weenie = self.session.object(me);
        let state = bind::PlayerRadarState {
            gid: me,
            is_pk: my_weenie
                .is_some_and(|o| bind::blips::virt::is_pk(self.session.object_bitfield(o.gid.0))),
            is_pk_lite: my_weenie.is_some_and(|o| {
                bind::blips::virt::is_pk_lite(self.session.object_bitfield(o.gid.0))
            }),
            monarch: my_weenie.and_then(|o| o.monarch),
        };
        let fellows: Vec<u32> = self
            .session
            .fellowship()
            .roster()
            .iter()
            .map(|(id, _)| *id)
            .collect();
        let fel = bind::FellowshipView {
            members: &fellows,
            leader: self.session.fellowship().leader().map(|i| i.0),
        };
        let Some(o) = self.session.object(target) else {
            return bind::blips::packed(bind::blips::role::DEFAULT, 1.0);
        };
        let ro = bind::RadarObject {
            gid: o.gid.0,
            bitfield: self.session.object_bitfield(o.gid.0),
            blip_color: o.blip_color,
            radar_enum: o.radar_enum,
            object_type: o.object_type,
            monarch: o.monarch,
            has_physics: true,
        };
        bind::blips::packed(bind::blips::blip_color(&ro, &state, fel), 1.0)
    }

    /// §6.9.6 `SmartBox::GetObjectBoundingBox` for the frame `plan` drew —
    /// what actually produces the rectangle `OnDraw` is handed, and it is
    /// **not a model bounding box**: the projection of two corners of a
    /// view-aligned square around the target's SELECTION SPHERE, so its size
    /// follows the authored sphere and the distance and nothing else.
    /// [CORRECTED 2026-09-07 — A36 read §6.9.4's phrase *"the target's screen
    /// bounding rectangle"* as the projected model AABB. A·R53 settled it.]
    ///
    /// **Position end to end** (`render/camera.md` §3.13, A·R115): the target
    /// is its own `m_position` — [`App::selection_position_of`]: a free-standing
    /// object's wire frame, a CHILD's composed hand frame (item D2,
    /// §6.9.6.1(b)) — and the viewer is `plan.viewer`,
    /// `Render::viewer_pos` — the drawn camera's cell and frame, the space
    /// every object in this frame was pushed into. The arithmetic is
    /// [`bind::vivid::bounding_box`]; this body only says whose position.
    /// `None` is `ObjectNotFound_OSS` — no drawable object by that id.
    pub fn bounding_box_for(
        &mut self,
        plan: &crate::worldframe::FramePlan,
        target: u32,
    ) -> Option<bind::vivid::BoundingBox> {
        let e = self.dyn_entries.iter().find(|e| e.gid == target)?.clone();
        let at = self.selection_position_of(target)?;
        self.selection_at = Some((target, at));
        let sphere = self.selection_sphere(e.setup);
        let viewport = self.ui.game_viewport();
        Some(Self::bounding_box_of(plan, &at, e.scale, sphere, viewport))
    }

    /// [`App::bounding_box_for`] off the CACHES alone (`&self`) — the sphere
    /// and the `Position` the frame's own call filled — for the sidecar line,
    /// written after it. `None` when the target is not drawable or the frame
    /// never projected it.
    pub fn bounding_box_cached(
        &self,
        plan: &crate::worldframe::FramePlan,
        target: u32,
    ) -> Option<bind::vivid::BoundingBox> {
        let e = self.dyn_entry(target)?;
        let sphere = *self.selection_spheres.get(&e.setup)?;
        let at = self.selection_at.filter(|(g, _)| *g == target)?.1;
        Some(Self::bounding_box_of(
            plan,
            &at,
            e.scale,
            sphere,
            self.ui.game_viewport(),
        ))
    }

    /// Item DL1 (2026-10-05): the resident dynamics list and its gid index, written together
    /// — the only place [`App::dyn_entries`] is replaced.
    pub fn set_dyn_entries(&mut self, entries: Vec<crate::scene::DynEntry>) {
        self.dyn_entry_at.clear();
        for (i, e) in entries.iter().enumerate() {
            self.dyn_entry_at.entry(e.gid).or_insert(i);
        }
        self.dyn_entries = entries;
    }

    /// Item DL1: `gid`'s resident dynamics entry by [`App::dyn_entry_at`] — the first entry
    /// with that gid, as `dyn_entries.iter().find` answered, without the walk.
    pub fn dyn_entry(&self, gid: u32) -> Option<&crate::scene::DynEntry> {
        self.dyn_entries.get(*self.dyn_entry_at.get(&gid)?)
    }

    /// Item D2 (§6.9.6.1(b)): the selected object's `m_position` —
    /// [`crate::play::effects::selection_position`] over this App's live
    /// sources. A child's is its composed hand frame, never its parent's origin.
    /// **Item PP1 — `obj->m_position` of an UNPARENTED object, as it is drawn**
    /// (`render/camera.md` §3.13, `ui/panels.md` §6.9.6: the selection's target is
    /// the object's own `m_position`). A tracked creature's is its INTEGRATED
    /// position — the sim the draw is synced from (`Motion::sync`), which collision
    /// may have held short of the last `0xF748`; any other object's is its entry's
    /// (the wire's, or a body's written-back one). The ONE source for the pips and
    /// the range sweep (PK1's `physics_position_of`).
    pub fn object_m_position(&self, gid: u32) -> Option<Position> {
        if let Some(p) = self.motions.position(gid) {
            return Some(p);
        }
        let e = self.dyn_entries.iter().find(|e| e.gid == gid)?;
        Some(crate::play::effects::frame_position(e.objcell, &e.frame))
    }

    pub fn selection_position_of(&mut self, gid: u32) -> Option<Position> {
        let attach = self.dyn_entries.iter().find(|e| e.gid == gid)?.attach;
        // Item PP1: an unparented object's target is its drawn `m_position`.
        if attach.is_none() {
            return self.object_m_position(gid);
        }
        // The parent Setup's holding location, looked up before the sources
        // borrow the App (the SETUP `DBOCache` takes `&mut`).
        let hold = attach.and_then(|a| {
            let ps = self.dyn_entries.iter().find(|p| p.gid == a.parent)?.setup;
            let s = self.dats.setup(DataId::new(ps))?;
            s.holding_locations
                .iter()
                .find(|l| l.key == a.location_id)
                .cloned()
        });
        let in_view = |cell: u32| self.land_cell_in_view(cell);
        let src = self.owner_sources(&in_view);
        crate::play::effects::selection_position(&src, gid, &|_, _| hold, false)
    }

    /// The one call: `obj->m_position` (the selection's `Position`, item D2),
    /// `Render::viewer_pos` from the plan.
    fn bounding_box_of(
        plan: &crate::worldframe::FramePlan,
        target: &Position,
        scale: f32,
        sphere: bind::vivid::SelectionSphere,
        viewport: Rect,
    ) -> bind::vivid::BoundingBox {
        bind::vivid::bounding_box(&bind::vivid::BoundingBoxInputs {
            viewer: &plan.viewer,
            view_proj: plan.view_proj,
            viewport,
            target,
            sphere,
            // Step 3 — the part array's `scale`: this client's object scale is
            // one uniform factor, so the componentwise centre scale and the
            // `scale.z` radius scale coincide.
            scale,
        })
    }

    /// §6.9.6 step 3's sphere, cached by setup DID: `CSetup::selection_sphere`,
    /// **unscaled** — the caller applies the part array's scale.
    ///
    /// With no part array or no setup the call fails and the body substitutes
    /// centre `(0, 0, 0.1)` radius `0.1` — a 0.2-unit ball at the object's own
    /// origin, which is what a target with no drawable parts gets. A GfxObj
    /// static has no `CSetup` at all and takes that same substitute.
    ///
    /// A record that *does* parse and carries a zero-radius sphere is NOT a
    /// failure and is not substituted: it yields a zero-sided square, and
    /// §6.9.4's inflate-by-one-corner floor is what catches that. Adding a
    /// radius test here would be an invention on top of a spec that has one.
    pub fn selection_sphere(&mut self, setup: u32) -> bind::vivid::SelectionSphere {
        if let Some(s) = self.selection_spheres.get(&setup) {
            return *s;
        }
        let found = if divine_type(DataId::new(setup)) == DB_TYPE_SETUP {
            self.dats
                .portal()
                .setup(DataId::new(setup))
                .ok()
                .flatten()
                .map(|m| bind::vivid::SelectionSphere {
                    centre: m.selection_sphere.center,
                    radius: m.selection_sphere.radius,
                })
        } else {
            None
        };
        let sphere = found.unwrap_or(bind::vivid::SelectionSphere::NO_SETUP);
        self.selection_spheres.insert(setup, sphere);
        sphere
    }

    /// The frame's view-projection, off the chase camera and the §3.6 game
    /// viewport. Factored out of [`App::frame`] so the headless `--probe-ui`
    /// can build the same matrix the world pick reads (`view_proj` is only
    /// written on a real drawn frame, and the gate never draws one).
    pub fn view_projection(&self) -> Mat4 {
        let game_view = self.ui.game_viewport();
        let aspect = game_view.w.max(1) as f32 / game_view.h.max(1) as f32;
        let l = self.lens(aspect);
        convert::view_to_clip_near(l.fov_y, aspect, l.znear, l.zfar)
            * convert::view_from_world(&self.cam.frame())
    }

    /// The player's own compass heading as this client's radian yaw — 0 = north,
    /// positive counter-clockwise. `camera.md` §3.3 works in the pivot object's
    /// frame, and for all locomotion that frame is pure-Z, so this one angle is the
    /// whole of `localtoglobalvec`.
    pub fn player_yaw(&self) -> f32 {
        let q = self.body().position().frame.quat();
        let fwd = glam::Quat::from_xyzw(q.x, q.y, q.z, q.w) * Vec3::Y;
        (-fwd.x).atan2(fwd.y)
    }

    /// Item MJ1 — the local player's `StickyManager` (`movement.md` §3.11.2): the §3.8
    /// Sticky bit's hand-off (`BeginNextNode` on an empty queue → `StickTo(gid)`,
    /// §3.8.3 (d)) and a type-0 payload's `sticky_gid` (§3.11.2 (c) 1, after the MoveTo
    /// is cancelled) both `StickTo` with the target's position and radius; the target's
    /// voyeur updates reach his stick on the creatures' cadence. The stick steers his
    /// heading onto the live bearing for its 1.0 s (§3.11.2 (f), (h)).
    fn player_sticky(&mut self, now: f64) {
        let handoff = self
            .driver
            .as_mut()
            .expect(BODY)
            .sim
            .moveto
            .sticky_handoff
            .take();
        let payload = self.driver.as_mut().expect(BODY).pending_stick.take();
        if payload.is_some() {
            self.driver.as_mut().expect(BODY).sim.moveto.cancel();
        }
        if let Some(gid) = payload.or(handoff) {
            let (pos, radius) = match self.motions.resolve_target(gid) {
                Some((p, _, r)) => (Some(p), r),
                None => (None, 0.0),
            };
            self.driver
                .as_mut()
                .expect(BODY)
                .sim
                .obj
                .stick_to(gid, radius, pos, now);
            self.log(&format!(
                "StickTo {gid:#010x} ({}) — the player's stick, 1.0 s{}",
                if payload.is_some() {
                    "sticky 0xF74C"
                } else {
                    "the MoveTo's Sticky hand-off"
                },
                if pos.is_none() {
                    ", target unresolved"
                } else {
                    ""
                }
            ));
        }
        for (target, pos, vel) in self.motions.take_player_feed() {
            if let Some(st) = self.driver.as_mut().expect(BODY).sim.obj.sticky.as_mut() {
                if st.target == target {
                    st.voyeur_update(&pos, vel);
                }
            }
        }
    }

    /// `MoveToManager::HandleUpdateTarget` (`movement.md` §3.8 "Followed objects") for
    /// EVERY approach that follows `target` — the creatures' and the local player's (item
    /// MF2): the same update, one path. Only a MoveToObject re-aims
    /// (`MoveToManager::retarget` rewrites the move node alone).
    fn retarget_approaches(&mut self, target: u32, pos: Position, vel: glam::Vec3) {
        self.motions.retarget(target, pos, vel);
        if self.driver.as_mut().expect(BODY).sim.moveto.followed == Some(target) {
            let now = self.now();
            self.driver
                .as_mut()
                .expect(BODY)
                .sim
                .moveto
                .retarget(pos, vel, now);
        }
    }

    /// `camera.md` §3.3's **goal** — where the follow model wants the camera right
    /// now, before §3.4 smooths anything. Pure: a function of the player's frame and
    /// [`App::cam_set`], with no state of its own.
    ///
    /// **The placeholder pose is gone — board defect 77.** This used to be a scalar
    /// chase distance from a target 1.8 m above the feet at a fixed −0.18 rad pitch,
    /// and A44 recorded that §3.5's constants were not commensurate with it. They now
    /// are: the pose is §3.1's shipped one, a pivot at player + `(0, 0, 1.5)` and a
    /// viewer offset of `(0, −2.75, +0.825)` — `1.1 ×` the `CAMERA_DEFAULT_*` pair,
    /// because `gmGamePlayUI::UseTime` pins `CameraSet::scale = 1.1` every frame —
    /// whose z of 0.825 is what pushes §3.3.1 past its `z <= 0.75` knife-edge into
    /// `LOOK_AT_PIVOT` and gives retail its ~16.7° downward pitch. The camera is
    /// therefore **much closer and tipped down** where it used to sit 10 m back and
    /// nearly level; §3.1 is explicit that skipping the 1.1 pin is what puts a
    /// client's horizon at mid-screen, and ours was at ~40 % against retail's ~21 %.
    ///
    /// All of the arithmetic is [`CameraSet::goal`]; this body only says whose frame
    /// — and whose CELL: the goal is stamped with `current`'s `objcell_id`
    /// (`camera.md` §3.13.3), and `current` is `SmartBox::viewer`, the DRAWN swept
    /// eye ([`App::cam`]), never the sought position (§3.13.3.1, A·R373, item CA2).
    pub fn camera_goal(&self) -> Pose {
        self.cam_set.goal_tracking(
            &self.player_position(),
            self.cam.cell,
            self.player_yaw(),
            self.camera_target(),
            self.camera_slope(),
        )
    }

    /// §3.3's slope arm's inputs (item OP1): the ring's mean (pushed by
    /// [`App::update_camera`] on each camera step the arm runs) and, when the player is in
    /// contact (`CONTACT_TS`), the contact plane's normal. `None` while the arm is off
    /// (`Camera.AlignToSlope` clear, or no `ALIGN_WITH_PLANE`).
    fn camera_slope(&self) -> Option<ac_render::cameraset::SlopeInput> {
        if !self.cam_set.slope_arm_active() {
            return None;
        }
        let obj = &self.driver.as_ref().expect(BODY).sim.obj;
        Some(ac_render::cameraset::SlopeInput {
            avg: self.cam_set.velocity_mean(),
            contact_normal: obj
                .contact()
                .then(|| obj.contact_plane.map(|c| c.plane.normal))
                .flatten(),
        })
    }

    /// §3.3's `GetObjectA(target_object_id)` while `targeting` (`render/camera.md`
    /// §3.12.1): the tracked creature's live position (her own sim's), else her wire
    /// position; `None` when the object is gone.
    fn camera_target(&self) -> Option<(u32, Vec3, glam::Quat)> {
        if !self.cam_set.targeting {
            return None;
        }
        let id = self.cam_set.target_object_id;
        // Item SW2: `UpdateCamera` runs at the player's slot of the sweep — the target as it
        // stood there, recorded by his entry.
        if let Some(t) = self.camera_target_at_slot {
            return Some(t);
        }
        if let Some(p) = self.motions.position(id) {
            let q = p.frame.quat();
            return Some((
                p.objcell.raw(),
                p.frame.origin,
                glam::Quat::from_xyzw(q.x, q.y, q.z, q.w),
            ));
        }
        let p = self.session.objects().find(|o| o.gid.0 == id)?.position?;
        let [w, x, y, z] = p.quat;
        Some((
            p.objcell_id,
            Vec3::from_array(p.origin),
            glam::Quat::from_xyzw(x, y, z, w),
        ))
    }

    /// Put the camera on a pose outright — §3.4's rigid arm, without going through it.
    ///
    /// Writes the sought position AND the drawn one, as `set_viewer(.., snap = 1)`
    /// does (`camera.md` §3.11); the next [`App::update_viewer`] sweeps it. The
    /// pose's cell becomes both `Position`s' cell.
    pub fn camera_set(&mut self, pose: Pose) {
        self.viewer_sought = Position::new(LandcellId(pose.cell), AcFrame::from_origin(pose.pos));
        self.cam.cell = pose.cell;
        self.cam.pos = pose.pos;
        self.cam.yaw = pose.yaw;
        self.cam.pitch = pose.pitch;
    }

    /// `camera.md` §3.12's teleport rung: `SmartBox::PlayerPositionUpdated(teleport=1)`
    /// calls `set_viewer(player->m_position, snap = 1)`, writing **both** the viewer and
    /// the sought position to the player's exact origin — so a portal hard-snaps the
    /// camera into the character and the next tick lerps it back out to the offset. The
    /// same body snaps a non-teleport correction only when it exceeds
    /// `GetAutonomyBlipDistance`; a small one is lerped like anything else.
    ///
    /// Without this the smoothing added for defect 72 would fly the camera across the
    /// landscape after every portal — a defect the drift would itself have introduced.
    pub fn camera_snap_to_player(&mut self) {
        // `set_viewer(player->m_position)` → `SetPlayerPosition`: the listener is the
        // player's BODY here (`audio/sound.md` §3.5.4, item SN4).
        self.sound_listener_to_body();
        let g = self.camera_goal();
        let p = self.player_position();
        // Item SC1: `set_viewer(player->m_position)` keys the sky cells (§3.10.6.1(g.1)).
        self.sky_set_viewer(p.objcell.raw());
        self.camera_set(Pose {
            cell: p.objcell.raw(),
            pos: p.frame.origin,
            yaw: g.yaw,
            pitch: g.pitch,
        });
    }

    /// `camera.md` §3.4's smoothing, on §3.4.1's clock — **board defect 72**: retail
    /// coasts after you let go, and that annoyance was asked for back (the drift is part
    /// of aiming the camera).
    ///
    /// Every number and every rule is in [`ChaseSmoothing`], which is where they can be
    /// tested; this body only supplies the goal and the clock. That split is the point:
    /// a camera law written inline in a `winit` binary is a law no gate can reach.
    ///
    /// It now also drives §3.8.0's **first** job, on the same principle: the six held
    /// verbs are integrated by [`CameraSet::update`] — every render frame, always at
    /// `rate = 1.0`, and *not at all* while mouselook is held — and §3.7's player fade
    /// is read off the resolved camera afterwards.
    ///
    /// **The lerp's `current` is the DRAWN viewer** (`camera.md` §3.3's input line,
    /// §3.13.3.1, A·R373, item CA2): `PlayerPhysicsUpdatedCallback` hands
    /// `&SmartBox::viewer` — last frame's swept eye, its cell and block-local frame
    /// ([`App::cam`]) — to `UpdateCamera`, and copies whatever comes back into
    /// `viewer_sought_position`. Every return carries that viewer's cell, so the
    /// sought position takes the drawn viewer's cell every physics quantum; nothing
    /// re-cells it otherwise. [`App::update_viewer`] then sweeps the eye out to it
    /// every frame (§3.4.1: the lerp on the 30 Hz quantum, the sweep per frame off
    /// the same, unchanged goal) and the sweep re-cells the drawn viewer.
    /// **Item TP7 — `CPhysicsObj::reenter_visibility` for the player** (`physics/collision.md`
    /// §3.10 (3), A·R437): a far teleport left him with NO cell at the requested position. On
    /// every viewer update while that holds — `update_viewer`'s retry, and so also the call after
    /// the destination's cells load (`InitObjCell`'s drain) — the `0x11` placement runs once the
    /// ONE loaded landscape holds his cell (the cell derived from the point), and the viewer is
    /// re-snapped to his stored position until he lands. A refusal leaves him with no cell for the
    /// next call; nothing ever puts him back at the old spot.
    pub fn player_reenter_visibility(&mut self) {
        if !self.driver.as_ref().is_some_and(|d| d.no_cell) {
            return;
        }
        let land = self.land.handle();
        let pos = self.driver.as_ref().expect(BODY).position();
        if crate::motions::cell_held(&*land, &pos) {
            let d = self.driver.as_mut().expect(BODY);
            d.set_landscape(land);
            let rep = d.reenter_visibility();
            if rep.free {
                self.dyn_dirty = true;
                // Item TPVIS1: the placement is a SetPosition, which replaces the
                // registration wholesale (`world/objects.md` `reenter_visibility`;
                // `collision.md` §3.10 (3), §3.8.1(h) point 6) — the next pose walks it
                // again, whatever an earlier walk this frame latched while his cell
                // was not resident.
                self.dyn_player_frame = None;
                self.dyn_player_posed = None;
                return;
            }
        }
        self.camera_snap_to_player();
    }

    pub fn update_camera(&mut self) {
        // Item LF4 — no body before the player's create: `render/camera.md` §3.11 —
        // `update_viewer`: "if no player: return"; the camera follows no one.

        if self.driver.is_none() {
            return;
        }
        // Item TP7 — `SmartBox::update_viewer` (`collision.md` §3.10 (3), A·R437): while the
        // player has no cell, `reenter_visibility` on every call.
        self.player_reenter_visibility();
        // The frame's latched clock (`physics/frame.md` §3.4), the same value
        // physics read this frame.
        let now = self.now();
        if let Some(turn) = self.cam_set.update(now) {
            self.apply_camera_turn(turn);
        }
        // §3.3's slope arm: `v = pobj.get_velocity()` (`cached_velocity`, `movement.md`,
        // A·R215) into the ring — once per `UpdateCamera`, i.e. on a frame the sweep ran,
        // and only while the arm is taken (item OP1).
        if self.sweep_delta.is_some() && self.cam_set.slope_arm_active() {
            let v = self.driver.as_mut().expect(BODY).sim.obj.cached_velocity;
            self.cam_set.push_velocity(v);
        }
        let goal = self.camera_goal();
        // Item SW2: the target snapshot is this `UpdateCamera`'s alone (the player's slot);
        // every other reader of the goal takes the live target.
        self.camera_target_at_slot = None;
        // §3.13.3.1 item 1: `current` = `SmartBox::viewer`, the drawn swept eye.
        let current = Pose {
            cell: self.cam.cell,
            pos: self.cam.pos,
            yaw: self.cam.yaw,
            pitch: self.cam.pitch,
        };
        // §3.4.1: `CameraManager::UpdateCamera` has ONE caller, inside the
        // physics sweep `CPhysics::UseTime` just gated — so the lerp steps
        // exactly when the sweep ran this frame, on the sweep's own `delta`.
        // One clock, one gate. `take()`: a frame steps the lerp at most once,
        // however many times a probe re-runs this body inside it.
        //
        // `None` means "nothing moved", for either of §3.4/§3.4.1's two reasons, and
        // the camera keeps the pose it has. Substituting the goal here would throw the
        // whole model away and look, on screen, exactly like a rigid chase.
        //
        // §3.13.3.1 item 2: the deadband arm returns `*current`, and the callback
        // stores it like any other return — so on every quantum the sought position
        // is the returned `Position`, in the drawn viewer's cell.
        if let Some(dt) = self.sweep_delta.take() {
            match self.cam_smooth.step_with_sweep(now, dt, current, goal) {
                Some(p) => {
                    self.viewer_sought =
                        Position::new(LandcellId(p.cell), AcFrame::from_origin(p.pos));
                    self.cam.yaw = p.yaw;
                    self.cam.pitch = p.pitch;
                    // The one thing that moves the world picture during an orbit.
                    self.stages.note_change();
                }
                None => {
                    self.viewer_sought =
                        Position::new(LandcellId(current.cell), AcFrame::from_origin(current.pos));
                }
            }
        }
        self.update_viewer();
    }

    /// `QueryPivotPosition` + §3.11's `F.origin += F.localtoglobalvec(pivot_offset)`:
    /// the pivot point as a `Position` in the PLAYER's own block.
    pub fn pivot_position(&self) -> Position {
        let p = self.player_position();
        Position::new(
            p.objcell,
            AcFrame::new(
                p.localtoglobal_vec(self.cam_set.pivot_offset),
                p.frame.quat(),
            )
            .unwrap_or_else(|| {
                AcFrame::from_origin(p.localtoglobal_vec(self.cam_set.pivot_offset))
            }),
        )
    }

    /// `camera.md` §3.11's `SmartBox::update_viewer` — every render frame, the
    /// 0.3 m eye swept from the pivot to [`App::viewer_sought`] through the
    /// collision machine, indoors and out. The arithmetic is
    /// [`crate::worldframe::update_viewer`], where the `camera-sweep` parity row
    /// reaches it; this body only says whose position and which landscape.
    pub fn update_viewer(&mut self) {
        let player = self.player_position();
        let pivot = self.pivot_position();
        let v = crate::worldframe::update_viewer(
            &self.land.land,
            &player,
            &pivot,
            &self.viewer_sought,
            ac_physics::collide::transition::object_info::VIEWER,
        );
        // `set_viewer(curr_pos)`: `Render::viewer_pos` is the swept `Position`
        // — its cell AND its block-local origin, both from the sweep
        // (`camera.md` §3.13.1 items 11–12). No rebase here: the sweep's
        // `curr_cell` is the render space this frame.
        if v.pos.objcell.raw() != self.cam.cell || v.pos.frame.origin != self.cam.pos {
            self.cam.cell = v.pos.objcell.raw();
            self.cam.pos = v.pos.frame.origin;
            self.stages.note_change();
        }
        self.viewer_cell = v.cell;
        self.viewer_state = Some(v.state());
        // Item SC1: `set_viewer` → `set_sky_position` → `UpdatePosition` (§3.10.6.1(g.1)).
        self.sky_set_viewer(v.pos.objcell.raw());
        // `set_viewer` → `SoundManager::SetPlayerPosition` (`audio/sound.md` §3.5.4, item SN2).
        self.sound_feed_listener();
        if v.snap {
            self.viewer_sought =
                Position::new(v.pos.objcell, AcFrame::from_origin(v.pos.frame.origin));
        }
    }

    /// **Item CF1 — `camera.md` §3.7 + §3.7.1, `CameraSet::UpdateCamera`'s second
    /// job: the fade's writes.** Called once per frame from [`App::frame`] BEFORE
    /// the physics sweep and the effects tick (item 7: `gmSmartBoxUI::UseTime` →
    /// `UpdateCamera` is the UI tick, ahead of `SmartBox::UseTime`; item 3: so the
    /// hook's write, on the physics quantum, lands after this one and wins on a
    /// frame that carries a physics tick — last writer, no max between them).
    ///
    /// - Item 7: while mouselook is held `UpdateCamera` returns before everything,
    ///   so nothing here runs and the static freezes.
    /// - Item 1: `d` is the pivot → the collision-resolved viewer. `cam` is what
    ///   §3.11's `update_viewer` swept, and that runs in the DRAW (`DrawNoBlit`),
    ///   after this — so, as in retail, this reads the previous frame's viewer.
    /// - Item 6: ONE static ([`App::cam_fade_last`]). First person (1.0) and the
    ///   band's `t` are written EVERY frame; out of band (or with no pivot — no
    ///   player object) `0.0` is written ONCE, only while the static is `> 0`. A
    ///   mode change writes nothing of itself; the next frame's arm does.
    /// - Item 2/4: the write is [`App::set_translucency_hierarchical`] — the
    ///   player's record through its floor, its parts, then every child.
    pub fn update_player_fade(&mut self) {
        if self.cam_set.mouselook_active {
            return;
        }
        // Item FX6 — `ui/frontend.md` §3.6.5.3 item 6 (A·R427): the readers' test is the
        // player's PHYSICS OBJECT (`SmartBox::player`), never `player_id`, which the `0xF746`
        // sets before his `0xF745`. With no body `QueryPivotPosition` fails (`render/camera.md`
        // §3.7): translucency 0.0, or 1.0 in-head — and there is no object to write it to.
        let player = self
            .session
            .player_id()
            .map(|i| i.0)
            .filter(|_| self.driver.is_some());
        let arm = match player {
            Some(_) => {
                let pivot = self.pivot_position();
                self.cam_set.fade(&pivot, &self.cam.position())
            }
            None if self.cam_set.in_head() => Some(1.0),
            None => None,
        };
        let write = match arm {
            Some(v) => Some(v),
            None if self.cam_fade_last > 0.0 => Some(0.0),
            None => None,
        };
        if let Some(v) = write {
            self.cam_fade_last = v;
            if let Some(gid) = player {
                self.set_translucency_hierarchical(gid, v);
            }
        }
    }

    /// `camera.md` §3.5's `Rotate` arms 2 and 3 — the ones that move the CHARACTER
    /// rather than the camera, handed back by [`CameraSet::rotate`] because the
    /// command interpreter is not `ac-render`'s to hold.
    ///
    /// Arm 3 (`Input.UseMouseTurning`, item OP2) is the mouse's own turn slot
    /// ([`crate::play::input::MoveKeys::mouse_turn`]); `send` is the 0.5 s throttle's
    /// answer, held for the frame's key edge.
    pub fn apply_camera_turn(&mut self, turn: CameraTurn) {
        // Item LF5 — `ui/frontend.md` §3.6.5.3 item 6's "undefined in retail" row:
        // `CameraSet::Rotate` reads the null player with no test (an access violation) before
        // any arm. [DERIVED — a departure from an undefined read: no turn before the player's
        // create.]

        if self.driver.is_none() {
            return;
        }
        match turn {
            // First person: 8° of body turn per call, through the same
            // `MoveToManager::TurnToHeading` an inbound type 9 drives.
            CameraTurn::Body { degrees } => {
                let want = self.driver.as_mut().expect(BODY).heading() + degrees;
                self.driver.as_mut().expect(BODY).turn_to_heading(want);
            }
            CameraTurn::Motion { left, speed, send } => {
                // Arm 3 → `MovePlayer(…, 1, 1)`: argument 4 = 1 with the option on, so
                // `TakeControlFromServer` first (`render/camera.md` §3.10.2 (b), item OP2b;
                // the one gate, item MOVEARG1).
                self.move_player_take_control(true, "MovePlayer: the mouse's turn");
                self.keys.mouse_turn = Some((left, speed));
                self.movement_send_held = !send;
                self.movement_send_due |= send;
            }
            // `StopDrift` (and arm 3's dead zone): stop turning.
            CameraTurn::StopTurning { send, move_player } => {
                if move_player {
                    self.move_player_take_control(true, "MovePlayer: the mouse's turn stopped");
                }
                self.keys.mouse_turn = None;
                self.movement_send_held = !send;
                self.movement_send_due |= send;
            }
        }
    }

    /// `camera.md` §3.8 — deliver one camera action, on the edge the **ACTIONMAP**
    /// says it has.
    ///
    /// §3.8.2 is the whole reason this is a separate body rather than an `if` at each
    /// key: the edge behaviour is *authored*, not coded. The four view actions carry
    /// toggle type **3** (one-shot — a single delivery with `m_fStart` set) and
    /// everything else type **1** (a start/stop pair per press), and
    /// `CInputManager::FireActionEvent` is what reads that to decide **how many
    /// events a press produces**. `CameraManager::OnAction`'s arms disagree about
    /// testing `m_fStart` because of it — so a client that reads the handler's shape
    /// instead and fires a view action on both edges toggles look-down on and
    /// straight back off inside one keypress.
    ///
    /// Returns whether the action was consumed (§3.8: every one of the twelve is,
    /// even with no camera set; only an id outside the band is not).
    pub fn camera_action(&mut self, action: u32, start: bool) -> bool {
        if !CameraSet::claims(action) {
            return false;
        }
        // Type 3 has no second edge. Dropping it here — in the input layer, off the
        // authored type — is the faithful place: the handler must not have to know.
        if cameraset::toggle_type(action) == Some(3) && !start {
            return true;
        }
        let now = self.now();
        let was = self.cam_set.mouselook_active;
        if let Some(turn) = self.cam_set.on_action(now, action, start) {
            self.apply_camera_turn(turn);
        }
        if self.cam_set.mouselook_active != was {
            // `CameraManager::OnAction` → `ToggleMouseLook` (0x3D, and 0x3E's fall-through).
            self.mouse_look_edge(self.cam_set.mouselook_active);
        }
        // Popping input map 6 while one of its arrow keys is still held would strand
        // that key's latch: the key-up then resolves through map 5, which does not
        // bind the arrows, so no `Stop*` ever arrives and the camera orbits forever.
        //
        // [DERIVED] **This guard is OURS, not §3.8's.** The spec says `0x3E` "release[s] it on
        // stop" and does not say what `CInputManager` does with a key held across the
        // pop. Rather than invent a rule inside `ac-render`, the release is issued
        // here, where the map is popped — visible, local, and reversible if RE ever
        // says the input manager already handles it.
        if action == cameraset::CAMERA_ACTIVATE_ALTERNATE_MODE && !start {
            for a in [
                cameraset::CAMERA_ROTATE_LEFT,
                cameraset::CAMERA_ROTATE_RIGHT,
                cameraset::CAMERA_ROTATE_UP,
                cameraset::CAMERA_ROTATE_DOWN,
            ] {
                self.cam_set.stop(a);
            }
        }
        true
    }

    /// The §3.2.2 check over the presentation ledger, as one console line — the
    /// same body `--probe-portal` scores; here it is what any windowed login
    /// prints when its first ladder ends, so every live run carries it.
    pub fn report_resize_sequence(&mut self) {
        use crate::present_log as pl;
        let log = pl::snapshot();
        if !log.iter().any(|e| matches!(e, pl::Entry::Present { .. })) {
            return;
        }
        let line = match pl::check_world_entry(&log) {
            Ok(s) => format!("[ok] {}", pl::summary_line(&s)),
            Err(e) => format!("[FAIL] §3.2.2 across the resize: {e}"),
        };
        // `App::log` prints to the console AND keeps the sidecar line — one
        // line on stdout, not two.
        self.log(&line);
    }

    /// Whether a world is up — `CellManager::load_pos.objcell_id != 0`, i.e.
    /// the create arm's `ChangePosition` has stored a position (`portals.md`
    /// §4.1 step 9). False across `ui/frontend.md` §3.2.2's frames N, N+1, …
    pub fn world_up(&self) -> bool {
        // Item LF4: a world is up only over a body (the scene is loaded at its create).
        self.driver.is_some() && self.scene_cell != 0
    }

    /// Item SK1 — `render/sky.md` §3.12 (b): `CellManager::ChangePosition` into a
    /// cell that does not see outside runs `LScape::release_all` (the scene's
    /// sealed arm, `portals.md` §4.2(a)), and with it `GameSky::SetInactive` —
    /// every sky object destroyed. Their scripts, emitters and sound hooks end
    /// with them (`App::sky_effects_diff` → `object_left`, `particles.md` §3.10
    /// item 8). `keep_lscape_loaded` is never set by this client (§5: its writers
    /// are not censused). The first working `LScape::UseTime` after a crossing
    /// back out re-makes them.
    fn release_sky_if_sealed(&mut self, here: u32) {
        if self.scene.lscape.load_point().is_some() {
            return;
        }
        let n = self.atmos.release_sky();
        if n > 0 {
            self.log(&format!(
                "sky: {here:#010x} sees no outside — LScape::release_all → GameSky::SetInactive, {n} sky object(s) destroyed"
            ));
        }
    }

    /// **Item LF4 — the player's body, built at his own `0xF745`** (`ui/frontend.md` §3.6.5.3
    /// item 5 + `world/portalspace.md` §4.1: `SmartBox::HandleCreateObject` sets the player).
    /// The gameplay UI already exists (it was built in the `0xF657` frame); this builds the
    /// world half — the body at the create's position, its cell resident, the sweep continued
    /// from the process's (`physics/frame.md` §3.4), the viewer's pre-first-sweep seed — and
    /// then `object_create_arm`'s `ChangePosition(pos, blocking = 1)` square load. A refusal
    /// logs off and ends the process; since item WE1 only a malformed create refuses — a cell
    /// that fails to load leaves him with no cell, Falling (`remote-objects.md` §3.1).
    pub fn player_create_arm(&mut self) {
        if self.driver.is_some() || !self.session.in_world() {
            return;
        }
        if let Err(e) = self.build_player_body() {
            // **Leave the WORLD, then drop the SESSION — in that order** (`0xF653`, then
            // `session.md` §3.8's LogOff): a refusal must not leave ACE holding the session.
            let step = self.session.log_off_character();
            let _ = crate::play::net::send_step(&self.socket, &step);
            for out in self.session.logoff() {
                let _ = crate::play::net::send(&self.socket, out.to, &out.datagram);
            }
            self.fatal = Some(e);
            return;
        }
        self.object_create_arm();
        // Item LF5 — the player's held `0xF748` / `0xF74C` (`QueueBlobForObject`), replayed now
        // that his object exists (`ui/frontend.md` §3.6.5.3 item 6).
        for ev in std::mem::take(&mut self.held_player_physics) {
            if let Err(e) = self.on_event(&ev) {
                self.log(&format!("held player event: {e}"));
            }
        }
    }

    /// The player's own weenie as his create carried it (`collision.md` §3.15.3's bits off his
    /// `_bitfield` and object type) — attached at the create (`build_player_body`, step 2) and
    /// re-read by the per-sweep walk (`update_motions_and_bodies`). A player with no directory
    /// row yet is a player creature.
    fn player_weenie(&self, me: u32) -> ac_physics::collide::Weenie {
        self.session
            .objects()
            .find(|o| o.gid.0 == me)
            .map(|o| {
                ac_physics::collide::Weenie::from_create(
                    self.session.object_bitfield(o.gid.0),
                    o.object_type,
                )
            })
            .unwrap_or(ac_physics::collide::Weenie {
                player: true,
                creature: true,
                ..Default::default()
            })
    }

    /// **Item WE1 — the world entry's order** is `physics/remote-objects.md` §3.1 "The player's
    /// own create" (A·R400): steps 1–3 as for any creature (the Setup, the weenie, the motion
    /// table, the create's movement under the constructor's state → the Falling substitute), then
    /// `init_player` (`NewPlayer`, item PCRE2) → `store_position` → `enter_world(Position)` — the
    /// step-5 placement, whose `HitGround` ends the substitute; no cell → the no-cell arm (he
    /// keeps Falling until a later placement). The two `Err` arms left are a create with no
    /// position and one whose quaternion fails the unit gate — not the world's.
    fn build_player_body(&mut self) -> Result<(), String> {
        let entry = self.session.player_position().ok_or("no player position")?;
        println!(
            "IN WORLD as {:?} at cell {:#010x} ({:.2}, {:.2}, {:.3})",
            self.char_name, entry.objcell_id, entry.origin[0], entry.origin[1], entry.origin[2]
        );
        let start = crate::movement::typed_from(&entry)
            .ok_or("the entry position's quaternion fails the unit gate")?;
        // Item WE1 — `physics/remote-objects.md` §3.1 "The player's own create" (A·R400): a cell
        // that fails to load no longer refuses the entry. The create runs steps 1–3 and the
        // player arm regardless; the step-5 placement then finds no cell and takes
        // `SetPositionInternal`'s no-cell arm below (`store_position`, `GotoLostCell`, `ACTIVE`
        // cleared) — the body keeps the Falling substitute until a later placement lands him in a
        // loaded cell. The load is asked for here as before (the residency the placement reads).
        let d = self.dats.parts_mut();
        if let Err(e) = self.land.ensure_cell_on(
            d.mesh_cache,
            d.cells,
            &mut self.scene.lscape,
            start.objcell.raw(),
        ) {
            println!(
                "world entry: cell {:#010x} failed to load ({e}) — the entry proceeds; the placement finds no cell (remote-objects.md §3.1, the no-cell arm)",
                start.objcell.raw()
            );
        }
        let mut sim = ac_physics::sim::Sim::with_landscape(start, 0.0, self.land.handle());
        // `physics/frame.md` §3.4: `CPhysics::last_update` is the process's, not the
        // world's — the sweep continues from the one that ran with no body (WL5d).
        sim.sweep = ac_physics::time::Sweep::new(self.process_sweep.last_update());
        let driver = crate::movement::MoveDriver::new(sim, self.session.player_timestamps());
        self.driver = Some(driver);
        let me = self.session.player_id().map(|i| i.0).unwrap_or(0);
        // Item WE1 — §3.1 step 2: the weenie is attached BEFORE `set_description`, so the motion
        // interpreter already answers `IsCreature()` (and `IsThePlayer`) during step 3's movement.
        let me_weenie = self.player_weenie(me);
        {
            let obj = &mut self.driver.as_mut().expect(BODY).sim.obj;
            obj.id = me;
            obj.weenie = me_weenie;
            // Item DP1 (`movement.md` §3.4): his weenie `IsThePlayer`.
            obj.weenie_is_the_player = Some(true);
        }
        // Item WE1 — §3.1 step 1 (`makeObject(setup, …)`: the part array from the create's Setup)
        // and step 3's first act, `SetMotionTableID(wire mtable)`: his motion table is attached
        // NOW, at the create, so the create's movement below runs through it — not at his first
        // drawn body (`pose_player_body` → `attach_player_pose`, which now finds it attached).
        // As the creature create does (`Motions::observe_body`): attached on the standing body,
        // then the contact bits cleared to the constructor's.
        self.player_setup = self
            .session
            .objects()
            .find(|o| o.gid.0 == me)
            .and_then(|o| o.setup_id)
            .and_then(|s| self.dats.setup(ac_types::DataId::new(s)));
        self.attach_player_pose(me);
        // Item WE1 — §3.1 step 3 / "The player's own create": the create's movement is applied
        // under the CONSTRUCTOR's state (`0x400C08`, `GRAVITY` set) with no contact and `cell ==
        // 0` — `contact_allows_move` refuses every forward but Dead / Falling and the turns, so
        // `apply_interpreted_movement` substitutes `Falling 0x40000015` for the create's forward
        // (the interpreted state keeps the server's command) — the same shape as a creature's
        // (`Motions::observe_body`, item RC1). The server's state word is set after (`set_state`).
        {
            let obj = &mut self.driver.as_mut().expect(BODY).sim.obj;
            obj.state = ac_physics::object::state_bits::DEFAULT;
            obj.transient &= !(ac_physics::object::transient::CONTACT
                | ac_physics::object::transient::ON_WALKABLE
                | ac_physics::object::transient::WATER_CONTACT);
            obj.contact_plane = None;
        }
        // Item PCRE1 — `movement.md` §3.10 carrier table row 2: his create's MOVEMENT payload
        // through the creature create's reduction and the one `unpack_movement` body,
        // inside `set_description` and so BEFORE `enter_world`'s placement below
        // (`animation.md` §3.19 step 1); the held `0xF748` / `0xF74C` replay after
        // (`player_create_arm`, `ProcessObjectNetBlobs`, `ui/frontend.md` §3.6.5.3).
        // Item PCRE2 — `movement.md` §3.10 ¶"Which path a carrier takes" (the fresh row): pointer
        // 1 MATCHED — `set_description` applies the payload ungated, whatever its autonomous word.
        // Item PCRE3 — every type (0, 6–9) through the one body, at the pre-world frame
        // (§3.10 ¶"The pre-world frame" case (iii)); a type 6 / 8 target resolved as on `0xF74C`.
        let mut autonomous = false;
        let mine = self.session.objects().find(|o| o.gid.0 == me).map(|me| {
            (
                me.style_index,
                crate::motions::create_movement_body(me.style_index, me.movement_body.as_ref()),
                me.movement_autonomous,
            )
        });
        if let Some((style_index, body, me_autonomous)) = mine {
            autonomous = me_autonomous;
            if let Some(body) = body {
                let target = self.movement_target(&body);
                let before = self.body().sim.obj.interpreted.forward_command;
                self.driver.as_mut().expect(BODY).apply_create_movement(
                    style_index,
                    &body,
                    target,
                    me_autonomous,
                );
                let obj = &self.body().sim.obj;
                println!(
                    "player create: movement applied under the ctor state — interpreted forward {before:#010x} -> {:#010x}, contact {}, played {} (remote-objects.md §3.1 step 3: Falling stands in without contact)",
                    obj.interpreted.forward_command,
                    obj.contact(),
                    obj.motion_interp
                        .as_ref()
                        .map_or("no table".to_string(), |mi| format!(
                            "{:#010x}",
                            mi.manager.state.substate
                        ))
                );
            }
        }
        // Item WE1 — §3.1 step 3's tail (`animation.md` §3.19's mechanism, item RC3): with
        // `cell == 0`, `RemoveLinkAnimations` drops every link the create's movement queued.
        if let Some(mi) = self
            .driver
            .as_mut()
            .expect(BODY)
            .sim
            .obj
            .motion_interp
            .as_mut()
        {
            mi.remove_link_animations();
        }
        // Item PST1 — §3.1 step 3: `set_description` → the movement → `set_state(wire state)`
        // — his word, after the movement ran under the ctor's, before `init_player` and the
        // placement (whose `OBJECTINFO::init` reads it: `MISSILE`'s step-down, `ETHEREAL`).
        self.apply_player_state_word("the create's PhysicsDesc.state");
        // Item PCRE2 — the player's gid adds `SmartBox::init_player(obj, autonomous)` →
        // `CommandInterpreter::NewPlayer` (§3.10's fresh row, §3.9 PRECISION, A·R498), before
        // `enter_world` (the placement below): autonomous ≠ 0 ⇒ `ApplyCurrentMovement` (+0x34 not
        // written — the ctor's 1 stands), = 0 ⇒ `LoseControlToServer`.
        if autonomous {
            self.apply_current_movement();
        } else {
            self.lose_control_to_server("NewPlayer");
        }
        // Item WE1 — "The player's own create": `store_position` → `enter_world(Position)` =
        // `store_position(pos)` + `enter_world(1)` — the step-5 placement, `SetPosition` with
        // `PLACEMENT | SLIDE` (`0x11`): the ONE placement body every create takes
        // (`Sim::set_position_simple`; §3.2–§3.5), in place of the old zero-offset `settle`.
        // Its `HitGround` (the contact plane's 0 → 1 walkable edge, §3.5) re-applies the
        // current movement, ending the Falling substitute with the create's own command.
        // On success `enter_world(1)` sets `ACTIVE`, calls `RemoveLinkAnimations`, then
        // `HandleEnterWorld` (empty). No cell found (`AdjustPosition`, the cell from the point):
        // the no-cell arm — the requested position stored, `GotoLostCell`, `ACTIVE` cleared, OK —
        // touches no contact bit, so he keeps Falling until a later placement lands him in a
        // loaded cell (item TP7's parking: `no_cell`, `player_reenter_visibility`).
        let land = self.land.handle();
        if !crate::motions::cell_held(&*land, &start) {
            let d = self.driver.as_mut().expect(BODY);
            d.no_cell = true;
            println!(
                "enter_world (the player's create): {:#010x} is not loaded — the position stored with no cell (remote-objects.md §3.1: GotoLostCell, ACTIVE cleared; the body stays Falling until a later placement)",
                start.objcell.raw()
            );
        } else {
            let before = self.body().sim.obj.interpreted.forward_command;
            let rep = self
                .driver
                .as_mut()
                .expect(BODY)
                .sim
                .set_position_simple(start);
            let d = self.driver.as_mut().expect(BODY);
            if rep.free {
                d.sim.obj.transient |= ac_physics::object::transient::ACTIVE;
                if let Some(mi) = d.sim.obj.motion_interp.as_mut() {
                    mi.remove_link_animations();
                }
                println!(
                    "enter_world (the player's create): SetPosition(0x11) at {:#010x} -> {:#010x} (pushed {:.3} m, snapped {:.3} m, ring {}, contact {}) — forward {before:#010x} -> {:#010x} by the placement's HitGround",
                    start.objcell.raw(),
                    rep.placed.objcell.raw(),
                    rep.pushed,
                    rep.snapped,
                    rep.ring,
                    rep.contact,
                    d.sim.obj.interpreted.forward_command
                );
            } else {
                // §3.5: a refused placement writes nothing and `HandleCreateObject` ignores the
                // 0 — the object exists with no cell (the ctor's 0), not updated, not drawn,
                // until the server's next position (`MoveOrTeleport` gate 3) or `update_viewer`'s
                // `reenter_visibility` places him.
                d.no_cell = true;
                println!(
                    "enter_world (the player's create): SetPosition(0x11) at {:#010x} REFUSED (no valid position) — the body stays with no cell, Falling (remote-objects.md §3.5)",
                    start.objcell.raw()
                );
            }
        }
        // `Render::viewer_pos` before the first sweep: a `Position` in the character's own
        // cell, 10 m behind and 4 m up in that block's space.
        self.cam = ac_render::camera::FlyCamera::new(
            start.objcell.raw(),
            start.frame.origin + Vec3::new(0.0, -10.0, 4.0),
        );
        self.viewer_sought = self.cam.position();
        self.indoor = !is_outdoor_cell(start.objcell.raw());
        Ok(())
    }

    /// The player's body, on a path that runs only once it exists — a probe leg, or a
    /// reader its caller has already gated on `self.driver.is_some()` (item LF4).
    pub fn body(&self) -> &crate::movement::MoveDriver {
        self.driver
            .as_ref()
            .expect("the player's body: built at his 0xF745 (item LF4)")
    }

    pub fn body_mut(&mut self) -> &mut crate::movement::MoveDriver {
        self.driver
            .as_mut()
            .expect("the player's body: built at his 0xF745 (item LF4)")
    }

    /// `SmartBox::HandleCreateObject` → `CellManager::ChangePosition(pos,
    /// blocking = 1)` on the player's own `0xF745` (`world/portals.md` §4.4.1,
    /// A·R176): the square load, synchronous, on the frame thread, inside the
    /// net pump — AFTER the resize frame and the gameplay frames behind it
    /// have been presented (`ui/frontend.md` §3.2.2), so the picture that holds
    /// through the load is a black-cleared play-size frame, and the UI tick
    /// that follows in the same frame installs the tunnel (`portalspace.md`
    /// §4.1). This client's create landed in `enter()` before the App existed,
    /// so the arm is OWED at build and consumed by the first pump.
    ///
    /// The body is `App::change_position`'s load, with the unloaded scene as
    /// `prior` — one loader for the first load and every crossing.
    pub fn object_create_arm(&mut self) {
        if !self.world_load_owed {
            return;
        }
        self.world_load_owed = false;
        let here = self.driver.as_mut().expect(BODY).position().objcell.raw();
        let eye = self.player_position();
        let radius = match self.args.render_preferences() {
            Ok(p) => p.landscape_draw_distance,
            Err(e) => {
                println!("world load at {here:#010x}: render preferences: {e} — no world");
                return;
            }
        };
        let t_load = std::time::Instant::now();
        let indoor_now = !is_outdoor_cell(here);
        // `envcell.md` §3.6: a cell's statics are registered across its portals
        // at the cell's own load, and `objects.md` §3.8.2(b) makes that
        // registration the set of cells that may draw them (item B1). The
        // residency surface is where this client performs that one walk, so it
        // is made current BEFORE the scene is built rather than by whichever
        // tick happens to reach it first.
        // Item BC1: outdoors too — the core's interiors are registered by the same
        // change (`world/crossing.md` §1.5 step 17), and the scene tags them with it.
        let d = self.dats.parts_mut();
        if let Err(e) =
            self.land
                .ensure_cell_on(d.mesh_cache, d.cells, &mut self.scene.lscape, here)
        {
            println!("cell {here:#010x}: residency: {e} — statics keep their own cell only");
        }
        self.scene.cell_regs = self.land.registration();
        let prior = Some(&mut self.scene);
        let built = if indoor_now {
            load_indoor_scene(
                &mut self.dats,
                DataId::new(here),
                &eye,
                radius,
                prior,
                &self.land,
            )
        } else {
            load_scene(&mut self.dats, here >> 16, &eye, radius, prior)
        };
        let scene = match built {
            Ok(s) => s,
            Err(e) => {
                println!("world load at {here:#010x}: {e} — no world");
                return;
            }
        };
        let load_ms = t_load.elapsed().as_secs_f64() * 1000.0;
        let (blocks, meshes) = (scene.lscape.len(), scene.mesh_count());
        self.scene = scene;
        // Item FT2b: a new scene is a new residency — the crossing's arms are due.
        self.objmaint.residency_changed();
        // Item EM4: login's first `update_loadpoint` is the crossing's body
        // (`crossing.md` §1.4 step 10 / §1.5 step 15) — its blocks get
        // `init_static_objs` through the same queue, before the first frame.
        self.adopt_block_statics();
        self.indoor = indoor_now;
        // §4.1 step 9.
        self.scene_cell = here;
        self.release_sky_if_sealed(here);
        let t_up = std::time::Instant::now();
        self.upload_scene();
        let upload_ms = t_up.elapsed().as_secs_f64() * 1000.0;
        crate::present_log::world_load(crate::present_log::OBJECT_CREATE_ARM, load_ms + upload_ms);
        println!(
            "== ObjectCreate arm: ChangePosition({here:#010x}, blocking = 1) — {blocks} landblocks, {meshes} meshes, load {load_ms:.1} ms, upload {upload_ms:.1} ms ({})",
            if indoor_now { "INDOORS" } else { "OUTDOORS" }
        );
        // `world/portalspace.md` §8.1.1's create carrier is NOT replayed here (item OUTB1
        // retired PS5b's replay, a second `PS_Hidden` on every login create): its ONE writer
        // is the per-object `HandleCreateObject` → `set_hidden` edge, the tree's
        // `Event::SetHidden { from_create }` (PS5), which reaches the App in this same pump.
    }

    /// `CellManager::ChangePosition` (`portals.md` §4.1) at the **boundary**:
    /// the landscape ↔ building-`EnvCell` crossing (roadmap B.8).
    ///
    /// §4.1's shape, and which parts are here:
    ///
    /// * **step 3** — re-entering the same cell does nothing. That is the
    ///   `scene_cell` compare, and it is why the field exists: a block-word
    ///   compare cannot see a doorway, since both sides of one are in the same
    ///   landblock.
    /// * **step 6** — `outdoor = (id & 0xFFFF) < 0x100`, "the same discriminator
    ///   `collision.md`'s outdoor/indoor split uses, byte for byte".
    /// * **step 7** — the outdoor arm moves the load point
    ///   ([`App::rebuild_block_if_crossed`], B.3); the indoor arm takes the new
    ///   cell and makes §4.2's `seen_outside` decision, which is
    ///   `acre::scene::load_indoor_scene`'s.
    /// * **step 9** — store the position into `load_pos`.
    ///
    /// Steps 4 (`PreFetchCells` / `blocking_for_cells`) and 8's sound and light
    /// bookkeeping are not here; portal space is `portalspace.md`'s and B.4's.
    ///
    /// A rebuild that fails is reported and the old scene KEPT — the character
    /// is already through the door as far as the simulation and the server are
    /// concerned, and dropping the scene would leave a black frame where a stale
    /// one is at least a picture of somewhere.
    pub fn change_position(&mut self) {
        // Item LF4 — no body before the player's create: `CellManager::ChangePosition`
        // runs on the player's position (`world/portals.md` §4.1); with no player there is none.

        if self.driver.is_none() {
            return;
        }
        let here = self.driver.as_mut().expect(BODY).position().objcell.raw();
        // §4.1 step 3.
        if here == self.scene_cell {
            self.rebuild_block_if_crossed();
            return;
        }
        // §4.1 step 6.
        let indoor_now = !is_outdoor_cell(here);
        if !indoor_now && !self.indoor {
            // Both outdoor: this is B.3's load-point move and nothing else.
            self.scene_cell = here;
            self.rebuild_block_if_crossed();
            return;
        }
        let eye = self.player_position();
        // The radius reaches the loaders as an ARGUMENT from exactly the call
        // sites that decide it (B.5's rule); this is the second one, and it asks
        // the same preference `prepare_world` asked at world entry.
        let radius = match self.args.render_preferences() {
            Ok(p) => p.landscape_draw_distance,
            Err(e) => {
                println!("cell {here:#010x}: render preferences: {e} - keeping the scene");
                return;
            }
        };
        let t_load = std::time::Instant::now();
        // The previous scene's landscape half is CARRIED (`scene.rs`'s
        // `carry_landscape`): `portals.md` §4.1 step 7 moves the load point,
        // and a move of zero blocks loads nothing (`cells.md` §3.8 step 3).
        // `envcell.md` §3.6: a cell's statics are registered across its portals
        // at the cell's own load, and `objects.md` §3.8.2(b) makes that
        // registration the set of cells that may draw them (item B1). The
        // residency surface is where this client performs that one walk, so it
        // is made current BEFORE the scene is built rather than by whichever
        // tick happens to reach it first.
        // Item BC1: outdoors too — the core's interiors are registered by the same
        // change (`world/crossing.md` §1.5 step 17), and the scene tags them with it.
        let d = self.dats.parts_mut();
        if let Err(e) =
            self.land
                .ensure_cell_on(d.mesh_cache, d.cells, &mut self.scene.lscape, here)
        {
            println!("cell {here:#010x}: residency: {e} — statics keep their own cell only");
        }
        self.scene.cell_regs = self.land.registration();
        let prior = Some(&mut self.scene);
        let built = if indoor_now {
            load_indoor_scene(
                &mut self.dats,
                DataId::new(here),
                &eye,
                radius,
                prior,
                &self.land,
            )
        } else {
            load_scene(&mut self.dats, here >> 16, &eye, radius, prior)
        };
        let scene = match built {
            Ok(s) => s,
            Err(e) => {
                println!("cell {here:#010x}: {e} — keeping the previous scene");
                return;
            }
        };
        // The Indoor-frame-time row: a crossing is billed to its own two
        // stages — the CPU load and the GPU upload — never folded into `scene`.
        self.stages.mark("scene-load");
        let load_ms = t_load.elapsed().as_secs_f64() * 1000.0;
        let (blocks, meshes) = (scene.lscape.len(), scene.mesh_count());
        let same_landscape = self
            .gfx
            .as_ref()
            .is_some_and(|g| g.world.holds_landscape(scene.landscape_gen));
        self.scene = scene;
        // Item FT2b: `ChangePosition`'s residency change — the crossing's arms are due.
        self.objmaint.residency_changed();
        // Item EM4: the scene build's block events, as the walk crossing pushes them.
        self.adopt_block_statics();
        self.indoor = indoor_now;
        // §4.1 step 9.
        self.scene_cell = here;
        self.release_sky_if_sealed(here);
        let t_up = std::time::Instant::now();
        self.upload_scene();
        self.stages.mark("scene-upload");
        println!(
            "== crossed {} into {here:#010x} ({blocks} landblocks, {meshes} meshes) — load {load_ms:.1} ms, upload {:.1} ms ({})",
            if indoor_now { "INDOORS" } else { "OUTDOORS" },
            t_up.elapsed().as_secs_f64() * 1000.0,
            if same_landscape { "landscape carried" } else { "landscape rebuilt" },
        );
        // Item CN1: the arrival carries the census the walked crossing's line does.
        self.print_store_census();
        // Item DR3: after a crossing the cells' statics are this scene's — the
        // census of every door within 10 m re-reads them.
        let me = self.player_position();
        let near: Vec<u32> = self
            .doors
            .iter()
            .filter(|d| {
                d.cell >> 16 == me.objcell.raw() >> 16
                    && glam::Vec3::from(d.frame.origin).distance(me.frame.origin) < 10.0
            })
            .map(|d| d.id)
            .collect();
        for id in near {
            self.door_slot_census(id, "after a crossing");
        }
    }

    /// **Item CN1 — the stores' census, one body for every crossing line**: the
    /// record caches (`objects.md` §3.8.0, PF8's world stores) and the three
    /// renderers' device stores. Printed under the walked crossing's line and
    /// under the scene-change line (`== crossed OUTDOORS / INDOORS`) alike — per
    /// crossing, never per frame. Prints only.
    // Item CN1 (tooling): an instrument, not retail — prints only.
    fn print_store_census(&self) {
        let rc = self.dats.record_census();
        println!(
            "   record caches (objects.md §3.8.0): setups {} in memory ({} parked, {} linked by the resident dynamics), {} hits / {} misses; palettes {} in memory ({} parked), {} hits / {} misses",
            rc.setups.0, rc.setups.1, rc.setup_links, rc.setups.2, rc.setups.3,
            rc.palettes.0, rc.palettes.1, rc.palettes.2, rc.palettes.3
        );
        // Item PF8: the world's stores under the same rule.
        println!(
            "   record caches (PF8): gfxobjs {} in memory ({} parked, {} destroyed; {} hits / {} misses), surfaces {} in memory ({} parked, {} destroyed; {} hits / {} misses); cells {} in memory ({} released, {} on the free list, {} pieces kept, {} destroyed), environments {} in memory ({} parked), room meshes {}",
            rc.gfxobjs.0, rc.gfxobjs.1, rc.gfxobjs.4, rc.gfxobjs.2, rc.gfxobjs.3,
            rc.surfaces.0, rc.surfaces.1, rc.surfaces.4, rc.surfaces.2, rc.surfaces.3,
            rc.cells.0, rc.cells.1, rc.cell_free.0, rc.cell_free.1, self.dats.cells_ref().destroyed,
            rc.cells.2, rc.cells.3, rc.cells.4
        );
        // Item MM4: the stores S1 names beyond the cell path.
        let pr = self.effects.records.census();
        let (pairs, paletted, made, shared) = self.dats.combined_census();
        println!(
            "   combined textures (MM8): {pairs} (palette, image) pairs live for {paletted} paletted surfaces in memory; {made} made, {shared} shared since launch"
        );
        println!(
            "   record caches (MM4): degrade {} in memory ({} parked), anims {} ({} parked), mtables {} ({} parked), scenes {} ({} parked); emitters {} ({} parked), scripts {} ({} parked), script tables {} ({} parked)",
            rc.more[0].0, rc.more[0].1, rc.more[1].0, rc.more[1].1, rc.more[2].0, rc.more[2].1, rc.more[3].0, rc.more[3].1,
            pr[0].0, pr[0].1, pr[1].0, pr[1].1, pr[2].0, pr[2].1
        );
        if let Some(g) = &self.gfx {
            println!("   device stores (PF8): {}", g.world.gpu_census());
            // Item MM1: the allocator's committed bytes against the live objects' (§3.6 X3).
            println!(
                "   device memory (MM1): {}",
                crate::worldframe::WorldGpu::device_memory_census(&g.device)
            );
        }
    }

    /// Arm this frame's portal clip — `world/portals.md` §5.6's `PView` walk
    /// (roadmap B.7), §5.4's building walk (B.11), and everything else the
    /// frame settles before it draws.
    ///
    /// Per FRAME and not per scene: the walk is a function of where the camera
    /// is looking, so it re-runs every frame over the cells the scene loaded.
    /// The decision is the library's; this supplies the state it reads.
    ///
    /// **Every decision this frame takes before it draws**, through
    /// [`acre::worldframe::plan_frame`] — the matrices, the lighting
    /// regime, `portals.md` §5.6/§5.4's portal walk, §4.3 (c)'s landscape guard
    /// and (g)'s depth split.
    ///
    /// It replaces `arm_portal_clip`, and the replacement is the point of the
    /// `--world-shot` row: this takes `&self` and needs no `Gfx`, so a headless
    /// capture reaches the same decisions the window reaches instead of
    /// re-deriving a subset of them.
    pub fn world_plan(&self) -> crate::worldframe::FramePlan {
        let (tw, th) = match &self.gfx {
            Some(g) => (g.config.width, g.config.height),
            // Headless (`--world-shot`, `--probe-ui`): there is no surface, so
            // the target IS `--size`. **This is the line the old
            // `arm_portal_clip` could not have**: it opened with
            // `let Some(g) = &self.gfx else { return }`, so with no window it
            // took no decisions at all and every capture drew unclipped.
            None => (self.args.width, self.args.height),
        };
        self.world_plan_for(tw, th)
    }

    /// [`App::world_plan`] against a named target size — what a capture passes,
    /// so the rect the walk computes is the rect the texture actually has. A
    /// capture that planned against the surface and rendered into a differently
    /// sized texture would scissor the wrong pixels, and nothing would say so.
    pub fn world_plan_for(&self, tw: u32, th: u32) -> crate::worldframe::FramePlan {
        let v = self.ui.game_viewport();
        let base = crate::worldframe::clamp_viewport((v.x, v.y, v.w, v.h), tw, th);
        let aspect = v.w.max(1) as f32 / v.h.max(1) as f32;
        let lens = self.lens(aspect);
        let mut plan = crate::worldframe::plan_frame(&crate::worldframe::FrameInputs {
            dats: &self.dats,
            scene: &self.scene,
            indoor: self.indoor,
            scene_cell: self.scene_cell,
            // §5.3's three-way is against the CAMERA's viewpoint, never the
            // object's and never the player's. `Render::viewer_pos`: the frame
            // is block-local to `viewer_cell` (`camera.md` §3.13.1 item 12).
            cam: self.cam.frame(),
            // And `pipeline.md` §3.6's indoor/outdoor split is the CAMERA's cell
            // (`camera.md` §3.11's `viewer_cell`), never the player's — the
            // threshold row: a body in a doorway with the chase camera outdoors
            // is an OUTDOOR frame. It is the SWEEP's `curr_cell` — which is the
            // cell `cam` is measured in — and on §3.11's snap arm the player's
            // own cell, which `set_viewer(player.m_position)` stamped on `cam`.
            // [DERIVED — `camera.md` §3.11's snap arm leaves `viewer_cell` NULL and
            // `pipeline.md` §3.10.5.1 (f) leaves `DrawNoBlit`'s no-viewer-cell arm untraced
            // (item CV1): ours draws from the camera position's cell — the player's.]
            viewer_cell: self.viewer_cell.unwrap_or(self.cam.cell),
            base,
            fov_y: lens.fov_y,
            // The projection's aspect is the game viewport's — already clipped to the
            // back buffer by `UiEnv::game_viewport` (`panels.md` §5.3.9.1 item 3, item
            // SBOXVP1), the same rect `App::view_projection` (and therefore the world pick)
            // uses. `clamp_viewport` above only keeps the device rect inside a TARGET
            // smaller than the presentation (a surface a resize is shrinking under us).
            aspect,
            znear: lens.znear,
            zfar: lens.zfar,
            degrades: self.degrade_state(),
            atmosphere: self.atmosphere(),
        });
        // Item TP1e: `set_viewer`'s dynamic list for THIS frame (`lighting.md`
        // §3.2.1(a)) — what every drawn room arms in the record.
        let me = self.player_position();
        plan.room_lights = crate::dynlight::frame_dynamic_list(
            me.objcell.raw(),
            &me.frame,
            &self.scene.object_dyn_lights,
            &self.visible_cell_table(),
            // Item LE3 — §3.2: `max_dynamic_lights` is `SetDegradeLevelInternal`'s
            // (`7 + 3·bias`, `7 + 2·bias` below zero), the Lod state's own field.
            crate::degrade::lod().max_dynamic_lights.max(1) as usize,
        );
        // Item SG1: the frame's static list beside it (§3.4.2(c)) — the list
        // every object mesh selects from after the dynamic one (§3.6.3): the
        // indoor frame's, else the building interiors' (the lists
        // `scene::build_dyn_scene_in` expands against).
        plan.object_lights = self
            .scene
            .indoor
            .as_ref()
            .map_or(&self.scene.buildings.lights, |f| &f.lights)
            .clone();
        plan
    }

    /// `AC_FRAME_REPORT`: what the WINDOW planned this frame, on the console
    /// once a second — the three cells that must agree (the sweep's
    /// `curr_cell`, the position's, the walk's seed), the guard, the drawn
    /// cells, and which landscape half the device holds. A live picture with a
    /// bare region needs these numbers beside it; `--world-shot` cannot supply
    /// them for the window because it builds its own device state.
    ///
    /// Since item V the fields are `--debug-line`'s lines 1 and 2, built by
    /// ONE body ([`App::camera_fields`] → `debugline::camera_line`), so the
    /// console and the HUD cannot disagree about a frame.
    pub fn report_frame(&self, plan: &crate::worldframe::FramePlan) {
        println!(
            "frame {}: {} | {}",
            self.frames_drawn,
            self.player_loc(),
            crate::debugline::camera_line(&self.camera_fields(plan)),
        );
    }

    /// The character's `/loc`, in retail's format.
    pub fn player_loc(&self) -> crate::debugline::Loc {
        let pos = self.body().position();
        let q = pos.frame.quat();
        crate::debugline::Loc {
            cell: pos.objcell.raw(),
            origin: pos.frame.origin.to_array(),
            quat: [q.w, q.x, q.y, q.z],
        }
    }

    /// `--debug-line`'s line 2 (and `AC_FRAME_REPORT`'s): the drawn eye, the
    /// arm that placed it, and `plan`.
    pub fn camera_fields(
        &self,
        plan: &crate::worldframe::FramePlan,
    ) -> crate::debugline::CameraFields {
        let eye = self.cam.position();
        let point = crate::worldframe::viewer_cell(
            &self.land.land,
            &eye,
            self.scene_cell,
            self.scene.seen_outside,
        );
        let held = self
            .gfx
            .as_ref()
            .map(|g| g.world.holds_landscape(self.scene.landscape_gen));
        let mut fields = crate::debugline::CameraFields::of(
            plan,
            &self.scene,
            // The drawn eye's own `Position`, verbatim: its cell and its
            // block-local origin are `/loc`'s fields.
            crate::debugline::Loc {
                cell: self.cam.cell,
                origin: self.cam.pos.to_array(),
                quat: self.cam.frame().quat,
            },
            self.viewer_cell,
            self.viewer_state,
            crate::debugline::nearest_contact(&self.land.land, &eye),
            point,
            held,
        );
        fields.upload_error = self
            .gfx
            .as_ref()
            .and_then(|g| g.world.last_upload_error.clone());
        fields
    }

    /// `--debug-line`'s three lines for this frame.
    pub fn debug_lines(&self) -> Vec<String> {
        // Item FX6: no body (between the `0xF746` and his `0xF745`) — the instrument has no
        // position to print; it shows nothing rather than reaching the body.
        if self.driver.is_none() {
            return Vec::new();
        }
        self.debug_lines_for(&self.world_plan())
    }

    /// Item LO1 — the debug line on a hidden-world frame: no plan is taken, so no
    /// selection indicator row and the camera row the last drawn frame wrote.
    pub fn debug_lines_hidden(&self) -> Vec<String> {
        // Item FX6: the login tunnel can show before the player's create — no body, no line.
        if self.driver.is_none() {
            return Vec::new();
        }
        let timing = crate::debugline::FrameFields {
            fps: self.fps(),
            frame_ms: self.frame_ms,
            worst_ms: self.worst_frame_ms(),
            sim_steps: Some(self.driver.as_ref().expect(BODY).last_step().1),
        };
        vec![
            self.player_loc().to_string(),
            self.debug_camera_row.clone(),
            crate::debugline::motion_line(&timing, None, None),
        ]
    }

    /// Item DL1 (2026-10-05): the figures' inputs alone — `--debug-line=minimal`'s whole
    /// line, read off the frame clock and nothing else.
    pub fn debug_figures(&self) -> crate::debugline::FrameFields {
        crate::debugline::FrameFields {
            fps: self.fps(),
            frame_ms: self.frame_ms,
            worst_ms: self.worst_frame_ms(),
            sim_steps: None,
        }
    }

    /// [`App::debug_lines`] against a plan the caller already took.
    pub fn debug_lines_for(&self, plan: &crate::worldframe::FramePlan) -> Vec<String> {
        use crate::debugline::{motion_line, FrameFields, MotionFields, SelectedFields, SeqFields};
        let (forward_command, forward_speed, run_rate, velocity) =
            self.driver.as_ref().expect(BODY).motion();
        let (contact, on_walkable) = self.driver.as_ref().expect(BODY).ground();
        let player = MotionFields {
            style: self.stance.style,
            forward_command,
            forward_speed,
            run_rate,
            velocity: velocity.to_array(),
            contact,
            on_walkable,
            // The player's body runs no motion-table sequence in this client.
            seq: None,
        };
        let sel = self.selected.as_ref().map(|(gid, name)| {
            let door = self.doors.get(*gid);
            // PL1b: a posed non-door object reports its motion's command and
            // sequence too — before this, `seq none` on the forge was the line
            // reading the door store alone.
            let motion = self.motions.get(*gid);
            // PL1d: the slot's mirror pose and the motion's composed pose, so a
            // sidecar names which writer the device is showing.
            // Item DL1 (2026-10-05): the object's own part-0 slot, read by its index — not a
            // `debug_slots()` record for every dynamic slot, every frame.
            let drawn = self.gfx.as_ref().and_then(|g| {
                let object = *self.dyn_object_of.get(gid)?;
                let d = g.world.dynamics.as_ref()?;
                d.object_part0_model(object).map(|model| {
                    model
                        .transform_vector3(glam::Vec3::Y)
                        .normalize()
                        .to_array()
                })
            });
            let motion_fwd = motion.and_then(|m| {
                let scales = self
                    .dyn_records
                    .get(gid)
                    .map(crate::scene::DynRecord::part_scales)
                    .unwrap_or_default();
                m.drawn_transforms_in(m.cell, &scales)
                    .first()
                    .map(|(model, _)| {
                        model
                            .transform_vector3(glam::Vec3::Y)
                            .normalize()
                            .to_array()
                    })
            });
            SelectedFields {
                gid: *gid,
                name: name.clone(),
                drawn,
                motion_fwd,
                forward_command: door
                    .map(|d| d.command)
                    .or_else(|| motion.map(|m| m.command))
                    .or_else(|| {
                        self.session
                            .object(*gid)
                            .and_then(|o| o.forward_index)
                            .and_then(ac_physics::command::resolve_index)
                    }),
                seq: door
                    .and_then(|d| d.sequence())
                    .or_else(|| motion.and_then(|m| m.sequence()))
                    .and_then(SeqFields::of),
                // SI1: §6.9.6's inputs and answer for this plan, off the
                // sphere cache the frame's own call filled.
                indicator: self.bounding_box_cached(plan, *gid).and_then(|bbox| {
                    let e = self.dyn_entry(*gid)?;
                    Some(crate::debugline::IndicatorFields {
                        // D2: the Position §6.9.6 projected — a child's hand frame.
                        at: crate::debugline::Loc::from_position(&self.selection_at?.1),
                        refused: self.vivid_target != *gid,
                        sphere: *self.selection_spheres.get(&e.setup)?,
                        scale: e.scale,
                        bbox,
                    })
                }),
            }
        });
        let timing = FrameFields {
            fps: self.fps(),
            frame_ms: self.frame_ms,
            worst_ms: self.worst_frame_ms(),
            sim_steps: Some(self.driver.as_ref().expect(BODY).last_step().1),
        };
        vec![
            self.player_loc().to_string(),
            crate::debugline::camera_line(&self.camera_fields(plan)),
            motion_line(&timing, Some(&player), sel.as_ref()),
        ]
    }

    /// Record this frame's start for `--debug-line`'s fps — on the frame's
    /// latched clock, so the instrument reads the one value too.
    pub fn tick_frame_clock(&mut self) {
        let now = self.now();
        if let Some(&last) = self.frame_clock.back() {
            self.frame_ms = Some(((now - last) * 1000.0) as f32);
        }
        // Item HH10: the crossing frame's line, with the frame it happened in.
        if let Some(c) = self.crossing_line.take() {
            let total = f64::from(self.frame_ms.unwrap_or(0.0));
            let rest = total - c.loadpt_ms - c.compose_ms - c.upload_ms;
            println!(
                "== crossed into block {:#06x} — +{} ({} taken back) -{} blocks, {} resident | frame {:.1} ms (prev {:.1}) = loadpt {:.1} [release {:.1} regen {:.1} load {:.1} grab {:.1}] + compose {:.1} [pieces {:.1} bake {:.1} lights {:.1} buildings {:.1} ({} kept / {} composed{})] + upload {:.1} [release {:.1} compact {:.1} terrain {:.1} statics {:.1} commit {:.1} stamps {:.1}] + draw/rest {:.1}",
                c.block,
                c.loaded,
                c.taken_back,
                c.released,
                c.resident,
                total,
                f64::from(c.frame_before_ms.unwrap_or(0.0)),
                c.loadpt_ms,
                c.walk[0],
                c.walk[1],
                c.walk[2],
                c.walk[3],
                c.compose_ms,
                c.compose[0],
                c.compose[1],
                c.compose[2],
                c.compose[3],
                c.buildings_kept,
                c.buildings_composed,
                // Item CR4: the flag names a static-light COUNT change — the kept
                // fragments are MARKED (HH13c: re-burned at first draw, their
                // object parts relit now), nothing is cleared. The old text said
                // "CACHE CLEARED" on 29 of the recorded 82 crossings.
                if c.buildings_cache_cleared {
                    ", light count changed: kept fragments marked"
                } else {
                    ""
                },
                c.upload_ms,
                c.sync.ms_release,
                c.sync.ms_compact,
                c.sync.ms_terrain_add,
                c.sync.ms_statics_add,
                c.sync.ms_commit,
                c.sync.ms_stamps,
                rest
            );
            // **Item HH13 — `draw/rest` NAMED.** The crossing frame's every
            // stage against the frame before it (the stage clock keeps the
            // last two frames always), the record pass's own split, the grab's
            // split and the burn census — so the remainder is the clock's own
            // `end` gap and nothing else.
            if let (Some(cross), Some(prev)) =
                (self.stages.last.as_ref(), self.stages.before_last.as_ref())
            {
                let sum = |s: &crate::frametime::FrameSample, name: &str| -> f64 {
                    s.stages
                        .iter()
                        .filter(|(n, _)| *n == name)
                        .map(|(_, v)| v)
                        .sum()
                };
                let mut names: Vec<&'static str> = Vec::new();
                for (n, _) in &cross.stages {
                    if !names.contains(n) {
                        names.push(n);
                    }
                }
                let mut parts: Vec<String> = Vec::new();
                let mut billed = 0.0;
                for n in names {
                    let a = sum(cross, n);
                    let b = sum(prev, n);
                    billed += a;
                    if a >= 0.05 || b >= 0.05 {
                        parts.push(format!("{n} {a:.1}/{b:.1}"));
                    }
                }
                let r = self
                    .gfx
                    .as_ref()
                    .map(|g| g.world.last_record)
                    .unwrap_or_default();
                println!(
                    "   stages (crossing/prev ms): {} | unbilled {:.2} of {:.1} | record = uniforms+sky {:.1} degrades {:.1} order {:.1} ({} steps) doorways {:.1} passes {:.1} flush {:.1} | grab = init {:.1} + reload {:.1} | burns {} in {:.1} ms of the buildings phase; {} fragment(s) re-burned in place",
                    parts.join(", "),
                    cross.total_ms - billed,
                    cross.total_ms,
                    r.ms_sky,
                    r.ms_degrades,
                    r.ms_land_steps,
                    r.steps,
                    r.ms_doorways,
                    r.ms_passes,
                    r.ms_flush,
                    c.grab_split[0],
                    c.grab_split[1],
                    c.burn.0,
                    c.burn.1,
                    c.reburned,
                );
                // FP1 (b): the UI owners' work on the same two frames.
                println!(
                    "   hud owners (crossing): {} | (prev): {}",
                    crate::play::uiframe::describe_costs(&self.ui_costs[0], 8),
                    crate::play::uiframe::describe_costs(&self.ui_costs[1], 8)
                );
                // Item PH1: the `physics` stage by sub-term, crossing/prev,
                // beside what the steady sweep's work is proportional to.
                println!(
                    "   {}",
                    physics_line(cross, prev, &self.sweep_counts, self.motions.simulated())
                );
            }
            // HH13b: WHICH records the draw thread looked up since the last
            // crossing line, by file and type — the body behind a read burst
            // in the worker's window is named by its record kind.
            let lk = crate::datfiles::take_dat_lookups();
            if !lk.is_empty() {
                println!(
                    "   draw-side DAT lookups since the previous crossing line: {}",
                    crate::datfiles::describe_lookups(&lk)
                );
            }
            // **Item HH13c:** the same census BY STAGE (the stage clock bills
            // each read to the mark that follows it), and the record caches'
            // state — which body still reads the DAT on a steady frame is
            // named here, in the live log.
            let by_stage = crate::datfiles::take_dat_lookups_by_stage();
            if !by_stage.is_empty() {
                println!(
                    "   draw-side DAT lookups by stage: {}",
                    crate::datfiles::describe_lookups_by_stage(&by_stage)
                );
            }
            self.print_store_census();
            // Item TC1: LAND_BLOCK's free list and the composites the live cells name
            // (`world/cells.md` §3.5.2.1).
            let (parked, destroyed, _, _) = self.scene.lscape.land_block_census();
            let (dev, dev_unnamed) = self
                .gfx
                .as_ref()
                .map(|g| g.world.terrain.texture_residency())
                .unwrap_or((0, 0));
            println!(
                "   land blocks (TC1): {parked} parked on LAND_BLOCK's free list ({destroyed} destroyed); terrain composites {} held, {dev} on the device ({dev_unnamed} named only by parked blocks)",
                self.scene.textures.len()
            );
            let lc = self.land.census();
            println!(
                "   physics residency (BC1 / BC2 core + CELL free list): {} landblocks, {} interior cells, {} environments, {} static registrations (the statics' parts on the one SETUP / GFXOBJ store, ST5)",
                lc.0, lc.1, lc.2, lc.3
            );
            // Item SA2: the effects registry against the core.
            println!("   effects registry (SA2): {}", self.effects_census());
        }
        self.frame_clock.push_back(now);
        while self.frame_clock.front().is_some_and(|t| now - *t > 1.0) {
            self.frame_clock.pop_front();
        }
    }

    /// Item DL1: the longest frame in the window [`App::fps`] counts, ms.
    pub fn worst_frame_ms(&self) -> Option<f32> {
        self.frame_clock
            .iter()
            .zip(self.frame_clock.iter().skip(1))
            .map(|(a, b)| ((b - a) * 1000.0) as f32)
            .reduce(f32::max)
    }

    /// Frames per second over the last one-second window.
    pub fn fps(&self) -> Option<f32> {
        let (first, last) = (self.frame_clock.front()?, self.frame_clock.back()?);
        let span = (last - first) as f32;
        (self.frame_clock.len() >= 2 && span > 0.0)
            .then(|| (self.frame_clock.len() - 1) as f32 / span)
    }

    /// Push the current [`CpuScene`] at the GPU. Split out because both
    /// [`App::change_position`] and the outdoor load-point move need it and they
    /// used to hold two copies of it.
    pub fn upload_scene(&mut self) {
        let Some(g) = &mut self.gfx else { return };
        // One call: terrain, statics and §4.3 (h)'s blank-portal stamp are the
        // scene's, and a rebuild that refreshed two of the three is exactly the
        // class of drift `acre::worldframe` exists to remove.
        let (device, queue) = (g.device.clone(), g.queue.clone());
        match g
            .world
            .rebuild_scene(&device, &queue, &self.dats, &self.scene)
        {
            Ok(_) => g.world.last_upload_error = None,
            Err(e) => {
                println!("scene upload: {e}");
                // Item CI1: kept for `--debug-line` line 2 until an upload succeeds.
                g.world.last_upload_error = Some(e);
            }
        }
        // Item STANIM1 (`physics/animation.md` §3.18 item 3): a piece or fragment
        // goes up with its statics at the pose they were expanded with; every
        // stepped static's CURRENT parts go straight back onto the draws, so no
        // draw reads a frame cached at the load until the next sweep re-poses it.
        for i in 0..self.static_anims.len() {
            self.push_static_anim_pose(i);
        }
    }

    /// This frame's LOD inputs (`world/envcell.md` §3.13.2): `Render`'s degrade
    /// globals as `Render::CalcDegLevel` last left them ([`crate::degrade`], ticked once a
    /// frame on `render/pipeline.md` §3.10.4's rate — item OP4) and `degrades_disabled` —
    /// §3.13.4's reveal, held on the `CameraSet` because three of its four writers are that
    /// class's own methods.
    pub fn degrade_state(&self) -> ac_render::lod::LodFrame {
        crate::degrade::lod().frame(self.cam_set.degrades.disabled())
    }

    /// **Item FT6 — W9a `CellManager::CheckPrefetchStatus`** (`physics/frame.md` §3.7.2):
    /// skipped while `all_cells_available`; otherwise, at most once per **5.0 s** of
    /// `Timer::cur_time`, `PreFetchCells` over the square, and a positive result (nothing
    /// outstanding) → `UpdateLoadPoint` (its one caller), on the next `ChangePosition`.
    /// A complete install never arms it (`world/crossing.md` §2: *"never on a complete
    /// install"*).
    pub fn check_prefetch_status(&mut self) {
        if self.all_cells_available || self.driver.is_none() || self.indoor {
            return;
        }
        let now = self.now();
        if now - self.prefetch_poll_at <= 5.0 {
            return;
        }
        self.prefetch_poll_at = now;
        let block = self.driver.as_mut().expect(BODY).position().objcell.raw() >> 16;
        if self.scene.lscape.prefetch(block, false) == 0 {
            self.loadpoint_due = true;
        }
    }

    /// `CellManager::ChangePosition` (`portals.md` §4.1), outdoor arm, run per
    /// frame off the driver's position.
    ///
    /// §4.1 step 3 is the early-out: re-entering the same cell does nothing.
    /// Otherwise step 7's outdoor branch — `LScape::update_loadpoint(id)` —
    /// moves the load point, loads the blocks that came into range and
    /// **releases the ones that left**, then the GPU upload is recomposed from
    /// whatever is now resident. That release is the half that was missing:
    /// before B.3 this threw the single loaded block away and reloaded one.
    ///
    /// **B.8 adds the other side of step 6's discriminator.** `outdoor = (id &
    /// 0xFFFF) < 0x100` decides which arm runs, and the id changing across that
    /// line — a body walking through a building's door — is a boundary this used
    /// to be structurally unable to see, because it compared BLOCK words and
    /// both sides of a doorway are in the same block. [`App::change_position`]
    /// is that comparison; this stays the outdoor arm it always was.
    ///
    /// Steps 1/2/4/5/8 are still not here.
    pub fn rebuild_block_if_crossed(&mut self) {
        if self.indoor {
            return;
        }
        let block = self.driver.as_mut().expect(BODY).position().objcell.raw() >> 16;
        // `world/cells.md` §3.8: a table `SmartBox::set_mid_radius` released
        // (a `Render.LandscapeDrawDistance` change, no block moved) is
        // re-entered by the next `ChangePosition` — `update_loadpoint` on a
        // null table builds it whole at the new radius.
        // Item BP1: a move the physics change already made on the one table (a server
        // position, a re-entry after a radius release) is this frame's crossing to compose.
        let crossing = !(block == self.scene.block_word
            && self.scene.lscape.load_point().is_some())
            || self.scene.lscape.has_held_move();
        // `world/crossing.md` §1 step 6: the same-cell / same-block early-out. **Item FT6:** the
        // precompose worker is retired (ruled 2026-10-04: as retail does it): the
        // crossing's loading is `ChangePosition`'s alone, on its frame (§1.2–§1.5), with
        // W9a's 5 s poll ([`App::check_prefetch_status`]) for a record not yet in the DAT.
        if !crossing && !std::mem::take(&mut self.loadpoint_due) {
            return;
        }
        let t_loadpt = std::time::Instant::now();
        let eye = self.player_position();
        let report = {
            let d = self.dats.parts_mut();
            self.scene
                .lscape
                .update_loadpoint(d.cell, d.portal, d.region, block, d.mesh_cache)
        };
        // W9a's gate (`physics/frame.md` §3.7.2): `all_cells_available` — every block the
        // square wants is resident; a refused record keeps the 5 s poll armed.
        self.all_cells_available = self.scene.lscape.failed_count() == 0;
        self.scene.block_word = block;
        // Item FT2b: the crossing moved the core (`notify_change_size` / `init_dyn_objs`).
        self.objmaint.residency_changed();
        // Item CR2: the block events the static-animating list follows —
        // `notify_change_size` on the blocks that left the core, `init_static_objs`
        // on the ones that entered (`crossing.md` §1.4 step 10 / §1.5 step 15).
        self.push_block_statics(&report.statics_destroyed, &report.statics_inited);
        for (b, e) in &report.failed {
            println!("   block {b:#06x}: {e}");
        }
        if !report.changed() {
            // The two squares overlapped completely, nothing was released and
            // no block changed LOD band — a seam crossing inside an
            // already-resident neighbourhood at the same detail. Nothing to
            // re-upload. `LoadReport::changed` carries the third arm; without
            // it a block sliding into the full-detail core would gain statics
            // and scenery this branch then declined to upload.
            println!("== crossed into block {block:#06x} (resident square unchanged)");
            return;
        }
        // HH3c: `cells.md` §3.8 step 4 on the composed scene — the surviving
        // blocks' pieces are kept, the fallen-off dropped, the fetched and the
        // regenerated composed (HH3: the decoded terrain textures carried;
        // HH3b: the per-block building fragments carried). B.11: the doorways
        // move with the resident square, so the frame's building set is
        // replaced rather than kept — a doorway in a block that just left is
        // a walk into cells this scene no longer holds. `compose_landscape`
        // also answers the frame's BuildingScene.
        let loadpt_ms = t_loadpt.elapsed().as_secs_f64() * 1000.0;
        let t_compose = std::time::Instant::now();
        let _ = ac_render::statics::take_burn_census();
        // Item BC1: the physics surface takes the change first (`portals.md` §4.1 —
        // one `ChangePosition`), so the core's interiors are registered and the
        // compose tags them with that registration (`world/objects.md` §3.8.2(b)).
        let here = self.driver.as_mut().expect(BODY).position().objcell.raw();
        let d = self.dats.parts_mut();
        if let Err(e) =
            self.land
                .ensure_cell_on(d.mesh_cache, d.cells, &mut self.scene.lscape, here)
        {
            println!("cell {here:#010x}: residency: {e} — statics keep their own cell only");
        }
        self.scene.cell_regs = self.land.registration();
        match self.scene.recompose_landscape(&mut self.dats, &eye) {
            Ok(()) => {
                let compose_ms = t_compose.elapsed().as_secs_f64() * 1000.0;
                let burn = ac_render::statics::take_burn_census();
                self.stages.mark("scene-load");
                let t_upload = std::time::Instant::now();
                self.upload_scene();
                let upload_ms = t_upload.elapsed().as_secs_f64() * 1000.0;
                self.stages.mark("scene-upload");
                // Item HH10: the crossing line carries the phases and the
                // FRAME's total, so it is printed one frame late, when the
                // frame that did the crossing has its period (`tick_frame_clock`).
                let st = self.scene.last_compose;
                self.crossing_line = Some(CrossingLine {
                    block,
                    loaded: report.loaded.len(),
                    taken_back: report.land_block_hits.len(),
                    released: report.released.len(),
                    resident: self.scene.lscape.len(),
                    loadpt_ms,
                    walk: [
                        report.ms_release,
                        report.ms_regenerate,
                        report.ms_load,
                        report.ms_grab,
                    ],
                    compose_ms,
                    compose: [st.ms_pieces, st.ms_bake, st.ms_lights, st.ms_buildings],
                    buildings_kept: st.buildings_kept,
                    buildings_composed: st.buildings_composed,
                    buildings_cache_cleared: st.buildings_cache_cleared,
                    upload_ms,
                    sync: self
                        .gfx
                        .as_ref()
                        .map(|g| g.world.last_sync)
                        .unwrap_or_default(),
                    frame_before_ms: self.frame_ms,
                    grab_split: [report.ms_grab_init, report.ms_grab_reload],
                    burn,
                    reburned: self.scene.buildings.reburned_blocks,
                });
            }
            Err(e) => println!("block {block:#06x}: {e}"),
        }
    }

    /// Item MO1 — the snapshot's inputs now ([`DynInputs`]).
    fn dyn_inputs(&mut self) -> DynInputs {
        DynInputs {
            directory: self.session.directory_revision(),
            lost: self.objmaint.revision(),
            unplaced: (self.motions.unplaced_rev(), self.bodies.unplaced_rev()),
            landscape_gen: self.scene.landscape_gen,
            cells: self.dats.cells().revision(),
            buildings: self.scene.buildings.cells.clone(),
            player_cell: self.driver.as_mut().expect(BODY).position().objcell.raw(),
        }
    }

    /// Item MO1 — a resident object whose live cell left its uploaded GROUP (a room to
    /// the outdoors, one room to another) or its uploaded landblock (its residency):
    /// a change to the list's shape, which [`App::follow_registrations`]' per-object
    /// re-file does not make. Its live cell is the one that pass reads — a tracked
    /// creature's sim, else the directory's.
    fn movers_reshaped(&self) -> bool {
        // Item FT2b: a mover's cell change is an event of its MOVE — the positions the frame
        // adopted (`objmaint::MaintReport::adopted`) — never a per-frame diff of every entry.
        let me = self.session.player_id().map(|i| i.0).unwrap_or(0);
        self.adopted_positions
            .iter()
            .filter(|&&g| g != me)
            .any(|&g| {
                let Some(e) = self
                    .dyn_entries
                    .iter()
                    .find(|e| e.gid == g && e.attach.is_none())
                else {
                    return false;
                };
                if !self.dyn_object_of.contains_key(&e.gid) {
                    return false;
                }
                let cell = match self.motions.position(e.gid) {
                    Some(p) => p.objcell.raw(),
                    None => match self.session.object(e.gid).and_then(|o| o.position) {
                        Some(p) if p.objcell_id != 0 => p.objcell_id,
                        _ => return false,
                    },
                };
                let group_kept = if is_outdoor_cell(cell) {
                    crate::scene::group_of(e) == 0
                } else {
                    crate::scene::group_of(e) == cell
                };
                !group_kept || cell >> 16 != e.objcell >> 16
            })
    }

    /// The dynamics list, re-taken on the frame any input it reads changed (item MO1:
    /// no 250 ms beat — `world/objects.md` §3.8.1). A frame where nothing changed costs
    /// the input compare only.
    pub fn rebuild_dynamics_if_due(&mut self) {
        // Item LF5 — `ui/frontend.md` §3.6.5.3 item 6: `SmartBox::DrawNoBlit` skips
        // `update_viewer` and `RenderNormalMode` with no player — no world pass, so no dynamics
        // list before his create; it is built at the first tick after it.

        if self.driver.is_none() {
            return;
        }
        // The compare reads each input in place (the building set is cloned only when
        // the snapshot is re-taken).
        let cells = self.dats.cells().revision();
        let unchanged = self.dyn_seen.as_ref().is_some_and(|d| {
            d.directory == self.session.directory_revision()
                && d.lost == self.objmaint.revision()
                && d.unplaced == (self.motions.unplaced_rev(), self.bodies.unplaced_rev())
                && d.landscape_gen == self.scene.landscape_gen
                && d.cells == cells
                && d.player_cell == self.driver.as_mut().expect(BODY).position().objcell.raw()
                && d.buildings == self.scene.buildings.cells
        });
        if !self.dyn_dirty && unchanged && !self.movers_reshaped() {
            return;
        }
        self.dyn_dirty = false;
        self.dyn_seen = Some(self.dyn_inputs());
        // Item PD1: the list is re-planned — `set_nodraw` runs for what it adds.
        self.nodraw_due = true;
        // The frame's own regime decides both which objects are drawn and how
        // they are lit (`render/lighting.md` §3.6.1: "a property of the pass,
        // not of the object"), so the indoor frame is handed to both halves.
        let indoor = self.scene.indoor.clone();
        // HH1d: the RESIDENT store — every object a crossing might reveal, kept
        // expanded regardless of the viewer's current regime (`world/objects.md`
        // §3.8.1: a crossing changes which cells DRAW an object, not whether it
        // exists). The per-frame cell clip (`portals.md` §5.6) draws the visible
        // subset. So a doorway no longer adds or drops the rooms it reveals —
        // they were resident the whole time — and the tick's create/delete are
        // the object's real lifetime arms, not visibility.
        let snap = crate::scene::dyn_snapshot_in(
            &self.session,
            self.driver.as_ref().expect(BODY),
            indoor.as_ref(),
            &self.scene.buildings.cells,
            true,
        );
        self.stages.mark("dyn-snapshot");
        // **The player's own frame is not a reason to rebuild the list.** The
        // drawn body follows the sweep through `pose_player_body` (`physics/
        // animation.md` §3.11's `draw_pos` copy), so a snapshot that differs
        // from the uploaded one only by where the player stands IS the uploaded
        // list. Compare with the player's frame held at the uploaded one; a
        // rebuild for any other reason takes the fresh frame below.
        let me = self.session.player_id().map(|i| i.0).unwrap_or(0);
        let mut snap = snap;
        // Item OB1 — ONE frame per object for the draw AND the registrations: a
        // tracked object's is its sim's (`Motions::position`), as the per-frame
        // registration pass (`follow_registrations`) already takes it. Before OB1
        // this rebuild took the directory's (the wire's, or the id-0 body's write) —
        // two spots per object, the drawn one flipping between them.
        for e in snap.iter_mut().filter(|e| e.attach.is_none()) {
            if let Some(p) = self.motions.position(e.gid) {
                let q = p.frame.quat();
                e.objcell = p.objcell.raw();
                e.frame = ac_dat::setup::Frame {
                    origin: p.frame.origin.to_array(),
                    quat: [q.w, q.x, q.y, q.z],
                };
            }
        }
        // Item FX5 — `physics/animation.md` §3.14: a child has no frame of its own; it is
        // re-posed on its PARENT's step (composed off the parent's posed part in
        // `instantiate_dynamics`), and `SetPositionInternal` writes the parent's
        // `objcell_id` into every child. So a child takes its parent's final cell and
        // frame here, after the override above — it moves exactly when its parent does
        // and is never a mover of its own. A parent precedes its children in the snapshot
        // (a child is pushed after its parent's entry is found), so a chain resolves in order.
        for i in 0..snap.len() {
            let Some(parent) = snap[i].attach.as_ref().map(|a| a.parent) else {
                continue;
            };
            if let Some((objcell, frame)) = snap[..i]
                .iter()
                .find(|e| e.gid == parent)
                .map(|e| (e.objcell, e.frame))
            {
                snap[i].objcell = objcell;
                snap[i].frame = frame;
            }
        }
        // `cells.md` §3.10(i) point 3: an object standing on a block the
        // landscape refuses (not resident, or reduced) has no cell and is
        // not drawn. Item ARRIVE1: never the local player — his far teleport's
        // no-cell arm keeps the same object (`collision.md` §3.10 (3)).
        crate::scene::park_lost(&mut snap, &self.scene.lscape, me);
        // Item DC1 — `world/objects.md` §3.8.1 (PH1's `leave_visibility`, the
        // physics rows' filter above): an object in the LOST cell has no shadows
        // and is not drawn — an interior object of a block that left the core
        // included, which `park_lost`'s outdoor-cell test does not see. A
        // teleport's departed world is exactly such a set; its slots must not
        // stay on the device against a viewer a world away.
        // Item OBJM4 — `remote-objects.md` §3.5 PRECISION (A·R485): so is a body whose
        // placement was refused (or none has run): no cell, not in any cell's draw list,
        // until a later placement succeeds — the drain's refused re-entry included.
        let lost: std::collections::HashSet<u32> = snap
            .iter()
            .filter(|e| {
                e.attach.is_none()
                    && (self.objmaint.is_lost(e.gid)
                        || self.motions.unplaced(e.gid)
                        || self.bodies.unplaced(e.gid))
            })
            .map(|e| e.gid)
            .collect();
        if !lost.is_empty() {
            snap.retain(|e| {
                !lost.contains(&e.gid) && !e.attach.is_some_and(|a| lost.contains(&a.parent))
            });
        }
        // `collision.md` §3.8.1(h): every object's registration — the cells
        // its sorting sphere's portal closure reaches — travels with the
        // entry, so the draw can put it in each of them (`portals.md` §5.6.2).
        // Item FX7 — `world/cells.md` §3.8.3: the lists persist; a body re-files only when
        // its registration inputs changed, or a residency change left one of its cells
        // NULL (SC3 (1)'s law, here for the draw registration).
        {
            let lands = &self.land;
            let gen = lands.residency_gen();
            let resident = |c: u32| lands.resident(c);
            crate::scene::register_dynamics_held(
                &mut self.dats,
                &lands.land,
                &mut snap,
                Some((&mut self.dyn_reg_memo, gen, &resident)),
            );
            crate::scene::retain_dyn_regs(&mut self.dyn_reg_memo, &snap);
        }
        // **Item HH13c — the holders' links** (`objects.md` §3.8.0): every
        // resident object holds its Setup as `CPartArray::CreateSetup`'s
        // `DBObj::Get` does, released when it leaves the list, so a live
        // object's record never reaches the SETUP free list.
        self.dats
            .link_setups(snap.iter().filter(|e| e.attach.is_none()).map(|e| e.setup));
        crate::scene::null_cells(&mut snap, &self.scene.lscape);
        // PS2: `InitDefaults` for every object that entered, the leave for
        // every object that left (`render/particles.md` §3.1).
        self.effects_diff(&snap);
        // The same holds for what hangs off the player's body: a child's
        // snapshot frame is a placeholder copied from its parent's and its
        // cells are the parent's (`register_dynamics`), and the real child
        // frame is composed from the parent's posed part on the parent's own
        // physics step (`animation.md` §3.14 — `pose_player_body` moves the
        // children with the body). So a snapshot that differs from the
        // uploaded one only by where the player and its children stand IS the
        // uploaded list. Item FF: with a wielded item, every 250 ms of walking
        // rebuilt the whole list (~250 ms with Holtburg's population) for a
        // placeholder that had moved with the hand.
        let is_mine =
            |e: &crate::scene::DynEntry| e.gid == me || e.attach.is_some_and(|a| a.parent == me);
        let fresh: Vec<(u32, u32, ac_dat::setup::Frame, Vec<u32>)> = snap
            .iter()
            .filter(|e| is_mine(e))
            .map(|e| (e.gid, e.objcell, e.frame, e.cells.clone()))
            .collect();
        // **The player's move — its cell change included — is not a reason to
        // rebuild the list (item HH1).** `pose_player_body` copies the sweep's
        // frame onto the uploaded body every tick with a `get_block_offset`
        // that spans cells and blocks (`animation.md` §3.11's `draw_pos`), and
        // `set_player_cells` / `set_player_children` replace its registration
        // wholesale on every accepted move (`collision.md` §3.8.1(h) point 6).
        // So a snapshot that differs from the uploaded one only by WHERE the
        // player and its children stand — frame, registration, OR cell — IS
        // the uploaded list, and the boundary the player crosses moves them in
        // place. Before HH1 the `new.objcell == old.objcell` guard let a plain
        // landcell edge (~every 24 m of walking) force the whole-list rebuild
        // HH measured at 200–290 ms; the body was already being moved this way
        // between rebuilds, so the rebuild at the edge was pure redundancy.
        for new in snap.iter_mut().filter(|e| is_mine(e)) {
            let Some(old) = self.dyn_entries.iter().find(|e| e.gid == new.gid) else {
                continue;
            };
            if new.setup == old.setup
                && new.scale == old.scale
                && new.desc == old.desc
                && new.attach == old.attach
            {
                // Held for the DIFF only — the fresh values below are what a
                // real rebuild (for some OTHER object) actually uploads.
                new.objcell = old.objcell;
                new.frame = old.frame;
                new.cells = old.cells.clone();
                // **Item CR3:** his physics STATE word is held too. A teleport
                // sets and clears `HIDDEN_PS` on him (`objects.md` §3.8 step 4:
                // a flag write, the children's `NODRAW_PS` walked); nothing the
                // upload builds reads the word (`register_dynamics` reads only
                // the create's constant `HAS_PHYSICS_BSP_PS`), so a state flip
                // is not a re-dress — before CR3 it replaced the family twice
                // per `@teleloc` (the hide and the unhide), the second arm the
                // hop chain measured under the reblock's.
                new.state = old.state;
            }
        }
        // **HH5: any OTHER object that only MOVED is posed in place, never
        // rebuilt.** `physics/animation.md` §3.10/§3.11/§3.14: an object's
        // part frames are recomputed from its own frame every tick, in place;
        // `world/objects.md` §3.8.1: per frame per object retail does frames,
        // cell membership and light selection — zero decode. A survivor whose
        // dress (setup, scale, desc, attach) and group are unchanged but whose
        // frame, cell or registration moved is a MOVER: its held values enter
        // the diff (so it compares equal to the uploaded list), its fresh
        // values go to the pose writers below and into `dyn_entries` at every
        // exit with the player family's. A survivor whose group changed (a
        // room to the outdoors, a room to another room) takes its light
        // selection from its new cell (`lighting.md` §3.6.1) and is a
        // per-object remove + add in the incremental plan, still no list
        // rebuild.
        let mut movers: Vec<(u32, u32, ac_dat::setup::Frame, Vec<u32>)> = Vec::new();
        for new in snap.iter_mut().filter(|e| !is_mine(e)) {
            let Some(old) = self.dyn_entries.iter().find(|e| e.gid == new.gid) else {
                continue;
            };
            let same_dress = new.setup == old.setup
                && new.scale == old.scale
                && new.desc == old.desc
                && new.attach == old.attach;
            let same_group =
                self.dyn_group_of.get(&new.gid).copied() == Some(crate::scene::group_of(new));
            let moved =
                new.frame != old.frame || new.objcell != old.objcell || new.cells != old.cells;
            if same_dress && same_group && moved && self.dyn_object_of.contains_key(&new.gid) {
                movers.push((new.gid, new.objcell, new.frame, new.cells.clone()));
                new.objcell = old.objcell;
                new.frame = old.frame;
                new.cells = old.cells.clone();
            }
        }
        let mut fresh = fresh;
        if !movers.is_empty() {
            // **DR1:** `scene::build_dyn_scene_in` now files an object's
            // registration in BOTH arms, so an accepted move re-files the
            // mover whatever list it came from — `collision.md` §3.8.1(h)
            // point 6: "the registration is *replaced* wholesale on every
            // accepted move, and a body that steps off a portal stops being
            // drawn by the cell it left in the same tick".
            let posed = self.pose_movers(&movers);
            // A mover the device could not pose (not in its list) is not held:
            // it takes the rebuild arm below with its fresh values.
            for (gid, oc, f, c) in movers {
                if posed.contains(&gid) {
                    fresh.push((gid, oc, f, c));
                } else if let Some(e) = snap.iter_mut().find(|e| e.gid == gid) {
                    e.objcell = oc;
                    e.frame = f;
                    e.cells = c;
                }
            }
            self.stages.mark("dyn-move");
        }
        // **Item HH13d:** the player's own REGROUP (his cell is his light
        // group indoors, `lighting.md` §3.6.3: lights per object per its cell)
        // is a reason of its own — the early-out below compared the HELD
        // snapshot, which carries his uploaded cell, and swallowed it until
        // some other object changed; his lights then lagged a cell or more.
        let player_regrouped = self
            .dyn_entries
            .iter()
            .find(|e| e.gid == me)
            .is_some_and(|e| {
                self.dyn_group_of.get(&me).copied() != Some(crate::scene::group_of(e))
            });
        // **Item CR3 — the player's REBLOCK is a CELL CHANGE of his family's
        // slots, never a re-create.** `world/crossing.md` §1.2:
        // `ChangePosition`'s crossing path moves the player's `CPhysicsObj` to
        // its new cell and keeps its parts, materials and textures; §1.5 step
        // 16's `init_dyn_objs` drains the lost-cell table for the ENTERING
        // blocks' dynamics and §1.4 step 10 parks the LEAVING blocks' — the
        // player is in neither set, and retail rebuilds 0 objects on a
        // crossing. Item TE1 had made his landblock change a family REPLACE
        // through the plan (the dressed body's materials decoded and its
        // textures re-uploaded: `dyn-add` 9–12 ms on every crossing, walks
        // included — FP6 row 3), because `pose_player_body` expresses the body
        // in the block his slot was UPLOADED in (`camera.md` §3.13.2) and an
        // outdoor → outdoor teleport had left the slot 16 km behind. Now the
        // slots' block follows him: every family object (the body, his
        // children, his emitters) is re-expressed in the new landblock on the
        // device (`WorldFrame::reblock_dynamics`), and the App's record of the
        // uploaded cell and frame takes the same delta, so the pose writers
        // keep writing exact block-local numbers. §3.13.1's bound holds on a
        // teleport for the same reason.
        if let Some(&(_, cell, _, _)) = fresh.iter().find(|f| f.0 == me) {
            if let Some(&(uploaded_cell, _)) = self.dyn_uploaded.get(&me) {
                if cell >> 16 != uploaded_cell >> 16 {
                    let family_gids: Vec<u32> =
                        snap.iter().filter(|e| is_mine(e)).map(|e| e.gid).collect();
                    let mut objects: Vec<usize> = family_gids
                        .iter()
                        .filter_map(|g| self.dyn_object_of.get(g).copied())
                        .collect();
                    // DC1: the family's emitter objects were uploaded against
                    // the family's cell (`owner_upload`), so they move with it.
                    objects.extend(
                        self.particle_objects
                            .iter()
                            .filter(|((g, _), _)| family_gids.contains(g))
                            .map(|(_, po)| po.object),
                    );
                    let slots = match &mut self.gfx {
                        Some(g) => {
                            let (device, queue) = (g.device.clone(), g.queue.clone());
                            g.world.reblock_dynamics(&device, &queue, &objects, cell)
                        }
                        None => 0,
                    };
                    for gid in &family_gids {
                        if let Some((c, f)) = self.dyn_uploaded.get_mut(gid) {
                            // BD-A's one rebase statement: the uploaded frame,
                            // measured in the old block, expressed in the new.
                            *f = ac_render::space::frame_in_block(cell, *c, f);
                            *c = cell;
                        }
                    }
                    // TE1: what the DEVICE holds for him, never the snapshot's
                    // fresh frame — the cell is new, the frame is the upload's.
                    self.dyn_player = self
                        .dyn_object_of
                        .get(&me)
                        .zip(self.dyn_uploaded.get(&me))
                        .map(|(&o, &(c, f))| (o, c, f));
                    self.dyn_player_posed = None;
                    self.dyn_player_frame = None;
                    println!(
                        "dyn: player family re-celled in place (CR3): {uploaded_cell:#010x} → {cell:#010x}, {} object(s) / {slots} slot(s), nothing re-created",
                        objects.len()
                    );
                    self.stages.mark("dyn-family");
                }
            }
        }
        // **Item RG1 — the family's REGROUP is a CELL CHANGE, not a re-create.**
        // `lighting.md` §3.6.3 chooses lights per object per cell and `crossing.md` §1.2
        // keeps the object's parts and materials across a cell change: each family object
        // whose group moved (the outdoors ↔ an interior cell, or one room to another) —
        // with its emitter objects, each under the group and the ONE cell of its owner (FX18) — is
        // re-filed in place under its fresh group and registration (`WorldGpu::regroup_dynamics`), its
        // light mode the new cell's. Nothing is re-created; the plan's family replace
        // (HH13d) no longer runs for a regroup. A member the device does not hold is left to
        // the plan.
        let mut player_regrouped = player_regrouped;
        if player_regrouped {
            let mut all = true;
            for (gid, oc, _, cells) in &fresh {
                let tag = if ac_types::position::is_outdoor_cell(*oc) {
                    0
                } else {
                    *oc
                };
                if self.dyn_group_of.get(gid) == Some(&tag) {
                    continue;
                }
                let Some(&object) = self.dyn_object_of.get(gid) else {
                    all = false;
                    continue;
                };
                // Item FX18 — `render/particles.md` §3.3 step 3: the gid's emitter
                // objects take ONE shadow, in the owner's cell (`oc`) — never the
                // body's sorting-sphere registration (`cells`), which filed and measured
                // each in every cell the body touched.
                let mut emitters = Vec::new();
                for ((g, _), po) in self.particle_objects.iter_mut() {
                    if g == gid {
                        emitters.push(po.object);
                        po.cells = vec![*oc];
                        po.group = tag;
                    }
                }
                let objects = 1 + emitters.len();
                let refiled = match &mut self.gfx {
                    Some(g) => {
                        let queue = g.queue.clone();
                        g.world.regroup_dynamics(&queue, &[object], tag, cells)
                            + g.world.regroup_dynamics(&queue, &emitters, tag, &[*oc])
                    }
                    None => 0,
                };
                println!(
                    "dyn: {gid:#010x} regrouped in place (RG1): group {:#010x} → {tag:#010x}, {} object(s) / {refiled} draw(s), nothing re-created",
                    self.dyn_group_of.get(gid).copied().unwrap_or(0),
                    objects
                );
                self.dyn_group_of.insert(*gid, tag);
                // The uploaded record and the held snapshot take the fresh cell together,
                // so neither the early-out nor the plan reads the regroup as a change.
                for e in self
                    .dyn_entries
                    .iter_mut()
                    .chain(snap.iter_mut())
                    .filter(|e| e.gid == *gid)
                {
                    e.objcell = *oc;
                    e.cells = cells.clone();
                }
            }
            if all {
                player_regrouped = false;
                self.stages.mark("dyn-regroup");
            }
        }
        if snap == self.dyn_entries && !player_regrouped {
            // Only the player family and the movers moved: keep `dyn_entries`
            // current with the fresh poses so a later rebuild uploads the right
            // place, but do NOT rebuild now — the live pose writers carry them.
            for (gid, oc, f, c) in fresh {
                if let Some(e) = self.dyn_entries.iter_mut().find(|e| e.gid == gid) {
                    e.objcell = oc;
                    e.frame = f;
                    e.cells = c;
                }
            }
            return;
        }
        // **HH1c: an INCREMENTAL tick applies only the objects that left or
        // entered, instead of rebuilding the whole list.** A same-regime create
        // or delete, and the seam's −17 released-block objects (`world/objects.md`'s
        // create/delete; `world/cells.md` §3.8 step 4's block release), are one
        // `remove_dynamics` / `add_dynamics` each. It fires only WITHIN one frame
        // regime (a flip re-lights every survivor — HH1c/f, still a rebuild here),
        // with no survivor moved, re-dressed or regrouped and no player-family
        // change; `dyn_object_of` names each survivor's object index, so no index
        // moves. (The house door flips regime both ways, so it still rebuilds.)
        // **Item HH13d — the compaction, in place.** HH1c rebuilt the whole
        // list once half its slots were dead; the renderer compacts its slots
        // in place and keeps every object index (`WorldGpu::compact_dynamics`,
        // HH1b's body the landscape half already used), so the plan never
        // sees a half-dead table. What can still rebuild whole is the first
        // tick.
        if let Some(g) = &mut self.gfx {
            let (dead, total) = g.world.dynamics_occupancy();
            if total > 0 && dead * 2 > total {
                let dropped = g.world.compact_dynamics(&g.queue);
                println!(
                    "dyn: dynamics slots compacted in place (HH13d): {dropped} dead of {total} dropped, every object index kept"
                );
                self.stages.mark("dyn-compact");
            }
        }
        // Item PD1 — an object that left the table takes its dressed bake with it.
        {
            let live: std::collections::HashSet<u32> = snap.iter().map(|e| e.gid).collect();
            self.dats.retain_dressed(|g| live.contains(&g));
        }
        let plan = self.incremental_plan(&snap);
        if let crate::scene::Plan::Incremental {
            removed,
            mut added,
            family_changed,
        } = plan
        {
            // **Item HH13d:** the player family's entries were HELD for the
            // diff; the ones being REPLACED are added at their FRESH cell and
            // frame — that is the point of the replace (the lights of the new
            // cell, `lighting.md` §3.6.3; the registration of the new cell).
            for (gid, oc, f, c) in fresh {
                if let Some(e) = snap.iter_mut().find(|e| e.gid == gid) {
                    e.objcell = oc;
                    e.frame = f;
                    e.cells = c.clone();
                }
                if let Some(e) = added.iter_mut().find(|e| e.gid == gid) {
                    e.objcell = oc;
                    e.frame = f;
                    e.cells = c;
                }
            }
            if family_changed {
                let what: Vec<String> = added
                    .iter()
                    .filter(|e| e.gid == me || e.attach.is_some_and(|a| a.parent == me))
                    .map(|e| {
                        format!(
                            "{:#010x} {} → {:#010x}",
                            e.gid,
                            self.dyn_group_of
                                .get(&e.gid)
                                .map_or("(new)".to_string(), |g| format!("{g:#010x}")),
                            crate::scene::group_of(e)
                        )
                    })
                    .collect();
                println!(
                    "dyn: player family replaced in place (HH13d): {} — no whole-list rebuild",
                    what.join(", ")
                );
            }
            self.stages.mark("dyn-snapshot");
            // Leave.
            // **Item FLAME1** — `render/particles.md` §3.3 step 3: an emitter's object is a
            // CHILD of its owner, and `physics/animation.md` §3.14: `leave_cell` /
            // `remove_shadows_from_cells` recurse into the children — so a leaving object's
            // emitter objects leave with it (an unwielded weapon's flame stayed on the device
            // where the hand last was, unposed). The emitter itself is untouched: it is
            // parked, and re-uploaded when its owner re-enters (below, after the family).
            let leaving: Vec<((u32, u32), crate::play::effects::ParticleObject)> = self
                .particle_objects
                .iter()
                .filter(|((g, _), _)| removed.contains(g))
                .map(|(k, po)| (*k, po.clone()))
                .collect();
            for ((gid, id), po) in leaving {
                self.particle_objects.remove(&(gid, id));
                // Item SW3 / MM1 (0): unbound with its `CYpt` kept, as the family rebuild does.
                let last = self
                    .gfx
                    .as_ref()
                    .and_then(|g| g.world.dynamic_cypt(po.object));
                self.effects.unbind_object(gid, id, last);
                if let Some(g) = &mut self.gfx {
                    g.world.remove_dynamics(po.object);
                }
                self.parked_emitters
                    .insert((gid, id), (po.sprite, po.max_particles));
            }
            if let Some(g) = &mut self.gfx {
                for gid in &removed {
                    if let Some(&obj) = self.dyn_object_of.get(gid) {
                        g.world.remove_dynamics(obj);
                    }
                }
            }
            self.pick_set.retain(|p| !removed.contains(&p.gid));
            for gid in &removed {
                // Item TP1e: its LIGHTLIST leaves with it.
                self.object_light_regs.remove(gid);
                self.object_setup_lights.remove(gid);
                self.object_lit.remove(gid);
                self.dyn_object_of.remove(gid);
                self.dyn_group_of.remove(gid);
                // Item MR2 (`world/memory.md` S2.2 (d)): its links on its records do NOT
                // go here — leaving the list is `leave_visibility` (lost) or a range cut,
                // and `leave_cell` keeps the part array; the hold goes with the record at
                // the delete ([`App::drop_dyn_record`]).
                self.dyn_door_posed.remove(gid);
                self.pose_gen += 1;
                self.dyn_uploaded.remove(gid);
                self.trace_selected_dyn(*gid, "removed from the dynamics list");
            }
            self.stages.mark("dyn-remove");
            // Enter — one object at a time (`world/objects.md`'s create →
            // InitObject → add_to_cell), each built at the current regime.
            if !added.is_empty() {
                self.retain_dyn_records();
                // Item FX8 — `world/inventory.md` §3.9: a child attaches at its create
                // (`set_parent(obj, GetObjectA(parent_id), location_id)`), its parent
                // already built. The snapshot is gid-ordered, so a child with a lower gid
                // than the parent entering beside it came first, found no parent record,
                // was refused and never re-made. The batch is built in the upload order
                // ([`crate::scene::upload_order`]: each parent, then its children by
                // CHILDLIST slot) — the parent's record exists when its child composes.
                {
                    let gids: Vec<u32> = added.iter().map(|e| e.gid).collect();
                    let order = crate::scene::upload_order(&gids, &added);
                    added.sort_by_key(|e| order.iter().position(|g| *g == e.gid));
                }
                for entry in &added {
                    let group = crate::scene::group_of(entry);
                    // Item C4: a child is built beside the parent it names —
                    // uploaded already (`dyn_entries`) or entering in this
                    // same batch — never from a one-entry slice.
                    // Item ST7a: the entering object's record — made at its create, or
                    // recomposed when it already has one; a child hangs off its parent's.
                    let live: std::collections::HashSet<u32> = added
                        .iter()
                        .chain(self.dyn_entries.iter())
                        .map(|e| e.gid)
                        .collect();
                    let gids = crate::scene::sync_dynamics(
                        &mut self.dats,
                        &mut self.dyn_records,
                        std::slice::from_ref(entry),
                        |g| live.contains(&g),
                    );
                    // DR2: the incremental arm builds its parts the same way,
                    // so an object that ENTERS the list mid-session is posed by
                    // its animation too (§3.10) — not at its placement key.
                    crate::scene::apply_animation_pose_to(&mut self.dyn_records, &gids, |gid| {
                        self.doors
                            .get(gid)
                            .and_then(crate::doors::Door::animation_parts)
                            .or_else(|| {
                                self.motions
                                    .get(gid)
                                    .and_then(crate::motions::Motion::animation_parts)
                            })
                    });
                    for d in crate::scene::record_views(&self.dyn_records, &gids) {
                        // Item PF8: the object's links on its GfxObj records.
                        self.dyn_holds.insert(d.gid, DynHold::of(&d.inst));
                    }
                    // Item TP1e: `InitLights` on an object that ENTERS the
                    // list mid-session — before TP1e only a whole rebuild
                    // registered lights, so the Uziz portal (created after the
                    // arrival's compose) never reached either list.
                    {
                        let records = std::mem::take(&mut self.dyn_records);
                        self.register_object_lights(&crate::scene::record_views(&records, &gids));
                        self.dyn_records = records;
                    }
                    let picks = build_pick_set(
                        &mut self.dats,
                        &crate::scene::record_views(&self.dyn_records, &gids),
                    );
                    let me_pos = self.player_position();
                    let built = crate::scene::build_dyn_scene_in(
                        &mut self.dats,
                        &crate::scene::record_views(&self.dyn_records, &gids),
                        std::slice::from_ref(entry),
                        indoor.as_ref(),
                        Some(&self.scene.buildings),
                        Some(me),
                        Some(&me_pos),
                        &self.scene.object_dyn_lights,
                    );
                    // Item PICK1: the draw items carry the parts' pick tags (§3.9.4); item
                    // PICK2: each its own level's GfxObj (§3.9.5).
                    let built = built.map(|mut b| {
                        crate::play::pick::tag_scene_picks(&mut b.scene, &b.gids, &mut self.dats);
                        b
                    });
                    self.pick_set.extend(picks);
                    match built {
                        Ok(built) => {
                            // Item PF8: the batch's surfaces, linked by each of
                            // its objects for as long as one is resident.
                            let mats = std::sync::Arc::new(built.scene.materials.clone());
                            for gid in &built.gids {
                                if let Some(h) = self.dyn_holds.get_mut(gid) {
                                    h.materials = mats.clone();
                                }
                            }
                            if let Some(g) = &mut self.gfx {
                                let (device, queue) = (g.device.clone(), g.queue.clone());
                                let base = g.world.add_dynamics(&device, &queue, &built.scene);
                                for (i, gid) in built.gids.iter().enumerate() {
                                    self.dyn_object_of.insert(*gid, base + i);
                                    // Item FT3: a re-added lit object takes its materials
                                    // again (`panels.md` §6.24.4) — at the add.
                                    if self.world_lights.contains_key(gid) {
                                        self.world_lights_dirty.push(*gid);
                                    }
                                    self.dyn_group_of.insert(*gid, group);
                                    self.dyn_uploaded.insert(*gid, (entry.objcell, entry.frame));
                                    self.trace_selected_dyn(
                                        *gid,
                                        "added to the dynamics list at rest",
                                    );
                                }
                            }
                        }
                        Err(e) => println!("dynamics add: {e}"),
                    }
                }
                self.stages.mark("dyn-add");
            }
            self.fold_object_lights();
            // **Item HH13d — the family's slot state, as the whole rebuild sets
            // it:** the player's object index, cell and frame the device now
            // holds (`dyn_player`), his children's slots, his Setup, and the
            // pose keys cleared so the next `pose_player_body` writes his pose
            // and re-registers the family (`set_player_cells` /
            // `set_player_children`, `collision.md` §3.8.1(h) point 6;
            // `animation.md` §3.14's children off his parts).
            if family_changed {
                self.player_setup = snap
                    .iter()
                    .find(|e| e.gid == me)
                    .and_then(|e| self.dats.setup(ac_types::DataId::new(e.setup)));
                // Item TE1: the cell and frame the DEVICE holds for him
                // (`dyn_uploaded`, written by the add that uploaded his slot),
                // never the snapshot's fresh ones — a family change that did
                // not replace HIM (a child leaving) must not move the block
                // `pose_player_body` expresses his body in.
                self.dyn_player = self
                    .dyn_object_of
                    .get(&me)
                    .zip(self.dyn_uploaded.get(&me))
                    .map(|(&o, &(c, f))| (o, c, f));
                self.dyn_player_children = snap
                    .iter()
                    .filter(|e| e.attach.is_some_and(|a| a.parent == me))
                    .filter_map(|e| self.dyn_object_of.get(&e.gid).copied())
                    .collect();
                // Item DC1: the family's EMITTER objects were uploaded against the
                // family's old cell (`owner_upload`: block-local to the UPLOADED
                // cell) and `refile_particle_objects` moves only their cells — so
                // they are rebuilt with the family, in the block it now stands in
                // (`render/camera.md` §3.13.2's current-cell block term).
                let family: std::collections::HashSet<u32> = snap
                    .iter()
                    .filter(|e| e.gid == me || e.attach.is_some_and(|a| a.parent == me))
                    .map(|e| e.gid)
                    .collect();
                let emitters: Vec<((u32, u32), crate::play::effects::ParticleObject)> = self
                    .particle_objects
                    .iter()
                    .filter(|((g, _), _)| family.contains(g))
                    .map(|(k, po)| (*k, po.clone()))
                    .collect();
                for ((gid, id), po) in emitters {
                    self.particle_objects.remove(&(gid, id));
                    // Item SW3: the emitter's object is unbound with it (rebound at the upload).
                    // Item MM1 (0): its `CYpt` persists across the rebuild.
                    let last = self
                        .gfx
                        .as_ref()
                        .and_then(|g| g.world.dynamic_cypt(po.object));
                    self.effects.unbind_object(gid, id, last);
                    if let Some(g) = &mut self.gfx {
                        g.world.remove_dynamics(po.object);
                    }
                    if let Some(np) =
                        self.upload_particle_object(gid, id, po.sprite, po.max_particles)
                    {
                        self.particle_objects.insert((gid, id), np);
                    }
                }
                self.dyn_player_posed = None;
                self.dyn_player_frame = None;
                self.stages.mark("dyn-family");
            }
            // `dyn_gids` stays INDEX-ALIGNED (object index -> gid, a removed
            // slot 0) so `pose_doors`/`door_pose_writes` still map a door's gid
            // to its object; `dyn_object_of` is the authority the incremental
            // remove/add wrote, so rebuild the vector from it.
            let len = self
                .dyn_object_of
                .values()
                .copied()
                .max()
                .map(|m| m + 1)
                .unwrap_or(0);
            let mut gids = vec![0u32; len];
            for (gid, idx) in &self.dyn_object_of {
                gids[*idx] = *gid;
            }
            self.dyn_gids = gids;
            self.pose_gen += 1;
            self.set_dyn_entries(snap);
            // Item FLAME1: an entering object's parked emitters re-enter with it. Item FLAME2:
            // after `set_dyn_entries` — `owner_upload` finds the owner in `dyn_entries`, and a
            // re-entering weapon is in the NEW list only.
            self.unpark_dynamic_emitters();
            self.stages.note_change();
            return;
        }
        for (gid, oc, f, c) in fresh {
            if let Some(e) = snap.iter_mut().find(|e| e.gid == gid) {
                e.objcell = oc;
                e.frame = f;
                e.cells = c;
            }
        }
        self.set_dyn_entries(snap);
        // The Indoor-frame-time row: where the DRAWN body is about to be put.
        // Every rebuild that carries the player is one upload of it.
        let drawn = self
            .dyn_entries
            .iter()
            .find(|e| e.gid == me)
            .map(|e| e.frame.origin);
        if let Some(at) = drawn {
            if let Some(run) = self.frame_timing.as_mut().filter(|r| r.started.is_some()) {
                run.drawn_uploads += 1;
            }
            self.note_drawn_body(at);
        }
        // The instantiation feeds BOTH the draw and the pick, so the pick set
        // is exactly the frame's drawn meshes (§3.9.3). It is built even
        // headless: `--probe-ui` never opens a device, and the pick it runs has
        // to be the same one the window runs.
        // **Item ST7a — the records** (`world/objects.md` §3.6): each object's ONE part
        // array, recomposed in place (`UpdateParts`) or made when it is new or its Setup /
        // placement key / ObjDesc changed; everything below reads them.
        self.retain_dyn_records();
        let gids = crate::scene::sync_dynamics(
            &mut self.dats,
            &mut self.dyn_records,
            &self.dyn_entries,
            |_| false,
        );
        // **Item DR2, `physics/animation.md` §3.10.** A tracked door's or
        // creature's parts are its ANIMATION's, never its placement key's:
        // applied here, so the uploaded mesh and the pick set below are built
        // from one pose and no later writer decides whether the leaf is on its
        // frame. (A door's create seeds its cycle at once — §3.6, §3.7.11.)
        crate::scene::apply_animation_pose_to(&mut self.dyn_records, &gids, |gid| {
            self.doors
                .get(gid)
                .and_then(crate::doors::Door::animation_parts)
                .or_else(|| {
                    self.motions
                        .get(gid)
                        .and_then(crate::motions::Motion::animation_parts)
                })
        });
        self.stages.mark("dyn-instantiate");
        // Item PF8: the whole list's links on its GfxObj records, re-taken. Item MR2
        // (`world/memory.md` S2.2 (d)): an object out of the list (lost, its 25 s delete
        // pending) keeps its hold while its record lives.
        for d in crate::scene::record_views(&self.dyn_records, &gids) {
            self.dyn_holds.insert(d.gid, DynHold::of(&d.inst));
        }
        // **Item HL1b — `render/lighting.md` §3.1's `CPartArray::InitLights`.**
        // A placed object's Setup `LIGHTINFO`s are cloned into a `LIGHTLIST` and
        // **registered with the object's cell**; the cell then contributes them
        // to the world lists while it is visible. `instantiate_static` has
        // already composed each one with its owner's placement, so registering
        // them is this: the frame's own objects become candidates for §3.2's
        // static list beside the cells' statics, and the portal in an alcove
        // lights the alcove.
        //
        // §3.6.1 fixes the CADENCE and it is deliberately not the object's —
        // *"the world lists it reads are rebuilt by the crossing, not by the
        // object"*: `CellManager::ChangePosition` zeroes the two counters and
        // `flush_cells` refills them. So this writes the registration and the
        // next scene load (our `ChangePosition`) is what folds it in. A light
        // that arrives with a new object joins the list at the next crossing,
        // exactly as retail's does.
        //
        // **Item TP1b — §3.4.2(b): bit 0 `STATIC_PS` is the static/dynamic
        // discriminator and nothing else.** `InitLights` builds an object's
        // LIGHTLIST only while it is lit (`set_lights` toggles
        // `LIGHTING_ON_PS`), copies the owner's `PhysicsState` bit 0 into
        // `LIGHTOBJ+0x44`, and then `add_static_to_global_lights` offers the
        // entries whose bit is SET while `add_dynamic_to_global_lights` tests
        // *"the exact complement"*. HL1b put EVERY placed object's light on the
        // STATIC list whatever its state; a town portal is `0x0c0c` — lit, NOT
        // static — so its light belongs on the DYNAMIC one, which is the list
        // §3.6.5's `minimize_envcell_lighting` arms whole for a cell's own room
        // mesh. On the static list it could only reach a room through the burn,
        // and the burn is scoped by §3.4.2(c) to the entered cell's PVS: the
        // portal's pink never reached the alcove captured (item TP1).
        // Item TP1e: the whole list's registrations replace the map; the
        // incremental arm edits it object by object (`register_object_lights`).
        self.object_light_regs.clear();
        {
            let records = std::mem::take(&mut self.dyn_records);
            self.register_object_lights(&crate::scene::record_views(&records, &gids));
            self.dyn_records = records;
        }
        self.fold_object_lights();
        // The rebuilt list is at the rest pose: every door owes a re-pose.
        self.dyn_door_posed.clear();
        self.pose_gen += 1;
        // **Item HH13d:** the ARM is named — a whole rebuild is the first
        // tick or HH1c's compaction now; the player family never (the
        // sabotage arm names its refusal).
        let arm = match &plan {
            crate::scene::Plan::Whole(r) => format!("{r:?}"),
            crate::scene::Plan::Incremental { .. } => "incremental (unreachable)".into(),
        };
        println!(
            "dyn: whole dynamics rebuild at rest — arm {arm}; {} entries",
            self.dyn_entries.len()
        );
        if let Some((gid, _)) = &self.selected {
            self.trace_selected_dyn(*gid, "whole dynamics rebuild at rest");
        }
        self.print_door_filing();
        self.pick_set = build_pick_set(
            &mut self.dats,
            &crate::scene::record_views(&self.dyn_records, &gids),
        );
        self.stages.mark("dyn-pick");
        let me_pos = self.player_position();
        let Some(g) = &mut self.gfx else { return };
        let (device, queue) = (g.device.clone(), g.queue.clone());
        match crate::scene::build_dyn_scene_in(
            &mut self.dats,
            &crate::scene::record_views(&self.dyn_records, &gids),
            &self.dyn_entries,
            indoor.as_ref(),
            Some(&self.scene.buildings),
            Some(me),
            Some(&me_pos),
            &self.scene.object_dyn_lights,
        ) {
            Ok(mut built) => {
                // Item PICK1: the draw items carry the parts' pick tags (§3.9.4); item PICK2:
                // each its own level's GfxObj (§3.9.5).
                crate::play::pick::tag_scene_picks(&mut built.scene, &built.gids, &mut self.dats);
                // Item PF8: the list's surfaces, linked by every object of it.
                let mats = std::sync::Arc::new(built.scene.materials.clone());
                for gid in &built.gids {
                    if let Some(h) = self.dyn_holds.get_mut(gid) {
                        h.materials = mats.clone();
                    }
                }
                // Item MM1 (0): the emitters' `CYpt` fields outlive the renderer.
                self.keep_particle_cypts();
                self.gfx
                    .as_mut()
                    .expect("gfx")
                    .world
                    .set_dynamics(&device, &queue, &built.scene);
                // PS2: the renderer was replaced — every emitter's hidden
                // object goes back on it.
                self.reupload_particle_objects();
                // The player's setup, for the per-move registration below.
                self.player_setup = self
                    .dyn_entries
                    .iter()
                    .find(|e| e.gid == me)
                    .and_then(|e| self.dats.setup(ac_types::DataId::new(e.setup)));
                // The player's slot and the `Position` the GPU now holds for
                // it — cell and block-local frame — what `pose_player_body`
                // moves from until the next rebuild.
                let uploaded = self
                    .dyn_entries
                    .iter()
                    .find(|e| e.gid == me)
                    .map(|e| (e.objcell, e.frame));
                self.dyn_player = built
                    .gids
                    .iter()
                    .position(|g| *g == me)
                    .zip(uploaded)
                    .map(|(o, (c, f))| (o, c, f));
                // A·R110: the slots of whatever hangs off the player's body,
                // so the sweep moves the sword with the hand.
                self.dyn_player_children = self
                    .dyn_entries
                    .iter()
                    .filter(|e| e.attach.is_some_and(|a| a.parent == me))
                    .filter_map(|e| built.gids.iter().position(|g| *g == e.gid))
                    .collect();
                self.dyn_player_posed = None;
                self.dyn_player_frame = None;
                self.dyn_gids = built.gids.clone();
                self.pose_gen += 1;
                // HH1c: gid -> object index and gid -> group cell, for the
                // incremental tick's remove/add and its flip check.
                self.dyn_object_of = built
                    .gids
                    .iter()
                    .enumerate()
                    .map(|(i, gid)| (*gid, i))
                    .collect();
                self.dyn_group_of = self
                    .dyn_entries
                    .iter()
                    .map(|e| (e.gid, crate::scene::group_of(e)))
                    .collect();
                // HH5: every object's upload base for the in-place pose.
                self.dyn_uploaded = self
                    .dyn_entries
                    .iter()
                    .map(|e| (e.gid, (e.objcell, e.frame)))
                    .collect();
                // Item FLAME1: an owner this list brought back brings its parked emitters
                // (after `dyn_object_of` / `dyn_uploaded` name the new list).
                self.unpark_dynamic_emitters();
            }
            Err(e) => println!("dynamics: {e}"),
        }
        // HH1b: the regime this list was built for.
        self.dyn_indoor = Some(self.indoor);
        self.stages.mark("dyn-upload");
        self.stages.note_change();
    }

    /// HH1c/HH1d/HH5, restated by **item HH13d**: the tick's plan is
    /// [`crate::scene::incremental_plan`] — ONE body, in the lib (the gate and
    /// `hh-probe` call the same one) — over the uploaded list, the held
    /// snapshot, the groups the uploaded objects were built under, the
    /// player's gid and the renderer's slot occupancy. The player and his
    /// attached children are replaced one object like every other survivor;
    /// the whole-list arm is the first tick and the compaction.
    ///
    /// **Item TE1:** `reblocked` (the player's landblock is not the one his
    /// slot was uploaded in) hands the plan his family with NO recorded group,
    /// so each is a changed survivor and is replaced at its fresh cell — the
    /// regroup's own path, `camera.md` §3.13.2's block taken from his cell.
    /// **Item ST7a** — a record lives as long as its object: one the session's directory no
    /// longer holds (deleted, or forgotten at a teardown) goes; one merely out of the snapshot
    /// (out of range, lost) keeps its part array for its return.
    fn retain_dyn_records(&mut self) {
        let known: std::collections::HashSet<u32> =
            self.session.objects().map(|o| o.gid.0).collect();
        self.dyn_records.retain(|g, _| known.contains(g));
        let records = &self.dyn_records;
        self.dyn_holds.retain(|g, _| records.contains_key(g));
    }

    /// **Item MR2 — `world/memory.md` S2.2 (d), `world/objects.md` §3.8.1.** A departed
    /// dynamic's parts survive `leave_visibility` untouched and hold their GfxObj (and,
    /// through them, SURFACE) links until the object is deleted — the 25 s drain or the
    /// server's `ObjectDelete`, both `DeleteObject(gid)`. Its record and hold go at that
    /// delete, not at the next dynamics rebuild (a delete of a lost object changes no
    /// drawn entry, so that rebuild may never come). A gid the directory still holds (a
    /// replacing create's teardown) is left to [`crate::scene::sync_dynamics`].
    pub(crate) fn drop_dyn_record(&mut self, gid: u32) {
        if self.session.object(gid).is_some() {
            return;
        }
        self.dyn_records.remove(&gid);
        self.dyn_holds.remove(&gid);
    }

    fn incremental_plan(&self, snap: &[crate::scene::DynEntry]) -> crate::scene::Plan {
        let me = self.session.player_id().map(|i| i.0).unwrap_or(0);
        let occupancy = self
            .gfx
            .as_ref()
            .map_or((0, 0), |g| g.world.dynamics_occupancy());
        if self.dyn_object_of.is_empty() {
            return crate::scene::Plan::Whole(crate::scene::WholeReason::NoStore);
        }
        // Item CR3: TE1's "reblocked" arm (the family with no recorded group,
        // so each member was REPLACED) is gone — a block change is a cell
        // change of the slots (`rebuild_dynamics_if_due`), not a plan reason.
        crate::scene::incremental_plan(&self.dyn_entries, snap, &self.dyn_group_of, me, occupancy)
    }

    /// Every tracked door's device pose against an uploaded list (a
    /// [`DoorPoseWrite`] each). `only_changed`
    /// skips doors whose key is already on the device (the per-frame path);
    /// a capture passes `false`, because its list is freshly built at rest.
    ///
    /// Item BR1: `object_of` answers a gid's object index in the uploaded list —
    /// the per-frame path passes the incremental tick's own map
    /// (`App::dyn_object_of`, one entry per gid, which `dyn_gids` is rebuilt from),
    /// a capture its fresh list's position. Before BR1 every door and every tracked
    /// motion scanned the whole index table each frame, and that table only grows.
    pub fn door_pose_writes(
        &self,
        object_of: impl Fn(u32) -> Option<usize>,
        records: &mut std::collections::HashMap<u32, crate::scene::DynRecord>,
        only_changed: bool,
    ) -> Vec<DoorPoseWrite> {
        let mut writes = Vec::new();
        for d in self.doors.iter() {
            let key = d.pose_key();
            if only_changed && self.dyn_door_posed.get(&d.id) == Some(&key) {
                continue;
            }
            let Some(object) = object_of(d.id) else {
                continue;
            };
            // Item ST7b — `UpdateParts` on the door's RECORD (`world/objects.md` §3.6): its
            // sequence's frames composed with its frame; the device pose reads the record.
            let Some(rec) = records.get_mut(&d.id) else {
                continue;
            };
            rec.update_parts(d.cell, d.frame, d.parts(), d.scale[0]);
            writes.push((d.id, key, object, rec.transforms()));
        }
        // PL1b (A·R164): the `MOVEMENT` arm's posed objects go through the SAME
        // write — one `(model, rot)` per part, re-uploaded when the pose key
        // moves (`physics/animation.md` §3.10.1: the cycle frame replaces the
        // placement frame, post-multiplied by the object frame). PL1 built the
        // pose and never handed it to the device: `Motion::drawn_transforms`
        // had no production caller, so the forge kept its create heading.
        // PL1d: a tracked MOTION is written EVERY frame — `physics/animation.md`
        // §3.10.1(c): the composition is recomputed absolutely every step and
        // `CPhysicsPart::Draw` draws `pos.frame` each frame; nothing on the
        // device outlives a tick. The `only_changed` skip stays for doors alone.
        // Before this, any writer that put a rest pose on a motion's slots
        // between two key changes stuck until the next whole rebuild — the
        // forge (a one-frame cycle, its key never moving) showed every such
        // writer; the Life Stone (its key moving every frame) never did.
        // **BD-A: in the block the DEVICE holds her slots in.** `Motion::frame`
        // is the wire's `Position` — block-local to the cell she stands in NOW
        // (`App::update_motions_and_bodies` refreshes it every tick) — while
        // her item slots' matrices are block-local to the block she was
        // UPLOADED in (`DrawItem::block`). Handing the live frame straight to
        // the device is the same number only until she crosses a landblock;
        // after that it draws her exactly `k·192` m away, and `cargo xtask
        // bd-probe` measured 192.000 m, held for the whole window until the
        // 250 ms `pose_movers` beat rebased her. `space::frame_in_block` is
        // the one statement every pose writer owes (`camera.md` §3.13.2).
        for m in self.motions.iter() {
            let key = m.pose_key();
            // **Item PH2** — `physics/animation.md` §3.4.4 / §3.10.1: the part
            // frames are written per TICK, where the sequence advanced them; a
            // rendered frame between ticks draws what the device holds. The
            // key moves with every step of a moving sequence and stands for a
            // one-frame cycle — a stale slot cannot outlive a tick (DR4 re-lays
            // the LIVE pose on a rebuild; a re-upload re-lays it whole).
            if only_changed && self.dyn_door_posed.get(&m.id) == Some(&key) {
                continue;
            }
            let Some(object) = object_of(m.id) else {
                continue;
            };
            let pose_block = self.dyn_uploaded.get(&m.id).map_or(m.cell, |&(c, _)| c);
            // Item ST7b — `UpdateParts` on the creature's RECORD, in the block the device
            // holds its slots in; the device pose reads the record.
            let Some(rec) = records.get_mut(&m.id) else {
                continue;
            };
            let frame = ac_render::space::frame_in_block(pose_block, m.cell, &m.frame);
            rec.update_parts(pose_block, frame, m.parts(), m.scale[0]);
            writes.push((m.id, key, object, rec.transforms()));
        }
        writes
    }

    /// The DRAWN door plays the same pose the collision leaf has —
    /// `messages-inbound.md` §3.7.11's `0xF74C On/Off` through `ac_world::seq`
    /// (`Doors::step`, link then cycle) — written to the device per part
    /// (`Door::drawn_transforms` → `WorldGpu::pose_dynamic_parts`) whenever a
    /// door's pose key moves, and once after every dynamics rebuild (the
    /// rebuilt list is baked at rest). Before 2026-09-10 nothing did this: the
    /// leaf you collided with swung and the leaf you saw stayed shut, which is
    /// the reported confusion of a door open in the world but drawn closed
    /// (item B.8).
    pub fn pose_doors(&mut self) {
        if self.dyn_gids.is_empty() {
            return;
        }
        if self.gfx.is_none() {
            return;
        }
        // **Item PO1** — the part frames are written per TICK (`physics/animation.md`
        // §3.10.1, §3.4.4: the sequence advances in the sweep, `physics/frame.md` §3.4), so
        // between two sweeps no door's or motion's pose key can move unless the list was
        // rebuilt or a posed key dropped (`pose_gen`). A rendered frame with neither walks
        // nothing; the pose writes, the children and the registrations stand as the last
        // sweep left them.
        let epoch = (self.sweeps, self.pose_gen);
        if self.pose_walked == Some(epoch) {
            return;
        }
        self.pose_walked = Some(epoch);
        let Some(g) = &self.gfx else { return };
        // Item ST7b: the writes run `UpdateParts` on the records (`world/objects.md` §3.6).
        let mut records = std::mem::take(&mut self.dyn_records);
        let writes = self.door_pose_writes(
            |id| self.dyn_object_of.get(&id).copied(),
            &mut records,
            true,
        );
        self.dyn_records = records;
        // Item PICK2: the pick tests the drawn part inside the world draw (§3.9.3); no pose
        // write walks the pick set (the probe oracles read the RECORD on demand).
        for (id, key, object, parts) in writes {
            if g.world.pose_dynamic_parts(&g.queue, object, &parts) > 0 {
                self.dyn_door_posed.insert(id, key);
                self.stages.note_change();
            }
        }
        self.pose_tracked_children();
        self.follow_registrations();
        // Item DR3: each door's device census, once, the first frame its object
        // index is mapped (its slots are on the device by then).
        let fresh: Vec<u32> = self
            .doors
            .iter()
            .map(|d| d.id)
            .filter(|id| {
                !self.door_census_printed.contains(id) && self.dyn_object_of.contains_key(id)
            })
            .collect();
        for id in fresh {
            self.door_slot_census(id, "first posed frame");
            self.door_census_printed.insert(id);
        }
    }

    /// **Item BD-A — `collision.md` §3.8.1(h) point 6, for EVERY object:**
    /// *"the registration is replaced wholesale on every accepted move, and a
    /// body that steps off a portal stops being drawn by the cell it left in
    /// the same tick"* — and `objects.md` §3.8.2(b) then has the farthest of
    /// those cells draw it.
    ///
    /// The player already had this, per frame, through
    /// [`App::pose_player_body`]. Every other object had it only at the 250 ms
    /// `DYN_REBUILD_MS` beat, through `App::pose_movers` — so for up to a
    /// quarter second after any accepted move a stranger, her wielded child and
    /// her emitters were still drawn from the cells she had LEFT. Measured
    /// (`cargo xtask bd-probe`, reading 2): her live cell `0xA9B40021`, her
    /// draws consulted under `0xA9B30028`. That is the boundary audit's B1/C4
    /// class, and this is its one answer: the same re-file the mover beat does,
    /// on the beat the move arrives.
    ///
    /// Cheap by construction. The scan is one comparison per resident dynamic
    /// against the session's directory; only an object whose Position actually
    /// changed pays for a registration walk; and
    /// `StaticsRenderer::set_object_cells` returns before it touches a draw
    /// list when the cell list is unchanged, which is the common case even for
    /// a body that moved (item C1c's rule: key the work on a FRAME change,
    /// never on a physics step).
    ///
    /// An object whose GROUP changed (a room to the outdoors, a room to another
    /// room) is deliberately left alone: its light selection is its cell's
    /// (`lighting.md` §3.6.1), so it is a remove + add for the rebuild arm, not
    /// a re-file.
    fn follow_registrations(&mut self) {
        if self.dyn_entries.is_empty() || self.gfx.is_none() {
            return;
        }
        let me = self.session.player_id().map(|i| i.0).unwrap_or(0);
        // The live Position of every resident dynamic, from the one directory
        // the sweep and the wire both write (`App::update_motions_and_bodies`).
        let mut live: std::collections::HashMap<u32, (u32, ac_dat::setup::Frame)> = self
            .session
            .objects()
            .filter_map(|o| {
                let p = o.position?;
                (p.objcell_id != 0).then_some((
                    o.gid.0,
                    (
                        p.objcell_id,
                        ac_dat::setup::Frame {
                            origin: p.origin,
                            quat: p.quat,
                        },
                    ),
                ))
            })
            .collect();
        // Item CO2 — `movement.md` §3.11: a tracked creature's body WALKS toward
        // the wire's position (a node) and blips only past
        // `GetAutonomyBlipDistance` (100 m outdoors), so her accepted move is
        // her own sim's, and THAT is what the registration follows
        // (`collision.md` §3.8.1(h) point 6 — the physics object's move). With
        // DG3b's 1.0 m stand-in the wire and the body were never a metre apart;
        // at 100 m they can be a block apart while she walks a seam.
        for (gid, entry) in live.iter_mut() {
            if let Some(p) = self.motions.position(*gid) {
                let q = p.frame.quat();
                *entry = (
                    p.objcell.raw(),
                    ac_dat::setup::Frame {
                        origin: p.frame.origin.to_array(),
                        quat: [q.w, q.x, q.y, q.z],
                    },
                );
            }
        }
        // Who moved? The player and his children ride `pose_player_body`'s own
        // registration write; everyone else is this pass's.
        let moved: Vec<u32> = self
            .dyn_entries
            .iter()
            .filter(|e| e.gid != me && !e.attach.is_some_and(|a| a.parent == me))
            .filter(|e| self.dyn_object_of.contains_key(&e.gid))
            .filter_map(|e| {
                let &(cell, frame) = live.get(&e.gid)?;
                let group_kept = if is_outdoor_cell(cell) {
                    crate::scene::group_of(e) == 0
                } else {
                    crate::scene::group_of(e) == cell
                };
                (group_kept && (cell != e.objcell || frame != e.frame)).then_some(e.gid)
            })
            .collect();
        if moved.is_empty() {
            return;
        }
        // Their fresh entries — and their children's, whose own `frame` is the
        // parent's placeholder (`animation.md` §3.14) — registered together, so
        // `register_dynamics` can give each child its parent's cells.
        let mut fresh: Vec<crate::scene::DynEntry> = self
            .dyn_entries
            .iter()
            .filter(|e| {
                moved.contains(&e.gid) || e.attach.is_some_and(|a| moved.contains(&a.parent))
            })
            .cloned()
            .collect();
        for e in fresh.iter_mut() {
            let key = e.attach.map_or(e.gid, |a| a.parent);
            if let Some(&(cell, frame)) = live.get(&key) {
                e.objcell = cell;
                e.frame = frame;
            }
        }
        {
            // The moved bodies only: their inputs changed, so each registers again; the
            // generation the rest were checked under stays the full re-plan's.
            let lands = &self.land;
            let gen = self.dyn_reg_memo.residency_gen();
            let resident = |c: u32| lands.resident(c);
            crate::scene::register_dynamics_held(
                &mut self.dats,
                &lands.land,
                &mut fresh,
                Some((&mut self.dyn_reg_memo, gen, &resident)),
            );
        }
        crate::scene::null_cells(&mut fresh, &self.scene.lscape);
        let Some(g) = &mut self.gfx else { return };
        for e in &fresh {
            let Some(&object) = self.dyn_object_of.get(&e.gid) else {
                continue;
            };
            if g.world.set_dynamic_cells(object, &e.cells) > 0 {
                self.stages.note_change();
            }
        }
        // Item MS2 — `world/objects.md` §3.6 / S6: `set_frame` reaches
        // `CPartArray::SetFrame`, so a body's PARTS are composed from its frame on the
        // frame it moves (`collision.md` §3.14.6 item 10: a missile is a normal object,
        // drawn for its whole life). A tracked motion's parts are `door_pose_writes`'
        // every frame, and a child's are its parent's (`pose_tracked_children`); every
        // OTHER moved body — a missile, a falling item — is posed here through the one
        // mover writer, `pose_movers`. Before this its frame was stored below and the
        // 250 ms beat then saw no change, so the body was drawn frozen where it was
        // uploaded.
        let movers: Vec<(u32, u32, ac_dat::setup::Frame, Vec<u32>)> = fresh
            .iter()
            .filter(|e| moved.contains(&e.gid) && e.attach.is_none())
            .filter(|e| self.motions.get(e.gid).is_none())
            .map(|e| (e.gid, e.objcell, e.frame, e.cells.clone()))
            .collect();
        // Keep the resident store current, so the next rebuild sees the move
        // already applied and neither re-does it nor mistakes it for a change
        // that needs a list rebuild.
        for e in fresh {
            if let Some(cur) = self.dyn_entries.iter_mut().find(|c| c.gid == e.gid) {
                cur.objcell = e.objcell;
                cur.frame = e.frame;
                cur.cells = e.cells;
            }
        }
        if !movers.is_empty() && !self.pose_movers(&movers).is_empty() {
            self.stages.note_change();
        }
    }

    /// **Item BD-A — `animation.md` §3.14 `UpdateChild`, for a STRANGER's
    /// family, on the beat her body is posed.**
    ///
    /// The loop above writes every tracked creature's own parts every frame
    /// (`door_pose_writes`' motion arm, §3.10.1(c)). Her CHILDREN were not
    /// written here at all: a wielded item's pose was composed only by
    /// `App::pose_movers`, at the 250 ms `DYN_REBUILD_MS` beat, and off her
    /// REST parts rather than her posed ones (`client/docs/BACKLOG.md`, item
    /// C4). So her weapon trailed her hand by up to a quarter second of travel
    /// — at the sidecars' `run_rate 2.70` about two thirds of a metre, which is
    /// the "weapon hanging a metre beside her" sighted
    /// (`acre-1789676777293`).
    ///
    /// §3.14 is not the player's rule, so this is the player's own recipe
    /// (`App::pose_player_body`'s child loop) with the parent's posed parts
    /// coming from her `Motion` instead of his `PlayerPose`: the child's frame
    /// off the parent's POSED part and the holding frame, then its own pose off
    /// its placement key, written one call after the parent's parts.
    fn pose_tracked_children(&mut self) {
        let me = self.session.player_id().map(|i| i.0).unwrap_or(0);
        // Every tracked creature that HAS a child on the device, gathered
        // before the device and the DAT are borrowed.
        struct Kid {
            gid: u32,
            object: usize,
            setup: u32,
            placement: u32,
            scale: f32,
            location_id: u32,
        }
        let parents: Vec<(u32, u32, ac_dat::setup::Frame, Vec<Kid>)> = self
            .motions
            .iter()
            .filter(|m| m.id != me)
            .filter_map(|m| {
                let kids: Vec<Kid> = self
                    .dyn_entries
                    .iter()
                    .filter_map(|e| {
                        let a = e.attach.filter(|a| a.parent == m.id)?;
                        Some(Kid {
                            gid: e.gid,
                            object: *self.dyn_object_of.get(&e.gid)?,
                            setup: e.setup,
                            placement: a.placement_id,
                            scale: e.scale,
                            location_id: a.location_id,
                        })
                    })
                    .collect();
                if kids.is_empty() {
                    return None;
                }
                // BD-A's rebase: her parts are written in the block the device
                // holds her slots in, so her children compose there too.
                let pose_block = self.dyn_uploaded.get(&m.id).map_or(m.cell, |&(c, _)| c);
                let frame = ac_render::space::frame_in_block(pose_block, m.cell, &m.frame);
                Some((m.id, m.setup, frame, kids))
            })
            .collect();
        if parents.is_empty() {
            return;
        }
        for (gid, setup, frame, kids) in parents {
            let Some(m) = self.motions.get(gid) else {
                continue;
            };
            // §3.10.1(c): her parts composed absolutely with that frame — `UpdateParts`
            // on her RECORD (item ST7b), the same composition the device write uses; her
            // children read her posed parts off it (§3.14).
            let pose_block = self.dyn_uploaded.get(&gid).map_or(m.cell, |&(c, _)| c);
            let (locals, mscale) = (m.parts().to_vec(), m.scale[0]);
            let Some(prec) = self.dyn_records.get_mut(&gid) else {
                continue;
            };
            prec.update_parts(pose_block, frame, &locals, mscale);
            let posed: Vec<ac_dat::setup::Frame> = prec.part_frames().collect();
            // Item HH13c: the parent's Setup through the SETUP `DBOCache`.
            let Some(parent_setup) = self.dats.setup(ac_types::DataId::new(setup)) else {
                continue;
            };
            for k in kids {
                let Some(loc) = parent_setup
                    .holding_locations
                    .iter()
                    .find(|l| l.key == k.location_id)
                else {
                    continue;
                };
                // Item ST7b: the child's placement-key parts off the ONE SETUP store.
                let Some(rest) =
                    crate::scene::placement_locals(&mut self.dats, k.setup, k.placement)
                else {
                    continue;
                };
                // Item D1: the ONE child body every wielder's loop runs — the player's
                // loop composes its children the same way; item ST7b: into the child's
                // RECORD (`UpdateParts` off the parent's posed part, §3.14).
                let cf = crate::playerpose::child_pose(&frame, &posed, loc, &rest, k.scale).0;
                let Some(crec) = self.dyn_records.get_mut(&k.gid) else {
                    continue;
                };
                crec.update_parts(pose_block, cf, &rest, k.scale);
                let cp = crec.transforms();
                let Some(g) = &self.gfx else { return };
                if g.world
                    .pose_dynamic_exact(&g.queue, k.object, &cp, cf.origin)
                    > 0
                {
                    // **Item D1 / ST7b:** the pair the device was just written with is the
                    // child's RECORD, where `App::owner_pose` reads it (`particles.md` §3.5:
                    // a mote's `start_frame` is the emitting part's LIVE pose, §3.14's
                    // composition).
                    self.stages.note_change();
                }
            }
        }
    }

    /// The (1) measurement, printed once per door: which cell the door is
    /// FILED in (the create's `objcell_id` — `KnownObject`'s and the
    /// `Door`'s are the same word), whether that cell is outdoor or interior,
    /// which list the current frame walks (the indoor frame's cells, or the
    /// landscape), and whether the dynamics snapshot admitted it.
    pub fn print_door_filing(&mut self) {
        let indoor = self.scene.indoor.as_ref();
        let ids: Vec<u32> = self
            .doors
            .iter()
            .map(|d| d.id)
            .filter(|id| !self.door_filing_printed.contains(id))
            .collect();
        for id in ids {
            let Some(d) = self.doors.get(id) else {
                continue;
            };
            let known = self
                .session
                .objects()
                .find(|o| o.gid.0 == id)
                .and_then(|o| o.position.map(|p| p.objcell_id));
            let admitted = self.dyn_entries.iter().any(|e| e.gid == id);
            println!(
                "door {id:#010x}: filed in cell {:#010x} ({}); KnownObject position cell {}; \
                 frame is {} walking {} cell(s); in the dynamics list: {}{}",
                d.cell,
                if is_outdoor_cell(d.cell) {
                    "OUTDOOR — the landscape pass's, §4.3 (i)"
                } else {
                    "interior — that cell's object pass, §3.11"
                },
                match known {
                    Some(c) => format!("{c:#010x}"),
                    None => "none".to_string(),
                },
                if indoor.is_some() {
                    "INDOOR"
                } else {
                    "outdoor"
                },
                indoor.map_or(0, |f| f.cells.len()),
                admitted,
                if admitted && indoor.is_some() && is_outdoor_cell(d.cell) {
                    " (landscape group: drawn through the outside region only)"
                } else {
                    ""
                }
            );
            self.door_filing_printed.insert(id);
        }
    }

    /// **Item DR3 — one door, one drawn leaf: the device census.** For the door
    /// `id`: every object index the uploaded list gives its gid, the index
    /// `dyn_object_of` holds, and every device slot of those objects (part,
    /// dead / hidden / nodraw, the part's +Y as drawn); then every OTHER live
    /// part-0 slot whose origin stands within 1 m of this door's own, named by its
    /// gid — a second leaf drawn at the door's spot; then each other door filed in
    /// the same cell, its position and its part-0 slot.
    pub fn door_slot_census(&self, id: u32, why: &str) {
        let Some(d) = self.doors.get(id) else {
            return;
        };
        let objects: Vec<usize> = self
            .dyn_gids
            .iter()
            .enumerate()
            .filter(|(_, g)| **g == id)
            .map(|(i, _)| i)
            .collect();
        let mapped = self.dyn_object_of.get(&id).copied();
        let slots = self
            .gfx
            .as_ref()
            .and_then(|g| g.world.dynamics.as_ref())
            .map(|d| d.debug_slots())
            .unwrap_or_default();
        let fwd = |s: &ac_render::statics::SlotDebug| {
            let v = s.model.transform_vector3(glam::Vec3::Y).normalize();
            format!("[{:.2} {:.2} {:.2}]", v.x, v.y, v.z)
        };
        let at = |s: &ac_render::statics::SlotDebug| s.model.transform_point3(glam::Vec3::ZERO);
        let mine: Vec<String> = slots
            .iter()
            .filter(|s| objects.contains(&s.object))
            .map(|s| {
                format!(
                    "obj {} part {} slot {} dead {} hidden {} nodraw {} +Y {}",
                    s.object,
                    s.part,
                    s.slot,
                    s.dead,
                    s.hidden,
                    s.nodraw,
                    fwd(s)
                )
            })
            .collect();
        println!(
            "door-census {id:#010x} ({why}): command {:#010x}, list objects {:?}, dyn_object_of {:?}, {} slot(s): {}",
            d.command,
            objects,
            mapped,
            mine.len(),
            mine.join("; ")
        );
        let own: Vec<glam::Vec3> = slots
            .iter()
            .filter(|s| objects.contains(&s.object) && s.part == 0 && !s.dead)
            .map(at)
            .collect();
        for s in slots
            .iter()
            .filter(|s| s.part == 0 && !s.dead && !objects.contains(&s.object))
        {
            let p = at(s);
            if own.iter().any(|o| o.distance(p) < 1.0) {
                println!(
                    "door-census {id:#010x}: ANOTHER part-0 slot at the door's spot — obj {} gid {:#010x} slot {} gfx {:#010x} at [{:.3} {:.3} {:.3}] hidden {} nodraw {} +Y {}",
                    s.object,
                    self.dyn_gids.get(s.object).copied().unwrap_or(0),
                    s.slot,
                    s.gfx.raw(),
                    p.x,
                    p.y,
                    p.z,
                    s.hidden,
                    s.nodraw,
                    fwd(s)
                );
            }
        }
        for o in self.doors.iter().filter(|o| o.id != id && o.cell == d.cell) {
            let objs: Vec<usize> = self
                .dyn_gids
                .iter()
                .enumerate()
                .filter(|(_, g)| **g == o.id)
                .map(|(i, _)| i)
                .collect();
            let part0: Vec<String> = slots
                .iter()
                .filter(|s| objs.contains(&s.object) && s.part == 0)
                .map(|s| {
                    let p = at(s);
                    format!(
                        "obj {} dead {} at [{:.3} {:.3} {:.3}] +Y {}",
                        s.object,
                        s.dead,
                        p.x,
                        p.y,
                        p.z,
                        fwd(s)
                    )
                })
                .collect();
            println!(
                "door-census {id:#010x}: same-cell door {:#010x} at [{:.3} {:.3} {:.3}] command {:#010x}, part-0: {}",
                o.id,
                o.frame.origin[0],
                o.frame.origin[1],
                o.frame.origin[2],
                o.command,
                part0.join("; ")
            );
        }
        // A STATIC drawing one of this door's own GfxObjs — the landscape list or
        // the cells' — is a second leaf no door pose ever reaches.
        let gfx: Vec<u32> = slots
            .iter()
            .filter(|s| objects.contains(&s.object))
            .map(|s| s.gfx.raw())
            .collect();
        if let Some(g) = self.gfx.as_ref() {
            let lists = [
                ("landscape statics", Some(&g.world.statics)),
                ("cell statics", g.world.cells.as_ref()),
            ];
            for (name, list) in lists {
                let Some(list) = list else { continue };
                for s in list
                    .debug_slots()
                    .iter()
                    .filter(|s| !s.dead && gfx.contains(&s.gfx.raw()))
                {
                    let p = at(s);
                    println!(
                        "door-census {id:#010x}: {name} slot {} obj {} part {} draws the door's gfx {:#010x} at [{:.3} {:.3} {:.3}] +Y {} hidden {}",
                        s.slot,
                        s.object,
                        s.part,
                        s.gfx.raw(),
                        p.x,
                        p.y,
                        p.z,
                        fwd(s),
                        s.hidden
                    );
                }
            }
        }
        // Item DOOR6: the registration the draw filed — the interior cells and the land
        // cells (`collision.md` §3.8.1 "(d′) consequence"), the land ones into the land
        // cells' object lists whatever the group.
        let reg = mapped.and_then(|o| {
            self.gfx
                .as_ref()
                .and_then(|g| g.world.dynamics.as_ref())
                .and_then(|d| d.filed_registration(o))
        });
        let hex = |v: &[u32]| {
            v.iter()
                .map(|c| format!("{c:#010x}"))
                .collect::<Vec<_>>()
                .join(" ")
        };
        let reg = match reg {
            Some((tag, cells, land)) => {
                let interior: Vec<u32> = cells
                    .iter()
                    .copied()
                    .filter(|c| !land.contains(c))
                    .collect();
                format!(
                    "group {tag:#010x}, interior [{}], land [{}]",
                    hex(&interior),
                    hex(&land)
                )
            }
            None => "not filed".to_string(),
        };
        println!(
            "door-census {id:#010x}: door at [{:.3} {:.3} {:.3}] in {:#010x}; registered: {reg}",
            d.frame.origin[0], d.frame.origin[1], d.frame.origin[2], d.cell
        );
    }

    /// `physics/animation.md` §3.11: the object position is committed by the
    /// sweep (≤ 30 Hz) and the draw reads `draw_pos` — a copy of it — every
    /// frame. For the player's own body that copy is this: the sim's frame this
    /// tick, written over the uploaded one as a rigid delta, only when it
    /// moved. Nothing is re-instantiated; the 250 ms dynamics rebuild is no
    /// longer what moves the body.
    /// **HH5 — `physics/animation.md` §3.10/§3.11/§3.14 for every mover:** put
    /// each object's uploaded parts where its fresh frame says, in place, and
    /// replace its registration (`collision.md` §3.8.1(h)) — exactly what
    /// [`App::pose_player_body`] does for the body. The delta is the rigid
    /// move from the UPLOADED frame (`dyn_uploaded`) to the fresh one, the
    /// fresh origin taken into the uploaded block by one `get_block_offset`
    /// (`camera.md` §3.13.2), so the list is never rebased. A child of a mover
    /// (its snapshot frame is the parent's, `register_dynamics` gives it the
    /// parent's cells) arrives as its own mover with the same delta — §3.14's
    /// `UpdateChild`. The pick set's parts for the object are rebuilt from the
    /// fresh frame (`render/pipeline.md` §3.9.3: the pick reads what is drawn).
    /// Returns the gids the device posed; one it does not hold is left for the
    /// tick's rebuild arm.
    fn pose_movers(&mut self, movers: &[(u32, u32, ac_dat::setup::Frame, Vec<u32>)]) -> Vec<u32> {
        let mut posed = Vec::new();
        if self.gfx.is_none() {
            return posed;
        }
        // The movers' fresh entries, each taken into the block its parts were
        // UPLOADED in (one `get_block_offset`, `camera.md` §3.13.2) — then
        // instantiated exactly as the builder did, so every part's frame is
        // the builder's composition (`combine(placement, part)`) and not a
        // delta's float residue. A child arrives beside its parent (its frame
        // is composed off the parent's posed part, §3.14).
        let fresh_in_upload_block: Vec<crate::scene::DynEntry> = self
            .dyn_entries
            .iter()
            .filter(|e| movers.iter().any(|m| m.0 == e.gid))
            .cloned()
            .filter_map(|mut e| {
                let (_, oc, f, c) = movers.iter().find(|m| m.0 == e.gid)?;
                let &(ucell, _) = self.dyn_uploaded.get(&e.gid)?;
                // BD-A: the one rebase statement (`camera.md` §3.13.2).
                e.frame = ac_render::space::frame_in_block(ucell, *oc, f);
                e.objcell = ucell;
                e.cells = c.clone();
                Some(e)
            })
            .collect();
        // Item ST7a — `UpdateParts` on each mover's record, at its new frame expressed in
        // the block its slots were uploaded in: the device write reads the record's parts.
        let gids = crate::scene::sync_dynamics(
            &mut self.dats,
            &mut self.dyn_records,
            &fresh_in_upload_block,
            |_| true,
        );
        let Some(g) = &mut self.gfx else {
            return posed;
        };
        let queue = g.queue.clone();
        for gid in gids.iter().copied() {
            let Some(&object) = self.dyn_object_of.get(&gid) else {
                continue;
            };
            let Some((_, _, _, cells)) = movers.iter().find(|m| m.0 == gid) else {
                continue;
            };
            // Item ST7b: the device rest write reads the mover's RECORD.
            let Some(rec) = self.dyn_records.get_mut(&gid) else {
                continue;
            };
            let parts = rec.transforms();
            if g.world
                .pose_dynamic_exact(&queue, object, &parts, rec.frame().origin)
                == 0
            {
                continue;
            }
            // PL1c: `pose_dynamic_exact` wrote the REST pose (the placement key)
            // over a mover; a tracked MOTION's parts are its animation's frame
            // (`animation.md` §3.10: `get_part_frame(floor(frame_number))`,
            // recomputed absolutely every step), composed with the same rebased
            // frame — written here, and its posed key refreshed so `pose_doors`
            // does not skip it. Before this, an object whose registration
            // grew as the viewer approached (a mover by `cells` alone) fell back
            // to its create heading: the forge "spun" as the viewer closed in. A
            // mover DOOR drops its key and takes `pose_doors`' write next.
            if let Some(m) = self.motions.get(gid) {
                // Item ST7b — `UpdateParts` on the record with her sequence's frames at
                // the same (rebased) frame; the device reads the record.
                let (cell, frame) = (rec.cell(), rec.frame());
                rec.update_parts(cell, frame, m.parts(), m.scale[0]);
                let mp = rec.transforms();
                if g.world.pose_dynamic_parts(&queue, object, &mp) > 0 {
                    self.dyn_door_posed.insert(gid, m.pose_key());
                }
            } else if self.doors.get(gid).is_some() {
                self.dyn_door_posed.remove(&gid);
                self.pose_gen += 1;
            }
            if self.selected.as_ref().is_some_and(|(g, _)| *g == gid) {
                // Item PK1: what made it a mover — the held entry against the fresh
                // one, field by field — so a corpse re-posed every beat says whether
                // it moved (a settle) or was re-written unchanged.
                let held = self.dyn_entries.iter().find(|e| e.gid == gid);
                let fresh = movers.iter().find(|m| m.0 == gid);
                let why = match (held, fresh) {
                    (Some(h), Some((_, oc, f, c))) => format!(
                        "d_origin [{:.4}, {:.4}, {:.4}] quat_eq {} objcell {:#010x}->{oc:#010x} cells {}->{} ({})",
                        f.origin[0] - h.frame.origin[0],
                        f.origin[1] - h.frame.origin[1],
                        f.origin[2] - h.frame.origin[2],
                        f.quat == h.frame.quat,
                        h.objcell,
                        h.cells.len(),
                        c.len(),
                        if h.cells == *c { "same" } else { "changed" },
                    ),
                    _ => "no held entry".to_string(),
                };
                println!(
                    "dyn: mover rest write on the selected object {:#010x} (object {object}, cells {:?}); motion re-written: {}; {why}",
                    gid,
                    cells.len(),
                    self.motions.get(gid).is_some()
                );
            }
            // DR1: every mover re-files, outdoor lists included — HH5's
            // per-object re-file, no whole-list rebuild.
            g.world.set_dynamic_cells(object, cells);
            posed.push(gid);
        }
        // The pick parts of the posed objects, from the fresh frames.
        if !posed.is_empty() {
            let fresh: Vec<crate::scene::DynEntry> = self
                .dyn_entries
                .iter()
                .filter(|e| posed.contains(&e.gid))
                .cloned()
                .map(|mut e| {
                    if let Some((_, oc, f, c)) = movers.iter().find(|m| m.0 == e.gid) {
                        e.objcell = *oc;
                        e.frame = *f;
                        e.cells = c.clone();
                    }
                    e
                })
                .collect();
            // Item ST7a: the records again, at the movers' true frames (`UpdateParts`), posed
            // by their animation — what the pick reads and what the record now holds.
            let gids =
                crate::scene::sync_dynamics(&mut self.dats, &mut self.dyn_records, &fresh, |_| {
                    true
                });
            // Item PK1: the pick reads the DRAWN pose (§3.9.3) — the animation's parts,
            // exactly as the add path and the whole rebuild apply them (§3.10), never
            // the placement key's rest pose.
            crate::scene::apply_animation_pose_to(&mut self.dyn_records, &gids, |gid| {
                self.doors
                    .get(gid)
                    .and_then(crate::doors::Door::animation_parts)
                    .or_else(|| {
                        self.motions
                            .get(gid)
                            .and_then(crate::motions::Motion::animation_parts)
                    })
            });
            self.pick_set.retain(|p| !posed.contains(&p.gid));
            self.pick_set.extend(build_pick_set(
                &mut self.dats,
                &crate::scene::record_views(&self.dyn_records, &gids),
            ));
        }
        posed
    }

    /// PL1d: one line whenever the SELECTED object's slots are (re)uploaded —
    /// so a sidecar taken afterwards can be read against the writer that ran.
    fn trace_selected_dyn(&self, gid: u32, what: &str) {
        if self.selected.as_ref().is_some_and(|(g, _)| *g == gid) {
            println!(
                "dyn: {what}: {gid:#010x} (object {:?}, motion tracked {})",
                self.dyn_object_of.get(&gid),
                self.motions.get(gid).is_some()
            );
        }
    }

    pub fn pose_player_body(&mut self) {
        // Item LF4 — no body before the player's create: nothing to pose.

        if self.driver.is_none() {
            return;
        }
        let Some((object, uploaded_cell, uploaded)) = self.dyn_player else {
            return;
        };
        let me = self.session.player_id().map(|i| i.0).unwrap_or(0);
        self.attach_player_pose(me);
        let p = self.player_position();
        let q = p.frame.quat();
        // The body's frame this tick, expressed in the block the item was
        // UPLOADED in: one block delta, then the block-local origin
        // (`camera.md` §3.13.2) — so a body that crossed a block since the
        // upload moves by the delta and the item's block stays what the device
        // holds, no rebase of the list.
        // BD-A: the one rebase statement (`camera.md` §3.13.2).
        let now = ac_render::space::frame_in_block(
            uploaded_cell,
            p.objcell.raw(),
            &ac_dat::setup::Frame {
                origin: p.frame.origin.to_array(),
                quat: [q.w, q.x, q.y, q.z],
            },
        );
        // Item C1, `animation.md` §3.10: the pose is `get_curr_animframe`'s —
        // the sequence the physics step just clocked selects the frame, and
        // `CPartArray::UpdateParts` writes it into the object-local parts.
        let current = self
            .driver
            .as_mut()
            .expect(BODY)
            .sim
            .obj
            .motion_interp
            .as_ref()
            .and_then(|mi| mi.current());
        if let Some((_, pp)) = self.player_pose.as_mut() {
            pp.pose(current);
        }
        let key = (
            now,
            self.player_pose.as_ref().and_then(|(_, pp)| pp.posed()),
        );
        if self.dyn_player_posed == Some(key) {
            return;
        }
        // §3.14's children: each one's holding location on the PLAYER's Setup,
        // its own Setup and placement key, and its device slot — gathered
        // before the device is borrowed.
        struct Child {
            gid: u32,
            object: usize,
            setup: u32,
            placement: u32,
            scale: f32,
            loc: Option<ac_dat::setup::Location>,
        }
        let children: Vec<Child> = self
            .dyn_entries
            .iter()
            .filter_map(|e| {
                let a = e.attach.filter(|a| a.parent == me)?;
                let object = *self.dyn_object_of.get(&e.gid)?;
                let loc = self
                    .player_setup
                    .as_ref()
                    .and_then(|s| s.holding_locations.iter().find(|l| l.key == a.location_id))
                    .cloned();
                Some(Child {
                    gid: e.gid,
                    object,
                    setup: e.setup,
                    placement: a.placement_id,
                    scale: e.scale,
                    loc,
                })
            })
            .collect();
        let body_scale = self
            .dyn_entries
            .iter()
            .find(|e| e.gid == me)
            .map_or(1.0, |e| e.scale);
        let Some(g) = &self.gfx else { return };
        let wrote = match self.player_pose.as_mut() {
            Some((_, pp)) => {
                // The animated body: every part composed ABSOLUTELY with the
                // body's frame this tick (§3.10.1(c)), written as one pose —
                // the mover's writer (`pose_dynamic_exact`), never a delta.
                // Item ST7b — `UpdateParts` on his RECORD; the device and the pick read it.
                let Some(me_rec) = self.dyn_records.get_mut(&me) else {
                    return;
                };
                me_rec.update_parts(uploaded_cell, now, pp.parts(), body_scale);
                let world: Vec<ac_dat::setup::Frame> = me_rec.part_frames().collect();
                let parts = me_rec.transforms();
                let n = g
                    .world
                    .pose_dynamic_exact(&g.queue, object, &parts, now.origin);
                if n == 0 {
                    false
                } else {
                    // §3.14 `UpdateChild`: a child's frame off the parent's
                    // POSED part and the holding frame, then its own pose off
                    // its placement key — re-posed on every parent frame write,
                    // one call after the parent's own parts.
                    for c in &children {
                        let Some(loc) = &c.loc else {
                            continue;
                        };
                        // Item ST7b: the child's placement-key parts off the ONE SETUP store.
                        let Some(rest) =
                            crate::scene::placement_locals(&mut self.dats, c.setup, c.placement)
                        else {
                            continue;
                        };
                        // Item D1: the ONE child body every wielder's loop runs; item ST7b:
                        // into the child's RECORD (`UpdateParts` off his posed part, §3.14).
                        let cf = crate::playerpose::child_pose(&now, &world, loc, &rest, c.scale).0;
                        let Some(crec) = self.dyn_records.get_mut(&c.gid) else {
                            continue;
                        };
                        crec.update_parts(uploaded_cell, cf, &rest, c.scale);
                        let cp = crec.transforms();
                        // Item PICK2: the pick reads the drawn part inside the world draw
                        // (§3.9.3); no pose write walks the pick set.
                        let _ = g
                            .world
                            .pose_dynamic_exact(&g.queue, c.object, &cp, cf.origin);
                    }
                    true
                }
            }
            None => {
                // No table (or not yet attached): the rigid move of the
                // uploaded rest pose, `animation.md` §3.11's per-sweep
                // `draw_pos` copy, and the same delta on every child slot.
                let delta = ac_render::convert::model_to_world_ac(&now, [1.0; 3])
                    * ac_render::convert::model_to_world_ac(&uploaded, [1.0; 3]).inverse();
                if g.world.pose_dynamic(&g.queue, object, delta) == 0 {
                    false
                } else {
                    for &child in &self.dyn_player_children {
                        g.world.pose_dynamic(&g.queue, child, delta);
                    }
                    // §3.9.3 (C1c): the pick parts take the same rigid move as
                    // the drawn parts — the uploaded rest frames carried by it.
                    let family: Vec<u32> = std::iter::once(me)
                        .chain(children.iter().map(|c| c.gid))
                        .collect();
                    // Item ST7b: the rigid move is written into each RECORD of the family
                    // (from the frame it was last composed at); item PICK2: the probe oracles
                    // read it there on demand.
                    for gid in family {
                        if let Some(rec) = self.dyn_records.get_mut(&gid) {
                            let from = if rec.cell() == uploaded_cell {
                                rec.frame()
                            } else {
                                uploaded
                            };
                            rec.move_rigid(&from, uploaded_cell, now);
                        }
                    }
                    true
                }
            }
        };
        if !wrote {
            return;
        }
        // `collision.md` §3.8.1(h) point 6: the registration is replaced
        // wholesale on every accepted MOVE — the sorting sphere's closure from
        // the body's CURRENT cell, and every cell in it draws the body
        // (`portals.md` §5.6.2 (e)). A pose write at a standstill (the idle
        // cycle re-keys it every physics step) is not a move: the closure walk
        // (`dynamic_cells`' outside cells, building transit and portal closure)
        // runs only when the frame changed (item C1c — it was running 30 times
        // a second while standing).
        if self.dyn_player_frame != Some(now) {
            let cells = self.player_setup.as_ref().map(|setup| {
                crate::scene::live_cells(
                    &self.scene.lscape,
                    crate::scene::body_cells(&self.land.land, setup, &p),
                )
            });
            if let Some(cells) = cells {
                // `animation.md` §3.14: the children's shadow parts go into the
                // parent's CELLARRAY — the same live registration, every move.
                // The family's emitter objects are NOT here (item SC1):
                // `particles.md` §3.3 gives each ONE shadow, in the owner's cell,
                // and `refile_particle_objects` keeps that the live cell.
                let family = self.player_family_objects();
                // Item AP3: the same registration, kept for the pick's drawn test
                // (`render/pipeline.md` §3.9.3) — written at this event only.
                self.dyn_player_registration = (
                    std::iter::once(me)
                        .chain(children.iter().map(|c| c.gid))
                        .collect(),
                    cells.clone(),
                );
                if let Some(g) = &mut self.gfx {
                    g.world.set_player_cells(object, &cells);
                    g.world.set_player_children(&family);
                    // **BD-A: and the player RE-FILES, like every other object.**
                    // `set_player_cells` above is a DRAW-TIME override — the
                    // per-cell passes ask `live_holds` instead of reading the
                    // index — so the player was the one
                    // object whose registration was not state the renderer
                    // holds. `collision.md` §3.8.1(h) point 6 does not make him
                    // special; only §3.8.2(c)'s draw STAMP does, and that is
                    // `item_player`, not this. Re-filing him here puts his
                    // family on the same answer as everyone else and makes
                    // `StaticsRenderer::consulted_cells` true of him too, which
                    // is what `parity live-registration` checks.
                    //
                    // Every cell that holds him finds his draws in its own
                    // list, so `live_holds` agrees with the index; item RW1
                    // removed the family's draw-time walk (`family_unfiled`),
                    // which this re-filing left empty by construction.
                    g.world.set_dynamic_cells(object, &cells);
                    for o in family {
                        g.world.set_dynamic_cells(o, &cells);
                    }
                }
            }
            self.dyn_player_frame = Some(now);
        }
        self.dyn_player_posed = Some(key);
        self.stages.note_change();
        self.note_drawn_body(now.origin);
    }

    /// Item C1: attach the player's motion table path — the `MTABLE` his create's
    /// `PhysicsDesc` carried (`animation.md` §3.2), every `ANIM` it names, his Setup's
    /// placement pose as the seed — and hand the queue + clock to the physics object,
    /// which issues the current interpreted state into it at once. **Item WE1:** called at
    /// his create (`build_player_body`, `remote-objects.md` §3.1 step 3's `SetMotionTableID`),
    /// before the create's movement; the first drawn body's call (`pose_player_body`) finds it
    /// attached and returns.
    fn attach_player_pose(&mut self, me: u32) {
        if self.player_pose.as_ref().is_some_and(|(g, _)| *g == me)
            || self.player_pose_refused == Some(me)
        {
            return;
        }
        if self.player_setup.is_none() {
            return;
        }
        let mtable = self
            .session
            .objects()
            .find(|o| o.gid.0 == me)
            .and_then(|o| o.mtable_id)
            .filter(|d| *d != 0);
        let Some(mtable) = mtable else {
            println!(
                "player pose: {me:#010x} — the create carries no MTABLE; the body keeps its placement pose (animation.md §3.2)"
            );
            self.player_pose_refused = Some(me);
            return;
        };
        self.attach_player_table(me, mtable);
    }

    /// `CPhysicsObj::SetMotionTableID` on the player's own object (`physics/animation.md`
    /// §3.15.6 / the create's §3.15.8 item 2: the old `MovementManager` dropped, a new one made
    /// and entered at the table's default state) — the barber's Empyrean arm (`ui/barber.md`
    /// §5.1 step 4, item BARBER1). His records and queue are re-made from `mtable`.
    pub fn set_player_motion_table(&mut self, me: u32, mtable: u32) {
        if self.driver.is_none() || self.player_setup.is_none() {
            return;
        }
        self.log(&format!(
            "player pose: {me:#010x} SetMotionTableID {mtable:#010x}"
        ));
        self.attach_player_table(me, mtable);
    }

    /// The player's `MTABLE` attached: every `ANIM` it names, his Setup's placement pose as the
    /// seed, the queue + clock handed to the physics object, and his table's rates (item PU1).
    fn attach_player_table(&mut self, me: u32, mtable: u32) {
        let Some(setup) = self.player_setup.clone() else {
            return;
        };
        let placement = self
            .dyn_entries
            .iter()
            .find(|e| e.gid == me)
            .map_or(ac_world::assembly::PLACEMENT_MEASURE, |e| e.placement);
        match crate::playerpose::PlayerPose::load(
            &mut self.dats.portal(),
            mtable,
            &setup,
            placement,
        ) {
            Ok((pp, mi)) => {
                println!(
                    "player pose: {me:#010x} table {mtable:#010x} attached — {} animations resolved, {} parts seeded at placement key {placement:#x}; substate {:#010x}",
                    pp.anims_loaded(),
                    pp.parts().len(),
                    mi.manager.state.substate
                );
                self.driver.as_mut().expect(BODY).sim.obj.attach_motion(mi);
                self.player_pose = Some((me, pp));
                self.player_pose_refused = None;
            }
            Err(e) => {
                println!("player pose: {me:#010x} — {e}; the body keeps its placement pose");
                self.player_pose_refused = Some(me);
            }
        }
        // Item PU1: his own table's rates, for the substates the human table
        // (§3.7) has no entry for (`animation.md` §3.6) — `Pickup` first.
        if self.player_pose_refused != Some(me) {
            let d = self.dats.parts_mut();
            let rates = self.motions.rate_table_for(
                &mut crate::motions::Records {
                    portal: d.portal,
                    cache: d.mesh_cache,
                },
                mtable,
            );
            self.driver.as_mut().expect(BODY).sim.obj.substate_table =
                rates.map(std::sync::Arc::new);
        }
    }

    /// Item C1: what the physics step's motion path produced this frame.
    /// The frames the sequence left → their hooks, `direction`-filtered
    /// (§3.4.2 step 2), onto the player's effects queue for the tick's pass 2;
    /// the `MotionDone` reports, one line each (the queue's only observable
    /// from outside).
    pub fn on_motion_events(&mut self, ev: ac_world::motionqueue::MotionEvents) {
        let me = self.session.player_id().map(|i| i.0).unwrap_or(0);
        if let Some((_, pp)) = &self.player_pose {
            let hooks: Vec<ac_dat::animation::AnimHook> =
                ev.crossings.iter().flat_map(|c| pp.hooks_for(c)).collect();
            if !hooks.is_empty() {
                self.effects.queue_anim_hooks(me, hooks);
            }
        }
        for d in &ev.done {
            println!(
                "motion done: {:#010x} {} (t={:.3})",
                d.motion,
                if d.success { "success" } else { "cut short" },
                self.now()
            );
        }
        // `actions_completed` is consumed by the physics object itself
        // (`PhysicsObj::erase_completed_actions`, §3.15.1's RemoveAction on both
        // motion states); nothing is left for the App to do with it.
    }

    /// The Indoor-frame-time row's DRAWN-body tracker: the position the GPU
    /// holds for the player's body just changed to `at`. Fed by the dynamics
    /// upload and by [`App::pose_player_body`] alike, so the measurement is the
    /// same instrument before and after the fix.
    pub fn note_drawn_body(&mut self, at: [f32; 3]) {
        if let Some(run) = self.frame_timing.as_mut().filter(|r| r.started.is_some()) {
            if let Some(step) = run.drawn_body.observe(std::time::Instant::now(), at) {
                println!(
                    "body drawn: step {:.3} m after {:.1} ms held (t={:.2} s)",
                    step.dist_m,
                    step.held_ms,
                    step.at_ms / 1000.0
                );
            }
        }
    }

    /// The tunnel's device rect for this frame, or `None` when portal space is
    /// not up. Uploads the scene on the first such frame and re-aims it on every
    /// one.
    ///
    /// The scene is uploaded once — `StaticsRenderer::new` compiles a pipeline
    /// and the geometry never changes — and only the view-projection is
    /// rewritten per frame, which is where §3.3's roll walk (§3.3.1) and §3.5's
    /// squeezed far plane arrive.
    ///
    /// **What is NOT built, said where it would be:** §3.6's animation
    /// `0x030005AC`, looping at 40 fps. This client has no `ANIM` record reader
    /// at all (`physics/animation.md` §3.10-§3.13 is specced and unconsumed), so
    /// the tunnel is posed statically while its FRAME CLOCK still runs — and the
    /// clock is what §3.4's window quantises portal space's LENGTH against, so
    /// the timing is faithful and only the geometry is still. One line in
    /// `client/BACKLOG.md`.
    pub fn prepare_tunnel(&mut self) -> Option<(f32, f32, f32, f32)> {
        // **Item PP3** — the tunnel is the portal Viewport's own object, so it draws exactly
        // while that element is shown: the frame walk stops at an element whose own visible
        // bit is clear (`ui/panels.md` §5.3.11 (a) item 1), and the bit is the ladder's
        // (`set_portal_viewport_visible`). A tree without the element keeps the ladder test.
        let shown = match self.ui.portal_viewport {
            Some(i) => self.ui.gameplay.is_shown(i),
            None => self.portal.state().shows_tunnel(),
        };
        if !shown {
            return None;
        }
        let (rect, from_dat) = self.tunnel_rect();
        if self.tunnel.is_none() {
            let (device, queue, format) = {
                let g = self.gfx.as_ref()?;
                (
                    g.device.clone(),
                    g.queue.clone(),
                    // WL2: the world's pass writes the raw (as-is) view.
                    crate::play::app::Overlay::target_format(g.config.format),
                )
            };
            let model = match crate::tunnel::Tunnel::load(&mut self.dats) {
                Ok(t) => t,
                Err(e) => {
                    self.log(&format!("portal space: {e}"));
                    return Some((0.0, 0.0, 1.0, 1.0));
                }
            };
            let renderer = StaticsRenderer::new_with(
                &device,
                &queue,
                format,
                &model.scene,
                self.render_prefs().texture_prefs(),
            );
            self.tunnel = Some(Tunnel {
                renderer,
                model,
                posed_at: None,
                hooks_at: None,
            });
            self.log(&format!(
                "portal space: tunnel scene uploaded into {} at {}x{} ({}, {})",
                if from_dat {
                    "viewport 0x10000436"
                } else {
                    "the game viewport (0x10000436 is not instanced here)"
                },
                rect.w,
                rect.h,
                rect.x,
                rect.y
            ));
        }
        let g = self.gfx.as_ref()?;
        // §3.6's camera: `SetCameraPosition(0.24, -2.7, 0.88)` then
        // `SetCameraDirection_Degrees((0, curAngle, 0))` — a ROLL about the
        // look axis (§3.3.1, A·R177), the look direction fixed down the tunnel;
        // the yaw-about-vertical wander this used to be is gone. Cell 0: the
        // scene is `CreatureMode::Render`'s private cell, the one place the
        // `Frame&` overload's `objcell_id = 0` is right (`camera.md` §3.13.7).
        let cam = crate::tunnel::tunnel_camera(self.portal.camera_roll_deg()).frame();
        // `UseSmartboxFOV()` → `CreatureMode::Render`'s third arm
        // (`portalspace.md` §1.2): `SetFOVRad(m_fDefaultFovRadians / (aspect −
        // 0.1))` — THE SAME INSTRUCTIONS as the world's lens, over the
        // element's own rect. There is no portal-space FOV. And its override
        // arm: while the fade holds `SetOverrideFovDistance(true, d)` the
        // tunnel too is drawn through `set_vdst(d)` — `App::lens` is both arms.
        let aspect = rect.w.max(1) as f32 / rect.h.max(1) as f32;
        let l = self.lens(aspect);
        let vp = convert::view_to_clip_near(l.fov_y, aspect, l.znear, l.zfar)
            * convert::view_from_world(&cam);
        // §3.6: one DISTANT_LIGHT, direction (0.3, -1.9, 0.65). The Setup authors
        // ZERO lights of its own (`world/portals.md` §7), so this one is the whole
        // of the tunnel's lighting ([`tunnel_light`], §4.7.1).
        let sky = tunnel_light();
        // `physics/animation.md` §3.10's pose write — the half B.4 could not do,
        // because this client had no `ANIM` reader. `tunnel_frame` is the same
        // clock §3.4's window measures `remaining` against, so the geometry and
        // portal space's LENGTH now come off one number instead of two.
        //
        // The upload is skipped when the render frame lands inside the animation
        // frame the device already has: §3.10's pose is a STEP function of
        // `frame_number` and nothing interpolates, so an unchanged index has
        // nothing to write. At 40 fps against a faster display that is most
        // frames.
        let now = self.now();
        let fnum = self.portal.tunnel_frame(now);
        let idx = fnum.floor() as i64;
        let crossed = self.portal.tunnel_frames_elapsed(now);
        let listener = crate::tunnel::tunnel_camera(self.portal.camera_roll_deg()).ac_frame();
        let queue = g.queue.clone();
        let t = self.tunnel.as_mut()?;
        // `physics/animation.md` §3.4.2: every whole frame the node's counter crosses
        // forward fires the LEFT frame's hooks (direction 0 or +1), queued and run in the
        // same update — `CreatureMode::Render`'s `update_position` of the tunnel object,
        // with the listener swapped to the tunnel camera (`audio/sound.md` §3.5.4 item 3).
        // [DERIVED] At most one loop's crossings per update, off the wall clock since the
        // tunnel's epoch (item PT1). `world/portalspace.md` §3.3 installs the looping
        // sequence but never says what clock advances `teleportObj` — whether it rides
        // `CPhysics::UseTime`'s ladder (> 2 s discarded, 0.2 s chunks) or a per-render dt
        // — so a stall's crossings past one loop are dropped here (item MO1 declared it).
        if let Some(cur) = crossed {
            let span = i64::from(crate::portalspace::TUNNEL_ANIM_FRAMES)
                - i64::from(crate::portalspace::TUNNEL_LOW_FRAME);
            let from = t.hooks_at.unwrap_or(0).max(cur - span);
            let mut fired = Vec::new();
            for k in from..cur {
                let i = crate::portalspace::TUNNEL_LOW_FRAME + k.rem_euclid(span) as u32;
                for h in t.model.hooks_of(i) {
                    if h.direction == 0 || h.direction == 1 {
                        fired.push((i, h.clone()));
                    }
                }
            }
            t.hooks_at = Some(cur);
            if !fired.is_empty() {
                crate::play::sound::play_tunnel_hooks(
                    &mut self.sound,
                    &mut self.dats,
                    &fired,
                    listener,
                    now,
                );
            }
        }
        if t.posed_at != Some(idx) {
            // A `Posed::Kept` leaves the previous pose standing, and the device
            // already holds it — so the stamp moves either way and the next
            // frame does not retry.
            t.model.pose_at(fnum);
            t.renderer
                .set_part_transforms(&queue, &t.model.transforms());
            t.posed_at = Some(idx);
        }
        let tunnel = &self.tunnel.as_ref()?.renderer;
        tunnel.set_view_proj(&queue, vp, &sky, 0);
        tunnel.set_fog(&queue, &self.fog_frame(cam.origin));
        // Clamp the device rect to the surface: a resize can land mid-frame.
        let (sw, sh) = (g.config.width as f32, g.config.height as f32);
        let x = (rect.x.max(0) as f32).min((sw - 1.0).max(0.0));
        let y = (rect.y.max(0) as f32).min((sh - 1.0).max(0.0));
        let w = (rect.w.max(1) as f32).min(sw - x).max(1.0);
        let h = (rect.h.max(1) as f32).min(sh - y).max(1.0);
        Some((x, y, w, h))
    }

    /// Pump the socket and the ladder until portal space is over — the
    /// unattended half of `world/portalspace.md` §9.
    ///
    /// An interactive client does this by drawing frames; `--probe-ui` and
    /// `--hud-shot` have no event loop yet at this point, so this is their frame
    /// loop for the four to seven seconds the ladder takes. Every leg after it
    /// then sees exactly the world an interactive session would.
    ///
    /// **Bounded, and expiring is REPORTED rather than papered over.** Retail has
    /// no bound — its ladder runs until it finishes — which is right for a client
    /// with a frame loop and wrong for a headless entry that would otherwise
    /// hang. The bound is not tuned: §3.4's own ceiling puts an arrival at
    /// `MAX + 2 x FADE` = 7.0 s and the corpus's slowest scored arrival is
    /// 9.79 s (§6, p95), so [`PORTAL_SPACE_WAIT_MS`] is a wide margin around a
    /// bounded thing. If it expires, the ladder's state is named and the run
    /// carries on — it will finish in the App's own frames if a device is
    /// drawing, and `0x01A1` keeps refusing out loud until `0x00A1` lands.
    pub fn await_portal_space(&mut self) {
        let deadline = std::time::Instant::now() + Duration::from_millis(PORTAL_SPACE_WAIT_MS);
        let started = self.now();
        while std::time::Instant::now() < deadline {
            // A main loop of its own: one clock read per iteration.
            self.latch_clock();
            if let Err(e) = self.pump_net_unframed() {
                self.log(&format!("portal space: net: {e}"));
                return;
            }
            self.tick_portal_space();
            if !self.portal.state().is_running() && self.session.login_complete() {
                let took = self.now() - started;
                self.log(&format!(
                    "portal space: over after {took:.3} s — the world is up and 0x00A1 \
                     has gone out"
                ));
                return;
            }
            std::thread::sleep(Duration::from_millis(16));
        }
        self.log(&format!(
            "portal space: still {} after {PORTAL_SPACE_WAIT_MS} ms (0x00A1 sent: {}, \
             waiting on {}) — carrying on, §3.7.4.3",
            self.portal.state().name(),
            self.session.login_complete(),
            self.session.contained_objects_wait()
        ));
    }

    /// `cell_manager->blocking_for_cells` (`world/portalspace.md` §3.2) — true
    /// while the landblock the player has arrived in is still being loaded.
    ///
    /// **This is a STUB with one honest answer, and it is B.3's seam.**
    /// `acre-client-1` is building `ac_world::lscape::LScape::blocking_for_cells()`
    /// under B.3 and will re-export it from `CellManager`; when it lands, the body
    /// of this function becomes that call and nothing else here changes. Until
    /// It now asks the real predicate (B.3's, on `LScape`) rather than returning a
    /// literal `false` — but the ANSWER is still almost always false, and for a
    /// reason that is about the loader and not about this function:
    /// [`Landscapes::ensure`] loads a block SYNCHRONOUSLY inside the frame that
    /// needs it, so there is rarely a frame in which a load is outstanding. The
    /// literal was correct by accident of the loader; this is correct by asking.
    ///
    /// The consequence, stated plainly rather than discovered later, and it did
    /// NOT change with this edit: **our `TAS_TUNNEL` still collapses to one
    /// frame** while the load stays synchronous, so portal space is
    /// `TAS_TUNNEL_CONTINUE` plus the two fades and nothing else. That is inside
    /// §3.4's `[4.0, 7.0]` band and lands in §6's 6.6-7.0 s mode, so the live gate
    /// still measures the right thing — but "ends on the cell load" is, today,
    /// "ends on a load that was already finished". The live leg logs the two
    /// separately for exactly this reason.
    pub fn blocking_for_cells(&self) -> bool {
        self.scene.lscape.blocking_for_cells()
    }

    /// Where the tunnel is drawn.
    ///
    /// §3.6 puts it in `UIElement_Viewport`
    /// [`acre::portalspace::PORTAL_SPACE_VIEWPORT`], a child of the SmartBox
    /// panel. If the DAT resolves that element in the gameplay tree, its RUNTIME
    /// rect is the answer. If it does not — this client hides the whole
    /// `classic_smartbox` subtree ([`SMARTBOX_3D`]) so the world can show through
    /// the transparent HUD, and the element may not be instanced at all — the
    /// fallback is the game viewport, which for `classic_gameplay` is the same
    /// full-screen region the 3D window occupies.
    /// [DERIVED: the element's authored rect is not in `specs/`; the fallback is
    /// this client's, and the tunnel log line says which was taken.]
    pub fn tunnel_rect(&self) -> (ac_ui::draw::Rect, bool) {
        let id = crate::portalspace::PORTAL_SPACE_VIEWPORT;
        if let Some(i) = self.ui.gameplay.get_element(id) {
            let r = self.ui.gameplay.elements[i].rect;
            if r.w > 0 && r.h > 0 {
                return (r, true);
            }
        }
        (self.ui.game_viewport(), false)
    }

    /// **Item PP3** — `m_pPortalSpace->SetVisible(b)`: the one writer of the portal Viewport
    /// `0x10000436`'s visible bit (`ui/panels.md` §5.3.10 UNKNOWN (b) item 2 — `gmSmartBoxUI`'s
    /// `UseTime` is its only `SetVisible` caller; `world/portalspace.md` §3.3 step 5 shows it at
    /// the install, §4.4 (3) hides it at the 5 → 6 edge). The show re-makes only the Viewport's
    /// own `UIViewportObject` (no surface, no cap) and nothing of the SBOX. A tree that does not
    /// instance the element has no bit to move; [`App::tunnel_rect`]'s fallback covers its draw.
    pub fn set_portal_viewport_visible(&mut self, visible: bool) {
        if let Some(i) = self.ui.portal_viewport {
            self.ui.gameplay.set_visible(i, visible);
        }
    }

    /// One `gmSmartBoxUI::UseTime` followed by one `SmartBox::UseTime` arming
    /// block — `world/portalspace.md` §3.2's frame order, and the order is
    /// load-bearing: reverse the two and a login never shows portal space at
    /// all, because the arming block would clear `teleport_in_progress()` before
    /// the UI tick that starts `TAS_TUNNEL` ever saw it true.
    pub fn tick_portal_space(&mut self) {
        use crate::portalspace as ps;
        self.portal_ticks += 1;
        let now = self.now();
        let log_off_due = self.log_off_request_at.is_some_and(|at| now >= at);
        let t = ps::Tick {
            now,
            teleport_in_progress: self.session.teleport_in_progress(),
            log_off_due,
            // `SmartBox::GetOverrideFovDistance()` with no override armed —
            // the game lens as `1/tan(fovY/2)` (§3.5), never a far plane.
            world_view_distance: self.game_fov_distance(),
        };
        let o = self
            .portal
            .tick(&t, &self.portal_levels, &mut self.portal_rng);

        for st in o.entered.clone() {
            if matches!(
                st,
                ps::TeleportAnimState::Tunnel | ps::TeleportAnimState::WorldFadeOut
            ) && self.portal_started_at.is_none()
            {
                self.portal_started_at = Some(now);
                self.portal_ladder_started_at = Some(now);
            }
            if st == ps::TeleportAnimState::TunnelContinue {
                self.portal_tunnel_ended_at = Some(now);
                self.portal_continue_tick = Some(self.portal_ticks);
            }
            if st == ps::TeleportAnimState::Tunnel {
                self.portal_tunnel_tick = Some(self.portal_ticks);
            }
            let since = self.portal_started_at.map_or(0.0, |a| now - a);
            self.log(&format!("portal space: {} (t+{since:.3} s)", st.name()));
            if st == ps::TeleportAnimState::Off {
                // Only the LIVE clock is cleared. Everything else here is a
                // measurement the gate reads afterwards.
                self.portal_started_at = None;
                // `ui/frontend.md` §3.2.2 across the resize (item PS3), once
                // per stay, on the windowed path where something was presented:
                // the sizes [pre]* then [play]*, every frame cleared, the world
                // load after the first play-size present on the create arm.
                if !self.portal_resize_reported {
                    self.portal_resize_reported = true;
                    self.report_resize_sequence();
                }
            }
        }
        if o.install_scene {
            self.portal_scene_up_at = Some(now);
            // The scene itself is uploaded lazily in `frame`, where the device
            // is; this is the state change, and it is what stops the world.
            self.log(&format!(
                "portal space: the tunnel is up — setup {:#010x}, animation {:#010x} \
                 at {} fps looping (§3.6)",
                ps::TUNNEL_SETUP,
                ps::TUNNEL_ANIMATION,
                ps::TELEPORT_ANIM_FPS
            ));
        }
        if o.hide_world {
            // **Item ARRIVE2 (3) — the selection indicator (`ui/panels.md` §6.9.4, A·R473).**
            // `m_bEnabled` is the ladder's switch: `SetEnabled(false)` at the tunnel install
            // (the §3.3 scene, states 2–5). `OnDraw` hides BOTH elements while it is false,
            // so the pips vanish when the tunnel goes up — not because "there is no
            // selection" (a separate test), which is why they used to stay drawn over the
            // tunnel (a tunnel frame plans no world, so `vivid_items_for` never re-ran to
            // hide them). The kept selection returns at `TAS_WORLD_FADE_IN`, below.
            self.vivid_hide_both();
            // **Item PP3** — §3.3 step 5, `m_pPortalSpace->SetVisible(true)`, then step 6's
            // `SmartBox::Hide()`. Portal space toggles the Viewport element `0x10000436`
            // itself and nothing else of the SBOX (`ui/panels.md` §5.3.10 UNKNOWN (b)
            // item 2, A·R480).
            self.set_portal_viewport_visible(true);
            self.world_hidden = true;
        }
        if o.show_world {
            // **Item PP3** — the 5 → 6 edge (§4.4 (3)): the portal viewport hidden, then
            // `SmartBox::Show`.
            self.set_portal_viewport_visible(false);
            self.world_hidden = false;
            self.tunnel = None;
            self.portal_first_world_frame_at = None;
            self.portal_world_shown_at = Some(now);
            // **Item ARRIVE2 (3):** `SetEnabled(true)` at the 5 → 6 edge re-runs
            // `SetSelected` on the KEPT target (`panels.md` §6.9.4) — the same object, back
            // on screen with the world. The world pass resumes this frame, so the normal
            // `vivid_items_for` path then places it; this re-arms its filtered id.
            self.vivid_set_selected();
        }
        // `SetOverrideFovDistance` — the override the next frame's lens reads
        // (§3.5); `set_vdst` turns it into the FOV and near plane at draw.
        self.override_fov_distance = ps::apply_override(self.override_fov_distance, &o);
        for snd in o.sounds.clone() {
            // §3.6's `Sound_UI_EnterPortal` / `Sound_UI_ExitPortal`: from centre, off the
            // UI table (`audio/sound.md` §3.7.4, item SN2).
            self.play_ui_table_sound(snd, &format!("portal space {snd:#04x}"));
        }
        if o.scroll_line {
            self.portal_scroll_lines += 1;
            // §3.3: channel 0x1A reaches `ClientSystem::AddTextToScroll`, so this
            // is a CHAT LOG line and not an overlay, and it repeats for as long as
            // portal space lasts because the roll segment restarts every 0.6-1.8 s.
            self.add_text_to_scroll(ps::PORTAL_SPACE_TEXT, ps::PORTAL_SPACE_CHANNEL, 0);
        }
        // The two `0x00A1` sites (`messages-outbound.md` §3.7.4.2), and nothing else may
        // send it. **Item ARRIVE2 (5) / triage D8:** the `+0x62D` arm (the end of
        // `TAS_WORLD_FADE_IN`) sends UNCONDITIONALLY through the §3.7.4.3 walk and consumes
        // the latch — it is not latch-gated, so a back-to-back teleport that cleared the
        // latch in states 4–6 no longer drops this arrival's send. The `+0x672` arm (no
        // ladder running / every idle tick) keeps the latch gate and drains the retry. The
        // `+0x62D` edge also sets `at_off` on the same tick (the state is now `TAS_OFF`),
        // so it is handled first and consumes the latch the `at_off` arm would have read.
        if o.send_login_complete {
            let before = self.session.login_complete();
            self.send_login_complete_if_due(true);
            if !before && self.session.login_complete() {
                self.portal_login_complete_at = Some(now);
                self.log("portal space: 0x00A1 left at the end of TAS_WORLD_FADE_IN (§9 step 7)");
            }
        } else if o.at_off {
            self.send_login_complete_if_due(false);
        }

        // ...and only NOW `SmartBox::UseTime`'s arming block, under the cell load.
        if self.session.arm_arrival(!self.blocking_for_cells()) {
            self.portal_armed_tick = Some(self.portal_ticks);
            self.log("portal space: the cell load is clear — the arrival latch is armed (§3.2)");
        }
    }
}

/// **Item HH10** — one landblock crossing's phases, printed on the crossing
/// line once the frame that did it has its period. What the console log
/// carries as the seam measurement (`App::rebuild_block_if_crossed` fills it,
/// `App::tick_frame_clock` prints it).
#[derive(Debug, Clone, Copy)]
pub struct CrossingLine {
    pub block: u32,
    pub loaded: usize,
    pub released: usize,
    /// **Item CI1** — of `loaded`, the blocks taken back from LAND_BLOCK's free list (TC1).
    pub taken_back: usize,
    pub resident: usize,
    pub loadpt_ms: f64,
    /// `update_loadpoint`'s split: release, regenerate, load, grab.
    pub walk: [f64; 4],
    pub compose_ms: f64,
    /// **Item HH11** — the building phase's own three numbers (`ComposeStats`).
    pub buildings_kept: usize,
    pub buildings_composed: usize,
    pub buildings_cache_cleared: bool,
    /// `recompose_landscape`'s split: pieces, bake, lights, buildings.
    pub compose: [f64; 4],
    pub upload_ms: f64,
    pub sync: crate::worldframe::SyncTiming,
    /// The frame period BEFORE the crossing frame, for contrast.
    pub frame_before_ms: Option<f32>,
    /// **Item HH13** — `grab`'s split: `init_static_objs` on the blocks that
    /// entered the core, and the reload pass over the core.
    pub grab_split: [f64; 2],
    /// **Item HH13** — the room burns this crossing's compose ran: count, ms.
    pub burn: (u64, f64),
    /// **Item HH13** — kept building fragments re-burned in place.
    pub reburned: usize,
}

/// The `physics` stage's sub-terms (item PH1) — `drive()`'s own marks
/// (`phys-pre`, then `update_doors`' `phys-doors`, `phys-register`,
/// `phys-step`, `phys-bodies`, and the `physics` mark's tail) — for two
/// frames, with the sweep's counts. The sum is the old `physics` stage.
pub fn physics_line(
    cross: &crate::frametime::FrameSample,
    prev: &crate::frametime::FrameSample,
    c: &crate::objmaint::SweepCounts,
    simulated: usize,
) -> String {
    const PARTS: [(&str, &str); 6] = [
        ("phys-pre", "pre"),
        ("phys-doors", "doors"),
        ("phys-register", "register"),
        ("phys-step", "step"),
        ("phys-bodies", "bodies"),
        ("physics", "tail"),
    ];
    let sum = |s: &crate::frametime::FrameSample, name: &str| -> f64 {
        s.stages
            .iter()
            .filter(|(n, _)| *n == name)
            .map(|(_, v)| v)
            .sum()
    };
    let total =
        |s: &crate::frametime::FrameSample| -> f64 { PARTS.iter().map(|(n, _)| sum(s, n)).sum() };
    let terms: Vec<String> = PARTS
        .iter()
        .map(|(n, short)| format!("{short} {:.2}/{:.2}", sum(cross, n), sum(prev, n)))
        .collect();
    format!(
        "physics (crossing/prev ms): {:.2}/{:.2} = {} | player's step {:.2} ms; swept {} row(s), {} shadow registration(s); {} simulated of {} tracked, {} integrated bodies; {} lost; {} in the directory",
        total(cross),
        total(prev),
        terms.join(" + "),
        c.player_ms,
        c.swept,
        c.registered_cells,
        simulated,
        c.tracked,
        c.bodies,
        c.lost,
        c.directory,
    )
}

impl App {
    /// **Item EM4** — `crossing.md` §1.4 step 10 / §1.5 step 15 for one
    /// `update_loadpoint`: `notify_change_size` (`BlockStaticsDestroyed`) on every
    /// block that left the core, `init_static_objs` (`BlockStaticsInited`) on every
    /// block that entered — into the one [`App::static_events`] queue
    /// `follow_static_events` drains, whichever arrival ran the load (the walk
    /// crossing, a scene build at login or a portal/door crossing).
    pub(crate) fn push_block_statics(&mut self, destroyed: &[u32], inited: &[u32]) {
        use crate::play::effects::StaticEvent;
        self.static_events.extend(
            destroyed
                .iter()
                .map(|b| StaticEvent::BlockStaticsDestroyed(*b)),
        );
        self.static_events
            .extend(inited.iter().map(|b| StaticEvent::BlockStaticsInited(*b)));
    }

    /// **Item EM4** — the block events of the scene just adopted
    /// ([`crate::scene::CpuScene::take_block_statics`]), pushed once.
    fn adopt_block_statics(&mut self) {
        let ev = self.scene.take_block_statics();
        // Item SC4 — `world/cells.md` §3.8.1 (a): a sealed interior's `LScape::release_all`
        // parks every block WITH its statics; `ev.destroyed` names only those the cache
        // destroyed (past its maximum).
        self.push_block_statics(&ev.destroyed, &ev.inited);
    }
}

/// Item TOUCH1 — `CObjectMaint::GetObjectA(gid)` → the object's `PhysicsState` word as
/// `set_state` last received it (the tree's, else the directory's create word), or `None`
/// when no such object exists — what the collision-report sweeps skip on
/// (`physics/collision.md` §3.7.1).
pub fn session_object_state(session: &Session, gid: u32) -> Option<u32> {
    session
        .inventory()
        .get(gid)
        .map(|n| n.state)
        .or_else(|| session.objects().find(|o| o.gid.0 == gid).map(|o| o.state))
}

/// Item TOUCH1 — one collision report, one line: what `physics/collision.md` §3.7.1 /
/// §3.15.5's path handed to a weenie slot (whose client body does nothing).
pub fn collision_report_line(
    now: f64,
    gid: u32,
    r: ac_physics::object::CollisionReport,
    where_: &str,
) -> String {
    use ac_physics::object::CollisionReport as R;
    match r {
        R::Start {
            other,
            mirror,
            missile,
            prev_has_contact,
        } => format!(
            "collision report: t={now:.3} {gid:#010x} START other {other:#010x}{}{} prev_contact={prev_has_contact} — {where_} (§3.7.1 track_object_collision → §3.15.5 report_object_collision; the slot is `mov eax,1 ; ret 4`)",
            if mirror { " [mirror: the other's slot]" } else { "" },
            if missile { " [AtkCollisionProfile, +0x54]" } else { "" },
        ),
        R::AsEnvironment { other } => format!(
            "collision report: t={now:.3} {gid:#010x} AS-ENVIRONMENT other {other:#010x} — {where_} (§3.15.5: REPORT_COLLISIONS_AS_ENVIRONMENT_PS → report_environment_collision)"
        ),
        R::End { other, mirror } => format!(
            "collision report: t={now:.3} {gid:#010x} END other {other:#010x}{} — {where_} (§3.7.1 report_collision_end → report_object_collision_end; the slot is `ret 4`)",
            if mirror { " [mirror: the other's slot]" } else { "" },
        ),
    }
}

//! The App's half of `render/particles.md` (items PS2, PS2b): where the script
//! queue starts (the create — a server object entering the dynamics list, or a
//! landblock static with a default script entering the landscape: retail's
//! `static_animating_objects`), where it ticks (the physics tick), how an
//! emitter's particles reach the device — one hidden `max_particles`-part
//! sprite object per emitter in the dynamics list, posed every frame with each
//! part's frame, uniform scale and translucency (§3.6) — where an emitter
//! on a part reads THIS tick's part frame (`physics/animation.md` §3.14: a
//! child object off its parent's posed part), and where an emitter object is
//! re-celled with its owner (§3.3: a child, `change_cell` recursing — the
//! player's family through the live registration, a mover through its
//! `set_object_cells`; item PS2c). The system itself is [`crate::particles`].

use crate::particles::{max_degrade_distance, Change, OwnerPose};
use crate::play::app::App;
use crate::scene::{build_dyn_scene_in, DynEntry, DynInstance};
use ac_dat::particles::{PS_HIDDEN, PS_UNHIDE};
use ac_dat::setup::Frame;
use ac_render::convert;
use ac_types::position::get_block_offset;
use ac_types::DataId;
use ac_world::block::{PortalSource, StaticKind, StaticPlacement};
use ac_world::envcell::CellEvent;
use glam::{Mat4, Quat, Vec3};
use std::collections::{HashMap, HashSet};

/// One emitter's hidden child object on the device (§3.3): its slot in the
/// dynamics list and the pool size it was built with.
#[derive(Debug, Clone)]
pub struct ParticleObject {
    pub object: usize,
    pub slots: usize,
    pub sprite: u32,
    pub max_particles: u32,
    /// The registration its draws are filed under — the owner's cells at the
    /// last (re)filing. §3.3: the emitter is a CHILD of its owner, so it is
    /// re-celled with the owner (`change_cell` / `recalc_cross_cells` recurse).
    pub cells: Vec<u32>,
    /// **Item FX18** — the group the device files it under (0 = the landscape
    /// group, else the interior cell): the group of its ONE cell, so a re-cell
    /// into another group moves the whole filing (`regroup_dynamics`), never
    /// only the holding list (which left it in the old room AND the new cell).
    pub group: u32,
}

/// Item FX18 — the device group an object in `cell` is filed under (`build_dyn_scene_in`'s
/// rule: an outdoor cell is the landscape group 0, an interior cell its own group).
pub fn cell_group(cell: u32) -> u32 {
    if ac_types::position::is_outdoor_cell(cell) {
        0
    } else {
        cell
    }
}

/// **Item SF3** — where an object's `CPhysicsObj::InitDefaults` stands between its
/// `0xF745` and its entry into the dynamics list (`render/particles.md` §3.1: the
/// Setup's default script plays INSIDE `makeObject`, at the create).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum InitDefaults {
    /// Not yet played; the create's `Timer::cur_time`, the script's start.
    Owed(f64),
    /// Played already — a script arrived for the object before it entered the list,
    /// and `InitDefaults` went first so its default script heads the queue.
    Paid,
}

/// Synthetic gids for the emitter objects' `DynEntry`s — never a server gid.
const PARTICLE_GID_BASE: u32 = 0xFFFE_0000;
/// Synthetic owner keys for statics with a default script
/// (`CPhysics::static_animating_objects`, §3.1) — never a server gid.
pub const STATIC_KEY_BASE: u32 = 0xFFF0_0000;

/// **Item HL2** — which residency a static-animating entry stands in. Both
/// arms are the SAME list: `render/particles.md` §3.1 item 3 puts an object on
/// `CPhysics::static_animating_objects` at `CPhysicsObj::InitDefaults`, and
/// `world/envcell.md` §3.6 has `CEnvCell::init_static_objects` reach it by the
/// very same `makeObject` call the landblock loader uses. A cell static is
/// therefore not a second kind of animating object — it is one more entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum StaticOwner {
    /// A LANDBLOCK static (`dat/landblock.md` §3.5 field 4): the block word,
    /// the block's STATICS generation (`LoadedBlock::statics_gen`), and the
    /// index in its static list. **Item HH13b:** the key carried the block's
    /// `load_id`, which a direction-only `generate` moves on every crossing
    /// for the core's own blocks (`cells.md` §3.8.1(a) arm 2) — so every
    /// static of the core left and re-entered this list on every crossing
    /// (12–94 objects, 16–270 emitters destroyed and rebuilt on the frame in
    /// the 2026-09-22 loop log). `crossing.md` §1.4/§1.5: a static's object is
    /// made once at the block's first load and destroyed only when the block
    /// leaves the core, and `statics_gen` moves exactly then.
    Land(u32, u64, usize),
    /// A CELL static (`world/envcell.md` §3.6): the cell's own DID and the
    /// index in that cell's `static_objects` list.
    ///
    /// There is no load id, and that is the spec's own lifetime rather than a
    /// simplification. §3.6's re-visit arm rebuilds **no** static — a cell
    /// revisited re-runs `calc_cross_cells_static` and nothing else, so a
    /// static's object survives every crossing; the array is freed only by
    /// `CEnvCell::Destroy`, which sends each static through `leave_world`.
    /// [`ac_world::envcell::CellManager`] is monotone and cleared only by
    /// `release_all` — `SmartBox::set_mid_radius`'s "reset the cell manager"
    /// (`world/cells.md` §3.8) — so its residency IS that record lifetime, and
    /// keying on the DRAW piece instead would restart the flame on every
    /// crossing that re-expanded the cell.
    Cell(u32, usize),
}

/// **Item CR2** — a block event of the crossing frame the static-animating
/// list follows (`world/crossing.md` §1.4 step 10, §1.5 step 15): pushed by the
/// crossing body from [`ac_world::lscape::LoadReport::statics_destroyed`] /
/// [`ac_world::lscape::LoadReport::statics_inited`], and by the table reset of
/// `SmartBox::set_mid_radius` (`LScape::release_all`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StaticEvent {
    /// `CLandBlock::notify_change_size` → `destroy_static_objects` ran on the block.
    BlockStaticsDestroyed(u32),
    /// `CLandBlock::init_static_objs`' first-load arm ran on the block.
    BlockStaticsInited(u32),
}

impl StaticOwner {
    /// The cell whose record lists this static, for a cell static.
    pub fn cell(&self) -> Option<u32> {
        match self {
            StaticOwner::Cell(c, _) => Some(*c),
            StaticOwner::Land(..) => None,
        }
    }
}

/// **The static-animating admission, as one body** (`render/particles.md` §3.1
/// item 3): every STATIC object in the world right now that `InitDefaults`
/// could put on `CPhysics::static_animating_objects`, paired with the Setup DID
/// whose `default_script_id` decides whether it actually joins.
///
/// Both residencies, one list, in this order — the landblock statics of the
/// resident square (`dat/landblock.md` §3.5 field 4), then the statics of every
/// loaded EnvCell (`world/envcell.md` §3.6). Only `StaticKind::Setup` is a
/// candidate: §3.6's `makeObject` divines Setup vs GfxObj from the DID range,
/// and a bare GfxObj has no `CSetup` and so no `default_script_id` to play.
///
/// It is a free function so the production tick and the check run the SAME
/// enumeration: item HL2's whole defect was that this walk existed in one place
/// and covered one of the two residencies.
pub fn static_animating_candidates(
    lscape: &ac_world::lscape::LScape,
    cells: &ac_world::envcell::CellManager,
) -> Vec<(StaticOwner, u32)> {
    let mut out: Vec<(StaticOwner, u32)> = Vec::new();
    for (block, lb) in lscape.loaded() {
        for (i, s) in lb.statics.iter().enumerate() {
            if s.placement.kind == StaticKind::Setup {
                out.push((
                    StaticOwner::Land(block, lb.statics_gen, i),
                    s.placement.did.raw(),
                ));
            }
        }
    }
    for c in cells.loaded() {
        for (i, s) in c.statics.iter().enumerate() {
            if s.placement.kind == StaticKind::Setup {
                out.push((StaticOwner::Cell(c.did.raw(), i), s.placement.did.raw()));
            }
        }
    }
    out
}

/// What an emitter needs of its owner to be built and filed: the cell its
/// frames are block-local to, its frame, and the cell the emitter object is
/// filed under.
#[derive(Debug, Clone)]
pub struct OwnerUpload {
    /// The cell the owner's part frames are block-local to (the UPLOADED cell
    /// for a dynamic; for a static its HOME cell, [`App::static_home`] — never a
    /// landblock static's block id, which no pass draws: item SE1).
    pub objcell: u32,
    pub frame: Frame,
    /// **The owner's CURRENT cell — one entry** (item SC1). `particles.md`
    /// §3.3: the emitter object enters the owner's cell and
    /// `recalc_cross_cells` gives it ONE shadow, in that cell; §3.6 files a
    /// particle "on every shadow cell the object has — one, by §3.3". For a
    /// mover it is the entry's live `objcell` (item DR1: the land cell that
    /// CONTAINS it), for a static the EnvCell it stands in or, for a
    /// landblock static, `get_landcell(adjust_to_outside(frame))` (item TD) —
    /// never the placement's block id. Never the owner's
    /// registration: filing the frost under the body's two cells let the
    /// farther cell draw it ahead of a building's flush (PT1's cut).
    pub cells: Vec<u32>,
}

/// One entry of `CPhysics::static_animating_objects` (`physics/animation.md` §3.18 item 1:
/// a static whose Setup has a `default_anim` or a `default_script` joins once). **Item SW4:**
/// ONE entry per owner carrying both halves, so the sweep's walk does the owner's whole step
/// on it (the walk in `App::tick_particles`).
#[derive(Debug, Clone)]
pub struct StaticAnimEntry {
    pub owner: StaticOwner,
    /// The `default_anim` half (item SA1): the step state and the parts' current frames
    /// (block-local to the static's block). `None` without a `default_anim`.
    pub anim: Option<StaticAnimState>,
    /// The `default_script` half: its effects record's slot (`particles::EffectsTable`).
    /// `None` without a `default_script` (or an unreadable one).
    pub fx: Option<usize>,
}

/// A static-animating entry's `default_anim` state (item SA1).
#[derive(Debug, Clone)]
pub struct StaticAnimState {
    pub anim: crate::staticanim::StaticAnim,
    pub parts: Vec<Frame>,
}

fn quat_of(f: &Frame) -> Quat {
    Quat::from_xyzw(f.quat[1], f.quat[2], f.quat[3], f.quat[0])
}

/// A part frame instantiated against `uploaded`, carried to the object's
/// frame `now` by the same rigid move the body was posed with
/// (`App::pose_player_body` / `pose_movers`): `q_d = q_now ⊗ q_up⁻¹`,
/// `origin' = now.origin + q_d·(part.origin − uploaded.origin)`.
pub fn move_part_frame(uploaded: &Frame, now: &Frame, part: &Frame) -> Frame {
    let q_d = quat_of(now) * quat_of(uploaded).inverse();
    let o = Vec3::from_array(now.origin)
        + q_d * (Vec3::from_array(part.origin) - Vec3::from_array(uploaded.origin));
    let q = (q_d * quat_of(part)).normalize();
    Frame {
        origin: o.to_array(),
        quat: [q.w, q.x, q.y, q.z],
    }
}

/// A server object's pose as its emitters read it (`owner_pose`'s dynamic
/// arm; `physics/animation.md` §3.14 — the emitter is a child off the owner's
/// POSED part): the part frames instantiated against the object's UPLOADED
/// frame (`instantiate_dynamics` → `combine(create frame, placement pose)`, so
/// they carry the create's heading), each carried to the frame the body holds
/// `now` by [`move_part_frame`]; `frame` is `now`. Both frames block-local to
/// `cell`, the uploaded cell. The App's one body for it, and a check's.
pub fn dyn_owner_pose(
    cell: u32,
    uploaded: &Frame,
    now: &Frame,
    parts_uploaded: &[Frame],
    viewer_distance: f32,
) -> OwnerPose {
    OwnerPose {
        cell,
        frame: *now,
        parts: parts_uploaded
            .iter()
            .map(|p| move_part_frame(uploaded, now, p))
            .collect(),
        viewer_distance,
        cell_in_view: Some(true),
    }
}

/// A motion-tracked object's pose as its emitters read it (`owner_pose`'s
/// MOVEMENT arm; `physics/animation.md` §3.14 — the child's frame composes off
/// the parent's POSED part, §3.10.1(c)): the animation's current part frames
/// composed with the frame the object holds `now` — [`crate::motions::Motion::
/// posed_parts_at`], the same composition the device is posed with every
/// frame. Block-local to `cell`. The App's one body for it, and a check's.
pub fn motion_owner_pose(
    cell: u32,
    now: &Frame,
    motion: &crate::motions::Motion,
    viewer_distance: f32,
) -> OwnerPose {
    OwnerPose {
        cell,
        frame: *now,
        parts: motion.posed_parts_at(now),
        viewer_distance,
        cell_in_view: Some(true),
    }
}

/// **`CObjCell::IsInView` on a cell** (`render/particles.md` §3.4.1, item LV1) over the land
/// cells' `in_view` words: the constant 1 for an EnvCell; a land cell's word as the last
/// landscape draw wrote it — `OUTSIDE` before any draw wrote it and outside the resident
/// square. [`App::land_cell_in_view`]'s body, and the sweep's in-place read (item SW3).
pub fn cell_in_view_of(land_view: Option<&ac_world::inview::LandView>, cell: u32) -> bool {
    if !ac_types::position::is_outdoor_cell(cell) {
        return true;
    }
    land_view.is_some_and(|v| v.cell(cell) != ac_world::inview::Bounding::Outside)
}

/// What [`App::owner_pose`] knows about the session's objects this tick — the
/// inputs of [`server_owner_pose`], the App's AND a check's.
pub struct OwnerSources<'a> {
    /// The local player's gid.
    pub me: u32,
    /// The resident dynamics (`App::dyn_entries`).
    pub entries: &'a [DynEntry],
    /// Per gid, the (cell, frame) its slots were UPLOADED under.
    pub uploaded: &'a HashMap<u32, (u32, Frame)>,
    /// **Item ST7a** — per gid, the object's RECORD (`App::dyn_records`): its part
    /// frames and the `(cell, frame)` they were composed at.
    pub records: &'a HashMap<u32, crate::scene::DynRecord>,
    /// Every tracked creature (`acre::motions`).
    pub motions: &'a crate::motions::Motions,
    /// The player's body: its upload (cell, frame) and its LIVE (cell, frame)
    /// this tick (`App::player_position`). `None` before the first upload.
    pub player: Option<(u32, Frame, u32, Frame)>,
    /// **Item D1's sabotage knob** (`parity weapon-frost` [d] only): skip the
    /// composed pose for anyone but the player's family, as `owner_pose` did
    /// before D1 — a stranger's wielded child then reads its UPLOAD pose (the
    /// rest hand carried by the rigid move) while its blade is drawn off her
    /// POSED hand. Production passes `false`.
    pub pre_d1_stranger_child_upload_pose: bool,
    /// **Item LV1** — `CObjCell::IsInView` for the owner's LIVE cell
    /// (`render/particles.md` §3.4.1): the constant 1 for an EnvCell, the land
    /// cell's `in_view` word as the last landscape draw wrote it
    /// (`world/cells.md` §3.8.2) — [`App::land_cell_in_view`].
    pub cell_in_view: &'a dyn Fn(u32) -> bool,
}

/// **The one owner-pose dispatch for a server object (item D1)** — the arm of
/// [`App::owner_pose`] that is not a static's, lifted so the App and a check
/// run the same statements. `physics/animation.md` §3.14: a child's frame is
/// composed off the parent's POSED part on every parent frame write, and
/// `render/particles.md` §3.3/§3.5: the emitter is a child off THAT part, its
/// motes born in that part's live frame. So the order is:
///
/// 1. the pose a writer composed THIS tick (`posed` — `pose_player_body`'s
///    body and children, `pose_tracked_children`'s children): the SAME
///    `(frame, parts)` the device was written with, for every wielder alike —
///    no branch on who the wielder is;
/// 2. else a tracked creature's own body: its animation's live parts composed
///    with its LIVE frame (`motion_owner_pose`, PS2g/BD-A);
/// 3. else the uploaded rest pose carried by the rigid move from the uploaded
///    frame to the entry's current one (`dyn_owner_pose`).
///
/// Before D1 step 1 was taken for the player's family only, so a stranger's
/// child — no `Motion` of its own — fell to step 3 and its emitters read the
/// rest hand while `pose_tracked_children` drew the blade off her posed hand.
pub fn server_owner_pose(
    src: &OwnerSources<'_>,
    key: u32,
    distance: &dyn Fn(u32, [f32; 3]) -> f32,
) -> Option<OwnerPose> {
    let e = src.entries.iter().find(|e| e.gid == key)?;
    let mine = e.gid == src.me || e.attach.is_some_and(|a| a.parent == src.me);
    // Item ST7a: the record's parts and the `(cell, frame)` they were composed at — one
    // pair, so the rigid move below carries them from where they ARE.
    let rec = src.records.get(&key);
    let parts_uploaded: Vec<Frame> = rec.map(|r| r.part_frames().collect()).unwrap_or_default();
    let rec_at = rec.map(|r| (r.inst.inst.placement.cell, r.inst.inst.placement.frame));
    // The frame the parts were composed against, and the frame the body holds
    // now, both block-local to that cell.
    let (cell, uploaded, now) = if mine {
        let (ucell, uframe, live_cell, live) = src.player?;
        let (ucell, uframe) = rec_at.unwrap_or((ucell, uframe));
        // BD-A: the one rebase statement (`camera.md` §3.13.2).
        let now = ac_render::space::frame_in_block(ucell, live_cell, &live);
        (ucell, uframe, now)
    } else {
        let &(ucell, uframe) = src.uploaded.get(&key)?;
        let (ucell, uframe) = rec_at.unwrap_or((ucell, uframe));
        // BD-A: the one rebase statement (`camera.md` §3.13.2).
        let now = ac_render::space::frame_in_block(ucell, e.objcell, &e.frame);
        (ucell, uframe, now)
    };
    // 1. Item C1 / BD-A / D1 / ST7b: the RECORD a pose writer has written — `CPartArray::
    // UpdateParts`' parts (`world/objects.md` §3.6): the player's are his sequence's POSED
    // frames (§3.10), a child's are composed off its parent's (§3.14), a door's its
    // sequence's. `particles.md` §3.5: an emitter reads its part's LIVE pose, which is
    // the record's. A tracked creature's body takes step 2 — her live frame, which a
    // key-gated device write may not yet have written into the record.
    let written: Option<(Frame, Vec<Frame>)> = if src.pre_d1_stranger_child_upload_pose && !mine {
        None
    } else {
        rec.filter(|r| r.is_posed() && (mine || src.motions.get(key).is_none()))
            .map(|r| (r.frame(), r.part_frames().collect()))
    };
    // Item LV1 — `CPhysicsObj::cell` at the tick: the cell the object LIVES
    // in (the player's sweep cell, another object's entry cell, a tracked
    // creature's motion cell), which `ShouldDrawParticles` asks `IsInView` of
    // (`particles.md` §3.4.1) — not the upload cell the frames are expressed
    // in. Stamped on whichever arm answers.
    let live_cell = if mine {
        src.player.map(|(_, _, live_cell, _)| live_cell)?
    } else {
        src.motions.get(key).map_or(e.objcell, |m| m.cell)
    };
    let stamp = |mut p: OwnerPose| {
        p.cell_in_view = Some((src.cell_in_view)(live_cell));
        p
    };
    if let Some((frame, parts)) = written {
        return Some(stamp(OwnerPose {
            cell,
            frame,
            parts,
            viewer_distance: distance(cell, frame.origin),
            cell_in_view: Some(true),
        }));
    }
    // 2. PS2g (`particles.md` §3.8.1, A·R181): an object whose create took the
    // MOVEMENT arm runs its wire motion table (`acre::motions`, PL1), and
    // the parent frame a child reads is the parent's POSED part
    // (`animation.md` §3.14) — the animation's frame composed with the object
    // frame, not the upload's rest pose. The portal's idle cycle spins its
    // (invisible) card about the sheet's normal at 90°/s, and every mote is
    // born in that part's frame at ITS birth; reading the rest pose here gave
    // every mote one birth frame — the one-axis fan.
    if !mine {
        if let Some(m) = src.motions.get(key) {
            // **BD-A:** her LIVE frame, not `dyn_entries`'. `now` above is
            // built from the entry, which moved only at the dynamics rebuild
            // (the 250 ms beat until item MO1), while her body is posed every frame from
            // `Motion::frame` — so her emitters lagged her by up to a quarter
            // second of travel and her motes were born behind her. Rebased
            // into the same upload block her slots are held in.
            let live = ac_render::space::frame_in_block(cell, m.cell, &m.frame);
            return Some(stamp(motion_owner_pose(
                cell,
                &live,
                m,
                distance(cell, live.origin),
            )));
        }
    }
    // 3. The uploaded rest pose, carried rigidly.
    Some(stamp(dyn_owner_pose(
        cell,
        &uploaded,
        &now,
        &parts_uploaded,
        distance(cell, now.origin),
    )))
}

/// A block-local frame in `cell` as one `Position`.
pub fn frame_position(cell: u32, f: &Frame) -> ac_types::position::Position {
    let [w, x, y, z] = f.quat;
    let o = Vec3::from(f.origin);
    ac_types::position::Position::new(
        ac_types::LandcellId(cell),
        ac_types::frame::Frame::new(o, ac_types::frame::Quat::new(w, x, y, z))
            .unwrap_or_else(|| ac_types::frame::Frame::from_origin(o)),
    )
}

/// **Item D2 — the selected object's `m_position`** (`ui/panels.md` §6.9.6
/// step 2, §6.9.6.1(b)): what `GetObjectBoundingBox` pushes and projects.
///
/// A free-standing object is its own entry's `Position`. A CHILD — a wielded
/// or held item — has no frame of its own on the entry (`DynEntry::frame` is
/// its parent's placeholder, A·R110): its `m_position` is `CPhysicsObj::
/// UpdateChild`'s `combine(parent.parts[part_num].pos.frame, child_frame)`
/// (`animation.md` §3.14), filed in the parent's cell, re-composed on every
/// parent frame write. So:
///
/// 1. the pose a writer COMPOSED for the child (its record — `pose_player_body`'s
///    and `pose_tracked_children`'s one body, `playerpose::child_pose`), read
///    through [`server_owner_pose`]'s step 1: the SAME frame the device drew
///    the child with, in the block its family was uploaded in (the parent's
///    cell at upload — a child entry carries its parent's `objcell`);
/// 2. else `playerpose::child_frame` over the parent's own owner pose (the
///    same dispatch its emitters read), with the parent Setup's holding
///    location `holding(parent, location_id)` — a wielder no writer re-poses
///    (no motion table) draws its child off exactly that composition.
///
/// One path for every wielder; the player's own children get the same
/// `Position` and the filter ([`crate::panels::vivid::filter_selection`]) is
/// what hides them. `pre_d2_parent_origin` is the sabotage knob (`cargo xtask
/// selection-rect` [h] only): the child takes its entry's placeholder — the
/// parent's origin — as the client did before D2. Production passes `false`.
pub fn selection_position(
    src: &OwnerSources<'_>,
    key: u32,
    holding: &dyn Fn(u32, u32) -> Option<ac_dat::setup::Location>,
    pre_d2_parent_origin: bool,
) -> Option<ac_types::position::Position> {
    let e = src.entries.iter().find(|e| e.gid == key)?;
    let Some(a) = e.attach.filter(|_| !pre_d2_parent_origin) else {
        return Some(frame_position(e.objcell, &e.frame));
    };
    let zero = |_: u32, _: [f32; 3]| 0.0;
    // Item ST7b: a child whose RECORD a pose writer has written (step 1 above).
    if src
        .records
        .get(&key)
        .is_some_and(crate::scene::DynRecord::is_posed)
    {
        let p = server_owner_pose(src, key, &zero)?;
        return Some(frame_position(p.cell, &p.frame));
    }
    let parent = server_owner_pose(src, a.parent, &zero)?;
    let loc = holding(a.parent, a.location_id)?;
    let cf = crate::playerpose::child_frame(&parent.frame, &parent.parts, &loc);
    Some(frame_position(parent.cell, &cf))
}

impl App {
    /// `SmartBox::HandlePlayScriptType` / `HandlePlayScriptID` (`net/messages-inbound.md`
    /// §3.10.5, `render/particles.md` §3.2 / §3.2.1 — item SF1): `CPhysicsObj::play_script`
    /// on the object. No cell → nothing; `PlayScriptType` with no `PhysicsScriptTable` (the
    /// create carried no `PETABLE`) → nothing; else `GetScript(type, intensity)` — the
    /// FIRST rung whose `mod` ≥ the intensity (`dat/particles.md` §3.3), so a spell's level
    /// picks the script — and the script is queued on the object. `PlayScriptID` plays the
    /// DID directly. `0xF750` is the sound lane's.
    pub fn cast_effect(&mut self, effect: &ac_proto::magicevents::CastEffect) {
        use ac_proto::magicevents::CastEffect as E;
        let (gid, script) = match *effect {
            E::PlayScriptType { gid, script, speed } => {
                self.play_script_type(gid, script as u32, speed, "0xF755");
                return;
            }
            E::PlayScriptId { gid, script_did } => {
                if !self.object_has_cell(gid) {
                    return;
                }
                self.log(&format!(
                    "effect: 0xF754 script {script_did:#010x} on {}",
                    self.object_name(gid)
                ));
                (gid, script_did)
            }
            // Item SN2: `SmartBox::HandleSoundEvent` → `CPhysicsObj::play_sound`
            // (`audio/sound.md` §3.5.1 row 1).
            E::SoundEvent { gid, sound, volume } => {
                self.play_sound_event(gid, sound, volume);
                return;
            }
        };
        // Item SF3: `makeObject`'s default script went into this object's queue at its
        // create, before anything the server sent for it — the re-queued `PS_Launch`
        // arrives in the create's own pump, ahead of the dynamics tick.
        self.play_script_now(gid, script);
    }

    /// `CPhysicsObj::play_script(type, intensity)` on `gid` (`render/particles.md` §3.2's
    /// `play_script` row): no cell → nothing; no `PhysicsScriptTable` → nothing; else
    /// `GetScript(type, intensity)` and the script queued on the object. `via` names the caller
    /// in the log — `0xF755`'s handler, or item PSTORM2's `PS_PortalStorm` (`messages-inbound.md`
    /// §3.19).
    pub fn play_script_type(&mut self, gid: u32, script: u32, intensity: f32, via: &str) {
        if !self.object_has_cell(gid) {
            return;
        }
        let table = self
            .session
            .objects()
            .find(|o| o.gid.0 == gid)
            .and_then(|o| o.phstable_id)
            .filter(|d| *d != 0);
        let Some(table) = table else {
            self.log(&format!(
                "effect: {via} type {script:#x} on {} — no PhysicsScriptTable, nothing plays",
                self.object_name(gid)
            ));
            return;
        };
        let picked = self
            .effects
            .records
            .table(&mut self.dats.portal(), table)
            .and_then(|t| t.get_script(script, intensity));
        let Some(did) = picked else {
            self.log(&format!(
                "effect: {via} type {script:#x} @ {intensity} on {} — table {table:#010x} has no rung, nothing plays",
                self.object_name(gid)
            ));
            return;
        };
        self.log(&format!(
            "effect: {via} type {script:#x} @ {intensity} on {} — table {table:#010x} → script {:#010x}",
            self.object_name(gid),
            did.raw()
        ));
        self.play_script_now(gid, did.raw());
    }

    /// The queue step every `play_script` shares (item SF3: the create's owed default script
    /// first).
    fn play_script_now(&mut self, gid: u32, script: u32) {
        self.pay_init_defaults(gid);
        let now = self.now();
        self.effects
            .play_script(&mut self.dats.portal(), gid, script, now);
    }

    /// **Item SF3 — `ACCObjectMaint::CreateObject` → `makeObject` → `InitDefaults`**
    /// (`render/particles.md` §3.1) at the `0xF745`'s arrival. The create that deleted a
    /// held id first took that object's particle manager with it (`world/objects.md`
    /// §3.8.1's `DeleteObject(CPhysicsObj*)`). The default script is OWED with the
    /// create's `Timer::cur_time` and the dynamics tick runs THIS frame, so the object
    /// enters the list at its create pose — body, emitters' owner and cell — and
    /// [`App::effects_diff`] plays the script with that start, before this frame's
    /// particle tick fires its hooks. A replaced object already in the list pays at once.
    pub fn object_created(&mut self, gid: u32, replacing: bool) {
        let now = self.now();
        if replacing {
            for c in self.effects.object_left(gid) {
                self.apply_effect_change(c);
            }
        }
        self.init_defaults.insert(gid, InitDefaults::Owed(now));
        if self.dyn_entries.iter().any(|e| e.gid == gid) {
            self.pay_init_defaults(gid);
            self.init_defaults.remove(&gid);
        }
        // The whole create at its arrival: the dynamics tick is not waited for.
        self.dyn_dirty = true;
    }

    /// `InitDefaults`' step 1 for an object whose create owes it: the Setup's
    /// `default_script_id`, queued at the CREATE's time (`render/particles.md` §3.2:
    /// `start_time = cur_time` on an empty queue). Marks it paid.
    fn pay_init_defaults(&mut self, gid: u32) {
        let Some(InitDefaults::Owed(created)) = self.init_defaults.get(&gid).copied() else {
            return;
        };
        self.init_defaults.insert(gid, InitDefaults::Paid);
        let setup = self
            .session
            .objects()
            .find(|o| o.gid.0 == gid)
            .and_then(|o| o.setup_id);
        let Some(script) = setup.and_then(|s| self.default_script_of(s)) else {
            return;
        };
        let now = self.now();
        println!(
            "effects: {gid:#010x} (setup {:#010x}) InitDefaults plays its default script {script:#010x} at create t={created:.3} (queued +{:.1} ms after the 0xF745)",
            setup.unwrap_or(0),
            (now - created) * 1000.0
        );
        self.init_defaults_play(gid, script, created);
    }

    /// `CPhysicsObj::InitDefaults`' first call, `play_script_internal(default_script_id)`
    /// (`render/particles.md` §3.1–§3.2), for an object this client makes: a server
    /// object's create (item SF3) and a sky object's `GameSky::MakeObject` (item WX3,
    /// §3.10 item 1) alike — the script queued at `created`.
    pub(crate) fn init_defaults_play(&mut self, key: u32, script: u32, created: f64) {
        self.effects
            .object_created(&mut self.dats.portal(), key, Some(script), created);
    }

    /// `CPhysicsObj::play_script`'s "no cell → 1 (nothing)": the object sits in the world
    /// (a position) or on a parent that does (a wielded child).
    fn object_has_cell(&self, gid: u32) -> bool {
        let placed = self
            .session
            .objects()
            .find(|o| o.gid.0 == gid)
            .is_some_and(|o| o.position.is_some());
        placed
            || self
                .session
                .inventory()
                .get(gid)
                .and_then(|n| n.parent)
                .is_some()
    }
    /// `CPhysicsObj::InitDefaults` (§3.1) for every object that ENTERED the
    /// dynamics snapshot, and the leave for every object that left: the diff of
    /// `snap` against the uploaded `dyn_entries`, taken once per rebuild before
    /// anything else decides what to upload. Item SF3: an object whose `0xF745`
    /// arrived plays its default script at the CREATE's time ([`App::object_created`]
    /// forced this tick into the create's frame), or has played it already
    /// ([`InitDefaults::Paid`]); only an object entering with no create owed — back
    /// from a refused block (U20) or created inside `play::net::enter` — plays it now.
    pub fn effects_diff(&mut self, snap: &[DynEntry]) {
        let now = self.now();
        let old: HashSet<u32> = self.dyn_entries.iter().map(|e| e.gid).collect();
        for e in snap.iter().filter(|e| !old.contains(&e.gid)) {
            match self.init_defaults.get(&e.gid).copied() {
                Some(InitDefaults::Owed(_)) => {
                    self.pay_init_defaults(e.gid);
                    self.init_defaults.remove(&e.gid);
                    continue;
                }
                Some(InitDefaults::Paid) => {
                    self.init_defaults.remove(&e.gid);
                    continue;
                }
                None => {}
            }
            // **Item ARRIVE2 (2) / §4.4 (6) — a view RE-ENTRY keeps the CPhysicsObj.**
            // Retail runs NO hide work on a re-entry (A·R473): `leave_visibility` /
            // `reenter_visibility` write no state word, play no script and set no
            // translucency, and we no longer free on a leave (below), so an object that
            // left the snapshot and came back still holds its effects record — its
            // scripts, emitters and translucency survive exactly as they paused. So we
            // do NOT re-describe it (which would reset the record to the ObjDesc floor,
            // 0.0, and draw a hidden body under its own motes — the reported "body + bubbly at
            // once") and do NOT replay its default script. Only a genuinely NEW object
            // (no record yet) takes OD2's `set_description` floor and SF3's default script.
            if self.effects.has(e.gid) {
                continue;
            }
            // Item OD2: a new object's `CreateObject` as this client discovers it —
            // `set_description`'s translucency run on the record it is born with.
            let owner = self.session.owner_terms(e.gid);
            self.effects.set_description(e.gid, owner);
            if let Some(script) = self.default_script_of(e.setup) {
                println!(
                    "effects: {:#010x} (setup {:#010x}) plays its default script {script:#010x} at create",
                    e.gid, e.setup
                );
                self.effects
                    .object_created(&mut self.dats.portal(), e.gid, Some(script), now);
            }
        }
        // **Item ARRIVE2 (4) / §4.4 (6) — a view LEAVE frees nothing.** Retail keeps a
        // departed object's `CPhysicsObj` — its state word, script queue, emitters and
        // translucency record — until the server deletes it (the 25 s drain / `0xF747`,
        // `ObjectTornDown`, which calls `object_left`). While it has no cell its scripts
        // and particles do not tick (`update_object`'s early return), so keeping them
        // costs nothing and is exactly what makes a re-entry replay no bubble. ARRIVE1's
        // `left_hidden` replay is retired: there is nothing to replay because nothing
        // was freed.
    }

    /// `dat/setup.md` §3 field 16 for a Setup, cached per DID.
    pub(crate) fn default_script_of(&mut self, setup: u32) -> Option<u32> {
        if let Some(v) = self.default_script_cache.get(&setup) {
            return *v;
        }
        let v = self
            .dats
            .portal()
            .setup(DataId::new(setup))
            .ok()
            .flatten()
            .and_then(|s| s.default_script)
            .map(|d| d.raw())
            .filter(|d| *d != 0);
        self.default_script_cache.insert(setup, v);
        v
    }

    /// **Item CR2 — the static-animating list follows the block and cell
    /// events, never a walk of the world.** `world/crossing.md` §1.4 step 10 /
    /// §1.5 step 15 and `world/envcell.md` §3.6: retail makes a block's statics
    /// once, at `init_static_objs`' first-load arm (`makeObject` per LBI object
    /// and scenery object — each `InitDefaults` joining
    /// `CPhysics::static_animating_objects` when its Setup carries a default
    /// script or a default anim, `render/particles.md` §3.1 item 3), and
    /// destroys them at `notify_change_size` → `destroy_static_objects`
    /// (`leave_world` + delete per object: `CPhysicsObj::Destroy`'s
    /// `RemoveStaticAnimatingObject`, `animation.md` §3.18 item 6) — the 3
    /// entering and the 3 leaving blocks of an axis-aligned shift, nothing
    /// else. A cell's statics are made when its record is built
    /// (`CEnvCell::init_static_objects`, first load; `crossing.md` step 18) and
    /// go with `CEnvCell::Destroy`.
    ///
    /// Before CR2 this body re-enumerated every static of the resident square
    /// and of the cell table on every crossing and diffed the set against the
    /// registry (2,500–3,500 candidates a crossing in the snow: the walk 0.2 ms,
    /// the per-entry removals 80–160 ms, the per-entry admission lines 55–65 ms).
    /// The events: [`ac_world::lscape::LoadReport::statics_destroyed`] /
    /// [`ac_world::lscape::LoadReport::statics_inited`], pushed by the crossing
    /// body into [`App::static_events`]; the cell manager's own log
    /// ([`ac_world::envcell::CellManager::take_events`]).
    pub fn follow_static_events(&mut self) {
        let land = std::mem::take(&mut self.static_events);
        let cells = self.dats.cells().take_events();
        if land.is_empty() && cells.is_empty() {
            return;
        }
        let now = self.now();
        for e in land {
            match e {
                StaticEvent::BlockStaticsDestroyed(b) => self.destroy_block_statics(b),
                StaticEvent::BlockStaticsInited(b) => self.init_block_statics(b, now),
            }
        }
        for e in cells {
            match e {
                CellEvent::Destroyed(c) => self.destroy_cell_statics(c),
                CellEvent::Built(c) => self.init_cell_statics(c, now),
            }
        }
    }

    /// `CLandBlock::destroy_static_objects` for block `b` (`crossing.md` §1.4
    /// step 10): every registered static of the block leaves the list with its
    /// object (§3.18 item 6's swap-remove) and its emitters die with it
    /// (`particles.md` §3.3: the emitter is the object's child) — the device
    /// removals as one batch.
    fn destroy_block_statics(&mut self, b: u32) {
        let Some((_, owners)) = self.static_keys_by_block.remove(&b) else {
            return;
        };
        let (removed, emitters) = self.destroy_static_owners(&owners);
        println!(
            "effects: block {b:#06x} left the core — destroy_static_objects: {} static-animating entries removed ({removed} scripted, {emitters} emitters destroyed)",
            owners.len()
        );
    }

    /// `CLandBlock::init_static_objs`' first-load arm for block `b`
    /// (`crossing.md` §1.5 step 15): `makeObject` per LBI object and scenery
    /// object — `InitDefaults` queues the Setup's default script at `cur_time`
    /// (its first hook fires on the next static-animating step, `particles.md`
    /// §3.2) and admits the default anim (item SA1). The block's statics
    /// generation is the objects' lifetime: a block adopted from the worker
    /// that the registry already holds at that generation is a no-op.
    fn init_block_statics(&mut self, b: u32, now: f64) {
        let Some(lb) = self.scene.lscape.get(b).cloned() else {
            return;
        };
        if !lb.statics_init {
            return;
        }
        if let Some((gen, _)) = self.static_keys_by_block.get(&b) {
            if *gen == lb.statics_gen {
                return;
            }
            self.destroy_block_statics(b);
        }
        let mut owners: Vec<StaticOwner> = Vec::new();
        let (mut scripted, mut animated) = (0usize, 0usize);
        for (i, s) in lb.statics.iter().enumerate() {
            if s.placement.kind != StaticKind::Setup {
                continue;
            }
            let owner = StaticOwner::Land(b, lb.statics_gen, i);
            let (k, a) = self.admit_static(owner, s.placement.did.raw(), now);
            if k || a {
                owners.push(owner);
            }
            scripted += usize::from(k);
            animated += usize::from(a);
        }
        if !owners.is_empty() {
            self.static_keys_by_block
                .insert(b, (lb.statics_gen, owners));
        }
        println!(
            "effects: block {b:#06x} entered the core — init_static_objs: {} statics made, {scripted} play a default script, {animated} a default_anim — the static-animating list",
            lb.statics.len()
        );
    }

    /// `CEnvCell::init_static_objects`' first-load arm for the record `c`
    /// (`world/envcell.md` §3.6): `makeObject` per cell static, the same
    /// `InitDefaults`.
    fn init_cell_statics(&mut self, c: u32, now: f64) {
        let Some(rec) = self.dats.cells_ref().get(DataId::new(c)).cloned() else {
            return;
        };
        if self.static_keys_by_cell.contains_key(&c) {
            self.destroy_cell_statics(c);
        }
        let mut owners: Vec<StaticOwner> = Vec::new();
        let (mut scripted, mut animated) = (0usize, 0usize);
        for (i, s) in rec.statics.iter().enumerate() {
            if s.placement.kind != StaticKind::Setup {
                continue;
            }
            let owner = StaticOwner::Cell(c, i);
            let (k, a) = self.admit_static(owner, s.placement.did.raw(), now);
            if k || a {
                owners.push(owner);
            }
            scripted += usize::from(k);
            animated += usize::from(a);
        }
        if !owners.is_empty() {
            println!(
                "effects: cell {c:#010x} built — init_static_objects: {} statics made, {scripted} play a default script, {animated} a default_anim — the static-animating list",
                rec.statics.len()
            );
            self.static_keys_by_cell.insert(c, owners);
        }
    }

    /// `CEnvCell::Destroy` for the record `c`: each static through `leave_world`.
    fn destroy_cell_statics(&mut self, c: u32) {
        let Some(owners) = self.static_keys_by_cell.remove(&c) else {
            return;
        };
        let (removed, emitters) = self.destroy_static_owners(&owners);
        println!(
            "effects: cell {c:#010x} destroyed — {} static-animating entries removed ({removed} scripted, {emitters} emitters destroyed)",
            owners.len()
        );
    }

    /// The shared destroy body: the owners' entries, keys, scripts and
    /// emitters, gone; the emitters' device objects removed as ONE batch.
    fn destroy_static_owners(&mut self, owners: &[StaticOwner]) -> (usize, usize) {
        let gone: HashSet<StaticOwner> = owners.iter().copied().collect();
        // §3.18 item 6: a static-animating object leaves the list only with its
        // static (`CPhysicsObj::Destroy` → `RemoveStaticAnimatingObject`, a
        // swap-remove).
        let mut i = 0;
        while i < self.static_anims.len() {
            if gone.contains(&self.static_anims[i].owner) {
                self.static_anims.swap_remove(i);
            } else {
                i += 1;
            }
        }
        let mut changes: Vec<Change> = Vec::new();
        let mut removed = 0usize;
        for k in owners {
            self.static_listed.remove(k);
            if let Some(key) = self.static_effect_keys.remove(k) {
                self.static_owner_of.remove(&key);
                changes.extend(self.effects.object_left(key));
                removed += 1;
            }
        }
        let emitters = changes.len();
        self.apply_effect_changes(changes);
        (removed, emitters)
    }

    /// `CPhysicsObj::InitDefaults` for one STATIC (`particles.md` §3.1 item
    /// 3): the default anim (item SA1) and the default script, each joining
    /// `CPhysics::static_animating_objects`. Returns (scripted, animated).
    ///
    /// **Item SW4:** the owner joins the list ONCE, as one entry holding both halves
    /// (`CPhysics::AddStaticAnimatingObject`, §3.18 item 1); its effects record leaves the
    /// movers' walk for the list's.
    fn admit_static(&mut self, owner: StaticOwner, setup: u32, now: f64) -> (bool, bool) {
        if self.static_listed.contains(&owner) {
            let animated = self
                .static_anims
                .iter()
                .any(|e| e.owner == owner && e.anim.is_some());
            return (self.static_effect_keys.contains_key(&owner), animated);
        }
        let anim = self.static_anim_of(owner, setup, now);
        let mut fx = None;
        let scripted = match self.default_script_of(setup) {
            Some(script) => {
                self.static_key_next = self.static_key_next.wrapping_add(1);
                let key = STATIC_KEY_BASE | (self.static_key_next & 0xFFFF);
                self.static_effect_keys.insert(owner, key);
                self.static_owner_of.insert(key, owner);
                self.effects
                    .object_created(&mut self.dats.portal(), key, Some(script), now);
                fx = self.effects.objects.slot_of(key);
                if let Some(slot) = fx {
                    self.effects.objects.list_static(slot);
                }
                // Item SW3: its kept pose is built on the next sweep, once.
                self.owed_static_poses.push(key);
                true
            }
            None => false,
        };
        let animated = anim.is_some();
        if !animated && !scripted {
            return (false, false);
        }
        self.static_anims.push(StaticAnimEntry { owner, anim, fx });
        self.static_listed.insert(owner);
        if animated {
            self.push_static_anim_pose(self.static_anims.len() - 1);
        }
        (scripted, animated)
    }

    /// **Item SA2 — the effects registry's census**, for the crossing line: the
    /// scripted statics (`static_effect_keys`), the static-animating entries and
    /// the emitters of land statics, each split by the owner block's ring — the
    /// 3×3 CORE (the only blocks retail keeps statics in, `scenery.md` §3.2 /
    /// `cells.md` §3.8), the resident SQUARE outside it, or a block GONE from the
    /// table; then every emitter the effects world holds, the device particle
    /// objects and the parked emitters.
    pub fn effects_census(&self) -> String {
        let centre = self.scene.block_word;
        let ring = |b: u32| {
            if ac_world::lscape::block_detail_of(centre, b).is_full() {
                0
            } else if self.scene.lscape.contains(b) {
                1
            } else {
                2
            }
        };
        let mut keys = [0usize; 3];
        let mut emitters = [0usize; 3];
        let mut cell_keys = 0usize;
        for (o, key) in &self.static_effect_keys {
            match o {
                StaticOwner::Land(b, _, _) => {
                    let r = ring(*b);
                    keys[r] += 1;
                    if let Some(obj) = self.effects.objects.get(key) {
                        emitters[r] += obj.emitters.len();
                    }
                }
                StaticOwner::Cell(..) => cell_keys += 1,
            }
        }
        let mut anims = [0usize; 3];
        for e in self.static_anims.iter().filter(|e| e.anim.is_some()) {
            if let StaticOwner::Land(b, _, _) = e.owner {
                anims[ring(b)] += 1;
            }
        }
        let total_emitters: usize = self
            .effects
            .objects
            .values()
            .map(|o| o.emitters.len())
            .sum();
        format!(
            "scripted land statics {} (core {} / square {} / gone {}), cell statics {}; static-anims {} (core {} / square {} / gone {}); emitters on land statics {} (core {} / square {} / gone {}); emitters total {}, effect objects {}, particle objects {}, parked {}",
            keys.iter().sum::<usize>(),
            keys[0],
            keys[1],
            keys[2],
            cell_keys,
            anims.iter().sum::<usize>(),
            anims[0],
            anims[1],
            anims[2],
            emitters.iter().sum::<usize>(),
            emitters[0],
            emitters[1],
            emitters[2],
            total_emitters,
            self.effects.objects.len(),
            self.particle_objects.len(),
            self.parked_emitters.len(),
        )
    }

    /// **Item SA1 — `physics/animation.md` §3.18 item 1**: a STATIC whose Setup
    /// carries a `default_anim` joins `CPhysics::static_animating_objects` at
    /// build with its one node, frame 0, `update_time := now` — the same list, the
    /// same enumeration ([`static_animating_candidates`]) and the same owner key
    /// as the `default_script` half, for every residency alike (LBI, EnvCell,
    /// scenery). Item 4: it is posed on frame 0 from the start. Item SW4: the half, for
    /// [`Self::admit_static`]'s one entry.
    fn static_anim_of(
        &mut self,
        owner: StaticOwner,
        setup: u32,
        now: f64,
    ) -> Option<StaticAnimState> {
        let anim_did = self.default_anim_of(setup)?;
        let (s, _, _) = self.static_home(owner)?;
        let (frame, scale) = (s.placement.frame, s.scale);
        let mut parts: Vec<Frame> = s.parts.iter().map(|p| p.frame).collect();
        // Item MM4: the ANIM record off the one store (`world/memory.md` §3.2 S1: 20 / 80);
        // the entry's `Arc` is this static's link.
        let anim = {
            let d = self.dats.parts_mut();
            d.mesh_cache
                .animation(d.portal, DataId::new(anim_did))
                .ok()
                .flatten()
        };
        let Some(anim) = anim else {
            println!(
                "static-anim: setup {setup:#010x}: default_anim {anim_did:#010x} unreadable — not admitted"
            );
            return None;
        };
        let sa =
            crate::staticanim::StaticAnim::new(DataId::new(anim_did), anim, frame, scale, now)?;
        sa.pose(&mut parts);
        // Item CN1: no per-object admission line — the block's / the cell's one
        // `effects:` total names the count (`… N a default_anim`).
        Some(StaticAnimState { anim: sa, parts })
    }

    /// `dat/setup.md` §3's `default_anim_id` for a Setup, cached per DID.
    fn default_anim_of(&mut self, setup: u32) -> Option<u32> {
        if let Some(v) = self.default_anim_cache.get(&setup) {
            return *v;
        }
        let v = self
            .dats
            .portal()
            .setup(DataId::new(setup))
            .ok()
            .flatten()
            .and_then(|s| s.default_anim)
            .map(|d| d.raw())
            .filter(|d| *d != 0);
        self.default_anim_cache.insert(setup, v);
        v
    }

    /// `UpdatePartsInternal`'s result onto the device: the static's parts at
    /// their posed frames, through the SAME model arithmetic the scene builder
    /// baked them with (`convert::model_to_world_ac` with each part's own scale),
    /// into the per-draw matrix of every draw of the object. A landblock static
    /// (LBI or scenery) is object `index` of its block's statics piece; **item
    /// STANIM1 (U68)** — a cell (EnvCell) static is static `index` of its cell's
    /// objects, in the cells half's piece and in the building fragment holding
    /// the cell ([`crate::worldframe::WorldGpu::pose_cell_static`]).
    pub(crate) fn push_static_anim_pose(&self, at: usize) {
        let Some(e) = self.static_anims.get(at) else {
            return;
        };
        let Some(a) = e.anim.as_ref() else {
            return;
        };
        let Some((s, _, _)) = self.static_home(e.owner) else {
            return;
        };
        let parts: Vec<(Mat4, Mat4)> = a
            .parts
            .iter()
            .zip(&s.parts)
            .map(|(f, p)| {
                (
                    convert::model_to_world_ac(f, p.scale),
                    convert::model_rotation(f),
                )
            })
            .collect();
        let Some(g) = &self.gfx else { return };
        let origin = a.anim.frame.origin;
        match e.owner {
            StaticOwner::Land(block, _, index) => {
                g.world.pose_static(&g.queue, block, index, &parts, origin);
            }
            StaticOwner::Cell(cell, index) => {
                let Some(count) = self
                    .dats
                    .cells_ref()
                    .get(DataId::new(cell))
                    .map(|c| c.statics.len())
                else {
                    return;
                };
                g.world
                    .pose_cell_static(&g.queue, cell, (index, count), &parts, origin);
            }
        }
    }

    /// The owner's frames THIS tick (§3.14): a static's placement and part
    /// frames; a server object's uploaded part frames carried by the rigid
    /// move from its uploaded frame to its current one — the player's live
    /// position (the body follows the sweep every tick), a child of the
    /// player's the same move as the body, any other object its fresh entry
    /// frame. `CYpt` from the camera; the cell in view (§3.4.1: `IsInView` is
    /// the constant 1 for an EnvCell; a land cell's is the `in_view` word the
    /// last landscape draw wrote — item LV1, [`App::land_cell_in_view`], handed
    /// in as `cell_in_view` so a check can stand its own answer in).
    /// The live sources [`server_owner_pose`] and [`selection_position`] read —
    /// one builder, so the emitters and the selection indicator see one pose.
    pub fn owner_sources<'a>(&'a self, cell_in_view: &'a dyn Fn(u32) -> bool) -> OwnerSources<'a> {
        let me = self.session.player_id().map(|i| i.0).unwrap_or(0);
        let player = self.dyn_player.and_then(|(_, ucell, uframe)| {
            let p = self.body_position()?;
            let q = p.frame.quat();
            Some((
                ucell,
                uframe,
                p.objcell.raw(),
                Frame {
                    origin: p.frame.origin.to_array(),
                    quat: [q.w, q.x, q.y, q.z],
                },
            ))
        });
        OwnerSources {
            me,
            entries: &self.dyn_entries,
            uploaded: &self.dyn_uploaded,
            records: &self.dyn_records,
            motions: &self.motions,
            player,
            pre_d1_stranger_child_upload_pose: false,
            cell_in_view,
        }
    }

    /// **`CObjCell::IsInView` on a cell** (`render/particles.md` §3.4.1, item
    /// LV1): the constant 1 for an EnvCell (`CObjCell::IsInView`, `mov eax,1`);
    /// for a land cell the `in_view` word `LScape::draw_check_blocks` wrote on
    /// the last landscape draw (`world/cells.md` §3.8.2(k), `CLandCell::IsInView`
    /// reads `+0x104`) — `OUTSIDE` for a cell no draw has written yet (the
    /// constructor's 0) and for a cell outside the resident square.
    pub fn land_cell_in_view(&self, cell: u32) -> bool {
        cell_in_view_of(self.land_view.as_ref(), cell)
    }

    /// **Item SCALE1 — `CPhysicsObj::SetScaleInternal(v)` / `SetScaleStatic(v)` on `gid`**
    /// (`physics/animation.md` §3.4.3 row 12, §3.4.4 type 0; `physics/collision.md` A·R418
    /// "Where the scale actually goes"): ONE body for the hook's two arms (the immediate
    /// write and each tick of a ramp), in retail's order — `m_scale` (`+0x114`) := v, then
    /// `CPartArray::SetScaleInternal(Vector3(v, v, v))`.
    /// * `m_scale` is the directory's `KnownObject::scale` — the same field the create's
    ///   `set_description` wrote from `OBJSCALE` ([`crate::Session::set_object_scale`]), so
    ///   the create and the hook compose as two writes of one field, the last standing; every
    ///   reader of the object's scale (the dynamics snapshot, the shadow registration, the
    ///   `CreatureMode` clone's copy, the Setup lights, the range cylinder) reads it there.
    /// * The part array: the write's revision re-takes the snapshot, which re-composes the
    ///   KEPT record at the scale (`scene::recompose`: `CPartArray::scale`, every part's
    ///   `gfxobj_scale = default_scale[i] ⊙ v`, the part origins through `UpdateParts`'s
    ///   `Frame::combine`) and the device takes the re-composed parts — nothing re-read but
    ///   the Setup, no re-dress, no re-registration (A·R418: "setting a scale never
    ///   re-registers an object").
    /// * The collision reads `m_scale` (the transit spheres × `m_scale`, `GetRadius` /
    ///   `GetHeight`, the attack cone): the body this client pre-scales (`bodies::body_of`,
    ///   the ONE builder) is built again at v on whichever holds the object — a gravity body,
    ///   a tracked creature, a door, the player.
    pub(crate) fn set_object_scale(&mut self, gid: u32, scale: f32) {
        if !self.session.set_object_scale(gid, scale) {
            // No directory entry: a sky object's key or a static's (`04-DERIVED.md` U197).
            return;
        }
        let me = self.session.player_id().map(|i| i.0);
        if Some(gid) == me {
            if let Some(d) = self.driver.as_mut() {
                d.sim.obj.scale = scale;
                d.sim.obj.body = crate::bodies::body_of(self.player_setup.as_deref(), scale);
                if let Some(pa) = d.sim.obj.part_array.as_mut() {
                    pa.scale = scale;
                }
            }
        }
        {
            let d = self.dats.parts_mut();
            let mut records = crate::motions::Records {
                portal: d.portal,
                cache: d.mesh_cache,
            };
            self.motions.set_scale(&mut records, gid, scale);
        }
        let setup_id = self.session.object(gid).and_then(|o| o.setup_id);
        let dats = &mut self.dats;
        let mut setup = || {
            dats.setup(ac_types::DataId::new(setup_id?))
                .map(|s| (*s).clone())
        };
        self.bodies.set_scale(gid, scale, &mut setup);
        self.doors.set_scale(gid, scale);
    }

    /// **Item TEXV1 — `CPhysicsObj::SetTextureVelocity(u, v)` / `SetPartTextureVelocity(part,
    /// u, v)` on `gid`** (`physics/animation.md` §3.4.3 rows 23 / 24, §3.4.5; `render/sky.md`
    /// §3.6.2): neither writes the part — the owner's part array is walked, every part or
    /// the one, and each part's `gfxobj[0]->id` goes into `CPhysics::AddGfxVelocity`, the ONE
    /// process registry (`AtmosphereClock::gfx_velocities`): an existing entry's rate is
    /// replaced (its total kept), `(0, 0)` removes it, a new id appends at total 0. Two objects
    /// sharing a GfxObj share one scroll. An owner with no part array here registers nothing.
    pub(crate) fn set_texture_velocity(&mut self, gid: u32, part: Option<u32>, u: f32, v: f32) {
        let parts = self.owner_part_gfx(gid);
        let picked: Vec<DataId> = match part {
            None => parts,
            Some(p) => parts.get(p as usize).copied().into_iter().collect(),
        };
        for g in &picked {
            self.atmos.gfx_velocities.add(*g, u, v);
        }
        println!(
            "effects: texture velocity ({u}, {v}) on {gid:#010x}{}: {} GfxObj(s) {:?}",
            part.map_or(String::new(), |p| format!(" part {p}")),
            picked.len(),
            picked
                .iter()
                .map(|d| format!("{:#010x}", d.raw()))
                .collect::<Vec<_>>()
        );
    }

    /// An owner's part GfxObjs (`part→gfxobj[0]->id`, in part order): a sky object's
    /// (`GameSky`'s GfxObj or Setup), a static's placement parts, or a session object's
    /// record parts. Empty for an owner with no part array.
    fn owner_part_gfx(&mut self, key: u32) -> Vec<DataId> {
        if crate::play::skyfx::is_sky_key(key) {
            let Some(&serial) = self.sky_fx.serial_of.get(&key) else {
                return Vec::new();
            };
            let gfx = self
                .atmos
                .lscape_time
                .sky
                .objects
                .iter()
                .flatten()
                .find(|o| o.serial == serial)
                .map(|o| o.gfx);
            return match gfx {
                Some(g) => self.atmos.sky_part_gfx(&mut self.dats, g),
                None => Vec::new(),
            };
        }
        if let Some(&owner) = self.static_owner_of.get(&key) {
            return self
                .static_home(owner)
                .map(|(s, _, _)| s.parts.iter().map(|p| p.gfx).collect())
                .unwrap_or_default();
        }
        self.dyn_records
            .get(&key)
            .map(|r| r.inst.inst.parts.iter().map(|p| p.gfx).collect())
            .unwrap_or_default()
    }

    pub fn owner_pose(&self, key: u32) -> Option<OwnerPose> {
        let cam_cell = self.cam.cell;
        let cam_pos = self.cam.pos;
        let distance = |cell: u32, origin: [f32; 3]| {
            (get_block_offset(cam_cell, cell) + Vec3::from_array(origin) - cam_pos).length()
        };
        let in_view = |cell: u32| self.land_cell_in_view(cell);
        if let Some(&owner) = self.static_owner_of.get(&key) {
            // A static's frames are its placement's, read live off whichever
            // list holds it, expressed in its HOME cell's block
            // ([`App::static_home`]). §3.4.1: `IsInView` is the constant 1 for
            // an EnvCell, and a land cell's is the word the last landscape
            // draw wrote (item LV1).
            let (s, cell, shift) = self.static_home(owner)?;
            let at = |f: &Frame| Frame {
                origin: (Vec3::from_array(f.origin) + shift).to_array(),
                quat: f.quat,
            };
            let frame = at(&s.placement.frame);
            return Some(OwnerPose {
                cell,
                frame,
                parts: s.parts.iter().map(|p| at(&p.frame)).collect(),
                viewer_distance: distance(cell, frame.origin),
                // Item SW3: the static's cell never changes, so its `IsInView` is read off
                // the cell at the test, never copied here.
                cell_in_view: None,
            });
        }
        // The session's objects: ONE dispatch for every wielder (item D1),
        // shared with the check that stands two wielders side by side.
        let src = self.owner_sources(&in_view);
        server_owner_pose(&src, key, &distance)
    }

    /// **The cell a static's `CPhysicsObj` lives in** — `render/lighting.md`
    /// §3.4.5(b): both static creators call `add_obj_to_cell(cell, frame)` on
    /// "the EnvCell for a cell static, and for a landblock static the
    /// `CLandCell` that `get_landcell(adjust_to_outside(frame))` returns" — with
    /// the offset that re-expresses the placement's block-local frames in that
    /// cell's block (zero unless `adjust_to_outside` crossed into a neighbour).
    ///
    /// Items TD → SE1: a landblock static's `placement.cell` is its BLOCK id
    /// (`0xXXYYFFFF`, only the high word meaningful). An emitter object filed
    /// with that as its `objcell` is not an outdoor cell to `build_dyn_scene_in`
    /// (`is_outdoor_cell` is false for `0xFFFF`), so it was grouped as an
    /// interior object of a cell that does not exist and no pass drew it — no
    /// torch flame, no chimney smoke, no standing-stone haze. TD changed only
    /// `cells`; the object's own cell is what files it.
    pub(crate) fn static_home(
        &self,
        owner: StaticOwner,
    ) -> Option<(&ac_world::block::StaticInstance, u32, Vec3)> {
        match owner {
            StaticOwner::Land(block, statics_gen, i) => {
                let lb = self.scene.lscape.get(block)?;
                if lb.statics_gen != statics_gen {
                    return None;
                }
                let s = lb.statics.get(i)?;
                let outside =
                    frame_position(s.placement.cell, &s.placement.frame).outside_cell_id()?;
                let cell = self.scene.lscape.get_landcell(outside)?;
                Some((s, cell, get_block_offset(cell, s.placement.cell)))
            }
            StaticOwner::Cell(cell, i) => {
                let s = self
                    .dats
                    .cells_ref()
                    .get(DataId::new(cell))?
                    .statics
                    .get(i)?;
                Some((s, s.placement.cell, Vec3::ZERO))
            }
        }
    }

    /// What an emitter's device object is built and filed against.
    fn owner_upload(&self, key: u32) -> Option<OwnerUpload> {
        if let Some(&owner) = self.static_owner_of.get(&key) {
            // §3.3 (item SC1): the emitter is the static's CHILD, enters the
            // owner's cell and gets ONE shadow there — the cell the static's
            // creator passed to `add_obj_to_cell` ([`App::static_home`]),
            // whatever CELLARRAY the static's own draws were tagged with
            // (`envcell.md` §3.6 is the static's registration, not its
            // child's). `objcell` and `cells` are that one cell.
            let (s, cell, shift) = self.static_home(owner)?;
            return Some(OwnerUpload {
                objcell: cell,
                frame: Frame {
                    origin: (Vec3::from_array(s.placement.frame.origin) + shift).to_array(),
                    quat: s.placement.frame.quat,
                },
                cells: vec![cell],
            });
        }
        let e = self.dyn_entries.iter().find(|e| e.gid == key)?;
        // The parts are posed block-local to the UPLOADED cell (`owner_pose`),
        // so the emitter object is filed there too.
        let (objcell, frame) = self
            .dyn_uploaded
            .get(&key)
            .copied()
            .unwrap_or((e.objcell, e.frame));
        Some(OwnerUpload {
            objcell,
            frame,
            // §3.3 (item SC1): the owner's CURRENT cell — the entry's live
            // `objcell`, which the movers' arms keep current — not its
            // registration.
            cells: vec![e.objcell],
        })
    }

    /// The physics tick for every object with effects (§3.2's four callers,
    /// reduced to the one tick this client has), then every live emitter's
    /// parts onto the device. Runs after the pose writers so an emitter reads
    /// this frame's owner frames.
    pub fn tick_particles(&mut self) {
        if !self.world_up() {
            return;
        }
        self.follow_static_events();
        // Item WX3: the sky objects' `InitDefaults` (`render/particles.md` §3.10 item 1).
        self.sky_effects_diff();
        self.stages.mark("dyn-fx-diff");
        let described = self.apply_descriptions();
        // Item LE1: `set_state`'s LIGHTING edge and the `SetLightHook`s the last tick
        // ran — every frame, whatever the effects list holds.
        self.register_created_lights();
        // Item PD1: the words that ARRIVED since the last tick (`set_state`'s edges).
        let state_events = self.session.take_state_events();
        self.state_lighting_edges(&state_events);
        if self.effects.objects.is_empty() && self.static_anims.is_empty() {
            self.clear_sky_particles();
            return;
        }
        let now = self.now();
        // `PhysicsTimer::curr_time`: the frozen quantum — it advances only on a
        // frame the 30 Hz gate opened (`physics/frame.md` §3.4).
        //
        // Item CF1: and the tick itself runs ONLY on such a frame — `render/
        // particles.md` §3.2 ("every physics tick") and `render/camera.md` §3.7.1
        // item 3: the hooks' and the particles' writes are `CPhysics::UseTime`'s,
        // on the <= 30 Hz quantum, AFTER the camera's per-frame write. On a frame
        // with no sweep the camera's value is the one drawn.
        let physics = self.sweep_delta.is_some() || self.particle_phys_time == 0.0;
        if physics {
            // Item OD1: every record reads its owner's floor (U72) and `CLOAKED_PS`
            // (U73) as the directory has them — before the hooks write. Item PD1: on the
            // sweep the records are read on (`render/particles.md` §3.2), not per frame.
            self.sync_owner_terms();
            self.particle_phys_time = now;
            let phys_now = self.particle_phys_time;
            // **Item FT3 / SW3** — the owners' frames. A static's is KEPT (`owner_poses`): a
            // static never moves (§3.3 / §3.14 — the child's frame is set when its parent's
            // is), so it is built once, at its registration or the residency event (the owed
            // queue, normally empty), and nothing in it is read again here. Its
            // `ShouldDrawParticles` inputs — the cell's `in_view` word and the emitter
            // object's `CYpt` — are read in place by the test (§3.4.1, `SweepReads`).
            // Item SW4: the pose is written onto the owner's own record.
            if !self.owed_static_poses.is_empty() {
                let owed = std::mem::take(&mut self.owed_static_poses);
                for key in owed {
                    if !self.static_owner_of.contains_key(&key) {
                        continue;
                    }
                    match self.owner_pose(key) {
                        Some(p) => {
                            if let Some(o) = self.effects.objects.get_mut(&key) {
                                o.pose = Some(p);
                            }
                        }
                        None => self.owed_static_poses.push(key),
                    }
                }
            }
            // A session or sky object's frames are rebuilt (it moves on the sweep): the
            // resident dynamics (PF10's walk) and the sky objects — never a static's key.
            // Every mover's pose is this sweep's or none. (`sky_owner_pose` takes `&mut self`:
            // the keys first.)
            self.effects.clear_mover_poses();
            let movers: Vec<u32> = self
                .dyn_object_of
                .keys()
                .chain(self.sky_fx.serial_of.keys())
                .copied()
                .filter(|k| self.effects.objects.contains_key(k))
                .collect();
            for key in movers {
                // Item WX3: a sky object's frames are the sky's (§3.10 items 3–4).
                let pose = if crate::play::skyfx::is_sky_key(key) {
                    self.sky_owner_pose(key)
                } else {
                    self.owner_pose(key)
                };
                if let Some(o) = self.effects.objects.get_mut(&key) {
                    o.pose = pose;
                }
            }
            // Item EM2 / SW3 / SW4 (§3.4.2 arm 3): each emitter reads its OWN object's `CYpt`
            // as the last draw's first pass wrote it — `UpdateObjCell`'s value, never a
            // distance of the tick's own — as a field of the dynamics list, and its cell's
            // `in_view` as a field of the land view.
            let mut changes = Vec::new();
            {
                let cypts = self
                    .gfx
                    .as_ref()
                    .map_or(&[][..], |g| g.world.dynamic_measures());
                let reads = crate::particles::SweepReads {
                    cypts,
                    land_view: Some(self.land_view.as_ref()),
                };
                self.effects.begin_sweep();
                // **Item SA1 / SW4 — §3.18 item 2**: `CPhysics::UseTime`'s pass over
                // `static_animating_objects[0 … m_num)`, whole, in place, AFTER the object
                // loop, on a sweep the `MIN_QUANTUM` gate opened — no view, no distance, no
                // 96 m test. Per entry, `CPhysicsObj::animate_static_object`'s call set on the
                // owner's own record and nothing else (item 3; `render/particles.md` §3.4.2
                // step 1): the `default_anim` half's `CPartArray::Update` / `grotate` /
                // `UpdatePartsInternal` (`StaticAnim::step`, the parts' frames on the entry),
                // then the effects record's `UpdateScripts`, `UpdateParticles` and
                // `process_hooks` (`EffectsWorld::tick_static`). Its `cell != NULL` test: an
                // entry is listed only while its static exists (the destroy events, above,
                // remove it first), and an anim half is made only for a static whose home
                // cell answered. A stepped anim's parts reach the device after the walk
                // (nothing the walk reads is the device's).
                //
                // Item SW5: no portal lock on the walk. An owner reads the portal DAT only when
                // one of its hooks loads a record (its event), through the per-read handle
                // (`DatSlot`: the lock around that read alone, nothing held across a call).
                let mut posed: Vec<usize> = Vec::new();
                let portal = self.dats.parts_mut().portal;
                for i in 0..self.static_anims.len() {
                    let e = &mut self.static_anims[i];
                    let mut hooks = Vec::new();
                    if let Some(a) = e.anim.as_mut() {
                        if a.anim.step(now, &mut a.parts) == crate::staticanim::Stepped::Posed {
                            posed.push(i);
                        }
                        hooks = std::mem::take(&mut a.anim.hooks);
                    }
                    // **Item TEXV1 — §3.18 item 3:** the step's `process_hooks` runs EVERY hook
                    // the crossed frames queued on the owner, not the `SetOmegaHook` alone (the
                    // one the stepper applies itself): the rest go onto the owner's effects
                    // record — made here for a static with a `default_anim` and no
                    // `default_script` — and `tick_static` runs them below, in this same sweep,
                    // after the spin and the re-pose.
                    if !hooks.is_empty() {
                        let owner = e.owner;
                        let key = match self.static_effect_keys.get(&owner) {
                            Some(&k) => k,
                            None => {
                                self.static_key_next = self.static_key_next.wrapping_add(1);
                                let key = STATIC_KEY_BASE | (self.static_key_next & 0xFFFF);
                                self.static_effect_keys.insert(owner, key);
                                self.static_owner_of.insert(key, owner);
                                self.effects.object_created(portal, key, None, now);
                                key
                            }
                        };
                        self.effects.queue_anim_hooks(key, hooks);
                        if e.fx.is_none() {
                            e.fx = self.effects.objects.slot_of(key);
                            if let Some(slot) = e.fx {
                                self.effects.objects.list_static(slot);
                            }
                        }
                    }
                    if let Some(slot) = e.fx {
                        self.effects
                            .tick_static(portal, slot, now, phys_now, &reads, &mut changes);
                    }
                }
                self.effects
                    .tick_movers(portal, now, phys_now, &reads, &mut changes);
                self.effects.end_sweep();
                for i in posed {
                    self.push_static_anim_pose(i);
                }
            }
            // Item CR2: the land statics' creates as one line, not one each
            // (the per-emitter line stays for every other owner).
            let land_creates = changes
                .iter()
                .filter(|c| {
                    matches!(c, Change::EmitterCreated { gid, .. }
                        if matches!(self.static_owner_of.get(gid), Some(StaticOwner::Land(..))))
                })
                .count();
            self.apply_effect_changes(changes);
            if land_creates > 0 {
                println!(
                    "effects: {land_creates} emitters created on land statics this step — their scripts' first hooks (`particles.md` §3.2, the static-animating step after the create)"
                );
            }
        }
        // Item WX3: the sky emitters' slots for the sky passes (§3.10 item 4). Item RW5
        // (`render/pipeline.md` §3.10.9 (f) 5): written on the sweep, or when the viewer's
        // block — the carry's one moving input — changed; a frame builds no particle list.
        if physics || self.cam.cell >> 16 != self.sky_fx.drawn_block {
            self.update_sky_particle_draws();
        }
        self.arm_sky_key();
        self.stages.mark("dyn-fx-tick");
        // Item PD1: an emitter re-files with its owner's MOVE — a body moves on the sweep.
        if physics {
            self.refile_particle_objects();
            // Item DC1: a cell static's emitter follows its cell's residency on the
            // device. Item FT3: at the residency's event (`ChangePosition`, through
            // `maintain_objects`), not on every sweep; a create into a parked cell parks
            // at the create (`apply_effect_change`).
            if std::mem::take(&mut self.emitter_residency_due) {
                self.park_unreachable_cell_emitters();
            }
        }
        // PS5: the hooks' own writes — the body the bubble hides and fades back. Item
        // RW4: an appearance changes only on the sweep (the hooks, the owner terms) or
        // at its events (a description that arrived, a re-planned device list), so it
        // reaches the device then — never per frame (E6).
        if physics || described || self.nodraw_due {
            self.push_appearances();
        }
        // `CPhysicsObj::set_nodraw` (`collision.md` §3.14.5, item SF2). Item PD1: at its
        // events — a word that arrived, a re-planned device list, a sweep (a placement) —
        // never per frame.
        if !state_events.is_empty() || self.nodraw_due || physics {
            self.nodraw_due = false;
            self.push_state_nodraw();
        }
        // Item RW4 — `render/pipeline.md` §3.10.9 (f) 5: *"A frame writes only the W8
        // fields and the stamp"*; the particles' device writes are the ≤ 30 Hz sweep's
        // (`render/particles.md` §3.4.3). A frame with no sweep walks no emitter.
        if !physics {
            return;
        }
        // §3.6: every live part's frame, uniform scale and translucency; a free
        // slot, a culled emitter or `t == 1.0` is NoDraw.
        // Item PF1: the three per-frame lists are the App's reused scratch, not fresh heap.
        let (mut live, mut parts, mut visible) = std::mem::take(&mut self.particle_scratch);
        live.clear();
        // Item FT3: the emitters this sweep moved (`EffectsWorld::dirty`) — a frozen one is
        // not walked (`render/particles.md` §3.4.3 (4)).
        live.extend(self.effects.dirty.iter().copied());
        // Item EM2: the census — device re-poses this frame, emitters with a
        // drawn part, and the loop's own time.
        let t_pose = std::time::Instant::now();
        let mut reposed = 0usize;
        // **Item EM2 — the parts move only when the tick moves them** (`animation.md`
        // §3.18 item 2: `CPhysics::UseTime` walks the static-animating list once per
        // sweep, ≤ 30 Hz; `particles.md` §3.4.2 arms 5–7: a frozen emitter's parts
        // stay where they are). The device is written on a sweep frame, for the
        // emitters whose tick changed their parts (`pose_dirty`): the ones that
        // passed the test, and the one write of the tick that froze one. Before
        // EM2 every live emitter was re-posed on every frame (FP4 row 1).
        for &(gid, id) in &live {
            let Some(po) = self.particle_objects.get(&(gid, id)) else {
                continue;
            };
            let (object, slots) = (po.object, po.slots);
            let Some(e) = self
                .effects
                .objects
                .get(&gid)
                .and_then(|o| o.emitters.get(&id))
            else {
                continue;
            };
            if !e.pose_dirty() {
                continue;
            }
            particle_part_terms(e, slots, &mut parts, &mut visible);
            reposed += 1;
            // §3.3 / §3.14: the emitter object's own `m_position` follows its
            // parent every update — `envcell.md` §3.13.2.1(e)'s object anchor
            // (the FAR arm's distance and heading) is the emitter's LIVE
            // origin, never where it was built.
            let origin = e.frame.origin;
            let Some(g) = &mut self.gfx else { return };
            let (device, queue) = (g.device.clone(), g.queue.clone());
            // **Item FPS1:** the pose, the anchor and every part's draw state
            // in ONE device write. This was `pose_dynamic_exact` plus a
            // `set_dynamic_part_nodraw` and a `set_dynamic_part_translucency`
            // per mote — 1,500 `Queue::write_buffer` calls a frame in the
            // Holtburg meeting hall, at ~19 us each. The per-slot arithmetic is
            // unchanged; only the number of device calls is.
            g.world
                .set_dynamic_particle_frame(&device, &queue, object, &parts, origin, &visible);
        }
        let n_live = live.len();
        self.particle_scratch = (live, parts, visible);
        // Items EM2 / EM3: instruments (class D, the EM3 tooling row) — item RW4: only under
        // `--debug-log` (CI1), so nothing of theirs runs on the production path.
        if !crate::present_log::enabled() {
            return;
        }
        self.em2_frames += 1;
        if self.em2_frames % 240 == 0 {
            let (ticked, moved, frozen) = self.effects.last_tick;
            // The emitters with a drawn part, whatever this frame wrote.
            let drawing = self
                .effects
                .emitters()
                .filter(|(_, e)| !e.no_draw && e.slots().iter().flatten().any(|p| p.trans < 1.0))
                .count();
            println!(
                "effects tick (EM2): last sweep ticked {ticked} emitters ({moved} moved / emitted, {frozen} frozen); this sweep re-posed {reposed} device objects, {drawing} emitters drawing, {} live; re-pose loop {:.2} ms",
                n_live,
                t_pose.elapsed().as_secs_f64() * 1000.0
            );
        }
        self.em3_census();
    }

    /// **Item EM3 — an instrument (class D)**, reshaped by **item EC2**: every
    /// 2 s of wall time ONE total line (`effects census (EM3)`: live / frozen by
    /// arm / drawing), then one total line per block / cell whose counts changed
    /// since the last census. The per-emitter line (who owns it, where its device
    /// object is filed, the §3.4.1 test's inputs and verdict, the clocks
    /// `ShouldEmitParticle` / `StopEmitter` compare, the device object's draw
    /// state) prints only under `--debug-log` (CI1's flag), and then at most once
    /// per emitter per STATE CHANGE (its §3.4.1 arm or its drawing bit) — never a
    /// periodic re-print of an unchanged emitter. Before EC2 the per-emitter dump
    /// was unconditional: ~2,440 lines / ~210 ms every 2 s in the snow
    /// (`docs/audits/2026-10-04-density-frame-cost.md`). Prints only; decides
    /// nothing.
    // [DERIVED — tooling] Item EM3: an instrument (class D, not retail) — prints only.
    fn em3_census(&mut self) {
        let wall = std::time::Instant::now();
        if self
            .em3_last
            .is_some_and(|t| wall.duration_since(t).as_secs_f64() < 2.0)
        {
            return;
        }
        self.em3_last = Some(wall);
        let (now, phys_now) = (self.now(), self.particle_phys_time);
        let player = self.session.player_id().map(|i| i.0);
        let dump = crate::present_log::enabled();
        // Item EC2: the totals, by the emitter's home (block / cell), and the
        // per-emitter state this census saw.
        let mut groups: HashMap<Em3Group, Em3Totals> = HashMap::new();
        let mut seen: HashMap<(u32, u32), (u8, bool)> = HashMap::new();
        let mut changed: Vec<(u32, u32)> = Vec::new();
        let mut total = Em3Totals::default();
        for (gid, e) in self.effects.emitters() {
            let class = em3_class(e);
            let drawing = !e.no_draw && e.slots().iter().flatten().any(|p| p.trans < 1.0);
            let group = match self.static_owner_of.get(&gid) {
                Some(StaticOwner::Land(b, _, _)) => Em3Group::Block(*b),
                Some(StaticOwner::Cell(c, _)) => Em3Group::Cell(*c),
                None if crate::play::skyfx::is_sky_key(gid) => Em3Group::Sky,
                None if Some(gid) == player => Em3Group::Player,
                None => match self.dyn_entries.iter().find(|d| d.gid == gid) {
                    Some(d) if d.objcell & 0xFFFF >= 0x100 => Em3Group::Cell(d.objcell),
                    Some(d) => Em3Group::Block(d.objcell >> 16),
                    None => Em3Group::Unlisted,
                },
            };
            groups.entry(group).or_default().add(class, drawing);
            total.add(class, drawing);
            let key = (gid, e.id);
            seen.insert(key, (class, drawing));
            if dump && self.em3_seen.get(&key) != Some(&(class, drawing)) {
                changed.push(key);
            }
        }
        println!(
            "effects census (EM3): {} emitters — {}; clock now {now:.3} phys {phys_now:.3}{}",
            seen.len(),
            total.describe(),
            if dump {
                format!("; {} emitter(s) changed state", changed.len())
            } else {
                String::new()
            }
        );
        // One line per block / cell whose totals moved (a home that emptied prints
        // its zero line once).
        let mut homes: Vec<&Em3Group> = groups.keys().chain(self.em3_groups.keys()).collect();
        homes.sort();
        homes.dedup();
        for home in homes {
            let (before, after) = (self.em3_groups.get(home), groups.get(home));
            if before == after {
                continue;
            }
            println!(
                "effects census (EM3): {home}: {}",
                after.copied().unwrap_or_default().describe()
            );
        }
        self.em3_groups = groups;
        if dump {
            for (gid, id) in changed {
                if let Some(e) = self
                    .effects
                    .objects
                    .get(&gid)
                    .and_then(|o| o.emitters.get(&id))
                {
                    let line = self.em3_emitter_line(gid, e, player, now, phys_now);
                    println!("{line}");
                }
            }
        }
        self.em3_seen = seen;
    }

    /// Item EM3's per-emitter line (the dump's body), for one emitter.
    fn em3_emitter_line(
        &self,
        gid: u32,
        e: &crate::particles::ParticleEmitter,
        player: Option<u32>,
        now: f64,
        phys_now: f64,
    ) -> String {
        {
            let kind = match self.static_owner_of.get(&gid) {
                Some(StaticOwner::Land(b, _, i)) => format!("land-static {b:#06x}#{i}"),
                Some(StaticOwner::Cell(c, i)) => format!("cell-static {c:#010x}#{i}"),
                None if crate::play::skyfx::is_sky_key(gid) => "sky".to_string(),
                None if Some(gid) == player => "player".to_string(),
                None => match self.dyn_entries.iter().find(|d| d.gid == gid) {
                    Some(d) => format!("server setup {:#010x}", d.setup),
                    None => "unlisted".to_string(),
                },
            };
            let (owner_cell, setup) = match self.static_owner_of.get(&gid) {
                Some(&o) => self
                    .static_home(o)
                    .map_or((0, 0), |(s, cell, _)| (cell, s.placement.did.raw())),
                None => (
                    self.dyn_entries
                        .iter()
                        .find(|d| d.gid == gid)
                        .map_or(0, |d| d.objcell),
                    0,
                ),
            };
            let (dist, from_cypt, in_view) = e.em3_test;
            // §3.4.1's test, arm by arm, as `ParticleEmitter::update` ran it.
            let state = if e.examination {
                "LIVE (examination)".to_string()
            } else if !e.degraded_out {
                "LIVE".to_string()
            } else {
                let mut why = Vec::new();
                // Item CN1: the emitter object's `CYpt` is `FLT_MAX` until a draw of
                // an in-view cell writes it (`particles.md` §3.4.2) — a sentinel, not a
                // distance, and the line says so.
                if from_cypt && dist == f32::MAX {
                    why.push("not in view: CYpt never written by a draw".to_string());
                } else if dist > e.degrade_distance {
                    why.push(format!(
                        "distance {} {dist:.1} > degrade {:.1}",
                        if from_cypt { "CYpt" } else { "owner-cam" },
                        e.degrade_distance
                    ));
                }
                if !in_view {
                    why.push("cell_in_view=false".to_string());
                }
                format!("FROZEN ({})", why.join(" + "))
            };
            let drawing = !e.no_draw && e.slots().iter().flatten().any(|p| p.trans < 1.0);
            let (created, last_emit) = e.em3_clock();
            let po = self.particle_objects.get(&(gid, e.id));
            let device = match (po, &self.gfx) {
                (Some(po), Some(g)) => {
                    let c = g
                        .world
                        .dynamics
                        .as_ref()
                        .and_then(|d| d.em3_object_census(po.object));
                    match c {
                        Some(c) => format!(
                            "object {} filed {:?}: mode {} level {} obj-CYpt {} admit-cell {:#010x}; slots {} filed {} admitted {} nodraw {} level-hidden {} billboard {} want-facing {} lw1-kept {} device-facing {} EDGE-ON {} (drawn says facing {})",
                            po.object,
                            po.cells.iter().map(|c| format!("{c:#010x}")).collect::<Vec<_>>(),
                            c.mode,
                            c.level,
                            if c.obj_cypt == f32::MAX { "FLT_MAX".to_string() } else { format!("{:.1}", c.obj_cypt) },
                            c.admit_cell,
                            c.slots,
                            c.filed,
                            c.admitted,
                            c.nodraw,
                            c.level_hidden,
                            c.billboard,
                            c.want_facing,
                            c.lw1_kept,
                            c.device_facing,
                            c.edge_on,
                            c.edge_on_drawn_says_facing
                        ),
                        None => format!("object {} not in the dynamics renderer", po.object),
                    }
                }
                (None, _) => "no device object".to_string(),
                (_, None) => "no gfx".to_string(),
            };
            let o = e.frame.origin;
            format!(
                "effects emitter (EM3): {:#010x} on {gid:#010x} [{kind}] owner-cell {owner_cell:#010x} setup {setup:#010x} origin [{:.3} {:.3} {:.3}] sprite {:#010x} info {:#010x}; {state}; drawing {}; parts {}/{} emitted {} stopped {}; clock now {now:.3} phys {phys_now:.3} created {created:.3} last-emit {last_emit:.3} birthrate {:.3}; {device}",
                e.id,
                o[0],
                o[1],
                o[2],
                e.sprite(),
                e.info.did.raw(),
                if drawing { "yes" } else { "no" },
                e.num_particles(),
                e.max_particles(),
                e.total_emitted(),
                e.is_stopped(),
                e.info.birthrate,
            )
        }
    }

    /// `CPhysicsObj::set_hidden`'s step 2 (`world/portalspace.md` §8.1.2) — the
    /// arrival bubble, for the player and for every other character in view alike.
    ///
    /// The object's OWN `PhysicsScriptTable` (`phstable_id`, `PhysicsDesc` field 7)
    /// is asked for `PS_Hidden` going in and `PS_UnHide` coming out, both at
    /// intensity **1.0** — the client's own constant, nothing on the wire chooses
    /// it — and the answer goes through `play_script_internal`, the one script
    /// queue. §8.1.2 is explicit that an object **with no table does nothing**, so
    /// this returns rather than inventing a default.
    ///
    /// Steps 1, 3 and 4's bit writes (the word, the children's `NODRAW_PS`, the
    /// collision swap) are the tree's, done before the notice reached here; step 4's
    /// two sweeps — `report_collision_end(1)` before the clear going in,
    /// `report_collision_start` in the re-arm arm going out — run on the object's
    /// physics body, which holds the collision table they walk (§8.1.2a (2),
    /// `physics/collision.md` §3.7.1; item TOUCH1, [`App::set_hidden_collisions`]).
    /// Step 5 builds nothing, and A·R182 measured why rather than leaving it open
    /// (§8.1.2a): `hide_object` / `unhide_object` edit none of the cell's lists — they
    /// are a detection notice to a `voyeur_table` that can never have a subscriber.
    pub fn set_hidden(&mut self, gid: u32, hidden: bool, word: u32) {
        let which = if hidden { "PS_Hidden" } else { "PS_UnHide" };
        let now = self.now();
        // §8.1.2 step 4 on the body — before step 6 and the script below, as retail
        // orders 4 before 6 (the script, step 2, shares nothing with the table).
        self.set_hidden_collisions(gid, hidden, word);
        // §8.1.2 step 6 (A·R182): BOTH arms of `set_hidden` call
        // `CPartArray::RemoveLinkAnimations` — the queued links dropped through
        // `MotionTableManager`, every pending motion reported cut short. Item
        // C1 gave the PLAYER that queue; item C4 every other creature
        // (`acre::motions`).
        if Some(gid) == self.session.player_id().map(|i| i.0) {
            if let Some(mi) = self
                .driver
                .as_mut()
                .and_then(|d| d.sim.obj.motion_interp.as_mut())
            {
                mi.remove_link_animations();
            }
        } else {
            self.motions.remove_link_animations(gid);
        }
        let table_did = self
            .session
            .objects()
            .find(|o| o.gid.0 == gid)
            .and_then(|o| o.phstable_id)
            .filter(|d| *d != 0);
        let Some(table_did) = table_did else {
            println!(
                "set_hidden: t={now:.3} {gid:#010x} {which} — the object carries no PhysicsScriptTable; nothing plays (§8.1.2 step 2)"
            );
            return;
        };
        let script = {
            let (records, portal) = (&mut self.effects.records, &mut self.dats.portal());
            hidden_script(records, portal, table_did, hidden)
        };
        let Some(script) = script else {
            println!(
                "set_hidden: t={now:.3} {gid:#010x} {which} — table {table_did:#010x} answers INVALID_DID at intensity 1.0"
            );
            return;
        };
        println!(
            "set_hidden: t={now:.3} {gid:#010x} {which} — table {table_did:#010x} → script {:#010x}",
            script.raw()
        );
        self.effects
            .play_script(&mut self.dats.portal(), gid, script.raw(), now);
    }

    /// **Item TOUCH1 — `set_hidden`'s step 4 on the object's physics body**
    /// (`world/portalspace.md` §8.1.2, §8.1.2a (2)): the player's body or a tracked
    /// creature's takes the incoming word and runs the collision swap with its two
    /// sweeps ([`ac_physics::object::PhysicsObj::set_hidden_collisions`]); the
    /// table's partners are resolved through the directory (`CObjectMaint::GetObjectA`)
    /// before the call. An object with no body here has no table: nothing.
    fn set_hidden_collisions(&mut self, gid: u32, hidden: bool, word: u32) {
        let me = self.session.player_id().map(|i| i.0);
        let ids = if Some(gid) == me {
            self.driver
                .as_ref()
                .map_or_else(Vec::new, |d| d.sim.obj.collision_table_ids())
        } else {
            self.motions.collision_table_ids(gid)
        };
        let states: HashMap<u32, u32> = ids
            .iter()
            .filter_map(|id| {
                crate::play::world::session_object_state(&self.session, *id).map(|s| (*id, s))
            })
            .collect();
        let mut resolve = |id: u32| states.get(&id).copied();
        if Some(gid) == me {
            if let Some(d) = self.driver.as_mut() {
                d.sim.obj.set_hidden_collisions(hidden, word, &mut resolve);
            }
            self.log_player_collision_reports("set_hidden");
        } else {
            self.motions
                .set_hidden_collisions(gid, hidden, word, &mut resolve);
        }
    }

    /// **Item CF1 — `CPhysicsObj::SetTranslucencyHierarchical(obj, v)`**
    /// (`render/camera.md` §3.7.1 items 2 and 4), for ANY object.
    ///
    /// Item 2: the RECORD (`+0xB4`) through the object's own ObjDesc floor (`+0xB8`)
    /// and down its parts — [`Appearance::set_translucency_internal`], the very body
    /// the hook's `process_fp_hook` writes, so the two compose as last writer (item
    /// 3). The floor is read, never written here.
    ///
    /// Item 4: then ITSELF on every child with the RAW `v` — each child floors on its
    /// own value. A child is anything parented to the object: a wielded item (the
    /// tree's child list) or a particle-emitter object (`render/particles.md` §3.3's
    /// `SetParenting`, held here under its owner); no type test, and the recursion
    /// reaches an emitter under a wielded item.
    ///
    /// [`Appearance::set_translucency_internal`]: crate::particles::Appearance::set_translucency_internal
    pub fn set_translucency_hierarchical(&mut self, gid: u32, v: f32) {
        let owner = self.session.owner_terms(gid);
        let o = self.effects.objects.entry(gid).or_default();
        o.appearance.owner = owner;
        o.appearance.set_translucency_internal(v);
        for e in o.emitters.values_mut() {
            e.set_translucency_internal(v);
        }
        let children: Vec<u32> = self
            .session
            .inventory()
            .get(gid)
            .map(|n| n.children.iter().map(|c| c.id).collect())
            .unwrap_or_default();
        for child in children {
            self.set_translucency_hierarchical(child, v);
        }
    }

    /// Item OD2 — every object a `0xF745` / `0xF7DB` (re)built since the last frame
    /// ([`crate::Session::take_described`]) takes `set_description`'s translucency run
    /// ([`crate::particles::EffectsWorld::set_description`]) — an `0xF7DB` rebuilds, so
    /// its record and parts start again from the new floor (`render/camera.md` §3.7.1
    /// item 2 (f)). An object not yet in the dynamics snapshot takes it when it enters
    /// ([`App::effects_diff`]), the same body. Runs before the hooks write.
    fn apply_descriptions(&mut self) -> bool {
        let mut any = false;
        for gid in self.session.take_described() {
            if self.dyn_entries.iter().any(|e| e.gid == gid) {
                let owner = self.session.owner_terms(gid);
                self.effects.set_description(gid, owner);
                any = true;
            }
        }
        any
    }

    /// Item OD1 — each effects record's owner terms from the directory
    /// ([`crate::Session::owner_terms`]): the ObjDesc floor the appliers wrote (U72)
    /// and the state word's `CLOAKED_PS` (U73). One source, read before every write.
    fn sync_owner_terms(&mut self) {
        // Item PF10: the terms are the SESSION object's (U72 / U73); a static
        // has none — its record keeps the default it was built with. Walk the
        // resident dynamics, not every emitter's owner (`particles.md` §3.4.2
        // item 7: nothing per frame for the frozen 2,300).
        let gids: Vec<u32> = self
            .dyn_object_of
            .keys()
            .copied()
            .filter(|g| self.effects.objects.contains_key(g))
            .collect();
        for gid in gids {
            let owner = self.session.owner_terms(gid);
            self.effects.set_owner(gid, owner);
        }
    }

    /// `CPhysicsObj::set_state`'s `NODRAW` edge → `set_nodraw` (`physics/collision.md`
    /// §3.14.5, item SF2): every part of the object's OWN part array drawn or not by the
    /// word's `NODRAW_PS` — the object stays in the scene (its emitters, and a `PS_Explode`
    /// after the SetState, keep their anchor and draw) and its children are not walked
    /// (`world/inventory.md` [A8]). So a landed bolt vanishes where it hit while its effect
    /// plays. Each frame after [`App::push_appearances`], so the word wins over the hooks'
    /// per-part bits while it is set; a cleared word hands the bit back to them.
    fn push_state_nodraw(&mut self) {
        let mut now_set = std::collections::HashSet::new();
        for (&gid, &object) in &self.dyn_object_of {
            let nodraw = self
                .session
                .inventory()
                .get(gid)
                .is_some_and(|n| n.state & ac_inventory::NODRAW_PS != 0)
                // Item RC1: a creature whose create placement failed has no cell —
                // not drawn until its next `0xF748` places it (`remote-objects.md` §3.5).
                || self.motions.unplaced(gid);
            if nodraw {
                now_set.insert((gid, object));
            }
        }
        let Some(g) = self.gfx.as_mut() else { return };
        let Some(parts_of) = g.world.dynamics.as_ref().map(|d| {
            now_set
                .iter()
                .map(|&(gid, o)| (gid, o, d.object_part_count(o)))
                .collect::<Vec<_>>()
        }) else {
            return;
        };
        for &(gid, object, parts) in &parts_of {
            for part in 0..parts {
                g.world.set_dynamic_part_nodraw(object, part, true);
            }
            if self.state_nodraw.insert(gid) {
                println!("set_nodraw: {gid:#010x} NODRAW_PS set — its {parts} part(s) not drawn");
            }
        }
        let cleared: Vec<u32> = self
            .state_nodraw
            .iter()
            .copied()
            .filter(|gid| !parts_of.iter().any(|(g2, _, _)| g2 == gid))
            .collect();
        for gid in cleared {
            self.state_nodraw.remove(&gid);
            if let Some(&object) = self.dyn_object_of.get(&gid) {
                let parts = g
                    .world
                    .dynamics
                    .as_ref()
                    .map_or(0, |d| d.object_part_count(object));
                for part in 0..parts {
                    g.world.set_dynamic_part_nodraw(object, part, false);
                }
            }
            // The hooks' own bits come back on the next `push_appearances`.
            self.appearance_pushed.insert(gid);
        }
    }

    /// Every object's animated appearance onto the device: each part's translucency
    /// and its NoDraw bit (`physics/animation.md` §3.4.4's per-tick writes →
    /// `render/particles.md` §3.6's per-part draw state).
    ///
    /// Runs after the hook pass, so a body vanishing takes the `v == 1.0` ⇒ NoDraw
    /// arm in the SAME frame its `TransparentHook` fired, and a body fading back
    /// shows this tick's ramp value. An object is pushed while its appearance is
    /// non-default and **once more** when it returns to the default — otherwise the
    /// last non-default values would stay on the device for ever.
    ///
    /// Luminosity and diffusion are not pushed here: they take `partlight`'s channel
    /// (the part's one material state, which the selection blink also writes — last
    /// write wins), through [`Self::forward_hook_lighting`] → `world_lights` →
    /// `push_world_lights` (`animation.md` §3.4.4, `sky.md` §3.6.1, item LG1). No
    /// `LuminousHook` or `DiffuseHook` ships in either portal (§3.4.6).
    fn push_appearances(&mut self) {
        // Item PF10: an appearance is pushed to a DEVICE object; only the
        // resident dynamics have one — the same set the old walk kept after its
        // `continue`, without the pass over every static's record.
        let gids: Vec<(u32, usize)> = self
            .dyn_object_of
            .iter()
            .filter(|(g, _)| self.effects.objects.contains_key(g))
            .map(|(g, o)| (*g, *o))
            .collect();
        // Item FX3: `hook_lighting` is the physics object's part-light state, pruned
        // once — at the teardown (`ObjectTornDown`, with `world_lights`, FX1) — never
        // per frame.
        for (gid, object) in gids {
            let parts = match self.gfx.as_ref().and_then(|g| g.world.dynamics.as_ref()) {
                Some(d) => d.object_part_count(object),
                None => return,
            };
            if parts == 0 {
                continue;
            }
            self.effects.resize_parts(gid, parts);
            let Some(a) = self.effects.appearance(gid) else {
                continue;
            };
            let lit: Vec<(f32, f32)> = a.parts.iter().map(|p| (p.luminosity, p.diffuse)).collect();
            self.forward_hook_lighting(gid, &lit);
            let Some(a) = self.effects.appearance(gid) else {
                continue;
            };
            let default = a.is_default();
            if default && !self.appearance_pushed.contains(&gid) {
                continue;
            }
            let terms: Vec<(f32, bool)> = a
                .parts
                .iter()
                .map(|p| (p.translucency, p.no_draw))
                .collect();
            let Some(g) = &mut self.gfx else { return };
            let (device, queue) = (g.device.clone(), g.queue.clone());
            push_part_terms(&mut g.world, &device, &queue, object, &terms);
            if default {
                self.appearance_pushed.remove(&gid);
            } else {
                self.appearance_pushed.insert(gid);
            }
        }
    }

    /// **Item LG1 (U39)** — a world object's hook types 3–6 into its ONE part-light
    /// state, [`App::world_lights`], through [`crate::partlight::forward_hook_lighting`]
    /// (the body a `CreatureMode` clone's take too, item CLONE2): the 3D view's blink
    /// and a hook write the same fields, the last write winning. `push_world_lights`
    /// takes the result to the device in the same frame. The object's light state is
    /// made only when a hook pair changed.
    fn forward_hook_lighting(&mut self, gid: u32, lit: &[(f32, f32)]) {
        let last = self.hook_lighting.entry(gid).or_default();
        last.resize(lit.len(), (0.0, 1.0));
        if last.as_slice() == lit {
            return;
        }
        let light = self.world_lights.entry(gid).or_default();
        if crate::partlight::forward_hook_lighting(last, lit, light) {
            self.world_lights_dirty.push(gid);
        }
    }

    /// Apply one [`Change`]: build or drop an emitter's device object.
    /// **Item CR2** — one event's changes as one device batch: every
    /// `EmitterDestroyed` drops its particle object through
    /// `remove_dynamics_set` (one unreferenced-device scan for the batch, not
    /// one per emitter); everything else through [`Self::apply_effect_change`].
    pub fn apply_effect_changes(&mut self, changes: Vec<Change>) {
        let mut objects: Vec<usize> = Vec::new();
        for c in changes {
            match c {
                Change::EmitterDestroyed { gid, id } if !crate::play::skyfx::is_sky_key(gid) => {
                    self.parked_emitters.remove(&(gid, id));
                    if let Some(po) = self.particle_objects.remove(&(gid, id)) {
                        objects.push(po.object);
                    }
                }
                other => self.apply_effect_change(other),
            }
        }
        if !objects.is_empty() {
            if let Some(g) = &mut self.gfx {
                g.world.remove_dynamics_set(&objects);
            }
            self.refresh_player_family();
        }
    }

    pub fn apply_effect_change(&mut self, c: Change) {
        // Item SN2: a sound hook plays at its owner — a sky object's too.
        if let Change::Sound { gid, sound } = c {
            self.play_hook_sound(gid, sound);
            return;
        }
        // Item TEXV1: hook 23 / 24 — the owner's part GfxObjs into the one registry (a sky
        // object's too: the same `AddGfxVelocity` as `GameSky::MakeObject`'s).
        if let Change::TextureVelocity { gid, part, u, v } = c {
            self.set_texture_velocity(gid, part, u, v);
            return;
        }
        // Item SCALE1: hook type 0 — the owner's `m_scale`, its part array and its collision
        // body (a sky key has no directory entry: `04-DERIVED.md` U197).
        if let Change::Scale { gid, scale } = c {
            self.set_object_scale(gid, scale);
            return;
        }
        // Item WX3: a sky object's emitter is filed in the SKY cell (§3.10 item 3).
        let owner = match &c {
            Change::EmitterCreated { gid, .. } | Change::EmitterDestroyed { gid, .. } => *gid,
            Change::Sound { gid, .. }
            | Change::PartShadow { gid, .. }
            | Change::TextureVelocity { gid, .. }
            | Change::Scale { gid, .. } => *gid,
        };
        if crate::play::skyfx::is_sky_key(owner) {
            self.sky_effect_change(c);
            return;
        }
        match c {
            Change::EmitterCreated {
                gid,
                id,
                sprite,
                max_particles,
            } => {
                // Item DC1: an emitter created while its cell static's cell is
                // parked waits parked (`park_unreachable_cell_emitters`).
                let parked = self
                    .static_owner_of
                    .get(&gid)
                    .and_then(|o| o.cell())
                    .is_some_and(|c| {
                        !self.scene.lscape.contains(c >> 16)
                            && !self
                                .scene
                                .indoor
                                .as_ref()
                                .is_some_and(|i| i.cells.contains(&c))
                    });
                if parked {
                    self.parked_emitters
                        .insert((gid, id), (sprite, max_particles));
                    return;
                }
                if let Some(po) = self.upload_particle_object(gid, id, sprite, max_particles) {
                    // Item CR2: a land static's emitter is counted on the
                    // step's one line (768 lines a crossing cost 75–85 ms).
                    let land_static =
                        matches!(self.static_owner_of.get(&gid), Some(StaticOwner::Land(..)));
                    if !land_static {
                        let e = self
                            .effects
                            .objects
                            .get(&gid)
                            .and_then(|o| o.emitters.get(&id));
                        // PS2e: the owner's frame the emitter captures — its
                        // quaternion and yaw — so a live reading can be set beside
                        // the retail create (`particles.md` §3.8.1's table).
                        let owner_q = self.owner_pose(gid).map(|p| p.frame.quat);
                        let owner_yaw = owner_q
                            .map(|q| (2.0 * q[3].atan2(q[0])).to_degrees().rem_euclid(360.0));
                        println!(
                            "effects: emitter {id:#x} on {gid:#010x} part {} offset {:?}: sprite {sprite:#010x}, {max_particles} parts, degrade {:.1} m; owner frame quat {owner_q:?} yaw {owner_yaw:?}°",
                            e.map_or(-2, |e| e.part_index),
                            e.map(|e| e.offset.origin).unwrap_or([0.0; 3]),
                            e.map_or(0.0, |e| e.degrade_distance)
                        );
                    }
                    self.particle_objects.insert((gid, id), po);
                    self.refresh_player_family();
                }
            }
            Change::Sound { .. } | Change::TextureVelocity { .. } | Change::Scale { .. } => {}
            // Item RW1 — `render/particles.md` §3.4 / §3.6: the emitter's own emit
            // (`AddPartToShadowCells`) or kill (`RemovePartFromShadowCells`) — the one slot
            // joins or leaves the object's shadow cells; nothing else is re-filed.
            Change::PartShadow {
                gid,
                id,
                slot,
                entered,
            } => {
                if let (Some(po), Some(g)) = (self.particle_objects.get(&(gid, id)), &mut self.gfx)
                {
                    g.world.set_dynamic_part_shadowed(po.object, slot, entered);
                }
            }
            Change::EmitterDestroyed { gid, id } => {
                self.parked_emitters.remove(&(gid, id));
                if let Some(po) = self.particle_objects.remove(&(gid, id)) {
                    if let Some(g) = &mut self.gfx {
                        g.world.remove_dynamics(po.object);
                    }
                    self.refresh_player_family();
                }
            }
        }
    }

    /// The live registration's family list, after an emitter of the player's
    /// (or of a wielded child's) was built or dropped — `pose_player_body`
    /// refreshes it only on a move.
    fn refresh_player_family(&self) {
        if let Some(g) = &self.gfx {
            g.world.set_player_children(&self.player_family_objects());
        }
    }

    /// `ParticleEmitter::SetInfo` → `makeParticleObject(max_particles)` (§3.3),
    /// on the device: `max_particles` parts that all carry the sprite's GfxObj,
    /// filed in the owner's cell(s), every part NoDraw until the tick poses it.
    /// The sprite's degrade record gives the emitter its `degrade_distance`.
    pub fn upload_particle_object(
        &mut self,
        gid: u32,
        id: u32,
        sprite: u32,
        max_particles: u32,
    ) -> Option<ParticleObject> {
        let owner = self.owner_upload(gid)?;
        self.particle_gid_next = self.particle_gid_next.wrapping_add(1);
        let key = PARTICLE_GID_BASE | (self.particle_gid_next & 0xFFFF);
        let indoor = self.scene.indoor.clone();
        let (built, degrade) = match particle_dyn_scene(
            &mut self.dats,
            &owner,
            sprite,
            max_particles,
            key,
            indoor.as_ref(),
            Some(&self.scene.buildings),
        ) {
            Ok(b) => b,
            Err(e) => {
                println!("particle emitter {gid:#010x}/{id:#x}: {e}");
                return None;
            }
        };
        self.effects.set_degrade_distance(gid, id, degrade);
        let g = self.gfx.as_mut()?;
        let (device, queue) = (g.device.clone(), g.queue.clone());
        let object = g.world.add_dynamics(&device, &queue, &built.scene);
        // Item SW3: the emitter's own object (`physobj`) — `ShouldDrawParticles` reads its
        // `CYpt` there, in place.
        self.effects.bind_object(gid, id, object);
        // §3.3: the emitter object carries `PARTICLE_EMITTER_PS` — §3.13.2.1(e)
        // measures its knee against `particle_distance_2dsq`.
        g.world.set_dynamic_particle(object, true);
        let slots = max_particles.max(1) as usize;
        for part in 0..slots {
            g.world.set_dynamic_part_nodraw(object, part, true);
        }
        // Item RW1 — `makeParticleObject`'s slots are null until an emit fills one
        // (`render/pipeline.md` §3.10.9 (f) 4: an emitter's dead slots are in no cell list):
        // every slot leaves the cell lists, then the slots ALREADY live (a re-upload of a
        // parked emitter, or the create's initial particles) rejoin. Later emits / kills
        // arrive as the tick's `PartShadow` changes.
        g.world.unshadow_dynamic_parts(object);
        let live: Vec<usize> = self
            .effects
            .objects
            .get(&gid)
            .and_then(|o| o.emitters.get(&id))
            .map(|e| {
                e.slots()
                    .iter()
                    .enumerate()
                    .filter(|(_, p)| p.is_some())
                    .map(|(i, _)| i)
                    .collect()
            })
            .unwrap_or_default();
        // Item FX14 — `render/particles.md` §3.3 step 3 / §3.4.2 step 3: the object is filed
        // in its cell from its creation (`set_dynamic_particle` above) and measured there from
        // the next pass, at its OWN origin — the child's frame the tick composed (the owner
        // ⊕ the hook offset). A frozen emitter's device object is never re-posed (FT3: only
        // the sweep that froze it writes it, and that sweep ran before this upload), so the
        // upload carries the frame and the part terms the tick left.
        let (mut parts, mut terms) = (Vec::new(), Vec::new());
        let origin = self
            .effects
            .objects
            .get(&gid)
            .and_then(|o| o.emitters.get(&id))
            .map(|e| {
                particle_part_terms(e, slots, &mut parts, &mut terms);
                e.frame.origin
            });
        let g = self.gfx.as_mut()?;
        for part in live {
            g.world.set_dynamic_part_shadowed(object, part, true);
        }
        if let Some(origin) = origin {
            g.world
                .set_dynamic_particle_frame(&device, &queue, object, &parts, origin, &terms);
        }
        Some(ParticleObject {
            object,
            slots,
            sprite,
            max_particles,
            // `particles.md` §3.3: ONE shadow, in the owner's cell (item SC1).
            cells: owner.cells,
            // Item FX18: `particle_dyn_scene` grouped it by the upload's `objcell`.
            group: cell_group(owner.objcell),
        })
    }

    /// Is `gid` the player or a child hanging off the player? Their emitters
    /// ride the LIVE registration (`set_player_children`), like the sword.
    pub fn in_player_family(&self, gid: u32) -> bool {
        let me = self.session.player_id().map(|i| i.0).unwrap_or(0);
        gid == me
            || self
                .dyn_entries
                .iter()
                .any(|e| e.gid == gid && e.attach.is_some_and(|a| a.parent == me))
    }

    /// `physics/animation.md` §3.14 / `particles.md` §3.3: everything that
    /// hangs off the player's body and is re-celled with it on every move —
    /// the wielded children AND every emitter object of the player's or of
    /// one of those children. What `set_player_children` gets.
    pub fn player_family_objects(&self) -> Vec<usize> {
        // **Item SC1:** the family's emitter objects are NOT in this list any
        // more. `particles.md` §3.3 gives an emitter object ONE shadow, in the
        // owner's cell — `recalc_cross_cells` takes the `PARTICLE_EMITTER_PS`
        // arm — so it is never consulted by the parent's whole registration;
        // [`Self::refile_particle_objects`] re-cells it to the player's live
        // cell each tick instead. Filing the frost under the body's two cells
        // let the FARTHER cell draw it, a building's flush drained it, and the
        // nearer cell's terrain painted over it: PT1's cut at the seam.
        self.dyn_player_children.clone()
    }

    /// §3.3: an emitter object enters its owner's cell and is re-celled with
    /// it (`change_cell` recurses into children), and `recalc_cross_cells`
    /// gives it **one** shadow, in that cell — so every emitter whose owner
    /// moved cells is re-filed under the owner's ONE cell (item SC1; the
    /// owner's whole registration was PT1's cut). The player's family follows
    /// the player's live cell; a static's owner never moves.
    fn refile_particle_objects(&mut self) {
        // Item LF4: no body before the player's create — no particle objects either.
        let Some(live_cell) = self.body_position().map(|p| p.objcell.raw()) else {
            return;
        };
        let mut moves: Vec<((u32, u32), Vec<u32>)> = Vec::new();
        // Item PF10: an emitter re-files with its OWNER's move, and only a
        // session object moves — walk the resident dynamics' emitters, not every
        // particle object (the old walk skipped every static's after a lookup).
        let keys: Vec<(u32, u32)> = self
            .dyn_object_of
            .keys()
            .filter_map(|g| self.effects.objects.get(g).map(|o| (*g, o)))
            .flat_map(|(g, o)| o.emitters.keys().map(move |id| (g, *id)))
            .collect();
        for (gid, id) in keys {
            let Some(po) = self.particle_objects.get(&(gid, id)) else {
                continue;
            };
            if self.static_owner_of.contains_key(&gid) {
                continue;
            }
            let want = if self.in_player_family(gid) {
                vec![live_cell]
            } else {
                let Some(owner) = self.owner_upload(gid) else {
                    continue;
                };
                owner.cells
            };
            // Item FX18: and in that cell's group — a filing whose group is another
            // cell's (an upload or a regroup elsewhere) is not yet the one cell.
            let group = want.first().map_or(po.group, |&c| cell_group(c));
            if want != po.cells || group != po.group {
                moves.push(((gid, id), want));
            }
        }
        if moves.is_empty() {
            return;
        }
        let Some(g) = &mut self.gfx else { return };
        let queue = g.queue.clone();
        for (key, cells) in moves {
            if let Some(po) = self.particle_objects.get_mut(&key) {
                // Item FX18 — §3.3 / §3.6: the object (and its live particles) leave
                // every list of the old cell and enter the ONE new cell's. Within a group
                // only the holding list moves (`set_object_cells`); across groups the
                // whole filing does (`regroup_object`, RG1's body) — `set_object_cells`
                // keeps the old group, which filed the emitter in its old room too.
                let group = cells.first().map_or(po.group, |&c| cell_group(c));
                if group == po.group {
                    g.world.set_dynamic_cells(po.object, &cells);
                } else {
                    g.world
                        .regroup_dynamics(&queue, &[po.object], group, &cells);
                }
                po.cells = cells;
                po.group = group;
            }
        }
    }

    /// **Item DC1 — a cell static's emitter while its cell is parked.**
    /// `world/cells.md` §3.8: a block that falls off the square is
    /// `CLandBlock::release_all`'d — `release_objs`, `CEnvCell::release_visible`,
    /// then `DBObj::Release`, which PARKS it (with its cells) on the cache's free
    /// list rather than destroying it. A cell static's `CPhysicsObj` therefore
    /// outlives the crossing (`world/envcell.md` §3.6, HL2) and its scripts keep
    /// their place, but its cell is in no visible table and nothing draws it. The
    /// device keeps no slot for what cannot be drawn: the emitter's object is
    /// removed while its cell is not resident (its block not in the square and
    /// not the indoor frame's) and rebuilt when it is — the `EffectsWorld`
    /// emitter itself is untouched. Without this a teleport left the departed
    /// world's torches on the device a world away (`render/camera.md` §3.13).
    fn park_unreachable_cell_emitters(&mut self) {
        let resident = |app: &App, cell: u32| {
            app.scene.lscape.contains(cell >> 16)
                || app
                    .scene
                    .indoor
                    .as_ref()
                    .is_some_and(|i| i.cells.contains(&cell))
        };
        let park: Vec<(u32, u32)> = self
            .particle_objects
            .keys()
            .filter(|(gid, _)| {
                self.static_owner_of
                    .get(gid)
                    .and_then(|o| o.cell())
                    .is_some_and(|c| !resident(self, c))
            })
            .copied()
            .collect();
        for key in park {
            if let Some(po) = self.particle_objects.remove(&key) {
                // Item SW3: unbound while parked; rebound at the upload that brings it back.
                // Item MM1 (0): its `CYpt` persists across the park.
                let last = self
                    .gfx
                    .as_ref()
                    .and_then(|g| g.world.dynamic_cypt(po.object));
                self.effects.unbind_object(key.0, key.1, last);
                if let Some(g) = &mut self.gfx {
                    g.world.remove_dynamics(po.object);
                }
                self.parked_emitters
                    .insert(key, (po.sprite, po.max_particles));
            }
        }
        let back: Vec<((u32, u32), (u32, u32))> = self
            .parked_emitters
            .iter()
            .filter(|((gid, id), _)| {
                self.effects
                    .objects
                    .get(gid)
                    .is_some_and(|o| o.emitters.contains_key(id))
                    && self
                        .static_owner_of
                        .get(gid)
                        .and_then(|o| o.cell())
                        .is_some_and(|c| resident(self, c))
            })
            .map(|(k, v)| (*k, *v))
            .collect();
        // An emitter that ended while parked has nothing to come back for.
        self.parked_emitters.retain(|(gid, id), _| {
            self.effects
                .objects
                .get(gid)
                .is_some_and(|o| o.emitters.contains_key(id))
        });
        for ((gid, id), (sprite, max)) in back {
            self.parked_emitters.remove(&(gid, id));
            if let Some(po) = self.upload_particle_object(gid, id, sprite, max) {
                self.particle_objects.insert((gid, id), po);
            }
        }
    }

    /// **Item MM1 (0)** — before a whole-list rebuild replaces the renderer: each emitter
    /// keeps its object's `CYpt` (`particles.md` §3.4.2 step 3 — the field persists).
    /// Runs at the rebuild only.
    pub fn keep_particle_cypts(&mut self) {
        let Some(g) = &self.gfx else { return };
        for (&(gid, id), po) in &self.particle_objects {
            let last = g.world.dynamic_cypt(po.object);
            self.effects.unbind_object(gid, id, last);
        }
    }

    /// After a whole-list rebuild (`set_dynamics` replaced the renderer) every
    /// emitter object is gone from the device: build them again.
    pub fn reupload_particle_objects(&mut self) {
        let keys: Vec<((u32, u32), ParticleObject)> = self.particle_objects.drain().collect();
        for ((gid, id), po) in keys {
            // Item SW3: the old object is gone with the renderer; the upload rebinds. Item
            // MM1 (0): its `CYpt` was kept before the renderer went ([`Self::keep_particle_cypts`]).
            self.effects.unbind_object(gid, id, None);
            if let Some(np) = self.upload_particle_object(gid, id, po.sprite, po.max_particles) {
                self.particle_objects.insert((gid, id), np);
            }
        }
    }

    /// **Item FLAME1** — `render/particles.md` §3.3 step 3 / `physics/animation.md` §3.14:
    /// an emitter object is its owner's child and leaves the world with it (the dynamics
    /// Leave parks it); when the owner is in the dynamics list again (a re-wield), each of
    /// its parked emitters still alive is rebuilt against the owner's fresh upload — the way
    /// [`Self::park_unreachable_cell_emitters`] brings a static's back — so it follows the
    /// owner again. Runs at the list's add and after a whole rebuild's maps are set, never per frame.
    /// **Item FLAME2**: a key leaves `parked_emitters` only when its upload returns an object —
    /// a failed upload stays parked for the owner's next add. No default script is replayed: a
    /// wield is `set_parent` on the existing object, which keeps its emitters (§3.1, §3.3 step 3).
    pub fn unpark_dynamic_emitters(&mut self) {
        let back: Vec<((u32, u32), (u32, u32))> = self
            .parked_emitters
            .iter()
            .filter(|((g, id), _)| {
                self.dyn_object_of.contains_key(g)
                    && self
                        .effects
                        .objects
                        .get(g)
                        .is_some_and(|o| o.emitters.contains_key(id))
            })
            .map(|(k, v)| (*k, *v))
            .collect();
        for ((gid, id), (sprite, max)) in back {
            if let Some(po) = self.upload_particle_object(gid, id, sprite, max) {
                self.parked_emitters.remove(&(gid, id));
                self.particle_objects.insert((gid, id), po);
            }
        }
    }
}

/// `physics/animation.md` §3.4.4's per-tick part writes for ONE object onto the
/// device — `CPhysicsPart::SetTranslucency` (`render/particles.md` §3.6) and the
/// part's `draw_state & 1` — the body `App::push_appearances` runs for every
/// object with effects, and the one a check drives.
///
/// The translucency write also clears/sets the slot's NoDraw from `t >= 1.0`;
/// the part's own bit is written after it, because a part NoDraw'd by the
/// `v == 1.0` arm keeps its FIELD untouched (§3.6.1 gate (b)) and the two can
/// therefore disagree.
pub fn push_part_terms(
    world: &mut crate::worldframe::WorldGpu,
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    object: usize,
    terms: &[(f32, bool)],
) {
    for (part, (t, no_draw)) in terms.iter().enumerate() {
        world.set_dynamic_part_translucency(device, queue, object, part, *t);
        world.set_dynamic_part_nodraw(object, part, *no_draw);
    }
}

/// `PhysicsScriptTable::GetScript(PS_Hidden | PS_UnHide, 1.0)` off an object's own
/// table (`world/portalspace.md` §8.1.2 step 2, `dat/particles.md` §3.3).
///
/// The intensity is the client's own **1.0** in both directions; `None` is
/// `INVALID_DID` — the key is absent, or every `mod` in its ladder is smaller — and
/// the caller plays nothing. The App's one body for it, and a check's.
pub fn hidden_script(
    records: &mut crate::particles::ParticleRecords,
    reader: &mut dyn crate::particles::RecordReader,
    table_did: u32,
    hidden: bool,
) -> Option<DataId> {
    let key = if hidden { PS_HIDDEN } else { PS_UNHIDE };
    records
        .table(reader, table_did)
        .and_then(|t| t.get_script(key, 1.0))
}

/// `ParticleEmitter::SetInfo` → `makeParticleObject(max_particles)` (§3.3) as
/// a dynamics-list scene: one hidden object of `max_particles` parts that all
/// carry the sprite's GfxObj (its degrade record with it), filed under the
/// owner's ONE current cell (`OwnerUpload::cells`; §3.3: `recalc_cross_cells`
/// gives the emitter object one shadow, in the cell it entered — item SC1),
/// keyed `key`. Returns the scene and the sprite's
/// `degrade_distance` (`GetMaxDegradeDistance`, 100 m without a record). The
/// one builder behind the App's upload AND the parity check's device object.
/// §3.6: one emitter's pool as its hidden object's part poses and draw terms — every live
/// part's frame, uniform scale and translucency; a free slot, a culled emitter or `t == 1.0` is
/// NoDraw. The one body for the world's emitters and a `CreatureMode` viewport's (item DE1).
pub fn particle_part_terms(
    e: &crate::particles::ParticleEmitter,
    slots: usize,
    parts: &mut Vec<(Mat4, Mat4)>,
    visible: &mut Vec<(bool, f32)>,
) {
    parts.clear();
    visible.clear();
    for slot in e.slots().iter().take(slots) {
        match slot {
            Some(p) if !e.no_draw && p.trans < 1.0 => {
                parts.push((
                    convert::model_to_world_ac(&p.frame, [p.scale; 3]),
                    convert::model_rotation(&p.frame),
                ));
                visible.push((true, p.trans));
            }
            _ => {
                parts.push((Mat4::IDENTITY, Mat4::IDENTITY));
                visible.push((false, 1.0));
            }
        }
    }
}

pub fn particle_dyn_scene(
    dats: &mut crate::scene::Dats,
    owner: &OwnerUpload,
    sprite: u32,
    max_particles: u32,
    key: u32,
    indoor: Option<&crate::scene::IndoorFrame>,
    buildings: Option<&crate::buildings::BuildingScene>,
) -> Result<(crate::scene::DynScene, f32), String> {
    let placement = StaticPlacement {
        did: DataId::new(sprite),
        kind: StaticKind::GfxObj,
        cell: owner.objcell,
        frame: owner.frame,
    };
    let base = {
        let d = dats.parts_mut();
        d.mesh_cache.instantiate(d.portal, &placement)
    }
    .map_err(|e| e.to_string())?;
    let part0 = base.parts.first().ok_or("the sprite has no part")?.clone();
    let degrade = max_degrade_distance(part0.degrade.as_deref());
    let mut inst = base;
    inst.parts = (0..max_particles.max(1)).map(|_| part0.clone()).collect();
    let entry = DynEntry {
        gid: key,
        setup: sprite,
        placement: 0,
        frame: owner.frame,
        scale: 1.0,
        objcell: owner.objcell,
        cells: owner.cells.clone(),
        desc: None,
        attach: None,
        // A sprite carries no physics BSP: the sphere arm, as before (BW2).
        state: 0,
    };
    let dyn_inst = DynInstance {
        gid: key,
        inst,
        parts: Vec::new(),
    };
    let built = build_dyn_scene_in(
        dats,
        &[dyn_inst],
        std::slice::from_ref(&entry),
        indoor,
        buildings,
        None,
        None, // LT2c player_pos: no viewer light in this gate
        &[],  // TP1b: this gate places one object and no lit neighbours
    )?;
    Ok((built, degrade))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The rigid move: a part instantiated 1 m ahead of a body uploaded at the
    /// origin facing +Y is, after the body moved to (10, 0, 0) and turned 90°
    /// left, 1 m along the body's new forward (−X) from (10, 0, 0).
    #[test]
    fn a_part_frame_moves_with_its_body() {
        let up = Frame {
            origin: [0.0; 3],
            quat: [1.0, 0.0, 0.0, 0.0],
        };
        let part = Frame {
            origin: [0.0, 1.0, 0.0],
            quat: [1.0, 0.0, 0.0, 0.0],
        };
        let q = Quat::from_rotation_z(std::f32::consts::FRAC_PI_2);
        let now = Frame {
            origin: [10.0, 0.0, 0.0],
            quat: [q.w, q.x, q.y, q.z],
        };
        let m = move_part_frame(&up, &now, &part);
        let o = Vec3::from_array(m.origin);
        assert!((o - Vec3::new(9.0, 0.0, 0.0)).length() < 1e-5, "{o}");
        assert!((quat_of(&m) * Vec3::Y - (q * Vec3::Y)).length() < 1e-5);
        // Identity move: the part is where it was uploaded.
        let same = move_part_frame(&up, &up, &part);
        assert_eq!(same.origin, part.origin);
    }
}

/// Item EC2: an emitter's home for the EM3 totals — the owner block or cell of a
/// static's emitter, a dynamic's `objcell` (its block outdoors, its cell indoors),
/// the sky, the player, or an emitter the lists do not name.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Em3Group {
    Block(u32),
    Cell(u32),
    Sky,
    Player,
    Unlisted,
}

impl std::fmt::Display for Em3Group {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Em3Group::Block(b) => write!(f, "block {b:#06x}"),
            Em3Group::Cell(c) => write!(f, "cell {c:#010x}"),
            Em3Group::Sky => f.write_str("sky"),
            Em3Group::Player => f.write_str("player"),
            Em3Group::Unlisted => f.write_str("unlisted"),
        }
    }
}

/// Item EC2: one home's counts — by §3.4.1 arm (`em3_class`) and drawing.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Em3Totals {
    /// Indexed by [`em3_class`]: 0 LIVE, 1 FROZEN by distance, 2 FROZEN never
    /// drawn (the `FLT_MAX` CYpt sentinel, CN1 (8)), 3 FROZEN by `cell_in_view`.
    by_class: [usize; 4],
    drawing: usize,
}

impl Em3Totals {
    fn add(&mut self, class: u8, drawing: bool) {
        self.by_class[usize::from(class)] += 1;
        self.drawing += usize::from(drawing);
    }
    fn describe(&self) -> String {
        let [live, dist, never, cell] = self.by_class;
        format!(
            "{} emitters: {live} live, {} frozen ({dist} distance, {never} never drawn, {cell} cell out of view), {} drawing",
            live + dist + never + cell,
            dist + never + cell,
            self.drawing
        )
    }
}

/// Item EC2: the §3.4.1 arm the emitter's last `update` took, as its EM3 record
/// (`em3_test`) shows it — 0 LIVE (an examination object included), 1 FROZEN by
/// distance, 2 FROZEN with a CYpt no draw ever wrote (`FLT_MAX`, CN1 (8)), 3
/// FROZEN by the cell's `IsInView` alone.
fn em3_class(e: &crate::particles::ParticleEmitter) -> u8 {
    let (dist, from_cypt, _in_view) = e.em3_test;
    if e.examination || !e.degraded_out {
        0
    } else if from_cypt && dist == f32::MAX {
        2
    } else if dist > e.degrade_distance {
        1
    } else {
        3
    }
}

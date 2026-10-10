//! **`--debug-line`** — two or three lines of small HUD text that make a
//! screenshot carry the numbers a lane needs, and the **screenshot sidecar**
//! that carries them whether or not the lines are drawn.
//!
//! # Why
//!
//! The tavern screenshots (roadmap *"Three render defects the camera sweep
//! unmasked"*) carried retail's `/loc` and nothing else: not the camera's cell,
//! not which §3.11 arm placed the eye, not the frame kind or the walk's seed.
//! The one defect that survived — a bare-sky half — only appears under an
//! interactive camera state a scripted orbit never reaches, so the next picture
//! of it has to BE the measurement. `AC_FRAME_REPORT=1` (2e7904a) printed most of
//! these to a console nobody photographs; its fields are built here now, so the
//! console and the HUD read ONE source.
//!
//! # What it is not
//!
//! Retail draws nothing like this. It is a developer flag, OFF by default, drawn
//! LAST over the composed HUD in screen space, and it takes no part in the world
//! pass. With the flag off [`apply`] is a no-op and the HUD is byte-identical —
//! `cargo xtask parity debug-line` asserts both halves.
//!
//! # The three lines
//!
//! 1. **`/loc`**, in retail's exact format ([`Loc`]'s `Display`):
//!    `0xA9B40164 [118.135704 36.003963 94.005005] 0.798755 0.000000 0.000000 0.601656`.
//! 2. **The camera** ([`camera_line`]): the eye's cell and block-local position
//!    in `/loc`'s own format, the look quaternion, which §3.11 arm placed it
//!    ([`crate::worldframe::SweepState`]), the distance to the nearest polygon of
//!    its cell, then the plan: frame kind, the walk's seed, the point-in-cell
//!    answer, the cells drawn, the landscape guard, §4.3 (g)'s depth clear and
//!    whether the device holds the scene's landscape generation.
//! 3. **Timing and motion** ([`motion_line`]): fps over one second, the last
//!    frame's ms, the sim's step count; the player's `style`, interpreted
//!    `forward_command`@`forward_speed`, `run_rate`, velocity, contact, and its
//!    sequence (`curr_anim`, `frame_number`, the node, `first_cyclic`); the same
//!    motion fields for the selected object; the build's short sha.
//!
//! Field names are the specs' own: `physics/movement.md` §3.3/§3.4
//! (`style`, `forward_command`, `forward_speed`, `run_rate`) and
//! `physics/animation.md` §3.5 (`curr_anim`, `frame_number`, `first_cyclic`).

use ac_physics::collide::{Landscape, NPolyWalk};
use ac_types::position::{get_block_offset, is_outdoor_cell, Position};
use ac_types::{DataId, LandcellId};
use ac_ui::text::{raster_line, FontAtlas};
use glam::Vec3;

use crate::panels::vivid::{BoundingBox, SelectionSphere, TargetOnScreen};
use crate::residency::Landscapes;
use crate::scene::{CpuScene, Dats};
use crate::worldframe::{self, FramePlan, SweepState, Viewer};

/// The build this binary is: the short sha, `+dirty` when the client tree
/// differed from it at build time (`build.rs`).
pub const BUILD: &str = concat!(env!("ACRE_BUILD_SHA"), env!("ACRE_BUILD_DIRTY"));

/// Item PUB3: the client's version line, `acre <semver> (<sha>[+dirty])` — the workspace's
/// `[workspace.package] version` (`CARGO_PKG_VERSION`) and [`BUILD`]. Printed by `--version`
/// and by the `@version` chat reply (`ui/chat.md` §2.1 row 101's `%s`).
pub const VERSION: &str = concat!(
    "acre ",
    env!("CARGO_PKG_VERSION"),
    " (",
    env!("ACRE_BUILD_SHA"),
    env!("ACRE_BUILD_DIRTY"),
    ")"
);

/// The developer line's font, `0x40000000` (this client's own overlay, not retail's — `world/memory.md`
/// S12.1 item 3; a Text naming no font draws in the seed `0x40000002`, item UM5).
pub const FONT: u32 = 0x4000_0000;
/// White ink with a black outline: legible over sky, grass and a HUD fill.
pub const INK: u32 = 0xFFFF_FFFF;
pub const OUTLINE: u32 = 0xFF00_0000;
/// The gutter left of the lines and the gap under the status bar, px.
pub const MARGIN: i32 = 4;
/// The status toolbar's window id (`ui/panels.md` §6.12) — the lines sit under it.
pub const STATUS_WINDOW: u32 = 12;

// -------------------------------------------------------------------------------------
// /loc
// -------------------------------------------------------------------------------------

/// A position in retail's `/loc` form: the cell, the BLOCK-LOCAL origin, and
/// the quaternion as `w x y z`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Loc {
    pub cell: u32,
    pub origin: [f32; 3],
    pub quat: [f32; 4],
}

impl Loc {
    /// A `/loc` IS a `Position` — the cell and the block-local origin, which
    /// is what retail prints and what this client holds (`camera.md` §3.13).
    pub fn from_position(p: &Position) -> Loc {
        let q = p.frame.quat();
        Loc {
            cell: p.objcell.raw(),
            origin: p.frame.origin.to_array(),
            quat: [q.w, q.x, q.y, q.z],
        }
    }

    /// The `Position` this `/loc` names, verbatim. A quaternion that does not
    /// parse as a rotation keeps the origin and takes the identity.
    pub fn position(&self) -> Position {
        let [w, x, y, z] = self.quat;
        let o = Vec3::from(self.origin);
        Position::new(
            LandcellId(self.cell),
            ac_types::frame::Frame::new(o, ac_types::frame::Quat::new(w, x, y, z))
                .unwrap_or_else(|| ac_types::frame::Frame::from_origin(o)),
        )
    }

    /// The origin as the viewer Frame `convert::view_from_world` takes —
    /// block-local, quaternion verbatim.
    pub fn frame(&self) -> ac_dat::setup::Frame {
        ac_dat::setup::Frame {
            origin: self.origin,
            quat: self.quat,
        }
    }

    /// The heading as this client's radian yaw — `App::player_yaw`'s formula
    /// over the quaternion's forward.
    pub fn yaw(&self) -> f32 {
        let [w, x, y, z] = self.quat;
        let fwd = glam::Quat::from_xyzw(x, y, z, w) * Vec3::Y;
        (-fwd.x).atan2(fwd.y)
    }

    /// Parse `/loc`'s text back: `0xCELL [x y z] w x y z`.
    pub fn parse(s: &str) -> Result<Loc, String> {
        let flat = s.replace(['[', ']'], " ");
        let t: Vec<&str> = flat.split_whitespace().collect();
        if t.len() != 8 {
            return Err(format!("/loc: want `0xCELL [x y z] w x y z`, got {s:?}"));
        }
        let hex = t[0].trim_start_matches("0x").trim_start_matches("0X");
        let cell =
            u32::from_str_radix(hex, 16).map_err(|e| format!("/loc cell {:?}: {e}", t[0]))?;
        let f = |i: usize| -> Result<f32, String> {
            t[i].parse::<f32>()
                .map_err(|e| format!("/loc field {i} {:?}: {e}", t[i]))
        };
        Ok(Loc {
            cell,
            origin: [f(1)?, f(2)?, f(3)?],
            quat: [f(4)?, f(5)?, f(6)?, f(7)?],
        })
    }
}

/// `-0.000000` is not a number retail prints.
fn z(v: f32) -> f32 {
    if v == 0.0 {
        0.0
    } else {
        v
    }
}

impl std::fmt::Display for Loc {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let [x, y, zz] = self.origin;
        let [qw, qx, qy, qz] = self.quat;
        write!(
            f,
            "{:#010X} [{:.6} {:.6} {:.6}] {:.6} {:.6} {:.6} {:.6}",
            self.cell,
            z(x),
            z(y),
            z(zz),
            z(qw),
            z(qx),
            z(qy),
            z(qz)
        )
    }
}

// -------------------------------------------------------------------------------------
// line 2 — the camera and the plan
// -------------------------------------------------------------------------------------

/// Everything line 2 prints. Plain data, filled by the window
/// (`App::debug_lines`) and by the offline replay alike.
#[derive(Debug, Clone, PartialEq)]
pub struct CameraFields {
    /// The drawn eye in `/loc` form: its cell, block-local position, look.
    pub eye: Loc,
    /// `SmartBox::viewer_cell` — the sweep's `curr_cell`; `None` before the
    /// first sweep and on §3.11's snap arm.
    pub sweep_cell: Option<u32>,
    /// Which §3.11 arm placed the eye; `None` for a PLACED camera (a replay).
    pub sweep: Option<SweepState>,
    /// Distance from the eye to the nearest physics polygon of its cell.
    pub contact: Option<f32>,
    /// `worldframe::viewer_cell` — the position's own answer.
    pub point_cell: u32,
    pub indoor: bool,
    pub seed: u32,
    pub drawn: usize,
    pub resident: usize,
    pub order: Vec<u32>,
    pub guard: String,
    pub depth_clear: bool,
    pub landscape_gen: u64,
    /// Whether the device holds `landscape_gen`; `None` with no device.
    pub held: Option<bool>,
    /// **Item CI1** — the last scene upload's error, while it stands (`None` offline).
    pub upload_error: Option<String>,
    pub blocks: usize,
    pub terrain_vertices: usize,
    pub doorways: usize,
    pub seen_outside: bool,
}

impl CameraFields {
    /// The plan's half, from the plan and the scene it was taken over.
    #[allow(clippy::too_many_arguments)]
    pub fn of(
        plan: &FramePlan,
        scene: &CpuScene,
        eye: Loc,
        sweep_cell: Option<u32>,
        sweep: Option<SweepState>,
        contact: Option<f32>,
        point_cell: u32,
        held: Option<bool>,
    ) -> CameraFields {
        CameraFields {
            eye,
            sweep_cell,
            sweep,
            contact,
            point_cell,
            indoor: plan.indoor,
            seed: plan.start_cell,
            drawn: plan.drawn_cells,
            resident: plan.resident_cells,
            order: plan
                .cell_clip
                .as_ref()
                .map(|c| c.order().to_vec())
                .unwrap_or_default(),
            guard: format!("{:?}", plan.landscape),
            depth_clear: plan.depth_clear_between,
            landscape_gen: scene.landscape_gen,
            held,
            upload_error: None,
            blocks: scene.lscape.len(),
            terrain_vertices: scene.terrain_vertex_count(),
            doorways: scene.buildings.portals.len(),
            seen_outside: scene.seen_outside,
        }
    }
}

fn cell_or_none(c: Option<u32>) -> String {
    c.map_or_else(|| "NONE".into(), |c| format!("{c:#010X}"))
}

/// Line 2.
pub fn camera_line(c: &CameraFields) -> String {
    let order = c
        .order
        .iter()
        .map(|id| format!("{:04X}", id & 0xFFFF))
        .collect::<Vec<_>>()
        .join(",");
    format!(
        "cam {} sweep {} ({}) contact {} | {} seed {:#010X} point {:#010X} drew {}/{} [{}] | guard {} depth-clear {} | landscape gen {} {}{} ({} blocks, {} verts, {} doorways) seen_outside {}",
        c.eye,
        cell_or_none(c.sweep_cell),
        c.sweep.map_or("placed", SweepState::name),
        c.contact.map_or_else(|| "-".into(), |d| format!("{d:.3} m")),
        if c.indoor { "INDOOR" } else { "OUTDOOR" },
        c.seed,
        c.point_cell,
        c.drawn,
        c.resident,
        order,
        c.guard,
        c.depth_clear,
        c.landscape_gen,
        match c.held {
            Some(true) => "held",
            Some(false) => "NOT HELD",
            None => "no device",
        },
        c.upload_error
            .as_ref()
            .map_or_else(String::new, |e| format!(" — UPLOAD ERROR: {e}")),
        c.blocks,
        c.terrain_vertices,
        c.doorways,
        c.seen_outside,
    )
}

/// The distance from the eye (a `Position`) to the nearest physics polygon of
/// its interior cell — how far the eye sphere's centre sits off the wall that
/// stopped it (§3.11's PERFECT_CLIP rests it at the 0.3 m radius). `None`
/// outdoors and for a cell that is not resident.
pub fn nearest_contact(land: &dyn Landscape, eye: &Position) -> Option<f32> {
    let cell = eye.objcell.raw();
    if is_outdoor_cell(cell) {
        return None;
    }
    let ec = land.env_cell(cell)?;
    let in_block = get_block_offset(cell, eye.objcell.raw()) + eye.frame.origin;
    let local = ec.frame.global_to_local_vec(in_block - ec.frame.origin);
    ec.polys
        .iter()
        .map(|p| (p.closest_point(local) - local).length())
        .min_by(f32::total_cmp)
}

// -------------------------------------------------------------------------------------
// line 3 — timing and motion
// -------------------------------------------------------------------------------------

/// A running motion sequence, in `animation.md` §3.5's names.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SeqFields {
    pub curr_anim: u32,
    pub frame_number: f32,
    pub node: usize,
    pub nodes: usize,
    pub first_cyclic: usize,
    pub low: i32,
    pub high: i32,
    pub framerate: f32,
}

impl SeqFields {
    /// `None` while the sequence has no current animation (§3.10's placement
    /// pose).
    pub fn of(s: &ac_world::seq::Sequence) -> Option<SeqFields> {
        let i = s.node_index()?;
        let n = *s.nodes().get(i)?;
        Some(SeqFields {
            curr_anim: n.anim.raw(),
            frame_number: s.frame_number(),
            node: i,
            nodes: s.nodes().len(),
            first_cyclic: s.first_cyclic().unwrap_or(0),
            low: n.low,
            high: n.high,
            framerate: n.framerate,
        })
    }

    /// Where the clock is through the current node, 0..1 — `(frame_number −
    /// low) / (high + 1 − low)`, read in the node's own direction.
    pub fn cycle(&self) -> f32 {
        let span = (self.high + 1 - self.low).max(1) as f32;
        let t = ((self.frame_number - self.low as f32) / span).clamp(0.0, 1.0);
        if self.framerate < 0.0 {
            1.0 - t
        } else {
            t
        }
    }
}

fn seq_text(s: Option<&SeqFields>) -> String {
    match s {
        Some(s) => format!(
            "curr_anim {:#010X} frame_number {:.2} node {}/{} first_cyclic {} cycle {:.2}",
            s.curr_anim,
            s.frame_number,
            s.node,
            s.nodes,
            s.first_cyclic,
            s.cycle()
        ),
        None => "seq none".into(),
    }
}

/// The player's motion.
#[derive(Debug, Clone, PartialEq)]
pub struct MotionFields {
    pub style: u32,
    pub forward_command: u32,
    pub forward_speed: f32,
    pub run_rate: f32,
    /// Printed `vel(post-quantum)` (item SD2, BACKLOG L421): sampled AFTER the
    /// frame's physics quantum, so a takeoff reads one quantum's gravity low
    /// (2.6192 m/s reads 2.24 at 27 fps — add `9.8·dt` back).
    pub velocity: [f32; 3],
    pub contact: bool,
    pub on_walkable: bool,
    /// `None`: this client runs no motion-table sequence on the player's body
    /// (roadmap *"The body TELEPORTS … plays no walk animation"*); the line
    /// says so rather than inventing one.
    pub seq: Option<SeqFields>,
}

/// The selected object's motion, as far as this client knows it.
#[derive(Debug, Clone, PartialEq)]
pub struct SelectedFields {
    pub gid: u32,
    pub name: String,
    /// The object's `forward_command` — a door's pose, or the create's.
    pub forward_command: Option<u32>,
    pub seq: Option<SeqFields>,
    /// PL1d: the object's part-0 forward as the dynamics renderer's CPU
    /// MIRROR holds it — what the last writer left on its slot (every pose
    /// writer keeps the mirror), in the viewer's block axes. Printed
    /// `drawn part0-fwd(block)` (item SD2, BACKLOG #362): PART 0's forward, not
    /// the root's — it need not match the `at(root)` quaternion beside it.
    pub drawn: Option<[f32; 3]>,
    /// PL1d: the forward a tracked Motion's composed frame says it should
    /// hold (`Motion::drawn_transforms`, part 0). The two differ exactly when
    /// some writer put another pose on the slot after the motion's write.
    /// Printed `motion part0-fwd(block)`.
    pub motion_fwd: Option<[f32; 3]>,
    /// SI1: the selection indicator's inputs and answer for THIS frame
    /// (`panels.md` §6.9.6), so a sidecar pair carries the measurement: the
    /// target's own `Position` (cell + block-local frame), its unscaled
    /// selection sphere and scale, and `GetObjectBoundingBox`'s answer.
    /// `None` when the target is not a drawable object.
    pub indicator: Option<IndicatorFields>,
}

/// SI1: what `SmartBox::GetObjectBoundingBox` read and answered this frame.
#[derive(Debug, Clone, PartialEq)]
pub struct IndicatorFields {
    /// `obj->m_position` — the ROOT frame; printed `at(root)` (item SD2).
    pub at: Loc,
    /// `CSetup::selection_sphere`, unscaled, and the part array's scale.
    pub sphere: SelectionSphere,
    pub scale: f32,
    /// The answer: the two projected corners and `OnDraw`'s argument.
    pub bbox: BoundingBox,
    /// Item D2: `SetSelected`'s filter refused the id (§6.9.6.1(a)) — the
    /// rectangle is reported, and nothing is drawn.
    pub refused: bool,
}

impl IndicatorFields {
    /// The sidecar's clause: `at LOC sphere (cx cy cz) r R scale S rect
    /// L,T,R,B | bearing DEG | offscreen`.
    pub fn text(&self) -> String {
        let answer = match self.bbox.target {
            TargetOnScreen::Rect(r) => {
                format!("rect {},{},{},{}", r.x, r.y, r.x + r.w, r.y + r.h)
            }
            TargetOnScreen::Bearing(b) => format!("bearing {b:.2}"),
        };
        let corners = match self.bbox.corners {
            Some([a, b]) => format!(" corners ({:.6},{:.6}) ({:.6},{:.6})", a.0, a.1, b.0, b.1),
            None => String::new(),
        };
        let cone = match self.bbox.cone {
            ac_render::convert::ViewCone::Outside => "OUTSIDE",
            ac_render::convert::ViewCone::PartiallyInside => "PARTIALLY_INSIDE",
            ac_render::convert::ViewCone::EntirelyInside => "ENTIRELY_INSIDE",
        };
        format!(
            "at(root) {} sphere ({:.6} {:.6} {:.6}) r {:.6} scale {:.6} cone {cone} {answer}{corners}{}",
            self.at,
            self.sphere.centre[0],
            self.sphere.centre[1],
            self.sphere.centre[2],
            self.sphere.radius,
            self.scale,
            if self.refused { " REFUSED" } else { "" }
        )
    }

    /// Read the clause's INPUTS back off a sidecar's third line: the target's
    /// `Loc`, its sphere and scale. `None` for a sidecar written before SI1
    /// or with nothing selected.
    pub fn parse_inputs(text: &str) -> Option<(Loc, SelectionSphere, f32)> {
        let line = text.lines().find(|l| l.contains("| sel "))?;
        let rest = line.split(" at ").nth(1)?;
        let (loc_text, rest) = rest.split_once(" sphere (")?;
        let loc = Loc::parse(loc_text).ok()?;
        let (centre, rest) = rest.split_once(") r ")?;
        let c: Vec<f32> = centre
            .split_whitespace()
            .map(|t| t.parse().ok())
            .collect::<Option<_>>()?;
        let (r, rest) = rest.split_once(" scale ")?;
        let scale = rest.split_whitespace().next()?.parse().ok()?;
        Some((
            loc,
            SelectionSphere {
                centre: [*c.first()?, *c.get(1)?, *c.get(2)?],
                radius: r.parse().ok()?,
            },
            scale,
        ))
    }
}

/// Line 3's timing half.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct FrameFields {
    pub fps: Option<f32>,
    pub frame_ms: Option<f32>,
    /// Item DL1: the longest frame of the same one-second window `fps` counts.
    pub worst_ms: Option<f32>,
    pub sim_steps: Option<u64>,
}

/// Item DL1 — line 3's frame-cost figures, `19.2 fps 51.0 ms worst 62.3 ms`:
/// the segment the overlay draws LARGE, on its own leading row
/// ([`FIGURE_SCALE`]). [`motion_line`] is this, a space, then [`motion_rest`],
/// so the sidecar and the console keep line 3 whole.
pub fn figures_text(t: &FrameFields) -> String {
    let opt = |v: Option<f32>| v.map_or_else(|| "-".into(), |v| format!("{v:.1}"));
    format!(
        "{} fps {} ms worst {} ms",
        opt(t.fps),
        opt(t.frame_ms),
        opt(t.worst_ms)
    )
}

/// Line 3: [`figures_text`], then [`motion_rest`].
pub fn motion_line(
    t: &FrameFields,
    player: Option<&MotionFields>,
    sel: Option<&SelectedFields>,
) -> String {
    format!("{} {}", figures_text(t), motion_rest(t, player, sel))
}

/// Line 3 after the figures — `sim N | player … | sel … | build …`, the row the
/// overlay draws at the ordinary size.
pub fn motion_rest(
    t: &FrameFields,
    player: Option<&MotionFields>,
    sel: Option<&SelectedFields>,
) -> String {
    let player = match player {
        Some(m) => format!(
            "player style {:#010X} forward_command {:#010X}@{:.2} run_rate {:.2} vel(post-quantum) [{:.2} {:.2} {:.2}] contact {} walkable {} {}",
            m.style,
            m.forward_command,
            m.forward_speed,
            m.run_rate,
            m.velocity[0],
            m.velocity[1],
            m.velocity[2],
            m.contact,
            m.on_walkable,
            seq_text(m.seq.as_ref()),
        ),
        None => "player -".into(),
    };
    let sel = match sel {
        Some(s) => format!(
            "sel {:#010X} {:?} forward_command {} {}{}{}",
            s.gid,
            s.name,
            s.forward_command
                .map_or_else(|| "-".into(), |c| format!("{c:#010X}")),
            seq_text(s.seq.as_ref()),
            match (s.drawn, s.motion_fwd) {
                (Some(d), Some(m)) => format!(
                    " drawn part0-fwd(block) [{:.2} {:.2} {:.2}] motion part0-fwd(block) [{:.2} {:.2} {:.2}]{}",
                    d[0],
                    d[1],
                    d[2],
                    m[0],
                    m[1],
                    m[2],
                    if (0..3).all(|k| (d[k] - m[k]).abs() < 1e-3) {
                        ""
                    } else {
                        " MISMATCH"
                    }
                ),
                (Some(d), None) => format!(
                    " drawn part0-fwd(block) [{:.2} {:.2} {:.2}]",
                    d[0], d[1], d[2]
                ),
                _ => String::new(),
            },
            s.indicator
                .as_ref()
                .map_or_else(String::new, |i| format!(" {}", i.text())),
        ),
        None => "sel none".into(),
    };
    format!(
        "sim {} | {} | {} | build {}",
        t.sim_steps.map_or_else(|| "-".into(), |s| s.to_string()),
        player,
        sel,
        BUILD,
    )
}

// -------------------------------------------------------------------------------------
// the overlay
// -------------------------------------------------------------------------------------

/// One line's height in `atlas`.
pub fn line_height(atlas: &FontAtlas) -> i32 {
    atlas.font.max_char_height as i32 + 2
}

/// Item DL1: the figures row's integer scale of [`FONT`]. Each pixel of the 1×
/// raster becomes a `FIGURE_SCALE`² block, so the glyphs stay crisp at 2560×1440
/// (2026-09-27: the performance figures asked for bigger).
pub const FIGURE_SCALE: i32 = 2;

/// The overlay's text, split for drawing: the figures (drawn large, first) and
/// the rows (drawn at the ordinary size, under them). Built from the SIDECAR's
/// lines, whose last line is [`motion_line`] = figures + `" "` + [`motion_rest`];
/// the split is at that line's first `" sim "`, which [`figures_text`] never
/// contains. A last line without it is drawn whole as a row.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Overlay {
    pub figures: Option<String>,
    pub rows: Vec<String>,
}

impl Overlay {
    pub fn of(lines: &[String]) -> Overlay {
        let mut rows = lines.to_vec();
        let figures = rows.last_mut().and_then(|last| {
            let (fig, rest) = last.split_once(" sim ")?;
            let fig = fig.to_string();
            *last = format!("sim {rest}");
            Some(fig)
        });
        Overlay { figures, rows }
    }

    /// Item DL1 (2026-10-05): `--debug-line=minimal`'s overlay — the figures row
    /// ([`figures_text`]) at its large size, and no rows under it.
    pub fn figures_only(t: &FrameFields) -> Overlay {
        Overlay {
            figures: Some(figures_text(t)),
            rows: Vec::new(),
        }
    }

    /// Where the rows start: under the figures row when there is one.
    pub fn rows_origin(&self, atlas: &FontAtlas, origin: (i32, i32)) -> (i32, i32) {
        let big = if self.figures.is_some() {
            line_height(atlas) * FIGURE_SCALE
        } else {
            0
        };
        (origin.0, origin.1 + big)
    }
}

/// The rect the overlay may paint — `lines` rows under the figures row; the
/// outline reaches one pixel past each glyph.
pub fn overlay_rect(
    atlas: &FontAtlas,
    lines: usize,
    origin: (i32, i32),
    w: u32,
) -> (i32, i32, i32, i32) {
    let (x, y) = origin;
    (
        x - 1,
        y - 1,
        w as i32 - x + 1,
        line_height(atlas) * (lines as i32 + FIGURE_SCALE) + 2,
    )
}

/// The rows, rastered into their own strip: `(x, y, w, h)` of the strip in
/// screen space and its RGBA. The strip is the rows' own paint rect, so every
/// pixel a row painted on the old display-sized canvas lands in it at the same
/// screen place (item DL1: the window uploads this, not a full-screen canvas).
pub fn raster_rows(
    atlas: &FontAtlas,
    rows: &[String],
    origin: (i32, i32),
    w: u32,
) -> ((i32, i32, u32, u32), Vec<u8>) {
    let lh = line_height(atlas);
    let (x, y) = origin;
    let (rx, ry) = (x - 1, y - 1);
    let sw = (w as i32 - rx).max(1) as u32;
    let sh = (lh * rows.len() as i32 + 2).max(1) as u32;
    let mut px = vec![0u8; (sw * sh * 4) as usize];
    for (i, text) in rows.iter().enumerate() {
        let top = y + lh * i as i32;
        // Left (2) and top (4) justified — `widgets.md` §4.5's values; the box is
        // the display-canvas box `(x, top, w − x, lh)`, moved into the strip.
        raster_line(
            &mut px,
            sw,
            sh,
            (x - rx, top - ry, w as i32 - x, lh),
            atlas,
            text,
            INK,
            2,
            4,
            Some(OUTLINE),
        );
    }
    ((rx, ry, sw, sh), px)
}

/// The figures, rastered at 1× then scaled by [`FIGURE_SCALE`] (nearest):
/// `(x, y, w, h)` in screen space with the glyph box's corner at `origin`, and
/// the RGBA.
pub fn raster_figures(
    atlas: &FontAtlas,
    text: &str,
    origin: (i32, i32),
) -> ((i32, i32, u32, u32), Vec<u8>) {
    let lh = line_height(atlas);
    let (w1, h1) = ((atlas.measure(text) + 4).max(1) as u32, (lh + 2) as u32);
    let mut one = vec![0u8; (w1 * h1 * 4) as usize];
    raster_line(
        &mut one,
        w1,
        h1,
        (1, 1, w1 as i32 - 1, lh),
        atlas,
        text,
        INK,
        2,
        4,
        Some(OUTLINE),
    );
    let k = FIGURE_SCALE as u32;
    let (w2, h2) = (w1 * k, h1 * k);
    let mut px = vec![0u8; (w2 * h2 * 4) as usize];
    for y in 0..h2 {
        for x in 0..w2 {
            let si = (((y / k) * w1 + x / k) * 4) as usize;
            let di = ((y * w2 + x) * 4) as usize;
            px[di..di + 4].copy_from_slice(&one[si..si + 4]);
        }
    }
    let at = (origin.0 - FIGURE_SCALE, origin.1 - FIGURE_SCALE);
    ((at.0, at.1, w2, h2), px)
}

/// Composite a rastered piece over a display-sized canvas (the captures' path).
fn blit_over(canvas: &mut [u8], w: u32, h: u32, rect: (i32, i32, u32, u32), px: &[u8]) {
    let (rx, ry, rw, rh) = rect;
    for sy in 0..rh as i32 {
        for sx in 0..rw as i32 {
            let (x, y) = (rx + sx, ry + sy);
            if x < 0 || y < 0 || x >= w as i32 || y >= h as i32 {
                continue;
            }
            let si = ((sy as u32 * rw + sx as u32) * 4) as usize;
            let src = [px[si], px[si + 1], px[si + 2], px[si + 3]];
            ac_ui::draw::over(canvas, w, x as u32, y as u32, src);
        }
    }
}

/// **The one hook the captures call.** Draws the overlay of `lines` into the
/// composed canvas at `origin` when `enabled` — the figures large on their own
/// row, the rows under them ([`Overlay`]): the same two pieces the window uploads
/// as its two quads ([`raster_figures`], [`raster_rows`]). Does NOTHING
/// otherwise: the canvas is left byte-identical, the flag-off half of the row.
#[allow(clippy::too_many_arguments)]
pub fn apply(
    enabled: bool,
    canvas: &mut [u8],
    w: u32,
    h: u32,
    atlas: Option<&FontAtlas>,
    lines: &[String],
    origin: (i32, i32),
) {
    if !enabled || canvas.len() != (w as usize) * (h as usize) * 4 {
        return;
    }
    let Some(atlas) = atlas else { return };
    apply_overlay(canvas, w, h, atlas, &Overlay::of(lines), origin);
}

/// [`apply`]'s body over an [`Overlay`] already built — the full line's, or
/// `--debug-line=minimal`'s [`Overlay::figures_only`] (no rows, nothing under the figures).
pub fn apply_overlay(
    canvas: &mut [u8],
    w: u32,
    h: u32,
    atlas: &FontAtlas,
    o: &Overlay,
    origin: (i32, i32),
) {
    if canvas.len() != (w as usize) * (h as usize) * 4 {
        return;
    }
    if let Some(f) = &o.figures {
        let (r, px) = raster_figures(atlas, f, origin);
        blit_over(canvas, w, h, r, &px);
    }
    if o.rows.is_empty() {
        return;
    }
    let (r, px) = raster_rows(atlas, &o.rows, o.rows_origin(atlas, origin), w);
    blit_over(canvas, w, h, r, &px);
}

/// [`FONT`] out of the portal, for a caller with no `UiEnv` (the offline
/// replay, the parity row) — the FONT record and its layers as A8 at the DAT size
/// (`world/memory.md` S12.1 item 1, item UM3), held by this caller alone.
pub fn load_font(
    portal: &mut ac_dat::container::Container<ac_dat::container::DatFile>,
    did: u32,
) -> Option<FontAtlas> {
    let e = portal.lookup(DataId(did)).ok()??;
    let font = ac_dat::font::Font::parse(&portal.read(&e).ok()?).ok()?;
    let mut layer = |d: u32| {
        let (rs, _) = crate::play::hud::read_surface(portal, d)?;
        (rs.format.id == 0x1C).then(|| {
            std::sync::Arc::new(ac_ui::text::A8Image {
                width: rs.width,
                height: rs.height,
                data: rs.data,
            })
        })
    };
    let fg = layer(font.fg_surface)?;
    let bg = match font.bg_surface {
        0 => None,
        d => layer(d),
    };
    FontAtlas::with_layers(font, ac_ui::text::FontLayers { fg, bg })
}

// -------------------------------------------------------------------------------------
// the sidecar, and the offline replay it names
// -------------------------------------------------------------------------------------

/// A screenshot's sidecar: the three lines, and a `--world-shot` command line
/// that re-plans the same frame offline, with the frame kind and seed it
/// should reach.
#[derive(Debug, Clone, PartialEq)]
pub struct Sidecar {
    pub loc: Loc,
    /// The drawn eye; its `cell` is the sweep's `curr_cell` (or the position's).
    pub eye: Loc,
    pub size: (u32, u32),
    /// The game viewport the frame was planned in.
    pub viewport: (i32, i32, i32, i32),
    pub draw_distance: Option<i32>,
    pub indoor: bool,
    pub seed: u32,
    /// `Timer::cur_time` when the frame was drawn — the day fraction behind its
    /// fog (`render/sky.md` §3.8). `None` in a sidecar written before WL5.
    pub clock: Option<f64>,
    /// **CL1** — the console log the capture was taken in
    /// (`play::consolelog::active_path`), so a screenshot points at its
    /// console. `None` when no log was running (and in every earlier sidecar).
    pub console_log: Option<String>,
    /// **Item SD2 (BACKLOG #456)** — the render preferences the frame was drawn
    /// with, [`crate::prefs::Preferences::render_line`]'s `Key=value;…`, carried
    /// on the `world-shot:` line as `--world-shot-prefs` so the offline replay
    /// draws under them (it reads no user file). `None` in every earlier sidecar.
    pub render: Option<String>,
    /// **Item SD2 (BACKLOG #224 + #416)** — the drawn dynamics the frame's view
    /// holds, nearest first: what the shard had created, as this client drew
    /// it. The offline replay draws no dynamics; this is the record of them.
    pub dynamics: Vec<SidecarDynamic>,
}

/// **Item SD2** — one `dynamic:` line of a sidecar: a drawn object's gid, its
/// Setup and where it stood — its world frame (cell + block-local origin +
/// quaternion, `/loc`'s form) for a free-standing object, its parent and holding
/// location for a held child (whose frame is composed off the parent's posed
/// part, `physics/animation.md` §3.14, and is not a frame of its own).
#[derive(Debug, Clone, PartialEq)]
pub struct SidecarDynamic {
    pub gid: u32,
    pub setup: u32,
    pub at: DynamicAt,
}

#[derive(Debug, Clone, PartialEq)]
pub enum DynamicAt {
    /// `m_position`, and its distance in metres from the drawn eye.
    World { dist: f32, at: Loc },
    /// A child: its parent's gid and holding-location key.
    Held { parent: u32, location: u32 },
}

impl SidecarDynamic {
    pub fn text(&self) -> String {
        let head = format!("dynamic: {:#010X} setup {:#010X}", self.gid, self.setup);
        match &self.at {
            DynamicAt::World { dist, at } => format!("{head} dist {dist:.2} at {at}"),
            DynamicAt::Held { parent, location } => {
                format!("{head} held by {parent:#010X} location {location}")
            }
        }
    }

    /// One `dynamic:` line's body (the prefix stripped) back.
    pub fn parse(body: &str) -> Result<SidecarDynamic, String> {
        let hex = |t: Option<&str>| {
            t.and_then(|t| u32::from_str_radix(t.trim_start_matches("0x"), 16).ok())
                .ok_or_else(|| format!("sidecar: bad `dynamic:` line {body:?}"))
        };
        let mut w = body.split_whitespace();
        let gid = hex(w.next())?;
        let setup = match w.next() {
            Some("setup") => hex(w.next())?,
            _ => return Err(format!("sidecar: bad `dynamic:` line {body:?}")),
        };
        let at = match w.next() {
            Some("dist") => {
                let dist = w
                    .next()
                    .and_then(|d| d.parse().ok())
                    .ok_or_else(|| format!("sidecar: bad `dynamic:` dist {body:?}"))?;
                let loc = body
                    .split_once(" at ")
                    .ok_or_else(|| format!("sidecar: `dynamic:` with no `at` {body:?}"))?
                    .1;
                DynamicAt::World {
                    dist,
                    at: Loc::parse(loc)?,
                }
            }
            Some("held") => {
                let _by = w.next();
                let parent = hex(w.next())?;
                let _loc = w.next();
                let location = w
                    .next()
                    .and_then(|l| l.parse().ok())
                    .ok_or_else(|| format!("sidecar: bad `dynamic:` location {body:?}"))?;
                DynamicAt::Held { parent, location }
            }
            _ => return Err(format!("sidecar: bad `dynamic:` line {body:?}")),
        };
        Ok(SidecarDynamic { gid, setup, at })
    }
}

impl Sidecar {
    /// The command that reproduces the frame offline. No account, no password.
    pub fn command(&self) -> String {
        let (vx, vy, vw, vh) = self.viewport;
        let mut c = format!(
            "acre --install \"$AC_INSTALL\" --world-shot DIR --size {}x{} --world-shot-at \"{}\" --world-shot-eye \"{}\" --world-shot-viewport {vx},{vy},{vw},{vh}",
            self.size.0, self.size.1, self.loc, self.eye
        );
        if let Some(d) = self.draw_distance {
            c.push_str(&format!(" --draw-distance {d}"));
        }
        if let Some(t) = self.clock {
            c.push_str(&format!(" --world-shot-clock {t}"));
        }
        if let Some(r) = &self.render {
            c.push_str(&format!(" --world-shot-prefs \"{r}\""));
        }
        c
    }

    /// The whole file.
    pub fn text(&self, lines: &[String]) -> String {
        let mut t = String::new();
        for l in lines {
            t.push_str(l);
            t.push('\n');
        }
        t.push_str(&format!("world-shot: {}\n", self.command()));
        t.push_str(&format!(
            "expect: {} frame, seed {:#010X}, camera cell {:#010X}\n",
            if self.indoor { "INDOOR" } else { "OUTDOOR" },
            self.seed,
            self.eye.cell
        ));
        if let Some(l) = &self.console_log {
            t.push_str(&format!("console-log: {l}\n"));
        }
        for d in &self.dynamics {
            t.push_str(&d.text());
            t.push('\n');
        }
        t
    }

    /// Read a sidecar back — the `world-shot:` and `expect:` lines.
    pub fn parse(text: &str) -> Result<Sidecar, String> {
        let cmd = text
            .lines()
            .find_map(|l| l.strip_prefix("world-shot: "))
            .ok_or("sidecar: no `world-shot:` line")?;
        let args = split_args(cmd);
        let get = |flag: &str| -> Option<&str> {
            args.iter()
                .position(|a| a == flag)
                .and_then(|i| args.get(i + 1))
                .map(String::as_str)
        };
        let loc = Loc::parse(get("--world-shot-at").ok_or("sidecar: no --world-shot-at")?)?;
        let eye = Loc::parse(get("--world-shot-eye").ok_or("sidecar: no --world-shot-eye")?)?;
        let size = get("--size")
            .and_then(|s| s.split_once('x'))
            .and_then(|(w, h)| Some((w.parse().ok()?, h.parse().ok()?)))
            .ok_or("sidecar: no --size WxH")?;
        let viewport = get("--world-shot-viewport")
            .and_then(parse_viewport)
            .ok_or("sidecar: no --world-shot-viewport")?;
        let draw_distance = get("--draw-distance").and_then(|d| d.parse().ok());
        let clock = get("--world-shot-clock").and_then(|t| t.parse().ok());
        let render = get("--world-shot-prefs").map(str::to_string);
        let expect = text
            .lines()
            .find_map(|l| l.strip_prefix("expect: "))
            .ok_or("sidecar: no `expect:` line")?;
        let indoor = expect.starts_with("INDOOR");
        let seed = expect
            .split("seed ")
            .nth(1)
            .and_then(|s| s.split(',').next())
            .and_then(|s| u32::from_str_radix(s.trim().trim_start_matches("0x"), 16).ok())
            .ok_or("sidecar: no seed on the `expect:` line")?;
        let console_log = text
            .lines()
            .find_map(|l| l.strip_prefix("console-log: "))
            .map(str::to_string);
        let dynamics = text
            .lines()
            .filter_map(|l| l.strip_prefix("dynamic: "))
            .map(SidecarDynamic::parse)
            .collect::<Result<_, _>>()?;
        Ok(Sidecar {
            loc,
            eye,
            size,
            viewport,
            draw_distance,
            indoor,
            seed,
            clock,
            console_log,
            render,
            dynamics,
        })
    }
}

/// `X,Y,W,H`.
pub fn parse_viewport(s: &str) -> Option<(i32, i32, i32, i32)> {
    let v: Vec<i32> = s
        .split(',')
        .map(|t| t.trim().parse().ok())
        .collect::<Option<_>>()?;
    match v[..] {
        [x, y, w, h] => Some((x, y, w, h)),
        _ => None,
    }
}

/// A command line split the way a shell would for this command's own output:
/// whitespace separates, double quotes group.
fn split_args(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quoted = false;
    let mut any = false;
    for c in s.chars() {
        match c {
            '"' => {
                quoted = !quoted;
                any = true;
            }
            c if c.is_whitespace() && !quoted => {
                if any {
                    out.push(std::mem::take(&mut cur));
                    any = false;
                }
            }
            c => {
                cur.push(c);
                any = true;
            }
        }
    }
    if any {
        out.push(cur);
    }
    out
}

/// What the offline replay is handed.
#[derive(Debug, Clone, PartialEq)]
pub struct OfflinePose {
    /// The character's `/loc`.
    pub loc: Loc,
    /// The drawn eye, as a sidecar recorded it. `None` puts the default chase
    /// camera behind the body and SWEEPS it (§3.11) — what the window does on a
    /// fresh login, before the player has touched the camera.
    pub eye: Option<Loc>,
    pub size: (u32, u32),
    /// The game viewport; `None` is the whole target.
    pub viewport: Option<(i32, i32, i32, i32)>,
    pub draw_distance: Option<i32>,
    /// The recorded `Timer::cur_time`; `None` replays at 0.0, the value the
    /// clock holds before its first latch (a harness input, not a retail claim).
    pub clock: Option<f64>,
}

/// The offline replay's result — the frame a window at that pose would plan.
pub struct OfflineFrame {
    pub scene: CpuScene,
    pub plan: FramePlan,
    pub cam: ac_dat::setup::Frame,
    /// The sweep, when the replay ran one.
    pub viewer: Option<Viewer>,
    pub fields: CameraFields,
}

/// **Re-plan a frame from a `/loc` and an eye, with no server.**
///
/// The scene is loaded the way `App::change_position` loads it — the interior
/// cell's portal set for a cell id `>= 0x100`, the outdoor ring about the block
/// otherwise — and the plan is `worldframe::plan_frame`, the function the
/// window plans with. The substitutions, said here: **no dynamics** (no session,
/// so no objects and no doors), and the camera is PLACED at the recorded eye
/// rather than swept, because what a sidecar records is where the sweep put it.
pub fn offline_frame(
    dats: &mut Dats,
    land: &mut Landscapes,
    pose: &OfflinePose,
) -> Result<OfflineFrame, String> {
    let prefs = match pose.draw_distance {
        Some(d) => crate::display::RenderPreferences::with_draw_distance(d)?,
        None => crate::display::RenderPreferences::default(),
    };
    offline_frame_with(dats, land, pose, &prefs)
}

/// [`offline_frame`] under named render preferences — the radius and the lens
/// (`Render.FieldOfView`) both read them. Item SD2: the sidecar's
/// `--world-shot-prefs` reaches the replay through here (BACKLOG #456).
pub fn offline_frame_with(
    dats: &mut Dats,
    land: &mut Landscapes,
    pose: &OfflinePose,
    prefs: &crate::display::RenderPreferences,
) -> Result<OfflineFrame, String> {
    let loc = pose.loc;
    let indoor = !is_outdoor_cell(loc.cell);
    // The `/loc` IS the character's `Position` — no absolute is formed
    // anywhere in the replay (`camera.md` §3.13).
    let player = loc.position();
    let radius = prefs.landscape_draw_distance;
    // Residency FIRST when indoors: `envcell.md` §3.6's registration of the
    // cell's statics across its portals is what `objects.md` §3.8.2(b)'s draw
    // reads, and this surface is where it is performed (item B1).
    // Item ST5: on the frame's own one store (`Dats`'), as the App's residency. Item BP1:
    // and on the scene's ONE land-block table — the unloaded scene the App's first load
    // starts from (`CpuScene::unloaded`), handed to the loader as its prior, which composes
    // the move the residency made.
    let mut prior = crate::scene::CpuScene::unloaded(radius);
    let d = dats.parts_mut();
    if indoor {
        land.ensure_cell_on(d.mesh_cache, d.cells, &mut prior.lscape, loc.cell)?;
    } else {
        land.ensure_on(d.mesh_cache, d.cells, &mut prior.lscape, loc.cell >> 16)?;
    }
    let scene = if indoor {
        crate::scene::load_indoor_scene(
            dats,
            DataId::new(loc.cell),
            &player,
            radius,
            Some(&mut prior),
            land,
        )?
    } else {
        crate::scene::load_scene(dats, loc.cell >> 16, &player, radius, Some(&mut prior))?
    };
    // `Render::viewer_pos`: the recorded eye verbatim (cell + block-local
    // origin), or the sweep's own answer.
    let (eye, viewer) = match pose.eye {
        Some(eye) => (eye, None),
        None => {
            let cs = ac_render::cameraset::CameraSet::default();
            // The goal in the player's own cell — the snap arm's stamp.
            let goal = cs.goal(&player, loc.cell, loc.yaw());
            let pivot = Position::new(
                player.objcell,
                ac_types::frame::Frame::from_origin(player.localtoglobal_vec(cs.pivot_offset)),
            );
            let sought = goal.position();
            let v = worldframe::update_viewer(
                &land.land,
                &player,
                &pivot,
                &sought,
                ac_physics::collide::transition::object_info::VIEWER,
            );
            let mut fly =
                ac_render::camera::FlyCamera::new(v.pos.objcell.raw(), v.pos.frame.origin);
            fly.yaw = goal.yaw;
            fly.pitch = goal.pitch;
            (
                Loc {
                    cell: v.pos.objcell.raw(),
                    origin: v.pos.frame.origin.to_array(),
                    quat: fly.frame().quat,
                },
                Some(v),
            )
        }
    };
    let cam = eye.frame();
    let viewer_cell = eye.cell;
    let (w, h) = pose.size;
    let view = pose.viewport.unwrap_or((0, 0, w as i32, h as i32));
    let aspect = view.2.max(1) as f32 / view.3.max(1) as f32;
    let plan = worldframe::plan_frame(&worldframe::FrameInputs {
        dats,
        scene: &scene,
        indoor,
        scene_cell: loc.cell,
        cam,
        viewer_cell,
        base: worldframe::clamp_viewport(view, w, h),
        fov_y: prefs.fov_y(aspect),
        aspect,
        znear: ac_render::convert::ZNEAR,
        zfar: crate::play::world::WORLD_ZFAR,
        degrades: ac_render::lod::LodFrame::default(),
        // The body's cell is `is_player_outside()`'s (`render/sky.md` §3.2).
        atmosphere: worldframe::atmosphere_for(
            dats,
            pose.clock.unwrap_or(0.0),
            loc.cell & 0xFFFF < 0x100,
        ),
    });
    let eye_pos = eye.position();
    let point = worldframe::viewer_cell(&land.land, &eye_pos, loc.cell, scene.seen_outside);
    let fields = CameraFields::of(
        &plan,
        &scene,
        eye,
        viewer.and_then(|v| v.cell),
        viewer.map(|v| v.state()),
        nearest_contact(&land.land, &eye_pos),
        point,
        None,
    );
    Ok(OfflineFrame {
        scene,
        plan,
        cam,
        viewer,
        fields,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A retail `/loc` line, character for character (item V's brief).
    const RETAIL_LOC: &str =
        "0xA9B40164 [118.135704 36.003963 94.005005] 0.798755 0.000000 0.000000 0.601656";

    #[test]
    fn loc_prints_retails_format_and_parses_back() {
        let l = Loc {
            cell: 0xA9B4_0164,
            origin: [118.135_704, 36.003_963, 94.005_005],
            quat: [0.798_755, 0.0, -0.0, 0.601_656],
        };
        assert_eq!(l.to_string(), RETAIL_LOC);
        let p = Loc::parse(RETAIL_LOC).unwrap();
        assert_eq!(p.to_string(), RETAIL_LOC);
        assert_eq!(p.cell, 0xA9B4_0164);
        assert!(Loc::parse("0xA9B40164 [1 2] 1 0 0 0").is_err());
    }

    #[test]
    fn a_sidecar_reads_back_what_it_wrote() {
        let s = Sidecar {
            loc: Loc::parse(RETAIL_LOC).unwrap(),
            eye: Loc::parse("0xA9B4001A [117.000000 33.250000 95.500000] 0.5 0 0 0.866025")
                .unwrap(),
            size: (2560, 1440),
            viewport: (0, 0, 2560, 1244),
            draw_distance: Some(4),
            indoor: false,
            seed: 0,
            clock: Some(536_652_838.303_194_94),
            console_log: Some("screenshots/acre-play/acre-7af3e6d-20260919-120000.log".into()),
            render: None,
            dynamics: Vec::new(),
        };
        let text = s.text(&["a".into(), "b".into(), "c".into()]);
        let back = Sidecar::parse(&text).unwrap();
        assert_eq!(back.console_log, s.console_log);
        assert_eq!(back.clock, s.clock, "the clock round-trips bit for bit");
        assert_eq!(back.loc.to_string(), s.loc.to_string());
        assert_eq!(back.eye.to_string(), s.eye.to_string());
        assert_eq!(
            (back.size, back.viewport, back.draw_distance),
            (s.size, s.viewport, s.draw_distance)
        );
        assert_eq!((back.indoor, back.seed), (s.indoor, s.seed));
    }

    #[test]
    fn the_cycle_position_reads_the_node_in_its_own_direction() {
        let mut s = SeqFields {
            curr_anim: 0x0300_0767,
            frame_number: 5.0,
            node: 1,
            nodes: 2,
            first_cyclic: 1,
            low: 0,
            high: 9,
            framerate: 30.0,
        };
        assert!((s.cycle() - 0.5).abs() < 1e-6);
        s.framerate = -30.0;
        assert!((s.cycle() - 0.5).abs() < 1e-6);
        s.frame_number = 2.0;
        assert!((s.cycle() - 0.8).abs() < 1e-6);
    }
}

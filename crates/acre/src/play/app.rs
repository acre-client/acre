//! `Args`, `App`, the GPU carry and the frame — the core of the `acre` binary
//! (moved out of `src/bin/acre.rs` at the 2026-09-10 split, see [`super`]).
//!
//! `App` is the whole live-world state; its methods live in the sibling modules by subsystem
//! and are `impl App` blocks there. This module keeps what is not any one subsystem's: the
//! argument record, the struct itself, the window / device / swapchain carry, the per-frame
//! driver ([`App::frame`], [`App::tick_flow`]) and the winit handler.

use crate::display::{self, Device, DisplayPreferences, Presentation, RenderPreferences};
use crate::flow::{mode, UiFlow};
use crate::movement::MoveDriver;
use crate::panels as bind;
use crate::panels::examine::ExamineView;
use crate::panels::launched::{LinkStats, LinkStatusClock, VitaeWatch};
use crate::play::capture::FrameTimingRun;
use crate::play::doll::Doll;
use crate::play::hud::{Placement, UiEnv, CHAT_WINDOW_IDS, MAIN_CHAT_WINDOW_ID};
use crate::play::input::{MoveKeys, PendingUse};
use crate::play::inventory::ItemDrag;
use crate::play::net::{send, send_step, ServerStance};
use crate::play::pick::PickPart;
#[cfg(feature = "probes")]
use crate::play::probes::d1::D1Leg;
#[cfg(feature = "probes")]
use crate::play::probes::d3::D3Leg;
#[cfg(feature = "probes")]
use crate::play::probes::door::DoorLeg;
#[cfg(feature = "probes")]
use crate::play::probes::seam::SeamLeg;
#[cfg(feature = "probes")]
use crate::play::probes::unequip::UnequipLeg;
use crate::play::world::{PortalRng, Tunnel};
use crate::residency::Landscapes;
use crate::scene::{CpuScene, Dats, DynEntry};
use crate::Session;
use ac_dat::Container;
use ac_physics::time::Timer;
use ac_proto::items::ItemAction;
use ac_render::camera::{ChaseSmoothing, FlyCamera};
use ac_render::cameraset::CameraSet;
use ac_render::renderer::{create_depth_target, DepthTarget, DEPTH_CLEAR};
use ac_types::position::Position;
use ac_types::DataId;
use ac_ui::cursor::CursorManager;
use ac_ui::draw::Rect;
use ac_ui::input::Mouse;
use glam::{Mat4, Vec3};
use std::collections::HashMap;
use std::net::UdpSocket;
use std::path::{Path, PathBuf};
use std::time::Instant;
use winit::application::ApplicationHandler;
use winit::event::{ElementState, MouseButton, MouseScrollDelta, WindowEvent};
use winit::event_loop::ActiveEventLoop;
use winit::window::{Window, WindowId};

/// The size retail's pre-world screens present at — `ui/frontend.md` §3.2.1's
/// code literal, and nothing more than a name for it. **What decides when the
/// display is that size lives in [`acre::display`]**, which models the three
/// `ForceDisplayResolution` calls, the two-field override, the 800x600 floor and
/// the shutdown guard. Nothing here may resize on its own.
pub const PREWORLD_SIZE: (u32, u32) = display::PREWORLD;

/// The cadence the unattended pack-order leg pumps `Session::process_connections` at
/// (the periodic sends' timers are the session's own, item NG5).
pub const TICK_MS: u64 = 500;

// The HUD composes at the window's NATIVE size (`widgets.md` §3.6: layouts
// are re-anchored per element, never scaled) — there is no fixed canvas.
// `UiEnv::display` is the current size; `--size` sets the window's.

pub const fn ac_net_max() -> usize {
    ac_net::MAX_DATAGRAM
}

// -------------------------------------------------------------------------------------
// Args
// -------------------------------------------------------------------------------------

/// Item UP1 / UIFRAME1: (the pane's `rev`, the tree shape, the log's box) a chat log's paper
/// was last measured under — the relayout bit's setters (`widgets.md` §4.5.7), no input count.
pub type ChatPaperKey = (u64, u64, (i32, i32, i32, i32));
/// Item UIFRAME1: a popup root's kept draw list — ((tree id, root, `structure_rev`,
/// `mark_rev`), the list, its generation).
pub type PopupListCache = (
    (u32, usize, u64, u64),
    crate::play::uiframe::SharedList,
    u64,
);
/// Item UIFRAME1: the hovered cell's tooltip key — (target element, (list, cell, object), the
/// cells' notice key).
pub type CellTooltipKey = (
    Option<usize>,
    Option<(u32, usize, Option<u32>)>,
    Option<(u64, u64, u64, u64)>,
);
/// Item UIFRAME1: the cursor ladder's inputs (`ClientUISystem::UpdateCursorState`'s callers).
/// Item PICK2 / CURSOR1: tunnel, busy, target mode, combat mode, targeting object — no `found`,
/// no capture (`panels.md` §6.23.2.1: the ladder has no capture clause).
pub type CursorLadderKey = (
    bool,
    bool,
    ac_inventory::place::TargetMode,
    ac_combat::enums::CombatMode,
    u32,
);
/// Item UF2: a scrolled Text's paper key — (string hash, box, font).
pub type TextPaperKey = (u64, (i32, i32, i32, i32), Option<u32>);

#[derive(Clone, Default)]
pub struct Args {
    /// `host:port` as `ClientNet::InitAddresses` resolves `-h` / `-p` (`ui/prefs.md` §2.3.7).
    pub server: String,
    /// `-a`, lowercased (§2.3.2 C8).
    pub account: String,
    /// `-v`, as typed; empty = no password (§2.3.7: the GLS ticket, else auth type 1).
    pub password: String,
    pub character: Option<String>,
    /// Item ENT1 — `--enter NAME`: the INTERACTIVE client, whose selection screen presses ENTER
    /// on this character the first time it builds its list (a launcher's pick). Unlike
    /// `--character` it skips nothing: every later edge (back to the list, a second pick, the
    /// quit) is the screen's own.
    pub enter: Option<String>,
    /// The Asheron's Call install (item INSTDIR1, `acre::install`: `--install`, else the
    /// exe's own folder when it holds the DATs, else `$AC_INSTALL`).
    pub install: PathBuf,
    /// Which of those three rules picked `install` — the `install:` console line.
    pub install_source: crate::install::InstallSource,
    /// `Render.LandscapeDrawDistance` (`world/cells.md` §3.8) — the outdoor
    /// load radius in landblocks. `None` takes the shipped default of 8.
    /// **This replaces `$AC_LOAD_RADIUS`**, which was a process global reaching
    /// into blessed references and, because `cargo test` runs a suite as
    /// threads of ONE process, a live race between tests rather than a hygiene
    /// preference.
    pub draw_distance: Option<i32>,
    /// `Render.LandscapeTextureDetail` (`ui/prefs.md`, `world/cells.md`
    /// §3.5.3) — the registered value `[4, 3, 2, 1, 0]` for VeryLow … VeryHigh.
    /// `None` takes the registered seed 2 (Medium, a 512² surface); the reference
    /// ini holds 1 (High, 1024²). Items WL1/WL1b.
    pub landscape_texture_detail: Option<u32>,
    /// `Render.EnvironmentTextureDetail` (`ui/prefs.md`): the same reversed
    /// values; `None` takes the seed 1 (High — the reference ini too). On the
    /// landscape path it is `Render::ShouldDropHighDetail`'s input.
    pub environment_texture_detail: Option<u32>,
    /// `Render.TextureFiltering` (`ui/prefs.md`): the choice index 0..=3;
    /// `None` takes the seed 1 (Trilinear); the reference ini holds 3 (Anisotropic).
    pub texture_filtering: Option<u32>,
    /// `Render.AutomaticDegrades` (`ui/prefs.md`): `0` / `1`; `None` takes the
    /// registered seed True; the reference ini holds False (`0`). Item WL3.
    pub automatic_degrades: Option<u32>,
    /// `Render.GraphicsPerformance`: −1 … +1; `None` takes the seed 0.0.
    pub graphics_performance: Option<f32>,
    /// `Render.DegradeDistance`: 0 … 100 m; `None` takes the seed 50.0.
    pub degrade_distance: Option<f32>,
    /// **The documented debug toggle** `world/envcell.md` §3.13.5 step 4 asks
    /// for: hold `degrades_disabled` on, so a developer can see what the DAT
    /// actually places.
    ///
    /// It is NOT a retail feature and NOT the admin show-hidden mechanism
    /// (`SetHiddenAdmin` is a server property on a server weenie). The retail
    /// reveal is overhead map mode — **numpad Enter** — and it works in this
    /// client without the flag; this is the version that survives the examine
    /// viewport's restore, which map mode's does not (§3.13.4, witnessed).
    pub reveal_degrades: bool,
    /// `-prefs <path>` (`ui/prefs.md` §2.2): the preferences file to use, which
    /// overrides both arms of the folder resolution — its directory is then the
    /// one folder every user file hangs off (`acre::userfiles`).
    pub prefs: Option<PathBuf>,
    /// The live preference store (`ui/prefs.md` §3's 43 keys): the file's values,
    /// or every registration seed when there is no file. The CLI layers OVER it.
    pub preferences: crate::prefs::Preferences,
    /// KM2's resolved folder and the names in it. `None` on a path that resolved
    /// none (an offline replay), where nothing is read or written.
    pub user_files: Option<crate::userfiles::UserFiles>,
    /// Whether `--size` / `--fullscreen` were given: the preference file decides
    /// the display when they were not (the precedence KM2 states).
    pub size_from_cli: bool,
    pub full_screen_from_cli: bool,
    pub width: u32,
    pub height: u32,
    pub timeout_ms: u64,
    /// The unattended gate: log in, draw, hold W through the REAL input path
    /// for a few seconds, then exit 0 iff frames were presented, the body
    /// moved, and the server neither corrected nor dropped us.
    #[cfg(feature = "probes")]
    pub probe: bool,
    /// Headless HUD capture: log in, settle, and write one PNG of the
    /// assembled HUD per panel state into this directory (for visual review
    /// — the fidelity gate is the human eye (ADR 0009), not an automated diff).
    pub hud_shot: Option<PathBuf>,
    /// `--world-shot DIR`: **a capture of the live world**, outdoors or
    /// indoors, through the production draw path
    /// ([`acre::worldframe`]) — terrain, statics, buildings and their
    /// interiors, dynamics, with the HUD composited over it, from any
    /// character on any account.
    ///
    /// It is the outdoor half `--hud-shot` never had: that verb composes the
    /// HUD over a flat fill outdoors, and its indoor backdrop builds no
    /// `TerrainRenderer` at all, so §4.3's landscape half, (g)'s clear and
    /// (h)'s stamp were ungated by every live capture (B.11's ledger row says
    /// exactly this and names this verb as the fix).
    pub world_shot: Option<PathBuf>,
    /// `--world-shot-orbit DEG`: orbit the chase camera this many degrees about
    /// the player (counter-clockwise from above) before `--world-shot` settles —
    /// how a live capture puts the sought eye behind a wall to show
    /// `camera.md` §3.11's sweep pulling it in. A probe pose, not a verb.
    pub world_shot_orbit: Option<f32>,
    /// `--probe-seam DIR`: the B.3 live leg (see `App::run_probe_seam`).
    #[cfg(feature = "probes")]
    pub probe_seam: Option<PathBuf>,
    /// `--probe-door`: the B.8 live leg (see `App::run_probe_door`).
    #[cfg(feature = "probes")]
    pub probe_door: bool,
    /// `--probe-unequip`: the un-equip re-dress trace (roadmap: the kept helm).
    #[cfg(feature = "probes")]
    pub probe_unequip: bool,
    /// `--probe-d1 SECS`: item D1's live half — stand, print every non-player
    /// child's emitter frame against its drawn blade once a second, log off
    /// (see `App::run_probe_d1`).
    #[cfg(feature = "probes")]
    pub probe_d1: Option<f64>,
    /// `--chat-line TEXT` (repeatable): lines typed into the main chat entry once in
    /// the world, then a log-off (`App::run_chat_lines`). A measurement feeder for
    /// `ui/chat.md` §1–§2's path; `--trace-chat` shows what the pane got.
    pub chat_lines: Vec<String>,
    /// `--probe-d1-at LOC`: the stance to `@teleloc` to first (a sidecar's
    /// first line, verbatim; `docs/tools/ace/teleport-commands.md`).
    #[cfg(feature = "probes")]
    pub probe_d1_at: Option<String>,
    /// `--probe-d3 1`: item D3's live half — select the player, creatures, his
    /// wielded items and plain objects in turn and print the selected-object
    /// well's sends and answers (see `App::run_probe_d3`).
    #[cfg(feature = "probes")]
    pub probe_d3: Option<f64>,
    /// `--probe-d3-at LOC`: the stance to `@teleloc` to first.
    #[cfg(feature = "probes")]
    pub probe_d3_at: Option<String>,
    /// `--probe-door-stay`: the same leg, stopped INSIDE the building — B.9's
    /// round trip posed across a real doorway (see `App::door_stay_verdict`).
    ///
    /// It implies [`Args::probe_door`], because a flag that silently did
    /// nothing without the other one is a footgun on a leg you get two runs of.
    #[cfg(feature = "probes")]
    pub probe_door_stay: bool,
    /// `--probe-door-control`: the door leg with the server's own walks
    /// withheld from the body (`MoveDriver::set_suppress_server_walks`) — a
    /// type-6 approach answering the Use is consumed, counted and printed but
    /// never run, so every metre the leg logs is the body's own and the
    /// obstacle evidence cannot have been arranged by a server MoveTo. The Use
    /// itself is only ever sent once the bump has the body standing against
    /// the door, in both modes. Implies [`Args::probe_door`].
    #[cfg(feature = "probes")]
    pub probe_door_control: bool,
    /// `--probe-door-shots DIR`: the door leg writes a world capture (the
    /// production draw path, `capture_world_frame`) at two moments — the door
    /// just opened, seen from OUTSIDE where the body stands; and from INSIDE
    /// after the walk-on's about-turn, looking back at the doorway. The
    /// second is the reported "no door drawn from inside" framing, taken by the leg
    /// that is already there.
    #[cfg(feature = "probes")]
    pub probe_door_shots: Option<PathBuf>,
    /// `--probe-threshold DIR`: the threshold row's two live pictures — walk
    /// from the room into the doorway cell, face out (the chase camera in the
    /// room), face in (the camera outdoors), one capture each with the plan's
    /// cell line beside it (`acre::play::probes::threshold`).
    #[cfg(feature = "probes")]
    pub probe_threshold: Option<PathBuf>,
    /// The interaction gate (headless): log in, settle, then drive the
    /// §3.11–§3.15 pipeline with synthesized presses/moves/keys — panel
    /// toggles by key, toolbar and indicator button, the shared window's
    /// view swap, a chat window shown/moved/resized/closed, the content
    /// window dragged — writing a PNG per step into this directory; exit 0
    /// iff every check holds.
    #[cfg(feature = "probes")]
    pub probe_ui: Option<PathBuf>,
    /// `--probe-rows a,b,c` — run only these `--probe-ui` rows (plus whatever they
    /// depend on and the fixed smoke set). `list` prints the catalogue and stops.
    /// Absent means the full run, which is what a seam takes (ADR 0008).
    #[cfg(feature = "probes")]
    pub probe_rows: Option<String>,
    /// `--probe-watchdog SECS` — how long one row may take before the run is
    /// killed as a hang rather than left to sit (board defect 79).
    #[cfg(feature = "probes")]
    pub probe_watchdog: u64,
    /// `--frame-timing SECS` — the Frame-cadence row's measurement: once the
    /// world is up, hold the camera in orbit for SECS seconds, print one line
    /// per frame with the wall time of every stage of the loop, then the
    /// summary, the capture-cadence model, and log off. Needs `--character`.
    pub frame_timing: Option<u64>,
    /// The A11 acceptance harness: `--place WID:X,Y,WxH`. Log in, apply the saved
    /// array, put that one window at that box through the same `record_placement`
    /// a drag takes, force the `0x01A1` save and log off. A second run's `--probe`
    /// prints the array the server hands back, which is the whole test:
    /// move it, log out, log back in, find it where you left it.
    pub place: Option<(u32, Rect)>,
    /// `--probe-indoor` — B.9's live leg: the position an INDOOR character
    /// reports is one the server can stand it on again ([`run_probe_indoor`]).
    #[cfg(feature = "probes")]
    pub probe_indoor: bool,
    /// `--probe-packorder` — `world/inventory.md` §3.11.1's relogin order check
    /// ([`run_probe_packorder`]): the login blob's container order, filed and
    /// then re-served across a log-off.
    #[cfg(feature = "probes")]
    pub probe_packorder: bool,
    /// `--probe-frontend DIR` — the pre-world round trip
    /// ([`FrontendProbe`]): screen -> world -> screen -> world.
    #[cfg(feature = "probes")]
    pub probe_frontend: Option<PathBuf>,
    /// The player's `FullScreen` display preference (`ui/frontend.md` §3.2.1).
    /// It is a **preference**, not a mode: forcing the pre-world resolution
    /// overrides width and height and nothing else, so a full-screen player
    /// gets the character list on a full-screen 800x600 MODE.
    /// [NOT WITNESSED — every retail capture we hold is windowed; the arm is
    /// implemented as specced rather than hardcoded away.]
    pub full_screen: bool,
    /// `--trace-wire` — print one timestamped line per outbound message
    /// (`A·R82`). Pure instrument: it changes nothing this client sends, and it
    /// exists because `messages-outbound.md` §3.22.5.4 item 1 says the first
    /// thing to settle about the stale position is *"whether acre emits that
    /// final report"*, and no log this client had could answer it. The clock is
    /// the session clock, so a line pairs with the shard's own log by elapsed
    /// time rather than by wall clock.
    pub trace_wire: bool,
    /// `--trace-chat` — print every text the funnel takes (`ui/chat.md` §3.1) with
    /// its type and the windows that took it, on the console. Pure instrument: the
    /// pane is the same with or without it.
    pub trace_chat: bool,
    /// `--no-audio-device` — open no output device, so the engine takes
    /// `audio/sound.md` §3.1's no-device arm (effects forced off, every other play a
    /// silent no-op). A harness switch, not a retail one (item SN1).
    pub no_audio_device: bool,
    /// `--probe-logoff` — after `--probe`'s walk, leave by **Exit to Character
    /// Selection** (the §6.19 clear arm) instead of quitting, and report what rode
    /// with the log-off.
    ///
    /// It exists because `messages-outbound.md` §3.22.5.4 names the final position
    /// report as the first thing to measure about the stale position, and the two
    /// exits are not the same test: `--probe` alone quits the application, which is
    /// `LogOffServer` and a different section of the spec. This is the path the
    /// report actually took.
    #[cfg(feature = "probes")]
    pub probe_logoff: bool,
    /// `--probe-portal` — `world/portalspace.md`'s LIVE gate. Enter the world,
    /// time the whole `TeleportAnimState` ladder, then leave by Exit to Character
    /// Selection and time the log-off half. Prints one verdict line per check and
    /// exits non-zero if any FAILed.
    #[cfg(feature = "probes")]
    pub probe_portal: bool,
    /// `--debug-line` (item V): three lines of HUD text — `/loc`, the camera
    /// and the plan, timing and motion — drawn last over the composed HUD
    /// (`acre::debugline`). A developer flag, OFF by default: retail draws
    /// nothing like it.
    pub debug_line: bool,
    /// `--debug-line=minimal` (item DL1, 2026-10-05): the figures row alone (`N fps N ms
    /// worst N ms`, the large text) — no `/loc`, camera, motion or selection rows, so it costs
    /// next to nothing. Sets [`Self::debug_line`] too; plain `--debug-line` is the full line.
    pub debug_line_minimal: bool,
    /// `--capture` (item SD2, ADR 0005 D6): the screenshot key ALSO writes item V's
    /// debug capture — the PNG + `.txt` sidecar under `<user folder>\acre-debug\`
    /// (item LOGQ1, [`crate::userfiles::DEBUG_DIR`]), the door census beside it. OFF by
    /// default: the key then writes the player's screenshot alone
    /// (`acre-ScreenShot%05d.png` in the user folder).
    pub capture: bool,
    /// `--trace-steps` (item PH1): the player's free quantum line
    /// (`player step OK by nothing`) into the console too — QM2's every-quantum
    /// instrument. Off by default; refusals and slides print either way.
    pub trace_steps: bool,
    /// `--world-shot-at LOC` (item V): `--world-shot` with **no login** — the
    /// frame re-planned offline from a `/loc` (`debugline::offline_frame`).
    /// What a screenshot sidecar's command line passes.
    pub world_shot_at: Option<String>,
    /// `--world-shot-eye LOC`: the drawn eye a sidecar recorded, placed as-is.
    /// Absent, the default chase camera is swept behind the body.
    pub world_shot_eye: Option<String>,
    /// Item EXT19: `--world-shot-markers SPEC` — host markers drawn into the offline shot
    /// (`crate::markers::parse_spec`).
    pub world_shot_markers: Option<String>,
    /// `--world-shot-viewport X,Y,W,H`: the game viewport the frame was planned in.
    pub world_shot_viewport: Option<(i32, i32, i32, i32)>,
    /// `--world-shot-clock SECONDS`: the `Timer::cur_time` a sidecar recorded, so
    /// the replay's fog is the one its frame had (`render/sky.md` §3.8).
    pub world_shot_clock: Option<f64>,
    /// `--console-log DIR` / `--no-console-log` (item CL1, rig tooling): the
    /// per-launch console log, [`crate::play::consolelog`].
    pub console_log: crate::play::consolelog::ConsoleLogArg,
    /// `--log` (item LOGQ1): in the dist build ([`crate::play::consolelog::DIST_BUILD`])
    /// the default console log starts only with this; every other build has it on by
    /// default and the flag changes nothing. `--no-console-log` still wins.
    pub log: bool,
    /// Every value retail's sixteen switches wrote (`ui/prefs.md` §2.3.2), item CL1.
    pub launch: crate::cmdline::Launch,
}

impl Args {
    /// The local UDP port `Client::Connect` binds (`ui/prefs.md` §2.3.7): `-q` (1…65535) wins,
    /// else `Net.UserSpecifiedPort` from the preferences, else 0 (the OS picks).
    /// [DERIVED — §2.3.7: with `Net.ComputeUniquePort` on, retail derives the port from the
    /// interface address by a formula §2.3.7 does not state; ours then takes the same
    /// `-q` / `Net.UserSpecifiedPort` / 0 chain. The seed is off.]
    pub fn local_port(&self) -> u16 {
        if self.launch.outport != 0 {
            return self.launch.outport as u16;
        }
        self.preferences
            .u32("Net.UserSpecifiedPort")
            .map_or(0, |p| p as u16)
    }

    /// The launch takes an UNATTENDED path (`ui/frontend.md` §6.14 steps 1-3):
    /// it names its character or runs a probe / capture, so no one is at the
    /// keyboard to pick a character or read the console.
    pub fn is_unattended(&self) -> bool {
        (self.character.is_some() && !self.frontend_leg_named())
            || self.hud_shot.is_some()
            || self.world_shot.is_some()
            || self.probe_leg_named()
    }

    /// `--probe-frontend` is running (item PUB2: always false with the `probes` feature off,
    /// where the switch does not exist).
    #[cfg(feature = "probes")]
    fn frontend_leg_named(&self) -> bool {
        self.probe_frontend.is_some()
    }

    #[cfg(not(feature = "probes"))]
    fn frontend_leg_named(&self) -> bool {
        false
    }

    /// One of the live legs is named (item PUB2: always false with the `probes` feature off).
    #[cfg(feature = "probes")]
    fn probe_leg_named(&self) -> bool {
        self.probe
            || self.probe_ui.is_some()
            || self.probe_portal
            || self.probe_door
            || self.probe_threshold.is_some()
            || self.probe_unequip
            || self.probe_d1.is_some()
            || self.probe_d3.is_some()
            || self.probe_indoor
            || self.probe_packorder
    }

    #[cfg(not(feature = "probes"))]
    fn probe_leg_named(&self) -> bool {
        false
    }

    /// A `--probe-ui` run is scoring this launch (item PUB2: always false with the `probes`
    /// feature off). The HUD keeps its per-frame indicator and draw list for the gate's reads.
    #[cfg(feature = "probes")]
    pub fn probe_ui_running(&self) -> bool {
        self.probe_ui.is_some()
    }

    #[cfg(not(feature = "probes"))]
    pub fn probe_ui_running(&self) -> bool {
        false
    }

    /// **CL1:** where this launch's console log goes, or `None` for no log.
    /// `--no-console-log` wins; `--console-log DIR` forces it on into `DIR`;
    /// otherwise ON for a live interactive launch (a player at the keyboard) into
    /// `acre-debug` under `user_dir`, the resolved user folder (item LOGQ1; `None`
    /// = no folder was resolved, so no default log), OFF for an offline replay
    /// (`--world-shot-at`), a capture and every probe — the runs a gate reads the
    /// console of. **The dist build** (`DIST_BUILD`) adds one condition to the
    /// default: `--log` must be passed.
    pub fn console_log_dir(&self, user_dir: Option<&std::path::Path>) -> Option<PathBuf> {
        use crate::play::consolelog::{ConsoleLogArg, DIST_BUILD};
        match &self.console_log {
            ConsoleLogArg::Off => None,
            ConsoleLogArg::Dir(d) => Some(d.clone()),
            ConsoleLogArg::Default => {
                if self.world_shot_at.is_none()
                    && !self.is_unattended()
                    && (self.log || !DIST_BUILD)
                {
                    user_dir.map(crate::play::consolelog::default_dir)
                } else {
                    None
                }
            }
        }
    }
}

impl Args {
    /// The PLAY presentation — the launch's resolved pair, kept current by a live
    /// resolution change (`play::resolution`) — as `ui/frontend.md` §3.2.1's
    /// `LoadDisplayPreferences` hands it to the swap. `--size` is the `Display.Resolution`
    /// preference — the PLAY resolution — and it is never the pre-world size: that comes
    /// from the forced pair. **Item UP2:** this is the window's state, NOT the preference
    /// variable: the variable is [`Self::preferences`]' `Display.*` (the Config page writes
    /// it, the shutdown writer saves it), and nothing writes this back into it.
    pub fn display_preferences(&self) -> DisplayPreferences {
        DisplayPreferences {
            resolution: (self.width, self.height),
            full_screen: self.full_screen,
        }
    }

    /// KM2's start-up, applied to the session (item KM2b moved it out of
    /// `acre::run`: a decision that lives in a binary has no gate —
    /// `client/CLAUDE.md`, "File placement silently decides gateability").
    ///
    /// The preferences FILE is the base and the CLI layers over it
    /// ([`display::resolved`]); the resolved pair is the PLAY presentation. The pre-world
    /// presentation is not decided here — §3.2.1's force is, in [`display::Device`].
    ///
    /// **Item UP2 — `ui/prefs.md` §1 / `ui/widgets.md` §4.11.1: ONE store per variable.**
    /// `UserPreferences::Load` reads the file into the registered variables and the
    /// command line's layer sets the same variables at start; from then on a Config edit
    /// writes the variable (`SetValue` through the pointer) and `UserPreferences::Save`
    /// at shutdown writes the variables as they stand. So the CLI's display pair and its
    /// render overrides are written INTO the store here, once — and the writers below
    /// never write the window's state back over it.
    ///
    /// Item LOGHDR1: the resolved pair is what the console log's header names, so the
    /// binary calls this BEFORE it starts the log; the render-preferences error (if any)
    /// is returned for the caller to print once the log is running, as it was printed.
    pub fn apply_user_files(&mut self, up: crate::userfiles::StartUp) -> Result<(), String> {
        let mut prefs = up.prefs;
        let store = prefs.display_preferences();
        let resolved = display::resolved(
            store,
            self.size_from_cli.then_some((self.width, self.height)),
            self.full_screen_from_cli.then_some(self.full_screen),
        );
        self.width = resolved.resolution.0;
        self.height = resolved.resolution.1;
        self.full_screen = resolved.full_screen;
        if self.size_from_cli || self.full_screen_from_cli {
            prefs.set_display_preferences(&resolved);
        }
        self.preferences = prefs;
        self.user_files = Some(up.files);
        self.fold_render_overrides()
            .map_err(|e| format!("render preferences: {e}"))
    }

    /// The keymap FILE's bytes, when one sits in the user-file folder
    /// (`types/enums.md` §11.6.2). `None` is the missing-file branch: the two DAT
    /// records alone.
    pub fn keymap_bytes(&self) -> Option<Vec<u8>> {
        let files = self.user_files.as_ref()?;
        std::fs::read(&files.keymap).ok()
    }

    /// `UserPreferences::Save` alone (`ui/prefs.md` §2.2) — the preferences file, written
    /// as the shutdown writer writes it. The keyboard panel's *Save As...* runs it (§6.33.9).
    /// Item UP2: the variables as they stand ([`Self::preferences`]), nothing overlaid.
    pub fn save_preferences(&self) {
        let Some(files) = self.user_files.as_ref() else {
            return;
        };
        crate::userfiles::shutdown(&crate::userfiles::RealHost, files, &self.preferences, None);
    }

    /// `gmClient::Cleanup` + `Client::CleanupPreferences` (`ui/prefs.md` §2.2):
    /// at shutdown the whole live keymap and all 43 preferences go back into the
    /// folder, under this client's own names (ADR 0005 D3). **Item UP2:** the 43 are the
    /// variables as they stand ([`Self::preferences`] — the file's values, the start's
    /// command-line layer, every Config edit since); nothing re-derives a preference from
    /// the window's state here (a `--size` run saves that size because the start wrote it
    /// into the variable).
    pub fn save_user_files(&self, keymap: Option<Vec<u8>>) {
        let Some(files) = self.user_files.as_ref() else {
            return;
        };
        crate::userfiles::shutdown(
            &crate::userfiles::RealHost,
            files,
            &self.preferences,
            keymap.as_deref(),
        );
        println!(
            "user files: wrote {} and {}",
            files.keymap_name,
            files
                .prefs
                .file_name()
                .map_or_else(String::new, |n| n.to_string_lossy().into_owned())
        );
    }

    /// Item OP3: [`Self::render_preferences`] written into the store and the command-line
    /// overrides cleared, so the store alone answers from here on and a Config edit to it
    /// is what the next frame's preference diff sees.
    pub fn fold_render_overrides(&mut self) -> Result<(), String> {
        let p = self.render_preferences()?;
        self.preferences.set_render_preferences(&p);
        self.draw_distance = None;
        self.landscape_texture_detail = None;
        self.environment_texture_detail = None;
        self.texture_filtering = None;
        self.automatic_degrades = None;
        self.graphics_performance = None;
        self.degrade_distance = None;
        Ok(())
    }

    /// The player's stored render preferences (`world/cells.md` §3.8).
    ///
    /// The radius reaches `LScape` as an ARGUMENT through exactly this one
    /// call site. It was `$AC_LOAD_RADIUS` until B.5, and the shape worth
    /// keeping is why that was wrong: the radius was **already** a parameter
    /// of `LScape`, correctly, and the call site undid that by handing it a
    /// process global. A correct local decision can be reversed one layer up,
    /// and nothing at either layer looks wrong on its own.
    pub fn render_preferences(&self) -> Result<RenderPreferences, String> {
        // KM2's precedence: the preferences FILE is the base — every registration
        // seed when there is none — and a CLI flag layers over it, the way
        // retail's `-prefs` and its registry variables layer (`ui/prefs.md` §2.2).
        let base = self.preferences.render_preferences();
        let p = match self.draw_distance {
            Some(d) => RenderPreferences {
                landscape_draw_distance: RenderPreferences::with_draw_distance(d)?
                    .landscape_draw_distance,
                ..base
            },
            None => base,
        };
        let p = match self.landscape_texture_detail {
            Some(d) => p.with_landscape_texture_detail(d)?,
            None => p,
        };
        let p = match self.environment_texture_detail {
            Some(d) => p.with_environment_texture_detail(d)?,
            None => p,
        };
        let p = match self.texture_filtering {
            Some(i) => p.with_texture_filtering(i)?,
            None => p,
        };
        let p = match self.automatic_degrades {
            Some(on) => p.with_automatic_degrades(on)?,
            None => p,
        };
        let p = match self.graphics_performance {
            Some(b) => p.with_graphics_performance(b)?,
            None => p,
        };
        match self.degrade_distance {
            Some(m) => p.with_degrade_distance(m),
            None => Ok(p),
        }
    }
}

/// The OS window's caption (A2.1e). **[DERIVED]** — `ui/frontend.md` §3.2.1 follows
/// `Device::Init` into `CreateWindowExA` for the window's *size* and *style* and
/// says nothing about `lpWindowName`; no section of `specs/` names a title, and a
/// full-text search for one finds only `panels.md`'s `MessageBoxA(…, "Asheron's
/// Call Error", …)` captions, which are a different string.
///
/// The value is the retail client's, 2026-09-09: its caption reads *"Asheron's
/// Call"*, and ours read `acre — Rare` — the character name, which retail
/// never puts there. So the title is fixed for the life of the process and does
/// not change when a character is entered. Wrong = the wrong words in a title
/// bar, which is why this is a one-line reading rather than an RE item.
pub const WINDOW_TITLE: &str = "Asheron's Call";

/// The three portal singletons the sheet reads (`types/character.md` §3.9) — the one
/// copy (item DP2): the headless `acre` binary uses it too.
pub fn sheet_tables(install: &Path) -> Result<ac_character::Tables, String> {
    let mut portal = Container::open(&install.join("client_portal.dat"))
        .map_err(|e| format!("client_portal.dat: open: {e}"))?;
    let mut read = |did: DataId| -> Result<Vec<u8>, String> {
        let entry = portal
            .lookup(did)
            .map_err(|e| format!("{did}: lookup: {e}"))?
            .ok_or_else(|| format!("{did} is not in the portal"))?;
        portal.read(&entry).map_err(|e| format!("{did}: read: {e}"))
    };
    let vitals = read(ac_dat::charsheet::ATTRIBUTE_2ND_TABLE_DID)?;
    let skills = read(ac_dat::charsheet::SKILL_TABLE_DID)?;
    let xp = read(ac_dat::charsheet::XP_TABLE_DID)?;
    Ok(ac_character::Tables {
        vitals: ac_dat::charsheet::Attribute2ndTable::parse(&vitals)
            .map_err(|e| format!("ATTRIBUTE_2ND_TABLE: {e}"))?,
        skills: ac_dat::charsheet::SkillTable::parse(&skills)
            .map_err(|e| format!("SKILL_TABLE: {e}"))?,
        xp: ac_dat::charsheet::ExperienceTable::parse(&xp).map_err(|e| format!("XP_TABLE: {e}"))?,
    })
}

pub fn spell_book(install: &Path) -> Result<ac_magic::SpellBook, String> {
    use ac_dat::spell::{
        SpellComponentTable, SpellTable, SPELL_COMPONENT_TABLE_DID, SPELL_TABLE_DID,
    };
    let mut portal = Container::open(&install.join("client_portal.dat"))
        .map_err(|e| format!("client_portal.dat: {e}"))?;
    let mut read = |did: DataId| -> Result<Vec<u8>, String> {
        let e = portal
            .lookup(did)
            .map_err(|e| e.to_string())?
            .ok_or_else(|| format!("{did:?} missing"))?;
        portal.read(&e).map_err(|e| e.to_string())
    };
    let spells = SpellTable::parse(&read(SPELL_TABLE_DID)?).map_err(|e| e.to_string())?;
    let comps =
        SpellComponentTable::parse(&read(SPELL_COMPONENT_TABLE_DID)?).map_err(|e| e.to_string())?;
    Ok(ac_magic::SpellBook::new(spells, comps))
}

// -------------------------------------------------------------------------------------
// GPU state
// -------------------------------------------------------------------------------------

/// The HUD overlay: the composed frame uploaded 1:1 at the window's size
/// (`widgets.md` §3.6 — no 800×600 stretch, no aspect distortion) and drawn
/// over the world as one screen quad. Recreated at each resize.
pub struct Overlay {
    pub pipeline: wgpu::RenderPipeline,
    pub bind: wgpu::BindGroup,
    pub texture: wgpu::Texture,
    pub size: (u32, u32),
}

impl Overlay {
    /// **The composite space, in one place** (board defect 44). `compose_hud`
    /// hands the overlay a finished 8-bit HUD in the display-referred space
    /// `widgets.md` §3.2's BlitLaw and §4.5's ink both compose in — the
    /// arithmetic is on the ENCODED bytes, the way a 1999 D3D client's frame
    /// buffer does it. So the overlay's target must be the surface's format
    /// with any sRGB suffix removed: a `*UnormSrgb` attachment would make the
    /// blender decode both sides to linear light, blend there, and re-encode,
    /// which leaves far more of the world showing through every translucent
    /// HUD fill than the same alpha does on the CPU. That is what made the
    /// tabbed panels look backdrop-less over bright daylight terrain while
    /// the very same frame, composed by `--hud-shot`, read solid black.
    ///
    /// Both callers go through here, and so does the gate, so the pipeline's
    /// target format and the attachment can never disagree.
    pub fn target_format(surface: wgpu::TextureFormat) -> wgpu::TextureFormat {
        surface.remove_srgb_suffix()
    }

    /// The attachment the HUD pass draws into: the very same swapchain image
    /// the world pass just wrote, viewed as raw bytes. The surface is
    /// configured with this as an extra `view_format`, so it is one texture
    /// and two views, never a copy.
    pub fn attachment_view(
        target: &wgpu::Texture,
        surface: wgpu::TextureFormat,
    ) -> wgpu::TextureView {
        target.create_view(&wgpu::TextureViewDescriptor {
            format: Some(Overlay::target_format(surface)),
            ..Default::default()
        })
    }

    pub fn new(device: &wgpu::Device, format: wgpu::TextureFormat, w: u32, h: u32) -> Overlay {
        let (w, h) = (w.max(1), h.max(1));
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("hud-overlay"),
            source: wgpu::ShaderSource::Wgsl(
                r#"
@group(0) @binding(0) var t: texture_2d<f32>;
@group(0) @binding(1) var s: sampler;
struct VOut { @builtin(position) pos: vec4f, @location(0) uv: vec2f }
@vertex fn vs(@builtin(vertex_index) i: u32) -> VOut {
  var out: VOut;
  let uv = vec2f(f32((i << 1u) & 2u), f32(i & 2u));
  out.pos = vec4f(uv * vec2f(2.0, -2.0) + vec2f(-1.0, 1.0), 0.0, 1.0);
  out.uv = uv;
  return out;
}
@fragment fn fs(in: VOut) -> @location(0) vec4f {
  return textureSample(t, s, in.uv);
}
"#
                .into(),
            ),
        });
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("hud-canvas"),
            size: wgpu::Extent3d {
                width: w,
                height: h,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            // **NOT** `Rgba8UnormSrgb`. `compose_hud` hands us the finished
            // 8-bit HUD in the same display-referred space `widgets.md`
            // §3.2's BlitLaw composes in, and §4.5's ink blends in — the
            // arithmetic is on the ENCODED bytes, exactly as a 1999 D3D
            // client's frame buffer does it. Declaring the texture sRGB makes
            // the sampler decode those bytes to linear and the blend below
            // run in linear light, which leaves far more of the world
            // showing through every translucent HUD fill than the same
            // alpha does on the CPU: board defect 44. See [`Overlay::new`]'s
            // `format` argument for the other half.
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        let view = texture.create_view(&Default::default());
        // 1:1 texels → pixels: nearest keeps the composed HUD crisp.
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            mag_filter: wgpu::FilterMode::Nearest,
            min_filter: wgpu::FilterMode::Nearest,
            ..Default::default()
        });
        let layout = ac_render::renderer::texture_bind_group_layout(device, "hud-overlay");
        let bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("hud-overlay"),
            layout: &layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(&view),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::Sampler(&sampler),
                },
            ],
        });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("hud-overlay"),
            bind_group_layouts: &[&layout],
            push_constant_ranges: &[],
        });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("hud-overlay"),
            layout: Some(&pipeline_layout),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs"),
                buffers: &[],
                compilation_options: Default::default(),
            },
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs"),
                targets: &[Some(wgpu::ColorTargetState {
                    format,
                    blend: Some(wgpu::BlendState::ALPHA_BLENDING),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
                compilation_options: Default::default(),
            }),
            primitive: Default::default(),
            depth_stencil: None,
            multisample: Default::default(),
            multiview: None,
            cache: None,
        });
        Overlay {
            pipeline,
            bind,
            texture,
            size: (w, h),
        }
    }

    /// Upload one region of the overlay — `rect` in overlay pixels, `rgba`
    /// exactly `rect.w × rect.h × 4` bytes, row-major. A region that does not
    /// fit the overlay (a resize landed under the caller) is skipped.
    pub fn upload_region(&self, queue: &wgpu::Queue, rect: ac_ui::draw::Rect, rgba: &[u8]) {
        let (w, h) = self.size;
        if rect.x < 0
            || rect.y < 0
            || rect.w <= 0
            || rect.h <= 0
            || rect.x as u32 + rect.w as u32 > w
            || rect.y as u32 + rect.h as u32 > h
            || rgba.len() != (rect.w * rect.h * 4) as usize
        {
            return;
        }
        queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &self.texture,
                mip_level: 0,
                origin: wgpu::Origin3d {
                    x: rect.x as u32,
                    y: rect.y as u32,
                    z: 0,
                },
                aspect: wgpu::TextureAspect::All,
            },
            rgba,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(rect.w as u32 * 4),
                rows_per_image: Some(rect.h as u32),
            },
            wgpu::Extent3d {
                width: rect.w as u32,
                height: rect.h as u32,
                depth_or_array_layers: 1,
            },
        );
    }

    /// Upload a composed frame of exactly this overlay's size; a frame of
    /// another size (composed before a resize landed) is skipped — the next
    /// recompose is at the new size.
    pub fn upload(&self, queue: &wgpu::Queue, rgba: &[u8]) {
        let (w, h) = self.size;
        if rgba.len() != (w * h * 4) as usize {
            return;
        }
        queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &self.texture,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            rgba,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(w * 4),
                rows_per_image: Some(h),
            },
            wgpu::Extent3d {
                width: w,
                height: h,
                depth_or_array_layers: 1,
            },
        );
    }
}

/// `CursorManager`'s handle for the cursor currently shown — the (DID, hotspot)
/// pair `cursor_cache` is keyed by.
pub type CursorToken = Option<(u32, (u16, u16))>;

/// The window, device and swapchain, without anything world-shaped hanging off
/// them — what the pre-world screens draw on and what world entry inherits.
pub struct GfxCarry {
    pub window: std::sync::Arc<Window>,
    pub surface: wgpu::Surface<'static>,
    pub device: wgpu::Device,
    pub queue: wgpu::Queue,
    /// The presentation: `width × height` is the preference's W × H — the back buffer's size,
    /// which every frame-size reader takes (item VB2, `render/pipeline.md` §3.10.5.2 CLIENT
    /// (2)–(3)); the swap chain is configured from [`Self::back`] at the client size.
    pub config: wgpu::SurfaceConfiguration,
    /// The W × H back buffer every frame draws into, flipped 1:1 into the client-sized swap
    /// chain (item VB2).
    pub back: crate::play::resolution::BackBuffer,
    /// The surface's offered present modes (item OP3: `ChangePresentation` re-chooses).
    pub present_modes: Vec<wgpu::PresentMode>,
    pub overlay: Overlay,
    /// The UI's surface objects as quads (item DD1, ADR 0013 C1) — the front end's and the
    /// HUD's, carried across the swaps with the window.
    pub ui: crate::play::uiquads::UiQuads,
    pub cursor_cache: HashMap<(u32, (u16, u16)), winit::window::CustomCursor>,
    /// Item LNXWIN2 (off Windows; always `None` on Windows): the windowed client size the last
    /// presentation change asked for, until a `Resized` confirms it.
    pub pending_client: Option<crate::play::resolution::PendingClient>,
}

pub struct Gfx {
    pub window: std::sync::Arc<Window>,
    pub surface: wgpu::Surface<'static>,
    pub device: wgpu::Device,
    pub queue: wgpu::Queue,
    /// The presentation: `width × height` is the preference's W × H — the back buffer's size,
    /// which every frame-size reader takes (item VB2, `render/pipeline.md` §3.10.5.2 CLIENT
    /// (2)–(3)); the swap chain is configured from [`Self::back`] at the client size.
    pub config: wgpu::SurfaceConfiguration,
    /// The W × H back buffer every frame draws into, flipped 1:1 into the client-sized swap
    /// chain (item VB2).
    pub back: crate::play::resolution::BackBuffer,
    /// The surface's offered present modes (item OP3: `ChangePresentation` re-chooses).
    pub present_modes: Vec<wgpu::PresentMode>,
    pub depth: DepthTarget,
    /// The world's renderers, as ONE thing, in a lib crate
    /// ([`acre::worldframe::WorldGpu`]). They were four fields here; the
    /// `--world-shot` row moved them out because a decision that lives in a
    /// binary has no gate, and the capture path kept diverging from this one.
    pub world: crate::worldframe::WorldGpu,
    pub overlay: Overlay,
    /// The UI's surface objects as quads — one per owner (item DD1, ADR 0013 C1).
    pub ui: crate::play::uiquads::UiQuads,
    /// Item LNXWIN2 (off Windows; always `None` on Windows): the windowed client size the last
    /// presentation change asked for, until a `Resized` confirms it.
    pub pending_client: Option<crate::play::resolution::PendingClient>,
    /// Item EXT19: the host markers' pass, made the first frame a marker is drawn.
    pub markers: Option<crate::markers::MarkerPass>,
    /// Item EXT32: the host's 2-D pass, made the first frame the host draws.
    pub host_draw: Option<crate::hostdraw::HostDrawPass>,
}

// -------------------------------------------------------------------------------------
// The app
// -------------------------------------------------------------------------------------

/// Item LF4 — the message of a body access on a path that runs only once the player's body
/// exists (a probe leg, a per-frame world body gated in `frame`, or a reader its caller gated).
pub const BODY: &str = "the player's body: built at his 0xF745 (item LF4)";

/// `CPlayerSystem`'s `DISCONNECT_TIME` (`physics/frame.md` §3.7 W1a, `[F]` 40.0): the seconds
/// down after which W1a's link arm raises `ServerDied` (item FT7).
pub const DISCONNECT_TIME: f64 = 40.0;

pub struct App {
    pub args: Args,
    /// Item EXT1 (ADR 0005 D9): the attached extensions; `NoExtensions` in the `acre` binary.
    pub ext: Box<dyn crate::ext::Extensions>,
    /// Item EXT2: the OS window is hidden on the host's request — the frame skips the draw
    /// and the present until it is shown again (`App::set_os_window_visible`).
    pub os_window_hidden: bool,
    pub socket: UdpSocket,
    pub session: Session,
    /// **Item LF4 — the player's body, the world half** (`ui/frontend.md` §3.6.5.3 item 5): the
    /// gameplay UI is built in the frame `0xF657` goes out, with no player; the body (the
    /// `Sim` and its movement driver) is built at the player's own `0xF745`
    /// ([`App::player_create_arm`]). `None` until then — every reader takes its no-player arm.
    pub driver: Option<MoveDriver>,
    /// `CPhysics::last_update` while there is no body (`physics/frame.md` §3.4, A·R149): the
    /// process sweep keeps running with no world; the body's `Sim` continues from it.
    pub process_sweep: ac_physics::time::Sweep,
    /// **Item LF5** — the player's own `0xF748` / `0xF74C` that reached the App with no body,
    /// replayed at the body's build (`ui/frontend.md` §3.6.5.3 item 6). Item FX6: the ones
    /// before his create are parked by the SESSION (his stub's list, replayed after the
    /// weenie's `0x0013` run); only a position-less create's window still lands here.
    pub held_player_physics: Vec<crate::Event>,
    /// **Item LK1** — each object's cooldown pie bucket (`widgets.md` §4.2.1 (d)) and its last
    /// heartbeat, `UIElement_UIItem`'s `m_lastHeartbeat` (1.0 s).
    /// Item FT1 — per UIItem cell `(element id, slot)`: the object the pie was computed for
    /// and its bucket (`widgets.md` §4.2.1 (d)); 0 off cooldown.
    pub cooldown_buckets: HashMap<(u32, usize), (u32, u8)>,
    /// Item FT1 — per UIItem cell: `m_lastHeartbeat` (§4.2.1 (c); a new cell seeds 0).
    pub cooldown_beats: HashMap<(u32, usize), f64>,
    /// Item FT1 — the tree's visibility revision the `0x18` edges last ran at.
    pub visibility_rev_seen: u64,
    pub land: Landscapes,
    /// The doors around the body — `collision.md` §3.13 and
    /// `messages-inbound.md` §3.7.11. Held here and not in [`Landscapes`]
    /// because it is the WIRE that changes it: a `0xF74C` starts a swing, and
    /// the collision surface only ever sees the geometry that swing produces.
    pub doors: crate::doors::Doors,
    /// Item CO2: every NON-door object on the collision surface — creatures,
    /// NPCs, the lifestone, the forge, other players and the local player's
    /// own body (`collision.md` §3.15).
    pub shadows: crate::shadows::Shadows,
    /// Item MO1 — the doors' `CPhysics::UseTime` gate (`physics/quantum.md` §1 item 1:
    /// the sweep runs iff ≥ `MIN_QUANTUM` elapsed) and their clock (§3.1 step 4's
    /// ladder: `HUGE_QUANTUM` discard, 0.2 s chunks, the carried tail).
    /// Item DS1 — every unparented, positioned object's shadow registration as the last
    /// tick filed it (the player's included): who the doors' re-solidify probe asks
    /// (`collision.md` §3.13.2 (1)).
    pub shadow_bodies: Vec<crate::play::world::ShadowBody>,
    /// **Item SC3** — every body's registration on the persistent per-cell lists, by id
    /// (`world/cells.md` §3.8.3), and every door's entry.
    pub shadow_regs: std::collections::HashMap<u32, crate::play::world::ShadowReg>,
    pub door_shadow_regs: std::collections::HashMap<u32, (u32, ac_physics::collide::DynObject)>,
    /// The `Landscapes::residency_gen` the registrations were last checked against.
    pub shadow_regs_gen: u64,
    /// Item HB1: the `Session::house_rev` the collision surface's house table was
    /// last built from (`physics/collision.md` §3.16.3 step 5); rebuilt on a change.
    pub house_rev_seen: u64,
    /// Item VP1: the world viewport the last `viewport:` log line named
    /// (`ui/panels.md` §5.3.9) — a change is logged with its aspect and lens.
    pub last_game_viewport: Option<ac_ui::layout::Rect>,
    pub doors_clock: ac_physics::time::Stepper,
    pub doors_quanta: Vec<f64>,
    /// **Item SW2** — this sweep's doors step (a door swings or re-solidifies, and the
    /// shared clock has quanta): they are entries of the one sweep, re-filed after it.
    pub doors_stepping: bool,
    /// **Item SW2** — `SmartBox::PlayerPhysicsUpdatedCallback` runs at the player's slot of
    /// the sweep (`collision.md` §3.15.6 item 4), so `UpdateCamera`'s target is the targeted
    /// object as it stood THERE: recorded inside his entry, read by `App::camera_target`.
    pub camera_target_at_slot: Option<(u32, glam::Vec3, glam::Quat)>,
    /// The `MOVEMENT` arm's posed objects (`acre::motions`) and the
    /// gravity bodies (`acre::bodies`), ticked beside the doors (PL1).
    pub motions: crate::motions::Motions,
    pub bodies: crate::bodies::Bodies,
    /// **Item PH1** — `CObjectMaint`'s lost-cell table and destruction queue
    /// (`world/objects.md` §3.8.1): what a crossing releases, what it drains,
    /// and the 25 s delete. Run once a frame by [`App::maintain_objects`].
    pub objmaint: crate::objmaint::ObjectMaint,
    /// **Item FT2b** — the positions this frame's maintenance adopted (its report's
    /// `adopted`), the event `movers_reshaped` reads.
    pub adopted_positions: Vec<u32>,
    /// **Item SW3** — the static owners whose kept pose (FT3: built once, kept — a static
    /// never moves; item SW4: on the owner's own effects record, `ObjectEffects::pose`) is
    /// still to build: queued at the static's registration and at the residency event, built
    /// on the next sweep; one whose home cell is not resident yet stays queued.
    pub owed_static_poses: Vec<u32>,
    /// **Item FT3** — a `ChangePosition` changed the residency: the parked cell statics'
    /// emitters are re-checked on the next tick (item DC1's arm, at its event).
    pub emitter_residency_due: bool,
    /// **Item TP1e** — each lit placed object's registered lights, by gid:
    /// `(STATIC_PS, the lights)` (`CPartArray::InitLights`, `lighting.md` §3.1).
    pub object_light_regs:
        std::collections::BTreeMap<u32, (bool, Vec<ac_world::block::BlockLight>)>,
    /// **Item LE1** — each dynamic object's Setup lights as instantiated (lit or
    /// not): what `CPartArray::InitLights` builds a LIGHTLIST from when its
    /// `LIGHTING_ON_PS` comes on (`render/lighting.md` §3.2.1(b)).
    /// Item LE2 — kept as the Setup's own `LIGHTINFO`s (their `offset`) and the
    /// object's scale, so each light is composed from the object's CURRENT frame
    /// (`render/lighting.md` §3.2.1(d)).
    pub object_setup_lights: std::collections::HashMap<u32, (Vec<ac_dat::setup::Light>, [f32; 3])>,
    /// **Item LE1** — per object, the last server `PhysicsState` word `set_state`
    /// saw and the `LIGHTING_ON_PS` the object holds now (the word's bit, or a
    /// `SetLightHook`'s).
    pub object_lit: std::collections::HashMap<u32, (u32, bool)>,
    /// **Item PH1** — the steady sweep's counts, printed beside the `physics`
    /// sub-terms on the crossing line.
    pub sweep_counts: crate::objmaint::SweepCounts,
    pub dats: Dats,
    pub ui: UiEnv,
    pub tables: ac_character::Tables,
    pub spell_table: ac_magic::SpellBook,
    pub char_name: String,
    /// `UIFlow` (`ui/frontend.md` §3) — the singleton, held by whichever stage
    /// is up. §3.2 destroys the outgoing *screen*; the flow and its
    /// [`acre::flow::UiPersistantData`] are exactly what does NOT go with
    /// it, so the value is handed between [`Frontend`] and [`App`] rather than
    /// rebuilt. There is one of it in the process at any moment.
    pub flow: UiFlow,
    /// `Device` (`ui/frontend.md` §3.2.1) -- the display override, handed
    /// across the swap for the same reason the flow is: there is one device in
    /// the process, and `gmGamePlayUI`'s constructor and destructor are the two
    /// bodies that write it. **This half of the client is the one that holds the
    /// override RELEASED.**
    pub device: Device,
    /// The GAMEPLAY -> CHARACTERMANAGEMENT swap has committed and `Client`
    /// should hand the window back (§3.4's `gmGamePlayUI::Update` edge).
    pub to_char_select: bool,
    /// Item NW2 — the gameplay screen has gone and DISCONNECTED is queued
    /// ([`Self::leave_for_disconnected`]); `Client::advance` hands the flow to the front end.
    pub to_disconnected: bool,
    /// Item NW2 — `EndSession`'s once-latch (`gmGamePlayUI` +0xC4): its `0xF653` went out.
    pub end_session_sent: bool,
    /// `--probe-logoff`: when the log-off was requested, and the verdict the walk
    /// had already reached. `None` until the leg asks to leave (A·R82).
    pub probe_logoff_at: Option<f64>,
    pub probe_logoff_ok: bool,
    /// A `0xF658` arrived while in-world — the trigger for that edge.
    pub char_set_in_world: bool,
    /// The character is standing in an **interior cell** and the world was built
    /// from it (`world/envcell.md` §3.11 — roadmap B.1b).
    ///
    /// The C4.2 refusal is unchanged in substance: this client still declines to
    /// simulate an interior cell (`collision.md` §5), and B.2 is the item that
    /// removes it. What this flag changes is that the refusal no longer ends the
    /// process before a frame is drawn — which mattered because a freshly created
    /// character always spawns indoors, so the creator's own screens could never
    /// be followed into the world. The room is drawn and then HELD:
    ///
    /// * no physics step and no `set_raw_state`, so the body cannot move and
    ///   cannot fall through a floor that was never built;
    /// * no landblock collision load and no block-crossing rebuild — both are
    ///   answers to a position that is not going to change.
    ///
    /// Everything else — the socket, the HUD, chat, panels, the camera — runs
    /// exactly as outdoors.
    pub indoor: bool,
    /// The `objcell_id` the current scene was built for — `CellManager`'s
    /// `load_pos.objcell_id` (`portals.md` §4.1 step 9).
    ///
    /// §4.1 step 3's early-out reads it: "if the id equals `load_pos.objcell_id`
    /// **and** `curr_cell != NULL`, skip to step 9. Re-entering the same cell
    /// does nothing." Before B.8 the client kept only the BLOCK word, which
    /// cannot see a landscape→`EnvCell` crossing at all: both sides of a
    /// building's doorway are in the same block.
    pub scene_cell: u32,
    /// The player's own `ObjectCreate` landed (in `enter()`, before this App
    /// existed) and its `ChangePosition(pos, blocking = 1)` — the square load —
    /// has not run yet (`world/portals.md` §4.4.1; `ui/frontend.md` §3.2.2).
    /// Consumed by [`App::object_create_arm`] on the first net pump.
    pub world_load_owed: bool,
    /// The §3.2.2 line has been printed for this stay (`App::report_resize_sequence`).
    pub portal_resize_reported: bool,
    /// A `Resized` to a size the presentation did not set has been reported once.
    pub resized_report_made: bool,

    /// The process's monotone counter — the ONE raw clock. Read through
    /// [`App::read_wall_clock`] and nowhere else, so the read is countable:
    /// `physics/frame.md` §3.4 latches `Timer::cur_time` once per main-loop
    /// iteration (`Timer::update_time` from `Client::UseTime`) and every
    /// consumer reads that latched value.
    pub t0: Instant,
    /// `Timer` — the latch. [`App::latch_clock`] writes it once per frame;
    /// [`App::now`] is what physics, the camera, the doors, portal space and
    /// the HUD timers all read.
    pub clock: Timer,
    /// The sky, the light and the fog (`render/lighting.md` §3.9's tail of
    /// `SmartBox::UseTime`) — [`crate::atmosphere::AtmosphereClock`], on [`Self::clock`].
    pub atmos: crate::atmosphere::AtmosphereClock,
    /// How many times the raw counter has been read — the regression check's
    /// witness that a frame reads it exactly once.
    pub wall_clock_reads: u64,
    /// The physics sweep's `delta` this frame, `None` when the 30 Hz gate held
    /// (`Sim::sweep_delta`). The camera lerp steps on it and on nothing else —
    /// `render/camera.md` §3.4.1's one caller.
    pub sweep_delta: Option<f64>,
    /// Item CO5f: the player's step report from the interleaved sweep
    /// (`update_motions_and_bodies`), taken by `drive()` the same frame.
    pub player_step: Option<Result<Vec<crate::movement::Outgoing>, ac_physics::PhysicsError>>,
    pub buf: Vec<u8>,

    /// `ui/chat.md` §5.1: one pane per chat window — the main chat (8) and the four
    /// floaty windows (2–5) — filled ONLY through [`App::add_text_to_scroll`].
    pub chat_panes: Vec<crate::chatscroll::ChatPane>,
    /// §3.1's funnel state: the `@log` file and the taboo table.
    pub chat_funnel: crate::chatscroll::Funnel,
    pub stance: ServerStance,
    pub keys: MoveKeys,
    /// The last key snapshot applied to the raw state (the keys, typing) — a change is a
    /// key edge (item CS1).
    pub last_keys: Option<(crate::play::input::MoveKeys, bool)>,
    pub typing: bool,
    /// Item EXT9: the movement keys a host holds — forward, turn left, turn right. They stay
    /// applied while the player types (the chat box takes the keyboard, not the host's keys;
    /// the owner: VTank kept walking with the chat open).
    pub host_keys: [bool; 3],
    /// Item EXT19: the host's world markers (`Action::SetMarkers`), drawn over the 3-D view
    /// each frame by `crate::markers`. Empty for a player: nothing is drawn.
    pub markers: crate::markers::Markers,
    /// Item EXT32: the host's 2-D frame and textures (`Action::HostDraw` / `HostTexture`).
    pub host_draw: crate::hostdraw::HostDraw,
    /// `panels.md` §5.4.6 (A·R47 — board defect 51a): which chat window's
    /// entry is open while [`App::typing`] is set.
    ///
    /// The law is one registration: `gmMainChatUI::PostInit` is the ONLY
    /// place in the client that registers the `ChatCommands` and
    /// `ToggleChatEntry` input maps, so bare **Enter** and **Tab** reach the
    /// MAIN chat window and nothing else, whatever is focused. The four
    /// floaties register no map at all and are reachable only through the
    /// general focus-else-active rule — i.e. after a click into their own
    /// field, which is exactly the observed "click in first".
    pub chat_window: u32,
    pub draft: String,
    /// `ui/chat.md` §1–§2's state: the command table, the per-window history, the talk
    /// focus, the command source, the chat dialogs (`play::chat`).
    pub chat: crate::play::chat::ChatState,
    /// `m_strLogName` — `@log`'s file name (§6).
    pub chat_log_name: String,
    /// `ui/chat.md` §5.4's talk-focus menu and its tracker (item CH3).
    pub talk_focus: crate::play::talkfocus::TalkFocusMenu,
    /// The manager's active ROOT across trees and the gameplay root's kept focus
    /// (`ui/framework.md` §3.14.1, item POP1).
    pub root_activation: crate::play::talkfocus::RootActivation,
    /// `ui/chat.md` §5.5's Chat options page and §5.2's fade (item CH3).
    pub chat_options: crate::play::chatoptions::ChatOptionsPage,
    /// The spell bar (`panels.md` §6.4.2, item SB1).
    pub spellbar: crate::play::spellbar::SpellBar,
    /// The spell bar's name line `0x1000048B` (`UpdateCastButtonTooltip`).
    pub spellbar_name_line: Option<String>,
    /// `ACCWeenieObject::SetShortcutNum`'s ghosted flag per object (`panels.md` §6.22.6.1).
    pub ghosted_shortcuts: std::collections::HashSet<u32>,
    /// `CInvSlotModule::weaponReadySlot`'s object (`panels.md` §6.11.2.1), 0 when empty.
    pub weapon_ready_slot: u32,
    /// The Options > Character page (`panels.md` §6.10.2, item CO1).
    pub char_options: crate::play::charoptions::CharacterOptionsPage,
    /// The Options > Config page's Sound section (`ui/widgets.md` §4.10.1, item SN1).
    pub config_options: crate::play::configoptions::ConfigOptionsPage,
    /// The Keyboard Configuration panel (`ui/panels.md` §6.33, item KB1).
    pub kb: crate::play::keyboardui::KeyboardUi,
    /// `SoundManager` (`audio/sound.md`, item SN1) — `None` only until `init_sound`.
    pub sound: Option<ac_audio::SoundManager>,
    /// A Setup's `default_stable_id` (`dat/setup.md` field 18), per DID — a static's or a
    /// sky object's sound table (item SN2).
    pub sound_setup_stable: std::collections::HashMap<u32, Option<u32>>,
    /// `(owner, SoundType)` pairs whose table lacks the type, already logged once.
    pub sound_silent_logged: std::collections::HashSet<(u32, u32)>,
    /// `Ambient` (`audio/sound.md` §3.6, item SN3) — `None` only until `init_sound`.
    pub ambient: Option<ac_audio::ambient::Ambient>,
    /// The region's 37 `AmbientSTBDesc`s (`dat/region.md` §3.5), held for the ambient layer.
    pub ambient_regions: Vec<ac_dat::region::AmbientStb>,
    /// The player's cell at the last ambient rebuild (`ChangePosition`'s same-cell test).
    pub ambient_cell: u32,
    /// `ClientUISystem::m_bRadarBlank` (`ui/panels.md` §6.9.2) — `0xEA60`'s arm 6 sets it,
    /// every other fog arm clears it (item SN4).
    pub radar_blank: bool,
    /// Item EXT33: a host draws its own radar (RynthCore's SetRadarSuppressed): no blip is drawn
    /// or picked. Separate from [`App::radar_blank`], which the server's fog owns.
    pub host_radar_suppressed: bool,
    /// Item EXT33: a host hides the power bar (RynthCore's SetPowerbarSuppressed): the floaty
    /// `gmPowerbarUI` hears no notice; the combat model's build and the combat panel's meter run on.
    pub host_powerbar_suppressed: bool,
    /// Item EXT33: a host's per-channel floor under the world ambient light (0x00RRGGBB, 0 none;
    /// RynthCore's SetAmbientLightFloor). Applied to the frame's sky ambient after `sky_of`.
    pub host_ambient_floor: u32,
    /// Item EXT33: the last drawn frame's ambient, as the client asked for it and as drawn after
    /// the host's floor (0xFFRRGGBB each); `None` before the first world frame.
    pub ambient_drawn: Option<(u32, u32)>,
    /// The harness's own lines ([`App::log`]): the console's, never a pane's — no
    /// spec sentence puts them in a chat window. A probe reads them here.
    pub harness_lines: Vec<String>,
    /// `ACCWeenieObject::selectedID` — THE selection, one for the whole
    /// client: a world object clicked in 3D or an item cell clicked in a
    /// panel (`panels.md` §6.18's "the SELECTED object") — paired with the
    /// **composed name line** `m_pSelObjectName` shows.
    ///
    /// The line is stored, not recomputed at draw time, and that is the whole
    /// point: §6.18.1's `(of N)` is written by `HandleSelectionChanged` and
    /// **nothing subscribes to `CoinValue`**, so spending or gaining coin while
    /// a coin stack stays selected and unchanged leaves the number on screen
    /// stale until the selection or that stack's size changes. Composing it per
    /// frame would silently "fix" retail.
    pub selected: Option<(u32, String)>,
    /// `SmartBox::target_object_id` — `VividTargetIndicator::SetSelected`'s
    /// FILTERED id (`panels.md` §6.9.6.1(a), item D2): the selection, or 0 when
    /// it is the player, owned by the player, or IN_CONTAINER. Written only by
    /// [`App::vivid_set_selected`], on the events the spec names.
    pub vivid_target: u32,
    /// `ui/panels.md` §6.1.2's selected-object well (item D3): the two meters'
    /// shown/position state and the id their answers must match.
    pub well: crate::panels::well::Well,
    /// The `Position` §6.9.6 last projected for the indicator, by gid (item
    /// D2) — what the sidecar's `sel … at` clause reports.
    pub selection_at: Option<(u32, ac_types::position::Position)>,
    /// What was selected before it — `SelectionPreviousSelection`'s target
    /// (see [`App::select_previous`]). Pushed by every selection change,
    /// including a clear, so P brings back a target Escape dropped.
    pub prev_selected: Option<(u32, String)>,
    /// Item CP1 — `UpdateBuyRates(INVALID_DID)` ran for this session's first component row.
    pub components_buy_rates_seeded: bool,
    /// Item CP2 — the `ComponentTracker`'s add order: object id → add sequence
    /// (`panels.md` §6.4.3.1's head-insert order), and the next sequence number.
    pub component_seq: std::collections::HashMap<u32, u64>,
    pub component_seq_next: u64,
    /// The components rows as `components_update` last wrote them (item DD1 stage 2).
    pub components_shown: Option<crate::play::components::ComponentsShown>,
    /// `gmSpellComponentUI::m_bBroadcastSelection` (element +0x684, §6.4.3.1).
    pub components_broadcast: bool,
    /// The id the panel last highlighted a row for (element +0x5FC, §6.4.3.1).
    pub components_highlight_id: u32,
    /// Item SL2 — `CPlayerSystem::m_objectRangeCheckList` (`panels.md` §6.21.5.1):
    /// the one watch list, swept once per frame ([`App::calculate_object_range_checks`]).
    pub range_checks: crate::rangecheck::ObjectRangeChecks,
    /// `gmEnvPanelUI`'s band — the env window's world-interaction panels, one shown at a
    /// time (`panels.md` §5.4.3); the trade panel is shown through it (item TR1).
    pub trade_env: Option<ac_ui::toggles::DockedRegion>,
    /// The partner-name Text `0x1000007E` was set to `""` by `RecvNotice_CloseTrade`
    /// (`panels.md` §6.7.7 item 3, item TR3); the next `Reset` / `SetTradePartner` re-writes it.
    pub trade_partner_blanked: bool,
    /// The combat meter `0x10000050`'s position — the last `SetPowerbarLevel(PBM_COMBAT)`
    /// (`panels.md` §6.11.5 item 7, item CB2).
    pub combat_meter: f32,
    /// Objects whose `NODRAW_PS` this client last pushed to the device (item SF2).
    /// **Item PD1** — the device dynamics list was re-planned since `set_nodraw` last ran: a
    /// new or rebuilt object must take its word's `NODRAW_PS`.
    pub nodraw_due: bool,
    pub state_nodraw: std::collections::HashSet<u32>,
    /// `ClientCombatSystem::m_bTrackingTarget` (`render/camera.md` §3.12.1, item CB3).
    pub tracking_target: bool,
    /// The last PlayerOption `0x07` value seen — the `OnInitialize` / `OnChanged` edge.
    pub tracking_option_seen: Option<bool>,
    /// `CombatManeuverTable::Get` per `CombatTable` DID: whether it loaded
    /// (`dat/combat.md` §3.2, item CB3).
    pub combat_tables: HashMap<u32, bool>,
    /// `gmToolbarUI::m_idAmmoObject` (`panels.md` §6.11.8, item CB3).
    pub ammo_object: u32,
    /// The radar's `visible_object_table` (`panels.md` §6.11.6.2, item CB4).
    pub radar_set: crate::play::targeting::RadarSet,
    /// `beingRemoved` on the selected object while `Remove` fires its `SelectionChanged`
    /// (§6.11.6.4): `SelectNext` / `AutoTarget` skip it.
    pub being_removed: Option<u32>,
    /// `ClientCombatSystem::lastAttackedTime` (`+0x58`) — stamped by `0x01B2` / `0x01B4`.
    pub last_attacked_time: Option<f64>,
    /// `targetWillinglyLost` (`+0x46`) — Escape's / `CleanUpGameUI`'s deselect latch.
    pub target_willingly_lost: bool,
    /// `gmVendorUI`'s panel state (`panels.md` §6.6, item VW1) — shown through
    /// [`App::trade_env`], the same env band.
    pub vendor: crate::play::vendor::VendorPanel,
    /// `gmSalvageUI`'s panel state (`panels.md` §6.34, item SV1) — shown through
    /// [`App::trade_env`], the same env band.
    pub salvage: crate::play::salvage::SalvagePanel,
    /// `gmSlumlordUI`'s members (`ui/slumlord.md` §2) — item HP1.
    pub slumlord: crate::play::slumlord::SlumlordPanel,
    /// `gmBarberUI`'s members (`ui/barber.md`) — item BARBER1.
    pub barber: crate::play::barber::BarberPanel,
    /// `gmBookUI` (`ui/book.md`, item BK1).
    pub book: crate::play::book::BookPanel,
    /// `gmHouseUI`'s held `HouseData` — the World panel's House page (`ui/house.md`, item HT1).
    pub house: crate::play::house::HousePage,
    /// `ACCWeenieObject::tradeState` per object (`panels.md` §6.7.4) — client-local, 0 absent.
    pub trade_state: HashMap<u32, u32>,
    /// `ClientTradeSystem::attemptTradeToPlayerID` / `attemptTradeObjectID` (§6.7.5 item 2).
    pub trade_attempt: Option<(u32, u32)>,
    /// `CPhysicsPart::selected_object_in_view` (§6.21.5.1 item 7): set by the world
    /// draw, cleared by the hover pick, sticky otherwise.
    pub selected_object_in_view: bool,
    /// `CPhysicsPart::viewcone_check_object_id` — the in-view id, written only by
    /// `SmartBox::set_selected_object_id` (§6.21.5.1 item 5 step 5).
    pub viewcone_check_object_id: u32,
    /// `panels.md` §6.1.1: the selected-object Field's own `MediaMachine`
    /// program is `Pause(0.25, 0.25)` then a `State` media that leaves the
    /// state again, so the green plate `0x100001A0` is on for a quarter second
    /// after a selection and then gone. This is when that second entry is due,
    /// on the app clock; `None` when the Field is not in a selection state.
    pub sel_field_flash_until: Option<f64>,
    /// `gmExaminationUI::m_examineNewlySelectedItem` (panel + 0x61C) — §6.25.3's
    /// **re-entrancy guard, not a user preference**. Initialised `true` in the
    /// panel constructor; the one place retail clears it is around the spell
    /// panel's own `SetSelectedObject` on a component row, so the window does
    /// not bounce into examining the component it just selected. A client that
    /// models it as an option has invented a setting retail does not have.
    pub examine_newly_selected_item: bool,
    /// `UIElementManager`'s two cursor fields (`framework.md` §3.17.2) — the
    /// stored game-state default and the last-applied triple.
    pub cursor_mgr: CursorManager,
    /// The triple currently installed on the OS pointer. `--probe-ui` reads it;
    /// nothing else needs it, since the manager's own cache is the fast path.
    pub cursor_shown: Option<(u32, (u16, u16))>,
    /// DID + hotspot → the prepared OS cursor. Built lazily on the event loop,
    /// which is the only place `winit` can make one.
    pub cursor_cache: HashMap<(u32, (u16, u16)), winit::window::CustomCursor>,
    /// §6.18: `GenItemHolder::splitSize` / `::maxSplitSize` + the strip's
    /// visibility, reset by every selection change.
    pub split: bind::split::SplitStrip,
    /// Every editable Text in the gameplay tree but the chat entries (`widgets.md` §4.5.4)
    /// — item ED1; since ED2 the split-stack box's text lives here too.
    pub text_fields: crate::play::textfield::TextFields,
    /// `ItemExamineUI`'s inscription members (`panels.md` §6.25.9) — item ED2.
    pub inscription: crate::play::inscription::Inscription,
    /// `gmFellowshipUI::m_iidSelectedFellow` — the fellows list's selected fellow, read by
    /// Leader and Dismiss (`messages-outbound.md` §3.13.4) — item FE2.
    pub fellow_selected: Option<u32>,
    /// The Open/Close button's text as `UpdateButtons` last wrote it (`panels.md` §6.5.1
    /// item 2) — item FE3; `None` until a run found a fellowship.
    pub fellowship_open_label: Option<String>,
    /// `gmAllegianceUI::m_iidSelectedVassal` — the vassal list's selected row (`panels.md`
    /// §6.29, Kick's releaser) — item FE5.
    pub vassal_selected: Option<u32>,
    /// `gmCharacterTitleUI`'s table and rows (`panels.md` §6.27) — item TI1.
    pub title_panel: crate::play::titles::TitlePanel,
    /// `gmSpewBoxUI` (`panels.md` §6.32, item SX1): the pending `0x1A` lines and the
    /// rows on screen.
    pub spewbox: crate::play::spewbox::SpewBox,
    /// The ground container's window state and the opened-corpse set (`panels.md` §6.26,
    /// §6.11.6.5 — item LT1). `groundObject` itself is the session's.
    pub ground: crate::play::groundcontainer::GroundContainer,
    /// `gmFriendsUI`'s model and rows (`panels.md` §6.30) — item FR1.
    pub friends_panel: crate::play::friends::FriendsPanel,
    /// `gmSquelchUI`'s rows `(name, account)` (`panels.md` §6.31) — item FR1.
    pub squelch_panel_rows: Vec<(String, bool)>,
    /// `gmAllegianceUI`'s four dialog contexts and three latches (`panels.md` §6.5.2
    /// item 1) — item AL1.
    pub allegiance_dialogs: crate::play::allegiance::AllegianceDialogs,
    /// `gmAbuseUI::SetPageThreeText`'s result line (`chat.md` §3.8.1 side call 2) — FE5.
    pub abuse_result_text: Option<String>,
    /// An item drag in flight (§6.18's consumption law): the object picked
    /// up, the cell it came from, and the press point.
    pub drag: Option<ItemDrag>,
    /// A `SelectLeft` press on the paperdoll figure (`panels.md` §6.28.6): the press
    /// point, until the `dx² + dy² > 15` move that broadcasts `0x21` or the release.
    pub doll_drag: Option<(i32, i32)>,
    /// The paperdoll object's per-part lighting (`render/lighting.md` §3.6.10) and its
    /// selection flash (`panels.md` §6.28.5).
    pub doll_light: crate::partlight::ObjLight,
    pub doll_flash: crate::partlight::DollFlash,
    /// The examine avatar's clone's per-part lighting (§3.6.10) — no selection effect drives
    /// it (§6 `[A13]`: two consumers); its own hook types 3–6 only (item CLONE2).
    pub avatar_light: crate::partlight::ObjLight,
    /// The 3D view's selection blink (`panels.md` §6.24.4) and every world object's
    /// per-part lighting, by gid — kept past a restore, since the cached pairs are what
    /// `render/lighting.md` §3.6.10's stale-field trap reads. `world_lights_dirty` names
    /// the objects whose materials must reach the renderer even though none is held.
    pub world_blink: crate::partlight::Blink,
    pub world_lights: std::collections::HashMap<u32, crate::partlight::ObjLight>,
    pub world_lights_dirty: Vec<u32>,
    /// §3.14.5's unblock latch: a wield that could not run because every
    /// candidate slot was occupied. The blocker is being stowed; the wield is
    /// retried when the server confirms it — two round trips, not one.
    pub pending_wield: Option<ac_inventory::place::Blocked>,
    /// §6.20.5's deferred shortcut: `CreateShortcutToItem` on an object the
    /// player did not yet own picks it up FIRST and only shortcuts it on
    /// success, so the (object, well) pair waits for the pick-up's answer.
    pub pending_shortcut: Option<(u32, i32)>,
    /// Item SHOT1 — `CaptureScreenshot` was pressed: the NEXT presented frame's back buffer
    /// is read back after its submit (`ui/framework.md` §3.20.4: the shot is the presented
    /// image, nothing re-rendered for it) and written by [`App::finish_screenshot`].
    pub screenshot_armed: bool,
    /// `ClientUISystem::targetMode` `+0x2C` (`panels.md` §6.23) — the one-word UI
    /// state that reinterprets the NEXT object the player picks.
    ///
    /// A·R21 closed the gap that used to keep this shut: `TARGET_MODE_USE_TARGET` has
    /// **exactly one setter image-wide** — `ItemHolder::UseObject` on a target-useable
    /// item used with no selection — and six surfaces complete it (§6.23.3). That is
    /// what makes the self-heal gesture work: a hotbar well holding the **Main Pack**
    /// IS the player object, so pressing kit → pack applies the kit to yourself.
    pub target_mode: ac_inventory::place::TargetMode,
    /// `ItemHolder::targetingObject` — the file-scope static the setter stores beside
    /// the mode, and what `TargetAcquired` reads. Consumed (cleared) on completion
    /// **before** anything can refuse.
    pub targeting_object: u32,
    /// `ClientUISystem::m_bLeaveTargetMode` (`framework.md` §3.11.9): set by a left or
    /// right PRESS through the `TargetedUsage` map while a target mode is live, cleared by
    /// `SetTargetMode`; `ClientUISystem::UseTime` spends it — the mode ends there (MK2).
    pub leave_target_mode: bool,
    /// The element whose left PRESS completed a target mode (`panels.md` §6.26.3.1's
    /// 0x1C, item MK2): its own release selects nothing — this client's cell selection
    /// runs off the release, which retail's list never does.
    pub target_press_element: Option<usize>,
    /// `ACCWeenieObject +0x70` — the objects whose waiting flag is set (`ui/panels.md`
    /// §6.20.8, item GS3): every cell showing one draws the ghost.
    pub waiting: std::collections::HashSet<u32>,
    /// `UIElement_ItemList +0x684` per list element id: `(item, drop index, the list's
    /// parent when it was inserted)` — the pending cell, cleared only by a rebuild (GS3).
    pub list_pending: HashMap<u32, (u32, usize, u32)>,
    /// `ClientUISystem::m_bRadarVisible` (`ui/panels.md` §6.9.8, item QS2): the ctor's 1,
    /// flipped by `ToggleRadarPanel`, read by nothing.
    pub radar_visible_flag: bool,
    /// The Quest panel's Journal and Page List (`ui/journal.md`, item JN1).
    pub journal_ui: crate::play::journal::JournalUi,
    /// **Item JN2** — the player's contract table (`ui/contracts.md` §4) and the
    /// Contracts tab over it (§5).
    pub contracts: crate::contracts::ContractStore,
    pub contracts_ui: crate::play::contracts::ContractsUi,
    /// §6.23.4 step 3/4's targeted-usage confirmation, and §3.15.3 step 7's three:
    /// the dialog context, and what to do on a Yes.
    pub use_confirm: Option<(u32, PendingUse)>,
    /// The last `0x0022 ServerSaysContainId` the server ANSWERED with:
    /// `(item, container, placement)`. The wire half of the drop-placement
    /// diagnosis — what we send is `last_drop`, what comes back is this, and
    /// the two together say whether a slot that does not take is our index,
    /// our list write, or the server declining to honour it.
    pub last_contain: Option<(u32, u32, u32)>,
    /// The object of the last `Use` this client sent (`--probe-ui` reads it).
    pub last_use_sent: Option<u32>,
    /// The §3.14 gesture a FORWARDED §3.15 code (2…7) actually put on the wire.
    /// Distinct from `last_use_sent` on purpose: §3.15.2's local answer REPLACES the
    /// message, so a code-2 unequip shows up here as a `0x0019` and nowhere else.
    pub last_use_action: Option<ItemAction>,
    /// What `SelectionPickUp` (§3.14.6's `PlaceInBackpack`) last put on the wire —
    /// a `0x0054 StackableMerge` when the pack already holds a stack with room for
    /// the whole amount, a placement otherwise. Board defect 39's observable.
    pub last_pick_up: Option<ItemAction>,
    /// The object, and §3.15's code for it, of the last `UseObject` this client
    /// RAN — whether or not anything reached the wire. The two are different
    /// questions now that a use routes through `DetermineUseResult`: a code-3
    /// use whose band is already occupied is refused by `AutoWield` and sends
    /// nothing, and that is correct rather than a dead key.
    pub last_use_object: Option<(u32, u8)>,
    /// The last placement a drop actually sent (`--probe-ui` reads it).
    pub last_drop: Option<ItemAction>,
    /// The last refusal literal a resolver produced, and the object its `%s` named
    /// (`--probe-ui` reads it). §3.14.7's `AutoWieldIsLegal` refusals send NOTHING, so
    /// a gate on them cannot look at the wire — the sentence is the whole observable.
    pub last_refusal: Option<(&'static str, u32)>,
    /// Every `GetAndWieldItem` this client has sent, in order (`--probe-ui`
    /// reads it: the unblock cascade's second round trip is a wield that goes
    /// out long after the drop returned, so `last_drop` cannot see it).
    pub wields_sent: Vec<(u32, i32)>,
    /// The half-open span of [`App::last_draw`] the showing tooltip's own
    /// widget tree occupies, or `None` when no tooltip is up. Defect 47 was
    /// the tooltip's box being painted over by items EMITTED EARLIER, so the
    /// gate's claim is a claim about this span's position in the list.
    pub last_tooltip_span: Option<(usize, usize)>,
    /// The last composed draw list, kept only while `--probe-ui` is running
    /// so a check can assert on what was actually drawn.
    pub last_draw: Vec<ac_ui::draw::DrawItem>,
    /// The selection indicator's elements for the last frame that painted
    /// them ([`App::draw_ui_frame`]), kept only while `--probe-ui` is
    /// running — the indicator is no longer in [`App::last_draw`], because it
    /// is not composed with the HUD (§6.9.6: a per-rendered-frame product).
    pub last_indicator: Vec<ac_ui::draw::DrawItem>,
    /// **Item INVUI1** — the Viewport holes the last DRAWN frame prepared
    /// ([`App::prepare_viewport_holes`]): the W8 walk lays its owners out with them and ticks
    /// no scene (`widgets.md` §4.7.2: the scene ticks once per drawn frame).
    pub viewport_holes: Vec<u32>,
    /// **Item INVUI1** — what the last full owner walk drew with besides the lists: the holes,
    /// the display, and the instrument quads' keys, sizes and places. A frame whose lists are
    /// all unmarked and whose inputs are these does no list work (`widgets.md` §3.1.5).
    pub ui_frame_inputs: Option<crate::play::uiframe::FrameShape>,
    /// Every item action `messages-outbound.md` §3.8.10's send gate REFUSED,
    /// in order. The gate is a hard serialiser with no timeout, so one
    /// unanswered action refuses every later one for the rest of a run — which
    /// is board defect 58's whole shape. Nothing was counting them, so a
    /// cascade arrived as dozens of unrelated-looking failures with no cause
    /// named anywhere; `--probe-ui` now fails on a non-empty list.
    pub gate_refusals: Vec<String>,
    /// How many times [`App::gate_checkpoint`] found the gate still closed at a
    /// section boundary and had to abandon the request to keep going.
    pub gate_stalls: usize,
    /// How many `0xF753 AutonomousPosition` reports this client has put on the
    /// wire (`physics/movement.md` §3.9). The 28(a) leg reads it: the report is
    /// the only thing that tells the server where we are while the server is
    /// driving us, so a stream that stops during an approach is the defect.
    pub position_reports: u32,
    /// Set once `--probe-ui` has said out loud that the server stopped
    /// answering, so the banner is stated once rather than at every section.
    pub link_dead: bool,
    /// When the socket was last actually read, stamped inside
    /// [`App::pump_net`] itself, and the worst gap [`App::probe_tick`] has seen
    /// — the measurement behind the starvation half of board defect 58.
    ///
    /// Stamped in `pump_net` and **not** in `probe_tick`: a section with a
    /// settle loop pumps inside itself, so measuring boundary-to-boundary would
    /// report silence that never happened. The first cut of this meter did
    /// exactly that and printed 70.7 s for a section that had been pumping the
    /// whole time — the same "measure a proxy and report it as the thing"
    /// mistake this item exists to remove.
    pub last_pump: Option<Instant>,
    pub worst_pump_gap: f64,
    /// `DialogFactory` (`framework.md` §4.2) + the logout dialog's context
    /// (`gmGamePlayUI::m_logoutContext`, `panels.md` §6.19 — one at a time).
    pub dialogs: ac_ui::dialog::DialogFactory,
    /// `framework.md` §3.19 — `UIElementManager`'s tooltip state and the
    /// property ids it reads. The box is its own tree, like a dialog's.
    pub tooltips: ac_ui::tooltip::Tooltips,
    /// `ui/widgets.md` §4.4's rollover rung on the gameplay tree (item HV1) — the same
    /// `ac_ui::input::HoverLook` the pre-world screens run, driven by `framework.md` §3.12.6's
    /// `MouseOverTop` (`Notice::Enter` / `Leave`).
    pub tooltip_props: ac_ui::tooltip::TooltipProps,
    /// `panels.md` §6.24 step 5's remembered found id — the 3D world tooltip's
    /// text is written **on a change of found id only**, so this is the whole gate.
    pub world_tooltip_id: Option<u32>,
    /// **Item TIPEXP1** — `framework.md` §3.19.2's expire arm ran `SwitchMouseOver(NULL)` and no
    /// move has re-hit-tested since: nothing is entered, so `update_tooltip` does not stand the
    /// world wrapper in for "nothing answered" until the pointer moves.
    pub entered_dropped: bool,
    /// **Item UIFRAME1** — the hovered item cell's tooltip was last written at (the target
    /// element, the cell under the pointer, the cells' notice key): §3.19.8's text on its
    /// content change, not per frame.
    pub cell_tooltip_for: Option<CellTooltipKey>,
    /// **Item UIFRAME1** — the cursor ladder's event inputs it last ran at (item PICK2: capture,
    /// tunnel, busy, target mode, combat mode, targeting object): `UpdateCursorState` on a
    /// change ([`App::cursor_events`]).
    pub cursor_state_for: Option<CursorLadderKey>,
    /// **`gmRadarUI::m_iidObjectUnderMouse`** (`panels.md` §6.9.7, §6.9.2 step 6):
    /// the id of the blip nearest the cursor, written during the blip layer's own
    /// draw and *spent* by a click on the radar. `0` is nothing under the pointer.
    ///
    /// It is the draw's product, not a hover's and not a hit test at click time —
    /// which is why a radar that is not being repainted keeps whatever it last
    /// latched, and why a blanked radar (`m_bRadarBlank`) still selects.
    pub radar_under_mouse: u32,
    pub logout_context: Option<u32>,
    /// `gmGamePlayUI`'s notice sub-object (`this + 0x98`) still registered — its
    /// `RecvNotice_CloseDialog` (the logout arm, the `+0xB8` arm) hears closes. The
    /// destructor's `UnRegisterAllNoticeHandlers` clears it before its three closes
    /// (`panels.md` §6.7.7 item 9 (a), item ALLEG2).
    pub gameplay_notices_registered: bool,
    /// `gmAllegianceUI`'s notice sub-object (`+0x5F8`) still registered; its destructor
    /// clears it before its four closes (`panels.md` §6.5.2 item 5, item ALLEG2).
    pub allegiance_notices_registered: bool,
    /// `gmGamePlayUI`'s server-confirmation latch (`panels.md` §6.19) — item CD1.
    pub gameplay_confirm: Option<super::confirm::GameplayConfirm>,
    /// `gmFellowshipUI +0x608` / `+0x604` (`ui/panels.md` §6.19.1 (c), item CD2): the open
    /// invite box's dialog context and the server's context it answers; 0 = none.
    pub fellow_request_context: u32,
    pub fellow_request_server_context: u32,
    pub cursor: (f32, f32),
    /// The §3.11–§3.15 mouse pipeline over the classic_gameplay tree.
    pub mouse: Mouse,
    pub shift: bool,
    pub alt: bool,
    /// `default.keymap`'s modifier `0x2`. The `ScrollableControls` rows bind
    /// `ScrollUp`/`ScrollDown` to Ctrl-Up / Ctrl-Down as well as the wheel,
    /// and **neither binding is wired here** — board defect 73, and the
    /// reason is `framework.md` §3.11.6. The flag itself stays live: it is
    /// the keymap's modifier word, read by [`App::key_bind`] for every other
    /// Ctrl row.
    pub ctrl: bool,
    /// `UI_Chat_WindowID` → its placement (§5.3.3): loaded from the
    /// PlayerModule array on entry, written on every move/resize/show/hide
    /// (in-session; the `0x01A1` save is unspecced — see BACKLOG).
    pub placements: HashMap<u32, Placement>,
    pub placements_loaded: bool,
    /// `CPlayerModule::m_bDirty` + `m_timeFirstDirtied` (`messages-outbound.md`
    /// §3.20.2): set on the FIRST change since the last save, and the stamp the
    /// 480 s interval is measured from. `None` is "clean".
    pub module_dirty_at: Option<f64>,
    /// True only while [`App::load_placements_if_due`] is replaying the server's own
    /// array back through `record_placement` — applying what the server just sent is
    /// not a change, and a client that saved it back would write a placement on every
    /// login.
    pub placements_loading: bool,
    /// `CPlayerSystem::m_layoutFromFile` (`ui/panels.md` §5.3.8): what the login's `#auto`
    /// load returned. While set, the windows' `UpdateFromPlayerModule` skips the
    /// PlayerModule placements — the file wins (item UC1).
    pub layout_from_file: bool,
    /// `gmSmartBoxUI::m_pFPSDisplay` (`world/envcell.md` §3.13.2.2 'The meter itself'): the
    /// meter Text `0x10000047` while `@framerate` shows it; `None` = forgotten (item UC1).
    pub fps_display: Option<usize>,
    /// How many `0x01A1` saves this session has sent (`--probe-ui` reads it).
    pub module_saves: u32,
    /// How many it REFUSED. Counted beside the sends, not folded into them,
    /// because "did not save" and "was not asked to save" are different states
    /// and the seam run could not tell them apart.
    pub module_save_refusals: u32,
    /// `world/portalspace.md` — the `TeleportAnimState` ladder. `gmSmartBoxUI`
    /// owns retail's; this client has one App, so it owns this one.
    pub portal: crate::portalspace::PortalSpace,
    /// `UIGlobals`' ease table (§3.5), built once.
    pub portal_levels: crate::portalspace::AnimLevels,
    /// §3.3's `RandDouble` source.
    pub portal_rng: PortalRng,
    /// The tunnel scene, uploaded on `install_scene` and dropped at the 5 -> 6
    /// edge.
    pub tunnel: Option<Tunnel>,
    /// `CPlayerSystem::logOffRequestTime` (+0x1F8) — `now + LOG_OFF_DELAY_ANIM_TIME`
    /// when `RequestLogOff` ran (`messages-outbound.md` §3.22.5.1 step 6).
    pub log_off_request_at: Option<f64>,
    /// `SmartBox`'s `hidden` flag: while the tunnel is up the world renderer
    /// draws nothing at all (§3.3 step 6).
    pub world_hidden: bool,
    /// `SmartBox::m_bUseViewDistance` + `m_fViewDistFOV` —
    /// `SetOverrideFovDistance`'s override FOV distance while a fade holds it
    /// (`portalspace.md` §3.5), `None` when released. `App::lens` turns it into
    /// the frame's FOV and near plane through `Render::set_vdst`.
    pub override_fov_distance: Option<f32>,
    /// When the ladder last STARTED, so a log line and the live gate can time it
    /// end to end.
    pub portal_started_at: Option<f64>,
    /// When `TAS_TUNNEL` ended — the cell load, logged separately from the total
    /// because §3.4 says the spread between them is the animation-frame window
    /// and not noise.
    pub portal_tunnel_ended_at: Option<f64>,
    /// When the ladder's `+0x62D` arm sent `0x00A1`.
    pub portal_login_complete_at: Option<f64>,
    /// The first frame drawn after the world came back (the 5 -> 6 edge).
    /// `None` on a headless run, where no frame is drawn at all.
    pub portal_first_world_frame_at: Option<f64>,
    /// When the tunnel scene went UP — `install_scene`, the start of §3.3's
    /// "every tick in those states". Kept across `TAS_OFF` for the same reason
    /// [`App::portal_ladder_started_at`] is: a measurement cleared at the moment
    /// you want to read it is no measurement at all, and this lane made that
    /// mistake TWICE — the second time the live leg reported "0.000 s of tunnel"
    /// and failed a check that was right about the client and wrong about
    /// itself.
    pub portal_scene_up_at: Option<f64>,
    /// How many times §3.3's scroll line went to the chat log.
    ///
    /// Counted because the FIRST live run could not tell whether it had fired at
    /// all: the line goes to `chat_log` and not to the console (correctly — it is
    /// a chat line, not a harness line), and `--hud-shot`'s composite does not
    /// render the log's rows, so both of this lane's eyes on it were blind. A
    /// gate that cannot see a thing is not evidence about that thing.
    pub portal_scroll_lines: u32,
    /// When the world came BACK — the 5 -> 6 edge itself, where §3 hides portal
    /// space, shows the world and plays `Sound_UI_ExitPortal`.
    ///
    /// This, not [`App::portal_first_world_frame_at`], is what the live gate
    /// measures `0x00A1` against: the edge exists on every run, headless or not,
    /// and a *drawn* frame is a fact about whether a device was attached rather
    /// than about the ladder. The drawn time is reported beside it when there is
    /// one. (The first live run said only "no world frame was drawn (headless
    /// run)" here and asserted nothing, which is a check that cannot fail —
    /// exactly the shape `CLAUDE.md`'s *a passing gate is not evidence* warns
    /// about, caught by reading the run's own output.)
    pub portal_world_shown_at: Option<f64>,
    /// How many times [`App::tick_portal_space`] has run. The live gate needs a
    /// TICK index rather than a timestamp to answer "did the tunnel end on the
    /// cell load", because with a synchronous loader the two are the same
    /// millisecond and only the ORDER distinguishes cause from coincidence.
    pub portal_ticks: u64,
    /// The tick on which `Session::arm_arrival` returned true.
    pub portal_armed_tick: Option<u64>,
    /// The tick on which the ladder entered `TAS_TUNNEL_CONTINUE`.
    pub portal_continue_tick: Option<u64>,
    /// The tick on which the ladder entered `TAS_TUNNEL`.
    pub portal_tunnel_tick: Option<u64>,
    /// When the ladder started, kept ACROSS `TAS_OFF`.
    /// [`App::portal_started_at`] is the live "how long has this one been
    /// running" clock and is cleared when the ladder ends; this one is the
    /// measurement `--probe-portal` reads afterwards, and a measurement you
    /// clear at the moment you want to read it is no measurement at all.
    pub portal_ladder_started_at: Option<f64>,
    /// `gmExaminationUI` (`types/appraisal.md` §3.2.1): the object a `0x00C8`
    /// is outstanding for. The response clears it, and §3.11 refuses a response
    /// whose object matches neither this nor the displayed one.
    /// A right press landed on the 3D view, so its release is the SmartBox wrapper's
    /// `MouseUp` action 8 (`panels.md` §6.24.5 step 1). Item CAM1: it no longer
    /// records a point — the press no longer starts a camera orbit, so there is no
    /// drag to tell apart from a click.
    pub right_press: bool,
    /// The left button is down (item OP2): `MovePlayer`'s mouse-look entry walks forward
    /// on it (`render/camera.md` §3.10.1).
    pub select_left_held: bool,
    /// The two turn keys' own held state — the exchange's entry / exit reads them
    /// (`render/camera.md` §3.10.1, item OP2).
    pub turn_key_l: bool,
    pub turn_key_r: bool,
    /// The mouse's turn changed inside `m_LastServerMessage`'s 0.5 s: the frame's key edge
    /// applies it and sends nothing (§3.5 arm 3, item OP2).
    pub movement_send_held: bool,
    /// The throttle let a send through: it goes this frame, with or without an edge.
    pub movement_send_due: bool,
    /// `CInputManager_WIN32::m_fInMouseLookMode` (`ui/framework.md` §3.11.8, item OP2b).
    pub in_mouse_look_mode: bool,
    /// `CInputManager_WIN32::m_ptMousePosBeforeMouseLookMode` (`+0x3D8`, `render/camera.md`
    /// §3.10 (d), item LR3): the client point mouse-look restores on leaving.
    pub mouse_pos_before_mouse_look: (f32, f32),
    /// `m_cSetCapture` (`+0x3F0`): `SetCapture` on 0 → 1, `ReleaseCapture` on 1 → 0.
    pub set_capture_count: u32,
    /// `m_ttLastInputEvent` — stamped by every key / button / wheel event and every moving
    /// frame (§3.11.8).
    pub last_input_event: f64,
    /// `GetInput`'s function-static previous point (§3.11.8).
    pub pointer_prev: (i32, i32),
    /// `gmExaminationUI`'s `awaiting` / `current` pair (`ui/panels.md` §6.25.5):
    /// a re-examine clears `current` while [`App::examine_shown`] keeps its pixels.
    pub examine_req: crate::panels::examine::ExamineRequests,
    /// `gmExaminationUI`'s next-update time (`types/appraisal.md` §3.2.2): the 0.75 s
    /// re-assess poll re-sends once `Timer::cur_time` reaches it. Zero at build — the
    /// window starts closed, so no value before the first open is observable.
    pub examine_next_update: f64,
    /// `gmMapUI` — the World panel's map page (`ui/map.md`, item MP1).
    pub map_ui: crate::play::worldmap::MapUi,
    /// The object the floaty examination window is displaying, with its profile.
    pub examine_shown: Option<ExamineView>,
    /// **Item XS1** — the item sub-panel's `ExamineSubUI+0x04`: the object id it last showed
    /// (`panels.md` §6.25.10 item 4). Written only when an answer chooses the item panel,
    /// so a creature shown in between leaves it holding the item.
    pub examine_item_last: Option<u32>,
    /// `CPlayerSystem::mOpenContainerID` — the pack the player has open
    /// (`world/inventory.md` §3.14.6, §3.15's first post-switch action). It is
    /// written by ONE thing: `UsingItem` on a container the player owns raises
    /// the local notice `CM_UI::SendNotice_OpenContainedContainer(object)`. The
    /// wide grid draws its `_itemsList`, `PlaceInBackpack` hints at it, and a
    /// drop into the grid lands in it. Zero = the player's own pack; so does a
    /// pack the model no longer files under the player
    /// ([`bind::open_container`]).
    pub open_container: u32,
    /// `gmInventoryUI`'s column is bound to the player (`ui/panels.md` §6.26.3.2 "first display"):
    /// set only by [`App::set_display_inventory`], at `SendLoginCompleteNotification`. Before it
    /// the column, the grid and the top cell hold nothing (item LI1).
    pub display_inventory: bool,
    /// §6.20.2's live hover answer: `(list element, cell, drag-accept state
    /// id)` for the one cell under the cursor while a drag is live, from
    /// [`App::update_drag_hover`]. `None` whenever no drag is live or the
    /// cursor is over no cell.
    pub drag_hover: Option<(u32, usize, u32)>,
    /// `framework.md` §3.12.6's `m_pElementLastDragCursorOver`, narrowed to the one
    /// catcher that answers the leave: true while a live item drag's cursor is over the
    /// figure's drag mask `0x100001D6`. The move that takes it off the mask is the `0x3E`
    /// arg 0 that hides the badge (`panels.md` §6.28.7, A·R523, item BADGE1).
    pub doll_drag_over: bool,
    /// The keyboard controls (DIK scan codes, `types/enums.md` §11.6.3) held right
    /// now — what `m_metaKeyMode` is computed from (`framework.md` §3.11.1).
    pub held_keys: std::collections::HashSet<u16>,
    /// The mouse buttons held (their index n; offset `n + 0x0C`) — the meta keys'
    /// `DIMOFS_BUTTON3/4` read them (item MK1).
    pub held_buttons: std::collections::HashSet<u16>,
    /// The action each mouse control's press started, by the control word — its release
    /// stops that action (`framework.md` §3.11.3, item MK1).
    pub mouse_started: HashMap<u32, (u32, u32)>,
    /// The `MouseCommands` actions whose PRESS the dialog layer took (item MC1): only
    /// their releases go to the dialog. Every other release is `MouseUpEvent`'s
    /// (`framework.md` §3.12.3) — the §4.2.1 modal law is `blocks_clicks`, a hit-test
    /// attribute, and never intercepts a release owed to an existing capture.
    pub dialog_presses: std::collections::BTreeSet<u32>,
    /// The dialog Button-family element whose pressed byte a press set (`widgets.md` §4.4.4
    /// item 2), as `(context, element)` — the capture its release runs `MouseUp` on (item POP4).
    pub dialog_pressed: Option<(u32, usize)>,
    /// A held/latched action a key's press started, by DIK — its release ends
    /// that action even if the release matches nothing (`framework.md` §3.11.3).
    pub key_started: HashMap<u16, (u32, u32)>,
    /// Toggle-type-2 actions currently ON (`framework.md` §3.11.3: alternating
    /// start / stop per press).
    pub key_toggled: std::collections::HashSet<u32>,
    /// The next `drive` applies the keys as `ApplyCurrentMovement` — from the lists'
    /// heads, Ready for an empty forward list only while `transient_state` is 0 — rather
    /// than as a key EDGE, which touches only the key's own slot (`physics/movement.md`
    /// §3.9.2 (e)/(h)). Set by the re-apply callers (mouse-look, `UseTime`'s take-back).
    pub reapply_pending: bool,
    /// `camera.md` §3.0–§3.8's `CameraManager` + `CameraSet` — the viewer **offset
    /// vector**, the six held-key latches, the four view modes and the twelve-id
    /// dispatch. **Board defect 77**, and with it A44's standing note: this client
    /// used to carry a scalar `cam_dist` and a fixed pitch, which §3.5's constants
    /// are not commensurate with and which four of the twelve actions cannot be
    /// expressed in at all. The law lives in `ac-render` so it can be unit-tested;
    /// nothing here does camera arithmetic.
    pub cam_set: CameraSet,
    /// `camera.md` §3.7.1 item 6: `UpdateCamera`'s ONE static — the last fade value
    /// it pushed. Written only by its own arms ([`App::update_player_fade`]), so it
    /// survives a player-object swap.
    pub cam_fade_last: f32,
    /// `camera.md` §3.4's smoothing, on §3.4.1's clock — board defect 72's whole
    /// mechanism. It lives in `ac-render` because that is where it can be unit-tested;
    /// [`App::update_camera`] does no arithmetic of its own, so the six tests over
    /// [`ChaseSmoothing`] are tests of what production runs rather than a re-statement
    /// of it.
    pub cam_smooth: ChaseSmoothing,
    /// The DRAWN viewer — what `camera.md` §3.11's sweep put down this frame,
    /// which every consumer (the draw, the pick, the fade) reads. Its yaw and
    /// pitch are the lerp's; its position is [`App::viewer_sought`] pulled in by
    /// geometry.
    pub cam: FlyCamera,
    /// `SmartBox::viewer_sought_position` — what §3.4's lerp chases the goal
    /// with, and the sweep's target. Never drawn directly: a wall between it and
    /// the pivot is exactly the case where the two differ.
    ///
    /// A `Position` (`camera.md` §3.13.1 item 9): its `objcell_id` is the drawn
    /// viewer's ([`App::cam`]) as of the last physics quantum — every return of
    /// the camera step carries it (§3.13.3.1, A·R373) — or a snap's
    /// (`set_viewer(.., snap=1)`); its origin is block-local to it. Only the
    /// origin is read; the rotation half of the lerp lives in [`App::cam`].
    pub viewer_sought: Position,
    /// `SmartBox::viewer_cell` — the sweep's `curr_cell`. `None` before the
    /// first sweep and on §3.11's snap arm.
    pub viewer_cell: Option<u32>,
    /// **Item LV1** — the land cells' `in_view` words as the LAST landscape
    /// draw wrote them (`world/cells.md` §3.8.2(h): `LScape::draw_check_blocks`
    /// runs on every draw of the landscape and on no other frame, so an indoor
    /// frame with no outside view leaves the words as they were). `None` before
    /// the first such draw — every word its constructor's `OUTSIDE`.
    /// `CPhysicsObj::ShouldDrawParticles` reads it ([`App::land_cell_in_view`]).
    pub land_view: Option<ac_world::inview::LandView>,
    pub view_proj: Mat4,
    /// Item EXT33: the last drawn frame's viewer and 3-D viewport (`FramePlan::viewer` / `base`),
    /// set with [`App::view_proj`]: a host projects a world point the way the markers do
    /// ([`App::project_world`]). `None` before the first drawn world frame.
    pub view_snapshot: Option<(ac_types::position::Position, (u32, u32, u32, u32))>,
    /// The Frame-cadence row's stage clock. Off unless `--frame-timing` armed
    /// it; every `mark` returns at once while it is off.
    pub stages: crate::frametime::StageClock,
    /// Item HH10: a landblock crossing's phases, printed one frame late with
    /// the frame's total (`App::tick_frame_clock`).
    pub crossing_line: Option<crate::play::world::CrossingLine>,
    /// **Item FT6 — `CellManager::all_cells_available`** (`physics/frame.md` §3.7.2 W9a's
    /// gate): every block the square wants is resident; set at each crossing.
    pub all_cells_available: bool,
    /// **Item FT6** — W9a's clock: the last `CheckPrefetchStatus` poll's `Timer::cur_time`.
    pub prefetch_poll_at: f64,
    /// **Item FT6** — W9a's positive poll: `UpdateLoadPoint` is due on the next
    /// `ChangePosition`.
    pub loadpoint_due: bool,
    /// `--frame-timing`'s state: when the window is up and the run began, when
    /// it ends. `None` when the flag was not given or the run has finished.
    pub frame_timing: Option<FrameTimingRun>,
    /// Item LO1 — `--debug-line`'s camera row as the last DRAWN frame wrote it; a tunnel
    /// frame takes no plan (the world is hidden) and shows this one.
    pub debug_camera_row: String,
    /// **Item PO1** — the dynamics list / posed-key generation: bumped when the uploaded
    /// list is reassigned or a posed key is dropped; with the sweep's step count it is
    /// what [`App::pose_doors`] last walked at.
    pub pose_gen: u64,
    /// Item PO1 — physics sweeps run (`sweep_delta` was `Some`).
    pub sweeps: u64,
    /// **Item PICK1** — the 3-D view's pick words: the pending reason, the armed pixel, the
    /// found id and the latches a deferred answer needs ([`crate::play::pick::SmartBoxPick`]).
    pub smartbox_pick: crate::play::pick::SmartBoxPick,
    pub pose_walked: Option<(u64, u64)>,
    /// `LinkStatusHolder` (§6.14) + the link indicator's two clocks (§6.12).
    pub link: bind::indicator::LinkClock,
    /// **Item FT7** — W1a `CPlayerSystem::UseTime`'s link-status clock: the next
    /// `Timer::cur_time` it re-reads `Client::GetConnectionStatus` (every 4.0 s).
    pub link_check_next: f64,
    /// When this client last put a datagram on the wire, on `t0`'s clock, and
    /// when it last heard one back. **Board defect 78's third half.**
    ///
    /// `LinkClock` already tracks what we HEAR (§6.14's
    /// `m_tLastHeardFromCurServer`); nothing tracked what we SEND, and that is
    /// the number a "Network Timeout" is actually about — ACE reaps a session
    /// `DefaultSessionTimeout` seconds after the last packet it received from
    /// us, so the drop time minus that constant is when WE went quiet, and no
    /// client-side reading existed to compare it against.
    pub last_sent_at: f64,
    pub last_heard_at: f64,
    /// Whether [`App::announce_dead_link`] has already said it. One shot: the
    /// point is a loud line at the moment it happens, not a per-frame stream.
    pub link_dead_said: bool,
    /// `CInputManager`'s held-action states (`framework.md` §3.11.7, item KR1): the
    /// type-4 edit keys repeat on this client's own clock.
    pub key_repeat: ac_ui::repeat::ActionRepeat<crate::play::chat::RepeatTarget>,
    /// §3.11.7 item 4's two constants, read once at construction.
    pub key_repeat_timing: ac_ui::repeat::RepeatTiming,
    /// The transport's per-datagram counters over the averages' window
    /// (§6.14's packet-loss ratio).
    pub link_stats: LinkStats,
    /// The Link Status window's text + its 5 s refresh clock (§6.14).
    pub link_text: LinkStatusClock,
    /// `gmVitaeUI::m_currentVitae` (§6.16): pops the window on a loss.
    pub vitae_watch: VitaeWatch,
    /// The two effects windows' selected spell (beneficial, harmful) and
    /// the spell ids of their rows as last composed (row index → spell).
    pub effects_selected: [Option<u16>; 2],
    pub effects_rows: [Vec<u16>; 2],
    /// `gmEffectsUI::m_bNeedToRebuild` per window (§6.15): set at construction and by
    /// `RecvNotice_EnchantmentsChanged`, consumed by the next `Update`.
    pub effects_need_rebuild: [bool; 2],
    /// `gmRadarUI`'s next `UseTime` (§6.9.1); `None` while the radar is hidden.
    pub radar_next_use: Option<f64>,
    /// **Item RD2** — `m_aRadarInfos` (`panels.md` §6.9.9): `{object, colour, shape}`
    /// per contact, no position, kept by events (`Init` on PlayerDesc, `AddObject` on a
    /// create, removal on a delete, a re-look on a quality / fellowship change).
    /// `None` until the first `PlayerDesc` runs `Init`.
    pub radar_infos: Option<Vec<crate::panels::RadarInfo>>,
    /// The last radar paint's blips — what the radar shows, and what its hover latch
    /// was taken from, until the next 0.025 s mark repaints it.
    pub radar_blips: Vec<ac_ui::binding::Blip>,
    /// `CPlayerSystem::m_fLoad` (`framework.md` §3.18.4): the last load `LoadChanged` sent,
    /// zeroed at `Begin`.
    pub load_sent: f32,
    /// `ItemAttributesChanged` (`widgets.md` §4.2.1 (b)) object ids since the last frame's cell
    /// writes (item DD1).
    pub item_notices: std::collections::HashSet<u32>,
    /// **Item UP1** — the notice source's counters: every inbound event through
    /// [`App::on_event`], and (item UIFRAME1) the client-side notices [`App::ui_notice`] counts
    /// — never an input event (`framework.md` §3.18.5). [`App::ui_notice_key`] folds them with
    /// the tree's shape revision.
    pub ui_events: u64,
    pub ui_notices: u64,
    /// **Item DV1** — the inventory's own inbound events (`net::is_item_event`): the item
    /// cells' notice source, in place of every inbound event and every input.
    pub item_events: u64,
    /// Item UP1 / DV1: the notice key the item cells were last written under.
    pub item_cells_key: Option<(u64, u64, u64, u64)>,
    /// Item FT4: the item cells' notice counter (`App::item_notice`).
    pub item_notice_rev: u64,
    /// Item FT4: the notice key the HUD's session-derived writes last ran at.
    pub hud_notice_key: Option<(u64, u64, u64)>,
    /// Item FT4: the key the indicators' INPUTS were last read at (the notice key, the link
    /// state, the tree's shape).
    pub indicators_inputs_for: Option<((u64, u64, u64), u32, u64)>,
    /// Item FT4: §6.12's link indicator state, as the 4 s listener last read it.
    pub link_state: u32,
    /// **Item PSTORM1** — the last `SendNotice_PortalStormLevel` (`messages-inbound.md` §3.19):
    /// the client keeps no level of its own; each of the four messages SETS this.
    /// `gmUIElement_PortalStormIndicator::Update` lights the lamp while it is > 0 (§6.12).
    pub portal_storm_level: f32,
    /// **Item PSTORM1** — the indicator's `m_ttLastPortalStormWarningTime`, stamped by `Update`
    /// on a level > 0, cleared by a level ≤ 0 (§6.12). Item PSTORM2: read by the indicator's
    /// message-3 listener — the 120.0 s lapse ([`App::portal_storm_lapse`]).
    pub portal_storm_warning_time: Option<f64>,
    /// **Item USE2** — `gmUIElement_MiniGameIndicator`'s state (`panels.md` §6.12): lit by the
    /// local `BeginGame` notice, whose ONE sender is `CPlayerSystem::UsingItem` on code 7
    /// (`world/inventory.md` §3.15) — [`App::minigame_begin_game`]; cleared by `EndGame`, whose
    /// two callers are `gmMiniGameUI`'s (the chess window, U181 / CG1 — not built); the element
    /// goes with the gameplay root (§6.7.7 item 7).
    pub minigame_lamp: bool,
    /// **Item USE2** — `ItemHolder::m_timeLastUsed`, the ONE owner of the 0.2 s use floor
    /// (`messages-outbound.md` §3.8.10; `world/inventory.md` §3.15.3 step 1). Read and stamped
    /// only inside `place::use_object`, from [`App::use_object_with`].
    pub use_clock: ac_inventory::place::UseClock,
    /// Item FT4: each open dialog's draw list, keyed by its tree's (`structure_rev`, `mark_rev`).
    pub dialog_list_cache: HashMap<u32, ((u64, u64), crate::play::uiframe::SharedList, u64)>,
    /// **Item UIFRAME1** — the showing tooltip's list and the talk-focus popup's, each kept
    /// like a dialog's: (the tree's id, its root, its `structure_rev`, its `mark_rev`), the
    /// list, and the list's generation. Built when the box is made or marked, never per walk
    /// (`framework.md` §3.19.6.1).
    pub tooltip_list_cache: Option<PopupListCache>,
    pub talk_focus_list_cache: Option<PopupListCache>,
    /// **Item UIFRAME1** — the last list generation handed out ([`App::next_list_gen`]).
    pub ui_list_gen: u64,
    /// **Item SC1** — this world's sky has held objects through a whole frame: its first
    /// cards are stamped, and `set_viewer` now keys the sky cells (§3.10.6.1(g.1) item 3).
    pub sky_key_armed: bool,
    /// Item SC1: `waiting_for_teleport` — a `0xF751` arrived and its destination has not.
    pub sky_awaiting_teleport: bool,
    /// Item UP1: the notice key the components tracker last ran under.
    pub components_key: Option<(u64, u64, u64)>,
    /// Item UP1: per chat window, the (pane rev, inputs, tree shape, log box) its paper
    /// was last measured under.
    pub chat_paper_keys: HashMap<u32, ChatPaperKey>,
    /// Item UF2: per scrolled Text (tree index) outside the chat logs, the (string hash,
    /// box, font) its paper was last measured under (`widgets.md` §4.5.5 item 4).
    pub text_paper_keys: HashMap<usize, TextPaperKey>,
    /// Item UP1: `IconData::RenderIcons` per object as the cells were last written — the
    /// drag ghost's icon (`widgets.md` §4.2), refreshed with the cells.
    pub item_icons: HashMap<u32, (u32, ac_ui::binding::IconLayers)>,
    /// The load the burden indicator's last `Update` read (`panels.md` §6.12) — its
    /// `LoadChanged` / `PlayerDescReceived` entries, not the live value.
    pub burden_load: Option<f32>,
    /// `m_nextDurationUpdate` per window; `None` while the window is hidden.
    pub effects_next_duration: [Option<f64>; 2],
    /// `gmStatManagementUI`'s selected row, per PANEL — index 0 is the
    /// attribute page's `m_SelectedIndex`, index 1 the skill page's
    /// `m_SelectedSkill` (`panels.md` §6.2.3). They are two instances of one
    /// scaffold and neither reads the other's, so this is two fields and not
    /// one: switching tabs does not move a selection.
    ///
    /// `None` is each field's own empty sentinel — −1 and 0 respectively.
    /// The selection is held BY STAT ID (§6.2's
    /// `UI_InfoRegion_StatType/StatID` rule), never by row position, so a
    /// re-sorted or re-built list cannot move it onto a different stat.
    pub stat_selected: [Option<bind::StatSelection>; 2],
    /// Every `CM_Train` this session's HUD has sent, in order (`--probe-ui`
    /// reads it). A raise is answered by an ordinary property update and
    /// **never by a message that names it** (§3.12.5), so the only way a gate
    /// can tie an observed sheet change back to the press that caused it is
    /// to remember what was pressed.
    pub raises_sent: Vec<ac_proto::train::TrainAction>,
    /// §6.4's spellbook selection. The list is an `UIElement_ItemList`, so
    /// this is the §4.2 CELL rule (§6.26.3.1's action-7 arm), **not**
    /// §6.2.3's InfoRegion toggle and not a second copy of the world
    /// selection — see [`App::spellbook_cell_press`].
    pub spellbook_selected: Option<u32>,
    /// `m_spellList`'s rows in list order (`panels.md` §6.4.1) — item SP1.
    pub spellbook_list: Vec<u32>,
    /// The highlighted row; a rebuild forgets it (§6.4.1) — item SP1.
    pub spellbook_highlight: Option<u32>,
    /// Open Delete dialogs: (context, the spell its `0x1000003F` carries) — item SP1.
    pub spellbook_delete_contexts: Vec<(u32, u32)>,
    /// Open train boxes: (context, `0x10000040` the skill, `0x10000041` the cost) —
    /// `messages-outbound.md` §3.11.4.1, item TS1.
    pub train_contexts: Vec<(u32, u32, u32)>,
    /// Indicator element → its law state this compose (the ghosted click gate).
    pub indicator_states: HashMap<usize, u32>,
    /// **Item UF1** — what the §6.12 laws were last entered for: the six indicators' inputs
    /// and the tree's shape (item EF1: a release no longer re-enters a law).
    /// **Item UF1** — the marks and tree shape (`mark_rev`, `structure_rev`)
    /// `sync_other_scrolled_texts` last walked for.
    pub scrolled_texts_synced_rev: Option<(u64, u64)>,
    /// **Item UF1** — the `framework.md` §3.19.9 (`0xD0`) truncation authors, per tree shape.
    pub truncation_authors: Option<(u64, Vec<usize>)>,
    pub indicators_entered_for: Option<(crate::panels::indicator::IndicatorInputs, u64)>,
    /// Whether the allegiance subscription (`0x001F {1}`) is currently held.
    pub social_subscribed: bool,
    /// `gmAllegianceUI::m_bAwaitingUpdate` (+0x600, `ui/chat.md` §5.4.1): *this
    /// panel has asked the server for an update and nothing has answered*. Set by
    /// [`App::allegiance_request_update`] (`PostInit`, `OnVisibilityChanged(true)`,
    /// `PlayerDescReceived`), cleared by `Update` (every `0x0020`) and by hide; the
    /// gate of the aborted-update arm (`0x0003` → `Update()` only while set).
    pub allegiance_awaiting_update: bool,
    /// `EndCharacterSession` requested: clean logoff + exit on the next turn.
    pub quit: bool,
    /// `gmGamePlayUI::m_shouldQuitOnLogout` (+0xC6, `panels.md` §6.19/§6.10.1):
    /// the ONE flag between "back to the character list" and "quit to desktop".
    /// The confirmation path (the toolbar's logout button, Gameplay Options'
    /// **Exit to Character Selection**, Shift+Esc's LOGOUT) leaves it clear;
    /// **Exit Game**'s EXITGAME sets it, and the quit arm then queues the
    /// `gmEpilogueUI` mode whose ctor calls `LogOffCharacter(true)` itself.
    pub quit_on_logout: bool,
    /// **Items LO2 / LO3** — `CPlayerSystem::loggingOff` (`messages-outbound.md` §3.22.5.1 step 4):
    /// a `LogOffCharacter(false)` met an outstanding interaction (`prevRequest != IR_NONE`)
    /// and waits; [`Self::frame`] retries `RequestLogOff` on the tick the request clears.
    /// [DERIVED — §3.22.5.1 (A·R422, item LO3): retail's latch is `CPlayerSystem`'s and survives the
    /// session's end; ours lives on the world `App`, so a latch still set when the App is torn down
    /// (the DISCONNECTED swap, the quit) is dropped instead of firing later.]
    pub logging_off: bool,
    /// The paperdoll's "Slots" checkbox (0x100005BE): checked hides the doll
    /// and reveals the nine armour-coverage slots.
    pub slots_shown: bool,

    pub scene: CpuScene,
    pub dyn_entries: Vec<DynEntry>,
    /// Item DL1 (2026-10-05): gid -> its index in [`Self::dyn_entries`] (the first entry
    /// with that gid), rebuilt with it ([`App::set_dyn_entries`]) — a keyed read for the
    /// per-frame selection lookups instead of a walk of the list.
    pub dyn_entry_at: std::collections::HashMap<u32, usize>,
    /// The player's slot in the uploaded dynamics list — its `DrawItem::object`
    /// index and the frame it was UPLOADED at — so [`App::pose_player_body`]
    /// can move the drawn body every sweep (`physics/animation.md` §3.11)
    /// without a rebuild. `None` when the body is not in the list (first
    /// person, or before the first upload).
    pub dyn_player: Option<(usize, u32, ac_dat::setup::Frame)>,
    /// **A·R110:** the uploaded slots of the player's CHILDREN — what is in
    /// his hands. `physics/animation.md` §3.14 re-poses a child on every
    /// parent frame write, one call after the parent's own parts, and the
    /// delta [`App::pose_player_body`] applies is a rigid world-space move
    /// of the body, so the same delta on each child slot IS `UpdateChild`.
    pub dyn_player_children: Vec<usize>,
    /// The frame AND the pose key `(animation, frame)` [`App::pose_player_body`]
    /// last wrote, so a tick that stood still with the cycle on the same frame
    /// writes nothing. Item C1: the idle cycle alone moves the key at 30 Hz.
    pub dyn_player_posed: Option<(ac_dat::setup::Frame, Option<(u32, i64)>)>,
    /// The body frame the LIVE registration was last replaced for
    /// (`collision.md` §3.8.1(h) point 6: per accepted MOVE — not per pose
    /// write; item C1c: the idle cycle re-keys the pose write 30 times a second
    /// and was carrying the registration walk with it).
    pub dyn_player_frame: Option<ac_dat::setup::Frame>,
    /// **Item AP3** — the player family's LIVE registration as
    /// [`App::pose_player_body`] last handed it to the renderer: the family's gids
    /// (the player and his attached children) and the cells whose object pass draws
    /// them (`collision.md` §3.8.1(h) point 6). The pick's drawn test reads it
    /// (`render/pipeline.md` §3.9.3: the pick set is exactly what the frame draws) —
    /// the family's pick parts carry the UPLOAD cell, which follows a block change
    /// only, never a walk from room to room.
    pub dyn_player_registration: (Vec<u32>, Vec<u32>),
    /// Item C1: the player's motion-table records and his part array's
    /// object-local pose (`acre::playerpose`), keyed by his gid; the queue
    /// and the clock it feeds are the physics object's (`driver.sim.obj.motion_interp`).
    pub player_pose: Option<(u32, crate::playerpose::PlayerPose)>,
    /// A player whose create named no table, or whose table did not load: said
    /// once, then the body keeps the rigid path.
    pub player_pose_refused: Option<u32>,
    /// The uploaded dynamics list's gids in `DrawItem::object` order, and each
    /// instantiated object's per-part scales — what [`App::pose_doors`] needs
    /// to re-pose ONE door's parts on the device without a rebuild.
    pub dyn_gids: Vec<u32>,
    /// HH1b: the frame regime (`self.indoor`) the dynamics list was last built
    /// for. A pure-removal tick is only safe while it is unchanged — a regime
    /// flip re-lights the survivors, so it forces a full rebuild.
    pub dyn_indoor: Option<bool>,
    /// HH1c: gid -> the dynamics renderer object index a full rebuild handed it.
    /// The incremental tick uses it to `remove_dynamics` a departed object and
    /// to prune it here; a fresh add extends it. Empty means no build exists.
    pub dyn_object_of: std::collections::HashMap<u32, usize>,
    /// PS2 (`render/particles.md`): every object's script queue and emitters.
    pub effects: crate::particles::EffectsWorld,
    /// The emitters' hidden sprite objects on the device, by `(owner gid, emitter id)`.
    pub particle_objects:
        std::collections::HashMap<(u32, u32), crate::play::effects::ParticleObject>,
    /// Item DC1 — the emitters of CELL statics whose cell is not resident: their
    /// scripts and particles keep ticking (the cell is parked, not destroyed), but
    /// no device object stands for them until the cell is reachable again —
    /// `(sprite, max_particles)` to rebuild it. **Item FLAME1:** also a DYNAMIC owner's
    /// emitters while the owner is out of the dynamics list (an unwielded weapon's flame),
    /// rebuilt at its re-add (`App::unpark_dynamic_emitters`).
    pub parked_emitters: std::collections::HashMap<(u32, u32), (u32, u32)>,
    /// **Item ST7a — one RECORD per dynamic object** (`world/objects.md` §3.6: its ONE
    /// part array — the `DrawablePart`s with their store handles and the registration),
    /// made at the object's create and recomposed in place (`UpdateParts`); the dynamics
    /// snapshot's rebuild, the draw upload, the pick set, the lights, the holds and an
    /// emitter's parent part read it ([`crate::scene::sync_dynamics`]).
    pub dyn_records: std::collections::HashMap<u32, crate::scene::DynRecord>,
    /// `PhysicsTimer::curr_time` as the particles read it: the latched clock of
    /// the last frame the 30 Hz gate opened.
    pub particle_phys_time: f64,
    pub particle_gid_next: u32,
    /// PS2b + item HL2: the static-animating list — every static whose Setup
    /// has a default script, LANDBLOCK and CELL alike
    /// (`crate::play::effects::StaticOwner`) → their effects key. One list,
    /// because `render/particles.md` §3.1 item 3 and `world/envcell.md` §3.6
    /// reach it through the same `makeObject`.
    pub static_effect_keys: std::collections::HashMap<crate::play::effects::StaticOwner, u32>,
    pub static_owner_of: std::collections::HashMap<u32, crate::play::effects::StaticOwner>,
    /// Item WX3 — the sky objects' scripts and emitters (`render/particles.md` §3.10).
    pub sky_fx: crate::play::skyfx::SkyEffects,
    pub static_key_next: u32,
    /// **Item CR2** — the block events of the crossing the static-animating
    /// list has not followed yet (`world/crossing.md` §1.4 step 10 / §1.5 step
    /// 15), pushed by the crossing body from the load report.
    pub static_events: Vec<crate::play::effects::StaticEvent>,
    /// **Item CR2** — per core block holding registered statics: its statics
    /// generation and the owners registered from it (a script key, an anim
    /// entry or both) — exactly what `destroy_static_objects` removes.
    pub static_keys_by_block:
        std::collections::HashMap<u32, (u64, Vec<crate::play::effects::StaticOwner>)>,
    /// **Item CR2** — per built cell record: the owners registered from it.
    pub static_keys_by_cell: std::collections::HashMap<u32, Vec<crate::play::effects::StaticOwner>>,
    /// `dat/setup.md` field 16 per Setup DID, cached (`None` = no script).
    pub default_script_cache: std::collections::HashMap<u32, Option<u32>>,
    /// Item SF3 — `InitDefaults` (the Setup's default script, `render/particles.md`
    /// §3.1) for each object whose `0xF745` arrived and that has not yet entered the
    /// dynamics list: owed with the create's `Timer::cur_time`, or already paid by the
    /// first script played on it ([`crate::play::effects::InitDefaults`]).
    pub init_defaults: std::collections::HashMap<u32, crate::play::effects::InitDefaults>,
    /// PS5: the objects whose animated appearance (`physics/animation.md` §3.4.4)
    /// is currently written onto the device. An object leaves this set on the one
    /// push that restores its parts to the default, so the last ramp value never
    /// stays behind on a body that has finished fading back in.
    pub appearance_pushed: std::collections::HashSet<u32>,
    /// Item LG1 (U39): per object, each part's `(luminosity, diffuse)` as the
    /// effects' hook types 3–6 last wrote them and as they were last handed to
    /// [`Self::world_lights`] — so a hook's write reaches the part when the hook
    /// WRITES, not every frame over the selection blink's.
    pub hook_lighting: std::collections::HashMap<u32, Vec<(f32, f32)>>,
    /// Item SA1 / SW4: `CPhysics::static_animating_objects` (`physics/animation.md` §3.18),
    /// in registration order — one entry per owner, both halves.
    pub static_anims: Vec<crate::play::effects::StaticAnimEntry>,
    /// Item SW4: the owners on [`Self::static_anims`] — the admission's de-duplication
    /// (`AddStaticAnimatingObject`'s), at the static's event.
    pub static_listed: std::collections::HashSet<crate::play::effects::StaticOwner>,
    /// `dat/setup.md`'s `default_anim_id` per Setup DID, cached.
    pub default_anim_cache: std::collections::HashMap<u32, Option<u32>>,
    /// HH1c: gid -> the group cell (`render/lighting.md` §3.6.1 regime) the
    /// object was last built under. A survivor whose group would change flipped
    /// regime, and the incremental tick falls back to a rebuild rather than
    /// leave stale light slots.
    pub dyn_group_of: std::collections::HashMap<u32, u32>,
    /// HH5: gid -> the `(objcell, frame)` the object's parts were UPLOADED at
    /// — the base every in-place pose ([`App::pose_movers`]) measures its
    /// rigid delta from, as `dyn_player` is for the player. Seeded by a
    /// rebuild and by the incremental add; a posed mover keeps its base.
    pub dyn_uploaded: std::collections::HashMap<u32, (u32, ac_dat::setup::Frame)>,
    /// The player's own `SetupModel` — its `sorting_sphere` is what registers
    /// the body per accepted move (`collision.md` §3.8.1(h),
    /// `scene::body_cells`). Fetched at each dynamics upload.
    pub player_setup: Option<std::sync::Arc<ac_dat::setup::SetupModel>>,
    /// **Item PF8 — the resident dynamics' links on their GFXOBJ and SURFACE
    /// records** (`world/objects.md` §3.8.0): retail's `CPartArray` holds
    /// every part's `CGfxObj` (and through it its surfaces) for the object's
    /// life; this client's dynamics list is rebuilt from fresh instances and
    /// dropped them after the upload, so the records parked while the object
    /// was drawn. One hold per uploaded gid — the parts' meshes and the
    /// batch's materials — kept while its record lives and dropped at the
    /// object's delete (item MR2, `world/memory.md` S2.2 (d): a lost object
    /// keeps its links until its 25 s delete).
    pub dyn_holds: std::collections::HashMap<u32, crate::play::world::DynHold>,
    /// Item EM2: frames counted for the effects census line (every 240th).
    pub em2_frames: u64,
    /// Item EM3 (instrument, class D): when the per-emitter census last printed
    /// (every 2 s of wall time).
    pub em3_last: Option<std::time::Instant>,
    /// Item EC2: per emitter `(gid, id)`, the state (§3.4.1 arm, drawing) the last
    /// EM3 census saw — the per-emitter line prints only when it changes.
    pub em3_seen: HashMap<(u32, u32), (u8, bool)>,
    /// Item EC2: per block / cell, the EM3 totals last printed.
    pub em3_groups: HashMap<crate::play::effects::Em3Group, crate::play::effects::Em3Totals>,
    /// Item CN1 (instrument): the inventory revision the pack-slot line last
    /// read, and the line it last printed (printed again only when it differs).
    pub pack_slots_seen: Option<(u64, String)>,
    /// Per door, the `Door::pose_key` last written to the device. Cleared on
    /// every dynamics rebuild (the rebuilt list is at the REST pose).
    pub dyn_door_posed: std::collections::HashMap<u32, (u32, u64)>,
    /// Doors whose filing has been printed once (the (1) measurement).
    pub door_filing_printed: std::collections::BTreeSet<u32>,
    /// Item DR3: doors whose device census has printed (once each, after their
    /// slots are on the device — `App::door_slot_census`).
    pub door_census_printed: std::collections::BTreeSet<u32>,
    /// The frame's pick set (`render/pipeline.md` §3.9.3) — rebuilt with
    /// `dyn_entries`, from the same instantiation the draw consumes, so the two
    /// can never drift.
    pub pick_set: Vec<PickPart>,
    /// `CSetup::selection_sphere` per setup DID (`panels.md` §6.9.6 step 3) —
    /// the 3D selection indicator's rectangle is built from this, never from a
    /// mesh. Unscaled; the object's own scale is applied at the call site.
    pub selection_spheres: HashMap<u32, crate::panels::vivid::SelectionSphere>,
    /// Item MO1 — a write the dynamics snapshot reads landed this frame outside the
    /// revisions [`App::dyn_inputs`] compares (a create's effects, an arrival, a
    /// capture, a mover's regroup): the snapshot is re-taken on this frame.
    pub dyn_dirty: bool,
    /// Item MO1 — the snapshot's inputs as the last rebuild saw them.
    pub dyn_seen: Option<crate::play::world::DynInputs>,
    /// **Item FX7** — each dynamic's draw registration, kept between re-plans
    /// ([`crate::scene::DynRegMemo`]).
    pub dyn_reg_memo: crate::scene::DynRegMemo,

    pub gfx: Option<Gfx>,
    /// The paperdoll mini-scene renderer (shares the window's device, or a
    /// headless one for `--hud-shot`).
    pub doll: Option<Doll>,
    /// The examination window's avatar (`types/appraisal.md` §3.16.3): the
    /// SECOND driver of the same Viewport widget. Its own instance, because
    /// the two caches key on different subjects and would otherwise miss on
    /// every frame that draws both.
    pub avatar: Option<Doll>,
    pub fatal: Option<String>,
    /// **Item UP2** — a fatal error that ends the run: the frame loop exits and the run's
    /// own shutdown (`gmClient::Cleanup` — the log-off and the user files) runs before the
    /// error is returned, never a `process::exit` past it.
    pub exit_error: Option<String>,

    // --probe bookkeeping.
    /// Where `--probe`'s walk started, and which way the character was facing —
    /// both, because a displacement with no heading beside it cannot tell a client
    /// that walks sideways from one that walks forward.
    pub probe_start: Option<(Vec3, f32)>,
    /// How many frames `--probe` actually held the forward command. This is what
    /// separates "the client never asked" from "the world said no".
    pub probe_forward_frames: u32,
    /// `--probe-seam` bookkeeping: the leg's own phase machine.
    #[cfg(feature = "probes")]
    pub seam: SeamLeg,
    /// `--probe-door` bookkeeping: the B.8 leg's own phase machine.
    #[cfg(feature = "probes")]
    pub door: DoorLeg,
    #[cfg(feature = "probes")]
    pub threshold: crate::play::probes::threshold::ThresholdLeg,
    #[cfg(feature = "probes")]
    pub unequip: UnequipLeg,
    /// `--probe-d1`'s state (item D1's live half).
    #[cfg(feature = "probes")]
    pub d1: D1Leg,
    #[cfg(feature = "probes")]
    pub d3: D3Leg,
    /// Every `0xF625` trace since the last drain — `--probe-unequip` reads
    /// them per stimulus so each is attributable to the gesture that caused
    /// it. Bounded by the drains; nothing else reads it.
    pub obj_desc_traces: Vec<crate::ObjDescTrace>,
    pub frames_drawn: u64,
    pub server_control: bool,
    /// `--debug-line`'s clock: every frame's start within the last second, and
    /// the last frame's length.
    /// Frame start times, seconds on [`App::now`], over the last second.
    pub frame_clock: std::collections::VecDeque<f64>,
    pub frame_ms: Option<f32>,
    /// Item PF1: `tick_particles`' per-frame lists (the live emitters, one emitter's part
    /// poses and draw terms), kept between frames so they are not re-allocated.
    #[allow(clippy::type_complexity)]
    pub particle_scratch: (
        Vec<(u32, u32)>,
        Vec<(glam::Mat4, glam::Mat4)>,
        Vec<(bool, f32)>,
    ),
    /// Item PF2: the gameplay draw list kept between frames (`play::hud::HudListCache`).
    pub hud_list_cache: Option<crate::play::hud::HudListCache>,
    /// Item OP3: `Render::UpdateFromPreferences`' `Current_*` shadows and `IsFirstTime`
    /// (`render/pipeline.md` §3.10.5.1) — [`crate::play::renderprefs`].
    pub pref_shadows: crate::play::renderprefs::PrefShadows,
    /// Item OP4 — `m_gammaBrightnessVal` once a `SetGamma` has run (`render/pipeline.md`
    /// §3.10.7): the ramp this frame presents through (`None` = no ramp), the one the next
    /// frame will, and the last pass that draws it (ADR 0005 D5).
    pub gamma_ramp: Option<f32>,
    pub gamma_next: Option<f32>,
    pub gamma_pass: Option<ac_render::gamma::GammaPass>,
    /// Item OP4 — the Resolution row's confirm-on-change (`ui/widgets.md` §4.11.4.1).
    pub resolution_confirm: Option<crate::play::resolution::ResolutionConfirm>,
    /// Item DL1: `--debug-line`'s two quads as last uploaded (`play::hud::DebugQuads`).
    pub debug_quads: crate::play::hud::DebugQuads,
    /// FP1 (b): the UI owners' work on the last drawn frame `[0]` and the one before `[1]`.
    pub ui_costs: [Vec<crate::play::uiframe::OwnerCost>; 2],
    /// FP1 (b): every frame's owner work while `--frame-timing` records.
    pub ui_cost_frames: Vec<Vec<crate::play::uiframe::OwnerCost>>,
    /// Which `camera.md` §3.11 arm placed the drawn eye this frame.
    pub viewer_state: Option<crate::worldframe::SweepState>,
}

/// `INACTIVE_TIME_BEFORE_LOGOUT` (`messages-outbound.md` §3.22.5.1 caller (e), A·R423): a
/// read-only double, not a preference.
pub const INACTIVE_TIME_BEFORE_LOGOUT: f64 = 1200.0;

impl App {
    /// This client's own harness line: the console, and the chat scroll at type 0,
    /// window 0 — through the ONE funnel like every other text.
    /// A harness line: the console and [`App::harness_lines`]. It never enters the
    /// chat funnel — the panes carry only what `ui/chat.md` §3 routes there.
    pub fn log(&mut self, s: &str) {
        println!("{s}");
        self.harness_lines.push(format!("{s}\n"));
    }

    /// Every harness line so far, joined — for a probe that reads what it said.
    pub fn harness_text(&self) -> String {
        self.harness_lines.concat()
    }

    /// `ClientSystem::AddTextToScroll(text, type, popup, window)` (`ui/chat.md` §3.1) —
    /// the funnel every text passes, then `SendNotice_DisplayFinalStringInfo` to every
    /// chat window, and for each window that took the line the tree side of
    /// `RecvNotice_DisplayFinalStringInfo` (`panels.md` §6.8.2 steps 3, 5, 6): the
    /// scroll-lock latch read BEFORE the append, the paper re-measured, the log
    /// scrolled to its end when the latch held, else the indicator's `SetState(1)`.
    pub fn add_text_to_scroll(&mut self, text: &str, chat_type: u32, window: u32) {
        // Item EXT20: a host sees the line first and may eat it (nothing attached: never).
        if self.ext.chat_text(text, chat_type) {
            return;
        }
        let opts = crate::chatscroll::ScrollOptions {
            filter_language: self
                .session
                .player_description()
                .and_then(|d| bind::player_option_value(&d.module, 0x2C))
                .unwrap_or(false),
            display_time_stamps: self
                .session
                .player_description()
                .and_then(|d| bind::player_option_value(&d.module, 0x21))
                .unwrap_or(false),
        };
        let now_unix = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0);
        let fs = self
            .chat_funnel
            .add_text_to_scroll(text, chat_type, window, opts, now_unix);
        // `panels.md` §6.32: the notice's second listener, the spew box — it keeps `0x1A`
        // only, whatever the windows' filters (item SX1).
        self.spewbox_recv(fs.chat_type, &fs.text);
        let now = self.now();
        let mut took: Vec<u32> = Vec::new();
        for i in 0..self.chat_panes.len() {
            let wid = self.chat_panes[i].window_id;
            let els = self.ui.chat_log_of(wid);
            // `ui/chat.md` §5.1 "Scroll lock, as retail runs it" (A·R288), in its order.
            if !self.chat_panes[i].takes(&fs) {
                continue;
            }
            took.push(wid);
            // 1. The separator first.
            self.chat_panes[i].recv_separator(&fs);
            // 2. THEN the latch: `IsAtVerticalEnd(log)` — the last glyph (the separator,
            //    on the line it ends) in view, pixel-exact (`widgets.md` §4.5.5 items 1–2).
            //    `IsPositionInView` first runs `RecalculateGlyphList` — the relayout.
            let at_end = match els {
                Some(e) => {
                    self.chat_log_relayout(i, e.log);
                    let text = self.chat_panes[i].text();
                    self.ui.text_at_vertical_end(e.log, &text)
                }
                None => true,
            };
            // 3. The prefix and the body.
            self.chat_panes[i].recv_body(&fs);
            // 4. Over 10,000 glyphs, `TruncateChatLog(7500)` → `DeleteSection(0, n, TRUE)`
            //    (§4.5.5 item 6): scrolled (`scrollY ≠ 0`) and not at the end → after the
            //    delete and a relayout, `scrollY += new paperH − old paperH`, clamped; at the
            //    end or at 0 no offset is written.
            let beheaded = if self.chat_panes[i].glyphs > crate::chatscroll::SCROLLBACK_CUT_OVER {
                let keep_lines = els.map(|e| {
                    self.chat_log_relayout(i, e.log);
                    let text = self.chat_panes[i].text();
                    let y = self.ui.gameplay.elements[e.log].scroll_offset.1;
                    let shift = y != 0 && !self.ui.text_at_vertical_end(e.log, &text);
                    let paper = self
                        .ui
                        .gameplay
                        .scroll_area(e.log, false)
                        .map_or(0, |a| a.content);
                    (e.log, shift, paper)
                });
                let n = self.chat_panes[i].recv_truncate();
                if let (Some((log, true, old)), Some(wp)) = (keep_lines, self.ui.wprops) {
                    self.chat_log_relayout(i, log);
                    let new = self
                        .ui
                        .gameplay
                        .scroll_area(log, false)
                        .map_or(0, |a| a.content);
                    let (x, y) = self.ui.gameplay.elements[log].scroll_offset;
                    self.ui
                        .gameplay
                        .set_scrollable_xy(&wp, log, x, y + new - old);
                }
                n
            } else {
                0
            };
            // The runs as the separator, body and any truncation left them (item DD1).
            self.chat_log_write(i);
            let Some(e) = els else { continue };
            self.chat_log_relayout(i, e.log);
            // `widgets.md` §4.5.4 item 13: the truncation's `DeleteSection(0, n)` moves
            // the log's caret through the door (the band drops unless it sits at 0).
            self.chat_log_beheaded(i, beheaded);
            if at_end {
                // 5. The latch held: `ScrollToPosition(count)` — the new last line's bottom
                //    on the view's bottom edge, clamped: exactly `paper − box` (§4.5.5 item 3).
                let text = self.chat_panes[i].text();
                let count = text.chars().count();
                self.ui.text_scroll_to_position(e.log, &text, count);
            } else if let Some(ind) = e.indicator {
                // Else `SetState(1)` on the indicator (vtable +0x9C): §3.4's entry, which
                // Resets its §3.5 program — the blink, then `State(0xD)`. Already in
                // state 1 (mid-blink) it is the fold-then-compare no-op.
                let hide = self.ui.hide_prop;
                if self.ui.gameplay.media_set_state(
                    ind,
                    crate::chatscroll::INDICATOR_SHOW_STATE,
                    now,
                    hide,
                ) {}
            }
        }
        if self.args.trace_chat {
            // The main pane's line records (§5.1's record law) and the ink of every
            // tagged name it holds (§5.1.1).
            let main = self
                .chat_panes
                .iter()
                .find(|p| p.window_id == crate::play::hud::MAIN_CHAT_WINDOW_ID);
            let records = main.map_or(0, |p| {
                if p.glyphs == 0 {
                    0
                } else {
                    p.text().split('\n').count()
                }
            });
            let inks: Vec<String> = main.map_or(Vec::new(), |p| {
                p.tags
                    .iter()
                    .map(|t| format!("{}={:#010x}", t.name, t.ink))
                    .collect()
            });
            println!(
                "[chat {now:9.3}] type {:#04x} colour {:#08x} prefix {:?} windows {:?} main records {records} tags {inks:?}: {:?}",
                fs.chat_type,
                crate::chatscroll::FONT_COLORS
                    .get(fs.chat_type as usize)
                    .copied()
                    .unwrap_or(0)
                    & 0x00FF_FFFF,
                fs.prefix,
                took,
                fs.text
            );
        }
    }

    /// The main pane's text — for a probe that reads what the harness said.
    pub fn main_chat_text(&self) -> String {
        self.chat_panes
            .iter()
            .find(|p| p.window_id == MAIN_CHAT_WINDOW_ID)
            .map(|p| p.text())
            .unwrap_or_default()
    }

    pub fn now_ms(&self) -> u64 {
        (self.now() * 1000.0) as u64
    }

    /// The raw monotone counter, seconds since the process started — the ONLY
    /// read of it in the play loop. Counted, so a frame that reads it twice is
    /// a frame the regression check can name.
    pub fn read_wall_clock(&mut self) -> f64 {
        self.wall_clock_reads += 1;
        self.t0.elapsed().as_secs_f64()
    }

    /// `Timer::update_time` (`physics/frame.md` §3.4): latch this iteration's
    /// clock. Once at the top of [`App::frame`], and once per iteration of every
    /// other loop that drives the frame body (a capture's settle, a probe's
    /// wait). Everything between two latches reads the same instant.
    pub fn latch_clock(&mut self) {
        let raw = self.read_wall_clock();
        self.clock.update_time(raw);
    }

    /// **Item MM2 — W9h `SceneTool::Think`** (`physics/frame.md` §3.7, `world/memory.md` S9 /
    /// S10): the frame's use clock (`Timer` local time and the device frame stamp) for every
    /// texture the draw binds; then `PurgeOldGraphicsResources` — every 5.0 s, and only when
    /// video memory is low, `PurgeOldResources(120.0)`.
    pub fn scene_tool_think(&mut self) {
        let now = crate::scenetool::local_time();
        let Some(g) = &mut self.gfx else { return };
        g.world.set_use_clock(now);
        if crate::scenetool::purge_due(now) && crate::scenetool::is_available_video_memory_low() {
            g.world.purge_old_resources(crate::scenetool::PURGE_AGE);
        }
    }

    /// `Timer::cur_time` — this iteration's clock, the one value physics, the
    /// camera, the doors, portal space and the HUD timers share.
    pub fn now(&self) -> f64 {
        self.clock.cur_time()
    }

    /// `SmartBox::UseTime`'s tail after the physics sweep (`render/lighting.md`
    /// §3.9): [`crate::atmosphere::AtmosphereClock::tick`] on this frame's clock,
    /// the sweep's delta, `LScape::loaded_cell_id != 0`, the player module's
    /// `DisableDistanceFog` bit and the map-mode state.
    ///
    /// `loaded_cell_id` is the landscape's load point, NOT the player's cell: a
    /// sealed cell's `release_all` zeroes it (`render/sky.md` §3.12 (b)), so in a
    /// dungeon `LScape::UseTime` returns at its first test and no sky object is
    /// re-made (item SK1).
    pub fn tick_atmosphere(&mut self) {
        let now = self.now();
        let options2 = self.session.player_description().map(|p| p.module.options2);
        let fog_enabled = crate::worldframe::distance_fog_enabled(options2);
        let map_mode = self.cam_set.in_map_mode;
        // Item TEXV1 — `GetIfUsing` for the registry's GfxObjs (`render/sky.md` §3.6.2): a
        // live device mesh on the world's renderers or on an in-world viewport's (the
        // paperdoll, the examine avatar, the barber's preview).
        let gfx = self.gfx.as_ref();
        let (doll, avatar, barber) = (self.doll.as_ref(), self.avatar.as_ref(), &self.barber.view);
        let held = |id: ac_types::DataId| {
            gfx.is_some_and(|g| g.world.holds_gfx(id))
                || doll.is_some_and(|d| d.holds_gfx(id))
                || avatar.is_some_and(|d| d.holds_gfx(id))
                || barber.holds_gfx(id)
        };
        self.atmos.tick(
            &mut self.dats,
            now,
            self.sweep_delta,
            self.scene.lscape.load_point().is_some(),
            fog_enabled,
            map_mode,
            &held,
        );
        // The sky's weather objects, on each change of the live set (`render/sky.md`
        // §3.13: a flip is applied at the sky tick, not the click).
        let live = self.atmos.lscape_time.sky.weather_objects_live();
        if self.atmos.weather_live_seen != Some(live) {
            self.atmos.weather_live_seen = Some(live);
            self.log(&format!(
                "weather: {live} weather object(s) live (weather_enabled {}, group {})",
                u32::from(self.atmos.weather_enabled.0),
                self.atmos.lscape_time.present_day_group
            ));
        }
    }

    /// This frame's [`crate::worldframe::Atmosphere`].
    pub fn atmosphere(&self) -> crate::worldframe::Atmosphere {
        // `SmartBox::is_player_outside` (`render/sky.md` §3.2).
        // A drawn frame only — `world_up` holds, so the body exists (item LF4).
        let mut a = self
            .atmos
            .atmosphere(self.body().position().objcell.raw() & 0xFFFF < 0x100);
        // Item WX3: the sky objects' particles, for the passes that draw their parents —
        // item RW5: the sweep's write, shared (no list is built here).
        a.sky_particles = self.sky_fx.particles.clone();
        a
    }

    /// This frame's fog for a pass whose eye sits at `eye` in its own render
    /// space — the device state is one for every fixed-function draw
    /// (`render/lighting.md` §3.8.4).
    pub fn fog_frame(&self, eye: [f32; 3]) -> ac_render::fog::FogFrame {
        ac_render::fog::FogFrame {
            state: self.atmos.fog.state(),
            eye,
        }
    }

    // ---- frame ----------------------------------------------------------------------

    /// Create the window and the wgpu device. Shared by both ways in: the
    /// unattended `--character` entry builds an [`App`] first and calls this from
    /// `resumed`, and the pre-world path ([`crate::play::frontend::Boot`]) calls it
    /// before the sound device, the interface or any login exist (`ui/frontend.md`
    /// §3.2.1 "Where the window comes in the boot", A·R525, item BOOTWIN1), then
    /// hands what it built to [`Frontend`] and later to [`App::adopt_gfx`]. The boot
    /// cursor is NOT taken here: it is `gmUIFlow`'s (§3.17.2), after the interface
    /// is open — [`App::boot_cursor`].
    ///
    /// The DEVICE is not a screen. `ui/frontend.md` §3.2 destroys the outgoing
    /// `UIMainFramework` on every swap, and the window it drew into is not part
    /// of that — so the GAMEPLAY swap re-uses this surface rather than making a
    /// second one.
    /// The window, created at the presentation `ui/frontend.md` §3.2.1's boot
    /// force already decided — **not** at a size chosen here.
    ///
    /// `gmClient::Init` forces 800x600 before `Client::Init` runs, so
    /// `Device::Init` hands the already-overridden presentation straight to
    /// `CreateWindowExA`: there is no grow-then-shrink at boot, the window is
    /// *created* at the pre-world size. Its style is a literal — `0x02CA0000`
    /// windowed, with **no `WS_THICKFRAME` and no `WS_MAXIMIZEBOX`**, which is
    /// `Presentation::resizable() == false`; `0x82000000` (`WS_POPUP`) full
    /// screen. The style comes from the player's preference, not from which
    /// screen is up, so this window is never user-resizable in either half.
    pub fn create_window_and_device(
        event_loop: &ActiveEventLoop,
        present: Presentation,
        title: &str,
        preferences: &crate::prefs::Preferences,
        in_world: bool,
    ) -> Result<GfxCarry, String> {
        // `Display.SyncToRefresh` (the present mode) and `Display.RefreshRate` (the full-screen
        // mode's rate, item FS1).
        let sync_to_refresh = preferences.bool("Display.SyncToRefresh").unwrap_or(false);
        let refresh = preferences.u32("Display.RefreshRate").unwrap_or(0);
        let mut size = present.size();
        // Item AI1 (ADR 0005 D7): `WindowStyle=Borderless` drops the title bar and
        // border; the client area is the same W × H either way. Item AI2: only the
        // in-world window — a pre-world window is created titled, as retail's is.
        let borderless =
            in_world && crate::acreini::window_style() == crate::acreini::WindowStyle::Borderless;
        let mut attrs = Window::default_attributes()
            .with_title(title)
            .with_decorations(!borderless)
            .with_resizable(present.resizable())
            .with_inner_size(winit::dpi::PhysicalSize::new(size.0, size.1));
        // Item ICON1: acre's own icon on the title bar and the taskbar button
        // (`play::icon`; the exe's own is `build.rs`'s resource 1).
        let (small_icon, big_icon) = crate::play::icon::window_icons();
        attrs = attrs.with_window_icon(small_icon);
        #[cfg(windows)]
        {
            use winit::platform::windows::WindowAttributesExtWindows;
            attrs = attrs.with_taskbar_icon(big_icon);
        }
        #[cfg(not(windows))]
        let _ = big_icon;
        // Item LNXICON1 (`client/docs/LINUX-NOTES.md` finding 1): on Wayland the desktop
        // matches the window's APP ID to a `.desktop` file for the icon (there is no
        // per-window icon), so the id is set explicitly to `acre` — winit's default is the
        // binary's name, which a rename would change. `packaging/linux/` installs the
        // matching `acre.desktop` + icon. winit's free-Unix target list (its own gate).
        #[cfg(any(
            target_os = "linux",
            target_os = "dragonfly",
            target_os = "freebsd",
            target_os = "netbsd",
            target_os = "openbsd"
        ))]
        {
            use winit::platform::wayland::WindowAttributesExtWayland;
            use winit::platform::x11::WindowAttributesExtX11;
            attrs = WindowAttributesExtWayland::with_name(attrs, "acre", "acre");
            attrs = WindowAttributesExtX11::with_name(attrs, "acre", "acre");
        }
        // Item AI1 (2026-10-03): a borderless window is never left at Windows'
        // default (cascading) place — with no title bar it could not be moved back. It
        // opens at the PRIMARY monitor's top-left (ours remembers no last monitor), and
        // every later presentation keeps it at the top-left of the monitor it is on.
        if borderless {
            if let Some(m) = event_loop.primary_monitor() {
                attrs = attrs.with_position(m.position());
            }
        }
        let window =
            std::sync::Arc::new(event_loop.create_window(attrs).map_err(|e| e.to_string())?);
        // §3.2.2 `[G11]`: the class background is the stock BLACK brush (winit
        // registers none), so whatever `DefWindowProc` erases across a resize
        // is black and never the old picture. Set once, on the class, here.
        match crate::play::win32::set_class_background_black(&window) {
            Some(true) => {}
            Some(false) => println!("window class: the black background brush did not take"),
            None => {}
        }
        // `pipeline.md` §3.10.10 (4): the WndProc's move-size arms (item PP3), which winit
        // does not deliver.
        crate::play::win32::hook_size_move(&window);
        // §3.2.1 places the window centred and clamped into the work area. The
        // section pins that for `ChangePresentation`'s `SetWindowPos` and is silent
        // on `CreateWindowExA`'s x/y at boot, but this client's pre-world window is
        // CREATED at its size and never resized into it, so creation is where the
        // placement has to happen or it never does. Reported 2026-09-09: ours drew at
        // the top-left; retail's is centred.
        centre_window(&window);
        // `ui/frontend.md` §3.2.1 "Boot show and activation" (A·R491, item WIN1):
        // `Device::Init`'s rows 7–11, after the window exists and before the device —
        // shown normal, updated, foreground, active, then non-topmost (windowed) with no
        // size / move / activate. Once: this body is each process's one window creation,
        // and nothing later re-raises the window.
        crate::play::win32::boot_show_and_activate(&window, present.full_screen);
        // Item FS1 (U37, `ui/frontend.md` §3.2.1: *"with a full-screen preference the same code
        // puts the character list on a full-screen 800×600 mode"*): row 12's device is created
        // full screen — the display mode of the presentation's own W × H (the boot force's
        // 800×600 before the world), the window restyled `0x92000000` and topmost at the mode's
        // size. winit creates the window titled (U190), so the style word is written here, before
        // the mode, rather than at `CreateWindowExA`. A refused mode is served windowed, said
        // (ADR 0005 D5).
        if present.full_screen {
            let c = crate::play::resolution::change_presentation_window(
                &window, size.0, size.1, true, refresh,
            );
            if let Some(code) = c.refused {
                println!(
                    "display: the {}x{} display mode was refused (DISP_CHANGE {code}) — \
                     presenting in a window (ADR 0005 D5)",
                    size.0, size.1
                );
            }
            size = c.size;
        }
        // `ac_render::backend`: DX12 on Windows, for the per-vblank FIFO pacing
        // the Frame-cadence row measured (Vulkan released images in bursts).
        let instance = ac_render::backend::instance_with_adapter();
        let surface = instance
            .create_surface(window.clone())
            .map_err(|e| e.to_string())?;
        let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::HighPerformance,
            compatible_surface: Some(&surface),
            force_fallback_adapter: false,
        }))
        .map_err(|e| format!("no adapter: {e}"))?;
        let (device, queue) = pollster::block_on(
            adapter.request_device(&ac_render::backend::device_descriptor(&adapter)),
        )
        .map_err(|e| e.to_string())?;
        // Item VB2 (§3.10.5.2 CLIENT (2)): the presentation is the size the window was asked
        // for (screen-clamped), never the client area it got; the client area sizes the swap
        // chain alone ([`crate::play::resolution::BackBuffer`]).
        let wsize = window.inner_size();
        let (bw, bh) = if crate::play::win32::is_full_screen() {
            size
        } else {
            crate::play::resolution::screen_clamped(&window, size.0, size.1)
        };
        let mut config = surface
            .get_default_config(&adapter, bw.max(1), bh.max(1))
            .ok_or("surface unsupported by adapter")?;
        // Present unsynced, said explicitly: `get_default_config` takes the
        // surface's FIRST listed present mode, and that differs by backend —
        // Fifo under Vulkan, Mailbox under DX12 — so the mode is never left to
        // the default. `ac_render::backend::present_mode` is retail's own law
        // (`specs/render/pipeline.md` §3.10.2: windowed presents
        // `D3DPRESENT_INTERVAL_IMMEDIATE` whatever `Display.SyncToRefresh`
        // says; only the fullscreen arm syncs, and only when the preference is
        // set), and `display_prefs()` is the one hook the Options page will
        // flip. There is no frame limiter either — §3.10.1's `DoFrameSleep` is
        // `Sleep(0)` while active — so an uncapped loop is the parity answer.
        let caps = surface.get_capabilities(&adapter);
        config.present_mode = ac_render::backend::present_mode(
            &caps.present_modes,
            ac_render::backend::display_prefs(sync_to_refresh),
        );
        // The HUD is composited on the ENCODED bytes (see `Overlay::new`), so
        // the overlay pass needs a non-sRGB VIEW of the very same swapchain
        // image the world pass just wrote. Ask for it up front; a surface
        // whose format is already linear-free needs nothing.
        let hud_format = Overlay::target_format(config.format);
        if hud_format != config.format {
            config.view_formats.push(hud_format);
        }
        // Item VB2: the swap chain is `Flip`'s copy destination (the back buffer, which the
        // brightness ramp of item OP4 copies from, is its own texture).
        if !caps.usages.contains(wgpu::TextureUsages::COPY_DST) {
            return Err("surface cannot be a copy destination (item VB2's flip)".into());
        }
        config.usage |= wgpu::TextureUsages::COPY_DST;
        // Item PP3 — `pipeline.md` §3.10.10 CLIENT 2: the driver's default queue, 3 (wgpu's
        // default is 2).
        config.desired_maximum_frame_latency = ac_render::backend::MAX_FRAME_LATENCY;
        let back =
            crate::play::resolution::BackBuffer::new(&device, &config, (wsize.width, wsize.height));
        back.configure(&surface, &device);
        // §3.10.10 (2): `OnDeviceDisplayModeChange` runs after every device creation too —
        // its three black presents (item PP3).
        crate::play::resolution::present_three_black_frames(
            &surface, &device, &queue, &back, &window,
        );
        // Said once, so a timing report can name the presentation it ran under
        // rather than guess it from the frame period.
        let info = adapter.get_info();
        println!(
            "gfx: {} ({:?}), back buffer {}x{} {:?} on client {}x{}, present {:?} ({}, offered {:?}), max frame latency {}",
            info.name,
            info.backend,
            config.width,
            config.height,
            config.format,
            back.client().0,
            back.client().1,
            config.present_mode,
            if ac_render::backend::is_synced(config.present_mode) {
                "SYNCED — no unsynced mode on this surface; a divergence from §3.10"
            } else {
                "unsynced, as §3.10 windowed"
            },
            caps.present_modes,
            config.desired_maximum_frame_latency
        );
        let overlay = Overlay::new(&device, hud_format, config.width, config.height);
        let ui = crate::play::uiquads::UiQuads::new(&device, hud_format);
        Ok(GfxCarry {
            window,
            surface,
            device,
            queue,
            config,
            back,
            present_modes: caps.present_modes.clone(),
            overlay,
            ui,
            // Filled by [`App::boot_cursor`] once the interface is open.
            cursor_cache: HashMap::new(),
            pending_client: None,
        })
    }

    /// The OS cursors and the boot cursor, on a window that already exists — after the
    /// interface is open, because the icons are the interface DAT's and the boot cursor is
    /// `gmUIFlow::gmUIFlow`'s (§3.17.2), which `Client::InitUI` constructs after `Device::Init`
    /// (`ui/frontend.md` §3.2.1, A·R525 row 7).
    pub fn boot_cursor(
        event_loop: &ActiveEventLoop,
        carry: &mut GfxCarry,
        ui: &UiEnv,
        cursor_mgr: &mut CursorManager,
    ) -> CursorToken {
        // `framework.md` §3.17.5's handoff: every prepared 32x32 icon becomes an
        // OS cursor here, because the event loop is the only place `winit` can
        // build one. A surface the DAT refused (over 32 px, or undecodable) is
        // simply absent from the set and §3.17.2 step 2 then does nothing.
        carry.cursor_cache = ui
            .cursor_icons
            .iter()
            .filter_map(|(&(did, hot), img)| {
                let src = winit::window::CustomCursor::from_rgba(
                    img.rgba.clone(),
                    ac_ui::cursor::ICON as u16,
                    ac_ui::cursor::ICON as u16,
                    img.hotspot.0,
                    img.hotspot.1,
                )
                .ok()?;
                Some(((did, hot), event_loop.create_custom_cursor(src)))
            })
            .collect();
        // The boot cursor (`gmUIFlow::gmUIFlow`, §3.17.2): UICURSOR enum 1 at
        // hotspot (0, 0), set before any world state exists. That sentence is
        // now literally true — it is set on the pre-world screen.
        let boot = ui
            .cursor_dids
            .get(&ac_ui::cursor::uicursor::DEFAULT)
            .copied();
        let shown = cursor_mgr.set_cursor(boot, ac_ui::cursor::DEFAULT_HOTSPOT, true);
        if let Some(t) = shown {
            if let Some(c) = carry.cursor_cache.get(&t) {
                carry
                    .window
                    .set_cursor(winit::window::Cursor::Custom(c.clone()));
            }
        }
        shown
    }

    /// Build the world's GPU state on a window and device that already exist,
    /// and become the drawing screen.
    pub fn adopt_gfx(&mut self, carry: GfxCarry) -> Result<(), String> {
        self.cursor_cache = carry.cursor_cache;
        let tex_prefs = self.render_prefs().texture_prefs();
        self.pref_shadows.gpu_texture_key = Some(tex_prefs.key());
        self.doll = Some(Doll::new(
            carry.device.clone(),
            carry.queue.clone(),
            tex_prefs,
        ));
        self.avatar = Some(Doll::new(
            carry.device.clone(),
            carry.queue.clone(),
            tex_prefs,
        ));
        let depth = create_depth_target(&carry.device, carry.config.width, carry.config.height);
        // WL2: the world pass writes the swapchain image AS IS (the raw view,
        // like the HUD) — `pipeline.md` §3.7.1 samples every texture with no
        // sRGB decode and D3D9's backbuffer takes the shaded value verbatim.
        let world = crate::worldframe::WorldGpu::build_with(
            &carry.device,
            &carry.queue,
            Overlay::target_format(carry.config.format),
            &self.dats,
            &self.scene,
            tex_prefs,
        )?;
        // The HUD anchors to the real window from the first frame (§3.6).
        self.ui.set_display(carry.config.width, carry.config.height);
        // No re-title here: [`WINDOW_TITLE`] is fixed for the process, and
        // stamping the character's name in was ours, not retail's (A2.1e).
        let ui = carry.ui;
        self.gfx = Some(Gfx {
            window: carry.window,
            surface: carry.surface,
            device: carry.device,
            queue: carry.queue,
            config: carry.config,
            back: carry.back,
            present_modes: carry.present_modes,
            depth,
            world,
            overlay: carry.overlay,
            ui,
            pending_client: carry.pending_client,
            markers: None,
            host_draw: None,
        });
        // Item LNXRES2 (off Windows only; a no-op on Windows): the Resolution list from the
        // window's monitor, now that there is a window — or at the first `Resized` if it
        // has no monitor yet.
        self.rebuild_resolution_list_once();
        Ok(())
    }

    pub fn init_gfx(&mut self, event_loop: &ActiveEventLoop) -> Result<(), String> {
        // A2.1e: no per-character title is built here — see [`WINDOW_TITLE`].
        // §3.2.1: the window's size is the DEVICE's presentation, never
        // `--size` read directly. On this path the override has already been
        // forced and released ([`unattended_device`]), so it is the play size.
        let present = self
            .device
            .load_display_preferences(&self.args.display_preferences())
            .ok_or("display preferences below the 800x600 floor (§3.2.1)")?;
        let mut carry = App::create_window_and_device(
            event_loop,
            present,
            // A2.1e: a fixed caption, never `acre — <character>`.
            WINDOW_TITLE,
            &self.args.preferences,
            // Item AI2: this path opens straight into the world.
            true,
        )?;
        self.cursor_shown =
            App::boot_cursor(event_loop, &mut carry, &self.ui, &mut self.cursor_mgr);
        self.adopt_gfx(carry)
    }

    /// `gmGamePlayUI::Update` (`ui/frontend.md` §3.4): **the character set
    /// arriving while in-world bounces the client back to CHARACTERMANAGEMENT.**
    /// That is the whole of "Exit to Character Selection" — the ladder sends
    /// `0xF653 LogOffCharacter`, the server answers and then re-sends `0xF658`,
    /// and this edge is what the arrival drives. Committed on the frame tick
    /// like every other swap (§3.1).
    pub fn tick_flow(&mut self) {
        if !self.char_set_in_world {
            return;
        }
        self.char_set_in_world = false;
        if self.flow.cur_mode() != mode::GAMEPLAY {
            return;
        }
        // **The queue is committed by the SCREEN'S owner, not here.** §3.2 is
        // one ordered sequence — destroy the outgoing screen, then build the
        // incoming one — and this side can only do the first half: the
        // `gmCharacterManagementUI` tree is [`Frontend`]'s. So the word is
        // queued (§3.1: queueing performs no swap) and the flow is handed over
        // with it still standing, and `Frontend::tick_flow` runs the commit and
        // the create. Committing here would leave the mode changed with nothing
        // built, which is precisely the "screen that cannot be left" §6.14
        // warns about, one stage out.
        // **The character is out of the world, so the session must stop saying
        // it is in one.** This is A2.1d's first bug: `Session` had no way back
        // to its pre-entry state, so `in_world()` stayed true across the round
        // trip and the selection screen — which polled it — re-entered the
        // world on the tick it was built, with nothing pressed. The reset
        // belongs here because THIS is the moment the server confirms it: the
        // fresh `0xF658` follows the shard's own `[LOGOUT]`.
        // `MotionTableManager::HandleExitWorld` (`animation.md` §3.15.3): the
        // dissolve's queue node reports cut short; the sequence goes with the App.
        self.end_gameplay_screen();
        self.delete_gameplay_panels();
        if self.flow.queue_ui_mode(mode::CHARACTERMANAGEMENT) {
            self.to_char_select = true;
            // `--probe-logoff` ends HERE, at the §3.4 edge itself, and not on a
            // later tick of the world pump: the very next thing `Client::advance`
            // does with this flag is destroy the `App`, so an exit condition
            // polled from `App::frame` is never evaluated again. The first version
            // of this leg put it there and sat in the character-selection screen
            // until the shell's `timeout` killed it — the terminator was in a body
            // that had stopped running, which no amount of adjusting its deadline
            // would have fixed.
            if let Some(at) = self.probe_logoff_at {
                let elapsed = self.now() - at;
                // **This leg's verdict is its own.** It used to inherit the walk's,
                // so a wedged character — a RIG fault the walk itself correctly
                // reports as INCONCLUSIVE — came back out of here as a FAIL about
                // the log-off. Those are different words for a reason: a leg that
                // says "I never got out of reach" is unambiguous, one that says
                // FAIL invites tuning the wrong knob.
                println!(
                    "PROBE-LOGOFF: the server answered `0xF653` and the character set is \
                     back {elapsed:.3} s after the request (retail's corpus median is \
                     5.177 s, §3.22.5.2) -> PASS"
                );
                if !self.probe_logoff_ok {
                    println!(
                        "  (the WALK before it did not pass — its own line says why. That is \
                         a separate verdict, and an INCONCLUSIVE walk is the rig, not the \
                         client.)"
                    );
                    crate::play::consolelog::exit(2);
                }
                crate::play::consolelog::exit(0);
            }
        }
    }

    /// `gmGamePlayUI`'s destruction (§3.2 step 2), as both of its outgoing edges run it —
    /// CHARACTERMANAGEMENT (`tick_flow`) and DISCONNECTED (item NW2,
    /// [`Self::leave_for_disconnected`]).
    fn end_gameplay_screen(&mut self) {
        // Item LF4: a screen left before the player's create has no body to exit.
        // Item TOUCH1: `exit_world`'s `report_collision_end(1)` resolves the table's
        // partners through the directory, which still stands here.
        {
            let states = self.player_table_states();
            let mut resolve = |id: u32| states.get(&id).copied();
            if let Some(d) = self.driver.as_mut() {
                d.sim.obj.handle_exit_world(&mut resolve);
            }
        }
        self.log_player_collision_reports("exit_world");
        self.gameplay_ui_destroyed();
        // The display re-force (item 9 (c)) is the `Frontend`'s on these edges, after the App.
        self.ui_main_framework_reset();
        // **Item TP4** — §3.8.1's THIRD entry point,
        // `CObjectMaint::DestroyObjects()`, whose two rel32 callers are
        // `SmartBox::Reset` (leaving the world) and the destructor: the whole
        // object table goes, and with it every `CPhysicsObj`. `leave_world`
        // empties this session's directory; the bodies are here. Item TOUCH1:
        // `DeleteObject(CPhysicsObj*)` runs each body's `exit_world` and `leave_world`
        // (`world/objects.md` §3.8.1), both `report_collision_end(1)` callers — every
        // creature body's table emptied, its ends reported, before the map goes.
        {
            let session = &self.session;
            let mut resolve = |id: u32| crate::play::world::session_object_state(session, id);
            self.motions.destroy_objects_sweep(&mut resolve);
        }
        self.motions = crate::motions::Motions::new();
        // Item FX6 (OL1): the same `DestroyObjects` frees the lost-cell table
        // (`world/objects.md` §3.8.1).
        self.objmaint.destroy_objects();
        self.session.leave_world();
        // Item SL2 — `panels.md` §6.21.5.1 item 2: `OnEndCharacterSession` → `End`
        // flushes the whole range-check list.
        self.range_checks.flush();
        // `world/portalspace.md` §9 step 8: **do NOT gate this swap on the ladder
        // finishing** — retail's log-off ladder never completes (it needs >= 9.0 s
        // and the server answers `0xF653` in a median 5.1769 s), so the swap rides
        // the server's answer and the ladder is thrown away wherever it is. This
        // is that throw.
        self.portal.abandon();
        self.world_hidden = false;
        self.tunnel = None;
        self.override_fov_distance = None;
        self.log_off_request_at = None;
        self.portal_started_at = None;
    }

    /// **`gmGamePlayUI::~gmGamePlayUI`'s body** (`panels.md` §6.7.7 item 7 steps 1–4, item 9;
    /// items TR3, VW4, ALLEG2) — the same on every edge, the quit included (item 9 (c)).
    /// Step 1: `UnRegisterAllNoticeHandlers` on the notice sub-object (`+0x98`), THEN its three
    /// dialogs closed in order and zeroed — `+0xB0` the wait dialog (always 0: no
    /// `gmGamePlayUI` body opens one, so ours holds no field and its `CloseDialog(0)` is a
    /// no-op), `+0xB4` the logout box, `+0xB8` the server-question box. The screen's own
    /// receiver hears none of the closes, so nothing is sent — **no `0x0275`** for an open
    /// question (the server times it out). Close 3 on a question still WAITING behind a
    /// non-modal queue-2 box is `panels.md` §6.19.1 (g) row 4 (retail faults in the HUD
    /// panels' still-live handlers): the shared body's waiting arm drops it with no notice
    /// (item POP11). Steps 2–3: the gameplay root hidden (the trade
    /// panel's hide builds `0x01F7`); step 4: `ClientUISystem::OnEndCharacterSession` →
    /// `CleanUpGameUI` (§6.6.3 item 3): the trade notice, the vendor close, the selection
    /// cleared. The display re-force follows on the caller's side (the window is the
    /// screen swap's).
    fn gameplay_ui_destroyed(&mut self) {
        self.gameplay_notices_registered = false;
        if let Some(ctx) = self.logout_context {
            self.close_dialog(ctx, ac_ui::dialog::DialogResult::No);
        }
        self.logout_context = None;
        if let Some(ctx) = self.gameplay_confirm.map(|c| c.dialog) {
            self.close_dialog(ctx, ac_ui::dialog::DialogResult::No);
        }
        self.gameplay_confirm = None;
        self.gameplay_root_removed();
        // Item USE2 — the indicator elements go with the gameplay root (§6.7.7 item 7): a
        // `gmUIElement_MiniGameIndicator` built for the next session has heard no `BeginGame`.
        self.minigame_lamp = false;
        self.clean_up_game_ui();
    }

    /// **The destructor's tail** (`panels.md` §6.7.7 item 9 (d), A·R519; item ALLEG3):
    /// `~gmGamePlayUI` tail-jumps through `GamePlayUI::~GamePlayUI` to `~UIMainFramework`, whose
    /// first call is `DialogFactory::Reset` ([`crate::play::hud::reset_dialogs`]) — after the three silent
    /// closes, `CleanUpGameUI` and the display re-force, and BEFORE any panel is deleted (the
    /// root is only queued for delete). Every OPEN dialog closes with its own data and no answer
    /// set, heard by the still-live panel handlers: an open incoming-swear box answers
    /// `0x0275 {1, ctx, 0}` (`allegiance_close_dialog`), an open fellowship invite — one the
    /// server already aborted included — `0x0275 {4, ctx, 0}` (`fellowship_request_close_dialog`).
    /// The gameplay / logout boxes are already closed; every other kind sends nothing on No. The
    /// connection is `Session::send_blob`'s pick at send time (item 9 (b)): the logon connection
    /// after character select's `ExecuteLogOff`, the world connection before the quit's, after a
    /// boot's `0xF653`; none after a lost connection — dropped. A WAITING entry is dropped with no
    /// notice (§6.19.1 (g) row 5, item POP11's continuation). The panel destructors
    /// ([`Self::delete_gameplay_panels`]) then find their fields zero.
    fn ui_main_framework_reset(&mut self) {
        crate::play::hud::reset_dialogs(self);
    }

    /// The gameplay root's deletion (`panels.md` §6.7.7 item 7 step 5, item ALLEG1):
    /// `RemoveRootElement` only queued it; the next `UIElementManager::UseTime`'s
    /// `CleanDeleteQueue` deletes the subtree, and each panel's destructor runs then —
    /// after the swap, so after every step above. Ours: the `App` is dropped right after
    /// the screen goes, so the destructors the §§ state run here, last. Only one is
    /// stated with a body that acts on the way out: `~gmAllegianceUI` (§6.5.2 item 5), whose
    /// closes are silent (item ALLEG2) and find nothing: the screen's `Reset` closed its open
    /// boxes first (A·R519, item ALLEG3). Its callers run it after the screen's teardown and,
    /// on the quit edge, after the epilogue's `ExecuteLogOff` (item 9 (c) step 4).
    pub(crate) fn delete_gameplay_panels(&mut self) {
        self.allegiance_panel_destroyed();
    }

    /// **Item NW2 — DISCONNECTED from gameplay** (`ui/frontend.md` §3.4.2). `queued` is the
    /// caller's `QueueUIModeWithError` answer (a boot queues unguarded, `RecvNotice_ServerDied`
    /// behind its guard). On the commit, `gmGamePlayUI`'s destructor runs first:
    /// `EndSession(false)` — latched once — with the player in the world is
    /// `CPlayerSystem::LogOffCharacter(false)`: `SaveToServer` (not forced), then `0xF653`.
    /// Then the screen goes, and the [`Frontend`] builds DISCONNECTED with the message.
    pub fn leave_for_disconnected(&mut self, queued: bool) {
        if !queued || self.flow.cur_mode() != mode::GAMEPLAY || self.to_disconnected {
            return;
        }
        self.end_session();
        self.end_gameplay_screen();
        self.delete_gameplay_panels();
        self.to_disconnected = true;
    }

    /// `gmGamePlayUI`'s destructor's `EndSession(false)` (`ui/frontend.md` §3.4.2 step 2,
    /// `panels.md` §6.7 item 7.1; `messages-outbound.md` §3.22.5.1 *`EndSession`'s mid-air test*,
    /// A·R423, item LO4), in order: (1) the `+0xC4` latch — already set → nothing; else set it
    /// (the ladder latches it first, so after a logout or the quit this does nothing). (3) No
    /// SmartBox player → nothing more; the latch stays set. (4) The player's `transient_state`
    /// CONTACT bit: set → caller (b), `LogOffCharacter(false)` (steps 4–6, item LO3); clear (mid-air)
    /// → `+0xC4` cleared and `Cannot log off while in mid-air.` at `0x1A` — no save, no `0xF653`.
    fn end_session(&mut self) {
        if self.end_session_sent {
            return;
        }
        self.end_session_sent = true;
        if !self.session.in_world() {
            return;
        }
        // `messages-outbound.md` §3.22.5.1 (A·R422): with no player object it does nothing.
        let Some(contact) = self.driver.as_ref().map(|d| d.sim.obj.contact()) else {
            return;
        };
        if contact {
            self.log("gmGamePlayUI::~ → EndSession(false) → LogOffCharacter(false)");
            self.log_off_character();
        } else {
            self.end_session_sent = false;
            self.log("gmGamePlayUI::~ → EndSession(false): mid-air — nothing logged off");
            self.add_text_to_scroll("Cannot log off while in mid-air.", 0x1A, 0);
        }
    }

    /// **Item LO4 — caller (e), the idle log-off** (`messages-outbound.md` §3.22.5.1, A·R423):
    /// `ClientUISystem::UseTime` — `Timer::cur_time − GetLastInputTimestamp()` STRICTLY over
    /// `INACTIVE_TIME_BEFORE_LOGOUT` (1200.0 s, a read-only constant), the player's PlayerDesc
    /// present (the player's weenie exists) and not `PlayerIsPSR` → `LogOffCharacter(false)`.
    /// Nothing on the arm resets the clock, so it calls again on every frame while that holds
    /// (the §'s own DERIVED reading).
    pub(crate) fn idle_log_off_tick(&mut self) {
        let player_weenie = self
            .session
            .player_id()
            .is_some_and(|p| self.session.object(p.0).is_some());
        if self.now() - self.last_input_event > INACTIVE_TIME_BEFORE_LOGOUT
            && player_weenie
            && !self.player_is_psr()
        {
            self.log("ClientUISystem::UseTime: idle > 1200 s → LogOffCharacter(false)");
            self.log_off_character();
        }
    }

    /// **Items FX4 / LO3 — a quit from gameplay** (`ui/panels.md` §6.10.1, `ui/frontend.md`
    /// §3.4.2 / §3.5, `messages-outbound.md` §3.22.5.1's caller table, A·R422): the quit arm latches
    /// `+0xC4` and queues EPILOGUE, so the swap's `EndSession` does nothing; `gmEpilogueUI`'s
    /// constructor — only while a server connection exists (`currServerRecID_ ≠ 0`) — calls
    /// `LogOffCharacter(true)`: `SaveToServer(false)` and `ExecuteLogOff` at once (steps 2–3, 9–10).
    /// No `0xF653`, no `Logging off...` line, no wait, the latch untouched. The caller's
    /// `Session::logoff` (`Client::Disconnect` → `LogOffServer`) follows.
    ///
    /// Item ALLEG2 (`panels.md` §6.7.7 item 9 (c)): `UseNewMode` runs the gameplay screen's
    /// deleting destructor BEFORE the epilogue's create, so the SAME teardown as character
    /// select runs first — the unregistration and the three silent closes, the root hide (a
    /// shown trade panel's `0x01F7` on the world connection, still current), `CleanUpGameUI`
    /// and the 800x600 re-force, then `Reset` (an open swear box / invite answered `0x0275
    /// {…, 0}` on the world connection; A·R519, item ALLEG3) — and only then
    /// `LogOffCharacter(true)`.
    pub fn quit_from_gameplay(&mut self) {
        // Item EXT29: a host's logout first, while the world can still be read.
        self.ext_leaving_world();
        self.end_session_sent = true;
        self.gameplay_ui_destroyed();
        self.gameplay_ui_dtor_display();
        self.ui_main_framework_reset();
        if self.session.current_server_set() {
            self.log("gmEpilogueUI → LogOffCharacter(true): save, then ExecuteLogOff");
            self.save_module(false);
            self.session.execute_log_off();
        }
        // The EPILOGUE swap destroyed `gmGamePlayUI` too; its root's subtree is deleted at
        // the epilogue screen's first `UseTime`, after this constructor (item ALLEG1).
        self.delete_gameplay_panels();
    }

    /// **Item FT7 — W1a's link arm** (`physics/frame.md` §3.7 W1a; the reading is
    /// `Client::GetConnectionStatus`, `ui/panels.md` §6.12): every
    /// [`bind::indicator::CHECK_LINK_STATUS_INTERVAL`] of `Timer::cur_time`, the seconds since the
    /// current server was last heard; past [`DISCONNECT_TIME`] → `ServerDied` (DISCONNECTED,
    /// *"The connection to the server has been lost!"*, behind its guard).
    /// [DERIVED — `physics/frame.md` §3.7 W1a (item FT7): "after 40.0 s down" read as the connected
    /// link's silence STRICTLY over 40.0 s; a link reported not connected raises nothing here
    /// (the slot's loss is NW2's `ServerDied`) — the row does not state that arm.]
    pub fn player_system_link_check(&mut self) {
        let now = self.now();
        if now < self.link_check_next {
            return;
        }
        self.link_check_next = now + bind::indicator::CHECK_LINK_STATUS_INTERVAL;
        let (silent, connected) = self.link.connection_status(now);
        if connected && silent > DISCONNECT_TIME {
            self.log(&format!(
                "W1a: nothing heard from the server for {silent:.1} s (DISCONNECT_TIME {DISCONNECT_TIME:.1}) — ServerDied"
            ));
            let text = self.connection_lost_text();
            let queued = self.flow.recv_notice_server_died(text);
            self.leave_for_disconnected(queued);
        }
    }

    /// `gmUIFlow::RecvNotice_ServerDied` with `ID_NetErr_ConnectionLost` (table enum
    /// `0x10000002` = STRING_TABLE `0x23000002`, `ui/frontend.md` §3.4.2): *"The connection to
    /// the server has been lost!"*.
    pub fn connection_lost_text(&self) -> String {
        self.ui
            .strings
            .get_named(crate::play::datapatch::STRINGS, "ID_NetErr_ConnectionLost")
            .map(|e| e.render(|_| None))
            .unwrap_or_else(|| "ID_NetErr_ConnectionLost".to_string())
    }

    /// `Device::Activate` / `Device::Deactivate` (`render/pipeline.md` §3.10.10 (4), item PP3) —
    /// the one writer of `m_bIsActiveApp` for every arm (the focus, a minimise, a window drag):
    /// `DoFrameSleep`'s pad (item FT7), the sound manager's `PlaySound*` skip (`audio/sound.md`
    /// §3.7.1, item SN1) and, windowed, Deactivate's arrow cursor. Full screen (§3.10.10 (5)(e),
    /// item FS2): the arrow-cursor call is skipped and retail's own code does nothing more; the
    /// D3D9 runtime's minimise / desktop mode / re-entered mode are
    /// [`crate::play::resolution::full_screen_deactivate`] / [`full_screen_activate`].
    pub fn set_active_app(&mut self, active: bool) {
        self.sound_set_active(active);
        self.device.set_active_app(active);
        let full_screen = crate::play::win32::is_full_screen();
        if !active {
            if full_screen {
                if let Some(g) = &self.gfx {
                    crate::play::resolution::full_screen_deactivate(&g.window);
                }
            } else {
                crate::play::win32::set_arrow_cursor();
            }
        } else if full_screen {
            if let Some(g) = &self.gfx {
                crate::play::resolution::full_screen_activate(
                    &g.surface, &g.device, &g.queue, &g.back, &g.window,
                );
            }
        }
    }

    /// The frame with no world to plan (`ui/frontend.md` §3.2.2 frames N…):
    /// `SceneTool::StartFrame`'s opaque black clear at the current size, the
    /// HUD, one present.
    pub fn present_without_world(&mut self) {
        // §3.1.5: the UI's dirty rects and every quad, this frame (no world, no indicator).
        self.draw_ui_frame(None, true);
        let Some(g) = &self.gfx else { return };
        let frame = match g.surface.get_current_texture() {
            Ok(f) => f,
            Err(wgpu::SurfaceError::Lost | wgpu::SurfaceError::Outdated) => {
                // Item PP3 — `pipeline.md` §3.10.10 CLIENT 3: reset, then three black presents.
                crate::play::resolution::reset_lost_surface(
                    &g.surface, &g.device, &g.queue, &g.back, &g.window,
                );
                return;
            }
            Err(e) => {
                eprintln!("surface: {e}");
                return;
            }
        };
        // Item VB2: the frame draws into the W x H back buffer; `flip` presents it 1:1.
        let hud_view = Overlay::attachment_view(&g.back.texture, g.config.format);
        let mut encoder = g.device.create_command_encoder(&Default::default());
        // The black clear, then the UI's objects with the Viewport holes in place (item DV1).
        crate::play::doll::record_ui_frame(
            &mut encoder,
            &hud_view,
            &g.depth.view,
            &g.ui,
            (g.config.width, g.config.height),
            wgpu::LoadOp::Clear(ac_render::renderer::CLEAR_COLOR),
            &|el| self.viewport_doll(el),
        );
        if let (Some(b), Some(pass)) = (self.gamma_ramp, self.gamma_pass.as_mut()) {
            pass.record(
                &g.device,
                &g.queue,
                &mut encoder,
                &g.back.texture,
                &hud_view,
                b,
            );
        }
        g.back.flip(&mut encoder, &frame.texture);
        g.queue.submit([encoder.finish()]);
        g.window.pre_present_notify();
        frame.present();
        crate::scenetool::end_frame();
        crate::present_log::present(g.config.width, g.config.height, true, "gameplay-no-world");
        // Item SHOT1: the presented frame, if the screenshot key armed it (no plan: no sidecar).
        self.finish_screenshot(None);
        self.frames_drawn += 1;
        self.stages.end();
    }

    /// **Item UH1** — the gameplay tree's slots destroyed since the last frame
    /// ([`ac_ui::tree::UiManager::take_freed`]): every index this App keys by gameplay
    /// element forgets them (the input state, the tooltip, the text papers, the indicator
    /// states, the text fields, the list tables), and only then may the tree reuse them.
    pub fn drain_freed_ui(&mut self) {
        let freed = self.ui.gameplay.take_freed();
        if freed.is_empty() {
            return;
        }
        let had_hot = self.mouse.hot_click_held();
        // Item FT7 — W8c: `DeletingElement` flags the hit test only when the deleted element was
        // the mouse capture or the last element over (`framework.md` §3.12, A·R33).
        if self.mouse.forget(&freed) {
            self.ui.gameplay.flag_mouse_hit_test();
        }
        if had_hot && !self.mouse.hot_click_held() {
            // The hot Button's element went: its listener with it (item FT1).
            self.ui.gameplay.gm_unregister(
                ac_ui::globalmsg::TICK,
                ac_ui::globalmsg::Listener::HotButton,
            );
        }
        self.tooltips.forget(&freed);
        for &i in &freed {
            self.text_paper_keys.remove(&i);
            self.indicator_states.remove(&i);
            self.text_fields.fields.remove(&i);
            self.ui.list_templates_at.remove(&i);
            self.ui.list_counts_at.remove(&i);
            if self.target_press_element == Some(i) {
                self.target_press_element = None;
            }
        }
    }

    pub fn frame(&mut self) {
        if self.exit_error.is_some() {
            return;
        }
        if let Some(f) = &self.fatal {
            self.exit_error = Some(f.clone());
            return;
        }
        // The Frame-cadence row's stage clock: every `mark` bills the time
        // since the previous one to its name, and does nothing while off.
        self.stages.begin();
        // `ui/chat.md` §3.11's radar cut measures the speaker against the player's
        // PHYSICS object; the session is handed it before any message is dispatched.
        // Item LF4: no listener before the body exists (the session falls back to the wire's
        // player position, none before his create).
        if let Some(p) = self.body_position() {
            self.session.set_listener(
                p.objcell.raw(),
                [p.frame.origin.x, p.frame.origin.y, p.frame.origin.z],
            );
        }
        // Item FT5 — `physics/frame.md` §3.7.1 / W1: `gmClient::UseTime` drains the UI message
        // queue BEFORE `Client::UseTime` — the queue-9 blobs the last frame's read queued.
        let ui = self.session.ui_queue_use_time();
        if let Err(e) = self.net_step(ui) {
            self.exit_error = Some(format!("net: {e}"));
            return;
        }
        // Item FT10 — W1a's stale-request arm (§3.7 W1a, A·R444): an enter-world unanswered
        // for 110.0 s → `ServerDied`.
        if self.session.stale_log_on_request(self.now()) {
            self.log("W1a: the enter-world request went unanswered for 110 s — ServerDied");
            let text = self.connection_lost_text();
            let queued = self.flow.recv_notice_server_died(text);
            self.leave_for_disconnected(queued);
        }
        // Item FT7 — W1a `CPlayerSystem::UseTime`'s link arm (`physics/frame.md` §3.7 W1a):
        // every 4.0 s (`CHECK_LINK_STATUS_INTERVAL`) the link status; 40.0 s down
        // (`DISCONNECT_TIME`) → `ServerDied`.
        self.player_system_link_check();
        // W1b `CPlayerModule::UseTime` (item FX19: `physics/frame.md` §3.7.2 puts it inside W1a,
        // after the link status and before the queued log-off). A save the session refuses
        // because `0x00A1` has not gone out yet stays dirty and goes on a later frame.
        self.save_module_if_due();
        // Items LO2 / LO3 — §3.22.5.1 (A·R422): `CPlayerSystem::UseTime` +0xF9: with `loggingOff`
        // set and `prevRequest == IR_NONE`, the latch is cleared and `RequestLogOff` runs — whatever
        // the session state (it tests neither `playerID`, the session nor the UI mode).
        if self.logging_off && self.session.pending_item_request().is_none() {
            self.logging_off = false;
            self.request_log_off();
        }
        // Item SL2 / FX12 — `panels.md` §6.21.5.1 item 3, `physics/frame.md` §3.7.2 W1a:
        // `CPlayerSystem::UseTime`'s last call, the range sweep, runs in W1, before W2's latch
        // (item FX19, so it reads the LAST frame's clock as retail's W1 does), ahead of W8's
        // UI tick and the world draw. Item 7's order then holds: this sweep reads the in-view
        // flag the LAST frame's draw left; W8e's hover pick clears it; this frame's draw sets it.
        self.calculate_object_range_checks();
        // `framework.md` §3.11.9 item 3: `ClientUISystem::UseTime` — a press's latched leave
        // ends the target mode here, a frame after the click (item MK2). (W1c, after W1a in
        // §3.7.2's rows — item FX12.) Item FT1: the panels' message-3 bodies that sat here
        // (vendor, journal, contracts, examination, map, the SmartBox UI's three) are id 3's
        // listeners now.
        self.client_ui_use_time();
        // `messages-outbound.md` §3.9.3.1: `UseTime`'s PBM_COMBAT arm — the meter and an
        // early release's auto-send (item CB2). (W1d, after W1c — item FX12.)
        self.combat_use_time();
        // W1d's tail: the pending combat-mode change (item FX19).
        self.combat_mode_use_time();
        self.stages.mark("range");
        // `Client::UseTime` → `Timer::update_time`: the frame's ONE clock read
        // (`physics/frame.md` §3.4). Everything below reads `self.now()`.
        self.latch_clock();
        // Item UH1: the gameplay tree's destroyed slots, forgotten before any reuse.
        self.drain_freed_ui();
        // §3.10.7: a `SetGamma` made on the last frame is the ramp from this one.
        self.gamma_ramp = self.gamma_next;
        self.tick_frame_clock();
        if let Err(e) = self.pump_net() {
            self.exit_error = Some(format!("net: {e}"));
            return;
        }
        // W7 — `world/objects.md` §3.8.0: `DBCache::UseTime` runs after the latch and
        // the net read (W4, item FX19: §3.7.2's row order) and before `SmartBox::UseTime`, where
        // the crossing is — one eviction per
        // record type per frame: the CELL free list (item HH7b), the SETUP and
        // PALETTE caches (HH13c), the ENVIRONMENT, GFXOBJ and SURFACE caches
        // (PF8) — all inside `records_use_time`.
        let now = self.now();
        self.dats.records_use_time(now);
        // Item MM4: the PARTICLE_EMITTER / PHYSICS_SCRIPT / PHYSICS_SCRIPT_TABLE stores' tick,
        // the same `DBOCache::UseTime` (one per type per frame), and the sound tables' (STABLE).
        self.effects.records.records_use_time(now);
        if let Some(s) = self.sound.as_mut() {
            s.tables_use_time(now);
        }
        self.stages.mark("net");
        // `framework.md` §3.9 / §3.11.7: `GetInput` (the events above), then
        // `CInputManager::UseTime` — the held edit keys' repeats (item KR1).
        // Item WG1 — `ui/panels.md` §6.4.2.2 (c.1): a `0x2C` a visibility relay's `Update` raised
        // outside the `OpenTab` call sites (a toggle's parent role) is delivered here, up its
        // parents. [DERIVED — retail delivers inside the relay's own `BroadcastElementMessage`;
        // ours at the next UI tick for those relays: a vendor / spell-bar host's answer lands one
        // frame later, every other host's is dropped either way (§6.4.2.2 (c.1)'s table).]
        // **Item FT1 — `UIElementManager::UseTime`'s shape** (`physics/frame.md` §3.7 W8,
        // CLIENT 6): the message deliveries (element messages; the spew rows' `0x10000003`;
        // the `0x2F` focus edges; the `0x18` visibility edges — each a drain or one compare),
        // W8b's listener removals, the input manager (W8f), then W8e: `BroadcastGlobalMessage
        // (3, 0)` to id 3's listeners ONLY. No body ticks per frame unless it is in that array.
        self.deliver_element_messages();
        self.spewbox_messages();
        self.deliver_focus_edges();
        self.deliver_visibility_edges();
        // W8b: the listener removals.
        self.process_ui_message_removals();
        // W8c `DoMouseUpdate` (item FT4): the hit test ONLY while `m_bPerformMouseHitTest` is
        // set (the constructor, `DeletingElement`); it clears the flag first. A pointer that
        // moved is the mouse-message path (`get_input_pointer`, W8f), not this.
        // Item FT7: no walk while the mouse is outside the window (`[G] dmu.left`; the flag is
        // cleared first either way).
        if self.ui.gameplay.take_mouse_hit_test() && !self.mouse.left_window {
            let (x, y) = (self.cursor.0 as i32, self.cursor.1 as i32);
            let n = self.mouse_moved(x, y);
            self.handle_notices(n);
        }
        // Item PICK2: the ladder's event callers of the W1 rows and the element messages,
        // before `Global_Loop`'s hover arm clears `found` (`panels.md` §6.24.3).
        self.cursor_events();
        // W8d `CheckTooltip`: one O(1) arm per frame.
        self.update_tooltip(self.now());
        // W8e: `BroadcastGlobalMessage(3, 0)` to id 3's listeners only (item FT1).
        self.broadcast_ui_tick();
        // `audio/sound.md` §3.7.3: the Sound media ops the machines ran in that broadcast
        // (`MediaMachine::Update`'s op 9), played after it (item SN1) — a drain, O(1) when empty.
        self.tick_sound();
        // W8f: the input manager's repeats (`framework.md` §3.11.7, item KR1).
        self.tick_key_repeat();
        // The combat UI's per-frame event reads (item FX19: §3.7.2 has no row for them; W1d's
        // pending combat-mode change runs at W1d).
        self.tick_combat_mode();
        self.stages.mark("flow");
        if self.to_char_select || self.to_disconnected {
            // The window is about to change hands; draw nothing more into it.
            return;
        }
        // **W8g `DrawDirtyRegions` — item FT4** (`physics/frame.md` §3.7 W8g, CLIENT 6: *"the
        // dirty-rect walk that paints ONLY marked rects (W8)"*, before W9): every owner's
        // marked rects painted now, before the world tick. The selection indicator is the
        // render step's (`draw_ui_frame(plan)` below, §6.9.6). Item INVUI1: this walk draws
        // no frame, so no Viewport scene is ticked here (`widgets.md` §4.7.2).
        self.draw_ui_frame(None, false);
        self.stages.mark("hud");
        // **Item FT6** — the input half (`physics/frame.md` §3.7.2 W3 / W8f, before
        // `SmartBox::UseTime`): `GetInput`'s tail and the held keys' edges.
        if let Err(e) = self.drive_input() {
            self.exit_error = Some(format!("move: {e}"));
            return;
        }
        // W7's CELL cache tick, in the pass before its `ChangePosition` (item BC2).
        self.cell_cache_use_time();
        // **Item FT6 — `SmartBox::UseTime` in §3.7.2's order** (W9a–W9k, CLIENT 7): the
        // prefetch poll, `ChangePosition` (its same-cell early-out inside), object
        // maintenance, the quantum, the time of day and the sky, ambient, the object-message
        // drain, the command interpreter, the degrade history.
        // W9a `CheckPrefetchStatus`.
        self.check_prefetch_status();
        // W9b `ChangePosition`, and its steps 21–24 (the ambient rebuild, item SN3).
        self.change_position();
        self.ambient_change_position();
        self.stages.mark("scene");
        // W9d `CObjectMaint::UseTime` (item PH1 / FT2b): the crossing's arms at their event,
        // the adopted positions, the 25 s drain.
        self.maintain_objects();
        self.stages.mark("objmaint");
        // The quantum (`CPhysics::UseTime`).
        if let Err(e) = self.drive() {
            self.exit_error = Some(format!("move: {e}"));
            return;
        }
        self.stages.mark("physics");
        // `ClientCombatSystem::UseTime`'s `PBM_JUMP` arm (`movement.md` §3.7.3,
        // item JH2): the bar's level, once per tick while the jump charges.
        self.tick_jump_bar();
        // `render/camera.md` §3.5's seed reads `SceneTool::m_FramesPerSecond` (item LR3).
        self.cam_set.frames_per_second = f64::from(crate::scenetool::frames_per_second());
        // W9e / W9f — `render/lighting.md` §3.9: `CPhysics::UseTime` runs BEFORE
        // `GameTime::UseTime` and `LScape::UseTime`, in the one `SmartBox::UseTime`.
        self.tick_atmosphere();
        // W9g `Ambient::UseTime` (item SN3).
        self.ambient_use_time();
        // W9h `SceneTool::Think` (item MM2): S9's clock for this frame's draw, and S10's purge.
        self.scene_tool_think();
        // W9i — item FT5: SmartBox's object-message drain — the queue-10 blobs this frame's
        // read queued.
        let objects = self.session.smartbox_use_time();
        if let Err(e) = self.net_step(objects) {
            self.exit_error = Some(format!("net: {e}"));
            return;
        }
        // W9j `CommandInterpreter::UseTime` (item AR1's take-back and its re-send).
        if let Err(e) = self.command_interpreter_tick() {
            self.exit_error = Some(format!("move: {e}"));
            return;
        }
        // W9k — item OP4: `Render::CalcDegLevel`, last in `SmartBox::UseTime`, ahead of this
        // frame's draw (`world/envcell.md` §3.13.2.2(a), (h)1).
        crate::degrade::calc_deg_level(&self.render_prefs());
        self.stages.mark("world-tick");
        self.load_placements_if_due();
        self.run_place_if_due();
        // Item LF4: the probe legs read the player's body — they start once it exists.
        // Item PUB2: the legs exist only with the `probes` feature.
        #[cfg(feature = "probes")]
        let body = self.driver.is_some();
        #[cfg(feature = "probes")]
        if body && self.args.probe {
            self.run_probe();
        }
        #[cfg(feature = "probes")]
        if body && self.args.probe_seam.is_some() {
            self.run_probe_seam();
        }
        #[cfg(feature = "probes")]
        if body && self.args.probe_door {
            self.run_probe_door();
        }
        #[cfg(feature = "probes")]
        if body && self.args.probe_threshold.is_some() {
            self.run_probe_threshold();
        }
        #[cfg(feature = "probes")]
        if body && self.args.probe_unequip {
            self.run_probe_unequip();
        }
        #[cfg(feature = "probes")]
        if body && self.args.probe_d1.is_some() {
            self.run_probe_d1();
        }
        self.run_chat_lines();
        #[cfg(feature = "probes")]
        if body && self.args.probe_d3.is_some() {
            self.run_probe_d3();
        }
        self.stages.mark("probes");
        // Item EXT1 (ADR 0005 D9) seams 2 + 3: the host's view of this frame, then its actions.
        self.ext_tick();
        // **Item HH13b — the `dyn` stage named body by body.** The
        // 2026-09-22 loop log billed 5–20 ms of every crossing frame to one
        // `dyn` stage; none of the 35 crossings ran the 250 ms dynamics tick
        // (no `dyn-snapshot` mark on any of them), so the growth was in the
        // per-frame bodies below. Each is its own mark now; the tick keeps
        // `dyn` (its early-out, or the remainder after its own marks).
        self.rebuild_dynamics_if_due();
        self.stages.mark("dyn");
        self.pose_player_body();
        self.stages.mark("dyn-body");
        self.pose_doors();
        self.stages.mark("dyn-doors");
        // PS2: the particle tick, after the pose writers so an emitter reads
        // this frame's owner frames (`render/particles.md` §3.2's callers).
        self.tick_particles();
        self.stages.mark("dyn-fx");
        // `panels.md` §6.28.5: the doll's flash rides global message 3, the per-frame
        // tick.
        self.tick_doll_flash();
        self.stages.mark("dyn-doll");
        // `panels.md` §6.24.4: a lit world object's materials survive a dynamics
        // rebuild or re-add.
        self.push_world_lights();
        self.stages.mark("dyn-lights");
        self.send_ping_if_due();
        // A·R83 + `world/portalspace.md` §9 step 7: the arrival latch, its drain,
        // and the ladder they now hang off. (`save_module_if_due` is W1b's, at the top of the
        // frame — item FX19.)
        self.tick_portal_space();
        self.stages.mark("misc");
        // [DERIVED — item FX7: `UpdateCamera`'s lerp and viewer seek run here, after the whole
        // frame; only the targeting read (`camera_target_at_slot`) is taken at the player's slot
        // of the sweep (`quantum.md` §1 item 1, SW2) — nothing between his slot and here moves
        // him.]
        self.update_camera();
        self.stages.mark("camera");
        // Item PICK2: the ladder's event callers after the hover arm (`found` reads the arm's
        // 0, §6.24.3). `CheckCursor` runs inside each hit test (item CURSOR1,
        // `App::check_cursor`).
        self.cursor_events();
        self.stages.mark("cursor");

        // `world/portalspace.md` §3.6 — the tunnel scene, uploaded once per stay
        // in portal space and re-aimed every frame as the camera's yaw wanders.
        // Built HERE rather than in `tick_portal_space` because this is where the
        // device is, and driven off the ladder's own `scene_visible()` rather than
        // the one-shot `install_scene` flag, so a frame that arrives after the
        // install still finds it.
        let tunnel_view = self.prepare_tunnel();
        if tunnel_view.is_none() && self.portal_first_world_frame_at.is_none() {
            self.portal_first_world_frame_at = Some(self.now());
        }
        self.stages.mark("tunnel");
        // Item OP3 — step 5's `PrepareGraphicsDevice` → `Render::UpdateFromPreferences`
        // (`render/pipeline.md` §3.10.5.1): after the position change, before the world
        // draw. A draw-distance change zeroes the load position, so `world_up` is false
        // and this frame is §3.10.5.1(f)'s pass N — the black clear behind the UI.
        self.update_from_preferences();
        self.stages.mark("prefs");
        // Item EXT2: a hidden OS window draws and presents nothing; everything above ran.
        if self.os_window_hidden {
            return;
        }
        // §3.2.2's frames N, N+1, …: the swap has happened and the player's
        // `ObjectCreate` arm has not put a world up (it runs on the first net
        // pump, so this is the arm's FAILURE path once the App is up) — an
        // opaque black clear at the play size plus the HUD, nothing planned.
        if !self.world_up() {
            self.present_without_world();
            return;
        }
        // **This frame's whole plan** — matrices, the lighting regime, B.7's
        // cell walk / B.11's building walk, §4.3 (c)'s guard and (g)'s split —
        // taken by `acre::worldframe::plan_frame` before any borrow of the
        // device, because it needs none. `--world-shot` takes the same one, and
        // that is the whole of why the two pictures cannot diverge again.
        //
        // **Item LO1 — a hidden world is not planned.** `SmartBox::Draw` runs
        // `DrawNoBlit` only while `SmartBox::hidden` is 0 (`render/pipeline.md` §3.6;
        // `audio/sound.md`, A·R278), and the tunnel's install calls `SmartBox::Hide()`
        // (`world/portalspace.md` §3.3 step 6): while the tunnel is up no viewer is
        // updated, no world is culled or drawn and no pick is answered. So no plan is
        // taken on a tunnel frame; what a drawn frame leaves (the drawn cells, the
        // selected-in-view store, `view_proj`) stands until the world draws again.
        let mut plan = tunnel_view.is_none().then(|| self.world_plan());
        if let Some(p) = plan.as_mut() {
            self.apply_host_ambient_floor(&mut p.sky);
        }
        // The visibility walk is INSIDE `world_plan` now, so its mark moves with
        // it. `degrades` and `uniforms` moved further, into `WorldGpu::record`,
        // and are marked at its call site below — all four of the frame-cadence
        // lane's stages survive this refactor rather than two of them silently
        // becoming part of a neighbour's number.
        self.stages.mark("visibility");
        if let Some(p) = &plan {
            self.view_proj = p.view_proj;
            self.view_snapshot = Some((p.viewer, p.base));
        }
        // §6.9.6: the selection indicator's rectangle is a product of THIS
        // frame's world pass, from the viewer it drew with — handed to
        // `OnDraw` per rendered frame, never composed on the UI tick. Item FT4: the
        // dirty-rect walk ran at W8 above; this pass places the indicator off THIS frame's
        // plan and paints the owners that placement marked (and the `--debug-line` quads).
        self.draw_ui_frame(plan.as_ref(), true);
        self.stages.mark("indicator");
        if let Some(plan) = &plan {
            self.frames_drawn += 1;
            if self.frames_drawn % 60 == 1 && std::env::var_os("AC_FRAME_REPORT").is_some() {
                self.report_frame(plan);
            }
        }
        let Some(g) = &self.gfx else { return };

        let frame = match g.surface.get_current_texture() {
            Ok(f) => f,
            Err(wgpu::SurfaceError::Lost | wgpu::SurfaceError::Outdated) => {
                // Item PP3 — `pipeline.md` §3.10.10 CLIENT 3: reset, then three black presents.
                crate::play::resolution::reset_lost_surface(
                    &g.surface, &g.device, &g.queue, &g.back, &g.window,
                );
                return;
            }
            Err(e) => {
                eprintln!("surface: {e}");
                return;
            }
        };
        // Where a swapchain that is full makes the loop wait: FIFO back-pressure
        // lands here, not in `present`.
        self.stages.mark("acquire");
        // The image seen as raw bytes, for BOTH passes (WL2): the world pass
        // writes the shaded value as is — `pipeline.md` §3.7.1's SRGBTEXTURE 0
        // samples every texture as stored and D3D9's backbuffer encodes
        // nothing — and the HUD pass blends over it through the same view,
        // which is where `widgets.md` §3.2's composite arithmetic lives.
        // Item VB2 (`pipeline.md` §3.10.5.2 CLIENT (2)): the W x H back buffer, never the
        // client-sized swap-chain image — `flip` below copies it in 1:1.
        let view = Overlay::attachment_view(&g.back.texture, g.config.format);
        let hud_view = view.clone();
        let mut encoder = g.device.create_command_encoder(&Default::default());
        if let Some((tx, ty, tw, th)) = tunnel_view {
            // `SmartBox::Hide()` (`portalspace.md` §3.3 step 6): the world
            // renderer draws NOTHING while the tunnel is up — no terrain, no
            // statics, no dynamics. What draws instead is §3.6's one scene,
            // into the portal-space viewport's rect. If the tunnel is up and
            // its scene did NOT build, this pass still clears and draws
            // nothing: showing the world here would be the one thing portal
            // space exists to prevent.
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("world"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(ac_render::renderer::CLEAR_COLOR),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                    view: &g.depth.view,
                    depth_ops: Some(wgpu::Operations {
                        load: wgpu::LoadOp::Clear(DEPTH_CLEAR),
                        store: wgpu::StoreOp::Store,
                    }),
                    stencil_ops: None,
                }),
                timestamp_writes: None,
                occlusion_query_set: None,
            });
            if let Some(tn) = &self.tunnel {
                pass.set_viewport(tx, ty, tw, th, 0.0, 1.0);
                pass.set_scissor_rect(tx as u32, ty as u32, tw as u32, th as u32);
                // Item MM6: the last frame's per-draw words go; this frame's are made below.
                tn.renderer.end_frame();
                tn.renderer.record(&mut pass);
                tn.renderer.flush_alpha(&mut pass);
            }
        }
        // **The world draw — `world/portals.md` §4.3's envelope, through the
        // one path `--world-shot` also uses** (`acre::worldframe`). The
        // landscape half runs inside (c)'s guard through (d)'s region, (g)'s
        // depth-only clear follows, (h) stamps the doorways, and the cells draw
        // last. The clear used to be a hand-written literal in the pass above
        // and is `CLEAR_COLOR` on both arms now, so the window and the capture
        // cannot start from different grounds.
        if let Some(plan) = &plan {
            // **Item PICK1** — `set_selection_cursor`'s pixel → `update_viewpoint`'s ray
            // (`render/pipeline.md` §3.9.1/§3.9.2) and SL2's in-view id (`panels.md` §6.21.5.1
            // item 7) for THIS draw: the walk tests each part it admits (§3.9.3).
            let ray = self.selection_ray();
            let in_view_id = self.viewcone_check_object_id;
            let Some(g) = &mut self.gfx else { return };
            if let Some(d) = g.world.dynamics.as_ref() {
                d.arm_selection(ray, in_view_id);
            }
            let (device, queue, depth) = (g.device.clone(), g.queue.clone(), g.depth.clone());
            if let Err(e) =
                g.world
                    .prepare_atmosphere(&device, &queue, &mut self.dats, &self.scene, plan)
            {
                eprintln!("sky: {e}");
            }
            // Item UB1: the frame submits the world's upload with its own command buffer.
            g.world.defer_uploads = true;
            g.world.record(
                &device,
                &queue,
                &mut encoder,
                &view,
                &depth,
                Some(ac_render::renderer::CLEAR_COLOR),
                plan,
            );
            // Item LV1: the words `LScape::draw_check_blocks` wrote on this
            // draw stand until the next landscape draw writes them
            // (`cells.md` §3.8.2(h)); a frame that drew no landscape leaves
            // them (`ShouldDrawParticles` reads them on the next tick).
            if plan.land_view.is_some() {
                self.land_view = plan.land_view.clone();
            }
            // Item PICK1 — `SmartBox::DrawNoBlit`'s read-back (§3.9.7): the records and the
            // in-view store this draw wrote; the answer is delivered after the present.
            // A world with no dynamics list drew no part: the answer is 0.
            let (answer, in_view) = self
                .gfx
                .as_ref()
                .and_then(|g| g.world.dynamics.as_ref())
                .map_or_else(Default::default, |d| d.take_selection());
            self.read_back_selection(answer, in_view);
            // §3.13's `UpdateObjCell`, every uniform write and the world's
            // command recording all happen inside `record`, so it is ONE stage.
            // (The two marks that used to sit here billed the whole body to
            // `degrades` and nothing to `uniforms` — the world-shot refactor
            // moved the work and left the names.)
            self.stages.mark("record");
        }
        // **Item PF8 — the frame's releases.** Every GFXOBJ and SURFACE record
        // whose last holder dropped during this frame (a block that left the
        // square, a cell the free list destroyed, an object that left) is
        // parked now, at this frame's latched time — the stamp retail's
        // `FreelistAdd` writes for a release made in this pass (§3.8.0).
        {
            let now = self.now();
            self.dats.park_released(now);
            // Item TC1: LAND_BLOCK's `UseTime` — a destroyed parked block's composites
            // go with it (`world/cells.md` §3.5.2.1), CPU and device in one step.
            if self.scene.lscape.land_block_use_time(now) && self.scene.sweep_composites() > 0 {
                // Item MM11: each dropped composite's surface leaves `s_Resources`.
                let live = &self.scene.textures;
                self.dats.retain_composite_links(|c| live.contains_key(&c));
                if let Some(g) = &mut self.gfx {
                    g.world.sweep_composites(&self.scene);
                }
            }
            // Item SC4 — `CLandBlock::Destroy` → `destroy_static_objects`: a parked block
            // the cache destroyed takes its statics with it (`world/cells.md` §3.8.1 (a)).
            let evicted = self.scene.lscape.take_evicted_statics();
            if !evicted.is_empty() {
                self.push_block_statics(&evicted, &[]);
            }
            self.stages.mark("records");
        }
        // Item EXT19: the host's world markers, over the world and under the HUD, tested
        // against the depth the world pass just left — only on a drawn world frame (no plan in portal space) and only when a host has set any.
        if let Some(plan) = plan.as_ref().filter(|_| !self.markers.is_empty()) {
            if let Some(g) = &mut self.gfx {
                let target = (g.config.width, g.config.height);
                let verts = crate::markers::build(
                    &crate::markers::MarkerView::of(plan),
                    target,
                    &self.markers,
                );
                let format = Overlay::target_format(g.config.format);
                let device = &g.device;
                let pass = g
                    .markers
                    .get_or_insert_with(|| crate::markers::MarkerPass::new(device, format));
                pass.record(
                    &g.device,
                    &g.queue,
                    &mut encoder,
                    &view,
                    Some(&g.depth.view),
                    plan.base,
                    target,
                    &verts,
                );
            }
        }
        let Some(g) = &self.gfx else { return };
        // The UI's objects in walk order, the Viewport holes' scenes drawn in place (item DV1).
        crate::play::doll::record_ui_frame(
            &mut encoder,
            &hud_view,
            &g.depth.view,
            &g.ui,
            (g.config.width, g.config.height),
            wgpu::LoadOp::Load,
            &|el| self.viewport_doll(el),
        );
        self.stages.mark("record-hud");
        // Item EXT32: the host's 2-D frame, over the HUD and under the brightness ramp.
        let host_pending = std::mem::take(&mut self.host_draw.pending);
        let host_frame = self.host_draw.frame.clone().filter(|f| !f.is_empty());
        if !host_pending.is_empty() || host_frame.is_some() {
            if let Some(g) = &mut self.gfx {
                let format = Overlay::target_format(g.config.format);
                let device = &g.device;
                let pass = g
                    .host_draw
                    .get_or_insert_with(|| crate::hostdraw::HostDrawPass::new(device, format));
                for t in &host_pending {
                    pass.upload(&g.device, &g.queue, t);
                }
                if let Some(f) = host_frame.as_deref() {
                    pass.record(
                        &g.device,
                        &g.queue,
                        &mut encoder,
                        &hud_view,
                        (g.config.width, g.config.height),
                        f,
                    );
                }
            }
        }
        let Some(g) = &self.gfx else { return };
        // `render/pipeline.md` §3.10.7 / ADR 0005 D5: the brightness ramp, last.
        if let (Some(b), Some(pass)) = (self.gamma_ramp, self.gamma_pass.as_mut()) {
            pass.record(
                &g.device,
                &g.queue,
                &mut encoder,
                &g.back.texture,
                &hud_view,
                b,
            );
        }
        // `Flip` (§3.10.5.2): `Present(src = dest = (0, 0, W, H))`, 1:1 (item VB2).
        g.back.flip(&mut encoder, &frame.texture);
        // Item UB1: the world's one upload (every statics-renderer write since the last one,
        // drawn world or not) goes AHEAD of the frame, in the same submit.
        let uploads = g.world.take_uploads();
        g.queue
            .submit(uploads.into_iter().chain([encoder.finish()]));
        self.stages.mark("submit");
        g.window.pre_present_notify();
        frame.present();
        crate::scenetool::end_frame();
        // Both arms above opened with `LoadOp::Clear(CLEAR_COLOR)` over the
        // whole target — §3.2.2's clear table, `envcell.md` §6.3.1's backstop.
        crate::present_log::present(g.config.width, g.config.height, true, "gameplay");
        self.stages.mark("present");
        // Item SHOT1: the frame just presented, if the screenshot key armed it.
        self.finish_screenshot(plan.as_ref());
        // Item PICK1 — the world draw's pick answer raises `SmartBoxObjectFound` (§6.24.3).
        self.deliver_world_pick();
        let n = self.stages.frames.len() + 1;
        if let Some(s) = self.stages.end() {
            println!("{}", s.line(n));
        }
        self.tick_frame_timing();
    }
}

/// Apply a `ui/frontend.md` §3.2.1 presentation to the live window, NOW.
///
/// The resize is applied synchronously rather than requested and left to the
/// `Resized` event, because §3.2.1's law is resize-THEN-build: the incoming
/// screen must lay out against the new display, and an event that arrives after
/// the screen is constructed is one frame too late. `request_inner_size` answers
/// `Some` when the platform applied it immediately (Windows does); when it
/// answers `None` the window's own size is read back instead, and if that is
/// still the old size the `Resized` event finishes the job the way it always
/// did -- one frame of a mis-anchored screen, said out loud rather than assumed
/// away.
///
/// Everything downstream of the size is updated here too -- the surface config,
/// the swapchain and the overlay -- because `WindowEvent::Resized` will do the
/// same work again idempotently when it arrives.
/// §3.2.1's `SetWindowPos`: put `window` centred and clamped into the work area
/// of the monitor it is on. A·R82's item 4 — the pre-world window drew at the
/// top-left because nothing ever placed it, and §3.2.1 has said where it goes
/// since A·R76.
///
/// The arithmetic is [`display::centre_in_work_area`]; this reads the two
/// rectangles winit will give us. **The monitor rectangle stands in for the work
/// area** — see that function's `[DERIVED]` note. A window on no monitor at all
/// (winit answers `None` while a window is being created on some platforms) is
/// left where it is rather than placed at a guess.
///
/// Item AI1 (ADR 0005 D7): under `WindowStyle=Borderless` the window goes to its
/// monitor's top-left instead ([`borderless_origin`]), so a monitor-resolution
/// window covers the screen exactly.
pub fn centre_window(window: &Window) {
    if let Some((x, y)) = borderless_origin(window) {
        window.set_outer_position(winit::dpi::PhysicalPosition::new(x, y));
        return;
    }
    let Some(m) = window
        .current_monitor()
        .or_else(|| window.primary_monitor())
    else {
        return;
    };
    let mp = m.position();
    let ms = m.size();
    let outer = window.outer_size();
    let (x, y) = display::centre_in_work_area(
        (mp.x, mp.y, ms.width as i32, ms.height as i32),
        (outer.width, outer.height),
    );
    window.set_outer_position(winit::dpi::PhysicalPosition::new(x, y));
}

/// Item AI1 (ADR 0005 D7): the borderless window's place — its monitor's top-left —
/// or `None` under `WindowStyle=Retail`, on a titled (pre-world, item AI2) window,
/// or on no monitor, where retail's centre-and-clamp stands.
pub fn borderless_origin(window: &Window) -> Option<(i32, i32)> {
    if crate::acreini::window_style() != crate::acreini::WindowStyle::Borderless
        || window.is_decorated()
    {
        return None;
    }
    let m = window
        .current_monitor()
        .or_else(|| window.primary_monitor())?;
    let p = m.position();
    Some((p.x, p.y))
}

/// Item AI2 (ADR 0005 D7): the window's style for the half it is entering — titled
/// before the world (retail's pre-world window, `ui/frontend.md` §3.2.1's
/// `0x02CA0000`), `WindowStyle`'s in it. Called at the two §3.2.1 points that
/// change the display (`gmGamePlayUI`'s constructor and destructor), BEFORE the
/// resize, as `Device::ChangePresentation` restyles before it sizes; the frame
/// change keeps the outer size, so the caller must resize after it. Answers
/// whether the style changed. `WindowStyle=Retail` never changes it.
pub fn set_window_style_for(window: &Window, in_world: bool) -> bool {
    let decorated =
        !(in_world && crate::acreini::window_style() == crate::acreini::WindowStyle::Borderless);
    if window.is_decorated() == decorated {
        return false;
    }
    window.set_decorations(decorated);
    true
}

pub fn apply_presentation(
    gfx: Option<&mut GfxCarry>,
    present: Presentation,
    refresh: u32,
) -> Option<(u32, u32)> {
    let g = gfx?;
    // §3.2.2 `[G5]`: retail's move-and-size is ONE `SetWindowPos` — the client
    // size grown by the frame, the centre preserved, clamped into the work
    // area, `SWP_NOCOPYBITS` and nothing else — so the old client bits are
    // discarded, never copied into the enlarged window (`play::win32`). winit's
    // own resize copies them; it is the fallback only where there is no Win32
    // handle.
    let brush_black = crate::play::win32::class_background_is_black(&g.window);
    // §3.2.1 (A·R491 [P1], item WIN1): `ChangePresentation`'s first `SetWindowPos`, the
    // frame change after the restyle ([`set_window_style_for`], run by the caller first) —
    // `0x27`, no size / move / z-order. Item FS1 (U37): the full-screen restyle, the
    // display mode and the topmost place of a full-screen presentation, in that body
    // (§3.10.5.2 (2): windowed, both axes become the screen's when either exceeds it).
    let c = crate::play::resolution::change_presentation_window(
        &g.window,
        present.width,
        present.height,
        present.full_screen,
        refresh,
    );
    if let Some(code) = c.refused {
        // ADR 0005 D5: full screen never crashes — the window instead, said.
        println!(
            "display: the {}x{} display mode was refused (DISP_CHANGE {code}) — presenting in a \
             window (ADR 0005 D5)",
            present.width, present.height
        );
    }
    let (pw, ph) = c.size;
    let (got, placed) = match c.client {
        Some((w, h)) => (winit::dpi::PhysicalSize::new(w, h), true),
        None => {
            let want = winit::dpi::PhysicalSize::new(pw, ph);
            let got = g.window.request_inner_size(want).unwrap_or_else(|| {
                let s = g.window.inner_size();
                winit::dpi::PhysicalSize::new(s.width, s.height)
            });
            (got, false)
        }
    };
    crate::present_log::resize(
        placed.then_some(crate::play::win32::RESIZE_FLAGS),
        brush_black,
    );
    // Item LNXWIN2 (off Windows; `None` on Windows): what the request answered, said, and
    // the windowed size the window still owes until a `Resized` confirms it.
    g.pending_client = crate::play::resolution::note_size_request(
        c.full_screen,
        (pw, ph),
        (got.width, got.height),
    );
    // Item VB2 (§3.10.5.2 CLIENT (2)): the presentation and its back buffer are W x H; the
    // client area the window got sizes the swap chain only.
    g.config.width = pw.max(1);
    g.config.height = ph.max(1);
    g.back = g.back.renew(&g.device, &g.config, (got.width, got.height));
    // `ResetDevice` with `D3DSWAPEFFECT_DISCARD` (`pipeline.md` §3.10.2): the
    // swap chain is rebuilt at the new size and the old bits are gone — nothing
    // here presents, scales or copies them (§3.2.2's `SWP_NOCOPYBITS`).
    g.back.configure(&g.surface, &g.device);
    crate::present_log::reconfigure(g.config.width, g.config.height);
    g.overlay = Overlay::new(
        &g.device,
        Overlay::target_format(g.config.format),
        g.config.width,
        g.config.height,
    );
    // §3.2.1: `ChangePresentation` moves the window out of the way, restarts the
    // device and then `SetWindowPos`es it back placed and clamped — so the
    // placement belongs to the resize, both directions, not just to creation.
    // On Win32 that placement IS the `SetWindowPos` above; elsewhere winit's.
    if !placed {
        centre_window(&g.window);
    }
    // `ResetDevice` → `OnDeviceDisplayModeChange`'s three black presents at the size the
    // swap results in — every `ChangePresentation`, both screen swaps included
    // (`ui/frontend.md` §3.2.2, A·R306 / A·R376; item PS1).
    crate::play::resolution::present_three_black_frames(
        &g.surface, &g.device, &g.queue, &g.back, &g.window,
    );
    Some((g.config.width, g.config.height))
}

impl ApplicationHandler for App {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.gfx.is_none() {
            if let Err(e) = self.init_gfx(event_loop) {
                eprintln!("init: {e}");
                event_loop.exit();
            }
        }
    }

    fn window_event(&mut self, event_loop: &ActiveEventLoop, _id: WindowId, event: WindowEvent) {
        // Input arrives between redraws; the stage clock bills it to the next
        // frame as `input`.
        let is_redraw = matches!(event, WindowEvent::RedrawRequested);
        // Item UIFRAME1: an input event is not a notice (`framework.md` §3.18.5) — it bumps no
        // notice counter; each writer runs on its own notice.
        let entered = Instant::now();
        // Item EXT1 seam 5: an input event is offered to the host first; swallowed = not ours.
        if self.ext_input(&event) {
            return;
        }
        match event {
            WindowEvent::CloseRequested => {
                // `Device::Done()` (§3.5 / §3.2.1): the shutdown latch. Set
                // it BEFORE anything tears a screen down, so `gmGamePlayUI`'s
                // destructor does not resize the window on the way out.
                // Item BK2 — the close button / Alt-F4 in the world (`ui/frontend.md`
                // §3.4.2, A·R420): `WndProc` sets `m_bIsDone`, no further tick, then
                // `Client::Cleanup`'s `Disconnect` = `LogOffServer` (one LogOff to EVERY
                // open connection) before the UI goes — so NO `0xF653` and NO save:
                // never `quit_from_gameplay` / `EndSession` here.
                self.device.set_done();
                for out in self.session.logoff() {
                    let _ = send(&self.socket, out.to, &out.datagram);
                }
                event_loop.exit();
            }
            WindowEvent::Resized(size) => {
                // `ui/frontend.md` §3.2.2 "The window itself paints nothing":
                // `WM_SIZE` acts ONLY on `SIZE_MINIMIZED` (`Deactivate`); every
                // other `wParam` falls to `DefWindowProcA`. **A window resize
                // never drives a device resize — the traffic is one-way,
                // `ChangePresentation` → the window.** Item PS3c: this arm used
                // to reconfigure the surface, rebuild the depth target and the
                // overlay and re-anchor the HUD on every `Resized`, so the echo
                // of our own `SetWindowPos` (PS3b) re-did what the presentation
                // change had just done and recorded a second reconfigure the
                // §3.2.2 check read as "a later resize". `OnDeviceDisplayModeChange`
                // → `UIElementManager::RefreshEvent` belongs to the device
                // RESET, which is `apply_presentation`'s and `adopt_gfx`'s.
                // Item VB2: the echo is of the swap chain's client size; the device is W x H.
                let device = self.gfx.as_ref().map(|g| g.back.client());
                // Item LNXRES2 (off Windows only; a no-op on Windows): a mapped window has a
                // monitor — the Resolution list, if `adopt_gfx` found none.
                self.rebuild_resolution_list_once();
                if size.width == 0 || size.height == 0 {
                    // `SIZE_MINIMIZED` → `Deactivate`: `m_bIsActiveApp` clear, so
                    // `DoFrameSleep` pads each frame to 99 ms (`pipeline.md` §3.10.1,
                    // item FT7). Nothing else touches the device.
                    self.set_active_app(false);
                } else if device == Some((size.width, size.height)) {
                    // The echo of our own presentation change: the device is
                    // already at this size and the ledger already holds it.
                } else if self.gfx.as_mut().is_some_and(|g| {
                    // Item LNXWIN1 (off Windows only; `false` on Windows): the window's
                    // size is not the one the presentation change asked for (LNXWIN2), so
                    // the swap chain is re-made at the client size the window got. The
                    // device stays W x H.
                    crate::play::resolution::swap_chain_follows_window(
                        &g.device,
                        &g.surface,
                        &g.config,
                        &mut g.back,
                        (size.width, size.height),
                    )
                }) {
                } else if !self.resized_report_made {
                    // A size the presentation did not set (the OS: a DPI or
                    // monitor change — the window is not user-resizable). Retail
                    // keeps its device size; so does this client. Said once.
                    self.resized_report_made = true;
                    println!(
                        "window: the OS resized the window to {}x{} — the device stays at {:?} (§3.2.2: a window resize never drives a device resize)",
                        size.width, size.height, device
                    );
                }
                // Item LNXWIN2 (off Windows only; nothing pending on Windows): the size the
                // presentation change asked for is requested again when the compositor's
                // configure landed another; a synchronous answer re-makes the swap chain at
                // it, as a `Resized` would.
                if size.width != 0 && size.height != 0 {
                    if let Some(g) = self.gfx.as_mut() {
                        if let Some(c) = crate::play::resolution::follow_pending(
                            &g.window,
                            &mut g.pending_client,
                            (size.width, size.height),
                        ) {
                            crate::play::resolution::swap_chain_follows_window(
                                &g.device,
                                &g.surface,
                                &g.config,
                                &mut g.back,
                                c,
                            );
                        }
                    }
                }
            }
            WindowEvent::KeyboardInput { event, .. } => {
                // `FireInputEvent` stamps the last input (`ui/framework.md` §3.11.8) — in
                // `key_edge`, on the edges it fires (item LO4: an auto-repeat stamps nothing).
                self.on_key(&event);
                // Item FS2 — `WndProc`'s `WM_SYSKEYDOWN` arm (`render/pipeline.md` §3.10.10
                // (5)(a)): AFTER `ForwardToInputManager`, Enter with Alt held sets the toggle
                // latch (auto-repeats included); the message still goes to `DefWindowProcA`.
                if crate::play::resolution::is_alt_enter_down(&event, self.alt) {
                    self.device.set_toggle_full_screen_latch();
                }
            }
            // `Device::m_bIsActiveApp` (`audio/sound.md` §3.7.1): `PlaySoundOnlyWhenActive`
            // drops every new play while the window is inactive (item SN1).
            WindowEvent::Focused(f) => {
                crate::play::win32::note_focus_event(f);
                self.set_active_app(f)
            }
            WindowEvent::ModifiersChanged(m) => {
                self.shift = m.state().shift_key();
                self.alt = m.state().alt_key();
                self.ctrl = m.state().control_key();
            }
            // Item WG1 — `MouseLeaveEvent` (`framework.md` §3.12.4): the win32 leave sets
            // `m_bMouseHasLeftTheWindow` and clears the over state.
            WindowEvent::CursorLeft { .. } => {
                let n = self.mouse.mouse_leave_event();
                // `SwitchMouseOver`'s `CheckCursor` (item CURSOR1).
                self.check_cursor();
                self.handle_notices(n);
            }
            WindowEvent::CursorMoved { position, .. } => {
                // Item LNXFS1: device coordinates — the identity on Windows and whenever no
                // scale is active; under the scaled full-screen flip the client's scale.
                let (x, y) = crate::play::resolution::client_to_device(
                    self.gfx.as_ref().map(|g| &g.back),
                    position.x,
                    position.y,
                );
                self.cursor = (x as f32, y as f32);
                // `WM_MOUSEMOVE` only stores the point (§3.11.8): `GetInput`'s tail delivers
                // ONE move per frame (`App::get_input_pointer`, item MK1), and in mouse-look
                // mode the frame's delta to the mouse-look handler instead.
            }
            WindowEvent::MouseInput { button, state, .. } => {
                self.last_input_event = self.now();
                // `GenerateMouseButtonEvent` (`framework.md` §3.11.1): button n = offset
                // `n + 0x0C` (`c_dfDIMouse2`: 0–7), through the one input path (item MK1).
                let n: u16 = match button {
                    MouseButton::Left => 0,
                    MouseButton::Right => 1,
                    MouseButton::Middle => 2,
                    MouseButton::Back => 3,
                    MouseButton::Forward => 4,
                    MouseButton::Other(n) => n,
                };
                if n < 8 {
                    self.mouse_button_edge(n, state == ElementState::Pressed);
                }
            }
            WindowEvent::MouseWheel { delta, .. } => {
                self.last_input_event = self.now();
                let dy = match delta {
                    MouseScrollDelta::LineDelta(_, y) => y,
                    MouseScrollDelta::PixelDelta(p) => p.y as f32 / 40.0,
                };
                // `GenerateMouseWheelEvent` (§3.11.1): the Z axis as a synthetic button pair,
                // through the one input path — the key capture, then the live map (item MK1).
                // Shipped data binds it only to `ScrollUp` / `ScrollDown` in map 0xA, which no
                // body consumes (§3.11.6); a binding the player (or 0xC, `panels.md` §6.33.11)
                // makes acts through the same walk.
                if dy != 0.0 {
                    self.mouse_wheel_event(dy > 0.0);
                }
            }
            WindowEvent::RedrawRequested => {
                // §3.10.10 (4): a window drag's `WM_ENTERSIZEMOVE` / `WM_EXITSIZEMOVE` (item PP3).
                if let Some(active) = crate::play::win32::take_size_move() {
                    self.set_active_app(active);
                }
                // Item FS2 — `DoEventLoop`'s Alt+Enter block, after the frame's message drain
                // (§3.10.10 (5)(b)): the preference's own byte written; step 5's
                // `UpdateFromPreferences` in `frame` carries it through `ChangePresentation`.
                if let Some(v) = crate::play::resolution::do_event_loop_full_screen_toggle(
                    &mut self.device,
                    self.gfx.is_some(),
                    &mut self.args.preferences,
                ) {
                    self.log(&format!(
                        "Alt+Enter: Display.FullScreen := {v} (DoEventLoop, §3.10.10 (5))"
                    ));
                }
                self.frame();
                // Item FT7 — W12 `Device::DoFrameSleep`, the frame's last call.
                self.device.do_frame_sleep();
                // Item UP2: a fatal error leaves through the run's shutdown.
                if self.exit_error.is_some() {
                    event_loop.exit();
                }
            }
            _ => {}
        }
        if !is_redraw {
            self.stages.outside("input", entered);
        }
    }

    fn about_to_wait(&mut self, el: &ActiveEventLoop) {
        if self.to_char_select || self.to_disconnected {
            // Item ENT1: the unattended entry has no selection screen to go back to, and
            // `App::frame` has stopped drawing on this flag — so the leg ends here, with the
            // log-off on the wire, instead of sitting on a frozen last picture (the launcher's
            // `--character` log-off, 2026-12-03). The launcher's path is `--enter`.
            self.log(if self.to_char_select {
                "unattended entry: back to character selection has no screen here -- closing"
            } else {
                "unattended entry: disconnected -- closing"
            });
            for out in self.session.logoff() {
                let _ = send(&self.socket, out.to, &out.datagram);
            }
            el.exit();
            return;
        }
        if self.quit {
            // Item FX4: leaving gameplay saves and sends `0xF653` first, then the epilogue's
            // `ExecuteLogOff`; then `LogOffServer`, so ACE reaps the session at once.
            self.quit_from_gameplay();
            for out in self.session.logoff() {
                let _ = send(&self.socket, out.to, &out.datagram);
            }
            el.exit();
            return;
        }
        if let Some(g) = &self.gfx {
            g.window.request_redraw();
        }
    }
}

// -------------------------------------------------------------------------------------

/// Everything between world entry and the first frame: the collision landscape,
/// the physics sim, the block scene and the whole [`App`]. Split out of [`run`]
/// because there are now TWO ways in -- the unattended `--character` entry and
/// `gmCharacterManagementUI`'s ENTER button (`ui/frontend.md` §5.2) -- and both
/// must build the same world the same way.
#[allow(clippy::too_many_arguments)]
/// Everything world entry needs that can still FAIL, built before anything is
/// moved into the [`App`] — so a refusal can be answered with a clean log-off
/// rather than a bare exit. **Item LF4:** nothing here reads the player — the gameplay UI
/// is built in the frame `0xF657` goes out (`ui/frontend.md` §3.6.5.3 item 5); the body is
/// [`App::build_player_body`]'s, at the player's create.
pub struct Prepared {
    pub land: Landscapes,
    pub dats: Dats,
    pub scene: CpuScene,
    pub ui: UiEnv,
    pub tooltip_props: ac_ui::tooltip::TooltipProps,
}

/// §3.8 step 1 (`world/inventory.md`, item IM1): `CSetup::GetHoldingLocation(location_id)` on
/// the parent's Setup — a plain lookup of `dat/setup.md` §3.3's holding-location table with
/// no fallback. [DERIVED — a parent whose Setup does not read holds nothing, and that answer
/// is cached per DID like a read one (item FX6); a parent whose
/// create carried no Setup has no table, so no key resolves; and the table is read once per
/// Setup DID through its own portal read, not the SETUP `DBOCache` (`MeshCache`, the App's —
/// the session's tree runs inside `on_blob`, where that cache is not reachable): a record is
/// immutable, so the answer is the same.]
pub fn holding_policy(
    files: &std::sync::Arc<crate::datfiles::DatFiles>,
) -> ac_inventory::model::HoldingPolicy {
    use ac_world::block::PortalSource;
    let slot = std::sync::Mutex::new(files.slot(crate::datfiles::DatFile::Portal));
    let keys: std::sync::Mutex<HashMap<u32, Vec<u32>>> = Default::default();
    std::sync::Arc::new(move |setup: Option<u32>, location: u32| {
        let Some(setup) = setup else {
            return false;
        };
        let mut keys = keys.lock().unwrap_or_else(|e| e.into_inner());
        let held = keys.entry(setup).or_insert_with(|| {
            let mut portal = slot.lock().unwrap_or_else(|e| e.into_inner());
            portal
                .setup(DataId::new(setup))
                .ok()
                .flatten()
                .map(|s| s.holding_locations.iter().map(|l| l.key).collect())
                .unwrap_or_default()
        });
        held.contains(&location)
    })
}

pub fn prepare_world(args: &Args, ui: Option<UiEnv>) -> Result<Prepared, String> {
    // Item ST5: the App's residency shares `Dats`' one SETUP / GFXOBJ store.
    let land = Landscapes::open_on_shared_store(&args.install)?;
    println!("preparing the world...");
    let mut dats = Dats::open(&args.install)?;
    // `Render::UpdateFromPreferences` → `ImgTex::fLandTextureScale` (WL1).
    dats.update_from_preferences(&args.render_preferences()?);
    // **The world is NOT loaded here** (`ui/frontend.md` §3.2.2, item PS3).
    // Retail's swap frame builds `gmGamePlayUI` over a `SmartBox` that holds no
    // player and no landscape; the square load happens later, inside
    // `CellManager::ChangePosition(pos, blocking = 1)` on the player's own
    // `0xF745 ObjectCreate` (`world/portals.md` §4.4.1) — after the resize
    // frame and the gameplay frames behind it have been presented. That arm is
    // `App::object_create_arm`, run from the player's create (item LF4); until
    // it runs the App draws §3.2.2's black-cleared frame plus the HUD.
    let scene = CpuScene::unloaded(args.render_preferences()?.landscape_draw_distance);

    // The frontend has already opened these (one `UiEnv` per process — the
    // DAT open is `client/docs/03-CANON.md`'s named duplication, and this is
    // not a fourteenth copy of it).
    //
    // Item KEYRT1 — a world entry does NOT re-read the keymap FILE (`ui/prefs.md` §2.4,
    // `types/enums.md` §11.6.2 *When it runs*, A·R521): the frontend's `UiEnv` carries the
    // live map, read once per connection at `DDD_PatchtimeEnd`, edits and all — and the
    // keyboard panel built below (`init_keyboard_page` → `InitOptions`) lists its rows from
    // that map and takes its snapshot there (`ui/panels.md` §6.33.10 bullet, point 2). The
    // `None` arm is the unattended tools' path (`acre --world-shot`, the probes): their
    // login ran with no `UiEnv` to hear the connection's `DDD_PatchtimeEnd`, so that one read
    // lands here, when the `UiEnv` exists.
    let ui = match ui {
        Some(u) => u,
        None => {
            println!("loading the interface...");
            let mut u = UiEnv::open(&args.install)?;
            u.apply_keymap_file(args.keymap_bytes().as_deref());
            u
        }
    };
    // §3.19.1's seven property ids, resolved by spelling off the same master
    // table every other property comes from.
    let tooltip_props = ac_ui::tooltip::TooltipProps::from_master(&ui.mp);
    Ok(Prepared {
        land,
        dats,
        scene,
        ui,
        tooltip_props,
    })
}

#[allow(clippy::too_many_arguments)]
pub fn build_app(
    mut args: Args,
    socket: UdpSocket,
    session: Session,
    process_clock: crate::clock::ProcessClock,
    char_name: String,
    tables: ac_character::Tables,
    spell_table: ac_magic::SpellBook,
    ui: Option<UiEnv>,
    flow: UiFlow,
    device: Device,
    ext: Box<dyn crate::ext::Extensions>,
) -> Result<App, String> {
    // Item EXT1: every entry path builds here — the log names what is attached (`none` = vanilla).
    println!("extensions: {}", ext.name());
    // Item OP3: the command line's render overrides written into the store once, here.
    // The store is `Render::m_RenderPrefs` — the value a Config edit writes and
    // `Render::UpdateFromPreferences` diffs (`render/pipeline.md` §3.10.5.1); an override
    // layered over every read would mask the edit. The ini written at shutdown is the same.
    if let Err(e) = args.fold_render_overrides() {
        println!("render preferences: {e}");
    }
    // **A REFUSAL LOGS OFF.** Every failure below happens with a live session on
    // a server that has already put the character in the world — the interior-cell
    // refusal most often. Returning the error and exiting leaves ACE holding that
    // session for its `DefaultSessionTimeout`, and the NEXT login collides with it
    // and comes back `0xF659` code 0x01 -> DISCONNECTED. Three for three in
    // the console log of 2026-09-08. The refusal is correct; leaving without
    // saying goodbye was the bug.
    let prepared = match prepare_world(&args, ui).and_then(|p| {
        // The socket becomes the frame-loop pump: non-blocking from here on.
        socket
            .set_nonblocking(true)
            .map_err(|e| format!("set_nonblocking: {e}"))?;
        Ok(p)
    }) {
        Ok(p) => p,
        Err(e) => {
            // **Leave the WORLD, then drop the SESSION — in that order.** Retail
            // has no refusal path to copy, so this one is composed of two
            // specced messages rather than invented: `0xF653 LogOffCharacter`
            // (`messages-outbound.md` §3.22.5) is the way out of the world, and
            // `session.md` §3.8's transport LogOff is the way out of the
            // conversation. Dropping the socket with the character still
            // standing in the world is what ACE's log calls a session it is
            // still holding, and it is what made the next login collide.
            let mut session = session;
            let step = session.log_off_character();
            let _ = send_step(&socket, &step);
            for out in session.logoff() {
                let _ = send(&socket, out.to, &out.datagram);
            }
            return Err(e);
        }
    };
    let Prepared {
        land,
        dats,
        scene,
        ui,
        tooltip_props,
    } = prepared;
    // Item IM1: `set_parent`'s holding-location lookup reads the DAT from here on.
    let mut session = session;
    session.set_holding_policy(holding_policy(dats.files()));
    // Item LF4 — no player yet: the viewer is the private cell 0 (`FlyCamera::cell`, "never
    // the world's") until the player's create seeds it (`build_player_body`); nothing draws
    // the world before then (`render/pipeline.md` §3.6 step 2: no player → no viewer).
    let cam = FlyCamera::new(0, Vec3::ZERO);
    // `CellManager::load_pos.objcell_id` is 0 until the create arm's
    // `ChangePosition` stores it (`portals.md` §4.1 step 9) — and `0` is what
    // `tick_atmosphere` reads as "no landscape yet".
    let scene_cell = 0;
    // Read before `args` moves into the struct below.
    let reveal_degrades = args.reveal_degrades;
    // `StartupTurbineChatSystem` runs at login when the account's `useTurbineChat`
    // word is set (`messages-inbound.md` §3.5.1). Read before `session` moves.
    let mut session = session;
    session.trace_turbine = args.trace_chat;
    // Item EF1: the ±effects tally files each entry by the DAT spell's `Beneficial` bit
    // (`types/enums.md` §7.5.1), so the registry holds the spell table from here on.
    session.set_spell_table(&spell_table);
    // Item FT5 — `physics/frame.md` §3.7: the App drives retail's frame, so queue 9 / 4 / 10
    // wait for W1 / W5 / W9i from here on.
    session.drive_by_frame();
    let use_turbine_chat = session
        .character_set()
        .is_some_and(|c| c.use_turbine_chat != 0);
    let mut app = App {
        args,
        ext,
        os_window_hidden: false,
        socket,
        session,
        driver: None,
        process_sweep: ac_physics::time::Sweep::new(process_clock.physics_last_update),
        held_player_physics: Vec::new(),
        cooldown_buckets: HashMap::new(),
        cooldown_beats: HashMap::new(),
        // `u64::MAX`: the first frame runs every `OnVisibilityChanged` body once.
        visibility_rev_seen: u64::MAX,
        land,
        doors: crate::doors::Doors::new(),
        shadows: crate::shadows::Shadows::new(),
        shadow_bodies: Vec::new(),
        shadow_regs: Default::default(),
        door_shadow_regs: Default::default(),
        shadow_regs_gen: 0,
        house_rev_seen: u64::MAX,
        last_game_viewport: None,
        doors_clock: ac_physics::time::Stepper::new(0.0),
        doors_quanta: Vec::new(),
        doors_stepping: false,
        camera_target_at_slot: None,
        motions: crate::motions::Motions::new(),
        bodies: crate::bodies::Bodies::new(),
        objmaint: crate::objmaint::ObjectMaint::new(),
        adopted_positions: Vec::new(),
        owed_static_poses: Vec::new(),
        emitter_residency_due: true,
        object_light_regs: Default::default(),
        object_setup_lights: Default::default(),
        object_lit: Default::default(),
        sweep_counts: Default::default(),
        dats,
        ui,
        tables,
        spell_table,
        char_name,
        flow,
        device,
        to_char_select: false,
        to_disconnected: false,
        end_session_sent: false,
        probe_logoff_at: None,
        probe_logoff_ok: false,
        char_set_in_world: false,
        indoor: false,
        scene_cell,
        world_load_owed: true,
        portal_resize_reported: false,
        resized_report_made: false,
        // `physics/frame.md` §3.4: the process clock the session has fed since
        // its first datagram — never a fresh one at world entry (WL5c).
        t0: process_clock.t0,
        clock: process_clock.timer,
        // `render/sky.md` §3.12 / `lighting.md` §3.10: the atmosphere the
        // process kept — the left world's lit statics, tick clocks and
        // `world_lights`, its sky objects destroyed — or a first world's fresh one.
        atmos: process_clock.atmosphere,
        wall_clock_reads: 0,
        sweep_delta: None,
        player_step: None,
        buf: vec![0u8; ac_net_max()],
        chat_panes: [MAIN_CHAT_WINDOW_ID]
            .into_iter()
            .chain(CHAT_WINDOW_IDS)
            .map(crate::chatscroll::ChatPane::new)
            .collect(),
        chat_funnel: crate::chatscroll::Funnel::default(),
        stance: ServerStance::default(),
        keys: MoveKeys::default(),
        last_keys: None,
        typing: false,
        host_keys: [false; 3],
        markers: crate::markers::Markers::default(),
        host_draw: Default::default(),
        chat_window: MAIN_CHAT_WINDOW_ID,
        draft: String::new(),
        chat: crate::play::chat::ChatState::new(use_turbine_chat),
        chat_log_name: String::new(),
        talk_focus: Default::default(),
        root_activation: Default::default(),
        chat_options: Default::default(),
        spellbar: Default::default(),
        spellbar_name_line: None,
        ghosted_shortcuts: Default::default(),
        weapon_ready_slot: 0,
        char_options: Default::default(),
        config_options: Default::default(),
        kb: Default::default(),
        sound: None,
        sound_setup_stable: Default::default(),
        sound_silent_logged: Default::default(),
        ambient: None,
        ambient_regions: Vec::new(),
        ambient_cell: 0,
        radar_blank: false,
        host_radar_suppressed: false,
        host_powerbar_suppressed: false,
        host_ambient_floor: 0,
        ambient_drawn: None,
        harness_lines: Vec::new(),
        selected: None,
        vivid_target: 0,
        well: Default::default(),
        selection_at: None,
        prev_selected: None,
        components_buy_rates_seeded: false,
        component_seq: Default::default(),
        component_seq_next: 0,
        components_shown: None,
        components_broadcast: true,
        components_highlight_id: 0,
        range_checks: Default::default(),
        trade_env: None,
        trade_partner_blanked: false,
        combat_meter: 0.0,
        nodraw_due: true,
        state_nodraw: Default::default(),
        tracking_target: false,
        tracking_option_seen: None,
        combat_tables: HashMap::new(),
        ammo_object: 0,
        radar_set: Default::default(),
        being_removed: None,
        last_attacked_time: None,
        target_willingly_lost: false,
        vendor: Default::default(),
        salvage: Default::default(),
        slumlord: Default::default(),
        barber: Default::default(),
        book: Default::default(),
        house: Default::default(),
        trade_state: HashMap::new(),
        trade_attempt: None,
        selected_object_in_view: false,
        viewcone_check_object_id: 0,
        sel_field_flash_until: None,
        split: bind::split::SplitStrip::default(),
        text_fields: Default::default(),
        inscription: Default::default(),
        fellow_selected: None,
        fellowship_open_label: None,
        vassal_selected: None,
        title_panel: Default::default(),
        spewbox: Default::default(),
        ground: Default::default(),
        friends_panel: Default::default(),
        squelch_panel_rows: Vec::new(),
        allegiance_dialogs: Default::default(),
        abuse_result_text: None,
        drag: None,
        doll_drag: None,
        doll_light: crate::partlight::ObjLight::default(),
        avatar_light: crate::partlight::ObjLight::default(),
        doll_flash: crate::partlight::DollFlash::default(),
        world_blink: crate::partlight::Blink::default(),
        world_lights: std::collections::HashMap::new(),
        world_lights_dirty: Vec::new(),
        pending_wield: None,
        pending_shortcut: None,
        screenshot_armed: false,
        target_mode: ac_inventory::place::TargetMode::None,
        targeting_object: 0,
        leave_target_mode: false,
        target_press_element: None,
        waiting: Default::default(),
        list_pending: HashMap::new(),
        radar_visible_flag: true,
        journal_ui: Default::default(),
        contracts: Default::default(),
        contracts_ui: Default::default(),
        use_confirm: None,
        held_keys: Default::default(),
        held_buttons: Default::default(),
        mouse_started: HashMap::new(),
        dialog_presses: Default::default(),
        dialog_pressed: None,
        key_started: HashMap::new(),
        key_toggled: Default::default(),
        reapply_pending: false,
        last_contain: None,
        last_use_sent: None,
        last_use_object: None,
        last_use_action: None,
        last_pick_up: None,
        last_drop: None,
        last_refusal: None,
        wields_sent: Vec::new(),
        last_draw: Vec::new(),
        last_indicator: Vec::new(),
        viewport_holes: Vec::new(),
        ui_frame_inputs: None,
        gate_refusals: Vec::new(),
        gate_stalls: 0,
        position_reports: 0,
        link_dead: false,
        last_pump: None,
        worst_pump_gap: 0.0,
        last_tooltip_span: None,
        dialogs: ac_ui::dialog::DialogFactory::default(),
        tooltips: ac_ui::tooltip::Tooltips::new(),
        tooltip_props,
        world_tooltip_id: None,
        entered_dropped: false,
        cell_tooltip_for: None,
        cursor_state_for: None,
        radar_under_mouse: 0,
        logout_context: None,
        gameplay_notices_registered: true,
        allegiance_notices_registered: true,
        gameplay_confirm: None,
        fellow_request_context: 0,
        fellow_request_server_context: 0,
        // §6.25.3: initialised true in the panel constructor.
        examine_newly_selected_item: true,
        cursor_mgr: CursorManager::new(),
        cursor_shown: None,
        cursor_cache: HashMap::new(),
        cursor: (0.0, 0.0),
        mouse: Mouse::new(crate::play::input::startup_mouse_timing()),
        shift: false,
        alt: false,
        ctrl: false,
        placements: HashMap::new(),
        placements_loaded: false,
        module_dirty_at: None,
        placements_loading: false,
        layout_from_file: false,
        fps_display: None,
        module_saves: 0,
        module_save_refusals: 0,
        portal: crate::portalspace::PortalSpace::new(),
        portal_levels: crate::portalspace::AnimLevels::build(),
        portal_rng: PortalRng::new(),
        tunnel: None,
        log_off_request_at: None,
        world_hidden: false,
        override_fov_distance: None,
        portal_started_at: None,
        portal_tunnel_ended_at: None,
        portal_login_complete_at: None,
        portal_first_world_frame_at: None,
        portal_world_shown_at: None,
        portal_scene_up_at: None,
        portal_scroll_lines: 0,
        portal_ticks: 0,
        portal_armed_tick: None,
        portal_continue_tick: None,
        portal_tunnel_tick: None,
        portal_ladder_started_at: None,
        right_press: false,
        select_left_held: false,
        turn_key_l: false,
        turn_key_r: false,
        movement_send_held: false,
        movement_send_due: false,
        in_mouse_look_mode: false,
        mouse_pos_before_mouse_look: (0.0, 0.0),
        set_capture_count: 0,
        // Item FX6 (LO4) — `m_ttLastInputEvent` is the input manager's PROCESS global
        // (`messages-outbound.md` §3.22.5.1): the world takes the stamp the pre-world screens
        // left (the Enter World click), never a per-world 0 against the process clock.
        last_input_event: process_clock.last_input_event,
        pointer_prev: (0, 0),
        examine_req: Default::default(),
        examine_next_update: 0.0,
        map_ui: Default::default(),
        examine_shown: None,
        examine_item_last: None,
        open_container: 0,
        display_inventory: false,
        drag_hover: None,
        doll_drag_over: false,
        cam_set: {
            // §3.13.5 step 4's debug toggle, wired to the same global the
            // retail reveal writes.
            let mut cs = CameraSet::new();
            cs.degrades.set_debug_reveal(reveal_degrades);
            cs
        },
        cam_fade_last: 0.0,
        cam_smooth: ChaseSmoothing::default(),
        stages: crate::frametime::StageClock::default(),
        crossing_line: None,
        all_cells_available: true,
        prefetch_poll_at: 0.0,
        loadpoint_due: false,
        frame_timing: None,
        debug_camera_row: String::new(),
        pose_gen: 0,
        sweeps: 0,
        smartbox_pick: Default::default(),
        pose_walked: None,
        viewer_sought: cam.position(),
        viewer_cell: None,
        land_view: None,
        cam,
        view_proj: Mat4::IDENTITY,
        view_snapshot: None,
        link: bind::indicator::LinkClock::new(0.0),
        link_check_next: 0.0,
        last_sent_at: 0.0,
        last_heard_at: 0.0,
        link_dead_said: false,
        key_repeat: ac_ui::repeat::ActionRepeat::new(),
        key_repeat_timing: crate::play::chat::system_repeat_timing(),
        link_stats: LinkStats::default(),
        link_text: LinkStatusClock::default(),
        vitae_watch: VitaeWatch::default(),
        effects_selected: [None, None],
        effects_need_rebuild: [true, true],
        radar_next_use: None,
        radar_infos: None,
        radar_blips: Vec::new(),
        load_sent: 0.0,
        item_notices: Default::default(),
        ui_events: 0,
        ui_notices: 0,
        item_events: 0,
        item_cells_key: None,
        item_notice_rev: 0,
        hud_notice_key: None,
        indicators_inputs_for: None,
        link_state: 0,
        portal_storm_level: 0.0,
        portal_storm_warning_time: None,
        minigame_lamp: false,
        use_clock: ac_inventory::place::UseClock::new(),
        dialog_list_cache: HashMap::new(),
        tooltip_list_cache: None,
        talk_focus_list_cache: None,
        ui_list_gen: 0,
        sky_key_armed: false,
        sky_awaiting_teleport: false,
        components_key: None,
        chat_paper_keys: HashMap::new(),
        text_paper_keys: HashMap::new(),
        item_icons: HashMap::new(),
        burden_load: None,
        effects_next_duration: [None, None],
        effects_rows: [Vec::new(), Vec::new()],
        stat_selected: [None, None],
        raises_sent: Vec::new(),
        spellbook_selected: None,
        spellbook_list: Vec::new(),
        spellbook_highlight: None,
        spellbook_delete_contexts: Vec::new(),
        train_contexts: Vec::new(),
        indicator_states: HashMap::new(),
        indicators_entered_for: None,
        scrolled_texts_synced_rev: None,
        truncation_authors: None,
        social_subscribed: false,
        allegiance_awaiting_update: false,
        quit: false,
        quit_on_logout: false,
        logging_off: false,
        slots_shown: false,
        scene,
        dyn_entries: Vec::new(),
        dyn_entry_at: Default::default(),
        dyn_gids: Vec::new(),
        dyn_indoor: None,
        dyn_object_of: Default::default(),
        effects: crate::particles::EffectsWorld::new(),
        particle_objects: Default::default(),
        parked_emitters: Default::default(),
        dyn_records: Default::default(),
        particle_phys_time: 0.0,
        particle_gid_next: 0,
        static_effect_keys: Default::default(),
        static_owner_of: Default::default(),
        sky_fx: Default::default(),
        static_key_next: 0,
        static_events: Vec::new(),
        static_keys_by_block: Default::default(),
        static_keys_by_cell: Default::default(),
        default_script_cache: Default::default(),
        init_defaults: Default::default(),
        appearance_pushed: Default::default(),
        hook_lighting: Default::default(),
        static_anims: Vec::new(),
        static_listed: Default::default(),
        default_anim_cache: Default::default(),
        dyn_group_of: Default::default(),
        player_setup: None,
        dyn_holds: Default::default(),
        em2_frames: 0,
        em3_last: None,
        em3_seen: Default::default(),
        em3_groups: Default::default(),
        pack_slots_seen: None,
        dyn_door_posed: Default::default(),
        door_filing_printed: Default::default(),
        door_census_printed: Default::default(),
        dyn_player: None,
        dyn_uploaded: Default::default(),
        dyn_player_children: Vec::new(),
        dyn_player_posed: None,
        dyn_player_frame: None,
        dyn_player_registration: Default::default(),
        player_pose: None,
        player_pose_refused: None,
        pick_set: Vec::new(),
        selection_spheres: HashMap::new(),
        dyn_dirty: true,
        dyn_seen: None,
        dyn_reg_memo: Default::default(),
        gfx: None,
        doll: None,
        avatar: None,
        fatal: None,
        exit_error: None,
        probe_start: None,
        probe_forward_frames: 0,
        #[cfg(feature = "probes")]
        seam: SeamLeg::default(),
        #[cfg(feature = "probes")]
        door: DoorLeg::default(),
        #[cfg(feature = "probes")]
        threshold: Default::default(),
        #[cfg(feature = "probes")]
        unequip: UnequipLeg::default(),
        #[cfg(feature = "probes")]
        d1: D1Leg::default(),
        #[cfg(feature = "probes")]
        d3: D3Leg::default(),
        obj_desc_traces: Vec::new(),
        frames_drawn: 0,
        server_control: false,
        frame_clock: Default::default(),
        frame_ms: None,
        particle_scratch: Default::default(),
        hud_list_cache: None,
        pref_shadows: Default::default(),
        gamma_ramp: None,
        gamma_next: None,
        gamma_pass: None,
        resolution_confirm: None,
        debug_quads: Default::default(),
        ui_costs: Default::default(),
        ui_cost_frames: Vec::new(),
        viewer_state: None,
    };
    app.check_camera_ids();
    // `ui/chat.md` §3.1.1: the funnel's censor reads the taboo table the HUD read.
    app.chat_funnel.taboo = app.ui.taboo.take();
    // `ChatInterface::PostInit` (`ui/chat.md` §4): the colour table and the chat font
    // on every window's log, from the two `UI.ChatFont*` preferences.
    let face = app.args.preferences.u32("UI.ChatFontFace").unwrap_or(2);
    let size = app.args.preferences.u32("UI.ChatFontSize").unwrap_or(1);
    app.ui.chat_post_init(face, size);
    for i in 0..app.chat_panes.len() {
        let wid = app.chat_panes[i].window_id;
        let tags = app.ui.chat_tag_font_colors(wid);
        app.chat_panes[i].do_font_reset(tags);
        app.chat_log_write(i);
    }
    // `InitTalkFocusMenu` (§5.4) and `gmChatOptionsUI::InitOptions` (§5.5): the popup
    // and the page's rows, built once over the tree.
    app.init_talk_focus_menu();
    app.init_chat_options_page();
    // `gmCharacterSettingsUI::InitOptions` (`panels.md` §6.10.2, item CO1).
    app.init_character_options_page();
    // `SoundManager::Init` (`audio/sound.md` §3.1, from `Client::InitUI`) and the Config
    // tab's Sound section (`ui/widgets.md` §4.10.1) — item SN1.
    app.init_sound();
    // `CameraManager::SetCameraSet` (`render/camera.md` §3.9): the stored camera preferences
    // at the camera set's creation — item OP1.
    app.camera_prefs_install();
    app.init_config_options_page();
    app.init_keyboard_page();
    // `gmAllegianceUI::PostInit` (`ui/chat.md` §5.4.1, `messages-outbound.md` §3.14):
    // the panel asks for its profile as it is built — `m_bAwaitingUpdate` set and
    // `0x001F {1}` sent. The gameplay screen is constructed at world entry
    // (`Frontend::enter_world` / the direct path's `enter`), so the session is live.
    app.allegiance_request_update();
    // `gmFellowshipUI::PostInit` → `Update` (`panels.md` §6.5.1 item 4; item DD1 stage 2).
    app.fellowship_panel_write();
    // `dat/spell.md` §3.9 (item AG2): the focus table and the ACCOUNT name the formula keys on.
    let focus = app.ui.school_focus_wcid;
    let account = app.args.account.clone();
    app.session.set_spell_formula_context(focus, &account);
    // The backpack's `PostInit` (`SetLoadLevel(0)`); the three load subscribers'
    // `PlayerDescReceived` is the `0x0013`'s (`framework.md` §3.18.4, item LF4).
    app.backpack_set_load_level(0.0);
    // `gmCombatUI::PostInit` (`panels.md` §6.11, §6.11.3.1, item CM2).
    app.combat_panel_post_init();
    // `gmFellowshipUI::PostInit`'s four option rows (`panels.md` §6.5.3, item FW1) and
    // `gmAllegianceUI::PostInit`'s Ignore box (§6.5, A·R480, item UIRES1).
    app.option_rows_post_init();
    // `gmMapUI::PostInit` (`ui/map.md` §2, §4; item MP1): the marker box and the 53 pins.
    app.map_post_init();
    // `panels.md` §5.4.3 / §6.7 (item TR1): the env window's band starts hidden.
    app.trade_env = crate::play::trade::env_region(&mut app.ui.gameplay, &app.ui.input);
    // Every dialog writes its texts into its tree (item DD1).
    app.dialogs.text_entry = app.ui.text_props().map(|t| t.entry);
    app.trade_button_init();
    // `gmSecureTradeUI::PostInit` ends with `Reset` (§6.7.3 item 4): the texts at build.
    app.trade_texts_write();
    // `panels.md` §6.11.5 item 3 (item CB2): `UIElement_GroupBox::PostInit` — the height
    // group's `default_button` (Medium) selected, wearing the arrows.
    app.combat_group_post_init();
    // Item FT8: the dialogs' and tooltips' trees join the one table at their builds.
    app.dialogs.global_table = Some(app.ui.global_table.clone());
    app.tooltips.global_table = Some(app.ui.global_table.clone());
    // Item FT1: the panels' `PostInit` / constructors' `RegisterForGlobalMessage(3)`.
    app.register_global_listeners_for_life();
    // Item EXT1 seam 4: the gameplay tree exists — the host may build under it.
    app.ext_ui_built();
    Ok(app)
}

/// The pre-world path: open the DATs, start the login handshake, and hand the
/// whole thing to [`Frontend`], which boots `UIFlow` into `gmDataPatchUI`
/// (`ui/frontend.md` §3.3) and runs the mode machine from there.
///
/// The login itself is NOT blocked on here: `gmDataPatchUI` is the screen that
/// is up while a retail client connects, and §3.4's edge out of it waits for
/// the character set. So the window opens first and the handshake runs under
/// it, which is the retail order.
/// `--character` skips the SCREENS, not the graph. The unattended entry walks
/// `ui/frontend.md` §3.4's real edges — boot into DATAPATCH, out to INTRO, on to
/// CHARACTERMANAGEMENT, then `RecvNotice_BeginEnterWorld` to GAMEPLAY — so the
/// flow an [`App`] built that way holds is in the state the machine says it is,
/// and the way back out of the world works identically from either entry.
/// The `Device` an unattended run reaches the world with (`ui/frontend.md`
/// §3.2.1): `gmClient::Init` forced 800x600, and `gmGamePlayUI`'s constructor
/// released it -- so the window this path creates is the play resolution, by the
/// same two calls the interactive path makes, not by reading `--size` directly.
pub fn unattended_device(prefs: &DisplayPreferences) -> Device {
    let mut device = Device::new();
    device.gm_client_init(prefs);
    device.gameplay_ui_ctor(prefs, None);
    device
}

pub fn unattended_flow() -> UiFlow {
    let mut flow = UiFlow::new();
    flow.commit_on_tick();
    for m in [mode::INTRO, mode::CHARACTERMANAGEMENT, mode::GAMEPLAY] {
        flow.queue_ui_mode(m);
        flow.commit_on_tick();
    }
    debug_assert_eq!(flow.cur_mode(), mode::GAMEPLAY);
    flow
}

/// **Item OA1** — an [`App`] with no server behind it: the measurement seat for a throwaway
/// (`examples/*.rs`, run once, printed, deleted) that drives one arm — a key, a press, a drop, a
/// quality notice — and reads the selection, the lists and the sends. Not a gate and not a test.
///
/// `session` is one already in the world, filled offline (a replayed login capture). Its receiver
/// slots are repointed at `127.0.0.1` (ports kept; each slot's `m_Addr` too, so a datagram the
/// throwaway sends the seat from loopback binds to the slot its `recID_` names, as live — item XT1)
/// and the socket is bound there, so every send lands on this machine — a throwaway binds those
/// ports to read them. No window (`gfx` stays `None`,
/// as it is before the first frame live); the flow and the device are the unattended run's
/// ([`unattended_flow`] / [`unattended_device`]). The
/// rest is [`build_app`] unchanged — nothing the player sees goes through here.
#[doc(hidden)]
pub fn build_offline_app(
    args: Args,
    mut session: Session,
    char_name: String,
) -> Result<App, String> {
    session.repoint_to_loopback();
    let socket = UdpSocket::bind(("127.0.0.1", 0)).map_err(|e| format!("bind loopback: {e}"))?;
    let tables = sheet_tables(&args.install)?;
    let spell_table = spell_book(&args.install)?;
    let prefs = args.display_preferences();
    let mut app = build_app(
        args,
        socket,
        session,
        crate::clock::ProcessClock::new(),
        char_name,
        tables,
        spell_table,
        None,
        unattended_flow(),
        unattended_device(&prefs),
        crate::ext::no_extensions(),
    )?;
    // Item LF4: this seat's session consumed its login `0x0013` before the App existed, so
    // the notice is delivered here — the seat only; a live entry hears it on arrival.
    if app.session.player_description().is_some() {
        app.radar_init();
        app.vitals_update();
        app.stat_panels_update();
        app.player_desc_received();
    }
    Ok(app)
}

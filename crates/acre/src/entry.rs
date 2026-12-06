//! Item EXT1b (ADR 0005 D9) — the client's boot and run as a library entry, [`main_with`]: the
//! command line, the install folder, the DAT tables, the user files and `acre.ini`, the network
//! boot, then the front end or the direct entry — exactly what `bin/acre.rs` did, moved here so a
//! second binary (the acre-plus host) runs the same client with its own extensions and copies
//! nothing. `bin/acre.rs` is now one call. acre-plus ADR 0002 names this entry.
//!
//! acre — the first assembled, playable client (roadmap C13.1).
//!
//! Nothing here is new protocol, new physics, or new rendering: this bin is an
//! event loop + input mapping + a shared-state pump over the already-gated
//! crates. It marries block-view's winit/wgpu window (C3.3) to acre's live
//! session (M2–M12): the session is pumped every frame on the render thread,
//! inbound updates land in the session's own models, and what is drawn is
//! always the server's current truth — the same "reflect, never presume"
//! discipline every milestone held, now at 60 Hz.
//!
//! ```text
//! acre -h HOST[:PORT] [-p PORT] -a ACCOUNT [-v PASSWORD]   # retail's switches, `ui/prefs.md` §2.3
//!           [--character NAME | --enter NAME] [--install DIR] [--size WxH] [--timeout-ms N]
//!           [--place WID:X,Y,WxH] [--debug-line | --debug-line=minimal] [--capture]
//!           [--trace-steps]
//!           [--log | --no-console-log | --console-log DIR]
//! acre --world-shot DIR --world-shot-at LOC [--world-shot-eye LOC]
//!           [--world-shot-viewport X,Y,W,H] [--world-shot-clock SECONDS]
//!           [--world-shot-prefs "Key=v;..."] [--size WxH] [--debug-line]
//!           [--world-shot-markers "L 0xCELL x y z 0xCELL x y z R G B A W [ARROW_M];P ..."]
//!                                   # offline: no login (a screenshot sidecar's line)
//! acre --version                    # `acre <semver> (<sha>[+dirty])`, exit 0 (item PUB3)
//! ```
//!
//! `--debug-line` draws `/loc`, the camera + plan and timing + motion over the
//! HUD (item V, `crate::debugline`); `--debug-line=minimal` draws only the frame-rate
//! figures (`N fps N ms worst N ms`, the same large text) and builds nothing else (item DL1,
//! 2026-10-05). Numpad * writes the player's screenshot,
//! `acre-ScreenShot%05d.png` in the user folder (ADR 0005 D6); `--capture` makes the
//! same key ALSO write the debug capture — `<user folder>\acre-debug\acre-<ms>.png` and
//! its `.txt` sidecar (the `world-shot:` replay line, the dynamics, the render
//! preferences) — with `--debug-line`'s lines in that picture when it is on. A live launch also tees its whole console to
//! `<user folder>\acre-debug\acre-<build>-<stamp>.log` (item CL1,
//! `crate::play::consolelog`; item LOGQ1: the ONE debug folder, under the user folder
//! `ui/prefs.md` §2.2 resolves — normally `Documents\Asheron's Call\acre-debug\` — whatever
//! folder acre is started from): `--no-console-log` turns it off, `--console-log DIR` turns
//! it on for any run shape, into `DIR`; the DIST build (`tools/build-release.sh`) writes no
//! log unless `--log` is passed.
//! `--trace-steps` also prints the player's free quantum (`player step OK by nothing`,
//! QM2's every-quantum instrument); refusals and slides print without it (item PH1).
//!
//! In world:
//!   W/S/A/D    move forward/back, turn left/right (ac-physics raw states —
//!              every edge is a MoveToState, §3.9 sends the positions)
//!   Q/E        sidestep
//!   Shift      walk (the run hold key released)
//!   Space      jump (hold to charge, release to take off)
//!   left click select the nearest object under the cursor
//!   U / X      Use (0x0036) / Examine (0x00C8) the selection
//!   `          toggle melee combat mode; F attacks the selection
//!   Tab        ToggleChatEntry -- the MAIN chat window's input (panels.md 5.4.6)
//!   Enter      EnterChatMode: opens the MAIN chat window's input; Enter again
//!              sends 0x0015 Talk (the entry's own AcceptInput), Esc cancels.
//!              A click into a floaty chat window's field makes THAT window
//!              the sink instead -- the floaties have no key of their own.
//!   panels (default.keymap): F1 help, F2 camera alt-mode, F3 social/allegiance,
//!              F4 social/fellowship, F5 spellbook, F6 spell components,
//!              F8 attributes, F9 skills, F10 world, F11 options, F12 inventory
//!              — each a Toggle*Panel action reaching whatever element the DAT
//!              registered for it (framework.md §3.16: the 0x57/0x58 rows), the
//!              docked region showing ONE panel at a time (panels.md §5.4.3);
//!              click a tab to switch pages
//!   Esc        the §3.16.5 ladder: abort a charged jump / defocus / clear the
//!              selection / else toggle the in-game options panel (Esc again
//!              closes it); Shift+Esc = LOGOUT (EndCharacterSession)
//!   Alt+1..4   toggle floating chat windows 1-4 (ToggleFloatingChatWindow1-4)
//!   mouse      the framework.md §3.11-§3.15 pipeline: click a window to raise it,
//!              drag a title bar to move it (Shift snaps to 10 px), drag a border
//!              to resize within its authored min/max, X closes, the toolbar and
//!              indicator buttons fire their UICore_Button_click_action ids
//!              through the same toggle path; a toolbar button is lit IFF its
//!              panel is the shown one (§5.4.4); the status toolbar's icons are
//!              the §6.12 indicator states (burden / effects / link / vitae),
//!              its logout button ends the session
//!   middle     held = mouselook (camera.md §3.8.1, §3.10); numpad zooms
//!
//! Scope guard honored: movement is `MoveDriver` (C4.3), the world model is the
//! session's (C6.1/M5), drawing is `ac-render` (C12.14) over `ac-world` blocks,
//! panels are `ac-ui` trees bound through `crate::panels` (C12.x), and every
//! input routes an EXISTING sender. The one composition-only piece is the HUD
//! overlay blit (a textured quad), which no crate owned.

// Item SHARE1: a release build opens no console window (retail has none); a debug build keeps
// it. Every line the client prints still reaches the CL1 console log (`play::consolelog`).

use crate::play::app::{
    build_app, sheet_tables, spell_book, unattended_device, unattended_flow, Args,
};
use crate::play::capture::{offline_world_shot, FrameTimingRun};
use crate::play::consolelog::{self, ConsoleLogArg};
use crate::play::frontend::run_frontend;
use crate::play::net::{enter_until, logoff_pairs, send, EnterUntil};
#[cfg(feature = "probes")]
use crate::play::probes::indoor::run_probe_indoor;
#[cfg(feature = "probes")]
use crate::play::probes::packorder::run_probe_packorder;
#[cfg(feature = "probes")]
use crate::play::probes::ui::{ProbeSelection, PROBE_ROW_BUDGET_SECS};
use ac_ui::draw::Rect;
use std::net::{SocketAddr, ToSocketAddrs};
use std::path::PathBuf;

const DEFAULT_TIMEOUT_MS: u64 = 20000;

fn parse_args() -> Result<Args, String> {
    let mut a = Args {
        server: String::new(),
        account: String::new(),
        password: String::new(),
        character: None,
        enter: None,
        install: PathBuf::new(),
        install_source: crate::install::InstallSource::Switch, // both set by the resolve below
        draw_distance: None,
        landscape_texture_detail: None,
        environment_texture_detail: None,
        texture_filtering: None,
        automatic_degrades: None,
        graphics_performance: None,
        degrade_distance: None,
        reveal_degrades: false,
        prefs: None,
        preferences: Default::default(),
        user_files: None,
        size_from_cli: false,
        full_screen_from_cli: false,
        width: 1280,
        height: 720,
        timeout_ms: DEFAULT_TIMEOUT_MS,
        #[cfg(feature = "probes")]
        probe: false,
        hud_shot: None,
        world_shot: None,
        world_shot_orbit: None,
        #[cfg(feature = "probes")]
        probe_seam: None,
        #[cfg(feature = "probes")]
        probe_door: false,
        #[cfg(feature = "probes")]
        probe_unequip: false, // --probe-unequip
        #[cfg(feature = "probes")]
        probe_d1: None, // --probe-d1 SECS
        chat_lines: Vec::new(), // --chat-line TEXT
        #[cfg(feature = "probes")]
        probe_d1_at: None, // --probe-d1-at LOC
        #[cfg(feature = "probes")]
        probe_d3: None, // --probe-d3 1
        #[cfg(feature = "probes")]
        probe_d3_at: None, // --probe-d3-at LOC
        #[cfg(feature = "probes")]
        probe_door_stay: false, // --probe-door-stay
        #[cfg(feature = "probes")]
        probe_door_control: false, // --probe-door-control
        #[cfg(feature = "probes")]
        probe_door_shots: None,
        #[cfg(feature = "probes")]
        probe_threshold: None,
        #[cfg(feature = "probes")]
        probe_ui: None,
        #[cfg(feature = "probes")]
        probe_rows: None,
        #[cfg(feature = "probes")]
        probe_watchdog: PROBE_ROW_BUDGET_SECS,
        frame_timing: None,
        place: None,
        #[cfg(feature = "probes")]
        probe_indoor: false,
        #[cfg(feature = "probes")]
        probe_packorder: false,
        #[cfg(feature = "probes")]
        probe_frontend: None,
        full_screen: false,
        trace_wire: false,
        trace_chat: false,
        no_audio_device: false,
        #[cfg(feature = "probes")]
        probe_logoff: false,
        #[cfg(feature = "probes")]
        probe_portal: false,
        debug_line: false,
        debug_line_minimal: false,
        capture: false,
        trace_steps: false,
        world_shot_at: None,
        world_shot_eye: None,
        world_shot_markers: None,
        world_shot_viewport: None,
        world_shot_clock: None,
        console_log: Default::default(),
        log: false,
        launch: Default::default(),
    };
    // Item INSTDIR1: only `--install`'s value here; the exe's folder and `$AC_INSTALL` are
    // `crate::install::resolve_here`'s, after the switches.
    let mut install: Option<PathBuf> = None;
    // `ui/prefs.md` §2.3: the line cut by retail's own tokenizer (an unclosed quote returns 1
    // at once, silently), walked by retail's parser; retail's sixteen switches write
    // `Launch`, this client's own (long names) write `Args`.
    let Some(tokens) = crate::cmdline::process_tokens() else {
        std::process::exit(1);
    };
    let mut launch = crate::cmdline::Launch::default();
    let outcome = crate::cmdline::parse(&tokens, |s, val| {
        if launch.eval(s, val)? {
            return Ok(());
        }
        acre_switch(&mut a, &mut install, s.long, val)
    });
    if let Some(e) = outcome.error {
        refuse(&e);
    }
    a.prefs = launch.prefs.clone().map(Into::into);
    // `--probe-rows list` is a question about this binary, not about the world:
    // answer it before demanding an install or a login, so looking a row key up
    // costs nothing.
    #[cfg(feature = "probes")]
    if a.probe_rows.as_deref().map(str::trim) == Some("list") {
        ProbeSelection::resolve(Some("list"))?;
    }
    // §3.2.1's hard floor is under the PREFERENCE: `LoadDisplayPreferences`
    // returns false below 800x600 and every caller aborts, so a client that
    // accepts one is accepting a state retail will not boot in.
    if !a.display_preferences().above_floor() {
        return Err(format!(
            "--size {}x{} is below the 800x600 floor `ui/frontend.md` §3.2.1 puts under the \
             display preference itself -- retail's LoadDisplayPreferences returns false and \
             every caller aborts",
            a.width, a.height
        ));
    }
    // The render preferences are validated here (a value off a registered
    // list is refused before a login is spent on it).
    a.render_preferences()?;
    // Item INSTDIR1 (`crate::install`): `--install`, else the folder this exe sits in when it
    // holds the DATs (the drop-in copy), else `$AC_INSTALL`, else the refusal naming all three.
    // The pick is the first line after the switches, and the console log's header carries
    // it again, so a wrong folder is visible in the log.
    let pick = crate::install::resolve_here(install)?;
    println!("{}", pick.line());
    a.install = pick.dir;
    a.install_source = pick.source;
    // Item V's offline replay logs in to nothing, so it needs no account.
    // [DERIVED — acre-only: `--world-shot-at` is a mode retail lacks; it returns before
    // §2.3.6's done-check, which exists to refuse a LOGIN with no account or host.]
    if a.world_shot_at.is_some() {
        if a.world_shot.is_none() {
            return Err("--world-shot-at needs --world-shot DIR".into());
        }
        return Ok(a);
    }
    // §2.3.6: the done-check, in its order — then the launcher line's values into the session.
    if let Err(e) = crate::cmdline::done_check(&launch.account, &launch.host) {
        refuse(&e);
    }
    let (host, port) = crate::cmdline::server_address(&launch.host, launch.port);
    a.server = format!("{host}:{port}");
    a.account = launch.account.clone();
    a.password = launch.password.clone();
    // The length, never the value; no password is retail's auth type 1 (or the GLS ticket).
    if a.password.is_empty() {
        println!(
            "password: none ({})",
            if launch.gls_ticket.is_empty() {
                "auth type 1, Account"
            } else {
                "the GLS ticket"
            }
        );
    } else {
        println!("password: -v ({} chars)", a.password.chars().count());
    }
    a.launch = launch;
    Ok(a)
}

/// An acre switch's value into `Args` — the evaluator for [`crate::cmdline::ACRE`]'s names.
fn acre_switch(
    a: &mut Args,
    install: &mut Option<PathBuf>,
    flag: &str,
    val: &str,
) -> Result<(), String> {
    match flag {
        "debug-line" => a.debug_line = true,
        // Item DL1 (2026-10-05): the figures row alone.
        "debug-line=minimal" => {
            a.debug_line = true;
            a.debug_line_minimal = true;
        }
        // Item SD2 (ADR 0005 D6): the debug capture rides the screenshot key.
        "capture" => a.capture = true,
        // Item CI1 (tooling, BACKLOG #911): the presentation ledger is kept only when
        // asked (`present_log::enable`); the probes that score it turn it on themselves.
        "debug-log" => crate::present_log::enable(),
        "trace-steps" => a.trace_steps = true,
        // CL1 (rig tooling): the per-launch console log — on by default for
        // a live launch, into the user folder's `acre-debug`; `Args::console_log_dir`.
        "no-console-log" => a.console_log = ConsoleLogArg::Off,
        "console-log" => a.console_log = ConsoleLogArg::Dir(val.to_string().into()),
        // LOGQ1: the dist build's opt-in; a no-op where the log is on by default.
        "log" => a.log = true,
        // Item PUB3: the version line and nothing else — no window, no connection, exit 0.
        "version" => {
            println!("{}", crate::debugline::VERSION);
            std::process::exit(0);
        }
        "world-shot-at" => a.world_shot_at = Some(val.to_string()),
        "world-shot-eye" => a.world_shot_eye = Some(val.to_string()),
        "world-shot-markers" => a.world_shot_markers = Some(val.to_string()),
        // Item SD2 (BACKLOG #456): a sidecar's render preferences, into the store the
        // offline replay's `render_preferences` reads (it reads no user file).
        "world-shot-prefs" => a.preferences.load_render_line(val),
        "world-shot-clock" => {
            let v = val.to_string();
            a.world_shot_clock = Some(
                v.parse()
                    .map_err(|_| format!("--world-shot-clock: want seconds, got {v:?}"))?,
            );
        }
        "world-shot-viewport" => {
            let v = val.to_string();
            a.world_shot_viewport = Some(
                crate::debugline::parse_viewport(&v)
                    .ok_or(format!("--world-shot-viewport: want X,Y,W,H, got {v:?}"))?,
            );
        }
        "character" => a.character = Some(val.to_string()),
        "enter" => a.enter = Some(val.to_string()),
        "install" => *install = Some(val.to_string().into()),
        "timeout-ms" => a.timeout_ms = val.to_string().parse().map_err(|e| format!("{e}"))?,
        #[cfg(feature = "probes")]
        "probe" => a.probe = true,
        #[cfg(feature = "probes")]
        "probe-indoor" => a.probe_indoor = true,
        #[cfg(feature = "probes")]
        "probe-packorder" => a.probe_packorder = true,
        #[cfg(feature = "probes")]
        "probe-frontend" => a.probe_frontend = Some(val.to_string().into()),
        "fullscreen" => {
            a.full_screen = true;
            a.full_screen_from_cli = true;
        }
        "trace-wire" => a.trace_wire = true,
        "trace-chat" => a.trace_chat = true,
        "no-audio-device" => a.no_audio_device = true,
        #[cfg(feature = "probes")]
        "probe-logoff" => a.probe_logoff = true,
        #[cfg(feature = "probes")]
        "probe-portal" => {
            a.probe_portal = true;
            // Item CI1: this probe scores the presentation ledger.
            crate::present_log::enable();
        }
        "hud-shot" => a.hud_shot = Some(val.to_string().into()),
        "world-shot" => a.world_shot = Some(val.to_string().into()),
        "world-shot-orbit" => {
            a.world_shot_orbit = Some(
                val.to_string()
                    .parse()
                    .map_err(|e| format!("--{flag}: {e}"))?,
            )
        }
        #[cfg(feature = "probes")]
        "probe-seam" => a.probe_seam = Some(val.to_string().into()),
        #[cfg(feature = "probes")]
        "probe-door" => a.probe_door = true,
        #[cfg(feature = "probes")]
        "probe-unequip" => a.probe_unequip = true,
        #[cfg(feature = "probes")]
        "probe-d1" => a.probe_d1 = Some(val.to_string().parse().map_err(|_| "--probe-d1 SECS")?),
        #[cfg(feature = "probes")]
        "probe-d1-at" => a.probe_d1_at = Some(val.to_string()),
        "chat-line" => a.chat_lines.push(val.to_string()),
        #[cfg(feature = "probes")]
        "probe-d3" => a.probe_d3 = Some(val.to_string().parse().map_err(|_| "--probe-d3 1")?),
        #[cfg(feature = "probes")]
        "probe-d3-at" => a.probe_d3_at = Some(val.to_string()),
        #[cfg(feature = "probes")]
        "probe-door-stay" => {
            a.probe_door = true;
            a.probe_door_stay = true;
        }
        #[cfg(feature = "probes")]
        "probe-door-control" => {
            a.probe_door = true;
            a.probe_door_control = true;
        }
        #[cfg(feature = "probes")]
        "probe-door-shots" => a.probe_door_shots = Some(val.to_string().into()),
        #[cfg(feature = "probes")]
        "probe-threshold" => a.probe_threshold = Some(val.to_string().into()),
        #[cfg(feature = "probes")]
        "probe-ui" => a.probe_ui = Some(val.to_string().into()),
        #[cfg(feature = "probes")]
        "probe-rows" => a.probe_rows = Some(val.to_string()),
        #[cfg(feature = "probes")]
        "probe-watchdog" => {
            a.probe_watchdog = val
                .to_string()
                .parse()
                .map_err(|_| "--probe-watchdog SECS")?
        }
        "frame-timing" => {
            a.frame_timing = Some(val.to_string().parse().map_err(|_| "--frame-timing SECS")?)
        }
        "place" => {
            let v = val.to_string();
            let bad = || format!("--place: want WID:X,Y,WxH, got {v:?}");
            let (id, rest) = v.split_once(':').ok_or_else(bad)?;
            let (x, rest) = rest.split_once(',').ok_or_else(bad)?;
            let (y, size) = rest.split_once(',').ok_or_else(bad)?;
            let (w, h) = size.split_once('x').ok_or_else(bad)?;
            let n = |t: &str| t.trim().parse::<i32>().map_err(|_| bad());
            a.place = Some((
                id.trim().parse::<u32>().map_err(|_| bad())?,
                Rect {
                    x: n(x)?,
                    y: n(y)?,
                    w: n(w)?,
                    h: n(h)?,
                },
            ));
        }
        "reveal-degrades" => a.reveal_degrades = true,
        // `Render.LandscapeDrawDistance` (`world/cells.md` §3.8, `ui/prefs.md`):
        // the radius in landblocks, one of {3, 5, 8, 11, 15, 25}. The old
        // name stays an alias — the numpad-`*` sidecars write it.
        "landscape-draw-distance" | "draw-distance" => {
            let v = val.to_string();
            a.draw_distance = Some(
                v.trim()
                    .parse()
                    .map_err(|e| format!("--draw-distance: {e}"))?,
            );
        }
        "landscape-texture-detail" => {
            let v = val.to_string();
            a.landscape_texture_detail = Some(
                v.trim()
                    .parse()
                    .map_err(|e| format!("--landscape-texture-detail: {e}"))?,
            );
        }
        "environment-texture-detail" => {
            let v = val.to_string();
            a.environment_texture_detail = Some(
                v.trim()
                    .parse()
                    .map_err(|e| format!("--environment-texture-detail: {e}"))?,
            );
        }
        "texture-filtering" => {
            let v = val.to_string();
            a.texture_filtering = Some(
                v.trim()
                    .parse()
                    .map_err(|e| format!("--texture-filtering: {e}"))?,
            );
        }
        // `Render.AutomaticDegrades` / `GraphicsPerformance` /
        // `DegradeDistance` (`ui/prefs.md`, `world/envcell.md` §3.13.2.2).
        "automatic-degrades" => {
            let v = val.to_string();
            a.automatic_degrades = Some(
                v.trim()
                    .parse()
                    .map_err(|e| format!("--automatic-degrades: {e}"))?,
            );
        }
        "graphics-performance" => {
            let v = val.to_string();
            a.graphics_performance = Some(
                v.trim()
                    .parse()
                    .map_err(|e| format!("--graphics-performance: {e}"))?,
            );
        }
        "degrade-distance" => {
            let v = val.to_string();
            a.degrade_distance = Some(
                v.trim()
                    .parse()
                    .map_err(|e| format!("--degrade-distance: {e}"))?,
            );
        }
        "size" => {
            let v = val.to_string();
            let (w, h) = v.split_once('x').ok_or("--size: want WxH")?;
            a.width = w.parse().map_err(|e| format!("--size: {e}"))?;
            a.height = h.parse().map_err(|e| format!("--size: {e}"))?;
            a.size_from_cli = true;
        }
        other => return Err(format!("Unrecognized argument '{other}'")),
    }
    Ok(())
}

/// §2.3.1 step 4: the error box (the error, a blank line, the usage list) and exit code 1 —
/// no window, no connection.
fn refuse(error: &str) -> ! {
    crate::cmdline::show_error_box(&crate::cmdline::error_text(error));
    std::process::exit(1);
}

/// CL1: start the launch's console log where `Args::console_log_dir` says,
/// with the header the sidecar's first lines carry. A folder that cannot be
/// written is said once and the launch goes on without a log — the log is
/// tooling, never a reason not to play.
///
/// Item LOGHDR1: the header names the PLAY presentation in force — `args`'s pair as
/// `Args::apply_user_files` resolved it (the caller runs that first when there are user
/// files) — and where each half came from: the command line's switch, else the
/// preferences file (`user_files` is `Some`), else the command line's default.
fn start_console_log(args: &Args, user_files: Option<&std::path::Path>) {
    let Some(dir) = args.console_log_dir(user_files) else {
        return;
    };
    let unix = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64);
    let from = |cli: bool| match (cli, user_files) {
        (true, _) => consolelog::Source::CommandLine,
        (false, Some(_)) => consolelog::Source::UserPreferences,
        (false, None) => consolelog::Source::Default,
    };
    let in_force = consolelog::InForce {
        size: (args.width, args.height),
        size_from: from(args.size_from_cli),
        full_screen: args.full_screen,
        full_screen_from: from(args.full_screen_from_cli),
        debug_line: args.debug_line,
    };
    let mut header = consolelog::header_lines(
        crate::debugline::BUILD,
        unix,
        &consolelog::launch_line(
            std::iter::once(String::new())
                .chain(crate::cmdline::process_tokens().unwrap_or_default()),
        ),
        &in_force,
        user_files,
    );
    // Item INSTDIR1: the install pick, again, in the log's first lines.
    header.push(crate::install::install_line(
        &args.install,
        args.install_source,
    ));
    let name = consolelog::file_name(crate::debugline::BUILD, unix);
    match consolelog::start(&dir, &name, &header) {
        Ok(path) => println!("console log: {}", path.display()),
        Err(e) => println!("console log: OFF — {e}"),
    }
}

fn run(ext: Box<dyn crate::ext::Extensions>) -> Result<(), String> {
    // Boot: the Timer starts and `SceneTool::Startup` zeroes the frame-rate table
    // (`render/pipeline.md` §3.10.4) — once per process, before the first frame.
    crate::scenetool::startup();
    let mut args = parse_args()?;
    // Item LF2 — `Client::Init` → `InitDatabase` (`ui/prefs.md` §2.3.8 (c), A·R421): the cache's
    // read-only bit from `-rodat`, then `SetLocalLanguage(GetLanguage())`; a failure is the
    // `0xCA` error box and the client does not start.
    // [DERIVED — §2.3.8 (c) (item LF2): string `0xCA`'s text is not stated; the box names the
    // failure.]
    ac_dat::container::set_read_only(args.launch.rodat);
    if let Err(e) = crate::locallang::init_database(&args.install, &args.launch.language) {
        crate::cmdline::show_error_box(&e);
        std::process::exit(1);
    }
    // Item V: a screenshot sidecar's command — the frame re-planned from DATs
    // alone, before any socket exists. It reads no user file and writes none, so
    // the folder below is deliberately not resolved for it.
    if args.world_shot_at.is_some() {
        // CL1: logged only when `--console-log DIR` asks (the gate's shape).
        start_console_log(&args, None);
        return offline_world_shot(&args);
    }
    // KM2 (`ui/prefs.md` §2.2): ONE folder, resolved before anything reads a
    // preference — the CWD when our preferences file already sits there, else
    // `Documents\Asheron's Call` (created), `--prefs` over both — then the
    // preferences file (or every registration seed) and the keymap file's name.
    // The CLI layers over the file: `--size` / `--fullscreen` win when given.
    let up = crate::userfiles::start_up(&crate::userfiles::RealHost, args.prefs.as_deref());
    let user_files_line = format!(
        "user files: {} ({:?}) — preferences {}, keymap {}{}",
        up.files.dir.display(),
        up.files.arm,
        if up.prefs_existed {
            "loaded"
        } else {
            "at their seeds"
        },
        up.files.keymap_name,
        if up.keymap_bytes.is_some() {
            " (loaded)"
        } else {
            " (none yet)"
        }
    );
    let user_dir = up.files.dir.clone();
    // The precedence itself is `Args::apply_user_files` (a lib body, so the gate
    // reaches it — item KM2b). It resolves the PLAY presentation only: §3.2.1's
    // forced 800x600 sits above the store until the gameplay constructor
    // releases it. Item LOGHDR1: it runs before the log starts, so the header names the
    // resolved pair; its one message (a render preference) is printed once the log is up.
    let render_prefs_error = args.apply_user_files(up).err();
    // CL1: the console log starts here — the folder is known, nothing but the
    // password's source line has been printed yet, and that line is in the header.
    start_console_log(&args, Some(&user_dir));
    println!("{user_files_line}");
    // Item AI1 (ADR 0005 D7): `acre.ini` in the same folder — the graphics backend
    // and the window style — installed before any window or device exists.
    let (ini_path, ini) = crate::acreini::load(&crate::userfiles::RealHost, &user_dir);
    crate::acreini::install(ini);
    println!(
        "{}: {} — GraphicsBackend {:?}, WindowStyle {:?}",
        crate::acreini::FILE,
        ini_path.display(),
        ini.graphics_backend,
        ini.window_style
    );
    if let Some(e) = render_prefs_error {
        println!("{e}");
    }
    let server: SocketAddr = args
        .server
        .to_socket_addrs()
        .map_err(|e| format!("{}: {e}", args.server))?
        .next()
        .ok_or_else(|| format!("{}: no address", args.server))?;

    // Item BOOTWIN1 — `ui/frontend.md` §3.2.1 "Where the window comes in the boot" (A·R525)
    // row 4, `Client::InitNet`: the interactive client's net OBJECTS, after the preferences
    // and before the DAT cache, connected to nothing. The unattended legs keep their own
    // direct entry (`enter_until`) and build nothing here.
    let boot_net = if args.is_unattended() {
        None
    } else {
        Some(crate::play::frontend::BootNet::new(&args)?)
    };
    println!("loading DAT tables...");
    let tables = sheet_tables(&args.install)?;
    let spell_table = spell_book(&args.install)?;

    // TWO WAYS IN (`ui/frontend.md` §6.14 steps 1-3).
    //
    // The interactive client boots into the mode machine and reaches the world
    // through `gmCharacterManagementUI` -- launch it, see your characters, pick
    // one, enter. That is the default and it takes no flag.
    //
    // Every UNATTENDED path names its character on the command line and takes
    // the direct entry instead: `--probe`, `--probe-ui` and `--hud-shot` have
    // no one to click a button, and a screen they cannot drive would just be a
    // login that never finishes. `--character` is what a live gate passes, and
    // it now means exactly "enter this character without the selection screen".
    // B.9's live leg takes the direct entry TWICE: what it tests is what the
    // second entry finds.
    #[cfg(feature = "probes")]
    if args.probe_indoor {
        return run_probe_indoor(args, server, tables, spell_table);
    }
    // §3.11.1's relogin order check — the direct entry twice, for the same
    // reason again: what it tests is the content list the SECOND entry is
    // served, and the client's filing of it.
    #[cfg(feature = "probes")]
    if args.probe_packorder {
        return run_probe_packorder(args, server, tables);
    }
    if let Some(net) = boot_net {
        return run_frontend(args, server, net, tables, spell_table, ext);
    }

    // Every unattended leg gets a deadline. `--probe-ui` arms its own, per ROW,
    // inside `run_probe_ui` — a whole-leg budget would be meaningless across 59
    // rows of wildly different cost — so it is deliberately not armed here.
    #[cfg(feature = "probes")]
    if args.probe_portal {
        crate::watchdog::arm_global(crate::watchdog::PROBE_PORTAL, args.probe_watchdog);
    } else if args.probe_seam.is_some() {
        crate::watchdog::arm_global(crate::watchdog::PROBE_SEAM, args.probe_watchdog);
    } else if args.probe_door {
        crate::watchdog::arm_global(crate::watchdog::PROBE_DOOR, args.probe_watchdog);
    } else if args.probe_unequip {
        crate::watchdog::arm_global(crate::watchdog::PROBE_UNEQUIP, args.probe_watchdog);
    } else if args.probe_d1.is_some() {
        crate::watchdog::arm_global(crate::watchdog::PROBE_D1, args.probe_watchdog);
    } else if args.probe_d3.is_some() {
        crate::watchdog::arm_global(crate::watchdog::PROBE_D3, args.probe_watchdog);
    } else if args.probe_threshold.is_some() {
        crate::watchdog::arm_global(crate::watchdog::PROBE_THRESHOLD, args.probe_watchdog);
    }
    crate::watchdog::step_global("login");

    println!("logging in to {server}...");
    // Item LF4: the gameplay UI is built in the frame the `0xF657` goes out (§3.6.5.3 item 5).
    let (socket, session, char_name, process_clock) =
        enter_until(&args, server, &tables, EnterUntil::EnterWorldSent)?;
    // The farewell, as soon as there is a session to leave. `logoff_pairs` (the send half)
    // takes `&self`, so this is free to refresh and the legs do.
    crate::watchdog::farewell_global(&socket, &logoff_pairs(&session));
    crate::watchdog::step_global("enter-world");
    // Read before `args` moves into the builder.
    let prefs = args.display_preferences();
    let mut app = build_app(
        args,
        socket,
        session,
        process_clock,
        char_name,
        tables,
        spell_table,
        None,
        unattended_flow(),
        unattended_device(&prefs),
        ext,
    )?;
    // **`--world-shot`**: no window, one picture of the live world through the
    // production draw path, then leave. Portal space is run out first for the
    // same reason `--hud-shot` does it — while the tunnel is up the world
    // renderer draws NOTHING (`portalspace.md` §3.3 step 6), so a shot taken
    // during it would be a shot of the tunnel.
    if let Some(dir) = app.args.world_shot.clone() {
        app.await_portal_space();
        let r = app.capture_world_shot(&dir);
        // **Log off on EVERY exit path, including this one.** Root
        // `CLAUDE.md`: a leg that errors out without logging off holds the
        // account and the shard ignores the next login silently.
        for out in app.session.logoff() {
            let _ = send(&app.socket, out.to, &out.datagram);
        }
        return r;
    }
    // Headless HUD capture: no window, write the PNGs and leave.
    if let Some(dir) = app.args.hud_shot.clone() {
        // `world/portalspace.md` §3.3 step 6: while the tunnel is up the world
        // renderer draws NOTHING, so a HUD shot taken now is a shot of portal
        // space. That is worth having — `capture_hud_shots` takes it as its own
        // named frame — and everything after it wants the world, so the ladder
        // is run out first.
        app.capture_portal_space_shot(&dir);
        app.await_portal_space();
        app.capture_hud_shots(&dir)?;
        return Ok(());
    }
    // `world/portalspace.md`'s live gate, which owns its own wait.
    #[cfg(feature = "probes")]
    if app.args.probe_portal {
        return app.run_probe_portal();
    }
    // The headless interaction gate. Portal space runs FIRST: every row after
    // it expects the world, and retail's player cannot act during the tunnel
    // either (`world/portalspace.md` §3.3 step 6).
    app.await_portal_space();
    app.frame_timing = app.args.frame_timing.map(|secs| FrameTimingRun {
        secs,
        started: None,
        sim_body: Default::default(),
        drawn_body: Default::default(),
        drawn_uploads: 0,
    });
    // The headless interaction gate.
    #[cfg(feature = "probes")]
    if let Some(dir) = app.args.probe_ui.clone() {
        // A probe that ends in an error did not produce a low score — it produced
        // NO score, and the two must not exit the same way. Board defect 58 taught
        // the run to refuse a dead link; defect 79 is the same lesson one layer
        // down, where the run could not even reach its own summary.
        let ok = match app.run_probe_ui(&dir) {
            Ok(ok) => ok,
            Err(e) => {
                println!("  !! --probe-ui COULD NOT COMPLETE: {e}");
                println!(
                    "  !! THE SCORE ABOVE IS NOT A RESULT — the run stopped before its \
                     summary, so most rows never ran at all."
                );
                for out in app.session.logoff() {
                    let _ = send(&app.socket, out.to, &out.datagram);
                }
                consolelog::exit(2);
            }
        };
        for out in app.session.logoff() {
            let _ = send(&app.socket, out.to, &out.datagram);
        }
        if !ok {
            consolelog::exit(1);
        }
        return Ok(());
    }

    println!(
        "W/S/A/D move+turn, Q/E sidestep, Shift walk, Space jump, click select, U use, \
         X examine, Tab combat, F attack, Enter chat, F1-F12 panels, Esc options, \
         Shift+Esc logout"
    );
    // The windowed unattended path DOES have a frame loop, so it does not need
    // `await_portal_space` — the ladder runs in `App::frame` like any other
    // client. Said here because the two branches above call it and this one
    // deliberately does not.
    // Item LNXBACK1: the loop under `acre.ini`'s `DisplayBackend` (`play::eventloop`).
    let event_loop = crate::play::eventloop::create()?;
    // **Log off on EVERY exit path, including a panic.** A frame that panics
    // inside the event loop used to unwind straight out of `main` with the
    // session still held, and ACE only reaps it 60 s after the last packet;
    // the unwind is caught here, the LogOff sent, and the panic resumed.
    let ran = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        event_loop.run_app(&mut app).map_err(|e| e.to_string())
    }));
    // Item FS1: the device's release gives the desktop its display mode back, whichever
    // way the loop ended (a no-op when no full-screen mode was set).
    let _ = crate::play::win32::set_display_mode(None);
    // The window closed, or the loop panicked: leave cleanly either way (a
    // second LogOff is harmless if Shift+Esc already sent one).
    for out in app.session.logoff() {
        let _ = send(&app.socket, out.to, &out.datagram);
    }
    // `gmClient::Cleanup` (KM2, `ui/prefs.md` §2.2): the live keymap and the 43
    // preferences, written back into the user-file folder.
    app.args.save_user_files(Some(app.ui.keymap_file_bytes()));
    // Item UP2: a fatal error ended the loop; the shutdown above has run.
    if let Some(e) = app.exit_error.take() {
        return Err(e);
    }
    match ran {
        Ok(r) => r,
        Err(payload) => std::panic::resume_unwind(payload),
    }
}

/// Item EXT1b: the whole boot and run of the client, for any binary — the `acre` binary passes
/// [`crate::ext::no_extensions`], the acre-plus binary its host. Exits the process on a failure
/// (non-zero) the way the binary always did; returns on a clean run.
pub fn main_with(extensions: Box<dyn crate::ext::Extensions>) {
    // CL1: the console log is stopped on every way out — the error line is
    // printed first so it is the file's last line; a resumed panic has already
    // had its message written through the tee by the panic hook.
    let ran = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run(extensions)));
    let code = match ran {
        Ok(Ok(())) => 0,
        Ok(Err(e)) => {
            eprintln!("{e}");
            1
        }
        Err(payload) => {
            consolelog::stop();
            std::panic::resume_unwind(payload);
        }
    };
    consolelog::stop();
    if code != 0 {
        std::process::exit(code);
    }
}

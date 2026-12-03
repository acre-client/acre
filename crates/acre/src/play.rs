//! The body of the `acre` binary, by subsystem.
//!
//! Until 2026-09-10 all of this was one 39,500-line `src/bin/acre.rs`, which every client
//! lane edited and which no gate could reach (`client/CLAUDE.md`, "file placement silently
//! decides gateability": a Rust binary exports nothing, so `xtask` cannot see into it). The
//! split moved the bodies here by SUBSYSTEM and left the binary with argument parsing, `App`
//! construction and the entry that calls into these modules. Nothing changed behaviour: every
//! item was moved whole, with its doc comments and reading tags, and every gate's numbers were
//! identical across the move.
//!
//! The type at the centre is [`app::App`] — the one live-world state the binary builds — and
//! most of these modules are `impl App` blocks grouped by what they wire:
//!
//! * [`app`] — `Args`, `App`, the GPU carry and the frame / winit handler
//! * [`net`] — the socket, the session, inbound events, outbound sends
//! * [`world`] / [`pick`] — scene, camera, cells, portal space; the 3D pick and its oracle
//! * [`hud`] / [`doll`] / [`inventory`] — the composed HUD, tooltips, panels, dialogs; the
//!   paperdoll and examination avatar; item cells, selection, drag and drop
//! * [`input`] — keys, mouse, the keymap, the use / target verbs, movement keys
//! * [`capture`] — `--hud-shot`, `--world-shot`, `--frame-timing`
//! * [`consolelog`] — CL1: the per-launch console log (a tee of stdout + stderr to a file)
//! * [`frontend`] — the pre-world screens and the `Client` stage machine
//! * [`probes`] — every live leg (`--probe-*`), one module each
//!
//! The mapping was chosen so a lane working one subsystem edits one file.

pub mod allegiance;
pub mod app;
pub mod appearance;
pub mod barber;
pub mod book;
pub mod capture;
pub mod cgview;
pub mod charoptions;
pub mod chat;
pub mod chatoptions;
pub mod combatmode;
pub mod components;
pub mod configoptions;
pub mod confirm;
pub mod consolelog;
pub mod contracts;
pub mod credits;
pub mod datapatch;
pub mod dialogfield;
pub mod disconnected;
pub mod doll;
pub mod effects;
pub mod emotekeys;
pub mod eventloop;
pub mod extseam;
pub mod fellowship;
pub mod friends;
pub mod frontend;
pub mod groundcontainer;
pub mod house;
pub mod hud;
pub mod icon;
pub mod input;
pub mod inscription;
pub mod intro;
pub mod inventory;
pub mod itemcells;
pub mod journal;
pub mod keyboardui;
pub mod launchedui;
pub mod listpress;
pub mod listscroll;
pub mod load;
pub mod net;
pub mod pick;
#[cfg(feature = "probes")]
pub mod probes;
pub mod range;
pub mod releasers;
pub mod renderprefs;
pub mod resolution;
pub mod rootactivation;
pub mod salvage;
pub mod skyfx;
pub mod slumlord;
pub mod sound;
pub mod spellbar;
pub mod spellbook;
pub mod spellexamine;
pub mod spewbox;
pub mod supportforms;
pub mod talkfocus;
pub mod targeting;
pub mod textfield;
pub mod titles;
pub mod trade;
pub mod uicommands;
pub mod uiframe;
pub mod uimedia;
pub mod uiquads;
pub mod uitick;
pub mod vendor;
pub mod vendorbasket;
pub mod vendortx;
pub mod viewfx;
pub mod vitals;
pub mod win32;
pub mod world;
pub mod worldmap;

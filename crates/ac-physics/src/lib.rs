//! `ac-physics` — the deterministic motion simulation.
//!
//! Implemented from `specs/physics/frame.md` (the coordinate frame, the Frame/Position
//! algebra and the fixed timestep), `specs/physics/movement.md` (motion interpretation,
//! MoveTo/TurnTo, jump) and `specs/physics/animation.md` §3.5/§3.7 (the ground rates
//! that actually move an object). Nothing here reads the network, the renderer, a
//! clock or a DAT: a caller passes time and commands in and gets a track out. That is
//! what makes the simulation testable in isolation, and it is the highest-leverage
//! constraint in the client's design (`client/CLAUDE.md`).
//!
//! # Layout
//!
//! * [`time`] — the clock, the 30 Hz sweep gate, the **0.2 s** fixed chunk (`frame.md`
//!   §3.4). The fixed step is `MAX_QUANTUM`, not `MIN_QUANTUM`; §4 calls that trap out
//!   and [`time`] encodes it.
//! * [`command`] — motion command ids, class bits, hold keys (`movement.md` §3.1–§3.2).
//! * [`state`] — the raw and interpreted motion states and the raw → interpreted
//!   transform (§3.3–§3.4).
//! * [`rates`] — style ground rates (`animation.md` §3.7) and the run-rate/jump
//!   formulas. Read its module docs before touching a speed: `movement.md` §3.5's
//!   3.12 m/s walk constant is **jump takeoff**, not ground speed.
//! * [`object`] — one step of integration (`movement.md` §3.6).
//! * [`moveto`] — the MoveTo/TurnTo node machine (§3.8).
//! * [`sim`] — the frame loop: commands in, a [`sim::TrackSample`] track out.
//! * [`collide`] — gravity, the ground-contact law and the transition machine
//!   (`specs/physics/collision.md`): what the body is standing on, and what happens when
//!   it is not. Its [`collide::Landscape`] trait is how the ground gets in.
//!
//! # Determinism (the rules `docs/05-TESTING.md` asks to be pinned here)
//!
//! The same command stream and the same frame times must produce a **bit-identical**
//! track, on every platform:
//!
//! * **No wall clock.** Time is a parameter — [`sim::Sim::frame`] takes the raw
//!   monotone reading, and nothing in this crate calls a clock.
//! * **No `HashMap` iteration.** Nothing here iterates a hash container at all; the
//!   only ordered collections are `Vec`s the caller owns.
//! * **No fast-math, no FMA contraction.** Plain `f32`/`f64` arithmetic in source
//!   order. The integration is written to mirror the spec's expression order rather
//!   than to be re-associated for speed — `Frame::combine(frame, offset)` per step,
//!   not an accumulated matrix.
//! * The clock is `f64`, geometry is `f32`, and each step's quantum is **narrowed to
//!   `f32` exactly where retail narrows it** (`frame.md` §3.4).
//!
//! Two determinism tests guard this — one in [`object`] and one in [`sim`] — and the
//! `phys-track` parity check replays a captured chain twice and compares the tracks
//! bit-for-bit, so a nondeterminism introduced against real data fails the gate.
//!
//! # Scope (roadmap C4.1 + C4.2)
//!
//! Motion (C4.1) and collision against **terrain and statics** (C4.2). A simulation run
//! without a [`collide::Landscape`] is motion-only: it holds z and marks an airborne
//! interval unsimulated rather than flying it (the mode `phys-track` replays in). One run
//! with a landscape integrates gravity, follows the ground, and lands its jumps.
//!
//! Still absent, deliberately (`collision.md` §5): the BSP tree walk inside a static's
//! physics section — its **polygons** are tested directly — indoor `CEnvCell` collision
//! (an indoor transition is declined, never approximated), and dynamic object-object /
//! creature / missile collision. **No network** — the wire decode of the inbound movement
//! stream lives in `ac-proto::movement`, and a caller translates.

pub mod collide;
pub mod command;
pub mod interp;
pub mod moveto;
pub mod object;
pub mod rates;
pub mod sim;
pub mod state;
pub mod sticky;
pub mod time;

pub use object::{PhysicsError, PhysicsObj};
pub use sim::{Command, Sim, TrackSample};
pub use state::{InterpretedMotionState, RawMotionState};

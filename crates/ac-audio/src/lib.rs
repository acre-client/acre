//! The sound engine — `specs/audio/sound.md` (`sound.lib`), over `specs/dat/wave.md` and
//! `specs/dat/soundtable.md`; ADR 0011: `cpal` for the device, our own mixer above it.
//!
//! Retail's sound is one-shot, fire-and-forget voices: each play duplicates a Wave's
//! master buffer, fixes a volume and a pan once, and plays it from the start with no loop.
//! A play's loudness is one product computed at trigger — the caller's volume (or the
//! row's), the inverse-square law with a 5 m knee clamped to 1, times the effect or
//! ambient pref — in whole dB, floored at −50 (quieter plays are dropped). Pan is ±15 dB
//! from the bearing between the source and the camera. Sixteen voices; a seventeenth is
//! dropped. No 3-D buffer, no doppler, no occlusion, no music.
//!
//! - [`law`] — the pick, the probability gate, the distance law, the pan, the gains.
//! - [`rng`] — the CRT `rand()` and the pick's `RollDice(0, 1)`.
//! - [`pcm`] — a Wave's samples (PCM only; the one MP3 is never decoded).
//! - [`mixer`] — the 16-slot ring and the mix.
//! - [`device`] — the `cpal` output.
//! - [`manager`] — `SoundManager`: masters, tables, the eight play paths, the listener.
//!
//! The callers (`0xF750`, the animation and script hooks, the ambient scheduler, the portal
//! and Environs sounds) live in `acre`; this crate decides nothing about the world.

pub mod ambient;
pub mod device;
pub mod law;
pub mod manager;
pub mod mixer;
pub mod pcm;
pub mod rng;

pub use manager::{Play, PlayPath, Records, Refusal, SoundManager, SoundPrefs};

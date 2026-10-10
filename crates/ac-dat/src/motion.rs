//! The `MTABLE` record — `physics/animation.md` §3.2/§3.2.1/§3.3.
//!
//! `CMotionTable::UnPack`. A motion table answers one question: *given a style
//! and a command, which animations play?* Everything above it (the selection
//! machine §3.6, the frame clock §3.5) reads this record and nothing else.
//!
//! Three things this reader is deliberate about, each of them a trap the spec
//! names:
//!
//! - **The hash tables are not key/value pairs.** Every `MotionData` carries its
//!   own key as its first `u32` (it is a `LongHashData`), so the three tables are
//!   flat arrays here and the lookup helpers rebuild §3.2.1's key. A reader that
//!   invents a key word per entry consumes four bytes too many on the first one.
//! - **The two flag bytes at +5 and +6 are different bytes and easy to swap**
//!   (§3.3). `bitfield` at +5 is behaviour (`is_allowed`, the modifier clear);
//!   `present` at +6 is the wire-presence flag for `velocity`/`omega`. Getting
//!   them the wrong way round still consumes the record exactly whenever both are
//!   0 or both are 3, which is most of the corpus — so the re-encode is what
//!   holds them apart, not the parse.
//! - **`high_frame == -1` is not clamped here.** §3.5's clamp belongs to
//!   `AnimSequenceNode::set_animation_id`, which needs the ANIM record's frame
//!   count; this reader stores what the DAT stores so the re-encode is byte-exact.
//!   [`AnimData::clamped`] applies the clamp for a caller that has the count.
//!
//! Parsed to **exact consumption** and re-encoded **byte-exact**, the two halves
//! every other reader in this crate is gated on.

use crate::cursor::{Cur, Short};
use ac_types::DataId;

/// The `MTABLE` DID range (`dat/dataid.md`: 0x09000000–0x0900FFFF).
pub const MTABLE_DID_LOW: u32 = 0x0900_0000;
pub const MTABLE_DID_HIGH: u32 = 0x0900_FFFF;

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum MotionError {
    #[error("truncated at {off}: need {need} of {have}")]
    Truncated {
        off: usize,
        need: usize,
        have: usize,
    },
    #[error("{left} bytes left over after the record (at {off})")]
    Trailing { off: usize, left: usize },
    /// The record claims more entries than its own bytes can hold. Caught before
    /// allocating, exactly as `animation.rs` does.
    #[error("{what} count {n} cannot fit in {left} remaining bytes")]
    ImplausibleCount {
        what: &'static str,
        n: u32,
        left: usize,
    },
    /// The align-to-4 pad bytes are zero in retail; a non-zero one would make the
    /// re-encode a lie.
    #[error("non-zero alignment pad at {off}: 0x{byte:02X}")]
    NonZeroPad { off: usize, byte: u8 },
}

type Result<T> = std::result::Result<T, MotionError>;

fn short(e: Short) -> MotionError {
    MotionError::Truncated {
        off: e.off,
        need: e.need,
        have: e.have,
    }
}

/// One animation in a motion's list (§3.3 `AnimData::UnPack` — a flat 16 bytes,
/// no alignment of its own).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AnimData {
    /// `ANIM` DID (0x03xxxxxx).
    pub anim_id: DataId,
    pub low_frame: i32,
    /// **−1 means "to the end"** — see [`AnimData::clamped`].
    pub high_frame: i32,
    /// Frames per second, **signed**: negative plays the animation backwards.
    pub framerate: f32,
}

impl AnimData {
    /// §3.5's `AnimSequenceNode::set_animation_id` clamp, in the spec's own
    /// order, given the ANIM record's frame count. Returns `(low, high)`; a node
    /// always describes a non-empty range.
    pub fn clamped(&self, num_frames: usize) -> (i32, i32) {
        let last = num_frames.saturating_sub(1) as i32;
        let mut low = self.low_frame;
        let mut high = self.high_frame;
        if high < 0 {
            high = last;
        }
        if low >= num_frames as i32 {
            low = last;
        }
        if high >= num_frames as i32 {
            high = last;
        }
        if high < low {
            high = low;
        }
        (low, high)
    }
}

/// §3.3 `bitfield` bit 0 — this motion clears the state's modifier list.
pub const MD_CLEARS_MODIFIERS: u8 = 1 << 0;
/// §3.3 `bitfield` bit 1 — only allowed from the style's default substate
/// (`is_allowed`).
pub const MD_DEFAULT_SUBSTATE_ONLY: u8 = 1 << 1;
/// §3.3 `present` bit 0 — a `velocity` follows.
pub const MD_HAS_VELOCITY: u8 = 1 << 0;
/// §3.3 `present` bit 1 — an `omega` follows.
pub const MD_HAS_OMEGA: u8 = 1 << 1;

/// One `MotionData` (§3.3): the 8-byte header, its `AnimData` list, and the two
/// optional object-local rate vectors.
#[derive(Debug, Clone, PartialEq)]
pub struct MotionData {
    /// §3.2.1's hash key, stored in the entry rather than beside it.
    pub key: u32,
    /// The +5 behaviour byte (`MD_CLEARS_MODIFIERS` / `MD_DEFAULT_SUBSTATE_ONLY`).
    pub bitfield: u8,
    /// The +6 presence byte (`MD_HAS_VELOCITY` / `MD_HAS_OMEGA`).
    pub present: u8,
    pub anims: Vec<AnimData>,
    /// Object-local m/s, present iff `present & 1`.
    pub velocity: Option<[f32; 3]>,
    /// Object-local rad/s, present iff `present & 2`.
    pub omega: Option<[f32; 3]>,
}

impl MotionData {
    fn read(c: &mut Cur) -> Result<MotionData> {
        let key = c.u32().map_err(short)?;
        let num_anims = c.u8().map_err(short)?;
        let bitfield = c.u8().map_err(short)?;
        let present = c.u8().map_err(short)?;
        // +0x07: the pad the align-to-4 that closes the header consumes.
        let off = c.off;
        let pad = c.u8().map_err(short)?;
        if pad != 0 {
            return Err(MotionError::NonZeroPad { off, byte: pad });
        }
        fits(&*c, "anims", u32::from(num_anims), 16)?;
        let mut anims = Vec::with_capacity(usize::from(num_anims));
        for _ in 0..num_anims {
            anims.push(AnimData {
                anim_id: DataId(c.u32().map_err(short)?),
                low_frame: c.u32().map_err(short)? as i32,
                high_frame: c.u32().map_err(short)? as i32,
                framerate: c.f32().map_err(short)?,
            });
        }
        let velocity = if present & MD_HAS_VELOCITY != 0 {
            Some(c.vec3().map_err(short)?)
        } else {
            None
        };
        let omega = if present & MD_HAS_OMEGA != 0 {
            Some(c.vec3().map_err(short)?)
        } else {
            None
        };
        Ok(MotionData {
            key,
            bitfield,
            present,
            anims,
            velocity,
            omega,
        })
    }

    fn write(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.key.to_le_bytes());
        out.push(self.anims.len() as u8);
        out.push(self.bitfield);
        out.push(self.present);
        out.push(0);
        for a in &self.anims {
            out.extend_from_slice(&a.anim_id.0.to_le_bytes());
            out.extend_from_slice(&a.low_frame.to_le_bytes());
            out.extend_from_slice(&a.high_frame.to_le_bytes());
            out.extend_from_slice(&a.framerate.to_le_bytes());
        }
        if let Some(v) = self.velocity {
            for f in v {
                out.extend_from_slice(&f.to_le_bytes());
            }
        }
        if let Some(v) = self.omega {
            for f in v {
                out.extend_from_slice(&f.to_le_bytes());
            }
        }
    }

    /// `is_allowed` (§3.6): a `bitfield & 2` motion is only reachable from the
    /// style's default substate.
    pub fn allowed_from(&self, substate: u32, style_default: u32) -> bool {
        self.bitfield & MD_DEFAULT_SUBSTATE_ONLY == 0 || substate == style_default
    }
}

/// One outer `links` entry: an inner hash keyed by the **full** `u32` command
/// (§3.2.1), stored as `{u32 key, u32 count, MotionData × count}`.
#[derive(Debug, Clone, PartialEq)]
pub struct LinkGroup {
    pub key: u32,
    pub entries: Vec<MotionData>,
}

/// The `MTABLE` record (§3.2).
#[derive(Debug, Clone, PartialEq)]
pub struct MotionTable {
    pub did: DataId,
    /// The style used when the object's style has no entry (§3.6).
    pub default_style: u32,
    /// Per-style default substate — the "standing" command for that stance.
    pub style_defaults: Vec<(u32, u32)>,
    /// Looping locomotion + one-shot actions, keyed by §3.2.1.
    pub cycles: Vec<MotionData>,
    /// Additive overlays.
    pub modifiers: Vec<MotionData>,
    /// Transition ("link") animations: an inner hash per outer key.
    pub links: Vec<LinkGroup>,
}

/// §3.2.1: all three motion hashes are keyed by the **style in the high word and
/// the command's serial in the low word**.
///
/// The shift is a plain 32-bit `<<16`, so only the style's low word survives
/// (`NonCombat 0x8000003D` → `0x003D0000`), and the two operands overlap in bits
/// 16–23 — harmless, because every retail command serial is below `0x10000`.
pub fn hash_key(style: u32, command: u32) -> u32 {
    (style << 16) | (command & 0x00FF_FFFF)
}

impl MotionTable {
    pub fn parse(b: &[u8]) -> Result<MotionTable> {
        let mut c = Cur { b, off: 0 };
        let did = DataId(c.u32().map_err(short)?);
        let default_style = c.u32().map_err(short)?;

        let n = c.u32().map_err(short)?;
        fits(&c, "style_defaults", n, 8)?;
        let mut style_defaults = Vec::with_capacity(n as usize);
        for _ in 0..n {
            style_defaults.push((c.u32().map_err(short)?, c.u32().map_err(short)?));
        }

        let cycles = read_motions(&mut c, "cycles")?;
        let modifiers = read_motions(&mut c, "modifiers")?;

        let n = c.u32().map_err(short)?;
        // The smallest possible group is a key and a count: an empty inner hash.
        fits(&c, "links", n, 8)?;
        let mut links = Vec::with_capacity(n as usize);
        for _ in 0..n {
            let key = c.u32().map_err(short)?;
            let count = c.u32().map_err(short)?;
            fits(&c, "link entries", count, 8)?;
            let mut entries = Vec::with_capacity(count as usize);
            for _ in 0..count {
                entries.push(MotionData::read(&mut c)?);
            }
            links.push(LinkGroup { key, entries });
        }

        // The shared `PackObj::ALIGN_PTR` that closes the record.
        align4(&mut c)?;
        if c.left() != 0 {
            return Err(MotionError::Trailing {
                off: c.off,
                left: c.left(),
            });
        }
        Ok(MotionTable {
            did,
            default_style,
            style_defaults,
            cycles,
            modifiers,
            links,
        })
    }

    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(&self.did.0.to_le_bytes());
        out.extend_from_slice(&self.default_style.to_le_bytes());
        out.extend_from_slice(&(self.style_defaults.len() as u32).to_le_bytes());
        for (s, cmd) in &self.style_defaults {
            out.extend_from_slice(&s.to_le_bytes());
            out.extend_from_slice(&cmd.to_le_bytes());
        }
        write_motions(&self.cycles, &mut out);
        write_motions(&self.modifiers, &mut out);
        out.extend_from_slice(&(self.links.len() as u32).to_le_bytes());
        for g in &self.links {
            out.extend_from_slice(&g.key.to_le_bytes());
            out.extend_from_slice(&(g.entries.len() as u32).to_le_bytes());
            for m in &g.entries {
                m.write(&mut out);
            }
        }
        while out.len() % 4 != 0 {
            out.push(0);
        }
        out
    }

    /// `style_defaults[style]` (§3.2), keyed by the whole 32-bit style word — and
    /// `None` on a miss. **There is no fallback to `default_style`** (§3.6
    /// CORRECTED, A·R286): the style arm's miss falls through to the class tests,
    /// so a style word no table declares — `0x80000000` `Invalid`, ace-vanilla's
    /// Lead-scarab windup — plays nothing.
    pub fn style_default(&self, style: u32) -> Option<u32> {
        self.style_defaults
            .iter()
            .find(|(s, _)| *s == style)
            .map(|(_, cmd)| *cmd)
    }

    /// **Item RB2** — `cycles[(style, cmd)]` with NO fallback: the style arm's lookup
    /// (`physics/animation.md` §3.6 CORRECTED, A·R286) — *"a hit whose `cycles[(cmd, its
    /// default)]` is missing"* falls through to the class tests, like a `style_defaults`
    /// miss; `default_style` is read only inside the two-hop detour (c).
    pub fn cycle_exact(&self, style: u32, command: u32) -> Option<&MotionData> {
        let k = hash_key(style, command);
        self.cycles.iter().find(|m| m.key == k)
    }

    /// §3.6's CYCLIC-substate lookup: `cycles[(style, cmd)]`, falling back to
    /// `cycles[(default_style, cmd)]` (the style arm takes [`Self::cycle_exact`]).
    pub fn cycle(&self, style: u32, command: u32) -> Option<&MotionData> {
        let k = hash_key(style, command);
        self.cycles.iter().find(|m| m.key == k).or_else(|| {
            let k = hash_key(self.default_style, command);
            self.cycles.iter().find(|m| m.key == k)
        })
    }

    /// §3.6's `modifiers[(style, cmd)]` then the style-independent
    /// `modifiers[cmd & 0xFFFFFF]` fallback.
    pub fn modifier(&self, style: u32, command: u32) -> Option<&MotionData> {
        let k = hash_key(style, command);
        self.modifiers.iter().find(|m| m.key == k).or_else(|| {
            let k = command & 0x00FF_FFFF;
            self.modifiers.iter().find(|m| m.key == k)
        })
    }

    /// `get_link(style, from, to)` for the **forward** case (§3.6: both speeds
    /// ≥ 0) — `links[(style, from)][to]`, retrying `links[(style, 0)][to]`.
    ///
    /// The reverse direction is a *different table entry*, not a reversed
    /// animation; [`MotionTable::link_reverse`] is that one.
    pub fn link(&self, style: u32, from: u32, to: u32) -> Option<&MotionData> {
        self.link_group(hash_key(style, from))
            .and_then(|g| g.entries.iter().find(|m| m.key == to))
            .or_else(|| {
                self.link_group(hash_key(style, 0))
                    .and_then(|g| g.entries.iter().find(|m| m.key == to))
            })
    }

    /// `get_link` for the case where **either** speed is negative (§3.6):
    /// `links[(style, to)][from]`, retrying `links[(style, from)][default]` —
    /// note that the retry swaps *which* argument keys the outer hash.
    pub fn link_reverse(&self, style: u32, from: u32, to: u32) -> Option<&MotionData> {
        self.link_group(hash_key(style, to))
            .and_then(|g| g.entries.iter().find(|m| m.key == from))
            .or_else(|| {
                let default = self.style_default(style)?;
                self.link_group(hash_key(style, from))
                    .and_then(|g| g.entries.iter().find(|m| m.key == default))
            })
    }

    fn link_group(&self, key: u32) -> Option<&LinkGroup> {
        self.links.iter().find(|g| g.key == key)
    }
}

fn read_motions(c: &mut Cur, what: &'static str) -> Result<Vec<MotionData>> {
    let n = c.u32().map_err(short)?;
    fits(&*c, what, n, 8)?;
    let mut out = Vec::with_capacity(n as usize);
    for _ in 0..n {
        out.push(MotionData::read(c)?);
    }
    Ok(out)
}

fn write_motions(motions: &[MotionData], out: &mut Vec<u8>) {
    out.extend_from_slice(&(motions.len() as u32).to_le_bytes());
    for m in motions {
        m.write(out);
    }
}

/// Refuse a count whose smallest possible encoding cannot fit in what is left,
/// before allocating for it.
fn fits(c: &Cur, what: &'static str, n: u32, each: usize) -> Result<()> {
    if (n as usize).saturating_mul(each) > c.left() {
        return Err(MotionError::ImplausibleCount {
            what,
            n,
            left: c.left(),
        });
    }
    Ok(())
}

fn align4(c: &mut Cur) -> Result<()> {
    while c.off % 4 != 0 {
        let off = c.off;
        let b = c.u8().map_err(short)?;
        if b != 0 {
            return Err(MotionError::NonZeroPad { off, byte: b });
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests;

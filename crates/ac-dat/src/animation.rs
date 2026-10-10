//! The `ANIM` record — `physics/animation.md` §3.4 and §3.4.1.
//!
//! `CAnimation::UnPack`: a header, an optional `pos_frames` array of root
//! motion, and one `AnimFrame` per frame carrying `num_parts` absolute part
//! poses plus its hooks. The frame's part count is **not stored per frame** —
//! the reader carries `num_parts` down from the header, exactly as
//! `dat/setup.md` §3.4 carries it into placement frames.
//!
//! Three things this reader is deliberate about:
//!
//! - **An unknown hook type is not a resynchronisation point.** §3.4.1: the
//!   `default` arm consumes the two header words and aligns, but reads no
//!   payload — so a type outside the table silently desynchronises the rest of
//!   the frame. This reader **refuses** it ([`AnimError::UnknownHook`]) rather
//!   than continuing into garbage, because a client that guesses here produces
//!   a plausible pose out of the wrong bytes. Type **4** (`AnimDoneHook`) takes
//!   that same `default` arm in retail and is therefore not an error: it is a
//!   zero-payload hook, listed as such.
//! - **Part frames are ABSOLUTE, not deltas** (§3.10 consequence 2), and
//!   `pos_frames` *are* deltas (§3.5). Nothing here composes either; that is
//!   the caller's, and the distinction is why they are separate fields.
//! - **The quaternion gate is not enforced.** §3.4 says each quaternion passes
//!   the client's own `|q·q − 1| ≤ 5·F_EPSILON`, and `setup.rs` records that
//!   the client computes that verdict and ignores it. The parity harness
//!   asserts it over retail data; the parser stores what it decodes.
//!
//! Parsed to **exact consumption** and re-encoded **byte-exact** — the two
//! halves `dat/chargen.md`'s gate is built on, for the same reason: a wrong
//! field width leaves a remainder, and a wrong *writer* threshold survives
//! exact consumption.

use crate::cursor::{packed_did, put_packed_did, Cur, Short};
use crate::setup::{frame, Frame};
use ac_types::DataId;

/// §3.4 `flags` bit 0: a `pos_frames` array is present.
pub const FLAG_POS_FRAMES: u32 = 1 << 0;
/// §3.4 `flags` bit 1: `has_hooks`.
pub const FLAG_HAS_HOOKS: u32 = 1 << 1;

/// The DID base `ReplaceObjectHook`'s packed part DID is written against
/// (§3.4.1, `GfxObj`).
const GFX_OBJ_BASE: u32 = 0x0100_0000;

/// The `ANIM` DID range (`dat/dataid.md`).
pub const ANIM_DID_LOW: u32 = 0x0300_0000;
pub const ANIM_DID_HIGH: u32 = 0x0300_FFFF;

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum AnimError {
    #[error("truncated at {off}: need {need} of {have}")]
    Truncated {
        off: usize,
        need: usize,
        have: usize,
    },
    #[error("{left} bytes left over after the last frame (at {off})")]
    Trailing { off: usize, left: usize },
    /// §3.4.1: outside 0..=26 the `default` arm reads no payload, so the rest
    /// of the frame is garbage. Refused rather than absorbed.
    #[error("frame {frame} hook {index}: unknown hook type {hook_type} at {off}")]
    UnknownHook {
        frame: usize,
        index: usize,
        hook_type: u32,
        off: usize,
    },
    /// The `CAnimHook::PackSize` round-up bytes (§3.4.1) are zero in retail; a
    /// non-zero one would make the re-encode a lie.
    #[error("non-zero hook alignment pad at {off}: 0x{byte:02X}")]
    NonZeroPad { off: usize, byte: u8 },
    /// The record claims more frames or parts than its own bytes can hold.
    /// Caught before allocating.
    #[error("{what} count {n} cannot fit in {left} remaining bytes")]
    ImplausibleCount {
        what: &'static str,
        n: u32,
        left: usize,
    },
    #[error("part DID 0x{id:08X} is not representable as a packed DID (delta {delta})")]
    UnpackableDid { id: u32, delta: u32 },
}

type Result<T> = std::result::Result<T, AnimError>;

impl From<Short> for AnimError {
    fn from(s: Short) -> Self {
        AnimError::Truncated {
            off: s.off,
            need: s.need,
            have: s.have,
        }
    }
}

/// §3.4.1: one `CAnimHook`. The two header words are common to every type; the
/// payload is the type's own.
///
/// `direction` is `+1` forwards, `-1` backwards, and the ctors' default is
/// `-2` — overwritten with the stored value, so a hook that runs in either
/// direction carries `-2` on disk like any other value. Nothing here filters on
/// it; `CSequence::execute_hooks` does.
#[derive(Debug, Clone, PartialEq)]
pub struct AnimHook {
    pub direction: i32,
    pub payload: HookPayload,
}

/// §3.4.1's type dispatch, one variant per row of the table. The discriminant
/// is [`HookPayload::hook_type`].
#[derive(Debug, Clone, PartialEq)]
pub enum HookPayload {
    /// 0 `NOOPHook`, 4 `AnimDoneHook`, 17 `DefaultScriptHook` — no payload.
    /// The type is kept because it is what is written back.
    Empty(u32),
    /// 1 `SoundHook`
    Sound { sound_did: u32 },
    /// 2 `SoundTableHook`
    SoundTable { sound_type: u32 },
    /// 3 `AttackHook` — an `AttackCone`.
    Attack {
        part: u32,
        left: [f32; 2],
        right: [f32; 2],
        radius: f32,
        height: f32,
    },
    /// 5 `ReplaceObjectHook` — an `AnimPartChange`, the one **variable-width**
    /// payload (3 or 5 bytes before the align).
    ReplaceObject { part_index: u8, part_id: DataId },
    /// 6 `EtherealHook`
    Ethereal { ethereal: i32 },
    /// 7 `TransparentPartHook`
    TransparentPart {
        part: u32,
        start: f32,
        end: f32,
        time: f32,
    },
    /// 8 `LuminousHook`, 10 `DiffuseHook`, 20 `TransparentHook` — the same
    /// three floats under three type numbers.
    Ramp {
        hook_type: u32,
        start: f32,
        end: f32,
        time: f32,
    },
    /// 9 `LuminousPartHook`, 11 `DiffusePartHook` — a part plus the same three.
    RampPart {
        hook_type: u32,
        part: u32,
        start: f32,
        end: f32,
        time: f32,
    },
    /// 12 `ScaleHook`
    Scale { end: f32, time: f32 },
    /// 13 `CreateParticleHook`, 26 `CreateBlockingParticleHook`
    CreateParticle {
        hook_type: u32,
        emitter_info: u32,
        part_index: u32,
        offset: Frame,
        emitter_id: u32,
    },
    /// 14 `DestroyParticleHook`, 15 `StopParticleHook`
    Particle { hook_type: u32, emitter_id: u32 },
    /// 16 `NoDrawHook`
    NoDraw { value: i32 },
    /// 18 `DefaultScriptPartHook`
    DefaultScriptPart { part: u32 },
    /// 19 `CallPESHook`
    CallPes { pes_did: u32, pause: f32 },
    /// 21 `SoundTweakedHook`
    SoundTweaked {
        sound_did: u32,
        probability: f32,
        priority: f32,
        volume: f32,
    },
    /// 22 `SetOmegaHook` — a *physics-object* hook; motion never depends on it.
    SetOmega { axis: [f32; 3] },
    /// 23 `TextureVelocityHook` — `SetTextureVelocity(u, v)`, texture units per second
    /// (`physics/animation.md` §3.4.3 row 23, §3.4.5).
    TextureVelocity { u: f32, v: f32 },
    /// 24 `TextureVelocityPartHook` — `{u32 part, f32 u, f32 v}`: `SetPartTextureVelocity(part,
    /// u, v)` (§3.4.3's correction: *"Type 24 is `{u32 part, f32 u, f32 v}`, not three floats"*).
    TextureVelocityPart { part: u32, u: f32, v: f32 },
    /// 25 `SetLightHook`
    SetLight { on: i32 },
}

impl HookPayload {
    /// The stored `hook_type` word.
    pub fn hook_type(&self) -> u32 {
        match self {
            HookPayload::Empty(t) => *t,
            HookPayload::Sound { .. } => 1,
            HookPayload::SoundTable { .. } => 2,
            HookPayload::Attack { .. } => 3,
            HookPayload::ReplaceObject { .. } => 5,
            HookPayload::Ethereal { .. } => 6,
            HookPayload::TransparentPart { .. } => 7,
            HookPayload::Ramp { hook_type, .. } => *hook_type,
            HookPayload::RampPart { hook_type, .. } => *hook_type,
            HookPayload::Scale { .. } => 12,
            HookPayload::CreateParticle { hook_type, .. } => *hook_type,
            HookPayload::Particle { hook_type, .. } => *hook_type,
            HookPayload::NoDraw { .. } => 16,
            HookPayload::DefaultScriptPart { .. } => 18,
            HookPayload::CallPes { .. } => 19,
            HookPayload::SoundTweaked { .. } => 21,
            HookPayload::SetOmega { .. } => 22,
            HookPayload::TextureVelocity { .. } => 23,
            HookPayload::TextureVelocityPart { .. } => 24,
            HookPayload::SetLight { .. } => 25,
        }
    }
}

/// §3.4: one animation frame — `num_parts` absolute part poses and this
/// frame's hooks.
#[derive(Debug, Clone, PartialEq)]
pub struct AnimFrame {
    /// `AFrame` × `num_parts`, in part order. `frame.md`'s 28-byte layout, the
    /// same one `dat/setup.md` §3.4's placement frames use — which is what lets
    /// a placement frame stand in as a pose (§3.10 consequence 4).
    pub frames: Vec<Frame>,
    pub hooks: Vec<AnimHook>,
}

/// §3.4: the `ANIM` record.
#[derive(Debug, Clone, PartialEq)]
pub struct Animation {
    /// The record's own DataId, stored in the record.
    pub did: DataId,
    /// Bit 0 = `pos_frames` present, bit 1 = `has_hooks`. §3.4: no other bit
    /// occurs in retail data on either build — asserted by the parity harness,
    /// not by this parser.
    pub flags: u32,
    /// Parts per frame. Must equal the playing object's Setup part count —
    /// **but §3.10 consequence 3 says a mismatch is live retail data**, not an
    /// error: the pose loop runs to `min(setup parts, this)` and the tail keeps
    /// its previous pose. So nothing here checks it.
    pub num_parts: u32,
    /// `pos_frames`, present iff `flags & 1`. The **root motion**: one
    /// position+orientation **delta** per frame (§3.5). Deltas must not be
    /// dropped.
    pub pos_frames: Option<Vec<Frame>>,
    /// One per frame; `part_frames.len()` is the header's `num_frames`.
    pub part_frames: Vec<AnimFrame>,
}

impl Animation {
    /// Frames in the animation — the header's `num_frames`.
    pub fn num_frames(&self) -> usize {
        self.part_frames.len()
    }

    /// `AnimSequenceNode::get_part_frame(i)` (§3.10): the frame at `i`, or
    /// `None` outside `0 <= i < num_frames` — on which `UpdateParts` returns
    /// immediately and **every part keeps whatever pose it last had**.
    pub fn part_frame(&self, i: i64) -> Option<&AnimFrame> {
        usize::try_from(i)
            .ok()
            .and_then(|i| self.part_frames.get(i))
    }

    /// §3.4.1: how many hooks the whole record carries.
    pub fn hook_count(&self) -> usize {
        self.part_frames.iter().map(|f| f.hooks.len()).sum()
    }

    /// `CAnimation::UnPack`, to exact consumption.
    pub fn parse(b: &[u8]) -> Result<Animation> {
        let mut c = Cur { b, off: 0 };
        let did = DataId(c.u32()?);
        let flags = c.u32()?;
        let num_parts = c.u32()?;
        let num_frames = c.u32()?;

        // Refuse an implausible count before allocating: a `pos_frames` entry
        // is 28 bytes and an `AnimFrame` is at least `28 * num_parts + 4`, so
        // a header claiming more than the record can hold is truncated data,
        // not a `Vec` the size of the claim.
        let plausible = |what: &'static str, n: u32, unit: usize, c: &Cur| -> Result<()> {
            if unit != 0 && (n as usize).saturating_mul(unit) > c.left() {
                return Err(AnimError::ImplausibleCount {
                    what,
                    n,
                    left: c.left(),
                });
            }
            Ok(())
        };

        let pos_frames = if flags & FLAG_POS_FRAMES != 0 {
            plausible("pos_frames", num_frames, 28, &c)?;
            let mut v = Vec::with_capacity(num_frames as usize);
            for _ in 0..num_frames {
                v.push(frame(&mut c)?);
            }
            Some(v)
        } else {
            None
        };

        // Each AnimFrame is 28 * num_parts of pose plus at least the hook
        // count word.
        let per_frame = (num_parts as usize).saturating_mul(28).saturating_add(4);
        plausible("part_frames", num_frames, per_frame, &c)?;
        let mut part_frames = Vec::with_capacity(num_frames as usize);
        for fi in 0..num_frames as usize {
            part_frames.push(parse_anim_frame(&mut c, num_parts, fi)?);
        }

        if c.left() != 0 {
            return Err(AnimError::Trailing {
                off: c.off,
                left: c.left(),
            });
        }
        Ok(Animation {
            did,
            flags,
            num_parts,
            pos_frames,
            part_frames,
        })
    }

    /// `CAnimation::Pack` — byte-exact for every retail record.
    pub fn encode(&self) -> Result<Vec<u8>> {
        let mut out = Vec::new();
        out.extend_from_slice(&self.did.0.to_le_bytes());
        out.extend_from_slice(&self.flags.to_le_bytes());
        out.extend_from_slice(&self.num_parts.to_le_bytes());
        out.extend_from_slice(&(self.part_frames.len() as u32).to_le_bytes());
        if let Some(pf) = &self.pos_frames {
            for f in pf {
                put_frame(&mut out, f);
            }
        }
        for f in &self.part_frames {
            for p in &f.frames {
                put_frame(&mut out, p);
            }
            out.extend_from_slice(&(f.hooks.len() as u32).to_le_bytes());
            for h in &f.hooks {
                put_hook(&mut out, h)?;
            }
        }
        Ok(out)
    }
}

/// `AnimFrame::UnPack(num_parts)` — the frame count is not stored per frame.
///
/// **The hook count word is read unconditionally**, not under `flags & 2`.
/// §3.4's `AnimFrame` table lists it with no condition, and retail's own data
/// settles it: every record consumes exactly under this reading and a
/// conditional one leaves a remainder on the ~1,700 hookless records
/// (`dat-anim`).
fn parse_anim_frame(c: &mut Cur, num_parts: u32, fi: usize) -> Result<AnimFrame> {
    let mut frames = Vec::with_capacity(num_parts as usize);
    for _ in 0..num_parts {
        frames.push(frame(c)?);
    }
    let n = c.u32()?;
    if (n as usize).saturating_mul(8) > c.left() {
        return Err(AnimError::ImplausibleCount {
            what: "hooks",
            n,
            left: c.left(),
        });
    }
    let mut hooks = Vec::with_capacity(n as usize);
    for hi in 0..n as usize {
        hooks.push(parse_hook(c, fi, hi)?);
    }
    Ok(AnimFrame { frames, hooks })
}

/// `CAnimHook::UnPackHook` (§3.4.1): `u32 hook_type`, `u32 direction`, the
/// type's payload, then **align the cursor to 4** — so
/// `PackSize = round_up_4(8 + payload)`. Only type 5 has a payload that is not
/// already a multiple of 4, so only type 5 ever pads.
pub(crate) fn parse_hook(c: &mut Cur, fi: usize, hi: usize) -> Result<AnimHook> {
    let at = c.off;
    let hook_type = c.u32()?;
    let direction = c.u32()? as i32;
    let payload = match hook_type {
        // 0 NOOPHook; 4 AnimDoneHook (the `default` arm — nothing constructed,
        // no payload read); 17 DefaultScriptHook.
        0 | 4 | 17 => HookPayload::Empty(hook_type),
        1 => HookPayload::Sound {
            sound_did: c.u32()?,
        },
        2 => HookPayload::SoundTable {
            sound_type: c.u32()?,
        },
        3 => HookPayload::Attack {
            part: c.u32()?,
            left: [c.f32()?, c.f32()?],
            right: [c.f32()?, c.f32()?],
            radius: c.f32()?,
            height: c.f32()?,
        },
        5 => HookPayload::ReplaceObject {
            part_index: c.u8()?,
            part_id: packed_did(c, GFX_OBJ_BASE)?,
        },
        6 => HookPayload::Ethereal {
            ethereal: c.u32()? as i32,
        },
        7 => HookPayload::TransparentPart {
            part: c.u32()?,
            start: c.f32()?,
            end: c.f32()?,
            time: c.f32()?,
        },
        8 | 10 | 20 => HookPayload::Ramp {
            hook_type,
            start: c.f32()?,
            end: c.f32()?,
            time: c.f32()?,
        },
        9 | 11 => HookPayload::RampPart {
            hook_type,
            part: c.u32()?,
            start: c.f32()?,
            end: c.f32()?,
            time: c.f32()?,
        },
        12 => HookPayload::Scale {
            end: c.f32()?,
            time: c.f32()?,
        },
        13 | 26 => HookPayload::CreateParticle {
            hook_type,
            emitter_info: c.u32()?,
            part_index: c.u32()?,
            offset: frame(c)?,
            emitter_id: c.u32()?,
        },
        14 | 15 => HookPayload::Particle {
            hook_type,
            emitter_id: c.u32()?,
        },
        16 => HookPayload::NoDraw {
            value: c.u32()? as i32,
        },
        18 => HookPayload::DefaultScriptPart { part: c.u32()? },
        19 => HookPayload::CallPes {
            pes_did: c.u32()?,
            pause: c.f32()?,
        },
        21 => HookPayload::SoundTweaked {
            sound_did: c.u32()?,
            probability: c.f32()?,
            priority: c.f32()?,
            volume: c.f32()?,
        },
        22 => HookPayload::SetOmega {
            axis: [c.f32()?, c.f32()?, c.f32()?],
        },
        23 => HookPayload::TextureVelocity {
            u: c.f32()?,
            v: c.f32()?,
        },
        24 => HookPayload::TextureVelocityPart {
            part: c.u32()?,
            u: c.f32()?,
            v: c.f32()?,
        },
        25 => HookPayload::SetLight {
            on: c.u32()? as i32,
        },
        _ => {
            return Err(AnimError::UnknownHook {
                frame: fi,
                index: hi,
                hook_type,
                off: at,
            })
        }
    };
    // `PackSize` = round_up_4(8 + payload). Retail's pad is zero; a non-zero
    // one would mean the re-encode is not what the record held.
    while (c.off - at) % 4 != 0 {
        let off = c.off;
        let byte = c.u8()?;
        if byte != 0 {
            return Err(AnimError::NonZeroPad { off, byte });
        }
    }
    Ok(AnimHook { direction, payload })
}

fn put_frame(out: &mut Vec<u8>, f: &Frame) {
    for v in f.origin {
        out.extend_from_slice(&v.to_le_bytes());
    }
    for v in f.quat {
        out.extend_from_slice(&v.to_le_bytes());
    }
}

pub(crate) fn put_hook(out: &mut Vec<u8>, h: &AnimHook) -> Result<()> {
    let at = out.len();
    out.extend_from_slice(&h.payload.hook_type().to_le_bytes());
    out.extend_from_slice(&h.direction.to_le_bytes());
    let f = |out: &mut Vec<u8>, v: f32| out.extend_from_slice(&v.to_le_bytes());
    let u = |out: &mut Vec<u8>, v: u32| out.extend_from_slice(&v.to_le_bytes());
    match &h.payload {
        HookPayload::Empty(_) => {}
        HookPayload::Sound { sound_did } => u(out, *sound_did),
        HookPayload::SoundTable { sound_type } => u(out, *sound_type),
        HookPayload::Attack {
            part,
            left,
            right,
            radius,
            height,
        } => {
            u(out, *part);
            for v in left.iter().chain(right).chain([radius, height]) {
                f(out, *v);
            }
        }
        HookPayload::ReplaceObject {
            part_index,
            part_id,
        } => {
            out.push(*part_index);
            put_packed_did(out, *part_id, GFX_OBJ_BASE).map_err(|delta| {
                AnimError::UnpackableDid {
                    id: part_id.0,
                    delta,
                }
            })?;
        }
        HookPayload::Ethereal { ethereal } => u(out, *ethereal as u32),
        HookPayload::TransparentPart {
            part,
            start,
            end,
            time,
        } => {
            u(out, *part);
            f(out, *start);
            f(out, *end);
            f(out, *time);
        }
        HookPayload::Ramp {
            start, end, time, ..
        } => {
            f(out, *start);
            f(out, *end);
            f(out, *time);
        }
        HookPayload::RampPart {
            part,
            start,
            end,
            time,
            ..
        } => {
            u(out, *part);
            f(out, *start);
            f(out, *end);
            f(out, *time);
        }
        HookPayload::Scale { end, time } => {
            f(out, *end);
            f(out, *time);
        }
        HookPayload::CreateParticle {
            emitter_info,
            part_index,
            offset,
            emitter_id,
            ..
        } => {
            u(out, *emitter_info);
            u(out, *part_index);
            put_frame(out, offset);
            u(out, *emitter_id);
        }
        HookPayload::Particle { emitter_id, .. } => u(out, *emitter_id),
        HookPayload::NoDraw { value } => u(out, *value as u32),
        HookPayload::DefaultScriptPart { part } => u(out, *part),
        HookPayload::CallPes { pes_did, pause } => {
            u(out, *pes_did);
            f(out, *pause);
        }
        HookPayload::SoundTweaked {
            sound_did,
            probability,
            priority,
            volume,
        } => {
            u(out, *sound_did);
            f(out, *probability);
            f(out, *priority);
            f(out, *volume);
        }
        HookPayload::SetOmega { axis } => {
            for v in axis {
                f(out, *v);
            }
        }
        HookPayload::TextureVelocity { u: uu, v: vv } => {
            f(out, *uu);
            f(out, *vv);
        }
        HookPayload::TextureVelocityPart { part, u: uu, v: vv } => {
            u(out, *part);
            f(out, *uu);
            f(out, *vv);
        }
        HookPayload::SetLight { on } => u(out, *on as u32),
    }
    while (out.len() - at) % 4 != 0 {
        out.push(0);
    }
    Ok(())
}

#[cfg(test)]
mod tests;

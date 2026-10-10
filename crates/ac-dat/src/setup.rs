//! SetupModel records: the articulated-model description — GfxObj part list,
//! optional parent/scale arrays, keyed location and placement tables, collision
//! volumes, lights, and the five default sub-record DIDs.
//!
//! Implemented from `specs/dat/setup.md` (§ references below). Scope is parsing
//! the stored bytes to a plain struct: no pose math, no animation playback, no
//! sub-record loading.
//!
//! Callers hand `SetupModel::parse` the container's stored bytes for one
//! record. Every field is a whole little-endian u32 word — there are no packed
//! counts (unlike GfxObj, §4) and no padding — and the record must be consumed
//! **exactly**: short or surplus bytes are errors (§3.2/§6).
//!
//! Format properties that shape this module's contract (§4):
//! - **Placement frame counts are implicit.** A placement holds exactly one
//!   `AFrame` per part; the count is never stored, so the parser threads
//!   `num_parts` into the placement loop. Any other count desyncs immediately.
//! - **A nonzero `num_frame_hooks` is a parse error.** No retail placement has
//!   hooks, and the hook payload layouts are deliberately unspecced
//!   (animation-era) — an unparseable tail, not tolerable garbage.
//! - **Uninitialized bytes are part of the format**: every retail light's
//!   `cone_angle` is 0xCD fill. The parser stores the float it decodes to;
//!   `Light::cone_angle_is_cd_fill` recognizes the pattern.
//! - **Disk order differs from the client's memory structs** in two places the
//!   spec calls out: cylspheres store radius before height, and
//!   `step_up_height` precedes `step_down_height`. The struct fields here are
//!   named for their meaning; the parser reads them in disk order.
//! - The client gates every frame's quaternion with |q·q − 1| ≤ 0.001 but
//!   **ignores the verdict** (§3.3/§3.4), so the parser does not enforce it;
//!   the parity harness asserts it over retail data.

use crate::cursor::{Cur, Short};
use crate::gfxobj::Sphere;
use ac_types::DataId;

/// §3.2 `flags` bits. Bits 0-1 gate fields; bits 2-3 are data, not layout.
pub const FLAG_PARENT_INDEX: u32 = 1 << 0;
pub const FLAG_DEFAULT_SCALE: u32 = 1 << 1;
pub const FLAG_ALLOW_FREE_HEADING: u32 = 1 << 2;
pub const FLAG_HAS_PHYSICS_BSP: u32 = 1 << 3;

/// §3.2 item 5 / §4: the "no parent" sentinel. 0 is a valid part index.
pub const PARENT_NONE: u32 = 0xFFFF_FFFF;

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum SetupError {
    #[error("record truncated: need {need} bytes at offset {off}, record is {have}")]
    Truncated {
        off: usize,
        need: usize,
        have: usize,
    },
    #[error("parse consumed {consumed} of {have} bytes -- records are consumed exactly (§3.2/§6)")]
    Surplus { consumed: usize, have: usize },
    #[error(
        "placement {key} has {hooks} frame hooks; hook payloads are animation-era and \
         unspecced, and no retail placement has any (§3.4)"
    )]
    FrameHooksUnsupported { key: u32, hooks: u32 },
}

type Result<T> = std::result::Result<T, SetupError>;

impl From<Short> for SetupError {
    fn from(s: Short) -> Self {
        SetupError::Truncated {
            off: s.off,
            need: s.need,
            have: s.have,
        }
    }
}

/// §3.3: a position + orientation frame, 28 bytes — origin then quaternion in
/// (w, x, y, z) order. `AFrame` and `Frame` share this exact layout.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Frame {
    pub origin: [f32; 3],
    /// (w, x, y, z); unit-norm within 0.001 in all retail data (§3.4).
    pub quat: [f32; 4],
}

impl Frame {
    /// Zero origin, identity rotation.
    pub const IDENTITY: Frame = Frame {
        origin: [0.0; 3],
        quat: [1.0, 0.0, 0.0, 0.0],
    };
}

/// §3.3: one holding-location / connection-point entry (0x24 bytes): a keyed
/// frame relative to one part.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Location {
    /// Location id, unique within its table; semantics are gameplay-level (§5).
    pub key: u32,
    /// Index of the part the frame is relative to; < num_parts in retail.
    pub part_id: u32,
    pub frame: Frame,
}

/// §3.4: one placement — a key plus exactly one frame per part. The per-part
/// count is implicit from `num_parts` (§4).
#[derive(Debug, Clone, PartialEq)]
pub struct Placement {
    /// Placement id, unique within the record; 0 exists in every retail record.
    pub key: u32,
    /// `frames.len() == parts.len()`, by construction.
    pub frames: Vec<Frame>,
}

/// §3.5: one collision cylsphere, 0x14 bytes. Disk order is low_pt, then
/// **radius, then height** — opposite the client's memory struct (§4).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CylSphere {
    pub low_pt: [f32; 3],
    pub radius: f32,
    pub height: f32,
}

/// §3.6: one LIGHTINFO entry, 0x30 bytes.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Light {
    /// LightType: 0 point, 1 distant, 2 spot. Every retail light is 0.
    pub light_type: u32,
    pub offset: Frame,
    /// One packed dword (not three floats, §4): r bits 16-23, g 8-15, b 0-7;
    /// the high byte is ignored by the client.
    pub color: u32,
    pub intensity: f32,
    pub falloff: f32,
    /// 0xCDCDCDCD (reads as -4.3e8) in every retail light, both builds —
    /// uninitialized memory serialized to disk (§3.6/§4).
    pub cone_angle: f32,
}

impl Light {
    /// The client's channel unpacking (`RGBColor::SetColor32`): each channel
    /// / 255, high byte dropped (§3.6).
    pub fn rgb(&self) -> [f32; 3] {
        let c = |shift: u32| ((self.color >> shift) & 0xFF) as f32 / 255.0;
        [c(16), c(8), c(0)]
    }

    /// §3.6/§4: true for every retail light's `cone_angle`.
    pub fn cone_angle_is_cd_fill(&self) -> bool {
        self.cone_angle.to_bits() == 0xCDCD_CDCD
    }
}

/// §3.2: the whole record.
#[derive(Debug, Clone, PartialEq)]
pub struct SetupModel {
    /// Leading u32; equals the record's DataId in every retail record (§3.1).
    pub id: DataId,
    /// Raw flags word; layout keys off bits 0-1 only. Retail values ⊆ 0xF.
    pub flags: u32,
    /// GfxObj DIDs, one per part; retail 1-81, never 0 parts. INVALID_DID (0)
    /// entries occur only in the two §4 wart records.
    pub parts: Vec<DataId>,
    /// `Some` iff flags bit 0; one entry per part, `PARENT_NONE` = no parent.
    pub parent_index: Option<Vec<u32>>,
    /// `Some` iff flags bit 1; one scale vector per part.
    pub default_scale: Option<Vec<[f32; 3]>>,
    pub holding_locations: Vec<Location>,
    /// Same layout as holding locations; empty in every retail record (§4).
    pub connection_points: Vec<Location>,
    /// Retail 1-19 entries; key 0 in every record.
    pub placement_frames: Vec<Placement>,
    pub cylspheres: Vec<CylSphere>,
    pub spheres: Vec<Sphere>,
    pub height: f32,
    pub radius: f32,
    /// Disk stores step_up before step_down — opposite the memory order (§4).
    pub step_up_height: f32,
    pub step_down_height: f32,
    /// Stored on disk, unlike GfxObj's rebuilt spheres (§3.2).
    pub sorting_sphere: Sphere,
    pub selection_sphere: Sphere,
    /// Retail 0 or 1.
    pub lights: Vec<Light>,
    /// §3.2 items 15-19: `None` when the stored word is 0 (INVALID_DID).
    pub default_anim: Option<DataId>,
    pub default_script: Option<DataId>,
    pub default_mtable: Option<DataId>,
    pub default_stable: Option<DataId>,
    pub default_phstable: Option<DataId>,
}

impl SetupModel {
    /// Parse one stored record (the container's bytes for it, §3.1). The
    /// record must be consumed exactly: short reads and surplus bytes are
    /// errors (§3.2/§6).
    pub fn parse(b: &[u8]) -> Result<Self> {
        let mut c = Cur { b, off: 0 };
        let id = DataId::new(c.u32()?);
        let flags = c.u32()?;

        let num_parts = c.u32()? as usize;
        let mut parts = Vec::with_capacity(num_parts.min(c.left() / 4));
        for _ in 0..num_parts {
            parts.push(DataId::new(c.u32()?));
        }
        let parent_index = if flags & FLAG_PARENT_INDEX != 0 {
            let mut v = Vec::with_capacity(num_parts.min(c.left() / 4));
            for _ in 0..num_parts {
                v.push(c.u32()?);
            }
            Some(v)
        } else {
            None
        };
        let default_scale = if flags & FLAG_DEFAULT_SCALE != 0 {
            let mut v = Vec::with_capacity(num_parts.min(c.left() / 12));
            for _ in 0..num_parts {
                v.push(c.vec3()?);
            }
            Some(v)
        } else {
            None
        };

        let holding_locations = parse_locations(&mut c)?;
        let connection_points = parse_locations(&mut c)?;

        // §3.4: count, then per placement a key + num_parts AFrames + a hook
        // count that must be 0 (unspecced payloads would follow otherwise).
        let n = c.u32()? as usize;
        let mut placement_frames = Vec::with_capacity(n.min(c.left() / 8));
        for _ in 0..n {
            let key = c.u32()?;
            let mut frames = Vec::with_capacity(num_parts);
            for _ in 0..num_parts {
                frames.push(frame(&mut c)?);
            }
            let hooks = c.u32()?;
            if hooks != 0 {
                return Err(SetupError::FrameHooksUnsupported { key, hooks });
            }
            placement_frames.push(Placement { key, frames });
        }

        let n = c.u32()? as usize;
        let mut cylspheres = Vec::with_capacity(n.min(c.left() / 20));
        for _ in 0..n {
            cylspheres.push(CylSphere {
                low_pt: c.vec3()?,
                // §3.5/§4: disk order is radius first, then height.
                radius: c.f32()?,
                height: c.f32()?,
            });
        }
        let n = c.u32()? as usize;
        let mut spheres = Vec::with_capacity(n.min(c.left() / 16));
        for _ in 0..n {
            spheres.push(sphere(&mut c)?);
        }

        let height = c.f32()?;
        let radius = c.f32()?;
        // §3.2/§4: disk stores up before down; memory order is swapped.
        let step_up_height = c.f32()?;
        let step_down_height = c.f32()?;
        let sorting_sphere = sphere(&mut c)?;
        let selection_sphere = sphere(&mut c)?;

        let n = c.u32()? as usize;
        let mut lights = Vec::with_capacity(n.min(c.left() / 48));
        for _ in 0..n {
            lights.push(Light {
                light_type: c.u32()?,
                offset: frame(&mut c)?,
                color: c.u32()?,
                intensity: c.f32()?,
                falloff: c.f32()?,
                cone_angle: c.f32()?,
            });
        }

        let did = |c: &mut Cur| -> Result<Option<DataId>> {
            let raw = c.u32()?;
            Ok((raw != 0).then(|| DataId::new(raw)))
        };
        let default_anim = did(&mut c)?;
        let default_script = did(&mut c)?;
        let default_mtable = did(&mut c)?;
        let default_stable = did(&mut c)?;
        let default_phstable = did(&mut c)?;

        if c.off != b.len() {
            return Err(SetupError::Surplus {
                consumed: c.off,
                have: b.len(),
            });
        }
        Ok(Self {
            id,
            flags,
            parts,
            parent_index,
            default_scale,
            holding_locations,
            connection_points,
            placement_frames,
            cylspheres,
            spheres,
            height,
            radius,
            step_up_height,
            step_down_height,
            sorting_sphere,
            selection_sphere,
            lights,
            default_anim,
            default_script,
            default_mtable,
            default_stable,
            default_phstable,
        })
    }
}

/// §3.3: origin then quaternion (w, x, y, z). Shared with the landblock reader
/// (`landblock.md` §3.5: the same `Frame::UnPack` wire format).
pub(crate) fn frame(c: &mut Cur) -> std::result::Result<Frame, Short> {
    Ok(Frame {
        origin: c.vec3()?,
        quat: [c.f32()?, c.f32()?, c.f32()?, c.f32()?],
    })
}

fn sphere(c: &mut Cur) -> Result<Sphere> {
    Ok(Sphere {
        center: c.vec3()?,
        radius: c.f32()?,
    })
}

/// §3.2 items 7-8: count, then count x 0x24-byte location entries.
fn parse_locations(c: &mut Cur) -> Result<Vec<Location>> {
    let n = c.u32()? as usize;
    let mut out = Vec::with_capacity(n.min(c.left() / 0x24));
    for _ in 0..n {
        out.push(Location {
            key: c.u32()?,
            part_id: c.u32()?,
            frame: frame(c)?,
        });
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    // ---- builders: synthetic records assembled purely from the spec's layout
    // claims (§3.2-§3.6). Nothing here comes from retail data.

    fn w(b: &mut Vec<u8>, v: u32) {
        b.extend_from_slice(&v.to_le_bytes());
    }

    fn f(b: &mut Vec<u8>, vals: &[f32]) {
        for v in vals {
            b.extend_from_slice(&v.to_le_bytes());
        }
    }

    fn identity_frame(b: &mut Vec<u8>) {
        f(b, &[0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0]);
    }

    /// The §7 hand-walk shape: flags 0x5, 1 part with a sentinel parent, empty
    /// holding/connection tables, placement 0 with one identity AFrame and 0
    /// hooks, no cylspheres/spheres, step heights 0.01, one point light with
    /// packed color / 0xCD cone_angle, all five defaults 0 — 196 bytes exactly.
    fn section7_record() -> Vec<u8> {
        let mut b = Vec::new();
        w(&mut b, 0x0200_01BA); // own DID
        w(&mut b, 0x5); // flags: parent array + allow_free_heading
        w(&mut b, 1); // num_parts
        w(&mut b, 0x0100_0F19); // part GfxObj DID
        w(&mut b, PARENT_NONE); // parent sentinel
        w(&mut b, 0); // holding locations
        w(&mut b, 0); // connection points
        w(&mut b, 1); // placements
        w(&mut b, 0); // placement key 0
        identity_frame(&mut b);
        w(&mut b, 0); // num_frame_hooks
        w(&mut b, 0); // cylspheres
        w(&mut b, 0); // spheres
        f(&mut b, &[1.0, 0.25, 0.01, 0.01]); // height, radius, step up, step down
        f(&mut b, &[0.0, 0.0, 0.5, 1.0]); // sorting sphere
        f(&mut b, &[0.0, 0.0, 0.5, 1.2]); // selection sphere
        w(&mut b, 1); // lights
        w(&mut b, 0); // light type POINT
        identity_frame(&mut b);
        w(&mut b, 0xFFFA_D79C); // packed color
        f(&mut b, &[100.0, 10.0]); // intensity, falloff
        w(&mut b, 0xCDCD_CDCD); // cone_angle: uninitialized fill
        for _ in 0..5 {
            w(&mut b, 0); // default DIDs
        }
        b
    }

    #[test]
    fn section7_shape_is_196_bytes_and_parses() {
        let b = section7_record();
        assert_eq!(b.len(), 196); // §7: the hand-walked record is 196 bytes
        let s = SetupModel::parse(&b).unwrap();
        assert_eq!(s.id, DataId::new(0x0200_01BA));
        assert_eq!(s.flags, 0x5);
        assert_eq!(s.parts, vec![DataId::new(0x0100_0F19)]);
        assert_eq!(s.parent_index, Some(vec![PARENT_NONE]));
        assert_eq!(s.default_scale, None); // bit 1 clear
        assert!(s.holding_locations.is_empty() && s.connection_points.is_empty());
        assert_eq!(s.placement_frames.len(), 1);
        assert_eq!(s.placement_frames[0].key, 0);
        assert_eq!(s.placement_frames[0].frames, vec![Frame::IDENTITY]);
        assert!(s.cylspheres.is_empty() && s.spheres.is_empty());
        assert_eq!(
            (s.height, s.radius, s.step_up_height, s.step_down_height),
            (1.0, 0.25, 0.01, 0.01)
        );
        assert_eq!(s.sorting_sphere.radius, 1.0);
        assert_eq!(s.selection_sphere.radius, 1.2);
        let [l] = &s.lights[..] else {
            panic!("one light")
        };
        assert_eq!(l.light_type, 0);
        assert_eq!(l.color, 0xFFFA_D79C);
        assert_eq!((l.intensity, l.falloff), (100.0, 10.0));
        assert!(l.cone_angle_is_cd_fill());
        assert_eq!(s.default_anim, None);
        assert_eq!(s.default_phstable, None);
    }

    #[test]
    fn record_is_consumed_exactly() {
        let mut b = section7_record();
        b.push(0xCD); // trailing garbage must be rejected, not ignored (§6)
        assert_eq!(
            SetupModel::parse(&b),
            Err(SetupError::Surplus {
                consumed: 196,
                have: 197
            })
        );
        let b = section7_record();
        assert!(matches!(
            SetupModel::parse(&b[..b.len() - 1]),
            Err(SetupError::Truncated { .. })
        ));
        assert!(matches!(
            SetupModel::parse(&b[..40]), // mid-placement
            Err(SetupError::Truncated { .. })
        ));
    }

    #[test]
    fn flag_bits_2_and_3_change_no_layout() {
        // §4: only bits 0-1 gate fields. Rewriting flags 0x5 → 0xC (clear the
        // parent bit, set has_physics_bsp) must shift the layout by exactly the
        // parent array and nothing else.
        let mut b = section7_record();
        b[4] = 0xC;
        b.drain(16..20); // remove the parent array word
        let s = SetupModel::parse(&b).unwrap();
        assert_eq!(s.flags, 0xC);
        assert_eq!(s.parent_index, None);
        assert_eq!(s.lights.len(), 1); // everything downstream still lands
    }

    #[test]
    fn placement_frame_count_is_implied_by_num_parts() {
        // §4: nothing on disk stores the per-placement frame count. A 3-part
        // record's placements must consume exactly 3 AFrames each.
        let mut b = Vec::new();
        w(&mut b, 0x0200_0002);
        w(&mut b, 0x0); // no optional arrays
        w(&mut b, 3);
        for p in [0x0100_0001u32, 0x0100_0002, 0x0100_0003] {
            w(&mut b, p);
        }
        w(&mut b, 0); // holding
        w(&mut b, 0); // connection
        w(&mut b, 2); // placements
        for key in [0u32, 120] {
            w(&mut b, key);
            for _ in 0..3 {
                identity_frame(&mut b);
            }
            w(&mut b, 0);
        }
        w(&mut b, 0); // cylspheres
        w(&mut b, 0); // spheres
        f(&mut b, &[0.0; 4]);
        f(&mut b, &[0.0; 8]); // both spheres
        w(&mut b, 0); // lights
        for _ in 0..5 {
            w(&mut b, 0);
        }
        let s = SetupModel::parse(&b).unwrap();
        assert_eq!(s.placement_frames.len(), 2);
        assert!(s.placement_frames.iter().all(|p| p.frames.len() == 3));
        assert_eq!(s.placement_frames[1].key, 120);
    }

    #[test]
    fn nonzero_frame_hooks_are_a_parse_error() {
        // §3.4: hook payloads are unspecced; the bytes after a nonzero count
        // cannot be parsed, so the record is rejected loudly.
        let mut b = section7_record();
        // The hook count word sits after key + one 28-byte frame: offset
        // 8 words in (DID..placements count) + key + frame = 32 + 4 + 28 = 64.
        assert_eq!(&b[64..68], &[0, 0, 0, 0]);
        b[64] = 2;
        assert_eq!(
            SetupModel::parse(&b),
            Err(SetupError::FrameHooksUnsupported { key: 0, hooks: 2 })
        );
    }

    #[test]
    fn optional_arrays_key_off_flags_bits() {
        // flags 0x3: both arrays, in parent-then-scale order (§3.2).
        let mut b = Vec::new();
        w(&mut b, 0x0200_0003);
        w(&mut b, 0x3);
        w(&mut b, 2);
        w(&mut b, 0x0100_0001);
        w(&mut b, 0x0100_0002);
        w(&mut b, PARENT_NONE); // part 0: no parent
        w(&mut b, 0); // part 1: child of part 0
        f(&mut b, &[1.0, 1.0, 1.0, 2.0, 0.5, 1.0]); // scales
        w(&mut b, 1); // holding: one entry
        w(&mut b, 9); // key
        w(&mut b, 1); // part_id
        identity_frame(&mut b);
        w(&mut b, 0); // connection
        w(&mut b, 1); // placements
        w(&mut b, 0);
        identity_frame(&mut b);
        identity_frame(&mut b);
        w(&mut b, 0);
        w(&mut b, 1); // cylspheres: radius-then-height disk order (§3.5)
        f(&mut b, &[0.0, 0.0, 0.1, 0.4, 1.7]);
        w(&mut b, 1); // spheres
        f(&mut b, &[0.0, 0.0, 0.5, 0.6]);
        f(&mut b, &[1.7, 0.4, 0.2, 0.1]); // height, radius, steps
        f(&mut b, &[0.0; 8]);
        w(&mut b, 0); // lights
        for _ in 0..5 {
            w(&mut b, 0);
        }
        let s = SetupModel::parse(&b).unwrap();
        assert_eq!(s.parent_index, Some(vec![PARENT_NONE, 0]));
        assert_eq!(
            s.default_scale,
            Some(vec![[1.0, 1.0, 1.0], [2.0, 0.5, 1.0]])
        );
        assert_eq!(s.holding_locations[0].key, 9);
        assert_eq!(s.holding_locations[0].part_id, 1);
        // §3.5/§4: the first float after low_pt is the RADIUS, not the height.
        assert_eq!((s.cylspheres[0].radius, s.cylspheres[0].height), (0.4, 1.7));
        assert_eq!(s.spheres[0].radius, 0.6);
        // §3.2/§4: disk order height, radius, step_up, step_down.
        assert_eq!(
            (s.height, s.radius, s.step_up_height, s.step_down_height),
            (1.7, 0.4, 0.2, 0.1)
        );
    }

    #[test]
    fn light_color_is_one_packed_dword() {
        // §3.6/§4: parsing 12 float bytes here would shear everything after by
        // 8 per light — the §7 record only closes with the packed form, and
        // the channel unpacking is r 16-23, g 8-15, b 0-7, / 255.
        let s = SetupModel::parse(&section7_record()).unwrap();
        let [r, g, b] = s.lights[0].rgb();
        assert_eq!(r, 250.0 / 255.0); // 0xFA
        assert_eq!(g, 215.0 / 255.0); // 0xD7
        assert_eq!(b, 156.0 / 255.0); // 0x9C
    }

    #[test]
    fn zero_default_dids_read_as_none_nonzero_as_some() {
        let mut b = section7_record();
        let anim_off = b.len() - 20;
        b[anim_off..anim_off + 4].copy_from_slice(&0x0300_0042u32.to_le_bytes());
        let s = SetupModel::parse(&b).unwrap();
        assert_eq!(s.default_anim, Some(DataId::new(0x0300_0042)));
        assert_eq!(s.default_script, None);
    }
}

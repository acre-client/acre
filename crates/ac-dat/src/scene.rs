//! Scene (`0x12……`) records — the per-vertex scenery lists the procedural
//! generator draws from (`specs/world/scenery.md` §3.1).
//!
//! A Scene is a count plus N `ObjectDesc` entries. Each entry says *what* to
//! place, *where* relative to the terrain vertex, how often, and the ranges
//! the position hash rolls within; `ac-world::scenery` is what rolls them.
//! This module is layout only — no arithmetic, no PRNG, no policy.
//!
//! **The two strides.** §4: the FILE stride of an `ObjectDesc` is **0x4C**
//! bytes; retail's in-memory stride is 0x70, because its `Frame` carries a
//! cached 3×3 matrix that is never on the wire. A reader that uses 0x70 to
//! walk the record runs off the end of it. Only 0x4C appears here.
//!
//! **The wire order of `base_loc` is origin-then-quaternion**, which is the
//! opposite of retail's `Frame` struct order. §3.1 notes the evidence: read
//! that way, every one of the 1,167 retail quaternions is unit to 1.11e-6.

use crate::cursor::{Cur, Short};
use crate::setup::{frame, Frame};
use ac_types::DataId;
use thiserror::Error;

/// §3.1: the file stride of one `ObjectDesc`. **Not** the 0x70 memory stride.
pub const OBJECT_DESC_BYTES: usize = 0x4C;

/// §3.1: `Scene::Pack` computes `4 + n·0x4C`, plus the `DBObj` base's own
/// leading DID dword — so a record is exactly `8 + n·0x4C` bytes.
pub const SCENE_HEADER_BYTES: usize = 8;

#[derive(Debug, Error, PartialEq, Eq)]
pub enum SceneError {
    #[error("record truncated: need {need} bytes at offset {off}, record is {have}")]
    Truncated {
        off: usize,
        need: usize,
        have: usize,
    },
    #[error("parse consumed {consumed} of {have} bytes -- records are consumed exactly (§6)")]
    Surplus { consumed: usize, have: usize },
    #[error("record is {have} bytes for {n} objects; §3.1's law is 8 + n*0x4C = {want}")]
    Size { n: u32, have: usize, want: usize },
}

impl From<Short> for SceneError {
    fn from(s: Short) -> Self {
        SceneError::Truncated {
            off: s.off,
            need: s.need,
            have: s.have,
        }
    }
}

type Result<T> = std::result::Result<T, SceneError>;

/// §3.1: one placement recipe. Field order is exactly `ObjectDesc::UnPack`'s.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ObjectDesc {
    /// What to place: `0x02……` Setup or `0x01……` GfxObj — **or, when
    /// [`ObjectDesc::weenie_obj`] is 1, a weenie CLASS id and not a DID at
    /// all** (§4: those 177 retail rows have a zero top byte, and feeding one
    /// to a DID lookup reads garbage).
    pub obj_id: u32,
    /// The un-jittered offset from the vertex and the base rotation.
    /// **Wire order is origin then quaternion** — see the module docs.
    pub base_loc: Frame,
    /// Probability in (0, 1]; the object appears iff the rolled word is
    /// **strictly** less (§3.4 step 1).
    pub freq: f32,
    /// Jitter half-range in x. **`<= 0` means no jitter on this axis**, not
    /// jitter in the other direction (§3.5).
    pub displace_x: f32,
    /// Jitter half-range in y; same rule.
    pub displace_y: f32,
    pub min_scale: f32,
    /// Equal to `min_scale` ⇒ fixed scale and no roll (§3.6).
    pub max_scale: f32,
    /// **Degrees.** `<= 0` ⇒ keep `base_loc`'s rotation (§3.6).
    pub max_rot: f32,
    /// Compared against the terrain polygon's plane **normal z**, so 1.0 is
    /// flat — NOT an angle (§4).
    pub min_slope: f32,
    /// 90.0 in 309 retail rows: an "any upward polygon" sentinel, since a
    /// unit normal's z never exceeds 1 (§4).
    pub max_slope: f32,
    /// 1 ⇒ face down the terrain normal instead of a random heading (§3.6).
    pub align: i32,
    /// **Stored, re-emitted, and read by nothing** (§4, closed-population
    /// census). 40 retail rows set it. Kept so a re-encode is byte-exact.
    pub orient: i32,
    /// 1 ⇒ the client SKIPS the entry entirely (§3.4 step 2).
    pub weenie_obj: i32,
}

impl ObjectDesc {
    /// Whether the client places this entry at all (§3.4 step 2).
    pub fn is_client_placed(&self) -> bool {
        self.weenie_obj == 0
    }

    /// The DID to instantiate — `None` for a weenie row, whose `obj_id` is a
    /// class number rather than a DataId.
    pub fn did(&self) -> Option<DataId> {
        self.is_client_placed().then(|| DataId::new(self.obj_id))
    }

    fn parse(c: &mut Cur) -> Result<ObjectDesc> {
        Ok(ObjectDesc {
            obj_id: c.u32()?,
            base_loc: frame(c)?,
            freq: c.f32()?,
            displace_x: c.f32()?,
            displace_y: c.f32()?,
            min_scale: c.f32()?,
            max_scale: c.f32()?,
            max_rot: c.f32()?,
            min_slope: c.f32()?,
            max_slope: c.f32()?,
            align: c.u32()? as i32,
            orient: c.u32()? as i32,
            weenie_obj: c.u32()? as i32,
        })
    }

    fn encode(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.obj_id.to_le_bytes());
        for v in self.base_loc.origin {
            out.extend_from_slice(&v.to_le_bytes());
        }
        for v in self.base_loc.quat {
            out.extend_from_slice(&v.to_le_bytes());
        }
        for v in [
            self.freq,
            self.displace_x,
            self.displace_y,
            self.min_scale,
            self.max_scale,
            self.max_rot,
            self.min_slope,
            self.max_slope,
        ] {
            out.extend_from_slice(&v.to_le_bytes());
        }
        for v in [self.align, self.orient, self.weenie_obj] {
            out.extend_from_slice(&(v as u32).to_le_bytes());
        }
    }
}

/// §3.1: a Scene record — its own DID, then N `ObjectDesc`s.
#[derive(Debug, Clone, PartialEq)]
pub struct Scene {
    /// The record's own DID, written by the `DBObj` base before
    /// `Scene::UnPack` reads anything.
    pub did: DataId,
    /// `0` is legal (`Scene::UnPack` allocates and stops).
    pub objects: Vec<ObjectDesc>,
}

impl Scene {
    /// Parse one Scene record from its stored bytes.
    ///
    /// The record must be consumed **exactly** and must satisfy §3.1's size
    /// law; both are errors rather than warnings, because a reader that is
    /// one field out still produces plausible floats.
    pub fn parse(b: &[u8]) -> Result<Scene> {
        let mut c = Cur { b, off: 0 };
        let did = DataId::new(c.u32()?);
        let n = c.u32()?;
        let want = SCENE_HEADER_BYTES + (n as usize) * OBJECT_DESC_BYTES;
        if b.len() != want {
            return Err(SceneError::Size {
                n,
                have: b.len(),
                want,
            });
        }
        let mut objects = Vec::with_capacity(n as usize);
        for _ in 0..n {
            objects.push(ObjectDesc::parse(&mut c)?);
        }
        if c.off != b.len() {
            return Err(SceneError::Surplus {
                consumed: c.off,
                have: b.len(),
            });
        }
        Ok(Scene { did, objects })
    }

    /// Re-encode to the stored form. Byte-exact for every retail record
    /// (gated by `dat-scene` over both archives).
    pub fn encode(&self) -> Vec<u8> {
        let mut out =
            Vec::with_capacity(SCENE_HEADER_BYTES + self.objects.len() * OBJECT_DESC_BYTES);
        out.extend_from_slice(&self.did.raw().to_le_bytes());
        out.extend_from_slice(&(self.objects.len() as u32).to_le_bytes());
        for o in &self.objects {
            o.encode(&mut out);
        }
        out
    }

    /// The entries the client actually places (§3.4 step 2 drops the rest).
    pub fn client_placed(&self) -> impl Iterator<Item = (usize, &ObjectDesc)> {
        self.objects
            .iter()
            .enumerate()
            .filter(|(_, o)| o.is_client_placed())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn desc(obj_id: u32, weenie: i32) -> ObjectDesc {
        ObjectDesc {
            obj_id,
            base_loc: Frame {
                origin: [1.5, -2.25, 0.0],
                quat: [1.0, 0.0, 0.0, 0.0],
            },
            freq: 0.728,
            displace_x: 8.52,
            displace_y: 2.16,
            min_scale: 0.3,
            max_scale: 0.8,
            max_rot: 324.1,
            min_slope: 0.7815,
            max_slope: 1.0,
            align: 0,
            orient: 0,
            weenie_obj: weenie,
        }
    }

    fn scene(n: usize) -> Scene {
        Scene {
            did: DataId::new(0x1200_0009),
            objects: (0..n).map(|i| desc(0x0200_02D3 + i as u32, 0)).collect(),
        }
    }

    #[test]
    fn round_trips_byte_exactly() {
        for n in [0usize, 1, 8] {
            let s = scene(n);
            let bytes = s.encode();
            assert_eq!(bytes.len(), SCENE_HEADER_BYTES + n * OBJECT_DESC_BYTES);
            let back = Scene::parse(&bytes).expect("parses");
            assert_eq!(back, s);
            assert_eq!(back.encode(), bytes, "re-encode is byte-exact");
        }
    }

    #[test]
    fn the_file_stride_is_0x4c_not_0x70() {
        // §4's trap, pinned as a number rather than a comment: the worked
        // record in §6 is 616 bytes for 8 objects.
        assert_eq!(OBJECT_DESC_BYTES, 0x4C);
        assert_eq!(SCENE_HEADER_BYTES + 8 * OBJECT_DESC_BYTES, 616);
        // And the memory stride would give a different, wrong answer.
        assert_ne!(SCENE_HEADER_BYTES + 8 * 0x70, 616);
    }

    #[test]
    fn a_zero_object_scene_is_legal() {
        let s = Scene {
            did: DataId::new(0x1200_0001),
            objects: Vec::new(),
        };
        let b = s.encode();
        assert_eq!(b.len(), 8);
        assert_eq!(Scene::parse(&b).expect("parses"), s);
    }

    #[test]
    fn a_record_whose_size_disagrees_with_its_count_is_refused() {
        // The failure this catches is a reader using the 0x70 memory stride:
        // the count says 2, the bytes say something else.
        let mut b = scene(2).encode();
        b.truncate(b.len() - 4);
        match Scene::parse(&b) {
            Err(SceneError::Size { n, want, have }) => {
                assert_eq!(n, 2);
                assert_eq!(want, 8 + 2 * 0x4C);
                assert_eq!(have, want - 4);
            }
            other => panic!("wanted a Size error, got {other:?}"),
        }
    }

    #[test]
    fn a_weenie_row_is_not_placed_and_has_no_did() {
        let w = desc(0x0000_04B1, 1);
        assert!(!w.is_client_placed());
        assert_eq!(w.did(), None, "a class number must never become a DataId");
        let p = desc(0x0200_02D3, 0);
        assert!(p.is_client_placed());
        assert_eq!(p.did(), Some(DataId::new(0x0200_02D3)));
    }

    #[test]
    fn client_placed_keeps_the_files_own_index() {
        // The index is the PRNG's `j` (§3.3.1), so it must be the index in the
        // FILE's array and not a position in the filtered list. Getting this
        // wrong re-rolls every object after the first weenie row.
        let s = Scene {
            did: DataId::new(0x1200_0002),
            objects: vec![desc(1, 1), desc(2, 0), desc(3, 1), desc(4, 0)],
        };
        let got: Vec<usize> = s.client_placed().map(|(j, _)| j).collect();
        assert_eq!(got, vec![1, 3]);
    }
}

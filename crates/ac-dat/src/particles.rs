//! The particle records — `dat/particles.md`: PARTICLE_EMITTER (`0x32`, DB
//! type `0x2A`, §3.1), PHYSICS_SCRIPT (`0x33`, `0x2B`, §3.2) and
//! PHYSICS_SCRIPT_TABLE (`0x34`, `0x2C`, §3.3). Every record of all three
//! families parses to exact consumption and re-encodes byte-exact (§6); the
//! `dat-particles` parity check runs that over the whole portal.
//!
//! What the client does with them is `render/particles.md` — the script
//! queue, the emitter as a hidden child object, the per-tick emit/move/kill —
//! and lives in the client crate. This file is the bytes.

use crate::animation::{parse_hook, put_hook, AnimError, AnimHook};
use crate::cursor::{Cur, Short};
use ac_types::DataId;

/// The DID range `MasterDBMap::InitDBTypeDef` registers for `.emt`.
pub const EMITTER_DID_LOW: u32 = 0x3200_0000;
pub const EMITTER_DID_HIGH: u32 = 0x3200_FFFF;
/// `.pes`.
pub const SCRIPT_DID_LOW: u32 = 0x3300_0000;
pub const SCRIPT_DID_HIGH: u32 = 0x3300_FFFF;
/// `.pet`.
pub const SCRIPT_TABLE_DID_LOW: u32 = 0x3400_0000;
pub const SCRIPT_TABLE_DID_HIGH: u32 = 0x3400_FFFF;

/// §3.1: every retail PARTICLE_EMITTER is exactly this long.
pub const EMITTER_RECORD_LEN: usize = 176;

#[derive(Debug, thiserror::Error)]
pub enum ParticleError {
    #[error("record truncated: need {need} bytes at offset {off}, record is {have}")]
    Truncated {
        off: usize,
        need: usize,
        have: usize,
    },
    #[error("record is {have} bytes, consumed {consumed}")]
    Surplus { consumed: usize, have: usize },
    #[error("PARTICLE_EMITTER is {have} bytes, not {EMITTER_RECORD_LEN}")]
    EmitterLength { have: usize },
    #[error("hook {index}: {source}")]
    Hook {
        index: usize,
        #[source]
        source: AnimError,
    },
}

impl From<Short> for ParticleError {
    fn from(e: Short) -> Self {
        ParticleError::Truncated {
            off: e.off,
            need: e.need,
            have: e.have,
        }
    }
}

pub type Result<T> = std::result::Result<T, ParticleError>;

/// `EmitterType` (§3.1 dword 2): bit 0 `BirthratePerSec_ET`, bit 1
/// `BirthratePerMeter_ET`. Nothing else ships.
pub const EMITTER_PER_SEC: u32 = 1;
pub const EMITTER_PER_METER: u32 = 2;

/// `ParticleType` (§3.1.1), the per-particle motion law.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u32)]
pub enum ParticleType {
    Still = 1,
    LocalVelocity = 2,
    ParabolicLVGA = 3,
    ParabolicLVGAGR = 4,
    Swarm = 5,
    Explode = 6,
    Implode = 7,
    ParabolicLVLA = 8,
    ParabolicLVLALR = 9,
    ParabolicGVGA = 10,
    ParabolicGVGAGR = 11,
    GlobalVelocity = 12,
}

impl ParticleType {
    pub fn from_u32(v: u32) -> Option<ParticleType> {
        Some(match v {
            1 => ParticleType::Still,
            2 => ParticleType::LocalVelocity,
            3 => ParticleType::ParabolicLVGA,
            4 => ParticleType::ParabolicLVGAGR,
            5 => ParticleType::Swarm,
            6 => ParticleType::Explode,
            7 => ParticleType::Implode,
            8 => ParticleType::ParabolicLVLA,
            9 => ParticleType::ParabolicLVLALR,
            10 => ParticleType::ParabolicGVGA,
            11 => ParticleType::ParabolicGVGAGR,
            12 => ParticleType::GlobalVelocity,
            _ => return None,
        })
    }
}

/// `ParticleEmitterInfo` — §3.1's 44 dwords, in the reader's store order.
#[derive(Debug, Clone, PartialEq)]
pub struct ParticleEmitterInfo {
    pub did: DataId,
    /// Dword 1: `Pack` writes 0, `UnPack` skips it; 0 in every retail record.
    pub reserved: u32,
    pub emitter_type: u32,
    pub particle_type: u32,
    /// The software-renderer sprite — the D3D client never reads it.
    pub gfxobj_id: u32,
    /// The sprite the particles draw with; **0 makes the emitter refuse to build**.
    pub hw_gfxobj_id: u32,
    /// PerSec: seconds between emissions; PerMeter: metres the emitter must move.
    pub birthrate: f64,
    pub max_particles: u32,
    pub initial_particles: u32,
    /// 0 = unlimited.
    pub total_particles: u32,
    /// 0 = unlimited.
    pub total_seconds: f64,
    pub lifespan: f64,
    pub lifespan_rand: f64,
    /// The emission plane's normal: the spawn offset is random in the plane ⟂ this.
    pub offset_dir: [f32; 3],
    pub min_offset: f32,
    pub max_offset: f32,
    pub a: [f32; 3],
    pub min_a: f32,
    pub max_a: f32,
    pub b: [f32; 3],
    pub min_b: f32,
    pub max_b: f32,
    pub c: [f32; 3],
    pub min_c: f32,
    pub max_c: f32,
    pub start_scale: f32,
    pub final_scale: f32,
    pub scale_rand: f32,
    /// 0 opaque … 1 invisible.
    pub start_trans: f32,
    pub final_trans: f32,
    pub trans_rand: f32,
    /// 1 = a live particle follows the parent's CURRENT frame; 0 = it keeps
    /// the frame captured at emission.
    pub is_parent_local: u32,
}

impl ParticleEmitterInfo {
    /// Parse one stored record — exactly [`EMITTER_RECORD_LEN`] bytes.
    pub fn parse(b: &[u8]) -> Result<Self> {
        if b.len() != EMITTER_RECORD_LEN {
            return Err(ParticleError::EmitterLength { have: b.len() });
        }
        let mut c = Cur { b, off: 0 };
        let did = DataId::new(c.u32()?);
        let reserved = c.u32()?;
        let r = ParticleEmitterInfo {
            did,
            reserved,
            emitter_type: c.u32()?,
            particle_type: c.u32()?,
            gfxobj_id: c.u32()?,
            hw_gfxobj_id: c.u32()?,
            birthrate: c.f64()?,
            max_particles: c.u32()?,
            initial_particles: c.u32()?,
            total_particles: c.u32()?,
            total_seconds: c.f64()?,
            lifespan: c.f64()?,
            lifespan_rand: c.f64()?,
            offset_dir: c.vec3()?,
            min_offset: c.f32()?,
            max_offset: c.f32()?,
            a: c.vec3()?,
            min_a: c.f32()?,
            max_a: c.f32()?,
            b: c.vec3()?,
            min_b: c.f32()?,
            max_b: c.f32()?,
            c: c.vec3()?,
            min_c: c.f32()?,
            max_c: c.f32()?,
            start_scale: c.f32()?,
            final_scale: c.f32()?,
            scale_rand: c.f32()?,
            start_trans: c.f32()?,
            final_trans: c.f32()?,
            trans_rand: c.f32()?,
            is_parent_local: c.u32()?,
        };
        if c.off != b.len() {
            return Err(ParticleError::Surplus {
                consumed: c.off,
                have: b.len(),
            });
        }
        Ok(r)
    }

    /// The record's bytes, as `Pack` writes them (the reserved dword as 0).
    pub fn encode(&self) -> Vec<u8> {
        let mut o = Vec::with_capacity(EMITTER_RECORD_LEN);
        let u = |o: &mut Vec<u8>, v: u32| o.extend_from_slice(&v.to_le_bytes());
        let f = |o: &mut Vec<u8>, v: f32| o.extend_from_slice(&v.to_le_bytes());
        let d = |o: &mut Vec<u8>, v: f64| o.extend_from_slice(&v.to_le_bytes());
        let v3 = |o: &mut Vec<u8>, v: [f32; 3]| {
            for x in v {
                o.extend_from_slice(&x.to_le_bytes());
            }
        };
        u(&mut o, self.did.raw());
        u(&mut o, self.reserved);
        u(&mut o, self.emitter_type);
        u(&mut o, self.particle_type);
        u(&mut o, self.gfxobj_id);
        u(&mut o, self.hw_gfxobj_id);
        d(&mut o, self.birthrate);
        u(&mut o, self.max_particles);
        u(&mut o, self.initial_particles);
        u(&mut o, self.total_particles);
        d(&mut o, self.total_seconds);
        d(&mut o, self.lifespan);
        d(&mut o, self.lifespan_rand);
        v3(&mut o, self.offset_dir);
        f(&mut o, self.min_offset);
        f(&mut o, self.max_offset);
        v3(&mut o, self.a);
        f(&mut o, self.min_a);
        f(&mut o, self.max_a);
        v3(&mut o, self.b);
        f(&mut o, self.min_b);
        f(&mut o, self.max_b);
        v3(&mut o, self.c);
        f(&mut o, self.min_c);
        f(&mut o, self.max_c);
        f(&mut o, self.start_scale);
        f(&mut o, self.final_scale);
        f(&mut o, self.scale_rand);
        f(&mut o, self.start_trans);
        f(&mut o, self.final_trans);
        f(&mut o, self.trans_rand);
        u(&mut o, self.is_parent_local);
        o
    }

    /// `ParticleEmitterInfo::InitEnd`'s `sorting_sphere` radius (§3.1, gate
    /// [A12]): `max(max_offset, max_a · lifespan)`; the centre is 0.
    pub fn sorting_sphere_radius(&self) -> f32 {
        self.max_offset.max(self.max_a * self.lifespan as f32)
    }

    /// `total_particles == 0 && total_seconds == 0.0` — never stops (`render/particles.md` §3.4).
    pub fn is_unlimited(&self) -> bool {
        self.total_particles == 0 && self.total_seconds == 0.0
    }

    pub fn particle_type(&self) -> Option<ParticleType> {
        ParticleType::from_u32(self.particle_type)
    }
}

/// One `{start_time, hook}` of a PHYSICS_SCRIPT (§3.2).
#[derive(Debug, Clone, PartialEq)]
pub struct ScriptHook {
    pub start_time: f64,
    pub hook: AnimHook,
}

/// `PhysicsScript` — §3.2's timed hook list, sorted by `start_time` in memory.
#[derive(Debug, Clone, PartialEq)]
pub struct PhysicsScript {
    pub did: DataId,
    /// Ascending `start_time` (`PhysicsScriptData::Sort`); ties keep file order.
    pub hooks: Vec<ScriptHook>,
}

impl PhysicsScript {
    pub fn parse(b: &[u8]) -> Result<Self> {
        let mut c = Cur { b, off: 0 };
        let did = DataId::new(c.u32()?);
        let n = c.u32()? as usize;
        let mut hooks = Vec::with_capacity(n.min(c.left() / 16));
        for i in 0..n {
            let start_time = c.f64()?;
            let hook = parse_hook(&mut c, 0, i).map_err(|e| ParticleError::Hook {
                index: i,
                source: e,
            })?;
            hooks.push(ScriptHook { start_time, hook });
        }
        if c.off != b.len() {
            return Err(ParticleError::Surplus {
                consumed: c.off,
                have: b.len(),
            });
        }
        // `qsort` with `PhysicsScriptData::Sort` (−1 iff a < b): retail files
        // are already ascending, so a stable sort reproduces the in-memory
        // order exactly.
        hooks.sort_by(|a, b| {
            a.start_time
                .partial_cmp(&b.start_time)
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        Ok(PhysicsScript { did, hooks })
    }

    /// The record's bytes, in the (already ascending) list order.
    pub fn encode(&self) -> Result<Vec<u8>> {
        let mut o = Vec::new();
        o.extend_from_slice(&self.did.raw().to_le_bytes());
        o.extend_from_slice(&(self.hooks.len() as u32).to_le_bytes());
        for (i, h) in self.hooks.iter().enumerate() {
            o.extend_from_slice(&h.start_time.to_le_bytes());
            put_hook(&mut o, &h.hook).map_err(|e| ParticleError::Hook {
                index: i,
                source: e,
            })?;
        }
        Ok(o)
    }

    /// §3.2: `length` = the LAST entry's `start_time` (0 for an empty script).
    pub fn length(&self) -> f64 {
        self.hooks.last().map_or(0.0, |h| h.start_time)
    }
}

/// One key's `{mod, script}` ladder of a PHYSICS_SCRIPT_TABLE (§3.3), in file order.
#[derive(Debug, Clone, PartialEq)]
pub struct ScriptAndMod {
    pub modifier: f32,
    pub script: DataId,
}

/// `PScriptType` — the two keys the client asks for **itself**, with no wire
/// involvement at all (§3.3; `world/portalspace.md` §8.1.2 step 2):
/// `CPhysicsObj::set_hidden` plays `PS_Hidden` going in and `PS_UnHide` coming out,
/// both at intensity **1.0**, the client's own constant. Off the player table
/// `0x34000004` they resolve to `0x33000331` and `0x3300032F` at every intensity.
/// (`0xF755 PlayScriptType` carries the wire's own type and intensity instead, and
/// retail sends neither of these two: 0 of 13,650,897 captured messages.)
pub const PS_HIDDEN: u32 = 0x76;
pub const PS_UNHIDE: u32 = 0x75;

/// `PhysicsScriptTable` — `PScriptType` × intensity → script (§3.3).
#[derive(Debug, Clone, PartialEq)]
pub struct PhysicsScriptTable {
    pub did: DataId,
    /// `(key, ladder)` in file order; a duplicate key would be dropped on
    /// insert (none ships).
    pub keys: Vec<(u32, Vec<ScriptAndMod>)>,
}

impl PhysicsScriptTable {
    pub fn parse(b: &[u8]) -> Result<Self> {
        let mut c = Cur { b, off: 0 };
        let did = DataId::new(c.u32()?);
        let n = c.u32()? as usize;
        let mut keys = Vec::with_capacity(n.min(c.left() / 8));
        for _ in 0..n {
            let key = c.u32()?;
            let m = c.u32()? as usize;
            let mut ladder = Vec::with_capacity(m.min(c.left() / 8));
            for _ in 0..m {
                ladder.push(ScriptAndMod {
                    modifier: c.f32()?,
                    script: DataId::new(c.u32()?),
                });
            }
            keys.push((key, ladder));
        }
        if c.off != b.len() {
            return Err(ParticleError::Surplus {
                consumed: c.off,
                have: b.len(),
            });
        }
        Ok(PhysicsScriptTable { did, keys })
    }

    pub fn encode(&self) -> Vec<u8> {
        let mut o = Vec::new();
        o.extend_from_slice(&self.did.raw().to_le_bytes());
        o.extend_from_slice(&(self.keys.len() as u32).to_le_bytes());
        for (key, ladder) in &self.keys {
            o.extend_from_slice(&key.to_le_bytes());
            o.extend_from_slice(&(ladder.len() as u32).to_le_bytes());
            for e in ladder {
                o.extend_from_slice(&e.modifier.to_le_bytes());
                o.extend_from_slice(&e.script.raw().to_le_bytes());
            }
        }
        o
    }

    /// `PhysicsScriptTable::GetScript(type, mod)` (§3.3): the FIRST entry of
    /// that key whose `mod` ≥ the asked intensity, in file order; `None` when
    /// the key is absent or every `mod` is smaller (`INVALID_DID`).
    pub fn get_script(&self, key: u32, intensity: f32) -> Option<DataId> {
        let (_, ladder) = self.keys.iter().find(|(k, _)| *k == key)?;
        ladder
            .iter()
            .find(|e| e.modifier >= intensity)
            .map(|e| e.script)
    }
}

/// Whether a DID names one of the three families.
pub fn is_emitter_did(did: u32) -> bool {
    (EMITTER_DID_LOW..=EMITTER_DID_HIGH).contains(&did)
}
pub fn is_script_did(did: u32) -> bool {
    (SCRIPT_DID_LOW..=SCRIPT_DID_HIGH).contains(&did)
}
pub fn is_script_table_did(did: u32) -> bool {
    (SCRIPT_TABLE_DID_LOW..=SCRIPT_TABLE_DID_HIGH).contains(&did)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A hand-built emitter round-trips, and the derived radius is §3.1's.
    #[test]
    fn emitter_round_trips_and_derives_its_sphere() {
        let mut e = ParticleEmitterInfo {
            did: DataId::new(0x3200_02CD),
            reserved: 0,
            emitter_type: EMITTER_PER_SEC,
            particle_type: 9,
            gfxobj_id: 0,
            hw_gfxobj_id: 0x0100_16C8,
            birthrate: 1.0 / 6.0,
            max_particles: 12,
            initial_particles: 0,
            total_particles: 0,
            total_seconds: 0.0,
            lifespan: 2.0,
            lifespan_rand: 0.0,
            offset_dir: [0.0, -0.9988, 0.0499],
            min_offset: 0.0,
            max_offset: 0.1,
            a: [0.0, 0.2, 0.0],
            min_a: 0.7,
            max_a: 1.5,
            b: [0.0; 3],
            min_b: 0.0,
            max_b: 0.0,
            c: [0.0, -0.5, 0.0],
            min_c: 0.5,
            max_c: 1.5,
            start_scale: 5.0,
            final_scale: 0.1,
            scale_rand: 0.2,
            start_trans: 1.0,
            final_trans: 0.4,
            trans_rand: 0.0,
            is_parent_local: 0,
        };
        let bytes = e.encode();
        assert_eq!(bytes.len(), EMITTER_RECORD_LEN);
        let back = ParticleEmitterInfo::parse(&bytes).unwrap();
        assert_eq!(back, e);
        assert!(e.is_unlimited());
        assert_eq!(e.particle_type(), Some(ParticleType::ParabolicLVLALR));
        // max(max_offset, max_a · lifespan) = max(0.1, 3.0).
        assert_eq!(e.sorting_sphere_radius(), 3.0);
        e.total_particles = 5;
        assert!(!e.is_unlimited());
        assert!(matches!(
            ParticleEmitterInfo::parse(&bytes[..100]),
            Err(ParticleError::EmitterLength { have: 100 })
        ));
    }

    /// The table's pick is the FIRST entry with `mod >= intensity`, in file
    /// order, and `None` when the key is absent or every mod is smaller.
    #[test]
    fn the_table_picks_the_first_mod_at_or_above() {
        let t = PhysicsScriptTable {
            did: DataId::new(0x3400_0004),
            keys: vec![(
                0x76,
                vec![
                    ScriptAndMod {
                        modifier: 0.5,
                        script: DataId::new(0x3300_0001),
                    },
                    ScriptAndMod {
                        modifier: 1.0,
                        script: DataId::new(0x3300_0331),
                    },
                ],
            )],
        };
        assert_eq!(t.get_script(0x76, 1.0), Some(DataId::new(0x3300_0331)));
        assert_eq!(t.get_script(0x76, 0.2), Some(DataId::new(0x3300_0001)));
        assert_eq!(t.get_script(0x76, 1.5), None);
        assert_eq!(t.get_script(0x52, 1.0), None);
        let back = PhysicsScriptTable::parse(&t.encode()).unwrap();
        assert_eq!(back, t);
    }
}

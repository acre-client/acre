//! CONTRACT_TABLE `0x0E00001D` — `ui/contracts.md` §6 (A·R344): every text the Quest
//! panel's Contracts tab shows about a contract, except its stage and two timers.
//!
//! One record: the did, a `PackableHashTable` header (count in the low 16 bits, table
//! size in the high 16), then `count × {key, CContract}`. A `CContract` is `version`,
//! `contract_id`, eleven 8-bit PStrings and three Positions. The strings are kept as
//! their stored bytes; widening is the caller's (`dat/stringtable.md`). Parsed to exact
//! consumption (the 2015 set: 322 contracts, 97,244 bytes).

use crate::cursor::{Cur, Short};
use ac_types::DataId;
use std::collections::HashMap;

/// `dat/dataid.md`: `CONTRACT_TABLE` (`0x10000010`) → this record.
pub const CONTRACT_TABLE_DID: DataId = DataId(0x0E00_001D);

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum ContractTableError {
    #[error("CONTRACT_TABLE: record is {found}, expected {expected}")]
    WrongDataId { found: DataId, expected: DataId },
    #[error("CONTRACT_TABLE: short record -- {need} bytes at {off} of {have}")]
    Short {
        off: usize,
        need: usize,
        have: usize,
    },
    #[error("CONTRACT_TABLE: non-zero string pad {pad:#04x} after the string at {off}")]
    NonZeroPad { off: usize, pad: u8 },
    #[error("CONTRACT_TABLE: {consumed} bytes consumed of {have} -- the record must be exact")]
    Surplus { consumed: usize, have: usize },
}

type Result<T> = std::result::Result<T, ContractTableError>;

fn short(s: Short) -> ContractTableError {
    ContractTableError::Short {
        off: s.off,
        need: s.need,
        have: s.have,
    }
}

/// A §6 Position: the objcell id, the origin and the quaternion (w, x, y, z) — 32 bytes.
/// The tab reads only the cell (`ui/contracts.md` §5.6).
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct ContractPosition {
    pub objcell_id: u32,
    pub origin: [f32; 3],
    pub orientation: [f32; 4],
}

/// `CContract` (§6). Strings are the stored 8-bit bytes.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Contract {
    pub version: u32,
    pub contract_id: u32,
    pub name: Vec<u8>,
    pub description: Vec<u8>,
    pub description_progress: Vec<u8>,
    pub name_npc_start: Vec<u8>,
    pub name_npc_end: Vec<u8>,
    pub questflag_stamped: Vec<u8>,
    pub questflag_started: Vec<u8>,
    pub questflag_finished: Vec<u8>,
    pub questflag_progress: Vec<u8>,
    pub questflag_timer: Vec<u8>,
    pub questflag_repeat_time: Vec<u8>,
    pub location_npc_start: ContractPosition,
    pub location_npc_end: ContractPosition,
    pub location_quest_area: ContractPosition,
}

/// The whole table, keyed by contract id.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ContractTable {
    pub table_size: u16,
    pub contracts: HashMap<u32, Contract>,
}

impl ContractTable {
    pub fn parse(b: &[u8]) -> Result<ContractTable> {
        let mut c = Cur { b, off: 0 };
        let did = DataId(c.u32().map_err(short)?);
        if did != CONTRACT_TABLE_DID {
            return Err(ContractTableError::WrongDataId {
                found: did,
                expected: CONTRACT_TABLE_DID,
            });
        }
        let header = c.u32().map_err(short)?;
        let count = header & 0xFFFF;
        let mut contracts = HashMap::with_capacity(count as usize);
        for _ in 0..count {
            let key = c.u32().map_err(short)?;
            contracts.insert(key, contract(&mut c)?);
        }
        if c.off != b.len() {
            return Err(ContractTableError::Surplus {
                consumed: c.off,
                have: b.len(),
            });
        }
        Ok(ContractTable {
            table_size: (header >> 16) as u16,
            contracts,
        })
    }

    pub fn get(&self, id: u32) -> Option<&Contract> {
        self.contracts.get(&id)
    }
}

fn contract(c: &mut Cur) -> Result<Contract> {
    let version = c.u32().map_err(short)?;
    let contract_id = c.u32().map_err(short)?;
    let mut s = || pstring(c);
    let (name, description, description_progress) = (s()?, s()?, s()?);
    let (name_npc_start, name_npc_end) = (s()?, s()?);
    let (questflag_stamped, questflag_started, questflag_finished, questflag_progress) =
        (s()?, s()?, s()?, s()?);
    let (questflag_timer, questflag_repeat_time) = (s()?, s()?);
    Ok(Contract {
        version,
        contract_id,
        name,
        description,
        description_progress,
        name_npc_start,
        name_npc_end,
        questflag_stamped,
        questflag_started,
        questflag_finished,
        questflag_progress,
        questflag_timer,
        questflag_repeat_time,
        location_npc_start: position(c)?,
        location_npc_end: position(c)?,
        location_quest_area: position(c)?,
    })
}

fn position(c: &mut Cur) -> Result<ContractPosition> {
    let objcell_id = c.u32().map_err(short)?;
    let origin = c.vec3().map_err(short)?;
    let mut q = [0f32; 4];
    for v in &mut q {
        *v = c.f32().map_err(short)?;
    }
    Ok(ContractPosition {
        objcell_id,
        origin,
        orientation: q,
    })
}

/// §6's PString: a `u16` length (`0xFFFF` escaping to a `u32`), the bytes, a zero pad to 4.
fn pstring(c: &mut Cur) -> Result<Vec<u8>> {
    let start = c.off;
    let short_len = c.u16().map_err(short)?;
    let len = if short_len == 0xFFFF {
        c.u32().map_err(short)? as usize
    } else {
        short_len as usize
    };
    let bytes = c.take(len).map_err(short)?.to_vec();
    let pad = (4 - c.off % 4) % 4;
    for &p in c.take(pad).map_err(short)? {
        if p != 0 {
            return Err(ContractTableError::NonZeroPad { off: start, pad: p });
        }
    }
    Ok(bytes)
}

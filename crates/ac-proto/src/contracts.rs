//! The contract band — `ui/contracts.md` §3 (A·R344): `0x0314
//! SendClientContractTrackerTable` and `0x0315 SendClientContractTracker`, both
//! `0xF7B0` game events (`net/messages-inbound.md` §3.25). The one send, `0x0316
//! AbandonContract {u32 contract_id}`, is [`crate::outbound::ActionPayload::AbandonContract`].
//!
//! - **`0x0314` replaces the whole set** (§4.1): a `PackableHashTable<ulong,
//!   CContractTracker>` — a header word (count in the low 16 bits, table size in the
//!   high 16), then `count × {key, CContractTracker}`. A table size of 0 accepts only
//!   count 0; a size or count above 0x10000 is refused (§3.2).
//! - **`0x0315` is one record, a delete flag and a display flag** (§3.3). Retail sends
//!   48 bytes and the client reads 36: the 12 trailing bytes are UNKNOWN (§10 item 2),
//!   so they are kept verbatim ([`ContractEvent::Tracker::trailing`]) and read by nothing.

use crate::inbound::GAME_EVENT_MAGIC;
use crate::wire::{CodecError, Reader, Writer};

/// The band's opcodes.
pub mod opcode {
    /// Inbound — the whole contract table, at login.
    pub const SEND_CLIENT_CONTRACT_TRACKER_TABLE: u32 = 0x0314;
    /// Inbound — one contract.
    pub const SEND_CLIENT_CONTRACT_TRACKER: u32 = 0x0315;
    /// Outbound — `CM_Social::Event_AbandonContract`, a 16-byte `0xF7B1` GameAction.
    pub const ABANDON_CONTRACT: u32 = 0x0316;
}

/// `CContractTracker` — the 28-byte wire record (§3.1). Both times are RELATIVE: seconds
/// left at the moment of sending; the client makes them absolute with its receipt stamp.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ContractTracker {
    /// 0 in every retail record.
    pub version: u32,
    /// The CONTRACT_TABLE key (`0x0E00001D`, §6).
    pub contract_id: u32,
    /// 1 offered / available, 2 in progress, 3 done, ≥ 4 counted progress (§5.3).
    pub stage: u32,
    /// Seconds left on the contract timer when sent (§5.7).
    pub time_when_done: f64,
    /// Seconds until a done contract repeats, when sent (§5.3).
    pub time_when_repeats: f64,
}

impl ContractTracker {
    /// `CContractTracker::UnPack` — refuses fewer than 0x1C bytes (the reader's truncation).
    pub fn read(r: &mut Reader<'_>) -> Result<ContractTracker, CodecError> {
        Ok(ContractTracker {
            version: r.u32()?,
            contract_id: r.u32()?,
            stage: r.u32()?,
            time_when_done: r.f64()?,
            time_when_repeats: r.f64()?,
        })
    }

    pub fn write(&self, w: &mut Writer) {
        w.u32(self.version);
        w.u32(self.contract_id);
        w.u32(self.stage);
        w.f64(self.time_when_done);
        w.f64(self.time_when_repeats);
    }
}

/// One of the two inbound contract messages.
#[derive(Debug, Clone, PartialEq)]
pub enum ContractEvent {
    /// `0x0314` — the whole table (§3.2). `table_size` is the header's high half (always
    /// 32 in retail), kept so a re-encode is byte-exact.
    Table {
        table_size: u16,
        entries: Vec<(u32, ContractTracker)>,
    },
    /// `0x0315` — one contract (§3.3). `delete` ≠ 0 means "remove if held, else ADD"
    /// (§4.2); `display` reaches nothing (§4.3).
    Tracker {
        tracker: ContractTracker,
        delete: u32,
        display: u32,
        /// Retail's 12 trailing bytes. [DERIVED — kept verbatim and read by nothing, as the
        /// client ignores them (§3.3); their meaning is UNKNOWN (§10 item 2).]
        trailing: Vec<u8>,
    },
}

impl ContractEvent {
    pub fn opcode(&self) -> u32 {
        match self {
            ContractEvent::Table { .. } => opcode::SEND_CLIENT_CONTRACT_TRACKER_TABLE,
            ContractEvent::Tracker { .. } => opcode::SEND_CLIENT_CONTRACT_TRACKER,
        }
    }
}

/// One complete inbound contract blob: the 12-byte `WOrderHdr`, the opcode, the payload.
#[derive(Debug, Clone, PartialEq)]
pub struct ContractEventMessage {
    pub iid: u32,
    pub sequence: u32,
    pub event: ContractEvent,
}

impl ContractEventMessage {
    /// `None` when the blob is not a wrapped `0x0314` / `0x0315`; `Some(Err)` when it is
    /// one and does not read. `0x0314` must read exactly; `0x0315` tolerates its tail.
    pub fn decode(blob: &[u8]) -> Option<Result<ContractEventMessage, CodecError>> {
        if blob.len() < 16 {
            return None;
        }
        let lead = u32::from_le_bytes(blob[0..4].try_into().expect("len >= 16"));
        let op = u32::from_le_bytes(blob[12..16].try_into().expect("len >= 16"));
        if lead != GAME_EVENT_MAGIC
            || !(op == opcode::SEND_CLIENT_CONTRACT_TRACKER_TABLE
                || op == opcode::SEND_CLIENT_CONTRACT_TRACKER)
        {
            return None;
        }
        let read = |mut r: Reader| -> Result<ContractEventMessage, CodecError> {
            let _magic = r.u32()?;
            let iid = r.u32()?;
            let sequence = r.u32()?;
            let _op = r.u32()?;
            let event = if op == opcode::SEND_CLIENT_CONTRACT_TRACKER_TABLE {
                let header = r.u32()?;
                let count = header & 0xFFFF;
                let table_size = (header >> 16) as u16;
                if table_size == 0 && count != 0 {
                    return Err(CodecError::Unsupported {
                        what: "a contract table of size 0 with entries (§3.2 refuses it)",
                    });
                }
                let mut entries = Vec::with_capacity(count as usize);
                for _ in 0..count {
                    let key = r.u32()?;
                    entries.push((key, ContractTracker::read(&mut r)?));
                }
                r.finish()?;
                ContractEvent::Table {
                    table_size,
                    entries,
                }
            } else {
                let tracker = ContractTracker::read(&mut r)?;
                let delete = r.u32()?;
                let display = r.u32()?;
                ContractEvent::Tracker {
                    tracker,
                    delete,
                    display,
                    trailing: r.rest().to_vec(),
                }
            };
            Ok(ContractEventMessage {
                iid,
                sequence,
                event,
            })
        };
        Some(read(Reader::new(blob)))
    }

    /// The mirror of [`ContractEventMessage::decode`].
    pub fn encode(&self) -> Vec<u8> {
        let mut w = Writer::new();
        w.u32(GAME_EVENT_MAGIC);
        w.u32(self.iid);
        w.u32(self.sequence);
        w.u32(self.event.opcode());
        match &self.event {
            ContractEvent::Table {
                table_size,
                entries,
            } => {
                w.u32((u32::from(*table_size) << 16) | entries.len() as u32);
                for (k, t) in entries {
                    w.u32(*k);
                    t.write(&mut w);
                }
            }
            ContractEvent::Tracker {
                tracker,
                delete,
                display,
                trailing,
            } => {
                tracker.write(&mut w);
                w.u32(*delete);
                w.u32(*display);
                w.bytes(trailing);
            }
        }
        w.into_inner()
    }
}

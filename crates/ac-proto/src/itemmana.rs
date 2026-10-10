//! `0x0264 QueryItemManaResponse` (`net/messages-inbound.md` §3.9, A·R221) — the
//! item twin of `0x01C0 UpdateHealth`: the answer to `0x0263 QueryItemMana`
//! (`messages-outbound.md` §3.9.6).
//!
//! `CM_Item::DispatchUI_QueryItemManaResponse` reads three words after the
//! `0xF7B0` wrapper — `{u32 object, f32 fraction, u32 success}`, 28 bytes whole —
//! and `ClientUISystem::Handle_Item__QueryItemManaResponse` forwards
//! `(object, fraction, success ≠ 0)` to `CM_Item::SendNotice_UpdateItemMana`.
//! `success` is 0 or 1 in the fast retail sample, and every `success` 0 carries
//! fraction 0.0 (2,420 of 2,420). What the toolbar does with it is
//! `ui/panels.md` §6.1.2.

use crate::inbound::GAME_EVENT_MAGIC;
use crate::wire::{CodecError, Reader, Writer};

/// The game-event opcode.
pub const QUERY_ITEM_MANA_RESPONSE: u32 = 0x0264;

/// One decoded `0x0264`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct QueryItemManaResponse {
    /// The `WOrderHdr` `(iid, sequence)`, kept so a re-encode is byte-exact.
    pub header: (u32, u32),
    pub object: u32,
    /// The item's mana fraction, `[0, 1]` when `success` is 1.
    pub fraction: f32,
    /// The wire word verbatim; the notice carries `success != 0`.
    pub success: u32,
}

impl QueryItemManaResponse {
    /// `None` when the blob is not a wrapped `0x0264` — the caller's other q9
    /// decoders get it; `Some(Err)` when it is one and does not read exactly.
    pub fn decode(blob: &[u8]) -> Option<Result<QueryItemManaResponse, CodecError>> {
        if blob.len() < 16 {
            return None;
        }
        let lead = u32::from_le_bytes(blob[0..4].try_into().expect("len >= 16"));
        let op = u32::from_le_bytes(blob[12..16].try_into().expect("len >= 16"));
        if lead != GAME_EVENT_MAGIC || op != QUERY_ITEM_MANA_RESPONSE {
            return None;
        }
        let read = |mut r: Reader| -> Result<QueryItemManaResponse, CodecError> {
            let _magic = r.u32()?;
            let iid = r.u32()?;
            let seq = r.u32()?;
            let _op = r.u32()?;
            let m = QueryItemManaResponse {
                header: (iid, seq),
                object: r.u32()?,
                fraction: r.f32()?,
                success: r.u32()?,
            };
            r.finish()?;
            Ok(m)
        };
        Some(read(Reader::new(blob)))
    }

    /// The mirror of [`QueryItemManaResponse::decode`].
    pub fn encode(&self) -> Vec<u8> {
        let mut w = Writer::new();
        w.u32(GAME_EVENT_MAGIC);
        w.u32(self.header.0);
        w.u32(self.header.1);
        w.u32(QUERY_ITEM_MANA_RESPONSE);
        w.u32(self.object);
        w.f32(self.fraction);
        w.u32(self.success);
        w.into_inner()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_28_byte_answer_round_trips_and_other_events_pass() {
        let m = QueryItemManaResponse {
            header: (0x5000_006D, 7),
            object: 0x8000_B4BD,
            fraction: 0.25,
            success: 1,
        };
        let bytes = m.encode();
        assert_eq!(bytes.len(), 28, "§3.9: 28 B");
        assert_eq!(QueryItemManaResponse::decode(&bytes), Some(Ok(m)));
        // An UpdateHealth (0x01C0) is not ours.
        let mut other = bytes.clone();
        other[12..16].copy_from_slice(&0x01C0u32.to_le_bytes());
        assert_eq!(QueryItemManaResponse::decode(&other), None);
        // A trailing word is an error, not a pass.
        let mut long = bytes;
        long.extend_from_slice(&[0; 4]);
        assert!(matches!(QueryItemManaResponse::decode(&long), Some(Err(_))));
    }
}

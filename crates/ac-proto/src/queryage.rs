//! `0x01C3 QueryAgeResponse` (`net/messages-inbound.md` §3.24, A·R313) — the answer to
//! `0x01C2 QueryAge` (`@age`). A `0xF7B0` game event on the `CM_Character` band carrying
//! two `String`s `{name, age}`: `name` is empty when the age is the asker's own, and `age`
//! is the server's played-time text, printed verbatim (`ui/chat.md` §3.10.1).

use crate::inbound::GAME_EVENT_MAGIC;
use crate::wire::{CodecError, PString, Reader, Writer};

pub const QUERY_AGE_RESPONSE: u32 = 0x01C3;

#[derive(Debug, Clone, PartialEq)]
pub struct QueryAgeResponse {
    /// The `WOrderHdr`'s object id and sequence.
    pub header: (u32, u32),
    pub name: PString,
    pub age: PString,
}

impl QueryAgeResponse {
    /// `None` when the blob is not a wrapped `0x01C3`; otherwise the exact-consumption read.
    pub fn decode(blob: &[u8]) -> Option<Result<QueryAgeResponse, CodecError>> {
        if blob.len() < 16 {
            return None;
        }
        let lead = u32::from_le_bytes(blob[0..4].try_into().expect("len >= 16"));
        let op = u32::from_le_bytes(blob[12..16].try_into().expect("len >= 16"));
        if lead != GAME_EVENT_MAGIC || op != QUERY_AGE_RESPONSE {
            return None;
        }
        let read = |mut r: Reader| -> Result<QueryAgeResponse, CodecError> {
            let _magic = r.u32()?;
            let iid = r.u32()?;
            let seq = r.u32()?;
            let _op = r.u32()?;
            let m = QueryAgeResponse {
                header: (iid, seq),
                name: r.pstring()?,
                age: r.pstring()?,
            };
            r.finish()?;
            Ok(m)
        };
        Some(read(Reader::new(blob)))
    }

    pub fn encode(&self) -> Vec<u8> {
        let mut w = Writer::new();
        w.u32(GAME_EVENT_MAGIC);
        w.u32(self.header.0);
        w.u32(self.header.1);
        w.u32(QUERY_AGE_RESPONSE);
        w.pstring(&self.name);
        w.pstring(&self.age);
        w.into_inner()
    }
}

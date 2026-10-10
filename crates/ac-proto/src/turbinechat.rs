//! `0xF7DE` — the Turbine-chat frame, both directions (`net/messages-inbound.md`
//! §3.13.12, `net/messages-outbound.md` §3.12.11, A·R239).
//!
//! Retail hands the bytes after `{u32 0xF7DE, u32 L}` to `chatclient.dll`; this client
//! has no DLL and speaks the DLL's grammar itself (`ui/chat.md` §3.12 step 1). The
//! grammar is its own archive, **not** the AC1 one:
//!
//! - `u32` — little-endian, **no alignment padding** (a `u32` after a string sits at
//!   whatever offset the string left);
//! - `count` — a packed unsigned of 1, 2 or 4 bytes ([`read_count`] / [`write_count`]);
//! - `wstr` — a `count` of UTF-16LE code units, then exactly `2 × count` bytes, no
//!   terminator, no padding;
//! - `bytes(n)` — `n` raw bytes, `n` from the `u32` before it.
//!
//! The frame is seven `u32` (`blob_type`, `dispatch`, `h2`…`h6`), a `u32 size`, and
//! `size` body bytes. Neither side checks exact consumption: residue after the body, or
//! after a body's last field, is ignored (§3.13.12.1), so nothing here calls
//! [`Reader::finish`].
//!
//! `xref:` note carried by the spec: ACE's writer emits the two-byte count as the LE
//! `u16` `0x80 | (len << 8)`, right only below 256 units. This reader parses what the
//! bytes say.

use crate::wire::{CodecError, Reader, Writer};

/// The AC1 opcode that carries the frame, on queue 4.
pub const OPCODE: u32 = 0xF7DE;

/// `blob_type` 1 — an EVENT (server → client).
pub const BLOB_EVENT: u32 = 1;
/// `blob_type` 3 — a REQUEST (the client's only outbound; dropped inbound).
pub const BLOB_REQUEST: u32 = 3;
/// `blob_type` 5 — a RESPONSE to a request.
pub const BLOB_RESPONSE: u32 = 5;

/// EVENT dispatch 1 — *SendToRoom*.
pub const EVENT_SEND_TO_ROOM: u32 = 1;
/// REQUEST/RESPONSE dispatch 1 — *SendToRoomByName* (acclient never sends it).
pub const REQ_SEND_TO_ROOM_BY_NAME: u32 = 1;
/// REQUEST/RESPONSE dispatch 2 — *SendToRoomByID*.
pub const REQ_SEND_TO_ROOM_BY_ID: u32 = 2;

/// `TurbineChatBlob`'s size: `{u32 target_id, u32 hresult, u32 chat_type}`.
pub const CHAT_BLOB_SIZE: u32 = 12;

/// The packed count (`0x15A0`): `b & 0x80` clear → `b`; else a second byte `c`;
/// `b & 0x40` clear → `((b & 0x7F) << 8) | c`; else a LE `u16` `w` →
/// `(((b & 0x3F) << 8) | c) << 16 | w`.
pub fn read_count(r: &mut Reader<'_>) -> Result<u32, CodecError> {
    let b = u32::from(r.u8()?);
    if b & 0x80 == 0 {
        return Ok(b);
    }
    let c = u32::from(r.u8()?);
    if b & 0x40 == 0 {
        return Ok(((b & 0x7F) << 8) | c);
    }
    let w = u32::from(r.u16()?);
    Ok(((((b & 0x3F) << 8) | c) << 16) | w)
}

/// The packed count's writer: `v < 0x80` → 1 byte; `v < 0x4000` → `0x80 | (v >> 8)`,
/// `v & 0xFF`; otherwise `0xC0 | (v >> 24)`, `(v >> 16) & 0xFF`, then `v & 0xFFFF` as
/// a LE `u16`.
pub fn write_count(w: &mut Writer, v: u32) {
    if v < 0x80 {
        w.u8(v as u8);
    } else if v < 0x4000 {
        w.u8(0x80 | (v >> 8) as u8);
        w.u8((v & 0xFF) as u8);
    } else {
        w.u8(0xC0 | (v >> 24) as u8);
        w.u8(((v >> 16) & 0xFF) as u8);
        w.u16((v & 0xFFFF) as u16);
    }
}

/// `wstr` (`0x1B00`): a count of UTF-16 code units, then the units. Kept as units —
/// the wire makes no promise that they pair up.
pub fn read_wstr(r: &mut Reader<'_>) -> Result<Vec<u16>, CodecError> {
    let n = read_count(r)? as usize;
    let bytes = r.bytes(n.checked_mul(2).ok_or(CodecError::Truncated {
        at: r.pos(),
        need: usize::MAX,
        have: r.remaining(),
    })?)?;
    Ok(bytes
        .chunks_exact(2)
        .map(|p| u16::from_le_bytes([p[0], p[1]]))
        .collect())
}

pub fn write_wstr(w: &mut Writer, units: &[u16]) {
    write_count(w, units.len() as u32);
    for u in units {
        w.u16(*u);
    }
}

/// The nine-field frame (§3.13.12.1). `h` is `h2`…`h6`: read and carried, never used
/// (their meaning is `[UNKNOWN]`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Frame {
    pub blob_type: u32,
    pub dispatch: u32,
    pub h: [u32; 5],
    pub body: Vec<u8>,
}

impl Frame {
    /// Frame parse `0x33F0`: header `0x1BD0` (seven `u32`), body `0x1400` (`u32` +
    /// bytes). Residue after the body is ignored.
    ///
    /// **`size` is read, not enforced against what arrived** (item CH13): the DLL's
    /// archive is `L` bytes long by `ProcessLogonEventQueue`'s account (§3.13.12.1 —
    /// `L` is never compared with the blob), so `bytes(size)` is bounded by `L`, not by
    /// the bytes that came. ace-vanilla puts `+8` on BOTH `L` and `size`; the body
    /// fields end inside the data. Ours takes the body as the `size` bytes that
    /// arrived; a body FIELD that runs past them is still a parse failure (retail
    /// would read whatever lies past the blob — CH11's map).
    pub fn read(r: &mut Reader<'_>) -> Result<Frame, CodecError> {
        let blob_type = r.u32()?;
        let dispatch = r.u32()?;
        let mut h = [0u32; 5];
        for v in &mut h {
            *v = r.u32()?;
        }
        let size = r.u32()? as usize;
        let body = r.bytes(size.min(r.remaining()))?.to_vec();
        Ok(Frame {
            blob_type,
            dispatch,
            h,
            body,
        })
    }

    pub fn write(&self, w: &mut Writer) {
        w.u32(self.blob_type);
        w.u32(self.dispatch);
        for v in self.h {
            w.u32(v);
        }
        w.u32(self.body.len() as u32);
        w.bytes(&self.body);
    }
}

/// EVENT 1/1 *SendToRoom* (§3.13.12.3), body `0x1FA0`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SendToRoom {
    pub room: u32,
    pub sender: Vec<u16>,
    pub text: Vec<u16>,
    /// The sender's `TurbineChatBlob`, verbatim (`extra_size` bytes; 12 in every
    /// corpus event).
    pub extra: Vec<u8>,
}

impl SendToRoom {
    pub fn read(r: &mut Reader<'_>) -> Result<SendToRoom, CodecError> {
        let room = r.u32()?;
        let sender = read_wstr(r)?;
        let text = read_wstr(r)?;
        let n = r.u32()? as usize;
        let extra = r.bytes(n)?.to_vec();
        Ok(SendToRoom {
            room,
            sender,
            text,
            extra,
        })
    }

    pub fn write(&self, w: &mut Writer) {
        w.u32(self.room);
        write_wstr(w, &self.sender);
        write_wstr(w, &self.text);
        w.u32(self.extra.len() as u32);
        w.bytes(&self.extra);
    }

    /// `extra`'s first dword — the SENDER's `m_targetID`, the one word `OnSendToRoom`
    /// reads (its squelch test). `None` for an `extra` shorter than a dword.
    pub fn sender_id(&self) -> Option<u32> {
        self.extra
            .get(..4)
            .map(|b| u32::from_le_bytes(b.try_into().expect("len 4")))
    }
}

/// RESPONSE 5/1, 5/2 (§3.13.12.4), body `0x12E0`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Response {
    pub context: u32,
    pub resp_type: u32,
    pub method: u32,
    pub hresult: u32,
}

impl Response {
    pub fn read(r: &mut Reader<'_>) -> Result<Response, CodecError> {
        Ok(Response {
            context: r.u32()?,
            resp_type: r.u32()?,
            method: r.u32()?,
            hresult: r.u32()?,
        })
    }

    pub fn write(&self, w: &mut Writer) {
        w.u32(self.context);
        w.u32(self.resp_type);
        w.u32(self.method);
        w.u32(self.hresult);
    }
}

/// REQUEST 3/2 *SendToRoomByID* (§3.12.11.2), body `0x39A0`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SendToRoomById {
    pub context: u32,
    pub req_type: u32,
    pub method: u32,
    pub room: u32,
    pub text: Vec<u16>,
    pub extra: Vec<u8>,
}

impl SendToRoomById {
    pub fn read(r: &mut Reader<'_>) -> Result<SendToRoomById, CodecError> {
        let context = r.u32()?;
        let req_type = r.u32()?;
        let method = r.u32()?;
        let room = r.u32()?;
        let text = read_wstr(r)?;
        let n = r.u32()? as usize;
        let extra = r.bytes(n)?.to_vec();
        Ok(SendToRoomById {
            context,
            req_type,
            method,
            room,
            text,
            extra,
        })
    }

    pub fn write(&self, w: &mut Writer) {
        w.u32(self.context);
        w.u32(self.req_type);
        w.u32(self.method);
        w.u32(self.room);
        write_wstr(w, &self.text);
        w.u32(self.extra.len() as u32);
        w.bytes(&self.extra);
    }
}

/// What one inbound `0xF7DE` is, after IChatClient `+0x0C`'s dispatch (§3.13.12.2).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Inbound {
    /// EVENT 1/1 — deliver to `OnSendToRoom`.
    SendToRoom {
        frame_h: [u32; 5],
        event: SendToRoom,
    },
    /// RESPONSE 5/1 or 5/2 — complete the pending request by `context`.
    Response {
        dispatch: u32,
        frame_h: [u32; 5],
        response: Response,
    },
    /// Dropped with nothing done: an EVENT of another dispatch (ignored, success), a
    /// REQUEST from the server (the client answers none), a `blob_type` outside
    /// `{1, 3, 5}`, or a RESPONSE whose dispatch is neither 1 nor 2.
    Ignored { blob_type: u32, dispatch: u32 },
}

/// The frame's blob — the `L` bytes after `{u32 0xF7DE, u32 L}` — through the
/// dispatch. An `Err` is the frame (or a body) failing to parse: retail returns
/// `E_INVALIDARG` / `E_UNEXPECTED` and nothing else happens.
pub fn decode_frame(blob: &[u8]) -> Result<Inbound, CodecError> {
    let frame = Frame::read(&mut Reader::new(blob))?;
    let mut r = Reader::new(&frame.body);
    Ok(match (frame.blob_type, frame.dispatch) {
        (BLOB_EVENT, EVENT_SEND_TO_ROOM) => Inbound::SendToRoom {
            frame_h: frame.h,
            event: SendToRoom::read(&mut r)?,
        },
        (BLOB_RESPONSE, REQ_SEND_TO_ROOM_BY_NAME | REQ_SEND_TO_ROOM_BY_ID) => Inbound::Response {
            dispatch: frame.dispatch,
            frame_h: frame.h,
            response: Response::read(&mut r)?,
        },
        (blob_type, dispatch) => Inbound::Ignored {
            blob_type,
            dispatch,
        },
    })
}

/// One whole AC1 message `{u32 0xF7DE, u32 L, L bytes}`: `None` when the leading
/// `u32` is not `0xF7DE`. `ProcessLogonEventQueue` checks only that the blob is ≥ 4
/// bytes before it reads `L`, and hands the DLL `(L, the pointer past it)`: nothing
/// compares `L` with the bytes that arrived, and the frame's own `size` bounds the
/// body (§3.13.12.1). So `L` is read and not enforced — the frame is parsed from the
/// bytes that follow it. (ace-vanilla's `L` is 8 more than the frame, item CH11; the
/// retail corpus's `L` always equals the payload.) A frame that runs past the bytes
/// that arrived is a parse failure here; retail would read past the blob.
pub fn decode(message: &[u8]) -> Option<Result<Inbound, CodecError>> {
    let mut r = Reader::new(message);
    if r.u32().ok()? != OPCODE {
        return None;
    }
    Some((|| {
        let _len = r.u32()?;
        decode_frame(r.rest())
    })())
}

/// The DLL's frame for one *SendToRoomByID* (§3.12.11.1 step 4 / §3.12.11.2):
/// header `{3, 2, 1, 0, 0, 0, 0}`, body `{context, 2, 2, room, text, 12, blob}` where
/// the blob is `{own id, 0, chat_type}`. The caller prepends `{0xF7DE, L}` and sends it
/// on queue 4.
pub fn send_to_room_by_id(
    context: u32,
    room: u32,
    text: &[u16],
    own_id: u32,
    chat_type: u32,
) -> Vec<u8> {
    let mut extra = Writer::new();
    extra.u32(own_id);
    extra.u32(0);
    extra.u32(chat_type);
    let req = SendToRoomById {
        context,
        req_type: REQ_SEND_TO_ROOM_BY_ID,
        method: 2,
        room,
        text: text.to_vec(),
        extra: extra.into_inner(),
    };
    let mut body = Writer::new();
    req.write(&mut body);
    let frame = Frame {
        blob_type: BLOB_REQUEST,
        dispatch: REQ_SEND_TO_ROOM_BY_ID,
        h: [1, 0, 0, 0, 0],
        body: body.into_inner(),
    };
    let mut w = Writer::new();
    frame.write(&mut w);
    w.into_inner()
}

//! The Turbine-chat client — the part of `chatclient.dll` a client without the DLL
//! keeps itself (`ui/chat.md` §1.11 step 5, §3.9, §3.12; `net/messages-outbound.md`
//! §3.12.11): the per-`IChatClient` context counter and the pending-request table the
//! RESPONSE completes.
//!
//! The rendering of an inbound room line is [`crate::ChatModel::receive_turbine`]; the
//! room ids are the chat model's `0x0295` tracker. This holds no room membership — the
//! server owns it (§3.12 step 3/4).

use std::collections::BTreeMap;

use ac_proto::turbinechat::{self, Response};

use crate::chat::Scroll;

/// A request the server has not answered yet: the room and text the DLL kept for the
/// result callback (`OnSendToRoomByIDResult` prints them).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pending {
    pub dispatch: u32,
    pub room: u32,
    pub text: Vec<u16>,
}

/// `IChatClient`'s request side.
#[derive(Debug, Clone, Default)]
pub struct TurbineClient {
    /// The last context id handed out — **pre-incremented**, so the first request is 1
    /// (`0x29E0`).
    context: u32,
    pending: BTreeMap<u32, Pending>,
}

impl TurbineClient {
    pub fn new() -> TurbineClient {
        TurbineClient::default()
    }

    /// IChatClient `+0x38` *SendToRoomByID* (§3.12.11.1 steps 3–4): the next context
    /// id, the request filed under it, and the DLL's frame (`{3, 2, 1, 0, 0, 0, 0}`
    /// then `{context, 2, 2, room, text, 12, {own id, 0, chat_type}}`). The caller wraps
    /// it as `{0xF7DE, L}` on queue 4. The text is widened to UTF-16 here.
    pub fn send_to_room_by_id(
        &mut self,
        room: u32,
        text: &str,
        own_id: u32,
        chat_type: u32,
    ) -> (u32, Vec<u8>) {
        self.context = self.context.wrapping_add(1);
        let units: Vec<u16> = text.encode_utf16().collect();
        let frame = turbinechat::send_to_room_by_id(self.context, room, &units, own_id, chat_type);
        self.pending.insert(
            self.context,
            Pending {
                dispatch: turbinechat::REQ_SEND_TO_ROOM_BY_ID,
                room,
                text: units,
            },
        );
        (self.context, frame)
    }

    /// RESPONSE 5/1, 5/2 (§3.13.12.4): find and **remove** the pending request by
    /// `context` (an unknown id is ignored), then the result sink by dispatch —
    /// dispatch 2 `OnSendToRoomByIDResult` prints `Failed to send text: [%ws] to room
    /// %X.\n` (the request's text, then its room id; type 0) **only when `hresult ≠
    /// 0`**; dispatch 1 `OnSendToRoomByNameResult` is a no-op.
    pub fn complete(&mut self, dispatch: u32, response: &Response) -> Option<Scroll> {
        let pending = self.pending.remove(&response.context)?;
        if dispatch != turbinechat::REQ_SEND_TO_ROOM_BY_ID || response.hresult == 0 {
            return None;
        }
        let text = String::from_utf16_lossy(&pending.text);
        Some(Scroll::server(
            format!(
                "Failed to send text: [{text}] to room {:X}.\n",
                pending.room
            ),
            0,
        ))
    }

    /// The requests still waiting for their RESPONSE.
    pub fn pending(&self) -> &BTreeMap<u32, Pending> {
        &self.pending
    }
}

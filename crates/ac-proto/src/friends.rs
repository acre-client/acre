//! The friends band (`CM_Social`) — `specs/net/messages-inbound.md` §3.22 (`0x0021
//! FriendsUpdate`) and `specs/net/messages-outbound.md` §3.24 (`0x0018` / `0x0017` /
//! `0x0025`), A·R253. Both directions of one exchange, as [`crate::titles`] does: the
//! outbound three are answered only by the inbound one.
//!
//! - **The wire order is not the struct order.** `FriendData`'s name sits at `+8` but is
//!   read FOURTH — after `id`, `online`, `appear_offline` (§3.22).
//! - **`update_type` follows the list**, one word after the last entry; types 1–4 are
//!   read from the list's first entry only (the panel's business, `ui/panels.md` §6.30).
//! - **The add names the friend; the remove names the id**, and the clear names nothing.

use crate::wire::{CodecError, PString, Reader, Writer};

pub use crate::inbound::GAME_EVENT_MAGIC;

/// The band's opcodes, both directions.
pub mod opcode {
    /// Inbound, `0xF7B0`-wrapped — the list, or one entry of it.
    pub const FRIENDS_UPDATE: u32 = 0x0021;
    /// Outbound `0xF7B1` GameActions on queue 3 (§3.24).
    pub const REMOVE_FRIEND: u32 = 0x0017;
    pub const ADD_FRIEND: u32 = 0x0018;
    pub const CLEAR_FRIENDS: u32 = 0x0025;
}

/// `0x0021`'s `update_type` word (§3.22): `2` and `3` are handled identically.
pub mod update_type {
    pub const FULL_LIST: u32 = 0;
    pub const ADDED: u32 = 1;
    pub const REMOVED: u32 = 2;
    pub const REMOVED_ALT: u32 = 3;
    pub const STATUS_CHANGED: u32 = 4;
}

/// One `FriendData` record, in WIRE order (§3.22).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FriendData {
    /// The friend's character id (`+4`).
    pub id: u32,
    /// Non-zero = online (`+0xC`).
    pub online: u32,
    /// Always 0 on the wire (`+0x10`).
    pub appear_offline: u32,
    /// §3.3's String (`+8`, read fourth).
    pub name: PString,
    /// `+0x24` — what retail does with it is §6.30 UNKNOWN (i); carried, never read.
    pub friends: Vec<u32>,
    /// `+0x38` — likewise.
    pub friend_of: Vec<u32>,
}

fn id_list(r: &mut Reader<'_>) -> Result<Vec<u32>, CodecError> {
    let n = r.u32()? as usize;
    if n > r.remaining() / 4 {
        return Err(CodecError::Truncated {
            at: r.pos(),
            need: n * 4,
            have: r.remaining(),
        });
    }
    (0..n).map(|_| r.u32()).collect()
}

impl FriendData {
    /// `FriendData::UnPack`: refuses fewer than 12 bytes, then id → online →
    /// appear_offline → name → the two id lists.
    pub fn read(r: &mut Reader<'_>) -> Result<FriendData, CodecError> {
        if r.remaining() < 12 {
            return Err(CodecError::Truncated {
                at: r.pos(),
                need: 12,
                have: r.remaining(),
            });
        }
        Ok(FriendData {
            id: r.u32()?,
            online: r.u32()?,
            appear_offline: r.u32()?,
            name: r.pstring()?,
            friends: id_list(r)?,
            friend_of: id_list(r)?,
        })
    }

    pub fn write(&self, w: &mut Writer) {
        w.u32(self.id);
        w.u32(self.online);
        w.u32(self.appear_offline);
        w.pstring(&self.name);
        for list in [&self.friends, &self.friend_of] {
            w.u32(list.len() as u32);
            for &id in list {
                w.u32(id);
            }
        }
    }
}

/// `0x0021 FriendsUpdate := count, FriendData × count, update_type`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FriendsUpdate {
    pub friends: Vec<FriendData>,
    pub update_type: u32,
}

/// One complete inbound `0x0021` blob: the 12-byte `WOrderHdr`, the opcode, the payload.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FriendsUpdateMessage {
    pub iid: u32,
    pub sequence: u32,
    pub update: FriendsUpdate,
}

impl FriendsUpdateMessage {
    /// Decode one reassembled queue-9 blob; `None` = not a `0x0021` game event.
    /// Exact consumption is the layout check.
    pub fn decode(blob: &[u8]) -> Option<Result<FriendsUpdateMessage, CodecError>> {
        if blob.len() < 16 {
            return None;
        }
        let word = |at: usize| u32::from_le_bytes(blob[at..at + 4].try_into().expect("len"));
        if word(0) != GAME_EVENT_MAGIC || word(12) != opcode::FRIENDS_UPDATE {
            return None;
        }
        let mut r = Reader::new(&blob[16..]);
        let go = || -> Result<FriendsUpdateMessage, CodecError> {
            let n = r.u32()? as usize;
            if n > r.remaining() / 12 {
                return Err(CodecError::Truncated {
                    at: r.pos(),
                    need: n * 12,
                    have: r.remaining(),
                });
            }
            let friends = (0..n)
                .map(|_| FriendData::read(&mut r))
                .collect::<Result<Vec<_>, _>>()?;
            let update_type = r.u32()?;
            r.finish()?;
            Ok(FriendsUpdateMessage {
                iid: word(4),
                sequence: word(8),
                update: FriendsUpdate {
                    friends,
                    update_type,
                },
            })
        };
        Some(go())
    }

    pub fn encode(&self) -> Vec<u8> {
        let mut w = Writer::new();
        w.u32(GAME_EVENT_MAGIC);
        w.u32(self.iid);
        w.u32(self.sequence);
        w.u32(opcode::FRIENDS_UPDATE);
        w.u32(self.update.friends.len() as u32);
        for f in &self.update.friends {
            f.write(&mut w);
        }
        w.u32(self.update.update_type);
        w.into_inner()
    }
}

/// The band's outbound three (§3.24) — no send gate but the add's own list-size cap,
/// which is the panel's (`ui/panels.md` §6.30).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FriendAction {
    /// `0x0018` — the name exactly as typed: no trim, no empty test.
    AddFriend { name: PString },
    /// `0x0017` — the id a `0x0021` entry handed out.
    RemoveFriend { friend_id: u32 },
    /// `0x0025` — no payload.
    ClearFriends,
}

impl FriendAction {
    pub fn opcode(&self) -> u32 {
        match self {
            FriendAction::AddFriend { .. } => opcode::ADD_FRIEND,
            FriendAction::RemoveFriend { .. } => opcode::REMOVE_FRIEND,
            FriendAction::ClearFriends => opcode::CLEAR_FRIENDS,
        }
    }

    pub fn name(&self) -> &'static str {
        match self {
            FriendAction::AddFriend { .. } => "AddFriend",
            FriendAction::RemoveFriend { .. } => "RemoveFriend",
            FriendAction::ClearFriends => "ClearFriends",
        }
    }

    pub fn read(op: u32, r: &mut Reader<'_>) -> Option<Result<FriendAction, CodecError>> {
        Some(match op {
            opcode::ADD_FRIEND => r.pstring().map(|name| FriendAction::AddFriend { name }),
            opcode::REMOVE_FRIEND => r
                .u32()
                .map(|friend_id| FriendAction::RemoveFriend { friend_id }),
            opcode::CLEAR_FRIENDS => Ok(FriendAction::ClearFriends),
            _ => return None,
        })
    }

    pub fn write(&self, w: &mut Writer) {
        match self {
            FriendAction::AddFriend { name } => w.pstring(name),
            FriendAction::RemoveFriend { friend_id } => w.u32(*friend_id),
            FriendAction::ClearFriends => {}
        }
    }
}

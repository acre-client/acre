//! `CHAT_POSE_TABLE` `0x0E000007` — the emote table (`ui/chat.md` §2.4, A·R220).
//!
//! `{u32 did, PackableHashTable<CaseInsensitiveString, String> poses,
//! PackableHashTable<String, ChatEmoteData> emotes}`: the `PackableHashTable` of
//! `types/qualities.md` §3.2 (`u32 (table_size << 16) | count`, the entries in bucket
//! order), the strings `PStringBase<char>` (`u16` length, the bytes, pad to 4),
//! `ChatEmoteData = {String myEmote, String otherEmote}`. 309 phrases → 74 command
//! names; 74 emote rows. The typed phrase is looked up case-insensitively
//! (`_chatPoseHash`), the command name exactly (`_chatEmoteHash`).

use std::collections::BTreeMap;

/// The record's own DID.
pub const CHAT_POSE_TABLE: u32 = 0x0E00_0007;

/// `ChatEmoteData`: what YOU see with `You ` in front, and what everyone else sees after
/// your name (`%p` → his/her).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ChatEmoteData {
    pub my_emote: String,
    pub other_emote: String,
}

/// The parsed table.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ChatPoseTable {
    pub did: u32,
    /// `_chatPoseHash`: the typed phrase (lower-cased here; the key is case-insensitive)
    /// → the command name.
    pub poses: BTreeMap<String, String>,
    /// `_chatEmoteHash`: the command name → its two sentences.
    pub emotes: BTreeMap<String, ChatEmoteData>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChatPoseError {
    Truncated { at: usize },
    BadHeader { header: u32 },
    Trailing { left: usize },
    NotUtf8,
}

struct Cur<'a> {
    b: &'a [u8],
    off: usize,
}

impl Cur<'_> {
    fn u16(&mut self) -> Result<u16, ChatPoseError> {
        let s = self
            .b
            .get(self.off..self.off + 2)
            .ok_or(ChatPoseError::Truncated { at: self.off })?;
        self.off += 2;
        Ok(u16::from_le_bytes([s[0], s[1]]))
    }
    fn u32(&mut self) -> Result<u32, ChatPoseError> {
        let s = self
            .b
            .get(self.off..self.off + 4)
            .ok_or(ChatPoseError::Truncated { at: self.off })?;
        self.off += 4;
        Ok(u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
    }
    /// `PStringBase<char>`: `u16` length, the bytes, then the cursor padded to 4.
    fn pstring(&mut self) -> Result<String, ChatPoseError> {
        let n = self.u16()? as usize;
        let s = self
            .b
            .get(self.off..self.off + n)
            .ok_or(ChatPoseError::Truncated { at: self.off })?;
        // An 8-bit `PString`, widened as CP-1252 (`dat/stringtable.md` §3.6, item TX2).
        let text = ac_types::cp1252::decode(s).into_owned();
        self.off += n;
        self.off = (self.off + 3) & !3;
        Ok(text)
    }
    fn table_count(&mut self) -> Result<u32, ChatPoseError> {
        let header = self.u32()?;
        let table_size = header >> 16;
        let count = header & 0xFFFF;
        if table_size > 0x1_0000 || count > 0x1_0000 || (table_size == 0 && count != 0) {
            return Err(ChatPoseError::BadHeader { header });
        }
        Ok(count)
    }
}

impl ChatPoseTable {
    /// Parse the record's bytes to exact consumption.
    pub fn parse(b: &[u8]) -> Result<ChatPoseTable, ChatPoseError> {
        let mut c = Cur { b, off: 0 };
        let did = c.u32()?;
        let mut poses = BTreeMap::new();
        for _ in 0..c.table_count()? {
            let phrase = c.pstring()?;
            let command = c.pstring()?;
            poses.insert(phrase.to_ascii_lowercase(), command);
        }
        let mut emotes = BTreeMap::new();
        for _ in 0..c.table_count()? {
            let command = c.pstring()?;
            let my_emote = c.pstring()?;
            let other_emote = c.pstring()?;
            emotes.insert(
                command,
                ChatEmoteData {
                    my_emote,
                    other_emote,
                },
            );
        }
        if c.off != b.len() {
            return Err(ChatPoseError::Trailing {
                left: b.len() - c.off,
            });
        }
        Ok(ChatPoseTable { did, poses, emotes })
    }

    /// `ChatPoseTable::InqChatPoseCommand(text)`: the phrase through `_chatPoseHash`
    /// (case-insensitive) to a command name, then `_chatEmoteHash`; **both must hit**.
    pub fn inq_chat_pose_command(&self, phrase: &str) -> Option<(&str, &ChatEmoteData)> {
        let command = self.poses.get(&phrase.to_ascii_lowercase())?;
        let data = self.emotes.get(command)?;
        Some((command.as_str(), data))
    }
}

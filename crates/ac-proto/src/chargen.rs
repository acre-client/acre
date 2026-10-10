//! The character-management band — `specs/net/messages-outbound.md` §3.22 and
//! `messages-inbound.md` §3.21.1/§3.21.2.
//!
//! Four messages, and the shape of the band is the point: **none is a
//! GameAction.** Like §3.7's world-entry trio they arrive unwrapped — the
//! leading `u32` IS the opcode, there is no `OrderHdr` and no sequence number
//! — and each is built by one `Proto_UI` free function and handed to a queue.
//! `enter::log_off_character` is the fifth and already lives next door.
//!
//! **One of them is not on the logon queue.** `0xF7D9 AdminRestoreCharacter`
//! rides the **control** queue 2; the other three ride logon 4. §3.22.1 checked
//! that image-wide in both builds — no sender in the band reaches both — so the
//! odd one out is real, and the RESTORE button on character select sends the
//! *admin* message because there is no non-admin restore.
//!
//! The routing itself is the session layer's (`acre`); this module only
//! builds bytes and reads them.

use crate::wire::{CodecError, PString, Reader, Writer};
use ac_types::ObjectId;

/// The client→server opcodes of §3.22.
pub mod opcode {
    /// `CharGenResult` — create a character (§3.22.2). Logon queue 4.
    pub const CHAR_GEN_RESULT: u32 = 0xF656;
    /// `CharacterDelete` — delete **by slot** (§3.22.3). Logon queue 4.
    pub const CHARACTER_DELETE: u32 = 0xF655;
    /// `AdminRestoreCharacter` — the RESTORE button (§3.22.4). **Control
    /// queue 2**, and the only message in the band that is not on logon.
    pub const ADMIN_RESTORE_CHARACTER: u32 = 0xF7D9;
}

/// `CG_VERIFICATION_RESPONSE` (`ui/frontend.md` §6.5's PDB enum) — the create
/// answer's code, and the client-side latch that shares its space.
///
/// **Code 2 `PENDING` never appears on the wire**: it is written into the
/// client's own verification state by `DoFinish` and read back by it, and that
/// is the whole of the latch that makes a second Finish a no-op while the first
/// is outstanding (§6.4).
///
/// **`DATABASE_DOWN` (6) is never posted.** Wire code 6 posts `CORRUPT` — two
/// wire codes, one UI outcome — and nothing anywhere else posts it either, so
/// the database-down strings both screens carry are dead (A·R36). A client
/// carries the string for fidelity and never expects to show it.
pub mod verification {
    pub const UNDEF: u32 = 0;
    pub const OK: u32 = 1;
    pub const PENDING: u32 = 2;
    pub const NAME_IN_USE: u32 = 3;
    pub const NAME_BANNED: u32 = 4;
    pub const CORRUPT: u32 = 5;
    pub const DATABASE_DOWN: u32 = 6;
    pub const ADMIN_PRIVILEGE_DENIED: u32 = 7;
}

/// §6.5's handler table, as one function: the notice a wire `code` posts.
///
/// The posted set is **closed at {0, 1, 3, 4, 5, 7}** — the sender has exactly
/// six rel32 callers, all inside the handler, all `PUSH imm8`, and its address
/// is taken nowhere — so a client that maps a code to anything else is
/// inventing an outcome retail cannot produce. Note the two collapses: wire 6
/// posts `CORRUPT`, and every unknown code posts `UNDEF`.
pub fn verification_notice(code: u32) -> u32 {
    match code {
        verification::OK => verification::OK,
        verification::NAME_IN_USE => verification::NAME_IN_USE,
        verification::NAME_BANNED => verification::NAME_BANNED,
        // 5 and 6 collapse onto ONE outcome.
        verification::CORRUPT | verification::DATABASE_DOWN => verification::CORRUPT,
        verification::ADMIN_PRIVILEGE_DENIED => verification::ADMIN_PRIVILEGE_DENIED,
        _ => verification::UNDEF,
    }
}

/// The WCLASSID enum rows §6.13 step 3 chooses `classID` from, and the ids they
/// resolve to on retail data.
///
/// **The six are fetched by ENUM through the WCLASSID mapper `0x25000015`, not
/// baked in** — the enum row is the stable thing, the id is data. The values
/// below are what retail's map answers, kept so a client with no mapper can say
/// what it expected rather than send a zero.
pub mod wclassid {
    /// `(enum row, retail id)` pairs.
    pub const HUMAN: (u32, u32) = (0x1000_0003, 1);
    pub const ADMIN: (u32, u32) = (0x1000_0004, 4);
    pub const OLTHOI_PLAYER: (u32, u32) = (0x1000_0090, 0xA9D8);
    pub const OLTHOI_ACID_PLAYER: (u32, u32) = (0x1000_0091, 0xA9D9);
    pub const OLTHOI_ADMIN: (u32, u32) = (0x1000_0092, 0xA9E6);
    pub const OLTHOI_ACID_ADMIN: (u32, u32) = (0x1000_0093, 0xA9E5);

    /// The WCLASSID `EnumIdMap`'s own DID.
    pub const MAP: u32 = 0x2500_0015;

    /// §6.13 step 3's table: which enum row a `(heritage, isAdmin)` pair names.
    pub fn row(heritage_group: u32, is_admin: bool) -> u32 {
        match (heritage_group, is_admin) {
            (12, false) => OLTHOI_PLAYER.0,
            (12, true) => OLTHOI_ADMIN.0,
            (13, false) => OLTHOI_ACID_PLAYER.0,
            (13, true) => OLTHOI_ACID_ADMIN.0,
            (_, false) => HUMAN.0,
            (_, true) => ADMIN.0,
        }
    }

    /// The same table's retail answer, for a client whose mapper is missing.
    pub fn retail_id(heritage_group: u32, is_admin: bool) -> u32 {
        match (heritage_group, is_admin) {
            (12, false) => OLTHOI_PLAYER.1,
            (12, true) => OLTHOI_ADMIN.1,
            (13, false) => OLTHOI_ACID_PLAYER.1,
            (13, true) => OLTHOI_ACID_ADMIN.1,
            (_, false) => HUMAN.1,
            (_, true) => ADMIN.1,
        }
    }
}

/// `ACCharGenResult` — the create payload (§3.22.2), in `CG_Pack`'s own field
/// order.
///
/// Everything here is already *translated*: `ui/frontend.md` §6.13 names three
/// things `GetCharGenResult` does that are not straight assignments (the four
/// clothing colours become palette-template **ids**, the skill array is copied
/// at `totalNumSkills`, and `classID` comes from the WCLASSID map), and they
/// happen on the way into this struct, not on the way out of it. A client that
/// fills this straight from its page state ships colour indices.
#[derive(Debug, Clone, PartialEq)]
pub struct CharGenResult {
    pub heritage_group: u32,
    pub gender: u32,
    pub eyes_strip: i32,
    pub nose_strip: i32,
    pub mouth_strip: i32,
    pub hair_color: i32,
    pub eye_color: i32,
    pub hair_style: i32,
    /// The four clothing slots: style is **signed** and −1 means none; the
    /// colour is a palette-template id, not the state's index.
    pub headgear_style: i32,
    pub headgear_color: u32,
    pub shirt_style: i32,
    pub shirt_color: u32,
    pub trousers_style: i32,
    pub trousers_color: u32,
    pub footwear_style: i32,
    pub footwear_color: u32,
    /// Six **f64**s, not floats.
    pub skin_shade: f64,
    pub hair_shade: f64,
    pub headgear_shade: f64,
    pub shirt_shade: f64,
    pub trousers_shade: f64,
    pub footwear_shade: f64,
    pub template_num: i32,
    /// In `CG_Pack`'s order: Strength, Endurance, **Coordination, Quickness**,
    /// Focus, Self — the on-screen order (`ui/frontend.md` §6.8), which is NOT
    /// ATTRIBUTE-id order.
    pub strength: i32,
    pub endurance: i32,
    pub coordination: i32,
    pub quickness: i32,
    pub focus: i32,
    pub self_: i32,
    /// The character-select slot to create into.
    pub slot: i32,
    pub class_id: u32,
    /// One `SKILL_ADVANCEMENT_CLASS` per skill, **in skill order with no id on
    /// the wire** — so the length is `totalNumSkills` (55 on retail data, of
    /// which 17 are `Undef`), never the SKILL_TABLE's 38 entries.
    pub skill_advancement_classes: Vec<u32>,
    /// Already trimmed of `[`, `]` and space by `DoFinish` (§6.4).
    pub name: PString,
    pub start_area: u32,
    /// Written **only on the admin branches** (§6.13): an ordinary create
    /// leaves both zero, and there is no path that sets `is_envoy` alone.
    pub is_admin: i32,
    pub is_envoy: i32,
}

impl CharGenResult {
    /// §3.22.2's `version` word — **always 1**, in all 215 retail creates.
    pub const VERSION: u32 = 1;

    /// **The 19-term checksum, and it is nineteen of thirty-eight fields.**
    ///
    /// The plain 32-bit sum of the heritage, the gender, the six face/hair
    /// indices, the four clothing **styles**, the template and the six
    /// attributes. No colour word, no shade, no `version`, no `slot`, no
    /// `classID`, no `numSkills`, no skill, no name, no `startArea`, no
    /// `isAdmin`/`isEnvoy`. **A client that sums "everything" is rejected.**
    pub fn checksum(&self) -> i32 {
        let terms: [i32; 19] = [
            self.heritage_group as i32,
            self.gender as i32,
            self.eyes_strip,
            self.nose_strip,
            self.mouth_strip,
            self.hair_color,
            self.eye_color,
            self.hair_style,
            self.headgear_style,
            self.shirt_style,
            self.trousers_style,
            self.footwear_style,
            self.template_num,
            self.strength,
            self.endurance,
            self.coordination,
            self.quickness,
            self.focus,
            self.self_,
        ];
        terms.iter().fold(0i32, |a, t| a.wrapping_add(*t))
    }

    /// `ACCharGenResult::GetPackSize` — `0xAC + 4 × numSkills + the packed
    /// name`, and it never carries `0xAC` as one literal: it scales `numSkills`
    /// over a **`0x9C`** base and adds **`0x10`**, which is exactly the split
    /// around the name (0x9C of fields before it, 0x10 after).
    ///
    /// Written the same way here so the two halves stay legible, and asserted
    /// against the real `pack` length by the unit tests.
    pub fn pack_size(&self) -> usize {
        let before_name = 0x9C + 4 * self.skill_advancement_classes.len();
        let name = packed_pstring_len(&self.name);
        before_name + name + 0x10
    }

    /// `ACCharGenResult::CG_Pack` — the 39 writes of §3.22.2, in order, with
    /// the checksum last.
    pub fn pack(&self, w: &mut Writer) {
        w.u32(Self::VERSION);
        w.u32(self.heritage_group);
        w.u32(self.gender);
        w.i32(self.eyes_strip);
        w.i32(self.nose_strip);
        w.i32(self.mouth_strip);
        w.i32(self.hair_color);
        w.i32(self.eye_color);
        w.i32(self.hair_style);
        w.i32(self.headgear_style);
        w.u32(self.headgear_color);
        w.i32(self.shirt_style);
        w.u32(self.shirt_color);
        w.i32(self.trousers_style);
        w.u32(self.trousers_color);
        w.i32(self.footwear_style);
        w.u32(self.footwear_color);
        w.f64(self.skin_shade);
        w.f64(self.hair_shade);
        w.f64(self.headgear_shade);
        w.f64(self.shirt_shade);
        w.f64(self.trousers_shade);
        w.f64(self.footwear_shade);
        w.i32(self.template_num);
        w.i32(self.strength);
        w.i32(self.endurance);
        w.i32(self.coordination);
        w.i32(self.quickness);
        w.i32(self.focus);
        w.i32(self.self_);
        w.i32(self.slot);
        w.u32(self.class_id);
        w.i32(self.skill_advancement_classes.len() as i32);
        for c in &self.skill_advancement_classes {
            w.u32(*c);
        }
        w.pstring(&self.name);
        w.u32(self.start_area);
        w.i32(self.is_admin);
        w.i32(self.is_envoy);
        w.i32(self.checksum());
    }

    /// The inverse of [`CharGenResult::pack`] — for the gate, and for a server
    /// implementation reading what this client sends. The checksum is returned
    /// as read, **not** recomputed, so a caller can compare the two.
    pub fn unpack(r: &mut Reader<'_>) -> Result<(CharGenResult, u32, i32), CodecError> {
        let version = r.u32()?;
        let mut g = CharGenResult {
            heritage_group: r.u32()?,
            gender: r.u32()?,
            eyes_strip: r.i32()?,
            nose_strip: r.i32()?,
            mouth_strip: r.i32()?,
            hair_color: r.i32()?,
            eye_color: r.i32()?,
            hair_style: r.i32()?,
            headgear_style: r.i32()?,
            headgear_color: r.u32()?,
            shirt_style: r.i32()?,
            shirt_color: r.u32()?,
            trousers_style: r.i32()?,
            trousers_color: r.u32()?,
            footwear_style: r.i32()?,
            footwear_color: r.u32()?,
            skin_shade: r.f64()?,
            hair_shade: r.f64()?,
            headgear_shade: r.f64()?,
            shirt_shade: r.f64()?,
            trousers_shade: r.f64()?,
            footwear_shade: r.f64()?,
            template_num: r.i32()?,
            strength: r.i32()?,
            endurance: r.i32()?,
            coordination: r.i32()?,
            quickness: r.i32()?,
            focus: r.i32()?,
            self_: r.i32()?,
            slot: r.i32()?,
            class_id: r.u32()?,
            skill_advancement_classes: Vec::new(),
            name: PString(Vec::new()),
            start_area: 0,
            is_admin: 0,
            is_envoy: 0,
        };
        let n = r.i32()?;
        if !(0..=4096).contains(&n) {
            return Err(CodecError::IterSetOverrun {
                count: n.unsigned_abs(),
                produced: 0,
            });
        }
        g.skill_advancement_classes = (0..n).map(|_| r.u32()).collect::<Result<_, _>>()?;
        g.name = r.pstring()?;
        g.start_area = r.u32()?;
        g.is_admin = r.i32()?;
        g.is_envoy = r.i32()?;
        let checksum = r.i32()?;
        Ok((g, version, checksum))
    }
}

/// The bytes a `PString` occupies once written: `u16` length, the bytes, then
/// padding to the next DWORD boundary (§3.3).
fn packed_pstring_len(s: &PString) -> usize {
    let raw = 2 + s.0.len();
    raw.div_ceil(4) * 4
}

/// `Proto_UI::SendCharGenResult` (`0xF656`, §3.22.2): `{opcode, String account,
/// CharGenResult}` on the **logon** queue 4.
///
/// `gmCharGenMainUI::DoFinish` is the only sender, and it latches PENDING
/// first — so a second Finish while one is outstanding sends nothing (§6.4).
/// That latch is the caller's; this only builds the bytes.
pub fn char_gen_result(account: &PString, result: &CharGenResult) -> Vec<u8> {
    let mut w = Writer::new();
    w.u32(opcode::CHAR_GEN_RESULT);
    w.pstring(account);
    result.pack(&mut w);
    w.into_inner()
}

/// `Proto_UI::SendDeleteCharacter` (`0xF655`, §3.22.3): `{opcode, String
/// account, i32 slot}` on the **logon** queue 4.
///
/// **The slot, not the gid.** `CPlayerSystem::DeleteCharacter(gid)` turns the
/// gid into a slot with `CharacterSet::GetSlot` and refuses if that is −1 — so
/// the caller owes the conversion, and the server's four-byte ack
/// (`messages-inbound.md` §3.21.2) never says which character went: **the
/// client clears the row at the slot it recorded itself.**
pub fn delete_character(account: &PString, slot: i32) -> Vec<u8> {
    let mut w = Writer::new();
    w.u32(opcode::CHARACTER_DELETE);
    w.pstring(account);
    w.i32(slot);
    w.into_inner()
}

/// `Proto_UI::SendAdminRestoreCharacter` (`0xF7D9`, §3.22.4): `{opcode, u32
/// characterID, String name, String account}` on the **control** queue 2.
///
/// **The gid here, unlike delete.** `CPlayerSystem::RestoreCharacter` has
/// exactly one caller — the RESTORE button — and it passes two null strings, so
/// a retail client only ever fills the id. Both corpus witnesses are 16 bytes
/// with both strings empty. The message can plainly carry a name and an
/// account; the client never does, and a server should not require them.
pub fn admin_restore_character(gid: ObjectId) -> Vec<u8> {
    let mut w = Writer::new();
    w.u32(opcode::ADMIN_RESTORE_CHARACTER);
    w.u32(gid.0);
    w.pstring(&PString(Vec::new()));
    w.pstring(&PString(Vec::new()));
    w.into_inner()
}

#[cfg(test)]
mod tests;

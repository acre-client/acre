//! `CombatManeuverTable` records (`0x30xxxxxx`) — the combat maneuver table.
//!
//! Implemented from `specs/dat/combat.md` (A·R274). A record is a flat list of
//! maneuvers: for a combat stance, an attack height and an attack type, the motion
//! that performs the attack. **The client never reads a row** — its one use of the
//! whole DBObj type is `ClientCombatSystem::PlayerInReadyPosition`'s melee arm, which
//! asks only whether the player's `PropertyDataId 4 CombatTable` names a table that
//! LOADS (§3.2). The maneuver itself is the server's choice. So this module is the
//! layout, exactly consumed, and nothing more.
//!
//! The 2013 and 2015 portals differ only in `motion`: every 2013 motion
//! `≥ 0x1000011C` is `+3` in 2015 (§3.1). Pair each set with its own build's
//! command numbering; nothing here renumbers.

use crate::cursor::Cur;
use ac_types::DataId;

/// §3.1: the DID range these records occupy (`0x30000000`–`0x3000004D` shipped).
pub const COMBAT_TABLE_DID_BASE: u32 = 0x3000_0000;

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum CombatTableError {
    #[error("record truncated: need {need} bytes at offset {off}, record is {have}")]
    Truncated {
        off: usize,
        need: usize,
        have: usize,
    },
    #[error("parse consumed {consumed} of {have} bytes -- a table is `8 + 20n` bytes exactly (dat/combat.md §3.1)")]
    Surplus { consumed: usize, have: usize },
}

type Result<T> = std::result::Result<T, CombatTableError>;

/// §3.1: one `CombatManeuver` — 20 bytes on the wire, five little-endian dwords.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CombatManeuver {
    /// A combat stance motion (bit 31 set in every row).
    pub style: u32,
    /// `ATTACK_HEIGHT`: 1 High, 2 Medium, 3 Low.
    pub attack_height: u32,
    /// `AttackType`, one bit per row.
    pub attack_type: u32,
    /// 0 in all 886 rows of both sets.
    pub min_skill_level: u32,
    /// The attack motion (class `0x1xxxxxxx`).
    pub motion: u32,
}

/// §3.1: the whole record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CombatManeuverTable {
    /// The DBObj header's id dword — the record's own DID.
    pub id: DataId,
    /// `_cmt`, in stored order (sorted by `style`).
    pub maneuvers: Vec<CombatManeuver>,
}

impl CombatManeuverTable {
    /// Parse one stored record: the id, `_num_combat_maneuvers`, then `n × 20` bytes.
    /// Short reads and surplus bytes are errors.
    pub fn parse(b: &[u8]) -> Result<Self> {
        let mut c = Cur { b, off: 0 };
        let short = |e: crate::cursor::Short| CombatTableError::Truncated {
            off: e.off,
            need: e.need,
            have: e.have,
        };
        let id = DataId::new(c.u32().map_err(short)?);
        let n = c.u32().map_err(short)? as usize;
        let mut maneuvers = Vec::with_capacity(n.min(c.left() / 20));
        for _ in 0..n {
            maneuvers.push(CombatManeuver {
                style: c.u32().map_err(short)?,
                attack_height: c.u32().map_err(short)?,
                attack_type: c.u32().map_err(short)?,
                min_skill_level: c.u32().map_err(short)?,
                motion: c.u32().map_err(short)?,
            });
        }
        if c.off != b.len() {
            return Err(CombatTableError::Surplus {
                consumed: c.off,
                have: b.len(),
            });
        }
        Ok(CombatManeuverTable { id, maneuvers })
    }
}

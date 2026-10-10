//! The SOUND TABLE record — `dat/soundtable.md` (`CSoundTable`, DB type `0x22`, DIDs
//! `0x20000000–0x2000FFFF`) and the `SoundType` enum (§3.4).
//!
//! §3.1: a DBObj id, then a recursive `SoundTableData` — `key`, `n` rows of
//! `SoundData {wave_did, priority, probability, volume}` (16 bytes each), `n_children`
//! children of the same shape. Retail's tables are one level deep: every root has key 0
//! and one dummy row, every child is a leaf, and every type but one has exactly one row.
//! §3.2: a lookup asks the ROOT's children for `key == type`; the root's own rows and any
//! grandchildren are never consulted, and a missing type is silence, not an error.
//!
//! What plays a row is `audio/sound.md` (the `ac-audio` crate). This file is the bytes.

use crate::cursor::{Cur, Short};

/// The DID range `MasterDBMap` registers for `.stb` (`dat/dataid.md` §3).
pub const SOUND_TABLE_DID_LOW: u32 = 0x2000_0000;
pub const SOUND_TABLE_DID_HIGH: u32 = 0x2000_FFFF;

/// §3.5: the UI table — `DBObj::GetByEnum(0x10000003, 7, 0x22)`, DID-mapper
/// `UISoundTable`.
pub const UI_SOUND_TABLE: u32 = 0x2000_004B;

#[derive(Debug, thiserror::Error)]
pub enum SoundTableError {
    #[error("record truncated: need {need} bytes at offset {off}, record is {have}")]
    Truncated {
        off: usize,
        need: usize,
        have: usize,
    },
    #[error("record is {have} bytes, consumed {consumed}")]
    Surplus { consumed: usize, have: usize },
}

impl From<Short> for SoundTableError {
    fn from(e: Short) -> Self {
        SoundTableError::Truncated {
            off: e.off,
            need: e.need,
            have: e.have,
        }
    }
}

/// One row — PDB `SoundData {sound_id_, priority_, probability_, volume_}` (§3.1).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SoundData {
    /// A Wave `0x0A…` (`dat/wave.md`); 0 plays nothing (`audio/sound.md` §3.3 step 3).
    pub wave_did: u32,
    /// Read and copied, never compared (`audio/sound.md` §3.4).
    pub priority: f32,
    /// The gate after the pick: plays iff `rand()/32767 < probability`.
    pub probability: f32,
    /// The linear gain when the caller supplies none (`audio/sound.md` §3.5).
    pub volume: f32,
}

/// `SoundTableData` — one node of the recursive body (§3.1). Children are kept in FILE
/// order; a reader keys them by `key`, never by position.
#[derive(Debug, Clone, PartialEq)]
pub struct SoundTableData {
    pub key: u32,
    pub rows: Vec<SoundData>,
    pub children: Vec<SoundTableData>,
}

impl SoundTableData {
    fn parse(c: &mut Cur) -> Result<SoundTableData, SoundTableError> {
        let key = c.u32()?;
        let n = c.u32()? as usize;
        let mut rows = Vec::with_capacity(n.min(1 << 12));
        for _ in 0..n {
            rows.push(SoundData {
                wave_did: c.u32()?,
                priority: c.f32()?,
                probability: c.f32()?,
                volume: c.f32()?,
            });
        }
        let m = c.u32()? as usize;
        let mut children = Vec::with_capacity(m.min(1 << 12));
        for _ in 0..m {
            children.push(SoundTableData::parse(c)?);
        }
        Ok(SoundTableData {
            key,
            rows,
            children,
        })
    }
}

/// One SOUND TABLE record (§3.1).
#[derive(Debug, Clone, PartialEq)]
pub struct SoundTable {
    pub did: u32,
    pub root: SoundTableData,
}

impl SoundTable {
    /// `CSoundTable::UnPack` (§3.1): the id, the root, the 4-byte align (a no-op — every
    /// field is 4 bytes), with the exact-consumption check `[D2]` states.
    pub fn parse(b: &[u8]) -> Result<SoundTable, SoundTableError> {
        let mut c = Cur { b, off: 0 };
        let did = c.u32()?;
        let root = SoundTableData::parse(&mut c)?;
        if c.left() != 0 {
            return Err(SoundTableError::Surplus {
                consumed: c.off,
                have: b.len(),
            });
        }
        Ok(SoundTable { did, root })
    }

    /// `CSoundTable::Lookup(type)` (§3.2): the ROOT's child whose `key == type`. A duplicate
    /// key (impossible in retail, §4) answers the first the walk meets — here file order.
    pub fn lookup(&self, sound_type: u32) -> Option<&SoundTableData> {
        self.root.children.iter().find(|c| c.key == sound_type)
    }

    /// Every non-zero Wave DID a row names, in unpack order — what
    /// `SoundTableData::UnPack` hands `SoundManager::CreateSound` (§3.3), root and
    /// children alike.
    pub fn wave_dids(&self) -> Vec<u32> {
        fn walk(n: &SoundTableData, out: &mut Vec<u32>) {
            out.extend(n.rows.iter().map(|r| r.wave_did).filter(|&d| d != 0));
            for c in &n.children {
                walk(c, out);
            }
        }
        let mut out = Vec::new();
        walk(&self.root, &mut out);
        out
    }
}

/// `SoundType::NUM_SOUND_TYPES` (§3.4).
pub const NUM_SOUND_TYPES: u32 = 0xCD;

/// `SoundType::UI_ButtonPress` — the one type retail's three Sound media name
/// (`audio/sound.md` §3.7.3).
pub const SOUND_UI_BUTTON_PRESS: u32 = 0x72;

/// §3.4: the PDB `SoundType` names `0x00`–`0xCC`, the `Sound_` prefix dropped (the
/// misspelling `BreatheFlaem` is the PDB's).
pub const SOUND_TYPE_NAMES: [&str; NUM_SOUND_TYPES as usize] = [
    "Invalid",
    "Speak1",
    "Random",
    "Attack1",
    "Attack2",
    "Attack3",
    "SpecialAttack1",
    "SpecialAttack2",
    "SpecialAttack3",
    "Damage1",
    "Damage2",
    "Damage3",
    "Wound1",
    "Wound2",
    "Wound3",
    "Death1",
    "Death2",
    "Death3",
    "Grunt1",
    "Grunt2",
    "Grunt3",
    "Oh1",
    "Oh2",
    "Oh3",
    "Heave1",
    "Heave2",
    "Heave3",
    "Knockdown1",
    "Knockdown2",
    "Knockdown3",
    "Swoosh1",
    "Swoosh2",
    "Swoosh3",
    "Thump1",
    "Smash1",
    "Scratch1",
    "Spear",
    "Sling",
    "Dagger",
    "ArrowWhiz1",
    "ArrowWhiz2",
    "CrossbowPull",
    "CrossbowRelease",
    "BowPull",
    "BowRelease",
    "ThrownWeaponRelease1",
    "ArrowLand",
    "Collision",
    "HitFlesh1",
    "HitLeather1",
    "HitChain1",
    "HitPlate1",
    "HitMissile1",
    "HitMissile2",
    "HitMissile3",
    "Footstep1",
    "Footstep2",
    "Walk1",
    "Dance1",
    "Dance2",
    "Dance3",
    "Hidden1",
    "Hidden2",
    "Hidden3",
    "Eat1",
    "Drink1",
    "Open",
    "Close",
    "OpenSlam",
    "CloseSlam",
    "Ambient1",
    "Ambient2",
    "Ambient3",
    "Ambient4",
    "Ambient5",
    "Ambient6",
    "Ambient7",
    "Ambient8",
    "Waterfall",
    "LogOut",
    "LogIn",
    "LifestoneOn",
    "AttribUp",
    "AttribDown",
    "SkillUp",
    "SkillDown",
    "HealthUp",
    "HealthDown",
    "ShieldUp",
    "ShieldDown",
    "EnchantUp",
    "EnchantDown",
    "VisionUp",
    "VisionDown",
    "Fizzle",
    "Launch",
    "Explode",
    "TransUp",
    "TransDown",
    "BreatheFlaem",
    "BreatheAcid",
    "BreatheFrost",
    "BreatheLightning",
    "Create",
    "Destroy",
    "Lockpicking",
    "UI_EnterPortal",
    "UI_ExitPortal",
    "UI_GeneralQuery",
    "UI_GeneralError",
    "UI_TransientMessage",
    "UI_IconPickUp",
    "UI_IconSuccessfulDrop",
    "UI_IconInvalid_Drop",
    "UI_ButtonPress",
    "UI_GrabSlider",
    "UI_ReleaseSlider",
    "UI_NewTargetSelected",
    "UI_Roar",
    "UI_Bell",
    "UI_Chant1",
    "UI_Chant2",
    "UI_DarkWhispers1",
    "UI_DarkWhispers2",
    "UI_DarkLaugh",
    "UI_DarkWind",
    "UI_DarkSpeech",
    "UI_Drums",
    "UI_GhostSpeak",
    "UI_Breathing",
    "UI_Howl",
    "UI_LostSouls",
    "UI_Squeal",
    "UI_Thunder1",
    "UI_Thunder2",
    "UI_Thunder3",
    "UI_Thunder4",
    "UI_Thunder5",
    "UI_Thunder6",
    "RaiseTrait",
    "WieldObject",
    "UnwieldObject",
    "ReceiveItem",
    "PickUpItem",
    "DropItem",
    "ResistSpell",
    "PicklockFail",
    "LockSuccess",
    "OpenFailDueToLock",
    "TriggerActivated",
    "SpellExpire",
    "ItemManaDepleted",
    "TriggerActivated1",
    "TriggerActivated2",
    "TriggerActivated3",
    "TriggerActivated4",
    "TriggerActivated5",
    "TriggerActivated6",
    "TriggerActivated7",
    "TriggerActivated8",
    "TriggerActivated9",
    "TriggerActivated10",
    "TriggerActivated11",
    "TriggerActivated12",
    "TriggerActivated13",
    "TriggerActivated14",
    "TriggerActivated15",
    "TriggerActivated16",
    "TriggerActivated17",
    "TriggerActivated18",
    "TriggerActivated19",
    "TriggerActivated20",
    "TriggerActivated21",
    "TriggerActivated22",
    "TriggerActivated23",
    "TriggerActivated24",
    "TriggerActivated25",
    "TriggerActivated26",
    "TriggerActivated27",
    "TriggerActivated28",
    "TriggerActivated29",
    "TriggerActivated30",
    "TriggerActivated31",
    "TriggerActivated32",
    "TriggerActivated33",
    "TriggerActivated34",
    "TriggerActivated35",
    "TriggerActivated36",
    "TriggerActivated37",
    "TriggerActivated38",
    "TriggerActivated39",
    "TriggerActivated40",
    "TriggerActivated41",
    "TriggerActivated42",
    "TriggerActivated43",
    "TriggerActivated44",
    "TriggerActivated45",
    "TriggerActivated46",
    "TriggerActivated47",
    "TriggerActivated48",
    "TriggerActivated49",
    "TriggerActivated50",
    "HealthDownVoid",
    "RegenDownVoid",
    "SkillDownVoid",
];

/// A `SoundType`'s name, for the log.
pub fn sound_type_name(sound_type: u32) -> Option<&'static str> {
    SOUND_TYPE_NAMES.get(sound_type as usize).copied()
}

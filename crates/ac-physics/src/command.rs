//! Motion commands, their class bits, hold keys and styles. From
//! `specs/physics/movement.md` §3.1–§3.2.
//!
//! A motion command is a `u32` whose top byte is a class bit set and whose low 16 bits
//! are a serial number. On the wire, commands inside *movement payloads* travel as
//! 16-bit indices into a per-build `command_ids` table with the invariant
//! `command_ids[i] & 0xFFFF == i` — so packing is lossless and only the class byte
//! needs the table (§3.2).

/// Class bits (§3.1).
pub mod class {
    /// Held posture; stored in `current_style`.
    pub const STYLE: u32 = 0x8000_0000;
    /// Looping locomotion (walk/run/turn/sidestep/ready).
    pub const CYCLIC: u32 = 0x4000_0000;
    /// Additive overlay (e.g. turn while running).
    pub const MODIFIER: u32 = 0x2000_0000;
    /// One-shot; queued, max 6 pending.
    pub const ACTION: u32 = 0x1000_0000;
    /// Eligible for the substate command list.
    pub const SUBSTATE_LIST: u32 = 0x0400_0000;
    /// The chat-emote class bit (`movement.md` §3.9.2 (b)/(f) 4): every held state and
    /// one-shot emote carries it; `DoMotion` refuses one outside NonCombat with `0x42`.
    pub const CHAT_EMOTE: u32 = 0x0200_0000;
}

/// The commands this milestone depends on (§3.1; values verified in both builds by the
/// RE recipe's table read).
///
/// (`clippy::module_inception`: the module is named after what the constants *are* —
/// `command::WALK_FORWARD` reads correctly at every call site, and renaming it to
/// something like `ids` would only hide that.)
#[allow(clippy::module_inception)]
pub mod command {
    /// The default forward command — standing.
    pub const READY: u32 = 0x4100_0003;
    pub const WALK_FORWARD: u32 = 0x4500_0005;
    pub const WALK_BACKWARDS: u32 = 0x4500_0006;
    pub const RUN_FORWARD: u32 = 0x4400_0007;
    pub const TURN_RIGHT: u32 = 0x6500_000D;
    pub const TURN_LEFT: u32 = 0x6500_000E;
    pub const SIDE_STEP_RIGHT: u32 = 0x6500_000F;
    pub const SIDE_STEP_LEFT: u32 = 0x6500_0010;
    /// `Fallen 0x40000008` (§3.1, CORRECTED 2026-09-16 by A·R184 — this was
    /// named `Dead` until item C1).
    pub const FALLEN: u32 = 0x4000_0008;
    /// `Dead 0x40000011` — terminal: its cycle ships at framerate 0.0 and its
    /// link table is empty; `DoInterpretedMotion` drops every link animation
    /// before issuing it (`animation.md` §3.15.3). Was named `LINK_RESET`.
    pub const DEAD: u32 = 0x4000_0011;
    /// The three posture stances of map 4's keys (`movement.md` §3.9.2 (b) rows 2–4): cyclic,
    /// listless, refused outside NonCombat with `0x3F` / `0x40` / `0x41` ((f) 4).
    pub const CROUCH: u32 = 0x4100_0012;
    pub const SITTING: u32 = 0x4100_0013;
    pub const SLEEPING: u32 = 0x4100_0014;
    /// `Falling 0x40000015` — what `apply_interpreted_movement` substitutes
    /// when `contact_allows_move` fails (§3.4). Was named `FALLEN`.
    pub const FALLING: u32 = 0x4000_0015;
    /// The default style.
    pub const NON_COMBAT: u32 = 0x8000_003D;
    /// `Sanctuary 0x10000057` — in 11.6096's charge gate and
    /// `motion_allows_jump` set (`movement.md` §3.7 / §3.7.2, a per-build
    /// difference; not refused by 11.4186).
    pub const SANCTUARY: u32 = 0x1000_0057;
    /// `DualWieldCombat 0x80000046` — the stance that shortens the power-bar
    /// build to 0.8 s (`movement.md` §3.7.3).
    pub const DUAL_WIELD_COMBAT: u32 = 0x8000_0046;
}

/// The `HoldKey` enum (§3.1). `Invalid` means "inherit the current hold key" — it is
/// not a third state of the key, and treating it as "no key" silently loses run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum HoldKey {
    #[default]
    Invalid = 0,
    None = 1,
    Run = 2,
}

impl HoldKey {
    pub fn from_u32(v: u32) -> Option<HoldKey> {
        match v {
            0 => Some(HoldKey::Invalid),
            1 => Some(HoldKey::None),
            2 => Some(HoldKey::Run),
            _ => None,
        }
    }

    /// A slot's effective hold key: its own, or the state's `current_holdkey` when the
    /// slot's is `Invalid` (§3.4).
    pub fn resolve(slot: HoldKey, current: HoldKey) -> HoldKey {
        match slot {
            HoldKey::Invalid => current,
            other => other,
        }
    }
}

pub fn is_style(cmd: u32) -> bool {
    cmd & class::STYLE != 0
}
pub fn is_cyclic(cmd: u32) -> bool {
    cmd & class::CYCLIC != 0
}
pub fn is_modifier(cmd: u32) -> bool {
    cmd & class::MODIFIER != 0
}
pub fn is_action(cmd: u32) -> bool {
    cmd & class::ACTION != 0
}

/// The wire packing of a command inside a movement payload (§3.2): the low 16 bits.
pub fn pack_index(cmd: u32) -> u16 {
    (cmd & 0xFFFF) as u16
}

/// The 11.6096 `command_ids` table has 412 entries, indices `0x000–0x19B` (§3.2).
pub const COMMAND_INDEX_MAX: u16 = 0x19B;

/// `command_ids`, **11.6096** — `physics/movement.md` §3.2.1's table (A·R64), transcribed: entry
/// `i` is `class << 24 | i` (§3.2's `command_ids[i] & 0xFFFF == i` invariant), `Invalid` at 0.
/// 11.4186 differs by §3.2.1's stated delta (drop 0x10F–0x111, shift down by three, drop
/// 0x19B, 0x161 = SideBySideVitals); the client targets 11.6096 and ACE's ids are its.
pub const COMMAND_IDS_11_6096: [u32; 412] = [
    0x8000_0000, // Invalid
    0x8500_0001, // HoldRun
    0x8500_0002, // HoldSidestep
    0x4100_0003, // Ready
    0x4000_0004, // Stop
    0x4500_0005, // WalkForward
    0x4500_0006, // WalkBackwards
    0x4400_0007, // RunForward
    0x4000_0008, // Fallen
    0x4000_0009, // Interpolating
    0x4000_000A, // Hover
    0x4000_000B, // On
    0x4000_000C, // Off
    0x6500_000D, // TurnRight
    0x6500_000E, // TurnLeft
    0x6500_000F, // SideStepRight
    0x6500_0010, // SideStepLeft
    0x4000_0011, // Dead
    0x4100_0012, // Crouch
    0x4100_0013, // Sitting
    0x4100_0014, // Sleeping
    0x4000_0015, // Falling
    0x4000_0016, // Reload
    0x4000_0017, // Unload
    0x4000_0018, // Pickup
    0x4000_0019, // StoreInBackpack
    0x4000_001A, // Eat
    0x4000_001B, // Drink
    0x4000_001C, // Reading
    0x4000_001D, // JumpCharging
    0x4000_001E, // AimLevel
    0x4000_001F, // AimHigh15
    0x4000_0020, // AimHigh30
    0x4000_0021, // AimHigh45
    0x4000_0022, // AimHigh60
    0x4000_0023, // AimHigh75
    0x4000_0024, // AimHigh90
    0x4000_0025, // AimLow15
    0x4000_0026, // AimLow30
    0x4000_0027, // AimLow45
    0x4000_0028, // AimLow60
    0x4000_0029, // AimLow75
    0x4000_002A, // AimLow90
    0x4000_002B, // MagicBlast
    0x4000_002C, // MagicSelfHead
    0x4000_002D, // MagicSelfHeart
    0x4000_002E, // MagicBonus
    0x4000_002F, // MagicClap
    0x4000_0030, // MagicHarm
    0x4000_0031, // MagicHeal
    0x4000_0032, // MagicThrowMissile
    0x4000_0033, // MagicRecoilMissile
    0x4000_0034, // MagicPenalty
    0x4000_0035, // MagicTransfer
    0x4000_0036, // MagicVision
    0x4000_0037, // MagicEnchantItem
    0x4000_0038, // MagicPortal
    0x4000_0039, // MagicPray
    0x2000_003A, // StopTurning
    0x2500_003B, // Jump
    0x8000_003C, // HandCombat
    0x8000_003D, // NonCombat
    0x8000_003E, // SwordCombat
    0x8000_003F, // BowCombat
    0x8000_0040, // SwordShieldCombat
    0x8000_0041, // CrossbowCombat
    0x8000_0042, // UnusedCombat
    0x8000_0043, // SlingCombat
    0x8000_0044, // 2HandedSwordCombat
    0x8000_0045, // 2HandedStaffCombat
    0x8000_0046, // DualWieldCombat
    0x8000_0047, // ThrownWeaponCombat
    0x8000_0048, // Graze
    0x8000_0049, // Magic
    0x1000_004A, // Hop
    0x1000_004B, // Jumpup
    0x1300_004C, // Cheer
    0x1000_004D, // ChestBeat
    0x1000_004E, // TippedLeft
    0x1000_004F, // TippedRight
    0x1000_0050, // FallDown
    0x1000_0051, // Twitch1
    0x1000_0052, // Twitch2
    0x1000_0053, // Twitch3
    0x1000_0054, // Twitch4
    0x1000_0055, // StaggerBackward
    0x1000_0056, // StaggerForward
    0x1000_0057, // Sanctuary
    0x1000_0058, // ThrustMed
    0x1000_0059, // ThrustLow
    0x1000_005A, // ThrustHigh
    0x1000_005B, // SlashHigh
    0x1000_005C, // SlashMed
    0x1000_005D, // SlashLow
    0x1000_005E, // BackhandHigh
    0x1000_005F, // BackhandMed
    0x1000_0060, // BackhandLow
    0x1000_0061, // Shoot
    0x1000_0062, // AttackHigh1
    0x1000_0063, // AttackMed1
    0x1000_0064, // AttackLow1
    0x1000_0065, // AttackHigh2
    0x1000_0066, // AttackMed2
    0x1000_0067, // AttackLow2
    0x1000_0068, // AttackHigh3
    0x1000_0069, // AttackMed3
    0x1000_006A, // AttackLow3
    0x1000_006B, // HeadThrow
    0x1000_006C, // FistSlam
    0x1000_006D, // BreatheFlame_
    0x1000_006E, // SpinAttack
    0x1000_006F, // MagicPowerUp01
    0x1000_0070, // MagicPowerUp02
    0x1000_0071, // MagicPowerUp03
    0x1000_0072, // MagicPowerUp04
    0x1000_0073, // MagicPowerUp05
    0x1000_0074, // MagicPowerUp06
    0x1000_0075, // MagicPowerUp07
    0x1000_0076, // MagicPowerUp08
    0x1000_0077, // MagicPowerUp09
    0x1000_0078, // MagicPowerUp10
    0x1300_0079, // ShakeFist
    0x1300_007A, // Beckon
    0x1300_007B, // BeSeeingYou
    0x1300_007C, // BlowKiss
    0x1300_007D, // BowDeep
    0x1300_007E, // ClapHands
    0x1300_007F, // Cry
    0x1300_0080, // Laugh
    0x1300_0081, // MimeEat
    0x1300_0082, // MimeDrink
    0x1300_0083, // Nod
    0x1300_0084, // Point
    0x1300_0085, // ShakeHead
    0x1300_0086, // Shrug
    0x1300_0087, // Wave
    0x1300_0088, // Akimbo
    0x1300_0089, // HeartyLaugh
    0x1300_008A, // Salute
    0x1300_008B, // ScratchHead
    0x1300_008C, // SmackHead
    0x1300_008D, // TapFoot
    0x1300_008E, // WaveHigh
    0x1300_008F, // WaveLow
    0x1300_0090, // YawnStretch
    0x1300_0091, // Cringe
    0x1300_0092, // Kneel
    0x1300_0093, // Plead
    0x1300_0094, // Shiver
    0x1300_0095, // Shoo
    0x1300_0096, // Slouch
    0x1300_0097, // Spit
    0x1300_0098, // Surrender
    0x1300_0099, // Woah
    0x1300_009A, // Winded
    0x1200_009B, // YMCA
    0x1000_009C, // EnterGame
    0x1000_009D, // ExitGame
    0x1000_009E, // OnCreation
    0x1000_009F, // OnDestruction
    0x1000_00A0, // EnterPortal
    0x1000_00A1, // ExitPortal
    0x0800_00A2, // Cancel
    0x0900_00A3, // UseSelected
    0x0900_00A4, // AutosortSelected
    0x0900_00A5, // DropSelected
    0x0900_00A6, // GiveSelected
    0x0900_00A7, // SplitSelected
    0x0900_00A8, // ExamineSelected
    0x0800_00A9, // CreateShortcutToSelected
    0x0900_00AA, // PreviousCompassItem
    0x0900_00AB, // NextCompassItem
    0x0900_00AC, // ClosestCompassItem
    0x0900_00AD, // PreviousSelection
    0x0900_00AE, // LastAttacker
    0x0900_00AF, // PreviousFellow
    0x0900_00B0, // NextFellow
    0x0900_00B1, // ToggleCombat
    0x0D00_00B2, // HighAttack
    0x0D00_00B3, // MediumAttack
    0x0D00_00B4, // LowAttack
    0x0800_00B5, // EnterChat
    0x0800_00B6, // ToggleChat
    0x0800_00B7, // SavePosition
    0x0900_00B8, // OptionsPanel
    0x0900_00B9, // ResetView
    0x0D00_00BA, // CameraLeftRotate
    0x0D00_00BB, // CameraRightRotate
    0x0D00_00BC, // CameraRaise
    0x0D00_00BD, // CameraLower
    0x0D00_00BE, // CameraCloser
    0x0D00_00BF, // CameraFarther
    0x0900_00C0, // FloorView
    0x0C00_00C1, // MouseLook
    0x0900_00C2, // PreviousItem
    0x0900_00C3, // NextItem
    0x0900_00C4, // ClosestItem
    0x0D00_00C5, // ShiftView
    0x0900_00C6, // MapView
    0x0900_00C7, // AutoRun
    0x0900_00C8, // DecreasePowerSetting
    0x0900_00C9, // IncreasePowerSetting
    0x1300_00CA, // Pray
    0x1300_00CB, // Mock
    0x1300_00CC, // Teapot
    0x1000_00CD, // SpecialAttack1
    0x1000_00CE, // SpecialAttack2
    0x1000_00CF, // SpecialAttack3
    0x1000_00D0, // MissileAttack1
    0x1000_00D1, // MissileAttack2
    0x1000_00D2, // MissileAttack3
    0x4000_00D3, // CastSpell
    0x1200_00D4, // Flatulence
    0x0900_00D5, // FirstPersonView
    0x0900_00D6, // AllegiancePanel
    0x0900_00D7, // FellowshipPanel
    0x0900_00D8, // SpellbookPanel
    0x0900_00D9, // SpellComponentsPanel
    0x0900_00DA, // HousePanel
    0x0900_00DB, // AttributesPanel
    0x0900_00DC, // SkillsPanel
    0x0900_00DD, // MapPanel
    0x0900_00DE, // InventoryPanel
    0x1200_00DF, // Demonet
    0x4000_00E0, // UseMagicStaff
    0x4000_00E1, // UseMagicWand
    0x1000_00E2, // Blink
    0x1000_00E3, // Bite
    0x4000_00E4, // TwitchSubstate1
    0x4000_00E5, // TwitchSubstate2
    0x4000_00E6, // TwitchSubstate3
    0x0900_00E7, // CaptureScreenshotToFile
    0x8000_00E8, // BowNoAmmo
    0x8000_00E9, // CrossBowNoAmmo
    0x4300_00EA, // ShakeFistState
    0x4300_00EB, // PrayState
    0x4300_00EC, // BowDeepState
    0x4300_00ED, // ClapHandsState
    0x4300_00EE, // CrossArmsState
    0x4300_00EF, // ShiverState
    0x4300_00F0, // PointState
    0x4300_00F1, // WaveState
    0x4300_00F2, // AkimboState
    0x4300_00F3, // SaluteState
    0x4300_00F4, // ScratchHeadState
    0x4300_00F5, // TapFootState
    0x4300_00F6, // LeanState
    0x4300_00F7, // KneelState
    0x4300_00F8, // PleadState
    0x4200_00F9, // ATOYOT
    0x4300_00FA, // SlouchState
    0x4300_00FB, // SurrenderState
    0x4300_00FC, // WoahState
    0x4300_00FD, // WindedState
    0x0900_00FE, // AutoCreateShortcuts
    0x0900_00FF, // AutoRepeatAttacks
    0x0900_0100, // AutoTarget
    0x0900_0101, // AdvancedCombatInterface
    0x0900_0102, // IgnoreAllegianceRequests
    0x0900_0103, // IgnoreFellowshipRequests
    0x0900_0104, // InvertMouseLook
    0x0900_0105, // LetPlayersGiveYouItems
    0x0900_0106, // AutoTrackCombatTargets
    0x0900_0107, // DisplayTooltips
    0x0900_0108, // AttemptToDeceivePlayers
    0x0900_0109, // RunAsDefaultMovement
    0x0900_010A, // StayInChatModeAfterSend
    0x0900_010B, // RightClickToMouseLook
    0x0900_010C, // VividTargetIndicator
    0x0900_010D, // SelectSelf
    0x1000_010E, // SkillHealSelf
    0x1000_010F, // SkillHealOther
    0x1000_0110, // CombatEat
    0x1000_0111, // CombatDrink
    0x0900_0112, // NextMonster
    0x0900_0113, // PreviousMonster
    0x0900_0114, // ClosestMonster
    0x0900_0115, // NextPlayer
    0x0900_0116, // PreviousPlayer
    0x0900_0117, // ClosestPlayer
    0x4300_0118, // SnowAngelState
    0x1300_0119, // WarmHands
    0x4300_011A, // CurtseyState
    0x4300_011B, // AFKState
    0x4300_011C, // MeditateState
    0x0900_011D, // TradePanel
    0x1000_011E, // LogOut
    0x1000_011F, // DoubleSlashLow
    0x1000_0120, // DoubleSlashMed
    0x1000_0121, // DoubleSlashHigh
    0x1000_0122, // TripleSlashLow
    0x1000_0123, // TripleSlashMed
    0x1000_0124, // TripleSlashHigh
    0x1000_0125, // DoubleThrustLow
    0x1000_0126, // DoubleThrustMed
    0x1000_0127, // DoubleThrustHigh
    0x1000_0128, // TripleThrustLow
    0x1000_0129, // TripleThrustMed
    0x1000_012A, // TripleThrustHigh
    0x1000_012B, // MagicPowerUp01Purple
    0x1000_012C, // MagicPowerUp02Purple
    0x1000_012D, // MagicPowerUp03Purple
    0x1000_012E, // MagicPowerUp04Purple
    0x1000_012F, // MagicPowerUp05Purple
    0x1000_0130, // MagicPowerUp06Purple
    0x1000_0131, // MagicPowerUp07Purple
    0x1000_0132, // MagicPowerUp08Purple
    0x1000_0133, // MagicPowerUp09Purple
    0x1000_0134, // MagicPowerUp10Purple
    0x1300_0135, // Helper
    0x4000_0136, // Pickup5
    0x4000_0137, // Pickup10
    0x4000_0138, // Pickup15
    0x4000_0139, // Pickup20
    0x1000_013A, // HouseRecall
    0x8000_013B, // AtlatlCombat
    0x8000_013C, // ThrownShieldCombat
    0x4300_013D, // SitState
    0x4300_013E, // SitCrossleggedState
    0x4300_013F, // SitBackState
    0x4300_0140, // PointLeftState
    0x4300_0141, // PointRightState
    0x4300_0142, // TalktotheHandState
    0x4300_0143, // PointDownState
    0x4300_0144, // DrudgeDanceState
    0x4300_0145, // PossumState
    0x4300_0146, // ReadState
    0x4300_0147, // ThinkerState
    0x4300_0148, // HaveASeatState
    0x4300_0149, // AtEaseState
    0x1300_014A, // NudgeLeft
    0x1300_014B, // NudgeRight
    0x1300_014C, // PointLeft
    0x1300_014D, // PointRight
    0x1300_014E, // PointDown
    0x1300_014F, // Knock
    0x1300_0150, // ScanHorizon
    0x1300_0151, // DrudgeDance
    0x1300_0152, // HaveASeat
    0x1000_0153, // LifestoneRecall
    0x0900_0154, // CharacterOptionsPanel
    0x0900_0155, // SoundAndGraphicsPanel
    0x0900_0156, // HelpfulSpellsPanel
    0x0900_0157, // HarmfulSpellsPanel
    0x0900_0158, // CharacterInformationPanel
    0x0900_0159, // LinkStatusPanel
    0x0900_015A, // VitaePanel
    0x0900_015B, // ShareFellowshipXP
    0x0900_015C, // ShareFellowshipLoot
    0x0900_015D, // AcceptCorpseLooting
    0x0900_015E, // IgnoreTradeRequests
    0x0900_015F, // DisableWeather
    0x0900_0160, // DisableHouseEffect
    0x0900_0161, // StretchUI
    0x0900_0162, // ShowRadarCoordinates
    0x0900_0163, // ShowSpellDurations
    0x0900_0164, // MuteOnLosingFocus
    0x1000_0165, // Fishing
    0x1000_0166, // MarketplaceRecall
    0x1000_0167, // EnterPKLite
    0x0900_0168, // AllegianceChat
    0x0900_0169, // AutomaticallyAcceptFellowshipRequests
    0x0900_016A, // Reply
    0x0900_016B, // MonarchReply
    0x0900_016C, // PatronReply
    0x0900_016D, // ToggleCraftingChanceOfSuccessDialog
    0x0900_016E, // UseClosestUnopenedCorpse
    0x0900_016F, // UseNextUnopenedCorpse
    0x0900_0170, // IssueSlashCommand
    0x1000_0171, // AllegianceHometownRecall
    0x1000_0172, // PKArenaRecall
    0x1000_0173, // OffhandSlashHigh
    0x1000_0174, // OffhandSlashMed
    0x1000_0175, // OffhandSlashLow
    0x1000_0176, // OffhandThrustHigh
    0x1000_0177, // OffhandThrustMed
    0x1000_0178, // OffhandThrustLow
    0x1000_0179, // OffhandDoubleSlashLow
    0x1000_017A, // OffhandDoubleSlashMed
    0x1000_017B, // OffhandDoubleSlashHigh
    0x1000_017C, // OffhandTripleSlashLow
    0x1000_017D, // OffhandTripleSlashMed
    0x1000_017E, // OffhandTripleSlashHigh
    0x1000_017F, // OffhandDoubleThrustLow
    0x1000_0180, // OffhandDoubleThrustMed
    0x1000_0181, // OffhandDoubleThrustHigh
    0x1000_0182, // OffhandTripleThrustLow
    0x1000_0183, // OffhandTripleThrustMed
    0x1000_0184, // OffhandTripleThrustHigh
    0x1000_0185, // OffhandKick
    0x1000_0186, // AttackHigh4
    0x1000_0187, // AttackMed4
    0x1000_0188, // AttackLow4
    0x1000_0189, // AttackHigh5
    0x1000_018A, // AttackMed5
    0x1000_018B, // AttackLow5
    0x1000_018C, // AttackHigh6
    0x1000_018D, // AttackMed6
    0x1000_018E, // AttackLow6
    0x1000_018F, // PunchFastHigh
    0x1000_0190, // PunchFastMed
    0x1000_0191, // PunchFastLow
    0x1000_0192, // PunchSlowHigh
    0x1000_0193, // PunchSlowMed
    0x1000_0194, // PunchSlowLow
    0x1000_0195, // OffhandPunchFastHigh
    0x1000_0196, // OffhandPunchFastMed
    0x1000_0197, // OffhandPunchFastLow
    0x1000_0198, // OffhandPunchSlowHigh
    0x1000_0199, // OffhandPunchSlowMed
    0x1000_019A, // OffhandPunchSlowLow
    0x1000_019B, // AI_TelegraphCast
];

/// Resolve a 16-bit packed index back to its full command through the **11.6096**
/// `command_ids` table (`movement.md` §3.2.1's contents, A·R64 — item C2, 2026-09-16:
/// until then only the 26 commands the specs named in prose resolved, and `LogOut`
/// index `0x11E` was not among them, so the log-off action could not be issued).
///
/// `None` is an index outside the table's domain (`> 0x19B`). The build tag is the
/// caller's: an index from 11.4186 traffic means a different command above `0x10E`
/// (§3.2.1's delta); every producer this client talks to — the 2017 captures and ACE,
/// whose `MotionCommand` ids are 11.6096's — uses this table.
pub fn resolve_index(index: u16) -> Option<u32> {
    COMMAND_IDS_11_6096.get(usize::from(index)).copied()
}

/// `command_names` — the parallel `char *` array that sits immediately before the
/// primary `command_ids` copy (`movement.md` §3.2.1, A·R64): 11.6096's 412 entries in
/// index order, one per [`COMMAND_IDS_11_6096`] slot.
pub const COMMAND_NAMES_11_6096: [&str; 412] = [
    "Invalid",
    "HoldRun",
    "HoldSidestep",
    "Ready",
    "Stop",
    "WalkForward",
    "WalkBackwards",
    "RunForward",
    "Fallen",
    "Interpolating",
    "Hover",
    "On",
    "Off",
    "TurnRight",
    "TurnLeft",
    "SideStepRight",
    "SideStepLeft",
    "Dead",
    "Crouch",
    "Sitting",
    "Sleeping",
    "Falling",
    "Reload",
    "Unload",
    "Pickup",
    "StoreInBackpack",
    "Eat",
    "Drink",
    "Reading",
    "JumpCharging",
    "AimLevel",
    "AimHigh15",
    "AimHigh30",
    "AimHigh45",
    "AimHigh60",
    "AimHigh75",
    "AimHigh90",
    "AimLow15",
    "AimLow30",
    "AimLow45",
    "AimLow60",
    "AimLow75",
    "AimLow90",
    "MagicBlast",
    "MagicSelfHead",
    "MagicSelfHeart",
    "MagicBonus",
    "MagicClap",
    "MagicHarm",
    "MagicHeal",
    "MagicThrowMissile",
    "MagicRecoilMissile",
    "MagicPenalty",
    "MagicTransfer",
    "MagicVision",
    "MagicEnchantItem",
    "MagicPortal",
    "MagicPray",
    "StopTurning",
    "Jump",
    "HandCombat",
    "NonCombat",
    "SwordCombat",
    "BowCombat",
    "SwordShieldCombat",
    "CrossbowCombat",
    "UnusedCombat",
    "SlingCombat",
    "2HandedSwordCombat",
    "2HandedStaffCombat",
    "DualWieldCombat",
    "ThrownWeaponCombat",
    "Graze",
    "Magic",
    "Hop",
    "Jumpup",
    "Cheer",
    "ChestBeat",
    "TippedLeft",
    "TippedRight",
    "FallDown",
    "Twitch1",
    "Twitch2",
    "Twitch3",
    "Twitch4",
    "StaggerBackward",
    "StaggerForward",
    "Sanctuary",
    "ThrustMed",
    "ThrustLow",
    "ThrustHigh",
    "SlashHigh",
    "SlashMed",
    "SlashLow",
    "BackhandHigh",
    "BackhandMed",
    "BackhandLow",
    "Shoot",
    "AttackHigh1",
    "AttackMed1",
    "AttackLow1",
    "AttackHigh2",
    "AttackMed2",
    "AttackLow2",
    "AttackHigh3",
    "AttackMed3",
    "AttackLow3",
    "HeadThrow",
    "FistSlam",
    "BreatheFlame_",
    "SpinAttack",
    "MagicPowerUp01",
    "MagicPowerUp02",
    "MagicPowerUp03",
    "MagicPowerUp04",
    "MagicPowerUp05",
    "MagicPowerUp06",
    "MagicPowerUp07",
    "MagicPowerUp08",
    "MagicPowerUp09",
    "MagicPowerUp10",
    "ShakeFist",
    "Beckon",
    "BeSeeingYou",
    "BlowKiss",
    "BowDeep",
    "ClapHands",
    "Cry",
    "Laugh",
    "MimeEat",
    "MimeDrink",
    "Nod",
    "Point",
    "ShakeHead",
    "Shrug",
    "Wave",
    "Akimbo",
    "HeartyLaugh",
    "Salute",
    "ScratchHead",
    "SmackHead",
    "TapFoot",
    "WaveHigh",
    "WaveLow",
    "YawnStretch",
    "Cringe",
    "Kneel",
    "Plead",
    "Shiver",
    "Shoo",
    "Slouch",
    "Spit",
    "Surrender",
    "Woah",
    "Winded",
    "YMCA",
    "EnterGame",
    "ExitGame",
    "OnCreation",
    "OnDestruction",
    "EnterPortal",
    "ExitPortal",
    "Cancel",
    "UseSelected",
    "AutosortSelected",
    "DropSelected",
    "GiveSelected",
    "SplitSelected",
    "ExamineSelected",
    "CreateShortcutToSelected",
    "PreviousCompassItem",
    "NextCompassItem",
    "ClosestCompassItem",
    "PreviousSelection",
    "LastAttacker",
    "PreviousFellow",
    "NextFellow",
    "ToggleCombat",
    "HighAttack",
    "MediumAttack",
    "LowAttack",
    "EnterChat",
    "ToggleChat",
    "SavePosition",
    "OptionsPanel",
    "ResetView",
    "CameraLeftRotate",
    "CameraRightRotate",
    "CameraRaise",
    "CameraLower",
    "CameraCloser",
    "CameraFarther",
    "FloorView",
    "MouseLook",
    "PreviousItem",
    "NextItem",
    "ClosestItem",
    "ShiftView",
    "MapView",
    "AutoRun",
    "DecreasePowerSetting",
    "IncreasePowerSetting",
    "Pray",
    "Mock",
    "Teapot",
    "SpecialAttack1",
    "SpecialAttack2",
    "SpecialAttack3",
    "MissileAttack1",
    "MissileAttack2",
    "MissileAttack3",
    "CastSpell",
    "Flatulence",
    "FirstPersonView",
    "AllegiancePanel",
    "FellowshipPanel",
    "SpellbookPanel",
    "SpellComponentsPanel",
    "HousePanel",
    "AttributesPanel",
    "SkillsPanel",
    "MapPanel",
    "InventoryPanel",
    "Demonet",
    "UseMagicStaff",
    "UseMagicWand",
    "Blink",
    "Bite",
    "TwitchSubstate1",
    "TwitchSubstate2",
    "TwitchSubstate3",
    "CaptureScreenshotToFile",
    "BowNoAmmo",
    "CrossBowNoAmmo",
    "ShakeFistState",
    "PrayState",
    "BowDeepState",
    "ClapHandsState",
    "CrossArmsState",
    "ShiverState",
    "PointState",
    "WaveState",
    "AkimboState",
    "SaluteState",
    "ScratchHeadState",
    "TapFootState",
    "LeanState",
    "KneelState",
    "PleadState",
    "ATOYOT",
    "SlouchState",
    "SurrenderState",
    "WoahState",
    "WindedState",
    "AutoCreateShortcuts",
    "AutoRepeatAttacks",
    "AutoTarget",
    "AdvancedCombatInterface",
    "IgnoreAllegianceRequests",
    "IgnoreFellowshipRequests",
    "InvertMouseLook",
    "LetPlayersGiveYouItems",
    "AutoTrackCombatTargets",
    "DisplayTooltips",
    "AttemptToDeceivePlayers",
    "RunAsDefaultMovement",
    "StayInChatModeAfterSend",
    "RightClickToMouseLook",
    "VividTargetIndicator",
    "SelectSelf",
    "SkillHealSelf",
    "SkillHealOther",
    "CombatEat",
    "CombatDrink",
    "NextMonster",
    "PreviousMonster",
    "ClosestMonster",
    "NextPlayer",
    "PreviousPlayer",
    "ClosestPlayer",
    "SnowAngelState",
    "WarmHands",
    "CurtseyState",
    "AFKState",
    "MeditateState",
    "TradePanel",
    "LogOut",
    "DoubleSlashLow",
    "DoubleSlashMed",
    "DoubleSlashHigh",
    "TripleSlashLow",
    "TripleSlashMed",
    "TripleSlashHigh",
    "DoubleThrustLow",
    "DoubleThrustMed",
    "DoubleThrustHigh",
    "TripleThrustLow",
    "TripleThrustMed",
    "TripleThrustHigh",
    "MagicPowerUp01Purple",
    "MagicPowerUp02Purple",
    "MagicPowerUp03Purple",
    "MagicPowerUp04Purple",
    "MagicPowerUp05Purple",
    "MagicPowerUp06Purple",
    "MagicPowerUp07Purple",
    "MagicPowerUp08Purple",
    "MagicPowerUp09Purple",
    "MagicPowerUp10Purple",
    "Helper",
    "Pickup5",
    "Pickup10",
    "Pickup15",
    "Pickup20",
    "HouseRecall",
    "AtlatlCombat",
    "ThrownShieldCombat",
    "SitState",
    "SitCrossleggedState",
    "SitBackState",
    "PointLeftState",
    "PointRightState",
    "TalktotheHandState",
    "PointDownState",
    "DrudgeDanceState",
    "PossumState",
    "ReadState",
    "ThinkerState",
    "HaveASeatState",
    "AtEaseState",
    "NudgeLeft",
    "NudgeRight",
    "PointLeft",
    "PointRight",
    "PointDown",
    "Knock",
    "ScanHorizon",
    "DrudgeDance",
    "HaveASeat",
    "LifestoneRecall",
    "CharacterOptionsPanel",
    "SoundAndGraphicsPanel",
    "HelpfulSpellsPanel",
    "HarmfulSpellsPanel",
    "CharacterInformationPanel",
    "LinkStatusPanel",
    "VitaePanel",
    "ShareFellowshipXP",
    "ShareFellowshipLoot",
    "AcceptCorpseLooting",
    "IgnoreTradeRequests",
    "DisableWeather",
    "DisableHouseEffect",
    "StretchUI",
    "ShowRadarCoordinates",
    "ShowSpellDurations",
    "MuteOnLosingFocus",
    "Fishing",
    "MarketplaceRecall",
    "EnterPKLite",
    "AllegianceChat",
    "AutomaticallyAcceptFellowshipRequests",
    "Reply",
    "MonarchReply",
    "PatronReply",
    "ToggleCraftingChanceOfSuccessDialog",
    "UseClosestUnopenedCorpse",
    "UseNextUnopenedCorpse",
    "IssueSlashCommand",
    "AllegianceHometownRecall",
    "PKArenaRecall",
    "OffhandSlashHigh",
    "OffhandSlashMed",
    "OffhandSlashLow",
    "OffhandThrustHigh",
    "OffhandThrustMed",
    "OffhandThrustLow",
    "OffhandDoubleSlashLow",
    "OffhandDoubleSlashMed",
    "OffhandDoubleSlashHigh",
    "OffhandTripleSlashLow",
    "OffhandTripleSlashMed",
    "OffhandTripleSlashHigh",
    "OffhandDoubleThrustLow",
    "OffhandDoubleThrustMed",
    "OffhandDoubleThrustHigh",
    "OffhandTripleThrustLow",
    "OffhandTripleThrustMed",
    "OffhandTripleThrustHigh",
    "OffhandKick",
    "AttackHigh4",
    "AttackMed4",
    "AttackLow4",
    "AttackHigh5",
    "AttackMed5",
    "AttackLow5",
    "AttackHigh6",
    "AttackMed6",
    "AttackLow6",
    "PunchFastHigh",
    "PunchFastMed",
    "PunchFastLow",
    "PunchSlowHigh",
    "PunchSlowMed",
    "PunchSlowLow",
    "OffhandPunchFastHigh",
    "OffhandPunchFastMed",
    "OffhandPunchFastLow",
    "OffhandPunchSlowHigh",
    "OffhandPunchSlowMed",
    "OffhandPunchSlowLow",
    "AI_TelegraphCast",
];

/// `string2command(name)` (`movement.md` §3.2.1's reader of `command_names`; `ui/chat.md`
/// §1.10 step 1, A·R294): ONE linear pass, `i = 0 … N−1`, `_strnicmp(s, command_names[i],
/// strlen(s) + 1) == 0` → `command_ids[i]` — a whole-string, case-insensitive compare (the
/// terminator is compared, so no prefix or extension matches). No two names collide
/// ignoring case, so the first hit is the only one. A miss is retail's 0; here `None`.
pub fn string2command(name: &str) -> Option<u32> {
    COMMAND_NAMES_11_6096
        .iter()
        .position(|n| n.eq_ignore_ascii_case(name))
        .and_then(|i| COMMAND_IDS_11_6096.get(i).copied())
}

/// Every command whose full `u32` the specs pin: `movement.md` §3.1 plus the fourteen
/// `animation.md` §3.7 styles.
pub const KNOWN_COMMANDS: [u32; 26] = [
    command::READY,
    command::WALK_FORWARD,
    command::WALK_BACKWARDS,
    command::RUN_FORWARD,
    command::TURN_RIGHT,
    command::TURN_LEFT,
    command::SIDE_STEP_RIGHT,
    command::SIDE_STEP_LEFT,
    command::FALLEN,
    command::DEAD,
    command::FALLING,
    0x8000_003C, // HandCombat
    command::NON_COMBAT,
    0x8000_003E, // SwordCombat
    0x8000_003F, // BowCombat
    0x8000_0040, // SwordShieldCombat
    0x8000_0041, // CrossbowCombat
    0x8000_0044, // TwoHandedSwordCombat
    0x8000_0046, // DualWieldCombat
    0x8000_0047, // ThrownWeaponCombat
    0x8000_0049, // Magic
    0x8000_00E8, // BowNoAmmo
    0x8000_00E9, // CrossBowNoAmmo
    0x8000_013B, // AtlatlCombat
    0x8000_013C, // ThrownShieldCombat
    0x4100_0012, // a no-jump forward command (§3.7's [0x41000012–14] family)
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn class_bits_split_the_specced_commands() {
        assert!(is_cyclic(command::WALK_FORWARD));
        assert!(is_cyclic(command::RUN_FORWARD));
        // TurnRight/SideStepRight carry BOTH the cyclic and the modifier bit (§3.1).
        assert!(is_cyclic(command::TURN_RIGHT) && is_modifier(command::TURN_RIGHT));
        assert!(is_cyclic(command::SIDE_STEP_RIGHT) && is_modifier(command::SIDE_STEP_RIGHT));
        assert!(is_style(command::NON_COMBAT) && !is_cyclic(command::NON_COMBAT));
        assert!(!is_action(command::READY));
    }

    #[test]
    fn packing_is_the_low_word_and_round_trips_the_known_set() {
        for c in KNOWN_COMMANDS {
            assert_eq!(resolve_index(pack_index(c)), Some(c), "{c:#010X}");
        }
        assert_eq!(pack_index(command::WALK_FORWARD), 5);
        assert_eq!(pack_index(command::NON_COMBAT), 0x3D);
    }

    #[test]
    fn an_index_past_the_table_resolves_to_none_rather_than_a_guess() {
        assert_eq!(resolve_index(COMMAND_INDEX_MAX + 1), None);
        assert_eq!(resolve_index(0x0100), Some(0x0900_0100));
    }

    #[test]
    fn the_table_keeps_the_low_word_invariant_and_the_prose_commands() {
        // §3.2: `command_ids[i] & 0xFFFF == i`.
        for (i, c) in COMMAND_IDS_11_6096.iter().enumerate() {
            assert_eq!(*c & 0xFFFF, i as u32, "{c:#010X} at {i:#05X}");
        }
        // §3.2.1's build tag: LogOut is 0x11E here, and 0x11B is AFKState.
        assert_eq!(resolve_index(0x11E), Some(0x1000_011E));
        assert_eq!(resolve_index(0x11B), Some(0x4300_011B));
        assert_eq!(resolve_index(0x0A0), Some(0x1000_00A0));
    }

    #[test]
    fn invalid_hold_key_inherits_the_state_key() {
        assert_eq!(
            HoldKey::resolve(HoldKey::Invalid, HoldKey::Run),
            HoldKey::Run
        );
        assert_eq!(
            HoldKey::resolve(HoldKey::None, HoldKey::Run),
            HoldKey::None,
            "an explicit None must not inherit Run"
        );
    }
}

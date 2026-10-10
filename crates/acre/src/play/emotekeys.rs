//! The emote and stance keys' table (`physics/movement.md` §3.9.2 (b), A·R327): the 91
//! InputAction → motion pairs `ACCmdInterp::InitializeEmoteInputActionHash` adds — 87 rows of
//! map `0x10000006` `Emotes`, four (Ready / Crouch / Sitting / Sleeping) of map 4
//! `MovementCommands`. Rendered from the spec's table (the 11.6096 column: §3.2's three-slot
//! insert at `0x10F` moves rows 25–41 and 81–91 off 11.4186's ids). Every motion's
//! command-table name equals its InputAction's name; none is ever on a command list.
//!
//! Also the `DoMotion` refusal lines (§3.9.2 (f) 6): the six literals `MovePlayer`'s answer
//! prints through `SendNotice_DisplayStringInfo(0x1A)`; every other code is silent.

/// `(InputAction, motion command)` — the hash's 91 `add(&key, &value)` calls, in the spec's order.
pub const EMOTE_KEYS: [(u32, u32); 91] = [
    (0x1000_0094, 0x4100_0003), // 1 `Ready` — stance, key Y
    (0x1000_0095, 0x4100_0012), // 2 `Crouch` — stance, key H
    (0x1000_0096, 0x4100_0013), // 3 `Sitting` — stance, key G
    (0x1000_0097, 0x4100_0014), // 4 `Sleeping` — stance, key B
    (0x1000_00CF, 0x4300_00EA), // 5 `ShakeFistState` — held state
    (0x1000_00C7, 0x4300_00EB), // 6 `PrayState` — held state
    (0x1000_00A1, 0x4300_00EC), // 7 `BowDeepState` — held state
    (0x1000_00A4, 0x4300_00ED), // 8 `ClapHandsState` — held state
    (0x1000_00A6, 0x4300_00EE), // 9 `CrossArmsState` — held state
    (0x1000_00D2, 0x4300_00EF), // 10 `ShiverState` — held state
    (0x1000_00BE, 0x4300_00F0), // 11 `PointState` — held state, key K
    (0x1000_00E6, 0x4300_00F1), // 12 `WaveState` — held state
    (0x1000_009B, 0x4300_00F2), // 13 `AkimboState` — held state
    (0x1000_00CA, 0x4300_00F3), // 14 `SaluteState` — held state
    (0x1000_00CD, 0x4300_00F4), // 15 `ScratchHeadState` — held state
    (0x1000_00E1, 0x4300_00F5), // 16 `TapFootState` — held state
    (0x1000_00B3, 0x4300_00F6), // 17 `LeanState` — held state
    (0x1000_00B0, 0x4300_00F7), // 18 `KneelState` — held state
    (0x1000_00BC, 0x4300_00F8), // 19 `PleadState` — held state
    (0x1000_009A, 0x4200_00F9), // 20 `ATOYOT` — held state
    (0x1000_00D9, 0x4300_00FA), // 21 `SlouchState` — held state
    (0x1000_00DE, 0x4300_00FB), // 22 `SurrenderState` — held state
    (0x1000_00EC, 0x4300_00FC), // 23 `WoahState` — held state
    (0x1000_00EA, 0x4300_00FD), // 24 `WindedState` — held state
    (0x1000_00DB, 0x4300_0118), // 25 `SnowAngelState` — held state
    (0x1000_00A8, 0x4300_011A), // 26 `CurtseyState` — held state
    (0x1000_0098, 0x4300_011B), // 27 `AFKState` — held state
    (0x1000_00B4, 0x4300_011C), // 28 `MeditateState` — held state
    (0x1000_00D5, 0x4300_013D), // 29 `SitState` — held state
    (0x1000_00D7, 0x4300_013E), // 30 `SitCrossleggedState` — held state
    (0x1000_00D6, 0x4300_013F), // 31 `SitBackState` — held state
    (0x1000_00C2, 0x4300_0140), // 32 `PointLeftState` — held state
    (0x1000_00C4, 0x4300_0141), // 33 `PointRightState` — held state
    (0x1000_00DF, 0x4300_0142), // 34 `TalktotheHandState` — held state
    (0x1000_00C0, 0x4300_0143), // 35 `PointDownState` — held state
    (0x1000_00AA, 0x4300_0144), // 36 `DrudgeDanceState` — held state
    (0x1000_00C5, 0x4300_0145), // 37 `PossumState` — held state
    (0x1000_00C8, 0x4300_0146), // 38 `ReadState` — held state
    (0x1000_00E3, 0x4300_0147), // 39 `ThinkerState` — held state
    (0x1000_00AC, 0x4300_0148), // 40 `HaveASeatState` — held state
    (0x1000_009C, 0x4300_0149), // 41 `AtEaseState` — held state
    (0x1000_00A2, 0x1300_004C), // 42 `Cheer` — one-shot action, key O
    (0x1000_00A7, 0x1300_007F), // 43 `Cry` — one-shot action, key U
    (0x1000_00CE, 0x1300_0079), // 44 `ShakeFist` — one-shot action
    (0x1000_009D, 0x1300_007A), // 45 `Beckon` — one-shot action
    (0x1000_009E, 0x1300_007B), // 46 `BeSeeingYou` — one-shot action
    (0x1000_009F, 0x1300_007C), // 47 `BlowKiss` — one-shot action
    (0x1000_00A0, 0x1300_007D), // 48 `BowDeep` — one-shot action
    (0x1000_00A3, 0x1300_007E), // 49 `ClapHands` — one-shot action
    (0x1000_00B2, 0x1300_0080), // 50 `Laugh` — one-shot action, key I
    (0x1000_00B6, 0x1300_0081), // 51 `MimeEat` — one-shot action
    (0x1000_00B5, 0x1300_0082), // 52 `MimeDrink` — one-shot action
    (0x1000_00B8, 0x1300_0083), // 53 `Nod` — one-shot action
    (0x1000_00BD, 0x1300_0084), // 54 `Point` — one-shot action
    (0x1000_00D0, 0x1300_0085), // 55 `ShakeHead` — one-shot action
    (0x1000_00D4, 0x1300_0086), // 56 `Shrug` — one-shot action
    (0x1000_00E5, 0x1300_0087), // 57 `Wave` — one-shot action, key J
    (0x1000_0099, 0x1300_0088), // 58 `Akimbo` — one-shot action
    (0x1000_00AD, 0x1300_0089), // 59 `HeartyLaugh` — one-shot action
    (0x1000_00C9, 0x1300_008A), // 60 `Salute` — one-shot action
    (0x1000_00CC, 0x1300_008B), // 61 `ScratchHead` — one-shot action
    (0x1000_00DA, 0x1300_008C), // 62 `SmackHead` — one-shot action
    (0x1000_00E0, 0x1300_008D), // 63 `TapFoot` — one-shot action
    (0x1000_00E8, 0x1300_008E), // 64 `WaveHigh` — one-shot action
    (0x1000_00E7, 0x1300_008F), // 65 `WaveLow` — one-shot action
    (0x1000_00ED, 0x1300_0090), // 66 `YawnStretch` — one-shot action
    (0x1000_00A5, 0x1300_0091), // 67 `Cringe` — one-shot action
    (0x1000_00AF, 0x1300_0092), // 68 `Kneel` — one-shot action
    (0x1000_00BB, 0x1300_0093), // 69 `Plead` — one-shot action
    (0x1000_00D1, 0x1300_0094), // 70 `Shiver` — one-shot action
    (0x1000_00D3, 0x1300_0095), // 71 `Shoo` — one-shot action
    (0x1000_00D8, 0x1300_0096), // 72 `Slouch` — one-shot action
    (0x1000_00DC, 0x1300_0097), // 73 `Spit` — one-shot action
    (0x1000_00DD, 0x1300_0098), // 74 `Surrender` — one-shot action
    (0x1000_00EB, 0x1300_0099), // 75 `Woah` — one-shot action
    (0x1000_00E9, 0x1300_009A), // 76 `Winded` — one-shot action
    (0x1000_00EE, 0x1200_009B), // 77 `YMCA` — one-shot action
    (0x1000_00C6, 0x1300_00CA), // 78 `Pray` — one-shot action
    (0x1000_00B7, 0x1300_00CB), // 79 `Mock` — one-shot action
    (0x1000_00E2, 0x1300_00CC), // 80 `Teapot` — one-shot action
    (0x1000_00E4, 0x1300_0119), // 81 `WarmHands` — one-shot action
    (0x1000_00B9, 0x1300_014A), // 82 `NudgeLeft` — one-shot action
    (0x1000_00BA, 0x1300_014B), // 83 `NudgeRight` — one-shot action
    (0x1000_00C1, 0x1300_014C), // 84 `PointLeft` — one-shot action
    (0x1000_00C3, 0x1300_014D), // 85 `PointRight` — one-shot action
    (0x1000_00BF, 0x1300_014E), // 86 `PointDown` — one-shot action
    (0x1000_00B1, 0x1300_014F), // 87 `Knock` — one-shot action
    (0x1000_00CB, 0x1300_0150), // 88 `ScanHorizon` — one-shot action
    (0x1000_00A9, 0x1300_0151), // 89 `DrudgeDance` — one-shot action
    (0x1000_00AB, 0x1300_0152), // 90 `HaveASeat` — one-shot action
    (0x1000_00AE, 0x1300_0135), // 91 `Helper` — one-shot action
];

/// The motion a key's InputAction issues, or `None` — a miss returns FALSE from `OnAction` and
/// the event goes on to the input handlers (§3.9.2 (a) 3).
pub fn motion_for(action: u32) -> Option<u32> {
    EMOTE_KEYS
        .iter()
        .find(|(a, _)| *a == action)
        .map(|(_, m)| *m)
}

/// `MovePlayer`'s answer as a line (§3.9.2 (f) 6): the six codes with a literal, exact, no
/// period; `0x44` has no producer in the client. Any other code (`0x24`, `0x43`, `0x45`, …) is
/// silent.
pub fn refusal_line(code: u32) -> Option<&'static str> {
    match code {
        0x3E => Some("You are too tired to move!"),
        0x3F => Some("You can't crouch while in combat mode"),
        0x40 => Some("You can't sit down while in combat mode"),
        0x41 => Some("You can't lie down while in combat mode"),
        0x42 => Some("You can't use chat emotes in combat mode"),
        0x44 => Some("You can't use chat emotes from this position"),
        _ => None,
    }
}

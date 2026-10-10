//! The two vocabularies the chat band reads — `specs/types/enums.md` §9.2 / §9.3 and
//! `messages-outbound.md` §3.12.5 / §3.12.6.
//!
//! ## The chat-type space has three statements and no two of them agree
//!
//! | Source | What it is | Values |
//! |---|---|---|
//! | `eChatTypes` | the PDB enum | a dense `0x00`…`0x19`, **26 members** |
//! | `LogTextTypeToString` | the client's own name table | 27 names in 32 cases |
//! | `IsLegalChannel` | what `@squelch` may filter | **14** values |
//!
//! > **The enum's last value is not a bound.** `0x19` is `eTextTypeTotalNumChannels`
//! > in the enum — a *count* — and **`Salvaging`** in the client's own table, which
//! > `IsLegalChannel` accepts as squelchable. **`0x1F Admin_Tell`** is in the table and
//! > in the enum not at all. `0x1A`…`0x1E` render as `Unknown` rather than being
//! > refused. A decoder that range-checks against the enum rejects a legal chat type.
//!
//! [`chat_type_name`] is the **name table**, `0x00`…`0x1F`, and that is the vocabulary
//! this client uses. [`is_legal_channel`] is the squelchable fourteen.
//!
//! **Chat type 1 `All` is a wildcard, not a channel** — the only value the name table
//! names that `IsLegalChannel` refuses, and `SquelchInfo::IsSquelched(1)` is true only
//! when every one of the target's 128 bits is set.
//!
//! ## The channel id is a bitfield, not an index
//!
//! Every one of the nineteen ids the client can name is a **single set bit**: a decoder
//! may mask and must not index. The id space is larger than the client's table and the
//! hole runs **both ways** — eighteen `*_ChannelID` PDB constants the client has no
//! name for (rendered as the literal `<unknown>`), and exactly one channel the client
//! names that no PDB constant does, `0x04000000 FellowBroadcast`.
//!
//! ## `ChatTypeEnum` is a *different* enum with a confusable name
//!
//! It is the **Turbine Chat** room selector of §3.12.9 — `Undef 0, Allegiance 1,
//! General 2, Trade 3, LFG 4, Roleplay 5, Society 6, SocietyCelHan 7, SocietyEldWeb 8,
//! SocietyRadBlo 9, Olthoi 10` — shares no value space with `eChatTypes`, and is never
//! a `chat_type` field. Its eleven members are why `0x0295` carries **ten** room ids
//! (`Undef` is not a room), and the tracker's wire order is not this order.
//!
//! **There is no General and no Trade channel in the AC1 protocol at all** (§3.12.9).
//! They are rooms on a separate service; what this protocol carries about them is their
//! ids ([`ac_proto::chatevents::ChatRoomTracker`]) and the notices of §3.13.8.

use ac_proto::outbound::ActionPayload;

/// The nineteen channels `ChannelSystem::GetChannelName` can name, in id order —
/// `(bit, display name)`.
///
/// This is the client's **display** table. `GetChannelID`'s alias chain
/// ([`channel_id`]) resolves what a player types.
pub const CHANNELS: [(u32, &str); 19] = [
    (0x0000_0001, "Abuse"),
    (0x0000_0002, "Admin"),
    (0x0000_0004, "Audit"),
    (0x0000_0008, "Advocate 1"),
    (0x0000_0010, "Advocate 2"),
    (0x0000_0020, "Advocate 3"),
    (0x0000_0200, "Sentinel"),
    (0x0000_0400, "Help"),
    (0x0000_0800, "Fellowship"),
    (0x0000_1000, "Vassals"),
    (0x0000_2000, "Patron"),
    (0x0000_4000, "Monarch"),
    (0x0100_0000, "Co-vassals"),
    (0x0200_0000, "Allegiance"),
    (0x0400_0000, "FellowBroadcast"),
    (0x0800_0000, "Celestial Hand"),
    (0x1000_0000, "Eldrytch Web"),
    (0x2000_0000, "Radiant Blood"),
    (0x4000_0000, "Olthoi"),
];

/// What the client prints when `GetChannelName` has no case for an id. The path exists
/// and **retail traffic never exercises it**: all 28,033 captured channel words name an
/// id the table carries.
pub const UNKNOWN_CHANNEL: &str = "<unknown>";

/// The `@channel` aliases, from `GetChannelID`'s `_stricmp` chain — `(alias, bit)`.
///
/// Single-build evidence (11.4186), unlike the ids and display names, which are read
/// out of both images. **`0x04000000 FellowBroadcast` has no alias**: nothing a player
/// can type resolves to it, which is why it is the one channel with a display name and
/// no PDB constant.
pub const CHANNEL_ALIASES: [(&str, u32); 45] = [
    ("abuse", 0x0000_0001),
    ("ad", 0x0000_0002),
    ("admin", 0x0000_0002),
    ("au", 0x0000_0004),
    ("audit", 0x0000_0004),
    ("av", 0x0000_0008),
    ("av1", 0x0000_0008),
    ("advocate", 0x0000_0008),
    ("advocate1", 0x0000_0008),
    ("av2", 0x0000_0010),
    ("advocate2", 0x0000_0010),
    ("av3", 0x0000_0020),
    ("advocate3", 0x0000_0020),
    ("sent", 0x0000_0200),
    ("sentinel", 0x0000_0200),
    ("help", 0x0000_0400),
    ("fellowship", 0x0000_0800),
    ("fellows", 0x0000_0800),
    ("fellow", 0x0000_0800),
    ("f", 0x0000_0800),
    ("group", 0x0000_0800),
    ("g", 0x0000_0800),
    ("party", 0x0000_0800),
    ("vassals", 0x0000_1000),
    ("vassal", 0x0000_1000),
    ("v", 0x0000_1000),
    ("patron", 0x0000_2000),
    ("p", 0x0000_2000),
    ("monarch", 0x0000_4000),
    ("m", 0x0000_4000),
    ("co-vassals", 0x0100_0000),
    ("covassals", 0x0100_0000),
    ("covassal", 0x0100_0000),
    ("c", 0x0100_0000),
    ("allegiance", 0x0200_0000),
    ("a", 0x0200_0000),
    ("ab", 0x0200_0000),
    ("celestialhand", 0x0800_0000),
    ("celhan", 0x0800_0000),
    ("eldrytchweb", 0x1000_0000),
    ("eldweb", 0x1000_0000),
    ("radiantblood", 0x2000_0000),
    ("radblo", 0x2000_0000),
    ("olthoi", 0x4000_0000),
    ("ol", 0x4000_0000),
];

/// The one channel the client names that no `*_ChannelID` PDB constant does. Kept as a
/// named constant because §3.12.5 makes its absence a *finding*, not a footnote.
pub const FELLOW_BROADCAST: u32 = 0x0400_0000;

/// The display name for a channel bit, or `None` when the client would print
/// [`UNKNOWN_CHANNEL`].
pub fn channel_name(bit: u32) -> Option<&'static str> {
    CHANNELS.iter().find(|(b, _)| *b == bit).map(|(_, n)| *n)
}

/// Resolve a `@channel` argument the way `GetChannelID` does — case-insensitively,
/// returning `0` for anything it does not know.
///
/// Zero is the client's own "no such channel" answer and it is what
/// [`crate::send::channel_on`] refuses on; it is never put on the wire.
pub fn channel_id(alias: &str) -> u32 {
    let lower = alias.to_ascii_lowercase();
    CHANNEL_ALIASES
        .iter()
        .find(|(a, _)| *a == lower)
        .map(|(_, b)| *b)
        .unwrap_or(0)
}

/// Is `bit` a single set bit? §9.3's checked claim, and the reason a decoder may mask
/// and must not index.
pub fn is_single_bit(bit: u32) -> bool {
    bit != 0 && bit.is_power_of_two()
}

/// The client's own chat-type name table, `LogTextTypeToString` — **27 names over
/// `0x00`…`0x1F`**, not the PDB enum.
///
/// `0x19` is `Salvaging` (the enum calls it a *count*) and `0x1F` is `Admin_Tell` (the
/// enum has no member for it). `0x1A`…`0x1E` are absent here and render as `Unknown`.
pub const CHAT_TYPES: [(u32, &str); 27] = [
    (0x00, "Default"),
    (0x01, "All"),
    (0x02, "Speech"),
    (0x03, "Tell"),
    (0x04, "Speech_Direct_Send"),
    (0x05, "System"),
    (0x06, "Combat"),
    (0x07, "Magic"),
    (0x08, "Channel"),
    (0x09, "Channel_Send"),
    (0x0A, "Social"),
    (0x0B, "Social_Send"),
    (0x0C, "Emote"),
    (0x0D, "Advancement"),
    (0x0E, "Abuse"),
    (0x0F, "Help"),
    (0x10, "Appraisal"),
    (0x11, "Spellcasting"),
    (0x12, "Allegiance"),
    (0x13, "Fellowship"),
    (0x14, "World_Broadcast"),
    (0x15, "Combat_Enemy"),
    (0x16, "Combat_Self"),
    (0x17, "Recall"),
    (0x18, "Craft"),
    (0x19, "Salvaging"),
    (0x1F, "Admin_Tell"),
];

/// What the client renders for a value inside the table's bound that it has no name
/// for — `0x1A`…`0x1E`. It **prints** this rather than refusing the message.
pub const UNKNOWN_CHAT_TYPE: &str = "Unknown";

/// The **fourteen** chat types `@squelch` may filter, from `IsLegalChannel`.
///
/// `1 All` is deliberately **not** in this set: it is the wildcard, handled separately
/// by [`ac_proto::chatevents::SquelchInfo::is_squelched`].
pub const SQUELCHABLE: [u32; 14] = [
    0x02, 0x03, 0x06, 0x07, 0x0C, 0x10, 0x11, 0x12, 0x13, 0x15, 0x16, 0x17, 0x18, 0x19,
];

/// The name table's answer for a chat type. `None` only for a value outside
/// `0x00`…`0x1F`; the five holes inside the bound answer `Some(`[`UNKNOWN_CHAT_TYPE`]`)`,
/// which is what the client prints.
pub fn chat_type_name(chat_type: u32) -> Option<&'static str> {
    if chat_type > 0x1F {
        return None;
    }
    Some(
        CHAT_TYPES
            .iter()
            .find(|(v, _)| *v == chat_type)
            .map(|(_, n)| *n)
            .unwrap_or(UNKNOWN_CHAT_TYPE),
    )
}

/// `LogTextTypeEnumMapper::IsLegalChannel` — may `@squelch` filter this chat type?
pub fn is_legal_channel(chat_type: u32) -> bool {
    SQUELCHABLE.contains(&chat_type)
}

/// Resolve a `-<chat-type-name>` argument the way `LogTextTypeFromString` does. An
/// unrecognised name **prints an error and sends nothing** (§3.12.3), which is why this
/// returns `Option` rather than a default.
pub fn chat_type_from_name(name: &str) -> Option<u32> {
    CHAT_TYPES
        .iter()
        .find(|(_, n)| n.eq_ignore_ascii_case(name))
        .map(|(v, _)| *v)
}

/// The `ChatTypeEnum` Turbine room selector (§3.12.9) — a **second, unrelated enum**
/// whose name invites confusion with `eChatTypes`. `Undef 0` is not a room, which is
/// why `0x0295` carries ten ids and not eleven.
pub const TURBINE_ROOMS: [(u32, &str); 11] = [
    (0, "Undef"),
    (1, "Allegiance"),
    (2, "General"),
    (3, "Trade"),
    (4, "LFG"),
    (5, "Roleplay"),
    (6, "Society"),
    (7, "SocietyCelHan"),
    (8, "SocietyEldWeb"),
    (9, "SocietyRadBlo"),
    (10, "Olthoi"),
];

// -------------------------------------------------------------------------------------
// `PlayerOption` — `types/enums.md` §9.4
// -------------------------------------------------------------------------------------

/// The whole 52-value `PlayerOption` ordinal (plus 11.6096's `0x34`), as
/// `types/enums.md` §9.4's table gives it: `(ordinal, name, field, bit)`.
///
/// **The ordinal is what goes on the wire**, on
/// `CM_Character::Event_PlayerOptionChangedEvent 0x0005 {u32 option, u32 value}`
/// (`messages-outbound.md` §3.13.7). The two bitfields are the *client's own storage*
/// and never cross it — they are carried here because §9.4 is explicit that the ordinal
/// is not monotone in either field and crosses between them three times, so a client
/// that derives one from the other gets it wrong in both directions.
///
/// `field` is `1` for `options_` and `2` for `options2_`.
pub const PLAYER_OPTIONS: [(u32, &str, u8, u32); 53] = [
    (0x00, "AutoRepeatAttack", 1, 0x0000_0002),
    (0x01, "IgnoreAllegianceRequests", 1, 0x0000_0004),
    (0x02, "IgnoreFellowshipRequests", 1, 0x0000_0008),
    (0x03, "IgnoreTradeRequests", 1, 0x0002_0000),
    (0x04, "DisableMostWeatherEffects", 1, 0x0001_0000),
    (0x05, "PersistentAtDay", 2, 0x0000_0001),
    (0x06, "AllowGive", 1, 0x0000_0040),
    (0x07, "ViewCombatTarget", 1, 0x0000_0080),
    (0x08, "ShowTooltips", 1, 0x0000_0100),
    (0x09, "UseDeception", 1, 0x0000_0200),
    (0x0A, "ToggleRun", 1, 0x0000_0400),
    (0x0B, "StayInChatMode", 1, 0x0000_0800),
    (0x0C, "AdvancedCombatUI", 1, 0x0000_1000),
    (0x0D, "AutoTarget", 1, 0x0000_2000),
    (0x0E, "VividTargetingIndicator", 1, 0x0000_8000),
    (0x0F, "FellowshipShareXP", 1, 0x0004_0000),
    (0x10, "AcceptLootPermits", 1, 0x0008_0000),
    (0x11, "FellowshipShareLoot", 1, 0x0010_0000),
    (0x12, "FellowshipAutoAcceptRequests", 1, 0x2000_0000),
    (0x13, "SideBySideVitals", 1, 0x0020_0000),
    (0x14, "CoordinatesOnRadar", 1, 0x0040_0000),
    (0x15, "SpellDuration", 1, 0x0080_0000),
    (0x16, "DisableHouseRestrictionEffects", 1, 0x0200_0000),
    (0x17, "DragItemOnPlayerOpensSecureTrade", 1, 0x0400_0000),
    (0x18, "DisplayAllegianceLogonNotifications", 1, 0x0800_0000),
    (0x19, "UseChargeAttack", 1, 0x1000_0000),
    (0x1A, "UseCraftSuccessDialog", 1, 0x8000_0000),
    (0x1B, "HearAllegianceChat", 1, 0x4000_0000),
    (0x1C, "DisplayDateOfBirth", 2, 0x0000_0002),
    (0x1D, "DisplayAge", 2, 0x0000_0020),
    (0x1E, "DisplayChessRank", 2, 0x0000_0004),
    (0x1F, "DisplayFishingSkill", 2, 0x0000_0008),
    (0x20, "DisplayNumberDeaths", 2, 0x0000_0010),
    (0x21, "DisplayTimeStamps", 2, 0x0000_0040),
    (0x22, "SalvageMultiple", 2, 0x0000_0080),
    (0x23, "HearGeneralChat", 2, 0x0000_0100),
    (0x24, "HearTradeChat", 2, 0x0000_0200),
    (0x25, "HearLFGChat", 2, 0x0000_0400),
    (0x26, "HearRoleplayChat", 2, 0x0000_0800),
    (0x27, "AppearOffline", 2, 0x0000_1000),
    (0x28, "DisplayNumberCharacterTitles", 2, 0x0000_2000),
    (0x29, "MainPackPreferred", 2, 0x0000_4000),
    (0x2A, "LeadMissileTargets", 2, 0x0000_8000),
    (0x2B, "UseFastMissiles", 2, 0x0001_0000),
    (0x2C, "FilterLanguage", 2, 0x0002_0000),
    (0x2D, "ConfirmVolatileRareUse", 2, 0x0004_0000),
    (0x2E, "HearSocietyChat", 2, 0x0008_0000),
    (0x2F, "ShowHelm", 2, 0x0010_0000),
    (0x30, "DisableDistanceFog", 2, 0x0020_0000),
    (0x31, "UseMouseTurning", 2, 0x0040_0000),
    (0x32, "ShowCloak", 2, 0x0080_0000),
    (0x33, "LockUI", 2, 0x0100_0000),
    // §9.4.1: 11.6096 handles this and 11.4186 does not. 11.4186's `PlayerOption` enum
    // spells the same value `TotalNumberOfPlayerOptions`, so a client that takes the
    // 2013 terminator as a bound loses it.
    (0x34, "(2015 only, unnamed in 2013)", 2, 0x0200_0000),
];

/// The five `PlayerOption`s a fellowship reads (`messages-outbound.md` §3.13.7), and the
/// two "ignore this kind of request" flags either social graph consults.
pub mod player_option {
    /// A swear request aimed at a player with this set is refused outright.
    pub const IGNORE_ALLEGIANCE_REQUESTS: u32 = 0x01;
    /// A recruit aimed at a player with this set is refused outright.
    pub const IGNORE_FELLOWSHIP_REQUESTS: u32 = 0x02;
    /// `0x00A2 FellowshipCreate`'s second word **snapshots** this one.
    pub const FELLOWSHIP_SHARE_XP: u32 = 0x0F;
    pub const ACCEPT_LOOT_PERMITS: u32 = 0x10;
    /// Echoed back per member as `Fellow::_share_loot` (`messages-inbound.md` §3.14.3).
    pub const FELLOWSHIP_SHARE_LOOT: u32 = 0x11;
    /// `AutoAcceptFellowRequest` in the bitfield enum — §9.4 warns that the two enums
    /// name this ordinal differently and that keying by name loses it. **Mutually
    /// exclusive with [`IGNORE_FELLOWSHIP_REQUESTS`]** (§9.4).
    pub const FELLOWSHIP_AUTO_ACCEPT_REQUESTS: u32 = 0x12;
}

/// The name §9.4's table gives an ordinal, or `None` for one past `0x34`.
pub fn player_option_name(option: u32) -> Option<&'static str> {
    PLAYER_OPTIONS
        .iter()
        .find(|(v, ..)| *v == option)
        .map(|(_, n, ..)| *n)
}

/// `CPlayerModule::IsAutoSaveOption` (`messages-outbound.md` §3.20): the ordinals that
/// flip through `0x0005` at once *instead of* dirtying the module for the bulk `0x01A1`
/// save — twenty-one in 11.4186, and `0x34` HearPKDeaths added in 11.6096 (`ui/panels.md`
/// §6.10.2 item 6: 22).
pub const AUTO_SAVE_OPTIONS: [u32; 22] = [
    0x00, 0x01, 0x02, 0x0F, 0x10, 0x11, 0x12, 0x19, 0x1B, 0x23, 0x24, 0x25, 0x26, 0x27, 0x2A, 0x2B,
    0x2E, 0x2F, 0x31, 0x32, 0x33, 0x34,
];

pub fn is_auto_save_option(option: u32) -> bool {
    AUTO_SAVE_OPTIONS.contains(&option)
}

/// `UIOption_Checkbox::Apply` → `CPlayerModule::OnChanged` → the one `0x0005` call site:
/// **flipping an option publishes it immediately** (§3.13.7).
///
/// Nothing here keeps a copy of the option's value. The two bitfields are the client's
/// own storage and this crate holds no player module — a caller that wants to remember
/// what it set remembers it itself, which is the same second-source-of-truth rule the
/// rest of `ac-social` follows.
pub fn set_player_option(option: u32, value: bool) -> ActionPayload {
    ActionPayload::PlayerOptionChanged {
        option,
        value: u32::from(value),
    }
}

#[cfg(test)]
mod option_tests {
    use super::*;

    /// §9.4's own verification: the two bitfields **partition** the ordinal exactly, and
    /// `27 + 25 = 52 = TotalNumberOfPlayerOptions`. `0x34` is 11.6096's extra and sits
    /// one bit past 11.4186's `options2_` maximum, so it is excluded from the count.
    #[test]
    fn the_two_bitfields_partition_the_ordinal() {
        let base: Vec<_> = PLAYER_OPTIONS.iter().filter(|(v, ..)| *v < 0x34).collect();
        assert_eq!(base.len(), 52);
        assert_eq!(base.iter().filter(|(_, _, f, _)| *f == 1).count(), 27);
        assert_eq!(base.iter().filter(|(_, _, f, _)| *f == 2).count(), 25);
        // Every ordinal appears once, densely, from 0.
        for (i, (v, ..)) in PLAYER_OPTIONS.iter().enumerate() {
            assert_eq!(*v as usize, i);
        }
        // No bit is claimed twice inside one field.
        for field in [1u8, 2] {
            let mut seen = 0u32;
            for (_, name, _, bit) in PLAYER_OPTIONS.iter().filter(|(_, _, f, _)| *f == field) {
                assert_eq!(seen & bit, 0, "{name} re-uses a bit in options{field}_");
                seen |= bit;
            }
        }
    }

    /// §9.4: the ordinal crosses between the two fields **three** times as it counts up,
    /// and inside a field it is not monotone in the bit. Both are stated as traps, so
    /// both are pinned.
    #[test]
    fn the_ordinal_is_not_derivable_from_the_bitfields() {
        let crossings = PLAYER_OPTIONS
            .windows(2)
            .filter(|w| w[0].2 != w[1].2)
            .count();
        assert_eq!(crossings, 3, "0x05 out, 0x06 back, 0x1C out");
        assert_eq!(player_option_name(0x05), Some("PersistentAtDay"));
        // 0x1A is 0x80000000 and 0x1B is 0x40000000 — the bit goes *down*.
        assert!(PLAYER_OPTIONS[0x1A].3 > PLAYER_OPTIONS[0x1B].3);
    }

    /// The two ordinals the two enums name differently (§9.4) — keyed by value here,
    /// which is the whole point.
    #[test]
    fn the_two_renamed_ordinals_are_keyed_by_value() {
        assert_eq!(
            player_option_name(player_option::FELLOWSHIP_AUTO_ACCEPT_REQUESTS),
            Some("FellowshipAutoAcceptRequests")
        );
        assert_eq!(player_option_name(0x21), Some("DisplayTimeStamps"));
    }

    #[test]
    fn the_option_sender_writes_the_ordinal_then_the_value() {
        let a = set_player_option(player_option::FELLOWSHIP_SHARE_LOOT, true);
        assert_eq!(
            a,
            ActionPayload::PlayerOptionChanged {
                option: 0x11,
                value: 1
            }
        );
        assert_eq!(
            set_player_option(player_option::IGNORE_FELLOWSHIP_REQUESTS, false),
            ActionPayload::PlayerOptionChanged {
                option: 0x02,
                value: 0
            }
        );
    }

    #[test]
    fn the_2015_only_ordinal_is_present_and_past_the_2013_maximum() {
        assert_eq!(PLAYER_OPTIONS[0x34].0, 0x34);
        assert_eq!(PLAYER_OPTIONS[0x34].3, 0x0200_0000);
        assert_eq!(PLAYER_OPTIONS[0x33].3, 0x0100_0000);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ac_proto::chatevents::ChatRoomTracker;

    /// §9.3's checked claim: every named channel is one bit.
    #[test]
    fn every_named_channel_is_a_single_bit() {
        for (bit, name) in CHANNELS {
            assert!(is_single_bit(bit), "{name} = {bit:#010x} is not one bit");
        }
        assert!(!is_single_bit(0));
        assert!(!is_single_bit(0x0000_0C00), "a mask is not a channel");
    }

    /// The reverse hole, as a test rather than a note: `FellowBroadcast` is named by
    /// the display table and reachable by **no** alias.
    #[test]
    fn fellow_broadcast_is_named_and_unreachable() {
        assert_eq!(channel_name(FELLOW_BROADCAST), Some("FellowBroadcast"));
        assert!(CHANNEL_ALIASES.iter().all(|(_, b)| *b != FELLOW_BROADCAST));
    }

    #[test]
    fn aliases_resolve_case_insensitively_and_unknowns_are_zero() {
        assert_eq!(channel_id("f"), 0x0000_0800);
        assert_eq!(channel_id("FELLOWSHIP"), 0x0000_0800);
        assert_eq!(channel_id("Party"), 0x0000_0800);
        assert_eq!(channel_id("general"), 0, "General is not an AC1 channel");
        assert_eq!(channel_id("trade"), 0, "nor is Trade");
        assert_eq!(channel_id(""), 0);
    }

    /// Every alias resolves to a channel the display table can name — otherwise a
    /// player could join a channel whose broadcasts render as `<unknown>`.
    #[test]
    fn every_alias_names_a_channel_the_client_can_display() {
        for (alias, bit) in CHANNEL_ALIASES {
            assert!(channel_name(bit).is_some(), "{alias} -> {bit:#010x}");
        }
    }

    /// **The trap, as a gate**: the name table and the PDB enum must disagree at both
    /// ends. If they ever lined up, one of the two readings would be wrong.
    #[test]
    fn the_name_table_is_not_the_enum() {
        assert_eq!(chat_type_name(0x19), Some("Salvaging"));
        assert!(is_legal_channel(0x19), "the enum's `count` is squelchable");
        assert_eq!(chat_type_name(0x1F), Some("Admin_Tell"));
        assert_eq!(chat_type_name(0x1A), Some(UNKNOWN_CHAT_TYPE));
        assert_eq!(chat_type_name(0x1E), Some(UNKNOWN_CHAT_TYPE));
        assert_eq!(chat_type_name(0x20), None);
    }

    #[test]
    fn the_squelchable_set_is_exactly_fourteen_and_excludes_the_wildcard() {
        assert_eq!(SQUELCHABLE.len(), 14);
        assert!(!is_legal_channel(1), "`All` is a wildcard, not a channel");
        assert!(!is_legal_channel(0));
        for t in SQUELCHABLE {
            assert!(chat_type_name(t).is_some_and(|n| n != UNKNOWN_CHAT_TYPE));
        }
    }

    #[test]
    fn chat_type_names_round_trip_through_the_squelch_argument_parser() {
        for (v, n) in CHAT_TYPES {
            assert_eq!(chat_type_from_name(n), Some(v));
        }
        assert_eq!(chat_type_from_name("spellcasting"), Some(0x11));
        assert_eq!(chat_type_from_name("nonsense"), None);
    }

    /// The two enums share a name shape and nothing else. This is the join that keeps
    /// a caller from indexing the room tracker by `eChatTypes`.
    #[test]
    fn the_turbine_room_enum_is_not_the_chat_type_enum() {
        // Ten rooms on the wire, eleven enum members — `Undef` is not a room.
        assert_eq!(TURBINE_ROOMS.len(), 11);
        assert_eq!(ChatRoomTracker::SLOT_NAMES.len(), 10);
        // Olthoi is enum value 10 and wire slot 5.
        assert_eq!(TURBINE_ROOMS[10], (10, "Olthoi"));
        assert_eq!(ChatRoomTracker::SLOT_NAMES[5], "olthoi");
        // And the two vocabularies disagree about what value 10 means.
        assert_eq!(chat_type_name(10), Some("Social"));
    }
}

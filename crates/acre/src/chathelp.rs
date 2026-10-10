//! The `@help` texts — `ui/chat.md` §2.3, the client's own `.rdata` literals, each `Help*`
//! body called with Summary (1) — the `@help` overview and the group listings — or
//! Detailed (2) — `@help <name>`. Where a body has one text it serves both types.

use crate::chatcmd::HelpType;
use ac_social::vocab::{channel_id, channel_name};

/// Which `Help*` body a row carries.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HelpKind {
    AllGroup,
    AllegiancesGroup,
    Allegiance,
    Motd,
    Speaker,
    ChannelsGroup,
    StupidChannelHack,
    JoinChat,
    LeaveChat,
    ChattingGroup,
    ChatToggle,
    NoTell,
    Reply,
    ReTell,
    Say,
    Tell,
    Afk,
    DeathGroup,
    Consent,
    Corpse,
    Die,
    Lifestone,
    Marketplace,
    Permit,
    PkArena,
    PklArena,
    Emote,
    EmoteList,
    FillComponents,
    LoadFile,
    Friends,
    House,
    HouseAvailableList,
    Squelch,
    /// Rows 87–90 name `HelpMessageTypes`; it REPLACES the out string (§2.9) —
    /// `DoHelp` renders it from the squelch list, so it has no summary here.
    MessageTypes,
    StatusGroup,
    Age,
    Birth,
    Day,
    Endurance,
    FrameRate,
    Loc,
    PkLite,
    Version,
    SaveUi,
    LoadUi,
    SaveAutoUi,
    LoadAutoUi,
    LockUi,
    TextGroup,
    Clear,
    Filter,
    UnFilter,
    SetOutput,
    Title,
    TurbineAllegiance,
    TurbineGeneral,
    TurbineTrade,
    TurbineLfg,
    TurbineRoleplay,
    TurbineSociety,
    TurbineOlthoi,
}

const MOTD_LINE: &str = "@allegiance motd - Displays or sets the message of the day for your allegiance, see @help motd for more information.\n";

/// The `@help <group> - …` line a group prints in the overview (§1.8), where §2.3 states
/// one; `None` for a kind that has no such line.
pub fn overview_line(kind: HelpKind) -> Option<&'static str> {
    Some(match kind {
        HelpKind::AllGroup => "@help commands - Lists all commands.\n",
        HelpKind::AllegiancesGroup => {
            "@help allegiances - Commands to help you deal with your Allegiance.\n"
        }
        HelpKind::ChannelsGroup => {
            "@help channels - How to communicate with people in your allegiance or fellowship.\n"
        }
        HelpKind::ChattingGroup => "@help chatting - How to chat publically and privately.\n",
        HelpKind::DeathGroup => {
            "@help death - Commands for making, finding, and looting corpses.\n"
        }
        HelpKind::Emote => "@help emote - How to perform text and action emotes.\n",
        HelpKind::FillComponents => {
            "@help fillcomps - A command to help you buy components in bulk.\n"
        }
        HelpKind::Friends => "@help friends - Commands to help you manage your friends list.\n",
        HelpKind::House => {
            "@help house - Commands that help you manage your house, including guest and storage management.\n"
        }
        HelpKind::Squelch => {
            "@help squelch - Commands that let you block out messages from other players.\n"
        }
        HelpKind::StatusGroup => "@help status - Commands that display useful information.\n",
        HelpKind::TextGroup => "@help text - Commands that help you manage your text window.\n",
        HelpKind::SaveUi => {
            "@help saveui <filename> - Saves the current user interface layout to disk. If a file name is provided the layout will be saved using provided file name.\n"
        }
        HelpKind::LoadUi => {
            "@help loadui <filename> - Loads a previously saved user interface layout from disk using the provided file name.\n"
        }
        _ => return None,
    })
}

/// The one-line `@<name> - …` summary (Summary type). `name` is the row's own word, which
/// only the channel rows' body reads.
pub fn summary(kind: HelpKind, name: &str) -> Option<String> {
    use HelpKind as K;
    let s: &str = match kind {
        K::AllGroup => "@help commands - Lists all commands.\n",
        K::AllegiancesGroup => "@help allegiances - Commands to help you deal with your Allegiance.\n",
        K::Allegiance => "@allegiance - Commands to help manage your allegiance.\n",
        K::Motd => MOTD_LINE,
        K::Speaker => "@speaker - No longer used, see @allegiance officer for a similar command.\n",
        K::ChannelsGroup => "@help channels - How to communicate with people in your allegiance or fellowship.\n",
        K::StupidChannelHack => {
            let display = channel_name(channel_id(name)).unwrap_or(ac_social::vocab::UNKNOWN_CHANNEL);
            return Some(format!("@{name} - Sends a broadcast to your {display}.\n"));
        }
        K::JoinChat => "@join <channel tag> - Allows you to hear and speak on the given channel.\n",
        K::LeaveChat => "@leave <channel tag> - Prevents you from hearing or speaking on the given channel.\n",
        K::ChattingGroup => "@help chatting - How to chat publically and privately.\n",
        K::ChatToggle => "@chat - Sets whether or not you receive normal chat.\n",
        K::NoTell => "@notell - Sets whether or not you receive @tell's.\n",
        K::Reply => "@reply - Sends some text to the last person who @tell'd you.\n@pr - Sends some text to the last person who @p'd you.\n@mr - Sends some text to the last person who @m'd you.\n",
        K::ReTell => "@retell - Sends some text to the last person you @tell'd.\n",
        K::Say => "@say - Says some text to everyone around you.",
        K::Tell => "@tell - Sends a private message to another character.\n",
        K::Afk => "@afk - Set your away-from-keyboard status.\n",
        K::DeathGroup => "@help death - Commands for making, finding, and looting corpses.\n",
        K::Consent => "@consent - Commands to help you manage the corpse-looting permissions that others give you.\n",
        K::Corpse => "@corpse - Displays the location of your last outdoor death.\n",
        K::Die => "@die - Kills your character and leaves a corpse, returning you to your lifestone.\n",
        K::Lifestone => "@lifestone - Returns you to the last lifestone you used without killing you.\n",
        K::Marketplace => "@marketplace - Teleports you to the Marketplace of Dereth.\n",
        K::Permit => "@permit - Commands to give or revoke permission for others to loot your corpse.\n",
        K::PkArena => "@pkarena - Teleports you to the PK Arena. You must be PK to use this command.\n",
        K::PklArena => "@pklarena - Teleports you to the PKL Arena. You must be PKL to use this command.\n",
        K::Emote => "@emote - Performs a text emote.\n@emotes - Lists all standard emotes.\n",
        K::EmoteList => return Some(EMOTE_LIST.to_string()),
        K::FillComponents => "@fillcomps - Helps you buy components in bulk.\n",
        K::LoadFile => "@loadfile - Reads in the given text file and executes each line in the chat entry field.\n",
        K::Friends => "@friends - Helps you manage your friends list.\n",
        K::House => "@house - Commands that help you manage your house, including guest and storage management.\n",
        K::HouseAvailableList => "@hslist <house type> - Lists the number and, if appropriate, positions of houses currently available for purchase. Types include: Apartment, Cottage, Villa, Mansion\n",
        K::Squelch => "@squelch - Squelches a character or account.\n@unsquelch - Unsquelches a squelched character or account.\n@messagetypes - Lists all types of messages that can be squelched or filtered.\n",
        K::MessageTypes => return None,
        K::StatusGroup => "@help status - Commands that display useful information.\n",
        K::Age => "@age - Displays your total gameplay time.\n",
        K::Birth => "@birth - Displays when your character was created.\n",
        K::Day => "@day - A toggle that lightens the outdoor landscape. Note that this command may take several seconds to take effect. \n",
        K::Endurance => "@endurance - Explains how endurance affects your character.\n",
        K::FrameRate => "@framerate - Toggles the framerate display.\n",
        K::Loc => "@loc - Displays your current position.\n",
        K::PkLite => "@pklite - Sets your status to Player Killer Lite. Type @help pklite for more details.\n",
        K::Version => "@version - Tells you what version of the software you are using.\n",
        K::SaveUi => "@saveui <filename> - Saves the current user interface.\n",
        K::LoadUi => "@loadui <filename> - Loads a previously saved user interface.\n",
        K::SaveAutoUi => "@saveautoui - Saves the current user interface to be loaded for specific character and resolution.\n",
        K::LoadAutoUi => "@loadautoui - Forces a previously saved layout to load for this user and resolution.\n",
        K::LockUi => "@lockui - Toggles the locked state of the UI layout.\n",
        K::TextGroup => "@help text - Commands that help you manage your text window.\n",
        K::Clear => "@clear - Clears the chat box of all text.\n",
        K::Filter => "@filter - Commands to filter out incoming messages.\n",
        K::UnFilter => "@unfilter - Commands to remove filters from incoming messages.\n",
        K::SetOutput => "@log - Commands to echo chat text to a logfile.\n",
        K::Title => "@title <new title> - Sets the title of the popup chat window.\n",
        K::TurbineAllegiance => "@a - Sends a message to your Allegiance. Also: @guild, @gu\n",
        K::TurbineGeneral => "@general - Sends a message to the global General chat channel. Also: @cg\n",
        K::TurbineTrade => "@trade - Sends a message to the global Trade chat channel. Also: @ct\n",
        K::TurbineLfg => "@lfg - Sends a message to the global Looking For Group (LFG) chat channel. Also: @clfg\n",
        K::TurbineRoleplay => "@roleplay - Sends a message to the global Roleplay chat channel. Also: @crp\n",
        K::TurbineSociety => "@society - Sends a message to the your Society chat channel. Also: @soc\n",
        K::TurbineOlthoi => "@olthoi - If you are an Olthoi, sends a message to the global Olthoi chat channel. Also: @o\n",
    };
    Some(s.to_string())
}

/// The six `HelpStupidChannelHack(Summary)` lines for `a`, `c`, `m`, `p`, `v`, `f` (§2.3) —
/// the channels group's list, nested in the chatting and commands lists.
fn channel_lines() -> String {
    ["a", "c", "m", "p", "v", "f"]
        .iter()
        .map(|n| summary(HelpKind::StupidChannelHack, n).unwrap_or_default())
        .collect::<Vec<_>>()
        .concat()
}

/// The detailed block (Detailed type) — printed after the seed in place of the summary
/// (§1.8); `None` where the body has one text (the summary serves both) or §2.3 states none.
pub fn detailed(kind: HelpKind) -> Option<String> {
    use HelpKind as K;
    let s: String = match kind {
        // §2.3 (A·R313): the five nested groups' DETAIL arms (member lists, no headers),
        // the six channel lines after the allegiance list, then the literals.
        K::AllGroup => [
            detailed(K::AllegiancesGroup).unwrap_or_default(),
            channel_lines(),
            detailed(K::ChattingGroup).unwrap_or_default(),
            detailed(K::DeathGroup).unwrap_or_default(),
            summary(K::Emote, "").unwrap_or_default(),
            summary(K::FillComponents, "").unwrap_or_default(),
            summary(K::SaveUi, "").unwrap_or_default(),
            summary(K::LoadUi, "").unwrap_or_default(),
            summary(K::SaveUi, "").unwrap_or_default(),
            summary(K::LoadUi, "").unwrap_or_default(),
            summary(K::LockUi, "").unwrap_or_default(),
            summary(K::Friends, "").unwrap_or_default(),
            summary(K::House, "").unwrap_or_default(),
            summary(K::Squelch, "").unwrap_or_default(),
            detailed(K::StatusGroup).unwrap_or_default(),
            detailed(K::TextGroup).unwrap_or_default(),
        ]
        .concat(),
        K::AllegiancesGroup => [
            "@allegiance - Commands to help manage your allegiance.\n".to_string(),
            MOTD_LINE.to_string(),
        ]
        .concat(),
        K::Allegiance => concat!(
            "@allegiance boot [-account] <name> - Removes a character from your allegiance.\n",
            "@allegiance ban <add/remove> <name> - Bans all characters on the given character's account from your allegiance (and boots them too!)\n",
            "@allegiance ban list - List the characters whose accounts are banned from your allegiance.\n",
            " WARNING! Officers banning or booting a character by account could wind up in a situation where they are no longer in the allegiance if they boot a character that is above them in the hierarchy.\n",
            "@allegiance info <name> - Requests information on a member of your allegiance.\n",
            "@allegiance chat <on/off> - Turn allegiance chat on and off.\n",
            "@allegiance chat kick <name>[, <reason>] - Kick a player temporarily from the allegiance chat room.\n",
            "@allegiance chat gag <name> - Gags a player so that they cannot see or speak in the allegiance chat room for 5 minutes.\n",
            "@allegiance chat ungag <name> - Ungags a gagged allegiance member so that they may once again see and speak in the allegiance chat room.\n",
            "@allegiance broadcast <message> - Broadcast a message to the entire allegiance. Limited to 10/day. Also: @ab\n",
            "@allegiance officer <add/set> <level #> <name> - Assigns the position of officer, with the given level of permissions, to the named character.\n",
            "@allegiance officer <remove> <name> - Removed the named character as an allegiance officer.\n",
            "@allegiance officer clear - Clears all officer positions.\n",
            "@allegiance officer [list] - list your allegiance officer. Can be used by anyone in an allegiance.\n",
            "@allegiance title set <level #> <title> - Sets the title of the given officer level.\n",
            "@allegiance title clear - Clears all officer titles.\n",
            "@allegiance title [list] - Lists all the officer titles for your allegiance.\n",
            "@allegiance name <set/clear> - Displays, sets, or clears the name of your allegiance.\n",
            "@allegiance lock <on/off/toggle/check> - Locks, unlocks, or displays the locked state of your allegiance.\n",
            "@allegiance lock bypass <clear/name> - Sets, clears, or displays a single character as an approved vassal. That character may then swear into a locked allegiance.\n",
            "@allegiance hometown - Recalls you to your allegiance bindstone, if your allegiance has tied to one.\n",
        )
        .to_string()
            + MOTD_LINE,
        K::Motd => concat!(
            "@allegiance motd - Displays the message of the day for your allegiance.\n",
            "@allegiance motd set <text> - Sets the MOTD. Can only be used by monarchs.\n",
            "@allegiance motd clear- Clears the MOTD. Can only be used by monarchs.\n",
        )
        .to_string(),
        K::ChannelsGroup => channel_lines(),
        // §2.3 (A·R313): `@retell` after the reply lines, the six channel lines after
        // `@tell`; `@say`'s literal has no `\n`, so it runs into `@tell`'s line.
        K::ChattingGroup => [
            K::ChatToggle,
            K::NoTell,
            K::Reply,
            K::ReTell,
            K::Say,
            K::Tell,
        ]
        .iter()
        .map(|k| summary(*k, "").unwrap_or_default())
        .chain([channel_lines(), summary(K::Afk, "").unwrap_or_default()])
        .collect::<Vec<_>>()
        .concat(),
        K::ChatToggle => "@chat <on/off> - Sets whether or not you receive normal chat. When set to \"off\", you will no longer receive any spoken speech (normal chat).  However, you will still receive tells.\n".to_string(),
        K::NoTell => "@notell <on/off> - Sets whether or not you receive @tells. When set to \"on\", you will not receive any tells.\n".to_string(),
        K::Reply => concat!(
            "@reply <text> - Sends the text to the last person who @tell'd you. You may also use @r or @rp.\n",
            "@pr <text> - Sends the text to the last vassal who used @p to send  you a message.\n",
            "@mr <text> - Sends the text to the last person who used @m to send  you a message. This only works for monarchs.\n",
        )
        .to_string(),
        K::ReTell => "@retell <text> - Sends the text to the last person you @tell'd. You may also use @rt.\n".to_string(),
        K::Say => "@say <text> - Says the text to the all the people around you. This is useful when your normal default chat is set to some other channel -- for instance, when you have selected Talk to Fellows as your default.\nAlso: @s\n".to_string(),
        K::Tell => "@tell <name>, <text>  - Sends a long-distance, private message to the specified character. Note that you must put a comma after the character's name.\nAlso: @t, @send, @whisper, @w\n".to_string(),
        K::Afk => concat!(
            "@afk - Turns on AFK (away-from-keyboard) mode. When set to AFK, other players that send you directed chatyou will receive a customizable message that your are not currently at the keyboard.\n",
            "@afk on - Turns on AFK mode. …\n",
            "@afk off - Turn off AFK mode.\n",
            "@afk msg <message> - Set the message that will be sent to players that send you directed chat while you are in AFK mode. Issuing \"@afk msg\" with no message will set your AFK message back to the default. Your custom AFK message is limited to 192 characters.\n",
        )
        .to_string(),
        K::DeathGroup => [
            K::Permit,
            K::Consent,
            K::Corpse,
            K::Die,
            K::Lifestone,
            K::Marketplace,
            K::PkArena,
            K::PklArena,
        ]
        .iter()
        .map(|k| summary(*k, "").unwrap_or_default())
        .collect::<Vec<_>>()
        .concat(),
        K::Consent => concat!(
            "The @consent commands allow you to display and manage your corpse-looting consent list. This list lets you control whether others may permit you to loot their corpse and also allows you to monitor who has given you permission. You may have a maximum of 20 separate permissions at any given time. You will not be able to loot a corpse that was the victim of a player killer, even if its owner has given you permission. Also, players who have squelched you are not able to permit you to loot their corpse. Note that you can toggle your consent on/off via the Character Options panel as well as through these commands.\n",
            "@consent on - Turns on your ability to accept permissions from other players.\n",
            "@consent off - Turns off your ability to accept permissions from other players.\n",
            "@consent who - Lists those who have given you permission to loot their corpses.\n",
            "@consent remove <name> - Removes the permission a player granted to you.\n",
            "@consent clear - Clears your entire consent list.\n\n",
        )
        .to_string(),
        K::Corpse => "@corpse - Displays the location of your last outdoor death. Even if your corpse has disappeared or if you have subsequently died indoors, typing this command will display your last outdoor corpse location.\n".to_string(),
        K::Die => "@die - If you wish to kill your character and leave a corpse, you may use the @die command.  This will result in your character's death, you will leave behind a corpse with some of your items, and you will appear at your lifestone.  If you wish to travel to your lifestone without leaving behind a corpse, you may use the @lifestone command.\n".to_string(),
        K::Permit => concat!(
            "The @permit command gives or revokes corpse-looting permissions to other players. You can permit other players to loot any one of your corpses. You may not @permit a player again until he or she has looted your corpse. Permissions expire either after one hour or when the permitted player logs off. If you were killed by a player killer, no one can loot your corpse except you or your killer, even if you give someone else permission.\n",
            "@permit add <name> - Allows another player to loot your corpse.\n",
            "@permit remove <name> - Removes permission to access your corpse from the named character.\n",
            "Type @help consent for more details on corpse looting.\n",
        )
        .to_string(),
        K::Emote => concat!(
            "The @emote command causes your character to emote some text, by performing an action in the third person. For example, if you typed the following while logged in as a character named Arville:\n",
            "    @emote looks around the town curiously.\n",
            "then the chat windows of everyone around you would display:\n",
            "    Arville looks around the town curiously.\n",
            "You can use any of these shorter forms of the command as well:\n",
            "         @e <text>\n",
            "         @em <text>\n",
            "         ; <text>\n",
            "         : <text>\n\n",
            "You can also use a variety of standard emotes. These emotes come with special animations as well as text. Type @emotes to see a list.\n\n",
        )
        .to_string(),
        K::FillComponents => concat!(
            "The @fillcomps command assists in the bulk purchase of spell components. It is the sole interface for filling the buy list, which is the column of red zeros to the right in your components panel. To designate which components you would like to buy, change the zeros to the number of each component you would like to buy. The types of components you can buy are scarabs, herbs, powders, potions, and talismans.\n\n",
            "This is the proper syntax: @fillcomps <component type> <pyreal value>\n\n",
            "@fillcomps - Fills the buy list with all of the components that are desired.\n",
            "@fillcomps <component type> - Fills the buy list with all of the components of the given type.\n",
            "@fillcomps <pyreal value> - Fills the buy list with all of the components until the total price of the components exceeds the given value.\n",
            "@fillcomps <component type> <pyreal value> - Fills the buy list with all of the components of the given type until the total price of components exceeds the given value.\n",
            "@fillcomps clear - Sets the requested amount for all components to zero.\n",
        )
        .to_string(),
        K::SaveUi => "@saveui <filename> - Saves the current user interface layout to disk using the provided file name. If no file name is provided the layout is saved with a name that is unique for your server, character and resolution.\n".to_string(),
        // §2.3 (A·R379): no closing `.` and no `\n` — not a word-swap of `saveui`'s.
        K::LoadUi => "@loadui <filename> - Loads a previously saved user interface layout from disk using the provided file name".to_string(),
        K::LoadFile => "usage: @loadfile filename\nThis command reads in the specified text file and executes every line as if you typed it in the chat entry field.  Essentially, this plays a script.\n".to_string(),
        K::Friends => concat!(
            "Every time someone on your friends list logs in or out, you will receive notification. In addition, you can query the online status of your friends list at any time. Your friends list can contain up to 50 characters.\n",
            "@friends - Shows all your current friends and indicates if any of them are online.\n",
            "@friends online - Shows your current online friends.\n",
            "@friends add <name> - Adds a character to your friends list.\n",
            "@friends remove <name> - Removes a character from your friends list.\n",
            "@friends remove -all - Clears your friends list.\n",
            "@friends old - Shows the characters who were on your old-style friends list prior to the January 2006 update, so you can move them to your new-style friends list if necessary.\n",
        )
        .to_string(),
        K::House => concat!(
            "@house abandon - Abandons your house.\n",
            "@house boot <name> - Removes a player from your house.\n",
            "@house boot -all - Removes everyone from your house.\n",
            "@house guest add <name> - Adds players to your house guest list.\n",
            "@house guest remove <name> - Removes players from your house guest list.\n",
            "@house guest add_allegiance - Adds your allegiance to the guest list.\n",
            "@house guest remove_allegiance - Removes your allegiance from the guest list.\n",
            "@house guest remove_all - Removes all guests from your house guest list.\n",
            "@house guest list - Shows the current guest list.\n",
            "@house recall - Teleports you to your house.\n",
            "@house storage add <name> - Gives a player permission to use your house storage.\n",
            "@house storage remove <name> - Removes permission to use your house storage from a player.\n",
            "@house storage add_allegiance - Grants storage permission to your allegiance.\n",
            "@house storage remove_allegiance - Removes storage permission from your allegiance.\n",
            "@house storage remove_all - Removes all storage permissions from guests.\n",
            "@house open - Creates an open house.\n",
            "@house close - Closes your house.\n",
            "@house hooks on|off - Makes the hooks in your house visible or invisible.\n",
            "@house mansion_recall - Teleports you to your allegiance mansion or villa.\n",
            "@house alleg_recall - Teleports you to your allegiance mansion or villa.\n",
            "@house available - See @hslist\n",
        )
        .to_string(),
        K::Squelch => concat!(
            "The @squelch commands let you block out messages from specific characters or players. The @unsquelch commands lets squelched messages reach you again. Use the options on these commands to squelch all message types or just some types of messages; one character or an entire account. You may have up to 32 players squelched at once. Note that NPCs cannot be permanently squelched.\n\n",
            "@squelch - Shows the current list of squelched characters.\n",
            "@squelch [-account] <name> - Squelches all messages from a character. With the account flag, this command also stops everything except normal chat coming from the target's other characters.\n",
            "@squelch [-message_type] <character> - This will filter out all text messages of a certain type  from a specific character.  For example, the following will filter out all tell messages from Oswald:\n",
            "     Example: @squelch -tell Oswald.\n",
            "@squelch -reply [-account] [-message_type] - This filters out all text messages from whoever last tell'd you. You may also use the -account flag and/or limit the squelch by indicating specific message types. For example, this will filter out all tell messages from the account of Oswald, assuming that Oswald was the last person who sent you an @tell:\n",
            "     Example: @squelch -reply -account -tell\n\n",
            "@unsquelch - Shows the current list of squelched characters.\n",
            "@unsquelch <name> - Removes all squelches from a character, including account squelch.\n",
            "@unsquelch [-message_type] <character> : This allows text messages of type message_type to come from a squelched character. For example the following allows assessment messages from a character name Oswald:\n",
            "     Example: @unsquelch -assessment Oswald\n",
            "@unsquelch -reply [-account] [-message_type] : This allows text messages of type message_type from whoever last sent you an @tell. For example, the following will allow any character on Oswald's account to once again send you @tells, assuming that Oswald was the last person who sent you an @tell:\n",
            "     Example: @squelch -reply -account -tell\n\n",
            "Type @messagetypes for a complete list of message types.\n",
        )
        .to_string(),
        K::StatusGroup => [
            K::Age,
            K::Birth,
            K::Day,
            K::Endurance,
            K::FrameRate,
            K::Loc,
            K::PkLite,
            K::Version,
        ]
        .iter()
        .map(|k| summary(*k, "").unwrap_or_default())
        .collect::<Vec<_>>()
        .concat(),
        K::Endurance => ENDURANCE.to_string(),
        K::Loc => "@loc - Displays your current position in your chat window. Use this information when you wish to submit a bug report.\n".to_string(),
        K::PkLite => "@pklite - Sets your status to Player Killer Lite (PK Lite). PK Lite characters can attack other PK Lite characters. They cannot, however, attack Player Killer (PK) characters. PK Lite characters operate under the same combat rules as PK characters, except that if you are killed  in a PK Lite battle, you will not accrue vitae and you will not drop any coins or items. Only Non-Player Killers may use this command to enter PK Lite. Dying in a PK Lite battle and logging off will restore your status to Non-Player Killer.\n".to_string(),
        K::TextGroup => [
            K::Clear,
            K::Filter,
            K::UnFilter,
            K::LoadFile,
            K::SetOutput,
            K::Title,
        ]
        .iter()
        .map(|k| summary(*k, "").unwrap_or_default())
        .collect::<Vec<_>>()
        .concat(),
        K::Filter => concat!(
            "The @filter commands filter out all incoming messages of a certain type. Type @messagetypes to see a list of the message types that you can filter.\n",
            "@filter - List all the filters currently in place.\n",
            "@filter <-message_type> - Filters out all incoming messages of a specific type. For example, the following will filter out all spellcasting text: \n",
            "     Example: @filter -spellcasting\n",
            "@filter -all - Filters out all incoming messages of all types.\n\n",
        )
        .to_string(),
        // §2.3 (A·R379): its own literal, not `@filter`'s word-swapped — two spaces after
        // `type.`, no no-argument line, ONE closing `\n`.
        K::UnFilter => concat!(
            "The @unfilter commands remove specific filters from your incoming messages. For a complete list of message types that you can filter, type @help messagetypes.\n",
            "@unfilter <-message_type> - Removes filters on incoming messages of a specific type.  For example, the following allows spellcasting text to resume:\n",
            "     Example: @unfilter -spellcasting\n",
            "@unfilter -all - Removes all filters on incoming messages of all types.\n",
        )
        .to_string(),
        K::SetOutput => concat!(
            "@log <name> - Echoes chat text to a logfile. All the information that appears in your chat window after you type this command will be copied into a text file. Choose the file you are copying to by naming it in the command. If this file already exists, it will add the additional text to the end of it. To turn off logging, simply retype @log.\n",
            "@log AClog.txt - Echoes chat text to a log file named Aclog.txt in your Asheron's Call directory. After you use this command, all the information that appears in your chat window will be written to a file in your Asheron's Call directory named Aclog.txt.\n",
            "@log - If you are currently copying the text in your chat window to a logfile, this command will stop the process.\n",
        )
        .to_string(),
        _ => return None,
    };
    Some(s)
}

/// `@help <name>` (§1.8): the text the body appends for its type — Detailed appends the
/// detailed block (§1.8's worked example: seed + `HelpCorpse`'s detailed text), and a body
/// with one text serves both types (§2.3).
pub fn help_output(kind: HelpKind, name: &str, ty: HelpType) -> Option<String> {
    let s = summary(kind, name)?;
    match ty {
        HelpType::Summary => Some(s),
        HelpType::Detailed => Some(detailed(kind).unwrap_or(s)),
    }
}

/// `HelpEmoteList` = the `@emotes` output — 41 names, hard-coded (the DAT table has 74).
pub const EMOTE_LIST: &str = "Standard Emotes:\nNote: These commands should be bound on either side by asterisks. (Example: *wave*)\nShakeFist; Beckon; BeSeeingYou; BlowKiss; BowDeep; ClapHands; Cry; Laugh; Nod; Point; Shrug; Wave; Akimbo; HeartyLaugh; Salute; TapFoot; WaveHigh; WaveLow; Yawn; Stretch; Cringe; Kneel; Plead; Shiver; Shoo; Slouch; Spit; Surrender; Woah; Winded; YMCA; Eat; Drink; Teapot; Pray; Mock; Cheer; Helper; Warm Hands; Scratch Head; Shake Head\n\n";

/// `@endurance`'s essay (§2.3).
pub const ENDURANCE: &str = concat!(
    "The endurance attribute has a number of abilities tied to it.\n",
    "First, some combination of strength and endurance (with endurance being more important) now allows one to regenerate hit points at a faster rate the higher one's endurance is.  This bonus is in addition to any regeneration spells one may have placed upon themselves.  This endurance regeneration bonus caps at around 110%.\n",
    "Second, the higher a player's Endurance, the less stamina one uses while attacking.  This benefit is tied to Endurance only, and it caps out at around 50% less stamina used per attack.  The minimum stamina used per attack remains one.\n",
    "Third, the higher a player's Endurance, the more likely they are not to use a point of stamina to successfully evade a missile or melee attack.  A player is required to have Melee Defense for melee attacks or Missile Defense for missile attacks trained or specialized in order for this specific ability to work.  This benefit is tied to Endurance only, and it caps out at around a 75% chance to avoid losing a point of stamina per successful evasion.\n",
    "Fourth, some combination of strength and endurance (the two are roughly of equivalent importance) now allows one to partially resist drain and harm attacks, up to a maximum of roughly 50%.\n",
    "Fifth, some combination of strength and endurance (the two are roughly of equivalent importance) now allows one to have a level of \"natural resistances\" to the 7 damage types, the same as a certain level of life protections.  This caps out at a 50% resistance (the equivalent to level 5 life prots) to these damage types.  This resistance is not additive to life protections: higher level life protections will overwrite these natural resistances, although life vulns will take these natural resistances into account, if the player does not have a higher level life protection cast upon him.\n",
    "The natural resistances, drain resistances, and regeneration rate info are now visible on the Character Information Panel, in what was once the Burden panel.  This panel now displays the above three Endurance benefits, the burden info, as well as information about your age, birth date, and number of deaths.\n",
    "The 5 categories for the endurance benefits are, in order from lowest benefit to highest: Poor, Mediocre, Hardy, Resilient, and Indomitable, with each range of benefits divided up equally amongst the 5 (e.g. Poor describes having anywhere from 1-10% resistance against drain health attacks, etc.).\n",
);

/// §1.8: the Note — printed first by both arms of `DoHelp` (the one literal).
pub const HELP_NOTE: &str =
    "\nNote: You may substitute a forward slash (/) for the at symbol (@).\n\n";

/// §1.8: the out string `DoHelp` seeds before calling a body with `Detailed`.
pub const HELP_SEED: &str = "For more information, type @help <command>.\n";

/// `DoHelp` with no argument (§1.8): the note, then `Available help:` and the group
/// summaries, in the stated order.
pub fn overview() -> (String, String) {
    let note = HELP_NOTE.to_string();
    let mut block = String::from("Available help:\n");
    for k in [
        HelpKind::AllegiancesGroup,
        HelpKind::ChannelsGroup,
        HelpKind::ChattingGroup,
        HelpKind::DeathGroup,
        HelpKind::Emote,
        HelpKind::FillComponents,
        HelpKind::Friends,
        HelpKind::House,
        HelpKind::Squelch,
        HelpKind::StatusGroup,
        HelpKind::TextGroup,
        HelpKind::AllGroup,
    ] {
        if let Some(l) = overview_line(k) {
            block.push_str(l);
        }
    }
    (note, block)
}

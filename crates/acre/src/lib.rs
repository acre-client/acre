//! `acre` — the headless Asheron's Call client (C2.4 login + WE·C2 world entry).
//!
//! Drives the connection lifecycle of `specs/net/session.md` against an ACEmulator
//! server: LoginRequest → ConnectRequest → ConnectResponse → (Connected) → receive and
//! reassemble the server's data stream → decode the **CharacterSet** = character
//! select — and then, WE·C2, from character select into the world: answer the DDD
//! interrogation (`0xF7E6` + the `0xF7EA` echo), send the enter pair
//! (`0xF7C8` request → server ready `0xF7DF` → `0xF657` CharacterEnterWorld) on the
//! reliable encrypted channel (`ac-net::send`, WE·C1), and consume the q10 object
//! stream (`ac-proto::objects`, WE·R3) until the PlayerCreate gate and the player's
//! own ObjectCreate place the character at a position — **in world**.
//!
//! Everything here is built from the specs and the `ac-net` / `ac-proto` crates.
//!
//! # Design
//!
//! [`Session`] is **I/O-free**: [`Session::start`], [`Session::on_datagram`] and
//! [`Session::select_character`] return [`Step`]s (datagrams to send, plus [`Event`]s
//! that happened), and the caller owns the socket and the clock. This is what lets the
//! same driver run live (`main.rs`) and be replayed byte-for-byte over a capture (the
//! `net-session` / `net-enterworld` parity checks).
//!
//! # Crypto
//!
//! The handshake is unsequenced and plain (`session.md` §4), and *reaching character
//! select* needs no keystream (inbound fragment data is plaintext). World entry does:
//! outbound reliable blobs ride sequenced packets whose checksum is encrypted with
//! the client→server keystream (seeded by the ConnectRequest's `IncomingSeed`), and
//! inbound sequenced packets are **verified** against the server→client keystream
//! (`OutgoingSeed`) — `crypto.md` §3.1/§3.6, both directions exercised by the
//! `net-send` parity check. A sequenced packet whose checksum does not verify is
//! dropped (surfaced as [`Event::ChecksumMismatch`]).

pub mod acreini;
pub mod advance;
pub mod appearance;
pub mod atmosphere;
pub mod auth;
pub mod bodies;
pub mod buildings;
pub mod chargen;
pub mod charselect;
pub mod chatcmd;
pub mod chathelp;
pub mod chatscroll;
pub mod clock;
pub mod cmdline;
pub mod combat;
pub mod contracts;
pub mod datfiles;
pub mod ddd_write;
pub mod debugline;
pub mod degrade;
pub mod directory;
pub mod display;
pub mod doorbump;
pub mod doors;
pub mod dynlight;
pub mod entry;
pub mod ext;
pub mod flow;
pub mod frametime;
pub mod hostdraw;
pub mod inq;
pub mod install;
pub mod items;
pub mod journal;
pub mod jumpbar;
pub mod keynames;
pub mod layoutfile;
pub mod locallang;
pub mod magic;
pub mod markers;
pub mod motions;
pub mod movement;
pub mod movie;
pub mod objmaint;
pub mod panels;
pub mod particles;
pub mod partlight;
pub mod play;
pub mod playerpose;
pub mod portalspace;
pub mod prefs;
pub mod present_log;
pub mod rangecheck;
pub mod records;
// Item PUB3 (`docs/audits/2026-10-09-publish-inventory.md` §2): the regression pins are the
// workshop's own checks (ADR 0009) and leave with the probes; the public export drops the file.
#[cfg(feature = "probes")]
pub mod regression;
pub mod residency;
pub mod scene;
pub mod scenetool;
pub mod script;
pub mod shadows;
pub mod social;
pub mod staticanim;
pub mod tunnel;
pub mod userfiles;
pub mod watchdog;
pub mod worldframe;
pub mod worldinteract;
pub mod worldmap;

use std::collections::BTreeMap;
use std::net::{IpAddr, SocketAddr};

use ac_character::advance::{Advancement, TitleChange, UpdateEffect};
use ac_character::sheet::{CharacterSheet, SheetField};
use ac_combat::{AttackRequest, CombatModel, ModeRequest, Reflection};
use ac_dat::charsheet::ExperienceTable;
use ac_inventory::{AnswerOutcome, Dispatch, InventoryModel};
use ac_magic::book::SpellBook;
use ac_magic::cast::{CastDecision, CastModel, Caster, ClosedCast};
use ac_magic::registry::{EnchantmentRegistry, RegistryEffect};
use ac_magic::spellbook::{Spellbook, SpellbookChange};
use ac_net::seq::NAK_MIN_SPACING_SECS;
use ac_net::session::{self, SessionHeader, SessionPacket};
use ac_net::{
    AcceptOutcome, BlobIdAllocator, KeySchedule, NetError, OptionalHeader, Reassembler,
    RecvDisposition, RecvState, SendChannel,
};
use ac_object::appraisal::{self, AppraisalProfile, AppraisalResponse, AppraiseDone};
use ac_object::registry::{ApplyOutcome, ObjectRegistry};
use ac_object::update::QualityUpdate;
use ac_object::{description, PlayerDescription, StatType, VitalId, WeenieObject};
use ac_physics::collide::{HouseAccess, HouseDb};
use ac_proto::allegianceevents::{AllegianceEvent, AllegianceEventMessage};
use ac_proto::answers::{AnswerMessage, ItemAnswer};
use ac_proto::chatevents::{ChatEvent, ChatEventMessage};
use ac_proto::combat::CombatAction;
use ac_proto::combatevents::CombatEventMessage;
use ac_proto::fellowevents::{FellowEvent, FellowEventMessage};
use ac_proto::inbound::opcode as in_op;
use ac_proto::interact::InteractAction;
use ac_proto::interactevents::{InteractEvent, InteractEventMessage};
use ac_proto::itemmana::QueryItemManaResponse;
use ac_proto::items::ItemAction;
use ac_proto::magicevents::{CastEffect, MagicEvent, MagicEventMessage};
use ac_proto::objects::{self, ObjectMessage};
use ac_proto::outbound::GameAction;
use ac_proto::queryage::QueryAgeResponse;
use ac_proto::titles::{TitleAction, TitleEvent, TitleEventMessage};
use ac_proto::trade::TradeAction;
use ac_proto::tradeevents::{TradeEvent, TradeEventMessage};
use ac_proto::train::TrainAction;
use ac_proto::vendor::{VendorAction, VendorInfo};
use ac_proto::{enter, DddInterrogationResponse, InboundMessage, PString};
pub use ac_proto::{CharacterSet, IterationSet, TaggedIterationList, WorldInfo};
use ac_social::{AllegianceModel, Audible, ChatModel, FellowshipModel, Received};
use ac_types::ObjectId;
use ac_world_interact::interact::Interactions;
use ac_world_interact::trade::TradeWindow;
use ac_world_interact::vendor::{self as vendor_layer, VendorModel};

/// The client version string the server validates (`session.md` §3.5, §4). ACE
/// terminates the handshake with `ClientVersionIncorrect` for anything but `"1802"`.
pub const CLIENT_VERSION: &str = "1802";

/// The reliable-channel queues the world-entry messages ride
/// (`messages-outbound.md` §3.7): `0xF7C8`/`0xF657` on the logon queue, `0xF7E6`
/// (and the `0xF7EA` echo) on the DDD/database queue. Both route to the **logon**
/// server (`Proto_UI::SendBlob` routes queues 4, 5, 8 there).
const QUEUE_LOGON: u16 = 4;
const QUEUE_DATABASE: u16 = 5;

/// Every GameAction rides **queue 3** (`messages-outbound.md` §3.1/§3.2:
/// `Proto_UI::SendToWeenie` wraps the blob on queue 3). Unlike queues 4/5/8 it does
/// **not** route to the logon server — it goes to the weenie/world connection, which
/// is the referred world connection when one exists and otherwise the only connection
/// there is.
const QUEUE_WEENIE: u16 = 3;
/// `Proto_UI::SendToControl`'s queue (`messages-outbound.md` §3.18): the only
/// client→server traffic ever seen on queue 2 is the `0xF6EA` resend request.
const QUEUE_CONTROL: u16 = ac_proto::objects::FORCE_OBJDESC_QUEUE;

/// The Session's console lines, silent under [`Session::quiet`] (item CRP1: a corpus replay
/// would print them per datagram over 130 M). Off by default — the game prints them.
macro_rules! say {
    ($quiet:expr, $($arg:tt)*) => {
        if !$quiet {
            println!($($arg)*);
        }
    };
}

/// `0xF7B0 WOrderHdr` — the ordered-game-event wrapper. Named here only so
/// [`Event::Unhandled`] can report the *inner* opcode of a wrapped message nothing
/// claimed; every band that decodes one has its own copy of the constant.
const GAME_EVENT_HDR: u32 = 0xF7B0;

/// `0xEA60 Admin Environs` (`net/messages-inbound.md` §3.23) — a top-level `CM_Admin` message.
const ADMIN_ENVIRONS: u32 = 0xEA60;

/// `0x01EA Character_ReturnPing` (`messages-inbound.md` §3.19) — the only answer to
/// `messages-outbound.md` §3.19's `0x01E9 RequestPing`. Both are empty; the client
/// times the round trip itself (`ui/panels.md` §6.14).
const RETURN_PING: u32 = 0x01EA;

/// **Item PSTORM1** — `CM_Misc`'s portal-storm band (`messages-inbound.md` §3.19): four
/// fixed-displacement dispatchers on the `0xF7B0` wrapper, queue 9. `Brewing` / `Imminent`
/// carry `{f32 level}`; `PortalStorm` / `Subsided` carry nothing.
const PORTAL_STORM_BREWING: u32 = 0x02C9;
/// `0x02CA Misc_PortalStormImminent` — `{f32 level}` (§3.19).
const PORTAL_STORM_IMMINENT: u32 = 0x02CA;
/// `0x02CB Misc_PortalStorm` — no payload: you were teleported (§3.19).
const PORTAL_STORM: u32 = 0x02CB;
/// `0x02CC Misc_PortalStormSubsided` — no payload (§3.19).
const PORTAL_STORM_SUBSIDED: u32 = 0x02CC;

/// **Item BARBER1** — `0x0075 Character_StartBarber` (`ui/barber.md` §1–§2, A·R466): the
/// `0xF7B0` wrapper, then sixteen dwords — fourteen DIDs and two `i32`s — 80 bytes in all.
const START_BARBER: u32 = 0x0075;
/// The whole `0x0075` blob: the 16-byte game-event head (opcode included) + 64.
const START_BARBER_LEN: usize = 80;

/// **Item PSTORM1** — one of §3.19's four portal-storm messages, decoded. The band is a
/// state machine, not a level feed: each message SETS `SendNotice_PortalStormLevel` —
/// `Brewing` / `Imminent` pass the wire float through, `Stormed` and `Subsided` force 0.0.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum PortalStormNotice {
    /// `0x02C9` — `SendNotice_PortalStormLevel(level)`.
    Brewing(f32),
    /// `0x02CA` — `SendNotice_PortalStormLevel(level)`.
    Imminent(f32),
    /// `0x02CB` — `SendNotice_PlayerPortalStormed` + `SendNotice_PortalStormLevel(0.0)`.
    Stormed,
    /// `0x02CC` — `SendNotice_PortalStormLevel(0.0)`.
    Subsided,
}

impl PortalStormNotice {
    /// The level `SendNotice_PortalStormLevel` carries (§3.19).
    pub fn level(self) -> f32 {
        match self {
            Self::Brewing(l) | Self::Imminent(l) => l,
            Self::Stormed | Self::Subsided => 0.0,
        }
    }

    /// The handler's hard-coded line, verbatim — literals in the binary, not string-table
    /// ids (§3.19). `Stormed` goes by `ClientSystem::AddTextToScroll` at `0x1A` (its `\n`
    /// is the literal's), the other three by `SendNotice_DisplayStringInfo(0x1A, …)`.
    pub fn line(self) -> &'static str {
        match self {
            Self::Brewing(_) => "This area is getting too crowded - a Portal Storm is brewing.",
            Self::Imminent(_) => "A Portal Storm is imminent - leave this crowded area!",
            Self::Stormed => "The Portal Storm has teleported you away from the crowded area!\n",
            Self::Subsided => "The Portal Storm has subsided",
        }
    }

    /// The chat type both paths use (§3.19).
    pub const CHAT_TYPE: u32 = 0x1A;

    /// `PS_PortalStorm` — the `PScriptType` member both handlers play (§3.19, A·R466).
    pub const PS_PORTAL_STORM: u32 = 0x73;

    /// The intensity the handler's one `play_script(PS_PortalStorm, …)` pushes: `Brewing` 0.0,
    /// `Imminent` 1.0 — not the wire level; `PortalStorm` / `Subsided` play nothing (§3.19).
    pub fn script_intensity(self) -> Option<f32> {
        match self {
            Self::Brewing(_) => Some(0.0),
            Self::Imminent(_) => Some(1.0),
            Self::Stormed | Self::Subsided => None,
        }
    }
}

/// **Item NW1** — `CPlayerSystem::Handle_AccountBooted`'s text (`net/messages-inbound.md`
/// §3.5.3, A·R401): `"You have been booted from Asheron's Call%s."` with the received reason
/// as it came (its own leading space included), or `" for Code of Conduct Violations"` when
/// the reason is empty or did not unpack.
pub fn account_booted_text(reason: Option<&ac_proto::wire::PString>) -> String {
    let reason = reason.map_or_else(
        || " for Code of Conduct Violations".to_string(),
        |p| p.text().into_owned(),
    );
    format!("You have been booted from Asheron's Call{reason}.")
}

/// **Item NW3** — `CPlayerSystem::Handle_AccountBanned`'s text (`net/messages-inbound.md`
/// §3.5.3, A·R413), both sentences image literals: `seconds ≤ 0` → *"You have been banned
/// from Asheron's Call%s."*; else *"You have been banned until %s%s. For ban appeals, please
/// visit support.turbine.com"* — the expiry, then the reason with nothing between. The
/// reason is the received string as it came, or EMPTY when it is empty or did not unpack
/// (no default clause). The expiry: `now_unix` (`Timer::get_real_time`, C `time(NULL)`)
/// rounded UP to the next whole minute when not on one, plus `seconds`, as C
/// `asctime(localtime(&t))` with its newline cut — `Www Mmm dd hh:mm:ss yyyy`, the day
/// space-padded, in the machine's own zone.
pub fn account_banned_text(
    seconds: i32,
    reason: Option<&ac_proto::wire::PString>,
    now_unix: i64,
) -> String {
    let reason = reason.map_or_else(String::new, |p| p.text().into_owned());
    if seconds <= 0 {
        return format!("You have been banned from Asheron's Call{reason}.");
    }
    let mut t = now_unix;
    if t.rem_euclid(60) != 0 {
        t += 60 - t.rem_euclid(60);
    }
    t += i64::from(seconds);
    format!(
        "You have been banned until {}{reason}. For ban appeals, please visit support.turbine.com",
        asctime_local(t)
    )
}

/// C `asctime(localtime(&t))` without its trailing newline: `"%.3s %.3s%3d %.2d:%.2d:%.2d %d"`
/// over the weekday, the month, the day, the time and the year — the zone conversion is
/// [`crate::panels::launched::local_time`], the one `localtime` this client has.
fn asctime_local(t: i64) -> String {
    const DAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let (y, mo, d, h, mi, s) = crate::panels::launched::local_time(t);
    // The local civil date's weekday: days since 1970-01-01 (a Thursday), Hinnant's
    // days-from-civil.
    let (yy, mm) = if mo <= 2 {
        (y - 1, i64::from(mo) + 9)
    } else {
        (y, i64::from(mo) - 3)
    };
    let era = yy.div_euclid(400);
    let yoe = yy - era * 400;
    let doy = (153 * mm + 2) / 5 + i64::from(d) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    let wday = (days + 4).rem_euclid(7) as usize;
    format!(
        "{} {}{:3} {:02}:{:02}:{:02} {}",
        DAYS[wday],
        MONTHS[(mo as usize).saturating_sub(1).min(11)],
        d,
        h,
        mi,
        s,
        y
    )
}

/// **Item NW1** — `CLCache::OnServerInterrogation`'s `itersWithKeys` (`net/messages-outbound.md`
/// §3.7.3, A·R401; `dat/dataid.md` §3.5): for each DAT in `CLCache::m_DatFiles`' order —
/// portal, language, cell, the order the three retail captures carry — the tag
/// `{data_subset_lm, data_set_lm}` from the file's own header and the set from its own
/// `0xFFFF0001` record; `itersWithoutKeys` empty, `dwFlags` 0, `clientLanguage` 1 (as
/// captured). `None` — send NOTHING — when any file or record cannot be read
/// (`LoadIterationList` failed). The record's 12 stored bytes are the set; the loader's
/// 4-byte lead (`dataid.md` §3.5's UNKNOWN) is not read.
pub fn ddd_response_from_install(install: &std::path::Path) -> Option<DddInterrogationResponse> {
    let mut lists = Vec::new();
    // [DERIVED — `net/messages-outbound.md` §3.7.3 (item NW1): `client_highres.dat`'s place in
    // `m_DatFiles` is not stated; it is not listed, as in the three captures.]
    // Item LF2 — `ui/prefs.md` §2.3.8 (c) (A·R421): the local file is the one
    // `SetLanguageInternal` opened, and `clientLanguage` is `GetLocalLanguage()` — its id.
    let lang = crate::locallang::current();
    for name in ["client_portal.dat", lang.file.as_str(), "client_cell_1.dat"] {
        let mut c = match ac_dat::Container::open(&install.join(name)) {
            Ok(c) => c,
            Err(e) => {
                println!("DDD: {name}: {e} — no 0xF7E6 will be sent (messages-outbound.md §3.7.3)");
                return None;
            }
        };
        let (set_lm, subset_lm) = (c.header().data_set, c.header().data_subset);
        let bytes = c
            .lookup(ac_types::DataId::new(0xFFFF_0001))
            .ok()
            .flatten()
            .and_then(|e| c.read(&e).ok());
        let Some(set) = bytes.and_then(|b| IterationSet::decode(&b).ok()) else {
            println!("DDD: {name}: its 0xFFFF0001 iteration list did not load — no 0xF7E6 will be sent (messages-outbound.md §3.7.3)");
            return None;
        };
        lists.push(TaggedIterationList {
            dat_file_type: subset_lm,
            dat_file_id: set_lm,
            set,
        });
    }
    Some(DddInterrogationResponse {
        client_language: lang.id,
        iters_with_keys: lists,
        iters_without_keys: Vec::new(),
        flags: 0,
    })
}

/// The default DDD declaration: the §3.7.3 captured content of an up-to-date
/// end-of-retail client — portal iterations 1..2072, language 1..994, cell 1..982,
/// clientLanguage 1 (`messages-outbound.md` §3.7.3 hand-walk; the same DAT state
/// ACE targets). Byte-verified against the captured response by `net-enterworld`.
pub fn default_ddd_response() -> DddInterrogationResponse {
    DddInterrogationResponse {
        client_language: 1,
        iters_with_keys: vec![
            TaggedIterationList {
                dat_file_type: 0,
                dat_file_id: 1, // portal
                set: IterationSet::single_run(2072),
            },
            TaggedIterationList {
                dat_file_type: 1,
                dat_file_id: 3, // language
                set: IterationSet::single_run(994),
            },
            TaggedIterationList {
                dat_file_type: 1,
                dat_file_id: 2, // cell
                set: IterationSet::single_run(982),
            },
        ],
        iters_without_keys: vec![],
        flags: 0,
    }
}

/// Which connection a step concerns: its receiver slot, the `recID_` the server's
/// datagrams carry (`net/session.md` §3.1 / §3.3 — the index into the 256-entry
/// receiver table; item NG4). Against ACE every datagram names slot 11.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Conn(pub u16);

impl std::fmt::Debug for Conn {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "slot {}", self.0)
    }
}

/// A datagram to put on the wire, and where.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Outbound {
    pub to: SocketAddr,
    pub datagram: Vec<u8>,
    /// A short label for logging (e.g. `"ConnectResponse"`).
    pub what: &'static str,
}

/// Why [`Session::save_player_module`] sent nothing.
///
/// It exists because the refusal used to be **silent**, and a silent refusal of
/// a save is indistinguishable from a save that worked: the A2 seam run found
/// `window-placements-persist` red with no `0x01A1` line anywhere in the log,
/// while the module still dirtied and still packed 1,556 bytes. Neither end said
/// anything -- the shard had nothing to complain about, because nothing arrived.
/// The caller could not say which of the two guards had fired, let alone what
/// the first one was waiting for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SaveRefused {
    /// `messages-outbound.md` §3.7.4.6 item 4: `0x00A1 LoginComplete` has not
    /// gone out for this arrival, so the server would discard the `0x01A1`.
    /// Carries what `0x00A1` is itself waiting on.
    BeforeLoginComplete(ContainedWait),
    /// The player's qualities blob has not arrived, so there is no module to
    /// pack. Unreachable in the world; reachable at the character screen.
    NoDescription,
}

impl std::fmt::Display for SaveRefused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SaveRefused::BeforeLoginComplete(w) => write!(
                f,
                "0x00A1 LoginComplete has not gone out for this arrival \
                 (§3.7.4.6 item 4), and it is waiting on {w}"
            ),
            SaveRefused::NoDescription => write!(f, "the player description has not arrived"),
        }
    }
}

/// What [`Session::all_contained_objects_exist`] is waiting for — the reason
/// half of the predicate `0x00A1` hangs off (§3.7.4.3).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContainedWait {
    /// Every sub-condition is met; `0x00A1` may go out.
    Ready,
    /// No player object yet -- `PlayerCreate` has not landed, or the inventory
    /// tree has no root.
    NoPlayer,
    /// Item LC1 — §3.7.4.3's walk found this listed id with no weenie behind it
    /// (the first one, in the walk's order).
    Missing(u32),
}

impl std::fmt::Display for ContainedWait {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ContainedWait::Ready => write!(f, "nothing (ready)"),
            ContainedWait::NoPlayer => write!(f, "the player object"),
            ContainedWait::Missing(id) => {
                write!(f, "contained object {id:#010x} (no create yet)")
            }
        }
    }
}

/// [`Session::inventory_audit`]'s reading.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct InventoryAudit {
    /// Objects the wire placed in the player's possession (descriptor container /
    /// wielder chain reaching the player).
    pub wire: usize,
    /// Objects the tree files as the player's (`items::holdings`).
    pub filed: usize,
    /// Items filed under a container before that container's own create (§3.10).
    pub filed_ahead: u64,
    /// Stubs the client currently stands in for (§3.18's null tables).
    pub stubs_live: usize,
    /// `0xF6EA` requests sent so far.
    pub force_requests: u64,
    /// Stubs reaped unanswered at 25 s.
    pub stubs_reaped: u64,
}

/// Something the driver observed while processing a datagram.
#[derive(Debug, Clone, PartialEq)]
pub enum Event {
    /// A TimeSync optional header arrived (`render/sky.md` §3.8):
    /// `ClientNet::HandleTimeSynch` hands its double to `Timer::set_time`, the
    /// clock's only writer.
    TimeSync { time: f64 },
    /// A ConnectRequest was consumed; the connection's crypto seeds and NetID are known.
    ConnectRequestReceived { conn: Conn, net_id: u32 },
    /// The connection reached `cs_Connected` (first data after the handshake).
    Connected { conn: Conn },
    /// The character list arrived — **character select is reached**.
    CharacterSet(CharacterSet),
    /// The server/world name arrived.
    WorldInfo(WorldInfo),
    /// A referral to a world server was received (and a WorldLoginRequest queued).
    Referral { world: SocketAddr },
    /// A ServerSwitch made the world connection current.
    ServerSwitch,
    /// The server (or a mid-handshake failure) reported an error / disconnect.
    Disconnect { conn: Conn, reason: NetError },
    /// A logon/auth error optional header (mask 0x100000).
    AuthError(NetError),
    /// `0xF643 CharGenVerificationResponse` (`messages-inbound.md` §3.21.1) —
    /// the answer to a create. `code` is the WIRE code, not the notice
    /// `ui/frontend.md` §6.5 posts: the two differ, because wire 6 posts
    /// `CORRUPT` and every unknown code posts `UNDEF`. Run it through
    /// `ac_proto::chargen::verification_notice` rather than switching on it.
    ///
    /// `identity` is `Some` only on code 1, and it is the ONLY place the new
    /// character's gid appears — §6.5 still does not enter the world on it.
    CharGenVerification {
        code: u32,
        identity: Option<ac_proto::inbound::CharacterIdentity>,
    },
    /// `0xF655 CharacterDelete` ack (§3.21.2) — four bytes, and it names
    /// nothing. The client clears the row at the slot it recorded when it sent.
    CharacterDeleteAck,
    /// `0xF653 ExecuteLogOff` (`messages-inbound.md` §3.21.3) — the server's
    /// answer to [`Session::log_off_character`]. Four bytes; the client→server
    /// form of the same opcode is eight, and direction plus length are the only
    /// discriminators.
    ExecuteLogOff,
    /// The DDD interrogation (`0xF7E5`) arrived; the response was sent. The
    /// decoded message (`net/messages-inbound.md` §3.5.5), `None` when it does
    /// not decode.
    DddInterrogation(Option<ac_proto::DddInterrogation>),
    /// The server's DDD_End (`0xF7EA`) arrived; the echo was sent — DDD complete.
    DddComplete,
    /// A `0xF7E4 DDD_ErrorMessage` arrived (`ui/frontend.md` §3.6.5.1a: "the cache's error
    /// path"). **Item FE3: STOP** — that path is stated nowhere in `specs/`; the message is
    /// surfaced and nothing else runs.
    DddPatch { opcode: u32 },
    /// **Items LS2 / FE3** — `CLCache::NotifyDDDEvent(event, value)` (`ui/frontend.md`
    /// §3.6.5): the DDD event the queue-5 arm raised, for every `CDDDStatusPlugin` (the
    /// data-patch screen). Raised here as §3.6.5.1a's table states: **2** by `0xF7EB`
    /// (value garbage in retail), **3** by `0xF7E7` iff `m_cbDataExpected − m_cbEarlySaves`
    /// is non-zero (value = that difference), **4** by `0xF7EA` (value = the region), **5**
    /// by every `0xF7E2` (value = its compressed size, `N − 4`).
    DddEvent { event: u32, value: u32 },
    /// **Item DDD1** — `CLCache::OnSaveRequestFinished` got a result other than 1
    /// (`ui/frontend.md` §3.6.5.1b (a) step 4): a DAT save refused — retail shows error box
    /// `0xCF` and `_exit`s. acre surfaces this; the driver shows the box and ends the
    /// process. Reached only when a patching server sends a `0xF7E2` into a DAT a save
    /// cannot write (a read-only DAT — retail's default).
    DddSaveFatal { dat_file: (u32, u32), id: u32 },
    /// `EnterGame_ServerReady` (`0xF7DF`) — CharacterEnterWorld was sent.
    ServerReady,
    /// A character/login error (`0xF659`, string-table id).
    CharacterError { error: u32 },
    /// **Item NW1** — `0xF7DC AccountBooted` (`messages-inbound.md` §3.5.3, A·R401):
    /// `Handle_AccountBooted`'s formatted text, *"You have been booted from Asheron's Call"* +
    /// the reason (or *" for Code of Conduct Violations"*) + *"."* ([`account_booted_text`]).
    /// The handler queues the DISCONNECTED screen with it and does nothing else — no log-off,
    /// no reconnect, no retry.
    AccountBooted { text: String },
    /// **Item NW3** — `0xF7C1 AccountBanned` (`messages-inbound.md` §3.5.3, A·R413):
    /// `Handle_AccountBanned`'s formatted text ([`account_banned_text`]). The handler queues
    /// DISCONNECTED with it and makes no net call — nothing sent, no retry, no reconnect.
    AccountBanned { text: String },
    /// **Item NW2** — `ClientNet::RemoveConnection` ran on slot `conn` (`session.md` §3.2);
    /// `server_lost` when it was the logon or current server's — the play layer's
    /// `RecvNotice_ServerDied` (`ui/frontend.md` §3.4.2).
    ConnectionRemoved { conn: Conn, server_lost: bool },
    /// **Item NW1** — `NotifyPluginsOfStatusChange(Net_WorldConnectionError, 0, 0)`
    /// (`net/session.md` §3.6): a referral entry passed the retry cap and was dropped.
    WorldConnectionError,
    /// `PlayerCreate` (`0xF746`) — the server is admitting us to the world.
    EnteringWorld { gid: ObjectId },
    /// The player's own ObjectCreate placed the character — **in world**.
    InWorld {
        gid: ObjectId,
        position: objects::Position,
    },
    /// A q10 `0xF748 UpdatePosition` addressed to the **player** — the server moving
    /// us rather than accepting where we said we were (`movement.md` §3.11).
    ServerPosition { pos: objects::PositionPack },
    /// **Item TP4** — one of `world/objects.md` §3.8.1's deletion entry points
    /// ran for this gid, so the client's `CPhysicsObj` for it must go.
    ///
    /// §3.8.1 [CONFIRMED]: a server-created `CPhysicsObj` *"is entered into
    /// `CObjectMaint::object_table` by `CObjectMaint::AddObject` and lives
    /// there until one of exactly **three** deletion entry points runs"*, and
    /// their rel32 caller sets are closed —
    /// `CObjectMaint::DeleteObject(gid)` (the server's `ObjectDelete`, and the
    /// maintenance sweep's due-object drain),
    /// `CObjectMaint::DeleteObject(CPhysicsObj*)` (the `gid` overload above, and the
    /// null-stub promotion when `InitNullObject` fails — A·R412: no create deletes the
    /// physics half alone), and `CObjectMaint::DestroyObjects()` (leaving the world).
    ///
    /// The directory entry is this session's half of that table and is pruned
    /// where the event is raised; the SIMULATED BODY is the play layer's
    /// (`acre::motions::Motions`), which is why this has to be an event
    /// rather than a line in the handler.
    ///
    /// `weenie` (items FX1, FX2): the `ACCWeenieObject` went too — `CObjectMaint::DeleteObject(gid)`,
    /// which the server's `ObjectDelete`, the 25 s drain AND a replacing create all run
    /// (`world/objects.md` §3.8.1, A·R412); every raiser passes `true` today.
    ObjectTornDown { gid: u32, weenie: bool },
    /// **Item W1 (PU1)** — `0xF74A PickupEvent` passed its position gate and the tree
    /// ran `CPhysicsObj::leave_world` (`world/inventory.md` §3.3, A·R381 [W]), whose
    /// first calls are `CObjectMaint::RemoveFromLostCell` and
    /// `RemoveObjectToBeDestroyed(id)` — the play layer's lost-cell table
    /// (`acre::objmaint`) is told here.
    LeftWorld { gid: u32 },
    /// **Item SF3** — `ACCObjectMaint::CreateObject` → `CPhysicsObj::makeObject` built
    /// the object (`render/particles.md` §3.1): `InitDefaults` plays the Setup's
    /// `default_script_id` here, at the create, before the wire description and before
    /// any effect the server sent ahead of the object (the re-queued `0xF755`s, raised
    /// right after this). `replacing` is the create that deleted a held id first.
    ObjectCreated { gid: u32, replacing: bool },
    /// **Item LT2** — `ClientUISystem::OnViewContents` (`ui/panels.md` §6.26.6 item 2): a
    /// `0x0196` named `requestedGroundObject` and the pending request is not an
    /// `IR_PICK_UP` of it, so `CM_Item::SendNotice_SetGroundObject(container)` opens the
    /// ground-container window. The model and the gate were applied first.
    GroundContents { container: u32 },
    /// **Item LT2** — `0x0052 CloseGroundContainer` naming the open `groundObject`
    /// (`net/messages-inbound.md` §3.8.3, `panels.md` §6.26.6 item 8): the play layer runs
    /// `SetGroundObject(0, false)`. `contents` are the container's two id lists as they
    /// stood BEFORE `StopViewingObjectContents` dropped them — `SetGroundObject`'s
    /// destruction-queue step runs first in retail. The gate was cleared (`RecordResponse`).
    GroundClosedByServer { container: u32, contents: Vec<u32> },
    /// `ECM_Character::SendNotice_PlayerObjDescChanged` (A·R101)
    /// (`messages-inbound.md` §3.7.9) — a `0xF625 ObjDescEvent` addressed to the
    /// **local player** passed both gates and the player's appearance changed.
    ///
    /// Retail raises this from `SetPlayerVisualDesc`, and exactly three classes
    /// override the receiver: `gmPaperDollUI` (an 11-byte thunk to
    /// `RedressCreature`), `gmBarberUI` and `gmCGAppearancePage`. It is a
    /// **notice, not the data** — a consumer reads the descriptor back off the
    /// object, which is where this client's single copy lives. Subscribing to
    /// this rather than watching a cache key is what lets a future consumer
    /// (the barber, the chargen appearance page) hang off the same event.
    PlayerObjDescChanged { gid: ObjectId },
    /// **Item RJ1** — a `0xF74E VectorUpdate` passed `messages-inbound.md`
    /// §3.7.10's two gates and the player veto: the object's physics body takes
    /// `set_velocity(velocity, 1)` then `set_omega(omega, 1)`, and the physics
    /// tick integrates them (a remote player's jump arrives as this alone).
    /// `velocity` is as received; `set_velocity` applies the 50 m/s clamp.
    VectorUpdate {
        gid: ObjectId,
        velocity: [f32; 3],
        omega: [f32; 3],
    },
    /// `CPhysicsObj::set_hidden` (`world/portalspace.md` §8.1.2): this object's
    /// `HIDDEN_PS` **changed** — the whole of the portal-arrival bubble, on the
    /// local player and on every other character in view alike.
    ///
    /// It is raised on a CHANGE of that one bit and on nothing else, from both of
    /// §8.1.1's carriers (`0xF74B SetState` and the `PhysicsDesc.state` of a create
    /// or `0xF7DB UpdateObject`), so a server re-sending the same word raises
    /// nothing. The tree has already done the three parts it owns — the word, the
    /// children's `NODRAW_PS` and the collision swap; what crosses here is the
    /// notice, for the consumer that owns the DAT: `GetScript(PS_Hidden / PS_UnHide,
    /// 1.0)` off the object's `phstable_id`, played through the script queue.
    ///
    /// `from_create` says WHICH of §8.1.1's two carriers raised it: the create's
    /// (or `0xF7DB`'s) `PhysicsDesc.state`, or `0xF74B SetState`. It is not
    /// decoration — the create-carried edge is the one an arriving stranger uses
    /// AND the one the local player's own arrival uses — §8.1.1's ONE create-arm writer
    /// (item OUTB1 retired the PS5b replay that played it twice).
    SetHidden {
        gid: ObjectId,
        hidden: bool,
        from_create: bool,
        /// The INCOMING `PhysicsState` word `set_state` stored before `set_hidden` ran
        /// — what step 4's two tests read (`REPORT_COLLISIONS_PS` set going in; still
        /// clear going out) on the object's physics body (item TOUCH1).
        word: u32,
    },
    /// **Every `0xF625 ObjDescEvent` this client decoded, whatever became of it**
    /// — the per-event trace the un-equip investigation needs (roadmap *"Re-dress
    /// on UNEQUIP leaves the helm/sleeves drawn"*, 2026-09-10).
    ///
    /// It is raised for accepted, refused, queued and dropped events alike,
    /// because the whole question is **which** of those an un-equip is. A·R108
    /// settled the two things this discriminates between: the server's un-equip is
    /// an *explicit revert* — the part index re-named with the Setup's default
    /// GfxObj, 31,592 part indices over 9,341 retail events — and retail's restore
    /// really is palettes only, so the merge rule A·R101 landed is retail's. That
    /// leaves exactly two live possibilities, and this event tells them apart
    /// without a fix being written first: either the revert **arrives** and this
    /// client mis-applies or refuses it, or our shard never names the part.
    ObjDescEventSeen(Box<ObjDescTrace>),
    /// A q10 movement carrier addressed to the **player** (`0xF74C` MovementEvent or
    /// `0xF619` PositionAndMovement, `movement.md` §3.10). `autonomous` false is the
    /// server taking control (`LoseControlToServer`) — a rejection of our own motion.
    ServerMovement {
        opcode: u32,
        event: Box<ac_proto::movement::MovementEvent>,
    },
    /// A q10 movement carrier addressed to **another object** — the answer to a
    /// Use on a door (`messages-inbound.md` §3.7.11), among other things.
    ///
    /// Separate from [`Event::ServerMovement`] because the two mean opposite
    /// things: that one is the server overriding *our* motion, this one is the
    /// world moving. `forward_index` is the packed command; for a door it is
    /// `0x0B` On (open) or `0x0C` Off (close), and it is the ONLY notice a
    /// client ever gets that a door is opening — no `0xF74B SetState` is sent
    /// (§3.7.11's negative, 0 of 3,042,266).
    /// Item DR1 — `physics/animation.md` §3.19 step 6: a create for a HELD gid at an
    /// equal `INSTANCE_TS` (the update arm) whose movement passed
    /// `SetObjectMovement`'s gates — the object is in a cell, so a door plays it.
    /// Item PCRE2 — every held object, not doors only (§3.10 ¶"Which path a carrier
    /// takes", the in-place row): `event` is the payload as the 6-arg `SetObjectMovement`
    /// takes it (`timestamps[1]` / `[5]`, the create's autonomous word; `None` when the
    /// payload does not decode). The PLAYER's arrives ungated here — his stamps and gates
    /// are his `MoveDriver`'s (`on_in_place_movement`), as on `0xF74C`.
    CreateMovement {
        gid: u32,
        forward_index: Option<u16>,
        event: Option<Box<ac_proto::movement::MovementEvent>>,
    },
    ObjectMovement {
        gid: u32,
        forward_index: Option<u16>,
        /// The whole event — item C4: a tracked creature's queue takes a
        /// type-0 payload through `move_to_interpreted_state` (`movement.md`
        /// §3.10 row 0), `commands[]` under the stamp gate included.
        event: Box<ac_proto::movement::MovementEvent>,
    },
    /// `0xF751 PlayerTeleport` — the server is teleporting us (a portal, a recall).
    PlayerTeleport { teleport_ts: u16 },
    /// A `0x00C9` appraisal response (`types/appraisal.md` §3.3). `player` is the
    /// `WOrderHdr` iid, which §4.8 says is the **local player**, not `object`.
    Appraisal {
        player: u32,
        object: u32,
        profile: Box<AppraisalProfile>,
        /// Bytes the profile did not consume; retail leaves none (§4.10).
        trailing: usize,
    },
    /// The player's own `PlayerDescription` (`0xF7B0`/`0x0013`, `types/qualities.md`
    /// §3.9) — the full `CACQualities` blob the server sends at login. Kept because it
    /// is an **independent** source for the same property ids an appraisal carries.
    PlayerDescription { object: u32, properties: usize },
    /// `0x0264 QueryItemManaResponse` (`messages-inbound.md` §3.9, A·R221) →
    /// `CM_Item::SendNotice_UpdateItemMana(object, fraction, success ≠ 0)`: the
    /// answer to `0x0263 QueryItemMana`, which the toolbar's well consumes
    /// (`ui/panels.md` §6.1.2; item D3).
    ItemMana {
        object: u32,
        fraction: f32,
        success: bool,
    },
    /// `0x01C3 QueryAgeResponse` (`messages-inbound.md` §3.24, A·R313) — `@age`'s answer:
    /// `name` empty = your own age; `age` the server's text, verbatim (`ui/chat.md` §3.10.1).
    QueryAge { name: String, age: String },
    /// `ui/book.md` §1 (item BK1): a routed book answer — `0x00B4` / `0x00B6` / `0x00B7` /
    /// `0x00B8` (`0x00B5` is not routed).
    Book(ac_proto::book::BookEvent),
    /// `0x01CB ItemAppraiseDone` (§3.10). The retail client's handler is a `return 0`
    /// stub, so this is surfaced to be counted and nothing more.
    AppraiseDone { word: u32 },
    /// `0x01EA Character_ReturnPing` (`messages-inbound.md` §3.19) — the answer to
    /// the Link Status window's `0x01E9`, and **empty**: it carries no stamp, so the
    /// arrival time is the whole measurement. `ClientUISystem::Handle_Character__ReturnPing`
    /// does nothing but raise the local notice this event is (`ui/panels.md` §6.14).
    ReturnPing,
    /// **Item PSTORM1** — `0x02C9`–`0x02CC`, `CM_Misc`'s portal-storm band
    /// (`messages-inbound.md` §3.19), routed by `ClientUISystem::Handle_Misc__PortalStorm*`.
    PortalStorm(PortalStormNotice),
    /// **Item BARBER1** — `0x0075` StartBarber (`ui/barber.md` §1): `SendNotice_StartBarberNotice`
    /// with the payload's words. Only the words `InitializePage` reads are carried — 2, 3, 5, 7,
    /// 9, 11–15 (§2); 1, 4, 6, 8, 10 and 16 are not read and stay 0.
    StartBarber(ac_character::barber::BarberWords),
    /// A sequenced inbound packet failed checksum verification and was dropped.
    ChecksumMismatch { conn: Conn, seq_id: u32 },
    /// One of `messages-inbound.md` §3.8's eleven item answers, already applied to the
    /// inventory tree. `cleared_gate` is §3.8.4's verdict — the thing that tells a
    /// scripted run that the server took (or refused) what it sent.
    ItemAnswer {
        answer: Box<ItemAnswer>,
        outcome: AnswerOutcome,
        cleared_gate: bool,
    },
    /// §3.8.10's send gate opened for `object`. `via_descriptor` marks the
    /// `world/inventory.md` §3.10 route — an ObjectCreate/UpdateObject reaching
    /// `SetWeenieDesc` → `ServerSaysMoveItem` — as opposed to one of §3.8's eleven
    /// answers, which arrive as [`Event::ItemAnswer`] with `cleared_gate` set.
    ItemGateCleared {
        object: ObjectId,
        via_descriptor: bool,
    },
    /// `ACCWeenieObject::ServerSaysMoveItem(…, 1)` reached from a DESCRIPTOR
    /// (`world/inventory.md` §3.10), already applied to the tree — `SetWeenieDesc`'s
    /// literal broadcast 1 (`net/messages-outbound.md` §3.7.4.3, A·R252): a fresh
    /// create of a contained or player-wielded item raises it too. The four ANSWER routes arrive as [`Event::ItemAnswer`].
    /// `owned` is `IsOwnedByPlayer` at the broadcast — what the toolbar's well test
    /// reads (`ui/panels.md` §6.22.8, item HOTDEL1).
    DescriptorMovedItem { object: ObjectId, owned: bool },
    /// **Item LC1** — `0x00A1` went out through `AttemptSendLoginCompleteNotification`'s
    /// drain (`messages-outbound.md` §3.7.4.3): a move notice or the player's
    /// description found the walk TRUE while a send was pending. Already in the
    /// step's `send`; this is the log line.
    LoginCompleteRetried,
    /// One of `messages-inbound.md` §3.9's ten combat outcome events, already applied
    /// to the combat model. `reflection` is what it meant, including anything the
    /// client must now send (`0x01A7`'s deferred replay, or its `CancelAttack` when the
    /// `error` is non-zero) — those are in the same [`Step`]'s `send`.
    CombatEvent {
        opcode: u32,
        reflection: Box<Reflection>,
        /// The line it prints (`ui/chat.md` §3.13, item CB1), rendered from the
        /// message by `ac_combat::text::combat_line` — `None` for the four that print
        /// nothing and for a death this player is party to.
        line: Option<ac_combat::text::CombatLine>,
    },
    /// One of `types/updates.md`'s 46 quality update / remove messages (M5's 5.2),
    /// already applied to the quality store. This is the **only** path by which the
    /// player's own health moves: `messages-inbound.md` §3.9.5 is explicit that the
    /// combat notifications write nothing, and a live combat run reconciles the
    /// damage it was told about against the `Attribute_2nd` updates that arrive here.
    QualityUpdate {
        opcode: u32,
        /// `None` for a private message — the local player.
        object: Option<u32>,
        property: u32,
        stat: StatType,
        outcome: ApplyOutcome,
        /// M9: the [`CharacterSheet`] field this update wrote, when it was one of
        /// `types/character.md` §3.4's fourteen sheet-bearing opcodes **and** it named
        /// the local player. `None` for everything else — including every one of the
        /// fourteen when it named somebody else's object.
        sheet: Option<SheetField>,
        /// The update named the local player — the private form, or a public one naming the
        /// player's own id, which is how retail's servers send the player's PK status
        /// (`world/inventory.md` §3.14.11 item 5: 405,883 public Int 134, no private one).
        for_player: bool,
        /// M9: the stat panel whose raise buttons this update unblocked
        /// (`messages-inbound.md` §3.12.6's *indiscriminate* clear, routed to the
        /// broadcasting row's own panel — `ui/panels.md` §6.2.3 "Whose latch", A·R508).
        /// **It does not mean this was the answer to the outstanding raise** — nothing
        /// on the wire says that, and on a live character the message that clears the
        /// attribute panel's latch is usually a stamina tick.
        cleared_raise_gate: Option<ac_character::StatPanel>,
    },
    /// `messages-inbound.md` §3.22's `0x0021 FriendsUpdate`, undigested: the friends
    /// model is the panel's (`ui/panels.md` §6.30), kept by the app whether the panel
    /// is shown or not.
    Friends {
        update: Box<ac_proto::FriendsUpdate>,
    },
    /// `ui/contracts.md` §3.2 / §3.3 (item JN2): a `0x0314` table or a `0x0315`
    /// contract, undigested — the store stamps it with the receiving frame's
    /// `cur_time` (§3.1), which the session does not hold.
    Contract {
        event: Box<ac_proto::contracts::ContractEvent>,
    },
    /// One of §3.12's two inbound title events, already applied to the title table.
    Title {
        opcode: u32,
        event: Box<TitleEvent>,
        change: TitleChange,
    },
    /// One of `messages-inbound.md` §3.10/§3.11's fourteen magic-band messages, already
    /// applied to the spellbook (§3.10.7), the enchantment registry (§3.11) and the
    /// cast model (§3.10.9).
    ///
    /// `subject` is the `WOrderHdr` iid the twelve wrapped ones carry and `None` for
    /// the two bare ones. It is reported rather than filtered on: §3.11 never says the
    /// registry events name anyone but the receiving player, so a run that saw one
    /// naming something else would be recording a fact, not correcting for it.
    Magic {
        opcode: u32,
        subject: Option<u32>,
        event: Box<MagicEvent>,
        /// What the registry did with it — `None` for the two spellbook events and the
        /// four that are neither.
        registry: Option<RegistryEffect>,
        /// What the spellbook did with it, for §3.10.7's pair.
        spellbook: Option<SpellbookChange>,
        /// The event was attributed to an open cast (`CastModel::note_event`).
        attributed: bool,
    },
    /// One of §3.10.5's three **q10** cast effects (`0xF755`/`0xF750`/`0xF754`).
    /// `attributed` is `CastModel::note_effect` — a `PS_Fizzle` only counts as ours
    /// when the `gid` is the local player's.
    CastEffect {
        effect: CastEffect,
        attributed: bool,
    },
    /// `0x00A0 ServerSaveFailed`'s first half (`messages-inbound.md` §3.8.6, A·R408, item
    /// CT3): `ACCWeenieObject::ServerSaysAttemptFailed(reason, 1)` — `request` is the
    /// pending `prevRequest` (`InventoryRequest`, 0 = `IR_NONE`) and `object` the weenie it
    /// is said of (`prevRequestObjectID` when non-zero, §3.8.4 point 3). The App renders
    /// the line (it owns the §3.16 name). Pushed BEFORE the `HandleFailureEvent` line.
    AttemptFailed {
        request: u32,
        object: u32,
        reason: u32,
    },
    /// **Item OL1** — `0x0024 RemoveObject`'s `AddContentsToDestructionQueue`
    /// (`messages-inbound.md` §3.8.3): every child of both id lists, then the object, for
    /// the App to file on `CObjectMaint`'s destruction queue (`world/objects.md` §3.8.1).
    DestructionQueued { ids: Vec<u32> },
    /// **Item UQ1** — `CObjectMaint::QueueBlobForObject` (`messages-inbound.md` §3.7.1,
    /// `world/objects.md` §3.8.1): a q10 blob parked on `gid`'s null stub — replayed in
    /// arrival order at its create, or released unplayed by the 25 s sweep. A notice; no
    /// App arm takes it.
    ObjectBlobQueued { gid: u32, opcode: u32 },
    /// `0x01C7 UseDone` closed an open cast (§3.10.9). **Not every `UseDone` does** —
    /// the opcode is shared with §3.8's item uses, and one arriving with no cast open
    /// is counted by the model rather than surfaced here.
    CastClosed { closed: Box<ClosedCast> },
    /// Item EXT12: one of §3.9's combat events (`AttackDone`, the hit / evade / resist
    /// notifications, `KillerNotification`, `UpdateHealth` …), typed, for a host. The
    /// client's own handling runs beside it.
    Combat {
        event: Box<ac_proto::combatevents::CombatEvent>,
    },
    /// One of `messages-inbound.md` §3.13's chat-band messages, already routed through
    /// the chat model (`ac_social::ChatModel`).
    ///
    /// `event` is the §3.13 event for the eight this band owns and **`None` for the two
    /// that are `magicevents`'** — `0x02BB HearSpeech` and `0xF7E0 TextboxString` are
    /// listed by §3.13.1 but decoded by M8's band, so they reach the model through
    /// `ChatModel::receive_magic` and are surfaced here *as well as* in [`Event::Magic`].
    /// A caller counting messages must count one of the two, not both.
    Chat {
        opcode: u32,
        /// The `WOrderHdr` iid the seven wrapped ones carry; `None` for the bare.
        subject: Option<u32>,
        event: Option<Box<ChatEvent>>,
        received: Received,
    },
    /// One of §3.14's seven `CM_Fellowship` events, already applied to the roster.
    Fellow {
        opcode: u32,
        subject: Option<u32>,
        event: Box<FellowEvent>,
        applied: ac_social::fellowship::Applied,
    },
    /// One of §3.15's four `CM_Allegiance` events, already applied to the tree.
    Allegiance {
        opcode: u32,
        subject: Option<u32>,
        event: Box<AllegianceEvent>,
        applied: ac_social::allegiance::Applied,
    },
    /// A `0x0062 VendorInfo` (`messages-inbound.md` §3.16), already applied to the
    /// shop model. `cleared_shop_gate` is §3.15.6's two-part clear — kind AND vendor
    /// id — evaluated against the session's own pending shop event.
    Vendor {
        info: Box<VendorInfo>,
        outcome: ac_world_interact::vendor::OpenOutcome,
        cleared_shop_gate: bool,
    },
    /// One of §3.17's ten `CM_Trade` dispatchers, already applied to the trade window
    /// (`ac_world_interact::trade::TradeWindow` — created with the player id, so this
    /// event only appears once in world).
    Trade {
        opcode: u32,
        subject: Option<u32>,
        event: Box<TradeEvent>,
        applied: ac_world_interact::trade::Applied,
    },
    /// One of §3.18's eleven world-interaction events, already applied to the
    /// confirmation/housing model (`ac_world_interact::interact::Interactions`).
    Interact {
        opcode: u32,
        subject: Option<u32>,
        event: Box<InteractEvent>,
        applied: ac_world_interact::interact::Applied,
    },
    /// A queue-9 blob **no band claimed**. Not an error: this client implements the
    /// bands the specs describe and the server sends more than that. It is surfaced so
    /// a live run can say which ones, by opcode — see [`Session::handle_login_blob`].
    Unhandled {
        opcode: u32,
        /// The inner opcode when `opcode` is `0xF7B0 WOrderHdr`.
        inner: Option<u32>,
        len: usize,
        /// The first 32 payload bytes, so a live run can *show* what it could not
        /// read rather than only name it. An opcode alone opens no spec gap.
        head: Vec<u8>,
    },
    /// `0xEA60 Admin Environs` (`net/messages-inbound.md` §3.23): `v`, compared signed —
    /// bare, or the inner message of a stripped `0xF7B0` (item SN4).
    AdminEnvirons { v: i32 },
    /// A blob failed to decode (queue + error); the blob was dropped.
    DecodeError { queue_id: u16, error: String },
    /// Every reassembled blob, when [`Session::trace`] is on. A diagnostic, not a
    /// protocol event: the live gates need to see what a server actually sent,
    /// including the messages this client does not decode because no spec describes
    /// them yet.
    Wire {
        queue_id: u16,
        /// The leading `u32` — the opcode, or an ordering wrapper.
        opcode: u32,
        /// The inner event opcode when `opcode` is `0xF7B0`/`0xF7B1`.
        inner: Option<u32>,
        len: usize,
    },
    /// **Item CRPH1** — [`Session::trace_ordering`]'s marks for `xtask corpus-replay`'s
    /// attribution: a blob parked by the q9 ordering gate, dropped by its stale-stamp test, or
    /// delivered later (bracketed `Released` … `ReleaseDone`). `opcode` / `inner` name that blob,
    /// as [`Event::Wire`] does. A diagnostic, not a protocol event.
    Ordering {
        opcode: u32,
        inner: Option<u32>,
        note: OrderingNote,
    },
}

/// What an [`Event::Ordering`] mark says (item CRPH1).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OrderingNote {
    /// The q9 gate parked the blob (`TSRecv::AddEntry` on a stub, or held behind a gap).
    Held,
    /// `TSRecv::AddAndCheck` dropped it: its stamp is not after the last.
    Stale,
    /// A parked blob (q9 held run, or a q10 stub's list) is delivered now; its events follow.
    Released,
    /// The released blob's events end here.
    ReleaseDone,
}

/// The leading `u32` and, for an `0xF7B0` / `0xF7B1`, the inner opcode — [`Event::Wire`]'s key.
fn wire_key(blob: &[u8]) -> Option<(u32, Option<u32>)> {
    let opcode = u32::from_le_bytes(blob.get(0..4)?.try_into().ok()?);
    let at = match opcode {
        0xF7B0 => Some(12),
        0xF7B1 => Some(8),
        _ => None,
    };
    let inner = at
        .and_then(|a| blob.get(a..a + 4))
        .map(|b| u32::from_le_bytes(b.try_into().expect("four bytes")));
    Some((opcode, inner))
}

/// Why [`Session::send_train`] refused (`messages-outbound.md` §3.11.7).
///
/// There is exactly one reason, and it is a *client* rule: the raise buttons are
/// blocked while a raise is outstanding. The server never refuses a raise in a way a
/// client can see — §3.12's headline is that **a raise is refused by silence** — so
/// this enum will never grow a "the server said no" variant.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum RaiseGateError {
    #[error("a raise is already outstanding (gmStatManagementUI::m_bAwaitingRaise)")]
    AwaitingRaise,
}

/// **`TSRecv`** (`ui/frontend.md` §3.6.5.3 item 3a, A·R425; item LF3), mode 0: `last` 0 and
/// `started` clear at construction; the held run sorted by stamp in serial-number order (a
/// before b when `(b − a) mod 2³² < 2³¹`); a timer the first held entry starts.
#[derive(Debug, Default)]
struct TsRecv {
    started: bool,
    last: u32,
    held: Vec<(u32, Vec<u8>)>,
    timer: f64,
}

/// `TSRecv::AddAndCheck`'s answer, as `HandleOrderingForBlob` acts on it.
enum AddCheck {
    /// Return 3 — never dispatched.
    Dropped,
    /// Return 1 — dispatch it, then drain the held successors.
    Now(Vec<u8>),
    /// Return 2 — held; the 20-over-300 s step may release one entry.
    Held(Option<Vec<u8>>),
}

/// The held count and the age (`Timer::cur_time` seconds) past which one missing stamp is
/// stepped over (§3.6.5.3 item 3a step 4).
const TSRECV_SKIP_COUNT: usize = 20;
const TSRECV_SKIP_SECS: f64 = 300.0;

impl TsRecv {
    /// `TSRecv::AddEntry`: insert in serial-number order and count it; the first held entry
    /// starts the timer. Sets no `started`, drops nothing.
    fn add_entry(&mut self, stamp: u32, blob: Vec<u8>, now: f64) {
        if self.held.is_empty() {
            self.timer = now;
        }
        let at = self
            .held
            .iter()
            .position(|(h, _)| stamp.wrapping_sub(*h) >= 0x8000_0000)
            .unwrap_or(self.held.len());
        self.held.insert(at, (stamp, blob));
    }

    /// `TSRecv::GetNextReadyEntry`: the head released iff it is `last` or `last + 1`, then
    /// `last` := head; at a gap the timer restarts and nothing is released.
    fn next_ready_entry(&mut self, now: f64) -> Option<Vec<u8>> {
        let head = self.held.first()?.0;
        if head == self.last || head == self.last.wrapping_add(1) {
            self.last = head;
            return Some(self.held.remove(0).1);
        }
        self.timer = now;
        None
    }

    /// `TSRecv::AddAndCheck` → `AddEntryBlocking` (mode 0), in order: started and `stamp ≤ last`
    /// (unsigned) → dropped; unstarted → started, no stale test; `last` or `last + 1` → `last` :=
    /// stamp, now; else held — and with 20 or more held for over 300.0 s, `last` steps past one
    /// missing stamp and `GetNextReadyEntry` runs once.
    fn add_and_check(&mut self, stamp: u32, blob: Vec<u8>, now: f64) -> AddCheck {
        if self.started && stamp <= self.last {
            return AddCheck::Dropped;
        }
        self.started = true;
        if stamp == self.last || stamp == self.last.wrapping_add(1) {
            self.last = stamp;
            return AddCheck::Now(blob);
        }
        self.add_entry(stamp, blob, now);
        if self.held.len() >= TSRECV_SKIP_COUNT && now - self.timer > TSRECV_SKIP_SECS {
            self.last = self.last.wrapping_add(1);
            return AddCheck::Held(self.next_ready_entry(now));
        }
        AddCheck::Held(None)
    }
}

/// The result of a driver call: datagrams to send and events that occurred.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct Step {
    pub send: Vec<Outbound>,
    pub events: Vec<Event>,
    /// Item EXT1 — every blob a handler ran for in this step, with its queue (9 for the
    /// login lane, 10 for the object lane), in delivery order; `crate::ext` seam 1.
    pub delivered: Vec<(u16, Vec<u8>)>,
}

impl Step {
    fn push_send(&mut self, to: SocketAddr, datagram: Vec<u8>, what: &'static str) {
        self.send.push(Outbound { to, datagram, what });
    }
}

/// Why [`Session::select_character`] refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum SelectError {
    #[error("character select not reached yet (no CharacterSet decoded)")]
    NoCharacterSet,
    #[error("gid is not in the character list")]
    NoSuchCharacter,
    #[error("the logon connection is not established")]
    NotConnected,
    #[error("a character was already selected")]
    AlreadySelected,
}

/// Why [`Session::send_item_action`] refused (`messages-outbound.md` §3.8.10).
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ItemGateError {
    /// The retail client prints *"You can only move or use one item at a time"* here.
    #[error("an inventory request for {object:?} ({action}) is still outstanding")]
    RequestOutstanding {
        object: ObjectId,
        action: &'static str,
    },
    /// `messages-inbound.md` §3.9.4's interlock: `IsPlayerReadyToMakeInventoryRequest`
    /// reads `ACCWeenieObject::attackInProgress`, so an outstanding attack blocks every
    /// item action — *"You cannot move or use an item while attacking"*. Two inbound
    /// combat events, and nothing else in the image, decide this.
    #[error("an attack is in progress -- a CommenceAttack arrived with no AttackDone yet")]
    AttackInProgress,
    #[error("the world connection has no send channel yet")]
    NoSendChannel,
}

impl ItemGateError {
    /// The line `IsPlayerReadyToMakeInventoryRequest(0)` prints for this refusal —
    /// §3.8.10's two, at `ac_inventory::place::refusal::STRING_INFO_TYPE` (the gate's two
    /// sinks, each `push 0x1A`: `world/inventory.md` §3.15.3 step 2, A·R483). `None` for
    /// [`ItemGateError::NoSendChannel`], which is this client's transport, not the gate.
    pub fn line(&self) -> Option<&'static str> {
        match self {
            ItemGateError::RequestOutstanding { .. } => {
                Some(ac_inventory::place::refusal::ONE_AT_A_TIME)
            }
            ItemGateError::AttackInProgress => Some(ac_inventory::place::refusal::WHILE_ATTACKING),
            ItemGateError::NoSendChannel => None,
        }
    }
}

/// Which object a q10 message clears §3.8.10's send gate for — **`None` for all but
/// two of them**.
///
/// `messages-inbound.md` §3.8.4 enumerates every writer of `prevRequest`: the four that
/// clear it live inside `ServerSaysMoveItem`, `ServerSaysSetStackSize`,
/// `ServerSaysAttemptFailed` and `RecordResponse`. Of the q10 messages, only
/// `ObjectCreate` and `UpdateObject` reach one — through `SetWeenieDesc` →
/// `ServerSaysMoveItem` (`world/inventory.md` §3.10). The item-state events go to the
/// physical tree's `Do*` routines and reach no clearing site at all.
///
/// Getting this wrong is not academic: clearing on `0xF74A PickupEvent` (which ACE
/// broadcasts moments after a pick-up) **steals the clear from the `0x0022` that is the
/// real answer**, so the answer then names an object nothing is waiting on and the
/// scripted step waits out its whole timeout on a request the server already took.
fn clears_gate_from_q10(msg: &ObjectMessage) -> Option<u32> {
    match msg {
        ObjectMessage::ObjectCreate(oc) | ObjectMessage::UpdateObject(oc) => Some(oc.gid.0),
        _ => None,
    }
}

/// `HANDSHAKE_WAIT_FOR_CONNECTION_TIMEOUT` — the ConnectResponse retransmit interval
/// while a connection is in state 4 (`ui/frontend.md` §3.6's connect table: 1/3 s, no
/// count; `net/session.md` §3.2 / §4) and the referral queue's retry interval (§3.6).
/// **Item NW1:** the `.rdata` double as §3.6 (A·R401) reads it, **0.333333333** — not
/// `1.0 / 3.0`: the retry cap is `280.0 / timeout = 840.00000084`, so the 841st send is the
/// last; at exactly 1/3 the quotient is 840.0 and the cap would fall one send early.
pub const HANDSHAKE_WAIT_FOR_CONNECTION_TIMEOUT: f64 = 0.333333333;

/// **Item NW2** — the silence arm's bound (`net/session.md` §3.2, A·R410): `140.0` s, both
/// compares strict.
pub const SILENCE_SECS: f64 = 140.0;

/// **Item SPD1** — `ClientNet::HandleTimeSynch`'s tolerance (`render/sky.md` §3.8, A·R501;
/// `__real@404e000000000000`): the client clock more than this far ahead of the server's, for
/// more than this long, is the speed-hack report.
pub const SPEEDHACK_TOLERANCE_SECS: f64 = 60.0;
/// The report's `NetError` (`render/sky.md` §3.8): `compute_str_hash
/// ("ID_ConnectionError_RunningSpeedhack")`, string table enum 8 (`ServerEngine`,
/// `dat/stringtable.md` §5) — the 8 wire bytes `{stringID, tableID}` (`net/session.md` §3.4).
pub const ID_CONNECTION_ERROR_RUNNING_SPEEDHACK: (u32, u32) = (0x0361_611B, 8);

/// **Item NW1** — `ProcessReferralQueue`'s cap numerator (`net/session.md` §3.6, A·R401): an
/// entry with `280.0 / HANDSHAKE_WAIT_FOR_CONNECTION_TIMEOUT ≤ nAuthsSent` is dropped.
pub const REFERRAL_RETRY_SPAN_SECS: f64 = 280.0;

/// `SharedNet::EnqueuePak`'s spacing: an AckSequence is queued when `Timer::cur_time −
/// timeStamp_ ≥ 2.0` (`net/session.md` §3.2's periodic-sends table, A·R393).
pub const ACK_SEQUENCE_INTERVAL: f64 = 2.0;
/// One local interval — the flow queue's 0.5 s of `Timer::local_time`, the header's
/// `interval_` (`session.md` §3.2; `transport.md` §3.8's 0.5 s flow-control tick).
pub const LOCAL_INTERVAL_SECS: f64 = 0.5;
/// `CPlayerSystem`'s `REQUEST_TIMEOUT` (`physics/frame.md` §3.7 W1a `[F]` 110.0, A·R444): the
/// seconds an unanswered enter-world request waits before `ServerDied` (item FT10).
pub const REQUEST_TIMEOUT: f64 = 110.0;
/// `PacketController::CheckFlowControlTimers`' re-arm (`physics/frame.md` §3.7 W6 `[F]`,
/// `net/transport.md` §3.8): a recipient's flow-control timer, 0.5 s on (item FT9).
pub const FLOW_TIMER_SECS: f64 = 0.5;
/// `ClientFlowQueue::IncrementLocalInterval` queues TimeSync + EchoRequest every this many
/// local intervals (3.0 s).
pub const TIME_SYNC_INTERVALS: u16 = 6;
/// … and the ICmdCommand every this many (110 s).
pub const ICMD_INTERVALS: u16 = 220;

/// `ReceiverData::m_ConnectionState` (`net/session.md` §3.2, the PDB enum). This client
/// writes 0, 4, 5, 6 and 7; 1–3 are named for the table.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(dead_code)]
enum ConnectionState {
    Disconnected = 0,
    AwaitingWorldAuth = 1,
    AuthSent = 2,
    ConnectionRequestSent = 3,
    ConnectionRequestAcked = 4,
    Connected = 5,
    DisconnectReceived = 6,
    DisconnectSent = 7,
}

/// The top-level opcode of a q10 blob on a gid's list (`Session::stub_queue`).
fn blob_opcode(blob: &[u8]) -> u32 {
    blob.get(..4)
        .map_or(0, |w| u32::from_le_bytes([w[0], w[1], w[2], w[3]]))
}

/// `SharedNet::receivers_` — **256 slots**, indexed by the server datagram's `recID_`
/// (`net/session.md` §3.1, §3.2's receiver slot law; item NG4).
pub const RECEIVER_SLOTS: usize = 0x100;

/// One `CReferralQueueEntry{ServerAddr, qwCookie, idServer, nAuthsSent}` (`net/session.md`
/// §3.3 / §3.6): the WorldLoginRequest re-sent every
/// [`HANDSHAKE_WAIT_FOR_CONNECTION_TIMEOUT`] until the fill on `id_server`'s slot removes it.
struct ReferralEntry {
    server_addr: SocketAddr,
    cookie: u64,
    id_server: u16,
    auths_sent: u32,
    /// The caller's clock at the last WorldLoginRequest send; `None` right after a send
    /// from `on_datagram` (no clock there) — the next [`Session::process_connections`]
    /// stamps it, as the ConnectResponse timer does.
    sent_at: Option<f64>,
}

/// Per-connection handshake + channel state — one `ReceiverData` slot of `net/session.md`
/// §3.2's receiver table (with its `RecipientData`, the send destination), at index
/// `recID_` of [`Session`]'s 256-slot table (items NG3, NG4).
struct ConnState {
    /// The `RecipientData` destination — `PacketController::AddRecipient(recID_, source
    /// sockaddr, …)`: the filling ConnectRequest's own source, address AND port as
    /// received (`session.md` §3.3). Every send on this connection goes here.
    server: SocketAddr,
    /// `ReceiverData::m_ConnectionState` (§3.2).
    state: ConnectionState,
    /// `ReceiverData::m_RecID` — the slot id, the header `recID_` of the ConnectRequest
    /// that filled it. **Non-zero = established** (`session.md` §3.2's receiver slot
    /// law); 0 = never filled.
    rec_id: u16,
    /// `ReceiverData::m_Addr` — the filling ConnectRequest's own source sockaddr, whole.
    /// `VerifyHeader` compares only its IPv4 address; the port is read nowhere.
    addr: Option<SocketAddr>,
    /// `recID_` the client sends with = the server's `NetID` (§3.3). 0 until known.
    net_id: u16,
    /// Connection generation, echoed from the ConnectRequest (§3.1).
    iteration: u16,
    /// `m_qwReferralCookie` — the ConnectRequest's cookie (echoed in ConnectResponse);
    /// a Referral naming this slot while it is live overwrites it (§3.3). `ProcessPacket`
    /// zeroes it on the 4 → 5 promotion and on every packet the slot accepts in state 5
    /// (`net/session.md` §3.6, A·R413; item NW3), so in state 5 it is non-zero only between a
    /// live-slot Referral and the slot's next accepted packet.
    cookie: u64,
    /// Where the ConnectResponse goes (server port + 1, §3.1) — retained so it can be
    /// **retransmitted on a timer** until the connection is established (§3.2/§4).
    connect_ack_to: Option<SocketAddr>,
    /// The caller's clock at the last ConnectResponse send, as
    /// [`Session::process_connections`] saw it — the `HANDSHAKE_WAIT_FOR_CONNECTION_TIMEOUT`
    /// timer's base. `None` right after a send from `on_datagram` (this layer has no
    /// clock there); the next `process_connections` stamps it.
    connect_ack_at: Option<f64>,
    /// `ReceiverData`'s sequence half (`transport.md` §3.8, item NK1): `highestIDReceived_`
    /// (the AckSequence's value) and `m_SeqIDsWeNAKed`, the gap ids still owed.
    recv: RecvState,
    /// `ReceiverData::timeStamp_` — the `Timer::cur_time` the last AckSequence was queued
    /// at (§3.2's table). `None` = none yet: the first pass in state 5 queues one.
    ack_at: Option<f64>,
    /// The flow queue's local interval id — advanced by the whole [`LOCAL_INTERVAL_SECS`]
    /// steps of `Timer::local_time` elapsed while the slot is serviced, stamped on every outgoing packet's
    /// `interval_` (`transport.md` §3.4).
    local_interval: u16,
    /// The `Timer::local_time` the next local interval is due at; `None` until the first
    /// pass after the fill arms it.
    interval_due: Option<f64>,
    /// A TimeSync + EchoRequest pair queued and HELD (§3.2: masks above `0x00FFFFFF`
    /// never go out alone) until the next AckSequence or data packet carries it. Both
    /// values are time-sensitive — filled when the packet is built.
    held_time_sync: bool,
    /// A Flow `{cbDataRecvd, interval}` queued and HELD the same way (mask `0x08000000`,
    /// sequenced, never alone; `transport.md` §3.8, item FL1).
    held_flow: Option<(u32, u16)>,
    /// `ReceiverData::m_CurrentRemoteInterval` — the newest server `interval_` accepted on
    /// this slot (`transport.md` §3.8's Flow report; 0 = none yet).
    remote_interval: u16,
    /// `ReceiverData::m_BytesReceived` — the summed datagram lengths (`datalen_ + 20`) of
    /// the accepted server packets of `remote_interval`.
    bytes_received: u32,
    /// **Item NW2** — `ReceiverData::m_LocalTimeLastGotData` (`net/session.md` §3.2, A·R410):
    /// the `Timer::local_time` of the last datagram on this slot that passed the header,
    /// sequence and checksum checks. No seed — the first stamp is the filling ConnectRequest.
    last_got_data: Option<f64>,
    /// The outbound encrypted/reliable channel (WE·C1), seeded from the
    /// ConnectRequest's `IncomingSeed` (the client→server keystream, crypto.md §3.1).
    send: Option<SendChannel>,
    /// **Item FT9 — W6's recipient** (`physics/frame.md` §3.7 W6, `net/transport.md` §3.8): the
    /// flow-control timer's key (`Timer::cur_time`; `None` = due on the next W6), `onQueue_`
    /// (on `haveNaks_`), and what `FlowQueue::Empty` builds and sends there — the queued
    /// AckSequence (`EnqueuePak`), the queued RequestRetransmit ids (`EnqueueNaks`), the server's
    /// NAKed ids to answer (`EnqueueAcks` → `TransmitAcks`), and the newest AckSequence the
    /// server sent (`QueueFlush` → `FlushSentPackets`); `disconnect_sent` = the state-6 `{0, 0}`
    /// went out.
    flow_timer: Option<f64>,
    on_queue: bool,
    queued_ack: Option<u32>,
    queued_naks: Option<Vec<u32>>,
    queued_resends: Vec<u32>,
    queued_flush: Option<u32>,
    disconnect_sent: bool,
    /// **Item SPD1** — the speed-hack reports `HandleTimeSynch` enqueued on this connection
    /// (`render/sky.md` §3.8), each its own packet at the next W6.
    queued_speedhack: u32,
    /// The server→client keystream (`OutgoingSeed`) for inbound checksum VERIFY.
    recv_keys: Option<KeySchedule>,
}

impl ConnState {
    fn new() -> ConnState {
        ConnState {
            server: unspecified_addr(),
            state: ConnectionState::Disconnected,
            rec_id: 0,
            addr: None,
            net_id: 0,
            iteration: 0,
            cookie: 0,
            connect_ack_to: None,
            connect_ack_at: None,
            recv: RecvState::new(),
            ack_at: None,
            local_interval: 0,
            interval_due: None,
            held_time_sync: false,
            held_flow: None,
            remote_interval: 0,
            bytes_received: 0,
            last_got_data: None,
            send: None,
            recv_keys: None,
            flow_timer: None,
            on_queue: false,
            queued_ack: None,
            queued_naks: None,
            queued_resends: Vec::new(),
            queued_flush: None,
            disconnect_sent: false,
            queued_speedhack: 0,
        }
    }

    /// `m_RecID ≠ 0` — the slot is established and linked into the connection list
    /// (`session.md` §3.2's receiver slot law).
    fn established(&self) -> bool {
        self.rec_id != 0
    }

    /// May anything be sent on this connection (`net/session.md` §3.2, item FX1)? Established,
    /// and not in state 6 or 7: in state 6 the client's own `{0, 0}` goes first (the state-6
    /// arm of [`Session::process_connections`]) and after it **nothing else is ever sent on
    /// that connection** — no App send, no flow-queue packet, no retransmit answer.
    fn may_send(&self) -> bool {
        self.established()
            && !matches!(
                self.state,
                ConnectionState::DisconnectReceived | ConnectionState::DisconnectSent
            )
    }

    /// `ReceiverData::Clear`, `RemoveConnection`'s body (`session.md` §3.2): `m_RecID`,
    /// `m_NetID` and `m_ConnectionState` zeroed; `m_Addr` left stale (read only while
    /// `m_RecID ≠ 0`). The slot leaves the connection list with its `m_RecID`.
    fn clear(&mut self) {
        self.rec_id = 0;
        self.net_id = 0;
        self.state = ConnectionState::Disconnected;
    }
}

/// **Item FE3** — one early save (`ui/frontend.md` §3.6.5.1a): a `0xF7E2` kept in state 1,
/// as its (`m_idDatFile`, `m_qdid`).
pub type DddEarlySave = ((u32, u32), (u32, u32));

/// **Item DDD1** — one download record the `0xF7E7` named (`ui/frontend.md` §3.6.5.1b
/// (a″)): a `MissingIteration` that owes downloads. When its last download is saved, the
/// DAT's iteration set gains `iteration` (`SaveIterationList`). Several pending entries can
/// point at one record (the record's several download ids).
#[derive(Debug, Clone, Copy)]
struct DddRecord {
    dat_file: (u32, u32),
    iteration: u32,
    /// Downloads still unsaved; at 0 the iteration list is written.
    remaining: u32,
}

/// `CLCache::m_DDDState` (`+0x1F4`, `ui/frontend.md` §3.6.5.1a — the PDB's enum).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DddPhase {
    /// `dddIdle` 0 — no interrogation seen yet.
    Idle,
    /// `dddInterrogationReceved` 1 — `0xF7E5` answered with `0xF7E6`.
    Answered,
    /// `dddPatching` 2 — a `0xF7E7` arrived.
    Patching,
    /// `dddEndSent` 3 — the client's own `0xF7EA` went out.
    EndSent,
    /// `dddRunTime` 4 — `OnEndDDD` ran: the exchange is complete.
    Complete,
}

/// The world-entry progression (§3.7 ordering: DDD → request → ready → enter →
/// PlayerCreate → the player's ObjectCreate).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EnterPhase {
    Idle,
    /// `select_character` called; `0xF7C8` not yet sent (waiting on DDD).
    Pending {
        gid: ObjectId,
    },
    /// `0xF7C8` sent; awaiting `0xF7DF` ServerReady.
    Requested {
        gid: ObjectId,
    },
    /// `0xF657` sent; awaiting the q10 stream.
    Sent {
        gid: ObjectId,
    },
}

/// One object the entry stream created (WE·R3 §3.7.2), reduced to what a movement
/// test needs: what it is called and where it is. The full object/property model is
/// M5 — this is a directory, not a world model.
#[derive(Debug, Clone, PartialEq)]
pub struct KnownObject {
    pub gid: ObjectId,
    pub name: PString,
    /// `PublicWeenieDesc._plural_name` — kept because `ui/framework.md`
    /// §3.19.8's item-cell tooltip reads the PLURAL name for a stack of more
    /// than one, and it is *"a second server-supplied string and not the
    /// singular with an 's'"*.
    pub plural_name: Option<PString>,
    pub wcid: u32,
    /// `PublicWeenieDesc.object_type` — the ITEM_TYPE bitfield, carried verbatim
    /// (its values are not in the specs; nothing here interprets it).
    pub object_type: u32,
    /// `PublicWeenieDesc._spellID` — a caster item's built-in spell (the spell bar's
    /// endowment, `ui/panels.md` §6.4.2).
    pub spell_id: Option<u16>,
    /// `PublicWeenieDesc._stackSize` as created — `ObjectCompatibleWithSpellTargetType`'s
    /// stack refusal reads it for any object (`ui/panels.md` §6.4.2.1 row 5).
    pub stack_size: Option<u16>,
    /// `PublicWeenieDesc._value` / `_maxStackSize` as created — the vendor window's
    /// stock-cell law and price law read them off the materialised stock object, and the
    /// stock-cell law rewrites `_stackSize` / `_value` in place (`ui/panels.md` §6.6.4
    /// item 3 — [`Session::rewrite_stock_stack`], item VW1).
    pub value: Option<u32>,
    pub max_stack_size: Option<u16>,
    /// `PublicWeenieDesc._useRadius` — the vendor window's range watch
    /// (`ui/panels.md` §6.6.2 item 3.4). `None` when the create carried none.
    pub use_radius: Option<f32>,
    /// `_cooldown_id` / `_cooldown_duration` (`ui/widgets.md` §4.2.1 (d), item LK1).
    pub cooldown_id: Option<i32>,
    pub cooldown_duration: Option<f64>,
    /// `_itemsCapacity` / `_containersCapacity` as created — `BuySingleItem`'s slot kind
    /// for a stock object (`ui/panels.md` §6.6.7 item 1, item VW3).
    pub items_capacity: Option<u8>,
    pub containers_capacity: Option<u8>,
    pub position: Option<objects::Position>,
    /// `PhysicsDesc.setup_id` (`CSETUP`) — the model a viewer draws this object
    /// with. `None` for objects created without one (e.g. vendor stock rows,
    /// which exist only as descriptors).
    pub setup_id: Option<u32>,
    /// `PhysicsDesc.object_scale` (`OBJSCALE`).
    pub scale: Option<f32>,
    /// `translucencyOriginal` (`CPhysicsObj+0xB8`) — the floor every translucency
    /// setter reads (`render/camera.md` §3.7.1 item 2). Its writers are the ObjDesc
    /// appliers, from the wire's `TRANSLUCENCY 0x40000` (`net/messages-inbound.md`
    /// §3.7.4 field 14), and the constructor (0.0). Read through
    /// [`Session::owner_terms`].
    pub translucency_original: f32,
    /// `PublicWeenieDesc.icon_id` (`ICON` DID, base 0x06000000) — the 2D icon
    /// an item draws in a slot/grid. A drawable fact the flat directory keeps
    /// so the HUD's item slots can resolve it (like `setup_id` for the model).
    /// `None`/`0` for objects with no icon.
    pub icon_id: Option<u32>,
    /// `PublicWeenieDesc.icon_underlay` / `icon_overlay` — the ICON DIDs the
    /// item system composites under/over the icon (`ui/widgets.md` §4.2:
    /// `GetIcon` returns a pre-composited icon). `None` when absent.
    pub icon_underlay: Option<u32>,
    pub icon_overlay: Option<u32>,
    /// `PublicWeenieDesc.effects` (`UIEffects`) — picks the icon's outline
    /// colour (`ui/widgets.md` §4.2 `RenderIcons`); 0 when absent.
    pub effects: u32,
    /// The create's `ObjDesc` (§3.7.3) — the object's current composited
    /// appearance (base body + clothing overrides, `dat/clothing.md` §3.5),
    /// exactly as the wire delivered it: the input to a dressed render (the
    /// paperdoll doll is `get_player_visualdesc()` applied to a clone,
    /// `ui/widgets.md` §4.7). Replaced whole by `UpdateObject`; `None` for
    /// descriptor-only objects (vendor stock).
    ///
    /// **This is the client's ONE copy**, and since A·R101 it is also what an
    /// in-session `ObjDescEvent 0xF625` re-dresses: not replaced whole, but
    /// merged through [`appearance::apply_obj_desc_event`] — palettes REPLACE,
    /// parts and texture maps MERGE (`dat/clothing.md` §3.7 as corrected).
    /// `scene::dyn_snapshot` reads it every rebuild, so the world body follows;
    /// the paperdoll and the examine avatar read it too, on
    /// [`Event::PlayerObjDescChanged`].
    pub obj_desc: Option<objects::ObjDesc>,
    /// **Item INVUI1** — the revision of [`Self::obj_desc`]: a session-wide stamp taken at
    /// every write of it (the create, the `UpdateObject` delta, an `ObjDescEvent` merge), so a
    /// dressed clone (`ui/widgets.md` §4.7, the paperdoll) keys on a number, never on a copy
    /// of the descriptor. 0 for an object no descriptor was ever written into.
    pub desc_rev: u64,
    /// `PublicWeenieDesc._bitfield` — the `BF_*` word (`world/inventory.md`
    /// §3.14.10). `ui/panels.md` §6.9.2's colour ladder reads six of its bits
    /// (UiHidden / Portal / Vendor / Attackable / Admin+HiddenAdmin /
    /// FreePkStatus) and its membership rule a seventh. **Item BF2: not held here** —
    /// read [`Session::object_bitfield`] (the one table in the inventory model).
    /// `pwd._material_type` (header bit `0x80000000`), 0 when absent — `GetObjectName`'s step 3
    /// reads it (`world/inventory.md` §3.16, item TS1).
    pub material_type: u32,
    /// `ACCWeenieObject`'s own `WTimeStamper` (`types/updates.md` §3.5.2): EVERY held object
    /// owns one, a quality table or not — an update for an object without a qualities record
    /// still consumes its stamp (§3.5.3). An object `create_known` registered (every
    /// `0xF745`) keeps its stamps in its [`ObjectRegistry`] record; this one serves a held
    /// object with no record there — the descriptor-only vendor stock (item PK1).
    pub stamps: ac_object::TimeStamper,
    /// `_blipColor` / `_radar_enum` — §6.9.2's ladder row 1 and its membership
    /// gate. Absent on the wire is the same as the enum's own zero (`Undef` /
    /// "no override"), so both flatten to a byte.
    pub blip_color: u8,
    pub radar_enum: u8,
    /// `_hook_type` / `_hook_item_types` — the create's fields 28 / 29, written by the Int
    /// `OnStatUpdated` ids 151 / 152 (`types/updates.md` §3.5.3, item OQ1).
    pub hook_type: u16,
    pub hook_item_types: u32,
    /// `_monarch` — the head of this object's allegiance, which §6.9.2's shape
    /// ladder compares against the player's own.
    pub monarch: Option<u32>,
    /// `_pet_owner` — `ui/panels.md` §6.1.2's arm 1 and `ObjectIsAttackable`'s pet
    /// test (item D3). `None` when the descriptor carried none.
    pub pet_owner: Option<u32>,
    /// `_burden` (`messages-inbound.md` §3.7.5 field 23). Item EXT33: kept for a host, which
    /// reads it as the burden property; nothing of the client's reads it. `None` when the
    /// descriptor carried none.
    pub burden: Option<u16>,
    /// Item HB1 — the housing barrier's three weenie fields (`physics/collision.md`
    /// §3.16.2): `_pscript` (`+0x11C`; create field 22, `0x02D8` DataID 44), 0 =
    /// `PS_Invalid`.
    pub pscript: u16,
    /// `house_owner_iid` (`+0x114`; create field 26, `0x02DA` InstanceID 32) — 0
    /// is unowned, which admits everyone.
    pub house_owner_iid: u32,
    /// `RestrictionDB *_db` (`+0x118`; create field 27 — *"a new DB, then its
    /// `UnPack`"* — and `0x0248` through [`HOUSE_STAMP_KEY`]'s byte stamp,
    /// §3.16.5). `None` is a NULL pointer, which admits.
    pub house_restrictions: Option<ac_proto::interactevents::RestrictionDb>,
    /// `PhysicsDesc.state` — the whole `PhysicsState` word as the create
    /// delivered it. `collision.md` §3.13's three-arm table reads two of its
    /// bits to decide whether a dynamic object blocks the body, and
    /// `messages-inbound.md` §3.7.11 records that **a door's word never changes
    /// after its create** (0 of 3,042,266 retail `0xF74B` are addressed to
    /// one). `0xF74B SetState` replaces it wholesale where it does arrive
    /// (§3.4: it is not a set/clear delta).
    pub state: u32,
    /// `PhysicsDesc.phstable_id` (`PETABLE` DID, §3.7.4 field 7) — the object's own
    /// `PhysicsScriptTable`. `set_hidden` asks it for `PS_Hidden` / `PS_UnHide` at
    /// intensity **1.0**, the client's own constant, and an object that has no table
    /// plays nothing at all (`world/portalspace.md` §8.1.2 step 2).
    pub phstable_id: Option<u32>,
    /// `PhysicsDesc.stable_id` (`STABLE 0x800`, §3.7.4 field 6) — the object's own
    /// `CSoundTable`. `set_description` releases whatever the Setup bound and loads only
    /// this (`render/particles.md` §3.1): absent → no table, and `0xF750` / a
    /// `SoundTableHook` on it plays nothing (`audio/sound.md` §3.5.1, item SN2).
    pub stable_id: Option<u32>,
    /// `PhysicsDesc.mtable_id` (`MTABLE` DID) — which motion table says what a
    /// command animates. `physics/animation.md` §3.2.
    pub mtable_id: Option<u32>,
    /// The create's `forward_command`, as the packed 16-bit index the wire
    /// carries. For a door this IS its current pose: `0x0B` On (open) / `0x0C`
    /// Off (closed) — `messages-inbound.md` §3.7.11's correlation table.
    pub forward_index: Option<u16>,
    /// Item DR1 — `update_times[MOVEMENT_TS]` and `[SERVER_CONTROLLED_MOVE_TS]`
    /// (`physics/movement.md` §3.10): the stamps `CPhysics::SetObjectMovement`'s
    /// two gates compare against. Seeded from the create's `PhysicsDesc.timestamps
    /// [1]` / `[5]`, moved by every movement it applies.
    pub movement_ts: u16,
    pub server_control_ts: u16,
    /// Item PP1 — the create's `MOVEMENT` payload in one line (type, the type-0
    /// state's forward and style indices, the header style, or the decode error):
    /// what the Motion the object is tracked as was seeded from. A log line, not a
    /// pose.
    pub movement_note: Option<String>,
    /// Item RC3 — the create's `MOVEMENT` `autonomous` word (non-zero), recorded as
    /// the object's `last_move_was_autonomous` (`movement.md` §3.10).
    pub movement_autonomous: bool,
    /// The create's `PhysicsDesc` took the `MOVEMENT` arm (`messages-inbound.md`
    /// §3.7.4 field 3 present). `world/inventory.md` §3.9: on that arm
    /// `set_description` makes no `SetPlacementFrameInternal(animframe_id)`
    /// call — the part array keeps `CreateSetup`'s key 0x65 as its fallback
    /// pose and the movement's own animation poses the parts
    /// (`physics/animation.md` §3.10); on the other arm the placement key is
    /// the `ANIMFRAME_ID` slot, or 0 when the flag is absent.
    pub movement_arm: bool,
    /// The create's `InterpretedMotionState.current_style`, as the packed
    /// 16-bit index (`physics/movement.md` §3.3; absent ⇒ the default style).
    pub style_index: Option<u16>,
    /// The create's decoded `MOVEMENT` payload body as the wire carried it, any type
    /// (`movement.md` §3.10) — item C4: what a creature's own motion queue is seeded
    /// from (`acre::motions`); item PCRE3: a type 6–9 body whole, not only a type-0
    /// state. `None` when the create's movement was absent or unreadable.
    pub movement_body: Option<ac_proto::movement::MovementBody>,
    /// `PhysicsDesc.friction` / `.elasticity` (§3.7.4 fields 12/13) — a
    /// gravity body's own constants (`collision.md` §3.1: defaults 0.95 / 0.05).
    pub friction: Option<f32>,
    pub elasticity: Option<f32>,
    /// **Item MS1** — `PhysicsDesc.velocity` / `.omega` (§3.7.4): a missile's
    /// launch velocity and tumble, and `.default_script` (its impact effect,
    /// played out of its own `PETABLE`). `None` for an object with none.
    pub velocity: Option<[f32; 3]>,
    pub omega: Option<[f32; 3]>,
    pub default_script: Option<u32>,
    /// `PhysicsDesc.default_script_intensity` (§3.7.4 field 19) — `play_default_script`'s
    /// `GetScript(default_script, default_script_intensity)` (`collision.md` §3.14.4, item SF2).
    pub default_script_intensity: Option<f32>,
    /// **Where the object's CREATE put it** (`messages-inbound.md` §3.7.4 field
    /// 4), kept separately from [`Self::position`] because the two are
    /// different facts and the difference is the whole of the roadmap row
    /// *"objects rest at the wrong height"*: a create's z is a **drop height**,
    /// and the server publishes the resting z afterwards in a `0xF748`
    /// (§3.7.6). Retail's Bruised Apple is created at z 1.5 and rests at 0.944,
    /// 2.4 cm over the desk. `dyn-rest` gates the pair offline; this field
    /// exists so a LIVE capture can say which of the two it is looking at
    /// instead of leaving it to be inferred from a picture.
    pub create_pos: Option<objects::Position>,
    /// How many `0xF748 UpdatePosition` this object has been given, and the
    /// first and last of them as `(z, has_contact)`. Diagnostic only — nothing
    /// draws from these — and bounded: three scalars, not a log.
    ///
    /// **A zero here is the evidence a live run needs.** "The shard never sent
    /// a rest position" is then a printed absence rather than a guess from a
    /// height that happens to match the create.
    pub position_updates: u32,
    pub first_position_update: Option<(f32, bool)>,
    pub last_position_update: Option<(f32, bool)>,
    /// Item GS1 — `update_times[TELEPORT_TS]` (`physics/movement.md` §3.11 gates 1–2;
    /// `physics/collision.md` §3.10.1 (c) 3): seeded from the create's `PhysicsDesc`
    /// stamp `[4]`, advanced by every `0xF748` whose teleport stamp is NEWER.
    pub teleport_ts: u16,
    /// Item GS1 — whether the LAST `0xF748` taken carried a newer teleport stamp: the
    /// sims read it with `position_updates` and take `MoveOrTeleport`'s teleport arm
    /// (a placement, never a slide) when it is set.
    pub last_position_teleport_newer: bool,
}

/// The `forward_command` a create's `MOVEMENT` payload carries, as the packed
/// 16-bit index the wire uses.
///
/// `PhysicsDesc.movement` is the serialized movement byte string; the create
/// stores it raw because nothing before A·R102 needed it. For a **door** it is
/// the object's current pose (`messages-inbound.md` §3.7.11:
/// `command_ids[0x0B] = On`, `[0x0C] = Off`, and 232,954 of 232,955 solid door
/// creates name `Off`), which is why the decode is here rather than in the door
/// module: this is the wire, and `doors` is the behaviour over it.
///
/// `None` covers all four honest cases — no payload, a zero-length one, one
/// that will not decode, and a movement type that is not the type-0
/// `InterpretedMotionState` (`physics/movement.md` §3.10). A payload this
/// client cannot read is not a pose it may guess at.
/// `PublicWeenieDesc::SetPlayerKillerStatus(value)` (`world/inventory.md` §3.14.11 §2, item
/// PK1): one PK bit set and the other two cleared, every other bit of the word untouched —
/// `4` (PK) → `0x20`, `0x40` (PK Lite) → `0x2000000`, `0x20` (Free) → `0x200000`, any other
/// value → all three clear.
pub fn set_player_killer_status(bitfield: u32, value: i32) -> u32 {
    use ac_physics::collide::Weenie as W;
    let all = W::BF_PLAYER_KILLER | W::BF_FREE_PKSTATUS | W::BF_PKLITE_PKSTATUS;
    let set = match value {
        4 => W::BF_PLAYER_KILLER,
        0x40 => W::BF_PKLITE_PKSTATUS,
        0x20 => W::BF_FREE_PKSTATUS,
        _ => 0,
    };
    (bitfield & !all) | set
}

/// `ACCWeenieObject::SetCellBarrierImmune(value)` — Bool property **25** sets or
/// clears `_bitfield & BF_IMMUNE_CELL_RESTRICTIONS (0x400000)` (`physics/collision.md`
/// §3.16.2, item HB1); every other bit untouched.
pub fn set_cell_barrier_immune(bitfield: u32, value: i32) -> u32 {
    if value != 0 {
        bitfield | BF_IMMUNE_CELL_RESTRICTIONS
    } else {
        bitfield & !BF_IMMUNE_CELL_RESTRICTIONS
    }
}

/// `BF_ADMIN` — `PublicWeenieDesc._bitfield` bit `0x100000` (§3.16.3 step 3).
pub const BF_ADMIN: u32 = 0x10_0000;
/// The Bool overload of `ACCWeenieObject::OnStatUpdated` (`types/updates.md` §3.5.3;
/// `world/inventory.md` §3.14.12 item 2, A·R335, item CX2): six Bool ids write one
/// `_bitfield` bit each, ORed in on a non-zero argument and cleared on zero — 1 `Stuck` →
/// `0x4`; **3 `Locked` → `SetOpenable(value == 0)`, `BF_OPENABLE 0x1`, the one inverted arm**;
/// 22 `Inscribable` → `0x2`; 24 `UiHidden` → `0x80`; 25 `IgnoreHouseBarriers` → `0x400000`;
/// 26 `HiddenAdmin` → `0x40`. Every other id (`Open` 2, `DefaultOpen` 34, `DefaultLocked` 35
/// included) touches no bit: `None`.
pub fn on_stat_updated_bool(bitfield: u32, id: u32, value: i32) -> Option<u32> {
    use ac_inventory::place::bf;
    let (bit, on) = match id {
        1 => (bf::STUCK, value != 0),
        3 => (bf::OPENABLE, value == 0),
        22 => (bf::INSCRIBABLE, value != 0),
        24 => (bf::UI_HIDDEN, value != 0),
        25 => return Some(set_cell_barrier_immune(bitfield, value)),
        26 => (bf::HIDDEN_ADMIN, value != 0),
        _ => return None,
    };
    Some(if on { bitfield | bit } else { bitfield & !bit })
}

/// `BF_IMMUNE_CELL_RESTRICTIONS` — `_bitfield` bit `0x400000` (§3.16.2 / §3.16.3).
pub const BF_IMMUNE_CELL_RESTRICTIONS: u32 = 0x40_0000;

/// `ACCWeenieObject::CanBypassMoveRestrictions()` (§3.16.3 step 3): `_bitfield &
/// BF_ADMIN` **and** `& BF_IMMUNE_CELL_RESTRICTIONS`.
pub fn can_bypass_move_restrictions(bitfield: u32) -> bool {
    bitfield & BF_ADMIN != 0 && bitfield & BF_IMMUNE_CELL_RESTRICTIONS != 0
}

/// The `WTimeStamper` slot `_house_ts` (`+0x7C` of the stamper, `physics/collision.md`
/// §3.16.5 item 3) as a key of the object's [`ac_object::TimeStamper`] — one byte per
/// object, outside every `StatType << 16 | property` key a quality update uses
/// (`ac_object::StatType::stamp_key`), on the same ±0x7F window (`types/updates.md`
/// §3.5.2; equal is accepted).
pub const HOUSE_STAMP_KEY: u32 = 0xFFFF_007C;

/// What `Handle_House__Recv_UpdateRestrictions` did with one `0x0248` (§3.16.5).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RestrictionVerdict {
    /// Step 1: `object == 0` or the player's own id.
    Ignored,
    /// Step 2: `GetWeenieObject(object)` null — nothing is kept for a later create.
    Dropped,
    /// Step 3: the byte stamp rejected the sequence.
    Rejected,
    /// Step 4: `SetRestrictions(db)`.
    Accepted,
}

fn forward_index_of(physics: &objects::PhysicsDesc) -> Option<u16> {
    movement_of(physics).1
}

/// `RestrictionDB` as `IsAllowedIn` reads it (`physics/collision.md` §3.16.2–§3.16.3,
/// item HB1): the open bit, the admitted monarch, the table's KEYS — the values are
/// never read. A legacy head folds its boolean into the open bit (§3.18.6).
pub fn house_db_of(db: &ac_proto::interactevents::RestrictionDb) -> HouseDb {
    let (open, monarch) = match db.head {
        ac_proto::interactevents::AccessHead::Legacy { open } => (open != 0, 0),
        ac_proto::interactevents::AccessHead::Versioned {
            bitmask, monarch, ..
        } => (bitmask & 1 != 0, monarch),
    };
    HouseDb {
        open,
        monarch,
        keys: db.entries.iter().map(|(k, _)| *k).collect(),
    }
}

fn restriction_db_summary(db: Option<&ac_proto::interactevents::RestrictionDb>) -> String {
    match db {
        None => "none".to_string(),
        Some(db) => {
            let h = house_db_of(db);
            format!(
                "open {} monarch {:#010x} keys {}",
                h.open,
                h.monarch,
                h.keys.len()
            )
        }
    }
}

/// The create's payload body whole (item C4; item PCRE3: every type, 0 and 6–9 —
/// `movement.md` §3.10 carrier table row 2), `None` when the create took no `MOVEMENT`
/// arm or its payload does not decode.
fn movement_body_of(physics: &objects::PhysicsDesc) -> Option<ac_proto::movement::MovementBody> {
    let (bytes, _autonomous) = physics.movement.as_ref()?;
    let payload = ac_proto::movement::MovementPayload::decode(bytes).ok()?;
    Some(payload.body)
}

/// Item PP1 — [`KnownObject::movement_note`]: the create's movement payload as the
/// log reads it. `None` when the create took no `MOVEMENT` arm.
fn movement_note_of(physics: &objects::PhysicsDesc) -> Option<String> {
    let (bytes, autonomous) = physics.movement.as_ref()?;
    Some(match ac_proto::movement::MovementPayload::decode(bytes) {
        Err(e) => format!("undecodable ({e:?}), {} bytes", bytes.len()),
        Ok(p) => match &p.body {
            ac_proto::movement::MovementBody::InterpretedState { state, .. } => format!(
                "type {} (interpreted state), forward index {:?}, style index {:?}, header style {:#06x}, autonomous {autonomous}",
                p.movement_type, state.forward_index, state.style_index, p.style_index
            ),
            other => {
                let body = format!("{other:?}");
                let head: String = body.chars().take(60).collect();
                format!(
                    "type {} ({head}…), header style {:#06x} — applied at the create from the pre-world frame (PCRE3)",
                    p.movement_type, p.style_index
                )
            }
        },
    })
}

/// The create's movement arm, decoded once: `(took the MOVEMENT arm, the
/// type-0 state's forward index, its style index)`. A payload this client
/// cannot read is not a pose it may guess at — both indices are `None` then,
/// but the ARM is still the wire's fact (`inventory.md` §3.9).
fn movement_of(physics: &objects::PhysicsDesc) -> (bool, Option<u16>, Option<u16>) {
    let Some((bytes, _autonomous)) = physics.movement.as_ref() else {
        return (false, None, None);
    };
    let Ok(payload) = ac_proto::movement::MovementPayload::decode(bytes) else {
        return (true, None, None);
    };
    // `movement.md` §3.10: the payload HEADER's `style_index` is applied first
    // (`DoMotion(style)`), then a type-0 body's own style, when it carries one,
    // is adopted over it. A create whose state names no style therefore stands
    // in the header's style — the portal's `00 00 3d 00 …` is style 0x3D (item
    // PS2g); before this the header style was dropped and the table's default
    // stood in for it (the same style, for that table).
    let header_style = Some(payload.style_index);
    match payload.body {
        ac_proto::movement::MovementBody::InterpretedState { state, .. } => (
            true,
            state.forward_index,
            state.style_index.or(header_style),
        ),
        _ => (true, None, header_style),
    }
}

/// One `0xF625 ObjDescEvent` as it reached this client, and what happened to it
/// ([`Event::ObjDescEventSeen`]).
///
/// Everything here is a FACT OFF THE WIRE or a stored value read at decision
/// time — nothing is inferred, because the point is to tell "the shard never
/// named the part" from "we refused a part it did name". Read it in that order:
///
/// 1. `parts` — did the event name the part at all? An un-equip on retail names
///    it with the Setup's default GfxObj (`messages-inbound.md` §3.7.9, A·R108).
///    An empty or short list on an un-equip is the shard omitting, and a faithful
///    client must then keep the part drawn.
/// 2. `verdict` — did both gates let it through? `ts1` against `stored_instance`
///    is §3.6's three-way gate (only EQUAL acts), `ts2` against `stored_objdesc`
///    is strictly newer.
/// 3. `merged_parts` — what the object wears after the merge. A part in `parts`
///    that is not here with the same DID is this client losing a named revert.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ObjDescTrace {
    pub gid: ObjectId,
    /// Is this the local player? The player takes §3.7.9's second path.
    pub is_player: bool,
    /// `ts1` — the INSTANCE stamp the event carries, and the one held for the
    /// object when the gate ran. Equal is the only case that ACTS.
    pub ts1: u16,
    pub stored_instance: u16,
    /// `ts2` — OBJDESC_TS, gated STRICTLY newer, so equal is refused.
    pub ts2: u16,
    pub stored_objdesc: u16,
    /// False when the client holds no object for this gid — the event is queued
    /// under it and replayed by the create that introduces it.
    pub known: bool,
    /// `(part_index, GfxObj DID)` exactly as the event named them, in wire order.
    pub parts: Vec<(u8, u32)>,
    /// `(part_index, old SurfaceTexture DID, new)` — A·R108: a retarget the next
    /// desc omits PERSISTS on retail, so a client that replaces this list
    /// wholesale diverges on 2,395 retail events.
    pub textures: Vec<(u8, u32, u32)>,
    pub palette: Option<u32>,
    /// `(sub-palette DID, offset, numcolors)` in WIRE units (×8, 0 meaning 256).
    pub subpalettes: Vec<(u32, u8, u8)>,
    /// What `ac-inventory` did with it, in §3.6's own vocabulary.
    pub verdict: ObjDescVerdict,
    /// The object's part list AFTER the merge, when one happened — the answer to
    /// "did the named revert survive `apply_obj_desc_event`?". `None` when the
    /// event did not reach the merge, or the directory has no entry yet.
    pub merged_parts: Option<Vec<(u8, u32)>>,
}

/// §3.6's three statuses as this trace reports them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ObjDescVerdict {
    /// Both gates passed and the descriptor was merged onto the object.
    Applied,
    /// The instance gate passed; the **strictly newer** OBJDESC_TS gate refused
    /// it. A server re-sending the same stamp changes nothing, by design.
    RefusedStaleObjDescTs,
    /// `NETBLOB_QUEUED` — unknown gid, or an instance stamp NEWER than the one
    /// held. It does not overwrite; it defers.
    Queued,
    /// `NETBLOB_OLD_INSTANCE` — a stale event from a previous instance.
    OldInstance,
}

impl ObjDescTrace {
    /// One line for a console or a log file. Deliberately dense and total: an
    /// event that named nothing prints `parts=[]`, which is the whole finding if
    /// it is an un-equip.
    pub fn line(&self) -> String {
        let parts = self
            .parts
            .iter()
            .map(|(i, d)| format!("{i}:{d:#010X}"))
            .collect::<Vec<_>>()
            .join(" ");
        let merged = match &self.merged_parts {
            Some(m) => m
                .iter()
                .map(|(i, d)| format!("{i}:{d:#010X}"))
                .collect::<Vec<_>>()
                .join(" "),
            None => "-".to_string(),
        };
        let tex = self
            .textures
            .iter()
            .map(|(i, o, n)| format!("{i}:{o:#010X}->{n:#010X}"))
            .collect::<Vec<_>>()
            .join(" ");
        format!(
            "0xF625 gid={:#010X}{} ts1={:#06X}/stored={:#06X} ts2={:#06X}/stored={:#06X} known={} verdict={:?} parts[{}]=[{}] tex[{}]=[{}] pal={} subpal={} merged[{}]=[{}]",
            self.gid.0,
            if self.is_player { " PLAYER" } else { "" },
            self.ts1,
            self.stored_instance,
            self.ts2,
            self.stored_objdesc,
            self.known,
            self.verdict,
            self.parts.len(),
            parts,
            self.textures.len(),
            tex,
            match self.palette {
                Some(p) => format!("{p:#010X}"),
                None => "-".to_string(),
            },
            self.subpalettes.len(),
            self.merged_parts.as_ref().map_or(0, Vec::len),
            merged,
        )
    }
}

/// `PropertyInt 0xBC` (188) HeritageGroup — `IsOlthoi`'s read (`ui/chat.md` §3.2.1).
const HERITAGE_GROUP: u32 = 0xBC;
/// `PropertyBool 0x81` (129) — the hearer's translation switch (`ui/chat.md` §3.2.1).
const NO_OLTHOI_TALK: u32 = 0x81;

/// The connection lifecycle driver (`ClientNet`, `specs/net/session.md`).
pub struct Session {
    /// `SharedNet::receivers_`: [`RECEIVER_SLOTS`] slots, slot `r` the connection whose
    /// server datagrams carry `recID_ r` (`session.md` §3.1 / §3.2; item NG4).
    receivers: Vec<ConnState>,
    /// **Item FT5** — the connection list (`ClientNet` `+0x8820`, `physics/frame.md` §3.7 W4):
    /// the slots whose `m_RecID ≠ 0`, the ones `ProcessConnections` walks — never the 256.
    /// A fill links its slot, `RemoveConnection` unlinks it.
    /// [DERIVED — `physics/frame.md` §3.7 W4 (item FT5): the list is walked in SLOT order; the
    /// list's own order (where a fill links its node) is not stated.]
    live_slots: Vec<u16>,
    /// **Item FT9 — `PacketController::haveNaks_`** (`physics/frame.md` §3.7 W6): the recipients
    /// W6 services, in the order they were listed, each at most once (`onQueue_`).
    have_naks: std::collections::VecDeque<u16>,
    /// **Item FT5** — the caller drives retail's frame (`physics/frame.md` §3.7: the App and the
    /// front end): queue-9 blobs wait for `UIQueueManager::UseTime` (W1), queue-4 for
    /// `ProcessLogonEventQueue` (W5) and queue-10 for the SmartBox drain (W9i). Off, each is
    /// dispatched on arrival — the unattended harness loops, which drive no frame.
    frame_queues: bool,
    /// W1's queue — the UI queue (9 and the other game-event queues, `net/messages-inbound.md`
    /// §3.2), arrival order.
    ui_queue: std::collections::VecDeque<Vec<u8>>,
    /// W5's queue — queue 4, the logon event queue (`0xF7DE`, inbound §3.13.12).
    logon_queue: std::collections::VecDeque<Vec<u8>>,
    /// W9i's queue — queue 10, SmartBox's `in_queue` (`+0xE8`), arrival order.
    object_queue: std::collections::VecDeque<Vec<u8>>,
    /// `m_LogonData.ServerAddr` — the LoginRequest's destination. It writes no slot
    /// (`session.md` §3.2: only `HandleConnectionRequest` fills one).
    login_server: SocketAddr,
    /// The referral queue (`session.md` §3.3 / §3.6), one entry per `idServer`.
    referral_queue: Vec<ReferralEntry>,
    /// `ClientNet::logOffSent_` (`net/session.md` §3.8): set by `LogOffServer` ([`Session::logoff`]);
    /// the silence arm's referral re-queue runs only while it is clear (§3.6, item NW3).
    log_off_sent: std::sync::atomic::AtomicBool,
    /// **Item NW1** — what [`Session::process_connections`] raised, for
    /// [`Session::take_net_events`].
    net_events: Vec<Event>,
    /// **Item EW1** — the LogOff packets `LogOffServer` built inside a `RemoveConnection`
    /// (U144), handed to the caller by the pass or datagram that removed the slot.
    log_off_out: Vec<Outbound>,
    /// `ClientNet::logonRecID_` / `currServerRecID_` (`session.md` §3.3): indices into
    /// `receivers`, set together by the first ConnectRequest fill; a `ServerSwitch`
    /// re-points the current one. `RemoveConnection` never resets either;
    /// `ExitWorldDisconnect` points the current one at the logon one and `LogOffServer`
    /// zeroes the logon one (item EW1).
    logon_rec_id: u16,
    curr_rec_id: u16,
    /// `Timer::cur_time` / `Timer::local_time` as the last [`Session::process_connections`]
    /// pass latched them — the values a time-sensitive header (TimeSync, EchoRequest) is
    /// refreshed from when a data packet carries it (§3.2's table, `m_Flags` bit 8).
    net_cur_time: f64,
    net_local_time: f64,
    /// **Item NW2** — `SharedNet::lastDidUseTime_` (`net/session.md` §3.2, A·R410): the
    /// PREVIOUS net tick's entry `Timer::cur_time`, written at the END of
    /// [`Session::process_connections`]; 0.0 before the first. Not a receive stamp.
    last_did_use_time: f64,
    /// **Item SPD1** — `ClientNet` `+0x8A88` (`render/sky.md` §3.8, A·R501): the client clock
    /// `HandleTimeSynch` first found more than 60 s ahead of the server's; 0.0 = not ahead. One
    /// per session, never reset but by an in-tolerance TimeSync; nothing clears it after a send.
    speedhack_stamp: f64,
    /// Reassembles inbound blob fragments across both connections. Login data is not
    /// ephemeral, so retail keying is safe (`ac-net::frag`).
    reassembler: Reassembler,
    /// The process-global reliable blobID counters (`fragments.md` §3.7.2) — one
    /// pair shared across connections.
    blob_ids: BlobIdAllocator,
    character_set: Option<CharacterSet>,
    /// The world name the `0xF7E1 WorldInfo` handler last recorded
    /// (`ui/frontend.md` §5.4). The selection screen reads it back from HERE,
    /// not from the notice payload: `UpdateWorldName` fetches it off
    /// `Client::GetInstance()` and `RecvNotice_WorldName` is a byte-identical
    /// body, so the notice is a *trigger* and this is the value.
    world_name: Option<String>,
    /// The DDD declaration this client answers `0xF7E5` with; `None` = a DAT's iteration
    /// list did not load, and nothing is sent (item NW1, `messages-outbound.md` §3.7.3).
    ddd_response: Option<DddInterrogationResponse>,
    ddd: DddPhase,
    /// `m_ridDDDRegion` (`CLCache +0x1F0`): the `0xF7E5`'s `m_dwServersRegion`, the value
    /// event 4 carries (§3.6.5.1a).
    ddd_region: u32,
    /// **Item FE3** — `m_cbEarlySaves` (§3.6.5.1a): the compressed sizes of every `0xF7E2`
    /// that arrived in state 1 (interrogation received, no `0xF7E7` yet). Zeroed by
    /// `OnServerInterrogation`; event 3's value is `m_cbDataExpected` minus this.
    ddd_early_saves: u32,
    /// **Item FE3** — the early-save list (§3.6.5.1a): the (dat file, qdid) of each `0xF7E2`
    /// kept in state 1. Zeroed by `OnServerInterrogation`, cleared by `OnEndDDD`.
    ddd_early_saved: Vec<DddEarlySave>,
    /// **Item FE3** — `m_MissingIters` (§3.6.5.1a): the list `OnBeginDDD` copies from the
    /// `0xF7E7`; cleared by `OnEndDDD`.
    ddd_missing_iters: Vec<ac_proto::MissingIteration>,
    /// **Item DDD1** — the download records (`§3.6.5.1b` (a″)), one per `MissingIteration`
    /// that owes downloads, built AFTER the purge. Indexed by [`Session::ddd_pending`].
    ddd_records: Vec<DddRecord>,
    /// **Item DDD1** — the pending-download table (`RemovePendingDownload`): (dat file, id) →
    /// the [`Session::ddd_records`] entry that owes it (first-record-wins). A `0xF7E2` whose
    /// save lands in state 2 removes its own, and the last one out sends the client's
    /// `0xF7EA`. Cleared by `OnEndDDD`.
    ddd_pending: std::collections::BTreeMap<((u32, u32), u32), usize>,
    /// **Item DDD1 (ADR 0014)** — the DAT writer. `None` on the unattended / headless paths
    /// (no install, nothing written); `Some` under acre, which writes retail's DATs as
    /// retail does. Set by [`Session::set_ddd_writer`].
    ddd_writer: Option<crate::ddd_write::DddWriter>,
    /// **Item LS2** — `CLCache::UseTime` pops ONE queue-5 blob per frame (§3.6.5.1a).
    /// `Some` when the caller drives that frame ([`Session::ddd_use_time`]); `None` = the
    /// blob is handled on arrival (the unattended harness paths).
    ddd_queue: Option<std::collections::VecDeque<Vec<u8>>>,
    /// **Item LS2** — while `Some`, the UI queue (9) is held undispatched: retail's
    /// `KeepUIAlive` runs the net, the DDD queue and the UI tick, never
    /// `UIQueueManager::UseTime` (§3.6.5.2, §3.6.6 item 9). Released by
    /// [`Session::release_ui_queue`].
    ui_queue_held: Option<Vec<(u16, Vec<u8>)>>,
    enter: EnterPhase,
    /// The character-select SLOT a `0xF655` is outstanding for (§3.21.2).
    /// The ack names nothing, so this is the row it clears.
    deleting: Option<i32>,
    /// `CharGenState::slot` while a `0xF7D9` restore is outstanding — the row
    /// `messages-inbound.md` §3.21.1's code-1 answer unpacks its identity
    /// **over**.
    ///
    /// §5.3 is explicit that the char-gen slot is where *"which slot am I about
    /// to overwrite/create into"* lives **even outside creation**:
    /// `SelectCharacter` pushes the selected row's slot into it on every pick,
    /// and RESTORE is only reachable on a selected row (`UpdateButtons` shows
    /// it for a greyed selection and DELETE otherwise). So the slot recorded
    /// here when the send goes out is the same slot retail's handler reads back
    /// out of the char-gen state — computed from the gid rather than carried
    /// down from the screen, exactly as [`Session::delete_character`] does.
    restoring: Option<usize>,
    /// From `PlayerCreate` (`0xF746`) — the gid the server is admitting.
    player_id: Option<ObjectId>,
    /// The placing position: the player's own ObjectCreate `PhysicsDesc.pos`
    /// (§3.7.1), then kept fresh by `UpdatePosition`.
    player_position: Option<objects::Position>,
    /// True once the player's own ObjectCreate has been dispatched.
    player_created: bool,
    /// The LIVE player position for `ui/chat.md` §3.11's radar cut and §3.3's
    /// `ObjectsInRange` — the physics object's, which the App writes every frame
    /// (`Session::set_listener`); [`Session::player_position`] is only the wire's
    /// create/teleport position and goes stale the first step the player takes.
    /// `None` (a headless leg that never sets it) falls back to the wire position.
    listener: Option<(u32, [f32; 3])>,
    /// `SmartBox+0xE4` — the once-per-ARRIVAL latch `teleport_occured()` reads and
    /// clears (`messages-outbound.md` §3.7.4.2). Armed when the player lands: the
    /// world entry, and the destination of every server teleport. Read and cleared
    /// by [`Session::login_complete_tick`].
    arrival_pending: bool,
    /// `SmartBox+0xE0`, "a teleport is pending" — set by the `0xF751` handler and
    /// cleared by the position update that lands us (§3.7.4.2's three writers).
    /// Without it a teleport's own `0xF751` and its destination update cannot be
    /// told apart from an ordinary server correction.
    teleport_pending: bool,
    /// `SmartBox+0xDC position_update_complete` — the other half of
    /// `SmartBox::teleport_in_progress()` (`world/portalspace.md` §3.2), which is
    /// **derived, not a flag**: `player != 0 && position_update_complete == 0`.
    ///
    /// Cleared by every `PlayerPositionUpdated` (the player's own create, and the
    /// position that lands a teleport) and by the `0xF751` handler; **set only by
    /// [`Session::arm_arrival`]**, whose caller gates it on the cell load. That
    /// gating is the whole of portal space: while the landblock is still loading
    /// the arming block never runs, `teleport_in_progress()` stays true, and the
    /// ladder stays in `TAS_TUNNEL`.
    position_update_complete: bool,
    /// `CPlayerSystem+0x212 sendLoginCompletePending` (§3.7.4.3): the arrival came
    /// before the object stream finished, so the send is owed and the arrival of
    /// the last contained object is what drains it.
    send_login_complete_pending: bool,
    /// Item LC1 — `CPlayerSystem+0x214 allContainedObjectsReceived` (§3.7.4.3):
    /// 0 from the session's start (`CPlayerSystem::Begin`) until the first
    /// passing `AttemptSendLoginCompleteNotification`, then 1 for the rest of the
    /// character session. While 0, every owned item's move notice retries a
    /// pending send; once 1, nothing does — one attempt per arrival.
    all_contained_objects_received: bool,
    /// `CPlayerSystem+0x215` — `InitializePlayer` runs once per session.
    player_initialized: bool,
    /// **Item FT10 — `CPlayerSystem::logOnRequestTime`** (`+0x1F0`; `physics/frame.md` §3.7
    /// W1a, A·R444): the `Timer::cur_time` the `0xF657` CharacterEnterWorld went out at;
    /// 0.0 = none. Cleared by `InitializePlayer` (the session's first PlayerDescription) and
    /// by the stale arm as it fires ([`Session::stale_log_on_request`]); a log-off leaves it.
    log_on_request_time: f64,
    /// `CPlayerSystem+0x213 initialLoginComplete` (§3.7.4.3). The SEND is not under
    /// this latch — `0x00A1` goes out on every arrival; only the client-side
    /// once-per-session side effects are. Cleared by `ExecuteLogOff`, which for this
    /// client is [`Session::leave_world`].
    initial_login_complete: bool,
    /// Item CI1 (tooling, BACKLOG #3): the `0xF653` answers received — a probe's log-off
    /// wait counts the answer, not only the leave.
    execute_logoffs: u32,
    /// The player's `PhysicsDesc.timestamps[9]` from its own create — the seed for
    /// the four `update_times` a movement message echoes (`movement.md` §3.9).
    player_timestamps: [u16; 9],
    /// Every object the stream created, by gid (see [`KnownObject`]).
    /// Item MO1: the directory's one write path; every write the dynamics snapshot
    /// reads bumps its revision ([`Session::directory_revision`]).
    objects: crate::directory::Directory,
    /// Item OD2: the gids a `0xF745` / `0xF7DB` (re)built since the App last asked —
    /// `render/camera.md` §3.7.1 item 2 (c)/(f): each ran `set_description`, whose
    /// translucency run the App applies to the object's record and parts
    /// ([`Session::take_described`]).
    described: Vec<u32>,
    /// Item INVUI1: the last [`KnownObject::desc_rev`] stamp handed out.
    desc_revs: u64,
    /// The player's own `PlayerDescription`, once it arrives.
    player_description: Option<Box<PlayerDescription>>,
    /// [`Session::player_descriptions_received`]: blobs accepted, never reset.
    player_descriptions_received: u64,
    /// `eventCounter_` — monotonic from 1, shared across **all** GameAction types
    /// (`messages-outbound.md` §3.2); `ExitWorldDisconnect`'s `SetEventCounter(0)`
    /// resets it (§3.22.5.1 step 10, item EW1).
    action_sequence: u32,
    /// The two-tree inventory model (`world/inventory.md`, C6.1), fed by every q10
    /// object message. It **reflects the server**: nothing here mutates it in
    /// anticipation of an action being accepted.
    inventory: InventoryModel,
    /// Item IM1 — §3.8 step 1's holding-location lookup, installed by the App once the
    /// DAT is open ([`Session::set_holding_policy`]); kept here so a reset's fresh tree
    /// gets it too.
    holding_policy: Option<ac_inventory::model::HoldingPolicy>,
    /// What the wire said about each created object's placement (container,
    /// wielder), straight off its last create/update descriptor — the audit's
    /// independent witness against the tree's filing (`inventory_audit`).
    wire_placement: BTreeMap<u32, (u32, u32)>,
    /// `messages-outbound.md` §3.8.10's send gate — the `prevRequest` /
    /// `prevRequestObjectID` pair, as one slot because `prevRequest` is a single
    /// static enum that must be `IR_NONE` before any of the ten gated senders may
    /// fire. `None` is `IR_NONE`. There is **no timeout**: it is cleared only by the
    /// server's answer for that object id. **Item FX6 (GM1)**: a shop event arms THIS slot
    /// too (§3.15.6, `IR_SHOP_EVENT` on the vendor) — every reader of `prevRequestObjectID`
    /// reads the one pair.
    pending_item_request: Option<PendingItemRequest>,
    /// `ClientUISystem::groundObject` (`+0x18`) — the ground container the UI has open,
    /// 0 when none (`ui/chat.md` §3.8.1 side call 1; written by `SetGroundObject`, item
    /// LT1). Read by `0x0196`'s gate rule (`messages-inbound.md` §3.8.4).
    ground_object: u32,
    /// `ClientUISystem::requestedGroundObject` (`+0x1C`) — `SetGroundObject`'s step (f)
    /// writes it with `groundObject`; `OnViewContents` opens the window only for it (item
    /// LT2).
    requested_ground_object: u32,
    /// The combat state machine (`messages-{out,in}bound.md` §3.9, C7.1/C7.2), fed by
    /// every q9 combat event. It owns §3.9.7's attack gate **and** the
    /// `attackInProgress` flag `send_item_action` has to consult.
    combat: CombatModel,
    /// The M5 quality store (`types/updates.md` §3.5): id -> object, plus which id
    /// "private" means. Fed by the 46 update/remove messages and by an appraisal;
    /// seeded for the player from its own `PlayerDescription`. Nothing gameplay-shaped
    /// reads it here -- it exists so a caller can ask what the *server* says a vital is.
    qualities: ObjectRegistry,
    /// The spellbook **quality** (`messages-inbound.md` §3.10.7, C8.3). Seeded from
    /// the login `0x0013`'s own `CSpellBook` and amended by `0x02C1`/`0x01A8`; it is
    /// where the store lives once the blob is parsed, not a second copy of it.
    spellbook: Spellbook,
    /// The live enchantment registry (§3.11, C8.3). Same shape: **replaced** by every
    /// `PlayerDescription` and amended by the eight events. Nothing here expires an
    /// entry — §3.11.7's law is that only a message removes one.
    enchantments: EnchantmentRegistry,
    /// The open-cast queue (§3.10.9). **A queue, not a gate**: §3.10.7 says a cast
    /// neither refuses nor defers a second one, so this is measured, never consulted.
    casts: CastModel,
    /// The M9 character sheet (`types/character.md`, C9.1): the six attributes, the
    /// three vitals and the skill table, **interpreted** out of the same M5 records
    /// [`Session::qualities`] holds. It is not a second copy of them — it is the one
    /// place the four `*Level` / `*AC` forms are resolved into the fields they write,
    /// which `ac-object` deliberately refuses to guess.
    ///
    /// Driven only while [`Session::experience_table`] is set: a rank is a function of
    /// spent XP and an `XP_TABLE` curve (§3.5), so a sheet without the table would have
    /// to invent one, and inventing one is exactly what this project fails by.
    sheet: CharacterSheet,
    /// The M9 reflect layer (C9.2/C9.3): §3.11.7's raise send gate and §3.12.2's title
    /// table. **It holds no wallet** — the XP totals are ordinary properties, read
    /// through [`Session::qualities`].
    advancement: Advancement,
    /// `0x0021` updates not yet delivered to the friends panel (`ui/panels.md` §6.30): the
    /// login's type-0 list reaches the session before the gameplay App exists, so the App
    /// drains this queue at its build and on every later `0x0021` — one source, in order.
    friends_updates: Vec<ac_proto::FriendsUpdate>,
    /// `XP_TABLE 0x0E000018`, handed in by the caller ([`Session::set_experience_table`]).
    /// `None` in every run that does not need the sheet, which is all of them before M9.
    xp_table: Option<ExperienceTable>,
    /// The sheet's three DAT tables ([`Session::set_vital_tables`]) — what the
    /// whole-record `0x02E7`/`0x02E8` setter's `InqAttribute2nd(id − 1, raw 0)` reads
    /// BEFORE the record is stored (`types/character.md` §3.3, A·R376).
    vital_tables: Option<ac_character::Tables>,
    /// Every enchantment key a §3.11.6.3 removal actually took out of the registry, and
    /// how many purges have run.
    ///
    /// **Diagnostic, not state** — the registry is the state. It is here because
    /// §3.11.7's law ("an enchantment leaves only because a message said so") is
    /// otherwise unobservable to a caller: an entry that is gone looks identical
    /// whether a message took it or the client dropped it, and a caller can only tell
    /// the two apart if it saw *every* event, which no caller that also runs a
    /// request/response loop of its own does.
    enchantment_removals: std::collections::BTreeSet<u32>,
    enchantment_purges: u32,
    /// The M10 chat state (`messages-inbound.md` §3.13, C10.1): the server's squelch
    /// database, its Turbine room ids and the two tell names. **It holds nothing the
    /// server owns** — see `ac_social::chat`.
    chat: ChatModel,
    /// `chatclient.dll`'s request side (`ui/chat.md` §3.12 step 1): the context counter
    /// and the pending requests. Retail builds the provider once ("if no provider
    /// exists yet") and never on a relogin, so this is NOT reset with the chat model.
    turbine: ac_social::TurbineClient,
    /// `Random::RollDice(1, 10)` for `ui/chat.md` §3.2.1's gibberish sentence — the
    /// canonical `RollDice` (`chargen::CrtRandom`), seeded once from the clock.
    chat_dice: crate::chargen::CrtRandom,
    /// The M10 fellowship roster (§3.14, C10.2). Edited by six of the seven inbound
    /// messages; it reflects the server and is never mutated on send.
    fellowship: FellowshipModel,
    /// The M10 monarchy tree (§3.15, C10.3). **Replaced wholesale** by every `0x0020`
    /// — this band has no incremental edit at all.
    allegiance: AllegianceModel,
    /// The M11 shop state (`messages-inbound.md` §3.16.4, C11.1). Reflects the
    /// server; the only entry point that changes it is a decoded `0x0062`.
    vendor: VendorModel,
    /// `CObjectMaint::QueueBlobForObject` — each object's ONE `netblob_list`
    /// (`world/objects.md` §3.8.1, A·R412; `net/messages-inbound.md` §3.7.1): every blob
    /// queued for a gid, whole and in arrival order, by every queuer — the position /
    /// movement carriers (UQ1), the §3.10.5 effects (SF1), and, since **item UQ2**, every
    /// message the tree answers `Queued` (`0xF747`, `0xF749`, `0xF74A`, `0xF74B`, `0xF625`,
    /// `0xF74E`, a create under an unknown parent) under the key it names. Replayed at the
    /// create through the dispatcher; released unplayed with the stub or the object.
    stub_queue: std::collections::HashMap<u32, Vec<Vec<u8>>>,
    /// **Item LF3** — each object's `TSRecv` (`ui/frontend.md` §3.6.5.3 item 3a, A·R425): the
    /// queue-9 `0xF7B0` ordering counter and its held run, the stub's (parked) and the held
    /// weenie's (live) alike. Made fresh per object; gone with the object and at every world
    /// entry (`SmartBox::Reset` → `DestroyObjects`).
    ts_recv: std::collections::HashMap<u32, TsRecv>,
    /// The M11 secure-trade window (§3.16/§3.17, C11.2). Created with the player id
    /// (every who-branch compares against it), so `None` until PlayerCreate.
    trade_window: Option<TradeWindow>,
    /// The M11 confirmation + housing model (§3.17/§3.18, C11.3).
    interactions: Interactions,
    /// Item HB1: bumped whenever a held object's barrier fields change (a create, a
    /// teardown, `0x0248`, InstanceID 32, DataID 44) — the App rebuilds the collision
    /// surface's house table ([`Session::house_access_map`]) on a change, never per tick.
    house_rev: u64,
    /// **Item PD1** — the objects whose state word changed, queued at arrival
    /// ([`Session::take_state_events`]).
    state_events: Vec<u32>,
    /// Item HB1: one line per `0x0248` handled (`physics/collision.md` §3.16.5's four
    /// verdicts) and per accepted barrier property, for the App's log.
    house_notes: Vec<String>,
    /// `Timer::get_real_time()`, for the one decision that needs a clock: §3.14.7
    /// rule 3's 900-second departure door. `f64::MIN` leaves the door **open**, which
    /// is the reading a corpus replay must take (`ac_social::FellowshipModel::apply`);
    /// a live run sets it from its own monotonic clock through [`Session::set_clock`].
    clock: f64,
    /// `Timer::cur_time` for the enchantment rebase ([`Session::set_cur_time`]).
    cur_time: f64,
    /// Emit an [`Event::Wire`] for every reassembled blob. Off by default.
    pub trace: bool,
    /// **Item CRPH1** — with `trace`, also emit [`Event::Ordering`] for the q9 gate's parks and
    /// stale drops and around every parked blob's later delivery (q9 and the q10 stub list).
    /// Off by default; only `xtask corpus-replay` sets it.
    pub trace_ordering: bool,
    /// Suppress the Session's console lines (`net:`, ordering, create notes). Off by default;
    /// `xtask corpus-replay` sets it (item CRP1).
    pub quiet: bool,
    /// Print every inbound `0xF7DE` message's raw bytes (acre's `--trace-chat`;
    /// item CH13's measurement of the frame against `messages-inbound.md` §3.13.12).
    pub trace_turbine: bool,
    /// §3.8.4 point 1: `Use`/`UseWithTarget` reach the gate through
    /// `ItemHolder::UseObject`, which **checks** `prevRequest` but never writes it —
    /// it increments this UI busy counter instead, and `0x01C7 UseDone` decrements it.
    /// So a `Use` never blocks a later item action and no item answer clears it.
    use_busy: u32,
    /// `dat/spell.md` §3.9's school focus WCIDs by `_school` − 1, set by
    /// [`Session::set_spell_formula_context`] (0 = none known).
    focus_wcids: [u32; 5],
    /// `compute_hash(account name)` for `InqCustomizedSpellFormula` (§3.9).
    account_hash: u32,
    /// The `result` of the last `0x01C7`; `0` is success (§3.8.7).
    last_use_result: Option<u32>,
}

/// One outstanding inventory request (`messages-outbound.md` §3.8.10).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingItemRequest {
    /// The action that is waiting for its answer; `None` for a shop event (`IR_SHOP_EVENT`,
    /// §3.15.6 — item FX6: the one slot, whatever armed it).
    pub action: Option<ItemAction>,
    /// `prevRequestObjectID` — the object whose answer clears the gate.
    pub object: ObjectId,
    /// How many GameActions had been sent when it went out; a cheap ordering stamp
    /// for the run log (retail's `prevRequestTime` is a clock this client has no use
    /// for — nothing expires the gate).
    pub at_sequence: u32,
    /// `messages-inbound.md` §3.8.4 point 2: `UIAttemptPutInContainer` arms
    /// `IR_PICK_UP` when the item is in the 3D view and `IR_PUT_IN_CONTAINER`
    /// otherwise (and `UIAttemptPutIn3D` arms `IR_MOVE` from the ground, `IR_DROP`
    /// from a container). The value only selects the failure sentence — routing is by
    /// object id — but `0x0196 ViewContents` refuses to clear an `IR_PICK_UP` on the
    /// container it names, so the branch has to be mirrored.
    pub ground_pickup: bool,
    /// `prevRequest` — the `InventoryRequest` this sender armed (§3.8.4 point 2), which
    /// selects `ServerSaysAttemptFailed`'s head (§3.8.6, item CT3); 0 = `IR_NONE`.
    pub request: u32,
}

impl PendingItemRequest {
    /// The armed sender's name, for a refusal line or a run log.
    pub fn action_name(&self) -> &'static str {
        self.action.as_ref().map_or("ShopEvent", |a| a.name())
    }
}

impl Session {
    /// A fresh session with no connections yet.
    pub fn new() -> Session {
        Session {
            receivers: (0..RECEIVER_SLOTS).map(|_| ConnState::new()).collect(),
            live_slots: Vec::new(),
            have_naks: Default::default(),
            frame_queues: false,
            ui_queue: Default::default(),
            logon_queue: Default::default(),
            object_queue: Default::default(),
            login_server: unspecified_addr(),
            referral_queue: Vec::new(),
            log_off_sent: std::sync::atomic::AtomicBool::new(false),
            log_off_out: Vec::new(),
            net_events: Vec::new(),
            logon_rec_id: 0,
            curr_rec_id: 0,
            net_cur_time: 0.0,
            net_local_time: 0.0,
            last_did_use_time: 0.0,
            speedhack_stamp: 0.0,
            reassembler: Reassembler::new(),
            blob_ids: BlobIdAllocator::new(),
            character_set: None,
            world_name: None,
            ddd_response: Some(default_ddd_response()),
            ddd: DddPhase::Idle,
            ddd_region: 0,
            ddd_early_saves: 0,
            ddd_early_saved: Vec::new(),
            ddd_missing_iters: Vec::new(),
            ddd_records: Vec::new(),
            ddd_pending: std::collections::BTreeMap::new(),
            ddd_writer: None,
            ddd_queue: None,
            ui_queue_held: None,
            enter: EnterPhase::Idle,
            deleting: None,
            restoring: None,
            player_id: None,
            chat: ChatModel::default(),
            turbine: ac_social::TurbineClient::new(),
            chat_dice: crate::chargen::CrtRandom::from_clock(),
            fellowship: FellowshipModel::default(),
            allegiance: AllegianceModel::default(),
            vendor: VendorModel::new(),
            stub_queue: std::collections::HashMap::new(),
            ts_recv: std::collections::HashMap::new(),
            trade_window: None,
            interactions: Interactions::new(),
            house_rev: 0,
            state_events: Vec::new(),
            house_notes: Vec::new(),
            clock: f64::MIN,
            cur_time: 0.0,
            player_position: None,
            player_created: false,
            listener: None,
            arrival_pending: false,
            position_update_complete: false,
            teleport_pending: false,
            send_login_complete_pending: false,
            all_contained_objects_received: false,
            player_initialized: false,
            log_on_request_time: 0.0,
            initial_login_complete: false,
            execute_logoffs: 0,
            player_timestamps: [0; 9],
            objects: crate::directory::Directory::new(),
            described: Vec::new(),
            desc_revs: 0,
            player_description: None,
            player_descriptions_received: 0,
            combat: CombatModel::new(None),
            qualities: ObjectRegistry::new(0),
            action_sequence: 0,
            inventory: InventoryModel::new(0),
            holding_policy: None,
            wire_placement: BTreeMap::new(),
            pending_item_request: None,
            ground_object: 0,
            requested_ground_object: 0,
            spellbook: Spellbook::new(),
            enchantments: EnchantmentRegistry::new(),
            casts: CastModel::new(),
            enchantment_removals: std::collections::BTreeSet::new(),
            enchantment_purges: 0,
            sheet: CharacterSheet::new(),
            advancement: Advancement::new(),
            friends_updates: Vec::new(),
            xp_table: None,
            vital_tables: None,
            trace: false,
            trace_ordering: false,
            quiet: false,
            trace_turbine: false,
            use_busy: 0,
            focus_wcids: [0; 5],
            account_hash: 0,
            last_use_result: None,
        }
    }

    /// The DDD declaration (defaults to [`default_ddd_response`], the captured content, for a
    /// session no install backs). A logging-in client sets it from its own DATs —
    /// [`ddd_response_from_install`] (item NW1); `None` sends no `0xF7E6`.
    pub fn set_ddd_response(&mut self, r: Option<DddInterrogationResponse>) {
        self.ddd_response = r;
    }

    /// **Item DDD1 (ADR 0014)** — give this session the DAT writer that patches retail's
    /// DATs (`ui/frontend.md` §3.6.5.1b). acre sets it from its install; a session with
    /// none decodes a `0xF7E2` and drops the data, as before (the headless / harness paths).
    pub fn set_ddd_writer(&mut self, w: crate::ddd_write::DddWriter) {
        self.ddd_writer = Some(w);
    }

    /// **Items NW1 / NW2** — the events the connection layer raised (the referral cap's
    /// `Net_WorldConnectionError`, a removed slot), oldest first.
    pub fn take_net_events(&mut self) -> Vec<Event> {
        std::mem::take(&mut self.net_events)
    }

    /// Begin the login handshake: build the LoginRequest for `server` and return it to
    /// send. `auth_blob` is the serialized `NetAuthenticator` (see [`auth`]).
    pub fn start(&mut self, server: SocketAddr, auth_blob: &[u8]) -> Step {
        self.receivers
            .iter_mut()
            .for_each(|c| *c = ConnState::new());
        self.live_slots.clear();
        self.have_naks.clear();
        self.login_server = server;
        self.referral_queue.clear();
        self.log_off_sent
            .store(false, std::sync::atomic::Ordering::Relaxed);
        self.logon_rec_id = 0;
        self.curr_rec_id = 0;
        let dg = session::build_login_request(CLIENT_VERSION, auth_blob, 0, 0);
        let mut step = Step::default();
        step.push_send(server, dg, "LoginRequest");
        step
    }

    /// The decoded character list, once character select is reached.
    pub fn character_set(&self) -> Option<&CharacterSet> {
        self.character_set.as_ref()
    }

    /// True once the CharacterSet has been decoded — the C2.4 goal.
    pub fn reached_character_select(&self) -> bool {
        self.character_set.is_some()
    }

    /// The world name (`ui/frontend.md` §5.4) — `Client::GetInstance()`'s
    /// accessor, which is what the selection screen's Text `0x1000039B` is set
    /// from. `None` until a `0xF7E1` has arrived.
    pub fn world_name(&self) -> Option<&str> {
        self.world_name.as_deref()
    }

    /// `ui/frontend.md` §5.5: `CPlayerSystem::Handle_Login__CharacterSet` sets
    /// `m_accountHasThroneofDestiny` **unconditionally true** — it does not read
    /// the set's own word. True once a character set has arrived.
    pub fn account_has_throne_of_destiny(&self) -> bool {
        self.character_set.is_some() && charselect::ACCOUNT_HAS_THRONE_OF_DESTINY
    }

    /// Whether a connection other than the logon one is established (a referred
    /// server's ConnectRequest filled its slot).
    pub fn has_world_connection(&self) -> bool {
        self.receivers
            .iter()
            .any(|c| c.established() && c.rec_id != self.logon_rec_id)
    }

    /// `receivers_[logonRecID_]` while established — `Proto_UI::SendToLogon`'s connection.
    fn logon_conn(&self) -> Option<&ConnState> {
        Some(&self.receivers[self.logon_rec_id as usize]).filter(|c| c.established())
    }

    /// True once the player object exists server-side **and** has a position — the
    /// WE·C2 goal: the character is standing in the world.
    pub fn in_world(&self) -> bool {
        self.player_created && self.player_position.is_some()
    }

    /// Item CI1: how many `0xF653 ExecuteLogOff` answers this session has received.
    pub fn execute_logoffs(&self) -> u32 {
        self.execute_logoffs
    }

    /// **Item LF4** — the `0xF657` CharacterEnterWorld has gone out (`ui/frontend.md` §3.6.5.3
    /// item 5): `LogOnCharacter` sends it and raises `SendNotice_BeginEnterWorld` as its last
    /// call, so the gameplay UI is built in this frame — before the player's create.
    pub fn enter_world_sent(&self) -> bool {
        matches!(self.enter, EnterPhase::Sent { .. })
    }

    /// The character's current position, once known.
    pub fn player_position(&self) -> Option<objects::Position> {
        self.player_position
    }

    /// The gid the server admitted us as, once `PlayerCreate` has arrived.
    pub fn player_id(&self) -> Option<ObjectId> {
        self.player_id
    }

    /// The player's nine `PhysicsDesc` timestamps as of its own create
    /// (`messages-inbound.md` §3.7.4's wire order = the `PhysicsTimeStamp` enum).
    pub fn player_timestamps(&self) -> [u16; 9] {
        self.player_timestamps
    }

    /// The player's own qualities blob, once the server has sent it.
    pub fn player_description(&self) -> Option<&PlayerDescription> {
        self.player_description.as_deref()
    }

    /// How many `0x0013 PlayerDescription` blobs this session has accepted, over
    /// every login — never reset, so a relogin's blob is a new count. The
    /// `PlayerDescReceived` edge for a reader on any pump (`panels.md` §6.16).
    pub fn player_descriptions_received(&self) -> u64 {
        self.player_descriptions_received
    }

    /// The live `PlayerModule` for the client's own mirror writes
    /// (`messages-outbound.md` §3.20.1: a shortcut change is announced by
    /// `0x019C`/`0x019D` **and** mirrored locally, so the hotbar's digit badge
    /// follows immediately instead of waiting for the next login).
    pub fn player_description_mut(&mut self) -> Option<&mut PlayerDescription> {
        self.player_description.as_deref_mut()
    }

    /// `CPlayerModule::SaveToServer` (`messages-outbound.md` §3.20.2): pack the live
    /// `PlayerModule` and send it as `0x01A1 CharacterOptionsEvent` — the bulk save
    /// that persists window placements, the shortcut bar and the non-auto-save
    /// options across a relogin.
    ///
    /// The header on the way out is **not** the one the module arrived under
    /// (`PlayerModule::outbound_header`), and the caller is expected to have written
    /// whatever it owns — the placements — into the module first. Sends nothing when
    /// the description has not arrived.
    /// Answers `Err` rather than an empty [`Step`] when it refuses, and names
    /// which guard fired — see [`SaveRefused`].
    pub fn save_player_module(&mut self) -> Result<Step, SaveRefused> {
        // §3.7.4.6 item 4: **never before `0x00A1`.** The server is entitled to
        // discard a `0x01A1` that precedes `LoginComplete`, and vanilla ACE does —
        // *"sent GameAction 0x1A1 - SetCharacterOptions before FirstEnterWorldDone,
        // ignoring"*, which is the line the shard wrote on every acre login up to
        // this change and the whole reason window placements never persisted.
        // Refusing here rather than at each call site means no future caller can
        // reintroduce it.
        // This test comes FIRST, ahead of "has the description arrived", because
        // the prohibition is unconditional and because a guard that can only be
        // reached through another guard is a guard no test can see fail: the first
        // version of the unit test below passed with this check DELETED, since at
        // the character screen there is no description either way.
        if !self.initial_login_complete {
            return Err(SaveRefused::BeforeLoginComplete(
                self.contained_objects_wait(),
            ));
        }
        let Some(desc) = self.player_description.as_deref() else {
            return Err(SaveRefused::NoDescription);
        };
        let module = desc.module.pack_save();
        Ok(self.send_action(&ac_proto::outbound::ActionPayload::CharacterOptionsEvent { module }))
    }

    /// `ClientObjMaintSystem::GetWeenieObject(playerID)` non-null **and**
    /// `ACCWeenieObject::AllContainedObjectsExist()` on it (§3.7.4.3, A·R251):
    /// the player's live `_containersList` (recursed) and `_itemsList`, each id
    /// in the weenie table. No placement or count audit — **item LC1**: the
    /// audit that stood here compared the tree with the create messages'
    /// placements, and a ground pickup (`0x0022`, no create) left it unequal for
    /// the rest of the session, so every later arrival sent no `0x00A1`.
    pub fn all_contained_objects_exist(&self) -> bool {
        self.contained_objects_wait() == ContainedWait::Ready
    }

    /// The same question with its reason — the one source of truth for both.
    pub fn contained_objects_wait(&self) -> ContainedWait {
        let player = self.inventory.player();
        if player == 0 || !self.player_created || !self.inventory.is_created(player) {
            return ContainedWait::NoPlayer;
        }
        match self.inventory.first_missing_contained(player) {
            Some(id) => ContainedWait::Missing(id),
            None => ContainedWait::Ready,
        }
    }

    /// `CPlayerSystem::SendLoginCompleteNotification` (§3.7.4.3): send iff the
    /// player exists and the walk is TRUE — then clear `sendLoginCompletePending`
    /// and set `initialLoginComplete`; otherwise set the pending flag and send
    /// nothing.
    fn send_login_complete_notification(&mut self) -> Step {
        if !self.all_contained_objects_exist() {
            self.send_login_complete_pending = true;
            return Step::default();
        }
        self.send_login_complete_pending = false;
        self.initial_login_complete = true;
        // `ui/panels.md` §6.11.2.1: `SetDisplayInventory` → `RemakeCharacterInventory`.
        // [DERIVED — the notice is raised by this function; ours raises it with the send,
        // not on the pending branch (the retry re-enters here and raises it then).]
        self.inventory.remake_character_inventory();
        self.send_action(&ac_proto::outbound::ActionPayload::LoginComplete)
    }

    /// `CPlayerSystem::AttemptSendLoginCompleteNotification` (§3.7.4.3), the
    /// drain: nothing before the player's description; nothing unless the walk
    /// is TRUE; then `allContainedObjectsReceived = 1`, and a send ONLY if one
    /// is pending. It never initiates a send of its own.
    fn attempt_send_login_complete(&mut self, step: &mut Step) {
        if self.player_description.is_none() || !self.all_contained_objects_exist() {
            return;
        }
        self.all_contained_objects_received = true;
        if self.send_login_complete_pending {
            let sent = self.send_login_complete_notification();
            if !sent.send.is_empty() {
                step.send.extend(sent.send);
                step.events.push(Event::LoginCompleteRetried);
            }
        }
    }

    /// `CPlayerSystem::RecvNotice_ServerSaysMoveItem`'s login arm (§3.7.4.3): the
    /// item moved into a non-zero container, it exists, the player owns it, and
    /// the retry is still armed (`allContainedObjectsReceived == 0`).
    fn login_complete_move_notice(&mut self, item: u32, container: u32, step: &mut Step) {
        if self.all_contained_objects_received {
            return;
        }
        // Item LC2: the notice's OWN new container — a rebuild's removal notice
        // (new container 0) is skipped even though the create that follows it
        // re-files the item.
        if container == 0
            || !self.inventory.is_created(item)
            || !self.inventory.owned_by_player(item)
        {
            return;
        }
        self.attempt_send_login_complete(step);
    }

    /// Whether `0x00A1 LoginComplete` has been sent for this stay in the world —
    /// `CPlayerSystem+0x213`. `0x01A1` is refused until it is true.
    pub fn login_complete(&self) -> bool {
        self.initial_login_complete
    }

    /// `SmartBox::teleport_in_progress()` (`world/portalspace.md` §3.2) —
    /// **derived, not a flag**: `player != 0 && position_update_complete == 0`.
    ///
    /// It goes true the instant a player object exists whose position the client
    /// has not yet settled, and stays true for the whole landblock load. It is
    /// the ONE input `portalspace::PortalSpace`'s arrival arm compares against
    /// its own mirror, and it is what makes portal space last as long as the
    /// cell load does.
    pub fn teleport_in_progress(&self) -> bool {
        self.player_created && !self.position_update_complete
    }

    /// The arming block near the top of `SmartBox::UseTime`
    /// (`world/portalspace.md` §3.2), **including the `if
    /// (cell_manager->blocking_for_cells == false)` it sits under** — which the
    /// caller supplies, because this crate does not own the cell manager.
    ///
    /// ```text
    /// if !blocking_for_cells:
    ///     if player != 0 and waiting_for_teleport == 0
    ///                   and position_update_complete == 0:
    ///         position_update_complete = 1
    ///         has_been_teleported      = 1     # the arrival latch
    /// ```
    ///
    /// Answers whether it armed, so a caller can log the edge. Call it **once
    /// per frame, after the UI tick** — retail's frame order is
    /// `UIElementManager::UseTime` (which runs `gmSmartBoxUI::UseTime`) and only
    /// then `SmartBox::UseTime`, and §3.2 is explicit that reversing the two
    /// would mean a login never showed portal space at all: the UI tick has to
    /// see `teleport_in_progress()` still true for one frame before this can
    /// clear it.
    pub fn arm_arrival(&mut self, cells_ready: bool) -> bool {
        if !cells_ready
            || !self.player_created
            || self.teleport_pending
            || self.position_update_complete
        {
            return false;
        }
        self.position_update_complete = true;
        self.arrival_pending = true;
        true
    }

    /// Whether the once-per-arrival latch is currently armed — a read that does
    /// NOT consume it, for a log line or a gate. `teleport_occured()` itself is
    /// read-and-clear and lives inside [`Session::login_complete_tick`].
    pub fn arrival_armed(&self) -> bool {
        self.arrival_pending
    }

    /// `gmSmartBoxUI::UseTime`'s two `0x00A1` sites plus
    /// `AttemptSendLoginCompleteNotification`'s drain (§3.7.4.2/§3.7.4.3), reduced
    /// to the one tick this client has.
    ///
    /// Two ways in, exactly as retail has two:
    ///
    /// * the **arrival latch** ([`Session::arrival_pending`]) goes true once per
    ///   arrival — the entry, and each teleport's destination — and the first tick
    ///   that sees it consumes it and tries to send;
    /// * if that try found the object stream unfinished it leaves
    ///   `sendLoginCompletePending` set, and every later tick retries until the
    ///   last contained object has landed.
    ///
    /// The `TeleportAnimState` ladder that times it is `world/portalspace.md` (A·R87)
    /// and is built: `App::tick_portal_space` sends at the end of `TAS_WORLD_FADE_IN`
    /// (§9 step 7), and both `0x00A1` sites go through this tick (`play/world.rs`), so
    /// §3.7.4.3's ordering gate is the only thing that sends. (This used to record an
    /// early-`0x00A1` timing divergence from before portal space was drawn.)
    pub fn login_complete_tick(&mut self) -> Step {
        // Item LC1 (§3.7.4.3): ONE attempt per arrival, at the tick that consumes
        // the latch. A failed attempt leaves `sendLoginCompletePending` set, and
        // only `AttemptSendLoginCompleteNotification` drains it — never a
        // per-frame retry, in portal space or out of it.
        if !std::mem::take(&mut self.arrival_pending) {
            return Step::default();
        }
        self.send_login_complete_notification()
    }

    /// `gmSmartBoxUI::UseTime`'s `+0x62D` site — the end of `TAS_WORLD_FADE_IN`
    /// (`net/messages-outbound.md` §3.7.4.2; item ARRIVE2 (5) / the triage's D8).
    ///
    /// Unlike the `+0x672` TAS_OFF site ([`Session::login_complete_tick`]), this one
    /// is **not** gated on the arrival latch: retail sends `0x00A1` through the
    /// §3.7.4.3 walk at this edge on EVERY arrival, then consumes the latch. The old
    /// code routed both sites through the latch-gated tick, so a back-to-back teleport
    /// whose 2nd `0xF751` cleared the latch in states 4–6 dropped this arrival's send
    /// (the 2nd ladder then sent). Consuming the latch here keeps the `+0x672` site and
    /// the retry drain from double-firing for the arrival this edge just completed.
    pub fn login_complete_fade_end(&mut self) -> Step {
        self.arrival_pending = false;
        self.send_login_complete_notification()
    }

    /// `ClientUISystem::groundObject` — the open ground container, 0 when none.
    pub fn ground_object(&self) -> u32 {
        self.ground_object
    }

    /// `SetGroundObject`'s store (`ui/chat.md` §3.8.1 side call 1, step (f)):
    /// `groundObject` = `requestedGroundObject` = `id`.
    pub fn set_ground_object(&mut self, id: u32) {
        self.ground_object = id;
        self.requested_ground_object = id;
    }

    /// `ClientUISystem::requestedGroundObject` (`panels.md` §6.26.6 item 2).
    pub fn requested_ground_object(&self) -> u32 {
        self.requested_ground_object
    }

    /// What `ObjectCompatibleWithSpellTargetType` reads off `object` (`ui/panels.md`
    /// §6.4.2.1 rows 4–8), or `None` when no weenie of it is known (row 4). `IsPlayer`
    /// is read as `BF_PLAYER 0x8` (the client's standing reading, `panels::blips`); the
    /// stack size is the inventory's when it holds the object.
    pub fn spell_target_facts(&self, object: u32) -> Option<ac_magic::cast::TargetFacts> {
        const BF_PLAYER: u32 = 0x8;
        const BF_ATTACKABLE: u32 = 0x10;
        let o = self.objects.get(&object)?;
        let stack_size = self
            .inventory
            .get(object)
            .map(|n| n.weenie.stack_size)
            .or(o.stack_size.map(u32::from))
            .unwrap_or(1);
        Some(ac_magic::cast::TargetFacts {
            object_type: o.object_type,
            stack_size,
            is_player: self.inventory.bitfield(o.gid.0).unwrap_or(0) & BF_PLAYER != 0,
            attackable: self.inventory.bitfield(o.gid.0).unwrap_or(0) & BF_ATTACKABLE != 0,
            pet_owner: o.pet_owner.unwrap_or(0),
        })
    }

    /// Every object the entry stream has created so far.
    /// One directory entry by id (a keyed read, not a walk).
    pub fn object(&self, gid: u32) -> Option<&KnownObject> {
        self.objects.get(&gid)
    }

    pub fn objects(&self) -> impl Iterator<Item = &KnownObject> {
        self.objects.values()
    }

    /// **Item SW2** — the object's creation sequence (`collision.md` §3.15.6: newest first
    /// within a bucket); 0 for an id never created.
    pub fn create_seq(&self, gid: u32) -> u64 {
        self.objects.create_seq(gid)
    }

    /// Item OD2 — the gids whose `set_description` ran since the last call (a create,
    /// or an `0xF7DB`, which REBUILDS the object: `render/camera.md` §3.7.1 item 2
    /// (f)), for the App's translucency run ([`crate::particles::Appearance::describe`]).
    pub fn take_described(&mut self) -> Vec<u32> {
        std::mem::take(&mut self.described)
    }

    /// Item OD1 — the two words of `gid`'s `CPhysicsObj` a translucency write reads
    /// (`render/camera.md` §3.7.1 item 2): the ObjDesc floor (U72) and whether its
    /// state carries `CLOAKED_PS` (U73). An object the directory does not hold (a
    /// static's effects, an emitter) is the constructor's: floor 0.0, not cloaked.
    pub fn owner_terms(&self, gid: u32) -> particles::OwnerTerms {
        self.objects
            .get(&gid)
            .map_or_else(particles::OwnerTerms::default, |o| particles::OwnerTerms {
                translucency_original: o.translucency_original,
                cloaked: o.state & ac_inventory::enums::CLOAKED_PS != 0,
                // Item SCALE1: the object's `m_scale` — the create's `OBJSCALE`, or what a
                // `ScaleHook` last wrote through `set_object_scale`; `None` is the
                // constructor's 1.0.
                scale: o.scale.unwrap_or(1.0),
            })
    }

    /// The physics tick moved an object this client simulates (`collision.md`
    /// §3.2 — a gravity-bound body that is not standing): `CPhysicsObj::
    /// m_position` written back, exactly as retail's own step writes it, so the
    /// draw (`scene::dyn_snapshot`) and the pick follow the body. A received
    /// `0xF748` still overwrites it — the wire's ownership law is unchanged.
    /// `CObjectMaint::DeleteObject(gid)` (`world/objects.md` §3.8.1): the
    /// directory entry goes and the teardown event for the play layer's half
    /// is returned. Its two callers are §3.8.1's: the server's `ObjectDelete`
    /// and the maintenance sweep's due-object drain (`acre::objmaint`,
    /// item PH1) — one body, so the 25 s delete is the server's delete.
    /// **Item UQ1** — `CObjectMaint::QueueBlobForObject` outside the tree
    /// (`messages-inbound.md` §3.7.1, `world/objects.md` §3.8.1): the gid's null stub filed
    /// (or found) with its 25 s deadline re-armed, and `blob` appended to its list in arrival
    /// order. ONE body for every queuer (the position / movement carriers, the §3.10.5
    /// effects, and — item UQ2 — every message the tree answers `Queued`, under its key).
    fn queue_on_stub(&mut self, gid: u32, blob: Vec<u8>, step: &mut Step) {
        let opcode = blob_opcode(&blob);
        self.inventory.file_null_stub(gid);
        self.stub_queue.entry(gid).or_default().push(blob);
        step.events.push(Event::ObjectBlobQueued { gid, opcode });
    }

    /// **Item OM1** — `ACCObjectMaint::DeleteObject`, ONE body for both of its
    /// callers (`world/objects.md` §3.8.1: the server's `ObjectDelete` and the
    /// maintenance sweep's due-object drain): the object leaves the inventory tree
    /// (`InventoryModel::delete_object` — the weenie table), the directory, and —
    /// through [`Event::ObjectTornDown`] — every holder of its `CPhysicsObj`. So a
    /// later `0xF745` for the id is a FRESH create (§3.7.4.3 row 1). Before OM1 the
    /// sweep removed only the directory entry; the tree kept the node, so LC2's
    /// `create_route` saw an equal stamp and took the in-place arm on a record that
    /// no longer existed — the returning town was never re-created.
    ///
    /// **Item W1 (TP4)** — §3.8.1 (A·R381 [Q]) / §3.8 (A·R401): *"no property row,
    /// timestamp, placement or physics state survives an ObjectDelete into the
    /// re-created object"* — the qualities record and the wire placement go too, and
    /// an update between the delete and the next create finds no record and drops.
    pub fn delete_object(&mut self, gid: u32) -> Event {
        self.inventory.delete_object(gid);
        self.objects.remove(&gid);
        self.qualities.remove(gid);
        self.wire_placement.remove(&gid);
        // Item FX2 (§3.8.1, A·R412): `CPhysicsObj::Destroy` releases the object's
        // `netblob_list` unplayed.
        self.stub_queue.remove(&gid);
        // Item LF3: the weenie's `TSRecv` goes with it.
        self.ts_recv.remove(&gid);
        self.house_rev += 1;
        Event::ObjectTornDown { gid, weenie: true }
    }

    /// **Item PD1** — the objects whose `PhysicsState` word changed since the last call,
    /// oldest first: where `set_state`'s edges are applied (`render/lighting.md` §3.2.1(b)).
    pub fn take_state_events(&mut self) -> Vec<u32> {
        std::mem::take(&mut self.state_events)
    }

    /// Item PST1: whether `gid`'s word changed since the last [`Self::take_state_events`] —
    /// read (not drained) at each inbound step, so the player's body takes his word at its
    /// arrival.
    pub fn state_event_pending(&self, gid: u32) -> bool {
        self.state_events.contains(&gid)
    }

    /// Item HB1: the house-table revision — see [`Session::house_access_map`].
    pub fn house_rev(&self) -> u64 {
        self.house_rev
    }

    /// Item HB1: the barrier's log lines since the last call, oldest first.
    pub fn take_house_notes(&mut self) -> Vec<String> {
        std::mem::take(&mut self.house_notes)
    }

    /// **`CPhysicsObj::GetObject(restriction_obj)` for the collision surface** (item
    /// HB1, `physics/collision.md` §3.16.3 step 5): every held object's three barrier
    /// fields by IID — an object the client has NOT been sent is absent, and the
    /// barrier refuses every player for it. Rebuilt by the App when
    /// [`Session::house_rev`] moves.
    pub fn house_access_map(&self) -> std::collections::BTreeMap<u32, HouseAccess> {
        self.objects
            .values()
            .map(|o| {
                (
                    o.gid.0,
                    HouseAccess {
                        owner: o.house_owner_iid,
                        db: o.house_restrictions.as_ref().map(house_db_of),
                        pscript: o.pscript,
                    },
                )
            })
            .collect()
    }

    /// **`ClientHousingSystem::Handle_House__Recv_UpdateRestrictions(sequence, object,
    /// db)`** (`physics/collision.md` §3.16.5, `[B8]`, item HB1), for a `0x0248` that
    /// arrived bare (retail) or `0xF7B0`-wrapped (ACE, divergence #33):
    /// 1. `object == 0` or the player's own id → ignored;
    /// 2. no such weenie → dropped (nothing is kept for a later create);
    /// 3. the byte stamp `_house_ts` ([`HOUSE_STAMP_KEY`]) — equal is accepted;
    /// 4. `SetRestrictions(db)`.
    fn apply_update_restrictions(
        &mut self,
        sequence: u8,
        object: u32,
        db: &ac_proto::interactevents::RestrictionDb,
    ) -> RestrictionVerdict {
        let verdict = if object == 0 || Some(ObjectId(object)) == self.player_id {
            RestrictionVerdict::Ignored
        } else {
            match self.objects.get_mut(&object) {
                None => RestrictionVerdict::Dropped,
                Some(o) => {
                    if o.stamps.update(HOUSE_STAMP_KEY, sequence) {
                        o.house_restrictions = Some(db.clone());
                        RestrictionVerdict::Accepted
                    } else {
                        RestrictionVerdict::Rejected
                    }
                }
            }
        };
        if verdict == RestrictionVerdict::Accepted {
            self.house_rev += 1;
        }
        self.house_notes.push(format!(
            "restrictions {:#010x} seq {sequence}: {verdict:?} — db {}",
            object,
            restriction_db_summary(Some(db))
        ));
        verdict
    }

    pub fn set_object_position(&mut self, gid: u32, pos: objects::Position) {
        self.objects.set_position(gid, pos);
    }

    /// **Item SCALE1** — `CPhysicsObj::SetScaleInternal` / `SetScaleStatic`'s `m_scale` write
    /// (`physics/animation.md` §3.4.4 type 0; `physics/collision.md` A·R418) onto the
    /// directory's one scale field ([`crate::directory::Directory::set_scale`]). Returns
    /// whether the object is known.
    pub fn set_object_scale(&mut self, gid: u32, scale: f32) -> bool {
        self.objects.set_scale(gid, scale)
    }

    /// **Item FT2b** — the ids whose position the directory adopted since the last take
    /// ([`crate::directory::Directory::take_position_writes`]).
    pub fn take_position_writes(&mut self) -> Vec<u32> {
        self.objects.take_position_writes()
    }

    /// Item MO1 — the directory's revision and the inventory tree's: a change to
    /// either is a write the dynamics snapshot can read (`world/objects.md` §3.8.1).
    pub fn directory_revision(&self) -> (u64, u64) {
        (self.objects.revision(), self.inventory.revision())
    }

    /// Send one GameAction on the weenie queue (queue 3, `messages-outbound.md`
    /// §3.1), stamping it with the next `eventCounter_`.
    ///
    /// The counter lives here rather than in whatever produced the payload because
    /// §3.2 makes it **one** counter shared by every action type the client sends —
    /// movement, chat and the entry-completion action alike. Returns the datagrams to
    /// put on the wire; an empty step means the connection has no send channel yet.
    pub fn send_action(&mut self, payload: &ac_proto::outbound::ActionPayload) -> Step {
        let mut step = Step::default();
        self.action_sequence += 1;
        let action = GameAction {
            sequence: self.action_sequence,
            payload: payload.clone(),
        };
        let Ok(blob) = action.encode() else {
            return step; // an unencodable payload is a caller bug, not a wire event
        };
        // A·R82: name the four actions the log-off measurement has to tell apart in
        // a `--trace-wire` log. `what` is a `&'static str`, so this is a match rather
        // than a format — everything else stays the generic label it always was.
        let what = match payload.opcode() {
            ac_proto::outbound::opcode::LOGIN_COMPLETE => "GameAction LoginComplete(0x00A1)",
            ac_proto::outbound::opcode::CHARACTER_OPTIONS_EVENT => {
                "GameAction SetCharacterOptions(0x01A1)"
            }
            ac_proto::outbound::opcode::AUTONOMOUS_POSITION => "GameAction AutonomousPosition",
            ac_proto::outbound::opcode::MOVE_TO_STATE => "GameAction MoveToState",
            _ => "GameAction",
        };
        // Item OUTB1: `--debug-log` names every outbound movement / position / teleport /
        // `0x00A1` / talk message, one line each; a non-debug run prints nothing.
        if crate::present_log::enabled() && outbound_traced(payload.opcode()) {
            println!(
                "outbound: t={:.3} #{} {:#06x} {payload:?}",
                self.cur_time,
                self.action_sequence,
                payload.opcode()
            );
        }
        self.send_blob(QUEUE_WEENIE, &blob, what, &mut step);
        step
    }

    /// Send `0x00C8 IdentifyObject` for `object` — the assess request
    /// (`types/appraisal.md` §3.2). It is an ordinary GameAction and rides queue 3
    /// through [`Session::send_action`] verbatim; `object == 0` is §3.2.3's cancel
    /// and is legal. The answer arrives as [`Event::Appraisal`].
    pub fn assess(&mut self, object: ObjectId) -> Step {
        self.send_action(&appraisal::identify_object(object.0))
    }

    /// The last `eventCounter_`: GameActions sent since the last `ExitWorldDisconnect`.
    pub fn actions_sent(&self) -> u32 {
        self.action_sequence
    }

    /// The two-tree inventory model, as the server has described it so far.
    /// The weapon-slot writers' events since the last call (`ui/panels.md` §6.11.2.1).
    pub fn take_slot_events(&mut self) -> Vec<ac_inventory::SlotEvent> {
        self.inventory.take_slot_events()
    }

    pub fn inventory(&self) -> &InventoryModel {
        &self.inventory
    }

    /// **Item PU1** — `world/inventory.md` §3.3's `leave_world`: the tree took
    /// this object out of its cell and out of the visible set (`0xF74A
    /// PickupEvent`, whoever took it). A later create or `0xF748` puts it back
    /// (the tree sets `in_world` again). An object the tree never filed is
    /// NOT out: the create-driven directory is what places it.
    pub fn left_world(&self, gid: u32) -> bool {
        self.inventory.get(gid).is_some_and(|n| !n.in_world)
    }

    /// `ui/panels.md` §6.21.6: the object `ACCWeenieObject::DeclareValid`
    /// matched against the split latch, if any arrived since the last call. The
    /// caller hands it to its own `SetSelectedObject(id, force = 0)` — the
    /// section's 34th call site, and the only one on an inbound path.
    pub fn take_split_reselect(&mut self) -> Option<u32> {
        self.inventory.take_split_reselect()
    }

    /// **Item OL1** — `Proto_UI::SendFriendsCommand(command, name)` (`messages-outbound.md`
    /// §3.27, A·R383): the bare `0xF7CD` blob through `SendToControl` — queue 2, the same
    /// path as `0xF6EA ForceObjdesc`.
    pub fn send_friends_command(&mut self, command: u32, name: &str) -> Step {
        let mut step = Step::default();
        let data = ac_proto::objects::friends_command(command, &ac_proto::wire::PString::new(name));
        self.send_blob(QUEUE_CONTROL, &data, "FriendsCommand", &mut step);
        step
    }

    /// `CObjectMaint::UseTime` on the caller's clock (`world/inventory.md` §3.10 /
    /// `messages-outbound.md` §3.18): sweep the tree's stub table and send a
    /// `0xF6EA ForceObjdesc` for every stub due — the bare 8-byte blob on queue 2
    /// (`SendToControl`), no GameAction frame, no reply opcode. Call it once per
    /// tick; it also reaps the stubs nothing answered by 25 s.
    pub fn maintain(&mut self, now: f64) -> Step {
        let mut step = Step::default();
        for id in self.inventory.use_time(now) {
            let data = ac_proto::objects::force_objdesc(ObjectId(id));
            self.send_blob(QUEUE_CONTROL, &data, "ForceObjdesc", &mut step);
        }
        // Item FX2 (`world/objects.md` §3.8.1, A·R412): a stub the sweep reaped with no
        // create — `CPhysicsObj::Destroy` releases its `netblob_list`; nothing is played.
        let (inv, objects) = (&self.inventory, &self.objects);
        self.stub_queue
            .retain(|g, _| inv.has_stub(*g) || objects.contains_key(g));
        // Item LF3 (§3.6.5.3 item 3): a stub never created is destroyed with its queue unplayed.
        self.ts_recv
            .retain(|g, _| inv.has_stub(*g) || objects.contains_key(g));
        step
    }
    /// The login-inventory audit: every object whose create/update descriptor
    /// placed it in the player's possession (`wire`) against every object the
    /// tree files as ours (`filed`). The two agree on a healthy login; the
    /// difference is exactly what the old §3.10 deferral used to lose.
    ///
    /// **Not a census** (item CN1): `wire` walks descriptor container chains
    /// only and `filed` counts created nodes only, so an item filed by a bare
    /// `0x0022` id (no create read yet) is counted by NEITHER side. That is
    /// right for the probe's question (did every create that placed an object
    /// on us get filed?) and wrong as a count of what the player holds — for
    /// that, the pack-slot line (`pack slots:`) and the tree itself.
    pub fn inventory_audit(&self) -> InventoryAudit {
        let player = self.inventory.player();
        let ours_on_wire = |mut id: u32| -> bool {
            for _ in 0..16 {
                let Some(&(container, wielder)) = self.wire_placement.get(&id) else {
                    return false;
                };
                if player != 0 && wielder == player {
                    return true;
                }
                match container {
                    0 => return false,
                    c if c == player => return true,
                    c => id = c,
                }
            }
            false
        };
        let wire = if player == 0 {
            0
        } else {
            self.wire_placement
                .keys()
                .filter(|id| ours_on_wire(**id))
                .count()
        };
        InventoryAudit {
            wire,
            filed: crate::items::holdings(&self.inventory, player).len(),
            filed_ahead: self.inventory.filed_ahead(),
            stubs_live: self.inventory.stubs_live(),
            force_requests: self.inventory.force_requests(),
            stubs_reaped: self.inventory.stubs_reaped(),
        }
    }

    /// The outstanding inventory request, if the §3.8.10 gate is closed.
    pub fn pending_item_request(&self) -> Option<&PendingItemRequest> {
        self.pending_item_request.as_ref()
    }

    /// Send one `CM_Inventory` action (`messages-outbound.md` §3.8) through §3.8.10's
    /// **send gate**.
    ///
    /// The gate is a hard serialiser, not a throttle: `prevRequest` must be `IR_NONE`,
    /// and it is cleared only by the server's answer *for that same object id* — there
    /// is no timeout. So this refuses rather than queues, and a caller that ignores
    /// the refusal is pipelining, which retail does not do.
    ///
    /// `NoLongerViewingContents` is §3.8.8's exception and bypasses the gate entirely.
    /// The 0.2 s minimum between uses that `ItemHolder::UseObject` adds on top for the
    /// two `Use` senders is kept by the use path — `place::use_object` on
    /// `App::use_clock` (`m_timeLastUsed`, item USE2); this layer has no clock.
    /// `ACCWeenieObject::IsPlayerReadyToMakeInventoryRequest` — §3.8.10's gate alone, for
    /// the one caller that asks without sending: the paperdoll's drag-over
    /// (`world/inventory.md` §3.14.5d step 1). [`Session::send_item_action`] runs it too.
    pub fn inventory_request_gate(&self) -> Result<(), ItemGateError> {
        // §3.15.6: a shop event arms the same slot (`IR_SHOP_EVENT` on the vendor), so until
        // its `0x0062` lands the next *item* action is refused too.
        if let Some(p) = &self.pending_item_request {
            return Err(ItemGateError::RequestOutstanding {
                object: p.object,
                action: p.action_name(),
            });
        }
        // `messages-inbound.md` §3.9.4: `IsPlayerReadyToMakeInventoryRequest` has
        // **two** refusal conditions, and the second is a combat one. The flag has
        // exactly three references in the whole image — `0x01B8` stores 1,
        // `0x01A7` stores 0, and this reads it — so a client that ignores
        // `AttackDone` stops being able to pick anything up.
        if !self.combat.may_send_inventory_action() {
            return Err(ItemGateError::AttackInProgress);
        }
        Ok(())
    }

    pub fn send_item_action(&mut self, action: &ItemAction) -> Result<Step, ItemGateError> {
        // Two senders never reach the gate at all. §3.8.8 names
        // `NoLongerViewingContents`, sent unconditionally by `ClientUISystem`; and
        // `messages-inbound.md` §3.8.4 point 1 accounts for the other — outbound
        // §3.8.10 says *ten of the twelve* sit behind
        // `IsPlayerReadyToMakeInventoryRequest`, and salvage is sent by
        // `gmSalvageUI::Salvage`, which is not one of the `UIAttempt*` methods. §3.8.2
        // states the consequence on the wire: `0x027D` is **never** answered by a
        // `0x00A0`, because it is ungated.
        let checks_gate = !matches!(
            action,
            ItemAction::NoLongerViewingContents { .. } | ItemAction::CreateTinkeringTool { .. }
        );
        // `messages-inbound.md` §3.8.4 point 1: **ten senders check the gate; only
        // eight arm it.** The two `Use` forms go through `ItemHolder::UseObject`,
        // which asks `IsPlayerReadyToMakeInventoryRequest` but never writes
        // `prevRequest` — it moves a UI busy counter instead. So a `Use` never blocks
        // a later item action, and no item answer clears it.
        let mut arms = checks_gate
            && !matches!(
                action,
                ItemAction::Use { .. } | ItemAction::UseWithTarget { .. }
            );
        // §3.8.4 point 2 (A·R409, item CT4): two senders record NOTHING. (a) `0x019B
        // StackableSplitToWield` — `UIAttemptWield`'s split branch returns straight after the
        // event; the `IR_WIELD` store is the plain-wield branch's alone — so the gate stays
        // open and `prevRequestObjectID` stays 0. (b) `0x0019` / `0x001B` with the item's
        // `PositionState` outside 0..2 (`BEING_REMOVED`): the branch after the send reaches
        // the plain `ret`.
        let being_removed = |item: ObjectId| {
            self.inventory
                .get(item.0)
                .is_some_and(|n| n.position_state() == ac_inventory::PositionState::BeingRemoved)
        };
        match action {
            ItemAction::StackableSplitToWield { .. } => arms = false,
            ItemAction::PutItemInContainer { item, .. } | ItemAction::DropItem { item }
                if being_removed(*item) =>
            {
                arms = false
            }
            _ => {}
        }
        if checks_gate {
            self.inventory_request_gate()?;
        }
        // §3.8.4 point 2: which `InventoryRequest` a sender arms depends on where the
        // item *is*, and the tree is what knows that.
        let in_3d = |item: ObjectId| {
            self.inventory
                .get(item.0)
                .is_some_and(|n| n.position_state() == ac_inventory::PositionState::In3dView)
        };
        let ground_pickup = match action {
            ItemAction::PutItemInContainer { item, .. } => in_3d(*item),
            _ => false,
        };
        // §3.8.4 point 2: `UIAttemptPutInContainer` arms `IR_PICK_UP` (4) for an item in the
        // 3-D view and `IR_PUT_IN_CONTAINER` (5) otherwise; `UIAttemptPutIn3D` arms `IR_MOVE`
        // (3) from the ground and `IR_DROP` (6) from a container. The constant stores, by the
        // sends §3.8.6's census pairs them with: `0x0054` → `IR_MERGE` (1), `0x001A` →
        // `IR_WIELD` (7), `0x00CD` → `IR_GIVE` (9); `IR_SPLIT` (2) is stored "twice" — the
        // two split senders `panels.md` §6.21.6 names (to a container, to the 3-D view).
        // `0x019B` records nothing (above, A·R409), so it never reaches this value.
        let request = match action {
            ItemAction::StackableMerge { .. } => 1,
            ItemAction::StackableSplitToContainer { .. }
            | ItemAction::StackableSplitTo3D { .. } => 2,
            ItemAction::DropItem { item } => {
                if in_3d(*item) {
                    3
                } else {
                    6
                }
            }
            ItemAction::PutItemInContainer { .. } => {
                if ground_pickup {
                    4
                } else {
                    5
                }
            }
            ItemAction::GetAndWieldItem { .. } => 7,
            ItemAction::GiveObjectRequest { .. } => 9,
            _ => 0,
        };
        let step = self.send_action(&ac_proto::outbound::ActionPayload::Item(action.clone()));
        if step.send.is_empty() {
            return Err(ItemGateError::NoSendChannel);
        }
        if arms {
            self.pending_item_request = Some(PendingItemRequest {
                action: Some(action.clone()),
                object: action.acted_on(),
                at_sequence: self.action_sequence,
                ground_pickup,
                request,
            });
            // `ui/panels.md` §6.21.6: the two split senders arm one more thing
            // beside `prevRequest`, in the same branch — the split latch, whose
            // whole job is to move the selection onto the pile the server is
            // about to create. A normal drop needs no such machinery (the
            // object keeps its identity and the selection follows for free); a
            // split is different in kind, because the pile that lands has an id
            // the client has never seen.
            //
            // The latch stores the SOURCE stack's `_wcid` and the amount split
            // OFF. `StackableSplitToWield` is deliberately absent: its sender
            // arms none of the three words, so a stack split straight onto a
            // wield slot re-selects nothing.
            match action {
                ItemAction::StackableSplitToContainer { stack, amount, .. }
                | ItemAction::StackableSplitTo3D { stack, amount } => {
                    if let Some(wcid) = self.objects.get(&stack.0).map(|o| o.wcid) {
                        self.inventory.arm_split(wcid, (*amount).max(0) as u32);
                    }
                }
                _ => {}
            }
        } else if checks_gate {
            // The two use sends: `ClientUISystem::IncrementBusyCount` right after the
            // `0x0036` / `0x0035` (`world/inventory.md` §3.15.3 steps 6 / 7, A·R483);
            // `0x01C7 UseDone` is the decrement (`messages-inbound.md` §3.8.4 point 1).
            self.use_busy += 1;
            self.last_use_result = None;
        }
        Ok(step)
    }

    /// How many `Use`/`UseWithTarget` sends are still waiting for their `0x01C7`
    /// (§3.8.4 point 1).
    pub fn use_busy(&self) -> u32 {
        self.use_busy
    }

    /// Item EXT33: a host's reset of the busy count (RynthCore's ForceResetBusyCount, its stuck
    /// count watchdog): to 0 at once; returns how many units it dropped.
    pub fn reset_busy_count(&mut self) -> u32 {
        std::mem::take(&mut self.use_busy)
    }

    /// `ClientUISystem::IncrementBusyCount` @0x164870 — the ONE UI busy counter
    /// the use, vendor and examine paths all move ([`Session::use_busy`] is it).
    /// The examine path raises it only when no appraisal was outstanding
    /// (`ui/panels.md` §6.25.5 step 1).
    pub fn increment_busy_count(&mut self) {
        self.use_busy += 1;
    }

    /// `ClientUISystem::DecrementBusyCount` @0x164890 — the examine path drops it
    /// when the `0x00C9` answering the awaited id arrives (`types/appraisal.md`
    /// §3.11); saturating, as `0x01C7`'s drop is.
    pub fn decrement_busy_count(&mut self) {
        self.use_busy = self.use_busy.saturating_sub(1);
    }

    /// The `result` of the most recent `0x01C7 UseDone`; `0` is success (§3.8.7).
    pub fn last_use_result(&self) -> Option<u32> {
        self.last_use_result
    }

    /// The M11 shop state (§3.16.4).
    pub fn vendor_model(&self) -> &VendorModel {
        &self.vendor
    }

    /// The shop state's two local writers: `ClientUISystem::AttemptSellToVendor`'s latch
    /// (`ui/panels.md` §6.6.2 item 1, item VW1).
    pub fn vendor_model_mut(&mut self) -> &mut VendorModel {
        &mut self.vendor
    }

    /// The vendor window's hide arm, steps 3–4 (`ui/panels.md` §6.6.3 item 4, item VW1):
    /// `ResetShopState(false)` — every stock object whose container is the vendor
    /// released through the object-maintenance delete, the profile and stock list freed —
    /// then `ClientUISystem::CloseVendor(false)`: `vendorID` = 0. Nothing is sent
    /// (`net/messages-outbound.md` §3.15.5). Returns the teardown events.
    pub fn close_vendor(&mut self) -> Vec<Event> {
        let released: Vec<u32> = self
            .vendor
            .close()
            .into_iter()
            .filter(|&g| !self.inventory.owned_by_player(g))
            .collect();
        released
            .into_iter()
            .map(|g| self.delete_object(g))
            .collect()
    }

    /// The stock-cell law's rewrite (`ui/panels.md` §6.6.4 item 3): a changed display
    /// stack rewrites the materialised stock object's `_stackSize` and `_value`.
    pub fn rewrite_stock_stack(&mut self, iid: u32, stack: u16, value: u32) {
        if let Some(o) = self.objects.get_mut(&iid) {
            o.stack_size = Some(stack);
            o.value = Some(value);
        }
    }

    /// The vendor a sent shop event named, while its `0x0062` is still owed
    /// (§3.15.6's armed gate).
    pub fn pending_shop_event(&self) -> Option<u32> {
        self.pending_item_request
            .as_ref()
            .filter(|p| p.request == vendor_layer::vocab::IR_SHOP_EVENT)
            .map(|p| p.object.0)
    }

    /// Send one `CM_Vendor` shop event (`messages-outbound.md` §3.15).
    ///
    /// §3.15.6: the four vendor gestures **never check** §3.8.10's gate — a shop
    /// event goes out even while an item move is outstanding — and each one then
    /// arms the slot (`RecordRequest(vendor, IR_SHOP_EVENT)`, overwriting whatever
    /// was there, retail's one-pair slot) and increments the UI busy counter.
    pub fn send_vendor_action(&mut self, action: &VendorAction) -> Result<Step, ItemGateError> {
        let vendor = match action {
            VendorAction::Buy { vendor, .. } | VendorAction::Sell { vendor, .. } => vendor.0,
        };
        let step = self.send_action(&ac_proto::outbound::ActionPayload::Vendor(action.clone()));
        if step.send.is_empty() {
            return Err(ItemGateError::NoSendChannel);
        }
        // Item FX6 (GM1): `RecordRequest(vendor, IR_SHOP_EVENT)` writes the ONE pair.
        self.pending_item_request = Some(PendingItemRequest {
            action: None,
            object: ObjectId(vendor),
            at_sequence: self.action_sequence,
            ground_pickup: false,
            request: vendor_layer::vocab::IR_SHOP_EVENT,
        });
        self.use_busy += 1;
        Ok(step)
    }

    /// The M11 trade window; `None` until the player id is known.
    pub fn trade_window(&self) -> Option<&TradeWindow> {
        self.trade_window.as_ref()
    }

    /// Mutable access for the two gestures with a local write — `accept_gesture`
    /// arms `_accepted` before the send and `decline` clears it (§3.16.5/§3.16.7).
    /// The returned [`TradeAction`] goes out through [`Session::send_trade_action`].
    pub fn trade_window_mut(&mut self) -> Option<&mut TradeWindow> {
        self.trade_window.as_mut()
    }

    /// Send one `CM_Trade` sender (§3.16) — an ordinary GameAction on queue 3; the
    /// band has no send gate.
    pub fn send_trade_action(&mut self, action: &TradeAction) -> Step {
        self.send_action(&ac_proto::outbound::ActionPayload::Trade(action.clone()))
    }

    /// The M11 confirmation + housing model (§3.18).
    pub fn interactions(&self) -> &Interactions {
        &self.interactions
    }

    /// Send one of §3.17's world-interaction senders — no gate, no local state
    /// (§3.17.8).
    pub fn send_interact_action(&mut self, action: &InteractAction) -> Step {
        self.send_action(&ac_proto::outbound::ActionPayload::Interact(action.clone()))
    }

    /// Answer a held confirmation (§3.17.7): only a question the server actually
    /// asked can be answered — `None` means no such `(kind, context)` is pending
    /// and nothing was sent.
    pub fn answer_confirmation(&mut self, kind: i32, context: u32, accepted: bool) -> Option<Step> {
        let action = self
            .interactions
            .confirmations
            .answer(kind, context, accepted)?;
        Some(self.send_action(&ac_proto::outbound::ActionPayload::Interact(action)))
    }

    /// One `0x0062 VendorInfo` (§3.16.4): apply it to the shop model, then run
    /// §3.15.6's two-part gate clear — the pending kind must be `IR_SHOP_EVENT`
    /// **and** the pending object must be the vendor in the message, which is what
    /// keeps an unsolicited re-open from cancelling a pending pickup.
    fn handle_vendor_info(&mut self, m: VendorInfo, step: &mut Step) {
        let outcome = self.vendor.apply(&m, &self.inventory);
        // `ui/panels.md` §6.6.3 item 5 (item VW1): ANOTHER vendor's `0x0062` runs
        // `CloseVendor(0)` → `ResetShopState(false)` first — every stock object of the
        // old shop released (the object-maintenance delete) before the new stock is
        // materialised.
        for &gid in &outcome.released {
            if !m.stock.iter().any(|p| p.iid == gid) {
                step.events.push(self.delete_object(gid));
            }
        }
        // §3.16.4: `gmVendorUI::OpenVendor` MATERIALISES the stock as weenie objects.
        // Enter each into the object registry so the panel (and a caller) can name a
        // stock row — the model keeps only `{amount, iid}`, the descriptor's name and
        // class live here. A held id not owned by the player has its descriptor
        // OVERWRITTEN; a player-owned collision is left alone (SkipPlayerOwned).
        for p in &m.stock {
            let Some(desc) = &p.descriptor else { continue };
            let skip = outcome
                .materialise
                .iter()
                .any(|(id, a)| *id == p.iid && *a == vendor_layer::Materialise::SkipPlayerOwned);
            if skip {
                continue;
            }
            self.qualities.ensure(p.iid);
            // Item BF2: the stock descriptor's `_bitfield` into the one table.
            self.inventory.set_bitfield(p.iid, desc.bitfield);
            self.objects.insert(
                p.iid,
                KnownObject {
                    gid: ObjectId(p.iid),
                    // A vendor's stock is a descriptor-only object: no `PhysicsDesc`
                    // ever arrives for it, so it has no script table and can never
                    // bubble.
                    phstable_id: None,
                    stable_id: None,
                    name: desc.name.clone(),
                    plural_name: desc.plural_name.clone(),
                    wcid: desc.wcid,
                    object_type: desc.object_type,
                    spell_id: desc.spell_id,
                    stack_size: desc.stack_size,
                    value: desc.value,
                    max_stack_size: desc.max_stack_size,
                    use_radius: desc.use_radius,
                    cooldown_id: desc.cooldown_id,
                    cooldown_duration: desc.cooldown_duration,
                    items_capacity: desc.items_capacity,
                    containers_capacity: desc.containers_capacity,
                    position: None,
                    setup_id: None,
                    scale: None,
                    // The constructor's 0.0: no ObjDesc applier ever runs on it.
                    translucency_original: 0.0,
                    icon_id: (desc.icon_id != 0).then_some(desc.icon_id),
                    icon_underlay: desc.icon_underlay,
                    icon_overlay: desc.icon_overlay,
                    effects: desc.effects.unwrap_or(0),
                    obj_desc: None,
                    desc_rev: 0,
                    material_type: desc.material_type.unwrap_or(0),
                    stamps: Default::default(),
                    blip_color: desc.blip_color.unwrap_or(0),
                    radar_enum: desc.radar_enum.unwrap_or(0),
                    hook_type: desc.hook_type.unwrap_or(0),
                    hook_item_types: desc.hook_item_types.unwrap_or(0),
                    monarch: desc.monarch,
                    pet_owner: desc.pet_owner,
                    burden: desc.burden,
                    pscript: desc.pscript.unwrap_or(0),
                    house_owner_iid: desc.house_owner_iid.unwrap_or(0),
                    house_restrictions: desc.house_restrictions.clone(),
                    // Vendor stock is materialised from a DESCRIPTOR: it has no
                    // `PhysicsDesc` at all, so there is no state word, no motion
                    // table and no pose (§3.16.4).
                    state: 0,
                    mtable_id: None,
                    forward_index: None,
                    movement_arm: false,
                    style_index: None,
                    movement_body: None,
                    friction: None,
                    elasticity: None,
                    velocity: None,
                    omega: None,
                    default_script: None,
                    default_script_intensity: None,
                    // …and so no create position either, and nothing on the wire
                    // ever moves a stock row.
                    create_pos: None,
                    position_updates: 0,
                    first_position_update: None,
                    movement_ts: 0,
                    server_control_ts: 0,
                    movement_note: None,
                    movement_autonomous: false,
                    last_position_update: None,
                    teleport_ts: 0,
                    last_position_teleport_newer: false,
                },
            );
        }
        // Item FX6 (GM1): the one pair's kind AND object (§3.15.6's two-part clear).
        let cleared_shop_gate = match &self.pending_item_request {
            Some(p) => {
                let clears = vendor_layer::clears_shop_gate(p.request, p.object.0, m.vendor);
                if clears {
                    self.pending_item_request = None;
                }
                clears
            }
            None => false,
        };
        step.events.push(Event::Vendor {
            info: Box::new(m),
            outcome,
            cleared_shop_gate,
        });
    }

    /// `ACCWeenieObject::RecordResponse(id)` — the server answered for this object, so
    /// the gate opens.
    ///
    /// `messages-inbound.md` §3.8.2 is now the authority on **which wire messages**
    /// reach this and the other three clearing sites, and they are the eleven answers
    /// [`Session::handle_item_answer`] applies. This q10 path stays because
    /// `world/inventory.md` §3.10's create/update route reaches `ServerSaysMoveItem`
    /// too: a descriptor that moves an item is as much an answer as `0x0022` is. A
    /// message about a *different* object never clears the gate — that is the "per
    /// object id" half of the rule, and it is what makes a lost answer a hang rather
    /// than a silent desync.
    fn record_response(&mut self, object: u32) -> bool {
        if self.pending_item_request.as_ref().map(|p| p.object.0) == Some(object) {
            self.pending_item_request = None;
            return true;
        }
        false
    }

    /// One of §3.8's eleven answers: apply it to the tree, then run §3.8.4's gate rule.
    /// Apply one `messages-inbound.md` §3.9 combat event and send whatever it makes
    /// the client send.
    ///
    /// Two of the ten produce outbound traffic: `0x01A7 AttackDone` replays the one
    /// attack §3.9.7's gate deferred, and — when its `error` is non-zero and
    /// auto-repeat is on — also sends `0x01B7 CancelAttack`. Everything else is state
    /// and a chat line.
    fn handle_combat_event(&mut self, m: &CombatEventMessage, step: &mut Step) {
        let reflection = self.combat.apply(m);
        if let Reflection::SwingDone { replay, cancel, .. } = &reflection {
            for action in [cancel.as_ref(), replay.as_ref()].into_iter().flatten() {
                let sent = self.send_action(&ac_proto::outbound::ActionPayload::Combat(*action));
                step.send.extend(sent.send);
                step.events.extend(sent.events);
            }
        }
        // §3.10.8: war-spell damage and deaths arrive as **these** events and are not
        // re-decoded by the magic band. All the cast model does is attribute one to
        // the cast in flight.
        self.casts.note_combat_event(&m.event);
        step.events.push(Event::CombatEvent {
            opcode: m.event.opcode(),
            reflection: Box::new(reflection),
            line: ac_combat::text::combat_line(&m.event, self.player_id.map(|p| p.0)),
        });
    }

    /// One §3.10/§3.11 magic-band message: the registry, the spellbook and the cast
    /// model each get their look at it, and each says what it did.
    ///
    /// Nothing is routed by hand here — `EnchantmentRegistry::apply` and
    /// `Spellbook::apply` own the eight-event and two-event splits respectively, and
    /// return `None` for a message that is not theirs.
    fn handle_magic_event(&mut self, m: &MagicEventMessage, step: &mut Step) {
        let registry = self.enchantments.apply(&m.event, self.cur_time);
        match &registry {
            Some(RegistryEffect::Removed(hits)) => {
                for (key, hit) in m.event.removal_keys().iter().zip(hits) {
                    if hit.is_some() {
                        self.enchantment_removals.insert(*key);
                    }
                }
            }
            // A purge names no keys — it walks the two lists — so all a caller can be
            // told is that one happened (§3.11.6.4).
            Some(RegistryEffect::Purged(_)) => self.enchantment_purges += 1,
            _ => {}
        }
        let spellbook = self.spellbook.apply(&m.event);
        let attributed = self.casts.note_event(&m.event);
        // §3.13.1 lists `0x02BB HearSpeech` and `0xF7E0 TextboxString` in the **chat**
        // band, but their bytes are M8's (§3.10.4) and this decoder is the one that
        // claims them. Routing them through the chat model here is what makes the
        // own-tell echo (`0xF7E0` at chat type 4) visible to a caller at all — a
        // client that skipped this would send tells it never saw land.
        let range = match &m.event {
            MagicEvent::HearSpeech { speaker_id, .. } => self.radar_cut(*speaker_id),
            _ => Audible::InRange,
        };
        self.chat.listener = self.chat_listener();
        if let Some(received) = self.chat.receive_magic(&m.event, range) {
            step.events.push(Event::Chat {
                opcode: m.event.opcode(),
                subject: m.header.map(|(iid, _)| iid),
                event: None,
                received,
            });
        }
        step.events.push(Event::Magic {
            opcode: m.event.opcode(),
            subject: m.header.map(|(iid, _)| iid),
            event: Box::new(m.event.clone()),
            registry,
            spellbook,
            attributed,
        });
    }

    /// Route one of §3.13's eight own messages through the chat model, with the
    /// distance verdict `ui/chat.md` §3 asks of the caller: `CanHear`'s radar-radius
    /// cut (§3.11) for the emotes, `ObjectsInRange(player, speaker, range)` (§3.3)
    /// for `0x02BC`, nothing for a message with no speaker in the world.
    fn handle_chat_event(&mut self, m: &ChatEventMessage, step: &mut Step) {
        let range = match &m.event {
            ChatEvent::HearEmote { sender_id, .. } | ChatEvent::HearSoulEmote { sender_id, .. } => {
                self.radar_cut(*sender_id)
            }
            ChatEvent::HearRangedSpeech {
                speaker_id, range, ..
            } => self.within(*speaker_id, *range),
            _ => Audible::InRange,
        };
        self.chat.listener = self.chat_listener();
        let received = self.chat.receive(&m.event, range);
        step.events.push(Event::Chat {
            opcode: m.event.opcode(),
            subject: m.header.map(|(iid, _)| iid),
            event: Some(Box::new(m.event.clone())),
            received,
        });
    }

    /// The live chat state (`ac_social::ChatModel`).
    pub fn chat(&self) -> &ChatModel {
        &self.chat
    }

    /// The live chat state, mutably — `answer_tell` / `reply` / `retell` record the
    /// two names they re-use, so they need it.
    pub fn chat_mut(&mut self) -> &mut ChatModel {
        &mut self.chat
    }

    /// The player's LIVE position, for the chat distance cuts — the App's physics
    /// object, written every frame before the datagrams are pumped.
    pub fn set_listener(&mut self, cell: u32, origin: [f32; 3]) {
        self.listener = Some((cell, origin));
    }

    /// The speaker's offset from the player, in the player's block: `(planar², full²)`.
    /// `None` when either has no position (the speaker is not in the object graph —
    /// an effect can legitimately arrive before the thing it plays on).
    fn speaker_offset2(&self, speaker_id: u32) -> Option<(f32, f32)> {
        let (cell, origin) = match self.listener {
            Some(l) => l,
            None => {
                let p = self.player_position?;
                (p.objcell_id, p.origin)
            }
        };
        let o = self.objects.get(&speaker_id)?;
        let pos = o.position.as_ref()?;
        let block = ac_types::position::get_block_offset(cell, pos.objcell_id);
        let d = [
            block.x + pos.origin[0] - origin[0],
            block.y + pos.origin[1] - origin[1],
            block.z + pos.origin[2] - origin[2],
        ];
        let planar = d[0] * d[0] + d[1] * d[1];
        Some((planar, planar + d[2] * d[2]))
    }

    /// `ui/chat.md` §3.11's radar-radius cut: the speaker's physics object in player
    /// space, `x² + y² > GetRadarRadius()²` → not heard. The radius is
    /// `CPlayerSystem::GetRadarRadius` — 75 m outdoors, 25 m indoors, of the PLAYER's
    /// cell (`panels::blips::radar_range`). The local player is always inside it; a
    /// speaker with no position is `Unknown` (heard).
    fn radar_cut(&self, speaker_id: u32) -> Audible {
        if speaker_id == 0 || self.player_id.map(|p| p.0) == Some(speaker_id) {
            return Audible::InRange;
        }
        let cell = match self.listener {
            Some((c, _)) => c,
            None => match self.player_position {
                Some(p) => p.objcell_id,
                None => return Audible::Unknown,
            },
        };
        let radius = crate::panels::blips::radar_range(cell);
        match self.speaker_offset2(speaker_id) {
            Some((planar, _)) if planar > radius * radius => Audible::OutOfRange,
            Some(_) => Audible::InRange,
            None => Audible::Unknown,
        }
    }

    /// `ACCWeenieObject::ObjectsInRange(player, speaker, range)` (§3.3) — *"a radius
    /// in metres the client enforces itself"*.
    ///
    /// [DERIVED — the predicate's shape. §3.3 states the call and that the float is
    /// a radius in metres; the body (the distance measured, planar or full, and the
    /// comparison) is not stated. This takes the full distance between the two
    /// origins and drops the line strictly beyond `range`. Wrong → an NPC's ranged
    /// line at exactly / nearly the radius shows or hides differently from retail.]
    fn within(&self, speaker_id: u32, range: f32) -> Audible {
        match self.speaker_offset2(speaker_id) {
            Some((_, d2)) if d2 > range * range => Audible::OutOfRange,
            Some(_) => Audible::InRange,
            None => Audible::Unknown,
        }
    }

    /// The fellowship roster, as the server has described it.
    pub fn fellowship(&self) -> &FellowshipModel {
        &self.fellowship
    }

    /// The roster for the one local write retail makes on send — the Open/Close
    /// button's `_open_fellow` flip (`messages-outbound.md` §3.13.3, item FE2).
    pub fn fellowship_mut(&mut self) -> &mut FellowshipModel {
        &mut self.fellowship
    }

    /// The monarchy tree, as the last `0x0020` replaced it.
    pub fn allegiance(&self) -> &AllegianceModel {
        &self.allegiance
    }

    /// Set `Timer::get_real_time()` for §3.14.7 rule 3's departure door. A caller that
    /// never calls this leaves the door open, which is the corpus reading.
    pub fn set_clock(&mut self, now: f64) {
        self.clock = now;
    }

    /// `Timer::cur_time` — the clock `Enchantment::UnPack` rebases with
    /// (`net/messages-inbound.md` §3.11.2, item ES1). The caller sets it before each
    /// `on_datagram`, so a record is stamped with the time its message is read. 0 until
    /// set (a stored start then equals the wire offset).
    /// **Item FT10 — W1a's stale-request arm** (`physics/frame.md` §3.7 W1a, A·R444), in
    /// `CPlayerSystem::UseTime`: skipped while `logOnRequestTime` is 0.0; otherwise, once
    /// `cur_time − stamp ≥ 110.0` (`REQUEST_TIMEOUT`), the stamp is zeroed FIRST and the answer
    /// is true — the caller raises `ServerDied`. One shot per stamp; no other gate.
    pub fn stale_log_on_request(&mut self, cur_time: f64) -> bool {
        if self.log_on_request_time == 0.0 {
            return false;
        }
        if cur_time - self.log_on_request_time < REQUEST_TIMEOUT {
            return false;
        }
        self.log_on_request_time = 0.0;
        true
    }

    pub fn set_cur_time(&mut self, now: f64) {
        self.cur_time = now;
    }

    /// **Item SPD1 — `ClientNet::HandleTimeSynch`'s speed-hack check** (`render/sky.md` §3.8,
    /// A·R501), before its `Timer::set_time`: `client` is `Timer::cur_time` BEFORE the sync (the
    /// caller's [`Self::set_cur_time`], set before each datagram), `server` the header's double.
    /// (2) `server + 60 ≥ client` zeroes the stamp; (3) else a zero stamp := `client`; (4) else
    /// `client > stamp + 60` with a recipient on the slot the TimeSync arrived on enqueues the
    /// `0x00100000` `{0x0361611B, 8}` header there — and the stamp stays, so every later TimeSync
    /// still ahead enqueues another. Nothing local follows: no dialog, no disconnect, no logoff.
    fn handle_time_synch_speedhack(&mut self, rec_id: u16, server: f64) {
        let client = self.cur_time;
        if server + SPEEDHACK_TOLERANCE_SECS >= client {
            self.speedhack_stamp = 0.0;
            return;
        }
        if self.speedhack_stamp == 0.0 {
            self.speedhack_stamp = client;
            return;
        }
        if client <= self.speedhack_stamp + SPEEDHACK_TOLERANCE_SECS {
            return;
        }
        // The packet's `RecipientData` (its slot's send channel): `EnqueueOptionalHeader` on
        // that connection, which also lists it on `haveNaks_` (`transport.md` §3.8).
        let Some(c) = self
            .receivers
            .get_mut(rec_id as usize)
            .filter(|c| c.established() && c.send.is_some())
        else {
            return;
        };
        c.queued_speedhack += 1;
        if !c.on_queue {
            c.on_queue = true;
            self.have_naks.push_back(rec_id);
        }
    }

    /// **The one writer of an object's `_bitfield`** (item BF1). Retail keeps ONE word per
    /// object and every `OnStatUpdated` setter writes it (`types/updates.md` §3.5.3: the
    /// Int overload's 134 → `SetPlayerKillerStatus`, `world/inventory.md` §3.14.11; the Bool
    /// overload's six one-bit setters, §3.14.12). Item BF2: the word lives in ONE id-keyed
    /// table ([`InventoryModel::bitfield`]) every reader shares; the writer reads it, asks
    /// `f` for the new word (`None` = this id touches no bit), and stores it. Returns the
    /// word written.
    pub fn write_object_bitfield(
        &mut self,
        id: u32,
        f: impl FnOnce(u32) -> Option<u32>,
    ) -> Option<u32> {
        let old = self.inventory.bitfield(id)?;
        let next = f(old)?;
        self.inventory.set_bitfield(id, next);
        // The directory's write path: a re-describe is a revision (item MO1), as the
        // word's write on the directory entry was before BF2.
        let _ = self.objects.get_mut(&id);
        Some(next)
    }

    /// `ACCWeenieObject::OnStatUpdated`'s Int overload (`types/updates.md` §3.5.3, A·R297;
    /// item OQ1): the twenty ids its switch mirrors into the object's `PublicWeenieDesc`;
    /// every other id reaches the qualities only. This client holds the descriptor twice —
    /// the session's [`KnownObject`] and the inventory node's `weenie` — so each field is
    /// written in whichever stores carry it. [DERIVED — the session store keeps the
    /// create's wire widths (`_stackSize` / `_maxStackSize` u16, the two capacities u8), so
    /// a value is stored truncated to that width there; the inventory node keeps 32 bits.]
    fn int_stat_updated(&mut self, id: u32, property: u32, v: i32) {
        let u = v as u32;
        if property == 134 {
            // Item BF1: the one object word, through the one writer.
            self.write_object_bitfield(id, |b| Some(set_player_killer_status(b, v)));
            return;
        }
        if property == 10 {
            // 10 → the NAMED object's own `_location` (A·R430, item GM1): skipped when
            // `prevRequestObjectID` (§3.8.10's pending inventory request) names it, or when
            // `IsOwnedByPlayer` (the player, its container / wielder the player, or a held
            // container) — so the private form never writes his own. One store; no re-file,
            // no container / wielder change, no notice.
            let requested = self
                .pending_item_request
                .as_ref()
                .is_some_and(|r| r.object.0 == id);
            if !requested && !self.inventory.owned_by_player(id) {
                self.inventory.update_weenie(id, |w| w.location = u);
            }
            return;
        }
        if let Some(o) = self.objects.get_mut(&id) {
            match property {
                1 => o.object_type = u,
                6 => o.items_capacity = Some(u as u8),
                7 => o.containers_capacity = Some(u as u8),
                11 => o.max_stack_size = Some(u as u16),
                12 => o.stack_size = Some(u as u16),
                18 => o.effects = u,
                19 => o.value = Some(u),
                95 => o.blip_color = u as u8,
                133 => o.radar_enum = u as u8,
                151 => o.hook_type = u as u16,
                152 => o.hook_item_types = u,
                _ => {}
            }
        }
        self.inventory.update_weenie(id, |w| match property {
            4 => w.priority = u,
            6 => w.items_capacity = u as u8,
            7 => w.containers_capacity = u as u8,
            9 => w.valid_locations = u,
            11 => w.max_stack_size = u,
            12 => w.stack_size = u,
            16 => w.useability = u,
            18 => w.effects = u,
            19 => w.value = u,
            50 => w.ammo_type = u as u16,
            51 => w.combat_use = u as u8,
            91 => w.max_structure = u,
            92 => w.structure = u,
            _ => {}
        });
    }

    /// Item IM1 — install §3.8 step 1's `CSetup::GetHoldingLocation` lookup in the tree.
    pub fn set_holding_policy(&mut self, p: ac_inventory::model::HoldingPolicy) {
        self.inventory.accept_holding_location = Some(p.clone());
        self.holding_policy = Some(p);
    }

    /// The object's `_bitfield` word — the one table (item BF2); 0 for an id no create
    /// or stock descriptor gave one, which is what a reader of the old directory field saw
    /// for an object it held only as a default.
    pub fn object_bitfield(&self, id: u32) -> u32 {
        self.inventory.bitfield(id).unwrap_or(0)
    }

    /// Apply one `types/updates.md` quality update and say what became of it.
    ///
    /// The one piece of combat wiring here: §3.9.5 says the player's own health
    /// arrives as an `Attribute_2nd` vital update and **nowhere else**, and §6G `[C]`
    /// measures how often a `0x01B2 DefenderNotification` is followed by one. The
    /// model only *counts* the pairing -- it never writes a health from a
    /// notification -- so this is where the count is fed.
    fn apply_quality_update(&mut self, m: &QualityUpdate, step: &mut Step) {
        // `Skill::UnPack`'s rebase (`types/qualities.md` §3.6.2, item OL1): a skill update's
        // `_last_used_time` is stored as `Timer::cur_time − wire`.
        let rebased;
        let m = match &m.value {
            ac_object::UpdateAction::Update(ac_object::QualityValue::Skill(s)) => {
                let mut s = *s;
                s.rebase(self.cur_time);
                let mut c = m.clone();
                c.value = ac_object::UpdateAction::Update(ac_object::QualityValue::Skill(s));
                rebased = c;
                &rebased
            }
            _ => m,
        };
        // `None` is the private form and always the local player; a public one has to
        // name the player's own id. `0x02E2 UpdateSkillAC` is the reason this is not
        // simply `m.object.is_none()`: `messages-inbound.md` §3.12.4 says it is the
        // **only public** sheet update retail sends, and it is what answers a train.
        let for_player = match m.object {
            None => true,
            Some(id) => Some(ObjectId(id)) == self.player_id,
        };
        // `UpdateStat<T>` (`types/updates.md` §3.5.1–§3.5.3, item PK1): resolve the object —
        // any object the client holds — then its stamp, then `SetInt` & co. only when it
        // carries a qualities record. A created object's record (and its stamps) is the
        // registry's (`create_known`'s `ensure`); a held object with none — vendor stock —
        // consumes its own stamp and takes no `SetInt`.
        let outcome = match m.object {
            Some(id) if !for_player && self.qualities.get(id).is_none() => {
                match self.objects.get_mut(&id) {
                    None => ApplyOutcome::DroppedUnknownObject,
                    Some(o) => {
                        if o.stamps.update(m.stamp_key(), m.sequence) {
                            ApplyOutcome::Applied
                        } else {
                            ApplyOutcome::DroppedStaleSequence
                        }
                    }
                }
            }
            _ => self.qualities.apply(m),
        };
        // `ACCWeenieObject::OnStatUpdated` — run for every accepted Int, a qualities record or
        // not (§3.5.3), BEFORE the change listeners (the events below) run
        // (`world/inventory.md` §3.14.11 steps 5–6): its twenty ids mirror into the object's
        // `PublicWeenieDesc` (item OQ1).
        if outcome == ApplyOutcome::Applied && m.stat_type() == StatType::Int {
            if let ac_object::UpdateAction::Update(ac_object::QualityValue::Int(v)) = &m.value {
                if let Some(i) = m.object.or(self.player_id.map(|p| p.0)) {
                    self.int_stat_updated(i, m.property, *v);
                }
            }
        }
        // Item HB1 — the barrier's four `OnStatUpdated` stores (`physics/collision.md`
        // §3.16.2): InstanceID 32 → `house_owner_iid`, InstanceID 26 → `_monarch`,
        // DataID 44 → `_pscript`, Bool 25 → `SetCellBarrierImmune` (one of the Bool
        // overload's six bits — item CX2, below).
        if outcome == ApplyOutcome::Applied {
            use ac_object::{QualityValue as Q, UpdateAction as A};
            let id = m.object.or(self.player_id.map(|p| p.0));
            let note = match (m.stat_type(), m.property, &m.value) {
                (StatType::InstanceId, 32, A::Update(Q::InstanceId(v))) => {
                    id.and_then(|i| self.objects.get_mut(&i)).map(|o| {
                        o.house_owner_iid = *v;
                        format!("house {:#010x}: owner {:#010x} (InstanceID 32)", o.gid.0, v)
                    })
                }
                (StatType::InstanceId, 26, A::Update(Q::InstanceId(v))) => {
                    id.and_then(|i| self.objects.get_mut(&i)).map(|o| {
                        o.monarch = (*v != 0).then_some(*v);
                        format!(
                            "object {:#010x}: monarch {:#010x} (InstanceID 26)",
                            o.gid.0, v
                        )
                    })
                }
                (StatType::DataId, 44, A::Update(Q::DataId(v))) => {
                    id.and_then(|i| self.objects.get_mut(&i)).map(|o| {
                        o.pscript = *v as u16;
                        format!("house {:#010x}: pscript {:#x} (DataID 44)", o.gid.0, v)
                    })
                }
                // Item CX2 — the Bool overload (`types/updates.md` §3.5.3; `world/inventory.md`
                // §3.14.12): every accepted `0x02D2` / `0x02D1`, a qualities record or not, on
                // the one `_bitfield` — which this client keeps twice, the session's object and
                // the inventory model's node, so both take the write. Locked = 0 sets
                // `BF_OPENABLE`: the unlocked chest opens on the next Use.
                (StatType::Bool, p, A::Update(Q::Bool(v))) => {
                    let write = id.and_then(|i| {
                        self.write_object_bitfield(i, |b| on_stat_updated_bool(b, p, *v))
                            .map(|next| (i, next))
                    });
                    write.and_then(|(i, next)| {
                        // The barrier's note (item HB1) is the one the house model reads.
                        (p == 25).then(|| {
                            format!(
                                "object {i:#010x}: SetCellBarrierImmune({v}) → bitfield {next:#x} (Bool 25)"
                            )
                        })
                    })
                }
                _ => None,
            };
            if let Some(n) = note {
                self.house_rev += 1;
                self.house_notes.push(n);
            }
        }
        if m.stat_type() == StatType::Attribute2nd && outcome == ApplyOutcome::Applied && for_player
        {
            self.combat.note_vital_update();
        }
        // M9: the same accepted update, interpreted. Order is retail's (§3.12.6): the
        // sheet is written first and the row's own panel's gate cleared second, so a
        // caller can never paint an enabled button over a stale row.
        let mut effect = UpdateEffect {
            field: None,
            cleared_gate: None,
        };
        if outcome == ApplyOutcome::Applied && for_player {
            if let Some(m) = self.whole_record_vital_clamp(m) {
                if let Some(xp) = self.xp_table.as_ref() {
                    effect = self.advancement.apply_update(&m, &mut self.sheet, xp);
                }
            }
        }
        step.events.push(Event::QualityUpdate {
            opcode: m.opcode,
            object: m.object,
            property: m.property,
            stat: m.stat_type(),
            outcome,
            sheet: effect.field,
            for_player,
            cleared_raise_gate: effect.cleared_gate,
        });
    }

    /// Hand the session `XP_TABLE 0x0E000018`, which is what turns the M9 sheet on
    /// (`types/character.md` §3.5: a rank is a curve lookup over spent XP, so a sheet
    /// without the table cannot answer `ranks` at all). Call it **before** entering
    /// the world — the login `0x0013` is what seeds the sheet.
    pub fn set_experience_table(&mut self, xp: ExperienceTable) {
        self.xp_table = Some(xp);
        if let Some(pd) = self.player_description.as_ref() {
            self.sheet = CharacterSheet::seed(&pd.qualities);
        }
    }

    /// Hand the session the sheet's DAT tables: the vital formulas the whole-record
    /// `SetAttribute2nd`'s clamp computes its maximum from (`types/character.md` §3.3,
    /// A·R376). Without them that setter's query fails, and it stores nothing.
    pub fn set_vital_tables(&mut self, tables: ac_character::Tables) {
        self.vital_tables = Some(tables);
    }

    /// Hand the enchantment registry the DAT spell table its helpful / harmful tally
    /// files by (`types/enums.md` §7.5.1 finding 16: `UpdateSpellTotals` reads the spell's
    /// `SpellIndex::Beneficial`, never the record's wire bit; item EF1).
    pub fn set_spell_table(&mut self, book: &SpellBook) {
        self.enchantments.set_spell_table(book);
    }

    /// The M9 character sheet as the server last stated it.
    pub fn sheet(&self) -> &CharacterSheet {
        &self.sheet
    }

    /// `CACQualities::SetAttribute2nd(id, const SecondaryAttribute&)` — the whole-record
    /// `0x02E7`/`0x02E8` setter (`types/character.md` §3.3, A·R376), which never reaches
    /// `BoundsCheck`. For an EVEN id only: `InqAttribute2nd(id − 1, raw 0)` over the
    /// record ALREADY cached (the new one is not stored yet) — on failure nothing is
    /// stored (`None`) — then `if current > max: current = max`, an UNSIGNED compare
    /// (no negative-to-0 step). An odd id's record is stored as received, unclamped.
    /// Every other update passes through unchanged.
    /// [DERIVED — item STATS1 (HK1): when the setter stores nothing (`None`), the pushed
    /// `Event::QualityUpdate` carries no sheet field and no vitals repaint runs for that
    /// message; whether retail's `UpdateStat` still calls the change handler when the
    /// setter stores nothing is not stated (`types/character.md` §3.3).]
    fn whole_record_vital_clamp<'m>(
        &self,
        m: &'m QualityUpdate,
    ) -> Option<std::borrow::Cow<'m, QualityUpdate>> {
        use std::borrow::Cow;
        let ac_object::UpdateAction::Update(ac_object::QualityValue::Attribute2nd(sa)) = &m.value
        else {
            return Some(Cow::Borrowed(m));
        };
        if ac_character::vital_slot(m.property).is_none()
            || ac_character::vital_is_maximum(m.property)
        {
            return Some(Cow::Borrowed(m));
        }
        let default = ac_object::store::PropertyStore::default();
        let max = crate::inq::Qualities {
            sheet: &self.sheet,
            tables: self.vital_tables.as_ref()?,
            props: self.player_properties().unwrap_or(&default),
            reg: &self.enchantments,
        }
        .inq_attribute_2nd(ac_character::vital_maximum_id(m.property), false)?;
        let mut sa = *sa;
        if sa.current > max {
            sa.current = max;
        }
        let mut c = m.clone();
        c.value = ac_object::UpdateAction::Update(ac_object::QualityValue::Attribute2nd(sa));
        Some(Cow::Owned(c))
    }

    /// `CACQualities::BoundsCheck` (`types/character.md` §3.2 witness 2,
    /// §3.3.2), which `SetAttribute2nd` runs: a CURRENT vital (id 2/4/6) above
    /// `max` — `InqAttribute2nd(id − 1, raw = 0)`, the enchanted, vitae-reduced
    /// maximum, which the caller computes (`acre::inq`) — is set down to it.
    /// (The negative arm cannot fire: the sheet holds the current as a `u32`.)
    /// Answers whether it moved the value.
    pub fn bounds_check_vital(&mut self, current_id: u32, max: u32) -> bool {
        if ac_character::vital_is_maximum(current_id) {
            return false;
        }
        let Some(rec) =
            ac_character::vital_slot(current_id).and_then(|s| self.sheet.vitals[s].as_mut())
        else {
            return false;
        };
        if rec.current > max {
            rec.current = max;
            return true;
        }
        false
    }

    /// Every `0x0021` received since the last call, oldest first.
    pub fn take_friends_updates(&mut self) -> Vec<ac_proto::FriendsUpdate> {
        std::mem::take(&mut self.friends_updates)
    }

    /// The M9 reflect layer — the raise send gate and the title table.
    pub fn advancement(&self) -> &Advancement {
        &self.advancement
    }

    /// The player's own property store, which is where the XP block lives
    /// (`types/character.md` §3.6 — `TotalExperience`, `Level`, the two luminance
    /// totals and `AvailableSkillCredits` are ordinary properties, not sheet fields).
    pub fn player_properties(&self) -> Option<&ac_object::store::PropertyStore> {
        let id = self.player_id?;
        Some(&self.qualities.get(id.0)?.qualities.base.props)
    }

    /// Send one of §3.11's four `CM_Train` actions through §3.11.7's send gate — the
    /// one of the SENDING panel (`ui/panels.md` §6.2.3 "Whose latch", A·R508):
    /// `gmAttributeUI`'s for an attribute or vital raise, `gmSkillUI`'s for a skill
    /// raise, each tested and set through `this`; the other panel's latch is not read.
    ///
    /// The gate covers the **three raises and not the train** — `0x0047` walks past it
    /// — and it is cleared by any of its own panel's rows' quality change, never by an
    /// answer that names the raise, because there is no such answer. `now` is the
    /// caller's own clock, used only by a [`ac_character::RaiseGate`] that was given a
    /// deadline.
    pub fn send_train(&mut self, action: &TrainAction, now: f64) -> Result<Step, RaiseGateError> {
        if !self.advancement.can_send(action, now) {
            return Err(RaiseGateError::AwaitingRaise);
        }
        let step = self.send_action(&ac_proto::outbound::ActionPayload::Train(*action));
        self.advancement.arm(action, now);
        Ok(step)
    }

    /// Send the title band's one outbound message (§3.12.3). **No gate of any kind** —
    /// unlike the three raises.
    pub fn send_title(&mut self, action: &TitleAction) -> Step {
        self.send_action(&ac_proto::outbound::ActionPayload::Title(*action))
    }

    /// The M5 quality store (`types/updates.md` §3.5).
    pub fn qualities(&self) -> &ObjectRegistry {
        &self.qualities
    }

    /// `CPlayerSystem::IsOlthoi()` (`ui/chat.md` §3.2.1 item 1): the LOCAL player's
    /// `PropertyInt 0xBC` (HeritageGroup) is 12 or 13.
    pub fn is_olthoi(&self) -> bool {
        self.player_id
            .and_then(|p| self.qualities.get(p.0))
            .and_then(|o| o.qualities.base.props.ints.get(&HERITAGE_GROUP).copied())
            .is_some_and(|h| crate::chargen::is_olthoi(h as u32))
    }

    /// §3.2.1's hearer for the message about to be routed: `IsOlthoi`, the local
    /// player's `PropertyBool 0x81`, and this line's `RollDice(1, 10)` — [DERIVED —
    /// `RollDice`'s body is `chargen::CrtRandom`'s reading, rolled once per routed
    /// message rather than only on a gibberished line.]
    fn chat_listener(&mut self) -> ac_social::chat::Listener {
        let translation_off = self
            .player_id
            .and_then(|p| self.qualities.get(p.0))
            .and_then(|o| o.qualities.base.props.bools.get(&NO_OLTHOI_TALK).copied())
            .is_some_and(|v| v != 0);
        ac_social::chat::Listener {
            olthoi: self.is_olthoi(),
            translation_off,
            roll: ac_character::chargen::CharGenRandom::roll_dice(&mut self.chat_dice, 1, 10),
        }
    }

    /// A vital's `(current, ranks, init_level)` as the server last stated it.
    ///
    /// `types/qualities.md` §3.6.1: a vital is an [`ac_object::Attribute`] plus the
    /// *current* value, and **the maximum is derived, not sent** -- so this returns
    /// what is on the wire and nothing computed. A creature's maximum comes from an
    /// appraisal's `CreatureAppraisalProfile` instead.
    pub fn vital(&self, object: ObjectId, vital: VitalId) -> Option<ac_object::SecondaryAttribute> {
        let slot = match vital {
            VitalId::MaxHealth | VitalId::Health => 0,
            VitalId::MaxStamina | VitalId::Stamina => 1,
            VitalId::MaxMana | VitalId::Mana => 2,
            VitalId::Undef => return None,
        };
        self.qualities
            .get(object.0)?
            .qualities
            .attributes
            .as_ref()?
            .vitals[slot]
    }

    /// The `Attribute_2nd` **level** form's value for a vital, if the server has sent
    /// one (`types/updates.md` §3.5.3).
    ///
    /// `updates.md` names the four `*Level` setters but **not which field of
    /// `SecondaryAttribute` each one writes**, so `ac-object` files them in their own
    /// map rather than guessing — which means a caller that only reads
    /// [`Session::vital`] sees nothing when a server uses this form. ACE uses exactly
    /// this form for a player's health: C7.3 measured `0x02E9
    /// PrivateUpdateAttribute2ndLevel` on property 2 arriving for every blow taken and
    /// `0x02E7 PrivateUpdateAttribute2nd` never arriving at all. Both are read here and
    /// the run reports which one moved, because the spec question is open and a live
    /// observation is the answer to it, not a guess.
    pub fn vital_level(&self, object: ObjectId, vital: VitalId) -> Option<u32> {
        self.qualities
            .get(object.0)?
            .qualities
            .vital_levels
            .get(&(vital as u32))
            .copied()
    }

    /// The combat model, for a caller that wants the gate, the stance or the outcome
    /// surface (`messages-outbound.md` §3.9).
    pub fn combat(&self) -> &CombatModel {
        &self.combat
    }
    pub fn combat_mut(&mut self) -> &mut CombatModel {
        &mut self.combat
    }

    /// `ExecuteAttack` — attack `target` at the model's current height and stance
    /// (`messages-outbound.md` §3.9.2), through §3.9.7's gate.
    ///
    /// `power` may be `USE_POWER_BAR_LEVEL`, which the model resolves from the bar so
    /// the sentinel never reaches the wire. The gate **defers** rather than refuses:
    /// [`AttackRequest::Deferred`] means the attack is remembered and will be replayed
    /// when `0x01A7 AttackDone` arrives, and the caller must not resend it.
    pub fn attack(
        &mut self,
        target: Option<ObjectId>,
        power: f32,
        now: f64,
        ready: bool,
    ) -> (AttackRequest, Step) {
        let request = self.combat.end_attack_request(target, power, now, ready);
        let step = match &request {
            AttackRequest::Send(a) => {
                self.send_action(&ac_proto::outbound::ActionPayload::Combat(*a))
            }
            _ => Step::default(),
        };
        (request, step)
    }

    /// `SetCombatMode` — the sheathe/draw gesture, and the magic stance (§3.9.4).
    pub fn set_combat_mode(
        &mut self,
        mode: ac_combat::CombatMode,
        ready: bool,
    ) -> (ModeRequest, Step) {
        let request = self.combat.set_combat_mode(mode, true, ready);
        let step = match &request {
            ModeRequest::Send(a) => {
                self.send_action(&ac_proto::outbound::ActionPayload::Combat(*a))
            }
            _ => Step::default(),
        };
        (request, step)
    }

    /// `ClientCombatSystem::OnQualityChanged`'s `PropertyInt 40` arm (`ui/panels.md` §6.11.2):
    /// `SetCombatMode(mode, notify = 0)` — the client's mode moves, nothing is sent back.
    pub fn apply_server_combat_mode(&mut self, mode: ac_combat::CombatMode) -> ModeRequest {
        self.combat.set_combat_mode(mode, false, true)
    }

    /// `ClientCombatSystem::UseTime`'s deferred stance (§6.11.2 step 4): once the player is
    /// ready for the pending mode, `SetCombatMode(pending, true)`. `ready` answers for a mode.
    pub fn combat_mode_use_time(&mut self, ready: &dyn Fn(ac_combat::CombatMode) -> bool) -> Step {
        let Some(mode) = self.combat.pending_combat_mode() else {
            return Step::default();
        };
        match self.combat.use_time(ready(mode)) {
            Some(a) => self.send_action(&ac_proto::outbound::ActionPayload::Combat(a)),
            None => Step::default(),
        }
    }

    /// Send one `CM_Combat` action verbatim — `0x01B7 CancelAttack` and
    /// `0x01BF QueryHealth` have no gate of their own (§3.9.5/§3.9.6).
    pub fn send_combat_action(&mut self, action: &CombatAction) -> Step {
        self.send_action(&ac_proto::outbound::ActionPayload::Combat(*action))
    }

    /// The spellbook quality as the server has described it (§3.10.7).
    pub fn spellbook(&self) -> &Spellbook {
        &self.spellbook
    }

    /// The live enchantment registry (§3.11).
    pub fn enchantments(&self) -> &EnchantmentRegistry {
        &self.enchantments
    }

    /// `OnCooldown(_cooldown_id + 0x8000, &remaining)` on the player's registry (`ui/widgets.md`
    /// §4.2.1 (d), `types/appraisal.md` §3.13.2; item LK1) — an expired entry is removed.
    pub fn on_cooldown(&mut self, cooldown_id: i32, now: f64) -> Option<f64> {
        self.enchantments
            .on_cooldown((cooldown_id as u32).wrapping_add(0x8000), now)
    }

    /// The open-cast queue (§3.10.9). **Never a send gate** (§3.10.7).
    pub fn casts(&self) -> &CastModel {
        &self.casts
    }

    /// The keys §3.11.6.3 removals have taken out of the registry, and how many purges
    /// have run. See the field docs: this is what lets a caller tell "the server
    /// removed it" from "it vanished", which is §3.11.7's whole claim.
    pub fn enchantment_removals(&self) -> &std::collections::BTreeSet<u32> {
        &self.enchantment_removals
    }
    pub fn enchantment_purges(&self) -> u32 {
        self.enchantment_purges
    }

    /// `PropertyBool` **68 `SpellComponentsRequired`** off the player's own qualities
    /// (`messages-outbound.md` §3.10.4 point 2) — a *server-sent* bit, so a player
    /// whose blob does not carry it is one the server is not asking for components.
    pub const SPELL_COMPONENTS_REQUIRED: u32 = 68;

    /// The player's Infused augmentation `PropertyInt`s by `_school` − 1, absent = 0
    /// (`ui/augmentations.md` §2: the school switch of `GetAppropriateSpellFormula`).
    pub fn infused_augmentations(&self) -> [i32; 5] {
        let props = self.player_properties();
        std::array::from_fn(|i| {
            ac_magic::book::infused_augmentation(i as u32 + 1)
                .and_then(|p| props?.ints.get(&p).copied())
                .unwrap_or(0)
        })
    }

    /// Hand the session what `GetAppropriateSpellFormula` needs beyond its own state
    /// (`dat/spell.md` §3.9): the five school focus WCIDs (DAT `0x27000003` by school, index
    /// `_school` − 1) and the ACCOUNT name the session logged in with (arms 1 / 4 key on it).
    pub fn set_spell_formula_context(&mut self, focus_wcids: [u32; 5], account: &str) {
        self.focus_wcids = focus_wcids;
        self.account_hash = ac_magic::text::compute_hash(account.as_bytes());
    }

    /// `GetAppropriateSpellFormula`'s inputs off the player (`dat/spell.md` §3.9): arm 1's
    /// weenie object, arm 2's Infused values, arm 3's `MagicPackIsOwned` — a focus WCID on an
    /// object in the player's `_containersList` (the slots only; an id with no object is
    /// skipped) — and the account-name hash.
    pub fn formula_inputs(&self) -> ac_magic::book::FormulaInputs {
        let player = self.player_id.map(|p| p.0);
        let object_wcid = |gid: u32| self.objects().find(|o| o.gid.0 == gid).map(|o| o.wcid);
        let slots: Vec<u32> = player
            .and_then(|p| self.inventory().get(p))
            .map(|n| n.containers.clone())
            .unwrap_or_default();
        let focus_in_slot = std::array::from_fn(|i| {
            let focus = self.focus_wcids[i];
            focus != 0 && slots.iter().any(|&id| object_wcid(id) == Some(focus))
        });
        ac_magic::book::FormulaInputs {
            player_object: player.is_some_and(|p| object_wcid(p).is_some()),
            infused: self.infused_augmentations(),
            focus_in_slot,
            account_hash: self.account_hash,
        }
    }

    pub fn components_required(&self) -> bool {
        self.player_id
            .and_then(|p| self.qualities.get(p.0))
            .and_then(|o| {
                o.qualities
                    .base
                    .props
                    .bools
                    .get(&Session::SPELL_COMPONENTS_REQUIRED)
                    .copied()
            })
            .is_some_and(|v| v != 0)
    }

    /// `ClientMagicSystem::CastSpell` — decide, and send if the decision says to
    /// (`messages-outbound.md` §3.10.3/§3.10.4).
    ///
    /// `selected` is `ACCWeenieObject::selectedID`, which is **local**: nothing on the
    /// wire tells the client what is selected, so the caller supplies it. `held`
    /// answers "do I hold this component SCID?" and is the caller's because the
    /// SCID → WCID join lives in DAT-resident maps the client image does not contain
    /// (`types/enums.md` §7.3) — an honest gap, not a lookup this layer can do.
    ///
    /// There is **no cast gate** (§3.10.7): this never refuses because another cast is
    /// open, and a caller must not build one out of [`Session::casts`].
    pub fn cast(
        &mut self,
        book: &SpellBook,
        spell_id: u32,
        selected: Option<ObjectId>,
        held: &dyn Fn(u32) -> bool,
    ) -> (CastDecision, Step) {
        let caster = Caster {
            player: self.player_id,
            selected,
            selected_facts: selected.and_then(|s| self.spell_target_facts(s.raw())),
            components_required: self.components_required(),
            formula: self.formula_inputs(),
        };
        let decision = ac_magic::cast::decide(book, &caster, spell_id, held);
        let step = match decision {
            CastDecision::Send(action) => self.send_cast(action),
            CastDecision::Refuse(_) => Step::default(),
        };
        (decision, step)
    }

    /// [`Session::cast`]'s decision alone — nothing sent. The UI asks first because a cast
    /// that goes out stops the player BEFORE it (`FreeHandsAndCastSpell` opens with
    /// `MaybeStopCompletely`, `physics/movement.md` §3.9.1 (e) #5: the `MoveToState` precedes
    /// the cast on the wire), and the stop is the command interpreter's, not the session's.
    pub fn decide_cast(
        &self,
        book: &SpellBook,
        spell_id: u32,
        selected: Option<ObjectId>,
        held: &dyn Fn(u32) -> bool,
    ) -> CastDecision {
        let caster = Caster {
            player: self.player_id,
            selected,
            selected_facts: selected.and_then(|s| self.spell_target_facts(s.raw())),
            components_required: self.components_required(),
            formula: self.formula_inputs(),
        };
        ac_magic::cast::decide(book, &caster, spell_id, held)
    }

    /// The cast's send: [`Session::cast`]'s `Send` arm.
    pub fn send_cast(&mut self, action: ac_proto::magic::MagicAction) -> Step {
        let step = self.send_action(&ac_proto::outbound::ActionPayload::Magic(action));
        // The window opens on the **send**, like §3.9.7's attack gate and
        // unlike it in the one way that matters: it gates nothing.
        self.casts.note_sent(action);
        step
    }

    /// Send one `CM_Magic` action verbatim — `0x01A8 RemoveSpell` (§3.10.5), which is
    /// not a cast and opens no window.
    pub fn send_magic_action(&mut self, action: &ac_proto::magic::MagicAction) -> Step {
        let step = self.send_action(&ac_proto::outbound::ActionPayload::Magic(*action));
        self.casts.note_sent(*action);
        step
    }

    fn handle_item_answer(&mut self, m: &AnswerMessage, step: &mut Step) {
        // Item LC1: a KNOWN object's answer broadcasts `ServerSaysMoveItem`
        // (`ui/panels.md` §6.22.9), and `CPlayerSystem` hears it (§3.7.4.3). Of
        // the four, only `0x0022` names a non-zero container.
        let known_move = match &m.answer {
            ItemAnswer::ServerSaysContainId {
                item, container, ..
            } if self.inventory.is_created(*item) => Some((*item, *container)),
            _ => None,
        };
        // Item LT2 — `0x0052` naming the open ground object: its lists as they stand
        // BEFORE `StopViewingObjectContents` drops them (§6.26.6 item 8's order).
        let server_close = match &m.answer {
            ItemAnswer::CloseGroundContainer { container }
                if *container != 0 && *container == self.ground_object =>
            {
                let c = ac_types::ObjectId(*container);
                let contents: Vec<u32> = crate::items::pack_items(&self.inventory, c)
                    .into_iter()
                    .chain(crate::items::pack_containers(&self.inventory, c))
                    .collect();
                Some((*container, contents))
            }
            _ => None,
        };
        // …and `OnViewContents`' test, against the pending request as it stands before the
        // gate clears (§6.26.6 item 2).
        let contents_open = match &m.answer {
            ItemAnswer::ViewContents { container, .. }
                if *container != 0 && *container == self.requested_ground_object =>
            {
                let pickup = self
                    .pending_item_request
                    .as_ref()
                    .is_some_and(|p| p.object.0 == *container && p.ground_pickup);
                (!pickup).then_some(*container)
            }
            _ => None,
        };
        let outcome = self.inventory.apply_answer(m);
        // Item OL1 (§3.8.3): `0x0024`'s children and the object, queued — not destroyed.
        let queued = self.inventory.take_destruction_queue();
        if !queued.is_empty() {
            step.events.push(Event::DestructionQueued { ids: queued });
        }
        if let Some((item, container)) = known_move {
            self.login_complete_move_notice(item, container, step);
        }

        // §3.8.7: `0x01C7` moves the UI busy counter and touches no gate.
        if let ItemAnswer::UseDone { result } = &m.answer {
            self.use_busy = self.use_busy.saturating_sub(1);
            self.last_use_result = Some(*result);
            // …and a non-zero `result` is handed to `HandleFailureEvent` (§3.8.7, item CT1):
            // this shard carries a cast's refusal HERE (`0x400` for missing components),
            // not in a separate `0x028A` as retail does (§3.10.2).
            if let Some(received) = self.chat.receive_use_done(*result) {
                step.events.push(Event::Chat {
                    opcode: 0x01C7,
                    subject: m.header.map(|(iid, _)| iid),
                    event: None,
                    received,
                });
            }
            // §3.10.9: the same message is the **only** terminator a cast has, and it
            // is shared with §3.8's item uses — so it closes the oldest open cast, and
            // closes nothing when none is open. Never key "cast done" on the opcode.
            if let Some(closed) = self.casts.note_use_done(*result) {
                step.events.push(Event::CastClosed {
                    closed: Box::new(closed),
                });
            }
        }

        // §3.8.6 (item CT3): first `ServerSaysAttemptFailed(reason, 1)` — the head the
        // PENDING request selects, said of `prevRequestObjectID` when one is pending
        // (§3.8.4 point 3), else of the object on the wire.
        if let ItemAnswer::ServerSaveFailed { object, reason } = &m.answer {
            let (request, object) = match &self.pending_item_request {
                Some(p) if p.object.0 != 0 => (p.request, p.object.0),
                Some(p) => (p.request, *object),
                None => (0, *object),
            };
            step.events.push(Event::AttemptFailed {
                request,
                object,
                reason: *reason,
            });
        }
        // §3.8.6 (item CT2): `0x00A0`'s reason goes to `HandleFailureEvent` — except
        // the seven suppressed reasons, whose text the server sends itself.
        if let ItemAnswer::ServerSaveFailed { reason, .. } = &m.answer {
            if let Some(received) = self.chat.receive_save_failed(*reason) {
                step.events.push(Event::Chat {
                    opcode: 0x00A0,
                    subject: m.header.map(|(iid, _)| iid),
                    event: None,
                    received,
                });
            }
        }

        // §3.8.4's clearing rule, in the order the spec states it.
        let cleared = match &m.answer {
            // Point 3: the refusal ignores the object id on the wire when a request is
            // pending — it substitutes `prevRequestObjectID` — so it clears whatever
            // the client is waiting on. That is exactly why it works as the universal
            // refusal for all eight arming senders.
            ItemAnswer::ServerSaveFailed { .. } => {
                // The one prevRequest pair means the indiscriminate clear reaches a
                // pending SHOP event too (§3.15.6 arms the same slot) — which is how
                // a refused buy leaves the client able to act at all.
                self.pending_item_request.take().is_some()
            }
            _ => match m.answer.clears_for() {
                None => false,
                Some(id) => {
                    let pending = self.pending_item_request.as_ref();
                    let names_it = pending.map(|p| p.object.0) == Some(id);
                    // §3.8.4's last paragraph: a contents snapshot clears the gate only
                    // when the container it names is `requestedGroundObject`, and never
                    // cancels a pickup the client is still waiting on (items LT1 / LT2).
                    // `0x0052` records its response only when it names the open ground
                    // object (§3.8.3, `panels.md` §6.26.6 item 8).
                    let view_blocks = match &m.answer {
                        ItemAnswer::ViewContents { .. } => {
                            id != self.requested_ground_object
                                || pending.is_some_and(|p| p.ground_pickup)
                        }
                        ItemAnswer::CloseGroundContainer { .. } => server_close.is_none(),
                        _ => false,
                    };
                    // §3.8.3: a `0x0197` the stamper or the ceiling filtered never
                    // reaches `ServerSaysSetStackSize`, so it clears nothing.
                    if names_it && !view_blocks && outcome.clears_gate() {
                        self.pending_item_request = None;
                        true
                    } else {
                        false
                    }
                }
            },
        };

        // `ui/chat.md` §3.7: `0x02EB TransientString` is the chat band's error line
        // (type `0x1A`), rendered by the chat model like every other text.
        if let ItemAnswer::TransientString { text } = &m.answer {
            let received = self.chat.receive_transient(text);
            step.events.push(Event::Chat {
                opcode: m.answer.opcode(),
                subject: None,
                event: None,
                received,
            });
        }
        step.events.push(Event::ItemAnswer {
            answer: Box::new(m.answer.clone()),
            outcome,
            cleared_gate: cleared,
        });
        if let Some((container, contents)) = server_close {
            step.events.push(Event::GroundClosedByServer {
                container,
                contents,
            });
        }
        if let Some(container) = contents_open {
            step.events.push(Event::GroundContents { container });
        }
    }

    /// Clear the gate unconditionally — for a caller that has decided the request is
    /// dead (a run giving up). Retail has no such path; it exists so a test can report
    /// a stuck gate instead of blocking forever.
    pub fn abandon_item_request(&mut self) -> Option<PendingItemRequest> {
        self.pending_item_request.take()
    }

    /// Select `gid` from the character list and drive world entry (§3.7): the
    /// `0xF7C8` request goes out now if the DDD exchange is already complete (or
    /// never started), else as soon as it completes; `0xF657` follows the server's
    /// `0xF7DF` ready signal.
    pub fn select_character(&mut self, gid: ObjectId) -> Result<Step, SelectError> {
        let cs = self
            .character_set
            .as_ref()
            .ok_or(SelectError::NoCharacterSet)?;
        if !cs.characters.iter().any(|c| c.gid == gid) {
            return Err(SelectError::NoSuchCharacter);
        }
        if self.logon_conn().and_then(|c| c.send.as_ref()).is_none() {
            return Err(SelectError::NotConnected);
        }
        if self.enter != EnterPhase::Idle {
            return Err(SelectError::AlreadySelected);
        }
        self.enter = EnterPhase::Pending { gid };
        let mut step = Step::default();
        // Item FE3: the exchange is OPEN through states 1–3 (`net/session.md` §3.7: the
        // `0xF7C8` waits on the open exchange; a patching login holds it open past
        // `0xF7E7`). DDD complete, or the server never interrogated: request now.
        if matches!(self.ddd, DddPhase::Idle | DddPhase::Complete) {
            self.send_enter_request(&mut step);
        }
        Ok(step)
    }

    /// `gmCharGenMainUI::DoFinish`'s send (`messages-outbound.md` §3.22.2) —
    /// **create a character**. `0xF656` on the logon queue 4, carrying the
    /// account name from the `0xF658` that opened the session and the packed
    /// `ACCharGenResult`.
    ///
    /// **The PENDING latch is the CALLER's, not this method's** (§6.4): the
    /// screen writes PENDING into its own verification state before it calls,
    /// and that is the whole of what makes a second Finish a no-op while the
    /// first is outstanding. Putting the latch here would put it in the wrong
    /// object — the state a `0xF643` clears is the char-gen state's, and the
    /// screen owns that.
    ///
    /// The answer is [`Event::CharGenVerification`]; on `OK` the new
    /// character's gid arrives with it, but §6.5 does not enter the world on
    /// it — it waits for the next `CharacterSet` and matches the NAME.
    pub fn create_character(
        &mut self,
        result: &ac_proto::chargen::CharGenResult,
    ) -> Result<Step, SelectError> {
        let account = self
            .character_set
            .as_ref()
            .map(|cs| cs.account.clone())
            .ok_or(SelectError::NoCharacterSet)?;
        if self.logon_conn().and_then(|c| c.send.as_ref()).is_none() {
            return Err(SelectError::NotConnected);
        }
        let mut step = Step::default();
        let msg = ac_proto::chargen::char_gen_result(&account, result);
        self.send_blob(QUEUE_LOGON, &msg, "CharGenResult", &mut step);
        Ok(step)
    }

    /// `CPlayerSystem::DeleteCharacter` (`messages-outbound.md` §3.22.3) —
    /// `0xF655` on the logon queue 4, **by SLOT**.
    ///
    /// The gid→slot conversion is here rather than at the caller because the
    /// slot is an index into *this* session's character set and §3.22.3 is
    /// explicit that `CharacterSet::GetSlot` refuses a −1. The server's ack is
    /// four bytes and names nothing (`messages-inbound.md` §3.21.2), so the
    /// slot the caller must remember to clear is returned here — a client that
    /// waits to be told which character went will hang.
    pub fn delete_character(&mut self, gid: ObjectId) -> Result<(Step, i32), SelectError> {
        let cs = self
            .character_set
            .as_ref()
            .ok_or(SelectError::NoCharacterSet)?;
        let slot = cs
            .characters
            .iter()
            .position(|c| c.gid == gid)
            .ok_or(SelectError::NoSuchCharacter)? as i32;
        let account = cs.account.clone();
        if self.logon_conn().and_then(|c| c.send.as_ref()).is_none() {
            return Err(SelectError::NotConnected);
        }
        let mut step = Step::default();
        let msg = ac_proto::chargen::delete_character(&account, slot);
        self.send_blob(QUEUE_LOGON, &msg, "CharacterDelete", &mut step);
        // §3.21.2's ack names nothing, so the slot is recorded HERE and the
        // ack clears the row at it.
        self.deleting = Some(slot);
        Ok((step, slot))
    }

    /// `CPlayerSystem::RestoreCharacter` (`messages-outbound.md` §3.22.4) —
    /// `0xF7D9` on the **control queue 2**, by GID.
    ///
    /// **The odd one out in its own band**, and the queue is the whole of why
    /// this is a separate method rather than an argument: §3.22.1 checked
    /// image-wide in both builds that no sender in the band reaches both queue
    /// assigners. Restore is the *admin* message — there is no non-admin
    /// restore — and it carries two strings the client always leaves empty.
    ///
    /// **No membership check is made against `characters`** — §3.22.4's message
    /// carries a gid and nothing else, and a client that refused to send one
    /// for a row it could not find would refuse the only case that exists.
    ///
    /// What it *does* do is record the row's slot, when there is one, because
    /// the answer needs it: `messages-inbound.md` §3.21.1's code-1 arm unpacks
    /// the returned identity **over the identity at the char-gen slot** rather
    /// than appending it, and §5.3's `SelectCharacter` is what put the selected
    /// row's slot there. A pending-delete character is an entry of the **live**
    /// list carrying a non-zero `secondsGreyedOut` — that is what `delSet_` not
    /// being iterated (§5.3 step 4) makes a greyed *row* out of — so the slot is
    /// its index in `characters`, the same index `delete_character` computes.
    pub fn restore_character(&mut self, gid: ObjectId) -> Result<Step, SelectError> {
        if self.logon_conn().and_then(|c| c.send.as_ref()).is_none() {
            return Err(SelectError::NotConnected);
        }
        self.restoring = self
            .character_set
            .as_ref()
            .and_then(|cs| cs.characters.iter().position(|c| c.gid == gid));
        let mut step = Step::default();
        let msg = ac_proto::chargen::admin_restore_character(gid);
        self.send_blob(QUEUE_CONTROL, &msg, "AdminRestoreCharacter", &mut step);
        Ok(step)
    }

    /// `CPlayerSystem::LogOffCharacter` / `Proto_UI::LogOffCharacter`
    /// (`messages-outbound.md` §3.22.5) — leave the WORLD for the character
    /// list. Eight bytes on the logon queue 4, carrying the local player object.
    ///
    /// **This is not [`Session::logoff`]**, and the two are not
    /// interchangeable: `logoff` is `session.md` §3.8's transport LogOff, which
    /// tears every connection down and ends the process's conversation with the
    /// server. This one is a game message on a live connection — the server
    /// answers `0xF653` ([`Event::ExecuteLogOff`]) and then a fresh `0xF658`,
    /// which is what `ui/frontend.md` §3.4's `gmGamePlayUI::Update` edge bounces
    /// on. A client that sent the transport form here would have nothing left to
    /// receive the character list on.
    ///
    /// The entry phase is reset so a later selection can enter again.
    pub fn log_off_character(&mut self) -> Step {
        let mut step = Step::default();
        let msg = enter::log_off_character(self.player_id);
        self.send_blob(QUEUE_LOGON, &msg, "LogOffCharacter", &mut step);
        self.enter = EnterPhase::Idle;
        step
    }

    /// Is a `0xF655` outstanding? §3.21.2's ack is the only thing that clears
    /// it, so a caller waiting on this waits for the answer itself rather than
    /// for a delay that hopes to outlast it.
    pub fn delete_outstanding(&self) -> bool {
        self.deleting.is_some()
    }

    /// Is a `0xF7D9` outstanding? The same shape as [`Session::delete_outstanding`]
    /// and for the same reason: `0xF643` is the only thing that clears it, so a
    /// caller waiting on this waits for the answer and not for a delay.
    ///
    /// It answers `false` for a restore sent on a row that was not in the live
    /// list, because there was no slot to record — the send still went out.
    pub fn restore_outstanding(&self) -> bool {
        self.restoring.is_some()
    }

    /// **The character has left the world** — forget everything the world
    /// session created, so the next entry starts from nothing.
    ///
    /// Its one caller is the `ui/frontend.md` §3.4 edge: a fresh `0xF658`
    /// arriving while in-world is the server saying the character is out (ACE's
    /// own log puts its `[LOGOUT]` before the set), and that is the same event
    /// that bounces the client to `gmCharacterManagementUI`. Retail does not
    /// need this method because retail *destroys* `gmGamePlayUI` and everything
    /// under it at §3.2 step 2; this client destroys its [`App`] there but
    /// carries the `Session` across, so the world-side state has to be cleared
    /// by hand or it is simply carried too.
    ///
    /// Not clearing it is roadmap **A2.1d**, and it was two visible bugs at
    /// once. [`Self::in_world`] is `player_created && player_position`, neither
    /// of which was ever written back to its initial value, so it stayed **true
    /// forever after the first entry** — the selection screen polled it and
    /// re-queued GAMEPLAY on the very tick it was built, and the world came
    /// back with nothing pressed. And the stale [`Self::player_id`] then went
    /// out on the *next* `0xF653` naming a character the shard had already
    /// removed, which is why the second log-off was answered by silence.
    ///
    /// **What it deliberately does NOT touch**, because none of it belongs to
    /// the world session: the two connections and their reassembler/blob-id
    /// state (`0xF653` is a game message on a live link, `session.md` §3.8), the
    /// character set and world name (the screen it is going back to reads both),
    /// the DDD phase (answered once per connection, not per character) and the
    /// `XP_TABLE` the caller handed in. The connections and `eventCounter_` are
    /// [`Self::exit_world_disconnect`]'s.
    pub fn leave_world(&mut self) {
        // The entry progression, and the player the world admitted.
        self.enter = EnterPhase::Idle;
        // Item LF4: the next world's HUD is up before its body — the chat cut must not read
        // this world's listener until the new body writes one.
        self.listener = None;
        // `CPlayerSystem::ExecuteLogOff` (§3.22.5.1 step 9) clears
        // `initialLoginComplete`, which is what makes a character that returns to
        // the world re-run the once-per-arrival side effects — and, here, what
        // re-arms the `0x01A1` refusal for the next stay.
        self.initial_login_complete = false;
        self.send_login_complete_pending = false;
        // Item LC1: `OnEndCharacterSession` → `CPlayerSystem::Begin` re-arms the
        // retry and `InitializePlayer` for the next character session.
        self.all_contained_objects_received = false;
        self.player_initialized = false;
        self.arrival_pending = false;
        self.teleport_pending = false;
        self.position_update_complete = false;
        self.player_id = None;
        self.player_position = None;
        self.player_created = false;
        self.player_timestamps = [0; 9];
        self.player_description = None;
        // Everything the q10 create stream built.
        // Item MO1: cleared through the directory's write path (its revision moves,
        // never rewinds — the inventory tree below starts a fresh counter).
        self.objects.clear();
        // Item LF3 — `SmartBox::Reset` → `DestroyObjects` (§3.6.5.3 item 3a): no counter
        // survives into the next world entry. Item FX6 (A·R425's one law): nor does a stub's
        // `netblob_list` — the stubs are objects of the table `DestroyObjects` frees.
        self.print_ordering_held_at_log_out();
        self.ts_recv.clear();
        self.stub_queue.clear();
        // Item FX6: the `0x0021`s the gameplay screen's friends panel had not drained go
        // with that screen (`ui/panels.md` §6.30; FR1's map row 23 — the queue feeds the
        // panel, and the panel is the gameplay UI's).
        self.friends_updates.clear();
        self.wire_placement = BTreeMap::new();
        self.inventory = InventoryModel::new(0);
        // Item IM1: the DAT's holding-location lookup survives the reset.
        self.inventory.accept_holding_location = self.holding_policy.clone();
        self.qualities = ObjectRegistry::new(0);
        // The gameplay models, each fed only by messages about a character that
        // is in the world.
        self.combat = CombatModel::new(None);
        self.spellbook = Spellbook::new();
        self.enchantments.clear();
        self.casts = CastModel::new();
        self.enchantment_removals = std::collections::BTreeSet::new();
        self.enchantment_purges = 0;
        self.sheet = CharacterSheet::new();
        self.advancement = Advancement::new();
        self.chat = ChatModel::default();
        self.fellowship = FellowshipModel::default();
        self.allegiance = AllegianceModel::default();
        self.vendor = VendorModel::new();
        self.trade_window = None;
        self.interactions = Interactions::new();
        // The two send gates and the use counter: nothing can still be owed an
        // answer once there is no character to answer about.
        self.pending_item_request = None;
        self.use_busy = 0;
        self.last_use_result = None;
    }

    fn send_enter_request(&mut self, step: &mut Step) {
        if let EnterPhase::Pending { gid } = self.enter {
            // Item EW1 — `ui/frontend.md` §6.3, `LogOnCharacter`'s cold arm:
            // `ClientNet::ExitWorldDisconnect()` then `Proto_UI::SendEnterWorldRequest()`.
            self.exit_world_disconnect();
            self.send_blob(
                QUEUE_LOGON,
                &enter::enter_world_request(),
                "CharacterEnterWorldRequest",
                step,
            );
            self.enter = EnterPhase::Requested { gid };
        }
    }

    /// `CCommunicationSystem::CSendToTurbineRoomByID(room, text, blob, blob)`
    /// (`ui/chat.md` §1.11 step 5, `messages-outbound.md` §3.12.11): the DLL's
    /// *SendToRoomByID* request — the next context id, `{3, 2, 1, 0, 0, 0, 0}` +
    /// `{context, 2, 2, room, text, 12, {own id, 0, chat_type}}` — wrapped by
    /// `CChatEvent::CreateForSend` as `{u32 0xF7DE, u32 L, frame}` on **queue 4**. One
    /// line = one message. `false` (nothing sent) when there is no chat client to hand
    /// it to: no player id yet, or no logon channel.
    pub fn send_turbine_chat(&mut self, room: u32, text: &str, chat_type: u32) -> (Step, bool) {
        let mut step = Step::default();
        let Some(own) = self.player_id else {
            return (step, false);
        };
        if self.logon_conn().and_then(|c| c.send.as_ref()).is_none() {
            return (step, false);
        }
        let (_, frame) = self
            .turbine
            .send_to_room_by_id(room, text, own.0, chat_type);
        let mut msg = Vec::with_capacity(8 + frame.len());
        msg.extend_from_slice(&ac_proto::turbinechat::OPCODE.to_le_bytes());
        msg.extend_from_slice(&(frame.len() as u32).to_le_bytes());
        msg.extend_from_slice(&frame);
        self.send_blob(QUEUE_LOGON, &msg, "TurbineChat", &mut step);
        (step, true)
    }

    /// One inbound `0xF7DE` through IChatClient `+0x0C`'s dispatch
    /// (`messages-inbound.md` §3.13.12.2): EVENT 1/1 → `OnSendToRoom` (§3.9); RESPONSE
    /// 5/1, 5/2 → the pending request completed, a failure line only on `hresult ≠ 0`;
    /// everything else dropped with nothing done.
    fn handle_turbine(&mut self, m: &ac_proto::turbinechat::Inbound, step: &mut Step) {
        use ac_proto::turbinechat::Inbound;
        let received = match m {
            Inbound::SendToRoom { event, .. } => self.chat.receive_turbine(event),
            Inbound::Response {
                dispatch, response, ..
            } => match self.turbine.complete(*dispatch, response) {
                Some(scroll) => Received::Line(Box::new(ac_social::ChatLine::from_scroll(scroll))),
                None => return,
            },
            Inbound::Ignored { .. } => return,
        };
        step.events.push(Event::Chat {
            opcode: ac_proto::turbinechat::OPCODE,
            subject: None,
            event: None,
            received,
        });
    }

    /// **`Proto_UI::SendBlob`** (`net/fragments.md` §3.7.1 *The recipient, exactly*, A·R507;
    /// item ALLEG2): fragment + packetize one reliable blob and queue the sealed datagrams on
    /// the connection picked **at send time** from the two ids — queues 4 / 5 / 8 take
    /// `logonRecID_`, every other queue (3, every GameAction, included) `currServerRecID_`
    /// (`session.md` §3.3). `NetBlob::Send` refuses at once when `currServerRecID_` is 0, and
    /// `PacketController::SendBlob` when the id's slot is empty; nothing tests whether the
    /// player is in the world. After `ExecuteLogOff` (`currServerRecID_ := logonRecID_`) a
    /// GameAction rides the logon connection; after `LogOffServer` (both 0) it is dropped.
    fn send_blob(&mut self, queue_id: u16, data: &[u8], what: &'static str, step: &mut Step) {
        if self.curr_rec_id == 0 {
            return;
        }
        let rec_id = match queue_id {
            4 | 5 | 8 => self.logon_rec_id,
            _ => self.curr_rec_id,
        };
        let c = &mut self.receivers[rec_id as usize];
        if !c.may_send() {
            return; // an empty slot; state 6 / 7: §3.2's silence
        }
        // [DERIVED — `net/session.md` §3.2 (item NG5): a data packet's riders take the clocks of the
        // latest `process_connections` pass (every queue, one body).]
        let riders = take_held(c, self.net_cur_time, self.net_local_time);
        let Some(ch) = c.send.as_mut() else {
            return;
        };
        // EmptyBlob/TooLarge cannot happen for these fixed messages.
        if let Ok(packets) = ch.send_blob_riding(&mut self.blob_ids, queue_id, data, riders) {
            let server = c.server;
            for p in packets {
                step.push_send(server, p.encode(), what);
            }
        }
    }

    /// Process one received datagram from `from`, returning datagrams to send and
    /// events observed. Unparseable datagrams yield an empty step (the retail client
    /// silently drops them).
    pub fn on_datagram(&mut self, datagram: &[u8], from: SocketAddr) -> Step {
        let mut step = self.on_datagram_body(datagram, from);
        // Item EW1: a `LogOffServer` a removal ran while handling it (U144).
        step.send.append(&mut self.log_off_out);
        step
    }

    /// **Item CRP1** — one reassembled blob straight into the dispatch (`handle_blob`), as
    /// [`Self::on_datagram`] hands each one after the transport: `xtask corpus-replay`'s Tier A
    /// feeds the corpus's messages here with no connection. Not a game path.
    #[doc(hidden)]
    pub fn feed_blob(&mut self, queue_id: u16, blob: &[u8]) -> Step {
        let mut step = Step::default();
        self.handle_blob(queue_id, blob, &mut step);
        step.send.append(&mut self.log_off_out);
        step
    }

    fn on_datagram_body(&mut self, datagram: &[u8], from: SocketAddr) -> Step {
        let quiet = self.quiet;
        let mut step = Step::default();
        let Ok(pkt) = SessionPacket::parse(datagram) else {
            return step;
        };
        // `ClientNet::VerifyHeader` (`session.md` §3.2's receiver slot law,
        // `transport.md` §3.9), then `SharedNet::ProcessPacket` binds the slot the
        // header's `recID_` names (§3.3). `None` = an empty slot (a seq-0 datagram:
        // the ConnectRequest itself, or a pre-connection error).
        let bound = match self.verify_header(&pkt.header, from) {
            Ok(bound) => bound,
            Err(arm) => {
                say!(
                    quiet,
                    "drop (net): VerifyHeader {arm} — recID {} seq {} iteration {} from {from}",
                    pkt.header.rec_id,
                    pkt.header.seq_id,
                    pkt.header.iteration
                );
                return step;
            }
        };

        // Item TW1 — `net/transport.md` §3.9: `ProcessPacket`'s sequence gate — a `seqID_` 0
        // datagram with flag 0x02 (sequenced) is rejected, ahead of `ProcessNewSeqNum`.
        if pkt.header.seq_id == 0
            && pkt.header.flags & ac_net::frame::flags::ENCRYPTED_CHECKSUM != 0
        {
            say!(
                quiet,
                "drop (net): ProcessPacket seqID 0 with flag 0x02 — recID {} from {from}",
                pkt.header.rec_id
            );
            return step;
        }

        // [DERIVED — `net/transport.md` §3.9 (item NK1): the checksum verify runs BEFORE the
        // classification, so a failed datagram adds no gap ids; retail's order is not stated.]
        // Inbound checksum VERIFY (WE·C1 / crypto.md §3.6): a sequenced packet's
        // checksum is XOR-encrypted with the server→client keystream word for its
        // seqID. Verify once the keys exist (they arrive in the same ConnectRequest
        // that starts sequenced traffic); drop on mismatch or an exhausted key
        // (a retransmit below the released floor is a duplicate).
        if let (Some(conn), true) = (
            bound,
            pkt.header.flags & ac_net::frame::flags::ENCRYPTED_CHECKSUM != 0,
        ) {
            if let Some(keys) = self.conn_mut(conn).and_then(|c| c.recv_keys.as_mut()) {
                let ok = keys
                    .key_for(pkt.header.seq_id)
                    .is_some_and(|k| pkt.verify_checksum(Some(k)));
                if !ok {
                    step.events.push(Event::ChecksumMismatch {
                        conn,
                        seq_id: pkt.header.seq_id,
                    });
                    return step;
                }
            }
        }

        // `ProcessNewSeqNum` (`transport.md` §3.8 / §3.9, item NK1) for a sequenced
        // (flag 0x02) datagram: a newer id records every id in the gap as NAKed (their
        // keys were pre-drawn by the verify above) and advances `highestIDReceived_`; a
        // retransmit of a NAKed id leaves the set and is processed; a duplicate, an id
        // more than 0x7FFF ahead, or a gap past the 40000-id cap is refused.
        // [DERIVED — `net/transport.md` §3.9 (item NK1): the set is kept over flag-0x02 datagrams only
        // (§3.9 says any non-zero `seqID_`; an unsequenced reuse would read as a duplicate).]
        if let (Some(conn), true) = (
            bound,
            pkt.header.flags & ac_net::frame::flags::ENCRYPTED_CHECKSUM != 0,
        ) {
            if let Some(c) = self.conn_mut(conn) {
                match c.recv.accept(pkt.header.seq_id) {
                    RecvDisposition::New { .. }
                    | RecvDisposition::Retransmit
                    | RecvDisposition::Unsequenced => {}
                    refused => {
                        say!(quiet,
                            "drop (net): ProcessNewSeqNum {refused:?} — {conn:?} seq {} (highest {})",
                            pkt.header.seq_id,
                            c.recv.highest()
                        );
                        return step;
                    }
                }
            }
        }

        // `SharedNet::ProcessPacket`'s Flow report (`transport.md` §3.8, A·R396; item FL1),
        // for every accepted datagram, on the slot `recID_` names: a newer server
        // `interval_` (or a slot with none yet) runs `ProcessNewRemoteInterval` — a Flow for
        // the interval that is ENDING (none for the slot's first), then the new interval
        // stored and the counter zeroed — and then this datagram's `datalen_ + 20` is
        // counted. The interval gates nothing else: every header below is processed.
        self.count_received(&pkt.header, &mut step);

        // `ClientNet::HandleTimeSynch` (`render/sky.md` §3.8): the verified
        // datagram's TimeSync double, for the driver's `Timer::set_time`.
        if let Some(time) = pkt.time_sync {
            self.handle_time_synch_speedhack(pkt.header.rec_id, time);
            step.events.push(Event::TimeSync { time });
        }

        for header in &pkt.session {
            self.handle_session_header(bound, &pkt.header, from, header, &mut step);
        }

        // **Item NW2 — `m_LocalTimeLastGotData`** (`session.md` §3.2, A·R410):
        // `SharedNet::ProcessPacket` stamps it after the interval step and the optional
        // headers (whatever they did), before the fragments — every datagram that passed the
        // header, sequence and checksum checks above. The ConnectRequest that fills a slot
        // stamps it (the fill runs inside the optional headers).
        let local = self.net_local_time;
        if let Some(c) = self
            .receivers
            .get_mut(pkt.header.rec_id as usize)
            .filter(|c| c.established())
        {
            c.last_got_data = Some(local);
        }

        // `ClientNet::ProcessPacket` (`session.md` §3.2): the first accepted packet
        // without the ConnectRequest flag while the slot is in state 4 (ConnectResponse
        // sent) sets cs_Connected. No port is tested — which server port the packet
        // came from is never a condition (§3.2, A·R383). The same flip ends the
        // ConnectResponse retransmit (`process_connections`). An empty slot changes no state.
        if let Some((conn, c)) = bound.and_then(|b| self.conn_mut(b).map(|c| (b, c))) {
            // `HandleEmptyAck` (`transport.md` §3.8): ids the server can no longer
            // produce leave the set we are NAKing — stop asking.
            if let Some(ids) = pkt.reject_retransmit.as_ref() {
                c.recv.on_reject_retransmit(ids);
            }
            let connect_request = pkt.header.flags & ac_net::frame::flags::CONNECT_REQUEST != 0;
            if c.state == ConnectionState::ConnectionRequestAcked && !connect_request {
                c.state = ConnectionState::Connected;
                // §3.6 (A·R413, item NW3): `m_qwReferralCookie := 0` on the promotion.
                c.cookie = 0;
                say!(quiet,
                    "net: {conn:?} connected (cs_Connected, session.md §3.2) on a packet from port {} (the ConnectRequest's + 1 = {})",
                    from.port(),
                    c.server.port().wrapping_add(1)
                );
                step.events.push(Event::Connected { conn });
            }
            // §3.6 (A·R413, item NW3): …and on every packet accepted in state 5.
            if c.state == ConnectionState::Connected {
                c.cookie = 0;
            }
            // The server's cumulative ack: `HandlePak` → `RecipientData::QueueFlush` — the
            // sent-packet store is pruned at W6's `FlushSentPackets` (item FT9, `transport.md`
            // §3.8; `fragments.md` §3.7.3).
            let mut listed = false;
            if let Some(through) = pkt.ack_sequence {
                c.queued_flush = Some(match c.queued_flush {
                    Some(q) if q.wrapping_sub(through) < 0x8000_0000 => q,
                    _ => through,
                });
                listed = true;
            }
            // The server NAKing our sequenced packets: `ProcessNaks` → `EnqueueAcks` queues the
            // ids; W6's `TransmitAcks` resends them verbatim from the store, and the ids we no
            // longer hold become a RejectRetransmit (item FT9). None in state 6 / 7
            // (`session.md` §3.2, item FX1).
            if let (true, Some(ids)) = (c.may_send(), pkt.request_retransmit.as_ref()) {
                c.queued_resends.extend_from_slice(ids);
                listed = true;
            }
            // Enqueuing puts the recipient on `haveNaks_` (`transport.md` §3.8).
            if listed && !c.on_queue {
                c.on_queue = true;
                self.have_naks.push_back(pkt.header.rec_id);
            }
        }

        for frag in &pkt.fragments {
            // Item FT11: the fragments' `Timer::cur_time` (an accepted one stamps its
            // ephemeral stream's entry, `fragments.md` §3.6.1).
            self.reassembler.set_now(self.cur_time);
            match self.reassembler.accept(frag) {
                Ok(AcceptOutcome::Completed(blob)) => {
                    self.handle_blob(blob.queue_id, &blob.data, &mut step)
                }
                Ok(_) => {}
                Err(_) => {} // malformed fragment: drop, as retail does.
            }
        }

        step
    }

    /// `ProcessConnections` (`net/session.md` §3.2 / §3.3 / §3.6; items NG4, NG5), for
    /// every pass of the receive loop. `cur_time` / `local_time` are `Timer::cur_time` /
    /// `Timer::local_time` as the loop latched them; every timer here is the session's own,
    /// whatever cadence the caller runs at.
    ///
    /// - **`ProcessConnection`, per connection** (the established slots, in slot order):
    ///   in state 4 the ConnectResponse is re-sent to the ConnectRequest's port + 1 each
    ///   time [`HANDSHAKE_WAIT_FOR_CONNECTION_TIMEOUT`] has elapsed since the last send,
    ///   with no count (`ui/frontend.md` §3.6's connect table) — it ends on the packet
    ///   that sets cs_Connected in `on_datagram`; in states 5 and 6 `EnqueuePak` queues an
    ///   AckSequence every [`ACK_SEQUENCE_INTERVAL`] of `cur_time` (§3.2's periodic-sends
    ///   table); in state 6 (`cs_DisconnectReceived`) the slot advances to 7
    ///   (`cs_DisconnectSent`) and is removed (`RemoveConnection`). The 2 s link-status
    ///   snapshot sends no packet (§3.2, A·R393) and is not here.
    /// - **The flow queue, per connection** (a serviced slot): every
    ///   whole [`LOCAL_INTERVAL_SECS`] step of `local_time` elapsed the local interval
    ///   advances one (`IncrementLocalInterval`); once per call, decided on the value before
    ///   the add (A·R397), the [`TIME_SYNC_INTERVALS`] period queues the TimeSync +
    ///   EchoRequest pair, held for the next Ack or data packet, and the [`ICMD_INTERVALS`]
    ///   period sends the ICmdCommand at once, alone, to the connection's port + 1.
    /// - **`ProcessReferralQueue`**: each entry whose WorldLoginRequest went out
    ///   `HANDSHAKE_WAIT_FOR_CONNECTION_TIMEOUT` ago is re-sent to its `ServerAddr` and
    ///   `nAuthsSent` bumped, until the fill on its `idServer` slot removes it.
    pub fn process_connections(&mut self, cur_time: f64, local_time: f64) -> Vec<Outbound> {
        // Item FT9: a loop with no retail frame of its own (the unattended entry, the headless
        // binary, the probes' pumps) runs the walk and W6 together, so what the walk queued
        // goes out in the same call. A frame-driven caller runs the walk, W5, then
        // [`Self::packet_controller_use_time`] at W6's row.
        let mut out = self.process_connections_until(cur_time, local_time, &|| false);
        out.extend(self.packet_controller_use_time(cur_time, local_time));
        out
    }

    /// **Item FT5** — [`Self::process_connections`] as `ClientNet::ProcessConnections` runs it
    /// inside `SharedNet::UseTime` (`physics/frame.md` §3.7 W4): **the referral queue first,
    /// then the connection list** ([`Session`]'s live slots, not the 256), each node under
    /// the read's budget — `spent()` true stops the walk before the next connection.
    pub fn process_connections_until(
        &mut self,
        cur_time: f64,
        local_time: f64,
        spent: &dyn Fn() -> bool,
    ) -> Vec<Outbound> {
        self.net_cur_time = cur_time;
        self.net_local_time = local_time;
        let ts = local_time;
        let mut out = Vec::new();
        self.process_referral_queue(ts, &mut out);
        for rec in self.live_slots.clone() {
            if spent() {
                break;
            }
            let rec = rec as usize;
            let c = &mut self.receivers[rec];
            if !c.established() {
                continue;
            }
            // Item FT9: the flow queue's own work (`IncrementLocalInterval`, the TimeSync /
            // ICmdCommand periods) is `FlowQueue::Empty`'s, at W6 — not here.
            match c.state {
                ConnectionState::ConnectionRequestAcked => {
                    let Some(to) = c.connect_ack_to else {
                        continue;
                    };
                    match c.connect_ack_at {
                        // The send in `on_datagram` happened since the last pass: its time.
                        // [DERIVED — `net/session.md` §3.2 (item NG2, declared TW1): the first
                        // ConnectResponse's retransmit clock starts on the NEXT pass, not at the send;
                        // where retail stamps the first send's time is not stated.]
                        None => c.connect_ack_at = Some(ts),
                        Some(at) if ts - at >= HANDSHAKE_WAIT_FOR_CONNECTION_TIMEOUT => {
                            say!(self.quiet,
                                "net: ConnectResponse re-sent to {to} ({:.3} s since the last; slot {rec} state 4, session.md §3.2)",
                                ts - at
                            );
                            out.push(Outbound {
                                to,
                                datagram: session::build_connect_response(
                                    c.cookie,
                                    c.net_id,
                                    c.iteration,
                                ),
                                what: "ConnectResponse(retransmit)",
                            });
                            c.connect_ack_at = Some(ts);
                        }
                        Some(_) => {}
                    }
                }
                ConnectionState::Connected => {
                    // Item FT9: `EnqueuePak` / `EnqueueNaks` QUEUE the header and put the
                    // recipient on `haveNaks_` (`transport.md` §3.8); W6 sends it.
                    if enqueue_pak(c, cur_time) && !c.on_queue {
                        c.on_queue = true;
                        self.have_naks.push_back(rec as u16);
                    }
                }
                // **Item NW1 — the state-6 tick, in its order** (`net/session.md` §3.2 / §3.8,
                // A·R401). `FlowQueue::Empty` enqueues the client's own Disconnect
                // `{mask 0x200000, m_Flags 2, NetError {0, 0}}` when the recipient is in state 6
                // and no packet is waiting (or the state is 10 s old): a packet of its own,
                // SEQUENCED with an encrypted checksum (header `0x00200002`). This client builds
                // and sends every packet on the spot, so nothing is ever waiting and the
                // `{0, 0}` goes on the first state-6 pass. Its send puts the recipient in 7, and
                // `ProcessConnection` advances the slot to 7. The Ack step the state-6 arm falls
                // into after the advance queues what never leaves before `RemoveConnection`
                // (no client packet follows a `{0, 0}` in the corpus) — so nothing more is
                // sent. The state-7 arm removes the slot on the next pass — and, for the logon /
                // current server's slot, `RemoveConnection` runs `LogOffServer` (§3.8, item EW1).
                // **Item NW1 — the state-6 tick** (`net/session.md` §3.2 / §3.8, A·R401):
                // `FlowQueue::Empty` (W6, item FT9) sends the client's own Disconnect `{0, 0}`
                // for a recipient in state 6 — sequenced, the last packet on the connection —
                // and `ProcessConnection` advances the slot to 7 once it has gone; the state-7
                // arm removes the slot on the next pass (for the logon / current server's slot,
                // `RemoveConnection` runs `LogOffServer`, §3.8, item EW1).
                ConnectionState::DisconnectReceived => {
                    if c.disconnect_sent {
                        c.state = ConnectionState::DisconnectSent;
                    } else if !c.on_queue {
                        c.on_queue = true;
                        self.have_naks.push_back(rec as u16);
                    }
                }
                ConnectionState::DisconnectSent => self.remove_connection(rec as u16),
                _ => {}
            }
            // **Item NW2 — the 140 s silence arm** (`session.md` §3.2, A·R410), at the end of
            // `ProcessConnection`: the stall guard `cur_time − lastDidUseTime_ < 140.0`, then
            // `local_time − m_LocalTimeLastGotData > 140.0` (both strict), then state < 6 →
            // state 6, as a received Disconnect does; the next pass sends the `{0, 0}`.
            // **Item NW3 — the re-queue** (`session.md` §3.6, A·R413): when the state BEFORE
            // that was 5, the slot's referral cookie is non-zero and `logOffSent_` is clear,
            // `HandleReferral({cookie, the slot's address, the slot's id})` — its arm 2 removes
            // the slot (no `{0, 0}`), then arm 4 / 5 queues the entry and sends at once.
            let last_did = self.last_did_use_time;
            let log_off_sent = self.log_off_sent.load(std::sync::atomic::Ordering::Relaxed);
            let c = &mut self.receivers[rec];
            if c.established()
                && cur_time - last_did < SILENCE_SECS
                && c.last_got_data
                    .is_some_and(|t| local_time - t > SILENCE_SECS)
                && (c.state as u32) < ConnectionState::DisconnectReceived as u32
            {
                say!(
                    self.quiet,
                    "net: slot {rec} silent for {:.2} s — state 6 (the 140 s arm, session.md §3.2)",
                    local_time - c.last_got_data.unwrap_or(local_time)
                );
                let was_connected = c.state == ConnectionState::Connected;
                c.state = ConnectionState::DisconnectReceived;
                if was_connected && c.cookie != 0 && !log_off_sent {
                    let (cookie, addr) = (c.cookie, c.server);
                    say!(
                        self.quiet,
                        "net: slot {rec} re-queued through HandleReferral (session.md §3.6)"
                    );
                    if let Some(o) = self.handle_referral(rec as u16, addr, cookie) {
                        self.net_events.push(Event::Referral { world: addr });
                        out.push(o);
                    }
                }
            }
        }
        // `SharedNet::UseTime` +0x73: last of all, this tick's entry `cur_time` (item NW2).
        self.last_did_use_time = cur_time;
        // Item EW1: a `LogOffServer` a removal ran this pass (U144).
        out.append(&mut self.log_off_out);
        out
    }

    /// **Item FT9 — `PacketController::UseTime`** (`physics/frame.md` §3.7 W6; `net/transport.md`
    /// §3.8), frame + due, after the connection walk and the logon queue:
    /// `CheckFlowControlTimers` pops every live recipient whose timer key is ≤ `cur_time`, puts
    /// it on `haveNaks_` once (`onQueue_`) and re-arms it [`FLOW_TIMER_SECS`] on; an empty
    /// `haveNaks_` returns at once; otherwise each listed recipient is popped (`onQueue_`
    /// cleared) and served by `RecipientData::UseTime`: `FlowQueue::Empty` builds and sends the
    /// queued headers' packets, then `FlushSentPackets` when an ack moved.
    /// [DERIVED — `physics/frame.md` §3.7 W6 (item FT9): a recipient's timer is unarmed until its
    /// first W6 (due at once) and re-armed from the pass's `cur_time`; the row says "0.5 s on".]
    pub fn packet_controller_use_time(&mut self, cur_time: f64, local_time: f64) -> Vec<Outbound> {
        self.net_cur_time = cur_time;
        self.net_local_time = local_time;
        let mut out = Vec::new();
        // `CheckFlowControlTimers`.
        for rec in self.live_slots.clone() {
            let c = &mut self.receivers[rec as usize];
            if c.flow_timer.is_some_and(|key| key > cur_time) {
                continue;
            }
            c.flow_timer = Some(cur_time + FLOW_TIMER_SECS);
            if !c.on_queue {
                c.on_queue = true;
                self.have_naks.push_back(rec);
            }
        }
        if self.have_naks.is_empty() {
            return out;
        }
        while let Some(rec) = self.have_naks.pop_front() {
            let c = &mut self.receivers[rec as usize];
            c.on_queue = false;
            if !c.established() {
                continue;
            }
            recipient_use_time(c, rec, cur_time, local_time, self.quiet, &mut out);
            // Item FT11 — `RecipientData::UseTime`'s tail call, ungated:
            // `Indicator::FlushTimedOutEphInfo` on the connection's receive table
            // (`fragments.md` §3.6.1, A·R445).
            // [DERIVED — `net/fragments.md` §3.6.1 (item FT11): retail keeps one receive table per
            // connection; this session has ONE reassembler for all its connections, so every
            // serviced recipient flushes the one table under its one `flushStamp_`.]
            self.reassembler.flush_timed_out_eph_info(cur_time);
        }
        out
    }

    /// `ClientNet::ProcessReferralQueue`, the first act of `ProcessConnections` (item FT5,
    /// `physics/frame.md` §3.7 W4): each entry's WorldLoginRequest re-send and the retry cap.
    fn process_referral_queue(&mut self, ts: f64, out: &mut Vec<Outbound>) {
        // [DERIVED — `net/session.md` §3.6 (item NG4): a new entry's first WorldLoginRequest is stamped
        // by this pass (the Referral arm has no clock); queued entries are re-sent only here; a re-send
        // bumps `nAuthsSent` like the first.]
        // **Item NW1 — the retry cap** (§3.6, A·R401): a due entry with
        // `280.0 / HANDSHAKE_WAIT_FOR_CONNECTION_TIMEOUT ≤ nAuthsSent` is dropped and
        // `Net_WorldConnectionError` raised — after the 841st send, on the next due tick.
        let mut capped = Vec::new();
        for e in &mut self.referral_queue {
            match e.sent_at {
                None => e.sent_at = Some(ts),
                Some(at)
                    if ts - at >= HANDSHAKE_WAIT_FOR_CONNECTION_TIMEOUT
                        && REFERRAL_RETRY_SPAN_SECS / HANDSHAKE_WAIT_FOR_CONNECTION_TIMEOUT
                            <= f64::from(e.auths_sent) =>
                {
                    capped.push(e.id_server);
                }
                Some(at) if ts - at >= HANDSHAKE_WAIT_FOR_CONNECTION_TIMEOUT => {
                    e.auths_sent += 1;
                    say!(self.quiet,
                        "net: WorldLoginRequest re-sent to {} for slot {} (nAuthsSent {}; session.md §3.6)",
                        e.server_addr, e.id_server, e.auths_sent
                    );
                    out.push(Outbound {
                        to: e.server_addr,
                        datagram: session::build_world_login_request(e.cookie),
                        what: "WorldLoginRequest(retry)",
                    });
                    e.sent_at = Some(ts);
                }
                Some(_) => {}
            }
        }
        for id in capped {
            say!(self.quiet,
                "net: WorldLoginRequest for slot {id} given up after {} sends — Net_WorldConnectionError (session.md §3.6)",
                self.referral_queue
                    .iter()
                    .find(|e| e.id_server == id)
                    .map_or(0, |e| e.auths_sent)
            );
            self.referral_queue.retain(|e| e.id_server != id);
            self.net_events.push(Event::WorldConnectionError);
        }
    }

    /// `ClientNet::HandleReferral` (`net/session.md` §3.6, A·R413; items NG4 / NW3), its arms
    /// in order: (1) `idServer ≥ 0x100` → nothing; (2) the slot in state 6 / 7 →
    /// `RemoveConnection` first; (3) the slot still live → only its `m_qwReferralCookie` is
    /// stored; (4) the queue already holds an entry for this `idServer` → nothing — the
    /// running entry keeps its cookie, address and `nAuthsSent`, nothing extra is sent;
    /// (5) a new entry, due at once: the WorldLoginRequest returned here goes out now
    /// (`nAuthsSent` 1; `process_connections` re-arms it). Once the 841 cap has dropped an
    /// entry, the next Referral for that id takes arm 5 afresh. Fed by a Referral packet and
    /// by the 140 s silence arm's re-queue.
    fn handle_referral(&mut self, id: u16, addr: SocketAddr, cookie: u64) -> Option<Outbound> {
        if id as usize >= RECEIVER_SLOTS {
            return None;
        }
        if matches!(
            self.receivers[id as usize].state,
            ConnectionState::DisconnectReceived | ConnectionState::DisconnectSent
        ) {
            self.remove_connection(id);
        }
        let slot = &mut self.receivers[id as usize];
        if slot.established() {
            slot.cookie = cookie;
            return None;
        }
        if self.referral_queue.iter().any(|e| e.id_server == id) {
            return None;
        }
        self.referral_queue.push(ReferralEntry {
            server_addr: addr,
            cookie,
            id_server: id,
            auths_sent: 1,
            sent_at: None,
        });
        say!(
            self.quiet,
            "net: Referral queued for slot {id} -> WorldLoginRequest to {addr}"
        );
        Some(Outbound {
            to: addr,
            datagram: session::build_world_login_request(cookie),
            what: "WorldLoginRequest",
        })
    }

    /// `RemoveConnection` (`session.md` §3.2 / §3.6 / §3.8): the slot's `ReceiverData::Clear`
    /// — no packet (not state 6's `{0, 0}`). Neither `logonRecID_` nor `currServerRecID_` is
    /// reset here. **Item EW1 (U144):** when the slot was the logon or current server's and
    /// `logOffSent_` is clear, `LogOffServer` ([`Self::logoff`]) follows — AFTER the slot is
    /// cleared, so its LogOff goes to every REMAINING connection, the lost one not among
    /// them (§3.6 "The re-queue itself": `DeleteRecipient`, unlink, `ReceiverData::Clear`,
    /// then `LogOffServer`; item FX4).
    fn remove_connection(&mut self, rec: u16) {
        // Item NW2: the removal is raised for the caller (`RecvNotice_ServerDied`'s trigger).
        let server_lost = rec == self.logon_rec_id || rec == self.curr_rec_id;
        self.net_events.push(Event::ConnectionRemoved {
            conn: Conn(rec),
            server_lost,
        });
        self.receivers[rec as usize].clear();
        // Item FT5: and leaves the connection list.
        self.live_slots.retain(|&r| r != rec);
        say!(
            self.quiet,
            "net: slot {rec} removed (RemoveConnection; logon/curr stay {}/{})",
            self.logon_rec_id,
            self.curr_rec_id
        );
        if server_lost && !self.log_off_sent.load(std::sync::atomic::Ordering::Relaxed) {
            let mut sent = self.logoff();
            self.log_off_out.append(&mut sent);
        }
    }

    /// **`ClientNet::LogOffServer`** (`session.md` §3.8 / §3.6, items EW1 / EW2): the LogOff
    /// (`0x8000`, zero payload) UNSEQUENCED to every open connection, `logOffSent_` set,
    /// `logonRecID_ := 0`, then `ExitWorldDisconnect` — which, with the logon id 0, removes
    /// every slot. Its callers: `RemoveConnection` (the logon / current server lost) and
    /// every `Client::Disconnect`-shaped exit of the app (item EW2). Sending this on exit
    /// makes ACE reap the session at once instead of holding it stale until its timeout.
    pub fn logoff(&mut self) -> Vec<Outbound> {
        let out = self.log_off_sends();
        say!(
            self.quiet,
            "net: LogOffServer — LogOff to {} connection(s) (session.md §3.8)",
            out.len()
        );
        // Item CI1: the quit is a log-out too — what the ordering gate still holds.
        self.print_ordering_held_at_log_out();
        // §3.8: the sends, then `logOffSent_ = true` (item NW3 reads it), then the logon id.
        self.log_off_sent
            .store(true, std::sync::atomic::Ordering::Relaxed);
        self.logon_rec_id = 0;
        self.exit_world_disconnect();
        out
    }

    /// **`ClientNet::ExitWorldDisconnect`** (`messages-outbound.md` §3.22.5.1 step 10,
    /// `session.md` §3.8; item EW1): `currServerRecID_ := logonRecID_`, `RemoveConnection` on
    /// every connection that is not the logon one, `Proto_UI::SetEventCounter(0)`. **No packet
    /// leaves.** (`fCurrentlyInGame_` and the world-switch history: this client keeps neither.)
    fn exit_world_disconnect(&mut self) {
        self.curr_rec_id = self.logon_rec_id;
        for rec in 0..RECEIVER_SLOTS as u16 {
            if rec != self.logon_rec_id && self.receivers[rec as usize].established() {
                self.remove_connection(rec);
            }
        }
        self.action_sequence = 0;
    }

    /// `CPlayerSystem::ExecuteLogOff`'s net half (`messages-outbound.md` §3.22.5.1 steps
    /// 9–10; items EW1, FX4): `ClientNet::ExitWorldDisconnect` — no packet. Reached by the
    /// server's `0xF653` and by `gmEpilogueUI`'s `LogOffCharacter(true)` (step 3).
    pub fn execute_log_off(&mut self) {
        self.exit_world_disconnect();
    }

    /// `LogOffServer`'s datagrams (`session.md` §3.8): a zero-length LogOff (0x8000) to
    /// every open connection, unsequenced, `recID = NetID`. It builds them and changes
    /// nothing — `logOffSent_` is written by [`Self::logoff`] alone, the one `LogOffServer`
    /// (item FX4: the live legs' watchdog builds its farewell here on every run, and a
    /// farewell that is never sent must not mark the session logged off).
    pub fn log_off_sends(&self) -> Vec<Outbound> {
        self.receivers
            .iter()
            .filter(|c| c.established())
            .map(|c| Outbound {
                to: c.server,
                datagram: session::build_logoff(c.net_id, c.iteration),
                what: "LogOff",
            })
            .collect()
    }

    /// The Flow report's receive half (`transport.md` §3.8, A·R396; item FL1), for one
    /// accepted datagram on the slot its `recID_` names: (1) when the slot has no interval
    /// yet or `interval_` is newer (16-bit serial compare), `ProcessNewRemoteInterval` —
    /// a Flow `{m_BytesReceived, the ENDING interval}` when the slot's interval is
    /// non-zero, then the interval := the packet's and the counter := 0; (2) the counter
    /// += `datalen_ + 20`, the whole datagram. The counter is never reset by the Flow's
    /// send. A Flow queued while one is held releases the held packet first.
    fn count_received(&mut self, h: &ac_net::ProtoHeader, step: &mut Step) {
        let (cur, local) = (self.net_cur_time, self.net_local_time);
        let c = &mut self.receivers[h.rec_id as usize];
        if c.remote_interval == 0
            || overflow_compare(h.interval, c.remote_interval) == std::cmp::Ordering::Greater
        {
            // [DERIVED — `net/transport.md` §3.8 (item FL1): no Flow is queued on a slot with no
            // recipient; the interval and counter still update. The spec says only "to that connection".]
            if c.remote_interval != 0 && c.may_send() {
                if c.held_flow.is_some() {
                    if let Some(out) = release_held(c, cur, local) {
                        step.push_send(out.to, out.datagram, out.what);
                    }
                }
                c.held_flow = Some((c.bytes_received, c.remote_interval));
                // Item FT9: an enqueued header lists its recipient (`transport.md` §3.8).
                if !c.on_queue {
                    c.on_queue = true;
                    self.have_naks.push_back(h.rec_id);
                }
            }
            c.remote_interval = h.interval;
            c.bytes_received = 0;
        }
        c.bytes_received = c
            .bytes_received
            .wrapping_add(u32::from(h.datalen) + ac_net::PROTO_HEADER_SIZE as u32);
    }

    /// `ClientNet::VerifyHeader` — `session.md` §3.2's receiver slot law, in its order:
    /// (1) `recID_ ≥ 0x100` → drop; (2) the slot is not established (`m_RecID == 0`) →
    /// accept iff `seqID_ == 0`; (3) established → the source IPv4 ADDRESS must equal
    /// the slot's (no port), then `OverflowCompare(iteration_)`: older → drop, newer →
    /// drop unless `header_ & 0x40000`, then `datalen_ ≤ 0xFFE0`. No connection state
    /// takes part. `Ok` carries the slot `ProcessPacket` binds (`None` = an empty slot);
    /// `Err` names the arm that dropped it.
    fn verify_header(
        &self,
        h: &ac_net::ProtoHeader,
        from: SocketAddr,
    ) -> Result<Option<Conn>, &'static str> {
        if h.rec_id as usize >= RECEIVER_SLOTS {
            return Err("arm 1 (recID >= 256)");
        }
        let c = &self.receivers[h.rec_id as usize];
        if !c.established() {
            return if h.seq_id == 0 {
                Ok(None)
            } else {
                Err("arm 2 (slot not established, seqID != 0)")
            };
        }
        if c.addr.map(|a| a.ip()) != Some(from.ip()) {
            return Err("arm 3 (source IPv4 address is not the slot's)");
        }
        match overflow_compare(h.iteration, c.iteration) {
            std::cmp::Ordering::Less => return Err("arm 3 (iteration older than the slot's)"),
            std::cmp::Ordering::Greater if h.flags & ac_net::frame::flags::CONNECT_REQUEST == 0 => {
                return Err("arm 3 (iteration newer, no ConnectRequest bit)")
            }
            _ => {}
        }
        if h.datalen > 0xFFE0 {
            return Err("arm 3 (datalen > 0xFFE0)");
        }
        Ok(Some(Conn(h.rec_id)))
    }

    fn handle_session_header(
        &mut self,
        bound: Option<Conn>,
        h: &ac_net::ProtoHeader,
        from: SocketAddr,
        header: &SessionHeader,
        step: &mut Step,
    ) {
        let (rec_id, iteration) = (h.rec_id, h.iteration);
        // The slot the datagram's `recID_` names — bound or empty (§3.3).
        let conn = bound.unwrap_or(Conn(rec_id));
        match header {
            SessionHeader::ConnectRequest(d) => {
                // `HandleConnectionRequest` (`session.md` §3.3): the ConnectRequest fills
                // the slot its OWN header `recID_` names — no first-free search, the
                // referral id not consulted.
                if bound.is_some() {
                    // A filled slot: the same iteration is ignored (no re-init, no ack
                    // from here); a newer one removes the slot first, then refills it.
                    let held = self.receivers[rec_id as usize].iteration;
                    if overflow_compare(iteration, held) != std::cmp::Ordering::Greater {
                        return;
                    }
                    self.remove_connection(rec_id);
                }
                let cookie = d.cookie;
                let net_id = d.net_id;
                let (outgoing_seed, incoming_seed) = (d.outgoing_seed, d.incoming_seed);
                // `ReceiverData::Init`: the slot written from the datagram.
                // `Init` writes the fields it names; the Flow counter (`m_BytesReceived`)
                // is not one of them, so this ConnectRequest's own bytes stay counted.
                let c = &mut self.receivers[rec_id as usize];
                let bytes_received = c.bytes_received;
                *c = ConnState::new();
                c.bytes_received = bytes_received;
                c.remote_interval = h.interval;
                c.rec_id = rec_id;
                c.addr = Some(from);
                // Item FT5: the slot joins the connection list (slot order).
                if let Err(at) = self.live_slots.binary_search(&rec_id) {
                    self.live_slots.insert(at, rec_id);
                }
                c.net_id = net_id as u16;
                c.iteration = iteration;
                // [DERIVED — `net/session.md` §3.3 (item NG4): `m_NakState := 2` has no field here; the fill
                // resets the NAK set and writes no NAK state.]
                c.recv = RecvState::new();
                // The two ISAAC seeds key the connection (crypto.md §3.1/§3.2):
                // OutgoingSeed = the server→client stream we verify,
                // IncomingSeed = the client→server stream we encrypt with.
                c.recv_keys = Some(KeySchedule::new(outgoing_seed));
                c.send = Some(SendChannel::new(incoming_seed, c.net_id, c.iteration));
                // The connection's `ClientFlowQueue` is built here: its local interval
                // (`CurLocalInterval_`, the client's `interval_`) starts at 1
                // (`transport.md` §3.4, A·R396).
                c.local_interval = 1;
                if let Some(ch) = c.send.as_mut() {
                    ch.interval = 1;
                }
                // `PacketController::AddRecipient(recID_, source sockaddr, …)`: every send
                // on this connection goes to the ConnectRequest's own source, address and
                // port as received (item NG4). The slot is linked into the connection list
                // by its `m_RecID` (`ConnState::established`).
                c.server = from;
                // `m_qwReferralCookie := qwCookie`; state 4.
                c.cookie = cookie;
                c.state = ConnectionState::ConnectionRequestAcked;
                // `SendConnectAck`: the ConnectResponse to the server's port + 1 (§3.1,
                // §3.5), recID = NetID, echoing the connection iteration.
                let dg = session::build_connect_response(cookie, c.net_id, c.iteration);
                let to = SocketAddr::new(from.ip(), from.port() + 1);
                c.connect_ack_to = Some(to);
                c.connect_ack_at = None;
                if self.logon_rec_id == 0 {
                    self.logon_rec_id = rec_id;
                    self.curr_rec_id = rec_id;
                }
                // The referral-queue entry whose `idServer == recID_` is removed: its
                // WorldLoginRequest retries end.
                self.referral_queue.retain(|e| e.id_server != rec_id);
                step.push_send(to, dg, "ConnectResponse");
                say!(
                    self.quiet,
                    "net: slot {rec_id} filled by ConnectRequest from {from} (logon/curr = {}/{})",
                    self.logon_rec_id,
                    self.curr_rec_id
                );
                step.events.push(Event::ConnectRequestReceived {
                    conn: Conn(rec_id),
                    net_id,
                });
            }
            SessionHeader::Referral(r) => {
                let world_addr = SocketAddr::new(IpAddr::from(r.addr.addr), r.addr.port);
                if let Some(out) = self.handle_referral(r.id_server, world_addr, r.cookie) {
                    step.push_send(out.to, out.datagram, out.what);
                    step.events.push(Event::Referral { world: world_addr });
                }
            }
            SessionHeader::ServerSwitch(sw) => {
                // `HandleServerSwitch` (§3.3): the current server := the switch
                // datagram's own `recID_`; a logon switch re-points both ids.
                self.curr_rec_id = rec_id;
                if sw.kind == session::SS_LOGON_SWITCH {
                    self.logon_rec_id = rec_id;
                }
                step.events.push(Event::ServerSwitch)
            }
            SessionHeader::Disconnect(e) => {
                // §3.2 / §3.8: the dispatch sets the slot to `cs_DisconnectReceived` (6);
                // `process_connections` sends the client's `{0, 0}`, advances it to 7 and removes
                // it on the next pass (item NW1).
                self.receivers[rec_id as usize].state = ConnectionState::DisconnectReceived;
                step.events.push(Event::Disconnect { conn, reason: *e })
            }
            SessionHeader::AuthError(e) => step.events.push(Event::AuthError(*e)),
            // C→S or informational inbound: nothing to do to reach character select.
            SessionHeader::ServerName(_)
            | SessionHeader::LogOff
            | SessionHeader::WorldLoginRequest(_)
            | SessionHeader::ConnectResponse(_)
            | SessionHeader::ICmd(_) => {}
        }
    }

    /// Route one reassembled blob by queue (inbound §3.2): q5 = the DDD band,
    /// q10 = the object dispatch, everything else = the login/event band (q9 —
    /// login messages arrive unwrapped, inbound §4).
    fn handle_blob(&mut self, queue_id: u16, blob: &[u8], step: &mut Step) {
        if let Some((opcode, inner)) = wire_key(blob).filter(|_| self.trace) {
            step.events.push(Event::Wire {
                queue_id,
                opcode,
                inner,
                len: blob.len(),
            });
        }
        match queue_id {
            QUEUE_DATABASE => match self.ddd_queue.as_mut() {
                Some(q) => q.push_back(blob.to_vec()),
                None => self.handle_ddd_blob(blob, step),
            },
            // Item FT5 — `physics/frame.md` §3.7 W9i: SmartBox's `in_queue`, drained after the
            // quantum ([`Session::smartbox_use_time`]).
            10 if self.frame_queues => self.object_queue.push_back(blob.to_vec()),
            10 => self.handle_object_blob(blob, step),
            // Item FT5 — W5: queue 4 is the logon event queue ([`Session::process_logon_event_queue`]).
            QUEUE_LOGON if self.frame_queues => self.logon_queue.push_back(blob.to_vec()),
            _ => match self.ui_queue_held.as_mut() {
                Some(held) => held.push((queue_id, blob.to_vec())),
                // Item FT5 — W1: `UIQueueManager::UseTime` drains it at the frame's head.
                None if self.frame_queues => self.ui_queue.push_back(blob.to_vec()),
                None => self.handle_ordering_for_blob(blob, step),
            },
        }
    }

    /// **Item FT5** — the caller drives retail's frame (`physics/frame.md` §3.7): from now on
    /// queue 9 waits for [`Self::ui_queue_use_time`] (W1), queue 4 for
    /// [`Self::process_logon_event_queue`] (W5) and queue 10 for [`Self::smartbox_use_time`]
    /// (W9i), none dispatched mid-read. The App and the front end call it.
    pub fn drive_by_frame(&mut self) {
        self.frame_queues = true;
    }

    /// **`UIQueueManager::UseTime`'s queue half** (`physics/frame.md` §3.7 W1, item FT5): every
    /// blob in the UI queue, in arrival order, through `HandleOrderingForBlob`. Nothing while
    /// the boot holds the queue (`KeepUIAlive` never drains it, §3.6.6 item 9).
    pub fn ui_queue_use_time(&mut self) -> Step {
        let mut step = Step::default();
        if self.ui_queue_held.is_some() {
            return step;
        }
        while let Some(blob) = self.ui_queue.pop_front() {
            self.handle_ordering_for_blob(&blob, &mut step);
        }
        step
    }

    /// **`Client::ProcessLogonEventQueue`** (`physics/frame.md` §3.7 W5, item FT5): every queued
    /// logon event; a `0xF7DE` (Turbine chat) is handed to the chat client (inbound §3.13.12),
    /// then released. Any other queue-4 blob is released unread.
    pub fn process_logon_event_queue(&mut self) -> Step {
        let mut step = Step::default();
        while let Some(blob) = self.logon_queue.pop_front() {
            if blob.get(..4) == Some(&ac_proto::turbinechat::OPCODE.to_le_bytes()[..]) {
                self.handle_login_blob(&blob, &mut step);
            }
        }
        step
    }

    /// **SmartBox's object-message drain** (`physics/frame.md` §3.7 W9i, item FT5): every queued
    /// queue-10 blob in arrival order, after the quantum — `IsReadyToDispatchEvent` ready →
    /// dispatch; not ready (no player yet) → `QueueNetBlob` parks it (the stub queue,
    /// [`Self::handle_object_blob`]'s own arm).
    pub fn smartbox_use_time(&mut self) -> Step {
        let mut step = Step::default();
        while let Some(blob) = self.object_queue.pop_front() {
            self.handle_object_blob(&blob, &mut step);
        }
        step
    }

    /// **Item LS2** — the front end's boot order (`ui/frontend.md` §3.6.6 items 8–9): the
    /// DDD band advances one blob per frame ([`Session::ddd_use_time`]) and the UI queue is
    /// held until [`Session::release_ui_queue`]. Called before the first datagram.
    pub fn hold_for_boot(&mut self) {
        self.ddd_queue = Some(std::collections::VecDeque::new());
        self.ui_queue_held = Some(Vec::new());
    }

    /// `CLCache::UseTime` (§3.6.5.1a): pop at most ONE queue-5 blob and run its arm.
    pub fn ddd_use_time(&mut self) -> Step {
        let mut step = Step::default();
        if let Some(blob) = self.ddd_queue.as_mut().and_then(|q| q.pop_front()) {
            self.handle_ddd_blob(&blob, &mut step);
        }
        step
    }

    /// **Item FE3** — `m_MissingIters` (§3.6.5.1a): the list the last `0xF7E7` promised,
    /// empty until one arrives and after `OnEndDDD`.
    pub fn ddd_missing_iterations(&self) -> &[ac_proto::MissingIteration] {
        &self.ddd_missing_iters
    }

    /// **Item FE3** — the early saves (§3.6.5.1a): the (dat file, qdid) of every `0xF7E2`
    /// that arrived before the `0xF7E7`, and `m_cbEarlySaves`, their compressed sizes' sum.
    pub fn ddd_early_saves(&self) -> (&[DddEarlySave], u32) {
        (&self.ddd_early_saved, self.ddd_early_saves)
    }

    /// Whether the UI queue is still held (the front end's connect phase).
    pub fn ui_queue_held(&self) -> bool {
        self.ui_queue_held.is_some()
    }

    /// `Connect` returned: from now on `UIQueueManager::UseTime` dispatches queue 9. The
    /// blobs held so far are dispatched now, in arrival order.
    pub fn release_ui_queue(&mut self) -> Step {
        let mut step = Step::default();
        let held = self.ui_queue_held.take().unwrap_or_default();
        // Item FT5: a frame-driven caller's W1 drains them, in arrival order, ahead of any
        // blob read after the release.
        if self.frame_queues {
            for (_, blob) in held.into_iter().rev() {
                self.ui_queue.push_front(blob);
            }
            return step;
        }
        for (_, blob) in held {
            self.handle_ordering_for_blob(&blob, &mut step);
        }
        step
    }

    /// **`UIQueueManager::HandleOrderingForBlob`** (`ui/frontend.md` §3.6.5.3 items 2 / 3a,
    /// A·R421 / A·R425; item LF3): a blob that does not start `0xF7B0`, or an `0xF7B0` naming
    /// object 0, is dispatched now. Otherwise the stamp is the `0xF7B0`'s own u32 at wire +8
    /// (after the object id). The object held (its weenie) → `fIsNextBlob` /
    /// `TSRecv::AddAndCheck`; no weenie yet → `QueueBlobForWeenieObject`: a stub (25 s destruction
    /// filing) and `TSRecv::AddEntry` — parked, sorted by stamp, never tested.
    fn handle_ordering_for_blob(&mut self, blob: &[u8], step: &mut Step) {
        let word = |at: usize| {
            blob.get(at..at + 4)
                .map(|b| u32::from_le_bytes(b.try_into().expect("four bytes")))
        };
        let (Some(GAME_EVENT_HDR), Some(object), Some(stamp)) = (word(0), word(4), word(8)) else {
            return self.handle_login_blob(blob, step);
        };
        if object == 0 {
            return self.handle_login_blob(blob, step);
        }
        let now = self.cur_time;
        if !self.objects.contains_key(&object) {
            self.inventory.file_null_stub(object);
            self.ts_recv
                .entry(object)
                .or_default()
                .add_entry(stamp, blob.to_vec(), now);
            self.mark_ordering(wire_key(blob), OrderingNote::Held, step);
            return;
        }
        let ts = self.ts_recv.entry(object).or_default();
        match ts.add_and_check(stamp, blob.to_vec(), now) {
            AddCheck::Dropped => {
                say!(self.quiet,
                    "drop (q9): 0xF7B0 for {object:#010x} stamp {stamp} — not after the last ({}) (TSRecv, §3.6.5.3 item 3a)",
                    ts.last
                );
                self.mark_ordering(wire_key(blob), OrderingNote::Stale, step);
            }
            AddCheck::Now(b) => {
                self.handle_login_blob(&b, step);
                let n = self.process_netblobs(object, step);
                if n > 0 {
                    self.print_ordering_release(object, "a stamp in order", n);
                }
            }
            AddCheck::Held(released) => {
                self.mark_ordering(wire_key(blob), OrderingNote::Held, step);
                if let Some(b) = released {
                    self.mark_ordering(wire_key(&b), OrderingNote::Released, step);
                    self.handle_login_blob(&b, step);
                    self.mark_ordering(wire_key(&b), OrderingNote::ReleaseDone, step);
                    // The step past one missing stamp released only `b` — and
                    // `GetNextReadyEntry` runs once, so the rest wait.
                    self.print_ordering_release(object, "the 20-over-300 s skip", 1);
                }
            }
        }
    }

    /// `CWeenieObject::process_netblobs` (§3.6.5.3 items 3 / 3a): `TSRecv::GetNextReadyEntry` in a
    /// loop — the head released while it equals `last` or `last + 1` — each to the deliverer.
    /// Answers how many it released (item CI1's console line).
    fn process_netblobs(&mut self, object: u32, step: &mut Step) -> usize {
        let mut released = 0;
        loop {
            let now = self.cur_time;
            let Some(b) = self
                .ts_recv
                .get_mut(&object)
                .and_then(|t| t.next_ready_entry(now))
            else {
                break;
            };
            self.mark_ordering(wire_key(&b), OrderingNote::Released, step);
            self.handle_login_blob(&b, step);
            self.mark_ordering(wire_key(&b), OrderingNote::ReleaseDone, step);
            released += 1;
        }
        released
    }

    /// Item CRPH1 — one [`Event::Ordering`] mark, when [`Self::trace_ordering`] is on.
    fn mark_ordering(&self, key: Option<(u32, Option<u32>)>, note: OrderingNote, step: &mut Step) {
        if let Some((opcode, inner)) = key.filter(|_| self.trace && self.trace_ordering) {
            step.events.push(Event::Ordering {
                opcode,
                inner,
                note,
            });
        }
    }

    /// **Item CI1 (tooling)** — the ordering gate's release burst, one console line:
    /// the object, what released it, how many, and how many it still holds.
    fn print_ordering_release(&self, object: u32, by: &str, released: usize) {
        let held = self.ts_recv.get(&object).map_or(0, |t| t.held.len());
        say!(self.quiet,
            "gate (q9): {object:#010x} released {released} on {by}, still held {held} (TSRecv, §3.6.5.3 item 3a)"
        );
    }

    /// **Item CI1 (tooling)** — at log-out, what the ordering gate still holds: one console
    /// line, `0` the expected count.
    fn print_ordering_held_at_log_out(&self) {
        let (objects, held) = self
            .ts_recv
            .values()
            .filter(|t| !t.held.is_empty())
            .fold((0usize, 0usize), |(o, h), t| (o + 1, h + t.held.len()));
        say!(self.quiet,
            "gate (q9): at log-out {held} blob(s) still held over {objects} object(s) (TSRecv, §3.6.5.3 item 3a)"
        );
    }

    /// `ClientNet::currServerRecID_ != 0` (`net/session.md` §3: set with `logonRecID_` by
    /// `HandleConnectionRequest`, before `SendConnectAck`) — the data-patch screen's
    /// connect test (`ui/frontend.md` §3.6.4 (a)).
    pub fn current_server_set(&self) -> bool {
        self.curr_rec_id != 0
    }

    /// The logon connection reached `cs_Connected` (its first data packet arrived).
    pub fn logon_connected(&self) -> bool {
        self.logon_conn()
            .is_some_and(|c| c.state == ConnectionState::Connected)
    }

    /// Item EXT1 seam 1: the handler, then the record that it ran (`Step::delivered`).
    fn handle_login_blob(&mut self, blob: &[u8], step: &mut Step) {
        self.handle_login_blob_inner(blob, step);
        step.delivered.push((9, blob.to_vec()));
    }

    fn handle_login_blob_inner(&mut self, blob: &[u8], step: &mut Step) {
        // §3.8's item answers come first: nine wear the `0xF7B0` wrapper like the
        // appraisal response below, and **two are bare**, so the recognition has to
        // happen before anything keys on the leading `u32` being an opcode.
        match AnswerMessage::decode(blob) {
            Some(Ok(m)) => {
                self.handle_item_answer(&m, step);
                return;
            }
            Some(Err(e)) => {
                step.events.push(Event::DecodeError {
                    queue_id: 9,
                    error: format!("item answer: {e}"),
                });
                return;
            }
            None => {}
        }
        // §3.9's ten combat events come next, and for the same reason: nine wear the
        // `0xF7B0` wrapper and **`0x019E PlayerKilled` is bare**, so the recognition
        // has to run before anything keys on the leading `u32` being an opcode.
        match CombatEventMessage::decode(blob) {
            Some(Ok(m)) => {
                // Item EXT12: the typed event for a host, beside the client's own handling.
                step.events.push(Event::Combat {
                    event: Box::new(m.event.clone()),
                });
                self.handle_combat_event(&m, step);
                return;
            }
            Some(Err(e)) => {
                step.events.push(Event::DecodeError {
                    queue_id: 9,
                    error: format!("combat event: {e}"),
                });
                return;
            }
            None => {}
        }
        // §3.9's `0x0264` — `0x01C0`'s item twin on the `CM_Item` band, always
        // `0xF7B0`-wrapped and colliding with none of the families around it.
        match QueryItemManaResponse::decode(blob) {
            Some(Ok(m)) => {
                step.events.push(Event::ItemMana {
                    object: m.object,
                    fraction: m.fraction,
                    success: m.success != 0,
                });
                return;
            }
            Some(Err(e)) => {
                step.events.push(Event::DecodeError {
                    queue_id: 9,
                    error: format!("item mana: {e}"),
                });
                return;
            }
            None => {}
        }
        // `ui/book.md` §1 (item BK1): the four routed book answers; `0x00B5` is not routed.
        match ac_proto::book::BookEvent::decode(blob) {
            Some(Ok(ev)) => {
                step.events.push(Event::Book(ev));
                return;
            }
            Some(Err(e)) => {
                step.events.push(Event::DecodeError {
                    queue_id: 9,
                    error: format!("book: {e}"),
                });
                return;
            }
            None => {}
        }
        // §3.24's `0x01C3` — `@age`'s answer, `0xF7B0`-wrapped on the `CM_Character` band.
        match QueryAgeResponse::decode(blob) {
            Some(Ok(m)) => {
                step.events.push(Event::QueryAge {
                    name: m.name.text().into_owned(),
                    age: m.age.text().into_owned(),
                });
                return;
            }
            Some(Err(e)) => {
                step.events.push(Event::DecodeError {
                    queue_id: 9,
                    error: format!("query age: {e}"),
                });
                return;
            }
            None => {}
        }
        // §3.10/§3.11's fourteen magic-band messages, and the same recognition problem
        // a third time: twelve wear the `0xF7B0` wrapper and **`0x02BB HearSpeech` and
        // `0xF7E0 TextboxString` are bare**. None of the fourteen opcodes collides with
        // §3.8's eleven or §3.9's ten, so the order between the three is free; this one
        // is last because it is the newest.
        match MagicEventMessage::decode(blob) {
            Some(Ok(m)) => {
                self.handle_magic_event(&m, step);
                return;
            }
            Some(Err(e)) => {
                step.events.push(Event::DecodeError {
                    queue_id: 9,
                    error: format!("magic event: {e}"),
                });
                return;
            }
            None => {}
        }
        // §3.12's two title events. **Both are `0xF7B0`-wrapped**, so unlike the three
        // families above there is no bare case to recognise first; and neither opcode
        // collides with any of theirs, so the order between the four is free.
        match TitleEventMessage::decode(blob) {
            Some(Ok(m)) => {
                let change = self.advancement.apply_title(&m.event);
                step.events.push(Event::Title {
                    opcode: m.event.opcode(),
                    event: Box::new(m.event),
                    change,
                });
                return;
            }
            Some(Err(e)) => {
                step.events.push(Event::DecodeError {
                    queue_id: 9,
                    error: format!("title event: {e}"),
                });
                return;
            }
            None => {}
        }
        // `ui/contracts.md` §3 (item JN2): `0x0314` / `0x0315`, both wrapped; neither
        // opcode collides with any family here.
        match ac_proto::contracts::ContractEventMessage::decode(blob) {
            Some(Ok(m)) => {
                step.events.push(Event::Contract {
                    event: Box::new(m.event),
                });
                return;
            }
            Some(Err(e)) => {
                step.events.push(Event::DecodeError {
                    queue_id: 9,
                    error: format!("contract event: {e}"),
                });
                return;
            }
            None => {}
        }
        // §3.22's `0x0021 FriendsUpdate` (A·R253): wrapped, and its opcode collides with
        // none of the families around it.
        match ac_proto::FriendsUpdateMessage::decode(blob) {
            Some(Ok(m)) => {
                self.friends_updates.push(m.update.clone());
                step.events.push(Event::Friends {
                    update: Box::new(m.update),
                });
                return;
            }
            Some(Err(e)) => {
                step.events.push(Event::DecodeError {
                    queue_id: 9,
                    error: format!("friends update: {e}"),
                });
                return;
            }
            None => {}
        }
        // M10's three social bands. `messages-inbound.md` §3.13 / §3.14 / §3.15 —
        // and the same recognition problem once more: three of the chat band's ten
        // are **bare** (`0x01E0`, `0x01E2`, `0x02BC`) while every `CM_Fellowship` and
        // every `CM_Allegiance` message is wrapped. None of the twenty-one opcodes
        // collides with any of the four families above, so the order between them all
        // is free.
        // `0xF7DE` (`messages-inbound.md` §3.13.12): the Turbine-chat frame on queue 4.
        // A frame or body that fails to parse is dropped with nothing done (retail's
        // `E_INVALIDARG` / `E_UNEXPECTED`); the trace still names it.
        if self.trace_turbine
            && blob.len() >= 4
            && blob[..4] == ac_proto::turbinechat::OPCODE.to_le_bytes()
        {
            let hex: Vec<String> = blob.iter().map(|b| format!("{b:02x}")).collect();
            say!(
                self.quiet,
                "turbine in ({} B): {}",
                blob.len(),
                hex.join(" ")
            );
        }
        match ac_proto::turbinechat::decode(blob) {
            Some(Ok(m)) => {
                self.handle_turbine(&m, step);
                return;
            }
            Some(Err(e)) => {
                step.events.push(Event::DecodeError {
                    queue_id: 4,
                    error: format!("turbine chat: {e}"),
                });
                return;
            }
            None => {}
        }
        match ChatEventMessage::decode(blob) {
            Some(Ok(m)) => {
                self.handle_chat_event(&m, step);
                return;
            }
            Some(Err(e)) => {
                step.events.push(Event::DecodeError {
                    queue_id: 9,
                    error: format!("chat event: {e}"),
                });
                return;
            }
            None => {}
        }
        match FellowEventMessage::decode(blob) {
            Some(Ok(m)) => {
                let applied = self.fellowship.apply_at(&m.event, self.clock);
                step.events.push(Event::Fellow {
                    opcode: m.event.opcode(),
                    subject: m.header.map(|(iid, _)| iid),
                    event: Box::new(m.event),
                    applied,
                });
                return;
            }
            Some(Err(e)) => {
                step.events.push(Event::DecodeError {
                    queue_id: 9,
                    error: format!("fellowship event: {e}"),
                });
                return;
            }
            None => {}
        }
        match AllegianceEventMessage::decode(blob) {
            Some(Ok(m)) => {
                let applied = self.allegiance.apply(&m.event);
                step.events.push(Event::Allegiance {
                    opcode: m.event.opcode(),
                    subject: m.header.map(|(iid, _)| iid),
                    event: Box::new(m.event),
                    applied,
                });
                return;
            }
            Some(Err(e)) => {
                step.events.push(Event::DecodeError {
                    queue_id: 9,
                    error: format!("allegiance event: {e}"),
                });
                return;
            }
            None => {}
        }
        // M11's three bands (`messages-inbound.md` §3.16 / §3.17 / §3.18). The
        // recognition problem one more time: `0x0062` and all ten trade events are
        // wrapped, and the interact band's `0x0248` is **bare** (§3.18.2). None of
        // the twenty-two opcodes collides with any family above, so the order among
        // them all stays free.
        match VendorInfo::decode(blob) {
            Some(Ok(m)) => {
                self.handle_vendor_info(m, step);
                return;
            }
            Some(Err(e)) => {
                step.events.push(Event::DecodeError {
                    queue_id: 9,
                    error: format!("vendor info: {e}"),
                });
                return;
            }
            None => {}
        }
        match TradeEventMessage::decode(blob) {
            Some(Ok(m)) => {
                match self.trade_window.as_mut() {
                    Some(w) => {
                        let applied = w.apply(&m.event);
                        step.events.push(Event::Trade {
                            opcode: m.event.opcode(),
                            subject: Some(m.header.0),
                            event: Box::new(m.event),
                            applied,
                        });
                    }
                    // A trade event before PlayerCreate has no own id to branch
                    // against; retail cannot receive one (the window is a UI of an
                    // in-world player), so surface rather than guess.
                    None => step.events.push(Event::DecodeError {
                        queue_id: 9,
                        error: format!("trade event {:#06x} before PlayerCreate", m.event.opcode()),
                    }),
                }
                return;
            }
            Some(Err(e)) => {
                step.events.push(Event::DecodeError {
                    queue_id: 9,
                    error: format!("trade event: {e}"),
                });
                return;
            }
            None => {}
        }
        match InteractEventMessage::decode(blob) {
            Some(Ok(m)) => {
                // Item HB1: `0x0248` reaches the housing handler on the object it
                // names (§3.16.5) — the model's mirror below is the panel's view.
                if let InteractEvent::UpdateRestrictions {
                    sequence,
                    object,
                    db,
                } = &m.event
                {
                    self.apply_update_restrictions(*sequence, *object, db);
                }
                let applied = self.interactions.apply(&m.event);
                step.events.push(Event::Interact {
                    opcode: m.event.opcode(),
                    subject: m.header.map(|(iid, _)| iid),
                    event: Box::new(m.event),
                    applied,
                });
                return;
            }
            Some(Err(e)) => {
                step.events.push(Event::DecodeError {
                    queue_id: 9,
                    error: format!("interact event: {e}"),
                });
                return;
            }
            None => {}
        }
        // The ordered game events this client reads (`fragments.md` §3.8): the two
        // halves of the assess exchange. The whole blob is handed to the decoder,
        // wrapper included -- a `PStringBase` pad is aligned relative to the message
        // base, so decoding a slice that starts mid-message would misplace it.
        if blob.len() >= 16
            && u32::from_le_bytes(blob[0..4].try_into().expect("len >= 4")) == appraisal::GAME_EVENT
        {
            let event = u32::from_le_bytes(blob[12..16].try_into().expect("len >= 16"));
            if event == appraisal::APPRAISAL_RESPONSE {
                match AppraisalResponse::decode(blob) {
                    Ok(m) => {
                        // `appraisal.md` §3.3/§3.11: the profile folds onto the object
                        // it names, which is how a creature's `max_health` becomes
                        // readable at all.
                        self.qualities.apply_appraisal(m.object, &m.profile);
                        step.events.push(Event::Appraisal {
                            player: m.player,
                            object: m.object,
                            profile: Box::new(m.profile),
                            trailing: m.trailing,
                        });
                    }
                    Err(e) => step.events.push(Event::DecodeError {
                        queue_id: 9,
                        error: e.to_string(),
                    }),
                }
                return;
            }
            if event == description::PLAYER_DESCRIPTION {
                match PlayerDescription::decode(blob) {
                    Ok(pd) => {
                        let properties = pd.qualities.base.props.len();
                        let object = pd.object;
                        // §3.5.1: an update is dropped for an object the client has
                        // never created, and the player's own qualities arrive as
                        // this one blob and are then never re-sent -- so the store
                        // has to be seeded from it or every later vital update for
                        // the player falls on the floor.
                        let mut obj = WeenieObject::new(object);
                        obj.qualities = pd.qualities.clone();
                        // §3.6.2 (item OL1): every skill's `_last_used_time` rebased at the
                        // store, on `Timer::cur_time`.
                        if let Some(t) = obj.qualities.skills.as_mut() {
                            for s in t.values_mut() {
                                s.rebase(self.cur_time);
                            }
                        }
                        self.qualities.insert(obj);
                        // §3.10.7 / §3.11.8: the spellbook and the enchantment registry
                        // are **sub-objects of this blob**, and a fresh one REPLACES
                        // both — slot by slot for the registry, so a header bit the
                        // server left clear destroys the slot it names. C8.3's corpus
                        // walk found the branch that is easy to miss: 256 of 4,155
                        // `PlayerDescription`s carry **no** enchantment sub-object at
                        // all, and treating that as a no-op leaves stale entries which
                        // then absorb later adds as refreshes and restacks.
                        self.spellbook = match &pd.qualities.spell_book {
                            Some(pages) => Spellbook::from_login(pages),
                            None => Spellbook::new(),
                        };
                        let reg = pd.qualities.enchantments.as_ref();
                        self.enchantments.replace_from_login(
                            reg.map(|r| r.multiplicative.as_slice()),
                            reg.map(|r| r.additive.as_slice()),
                            reg.map(|r| r.cooldown.as_slice()),
                            reg.and_then(|r| r.vitae.as_ref()),
                            self.cur_time,
                        );
                        // M9 (`types/character.md` §1): an accepted update re-runs
                        // the page against the *current* qualities, so this blob is
                        // the sheet's starting state and not a separate one.
                        if self.xp_table.is_some() {
                            self.sheet = CharacterSheet::seed(&pd.qualities);
                        }
                        // `world/inventory.md` §3.11.1 (A·R16):
                        // `Handle_PlayerDescription` hands the body's
                        // `PackableList<ContentProfile>` straight to
                        // `ViewObjectContents(player, …)` — clear both lists,
                        // then tail-append **in wire order** — before the
                        // trailing placements reach `UpdateObjectInventory`.
                        // **This is what makes the pack order the SERVER's,
                        // and ours correct rather than coincidentally right:**
                        // without it the order is whatever the `0xF745`
                        // creates left behind, and §3.11.1's third writer
                        // files a create the client has no list entry for at
                        // the FRONT — so a pack populated purely by creates
                        // ends up in reverse arrival order.
                        self.inventory.handle_player_description(
                            object,
                            pd.contents
                                .iter()
                                .map(|e| (e.object, e.container_properties)),
                        );
                        // …and only then does the trailing
                        // `PackableList<InventoryPlacement>` reach
                        // `UpdateObjectInventory`, which assigns `_invPlacement`
                        // (§3.14.5c). Its ORDER is the whole of what
                        // `GetObjectAtLocation` reads: `InsertTail` at unpack, so
                        // wire order oldest-first, with every later wield inserted
                        // at the head.
                        self.inventory
                            .handle_player_placements(pd.placements.iter().map(|p| p.object));
                        self.player_description = Some(Box::new(pd));
                        self.player_descriptions_received += 1;
                        // Item LC1 — `CPlayerSystem::InitializePlayer` (once per
                        // session, `+0x215`): the drain, only if a send is pending.
                        if !self.player_initialized {
                            self.player_initialized = true;
                            // Item FT10 — `InitializePlayer` zeroes `logOnRequestTime` (§3.7
                            // W1a, A·R444): the enter-world was answered.
                            self.log_on_request_time = 0.0;
                            if self.send_login_complete_pending {
                                self.attempt_send_login_complete(step);
                            }
                            // …and its `E9` tail jump into `Event_QueryHouse`: `0x021E` goes
                            // out once per session, no payload, no gate (`net/messages-outbound.md`
                            // §3.17 / §3.17.8; `messages-inbound.md` §3.18.11 step 1). The
                            // answer — `0x0225` for an owner, `0x0226` — is the ONLY thing that
                            // fills the House page (`ui/house.md` §1.3, item HT1).
                            let probe = self
                                .send_interact_action(&ac_world_interact::interact::login_probe());
                            step.send.extend(probe.send);
                        }
                        step.events
                            .push(Event::PlayerDescription { object, properties });
                    }
                    Err(e) => step.events.push(Event::DecodeError {
                        queue_id: 9,
                        error: e.to_string(),
                    }),
                }
                return;
            }
            // §3.19: `0x01EA ReturnPing` — 16 bytes, wrapper + opcode, no payload.
            // Exact consumption is the whole check: anything trailing is not this.
            if event == RETURN_PING {
                if blob.len() == 16 {
                    step.events.push(Event::ReturnPing);
                } else {
                    step.events.push(Event::DecodeError {
                        queue_id: 9,
                        error: format!("ReturnPing: {} bytes, want 16", blob.len()),
                    });
                }
                return;
            }
            // Item PSTORM1 — §3.19's portal-storm band: fixed displacement, the payload (if
            // any) straight out of `[msg+4]`. Brewing / Imminent are 20 bytes (wrapper +
            // opcode + f32), PortalStorm / Subsided 16; exact consumption is the check.
            if matches!(
                event,
                PORTAL_STORM_BREWING | PORTAL_STORM_IMMINENT | PORTAL_STORM | PORTAL_STORM_SUBSIDED
            ) {
                let want = if matches!(event, PORTAL_STORM_BREWING | PORTAL_STORM_IMMINENT) {
                    20
                } else {
                    16
                };
                if blob.len() != want {
                    step.events.push(Event::DecodeError {
                        queue_id: 9,
                        error: format!(
                            "PortalStorm {event:#06x}: {} bytes, want {want}",
                            blob.len()
                        ),
                    });
                    return;
                }
                let level = || f32::from_le_bytes([blob[16], blob[17], blob[18], blob[19]]);
                let notice = match event {
                    PORTAL_STORM_BREWING => PortalStormNotice::Brewing(level()),
                    PORTAL_STORM_IMMINENT => PortalStormNotice::Imminent(level()),
                    PORTAL_STORM => PortalStormNotice::Stormed,
                    _ => PortalStormNotice::Subsided,
                };
                step.events.push(Event::PortalStorm(notice));
                return;
            }
            // Item BARBER1 — `ui/barber.md` §1–§2: `DispatchUI_StartBarber` passes the 16 dwords
            // at +0x04 … +0x40 of the event; the layout is fixed, any other length is rejected
            // (§7). Only the words `InitializePage` reads are taken.
            if event == START_BARBER {
                if blob.len() != START_BARBER_LEN {
                    step.events.push(Event::DecodeError {
                        queue_id: 9,
                        error: format!(
                            "StartBarber 0x0075: {} bytes, want {START_BARBER_LEN}",
                            blob.len()
                        ),
                    });
                    return;
                }
                let word = |n: usize| {
                    let at = 16 + 4 * (n - 1);
                    u32::from_le_bytes([blob[at], blob[at + 1], blob[at + 2], blob[at + 3]])
                };
                let mut words = ac_character::barber::BarberWords::default();
                for n in [2, 3, 5, 7, 9, 11, 12, 13, 14] {
                    words.dids[n - 1] = word(n);
                }
                words.option1 = word(15) as i32;
                step.events.push(Event::StartBarber(words));
                return;
            }
            if event == appraisal::ITEM_APPRAISE_DONE {
                match AppraiseDone::decode(blob) {
                    Ok(m) => step.events.push(Event::AppraiseDone { word: m.word }),
                    Err(e) => step.events.push(Event::DecodeError {
                        queue_id: 9,
                        error: e.to_string(),
                    }),
                }
                return;
            }
        }
        // `types/updates.md` §1/§3.1: the 46 quality updates are **top-level** q9
        // messages -- the opcode is the leading `u32` and none of them wears the
        // `0xF7B0` wrapper, which is why this test comes after the two wrapped
        // families above and before the generic decode below.
        if blob.len() >= 4 {
            let opcode = u32::from_le_bytes(blob[0..4].try_into().expect("len >= 4"));
            if QualityUpdate::is_quality_opcode(opcode) {
                match QualityUpdate::decode(blob) {
                    Ok(m) => self.apply_quality_update(&m, step),
                    Err(e) => step.events.push(Event::DecodeError {
                        queue_id: 9,
                        error: format!("quality update {opcode:#06x}: {e}"),
                    }),
                }
                return;
            }
        }
        match InboundMessage::decode(blob) {
            Ok(InboundMessage::CharacterSet(mut cs)) => {
                // `ui/frontend.md` §5.5, the `0xF658` handler's one fix-up: a
                // `numAllowedCharacters_` that unpacked as -1 becomes 20.
                cs.num_allowed = charselect::num_allowed_fixup(cs.num_allowed);
                // §4: EVERY arrival assigns `UIPersistantData::_charSet` and
                // drives an out-of-band `Update()` on whatever screen is up —
                // which is how a log-off's fresh list gets you back to the
                // selection screen. Keeping only the first would strand the
                // client in-world with a list it can never refresh.
                self.character_set = Some(cs.clone());
                step.events.push(Event::CharacterSet(cs));
            }
            Ok(InboundMessage::WorldInfo(wi)) => {
                // §5.4: the handler records the name on the client singleton;
                // the screen reads it back from there.
                self.world_name = Some(wi.world_name.text().into_owned());
                step.events.push(Event::WorldInfo(wi));
            }
            // Item CHERR1 — `Handle_CharacterError` (§3.5.3) clears `fReadyToEnterGame` /
            // `awaitingLogOn`, both of which this client keeps as `EnterPhase`, then notifies
            // the UI (`ui/frontend.md` §3.4.1 routes the code). A late `0xF7DF` then finds no
            // request (§6.3: its handler acts only while `awaitingLogOn`), and the player's
            // retry from the selection screen is a fresh `0xF7C8`.
            Ok(InboundMessage::CharacterError { error }) => {
                self.enter = EnterPhase::Idle;
                step.events.push(Event::CharacterError { error })
            }
            // Item NW1 — `Handle_AccountBooted` (§3.5.3): the text, and nothing else here —
            // no `ClientNet` / `SharedNet` call, no log-off, no reconnect.
            Ok(InboundMessage::AccountBooted { reason }) => {
                step.events.push(Event::AccountBooted {
                    text: account_booted_text(reason.as_ref()),
                })
            }
            // Item NW3 — `Handle_AccountBanned` (§3.5.3, A·R413): the text at the wall clock of
            // the handling (`Timer::get_real_time`), and nothing else — no net call.
            Ok(InboundMessage::AccountBanned { seconds, reason }) => {
                let now = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_or(0, |d| d.as_secs() as i64);
                step.events.push(Event::AccountBanned {
                    text: account_banned_text(seconds, reason.as_ref(), now),
                })
            }
            // §3.21.1, and the amendment is the WHOLE of the create's last
            // step: **the server sends no fresh `0xF658` for a create.** The
            // handler unpacks the identity, `AddIdentity`s it to the set it
            // already holds, and raises the character-set notice itself. A2.2c
            // left this out on the general principle that two writers on one
            // list is a second source of truth, and hung waiting for a message
            // that never comes -- the character was created on the shard and
            // the client never learned it. It is done HERE, in the one place
            // that owns the received set, so the notice below is the only way
            // anything downstream hears about it and there is still one writer.
            //
            // §3.21.1's OTHER arm -- unpacking *over* the identity already at
            // the char-gen slot -- is the one a RESTORE takes, and it was
            // missing. The verification state is only PENDING while a create is
            // outstanding, so a `0xF7D9`'s answer lands here with the state
            // UNDEF and retail writes the returned identity over the row at the
            // char-gen slot: the restored character loses its `secondsGreyedOut`
            // and the set has changed, so the notice goes out and every screen
            // re-reads. **The server sends no fresh `0xF658` for a restore
            // either** -- the same law A2.2c learned for create -- so a client
            // that drops this answer shows the row still greyed, at the end of
            // the list, until the next login. That is the report of
            // 2026-09-09, and the two `ID_CharacterManagement_CG_VERIFICATION_
            // RESPONSE_*` sentences (frontend.md §5.2.1) say what this answer is
            // for out loud: *"Your character can not be restored."*
            //
            // The arm is chosen on [`Session::restoring`] rather than on a copy
            // of the char-gen state's PENDING latch. Over the states this client
            // can reach the two agree exactly -- a create is outstanding or a
            // restore is, never both, because each needs its own screen up and
            // §3.2 step 2 destroys the outgoing one -- and the slot has to be
            // read from somewhere regardless. The latch itself lives on the
            // creation screen; see the BACKLOG line about `CharGenState`
            // belonging to `CPlayerSystem`.
            Ok(InboundMessage::CharGenVerificationResponse { code, identity }) => {
                // Cleared on EVERY code, which is §6.5's "slot <- -1" on each
                // failure arm and its "clear the verification state" on OK.
                let restoring = self.restoring.take();
                let amended = match (code, identity.clone(), self.character_set.as_mut()) {
                    (1, Some(id), Some(set)) => match restoring {
                        // The restore arm. "If the set changed" is asked
                        // literally: an identity that came back unchanged --
                        // still greyed, say -- raises no notice, so a gate on
                        // the repaint fails loudly instead of passing over a
                        // server that refused in the shape of a success.
                        Some(slot) if slot < set.characters.len() => (set.characters[slot] != id)
                            .then(|| {
                                set.characters[slot] = id;
                                set.clone()
                            }),
                        // A restore whose row was not in the live list: retail
                        // would write over whatever the char-gen slot named, and
                        // there is nothing here that says which row that is.
                        Some(_) => None,
                        // The create arm (A2.2c): `CharacterSet::AddIdentity`.
                        None if !set.characters.iter().any(|c| c.gid == id.gid) => {
                            set.characters.push(id);
                            Some(set.clone())
                        }
                        None => None,
                    },
                    _ => None,
                };
                step.events
                    .push(Event::CharGenVerification { code, identity });
                // "if the set changed, raise `ECM_Character::SendNotice_
                // CharacterSet`" -- the same notice an arrival raises, so every
                // screen re-reads through one path.
                if let Some(set) = amended {
                    step.events.push(Event::CharacterSet(set));
                }
            }
            // §3.21.2: four bytes, no payload, and **the server never says
            // which character went** — so `Handle_CharacterDelete` clears the
            // identity at the slot the CLIENT recorded when it sent, and
            // re-raises the character-set notice so the list rebuilds. Same
            // shape as the create answer's `AddIdentity` one arm up, and for
            // the same reason: a client that waits to be told hangs, and one
            // that lost the slot deletes the wrong row.
            //
            // The slot is [`Session::deleting`], written by
            // [`Session::delete_character`] — the only thing that can send one.
            //
            // Item POP9 (POP8's client pointer): the clear comes FIRST and the re-raise is
            // unconditional — `Handle_CharacterDelete` raises the notice whether or not the
            // slot was recorded — so the screen's `Update` runs once, on the cleared set, and
            // never on the old one.
            Ok(InboundMessage::CharacterDeleteAck) => {
                if let (Some(slot), Some(set)) = (self.deleting.take(), self.character_set.as_mut())
                {
                    if (slot as usize) < set.characters.len() {
                        set.characters.remove(slot as usize);
                    }
                }
                step.events.push(Event::CharacterDeleteAck);
                if let Some(set) = self.character_set.clone() {
                    step.events.push(Event::CharacterSet(set));
                }
            }
            // §3.21.3: four bytes of opcode. The eight-byte client→server form
            // never arrives here, so the length is not re-checked — the decoder
            // has already consumed the blob exactly.
            Ok(InboundMessage::Other { opcode, .. }) if opcode == in_op::EXECUTE_LOGOFF => {
                self.execute_logoffs = self.execute_logoffs.wrapping_add(1);
                self.execute_log_off();
                step.events.push(Event::ExecuteLogOff);
            }
            Ok(InboundMessage::Other { opcode, .. })
                if opcode == in_op::ENTER_GAME_SERVER_READY =>
            {
                // §3.7 ordering: request → ready → enter. Send CharacterEnterWorld
                // with the selected gid and the ACCOUNT name (§3.7.2 — the server
                // rejects the character name).
                step.events.push(Event::ServerReady);
                if let EnterPhase::Requested { gid } = self.enter {
                    let account = self
                        .character_set
                        .as_ref()
                        .map(|cs| cs.account.clone())
                        .unwrap_or_else(|| PString(Vec::new()));
                    let msg = enter::character_enter_world(gid, &account);
                    self.send_blob(QUEUE_LOGON, &msg, "CharacterEnterWorld", step);
                    self.enter = EnterPhase::Sent { gid };
                    // Item FT10 — `LogOnCharacter`'s ready arm (§3.7 W1a, A·R444): after
                    // `SendEnterWorld` (+ `ClientNet::EnterWorld`), `logOnRequestTime` takes
                    // `Timer::cur_time` — the stale arm's stamp.
                    self.log_on_request_time = self.cur_time;
                }
            }
            // §3.23: `0xEA60` — the one `u32 v` at +4 (`DispatchUI_Environs` reads it and
            // nothing else); the same switch runs a stripped `0xF7B0`'s inner message.
            Ok(InboundMessage::Other { opcode, payload })
                if opcode == ADMIN_ENVIRONS && payload.len() >= 4 =>
            {
                let v = i32::from_le_bytes(payload[0..4].try_into().expect("checked"));
                step.events.push(Event::AdminEnvirons { v });
            }
            Ok(InboundMessage::Other { opcode, payload })
                if opcode == GAME_EVENT_HDR
                    && payload.len() >= 16
                    && u32::from_le_bytes(payload[8..12].try_into().expect("checked"))
                        == ADMIN_ENVIRONS =>
            {
                let v = i32::from_le_bytes(payload[12..16].try_into().expect("checked"));
                step.events.push(Event::AdminEnvirons { v });
            }
            Ok(InboundMessage::Other { opcode, payload }) => {
                // Nothing claimed it. Surfaced rather than dropped because "which
                // messages does this client not read yet" is a *finding* a live gate
                // is supposed to produce -- C10's is the unspecced `CM_Character`
                // confirmation band, which is the only thing standing between this
                // client and accepting a fellowship invite or a swear request.
                let inner = (opcode == GAME_EVENT_HDR && payload.len() >= 12)
                    .then(|| u32::from_le_bytes(payload[8..12].try_into().expect("checked")));
                step.events.push(Event::Unhandled {
                    opcode,
                    inner,
                    len: payload.len() + 4,
                    head: payload[..payload.len().min(32)].to_vec(),
                });
            }
            Err(e) => step.events.push(Event::DecodeError {
                queue_id: 9,
                error: e.to_string(),
            }),
        }
    }

    /// `CLCache::UseTime`'s opcode switch (q5, `ui/frontend.md` §3.6.5.1a): answer the
    /// interrogation with our DAT declaration, run `OnBeginDDD` / the data arm / `OnEndDDD`
    /// with their events (item FE3), surface a `0xF7E4` (its path unstated). Every arm that
    /// deserialises runs its handler only if the archive's error bit is clear: a payload
    /// that does not decode runs nothing.
    fn handle_ddd_blob(&mut self, blob: &[u8], step: &mut Step) {
        if blob.len() < 4 {
            return;
        }
        let opcode = u32::from_le_bytes(blob[..4].try_into().expect("len"));
        match opcode {
            // `OnServerInterrogation` (§3.6.5.1a): state 1; the early-save list and
            // `m_cbEarlySaves` zeroed; the region kept; the `0xF7E6` sent; no DDD event of
            // its own.
            in_op::DDD_INTERROGATION => {
                let m = match ac_proto::DddInterrogation::decode(blob) {
                    Ok(m) => m,
                    Err(e) => {
                        step.events.push(Event::DecodeError {
                            queue_id: QUEUE_DATABASE,
                            error: e.to_string(),
                        });
                        return;
                    }
                };
                self.ddd = DddPhase::Answered;
                self.ddd_early_saved.clear();
                self.ddd_early_saves = 0;
                self.ddd_region = m.servers_region;
                // Item NW1 (§3.7.3): delivered only if every iteration list loaded.
                if let Some(r) = &self.ddd_response {
                    let msg = r.encode();
                    self.send_blob(QUEUE_DATABASE, &msg, "DDD_InterrogationResponse", step);
                }
                step.events.push(Event::DddInterrogation(Some(m)));
            }
            // `OnEndDDD`, no payload read (§3.6.5.1a): the missing-iteration list, the
            // pending-download set and the early saves cleared; if the state is still 1,
            // state 3 and the client's own `0xF7EA`; then state 4 and event 4 with the region.
            in_op::DDD_END => {
                let first = self.ddd != DddPhase::Complete;
                self.ddd_missing_iters.clear();
                self.ddd_records.clear();
                self.ddd_pending.clear();
                self.ddd_early_saved.clear();
                self.ddd_early_saves = 0;
                if self.ddd == DddPhase::Answered {
                    self.ddd = DddPhase::EndSent;
                    self.send_blob(QUEUE_DATABASE, &enter::ddd_end(), "DDD_End", step);
                }
                self.ddd = DddPhase::Complete;
                step.events.push(Event::DddEvent {
                    event: 4,
                    value: self.ddd_region,
                });
                if first {
                    step.events.push(Event::DddComplete);
                    // A pending selection was waiting on the DDD exchange (§3.7
                    // ordering: response → end → request).
                    self.send_enter_request(step);
                }
            }
            // Item DDD1 — `OnBeginDDD` (§3.6.5.1a / §3.6.5.1b): state 2; the `MissingIteration`
            // list copied into `m_MissingIters`; event 3 iff `m_cbDataExpected −
            // m_cbEarlySaves ≠ 0`. Then retail's begin-DDD request work: the PURGE
            // (`DeleteDataByMask` for a type-1 landblock id, else `DeleteData`), then the
            // pending table built AFTER the purge; a record owing nothing writes its iteration
            // to the DAT at once (`SaveIterationList`); the early saves are replayed through
            // `RemovePendingDownload`; an empty table sends the client's `0xF7EA`. ADR 0014:
            // the writes go to retail's DATs when a writer is set (acre), else the
            // data-side work is skipped as before (the headless paths).
            in_op::DDD_BEGIN => {
                let m = match ac_proto::DddBeginDdd::decode(blob) {
                    Ok(m) => m,
                    Err(e) => {
                        step.events.push(Event::DecodeError {
                            queue_id: QUEUE_DATABASE,
                            error: e.to_string(),
                        });
                        return;
                    }
                };
                let now = self.ddd_now();
                self.ddd = DddPhase::Patching;
                let difference = m.data_expected.wrapping_sub(self.ddd_early_saves);
                self.ddd_missing_iters = m.missing.clone();
                if difference != 0 {
                    step.events.push(Event::DddEvent {
                        event: 3,
                        value: difference,
                    });
                }
                // (a′) The purge — retail defers it to the kind-3 worker request; acre runs it
                // here, synchronously. A record's type is 1 iff its `idDatFile` high word is 2
                // (the cell DAT) — those purge ids go by landblock mask; others by id
                // (§3.6.5.1b (a′)).
                if let Some(w) = self.ddd_writer.as_mut() {
                    for mi in &m.missing {
                        let type_one = mi.dat_file.1 == 2;
                        for &pid in &mi.purge {
                            if type_one {
                                w.delete_by_mask(mi.dat_file, pid, 0xFFFF_0000);
                            } else {
                                w.delete_data(mi.dat_file, pid);
                            }
                        }
                    }
                }
                // (a″) Build the pending table AFTER the purge. A record owing no downloads
                // writes its iteration now; one owing downloads becomes a record whose ids key
                // the table (first-record-wins).
                // [DERIVED — item DDD1] the pending table is keyed (dat file, id) — the one
                // identity both a `MissingIteration`'s download and a `0xF7E2` carry; retail
                // keys it by the qdid (type, id). And the purge, the saves and the iteration
                // list run SYNCHRONOUSLY on this frame, where retail's cache worker does them
                // a frame later (`§3.6.5.1b`). The bytes written and the `0xF7EA`'s eventual
                // send are the same; only the frame the work lands on differs.
                self.ddd_records.clear();
                self.ddd_pending.clear();
                for mi in &m.missing {
                    if mi.download.is_empty() {
                        if let Some(w) = self.ddd_writer.as_mut() {
                            w.save_iteration_list(mi.dat_file, mi.iteration, now);
                        }
                    } else {
                        let idx = self.ddd_records.len();
                        self.ddd_records.push(DddRecord {
                            dat_file: mi.dat_file,
                            iteration: mi.iteration,
                            remaining: mi.download.len() as u32,
                        });
                        for &id in &mi.download {
                            self.ddd_pending.entry((mi.dat_file, id)).or_insert(idx);
                        }
                    }
                }
                // (b) Replay the early saves against the table (in list order); each may empty
                // it and send the `0xF7EA`.
                if self.ddd_pending.is_empty() {
                    self.ddd = DddPhase::EndSent;
                    self.send_blob(QUEUE_DATABASE, &enter::ddd_end(), "DDD_End", step);
                } else {
                    let early = self.ddd_early_saved.clone();
                    for (dat_file, qdid) in early {
                        self.remove_pending_download((dat_file, qdid.1), now, step);
                    }
                }
            }
            // Item DDD1 — the data arm (§3.6.5.1a / §3.6.5.1b (a)): `DDD_DataMessage`; in state
            // 1 kept as an early save; SAVED through the cache in EVERY state (ADR 0014 — into
            // retail's DAT when a writer is set); event 5 = the compressed size (`N − 4`). A
            // refused save is fatal (`0xCF`); a successful save in state 2 removes the pending
            // download, and the last one out sends the client's `0xF7EA`.
            in_op::DDD_DATA => {
                let m = match ac_proto::DddData::decode(blob) {
                    Ok(m) => m,
                    Err(e) => {
                        step.events.push(Event::DecodeError {
                            queue_id: QUEUE_DATABASE,
                            error: e.to_string(),
                        });
                        return;
                    }
                };
                let size = m.compressed_size();
                let now = self.ddd_now();
                if self.ddd == DddPhase::Answered {
                    self.ddd_early_saved.push((m.dat_file, m.qdid));
                    self.ddd_early_saves = self.ddd_early_saves.wrapping_add(size);
                }
                // (a) The save, in every state. With no writer the data is dropped as before
                // (the headless paths), counting as a save for the pending bookkeeping.
                let mut saved_ok = true;
                if let Some(w) = self.ddd_writer.as_mut() {
                    match w.save(&m, now) {
                        ddd_write::SaveResult::Ok => {}
                        ddd_write::SaveResult::Fatal => {
                            step.events.push(Event::DddSaveFatal {
                                dat_file: m.dat_file,
                                id: m.qdid.1,
                            });
                            return;
                        }
                        // NoController: the DAT could not be opened; the download stays
                        // pending. (A compressed `0xF7E2` is decompressed then stored — item
                        // COMP1; a stream `Decompress` rejects refuses, i.e. Fatal above.)
                        ddd_write::SaveResult::NoController => saved_ok = false,
                    }
                }
                // Retail's `OnSaveRequestFinished`: result 1 in state 2 → `RemovePendingDownload`.
                if self.ddd == DddPhase::Patching && saved_ok {
                    self.remove_pending_download((m.dat_file, m.qdid.1), now, step);
                }
                step.events.push(Event::DddEvent {
                    event: 5,
                    value: size,
                });
            }
            // Item FE3 — `0xF7EB` (§3.6.5.1a): a message object deserialised (it reads
            // nothing when unpacking), then event 2. [DERIVED — item FE3] its value is an
            // uninitialised stack word in retail; ours is 0. No server sends it.
            in_op::DDD_END_DDD => step.events.push(Event::DddEvent { event: 2, value: 0 }),
            // `0xF7E4 DDD_ErrorMessage` → "the cache's error path" — stated nowhere: STOP.
            in_op::DDD_ERROR => step.events.push(Event::DddPatch { opcode }),
            _ => {}
        }
    }

    /// **Item DDD1** — `RemovePendingDownload(qdid)` (`ui/frontend.md` §3.6.5.1b): drop the
    /// (dat file, id)'s pending entry; when its record's last download is gone, write that
    /// DAT's iteration (`SaveIterationList`); when the whole table empties in state 2, state
    /// 3 and the client's `0xF7EA`. A qdid not in the table is a no-op (retail returns false).
    fn remove_pending_download(&mut self, key: ((u32, u32), u32), now: i64, step: &mut Step) {
        let Some(idx) = self.ddd_pending.remove(&key) else {
            return;
        };
        let rec = &mut self.ddd_records[idx];
        rec.remaining = rec.remaining.saturating_sub(1);
        if rec.remaining == 0 {
            let (dat_file, iteration) = (rec.dat_file, rec.iteration);
            if let Some(w) = self.ddd_writer.as_mut() {
                w.save_iteration_list(dat_file, iteration, now);
            }
        }
        if self.ddd_pending.is_empty() && self.ddd == DddPhase::Patching {
            self.ddd = DddPhase::EndSent;
            self.send_blob(QUEUE_DATABASE, &enter::ddd_end(), "DDD_End", step);
        }
    }

    /// **Item DDD1** — `Timer::get_real_time()` for a DAT save's date stamp (`dat/README.md`
    /// §3.9 step 2). The session's wall clock in seconds, 0 before it is set. [DERIVED —
    /// the stamp only affects a patched record's `date_`, which no test exercises.]
    fn ddd_now(&self) -> i64 {
        if self.clock.is_finite() && self.clock > 0.0 {
            self.clock as i64
        } else {
            0
        }
    }

    /// Land every `0xF625 ObjDescEvent` the tree accepted on the object it
    /// re-dresses — A·R101 (`messages-inbound.md` §3.7.9 / `dat/clothing.md` §3.7).
    ///
    /// **This is the only in-session re-dress there is.** `0xF745 ObjectCreate`
    /// and `0xF7DB UpdateObject` both carry a whole `ObjDesc` and rebuild the
    /// object; between one create and the next, this is the one way a hat appears
    /// on a head. A client that ignores it dresses every character correctly at
    /// login and never re-dresses one afterwards — which is what this client did
    /// from B.10 until A·R101.
    ///
    /// The merge law is [`appearance::apply_obj_desc_event`]'s: palettes are
    /// REPLACED, parts and texture maps MERGE. Nothing else on the object is
    /// touched — no position, no physics state, no weenie fields, no motion.
    ///
    /// The **player** takes §3.7.9's second path. `SetPlayerVisualDesc` replaces
    /// the cached player descriptor and raises
    /// `ECM_Character::SendNotice_PlayerObjDescChanged`, which exactly three
    /// classes answer — `gmPaperDollUI`, `gmBarberUI`, `gmCGAppearancePage`. This
    /// client keeps ONE copy of the descriptor (the directory's, above) rather
    /// than retail's second cached one, so what crosses here is the notice:
    /// [`Event::PlayerObjDescChanged`], for those consumers to subscribe to.
    fn apply_obj_desc_changes(&mut self, step: &mut Step) {
        for (gid, desc) in self.inventory.take_obj_desc_changes() {
            self.desc_revs += 1;
            let rev = self.desc_revs;
            let Some(o) = self.objects.get_mut(&gid) else {
                // The gate only accepts an event whose instance stamp EQUALS the
                // one the tree holds, so the tree knows this object; the flat
                // directory can still be behind it (a descriptor-only object
                // never entered here). Nothing to re-dress, and nothing to
                // invent.
                continue;
            };
            o.obj_desc = Some(crate::appearance::apply_obj_desc_event(
                o.obj_desc.as_ref(),
                &desc,
            ));
            o.desc_rev = rev;
            if Some(ObjectId(gid)) == self.player_id {
                step.events
                    .push(Event::PlayerObjDescChanged { gid: ObjectId(gid) });
            }
        }
    }

    /// `ACCObjectMaint::SetWeenieDesc`'s two outputs the tree cannot finish
    /// (`world/inventory.md` §3.10): a `0xF6EA ForceObjdesc` for every object whose
    /// notify-flagged descriptor tried to move it with the resend latch clear —
    /// the bare 8-byte blob on queue 2, as the stub sweep sends it
    /// ([`Session::maintain`]) — and [`Event::DescriptorMovedItem`] for every
    /// `ServerSaysMoveItem(…, 1)` the descriptor path ran (§3.7.4.3's literal broadcast).
    fn apply_descriptor_moves(&mut self, step: &mut Step) {
        for id in self.inventory.take_force_resends() {
            let data = ac_proto::objects::force_objdesc(ObjectId(id));
            self.send_blob(QUEUE_CONTROL, &data, "ForceObjdesc", step);
        }
        for (id, container, owned) in self.inventory.take_move_notices() {
            step.events.push(Event::DescriptorMovedItem {
                object: ObjectId(id),
                owned,
            });
            // Items LC1/LC2: the same notice reaches `CPlayerSystem` (§3.7.4.3).
            self.login_complete_move_notice(id, container, step);
        }
    }

    /// `CPhysicsObj::set_hidden` (`world/portalspace.md` §8.1.2) — what the tree
    /// could not finish: the directory's copy of the word, and the notice.
    ///
    /// The **tree** owns the `PhysicsState` word: it is what builds the changed mask,
    /// what dispatches on `HIDDEN_PS` alone, and what writes step 4's collision swap
    /// on top of the word the server sent. So the word it holds after `set_hidden` IS
    /// the object's word, and the flat directory's copy is refreshed from it here
    /// rather than left holding the server's unmodified one — which is what
    /// `collision.md` §3.13's three-arm table reads.
    ///
    /// What crosses to the App is a notice, not the data, for the same reason
    /// [`Event::PlayerObjDescChanged`] is one: step 2 needs the object's
    /// `PhysicsScriptTable` out of the DAT, and neither the DAT nor the script queue
    /// belongs to the session driver.
    fn apply_hidden_changes(&mut self, step: &mut Step) {
        for (gid, hidden, from_create, word) in self.inventory.take_hidden_changes() {
            if let (Some(node), Some(o)) = (self.inventory.get(gid), self.objects.get_mut(&gid)) {
                o.state = node.state;
            }
            // Named on the console at the EDGE, so a live run says which carrier
            // moved the bit and on whom — the measurement PS5b needed and did not
            // have (`world/portalspace.md` §8.1.1).
            say!(
                self.quiet,
                "HIDDEN_PS {} on {gid:#010x}{} — carrier: {}",
                if hidden { "SET" } else { "CLEARED" },
                if Some(ObjectId(gid)) == self.player_id {
                    " (the local player)"
                } else {
                    ""
                },
                if from_create {
                    "the create's PhysicsDesc.state (0xF745/0xF7DB)"
                } else {
                    "0xF74B SetState"
                }
            );
            step.events.push(Event::SetHidden {
                gid: ObjectId(gid),
                hidden,
                from_create,
                word,
            });
        }
    }

    /// The half of an [`ObjDescTrace`] that must be read before the gate runs —
    /// the event's own fields and the stamps it will be compared against.
    ///
    /// `None` for every message that is not a `0xF625`, which is what keeps the
    /// trace off the movement stream.
    fn obj_desc_trace_operands(&self, msg: &ObjectMessage) -> Option<ObjDescTrace> {
        let ObjectMessage::ObjDescEvent { gid, desc, ts } = msg else {
            return None;
        };
        let node = self.inventory.get(gid.0);
        Some(ObjDescTrace {
            gid: *gid,
            is_player: Some(*gid) == self.player_id,
            ts1: ts.instance_ts,
            stored_instance: node.map_or(0, |n| n.update_times[ac_inventory::ts::INSTANCE]),
            ts2: ts.kind_ts,
            stored_objdesc: node.map_or(0, |n| n.update_times[ac_inventory::ts::OBJDESC]),
            known: node.is_some(),
            parts: desc
                .ap_changes
                .iter()
                .map(|a| (a.part_index, a.part_id))
                .collect(),
            textures: desc
                .tm_changes
                .iter()
                .map(|t| (t.part_index, t.old_tex_id, t.new_tex_id))
                .collect(),
            palette: desc.palette_id,
            subpalettes: desc
                .subpalettes
                .iter()
                .map(|s| (s.sub_id, s.offset, s.numcolors))
                .collect(),
            // Filled in by `finish_obj_desc_trace`, after the apply.
            verdict: ObjDescVerdict::Queued,
            merged_parts: None,
        })
    }

    /// The other half: §3.6's verdict, and what the object wears now.
    ///
    /// The verdict cannot be read off [`Dispatch`] alone. `Processed { mutated:
    /// false }` is the interesting refusal — the instance gate passed and the
    /// **strictly newer** OBJDESC_TS gate turned it away — and that is precisely
    /// one of the two shapes an un-equip could be taking here, so it gets its own
    /// name rather than being folded into "processed".
    fn finish_obj_desc_trace(&self, mut t: ObjDescTrace, dispatch: Dispatch) -> ObjDescTrace {
        t.verdict = match dispatch {
            Dispatch::Processed { mutated: true } => ObjDescVerdict::Applied,
            Dispatch::Processed { mutated: false } => ObjDescVerdict::RefusedStaleObjDescTs,
            Dispatch::Queued => ObjDescVerdict::Queued,
            Dispatch::OldInstance => ObjDescVerdict::OldInstance,
            Dispatch::Ignored => ObjDescVerdict::Queued,
        };
        if t.verdict == ObjDescVerdict::Applied {
            t.merged_parts = self
                .objects
                .get(&t.gid.0)
                .and_then(|o| o.obj_desc.as_ref())
                .map(|d| {
                    d.ap_changes
                        .iter()
                        .map(|a| (a.part_index, a.part_id))
                        .collect()
                });
        }
        t
    }

    /// Feed one already-reassembled q10 blob straight into the object dispatch,
    /// as the transport would have delivered it.
    ///
    /// **This exists for the offline gates and is a declared substitution**
    /// (`CLAUDE.md`: say where a gate runs a different path than production).
    /// Everything from [`Session::handle_object_blob`] onward — the decode, the
    /// tree, the two §3.7.9 gates, the re-dress and the events — is production's
    /// own; what is skipped is the datagram, its checksum and the fragment
    /// reassembly, which `net-enterworld` gates over a real capture.
    pub fn on_object_blob(&mut self, blob: &[u8]) -> Step {
        let mut step = Step::default();
        self.handle_object_blob(blob, &mut step);
        step
    }

    /// **Item OA1** — point every receiver slot (the server and the connect-ack
    /// listener, ports kept) at `127.0.0.1`, so an offline App built over a replayed
    /// capture can send nowhere but this machine: a capture's referral names the real
    /// world server it was taken against. Offline only ([`crate::play::app::build_offline_app`]).
    ///
    /// **Item XT1 (BACKLOG TM1):** each filled slot's `m_Addr` too — the seat's datagrams
    /// arrive from loopback, and `VerifyHeader` binds a datagram to the slot its header's
    /// `recID_` names, checking that slot's IPv4 address (`session.md` §3.2, items NG3 / NG4).
    /// A world stream riding the Logon slot then binds to that slot and its keystream, as live
    /// (the replay that decides TM1's `ChecksumMismatch` is owed while testing is paused).
    #[doc(hidden)]
    pub fn repoint_to_loopback(&mut self) {
        let lo = IpAddr::from([127, 0, 0, 1]);
        self.login_server.set_ip(lo);
        for c in &mut self.receivers {
            c.server.set_ip(lo);
            if let Some(a) = c.connect_ack_to.as_mut() {
                a.set_ip(lo);
            }
            if let Some(a) = c.addr.as_mut() {
                a.set_ip(lo);
            }
        }
        for e in &mut self.referral_queue {
            e.server_addr.set_ip(lo);
        }
    }

    /// **Items LC2 / U80** — `ACCObjectMaint::CreateObject` for the directory
    /// (`net/messages-outbound.md` §3.7.4.3's rows 1 / 3 / 5; item TP4's teardown
    /// when the id is held): a fresh record, whatever the message was.
    fn create_known(&mut self, oc: &objects::ObjectCreate, step: &mut Step) {
        // **Item TP4** — a create for a gid the client already holds is a teardown
        // followed by a build, never an overwrite of the record with the body left
        // running — `Motions::observe` returns early for a gid it already tracks and
        // ignores the create's own cell and frame, so without it the re-created object
        // keeps the old one's position, sim and sticky state.
        // **Item FX2** — `world/objects.md` §3.8.1 (A·R412): the replacing arm (a newer
        // instance stamp, any `0xF7DB`, a weenie-only gid) is vtable `+0x1C`
        // `ACCObjectMaint::DeleteObject(gid)` — EXACTLY the `0xF747` teardown — then a fresh
        // create: the qualities record, the old instance's queued blobs (released, never
        // replayed onto the new one), and every holder of the old object (the event, with
        // the weenie). The tree ran its own `DeleteObject` + `CreateObject` in `apply`; the
        // wire placement (written by the caller) is already the new create's.
        let replacing = self.objects.contains_key(&oc.gid.0);
        if replacing {
            self.qualities.remove(oc.gid.0);
            self.stub_queue.remove(&oc.gid.0);
            // Item FX6 — A·R425's one law for the three parking stores: the counters die
            // with the object, and the replace IS the old object's `DeleteObject` (its
            // weenie's `TSRecv` goes with it, as at `delete_object`).
            self.ts_recv.remove(&oc.gid.0);
            step.events.push(Event::ObjectTornDown {
                gid: oc.gid.0,
                weenie: true,
            });
        }
        // §3.5.1 again: a quality update for an object the client has not
        // created is discarded, so the store learns about an object the
        // moment the world does.
        self.qualities.ensure(oc.gid.0);
        self.objects.insert(
            oc.gid.0,
            KnownObject {
                gid: oc.gid,
                name: oc.weenie.name.clone(),
                plural_name: oc.weenie.plural_name.clone(),
                wcid: oc.weenie.wcid,
                object_type: oc.weenie.object_type,
                spell_id: oc.weenie.spell_id,
                stack_size: oc.weenie.stack_size,
                value: oc.weenie.value,
                max_stack_size: oc.weenie.max_stack_size,
                use_radius: oc.weenie.use_radius,
                cooldown_id: oc.weenie.cooldown_id,
                cooldown_duration: oc.weenie.cooldown_duration,
                items_capacity: oc.weenie.items_capacity,
                containers_capacity: oc.weenie.containers_capacity,
                position: oc.physics.pos,
                setup_id: oc.physics.setup_id,
                scale: oc.physics.object_scale,
                // Item OD1 (U72): `set_description` writes the floor from
                // the wire's `TRANSLUCENCY`; a create without it keeps the
                // constructor's 0.0 (`render/camera.md` §3.7.1 item 2).
                translucency_original: oc.physics.translucency.unwrap_or(0.0),
                icon_id: (oc.weenie.icon_id != 0).then_some(oc.weenie.icon_id),
                icon_underlay: oc.weenie.icon_underlay,
                icon_overlay: oc.weenie.icon_overlay,
                effects: oc.weenie.effects.unwrap_or(0),
                obj_desc: Some(oc.obj_desc.clone()),
                desc_rev: {
                    self.desc_revs += 1;
                    self.desc_revs
                },
                material_type: oc.weenie.material_type.unwrap_or(0),
                stamps: Default::default(),
                blip_color: oc.weenie.blip_color.unwrap_or(0),
                radar_enum: oc.weenie.radar_enum.unwrap_or(0),
                hook_type: oc.weenie.hook_type.unwrap_or(0),
                hook_item_types: oc.weenie.hook_item_types.unwrap_or(0),
                monarch: oc.weenie.monarch,
                pet_owner: oc.weenie.pet_owner,
                burden: oc.weenie.burden,
                // Item HB1 (§3.16.2): fields 22 / 26 / 27 of the create — a fresh
                // stamper with them (`stamps` above), so the first `0x0248` is
                // accepted whatever its sequence.
                pscript: oc.weenie.pscript.unwrap_or(0),
                house_owner_iid: oc.weenie.house_owner_iid.unwrap_or(0),
                house_restrictions: oc.weenie.house_restrictions.clone(),
                state: oc.physics.state,
                phstable_id: oc.physics.phstable_id,
                stable_id: oc.physics.stable_id,
                mtable_id: oc.physics.mtable_id,
                forward_index: forward_index_of(&oc.physics),
                movement_arm: movement_of(&oc.physics).0,
                style_index: movement_of(&oc.physics).2,
                movement_body: movement_body_of(&oc.physics),
                friction: oc.physics.friction,
                elasticity: oc.physics.elasticity,
                velocity: oc.physics.velocity,
                omega: oc.physics.omega,
                default_script: oc.physics.default_script,
                default_script_intensity: oc.physics.default_script_intensity,
                // §3.7.4 field 4 — the create's own z, never overwritten
                // by the rest position that follows it.
                create_pos: oc.physics.pos,
                position_updates: 0,
                first_position_update: None,
                movement_ts: oc.physics.timestamps[ac_inventory::ts::MOVEMENT],
                server_control_ts: oc.physics.timestamps[ac_inventory::ts::SERVER_CONTROLLED_MOVE],
                movement_note: movement_note_of(&oc.physics),
                movement_autonomous: oc.physics.movement.as_ref().is_some_and(|(_, a)| *a != 0),
                last_position_update: None,
                // Item GS1: `update_times[4]` from the create's own stamps (§3.7.4).
                teleport_ts: oc.physics.timestamps[ac_inventory::ts::TELEPORT],
                last_position_teleport_newer: false,
            },
        );
        self.house_rev += 1;
        if oc.weenie.house_restrictions.is_some() || oc.weenie.house_owner_iid.is_some() {
            self.house_notes.push(format!(
                "house {:#010x} created: owner {:#010x} pscript {:#x} db {}",
                oc.gid.0,
                oc.weenie.house_owner_iid.unwrap_or(0),
                oc.weenie.pscript.unwrap_or(0),
                restriction_db_summary(oc.weenie.house_restrictions.as_ref())
            ));
        }
        self.described.push(oc.gid.0);
        // Item CN1 (tooling): an instrument — one line per create that
        // carries `TRANSLUCENCY` or a `CLOAKED_PS` state word (OD1's two owner
        // terms), so a log names which objects float and which cloak. Prints only.
        let cloaked = oc.physics.state & ac_inventory::enums::CLOAKED_PS != 0;
        if oc.physics.translucency.is_some() || cloaked {
            say!(
                self.quiet,
                "create: {:#010x} \"{}\" state {:#010x} — TRANSLUCENCY {}, {} ({})",
                oc.gid.0,
                oc.weenie.name.text(),
                oc.physics.state,
                oc.physics
                    .translucency
                    .map_or_else(|| "absent".to_string(), |t| format!("{t:.3}")),
                if cloaked { "CLOAKED" } else { "not cloaked" },
                if replacing { "replacing" } else { "fresh" },
            );
        }
        if Some(oc.gid) == self.player_id && !self.player_created {
            self.player_created = true;
            self.player_timestamps = oc.physics.timestamps;
            // §3.7.1: the initial position is the pos field of the player's
            // own create; every captured entry carries it.
            if let Some(pos) = oc.physics.pos {
                self.player_position = Some(pos);
                // `PlayerPositionUpdated(1, FLT_MAX)` — reached from
                // `HandleCreateObject` when the created object IS the
                // player (`portalspace.md` §3.2/§4.1). It CLEARS all three
                // words; the latch is armed later, by
                // [`Session::arm_arrival`], on the first tick past the cell
                // load. Arming it here is what made this client's `0x00A1`
                // leave at 0.78 s instead of at the end of the ladder.
                self.position_update_complete = false;
                self.teleport_pending = false;
                self.arrival_pending = false;
                step.events.push(Event::InWorld {
                    gid: oc.gid,
                    position: pos,
                });
            }
        }
        // Item SF3: `makeObject`'s `InitDefaults` (`render/particles.md` §3.1) comes
        // before the parked effects below, so its default script heads the queue.
        step.events.push(Event::ObjectCreated {
            gid: oc.gid.0,
            replacing,
        });
        // Item LF3 — `ProcessObjectNetBlobs`' first act, the weenie's `process_netblobs`
        // (`ui/frontend.md` §3.6.5.3 items 3 / 3a): the parked queue-9 run released while its
        // head is `last` or `last + 1` from `last` 0 (no test against the create's stamps).
        let released = self.process_netblobs(oc.gid.0, step);
        // Item CI1: the burst, said — and a create that left blobs parked behind a gap.
        if released > 0
            || self
                .ts_recv
                .get(&oc.gid.0)
                .is_some_and(|t| !t.held.is_empty())
        {
            self.print_ordering_release(oc.gid.0, "its create", released);
        }
        // §3.7.1 / §3.10.5 (item SF1) and `world/objects.md` §3.8.1 (A·R412, item FX2):
        // `ProcessObjectNetBlobs` — the object's ONE list (item UQ2), detached, every blob
        // re-dispatched IN ARRIVAL ORDER through the dispatcher (`DispatchSmartBoxEvent`), each
        // through its own gates on the new object: an effect plays; a `0xF747` meets
        // `HandleDeleteObject`'s stamp gate (equal → delete; newer → queued again, now on the
        // live object; older → dropped); a tree message meets §3.6's gate; a create queued under
        // this parent is the child's create. A blob after a replayed delete finds no live
        // object and is queued again (`QueueBlobForObject`, a fresh stub).
        if let Some(parked) = self.stub_queue.remove(&oc.gid.0) {
            for blob in parked {
                // Item CRPH1: the harness's attribution brackets each entry's delivery.
                let key = Some((blob_opcode(&blob), None));
                self.mark_ordering(key, OrderingNote::Released, step);
                self.handle_object_blob(&blob, step);
                self.mark_ordering(key, OrderingNote::ReleaseDone, step);
            }
        }
    }

    /// **Item LC2** — `HandleCreateObject`'s delta arm for the directory: an
    /// equal-instance `0xF745` of a held id, applied in place (§3.7.4.3 row 2).
    fn describe_in_place(&mut self, oc: &objects::ObjectCreate, step: &mut Step) {
        if let Some(o) = self.objects.get_mut(&oc.gid.0) {
            o.name = oc.weenie.name.clone();
            o.object_type = oc.weenie.object_type;
            o.spell_id = oc.weenie.spell_id;
            o.stack_size = oc.weenie.stack_size;
            o.value = oc.weenie.value;
            o.max_stack_size = oc.weenie.max_stack_size;
            o.use_radius = oc.weenie.use_radius;
            o.cooldown_id = oc.weenie.cooldown_id;
            o.cooldown_duration = oc.weenie.cooldown_duration;
            o.items_capacity = oc.weenie.items_capacity;
            o.containers_capacity = oc.weenie.containers_capacity;
            o.setup_id = oc.physics.setup_id.or(o.setup_id);
            // Item LC2: the delta arm writes no floor and runs no
            // `set_description` (`render/camera.md` §3.7.1 item 2 (d)/(f));
            // an `0xF7DB` is `create_known`'s rebuild now, not this.
            // Item SCALE1: and so no `SetScaleInternal` — `world/objects.md` §3.8.1's in-place
            // arm is `UpdateVisualDesc`, the position / parent, movement, `DoSetState`,
            // `DoVectorUpdate` deltas and `SetWeenieDesc`; the held `m_scale` stands (a
            // `ScaleHook`'s write included). Before SCALE1 this arm re-wrote it from the desc.
            if oc.weenie.icon_id != 0 {
                o.icon_id = Some(oc.weenie.icon_id);
            }
            o.obj_desc = Some(oc.obj_desc.clone());
            self.desc_revs += 1;
            o.desc_rev = self.desc_revs;
            o.icon_underlay = oc.weenie.icon_underlay;
            o.icon_overlay = oc.weenie.icon_overlay;
            o.effects = oc.weenie.effects.unwrap_or(0);
            // `SetWeenieDesc(…, 1)` opens with `PublicWeenieDesc::operator=`, which copies
            // `_bitfield` whole — so a re-sent create re-derives the PK bits from its own word,
            // whatever an earlier Int 134 said (`world/inventory.md` §3.14.11 item 4, item PK1).
            // (the word itself: `InventoryModel::set_weenie_desc`'s copy, item BF2).
            o.material_type = oc.weenie.material_type.unwrap_or(0);
            // The same `operator=` copies the barrier's three fields (item HB1, §3.16.2).
            o.pscript = oc.weenie.pscript.unwrap_or(0);
            o.house_owner_iid = oc.weenie.house_owner_iid.unwrap_or(0);
            o.house_restrictions = oc.weenie.house_restrictions.clone();
            self.house_rev += 1;
            if let Some(p) = oc.physics.pos {
                o.position = Some(p);
            }
            // §3.9's re-describe carries a whole `PhysicsDesc`, so the
            // three physics fields are refreshed with the rest of it.
            o.state = oc.physics.state;
            o.phstable_id = oc.physics.phstable_id.or(o.phstable_id);
            // `set_description` releases the table and loads the wire's (item SN2).
            o.stable_id = oc.physics.stable_id;
            o.mtable_id = oc.physics.mtable_id.or(o.mtable_id);
            // Item GS1: the re-describe's teleport stamp advances `update_times[4]` when
            // newer (the same newer-only law every stamp slot keeps; item PCRE2: the 16-bit
            // `is_newer`, `messages-inbound.md` §3.7.1).
            let tts = oc.physics.timestamps[ac_inventory::ts::TELEPORT];
            if ac_inventory::enums::is_newer(o.teleport_ts, tts) {
                o.teleport_ts = tts;
            }
        }
        // Item DR1 / PCRE2 — `physics/animation.md` §3.19 step 6, `movement.md` §3.10 ¶"Which path
        // a carrier takes" (the in-place row), `world/objects.md` A·R412: when the desc carries a
        // payload, the 6-arg `CPhysics::SetObjectMovement` for EVERY held object — gate 1 stores
        // `[1]`, gate 2 `[5]`, an equal movement stamp changes nothing — its answer discarded.
        if movement_of(&oc.physics).0 && self.objects.contains_key(&oc.gid.0) {
            self.describe_in_place_movement(oc, step);
        }
        // Item FT2b: the re-describe's position is adopted (`SetPositionInternal`).
        if oc.physics.pos.is_some() && self.objects.contains_key(&oc.gid.0) {
            self.objects.note_position_write(oc.gid.0);
        }
    }

    /// **Item PCRE2** — the in-place arm's movement (§3.10 ¶"Which path a carrier takes"):
    /// the create's payload as the 6-arg `SetObjectMovement` takes it. A non-player is gated
    /// here on its directory stamps (`Directory::note_movement`, the `0xF74C` gates); the
    /// player's goes to his `MoveDriver`, which holds his stamps (`on_in_place_movement`).
    fn describe_in_place_movement(&mut self, oc: &objects::ObjectCreate, step: &mut Step) {
        let gid = oc.gid.0;
        let mts = oc.physics.timestamps[ac_inventory::ts::MOVEMENT];
        let sts = oc.physics.timestamps[ac_inventory::ts::SERVER_CONTROLLED_MOVE];
        let fwd = forward_index_of(&oc.physics);
        let event = oc
            .physics
            .movement
            .as_ref()
            .and_then(|(bytes, autonomous)| {
                let payload = ac_proto::movement::MovementPayload::decode(bytes).ok()?;
                Some(Box::new(ac_proto::movement::MovementEvent {
                    gid,
                    instance_ts: oc.physics.timestamps[ac_inventory::ts::INSTANCE],
                    movement_ts: mts,
                    server_control_ts: sts,
                    autonomous: *autonomous != 0,
                    position: None,
                    payload,
                }))
            });
        let the_player = Some(oc.gid) == self.player_id;
        let held = self.objects.get(&gid).map_or(0, |o| o.movement_ts);
        let applied = the_player || self.objects.note_movement(gid, fwd, mts, sts);
        if applied && !the_player {
            if let (Some(body), Some(o)) =
                (movement_body_of(&oc.physics), self.objects.get_mut(&gid))
            {
                o.movement_body = Some(body);
            }
        }
        if applied {
            step.events.push(Event::CreateMovement {
                gid,
                forward_index: fwd,
                event,
            });
        }
        if self.inventory.bitfield(gid).unwrap_or(0) & crate::doors::BF_DOOR != 0 {
            say!(self.quiet,
                "door {gid:#010x}: re-create at an equal instance (the update arm, §3.19 step 6): movement stamp {mts} vs held {held} — {}, forward_command {fwd:?}",
                if applied { "applied" } else { "not newer, ignored" },
            );
        }
    }

    /// Item EXT1 seam 1: the handler, then the record that it ran (`Step::delivered`).
    fn handle_object_blob(&mut self, blob: &[u8], step: &mut Step) {
        self.handle_object_blob_inner(blob, step);
        step.delivered.push((10, blob.to_vec()));
    }

    /// The q10 object dispatch (WE·R3, inbound §3.7): the PlayerCreate gate, the
    /// player's own ObjectCreate carrying the placing position, and — since C6.2 —
    /// the **inventory tree**, which every one of these messages feeds.
    fn handle_object_blob_inner(&mut self, blob: &[u8], step: &mut Step) {
        // Item FX6 (LF5) — `ui/frontend.md` §3.6.5.3 item 6: before his create the player's
        // `0xF748` / `0xF74C` find no object and `QueueBlobForObject` parks them on his gid —
        // the object's `netblob_list`, which `ProcessObjectNetBlobs` replays AFTER the
        // weenie's `process_netblobs` (the `0x0013` run), in arrival order with the rest.
        // **Item UQ1** — `messages-inbound.md` §3.7.1 "Object-keyed queueing": the same for
        // ANY gid with no live object (`GetObjectA` null → status 4), not the player's alone.
        if let Some(gid) = physics_carrier_gid(blob) {
            if !self.objects.contains_key(&gid) {
                self.queue_on_stub(gid, blob.to_vec(), step);
                return;
            }
        }
        let decoded = ObjectMessage::decode(blob);
        // The tree first, and from the *same* decode: `ac-inventory` owns the
        // mutation law (§3.6's three-way gate, §3.9's create paths, §3.10's
        // `ServerSaysMoveItem` and its deferral), so this layer only routes.
        // The trace's operands, read BEFORE the gate runs: the stored stamps are
        // what the gate compares against, and applying the event moves them.
        // Reading them afterwards would print the answer as the question
        // (roadmap: re-dress on UNEQUIP).
        let mut pre = None;
        let mut dispatch = Dispatch::Ignored;
        // Items LC2 / U80 (`net/messages-outbound.md` §3.7.4.3's table,
        // `render/camera.md` §3.7.1 item 2 (f)): the arm `HandleCreateObject`
        // takes, read from the tree BEFORE it applies — the directory below
        // follows the same answer.
        let create_route = match &decoded {
            Ok(ObjectMessage::ObjectCreate(oc)) => Some(self.inventory.create_route(
                oc.gid.0,
                oc.physics.timestamps[ac_inventory::ts::INSTANCE],
                false,
            )),
            Ok(ObjectMessage::UpdateObject(oc)) => Some(self.inventory.create_route(
                oc.gid.0,
                oc.physics.timestamps[ac_inventory::ts::INSTANCE],
                true,
            )),
            _ => None,
        };
        if let Ok(msg) = &decoded {
            let clears = clears_gate_from_q10(msg);
            pre = self.obj_desc_trace_operands(msg);
            dispatch = self.inventory.apply(msg);
            // §3.8.4: only the create/update route reaches a clearing site. When it
            // does, say so — a descriptor that moves the awaited item is the server's
            // answer just as much as a `0x0022` is, and a caller that only watched the
            // q9 answers would see the gate fall open with nothing having "arrived".
            if let Some(id) = clears {
                if self.record_response(id) {
                    step.events.push(Event::ItemGateCleared {
                        object: ObjectId(id),
                        via_descriptor: true,
                    });
                }
            }
        }
        if let Ok(ObjectMessage::ObjectCreate(oc)) | Ok(ObjectMessage::UpdateObject(oc)) = &decoded
        {
            self.wire_placement.insert(
                oc.gid.0,
                (
                    oc.weenie.container_id.unwrap_or(0),
                    oc.weenie.wielder_id.unwrap_or(0),
                ),
            );
        }
        // **Item UQ2** — `QueueBlobForObject` returned 4 (`NETBLOB_QUEUED`): the whole blob joins
        // the ONE list of the object the tree names (`world/objects.md` §3.8.1), behind whatever
        // is already on it, and the handler stops there — the create re-dispatches it.
        if dispatch == Dispatch::Queued {
            if let Some(on) = self.inventory.queued_on() {
                self.queue_on_stub(on, blob.to_vec(), step);
            }
            if let Some(t) = pre {
                step.events.push(Event::ObjDescEventSeen(Box::new(
                    self.finish_obj_desc_trace(t, dispatch),
                )));
            }
            return;
        }
        match decoded {
            Ok(ObjectMessage::PlayerCreate { gid }) => {
                if self.player_id.is_none() {
                    self.player_id = Some(gid);
                    // `messages-inbound.md` §3.9.6: the combat model needs the local
                    // player's id to know that a `0x01AC` is about *us*.
                    self.combat.set_player(gid);
                    // §3.10.5: a `PS_Fizzle` is attributable only by its `gid`.
                    self.casts.set_player(gid);
                    // `types/updates.md` §3.5.1: "private" means this id.
                    self.qualities.set_player(gid.0);
                    // M10: all three social models key on the local player's id —
                    // the chat model to know whether a soul emote is its own
                    // (§3.13.2), the roster to tell "you left" from "someone left"
                    // (§3.14.5) and the tree to answer §3.15.4's Break/Swear laws.
                    self.chat.player_id = gid.0;
                    self.fellowship = FellowshipModel::new(gid);
                    self.allegiance = AllegianceModel::new(gid);
                    // M11: the trade window's who-branches and the initiator
                    // computation compare against the own id (§3.17.3/§3.17.5).
                    self.trade_window = Some(TradeWindow::new(gid));
                    step.events.push(Event::EnteringWorld { gid });
                }
            }
            // Items LC2 / U80: one create arm, routed by the stamp. An older-stamp
            // `0xF745` applies nothing; an equal-stamp one is the delta arm, in
            // place; a newer stamp, every `0xF7DB` of a held id, and anything the
            // client does not hold are `CreateObject` (a held id torn down first).
            Ok(ObjectMessage::ObjectCreate(oc)) | Ok(ObjectMessage::UpdateObject(oc)) => {
                // Item ST7b — `world/inventory.md` §3.9 / `messages-inbound.md` §3.7.1: a
                // create naming a parent the client does not know is QUEUED under that
                // parent (`QueueBlobForObject`, item UQ2: on the parent's one list, above) —
                // no object exists until the parent's create re-dispatches it here.
                match create_route {
                    Some(ac_inventory::CreateRoute::Old) => {}
                    Some(ac_inventory::CreateRoute::Delta) => self.describe_in_place(&oc, step),
                    _ => self.create_known(&oc, step),
                }
            }
            Ok(ObjectMessage::UpdatePosition { gid, pos }) => {
                let position = objects::Position {
                    objcell_id: pos.objcell_id,
                    origin: pos.origin,
                    quat: pos.quat,
                };
                // Diagnostic only (see the fields): what a live capture needs to
                // say "the shard sent no rest position" as an observation rather
                // than an inference. §3.7.6's `has_contact` is the flag that marks
                // one as grounded.
                // Item GS1 — `MoveOrTeleport`'s gates 1–2 on the teleport stamp run in the
                // directory (`Directory::record_position_update`): an OLDER stamp drops
                // the message here; a NEWER one marks the update for the sims' teleport
                // arm. The `0xF748`'s velocity is never read for a non-player
                // (`physics/collision.md` §3.10.1 (c) 2) — nothing below takes it.
                let verdict = self.objects.record_position_update(
                    gid.0,
                    position,
                    (pos.origin[2], pos.has_contact),
                    pos.teleport_ts,
                );
                if verdict == crate::directory::TeleportVerdict::Older
                    && Some(gid) != self.player_id
                {
                    return;
                }
                if Some(gid) == self.player_id {
                    let was_placed = self.player_position.is_some();
                    self.player_position = Some(position);
                    // A position-less create followed by an UpdatePosition still
                    // places the character.
                    if self.player_created && !was_placed {
                        // The same `PlayerPositionUpdated`, one message later.
                        self.position_update_complete = false;
                        self.teleport_pending = false;
                        self.arrival_pending = false;
                        step.events.push(Event::InWorld { gid, position });
                    } else {
                        // §3.7.4.2: `PlayerPositionUpdated` is one of the two
                        // writers that clear "teleport pending". It does NOT arm
                        // the arrival — `portalspace.md` §3.2's pattern is
                        // "`0xF751` opens the gate, the position that follows it
                        // closes it, and the next tick PAST THE CELL LOAD arms the
                        // latch", and that last step is [`Session::arm_arrival`].
                        //
                        // **Item ARRIVE2 (6) / the triage's D4** (`portalspace.md` §5
                        // row 4): the position that closes the gate is the teleport
                        // ARM — a `0xF748` carrying a NEWER teleport stamp
                        // (`TeleportPlayer`), not any position while pending. An
                        // older/equal-stamp `0xF748` after the `0xF751` (ACE never
                        // orders it so, but a reorder could) no longer closes the gate
                        // early; the next newer-stamp update does.
                        if self.teleport_pending
                            && verdict == crate::directory::TeleportVerdict::Newer
                        {
                            self.teleport_pending = false;
                            self.position_update_complete = false;
                        }
                        // The server moving US: the caller decides whether that is a
                        // correction (`movement.md` §3.11) or an expected teleport.
                        step.events.push(Event::ServerPosition { pos });
                    }
                }
            }
            // `world/inventory.md` §3.5: an object leaving the world. The directory can
            // finally be pruned -- the payload it needed is specced now.
            Ok(ObjectMessage::ObjectDelete { object_id, .. }) => {
                // **Item TP4** — `world/objects.md` §3.8.1's FIRST deletion
                // entry point: `ACCObjectMaint::DeleteObject` is the only
                // rel32 caller of `CObjectMaint::DeleteObject(gid)`, which
                // calls the `CPhysicsObj*` overload. Pruning the directory
                // alone left the body simulating: the draw and the collision
                // list are rebuilt from the directory each tick and did drop
                // it, but `Motions` kept stepping it, and a later create of
                // the same gid inherited that stale body whole.
                // Item OM1: the tree ran §3.6's gate above; an OLDER instance
                // stamp deletes nothing, in the tree or here.
                // Item FX2 (§3.8.1, A·R412): an unknown gid (a stub is not live) or a NEWER
                // stamp is `QueueBlobForObject` — the delete joins the gid's one list BEHIND
                // whatever is already there (item UQ2: queued above, before this match).
                match dispatch {
                    Dispatch::OldInstance | Dispatch::Queued => {}
                    _ => step.events.push(self.delete_object(object_id.0)),
                }
            }
            // The three item-state events (§3.2–§3.4) and `UpdateObject` (§3.9) have
            // already gone into the tree above; the flat directory has nothing to
            // learn from them beyond an updated descriptor, which `UpdateObject`
            // carries.
            Ok(ObjectMessage::ParentEvent { .. }) => {}
            // Item W1 (PU1): the tree's `leave_world` ran (`inventory.md` §3.3) — its
            // lost-cell / destruction-queue half is the play layer's.
            Ok(ObjectMessage::PickupEvent { object_id, .. }) => {
                if dispatch == (Dispatch::Processed { mutated: true }) {
                    step.events.push(Event::LeftWorld { gid: object_id.0 });
                }
            }
            // Both A·R101 messages are already through the tree above: `0xF625`'s
            // accepted descriptors come back out of `apply_obj_desc_changes`, and
            // `0xF74E`'s accepted vectors out of `apply_vector_updates` (both
            // called after the match, so a REPLAYED one is not missed). §3.7.10
            // has no UI notice and no render-side consumer -- the body's
            // vectors are integrated by the physics tick, and the local
            // player's copy is discarded by the tree's veto.
            Ok(ObjectMessage::ObjDescEvent { .. }) | Ok(ObjectMessage::VectorUpdate { .. }) => {}
            // `0xF74B SetState` REPLACES the whole `PhysicsState` word — it is
            // not a set/clear delta (`world/inventory.md` §3.4). Kept because
            // `collision.md` §3.13's three-arm table reads it. It is never a
            // door: §3.7.11's negative is that not one of 3,042,266 retail
            // `0xF74B` is addressed to one, which is exactly why an opening
            // door has to be answered by geometry and not by this.
            Ok(ObjectMessage::SetState {
                object_id, state, ..
            }) => {
                if let Some(o) = self.objects.get_mut(&object_id.0) {
                    // Item PD1: an edge at arrival (the tree queues its own write too).
                    if o.state != state {
                        self.state_events.push(object_id.0);
                    }
                    o.state = state;
                }
            }
            Ok(ObjectMessage::Other { opcode, payload }) => {
                self.handle_object_other(opcode, &payload, step)
            }
            Err(e) => step.events.push(Event::DecodeError {
                queue_id: 10,
                error: e.to_string(),
            }),
        }
        // A·R101. `messages-inbound.md` §3.7.9: every `0xF625` the tree accepted --
        // through this dispatch AND through any replay the same call unblocked,
        // which is why the model queues them rather than answering one `Dispatch`.
        // `ac-inventory` owns the two clocks and the gates; the descriptor is the
        // world directory's, so the apply lands here.
        //
        // **It runs AFTER the match**, so the descriptor merges onto the directory's entry the
        // match above made or kept. A `0xF625` for an object the client has not been told
        // about is on the gid's one list (item UQ2) and comes back through this body at the
        // create, after the create's own ObjDesc is in place — retail's order.
        self.apply_obj_desc_changes(step);
        // …and every `0xF74E` the tree accepted (item RJ1), for the same reason.
        for (gid, velocity, omega) in self.inventory.take_vector_updates() {
            step.events.push(Event::VectorUpdate {
                gid: ObjectId(gid),
                velocity,
                omega,
            });
        }
        // …and every `HIDDEN_PS` transition the same walk dispatched, from BOTH of
        // §8.1.1's carriers: `0xF74B SetState` above, and the `PhysicsDesc.state` of
        // a create or `0xF7DB UpdateObject` through the tree's `apply_full` — the
        // second is the one an arriving stranger uses, and a client that implements
        // only the first draws a solid body standing still for the whole of that
        // character's portal space.
        self.apply_hidden_changes(step);
        // …and item PD1: every changed state word, queued at its arrival for the App's
        // `set_state` edges (`render/lighting.md` §3.2.1(b)).
        let changed = self.inventory.take_state_changes();
        self.state_events.extend(changed);
        // …and `world/inventory.md` §3.10's descriptor route to
        // `ServerSaysMoveItem`: the resend each notify-flagged move asked for, and
        // the notify broadcast. Drained after the match for the same reason as the
        // two above.
        self.apply_descriptor_moves(step);
        // …and the trace last of all, so `merged_parts` is what the object
        // actually ended up wearing rather than what it wore a step ago.
        if let Some(t) = pre {
            step.events.push(Event::ObjDescEventSeen(Box::new(
                self.finish_obj_desc_trace(t, dispatch),
            )));
        }
    }

    /// The q10 opcodes outside the entry path that a moving client must still read:
    /// the two movement carriers (`movement.md` §3.10) and the teleport signal. An
    /// object delete keeps the directory honest.
    fn handle_object_other(&mut self, opcode: u32, payload: &[u8], step: &mut Step) {
        use ac_proto::objects::opcode as op;
        // `ObjectMessage::Other` hands back the payload with the opcode already
        // consumed; both movement decoders expect the whole blob, opcode included.
        let mut blob = opcode.to_le_bytes().to_vec();
        blob.extend_from_slice(payload);
        match opcode {
            op::MOVEMENT_EVENT | op::POSITION_AND_MOVEMENT => {
                let decoded = if opcode == op::MOVEMENT_EVENT {
                    ac_proto::movement::decode_movement_event(&blob)
                } else {
                    ac_proto::movement::decode_position_and_movement(&blob)
                };
                match decoded {
                    Ok(ev) => {
                        // **Item ARRIVE2 (6) — the `0xF619` prefix and the teleport gate
                        // (triage D4, `portalspace.md` §5 row 4).** D4 is "close the gate
                        // only on a NEWER teleport stamp". A `0xF619 PositionAndMovement`
                        // carries no teleport timestamp on the wire this client decodes (it
                        // is a position + movement header, not the `0xF748`'s stamped update),
                        // and ACE sends no `0xF619` on a teleport, so this arm never closes
                        // `teleport_pending` — which is exactly D4's intent. The newer-stamp
                        // close lives on the `0xF748` arm (above); there is nothing to gate
                        // here.
                        if let Some(p) = &ev.position {
                            self.objects.set_position(
                                ev.gid,
                                objects::Position {
                                    objcell_id: p.objcell_id,
                                    origin: p.origin,
                                    quat: p.quat,
                                },
                            );
                        }
                        if Some(ObjectId(ev.gid)) == self.player_id {
                            step.events.push(Event::ServerMovement {
                                opcode,
                                event: Box::new(ev),
                            });
                        } else {
                            let forward_index = match &ev.payload.body {
                                ac_proto::movement::MovementBody::InterpretedState {
                                    state,
                                    ..
                                } => state.forward_index,
                                _ => None,
                            };
                            // Item DR1: the stamps `SetObjectMovement` stores when it
                            // applies a movement (`movement.md` §3.10) — what §3.19
                            // step 6's update arm compares a re-create against. Item RB2:
                            // its two gates DROP a stale payload before `unpack_movement`.
                            if self.objects.note_movement(
                                ev.gid,
                                forward_index,
                                ev.movement_ts,
                                ev.server_control_ts,
                            ) {
                                step.events.push(Event::ObjectMovement {
                                    gid: ev.gid,
                                    forward_index,
                                    event: Box::new(ev),
                                });
                            }
                        }
                    }
                    Err(e) => step.events.push(Event::DecodeError {
                        queue_id: 10,
                        error: e.to_string(),
                    }),
                }
            }
            // §3.10.5's three q10 cast effects. They are bare object-dispatch messages
            // like the movement carriers above, and they are the **only** part of a
            // cast that does not ride q9 — a client watching one dispatcher sees half
            // a cast.
            o if ac_proto::magicevents::effect_opcode::ALL.contains(&o) => {
                match CastEffect::decode(&blob) {
                    // §3.10.5: an object not yet present → the blob re-queued for it
                    // (`QueueBlobForObject`), replayed at its create (item SF1) — on the
                    // gid's NULL STUB, whose 25 s deadline it re-arms (`world/objects.md`
                    // §3.8.1, A·R412, item FX2).
                    Some(Ok(effect)) if !self.objects.contains_key(&effect.gid()) => {
                        self.queue_on_stub(effect.gid(), blob, step);
                    }
                    Some(Ok(effect)) => {
                        let attributed = self.casts.note_effect(&effect);
                        step.events.push(Event::CastEffect { effect, attributed });
                    }
                    Some(Err(e)) => step.events.push(Event::DecodeError {
                        queue_id: 10,
                        error: format!("cast effect {o:#06x}: {e}"),
                    }),
                    None => {}
                }
            }
            // `{u16 teleport_ts}` (inbound §3.7.6).
            op::PLAYER_TELEPORT if payload.len() >= 2 => {
                let teleport_ts = u16::from_le_bytes([payload[0], payload[1]]);
                // `HandlePlayerTeleport` (§3.7.4.2) is the other writer of the
                // pending word; the position update that follows clears it.
                // `portalspace.md` §3.2: it clears the OTHER two at the same time,
                // which is what opens the gate — `teleport_in_progress()` goes true
                // on the next UI tick and the tunnel starts.
                self.teleport_pending = true;
                self.position_update_complete = false;
                self.arrival_pending = false;
                step.events.push(Event::PlayerTeleport { teleport_ts });
            }
            // Everything else on q10 is `named only` in the spec's §3.7.1 table.
            // (ObjectDelete used to be here for want of a spec; 6.1 specced it and it
            // is a typed variant now.)
            _ => {}
        }
    }

    fn conn_mut(&mut self, conn: Conn) -> Option<&mut ConnState> {
        self.receivers.get_mut(conn.0 as usize)
    }
}

impl Default for Session {
    fn default() -> Self {
        Session::new()
    }
}

/// `ClientFlowQueue::IncrementLocalInterval` for one serviced connection (`net/session.md`
/// §3.2's periodic-sends table, A·R393; item NG5): the local interval advances by the number
/// of whole [`LOCAL_INTERVAL_SECS`] steps of `Timer::local_time` elapsed, wrapping at 16 bits
/// (`transport.md` §3.4, A·R396; item DF1), and is stamped on the connection's outgoing
/// `interval_`. Before the add, one test per period on the OLD value ([`interval_period_due`],
/// A·R397; item IV1): for [`TIME_SYNC_INTERVALS`] the TimeSync + EchoRequest pair is queued
/// and held (a second pair queued while one is held releases the held one alone, sequenced);
/// for [`ICMD_INTERVALS`] the ICmdCommand `{1, 0}` goes out at once in its own unsequenced
/// packet to the connection's port + 1. At most one of each per call, never one per multiple
/// crossed.
fn flow_queue_service(c: &mut ConnState, cur_time: f64, local_time: f64, out: &mut Vec<Outbound>) {
    let due = *c
        .interval_due
        .get_or_insert(local_time + LOCAL_INTERVAL_SECS);
    if local_time < due {
        return;
    }
    // Every whole step elapsed since the last advance, the remainder carried in the
    // re-armed deadline (item DF1: never one step per pass however long the pass).
    let steps = ((local_time - due) / LOCAL_INTERVAL_SECS).floor() + 1.0;
    c.interval_due = Some(due + steps * LOCAL_INTERVAL_SECS);
    let n = steps as u32;
    // Both tests read the counter BEFORE the add (`IncrementLocalInterval` +0x160 adds
    // after them); the sends go out after it, as `TransmitNewPackets` stamps `interval_`
    // from the counter at transmit time (`transport.md` §3.4).
    let old = c.local_interval;
    let time_sync = interval_period_due(old, n, TIME_SYNC_INTERVALS);
    let icmd = interval_period_due(old, n, ICMD_INTERVALS);
    c.local_interval = c.local_interval.wrapping_add((n % 0x1_0000) as u16);
    if let Some(ch) = c.send.as_mut() {
        ch.interval = c.local_interval;
    }
    if time_sync {
        if c.held_time_sync {
            // [DERIVED — `net/session.md` §3.2 (item NG5): the flow queue runs from the fill, so in state 4
            // a second pair releases the held one ALONE (a sequenced TimeSync + Echo) — the Flow sentence
            // applied to the pair, where §3.2 says the pair never goes out alone.]
            // The held packet has a packet behind it now: it goes out as it is.
            out.extend(release_held(c, cur_time, local_time));
        }
        c.held_time_sync = true;
    }
    if icmd {
        out.push(Outbound {
            to: SocketAddr::new(c.server.ip(), c.server.port().wrapping_add(1)),
            datagram: session::build_icmd_command(),
            what: "ICmdCommand",
        });
    }
}

/// `IncrementLocalInterval`'s once-per-call test for one period `m` (`net/session.md` §3.2's
/// TimeSync / ICmdCommand rows, A·R397; item IV1): with `old` the u16 counter before the add
/// (zero-extended) and `n` the whole steps elapsed, `r = (old + n) mod m` in 32 bits; due iff
/// `r == 1`, or `n >= m`, or `r != 0 && r < old mod m` (wrapped past a multiple and landed
/// beyond the 1). A jump from ≡ 0 to ≡ 2..m−1 crosses a 1 and skips that period — retail's.
fn interval_period_due(old: u16, n: u32, m: u16) -> bool {
    let (old, m) = (u32::from(old), u32::from(m));
    let r = old.wrapping_add(n) % m;
    r == 1 || n >= m || (r != 0 && r < old % m)
}

/// `SharedNet::EnqueuePak` for one connection in state 5 or 6 (`net/session.md` §3.2's
/// periodic-sends table; `transport.md` §3.8): when `Timer::cur_time − timeStamp_ ≥ 2.0`
/// an AckSequence carrying `highestIDReceived_` is queued and `timeStamp_` re-stamped. With
/// the held TimeSync + EchoRequest it builds one SEQUENCED packet; alone it goes out
/// UNSEQUENCED (`seqID_` = the last one sent, plain checksum).
///
/// **While the NAK set is non-empty the Ack is replaced** by `SharedNet::EnqueueNaks`
/// (§3.2's table; `transport.md` §3.8; item NK1): when `cur_time − timeStamp_ >`
/// [`NAK_MIN_SPACING_SECS`] (0.6 s, the same `timeStamp_`) a RequestRetransmit of up to
/// [`ac_net::seq::NAK_BATCH_MAX`] (114) owed ids, oldest first (`GetNaks`), goes out unsequenced and
/// never held (`m_Flags` 0x21) in its own packet; the ids stay owed until a retransmit or
/// an EmptyAck clears them.
fn enqueue_pak(c: &mut ConnState, cur_time: f64) -> bool {
    if c.recv.nak_count() > 0 {
        if c.ack_at
            .is_some_and(|at| cur_time - at <= NAK_MIN_SPACING_SECS)
        {
            return false;
        }
        c.ack_at = Some(cur_time);
        c.queued_naks = Some(c.recv.pending_naks());
        return true;
    }
    // [DERIVED — `net/session.md` §3.2 (item NG5): `timeStamp_`'s initial value is not stated; the
    // first pass in state 5 queues the first Ack.]
    if c.ack_at
        .is_some_and(|at| cur_time - at < ACK_SEQUENCE_INTERVAL)
    {
        return false;
    }
    c.ack_at = Some(cur_time);
    c.queued_ack = Some(c.recv.highest());
    true
}

/// **Item FT9 — `RecipientData::UseTime`** for one recipient W6 popped (`physics/frame.md` §3.7
/// W6; `net/transport.md` §3.8): `FlowQueue::Empty` — in state 6 the client's own `{0, 0}` and
/// nothing else (item NW1); otherwise `IncrementLocalInterval` with its TimeSync / ICmdCommand
/// periods ([`flow_queue_service`]), then the queued headers' packets: the RequestRetransmit
/// (`EnqueueNaks`, item NK1), the AckSequence with the held headers riding (`EnqueuePak`, item
/// NG5), the server's NAKed ids answered (`TransmitAcks`: verbatim resends, the rest a
/// RejectRetransmit — item TW1); then `FlushSentPackets` when an ack moved.
fn recipient_use_time(
    c: &mut ConnState,
    rec: u16,
    cur_time: f64,
    local_time: f64,
    quiet: bool,
    out: &mut Vec<Outbound>,
) {
    if c.state == ConnectionState::DisconnectReceived {
        if !c.disconnect_sent {
            if let Some(ch) = c.send.as_mut() {
                let p = ch.send_headers_sequenced(vec![OptionalHeader::Disconnect([0; 8])]);
                say!(
                    quiet,
                    "net: Disconnect {{0, 0}} sent on slot {rec} (session.md §3.8)"
                );
                out.push(Outbound {
                    to: c.server,
                    datagram: p.encode(),
                    what: "Disconnect{0,0}",
                });
            }
            c.disconnect_sent = true;
        }
        return;
    }
    if !c.may_send() {
        return;
    }
    flow_queue_service(c, cur_time, local_time, out);
    if let Some(ids) = c.queued_naks.take() {
        if let (Some(first), Some(ch)) = (ids.first().copied(), c.send.as_mut()) {
            say!(
                quiet,
                "net: RequestRetransmit {} id(s) from {first} (owed {}; transport.md §3.8)",
                ids.len(),
                c.recv.nak_count()
            );
            // [DERIVED — `net/transport.md` §3.8 (item NK1): the NAK packet's `seqID_` is the last one
            // sent, like the lone Ack; the spec says only that it is unsequenced.]
            let p = ch.send_headers_unsequenced(vec![OptionalHeader::RequestRetransmit(ids)]);
            out.push(Outbound {
                to: c.server,
                datagram: p.encode(),
                what: "RequestRetransmit",
            });
        }
    }
    if let Some(highest) = c.queued_ack.take() {
        let mut headers = take_held(c, cur_time, local_time);
        let sequenced = !headers.is_empty();
        headers.push(OptionalHeader::AckSequence(highest));
        if let Some(ch) = c.send.as_mut() {
            let (p, what) = if sequenced {
                (
                    ch.send_headers_sequenced(headers),
                    "AckSequence+held headers",
                )
            } else {
                (ch.send_headers_unsequenced(headers), "AckSequence")
            };
            out.push(Outbound {
                to: c.server,
                datagram: p.encode(),
                what,
            });
        }
    }
    // Item SPD1 — the speed-hack report (`render/sky.md` §3.8; `net/session.md` §3.4): mask
    // `0x00100000`, `m_Flags` 7 — unsequenced, in a packet of its own, one per enqueue. Its mask
    // has a bit in `0x00FFFFFF`, so it is never held; queued behind a held TimeSync / Flow
    // packet, it releases that one first (§3.2: a packet is held only with nothing behind it).
    for _ in 0..std::mem::take(&mut c.queued_speedhack) {
        out.extend(release_held(c, cur_time, local_time));
        let Some(ch) = c.send.as_mut() else {
            break;
        };
        let (string_id, table_id) = ID_CONNECTION_ERROR_RUNNING_SPEEDHACK;
        let mut net_error = [0u8; 8];
        net_error[..4].copy_from_slice(&string_id.to_le_bytes());
        net_error[4..].copy_from_slice(&table_id.to_le_bytes());
        // [DERIVED — `net/session.md` §3.4 (item SPD1): the report's `seqID_` is the last one
        // sent, the lone Ack's and the NAK's form; the spec says only that it is unsequenced.]
        let p = ch.send_headers_unsequenced(vec![OptionalHeader::AuthError(net_error)]);
        say!(
            quiet,
            "net: speed-hack report {{0x{string_id:08X}, {table_id}}} sent on slot {rec} (render/sky.md §3.8)"
        );
        out.push(Outbound {
            to: c.server,
            datagram: p.encode(),
            what: "SpeedhackReport",
        });
    }
    let resends = std::mem::take(&mut c.queued_resends);
    if !resends.is_empty() {
        let server = c.server;
        if let Some(ch) = c.send.as_mut() {
            let ans = ch.on_request_retransmit(&resends);
            for p in ans.resend {
                out.push(Outbound {
                    to: server,
                    datagram: p.encode(),
                    what: "Retransmit",
                });
            }
            if !ans.reject.is_empty() {
                // Item TW1 — `transport.md` §3.4 (A·R396): the outgoing header's `interval_`
                // is `FlowQueue::CurLocalInterval_.intervalID_`, the local counter — built
                // the NAK's way (`send_headers_unsequenced`), not on a zeroed header.
                // [DERIVED — item FX6: its `seqID_` is the last one sent (the AckSequence's
                // form); §3.8 names `CompileEmptyAcks` / `TransmitAcks` without the carrier's
                // header.]
                let p =
                    ch.send_headers_unsequenced(vec![OptionalHeader::RejectRetransmit(ans.reject)]);
                out.push(Outbound {
                    to: server,
                    datagram: p.encode(),
                    what: "RejectRetransmit",
                });
            }
        }
    }
    // `FlushSentPackets` when an ack moved (`fragments.md` §3.7.3: the store pruned through the
    // server's AckSequence, the send keys released).
    if let (Some(through), Some(ch)) = (c.queued_flush.take(), c.send.as_mut()) {
        ch.on_ack_sequence(through);
    }
}

/// The held headers, as the packet being built carries them (`session.md` §3.2's table):
/// the TimeSync + EchoRequest pair — TimeSync = `Timer::cur_time` (f64), EchoRequest =
/// `Timer::local_time` (f32), both refreshed at send — and the held Flow (item FL1).
/// Empty when nothing is held.
/// **Item FX6 (LF5)** — the gid a q10 `0xF748` / `0xF74C` / `0xF619` names (the `u32` after
/// the opcode, every carrier's first field); `None` for any other blob.
fn physics_carrier_gid(blob: &[u8]) -> Option<u32> {
    use ac_proto::objects::opcode as op;
    let word = |i: usize| {
        blob.get(i..i + 4)
            .map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    };
    match word(0)? {
        op::UPDATE_POSITION | op::MOVEMENT_EVENT | op::POSITION_AND_MOVEMENT => word(4),
        _ => None,
    }
}

fn take_held(c: &mut ConnState, cur_time: f64, local_time: f64) -> Vec<OptionalHeader> {
    let mut out = Vec::new();
    if std::mem::take(&mut c.held_time_sync) {
        out.push(OptionalHeader::TimeSync(cur_time.to_le_bytes()));
        out.push(OptionalHeader::EchoRequest(
            (local_time as f32).to_le_bytes(),
        ));
    }
    if let Some((bytes_received, interval)) = c.held_flow.take() {
        out.push(OptionalHeader::Flow {
            bytes_received,
            interval,
        });
    }
    out
}

/// The held packet goes out as it is, sequenced: a second header of a kind it already
/// holds has been queued behind it (`session.md` §3.2's table: "if a second Flow arrives
/// first, the earlier Flow-only packet is released").
fn release_held(c: &mut ConnState, cur_time: f64, local_time: f64) -> Option<Outbound> {
    let riders = take_held(c, cur_time, local_time);
    let ch = c.send.as_mut()?;
    if riders.is_empty() {
        return None;
    }
    Some(Outbound {
        to: c.server,
        datagram: ch.send_headers_sequenced(riders).encode(),
        what: "held headers (released)",
    })
}

/// An unsequenced, unencrypted packet shell (seqID 0 ⇒ plain checksum, §4) — the tests'
/// server-side packets.
#[cfg(test)]
fn plain_packet(rec_id: u16, iteration: u16) -> ac_net::Packet {
    ac_net::Packet {
        header: ac_net::ProtoHeader {
            seq_id: 0,
            flags: 0,
            checksum: 0,
            rec_id,
            interval: 0,
            datalen: 0,
            iteration,
        },
        optional: Vec::new(),
        fragments: Vec::new(),
    }
}

/// `TimeStampUtils::OverflowCompare(a, b)` (`session.md` §3.2): a 16-bit serial-number
/// compare — equal is `Equal`; otherwise the sign of `a − b`, flipped when the distance
/// exceeds `0x7FFF`.
fn overflow_compare(a: u16, b: u16) -> std::cmp::Ordering {
    use std::cmp::Ordering;
    if a == b {
        return Ordering::Equal;
    }
    let d = a as i32 - b as i32;
    let ord = if d > 0 {
        Ordering::Greater
    } else {
        Ordering::Less
    };
    if d.abs() > 0x7FFF {
        ord.reverse()
    } else {
        ord
    }
}

fn unspecified_addr() -> SocketAddr {
    SocketAddr::from(([0, 0, 0, 0], 0))
}

/// Item OUTB1 — the outbound GameActions `--debug-log` names (`Session::send_action`): the
/// movement and position senders (`physics/movement.md` §3.9), the teleport requests (the
/// `CM_Character` recall band, `@tele`'s advocate send), `0x00A1` and the talk family.
fn outbound_traced(opcode: u32) -> bool {
    use ac_proto::interact::opcode as i;
    use ac_proto::outbound::opcode as o;
    matches!(
        opcode,
        o::MOVE_TO_STATE
            | o::AUTONOMOUS_POSITION
            | o::JUMP
            | o::JUMP_NON_AUTONOMOUS
            | o::DO_MOVEMENT_COMMAND
            | o::STOP_MOVEMENT_COMMAND
            | o::AUTONOMY_LEVEL
            | o::TURN_TO_EVENT
            | o::LOGIN_COMPLETE
            | o::TALK
            | o::TALK_DIRECT
            | o::TALK_DIRECT_BY_NAME
            | o::EMOTE
            | o::SOUL_EMOTE
            | o::ADVOCATE_TELEPORT
            | i::TELE_TO_PKL_ARENA
            | i::TELE_TO_PK_ARENA
            | i::TELE_TO_LIFESTONE
            | i::TELE_TO_HOUSE
            | i::TELE_TO_MANSION
            | i::TELE_TO_MARKETPLACE
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use ac_net::session;
    use ac_net::{BlobFragHeader, Fragment, Packet, ProtoHeader, PROTO_HEADER_SIZE};
    use ac_proto::{PString, Writer};

    fn server() -> SocketAddr {
        SocketAddr::from(([203, 0, 113, 20], 9000))
    }

    /// A synthetic ConnectRequest datagram from `from` (server-side; checksum unchecked
    /// by the driver). Cookie/NetID/seeds and iteration are the session's identity.
    fn connect_request_with_seeds(
        cookie: u64,
        net_id: u32,
        iteration: u16,
        oseed: u32,
        iseed: u32,
    ) -> Vec<u8> {
        let mut body = Vec::new();
        body.extend_from_slice(&0u64.to_le_bytes()); // ServerTime
        body.extend_from_slice(&cookie.to_le_bytes());
        body.extend_from_slice(&net_id.to_le_bytes());
        body.extend_from_slice(&oseed.to_le_bytes());
        body.extend_from_slice(&iseed.to_le_bytes());
        body.extend_from_slice(&0u32.to_le_bytes()); // pad
        let h = ProtoHeader {
            seq_id: 0,
            flags: session::session_flags::CONNECT_REQUEST,
            checksum: 0,
            rec_id: 11,
            interval: 0,
            datalen: body.len() as u16,
            iteration,
        };
        let mut dg = h.encode().to_vec();
        dg.extend_from_slice(&body);
        dg
    }

    fn connect_request(cookie: u64, net_id: u32, iteration: u16) -> Vec<u8> {
        connect_request_with_seeds(cookie, net_id, iteration, 0, 0)
    }

    /// Wrap a message blob as a single-fragment sequenced data packet on `queue_id`,
    /// sealed with a **valid** encrypted checksum for the server→client keystream
    /// seeded `oseed` (so the driver's inbound VERIFY passes).
    fn sealed_data_packet(blob: &[u8], queue_id: u16, seq_id: u32, oseed: u32) -> Vec<u8> {
        let frag = Fragment {
            header: BlobFragHeader {
                blob_id: 0x0000_0000_0001_0000 + seq_id as u64,
                num_frags: 1,
                blob_frag_size: (16 + blob.len()) as u16,
                blob_num: 0,
                queue_id,
            },
            data: blob.to_vec(),
        };
        let mut p = Packet {
            header: ProtoHeader {
                seq_id,
                flags: ac_net::frame::flags::ENCRYPTED_CHECKSUM,
                checksum: 0,
                rec_id: 11,
                interval: 0,
                datalen: 0,
                iteration: 31,
            },
            optional: Vec::new(),
            fragments: Vec::new(),
        };
        p.add_fragment(frag);
        let mut keys = KeySchedule::new(oseed);
        p.seal(Some(keys.key_for(seq_id).expect("fresh schedule")));
        p.encode()
    }

    fn character_set_blob(account: &str, names: &[&str]) -> Vec<u8> {
        let mut w = Writer::new();
        w.u32(0xF658); // opcode
        w.u32(0); // status
        w.u32(names.len() as u32);
        for (i, n) in names.iter().enumerate() {
            w.u32(0x5000_0001 + i as u32);
            w.pstring(&PString::new(n));
            w.u32(0);
            w.align4();
        }
        w.u32(0); // delCount
        w.u32(11); // numAllowed
        w.pstring(&PString::new(account));
        w.u32(1);
        w.u32(1);
        w.into_inner()
    }

    const OSEED: u32 = 0x1111_2222;
    const ISEED: u32 = 0x2799_FAF0;

    /// Drive a session to character select over synthetic packets: handshake with
    /// §3.7.4.3: an arrival that finds the object stream unfinished must LATCH
    /// and send nothing. Sending early is the failure that section exists to
    /// prevent, and the shape of the bug it prevents is a `0x00A1` that races the
    /// inventory.
    #[test]
    fn an_arrival_with_no_player_object_latches_instead_of_sending() {
        let (mut s, _) = session_at_charselect(&["Alpha"]);
        s.arrival_pending = true;
        let step = s.login_complete_tick();
        assert!(
            step.send.is_empty(),
            "nothing may go out before the player object exists"
        );
        assert!(
            s.send_login_complete_pending,
            "and the send is owed, so the last contained object can drain it"
        );
        assert!(!s.login_complete(), "the once-per-stay flag is untouched");
        // The latch is consumed, not re-read: a second tick is NOT a retry
        // (item LC1, §3.7.4.3: one attempt per arrival; only the drain retries).
        assert!(!s.arrival_pending);
        assert!(s.login_complete_tick().send.is_empty());
    }

    /// `world/portalspace.md` §3.2's arming block, and the two words it sits
    /// between. The arrival latch is no longer armed by the player's create — it
    /// is armed by [`Session::arm_arrival`], whose caller gates it on the cell
    /// load, and that one move is what makes portal space last as long as the
    /// landblock does.
    ///
    /// Four things this pins, each of which was a live behaviour before B.4:
    /// that `teleport_in_progress()` is DERIVED and goes true the moment a
    /// player exists; that a blocked cell load arms nothing however many ticks
    /// run; that the release arms exactly ONCE; and that the latch is what
    /// `login_complete_tick` then consumes.
    #[test]
    fn the_arrival_latch_is_armed_by_the_cell_load_and_not_by_the_create() {
        let (mut s, _) = session_at_charselect(&["Alpha"]);
        assert!(!s.teleport_in_progress(), "no player, no teleport");
        assert!(!s.arm_arrival(true), "and nothing to arm");

        // The player's own ObjectCreate landed: `PlayerPositionUpdated(1, FLT_MAX)`
        // cleared all three words, so the derived answer is TRUE.
        s.player_created = true;
        s.position_update_complete = false;
        assert!(s.teleport_in_progress());
        assert!(!s.arrival_armed());

        // The landblock is still loading: sixty ticks arm nothing at all, and the
        // ladder therefore stays in TAS_TUNNEL for every one of them.
        for _ in 0..60 {
            assert!(!s.arm_arrival(false));
            assert!(s.teleport_in_progress());
            assert!(!s.arrival_armed());
        }

        // It clears. The block runs once, and once only.
        assert!(s.arm_arrival(true), "the first tick past the load arms it");
        assert!(s.arrival_armed());
        assert!(
            !s.teleport_in_progress(),
            "and the derived answer flips, which is what ends TAS_TUNNEL"
        );
        assert!(!s.arm_arrival(true), "a second tick arms nothing");

        // `waiting_for_teleport` blocks it too — a `0xF751` whose destination
        // position has not arrived yet must not complete an arrival.
        s.position_update_complete = false;
        s.teleport_pending = true;
        assert!(!s.arm_arrival(true));
        assert!(s.teleport_in_progress());

        // And the latch is what `login_complete_tick` consumes.
        s.arrival_pending = true;
        let _ = s.login_complete_tick();
        assert!(!s.arrival_armed());
    }

    /// §3.7.4.6 item 4, enforced where it cannot be forgotten: `0x01A1` is refused
    /// until `0x00A1` has gone out. This is the whole reason window placements never
    /// persisted — vanilla ACE discarded every save we sent, and said so in its log
    /// on every login for weeks while our own log said nothing at all.
    #[test]
    fn the_module_save_is_refused_before_login_complete() {
        let (mut s, _) = session_at_charselect(&["Alpha"]);
        assert!(!s.login_complete());
        // And it says WHICH guard fired and what that guard is waiting on -- the
        // refusal used to be an empty `Step`, which the caller could not tell
        // from "nothing to send". At the character screen there is no player
        // object, so the reason is `NoPlayer`.
        assert_eq!(
            s.save_player_module(),
            Err(SaveRefused::BeforeLoginComplete(ContainedWait::NoPlayer)),
            "0x01A1 must not precede 0x00A1, and must say so"
        );
        // And the refusal is re-armed by leaving the world, because
        // `ExecuteLogOff` clears `initialLoginComplete` (§3.22.5.1 step 9).
        s.initial_login_complete = true;
        s.leave_world();
        assert!(!s.login_complete(), "leaving re-arms the refusal");
        assert!(!s.send_login_complete_pending);
        assert!(!s.arrival_pending);
    }

    /// The A2 seam regression, as the invariant that would have caught it:
    /// **only [`Session::login_complete_tick`] arms the save.** A raw
    /// `send_action(LoginComplete)` puts the same bytes on the wire and leaves
    /// the flag alone -- which is exactly what `acre`'s unattended entry
    /// did, so `--probe-ui` reached the world with the shard satisfied and every
    /// `0x01A1` silently refused.
    ///
    /// The test is worth more than it looks because the two are indistinguishable
    /// from OUTSIDE: same opcode, same payload, same server behaviour. The only
    /// place the difference exists is this flag.
    #[test]
    fn a_raw_login_complete_action_does_not_arm_the_module_save() {
        let (mut s, _) = session_at_charselect(&["Alpha"]);
        let raw = s.send_action(&ac_proto::outbound::ActionPayload::LoginComplete);
        assert!(!raw.send.is_empty(), "the action really did go on the wire");
        assert!(
            !s.login_complete(),
            "and the flag 0x01A1 is refused on is UNTOUCHED by it"
        );
        assert!(
            matches!(
                s.save_player_module(),
                Err(SaveRefused::BeforeLoginComplete(_))
            ),
            "so the save is still refused, and says so"
        );
    }

    /// seeds, then a sealed CharacterSet on q9 from the bound (+1) channel.
    fn session_at_charselect(names: &[&str]) -> (Session, u32) {
        let mut s = Session::new();
        let _ = s.start(server(), &[0u8; 4]);
        let base = SocketAddr::from(([203, 0, 113, 20], 9000));
        let bound = SocketAddr::from(([203, 0, 113, 20], 9001));
        let _ = s.on_datagram(
            &connect_request_with_seeds(0xABCD, 7, 31, OSEED, ISEED),
            base,
        );
        let blob = character_set_blob("tester", names);
        let step = s.on_datagram(&sealed_data_packet(&blob, 9, 2, OSEED), bound);
        assert!(s.reached_character_select());
        assert!(step
            .events
            .iter()
            .any(|e| matches!(e, Event::CharacterSet(_))));
        (s, 2)
    }

    #[test]
    fn auth_blob_builds_and_a_login_request_can_be_started() {
        // The blob builder (session.md §3.9) now produces bytes; starting a session
        // yields a LoginRequest whose CLogonHeader wraps exactly that blob.
        let blob = auth::account_password_blob(&auth::Credentials {
            account: "acre_test".into(),
            password: "example".into(),
        })
        .unwrap();
        assert_eq!(blob.len(), 40);
        let mut s = Session::new();
        let step = s.start(server(), &blob);
        let lr = &step.send[0];
        assert_eq!(lr.what, "LoginRequest");
        assert_eq!(&lr.datagram[PROTO_HEADER_SIZE + 12..], &blob[..]);
    }

    #[test]
    fn connect_request_triggers_a_port_plus_one_connect_response() {
        let mut s = Session::new();
        let _ = s.start(server(), &[0u8; 4]);
        let from = SocketAddr::from(([203, 0, 113, 20], 9000));
        let step = s.on_datagram(&connect_request(0xABCD, 7, 31), from);

        assert!(matches!(
            step.events.first(),
            Some(Event::ConnectRequestReceived {
                conn: Conn(11),
                net_id: 7
            })
        ));
        let out = step
            .send
            .iter()
            .find(|o| o.what == "ConnectResponse")
            .unwrap();
        // Sent to base+1, recID = NetID, cookie echoed.
        assert_eq!(out.to, SocketAddr::from(([203, 0, 113, 20], 9001)));
        // Rebuild independently and compare (recID 7, iteration 31, cookie 0xABCD):
        // the cookie is echoed and the checksum reproduces.
        let expect = session::build_connect_response(0xABCD, 7, 31);
        assert_eq!(out.datagram, expect);
        assert_eq!(&out.datagram[PROTO_HEADER_SIZE..], &0xABCDu64.to_le_bytes());
    }

    #[test]
    fn process_connections_retransmits_connect_response_until_connected() {
        let mut s = Session::new();
        let _ = s.start(server(), &[0u8; 4]);
        let from = SocketAddr::from(([203, 0, 113, 20], 9000));
        let _ = s.on_datagram(&connect_request(0xABCD, 7, 31), from);

        // While in state 4 the ConnectResponse is re-sent to port+1, byte-identical to
        // the original, each time HANDSHAKE_WAIT_FOR_CONNECTION_TIMEOUT (1/3 s) has
        // elapsed since the last send (§3.2 / §4) — not before.
        assert!(
            s.process_connections(1.0, 1.0).is_empty(),
            "the pass after the send stamps it"
        );
        assert!(
            s.process_connections(1.2, 1.2).is_empty(),
            "under 1/3 s: nothing"
        );
        let re = s.process_connections(1.4, 1.4);
        // State 4: no AckSequence (§3.2's table: states 5 and 6 only).
        assert_eq!(re.len(), 1, "retransmit present while unconnected");
        assert_eq!(re[0].what, "ConnectResponse(retransmit)");
        assert_eq!(re[0].to, SocketAddr::from(([203, 0, 113, 20], 9001)));
        assert_eq!(
            re[0].datagram,
            session::build_connect_response(0xABCD, 7, 31)
        );

        // After a data packet marks the connection connected, the retransmit stops and
        // the first pass in state 5 queues the AckSequence (highest received, seq 2).
        // That pass is at local time 5.0 — eight 0.5 s local intervals after the flow
        // queue's first deadline (1.5) — and §3.2's periodic-sends table (A·R397) fires
        // the TimeSync + EchoRequest pair once when "n ≥ 6"; the pair is "sequenced; held
        // for the next 2 s Ack or data packet", and the Ack then goes "inside the
        // sequenced packet built with a Flow or TimeSync". So: ONE packet, sequenced,
        // carrying all three — and no lone unsequenced Ack.
        let _ = s.on_datagram(
            &sealed_data_packet(&[0u8; 4], 5, 2, 0),
            SocketAddr::from(([203, 0, 113, 20], 9001)),
        );
        let after = s.process_connections(5.0, 5.0);
        assert!(after
            .iter()
            .all(|o| o.what != "ConnectResponse(retransmit)"));
        use ac_net::frame::flags as fl;
        let acks: Vec<_> = after
            .iter()
            .filter(|o| {
                ProtoHeader::parse(&o.datagram).is_ok_and(|h| h.flags & fl::ACK_SEQUENCE != 0)
            })
            .collect();
        assert_eq!(acks.len(), 1, "one Ack packet on the first state-5 pass");
        let h = ProtoHeader::parse(&acks[0].datagram).unwrap();
        // Sequenced = flag `0x02` and an encrypted checksum (§3.2).
        assert_eq!(
            h.flags,
            fl::ACK_SEQUENCE | fl::TIME_SYNC | fl::ECHO_REQUEST | fl::ENCRYPTED_CHECKSUM
        );
        // The Ack's value is `highestIDReceived_`: the u32 2 is in the packet's headers.
        let body = &acks[0].datagram[PROTO_HEADER_SIZE..];
        assert_eq!(
            body.len(),
            4 + 8 + 4,
            "AckSequence u32 + TimeSync f64 + Echo f32"
        );
        assert!(body.chunks(4).any(|c| c == 2u32.to_le_bytes()));
        // Not again before 2.0 s of `cur_time`.
        assert!(s.process_connections(6.9, 6.9).iter().all(|o| {
            ProtoHeader::parse(&o.datagram).map_or(true, |h| h.flags & fl::ACK_SEQUENCE == 0)
        }));
    }

    #[test]
    fn a_sequenced_packet_after_the_ack_marks_connected() {
        let mut s = Session::new();
        let _ = s.start(server(), &[0u8; 4]);
        let from = SocketAddr::from(([203, 0, 113, 20], 9000));
        let _ = s.on_datagram(&connect_request(0xABCD, 7, 31), from);
        let data = sealed_data_packet(&[0u8; 4], 5, 2, 0);
        let step = s.on_datagram(&data, SocketAddr::from(([203, 0, 113, 20], 9001)));
        assert!(step.events.contains(&Event::Connected { conn: Conn(11) }));
    }

    #[test]
    fn driver_reaches_character_select_from_a_q9_character_set() {
        let (s, _) = session_at_charselect(&["Alpha", "Bravo", "Charlie"]);
        let cs = s.character_set().unwrap();
        assert_eq!(cs.account.text(), "tester");
        assert_eq!(cs.characters.len(), 3);
    }

    #[test]
    fn wrong_encrypted_checksum_is_dropped_once_keys_exist() {
        let mut s = Session::new();
        let _ = s.start(server(), &[0u8; 4]);
        let base = SocketAddr::from(([203, 0, 113, 20], 9000));
        let bound = SocketAddr::from(([203, 0, 113, 20], 9001));
        let _ = s.on_datagram(
            &connect_request_with_seeds(0xABCD, 7, 31, OSEED, ISEED),
            base,
        );
        // Sealed with the WRONG seed: must be dropped, no CharacterSet.
        let blob = character_set_blob("x", &["A"]);
        let step = s.on_datagram(&sealed_data_packet(&blob, 9, 2, 0xDEAD_BEEF), bound);
        assert!(step
            .events
            .iter()
            .any(|e| matches!(e, Event::ChecksumMismatch { seq_id: 2, .. })));
        assert!(!s.reached_character_select());
        // The same packet sealed correctly passes (same seqID: the schedule caches
        // the drawn key, so a retransmit verifies with the original key).
        let _ = s.on_datagram(&sealed_data_packet(&blob, 9, 2, OSEED), bound);
        assert!(s.reached_character_select());
    }

    #[test]
    fn logoff_targets_every_open_connection() {
        let mut s = Session::new();
        let _ = s.start(server(), &[0u8; 4]);
        // No connection acked yet: nothing to log off.
        assert!(s.logoff().is_empty());
        let _ = s.on_datagram(
            &connect_request(0xABCD, 7, 31),
            SocketAddr::from(([203, 0, 113, 20], 9000)),
        );
        let logoff = s.logoff();
        assert_eq!(logoff.len(), 1);
        assert_eq!(logoff[0].what, "LogOff");
        assert_eq!(logoff[0].to, server());
        // Zero-length 0x8000 header (§3.8).
        let h = ProtoHeader::parse(&logoff[0].datagram).unwrap();
        assert_eq!(h.flags, ac_net::session::session_flags::LOG_OFF);
        assert_eq!(h.datalen, 0);
    }

    // ---- world entry (WE·C2) ----------------------------------------------------

    /// Decode the message blob out of a single-fragment reliable datagram the
    /// session produced.
    fn sent_blob(out: &Outbound) -> (u64, u16, Vec<u8>) {
        let p = SessionPacket::parse(&out.datagram).unwrap();
        assert_eq!(p.fragments.len(), 1);
        let f = &p.fragments[0];
        (f.header.blob_id, f.header.queue_id, f.data.clone())
    }

    /// `messages-inbound.md` §3.21.1's code-1 arm, **the restore half**: the
    /// identity is unpacked *over* the one at the char-gen slot, not appended,
    /// and because the set changed the character-set notice goes out — which is
    /// the whole of what makes the list repaint without a relogin.
    ///
    /// The greyed row is the LAST one (§5.3 step 6 puts it there); after the
    /// restore it is an ordinary live identity again.
    #[test]
    fn a_restore_answer_overwrites_the_row_at_the_chargen_slot() {
        let (mut s, seq) = session_at_charselect(&["Ann", "Bob", "Zed"]);
        let bound = SocketAddr::from(([203, 0, 113, 20], 9001));
        // `Bob` is pending delete: an entry of the LIVE list carrying a
        // non-zero `secondsGreyedOut` (§3.5.1), which is what makes a greyed
        // ROW — `delSet_` is never iterated (§5.3 step 4).
        s.character_set.as_mut().unwrap().characters[1].seconds_greyed_out = 3600;
        let gid = s.character_set.as_ref().unwrap().characters[1].gid;
        let step = s.restore_character(gid).unwrap();
        assert_eq!(step.send.len(), 1);
        assert!(s.restore_outstanding());
        // The answer: code 1 carrying the restored identity, un-greyed.
        let blob = char_gen_verification_blob(1, Some((gid, "Bob", 0)));
        let step = s.on_datagram(&sealed_data_packet(&blob, 9, seq + 1, OSEED), bound);
        assert!(!s.restore_outstanding(), "the answer clears the latch");
        let set = s.character_set.as_ref().unwrap();
        assert_eq!(set.characters.len(), 3, "overwritten, never appended");
        assert_eq!(set.characters[1].gid, gid);
        assert_eq!(set.characters[1].seconds_greyed_out, 0);
        // The notice — without it nothing downstream rebuilds the list.
        assert!(step
            .events
            .iter()
            .any(|e| matches!(e, Event::CharacterSet(_))));
    }

    /// The other half of "if the set changed": an answer that changes nothing
    /// raises no notice, so a gate on the repaint cannot be satisfied by a
    /// server that refuses in the shape of a success.
    #[test]
    fn a_restore_answer_that_changes_nothing_raises_no_notice() {
        let (mut s, seq) = session_at_charselect(&["Ann", "Bob"]);
        let bound = SocketAddr::from(([203, 0, 113, 20], 9001));
        s.character_set.as_mut().unwrap().characters[1].seconds_greyed_out = 3600;
        let gid = s.character_set.as_ref().unwrap().characters[1].gid;
        let _ = s.restore_character(gid).unwrap();
        let blob = char_gen_verification_blob(1, Some((gid, "Bob", 3600)));
        let step = s.on_datagram(&sealed_data_packet(&blob, 9, seq + 1, OSEED), bound);
        assert_eq!(
            s.character_set.as_ref().unwrap().characters[1].seconds_greyed_out,
            3600
        );
        assert!(!step
            .events
            .iter()
            .any(|e| matches!(e, Event::CharacterSet(_))));
        // The answer still reaches the screen, which is what shows §5.2.1's
        // *"…can not be restored."* sentence when the code is not 1.
        assert!(step
            .events
            .iter()
            .any(|e| matches!(e, Event::CharGenVerification { code: 1, .. })));
    }

    /// The create arm is untouched: with no restore outstanding a code-1
    /// identity is APPENDED (`CharacterSet::AddIdentity`).
    #[test]
    fn a_create_answer_still_appends() {
        let (mut s, seq) = session_at_charselect(&["Ann"]);
        let bound = SocketAddr::from(([203, 0, 113, 20], 9001));
        assert!(!s.restore_outstanding());
        let blob = char_gen_verification_blob(1, Some((ObjectId(0x5000_0099), "New", 0)));
        let step = s.on_datagram(&sealed_data_packet(&blob, 9, seq + 1, OSEED), bound);
        let set = s.character_set.as_ref().unwrap();
        assert_eq!(set.characters.len(), 2);
        assert_eq!(set.characters[1].gid, ObjectId(0x5000_0099));
        assert!(step
            .events
            .iter()
            .any(|e| matches!(e, Event::CharacterSet(_))));
    }

    /// §6.5's failure arms clear the slot the same way the OK arm does — a
    /// refused restore must not leave the latch armed for the next answer.
    #[test]
    fn a_refused_restore_clears_the_slot_and_amends_nothing() {
        let (mut s, seq) = session_at_charselect(&["Ann", "Bob"]);
        let bound = SocketAddr::from(([203, 0, 113, 20], 9001));
        s.character_set.as_mut().unwrap().characters[1].seconds_greyed_out = 3600;
        let gid = s.character_set.as_ref().unwrap().characters[1].gid;
        let _ = s.restore_character(gid).unwrap();
        // Wire code 3 — §5.2.1's *"another character already exists by that
        // name. Your character can not be restored."*
        let blob = char_gen_verification_blob(3, None);
        let step = s.on_datagram(&sealed_data_packet(&blob, 9, seq + 1, OSEED), bound);
        assert!(!s.restore_outstanding());
        assert_eq!(
            s.character_set.as_ref().unwrap().characters[1].seconds_greyed_out,
            3600
        );
        assert!(!step
            .events
            .iter()
            .any(|e| matches!(e, Event::CharacterSet(_))));
        assert!(step
            .events
            .iter()
            .any(|e| matches!(e, Event::CharGenVerification { code: 3, .. })));
    }

    /// §3.21.1: **only the `code == 1` arm reads past the first word** — a
    /// failure message is 8 bytes.
    fn char_gen_verification_blob(code: u32, id: Option<(ObjectId, &str, u32)>) -> Vec<u8> {
        let mut w = Writer::new();
        w.u32(0xF643);
        w.u32(code);
        if let Some((gid, name, grey)) = id {
            w.u32(gid.0);
            w.pstring(&PString::new(name));
            w.u32(grey);
            w.align4();
        }
        w.into_inner()
    }

    #[test]
    fn select_character_guards() {
        let mut s = Session::new();
        assert_eq!(
            s.select_character(ObjectId(0x5000_0001)),
            Err(SelectError::NoCharacterSet)
        );
        let (mut s, _) = session_at_charselect(&["Alpha"]);
        assert_eq!(
            s.select_character(ObjectId(0x5000_0099)),
            Err(SelectError::NoSuchCharacter)
        );
        s.select_character(ObjectId(0x5000_0001)).unwrap();
        assert_eq!(
            s.select_character(ObjectId(0x5000_0001)),
            Err(SelectError::AlreadySelected)
        );
    }

    /// A retail `0xF7E5` by wire byte (`net/messages-inbound.md` §3.5.5, A·R146): the
    /// opcode, `m_dwServersRegion`, `m_NameRuleLanguage`, `m_dwProductID` (bit `0x4`
    /// clear), then `m_SupportedLanguages` — "retail: `{0, 1}`" — 28 bytes.
    fn retail_interrogation() -> ac_proto::DddInterrogation {
        let m = ac_proto::DddInterrogation {
            servers_region: 1,
            name_rule_language: 1,
            product_id: 0,
            supported_languages: vec![0, 1],
        };
        assert_eq!(m.encode().len(), 28, "§3.5.5: two languages is 28 bytes");
        m
    }

    #[test]
    fn full_entry_flow_follows_the_spec_ordering() {
        // §3.7: interrogation → response · end → echo · request → ready → enter,
        // then PlayerCreate → the player's create with a position = in world.
        let (mut s, _) = session_at_charselect(&["Alpha"]);
        let bound = SocketAddr::from(([203, 0, 113, 20], 9001));
        let gid = ObjectId(0x5000_0001);

        // DDD interrogation on q5 — the whole 28-byte message (`messages-inbound.md` §3.5.5,
        // A·R146). An opcode alone no longer does: `ui/frontend.md` §3.6.5.1a — "Every arm
        // that deserialises runs its handler only if the archive's error bit … is clear."
        let asked = retail_interrogation();
        let step = s.on_datagram(&sealed_data_packet(&asked.encode(), 5, 3, OSEED), bound);
        assert!(step.events.contains(&Event::DddInterrogation(Some(asked))));
        let resp = step
            .send
            .iter()
            .find(|o| o.what == "DDD_InterrogationResponse")
            .unwrap();
        let (bid, q, blob) = sent_blob(resp);
        assert_eq!(q, 5);
        assert_eq!(bid, 0x2300_0001_0000_0001, "first reliable blob, DDD band");
        assert_eq!(blob, default_ddd_response().encode());

        // Selecting now defers the request: the DDD exchange is still open.
        let step = s.select_character(gid).unwrap();
        assert!(step.send.is_empty(), "0xF7C8 must wait for DDD_End (§3.7)");

        // DDD_End → echo + the deferred request, in order, correct queues/blobIDs.
        let step = s.on_datagram(
            &sealed_data_packet(&0xF7EAu32.to_le_bytes(), 5, 4, OSEED),
            bound,
        );
        assert!(step.events.contains(&Event::DddComplete));
        let echo = step.send.iter().find(|o| o.what == "DDD_End").unwrap();
        let (bid, q, blob) = sent_blob(echo);
        assert_eq!((q, blob.as_slice()), (5, &0xF7EAu32.to_le_bytes()[..]));
        assert_eq!(bid, 0x2300_0002_0000_0002);
        let req = step
            .send
            .iter()
            .find(|o| o.what == "CharacterEnterWorldRequest")
            .unwrap();
        let (bid, q, blob) = sent_blob(req);
        assert_eq!((q, blob.as_slice()), (4, &0xF7C8u32.to_le_bytes()[..]));
        assert_eq!(bid, 0x2300_0003_0000_0003);

        // ServerReady (q9) → CharacterEnterWorld {gid, ACCOUNT name}.
        let step = s.on_datagram(
            &sealed_data_packet(&0xF7DFu32.to_le_bytes(), 9, 5, OSEED),
            bound,
        );
        assert!(step.events.contains(&Event::ServerReady));
        let ew = step
            .send
            .iter()
            .find(|o| o.what == "CharacterEnterWorld")
            .unwrap();
        let (bid, q, blob) = sent_blob(ew);
        assert_eq!(q, 4);
        assert_eq!(bid, 0x2300_0004_0000_0004);
        assert_eq!(
            blob,
            ac_proto::character_enter_world(gid, &PString::new("tester"))
        );

        // PlayerCreate gates entry; the player's own create places the character.
        let step = s.on_datagram(
            &sealed_data_packet(&player_create_blob(gid.0), 10, 6, OSEED),
            bound,
        );
        assert!(step.events.contains(&Event::EnteringWorld { gid }));
        assert!(!s.in_world());
        let step = s.on_datagram(
            &sealed_data_packet(&object_create_blob(gid.0, "Alpha"), 10, 7, OSEED),
            bound,
        );
        assert!(s.in_world());
        let pos = match step
            .events
            .iter()
            .find(|e| matches!(e, Event::InWorld { .. }))
        {
            Some(Event::InWorld { position, .. }) => *position,
            _ => panic!("no InWorld event"),
        };
        assert_eq!(pos.objcell_id, 0x00E6_041D);
        assert_eq!(s.player_position().unwrap().objcell_id, 0x00E6_041D);
    }

    /// A2.1d: the way back has to STAY back, and then be walkable again.
    ///
    /// The bug was that nothing ever wrote `player_created` / `player_position`
    /// / `player_id` back, so `in_world()` was true for the rest of the process
    /// once the first entry landed — which is what re-entered the world with
    /// nothing pressed, and what put a dead character id on the second
    /// `0xF653`. This drives the whole entry, leaves, and then **enters a second
    /// time over the same packets**: the second entry is the part that could not
    /// work while `player_created` stayed set, because the player's own
    /// `ObjectCreate` is guarded on `!player_created`.
    #[test]
    fn leaving_the_world_resets_the_session_and_a_second_entry_works() {
        let (mut s, _) = session_at_charselect(&["Alpha"]);
        let bound = SocketAddr::from(([203, 0, 113, 20], 9001));
        let gid = ObjectId(0x5000_0001);

        let enter = |s: &mut Session, seq: u32| {
            s.select_character(gid).unwrap();
            let _ = s.on_datagram(
                &sealed_data_packet(&0xF7DFu32.to_le_bytes(), 9, seq, OSEED),
                bound,
            );
            let _ = s.on_datagram(
                &sealed_data_packet(&player_create_blob(gid.0), 10, seq + 1, OSEED),
                bound,
            );
            let _ = s.on_datagram(
                &sealed_data_packet(&object_create_blob(gid.0, "Alpha"), 10, seq + 2, OSEED),
                bound,
            );
        };

        enter(&mut s, 3);
        assert!(s.in_world());
        assert_eq!(s.player_id(), Some(gid));
        assert_eq!(s.objects().count(), 1);

        // The §3.4 edge fires: the shard has taken the character out.
        s.leave_world();
        assert!(
            !s.in_world(),
            "the session must stop claiming to be in world"
        );
        assert_eq!(s.player_id(), None, "a dead id must not reach 0xF653");
        assert_eq!(s.player_position(), None);
        assert_eq!(s.objects().count(), 0, "the world's objects went with it");
        assert!(s.player_description().is_none());
        // What the selection screen it is going back to reads must survive.
        assert!(
            s.reached_character_select(),
            "the character set is not world state"
        );
        assert_eq!(
            s.character_set().unwrap().characters.len(),
            1,
            "…and it is the same set"
        );

        // And the round trip is repeatable, which is the whole claim.
        enter(&mut s, 7);
        assert!(s.in_world(), "the second entry has to reach the world too");
        assert_eq!(s.player_id(), Some(gid));
        assert_eq!(
            s.objects().count(),
            1,
            "one player, not the first session's leftovers plus this one"
        );
    }

    #[test]
    fn select_with_no_interrogation_requests_immediately_and_force_is_a_noop_then() {
        let (mut s, _) = session_at_charselect(&["Alpha"]);
        let step = s.select_character(ObjectId(0x5000_0001)).unwrap();
        assert!(step
            .send
            .iter()
            .any(|o| o.what == "CharacterEnterWorldRequest"));
    }

    /// Item LF1 — `net/session.md` §3.7 (A·R383): there is no DDD timeout — the
    /// `0xF7C8` waits on the open exchange and nothing forces it.
    #[test]
    fn enter_request_waits_on_an_open_ddd_exchange() {
        let (mut s, _) = session_at_charselect(&["Alpha"]);
        let bound = SocketAddr::from(([203, 0, 113, 20], 9001));
        // The whole `0xF7E5` (§3.5.5): a payload that does not deserialise runs no handler
        // (`ui/frontend.md` §3.6.5.1a) and so opens no exchange.
        let step = s.on_datagram(
            &sealed_data_packet(&retail_interrogation().encode(), 5, 3, OSEED),
            bound,
        );
        assert!(
            step.send
                .iter()
                .any(|o| o.what == "DDD_InterrogationResponse"),
            "precondition: the interrogation was answered, so the exchange is open"
        );
        let step = s.select_character(ObjectId(0x5000_0001)).unwrap();
        assert!(step.send.is_empty(), "deferred on the open DDD exchange");
    }

    #[test]
    fn server_nak_gets_verbatim_resends() {
        let (mut s, _) = session_at_charselect(&["Alpha"]);
        let bound = SocketAddr::from(([203, 0, 113, 20], 9001));
        // Cause one reliable send (no interrogation seen: request goes right out).
        let step = s.select_character(ObjectId(0x5000_0001)).unwrap();
        let sent = &step.send[0];
        let sent_h = ProtoHeader::parse(&sent.datagram).unwrap();
        // Server NAKs that seqID.
        let mut p = plain_packet(11, 31);
        p.add_optional(OptionalHeader::RequestRetransmit(vec![sent_h.seq_id]));
        p.seal(None);
        let _ = s.on_datagram(&p.encode(), bound);
        // Item FT9: `EnqueueAcks` queued the NAKed id; W6's `TransmitAcks` resends it.
        let flowed = s.packet_controller_use_time(1.0, 1.0);
        let re = flowed
            .iter()
            .find(|o| o.what == "Retransmit")
            .expect("verbatim resend");
        let re_h = ProtoHeader::parse(&re.datagram).unwrap();
        assert_eq!(re_h.seq_id, sent_h.seq_id);
        // Same fragment bytes; the flags gain Retransmission.
        assert_eq!(
            &re.datagram[PROTO_HEADER_SIZE..],
            &sent.datagram[PROTO_HEADER_SIZE..]
        );
        assert_eq!(
            re_h.flags,
            sent_h.flags | ac_net::frame::flags::RETRANSMISSION
        );
    }

    #[test]
    fn game_actions_share_one_event_counter_and_ride_queue_three() {
        // `messages-outbound.md` §3.2: one `eventCounter_`, monotonic from 1, shared
        // across every action type — the entry-completion action and the movement
        // stream draw from the same one.
        use ac_proto::outbound::{ActionPayload, GameAction};
        let (mut s, _) = session_at_charselect(&["Alpha"]);
        let payloads = [
            ActionPayload::Other {
                opcode: 0x00A1,
                payload: Vec::new(),
            },
            ActionPayload::AutonomyLevel { level: 2 },
            ActionPayload::JumpNonAutonomous { extent: 1.0 },
        ];
        let mut seqs = Vec::new();
        for p in &payloads {
            let step = s.send_action(p);
            let out = step.send.first().expect("one datagram per small action");
            let (_, queue, blob) = sent_blob(out);
            assert_eq!(queue, 3, "every GameAction rides queue 3 (§3.1)");
            seqs.push(GameAction::decode(&blob).unwrap().sequence);
        }
        assert_eq!(seqs, vec![1, 2, 3]);
        assert_eq!(s.actions_sent(), 3);
        // Item EW1 — `ExitWorldDisconnect`'s `SetEventCounter(0)` (§3.22.5.1 step 10).
        s.exit_world_disconnect();
        assert_eq!(s.actions_sent(), 0);
    }

    fn player_create_blob(gid: u32) -> Vec<u8> {
        let mut w = Writer::new();
        w.u32(0xF746);
        w.u32(gid);
        w.into_inner()
    }

    /// A minimal ObjectCreate for `gid` with the §3.7.7 example position.
    fn object_create_blob(gid: u32, name: &str) -> Vec<u8> {
        use ac_proto::objects::physics_flags as pf;
        let mut w = Writer::new();
        w.u32(0xF745);
        w.u32(gid);
        w.u8(0x11); // ObjDesc: version, zero counts
        w.u8(0);
        w.u8(0);
        w.u8(0);
        w.u32(pf::POSITION | pf::CSETUP);
        w.u32(0x400);
        w.u32(0x00E6_041D); // objcell
        for v in [191.94f32, 4.51, 0.005] {
            w.f32(v);
        }
        for v in [-0.9620f32, 0.0, 0.0, -0.2732] {
            w.f32(v);
        }
        w.u32(0x0200_0001); // setup
        for _ in 0..9u16 {
            w.u16(0);
        }
        w.align4();
        w.u32(0); // PWD header
        w.pstring(&PString::new(name));
        w.u16(1); // wcid
        w.u16(0x64); // icon
        w.u32(0x10);
        w.u32(0); // bitfield
        w.align4();
        w.into_inner()
    }

    /// The same create, but carrying an `ObjDesc` -- the login dressing an
    /// `0xF625` then merges onto (A·R101).
    fn dressed_create_blob(gid: u32, name: &str, desc: &objects::ObjDesc) -> Vec<u8> {
        use ac_proto::objects::physics_flags as pf;
        let mut w = Writer::new();
        w.u32(0xF745);
        w.u32(gid);
        desc.write(&mut w)
            .expect("the fixture descriptor is writable");
        w.u32(pf::POSITION | pf::CSETUP);
        w.u32(0x400);
        w.u32(0x00E6_041D);
        for v in [191.94f32, 4.51, 0.005] {
            w.f32(v);
        }
        for v in [-0.9620f32, 0.0, 0.0, -0.2732] {
            w.f32(v);
        }
        w.u32(0x0200_0001);
        for _ in 0..9u16 {
            w.u16(0); // every stamp 0, INSTANCE_TS included
        }
        w.align4();
        w.u32(0);
        w.pstring(&PString::new(name));
        w.u16(1);
        w.u16(0x64);
        w.u32(0x10);
        w.u32(0);
        w.align4();
        w.into_inner()
    }

    /// **The trace is a MEASUREMENT INSTRUMENT, so it is validated against known
    /// answers before it is pointed at the unknown** (`CLAUDE.md`: B.4b built a
    /// roll estimator, ran it on its own renders where the truth was +7.5 deg,
    /// got +0.5, and so learned the method was wrong rather than reporting
    /// "retail is too noisy").
    ///
    /// All four §3.6 verdicts are driven here with the answer known in advance,
    /// including the one the un-equip investigation turns on: an **explicit
    /// revert** — the part re-named with the Setup's default GfxObj, which is
    /// what `messages-inbound.md` §3.7.9 (A·R108) says an un-equip is on the wire
    /// — must trace as `Applied` with the default DID in BOTH `parts` and
    /// `merged_parts`. If a live run shows anything else for a removal, the
    /// difference is the shard's or this client's, and not the trace's.
    #[test]
    fn the_obj_desc_trace_reports_all_four_verdicts_over_known_events() {
        use ac_proto::objects::{
            did_base, obj_desc_event, AnimPartChange, ObjDesc, PhysicsTimestampPack,
        };
        const HELM: u32 = did_base::GFX_OBJ + 0x2CF7;
        const BARE_HEAD: u32 = did_base::GFX_OBJ + 0x005A;
        const HEAD_PART: u8 = 16;
        let gid = 0x5000_00AB;

        let trace_of = |step: &Step| -> ObjDescTrace {
            step.events
                .iter()
                .find_map(|e| match e {
                    Event::ObjDescEventSeen(t) => Some((**t).clone()),
                    _ => None,
                })
                .expect("every 0xF625 raises exactly one trace")
        };
        let send = |s: &mut Session, desc: &ObjDesc, ts1: u16, ts2: u16| -> ObjDescTrace {
            let blob = obj_desc_event(
                ObjectId(gid),
                desc,
                PhysicsTimestampPack {
                    instance_ts: ts1,
                    kind_ts: ts2,
                },
            )
            .expect("encodable");
            trace_of(&s.on_object_blob(&blob))
        };
        let helmed = ObjDesc {
            ap_changes: vec![AnimPartChange {
                part_index: HEAD_PART,
                part_id: HELM,
            }],
            ..Default::default()
        };
        let revert = ObjDesc {
            ap_changes: vec![AnimPartChange {
                part_index: HEAD_PART,
                part_id: BARE_HEAD,
            }],
            ..Default::default()
        };

        // (a) An event for an object the client has never been told about.
        let mut s = Session::new();
        let t = send(&mut s, &revert, 0, 1);
        assert_eq!(t.verdict, ObjDescVerdict::Queued);
        assert!(
            !t.known,
            "`known` is the flag that says the gid was a stranger"
        );
        assert_eq!(t.parts, vec![(HEAD_PART, BARE_HEAD)]);
        assert_eq!(t.merged_parts, None);

        // The create introduces it wearing the helm (all nine stamps zero).
        let mut s = Session::new();
        s.on_object_blob(&dressed_create_blob(gid, "Rowan", &helmed));

        // (b) The un-equip: an EXPLICIT REVERT to the Setup default. This is the
        //     shape the live run is looking for, and it must land.
        let t = send(&mut s, &revert, 0, 1);
        assert_eq!(t.verdict, ObjDescVerdict::Applied);
        assert!(t.known);
        assert_eq!(t.ts1, 0);
        assert_eq!(t.stored_instance, 0, "equal is the only case that ACTS");
        assert_eq!(
            (t.ts2, t.stored_objdesc),
            (1, 0),
            "the stamps are the PRE-gate pair"
        );
        assert_eq!(t.parts, vec![(HEAD_PART, BARE_HEAD)]);
        assert_eq!(
            t.merged_parts,
            Some(vec![(HEAD_PART, BARE_HEAD)]),
            "a named revert must REPLACE the helm in the merged descriptor"
        );

        // (c) The same stamp again: the second gate is strictly newer.
        let t = send(&mut s, &helmed, 0, 1);
        assert_eq!(t.verdict, ObjDescVerdict::RefusedStaleObjDescTs);
        assert_eq!(t.merged_parts, None);

        // (d) A stale instance stamp.
        let t = send(&mut s, &helmed, 0xFFFF, 9);
        assert_eq!(t.verdict, ObjDescVerdict::OldInstance);

        // …and the object still wears the reverted head through all of that.
        let worn = s
            .objects()
            .find(|o| o.gid.0 == gid)
            .and_then(|o| o.obj_desc.clone())
            .expect("filed");
        assert_eq!(
            worn.ap_changes
                .iter()
                .map(|a| (a.part_index, a.part_id))
                .collect::<Vec<_>>(),
            vec![(HEAD_PART, BARE_HEAD)],
            "two refused events must not put the helm back on"
        );

        // The line a live run will be read from actually carries the operands.
        let line = t.line();
        for want in [
            "0xF625",
            "gid=0x500000AB",
            "verdict=OldInstance",
            "parts[1]=",
        ] {
            assert!(line.contains(want), "the trace line lost {want}: {line}");
        }
    }

    /// A·R101 / `messages-inbound.md` §3.7.9 + `world/inventory.md` §3.6: a
    /// re-dress for an object the client has **not been told about** is queued
    /// under its gid and replayed by the create that introduces it.
    ///
    /// This pins an ORDERING, and the ordering is the whole test. The replay
    /// happens inside `InventoryModel::apply`, which runs at the TOP of
    /// `handle_object_blob`; the create's own `KnownObject` is inserted further
    /// down the same function. Drain the accepted re-dresses before that and the
    /// directory has no entry to apply them to, so the queued event is dropped in
    /// silence — nothing errors, the object simply wears its create's clothes
    /// forever. The drain therefore runs after the match, and this is what says so.
    #[test]
    fn a_queued_obj_desc_event_is_applied_by_the_create_that_unblocks_it() {
        use ac_proto::objects::{
            did_base, obj_desc_event, AnimPartChange, ObjDesc, PhysicsTimestampPack,
            TextureMapChange,
        };
        let gid = 0x5000_0AB1;
        let mut s = Session::new();

        // The re-dress arrives FIRST: a hat on a head the client has never seen.
        let hat = ObjDesc {
            ap_changes: vec![AnimPartChange {
                part_index: 0,
                part_id: did_base::GFX_OBJ + 0x1A28,
            }],
            ..Default::default()
        };
        s.on_object_blob(
            &obj_desc_event(
                ObjectId(gid),
                &hat,
                PhysicsTimestampPack {
                    instance_ts: 0,
                    kind_ts: 1,
                },
            )
            .expect("encodable"),
        );
        assert!(
            s.objects().all(|o| o.gid.0 != gid),
            "§3.6 QUEUES an event for an unknown object -- it must not invent one"
        );

        // …then the create that introduces the object, wearing a shirt.
        let shirt = ObjDesc {
            tm_changes: vec![TextureMapChange {
                part_index: 9,
                old_tex_id: did_base::SURFACE_TEXTURE + 0x0001,
                new_tex_id: did_base::SURFACE_TEXTURE + 0x0002,
            }],
            ..Default::default()
        };
        s.on_object_blob(&dressed_create_blob(gid, "Society Greeter", &shirt));

        let worn = s
            .objects()
            .find(|o| o.gid.0 == gid)
            .and_then(|o| o.obj_desc.clone())
            .expect("the create filed the object");
        assert_eq!(
            worn.ap_changes, hat.ap_changes,
            "the queued 0xF625's part change is gone -- the drain ran before the \
             directory had the object the create introduces"
        );
        assert_eq!(
            worn.tm_changes, shirt.tm_changes,
            "the create's own texture override did not survive the replayed \
             re-dress -- §3.7's restore is PALETTES ONLY"
        );
    }
}

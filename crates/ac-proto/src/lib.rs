//! Wire message types + codec.
//!
//! Implemented strictly from `../specs/net/messages-inbound.md` (2.5, WE·R3) and
//! `../specs/net/messages-outbound.md` (2.6, WE·R1). Currently: the AC wire
//! primitives (length-prefixed self-aligning strings, 4-byte alignment,
//! count-prefixed arrays, packed DIDs), the inbound **login subset**
//! (`CharacterSet`, `WorldInfo`, `CharacterError`, plus the opcode table for the
//! login + DDD bands), the inbound **q10 object subset** (`objects` — ObjectCreate
//! with its three descs, PlayerCreate, UpdatePosition, the 16-opcode dispatch
//! switch), the outbound **GameAction frame** (`{0xF7B1, sequence, opcode,
//! payload}`) with the **movement + chat subset** payloads, and the outbound
//! **world-entry messages** (`enter` — the bare-opcode trio + the DDD iteration
//! declaration), the item / inventory actions and answers (`items` / `answers`), and
//! the **combat** actions and outcome events (`combat` / `combatevents`). Messages whose payload the specs mark DERIVED-only
//! (`EnterGame_ServerReady`, the reject reasons, the DDD `Archive` interrogation
//! bodies, `TurnToEvent`) are surfaced as opaque `Other` — decoding them from a
//! guess would be a wall violation, not a feature.
//!
//! This crate owns byte layout only. Routing a blob to the right decoder is the
//! caller's job: inbound dispatch is **by queueID first** (q9 login/events, q5 DDD,
//! q10 objects — inbound §3.2), then by opcode; every outbound GameAction rides
//! queueID 3 (outbound §3.2). Fragmentation, checksums, and crypto live in `ac-net`.

pub mod allegiance;
pub mod allegianceevents;
pub mod answers;
pub mod book;
pub mod chargen;
pub mod chat;
pub mod chatevents;
pub mod combat;
pub mod combatevents;
pub mod contracts;
pub mod enter;
pub mod fellowevents;
pub mod fellowship;
pub mod friends;
pub mod inbound;
pub mod interact;
pub mod interactevents;
pub mod itemmana;
pub mod items;
pub mod magic;
pub mod magicevents;
pub mod movement;
pub mod objects;
pub mod outbound;
pub mod queryage;
pub mod titles;
pub mod trade;
pub mod tradeevents;
pub mod train;
pub mod turbinechat;
pub mod vendor;
pub mod wire;

pub use allegiance::AllegianceAction;
pub use allegianceevents::{
    AllegianceData, AllegianceEvent, AllegianceEventMessage, AllegianceHierarchy,
    AllegianceProfile, BindPoint, TimeOnline,
};
pub use answers::{AnswerMessage, ContentProfile, ItemAnswer, SalvageResult};
pub use chat::ChatAction;
pub use chatevents::{ChatEvent, ChatEventMessage, ChatRoomTracker, SquelchDb, SquelchInfo, VLong};
pub use combat::{CombatAction, USE_POWER_BAR_LEVEL};
pub use combatevents::{CombatEvent, CombatEventMessage};
pub use enter::{
    character_enter_world, ddd_end, decode_character_enter_world, enter_world_request, DddBeginDdd,
    DddData, DddInterrogation, DddInterrogationResponse, IterItem, IterationSet, MissingIteration,
    TaggedIterationList,
};
pub use fellowevents::{
    Fellow, FellowEvent, FellowEventMessage, Fellowship, FellowshipLock, FellowshipLocks,
};
pub use fellowship::FellowshipAction;
pub use friends::{FriendAction, FriendData, FriendsUpdate, FriendsUpdateMessage};
pub use inbound::{CharacterIdentity, CharacterSet, InboundMessage, WorldInfo};
pub use interact::InteractAction;
pub use interactevents::{
    AccessHead, GuestInfo, Har, HouseData, HousePayment, HouseProfile, InteractEvent,
    InteractEventMessage, RestrictionDb,
};
pub use items::{ItemAction, PackableIdList};
pub use magic::MagicAction;
pub use magicevents::{
    CastEffect, Enchantment, MagicEvent, MagicEventMessage, StatMod, INVALID_TIME,
};
pub use movement::{
    decode_movement_event, decode_position_and_movement, InterpretedMotionStateWire, MovementBody,
    MovementEvent, MovementPayload,
};
pub use objects::{
    ObjectCreate, ObjectMessage, PhysicsDesc, PhysicsTimestampPack, PositionPack, PublicWeenieDesc,
};
pub use outbound::{
    ActionPayload, AutonomousPosition, GameAction, Jump, MoveToState, Position, RawCommand,
    RawMotionState, Timestamps, GAME_ACTION_MAGIC,
};
pub use titles::{TitleAction, TitleEvent, TitleEventMessage};
pub use train::TrainAction;
pub use wire::{CodecError, PString, Reader, Writer};

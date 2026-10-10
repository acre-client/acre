//! `ac-social` — the social layer: chat, and the two social **graphs**, over
//! `ac-proto`'s bytes.
//!
//! Implemented strictly from `../specs/net/messages-outbound.md` §3.12 / §3.13 / §3.14,
//! `messages-inbound.md` §3.13 / §3.14 / §3.15 and `types/enums.md` §9 (`10.1`–`10.4`).
//!
//! The split follows the one `ac-magic` and `ac-character` already take, for the reason
//! `client/CLAUDE.md` gives: **`ac-proto` owns wire layout**, so the fifteen
//! `CM_Communication` senders and the ten dispatchers this band adds live in
//! [`ac_proto::chat`] and [`ac_proto::chatevents`], and what is here is everything that
//! is *not* bytes —
//!
//! - [`vocab`] — the channel-id and chat-type vocabularies, and the two ways the
//!   client's own name table disagrees with the PDB enum;
//! - [`squelch`] — `CanHear`, the two-part filter, over the database the **server**
//!   owns and sends whole;
//! - [`send`] — the five local refusals and the AFK normalisation that decide whether a
//!   message is built at all;
//! - [`chat`] — routing an arrived line to a destination, and answering a tell.
//!
//! ## Two things a reader should know before using any of it
//!
//! **There are two chat systems and only one of them is this protocol.** The AC1
//! channel system rides `0xF7B1` GameActions on queue 3 and its channels are allegiance
//! and fellowship structure plus the staff channels. **General and Trade are not in it
//! at all** — they are Turbine Chat rooms, on a separate service with a separate
//! protocol, and this protocol's only involvement is to hand the client their room ids
//! (`0x0295`) and carry the join/leave notices. A client that implements the whole of
//! §3.12 still cannot say anything on General; that is out of scope for `10.1` and for
//! M10's gate.
//!
//! **This crate holds no state the server owns.** No squelch list of its own (every
//! `0x01F4` replaces the whole database), no AFK flag (that is `PropertyBool 110` on the
//! player's own qualities, read through `ac-object`'s store), no channel membership (the
//! client is never told which channels it is on). Each of those would be the second
//! source of truth the specs keep warning about.
//!

//! ## The two graphs (`10.2` / `10.3`)
//!
//! [`fellowship`] and [`allegiance`] are the two pieces of live **state** this band
//! carries, and they are shaped by their protocols rather than by each other:
//!
//! - the **roster** is edited. Six of `CM_Fellowship`'s seven inbound messages are
//!   roster edits — add, replace, remove, destroy — and only one of them replaces the
//!   whole object.
//! - the **monarchy tree** is not. `CM_Allegiance` has **no incremental edit at all**:
//!   `0x0020` replaces the whole profile and the other three inbound messages change
//!   nothing. A model offering an incremental "break this bond" would be inventing a
//!   message the protocol does not have.
//!
//! **Neither graph is ever mutated on send.** Both models' outbound builders read the
//! state and never write it — which is more than tidiness in the allegiance case, where
//! the Break message is *only* constructible from what the last `0x0020` delivered.
//!
//! Verified by `cargo xtask parity net-chat`, `social-action` and `social-event`.

pub mod allegiance;
pub mod chat;
pub mod fellowship;
pub mod send;
pub mod squelch;
pub mod turbine;
pub mod vocab;

pub use allegiance::{
    full_name as allegiance_full_name, title as allegiance_title, AddError, AllegianceModel,
    AllegianceTree, HouseAction, LockAction, TreeNode,
};
pub use chat::{ChatLine, ChatModel, Destination, DropReason, ListKind, Received};
pub use fellowship::{FellowshipModel, FellowshipRefused};
pub use send::Refused;
pub use squelch::{Audible, CanHear, Hearing};
pub use turbine::TurbineClient;
pub use vocab::{
    channel_id, channel_name, chat_type_name, is_legal_channel, player_option, player_option_name,
    set_player_option, PLAYER_OPTIONS,
};

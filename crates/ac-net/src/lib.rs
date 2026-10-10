//! UDP transport session: framing, checksum, sequencing, retransmit.
//!
//! Implemented strictly from `../specs/net/`. Currently: the transport datagram
//! (`specs/net/transport.md`) — the 20-byte `ProtoHeader`, the flags word, optional
//! headers, blob-fragment framing, the `CalcChecksum32` whole-packet checksum, and
//! the sequence/NAK/ack state machines; and the checksum encryption
//! (`specs/net/crypto.md`) — AC-seeded ISAAC-32 and the positional per-packet key
//! schedule; and blob fragment reassembly and ordering (`specs/net/fragments.md`)
//! — the slot-indexed reassembler, the `NetBlobID` fields, the ephemeral
//! drop-the-stale path, and the `WOrderHdr`/`OrderHdr` + `TSRecv` consumer
//! ordering layer; the session/handshake optional headers (`specs/net/session.md`)
//! in `session`; and the outbound encrypted/reliable channel (`fragments.md`
//! §3.1/§3.7, WE·C1) in `send` — blobID assignment, the 448-byte splitter,
//! sequenced packetization with checksum encryption, and NAK-driven verbatim
//! retransmit. Deliberately absent, owned by later specs: message semantics
//! (2.5/2.6). This crate owns wire mechanics only — no sockets, no timers, no I/O
//! policy; the connection pump (`acre`) drives it.

pub mod checksum;
pub mod crypto;
pub mod frag;
pub mod frame;
pub mod send;
pub mod seq;
pub mod session;

pub use checksum::{calc_checksum32, header_checksum, CHECKSUM_MAGIC};
pub use crypto::{Isaac, KeySchedule};
pub use frag::{
    AcceptOutcome, CompletedBlob, FragError, OrderHdr, Reassembler, TsAdd, TsRecv, WOrderHdr,
    FRAG_DATA_MAX, TSRECV_ESCAPE_HELD, TSRECV_ESCAPE_SECS,
};
pub use frame::{
    BlobFragHeader, Fragment, FrameError, OptionalHeader, Packet, ProtoHeader, FRAG_HEADER_SIZE,
    MAX_DATAGRAM, PROTO_HEADER_SIZE,
};
pub use send::{
    band_type_byte, compose_blob_id, fragmentize, BlobIdAllocator, SendChannel, SendError,
};
pub use seq::{RecvDisposition, RecvState, RetransmitAnswer, SendState, SentRecord};
pub use session::{
    build_connect_response, build_login_request, build_logoff, build_world_login_request,
    ConnectHeaderData, NetError, ReferralStruct, ServerSwitch, SessionError, SessionHeader,
    SessionPacket, SockAddrIn,
};

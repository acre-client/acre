//! Session optional headers and the handshake wire layer — `specs/net/session.md`.
//!
//! The connection lifecycle (LoginRequest → ConnectRequest → ConnectResponse →
//! Referral → WorldLoginRequest → … → ServerSwitch, plus LogOff/Disconnect) rides
//! *session* optional headers that [`crate::frame`] deliberately leaves unframable —
//! the transport spec (2.1) knew their bits but not their payloads, so
//! [`crate::frame::Packet::parse`] reports them as
//! [`crate::frame::FrameError::UnknownOptionalHeader`]. Now that 2.3 pins their
//! layouts (§3.4), this module frames them: [`SessionPacket::parse`] is a
//! session-aware datagram parser (every optional-header bit in ascending order, then
//! blob fragments), and the `build_*` functions emit the client's unsequenced
//! handshake packets, sealed with the plain (unencrypted) checksum of `transport.md`
//! §3.6 — the whole handshake is seqID 0 and unencrypted (§4), so no keystream is
//! involved.
//!
//! `frame::Packet::parse` is left untouched on purpose: the transport parity check
//! (`net-frame`) asserts an exact count of handshake packets *skipped* as unframable,
//! and framing them there would move that number. The two parsers coexist — transport
//! framing stays transport-only; this is the session-aware superset.
//!
//! One thing this module cannot do from the spec: build the **LoginRequest's auth
//! blob** (the AccountPassword `NetAuthenticator`). §3.9 pins the field *order* but
//! not the `accountID` / `CGrowBuffer` / authType byte layouts (§5 open question), so
//! [`build_login_request`] takes the already-serialized blob as an argument and the
//! caller must supply it. See `acre::auth`.

use crate::checksum::{calc_checksum32, header_checksum};
use crate::frame::{
    flags, BlobFragHeader, Fragment, ProtoHeader, FRAG_HEADER_SIZE, PROTO_HEADER_SIZE,
};

/// The session optional-header flag bits (§3.4). Each announces one optional header
/// appended after the fixed header in ascending bit order (`transport.md` §3.3).
pub mod session_flags {
    /// S→C `CServerSwitchStruct{u32 dwSeqNo, u32 Type}`, 8 bytes.
    pub const SERVER_SWITCH: u32 = 0x0000_0100;
    /// S→C `sockaddr_in`, 16 bytes.
    pub const SERVER_NAME: u32 = 0x0000_0200;
    /// S→C `CReferralStruct`, 32 bytes.
    pub const REFERRAL: u32 = 0x0000_0800;
    /// C→S zero-length "goodbye".
    pub const LOG_OFF: u32 = 0x0000_8000;
    /// C→S `CLogonHeader`, variable.
    pub const LOGIN_REQUEST: u32 = 0x0001_0000;
    /// C→S `u64` referral cookie, 8 bytes.
    pub const WORLD_LOGIN_REQUEST: u32 = 0x0002_0000;
    /// S→C `CConnectHeaderData`, 32 bytes.
    pub const CONNECT_REQUEST: u32 = 0x0004_0000;
    /// C→S `u64` cookie echo, 8 bytes.
    pub const CONNECT_RESPONSE: u32 = 0x0008_0000;
    /// S→C `NetError{u32 stringID, u32 tableID}`, 8 bytes (logon/auth error).
    pub const AUTH_ERROR: u32 = 0x0010_0000;
    /// both directions `NetError{u32 stringID, u32 tableID}`, 8 bytes.
    pub const DISCONNECT: u32 = 0x0020_0000;
    /// both directions, 8 opaque bytes (out of scope; framed for skipping).
    pub const ICMD_COMMAND: u32 = 0x0040_0000;
}

/// `ServerSwitchType` (§3.4).
pub const SS_WORLD_SWITCH: u32 = 0;
/// `ServerSwitchType` (§3.4).
pub const SS_LOGON_SWITCH: u32 = 1;

/// `sockaddr_in` as it rides Referral / ServerName (§3.4). `family` little-endian,
/// `port` big-endian on the wire; `addr` is the four octets in order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SockAddrIn {
    pub family: u16,
    pub port: u16,
    pub addr: [u8; 4],
}

impl SockAddrIn {
    const SIZE: usize = 16;

    fn parse(b: &[u8]) -> SockAddrIn {
        SockAddrIn {
            family: u16::from_le_bytes([b[0], b[1]]),
            port: u16::from_be_bytes([b[2], b[3]]),
            addr: [b[4], b[5], b[6], b[7]],
            // b[8..16] is the sockaddr zero pad, ignored.
        }
    }

    /// `"a.b.c.d:port"`.
    pub fn to_host_string(self) -> String {
        let [a, b, c, d] = self.addr;
        format!("{a}.{b}.{c}.{d}:{}", self.port)
    }
}

/// `CConnectHeaderData` — the ConnectRequest payload (§3.4, 0x20 bytes). Delivers the
/// connection cookie (echoed in ConnectResponse), the server's `NetID` (the recID the
/// client sends with, §3.3), and the two ISAAC seeds (`crypto.md` §3.2).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ConnectHeaderData {
    /// `double ServerTime` — kept as its raw 64 bits (not needed to drive the session).
    pub server_time_bits: u64,
    pub cookie: u64,
    pub net_id: u32,
    pub outgoing_seed: u32,
    pub incoming_seed: u32,
}

impl ConnectHeaderData {
    const SIZE: usize = 0x20;

    fn parse(b: &[u8]) -> ConnectHeaderData {
        let u32le = |o: usize| u32::from_le_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]]);
        let u64le = |o: usize| u64::from_le_bytes(b[o..o + 8].try_into().expect("len"));
        ConnectHeaderData {
            server_time_bits: u64le(0x00),
            cookie: u64le(0x08),
            net_id: u32le(0x10),
            outgoing_seed: u32le(0x14),
            incoming_seed: u32le(0x18),
            // 0x1C..0x20 is an unread pad.
        }
    }
}

/// `CReferralStruct` — the world handoff (§3.4, 0x20 bytes). The `cookie` here is the
/// *referral* cookie echoed in the WorldLoginRequest — distinct from the world
/// ConnectRequest's own connect cookie (§4). `addr` is the world server.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReferralStruct {
    pub cookie: u64,
    pub addr: SockAddrIn,
    pub id_server: u16,
}

impl ReferralStruct {
    const SIZE: usize = 0x20;

    fn parse(b: &[u8]) -> ReferralStruct {
        ReferralStruct {
            cookie: u64::from_le_bytes(b[0..8].try_into().expect("len")),
            addr: SockAddrIn::parse(&b[8..24]),
            id_server: u16::from_le_bytes([b[24], b[25]]),
            // b[26..32] is padding + tail pad (uninitialized in retail — ignored).
        }
    }
}

/// `CServerSwitchStruct` (§3.4, 8 bytes).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ServerSwitch {
    /// `dwSeqNo` — a `CTimestamp`, used for switch-history dedup.
    pub seq_no: u32,
    /// `Type`: [`SS_WORLD_SWITCH`] / [`SS_LOGON_SWITCH`].
    pub kind: u32,
}

/// `NetError` on the wire (§3.4, 8 bytes): a string-table reference to the reason.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NetError {
    pub string_id: u32,
    pub table_id: u32,
}

/// `ID_NetError_None` — the client's clean-disconnect reason (§3.8).
pub const NET_ERROR_NONE: NetError = NetError {
    string_id: 0,
    table_id: 0,
};

/// One decoded session optional header (§3.4). Transport optional headers
/// (NAK/Ack/Flow/…) are skipped by [`SessionPacket::parse`], not represented here.
#[derive(Debug, Clone, PartialEq)]
pub enum SessionHeader {
    /// 0x100 — world/logon switch.
    ServerSwitch(ServerSwitch),
    /// 0x200 — the logon server address (`m_LogonData.ServerAddr`).
    ServerName(SockAddrIn),
    /// 0x800 — the world handoff.
    Referral(ReferralStruct),
    /// 0x8000 — client goodbye (zero-length).
    LogOff,
    /// 0x20000 — the referral cookie, echoed to the world server.
    WorldLoginRequest(u64),
    /// 0x40000 — the connection cookie, NetID, and seeds.
    ConnectRequest(ConnectHeaderData),
    /// 0x80000 — the cookie echo.
    ConnectResponse(u64),
    /// 0x100000 — a logon/auth error.
    AuthError(NetError),
    /// 0x200000 — a connection Disconnect with its reason.
    Disconnect(NetError),
    /// 0x400000 — out of scope; the 8 opaque bytes are kept so callers can see it.
    ICmd([u8; 8]),
}

impl SessionHeader {
    /// The flag bit that announces this header.
    pub fn mask(&self) -> u32 {
        use session_flags as f;
        match self {
            SessionHeader::ServerSwitch(_) => f::SERVER_SWITCH,
            SessionHeader::ServerName(_) => f::SERVER_NAME,
            SessionHeader::Referral(_) => f::REFERRAL,
            SessionHeader::LogOff => f::LOG_OFF,
            SessionHeader::WorldLoginRequest(_) => f::WORLD_LOGIN_REQUEST,
            SessionHeader::ConnectRequest(_) => f::CONNECT_REQUEST,
            SessionHeader::ConnectResponse(_) => f::CONNECT_RESPONSE,
            SessionHeader::AuthError(_) => f::AUTH_ERROR,
            SessionHeader::Disconnect(_) => f::DISCONNECT,
            SessionHeader::ICmd(_) => f::ICMD_COMMAND,
        }
    }
}

/// A session-aware framed datagram: the fixed header, the decoded session optional
/// headers, and the blob fragments. Transport optional headers are validated for size
/// and skipped (their content is [`crate::frame`]'s job); only [`ack_sequence`] is
/// surfaced because the driver may want the cumulative flush id.
///
/// [`ack_sequence`]: SessionPacket::ack_sequence
#[derive(Debug, Clone, PartialEq)]
pub struct SessionPacket {
    pub header: ProtoHeader,
    pub session: Vec<SessionHeader>,
    pub fragments: Vec<Fragment>,
    /// The last AckSequence (0x4000) value seen on this datagram, if any.
    pub ack_sequence: Option<u32>,
    /// The seqIDs of a RequestRetransmit (0x1000) on this datagram, if any — the
    /// peer NAKing our sequenced packets; the send channel answers with verbatim
    /// resends (`fragments.md` §3.7.3).
    pub request_retransmit: Option<Vec<u32>>,
    /// The seqIDs of a RejectRetransmit / EmptyAck (0x2000) on this datagram, if any —
    /// ids the peer can no longer produce; the receiver drops them from the set it is
    /// NAKing (`HandleEmptyAck`, `transport.md` §3.8).
    pub reject_retransmit: Option<Vec<u32>>,
    /// The TimeSync (0x01000000) double on this datagram, if any — seconds of the
    /// server's world clock, `Timer::set_time`'s one input (`render/sky.md` §3.8).
    pub time_sync: Option<f64>,
    /// Σ `CalcChecksum32` over each optional header and each fragment's header and
    /// data, every one as its own segment (`transport.md` §3.6) — the part of the
    /// checksum the crypto layer XORs on sequenced packets. Accumulated during
    /// parse so [`SessionPacket::verify_checksum`] needs no re-walk.
    pub fragment_sum: u32,
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum SessionError {
    #[error("truncated: need {need} bytes, have {have}")]
    Truncated { need: usize, have: usize },
    #[error("optional header bit {mask:#010x} appeared inbound but has no fixed size here")]
    UnsizableOptional { mask: u32 },
    #[error("BlobFragments flag set but no fragment bytes follow")]
    MissingFragments,
    #[error("{count} slack bytes after the last framed element")]
    TrailingBytes { count: usize },
}

impl SessionPacket {
    /// Frame one datagram, decoding every optional-header bit in ascending order and
    /// then the blob fragments. Unlike [`crate::frame::Packet::parse`] this recognises
    /// the session headers (§3.4). The checksum is **not** verified — sequenced
    /// packets carry an encrypted checksum (`crypto.md`) whose keystream this layer
    /// does not model; the *fragment data itself is plaintext* and reassembles without
    /// keys (§4), which is what reaching character select relies on.
    pub fn parse(datagram: &[u8]) -> Result<SessionPacket, SessionError> {
        let header = ProtoHeader::parse(datagram).map_err(|_| SessionError::Truncated {
            need: PROTO_HEADER_SIZE,
            have: datagram.len(),
        })?;
        // The receiver sizes the payload from the length it was handed — `recvfrom`'s
        // return less the 20-byte header — never from `datalen_` (`transport.md`
        // §3.9; §3.2's table: "the receiver still trusts the `recvfrom` length").
        let payload = &datagram[PROTO_HEADER_SIZE..];

        let mut cur = payload;
        let mut session = Vec::new();
        let mut ack_sequence = None;
        let mut request_retransmit = None;
        let mut reject_retransmit = None;
        let mut time_sync = None;
        let mut fragment_sum = 0u32;
        for bit in 8..32 {
            let mask = 1u32 << bit;
            if header.flags & mask == 0 {
                continue;
            }
            // Each optional header checksums as its own segment over its own raw
            // bytes (`transport.md` §3.6/§4 — CalcChecksum32 is length-seeded and
            // not additive across splits).
            let before = cur;
            let decoded = decode_optional(mask, &mut cur)?;
            let consumed = before.len() - cur.len();
            fragment_sum = fragment_sum.wrapping_add(calc_checksum32(&before[..consumed]));
            match decoded {
                Decoded::Session(h) => session.push(h),
                Decoded::AckSequence(n) => ack_sequence = Some(n),
                Decoded::RequestRetransmit(ids) => request_retransmit = Some(ids),
                Decoded::RejectRetransmit(ids) => reject_retransmit = Some(ids),
                Decoded::TimeSync(t) => time_sync = Some(t),
                Decoded::Skipped => {}
            }
        }

        let mut fragments = Vec::new();
        if header.flags & flags::BLOB_FRAGMENTS != 0 {
            if cur.is_empty() {
                return Err(SessionError::MissingFragments);
            }
            // `SplitPacketData` → `BlobFrag::CreateForRecv` (`fragments.md` §3.2): tile
            // while a fragment is valid and fits; the first that is not ends the region
            // and the fragments before it stand. `numFrags`/`blobNum` are the
            // reassembler's guards (§3.3), not the split's.
            loop {
                let before = cur;
                let Some(frag) = split_fragment(&mut cur) else {
                    break;
                };
                // A fragment contributes two segments: its 16-byte header and its
                // data (`NetPacket::AddFrag`, §3.6).
                fragment_sum = fragment_sum
                    .wrapping_add(calc_checksum32(&before[..FRAG_HEADER_SIZE]))
                    .wrapping_add(calc_checksum32(&frag.data));
                fragments.push(frag);
            }
        } else if !cur.is_empty() {
            return Err(SessionError::TrailingBytes { count: cur.len() });
        }

        Ok(SessionPacket {
            header,
            session,
            fragments,
            ack_sequence,
            request_retransmit,
            reject_retransmit,
            time_sync,
            fragment_sum,
        })
    }

    /// Verify this packet's whole-packet checksum (`transport.md` §3.6,
    /// `crypto.md` §3.6): the wire `checksum_` must equal the header's
    /// `0xBADD70DD`-magic self-checksum plus the fragment-sum — XORed with `key`
    /// for a sequenced (flag 0x02) packet, in the clear otherwise. The caller
    /// supplies `key` from the direction's [`crate::crypto::KeySchedule`]
    /// (`key_for(seqID)` — gap keys pre-drawn, retransmits reusing their id's key).
    pub fn verify_checksum(&self, key: Option<u32>) -> bool {
        let content = match key {
            Some(k) => self.fragment_sum ^ k,
            None => self.fragment_sum,
        };
        self.header.checksum == header_checksum(&self.header.encode()).wrapping_add(content)
    }
}

enum Decoded {
    Session(SessionHeader),
    AckSequence(u32),
    RequestRetransmit(Vec<u32>),
    RejectRetransmit(Vec<u32>),
    /// `CTimeSyncHeader::m_time` (`render/sky.md` §3.8): one LE `double`, seconds.
    TimeSync(f64),
    Skipped,
}

fn take<'a>(cur: &mut &'a [u8], n: usize) -> Result<&'a [u8], SessionError> {
    if cur.len() < n {
        return Err(SessionError::Truncated {
            need: n,
            have: cur.len(),
        });
    }
    let (head, rest) = cur.split_at(n);
    *cur = rest;
    Ok(head)
}

fn decode_optional(mask: u32, cur: &mut &[u8]) -> Result<Decoded, SessionError> {
    use session_flags as sf;
    let u32le = |b: &[u8]| u32::from_le_bytes(b.try_into().expect("len"));
    let u64le = |b: &[u8]| u64::from_le_bytes(b.try_into().expect("len"));
    let net_error = |b: &[u8]| NetError {
        string_id: u32le(&b[0..4]),
        table_id: u32le(&b[4..8]),
    };
    Ok(match mask {
        sf::SERVER_SWITCH => {
            let b = take(cur, 8)?;
            Decoded::Session(SessionHeader::ServerSwitch(ServerSwitch {
                seq_no: u32le(&b[0..4]),
                kind: u32le(&b[4..8]),
            }))
        }
        sf::SERVER_NAME => {
            let b = take(cur, SockAddrIn::SIZE)?;
            Decoded::Session(SessionHeader::ServerName(SockAddrIn::parse(b)))
        }
        sf::REFERRAL => {
            let b = take(cur, ReferralStruct::SIZE)?;
            Decoded::Session(SessionHeader::Referral(ReferralStruct::parse(b)))
        }
        sf::LOG_OFF => Decoded::Session(SessionHeader::LogOff),
        sf::WORLD_LOGIN_REQUEST => {
            Decoded::Session(SessionHeader::WorldLoginRequest(u64le(take(cur, 8)?)))
        }
        sf::CONNECT_REQUEST => {
            let b = take(cur, ConnectHeaderData::SIZE)?;
            Decoded::Session(SessionHeader::ConnectRequest(ConnectHeaderData::parse(b)))
        }
        sf::CONNECT_RESPONSE => {
            Decoded::Session(SessionHeader::ConnectResponse(u64le(take(cur, 8)?)))
        }
        sf::AUTH_ERROR => Decoded::Session(SessionHeader::AuthError(net_error(take(cur, 8)?))),
        sf::DISCONNECT => Decoded::Session(SessionHeader::Disconnect(net_error(take(cur, 8)?))),
        sf::ICMD_COMMAND => {
            Decoded::Session(SessionHeader::ICmd(take(cur, 8)?.try_into().expect("len")))
        }
        // Transport optional headers: validate size; surface the NAK ids (the send
        // channel must answer them) and the EmptyAck ids (the receiver stops asking),
        // skip the rest (frame.rs owns their content).
        flags::REQUEST_RETRANSMIT => {
            let count = u32le(take(cur, 4)?) as usize;
            let need = count.checked_mul(4).ok_or(SessionError::Truncated {
                need: usize::MAX,
                have: cur.len(),
            })?;
            let raw = take(cur, need)?;
            Decoded::RequestRetransmit(raw.chunks_exact(4).map(u32le).collect())
        }
        flags::REJECT_RETRANSMIT => {
            let count = u32le(take(cur, 4)?) as usize;
            let need = count.checked_mul(4).ok_or(SessionError::Truncated {
                need: usize::MAX,
                have: cur.len(),
            })?;
            let raw = take(cur, need)?;
            Decoded::RejectRetransmit(raw.chunks_exact(4).map(u32le).collect())
        }
        flags::ACK_SEQUENCE => Decoded::AckSequence(u32le(take(cur, 4)?)),
        // `CTimeSyncHeader::CreateFromStream` (`render/sky.md` §3.8, `transport.md`
        // §3.5): 8 bytes, the low dword first — one little-endian IEEE-754 double of
        // seconds, no scaling, no sub-header.
        flags::TIME_SYNC => {
            Decoded::TimeSync(f64::from_le_bytes(take(cur, 8)?.try_into().expect("len")))
        }
        flags::ECHO_REQUEST => {
            take(cur, 4)?;
            Decoded::Skipped
        }
        flags::ECHO_RESPONSE => {
            take(cur, 8)?;
            Decoded::Skipped
        }
        flags::FLOW => {
            take(cur, 6)?;
            Decoded::Skipped
        }
        // LoginRequest (0x10000) is C→S only and variable-length; it should never
        // arrive inbound, and its size cannot be known without parsing the blob.
        _ => return Err(SessionError::UnsizableOptional { mask }),
    })
}

/// `BlobFrag::CreateForRecv` (`fragments.md` §3.2): at least 17 bytes present,
/// `0x10 < blobFragSize ≤ 0x1D0`, and the fragment inside what is left; then the
/// cursor advances by `blobFragSize`. `None` ends the tiling — nothing is consumed.
fn split_fragment(cur: &mut &[u8]) -> Option<Fragment> {
    if cur.len() < FRAG_HEADER_SIZE + 1 {
        return None;
    }
    let raw = &cur[..FRAG_HEADER_SIZE];
    let header = BlobFragHeader {
        blob_id: u64::from_le_bytes(raw[0..8].try_into().expect("len")),
        num_frags: u16::from_le_bytes([raw[8], raw[9]]),
        blob_frag_size: u16::from_le_bytes([raw[10], raw[11]]),
        blob_num: u16::from_le_bytes([raw[12], raw[13]]),
        queue_id: u16::from_le_bytes([raw[14], raw[15]]),
    };
    let size = header.blob_frag_size as usize;
    if size <= FRAG_HEADER_SIZE || size > MAX_BLOB_FRAG_SIZE || size > cur.len() {
        return None;
    }
    let data = cur[FRAG_HEADER_SIZE..size].to_vec();
    *cur = &cur[size..];
    Some(Fragment { header, data })
}

/// `blobFragSize`'s upper bound, `0x1D0` = 16 + 448 (§3.2).
const MAX_BLOB_FRAG_SIZE: usize = 0x1D0;

// --- Outbound handshake builders (§3.5/3.6) ------------------------------------
//
// All handshake packets are unsequenced (seqID 0) and unencrypted (no flag 0x02),
// so the checksum is the plain `header_checksum + Σ per-segment calc_checksum32`
// (§3.6, §4). Each returns a complete sealed datagram ready for the socket.

/// Seal a one-optional-header handshake datagram: build the 20-byte header (checksum
/// slot filled last via the `0xBADD70DD`-magic self-checksum), then the single
/// optional-header payload, whose `calc_checksum32` is added to the header checksum.
fn seal_single(flag: u32, rec_id: u16, iteration: u16, payload: &[u8]) -> Vec<u8> {
    let mut header = ProtoHeader {
        seq_id: 0,
        flags: flag,
        checksum: 0,
        rec_id,
        interval: 0,
        datalen: payload.len() as u16,
        iteration,
    };
    header.checksum = header_checksum(&header.encode()).wrapping_add(calc_checksum32(payload));
    let mut out = Vec::with_capacity(PROTO_HEADER_SIZE + payload.len());
    out.extend_from_slice(&header.encode());
    out.extend_from_slice(payload);
    out
}

/// `CLogonHeader` = `String16L(version)` + `u32 blobLen` + the `NetAuthenticator`
/// blob (§3.9). `String16L` is the AC PString primitive: `u16 len`, the bytes, then
/// pad up to a 4-byte boundary (verified byte-exact against the captured retail
/// LoginRequest — `04 00 "1802" 00 00`, blobLen at offset 8).
///
/// The `auth_blob` is supplied by the caller: §3.9 leaves the AccountPassword blob's
/// byte layout unspecified (§5), so this crate cannot build it. See `acre::auth`.
pub fn build_login_request(
    version: &str,
    auth_blob: &[u8],
    rec_id: u16,
    iteration: u16,
) -> Vec<u8> {
    let mut logon = Vec::new();
    // String16L(version): u16 len + bytes + align to 4.
    logon.extend_from_slice(&(version.len() as u16).to_le_bytes());
    logon.extend_from_slice(version.as_bytes());
    while logon.len() % 4 != 0 {
        logon.push(0);
    }
    logon.extend_from_slice(&(auth_blob.len() as u32).to_le_bytes());
    logon.extend_from_slice(auth_blob);
    seal_single(session_flags::LOGIN_REQUEST, rec_id, iteration, &logon)
}

/// ConnectResponse (§3.5): the 8-byte cookie echo, `recID_ = NetID`. Sent to the
/// server's **port + 1** by the caller (`SendConnectAck`, §3.1).
pub fn build_connect_response(cookie: u64, net_id: u16, iteration: u16) -> Vec<u8> {
    seal_single(
        session_flags::CONNECT_RESPONSE,
        net_id,
        iteration,
        &cookie.to_le_bytes(),
    )
}

/// WorldLoginRequest (§3.6): the referral cookie, `recID_ = 0`, `iteration_ = 0`
/// (a fresh pre-connection packet to the world server).
pub fn build_world_login_request(referral_cookie: u64) -> Vec<u8> {
    seal_single(
        session_flags::WORLD_LOGIN_REQUEST,
        0,
        0,
        &referral_cookie.to_le_bytes(),
    )
}

/// LogOff (§3.8): a zero-length `0x8000` optional header, unsequenced, sent to every
/// open connection.
pub fn build_logoff(rec_id: u16, iteration: u16) -> Vec<u8> {
    seal_single(session_flags::LOG_OFF, rec_id, iteration, &[])
}

/// ICmdCommand (`session.md` §3.2's periodic-sends table, A·R393): `{u32 1, u32 0}` in its
/// own unsequenced packet — `seqID_` 0, `recID_` 0, `iteration_` 0, `interval_` 0 — sent by
/// the caller to the connection's **port + 1** every 110 s.
pub fn build_icmd_command() -> Vec<u8> {
    let mut payload = [0u8; 8];
    payload[..4].copy_from_slice(&1u32.to_le_bytes());
    seal_single(session_flags::ICMD_COMMAND, 0, 0, &payload)
}

#[cfg(test)]
mod tests {
    use super::*;

    // The clean-login handshake values (session.md §6 / capture pkt_2017-1-29).
    const LOGIN_COOKIE: u64 = 0x7298_090b_588d_b8ae;
    const LOGIN_NET_ID: u32 = 24;
    const LOGIN_OSEED: u32 = 0x9c75_2973;
    const LOGIN_ISEED: u32 = 0x419c_e0ec;
    const REFERRAL_COOKIE: u64 = 0xd0df_940b_588d_b8b4;

    /// The captured ConnectRequest payload (§3.4 hand-walk, pkt_2017-1-29#1).
    const CONNECT_REQUEST_BODY: [u8; 0x20] = [
        0x67, 0x57, 0x92, 0x77, 0x0e, 0x05, 0xc4, 0x41, // ServerTime
        0xae, 0xb8, 0x8d, 0x58, 0x0b, 0x09, 0x98, 0x72, // cookie
        0x18, 0x00, 0x00, 0x00, // NetID = 24
        0x73, 0x29, 0x75, 0x9c, // OutgoingSeed
        0xec, 0xe0, 0x9c, 0x41, // IncomingSeed
        0x00, 0x00, 0x00, 0x00, // pad
    ];

    #[test]
    fn connect_request_parses_the_cookie_netid_and_seeds() {
        let d = ConnectHeaderData::parse(&CONNECT_REQUEST_BODY);
        assert_eq!(d.cookie, LOGIN_COOKIE);
        assert_eq!(d.net_id, LOGIN_NET_ID);
        assert_eq!(d.outgoing_seed, LOGIN_OSEED);
        assert_eq!(d.incoming_seed, LOGIN_ISEED);
    }

    /// The captured Referral payload (§6, pkt_2017-1-29#16): world server 9004, slot 13.
    const REFERRAL_BODY: [u8; 0x20] = [
        0xb4, 0xb8, 0x8d, 0x58, 0x0b, 0x94, 0xdf, 0xd0, // cookie
        0x02, 0x00, 0x23, 0x2c, 0xc6, 0xfc, 0xa0,
        0x4d, // sockaddr: AF_INET :9004 198.252.160.77
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, // sockaddr zero
        0x0d, 0x00, // idServer = 13
        0xb4, 0x07, 0x40, 0x0d, 0xcf, 0x28, // padding + tail (uninitialized)
    ];

    #[test]
    fn referral_parses_cookie_addr_and_target_slot() {
        let r = ReferralStruct::parse(&REFERRAL_BODY);
        assert_eq!(r.cookie, REFERRAL_COOKIE);
        assert_eq!(r.addr.port, 9004);
        assert_eq!(r.addr.addr, [198, 252, 160, 77]);
        assert_eq!(r.id_server, 13);
    }

    #[test]
    fn connect_response_reproduces_the_captured_bytes() {
        // pkt_2017-1-29#2: seq0 flags 0x80000 rec24 it31 dl8, checksum 0x864632b6,
        // payload = the login cookie echoed.
        let dg = build_connect_response(LOGIN_COOKIE, LOGIN_NET_ID as u16, 31);
        let h = ProtoHeader::parse(&dg).unwrap();
        assert_eq!(h.flags, session_flags::CONNECT_RESPONSE);
        assert_eq!(h.rec_id, 24);
        assert_eq!(h.iteration, 31);
        assert_eq!(h.datalen, 8);
        assert_eq!(h.checksum, 0x8646_32b6);
        assert_eq!(&dg[PROTO_HEADER_SIZE..], &LOGIN_COOKIE.to_le_bytes());
    }

    #[test]
    fn world_login_request_reproduces_the_captured_bytes() {
        // pkt_2017-1-29#17: seq0 flags 0x20000 rec0 it0 dl8, checksum 0xe468bda4.
        let dg = build_world_login_request(REFERRAL_COOKIE);
        let h = ProtoHeader::parse(&dg).unwrap();
        assert_eq!(h.flags, session_flags::WORLD_LOGIN_REQUEST);
        assert_eq!(h.rec_id, 0);
        assert_eq!(h.iteration, 0);
        assert_eq!(h.checksum, 0xe468_bda4);
        assert_eq!(&dg[PROTO_HEADER_SIZE..], &REFERRAL_COOKIE.to_le_bytes());
    }

    #[test]
    fn login_request_clogon_header_framing_matches_capture() {
        // The captured LoginRequest CLogonHeader prefix is `04 00 "1802" 00 00`
        // (String16L, pad-to-4) then u32 blobLen. We can reproduce that framing even
        // though the auth blob content (retail GLS / AccountPassword) is unspecified.
        let blob = vec![0xAA; 278];
        let dg = build_login_request("1802", &blob, 0, 0);
        let body = &dg[PROTO_HEADER_SIZE..];
        assert_eq!(
            &body[0..8],
            &[0x04, 0x00, b'1', b'8', b'0', b'2', 0x00, 0x00]
        );
        assert_eq!(u32::from_le_bytes(body[8..12].try_into().unwrap()), 278);
        assert_eq!(&body[12..], &blob[..]);
        let h = ProtoHeader::parse(&dg).unwrap();
        assert_eq!(h.flags, session_flags::LOGIN_REQUEST);
        assert_eq!(h.seq_id, 0);
    }

    #[test]
    fn session_packet_parses_a_connect_request_datagram() {
        // Build a synthetic ConnectRequest datagram and round-trip it through parse.
        let dg = seal_single(
            session_flags::CONNECT_REQUEST,
            11,
            31,
            &CONNECT_REQUEST_BODY,
        );
        let p = SessionPacket::parse(&dg).unwrap();
        assert_eq!(p.session.len(), 1);
        match &p.session[0] {
            SessionHeader::ConnectRequest(d) => assert_eq!(d.cookie, LOGIN_COOKIE),
            other => panic!("got {other:?}"),
        }
        assert!(p.fragments.is_empty());
    }

    #[test]
    fn session_packet_skips_transport_headers_and_finds_fragments() {
        // A packet with Flow (0x8000000) + a blob fragment: the session parser must
        // skip the Flow header and surface the fragment.
        let frag = Fragment {
            header: BlobFragHeader {
                blob_id: 0x1234,
                num_frags: 1,
                blob_frag_size: 16 + 4,
                blob_num: 0,
                queue_id: 9,
            },
            data: vec![0xF8, 0x58, 0xF6, 0x00],
        };
        let mut payload = Vec::new();
        payload.extend_from_slice(&123u32.to_le_bytes()); // Flow cbDataRecvd
        payload.extend_from_slice(&2u16.to_le_bytes()); // Flow interval
        payload.extend_from_slice(&frag.header.encode());
        payload.extend_from_slice(&frag.data);
        let header = ProtoHeader {
            seq_id: 5,
            flags: flags::FLOW | flags::BLOB_FRAGMENTS | flags::ENCRYPTED_CHECKSUM,
            checksum: 0,
            rec_id: 11,
            interval: 0,
            datalen: payload.len() as u16,
            iteration: 31,
        };
        let mut dg = header.encode().to_vec();
        dg.extend_from_slice(&payload);
        let p = SessionPacket::parse(&dg).unwrap();
        assert!(p.session.is_empty());
        assert_eq!(p.fragments.len(), 1);
        assert_eq!(p.fragments[0].header.queue_id, 9);
    }

    #[test]
    fn logoff_is_zero_length() {
        let dg = build_logoff(11, 31);
        let h = ProtoHeader::parse(&dg).unwrap();
        assert_eq!(h.flags, session_flags::LOG_OFF);
        assert_eq!(h.datalen, 0);
        let p = SessionPacket::parse(&dg).unwrap();
        assert_eq!(p.session, vec![SessionHeader::LogOff]);
    }
}

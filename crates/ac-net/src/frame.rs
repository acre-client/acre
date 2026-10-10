//! Transport datagram framing — `specs/net/transport.md` §3.1–§3.5.
//!
//! One AC transport packet per UDP datagram: the 20-byte little-endian `ProtoHeader`,
//! then each announced optional header in ascending flag-bit order, then blob
//! fragments (a 16-byte `BlobFragHeader_t` + data each) tiling the payload to exact
//! `datalen_`. Fragment *contents* and reassembly are 2.4; the handshake optional
//! headers (2.3) have unknown wire sizes, so a packet announcing one is unframable —
//! [`Packet::parse`] reports it as [`FrameError::UnknownOptionalHeader`] rather than
//! guessing where the fragments start (§3.3).

use crate::checksum::{calc_checksum32, header_checksum};

/// `sizeof(ProtoHeader)` (§3.2).
pub const PROTO_HEADER_SIZE: usize = 20;
/// `sizeof(BlobFragHeader_t)` (§3.2 / 2.4).
pub const FRAG_HEADER_SIZE: usize = 16;
/// Largest datagram the client ever reads — `recvfrom` caps at 0xFFE0 bytes (§3.1).
pub const MAX_DATAGRAM: usize = 0xFFE0;

/// The `header_` flags word (§3.3). Low byte = packet control; bits 0x100+ each
/// announce one optional header.
pub mod flags {
    /// Resend of a previously-sent sequenced packet; always with [`ENCRYPTED_CHECKSUM`].
    pub const RETRANSMISSION: u32 = 0x0000_0001;
    /// The checksum's fragment-sum is XOR-encrypted (`crypto.md`); sequenced packets only.
    pub const ENCRYPTED_CHECKSUM: u32 = 0x0000_0002;
    /// Blob fragments follow the optional headers; set iff the packet carries ≥ 1.
    pub const BLOB_FRAGMENTS: u32 = 0x0000_0004;
    /// NAK: `u32 count` + that many missing seqIDs (§3.5).
    pub const REQUEST_RETRANSMIT: u32 = 0x0000_1000;
    /// EmptyAck: same wire shape as the NAK — ids to stop asking for.
    pub const REJECT_RETRANSMIT: u32 = 0x0000_2000;
    /// Cumulative "everything through N is flushable" (§3.8).
    pub const ACK_SEQUENCE: u32 = 0x0000_4000;
    /// Time-sync timestamp, 8 bytes; payload semantics deferred (§3.5).
    pub const TIME_SYNC: u32 = 0x0100_0000;
    /// Echo request timestamp, 4 bytes; payload semantics deferred (§3.5).
    pub const ECHO_REQUEST: u32 = 0x0200_0000;
    /// Echo response, 2 × f32; payload semantics deferred (§3.5).
    pub const ECHO_RESPONSE: u32 = 0x0400_0000;
    /// `CFlowStruct{u32 cbDataRecvd, u16 interval}` flow report (§3.5).
    pub const FLOW: u32 = 0x0800_0000;
    /// `0x200000` Disconnect — sent by the client only as its own `{0, 0}` (`net/session.md`
    /// §3.8, item NW1); inbound it is the session layer's (`crate::session`).
    pub const DISCONNECT: u32 = 0x0020_0000;
    /// `0x100000` — sent by the client only as the speed-hack report (`render/sky.md` §3.8,
    /// `net/session.md` §3.4, A·R501); inbound it is the session layer's logon/auth error.
    pub const AUTH_ERROR: u32 = 0x0010_0000;
    /// ConnectRequest (2.3). Transport knows only the bit; `crypto.md` §3.2 pins the
    /// two seed fields inside its 0x20-byte payload.
    pub const CONNECT_REQUEST: u32 = 0x0004_0000;
}

/// The 20-byte fixed header (§3.2). All fields little-endian on the wire.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ProtoHeader {
    /// Per-connection sequence number; 0 for unsequenced packets (§3.7).
    pub seq_id: u32,
    /// The flags word (§3.3).
    pub flags: u32,
    /// Whole-packet checksum as it appears on the wire (§3.6).
    pub checksum: u32,
    /// Recipient / connection id — the *recipient's* slot, so the two directions of
    /// a connection carry different ids (§3.2). 0–255 only inbound; what we send is
    /// the server's `NetID` and retail goes past 255, so never gate on the range.
    /// 0 is the pre-connection channel.
    pub rec_id: u16,
    /// Sender's flow-control interval id.
    pub interval: u16,
    /// Payload length = bytes after this header.
    pub datalen: u16,
    /// Connection generation counter.
    pub iteration: u16,
}

impl ProtoHeader {
    /// Parse the fixed header off the front of a datagram. Only length is checked
    /// here; the per-field laws live in [`Packet::parse`].
    pub fn parse(datagram: &[u8]) -> Result<ProtoHeader, FrameError> {
        if datagram.len() < PROTO_HEADER_SIZE {
            return Err(FrameError::Truncated {
                need: PROTO_HEADER_SIZE,
                have: datagram.len(),
            });
        }
        let u32le = |o: usize| u32::from_le_bytes(datagram[o..o + 4].try_into().expect("len"));
        let u16le = |o: usize| u16::from_le_bytes(datagram[o..o + 2].try_into().expect("len"));
        Ok(ProtoHeader {
            seq_id: u32le(0x00),
            flags: u32le(0x04),
            checksum: u32le(0x08),
            rec_id: u16le(0x0C),
            interval: u16le(0x0E),
            datalen: u16le(0x10),
            iteration: u16le(0x12),
        })
    }

    /// The 20 wire bytes.
    pub fn encode(&self) -> [u8; PROTO_HEADER_SIZE] {
        let mut out = [0u8; PROTO_HEADER_SIZE];
        out[0x00..0x04].copy_from_slice(&self.seq_id.to_le_bytes());
        out[0x04..0x08].copy_from_slice(&self.flags.to_le_bytes());
        out[0x08..0x0C].copy_from_slice(&self.checksum.to_le_bytes());
        out[0x0C..0x0E].copy_from_slice(&self.rec_id.to_le_bytes());
        out[0x0E..0x10].copy_from_slice(&self.interval.to_le_bytes());
        out[0x10..0x12].copy_from_slice(&self.datalen.to_le_bytes());
        out[0x12..0x14].copy_from_slice(&self.iteration.to_le_bytes());
        out
    }
}

/// One transport-parsable optional header (§3.5). Variants are ordered by flag bit;
/// the handshake headers (2.3) are unrepresentable here on purpose — their sizes are
/// unknown, so a packet carrying one cannot be framed at all.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OptionalHeader {
    /// 0x1000 — missing seqIDs the receiver wants resent.
    RequestRetransmit(Vec<u32>),
    /// 0x2000 — seqIDs the sender can no longer produce; stop asking.
    RejectRetransmit(Vec<u32>),
    /// 0x4000 — cumulative flush id.
    AckSequence(u32),
    /// 0x1000000 — 8-byte timestamp, semantics deferred; kept as raw bytes.
    TimeSync([u8; 8]),
    /// 0x2000000 — 4-byte timestamp, semantics deferred; kept as raw bytes.
    EchoRequest([u8; 4]),
    /// 0x4000000 — 2 × f32, semantics deferred; kept as raw bytes.
    EchoResponse([u8; 8]),
    /// 0x8000000 — `CFlowStruct`.
    Flow { bytes_received: u32, interval: u16 },
    /// 0x200000 — the client's own Disconnect, `NetError` 8 bytes (`net/session.md` §3.8: always
    /// `ID_NetError_None` `{0, 0}`). Send-only: [`Packet::parse`] does not accept it (an inbound
    /// Disconnect is decoded by [`crate::session`]).
    Disconnect([u8; 8]),
    /// 0x100000 — the client's speed-hack report, `NetError` 8 bytes (`render/sky.md` §3.8:
    /// always `ID_ConnectionError_RunningSpeedhack` `{0x0361611B, 8}`). Send-only, like
    /// [`Self::Disconnect`]: an inbound one is decoded by [`crate::session`].
    AuthError([u8; 8]),
}

impl OptionalHeader {
    /// The flag bit (`m_dwMask`) announcing this header.
    pub fn mask(&self) -> u32 {
        match self {
            OptionalHeader::RequestRetransmit(_) => flags::REQUEST_RETRANSMIT,
            OptionalHeader::RejectRetransmit(_) => flags::REJECT_RETRANSMIT,
            OptionalHeader::AckSequence(_) => flags::ACK_SEQUENCE,
            OptionalHeader::TimeSync(_) => flags::TIME_SYNC,
            OptionalHeader::EchoRequest(_) => flags::ECHO_REQUEST,
            OptionalHeader::EchoResponse(_) => flags::ECHO_RESPONSE,
            OptionalHeader::Flow { .. } => flags::FLOW,
            OptionalHeader::Disconnect(_) => flags::DISCONNECT,
            OptionalHeader::AuthError(_) => flags::AUTH_ERROR,
        }
    }

    /// The wire bytes of this header's payload (§3.5 sizes).
    pub fn encode_into(&self, out: &mut Vec<u8>) {
        match self {
            OptionalHeader::RequestRetransmit(ids) | OptionalHeader::RejectRetransmit(ids) => {
                out.extend_from_slice(&(ids.len() as u32).to_le_bytes());
                for id in ids {
                    out.extend_from_slice(&id.to_le_bytes());
                }
            }
            OptionalHeader::AckSequence(n) => out.extend_from_slice(&n.to_le_bytes()),
            OptionalHeader::TimeSync(b) => out.extend_from_slice(b),
            OptionalHeader::EchoRequest(b) => out.extend_from_slice(b),
            OptionalHeader::EchoResponse(b) => out.extend_from_slice(b),
            OptionalHeader::Disconnect(b) | OptionalHeader::AuthError(b) => {
                out.extend_from_slice(b)
            }
            OptionalHeader::Flow {
                bytes_received,
                interval,
            } => {
                out.extend_from_slice(&bytes_received.to_le_bytes());
                out.extend_from_slice(&interval.to_le_bytes());
            }
        }
    }

    /// `CalcChecksum32` over this header's own bytes as one segment (§3.6).
    fn checksum(&self) -> u32 {
        let mut bytes = Vec::new();
        self.encode_into(&mut bytes);
        calc_checksum32(&bytes)
    }
}

/// The 16-byte `BlobFragHeader_t` (§3.2). Used here to frame and checksum only;
/// reassembly and field semantics are 2.4.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BlobFragHeader {
    pub blob_id: u64,
    pub num_frags: u16,
    /// Header + data size of this fragment; data is `blob_frag_size − 16` bytes.
    pub blob_frag_size: u16,
    pub blob_num: u16,
    pub queue_id: u16,
}

impl BlobFragHeader {
    pub fn encode(&self) -> [u8; FRAG_HEADER_SIZE] {
        let mut out = [0u8; FRAG_HEADER_SIZE];
        out[0..8].copy_from_slice(&self.blob_id.to_le_bytes());
        out[8..10].copy_from_slice(&self.num_frags.to_le_bytes());
        out[10..12].copy_from_slice(&self.blob_frag_size.to_le_bytes());
        out[12..14].copy_from_slice(&self.blob_num.to_le_bytes());
        out[14..16].copy_from_slice(&self.queue_id.to_le_bytes());
        out
    }
}

/// One blob fragment: 16-byte header + `blob_frag_size − 16` bytes of data.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fragment {
    pub header: BlobFragHeader,
    pub data: Vec<u8>,
}

/// A fully framed transport datagram.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Packet {
    pub header: ProtoHeader,
    /// In ascending flag-bit order — the parse guarantees it, the send path keeps it.
    pub optional: Vec<OptionalHeader>,
    pub fragments: Vec<Fragment>,
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum FrameError {
    #[error("truncated: need {need} bytes, have {have}")]
    Truncated { need: usize, have: usize },
    #[error("datalen {datalen} != payload length {payload}")]
    DatalenMismatch { datalen: u16, payload: usize },
    #[error("unexpected low flag bits {0:#04x} (only 0x01/0x02/0x04 occur, §3.3)")]
    UnknownControlBits(u8),
    #[error("seqID 0 with EncryptedChecksum set (rejected, §3.3)")]
    EncryptedUnsequenced,
    #[error("optional header bit {mask:#010x} has unknown wire size (2.3 handshake, §3.3)")]
    UnknownOptionalHeader { mask: u32 },
    #[error("fragment blobFragSize {0} < 17")]
    BadFragSize(u16),
    #[error("fragment numFrags 0")]
    BadFragCount,
    #[error("fragment blobNum {blob_num} >= numFrags {num_frags}")]
    BadFragIndex { blob_num: u16, num_frags: u16 },
    #[error("BlobFragments flag set but no fragment bytes follow")]
    MissingFragments,
    #[error("{count} slack bytes after the last framed element")]
    TrailingBytes { count: usize },
}

impl Packet {
    /// Frame one captured/received datagram, enforcing the §3/§6 wire laws:
    /// `datalen_` equals the real payload, only control bits 0x01/0x02/0x04, no
    /// encrypted-unsequenced packets, optional headers tiled in ascending bit order,
    /// fragments tiling the remainder exactly with valid `BlobFragHeader_t`s.
    pub fn parse(datagram: &[u8]) -> Result<Packet, FrameError> {
        let header = ProtoHeader::parse(datagram)?;
        let payload = &datagram[PROTO_HEADER_SIZE..];
        if header.datalen as usize != payload.len() {
            return Err(FrameError::DatalenMismatch {
                datalen: header.datalen,
                payload: payload.len(),
            });
        }
        let low = header.flags & 0xFF;
        if low & !0x07 != 0 {
            return Err(FrameError::UnknownControlBits(low as u8));
        }
        if header.seq_id == 0 && low & flags::ENCRYPTED_CHECKSUM != 0 {
            return Err(FrameError::EncryptedUnsequenced);
        }

        let mut cur = payload;
        let mut optional = Vec::new();
        for bit in 8..32 {
            let mask = 1u32 << bit;
            if header.flags & mask != 0 {
                optional.push(parse_optional(mask, &mut cur)?);
            }
        }

        let mut fragments = Vec::new();
        if low & flags::BLOB_FRAGMENTS != 0 {
            if cur.is_empty() {
                return Err(FrameError::MissingFragments);
            }
            while !cur.is_empty() {
                fragments.push(parse_fragment(&mut cur)?);
            }
        } else if !cur.is_empty() {
            return Err(FrameError::TrailingBytes { count: cur.len() });
        }

        Ok(Packet {
            header,
            optional,
            fragments,
        })
    }

    /// The wire bytes: header, optional headers in ascending mask order, fragments
    /// (§3.4). Encodes the header fields exactly as stored — call [`Packet::seal`]
    /// first on the send path to fill `datalen_` and `checksum_`.
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(PROTO_HEADER_SIZE + self.header.datalen as usize);
        out.extend_from_slice(&self.header.encode());
        for oh in &self.optional {
            oh.encode_into(&mut out);
        }
        for frag in &self.fragments {
            out.extend_from_slice(&frag.header.encode());
            out.extend_from_slice(&frag.data);
        }
        out
    }

    /// The payload length this packet serializes to.
    pub fn payload_len(&self) -> usize {
        let mut opt = Vec::new();
        for oh in &self.optional {
            oh.encode_into(&mut opt);
        }
        opt.len()
            + self
                .fragments
                .iter()
                .map(|f| FRAG_HEADER_SIZE + f.data.len())
                .sum::<usize>()
    }

    /// Σ `CalcChecksum32` over each optional header and each fragment's header and
    /// data, every one as its own segment (§3.6). This is the part the crypto layer
    /// XORs for sequenced packets.
    pub fn fragment_sum(&self) -> u32 {
        let mut sum = 0u32;
        for oh in &self.optional {
            sum = sum.wrapping_add(oh.checksum());
        }
        for frag in &self.fragments {
            sum = sum.wrapping_add(calc_checksum32(&frag.header.encode()));
            sum = sum.wrapping_add(calc_checksum32(&frag.data));
        }
        sum
    }

    /// The header's checksum-of-self with the `0xBADD70DD` placeholder (§3.6),
    /// over the header fields as currently stored.
    pub fn header_checksum(&self) -> u32 {
        header_checksum(&self.header.encode())
    }

    /// The whole-packet checksum of an **unsequenced** packet: header checksum plus
    /// the clear fragment-sum (§3.6).
    pub fn checksum_plain(&self) -> u32 {
        self.header_checksum().wrapping_add(self.fragment_sum())
    }

    /// The whole-packet checksum of a **sequenced** packet whose fragment-sum is
    /// encrypted with keystream word `key` (`crypto.md` §3.6).
    pub fn checksum_with_key(&self, key: u32) -> u32 {
        self.header_checksum()
            .wrapping_add(self.fragment_sum() ^ key)
    }

    /// Send path: fill `datalen_` from the real payload and `checksum_` from the
    /// content — XORed with `key` for a sequenced packet (which must already carry
    /// [`flags::ENCRYPTED_CHECKSUM`]), clear otherwise. Field order matters: the
    /// header checksums itself, so `datalen_` is set before the checksum is computed.
    pub fn seal(&mut self, key: Option<u32>) {
        self.header.datalen = self.payload_len() as u16;
        self.header.checksum = match key {
            Some(k) => self.checksum_with_key(k),
            None => self.checksum_plain(),
        };
    }

    /// Send path: append an optional header, keeping ascending mask order and the
    /// flags word in sync (`NetPacket::AddOptionalHeader` / `ApplySpecialFrags`, §3.4).
    pub fn add_optional(&mut self, oh: OptionalHeader) {
        let mask = oh.mask();
        self.header.flags |= mask;
        let at = self
            .optional
            .partition_point(|existing| existing.mask() < mask);
        self.optional.insert(at, oh);
    }

    /// Send path: append a fragment and set [`flags::BLOB_FRAGMENTS`] (§3.4).
    pub fn add_fragment(&mut self, frag: Fragment) {
        self.header.flags |= flags::BLOB_FRAGMENTS;
        self.fragments.push(frag);
    }
}

fn take<'a>(cur: &mut &'a [u8], n: usize) -> Result<&'a [u8], FrameError> {
    if cur.len() < n {
        return Err(FrameError::Truncated {
            need: n,
            have: cur.len(),
        });
    }
    let (head, rest) = cur.split_at(n);
    *cur = rest;
    Ok(head)
}

fn parse_optional(mask: u32, cur: &mut &[u8]) -> Result<OptionalHeader, FrameError> {
    match mask {
        flags::REQUEST_RETRANSMIT | flags::REJECT_RETRANSMIT => {
            let count = u32::from_le_bytes(take(cur, 4)?.try_into().expect("len")) as usize;
            let need = count.checked_mul(4).ok_or(FrameError::Truncated {
                need: usize::MAX,
                have: cur.len(),
            })?;
            let body = take(cur, need)?;
            let ids = body
                .chunks_exact(4)
                .map(|c| u32::from_le_bytes(c.try_into().expect("len")))
                .collect();
            Ok(if mask == flags::REQUEST_RETRANSMIT {
                OptionalHeader::RequestRetransmit(ids)
            } else {
                OptionalHeader::RejectRetransmit(ids)
            })
        }
        flags::ACK_SEQUENCE => Ok(OptionalHeader::AckSequence(u32::from_le_bytes(
            take(cur, 4)?.try_into().expect("len"),
        ))),
        flags::TIME_SYNC => Ok(OptionalHeader::TimeSync(
            take(cur, 8)?.try_into().expect("len"),
        )),
        flags::ECHO_REQUEST => Ok(OptionalHeader::EchoRequest(
            take(cur, 4)?.try_into().expect("len"),
        )),
        flags::ECHO_RESPONSE => Ok(OptionalHeader::EchoResponse(
            take(cur, 8)?.try_into().expect("len"),
        )),
        flags::FLOW => {
            let body = take(cur, 6)?;
            Ok(OptionalHeader::Flow {
                bytes_received: u32::from_le_bytes(body[0..4].try_into().expect("len")),
                interval: u16::from_le_bytes(body[4..6].try_into().expect("len")),
            })
        }
        _ => Err(FrameError::UnknownOptionalHeader { mask }),
    }
}

fn parse_fragment(cur: &mut &[u8]) -> Result<Fragment, FrameError> {
    let raw = take(cur, FRAG_HEADER_SIZE)?;
    let header = BlobFragHeader {
        blob_id: u64::from_le_bytes(raw[0..8].try_into().expect("len")),
        num_frags: u16::from_le_bytes(raw[8..10].try_into().expect("len")),
        blob_frag_size: u16::from_le_bytes(raw[10..12].try_into().expect("len")),
        blob_num: u16::from_le_bytes(raw[12..14].try_into().expect("len")),
        queue_id: u16::from_le_bytes(raw[14..16].try_into().expect("len")),
    };
    // §6 recipe validity: blobFragSize ≥ 17, numFrags ≥ 1, blobNum < numFrags.
    if (header.blob_frag_size as usize) < FRAG_HEADER_SIZE + 1 {
        return Err(FrameError::BadFragSize(header.blob_frag_size));
    }
    if header.num_frags == 0 {
        return Err(FrameError::BadFragCount);
    }
    if header.blob_num >= header.num_frags {
        return Err(FrameError::BadFragIndex {
            blob_num: header.blob_num,
            num_frags: header.num_frags,
        });
    }
    let data = take(cur, header.blob_frag_size as usize - FRAG_HEADER_SIZE)?;
    Ok(Fragment {
        header,
        data: data.to_vec(),
    })
}

//! The AC wire primitives — inbound §3.3 / outbound §3.3.
//!
//! A `Reader`/`Writer` cursor over one complete message buffer. **Alignment is
//! relative to the buffer base**, which must be a 4-aligned wire position — it is
//! by construction for every whole message this crate handles (the opcode sits at
//! blob offset 0; a GameAction payload starts at blob offset 12). Handing a reader
//! a slice that starts mid-message at a non-4-aligned blob offset would misplace
//! every string pad.
//!
//! There is no length field anywhere in a message: the blob length is the parse
//! bound, and a typed decode must consume its message **exactly** —
//! `Reader::finish` turns leftover bytes into an error, which is the strongest
//! layout check the specs offer.

use std::fmt;
use thiserror::Error;

#[derive(Debug, Error, PartialEq, Eq)]
pub enum CodecError {
    #[error("truncated at offset {at}: need {need} more bytes, have {have}")]
    Truncated { at: usize, need: usize, have: usize },
    #[error("{n} trailing bytes after a complete parse")]
    TrailingBytes { n: usize },
    #[error("leading u32 {got:#06x}, expected {want:#06x}")]
    WrongMagic { want: u32, got: u32 },
    #[error("RawMotionState header {header:#010x} carries undefined bits above bit 15")]
    UndefinedHeaderBits { header: u32 },
    #[error("RawMotionState command list of {n} exceeds the 5-bit maximum of 31")]
    TooManyCommands { n: usize },
    #[error("CMostlyConsecutiveIntSet stream produced {produced} values, count says {count}")]
    IterSetOverrun { count: u32, produced: u32 },
    #[error("ObjDesc version {got:#04x}, the parse requires 0x11")]
    BadObjDescVersion { got: u8 },
    #[error("q10 blob opcode {opcode:#010x} is not in the ACSmartBox dispatch switch")]
    UnknownObjectOpcode { opcode: u32 },
    #[error("movement payload type {got} is not one of 0/6/7/8/9")]
    BadMovementType { got: u8 },
    #[error("{what} is unspecified (DERIVED-only) -- refusing to guess its layout")]
    Unsupported { what: &'static str },
}

/// An AC wire string: raw bytes, length-prefixed on the wire, **not**
/// NUL-terminated there (the client appends its own terminator after decode).
///
/// **One byte per character, Windows-ANSI** (item TX1): `net/session.md`'s
/// `String16L` is "raw single-byte chars (ASCII/Latin-1)"; `types/appraisal.md` §4
/// item 5 and `net/messages-outbound.md` §3.3 find the same `PStringBase<char>`
/// carrying bytes ≥ 0x7F that read as CP-1252 punctuation (`0x92` ’, `0x85` …) and
/// accented Latin-1, and name CP-1252 (the spec's own DERIVED). So every string in
/// and out goes through [`cp1252_decode`] / [`cp1252_encode`], never UTF-8.
#[derive(Clone, PartialEq, Eq, Default)]
pub struct PString(pub Vec<u8>);

impl PString {
    /// The text as the wire carries it — CP-1252, a character outside it sent as
    /// `?` ([`cp1252_encode`]).
    pub fn new(s: &str) -> PString {
        PString(cp1252_encode(s))
    }
    /// The text — every byte is a character ([`cp1252_decode`]); borrowed when the
    /// string is pure ASCII.
    pub fn text(&self) -> std::borrow::Cow<'_, str> {
        cp1252_decode(&self.0)
    }
}

impl fmt::Debug for PString {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:?}", self.text())
    }
}

/// The one CP-1252 codec, shared with the DAT readers (item TX2): `ac_types::cp1252`.
pub use ac_types::cp1252::{decode as cp1252_decode, encode as cp1252_encode};

/// A bounds-checked little-endian cursor over one complete message.
pub struct Reader<'a> {
    buf: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    pub fn new(buf: &'a [u8]) -> Reader<'a> {
        Reader { buf, pos: 0 }
    }
    pub fn pos(&self) -> usize {
        self.pos
    }
    pub fn remaining(&self) -> usize {
        self.buf.len() - self.pos
    }

    fn take(&mut self, n: usize) -> Result<&'a [u8], CodecError> {
        if self.remaining() < n {
            return Err(CodecError::Truncated {
                at: self.pos,
                need: n,
                have: self.remaining(),
            });
        }
        let s = &self.buf[self.pos..self.pos + n];
        self.pos += n;
        Ok(s)
    }

    pub fn u8(&mut self) -> Result<u8, CodecError> {
        Ok(self.take(1)?[0])
    }
    pub fn u16(&mut self) -> Result<u16, CodecError> {
        Ok(u16::from_le_bytes(self.take(2)?.try_into().expect("len 2")))
    }
    pub fn u32(&mut self) -> Result<u32, CodecError> {
        Ok(u32::from_le_bytes(self.take(4)?.try_into().expect("len 4")))
    }
    pub fn f32(&mut self) -> Result<f32, CodecError> {
        Ok(f32::from_le_bytes(self.take(4)?.try_into().expect("len 4")))
    }
    pub fn i32(&mut self) -> Result<i32, CodecError> {
        Ok(i32::from_le_bytes(self.take(4)?.try_into().expect("len 4")))
    }
    pub fn u64(&mut self) -> Result<u64, CodecError> {
        Ok(u64::from_le_bytes(self.take(8)?.try_into().expect("len 8")))
    }
    pub fn i64(&mut self) -> Result<i64, CodecError> {
        Ok(i64::from_le_bytes(self.take(8)?.try_into().expect("len 8")))
    }
    pub fn f64(&mut self) -> Result<f64, CodecError> {
        Ok(f64::from_le_bytes(self.take(8)?.try_into().expect("len 8")))
    }
    /// Skip `n` bytes, bounds-checked (a payload the spec says the client reads
    /// and discards).
    pub fn skip(&mut self, n: usize) -> Result<(), CodecError> {
        self.take(n)?;
        Ok(())
    }
    /// Borrow `n` bytes without copying.
    pub fn bytes(&mut self, n: usize) -> Result<&'a [u8], CodecError> {
        self.take(n)
    }

    /// `PackObj::ALIGN_PTR`: round the cursor up to the next multiple of 4
    /// (relative to the buffer base). Pad content is not inspected — outbound
    /// byte-exactness is proven by re-encode comparison, not here.
    pub fn align4(&mut self) -> Result<(), CodecError> {
        let pad = (4 - self.pos % 4) % 4;
        self.take(pad)?;
        Ok(())
    }

    /// `PStringBase<char>::UnPack`: `u16 len` (`0xFFFF` escapes to a `u32 len`),
    /// `len` bytes of text, then self-align to 4.
    pub fn pstring(&mut self) -> Result<PString, CodecError> {
        let short = self.u16()?;
        let len = if short == 0xFFFF {
            self.u32()? as usize
        } else {
            short as usize
        };
        let bytes = self.take(len)?.to_vec();
        self.align4()?;
        Ok(PString(bytes))
    }

    /// Consume and return everything left (opaque payloads).
    pub fn rest(&mut self) -> &'a [u8] {
        let s = &self.buf[self.pos..];
        self.pos = self.buf.len();
        s
    }

    /// The exact-consumption gate: an error unless the whole buffer was consumed.
    pub fn finish(self) -> Result<(), CodecError> {
        match self.remaining() {
            0 => Ok(()),
            n => Err(CodecError::TrailingBytes { n }),
        }
    }
}

/// The encode mirror. Same base-relative alignment rule; pads are written as
/// zeros (`ALIGN_PTR` writes zero pad — outbound §3.3).
#[derive(Default)]
pub struct Writer {
    buf: Vec<u8>,
}

impl Writer {
    pub fn new() -> Writer {
        Writer::default()
    }
    pub fn u8(&mut self, v: u8) {
        self.buf.push(v);
    }
    pub fn u16(&mut self, v: u16) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }
    pub fn u32(&mut self, v: u32) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }
    pub fn f32(&mut self, v: f32) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }
    pub fn i32(&mut self, v: i32) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }
    pub fn u64(&mut self, v: u64) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }
    pub fn i64(&mut self, v: i64) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }
    pub fn f64(&mut self, v: f64) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }
    pub fn bytes(&mut self, v: &[u8]) {
        self.buf.extend_from_slice(v);
    }
    pub fn align4(&mut self) {
        while self.buf.len() % 4 != 0 {
            self.buf.push(0);
        }
    }
    /// `PStringBase<char>::Pack`: `u16 len` (`len ≥ 0xFFFF` writes the `0xFFFF`
    /// escape then a `u32 len`), the bytes without a terminator, self-align to 4.
    pub fn pstring(&mut self, s: &PString) {
        let len = s.0.len();
        if len >= 0xFFFF {
            self.u16(0xFFFF);
            self.u32(len as u32);
        } else {
            self.u16(len as u16);
        }
        self.bytes(&s.0);
        self.align4();
    }
    pub fn into_inner(self) -> Vec<u8> {
        self.buf
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pstring_roundtrip_with_padding() {
        // len 7 -> 2 (len) + 7 (text) = 9, padded to 12; len 2 -> 4, no pad.
        for text in ["Validus", "ab", "", "abcd"] {
            let mut w = Writer::new();
            w.pstring(&PString::new(text));
            let buf = w.into_inner();
            assert_eq!(buf.len() % 4, 0, "{text:?} not self-aligned");
            let mut r = Reader::new(&buf);
            assert_eq!(r.pstring().unwrap().text(), text);
            r.finish().unwrap();
        }
    }

    #[test]
    fn pstring_extended_length_escape() {
        // 0xFFFF bytes and above use the u16 0xFFFF -> u32 escape.
        let long = PString(vec![b'x'; 0xFFFF]);
        let mut w = Writer::new();
        w.pstring(&long);
        let buf = w.into_inner();
        assert_eq!(&buf[0..2], &[0xFF, 0xFF]);
        assert_eq!(u32::from_le_bytes(buf[2..6].try_into().unwrap()), 0xFFFF);
        let mut r = Reader::new(&buf);
        assert_eq!(r.pstring().unwrap(), long);
        r.finish().unwrap();
    }

    #[test]
    fn pstring_truncations_error() {
        // In the length prefix, in the text, and in the pad.
        for buf in [
            &[0x07u8][..],                 // half a u16 len
            &[0x07, 0x00, b'V', b'a'][..], // text cut short
            &[0x01, 0x00, b'V'][..],       // missing 2 pad bytes
            &[0xFF, 0xFF, 0x01, 0x00][..], // escape without its u32
        ] {
            let mut r = Reader::new(buf);
            assert!(
                matches!(r.pstring(), Err(CodecError::Truncated { .. })),
                "{buf:02x?}"
            );
        }
    }

    #[test]
    fn finish_reports_trailing_bytes() {
        let buf = [0u8; 6];
        let mut r = Reader::new(&buf);
        r.u32().unwrap();
        assert_eq!(r.finish(), Err(CodecError::TrailingBytes { n: 2 }));
    }

    #[test]
    fn align_is_base_relative() {
        let buf = [0u8; 8];
        let mut r = Reader::new(&buf);
        r.u8().unwrap();
        r.align4().unwrap();
        assert_eq!(r.pos(), 4);
        r.align4().unwrap(); // already aligned: a no-op, as ALIGN_PTR is
        assert_eq!(r.pos(), 4);
    }
}

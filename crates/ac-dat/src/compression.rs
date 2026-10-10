//! **Item COMP1** — the record decode step between the container read and record parsing
//! (`specs/dat/compression.md`).
//!
//! `BTEntry.comp_` (bit 0 of the entry's first word, §3.3) is the only compression signal.
//! A flagged record's stored bytes are a `u32` uncompressed size `U` followed by one
//! zlib-wrapped DEFLATE stream (RFC 1950 — retail's `compress2` level 9 / `uncompress`,
//! §3.2); `DiskController::Decompress` inflates it into a `U`-byte buffer and the result IS
//! the record. No shipped DAT carries a flagged entry (§1), so on every retail record the
//! decode is the identity; this path exists for a patched or non-retail DAT and for the DDD
//! save's flags 4 (`dat/README.md` §3.9 step 3).
//!
//! **Item COMP2** — the write side, `DiskController::AttemptToCompress` ([`attempt_to_compress`],
//! `SaveDataEx` mode 2). No § names a caller that stores compressed; it is built so one finds it
//! ready.
//!
//! The codec is `miniz_oxide` (pure Rust, the workspace's existing deflate — ADR 0005 D6).
//! Any RFC 1950-conformant inflate decodes the format (§5); the wrapper's adler32 is checked.

use crate::container::DatError;

/// §3.2 step 1: a flagged record shorter than 0x10 bytes is rejected (`Decompress` and the
/// `SaveDataEx` validity check both refuse it).
pub const MIN_COMPRESSED_SIZE: usize = 0x10;

/// §3.2 writer side: `AttemptToCompress` calls `compress2` at zlib level 9.
pub const COMPRESS_LEVEL: u8 = 9;

/// `DiskController::AttemptToCompress` (§2, §3.2 writer-side invariants): the record → its
/// compressed stored bytes, or `None` when the record is to be stored raw.
///
/// - compression is attempted only on a record larger than 0x10 bytes;
/// - the stream is zlib level 9 with an output budget of `rawSize − 4`, so the 4-byte header
///   plus the stream never exceed the record; a stream that does not fit → `None`;
/// - success → `u32` `U` = the record's size, then the one zlib stream (the §3.2 table).
///
/// The caller (`SaveDataEx` mode 2) sets `comp_` on `Some` and stores the original on `None`.
pub fn attempt_to_compress(raw: &[u8]) -> Option<Vec<u8>> {
    if raw.len() <= MIN_COMPRESSED_SIZE {
        return None;
    }
    // DERIVED — the stream is `miniz_oxide`'s level-9 zlib stream, not zlib 1.2.2's `compress2`;
    // §3.2 states neither identity nor its absence. A valid RFC 1950 stream is all retail's
    // `uncompress` reads (§3.2 step 3); a stream a few bytes longer or shorter than zlib's can
    // flip the fit test at the `rawSize − 4` margin.
    let stream = miniz_oxide::deflate::compress_to_vec_zlib(raw, COMPRESS_LEVEL);
    if stream.len() > raw.len() - 4 {
        return None;
    }
    let mut stored = Vec::with_capacity(4 + stream.len());
    stored.extend_from_slice(&(raw.len() as u32).to_le_bytes());
    stored.extend_from_slice(&stream);
    Some(stored)
}

/// `DiskController::Decompress` (§3.2): the stored bytes of a `comp_ == 1` record → the
/// record. Every failure is a load failure (§3.2 step 3, §4):
///
/// - stored size < 0x10 (step 1);
/// - `U` < stored size (§4 — a compressed record is never larger than its record; the
///   `SaveDataEx` validity rule, client behaviour);
/// - any inflate error, including output past `U` (`Z_BUF_ERROR`) and an adler32 mismatch
///   (step 3);
/// - an inflated length other than exactly `U` (step 4 — this spec's stricter reader
///   contract; retail does not compare).
///
/// §4's hostile-`U` note: the output buffer grows with what the stream actually inflates
/// and stops at `U`, so `U` alone never drives an allocation (no bound constant is chosen).
pub fn decompress(stored: &[u8]) -> Result<Vec<u8>, DatError> {
    if stored.len() < MIN_COMPRESSED_SIZE {
        return Err(DatError::BadCompressed {
            what: "stored size below 0x10",
            size: stored.len() as u32,
        });
    }
    let u = u32::from_le_bytes(stored[0..4].try_into().expect("4 bytes"));
    if (u as usize) < stored.len() {
        return Err(DatError::BadCompressed {
            what: "uncompressed size U below the stored size",
            size: stored.len() as u32,
        });
    }
    let out = miniz_oxide::inflate::decompress_to_vec_zlib_with_limit(&stored[4..], u as usize)
        .map_err(|_| DatError::BadCompressed {
            what: "zlib inflate failed",
            size: stored.len() as u32,
        })?;
    if out.len() != u as usize {
        return Err(DatError::BadCompressed {
            what: "inflated length is not U",
            size: stored.len() as u32,
        });
    }
    Ok(out)
}

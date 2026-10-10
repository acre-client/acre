//! The login credential blob — the AccountPassword `NetAuthenticator` that fills a
//! LoginRequest's `CLogonHeader`.
//!
//! Implemented **from `specs/net/session.md` §3.9** (the byte-level AccountPassword
//! table + worked example), clean-room: no RE tool, no binary, no other emulator's
//! source. §3.9 was completed by RE item 2.7 after C2.4a first hit the gap; before that
//! it gave only the field order and this function was a documented stub.
//!
//! The blob (`m_dwAuthFlags = 0`, the plain account+password form ACE accepts, §6C):
//!
//! ```text
//! u32  m_dwAuthType                = 2  (AccountPassword)
//! u32  m_dwAuthFlags               = 0
//! u32  m_dwConnectionSequenceNumber= 0
//! String16L m_Account             = account name
//! String16L (accountToLogonAs)    = ""   (always on the wire — §3.9 note A)
//! String32L m_CryptoData          = password
//! (no m_ExtraData                  — §3.9 note B)
//! ```
//!
//! `String16L` is `u16 count` (or `0xFFFF`+`u32` for count ≥ 0xFFFF), then `count` raw
//! bytes, then zero pad so the whole field (length prefix included) is a multiple of 4.
//!
//! `String32L` (the `CGrowBuffer` password) is `u32 dataLen`, then a packed-word length
//! prefix, then the password bytes. The packed word (`SB_As32Bit_Compressed`, §3.9 A·R383,
//! item LF1): `n < 0x80` → one byte `n`; `n < 0x4000` → two bytes `0x80 | (n >> 8)`, `n & 0xFF`
//! (high byte first); otherwise four bytes `0xC0 | (n >> 24)`, `(n >> 16) & 0xFF`, then
//! `n & 0xFFFF` as a little-endian `u16` (item FX6: built as the § states it).

/// `NetAuthType::AccountPassword` (§3.9 footnote ²; ACE `NetAuthType` enum).
const AUTH_TYPE_ACCOUNT_PASSWORD: u32 = 2;
/// The first length the packed word cannot carry: the four-byte form's top byte keeps six
/// bits of `n >> 24` under its `0xC0` (§3.9, A·R383).
const PACKED_WORD_LIMIT: usize = 0x4000_0000;

/// Account credentials for a login attempt.
#[derive(Debug, Clone)]
pub struct Credentials {
    pub account: String,
    pub password: String,
}

/// Why an auth blob could not be produced.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum AuthError {
    #[error(
        "password / ticket length {0} >= 0x40000000: past the packed word's four-byte form \
         (session.md §3.9)"
    )]
    PasswordTooLong(usize),
}

/// Build the `NetAuthenticator` blob for the AccountPassword login form (`session.md`
/// §3.9). This is field 3 of the `CLogonHeader`; `ac_net::build_login_request` wraps it
/// with the `String16L(version)` + `u32 blobLen` framing.
pub fn account_password_blob(credentials: &Credentials) -> Result<Vec<u8>, AuthError> {
    let pw = credentials.password.as_bytes();
    if pw.len() >= PACKED_WORD_LIMIT {
        return Err(AuthError::PasswordTooLong(pw.len()));
    }
    let mut b = Vec::new();
    put_u32(&mut b, AUTH_TYPE_ACCOUNT_PASSWORD);
    put_u32(&mut b, 0); // m_dwAuthFlags = 0
    put_u32(&mut b, 0); // m_dwConnectionSequenceNumber = 0 (server reads but ignores)
    string16l(&mut b, credentials.account.as_bytes());
    string16l(&mut b, b""); // accountToLogonAs — empty but always emitted (note A)
    string32l_password(&mut b, pw);
    // no m_ExtraData (note B)
    Ok(b)
}

/// `NetAuthType::Account` — `Client::InitAuth`'s default, no credential (`session.md` §3.9 ¹).
const AUTH_TYPE_ACCOUNT: u32 = 1;
/// The GLS-ticket form (`session.md` §3.9 ², `ui/prefs.md` §2.3.7).
const AUTH_TYPE_GLS_TICKET: u32 = 0x4000_0002;

/// `gmClient::InitAuth` (`ui/prefs.md` §2.3.7): a non-empty password (`-v`) → type 2 with it,
/// verbatim; else a non-empty GLS ticket (`-glsticketdirect` / `-glsticket`) → type
/// `0x40000002` with the ticket serialized the same way; else `Client::InitAuth` → type 1 with
/// no data — `m_CryptoData` empty, the `00 00 00 00` empty-buffer form of §3.9.
pub fn login_blob(account: &str, password: &str, ticket: &str) -> Result<Vec<u8>, AuthError> {
    if !password.is_empty() {
        return account_password_blob(&Credentials {
            account: account.into(),
            password: password.into(),
        });
    }
    let mut b = Vec::new();
    if ticket.is_empty() {
        put_u32(&mut b, AUTH_TYPE_ACCOUNT);
        put_u32(&mut b, 0);
        put_u32(&mut b, 0);
        string16l(&mut b, account.as_bytes());
        string16l(&mut b, b"");
        put_u32(&mut b, 0);
        return Ok(b);
    }
    let t = ticket.as_bytes();
    if t.len() >= PACKED_WORD_LIMIT {
        return Err(AuthError::PasswordTooLong(t.len()));
    }
    put_u32(&mut b, AUTH_TYPE_GLS_TICKET);
    put_u32(&mut b, 0);
    put_u32(&mut b, 0);
    string16l(&mut b, account.as_bytes());
    string16l(&mut b, b"");
    string32l_password(&mut b, t);
    Ok(b)
}

fn put_u32(out: &mut Vec<u8>, v: u32) {
    out.extend_from_slice(&v.to_le_bytes());
}

/// `PStringBase<char>::Pack` (§3.9): `u16 count` (or `0xFFFF` + `u32 count`), the raw
/// bytes, then zero pad so the field length (prefix included) is a multiple of 4.
fn string16l(out: &mut Vec<u8>, s: &[u8]) {
    let start = out.len();
    if s.len() < 0xFFFF {
        out.extend_from_slice(&(s.len() as u16).to_le_bytes());
    } else {
        out.extend_from_slice(&0xFFFFu16.to_le_bytes());
        out.extend_from_slice(&(s.len() as u32).to_le_bytes());
    }
    out.extend_from_slice(s);
    while (out.len() - start) % 4 != 0 {
        out.push(0);
    }
}

/// `CGrowBuffer::StreamPack` for the password or the GLS ticket (§3.9, A·R383):
/// `u32 dataLen` = the packed word's length + `n`, the packed word (`n < 0x80` → `n`;
/// `n < 0x4000` → `0x80 | (n >> 8)`, `n & 0xFF`, high byte first; otherwise `0xC0 | (n >> 24)`,
/// `(n >> 16) & 0xFF`, then `n & 0xFFFF` as a little-endian `u16`), then the `n` bytes. No NUL,
/// no trailing pad (it is the last field). Caller guarantees `pw.len() < 0x4000_0000`.
/// [DERIVED — item FX6: the four-byte form's `u16` is written with no alignment pad; its
/// alignment inside a `TransientArchive` is not read.]
fn string32l_password(out: &mut Vec<u8>, pw: &[u8]) {
    let n = pw.len();
    let word: Vec<u8> = if n < 0x80 {
        vec![n as u8]
    } else if n < 0x4000 {
        vec![0x80 | (n >> 8) as u8, (n & 0xFF) as u8]
    } else {
        let lo = ((n & 0xFFFF) as u16).to_le_bytes();
        vec![
            0xC0 | (n >> 24) as u8,
            ((n >> 16) & 0xFF) as u8,
            lo[0],
            lo[1],
        ]
    };
    put_u32(out, (word.len() + n) as u32);
    out.extend_from_slice(&word);
    out.extend_from_slice(pw);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_the_spec_3_9_worked_example() {
        // §3.9: account="acre_test", password="hunter2" -> the 40-byte blob
        // 02000000 00000000 00000000 · 0900 616372655f74657374 00 · 0000 0000 ·
        // 08000000 07 68756e74657232
        let blob = account_password_blob(&Credentials {
            account: "acre_test".into(),
            password: "hunter2".into(),
        })
        .unwrap();
        let expect: &[u8] = &[
            0x02, 0x00, 0x00, 0x00, // authType 2
            0x00, 0x00, 0x00, 0x00, // authFlags 0
            0x00, 0x00, 0x00, 0x00, // connSeq 0
            0x09, 0x00, b'a', b'c', b'r', b'e', b'_', b't', b'e', b's', b't',
            0x00, // m_Account
            0x00, 0x00, 0x00, 0x00, // accountToLogonAs ""
            0x08, 0x00, 0x00, 0x00, 0x07, b'h', b'u', b'n', b't', b'e', b'r',
            b'2', // String32L
        ];
        assert_eq!(blob, expect);
        assert_eq!(blob.len(), 40);
    }

    #[test]
    fn full_login_request_matches_the_spec_3_9_52_byte_example() {
        // §3.9: the full accepted LoginRequest CLogonHeader is 52 bytes:
        // 0400 31383032 0000 · 28000000 · <40-byte blob>
        let blob = account_password_blob(&Credentials {
            account: "acre_test".into(),
            password: "hunter2".into(),
        })
        .unwrap();
        let dg = ac_net::build_login_request("1802", &blob, 0, 0);
        let clogon = &dg[ac_net::PROTO_HEADER_SIZE..];
        assert_eq!(clogon.len(), 52);
        assert_eq!(
            &clogon[0..8],
            &[0x04, 0x00, b'1', b'8', b'0', b'2', 0x00, 0x00]
        );
        assert_eq!(&clogon[8..12], &0x28u32.to_le_bytes()); // blobLen = 40
        assert_eq!(&clogon[12..], &blob[..]);
    }

    #[test]
    fn account_name_pads_to_a_multiple_of_four() {
        // "bob" (3): 02(count-prefix)+... -> `03 00 62 6f 62 00` = 6, pad to 8.
        let mut out = Vec::new();
        string16l(&mut out, b"bob");
        assert_eq!(out, vec![0x03, 0x00, b'b', b'o', b'b', 0x00, 0x00, 0x00]);
    }

    #[test]
    fn empty_string16l_is_four_zero_bytes() {
        let mut out = Vec::new();
        string16l(&mut out, b"");
        assert_eq!(out, vec![0, 0, 0, 0]);
    }

    /// Item LF1 — §3.9 (A·R383): a 300-byte ticket is `dataLen = 302`, prefix `81 2C`. Item
    /// FX6: a `0x4000`-byte password takes the four-byte form, `C0 00 00 40`.
    #[test]
    fn two_byte_packed_length_and_the_four_byte_form() {
        let blob = login_blob("a", "", &"t".repeat(300)).unwrap();
        let tail = &blob[blob.len() - 306..blob.len() - 300];
        assert_eq!(tail, &[0x2E, 0x01, 0x00, 0x00, 0x81, 0x2C]);
        assert_eq!(&blob[..4], &0x4000_0002u32.to_le_bytes());
        let pw = "x".repeat(0x4000);
        let blob = account_password_blob(&Credentials {
            account: "a".into(),
            password: pw,
        })
        .unwrap();
        let tail = &blob[blob.len() - 0x4000 - 8..blob.len() - 0x4000];
        assert_eq!(tail, &[0x04, 0x40, 0x00, 0x00, 0xC0, 0x00, 0x00, 0x40]);
    }
}

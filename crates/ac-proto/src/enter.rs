//! The client→server world-entry messages — `specs/net/messages-outbound.md` §3.7
//! (WE·R1), plus the opcode-only DDD_End echo of `messages-inbound.md` §3.4.
//!
//! These are **not** GameActions: no `0xF7B1` wrapper, no sequence — each is a bare
//! `{u32 opcode, payload}` blob (outbound §3.7/§4). They ride the reliable channel on
//! the **logon** queue 4 (`0xF7C8`, `0xF657`) and the **DDD/database** queue 5
//! (`0xF7E6`, and the `0xF7EA` echo); routing is the session layer's job
//! (`acre`), fragmentation and blobIDs are `ac-net::send`'s.
//!
//! Alignment note (outbound §3.7): `CheckAlignment` is a no-op at these offsets —
//! no padding is ever emitted in these messages beyond the String's own §3.3
//! self-alignment.

use crate::wire::{CodecError, PString, Reader, Writer};
use ac_types::ObjectId;

/// The client→server world-entry opcodes (outbound §3.7; DDD_End from inbound §3.4).
pub mod opcode {
    /// "Ready to enter" readiness signal — 4 bytes, opcode only (§3.7.1).
    pub const CHARACTER_ENTER_WORLD_REQUEST: u32 = 0xF7C8;
    /// Select a character: `{u32 charGUID, String account}` (§3.7.2).
    pub const CHARACTER_ENTER_WORLD: u32 = 0xF657;
    /// The client's declaration of its DAT iterations (§3.7.3).
    pub const DDD_INTERROGATION_RESPONSE: u32 = 0xF7E6;
    /// The client's DDD-end echo — 4 bytes, opcode only (inbound §3.4: payload "—",
    /// seen client→server in the captured login; byte-verified by `net-enterworld`).
    pub const DDD_END: u32 = 0xF7EA;
    /// `LogOffCharacter` — leave the world for the character list
    /// (`messages-outbound.md` §3.22.5). **The same opcode comes back** with no
    /// payload (`messages-inbound.md` §3.21.3); direction and length are the
    /// only discriminators — 8 bytes outbound, 4 inbound.
    pub const LOG_OFF_CHARACTER: u32 = 0xF653;
}

/// `CharacterEnterWorldRequest` (`0xF7C8`, §3.7.1): the whole message is the opcode.
pub fn enter_world_request() -> Vec<u8> {
    opcode::CHARACTER_ENTER_WORLD_REQUEST.to_le_bytes().to_vec()
}

/// The client→server `DDD_End` echo (`0xF7EA`): opcode only.
pub fn ddd_end() -> Vec<u8> {
    opcode::DDD_END.to_le_bytes().to_vec()
}

/// `CharacterEnterWorld` (`0xF657`, §3.7.2): `{opcode, charGUID, String account}`.
/// The string is the **account** name, not the character name (§4 — the server
/// rejects `EnterGameCharacterNotOwned` otherwise).
pub fn character_enter_world(gid: ObjectId, account: &PString) -> Vec<u8> {
    let mut w = Writer::new();
    w.u32(opcode::CHARACTER_ENTER_WORLD);
    w.u32(gid.0);
    w.pstring(account);
    w.into_inner()
}

/// `LogOffCharacter` (`0xF653`, §3.22.5): `{opcode, characterID}` — 8 bytes, on
/// the **logon** queue 4 like every other message in that band but the restore.
///
/// `characterID` is `CPlayerSystem::playerID`, the local player object. The
/// retail census is 28,431 client→server log-offs, **28,368 with a real object
/// id and 63 with zero** — the zeros are log-offs raised before a player object
/// exists, which is why this takes an `Option` rather than demanding one.
pub fn log_off_character(character: Option<ObjectId>) -> Vec<u8> {
    let mut w = Writer::new();
    w.u32(opcode::LOG_OFF_CHARACTER);
    w.u32(character.map_or(0, |c| c.0));
    w.into_inner()
}

/// Decode a `CharacterEnterWorld` blob (for parity round-trips).
pub fn decode_character_enter_world(msg: &[u8]) -> Result<(ObjectId, PString), CodecError> {
    let mut r = Reader::new(msg);
    let op = r.u32()?;
    if op != opcode::CHARACTER_ENTER_WORLD {
        return Err(CodecError::WrongMagic {
            want: opcode::CHARACTER_ENTER_WORLD,
            got: op,
        });
    }
    let gid = ObjectId(r.u32()?);
    let account = r.pstring()?;
    r.finish()?;
    Ok((gid, account))
}

/// One item of a `CMostlyConsecutiveIntSet`'s compressed stream (§3.7.3): a
/// negative word is a **run** (`-v` consecutive values from the following `base`
/// word); a non-negative word is a single **literal**. Items are kept as parsed so
/// a decode → encode round-trip is byte-identical (the encoding of a given value
/// set is not unique — a 1-value run and a literal expand the same).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IterItem {
    /// `len` consecutive values starting at `base` (wire: `-len`, `base`).
    Run { len: u32, base: i32 },
    /// One literal value (wire: the value itself, ≥ 0).
    Literal(i32),
}

/// `CMostlyConsecutiveIntSet` (§3.7.3): `i32 count` (the number of *values* the
/// stream expands to), then run/literal words until `count` values are produced.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct IterationSet {
    pub items: Vec<IterItem>,
}

impl IterationSet {
    /// The set `{1, 2, …, n}` as a single run — the shape every captured client
    /// declaration uses ("I have iterations 1..N of this DAT", §3.7.3).
    pub fn single_run(n: u32) -> IterationSet {
        IterationSet {
            items: vec![IterItem::Run { len: n, base: 1 }],
        }
    }

    /// The number of values the set expands to (the wire `count`).
    pub fn count(&self) -> u32 {
        self.items
            .iter()
            .map(|i| match i {
                IterItem::Run { len, .. } => *len,
                IterItem::Literal(_) => 1,
            })
            .sum()
    }

    fn write(&self, w: &mut Writer) {
        w.u32(self.count());
        for item in &self.items {
            match item {
                IterItem::Run { len, base } => {
                    w.u32((-(*len as i64)) as u32);
                    w.u32(*base as u32);
                }
                IterItem::Literal(v) => w.u32(*v as u32),
            }
        }
    }

    /// **Item NW1** — a DAT's own `0xFFFF0001` record bytes as the set (`dat/dataid.md` §3.5:
    /// one serialized `CMostlyConsecutiveIntSet`, exactly the bytes the DDD answer sends —
    /// `net/messages-outbound.md` §3.7.3); every byte consumed.
    pub fn decode(bytes: &[u8]) -> Result<IterationSet, CodecError> {
        let mut r = Reader::new(bytes);
        let set = IterationSet::read(&mut r)?;
        r.finish()?;
        Ok(set)
    }

    fn read(r: &mut Reader<'_>) -> Result<IterationSet, CodecError> {
        let count = r.u32()?;
        let mut produced: u64 = 0;
        let mut items = Vec::new();
        while produced < count as u64 {
            let v = r.u32()? as i32;
            if v < 0 {
                let base = r.u32()? as i32;
                let len = -(v as i64) as u64;
                produced += len;
                items.push(IterItem::Run {
                    len: len as u32,
                    base,
                });
            } else {
                produced += 1;
                items.push(IterItem::Literal(v));
            }
        }
        // The unpack loop stops at >= count; a run overshooting count would make
        // the value total disagree with the prefix — reject, don't guess.
        if produced != count as u64 {
            return Err(CodecError::IterSetOverrun {
                count,
                produced: produced as u32,
            });
        }
        Ok(IterationSet { items })
    }
}

/// `PTaggedIterationList` (§3.7.3): `{u32 datFileType, u32 datFileId, set}`.
/// Captured/xref ids: portal = (0,1), cell = (1,2), language = (1,3).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaggedIterationList {
    pub dat_file_type: u32,
    pub dat_file_id: u32,
    pub set: IterationSet,
}

impl TaggedIterationList {
    fn write(&self, w: &mut Writer) {
        w.u32(self.dat_file_type);
        w.u32(self.dat_file_id);
        self.set.write(w);
    }

    fn read(r: &mut Reader<'_>) -> Result<TaggedIterationList, CodecError> {
        Ok(TaggedIterationList {
            dat_file_type: r.u32()?,
            dat_file_id: r.u32()?,
            set: IterationSet::read(r)?,
        })
    }
}

/// `DDD_InterrogationResponse` (`0xF7E6`, §3.7.3): `{opcode, u32 clientLanguage,
/// CAllIterationList itersWithKeys, CAllIterationList itersWithoutKeys, u32 dwFlags}`.
/// Each `CAllIterationList` is `u32 count` + that many tagged lists.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DddInterrogationResponse {
    /// 1 in every capture; meaning DERIVED (§3.7.3).
    pub client_language: u32,
    pub iters_with_keys: Vec<TaggedIterationList>,
    /// Empty (count 0) in every captured response.
    pub iters_without_keys: Vec<TaggedIterationList>,
    /// 0 in every capture; meaning DERIVED.
    pub flags: u32,
}

impl DddInterrogationResponse {
    pub fn encode(&self) -> Vec<u8> {
        let mut w = Writer::new();
        w.u32(opcode::DDD_INTERROGATION_RESPONSE);
        w.u32(self.client_language);
        for list in [&self.iters_with_keys, &self.iters_without_keys] {
            w.u32(list.len() as u32);
            for t in list {
                t.write(&mut w);
            }
        }
        w.u32(self.flags);
        w.into_inner()
    }

    pub fn decode(msg: &[u8]) -> Result<DddInterrogationResponse, CodecError> {
        let mut r = Reader::new(msg);
        let op = r.u32()?;
        if op != opcode::DDD_INTERROGATION_RESPONSE {
            return Err(CodecError::WrongMagic {
                want: opcode::DDD_INTERROGATION_RESPONSE,
                got: op,
            });
        }
        let client_language = r.u32()?;
        let mut lists = [Vec::new(), Vec::new()];
        for list in &mut lists {
            let count = r.u32()?;
            for _ in 0..count {
                list.push(TaggedIterationList::read(&mut r)?);
            }
        }
        let flags = r.u32()?;
        r.finish()?;
        let [iters_with_keys, iters_without_keys] = lists;
        Ok(DddInterrogationResponse {
            client_language,
            iters_with_keys,
            iters_without_keys,
            flags,
        })
    }
}

/// `DDD_InterrogationMessage` (`0xF7E5`, `net/messages-inbound.md` §3.5.5, A·R146):
/// the opcode, `m_dwServersRegion`, `m_NameRuleLanguage`, `m_dwProductID`, then
/// `SmartArray<u32> m_SupportedLanguages` — a count and that many `u32`s, 4-aligned
/// throughout (28 bytes with retail's two languages). The object's `+0x04` field is
/// serialised only when PACKING, so an inbound message carries three `u32`s after the
/// opcode the queue-5 decoder already read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DddInterrogation {
    /// Handed to `CLCache::SetRegion` (`dat/dataid.md` §3.3).
    pub servers_region: u32,
    pub name_rule_language: u32,
    /// A bit-field: [`DddInterrogation::LOAD_HIGHRES`].
    pub product_id: u32,
    /// Retail: `{0, 1}`.
    pub supported_languages: Vec<u32>,
}

impl DddInterrogation {
    /// `m_dwProductID` bit `0x4`: `CLCache::OnServerInterrogation`'s
    /// `test byte [msg + 0x10], 4` → `LoadHighResDat` (`dat/dataid.md` §3.3). Clear in
    /// every retail capture.
    pub const LOAD_HIGHRES: u32 = 0x4;

    /// The one bit `OnServerInterrogation` tests.
    pub fn wants_highres(&self) -> bool {
        self.product_id & Self::LOAD_HIGHRES != 0
    }

    pub fn encode(&self) -> Vec<u8> {
        let mut w = Writer::new();
        w.u32(crate::inbound::opcode::DDD_INTERROGATION);
        w.u32(self.servers_region);
        w.u32(self.name_rule_language);
        w.u32(self.product_id);
        w.u32(self.supported_languages.len() as u32);
        for l in &self.supported_languages {
            w.u32(*l);
        }
        w.into_inner()
    }

    pub fn decode(msg: &[u8]) -> Result<DddInterrogation, CodecError> {
        let mut r = Reader::new(msg);
        let op = r.u32()?;
        if op != crate::inbound::opcode::DDD_INTERROGATION {
            return Err(CodecError::WrongMagic {
                want: crate::inbound::opcode::DDD_INTERROGATION,
                got: op,
            });
        }
        let servers_region = r.u32()?;
        let name_rule_language = r.u32()?;
        let product_id = r.u32()?;
        let count = r.u32()?;
        let mut supported_languages = Vec::new();
        for _ in 0..count {
            supported_languages.push(r.u32()?);
        }
        r.finish()?;
        Ok(DddInterrogation {
            servers_region,
            name_rule_language,
            product_id,
            supported_languages,
        })
    }
}

/// One `MissingIteration` of a `DDD_BeginDDDMessage` (`ui/frontend.md` §3.6.5.1a, A·R376):
/// `idDatFile` (8 bytes, read as two `u32`s), `idIteration`, then two id lists — **IDs to
/// download**, then **IDs to purge** — each a `u32` count followed by that many `u32` ids.
/// Nothing pads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MissingIteration {
    /// The pairs seen are (0, 1), (1, 2) and (1, 3).
    pub dat_file: (u32, u32),
    pub iteration: u32,
    pub download: Vec<u32>,
    pub purge: Vec<u32>,
}

impl MissingIteration {
    fn read(r: &mut Reader) -> Result<MissingIteration, CodecError> {
        let dat_file = (r.u32()?, r.u32()?);
        let iteration = r.u32()?;
        let download = id_list(r)?;
        let purge = id_list(r)?;
        Ok(MissingIteration {
            dat_file,
            iteration,
            download,
            purge,
        })
    }
}

/// A `u32` count followed by that many `u32` ids (§3.6.5.1a's id lists).
fn id_list(r: &mut Reader) -> Result<Vec<u32>, CodecError> {
    let count = r.u32()?;
    let mut ids = Vec::new();
    for _ in 0..count {
        ids.push(r.u32()?);
    }
    Ok(ids)
}

/// **Item FE3** — `DDD_BeginDDDMessage` (`0xF7E7`, `ui/frontend.md` §3.6.5.1a, A·R376): after
/// the opcode the arm already consumed, `m_cbDataExpected`, a `u32` count, then that many
/// [`MissingIteration`]s. **Neither payload pads**: every field follows the last byte of the one
/// before. Event 3's value is `m_cbDataExpected − m_cbEarlySaves`, raised by `OnBeginDDD` iff
/// that difference is non-zero.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DddBeginDdd {
    /// `m_cbDataExpected`: the bytes the server will send.
    pub data_expected: u32,
    /// The list `OnBeginDDD` copies into `m_MissingIters`.
    pub missing: Vec<MissingIteration>,
}

impl DddBeginDdd {
    /// §3.6.5.1a: the arm runs its handler only if the archive's error bit is clear — a short
    /// read is an `Err`; bytes past the last field set no error bit, so none are asserted here.
    pub fn decode(msg: &[u8]) -> Result<DddBeginDdd, CodecError> {
        let mut r = Reader::new(msg);
        let op = r.u32()?;
        if op != crate::inbound::opcode::DDD_BEGIN {
            return Err(CodecError::WrongMagic {
                want: crate::inbound::opcode::DDD_BEGIN,
                got: op,
            });
        }
        let data_expected = r.u32()?;
        let count = r.u32()?;
        let mut missing = Vec::new();
        for _ in 0..count {
            missing.push(MissingIteration::read(&mut r)?);
        }
        Ok(DddBeginDdd {
            data_expected,
            missing,
        })
    }
}

/// **Item FE3** — `DDD_DataMessage` (`0xF7E2`, `ui/frontend.md` §3.6.5.1a, A·R376): after the
/// opcode, `m_idDatFile` (two `u32`s), `m_qdid` (`u32` type, `u32` id), `m_idIteration`,
/// `m_bCompressed` (**one byte**), the cache pack's version, then `N` — the length of the window
/// **including this word itself** — and `N − 4` bytes of data. Unpadded throughout.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DddData {
    /// `m_idDatFile`, the same pair form as [`MissingIteration::dat_file`].
    pub dat_file: (u32, u32),
    /// `m_qdid`: the qualified data id of the object, (type, id).
    pub qdid: (u32, u32),
    /// `m_idIteration`: the iteration it brings the file to.
    pub iteration: u32,
    /// `m_bCompressed`: 1 = the data is compressed.
    pub compressed: u8,
    /// The cache pack's version.
    pub pack_version: u32,
    /// `N`, the window's length including the length word.
    pub window_len: u32,
    /// The object's data: the window's `N − 4` bytes after the length word.
    pub data: Vec<u8>,
}

impl DddData {
    /// §3.6.5.1a: a short read is an `Err` (the archive's error bit; the arm then runs no
    /// handler); trailing bytes set no error bit and are not asserted against.
    pub fn decode(msg: &[u8]) -> Result<DddData, CodecError> {
        let mut r = Reader::new(msg);
        let op = r.u32()?;
        if op != crate::inbound::opcode::DDD_DATA {
            return Err(CodecError::WrongMagic {
                want: crate::inbound::opcode::DDD_DATA,
                got: op,
            });
        }
        let dat_file = (r.u32()?, r.u32()?);
        let qdid = (r.u32()?, r.u32()?);
        let iteration = r.u32()?;
        let compressed = r.u8()?;
        let pack_version = r.u32()?;
        let window_len = r.u32()?;
        let data = r.bytes(window_len.saturating_sub(4) as usize)?.to_vec();
        Ok(DddData {
            dat_file,
            qdid,
            iteration,
            compressed,
            pack_version,
            window_len,
            data,
        })
    }

    /// `DDD_DataMessage::GetCompressedSize` (§3.6.5.1a): the window's size minus 4 when the
    /// window is longer than 4 bytes, else 0 — **event 5's value**.
    pub fn compressed_size(&self) -> u32 {
        self.window_len.saturating_sub(4)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// §3.5.5's byte map: opcode, (1, 1, 1), `{0, 1}` — 28 bytes, the product id at
    /// wire byte 0x0C, bit 0x4 clear; the bit set is the one `LoadHighResDat` reads.
    #[test]
    fn ddd_interrogation_is_the_28_byte_retail_shape() {
        let m = DddInterrogation {
            servers_region: 1,
            name_rule_language: 1,
            product_id: 1,
            supported_languages: vec![0, 1],
        };
        let b = m.encode();
        assert_eq!(b.len(), 28);
        assert_eq!(b[0x0C..0x10], 1u32.to_le_bytes());
        assert_eq!(DddInterrogation::decode(&b), Ok(m.clone()));
        assert!(!m.wants_highres());
        let hi = DddInterrogation { product_id: 5, ..m };
        assert!(DddInterrogation::decode(&hi.encode())
            .unwrap()
            .wants_highres());
    }

    /// §3.22.5: 8 bytes, opcode then the local player object — and the zero
    /// form the retail census counts 63 of.
    #[test]
    fn log_off_character_is_eight_bytes_and_takes_a_zero() {
        let with = log_off_character(Some(ObjectId(0x5000_0050)));
        assert_eq!(with, [0x53, 0xF6, 0x00, 0x00, 0x50, 0x00, 0x00, 0x50]);
        let without = log_off_character(None);
        assert_eq!(without.len(), 8);
        assert_eq!(&without[4..], &[0, 0, 0, 0]);
        // The direction collision (§3.21.3): the inbound form is FOUR bytes of
        // the same opcode, so length is the discriminator, not the opcode.
        assert_eq!(with.len(), 8);
        assert_eq!(
            opcode::LOG_OFF_CHARACTER,
            crate::inbound::opcode::EXECUTE_LOGOFF
        );
    }

    /// §3.7.3's hand-walk of the captured 80-byte response: language 1, three
    /// single-run lists — portal (0,1) 1..2072, language (1,3) 1..994, cell (1,2)
    /// 1..982 — empty second list, flags 0. Bytes quoted in the spec itself.
    fn spec_response() -> DddInterrogationResponse {
        DddInterrogationResponse {
            client_language: 1,
            iters_with_keys: vec![
                TaggedIterationList {
                    dat_file_type: 0,
                    dat_file_id: 1,
                    set: IterationSet::single_run(2072),
                },
                TaggedIterationList {
                    dat_file_type: 1,
                    dat_file_id: 3,
                    set: IterationSet::single_run(994),
                },
                TaggedIterationList {
                    dat_file_type: 1,
                    dat_file_id: 2,
                    set: IterationSet::single_run(982),
                },
            ],
            iters_without_keys: vec![],
            flags: 0,
        }
    }

    fn spec_bytes() -> Vec<u8> {
        // The §3.7.3 hand-walk, transcribed field-by-field (not a capture copy).
        let mut w = Writer::new();
        w.u32(0xF7E6);
        w.u32(1); // clientLanguage
        w.u32(3); // itersWithKeys.count
        for (ty, id, n) in [(0u32, 1u32, 2072u32), (1, 3, 994), (1, 2, 982)] {
            w.u32(ty);
            w.u32(id);
            w.u32(n); // count
            w.u32((-(n as i64)) as u32); // run of n
            w.u32(1); // base
        }
        w.u32(0); // itersWithoutKeys.count
        w.u32(0); // dwFlags
        w.into_inner()
    }

    #[test]
    fn spec_hand_walk_encodes_to_80_bytes_and_round_trips() {
        let bytes = spec_response().encode();
        assert_eq!(bytes.len(), 80, "§3.7.3: the captured response is 80 bytes");
        assert_eq!(bytes, spec_bytes());
        let dec = DddInterrogationResponse::decode(&bytes).unwrap();
        assert_eq!(dec, spec_response());
    }

    #[test]
    fn iteration_set_run_and_literal_mix_round_trips() {
        let set = IterationSet {
            items: vec![
                IterItem::Run { len: 3, base: 5 },
                IterItem::Literal(42),
                IterItem::Run { len: 1, base: 100 },
            ],
        };
        assert_eq!(set.count(), 5);
        let mut w = Writer::new();
        set.write(&mut w);
        let buf = w.into_inner();
        // count, -3, 5, 42, -1, 100
        assert_eq!(buf.len(), 24);
        let mut r = Reader::new(&buf);
        let back = IterationSet::read(&mut r).unwrap();
        r.finish().unwrap();
        assert_eq!(back, set);
    }

    #[test]
    fn iteration_set_overrun_is_rejected() {
        // count=2 but a run of 3: the stream produces more values than the prefix.
        let mut w = Writer::new();
        w.u32(2);
        w.u32((-3i64) as u32);
        w.u32(1);
        let buf = w.into_inner();
        let mut r = Reader::new(&buf);
        assert_eq!(
            IterationSet::read(&mut r),
            Err(CodecError::IterSetOverrun {
                count: 2,
                produced: 3
            })
        );
    }

    #[test]
    fn enter_world_request_and_ddd_end_are_opcode_only() {
        assert_eq!(enter_world_request(), 0xF7C8u32.to_le_bytes().to_vec());
        assert_eq!(ddd_end(), 0xF7EAu32.to_le_bytes().to_vec());
    }

    #[test]
    fn character_enter_world_matches_the_spec_example() {
        // §3.7.2: Validus (0x500617A0) on account "robertgi" — 20 bytes, quoted in
        // the spec: opcode · gid · String("robertgi").
        let msg = character_enter_world(ObjectId(0x500617A0), &PString::new("robertgi"));
        let expect: Vec<u8> = [
            0x57, 0xf6, 0x00, 0x00, // opcode
            0xa0, 0x17, 0x06, 0x50, // gid
            0x08, 0x00, b'r', b'o', b'b', b'e', b'r', b't', b'g', b'i', 0x00, 0x00,
        ]
        .to_vec();
        assert_eq!(msg, expect);
        let (gid, account) = decode_character_enter_world(&msg).unwrap();
        assert_eq!(gid, ObjectId(0x500617A0));
        assert_eq!(account.text(), "robertgi");
    }

    #[test]
    fn character_enter_world_trailing_bytes_error() {
        let mut msg = character_enter_world(ObjectId(0x50000001), &PString::new("a"));
        msg.push(0);
        assert!(matches!(
            decode_character_enter_world(&msg),
            Err(CodecError::TrailingBytes { .. })
        ));
    }
}

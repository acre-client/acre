//! `PlayerModule` and the one `PropertyCollection` on the wire —
//! `specs/types/qualities.md` §3.8 and §3.10.
//!
//! `PlayerModule` is the tail of the `PlayerDescription` message. M5 needs it for
//! one reason: it is what proves the qualities blob ended where §3.5 says it ended.
//! The option *semantics* are M12, so the fields are carried, not interpreted.
//!
//! §3.10's archive is a different serialization system from everything else in this
//! crate — `Archive`, not `PackObj` — and it has **no length prefix**: the cursor
//! advances by whatever the grammar consumes, which is why the value sizes have to
//! be right. They are not guessed: the spec read each one out of the client's own
//! `MASTER_PROPERTY` descriptor record (`0x39000001`), and the recipe fails if a
//! descriptor's type does not imply the byte count the grammar consumes.

use std::collections::BTreeMap;

use ac_proto::wire::{PString, Reader, Writer};

use crate::enums::module_header as bit;
use crate::packed::{
    check_header_bits, hash_table_sized_ordered, list, write_hash_table, write_list,
};
use crate::qualities::GenericQualities;
use crate::ObjectError;

/// The `CharacterOptions2` word the client substitutes when header bit `0x040` is
/// absent (§4.7). **This is the one real 2013→2015 change in the whole unpack path**
/// — 11.4186 defaults `0x84009487` — and this crate targets 11.6096.
pub const DEFAULT_OPTIONS2: u32 = 0x8402_9487;
/// The spell-filter word the client substitutes when bit `0x020` is absent (§3.8).
pub const DEFAULT_SPELL_FILTERS: u32 = 0x3FFF;

/// One `ShortCutManager` entry (§3.8).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Shortcut {
    pub index: i32,
    pub object: u32,
    pub spell: u32,
}

/// `PlayerModule` (§3.8).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PlayerModule {
    pub header: u32,
    /// `CharacterOptions1`.
    pub options: u32,
    pub shortcuts: Vec<Shortcut>,
    /// The favourite-spell bars: 5, 7, 8 or 1 lists, chosen by the header (§3.8).
    pub favourite_spells: Vec<Vec<u32>>,
    pub desired_components: BTreeMap<u32, i32>,
    /// `DEFAULT_SPELL_FILTERS` when the bit is absent.
    pub spell_filters: u32,
    /// `DEFAULT_OPTIONS2` when the bit is absent.
    pub options2: u32,
    pub timestamp_format: Option<PString>,
    pub player_options: Option<GenericQualities>,
    /// The UI window placements — the only `PropertyCollection` on the wire (§3.10).
    pub gameplay_options: Option<PropertyArchive>,
    /// The desired-components table's own bucket count, carried for the `0x01A1`
    /// re-encode (`messages-outbound.md` §3.20.2 — it is not derivable from the
    /// count). `0` means the table never came off a wire.
    pub desired_components_table_size: u32,
    /// The desired table's keys in the order they were `add`ed — the wire's order, then
    /// each key a local write added (`ui/panels.md` §6.4.3.3 step 2 iterates buckets
    /// ascending and, inside a bucket, the LAST added first). Item VW3.
    pub desired_components_order: Vec<u32>,
    /// Keys a table under this module repeated and the decode threw away.
    pub duplicates: Vec<crate::packed::Duplicate>,
}

impl PlayerModule {
    pub fn read(r: &mut Reader<'_>) -> Result<PlayerModule, ObjectError> {
        let header = r.u32()?;
        check_header_bits("PlayerModulePackHeader", header, bit::ALL)?;
        let mut m = PlayerModule {
            header,
            options: r.u32()?,
            spell_filters: DEFAULT_SPELL_FILTERS,
            options2: DEFAULT_OPTIONS2,
            ..PlayerModule::default()
        };
        if header & bit::SHORTCUTS != 0 {
            m.shortcuts = list(r, |r| {
                Ok(Shortcut {
                    index: r.i32()?,
                    object: r.u32()?,
                    spell: r.u32()?,
                })
            })?;
        }
        let bars = favourite_spell_bars(header);
        for _ in 0..bars {
            m.favourite_spells.push(list(r, |r| Ok(r.u32()?))?);
        }
        if header & bit::DESIRED_COMPONENTS != 0 {
            let (t, d, n, order) =
                hash_table_sized_ordered("desired components", r, |r| Ok(r.i32()?))?;
            m.duplicates.extend(d);
            m.desired_components = t;
            m.desired_components_table_size = n;
            m.desired_components_order = order;
        }
        if header & bit::SPELL_FILTERS != 0 {
            m.spell_filters = r.u32()?;
        }
        if header & bit::OPTIONS2 != 0 {
            m.options2 = r.u32()?;
        }
        if header & bit::TIMESTAMP_FORMAT != 0 {
            m.timestamp_format = Some(r.pstring()?);
        }
        if header & bit::PLAYER_OPTIONS != 0 {
            let g = GenericQualities::read(r)?;
            m.duplicates.extend(g.duplicates.iter().copied());
            m.player_options = Some(g);
        }
        if header & bit::GAMEPLAY_OPTIONS != 0 {
            m.gameplay_options = Some(PropertyArchive::read(r)?);
        }
        r.align4()?;
        Ok(m)
    }

    /// `PlayerModule::SetPackHeader` @ 0x1D44A0 — the header an **outbound**
    /// `0x01A1` carries (`messages-outbound.md` §3.20.2). It is not the header the
    /// module arrived under: the sender ORs `0x020` spell filters, `0x040`
    /// options2 and `0x400` eight favourite-spell lists **unconditionally**, the
    /// four content bits per field, and `0x080` timestamp format **never** — which
    /// is why an outbound save never carries one.
    pub fn outbound_header(&self) -> u32 {
        let mut h = bit::SPELL_FILTERS | bit::OPTIONS2 | bit::SPELL_LISTS_8;
        if !self.shortcuts.is_empty() {
            h |= bit::SHORTCUTS;
        }
        if !self.desired_components.is_empty() {
            h |= bit::DESIRED_COMPONENTS;
        }
        if self.player_options.is_some() {
            h |= bit::PLAYER_OPTIONS;
        }
        if self.gameplay_options.is_some() {
            h |= bit::GAMEPLAY_OPTIONS;
        }
        h
    }

    /// `PlayerModule::Pack` @ 0x1D45C0 — the exact inverse of
    /// [`PlayerModule::read`], writing whatever `self.header` declares. Use it to
    /// round-trip a module that came off the wire; [`PlayerModule::pack_save`] is
    /// what an outbound save wants.
    ///
    /// **The trailing `ALIGN_PTR` is measured from the MESSAGE start, not the
    /// module's** (§3.20.2). `w` must therefore be the message buffer, or a buffer
    /// whose offset 0 is 4-aligned with it — which the `0xF7B1` frame's fixed
    /// twelve bytes (wrapper + sequence + opcode) always is.
    pub fn write(&self, w: &mut Writer) {
        w.u32(self.header);
        w.u32(self.options);
        if self.header & bit::SHORTCUTS != 0 {
            write_list(w, &self.shortcuts, |w, s| {
                w.i32(s.index);
                w.u32(s.object);
                w.u32(s.spell);
            });
        }
        // The bar count is the header's, not the vector's: a module packed under a
        // header that promises eight lists writes eight, empty where it has none.
        let empty: Vec<u32> = Vec::new();
        for i in 0..favourite_spell_bars(self.header) {
            let bar = self.favourite_spells.get(i).unwrap_or(&empty);
            write_list(w, bar, |w, v| w.u32(*v));
        }
        if self.header & bit::DESIRED_COMPONENTS != 0 {
            write_hash_table(
                w,
                self.desired_components_table_size,
                &self.desired_components,
                |w, v| w.i32(*v),
            );
        }
        if self.header & bit::SPELL_FILTERS != 0 {
            w.u32(self.spell_filters);
        }
        if self.header & bit::OPTIONS2 != 0 {
            w.u32(self.options2);
        }
        if self.header & bit::TIMESTAMP_FORMAT != 0 {
            match &self.timestamp_format {
                Some(s) => w.pstring(s),
                None => w.pstring(&PString::new("")),
            }
        }
        if self.header & bit::PLAYER_OPTIONS != 0 {
            match &self.player_options {
                Some(g) => g.write(w),
                None => GenericQualities::default().write(w),
            }
        }
        if self.header & bit::GAMEPLAY_OPTIONS != 0 {
            match &self.gameplay_options {
                Some(a) => a.write(w),
                None => PropertyArchive::default_v2().write(w),
            }
        }
        w.align4();
    }

    /// The `0x01A1` payload: [`PlayerModule::outbound_header`] applied, then
    /// [`PlayerModule::write`]. The returned buffer is the GameAction payload —
    /// everything after the twelve-byte `{0xF7B1, sequence, 0x01A1}` frame — and its
    /// offset 0 is 4-aligned with the message start, so the trailing pad is right.
    pub fn pack_save(&self) -> Vec<u8> {
        let mut out = self.clone();
        out.header = self.outbound_header();
        let mut w = Writer::new();
        out.write(&mut w);
        w.into_inner()
    }
}

/// The three-way favourite-spell-bar choice (§3.8), tested in the order the
/// unpacker tests it. The first list is always present, so the "else" arm is 1.
fn favourite_spell_bars(header: u32) -> usize {
    if header & bit::SPELL_LISTS_5 != 0 {
        5
    } else if header & bit::SPELL_LISTS_7 != 0 {
        7
    } else if header & bit::SPELL_LISTS_8 != 0 {
        8
    } else {
        1
    }
}

/// The engine property ids that reach the wire, resolved by the spec out of
/// `MASTER_PROPERTY` record `0x39000001` (§3.10).
pub mod engine_property {
    pub const TEXT_TYPE: u32 = 0x1000_007F;
    pub const DEFAULT_OPACITY: u32 = 0x1000_0080;
    pub const ACTIVE_OPACITY: u32 = 0x1000_0081;
    pub const PLACEMENT_X: u32 = 0x1000_0086;
    pub const PLACEMENT_Y: u32 = 0x1000_0087;
    pub const PLACEMENT_WIDTH: u32 = 0x1000_0088;
    pub const PLACEMENT_HEIGHT: u32 = 0x1000_0089;
    pub const PLACEMENT_VISIBILITY: u32 = 0x1000_008A;
    pub const PLACEMENT: u32 = 0x1000_008B;
    pub const PLACEMENT_ARRAY: u32 = 0x1000_008C;
    pub const PLACEMENT_TITLE: u32 = 0x1000_008D;
}

/// A `StringInfo` value (§3.10): either a string-table reference or a literal
/// override, then a six-byte trailer whose interior is UNKNOWN — consumed, not
/// interpreted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StringInfo {
    /// `kind == 0`: a `STRING_TABLE` DataID and a token within it.
    Token { table: u32, token: u32 },
    /// `kind == 1`: a literal, UTF-16LE.
    Literal(Vec<u16>),
}

impl StringInfo {
    fn read(r: &mut Reader<'_>) -> Result<(StringInfo, [u8; 6]), ObjectError> {
        let kind = r.u8()?;
        let v = match kind {
            0 => StringInfo::Token {
                table: r.u32()?,
                token: r.u32()?,
            },
            1 => {
                let n = r.u8()? as usize;
                let mut s = Vec::with_capacity(n);
                for _ in 0..n {
                    s.push(r.u16()?);
                }
                StringInfo::Literal(s)
            }
            other => {
                return Err(ObjectError::BadEnum {
                    what: "StringInfo kind",
                    got: u32::from(other),
                })
            }
        };
        let trailer: [u8; 6] = r.bytes(6)?.try_into().expect("len 6");
        Ok((v, trailer))
    }

    fn write(&self, w: &mut Writer, trailer: &[u8; 6]) {
        match self {
            StringInfo::Token { table, token } => {
                w.u8(0);
                w.u32(*table);
                w.u32(*token);
            }
            StringInfo::Literal(s) => {
                w.u8(1);
                w.u8(s.len() as u8);
                for c in s {
                    w.u16(*c);
                }
            }
        }
        // The six-byte trailer's interior is UNKNOWN and is carried, not built.
        w.bytes(trailer);
    }
}

/// One value inside the archive. Each variant's byte count comes from the
/// descriptor type the spec resolved for its property id.
#[derive(Debug, Clone, PartialEq)]
pub enum ArchiveValue {
    /// `Bitfield64` — 8 bytes.
    Bits64(u64),
    /// `Float` — 4 bytes.
    Float(f32),
    /// `Integer` — 4 bytes.
    Int(i32),
    /// `Bool` — **1** byte.
    Bool(u8),
    /// `StringInfo` — variable, plus the six-byte trailer.
    StringInfo { value: StringInfo, trailer: [u8; 6] },
    /// `Struct` — a nested collection.
    Struct(PropertyArchiveBody),
    /// `Array` — `u32 n`, then `n` structs.
    Array(Vec<PropertyArchiveBody>),
}

/// `{u32 key, u32 property_name, value}` — the two ids are always equal (§3.10).
#[derive(Debug, Clone, PartialEq)]
pub struct ArchiveEntry {
    pub key: u32,
    pub name: u32,
    pub value: ArchiveValue,
}

/// A `{u8 code, u8 count, count x entry}` collection body.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PropertyArchiveBody {
    /// The code this body ARRIVED with — the reader's bucket-count index (§3.10.1 item
    /// 1). The writer never uses it: every collection is written with code 0.
    pub code: u8,
    pub entries: Vec<ArchiveEntry>,
}

/// `g_bucketSizeArray` (`types/qualities.md` §3.10.1 item 1, A·R290): a collection's
/// `code` indexes it; a `code` ≥ its length (`g_numBucketSizes` = 23) is an archive error.
pub const BUCKET_SIZES: [u32; 23] = [
    11, 23, 47, 89, 191, 383, 761, 1531, 3067, 6143, 12281, 24571, 49139, 98299, 196597, 393209,
    786431, 1572853, 3145721, 6291449, 12582893, 25165813, 50331599,
];

/// The bucket count every collection is WRITTEN with — `code` 0 (§3.10.1, the writer's
/// rule).
pub const WRITE_BUCKETS: u32 = BUCKET_SIZES[0];

/// Where retail's reader stopped in an archive (§3.10.1 items 3–4): the first entry
/// whose `key mod N` is below the previous entry's (or a body whose `code` is ≥ 23).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ArchiveFault {
    /// The collection's depth: 0 the top level, 1 an `Option_Placement` element.
    pub depth: u32,
    /// Which element of the placement array (for depth 1).
    pub element: Option<usize>,
    /// The index of the offending entry inside its collection.
    pub entry: usize,
    /// Its key, and the bucket count the collection was read with.
    pub key: u32,
    pub buckets: u32,
}

/// `PackObjPropertyCollection` — a `PropertyCollection` serialized through an
/// `Archive` with **no length prefix** (§3.10).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PropertyArchive {
    pub version: u32,
    pub body: PropertyArchiveBody,
    /// Retail's reader stopped here (§3.10.1 item 4) — every entry at or after the fault,
    /// at every depth, was dropped from `body`, as retail's frozen archive drops it. The
    /// next save writes the kept entries back in order. `None`: the archive read clean.
    pub fault: Option<ArchiveFault>,
}

impl PropertyArchive {
    /// The archive version the corpus carries; the grammar below is what version 2
    /// means.
    pub const VERSION: u32 = 2;

    pub fn read(r: &mut Reader<'_>) -> Result<PropertyArchive, ObjectError> {
        let version = r.u32()?;
        if version != PropertyArchive::VERSION {
            return Err(ObjectError::BadEnum {
                what: "PropertyCollection archive version",
                got: version,
            });
        }
        let mut fault = None;
        let body = read_body(r, &mut ReadRule::new(&mut fault), 0, None)?;
        Ok(PropertyArchive {
            version,
            body,
            fault,
        })
    }

    /// The archive a retail reader would accept, re-read from bytes this client wrote:
    /// `None` when every collection is in bucket order (the check A·R290 states,
    /// re-implemented here, never imported), else where it would stop.
    pub fn retail_fault_of(bytes: &[u8]) -> Result<Option<ArchiveFault>, ObjectError> {
        let mut r = Reader::new(bytes);
        Ok(PropertyArchive::read(&mut r)?.fault)
    }

    /// An empty version-2 archive — what an outbound save writes when the header
    /// promises gameplay options and the module has none.
    pub fn default_v2() -> PropertyArchive {
        PropertyArchive {
            version: PropertyArchive::VERSION,
            body: PropertyArchiveBody::default(),
            fault: None,
        }
    }

    /// `PackObjPropertyCollection::Pack` — the inverse of
    /// [`PropertyArchive::read`]. No length prefix, so what the grammar writes is
    /// exactly what the next reader consumes.
    pub fn write(&self, w: &mut Writer) {
        w.u32(self.version);
        write_body(&self.body, w, false);
    }
}

/// ONE writer for every collection in the archive (`types/qualities.md` §3.10.1, "the
/// writer's rule", A·R290) — never the captured byte order:
/// - `code` **0** (11 buckets), whatever code the body arrived with;
/// - the entries in ascending `key mod 11`, a STABLE sort, so the order inside a bucket
///   is kept (a retail-written body, already in bucket order, re-encodes byte for byte);
/// - an `Option_Placement` element never carries `0x10000080` / `0x10000081` — they are
///   one pair at the TOP level (`ui/chat.md` §5.2); a copy an old save put into an
///   element is dropped here.
///
/// A body out of bucket order is what made retail stop at enter-world (§3.10.1's
/// worked example: acre's element 2 at code 1, `0x7F` after `0x8A`).
fn write_body(body: &PropertyArchiveBody, w: &mut Writer, element: bool) {
    use engine_property as p;
    let mut entries: Vec<&ArchiveEntry> = body
        .entries
        .iter()
        .filter(|e| !(element && (e.key == p::DEFAULT_OPACITY || e.key == p::ACTIVE_OPACITY)))
        .collect();
    entries.sort_by_key(|e| e.key % WRITE_BUCKETS);
    w.u8(0);
    w.u8(entries.len() as u8);
    for e in entries {
        // The two ids are always equal (§3.10) — `read_body` refuses a body where
        // they are not, so writing the key twice is the same statement.
        w.u32(e.key);
        w.u32(e.key);
        write_value(&e.value, w);
    }
}

/// Retail's reader rule (§3.10.1 items 1–4), threaded through one archive read: the
/// first out-of-bucket-order entry (or a `code` ≥ 23) sets the fault, and from then on
/// nothing more is KEPT at any depth. The bytes are still consumed with §3.10's grammar,
/// so the message cursor lands where the archive ends.
///
/// [UNBUILT — stated, U106] Retail's cursor does NOT land there: its archive freezes at
/// the fault, `PlayerModule::UnPack` advances by the frozen position and the two
/// inventory lists are read from the middle of the collection (item 4). That is the
/// crash; this client keeps its cursor right.
struct ReadRule<'a> {
    fault: &'a mut Option<ArchiveFault>,
}

impl<'a> ReadRule<'a> {
    fn new(fault: &'a mut Option<ArchiveFault>) -> ReadRule<'a> {
        ReadRule { fault }
    }
    fn stopped(&self) -> bool {
        self.fault.is_some()
    }
}

fn write_value(v: &ArchiveValue, w: &mut Writer) {
    match v {
        ArchiveValue::Bits64(x) => w.u64(*x),
        ArchiveValue::Float(x) => w.f32(*x),
        ArchiveValue::Int(x) => w.i32(*x),
        ArchiveValue::Bool(x) => w.u8(*x),
        ArchiveValue::StringInfo { value, trailer } => value.write(w, trailer),
        ArchiveValue::Struct(b) => write_body(b, w, true),
        ArchiveValue::Array(elems) => {
            w.u32(elems.len() as u32);
            for b in elems {
                // Every element re-announces its own id before its body.
                w.u32(engine_property::PLACEMENT);
                write_body(b, w, true);
            }
        }
    }
}

/// One collection, read under [`ReadRule`]: `code` ≥ 23 → the fault at entry 0; else N =
/// `BUCKET_SIZES[code]`, and an entry whose `key mod N` is below the previous one's is the
/// fault (`add_for_unpacking` returns false). An entry equal or greater chains or opens a
/// bucket and is kept — unless a fault was already raised anywhere before it.
fn read_body(
    r: &mut Reader<'_>,
    rule: &mut ReadRule<'_>,
    depth: u32,
    element: Option<usize>,
) -> Result<PropertyArchiveBody, ObjectError> {
    let code = r.u8()?;
    let count = r.u8()?;
    let buckets = BUCKET_SIZES.get(code as usize).copied();
    let mut entries = Vec::with_capacity(count as usize);
    let mut prev_bucket = 0u32;
    for index in 0..count as usize {
        let key = r.u32()?;
        let name = r.u32()?;
        if key != name {
            return Err(ObjectError::ArchiveKeyMismatch { key, name });
        }
        if !rule.stopped() {
            match buckets {
                None => {
                    *rule.fault = Some(ArchiveFault {
                        depth,
                        element,
                        entry: index,
                        key,
                        buckets: 0,
                    })
                }
                Some(n) => {
                    let b = key % n;
                    if index > 0 && b < prev_bucket {
                        *rule.fault = Some(ArchiveFault {
                            depth,
                            element,
                            entry: index,
                            key,
                            buckets: n,
                        });
                    }
                    prev_bucket = b;
                }
            }
        }
        // Checked BEFORE the value is read: the offending entry itself is never added.
        let keep = !rule.stopped();
        let value = read_value(r, key, rule, depth)?;
        if keep {
            entries.push(ArchiveEntry { key, name, value });
        }
    }
    Ok(PropertyArchiveBody { code, entries })
}

fn read_value(
    r: &mut Reader<'_>,
    id: u32,
    rule: &mut ReadRule<'_>,
    depth: u32,
) -> Result<ArchiveValue, ObjectError> {
    use engine_property as p;
    Ok(match id {
        p::TEXT_TYPE => ArchiveValue::Bits64(r.u64()?),
        p::DEFAULT_OPACITY | p::ACTIVE_OPACITY => ArchiveValue::Float(r.f32()?),
        p::PLACEMENT_X | p::PLACEMENT_Y | p::PLACEMENT_WIDTH | p::PLACEMENT_HEIGHT => {
            ArchiveValue::Int(r.i32()?)
        }
        p::PLACEMENT_VISIBILITY => ArchiveValue::Bool(r.u8()?),
        p::PLACEMENT_TITLE => {
            let (value, trailer) = StringInfo::read(r)?;
            ArchiveValue::StringInfo { value, trailer }
        }
        p::PLACEMENT => ArchiveValue::Struct(read_body(r, rule, depth + 1, None)?),
        p::PLACEMENT_ARRAY => {
            let n = r.u32()?;
            let mut elems = Vec::with_capacity(n.min(0x1000) as usize);
            for i in 0..n as usize {
                // Every element is a `Option_Placement` struct, re-announcing its
                // own id before its body.
                let key = r.u32()?;
                if key != p::PLACEMENT {
                    return Err(ObjectError::UnknownEngineProperty { id: key });
                }
                // [DERIVED — §3.10.1 names where the archive stops, not what the array
                // object holds then] the element the fault lands in keeps the entries
                // read before it; the elements after it are dropped.
                let stopped_before = rule.stopped();
                let body = read_body(r, rule, depth + 1, Some(i))?;
                if !stopped_before {
                    elems.push(body);
                }
            }
            ArchiveValue::Array(elems)
        }
        // The value types are not on the wire: the client resolves each from its
        // `MASTER_PROPERTY` descriptor table. An id the spec did not resolve has no
        // known byte count, so there is nothing to do but stop.
        other => return Err(ObjectError::UnknownEngineProperty { id: other }),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use ac_proto::wire::Writer;

    /// The three-way favourite-spell-bar choice, and the "else 1" arm — the header
    /// bits are tested in the order `0x004`, `0x010`, `0x400`, so a header that sets
    /// two of them takes the first.
    #[test]
    fn favourite_spell_bar_count_is_a_three_way_choice() {
        for (header, bars) in [
            (0u32, 1usize),
            (bit::SPELL_LISTS_5, 5),
            (bit::SPELL_LISTS_7, 7),
            (bit::SPELL_LISTS_8, 8),
            (bit::SPELL_LISTS_5 | bit::SPELL_LISTS_8, 5),
            (bit::SPELL_LISTS_7 | bit::SPELL_LISTS_8, 7),
        ] {
            let mut w = Writer::new();
            w.u32(header);
            w.u32(0); // options
            for _ in 0..bars {
                w.i32(0); // an empty PackableList per bar
            }
            let buf = w.into_inner();
            let mut r = Reader::new(&buf);
            let m = PlayerModule::read(&mut r).unwrap();
            r.finish().unwrap();
            assert_eq!(m.favourite_spells.len(), bars, "header {header:#05x}");
        }
    }

    /// Absent optional fields take their documented defaults rather than zero.
    #[test]
    fn absent_options_take_their_defaults() {
        let mut w = Writer::new();
        w.u32(bit::SPELL_LISTS_8);
        w.u32(0xDEAD_BEEF);
        for _ in 0..8 {
            w.i32(0);
        }
        let buf = w.into_inner();
        let m = PlayerModule::read(&mut Reader::new(&buf)).unwrap();
        assert_eq!(m.options, 0xDEAD_BEEF);
        assert_eq!(m.spell_filters, DEFAULT_SPELL_FILTERS);
        assert_eq!(m.options2, DEFAULT_OPTIONS2);
        assert!(m.timestamp_format.is_none());
        assert!(m.player_options.is_none());
        assert!(m.gameplay_options.is_none());
        assert!(m.shortcuts.is_empty());
    }

    /// Every flag-gated field, present, in the order §3.8 lists them.
    #[test]
    fn every_optional_field_present() {
        let header = bit::SHORTCUTS
            | bit::SPELL_LISTS_8
            | bit::DESIRED_COMPONENTS
            | bit::SPELL_FILTERS
            | bit::OPTIONS2
            | bit::TIMESTAMP_FORMAT
            | bit::PLAYER_OPTIONS;
        let mut w = Writer::new();
        w.u32(header);
        w.u32(1);
        w.i32(1); // one shortcut
        w.i32(3);
        w.u32(0x8000_0001);
        w.u32(157);
        for i in 0..8 {
            w.i32(1); // one favourite spell per bar
            w.u32(1000 + i);
        }
        w.u32((2 << 16) | 1); // desired components
        w.u32(20);
        w.i32(5);
        w.u32(0x0FFF); // spell filters
        w.u32(0x1234_5678); // options2
        w.pstring(&PString::new("HH:mm"));
        w.u32(0); // player options: empty GenericQualitiesData
        let buf = w.into_inner();

        let mut r = Reader::new(&buf);
        let m = PlayerModule::read(&mut r).unwrap();
        r.finish().unwrap();
        assert_eq!(
            m.shortcuts,
            vec![Shortcut {
                index: 3,
                object: 0x8000_0001,
                spell: 157
            }]
        );
        assert_eq!(m.favourite_spells.len(), 8);
        assert_eq!(m.favourite_spells[7], vec![1007]);
        assert_eq!(m.desired_components[&20], 5);
        assert_eq!(m.spell_filters, 0x0FFF);
        assert_eq!(m.options2, 0x1234_5678);
        assert_eq!(m.timestamp_format.unwrap().text(), "HH:mm");
        assert_eq!(m.player_options.unwrap().header, 0);
    }

    /// One window record, its entries in BUCKET order (`types/qualities.md` §3.10.1
    /// item 3: code 0 is 11 buckets, and `key mod 11` must never fall — an element is
    /// `0x8D` (1), `0x86` (5) … `0x8A` (9)). Ascending key order (`0x86, 0x8A, 0x8D`)
    /// is the archive error.
    fn placement(w: &mut Writer, title_literal: bool) {
        w.u32(engine_property::PLACEMENT);
        w.u8(0); // code
        w.u8(3); // three properties in this window record
        w.u32(engine_property::PLACEMENT_TITLE);
        w.u32(engine_property::PLACEMENT_TITLE);
        if title_literal {
            w.u8(1);
            w.u8(2);
            w.u16(u16::from(b'h'));
            w.u16(u16::from(b'i'));
        } else {
            w.u8(0);
            w.u32(0x2300_0001);
            w.u32(42);
        }
        w.bytes(&[1, 0, 0, 0, 1, 0]); // the six-byte trailer
        w.u32(engine_property::PLACEMENT_X);
        w.u32(engine_property::PLACEMENT_X);
        w.i32(100);
        w.u32(engine_property::PLACEMENT_VISIBILITY);
        w.u32(engine_property::PLACEMENT_VISIBILITY);
        w.u8(1);
    }

    /// The archive grammar, including the array-of-structs and both `StringInfo`
    /// forms. A one-byte `Bool` followed by a `u32` key is the shape that proves the
    /// grammar is byte-packed with no re-alignment.
    #[test]
    fn gameplay_options_archive_round_trip() {
        for literal in [false, true] {
            let mut w = Writer::new();
            w.u32(PropertyArchive::VERSION);
            w.u8(0); // code
            w.u8(2); // two top-level properties, in bucket order (§3.10.1 item 3):
                     // `0x8C` is bucket 0 and `0x7F` bucket 9 of 11
            w.u32(engine_property::PLACEMENT_ARRAY);
            w.u32(engine_property::PLACEMENT_ARRAY);
            w.u32(2); // two windows
            placement(&mut w, literal);
            placement(&mut w, literal);
            w.u32(engine_property::TEXT_TYPE);
            w.u32(engine_property::TEXT_TYPE);
            w.u64(0x00FF_00FF_00FF_00FF);
            let buf = w.into_inner();

            let mut r = Reader::new(&buf);
            let a = PropertyArchive::read(&mut r).unwrap();
            r.finish().unwrap();
            assert_eq!(
                a.fault, None,
                "in bucket order: retail's reader keeps it all"
            );
            assert_eq!(a.body.entries.len(), 2);
            assert_eq!(
                a.body.entries[1].value,
                ArchiveValue::Bits64(0x00FF_00FF_00FF_00FF)
            );
            let ArchiveValue::Array(windows) = &a.body.entries[0].value else {
                panic!("expected the placement array");
            };
            assert_eq!(windows.len(), 2);
            assert_eq!(windows[0].entries.len(), 3);
            assert_eq!(windows[0].entries[2].value, ArchiveValue::Bool(1));
            let ArchiveValue::StringInfo { value, trailer } = &windows[0].entries[0].value else {
                panic!("expected a StringInfo title");
            };
            assert_eq!(*trailer, [1, 0, 0, 0, 1, 0]);
            match (literal, value) {
                (true, StringInfo::Literal(s)) => assert_eq!(s, &vec![0x68, 0x69]),
                (false, StringInfo::Token { table, token }) => {
                    assert_eq!((*table, *token), (0x2300_0001, 42));
                }
                _ => panic!("wrong StringInfo form"),
            }
        }
    }

    /// An engine property id the spec did not resolve has no known byte count, so
    /// the decode stops rather than guessing one.
    #[test]
    fn an_unresolved_engine_property_stops_the_decode() {
        let mut w = Writer::new();
        w.u32(PropertyArchive::VERSION);
        w.u8(0);
        w.u8(1);
        w.u32(0x1000_0001);
        w.u32(0x1000_0001);
        let buf = w.into_inner();
        assert!(matches!(
            PropertyArchive::read(&mut Reader::new(&buf)),
            Err(ObjectError::UnknownEngineProperty { id: 0x1000_0001 })
        ));
    }

    #[test]
    fn archive_entry_ids_must_agree() {
        let mut w = Writer::new();
        w.u32(PropertyArchive::VERSION);
        w.u8(0);
        w.u8(1);
        w.u32(engine_property::PLACEMENT_X);
        w.u32(engine_property::PLACEMENT_Y);
        let buf = w.into_inner();
        assert!(matches!(
            PropertyArchive::read(&mut Reader::new(&buf)),
            Err(ObjectError::ArchiveKeyMismatch { .. })
        ));
    }

    /// A whole module — every flag-gated field present, a real gameplay-options
    /// archive with a placement array — re-encodes **byte for byte**
    /// (`messages-outbound.md` §3.20.2: the `0x01A1` payload is packed in exactly
    /// the layout the inbound login blob is read in). The two half-words a reader
    /// never uses are what this is really testing: the hash table's `table_size`
    /// and the `StringInfo` trailer, neither derivable from anything else.
    #[test]
    fn a_full_module_re_encodes_byte_for_byte() {
        for literal in [false, true] {
            let header = bit::SHORTCUTS
                | bit::SPELL_LISTS_8
                | bit::DESIRED_COMPONENTS
                | bit::SPELL_FILTERS
                | bit::OPTIONS2
                | bit::TIMESTAMP_FORMAT
                | bit::PLAYER_OPTIONS
                | bit::GAMEPLAY_OPTIONS;
            let mut w = Writer::new();
            w.u32(header);
            w.u32(0x8402_9487);
            w.i32(2); // two shortcuts
            w.i32(0);
            w.u32(0x8000_0001);
            w.u32(0);
            w.i32(17);
            w.u32(0x8000_0002);
            w.u32(0);
            for i in 0..8 {
                w.i32(1);
                w.u32(1000 + i);
            }
            // A `table_size` of 64 over a count of 2 — the "thin tail" §4.4 warns
            // about, and unreachable from the count.
            w.u32((64 << 16) | 2);
            w.u32(20);
            w.i32(5);
            w.u32(21);
            w.i32(6);
            w.u32(0x3FFF);
            w.u32(0x1234_5678);
            w.pstring(&PString::new("HH:mm"));
            // player options: Int + String tables, each with its own bucket count
            w.u32(0x9); // INT | STRING
            w.u32((16 << 16) | 1);
            w.u32(1);
            w.i32(-5);
            w.u32((8 << 16) | 1);
            w.u32(2);
            w.pstring(&PString::new("hh:mm"));
            // gameplay options
            w.u32(PropertyArchive::VERSION);
            w.u8(0);
            w.u8(2);
            // Bucket order (`types/qualities.md` §3.10.1 item 3) — the order the
            // writer's rule emits, so a retail-ordered body re-encodes as it arrived.
            w.u32(engine_property::PLACEMENT_ARRAY);
            w.u32(engine_property::PLACEMENT_ARRAY);
            w.u32(2);
            placement(&mut w, literal);
            placement(&mut w, literal);
            w.u32(engine_property::TEXT_TYPE);
            w.u32(engine_property::TEXT_TYPE);
            w.u64(0x00FF_00FF_00FF_00FF);
            w.align4();
            let buf = w.into_inner();

            let mut r = Reader::new(&buf);
            let m = PlayerModule::read(&mut r).unwrap();
            r.finish().unwrap();

            let mut back = Writer::new();
            m.write(&mut back);
            assert_eq!(back.into_inner(), buf, "literal title: {literal}");
        }
    }

    /// `SetPackHeader` (§3.20.2): three bits unconditional, four per field, and
    /// `0x080` never — which reproduces every one of the nine header values the
    /// retail corpus carries.
    #[test]
    fn the_outbound_header_is_not_the_one_it_arrived_under() {
        let full = PlayerModule {
            header: 0,
            shortcuts: vec![Shortcut {
                index: 0,
                object: 1,
                spell: 0,
            }],
            desired_components: [(20u32, 5i32)].into_iter().collect(),
            timestamp_format: Some(PString::new("HH:mm")),
            player_options: Some(GenericQualities::default()),
            gameplay_options: Some(PropertyArchive::default_v2()),
            ..PlayerModule::default()
        };
        // 0x0769 — the corpus's third most common value, and the one that carries
        // everything. The timestamp format is dropped even though it is present.
        assert_eq!(full.outbound_header(), 0x0769);
        assert_eq!(full.outbound_header() & bit::TIMESTAMP_FORMAT, 0);

        let bare = PlayerModule::default();
        assert_eq!(bare.outbound_header(), 0x0460);

        let mut m = full.clone();
        m.player_options = None;
        assert_eq!(m.outbound_header(), 0x0669);
        m.desired_components.clear();
        assert_eq!(m.outbound_header(), 0x0661);
        m.shortcuts.clear();
        assert_eq!(m.outbound_header(), 0x0660);

        // And the payload it produces is readable back as itself.
        let bytes = full.pack_save();
        let mut r = Reader::new(&bytes);
        let back = PlayerModule::read(&mut r).unwrap();
        r.finish().unwrap();
        assert_eq!(back.header, 0x0769);
        assert_eq!(back.shortcuts, full.shortcuts);
        assert_eq!(back.desired_components, full.desired_components);
        assert_eq!(back.favourite_spells.len(), 8);
        assert!(back.timestamp_format.is_none());
        assert_eq!(bytes.len() % 4, 0);
    }
}

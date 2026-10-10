//! The two packed containers — `specs/types/qualities.md` §3.3.
//!
//! Everything in the qualities model is packed with these and nothing else:
//!
//! | Container | Wire form |
//! |---|---|
//! | `PackableHashTable<K,V>` | `u32 (table_size << 16 \| count)`, then `count` × `{u32 key, V}` |
//! | `PackableList<T>` | `i32 count`, then `count` × `T` |
//!
//! Entries arrive in the sender's **hash-bucket order**, not sorted, so a decode
//! must not assume ordering; this returns a `BTreeMap`, which orders by key and so
//! makes two servers that bucket differently compare equal (§4.4: `table_size`
//! carries no information a reader needs).

use std::collections::BTreeMap;

use ac_proto::wire::{Reader, Writer};

use crate::ObjectError;

/// `PackableHashTable<u32,V>::UnPack`.
///
/// The client's own rules, enforced: `table_size` and `count` are each rejected
/// above `0x10000` (structurally impossible in a 16/16 split, kept because the
/// client checks it); a `table_size` of 0 is legal **only** with `count == 0`, which
/// is how an empty table is encoded — one zero word.
///
/// **Duplicate keys are thrown away, not fatal.** §3.3 gives both behaviours — an
/// abort, "unless the instantiation sets its 'throw away duplicates' flag" — without
/// saying which instantiation does which. The corpus settles it for the `Bool` table:
/// retail sent `PlayerDescription`s whose Bool table repeats key 0, and the rest of
/// each such message still lands on its last byte, so the bytes are as specified and
/// the repeat is in the data. Aborting would drop a message retail evidently
/// consumed. The first entry wins (a thrown-away duplicate is the incoming one) and
/// every discarded key is returned, so a caller can count them instead of losing
/// them silently.
pub fn hash_table<V>(
    what: &'static str,
    r: &mut Reader<'_>,
    value: impl FnMut(&mut Reader<'_>) -> Result<V, ObjectError>,
) -> Result<(BTreeMap<u32, V>, Vec<Duplicate>), ObjectError> {
    let (t, d, _) = hash_table_sized(what, r, value)?;
    Ok((t, d))
}

/// A table as it came off the wire: the entries, the keys a repeat threw away, and
/// the sender's own `table_size`.
pub type SizedTable<V> = (BTreeMap<u32, V>, Vec<Duplicate>, u32);

/// [`hash_table`], keeping the sender's `table_size` as well.
///
/// `qualities.md` §4.4 is right that a *reader* needs nothing from that half word —
/// but a re-encoder does: `messages-outbound.md` §3.20.2 states it is **not**
/// derivable from the count, so a client that unpacks a table and packs it back has
/// to carry it through or it changes bytes the server sent it. Only the tables that
/// ride back out on `0x01A1` bother.
pub fn hash_table_sized<V>(
    what: &'static str,
    r: &mut Reader<'_>,
    value: impl FnMut(&mut Reader<'_>) -> Result<V, ObjectError>,
) -> Result<SizedTable<V>, ObjectError> {
    hash_table_sized_ordered(what, r, value).map(|(t, d, n, _)| (t, d, n))
}

/// A [`SizedTable`] plus its keys in wire order.
pub type OrderedTable<V> = (BTreeMap<u32, V>, Vec<Duplicate>, u32, Vec<u32>);

/// [`hash_table_sized`], keeping the keys in WIRE order too (a repeat skipped): the
/// order `PackableHashTable::UnPack` `add`s them in, which with `add` linking at a
/// bucket's front is the table's iteration order inside a bucket, reversed
/// (`ui/panels.md` §6.4.3.3 step 2 — item VW3).
pub fn hash_table_sized_ordered<V>(
    what: &'static str,
    r: &mut Reader<'_>,
    mut value: impl FnMut(&mut Reader<'_>) -> Result<V, ObjectError>,
) -> Result<OrderedTable<V>, ObjectError> {
    let header = r.u32()?;
    let table_size = header >> 16;
    let count = header & 0xFFFF;
    if table_size > 0x10000 || count > 0x10000 {
        return Err(ObjectError::BadTableHeader { what, header });
    }
    if table_size == 0 && count != 0 {
        return Err(ObjectError::BadTableHeader { what, header });
    }
    let mut out = BTreeMap::new();
    let mut dups = Vec::new();
    let mut order = Vec::new();
    for _ in 0..count {
        let key = r.u32()?;
        let v = value(r)?;
        if let std::collections::btree_map::Entry::Vacant(e) = out.entry(key) {
            e.insert(v);
            order.push(key);
        } else {
            dups.push(Duplicate { table: what, key });
        }
    }
    Ok((out, dups, table_size, order))
}

/// `PackableHashTable<u32,V>::Pack` — the inverse of [`hash_table_sized`].
///
/// `table_size` is the sender's own bucket count and is written verbatim when the
/// caller carried one through; a table that never came off the wire has none, and
/// the entry count stands in (the only rule the unpacker enforces is that a
/// non-empty table may not declare a size of zero).
pub fn write_hash_table<V>(
    w: &mut Writer,
    table_size: u32,
    entries: &BTreeMap<u32, V>,
    mut value: impl FnMut(&mut Writer, &V),
) {
    let count = entries.len() as u32;
    let size = if table_size == 0 { count } else { table_size };
    w.u32((size << 16) | count);
    for (k, v) in entries {
        w.u32(*k);
        value(w, v);
    }
}

/// `PackableList<T>::Pack` — the inverse of [`list`].
pub fn write_list<T>(w: &mut Writer, items: &[T], mut elem: impl FnMut(&mut Writer, &T)) {
    w.i32(items.len() as i32);
    for it in items {
        elem(w, it);
    }
}

/// A key a packed table repeated, and the table it was in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Duplicate {
    pub table: &'static str,
    pub key: u32,
}

/// `PackableList<T>::UnPack`. The count is a **signed** compare, so a negative count
/// is silently an empty list rather than an error.
pub fn list<T>(
    r: &mut Reader<'_>,
    mut elem: impl FnMut(&mut Reader<'_>) -> Result<T, ObjectError>,
) -> Result<Vec<T>, ObjectError> {
    let count = r.i32()?;
    if count <= 0 {
        return Ok(Vec::new());
    }
    let mut out = Vec::new();
    for _ in 0..count {
        out.push(elem(r)?);
    }
    Ok(out)
}

/// Reject a header carrying bits the spec does not define. The retail client
/// silently ignores them (`qualities.md` §3.4); a decoder that does the same cannot
/// tell a new server field from a mis-framed message, so this one refuses.
pub fn check_header_bits(what: &'static str, header: u32, defined: u32) -> Result<(), ObjectError> {
    let bad = header & !defined;
    if bad != 0 {
        return Err(ObjectError::UndefinedHeaderBits { what, header, bad });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use ac_proto::wire::Writer;

    fn read_u32(r: &mut Reader<'_>) -> Result<u32, ObjectError> {
        Ok(r.u32()?)
    }

    /// The empty table is a single zero word, and it is legal.
    #[test]
    fn empty_table_is_one_zero_word() {
        let buf = 0u32.to_le_bytes();
        let mut r = Reader::new(&buf);
        assert!(hash_table("T", &mut r, read_u32).unwrap().0.is_empty());
        r.finish().unwrap();
    }

    /// `table_size` is the sender's bucket count and is not the entry count; two
    /// senders that bucket differently decode to the same table.
    #[test]
    fn table_size_is_ignored() {
        let mut a = Writer::new();
        a.u32((8 << 16) | 2);
        a.u32(1);
        a.u32(10);
        a.u32(2);
        a.u32(20);
        let mut b = Writer::new();
        b.u32((512 << 16) | 2);
        b.u32(2);
        b.u32(20);
        b.u32(1);
        b.u32(10); // reversed bucket order, too
        let a = a.into_inner();
        let b = b.into_inner();
        assert_eq!(
            hash_table("T", &mut Reader::new(&a), read_u32).unwrap(),
            hash_table("T", &mut Reader::new(&b), read_u32).unwrap()
        );
    }

    /// A zero `table_size` with entries is the one header combination the client
    /// rejects.
    #[test]
    fn zero_table_size_with_entries_is_rejected() {
        let mut w = Writer::new();
        w.u32(1); // table_size 0, count 1
        w.u32(7);
        w.u32(70);
        let buf = w.into_inner();
        assert!(matches!(
            hash_table("T", &mut Reader::new(&buf), read_u32),
            Err(ObjectError::BadTableHeader { header: 1, .. })
        ));
    }

    /// A repeated key is thrown away — first wins — and reported, not fatal. Retail
    /// sends these (see the function's note).
    #[test]
    fn duplicate_keys_are_thrown_away_and_reported() {
        let mut w = Writer::new();
        w.u32((4 << 16) | 2);
        w.u32(3);
        w.u32(30);
        w.u32(3);
        w.u32(31);
        let buf = w.into_inner();
        let mut r = Reader::new(&buf);
        let (t, dups) = hash_table("T", &mut r, read_u32).unwrap();
        r.finish().unwrap();
        assert_eq!(t[&3], 30, "the first entry wins");
        assert_eq!(dups, vec![Duplicate { table: "T", key: 3 }]);
    }

    /// A negative `PackableList` count is an empty list, not an error — the compare
    /// is signed.
    #[test]
    fn negative_list_count_is_empty() {
        for n in [-1i32, 0, i32::MIN] {
            let buf = n.to_le_bytes();
            let mut r = Reader::new(&buf);
            assert!(list(&mut r, read_u32).unwrap().is_empty(), "count {n}");
            r.finish().unwrap();
        }
    }

    #[test]
    fn list_reads_exactly_count_elements() {
        let mut w = Writer::new();
        w.i32(3);
        for v in [7u32, 8, 9] {
            w.u32(v);
        }
        let buf = w.into_inner();
        let mut r = Reader::new(&buf);
        assert_eq!(list(&mut r, read_u32).unwrap(), vec![7, 8, 9]);
        r.finish().unwrap();
    }

    #[test]
    fn undefined_header_bits_are_refused() {
        assert!(check_header_bits("T", 0x00FF, 0x00FF).is_ok());
        assert!(matches!(
            check_header_bits("T", 0x0100, 0x00FF),
            Err(ObjectError::UndefinedHeaderBits { bad: 0x0100, .. })
        ));
    }
}

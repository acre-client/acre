//! **Item DDD1 — the DAT container WRITER** (`dat/container.md` §3.6–3.12, A·R489; ADR 0014).
//!
//! A server data patch (the DDD exchange, `ui/frontend.md` §3.6.5.1b) writes retail's own
//! DAT files, and ADR 0014 has acre write the SAME files the SAME way. This module is that
//! write path — block allocation, the B-tree insert / replace / remove, the transaction
//! journal, file growth, the iteration list — built only from `dat/container.md` §3.6–3.12,
//! which states every step. A reader for the same files is `container.rs`.
//!
//! The one byte range that is a client CHOICE and not retail's is a NEW directory node's
//! unused slots: retail leaves whatever its node cache last held, acre writes zero
//! (§3.8 "acre writes them as zero"; `04-DERIVED.md`). Everything else — including the
//! moved bytes of an existing node's unused slots — is reproduced by applying the §3.8–3.9
//! moves to the on-disk bytes, so a rewritten node matches retail byte for byte.
//!
//! The writer never writes the install from a lane's own check: ADR 0014 confines any check
//! to a COPY of a DAT in a scratch folder. On the live client this path runs only at a
//! patching login, and only when `-rodat` opened the DATs read-write (`ui/prefs.md` §2.3.8
//! (c)); read-only — retail's default — refuses every save at step 1.

use crate::container::{
    Container, DatError, Entry, DATA_START, HEADER_OFFSET, HEADER_SIZE, MAGIC, NODE_SIZE,
};
use ac_types::DataId;
use std::io::{Read, Seek, SeekFrom, Write};

type Result<T> = std::result::Result<T, DatError>;

/// `SaveDataEx`'s outcome (`dat/README.md` §3.9 step 6): the DDD caller maps `Stored` and
/// `KeptNewer` to retail's save result 1 (success), and `Refused` to result 3 — which is
/// **fatal** on the frame thread (`ui/frontend.md` §3.6.5.1b (a) step 4).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SaveOutcome {
    /// The record's directory entry and data were written.
    Stored,
    /// The id was present with a strictly greater on-disk iteration; the disk entry was
    /// kept and the save reports success (§3.9 step 6).
    KeptNewer,
    /// Refused at step 1 / 4 / 6 (read-only DAT, `INVALID_DID`, a zero version+id word, a
    /// bad compressed entry, or an out-of-table flag). Result 3 → fatal for the DDD caller.
    Refused,
}

/// §3.10 transaction record at file offset 0x100. `u8 type`, `u32 magic 0x4C50`, then the
/// type's fields, all LE, **unpadded**. The clear writes the 5-byte type-0 record, so the
/// bytes past it keep the tail of the longest record since.
const TXN_OFFSET: u64 = 0x100;
const TXN_MAGIC: u32 = 0x4C50;
/// §3.4 `BTEntry` is 0x18 bytes; `NumEntries_` at 0xF8; `Entry_[]` at 0xFC; 62 `NextNode_`.
const ENTRY_SIZE: usize = 0x18;
const NUM_OFF: usize = 0xF8;
const ENTRIES_OFF: usize = 0xFC;

/// §3.4 `BTEntry` ⇄ 24 bytes (LE), as stored in a node and in the journal.
pub(crate) fn entry_to_bytes(e: &Entry) -> [u8; ENTRY_SIZE] {
    let mut b = [0u8; ENTRY_SIZE];
    b[0..4].copy_from_slice(&e.flags.to_le_bytes());
    b[4..8].copy_from_slice(&e.id.raw().to_le_bytes());
    b[8..12].copy_from_slice(&(e.offset as u32).to_le_bytes());
    b[12..16].copy_from_slice(&e.size.to_le_bytes());
    b[16..20].copy_from_slice(&(e.date as u32).to_le_bytes());
    b[20..24].copy_from_slice(&(e.iter as u32).to_le_bytes());
    b
}

fn entry_from_bytes(b: &[u8]) -> Entry {
    let u = |o: usize| u32::from_le_bytes(b[o..o + 4].try_into().expect("4 bytes"));
    Entry {
        flags: u(0),
        id: DataId::new(u(4)),
        offset: u(8) as i32,
        size: u(12),
        date: u(16) as i32,
        iter: u(20) as i32,
    }
}

/// A directory node held as its raw 0x6B4 on-disk bytes (§3.4). The writer manipulates
/// these bytes directly — shifting whole entry / child slots — so an unused slot keeps the
/// node's previous bytes exactly as the operation moved them (§3.8 "Bytes of an existing
/// node"), which is what lets a rewritten node match retail byte for byte.
struct RawNode {
    buf: Vec<u8>,
}

impl RawNode {
    fn num(&self) -> usize {
        u32::from_le_bytes(self.buf[NUM_OFF..NUM_OFF + 4].try_into().expect("4")) as usize
    }
    fn set_num(&mut self, n: usize) {
        self.buf[NUM_OFF..NUM_OFF + 4].copy_from_slice(&(n as u32).to_le_bytes());
    }
    fn child(&self, i: usize) -> i32 {
        i32::from_le_bytes(self.buf[i * 4..i * 4 + 4].try_into().expect("4"))
    }
    fn set_child(&mut self, i: usize, v: i32) {
        self.buf[i * 4..i * 4 + 4].copy_from_slice(&(v as u32).to_le_bytes());
    }
    /// §3.4: a node is a leaf iff `NextNode_[0] == 0`.
    fn is_leaf(&self) -> bool {
        self.child(0) == 0
    }
    fn entry_at(&self, i: usize) -> usize {
        ENTRIES_OFF + i * ENTRY_SIZE
    }
    fn entry_id(&self, i: usize) -> u32 {
        let o = self.entry_at(i) + 4;
        u32::from_le_bytes(self.buf[o..o + 4].try_into().expect("4"))
    }
    fn entry_bytes(&self, i: usize) -> [u8; ENTRY_SIZE] {
        let o = self.entry_at(i);
        self.buf[o..o + ENTRY_SIZE].try_into().expect("24")
    }
    fn set_entry(&mut self, i: usize, b: &[u8; ENTRY_SIZE]) {
        let o = self.entry_at(i);
        self.buf[o..o + ENTRY_SIZE].copy_from_slice(b);
    }

    /// `BTree::HasEntry` (§3.8): binary search on unsigned DataId. `Ok(i)` = present at `i`;
    /// `Err(i)` = the miss index (the first entry greater than `id`, the child to descend).
    fn find(&self, id: u32) -> std::result::Result<usize, usize> {
        let (mut lo, mut hi) = (0usize, self.num());
        while lo < hi {
            let mid = (lo + hi) / 2;
            match self.entry_id(mid).cmp(&id) {
                std::cmp::Ordering::Equal => return Ok(mid),
                std::cmp::Ordering::Less => lo = mid + 1,
                std::cmp::Ordering::Greater => hi = mid,
            }
        }
        Err(lo)
    }

    /// Leaf insert (§3.8 step 4): entries greater than the id shift up one, the new entry
    /// goes in the gap, `NumEntries_ + 1`. A whole-slot `copy_within` keeps the trailing
    /// (now-unused) slot's bytes.
    fn insert_entry(&mut self, k: usize, e: &[u8; ENTRY_SIZE]) {
        let n = self.num();
        let from = self.entry_at(k);
        let to = self.entry_at(k + 1);
        let span = (n - k) * ENTRY_SIZE;
        self.buf.copy_within(from..from + span, to);
        self.set_entry(k, e);
        self.set_num(n + 1);
    }

    /// Leaf delete (§3.9 step 2) / interior donor removal: entries `k+1..n` shift down one
    /// (the old last slot keeps its bytes), `NumEntries_ − 1`.
    fn remove_entry(&mut self, k: usize) {
        let n = self.num();
        let from = self.entry_at(k + 1);
        let to = self.entry_at(k);
        let span = (n - k - 1) * ENTRY_SIZE;
        self.buf.copy_within(from..from + span, to);
        self.set_num(n - 1);
    }

    /// A merge's parent update (§3.9 step 5): remove entry `j` AND child `j+1`, both shifting
    /// down, `NumEntries_ − 1`.
    fn remove_entry_and_right_child(&mut self, j: usize) {
        let n = self.num();
        // children j+2..n+1 -> j+1..n
        let cfrom = (j + 2) * 4;
        let cto = (j + 1) * 4;
        let cspan = (n - j) * 4;
        self.buf.copy_within(cfrom..cfrom + cspan, cto);
        self.remove_entry(j);
    }
}

impl<R: Read + Write + Seek> Container<R> {
    // ---- low-level writes (§3.6 `DiskDev::SyncWrite`) ----------------------------------

    fn write_at(&mut self, pos: u64, bytes: &[u8]) -> Result<()> {
        self.r.seek(SeekFrom::Start(pos))?;
        self.r.write_all(bytes)?;
        Ok(())
    }

    fn write_u32_at(&mut self, pos: u64, v: u32) -> Result<()> {
        self.write_at(pos, &v.to_le_bytes())
    }

    /// `CLBlockAllocator::SaveFileInfo` (§3.6): rewrite all 0x50 header bytes at 0x140. Only
    /// the five fields the write path changes are patched into the original bytes, so the
    /// `use_lru` pads and `id_vnum` stay byte-identical to the file as opened (§3.2 / §4).
    fn save_file_info(&mut self) -> Result<()> {
        let mut raw = self.header_raw;
        raw[0x08..0x0C].copy_from_slice(&self.header.file_size.to_le_bytes());
        raw[0x14..0x18].copy_from_slice(&(self.header.first_free as u32).to_le_bytes());
        raw[0x18..0x1C].copy_from_slice(&(self.header.final_free as u32).to_le_bytes());
        raw[0x1C..0x20].copy_from_slice(&(self.header.free_blocks as u32).to_le_bytes());
        raw[0x20..0x24].copy_from_slice(&(self.header.btree_root as u32).to_le_bytes());
        self.header_raw = raw;
        self.write_at(HEADER_OFFSET, &raw)
    }

    // ---- the journal (§3.10) -----------------------------------------------------------

    /// `SaveTransaction`: the record at 0x100, its own length only (≤ 0x40). Each B-tree
    /// step is bracketed `write_txn(...)` → the step's writes → [`Self::clear_txn`].
    fn write_txn(&mut self, body: &[u8]) -> Result<()> {
        debug_assert!(body.len() <= 0x40);
        self.write_at(TXN_OFFSET, body)
    }

    /// `ClearTransaction`: the 5-byte type-0 record, leaving the tail of the longest record.
    fn clear_txn(&mut self) -> Result<()> {
        let mut b = [0u8; 5];
        b[1..5].copy_from_slice(&TXN_MAGIC.to_le_bytes());
        self.write_at(TXN_OFFSET, &b)
    }

    // ---- blocks (§3.7) -----------------------------------------------------------------

    fn payload(&self) -> usize {
        self.header.block_size as usize - 4
    }

    /// `CLBlockAllocator::Store_Data(data, firstFree_)` (§3.7): a new chain from the free
    /// list's head. Each non-last block is written whole `[next][B−4 payload]`; before the
    /// last block the header is written with `firstFree_` advanced and `iFreeBlocks_`
    /// reduced, then the last block is written `[0][remaining]` — only `remaining + 4` bytes,
    /// so the rest of that block keeps whatever it held (§4's "trailing garbage"). Returns
    /// the chain start (the old `firstFree_`); `data` empty allocates nothing and returns
    /// the current `firstFree_` (§4's zero-length record).
    fn store_data(&mut self, data: &[u8]) -> Result<i32> {
        let start = self.header.first_free;
        if data.is_empty() {
            return Ok(start);
        }
        let b = self.header.block_size as usize;
        let payload = self.payload();
        let mut cur = start;
        let mut off = 0usize;
        let mut used = 0i32;
        loop {
            self.check_block_ptr(cur)?;
            let word = self.read_u32_at(cur as u64)?;
            let next = (word & 0x7FFF_FFFF) as i32;
            used += 1;
            let remaining = data.len() - off;
            if remaining > payload {
                let mut block = Vec::with_capacity(b);
                block.extend_from_slice(&(next as u32).to_le_bytes());
                block.extend_from_slice(&data[off..off + payload]);
                self.write_at(cur as u64, &block)?;
                off += payload;
                cur = next;
            } else {
                self.header.free_blocks -= used;
                self.header.first_free = next;
                self.save_file_info()?;
                let mut block = Vec::with_capacity(4 + remaining);
                block.extend_from_slice(&0u32.to_le_bytes());
                block.extend_from_slice(&data[off..off + remaining]);
                self.write_at(cur as u64, &block)?;
                return Ok(start);
            }
        }
    }

    /// `CLBlockAllocator::Update(data, start)` (§3.7), used only for directory nodes, whose
    /// size never changes — so the chain length is fixed and this walks the existing chain,
    /// rewriting each block in place (its own next link kept), the last `[0][remaining]`.
    fn update_node_bytes(&mut self, start: i32, data: &[u8]) -> Result<()> {
        let b = self.header.block_size as usize;
        let payload = self.payload();
        let mut cur = start;
        let mut off = 0usize;
        loop {
            self.check_block_ptr(cur)?;
            let word = self.read_u32_at(cur as u64)?;
            if word & 0x8000_0000 != 0 {
                return Err(DatError::FreeInUsedChain(cur));
            }
            let next = word as i32;
            let remaining = data.len() - off;
            if remaining > payload {
                let mut block = Vec::with_capacity(b);
                block.extend_from_slice(&(next as u32).to_le_bytes());
                block.extend_from_slice(&data[off..off + payload]);
                self.write_at(cur as u64, &block)?;
                off += payload;
                cur = next;
            } else {
                let mut block = Vec::with_capacity(4 + remaining);
                block.extend_from_slice(&0u32.to_le_bytes());
                block.extend_from_slice(&data[off..off + remaining]);
                self.write_at(cur as u64, &block)?;
                return Ok(());
            }
        }
    }

    /// `CLBlockAllocator::DeleteBlocks(head, …, allow_free)` (§3.7): free a chain to the free
    /// list's TAIL. Each block's word gets bit 31 set (payload untouched); the walk counts
    /// to the zero next. A block already free stops with an error unless `allow_free` (record
    /// chains free with `allow_free`, node chains without). Then the old tail's word points
    /// at `head` (with bit 31), `finalFree_` = the freed chain's last block, `iFreeBlocks_`
    /// grows by the count, header written.
    fn delete_blocks(&mut self, head: i32, allow_free: bool) -> Result<()> {
        let old_tail = self.header.final_free;
        let mut cur = head;
        let mut count = 0i32;
        loop {
            self.check_block_ptr(cur)?;
            let word = self.read_u32_at(cur as u64)?;
            if word & 0x8000_0000 != 0 && !allow_free {
                return Err(DatError::FreeInUsedChain(cur));
            }
            let next = (word & 0x7FFF_FFFF) as i32;
            self.write_u32_at(cur as u64, (next as u32) | 0x8000_0000)?;
            count += 1;
            if next == 0 {
                break; // `cur` is now the chain's last block (the new free tail)
            }
            cur = next;
        }
        self.write_u32_at(old_tail as u64, (head as u32) | 0x8000_0000)?;
        self.header.final_free = cur;
        self.header.free_blocks += count;
        self.save_file_info()?;
        Ok(())
    }

    /// `CLBlockAllocator::ExpandFile(0x100000)` (§3.7): `n = 0x100000 / B` new blocks at the
    /// old `fileSize_`, each `[(offset+B)|bit31][B−4 zeros]`; the last new block's word reset
    /// to `0x80000000`; the old free tail linked to the first new block; `fileSize_` /
    /// `finalFree_` / `iFreeBlocks_` updated, header written. `firstFree_` untouched.
    fn expand_file(&mut self) -> Result<()> {
        let b = self.header.block_size as u64;
        let n = 0x0010_0000u64 / b;
        let old_size = self.header.file_size as u64;
        let old_tail = self.header.final_free;
        let mut block = vec![0u8; b as usize];
        for k in 0..n {
            let off = old_size + k * b;
            let next = off + b;
            block[0..4].copy_from_slice(&((next as u32) | 0x8000_0000).to_le_bytes());
            for x in &mut block[4..] {
                *x = 0;
            }
            self.write_at(off, &block)?;
        }
        let last = old_size + (n - 1) * b;
        self.write_u32_at(last, 0x8000_0000)?;
        self.write_u32_at(old_tail as u64, (old_size as u32) | 0x8000_0000)?;
        self.header.free_blocks += n as i32;
        self.header.file_size = (old_size + n * b) as u32;
        self.file_size = old_size + n * b;
        self.header.final_free = last as i32;
        self.save_file_info()?;
        Ok(())
    }

    /// `DiskController::CheckRoom(size)` (§3.7): grow by 1 MiB while
    /// `iFreeBlocks_ ≤ size/(B−4) + 0x33` (the 51-block margin covers an insert's new
    /// nodes). Every DAT opens expandable (§3.6), so this always makes room.
    fn check_room(&mut self, size: u32) -> Result<()> {
        let need = size as i32 / self.payload() as i32 + 0x33;
        while self.header.free_blocks <= need {
            self.expand_file()?;
        }
        Ok(())
    }

    // ---- a node's store (§3.8) ---------------------------------------------------------

    fn read_raw_node(&mut self, off: i32) -> Result<RawNode> {
        Ok(RawNode {
            buf: self.read_object(off, NODE_SIZE)?,
        })
    }

    /// `BTree::AllocateEmptyNode` (§3.8): store a 0x6B4-byte node with `NumEntries_ = 0` and
    /// `NextNode_[0] = 0` (a leaf) at `firstFree_`. **acre writes the rest as zero** — the one
    /// byte range that is a client choice, retail leaves the cache slot's stale memory
    /// (`04-DERIVED.md`, `[DERIVED — platform]`). Returns the node's offset.
    fn allocate_empty_node(&mut self) -> Result<i32> {
        let buf = vec![0u8; NODE_SIZE as usize];
        self.store_data(&buf)
    }

    // ---- insert (§3.8) -----------------------------------------------------------------

    /// `BTree::DescendToAdd(entry, data)` (§3.8), for an id not present (`README` §3.9 step
    /// 6). Grows the root if full, splits a full child on the way down, inserts into the leaf.
    fn descend_to_add(&mut self, entry: &Entry, data: &[u8]) -> Result<()> {
        let new_id = entry.id.raw();
        // Step 1 — root growth. A full root gets a new parent; the old root becomes child 0
        // and is split. The new node + header write are NOT journaled (they precede the
        // split's record, §3.10).
        let root = self.header.btree_root;
        let mut cur = root;
        if self.read_raw_node(root)?.num() == 61 {
            let new_root = self.allocate_empty_node()?;
            let mut nr = self.read_raw_node(new_root)?;
            nr.set_child(0, root);
            nr.set_num(0);
            self.update_node_bytes(new_root, &nr.buf)?;
            self.header.btree_root = new_root;
            self.save_file_info()?;
            self.split(new_root, 0)?;
            cur = new_root;
        }
        // Step 2 — descend, splitting a full child first.
        loop {
            let node = self.read_raw_node(cur)?;
            if node.is_leaf() {
                return self.leaf_insert(cur, entry, data);
            }
            // The child index is one past the last entry whose id ≤ the new id (unsigned).
            let mut idx = 0usize;
            for e in 0..node.num() {
                if node.entry_id(e) <= new_id {
                    idx = e + 1;
                }
            }
            let child = node.child(idx);
            if self.read_raw_node(child)?.num() == 61 {
                self.split(cur, idx)?;
                // The median moved up to parent.entry[idx]; descend right if it is below the
                // new id (§3.8 step 2).
                let p = self.read_raw_node(cur)?;
                cur = if p.entry_id(idx) < new_id {
                    p.child(idx + 1)
                } else {
                    p.child(idx)
                };
            } else {
                cur = child;
            }
        }
    }

    /// `SplitNodeExec` (§3.8 step 3): split the parent's full child `s` (61 entries) into
    /// itself (entries 0–29) and a new right sibling (entries 31–60, and children 31–61 if
    /// interior), lifting entry 30 (the median) into the parent. Write order: new node,
    /// parent, child.
    fn split(&mut self, parent_off: i32, s: usize) -> Result<()> {
        let parent = self.read_raw_node(parent_off)?;
        let child_off = parent.child(s);
        let first_free_before = self.header.first_free;
        let parent_num_before = parent.num();
        // Journal type 6 SPLIT_NODE: parent offset, parent's NumEntries_, split index,
        // first-free block.
        let mut rec = Vec::with_capacity(21);
        rec.push(6u8);
        rec.extend_from_slice(&TXN_MAGIC.to_le_bytes());
        rec.extend_from_slice(&(parent_off as u32).to_le_bytes());
        rec.extend_from_slice(&(parent_num_before as u32).to_le_bytes());
        rec.extend_from_slice(&(s as u32).to_le_bytes());
        rec.extend_from_slice(&(first_free_before as u32).to_le_bytes());
        self.write_txn(&rec)?;

        let child = self.read_raw_node(child_off)?;
        let interior = !child.is_leaf();
        let median = child.entry_bytes(30);

        // New right sibling at firstFree_: entries 31..=60 -> 0..=29, children 31..=61 if
        // interior, NumEntries_ = 30.
        let sibling_off = self.allocate_empty_node()?;
        let mut sib = self.read_raw_node(sibling_off)?;
        for k in 0..30 {
            sib.set_entry(k, &child.entry_bytes(31 + k));
        }
        if interior {
            for k in 0..31 {
                sib.set_child(k, child.child(31 + k));
            }
        }
        sib.set_num(30);
        self.update_node_bytes(sibling_off, &sib.buf)?;

        // Parent: shift entries s..n-1 and children s+1..n up one; entry s = median, child
        // s+1 = sibling; NumEntries_ + 1.
        let mut p = self.read_raw_node(parent_off)?;
        let n = p.num();
        // children s+1..=n -> s+2..=n+1
        let cfrom = (s + 1) * 4;
        let cto = (s + 2) * 4;
        let cspan = (n - s) * 4;
        p.buf.copy_within(cfrom..cfrom + cspan, cto);
        // entries s..n-1 -> s+1..n
        let efrom = p.entry_at(s);
        let eto = p.entry_at(s + 1);
        let espan = (n - s) * ENTRY_SIZE;
        p.buf.copy_within(efrom..efrom + espan, eto);
        p.set_entry(s, &median);
        p.set_child(s + 1, sibling_off);
        p.set_num(n + 1);
        self.update_node_bytes(parent_off, &p.buf)?;

        // Child: keep entries 0..=29 (entries 30..=60 stay in its bytes), NumEntries_ = 30.
        let mut c = self.read_raw_node(child_off)?;
        c.set_num(30);
        self.update_node_bytes(child_off, &c.buf)?;

        self.clear_txn()
    }

    /// `InsertEntryExec` (§3.8 step 4): place the entry in the leaf with `Offset_` = the
    /// current `firstFree_` and `size_` = the data length, `NumEntries_ + 1`, THEN store the
    /// data there, THEN rewrite the leaf. Journal type 1 ADD (its `Offset_` is the leaf's
    /// node offset, not the data's).
    fn leaf_insert(&mut self, leaf_off: i32, entry: &Entry, data: &[u8]) -> Result<()> {
        let new_id = entry.id.raw();
        let mut node = self.read_raw_node(leaf_off)?;
        let num = node.num();
        let mut k = num;
        for e in 0..num {
            if node.entry_id(e) > new_id {
                k = e;
                break;
            }
        }
        let mut e = entry.clone();
        e.offset = self.header.first_free;
        e.size = data.len() as u32;

        // Journal type 1 ADD: BTEntry (Offset_ = the leaf's node offset), first-free, leaf
        // NumEntries_ before.
        let mut jentry = e.clone();
        jentry.offset = leaf_off;
        let mut rec = Vec::with_capacity(37);
        rec.push(1u8);
        rec.extend_from_slice(&TXN_MAGIC.to_le_bytes());
        rec.extend_from_slice(&entry_to_bytes(&jentry));
        rec.extend_from_slice(&(self.header.first_free as u32).to_le_bytes());
        rec.extend_from_slice(&(num as u32).to_le_bytes());
        self.write_txn(&rec)?;

        node.insert_entry(k, &entry_to_bytes(&e));
        self.store_data(data)?;
        self.update_node_bytes(leaf_off, &node.buf)?;
        self.clear_txn()
    }

    // ---- replace (§3.9) ----------------------------------------------------------------

    /// `Update_Data_Trans` (§3.9), an id already present. The entry keeps its node slot, but
    /// its data goes to a NEW chain at `firstFree_` and the OLD chain is freed to the tail.
    /// Journal type 5 UPDATE_OBJ.
    fn update_data_trans(
        &mut self,
        node_off: i32,
        idx: usize,
        old: &Entry,
        new: &Entry,
        data: &[u8],
    ) -> Result<()> {
        let old_data_off = old.offset;
        let mut e = new.clone();
        e.offset = self.header.first_free;
        e.size = data.len() as u32;

        // Journal type 5: BTEntry (Offset_ = the node's offset), first-free, 0, entry index,
        // the old data offset.
        let mut jentry = e.clone();
        jentry.offset = node_off;
        let mut rec = Vec::with_capacity(45);
        rec.push(5u8);
        rec.extend_from_slice(&TXN_MAGIC.to_le_bytes());
        rec.extend_from_slice(&entry_to_bytes(&jentry));
        rec.extend_from_slice(&(self.header.first_free as u32).to_le_bytes());
        rec.extend_from_slice(&0u32.to_le_bytes());
        rec.extend_from_slice(&(idx as u32).to_le_bytes());
        rec.extend_from_slice(&(old_data_off as u32).to_le_bytes());
        self.write_txn(&rec)?;

        self.store_data(data)?;
        let mut node = self.read_raw_node(node_off)?;
        node.set_entry(idx, &entry_to_bytes(&e));
        self.update_node_bytes(node_off, &node.buf)?;
        self.delete_blocks(old_data_off, true)?;
        self.clear_txn()
    }

    // ---- remove (§3.9) -----------------------------------------------------------------

    /// `BTree::Remove(id) → Delete(id, root)` (§3.9), called only after a lookup found `id`.
    /// Returns `true` when the id was removed. Reproduces retail's **root-collapse refusal**:
    /// a merge that empties the root makes this `Remove` return `false` and leaves the id in
    /// the new root; a second delete removes it.
    fn remove(&mut self, id: u32) -> Result<bool> {
        let mut cur = self.header.btree_root;
        loop {
            let node = self.read_raw_node(cur)?;
            match node.find(id) {
                Ok(k) => {
                    if node.is_leaf() {
                        self.delete_leaf(cur, k)?;
                        return Ok(true);
                    }
                    return self.delete_internal(cur, k, id);
                }
                Err(i) => {
                    if node.is_leaf() {
                        return Ok(false);
                    }
                    let child = node.child(i);
                    if self.read_raw_node(child)?.num() == 30 {
                        match self.fix_child(cur, i)? {
                            FixResult::Collapsed => return Ok(false),
                            FixResult::Continue(off) => cur = off,
                        }
                    } else {
                        cur = child;
                    }
                }
            }
        }
    }

    /// §3.9 step 1 fix-ups, in order: rotate from a fat left sibling, else from a fat right
    /// sibling, else merge with the right sibling, else merge with the left and continue in
    /// it. Returns where to continue, or `Collapsed` if the merge emptied the root.
    fn fix_child(&mut self, parent_off: i32, i: usize) -> Result<FixResult> {
        let parent = self.read_raw_node(parent_off)?;
        let n = parent.num();
        // (a) left sibling fat
        if i > 0 && self.read_raw_node(parent.child(i - 1))?.num() > 30 {
            self.rotate_from_left(parent_off, i)?;
            return Ok(FixResult::Continue(
                self.read_raw_node(parent_off)?.child(i),
            ));
        }
        // (b) right sibling fat
        if i < n && self.read_raw_node(parent.child(i + 1))?.num() > 30 {
            self.rotate_from_right(parent_off, i)?;
            return Ok(FixResult::Continue(
                self.read_raw_node(parent_off)?.child(i),
            ));
        }
        // (c) merge with the right sibling
        if i < n {
            let left = parent.child(i);
            let right = parent.child(i + 1);
            if self.merge(parent_off, left, right, i)? {
                return Ok(FixResult::Collapsed);
            }
            return Ok(FixResult::Continue(left));
        }
        // (d) merge with the left sibling, continue in it
        let left = parent.child(i - 1);
        let right = parent.child(i);
        if self.merge(parent_off, left, right, i - 1)? {
            return Ok(FixResult::Collapsed);
        }
        Ok(FixResult::Continue(left))
    }

    /// `DeleteLeafExec` (§3.9 step 2): free the record's chain (tail), remove entry `k`,
    /// rewrite the leaf. Journal type 2 DELETE_LEAF.
    fn delete_leaf(&mut self, leaf_off: i32, k: usize) -> Result<()> {
        let node = self.read_raw_node(leaf_off)?;
        let e = entry_from_bytes(&node.entry_bytes(k));
        let mut rec = Vec::with_capacity(17);
        rec.push(2u8);
        rec.extend_from_slice(&TXN_MAGIC.to_le_bytes());
        rec.extend_from_slice(&e.id.raw().to_le_bytes());
        rec.extend_from_slice(&(leaf_off as u32).to_le_bytes());
        rec.extend_from_slice(&(k as u32).to_le_bytes());
        self.write_txn(&rec)?;

        self.delete_blocks(e.offset, true)?;
        let mut n = node;
        n.remove_entry(k);
        self.update_node_bytes(leaf_off, &n.buf)?;
        self.clear_txn()
    }

    /// `DeleteInternalExec` (§3.9 step 3): donate the predecessor (fat left child) or the
    /// successor (fat right child) into slot `k`; if both children hold 30, merge them around
    /// entry `k` and repeat the delete from the merged node.
    fn delete_internal(&mut self, node_off: i32, k: usize, id: u32) -> Result<bool> {
        let node = self.read_raw_node(node_off)?;
        let left = node.child(k);
        let right = node.child(k + 1);
        let left_num = self.read_raw_node(left)?.num();
        if left_num > 30 {
            let (donor, leaf_off, donor_idx) = self.descend_to_predecessor(left)?;
            self.delete_internal_trans(node_off, k, id, &donor, leaf_off, donor_idx)?;
            return Ok(true);
        }
        let right_num = self.read_raw_node(right)?.num();
        if right_num > 30 {
            let (donor, leaf_off, donor_idx) = self.descend_to_successor(right)?;
            self.delete_internal_trans(node_off, k, id, &donor, leaf_off, donor_idx)?;
            return Ok(true);
        }
        // Both children hold 30: merge around entry k, then repeat the delete from the merged
        // node (which now holds the id as its entry 30).
        if self.merge(node_off, left, right, k)? {
            return Ok(false); // root collapsed — the quirk
        }
        self.remove_from(left, id)
    }

    /// The write side of `DeleteInternalExec`: free the target's chain, copy the donor into
    /// slot `k` (node rewritten), remove the donor from its leaf (rewritten). Journal type 3.
    fn delete_internal_trans(
        &mut self,
        node_off: i32,
        k: usize,
        target_id: u32,
        donor: &Entry,
        donor_leaf: i32,
        donor_idx: usize,
    ) -> Result<()> {
        let node = self.read_raw_node(node_off)?;
        let target = entry_from_bytes(&node.entry_bytes(k));
        let mut rec = Vec::with_capacity(29);
        rec.push(3u8);
        rec.extend_from_slice(&TXN_MAGIC.to_le_bytes());
        rec.extend_from_slice(&target_id.to_le_bytes());
        rec.extend_from_slice(&donor.id.raw().to_le_bytes());
        rec.extend_from_slice(&(node_off as u32).to_le_bytes());
        rec.extend_from_slice(&(donor_leaf as u32).to_le_bytes());
        rec.extend_from_slice(&(k as u32).to_le_bytes());
        rec.extend_from_slice(&(donor_idx as u32).to_le_bytes());
        self.write_txn(&rec)?;

        self.delete_blocks(target.offset, true)?;
        let mut n = self.read_raw_node(node_off)?;
        n.set_entry(k, &entry_to_bytes(donor));
        self.update_node_bytes(node_off, &n.buf)?;
        let mut leaf = self.read_raw_node(donor_leaf)?;
        leaf.remove_entry(donor_idx);
        self.update_node_bytes(donor_leaf, &leaf.buf)?;
        self.clear_txn()
    }

    /// Descend to the rightmost leaf under `start`, fixing a thin rightmost child on the way
    /// (rotate from the left sibling, else merge with it). Returns the predecessor entry (the
    /// leaf's last) with its leaf offset and index. Never touches the root — no collapse.
    fn descend_to_predecessor(&mut self, start: i32) -> Result<(Entry, i32, usize)> {
        let mut cur = start;
        loop {
            let node = self.read_raw_node(cur)?;
            if node.is_leaf() {
                let i = node.num() - 1;
                return Ok((entry_from_bytes(&node.entry_bytes(i)), cur, i));
            }
            let i = node.num(); // rightmost child
            if self.read_raw_node(node.child(i))?.num() == 30 {
                if self.read_raw_node(node.child(i - 1))?.num() > 30 {
                    self.rotate_from_left(cur, i)?;
                    cur = self.read_raw_node(cur)?.child(i);
                } else {
                    let left = node.child(i - 1);
                    let right = node.child(i);
                    self.merge(cur, left, right, i - 1)?;
                    cur = left;
                }
            } else {
                cur = node.child(i);
            }
        }
    }

    /// Descend to the leftmost leaf under `start`, fixing a thin leftmost child (rotate from
    /// the right sibling, else merge with it). Returns the successor entry (the leaf's first).
    fn descend_to_successor(&mut self, start: i32) -> Result<(Entry, i32, usize)> {
        let mut cur = start;
        loop {
            let node = self.read_raw_node(cur)?;
            if node.is_leaf() {
                return Ok((entry_from_bytes(&node.entry_bytes(0)), cur, 0));
            }
            if self.read_raw_node(node.child(0))?.num() == 30 {
                if self.read_raw_node(node.child(1))?.num() > 30 {
                    self.rotate_from_right(cur, 0)?;
                    cur = self.read_raw_node(cur)?.child(0);
                } else {
                    let left = node.child(0);
                    let right = node.child(1);
                    self.merge(cur, left, right, 0)?;
                    cur = left;
                }
            } else {
                cur = node.child(0);
            }
        }
    }

    /// `remove` restarted from an arbitrary node (used to repeat a delete after a merge).
    fn remove_from(&mut self, start: i32, id: u32) -> Result<bool> {
        let mut cur = start;
        loop {
            let node = self.read_raw_node(cur)?;
            match node.find(id) {
                Ok(k) => {
                    if node.is_leaf() {
                        self.delete_leaf(cur, k)?;
                        return Ok(true);
                    }
                    return self.delete_internal(cur, k, id);
                }
                Err(i) => {
                    if node.is_leaf() {
                        return Ok(false);
                    }
                    let child = node.child(i);
                    if self.read_raw_node(child)?.num() == 30 {
                        match self.fix_child(cur, i)? {
                            FixResult::Collapsed => return Ok(false),
                            FixResult::Continue(off) => cur = off,
                        }
                    } else {
                        cur = child;
                    }
                }
            }
        }
    }

    /// `RotateEntryExec` from the RIGHT (§3.9 step 4): the right sibling `S` lends its first
    /// entry and first child; the parent separator at `i` drops into `C` as its entry 30 (and
    /// `C.NextNode_[31]` = `S`'s old child 0, written even in a leaf); `S`'s old entry 0
    /// becomes the parent's entry `i`. Write order: C, P, S.
    fn rotate_from_right(&mut self, parent_off: i32, i: usize) -> Result<()> {
        let parent = self.read_raw_node(parent_off)?;
        let c_off = parent.child(i);
        let s_off = parent.child(i + 1);
        let c = self.read_raw_node(c_off)?;
        let s = self.read_raw_node(s_off)?;
        self.write_rotate_txn(parent_off, i, c.num(), s.num(), false)?;

        let mut c = c;
        c.set_entry(30, &parent.entry_bytes(i));
        c.set_child(31, s.child(0));
        c.set_num(31);
        self.update_node_bytes(c_off, &c.buf)?;

        let mut p = self.read_raw_node(parent_off)?;
        p.set_entry(i, &s.entry_bytes(0));
        self.update_node_bytes(parent_off, &p.buf)?;

        let mut s = self.read_raw_node(s_off)?;
        let sn = s.num();
        // entries 1..sn -> 0..sn-1
        let efrom = s.entry_at(1);
        let eto = s.entry_at(0);
        s.buf.copy_within(efrom..efrom + (sn - 1) * ENTRY_SIZE, eto);
        // children 1..=sn -> 0..=sn-1
        s.buf.copy_within(4..4 + sn * 4, 0);
        s.set_num(sn - 1);
        self.update_node_bytes(s_off, &s.buf)?;
        self.clear_txn()
    }

    /// `RotateEntryExec` from the LEFT (§3.9 step 4) via `AddLeast`: the left sibling `S`
    /// lends its last entry and last child; the parent separator at `i−1` drops into `C` at
    /// entry 0 (entries 0–29 shift up as one 0x2D0-byte block, children 0–30 as one 0x7C-byte
    /// block, `C.NextNode_[0]` = `S`'s old last child); `S`'s old last entry becomes the
    /// parent's entry `i−1`. Write order: C, P, S.
    fn rotate_from_left(&mut self, parent_off: i32, i: usize) -> Result<()> {
        let parent = self.read_raw_node(parent_off)?;
        let c_off = parent.child(i);
        let s_off = parent.child(i - 1);
        let c = self.read_raw_node(c_off)?;
        let s = self.read_raw_node(s_off)?;
        let interior = !c.is_leaf();
        self.write_rotate_txn(parent_off, i, c.num(), s.num(), true)?;

        let mut c = c;
        // AddLeast: entries 0..=29 -> 1..=30 (0x2D0 bytes), entry 0 = separator.
        let e0 = c.entry_at(0);
        let e1 = c.entry_at(1);
        c.buf.copy_within(e0..e0 + 30 * ENTRY_SIZE, e1);
        c.set_entry(0, &parent.entry_bytes(i - 1));
        if interior {
            // children 0..=30 -> 1..=31 (0x7C bytes), child 0 = S's old last child.
            c.buf.copy_within(0..31 * 4, 4);
        }
        let sn = s.num();
        c.set_child(0, if interior { s.child(sn) } else { 0 });
        c.set_num(31);
        self.update_node_bytes(c_off, &c.buf)?;

        let mut p = self.read_raw_node(parent_off)?;
        p.set_entry(i - 1, &s.entry_bytes(sn - 1));
        self.update_node_bytes(parent_off, &p.buf)?;

        let mut s = self.read_raw_node(s_off)?;
        s.set_num(sn - 1);
        self.update_node_bytes(s_off, &s.buf)?;
        self.clear_txn()
    }

    /// Journal type 7 ROTATE (§3.10): parent offset, the parent's entry id at the child
    /// index, child index, child's / sibling's `NumEntries_`, `u8` left-sibling flag. The
    /// flag's one byte and the record's recovery fields are `[DERIVED]` (§3.10 / §5: no
    /// retail file's tail holds a rotate).
    fn write_rotate_txn(
        &mut self,
        parent_off: i32,
        i: usize,
        child_num: usize,
        sibling_num: usize,
        left: bool,
    ) -> Result<()> {
        let parent = self.read_raw_node(parent_off)?;
        let ent = i.min(parent.num().saturating_sub(1));
        let eid = if parent.num() == 0 {
            0
        } else {
            parent.entry_id(ent)
        };
        let mut rec = Vec::with_capacity(26);
        rec.push(7u8);
        rec.extend_from_slice(&TXN_MAGIC.to_le_bytes());
        rec.extend_from_slice(&(parent_off as u32).to_le_bytes());
        rec.extend_from_slice(&eid.to_le_bytes());
        rec.extend_from_slice(&(i as u32).to_le_bytes());
        rec.extend_from_slice(&(child_num as u32).to_le_bytes());
        rec.extend_from_slice(&(sibling_num as u32).to_le_bytes());
        rec.push(u8::from(left));
        self.write_txn(&rec)
    }

    /// `MergeNodesExec` (§3.9 step 5): fold the right node `R` and the separator `X.entry[j]`
    /// into the left node `L` (30 + 1 + 30 = 61), remove entry `j` and child `j+1` from `X`,
    /// free `R`'s node chain. If `X` is the root and is now empty, `L` becomes the root (the
    /// tree loses a level). Returns `true` on that root collapse. Write order: L, free R, X.
    fn merge(&mut self, x_off: i32, l_off: i32, r_off: i32, j: usize) -> Result<bool> {
        let x = self.read_raw_node(x_off)?;
        let r = self.read_raw_node(r_off)?;
        let sep = x.entry_bytes(j);
        let x_num_before = x.num();

        // Journal type 4 MERGE_NODES: parent offset, left offset, right offset, separator
        // index, parent's NumEntries_.
        let mut rec = Vec::with_capacity(25);
        rec.push(4u8);
        rec.extend_from_slice(&TXN_MAGIC.to_le_bytes());
        rec.extend_from_slice(&(x_off as u32).to_le_bytes());
        rec.extend_from_slice(&(l_off as u32).to_le_bytes());
        rec.extend_from_slice(&(r_off as u32).to_le_bytes());
        rec.extend_from_slice(&(j as u32).to_le_bytes());
        rec.extend_from_slice(&(x_num_before as u32).to_le_bytes());
        self.write_txn(&rec)?;

        // L: NextNode_[31] = 0, Entry_[30] = separator, then R's entries -> 31.., R's children
        // -> 31.., NumEntries_ = 31 + R.NumEntries_.
        let mut l = self.read_raw_node(l_off)?;
        let r_num = r.num();
        l.set_child(31, 0);
        l.set_entry(30, &sep);
        for k in 0..r_num {
            l.set_entry(31 + k, &r.entry_bytes(k));
        }
        for k in 0..=r_num {
            l.set_child(31 + k, r.child(k));
        }
        l.set_num(31 + r_num);
        self.update_node_bytes(l_off, &l.buf)?;

        // Free R's node chain (allow_free false — a node chain).
        self.delete_blocks(r_off, false)?;

        // X: remove entry j and child j+1.
        let mut x = self.read_raw_node(x_off)?;
        x.remove_entry_and_right_child(j);
        if x_off == self.header.btree_root && x.num() == 0 {
            // Root collapse: L becomes the root, the old root's node chain freed.
            self.header.btree_root = l_off;
            self.save_file_info()?;
            self.delete_blocks(x_off, false)?;
            self.clear_txn()?;
            return Ok(true);
        }
        self.update_node_bytes(x_off, &x.buf)?;
        self.clear_txn()?;
        Ok(false)
    }

    // ---- directory lookup for the writer (fresh reads, §3.5) ---------------------------

    /// Find an id's entry and where it lives, reading nodes straight from disk (the writer
    /// does not trust the read cache mid-mutation). `None` on a miss.
    fn find_entry(&mut self, id: u32) -> Result<Option<(Entry, i32, usize)>> {
        if id == 0 {
            return Ok(None);
        }
        let mut cur = self.header.btree_root;
        loop {
            let node = self.read_raw_node(cur)?;
            match node.find(id) {
                Ok(i) => return Ok(Some((entry_from_bytes(&node.entry_bytes(i)), cur, i))),
                Err(i) => {
                    if node.is_leaf() {
                        return Ok(None);
                    }
                    cur = node.child(i);
                }
            }
        }
    }

    /// `Get_Id_List_Range(lo, hi)` (§3.9): an ascending in-order walk collecting every id in
    /// `[lo, hi]`, pruning a node once an entry exceeds `hi`.
    fn id_list_range(&mut self, lo: u32, hi: u32) -> Result<Vec<u32>> {
        let mut out = Vec::new();
        let root = self.header.btree_root;
        self.collect_range(root, lo, hi, &mut out, 0)?;
        Ok(out)
    }

    fn collect_range(
        &mut self,
        off: i32,
        lo: u32,
        hi: u32,
        out: &mut Vec<u32>,
        depth: u32,
    ) -> Result<()> {
        if depth > 64 {
            return Err(DatError::TooDeep);
        }
        let node = self.read_raw_node(off)?;
        let leaf = node.is_leaf();
        let start = match node.find(lo) {
            Ok(i) => i,
            Err(i) => i,
        };
        for i in start..node.num() {
            if !leaf {
                self.collect_range(node.child(i), lo, hi, out, depth + 1)?;
            }
            let eid = node.entry_id(i);
            if eid > hi {
                return Ok(());
            }
            out.push(eid);
        }
        if !leaf {
            self.collect_range(node.child(node.num()), lo, hi, out, depth + 1)?;
        }
        Ok(())
    }

    // ---- the public write operations (`dat/README.md` §3.9) ----------------------------

    /// `DiskController::SaveDataEx(entry, data, flags)` (`dat/README.md` §3.9 steps 1–6,
    /// §3.7 CheckRoom). Stores a record's directory entry and data, or keeps the disk entry
    /// when its iteration is higher. `read_only` is the controller's +5 byte (retail's
    /// read-only default, `ui/prefs.md` §2.3.8 (c)); when set the save refuses untouched.
    /// `now_unix` stamps a zero date (`Timer::get_real_time`). The DDD path passes flags 1
    /// (uncompressed) or 12 (compressed → decompress-then-store: item COMP1, `Decompress` =
    /// [`crate::compression::decompress`], a failure refuses). Flag 2 (`AttemptToCompress`,
    /// [`Self::save_and_compress_data`]) and flag 3 ([`Self::save_pre_compressed_data`]) have
    /// no named caller (item COMP2).
    pub fn save_data_ex(
        &mut self,
        entry: &Entry,
        data: &[u8],
        flags: u32,
        read_only: bool,
        now_unix: i64,
    ) -> Result<SaveOutcome> {
        // Step 1 — refusals.
        if read_only || entry.id.raw() == 0 {
            return Ok(SaveOutcome::Refused);
        }
        let version = (entry.flags >> 16) & 0xFFFF;
        let dword_at_2 = version | ((entry.id.raw() & 0xFFFF) << 16);
        if dword_at_2 == 0 {
            return Ok(SaveOutcome::Refused);
        }
        // Step 2 — clear the compressed bit; stamp a zero date.
        let mut e = entry.clone();
        e.flags &= !1u32;
        if e.date == 0 {
            e.date = now_unix as i32;
        }
        // Step 3 — the five-slot flags jump table (flags & 7).
        let stored: Vec<u8> = match flags & 7 {
            1 | 5 => data.to_vec(),
            3 => {
                e.flags |= 1;
                data.to_vec()
            }
            // Item COMP2 — `AttemptToCompress` (`dat/compression.md` §3.2 writer side): success
            // sets the compressed bit, failure stores the original.
            2 => match crate::compression::attempt_to_compress(data) {
                Some(compressed) => {
                    e.flags |= 1;
                    compressed
                }
                None => data.to_vec(),
            },
            // Item COMP1 — `Decompress` (`dat/compression.md` §3.2); a failure refuses. The
            // result is stored with the compressed bit clear (step 2). Flag 8's copy-back of
            // the decompressed pack to the caller has no reader here (the DDD caller drops it).
            4 => match crate::compression::decompress(data) {
                Ok(record) => record,
                Err(_) => return Ok(SaveOutcome::Refused),
            },
            _ => return Ok(SaveOutcome::Refused),
        };
        // Step 4 — size; a compressed entry's validity.
        e.size = stored.len() as u32;
        if e.comp() {
            if e.size < 16 {
                return Ok(SaveOutcome::Refused);
            }
            let u = u32::from_le_bytes(stored[0..4].try_into().expect("4"));
            if u < e.size {
                return Ok(SaveOutcome::Refused);
            }
        }
        // Step 5 — grow first (§3.7).
        self.check_room(e.size)?;
        // Step 6 — insert / keep-newer / replace.
        let outcome = match self.find_entry(e.id.raw())? {
            None => {
                self.descend_to_add(&e, &stored)?;
                SaveOutcome::Stored
            }
            Some((disk, node_off, idx)) => {
                if e.iter != 0 && disk.iter > e.iter {
                    SaveOutcome::KeptNewer
                } else {
                    self.update_data_trans(node_off, idx, &disk, &e, &stored)?;
                    SaveOutcome::Stored
                }
            }
        };
        self.invalidate_node_cache();
        Ok(outcome)
    }

    /// `DiskController::SaveAndCompressData` (`dat/compression.md` §2): `SaveDataEx` mode 2 —
    /// compress if it fits, else store the record raw (item COMP2).
    pub fn save_and_compress_data(
        &mut self,
        entry: &Entry,
        data: &[u8],
        read_only: bool,
        now_unix: i64,
    ) -> Result<SaveOutcome> {
        self.save_data_ex(entry, data, 2, read_only, now_unix)
    }

    /// `DiskController::SavePreCompressedData` (`dat/compression.md` §2): `SaveDataEx` mode 3 —
    /// `data` is already compressed stored bytes (§3.2's header + stream); `comp_` is set and the
    /// step-4 validity check applies (item COMP2).
    pub fn save_pre_compressed_data(
        &mut self,
        entry: &Entry,
        data: &[u8],
        read_only: bool,
        now_unix: i64,
    ) -> Result<SaveOutcome> {
        self.save_data_ex(entry, data, 3, read_only, now_unix)
    }

    /// `DiskController::DeleteData(id, iteration)` (`dat/README.md` §3.9): remove the entry
    /// when it exists and the iteration argument is 0 or not below the entry's — the DDD
    /// purge passes 0, so the entry goes whatever its iteration. Returns whether it was
    /// removed (the root-collapse quirk can leave it; a retry removes it).
    pub fn delete_data(&mut self, id: u32, iteration: i32, read_only: bool) -> Result<bool> {
        if read_only {
            return Ok(false);
        }
        let removed = match self.find_entry(id)? {
            Some((entry, _, _)) if iteration == 0 || iteration >= entry.iter => self.remove(id)?,
            _ => false,
        };
        self.invalidate_node_cache();
        Ok(removed)
    }

    /// `DiskController::DeleteDataByMask(id, mask)` (`dat/README.md` §3.9): the DDD type-1
    /// purge, `mask = 0xFFFF0000`. Mask 0 does nothing; a contiguous-high-ones mask lists the
    /// B-tree id range `[id & mask, (id & mask) | ~mask]`, otherwise every id; each listed id
    /// with `(listed & mask) == (id & mask)` is deleted by `DeleteData(listed, 0)`, in
    /// ascending order, the tree restructuring between them. Returns whether anything went.
    pub fn delete_data_by_mask(&mut self, id: u32, mask: u32, read_only: bool) -> Result<bool> {
        if read_only {
            return Ok(false);
        }
        if mask == 0 {
            return Ok(true);
        }
        let inv = !mask;
        let contiguous_high = inv == 0 || (inv & inv.wrapping_add(1)) == 0;
        let (lo, hi) = if contiguous_high {
            (id & mask, (id & mask) | !mask)
        } else {
            (0, u32::MAX)
        };
        let ids = self.id_list_range(lo, hi)?;
        let mut any = false;
        for listed in ids {
            if (listed & mask) == (id & mask) && self.delete_data(listed, 0, false)? {
                any = true;
            }
        }
        Ok(any)
    }

    /// `SaveIterationList` (§3.9 / §3.12): read record `0xFFFF0001` (the DAT's iteration set),
    /// add `iteration`, re-pack (`CMostlyConsecutiveIntSet`, §3.12), and store it back under
    /// `0xFFFF0001` with `SaveData` flags 1 (version 1, iteration 1, date = now). The add
    /// happens only when a record's downloads are all saved (`ui/frontend.md` §3.6.5.1b).
    pub fn save_iteration_list(
        &mut self,
        iteration: u32,
        read_only: bool,
        now_unix: i64,
    ) -> Result<SaveOutcome> {
        let il_id = DataId::new(0xFFFF_0001);
        let mut values = match self.find_entry(il_id.raw())? {
            Some((entry, _, _)) => decode_iteration_values(&self.read(&entry)?),
            None => Vec::new(),
        };
        values.push(iteration);
        let packed = pack_iteration_set(&values);
        let entry = Entry {
            flags: 0x0001_0000, // version 1 in the top 16 bits, comp clear
            id: il_id,
            offset: 0,
            size: 0,
            date: now_unix as i32,
            iter: 1,
        };
        self.save_data_ex(&entry, &packed, 1, read_only, now_unix)
    }

    /// Drop the shared read cache after a write op so a later read re-parses the moved bytes
    /// (the bytes a read returns are unchanged; only the read cost is, `[DERIVED — platform]`).
    fn invalidate_node_cache(&mut self) {
        let nodes = self.nodes.clone();
        let mut cache = nodes
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        cache.clear();
    }
}

enum FixResult {
    Continue(i32),
    Collapsed,
}

/// §3.12: the DAT's iteration set as `CMostlyConsecutiveIntSet`. `u32 count` (the number of
/// values), then runs of **three or more** consecutive values as `i32 −length, i32 first`;
/// anything else as singles (`u32 value & 0x7FFFFFFF`; a run of two is two singles).
pub(crate) fn pack_iteration_set(values: &[u32]) -> Vec<u8> {
    let mut v = values.to_vec();
    v.sort_unstable();
    v.dedup();
    let mut out = Vec::new();
    out.extend_from_slice(&(v.len() as u32).to_le_bytes());
    let mut i = 0usize;
    while i < v.len() {
        let mut j = i + 1;
        while j < v.len() && v[j] == v[j - 1] + 1 {
            j += 1;
        }
        let run = j - i;
        if run >= 3 {
            out.extend_from_slice(&(-(run as i64) as i32).to_le_bytes());
            out.extend_from_slice(&(v[i] as i32).to_le_bytes());
            i = j;
        } else {
            out.extend_from_slice(&(v[i] & 0x7FFF_FFFF).to_le_bytes());
            i += 1;
        }
    }
    out
}

/// Read §3.12's packing back to the value list (the inverse of [`pack_iteration_set`]): a
/// negative word is a run (`−len`, `first`), a non-negative word a single (bit 30 sign-
/// extended into bit 31). Stops at `count` values; a malformed stream yields what it parsed.
fn decode_iteration_values(bytes: &[u8]) -> Vec<u32> {
    if bytes.len() < 4 {
        return Vec::new();
    }
    let count = u32::from_le_bytes(bytes[0..4].try_into().expect("4")) as usize;
    let mut out = Vec::with_capacity(count);
    let mut pos = 4usize;
    while out.len() < count && pos + 4 <= bytes.len() {
        let w = i32::from_le_bytes(bytes[pos..pos + 4].try_into().expect("4"));
        pos += 4;
        if w < 0 {
            if pos + 4 > bytes.len() {
                break;
            }
            let first = i32::from_le_bytes(bytes[pos..pos + 4].try_into().expect("4"));
            pos += 4;
            let len = (-(w as i64)) as u32;
            for k in 0..len {
                out.push(first as u32 + k);
            }
        } else {
            let mut val = w as u32;
            if val & 0x4000_0000 != 0 {
                val |= 0x8000_0000;
            }
            out.push(val);
        }
    }
    out
}

const _: () = {
    // Keep the shared constants referenced so a refactor that drops one from the reader is
    // caught here too (the writer's offsets are the reader's).
    assert!(DATA_START == 0x400 && HEADER_OFFSET == 0x140 && HEADER_SIZE == 0x50);
    assert!(MAGIC == 0x0000_5442 && NODE_SIZE == 0x6B4);
};

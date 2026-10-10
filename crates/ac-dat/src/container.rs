//! The DAT container: file header, block chains, BTree directory.
//!
//! Implemented from `specs/dat/container.md` (§ references below are to that spec).
//! This is a reader for well-formed retail DATs: the corruption checks here are the
//! ones the spec states a reader must make; hardening beyond them is future work.
//!
//! Record contents are opaque here — no interpretation (§3.5). `read` is retail's
//! `LoadData` (`dat/compression.md` §3.1): the stored bytes, and for an entry with the
//! `comp_` bit set those bytes inflated into the record (item COMP1, [`crate::compression`]);
//! `read_object` is the raw chain read under it.

use ac_types::DataId;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, Weak};

/// §3.1: first block at 0x400; everything below is header/reserved regions.
pub(crate) const DATA_START: u64 = 0x400;
/// §3.2: `DiskFileInfo_t`, 0x50 bytes at file offset 0x140.
pub(crate) const HEADER_OFFSET: u64 = 0x140;
pub(crate) const HEADER_SIZE: usize = 0x50;
/// §3.2: `magic_` — "BT\0\0".
pub(crate) const MAGIC: u32 = 0x0000_5442;
/// §3.4: a directory node is one 0x6B4-byte object stored in a block chain.
pub const NODE_SIZE: u32 = 0x6B4;
/// §3.4: 0..=61 entries per node; the client rejects `NumEntries_ >= 0x3E`.
pub(crate) const MAX_ENTRIES: usize = 61;
/// Retail trees are depth ≤ 3 (root = depth 0, §3.4). Anything past this bound is a
/// cycle or corruption, not a plausible directory; it exists so a corrupt chain
/// cannot walk forever.
const MAX_DEPTH: u32 = 64;

#[derive(Debug, thiserror::Error)]
pub enum DatError {
    #[error("io: {0}")]
    Io(#[from] std::io::Error),
    #[error("bad magic 0x{0:08X}, want 0x00005442 (§3.2)")]
    BadMagic(u32),
    #[error(
        "header fileSize_ 0x{header:X} != on-disk size 0x{actual:X} -- truncated or damaged (§4)"
    )]
    SizeMismatch { header: u32, actual: u64 },
    #[error(
        "iBlockSize_ 0x{0:X} unusable -- a block must hold its 4-byte next pointer and payload"
    )]
    BadBlockSize(i32),
    #[error("btreeRoot_ == 0 -- reject (§3.4)")]
    NoRoot,
    #[error("block pointer 0x{0:X} outside the data region")]
    OutOfBounds(i32),
    #[error("block pointer 0x{0:X} not on the block grid")]
    Misaligned(i32),
    #[error(
        "used chain walked into the free list at 0x{0:X} (bit 31 set) -- stop, never mask (§3.3)"
    )]
    FreeInUsedChain(i32),
    #[error("chain ended 0x{missing:X} bytes short of size 0x{size:X} (§3.3)")]
    ChainTooShort { size: u32, missing: u32 },
    #[error("free chain link at 0x{0:X} lacks the free bit (§3.3)")]
    NotFree(i32),
    #[error("free chain longer than the data region -- cycle")]
    FreeChainCycle,
    #[error("node NumEntries_ {0} outside 0..=61 (§3.4)")]
    BadEntryCount(i32),
    #[error("directory deeper than {MAX_DEPTH} levels -- cycle or corruption")]
    TooDeep,
    /// **Item COMP1** — a `comp_ == 1` record that `Decompress` rejects (`dat/compression.md`
    /// §3.2 / §4): every such failure fails the load.
    #[error("compressed record rejected: {what} (stored size 0x{size:X}, compression.md §3.2)")]
    BadCompressed { what: &'static str, size: u32 },
}

type Result<T> = std::result::Result<T, DatError>;

/// §3.2 `DiskFileInfo_t`. Field names keep the PDB names minus decoration.
#[derive(Debug, Clone)]
pub struct DiskFileInfo {
    pub magic: u32,
    /// Block size in bytes, including the 4-byte next pointer. 0x400 for portal/local,
    /// 0x100 for cell — never hardcode it (§4).
    pub block_size: i32,
    pub file_size: u32,
    /// `DATFILE_TYPE`: 1 = portal, 2 = cell, 3 = local.
    pub data_set: u32,
    /// Subset id; the 2013 highres file carries the FourCC "HiFi" here.
    pub data_subset: u32,
    pub first_free: i32,
    pub final_free: i32,
    pub free_blocks: i32,
    pub btree_root: i32,
    pub young_lru: i32,
    pub old_lru: i32,
    /// Low byte of the on-disk C++ bool at 0x2C. Its 3 padding bytes are uninitialized
    /// heap garbage on disk (§4) and are deliberately not represented.
    pub use_lru: u8,
    pub master_map_id: DataId,
    pub eng_pack_vnum: i32,
    pub game_pack_vnum: i32,
    /// `DatIDStamp`, kept as raw bytes: the GUID sub-field split is DERIVED-only in the
    /// spec, and nothing in the read path consumes it.
    pub id_vnum: [u8; 0x14],
}

/// §3.4 `BTEntry`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    /// Raw first word: bit 0 `comp_`, bits 1–15 `resv_`, bits 16–31 `ver_`.
    pub flags: u32,
    pub id: DataId,
    /// File offset of the object's first block.
    pub offset: i32,
    /// Stored size in bytes (compressed size when `comp()` — §3.4).
    pub size: u32,
    pub date: i32,
    pub iter: i32,
}

impl Entry {
    pub fn comp(&self) -> bool {
        self.flags & 1 != 0
    }
    pub fn ver(&self) -> u16 {
        (self.flags >> 16) as u16
    }
}

/// §3.4 `BTNode`, parsed: `entries` holds the `NumEntries_` valid ones; `children`
/// keeps all 62 slots — only `entries.len() + 1` are meaningful, and only on interior
/// nodes.
#[derive(Debug, Clone)]
pub struct Node {
    pub children: [i32; 62],
    pub entries: Vec<Entry>,
}

impl Node {
    /// §3.4: a node is a leaf iff `NextNode_[0] == 0`.
    pub fn is_leaf(&self) -> bool {
        self.children[0] == 0
    }
}

pub struct Container<R> {
    pub(crate) r: R,
    pub(crate) header: DiskFileInfo,
    /// The 0x50 header bytes exactly as read (§3.2). The writer (item DDD1) rewrites the
    /// header by patching only the five fields the write path changes into a copy of these
    /// bytes (`container_write.rs` `save_file_info`), so the `use_lru` pad garbage (0xCD,
    /// §4) and `id_vnum` stay byte-for-byte — retail rewrites its in-memory struct, pads
    /// and all.
    pub(crate) header_raw: [u8; HEADER_SIZE],
    /// On-disk size; equals `header.file_size` after `open`'s check. The writer
    /// (item DDD1, `container_write.rs`) keeps it in step with `ExpandFile` (§3.7).
    pub(crate) file_size: u64,
    /// Item DN1 — this FILE's directory-node cache (`dat/container.md` §2.1), shared by
    /// every handle open on the same file ([`Container::open`]).
    pub(crate) nodes: Arc<Mutex<NodeCache>>,
}

/// `dat/container.md` §2.1: `BTree`'s node slots — `nodesInMem_ = 100`.
pub const NODE_SLOTS: usize = 100;

/// **Item DN1 — `dat/container.md` §2.1, the directory-node cache of ONE DAT file.** The
/// root node in its own slot, never evicted, plus at most [`NODE_SLOTS`] further nodes keyed
/// by their chain-start offset, each stamped from the file's own touch counter on every
/// lookup step that reaches it; a miss with every slot used replaces the smallest stamp
/// (the lowest index on a tie), and slots never used fill first, in order. Nothing else
/// evicts: the cache lives until the last handle on its file closes. Directory nodes only —
/// no record bytes are kept here.
#[derive(Debug)]
pub struct NodeCache {
    /// `mem_root_node_m`: the root, `(offset, node)`. [DERIVED — §2.1 reads it when the file
    /// opens (`LoadTree`); this loads it at the first lookup and holds it from then on]
    pub(crate) root: Option<(i32, Node)>,
    pub(crate) slots: Vec<NodeSlot>,
    /// `_time_stamp`: 1 at construction, +1 per stamp.
    pub(crate) stamp: u64,
}

#[derive(Debug)]
pub(crate) struct NodeSlot {
    offset: i32,
    stamp: u64,
    node: Node,
}

impl Default for NodeCache {
    fn default() -> Self {
        NodeCache {
            root: None,
            slots: Vec::with_capacity(NODE_SLOTS),
            stamp: 1,
        }
    }
}

impl NodeCache {
    /// How many non-root nodes are resident (≤ [`NODE_SLOTS`]).
    pub fn resident(&self) -> usize {
        self.slots.len()
    }

    /// **Item DDD1** — drop every cached node (root included). The container writer
    /// (`container_write.rs`) calls this after each top-level write op so a later read
    /// re-parses the node bytes the write just moved on disk, instead of the stale parse.
    /// The bytes a read returns are unchanged by this; only the read COST differs (a
    /// post-patch read is cold once), `[DERIVED — platform]`: retail holds one controller
    /// and mutates its cache in place, this client shares the cache across handles and
    /// re-reads. The DDD write path runs once, at a patching login, before the world.
    pub(crate) fn clear(&mut self) {
        self.root = None;
        self.slots.clear();
    }

    /// `BTree::FindNode(offset)` (§2.1): the root's offset → the root; a hit stamps its slot;
    /// a miss takes a never-used slot in index order, else the smallest stamp, loads the node
    /// into it (`load`) and stamps it. Returns the slot's node.
    fn find(&mut self, offset: i32, load: impl FnOnce() -> Result<Node>) -> Result<&Node> {
        if let Some((o, _)) = &self.root {
            if *o == offset {
                return Ok(&self.root.as_ref().expect("checked").1);
            }
        }
        let stamp = self.stamp;
        self.stamp += 1;
        if let Some(i) = self.slots.iter().position(|s| s.offset == offset) {
            self.slots[i].stamp = stamp;
            return Ok(&self.slots[i].node);
        }
        let node = load()?;
        let slot = NodeSlot {
            offset,
            stamp,
            node,
        };
        let i = if self.slots.len() < NODE_SLOTS {
            self.slots.push(slot);
            self.slots.len() - 1
        } else {
            // Strict `<` from index 0: the lowest index wins a tie.
            let mut lru = 0;
            for (k, s) in self.slots.iter().enumerate() {
                if s.stamp < self.slots[lru].stamp {
                    lru = k;
                }
            }
            self.slots[lru] = slot;
            lru
        };
        Ok(&self.slots[i].node)
    }
}

/// Item DN1 — one [`NodeCache`] per DAT FILE: every [`Container::open`] of the same path joins
/// the cache already alive for it — with the one handle ([`DatFile`], item SC3), the file's one
/// controller (`dat/container.md` §2.1).
static FILE_NODE_CACHES: Mutex<Vec<(PathBuf, Weak<Mutex<NodeCache>>)>> = Mutex::new(Vec::new());

fn file_node_cache(path: &Path) -> Arc<Mutex<NodeCache>> {
    let key = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let mut all = FILE_NODE_CACHES
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    all.retain(|(_, w)| w.strong_count() > 0);
    if let Some(c) = all
        .iter()
        .find(|(p, _)| *p == key)
        .and_then(|(_, w)| w.upgrade())
    {
        return c;
    }
    let c = Arc::new(Mutex::new(NodeCache::default()));
    all.push((key, Arc::downgrade(&c)));
    c
}

/// **Item LF2 — `CLCache::m_fReadOnly`** (`ui/prefs.md` §2.3.8 (c), A·R421): set from `-rodat`
/// (`Client+0x70`, ctor 1) before the first DAT opens. While set, every DAT opens with flag 4:
/// `GENERIC_READ`, shared for reading only, and nothing is written. Clear (`-rodat <value>`):
/// read-write. This client writes no DAT either way.
static READ_ONLY: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);

/// `-rodat`'s reader: `true` = read-only DATs (retail's default).
pub fn set_read_only(read_only: bool) {
    READ_ONLY.store(read_only, std::sync::atomic::Ordering::Relaxed);
}

/// Item DDD1 — the read-only switch as the DDD writer reads it (`ui/prefs.md` §2.3.8 (c)):
/// `true` refuses every DAT save at `SaveDataEx` step 1 (retail's default; acre runs beside
/// retail). It is the value the first DAT open used, since both go through the one shared
/// handle ([`Container::open`]).
pub fn read_only() -> bool {
    READ_ONLY.load(std::sync::atomic::Ordering::Relaxed)
}

/// `DiskDev::Open_File` (§2.3.8 (c)): `GENERIC_READ` under flag 4, else `GENERIC_READ |
/// GENERIC_WRITE`; always `OPEN_EXISTING`; shared `FILE_SHARE_READ` alone on both arms — each
/// DAT is opened ONCE (one controller per file, [`DatFile`], item SC3).
fn open_dat(path: &Path) -> std::io::Result<File> {
    let read_only = READ_ONLY.load(std::sync::atomic::Ordering::Relaxed);
    let mut o = std::fs::OpenOptions::new();
    o.read(true).write(!read_only);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        const FILE_SHARE_READ: u32 = 0x1;
        o.share_mode(FILE_SHARE_READ);
    }
    o.open(path)
}

/// **Item SC3 — one controller per DAT FILE** (`dat/container.md` §2.1: *"Every open DAT
/// file has its own `DiskController`"*): every [`Container::open`] of the same path shares the
/// ONE open handle (and, item DN1, the one node cache), each reader keeping only its own read
/// position — a seek and a read of one call are made under the handle's lock.
pub struct DatFile {
    file: Arc<Mutex<File>>,
    pos: u64,
}

impl Read for DatFile {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let mut f = self
            .file
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        f.seek(SeekFrom::Start(self.pos))?;
        let n = f.read(buf)?;
        self.pos += n as u64;
        Ok(n)
    }
}

impl Write for DatFile {
    /// **Item DDD1** — one `WriteFile` at the handle's shared position under its lock
    /// (`dat/container.md` §3.6: `DiskDev::SyncWrite` is `SetFilePointer(FILE_BEGIN)` +
    /// one `WriteFile`, synchronous, nothing buffered). The seek-then-write pair matches
    /// the read side, so a writer's position tracks exactly like a reader's.
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let mut f = self
            .file
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        f.seek(SeekFrom::Start(self.pos))?;
        let n = f.write(buf)?;
        self.pos += n as u64;
        Ok(n)
    }

    /// Retail flushes nothing (`§3.6`: no `FlushFileBuffers` import) — the OS owns the
    /// write-back. This is a no-op to match; the handle's own `Drop` closes the file.
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl Seek for DatFile {
    fn seek(&mut self, to: SeekFrom) -> std::io::Result<u64> {
        let at = |base: u64, d: i64| -> std::io::Result<u64> {
            base.checked_add_signed(d).ok_or_else(|| {
                std::io::Error::new(std::io::ErrorKind::InvalidInput, "seek before the start")
            })
        };
        self.pos = match to {
            SeekFrom::Start(p) => p,
            SeekFrom::Current(d) => at(self.pos, d)?,
            SeekFrom::End(d) => {
                let len = self
                    .file
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .metadata()?
                    .len();
                at(len, d)?
            }
        };
        Ok(self.pos)
    }
}

/// The open handles, one per DAT file (item SC3), joined by every open of the same path.
static FILE_HANDLES: Mutex<Vec<(PathBuf, Weak<Mutex<File>>)>> = Mutex::new(Vec::new());

fn file_handle(path: &Path) -> std::io::Result<Arc<Mutex<File>>> {
    let key = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let mut all = FILE_HANDLES
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    all.retain(|(_, w)| w.strong_count() > 0);
    if let Some(h) = all
        .iter()
        .find(|(p, _)| *p == key)
        .and_then(|(_, w)| w.upgrade())
    {
        return Ok(h);
    }
    let h = Arc::new(Mutex::new(open_dat(path)?));
    all.push((key, Arc::downgrade(&h)));
    Ok(h)
}

impl Container<DatFile> {
    pub fn open(path: &Path) -> Result<Self> {
        let file = file_handle(path)?;
        let mut c = Self::from_reader(DatFile { file, pos: 0 })?;
        c.nodes = file_node_cache(path);
        Ok(c)
    }
}

/// Item BR1: the most blocks one run read asks for — a fragmented chain re-reads at
/// most this much past a break.
const RUN_BLOCKS: usize = 64;

impl<R: Read + Seek> Container<R> {
    pub fn from_reader(mut r: R) -> Result<Self> {
        let file_size = r.seek(SeekFrom::End(0))?;

        let mut raw = [0u8; HEADER_SIZE];
        r.seek(SeekFrom::Start(HEADER_OFFSET))?;
        r.read_exact(&mut raw)?;
        let header = DiskFileInfo::parse(&raw);

        if header.magic != MAGIC {
            return Err(DatError::BadMagic(header.magic));
        }
        if u64::from(header.file_size) != file_size {
            return Err(DatError::SizeMismatch {
                header: header.file_size,
                actual: file_size,
            });
        }
        // Degenerate-geometry guard, not a spec claim: with no payload bytes per block
        // a chain cannot make progress, and the grid math below divides by this.
        if header.block_size <= 4 {
            return Err(DatError::BadBlockSize(header.block_size));
        }
        if header.btree_root == 0 {
            return Err(DatError::NoRoot);
        }

        Ok(Self {
            r,
            header,
            header_raw: raw,
            file_size,
            nodes: Arc::new(Mutex::new(NodeCache::default())),
        })
    }

    /// Item DN1: this file's node cache (§2.1), for a reader that wants its residency.
    pub fn node_cache(&self) -> Arc<Mutex<NodeCache>> {
        self.nodes.clone()
    }

    pub fn header(&self) -> &DiskFileInfo {
        &self.header
    }

    /// Walk one *used* block chain (§3.3) without touching payload: returns the block
    /// offsets covering `size` bytes, plus the final block's next word so callers can
    /// detect surplus blocks (`!= 0`). Errors on a set bit 31 (walked into the free
    /// list), on running out of chain before `size` bytes, and on any out-of-bounds or
    /// misaligned link. `size == 0` reads nothing and returns `(vec![], 0)`.
    pub fn chain_blocks(&mut self, start: i32, size: u32) -> Result<(Vec<i32>, u32)> {
        let payload = self.header.block_size as u32 - 4;
        let mut blocks = Vec::with_capacity(size.div_ceil(payload) as usize);
        let mut remaining = size;
        let mut off = start;
        let mut word = 0u32;
        while remaining > 0 {
            self.check_block_ptr(off)?;
            blocks.push(off);
            word = self.read_u32_at(off as u64)?;
            if word & 0x8000_0000 != 0 {
                return Err(DatError::FreeInUsedChain(off));
            }
            remaining = remaining.saturating_sub(payload);
            if remaining > 0 {
                if word == 0 {
                    return Err(DatError::ChainTooShort {
                        size,
                        missing: remaining,
                    });
                }
                off = word as i32;
            }
        }
        Ok((blocks, word))
    }

    /// §3.5 Read(entry): the stored bytes, exactly `size_` of them — trailing bytes in
    /// the final block are garbage, never returned. **Item COMP1** — this is retail's
    /// `LoadData` (flags 0, `dat/compression.md` §3.1): an entry with `comp_` set is
    /// inflated by `Decompress` (§3.2) and the RECORD is returned, never the stored bytes; a
    /// rejected stream fails the load. `comp_ == 0` (every shipped record, §1) is the
    /// identity.
    pub fn read(&mut self, entry: &Entry) -> Result<Vec<u8>> {
        let stored = self.read_object(entry.offset, entry.size)?;
        if entry.comp() {
            return crate::compression::decompress(&stored);
        }
        Ok(stored)
    }

    /// Read a `size`-byte object from the chain starting at `start`.
    pub fn read_object(&mut self, start: i32, size: u32) -> Result<Vec<u8>> {
        // **Item HH12's STEP 1(b)** — ADR 0010's first consequence is that the
        // client MEASURES the lock's draw-side contention before it builds the
        // lock. Every read of a DAT file in this process funnels through here
        // (`read`, `read_node` and `lookup` all call it), so this is the one
        // place a per-frame read census can be taken. Counting only; it selects
        // nothing and production never reads it back.
        // Item HH12c: two census slots — the draw thread's and the compose
        // worker's (`mark_thread_census_worker`) — so a probe's per-frame
        // column stays the draw thread's own while the worker reads beside it.
        let slot = usize::from(CENSUS_WORKER.with(|w| w.get()));
        DAT_READS[slot].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        DAT_BYTES[slot].fetch_add(size as u64, std::sync::atomic::Ordering::Relaxed);
        let t0 = std::time::Instant::now();
        let out = self.read_object_inner(start, size);
        DAT_NANOS[slot].fetch_add(
            t0.elapsed().as_nanos() as u64,
            std::sync::atomic::Ordering::Relaxed,
        );
        out
    }

    /// **Item BR1 — `[DERIVED — platform]`** (`client/docs/04-DERIVED.md`): the chain of
    /// §3.3 read one CONTIGUOUS RUN of blocks per call instead of a seek + read for each
    /// block's link word and another for its payload. A run is read at the chain's
    /// current block, as long as the blocks the object still needs (clamped to the
    /// file); every link is then read out of that buffer and checked exactly as
    /// [`Self::chain_blocks`] checks it (bounds and alignment, bit 31, a short chain),
    /// in the same order, and a link that does not point at the next block in the
    /// buffer starts a new run. The bytes returned are the same `size_` bytes; a
    /// block the chain does not reach is read but never copied.
    fn read_object_inner(&mut self, start: i32, size: u32) -> Result<Vec<u8>> {
        let bs = self.header.block_size as usize;
        let payload = bs - 4;
        let size_us = size as usize;
        let mut out = vec![0u8; size_us];
        if size == 0 {
            return Ok(out);
        }
        let mut filled = 0usize;
        let mut off = start;
        self.check_block_ptr(off)?;
        let mut buf: Vec<u8> = Vec::new();
        loop {
            // A new run at `off` (already checked): the blocks still needed, as far
            // as the file goes.
            let blocks_left = (size_us - filled).div_ceil(payload).min(RUN_BLOCKS);
            let span = (blocks_left * bs).min((self.file_size - off as u64) as usize);
            buf.resize(span, 0);
            self.r.seek(SeekFrom::Start(off as u64))?;
            self.r.read_exact(&mut buf[..span])?;
            let run_start = off;
            loop {
                let at = (off - run_start) as usize;
                let word = u32::from_le_bytes(buf[at..at + 4].try_into().expect("4 bytes"));
                if word & 0x8000_0000 != 0 {
                    return Err(DatError::FreeInUsedChain(off));
                }
                let n = payload.min(size_us - filled);
                out[filled..filled + n].copy_from_slice(&buf[at + 4..at + 4 + n]);
                filled += n;
                if filled == size_us {
                    return Ok(out);
                }
                if word == 0 {
                    return Err(DatError::ChainTooShort {
                        size,
                        missing: (size_us - filled) as u32,
                    });
                }
                let next = word as i32;
                self.check_block_ptr(next)?;
                let contiguous = next as i64 == off as i64 + bs as i64
                    && ((next - run_start) as usize) + bs <= span;
                off = next;
                if !contiguous {
                    break;
                }
            }
        }
    }

    /// Load and parse one directory node (a 0x6B4-byte object, §3.4).
    pub fn read_node(&mut self, offset: i32) -> Result<Node> {
        let raw = self.read_object(offset, NODE_SIZE)?;
        Node::parse(&raw)
    }

    /// §3.5 Lookup: root-down descent, in-node binary search on unsigned DataId, miss
    /// index picks the child. DataId 0 is INVALID_DID and always misses.
    pub fn lookup(&mut self, id: DataId) -> Result<Option<Entry>> {
        if id.raw() == 0 {
            return Ok(None);
        }
        // Item DN1 — §2.1: every step goes through the file's node cache (`FindNode`); a node
        // is read from disk only on a miss. The cache's lock is held for the walk, inside the
        // caller's per-read lock on this handle (`DatSlot`), and never across anything else.
        let nodes = self.nodes.clone();
        let mut cache = nodes
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let root = self.header.btree_root;
        if cache.root.is_none() {
            let node = self.read_node(root)?;
            cache.root = Some((root, node));
        }
        let mut off = root;
        for _ in 0..MAX_DEPTH {
            let node = cache.find(off, || self.read_node(off))?;
            match node.entries.binary_search_by_key(&id.raw(), |e| e.id.raw()) {
                Ok(i) => return Ok(Some(node.entries[i].clone())),
                Err(i) => {
                    if node.is_leaf() {
                        return Ok(None);
                    }
                    off = node.children[i];
                }
            }
        }
        Err(DatError::TooDeep)
    }

    /// §3.5 Enumerate: every entry in the file, by in-order walk — so the result is
    /// ascending by DataId. The entry count is stored nowhere; this walk discovers it.
    pub fn entries(&mut self) -> Result<Vec<Entry>> {
        let root = self.header.btree_root;
        let mut out = Vec::new();
        self.collect(root, 0, &mut out)?;
        Ok(out)
    }

    fn collect(&mut self, off: i32, depth: u32, out: &mut Vec<Entry>) -> Result<()> {
        if depth >= MAX_DEPTH {
            return Err(DatError::TooDeep);
        }
        let node = self.read_node(off)?;
        if node.is_leaf() {
            out.extend(node.entries);
        } else {
            // Interior: NumEntries_ + 1 children interleaved with the entries (§3.4).
            for i in 0..node.entries.len() {
                self.collect(node.children[i], depth + 1, out)?;
                out.push(node.entries[i].clone());
            }
            self.collect(node.children[node.entries.len()], depth + 1, out)?;
        }
        Ok(())
    }

    /// Walk the free chain (§3.3): every link carries bit 31; the final block's word is
    /// exactly 0x80000000. Returns the free block offsets; the header's `free_blocks`
    /// count is the caller's to compare.
    pub fn free_blocks(&mut self) -> Result<Vec<i32>> {
        let total = (self.file_size - DATA_START) / self.header.block_size as u64;
        let mut out = Vec::new();
        let mut off = self.header.first_free;
        while off != 0 {
            if out.len() as u64 >= total {
                return Err(DatError::FreeChainCycle);
            }
            self.check_block_ptr(off)?;
            out.push(off);
            let word = self.read_u32_at(off as u64)?;
            if word & 0x8000_0000 == 0 {
                return Err(DatError::NotFree(off));
            }
            // The `& 0x7FFFFFFF` mask belongs only to this walk (§3.3); next == 0 with
            // the bit still set is the terminator, i.e. the final word is exactly
            // 0x80000000.
            off = (word & 0x7FFF_FFFF) as i32;
        }
        Ok(out)
    }

    /// §3.3 bounds/alignment: a block pointer names a whole block inside the data
    /// region, on the grid `DATA_START + k * block_size`.
    pub(crate) fn check_block_ptr(&self, off: i32) -> Result<()> {
        let bs = self.header.block_size as u64;
        if off < 0 || (off as u64) < DATA_START || (off as u64) + bs > self.file_size {
            return Err(DatError::OutOfBounds(off));
        }
        if (off as u64 - DATA_START) % bs != 0 {
            return Err(DatError::Misaligned(off));
        }
        Ok(())
    }

    pub(crate) fn read_u32_at(&mut self, pos: u64) -> Result<u32> {
        let mut b = [0u8; 4];
        self.r.seek(SeekFrom::Start(pos))?;
        self.r.read_exact(&mut b)?;
        Ok(u32::from_le_bytes(b))
    }
}

impl DiskFileInfo {
    /// Parse the 0x50 header bytes (§3.2, all little-endian).
    fn parse(b: &[u8; HEADER_SIZE]) -> Self {
        let u = |o: usize| u32::from_le_bytes(b[o..o + 4].try_into().expect("4 bytes"));
        let i = |o: usize| u(o) as i32;
        Self {
            magic: u(0x00),
            block_size: i(0x04),
            file_size: u(0x08),
            data_set: u(0x0C),
            data_subset: u(0x10),
            first_free: i(0x14),
            final_free: i(0x18),
            free_blocks: i(0x1C),
            btree_root: i(0x20),
            young_lru: i(0x24),
            old_lru: i(0x28),
            use_lru: b[0x2C],
            master_map_id: DataId::new(u(0x30)),
            eng_pack_vnum: i(0x34),
            game_pack_vnum: i(0x38),
            id_vnum: b[0x3C..0x50].try_into().expect("0x14 bytes"),
        }
    }
}

impl Node {
    /// Parse the 0x6B4 node object (§3.4).
    fn parse(b: &[u8]) -> Result<Self> {
        debug_assert_eq!(b.len(), NODE_SIZE as usize);
        let u = |o: usize| u32::from_le_bytes(b[o..o + 4].try_into().expect("4 bytes"));

        let mut children = [0i32; 62];
        for (k, c) in children.iter_mut().enumerate() {
            *c = u(k * 4) as i32;
        }

        let num = u(0xF8) as i32;
        if num < 0 || num as usize > MAX_ENTRIES {
            return Err(DatError::BadEntryCount(num));
        }

        let entries = (0..num as usize)
            .map(|k| {
                let o = 0xFC + k * 0x18;
                Entry {
                    flags: u(o),
                    id: DataId::new(u(o + 4)),
                    offset: u(o + 8) as i32,
                    size: u(o + 12),
                    date: u(o + 16) as i32,
                    iter: u(o + 20) as i32,
                }
            })
            .collect();

        Ok(Self { children, entries })
    }
}

/// **Item HH12b (ADR 0010 stage 2)** — one DAT file as a READ source: a
/// `lookup` and a `read`, each `&mut self` because a container seeks.
/// [`Container`] is one; so is a handle that takes a lock around each call
/// (`acre::datfiles::DatSlot`), which is how a `Dats` shared with a worker
/// thread hands *"a lock held per DAT read, never across a whole compose"* to a
/// body that only knows a trait. Every higher trait over a DAT file
/// (`ac_world::block::{CellSource, PortalSource}`, `acre::particles::RecordReader`)
/// is implemented over THIS one, so the lock's granularity is decided by the
/// implementor of this trait and nowhere else. Two methods on purpose: the
/// container's whole read surface is `lookup` + `read` (`read_node` and
/// `entries` are the lookup's own walk).
pub trait DatSource {
    /// §3.5 Lookup — `None` on a miss.
    fn lookup(&mut self, id: DataId) -> Result<Option<Entry>>;
    /// §3.5 Read(entry) — exactly `size_` bytes.
    fn read(&mut self, entry: &Entry) -> Result<Vec<u8>>;
}

impl<R: Read + Seek> DatSource for Container<R> {
    fn lookup(&mut self, id: DataId) -> Result<Option<Entry>> {
        Container::lookup(self, id)
    }
    fn read(&mut self, entry: &Entry) -> Result<Vec<u8>> {
        Container::read(self, entry)
    }
}

/// **Item HH12** — the process-wide DAT read census (`read_object` is the one
/// funnel). ADR 0010: *"the client item (HH12) measures first: the lock's
/// contention on the draw side in ms per frame while the worker composes; if
/// it exceeds the crossing stall it replaces, this ADR is revisited."* A
/// per-read lock can only cost the draw side where the draw side READS, so the
/// budget is exactly what these three count.
///
/// Counting only: nothing in production reads them back, and
/// [`take_dat_reads`] is called by the probes and the gate.
static DAT_READS: [std::sync::atomic::AtomicU64; 2] = [
    std::sync::atomic::AtomicU64::new(0),
    std::sync::atomic::AtomicU64::new(0),
];
static DAT_BYTES: [std::sync::atomic::AtomicU64; 2] = [
    std::sync::atomic::AtomicU64::new(0),
    std::sync::atomic::AtomicU64::new(0),
];
static DAT_NANOS: [std::sync::atomic::AtomicU64; 2] = [
    std::sync::atomic::AtomicU64::new(0),
    std::sync::atomic::AtomicU64::new(0),
];

thread_local! {
    /// Item HH12c: this thread's census slot — `false` = the draw thread's
    /// (slot 0, [`take_dat_reads`]), `true` = the compose worker's (slot 1,
    /// [`take_dat_reads_worker`]).
    static CENSUS_WORKER: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Item HH12c: count the calling thread's reads in the WORKER slot from now on.
pub fn mark_thread_census_worker() {
    CENSUS_WORKER.with(|w| w.set(true));
}

fn take_slot(slot: usize) -> (u64, u64, f64) {
    use std::sync::atomic::Ordering::Relaxed;
    let r = DAT_READS[slot].swap(0, Relaxed);
    let b = DAT_BYTES[slot].swap(0, Relaxed);
    let n = DAT_NANOS[slot].swap(0, Relaxed);
    (r, b, n as f64 / 1.0e6)
}

/// `(reads, bytes, ms)` since the last call, and reset — the DRAW thread's
/// (every thread not marked as the worker).
pub fn take_dat_reads() -> (u64, u64, f64) {
    take_slot(0)
}

/// Item HH12c: the compose WORKER's `(reads, bytes, ms)` since the last call.
pub fn take_dat_reads_worker() -> (u64, u64, f64) {
    take_slot(1)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    /// Builds a synthetic container purely from the spec's layout claims — the
    /// write-side description in §3.1–§3.4. Nothing here comes from retail data.
    struct Builder {
        bytes: Vec<u8>,
        block_size: usize,
    }

    impl Builder {
        fn new(block_size: usize, blocks: usize) -> Self {
            let mut bytes = vec![0u8; DATA_START as usize + block_size * blocks];
            // §4: block payloads and header pads are garbage on disk, not zeros. Fill
            // the data region with 0xCD so tests catch any reader that assumes zeroed
            // trailing bytes.
            for x in &mut bytes[DATA_START as usize..] {
                *x = 0xCD;
            }
            Self { bytes, block_size }
        }

        fn off(&self, block: usize) -> i32 {
            (DATA_START as usize + block * self.block_size) as i32
        }

        /// Write `data` as a used chain over the given blocks (§3.3).
        fn put_chain(&mut self, blocks: &[usize], data: &[u8]) {
            let payload = self.block_size - 4;
            for (k, &b) in blocks.iter().enumerate() {
                let o = self.off(b) as usize;
                let next = if k + 1 < blocks.len() {
                    self.off(blocks[k + 1]) as u32
                } else {
                    0
                };
                self.bytes[o..o + 4].copy_from_slice(&next.to_le_bytes());
                let lo = k * payload;
                if lo < data.len() {
                    let chunk = &data[lo..(lo + payload).min(data.len())];
                    self.bytes[o + 4..o + 4 + chunk.len()].copy_from_slice(chunk);
                }
            }
        }

        /// Link the given blocks as the free chain (§3.3: bit 31 on every word, final
        /// word exactly 0x80000000).
        fn put_free_chain(&mut self, blocks: &[usize]) {
            for (k, &b) in blocks.iter().enumerate() {
                let o = self.off(b) as usize;
                let next = if k + 1 < blocks.len() {
                    self.off(blocks[k + 1]) as u32
                } else {
                    0
                };
                self.bytes[o..o + 4].copy_from_slice(&(next | 0x8000_0000).to_le_bytes());
            }
        }

        /// Write the §3.2 header. `use_lru` pad bytes get 0xCD like retail files.
        fn put_header(&mut self, btree_root: i32, first_free: i32, final_free: i32, n_free: i32) {
            let h = HEADER_OFFSET as usize;
            let file_size = self.bytes.len() as u32;
            let mut put = |o: usize, v: u32| {
                self.bytes[h + o..h + o + 4].copy_from_slice(&v.to_le_bytes());
            };
            put(0x00, MAGIC);
            put(0x04, self.block_size as u32);
            put(0x08, file_size);
            put(0x0C, 1); // data_set_lm: portal
            put(0x10, 0);
            put(0x14, first_free as u32);
            put(0x18, final_free as u32);
            put(0x1C, n_free as u32);
            put(0x20, btree_root as u32);
            put(0x24, 0);
            put(0x28, 0);
            put(0x2C, 0xCDCD_CD00); // bool low byte 0, pads garbage
            put(0x30, 0);
            put(0x34, 0x6E);
            put(0x38, 0);
            // id_vnum left zero -- opaque bytes, nothing reads them
        }

        fn open(self) -> Result<Container<Cursor<Vec<u8>>>> {
            Container::from_reader(Cursor::new(self.bytes))
        }
    }

    /// Serialize a §3.4 node object.
    fn node_bytes(children: &[i32], entries: &[Entry]) -> Vec<u8> {
        assert!(children.len() <= 62 && entries.len() <= MAX_ENTRIES);
        let mut b = vec![0u8; NODE_SIZE as usize];
        for (k, &c) in children.iter().enumerate() {
            b[k * 4..k * 4 + 4].copy_from_slice(&(c as u32).to_le_bytes());
        }
        b[0xF8..0xFC].copy_from_slice(&(entries.len() as u32).to_le_bytes());
        for (k, e) in entries.iter().enumerate() {
            let o = 0xFC + k * 0x18;
            b[o..o + 4].copy_from_slice(&e.flags.to_le_bytes());
            b[o + 4..o + 8].copy_from_slice(&e.id.raw().to_le_bytes());
            b[o + 8..o + 12].copy_from_slice(&(e.offset as u32).to_le_bytes());
            b[o + 12..o + 16].copy_from_slice(&e.size.to_le_bytes());
            b[o + 16..o + 20].copy_from_slice(&(e.date as u32).to_le_bytes());
            b[o + 20..o + 24].copy_from_slice(&(e.iter as u32).to_le_bytes());
        }
        b
    }

    fn entry(id: u32, offset: i32, size: u32) -> Entry {
        Entry {
            flags: 0x0001_0000, // ver 1, not compressed
            id: DataId::new(id),
            offset,
            size,
            date: 0,
            iter: 1,
        }
    }

    /// One leaf root with two entries; block size 0x100 → a node spans 7 blocks.
    /// Blocks: 0-6 root node, 7-8 payload A (2 blocks), 9 payload B, 10-11 free.
    fn single_leaf() -> (Builder, Vec<u8>, Vec<u8>) {
        let mut b = Builder::new(0x100, 12);
        let payload_a: Vec<u8> = (0..300u32).map(|i| (i % 251) as u8).collect();
        let payload_b = b"lonely".to_vec();
        let e1 = entry(0x0100_0001, b.off(7), payload_a.len() as u32);
        let e2 = entry(0x0600_0000, b.off(9), payload_b.len() as u32);
        let node = node_bytes(&[], &[e1, e2]);
        b.put_chain(&[0, 1, 2, 3, 4, 5, 6], &node);
        b.put_chain(&[7, 8], &payload_a);
        b.put_chain(&[9], &payload_b);
        b.put_free_chain(&[10, 11]);
        let (root, ff, fl) = (b.off(0), b.off(10), b.off(11));
        b.put_header(root, ff, fl, 2);
        (b, payload_a, payload_b)
    }

    #[test]
    fn header_fields_parse() {
        let (b, _, _) = single_leaf();
        let root = b.off(0);
        let dat = b.open().unwrap();
        let h = dat.header();
        assert_eq!(h.magic, MAGIC);
        assert_eq!(h.block_size, 0x100);
        assert_eq!(h.btree_root, root);
        assert_eq!(h.free_blocks, 2);
        assert_eq!(h.use_lru, 0); // low byte only; pads were 0xCD
        assert_eq!(h.data_set, 1);
    }

    #[test]
    fn enumerate_read_and_lookup() {
        let (b, payload_a, payload_b) = single_leaf();
        let mut dat = b.open().unwrap();

        let entries = dat.entries().unwrap();
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].id, DataId::new(0x0100_0001));
        assert_eq!(entries[1].id, DataId::new(0x0600_0000));
        assert!(!entries[0].comp());
        assert_eq!(entries[0].ver(), 1);

        // Exactly size_ bytes -- the 0xCD garbage past the payload must not leak in.
        assert_eq!(dat.read(&entries[0]).unwrap(), payload_a);
        assert_eq!(dat.read(&entries[1]).unwrap(), payload_b);

        let hit = dat.lookup(DataId::new(0x0600_0000)).unwrap().unwrap();
        assert_eq!(hit, entries[1]);
        assert_eq!(dat.lookup(DataId::new(0x0100_0002)).unwrap(), None);
        // DataId 0 is INVALID_DID (§4) -- refused before any I/O could even miss.
        assert_eq!(dat.lookup(DataId::new(0)).unwrap(), None);
    }

    #[test]
    fn chain_blocks_counts_and_terminates() {
        let (b, payload_a, _) = single_leaf();
        let off7 = b.off(7);
        let mut dat = b.open().unwrap();
        let (blocks, final_next) = dat.chain_blocks(off7, payload_a.len() as u32).unwrap();
        assert_eq!(blocks.len(), 2); // 300 bytes at 252/block
        assert_eq!(final_next, 0); // no surplus block
        assert_eq!(dat.chain_blocks(off7, 0).unwrap(), (vec![], 0));
    }

    #[test]
    fn free_chain_walks() {
        let (b, _, _) = single_leaf();
        let (f0, f1) = (b.off(10), b.off(11));
        let mut dat = b.open().unwrap();
        assert_eq!(dat.free_blocks().unwrap(), vec![f0, f1]);
    }

    #[test]
    fn two_level_tree_enumerates_in_order_and_descends() {
        // Blocks: 0-6 root (interior), 7-13 leaf L, 14-20 leaf R, 21-23 payloads.
        let mut b = Builder::new(0x100, 24);
        let e_l = entry(0x10, b.off(21), 4);
        let e_root = entry(0x20, b.off(22), 4);
        let e_r = entry(0x30, b.off(23), 4);
        let root = node_bytes(&[b.off(7), b.off(14)], std::slice::from_ref(&e_root));
        let leaf_l = node_bytes(&[], std::slice::from_ref(&e_l));
        let leaf_r = node_bytes(&[], std::slice::from_ref(&e_r));
        b.put_chain(&[0, 1, 2, 3, 4, 5, 6], &root);
        b.put_chain(&[7, 8, 9, 10, 11, 12, 13], &leaf_l);
        b.put_chain(&[14, 15, 16, 17, 18, 19, 20], &leaf_r);
        for (blk, tag) in [(21, b"lll["), (22, b"rrt["), (23, b"rrr[")] {
            b.put_chain(&[blk], tag);
        }
        let r = b.off(0);
        b.put_header(r, 0, 0, 0);

        let mut dat = b.open().unwrap();
        let ids: Vec<u32> = dat.entries().unwrap().iter().map(|e| e.id.raw()).collect();
        assert_eq!(ids, vec![0x10, 0x20, 0x30]);
        // Descent: 0x30 is only reachable through the right child.
        assert_eq!(dat.lookup(DataId::new(0x30)).unwrap().unwrap(), e_r);
        assert_eq!(dat.lookup(DataId::new(0x11)).unwrap(), None);
    }

    #[test]
    fn rejects_bad_magic() {
        let (mut b, _, _) = single_leaf();
        b.bytes[HEADER_OFFSET as usize] ^= 0xFF;
        assert!(matches!(b.open(), Err(DatError::BadMagic(_))));
    }

    #[test]
    fn rejects_size_mismatch() {
        let (mut b, _, _) = single_leaf();
        b.bytes.truncate(b.bytes.len() - 1); // simulate truncation
        assert!(matches!(b.open(), Err(DatError::SizeMismatch { .. })));
    }

    #[test]
    fn rejects_zero_root() {
        let (mut b, _, _) = single_leaf();
        let h = HEADER_OFFSET as usize;
        b.bytes[h + 0x20..h + 0x24].copy_from_slice(&0u32.to_le_bytes());
        assert!(matches!(b.open(), Err(DatError::NoRoot)));
    }

    #[test]
    fn used_chain_into_free_list_is_corruption() {
        // Point payload A's first block at the free chain: bit 31 must stop the walk,
        // never be masked off (§3.3).
        let (mut b, payload_a, _) = single_leaf();
        let (o7, of) = (b.off(7) as usize, b.off(10) as u32);
        b.bytes[o7..o7 + 4].copy_from_slice(&(of | 0x8000_0000).to_le_bytes());
        let (start, size) = (b.off(7), payload_a.len() as u32);
        let mut dat = b.open().unwrap();
        assert!(matches!(
            dat.chain_blocks(start, size),
            Err(DatError::FreeInUsedChain(_))
        ));
    }

    #[test]
    fn short_chain_is_corruption() {
        // Truncate payload A's chain after one block: next == 0 before size_ bytes.
        let (mut b, payload_a, _) = single_leaf();
        let o7 = b.off(7) as usize;
        b.bytes[o7..o7 + 4].copy_from_slice(&0u32.to_le_bytes());
        let (start, size) = (b.off(7), payload_a.len() as u32);
        let mut dat = b.open().unwrap();
        assert!(matches!(
            dat.read_object(start, size),
            Err(DatError::ChainTooShort { .. })
        ));
    }

    #[test]
    fn rejects_unaligned_and_out_of_bounds_pointers() {
        let (b, _, _) = single_leaf();
        let end = b.bytes.len() as i32;
        let mut dat = b.open().unwrap();
        assert!(matches!(
            dat.chain_blocks(0x401, 1),
            Err(DatError::Misaligned(_))
        ));
        assert!(matches!(
            dat.chain_blocks(end, 1),
            Err(DatError::OutOfBounds(_))
        ));
        assert!(matches!(
            dat.chain_blocks(0x100, 1), // below DATA_START
            Err(DatError::OutOfBounds(_))
        ));
    }

    #[test]
    fn rejects_oversized_entry_count() {
        // NumEntries_ = 62 (0x3E) is the client's reject threshold (§3.4).
        let (mut b, _, _) = single_leaf();
        let mut node = node_bytes(&[], &[]);
        node[0xF8..0xFC].copy_from_slice(&62u32.to_le_bytes());
        b.put_chain(&[0, 1, 2, 3, 4, 5, 6], &node);
        let root = b.off(0);
        let mut dat = b.open().unwrap();
        assert!(matches!(
            dat.read_node(root),
            Err(DatError::BadEntryCount(62))
        ));
    }

    #[test]
    fn free_chain_link_without_bit_is_corruption() {
        let (mut b, _, _) = single_leaf();
        let of = b.off(10) as usize;
        let masked = u32::from_le_bytes(b.bytes[of..of + 4].try_into().unwrap()) & 0x7FFF_FFFF;
        b.bytes[of..of + 4].copy_from_slice(&masked.to_le_bytes());
        let mut dat = b.open().unwrap();
        assert!(matches!(dat.free_blocks(), Err(DatError::NotFree(_))));
    }

    #[test]
    fn free_chain_cycle_is_detected() {
        let (mut b, _, _) = single_leaf();
        // 10 -> 11 -> 10: without the cycle guard this would walk forever.
        let (o11, o10) = (b.off(11) as usize, b.off(10) as u32);
        b.bytes[o11..o11 + 4].copy_from_slice(&(o10 | 0x8000_0000).to_le_bytes());
        let mut dat = b.open().unwrap();
        assert!(matches!(dat.free_blocks(), Err(DatError::FreeChainCycle)));
    }

    #[test]
    fn empty_tree_is_a_root_with_zero_entries() {
        // §3.4: an empty tree is a root node with NumEntries_ == 0, not a zero root.
        let mut b = Builder::new(0x100, 8);
        let node = node_bytes(&[], &[]);
        b.put_chain(&[0, 1, 2, 3, 4, 5, 6], &node);
        let root = b.off(0);
        b.put_header(root, 0, 0, 0);
        let mut dat = b.open().unwrap();
        assert_eq!(dat.entries().unwrap(), vec![]);
        assert_eq!(dat.lookup(DataId::new(5)).unwrap(), None);
    }

    #[test]
    fn larger_block_size_changes_chain_length() {
        // Same 0x6B4 node object spans 2 blocks at block size 0x400 (§3.4) -- the
        // reader must derive this from the header, never hardcode it.
        let mut b = Builder::new(0x400, 4);
        let e = entry(0x42, b.off(2), 3);
        let node = node_bytes(&[], std::slice::from_ref(&e));
        b.put_chain(&[0, 1], &node);
        b.put_chain(&[2], b"abc");
        let root = b.off(0);
        b.put_header(root, 0, 0, 0);
        let mut dat = b.open().unwrap();
        let entries = dat.entries().unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(dat.read(&entries[0]).unwrap(), b"abc");
    }
}

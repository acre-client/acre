//! **Item DDD1 — the DDD write path's controller side** (`ui/frontend.md` §3.6.5.1b,
//! `dat/README.md` §3.9; ADR 0014).
//!
//! `CLCache`'s save / purge / iteration-list worker writes retail's DAT files, and ADR 0014
//! has acre write the same files the same way. This is the thin routing layer over the
//! container writer (`ac_dat::container_write`): it maps a DDD message's `idDatFile` /
//! `m_qdid` to the install's DAT file (`GetDiskController`), opens it once (read-only or
//! read-write per `-rodat`, `ui/prefs.md` §2.3.8 (c)), and forwards the save, the purge
//! deletes and `SaveIterationList`.
//!
//! The DATs are opened through `ac_dat::Container::open`, which shares the ONE handle per
//! file with the rest of the client (item SC3) — so there is no second OS handle and no
//! sharing-mode conflict. By default (read-only) every save refuses at step 1 and acre runs
//! beside retail, writing nothing; `-rodat <value>` opens read-write and the writes land.
//! A lane's own check runs on a COPY of a DAT, never the install (ADR 0014).

use ac_dat::container::DatFile;
use ac_dat::{Container, Entry, SaveOutcome};
use ac_types::DataId;
use std::collections::HashMap;
use std::path::{Path, PathBuf};

/// The result of one DDD save, as the session's `0xF7E2` arm reads it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SaveResult {
    /// Stored, or the disk entry's iteration was higher and was kept — retail's result 1.
    Ok,
    /// Refused (read-only DAT, bad entry) — retail's result 3, **fatal** on the frame thread.
    Fatal,
    /// `GetDiskController` found no DAT to write (a missing install file) — logged, not fatal.
    NoController,
}

/// Routes a DDD message to the install's DAT files and forwards the container writer's ops.
pub struct DddWriter {
    install: PathBuf,
    read_only: bool,
    lang_file: String,
    /// Lazily opened containers, one per DAT file name (the shared handle, item SC3).
    open: HashMap<String, Container<DatFile>>,
}

impl DddWriter {
    /// Build the writer for an install. The read-only switch and local-language file are
    /// read from the same places the rest of the boot uses (`ac_dat::container::read_only`,
    /// `locallang::current`).
    pub fn new(install: &Path) -> Self {
        DddWriter {
            install: install.to_path_buf(),
            read_only: ac_dat::container::read_only(),
            lang_file: crate::locallang::current().file,
            open: HashMap::new(),
        }
    }

    /// `GetDiskController(qdid, idDatFile)` (`ui/frontend.md` §3.6.5.1b): a non-zero
    /// `idDatFile` picks the DAT by its id (portal (0,1), cell (1,2), language (1,3)); a zero
    /// one falls back by the qdid's type. (Highres routing for a zero id is not built — the
    /// captures carry non-zero ids; `04-DERIVED.md`.)
    fn file_name_for(&self, dat_file: (u32, u32), qdid: (u32, u32)) -> Option<String> {
        if dat_file != (0, 0) {
            return match dat_file.1 {
                1 => Some("client_portal.dat".to_string()),
                2 => Some("client_cell_1.dat".to_string()),
                3 => Some(self.lang_file.clone()),
                _ => None,
            };
        }
        let t = ac_dat::did::divine_type(DataId::new(qdid.1));
        if ac_dat::did::is_cell_type(t) {
            Some("client_cell_1.dat".to_string())
        } else if ac_dat::did::is_local_type(t) {
            Some(self.lang_file.clone())
        } else {
            Some("client_portal.dat".to_string())
        }
    }

    fn controller_for(
        &mut self,
        dat_file: (u32, u32),
        qdid: (u32, u32),
    ) -> Option<&mut Container<DatFile>> {
        let name = self.file_name_for(dat_file, qdid)?;
        if !self.open.contains_key(&name) {
            match Container::open(&self.install.join(&name)) {
                Ok(c) => {
                    self.open.insert(name.clone(), c);
                }
                Err(e) => {
                    println!("DDD1: {name}: {e} — no DAT write (ADR 0014)");
                    return None;
                }
            }
        }
        self.open.get_mut(&name)
    }

    /// `AsyncSaveDDDMessage` → `SaveDataEx` (`dat/README.md` §3.9): store the `0xF7E2`. The
    /// entry word 0 carries the pack version in its top 16 bits; flags 1 (uncompressed) or 12
    /// (compressed → decompress-then-store).
    pub fn save(&mut self, msg: &ac_proto::DddData, now_unix: i64) -> SaveResult {
        let read_only = self.read_only;
        let Some(c) = self.controller_for(msg.dat_file, msg.qdid) else {
            return SaveResult::NoController;
        };
        let flags = if msg.compressed != 0 { 12 } else { 1 };
        let entry = Entry {
            flags: (msg.pack_version & 0xFFFF) << 16,
            id: DataId::new(msg.qdid.1),
            offset: 0,
            size: 0,
            date: 0,
            iter: msg.iteration as i32,
        };
        match c.save_data_ex(&entry, &msg.data, flags, read_only, now_unix) {
            Ok(SaveOutcome::Stored | SaveOutcome::KeptNewer) => SaveResult::Ok,
            Ok(SaveOutcome::Refused) => SaveResult::Fatal,
            Err(e) => {
                println!("DDD1: save failed: {e}");
                SaveResult::Fatal
            }
        }
    }

    /// `PurgeData` → `DeleteData(id, 0)` (`dat/README.md` §3.9): a non-type-1 purge id.
    pub fn delete_data(&mut self, dat_file: (u32, u32), id: u32) {
        let read_only = self.read_only;
        if let Some(c) = self.controller_for(dat_file, (0, id)) {
            let _ = c.delete_data(id, 0, read_only);
        }
    }

    /// `DeleteDataByMask(id, 0xFFFF0000)` (`dat/README.md` §3.9): a type-1 purge id — the
    /// whole landblock's records.
    pub fn delete_by_mask(&mut self, dat_file: (u32, u32), id: u32, mask: u32) {
        let read_only = self.read_only;
        if let Some(c) = self.controller_for(dat_file, (0, id)) {
            let _ = c.delete_data_by_mask(id, mask, read_only);
        }
    }

    /// `SaveIterationList` (`dat/README.md` §3.9, `dat/container.md` §3.12): record the DAT's
    /// new iteration in its `0xFFFF0001`, once a record's downloads are all saved.
    pub fn save_iteration_list(&mut self, dat_file: (u32, u32), iteration: u32, now_unix: i64) {
        let read_only = self.read_only;
        if let Some(c) = self.controller_for(dat_file, (0, 0)) {
            let _ = c.save_iteration_list(iteration, read_only, now_unix);
        }
    }
}

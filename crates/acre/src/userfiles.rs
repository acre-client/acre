//! The client's user-file folder — `ui/prefs.md` §2.2 (A·R175) — and the names
//! this client puts in it (`docs/adr/0005-deliberate-divergences.md` D3).
//!
//! **Retail resolves ONE folder at start-up** and every runtime file hangs off
//! `PSUtils::get_directory` of `UserPreferences::sm_strDefaultFile`: the
//! preferences file, the keymap file, the screenshots, the chat log and the UI
//! layout file — never the executable's directory, never the DAT path. Two arms,
//! in this order, with `-prefs <path>` over both (§2.2):
//!
//! 1. the **CWD**, when a preferences file already sits there
//!    (`get_cwd` → `sprintf` → `check_access`);
//! 2. otherwise `SHGetSpecialFolderPath(CSIDL_PERSONAL, fCreate = TRUE)` +
//!    `\Asheron's Call`, `create_directory`'d.
//!
//! If the shell call fails, retail falls back to `FindDefaultFile`'s arm (c):
//! the **process's own directory** + the preferences name.
//!
//! **D3 — ours.** The folder rule is retail's verbatim, `-prefs` included; the
//! NAMES are this client's: every file it writes carries the prefix `acre`, and
//! it never reads or writes a retail-named file in that folder (the retail
//! client keeps `UserPreferences.ini` and `acclient.keymap` in the same place).
//! The keymap's name is retail's own derivation from the process name, so
//! `acre.exe` yields `acre.keymap` (and the pre-SHARE1 `acre-play.exe` yielded
//! `acre-play.keymap`) — no special case. A folder whose preferences already name
//! `acre-play.keymap` keeps reading it: the stored name carries the prefix.

use std::path::{Path, PathBuf};

use crate::prefs::{Preferences, KEYMAP_FILE_KEY};

/// `UserPreferences.ini` under D3's prefix.
pub const PREFS_FILE: &str = "acre-UserPreferences.ini";
/// The folder arm 2 names under the user's Documents.
pub const FOLDER: &str = "Asheron's Call";
/// D3's prefix. Every file this client writes starts with it.
pub const PREFIX: &str = "acre";
/// The extension retail's keymap derivation puts on the process name (§11.6.2).
pub const KEYMAP_EXT: &str = "keymap";

/// D3's UI layout file — retail's `UI-<world>-<character>-<W>-<H>.txt` / `UI-Default.txt`
/// (`ui/panels.md` §5.3.8), written by [`crate::layoutfile`]; a named layout is `acre-<name>.txt`.
/// [DERIVED — ADR 0005 D3: the `acre` prefix is ours, the folder retail's.]
pub const UI_LAYOUT_PREFIX: &str = "acre-UI-";
/// D3's chat/journal log name, on the same footing — the journal's writer is
/// [`crate::journal::file_name`] (`acre-Journal-<world>-<character>.txt`, item JN1).
/// [DERIVED — ADR 0005 D3.]
pub const JOURNAL_PREFIX: &str = "acre-";
/// D3's screenshot name, retail's `ScreenShot%05d.jpg` prefixed — and, ADR 0005 D6
/// (item SD2), a lossless PNG rather than retail's JPEG, so the extension follows the
/// format. Written by [`next_screenshot`]'s path into the folder (`ui/framework.md`
/// §3.20.3 step 2). [DERIVED — ADR 0005 D3 + D6.]
pub const SCREENSHOT_NAME: &str = "acre-ScreenShot%05d.png";

/// `ui/framework.md` §3.20.3 step 3's bound: the index runs `0 .. 99999`.
pub const SCREENSHOT_LIMIT: u32 = 100_000;

/// Item LOGQ1 — the ONE folder for this client's debug files, under the folder §2.2
/// resolved (so normally `Documents\Asheron's Call\acre-debug\`), whatever folder the
/// exe was started from: the CL1 console log (`acre-<build>-<stamp>.log`) and item V's
/// debug capture (`acre-<unix ms>.png` + `.txt` sidecar). Tooling, no retail twin
/// (CL1's tooling row in the ledger declares it); the name carries D3's prefix.
pub const DEBUG_DIR: &str = "acre-debug";

/// [`DEBUG_DIR`] under the resolved user folder.
pub fn debug_dir(user_dir: &Path) -> PathBuf {
    user_dir.join(DEBUG_DIR)
}

/// [`SCREENSHOT_NAME`] at index `i`.
pub fn screenshot_name(i: u32) -> String {
    format!("{PREFIX}-ScreenShot{i:05}.png")
}

/// `Device::SaveScreenshot`'s name (`ui/framework.md` §3.20.3 step 3): the first index
/// in `0 .. 99999` whose file does NOT exist in `dir` — so a deleted file's number is
/// re-used. `None` when all are taken (retail then writes nothing).
pub fn next_screenshot(host: &dyn Host, dir: &Path) -> Option<PathBuf> {
    (0..SCREENSHOT_LIMIT)
        .map(|i| dir.join(screenshot_name(i)))
        .find(|p| !host.exists(p))
}

/// What the resolution asks of the host. A trait so the gate can drive both arms
/// over a temp directory — the one thing that must never run against a real user
/// folder.
pub trait Host {
    /// `PSUtils::get_cwd`.
    fn cwd(&self) -> Option<PathBuf>;
    /// `SHGetSpecialFolderPathA(CSIDL_PERSONAL, fCreate = TRUE)`.
    fn documents(&self) -> Option<PathBuf>;
    /// `PSUtils::get_process_name` — the executable's full path.
    fn process_path(&self) -> Option<PathBuf>;
    /// `PSUtils::check_access(path, 0)`.
    fn exists(&self, path: &Path) -> bool;
    /// `PSUtils::create_directory`.
    fn create_dir(&self, path: &Path) -> std::io::Result<()>;
    fn read(&self, path: &Path) -> std::io::Result<Vec<u8>>;
    fn write(&self, path: &Path, bytes: &[u8]) -> std::io::Result<()>;
}

/// The real host: the process's CWD, `CSIDL_PERSONAL`, and `std::fs`.
pub struct RealHost;

impl Host for RealHost {
    fn cwd(&self) -> Option<PathBuf> {
        std::env::current_dir().ok()
    }

    #[cfg(windows)]
    fn documents(&self) -> Option<PathBuf> {
        use windows_sys::Win32::UI::Shell::SHGetSpecialFolderPathA;
        // CSIDL_PERSONAL = 5, fCreate = TRUE — §2.2's own call.
        let mut buf = [0u8; 260];
        let ok = unsafe { SHGetSpecialFolderPathA(std::ptr::null_mut(), buf.as_mut_ptr(), 5, 1) };
        if ok == 0 {
            return None;
        }
        let end = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
        Some(PathBuf::from(
            String::from_utf8_lossy(&buf[..end]).into_owned(),
        ))
    }

    #[cfg(not(windows))]
    fn documents(&self) -> Option<PathBuf> {
        // No `CSIDL_PERSONAL` off Windows; §2.2's fallback (the process's own
        // directory) then decides, exactly as it does when the shell call fails.
        None
    }

    fn process_path(&self) -> Option<PathBuf> {
        std::env::current_exe().ok()
    }

    fn exists(&self, path: &Path) -> bool {
        path.exists()
    }

    fn create_dir(&self, path: &Path) -> std::io::Result<()> {
        std::fs::create_dir_all(path)
    }

    fn read(&self, path: &Path) -> std::io::Result<Vec<u8>> {
        std::fs::read(path)
    }

    fn write(&self, path: &Path, bytes: &[u8]) -> std::io::Result<()> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        std::fs::write(path, bytes)
    }
}

/// Which arm of §2.2 produced the folder — the gate checks it, and the start-up
/// log prints it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Arm {
    /// `-prefs <path>`.
    Flag,
    /// A preferences file already sits in the working directory.
    Cwd,
    /// `CSIDL_PERSONAL\Asheron's Call`, created if absent.
    Documents,
    /// The shell call failed: `FindDefaultFile`'s arm (c), the process's directory.
    ProcessDir,
}

/// The one folder and the files this client derives from it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UserFiles {
    pub dir: PathBuf,
    pub arm: Arm,
    /// `acre-UserPreferences.ini` in the folder (or the `-prefs` path itself).
    pub prefs: PathBuf,
    /// The keymap file's NAME — `Input.KeymapFile` when it carries our prefix,
    /// else the process name with `.keymap`.
    pub keymap_name: String,
    pub keymap: PathBuf,
}

impl UserFiles {
    /// Every path this client may open for WRITING under the folder. D3's
    /// invariant — each one carries [`PREFIX`] — is checked over exactly this set.
    pub fn write_paths(&self) -> Vec<PathBuf> {
        vec![self.prefs.clone(), self.keymap.clone()]
    }

    /// Does every written name carry D3's prefix?
    pub fn prefixed(&self) -> bool {
        self.write_paths().iter().all(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with(PREFIX))
        })
    }
}

/// §2.2's folder, before anything is read: the `-prefs` override, then the CWD
/// probe, then `CSIDL_PERSONAL\Asheron's Call` (created), then the process
/// directory. Returns the folder, the preferences file in it, and which arm won.
pub fn resolve_folder(host: &dyn Host, prefs_flag: Option<&Path>) -> (PathBuf, PathBuf, Arm) {
    if let Some(p) = prefs_flag {
        let dir = p
            .parent()
            .filter(|d| !d.as_os_str().is_empty())
            .map_or_else(|| PathBuf::from("."), Path::to_path_buf);
        return (dir, p.to_path_buf(), Arm::Flag);
    }
    if let Some(cwd) = host.cwd() {
        let candidate = cwd.join(PREFS_FILE);
        if host.exists(&candidate) {
            return (cwd, candidate, Arm::Cwd);
        }
    }
    if let Some(docs) = host.documents() {
        let dir = docs.join(FOLDER);
        // `fCreate = TRUE` on the shell call, then `create_directory`.
        if let Err(e) = host.create_dir(&dir) {
            println!("user files: {}: {e}", dir.display());
        }
        let prefs = dir.join(PREFS_FILE);
        return (dir, prefs, Arm::Documents);
    }
    let dir = host
        .process_path()
        .and_then(|p| p.parent().map(Path::to_path_buf))
        .unwrap_or_else(|| PathBuf::from("."));
    let prefs = dir.join(PREFS_FILE);
    (dir, prefs, Arm::ProcessDir)
}

/// `gmClient::InitKeymap`'s name derivation (§11.6.2): `Input.KeymapFile` when it
/// is set, else `get_process_name` → `strip_directory` → `change_extension`.
///
/// **D3:** a stored name that does not carry our prefix is refused — this client
/// never opens a retail-named file in that folder — and the derived name is used.
pub fn keymap_name(host: &dyn Host, keymap_pref: &str) -> String {
    let derived = host
        .process_path()
        .and_then(|p| p.file_stem().map(|s| s.to_string_lossy().into_owned()))
        .map_or_else(
            || format!("{PREFIX}.{KEYMAP_EXT}"),
            |s| format!("{s}.{KEYMAP_EXT}"),
        );
    let name = keymap_pref.trim();
    if name.is_empty() {
        return derived;
    }
    if !name.starts_with(PREFIX) {
        println!(
            "user files: {KEYMAP_FILE_KEY} names {name:?}, which is not this client's \
             ({PREFIX}…) — using {derived} (ADR 0005 D3: retail's files are left alone)"
        );
        return derived;
    }
    name.to_string()
}

/// What start-up produced: the folder, the live preferences, and the keymap
/// file's bytes when one was there.
pub struct StartUp {
    pub files: UserFiles,
    pub prefs: Preferences,
    pub keymap_bytes: Option<Vec<u8>>,
    /// Whether the preferences file existed (a missing one leaves every key at
    /// its registration seed — §2.2's first-run step 2).
    pub prefs_existed: bool,
}

/// The whole start-up half, in retail's order (§2.2): resolve the folder, load
/// the preferences file (or keep every seed), derive the keymap name from
/// `Input.KeymapFile`, read the keymap file when it is there, and write the
/// derived name back into `Input.KeymapFile` (§2.2's first-run step 3).
///
/// This is the body production calls and the body the gate calls — there is no
/// second path.
pub fn start_up(host: &dyn Host, prefs_flag: Option<&Path>) -> StartUp {
    let (dir, prefs_path, arm) = resolve_folder(host, prefs_flag);
    let mut prefs = Preferences::seeds();
    let prefs_existed = host.exists(&prefs_path);
    if prefs_existed {
        match host.read(&prefs_path) {
            Ok(bytes) => prefs.load_ini(&String::from_utf8_lossy(&bytes)),
            Err(e) => println!("user files: {}: {e}", prefs_path.display()),
        }
    }
    let name = keymap_name(host, &prefs.string(KEYMAP_FILE_KEY));
    let keymap = dir.join(&name);
    let keymap_bytes = host
        .exists(&keymap)
        .then(|| host.read(&keymap).ok())
        .flatten();
    // §2.2 step 3: the derived name is written into the preference whether or not
    // the file was found, so it is non-empty from then on.
    prefs.set_string(KEYMAP_FILE_KEY, &name);
    StartUp {
        files: UserFiles {
            dir,
            arm,
            prefs: prefs_path,
            keymap_name: name,
            keymap,
        },
        prefs,
        keymap_bytes,
        prefs_existed,
    }
}

/// `gmClient::Cleanup` + `Client::CleanupPreferences` (§2.2): at shutdown the whole
/// live keymap is written under its own name and all 43 preferences are written,
/// the folder created if it has gone. `keymap` is [`ac_ui::keymap::file::to_file_bytes`]'s
/// output; `None` skips that half (retail skips it when no keymap was loaded).
pub fn shutdown(host: &dyn Host, files: &UserFiles, prefs: &Preferences, keymap: Option<&[u8]>) {
    if let Some(bytes) = keymap {
        if let Err(e) = host.write(&files.keymap, bytes) {
            println!("user files: {}: {e}", files.keymap.display());
        }
    }
    if let Err(e) = host.write(&files.prefs, prefs.save_ini().as_bytes()) {
        println!("user files: {}: {e}", files.prefs.display());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::collections::HashMap;

    /// A host with no disk: the gate's shape, in one process.
    #[derive(Default)]
    pub struct FakeHost {
        pub cwd: Option<PathBuf>,
        pub documents: Option<PathBuf>,
        pub exe: Option<PathBuf>,
        pub files: RefCell<HashMap<PathBuf, Vec<u8>>>,
        pub dirs: RefCell<Vec<PathBuf>>,
    }

    impl Host for FakeHost {
        fn cwd(&self) -> Option<PathBuf> {
            self.cwd.clone()
        }
        fn documents(&self) -> Option<PathBuf> {
            self.documents.clone()
        }
        fn process_path(&self) -> Option<PathBuf> {
            self.exe.clone()
        }
        fn exists(&self, p: &Path) -> bool {
            self.files.borrow().contains_key(p)
        }
        fn create_dir(&self, p: &Path) -> std::io::Result<()> {
            self.dirs.borrow_mut().push(p.to_path_buf());
            Ok(())
        }
        fn read(&self, p: &Path) -> std::io::Result<Vec<u8>> {
            self.files
                .borrow()
                .get(p)
                .cloned()
                .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::NotFound, "no such file"))
        }
        fn write(&self, p: &Path, b: &[u8]) -> std::io::Result<()> {
            self.files.borrow_mut().insert(p.to_path_buf(), b.to_vec());
            Ok(())
        }
    }

    fn host() -> FakeHost {
        FakeHost {
            cwd: Some(PathBuf::from("C:/game")),
            documents: Some(PathBuf::from("C:/users/me/Documents")),
            exe: Some(PathBuf::from("C:/game/acre.exe")),
            ..FakeHost::default()
        }
    }

    /// §2.2's two arms and `-prefs`, and D3's names.
    #[test]
    fn the_folder_is_the_cwd_only_when_our_prefs_file_sits_there() {
        let h = host();
        // Arm 2: nothing in the CWD → Documents\Asheron's Call, created.
        let (dir, prefs, arm) = resolve_folder(&h, None);
        assert_eq!(arm, Arm::Documents);
        assert_eq!(dir, PathBuf::from("C:/users/me/Documents").join(FOLDER));
        assert_eq!(prefs.file_name().unwrap(), PREFS_FILE);
        assert_eq!(h.dirs.borrow().as_slice(), std::slice::from_ref(&dir));
        // Arm 1: our own file in the CWD wins.
        h.files
            .borrow_mut()
            .insert(PathBuf::from("C:/game").join(PREFS_FILE), Vec::new());
        let (dir, prefs, arm) = resolve_folder(&h, None);
        assert_eq!((arm, dir), (Arm::Cwd, PathBuf::from("C:/game")));
        assert_eq!(prefs, PathBuf::from("C:/game").join(PREFS_FILE));
        // `-prefs` over both.
        let flag = PathBuf::from("D:/tmp/other.ini");
        let (dir, prefs, arm) = resolve_folder(&h, Some(&flag));
        assert_eq!(
            (arm, dir, prefs),
            (Arm::Flag, PathBuf::from("D:/tmp"), flag)
        );
        // No Documents and no flag: the process's own directory.
        let h2 = FakeHost {
            documents: None,
            cwd: None,
            ..host()
        };
        assert_eq!(resolve_folder(&h2, None).2, Arm::ProcessDir);
    }

    /// §11.6.2's derivation, and D3's refusal of a retail-named value.
    #[test]
    fn the_keymap_name_is_the_process_name_and_never_a_retail_one() {
        let h = host();
        assert_eq!(keymap_name(&h, ""), "acre.keymap");
        assert_eq!(keymap_name(&h, "acre-other.keymap"), "acre-other.keymap");
        assert_eq!(keymap_name(&h, "acclient.keymap"), "acre.keymap");
        let h2 = FakeHost {
            exe: Some(PathBuf::from("C:/game/acre-play.exe")),
            ..host()
        };
        assert_eq!(keymap_name(&h2, ""), "acre-play.keymap");
    }

    /// Start-up with nothing on disk keeps every seed, names the keymap and writes
    /// the name back; shutdown writes both files, and both carry the prefix.
    #[test]
    fn start_up_then_shutdown_round_trips_the_folder() {
        let h = host();
        let up = start_up(&h, None);
        assert!(!up.prefs_existed);
        assert!(up.keymap_bytes.is_none());
        assert_eq!(up.prefs.string(KEYMAP_FILE_KEY), "acre.keymap");
        assert!(up.files.prefixed(), "{:?}", up.files.write_paths());
        shutdown(&h, &up.files, &up.prefs, Some(b"KEYMAP"));
        assert_eq!(h.files.borrow().get(&up.files.keymap).unwrap(), b"KEYMAP");
        // Re-reading gives the same live preferences.
        let again = start_up(&h, None);
        assert!(again.prefs_existed);
        assert_eq!(again.keymap_bytes.as_deref(), Some(&b"KEYMAP"[..]));
        assert_eq!(again.prefs, up.prefs);
    }
}

//! Item INSTDIR1 — where the Asheron's Call install is, so a copy of `acre.exe`
//! dropped into the game's folder reads THAT folder's DAT files with no switch
//! and no environment variable.
//!
//! What the specs say: `dat/dataid.md` §2 — `Client::InitDatabase` passes the
//! bare root name `client_portal.dat` to `CLCache::Init`; `SetRegion` builds
//! `client_cell_<region>.dat`, `SetLanguageInternal` / `LoadHighResDat` build their
//! names and run them through `LookFile::LookForFile`; `dat/container.md` §3.6 —
//! `DiskDev::Open_File` is a `CreateFileW` of the path it is handed. **No § states
//! the folder those names resolve against** (not the working directory, not the
//! exe's folder, not a registry install path), and `LookForFile`'s search is
//! unstated. So the folder is acre's own rule, declared here and in the parity
//! ledger's INSTDIR1 row, and nothing in it is claimed as retail:
//!
//! 1. `--install <dir>` when given — taken as given;
//! 2. else the folder `acre.exe` sits in (`std::env::current_exe()`'s parent),
//!    when it holds the DAT files [`DAT_FILES`] — the drop-in copy;
//! 3. else `$AC_INSTALL` — every build under `target\` keeps working;
//! 4. else a refusal naming all three.
//!
//! The pick and its reason are one console line, [`InstallPick::line`], printed at
//! start and carried in the console log's header, so a wrong pick is visible in
//! the log.

use std::fmt;
use std::path::{Path, PathBuf};

/// The DAT files the exe's folder must hold to be taken as the install (rule 2):
/// the portal file by its literal name and the one cell file the client opens
/// at start (`dat/dataid.md` §2, region 1).
pub const DAT_FILES: [&str; 2] = ["client_portal.dat", "client_cell_1.dat"];

/// Which rule picked the install folder. `Default` is `Args::default()`'s placeholder,
/// overwritten with the folder by [`resolve_here`] before anything reads it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum InstallSource {
    /// Rule 1: `--install <dir>`.
    #[default]
    Switch,
    /// Rule 2: the folder `acre.exe` sits in, holding [`DAT_FILES`].
    ExeFolder,
    /// Rule 3: `$AC_INSTALL`.
    Env,
}

impl fmt::Display for InstallSource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            InstallSource::Switch => "--install",
            InstallSource::ExeFolder => "exe folder",
            InstallSource::Env => "AC_INSTALL",
        })
    }
}

/// The install folder and the rule that picked it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InstallPick {
    pub dir: PathBuf,
    pub source: InstallSource,
}

impl InstallPick {
    /// The one console line: `install: <dir> (<rule>)`.
    pub fn line(&self) -> String {
        install_line(&self.dir, self.source)
    }
}

/// `install: <dir> (<rule>)` — the console line and the console log's header line.
pub fn install_line(dir: &Path, source: InstallSource) -> String {
    format!("install: {} ({source})", dir.display())
}

/// Whether `dir` holds every file of [`DAT_FILES`].
pub fn holds_dats(dir: &Path) -> bool {
    DAT_FILES.iter().all(|f| dir.join(f).is_file())
}

/// The resolution, rules 1–4, over the three candidates and a `holds` probe
/// (so the order is readable without a file system).
pub fn resolve(
    switch: Option<PathBuf>,
    exe_folder: Option<PathBuf>,
    env: Option<PathBuf>,
    holds: impl Fn(&Path) -> bool,
) -> Result<InstallPick, String> {
    if let Some(dir) = switch {
        return Ok(InstallPick {
            dir,
            source: InstallSource::Switch,
        });
    }
    if let Some(dir) = exe_folder.filter(|d| holds(d)) {
        return Ok(InstallPick {
            dir,
            source: InstallSource::ExeFolder,
        });
    }
    if let Some(dir) = env {
        return Ok(InstallPick {
            dir,
            source: InstallSource::Env,
        });
    }
    Err(format!(
        "no Asheron's Call install: pass --install <dir>, or start acre.exe from the game's \
         folder (the one holding {} and {}), or set $AC_INSTALL",
        DAT_FILES[0], DAT_FILES[1]
    ))
}

/// [`resolve`] over the real process: `--install`'s value, this exe's folder and
/// `$AC_INSTALL`, probed on disk.
pub fn resolve_here(switch: Option<PathBuf>) -> Result<InstallPick, String> {
    let exe_folder = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(Path::to_path_buf));
    let env = std::env::var_os("AC_INSTALL").map(PathBuf::from);
    resolve(switch, exe_folder, env, holds_dats)
}

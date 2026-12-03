//! **Item CL1 — every live launch writes its console to a file.**
//!
//! [DERIVED — tooling] Rig TOOLING with no retail counterpart (ADR 0009:
//! declared as tooling, never passed off as parity — item V's shape; retail
//! writes no console and no such file). Asked for 2026-09-19: every launch's
//! console messages logged to a file — one session saved by hand had
//! answered three reports without a login. This makes
//! that file for every launch.
//!
//! **What it is:** a TEE, not a replacement. Everything the client prints to
//! stdout and stderr still reaches the console, and every byte is also written
//! to `<user folder>\acre-debug\acre-<build sha>-<YYYYMMDD-HHMMSS>.log` (item
//! LOGQ1: [`crate::userfiles::DEBUG_DIR`] under the folder `ui/prefs.md` §2.2
//! resolved for the screenshots and preferences, so the same file lands in the
//! same place whatever folder acre is started from; the `--capture` sidecars go
//! there too, so a capture and the console that explains it sit together),
//! flushed per write so a crash or a kill keeps the tail. The sidecar of every
//! capture names the log it was taken in ([`active_path`]).
//!
//! **The dist build (item LOGQ1):** `tools/build-release.sh` builds with the
//! `dist` cargo feature, and under it the log is OFF unless `--log` is passed
//! ([`DIST_BUILD`]); every other build keeps it ON by default exactly as
//! before. `--no-console-log` and `--console-log DIR` are unchanged in both.
//!
//! **How (Windows):** one anonymous pipe is installed as BOTH the process's
//! standard output and standard error handle (`SetStdHandle`); a reader thread
//! drains it, appends each chunk to the file and re-emits it to the ORIGINAL
//! stdout handle (`WriteConsoleW` when that is a console, so non-ASCII text
//! stays right; a plain write when the console was redirected). Rust's
//! `std::io::stdout()` / `stderr()` look the handle up on every write, so no
//! print site changes and nothing is buffered on the way in beyond what a
//! `println!` already does. **Ordering:** because both streams write into the
//! ONE pipe, the file and the console carry the lines in exactly the order the
//! process wrote them — better than two pipes could do; the one thing lost is
//! that a shell's separate `2>` redirection of stderr sees nothing while the
//! log runs (stderr is merged into the console with stdout).
//!
//! **How (Unix, item LNXLOG1):** the same shape over file descriptors — one
//! `pipe()` whose write end is `dup2`'d over fds 1 and 2 (the originals kept as
//! `dup`s for the restore), a reader thread that appends each chunk to the file
//! and re-emits it, bytes as they came, to the saved original stdout fd (no
//! UTF-16 on Unix: the terminal takes UTF-8). The ordering property is the
//! same, one pipe under both streams. A write to a closed or absent terminal
//! is ignored, so a launch with no stdout keeps the file alone (as the Windows
//! windowed-subsystem launch does). Any other platform compiles to a refusal
//! (`start` returns `Err`) and the launch goes on without a log.
//!
//! **Never a secret:** the client prints the password only as
//! `password: -v (N chars)`; [`launch_line`] rewrites the value of `-v` (and of the GLS
//! ticket switch) the same way, so the header carries the launch without it.
//! (The hand-saved file held the plaintext because the SHELL echoed the
//! cargo command line — nothing this client prints does.)
//!
//! **Rotation: none.** The folder is his and gitignored. Growth: a 25-minute
//! session was 296 KB.
//!
//! **A crash keeps its tail (item CI1, BACKLOG #274).** [`start`] installs a panic hook
//! (once, chained to the one before it): the panic's message is printed by the previous
//! hook, then [`drain`] waits until the reader has pulled every byte out of the pipe and
//! written it — the log keeps running (a worker thread's panic does not end the process).
//! Every `process::exit` in the library (the watchdog's among them) goes through [`exit`],
//! which calls [`stop`] first (item FEEDEX1). An abort with no unwind (a stack
//! overflow) still loses what the pipe held.

use std::fs::File;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

/// `--console-log DIR` / `--no-console-log` / neither.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum ConsoleLogArg {
    /// Neither flag: on for a live interactive launch (in the dist build only
    /// with `--log`), off for an offline replay, a capture or a probe
    /// ([`crate::play::app::Args::console_log_dir`]).
    #[default]
    Default,
    /// `--no-console-log`.
    Off,
    /// `--console-log DIR`: on, whatever the launch shape, into `DIR`.
    Dir(PathBuf),
}

/// Item LOGQ1: `true` in the dist build alone — the `dist` cargo feature, which only
/// `tools/build-release.sh` passes. Under it [`crate::play::app::Args::console_log_dir`]
/// wants `--log` before the default log starts.
pub const DIST_BUILD: bool = cfg!(feature = "dist");

/// The default folder — `acre-debug` under the resolved user folder
/// ([`crate::userfiles::debug_dir`]), the same folder the debug capture goes to.
pub fn default_dir(user_dir: &Path) -> PathBuf {
    crate::userfiles::debug_dir(user_dir)
}

/// The file name for a launch: `acre-<build>-<YYYYMMDD-HHMMSS>.log`, the build
/// being the short sha the debug line prints ([`crate::debugline::BUILD`]).
pub fn file_name(build: &str, unix: i64) -> String {
    let (y, mo, d, h, mi, s) = crate::panels::launched::local_time(unix);
    format!("acre-{build}-{y:04}{mo:02}{d:02}-{h:02}{mi:02}{s:02}.log")
}

/// The launch's command line with each credential's VALUE replaced by its length —
/// `-v example` becomes `-v (7 chars)`. A credential switch is whatever retail's parser
/// resolves to `vgpassword` or `glsticketdirect` (`-v`, `/v`, `--VGPassword` …,
/// `ui/prefs.md` §2.3.4), and its value is always the next token. The program name
/// (`argv[0]`) is dropped.
pub fn launch_line<I: IntoIterator<Item = String>>(argv: I) -> String {
    let mut out: Vec<String> = Vec::new();
    let mut hide_next = false;
    for (i, a) in argv.into_iter().enumerate() {
        if i == 0 {
            continue;
        }
        if hide_next {
            out.push(format!("({} chars)", a.chars().count()));
            hide_next = false;
            continue;
        }
        if crate::cmdline::is_switch(&a)
            && crate::cmdline::find(&a)
                .is_some_and(|s| matches!(s.long, "vgpassword" | "glsticketdirect"))
        {
            hide_next = true;
        }
        out.push(a);
    }
    out.join(" ")
}

/// Where a header value came from (item LOGHDR1): the command line's switch, the
/// `Display.*` row of `acre-UserPreferences.ini`, or the command line's own default
/// (a run that reads no user files).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    CommandLine,
    UserPreferences,
    Default,
}

/// The PLAY presentation the header names, as resolved by the one place that resolves
/// it (`Args::apply_user_files` → `display::resolved`; item LOGHDR1) — never a value
/// re-derived here — and where each half came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InForce {
    pub size: (u32, u32),
    pub size_from: Source,
    pub full_screen: bool,
    pub full_screen_from: Source,
    pub debug_line: bool,
}

impl InForce {
    /// The header's `in force:` line: `--size WxH (command line)` or `Resolution WxH
    /// (UserPreferences)` or `--size WxH (default)`; then `--fullscreen (command line)`
    /// or `FullScreen True|False (UserPreferences)` (the default arm says `--fullscreen`
    /// only when it is on); then `--debug-line` when on.
    pub fn line(&self) -> String {
        let (w, h) = self.size;
        let mut parts = vec![match self.size_from {
            Source::CommandLine => format!("--size {w}x{h} (command line)"),
            Source::UserPreferences => format!("Resolution {w}x{h} (UserPreferences)"),
            Source::Default => format!("--size {w}x{h} (default)"),
        }];
        match self.full_screen_from {
            Source::CommandLine => parts.push("--fullscreen (command line)".to_string()),
            Source::UserPreferences => parts.push(format!(
                "FullScreen {} (UserPreferences)",
                if self.full_screen { "True" } else { "False" }
            )),
            Source::Default => {
                if self.full_screen {
                    parts.push("--fullscreen".to_string());
                }
            }
        }
        if self.debug_line {
            parts.push("--debug-line".to_string());
        }
        format!("in force: {}", parts.join("; "))
    }
}

/// The header's lines: the build, the launch time, the launch line (no
/// password), the presentation and flags in force with their sources (item LOGHDR1),
/// the user-file folder. The caller appends the install folder and the rule that picked
/// it (item INSTDIR1, `crate::install::install_line`), so a wrong pick is in the log's
/// first lines.
pub fn header_lines(
    build: &str,
    unix: i64,
    launch: &str,
    in_force: &InForce,
    user_files: Option<&Path>,
) -> Vec<String> {
    let (y, mo, d, h, mi, s) = crate::panels::launched::local_time(unix);
    vec![
        format!("acre console log — build {build} — {y:04}-{mo:02}-{d:02} {h:02}:{mi:02}:{s:02} (local)"),
        format!("launch: {launch}"),
        in_force.line(),
        match user_files {
            Some(p) => format!("user files: {}", p.display()),
            None => "user files: none (an offline run)".to_string(),
        },
    ]
}

/// The one live tee, so the binary's exit paths and the screenshot sidecar can
/// reach it without carrying a handle through `App`.
static ACTIVE: Mutex<Option<ConsoleLog>> = Mutex::new(None);

/// The running log's file, if one is on ([`Sidecar`](crate::debugline::Sidecar)'s
/// `console-log:` line).
pub fn active_path() -> Option<PathBuf> {
    ACTIVE.lock().ok()?.as_ref().map(|l| l.path.clone())
}

/// Start the launch's console log into `dir`: create the file, install the
/// tee, then print `header` through it — so the header is the file's first
/// lines and the console shows it too. A second call while one is running is
/// refused.
pub fn start(dir: &Path, name: &str, header: &[String]) -> Result<PathBuf, String> {
    let mut slot = ACTIVE
        .lock()
        .map_err(|_| "console log: poisoned".to_string())?;
    if slot.is_some() {
        return Err("console log: already running".into());
    }
    std::fs::create_dir_all(dir).map_err(|e| format!("console log: {}: {e}", dir.display()))?;
    let path = dir.join(name);
    let file = File::create(&path).map_err(|e| format!("console log: {}: {e}", path.display()))?;
    let tee = Tee::install(file)?;
    *slot = Some(ConsoleLog {
        path: path.clone(),
        tee: Some(tee),
    });
    drop(slot);
    install_panic_hook();
    for l in header {
        println!("{l}");
    }
    Ok(path)
}

/// Item CI1: a panic drains the log before it unwinds — the previous hook prints the
/// message through the tee, then [`drain`] waits for the reader. Installed once.
fn install_panic_hook() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        let prev = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            prev(info);
            drain();
        }));
    });
}

/// Wait until everything written to the console so far is in the file, without ending
/// the log. A no-op with no log running, on the reader thread itself, and when the slot
/// is held (a panic inside [`start`] / [`stop`]).
pub fn drain() {
    let Ok(slot) = ACTIVE.try_lock() else {
        return;
    };
    #[cfg(any(windows, unix))]
    if let Some(t) = slot.as_ref().and_then(|l| l.tee.as_ref()) {
        if std::thread::current().name() != Some(READER_THREAD) {
            t.inner.drain();
        }
    }
    drop(slot);
}

/// The drain thread's name ([`drain`] never waits on itself).
const READER_THREAD: &str = "console-log";

/// Stop the log: restore the process's standard handles, drain what is still
/// in the pipe into the file, close it. Idempotent; called through [`exit`]
/// before every `process::exit` once the log may be running (the binary's and the
/// library's alike, item FEEDEX1) and at the end of `main`.
pub fn stop() {
    let taken = ACTIVE.lock().ok().and_then(|mut s| s.take());
    if let Some(mut l) = taken {
        if let Some(t) = l.tee.take() {
            t.uninstall();
        }
    }
}

/// Item FEEDEX1: end the process with the log's tail kept — flush the standard
/// output into the pipe, [`stop`], then `process::exit(code)`. Every exit inside
/// the library goes through here (a chat-line-fed run's `logged off` line was the
/// one lost).
pub fn exit(code: i32) -> ! {
    let _ = std::io::stdout().flush();
    stop();
    std::process::exit(code)
}

struct ConsoleLog {
    path: PathBuf,
    tee: Option<Tee>,
}

/// The installed redirection and its drain thread.
struct Tee {
    #[cfg(windows)]
    inner: win::Installed,
    #[cfg(unix)]
    inner: unix::Installed,
}

impl Tee {
    #[cfg(windows)]
    fn install(file: File) -> Result<Tee, String> {
        Ok(Tee {
            inner: win::install(file)?,
        })
    }

    #[cfg(unix)]
    fn install(file: File) -> Result<Tee, String> {
        Ok(Tee {
            inner: unix::install(file)?,
        })
    }

    #[cfg(not(any(windows, unix)))]
    fn install(_file: File) -> Result<Tee, String> {
        Err("console log: only built for Windows and Unix (the tee installs a std handle)".into())
    }

    fn uninstall(self) {
        #[cfg(any(windows, unix))]
        self.inner.uninstall();
    }
}

/// Copy `chunk` to the file (flushed) and to the original console.
fn emit(file: &mut File, console: &mut dyn ConsoleSink, chunk: &[u8]) {
    let _ = file.write_all(chunk);
    let _ = file.flush();
    console.write(chunk);
}

/// Where the tee re-emits: the console (UTF-16 through `WriteConsoleW`) or a
/// redirected handle (bytes as they came). A partial UTF-8 sequence at a chunk
/// boundary is carried to the next chunk.
trait ConsoleSink {
    fn write(&mut self, chunk: &[u8]);
}

#[cfg(windows)]
mod win {
    use super::{emit, ConsoleSink};
    use std::fs::File;
    use std::io::{Read, Write};
    use std::os::windows::io::FromRawHandle;
    use std::thread::JoinHandle;
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Console::{
        GetConsoleMode, GetStdHandle, SetStdHandle, WriteConsoleW, STD_ERROR_HANDLE,
        STD_OUTPUT_HANDLE,
    };
    use windows_sys::Win32::System::Pipes::CreatePipe;

    /// A Win32 handle that may cross threads.
    ///
    /// SAFETY (the invariant): a `HANDLE` is an index into the process's
    /// kernel object table, not a pointer into thread-local memory; every
    /// Win32 handle here (the std handles, a pipe end) is valid from any
    /// thread of the process, and the raw pointer type is only how
    /// `windows-sys` spells it. Nothing dereferences it.
    #[derive(Clone, Copy)]
    struct SendHandle(HANDLE);
    unsafe impl Send for SendHandle {}

    pub(super) struct Installed {
        orig_out: SendHandle,
        orig_err: SendHandle,
        write_end: SendHandle,
        reader: Option<JoinHandle<()>>,
    }

    /// The original stdout handle as a sink. Not owned: never closed here.
    struct Original {
        handle: SendHandle,
        is_console: bool,
        carry: Vec<u8>,
    }

    impl ConsoleSink for Original {
        fn write(&mut self, chunk: &[u8]) {
            // Item SHARE1: a release `acre` is a windowed-subsystem process; started with no
            // console and no redirection it has no stdout handle, so the file is the only copy.
            if self.handle.0.is_null() || self.handle.0 == INVALID_HANDLE_VALUE {
                return;
            }
            if !self.is_console {
                // SAFETY: the handle is the process's original stdout, which
                // outlives the tee; `ManuallyDrop` keeps `File` from closing it.
                let mut f = std::mem::ManuallyDrop::new(unsafe {
                    File::from_raw_handle(self.handle.0 as *mut _)
                });
                let _ = f.write_all(chunk);
                return;
            }
            self.carry.extend_from_slice(chunk);
            // Decode as far as the bytes are complete; keep a trailing partial
            // sequence for the next chunk.
            let text_len = match std::str::from_utf8(&self.carry) {
                Ok(_) => self.carry.len(),
                Err(e) if e.error_len().is_none() => e.valid_up_to(),
                Err(e) => e.valid_up_to() + e.error_len().unwrap_or(1),
            };
            let (now, rest) = self.carry.split_at(text_len);
            let wide: Vec<u16> = String::from_utf8_lossy(now).encode_utf16().collect();
            let rest = rest.to_vec();
            let mut off = 0usize;
            while off < wide.len() {
                let mut written: u32 = 0;
                // SAFETY: `wide[off..]` is a live buffer of `len` UTF-16 units;
                // `written` is an out-parameter; the reserved pointer is null as
                // documented.
                let ok = unsafe {
                    WriteConsoleW(
                        self.handle.0,
                        wide[off..].as_ptr(),
                        (wide.len() - off) as u32,
                        &mut written,
                        std::ptr::null(),
                    )
                };
                if ok == 0 || written == 0 {
                    break;
                }
                off += written as usize;
            }
            self.carry = rest;
        }
    }

    pub(super) fn install(mut file: File) -> Result<Installed, String> {
        let mut read_end: HANDLE = INVALID_HANDLE_VALUE;
        let mut write_end: HANDLE = INVALID_HANDLE_VALUE;
        // SAFETY: two out-parameters for the pipe's ends; no security
        // attributes (the handles are not inherited); the default buffer.
        let ok = unsafe { CreatePipe(&mut read_end, &mut write_end, std::ptr::null(), 0) };
        if ok == 0 {
            return Err("console log: CreatePipe failed".into());
        }
        // SAFETY: plain handle queries on the process's own std handles.
        let (orig_out, orig_err) = unsafe {
            (
                GetStdHandle(STD_OUTPUT_HANDLE),
                GetStdHandle(STD_ERROR_HANDLE),
            )
        };
        let mut mode: u32 = 0;
        // SAFETY: an out-parameter query; it fails (returns 0) on a
        // non-console handle, which is the answer wanted.
        let is_console = unsafe { GetConsoleMode(orig_out, &mut mode) } != 0;
        // SAFETY: the read end is owned by the thread's `File` from here on.
        let mut pipe = unsafe { File::from_raw_handle(read_end as *mut _) };
        let mut sink = Original {
            handle: SendHandle(orig_out),
            is_console,
            carry: Vec::new(),
        };
        let reader = std::thread::Builder::new()
            .name(super::READER_THREAD.into())
            .spawn(move || {
                let mut buf = vec![0u8; 64 * 1024];
                loop {
                    match pipe.read(&mut buf) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => {
                            // Item CI1: a chunk out of the pipe is in the file before
                            // `drain` can see the pipe empty and return.
                            let _g = EMITTING.lock().unwrap_or_else(|e| e.into_inner());
                            emit(&mut file, &mut sink, &buf[..n]);
                        }
                    }
                }
                let _ = file.flush();
            })
            .map_err(|e| format!("console log: reader thread: {e}"))?;
        // SAFETY: the write end is a valid pipe handle; from here every write
        // to the process's stdout/stderr lands in the pipe.
        let set = unsafe {
            SetStdHandle(STD_OUTPUT_HANDLE, write_end) != 0
                && SetStdHandle(STD_ERROR_HANDLE, write_end) != 0
        };
        if !set {
            // SAFETY: restoring what was read above; closing our own write end.
            unsafe {
                SetStdHandle(STD_OUTPUT_HANDLE, orig_out);
                SetStdHandle(STD_ERROR_HANDLE, orig_err);
                CloseHandle(write_end);
            }
            return Err("console log: SetStdHandle failed".into());
        }
        Ok(Installed {
            orig_out: SendHandle(orig_out),
            orig_err: SendHandle(orig_err),
            write_end: SendHandle(write_end),
            reader: Some(reader),
        })
    }

    /// Held by the reader while a chunk it has read is being written (item CI1).
    static EMITTING: std::sync::Mutex<()> = std::sync::Mutex::new(());

    impl Installed {
        /// Item CI1: `FlushFileBuffers` on the write end returns once the reader has read
        /// every byte in the pipe; a short grace, then the reader's chunk lock, and the
        /// last chunk is in the file. Nothing is closed.
        pub(super) fn drain(&self) {
            // SAFETY: the write end is this tee's own live pipe handle; `ManuallyDrop`
            // keeps `File` from closing it.
            let f = std::mem::ManuallyDrop::new(unsafe {
                File::from_raw_handle(self.write_end.0 as *mut _)
            });
            let _ = f.sync_all();
            std::thread::sleep(std::time::Duration::from_millis(20));
            drop(EMITTING.lock().unwrap_or_else(|e| e.into_inner()));
        }

        pub(super) fn uninstall(mut self) {
            // SAFETY: the originals were read at install and are still the
            // process's; closing the write end is what ends the reader (EOF
            // once the pipe is drained), which is then joined.
            unsafe {
                SetStdHandle(STD_OUTPUT_HANDLE, self.orig_out.0);
                SetStdHandle(STD_ERROR_HANDLE, self.orig_err.0);
                CloseHandle(self.write_end.0);
            }
            if let Some(r) = self.reader.take() {
                let _ = r.join();
            }
        }
    }
}

/// Item LNXLOG1: the tee over file descriptors — `mod win`'s shape with `pipe` /
/// `dup2` for `CreatePipe` / `SetStdHandle`. [DERIVED — platform] the Windows arm
/// states Win32 calls; this is the POSIX twin of the same tooling, no retail
/// counterpart on either (CL1's tooling row covers both arms).
#[cfg(unix)]
mod unix {
    use super::{emit, ConsoleSink};
    use std::fs::File;
    use std::io::{Read, Write};
    use std::os::fd::FromRawFd;
    use std::thread::JoinHandle;

    /// A descriptor absent at install (a launch with fd 1 or 2 closed): nothing is
    /// restored over it, and the sink writes nowhere.
    const NONE: libc::c_int = -1;

    pub(super) struct Installed {
        /// `dup`s of the original fds 1 and 2, or [`NONE`].
        orig_out: libc::c_int,
        orig_err: libc::c_int,
        /// The pipe's ends. The read end is owned by the reader's `File`; the
        /// number is kept for [`Installed::drain`]'s `FIONREAD`, which only runs
        /// while the reader is alive (the `ACTIVE` slot serialises it against
        /// `uninstall`).
        read_end: libc::c_int,
        write_end: libc::c_int,
        reader: Option<JoinHandle<()>>,
    }

    /// The saved original stdout as a sink. Not owned: `uninstall` closes it after
    /// the reader (its only writer) has ended.
    struct Original {
        fd: libc::c_int,
    }

    impl ConsoleSink for Original {
        fn write(&mut self, chunk: &[u8]) {
            // A launch with no stdout (a desktop entry, a closed fd): the file is the
            // only copy — the Windows arm's SHARE1 case.
            if self.fd == NONE {
                return;
            }
            let mut off = 0usize;
            while off < chunk.len() {
                // SAFETY: `chunk[off..]` is a live buffer of the given length; the fd is
                // this tee's own `dup` of the original stdout, open until `uninstall`
                // joins the reader. Nothing is dereferenced beyond the slice.
                let n = unsafe {
                    libc::write(
                        self.fd,
                        chunk[off..].as_ptr().cast::<libc::c_void>(),
                        chunk.len() - off,
                    )
                };
                if n < 0 {
                    if std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
                        continue;
                    }
                    // A closed terminal (`EPIPE` — Rust's runtime ignores `SIGPIPE`, so it
                    // is an error here, not a signal) or a bad fd: the console copy is
                    // dropped, the file keeps every byte.
                    break;
                }
                if n == 0 {
                    break;
                }
                off += n as usize;
            }
        }
    }

    /// `dup` an fd with close-on-exec set, or [`NONE`] when it is not open.
    fn dup_cloexec(fd: libc::c_int) -> libc::c_int {
        // SAFETY: plain descriptor calls on the process's own table; a closed fd
        // answers `EBADF` (-1), which is the answer wanted.
        unsafe {
            let d = libc::dup(fd);
            if d >= 0 {
                libc::fcntl(d, libc::F_SETFD, libc::FD_CLOEXEC);
            }
            d
        }
    }

    pub(super) fn install(mut file: File) -> Result<Installed, String> {
        let mut ends: [libc::c_int; 2] = [NONE, NONE];
        // SAFETY: a two-element out-array for the pipe's ends, as documented.
        if unsafe { libc::pipe(ends.as_mut_ptr()) } != 0 {
            return Err(format!(
                "console log: pipe failed: {}",
                std::io::Error::last_os_error()
            ));
        }
        let (read_end, write_end) = (ends[0], ends[1]);
        // SAFETY: flag calls on the two fds just opened. Close-on-exec on both
        // ends: a child inherits the dup'd fds 1 and 2 (its output is logged too),
        // never the ends themselves.
        unsafe {
            libc::fcntl(read_end, libc::F_SETFD, libc::FD_CLOEXEC);
            libc::fcntl(write_end, libc::F_SETFD, libc::FD_CLOEXEC);
        }
        let orig_out = dup_cloexec(libc::STDOUT_FILENO);
        let orig_err = dup_cloexec(libc::STDERR_FILENO);
        // SAFETY: the read end is owned by the thread's `File` from here on.
        let mut pipe = unsafe { File::from_raw_fd(read_end) };
        let mut sink = Original { fd: orig_out };
        let reader = std::thread::Builder::new()
            .name(super::READER_THREAD.into())
            .spawn(move || {
                let mut buf = vec![0u8; 64 * 1024];
                loop {
                    match pipe.read(&mut buf) {
                        Ok(0) => break,
                        // A signal landing on the reader (no handler restarts the
                        // read): try again, as a libc `read` loop would.
                        Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                        Err(_) => break,
                        Ok(n) => {
                            // Item CI1: a chunk out of the pipe is in the file before
                            // `drain` can see the pipe empty and return.
                            let _g = EMITTING.lock().unwrap_or_else(|e| e.into_inner());
                            emit(&mut file, &mut sink, &buf[..n]);
                        }
                    }
                }
                let _ = file.flush();
            })
            .map_err(|e| format!("console log: reader thread: {e}"))?;
        // SAFETY: the write end is a valid pipe fd; from here every write to
        // fd 1 / fd 2 lands in the pipe (`dup2` replaces the entries atomically).
        let set = unsafe {
            libc::dup2(write_end, libc::STDOUT_FILENO) >= 0
                && libc::dup2(write_end, libc::STDERR_FILENO) >= 0
        };
        if !set {
            let e = std::io::Error::last_os_error();
            // SAFETY: restoring what was dup'd above (a `NONE` original closes the
            // entry instead); closing our own write end ends the reader, joined.
            unsafe {
                restore(libc::STDOUT_FILENO, orig_out);
                restore(libc::STDERR_FILENO, orig_err);
                libc::close(write_end);
            }
            let _ = reader.join();
            // SAFETY: the saved dups are this tee's own; no one else holds them.
            unsafe {
                close_saved(orig_out);
                close_saved(orig_err);
            }
            return Err(format!("console log: dup2 failed: {e}"));
        }
        Ok(Installed {
            orig_out,
            orig_err,
            read_end,
            write_end,
            reader: Some(reader),
        })
    }

    /// Put `orig` back over `fd`, or close `fd` when there was no original (so the
    /// pipe's last writer goes away and the reader sees EOF).
    ///
    /// SAFETY (caller's): `orig` is a live dup of this tee's or [`NONE`]; `fd` is 1
    /// or 2, which the tee owns while installed.
    unsafe fn restore(fd: libc::c_int, orig: libc::c_int) {
        if orig == NONE {
            libc::close(fd);
        } else {
            libc::dup2(orig, fd);
        }
    }

    /// Close a saved dup, if there is one.
    ///
    /// SAFETY (caller's): `fd` is this tee's own dup or [`NONE`], and nothing
    /// writes to it any more.
    unsafe fn close_saved(fd: libc::c_int) {
        if fd != NONE {
            libc::close(fd);
        }
    }

    /// Held by the reader while a chunk it has read is being written (item CI1).
    static EMITTING: std::sync::Mutex<()> = std::sync::Mutex::new(());

    impl Installed {
        /// Item CI1's contract, as `win::Installed::drain`: returns once every byte
        /// written to the console so far is in the file. The difference: Windows
        /// has `FlushFileBuffers`, which blocks until the reader has read the pipe
        /// out; a POSIX pipe has no such call, so this polls the unread count
        /// (`FIONREAD` on the read end) until it is 0, bounded to about a second
        /// (a reader that cannot drain 64 KiB in that time is not coming). Then the
        /// same short grace for the reader to take its chunk lock, and the lock,
        /// after which the last chunk is in the file. Nothing is closed.
        pub(super) fn drain(&self) {
            for _ in 0..200 {
                let mut unread: libc::c_int = 0;
                // SAFETY: `FIONREAD` fills one `c_int` out-parameter with the pipe's
                // unread byte count; the read end is alive while this runs (see
                // `read_end`). A failure (-1) ends the wait — the lock below still
                // covers a chunk already read.
                let r = unsafe {
                    libc::ioctl(
                        self.read_end,
                        libc::FIONREAD,
                        &mut unread as *mut libc::c_int,
                    )
                };
                if r != 0 || unread == 0 {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
            drop(EMITTING.lock().unwrap_or_else(|e| e.into_inner()));
        }

        pub(super) fn uninstall(mut self) {
            // SAFETY: the originals were dup'd at install and are still open;
            // putting them back over 1 and 2 drops those pipe entries, and closing
            // the write end leaves the pipe with no writer — EOF ends the reader,
            // which is then joined. The saved dups close AFTER the join: the reader
            // writes the tail of the console copy to `orig_out` until it ends.
            unsafe {
                restore(libc::STDOUT_FILENO, self.orig_out);
                restore(libc::STDERR_FILENO, self.orig_err);
                libc::close(self.write_end);
            }
            if let Some(r) = self.reader.take() {
                let _ = r.join();
            }
            // SAFETY: the reader — the only writer to `orig_out` — has ended; the
            // dups are this tee's own.
            unsafe {
                close_saved(self.orig_out);
                close_saved(self.orig_err);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_launch_line_hides_the_password_value_and_nothing_else() {
        let argv = [
            "acre.exe",
            "-h",
            "h",
            "-p",
            "9000",
            "-a",
            "acct_0",
            "-v",
            "example8",
            "--size",
            "2560x1440",
            "/VGPASSWORD",
            "example8",
        ]
        .map(String::from);
        let l = launch_line(argv);
        assert_eq!(
            l,
            "-h h -p 9000 -a acct_0 -v (8 chars) --size 2560x1440 /VGPASSWORD (8 chars)"
        );
        assert!(!l.contains("example8"));
    }

    #[test]
    fn the_file_name_carries_the_build_and_a_local_stamp() {
        let n = file_name("7af3e6d", 0);
        assert!(n.starts_with("acre-7af3e6d-"), "{n}");
        assert!(n.ends_with(".log"), "{n}");
        // acre-<7>-YYYYMMDD-HHMMSS.log
        assert_eq!(n.len(), "acre-7af3e6d-19700101-000000.log".len(), "{n}");
    }
}

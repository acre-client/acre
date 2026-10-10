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
//! log runs (stderr is merged into the console with stdout). Other platforms
//! compile to a refusal (`start` returns `Err`) and the launch goes on without
//! a log.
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

/// The header's lines: the build, the launch time, the launch line (no
/// password), the size and flags in force, the user-file folder. The caller appends
/// the install folder and the rule that picked it (item INSTDIR1,
/// `crate::install::install_line`), so a wrong pick is in the log's first lines.
pub fn header_lines(
    build: &str,
    unix: i64,
    launch: &str,
    size: (u32, u32),
    full_screen: bool,
    debug_line: bool,
    user_files: Option<&Path>,
) -> Vec<String> {
    let (y, mo, d, h, mi, s) = crate::panels::launched::local_time(unix);
    vec![
        format!("acre console log — build {build} — {y:04}-{mo:02}-{d:02} {h:02}:{mi:02}:{s:02} (local)"),
        format!("launch: {launch}"),
        format!(
            "in force: --size {}x{}{}{}",
            size.0,
            size.1,
            if full_screen { " --fullscreen" } else { "" },
            if debug_line { " --debug-line" } else { "" }
        ),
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
    #[cfg(windows)]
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
}

impl Tee {
    #[cfg(windows)]
    fn install(file: File) -> Result<Tee, String> {
        Ok(Tee {
            inner: win::install(file)?,
        })
    }

    #[cfg(not(windows))]
    fn install(_file: File) -> Result<Tee, String> {
        Err("console log: only built for Windows (the tee installs a Win32 std handle)".into())
    }

    fn uninstall(self) {
        #[cfg(windows)]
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

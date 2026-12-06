//! The command line, retail's way — `ui/prefs.md` §2.3 (A·R318; item CL1).
//!
//! A launcher (ThwargLauncher and its kind) starts retail as
//! `acclient.exe -h 203.0.113.10 -p 9000 -a <account> -v <password>`, and acre is started the
//! same way. This module is the three stated pieces:
//!
//! - [`tokenize`] — `ConvertCommandLineToArgList` (§2.3.3): spaces split, `"` toggles quoting
//!   and is dropped, no escapes, `""` makes no token, an unclosed quote refuses the line;
//! - [`parse`] — `ArgumentParser::ParseArgs` (§2.3.4): prefix `-` or `/`; one character after
//!   it is a case-sensitive short letter (falling back to a long lookup); two or more, or a
//!   doubled prefix, a case-insensitive long name; a value is ALWAYS the next token; errors
//!   replace each other and never stop the walk;
//! - [`done_check`] — `gmClient::OnCommandLineEvaluationDone` (§2.3.6).
//!
//! The switch table is retail's sixteen ([`RETAIL`], §2.3.2) plus this client's own
//! ([`ACRE`]), which are LONG names only (§2.3.10: a client-only switch is a long name; no new
//! short letter, and none may take retail's `u r z v a h q p`).

/// How the parser treats a switch's value — the low nibble of its registration type
/// (§2.3.4 item 4).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// Nibble 1: evaluated at once, no value taken.
    Flag,
    /// Nibble 2: the next token is the value, even when it starts with `-` or `/`.
    Required,
    /// Nibble 3 (`-rodat`): the next token is the value unless it is a switch.
    Optional,
    /// Nibble `0xA` (`-migrationurl`): as Optional, but the switch is DROPPED when a switch
    /// follows.
    DroppedIfSwitch,
}

/// One registered switch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Switch {
    /// The long name, as registered (without prefix).
    pub long: &'static str,
    pub short: Option<char>,
    pub kind: Kind,
    /// The usage list's help text.
    pub help: &'static str,
}

const fn sw(long: &'static str, short: Option<char>, kind: Kind, help: &'static str) -> Switch {
    Switch {
        long,
        short,
        kind,
        help,
    }
}

/// Retail's sixteen (§2.3.2, C1–C16), with their verbatim help texts.
pub const RETAIL: [Switch; 16] = [
    sw(
        "user",
        Some('u'),
        Kind::Required,
        "<name> : Character Name you would like to play",
    ),
    sw(
        "create",
        Some('r'),
        Kind::Required,
        "<name> : Character Name you would like to create/play",
    ),
    sw(
        "zoneticket",
        Some('z'),
        Kind::Required,
        "<string>: Specify ticket data.",
    ),
    sw(
        "glsticketdirect",
        None,
        Kind::Required,
        "<ticket> : Raw GLS ticket data.",
    ),
    sw(
        "glsticket",
        None,
        Kind::Flag,
        "Tells the client to use GLS authentication.",
    ),
    sw(
        "migrationurl",
        None,
        Kind::DroppedIfSwitch,
        "<name> : Location of the account migration server",
    ),
    sw(
        "vgpassword",
        Some('v'),
        Kind::Required,
        "<pw> : Vanguard pw.",
    ),
    sw(
        "account",
        Some('a'),
        Kind::Required,
        "<string>: Specifies the account name to logon with.",
    ),
    sw(
        "debug",
        None,
        Kind::Required,
        "<32 bitfield>: Controls what kinds of debug outputs are enabled.",
    ),
    sw(
        "host",
        Some('h'),
        Kind::Required,
        "[host/IP]:Specifies where to find the server to talk to.",
    ),
    sw(
        "language",
        None,
        Kind::Required,
        "<string>: Language to run the client in.",
    ),
    sw(
        "outport",
        Some('q'),
        Kind::Required,
        "<1-65535>: Specify the outgoing network port to use.",
    ),
    sw(
        "port",
        Some('p'),
        Kind::Required,
        "<1-65535>: Specify the server port to contact. See 'host'",
    ),
    sw(
        "prefs",
        None,
        Kind::Required,
        "<string>: Specify the preferences file to use.",
    ),
    sw(
        "rodat",
        None,
        Kind::Optional,
        "Opens the DAT files readonly",
    ),
    sw(
        "usemem",
        None,
        Kind::Flag,
        "Enables the use of the memory manager.",
    ),
];

/// acre's own switches — long names only, written in retail's style (`-name value` or
/// `--name value`, case-insensitive). The help texts are ours. Item PUB2: the `--probe-*`
/// switches exist only with the `probes` feature (the workshop default).
pub const ACRE: &[Switch] = &[
    sw(
        "character",
        None,
        Kind::Required,
        "<name>: acre: enter this character unattended (the probes).",
    ),
    sw(
        "enter",
        None,
        Kind::Required,
        "<name>: acre: the interactive client; the selection screen enters this character on its first list (a launcher's pick).",
    ),
    sw(
        "install",
        None,
        Kind::Required,
        "<dir>: acre: the Asheron's Call install (else acre.exe's own folder when it holds the DATs, else $AC_INSTALL).",
    ),
    sw(
        "size",
        None,
        Kind::Required,
        "<WxH>: acre: the play resolution.",
    ),
    sw(
        "fullscreen",
        None,
        Kind::Flag,
        "acre: a full-screen display preference.",
    ),
    sw(
        "timeout-ms",
        None,
        Kind::Required,
        "<ms>: acre: the unattended login's deadline.",
    ),
    sw(
        "debug-line",
        None,
        Kind::Flag,
        "acre: draw /loc, the camera, the plan and the timing over the HUD (the full line).",
    ),
    sw(
        "debug-line=minimal",
        None,
        Kind::Flag,
        "acre: draw only the frame-rate figures (fps, ms, worst) over the HUD.",
    ),
    sw(
        "debug-log",
        None,
        Kind::Flag,
        "acre: keep the presentation ledger (the world-entry check's login window).",
    ),
    sw(
        "capture",
        None,
        Kind::Flag,
        "acre: the screenshot key also writes the debug capture (PNG + sidecar).",
    ),
    sw(
        "trace-steps",
        None,
        Kind::Flag,
        "acre: print the player's every free quantum.",
    ),
    sw("trace-wire", None, Kind::Flag, "acre: print the wire."),
    sw("trace-chat", None, Kind::Flag, "acre: print the chat band."),
    sw(
        "no-audio-device",
        None,
        Kind::Flag,
        "acre: run without an audio device.",
    ),
    sw(
        "log",
        None,
        Kind::Flag,
        "acre: the dist build tees the console to a file only with this (other builds always do).",
    ),
    sw(
        "no-console-log",
        None,
        Kind::Flag,
        "acre: do not tee the console to a file.",
    ),
    sw(
        "version",
        None,
        Kind::Flag,
        "acre: print `acre <version> (<sha>)` and exit.",
    ),
    sw(
        "console-log",
        None,
        Kind::Required,
        "<dir>: acre: tee the console into this folder (else the user folder's acre-debug).",
    ),
    sw(
        "chat-line",
        None,
        Kind::Required,
        "<text>: acre: type this line once in the world (repeatable).",
    ),
    sw(
        "place",
        None,
        Kind::Required,
        "<WID:X,Y,WxH>: acre: place one window, save, log off.",
    ),
    sw(
        "reveal-degrades",
        None,
        Kind::Flag,
        "acre: the degrade reveal.",
    ),
    sw(
        "landscape-draw-distance",
        None,
        Kind::Required,
        "<n>: acre: Render.LandscapeDrawDistance.",
    ),
    sw(
        "draw-distance",
        None,
        Kind::Required,
        "<n>: acre: the same as landscape-draw-distance.",
    ),
    sw(
        "landscape-texture-detail",
        None,
        Kind::Required,
        "<n>: acre: Render.LandscapeTextureDetail.",
    ),
    sw(
        "environment-texture-detail",
        None,
        Kind::Required,
        "<n>: acre: Render.EnvironmentTextureDetail.",
    ),
    sw(
        "texture-filtering",
        None,
        Kind::Required,
        "<n>: acre: Render.TextureFiltering.",
    ),
    sw(
        "automatic-degrades",
        None,
        Kind::Required,
        "<bool>: acre: Render.AutomaticDegrades.",
    ),
    sw(
        "graphics-performance",
        None,
        Kind::Required,
        "<f>: acre: Render.GraphicsPerformance.",
    ),
    sw(
        "degrade-distance",
        None,
        Kind::Required,
        "<f>: acre: Render.DegradeDistance.",
    ),
    sw(
        "world-shot",
        None,
        Kind::Required,
        "<dir>: acre: one picture of the live world, then log off.",
    ),
    sw(
        "world-shot-at",
        None,
        Kind::Required,
        "<loc>: acre: the offline replay's position (no login).",
    ),
    sw(
        "world-shot-eye",
        None,
        Kind::Required,
        "<loc>: acre: the offline replay's eye.",
    ),
    sw(
        "world-shot-viewport",
        None,
        Kind::Required,
        "<X,Y,W,H>: acre: the offline replay's viewport.",
    ),
    sw(
        "world-shot-clock",
        None,
        Kind::Required,
        "<s>: acre: the offline replay's clock.",
    ),
    sw(
        "world-shot-prefs",
        None,
        Kind::Required,
        "<Key=v;...>: acre: the offline replay's render preferences (a sidecar's).",
    ),
    sw(
        "world-shot-markers",
        None,
        Kind::Required,
        "<L ...;P ...>: acre: host markers drawn into the offline replay (item EXT19).",
    ),
    sw(
        "world-shot-orbit",
        None,
        Kind::Required,
        "<n>: acre: the capture's orbit.",
    ),
    sw(
        "hud-shot",
        None,
        Kind::Required,
        "<dir>: acre: the panel set over the world picture.",
    ),
    sw(
        "frame-timing",
        None,
        Kind::Required,
        "<s>: acre: time every frame for this long, then log off.",
    ),
    #[cfg(feature = "probes")]
    sw("probe", None, Kind::Flag, "acre: the login probe."),
    #[cfg(feature = "probes")]
    sw(
        "probe-indoor",
        None,
        Kind::Flag,
        "acre: probe an indoor position.",
    ),
    #[cfg(feature = "probes")]
    sw(
        "probe-packorder",
        None,
        Kind::Flag,
        "acre: probe the relogin container order.",
    ),
    #[cfg(feature = "probes")]
    sw(
        "probe-frontend",
        None,
        Kind::Required,
        "<dir>: acre: the pre-world round trip.",
    ),
    #[cfg(feature = "probes")]
    sw("probe-logoff", None, Kind::Flag, "acre: probe the log-off."),
    #[cfg(feature = "probes")]
    sw(
        "probe-portal",
        None,
        Kind::Flag,
        "acre: probe portal space.",
    ),
    #[cfg(feature = "probes")]
    sw(
        "probe-seam",
        None,
        Kind::Required,
        "<dir>: acre: probe a block seam.",
    ),
    #[cfg(feature = "probes")]
    sw("probe-door", None, Kind::Flag, "acre: probe a door."),
    #[cfg(feature = "probes")]
    sw(
        "probe-door-stay",
        None,
        Kind::Flag,
        "acre: the door probe, staying.",
    ),
    #[cfg(feature = "probes")]
    sw(
        "probe-door-control",
        None,
        Kind::Flag,
        "acre: the door probe's control leg.",
    ),
    #[cfg(feature = "probes")]
    sw(
        "probe-door-shots",
        None,
        Kind::Required,
        "<dir>: acre: the door probe's pictures.",
    ),
    #[cfg(feature = "probes")]
    sw("probe-unequip", None, Kind::Flag, "acre: probe an unequip."),
    #[cfg(feature = "probes")]
    sw(
        "probe-threshold",
        None,
        Kind::Required,
        "<dir>: acre: probe a threshold.",
    ),
    #[cfg(feature = "probes")]
    sw(
        "probe-d1",
        None,
        Kind::Required,
        "<s>: acre: the two-wielder probe.",
    ),
    #[cfg(feature = "probes")]
    sw(
        "probe-d1-at",
        None,
        Kind::Required,
        "<loc>: acre: its stance.",
    ),
    #[cfg(feature = "probes")]
    sw("probe-d3", None, Kind::Required, "<n>: acre: the D3 probe."),
    #[cfg(feature = "probes")]
    sw(
        "probe-d3-at",
        None,
        Kind::Required,
        "<loc>: acre: its stance.",
    ),
    #[cfg(feature = "probes")]
    sw(
        "probe-ui",
        None,
        Kind::Required,
        "<dir>: acre: the live UI gate.",
    ),
    #[cfg(feature = "probes")]
    sw(
        "probe-rows",
        None,
        Kind::Required,
        "<keys|list>: acre: the UI gate's rows.",
    ),
    #[cfg(feature = "probes")]
    sw(
        "probe-watchdog",
        None,
        Kind::Required,
        "<s>: acre: a UI-gate row's budget.",
    ),
];

/// `ArgumentParser::m_prefixes` — `-` and `/` (§2.3.4 item 1).
const PREFIXES: [char; 2] = ['-', '/'];

/// `IsCommandLineArgument`: the first character is a prefix.
pub fn is_switch(tok: &str) -> bool {
    tok.starts_with(PREFIXES)
}

/// `ConvertCommandLineToArgList` (§2.3.3). `None` = an unclosed quote: retail returns 1 at
/// once with no message.
pub fn tokenize(line: &str) -> Option<Vec<String>> {
    let mut out = Vec::new();
    let mut cur: Option<String> = None;
    let mut quoted = false;
    for c in line.chars() {
        match c {
            '"' => quoted = !quoted,
            ' ' if !quoted => {
                if let Some(t) = cur.take() {
                    out.push(t);
                }
            }
            _ => cur.get_or_insert_with(String::new).push(c),
        }
    }
    if quoted {
        return None;
    }
    if let Some(t) = cur {
        out.push(t);
    }
    Some(out)
}

/// `FindByShortCmd` / `FindByLongCmd` over both tables (§2.3.4 item 2).
pub fn find(tok: &str) -> Option<&'static Switch> {
    find_in(tok, ACRE)
}

/// [`find`] over retail's sixteen and the caller's OWN table (item DP2: the headless
/// `acre` binary's switches, which acre does not take).
pub fn find_in(tok: &str, own: &'static [Switch]) -> Option<&'static Switch> {
    let mut chars = tok.chars();
    let prefix = chars.next()?;
    let rest = chars.as_str();
    let all = || RETAIL.iter().chain(own.iter());
    let long = |name: &str| all().find(|s| s.long.eq_ignore_ascii_case(name));
    if let Some(name) = rest.strip_prefix(prefix) {
        return long(name);
    }
    let mut r = rest.chars();
    if let (Some(c), None) = (r.next(), r.next()) {
        if let Some(s) = all().find(|s| s.short == Some(c)) {
            return Some(s);
        }
    }
    long(rest)
}

/// What a parse did: the error the box shows (`Some("")` = the usage list alone, `-?`), or
/// `None` for a clean walk.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Outcome {
    pub error: Option<String>,
}

/// `ArgumentParser::ParseArgs` over `tokens` (token 0, the program, already dropped).
/// `eval(switch, value)` is the evaluator chain; an `Err` fails the token (its text replaces
/// the error). Every token is walked whatever fails (§2.3.4 item 8).
pub fn parse(
    tokens: &[String],
    eval: impl FnMut(&'static Switch, &str) -> Result<(), String>,
) -> Outcome {
    parse_in(tokens, ACRE, eval)
}

/// [`parse`] over retail's sixteen and the caller's own table ([`find_in`]).
pub fn parse_in(
    tokens: &[String],
    own: &'static [Switch],
    mut eval: impl FnMut(&'static Switch, &str) -> Result<(), String>,
) -> Outcome {
    let mut out = Outcome::default();
    let fail = |out: &mut Outcome, e: String| out.error = Some(e);
    let mut pending: Option<(&'static Switch, &str)> = None;
    for idx in 0..=tokens.len() {
        let end = idx == tokens.len();
        let tok = if end { "" } else { tokens[idx].as_str() };
        if let Some((s, written)) = pending.take() {
            match s.kind {
                Kind::Required => {
                    if end {
                        fail(&mut out, format!("Argument {written} requires parameter"));
                    } else if let Err(e) = eval(s, tok) {
                        fail(&mut out, e);
                    }
                    continue;
                }
                Kind::Optional | Kind::DroppedIfSwitch => {
                    if !end && !is_switch(tok) {
                        if let Err(e) = eval(s, tok) {
                            fail(&mut out, e);
                        }
                        continue;
                    }
                    if s.kind == Kind::Optional {
                        if let Err(e) = eval(s, "") {
                            fail(&mut out, e);
                        }
                    }
                }
                Kind::Flag => {}
            }
        }
        if end {
            break;
        }
        if !is_switch(tok) {
            fail(&mut out, format!("Argument '{tok}' unknown"));
            continue;
        }
        match find_in(tok, own) {
            None => {
                let rest: String = tok.chars().skip(1).collect();
                // `-?` / `--?` set an EMPTY error: the usage list alone (§2.3.4 item 7).
                let bare = rest.trim_start_matches(PREFIXES);
                fail(
                    &mut out,
                    if bare == "?" {
                        String::new()
                    } else {
                        format!("Unrecognized argument '{rest}'")
                    },
                );
            }
            Some(s) if s.kind == Kind::Flag => {
                if let Err(e) = eval(s, "") {
                    fail(&mut out, e);
                }
            }
            Some(s) => pending = Some((s, tok)),
        }
    }
    out
}

/// `gmClient::OnCommandLineEvaluationDone` (§2.3.6), in its order.
pub fn done_check(account: &str, host: &str) -> Result<(), String> {
    if account.is_empty() {
        return Err("You must specify an account name".into());
    }
    if host.is_empty() {
        return Err("You must specify a host name".into());
    }
    Ok(())
}

/// The usage list (§2.3.1 step 4): every switch sorted by long name case-insensitively, the
/// short form `-x` or blanks, `, `, `--name`, then the help text word-wrapped.
/// [DERIVED — §2.3.8 (a): the column widths and the wrap width are UNKNOWN; ours pads the
/// name field to 0x16 columns (the width the line builder reserves) and wraps at 79.]
pub fn usage() -> String {
    const FIELD: usize = 0x16;
    const WRAP: usize = 79;
    let mut all: Vec<&Switch> = RETAIL.iter().chain(ACRE.iter()).collect();
    all.sort_by_key(|s| s.long.to_ascii_lowercase());
    let mut out = String::new();
    for s in all {
        let short = s.short.map_or("  ".to_string(), |c| format!("-{c}"));
        let head = format!("{short}, --{}", s.long);
        let mut line = format!("{head:<FIELD$} ");
        let indent = line.len();
        for word in s.help.split(' ') {
            if line.len() + word.len() > WRAP && line.len() > indent {
                out.push_str(line.trim_end());
                out.push('\n');
                line = " ".repeat(indent);
            }
            line.push_str(word);
            line.push(' ');
        }
        out.push_str(line.trim_end());
        out.push('\n');
    }
    out
}

/// The box's whole text: the error, a blank line, the usage list (§2.3.1 step 4).
pub fn error_text(error: &str) -> String {
    format!("{error}\n\n{}", usage())
}

/// `strtol(value, 0, 0)` — base 0 (`0x` hex, a leading `0` octal, else decimal), leading
/// white space skipped, the longest valid prefix read, 0 when there is none, clamped to the
/// `long` range as the CRT does (§2.3.4 item 5).
pub fn strtol0(s: &str) -> i32 {
    let (neg, mag) = strto_digits(s);
    let v = if neg { -(mag as i128) } else { mag as i128 };
    v.clamp(i32::MIN as i128, i32::MAX as i128) as i32
}

/// `strtoul(value, 0, 0)` — the same digits; a `-` negates in the unsigned range, an
/// overflow gives `ULONG_MAX`.
pub fn strtoul0(s: &str) -> u32 {
    let (neg, mag) = strto_digits(s);
    if mag > u32::MAX as u128 {
        return u32::MAX;
    }
    let v = mag as u32;
    if neg {
        v.wrapping_neg()
    } else {
        v
    }
}

fn strto_digits(s: &str) -> (bool, u128) {
    let b = s
        .trim_start_matches([' ', '\t', '\n', '\r', '\x0B', '\x0C'])
        .as_bytes();
    let mut i = 0;
    let neg = match b.first() {
        Some(b'-') => {
            i = 1;
            true
        }
        Some(b'+') => {
            i = 1;
            false
        }
        _ => false,
    };
    let (base, start) = if b.get(i) == Some(&b'0')
        && matches!(b.get(i + 1), Some(b'x' | b'X'))
        && b.get(i + 2).is_some_and(u8::is_ascii_hexdigit)
    {
        (16, i + 2)
    } else if b.get(i) == Some(&b'0') {
        (8, i)
    } else {
        (10, i)
    };
    let mut mag: u128 = 0;
    for &c in &b[start..] {
        let d = match c {
            b'0'..=b'9' => u32::from(c - b'0'),
            b'a'..=b'f' => u32::from(c - b'a') + 10,
            b'A'..=b'F' => u32::from(c - b'A') + 10,
            _ => break,
        };
        if d >= base {
            break;
        }
        mag = mag
            .saturating_mul(u128::from(base))
            .saturating_add(u128::from(d));
        mag = mag.min(u128::from(u64::MAX));
    }
    (neg, mag)
}

/// `ClientNet::InitAddresses`' host string (§2.3.7): cut at the first `,`, then at the first
/// `:`; a `:` replaces the `-p` port with `strtoul` of what follows, 0 → 7304. Returns
/// (the host to resolve, the server port).
pub fn server_address(host: &str, port: i32) -> (String, u16) {
    let host = host.split(',').next().unwrap_or("");
    match host.split_once(':') {
        Some((h, p)) => {
            let n = strtoul0(p);
            (h.to_string(), if n == 0 { DEFAULT_PORT } else { n as u16 })
        }
        None => (host.to_string(), port as u16),
    }
}

/// C13's constructor default, `0x1C88`.
pub const DEFAULT_PORT: u16 = 7304;

/// The process's command line as retail reads it: `GetCommandLineW` whole, cut by
/// [`tokenize`], token 0 dropped. `None` = an unclosed quote.
/// [DERIVED — off Windows there is no raw command line: the shell has already split the words,
/// so the OS's argument list is taken as the tokens (quotes already consumed by the shell).]
pub fn process_tokens() -> Option<Vec<String>> {
    #[cfg(windows)]
    {
        // SAFETY: `GetCommandLineW` returns a pointer to the process's own NUL-terminated
        // command line, valid for the process's life; it is read up to its NUL and copied.
        let line = unsafe {
            let p = windows_sys::Win32::System::Environment::GetCommandLineW();
            let mut n = 0;
            while *p.add(n) != 0 {
                n += 1;
            }
            String::from_utf16_lossy(std::slice::from_raw_parts(p, n))
        };
        tokenize(&line).map(|t| t.into_iter().skip(1).collect())
    }
    #[cfg(not(windows))]
    {
        Some(std::env::args().skip(1).collect())
    }
}

/// `-glsticket` (C5, §2.3.2): read `HKEY_CURRENT_USER\Software\Turbine\ac1` value `GLSTicket`
/// and, if the read succeeded, delete that value. `None` when there is no such value.
pub fn take_registry_gls_ticket() -> Option<String> {
    #[cfg(windows)]
    {
        use windows_sys::Win32::System::Registry::{
            RegCloseKey, RegDeleteValueW, RegOpenKeyExW, RegQueryValueExW, HKEY, HKEY_CURRENT_USER,
            KEY_READ, KEY_SET_VALUE,
        };
        let w = |s: &str| s.encode_utf16().chain([0]).collect::<Vec<u16>>();
        let (path, name) = (w("Software\\Turbine\\ac1"), w("GLSTicket"));
        // SAFETY: every pointer handed to the registry calls is a live local buffer of the
        // stated length; the key is closed on every path.
        unsafe {
            let mut key: HKEY = std::ptr::null_mut();
            if RegOpenKeyExW(
                HKEY_CURRENT_USER,
                path.as_ptr(),
                0,
                KEY_READ | KEY_SET_VALUE,
                &mut key,
            ) != 0
            {
                return None;
            }
            let mut len: u32 = 0;
            let mut kind: u32 = 0;
            let mut got = None;
            if RegQueryValueExW(
                key,
                name.as_ptr(),
                std::ptr::null(),
                &mut kind,
                std::ptr::null_mut(),
                &mut len,
            ) == 0
            {
                let mut buf = vec![0u8; len as usize];
                if RegQueryValueExW(
                    key,
                    name.as_ptr(),
                    std::ptr::null(),
                    &mut kind,
                    buf.as_mut_ptr(),
                    &mut len,
                ) == 0
                {
                    buf.truncate(len as usize);
                    let units: Vec<u16> = buf
                        .chunks_exact(2)
                        .map(|c| u16::from_le_bytes([c[0], c[1]]))
                        .collect();
                    let s = String::from_utf16_lossy(&units);
                    got = Some(s.trim_end_matches('\0').to_string());
                    RegDeleteValueW(key, name.as_ptr());
                }
            }
            RegCloseKey(key);
            got
        }
    }
    #[cfg(not(windows))]
    {
        None
    }
}

/// The error box (§2.3.1 step 4): `PlatformString::DisplayString(…, dsError)` — on Windows a
/// message box, elsewhere stderr; the text also goes to stderr on Windows so a scripted
/// launch sees it. [DERIVED — §2.3.8 (a): the box's frame and title are UNKNOWN; ours is a
/// plain `MB_OK | MB_ICONERROR` box titled "acre".]
pub fn show_error_box(text: &str) {
    eprintln!("{text}");
    #[cfg(windows)]
    {
        use windows_sys::Win32::UI::WindowsAndMessaging::{MessageBoxW, MB_ICONERROR, MB_OK};
        let body: Vec<u16> = text.encode_utf16().chain([0]).collect();
        let title: Vec<u16> = "acre".encode_utf16().chain([0]).collect();
        // SAFETY: both strings are NUL-terminated local buffers alive for the call.
        unsafe {
            MessageBoxW(
                std::ptr::null_mut(),
                body.as_ptr(),
                title.as_ptr(),
                MB_OK | MB_ICONERROR,
            );
        }
    }
}

/// What retail's sixteen switches write (§2.3.2's targets), with the constructor defaults.
/// `-language` and `-rodat` are read at boot (`locallang::init_database`,
/// `ac_dat::container::set_read_only`; item LF2, §2.3.8 (c)).
/// [DERIVED — `-debug`, `-migrationurl`, `-usemem`, `-u`, `-r`, `-z` are stored and read by
/// nothing here: §2.3.8 (b) / (c) find no reader of five (`-u`/`-r`/`-z`, `-migrationurl`,
/// `-usemem`), and `-debug`'s bit meanings are UNKNOWN.]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Launch {
    /// C8 — `Client+0x74`, lowercased in place.
    pub account: String,
    /// C10 — `m_hostName`, as given (cut by [`server_address`] at connect).
    pub host: String,
    /// C13 — the server port, default 7304, no range check.
    pub port: i32,
    /// C7 — `m_strVGPassword`, as typed.
    pub password: String,
    /// C4 / C5 — the GLS ticket.
    pub gls_ticket: String,
    /// C12 — the local port; 0 = not given.
    pub outport: i32,
    /// C14 — the preferences file (§2.2).
    pub prefs: Option<String>,
    /// C1 / C2 / C3 / C6 / C11 — stored, never read (§2.3.8 (b), (c)).
    pub user: String,
    pub create: String,
    pub zoneticket: String,
    pub migrationurl: String,
    pub language: String,
    /// C9 — the debug mask (`SetDebugFlags(m, on)` then `(~m, off)`).
    pub debug: u32,
    /// C15 — `Client+0x70`: 1 by default and when given with no value, 0 with any value.
    pub rodat: bool,
    /// C16 — stores 1.
    pub usemem: bool,
}

impl Default for Launch {
    fn default() -> Self {
        Launch {
            account: String::new(),
            host: String::new(),
            port: i32::from(DEFAULT_PORT),
            password: String::new(),
            gls_ticket: String::new(),
            outport: 0,
            prefs: None,
            user: String::new(),
            create: String::new(),
            zoneticket: String::new(),
            migrationurl: String::new(),
            language: String::new(),
            debug: 0,
            rodat: true,
            usemem: false,
        }
    }
}

impl Launch {
    /// The generic store then the class evaluators (§2.3.4 item 5, §2.3.5) for a RETAIL switch.
    /// `Ok(false)` = not one of retail's (the caller's own table then evaluates it).
    pub fn eval(&mut self, s: &Switch, v: &str) -> Result<bool, String> {
        match s.long {
            "user" => self.user = v.into(),
            "create" => self.create = v.into(),
            "zoneticket" => self.zoneticket = v.into(),
            "glsticketdirect" => self.gls_ticket = v.into(),
            "glsticket" => {
                if let Some(t) = take_registry_gls_ticket() {
                    self.gls_ticket = t;
                }
            }
            "migrationurl" => self.migrationurl = v.into(),
            "vgpassword" => self.password = v.into(),
            "account" => self.account = v.to_lowercase(),
            "debug" => self.debug = strtoul0(v),
            "host" => self.host = v.into(),
            "language" => self.language = v.into(),
            "outport" => {
                self.outport = strtol0(v);
                if !(1..=65535).contains(&self.outport) {
                    return Err("Client port must be between 1 and 65535".into());
                }
            }
            "port" => self.port = strtol0(v),
            "prefs" => self.prefs = Some(v.into()),
            "rodat" => self.rodat = v.is_empty(),
            "usemem" => self.usemem = true,
            _ => return Ok(false),
        }
        Ok(true)
    }
}

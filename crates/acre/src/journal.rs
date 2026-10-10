//! The quest journal's pages and its file — `ui/journal.md` §1–§3 (A·R328, item JN1).
//!
//! Everything here is pure: the `PageInfo` record, `gmJournalUI::SavePages` /
//! `LoadPages` over bytes, the string narrowing, and the texts the two panels show
//! (the location, the timer, the page-list order and search). The panels' state and
//! their buttons are `crate::play::journal`.
//!
//! **The one process-global vector.** Retail keeps the pages in `g_JournalPages`, which
//! outlives a character session (§4.1): a character with no file logged in after one
//! with pages is shown — and on the next show / hide writes into its OWN file — the
//! previous character's pages. [`PAGES`] is that global, so this client does the same.

use std::sync::Mutex;

/// `g_JournalPages` (§1) — the process-global page vector.
pub static PAGES: Mutex<Vec<Page>> = Mutex::new(Vec::new());

/// `PageInfo` (§1): the label (16), title (32), notes (2,048), the 1-based page number,
/// the timer (running + absolute expiry + the days / hours / minutes it was started
/// with) and the recorded location. A new page is all empty / zero / false.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Page {
    pub label: String,
    pub title: String,
    pub notes: String,
    pub number: i32,
    pub timer_running: bool,
    pub expiry: f64,
    pub days: i32,
    pub hours: i32,
    pub minutes: i32,
    pub location: bool,
    pub x: f64,
    pub y: f64,
}

/// `CreateJournalPath`'s name under ADR 0005 D3 (§2, §8): retail's
/// `Journal-<world>-<character>.txt` with this client's `acre-` prefix — retail's own
/// file is never read or written.
pub fn file_name(world: &str, character: &str) -> String {
    format!("acre-Journal-{world}-{character}.txt")
}

/// `PStringBase<unsigned short>::to_spstring(0)` (§3.4): the system ANSI codepage; when a
/// character has no byte there, the WHOLE string is written with every character above
/// `0x7F` as `<%04x>`. [DERIVED — the ANSI codepage is the machine's (§9 item 2); this
/// client narrows by CP-1252, the reference machine's.]
pub fn narrow(s: &str) -> Vec<u8> {
    let bytes = ac_types::cp1252::encode(s);
    let fits = s
        .chars()
        .zip(ac_types::cp1252::decode(&bytes).chars())
        .all(|(a, b)| a == b);
    if fits {
        return bytes;
    }
    let mut out = Vec::new();
    for c in s.chars() {
        if u32::from(c) > 0x7F {
            out.extend(format!("<{:04x}>", u32::from(c)).bytes());
        } else {
            out.push(c as u8);
        }
    }
    out
}

/// `to_wpstring(0)` (§3.4): the ANSI bytes widened — the `<%04x>` form is NOT undone.
pub fn widen(bytes: &[u8]) -> String {
    ac_types::cp1252::decode(bytes).into_owned()
}

fn tf(b: bool) -> &'static str {
    if b {
        "TRUE"
    } else {
        "FALSE"
    }
}

/// `gmJournalUI::SavePages` (§3.1): every page, in vector order, as its twelve `sprintf`
/// lines and a blank line, CR LF (text mode), no header, the page number not written, a
/// note's line breaks written as TABs.
pub fn save(pages: &[Page]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut line = |bytes: &[u8]| {
        out.extend_from_slice(bytes);
        out.extend_from_slice(b"\r\n");
    };
    for p in pages {
        line(b"<NEWP>");
        line(&[b"<LABE> ".as_slice(), &narrow(&p.label)].concat());
        line(&[b"<TITL> ".as_slice(), &narrow(&p.title)].concat());
        line(&[b"<NOTE> ".as_slice(), &narrow(&p.notes.replace('\n', "\t"))].concat());
        line(format!("<DAYS> {}", p.days).as_bytes());
        line(format!("<HOUR> {}", p.hours).as_bytes());
        line(format!("<MINU> {}", p.minutes).as_bytes());
        line(format!("<LOC?> {}", tf(p.location)).as_bytes());
        line(format!("<LOCX> {:.6}", p.x).as_bytes());
        line(format!("<LOCY> {:.6}", p.y).as_bytes());
        line(format!("<TIM?> {}", tf(p.timer_running)).as_bytes());
        line(format!("<TIME> {:.6}", p.expiry).as_bytes());
        line(b"");
    }
    out
}

/// `sscanf("%d")` on a token: an optional sign and the leading digits; `None` when no digit
/// matched.
fn scan_int(tok: &str) -> Option<i32> {
    let t = tok.trim_start();
    let (sign, rest) = match t.as_bytes().first() {
        Some(b'-') => (-1i64, &t[1..]),
        Some(b'+') => (1, &t[1..]),
        _ => (1, t),
    };
    let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
    if digits.is_empty() {
        return None;
    }
    let v: i64 = digits.parse().unwrap_or(i64::MAX);
    Some((sign * v).clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32)
}

/// `sscanf("%lf")` on a token: the longest leading float literal; `None` when none.
fn scan_float(tok: &str) -> Option<f64> {
    let t = tok.trim_start();
    (1..=t.len())
        .rev()
        .filter(|&n| t.is_char_boundary(n))
        .find_map(|n| t[..n].parse::<f64>().ok().filter(|v| v.is_finite()))
}

/// What a load did (§3.2).
#[derive(Debug, Clone, PartialEq)]
pub enum Loaded {
    /// `fopen` failed: the vector is NOT touched.
    NoFile,
    /// The file was read; the vector is replaced by these pages.
    Pages(Vec<Page>),
    /// The first token was not `<NEWP>`: the vector is emptied and *"Problem loading
    /// journal: Your journal file does not create a new page!"* printed at chat type 0x1A.
    NoNewPage,
}

/// `LoadPages`' refusal line (§3.2 step 2.2).
pub const NO_NEW_PAGE: &str =
    "Problem loading journal: Your journal file does not create a new page!";

/// `gmJournalUI::LoadPages` over the file's bytes (§3.2): text mode (CR LF → LF), `fgets`
/// in 2,099-character chunks, `strtok` on `" \t\n\r"`, exact tags, `<PNUM>` discarded,
/// the string tags' value = the rest of the line after the one delimiter that ended the
/// tag (a note's TAB → `\n`), numbers stored only when they scan, `TRUE` exactly.
pub fn load(bytes: &[u8]) -> Loaded {
    let text: Vec<u8> = {
        let mut v = Vec::with_capacity(bytes.len());
        let mut i = 0;
        while i < bytes.len() {
            if bytes[i] == b'\r' && bytes.get(i + 1) == Some(&b'\n') {
                i += 1;
                continue;
            }
            v.push(bytes[i]);
            i += 1;
        }
        v
    };
    // `fgets(buf, 0x834)`: at most 2,099 bytes per read, the newline included.
    let mut lines: Vec<&[u8]> = Vec::new();
    let mut rest = text.as_slice();
    while !rest.is_empty() {
        let end = rest
            .iter()
            .position(|&b| b == b'\n')
            .map_or(rest.len(), |p| p + 1)
            .min(0x833);
        lines.push(&rest[..end]);
        rest = &rest[end..];
    }
    let delims = |b: u8| b == b' ' || b == b'\t' || b == b'\n' || b == b'\r';
    let mut pages: Vec<Page> = Vec::new();
    for raw in lines {
        // `strtok(line, " \t\n\r")`.
        let start = raw.iter().position(|&b| !delims(b));
        let Some(start) = start else { continue };
        let tok_end = raw[start..]
            .iter()
            .position(|&b| delims(b))
            .map_or(raw.len(), |p| start + p);
        let tok = &raw[start..tok_end];
        // After the token: the delimiter that ended it was overwritten; resume past it.
        let after = if tok_end < raw.len() {
            &raw[tok_end + 1..]
        } else {
            &raw[raw.len()..]
        };
        if pages.is_empty() && tok != b"<NEWP>" {
            return Loaded::NoNewPage;
        }
        // The next `" \t\n\r"` token of the rest.
        let next_tok = || -> Option<String> {
            let s = after.iter().position(|&b| !delims(b))?;
            let e = after[s..]
                .iter()
                .position(|&b| delims(b))
                .map_or(after.len(), |p| s + p);
            Some(String::from_utf8_lossy(&after[s..e]).into_owned())
        };
        // `strtok(NULL, "\n\r")`: skip leading CR / LF, then to the next CR / LF.
        let rest_of_line = || -> String {
            let s = after
                .iter()
                .position(|&b| b != b'\n' && b != b'\r')
                .unwrap_or(after.len());
            let e = after[s..]
                .iter()
                .position(|&b| b == b'\n' || b == b'\r')
                .map_or(after.len(), |p| s + p);
            widen(&after[s..e])
        };
        match tok {
            b"<NEWP>" => {
                let n = pages.len() as i32 + 1;
                pages.push(Page {
                    number: n,
                    ..Page::default()
                });
                continue;
            }
            b"<PNUM>" => continue,
            _ => {}
        }
        let Some(p) = pages.last_mut() else {
            continue;
        };
        match tok {
            b"<LABE>" => p.label = rest_of_line(),
            b"<TITL>" => p.title = rest_of_line(),
            b"<NOTE>" => p.notes = rest_of_line().replace('\t', "\n"),
            b"<DAYS>" => {
                if let Some(v) = next_tok().as_deref().and_then(scan_int) {
                    p.days = v;
                }
            }
            b"<HOUR>" => {
                if let Some(v) = next_tok().as_deref().and_then(scan_int) {
                    p.hours = v;
                }
            }
            b"<MINU>" => {
                if let Some(v) = next_tok().as_deref().and_then(scan_int) {
                    p.minutes = v;
                }
            }
            b"<LOCX>" => {
                if let Some(v) = next_tok().as_deref().and_then(scan_float) {
                    p.x = v;
                }
            }
            b"<LOCY>" => {
                if let Some(v) = next_tok().as_deref().and_then(scan_float) {
                    p.y = v;
                }
            }
            b"<TIME>" => {
                if let Some(v) = next_tok().as_deref().and_then(scan_float) {
                    p.expiry = v;
                }
            }
            // [DERIVED — a missing token reads through a null pointer in retail (§3.2); here
            // it reads as FALSE.]
            b"<LOC?>" => p.location = next_tok().as_deref() == Some("TRUE"),
            b"<TIM?>" => p.timer_running = next_tok().as_deref() == Some("TRUE"),
            _ => {}
        }
    }
    Loaded::Pages(pages)
}

/// `wcstoul(text, NULL, 0)` as `SaveThisPage` / `ResetTimer` read the three small boxes
/// (§4.3): base 0 — a leading `0x` is hex, a leading `0` octal (so `08` / `09` read as 0),
/// else decimal; empty or no digits = 0.
pub fn wcstoul0(text: &str) -> i32 {
    let t = text.trim_start();
    let (radix, body) = if let Some(r) = t.strip_prefix("0x").or_else(|| t.strip_prefix("0X")) {
        (16, r)
    } else if t.starts_with('0') {
        (8, t)
    } else {
        (10, t)
    };
    let digits: String = body.chars().take_while(|c| c.is_digit(radix)).collect();
    u32::from_str_radix(&digits, radix).map_or(0, |v| v as i32)
}

/// `UpdateLocation` (§4.4): `None`, or `"%.1f%s, %.1f%s"` of |y| N/S and |x| E/W — the
/// letter empty on an exact 0.
pub fn location_text(recorded: bool, x: f64, y: f64) -> String {
    if !recorded {
        return "None".into();
    }
    let ns = if y < 0.0 {
        "S"
    } else if y > 0.0 {
        "N"
    } else {
        ""
    };
    let ew = if x < 0.0 {
        "W"
    } else if x > 0.0 {
        "E"
    } else {
        ""
    };
    format!("{:.1}{ns}, {:.1}{ew}", y.abs(), x.abs())
}

/// `ClientUISystem::DeltaTimeToString(n)` (§4.5): months (30 days), days, hours, minutes
/// written only when non-zero, the seconds always, the final space dropped.
pub fn delta_time_to_string(n: i64) -> String {
    let months = n / 2_592_000;
    let mut r = n % 2_592_000;
    let days = r / 86_400;
    r %= 86_400;
    let hours = r / 3_600;
    r %= 3_600;
    let minutes = r / 60;
    let seconds = r % 60;
    let mut s = String::new();
    for (v, u) in [(months, "mo"), (days, "d"), (hours, "h"), (minutes, "m")] {
        if v != 0 {
            s.push_str(&format!("{v}{u} "));
        }
    }
    s.push_str(&format!("{seconds}s"));
    s
}

/// `GetTimerText(running, expiry)` (§4.5): `None`; else the time left, or `Ready`.
pub fn timer_text(running: bool, expiry: f64, now: f64) -> String {
    if !running || expiry <= 0.0 {
        return "None".into();
    }
    let n = (expiry - now).trunc() as i64;
    if n > 0 {
        delta_time_to_string(n)
    } else {
        "Ready".into()
    }
}

/// The page list's sort criterion (§5): 0 page number, 1 title, 2 label, 3 timer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SortBy {
    #[default]
    Number,
    Title,
    Label,
    Timer,
}

fn lower(s: &str) -> String {
    s.to_lowercase()
}

/// `SortPageList` (§5): page number ascending; title / label = `_wcslwr` copies by
/// `wcscmp` (case-insensitive, code-point order); timer = running pages first, earliest
/// expiry first, the rest by page number; `reverse` uses the `Reverse*` twins.
/// [DERIVED in the spec — the comparators; a stable sort keeps equal keys in vector order.]
pub fn sort(pages: &mut [Page], by: SortBy, reverse: bool) {
    use std::cmp::Ordering;
    let cmp = |a: &Page, b: &Page| -> Ordering {
        match by {
            SortBy::Number => a.number.cmp(&b.number),
            SortBy::Title => lower(&a.title).cmp(&lower(&b.title)),
            SortBy::Label => lower(&a.label).cmp(&lower(&b.label)),
            SortBy::Timer => match (a.timer_running, b.timer_running) {
                (true, false) => Ordering::Less,
                (false, true) => Ordering::Greater,
                (true, true) => a.expiry.partial_cmp(&b.expiry).unwrap_or(Ordering::Equal),
                (false, false) => a.number.cmp(&b.number),
            },
        }
    };
    pages.sort_by(|a, b| if reverse { cmp(b, a) } else { cmp(a, b) });
}

/// The page list's Search (§5): the pages whose label, title or notes contain the text,
/// all lower-cased; an empty search keeps all.
pub fn search(pages: &[Page], text: &str) -> Vec<Page> {
    let t = lower(text);
    pages
        .iter()
        .filter(|p| {
            t.is_empty()
                || lower(&p.label).contains(&t)
                || lower(&p.title).contains(&t)
                || lower(&p.notes).contains(&t)
        })
        .cloned()
        .collect()
}

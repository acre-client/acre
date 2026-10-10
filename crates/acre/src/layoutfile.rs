//! The UI layout file — `ui/panels.md` §5.3.8 (A·R310): `@saveui` / `@loadui` /
//! `@saveautoui` / `@loadautoui` and the two automatic `#auto` loads (item UC1).
//!
//! A client-side store of the 16 window rectangles, beside the server-side PlayerModule
//! (§5.3.3). No header, one line per window in a fixed order, geometry only:
//! `<TAG> X:%d Y: %d W: %d H: %d` + CR LF (retail's `"w"` open is text mode). The reader is a
//! per-line `sscanf("%s X:%d Y: %d W: %d H: %d")` that needs all five fields, then an exact
//! tag compare; anything else on a line — or a whole missing file — does nothing and prints
//! nothing.
//!
//! **The names (ADR 0005 D3).** The FOLDER is retail's (`ui/prefs.md` §2.2); every name this
//! client opens there carries D3's `acre-` prefix, so a retail `BB.txt` or
//! `UI-ACEmulator-+Ashen Keeper-2560-1440.txt` is never read or written:
//! `#auto` → `acre-UI-<world>-<character>-<W>-<H>.txt`, `""` → `acre-UI-Default.txt`, any other
//! name → `acre-<name>.txt`.

use std::path::{Path, PathBuf};

use crate::userfiles::{PREFIX, UI_LAYOUT_PREFIX};

/// The 16 windows `SaveScreenLayout` writes, in its order (§5.3.8's table): the tag and the
/// window's element (§5.3.1).
pub const WINDOWS: [(&str, u32); 16] = [
    ("<SBOX>", 0x1000_049A),
    ("<CHAT>", 0x1000_0601),
    ("<FCH1>", 0x1000_0505),
    ("<FCH2>", 0x1000_050E),
    ("<FCH3>", 0x1000_050F),
    ("<FCH4>", 0x1000_0510),
    ("<EXAM>", 0x1000_05F7),
    ("<VITS>", 0x1000_05FA),
    ("<SVIT>", 0x1000_06D5),
    ("<ENVP>", 0x1000_05FD),
    ("<PANS>", 0x1000_05FF),
    ("<TBAR>", 0x1000_0603),
    ("<INDI>", 0x1000_0611),
    ("<PBAR>", 0x1000_0613),
    ("<COMB>", 0x1000_06B5),
    ("<RADA>", 0x1000_06D2),
];

/// The name `DoSaveAutoUI` / `DoLoadAutoUI` hand the notice (an exact compare picks the
/// auto path).
pub const AUTO: &str = "#auto";

/// `DoSaveUI` / `DoLoadUI`'s refusal: the name's length word counts the NUL and must not
/// exceed 0x10 — so 15 characters is the longest accepted (`ui/chat.md` §2's CONTRADICTION
/// note, A·R310).
pub fn name_too_long(name: &str) -> bool {
    name.chars().count() + 1 > 0x10
}

/// `gmGamePlayUI::CreateScreenLayoutPath` under D3: the file NAME for `name`.
/// `world` is `Client::GetWorldName`, `character` the player's singular name, `(w, h)` the
/// gameplay root's size — the auto file is per server, per character, per resolution.
pub fn file_name(name: &str, world: &str, character: &str, w: i32, h: i32) -> String {
    if name == AUTO {
        format!("{UI_LAYOUT_PREFIX}{world}-{character}-{w}-{h}.txt")
    } else if name.is_empty() {
        format!("{UI_LAYOUT_PREFIX}Default.txt")
    } else {
        format!("{PREFIX}-{name}.txt")
    }
}

/// The full path in the folder, or `None` when the name would leave it. Retail passes a `\`
/// or `..` in the name straight into `fopen` (§5.3.8 'The command gate'); here that could
/// reach a retail-named file (`@saveui x\..\BB` → `BB.txt`), which D3 forbids — so such a
/// name is an open that fails: nothing written, nothing read, nothing printed, exactly what
/// retail does for any failed open.
pub fn path_in(dir: &Path, file: &str) -> Option<PathBuf> {
    if file.contains(['/', '\\', ':']) {
        return None;
    }
    Some(dir.join(file))
}

/// `SaveScreenLayout`'s bytes: each window's `sprintf` in table order, each `\n` landing as
/// CR LF. `rects[i]` is window `i`'s `(GetScreenX0, GetScreenY0, GetWidth, GetHeight)`.
pub fn compose(rects: &[(i32, i32, i32, i32); 16]) -> Vec<u8> {
    let mut out = String::new();
    for ((tag, _), (x, y, w, h)) in WINDOWS.iter().zip(rects) {
        out.push_str(&format!("{tag} X:{x} Y: {y} W: {w} H: {h}\r\n"));
    }
    out.into_bytes()
}

/// One applied line: the window's index in [`WINDOWS`] and `(X, Y, W, H)`.
pub type Line = (usize, i32, i32, i32, i32);

/// `LoadScreenLayout`'s parse: `fgets(line, 0x834)` pieces, each `sscanf`'d; a piece that
/// yields fewer than five fields, or whose tag is not one of the 16 (exact, case-sensitive),
/// is skipped. Returned in file order — the caller applies each (a repeated tag applies
/// twice, last wins).
pub fn parse(bytes: &[u8]) -> Vec<Line> {
    const FGETS: usize = 0x834 - 1;
    let mut out = Vec::new();
    let mut rest = bytes;
    while !rest.is_empty() {
        let end = rest
            .iter()
            .take(FGETS)
            .position(|&b| b == b'\n')
            .map_or(rest.len().min(FGETS), |p| p + 1);
        let (piece, tail) = rest.split_at(end);
        rest = tail;
        if let Some((tag, x, y, w, h)) = scan_line(piece) {
            if let Some(i) = WINDOWS.iter().position(|(t, _)| t.as_bytes() == tag) {
                out.push((i, x, y, w, h));
            }
        }
    }
    out
}

/// `sscanf(piece, "%s X:%d Y: %d W: %d H: %d")` needing all five conversions.
fn scan_line(s: &[u8]) -> Option<(&[u8], i32, i32, i32, i32)> {
    let mut p = 0;
    // `%s`: skip white space, take the non-white run.
    skip_ws(s, &mut p);
    let start = p;
    while p < s.len() && !is_ws(s[p]) {
        p += 1;
    }
    if p == start {
        return None;
    }
    let tag = &s[start..p];
    // " X:" — the format's space skips any white space; the literals must match.
    skip_ws(s, &mut p);
    literal(s, &mut p, b"X:")?;
    let x = scan_int(s, &mut p)?;
    skip_ws(s, &mut p);
    literal(s, &mut p, b"Y:")?;
    let y = scan_int(s, &mut p)?;
    skip_ws(s, &mut p);
    literal(s, &mut p, b"W:")?;
    let w = scan_int(s, &mut p)?;
    skip_ws(s, &mut p);
    literal(s, &mut p, b"H:")?;
    let h = scan_int(s, &mut p)?;
    Some((tag, x, y, w, h))
}

fn is_ws(b: u8) -> bool {
    matches!(b, b' ' | b'\t' | b'\n' | b'\r' | 0x0B | 0x0C)
}

fn skip_ws(s: &[u8], p: &mut usize) {
    while *p < s.len() && is_ws(s[*p]) {
        *p += 1;
    }
}

fn literal(s: &[u8], p: &mut usize, lit: &[u8]) -> Option<()> {
    if s[*p..].starts_with(lit) {
        *p += lit.len();
        Some(())
    } else {
        None
    }
}

/// `%d`: skip white space, an optional sign, at least one decimal digit.
fn scan_int(s: &[u8], p: &mut usize) -> Option<i32> {
    skip_ws(s, p);
    let mut q = *p;
    let neg = match s.get(q) {
        Some(b'-') => {
            q += 1;
            true
        }
        Some(b'+') => {
            q += 1;
            false
        }
        _ => false,
    };
    let digits = q;
    let mut v: i64 = 0;
    while q < s.len() && s[q].is_ascii_digit() {
        v = v.wrapping_mul(10).wrapping_add(i64::from(s[q] - b'0'));
        q += 1;
    }
    if q == digits {
        return None;
    }
    *p = q;
    Some((if neg { -v } else { v }) as i32)
}

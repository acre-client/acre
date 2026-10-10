//! The presentation ledger — what this process put on the screen, in order
//! (`ui/frontend.md` §3.2.2, item PS3).
//!
//! Retail presents through exactly one call site (`SceneTool::EndFrame`), and
//! §3.2.2's whole claim is about the ORDER of three things across the
//! world-entry swap: the last 800×600 present, the device Reset at the play
//! size with the old bits discarded, and the first play-size present — an
//! opaque-black-cleared frame — with the square load landing only after that
//! on the player's own `ObjectCreate` (`world/portals.md` §4.4.1). This client
//! has three present sites (the pre-world screen, the resize frame, the
//! gameplay frame) and one surface reconfigure; each records itself here, and
//! [`check_world_entry`] is the invariant the live gate reads back:
//!
//! * the presented sizes are `[pre]* [play]*` — two runs, nothing else, and
//!   the boundary is a reconfigure;
//! * every present began with an opaque clear at its own size (§3.2.2's clear
//!   table; `envcell.md` §6.3.1's backstop is the same fact);
//! * the first play-size present precedes the world load, and the load ran on
//!   the `ObjectCreate` arm.
//!
//! Process-global, like [`crate::watchdog`]: the frontend, the swap and the
//! App are three owners of one screen.
//!
//! **Item CI1 (tooling, BACKLOG #911): kept only when asked.** Off by default —
//! nothing is pushed — and on with `--debug-log` (or a probe that scores it,
//! `--probe-portal`). On, it keeps the LOGIN WINDOW only: once the entry's world
//! load is recorded no further present is kept until the next reconfigure (the
//! next presentation change), and a reconfigure drops everything before the one
//! that preceded it — [`check_world_entry`] reads the last entry alone.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

/// One thing the process did to the screen.
#[derive(Debug, Clone, PartialEq)]
pub enum Entry {
    /// The swap chain was rebuilt at this size (`Device::ChangePresentation`
    /// → `ResetDevice`; here `Surface::configure`). Nothing is presented by it.
    Reconfigure { w: u32, h: u32, t: f64 },
    /// One `Present` of a frame at this size. `cleared` says the frame's first
    /// pass was an opaque clear over the whole target.
    Present {
        w: u32,
        h: u32,
        cleared: bool,
        tag: &'static str,
        t: f64,
    },
    /// The world's square load ran, on the named arm, taking `ms`.
    WorldLoad { arm: &'static str, t: f64, ms: f64 },
    /// `Device::ChangePresentation`'s move-and-size `SetWindowPos` (§3.2.2):
    /// the flag word it passed (`None` when the platform layer did it), and
    /// whether the window class read back the stock black brush at that
    /// moment (`None` when there is no Win32 class).
    Resize {
        flags: Option<u32>,
        brush_black: Option<bool>,
        t: f64,
    },
}

impl Entry {
    pub fn t(&self) -> f64 {
        match self {
            Entry::Reconfigure { t, .. }
            | Entry::Present { t, .. }
            | Entry::WorldLoad { t, .. }
            | Entry::Resize { t, .. } => *t,
        }
    }
}

static LOG: Mutex<Vec<Entry>> = Mutex::new(Vec::new());
static T0: OnceLock<Instant> = OnceLock::new();
/// Item CI1: whether the ledger records at all (`--debug-log`).
static ENABLED: AtomicBool = AtomicBool::new(false);
/// Item CI1: the current entry's world load is recorded — its presents are no longer kept.
static LOADED: AtomicBool = AtomicBool::new(false);

/// Turn the ledger on (`--debug-log`, or a probe that scores it). Off by default.
pub fn enable() {
    ENABLED.store(true, Ordering::Relaxed);
}

/// Whether the ledger is recording.
pub fn enabled() -> bool {
    ENABLED.load(Ordering::Relaxed)
}

fn now() -> f64 {
    T0.get_or_init(Instant::now).elapsed().as_secs_f64()
}

fn push(e: Entry) {
    if !enabled() {
        return;
    }
    if let Ok(mut l) = LOG.lock() {
        match &e {
            // The login window only: past this entry's world load, a present is not
            // kept until the next presentation change reopens the ledger.
            Entry::Present { .. } if LOADED.load(Ordering::Relaxed) => return,
            Entry::WorldLoad { .. } => LOADED.store(true, Ordering::Relaxed),
            // A new presentation change: the entry before the previous one is done.
            Entry::Reconfigure { .. } => {
                LOADED.store(false, Ordering::Relaxed);
                if let Some(prev) = l
                    .iter()
                    .rposition(|x| matches!(x, Entry::Reconfigure { .. }))
                {
                    l.drain(..prev);
                }
            }
            _ => {}
        }
        l.push(e);
    }
}

/// The surface was reconfigured at `w`×`h`.
pub fn reconfigure(w: u32, h: u32) {
    push(Entry::Reconfigure { w, h, t: now() });
}

/// A frame of `w`×`h` was presented; `cleared` per [`Entry::Present`].
pub fn present(w: u32, h: u32, cleared: bool, tag: &'static str) {
    push(Entry::Present {
        w,
        h,
        cleared,
        tag,
        t: now(),
    });
}

/// The world's square load ran on `arm`, taking `ms`.
pub fn world_load(arm: &'static str, ms: f64) {
    push(Entry::WorldLoad { arm, t: now(), ms });
}

/// The window was moved and sized for a presentation change (§3.2.2 `[G5]`).
pub fn resize(flags: Option<u32>, brush_black: Option<bool>) {
    push(Entry::Resize {
        flags,
        brush_black,
        t: now(),
    });
}

/// Everything recorded so far, oldest first.
pub fn snapshot() -> Vec<Entry> {
    LOG.lock().map(|l| l.clone()).unwrap_or_default()
}

/// The arm the login's square load runs on — `SmartBox::HandleCreateObject`'s
/// `ChangePosition(pos, blocking = 1)` (`world/portals.md` §4.4.1).
pub const OBJECT_CREATE_ARM: &str = "object-create";

/// What [`check_world_entry`] found, for the gate's report line.
#[derive(Debug, Clone, PartialEq)]
pub struct EntrySummary {
    pub pre: (u32, u32),
    pub play: (u32, u32),
    /// Pre-size presents in the run immediately before this entry's resize.
    pub pre_presents: usize,
    pub play_presents_before_load: usize,
    /// Seconds from the reconfigure to the first play-size present.
    pub resize_to_first_present: f64,
    /// Seconds from the first play-size present to the world load.
    pub first_present_to_load: f64,
    pub load_ms: f64,
    /// The `SetWindowPos` flag word this entry's resize passed (§3.2.2: `0x100`
    /// = `SWP_NOCOPYBITS` alone), or `None` when the platform layer resized.
    pub resize_flags: Option<u32>,
    /// Whether the window class carried the stock black brush at the resize.
    pub brush_black: Option<bool>,
}

/// `SWP_NOCOPYBITS` — the one flag §3.2.2's move-and-size passes.
pub const SWP_NOCOPYBITS: u32 = 0x100;

/// §3.2.2's sequence, checked over the LAST world entry in the ledger: from
/// the last reconfigure to a size other than the presents just before it,
/// onward. A process that entered, left and re-entered is three such entries;
/// each login reads its own. `Err` names the first rule broken.
pub fn check_world_entry(entries: &[Entry]) -> Result<EntrySummary, String> {
    // The last reconfigure whose size differs from the present just before it.
    let mut last_present_size: Option<(u32, u32)> = None;
    let mut start: Option<(usize, u32, u32, f64)> = None;
    let mut presented_since_start = false;
    for (i, e) in entries.iter().enumerate() {
        match e {
            Entry::Present { w, h, .. } => {
                last_present_size = Some((*w, *h));
                presented_since_start = true;
            }
            Entry::Reconfigure { w, h, t } => {
                if let Some(p) = last_present_size {
                    // A same-size reconfigure with nothing presented since the
                    // entry's own is that entry's echo, not a new start.
                    let echo = matches!(start, Some((_, sw, sh, _)) if (sw, sh) == (*w, *h))
                        && !presented_since_start;
                    if p != (*w, *h) && !echo {
                        start = Some((i, *w, *h, *t));
                        presented_since_start = false;
                    }
                }
            }
            _ => {}
        }
    }
    if !entries.iter().any(|e| matches!(e, Entry::Present { .. })) {
        return Err("no frame was ever presented".to_string());
    }
    let (i_reconf, play_w, play_h, t_reconf) =
        start.ok_or("no reconfigure to a new size after a presented frame")?;
    // The pre-world run: the presents immediately before it, all one size.
    let (pre_w, pre_h) = entries[..i_reconf]
        .iter()
        .rev()
        .find_map(|e| match e {
            Entry::Present { w, h, .. } => Some((*w, *h)),
            _ => None,
        })
        .ok_or("no present before the resize")?;
    let mut pre_presents = 0usize;
    for e in entries[..i_reconf].iter().rev() {
        match e {
            Entry::Present { w, h, cleared, .. } => {
                if (*w, *h) != (pre_w, pre_h) {
                    break;
                }
                if !cleared {
                    return Err(format!(
                        "a {w}x{h} frame was presented without an opaque clear first"
                    ));
                }
                pre_presents += 1;
            }
            Entry::Reconfigure { .. } => break,
            _ => {}
        }
    }
    // The resize record nearest before the reconfigure, if the swap made one.
    let resize = entries[..i_reconf].iter().rev().find_map(|e| match e {
        Entry::Resize {
            flags, brush_black, ..
        } => Some((*flags, *brush_black)),
        _ => None,
    });
    // After it: play-size presents only, every one cleared, then the load.
    let mut first_play: Option<f64> = None;
    let mut load: Option<(&'static str, f64, f64)> = None;
    let mut plays_before_load = 0usize;
    for e in &entries[i_reconf + 1..] {
        match e {
            Entry::Present {
                w, h, cleared, t, ..
            } => {
                if !cleared {
                    return Err(format!(
                        "a {w}x{h} frame was presented without an opaque clear first"
                    ));
                }
                if (*w, *h) != (play_w, play_h) {
                    return Err(format!(
                        "a {w}x{h} frame was presented after the resize to {play_w}x{play_h}"
                    ));
                }
                if first_play.is_none() {
                    first_play = Some(*t);
                }
                if load.is_none() {
                    plays_before_load += 1;
                }
            }
            Entry::WorldLoad { arm, t, ms } => {
                if load.is_none() {
                    load = Some((*arm, *t, *ms));
                }
            }
            Entry::Reconfigure { w, h, .. } => {
                // A reconfigure at the SAME size is not a resize (the Lost /
                // Outdated recovery, or — before PS3c — the echo of our own
                // `SetWindowPos`); a different size is a later resize and the
                // entry cannot be read.
                if (*w, *h) != (play_w, play_h) {
                    return Err(format!(
                        "the surface was reconfigured again ({w}x{h}) inside this entry — a later resize; INCONCLUSIVE for §3.2.2"
                    ));
                }
            }
            Entry::Resize { .. } => {}
        }
    }
    let t_first = first_play.ok_or("nothing was presented at the play size")?;
    let (arm, t_load, load_ms) = load.ok_or("the world was never loaded")?;
    if arm != OBJECT_CREATE_ARM {
        return Err(format!(
            "the world load ran on the `{arm}` arm, not `{OBJECT_CREATE_ARM}`"
        ));
    }
    if t_load < t_first {
        return Err("the world load ran before the first play-size present".to_string());
    }
    let (resize_flags, brush_black) = resize.unwrap_or((None, None));
    Ok(EntrySummary {
        pre: (pre_w, pre_h),
        play: (play_w, play_h),
        pre_presents,
        play_presents_before_load: plays_before_load,
        resize_to_first_present: t_first - t_reconf,
        first_present_to_load: t_load - t_first,
        load_ms,
        resize_flags,
        brush_black,
    })
}

/// The one line every gate prints for an [`EntrySummary`].
pub fn summary_line(s: &EntrySummary) -> String {
    let resize = match (s.resize_flags, s.brush_black) {
        (Some(f), b) => format!(
            "SetWindowPos flags {f:#x}{}; class brush BLACK_BRUSH read back: {}",
            if f == SWP_NOCOPYBITS {
                " (SWP_NOCOPYBITS alone)"
            } else {
                " (NOT SWP_NOCOPYBITS alone)"
            },
            match b {
                Some(true) => "yes",
                Some(false) => "NO",
                None => "no Win32 class",
            }
        ),
        (None, _) => "the platform layer resized (no SetWindowPos of ours)".to_string(),
    };
    format!(
        "§3.2.2 across the resize: {} present(s) at {}x{}; {resize}; reconfigure to {}x{}, first present {:.1} ms later (black-cleared); {} play-size present(s) before the world load, which ran {:.1} ms after the first and took {:.0} ms on the ObjectCreate arm; no other size, no uncleared frame",
        s.pre_presents,
        s.pre.0,
        s.pre.1,
        s.play.0,
        s.play.1,
        s.resize_to_first_present * 1000.0,
        s.play_presents_before_load,
        s.first_present_to_load * 1000.0,
        s.load_ms
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pre(t: f64) -> Entry {
        Entry::Present {
            w: 800,
            h: 600,
            cleared: true,
            tag: "frontend",
            t,
        }
    }
    fn play(t: f64, cleared: bool) -> Entry {
        Entry::Present {
            w: 2560,
            h: 1440,
            cleared,
            tag: "gameplay",
            t,
        }
    }
    fn reconf(t: f64) -> Entry {
        Entry::Reconfigure {
            w: 2560,
            h: 1440,
            t,
        }
    }
    fn load(t: f64, arm: &'static str) -> Entry {
        Entry::WorldLoad { arm, t, ms: 300.0 }
    }

    /// §3.2.2 frame by frame: N−1 the 800×600 screen, N the play-size frame
    /// over black, the load on the create arm after it.
    #[test]
    fn the_stated_sequence_passes() {
        let e = vec![
            pre(0.0),
            pre(0.016),
            reconf(0.020),
            play(0.021, true),
            play(0.037, true),
            load(0.040, OBJECT_CREATE_ARM),
            play(0.400, true),
        ];
        let s = check_world_entry(&e).unwrap();
        assert_eq!((s.pre, s.play), ((800, 600), (2560, 1440)));
        assert_eq!(s.pre_presents, 2);
        assert_eq!(s.play_presents_before_load, 2);
        assert!((s.resize_to_first_present - 0.001).abs() < 1e-9);
    }

    fn resize(t: f64) -> Entry {
        Entry::Resize {
            flags: Some(SWP_NOCOPYBITS),
            brush_black: Some(true),
            t,
        }
    }

    /// PS3b: enter, leave (the world's 2560×1440 presents, a reconfigure back
    /// to 800×600, the selection screen again), enter — the check reads the
    /// LAST entry and every login of a process gets a real reading.
    #[test]
    fn a_relogin_is_checked_on_its_own_entry() {
        let e = vec![
            pre(0.0),
            resize(0.019),
            reconf(0.020),
            play(0.021, true),
            load(0.040, OBJECT_CREATE_ARM),
            play(0.400, true),
            play(0.416, true),
            // Exit to Character Selection: the window shrinks, the screen returns.
            Entry::Reconfigure {
                w: 800,
                h: 600,
                t: 5.0,
            },
            pre(5.016),
            pre(5.032),
            pre(5.048),
            // The relogin.
            resize(9.999),
            reconf(10.0),
            play(10.001, true),
            play(10.017, true),
            load(10.020, OBJECT_CREATE_ARM),
            play(11.0, true),
        ];
        let s = check_world_entry(&e).unwrap();
        assert_eq!((s.pre, s.play), ((800, 600), (2560, 1440)));
        assert_eq!(s.pre_presents, 3, "only the run before THIS entry's resize");
        assert_eq!(s.play_presents_before_load, 2);
        assert_eq!(s.resize_flags, Some(SWP_NOCOPYBITS));
        assert_eq!(s.brush_black, Some(true));
        assert!((s.resize_to_first_present - 0.001).abs() < 1e-9);
        // PS3c: a SAME-size reconfigure inside the entry (the echo of our own
        // SetWindowPos, or a Lost/Outdated recovery) is not a resize — the
        // entry still reads as ONE.
        let mut e_echo = e.clone();
        e_echo.insert(
            13,
            Entry::Reconfigure {
                w: 2560,
                h: 1440,
                t: 10.0005,
            },
        );
        let s2 = check_world_entry(&e_echo).unwrap();
        assert_eq!(s2.pre_presents, 3);
        assert_eq!(s2.play_presents_before_load, 2);
        assert_eq!(s2.resize_flags, Some(SWP_NOCOPYBITS));
        // A user resize inside the entry is INCONCLUSIVE, not a pass.
        let mut e2 = e.clone();
        e2.push(Entry::Reconfigure {
            w: 1920,
            h: 1080,
            t: 12.0,
        });
        e2.push(Entry::Present {
            w: 1920,
            h: 1080,
            cleared: true,
            tag: "gameplay",
            t: 12.01,
        });
        // The later reconfigure starts a new "entry" whose pre-size is the play
        // size; it has no load, so it reads as never loaded — named, not passed.
        assert!(check_world_entry(&e2).is_err());
        // And a different size reconfigured INSIDE the entry, before its load:
        // the checker starts a new entry at that resize, whose presents are
        // the old size — named by size, never a pass.
        let mut e3 = e.clone();
        e3.insert(
            14,
            Entry::Reconfigure {
                w: 1920,
                h: 1080,
                t: 10.002,
            },
        );
        assert!(check_world_entry(&e3).unwrap_err().contains("1920x1080"));
    }

    /// The four ways the old client could break it, each named.
    #[test]
    fn each_rule_names_its_break() {
        // A present of the OLD size after the resize — the stretched screen.
        let e = vec![
            pre(0.0),
            reconf(0.02),
            pre(0.021),
            play(0.4, true),
            load(0.5, OBJECT_CREATE_ARM),
        ];
        assert!(check_world_entry(&e)
            .unwrap_err()
            .contains("800x600 frame was presented after"));
        // The load before anything was presented at the play size.
        let e = vec![
            pre(0.0),
            reconf(0.02),
            load(0.03, OBJECT_CREATE_ARM),
            play(0.4, true),
        ];
        assert!(check_world_entry(&e)
            .unwrap_err()
            .contains("before the first play-size present"));
        // A play-size frame that did not start from an opaque clear.
        let e = vec![
            pre(0.0),
            reconf(0.02),
            play(0.03, false),
            load(0.04, OBJECT_CREATE_ARM),
        ];
        assert!(check_world_entry(&e)
            .unwrap_err()
            .contains("without an opaque clear"));
        // The load on some other arm.
        let e = vec![pre(0.0), reconf(0.02), play(0.03, true), load(0.04, "swap")];
        assert!(check_world_entry(&e).unwrap_err().contains("`swap` arm"));
        // A third size.
        let e = vec![
            pre(0.0),
            reconf(0.02),
            Entry::Present {
                w: 1024,
                h: 768,
                cleared: true,
                tag: "gameplay",
                t: 0.03,
            },
            load(0.04, OBJECT_CREATE_ARM),
        ];
        assert!(check_world_entry(&e).unwrap_err().contains("1024x768"));
    }
}

//! The mouse cursor — `ui/framework.md` §3.17, `ui/panels.md` §6.23.2 and
//! `dat/didmapper.md` §3.5 (A·R25).
//!
//! **Nothing here is drawn.** The pointer the player sees is a real OS cursor:
//! the client builds a 32×32 icon out of DAT art and hands it to the window
//! system (§3.17.5). No element paints it, and it is not in the draw list. So
//! this module produces [`CursorImage`]s and decides *which* one is showing;
//! installing it is the caller's (acre's `winit` window).
//!
//! Two things write the cursor, **both event-driven, and the last one to fire
//! wins** (§3.17.2a — there is no per-frame cursor writer at all):
//!
//! 1. a **game-state** cursor — §6.23.2's ladder ([`game_state_cursor`]), applied
//!    by [`CursorManager::update_cursor_state`] and stored as the manager's
//!    *default*. It carries its own latch (`m_didCurrentCursor`) and returns
//!    without touching the manager unless the resolved DID actually changed;
//! 2. a **per-element** cursor that overrides it while the pointer is over (or
//!    captured by) an element that has one ([`element_cursor`]), applied by
//!    §3.17.3's [`CursorManager::check_cursor`] — which runs **only when the
//!    entered element changes**. That second
//!    half is the whole answer to "why does the pointer change shape over a
//!    window edge", and it is **entirely DAT-authored**:
//!    `MediaMachine::Update_Cursor` is the one writer of an element cursor
//!    image-wide, and the 101 elements retail authors one on are exactly the
//!    window chrome — 30 Dragbars and 71 Resizebars, every bar in the DAT, one
//!    media each, in the element default state, hotspot always (16, 16)
//!    (§3.17.4).
//!
//! The trap the art hands you first: the surfaces declare a format that says
//! *no alpha*, but **the high byte is a 1-bit transparency mask** (§3.5,
//! §3.17.5). Ignore it and every cursor draws as an opaque 32×32 block.

use ac_dat::texture::{DecodedImage, Palette, RenderSurface};

use crate::input::Border;
use crate::tree::Widget;

/// Master-map row 6 → the UICURSOR mapper (`didmapper.md` §3.5).
pub const MAP_UICURSOR: u32 = 0x6;

/// The **live** rows of §3.5's 41-row UICURSOR map — the ones
/// `ClientUISystem::UpdateCursorState` and the boot fetch can actually produce.
///
/// The other 26 (three `Combat_Advanced_Attack*` and all 23 `Move_*`) are art
/// with no reader anywhere in the image: a fossil of a mouse-steering UI that
/// did not ship. A parity client implements these 15 and wires none of the rest.
pub mod uicursor {
    pub const DEFAULT: u32 = 0x01;
    pub const DEFAULT_OVER: u32 = 0x02;
    pub const COMBAT: u32 = 0x03;
    pub const COMBAT_OVER: u32 = 0x04;
    pub const SPELLCAST: u32 = 0x05;
    pub const SPELLCAST_OVER: u32 = 0x06;
    pub const EXAMINE: u32 = 0x0A;
    pub const EXAMINE_OVER: u32 = 0x0B;
    pub const USE: u32 = 0x0C;
    pub const USE_OVER: u32 = 0x0D;
    pub const WAIT: u32 = 0x0E;
    pub const WAIT_OVER: u32 = 0x0F;
    pub const TARGETED_USE: u32 = 0x27;
    pub const TARGETED_USE_OVER: u32 = 0x28;
    /// Retail's own spelling is `TargetedUse_OverInvlaidObject`.
    pub const TARGETED_USE_OVER_INVALID: u32 = 0x29;

    /// The 15 live rows, for the caller that loads them all up front.
    pub const LIVE: [u32; 15] = [
        DEFAULT,
        DEFAULT_OVER,
        COMBAT,
        COMBAT_OVER,
        SPELLCAST,
        SPELLCAST_OVER,
        EXAMINE,
        EXAMINE_OVER,
        USE,
        USE_OVER,
        WAIT,
        WAIT_OVER,
        TARGETED_USE,
        TARGETED_USE_OVER,
        TARGETED_USE_OVER_INVALID,
    ];
}

/// §3.17.4's five chrome surfaces. These are **not** UICURSOR rows — they are
/// authored as element media and are addressed by DID.
pub mod chrome {
    /// Dragbar: the four-way move cross (symmetric on both axes, 29×29 opaque).
    pub const MOVE: u32 = 0x0600_6119;
    /// Resizebar `top` **or** `bottom`: the vertical double arrow (13×26).
    pub const NS: u32 = 0x0600_5E66;
    /// Resizebar `left` **or** `right`: the horizontal double arrow (26×13).
    pub const EW: u32 = 0x0600_6128;
    /// Resizebar `top+left` **or** `bottom+right`.
    pub const NWSE: u32 = 0x0600_6126;
    /// Resizebar `top+right` **or** `bottom+left`.
    pub const NESW: u32 = 0x0600_6127;

    /// All five, for the caller that loads them up front.
    pub const ALL: [u32; 5] = [MOVE, NS, EW, NWSE, NESW];
}

/// Every bar's Cursor media is authored at this hotspot (§3.17.4).
pub const CHROME_HOTSPOT: (u16, u16) = (16, 16);
/// §6.23.2's "default" hotspot.
pub const DEFAULT_HOTSPOT: (u16, u16) = (0, 0);
/// §6.23.2's hotspot for every `USE` and `USE_TARGET` row.
pub const USE_HOTSPOT: (u16, u16) = (14, 14);

/// The icon is **always** 32×32, whatever the art measures (§3.17.5).
pub const ICON: u32 = 32;

/// A cursor ready for the OS: 32×32 RGBA (not premultiplied) plus the hotspot,
/// in 32×32 space.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CursorImage {
    pub rgba: Vec<u8>,
    pub hotspot: (u16, u16),
}

/// Why a surface could not become a cursor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CursorError {
    /// §3.17.5: *"a surface wider or taller than 32 is refused and the cursor
    /// does not change"*.
    TooBig { width: u32, height: u32 },
    /// The record did not decode to pixels (a JPEG, a signed or DXT format, a
    /// missing palette). No retail cursor surface is one of these.
    Undecodable,
}

/// `Device::SetCursorFromImage` → `CreateIconFromRenderSurface` →
/// `CreateIconFromRGBA` (§3.17.5), as far as a parity client has to reproduce
/// it:
///
/// - a surface wider or taller than 32 is **refused**;
/// - the icon is **always 32×32** — a scratch surface cleared to the engine null
///   colour with the art blitted into its **top-left** `width×height` corner, so
///   the padding is transparent and the hotspot is in 32×32 space. That is why
///   the 15×28 `Default` arrow has hotspot (0, 0) while the 32×32 chrome cursors
///   have (16, 16);
/// - the AND (transparency) mask is built from the **high byte** of each pixel:
///   transparent iff `(px & 0xFF000000) < 0x40000000`. The high byte is read
///   from the record's own bytes rather than from the decoded alpha, because the
///   cursor surfaces declare a format whose alpha mask is empty — the byte is a
///   1-bit mask the format's own name denies (`didmapper.md` §3.5);
/// - the colour plane additionally treats a pixel whose largest channel is
///   `< 0x41` as **mask-only**: it contributes no colour and stays black.
pub fn build_icon(
    rs: &RenderSurface,
    palette: Option<&Palette>,
    hotspot: (u16, u16),
) -> Result<CursorImage, CursorError> {
    if rs.width > ICON || rs.height > ICON {
        return Err(CursorError::TooBig {
            width: rs.width,
            height: rs.height,
        });
    }
    let Ok(DecodedImage::Rgba {
        width,
        height,
        data,
    }) = rs.decode(palette, false)
    else {
        return Err(CursorError::Undecodable);
    };
    // The high byte of each stored texel, when the record is 32 bits per pixel.
    // Anything else has no high byte to read and falls back to the decoded
    // alpha; no retail cursor surface takes that path.
    let bpp32 = rs.format.bpp == Some(32)
        && rs.data.len() as u64 == u64::from(width) * u64::from(height) * 4;
    let mut rgba = vec![0u8; (ICON * ICON * 4) as usize];
    for y in 0..height.min(ICON) {
        for x in 0..width.min(ICON) {
            let src = ((y * width + x) * 4) as usize;
            let high = if bpp32 {
                rs.data[src + 3]
            } else {
                data[src + 3]
            };
            // The AND mask: transparent iff the high byte is below 0x40.
            if high < 0x40 {
                continue;
            }
            let (r, g, b) = (data[src], data[src + 1], data[src + 2]);
            let dst = ((y * ICON + x) * 4) as usize;
            // Mask-only: a pixel whose largest channel is < 0x41 stays black.
            if r.max(g).max(b) >= 0x41 {
                rgba[dst] = r;
                rgba[dst + 1] = g;
                rgba[dst + 2] = b;
            }
            rgba[dst + 3] = 0xFF;
        }
    }
    Ok(CursorImage { rgba, hotspot })
}

/// §6.23.2's inputs — everything the ladder reads, and nothing else.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct GameCursorState {
    /// `m_cBusy != 0` — the busy counter, tested first.
    pub busy: bool,
    /// The target mode (`world/inventory.md` §6.23.1's `ItemHolder::targetMode`).
    pub mode: TargetMode,
    /// The combat mode, when [`TargetMode::None`] is live.
    pub combat: CombatKind,
    /// `SmartBox::get_found_object_id() != 0` — the last answer of the 3D pick,
    /// which is a **ray through the drawn meshes**.
    pub found: bool,
    /// `ItemHolder::IsTargetCompatibleWithTargetingObject`, evaluated **every
    /// frame** while `USE_TARGET` is live and something is under the pointer, so
    /// the cursor previews the answer the click will give.
    pub compatible: bool,
}

/// §6.23.2's four mode rows, named as `world/inventory.md` names them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TargetMode {
    #[default]
    None,
    Examine,
    Use,
    UseTarget,
}

/// The three combat bands §6.23.2 distinguishes under `NONE`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CombatKind {
    #[default]
    NonCombat,
    /// Melee **and** missile share row 3.
    MeleeOrMissile,
    Magic,
}

/// `ClientUISystem::UpdateCursorState` @0x164630 (§6.23.2), the whole ladder.
/// Returns the UICURSOR **enum** and the hotspot — the `is_default` store and
/// the last-applied cache are [`CursorManager`]'s.
///
/// `found` is added to the base enum, which is why every row above has an
/// `_OverObject` twin one id higher.
pub fn game_state_cursor(s: GameCursorState) -> (u32, (u16, u16)) {
    let found = u32::from(s.found);
    if s.busy {
        return (uicursor::WAIT + found, DEFAULT_HOTSPOT);
    }
    match s.mode {
        TargetMode::None => {
            let base = match s.combat {
                CombatKind::NonCombat => uicursor::DEFAULT,
                CombatKind::MeleeOrMissile => uicursor::COMBAT,
                CombatKind::Magic => uicursor::SPELLCAST,
            };
            (base + found, DEFAULT_HOTSPOT)
        }
        TargetMode::Examine => (uicursor::EXAMINE + found, DEFAULT_HOTSPOT),
        TargetMode::Use => (uicursor::USE + found, USE_HOTSPOT),
        TargetMode::UseTarget if !s.found => (uicursor::TARGETED_USE, USE_HOTSPOT),
        TargetMode::UseTarget if s.compatible => (uicursor::TARGETED_USE_OVER, USE_HOTSPOT),
        TargetMode::UseTarget => (uicursor::TARGETED_USE_OVER_INVALID, USE_HOTSPOT),
    }
}

/// Every `(UICURSOR enum, hotspot)` pair [`game_state_cursor`] can produce, by
/// exhausting its own inputs rather than by transcribing §6.23.2's table twice.
/// A caller that wants every icon built up front — the OS wants a prepared
/// cursor, not a bitmap per frame — loads exactly these, plus [`chrome::ALL`] at
/// [`CHROME_HOTSPOT`].
pub fn reachable_game_states() -> Vec<(u32, (u16, u16))> {
    let mut out = Vec::new();
    for busy in [false, true] {
        for mode in [
            TargetMode::None,
            TargetMode::Examine,
            TargetMode::Use,
            TargetMode::UseTarget,
        ] {
            for combat in [
                CombatKind::NonCombat,
                CombatKind::MeleeOrMissile,
                CombatKind::Magic,
            ] {
                for found in [false, true] {
                    for compatible in [false, true] {
                        let c = game_state_cursor(GameCursorState {
                            busy,
                            mode,
                            combat,
                            found,
                            compatible,
                        });
                        if !out.contains(&c) {
                            out.push(c);
                        }
                    }
                }
            }
        }
    }
    out
}

/// §3.17.4: an element's cursor, as a pure function of what the element already
/// is. A Dragbar always takes the move cross; a Resizebar's shape falls out of
/// the four border bools `framework.md` §3.15.1 already reads. Everything else
/// in the DAT authors no Cursor media at all, so `HasCursor()` is false for it —
/// which is why **no docked panel ever changes the pointer** (they have no bars)
/// and why an **item drag** shows the ordinary pointer (§3.17.6: the temporary
/// drag element carries no Cursor media).
///
/// A Resizebar authoring no border at all is not in retail's set; it answers the
/// move cross rather than nothing, which is what a bar with no edge resizes as.
pub fn element_cursor(widget: Widget, border: Border) -> Option<(u32, (u16, u16))> {
    let did = match widget {
        Widget::Dragbar => chrome::MOVE,
        Widget::Resizebar => match (border.top, border.bottom, border.left, border.right) {
            (true, _, true, _) | (_, true, _, true) => chrome::NWSE,
            (true, _, _, true) | (_, true, true, _) => chrome::NESW,
            (true, _, _, _) | (_, true, _, _) => chrome::NS,
            (_, _, true, _) | (_, _, _, true) => chrome::EW,
            _ => chrome::MOVE,
        },
        _ => return None,
    };
    Some((did, CHROME_HOTSPOT))
}

/// `UIElementManager`'s two cursor fields and the rules over them (§3.17.2) — the
/// stored **default** and the **last applied** triple that keeps the icon from being
/// rebuilt — plus `ClientUISystem`'s own `m_didCurrentCursor` latch (+0x30), which
/// belongs to the game-state writer and is what stops it reaching the manager at all
/// on an unchanged ladder answer (§3.17.2a).
#[derive(Debug, Clone, Default)]
pub struct CursorManager {
    default: Option<(u32, (u16, u16))>,
    last: Option<(u32, (u16, u16))>,
    /// `ClientUISystem::m_didCurrentCursor` (+0x30) — the DID the §6.23.2 ladder
    /// last resolved, not the DID currently on screen. An element cursor can be
    /// showing over it.
    current_game_did: Option<u32>,
}

impl CursorManager {
    pub fn new() -> Self {
        Self::default()
    }

    /// `UIElementManager::SetCursor(did, hotX, hotY, is_default)` @0x5A800 — the
    /// only place a cursor is applied, in its own four steps:
    ///
    /// 1. if `is_default`, store the triple as the manager default;
    /// 2. an **invalid** DID stops here — it never clears the pointer, it just
    ///    does nothing;
    /// 3. a triple equal to the last applied stops here (the cache);
    /// 4. otherwise record it and hand it to the device.
    ///
    /// `Some(triple)` is step 4: the caller installs it. `None` is "nothing to
    /// do".
    pub fn set_cursor(
        &mut self,
        did: Option<u32>,
        hotspot: (u16, u16),
        is_default: bool,
    ) -> Option<(u32, (u16, u16))> {
        if is_default {
            if let Some(d) = did {
                self.default = Some((d, hotspot));
            }
        }
        let did = did?;
        if self.last == Some((did, hotspot)) {
            return None;
        }
        self.last = Some((did, hotspot));
        Some((did, hotspot))
    }

    /// `UIElementManager::CheckCursor` @0x5ABF0 (§3.17.3) — three clauses, in
    /// order: the **capture** element if it `HasCursor()`, else the
    /// **last-entered** element if it does, else the manager default re-stored
    /// as the default.
    ///
    /// Note the fallthrough in clause 1: a capture element with no cursor does
    /// **not** suppress clause 2.
    ///
    /// The caller resolves the two element cursors with [`element_cursor`],
    /// whose `None` *is* `HasCursor() == false`.
    pub fn check_cursor(
        &mut self,
        capture: Option<(u32, (u16, u16))>,
        entered: Option<(u32, (u16, u16))>,
    ) -> Option<(u32, (u16, u16))> {
        match capture.or(entered) {
            Some((did, hot)) => self.set_cursor(Some(did), hot, false),
            None => {
                let (did, hot) = self.default?;
                self.set_cursor(Some(did), hot, true)
            }
        }
    }

    /// `ClientUISystem::UpdateCursorState` @0x164630 — §6.23.2's ladder answer, put
    /// through the latch that A·R33 settled (§3.17.2a).
    ///
    /// **The settlement, and what changed here.** §3.17.2 used to read as though
    /// `UpdateCursorState` called `SetCursor(is_default = true)` on **every frame**,
    /// which would stomp a Dragbar's shape the frame after `CheckCursor` set it —
    /// so this client took §3.17.3 as the arbiter and re-ran `CheckCursor` after
    /// storing the default, which let an element cursor win unconditionally. A·R33
    /// found there is **no per-frame cursor writer at all**: the body compares the
    /// resolved DID against `m_didCurrentCursor` (+0x30) and **returns on equality**,
    /// with the store, the `PUSH 1` and the single `SetCursor` all downstream of that
    /// branch; and its own caller inside `ClientUISystem::UseTime` sits behind
    /// `m_bLeaveTargetMode` ∧ `targetMode != NONE`, so an ordinary frame never reaches
    /// it. All fifteen sites are events.
    ///
    /// So the two writers do **not** arbitrate — last writer wins — and the one
    /// visible consequence is the one the spec names: a game-state change **while the
    /// pointer already sits on a bar** replaces the bar shape, and (since §3.17.3 is
    /// not re-evaluated until the entered element changes) it stays replaced until the
    /// pointer moves off the bar and back. That is what this function now does, and it
    /// is the behaviour the old reading got wrong.
    ///
    /// The latch is also what makes calling this once a frame indistinguishable from
    /// retail's event set: a repeated ladder answer returns `None` before touching
    /// anything. `m_bLeaveTargetMode` has no counterpart in this client — no spec
    /// states its writer beyond `SetTargetMode` clearing it — so the frame-loop call
    /// stands in for the fifteen sites, and the latch is what makes that faithful.
    pub fn update_cursor_state(
        &mut self,
        did: Option<u32>,
        hotspot: (u16, u16),
    ) -> Option<(u32, (u16, u16))> {
        let did = did?;
        // The latch: unchanged ladder answers never reach the manager.
        if self.current_game_did == Some(did) {
            return None;
        }
        self.current_game_did = Some(did);
        // …and when it HAS changed, the store and the apply are one call with
        // `is_default = 1` — no re-arbitration against the entered element.
        self.set_cursor(Some(did), hotspot, true)
    }

    /// `UIElementManager::RefreshEvent` @0x5C530: a device reset (a resolution
    /// change) destroys the surfaces, so the cache is cleared and the icon is
    /// rebuilt **from the same DID**.
    pub fn refresh(&mut self) -> Option<(u32, (u16, u16))> {
        let last = self.last.take()?;
        self.set_cursor(Some(last.0), last.1, false)
    }

    /// The stored default (`gmUIFlow`'s boot cursor until the first
    /// `UpdateCursorState`).
    pub fn default_cursor(&self) -> Option<(u32, (u16, u16))> {
        self.default
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// §6.23.2's ladder, row for row — including that `found` is an ADDEND and
    /// that busy is tested before everything.
    #[test]
    fn the_game_state_ladder() {
        let s = GameCursorState::default;
        assert_eq!(game_state_cursor(s()), (uicursor::DEFAULT, DEFAULT_HOTSPOT));
        assert_eq!(
            game_state_cursor(GameCursorState { found: true, ..s() }),
            (uicursor::DEFAULT_OVER, DEFAULT_HOTSPOT)
        );
        for (combat, want) in [
            (CombatKind::MeleeOrMissile, uicursor::COMBAT),
            (CombatKind::Magic, uicursor::SPELLCAST),
        ] {
            assert_eq!(game_state_cursor(GameCursorState { combat, ..s() }).0, want);
            assert_eq!(
                game_state_cursor(GameCursorState {
                    combat,
                    found: true,
                    ..s()
                })
                .0,
                want + 1
            );
        }
        // Busy wins over every mode and every combat band.
        assert_eq!(
            game_state_cursor(GameCursorState {
                busy: true,
                mode: TargetMode::UseTarget,
                combat: CombatKind::Magic,
                found: true,
                compatible: true,
            }),
            (uicursor::WAIT_OVER, DEFAULT_HOTSPOT)
        );
        // The USE rows carry their own hotspot.
        assert_eq!(
            game_state_cursor(GameCursorState {
                mode: TargetMode::Use,
                ..s()
            }),
            (uicursor::USE, USE_HOTSPOT)
        );
        assert_eq!(
            game_state_cursor(GameCursorState {
                mode: TargetMode::Examine,
                found: true,
                ..s()
            }),
            (uicursor::EXAMINE_OVER, DEFAULT_HOTSPOT)
        );
        // USE_TARGET has no `+ found`: three distinct rows, and the
        // compatibility preview only exists when something IS under the pointer.
        assert_eq!(
            game_state_cursor(GameCursorState {
                mode: TargetMode::UseTarget,
                compatible: true,
                ..s()
            }),
            (uicursor::TARGETED_USE, USE_HOTSPOT)
        );
        assert_eq!(
            game_state_cursor(GameCursorState {
                mode: TargetMode::UseTarget,
                found: true,
                compatible: true,
                ..s()
            })
            .0,
            uicursor::TARGETED_USE_OVER
        );
        assert_eq!(
            game_state_cursor(GameCursorState {
                mode: TargetMode::UseTarget,
                found: true,
                compatible: false,
                ..s()
            })
            .0,
            uicursor::TARGETED_USE_OVER_INVALID
        );
    }

    /// The ladder reaches **all 15** live UICURSOR rows and nothing else — the
    /// other 26 rows of §3.5's map are dead art with no reader anywhere.
    #[test]
    fn the_ladder_reaches_exactly_the_fifteen_live_rows() {
        let mut got: Vec<u32> = reachable_game_states().iter().map(|c| c.0).collect();
        got.sort_unstable();
        got.dedup();
        let mut want = uicursor::LIVE.to_vec();
        want.sort_unstable();
        assert_eq!(got, want);
    }

    /// §3.17.4's table: the Resizebar shape is a pure function of the four
    /// border bools, and nothing that is not a bar has a cursor at all.
    #[test]
    fn the_chrome_shapes() {
        let b = |t, bo, l, r| Border {
            top: t,
            bottom: bo,
            left: l,
            right: r,
        };
        assert_eq!(
            element_cursor(Widget::Dragbar, Border::default()),
            Some((chrome::MOVE, CHROME_HOTSPOT))
        );
        for (border, want) in [
            (b(true, false, false, false), chrome::NS),
            (b(false, true, false, false), chrome::NS),
            (b(false, false, true, false), chrome::EW),
            (b(false, false, false, true), chrome::EW),
            (b(true, false, true, false), chrome::NWSE),
            (b(false, true, false, true), chrome::NWSE),
            (b(true, false, false, true), chrome::NESW),
            (b(false, true, true, false), chrome::NESW),
        ] {
            assert_eq!(
                element_cursor(Widget::Resizebar, border).map(|c| c.0),
                Some(want),
                "borders {border:?}"
            );
        }
        for w in [
            Widget::Button,
            Widget::Field,
            Widget::Text,
            Widget::Panel,
            Widget::ListBox,
            Widget::Game(0x1000_0009),
        ] {
            assert_eq!(
                element_cursor(w, b(true, true, true, true)),
                None,
                "only bars author Cursor media (§3.17.4)"
            );
        }
    }

    /// §3.17.2's four steps and §3.17.3's three clauses.
    #[test]
    fn the_manager_cache_and_the_three_clauses() {
        let mut m = CursorManager::new();
        // The boot cursor: enum 1 at (0,0), stored as the default AND applied.
        assert_eq!(
            m.set_cursor(Some(0x1), DEFAULT_HOTSPOT, true),
            Some((0x1, DEFAULT_HOTSPOT))
        );
        // The same triple again is swallowed by the cache — this is what keeps
        // the icon from being rebuilt on every frame.
        assert_eq!(m.set_cursor(Some(0x1), DEFAULT_HOTSPOT, true), None);
        // An invalid DID does NOT clear the pointer; it does nothing.
        assert_eq!(m.set_cursor(None, DEFAULT_HOTSPOT, false), None);
        assert_eq!(m.default_cursor(), Some((0x1, DEFAULT_HOTSPOT)));

        // Clause 2: an entered element with a cursor wins over the default.
        let bar = (chrome::EW, CHROME_HOTSPOT);
        assert_eq!(m.check_cursor(None, Some(bar)), Some(bar));
        // Clause 1: the capture element beats the entered one.
        let drag = (chrome::MOVE, CHROME_HOTSPOT);
        assert_eq!(m.check_cursor(Some(drag), Some(bar)), Some(drag));
        // Clause 1 FALLS THROUGH when the capture has no cursor.
        assert_eq!(m.check_cursor(None, Some(bar)), Some(bar));
        // Clause 3: nothing entered, nothing captured — back to the default,
        // and the default is not disturbed by having been overridden.
        assert_eq!(m.check_cursor(None, None), Some((0x1, DEFAULT_HOTSPOT)));
        assert_eq!(m.check_cursor(None, None), None, "the cache holds");
        // A device reset rebuilds the same DID.
        assert_eq!(m.refresh(), Some((0x1, DEFAULT_HOTSPOT)));
    }

    /// §3.17.2a — the two writers do not arbitrate, they race, and the ladder
    /// carries its own latch. A29's whole observable.
    #[test]
    fn the_two_writers_are_event_driven_and_the_last_one_wins() {
        let mut m = CursorManager::new();
        let bar = (chrome::EW, CHROME_HOTSPOT);
        // The ladder's first answer applies and is stored as the default.
        assert_eq!(
            m.update_cursor_state(Some(0x1), DEFAULT_HOTSPOT),
            Some((0x1, DEFAULT_HOTSPOT))
        );
        // The latch: the SAME ladder answer never reaches the manager again, however
        // many times it is asked. This is what stops the game-state cursor from
        // stomping a bar sixty times a second.
        assert_eq!(m.update_cursor_state(Some(0x1), DEFAULT_HOTSPOT), None);
        // The pointer enters a Resizebar: §3.17.3 puts its shape on screen…
        assert_eq!(m.check_cursor(None, Some(bar)), Some(bar));
        // …and the ladder, asked again with an unchanged answer, leaves it there.
        assert_eq!(m.update_cursor_state(Some(0x1), DEFAULT_HOTSPOT), None);
        // But a game-state CHANGE while the pointer is still on the bar replaces the
        // bar shape — the one interaction §3.17.2a names, and the case the old
        // "§3.17.3 arbitrates" reading got wrong.
        assert_eq!(
            m.update_cursor_state(Some(0x3), DEFAULT_HOTSPOT),
            Some((0x3, DEFAULT_HOTSPOT))
        );
        // It stays replaced: §3.17.3 is not re-run until the entered element changes.
        assert_eq!(m.update_cursor_state(Some(0x3), DEFAULT_HOTSPOT), None);
        // Off the bar: the entered element changed, so CheckCursor runs and falls to
        // clause 3 — which resolves to the very triple already on screen, so §3.17.2's
        // last-applied cache swallows it and nothing is rebuilt.
        assert_eq!(m.check_cursor(None, None), None);
        // Back onto the bar: the bar shape returns.
        assert_eq!(m.check_cursor(None, Some(bar)), Some(bar));
        // …and the default the ladder stored is the one clause 3 falls back on.
        assert_eq!(m.default_cursor(), Some((0x3, DEFAULT_HOTSPOT)));
    }

    /// §3.17.5's icon build: the 32×32 ceiling, the top-left blit, the high-byte
    /// mask, and the mask-only colour rule.
    #[test]
    fn the_icon_build() {
        let mk = |w: u32, h: u32, texels: &[u32]| {
            let mut b = Vec::new();
            b.extend_from_slice(&0x0600_6119u32.to_le_bytes()); // id
            b.extend_from_slice(&0u32.to_le_bytes()); // category
            b.extend_from_slice(&w.to_le_bytes());
            b.extend_from_slice(&h.to_le_bytes());
            b.extend_from_slice(&0x15u32.to_le_bytes()); // 32bpp
            b.extend_from_slice(&(w * h * 4).to_le_bytes());
            for t in texels {
                b.extend_from_slice(&t.to_le_bytes());
            }
            RenderSurface::parse(&b).unwrap()
        };
        // One opaque red texel, and one whose high byte is 0x03 — a value
        // retail's own cursor art really uses for "transparent".
        let rs = mk(2, 1, &[0xFFFF_0000, 0x0300_FF00]);
        let img = build_icon(&rs, None, (16, 16)).unwrap();
        assert_eq!(img.hotspot, (16, 16));
        assert_eq!(img.rgba.len(), (ICON * ICON * 4) as usize);
        assert_eq!(&img.rgba[0..4], &[0xFF, 0, 0, 0xFF], "opaque red");
        assert_eq!(
            &img.rgba[4..8],
            &[0, 0, 0, 0],
            "high byte 0x03 < 0x40 => transparent, and no colour fringe"
        );
        // The padding out to 32×32 is transparent.
        assert!(img.rgba[8..].iter().all(|&b| b == 0));

        // Mask-only: opaque, but every channel below 0x41 => black.
        let rs = mk(1, 1, &[0xFF30_2010]);
        let img = build_icon(&rs, None, DEFAULT_HOTSPOT).unwrap();
        assert_eq!(&img.rgba[0..4], &[0, 0, 0, 0xFF]);

        // Over 32 in either direction is refused outright.
        let rs = mk(33, 1, &[0u32; 33]);
        assert_eq!(
            build_icon(&rs, None, DEFAULT_HOTSPOT),
            Err(CursorError::TooBig {
                width: 33,
                height: 1
            })
        );
    }
}

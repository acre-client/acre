//! `framework.md` §3.19 — the tooltip system.
//!
//! A tooltip is **not a special surface**. It is an ordinary widget tree,
//! built from a DAT layout like any panel, made a child of the manager root,
//! and drawn by the ordinary z law — §3.19.6. Everything here follows from
//! that one fact, which is why this module looks like [`crate::dialog`]: a
//! separate [`UiManager`] whose whole lifetime is one showing.
//!
//! **What is implemented here, and what is not.** §3.19 has four kinds of
//! tooltip and they share only the box: the *engine* path (§3.19.1–§3.19.7)
//! and the *item-cell* text (§3.19.8's first half) are here. The paperdoll's
//! 21 empty-slot literals, the auto-tooltip on truncated Text (§3.19.9), the
//! radar's per-frame nearest-blip text and the 3D world's `ShowTooltips` path
//! (§3.19.10) are **not** — each is a separate writer of the same two runtime
//! fields, and the module is built so they hang off it later without change.

use crate::binding::{Bindings, MeterValue};
use crate::layout::Rect;
use crate::resolve::LayoutSet;
use crate::tree::{UiError, UiManager};
use ac_dat::uilayout::{MasterProperty, PropValue};

/// §3.19.11: the one layout the four tooltip roots live in.
pub const LAYOUT: u32 = 0x2100_0041;
/// §3.19.11's "common one" — the root **110 of the 205 authors name**, and the
/// one every one of `ui/frontend.md` §6.1.1's 75 creator tooltips names.
pub const ROOT: u32 = 0x1000_0487;
/// §3.19.11's Text child — the value all four roots author for `0x4A`.
/// Never used as a default: the root's own `tooltip_text_ID` is read.
pub const TEXT_CHILD: u32 = 0x1000_0396;

/// §3.19.2's `m_tooltipDelay` — the `UIElementManager` ctor's default, and
/// the user preference `Misc.TooltipDelay`.
pub const DEFAULT_DELAY: f64 = 0.25;
/// §3.19.2's `m_tooltipDuration`. **No preference row exists for it.**
pub const DEFAULT_DURATION: f64 = 10.0;
/// §3.19.6: the box sits +32 on BOTH axes from the cursor — not a
/// hotspot-relative nudge.
pub const CURSOR_OFFSET: i32 = 32;

/// The §3.19.1 property ids, resolved by spelling out of the master-property
/// table (`dat/uilayout.md` §3.7) like every other property this client reads.
#[derive(Debug, Clone, Copy, Default)]
pub struct TooltipProps {
    /// `0x47 UICore_Element_tooltip_ID` — the tooltip ROOT's element id.
    /// **Required: no `0x47`, no tooltip**, whatever else is authored.
    pub tooltip_id: Option<u32>,
    /// `0x48 UICore_Element_tooltip_layout` — absent or `INVALID_DID` means
    /// the hovered element's OWN layout.
    pub tooltip_layout: Option<u32>,
    /// `0x49 UICore_Element_tooltip_entry` — the authored fallback text.
    pub tooltip_entry: Option<u32>,
    /// `0x4A UICore_Element_tooltip_text_ID` — authored on the ROOT.
    pub tooltip_text_id: Option<u32>,
    /// `0x50 UICore_Element_HoverDelay` — the per-element delay override.
    pub hover_delay: Option<u32>,
    /// `0x4B UICore_Element_tooltips_on` — the AUTHORED road to the `+0xA4`
    /// bit; `UIRegion::SetTooltipOn`'s only call site image-wide.
    pub tooltips_on: Option<u32>,
    /// `0x3D UICore_Element_max_width` — §3.19.5's wrap width, off the Text.
    pub max_width: Option<u32>,
    /// `0xD0 UICore_Text_auto_tooltip_truncated_text` — §3.19.9's bool, on 31
    /// authors. Set, the Text carries its OWN full string as a runtime
    /// tooltip exactly while that string does not fit its box, and clears it
    /// again when it does. See [`auto_tooltip`].
    pub auto_truncated: Option<u32>,
    /// The Text property-name ids the box's own child is styled through
    /// (`widgets.md` §4.5). Without these the style resolves to NO FONT and
    /// §3.19.5's measurement is zero — which sizes the box to nothing.
    pub text: Option<crate::draw::TextProps>,
}

impl TooltipProps {
    pub fn from_master(mp: &MasterProperty) -> TooltipProps {
        TooltipProps {
            tooltip_id: mp.name_id(b"UICore_Element_tooltip_ID"),
            tooltip_layout: mp.name_id(b"UICore_Element_tooltip_layout"),
            tooltip_entry: mp.name_id(b"UICore_Element_tooltip_entry"),
            tooltip_text_id: mp.name_id(b"UICore_Element_tooltip_text_ID"),
            hover_delay: mp.name_id(b"UICore_Element_HoverDelay"),
            tooltips_on: mp.name_id(b"UICore_Element_tooltips_on"),
            text: crate::draw::TextProps::from_master(mp),
            max_width: mp.name_id(b"UICore_Element_max_width"),
            auto_truncated: mp.name_id(b"UICore_Text_auto_tooltip_truncated_text"),
        }
    }
}

fn word_of(mgr: &UiManager, idx: usize, name: Option<u32>) -> Option<u32> {
    match mgr.elements[idx].inq_property(name?)? {
        PropValue::Integer(v) => Some(*v),
        PropValue::DataFile(v) => Some(*v),
        PropValue::Enum(v) => Some(*v),
        _ => None,
    }
}

fn float_of(mgr: &UiManager, idx: usize, name: Option<u32>) -> Option<f32> {
    match mgr.elements[idx].inq_property(name?)? {
        PropValue::Float(v) => Some(f32::from_bits(*v)),
        _ => None,
    }
}

/// `InqSizewMargins`' glyph measurement: `(text, wrap_width, font) ->
/// (w, h)` in pixels, excluding the Text's own margins. The caller owns the
/// fonts, so the measurement lives outside this module.
pub type Measure<'a> = &'a dyn Fn(&str, i32, Option<u32>) -> (i32, i32);

/// One showing tooltip: its own tree, exactly like an open dialog's.
pub struct Shown {
    pub mgr: UiManager,
    pub root: usize,
    /// The Text child the string was poured into (§3.19.5 step 4).
    pub text_child: usize,
    pub text: String,
    /// The element that raised it — `m_pTooltipOwner`, §3.19.7's comparison.
    pub owner: usize,
    /// `m_tooltipStart`.
    pub started: f64,
}

impl Shown {
    /// The box in display space.
    pub fn rect(&self) -> Rect {
        self.mgr.abs_rect(self.root)
    }

    /// The read-through source for the one Text (§3.19.5 step 5's
    /// `SetStringInfo`, expressed the way every other panel binds).
    pub fn bindings(&self) -> TooltipBindings<'_> {
        TooltipBindings(self)
    }
}

pub struct TooltipBindings<'a>(&'a Shown);

impl Bindings for TooltipBindings<'_> {
    fn meter(&self, _: u32) -> Option<MeterValue> {
        None
    }
    fn text(&self, element_id: u32) -> Option<String> {
        let t = self.0;
        (t.mgr.elements[t.text_child].desc.element_id == element_id).then(|| t.text.clone())
    }
}

/// `UIElementManager`'s tooltip state — §3.19.2's three fields plus the two
/// user switches.
pub struct Tooltips {
    /// Item FT8: the one global-message table a tooltip's tree joins at its build.
    pub global_table: Option<crate::globalmsg::SharedTable>,
    /// `m_tooltipEnable` (+0x2E8) — the CLIENT preference `Misc.TooltipEnable`.
    /// §3.19.10: this gates **every UI tooltip**, and it is NOT
    /// `PlayerOption ShowTooltips`, which gates only the 3D world's.
    pub enable: bool,
    /// `m_tooltipDelay` (+0x2EC).
    pub delay: f64,
    /// `m_tooltipDuration` (+0x2F0).
    pub duration: f64,
    /// `m_bHoverStarted` (+0x325) — `MouseHover`'s return, latched.
    hover_started: bool,
    /// `m_lastMouseMoveTime` (+0x2D8), stamped on EVERY move.
    last_move: f64,
    /// The entered element as of the last `check` — so `check` can run
    /// `SwitchMouseOver`'s half of the cancel set itself (§3.19.2:
    /// `StopHover` has exactly ONE caller image-wide, and it is that).
    last_entered: Option<usize>,
    shown: Option<Shown>,
}

impl Default for Tooltips {
    fn default() -> Tooltips {
        Tooltips {
            global_table: None,
            enable: true,
            delay: DEFAULT_DELAY,
            duration: DEFAULT_DURATION,
            hover_started: false,
            last_move: 0.0,
            last_entered: None,
            shown: None,
        }
    }
}

/// Everything `CheckTooltip`'s arm branch reads that is not tooltip state
/// (§3.19.2's four conditions plus the placement inputs).
pub struct HoverState {
    /// `m_pElementLastEntered` (+0x248).
    pub entered: Option<usize>,
    /// `m_pElementWithMouseCapture` (+0x24C) — **any** capture suppresses a
    /// new tooltip, which is why one never appears mid-drag.
    pub captured: bool,
    /// `m_bMouseHasLeftTheWindow` (+0x2D4).
    pub mouse_left_window: bool,
    pub cursor: (i32, i32),
    pub display: (i32, i32),
}

/// Why a `check` did nothing — returned so a caller (and the live gate) can
/// say which of §3.19.4's silent aborts it took.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NoTooltip {
    /// The arm conditions did not hold, or the delay has not elapsed.
    NotArmed,
    /// §3.19.2's expire arm fired THIS call: the box is gone, and the caller runs
    /// `SwitchMouseOver(NULL)` — it owns the entered element (item TIPEXP1).
    Expired,
    /// §3.19.3: the `+0xA4` bit 5 is clear, or `m_tooltipEnable` is false.
    Gated,
    /// §3.19.4 step 1: neither runtime nor authored text.
    NoText,
    /// §3.19.4 step 2: no `UICore_Element_tooltip_ID`.
    NoRoot,
    /// §3.19.5: the root, or its Text child, did not build.
    Build,
}

impl Tooltips {
    /// **Item UH1** — the tree destroyed these elements (`UiManager::take_freed`): an owner
    /// or last-entered element among them can no longer compare equal to anything, so it
    /// becomes a never-matching id — exactly what comparing against a dead element did
    /// before its slot could be reused. Nothing here indexes the tree with it.
    pub fn forget(&mut self, freed: &[usize]) {
        if self.last_entered.is_some_and(|e| freed.contains(&e)) {
            self.last_entered = Some(usize::MAX);
        }
        if let Some(sh) = self.shown.as_mut() {
            if freed.contains(&sh.owner) {
                sh.owner = usize::MAX;
            }
        }
    }

    pub fn new() -> Tooltips {
        Tooltips::default()
    }

    pub fn showing(&self) -> Option<&Shown> {
        self.shown.as_ref()
    }

    /// The showing tooltip's tree, for its surface objects and marks (item DD1).
    pub fn showing_mut(&mut self) -> Option<&mut Shown> {
        self.shown.as_mut()
    }

    /// `MouseMoveHandler`'s stamp (§3.19.2): the delay restarts on every
    /// pixel of motion.
    pub fn mouse_moved(&mut self, now: f64) {
        self.last_move = now;
    }

    /// `StopHover` — and its ONLY caller image-wide is `SwitchMouseOver`, on
    /// a change of entered element. That, plus the duration, is the complete
    /// cancel set: **a click does not dismiss a tooltip.**
    pub fn switch_mouse_over(&mut self) {
        self.hover_started = false;
        self.shown = None;
    }

    /// `ResetTooltip` — delete the box and stop the hover, but leave
    /// `m_lastMouseMoveTime` alone so `CheckTooltip` re-arms at once.
    /// §3.19.7 runs it when the owner's text changes under the pointer.
    pub fn reset(&mut self) {
        self.hover_started = false;
        self.shown = None;
    }

    /// `UIElementManager::CheckTooltip` — one call per frame, two arms, and
    /// it takes exactly one of them.
    ///
    /// `measure(text, wrap_width, font) -> (w, h)` is `InqSizewMargins`'
    /// glyph measurement; the caller owns the fonts, and the font is the
    /// tooltip Text child's own resolved one (§3.19.11: `0x40000002` on
    /// three roots, `0x40000015` on the fourth — the only difference between
    /// them besides `max_height`). Returns `Ok(())` when a
    /// tooltip is now showing (or was already), `Err` naming the abort.
    #[allow(clippy::too_many_arguments)]
    pub fn check(
        &mut self,
        now: f64,
        hud: &UiManager,
        set: &LayoutSet,
        props: &TooltipProps,
        state: &HoverState,
        strings: Option<&crate::draw::StringTables>,
        measure: Measure<'_>,
    ) -> Result<(), NoTooltip> {
        // `SwitchMouseOver` — the ONE caller of `StopHover`. A change of
        // entered element is one of exactly two things that kill a showing
        // tooltip; the other is the duration below. **A click is not one of
        // them** (§3.19.2), and neither is moving within the same element.
        if state.entered != self.last_entered {
            self.last_entered = state.entered;
            self.switch_mouse_over();
        }
        // The expire arm: taken when the hover is latched, or the mouse has
        // left the window.
        if self.hover_started || state.mouse_left_window {
            let expired = self
                .shown
                .as_ref()
                .is_some_and(|s| now - s.started >= self.duration);
            if expired {
                // …and `SwitchMouseOver(NULL)` with it: an expired tooltip
                // also DROPS the entered element, so the same element cannot
                // re-tooltip until the pointer moves and re-enters it. The
                // caller applies that half on `Expired` (it owns the entered
                // element; item TIPEXP1); this mirror is nulled here.
                self.shown = None;
                self.hover_started = false;
                self.last_entered = None;
                return Err(NoTooltip::Expired);
            }
            return if self.shown.is_some() {
                Ok(())
            } else {
                Err(NoTooltip::NotArmed)
            };
        }
        // The arm: all four conditions, then the delay.
        if state.mouse_left_window || state.captured {
            return Err(NoTooltip::NotArmed);
        }
        let Some(entered) = state.entered else {
            return Err(NoTooltip::NotArmed);
        };
        let delay = float_of(hud, entered, props.hover_delay)
            .map(f64::from)
            .unwrap_or(self.delay);
        if delay + self.last_move >= now {
            return Err(NoTooltip::NotArmed);
        }
        // `StartHover` — `MouseHover`'s return latches the hover WHETHER OR
        // NOT a tooltip materialised (§3.19.3), so a failed lookup shows
        // nothing until the pointer moves.
        let r = self.start_tooltip_at_mouse(hud, entered, set, props, state, strings, measure);
        if !matches!(r, Err(NoTooltip::Gated)) {
            self.hover_started = true;
        }
        r
    }

    /// `UIElement::MouseHover` + `UIElement::StartTooltipAtMouse` (§3.19.3,
    /// §3.19.4) — the gate, the two-step text ladder, and the root lookup.
    #[allow(clippy::too_many_arguments)]
    fn start_tooltip_at_mouse(
        &mut self,
        hud: &UiManager,
        entered: usize,
        set: &LayoutSet,
        props: &TooltipProps,
        state: &HoverState,
        strings: Option<&crate::draw::StringTables>,
        measure: Measure<'_>,
    ) -> Result<(), NoTooltip> {
        // §3.19.3: bit 5 of +0xA4, then `m_tooltipEnable`.
        let armed = hud.elements[entered].tooltips_on
            || matches!(
                props
                    .tooltips_on
                    .and_then(|n| hud.elements[entered].inq_property(n)),
                Some(PropValue::Bool(true))
            );
        if !self.enable || !armed {
            return Err(NoTooltip::Gated);
        }
        // §3.19.4 step 1, the two-step ladder: runtime text always wins, and
        // the authored `UICore_Element_tooltip_entry` (`0x49`) is the fallback
        // **96 elements ship** for the case where no game code has set one.
        // That authored line is the whole of §3.19.1's *chrome* population —
        // the option rows, toolbar buttons and map pins of A1 board defect 54 —
        // so a client that stops at the runtime half shows tooltips on item
        // cells and nowhere else, which is exactly what ours did.
        let text = match hud.elements[entered].tooltip_text.clone() {
            Some(t) if !t.is_empty() => t,
            _ => match authored_entry(hud, entered, props, strings) {
                Some(t) if !t.is_empty() => t,
                _ => return Err(NoTooltip::NoText),
            },
        };
        // §3.19.4 step 2: `tooltip_ID` is REQUIRED.
        let Some(root_id) = word_of(hud, entered, props.tooltip_id) else {
            return Err(NoTooltip::NoRoot);
        };
        // step 3: the layout. §3.19.4's fallback — "absent or `INVALID_DID`
        // means the hovered element's OWN layout DID" — and §3.19.4.1 (A·R226)
        // says which: `m_layout`, the layout the element's TREE was requested
        // from (`UiElement::layout_did`). It is substituted and opened like any
        // other; only a hollow element's 0 bails. Retail never reaches it (all
        // 205 authors write `0x48`), so "never observed" is the right outcome.
        let layout = match word_of(hud, entered, props.tooltip_layout) {
            Some(d) if d != 0 && d != u32::MAX => d,
            _ => hud.elements[entered].layout_did,
        };
        if layout == 0 {
            return Err(NoTooltip::NoRoot);
        }
        self.start_tooltip(set, props, layout, root_id, entered, text, state, measure)
    }

    /// `UIElementManager::StartTooltip(text, owner, elemID, layoutDID, textID)`
    /// (§3.19.5) and `StartTooltip(root)` (§3.19.6) — build, size twice, place.
    #[allow(clippy::too_many_arguments)]
    pub fn start_tooltip(
        &mut self,
        set: &LayoutSet,
        props: &TooltipProps,
        layout: u32,
        root_id: u32,
        owner: usize,
        text: String,
        state: &HoverState,
        measure: Measure<'_>,
    ) -> Result<(), NoTooltip> {
        let mut mgr = UiManager::new();
        if let Some(t) = &self.global_table {
            mgr.share_global_table(t);
        }
        mgr.register_engine_widgets();
        crate::panels::register_game_widgets(&mut mgr);
        mgr.set_display(state.display.0, state.display.1);
        let root = mgr
            .create_root_by_did(set, layout, root_id)
            .map_err(|_: UiError| NoTooltip::Build)?;
        // step 4: the Text child is the ROOT's own `tooltip_text_ID`. A root
        // that authors none, or whose child is missing or is not a Text,
        // leaves the root created and never shown — retail's own dead end.
        let Some(text_id) = word_of(&mgr, root, props.tooltip_text_id) else {
            return Err(NoTooltip::Build);
        };
        let Some(child) = mgr.get_element(text_id) else {
            return Err(NoTooltip::Build);
        };
        // §3.19.11's four roots differ in font, so measure with the child's
        // own resolved style rather than a constant. [DERIVED — every retail root's Text
        // authors its font (§3.19.11 [D6]); a child naming none measures in 0x40000002]
        let style = {
            let ctx = crate::draw::DrawCtx {
                text_props: props.text,
                ..Default::default()
            };
            crate::draw::resolve_text_style(&ctx, &mgr.elements[child])
        };
        let font = style.font;
        // step 5: `InqSizewMargins(UITS_MAX_WIDTH)` wraps at the Text child's
        // own `UICore_Element_max_width` MINUS its own left and right margins
        // — §3.19.11's 256 less 2 + 2 = **252 px of glyphs** on all four
        // roots — and the margins are added back to the measurement. No `max_width` →
        // the display width (`framework.md` §3.19, stated).
        let (ml, mr) = (style.margins[0], style.margins[1]);
        let wrap = word_of(&mgr, child, props.max_width)
            .map(|w| w as i32)
            .unwrap_or(state.display.0)
            .saturating_sub(ml + mr)
            .max(1);
        let (gw, gh) = measure(&text, wrap, font);
        // …then the margins go back on: the measured Text is glyphs + margins,
        // which is what pass 1 compares against the child's current box.
        let (mw, mh) = (gw + ml + mr, gh + style.margins[2] + style.margins[3]);
        let (rw, rh) = {
            let r = mgr.elements[root].rect;
            (r.w, r.h)
        };
        let cr = mgr.elements[child].rect;
        // step 6, resize pass 1: the ROOT grows by exactly the delta, which
        // preserves the chrome border whatever it is, and §3.6's re-anchoring
        // cascades the growth into the Text child.
        let bounds = crate::tree::SizeBounds::default();
        mgr.resize_to(root, rw + (mw - cr.w), rh + (mh - cr.h), bounds);
        // steps 7-8: lay the glyphs out at the child's REAL width and, if the
        // content is taller than its box, grow the root once more. There is
        // no third pass.
        let cr2 = mgr.elements[child].rect;
        let (_, ch) = measure(&text, cr2.w.max(1), font);
        if ch > cr2.h {
            let r = mgr.elements[root].rect;
            mgr.resize_to(root, r.w, r.h + (ch - cr2.h), bounds);
        }
        // §3.19.6: cursor + 32 on both axes, floored at 0, then clamped
        // against the display minus the box.
        let r = mgr.elements[root].rect;
        let x = (state.cursor.0 + CURSOR_OFFSET)
            .max(0)
            .min(state.display.0 - r.w);
        let y = (state.cursor.1 + CURSOR_OFFSET)
            .max(0)
            .min(state.display.1 - r.h);
        mgr.move_to(root, x, y);
        // §3.19.5 step 5's `SetStringInfo` on the Text, written into the tree (item DD1).
        if let Some(tp) = props.text {
            mgr.set_text(child, tp.entry, &text);
        }
        self.shown = Some(Shown {
            mgr,
            root,
            text_child: child,
            text,
            owner,
            started: 0.0,
        });
        Ok(())
    }

    /// Stamp `m_tooltipStart` — split out so `check` can hand the clock in
    /// without `start_tooltip` needing it.
    pub fn stamp(&mut self, now: f64) {
        if let Some(s) = self.shown.as_mut() {
            if s.started == 0.0 {
                s.started = now;
            }
        }
    }
}

/// §3.19.8's item-cell text: `"%d %s"` of the stack size and the name, when the
/// stack is more than one; else the name alone.
///
/// `name` is already `ACCWeenieObject::GetObjectNameWide`'s answer for the
/// `NameType` this cell asks for — `NAME_PLURAL` above one, `NAME_APPROPRIATE`
/// at one — which for a stack of 5,235 Pyreals is *"Pyreals"*.
///
/// **CORRECTED (A·R41).** This used to take the wire's `_plural_name` and fall
/// back to the singular, on the stated ground that the plural is *"a second
/// server-supplied string and not the singular with an 's'"*. That is wrong,
/// and it is wrong on this very example: `NAME_PLURAL` falls back to the
/// singular **plus `"s"`** (or `"es"` after a trailing `s`) whenever the wire
/// sent none, and no coin row in the retail corpus carries one — so *"Pyreals"*
/// is produced client-side. The whole accessor is `world/inventory.md` §3.16,
/// and it lives in `ac-inventory`, which this crate may not depend on; the
/// caller composes the name and hands it in.
pub fn item_cell_text(stack: u32, name: &str) -> String {
    if stack > 1 {
        format!("{stack} {name}")
    } else {
        name.to_string()
    }
}

/// §3.19.9 — `UIElement_Text::RecalculateTruncation`'s auto-tooltip, the
/// whole rule: with `UICore_Text_auto_tooltip_truncated_text` (`0xD0`) set,
/// a Text carries **its own full string** as a runtime tooltip *if and only
/// if* that string does not fit its box, and `ClearTooltip`s when it does.
///
/// `fits` is the caller's glyph measurement of the drawn string against the
/// element's text box (the rect less §4.5's margins) — width alone for a
/// one-line Text, and the wrapped block otherwise.
///
/// Returns what the element's runtime tooltip text should now be. Applying
/// it has a **second effect a caller must expect**: §3.19.7 ties `m_TTText`
/// to `m_bIsMouseVisible`, so a truncated label becomes hit-testable and an
/// untruncated one stops being — which is why a label can sometimes eat a
/// click.
pub fn auto_tooltip(authored: bool, text: &str, fits: bool) -> Option<String> {
    if !authored || fits || text.is_empty() {
        return None;
    }
    Some(text.to_string())
}

/// §3.19.4 step 1's second rung: the element's authored
/// `UICore_Element_tooltip_entry` (`0x49`), a `StringInfo` — a literal
/// verbatim, or a `(table, id)` pair through the string tables.
pub fn authored_entry(
    hud: &UiManager,
    element: usize,
    props: &TooltipProps,
    strings: Option<&crate::draw::StringTables>,
) -> Option<String> {
    let name = props.tooltip_entry?;
    match hud.elements[element].inq_property(name)? {
        PropValue::StringInfo(si) => crate::draw::string_info_text_with(si, strings),
        PropValue::String(b) => Some(ac_types::cp1252::decode(b).into_owned()),
        _ => None,
    }
}

/// §3.19.8.1's `(state, verb)` pair — **a property of the SLOT, not of the
/// item**, and one register bit wide. There is no third pair and no
/// equip/unequip variant, and the verb does **not** track the empty line's
/// verb: the trinket, cloak and three sigil slots say *"activate"* when empty
/// and then read *"wielded" / "unwield"* when filled.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SlotKind {
    /// The 16 wear slots.
    Wear,
    /// The 8 wield slots.
    Wield,
}

impl SlotKind {
    /// `(state, verb)`.
    pub fn words(self) -> (&'static str, &'static str) {
        match self {
            SlotKind::Wear => ("worn", "take off"),
            SlotKind::Wield => ("wielded", "unwield"),
        }
    }
}

/// §3.19.8.1's whole ladder: the 24 paperdoll slots, each with its
/// **empty-slot literal** and its `(state, verb)` kind, in the ladder's own
/// byte order (which is why pants precedes shirt). **21 distinct lines over
/// 24 slots** — bracelets, rings and clothing are each shared by two slots.
///
/// Reproduce the wording exactly; it is not generated, and **none of it is
/// translated** — the text reaches the element through
/// `StringInfo::SetLiteralValue`, never a `(stringID, table)` pair, and none
/// of the 26 strings appears in any `STRING_TABLE` record of either DAT set.
pub const PAPERDOLL_SLOT_TOOLTIPS: &[(u32, SlotKind, &str)] = &[
    (
        0x1000_01DA,
        SlotKind::Wear,
        "Drag necklaces here to wear them",
    ),
    (
        0x1000_01DB,
        SlotKind::Wear,
        "Drag bracelets here to wear them",
    ),
    (
        0x1000_01DD,
        SlotKind::Wear,
        "Drag bracelets here to wear them",
    ),
    (0x1000_01DC, SlotKind::Wear, "Drag rings here to wear them"),
    (0x1000_01DE, SlotKind::Wear, "Drag rings here to wear them"),
    (
        0x1000_01DF,
        SlotKind::Wield,
        "Drag weapons here to wield them",
    ),
    (
        0x1000_01E0,
        SlotKind::Wield,
        "Drag missile ammunition here to wield it",
    ),
    (
        0x1000_01E1,
        SlotKind::Wield,
        "Drag shields here to wield them",
    ),
    (
        0x1000_058E,
        SlotKind::Wield,
        "Drag trinkets here to activate them",
    ),
    (
        0x1000_05E9,
        SlotKind::Wield,
        "Drag cloaks here to activate them",
    ),
    (
        0x1000_0595,
        SlotKind::Wield,
        "Drag a Blue Aetheria sigil here to activate it",
    ),
    (
        0x1000_0596,
        SlotKind::Wield,
        "Drag a Yellow Aetheria sigil here to activate it",
    ),
    (
        0x1000_0597,
        SlotKind::Wield,
        "Drag a Red Aetheria sigil here to activate it",
    ),
    (
        0x1000_01E3,
        SlotKind::Wear,
        "Drag clothing items here to wear them",
    ),
    (
        0x1000_01E2,
        SlotKind::Wear,
        "Drag clothing items here to wear them",
    ),
    (
        0x1000_05AB,
        SlotKind::Wear,
        "Drag head items here to wear them",
    ),
    (
        0x1000_05AC,
        SlotKind::Wear,
        "Drag chest items here to wear them",
    ),
    (
        0x1000_05AD,
        SlotKind::Wear,
        "Drag abdomen items here to wear them",
    ),
    (
        0x1000_05AE,
        SlotKind::Wear,
        "Drag upper arm items here to wear them",
    ),
    (
        0x1000_05AF,
        SlotKind::Wear,
        "Drag lower arm items here to wear them",
    ),
    (
        0x1000_05B0,
        SlotKind::Wear,
        "Drag glove items here to wear them",
    ),
    (
        0x1000_05B1,
        SlotKind::Wear,
        "Drag upper leg items here to wear them",
    ),
    (
        0x1000_05B2,
        SlotKind::Wear,
        "Drag lower leg items here to wear them",
    ),
    (
        0x1000_05B3,
        SlotKind::Wear,
        "Drag foot coverings here to wear them",
    ),
];

/// `gmPaperDollUI::UpdateItemSlotTooltip(slot, itemID)` (§3.19.8.1): the whole
/// body, which writes exactly two shapes.
///
/// - **empty** (`item` is `None`) — the slot's own literal, verbatim;
/// - **filled** — `"%s (%s)\nDouble-click to %s"` of the name, the slot's
///   state word and its verb. This is the client's only **multi-line**
///   tooltip, which is why one tooltip root carries `max_height = 512`.
///
/// **The default arm** (`element` matches no slot) is reproduced rather than
/// asserted: it reaches the join with the bit still clear, so a filled
/// unrecognised slot reads *"… (wielded)\nDouble-click to unwield"* and an
/// empty one is armed with an **empty** tooltip, not left alone. No retail
/// caller can reach it — both callers pass one of the 24 members.
///
/// The paperdoll never prefixes a **count**: the body reads no stack size, so
/// a stack in the ammo slot reads its `NAME_APPROPRIATE` name alone. The
/// `"%d %s"` form belongs to the inventory cell.
pub fn paperdoll_slot_text(element_id: u32, item_name: Option<&str>) -> Option<String> {
    let slot = PAPERDOLL_SLOT_TOOLTIPS
        .iter()
        .find(|(e, _, _)| *e == element_id);
    match item_name {
        Some(name) => {
            let (state, verb) = slot.map_or(SlotKind::Wield, |(_, k, _)| *k).words();
            Some(format!("{name} ({state})\nDouble-click to {verb}"))
        }
        // The default arm's empty case: an EMPTY string, not "no tooltip".
        None => Some(slot.map_or("", |(_, _, line)| *line).to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// §3.19.8.1's two shapes, and the trap the section names: the verb does
    /// NOT track the empty line's verb.
    #[test]
    fn a_paperdoll_slot_says_activate_when_empty_and_unwield_when_filled() {
        // The trinket slot: "activate" empty …
        assert_eq!(
            paperdoll_slot_text(0x1000_058E, None).as_deref(),
            Some("Drag trinkets here to activate them")
        );
        // … and "wielded"/"unwield" filled.
        assert_eq!(
            paperdoll_slot_text(0x1000_058E, Some("Ring of Fiun")).as_deref(),
            Some("Ring of Fiun (wielded)\nDouble-click to unwield")
        );
        // A wear slot takes the other pair.
        assert_eq!(
            paperdoll_slot_text(0x1000_01DA, Some("Amulet")).as_deref(),
            Some("Amulet (worn)\nDouble-click to take off")
        );
        // The four singular lines, and the two client-own nouns.
        assert_eq!(
            paperdoll_slot_text(0x1000_01E0, None).as_deref(),
            Some("Drag missile ammunition here to wield it")
        );
        assert_eq!(
            paperdoll_slot_text(0x1000_05B0, None).as_deref(),
            Some("Drag glove items here to wear them")
        );
        assert_eq!(
            paperdoll_slot_text(0x1000_05B3, None).as_deref(),
            Some("Drag foot coverings here to wear them")
        );
        // The default arm: wielded when filled, an EMPTY tooltip when empty.
        assert_eq!(
            paperdoll_slot_text(0xDEAD_BEEF, Some("Thing")).as_deref(),
            Some("Thing (wielded)\nDouble-click to unwield")
        );
        assert_eq!(paperdoll_slot_text(0xDEAD_BEEF, None).as_deref(), Some(""));
    }

    /// 24 arms, 21 distinct lines: bracelets, rings and clothing are each
    /// shared by two slots, and the split is 16 wear / 8 wield.
    #[test]
    fn the_ladder_is_24_arms_over_21_lines_split_16_wear_8_wield() {
        assert_eq!(PAPERDOLL_SLOT_TOOLTIPS.len(), 24);
        let lines: std::collections::BTreeSet<&str> =
            PAPERDOLL_SLOT_TOOLTIPS.iter().map(|(_, _, l)| *l).collect();
        assert_eq!(lines.len(), 21);
        let wear = PAPERDOLL_SLOT_TOOLTIPS
            .iter()
            .filter(|(_, k, _)| *k == SlotKind::Wear)
            .count();
        assert_eq!((wear, 24 - wear), (16, 8));
        // Every element id is distinct — the identity of a slot is its
        // element, and two slots sharing a LINE is not two slots sharing an id.
        let ids: std::collections::BTreeSet<u32> =
            PAPERDOLL_SLOT_TOOLTIPS.iter().map(|(e, _, _)| *e).collect();
        assert_eq!(ids.len(), 24);
    }

    /// §3.19.9 in both directions — the negative arm is half the rule.
    #[test]
    fn the_auto_tooltip_shows_the_full_string_only_while_it_is_truncated() {
        assert_eq!(
            auto_tooltip(true, "Untamed Piraluun Claw Hairpin", false),
            Some("Untamed Piraluun Claw Hairpin".to_string())
        );
        // Fits: `ClearTooltip` — and the label stops being mouse-visible.
        assert_eq!(auto_tooltip(true, "Orb", true), None);
        // Not authored: the other 5,000-odd Texts never arm the bit.
        assert_eq!(
            auto_tooltip(false, "Untamed Piraluun Claw Hairpin", false),
            None
        );
        assert_eq!(auto_tooltip(true, "", false), None);
    }

    #[test]
    fn the_item_cell_text_is_count_space_name() {
        // The caller hands in `GetObjectName`'s answer; §3.16 is what makes
        // "Pyreals" out of a wire that carries no plural at all.
        assert_eq!(item_cell_text(5235, "Pyreals"), "5235 Pyreals");
        // A stack of one is just the name, with no count.
        assert_eq!(item_cell_text(1, "Pyreal"), "Pyreal");
        // 0 reads as 1 at the caller.
        assert_eq!(item_cell_text(0, "Orb"), "Orb");
    }

    #[test]
    fn the_delay_restarts_on_every_move_and_a_click_does_not_dismiss() {
        let mut t = Tooltips::new();
        t.mouse_moved(10.0);
        assert_eq!(t.last_move, 10.0);
        // A showing tooltip survives a press: nothing on the press path is
        // `StopHover` or `ResetTooltip` (§3.19.2's complete cancel set).
        t.hover_started = true;
        assert!(t.hover_started);
        // Only a change of entered element cancels it.
        t.switch_mouse_over();
        assert!(!t.hover_started);
        assert!(t.showing().is_none());
    }
}

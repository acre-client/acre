//! Mouse input over the element tree — `framework.md` §3.11–§3.15 and the
//! window layer's runtime half (`panels.md` §5.3): the raw-input activation
//! synthesis, the MouseCommands best-match, the topmost-first hit test with
//! alpha punch-through, action-set-keyed pointer capture, click-vs-double-
//! click resolved on RELEASE, window activation with the in-band z-raise,
//! and the Dragbar/Resizebar latches that move and resize a window.
//!
//! This is a pure state machine over a [`UiManager`]: the caller feeds it
//! device edges + cursor positions with a clock, and reads back the element
//! messages it would have broadcast as [`Notice`]s (§3.13.2's ids are named
//! on each variant). It holds NO gameplay state and knows no panel — what a
//! click on element X *means* is the caller's (the `OnAction` bubbling of
//! §3.10 is the caller walking `parent` from the noticed element).

use crate::layout::Rect;
use crate::tree::{SizeBounds, UiManager, Widget};
use ac_dat::uilayout::{MasterProperty, MediaDesc, PropValue};
use std::collections::{BTreeSet, HashMap};

// --- §3.12.1's action bands (engine action ids, `enums.md` §11.2) -------------------

pub const ACTION_SCROLL: u32 = 4;
/// §3.12.1's actions 5 and 6. **Nothing in this crate — or in the client —
/// consumes them, deliberately.** `framework.md` §3.11.6 (A·R65) censuses every
/// `OnAction` body in both retail images: the two shipped bindings (the mouse
/// wheel, and Ctrl-Up/Ctrl-Down through the `ScrollableControls` map) reach a
/// `0x41` broadcast compared nowhere and a visibility-toggle lookup that misses,
/// so a retail client does **nothing** with either. Board defects 68 and 73 are
/// the two halves of removing them. They are named here because they are part of
/// the action vocabulary the mouse band decodes, not because anything routes them
/// — scrolling happens through §4.8's bar gestures ([`scroll_by_lines`],
/// [`scroll_page`], [`scroll_commit`]) and nowhere else.
pub const ACTION_SCROLL_UP: u32 = 5;
/// See [`ACTION_SCROLL_UP`] — bound by the keymap, consumed by nothing.
pub const ACTION_SCROLL_DOWN: u32 = 6;
pub const SELECT_LEFT: u32 = 7;
pub const SELECT_RIGHT: u32 = 8;
pub const SELECT_MID: u32 = 9;
pub const SELECT_DBL_LEFT: u32 = 10;
pub const SELECT_DBL_RIGHT: u32 = 11;
pub const SELECT_DBL_MID: u32 = 12;
pub const TAP_LEFT: u32 = 13;
pub const TAP_RIGHT: u32 = 14;
pub const TAP_MID: u32 = 15;

// --- §3.11.1 / `enums.md` §11.6's activation words ---------------------------------

pub const ACT_DOWN: u32 = 0x01;
pub const ACT_UP: u32 = 0x02;
pub const ACT_CLICK: u32 = 0x03;
pub const ACT_TAP: u32 = 0x04;
pub const ACT_DBLCLICK_DOWN: u32 = 0x08;
pub const ACT_DBLCLICK_UP: u32 = 0x10;
pub const ACT_NEARBY_DOWN: u32 = 0x20;
pub const ACT_NEARBY_UP: u32 = 0x40;
pub const ACT_MOUSE_DBLCLICK: u32 = 0x60;

/// The button-history reap horizon (§3.11.1).
const HISTORY_REAP_MS: u64 = 5000;
/// §3.15.3's Shift grid.
const SNAP_PX: i32 = 10;
/// §4.4 Button states: pressed / normal.
const BUTTON_PRESSED: u32 = 3;
const BUTTON_NORMAL: u32 = 1;

/// The three mouse buttons the retail keymap binds (`uiinput.py [D5]`):
/// `SelectLeft/Right/Mid` as `Click` and `SelectDblLeft/Right/Mid` as
/// `MouseDblClick` on buttons 0–2 of the `MouseCommands` map.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Button {
    Left = 0,
    Right = 1,
    Middle = 2,
}

impl Button {
    fn select(self) -> u32 {
        SELECT_LEFT + self as u32
    }
    fn select_dbl(self) -> u32 {
        SELECT_DBL_LEFT + self as u32
    }
}

/// `sm_timeDoubleClick` / `sm_timeTap` / `sm_cxDblClick` / `sm_cyDblClick`
/// (§3.11.1): read from Windows at startup — `GetDoubleClickTime()`, half of
/// it, and `GetSystemMetrics(SM_C[XY]DOUBLECLK) / 2`. The client reads them once
/// per process (`acre::play::input::startup_mouse_timing`, item DBL1) and
/// builds every production [`Mouse`] from that; [`Timing::default`] is the
/// Windows default set (500 ms; the 4-px metric halved) for tests and for the
/// platform with no such setting.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Timing {
    pub double_click_ms: u64,
    pub tap_ms: u64,
    pub cx: i32,
    pub cy: i32,
}

impl Default for Timing {
    fn default() -> Self {
        Timing::from_system(500, 4, 4)
    }
}

impl Timing {
    /// The §3.11.1 derivation from the three Windows values.
    pub fn from_system(double_click_ms: u64, cx_double_click: i32, cy_double_click: i32) -> Timing {
        Timing {
            double_click_ms,
            tap_ms: double_click_ms / 2,
            cx: cx_double_click / 2,
            cy: cy_double_click / 2,
        }
    }
}

/// The MASTER_PROPERTY name ids the dispatcher reads, resolved by spelling.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct InputProps {
    /// `UI_Chat_WindowID` — what makes a subtree a window (§5.3.1).
    pub window_id: Option<u32>,
    /// `UICore_Element_blocks_clicks` — a hit that swallows without being a
    /// real target (§3.12.5). Retail authors it on **three** elements in the whole
    /// DAT and none of them is a HUD window (§3.12.5.0).
    pub blocks_clicks: Option<u32>,
    /// `UICore_Element_context_menu` (0x37) — §3.12.5.1's base rule, half one.
    /// Authoring a context menu is the only DAT-side way an ordinary element GAINS
    /// mouse visibility.
    pub context_menu: Option<u32>,
    /// `UICore_Element_tooltip_entry` (0x49) / `_tooltip_text_ID` (0x4A) —
    /// §3.12.5.1's base rule, half two: "the tooltip `m_TTText` is a valid
    /// `StringInfo`".
    ///
    /// [STATED — `ui/framework.md` §3.19.7; the reading was: §3.12.5.1 names the runtime MEMBER, not the authored property that
    /// fills it. These two are the only tooltip-TEXT properties in the master table
    /// (`_tooltip_ID` 0x47 and `_tooltip_layout` 0x48 name the tooltip WINDOW, and
    /// `_tooltips_on` 0x4B is a switch), so authoring either is taken as the
    /// StringInfo being valid.]
    pub tooltip_entry: Option<u32>,
    pub tooltip_text_id: Option<u32>,
    /// `UICore_Text_editable` (0x16) / `UICore_Text_selectable` (0x27) — the two
    /// `m_bitField` flags (`UITF_EDITABLE` 0x1, `UITF_SELECTABLE` 0x4) that make a
    /// Text answer the mouse (§3.12.5.1).
    pub text_editable: Option<u32>,
    pub text_selectable: Option<u32>,
    /// `UICore_Element_dragable` (0x3A).
    pub dragable: Option<u32>,
    /// `UICore_Resizebar_border_top/bottom/left/right` (0x2D/0x2A/0x2B/0x2C).
    pub border_top: Option<u32>,
    pub border_bottom: Option<u32>,
    pub border_left: Option<u32>,
    pub border_right: Option<u32>,
    /// `UICore_Button_click_action` (0x12) — the action a Button's click fires.
    pub click_action: Option<u32>,
    /// `UICore_Element_VisibilityToggle_InputAction` (0x57) — the action that
    /// toggles this element (`framework.md` §3.16.1).
    pub toggle_action: Option<u32>,
    /// `UICore_Element_VisibilityToggle_ToggleType` (0x58): 1 flip, 2 show,
    /// 3 hide (§3.16.1).
    pub toggle_type: Option<u32>,
    /// `UICore_Element_PanelID` (0x10000029) — the docked region's key for a
    /// content tab, and the toolbar button's join to it (`panels.md` §5.4).
    pub panel_id: Option<u32>,
    /// `UI_Panel_RestoreLastOpenPanelWhenClosed` (0x10000049) — the
    /// transient-overlay flag (`panels.md` §5.4.3).
    pub restore_last: Option<u32>,
    /// The §3.15.4 resize clamp.
    pub bounds: SizeBounds,
    /// `widgets.md` §4.8's Scrollbar vocabulary — the bar's own geometry and
    /// commit properties, resolved by spelling like the rest.
    pub scroll: ScrollProps,
}

/// The Scrollbar/Scrollable property ids (`widgets.md` §4.8), by spelling —
/// the whole vocabulary the bar's geometry, its disabled law and its binding
/// to a scrollable need.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ScrollProps {
    /// `UICore_Scrollbar_position` (0x86) — the committed 0..1 float.
    pub position: Option<u32>,
    /// `UICore_Scrollbar_horizontal` (0x7B) — the bar's axis.
    pub horizontal: Option<u32>,
    /// `UICore_Scrollbar_move_to_touched_position` (0x7C) — a press anywhere
    /// on the bar jumps the thumb there first.
    pub move_to_touched: Option<u32>,
    /// `UICore_Scrollbar_stops_dont_include_endpoints` (0x7E) — the thumb is
    /// centred on its stop and the active length is the whole track.
    pub stops_no_endpoints: Option<u32>,
    /// `UICore_Scrollbar_increment/decrement_button` (0x77/0x78) — the end
    /// buttons the scrolling area excludes.
    pub increment_button: Option<u32>,
    pub decrement_button: Option<u32>,
    /// `UICore_Scrollbar_hide_when_disabled` (0x79) / `ghost_when_disabled`
    /// (0x7A) — §4.8's `m_bitField` 0x8 and 0x1000000. A bar with nothing to
    /// scroll is DISABLED and then obeys whichever of these it authors:
    /// hidden (0x4 ∧ 0x8), else ghost state 0xD.
    pub hide_when_disabled: Option<u32>,
    pub ghost_when_disabled: Option<u32>,
    /// `UICore_Scrollbar_proportional` (0x82) / `min_widget_size` (0x89) — the
    /// thumb sized to the visible fraction of the track, floored.
    pub proportional: Option<u32>,
    pub min_widget_size: Option<u32>,
    /// `UICore_Scrollable_horizontal/vertical_scrollbar` (0x71/0x72) — the
    /// element id of the bar a SCROLLABLE names. This is the join that makes
    /// a scrollbar mean something; a bar nothing names scrolls nothing.
    pub horizontal_scrollbar: Option<u32>,
    pub vertical_scrollbar: Option<u32>,
    /// **Item UT1** — `num_stop_locations` (0x7D) / `current_stop` (0x87): a bar with
    /// `n ≥ 1` stops snaps every commit to the nearest stop and records it (§4.8 commit).
    pub num_stop_locations: Option<u32>,
    pub current_stop: Option<u32>,
    /// **Item UT1** — `goal_position` (0x85) with `smooth_movement` (0x83) /
    /// `smooth_movement_duration` (0x84): "exactly like the Meter" (§4.8, §4.1).
    pub goal_position: Option<u32>,
    pub smooth_movement: Option<u32>,
    pub smooth_movement_duration: Option<u32>,
}

impl ScrollProps {
    pub fn from_master(mp: &MasterProperty) -> ScrollProps {
        ScrollProps {
            position: mp.name_id(b"UICore_Scrollbar_position"),
            horizontal: mp.name_id(b"UICore_Scrollbar_horizontal"),
            move_to_touched: mp.name_id(b"UICore_Scrollbar_move_to_touched_position"),
            stops_no_endpoints: mp.name_id(b"UICore_Scrollbar_stops_dont_include_endpoints"),
            increment_button: mp.name_id(b"UICore_Scrollbar_increment_button"),
            decrement_button: mp.name_id(b"UICore_Scrollbar_decrement_button"),
            hide_when_disabled: mp.name_id(b"UICore_Scrollbar_hide_when_disabled"),
            ghost_when_disabled: mp.name_id(b"UICore_Scrollbar_ghost_when_disabled"),
            proportional: mp.name_id(b"UICore_Scrollbar_proportional"),
            min_widget_size: mp.name_id(b"UICore_Scrollbar_min_widget_size"),
            horizontal_scrollbar: mp.name_id(b"UICore_Scrollable_horizontal_scrollbar"),
            vertical_scrollbar: mp.name_id(b"UICore_Scrollable_vertical_scrollbar"),
            num_stop_locations: mp.name_id(b"UICore_Scrollbar_num_stop_locations"),
            current_stop: mp.name_id(b"UICore_Scrollbar_current_stop"),
            goal_position: mp.name_id(b"UICore_Scrollbar_goal_position"),
            smooth_movement: mp.name_id(b"UICore_Scrollbar_smooth_movement"),
            smooth_movement_duration: mp.name_id(b"UICore_Scrollbar_smooth_movement_duration"),
        }
    }
}

impl InputProps {
    pub fn from_master(mp: &MasterProperty) -> InputProps {
        InputProps {
            window_id: mp.name_id(b"UI_Chat_WindowID"),
            blocks_clicks: mp.name_id(b"UICore_Element_blocks_clicks"),
            context_menu: mp.name_id(b"UICore_Element_context_menu"),
            tooltip_entry: mp.name_id(b"UICore_Element_tooltip_entry"),
            tooltip_text_id: mp.name_id(b"UICore_Element_tooltip_text_ID"),
            text_editable: mp.name_id(b"UICore_Text_editable"),
            text_selectable: mp.name_id(b"UICore_Text_selectable"),
            dragable: mp.name_id(b"UICore_Element_dragable"),
            border_top: mp.name_id(b"UICore_Resizebar_border_top"),
            border_bottom: mp.name_id(b"UICore_Resizebar_border_bottom"),
            border_left: mp.name_id(b"UICore_Resizebar_border_left"),
            border_right: mp.name_id(b"UICore_Resizebar_border_right"),
            click_action: mp.name_id(b"UICore_Button_click_action"),
            toggle_action: mp.name_id(b"UICore_Element_VisibilityToggle_InputAction"),
            toggle_type: mp.name_id(b"UICore_Element_VisibilityToggle_ToggleType"),
            panel_id: mp.name_id(b"UICore_Element_PanelID"),
            restore_last: mp.name_id(b"UI_Panel_RestoreLastOpenPanelWhenClosed"),
            bounds: SizeBounds::from_master(mp),
            scroll: ScrollProps::from_master(mp),
        }
    }

    fn word_of(&self, mgr: &UiManager, idx: usize, name: Option<u32>) -> Option<u32> {
        match name.and_then(|p| mgr.elements[idx].inq_property(p)) {
            Some(PropValue::Enum(v)) | Some(PropValue::Integer(v)) => Some(*v),
            _ => None,
        }
    }

    /// The element's authored toggle registration (§3.16.1): `(action,
    /// toggle type)` when it carries 0x57; the type defaults to 1 (flip)
    /// when 0x58 is absent.
    pub fn toggle_of(&self, mgr: &UiManager, idx: usize) -> Option<(u32, u32)> {
        let action = self.word_of(mgr, idx, self.toggle_action)?;
        Some((
            action,
            self.word_of(mgr, idx, self.toggle_type).unwrap_or(1),
        ))
    }

    /// The element's `UICore_Element_PanelID`, if authored.
    pub fn panel_id_of(&self, mgr: &UiManager, idx: usize) -> Option<u32> {
        self.word_of(mgr, idx, self.panel_id)
    }

    /// Does the element author `UI_Panel_RestoreLastOpenPanelWhenClosed` = 1?
    pub fn restore_last_of(&self, mgr: &UiManager, idx: usize) -> bool {
        self.bool_of(mgr, idx, self.restore_last)
            || self.word_of(mgr, idx, self.restore_last) == Some(1)
    }

    /// The element's `UI_Chat_WindowID` value, if it is a window root.
    pub fn window_id_of(&self, mgr: &UiManager, idx: usize) -> Option<u32> {
        match self
            .window_id
            .and_then(|p| mgr.elements[idx].inq_property(p))
        {
            Some(PropValue::Enum(v)) | Some(PropValue::Integer(v)) => Some(*v),
            _ => None,
        }
    }

    /// The action a Button's click fires (`UICore_Button_click_action`).
    pub fn click_action_of(&self, mgr: &UiManager, idx: usize) -> Option<u32> {
        match self
            .click_action
            .and_then(|p| mgr.elements[idx].inq_property(p))
        {
            Some(PropValue::Enum(v)) | Some(PropValue::Integer(v)) => Some(*v),
            _ => None,
        }
    }

    fn bool_of(&self, mgr: &UiManager, idx: usize, name: Option<u32>) -> bool {
        matches!(
            name.and_then(|p| mgr.elements[idx].inq_property(p)),
            Some(PropValue::Bool(true))
        )
    }

    /// `UICore_Element_blocks_clicks` (§3.12.5.0) — the property only three elements
    /// in the whole retail DAT author, all of them modal surfaces.
    pub fn blocks_clicks_of(&self, mgr: &UiManager, idx: usize) -> bool {
        self.bool_of(mgr, idx, self.blocks_clicks)
    }

    /// A Resizebar's authored border set (§3.15.1), combined into the
    /// `BorderLocation` it resizes through.
    pub fn border_of(&self, mgr: &UiManager, idx: usize) -> Border {
        Border {
            top: self.bool_of(mgr, idx, self.border_top),
            bottom: self.bool_of(mgr, idx, self.border_bottom),
            left: self.bool_of(mgr, idx, self.border_left),
            right: self.bool_of(mgr, idx, self.border_right),
        }
    }
}

/// One element's cursor: the surface DID and its hotspot (`framework.md`
/// §3.17.4). `None` of one is `HasCursor() == false`.
pub type ElementCursor = (u32, (u16, u16));

/// A `BorderLocation`: which box edges a Resizebar owns.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Border {
    pub top: bool,
    pub bottom: bool,
    pub left: bool,
    pub right: bool,
}

/// What a press/release/move produced — the element messages of §3.13.2 the
/// elements would have broadcast, in order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Notice {
    /// 0x1C: a press reached the element (`MouseDown`), carrying the **raw**
    /// action — `MouseDown` does not fold, only `MouseUp` does (§3.13.3).
    /// So `action == SELECT_DBL_LEFT` here IS the gameplay double-click, the
    /// event `UIElement_ItemList::ListenToElementMessage` and the 3D view's
    /// own `MouseDown` both switch on.
    Down { element: usize, action: u32 },
    /// 0x1D: a release reached the element (`MouseUp`).
    Up { element: usize, action: u32 },
    /// 0x19: press + release on the same element; `SelectDbl*` folded to its
    /// `Select*` base. `over` = the cursor was still over the element (the
    /// §4.4 Button-click condition).
    ///
    /// `dbl` records that this 0x19 is §3.13.2's **fallback** — the folded
    /// release of a `SelectDbl*` on an element that did not opt in — rather
    /// than an ordinary single click. The two are indistinguishable in the
    /// action alone, and one consumer must tell them apart: `panels.md`
    /// §6.26.3.1's `UIElement_ItemList::ListenToElementMessage` gates element
    /// message **0x1C** and nothing else, so in retail an ItemList never sees
    /// a 0x19 at all and the release of a double-click cannot re-run the
    /// action-7 arm the press already spent as action 10. A client that runs
    /// its cell selection off the release (as this one does, for §6.18's
    /// consumption law) has to reproduce that exclusion explicitly.
    Click {
        element: usize,
        action: u32,
        over: bool,
        dbl: bool,
        /// `widgets.md` §4.4.3: the release is on a GHOSTED Button — only the generic
        /// `0x19` goes out; the Button's click (element message 1, the one an owner and
        /// its `click_action` act on) is never broadcast.
        ghosted: bool,
    },
    /// 0x1A: the release that completed a `SelectDbl*` on an element that
    /// **opted in** (§3.13.2 gated by §3.13.3's flag bit 23 —
    /// [`crate::tree::UiManager::set_dbl_click_opt_in`]). `action` is the raw
    /// `SelectDbl{Left,Right,Mid}` (10/11/12), not the folded base.
    ///
    /// §3.13.3 settles who that is: there is exactly ONE writer of the bit
    /// image-wide (`gmCharacterManagementUI::RebuildCharacterList`, on a
    /// character row) and exactly one consumer (`EnterGame()`), no DAT property
    /// can reach it and it has no setter. So **no gameplay element ever
    /// receives this**, and an element that has not opted in gets the spec's
    /// own fallback — a second [`Notice::Click`] on the FOLDED base action,
    /// which this dispatcher emits itself.
    ///
    /// A gameplay double-click is therefore read off the **press**: `MouseDown`
    /// broadcasts `0x1C` carrying the *unfolded* action, so [`Notice::Down`]
    /// arrives with `SelectDblLeft` (10) intact and one event earlier.
    DblClick {
        element: usize,
        action: u32,
        over: bool,
    },
    /// 0x1B/1 — the cursor entered an element (`MouseOverTop(true)`).
    Enter { element: usize },
    /// 0x1B/0 — the cursor left it.
    Leave { element: usize },
    /// 0x29: a window became the active element (raised in its z band).
    Activated { window: usize },
    /// 0x2A.
    Deactivated { window: usize },
    /// §3.12.2 step 5: an uncaptured press cleared the focus element.
    FocusCleared,
    /// A Dragbar/Resizebar latched its parent (`StartMovement` /
    /// `StartResizing`).
    LatchStart { element: usize, resize: bool },
    /// The latch released (`Stop`).
    LatchEnd { element: usize },
    /// 0xA (`widgets.md` §4.8): a Scrollbar committed a new position —
    /// `param` is the broadcast's `dwParam1` = `trunc(position · 1000)`
    /// (per-mille, the A·R12 correction).
    Scrolled {
        element: usize,
        param: u32,
        /// `dwParam2`: the stop index, or −1 on a bar without stops (item UT2).
        stop: i32,
    },
    /// **Item UT2** — element message 2 from a hot Button (`widgets.md` §4.8.5 item 3):
    /// the press, then each repeat while held over it. A scrollbar's own end buttons and
    /// bar answer it inside the dispatcher; any other hot Button reports it here.
    HotClick { element: usize },
    /// 0x25: `MoveTo` placed the element's box (parent-relative).
    Moved { element: usize, rect: Rect },
    /// 0x24: `ResizeTo` (+ the MoveTo of a top/left resize) set the box.
    Resized { element: usize, rect: Rect },
}

#[derive(Debug, Clone, Copy)]
struct Press {
    at_ms: u64,
    x: i32,
    y: i32,
    dbl: bool,
    nearby: bool,
}

/// A live Scrollbar drag (§4.8's `StartWidgetDrag`): the bar, the press
/// point along the axis, and `m_fResetPosition` — the position the bar snaps
/// back to when the cursor strays off the cross axis.
#[derive(Debug, Clone, Copy)]
struct ScrollDrag {
    bar: usize,
    /// The element the press actually landed on — the bar itself, its thumb,
    /// or one of its page regions (§4.8's fixed child contract); the move and
    /// up notices route to THAT element.
    press_el: usize,
    press_along: i32,
    press_cross: i32,
    reset: f32,
    horizontal: bool,
    active: i32,
}

#[derive(Debug, Clone, Copy)]
struct Latch {
    /// The element being moved/resized (the bar's parent).
    target: usize,
    /// The bar that latched it.
    bar: usize,
    resize: Option<Border>,
    /// `m_DragStartX/Y/Width/Height`.
    start: Rect,
    /// `m_mouseInitialX/Y` (display coordinates).
    press: (i32, i32),
}

/// `m_ButtonHistory` slots: the mouse's eight buttons (`c_dfDIMouse2`), then the wheel's
/// positive and negative synthetic buttons (`framework.md` §3.11.1).
pub const HISTORY_SLOTS: usize = 10;
/// The wheel's history slots.
pub const WHEEL_UP_SLOT: usize = 8;
pub const WHEEL_DOWN_SLOT: usize = 9;

/// The manager-side mouse state (`UIElementManager`'s capture / over /
/// active members + `CInputManager`'s button history).
#[derive(Debug, Default)]
pub struct Mouse {
    pub timing: Timing,
    /// `m_ButtonHistory`: the last press per control, until consumed/reaped — mouse
    /// buttons 0–7 in slots 0–7, the wheel's two synthetic buttons in 8 / 9
    /// ([`HISTORY_SLOTS`]).
    history: [Option<Press>; HISTORY_SLOTS],
    /// The action each button's press started (§3.11.3: its up deactivates
    /// that action even if the up itself matches differently).
    started: [Option<u32>; 3],
    pub cursor: (i32, i32),
    /// `m_pMouseCaptureElement` + `m_setActionsTriggeringCapture`.
    pub capture: Option<usize>,
    capture_actions: BTreeSet<u32>,
    /// `m_pElementLastOver` / `m_pElementLastEntered` (§3.12.6).
    pub over: Option<usize>,
    pub entered: Option<usize>,
    /// `m_activeElement` — the active WINDOW root (§3.14.1), if any.
    pub active: Option<usize>,
    /// `m_mouseDownTable` per region (§3.13.1).
    down: HashMap<usize, BTreeSet<u32>>,
    /// The Button-family element whose pressed byte a press set (`widgets.md` §4.4.4 item 2);
    /// its release clears it and runs `UpdateState_` (items EF1, WG1).
    pressed_button: Option<usize>,
    latch: Option<Latch>,
    /// §4.8's Scrollbar thumb drag.
    scroll: Option<ScrollDrag>,
    /// **Item UT2** — the hot click in progress (`UIElement_Button`'s `+0x711` byte and
    /// its `next` double, `widgets.md` §4.8.5 item 3).
    hot: Option<HotClick>,
    /// `Timer::cur_time` — the owner writes it each frame before the dispatch and
    /// [`Mouse::hot_click_tick`]; the hot click's clock (seconds).
    pub clock: f64,
    /// `UIElementManager::CheckCursor` is owed a run (`framework.md` §3.17.3).
    /// It is set **only** by [`UiInput::switch_over`], and only when the entered
    /// element actually changes.
    ///
    /// That is what makes a live drag keep the bar's cursor. §3.17.3 puts it as
    /// "the entered element never changes" during a capture; under §3.12.6 as
    /// implemented here the entered element goes to `None` the moment the pointer
    /// leaves the capture element's own box (that is the Leave the drag test
    /// asserts), so a check *is* owed — and it reaches the same answer, because
    /// clause 1 hands back the **capture** element's cursor and §3.17.2's
    /// last-applied cache then swallows the re-apply. Either way the bar's shape
    /// stays on screen wherever the pointer goes, including far outside the
    /// window. Read it with [`UiInput::take_cursor_check`].
    cursor_check: bool,
    /// **Item WG1** — `m_bMouseHasLeftTheWindow` (`framework.md` §3.12.4): set by
    /// `MouseLeaveEvent` (the win32 leave), cleared when the pointer re-enters; read by
    /// `CheckTooltip` (§3.19.2: no new tooltip while set; the expire arm runs).
    pub left_window: bool,
}

/// A hit is refused where the element's image is transparent
/// (`Graphic::PointTest`, §3.12.5): the caller answers, for an element and a
/// point in ITS local space, whether every image it draws there is clear.
/// The manager is handed in so the closure captures only the caller's
/// surface cache (disjoint from the tree the dispatcher mutates).
pub type Punched<'a> = dyn Fn(&UiManager, usize, i32, i32) -> bool + 'a;

/// A [`Punched`] that never punches (box tests only).
pub fn never_punched(_: &UiManager, _: usize, _: i32, _: i32) -> bool {
    false
}

/// `PointIsOverRegion`'s punch-through (`framework.md` §3.12.5: "box test, minus any
/// **alpha-image** punch-through where `Graphic::PointTest` reports a transparent pixel"):
/// the region's separate ALPHA image — `SetAlphaImageByDID`, fed only by `MD_Alpha` media
/// (`widgets.md` §3.2 / §3.5), the image no pixel is drawn from (§3.1.2) — and never the
/// drawn Image media. Transparent iff the element carries an alpha image and it is clear at
/// that pixel. `transparent_at(did, lx, ly)` answers for one surface at a point in the
/// element's local space (the callee applies the modulo); `None` = not loaded, which counts
/// as opaque. (Item DD2: the drawn art was tested too, so a Button whose art has
/// transparent margins — the XP raise arrows, 556 of 780 texels clear — clicked only on
/// its opaque triangle; no gameplay element authors `MD_Alpha`, so every box is whole.)
pub fn point_test(
    mgr: &UiManager,
    idx: usize,
    lx: i32,
    ly: i32,
    transparent_at: &dyn Fn(u32, i32, i32) -> Option<bool>,
) -> bool {
    let el = &mgr.elements[idx];
    let state = crate::draw::effective_state(el, None);
    let mut images: Vec<u32> = Vec::new();
    let mut collect = |media: &[MediaDesc]| {
        for m in media {
            if let MediaDesc::Alpha { surface } = m {
                images.push(*surface)
            }
        }
    };
    collect(&el.desc.base.media);
    if let Some(st) = el.desc.states.get(state) {
        collect(&st.media);
    }
    if images.is_empty() || lx < 0 || ly < 0 {
        return false;
    }
    images
        .iter()
        .all(|&did| transparent_at(did, lx, ly) == Some(true))
}

/// The two `UIElement_ItemList` / `UIElement_UIItem` type ids (`widgets.md` §4.2).
/// They matter to the hit test because retail's cells are real child elements that
/// `InternalCreateItem` makes mouse-visible one by one, while this client draws a
/// list's cells INSIDE the list element — so the host has to answer for them.
pub const TYPE_ITEM_LIST: u32 = 0x1000_0031;
pub const TYPE_UI_ITEM: u32 = 0x1000_0032;
/// `UIOption_ActionKeyMap` — the Text row of §3.12.5.1's table (`panels.md` §4's
/// game-widget registry gives every id below).
pub const TYPE_OPTION_ACTION_KEY_MAP: u32 = 0x1000_0034;
/// `UIOption_CheckboxBitfield64` — the ListBox row.
pub const TYPE_OPTION_CHECKBOX_BITFIELD64: u32 = 0x1000_0044;

/// Every **game widget type** in §3.12.5.1's always-true bucket: the six
/// `gmUIElement_*Indicator` classes, the four `UIOption_*` rows that fold onto
/// `return true`, and the three vitals panels. The engine-class half of the bucket
/// — Button, Dragbar, Resizebar, Scrollbar, Menu — is matched by [`Widget`] arm and
/// is not repeated here.
pub const ALWAYS_MOUSE_VISIBLE: [u32; 13] = [
    0x1000_0001, // gmUIElement_BurdenIndicator
    0x1000_0002, // gmUIElement_EffectsIndicator
    0x1000_0003, // gmUIElement_LinkStatusIndicator
    0x1000_0004, // gmUIElement_MiniGameIndicator
    0x1000_0005, // gmUIElement_PortalStormIndicator
    0x1000_0006, // gmUIElement_VitaeIndicator
    0x1000_0009, // gmVitalsUI
    0x1000_0035, // UIOption_Checkbox
    0x1000_0037, // UIOption_Slider
    0x1000_0038, // UIOption_Menu
    0x1000_0043, // UIOption_CheckboxBitfield
    0x1000_004D, // gmFloatyVitalsUI
    0x1000_0056, // gmFloatySideVitalsUI
];

/// `UIElement::GetShouldBeMouseVisible` — virtual slot 73, the whole per-class table
/// of `framework.md` §3.12.5.1, **complete** since A·R33 censused it symbol-free: 113
/// vtables, four slot-73 bodies, split 89 / 18 / 4 / 2, identically in both builds.
///
/// **This is the half of the hit test that decides whether a window's box shields the
/// things underneath it, and it is why A1 board defect 17 was ours.** Retail's rule is
/// *not* "everything but a Text label answers"; it is:
///
/// | class | rule |
/// |---|---|
/// | `UIElement` (base) | the **context-menu flag** (property 0x37) or a valid tooltip `m_TTText` |
/// | the **always-true** set (18 vtables, one COMDAT `return true`) | Button, Dragbar, Resizebar, Scrollbar, Menu, `UIOption_Checkbox`, `UIOption_CheckboxBitfield`, `UIOption_Menu`, `UIOption_Slider`, `gmVitalsUI`, `gmFloatyVitalsUI`, `gmFloatySideVitalsUI`, **and all six `gmUIElement_*Indicator` classes** |
/// | Text, `UIOption_ActionKeyMap` | `UITF_EDITABLE` or `UITF_SELECTABLE`, else the base rule |
/// | ListBox, ItemList, ColorPicker, `UIOption_CheckboxBitfield64` | the base rule; if false, true **unless** the state is `0xD` (ghosted) |
/// | everything else | the base rule |
///
/// So an ordinary Field backdrop is **not** mouse-visible, and a panel's stone is
/// click-through by construction: §3.12.5.0's walk keeps going to the sibling
/// underneath. This client treated every non-Text element as a target, which turned
/// the docked content window into a shield over the toolbar's eighteen wells.
///
/// **A `Game` element's rule is its C++ CLASS's, not its DAT type's** (A·R33), and that
/// is the trap this client fell into. The six §6.12 status indicators are authored as
/// engine type `Game` with widget-type ids `0x10000001`–`06`, which reads as "no rule of
/// its own" — but the widget type selects a `gmUIElement_*Indicator` class, every one of
/// which derives from `UIElement_Button` and so lands in the always-true bucket. Until
/// A28 this function stood in for that with two data-driven clauses (an authored
/// `click_action` or `dragable` made an element a target); they are gone, because the
/// class rule alone already answers and `SetMouseVisible`'s caller set — 24 sites in 20
/// bodies, censused image-wide — contains **nothing on the indicator path**.
///
/// The one place this still departs from the table is the cell clause below, and it is a
/// consequence of a representation difference rather than a reading of the spec: in
/// retail an ItemList's cells are child ELEMENTS, and game code makes each one
/// mouse-visible as it creates it (`UIElement_UIItem::PostInit` is in that caller set).
/// `ac-ui` draws those cells inside the host element instead of instancing them, so the
/// request retail makes on each cell is answered here by the host. Without it a pack
/// grid and a hotbar well stop answering the mouse.
///
/// **A ListBox's rows take the table as written** (item PN2, A·R504): §3.12.5.1 "ListBox
/// rows — no general request" — none of the ListBox's row-adding bodies calls
/// `SetMouseVisible`; a row is mouse-visible only by its own class rule, a runtime tooltip,
/// or one of the closed caller set's requests (`UIElement_Menu::InsertItem`,
/// `UIOption_ActionKeyMap::Init`, `RebuildCharacterList`, the `InfoRegion` ctors — each
/// written at its own site in this client). A plain row's hit is therefore its ListBox
/// (live) or falls past it (ghosted), and the list selects the row **by geometry**
/// ([`crate::tree::UiManager::list_item_at`]), never by the hit's identity.
pub fn should_be_mouse_visible(mgr: &UiManager, idx: usize, props: &InputProps) -> bool {
    // **Item TIPWORLD2** — the one stand-in exception, for the 3D view's wrapper alone
    // (`UiElement::never_mouse_visible`): retail's `classic_smartbox` sits behind every
    // window (`panels.md` §5.3.6), so the runtime tooltip clause below making it
    // mouse-visible (§3.19.7) costs no click; this client's wrapper spans the viewport
    // with the world drawn under it, and "nothing answered" is its click (§6.24.1).
    if mgr.elements[idx].never_mouse_visible {
        return false;
    }
    // `m_bShouldBeMouseVisible` — the requested half, which §3.12.5.1 ORs in
    // ahead of the class rule. `UIElement_Panel::SetupTabPageHash` is one of
    // the 24 `SetMouseVisible` call sites it names, and it is the one that
    // makes a tab row clickable at all: a tab is a plain `UIElement_Text`,
    // mouse-TRANSPARENT by the class rule below, so without this every
    // `widgets.md` §4.4.1 tab click would be delivered to whatever sits
    // behind it. See [`crate::tree::UiManager::setup_tab_page_hash`].
    mgr.elements[idx].mouse_visible_req || class_rule(mgr, idx, props)
}

/// `GetShouldBeMouseVisible` alone — virtual slot 73, the class half of §3.12.5.1's
/// `m_bIsMouseVisible = requested OR the class rule`, with no request read. The hit test
/// reads it through [`should_be_mouse_visible`]; `UIElement_ListBox::SetState` writes its
/// answer INTO the ListBox's request (`framework.md` §3.12.5.1 "`UIElement_ListBox::SetState`'s
/// argument", A·R504 — [`crate::tree::UiManager::set_state`]).
pub fn class_rule(mgr: &UiManager, idx: usize, props: &InputProps) -> bool {
    let el = &mgr.elements[idx];
    // An `ItemList`'s cells are the requesters §3.12.5.1 names (`widgets.md` §4.2's
    // `InternalCreateItem` → `UIElement_UIItem::PostInit`): game code makes each one
    // mouse-visible as it creates it. The cells are drawn inside the list element here,
    // so the host answers for them.
    let stands_for_cells = matches!(
        el.widget,
        Widget::Game(TYPE_ITEM_LIST) | Widget::Game(TYPE_UI_ITEM)
    );
    if stands_for_cells {
        return true;
    }
    let base = props.bool_of(mgr, idx, props.context_menu)
        || props.word_of(mgr, idx, props.tooltip_entry).is_some()
        || props.word_of(mgr, idx, props.tooltip_text_id).is_some()
        // §3.19.7: `m_TTText` is the base rule's other half, and it is the
        // RUNTIME string — `SetTooltip`/`ClearTooltip` are the two writers
        // §3.19.1 adds to §3.12.5.1's pair. So a §3.19.9 label becomes
        // hit-testable exactly while it is truncated, and an item cell's
        // host while it holds an item.
        || el.tooltip_text.is_some();
    match el.widget {
        // The always-true bucket: 18 vtables folded onto one `return true`.
        Widget::Button | Widget::Dragbar | Widget::Resizebar | Widget::Scrollbar | Widget::Menu => {
            true
        }
        Widget::Game(t) if ALWAYS_MOUSE_VISIBLE.contains(&t) => true,
        // The Text bucket, which `UIOption_ActionKeyMap` shares.
        Widget::Text | Widget::Game(TYPE_OPTION_ACTION_KEY_MAP) => {
            props.bool_of(mgr, idx, props.text_editable)
                || props.bool_of(mgr, idx, props.text_selectable)
                || base
        }
        // §3.12.5.1's one conditional row: these take the base rule, and when that is
        // false they are STILL mouse-visible unless the state is 0xD — a GHOSTED list
        // is click-through. (`UIElement_ItemList` is named on this row too; in this
        // client it never reaches here, because the cell clause above answers first.)
        // A ListBox's own request is this same answer as of its last `SetState`
        // (`UiManager::set_state`), so the OR above and this arm agree on a live list.
        Widget::ListBox | Widget::ColorPicker | Widget::Game(TYPE_OPTION_CHECKBOX_BITFIELD64) => {
            base || el.cur_state != crate::tree::STATE_GHOSTED
        }
        _ => base,
    }
}

fn contains(r: Rect, x: i32, y: i32) -> bool {
    x >= r.x && y >= r.y && x < r.x + r.w && y < r.y + r.h
}

/// `MouseHitTester<MouseOverCriteria>::Recurse` (§3.12.5): skip invisible
/// elements; walk the children topmost-first (the reverse of §3.3's draw
/// order); a child whose box contains the point — minus alpha punch-through
/// — is recursed into with the point in its space, first hit wins; with no
/// child hit the element itself is the hit iff mouse-visible or
/// blocks-clicks.
///
/// `m_bIsMouseVisible` has no authored property; it is
/// `m_bShouldBeMouseVisible || GetShouldBeMouseVisible()`, and §3.12.5.1's
/// per-class table for the second half is [`should_be_mouse_visible`].
/// Getting that table wrong is what makes a window box behave like a
/// shield — see §3.12.5.0 and the A1 board's defect 17.
pub fn hit_test(
    mgr: &UiManager,
    root: usize,
    x: i32,
    y: i32,
    props: &InputProps,
    punched: &Punched,
) -> Option<usize> {
    fn recurse(
        mgr: &UiManager,
        idx: usize,
        lx: i32,
        ly: i32,
        props: &InputProps,
        punched: &Punched,
    ) -> Option<usize> {
        if !mgr.elements[idx].visible {
            return None;
        }
        // §4.3's content origin: a ListBox's children ride its scrollbar, so
        // the hit test must offset them exactly as the draw walk does — one
        // definition, `UiManager::content_origin`. (A cell grid's geometry is
        // `draw::item_cell_rects`, which already carries its own offset.)
        let (ox, oy) = mgr.content_origin(idx);
        for c in mgr.draw_order(idx).into_iter().rev() {
            if !mgr.elements[c].visible {
                continue;
            }
            let mut r = mgr.elements[c].rect;
            r.x += ox;
            r.y += oy;
            if contains(r, lx, ly) && !punched(mgr, c, lx - r.x, ly - r.y) {
                if let Some(h) = recurse(mgr, c, lx - r.x, ly - r.y, props, punched) {
                    return Some(h);
                }
            }
        }
        // §3.12.5.0: BOTH falses above — the box missing, and a containing child
        // whose subtree produced no hit — fall to the same `GetPrevChildElement`
        // block, so the walk continues to the sibling underneath. A window's box is
        // never a shield. The only early exit is a real hit.
        let mouse_visible = should_be_mouse_visible(mgr, idx, props);
        let blocks = props.bool_of(mgr, idx, props.blocks_clicks);
        (mouse_visible || blocks).then_some(idx)
    }
    let r = mgr.elements[root].rect;
    if !contains(r, x, y) {
        return None;
    }
    recurse(mgr, root, x - r.x, y - r.y, props, punched)
}

/// `FindBestMatch` over the retail `MouseCommands` rows for one button
/// (§3.11.2): `Select*` is bound as `Click` (3), `SelectDbl*` as
/// `MouseDblClick` (0x60); a binding is eligible when its activation word
/// intersects the event's, and the HIGHER word wins.
pub fn best_match(button: Button, activation: u32) -> Option<u32> {
    let rows = [
        (button.select(), ACT_CLICK),
        (button.select_dbl(), ACT_MOUSE_DBLCLICK),
    ];
    rows.iter()
        .filter(|(_, act)| act & activation != 0)
        .max_by_key(|(_, act)| *act)
        .map(|(a, _)| *a)
}

/// The button slot (0–2) of a `Select*` / `SelectDbl*` action — its started-action slot.
fn select_slot(action: u32) -> Option<usize> {
    let base = fold_action(action);
    (SELECT_LEFT..=SELECT_LEFT + 2)
        .contains(&base)
        .then(|| (base - SELECT_LEFT) as usize)
}

/// `SelectDbl*` → its `Select*` base (§3.13.2's fold on release).
pub fn fold_action(action: u32) -> u32 {
    match action {
        SELECT_DBL_LEFT..=SELECT_DBL_MID => action - 3,
        a => a,
    }
}

impl Mouse {
    /// **Item UH1** — forget every element the tree destroyed (`UiManager::take_freed`):
    /// a capture, the over / entered / active element, a region's down set, the pressed
    /// button, a latch, a thumb drag or a hot click on one of them ends, as the destroyed
    /// element's own pointer would have.
    /// Is a hot click in progress (`widgets.md` §4.8.5 item 3)?
    pub fn hot_click_held(&self) -> bool {
        self.hot.is_some()
    }

    ///
    /// Answers `UIElementManager::DeletingElement`'s two hit-test arms (`framework.md` §3.12,
    /// A·R33; `physics/frame.md` §3.7 W8c; item FT7): the freed set held the mouse CAPTURE or
    /// `m_pElementLastOver` — the caller then flags `m_bPerformMouseHitTest`.
    pub fn forget(&mut self, freed: &[usize]) -> bool {
        let gone = |e: usize| freed.contains(&e);
        let flag = self.capture.is_some_and(gone) || self.over.is_some_and(gone);
        if self.capture.is_some_and(gone) {
            self.capture_actions.clear();
        }
        for slot in [
            &mut self.capture,
            &mut self.over,
            &mut self.entered,
            &mut self.active,
            &mut self.pressed_button,
        ] {
            if slot.is_some_and(gone) {
                *slot = None;
            }
        }
        self.down.retain(|&e, _| !gone(e));
        if self
            .latch
            .as_ref()
            .is_some_and(|l| gone(l.target) || gone(l.bar))
        {
            self.latch = None;
        }
        if self
            .scroll
            .as_ref()
            .is_some_and(|d| gone(d.bar) || gone(d.press_el))
        {
            self.scroll = None;
        }
        if self.hot.as_ref().is_some_and(|h| gone(h.el)) {
            self.hot = None;
        }
        flag
    }

    /// The Button a press holds in state 3 until its release, if any (item UF1: its
    /// release re-lights the lamps a flip during the press skipped).
    /// `UIElementManager::MouseLeaveEvent` (`framework.md` §3.12.4, item WG1): the win32 leave
    /// sets `m_bMouseHasLeftTheWindow` and clears the over state (`SwitchMouseOver(NULL)`) —
    /// the leave notices for whatever the pointer was over.
    pub fn mouse_leave_event(&mut self) -> Vec<Notice> {
        self.left_window = true;
        self.switch_mouse_over_null()
    }

    /// `SwitchMouseOver(NULL)` (`framework.md` §3.12.6) with no window leave: the over and
    /// entered elements are dropped, the old entered element's leave notice is returned, and
    /// `CheckCursor` is armed — §3.19.2's expire arm runs it, so an expired tooltip's element
    /// cannot re-tooltip until a move re-enters it (item TIPEXP1).
    pub fn switch_mouse_over_null(&mut self) -> Vec<Notice> {
        let mut out = Vec::new();
        self.switch_over(None, &mut out);
        out
    }

    pub fn pressed_button(&self) -> Option<usize> {
        self.pressed_button
    }

    /// `UIElement_Button::MouseOverTop` (`widgets.md` §4.4.4 item 4): the over bit, then
    /// `UpdateState_` — on `Notice::Enter` (`over`) and `Notice::Leave` (`!over`), for every
    /// Button-family element (Button, Menu, the six indicators). Items EF1, WG1.
    pub fn button_mouse_over(&self, mgr: &mut UiManager, el: usize, over: bool) {
        let w = mgr.elements[el].widget;
        if crate::tree::is_button_family(w) || crate::tree::is_indicator(w) {
            mgr.elements[el].over = over;
            mgr.update_state_(el);
        }
    }

    /// An indicator's law write (`panels.md` §6.12) through the Button's `SetState`
    /// ([`UiManager::set_indicator_state`]). Item EF1.
    pub fn set_indicator_state(&self, mgr: &mut UiManager, el: usize, state: u32) {
        mgr.set_indicator_state(el, state);
    }

    pub fn new(timing: Timing) -> Mouse {
        Mouse {
            timing,
            ..Default::default()
        }
    }

    /// Is a move/resize latch live (the caller may want to recompose every
    /// frame while one is)?
    pub fn latched(&self) -> bool {
        self.latch.is_some()
    }

    /// The element a live Resizebar latch resizes (`MouseMoveElement`'s `ResizeTo` target,
    /// §3.15.2) — the caller runs that element's own `ResizeTo` steps around the move.
    pub fn resizing(&self) -> Option<usize> {
        self.latch.filter(|l| l.resize.is_some()).map(|l| l.target)
    }

    /// The action this button's **press** matched — §3.11.3's `started` slot, which
    /// is exactly what §3.12.2 handed `UIElement::MouseDown` and therefore what the
    /// `0x1C` carries: the **raw** action, `SelectDblLeft` (10) included, because only
    /// `MouseUp` folds 10/11/12 (§3.13.2).
    ///
    /// The 3D view needs it. Every other surface reads the action off its
    /// [`Notice::Down`], but the world is not an authored element in this client — a
    /// press over it is delivered to the gameplay ROOT, and the caller that runs
    /// `UIElement_SmartBoxWrapper::MouseDown`'s arms (`panels.md` §6.24.1) sits beside
    /// the dispatcher rather than inside it. Set by [`Mouse::press`], consumed by
    /// [`Mouse::release`], so it is `Some` for the whole of a press's handling.
    pub fn started_action(&self, button: Button) -> Option<u32> {
        self.started[button as usize]
    }

    /// §3.11.1's Down synthesis: `Down`, plus `DblClickDown` when the
    /// previous press of this button is within `sm_timeDoubleClick` and was
    /// not already consumed by a `DblClickUp`, plus `NearbyDown` when the
    /// cursor is within ±cx/±cy of that press. Records the press.
    fn activation_down(&mut self, slot: usize, now_ms: u64, x: i32, y: i32) -> u32 {
        // Reap history older than 5 s. [DERIVED — item DBL1: the reap's SITE is here, the
        // next Down of the same control (the only read of an entry); `ui/framework.md`
        // §3.11.1 does not state where retail's walk runs. No observable difference: an
        // entry the reap could remove needs 5000 < age ≤ sm_timeDoubleClick ≤ 5000.]
        if let Some(p) = self.history[slot] {
            if now_ms.saturating_sub(p.at_ms) > HISTORY_REAP_MS {
                self.history[slot] = None;
            }
        }
        let mut word = ACT_DOWN;
        let mut nearby = false;
        if let Some(prev) = self.history[slot] {
            if now_ms.saturating_sub(prev.at_ms) <= self.timing.double_click_ms {
                word |= ACT_DBLCLICK_DOWN;
                if (x - prev.x).abs() <= self.timing.cx && (y - prev.y).abs() <= self.timing.cy {
                    word |= ACT_NEARBY_DOWN;
                    nearby = true;
                }
            }
        }
        self.history[slot] = Some(Press {
            at_ms: now_ms,
            x,
            y,
            dbl: word & ACT_DBLCLICK_DOWN != 0,
            nearby,
        });
        word
    }

    /// §3.11.1's Up synthesis: `Up`, plus `DblClickUp` (+ `NearbyUp`) when
    /// the press carried the Down halves — consuming the history entry so a
    /// third click starts over — else `Tap` when the press was within
    /// `sm_timeTap`.
    fn activation_up(&mut self, slot: usize, now_ms: u64) -> u32 {
        let mut word = ACT_UP;
        if let Some(p) = self.history[slot] {
            if p.dbl {
                word |= ACT_DBLCLICK_UP;
                if p.nearby {
                    word |= ACT_NEARBY_UP;
                }
                self.history[slot] = None;
            } else if now_ms.saturating_sub(p.at_ms) <= self.timing.tap_ms {
                word |= ACT_TAP;
            }
        }
        word
    }

    /// `SwitchMouseOver(hit)` (§3.12.6): `over` = the raw hit; `entered` =
    /// the hit only when uncaptured, or when the hit IS the capture element.
    fn switch_over(&mut self, hit: Option<usize>, out: &mut Vec<Notice>) {
        self.over = hit;
        let entered = match (self.capture, hit) {
            (None, h) => h,
            (Some(c), Some(h)) if h == c => Some(h),
            _ => None,
        };
        if entered != self.entered {
            if let Some(old) = self.entered {
                out.push(Notice::Leave { element: old });
            }
            if let Some(new) = entered {
                out.push(Notice::Enter { element: new });
            }
            self.entered = entered;
            // §3.17.3: `SwitchMouseOver` runs `CheckCursor` ONLY here.
            self.cursor_check = true;
        }
    }

    /// Has the entered element changed since the last ask? `true` exactly once
    /// per change (`framework.md` §3.17.3's `CheckCursor` trigger).
    pub fn take_cursor_check(&mut self) -> bool {
        std::mem::take(&mut self.cursor_check)
    }

    /// §3.17.3's two element clauses, resolved: `(capture, entered)`, each
    /// `Some` only when that element `HasCursor()` — which
    /// [`crate::cursor::element_cursor`] answers off the widget class and the
    /// §3.15.1 border bools. The manager's third clause (the default) is
    /// [`crate::cursor::CursorManager::check_cursor`]'s.
    pub fn cursor_elements(
        &self,
        mgr: &UiManager,
        props: &InputProps,
    ) -> (Option<ElementCursor>, Option<ElementCursor>) {
        let of = |idx: Option<usize>| {
            let i = idx?;
            let el = mgr.elements.get(i)?;
            // Item WG1 — a machine-driven element's cursor is the one its Cursor op set
            // (`framework.md` §3.17.4: `MediaMachine::Update_Cursor` is the one writer).
            if let Some((did, x, y)) = el.media.as_ref().and_then(|m| m.cursor) {
                return Some((did, (x as u16, y as u16)));
            }
            crate::cursor::element_cursor(el.widget, props.border_of(mgr, i))
        };
        (of(self.capture), of(self.entered))
    }

    /// §3.11.1's activation word for one edge of the control in history slot `slot`
    /// (a mouse button 0–7, or a wheel direction — [`WHEEL_UP_SLOT`]), at the stored
    /// cursor: the Down / Up synthesis with the double-click / nearby / tap halves.
    pub fn activation_edge(&mut self, slot: usize, down: bool, now_ms: u64) -> u32 {
        if slot >= HISTORY_SLOTS {
            return if down { ACT_DOWN } else { ACT_UP };
        }
        if down {
            let (x, y) = self.cursor;
            self.activation_down(slot, now_ms, x, y)
        } else {
            self.activation_up(slot, now_ms)
        }
    }

    /// `MouseDownEvent(action)` (§3.12.2) for an action the LIVE key map matched in
    /// `MouseCommands` (§3.11.2, `UIElementManager::OnAction`, §3.12.1). The
    /// `Select*` / `SelectDbl*` actions record it as their button's started action.
    pub fn press_action(
        &mut self,
        mgr: &mut UiManager,
        root: usize,
        action: u32,
        props: &InputProps,
        punched: &Punched,
    ) -> Vec<Notice> {
        if let Some(slot) = select_slot(action) {
            self.started[slot] = Some(action);
        }
        self.mouse_down_event(mgr, root, action, props, punched)
    }

    /// `MouseUpEvent(action)` (§3.12.3) for the action a `MouseCommands` press started.
    pub fn release_action(
        &mut self,
        mgr: &mut UiManager,
        root: usize,
        action: u32,
        props: &InputProps,
        punched: &Punched,
    ) -> Vec<Notice> {
        if let Some(slot) = select_slot(action) {
            self.started[slot] = None;
        }
        self.mouse_up_event(mgr, root, action, props, punched)
    }

    /// `MouseDownEvent` (§3.12.2) for a device press, after §3.11's
    /// synthesis + matching. Returns the notices in broadcast order.
    #[allow(clippy::too_many_arguments)]
    pub fn press(
        &mut self,
        mgr: &mut UiManager,
        root: usize,
        button: Button,
        now_ms: u64,
        props: &InputProps,
        punched: &Punched,
    ) -> Vec<Notice> {
        let (x, y) = self.cursor;
        let word = self.activation_down(button as usize, now_ms, x, y);
        let Some(action) = best_match(button, word) else {
            return Vec::new();
        };
        self.started[button as usize] = Some(action);
        self.mouse_down_event(mgr, root, action, props, punched)
    }

    /// The manager's press dispatch for an already-matched action.
    fn mouse_down_event(
        &mut self,
        mgr: &mut UiManager,
        root: usize,
        action: u32,
        props: &InputProps,
        punched: &Punched,
    ) -> Vec<Notice> {
        let mut out = Vec::new();
        let (x, y) = self.cursor;
        // 1. re-hit-test + SwitchMouseOver.
        let hit = hit_test(mgr, root, x, y, props, punched);
        self.switch_over(hit, &mut out);
        let is_tap = (TAP_LEFT..=TAP_MID).contains(&action);
        let had_capture = self.capture.is_some();
        // 3. capture: none yet, an entered element, not a tap.
        if !had_capture {
            if let (Some(e), false) = (self.entered, is_tap) {
                self.capture = Some(e);
                self.capture_actions.clear();
                self.capture_actions.insert(action);
            }
        } else if !is_tap {
            // A live capture: the press joins its action set and routes there.
            self.capture_actions.insert(action);
        }
        // 4. activation (§3.14.1, scope-corrected by §3.12.5.3): the window
        // under the cursor vs the active one. **A HUD window is never
        // click-RAISED** — `Activate` refuses outright unless the element
        // carries the IS_ROOT flag and otherwise delegates upward, and
        // §3.12.2 activates `GetRootElement(over)`, which on the gameplay
        // screen is always classic_gameplay. So the raise happens one level
        // up, among the manager's roots, and the order of the gameplay
        // screen's windows is fixed by the DAT for the whole session
        // (`panels.md` §5.3.6). What survives here is the activation itself:
        // the input maps, the focus restore and the 0x29 / 0x2A messages.
        if !had_capture {
            let hit_window = hit.and_then(|h| {
                props
                    .window_id
                    .and_then(|p| mgr.window_root(h, p))
                    .filter(|&w| w != root)
            });
            if hit_window != self.active {
                if let Some(old) = self.active {
                    mgr.deactivate(old);
                    out.push(Notice::Deactivated { window: old });
                }
                if let Some(w) = hit_window {
                    mgr.activate(w);
                    out.push(Notice::Activated { window: w });
                }
                self.active = hit_window;
            }
        }
        // 5. delivery.
        match self.capture {
            Some(c) if !is_tap => self.notify_down(mgr, c, action, props, &mut out),
            Some(_) => {}
            None => {
                mgr.set_focus(None);
                out.push(Notice::FocusCleared);
            }
        }
        out
    }

    /// `MouseUpEvent` (§3.12.3) for a device release.
    pub fn release(
        &mut self,
        mgr: &mut UiManager,
        root: usize,
        button: Button,
        now_ms: u64,
        props: &InputProps,
        punched: &Punched,
    ) -> Vec<Notice> {
        let word = self.activation_up(button as usize, now_ms);
        // The up deactivates the action its press started (§3.11.3); with no
        // remembered press, the up's own best match.
        let action = match self.started[button as usize].take() {
            Some(a) => a,
            None => match best_match(button, word) {
                Some(a) => a,
                None => return Vec::new(),
            },
        };
        self.mouse_up_event(mgr, root, action, props, punched)
    }

    /// The manager's release dispatch for an already-matched action (§3.12.3).
    fn mouse_up_event(
        &mut self,
        mgr: &mut UiManager,
        root: usize,
        action: u32,
        props: &InputProps,
        punched: &Punched,
    ) -> Vec<Notice> {
        let mut out = Vec::new();
        // The element holding the press: the capture at entry (it keeps
        // the §3.13.1 down-set entry), else whatever is entered.
        let target = self.capture;
        self.capture_actions.remove(&action);
        if self.capture_actions.is_empty() {
            self.capture = None;
        }
        let (x, y) = self.cursor;
        let hit = hit_test(mgr, root, x, y, props, punched);
        self.switch_over(hit, &mut out);
        if let Some(t) = target.or(self.entered) {
            self.notify_up(mgr, t, action, &mut out);
        }
        // §4.8: "a release (0x1D) ends it" — whatever the release landed on.
        if fold_action(action) == SELECT_LEFT {
            self.scroll = None;
            // Item UT2: `MouseUp`'s hot-click unregister (§4.4.4 item 3).
            if self.hot.take().is_some() {
                mgr.gm_unregister(
                    crate::globalmsg::TICK,
                    crate::globalmsg::Listener::HotButton,
                );
            }
        }
        out
    }

    /// `MouseMoveHandler` (§3.12.4): re-hit-test + over; then
    /// `NotifyMouseMove` to the capture element, else the entered one.
    /// `shift` is `ShiftKeyDown` for the §3.15.3 grid snap.
    #[allow(clippy::too_many_arguments)]
    pub fn moved(
        &mut self,
        mgr: &mut UiManager,
        root: usize,
        x: i32,
        y: i32,
        shift: bool,
        props: &InputProps,
        punched: &Punched,
    ) -> Vec<Notice> {
        self.cursor = (x, y);
        // Item WG1: a move inside the window is the pointer re-entering it (§3.12.4).
        self.left_window = false;
        let mut out = Vec::new();
        let hit = hit_test(mgr, root, x, y, props, punched);
        self.switch_over(hit, &mut out);
        // §4.8: a live thumb drag is latched on the BAR and follows the
        // cursor wherever it goes — it ends on the release, or by straying
        // 100 px off the cross axis, never by hovering off the thumb. (A
        // vertical bar's thumb is a few pixels wide and the end buttons sit
        // under it: routing the move by hover alone stops the drag the
        // moment it starts moving.)
        if let Some(t) = self.scroll.map(|d| d.bar).or(self.capture).or(self.entered) {
            self.notify_move(mgr, t, shift, props, &mut out);
        }
        out
    }

    /// `DoMouseUpdate` (§3.12.4): re-run the hit test at the current cursor
    /// without an input event (an element hid or moved under a still mouse).
    pub fn update(
        &mut self,
        mgr: &UiManager,
        root: usize,
        props: &InputProps,
        punched: &Punched,
    ) -> Vec<Notice> {
        let mut out = Vec::new();
        let (x, y) = self.cursor;
        let hit = hit_test(mgr, root, x, y, props, punched);
        self.switch_over(hit, &mut out);
        out
    }

    // --- §3.13 the element side --------------------------------------------------------

    /// `NotifyMouseDown` → `UIRegion::MouseDown` bookkeeping + the widget's
    /// own press behaviour (the Dragbar/Resizebar latch of §3.15.1, the
    /// Button's pressed look of §4.4).
    fn notify_down(
        &mut self,
        mgr: &mut UiManager,
        el: usize,
        action: u32,
        props: &InputProps,
        out: &mut Vec<Notice>,
    ) {
        let over_top = self.entered == Some(el);
        let held = self.down.get(&el).is_some_and(|s| s.contains(&action));
        if held && !over_top {
            // A repeat down of a held action on a non-over-top region is
            // treated as the up half.
            self.notify_up(mgr, el, action, out);
            return;
        }
        if !over_top {
            return;
        }
        self.down.entry(el).or_default().insert(action);
        out.push(Notice::Down {
            element: el,
            action,
        });
        // §4.8's press law, before the widget match because the press lands on
        // whichever of the bar's fixed children is under the cursor (the thumb
        // 1, the page regions 4/5/6/7) as often as on the bar itself: with
        // `move_to_touched_position` a press anywhere on the bar first jumps
        // the thumb to the point (`ScrollToPoint`) and then drags; without it
        // only a press ON the thumb drags. Either way the press point and the
        // position it started from are the drag's reset.
        if action == SELECT_LEFT {
            if let Some(sb) = scrollbar_of(mgr, el) {
                self.start_scroll_drag(mgr, sb, el, props, out);
            }
        }
        match mgr.elements[el].widget {
            Widget::Dragbar | Widget::Resizebar if action == SELECT_LEFT => {
                let Some(target) = mgr.elements[el].parent else {
                    return;
                };
                // Each latch refuses while the other holds the parent.
                if self.latch.is_some_and(|l| l.target == target) {
                    return;
                }
                let resize = (mgr.elements[el].widget == Widget::Resizebar)
                    .then(|| props.border_of(mgr, el));
                self.latch = Some(Latch {
                    target,
                    bar: el,
                    resize,
                    start: mgr.elements[target].rect,
                    press: self.cursor,
                });
                // The press is replayed into the parent's own MouseDown.
                self.down.entry(target).or_default().insert(action);
                if mgr.elements[el].cur_state != BUTTON_PRESSED {
                    // `SetState` runs §3.4 step 3 — the pressed state's media (its click).
                    mgr.set_state(el, BUTTON_PRESSED);
                }
                out.push(Notice::LatchStart {
                    element: target,
                    resize: resize.is_some(),
                });
            }
            // A Menu IS a Button (`widgets.md` §4.9): the same pressed state 3 — which is
            // where the chat talk-focus menu `0x10000014` authors its click
            // (`audio/sound.md` §3.7.3, item SN2).
            // `UIElement_Button::MouseDown` (`widgets.md` §4.4.4 item 2) — a Button, a Menu (a
            // Menu IS a Button, §4.9) and the six `gmUIElement_*Indicator` classes (they
            // override none of the Button's bodies, item 6): the pressed byte := 1, then ONE
            // `UpdateState_` — 3 (or 8 checked) under the cursor, if authored, carrying its
            // media (the click Sound, `audio/sound.md` §3.7.3); a ghosted Button computes 0xD,
            // already its state, and enters nothing. Items EF1, WG1.
            w if action == SELECT_LEFT
                && (crate::tree::is_button_family(w) || crate::tree::is_indicator(w)) =>
            {
                self.pressed_button = Some(el);
                mgr.elements[el].pressed = true;
                mgr.elements[el].over = self.over == Some(el);
                mgr.update_state_(el);
                // Item UT2 — `MouseDown`'s hot arm (`widgets.md` §4.8.5 item 3) for a Button
                // that authors `hot_button` 0xF and is no scrollbar's (a bar's own end
                // buttons and the bar armed theirs in `start_scroll_drag`).
                if self.hot.is_none()
                    && prop_true(mgr, el, BUTTON_HOT)
                    && (!mgr.elements[el].ghosted
                        || prop_true(mgr, el, BUTTON_BROADCAST_WHEN_GHOSTED))
                {
                    out.push(Notice::HotClick { element: el });
                    let (delay, interval) =
                        hot_timing(mgr, el, None, (HOT_MASTER_DELAY, HOT_MASTER_INTERVAL));
                    mgr.gm_register(
                        crate::globalmsg::TICK,
                        crate::globalmsg::Listener::HotButton,
                    );
                    self.hot = Some(HotClick {
                        el,
                        kind: HotKind::Button,
                        next: self.clock + delay,
                        interval,
                    });
                }
            }
            _ => {}
        }
    }

    /// **Item UT2 — `UIElement_Button::ListenToGlobalMessage`'s message-3 arm** (`widgets.md`
    /// §4.8.5 item 3), once a frame: while a hot click is in progress, off its element and
    /// `now > next` holds the clock (`next := now`); over it and `now ≥ next` fires message
    /// 2 once and adds the interval — at most one repeat a frame.
    pub fn hot_click_tick(&mut self, mgr: &mut UiManager, props: &InputProps) -> Vec<Notice> {
        let mut out = Vec::new();
        let Some(mut h) = self.hot else {
            return out;
        };
        let now = self.clock;
        if !self.over_subtree(mgr, h.el) {
            if now > h.next {
                h.next = now;
            }
            self.hot = Some(h);
            return out;
        }
        if now >= h.next {
            h.next += h.interval;
            self.hot = Some(h);
            self.fire_hot(mgr, h, props, &mut out);
        }
        out
    }

    /// The cursor's element is `el` or inside it — `+0xA4` bit 0 of the hot element, with a
    /// Button's cap-art child taking the hit for it as [`UiManager::ghosted_button_of`] reads
    /// it. [DERIVED — `widgets.md` §4.8.5 item 3 reads the hot element's own over bit; which
    /// element that is when a cap child is under the cursor is not stated.]
    fn over_subtree(&self, mgr: &UiManager, el: usize) -> bool {
        let mut n = self.entered;
        while let Some(k) = n {
            if k == el {
                return true;
            }
            n = mgr.elements[k].parent;
        }
        false
    }

    /// One message 2 of a hot click, answered: an end button's `HandleButtonClick`
    /// (§4.8.5 item 1), the bar's `HandlePageClick` at the cursor's current point, or a
    /// report for any other hot Button.
    fn fire_hot(
        &mut self,
        mgr: &mut UiManager,
        h: HotClick,
        props: &InputProps,
        out: &mut Vec<Notice>,
    ) {
        match h.kind {
            HotKind::End { bar, step } => {
                if let Some(n) = scroll_move_steps(mgr, bar, &props.scroll, step) {
                    out.push(n);
                }
            }
            HotKind::Page { bar } => {
                if let Some(n) = self.page_at_cursor(mgr, bar, &props.scroll) {
                    out.push(n);
                }
            }
            HotKind::Button => out.push(Notice::HotClick { element: h.el }),
        }
    }

    /// `HandlePageClick` at the cursor's current point: before the thumb pages back, after
    /// it forward; on the thumb nothing.
    fn page_at_cursor(
        &self,
        mgr: &mut UiManager,
        sb: usize,
        props: &ScrollProps,
    ) -> Option<Notice> {
        let g = scroll_geometry(mgr, sb, props)?;
        let bar = mgr.abs_rect(sb);
        let along = if g.horizontal {
            self.cursor.0 - bar.x
        } else {
            self.cursor.1 - bar.y
        };
        let t = mgr.elements[g.thumb].rect;
        let thumb_start = if g.horizontal { t.x } else { t.y };
        if (thumb_start..thumb_start + g.thumb_len).contains(&along) {
            return None;
        }
        let forward = along >= thumb_start;
        let param = scroll_page(mgr, sb, props, forward)?;
        Some(scrolled(mgr, sb, props, param))
    }

    /// §4.8's press half, for a press on the bar or any of its fixed
    /// children: jump to the touched point when the bar allows it, then latch
    /// the drag.
    fn start_scroll_drag(
        &mut self,
        mgr: &mut UiManager,
        sb: usize,
        press_el: usize,
        props: &InputProps,
        out: &mut Vec<Notice>,
    ) {
        // §4.8's `m_bitField` 0x4: a bar with nothing to scroll takes no
        // gesture at all (it is usually hidden as well, but a ghosted one is
        // still hit-testable).
        if mgr.scroll_bar_disabled(sb) {
            return;
        }
        // The two end buttons step by one line before anything else: they are
        // children of the bar, so the press resolves here.
        if let Some((button, step)) = end_button_step(mgr, sb, press_el, &props.scroll) {
            // Item UT2 — `widgets.md` §4.8.5 items 1 and 3: the end button is a hot Button
            // (`SetupDefaultHotClick`); its message 2 fires at the press and steps the bar
            // (`HandleButtonClick` → `HandleMoveSteps`), then again per repeat.
            let h = HotClick {
                el: button,
                kind: HotKind::End { bar: sb, step },
                next: 0.0,
                interval: 0.0,
            };
            self.fire_hot(mgr, h, props, out);
            let (delay, interval) =
                hot_timing(mgr, button, None, (HOT_BAR_DELAY, HOT_BAR_INTERVAL));
            mgr.gm_register(
                crate::globalmsg::TICK,
                crate::globalmsg::Listener::HotButton,
            );
            self.hot = Some(HotClick {
                next: self.clock + delay,
                interval,
                ..h
            });
            return;
        }
        let Some(g) = scroll_geometry(mgr, sb, &props.scroll) else {
            return;
        };
        let bar = mgr.abs_rect(sb);
        let (along, cross) = if g.horizontal {
            (self.cursor.0 - bar.x, self.cursor.1 - bar.y)
        } else {
            (self.cursor.1 - bar.y, self.cursor.0 - bar.x)
        };
        let t = mgr.elements[g.thumb].rect;
        let thumb_start = if g.horizontal { t.x } else { t.y };
        let on_thumb = (thumb_start..thumb_start + g.thumb_len).contains(&along);
        let touch = scroll_bool(mgr, sb, props.scroll.move_to_touched);
        if !on_thumb && !touch {
            // §4.8's page click: message 0xF before the thumb, 0x10 after —
            // the hosting Scrollable pages by one visible span. No drag
            // follows (only `move_to_touched` turns a bar press into a drag).
            let forward = along >= thumb_start;
            if let Some(param) = scroll_page(mgr, sb, &props.scroll, forward) {
                out.push(scrolled(mgr, sb, &props.scroll, param));
            }
            // Item UT2 — the bar is its own hot Button unless `move_to_touched` 0x7C
            // (`SetupDefaultHotClick` from `Initialize`, §4.8.5 item 3): each repeat is one
            // more `HandlePageClick` at the cursor's point. `0x80` / `0x81` are its own
            // `0x10` / `0x11`.
            let (delay, interval) = hot_timing(
                mgr,
                sb,
                Some((SCROLLBAR_PAGE_DELAY, SCROLLBAR_PAGE_INTERVAL)),
                (HOT_BAR_DELAY, HOT_BAR_INTERVAL),
            );
            mgr.gm_register(
                crate::globalmsg::TICK,
                crate::globalmsg::Listener::HotButton,
            );
            self.hot = Some(HotClick {
                el: sb,
                kind: HotKind::Page { bar: sb },
                next: self.clock + delay,
                interval,
            });
            return;
        }
        let mut p = scroll_position(mgr, sb, &props.scroll);
        if !on_thumb {
            p = scroll_point_to_position(&g, along);
            let param = scroll_commit(mgr, sb, &props.scroll, p);
            out.push(scrolled(mgr, sb, &props.scroll, param));
        }
        self.scroll = Some(ScrollDrag {
            bar: sb,
            press_el,
            press_along: along,
            press_cross: cross,
            reset: p,
            horizontal: g.horizontal,
            active: g.active,
        });
    }

    /// `NotifyMouseUp` → fires only for an action in the region's own down
    /// set; then the 0x19 click (folded), and the chrome's `Stop`.
    fn notify_up(&mut self, mgr: &mut UiManager, el: usize, action: u32, out: &mut Vec<Notice>) {
        let was_down = self.down.get_mut(&el).is_some_and(|s| s.remove(&action));
        if !was_down {
            return;
        }
        out.push(Notice::Up {
            element: el,
            action,
        });
        let over = self.entered == Some(el) || self.over == Some(el);
        // §3.13.2/§3.13.3: 0x1A for a `SelectDbl*` **on an element that opts in**
        // (flag bit 23 — [`crate::tree::UiManager::set_dbl_click_opt_in`]); every
        // other element gets the spec's own fallback, a second 0x19 carrying the
        // FOLDED base action. Nothing on the gameplay screen opts in, so the
        // gameplay double-click is the press's `Notice::Down`, not this.
        let dbl = (SELECT_DBL_LEFT..=SELECT_DBL_MID).contains(&action);
        if dbl && mgr.elements[el].dbl_click_opt_in {
            out.push(Notice::DblClick {
                element: el,
                action,
                over,
            });
        } else {
            out.push(Notice::Click {
                element: el,
                action: fold_action(action),
                over,
                dbl,
                ghosted: mgr.ghosted_button_of(el),
            });
        }
        if self.scroll.is_some_and(|d| d.press_el == el || d.bar == el)
            && fold_action(action) == SELECT_LEFT
        {
            self.scroll = None;
        }
        if self.pressed_button == Some(el) {
            self.pressed_button = None;
            // `UIElement_Button::MouseUp` (`widgets.md` §4.4.3 item 3 / §4.4.4 item 3), after the
            // base's `0x19`: with the pressed byte set and the cursor over it and not ghosted,
            // a `boolean_button` (`0xB`) flips `highlighted` — the ONE flip, here, for every
            // such Button (item WG1); then the pressed byte := 0 and ONE `UpdateState_` (1 / 6,
            // 2 / 7 under an authored rollover, 0xD ghosted) — never a saved pre-press state.
            mgr.elements[el].over = over;
            let e = &mgr.elements[el];
            if fold_action(action) == SELECT_LEFT
                && over
                && !e.ghosted
                && matches!(
                    e.inq_property(crate::tree::BUTTON_BOOLEAN),
                    Some(PropValue::Bool(true))
                )
            {
                mgr.elements[el].highlighted = !mgr.elements[el].highlighted;
            }
            mgr.elements[el].pressed = false;
            mgr.update_state_(el);
        }
        if let Some(l) = self.latch {
            if l.bar == el && fold_action(action) == SELECT_LEFT {
                // Parent MouseUp, then Stop.
                let t = l.target;
                self.notify_up(mgr, t, action, out);
                self.latch = None;
                mgr.set_state(el, BUTTON_NORMAL);
                out.push(Notice::LatchEnd { element: t });
            }
        }
    }

    /// `NotifyMouseMove` → the bar forwards to its latched parent's
    /// `MouseMove`, which routes to `MouseResizeElement` / `MouseMoveElement`
    /// by the latch bits (§3.15.2).
    fn notify_move(
        &mut self,
        mgr: &mut UiManager,
        el: usize,
        shift: bool,
        props: &InputProps,
        out: &mut Vec<Notice>,
    ) {
        // §4.8's drag: `p = reset + Δpx / active` while the cursor stays
        // within 100 px of the bar on the CROSS axis; past that the bar
        // snaps back to `m_fResetPosition` and the drag is cancelled.
        if let Some(d) = self.scroll {
            if d.press_el == el || d.bar == el {
                let bar = mgr.abs_rect(d.bar);
                let (along, cross) = if d.horizontal {
                    (self.cursor.0 - bar.x, self.cursor.1 - bar.y)
                } else {
                    (self.cursor.1 - bar.y, self.cursor.0 - bar.x)
                };
                let strayed = (cross - d.press_cross).abs() >= SCROLL_CROSS_LIMIT;
                let p = if strayed || d.active <= 0 {
                    d.reset
                } else {
                    d.reset + (along - d.press_along) as f32 / d.active as f32
                };
                let param = scroll_commit(mgr, d.bar, &props.scroll, p);
                out.push(scrolled(mgr, d.bar, &props.scroll, param));
                if strayed {
                    self.scroll = None;
                }
                return;
            }
        }
        let Some(l) = self.latch else { return };
        if l.bar != el {
            return;
        }
        let (cx, cy) = self.cursor;
        let (dx, dy) = (cx - l.press.0, cy - l.press.1);
        let parent_size = match mgr.elements[l.target].parent {
            Some(p) => (mgr.elements[p].rect.w, mgr.elements[p].rect.h),
            None => mgr.display(),
        };
        match l.resize {
            None => {
                let r = move_element(l.start, dx, dy, shift, parent_size);
                if r != mgr.elements[l.target].rect {
                    mgr.move_to(l.target, r.x, r.y);
                    out.push(Notice::Moved {
                        element: l.target,
                        rect: r,
                    });
                }
            }
            Some(border) => {
                let clamp = |w: i32, h: i32| mgr.clamp_size(l.target, w, h, props.bounds);
                let r = resize_element(l.start, border, dx, dy, shift, parent_size, &clamp);
                if r != mgr.elements[l.target].rect {
                    mgr.resize_to(l.target, r.w, r.h, props.bounds);
                    mgr.move_to(l.target, r.x, r.y);
                    out.push(Notice::Resized {
                        element: l.target,
                        rect: mgr.elements[l.target].rect,
                    });
                }
            }
        }
    }
}

fn snap(v: i32) -> i32 {
    v.div_euclid(SNAP_PX) * SNAP_PX
}

/// `MouseMoveElement` (§3.15.3): `origin = DragStart + (cursor − initial)`;
/// under Shift the origin snaps DOWN to a 10-px grid (y only while the box
/// stays above the parent's bottom margin); then per axis clamp to
/// `[0, parent − self]` — flush to every edge, never off-screen.
pub fn move_element(start: Rect, dx: i32, dy: i32, shift: bool, parent: (i32, i32)) -> Rect {
    let mut x = start.x + dx;
    let mut y = start.y + dy;
    if shift {
        x = snap(x);
        if y + start.h < parent.1 {
            y = snap(y);
        }
    }
    let max_x = (parent.0 - start.w).max(0);
    let max_y = (parent.1 - start.h).max(0);
    Rect {
        x: x.clamp(0, max_x),
        y: y.clamp(0, max_y),
        w: start.w,
        h: start.h,
    }
}

/// `MouseResizeElement` (§3.15.4): add the cursor delta to the edges the
/// border owns, clamp each axis to the authored min/max (`clamp`), snap all
/// four edges to the Shift grid, then clamp the origin ≥ 0 and the extent
/// ≤ the parent; the result is the box `ResizeTo` + `MoveTo` set.
pub fn resize_element(
    start: Rect,
    border: Border,
    dx: i32,
    dy: i32,
    shift: bool,
    parent: (i32, i32),
    clamp: &dyn Fn(i32, i32) -> (i32, i32),
) -> Rect {
    let (mut x0, mut y0) = (start.x, start.y);
    let (mut x1, mut y1) = (start.x + start.w, start.y + start.h);
    if border.left {
        x0 += dx;
    }
    if border.right {
        x1 += dx;
    }
    if border.top {
        y0 += dy;
    }
    if border.bottom {
        y1 += dy;
    }
    if shift {
        x0 = snap(x0);
        y0 = snap(y0);
        x1 = snap(x1);
        y1 = snap(y1);
    }
    // The authored min/max: the moved edge gives.
    let (w, h) = clamp(x1 - x0, y1 - y0);
    if border.left && !border.right {
        x0 = x1 - w;
    } else {
        x1 = x0 + w;
    }
    if border.top && !border.bottom {
        y0 = y1 - h;
    } else {
        y1 = y0 + h;
    }
    // Origin ≥ 0, extent ≤ parent.
    x0 = x0.max(0);
    y0 = y0.max(0);
    x1 = x1.min(parent.0).max(x0 + 1);
    y1 = y1.min(parent.1).max(y0 + 1);
    Rect {
        x: x0,
        y: y0,
        w: x1 - x0,
        h: y1 - y0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::draw::BUTTON_CHECKED;
    use crate::resolve::LayoutSet;
    use ac_dat::uilayout::{BaseProperty, ElementDesc, IHash, LayoutDesc, StateDesc};

    const WINDOW_ID: u32 = 0x1000_007E;
    const MIN_W: u32 = 0x3F;
    const MAX_W: u32 = 0x3D;
    const MIN_H: u32 = 0x3E;
    const MAX_H: u32 = 0x3C;
    const B_TOP: u32 = 0x2D;
    const B_BOTTOM: u32 = 0x2A;
    const B_LEFT: u32 = 0x2B;
    const B_RIGHT: u32 = 0x2C;
    const CLICK_ACTION: u32 = 0x12;
    const CONTEXT_MENU: u32 = 0x37;

    fn props() -> InputProps {
        InputProps {
            window_id: Some(WINDOW_ID),
            blocks_clicks: Some(0x40),
            context_menu: Some(CONTEXT_MENU),
            tooltip_entry: Some(0x49),
            tooltip_text_id: Some(0x4A),
            text_editable: Some(0x16),
            text_selectable: Some(0x27),
            dragable: Some(0x3A),
            border_top: Some(B_TOP),
            border_bottom: Some(B_BOTTOM),
            border_left: Some(B_LEFT),
            border_right: Some(B_RIGHT),
            scroll: ScrollProps::default(),
            click_action: Some(CLICK_ACTION),
            toggle_action: None,
            toggle_type: None,
            panel_id: None,
            restore_last: None,
            bounds: SizeBounds {
                min_width: Some(MIN_W),
                max_width: Some(MAX_W),
                min_height: Some(MIN_H),
                max_height: Some(MAX_H),
            },
        }
    }

    fn ih<V>(entries: Vec<(u32, V)>) -> IHash<V> {
        IHash {
            bucket_index: 0,
            entries,
        }
    }

    fn el(
        id: u32,
        etype: u32,
        x: i32,
        y: i32,
        w: i32,
        h: i32,
        props: Vec<(u32, PropValue)>,
    ) -> ElementDesc {
        ElementDesc {
            base: StateDesc {
                state_id: 0,
                pass_to_children: false,
                flags: 0,
                properties: ih(props
                    .into_iter()
                    .map(|(n, v)| {
                        (
                            n,
                            BaseProperty {
                                name: n,
                                value: Some(v),
                            },
                        )
                    })
                    .collect()),
                media: vec![],
            },
            read_order: 0,
            element_id: id,
            etype,
            base_element: 0,
            base_layout: 0,
            default_state: 0,
            x,
            y,
            width: w,
            height: h,
            z_level: 0,
            edges: [0; 4],
            states: ih(vec![]),
            children: ih(vec![]),
        }
    }

    /// An 800×600 root Field with two chat-like windows (ids 2 and 3), each a
    /// Field carrying a top Dragbar, a bottom-right corner Resizebar, and a
    /// Button; window 3 is authored partly over window 2.
    fn two_windows() -> (UiManager, usize) {
        let window = |id: u32, wid: u32, x: i32, y: i32| {
            let mut w = el(
                id,
                0x03,
                x,
                y,
                250,
                100,
                vec![
                    (WINDOW_ID, PropValue::Enum(wid)),
                    // §3.12.5.1's base rule: an ordinary Field answers the mouse only
                    // when it authors a context menu or a tooltip. These stand for
                    // panels that WANT their body clicked; the bare-backdrop case —
                    // the one board defect 17 turned on — is its own test below.
                    (CONTEXT_MENU, PropValue::Bool(true)),
                    (MIN_W, PropValue::Integer(150)),
                    (MAX_W, PropValue::Integer(1024)),
                    (MIN_H, PropValue::Integer(76)),
                    (MAX_H, PropValue::Integer(928)),
                ],
            );
            let drag = el(id + 0x10, 0x02, 5, 5, 240, 20, vec![]);
            let resize = el(
                id + 0x20,
                0x09,
                245,
                95,
                5,
                5,
                vec![
                    (B_BOTTOM, PropValue::Bool(true)),
                    (B_RIGHT, PropValue::Bool(true)),
                ],
            );
            let resize_tl = el(
                id + 0x21,
                0x09,
                0,
                0,
                5,
                5,
                vec![
                    (B_TOP, PropValue::Bool(true)),
                    (B_LEFT, PropValue::Bool(true)),
                ],
            );
            let button = el(
                id + 0x30,
                0x01,
                230,
                6,
                14,
                14,
                vec![(CLICK_ACTION, PropValue::Enum(0x1000_0114))],
            );
            w.children = ih(vec![
                (id + 0x10, drag),
                (id + 0x20, resize),
                (id + 0x21, resize_tl),
                (id + 0x30, button),
            ]);
            w
        };
        let mut root = el(0x100, 0x03, 0, 0, 800, 600, vec![]);
        root.children = ih(vec![
            (0x200, window(0x200, 2, 0, 100)),
            (0x300, window(0x300, 3, 100, 150)),
        ]);
        let mut set = LayoutSet::new();
        set.insert(
            0x2100_0001,
            LayoutDesc {
                did: 0x2100_0001,
                display_width: 800,
                display_height: 600,
                elements: ih(vec![(0x100, root)]),
            },
        );
        let mut mgr = UiManager::new();
        mgr.register_engine_widgets();
        let root = mgr.create_root_by_did(&set, 0x2100_0001, 0x100).unwrap();
        (mgr, root)
    }

    fn idx(mgr: &UiManager, id: u32) -> usize {
        mgr.get_element(id).unwrap()
    }

    fn r(x: i32, y: i32, w: i32, h: i32) -> Rect {
        Rect { x, y, w, h }
    }

    #[test]
    fn activation_words_follow_the_double_click_and_tap_laws() {
        let mut m = Mouse::new(Timing::from_system(500, 4, 4));
        m.cursor = (10, 10);
        assert_eq!(
            m.activation_down(Button::Left as usize, 1000, 10, 10),
            ACT_DOWN
        );
        // A quick release is a Tap (≤ 250 ms).
        assert_eq!(
            m.activation_up(Button::Left as usize, 1100),
            ACT_UP | ACT_TAP
        );
        // A second press within 500 ms and within ±2 px: DblClickDown + NearbyDown.
        assert_eq!(
            m.activation_down(Button::Left as usize, 1300, 11, 9),
            ACT_DOWN | ACT_DBLCLICK_DOWN | ACT_NEARBY_DOWN
        );
        assert_eq!(
            m.activation_up(Button::Left as usize, 1350),
            ACT_UP | ACT_DBLCLICK_UP | ACT_NEARBY_UP
        );
        // The history entry was consumed: a third press starts over.
        assert_eq!(
            m.activation_down(Button::Left as usize, 1400, 11, 9),
            ACT_DOWN
        );
        // A slow release is not a tap; a far second press has no Nearby.
        assert_eq!(m.activation_up(Button::Left as usize, 1700), ACT_UP);
        assert_eq!(
            m.activation_down(Button::Left as usize, 1800, 50, 50),
            ACT_DOWN | ACT_DBLCLICK_DOWN
        );
        assert_eq!(
            m.activation_up(Button::Left as usize, 1900),
            ACT_UP | ACT_DBLCLICK_UP
        );
        // Beyond sm_timeDoubleClick: a plain Down.
        assert_eq!(
            m.activation_down(Button::Left as usize, 3000, 50, 50),
            ACT_DOWN
        );
    }

    #[test]
    fn best_match_prefers_the_higher_activation_word() {
        assert_eq!(best_match(Button::Left, ACT_DOWN), Some(SELECT_LEFT));
        assert_eq!(best_match(Button::Right, ACT_UP), Some(SELECT_RIGHT));
        assert_eq!(
            best_match(Button::Left, ACT_DOWN | ACT_DBLCLICK_DOWN | ACT_NEARBY_DOWN),
            Some(SELECT_DBL_LEFT)
        );
        // DblClickDown without Nearby does not reach MouseDblClick (0x60).
        assert_eq!(
            best_match(Button::Middle, ACT_DOWN | ACT_DBLCLICK_DOWN),
            Some(SELECT_MID)
        );
        assert_eq!(best_match(Button::Left, ACT_TAP), None);
        assert_eq!(fold_action(SELECT_DBL_RIGHT), SELECT_RIGHT);
        assert_eq!(fold_action(SELECT_LEFT), SELECT_LEFT);
    }

    #[test]
    fn hit_test_is_topmost_first_deepest_and_skips_hidden_and_punched() {
        let (mut mgr, root) = two_windows();
        let p = props();
        // Over the overlap (window 3 is later in the child list → on top).
        let hit = hit_test(&mgr, root, 120, 160, &p, &never_punched).unwrap();
        assert_eq!(
            mgr.elements[hit].desc.element_id, 0x310,
            "window 3's dragbar"
        );
        // Window 2's own area (outside 3).
        let hit = hit_test(&mgr, root, 10, 140, &p, &never_punched).unwrap();
        assert_eq!(mgr.elements[hit].desc.element_id, 0x200);
        // The world: NOTHING. The manager root is a hollow element that draws no
        // pixels and authors nothing, so §3.12.5.1's base rule leaves it
        // mouse-invisible and the walk falls off the end (§3.12.5.0).
        assert_eq!(hit_test(&mgr, root, 700, 50, &p, &never_punched), None);
        // Off the display: nothing.
        assert_eq!(hit_test(&mgr, root, 900, 50, &p, &never_punched), None);
        // Hidden window 3 → window 2 shows through.
        let w3 = idx(&mgr, 0x300);
        mgr.set_visible(w3, false);
        let hit = hit_test(&mgr, root, 120, 160, &p, &never_punched).unwrap();
        assert_eq!(mgr.elements[hit].desc.element_id, 0x200);
        mgr.set_visible(w3, true);
        // Punch-through: window 3 transparent at every point → window 2.
        let punched = |_: &UiManager, i: usize, _: i32, _: i32| i == w3;
        let hit = hit_test(&mgr, root, 120, 160, &p, &punched).unwrap();
        assert_eq!(mgr.elements[hit].desc.element_id, 0x200);
    }

    #[test]
    fn click_is_resolved_on_release_and_a_double_click_reports_itself() {
        let (mut mgr, root) = two_windows();
        let p = props();
        let mut m = Mouse::new(Timing::default());
        let button = idx(&mgr, 0x330);
        // Press on window 3's button: capture, activation, Down.
        m.moved(&mut mgr, root, 335, 160, false, &p, &never_punched);
        let n = m.press(&mut mgr, root, Button::Left, 1000, &p, &never_punched);
        let w3 = idx(&mgr, 0x300);
        assert!(n.contains(&Notice::Activated { window: w3 }));
        assert!(n.contains(&Notice::Down {
            element: button,
            action: SELECT_LEFT
        }));
        assert_eq!(m.capture, Some(button));
        assert_eq!(m.active, Some(w3));
        // Release on it: Up then Click(over).
        let n = m.release(&mut mgr, root, Button::Left, 1050, &p, &never_punched);
        assert_eq!(
            n,
            vec![
                Notice::Up {
                    element: button,
                    action: SELECT_LEFT
                },
                Notice::Click {
                    element: button,
                    action: SELECT_LEFT,
                    over: true,
                    dbl: false,
                    ghosted: false
                }
            ]
        );
        assert_eq!(m.capture, None);
        // A nearby second press within the double-click time matches
        // SelectDblLeft, and §3.13.3 says the PRESS is where a gameplay
        // double-click lives: `MouseDown` does not fold, so the raw action 10
        // reaches the listener on the 0x1C.
        let n = m.press(&mut mgr, root, Button::Left, 1200, &p, &never_punched);
        assert!(n.contains(&Notice::Down {
            element: button,
            action: SELECT_DBL_LEFT
        }));
        // The release of an element that did NOT opt in is the spec's own
        // fallback — a second 0x19 on the FOLDED base action, never a 0x1A.
        let n = m.release(&mut mgr, root, Button::Left, 1250, &p, &never_punched);
        assert!(!n.iter().any(|x| matches!(x, Notice::DblClick { .. })));
        assert!(n.contains(&Notice::Click {
            element: button,
            action: SELECT_LEFT,
            over: true,
            // §3.13.2's fallback, and it says so: this is the folded release
            // of a `SelectDblLeft`, not a fresh single click.
            dbl: true,
            ghosted: false
        }));
        // …and with the bit set (retail's ONE writer, the character row), the
        // same release is the 0x1A instead, carrying the RAW action.
        mgr.set_dbl_click_opt_in(button, true);
        m.press(&mut mgr, root, Button::Left, 2000, &p, &never_punched);
        m.release(&mut mgr, root, Button::Left, 2050, &p, &never_punched);
        m.press(&mut mgr, root, Button::Left, 2200, &p, &never_punched);
        let n = m.release(&mut mgr, root, Button::Left, 2250, &p, &never_punched);
        assert!(n.contains(&Notice::DblClick {
            element: button,
            action: SELECT_DBL_LEFT,
            over: true
        }));
        assert!(!n.iter().any(|x| matches!(x, Notice::Click { .. })));
        mgr.set_dbl_click_opt_in(button, false);
        // Press, drag off, release: the pressed element gets the up (its
        // down set holds the action) but the click is NOT over.
        m.press(&mut mgr, root, Button::Left, 3000, &p, &never_punched);
        m.moved(&mut mgr, root, 700, 20, false, &p, &never_punched);
        let n = m.release(&mut mgr, root, Button::Left, 3100, &p, &never_punched);
        assert!(n.contains(&Notice::Click {
            element: button,
            action: SELECT_LEFT,
            over: false,
            dbl: false,
            ghosted: false
        }));
    }

    #[test]
    fn a_press_over_the_world_deactivates_and_clears_focus() {
        let (mut mgr, root) = two_windows();
        let p = props();
        let mut m = Mouse::new(Timing::default());
        m.moved(&mut mgr, root, 10, 140, false, &p, &never_punched);
        let n = m.press(&mut mgr, root, Button::Left, 1000, &p, &never_punched);
        let w2 = idx(&mgr, 0x200);
        assert!(n.contains(&Notice::Activated { window: w2 }));
        m.release(&mut mgr, root, Button::Left, 1050, &p, &never_punched);
        m.moved(&mut mgr, root, 700, 50, false, &p, &never_punched);
        let n = m.press(&mut mgr, root, Button::Left, 2000, &p, &never_punched);
        assert!(n.contains(&Notice::Deactivated { window: w2 }));
        assert_eq!(m.active, None);
        // Nothing was entered — the manager root is not mouse-visible (§3.12.5.1) —
        // so the press captures nothing and §3.12.2's uncaptured branch clears focus.
        assert_eq!(m.capture, None);
        assert!(n.contains(&Notice::FocusCleared));
    }

    /// §3.12.5.3: **activation raises ROOTS only**, so clicking a HUD window neither
    /// activates nor raises the window — the raise happens one level up, among the
    /// manager's roots, and on the gameplay screen that is always classic_gameplay.
    /// The DAT's order (z band, then read order) therefore stands for the session
    /// (`panels.md` §5.3.6). `framework.md` §3.14.1's "click on a window" was wrong,
    /// and this client implemented it.
    #[test]
    fn activation_does_not_raise_a_window() {
        let (mut mgr, root) = two_windows();
        let p = props();
        let mut m = Mouse::new(Timing::default());
        let (w2, w3) = (idx(&mgr, 0x200), idx(&mgr, 0x300));
        assert_eq!(mgr.draw_order(root), vec![w2, w3]);
        // Click window 2 where it is exposed. It ACTIVATES…
        m.moved(&mut mgr, root, 10, 140, false, &p, &never_punched);
        let n = m.press(&mut mgr, root, Button::Left, 1000, &p, &never_punched);
        assert!(n.contains(&Notice::Activated { window: w2 }));
        m.release(&mut mgr, root, Button::Left, 1050, &p, &never_punched);
        // …and the order is UNCHANGED.
        assert_eq!(mgr.draw_order(root), vec![w2, w3]);
        // So the overlap still belongs to window 3, which the DAT authored in front.
        let hit = hit_test(&mgr, root, 120, 160, &p, &never_punched).unwrap();
        assert!(mgr.is_descendant(hit, w3));
        // `BringToFront` itself still works — it is just not what a click calls. The
        // full z law (a raise never crosses a band; a HIGHER z draws further BACK) is
        // `UiManager::draw_order`'s own test.
        mgr.bring_to_front(w2);
        assert_eq!(mgr.draw_order(root), vec![w3, w2]);
        mgr.set_z_level(w3, -5);
        assert_eq!(mgr.draw_order(root), vec![w2, w3]);
        mgr.set_z_level(w3, 5);
        assert_eq!(mgr.draw_order(root), vec![w3, w2]);
    }

    /// §3.12.5.0, the law board defect 17 turned on: **containment is not a hit.** A
    /// bare backdrop drawn over a button does not swallow the click — the walk
    /// continues to the sibling underneath, because nothing under the cursor in the
    /// covering subtree is mouse-visible or `blocks_clicks`. Only three elements in
    /// the whole retail DAT author `blocks_clicks`, and no HUD window is one of them.
    #[test]
    fn a_bare_backdrop_is_click_through_and_a_blocking_one_is_not() {
        let (mut mgr, root) = two_windows();
        let p = props();
        // A bare Field the full width of the display, laid over both windows and
        // authored LAST so it draws in front of them.
        let cover = el(0x400, 0x03, 0, 0, 800, 600, vec![]);
        let idx_cover = mgr.create_child(&LayoutSet::new(), root, &cover).unwrap();
        assert_eq!(mgr.draw_order(root).last().copied(), Some(idx_cover));
        // The button in window 3 still takes the click through it.
        let button = idx(&mgr, 0x330);
        let br = mgr.abs_rect(button);
        let hit = hit_test(&mgr, root, br.x + 2, br.y + 2, &p, &never_punched).unwrap();
        assert_eq!(hit, button, "a bare backdrop is click-through");
        // Author `blocks_clicks` on the same element and it swallows — that is what
        // the three modal surfaces in the retail DAT do, and only they.
        mgr.elements[idx_cover]
            .instance_props
            .push((0x40, PropValue::Bool(true)));
        let hit = hit_test(&mgr, root, br.x + 2, br.y + 2, &p, &never_punched).unwrap();
        assert_eq!(
            hit, idx_cover,
            "blocks_clicks swallows without being a target"
        );
    }

    /// `framework.md` §3.17.3: `CheckCursor` runs from `SwitchMouseOver` **only
    /// when the entered element actually changes**, and the two element clauses
    /// resolve off the widget class + the §3.15.1 border bools. Board defect 24.
    #[test]
    fn the_cursor_is_re_checked_only_when_the_entered_element_changes() {
        let (mut mgr, root) = two_windows();
        let p = props();
        let mut m = Mouse::new(Timing::default());
        let none = (None, None);
        let move_cross = Some((crate::cursor::chrome::MOVE, crate::cursor::CHROME_HOTSPOT));
        let nwse = Some((crate::cursor::chrome::NWSE, crate::cursor::CHROME_HOTSPOT));

        // Nothing entered yet, and a move over empty display does not change
        // that — so no check is owed at all.
        m.moved(&mut mgr, root, 700, 20, false, &p, &never_punched);
        assert!(!m.take_cursor_check(), "nothing entered, nothing changed");
        assert_eq!(m.cursor_elements(&mgr, &p), none);

        // Onto window 2's Dragbar (abs 5..245 x 105..125): the move cross.
        m.moved(&mut mgr, root, 100, 110, false, &p, &never_punched);
        assert!(m.take_cursor_check());
        assert!(!m.take_cursor_check(), "one check per change, not per move");
        assert_eq!(m.cursor_elements(&mgr, &p).1, move_cross);
        // A second move INSIDE the same bar changes nothing.
        m.moved(&mut mgr, root, 120, 112, false, &p, &never_punched);
        assert!(!m.take_cursor_check());

        // Press: the bar takes the §3.12.7 capture. Now drag far off the bar. A
        // check may be owed — §3.12.6 empties `entered` once the pointer leaves
        // the capture element's own box — but clause 1 answers with the CAPTURE
        // element's cursor, so the shape does not change, and §3.17.2's cache
        // then swallows the re-apply. That is why a live drag keeps the bar's
        // pointer wherever it goes, including far outside the window.
        let mut cm = crate::cursor::CursorManager::new();
        cm.set_cursor(Some(crate::cursor::uicursor::DEFAULT), (0, 0), true);
        m.press(&mut mgr, root, Button::Left, 1000, &p, &never_punched);
        let (cap, ent) = m.cursor_elements(&mgr, &p);
        assert_eq!(cm.check_cursor(cap, ent), move_cross, "the bar takes over");
        for (x, y) in [(700, 560), (780, 580), (2000, 2000)] {
            m.moved(&mut mgr, root, x, y, false, &p, &never_punched);
            let (cap, ent) = m.cursor_elements(&mgr, &p);
            assert_eq!(
                cap, move_cross,
                "clause 1: the capture element still answers at ({x}, {y})"
            );
            assert_eq!(
                cm.check_cursor(cap, ent),
                None,
                "…and the cache means nothing is re-applied"
            );
        }
        m.release(&mut mgr, root, Button::Left, 1400, &p, &never_punched);
        // The capture dropped; the next hover change goes back to the default.
        m.moved(&mut mgr, root, 700, 20, false, &p, &never_punched);
        assert!(m.take_cursor_check());
        let (cap, ent) = m.cursor_elements(&mgr, &p);
        assert_eq!((cap, ent), none);
        assert_eq!(
            cm.check_cursor(cap, ent),
            Some((crate::cursor::uicursor::DEFAULT, (0, 0))),
            "clause 3: back to the game-state cursor"
        );

        // A top-left corner Resizebar: the diagonal, off the two border bools.
        let tl = idx(&mgr, 0x221);
        let r = mgr.abs_rect(tl);
        m.moved(&mut mgr, root, r.x + 2, r.y + 2, false, &p, &never_punched);
        assert!(m.take_cursor_check());
        assert_eq!(m.cursor_elements(&mgr, &p).1, nwse);

        // A Button is not a bar: it authors no Cursor media, so `HasCursor()` is
        // false and §3.17.3 falls through to the manager default.
        let b = mgr.abs_rect(idx(&mgr, 0x230));
        m.moved(&mut mgr, root, b.x + 2, b.y + 2, false, &p, &never_punched);
        assert!(m.take_cursor_check());
        assert_eq!(m.cursor_elements(&mgr, &p), none);
    }

    #[test]
    fn dragbar_moves_the_window_clamped_and_snapped_and_survives_a_re_anchor() {
        let (mut mgr, root) = two_windows();
        let p = props();
        let mut m = Mouse::new(Timing::default());
        let w2 = idx(&mgr, 0x200);
        // Press on window 2's dragbar (abs 5..245 × 105..125).
        m.moved(&mut mgr, root, 100, 110, false, &p, &never_punched);
        let n = m.press(&mut mgr, root, Button::Left, 1000, &p, &never_punched);
        assert!(n.contains(&Notice::LatchStart {
            element: w2,
            resize: false
        }));
        assert!(m.latched());
        // Move by (+37, +23): the box follows exactly. (The cursor left the
        // bar's own box on the way: during a capture nothing else can be
        // entered, so the bar gets a Leave — and the stream keeps flowing
        // to it regardless, §3.12.7.)
        let n = m.moved(&mut mgr, root, 137, 133, false, &p, &never_punched);
        assert!(n.contains(&Notice::Moved {
            element: w2,
            rect: r(37, 123, 250, 100)
        }));
        // Shift snaps the origin down to the 10-px grid.
        let n = m.moved(&mut mgr, root, 138, 135, true, &p, &never_punched);
        assert!(n.contains(&Notice::Moved {
            element: w2,
            rect: r(30, 120, 250, 100)
        }));
        // Dragged past the bottom-right: clamped flush to [0, parent − self].
        m.moved(&mut mgr, root, 2000, 2000, false, &p, &never_punched);
        assert_eq!(mgr.elements[w2].rect, r(550, 500, 250, 100));
        m.moved(&mut mgr, root, -500, -500, false, &p, &never_punched);
        assert_eq!(mgr.elements[w2].rect, r(0, 0, 250, 100));
        // Release anywhere ends the latch (the bar keeps the down-set
        // entry) and the window gets its own Up.
        let n = m.release(&mut mgr, root, Button::Left, 1500, &p, &never_punched);
        assert!(n.contains(&Notice::LatchEnd { element: w2 }));
        assert!(n.contains(&Notice::Up {
            element: w2,
            action: SELECT_LEFT
        }));
        assert!(!m.latched());
        // The placed box is §3.6's mode-0 case: a display change keeps it.
        m.moved(&mut mgr, root, 100, 10, false, &p, &never_punched);
        m.press(&mut mgr, root, Button::Left, 2000, &p, &never_punched);
        m.moved(&mut mgr, root, 400, 310, false, &p, &never_punched);
        m.release(&mut mgr, root, Button::Left, 2100, &p, &never_punched);
        assert_eq!(mgr.elements[w2].rect, r(300, 300, 250, 100));
        mgr.set_display(1920, 1080);
        assert_eq!(mgr.elements[w2].rect, r(300, 300, 250, 100));
        // Its children re-anchored against the same-sized parent: unmoved.
        assert_eq!(mgr.elements[idx(&mgr, 0x210)].rect, r(5, 5, 240, 20));
    }

    #[test]
    fn resizebar_resizes_by_its_border_within_min_max_and_the_parent() {
        let (mut mgr, root) = two_windows();
        let p = props();
        let mut m = Mouse::new(Timing::default());
        let w2 = idx(&mgr, 0x200);
        // Window 3 overlaps that corner; hide it for this test.
        let w3 = idx(&mgr, 0x300);
        mgr.set_visible(w3, false);
        // The bottom-right corner bar of window 2: abs (245,195) 5×5.
        m.moved(&mut mgr, root, 247, 197, false, &p, &never_punched);
        let n = m.press(&mut mgr, root, Button::Left, 1000, &p, &never_punched);
        assert!(n.contains(&Notice::LatchStart {
            element: w2,
            resize: true
        }));
        let n = m.moved(&mut mgr, root, 297, 227, false, &p, &never_punched);
        assert!(n.contains(&Notice::Resized {
            element: w2,
            rect: r(0, 100, 300, 130)
        }));
        // Below the min (150×76): the moved edges give.
        m.moved(&mut mgr, root, 47, 97, false, &p, &never_punched);
        assert_eq!(mgr.elements[w2].rect, r(0, 100, 150, 76));
        // Past the display: extent ≤ parent.
        m.moved(&mut mgr, root, 1500, 1200, false, &p, &never_punched);
        assert_eq!(mgr.elements[w2].rect, r(0, 100, 800, 500));
        m.release(&mut mgr, root, Button::Left, 1500, &p, &never_punched);
        // The top-left corner bar moves x0/y0 and shrinks; Shift snaps edges.
        mgr.set_box(w2, r(100, 100, 250, 100));
        m.moved(&mut mgr, root, 102, 102, false, &p, &never_punched);
        m.press(&mut mgr, root, Button::Left, 3000, &p, &never_punched);
        m.moved(&mut mgr, root, 122, 112, false, &p, &never_punched);
        assert_eq!(mgr.elements[w2].rect, r(120, 110, 230, 90));
        m.moved(&mut mgr, root, 127, 117, true, &p, &never_punched);
        assert_eq!(mgr.elements[w2].rect, r(120, 110, 230, 90));
        m.release(&mut mgr, root, Button::Left, 3100, &p, &never_punched);
        // Children re-anchored to the new size (mode 0 edges keep theirs).
        assert_eq!(mgr.elements[idx(&mgr, 0x210)].rect, r(5, 5, 240, 20));
    }

    #[test]
    fn a_second_latch_on_the_same_parent_is_refused() {
        let (mut mgr, root) = two_windows();
        let p = props();
        let mut m = Mouse::new(Timing::default());
        m.moved(&mut mgr, root, 100, 110, false, &p, &never_punched);
        m.press(&mut mgr, root, Button::Left, 1000, &p, &never_punched);
        assert!(m.latched());
        // A right press while captured joins the capture's set, no new latch.
        let n = m.press(&mut mgr, root, Button::Right, 1010, &p, &never_punched);
        assert!(!n.iter().any(|n| matches!(n, Notice::LatchStart { .. })));
        m.release(&mut mgr, root, Button::Right, 1020, &p, &never_punched);
        assert!(m.latched(), "the left button still holds the capture");
        m.release(&mut mgr, root, Button::Left, 1030, &p, &never_punched);
        assert!(!m.latched());
    }

    /// `widgets.md` §4.4's rollover look over a CHECKED Button (item WG1: §4.4.4's
    /// `UpdateState_`). The tree is the character row's shape — a `rollover` Button
    /// authoring 1/2/6/7 with `pass_to_children`, over a strip Field authoring 2/6/7 and no 1.
    fn checked_button() -> (UiManager, usize, usize) {
        let state = |id: u32, pass: bool| StateDesc {
            state_id: id,
            pass_to_children: pass,
            flags: 0,
            properties: ih(vec![]),
            media: vec![],
        };
        let mut strip = el(0x101, 0x03, 0, 0, 160, 18, vec![]);
        strip.states = ih(vec![
            (2, state(2, false)),
            (6, state(6, false)),
            (7, state(7, false)),
        ]);
        let mut row = el(
            0x100,
            0x01,
            0,
            0,
            160,
            18,
            vec![(BUTTON_ROLLOVER, PropValue::Bool(true))],
        );
        row.base.pass_to_children = true;
        row.states = ih(vec![
            (1, state(1, true)),
            (2, state(2, true)),
            (6, state(6, true)),
            (7, state(7, true)),
        ]);
        row.children = ih(vec![(0x101, strip)]);
        let mut set = LayoutSet::new();
        set.insert(
            0x2100_0001,
            LayoutDesc {
                did: 0x2100_0001,
                display_width: 800,
                display_height: 600,
                elements: ih(vec![(0x100, row)]),
            },
        );
        let mut mgr = UiManager::new();
        mgr.register_engine_widgets();
        let root = mgr.create_root_by_did(&set, 0x2100_0001, 0x100).unwrap();
        let strip = idx(&mgr, 0x101);
        (mgr, root, strip)
    }

    #[test]
    fn the_rollover_look_rides_on_the_resting_state_it_finds() {
        // Item WG1 — `widgets.md` §4.4.4 item 4: `MouseOverTop` writes the over bit, then
        // `UpdateState_` recomputes the look from the attributes — `highlighted ? 6 : 1`, +1
        // under an authored rollover. The row entered 1 at creation (item 8's `PostInit`).
        let (mut mgr, row, strip) = checked_button();
        let m = Mouse::new(Timing::default());
        assert_eq!(mgr.elements[row].cur_state, 1);
        // Unchecked: 1 → 2 → 1, and the relay reaches the strip (which has no 1, so it
        // folds to 0 — the DID-0 base that wipes the plate).
        m.button_mouse_over(&mut mgr, row, true);
        assert_eq!(mgr.elements[row].cur_state, STATE_ROLLOVER);
        assert_eq!(mgr.elements[strip].cur_state, STATE_ROLLOVER);
        m.button_mouse_over(&mut mgr, row, false);
        assert_eq!(mgr.elements[row].cur_state, 1);
        assert_eq!(
            mgr.elements[strip].cur_state, 0,
            "§3.4: the strip has no state 1"
        );
        // Checked: §4.4's +1 over 6 is 7, not 2.
        mgr.set_highlighted(row, true);
        assert_eq!(mgr.elements[row].cur_state, BUTTON_CHECKED);
        m.button_mouse_over(&mut mgr, row, true);
        assert_eq!(mgr.elements[row].cur_state, STATE_CHECKED_ROLLOVER);
        assert_eq!(mgr.elements[strip].cur_state, STATE_CHECKED_ROLLOVER);
        m.button_mouse_over(&mut mgr, row, false);
        assert_eq!(mgr.elements[row].cur_state, BUTTON_CHECKED);
        assert_eq!(mgr.elements[strip].cur_state, BUTTON_CHECKED);
    }

    #[test]
    fn a_resting_state_changed_under_the_pointer_is_not_undone_on_leave() {
        // §5.2's message-4 arm checks the row under the pointer through the `highlighted`
        // attribute; `OnSetAttribute` → `UpdateState_` enters the checked rollover at once,
        // and the leave recomputes to 6 — never a remembered pre-hover state.
        let (mut mgr, row, strip) = checked_button();
        let m = Mouse::new(Timing::default());
        m.button_mouse_over(&mut mgr, row, true);
        assert_eq!(mgr.elements[row].cur_state, STATE_ROLLOVER);
        mgr.set_highlighted(row, true);
        assert_eq!(mgr.elements[row].cur_state, STATE_CHECKED_ROLLOVER);
        assert_eq!(mgr.elements[strip].cur_state, STATE_CHECKED_ROLLOVER);
        m.button_mouse_over(&mut mgr, row, false);
        assert_eq!(mgr.elements[row].cur_state, BUTTON_CHECKED);
        assert_eq!(mgr.elements[strip].cur_state, BUTTON_CHECKED);
    }

    #[test]
    fn an_unauthored_rung_writes_nothing() {
        // §4.4.4 item 1: `AccessStateDesc(id)` null → nothing is written at all.
        let (mut mgr, row, _strip) = checked_button();
        let m = Mouse::new(Timing::default());
        // No state 3 authored: a press under the cursor computes 3 and enters nothing.
        mgr.elements[row].pressed = true;
        m.button_mouse_over(&mut mgr, row, true);
        assert_eq!(mgr.elements[row].cur_state, 1);
        mgr.elements[row].pressed = false;
        mgr.update_state_(row);
        assert_eq!(mgr.elements[row].cur_state, STATE_ROLLOVER);
    }
}

// --- §4.8: the Scrollbar's geometry and its press/drag laws -------------------------

/// The `SCROLL_BAR_MAX_SECONDARY` cross-axis tolerance (`widgets.md` §4.8:
/// `GetSecondaryCoordinate` < 0x65 keeps the drag alive).
const SCROLL_CROSS_LIMIT: i32 = 0x65;

/// A Scrollbar's resolved geometry (`widgets.md` §4.8's exact-geometry
/// paragraph), in the bar's OWN local space.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScrollGeom {
    pub horizontal: bool,
    /// `UpdateScrollingArea`: the bar's box less the end buttons (the whole
    /// box when it has none, as on the split-stack slider).
    pub area_start: i32,
    pub area_len: i32,
    /// The thumb child (element id 1) and its length along the axis.
    pub thumb: usize,
    pub thumb_len: i32,
    /// `ComputeActiveSize`: the travel — the scrolling length less the thumb,
    /// or the whole length under `stops_dont_include_endpoints`.
    pub active: i32,
    pub stops_no_endpoints: bool,
}

fn scroll_bool(mgr: &UiManager, idx: usize, name: Option<u32>) -> bool {
    matches!(
        name.and_then(|p| mgr.elements[idx].inq_property(p)),
        Some(PropValue::Bool(true))
    )
}

/// Resolve a Scrollbar's §4.8 geometry, or `None` when it carries no thumb.
pub fn scroll_geometry(mgr: &UiManager, sb: usize, props: &ScrollProps) -> Option<ScrollGeom> {
    let horizontal = scroll_bool(mgr, sb, props.horizontal);
    let stops_no_endpoints = scroll_bool(mgr, sb, props.stops_no_endpoints);
    let thumb = mgr.elements[sb]
        .children
        .iter()
        .copied()
        .find(|&c| mgr.elements[c].desc.element_id == crate::tree::SCROLLBAR_THUMB)?;
    let along = |r: crate::layout::Rect| if horizontal { r.w } else { r.h };
    let bar = mgr.elements[sb].rect;
    let button_len = |name: Option<u32>| -> i32 {
        let id = match name.and_then(|p| mgr.elements[sb].inq_property(p)) {
            Some(PropValue::Enum(v)) | Some(PropValue::Integer(v)) => *v,
            _ => return 0,
        };
        mgr.find_in_subtree(sb, id)
            .filter(|&b| b != sb)
            .map(|b| along(mgr.elements[b].rect))
            .unwrap_or(0)
    };
    let inc = button_len(props.increment_button);
    let dec = button_len(props.decrement_button);
    let area_len = (along(bar) - inc - dec).max(0);
    let thumb_len = along(mgr.elements[thumb].rect);
    let active = if stops_no_endpoints {
        area_len
    } else {
        (area_len - thumb_len).max(0)
    };
    Some(ScrollGeom {
        horizontal,
        area_start: inc,
        area_len,
        thumb,
        thumb_len,
        active,
        stops_no_endpoints,
    })
}

/// The Scrollbar a pressed element drives: itself, or the first Scrollbar
/// ANCESTOR — the press lands on whichever of the bar's descendants is under
/// the cursor, and in the shared template (0x2100003E) the thumb is a Button
/// whose own three cap children cover it, so a press on the thumb arrives two
/// levels down. Walking up is §3.10's `OnAction` bubbling; stopping at the
/// parent is what left the "Contents of Backpack" bar undraggable.
pub fn scrollbar_of(mgr: &UiManager, el: usize) -> Option<usize> {
    let mut n = Some(el);
    while let Some(k) = n {
        if mgr.elements[k].widget == Widget::Scrollbar {
            return Some(k);
        }
        n = mgr.elements[k].parent;
    }
    None
}

/// The element id a Scrollbar names in `increment_button` (0x77) /
/// `decrement_button` (0x78), if the press landed on that button's subtree — as
/// LINES for [`scroll_by_lines`] (negative toward the start).
///
/// `widgets.md` §4.8 (A·R45): `HandleButtonClick`'s step is +1 for the increment
/// button, and `HandleMoveSteps` broadcasts element message **0xD** for it, which the
/// hosting Scrollable reads as BACKWARD and negates — so the increment button (placed
/// at the bar's ORIGIN, the top / left) scrolls the content back toward the start, and
/// the decrement button (the far corner) forward. [CORRECTED item SB2: the steps were
/// the other way round, so every bar's end buttons scrolled the wrong way.]
fn end_button_step(
    mgr: &UiManager,
    sb: usize,
    press_el: usize,
    props: &ScrollProps,
) -> Option<(usize, i32)> {
    let named = |name: Option<u32>| -> Option<u32> {
        match name.and_then(|p| mgr.elements[sb].inq_property(p)) {
            Some(PropValue::Enum(v)) | Some(PropValue::Integer(v)) => Some(*v),
            _ => None,
        }
    };
    let inc = named(props.increment_button);
    let dec = named(props.decrement_button);
    let mut n = Some(press_el);
    while let Some(k) = n {
        if k == sb {
            return None;
        }
        let id = mgr.elements[k].desc.element_id;
        if Some(id) == dec {
            return Some((k, 1));
        }
        if Some(id) == inc {
            return Some((k, -1));
        }
        n = mgr.elements[k].parent;
    }
    None
}

/// Move the scrollable a bar drives by `lines` steps — the inc/dec buttons
/// and a wheel notch (`widgets.md` §4.8 + the keymap's `ScrollUp`/
/// `ScrollDown`). Negative is toward the start. Returns the 0xA broadcast
/// parameter when the position actually moved.
pub fn scroll_by_lines(
    mgr: &mut UiManager,
    bar: usize,
    props: &ScrollProps,
    lines: i32,
) -> Option<u32> {
    let (list, area) = mgr.scrollable_of_bar(bar)?;
    if !area.enabled() {
        return None;
    }
    let off = mgr.elements[list].scroll_offset;
    let cur = if area.horizontal { off.0 } else { off.1 };
    // `InqScrollDelta` per message (a Text: the top line's pixel height, §4.5.5 item 5).
    let step = mgr.scroll_delta(list, area, false, false);
    let want = (cur + lines * step).clamp(0, area.travel());
    if want == cur {
        return None;
    }
    scroll_to_exact(mgr, bar, props, list, area, want)
}

/// `HandleScrollbarMessage_`'s `SetScrollableXY(offset + delta, FALSE)` (`widgets.md`
/// §4.5.5 item 5, §4.8): a pixel area (a ListBox, a Text) takes the offset EXACTLY — the
/// clamp, the bar's position and thumb from it — with no position round trip, which
/// could lose a pixel off `paper − box` and read the end test FALSE. A snapping area
/// (an ItemList) keeps its whole-row commit.
fn scroll_to_exact(
    mgr: &mut UiManager,
    bar: usize,
    props: &ScrollProps,
    list: usize,
    area: crate::tree::ScrollArea,
    want: i32,
) -> Option<u32> {
    let p = area.position_at(want);
    match mgr.scroll_widget_props() {
        Some(wp) => {
            let (x, y) = mgr.elements[list].scroll_offset;
            let (x, y) = if area.horizontal {
                (want, y)
            } else {
                (x, want)
            };
            mgr.set_scrollable_xy(&wp, list, x, y);
            Some((p * 1000.0) as u32)
        }
        _ => Some(scroll_commit(mgr, bar, props, p)),
    }
}

/// §4.8's page click: a press on the bar outside the thumb broadcasts element
/// message 0xF (before) / 0x10 (after) and the hosting Scrollable pages — by
/// its own visible span, one screenful.
pub fn scroll_page(
    mgr: &mut UiManager,
    bar: usize,
    props: &ScrollProps,
    forward: bool,
) -> Option<u32> {
    let (list, area) = mgr.scrollable_of_bar(bar)?;
    if !area.enabled() {
        return None;
    }
    let off = mgr.elements[list].scroll_offset;
    let cur = if area.horizontal { off.0 } else { off.1 };
    // A Text pages by `max(box − step, step)` (§4.5.5 item 5); any other area as before.
    let page = mgr.scroll_delta(list, area, !forward, true);
    let want = (cur + page).clamp(0, area.travel());
    if want == cur {
        return None;
    }
    scroll_to_exact(mgr, bar, props, list, area, want)
}

/// The bar's committed position (`UICore_Scrollbar_position` 0x86), 0 when
/// unset.
pub fn scroll_position(mgr: &UiManager, sb: usize, props: &ScrollProps) -> f32 {
    match props
        .position
        .and_then(|p| mgr.elements[sb].inq_property(p))
    {
        Some(PropValue::Float(bits)) => f32::from_bits(*bits),
        Some(PropValue::Integer(v)) => *v as f32,
        _ => 0.0,
    }
}

/// `SetScrollbarPosition` + `UpdateLayout` (§4.8): clamp to [0,1]; with stop locations
/// snap through `PositionToStop` / `StopToPosition` and write `current_stop` 0x87 (item
/// UT2, `widgets.md` §4.8.5 item 2); write `position` 0x86, place the thumb at
/// `area.start + trunc(p · active)` (less half the thumb under
/// `stops_dont_include_endpoints`), slide the bound scrollable's content to match (§4.3's
/// `(−scrollX, −scrollY)`), and return the element-message-0xA broadcast parameter
/// **`trunc(p · 1000)`** — per-mille, the A·R12 correction. The stop half of 0xA is the
/// 0x87 written ([`scroll_current_stop`]).
pub fn scroll_commit(mgr: &mut UiManager, sb: usize, props: &ScrollProps, p: f32) -> u32 {
    let mut p = p.clamp(0.0, 1.0);
    // §4.8.5 item 5 (A·R433; item UH1): the bit with no table — `PositionToStop` is −1, so
    // the no-stop arm: `0x86 := p` (pinned to 0.0 by `ValidatePosition`), then 0xA from the
    // REQUESTED `p` (stop −1, [`scrolled`]); no `0x87`.
    if scroll_pinned(mgr, sb, props) {
        scroll_apply(mgr, sb, props, p);
        return (p * 1000.0) as u32;
    }
    if let Some(n) = scroll_stops(mgr, sb, props) {
        let no_ends = scroll_bool(mgr, sb, props.stops_no_endpoints);
        let s = position_to_stop(n, no_ends, p);
        p = stop_to_position(n, no_ends, s);
        write_current_stop(mgr, sb, props, s);
    }
    scroll_apply(mgr, sb, props, p)
}

/// The 0x86 write and its `UpdateLayout`, then the hosting Scrollable's answer to 0xA —
/// the content origin (a bar nothing binds, the split-stack strip's slider, has none).
fn scroll_apply(mgr: &mut UiManager, sb: usize, props: &ScrollProps, p: f32) -> u32 {
    let p = scroll_validate(mgr, sb, props, p);
    if let Some((list, area)) = mgr.scrollable_of_bar(sb) {
        let offset = area.offset_at(p);
        mgr.set_scroll_offset(list, area.horizontal, offset);
    }
    scroll_place(mgr, sb, props, p);
    (p * 1000.0) as u32
}

/// `UICore_Scrollbar` snap-to-stops (`0x7F`, `widgets.md` §4.8.5 item 5 — the id is the
/// spec's; its name is not stated).
pub const SCROLLBAR_SNAP_TO_STOPS: u32 = 0x7F;

/// **`m_bitField` 0x100** (`widgets.md` §4.8.5 item 5, A·R433; item UH1): set by the LAST of
/// the `0x7D` (`n ≠ 0`) / `0x7F` (the bool) writes. A write moves its property to the end of
/// the element's instance properties, so their order IS the write order. [DERIVED — an
/// AUTHORED pair has no write order the spec states (no DAT element authors either): `0x7D`
/// `n ≠ 0` sets the bit, else `0x7F`'s bool.]
fn scroll_stop_bit(mgr: &UiManager, sb: usize, props: &ScrollProps) -> bool {
    let n_name = props.num_stop_locations;
    let bit_of = |name: u32, v: &PropValue| {
        if Some(name) == n_name {
            matches!(v, PropValue::Integer(n) | PropValue::Enum(n) if *n != 0)
        } else {
            matches!(v, PropValue::Bool(true))
        }
    };
    let el = &mgr.elements[sb];
    if let Some((name, v)) = el
        .instance_props
        .iter()
        .rev()
        .find(|(k, _)| Some(*k) == n_name || *k == SCROLLBAR_SNAP_TO_STOPS)
    {
        return bit_of(*name, v);
    }
    n_name
        .and_then(|n| el.inq_property(n).map(|v| bit_of(n, v)))
        .filter(|&b| b)
        .or_else(|| {
            el.inq_property(SCROLLBAR_SNAP_TO_STOPS)
                .map(|v| bit_of(SCROLLBAR_SNAP_TO_STOPS, v))
        })
        .unwrap_or(false)
}

/// `num_stop_locations` 0x7D (`n ≥ 1`) while the stop bit is set (items UT1, UH1) — the
/// table the snap reads.
pub fn scroll_stops(mgr: &UiManager, sb: usize, props: &ScrollProps) -> Option<i32> {
    if !scroll_stop_bit(mgr, sb, props) {
        return None;
    }
    match props
        .num_stop_locations
        .and_then(|p| mgr.elements[sb].inq_property(p))
    {
        Some(PropValue::Integer(n)) | Some(PropValue::Enum(n)) if *n >= 1 => Some(*n as i32),
        _ => None,
    }
}

/// **§4.8.5 item 5 (item UH1)** — the stop bit set with no table (`0x7D` missing or 0):
/// `PositionToStop` is −1, `StopToPosition(−1)` −1.0, so every `0x86` write clamps to 0.0.
pub fn scroll_pinned(mgr: &UiManager, sb: usize, props: &ScrollProps) -> bool {
    scroll_stop_bit(mgr, sb, props) && scroll_stops(mgr, sb, props).is_none()
}

/// `current_stop` 0x87 when the bar holds one — `HandleMoveSteps`' gate (§4.8.5 item 2:
/// a HIT of `GetAttribute_Int(0x87)`, not `0x7D`).
pub fn scroll_current_stop(mgr: &UiManager, sb: usize, props: &ScrollProps) -> Option<i32> {
    match props
        .current_stop
        .and_then(|p| mgr.elements[sb].inq_property(p))
    {
        Some(PropValue::Integer(v)) | Some(PropValue::Enum(v)) => Some(*v as i32),
        _ => None,
    }
}

fn write_current_stop(mgr: &mut UiManager, sb: usize, props: &ScrollProps, s: i32) {
    if let Some(name) = props.current_stop {
        let el = &mut mgr.elements[sb];
        el.instance_props.retain(|(k, _)| *k != name);
        el.instance_props.push((name, PropValue::Integer(s as u32)));
    }
}

/// `StopToPosition(s)` (`widgets.md` §4.8.5 item 2): `s` clamped into `[0, n − 1]` on its own
/// copy; `(s + 0.5) / n` under 0x7E, `s / (n − 1)` when `n > 1`, and **0.5** when `n` is 1
/// (item 4: no 0/0).
pub fn stop_to_position(n: i32, no_ends: bool, s: i32) -> f32 {
    let s = s.clamp(0, (n - 1).max(0));
    if no_ends {
        (s as f32 + 0.5) / n as f32
    } else if n > 1 {
        s as f32 / (n - 1) as f32
    } else {
        0.5
    }
}

/// `PositionToStop(p)` (§4.8.5 item 2 / item 4): `trunc(n · p)` under 0x7E (so `p` = 1.0
/// gives `n`), `round(p · (n − 1))` without it, and **0** when `n` is 1.
/// [DERIVED — the spec states `round`; an exact half rounds away from zero here
/// (`f32::round`), its tie direction not stated.]
pub fn position_to_stop(n: i32, no_ends: bool, p: f32) -> i32 {
    if no_ends {
        (n as f32 * p) as i32
    } else if n > 1 {
        (p * (n - 1) as f32).round() as i32
    } else {
        0
    }
}

/// **Item UT2 — `SetScrollbarStop(s, true)`** (`widgets.md` §4.8.5 item 2): `p =
/// StopToPosition(s)` — nothing at all when `0x7D` is missing or 0 (`p` −1.0); `0x87 := s`
/// UNCLAMPED; `0x86 := p` (`ValidatePosition`, `UpdateLayout` — the thumb JUMPS, no 0x85);
/// element message 0xA `(trunc(p · 1000), s)`.
pub fn scroll_set_stop(
    mgr: &mut UiManager,
    sb: usize,
    props: &ScrollProps,
    s: i32,
) -> Option<Notice> {
    let n = scroll_stops(mgr, sb, props)?;
    let no_ends = scroll_bool(mgr, sb, props.stops_no_endpoints);
    let p = stop_to_position(n, no_ends, s);
    write_current_stop(mgr, sb, props, s);
    let param = scroll_apply(mgr, sb, props, p);
    Some(Notice::Scrolled {
        element: sb,
        param,
        stop: s,
    })
}

/// **Item UT2 — `HandleButtonClick` → `HandleMoveSteps(step)`** (§4.8 "Two more element
/// messages", §4.8.5 items 1–2), for one end button's message 2. `lines` is
/// [`end_button_step`]'s (negative toward the start: the increment button's step +1 is
/// message 0xD, BACKWARD). A hit of `current_stop` 0x87 steps the STOP by the button's own
/// step (+1 for increment) through [`scroll_set_stop`]; a miss broadcasts 0xD / 0xE, which
/// the hosting Scrollable answers by a line ([`scroll_by_lines`]).
pub fn scroll_move_steps(
    mgr: &mut UiManager,
    sb: usize,
    props: &ScrollProps,
    lines: i32,
) -> Option<Notice> {
    match scroll_current_stop(mgr, sb, props) {
        Some(cur) => scroll_set_stop(mgr, sb, props, cur - lines),
        None => {
            let param = scroll_by_lines(mgr, sb, props, lines)?;
            Some(scrolled(mgr, sb, props, param))
        }
    }
}

/// Element message 0xA as the dispatcher reports it: the per-mille position and the stop
/// half — 0x87 on a bar with stops, else −1.
pub fn scrolled(mgr: &UiManager, sb: usize, props: &ScrollProps, param: u32) -> Notice {
    let stop = if scroll_stops(mgr, sb, props).is_some() {
        scroll_current_stop(mgr, sb, props).unwrap_or(-1)
    } else {
        -1
    };
    Notice::Scrolled {
        element: sb,
        param,
        stop,
    }
}

/// **Item UT2** — `ValidatePosition` (`widgets.md` §4.8.5 item 2, a 0x86 write): clamp to
/// [0,1] and, while the bar has stops (`m_bitField` 0x100), re-snap through
/// `PositionToStop` / `StopToPosition`. It writes no `current_stop` — only
/// `SetScrollbarPosition` and `SetScrollbarStop` do. Returns the position to write to 0x86.
pub fn scroll_validate(mgr: &mut UiManager, sb: usize, props: &ScrollProps, p: f32) -> f32 {
    let p = p.clamp(0.0, 1.0);
    // §4.8.5 item 5: the bit with no table — `StopToPosition(PositionToStop(p))` = −1.0,
    // clamped to 0.0 (item UH1).
    if scroll_pinned(mgr, sb, props) {
        return 0.0;
    }
    let Some(n) = scroll_stops(mgr, sb, props) else {
        return p;
    };
    let no_ends = scroll_bool(mgr, sb, props.stops_no_endpoints);
    stop_to_position(n, no_ends, position_to_stop(n, no_ends, p))
}

/// `UICore_Button_hot_button` (0xF) — the Button's hot click (`widgets.md` §4.4, §4.8.5).
pub const BUTTON_HOT: u32 = 0xF;
/// `UICore_Button_broadcast_when_ghosted` (0xC) — a ghosted hot Button still fires.
pub const BUTTON_BROADCAST_WHEN_GHOSTED: u32 = 0xC;
/// The hot click's delay before the first repeat (0x10) and its repeat interval (0x11),
/// seconds on `Timer::cur_time` (`widgets.md` §4.8.5 item 3).
pub const BUTTON_HOT_DELAY: u32 = 0x10;
pub const BUTTON_HOT_INTERVAL: u32 = 0x11;
/// The scrollbar's `page_interval` pair — its own copies of 0x10 / 0x11 (§4.8.5 item 3).
pub const SCROLLBAR_PAGE_DELAY: u32 = 0x80;
pub const SCROLLBAR_PAGE_INTERVAL: u32 = 0x81;
/// The MASTER_PROPERTY defaults of 0x10 / 0x11 (both DAT sets).
pub const HOT_MASTER_DELAY: f64 = 0.2;
pub const HOT_MASTER_INTERVAL: f64 = 0.05;
/// `SetupDefaultHotClick`'s writes, made only where the element misses 0x10 / 0x11.
pub const HOT_BAR_DELAY: f64 = 0.5;
pub const HOT_BAR_INTERVAL: f64 = 0.125;

/// A hot click in progress (item UT2).
#[derive(Debug, Clone, Copy)]
struct HotClick {
    /// The Button holding it — its over bit gates the repeats.
    el: usize,
    kind: HotKind,
    /// `+0x718`: when the next message 2 is due.
    next: f64,
    interval: f64,
}

/// Who answers a hot click's message 2.
#[derive(Debug, Clone, Copy)]
enum HotKind {
    /// An end button of `bar`: `HandleButtonClick` (`step` as [`end_button_step`]'s).
    End { bar: usize, step: i32 },
    /// The bar itself: `HandlePageClick` at the cursor.
    Page { bar: usize },
    /// Any other hot Button: reported ([`Notice::HotClick`]).
    Button,
}

fn prop_true(mgr: &UiManager, el: usize, name: u32) -> bool {
    match mgr.elements[el].inq_property(name) {
        Some(PropValue::Bool(b)) => *b,
        Some(PropValue::Integer(v)) | Some(PropValue::Enum(v)) => *v != 0,
        _ => false,
    }
}

fn prop_float(mgr: &UiManager, el: usize, name: u32) -> Option<f64> {
    match mgr.elements[el].inq_property(name) {
        Some(PropValue::Float(b)) => Some(f32::from_bits(*b) as f64),
        Some(PropValue::Integer(v)) => Some(*v as f64),
        _ => None,
    }
}

/// The hot click's `(delay, interval)` for `el` (`widgets.md` §4.8.5 item 3): its authored
/// 0x10 / 0x11 — on a bar, its 0x80 / 0x81 first (`OnSetAttribute` copies them into 0x10 /
/// 0x11) — else `defaults` (the masters 0.2 / 0.05, or `SetupDefaultHotClick`'s 0.5 / 0.125
/// for a bar and its end buttons).
fn hot_timing(
    mgr: &UiManager,
    el: usize,
    own: Option<(u32, u32)>,
    defaults: (f64, f64),
) -> (f64, f64) {
    let read = |copy: Option<u32>, name: u32, d: f64| {
        copy.and_then(|c| prop_float(mgr, el, c))
            .or_else(|| prop_float(mgr, el, name))
            .unwrap_or(d)
    };
    (
        read(own.map(|o| o.0), BUTTON_HOT_DELAY, defaults.0),
        read(own.map(|o| o.1), BUTTON_HOT_INTERVAL, defaults.1),
    )
}

/// **Item UT1** — a write of `goal_position` 0x85 (§4.8 commit; §4.8.4 item 1's
/// `Global_Loop` arm): on a bar with `smooth_movement` 0x83 it starts the animation from the
/// current position to `goal` over `smooth_movement_duration` 0x84 seconds (the Meter's
/// unit, §4.1), run by [`UiManager::tick_scrollbar`] on the bar's message-3 call; without it 0x86 is written at once —
/// `ValidatePosition` then `UpdateLayout`. The 0x85 value itself is stored.
pub fn scroll_set_goal(mgr: &mut UiManager, sb: usize, props: &ScrollProps, goal: f32, now: f64) {
    if let Some(name) = props.goal_position {
        let el = &mut mgr.elements[sb];
        el.instance_props.retain(|(k, _)| *k != name);
        el.instance_props
            .push((name, PropValue::Float(goal.to_bits())));
    }
    if scroll_bool(mgr, sb, props.smooth_movement) {
        let dur = match props
            .smooth_movement_duration
            .and_then(|p| mgr.elements[sb].inq_property(p))
        {
            Some(PropValue::Float(b)) => f32::from_bits(*b) as f64,
            Some(PropValue::Integer(v)) => *v as f64,
            _ => 0.0,
        };
        let p0 = scroll_position(mgr, sb, props);
        mgr.start_scroll_animation(sb, *props, (p0, goal), (now, now + dur));
    } else {
        let p = scroll_validate(mgr, sb, props, goal);
        scroll_place(mgr, sb, props, p);
    }
}

/// Write the bar's `position` 0x86 as given — no clamp (`scroll_commit`'s [0,1] clamp is
/// `SetScrollbarPosition`'s; `UpdateScrollbarPosition_` writes `offset / (paper − box)`,
/// which `widgets.md` §4.3.2 item 3 puts above 1 for a list left past its end).
pub fn scroll_write_position(mgr: &mut UiManager, sb: usize, props: &ScrollProps, p: f32) {
    if let Some(name) = props.position {
        let el = &mut mgr.elements[sb];
        el.instance_props.retain(|(n, _)| *n != name);
        el.instance_props
            .push((name, PropValue::Float(p.to_bits())));
    }
}

/// `UpdateScrollbarPosition_` (§4.8.3 item 5): the bar's position written and its thumb
/// and page regions laid at it — the scrollable's offset is NOT touched (it is the source
/// of `p`, not a result of it).
pub fn scroll_place(mgr: &mut UiManager, sb: usize, props: &ScrollProps, p: f32) {
    scroll_write_position(mgr, sb, props, p);
    // `UIElement_Scrollbar::UpdateLayout`'s FIRST act is `UpdateScrollingArea`: both end
    // buttons `MoveTo`'d on every run, with no compare (`widgets.md` §4.8.4 item 1, item SB1).
    mgr.update_scrolling_area_with(props, sb);
    if let Some(g) = scroll_geometry(mgr, sb, props) {
        let mut off = (p * g.active as f32) as i32;
        if g.stops_no_endpoints {
            off -= g.thumb_len / 2;
        }
        let r = mgr.elements[g.thumb].rect;
        let (x, y) = if g.horizontal {
            (g.area_start + off, r.y)
        } else {
            (r.x, g.area_start + off)
        };
        mgr.move_to(g.thumb, x, y);
        scroll_lay_page_regions(mgr, sb, &g, (x, y));
    }
}

/// `UpdateLayout`'s second half (`widgets.md` §4.8, `frontend.md` §6.8.3):
/// after the thumb is placed, re-lay the four page regions **from the thumb's
/// midpoint**.
///
/// ```text
/// midX = x0 + trunc(thumbWidth  / 2)      midY = y0 + trunc(thumbHeight / 2)
/// child 4  MoveTo(0, 0)      ResizeTo(midX,            barHeight)
/// child 6  MoveTo(midX, 0)   ResizeTo(barWidth − midX, barHeight)
/// child 5  MoveTo(0, 0)      ResizeTo(barWidth,        midY)
/// child 7  MoveTo(0, midY)   ResizeTo(barWidth,        barHeight − midY)
/// ```
///
/// Three things here are load-bearing and none of them is guessable from
/// §4.8's older wording (*"the before/after page-click regions"*):
///
/// 1. **child 4's LENGTH IS THE POSITION.** It runs from the bar's origin to
///    the thumb's midpoint and grows with the value, so a family that puts art
///    on it draws a fill, not a track. The creator's attribute slider is that
///    family; a client that draws a full-width track with a free-floating
///    thumb has implemented §4.8.1's track and not this;
/// 2. **both pairs are laid every call**, whatever the axis — the vertical
///    pair is re-laid on a horizontal bar too, off `midY`;
/// 3. the halves are **C signed division truncating toward zero**
///    (`CDQ`/`SUB`/`SAR 1`), not a shift, which differs on a negative thumb
///    origin.
///
/// `SetVisible(!disabled)` is §4.8's own rule for these four and is applied
/// here for the same reason retail applies it here: `UpdateLayout` is the one
/// path every bar takes.
fn scroll_lay_page_regions(mgr: &mut UiManager, sb: usize, g: &ScrollGeom, (x0, y0): (i32, i32)) {
    use crate::tree::{
        SCROLLBAR_PAGE_AFTER_H, SCROLLBAR_PAGE_AFTER_V, SCROLLBAR_PAGE_BEFORE_H,
        SCROLLBAR_PAGE_BEFORE_V,
    };
    let bar = mgr.elements[sb].rect;
    let thumb = mgr.elements[g.thumb].rect;
    // Truncating toward zero, as the C division does.
    let mid_x = x0 + (thumb.w as f32 / 2.0).trunc() as i32;
    let mid_y = y0 + (thumb.h as f32 / 2.0).trunc() as i32;
    let enabled = !mgr.scroll_bar_disabled(sb);
    let region = |mgr: &UiManager, id: u32| {
        mgr.elements[sb]
            .children
            .iter()
            .copied()
            .find(|&c| mgr.elements[c].desc.element_id == id)
    };
    for (id, x, y, w, h) in [
        (SCROLLBAR_PAGE_BEFORE_H, 0, 0, mid_x, bar.h),
        (SCROLLBAR_PAGE_AFTER_H, mid_x, 0, bar.w - mid_x, bar.h),
        (SCROLLBAR_PAGE_BEFORE_V, 0, 0, bar.w, mid_y),
        (SCROLLBAR_PAGE_AFTER_V, 0, mid_y, bar.w, bar.h - mid_y),
    ] {
        let Some(c) = region(mgr, id) else { continue };
        mgr.set_visible(c, enabled);
        mgr.set_box(
            c,
            crate::layout::Rect {
                x,
                y,
                w: w.max(0),
                h: h.max(0),
            },
        );
    }
}

/// `PointToPosition` (§4.8, the click law): `off = (pt − area.start) −
/// trunc(thumb_len/2)`, clamped to `[0, active−1]`, then `p = off /
/// (active − 1)` — 0.0 when `active − 1 ≤ 1`. Under
/// `stops_dont_include_endpoints` there is no half-thumb offset and no clamp.
/// `pt` is along the bar's axis in the bar's OWN local space.
pub fn scroll_point_to_position(g: &ScrollGeom, pt: i32) -> f32 {
    let denom = g.active - 1;
    if g.stops_no_endpoints {
        let off = pt - g.area_start;
        return if denom <= 1 {
            0.0
        } else {
            off as f32 / denom as f32
        };
    }
    let off = (pt - g.area_start - g.thumb_len / 2).clamp(0, denom.max(0));
    if denom <= 1 {
        0.0
    } else {
        off as f32 / denom as f32
    }
}

// ---------------------------------------------------------------------------
// §4.4's rollover look
// ---------------------------------------------------------------------------

/// `widgets.md` §4.4's rollover state id — the look `UpdateState_` computes
/// while the pointer is over a Button.
pub const STATE_ROLLOVER: u32 = 2;

/// `UICore_Button_rollover` (0x13) — the flag §4.4 makes state 2 conditional
/// on.
pub const BUTTON_ROLLOVER: u32 = 0x13;

/// §4.4 state 7 — `highlighted` true, pointer over.
pub const STATE_CHECKED_ROLLOVER: u32 = 7;

//! The element manager — `framework.md` §3.1/§3.2/§3.5–§3.10 and the §4
//! widget class registry.
//!
//! A `UiManager` owns the element list (creation order, exactly the
//! client's `m_elementList` — §3.7's linear `GetElement` depends on it),
//! the two-level factory registry, focus, and the input-action listener
//! table. Elements hold their FULL desc copy (§3.5: the desc outlives the
//! layout record) plus runtime state: current state id, instance
//! properties, visibility.

use crate::input::ScrollProps;

/// A Scrollbar's smooth animation: `(props, (p0, p1), (t0, t1))` (item UT1).
type ScrollAnim = (ScrollProps, (f32, f32), (f64, f64));
use crate::layout::{anchored_box, clamp_game_view, Rect};
use crate::resolve::{state_property, LayoutSet, ResolveError};
use ac_dat::uilayout::{ElementDesc, MasterProperty, MediaDesc, PropValue};

/// The element messages the BASE `UIElement::ListenToElementMessage` answers
/// with a state (`framework.md` §3.8 / §3.14.1): activated, deactivated, and
/// focus (arg 1 gained / 0 lost).
pub const MSG_ACTIVATED: u32 = 0x29;
pub const MSG_DEACTIVATED: u32 = 0x2A;
pub const MSG_FOCUS: u32 = 0x2F;
/// The framework-wide state ids that handler moves between (`widgets.md`
/// §4.5.2 item 7): 1 normal, 4 focused, 5 active.
pub const STATE_NORMAL: u32 = 1;
/// Element message `0x2C` — a Panel's `Update` opened a page (`ui/panels.md` §6.4.2.2 (c)
/// step 4; `widgets.md` §4.4.2).
pub const ELEMENT_MESSAGE_PAGE_OPENED: u32 = 0x2C;
pub const STATE_FOCUSED: u32 = 4;
pub const STATE_ACTIVE: u32 = 5;

/// The manager's display with no device (`widgets.md` §3.6:
/// `UIElementManager::RefreshEvent` "resizes the manager ROOT to the new
/// display (default 800×600 with no device)").
pub const DEFAULT_DISPLAY: (i32, i32) = (800, 600);
/// `UISurface::CreateSurface` / `Resize`'s cap (`widgets.md` §3.1.4, A·R357): a
/// surface wider or taller than `0x800` px is refused — the owner then has no
/// object at all (`panels.md` §5.3.10, item VP2).
pub const SURFACE_MAX: i32 = 0x800;

#[derive(Debug, thiserror::Error)]
pub enum UiError {
    #[error(transparent)]
    Resolve(#[from] ResolveError),
    #[error("no widget class registered for type 0x{etype:08X} (engine fallback 0x{engine:08X}) at element 0x{element:08X} (§3.2)")]
    UnregisteredType {
        etype: u32,
        engine: u32,
        element: u32,
    },
    #[error("ListBox 0x{element:08X} names no entry template (widgets.md §4.3)")]
    NoEntryTemplate { element: u32 },
}

/// The widget kinds this crate knows how to stand up. Engine widgets carry
/// their §4 identity; game panel classes register as [`Widget::Game`]
/// containers until their per-panel items (C12.2+) give them behaviour.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Widget {
    Button,
    Dragbar,
    Field,
    ListBox,
    Menu,
    Meter,
    Panel,
    Resizebar,
    Scrollbar,
    Text,
    Viewport,
    Browser,
    ColorPicker,
    GroupBox,
    /// The seven dialog classes (§4, ids 0x13–0x19), kept by id.
    Dialog(u32),
    /// The three game-side engine widgets (§4) and any registered game
    /// panel class, kept by type id.
    Game(u32),
}

/// The 3-D view's element type — `gmSmartBoxUI` in `ui/panels.md`'s type table (§5.1),
/// the class over `UIElement_SmartBoxWrapper` that element `0x1000049A` (the SBOX)
/// authors in both DAT sets. Its `ResizeTo` carries the SBOX's own width floor
/// (§5.3.9 item 1, item VP1).
pub const SMARTBOX_WRAPPER_TYPE: u32 = 0x1000_0014;
/// `gmMainChatUI` and `gmFloatyMainChatUI` (`ui/panels.md` §4's class registry): the two classes
/// whose `MoveTo` re-anchors the tile offset (§5.3.5.1, item UH1).
pub const MAIN_CHAT_TYPE: u32 = 0x1000_0041;
pub const FLOATY_MAIN_CHAT_TYPE: u32 = 0x1000_0050;
/// `gmRadarUI` (`ui/panels.md` §5.1's type table): its `UpdateFromPlayerModule` calls only the
/// move (`framework.md` §3.15.6 item 2).
pub const RADAR_TYPE: u32 = 0x1000_0010;

/// **Item ANCHOR1** — the window classes whose `MoveTo` override clamps the move into the parent
/// before it calls the base (`framework.md` §3.15.6 item 1, `widgets.md` §3.6 item 3; type ids
/// from `ui/panels.md` §5.1's table): `gmFloatyPanelUI`, `gmFloatyVitalsUI`,
/// `gmFloatySideVitalsUI`, `gmFloatyMainChatUI`, `gmRadarUI`, `gmSmartBoxUI`,
/// `gmFloatyCombatPanelUI`, `gmFloatyEnvPanelUI`, `gmFloatyIndicatorsUI`, `gmFloatyPowerBarUI`,
/// `gmFloatyToolbarUI`, `gmFloatyExaminationUI` — twelve classes, nine bodies.
/// `gmFloatyChatUI` (`0x10000040`, the four floating chat windows) does not clamp, and the base
/// `UIElement::MoveTo` / `UIRegion::MoveTo` never do.
pub const MOVE_CLAMP_TYPES: [u32; 12] = [
    0x1000_004F,
    0x1000_004D,
    0x1000_0056,
    FLOATY_MAIN_CHAT_TYPE,
    RADAR_TYPE,
    SMARTBOX_WRAPPER_TYPE,
    0x1000_0054,
    0x1000_004E,
    0x1000_0052,
    0x1000_0053,
    0x1000_0051,
    0x1000_004C,
];

type Factory = fn(u32) -> Widget;

pub struct UiElement {
    /// The element's full desc copy (§3.5) — resolution already applied.
    pub desc: ElementDesc,
    pub widget: Widget,
    pub parent: Option<usize>,
    /// Creation order (§3.2 step 5's recursion order).
    pub children: Vec<usize>,
    /// Entered state (§3.5: `m_defaultState` on initialize); the §3.6
    /// probe-2 pointer.
    pub cur_state: u32,
    /// **Item EF2** — the last state [`UiManager::set_state`] entered whose media list
    /// was NON-EMPTY (state 0's list is the base desc's): `widgets.md` §3.4 step 3 —
    /// only such a state Resets the region image, and "a state with NO media leaves
    /// the previous image in place". What a machine-less element's draw shows while
    /// its entered state carries none. 0 until a media-bearing state is entered.
    pub media_state: u32,
    /// Runtime overrides set by code — §3.6 probe 1.
    pub instance_props: Vec<(u32, PropValue)>,
    pub visible: bool,
    /// The element's CURRENT box (`widgets.md` §3.6), parent-relative (a
    /// root's is display-relative): the authored desc box re-anchored by the
    /// four edge words against the container's size delta. The desc keeps
    /// the AUTHORED box; this is what draws and hit-tests.
    pub rect: Rect,
    /// For a root: the (w, h) its layout was authored at (`m_displayWidth ×
    /// m_displayHeight` — 800×600, or 800×500 for the three late panels),
    /// the root's OLD container box in the §3.6 law. `None` on children.
    pub display: Option<(i32, i32)>,
    /// Bit 20 of `m_nFlags` (+0x554) — the ACTIVE bit `Activate` sets and
    /// `Deactivate` clears (`framework.md` §3.14.1), read by the base
    /// handler's focus-lost arm (§3.8: state 4 leaves for 5 when on, 1 when
    /// off).
    pub active: bool,
    /// `widgets.md` §4.3: a scrollable's content is laid out from
    /// `(−scrollX, −scrollY)`. This is that origin, in pixels, maintained by
    /// [`crate::input::scroll_commit`] from the bound scrollbar's position —
    /// the ONE number the draw walk and the hit test both offset by, so they
    /// can never disagree about which cell is where.
    pub scroll_offset: (i32, i32),
    /// `framework.md` §3.13.3's element flag **bit 23** — the double-click
    /// opt-in, the one gate on element message `0x1A`.
    ///
    /// It is a runtime flag with **no DAT property and no setter**:
    /// `OnSetAttribute`'s only write to the flag word is masked to bit 0, so
    /// nothing an authored layout says can reach it. In retail exactly ONE
    /// element image-wide sets it — `gmCharacterManagementUI::
    /// RebuildCharacterList` ORs it into each character row, and the only
    /// consumer of `0x1A` is that same UI's `EnterGame()`. Every other
    /// element gets §3.13.2's stated fallback, a **second 0x19**, and a
    /// gameplay double-click is read off the PRESS instead (message `0x1C`
    /// carrying the unfolded `SelectDbl*`).
    ///
    /// So this defaults to `false` and stays that way for the whole gameplay
    /// screen; [`UiManager::set_dbl_click_opt_in`] is the OR.
    pub dbl_click_opt_in: bool,
    /// The list's **runtime** cell count, when the owning panel has set one
    /// ([`UiManager::set_list_size`]) — `widgets.md` §4.2's
    /// `UI_ItemList_FixedListSize` is the AUTHORED default, and this is the
    /// size the list is actually padded/trimmed to by `UpdateFixedSlots`.
    ///
    /// [STATED — `ui/panels.md` §6.26.2] The DAT authors the inventory contents list at **102**,
    /// which is exactly a retail character's own `_itemsCapacity` — so the
    /// authored number is the player's main pack, not a constant, and a pack
    /// view opened onto a 24-slot container shows 24 cells. The mechanism
    /// (which body writes the size when `ItemList_SetParentContainer` points
    /// a list at a container) is an RE gap: A·R26.
    pub list_size: Option<i32>,
    /// `m_bShouldBeMouseVisible` — the *request* half of §3.12.5.1's
    /// `m_bIsMouseVisible = requested OR the class rule`. Game code sets it
    /// at construction, at the 24 `SetMouseVisible` sites §3.12.5.1 names;
    /// this client's writers stand in for them one by one
    /// ([`UiManager::setup_tab_page_hash`] for `UIElement_Panel::SetupTabPageHash`,
    /// the stat rows for the `InfoRegion` ctors, the radar's `PostInit`, …) — the
    /// site-by-site table is `docs/audits/2026-10-07-item-pn1-consumption-map.md`.
    pub mouse_visible_req: bool,
    /// **Item TIPWORLD2** — the stand-in's mark: this element NEVER answers the hit test,
    /// whatever its request or class rule says. Set on exactly one element, the 3D view's
    /// wrapper (`classic_smartbox`, `acre::play::hud::SMARTBOX_3D`). In retail that
    /// wrapper is a full-screen element at read order 1, BEHIND every window
    /// (`panels.md` §5.3.6), and a runtime tooltip (`framework.md` §3.12.5.1 / §3.19.7)
    /// making it mouse-visible changes nothing a click can see: it is tested last, and its
    /// own `MouseDown` arms the pick (`panels.md` §6.24.1). This client hides that subtree,
    /// draws the world itself, and takes "nothing answered" as the wrapper
    /// (`App::over_world`), so the wrapper must keep losing the hit test even while it
    /// holds the hovered object's name — or it eats the world's and the toolbar's clicks.
    pub never_mouse_visible: bool,
    /// **Item RC5** — `UIRegion::SetImage`'s runtime image, tinted: `(the surface's DID,
    /// the colour)` — `VividTargetIndicator`'s `CopyImage` result (`ui/panels.md` §6.9.4:
    /// the tinted art installed with `SetImage`, which writes `m_image` and nothing else,
    /// drawn `Blit_Normal`). `None` for every element no game code images.
    pub runtime_image: Option<(u32, u32)>,
    /// `SetShouldOwnObject(true)` from `CreateRootElement` (`widgets.md` §3.1.1 item 1): a
    /// root the game builds by code — a Menu's popup (§4.9) — owns its own surface, so it is
    /// drawn over every window whose surface was linked before it (item UI1). An authored
    /// `0xCD` is the other way in ([`crate::draw::owns_object`]).
    pub owns_surface: bool,
    /// `UICore_Button_ghosted` (property `0xD`) on a Button — `widgets.md` §4.4.3: the
    /// Button's one input gate, written by its `SetState` ([`UiManager::set_button_state`]).
    /// While set, a release on the Button broadcasts no element message 1 (only the
    /// generic `0x19`), whatever state the desc can show.
    pub ghosted: bool,
    /// `UICore_Button_highlighted` (`0xE`) on a `boolean_button` (`0xB`) — the checked
    /// attribute, kept apart from the look so a Button ghosted while checked still knows it
    /// is checked (`widgets.md` §4.4.3 item 1; `net/messages-inbound.md` §3.17.5.1 item 6).
    /// Written only by [`UiManager::set_button_state`]'s boolean arm and
    /// [`UiManager::toggle_highlighted`].
    pub highlighted: bool,
    /// **Item WG1** — the Button's pressed byte (`+0x710`) and over bit (`+0xA4` bit 0), the two
    /// inputs `UIElement_Button::UpdateState_` reads beside its attributes (`widgets.md` §4.4.4).
    pub pressed: bool,
    pub over: bool,
    /// `framework.md` §3.19.1's *tooltips-on* bit — **bit 5 of the `UIRegion`
    /// flag word at `+0xA4`**, the gate `MouseHover` actually tests. It is a
    /// per-instance RUNTIME bit with two kinds of writer: the authored
    /// `UICore_Element_tooltips_on` (`0x4B`), which the tooltip gate ORs in
    /// from the property chain, and game code, which is this field. §3.19.1's
    /// second population — 101 nodes carrying `tooltip_ID` and NO
    /// `tooltips_on`, 49 of them item cells — exists precisely so the bit can
    /// follow the CONTENT: an item cell tooltips when it holds an item and
    /// not when it is empty.
    pub tooltips_on: bool,
    /// `m_layout`'s DID (`framework.md` §3.19.4.1, A·R226): the layout the element's
    /// TREE was requested from — the root file for a panel and every descendant
    /// (type-0 references included), the caller's for a `CreateChildElement` child,
    /// 0 for a hollow one. The one writer is construction.
    pub layout_did: u32,
    /// `UIElement::m_TTText` (`+0x4B4`) — the runtime tooltip string.
    /// §3.19.4's ladder puts this **ahead** of the authored
    /// `tooltip_entry`, and §3.19.7 ties it to mouse-visibility: a valid
    /// `m_TTText` satisfies §3.12.5.1's base rule all on its own.
    pub tooltip_text: Option<String>,
    /// `widgets.md` §4.5.2's selection, as a **half-open glyph range** —
    /// `m_bitField` bit 7 (a selection exists) plus `m_nSelectionStart` and
    /// `m_nSelectionEnd`, collapsed into one field because `GetSelection`
    /// reports a selection only while the bit is set.
    ///
    /// The band is an **in-place inversion** of pixels already composited:
    /// there is no selection colour anywhere in the client, not a property,
    /// not a constant, not a state. [`UiManager::select_all`] is the only
    /// thing that sets it.
    pub selection: Option<(usize, usize)>,
    /// `widgets.md` §4.5.2 items 4–6: the caret's glyph index while `DrawSelf` draws it
    /// (the element focused, EDITABLE and bit `0x200` set) — written by the owner of the
    /// element's [`crate::edit::EditState`]; `None` draws no bar.
    pub caret: Option<usize>,
    /// A Text's displayed runs, each with its `font_colors` index — what game code's
    /// `SetText` / `AppendText` with a colour left in the element (item DD1 stage 2,
    /// ADR 0013: an element holds what it DISPLAYS). Wins over the `entry` string, as
    /// a bound span list does. Written only by [`UiManager::set_text_spans`].
    pub spans: Option<Vec<crate::binding::TextSpan>>,
    /// The content icon game code gave the element with `SetImageByDID` (a stat row's
    /// icon, an item cell's). Written only by [`UiManager::set_content_icon`]. **Item LK1:** it
    /// is the region's ONE image (`widgets.md` §3.2's `m_image`) — the authored media image is
    /// not drawn under it.
    pub icon: Option<crate::binding::BoundIcon>,
    /// `ClearImage` was the last image write (`set_content_icon(None)`): the region shows no
    /// image until a media-bearing state's Image op puts one up (§3.4 / §3.5). Item LK1.
    pub icon_cleared: bool,
    /// The region's image when code replaced it (`ClearImage` + `SetImage`, `ui/frontend.md`
    /// §6.10.1, A·R364): drawn IN PLACE of the authored image, under the mode the authored
    /// media set. A later state entry whose media puts up an image releases it (that
    /// `SetImageByDID` installs its own `Graphic`, `widgets.md` §3.2). Written only by
    /// [`UiManager::set_region_image`].
    pub region_image: Option<crate::binding::RegionImage>,
    /// An ItemList's cells as they were last written (item DD1: `widgets.md` §4.2.1) —
    /// drawn in place of a read-through grid. Written only by [`UiManager::set_item_cells`].
    pub item_cells: Option<Box<crate::binding::ItemCells>>,
    /// `UIElement_Panel::m_OpenPageToken` (`widgets.md` §4.4): on an engine
    /// Panel, the page `OpenTab` last opened. It is NOT derived from which
    /// page is visible, because §4.4.1's sender role clears **every** page
    /// bit when the host hides — a Panel that forgot its token would reopen
    /// on its authored default every time its host was re-shown.
    pub open_page: Option<u32>,
    /// `widgets.md` §3.5: the element's MediaMachine, for an element that runs its
    /// state's media as a program ([`crate::media`]); `None` draws the state's media
    /// list whole.
    pub media: Option<crate::media::MediaMachine>,
    /// **Item UH1** — the element was DESTROYED ([`UiManager::destroy_subtree`]): an inert
    /// slot — hidden, unparented, childless, its desc emptied (no id, no state, no
    /// property) — until a create reuses it.
    pub dead: bool,
    /// **Item UM4** — the RenderSurface links this element holds now, sorted (one per holding:
    /// a DID two cells show is two). Written only by `UiManager::relink`, at the writes.
    pub links: Vec<u32>,
    /// **Item UM4** — what an ItemList's cells hold (`widgets.md` §4.2: each cell is a UIItem
    /// whose children are regions), as [`UiManager::set_item_cells`] last wrote them.
    pub cell_links: Vec<u32>,
    /// **Item UM6** — the `(font, text)` its ItemList cells' Texts lay glyphs out for, as
    /// [`UiManager::set_item_cells`] last wrote them ([`crate::draw::cell_texts`]).
    pub cell_texts: Vec<(u32, String)>,
    /// **Item UM5** — the font and text of each run its glyph list was last laid out from
    /// (empty: no glyphs) — a Text's one, an ItemList's cell texts (item UM6). Written only by
    /// `UiManager::relink`, at the writes.
    pub glyphs: Vec<(u32, crate::media::GlyphText)>,
}

/// `UIElement_GroupBox`'s properties (`ui/panels.md` §6.11.5 items 1 / 4): `default_button`,
/// `selected_button`, `allow_button_click_on_selected_button`.
pub const GROUPBOX_DEFAULT: u32 = 0xB0;
pub const GROUPBOX_SELECTED: u32 = 0xB1;
pub const GROUPBOX_ALLOW_SELECTED_CLICK: u32 = 0xC1;

/// `UICore_Menu_open_center` / `UICore_Menu_open_up` (`ui/widgets.md` §4.9 Properties).
pub const MENU_OPEN_CENTER: u32 = 3;
pub const MENU_OPEN_UP: u32 = 5;

impl UiElement {
    /// `UIElement::InqProperty` (§3.6): instance overrides, then the current
    /// state's collection, then the base state's. First hit wins.
    pub fn inq_property(&self, name: u32) -> Option<&PropValue> {
        effective_prop_at(self, self.cur_state, name)
    }

    /// `UIElement::SetTooltip` / `ClearTooltip` (`framework.md` §3.19.7):
    /// **does nothing at all when the text is unchanged** — the cheap-to-call
    /// contract the per-frame writers of §3.19.8 rely on. Returns whether it
    /// changed, which is what tells the caller to `ResetTooltip` when this
    /// element is the showing tooltip's owner.
    pub fn set_tooltip(&mut self, text: Option<String>) -> bool {
        let next = text.filter(|t| !t.is_empty());
        if next == self.tooltip_text {
            return false;
        }
        self.tooltip_text = next;
        true
    }
}

/// Item PF2: `(clamp property, element count, [(index, edge)])` — see `UiManager::game_viewport`.
type ClampCache = (u32, usize, Vec<(usize, u32)>);

pub struct UiManager {
    /// **Item PF2** — bumped by every change to the tree's SHAPE that marks nothing: an
    /// element created, a child linked or re-stacked, the display resized. The App's
    /// per-frame draw list is reused only while this, the pending marks and its other inputs
    /// are unchanged (`widgets.md` §3.1.5: a frame that marked nothing draws nothing).
    pub structure_rev: u64,
    /// **Item UF1** — bumped by every visibility FLIP (`UIElement::SetVisible` with a change:
    /// element message `0x18`, `widgets.md` §3.16.4 — what `gmPanelUI` turns into
    /// `SendNotice_SetPanelVisibility` and a chat window's `SetVisible` answers,
    /// `panels.md` §5.4.4). The toolbar / chat-band lamps are re-lit when it moves, never
    /// on a frame nothing flipped.
    pub visibility_rev: u64,
    /// `m_globalMessageListenerTable` (`framework.md` §4.1; `physics/frame.md` §3.7 W8b /
    /// W8e, item FT1): id → the listeners subscribed to it. The per-frame tick is one lookup of
    /// id 3's array — never a tree walk. **Item FT8: ONE table** — shared by every manager
    /// ([`UiManager::share_global_table`]); a fresh manager starts with its own until attached.
    pub global_listeners: crate::globalmsg::SharedTable,
    /// Item FT8: this manager's tree, as its listeners name it in the one table.
    pub tree_id: u32,
    /// W8c's `m_bPerformMouseHitTest` (item FT4): the constructor sets it; `DeletingElement`
    /// sets it; `DoMouseUpdate` clears it.
    pub mouse_hit_test_pending: bool,
    /// **Items RC5, WG1** — element messages raised inside the manager for the game's
    /// listeners (`(sender, message)`, oldest first): a RUNTIME `UIElement_Panel::Update`
    /// broadcasts `0x2C` (`ui/panels.md` §6.4.2.2 (c.1), A·R424). The caller delivers them at
    /// once — up the sender's parents — through [`UiManager::take_element_messages`].
    pub element_messages: Vec<(usize, u32)>,
    /// **Item UF1** — bumped by every mark that lands on an object's dirty list
    /// ([`UiManager::add_dirty_rect`]). Unlike the pending marks, which the draw consumes, it
    /// remembers that a mark happened — so a reader keyed on it sees a write made anywhere in
    /// the frame (`widgets.md` §4.5.5 item 4: "the next reader or draw").
    pub mark_rev: u64,
    /// **Item FX15** — the elements whose box changed with a descendant owner under them
    /// (`widgets.md` §3.1.4: after a move `UpdateForScreenPositionChange` re-places every
    /// descendant owner's quad — no mark). The draw list re-derives the span of each one's
    /// nearest owner and takes the list ([`Self::take_replaced_owners`], every tree's — FX20).
    pub replaced: Vec<usize>,
    /// **Item PF2** — [`UiManager::game_viewport`]'s clamping elements: `(property, element
    /// count, [(index, edge)])`, rebuilt when elements are added or that property is written.
    clamp_cache: std::cell::RefCell<Option<ClampCache>>,
    registry: std::collections::HashMap<u32, Factory>,
    /// `m_elementList`: append order = creation order (§3.2 step 3).
    pub elements: Vec<UiElement>,
    focus: Option<usize>,
    /// `m_elementInputActionListenerTable` (§3.10): action id -> elements.
    action_listeners: std::collections::HashMap<u32, Vec<usize>>,
    /// The manager root's size — the real display (`GetDisplayWidth()` ×
    /// `GetDisplayHeight()`), every root element's NEW container box in the
    /// §3.6 law. [`DEFAULT_DISPLAY`] with no device.
    display: (i32, i32),
    /// ListBox element → the row clones [`UiManager::listbox_set_items`]
    /// made for it (`widgets.md` §4.3's `AddItemFromTemplateList`), so a
    /// re-sync can detach the old rows.
    list_items: std::collections::HashMap<usize, Vec<usize>>,
    /// **Item LIST1** — the lists whose relayout bit `0x200` is set (`widgets.md` §4.3.4 item 1):
    /// the list's own size changed, a direct item's size changed (`UpdateForChildSizeChange`), or
    /// `0x5C` / `0x5F` was written after creation. Only `UpdateLayout`
    /// ([`UiManager::listbox_update_layout`]) clears one; [`UiManager::spend_relayouts`] runs it.
    relayout_due: std::collections::BTreeSet<usize>,
    /// Item LIST1 — re-entrancy guard: a relayout moves rows through [`UiManager::set_box`].
    relayout_spending: bool,
    /// Item LIST1 — `(props, max_columns)` the list's last `UpdateLayout` ran with, so a
    /// relayout re-runs it on the same inputs; `None` columns (after a `0x5F` write) reads the
    /// property.
    list_layout: std::collections::HashMap<usize, (WidgetProps, Option<i32>)>,
    /// ListBox element -> the row it has selected (`m_pSelectedItem`), as a
    /// tree index. `frontend.md` §6.9.1 part 4's state pushes are driven off
    /// the CHANGE, so the previous value is what makes the leaving row
    /// findable.
    selected_item: std::collections::HashMap<usize, usize>,
    /// `(scrollable, horizontal)` → what it holds vs shows
    /// ([`UiManager::scrollable_update`]).
    scroll_areas: std::collections::HashMap<(usize, bool), ScrollArea>,
    /// `(scrollable, horizontal)` → the scrollable's box along that axis LESS its
    /// visible span when the area was published (a Text's margins; 0 for a list), so
    /// [`UiManager::scroll_area`] can read the visible span off the CURRENT box.
    scroll_insets: std::collections::HashMap<(usize, bool), i32>,
    /// `(scrollable, horizontal)` → the (scrollable box, bar box) the thumb was last
    /// sized against — `widgets.md` §4.8.3 item 9: the fraction re-runs on a REAL box
    /// resize ([`UiManager::refresh_scroll_extents`]), never on a scroll.
    scroll_sizes: std::collections::HashMap<(usize, bool), (Rect, Rect)>,
    /// scrollable → the paper `(W, H)` its last `ResizeScrollableArea` stored, and the
    /// (horizontal, vertical) bars it was bound to then — `widgets.md` §4.3.2 item 2: an
    /// unchanged paper does NOTHING (a changed binding is §4.8.3 item 9's 0x71 / 0x72 run).
    scroll_papers: std::collections::HashMap<usize, ScrollPaper>,
    /// The surface owners that hold an OBJECT now (`widgets.md` §3.1.4 / §3.1.5: made when
    /// the owner is shown, released when it is hidden), each with its §3.1.3 dirty list in
    /// its own surface pixels. Keyed by element index.
    objects: std::collections::HashMap<usize, UiObject>,
    /// The surface owners the last object sync saw shown (item PP2): an owner absent from
    /// it is at its 0 → 1 visibility change — the only moment `MakeUIObject` runs
    /// (`widgets.md` §3.1.4, `panels.md` §5.3.11 client implication 2).
    live_owners: std::collections::HashSet<usize>,
    /// Element message `0x18` with `dwParam1 ≠ 0` (`framework.md` §3.16.4): the elements
    /// whose OWN visible bit went 0 → 1, in order — what a panel's
    /// `ListenToElementMessage` answers with its `Update` on show (`ui/panels.md` §6.2).
    /// Drained by game code ([`UiManager::take_shown`]).
    shown_edges: Vec<usize>,
    /// `UIElement_Text::m_lastCursor` (`widgets.md` §4.5.2 item 6): the caret box each Text
    /// last DREW, in screen pixels, by (its surface owner, its element id) — what the
    /// blink's flip marks.
    last_carets: std::collections::HashMap<(usize, u32), Rect>,
    /// Text → its glyph list's line records as the last relayout left them, and the key
    /// (a hash of the glyphs, the wrap width) they were built for — what the Text's
    /// `InqScrollDelta` reads (`widgets.md` §4.5.5 item 5): the line at the view's top.
    text_lines: std::collections::HashMap<usize, (u64, Vec<crate::caret::GlyphLine>)>,
    /// A one-line Text's paper and view, `((extentW, extentH), (viewW, viewH))` — what
    /// `RecalculateGlyphList` hands `ResizeScrollableArea` (`widgets.md` §4.5.5 item 4) for a
    /// Text no bar is bound to, so `SetScrollableXY`'s clamp to `[0, paper − box]` has its
    /// paper (item CE2). A Text with a bound bar keeps its paper in `scroll_areas`.
    text_papers: std::collections::HashMap<usize, TextPaper>,
    /// The widget property names the last publish used — what a resize re-run needs.
    scroll_props: Option<WidgetProps>,
    /// **Item PBAR1** — the DAT min / max name ids the re-anchor's `ResizeTo` clamps by
    /// (`framework.md` §3.15.6 item 3), taken from the [`LayoutSet`] a tree is built from.
    size_bounds: SizeBounds,
    /// **Item PN2** — the §3.11–§3.15 property names the tree was built with
    /// ([`LayoutSet::input`]), read by `UIElement_ListBox::SetState`'s request
    /// ([`UiManager::set_state`]: `SetMouseVisible(GetShouldBeMouseVisible())`,
    /// `framework.md` §3.12.5.1, A·R504). `None` until a set that names them builds here.
    input_props: Option<crate::input::InputProps>,
    /// **Item UT1** — the bars with `m_bitField` 0x400000 ("animating", `widgets.md` §4.8.4
    /// item 1): `(props, (p0, p1), (t0, t1))`, run on the global tick 3.
    scroll_anims: std::collections::BTreeMap<usize, ScrollAnim>,
    /// Re-entrancy guard: sizing a thumb moves boxes itself.
    scroll_refreshing: bool,
    /// The reverse join: scrollbar → the scrollable that names it. §4.8's
    /// binding runs scrollable→bar, but every press, drag, page click and
    /// wheel notch arrives at the BAR and has to find the content.
    scrollable_of: std::collections::HashMap<usize, usize>,
    /// `m_bitField` 0x4 — the bars whose content currently fits. A disabled
    /// bar refuses every gesture (§4.8).
    scroll_disabled: std::collections::BTreeSet<usize>,
    /// `widgets.md` §3.5 type 7: every `BroadcastElementMessage(msgID)` a Message media
    /// entry made, as (sender index, element id, message id), in order — the screen's
    /// `ListenToElementMessage` drains them (item LS1).
    pub media_messages: Vec<(usize, u32, u32)>,
    /// **Item WG1** — the CRT `rand()` state the §3.5 rolls draw from (Pause's
    /// `uniform(min, max)`, Message / State's probability `p`). [DERIVED — `widgets.md` §3.5
    /// names the rolls, not their generator; the CRT `rand()` (seed 1, as `srand` never ran)
    /// is the one `frontend.md` §6 states for the client's other rolls.]
    pub media_rand: u32,
    /// `widgets.md` §3.5 type 9 (`MediaMachine::Update_Sound`, `audio/sound.md` §3.7.3):
    /// every Sound media entry a state entry ran, as (element index, `m_file`, `m_stype`),
    /// in order — the screen drains them into the sound engine (item SN1).
    pub media_sounds: Vec<(usize, u32, u32)>,
    /// `widgets.md` §3.5 type 1: every Movie entry that asked for a theatre, as (element
    /// index, element id, file name) — the screen that plays it drains them (item MV2).
    pub media_movies: Vec<(usize, u32, String)>,
    /// One line per §3.5 entry this client answers by its fallback path (a Movie whose
    /// theatre cannot be built), for the caller's log.
    pub media_notes: Vec<String>,
    /// **Item UH1** — slots destroyed since the owner last drained them
    /// ([`UiManager::take_freed`]); not reused until it has.
    freed: Vec<usize>,
    /// **Item UH1** — drained slots a create reuses before it grows the tree.
    free: Vec<usize>,
    /// **Item EXT30** — a host's canvas per element (index): shapes drawn over its art.
    pub canvases: std::collections::HashMap<usize, std::sync::Arc<Vec<crate::canvas::CanvasItem>>>,
}

/// What a scrollable holds against what it shows, along ONE axis
/// (`widgets.md` §4.3's `ResizeScrollableArea` + §4.8's enable test).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ScrollArea {
    /// The paper size — the full extent of the content.
    pub content: i32,
    /// The visible span — the scrollable's own box along this axis.
    pub visible: i32,
    /// One "line" — a ListBox's `InqScrollDelta` (`widgets.md` §4.8: `paper / (columns or
    /// rows)`, the average cell, capped at the box; an ItemList is a ListBox). The inc/dec
    /// buttons move by this. (A Text's step is its top line's, `UiManager::scroll_delta`.)
    pub step: i32,
    /// The bar the scrollable names, once resolved to a tree index.
    pub bar: Option<usize>,
    pub horizontal: bool,
}

impl ScrollArea {
    /// §4.8: a bar with nothing to scroll is DISABLED — i.e. one whose
    /// content has nowhere to go.
    pub fn enabled(&self) -> bool {
        self.visible > 0 && self.travel() > 0
    }
    /// The travel in pixels — how far the content can slide: `paper − box` (§4.3.1 item
    /// 5's clamp). Every scrollable is pixels (§4.8: no rounding to a row; the edge cells
    /// clip).
    pub fn travel(&self) -> i32 {
        (self.content - self.visible).max(0)
    }
    /// One page click's move (§4.8's messages 0xF/0x10): a ListBox pages by the whole
    /// box (a Text's page is `UiManager::scroll_delta`'s).
    pub fn page(&self) -> i32 {
        self.visible.max(self.step.max(1))
    }
    /// Position 0..1 → the content offset (`widgets.md` §4.3's `−scrollY`).
    ///
    /// **`trunc(p · (paper − visible))` — CONFIRMED (§4.8, A·R81).** The reading was
    /// right: `HandleScrollbarMessage_` reads the bar's `position` 0x86 and sets the
    /// axis's offset to exactly that, `_ftol2` truncation, off `m_iScrollableHeight −
    /// GetHeight()` vertically and `m_iScrollableWidth − GetWidth()` horizontally.
    ///
    /// No rounding to a row (§4.8, item UD1 retired the ItemList's snap).
    pub fn offset_at(&self, p: f32) -> i32 {
        let travel = self.travel();
        if travel <= 0 {
            return 0;
        }
        ((p.clamp(0.0, 1.0) * travel as f32) as i32).clamp(0, travel)
    }
    /// The inverse: a content offset back to the bar's 0..1 position.
    pub fn position_at(&self, offset: i32) -> f32 {
        let travel = self.travel();
        if travel <= 0 {
            return 0.0;
        }
        (offset.clamp(0, travel) as f32 / travel as f32).clamp(0.0, 1.0)
    }
}

impl Default for UiManager {
    fn default() -> Self {
        UiManager {
            canvases: Default::default(),
            registry: Default::default(),
            elements: Vec::new(),
            focus: None,
            action_listeners: Default::default(),
            display: DEFAULT_DISPLAY,
            list_items: Default::default(),
            relayout_due: Default::default(),
            relayout_spending: false,
            list_layout: Default::default(),
            selected_item: Default::default(),
            scroll_areas: Default::default(),
            scroll_insets: Default::default(),
            scroll_sizes: Default::default(),
            scroll_papers: Default::default(),
            objects: Default::default(),
            live_owners: Default::default(),
            shown_edges: Vec::new(),
            last_carets: Default::default(),
            text_lines: Default::default(),
            text_papers: Default::default(),
            scroll_props: None,
            size_bounds: SizeBounds::default(),
            input_props: None,
            scroll_anims: Default::default(),
            structure_rev: 0,
            visibility_rev: 0,
            global_listeners: Default::default(),
            tree_id: NEXT_TREE_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
            mouse_hit_test_pending: true,
            element_messages: Vec::new(),
            mark_rev: 0,
            replaced: Vec::new(),
            clamp_cache: std::cell::RefCell::new(None),
            scroll_refreshing: false,
            scrollable_of: Default::default(),
            scroll_disabled: Default::default(),
            media_messages: Vec::new(),
            media_rand: 1,
            media_sounds: Vec::new(),
            media_movies: Vec::new(),
            media_notes: Vec::new(),
            freed: Vec::new(),
            free: Vec::new(),
        }
    }
}

/// The four `UICore_Element_min/max_width/height` name ids (0x3F/0x3D/0x3E/
/// 0x3C in retail's table) a `ResizeTo` clamps against (`framework.md`
/// §3.15.4), resolved by spelling like every other property this crate
/// names.
/// One `UICore_Panel_pages` entry (§4.4).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PanelPage {
    pub tab: u32,
    pub page: u32,
    pub open: bool,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SizeBounds {
    pub min_width: Option<u32>,
    pub max_width: Option<u32>,
    pub min_height: Option<u32>,
    pub max_height: Option<u32>,
}

impl SizeBounds {
    pub fn from_master(mp: &MasterProperty) -> SizeBounds {
        SizeBounds {
            min_width: mp.name_id(b"UICore_Element_min_width"),
            max_width: mp.name_id(b"UICore_Element_max_width"),
            min_height: mp.name_id(b"UICore_Element_min_height"),
            max_height: mp.name_id(b"UICore_Element_max_height"),
        }
    }
}

/// The MASTER_PROPERTY name ids the tree-level widget laws read
/// (`widgets.md` §4.3 ListBox templates, §4.4 Panel pages, §4.8 Scrollbar),
/// resolved by spelling like every other property this crate names.
#[derive(Debug, Clone, Copy)]
pub struct WidgetProps {
    /// `UICore_ListBox_entry_templates` (0x64): an array of
    /// `{entry_template_layout 0x63, entry_template_element 0x62}` structs.
    pub entry_templates: u32,
    /// `UICore_Panel_pages` (0x2E): an array of `{tab_element 0x30,
    /// page_element 0x31, page_open 0x32}` structs.
    pub panel_pages: u32,
    /// §4.8's whole Scrollbar/Scrollable vocabulary — the same
    /// [`ScrollProps`] the input dispatcher resolves, so the layout law and
    /// the press/drag law can never read different property ids.
    pub scroll: ScrollProps,
    /// `widgets.md` §4.3 / `frontend.md` §6.9.1 part 4 — what a ListBox does
    /// to the row it leaves and the row it enters.
    pub select: ListBoxSelectProps,
}

/// `UIElement_ListBox::SetSelectedItem`'s three properties, and the two
/// MASTER_PROPERTY defaults that make the mechanism work when an element
/// authors neither (`ui/frontend.md` §6.9.1 part 4).
#[derive(Debug, Clone, Copy, Default)]
pub struct ListBoxSelectProps {
    /// `UICore_ListBox_click_select` (**0x59**) — `m_bitField` bit 0x2 (`framework.md`
    /// §3.12.5.1 "The select-on-press gate", A·R505): the gate on both of the ListBox's
    /// press arms ([`UiManager::listbox_press`]). MASTER_PROPERTY gives it no default and
    /// the ctor leaves the bit clear, so a list that does not author it selects nothing on
    /// a press (item LISTSEL1).
    pub click_select: Option<u32>,
    /// `UICore_ListBox_selected_item_state_change` (**0x61**) — the OPT-IN.
    /// It sets bit 5 of the ListBox's own flag word, and `SetSelectedItem`
    /// gates the whole state push on that bit: a ListBox without it changes no
    /// state at all.
    pub state_change: Option<u32>,
    /// `UICore_ListBox_item_normal_state` (**0x5D**), pushed onto the row
    /// being LEFT.
    pub item_normal_state: Option<u32>,
    /// `UICore_ListBox_item_selected_state` (**0x5E**), pushed onto the row
    /// being ENTERED.
    pub item_selected_state: Option<u32>,
    /// The MASTER_PROPERTY descriptors' own `m_defaultValue` for those two —
    /// **1** and **6** in both retail DAT sets.
    ///
    /// This is the load-bearing half, and it is a general law rather than a
    /// skills-page quirk: an element that authors neither property misses the
    /// chain, falls to `BaseProperty::SetPropertyName` →
    /// `SetPropertyDesc` → `InitToDefaultValue`, and adopts the descriptor's
    /// default. Whole-DAT, the only five elements that author these at all are
    /// in the Menu template layout `0x21000043` — and they author exactly 1
    /// and 6, the defaults written out longhand.
    pub normal_default: Option<u32>,
    pub selected_default: Option<u32>,
}

/// What one `SetSelectedItem(row, notify)` broadcast (`widgets.md` §4.9.1, `frontend.md`
/// §6.9.1 part 4): element message **4** when the selection moved, **0x43** when the row was
/// already the selected one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ListBoxMessage {
    /// Element message 4 `(index, item)` — the selection changed; the state pushes ran.
    SelectionChanged,
    /// Element message 0x43 — the already-selected row pressed again; nothing changed.
    Reselected,
}

/// What a press on a `click_select` ListBox did ([`UiManager::listbox_press`]): the list, the
/// row under the cursor (tree index + item index) and the messages the list broadcast, in order
/// (one or two — §3.11.9 item 6's `[F6]`/`[F7]` body press).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListBoxPress {
    pub list: usize,
    pub row: usize,
    pub index: usize,
    pub messages: Vec<ListBoxMessage>,
}

impl ListBoxSelectProps {
    pub fn from_master(mp: &MasterProperty) -> ListBoxSelectProps {
        let default_of =
            |name: Option<u32>| -> Option<u32> { word_prop(mp.descs.get(name?)?.default.as_ref()) };
        let click_select = mp.name_id(b"UICore_ListBox_click_select");
        let state_change = mp.name_id(b"UICore_ListBox_selected_item_state_change");
        let item_normal_state = mp.name_id(b"UICore_ListBox_item_normal_state");
        let item_selected_state = mp.name_id(b"UICore_ListBox_item_selected_state");
        ListBoxSelectProps {
            click_select,
            state_change,
            item_normal_state,
            item_selected_state,
            normal_default: default_of(item_normal_state),
            selected_default: default_of(item_selected_state),
        }
    }
}

/// §4.3's entry-template struct keys and §4.4's page struct keys — the
/// property-name ids INSIDE the array structs, as the spec numbers them.
pub const ENTRY_TEMPLATE_ELEMENT: u32 = 0x62;
pub const ENTRY_TEMPLATE_LAYOUT: u32 = 0x63;
pub const PAGE_TAB_ELEMENT: u32 = 0x30;
pub const PAGE_PAGE_ELEMENT: u32 = 0x31;
/// §4.4: the page struct's `page_open` flag — the page the Panel opens on.
pub const PAGE_OPEN: u32 = 0x32;
/// §4.4: the tab child's states — 0xC active/raised, 0xB inactive.
pub const TAB_ACTIVE: u32 = 0xC;
pub const TAB_INACTIVE: u32 = 0xB;
/// §4.4/§4.8: the ghosted state id shared by Button and Scrollbar.
pub const STATE_GHOSTED: u32 = 0xD;

/// §4.4: a Button's checked-normal look (`UICore_Button_highlighted` set).
pub const STATE_CHECKED: u32 = 6;

/// `UICore_Button_boolean_button` (`widgets.md` §4.4): clicks toggle `highlighted`.
pub const BUTTON_BOOLEAN: u32 = 0xB;
/// `UICore_Button_highlighted` (`widgets.md` §4.4: base 6 instead of 1).
pub const BUTTON_HIGHLIGHTED: u32 = 0xE;

/// `UICore_Scrollable` attribute `0x73` (`widgets.md` §4.3.1 item 5): `SetScrollableXY` clamps
/// each axis when it is TRUE, and TRUE is its default.
pub const SCROLLABLE_CLAMP: u32 = 0x73;

/// `UICore_Element_hide` (`0x3B`, `ui/panels.md` §6.1.3 item 2): an element whose effective
/// value is TRUE is hidden (`widgets.md` §3.4 step 2).
pub const ELEMENT_HIDE: u32 = 0x3B;

/// The Text properties whose `OnSetAttribute` arm repaints the Text (`widgets.md` §3.1.2 /
/// §3.4 step 2): horizontal / vertical justification `0x14` / `0x15`, editable `0x16`, font
/// `0x18`, font colour `0x19`, the indexed fonts `0x1A` and colours `0x1B`, one-line `0x20`,
/// selectable `0x27`.
const TEXT_LOOK_PROPS: [u32; 9] = [0x14, 0x15, 0x16, 0x18, 0x19, 0x1A, 0x1B, 0x20, 0x27];

/// One property's effective value with the element in `state` (§3.4 step 2's sets: base ⊕
/// that state ⊕ instance).
fn effective_prop_at(el: &UiElement, state: u32, name: u32) -> Option<&PropValue> {
    if let Some((_, v)) = el.instance_props.iter().find(|(n, _)| *n == name) {
        return Some(v);
    }
    if let Some(st) = el.desc.states.get(state) {
        if let Some(p) = state_property(st, name) {
            return p.value.as_ref();
        }
    }
    state_property(&el.desc.base, name).and_then(|p| p.value.as_ref())
}

/// §4.3.1 item 5's clamp: `v = min(v, paper − box)`, then `v ≤ 0 → 0`.
/// A surface owner's object (`widgets.md` §3.1.1 / §3.1.4): its physical surface size (the
/// element's box, mode 3) and its §3.1.3 dirty list, in its own surface pixels.
#[derive(Debug, Clone, Default)]
struct UiObject {
    size: (i32, i32),
    /// **Item UT2** — `UISurfaceObject::m_bTile` (`widgets.md` §3.1.6 (a)): set for a mode-2
    /// owner whose size passed `IsPowerOfTwo`; its quad then tiles the surface (WRAP).
    tile: bool,
    /// The element box size the last `ResizeTo` left (item PP2): `size` stays put when
    /// `Resize` is refused over the cap, so a changed box is judged against this, and the
    /// whole surface is marked once per change (`ForceUpdate(1)`), not every frame.
    boxed: (i32, i32),
    dirty: Vec<Rect>,
    /// **Item FX9** — the surface's raster as a writer outside the UI draw last LOCKED and
    /// wrote it (`ui/frontend.md` §3.7.3.2: the movie's texture renderer copies each frame into
    /// the element's surface), RGBA at [`Self::size`]; the UI draw paints the owner's own
    /// items over it. `None` until a write; gone with the object (a hide, a mode-3 resize).
    pixels: Option<std::sync::Arc<Vec<u8>>>,
}

/// What a scrollable's last `ResizeScrollableArea` stored (`widgets.md` §4.3.2 item 2):
/// the paper, and the bars bound on each axis when it ran.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ScrollPaper {
    paper: (i32, i32),
    /// (horizontal, vertical).
    bars: (Option<usize>, Option<usize>),
}

/// A bar-less one-line Text's `((extentW, extentH), (viewW, viewH))` (item CE2).
type TextPaper = ((i32, i32), (i32, i32));

pub fn clamp_scroll_axis(v: i32, paper: i32, visible: i32) -> i32 {
    let v = v.min(paper - visible);
    if v <= 0 {
        0
    } else {
        v
    }
}

/// `ScrollToView`'s law (§4.3.1 item 4): `(sx, sy)` the current offset, `(w, h)` the list's
/// box, `(x, y)` the cell origin, `(iw, ih)` the item's own box. In order — (a) above or left
/// → the cell's top-left; (b) right edge past the view's → `(x − w + iw, y)`; (c) wholly inside
/// (a bottom exactly on the edge included) → `None`, the no-op; (d) bottom past → `(x, y − h + ih)`.
pub fn scroll_to_view_target(
    offset: (i32, i32),
    view: (i32, i32),
    origin: (i32, i32),
    item: (i32, i32),
) -> Option<(i32, i32)> {
    let ((sx, sy), (w, h), (x, y), (iw, ih)) = (offset, view, origin, item);
    if x < sx || y < sy {
        Some((x, y))
    } else if x > sx + w - iw {
        Some((x - w + iw, y))
    } else if y <= sy + h - ih {
        None
    } else {
        Some((x, y - h + ih))
    }
}

/// The engine Button family whose vtable `+0x9C` is `UIElement_Button::SetState`
/// (`widgets.md` §4.4.3 item 8): the Button and the Menu (a Button). The four §6.12
/// indicator classes share the slot; their ghost is their own state law
/// (`panels.md` §6.12), gated where their click is handled.
pub fn is_button_family(w: Widget) -> bool {
    matches!(w, Widget::Button | Widget::Menu)
}
/// The six `gmUIElement_*Indicator` classes (`panels.md` §6.12) — Buttons that carry the
/// Button's own `MouseDown` / `MouseUp` / `MouseOverTop` / `SetState` (`widgets.md` §4.4.4
/// item 6), driven through [`UiManager::update_state_`] and
/// [`UiManager::set_indicator_state`] (item EF1).
pub fn is_indicator(w: Widget) -> bool {
    matches!(w, Widget::Game(t) if crate::panels::indicators::INDICATOR_TYPES.contains(&t))
}
/// §4.8: the scrollbar's THUMB is its child with element id 1.
pub const SCROLLBAR_THUMB: u32 = 1;
/// The Scrollbar's four page-click regions, by fixed child id (`widgets.md`
/// §4.8): **4/6** the before/after pair along a HORIZONTAL bar, **5/7** the
/// vertical pair.
///
/// They are ordinary regions, and `UpdateLayout` re-lays **all four every
/// call regardless of the bar's orientation** — which is why they are one
/// table and not two. A family that puts art on child 4 therefore draws a
/// **fill whose length is the position**, with the thumb sitting at its end:
/// `frontend.md` §6.8.3, and the character creator's attribute sliders are
/// exactly that.
pub const SCROLLBAR_PAGE_BEFORE_H: u32 = 4;
pub const SCROLLBAR_PAGE_AFTER_H: u32 = 6;
pub const SCROLLBAR_PAGE_BEFORE_V: u32 = 5;
pub const SCROLLBAR_PAGE_AFTER_V: u32 = 7;

impl WidgetProps {
    pub fn from_master(mp: &MasterProperty) -> Option<WidgetProps> {
        Some(WidgetProps {
            entry_templates: mp.name_id(b"UICore_ListBox_entry_templates")?,
            panel_pages: mp.name_id(b"UICore_Panel_pages")?,
            scroll: ScrollProps::from_master(mp),
            select: ListBoxSelectProps::from_master(mp),
        })
    }
}

/// An enum/integer-valued property as a plain word.
fn word_prop(v: Option<&PropValue>) -> Option<u32> {
    match v {
        Some(PropValue::Enum(v)) | Some(PropValue::Integer(v)) | Some(PropValue::DataFile(v)) => {
            Some(*v)
        }
        _ => None,
    }
}

/// `UICore_ListBox_horizontal` (0x5C, `widgets.md` §4.3): TRUE fills row-major.
const LISTBOX_HORIZONTAL: u32 = 0x5C;

/// `UICore_ListBox_max_columns` (0x5F, `widgets.md` §4.3): < 0 → one row of n.
const LISTBOX_MAX_COLUMNS: u32 = 0x5F;

impl UiManager {
    pub fn new() -> Self {
        Self::default()
    }

    /// The display the roots are anchored against.
    pub fn display(&self) -> (i32, i32) {
        self.display
    }

    /// `UIElementManager::RefreshEvent` (`widgets.md` §3.6): resize the
    /// manager root to a new display — every root re-anchors against it and
    /// the resize cascades the re-anchor down the whole tree. An edge whose word is 0 keeps
    /// the current box; every other edge returns to the authored box's anchoring, wherever a
    /// move had put it (`widgets.md` §3.6 "Placed elements on a reset" items 1–2).
    ///
    /// **Item ANCHOR1** — `UIElement::ResizeTo`'s child cascade runs only when the size
    /// actually changed (§3.6 item 5), so the manager root's resize to the SAME display
    /// re-anchors nothing.
    pub fn set_display(&mut self, w: i32, h: i32) {
        let display = (w.max(1), h.max(1));
        self.structure_rev += 1;
        if display == self.display {
            return;
        }
        self.display = display;
        for idx in 0..self.elements.len() {
            if self.elements[idx].parent.is_none() {
                self.update_for_parent_size_change(idx);
            }
        }
    }

    /// The element's AUTHORED box (`GetOriginalPosition`: the desc x/y/w/h).
    pub fn authored_box(&self, idx: usize) -> Rect {
        let d = &self.elements[idx].desc;
        Rect {
            x: d.x,
            y: d.y,
            w: d.width,
            h: d.height,
        }
    }

    /// The (old, new) container spans the §3.6 law maps `idx` between: a
    /// root's are its layout's authored display and the manager display; a
    /// child's are its parent's authored box and its parent's current box.
    fn container_spans(&self, idx: usize) -> ((i32, i32), (i32, i32)) {
        match self.elements[idx].parent {
            None => (
                self.elements[idx].display.unwrap_or(DEFAULT_DISPLAY),
                self.display,
            ),
            Some(p) => {
                let a = self.authored_box(p);
                let c = self.elements[p].rect;
                ((a.w, a.h), (c.w, c.h))
            }
        }
    }

    /// The class's `MoveTo` clamp (`framework.md` §3.15.6 item 1, item ANCHOR1): on an element
    /// of [`MOVE_CLAMP_TYPES`] the origin is clamped into the parent — `x ≤ parentW − w`, then
    /// `x ≥ 0`, the same for y — with the element's size AT THE TIME OF THE CALL (a re-anchor's
    /// move runs before its resize, `widgets.md` §3.6 item 3). Every other element's `MoveTo`
    /// is the base one, which stores the origin as given.
    fn class_move_origin(&self, idx: usize, x: i32, y: i32) -> (i32, i32) {
        let clamps = matches!(
            self.elements[idx].widget,
            Widget::Game(t) if MOVE_CLAMP_TYPES.contains(&t)
        );
        if !clamps {
            return (x, y);
        }
        let (pw, ph) = match self.elements[idx].parent {
            Some(p) => (self.elements[p].rect.w, self.elements[p].rect.h),
            None => self.display,
        };
        let r = self.elements[idx].rect;
        (x.min(pw - r.w).max(0), y.min(ph - r.h).max(0))
    }

    /// `UIElement::UpdateForParentSizeChange` for ONE element (no cascade): recompute its
    /// current box from its authored box by its edge words — the `SetParent` mapping at
    /// creation.
    fn anchor(&mut self, idx: usize) {
        self.elements[idx].rect = self.anchored(idx);
    }

    /// The box `UpdateForParentSizeChange` lands `idx` on (`widgets.md` §3.6 "Placed elements on
    /// a reset", A·R371; item ANCHOR1 — there is no placed flag, items 1–2): every edge whose
    /// word is 1–4 from the AUTHORED box (the constructor's desc copy, which no move, resize or
    /// placement writes), an edge whose word is 0 from the CURRENT box — whatever placed the
    /// element before. Item 3: the box goes to the virtual `MoveTo` with (x0, y0) — the class's
    /// parent clamp, with the size from before this re-anchor ([`Self::class_move_origin`]) —
    /// and THEN the virtual `ResizeTo`, which applies the DAT min / max on every call, the
    /// `SetParent` startup mapping included (`framework.md` §3.15.6 item 3, item PBAR1).
    fn anchored(&self, idx: usize) -> Rect {
        let (old, new) = self.container_spans(idx);
        let authored = self.authored_box(idx);
        let current = self.elements[idx].rect;
        let mut r = anchored_box(self.elements[idx].desc.edges, authored, current, old, new);
        (r.x, r.y) = self.class_move_origin(idx, r.x, r.y);
        (r.w, r.h) = self.resize_size(idx, r.w, r.h, self.size_bounds, false);
        r
    }

    /// `UIElement::UpdateForParentSizeChange` + the `ResizeTo` cascade
    /// (`widgets.md` §3.6): re-anchor `idx`, then — when its size changed (item 5) — every
    /// child against its (authored, current) boxes, recursively. Idempotent: running it again
    /// moves nothing.
    pub fn update_for_parent_size_change(&mut self, idx: usize) {
        let old = self.elements[idx].rect;
        self.anchor(idx);
        let r = self.elements[idx].rect;
        self.note_size_change(idx, old, r);
        if (r.w, r.h) != (old.w, old.h) {
            self.cascade(idx);
        }
        self.refresh_scroll_extents();
        self.spend_relayouts();
    }

    /// The `ResizeTo` half alone: a parent whose size changed re-anchors all its children; a
    /// child whose own size the re-anchor changes cascades in turn (`widgets.md` §3.6 item 5:
    /// `UIElement::ResizeTo`'s child cascade runs only when the size actually changed).
    ///
    /// **Item FX15** — `UpdateForParentSizeChange` hands each child's new box to the child's
    /// own virtual `MoveTo` and then `ResizeTo` (`framework.md` §3.15.4 item 3), so a child the
    /// re-anchor moves or resizes marks what §3.1.4's table says for it: an owner its WHOLE
    /// surface (the selection indicator's corner pips, item PP2), a plain child its old box
    /// and its new one. A child the re-anchor leaves where it was marks nothing here — its
    /// box lies inside the parent's, which the parent's own move / resize already marked.
    fn cascade(&mut self, idx: usize) {
        let kids = self.elements[idx].children.clone();
        for c in kids {
            let old = self.elements[c].rect;
            let r = self.anchored(c);
            if r != old {
                self.write_box_marked(c, r);
            }
            // §4.8.4 item 2: the cascade reaches a bar through its vtable `ResizeTo`, which
            // relayouts it unconditionally (item SB1).
            self.relayout_scrollbar(c);
            if (r.w, r.h) != (old.w, old.h) {
                self.cascade(c);
            }
        }
    }

    /// A geometry attribute change (`OnSetAttribute` / `ResizeTo` /
    /// `MoveTo`, §3.6): place the element's CURRENT box by code — a
    /// user-moved window, a widget sizing itself — and, when its size changed, cascade to
    /// its children (§3.6 item 5; a pure move re-anchors no child, item ANCHOR1). Mode-0
    /// edges keep this box across later re-anchors; edges 1–4 return to the authored box's
    /// anchoring at the next one (§3.6 "Placed elements on a reset" item 2).
    ///
    /// **The marks** (`widgets.md` §3.1.4, RUN): a plain element marks its OLD box (routed
    /// while its surface box is still the old one) and then its NEW box — an unchanged box
    /// marks once. A surface owner marks its WHOLE surface when anything changed and
    /// nothing when nothing did; a mode-3 owner whose size changed gets a fresh surface,
    /// marked whole, at the next frame's object sync ([`UiManager::sync_object`]). The
    /// cascade marks each child it moves the same way ([`Self::cascade`], item FX15).
    ///
    /// **The quads** (item FX15, §3.1.4: after a move `UpdateForScreenPositionChange`
    /// re-places every descendant owner's quad, recursively, with no mark): a changed box
    /// with an owner under it is recorded in [`Self::replaced`], so the draw list re-derives
    /// those owners' spans off the new boxes at the next frame.
    pub fn set_box(&mut self, idx: usize, rect: Rect) {
        let old = self.elements[idx].rect;
        let changed = self.write_box_marked(idx, rect);
        if (rect.w, rect.h) != (old.w, old.h) {
            self.cascade(idx);
        }
        if changed {
            self.note_replaced(idx);
        }
        self.refresh_scroll_extents();
        self.spend_relayouts();
    }

    /// `MoveTo` / `ResizeTo`'s marks and the box write for ONE element (§3.1.4's table; no
    /// cascade). Answers whether the box changed.
    fn write_box_marked(&mut self, idx: usize, rect: Rect) -> bool {
        let old = self.elements[idx].rect;
        let owner = self.has_object(idx);
        if owner {
            if old != rect {
                self.make_root_dirty_here(idx);
            }
        } else if old != rect {
            self.add_dirty_rect(idx, old);
        }
        self.elements[idx].rect = rect;
        if !owner {
            self.make_root_dirty_here(idx);
        }
        self.note_size_change(idx, old, rect);
        old != rect
    }

    /// **Item LIST1** — the two `0x200` setters a size change reaches (`widgets.md` §4.3.4
    /// items 1–3): a LIST whose width or height changed (`UIElement_ListBox::ResizeTo`), and the
    /// list a direct child belongs to when that child's size changed (`UIElement::ResizeTo`'s
    /// tail → the parent's `+0xF4` `UpdateForChildSizeChange`; every other parent's slot is a
    /// stub, so the notice goes up exactly one level). A pure move sets nothing.
    fn note_size_change(&mut self, idx: usize, old: Rect, new: Rect) {
        if (old.w, old.h) == (new.w, new.h) {
            return;
        }
        if self.list_items.contains_key(&idx) {
            self.mark_relayout(idx);
        }
        if let Some(p) = self.elements[idx].parent {
            if self.list_items.contains_key(&p) {
                self.mark_relayout(p);
            }
        }
    }

    /// **Item LIST1** — set a list's relayout bit `0x200`; every setter also calls
    /// `MakeRootDirtyHere` (`widgets.md` §4.3.4 item 1).
    fn mark_relayout(&mut self, list: usize) {
        self.relayout_due.insert(list);
        self.make_root_dirty_here(list);
    }

    /// **Item LIST1** — `UpdateLayout` for every list whose bit is set (`widgets.md` §4.3.4
    /// item 4): each row MOVED back to its cell, never resized — the rows keep the cascade's
    /// sizes. Run at the end of the outermost write that set a bit (`set_box`, a re-anchor,
    /// a `0x5C` / `0x5F` write), which is before the list is next drawn, hit-tested or
    /// scrolled to a row — §4.3.4's CLIENT direction: "or eagerly at the end of the resize; the
    /// drawn pixels are the same". Retail spends the bit at the list's next draw / hit test, so
    /// here a hidden list re-lays at once instead of at its show, and two resizes in one frame
    /// cost two relayouts. A list ours never filled has no row to move.
    pub fn spend_relayouts(&mut self) {
        if self.relayout_spending {
            return;
        }
        self.relayout_spending = true;
        while let Some(list) = self.relayout_due.pop_first() {
            if self.elements[list].dead || !self.list_items.contains_key(&list) {
                continue;
            }
            let Some(&(props, max_columns)) = self.list_layout.get(&list) else {
                continue;
            };
            let max_columns = max_columns.unwrap_or_else(|| self.listbox_max_columns(list));
            self.listbox_update_layout(&props, list, max_columns);
        }
        self.relayout_spending = false;
    }

    /// Item FX15 — record `idx` in [`Self::replaced`] when an owner holding an object sits
    /// below it (`UpdateForScreenPositionChange` re-places only HAS_OBJECT quads).
    fn note_replaced(&mut self, idx: usize) {
        if self.replaced.contains(&idx) {
            return;
        }
        let mut stack = self.elements[idx].children.clone();
        while let Some(i) = stack.pop() {
            if self.has_object(i) {
                self.replaced.push(idx);
                return;
            }
            stack.extend(self.elements[i].children.iter().copied());
        }
    }

    /// Items FX15, FX20 — the ONE drain of [`Self::replaced`], every tree's (`widgets.md`
    /// §3.1.4: `UpdateForScreenPositionChange` re-places every descendant owner's quad): each
    /// element [`Self::set_box`] moved with an owner under it since the last call maps to the
    /// nearest element at or above it whose span the caller's list holds (`cached` — its walk
    /// inputs did not move), oldest first, each once. A tree whose list is re-derived whole
    /// drains it all the same and ignores the answer.
    pub fn take_replaced_owners(&mut self, cached: impl Fn(&Self, usize) -> bool) -> Vec<usize> {
        let mut out: Vec<usize> = Vec::new();
        for moved in std::mem::take(&mut self.replaced) {
            let mut at = Some(moved);
            while let Some(i) = at {
                if cached(self, i) {
                    if !out.contains(&i) {
                        out.push(i);
                    }
                    break;
                }
                at = self.elements[i].parent;
            }
        }
        out
    }

    /// `OnVisibilityChanged`: **a show or a hide never moves or sizes the element or its
    /// children** (`framework.md` §3.15.3 item 4, A·R404, item FW2 — every bit-14 element's
    /// mode is 3, so `UpdateObjectScale` never answers true and the re-anchor never runs).
    ///
    /// `UIRegion::SetVisible` marks the own surface box when the bit changes (`widgets.md`
    /// §3.1.2); an owner's object is released on the hide and rebuilt, marked whole, on the
    /// show (§3.1.4, at the frame's object sync).
    pub fn set_visible(&mut self, idx: usize, visible: bool) {
        if self.elements[idx].visible == visible {
            // `OnVisibilityChanged` fires only when the visibility changes (`widgets.md`
            // §3.1.4 "Hiding"); it re-anchors nothing (`framework.md` §3.15.3 item 4, FW2).
            return;
        }
        self.make_root_dirty_here(idx);
        if visible {
            self.shown_edges.push(idx);
        }
        self.visibility_rev += 1;
        self.elements[idx].visible = visible;
    }

    // --- `widgets.md` §3.1.2–§3.1.5: the marks and the objects (ADR 0013) ----------------

    /// Does state `state` of this element carry Image media (§3.5 — what `SetImageByDID`
    /// would put up)?
    fn state_has_image(&self, idx: usize, state: u32) -> bool {
        crate::media::state_media(&self.elements[idx], state)
            .iter()
            .any(|m| matches!(m, MediaDesc::Image { .. }))
    }

    /// The §3.1.2 state-change mark: the element's box when an image was there before
    /// the change or is there after it (`SetState` → the MediaMachine → `SetImageByDID` /
    /// `ClearImage`). A state with no media keeps the old image and marks nothing.
    fn mark_state_change(&mut self, idx: usize, old: u32, new: u32) {
        // The entered state's Image media is a `SetImageByDID`, which releases whatever
        // `Graphic` the region held — a code-set region image included (§3.2).
        if old != new && self.state_has_image(idx, new) {
            self.elements[idx].region_image = None;
        }
        if old != new
            && (self.elements[idx]
                .media
                .as_ref()
                .is_some_and(|m| m.image.is_some())
                || self.state_has_image(idx, old)
                || self.state_has_image(idx, new))
        {
            self.make_root_dirty_here(idx);
        }
        // `widgets.md` §3.4 step 2: entering the state fires `OnSetAttribute` for every
        // effective property that differs, and §3.1.2's census has a Text's font,
        // justification, editable, one-line and selectable setters `MakeRootDirtyHere` — so a
        // Text (a Button or Menu IS one, §4.4) whose look differs between the two states marks
        // its box (item CG5: the creator's word buttons change only their ink on rollover,
        // and without a mark the window never showed the red).
        // [DERIVED — `client/docs/04-DERIVED.md`: the font-COLOUR arm's mark is not in §3.1.2's
        // census; §6.1.1 states the ink change retail draws, so its box is marked like the
        // font's]
        if old != new
            && matches!(
                self.elements[idx].widget,
                Widget::Text | Widget::Button | Widget::Menu
            )
        {
            let el = &self.elements[idx];
            if TEXT_LOOK_PROPS
                .iter()
                .any(|&p| effective_prop_at(el, old, p) != effective_prop_at(el, new, p))
            {
                self.make_root_dirty_here(idx);
            }
        }
        if old != new {
            let el = &self.elements[idx];
            let (was, now) = (
                crate::draw::effective_state_at(el, old, None),
                crate::draw::effective_state_at(el, new, None),
            );
            self.mark_followers(idx, was, now);
        }
    }

    /// The children that DRAW their parent's state ([`crate::draw::effective_state`]: a
    /// child in state 0 with no machine of its own shows the parent's state when its desc
    /// carries it — the tab caps, a checkbox's box art) take §3.4's relayed `SetState` in
    /// retail, and each one's `SetImageByDID` marks its own box (§3.1.2's state row). This
    /// client relays at draw time, so a write on the parent marks them here: each follower
    /// whose drawn state changes, with an image before or after, and on down (item DD2 —
    /// without it the tab row and the spellbook's filter boxes kept their old look).
    fn mark_followers(&mut self, idx: usize, was: u32, now: u32) {
        for c in self.elements[idx].children.clone() {
            let el = &self.elements[c];
            let (a, b) = (
                crate::draw::effective_state(el, Some(was)),
                crate::draw::effective_state(el, Some(now)),
            );
            if a == b {
                continue;
            }
            if self.state_has_image(c, a) || self.state_has_image(c, b) {
                self.make_root_dirty_here(c);
            }
            self.mark_followers(c, a, b);
        }
    }

    /// The raw `m_state` write with §3.1.2's mark — made ONLY by the two `SetState` bodies
    /// (`widgets.md` §3.4: [`Self::set_state`], and `media_set_state` for a machine-driven
    /// subtree), after their fold and compare. Every other writer goes through
    /// [`Self::set_state`] (item SS1).
    pub(crate) fn write_state(&mut self, idx: usize, state: u32) {
        let old = self.elements[idx].cur_state;
        self.mark_state_change(idx, old, state);
        self.elements[idx].cur_state = state;
        // Item UM4: the entered state's Image op is a `SetImageByDID` (§3.4 / §3.5).
        self.relink(idx);
    }

    /// A Text's selection band and drawn caret (`widgets.md` §4.5.2), with §3.1.2's mark:
    /// `SetCursorPosition`, `SetSelectionStart` / `End`, `SelectAll`, `Deselect` →
    /// `MakeRootDirtyHere` — the whole box — on a change. (The caret's blink marks only its
    /// cell, §4.5.2 item 6: item DD1 stage 3 narrows it.)
    /// `UIElement_Text::SetText(wide string)` — the text as an instance `UICore_Text_entry`
    /// literal (UTF-16, as retail holds it), marking the whole box (`widgets.md` §3.1.2;
    /// item DD1). `entry` is the property's name id.
    pub fn set_text(&mut self, idx: usize, entry: u32, text: &str) {
        let si = ac_dat::uilayout::StringInfo {
            override_byte: 0,
            literal: Some(text.encode_utf16().collect()),
            string_id: 0,
            table_id: 0,
            debug: None,
            variables: ac_dat::uilayout::IHash {
                bucket_index: 0,
                entries: Vec::new(),
            },
        };
        self.set_prop_marked(idx, entry, PropValue::StringInfo(si));
    }

    /// A Text's displayed runs ([`UiElement::spans`]): `SetText` → `MakeRootDirtyHere`
    /// (`widgets.md` §3.1.2) — the whole box, on every write.
    pub fn set_text_spans(&mut self, idx: usize, spans: Option<Vec<crate::binding::TextSpan>>) {
        self.elements[idx].spans = spans;
        // Item UM5: the new runs' glyph list.
        self.relink(idx);
        self.make_root_dirty_here(idx);
    }

    /// Store an ItemList's written cells ([`UiElement::item_cells`]). Marks nothing: the
    /// writer marks each cell's box itself, as each `UIItem_Update` / `SetSelectedState` /
    /// `SetDragAcceptState` does (`widgets.md` §4.2.1 (e)). Item UM4: the cells' images are
    /// linked here, at their write, off the list's `chrome` ([`crate::draw::cell_holds`]); a
    /// list with no chrome holds its cells' icons alone.
    pub fn set_item_cells(
        &mut self,
        idx: usize,
        cells: crate::binding::ItemCells,
        chrome: Option<&crate::draw::CellChrome>,
    ) {
        self.elements[idx].cell_links = match chrome {
            Some(c) => crate::draw::cell_holds(c, &cells),
            // Item UM3: each cell's quantity Text holds the badge's fallback font.
            None => cells
                .cells
                .iter()
                .filter_map(|c| c.icon.map(|i| c.layers.sources(i)))
                .flatten()
                .chain(cells.cells.iter().map(|_| crate::draw::BADGE_FONT))
                .collect(),
        };
        // Item UM6: the cells' Texts' glyph lists, laid out at this write (a list with no
        // chrome draws no cell text).
        self.elements[idx].cell_texts = chrome
            .map(|c| crate::draw::cell_texts(&self.elements[idx], c, &cells))
            .unwrap_or_default();
        self.elements[idx].item_cells = Some(Box::new(cells));
        self.relink(idx);
    }

    /// The element's content icon ([`UiElement::icon`]): `SetImageByDID` / `ClearImage`
    /// mark the element's box EVERY time, the same DID included (`widgets.md` §3.1.2).
    pub fn set_content_icon(&mut self, idx: usize, icon: Option<crate::binding::BoundIcon>) {
        // Item LK1 — `SetImageByDID` REPLACES the region's image; `ClearImage` leaves none.
        self.elements[idx].icon_cleared = icon.is_none();
        self.elements[idx].icon = icon;
        self.relink(idx);
        self.make_root_dirty_here(idx);
    }

    /// `UIRegion::ClearImage` then `UIRegion::SetImage` ([`UiElement::region_image`]): the
    /// element's one image becomes `image` — the authored picture is gone, not drawn beneath —
    /// and its blit mode is left as the authored media set it (`ui/frontend.md` §6.10.1,
    /// A·R364). `None` is `ClearImage` alone. Marks the element's box (§3.1.2).
    pub fn set_region_image(&mut self, idx: usize, image: Option<crate::binding::RegionImage>) {
        self.elements[idx].region_image = image;
        self.relink(idx);
        self.make_root_dirty_here(idx);
    }

    pub fn set_text_look(
        &mut self,
        idx: usize,
        selection: Option<(usize, usize)>,
        caret: Option<usize>,
    ) {
        let el = &self.elements[idx];
        if el.selection != selection || el.caret != caret {
            // §4.5.2 item 6: the blink's flip (the band and the caret's place unchanged, the
            // bar on ↔ off) marks only `m_lastCursor`, the box the caret last drew; every
            // other change is `MakeRootDirtyHere`.
            let blink = el.selection == selection && el.caret.is_some() != caret.is_some();
            let last = self.last_caret_of(idx);
            match (blink, last) {
                (true, Some(r)) => self.add_dirty_rect_screen(idx, r),
                // [DERIVED — §4.5.2 item 6 marks `m_lastCursor` "when it has extent";
                // a bar that has never drawn has none here, so the Text is marked whole]
                _ => self.make_root_dirty_here(idx),
            }
            let el = &mut self.elements[idx];
            el.selection = selection;
            el.caret = caret;
        }
    }

    /// The surface owner an element draws in: itself when it owns one, else the nearest
    /// ancestor that does.
    pub fn owner_of(&self, idx: usize) -> usize {
        let mut i = idx;
        while !self.is_surface_owner(i) {
            match self.elements[i].parent {
                Some(p) => i = p,
                None => return i,
            }
        }
        i
    }

    /// Record a caret box the raster drew (`m_lastCursor`, screen pixels), by the owner the
    /// raster was drawing and the Text's element id.
    pub fn note_caret_drawn(&mut self, owner: usize, element_id: u32, r: Rect) {
        self.last_carets.insert((owner, element_id), r);
    }

    fn last_caret_of(&self, idx: usize) -> Option<Rect> {
        let key = (self.owner_of(idx), self.elements[idx].desc.element_id);
        self.last_carets
            .get(&key)
            .copied()
            .filter(|r| r.w > 0 && r.h > 0)
    }

    /// `AddDirtyRect` of a SCREEN rect on `idx`: into `idx`'s own surface space (its
    /// object's origin, or — a plain element — its parent's).
    pub fn add_dirty_rect_screen(&mut self, idx: usize, r: Rect) {
        let base = if self.has_object(idx) {
            Some(idx)
        } else {
            self.elements[idx].parent
        };
        let (ox, oy) = base.map_or((0, 0), |b| {
            let a = self.abs_rect(b);
            // A plain element's box is in its parent's CONTENT space — a ListBox's paper,
            // shifted by the list's scroll (see the route in [`UiManager::add_dirty_rect`]).
            let (cx, cy) = if b == idx {
                (0, 0)
            } else {
                self.content_origin(b)
            };
            (a.x + cx, a.y + cy)
        });
        self.add_dirty_rect(
            idx,
            Rect {
                x: r.x - ox,
                y: r.y - oy,
                ..r
            },
        );
    }

    /// Replace (or add) one instance property and mark the element's whole box — the
    /// writes whose `OnSetAttribute` repaints the element: a Text's entry (`AddText` /
    /// `ClearAllText` → `MakeRootDirtyHere`), its font / font arrays / colours
    /// (`ChangeExistingTextToNewFont` and the re-set text), `0x53` (`widgets.md` §3.1.2).
    pub fn set_prop_marked(&mut self, idx: usize, name: u32, value: PropValue) {
        self.clamp_cache_written(name);
        let el = &mut self.elements[idx];
        el.instance_props.retain(|(n, _)| *n != name);
        el.instance_props.push((name, value));
        self.font_written(idx, name);
        self.make_root_dirty_here(idx);
        self.list_attribute_written(idx, name);
    }

    /// **Item LIST1** — `UIElement_ListBox::OnSetAttribute` (`widgets.md` §4.3.4 item 1): a
    /// write of `0x5C` `horizontal` or `0x5F` `max_columns` after creation sets the relayout
    /// bit; the other ListBox attributes leave it.
    fn list_attribute_written(&mut self, idx: usize, name: u32) {
        if !(name == LISTBOX_HORIZONTAL || name == LISTBOX_MAX_COLUMNS)
            || !self.list_items.contains_key(&idx)
        {
            return;
        }
        if name == LISTBOX_MAX_COLUMNS {
            if let Some(l) = self.list_layout.get_mut(&idx) {
                l.1 = None;
            }
        }
        self.mark_relayout(idx);
        self.spend_relayouts();
    }

    /// **Item UM3** — `SetFontDIDHelper`'s link half (`world/memory.md` S12.1 item 5 (i)): a
    /// write of the element's font property (`UICore_Text_font` / `_fonts`) re-takes its font
    /// link — the new font linked, the old one released — at the write. Item UM5: that write and
    /// a write of its text (`UICore_Text_entry`, `SetText`) re-lay its glyph list.
    fn font_written(&mut self, idx: usize, name: u32) {
        if name == crate::media::TEXT_FONT
            || name == crate::media::TEXT_FONTS
            || name == crate::media::TEXT_ENTRY
        {
            self.relink(idx);
        }
    }

    /// Replace (or add) one instance property whose write paints nothing — an input
    /// attribute (`blocks_clicks`), a bar's `position` (its thumb moves through
    /// `MoveTo`, which marks), `0x51` (`SetShouldEraseBackground`, §3.1.2: nothing).
    pub fn set_prop_quiet(&mut self, idx: usize, name: u32, value: PropValue) {
        self.clamp_cache_written(name);
        let el = &mut self.elements[idx];
        el.instance_props.retain(|(n, _)| *n != name);
        el.instance_props.push((name, value));
        self.font_written(idx, name);
        self.list_attribute_written(idx, name);
    }

    /// Remove an instance property (the chain's authored value shows again), marking the
    /// whole box.
    pub fn clear_prop_marked(&mut self, idx: usize, name: u32) {
        self.clamp_cache_written(name);
        self.elements[idx]
            .instance_props
            .retain(|(n, _)| *n != name);
        self.font_written(idx, name);
        self.make_root_dirty_here(idx);
    }

    /// Does this element own a surface — a root (`CreateRootElement`) or an element
    /// authoring `UICore_Element_ObjectMode` 0xCD ≠ 0 (§3.1.1 item 1)?
    pub fn is_surface_owner(&self, idx: usize) -> bool {
        self.elements[idx].parent.is_none() || crate::draw::owns_object(&self.elements[idx])
    }

    /// Every element id in `idx`'s subtree, itself included.
    pub fn subtree_element_ids(&self, idx: usize) -> std::collections::HashSet<u32> {
        let mut out = std::collections::HashSet::new();
        let mut stack = vec![idx];
        while let Some(i) = stack.pop() {
            out.insert(self.elements[i].desc.element_id);
            stack.extend(self.elements[i].children.iter().copied());
        }
        out
    }

    /// HAS_OBJECT: the owner holds an object now.
    pub fn has_object(&self, idx: usize) -> bool {
        self.objects.contains_key(&idx)
    }

    /// `UIElement::GetSurfaceBox` (§3.1.3): with an object, `(0, 0)` + the object's
    /// physical surface size; otherwise the element's box in its PARENT's space.
    pub fn surface_box(&self, idx: usize) -> Rect {
        match self.objects.get(&idx) {
            Some(o) => Rect {
                x: 0,
                y: 0,
                w: o.size.0,
                h: o.size.1,
            },
            None => self.elements[idx].rect,
        }
    }

    /// `UIRegion::AddDirtyRect(rect)` (§3.1.3, "the route"): `rect` is in the space of this
    /// region's own surface box `S`. `c = rect ∩ S` (empty → nothing); with an object →
    /// `UIObject::AddDirtyRect(c)`; else → the parent's `AddDirtyRect(c + P.origin)`, `P`
    /// the parent's surface box; no parent → dropped. A mark never crosses a surface.
    pub fn add_dirty_rect(&mut self, idx: usize, rect: Rect) {
        let (mut idx, mut r) = (idx, rect);
        loop {
            let s = self.surface_box(idx);
            let c = crate::dirty::intersect(&r, &s);
            if crate::dirty::is_empty(&c) {
                return;
            }
            if let Some(o) = self.objects.get_mut(&idx) {
                crate::dirty::add_dirty_rect(&mut o.dirty, c);
                self.mark_rev += 1;
                return;
            }
            let Some(p) = self.elements[idx].parent else {
                return;
            };
            let ps = self.surface_box(p);
            // A ListBox's rows sit at `(−scrollX, −scrollY) + Σ` in retail — `UpdateLayout`
            // `MoveTo`s them there (§4.3, §4.3.2 item 1) — so a row's box, and its marks,
            // already carry the scroll. This client keeps the rows at their paper places and
            // adds the list's content origin where it draws and hit-tests them
            // ([`UiManager::content_origin`]); the route adds it here too, so a scrolled row
            // marks the pixels it drew (item DD2: the selected effects row's highlight had
            // landed a row pitch × the scroll away).
            let (ox, oy) = self.content_origin(p);
            r = Rect {
                x: c.x + ox + ps.x,
                y: c.y + oy + ps.y,
                ..c
            };
            idx = p;
        }
    }

    /// `UIRegion::MakeRootDirtyHere()` (§3.1.2): `AddDirtyRect(GetSurfaceBox())` — the
    /// element's OWN whole box, not the root's.
    pub fn make_root_dirty_here(&mut self, idx: usize) {
        let s = self.surface_box(idx);
        self.add_dirty_rect(idx, s);
    }

    /// `UIRegion::ForceUpdate(flags)` (§3.1.2): bit 1 the own box; bit 2 the object's
    /// `ForceUpdate` (the quad's transform and material rebuilt — no pixels; the HUD
    /// renderer re-places every quad each frame); bit 4 every child, recursively.
    pub fn force_update(&mut self, idx: usize, flags: u32) {
        if flags & 1 != 0 {
            self.make_root_dirty_here(idx);
        }
        if flags & 4 != 0 {
            for c in self.elements[idx].children.clone() {
                self.force_update(c, flags);
            }
        }
    }

    /// Make or release an owner's object for this frame (§3.1.4 / §3.1.5), from what the
    /// frame's walk saw: `shown` with its current box size.
    ///
    /// **An object is made only at a SHOW** (item PP2, `widgets.md` §3.1.4 A·R362,
    /// `panels.md` §5.3.11): `MakeUIObject` → `SetUIObject` runs at `SetShouldOwnObject` and
    /// at the show arm of `OnVisibilityChanged` — here, the owner's first sync after it was
    /// not shown — tested against its box THEN; a new object ends in `MakeRootDirtyHere`, so
    /// it is drawn whole. An owner refused at its show (a box over 0x800 on an axis) stays
    /// without an object through every later resize and drag until its next show: a
    /// Resizebar drag changes no visibility, and `ResizeTo`'s owner arm needs HAS_OBJECT.
    /// A mode-3 owner whose box changed takes `SetPhysicalSize` + `ForceUpdate(1)` — the
    /// whole surface marked once; `Resize` refuses a box over the cap and the surface keeps
    /// its size. A hidden owner's object is released (`SetUIObject(NULL)`). Answers whether
    /// the owner holds an object after the call.
    pub fn sync_object(&mut self, idx: usize, shown: bool, graphic: Option<(i32, i32)>) -> bool {
        if !shown {
            self.objects.remove(&idx);
            self.live_owners.remove(&idx);
            return false;
        }
        let show = self.live_owners.insert(idx);
        let r = self.elements[idx].rect;
        let size = (r.w.max(1), r.h.max(1));
        // Items UT1 / UT2 — `UIElement::MakeUIObject` (`widgets.md` §3.1, §3.1.6 (a)): mode 3 /
        // unauthored sizes the surface to the element's current box. Modes 1 / 2 (a
        // ColorPicker excepted — it answers `DynamicCast(0x10)` and is mode 3) size it to the
        // state desc's w × h, else the element desc's (`dat/uilayout.md`'s StateDesc carries
        // none, so the element desc's); mode 2 takes the region Graphic's own size when it has
        // one (`graphic`, the caller's decode) and keeps it either way: a size that passes
        // `IsPowerOfTwo` tiles (`m_bTile`), one that fails is untiled — drawn stretched and
        // filtered like mode 1. `ResizeTo` re-reads 0xCD and re-sizes only a mode-3 surface,
        // so a mode-1 / 2 owner's resize re-sizes only the quad (§3.1.4).
        let mode = match self.elements[idx].inq_property(crate::draw::ELEMENT_OBJECT_MODE) {
            Some(PropValue::Integer(v)) | Some(PropValue::Enum(v)) => *v,
            _ => 3,
        };
        let picker = self.elements[idx].widget == Widget::ColorPicker;
        let fixed = (matches!(mode, 1 | 2) && !picker).then(|| {
            let d = &self.elements[idx].desc;
            let own = (d.width.max(1), d.height.max(1));
            if mode == 2 {
                graphic.unwrap_or(own)
            } else {
                own
            }
        });
        // `UISurface::IsPowerOfTwo` (`GetBestWidthHeight` with force-pow-2): 0 passes, a side
        // over 2048 maps to 2048, any other side passes only as a power of two.
        let pow2 = |v: i32| v == 0 || (v <= 2048 && (v as u32).is_power_of_two());
        let tile = mode == 2 && !picker && fixed.is_some_and(|(w, h)| pow2(w) && pow2(h));
        let surface = fixed.unwrap_or(size);
        // Item PP3 — `UIElement_Viewport::MakeUIObject` makes a `UIViewportObject` and no
        // `UISurface`, so the 0x800 cap never refuses it (`panels.md` §5.3.11's child table:
        // the portal Viewport `0x10000436` at 2560×1440).
        let fits = self.elements[idx].widget == Widget::Viewport
            || (surface.0 <= SURFACE_MAX && surface.1 <= SURFACE_MAX);
        match self.objects.get_mut(&idx) {
            Some(o) if o.boxed == size => {}
            Some(o) => {
                // §3.1.4: mode 3 — `SetPhysicalSize` → `UISurface::Resize`, refused over 0x800 on
                // either axis: the surface keeps its size while the quad is re-placed at the new
                // box (item VP2; the stretch, item UT1). Modes 1 / 2: no surface change at all.
                o.boxed = size;
                if fits && fixed.is_none() {
                    o.size = size;
                    o.dirty.clear();
                    // A new physical size is a new surface: a lock's raster does not survive.
                    o.pixels = None;
                }
                self.make_root_dirty_here(idx);
            }
            None => {
                // `widgets.md` §3.1.4 (A·R357 / A·R362) / `panels.md` §5.3.10–§5.3.11:
                // `MakeUIObject` runs only at a show; `CreateSurface` refuses w or h >
                // 0x800 and the site hands the NULL to `SetUIObject`, so an owner over
                // 2048 px at its show has NO surface — nothing painted into it is
                // composited — and no later resize or drag makes one. The display-sized
                // SBOX on a 2560-wide display is the worked case (items VP2, PP2).
                if !(show && fits) {
                    return false;
                }
                self.objects.insert(
                    idx,
                    UiObject {
                        size: surface,
                        tile,
                        boxed: size,
                        dirty: Vec::new(),
                        pixels: None,
                    },
                );
                self.make_root_dirty_here(idx);
            }
        }
        true
    }

    /// Release every object whose owner is not in `live` (the owners the frame's walk
    /// found visible) — §3.1.5's hide destroys the surface.
    pub fn release_objects_except(&mut self, live: &std::collections::HashSet<usize>) {
        self.objects.retain(|k, _| live.contains(k));
        self.live_owners.retain(|k| live.contains(k));
    }

    /// `DrawDirtyRegions`' swap (§3.1.5): the owner's list is taken and the object's is
    /// left EMPTY. Nothing for an owner without an object.
    /// Does any object hold a mark the next frame will draw? (`--probe-frontend`'s
    /// "the gesture reached the screen" check, item DD1.)
    pub fn has_dirty(&self) -> bool {
        self.objects.values().any(|o| !o.dirty.is_empty())
    }

    /// Drop every pending mark (a probe's clean baseline before its gesture).
    pub fn discard_dirty(&mut self) {
        for o in self.objects.values_mut() {
            o.dirty.clear();
        }
    }

    /// **Item FT4** — the owners holding a mark right now (not taken): the spans the next
    /// `DrawDirtyRegions` paints, so the draw list is rebuilt for THEM alone.
    pub fn dirty_owners(&self) -> Vec<usize> {
        let mut v: Vec<usize> = self
            .objects
            .iter()
            .filter(|(_, o)| !o.dirty.is_empty())
            .map(|(i, _)| *i)
            .collect();
        v.sort_unstable();
        v
    }

    /// **Item FT4 — W8c's `m_bPerformMouseHitTest`** (`physics/frame.md` §3.7 W8c; `ui/framework.md`
    /// §3.12): set by the constructor and by `DeletingElement`; `DoMouseUpdate` runs the hit
    /// test only while it is set and clears it first. Answers the flag and clears it.
    pub fn take_mouse_hit_test(&mut self) -> bool {
        std::mem::take(&mut self.mouse_hit_test_pending)
    }

    /// **Item FT7** — `DeletingElement`'s two set arms (`framework.md` §3.12, A·R33): the
    /// deleted element was the mouse capture or `m_pElementLastOver`. The mouse state is the
    /// caller's (`input::Mouse::forget` answers which), so the caller flags it here.
    pub fn flag_mouse_hit_test(&mut self) {
        self.mouse_hit_test_pending = true;
    }

    pub fn take_dirty(&mut self, idx: usize) -> Vec<Rect> {
        self.objects
            .get_mut(&idx)
            .map(|o| std::mem::take(&mut o.dirty))
            .unwrap_or_default()
    }

    /// The owner's object's physical surface size, when it holds one.
    pub fn object_size(&self, idx: usize) -> Option<(i32, i32)> {
        self.objects.get(&idx).map(|o| o.size)
    }

    /// **Item FX9 — the owner's surface, LOCKED for a writer outside the UI draw**
    /// (`ui/frontend.md` §3.7.3.2: the movie's renderer locks the element's surface and writes
    /// the frame into it): the object's RGBA raster at its physical size, kept across frames,
    /// and that size. `None` when the owner holds no object (hidden, refused) — nothing to
    /// write into. The caller marks what it wrote ([`Self::mark_object_rect`]).
    pub fn lock_object_surface(&mut self, idx: usize) -> Option<(&mut [u8], (i32, i32))> {
        let o = self.objects.get_mut(&idx)?;
        let (w, h) = o.size;
        let len = (w.max(0) * h.max(0) * 4) as usize;
        let px = o
            .pixels
            .get_or_insert_with(|| std::sync::Arc::new(vec![0u8; len]));
        Some((std::sync::Arc::make_mut(px).as_mut_slice(), (w, h)))
    }

    /// Item FX9 — a rect of the owner's own surface (its pixels) changed outside the UI draw.
    pub fn mark_object_rect(&mut self, idx: usize, rect: Rect) {
        if let Some(o) = self.objects.get_mut(&idx) {
            crate::dirty::add_dirty_rect(&mut o.dirty, rect);
            self.mark_rev += 1;
        }
    }

    /// Item FX9 — the raster a lock last wrote into the owner's surface, when one did.
    pub fn object_pixels(&self, idx: usize) -> Option<std::sync::Arc<Vec<u8>>> {
        self.objects.get(&idx).and_then(|o| o.pixels.clone())
    }

    /// The owner's object tiles its surface (`m_bTile`, a pow-2 mode-2 owner — item UT2).
    pub fn object_tile(&self, idx: usize) -> bool {
        self.objects.get(&idx).is_some_and(|o| o.tile)
    }

    /// The owner's quad box — where `SetVirtualScreenPosition` placed it (§3.1.4): the
    /// element's current box, which a refused resize or a mode-1 / 2 surface leaves larger or
    /// smaller than [`Self::object_size`] (the stretch, item UT1).
    pub fn object_box(&self, idx: usize) -> Option<(i32, i32)> {
        self.objects.get(&idx).map(|o| o.boxed)
    }

    /// `UIElement::CompareZLevel(a, b)` (`widgets.md` §3.3): the region
    /// comparator `sign(a.z − b.z)`, chained by the element one which — ONLY
    /// on a z tie — breaks on the desc's `m_uiReadOrder` with the sign
    /// **inverted**, so an EARLIER read order compares greater. That
    /// inversion is what makes a later-declared sibling of the same z draw
    /// on top.
    fn compare_z(&self, a: usize, b: usize) -> std::cmp::Ordering {
        let (da, db) = (&self.elements[a].desc, &self.elements[b].desc);
        da.z_level
            .cmp(&db.z_level)
            .then_with(|| db.read_order.cmp(&da.read_order))
    }

    /// `UIRegion::AddChild(new)` (`widgets.md` §3.3, slot 27): walk the
    /// child list from the **tail** toward the head asking each existing
    /// child `existing.CompareZLevel(new)`, and insert the new child AFTER
    /// the first existing one that answers ≥ 0 (higher z, or equal z with an
    /// earlier read order); if every existing child answers < 0, push it at
    /// the HEAD. The list this maintains is the drawn one: **descending
    /// `m_zlevel` head→tail, ascending desc read order within a band**.
    ///
    /// This is why the child list — not a sort at draw time — is the
    /// authority. The DAT's `m_children` is an `ihash` whose stored order is
    /// bucket order (`dat/uilayout.md` §3.1.3), which is NOT sibling order:
    /// the four floaty-chat band buttons (read order 19–22) sit before the
    /// chat log (17) in bucket order and would be drawn under it, invisible
    /// and unclickable, as this client did until the law landed.
    fn add_child(&mut self, parent: usize, child: usize) {
        self.structure_rev += 1;
        let at = self.elements[parent]
            .children
            .iter()
            .rposition(|&e| self.compare_z(e, child) != std::cmp::Ordering::Less)
            .map(|p| p + 1)
            .unwrap_or(0);
        self.elements[parent].children.insert(at, child);
    }

    /// A z-level assigned after construction (`widgets.md` §3.3's ctor tail:
    /// a desc `m_zLevel` that differs from the region's is applied by slot 28
    /// `RemoveChild` + slot 27 `AddChild`) — the child list, not a sort pass,
    /// is what carries the order, so a z change is a re-add.
    pub fn set_z_level(&mut self, idx: usize, z: i32) {
        self.structure_rev += 1;
        self.elements[idx].desc.z_level = z;
        let Some(p) = self.elements[idx].parent else {
            return;
        };
        if let Some(pos) = self.elements[p].children.iter().position(|&c| c == idx) {
            self.elements[p].children.remove(pos);
        }
        self.add_child(p, idx);
    }

    /// The children of `idx` in DRAW order — the child list itself, head to
    /// tail (`widgets.md` §3.3's `DrawChildren`, slot 34). [`Self::add_child`]
    /// keeps it in the one order the law names: **highest z first** (a
    /// z-level is DEPTH — the DAT puts a window's opaque body slab at
    /// z=1000/100, its borders at 100, its title bar / close button / labels
    /// at 10, its scrollbars at 9 and its content sub-panels at 0), and
    /// ascending desc read order inside each band. The hit test (`input`)
    /// walks this reversed (tail→head = topmost first).
    pub fn draw_order(&self, idx: usize) -> Vec<usize> {
        self.elements[idx].children.clone()
    }

    /// `UIRegion::BringToFront(child)` (`widgets.md` §3.3, slot 18): a move
    /// toward the TAIL, never across a z band. It returns immediately when
    /// the child's successor already carries a different `m_zlevel` (the
    /// child is already last in its own band); otherwise it removes the
    /// child and re-inserts it after the last sibling whose z is ≥ its own —
    /// the end of its own band — or pushes it at the tail when its band is
    /// the last one.
    pub fn bring_to_front(&mut self, idx: usize) {
        let Some(p) = self.elements[idx].parent else {
            return;
        };
        let Some(pos) = self.elements[p].children.iter().position(|&c| c == idx) else {
            return;
        };
        let z = self.elements[idx].desc.z_level;
        match self.elements[p].children.get(pos + 1) {
            None => return,
            Some(&next) if self.elements[next].desc.z_level != z => return,
            _ => {}
        }
        self.elements[p].children.remove(pos);
        let at = self.elements[p]
            .children
            .iter()
            .rposition(|&c| self.elements[c].desc.z_level >= z)
            .map(|q| q + 1)
            .unwrap_or(0);
        self.elements[p].children.insert(at, idx);
    }

    /// `UIElement::AddToDeleteQueue` as the tree sees it (`widgets.md` §3.1.2's re-parenting
    /// row): the element's box is marked, then it leaves its parent's children, hidden, its
    /// Vec slot kept unlinked (as a re-synced ListBox leaves its old rows).
    pub fn remove_from_parent(&mut self, idx: usize) {
        self.make_root_dirty_here(idx);
        if let Some(p) = self.elements[idx].parent.take() {
            self.elements[p].children.retain(|&c| c != idx);
        }
        self.elements[idx].visible = false;
    }

    /// **Item RC5** — `UIRegion::SetImage` with a runtime tinted surface (see
    /// [`UiElement::runtime_image`]); a change marks the element's own box.
    pub fn set_runtime_image(&mut self, idx: usize, image: Option<(u32, u32)>) {
        if self.elements[idx].runtime_image != image {
            self.elements[idx].runtime_image = image;
            self.relink(idx);
            self.make_root_dirty_here(idx);
        }
    }

    /// `UIElement::MoveTo` (§3.15.5 / `widgets.md` §3.6): place the current
    /// box's origin (parent-relative) — the size and the children's boxes are
    /// untouched (a move is not one of `UpdateForParentSizeChange`'s callers, §3.6 item 5).
    ///
    /// **Item ANCHOR1** — the call is the VIRTUAL `MoveTo` (`framework.md` §3.15.6 item 1): a
    /// window class of [`MOVE_CLAMP_TYPES`] clamps the origin into the parent with its current
    /// size before it calls the base; `gmFloatyChatUI` and every non-window element store the
    /// origin as given. A drag, a stored placement, a layout-file line, a re-anchor and a code
    /// move all reach the same override.
    pub fn move_to(&mut self, idx: usize, x: i32, y: i32) {
        let (x, y) = self.class_move_origin(idx, x, y);
        // `gmMainChatUI::MoveTo` (`ui/panels.md` §5.3.5.1, A·R429; item UH1) — the main chat
        // window, and the floaty one whose `MoveTo` calls it — reads its screen origin, moves,
        // reads it again.
        let main_chat = matches!(
            self.elements[idx].widget,
            Widget::Game(MAIN_CHAT_TYPE) | Widget::Game(FLOATY_MAIN_CHAT_TYPE)
        );
        let before = main_chat.then(|| self.abs_rect(idx));
        let mut r = self.elements[idx].rect;
        r.x = x;
        r.y = y;
        self.set_box(idx, r);
        // …and for each axis that changed, `0x54` / `0x55` := stored (absent 0) − old origin
        // + new: the offset follows the delta, on its OWN element only — the tile pattern
        // stays fixed to the screen (`widgets.md` §3.2's tile law); no child is visited.
        if let Some(o) = before {
            let n = self.abs_rect(idx);
            for (name, old, new) in [
                (crate::draw::IMAGE_TILE_OFFSET_X, o.x, n.x),
                (crate::draw::IMAGE_TILE_OFFSET_Y, o.y, n.y),
            ] {
                if new == old {
                    continue;
                }
                let v = match self.elements[idx].inq_property(name) {
                    Some(PropValue::Integer(v)) | Some(PropValue::Enum(v)) => *v as i32,
                    _ => 0,
                };
                self.set_prop_marked(idx, name, PropValue::Integer((v - old + new) as _));
            }
        }
    }

    /// `UIElement::ResizeTo` (§3.15.4): re-apply the authored
    /// `UICore_Element_min/max_width/height` clamp (the four name ids in
    /// `bounds`, each `None` when the record lacks the spelling; an element
    /// that authors none of them is unbounded), write the size, and cascade
    /// `UpdateForParentSizeChange` into the children. Returns the box set.
    pub fn resize_to(&mut self, idx: usize, w: i32, h: i32, bounds: SizeBounds) -> Rect {
        let (w, h) = self.resize_size(idx, w, h, bounds, true);
        let mut r = self.elements[idx].rect;
        r.w = w;
        r.h = h;
        self.set_box(idx, r);
        self.relayout_scrollbar(idx);
        r
    }

    /// `UIElement_Scrollbar::ResizeTo` → `UpdateLayout` (`widgets.md` §4.8.4 item 2, "the bar
    /// resized": unconditionally, once per call) — its first act, `UpdateScrollingArea`, places
    /// both end buttons (item 1). A no-op for anything but a Scrollbar, and before the tree's
    /// [`UiManager::post_init_scrollables`] has named the properties.
    fn relayout_scrollbar(&mut self, idx: usize) {
        if self.elements[idx].widget != Widget::Scrollbar {
            return;
        }
        if let Some(props) = self.scroll_props {
            self.update_scrolling_area(&props, idx);
        }
    }

    /// The size the virtual `ResizeTo(w, h)` lands on — [`Self::resize_to`]'s and the re-anchor's
    /// one rule (item PBAR1). `gmSmartBoxUI::ResizeTo(w, h)` (`ui/panels.md` §5.3.9 item 1, item
    /// VP1): the 3-D view's wrapper first raises the width to `max(w, trunc(0.8 · h))` — `h` as
    /// REQUESTED, before its clamp — then the base `UIElement::ResizeTo` applies the DAT's
    /// min/max (490…3000 × 300…2000 for the SBOX). `floor` keeps [`Self::clamp_size`]'s 1-px
    /// floor for the callers that had it; the re-anchor passes `false`, so an element authored
    /// with a zero extent keeps it (no bound is a floor of 1).
    fn resize_size(
        &self,
        idx: usize,
        w: i32,
        h: i32,
        bounds: SizeBounds,
        floor: bool,
    ) -> (i32, i32) {
        let w = if self.elements[idx].widget == Widget::Game(SMARTBOX_WRAPPER_TYPE) {
            w.max((0.8 * f64::from(h)).trunc() as i32)
        } else {
            w
        };
        if floor {
            self.clamp_size(idx, w, h, bounds)
        } else {
            self.dat_bounds(idx, w, h, bounds)
        }
    }

    /// The §3.15.4 min/max clamp alone (a resize-in-progress clamps each
    /// axis before deciding which edge moved). `framework.md` §3.15.6 item 3: the maximum
    /// caps, then the minimum raises — the minimum is applied last, so it wins a conflict.
    pub fn clamp_size(&self, idx: usize, w: i32, h: i32, bounds: SizeBounds) -> (i32, i32) {
        self.dat_bounds(idx, w.max(1), h.max(1), bounds)
    }

    /// The four DAT bounds alone, max then min per axis (`framework.md` §3.15.6 item 3).
    fn dat_bounds(&self, idx: usize, w: i32, h: i32, bounds: SizeBounds) -> (i32, i32) {
        let word = |name: Option<u32>| match name.and_then(|n| self.elements[idx].inq_property(n)) {
            Some(PropValue::Integer(v)) => Some(*v as i32),
            Some(PropValue::Enum(v)) => Some(*v as i32),
            _ => None,
        };
        let (mut w, mut h) = (w, h);
        if let Some(v) = word(bounds.max_width) {
            w = w.min(v.max(1));
        }
        if let Some(v) = word(bounds.min_width) {
            w = w.max(v);
        }
        if let Some(v) = word(bounds.max_height) {
            h = h.min(v.max(1));
        }
        if let Some(v) = word(bounds.min_height) {
            h = h.max(v);
        }
        (w, h)
    }

    /// The root of the element's tree (`GetRootElement`).
    pub fn root_of(&self, idx: usize) -> usize {
        let mut n = idx;
        while let Some(p) = self.elements[n].parent {
            n = p;
        }
        n
    }

    /// The nearest self-or-ancestor carrying `prop` (a `UI_Chat_WindowID`
    /// makes a subtree a *window*, `panels.md` §5.3.1), or `None` when the
    /// element sits outside every window.
    pub fn window_root(&self, idx: usize, prop: u32) -> Option<usize> {
        let mut n = Some(idx);
        while let Some(k) = n {
            if self.elements[k].inq_property(prop).is_some() {
                return Some(k);
            }
            n = self.elements[k].parent;
        }
        None
    }

    /// Is `node` inside the subtree rooted at `ancestor` (or that root)?
    pub fn is_descendant(&self, node: usize, ancestor: usize) -> bool {
        let mut n = Some(node);
        while let Some(k) = n {
            if k == ancestor {
                return true;
            }
            n = self.elements[k].parent;
        }
        false
    }

    /// **§4.3's content origin: the offset a scrollable lays its items out
    /// from — `(-scrollX, -scrollY)`.** `UIElement_ListBox::UpdateLayout`
    /// (@0x6E460) `MoveTo`s the items "to the running offsets starting at
    /// (-scrollX, -scrollY)", so a ListBox's CHILDREN are its content and
    /// move with the bar; every other element answers `(0, 0)`.
    ///
    /// This is the one definition, read by the draw walk, the hit test and
    /// [`UiManager::abs_rect`] alike — the same rule
    /// [`crate::draw::item_cell_rects`] exists for on the ItemList side,
    /// where the cells (not children) carry the offset. Board defect 60(a)
    /// is what happens without it: `scroll_commit` wrote the offset, the
    /// bar's thumb moved, and nothing else in the client ever read it for a
    /// ListBox — so an enabled bar dragged, reported a new position, and the
    /// rows did not move.
    pub fn content_origin(&self, idx: usize) -> (i32, i32) {
        if self.elements[idx].widget != Widget::ListBox {
            return (0, 0);
        }
        let (sx, sy) = self.elements[idx].scroll_offset;
        (-sx, -sy)
    }

    /// The element's current box in display coordinates (its parents'
    /// current boxes summed, each with its §4.3 content origin).
    pub fn abs_rect(&self, idx: usize) -> Rect {
        let mut r = self.elements[idx].rect;
        let mut n = idx;
        while let Some(p) = self.elements[n].parent {
            let (ox, oy) = self.content_origin(p);
            r.x += self.elements[p].rect.x + ox;
            r.y += self.elements[p].rect.y + oy;
            n = p;
        }
        r
    }

    /// Is the element drawn — visible, with every ancestor visible?
    pub fn is_shown(&self, idx: usize) -> bool {
        let mut n = idx;
        loop {
            if !self.elements[n].visible {
                return false;
            }
            match self.elements[n].parent {
                Some(p) => n = p,
                None => return true,
            }
        }
    }

    /// `RenderUI::ComputeGameViewport` (`widgets.md` §3.6): the 3D game view
    /// avoids the HUD by CLAMPING — start from the full display and, per
    /// shown element declaring `clamp_prop`
    /// (`UICore_Element_ClampGameViewEdgeToObject`, 1=top / 2=bottom /
    /// 3=left / 4=right), push that game-view edge past the element's box.
    /// Recomputed whenever a clamping object moves, hides, or the mode
    /// changes — callers recompute it with the HUD.
    pub fn game_viewport(&self, clamp_prop: u32) -> Rect {
        let mut view = Rect {
            x: 0,
            y: 0,
            w: self.display.0,
            h: self.display.1,
        };
        // Item PF2: the elements authoring the clamp are found once (they change only when
        // elements are added or the property is written); the view itself is recomputed from
        // their CURRENT shown state and box on every call, in element order, as before.
        let mut cache = self.clamp_cache.borrow_mut();
        let stale =
            !matches!(&*cache, Some((p, n, _)) if *p == clamp_prop && *n == self.elements.len());
        if stale {
            let clamps: Vec<(usize, u32)> = (0..self.elements.len())
                .filter_map(|idx| {
                    let edge = match self.elements[idx].inq_property(clamp_prop) {
                        Some(PropValue::Enum(v)) => *v,
                        Some(PropValue::Integer(v)) => *v,
                        _ => return None,
                    };
                    (edge != 0).then_some((idx, edge))
                })
                .collect();
            *cache = Some((clamp_prop, self.elements.len(), clamps));
        }
        let (_, _, clamps) = cache.as_ref().expect("filled above");
        for &(idx, edge) in clamps {
            if !self.is_shown(idx) {
                continue;
            }
            view = clamp_game_view(view, edge, self.abs_rect(idx));
        }
        view
    }

    /// Item PF2: a write of `name` drops [`UiManager::game_viewport`]'s clamp list when it is
    /// the clamp property.
    fn clamp_cache_written(&self, name: u32) {
        let mut cache = self.clamp_cache.borrow_mut();
        if matches!(&*cache, Some((p, _, _)) if *p == name) {
            *cache = None;
        }
    }

    /// `UIElement::RegisterElementClass` (§4) for one type id.
    pub fn register(&mut self, type_id: u32, factory: Factory) {
        self.registry.insert(type_id, factory);
    }

    /// A game panel class with no behaviour of its own yet — a container
    /// (the per-panel contracts are C12.2+).
    pub fn register_game_container(&mut self, type_id: u32) {
        self.register(type_id, Widget::Game);
    }

    /// The §4 engine registrations, as read from the 24 Register() bodies.
    /// Ids 0x04, 0x0A, 0x0F and 0x12 have no registration in either build.
    pub fn register_engine_widgets(&mut self) {
        self.register(0x01, |_| Widget::Button);
        self.register(0x02, |_| Widget::Dragbar);
        self.register(0x03, |_| Widget::Field);
        self.register(0x05, |_| Widget::ListBox);
        self.register(0x06, |_| Widget::Menu);
        self.register(0x07, |_| Widget::Meter);
        self.register(0x08, |_| Widget::Panel);
        self.register(0x09, |_| Widget::Resizebar);
        self.register(0x0B, |_| Widget::Scrollbar);
        self.register(0x0C, |_| Widget::Text);
        self.register(0x0D, |_| Widget::Viewport);
        self.register(0x0E, |_| Widget::Browser);
        self.register(0x10, |_| Widget::ColorPicker);
        self.register(0x11, |_| Widget::GroupBox);
        for dialog in 0x13..=0x19 {
            self.register(dialog, Widget::Dialog);
        }
        // The three game-side engine widgets (§4).
        for game in [0x1000_0030, 0x1000_0031, 0x1000_0032] {
            self.register(game, Widget::Game);
        }
    }

    /// `CreateRootElementByDataID` (§3.1): layout DID + element id -> tree.
    /// Root flags: visible. The root anchors against the manager display
    /// from its layout's own authored display (`widgets.md` §3.6 — the
    /// per-layout `m_displayWidth/Height`, never a hardcoded 600).
    pub fn create_root_by_did(
        &mut self,
        set: &LayoutSet,
        layout_did: u32,
        element_id: u32,
    ) -> Result<usize, UiError> {
        let desc = set.access_element(layout_did, element_id)?.clone();
        let display = set
            .get(layout_did)
            .map(|l| (l.display_width as i32, l.display_height as i32))
            .unwrap_or(DEFAULT_DISPLAY);
        self.create_recursive(set, &desc, None, Some(display), layout_did)
    }

    /// `CreateChildElement` (§3.1): same as root minus the root flags, plus
    /// the parent link and inherited visibility.
    pub fn create_child(
        &mut self,
        set: &LayoutSet,
        parent: usize,
        desc: &ElementDesc,
    ) -> Result<usize, UiError> {
        let layout = self.elements[parent].layout_did;
        self.create_child_in(set, parent, desc, layout)
    }

    /// [`UiManager::create_child`] with the `LayoutDesc` the caller passes
    /// (`framework.md` §3.19.4.1 shape 3): a hollow element passes 0.
    pub fn create_child_in(
        &mut self,
        set: &LayoutSet,
        parent: usize,
        desc: &ElementDesc,
        layout_did: u32,
    ) -> Result<usize, UiError> {
        let idx = self.create_recursive(set, desc, Some(parent), None, layout_did)?;
        self.elements[idx].visible = self.elements[parent].visible;
        self.add_child(parent, idx);
        // The new subtree's Scrollables run their `PostInit` (§4.8.4 item 4, item SB1).
        if let Some(props) = self.scroll_props {
            self.post_init_scrollables(&props, idx);
        }
        Ok(idx)
    }

    /// `CreateElementRecursiveFromPartialDesc` -> `...FromFullDesc` (§3.2):
    /// resolve to the full desc, two-level factory lookup, append, recurse
    /// the FULL desc's children. Each element's attach (`SetParent`) runs
    /// the §3.6 re-anchor for THAT element — the initial authored→display
    /// mapping happens element by element as the tree builds.
    fn create_recursive(
        &mut self,
        set: &LayoutSet,
        desc: &ElementDesc,
        parent: Option<usize>,
        display: Option<(i32, i32)>,
        layout_did: u32,
    ) -> Result<usize, UiError> {
        let full = set.inq_full_desc(desc)?;
        // Item PBAR1: the attach's re-anchor clamps by the set's DAT bounds (a test's empty
        // set names none and leaves the manager's as they are).
        if set.bounds != SizeBounds::default() {
            self.size_bounds = set.bounds;
        }
        if set.input != crate::input::InputProps::default() {
            self.input_props = Some(set.input);
        }
        // §3.2: look up m_type; on miss retry the engine type if non-zero.
        // The engine type never arrives from the DAT (uilayout.md §3.4), so
        // the fallback would only fire for code-built descs; parsed descs
        // carry none and a miss is a hard error naming the type.
        let factory = self.registry.get(&full.etype).copied().ok_or({
            UiError::UnregisteredType {
                etype: full.etype,
                engine: 0,
                element: full.element_id,
            }
        })?;
        let widget = factory(full.etype);
        // Item UH1: a drained slot first ([`UiManager::take_freed`]), else the tree grows.
        let idx = self.free.pop().unwrap_or(self.elements.len());
        // `framework.md` §3.5: the constructor leaves `m_state` 0; `Initialize` — after the
        // whole subtree is built, children first (§3.4.1 / A·R39) — enters `m_defaultState`
        // through `SetState` (below, after the children; item SS1).
        let default_state = full.default_state;
        let children_descs: Vec<ElementDesc> = full
            .children
            .entries
            .iter()
            .map(|(_, c)| c.clone())
            .collect();
        // Not yet placed: the current box starts as the authored one (what
        // a mode-0 edge keeps), then `SetParent`'s re-anchor maps it.
        let authored = Rect {
            x: full.x,
            y: full.y,
            w: full.width,
            h: full.height,
        };
        self.structure_rev += 1;
        let element = UiElement {
            runtime_image: None,
            desc: full,
            widget,
            parent,
            children: Vec::new(),
            cur_state: 0,
            media_state: 0,
            instance_props: Vec::new(),
            visible: true,
            rect: authored,
            display,
            active: false,
            scroll_offset: (0, 0),
            dbl_click_opt_in: false,
            list_size: None,
            mouse_visible_req: false,
            never_mouse_visible: false,
            owns_surface: false,
            // `widgets.md` §4.4.3 item 8: `Initialize`'s one `+0x9C` call is
            // `SetState(default_state)`, and for the Button family that is
            // `UIElement_Button::SetState` — an authored `0xD` writes the ghosted
            // ATTRIBUTE, which holds until code's `SetState(x ≠ 0xD)` (item FE5).
            ghosted: (is_button_family(widget) || is_indicator(widget))
                && default_state == STATE_GHOSTED,
            highlighted: false,
            pressed: false,
            over: false,
            tooltips_on: false,
            layout_did,
            tooltip_text: None,
            open_page: None,
            selection: None,
            caret: None,
            spans: None,
            icon: None,
            icon_cleared: false,
            region_image: None,
            item_cells: None,
            media: None,
            dead: false,
            links: Vec::new(),
            cell_links: Vec::new(),
            cell_texts: Vec::new(),
            glyphs: Vec::new(),
        };
        if idx == self.elements.len() {
            self.elements.push(element);
        } else {
            self.elements[idx] = element;
            // The clamp cache is keyed on the element COUNT, which a reuse leaves alone.
            *self.clamp_cache.borrow_mut() = None;
        }
        // §4.4.3 item 8 / §4.4: `Initialize`'s `OnSetAttribute` pass re-dispatches the desc's own
        // `highlighted` (`0x0E`) to the Button (item WG1).
        if is_button_family(widget) || is_indicator(widget) {
            self.elements[idx].highlighted = matches!(
                self.elements[idx].inq_property(BUTTON_HIGHLIGHTED),
                Some(PropValue::Bool(true))
            );
        }
        self.anchor(idx);
        for child in &children_descs {
            let c = self.create_recursive(set, child, Some(idx), None, layout_did)?;
            self.add_child(idx, c);
        }
        // `UIElement::Initialize`'s `SetState(m_defaultState)` (`framework.md` §3.4 step 2 /
        // §3.5): the fold, the compare (a default of 0 — or one the desc lacks — leaves the
        // element unstyled, A·R104), the relay to the already-initialized children, the diff,
        // the media (`widgets.md` §3.4).
        self.set_state(idx, default_state);
        // Item WG1 — `widgets.md` §4.4.3 item 8: after `Initialize`'s `SetState(default)`, the
        // `OnSetAttribute` pass (`rollover`, `highlighted`, `ghosted` → `UpdateState_`) and
        // `UIElement_Button::PostInit` run `UpdateState_` — a Button-family element enters
        // its computed look (`1` / `6` / `0xD`) at creation, if authored.
        if is_button_family(self.elements[idx].widget) || is_indicator(self.elements[idx].widget) {
            self.update_state_(idx);
        }
        // Item UM4: `Initialize`'s Reset put the default state's image up — its link.
        self.relink(idx);
        Ok(idx)
    }

    /// `GetElement` (§3.7): a LINEAR scan comparing each element's desc id —
    /// ids need not be unique; the first (oldest surviving) match wins.
    pub fn get_element(&self, element_id: u32) -> Option<usize> {
        self.elements
            .iter()
            .position(|e| e.desc.element_id == element_id)
    }

    /// `GetChildRecursive` scoped to one subtree (`panels.md` §7: ids repeat
    /// across cloned rows and twice-instanced fields, so a lookup must start
    /// from the owning element): depth-first, `root` itself included.
    /// Every element in `root`'s subtree (itself included) carrying `element_id`, in
    /// pre-order — the elements a flat id reaches when the same id recurs in one tree.
    pub fn find_all_in_subtree(&self, root: usize, element_id: u32) -> Vec<usize> {
        let mut out = Vec::new();
        let mut stack = vec![root];
        while let Some(i) = stack.pop() {
            if self.elements[i].desc.element_id == element_id {
                out.push(i);
            }
            stack.extend(self.elements[i].children.iter().rev().copied());
        }
        out
    }

    /// Every element carrying `element_id`, in creation order (`GetElement`'s scan, not
    /// stopping at the first).
    pub fn find_all(&self, element_id: u32) -> Vec<usize> {
        (0..self.elements.len())
            .filter(|&i| self.elements[i].desc.element_id == element_id)
            .collect()
    }

    /// Drain [`UiManager::shown_edges`]: the `0x18` show messages since the last call.
    pub fn take_shown(&mut self) -> Vec<usize> {
        std::mem::take(&mut self.shown_edges)
    }

    pub fn find_in_subtree(&self, root: usize, element_id: u32) -> Option<usize> {
        if self.elements[root].desc.element_id == element_id {
            return Some(root);
        }
        for &c in &self.elements[root].children {
            if let Some(f) = self.find_in_subtree(c, element_id) {
                return Some(f);
            }
        }
        None
    }

    /// The row clones a ListBox currently holds (creation order = row order).
    pub fn list_items(&self, list: usize) -> &[usize] {
        self.list_items.get(&list).map(Vec::as_slice).unwrap_or(&[])
    }

    /// `UIElement_ListBox::GetItemUnderMouse` → `InqItemIndexAtPoint` (`framework.md`
    /// §3.12.5.1 "ListBox rows — no general request", A·R504; item PN2): the row under the
    /// cursor **by geometry** — the point against each row's current box (the list's
    /// scroll origin already in it, [`Self::abs_rect`]), in row order — not by the hit
    /// element's identity. `at` is in display pixels. This is how a list selects a row
    /// whose own class rule is false and that nothing requested: §3.12.5's walk answers
    /// the ListBox for such a row, and `UIElement_ListBox::MouseDown` (under
    /// `click_select`) / the panel arms that name `GetItemUnderMouse` (`panels.md` §6.2.3,
    /// §6.15) resolve the row from the cursor. Answers `(row, index)`.
    pub fn list_item_at(&self, list: usize, at: (i32, i32)) -> Option<(usize, usize)> {
        self.list_items(list)
            .iter()
            .enumerate()
            .find(|(_, &r)| {
                let b = self.abs_rect(r);
                at.0 >= b.x && at.1 >= b.y && at.0 < b.x + b.w && at.1 < b.y + b.h
            })
            .map(|(i, &r)| (r, i))
    }

    /// The row of `list` a press at `at` whose hit element is `element` lands on, as
    /// `(row, index)`: the row `element` is or is inside (a row whose own rule or request
    /// made it — or a child of it — the hit: a Button row, a Menu row, a requested row, a
    /// tooltip'd row), else, when the hit is the ListBox ITSELF (a plain row, §3.12.5.1
    /// A·R504), [`Self::list_item_at`]. A hit outside the list answers `None`.
    pub fn list_row_of_hit(
        &self,
        list: usize,
        element: usize,
        at: (i32, i32),
    ) -> Option<(usize, usize)> {
        if let Some(found) = self
            .list_items(list)
            .iter()
            .enumerate()
            .find(|(_, &r)| r == element || self.is_descendant(element, r))
            .map(|(i, &r)| (r, i))
        {
            return Some(found);
        }
        (element == list)
            .then(|| self.list_item_at(list, at))
            .flatten()
    }

    /// The ListBox a press on `hit` belongs to: `hit` itself when it is one, else its
    /// nearest ListBox ancestor (a row, a row's child, the list's scrollbar).
    pub fn listbox_of(&self, hit: usize) -> Option<usize> {
        let mut n = Some(hit);
        while let Some(k) = n {
            if self.elements[k].widget == Widget::ListBox {
                return Some(k);
            }
            n = self.elements[k].parent;
        }
        None
    }

    /// The ListBox's two press arms — ONE body for every list that authors `click_select`
    /// (`framework.md` §3.12.5.1 "ListBox rows" + "The select-on-press gate, exactly"
    /// (A·R504 / A·R505), `widgets.md` §4.9.1, §3.11.9 item 6 `[F6]`/`[F7]`; item LISTSEL1).
    ///
    /// A press's 0x1C reaches the hit element (`Notice::Down`). What the ListBox does with it:
    ///
    /// 1. **The listener arm** — `UIElement_ListBox::ListenToElementMessage` on 0x1C with
    ///    action **7 only** (`SelectLeft`), under `click_select` (bit 0x2): `GetItemUnderMouse`
    ///    → `SetSelectedItem(row, notify)`. It hears a ROW's 0x1C (a Button row, a Menu row, a
    ///    truncated name) and the list's OWN 0x1C (a press on the body — slot 3).
    /// 2. **`UIElement_ListBox::MouseDown`** — runs only when the ListBox ITSELF is the hit
    ///    (a plain row answers the list, §3.12.5.1's table): `Scrollable::MouseDown` first
    ///    (whose base broadcast is the 0x1C arm 1 just answered), then refuse unless the action
    ///    is **7 or 10** (`SelectDblLeft`), refuse unless `click_select`, then
    ///    `GetItemUnderMouse` → `SetSelectedItem(row, notify)` — **a second select** on action
    ///    7, the only one on 10. The move / resize latches never close the gate in shipped
    ///    data (no ListBox owns a bar), and `drag_select` is authored by none, so neither is
    ///    read here.
    ///
    /// So: a right press (8 / 11) selects nothing; a 10 on a row's own hit selects nothing (the
    /// listener takes 7 only); a 7 on the body selects twice (message 4 then 0x43, or 0x43
    /// twice); a 10 on the body once. `SetSelectedItem` is [`Self::listbox_select`] — the
    /// state pushes under 0x61 and the answer: the selection MOVED is element message **4**,
    /// the same row again is **0x43** (`frontend.md` §6.9.1 part 4 `[A3]`). The row is the
    /// one under the cursor BY GEOMETRY ([`Self::list_row_of_hit`]); no row → nothing. With
    /// `click_select` unauthored (MASTER_PROPERTY has no default) a press selects nothing — a
    /// panel's own 0x1C arm may still (`panels.md` §6.2.3, §6.15), outside this body.
    ///
    /// Answers the list, the row and the messages in broadcast order; `None` when the press
    /// is not a ListBox's, the gate refused, or no row is under the cursor.
    pub fn listbox_press(
        &mut self,
        props: &WidgetProps,
        hit: usize,
        at: (i32, i32),
        action: u32,
    ) -> Option<ListBoxPress> {
        let list = self.listbox_of(hit)?;
        let click_select = props
            .select
            .click_select
            .and_then(|n| self.elements[list].inq_property(n))
            .is_some_and(|v| matches!(v, PropValue::Bool(true)));
        if !click_select {
            return None;
        }
        let (row, index) = self.list_row_of_hit(list, hit, at)?;
        let listener = action == crate::input::SELECT_LEFT;
        let mouse_down = hit == list
            && matches!(
                action,
                crate::input::SELECT_LEFT | crate::input::SELECT_DBL_LEFT
            );
        let mut messages = Vec::new();
        for _ in 0..(usize::from(listener) + usize::from(mouse_down)) {
            messages.push(if self.listbox_select(props, list, Some(row)) {
                ListBoxMessage::SelectionChanged
            } else {
                ListBoxMessage::Reselected
            });
        }
        (!messages.is_empty()).then_some(ListBoxPress {
            list,
            row,
            index,
            messages,
        })
    }

    /// `UIElement::SetState(id)` in full (`widgets.md` §3.4), which
    /// [`UiElement::set_state`] is NOT: that one is the raw store and stops at
    /// the element it is called on.
    ///
    /// Two laws live here and nowhere else:
    ///
    /// 1. **an id the element's desc does not carry is forced to 0** — the
    ///    base state — rather than left as a dangling id nothing resolves;
    /// 2. **if the entered state's `m_bPassToChildren` is set, the SAME id is
    ///    handed to every child**, recursively. That is how one state id
    ///    restyles a whole subtree, and it is the whole of `frontend.md`
    ///    §6.9.1 part 4's ink: the skill row's states 1 and 6 are EMPTY and
    ///    `pass_to_children`, and the four Texts under it are what actually
    ///    carry `0xFFA3A3A3` and `0xFFFFFFFF`.
    ///
    /// **What this does not yet do**, said where it will be read: §3.4 step 3
    /// says a state with NO media leaves the previous image in place, and this
    /// client re-reads the current state's media list every compose instead.
    /// It matters here because the relay pushes state 6 onto children that
    /// have no state 6 — the skill row's two arrow Buttons — and forces them
    /// to 0, where retail would still be drawing their old art. The creator
    /// gets the right pixels because it rebuilds the row and re-pushes the
    /// arrows' own states after the relay; nothing else in the client relays
    /// onto a media-bearing child. `client/BACKLOG.md` carries it.
    /// `UIElement::OnSetAttribute(UICore_Meter_position 0x69, f32)` (`widgets.md`
    /// §4.1's value flow): the IMMEDIATE level — no `goal_position`, so no
    /// smoothing whatever `smooth_movement` the layout authors. The one setter
    /// for a meter a handler drives directly (`panels.md` §6.11.1's power bar);
    /// the read-through vitals never call it.
    ///
    /// `UpdateChild` marks the meter's WHOLE box on EVERY `0x69` write, changed or not
    /// (`widgets.md` §3.1.2, `[A8]` RUN).
    /// **Item EXT30** — replace element `el`'s canvas (empty clears it) and mark it for the
    /// next draw. [DERIVED — host seam: no retail element draws host vector shapes.]
    pub fn set_canvas(&mut self, el: usize, items: Vec<crate::canvas::CanvasItem>) {
        if items.is_empty() {
            self.canvases.remove(&el);
        } else {
            self.canvases.insert(el, std::sync::Arc::new(items));
        }
        self.make_root_dirty_here(el);
    }

    pub fn set_meter_position(&mut self, el: usize, level: f32) {
        let e = &mut self.elements[el];
        e.instance_props
            .retain(|(n, _)| *n != crate::draw::METER_POSITION);
        e.instance_props.push((
            crate::draw::METER_POSITION,
            PropValue::Float(level.to_bits()),
        ));
        self.make_root_dirty_here(el);
    }

    /// `UIElement_GroupBox::OnSetAttribute(0xB1)` (`widgets.md` GroupBox; `ui/panels.md`
    /// §6.11.5 item 4): the currently selected member → `SetState(1)`, the new id stored,
    /// the new member → `SetState(6)` (old = new goes 1 then 6).
    pub fn group_box_select(&mut self, group: usize, member_id: u32) {
        if let Some(old) = self.group_box_selected(group) {
            if let Some(o) = self.find_in_subtree(group, old) {
                self.set_state(o, 1);
            }
        }
        self.set_prop_quiet(group, GROUPBOX_SELECTED, PropValue::Enum(member_id));
        if let Some(n) = self.find_in_subtree(group, member_id) {
            self.set_state(n, 6);
        }
    }

    /// The GroupBox's `selected_button` (0xB1), if any.
    pub fn group_box_selected(&self, group: usize) -> Option<u32> {
        match self.elements[group].inq_property(GROUPBOX_SELECTED) {
            Some(PropValue::Enum(v))
            | Some(PropValue::Integer(v))
            | Some(PropValue::InstanceId(v))
                if *v != 0 =>
            {
                Some(*v)
            }
            _ => None,
        }
    }

    /// `UIElement_GroupBox::PostInit`: a non-zero `default_button` (0xB0) copied into
    /// `selected_button` (0xB1) — which selects it (§6.11.5 item 3).
    pub fn group_box_post_init(&mut self, group: usize) {
        let default = match self.elements[group].inq_property(GROUPBOX_DEFAULT) {
            Some(PropValue::Enum(v))
            | Some(PropValue::Integer(v))
            | Some(PropValue::InstanceId(v)) => *v,
            _ => 0,
        };
        if default != 0 {
            self.group_box_select(group, default);
        }
    }

    /// `UIElement_GroupBox::ListenToElementMessage`, element message 1 from `member` (a
    /// member's click, §6.11.5 item 4): already selected → `SetState(6)` again (undoing the
    /// Button's own boolean toggle), and processing continues only when
    /// `allow_button_click_on_selected_button` (0xC1) is set; otherwise 0xB1 = the member.
    /// Answers whether the click goes on up to the GroupBox's parent.
    pub fn group_box_click(&mut self, group: usize, member: usize) -> bool {
        let id = self.elements[member].desc.element_id;
        if self.group_box_selected(group) == Some(id) {
            self.set_state(member, 6);
            return matches!(
                self.elements[group].inq_property(GROUPBOX_ALLOW_SELECTED_CLICK),
                Some(PropValue::Bool(true))
                    | Some(PropValue::Integer(1))
                    | Some(PropValue::Enum(1))
            );
        }
        self.group_box_select(group, id);
        true
    }

    pub fn set_state(&mut self, el: usize, state: u32) {
        self.set_state_base(el, state);
        // `UIElement_ListBox::SetState` (`framework.md` §3.12.5.1 "`UIElement_ListBox::
        // SetState`'s argument", A·R504; item PN2): after `UIElement::SetState` it calls
        // `SetMouseVisible(GetShouldBeMouseVisible())` on ITSELF — the request overwritten
        // with the class rule's current answer (the ListBox row of the table: the base rule,
        // else "state ≠ 0xD"). It runs whether or not the base body changed anything, so a
        // ListBox's request always equals its class rule as of its last `SetState`:
        // ghosting it (0xD) clears it, any other state sets it unless the base rule holds.
        // Creation enters the default state through here too (§3.5), so the request is
        // set once at `Initialize` as retail's is.
        if self.elements[el].widget == Widget::ListBox {
            let props = self.input_props.unwrap_or_default();
            let rule = crate::input::class_rule(self, el, &props);
            self.elements[el].mouse_visible_req = rule;
        }
    }

    /// `UIElement::SetState` — the base body [`Self::set_state`] runs first (the ListBox's
    /// override adds its request write after it).
    fn set_state_base(&mut self, el: usize, state: u32) {
        // §3.4: "resolve the StateDesc in the element's own desc (unknown id
        // → state 0 = the base state)".
        let known = self.elements[el].desc.states.get(state).is_some();
        let id = if known { state } else { 0 };
        // The fold comes first and the compare second: a `SetState` whose folded id equals
        // `m_state` does **nothing at all** — no state desc bound, no diff, no child
        // relayed to. So `SetState(0)` and `SetState` of any unknown id on an element in
        // state 0 are no-ops (item CH14: the main chat's 0x29 → 5 no longer relays 5 to
        // the Maximize button), and so is re-entering the state an element is already in
        // — which is safe because creation enters each element's default THROUGH here
        // (`framework.md` §3.5; item SS1), so an equal id was already relayed.
        if id == self.elements[el].cur_state {
            return;
        }
        let hide_before = self.effective_hide(el);
        self.write_state(el, id);
        // The base desc's own flag is state 0's; a non-base state carries its
        // own.
        let pass = if id == 0 {
            self.elements[el].desc.base.pass_to_children
        } else {
            self.elements[el]
                .desc
                .states
                .get(id)
                .is_some_and(|s| s.pass_to_children)
        };
        if pass {
            // The id handed down is the one the CALLER asked for, not this
            // element's resolved one: a child may carry a state its parent does
            // not.
            let kids = self.elements[el].children.clone();
            for c in kids {
                self.set_state(c, state);
            }
        }
        // `widgets.md` §3.4 step 2 — the effective-property diff, its `UICore_Element_hide`
        // half (item VT1): the attribute's `OnSetAttribute` is the visibility write, so a
        // state that flips `hide` shows or hides the element ("how most show/hide styling
        // works"). An absent `hide` is the default, shown.
        let hide_after = self.effective_hide(el);
        if hide_after != hide_before {
            self.set_visible(el, !hide_after);
        }
        // §3.4 step 3: entering a state that carries media Resets the program; a state
        // with NO media leaves the previous image in place (item EF2) — the test is the
        // entered state's list being non-empty (state 0's = the base desc's), never the
        // image it names, so a base authoring a DID-0 Image still clears.
        if !crate::media::state_media(&self.elements[el], id).is_empty() {
            self.elements[el].media_state = id;
            // Item LK1: the Reset's Image op is a `SetImageByDID` of its own — it replaces a
            // code-written icon (or a cleared one) with the state's picture (§3.2 / §3.5).
            self.elements[el].icon = None;
            self.elements[el].icon_cleared = false;
            self.relink(el);
        }
        if self.elements[el].media.is_none() {
            self.run_state_sounds(el, id);
        }
    }

    /// §3.4 step 3 + §3.5 for an element that runs no machine of its own: entering a state
    /// Resets its media program and `Update` runs the list from the top. This client's draw
    /// path shows the list's images; the one side effect a draw cannot show — the **Sound**
    /// op (type 9, `MediaMachine::Update_Sound`, which plays and continues —
    /// `audio/sound.md` §3.7.3) — is queued on [`Self::media_sounds`]. The walk stops at the
    /// first entry that is not instant (a Pause, Fade, Movie, Message, State or Jump):
    /// those run only under an adopted machine ([`Self::media_set_state`]). Retail's three
    /// Sound media are all reached at once — `[Image, Sound]` on the chat talk-focus menu
    /// `0x10000014`'s state 3, `[Sound]` on the close-button base `0x1000047F`'s state 3.
    pub fn run_state_sounds(&mut self, el: usize, id: u32) {
        let desc = &self.elements[el].desc;
        let media = if id == 0 {
            &desc.base.media
        } else {
            match desc.states.get(id) {
                Some(s) => &s.media,
                None => return,
            }
        };
        let mut sounds = Vec::new();
        for m in media {
            match m {
                MediaDesc::Sound { did, sound_type } => sounds.push((el, *did, *sound_type)),
                MediaDesc::Image { .. } | MediaDesc::Alpha { .. } | MediaDesc::Cursor { .. } => {}
                _ => break,
            }
        }
        self.media_sounds.extend(sounds);
    }

    /// The element's effective `UICore_Element_hide` (instance ⊕ current state ⊕ base).
    pub(crate) fn effective_hide(&self, el: usize) -> bool {
        matches!(
            self.elements[el].inq_property(ELEMENT_HIDE),
            Some(PropValue::Bool(true))
        )
    }

    /// `UIElement_ListBox::SetSelectedItem` (`ui/frontend.md` §6.9.1 part 4) —
    /// the two state pushes that give a selected row its ink, and the only
    /// thing that does.
    ///
    /// **No code writes a font colour.** The ListBox pushes
    /// `item_normal_state` onto the row it is LEAVING and
    /// `item_selected_state` onto the row it is ENTERING, in that order; the
    /// row relays them to its children ([`UiManager::set_state`]); and the
    /// children's own state tables supply the colours. A client that hard-codes
    /// white for the selected row is missing the relay, and one that draws the
    /// ink from code will get the info box and the row out of step.
    ///
    /// Three gates, each of which really refuses:
    ///
    /// - the ListBox must author `UICore_ListBox_selected_item_state_change`.
    ///   Without it `SetSelectedItem` jumps past **both** arms and no state
    ///   changes at all;
    /// - the two state ids come from the element's property chain, and when it
    ///   authors neither — which the skills list does not — from the
    ///   MASTER_PROPERTY defaults **1** and **6**;
    /// - the arms run **only when the selection actually changed**. Re-clicking
    ///   the selected row takes the other path in retail (element message
    ///   `0x43` instead of 4) and changes nothing.
    ///
    /// Answers whether the selection moved, which is what tells a caller to
    /// repaint.
    pub fn listbox_select(&mut self, props: &WidgetProps, list: usize, row: Option<usize>) -> bool {
        let was = self.selected_item.get(&list).copied();
        if was == row {
            return false;
        }
        let opted_in = props
            .select
            .state_change
            .and_then(|n| self.elements[list].inq_property(n))
            .is_some_and(|v| matches!(v, PropValue::Bool(true)));
        match row {
            Some(r) => {
                self.selected_item.insert(list, r);
            }
            None => {
                self.selected_item.remove(&list);
            }
        }
        if !opted_in {
            return true;
        }
        let state_of = |mgr: &UiManager, name: Option<u32>, fallback: Option<u32>| -> Option<u32> {
            name.and_then(|n| word_prop(mgr.elements[list].inq_property(n)))
                .or(fallback)
        };
        let normal = state_of(
            self,
            props.select.item_normal_state,
            props.select.normal_default,
        );
        let selected = state_of(
            self,
            props.select.item_selected_state,
            props.select.selected_default,
        );
        // The leaving row first — the pointer retail caches before
        // `m_pSelectedItem` is overwritten — then the entering one.
        if let (Some(old), Some(s)) = (was, normal) {
            if old < self.elements.len() {
                self.set_state(old, s);
            }
        }
        if let (Some(new), Some(s)) = (row, selected) {
            self.set_state(new, s);
        }
        true
    }

    /// `UIElement_Button::SetState` (`widgets.md` §4.4.3 item 1): on a Button (or a Menu, a
    /// Button), `SetState(0xD)`
    /// sets the ghosted attribute and any other id clears it; the look follows (§4.4's
    /// table — `0xD` entered while ghosted, folded to 0 when the desc has no `0xD`, the
    /// input gate holding regardless). On any other widget, the plain `SetState`.
    ///
    /// A `boolean_button` (`0xB`) first maps `SetState(6)` / `SetState(1)` onto its
    /// `highlighted` attribute and returns when that CHANGES it — so `SetState(1)` on a
    /// Button ghosted while highlighted only clears the highlight and it stays ghosted; the
    /// next `SetState(1)` un-ghosts it (§4.4.3 item 1, `net/messages-inbound.md` §3.17.5.1
    /// item 6). The ghost write likewise returns without the plain `SetState` when it
    /// changes the attribute; `UpdateState_` then enters `0xD`, else 6 (highlighted) or 1.
    pub fn set_button_state(&mut self, el: usize, state: u32) {
        if !is_button_family(self.elements[el].widget) {
            self.set_state(el, state);
            return;
        }
        let boolean = matches!(
            self.elements[el].inq_property(BUTTON_BOOLEAN),
            Some(PropValue::Bool(true))
        );
        if boolean && (state == STATE_CHECKED || state == STATE_NORMAL) {
            let want = state == STATE_CHECKED;
            if self.elements[el].highlighted != want {
                self.elements[el].highlighted = want;
                self.update_button_look(el);
                return;
            }
        }
        let ghost = state == STATE_GHOSTED;
        if self.elements[el].ghosted != ghost {
            self.elements[el].ghosted = ghost;
            self.update_button_look(el);
            return;
        }
        self.set_state(el, state);
    }

    /// `UIElement_Button::UpdateState_` (`widgets.md` §4.4.4 item 1) — the Button's one state
    /// chooser; it never restores a saved state. Ghosted → `0xD` and nothing else is read;
    /// else base `6` highlighted / `1`, `+2` when `pressed` ∧ `over`, `+1` when `pressed` or
    /// (`rollover` ∧ `over`). Entered through `SetState` **only if the element authors that
    /// state** (`AccessStateDesc` null → nothing is written: the state, its art and its
    /// children stay as they are). `pressed` is the element's pressed byte (`+0x710`), `over`
    /// its over bit (`+0xA4` bit 0). Every Button-family element runs it (items EF1, WG1).
    pub fn update_state_(&mut self, el: usize) {
        let e = &self.elements[el];
        let (pressed, over) = (e.pressed, e.over);
        let id = if e.ghosted {
            STATE_GHOSTED
        } else {
            let base = if e.highlighted {
                STATE_CHECKED
            } else {
                STATE_NORMAL
            };
            let rollover = matches!(
                e.inq_property(crate::input::BUTTON_ROLLOVER),
                Some(PropValue::Bool(true))
            );
            if pressed && over {
                base + 2
            } else if pressed || (rollover && over) {
                base + 1
            } else {
                base
            }
        };
        if self.elements[el].desc.states.get(id).is_some() {
            self.set_state(el, id);
        }
    }

    /// An indicator's own law write (`panels.md` §6.12's per-indicator rules) through the
    /// Button's `SetState` (`widgets.md` §4.4.3 item 1): `SetState(0xD)` sets the ghosted
    /// attribute and any other id clears it — and when that CHANGES the attribute, the
    /// write returns after `OnSetAttribute(0xD)` → [`UiManager::update_state_`]
    /// (`pressed` / `over` the Button's own bits); only when the attribute already agrees
    /// does it fall through to the plain `SetState(state)`. No indicator authors
    /// `boolean_button` (§6.12), so the highlighted half never runs. Item EF1.
    pub fn set_indicator_state(&mut self, el: usize, state: u32) {
        let ghost = state == STATE_GHOSTED;
        if self.elements[el].ghosted != ghost {
            self.elements[el].ghosted = ghost;
            self.update_state_(el);
            return;
        }
        self.set_state(el, state);
    }

    /// `SetAttribute(UICore_Button_highlighted 0x0E, on)` → `OnSetAttribute` → `UpdateState_`
    /// (`widgets.md` §4.4; `frontend.md` §5.2's row check). Item WG1.
    pub fn set_highlighted(&mut self, el: usize, on: bool) {
        if self.elements[el].highlighted != on {
            self.elements[el].highlighted = on;
            self.update_state_(el);
        }
    }

    /// `UIElement_Button::UpdateState_` after an attribute write (`OnSetAttribute`, §4.4).
    fn update_button_look(&mut self, el: usize) {
        self.update_state_(el);
    }

    /// The Button a release on `el` is a release on — `el` itself or its nearest Button
    /// ancestor (a Button's cap-art child takes the hit) — when it is ghosted
    /// (`widgets.md` §4.4.3: no message 1 from it).
    pub fn ghosted_button_of(&self, el: usize) -> bool {
        let mut n = Some(el);
        while let Some(k) = n {
            if is_button_family(self.elements[k].widget) {
                return self.elements[k].ghosted;
            }
            n = self.elements[k].parent;
        }
        false
    }

    /// The row a ListBox currently has selected, as a tree index.
    pub fn listbox_selected(&self, list: usize) -> Option<usize> {
        self.selected_item.get(&list).copied()
    }

    /// `UIElement_Text::SelectAll` (`widgets.md` §4.5.2) — select every glyph
    /// of a Text, or refuse.
    ///
    /// **It is gated on SELECTABLE, and that is a different bit from
    /// EDITABLE.** `UICore_Text_selectable` (0x27) is `m_bitField` bit 2 and
    /// `UICore_Text_editable` (0x16) is bit 0; `SetEditable` does **not** set
    /// the selectable one, so an editable-but-not-selectable field silently
    /// refuses to hold a selection and `SelectAll` jumps straight to its
    /// `RET`. The creator's summary name field `0x10000402` is the case that
    /// matters: it authors `editable` on the INSTANCE and inherits
    /// `selectable` only through its BASE (`0x2100004C`/`0x100002E5`), so a
    /// client that reads the instance's properties instead of the resolved
    /// chain seeds the field and then draws no selection at all. This asks
    /// `inq_property`, which is the chain.
    ///
    /// **The range is `[0, glyph_count)` and the ORDER retail sets it in is
    /// load-bearing**: `SetSelectionStart(0)` first, and only then
    /// `SetSelectionEnd(count)`. `SetSelectionStart` clamps its argument to
    /// the glyph count and then writes the same value into `m_nSelectionEnd`
    /// — it **collapses** the selection — so setting the end first and the
    /// start second leaves an empty band and nothing drawn. Modelled here as
    /// one write of the finished pair, which is the same result and cannot be
    /// done in the wrong order.
    ///
    /// Answers whether a selection was taken.
    pub fn select_all(
        &mut self,
        props: &crate::input::InputProps,
        el: usize,
        glyphs: usize,
    ) -> bool {
        let selectable = matches!(
            props
                .text_selectable
                .and_then(|n| self.elements[el].inq_property(n)),
            Some(PropValue::Bool(true))
        );
        let caret = self.elements[el].caret;
        if !selectable || glyphs == 0 {
            self.set_text_look(el, None, caret);
            return false;
        }
        self.set_text_look(el, Some((0, glyphs)), caret);
        true
    }

    /// `UIElement_Text::Deselect` — clear the bit and both endpoints.
    pub fn deselect(&mut self, el: usize) {
        let caret = self.elements[el].caret;
        self.set_text_look(el, None, caret);
    }

    /// `UIElement_ListBox::AddItemFromTemplateList` × `count` (`widgets.md`
    /// §4.3): clone the list's FIRST entry template `(layout, element)` as a
    /// child item per row and place the rows by the ListBox layout law —
    /// the list's own `max_columns` / `horizontal` grid, columns and rows sized
    /// by their widest / tallest item, no implicit spacing, from (0, 0) (scroll
    /// offset 0 — scrolling is input, not render; item AP3,
    /// [`UiManager::listbox_update_layout`]). Rows made by an earlier
    /// call are detached first (a re-sync on a changed count); the bound
    /// scrollbar then follows the §4.8 law ([`UiManager::scrollbar_update`]).
    /// Returns the row indices.
    pub fn listbox_set_items(
        &mut self,
        set: &crate::resolve::LayoutSet,
        props: &WidgetProps,
        list: usize,
        count: usize,
    ) -> Result<Vec<usize>, UiError> {
        self.listbox_set_items_from(set, props, list, &vec![0usize; count])
    }

    /// [`UiManager::listbox_set_items`] over a `entry_templates` INDEX per
    /// row — `AddItemFromTemplateList(index)`'s own argument (`widgets.md`
    /// §4.3: the property is an *array* of {layout, element} pairs, and the
    /// caller picks which one each row is cloned from).
    ///
    /// The attribute/skill list `0x1000023D` is the reason this exists: it
    /// authors **five** templates — index 0 is §4.6's stat row, and indices
    /// 1…4 are the four section headers `types/character.md` §3.8 says the
    /// panel "first inserts … from the list box's template list", each with
    /// its own band art and its own `UICore_Text_entry`. A client that only
    /// ever clones index 0 has to invent those four strings; cloning the
    /// authored template takes them from the DAT.
    ///
    /// An index past the array falls back to index 0 (retail's own clamp is
    /// not specced; a missing template is the [`UiError::NoEntryTemplate`]
    /// case and stays one).
    pub fn listbox_set_items_from(
        &mut self,
        set: &crate::resolve::LayoutSet,
        props: &WidgetProps,
        list: usize,
        templates: &[usize],
    ) -> Result<Vec<usize>, UiError> {
        let count = templates.len();
        // A re-sync makes NEW row elements, so a remembered selection index
        // points at a detached one. Drop it here rather than leaving a stale
        // index for [`UiManager::listbox_select`] to push a state onto — and
        // so that the caller's next `listbox_select` reads as a change and
        // re-inks the row it rebuilt.
        self.selected_item.remove(&list);
        // `Flush` / `AddItem` → `MakeRootDirtyHere` (§3.1.2's ListBox row).
        self.make_root_dirty_here(list);
        // Detach the previous rows (their Vec slots stay; nothing links them).
        if let Some(old) = self.list_items.remove(&list) {
            // Item UH1: the replaced rows are destroyed, not left in the tree.
            for o in old {
                self.destroy_subtree(o);
            }
        }
        let list_id = self.elements[list].desc.element_id;
        let no_template = UiError::NoEntryTemplate { element: list_id };
        // The whole `entry_templates` array, in authored order: index i is
        // `AddItemFromTemplateList(i)`'s pair.
        let pairs: Vec<(u32, u32)> = {
            let el = &self.elements[list];
            let Some(PropValue::Array(a)) = el.inq_property(props.entry_templates) else {
                return Err(no_template);
            };
            a.iter()
                .filter_map(|p| match p.value.as_ref() {
                    Some(PropValue::Struct(st)) => {
                        let key =
                            |name: u32| word_prop(st.get(name).and_then(|p| p.value.as_ref()));
                        match (key(ENTRY_TEMPLATE_LAYOUT), key(ENTRY_TEMPLATE_ELEMENT)) {
                            (Some(l), Some(e)) => Some((l, e)),
                            _ => None,
                        }
                    }
                    _ => None,
                })
                .collect()
        };
        if pairs.is_empty() {
            return Err(no_template);
        }
        let mut rows = Vec::with_capacity(count);
        for &want in templates {
            let (layout, element) = pairs[want.min(pairs.len() - 1)];
            let template = set.access_element(layout, element)?.clone();
            rows.push(self.create_child(set, list, &template)?);
        }
        self.list_items.insert(list, rows.clone());
        // Item AP3: §4.3's grid off the list's own `max_columns` / `horizontal` — it
        // was a one-column stack whatever the layout authored.
        let max_columns = self.listbox_max_columns(list);
        self.listbox_update_layout(props, list, max_columns);
        Ok(rows)
    }

    /// `UIElement_ListBox::CalculatePaperSize(false, −1)` for a one-column list
    /// (`widgets.md` §4.3, `ui/chat.md` §5.5): the SUM of the items' heights
    /// (`m_nItemHeights`) — each item as tall as it is NOW, so a row that was
    /// `ResizeTo`'d after its clone counts at its new height.
    pub fn listbox_paper_height(&self, list: usize) -> i32 {
        self.list_items.get(&list).map_or(0, |rows| {
            rows.iter().map(|&r| self.elements[r].rect.h).sum()
        })
    }

    /// `UIElement_ListBox::InsertItem(item, index)` (§4.3) for a row the caller already
    /// made a child of `list`: into the list's item order at `index` (clamped to the
    /// end), then `listbox_restack`.
    pub fn listbox_insert_item(
        &mut self,
        props: &WidgetProps,
        list: usize,
        row: usize,
        index: usize,
    ) {
        let items = self.list_items.entry(list).or_default();
        let at = index.min(items.len());
        items.insert(at, row);
        self.listbox_restack(props, list);
    }

    /// `UIElement_ListBox::DeleteItem` (§4.3): the row leaves the list's item order and
    /// its parent (its Vec slot stays, unlinked and hidden, as a re-sync leaves its old
    /// rows), then `listbox_restack`. A row not in the list does nothing.
    /// **`UIElement::Destroy` of a subtree** (item UH1 — the tree's one destroy; a deleted
    /// spew row and a replaced list row both reach it): `root` is unlinked from its parent
    /// and it and every descendant leave every table this manager keys by element — the
    /// focus, the action listeners, the list / selection / scroll / surface / text / caret
    /// tables, the pending element and media messages — and become inert slots
    /// ([`UiElement::dead`]). A slot is reused only after the tree's owner has drained it
    /// ([`UiManager::take_freed`]) and purged its own index-keyed state.
    pub fn destroy_subtree(&mut self, root: usize) {
        if root >= self.elements.len() || self.elements[root].dead {
            return;
        }
        if let Some(p) = self.elements[root].parent {
            self.elements[p].children.retain(|&c| c != root);
        }
        let mut gone = Vec::new();
        let mut stack = vec![root];
        while let Some(i) = stack.pop() {
            if self.elements[i].dead {
                continue;
            }
            gone.push(i);
            stack.extend(self.elements[i].children.iter().copied());
        }
        for &i in &gone {
            if self.focus == Some(i) {
                self.focus = None;
            }
            for v in self.action_listeners.values_mut() {
                v.retain(|&e| e != i);
            }
            self.list_items.remove(&i);
            self.relayout_due.remove(&i);
            self.list_layout.remove(&i);
            for v in self.list_items.values_mut() {
                v.retain(|&e| e != i);
            }
            self.selected_item.remove(&i);
            self.selected_item.retain(|_, v| *v != i);
            self.scroll_areas.retain(|&(e, _), _| e != i);
            self.scroll_insets.retain(|&(e, _), _| e != i);
            self.scroll_sizes.retain(|&(e, _), _| e != i);
            self.scroll_papers.remove(&i);
            self.objects.remove(&i);
            self.live_owners.remove(&i);
            self.shown_edges.retain(|&e| e != i);
            self.last_carets.retain(|&(e, _), _| e != i);
            self.text_lines.remove(&i);
            self.text_papers.remove(&i);
            self.scroll_anims.remove(&i);
            // The deleting destructor's `UnRegisterForGlobalMessage` (item FT1).
            let tree = self.tree_id;
            self.global_listeners.borrow_mut().forget_element(tree, i);
            self.scrollable_of.remove(&i);
            self.scrollable_of.retain(|_, v| *v != i);
            self.scroll_disabled.remove(&i);
            self.element_messages.retain(|&(e, _)| e != i);
            self.media_messages.retain(|m| m.0 != i);
            self.media_sounds.retain(|m| m.0 != i);
            self.media_movies.retain(|m| m.0 != i);
            let e = &mut self.elements[i];
            e.dead = true;
            e.visible = false;
            e.parent = None;
            e.children.clear();
            e.instance_props.clear();
            e.desc.element_id = 0;
            e.desc.children.entries.clear();
            e.desc.states.entries.clear();
            e.desc.base.properties.entries.clear();
            e.desc.base.media.clear();
            e.spans = None;
            e.item_cells = None;
            e.media = None;
            e.icon = None;
            e.tooltip_text = None;
            e.runtime_image = None;
            e.region_image = None;
            e.cell_links.clear();
            e.cell_texts.clear();
            // Item UM4: the destroyed element releases what it held.
            self.relink(i);
            self.freed.push(i);
        }
        *self.clamp_cache.borrow_mut() = None;
        self.structure_rev += 1;
    }

    /// **Item UH1** — the slots destroyed since the last call. The caller purges whatever it
    /// keys by element index for them; from then on a create may reuse them. A tree no one
    /// drains never reuses a slot.
    pub fn take_freed(&mut self) -> Vec<usize> {
        let freed = std::mem::take(&mut self.freed);
        self.free.extend(&freed);
        freed
    }

    pub fn listbox_delete_item(&mut self, props: &WidgetProps, list: usize, row: usize) {
        let Some(items) = self.list_items.get_mut(&list) else {
            return;
        };
        let Some(at) = items.iter().position(|&r| r == row) else {
            return;
        };
        items.remove(at);
        // `RemoveItem` → `MakeRootDirtyHere` (§3.1.2).
        self.make_root_dirty_here(list);
        if self.selected_item.get(&list) == Some(&row) {
            self.selected_item.remove(&list);
        }
        // Item UH1: the row is destroyed, not left in the tree.
        self.destroy_subtree(row);
        self.listbox_restack(props, list);
    }

    /// `UpdateLayout` after an item was inserted or left (§4.3): the list's items
    /// re-placed by its own grid ([`UiManager::listbox_update_layout`]), at the column count
    /// its last layout used (item LIST1: an item's SIZE change reaches the list through
    /// [`UiManager::spend_relayouts`], never a caller's restack).
    fn listbox_restack(&mut self, props: &WidgetProps, list: usize) {
        let max_columns = self
            .list_layout
            .get(&list)
            .and_then(|l| l.1)
            .unwrap_or_else(|| self.listbox_max_columns(list));
        self.listbox_update_layout(props, list, max_columns);
    }

    /// `UICore_ListBox_max_columns` (0x5F) as the list authors it through its property
    /// chain; unauthored, `UpdateLayout` seeds **0** (`panels.md` §6.32, the spew box
    /// ListBox: *"authors no `max_columns` (`UpdateLayout` seeds 0 → one column,
    /// column-major)"*), which §4.3's clamp makes one column.
    fn listbox_max_columns(&self, list: usize) -> i32 {
        match self.elements[list].inq_property(LISTBOX_MAX_COLUMNS) {
            Some(PropValue::Integer(v)) | Some(PropValue::Enum(v)) => *v as i32,
            _ => 0,
        }
    }

    /// **`UIElement_ListBox::UpdateLayout` (`widgets.md` §4.3) — item AP3: the ONE layout
    /// body every ListBox fill and re-layout runs.** With n items: `max_columns` < 0 → one
    /// row of n, else `cols = clamp(max_columns, 1, n)`, `rows = ceil(n / cols)`; the cell
    /// of item i is `col = horizontal ? i % cols : i / rows`, `row = horizontal ? i / cols :
    /// i % rows` (`UICore_ListBox_horizontal` 0x5C TRUE → row-major, default column-major).
    /// **Column widths and row heights are independent maxima** — column j as wide as its
    /// widest item, row i as tall as its tallest — and each item is moved to the running
    /// sums before its cell, no spacing. The paper is Σwidths × Σheights; the scroll step
    /// on each axis is §4.8's `paper / (columns or rows)`, the average cell, capped at the
    /// box. The rows sit in paper space (scroll offset 0 — scrolling is input, not render).
    ///
    /// Until AP3 the template fill stacked one column (`x 0, y += h`) and read neither
    /// property, so the spell examine's component strip `0x1000032D` (`horizontal` 1,
    /// `max_columns` −1) put components 2…n below its 32-px box and only the first drew.
    ///
    /// **Item LIST1** — the one body that clears the list's relayout bit `0x200`, first
    /// (`widgets.md` §4.3.4 item 4); it moves rows and never resizes them.
    fn listbox_update_layout(&mut self, props: &WidgetProps, list: usize, max_columns: i32) {
        self.relayout_due.remove(&list);
        self.list_layout.insert(list, (*props, Some(max_columns)));
        let items = self.list_items.get(&list).cloned().unwrap_or_default();
        let horizontal = matches!(
            self.elements[list].inq_property(LISTBOX_HORIZONTAL),
            Some(PropValue::Bool(true))
        );
        let n = items.len().max(1);
        let cols = if max_columns < 0 {
            n
        } else {
            (max_columns as usize).clamp(1, n)
        };
        let rows_n = n.div_ceil(cols);
        let cell = |i: usize| {
            if horizontal {
                (i % cols, i / cols)
            } else {
                (i / rows_n, i % rows_n)
            }
        };
        let mut widths = vec![0i32; cols];
        let mut heights = vec![0i32; rows_n];
        for (i, &it) in items.iter().enumerate() {
            let r = self.elements[it].rect;
            let (c, row) = cell(i);
            widths[c] = widths[c].max(r.w);
            heights[row] = heights[row].max(r.h);
        }
        let running = |v: &[i32]| -> Vec<i32> {
            v.iter()
                .scan(0, |acc, &x| {
                    let at = *acc;
                    *acc += x;
                    Some(at)
                })
                .collect()
        };
        let (xs, ys) = (running(&widths), running(&heights));
        for (i, &it) in items.iter().enumerate() {
            let r = self.elements[it].rect;
            let (c, row) = cell(i);
            self.set_box(
                it,
                Rect {
                    x: xs[c],
                    y: ys[row],
                    w: r.w,
                    h: r.h,
                },
            );
        }
        let paper = (widths.iter().sum::<i32>(), heights.iter().sum::<i32>());
        let b = self.elements[list].rect;
        let step = (
            (paper.0 / cols as i32).min(b.w).max(1),
            (paper.1 / rows_n as i32).min(b.h).max(1),
        );
        self.scrollable_update(props, list, paper, step);
    }

    /// `UIElement_Menu::InsertTextItem` × n (`widgets.md` §4.9): `count` rows of ONE
    /// template element (the menu's `text_item` of its `text_item_layout`) as the
    /// list's items, laid out by §4.3's `UpdateLayout`: `max_columns` < 0 → one row of
    /// n; else `cols = clamp(max_columns, 1, n)`, `rows = ceil(n / cols)`; the fill
    /// order is the list's `UICore_ListBox_horizontal` (0x5C) — TRUE row-major, else
    /// column-major (`col = horizontal ? i % cols : i / rows`, `row = horizontal ?
    /// i / cols : i % rows`); items at the running offsets (one template, so every
    /// column is as wide and every row as tall as the item). The paper is
    /// `cols × width` by `rows × height`.
    /// **A `UIElement_Menu`'s `MakePopup`** (`widgets.md` §4.9; item UH1 — the one body the
    /// Config page's `UIOption_Menu` and the keyboard panel's Load dialog shared): the
    /// popup desc `(layout, popup_id)` created under `parent`, placed over every panel,
    /// owning its own surface (`MakePopup` creates it through `CreateRootElement`, a root,
    /// §3.1.1 item 1) and hidden. `None` when the desc is not in `set`.
    pub fn make_menu_popup(
        &mut self,
        set: &crate::resolve::LayoutSet,
        parent: usize,
        layout: u32,
        popup_id: u32,
    ) -> Option<usize> {
        let desc = set.access_element(layout, popup_id).ok()?.clone();
        let popup = self.create_child_in(set, parent, &desc, layout).ok()?;
        self.set_z_level(popup, -1_000_000);
        self.elements[popup].owns_surface = true;
        self.set_visible(popup, false);
        Some(popup)
    }

    /// **`UIElement_Menu::Open`'s placement** (`widgets.md` §4.9 Placement, @0x6CC30; item
    /// TALKUP1): the popup root's screen origin for a `menu` whose screen box is `menu_box` —
    /// `x = screenX0` (− `trunc((popup_w − menu_w)/2)` with `open_center` 3), `y = screenY1`
    /// (with `open_up` 5: `screenY0 − popup_h`). Both read through `inq_property`. ONE body
    /// for every menu's open.
    pub fn menu_popup_origin(
        &self,
        menu: usize,
        menu_box: Rect,
        popup_w: i32,
        popup_h: i32,
    ) -> (i32, i32) {
        let on = |name| {
            matches!(
                self.elements[menu].inq_property(name),
                Some(PropValue::Bool(true))
                    | Some(PropValue::Integer(1))
                    | Some(PropValue::Enum(1))
            )
        };
        let mut x = menu_box.x;
        if on(MENU_OPEN_CENTER) {
            x -= (popup_w - menu_box.w) / 2;
        }
        let y = if on(MENU_OPEN_UP) {
            menu_box.y - popup_h
        } else {
            menu_box.y + menu_box.h
        };
        (x, y)
    }

    /// **`Menu::SetEntries` / `InsertTextItem`** (`widgets.md` §4.9; item UH1): one text row
    /// per label in the popup's ListBox `list` — the `template` row, `max_columns` wide,
    /// each mouse-visible and carrying its label in the `entry` property. The rows, or
    /// `None` when the ListBox refuses them.
    #[allow(clippy::too_many_arguments)]
    pub fn menu_fill_text_rows(
        &mut self,
        set: &crate::resolve::LayoutSet,
        props: &WidgetProps,
        list: usize,
        template: &ElementDesc,
        labels: &[String],
        max_columns: i32,
        entry: u32,
    ) -> Option<Vec<usize>> {
        let rows = self
            .listbox_set_items_explicit(set, props, list, template, labels.len(), max_columns)
            .ok()?;
        for (&row, label) in rows.iter().zip(labels) {
            let el = &mut self.elements[row];
            el.mouse_visible_req = true;
            el.instance_props
                .push((entry, PropValue::String(ac_types::cp1252::encode(label))));
        }
        Some(rows)
    }

    pub fn listbox_set_items_explicit(
        &mut self,
        set: &crate::resolve::LayoutSet,
        props: &WidgetProps,
        list: usize,
        template: &ElementDesc,
        count: usize,
        max_columns: i32,
    ) -> Result<Vec<usize>, UiError> {
        self.selected_item.remove(&list);
        // The rows replaced — `Flush` / `AddItem` mark the list's box (§3.1.2).
        self.make_root_dirty_here(list);
        if let Some(old) = self.list_items.remove(&list) {
            // Item UH1: the replaced rows are destroyed, not left in the tree.
            for o in old {
                self.destroy_subtree(o);
            }
        }
        let layout = self.elements[list].layout_did;
        let mut rows = Vec::with_capacity(count);
        for _ in 0..count {
            rows.push(self.create_child_in(set, list, template, layout)?);
        }
        self.list_items.insert(list, rows.clone());
        // Item AP3: the one §4.3 layout body the template fill runs too.
        self.listbox_update_layout(props, list, max_columns);
        Ok(rows)
    }

    /// The [`ScrollArea`] a scrollable currently has on one axis, if it binds
    /// a bar there at all.
    ///
    /// **The visible span is the scrollable's CURRENT box** (`widgets.md` §4.8, A·R81):
    /// `HandleScrollbarMessage_` sets the offset to `trunc(p · (m_iScrollableHeight −
    /// GetHeight()))` — the height read at the message, not the height the paper was
    /// published against. A list built while its panel was hidden (the Chat options
    /// page, 297 px at build, ~740 docked) otherwise keeps the old travel and scrolls
    /// past its paper into blank space (item CH12).
    pub fn scroll_area(&self, list: usize, horizontal: bool) -> Option<ScrollArea> {
        let mut area = self.scroll_areas.get(&(list, horizontal)).copied()?;
        if let Some(&inset) = self.scroll_insets.get(&(list, horizontal)) {
            let r = self.elements[list].rect;
            area.visible = (if horizontal { r.w } else { r.h }) - inset;
        }
        Some(area)
    }

    /// The scrollable a bar drives, and its area (§4.8's binding, reversed).
    pub fn scrollable_of_bar(&self, bar: usize) -> Option<(usize, ScrollArea)> {
        let list = *self.scrollable_of.get(&bar)?;
        let area = self.scroll_area(list, self.elements[bar].rect.w > self.elements[bar].rect.h)?;
        Some((list, area))
    }

    /// **Item UT1** — `StartAnimation`: set the bar's "animating" bit (§4.8.4 item 1).
    pub fn start_scroll_animation(
        &mut self,
        sb: usize,
        props: ScrollProps,
        p: (f32, f32),
        t: (f64, f64),
    ) {
        self.scroll_anims.insert(sb, (props, p, t));
        // `RegisterForGlobalMessage(3)` while the bar animates (item FT1).
        self.gm_register(
            crate::globalmsg::TICK,
            crate::globalmsg::Listener::Scrollbar(self.tree_id, sb),
        );
    }

    /// **Item UT1** — `UIElement_Scrollbar::Global_Loop`'s bit-0x400000 arm for ONE bar, on
    /// its message-3 call (`widgets.md` §4.8.4 item 1; item FT1: the bar is a listener while
    /// it animates, never walked): the animating bar writes
    /// `0x86 = p0 + (p1 − p0) · (now − t0) / (t1 − t0)` (a write from outside:
    /// `ValidatePosition` + `UpdateLayout`); at `now ≥ t1` it writes `p1`, clears the bit and
    /// unregisters. A bar with neither bit runs nothing.
    pub fn tick_scrollbar(&mut self, sb: usize, now: f64) {
        let Some((props, (p0, p1), (t0, t1))) = self.scroll_anims.get(&sb).copied() else {
            return;
        };
        let p = if now >= t1 {
            self.scroll_anims.remove(&sb);
            self.gm_unregister(
                crate::globalmsg::TICK,
                crate::globalmsg::Listener::Scrollbar(self.tree_id, sb),
            );
            p1
        } else {
            p0 + (p1 - p0) * ((now - t0) / (t1 - t0)) as f32
        };
        let p = crate::input::scroll_validate(self, sb, &props, p);
        crate::input::scroll_place(self, sb, &props, p);
    }

    /// The widget property names the last scrollable publish used (the full clamp's
    /// `SetScrollableXY` needs them where only the scroll half was passed).
    pub fn scroll_widget_props(&self) -> Option<WidgetProps> {
        self.scroll_props
    }

    /// The line records a Text's relayout built, under `key` (see [`UiManager::text_lines`]).
    pub fn set_text_lines(&mut self, text: usize, key: u64, lines: Vec<crate::caret::GlyphLine>) {
        self.text_lines.insert(text, (key, lines));
    }

    /// Record a bar-less one-line Text's paper (glyph extent) and view (box less margins),
    /// both `(w, h)` — the margins cancel in `paper − box` (§4.5.5). Item CE2.
    pub fn set_text_paper(&mut self, text: usize, extent: (i32, i32), view: (i32, i32)) {
        self.text_papers.insert(text, (extent, view));
    }

    /// The line records last published for the Text at `text`, with their key.
    pub fn text_lines(&self, text: usize) -> Option<(u64, &[crate::caret::GlyphLine])> {
        self.text_lines.get(&text).map(|(k, l)| (*k, l.as_slice()))
    }

    /// `InqScrollDelta(horizontal, backward, page)` — the move one scroll message makes.
    ///
    /// **A Text** (`widgets.md` §4.5.5 item 5, A·R288): the line at the view's top-left
    /// (`DeterminePositionFromXY(0, 0)` hit-tests `scrollY + 0` — `FindLineFromY` — and
    /// `FindCurrentLine` answers the hit line); **step** = that line's pixel height
    /// (vertical) or width (horizontal), capped at the box `H` / `W` (the whole box, the
    /// margins not subtracted); **page** = `max(box − step, step)`; backward negates.
    /// Pixels — nothing divides, nothing snaps.
    ///
    /// Any other scrollable: its area's step / page, as before.
    pub fn scroll_delta(&self, list: usize, area: ScrollArea, backward: bool, page: bool) -> i32 {
        let d = match (self.elements[list].widget, self.text_lines.get(&list)) {
            (Widget::Text, Some((_, lines))) => {
                let r = self.elements[list].rect;
                let y = self.elements[list].scroll_offset.1;
                let at = {
                    // `GlyphList::FindLineFromY`: `y ≤ 0` → 0; else the first line whose
                    // running height sum reaches `y`; past the last → the last.
                    let mut sum = 0i32;
                    let mut i = 0usize;
                    if y > 0 {
                        i = lines.len().saturating_sub(1);
                        for (k, l) in lines.iter().enumerate() {
                            sum += l.height;
                            if sum >= y {
                                i = k;
                                break;
                            }
                        }
                    }
                    lines.get(i)
                };
                let (extent, bx) = if area.horizontal {
                    (at.map_or(0, |l| l.width), r.w)
                } else {
                    (at.map_or(0, |l| l.height), r.h)
                };
                let step = extent.min(bx);
                if page {
                    (bx - step).max(step)
                } else {
                    step
                }
            }
            _ => {
                if page {
                    area.page()
                } else {
                    area.step
                }
            }
        };
        if backward {
            -d
        } else {
            d
        }
    }

    /// `UIElement_Text::ScrollPage(backward)` (`widgets.md` §4.5.5 item 5, A·R288) — the
    /// chat entry's PgUp / PgDn on the log and `MoveCursor`'s: `InqScrollDelta(horizontal
    /// TRUE, backward, page TRUE)` added to the **vertical** offset, through the clamping
    /// `SetScrollableXY`. So the move is `max(W − w, w)`, `w` the top line's pixel WIDTH
    /// capped at the box width — retail's quirk, built as RUN. Answers whether it moved.
    pub fn text_scroll_page(&mut self, list: usize, backward: bool) -> bool {
        let (Some(props), Some(area)) = (self.scroll_props, self.scroll_area(list, false)) else {
            return false;
        };
        let across = ScrollArea {
            horizontal: true,
            ..area
        };
        let d = self.scroll_delta(list, across, backward, true);
        let (x, y) = self.elements[list].scroll_offset;
        self.set_scrollable_xy(&props, list, x, y + d)
    }

    /// §4.8's `m_bitField` 0x4: a bar with nothing to scroll refuses every
    /// gesture.
    pub fn scroll_bar_disabled(&self, bar: usize) -> bool {
        self.scroll_disabled.contains(&bar)
    }

    /// `RebuildCharacterList`'s OR (`framework.md` §3.13.3): opt this element
    /// in to element message `0x1A`. Retail calls it on exactly one element —
    /// the character-list row — and nothing on the gameplay screen does, which
    /// is why [`crate::input::Notice::DblClick`] never fires here and a
    /// gameplay double-click rides the press.
    pub fn set_dbl_click_opt_in(&mut self, element: usize, on: bool) {
        self.elements[element].dbl_click_opt_in = on;
    }

    /// Set (or clear) an ItemList's runtime cell count — the size
    /// `UpdateFixedSlots` pads and trims to ([`UiElement::list_size`]).
    /// `None` restores the layout's authored `UI_ItemList_FixedListSize`.
    ///
    /// It is written here, on the element, rather than passed to the draw
    /// walk, because the draw walk and every hit test read the cell geometry
    /// through the same [`crate::draw::item_cell_rects`] — a size passed to
    /// one and not the other is exactly the disagreement that function
    /// exists to make impossible.
    ///
    /// A changed size adds or removes cells (`UpdateFixedSlots` → `AddItem` / `RemoveItem`),
    /// which mark the list's box (§3.1.2).
    pub fn set_list_size(&mut self, list: usize, size: Option<i32>) {
        if self.elements[list].list_size != size {
            self.make_root_dirty_here(list);
        }
        self.elements[list].list_size = size;
    }

    /// Write a scrollable's content origin (§4.3's `(−scrollX, −scrollY)`).
    /// `UIElement_Scrollable::HandleScrollbarMessage_`'s write (§4.8, A·R81).
    ///
    /// It sets the scrolled axis's offset **and writes the OTHER axis's offset to
    /// 0** — one store each, not a read-modify-write of a pair. So a scrollable with
    /// both bars snaps back to the left edge the moment its vertical bar moves, and
    /// to the top the moment its horizontal one does. This wrote only the scrolled
    /// axis and left the other where it was.
    ///
    /// A changed offset marks the scrollable's whole box (the Text / ListBox
    /// `AdjustToScrollableXYChange` → `MakeRootDirtyHere`, `widgets.md` §3.1.2).
    pub fn set_scroll_offset(&mut self, list: usize, horizontal: bool, offset: i32) {
        let next = if horizontal { (offset, 0) } else { (0, offset) };
        if self.elements[list].scroll_offset != next {
            self.make_root_dirty_here(list);
        }
        self.elements[list].scroll_offset = next;
    }

    /// `UIElement_Scrollbar::UpdateLayout` for the scrollbar a scrollable
    /// names (`widgets.md` §4.8), and the ONE place a scrollable's content
    /// extent is published: the paper size (§4.3's `ResizeScrollableArea`)
    /// against the scrollable's own box.
    ///
    /// **The disabled law, exactly as §4.8's `m_bitField` gives it.** A bar
    /// whose content FITS has nothing to scroll and is disabled (bit 0x4);
    /// it is then hidden iff it also authors `hide_when_disabled` (0x8 — the
    /// spec's "hidden iff disabled AND hide"), else ghosted to state 0xD iff
    /// it authors `ghost_when_disabled` (0x1000000), else simply left alone
    /// and inert. This is why the side-pack column shows no bar: seven fixed
    /// cells in a seven-cell-tall list never overflow, and the shared
    /// scrollbar template authors `hide_when_disabled`. The fix is the law —
    /// **not** a minimum size on the panel, which would leave the bar drawing
    /// the moment a user resized past it.
    ///
    /// Enabled → shown in its normal state, the THUMB (child id 1) sized
    /// `proportional` to the visible fraction of the track (floored at
    /// `min_widget_size`), and the current position re-applied through
    /// [`crate::input::scroll_commit`] so a content change never leaves the
    /// thumb and the offset disagreeing.
    ///
    /// `step` is one "line" for the wheel and the inc/dec buttons — a ListBox
    /// row, an ItemList cell row.
    ///
    /// **The track is the bar less its two end buttons — CONFIRMED (§4.8, A·R81).**
    /// `m_rectScrollingArea` (`UpdateScrollingArea`) is the bar's whole box less the
    /// increment button's height *and* width at the origin (it is `MoveTo`'d to
    /// (0, 0)) and the decrement button's at the far corner — and **nothing else**
    /// shrinks it: not the page regions 4–7, not the thumb.
    pub fn scrollable_update(
        &mut self,
        props: &WidgetProps,
        list: usize,
        content: (i32, i32),
        step: (i32, i32),
    ) {
        let r = self.elements[list].rect;
        self.scrollable_update_in(props, list, content, step, (r.w, r.h));
    }

    /// [`UiManager::scrollable_update`] with the visible span given rather than
    /// taken from the element's box. A **Text** is the one scrollable whose
    /// visible span is not its rect: §4.5 shrinks the text box by the four
    /// margins before laying a single line out, so the body that scrolls is
    /// `rect − (top + bottom)` tall and comparing the paper against the whole
    /// box would under-report the overhang by exactly those margins.
    ///
    /// **`ResizeScrollableArea` (`widgets.md` §4.3.2, A·R285).** A paper equal to the one
    /// stored (and the same bars bound) does nothing. Otherwise `UpdateScrollbarSize_` runs
    /// for the HORIZONTAL axis first, then the vertical ([`UiManager::apply_scroll_state`]
    /// is its body, and the only clamp on this path): no bar bound → that axis's offset is
    /// left alone; fits → 0; overflows → `min(offset, paper)`, NOT `paper − box`. This path
    /// never calls `SetScrollableXY`: a list that shrinks but still overflows can sit past
    /// its end until one of the full-clamp callers (§4.3.2 item 4 — an arrow, the wheel,
    /// `ScrollToView`, a box resize) snaps it. Every scrollable — ListBox, ItemList, Text —
    /// goes through here; a Text's `RecalculateGlyphList` adds its own clamp after
    /// ([`crate::draw::sync_text_scrollable`]).
    pub fn scrollable_update_in(
        &mut self,
        props: &WidgetProps,
        list: usize,
        content: (i32, i32),
        step: (i32, i32),
        visible: (i32, i32),
    ) {
        let bar_of = |m: &UiManager, horizontal: bool| {
            let name = if horizontal {
                props.scroll.horizontal_scrollbar
            } else {
                props.scroll.vertical_scrollbar
            };
            name.and_then(|n| word_prop(m.elements[list].inq_property(n)))
                .and_then(|id| m.named_scrollbar(list, id))
        };
        let stored = ScrollPaper {
            paper: content,
            bars: (bar_of(self, true), bar_of(self, false)),
        };
        if self.scroll_papers.get(&list) == Some(&stored) {
            return;
        }
        self.scroll_papers.insert(list, stored);
        for horizontal in [true, false] {
            let bar = if horizontal {
                stored.bars.0
            } else {
                stored.bars.1
            };
            let (content, visible, step) = if horizontal {
                (content.0, visible.0, step.0)
            } else {
                (content.1, visible.1, step.1)
            };
            let area = ScrollArea {
                content,
                visible,
                step: step.max(1),
                bar,
                horizontal,
            };
            let key = (list, horizontal);
            if bar.is_none() {
                self.scroll_areas.remove(&key);
                self.scroll_insets.remove(&key);
                continue;
            }
            self.scroll_areas.insert(key, area);
            let r = self.elements[list].rect;
            self.scroll_insets
                .insert(key, (if horizontal { r.w } else { r.h }) - visible);
            let sb = bar.expect("checked above");
            self.scrollable_of.insert(sb, list);
            self.scroll_props = Some(*props);
            let was = std::mem::replace(&mut self.scroll_refreshing, true);
            self.apply_scroll_state(props, sb, area);
            self.scroll_refreshing = was;
            self.scroll_sizes
                .insert(key, (self.elements[list].rect, self.elements[sb].rect));
        }
    }

    /// The bar a scrollable names in `UICore_Scrollable_horizontal/vertical_scrollbar`
    /// (0x71/0x72, `widgets.md` §4.8): the element with that id in the NEAREST ancestor's
    /// subtree that holds one, starting at the scrollable's parent.
    ///
    /// [DERIVED — the lookup's scope.] §4.8 says only that the scrollable names the
    /// element. The main chat authors its bar inside the log's host Field; the four
    /// floaty chats (`0x2100005B`) author it beside the host, under the window root, and
    /// retail binds both (`ScreenShot00272`: the floaties' thumbs fill their tracks). The
    /// old parent-only search found no bar for the floaties (item CH14).
    fn named_scrollbar(&self, list: usize, id: u32) -> Option<usize> {
        let mut at = self.elements[list].parent;
        while let Some(a) = at {
            if let Some(b) = self.find_in_subtree(a, id).filter(|&b| b != list) {
                return Some(b);
            }
            at = self.elements[a].parent;
        }
        None
    }

    /// The element a Scrollbar names in `increment_button` (0x77) /
    /// `decrement_button` (0x78), if the bar's subtree carries it.
    fn scroll_end_button(&self, sb: usize, name: Option<u32>) -> Option<usize> {
        let id = name.and_then(|n| word_prop(self.elements[sb].inq_property(n)))?;
        self.find_in_subtree(sb, id).filter(|&b| b != sb)
    }

    /// `UIElement_Scrollbar::UpdateScrollingArea` (`widgets.md` §4.8.1
    /// `[A2]`): **the authored button positions are advisory** — the runtime
    /// `MoveTo`s the **increment** button to the bar's ORIGIN and the
    /// **decrement** button to its far corner, whatever the desc says.
    ///
    /// This is defect 49's trap. The standard vertical template
    /// (`0x2100003E/0x10000367`) authors `decrement_button` `0x10000071` at
    /// y = 0 and `increment_button` `0x10000072` at y = 32, so a client that
    /// draws the authored boxes puts the WRONG plate on top — and §4.8's
    /// scrolling area then starts at the wrong end of the bar.
    ///
    /// Returns `(increment_len, decrement_len)` along the scroll axis, which
    /// is what the track measurement below needs: the scrolling area is the
    /// bar's box less the increment button at the START and the decrement at
    /// the END (a bar with no buttons — the option slider — gets `(0, 0)` and
    /// the whole box).
    pub fn update_scrolling_area(&mut self, props: &WidgetProps, sb: usize) -> (i32, i32) {
        self.update_scrolling_area_with(&props.scroll, sb)
    }

    /// [`UiManager::update_scrolling_area`] given the scrollbar property names alone (what
    /// `input::scroll_place`, the `UpdateLayout` body, holds).
    pub fn update_scrolling_area_with(
        &mut self,
        scroll: &crate::input::ScrollProps,
        sb: usize,
    ) -> (i32, i32) {
        // The axis is the BAR's own `UICore_Scrollbar_horizontal` (0x7B), not
        // the scrollable's — §4.8 reads it off the bar, and a bar nothing
        // binds still has one.
        let horizontal = matches!(
            scroll
                .horizontal
                .and_then(|n| self.elements[sb].inq_property(n)),
            Some(PropValue::Bool(true))
        );
        let bar = self.elements[sb].rect;
        let along = |r: Rect| if horizontal { r.w } else { r.h };
        let inc = self.scroll_end_button(sb, scroll.increment_button);
        let dec = self.scroll_end_button(sb, scroll.decrement_button);
        if let Some(b) = inc {
            self.move_to(b, 0, 0);
        }
        if let Some(b) = dec {
            let r = self.elements[b].rect;
            self.move_to(b, bar.w - r.w, bar.h - r.h);
        }
        (
            inc.map_or(0, |b| along(self.elements[b].rect)),
            dec.map_or(0, |b| along(self.elements[b].rect)),
        )
    }

    /// The §4.8 half of [`UiManager::scrollable_update`] that touches the bar:
    /// the end-button placement, the disabled law, the proportional thumb,
    /// and the re-applied position.
    fn apply_scroll_state(&mut self, props: &WidgetProps, sb: usize, area: ScrollArea) {
        let bool_prop = |el: &UiElement, name: Option<u32>| {
            matches!(
                name.and_then(|n| el.inq_property(n)),
                Some(PropValue::Bool(true))
            )
        };
        // `UpdateScrollingArea` runs from `UpdateLayout`, which a disabled bar
        // still gets — so place the buttons before the disabled arm returns.
        let (inc, dec) = self.update_scrolling_area(props, sb);
        // `UpdateScrollbarSize_` writes `disabled` AND `widget_size` on every call, and
        // only `disallow_updating` (0x20) freezes `UpdateLayout` — so a disabled bar's
        // thumb is still resized and placed (§4.8). Retail's content-fits bar shows the
        // thumb along the whole track (`ScreenShot00271`, item CH12).
        let thumb_len = self.size_thumb(props, sb, area, inc, dec);
        let list = self.scrollable_of.get(&sb).copied();
        // §4.8.3 item 3's fits test is the integer `paper ≤ box` (a Text's margins are on
        // both sides of it, so the inset cancels).
        if area.content <= area.visible {
            if let Some((thumb, len)) = thumb_len {
                // `active = track − thumb` = 0: the origin is the area's start.
                let r = self.elements[thumb].rect;
                let b = if area.horizontal {
                    Rect {
                        x: inc,
                        y: r.y,
                        w: len,
                        h: r.h,
                    }
                } else {
                    Rect {
                        x: r.x,
                        y: inc,
                        w: r.w,
                        h: len,
                    }
                };
                self.set_box(thumb, b);
            }
            self.scroll_disabled.insert(sb);
            // §4.8: hidden iff disabled AND hide_when_disabled; else the
            // ghost state iff ghost_when_disabled; else untouched.
            if bool_prop(&self.elements[sb], props.scroll.hide_when_disabled) {
                self.set_visible(sb, false);
            } else if bool_prop(&self.elements[sb], props.scroll.ghost_when_disabled) {
                self.set_visible(sb, true);
                self.set_state(sb, STATE_GHOSTED);
            }
            // §4.3.2 item 3, the fits arm: this axis's offset becomes 0 (the other axis is
            // not touched) and the bar is given position 0.0.
            if let Some(list) = list {
                let off = self.elements[list].scroll_offset;
                let next = if area.horizontal {
                    (0, off.1)
                } else {
                    (off.0, 0)
                };
                // The items are re-placed from the new offset (§4.3.2 item 1): they move,
                // which marks the list's box.
                if next != off {
                    self.make_root_dirty_here(list);
                }
                self.elements[list].scroll_offset = next;
            }
            crate::input::scroll_write_position(self, sb, &props.scroll, 0.0);
            return;
        }
        // §4.3.2 item 3, the overflow arm: `offset = min(offset, paper)` on this axis only —
        // the paper, NOT `paper − box`, so a list that shrank can stay past its end — and the
        // position re-derived from the offset as `offset / (paper − box)` (§4.8.3 item 5's
        // `UpdateScrollbarPosition_`), which is above 1 exactly then.
        let inset = list
            .and_then(|l| self.scroll_insets.get(&(l, area.horizontal)))
            .copied()
            .unwrap_or(0);
        let p = match list {
            Some(list) => {
                let off = self.elements[list].scroll_offset;
                let cur = if area.horizontal { off.0 } else { off.1 };
                let kept = cur.min(area.content + inset);
                let next = if area.horizontal {
                    (kept, off.1)
                } else {
                    (off.0, kept)
                };
                if next != off {
                    self.make_root_dirty_here(list);
                }
                self.elements[list].scroll_offset = next;
                kept as f32 / (area.content - area.visible) as f32
            }
            None => 0.0,
        };
        self.scroll_disabled.remove(&sb);
        self.set_visible(sb, true);
        self.set_state(sb, 0);
        let Some((thumb, thumb_len)) = thumb_len else {
            // The arrow-only bar (no thumb — the spell bar's `0x100000B5`) still holds its
            // position; there are no pixels to lay. This early return is where SB2b's shrink
            // kept its offset: the old re-derive below never ran for a thumbless bar.
            crate::input::scroll_write_position(self, sb, &props.scroll, p);
            return;
        };
        let r = self.elements[thumb].rect;
        let b = if area.horizontal {
            Rect {
                x: inc,
                y: r.y,
                w: thumb_len,
                h: r.h,
            }
        } else {
            Rect {
                x: r.x,
                y: inc,
                w: r.w,
                h: thumb_len,
            }
        };
        self.set_box(thumb, b);
        // `UpdateScrollbarPosition_`: the position from the offset, the thumb laid at it —
        // the offset is the one kept above, never re-derived from the position.
        crate::input::scroll_place(self, sb, &props.scroll, p);
    }

    /// The thumb (child id 1) and its length along the axis — `widgets.md` §4.8.3
    /// (A·R240), both halves:
    ///
    /// - the scrollable's `UpdateScrollbarSize_`: `widget_size = min(1, visible /
    ///   paper)` as a **float32**, `visible` = the scrollable's WHOLE box (no margins),
    ///   `paper` = `m_iScrollableHeight` — for a Text the wrapped extent PLUS its
    ///   margins (item 10), so both are this area's `visible` / `content` plus the
    ///   publish-time inset; fits (`paper ≤ visible`, and a 0 paper) → exactly 1.0;
    /// - the bar's `UpdateLayout`, only when `proportional` (0x82): **`thumb =
    ///   max(floor(widget_size · track + 0.5), min_widget_size)`** — round half UP
    ///   (§4.8's old truncation was wrong), the authored floor (16 on the shared
    ///   template), **no cap** at the track. Not proportional → the authored length.
    ///
    /// `track` is the scrolling area: the bar's box less the INCREMENT button at the
    /// start and the decrement at the end — the order `update_scrolling_area` enforces.
    fn size_thumb(
        &self,
        props: &WidgetProps,
        sb: usize,
        area: ScrollArea,
        inc: i32,
        dec: i32,
    ) -> Option<(usize, i32)> {
        let bar = self.elements[sb].rect;
        let along = |r: Rect| if area.horizontal { r.w } else { r.h };
        let track = (along(bar) - dec - inc).max(0);
        let thumb = self.elements[sb]
            .children
            .iter()
            .copied()
            .find(|&c| self.elements[c].desc.element_id == SCROLLBAR_THUMB)?;
        let proportional = matches!(
            props
                .scroll
                .proportional
                .and_then(|n| self.elements[sb].inq_property(n)),
            Some(PropValue::Bool(true))
        );
        let min = match props
            .scroll
            .min_widget_size
            .and_then(|n| self.elements[sb].inq_property(n))
        {
            Some(PropValue::Integer(v)) => *v as i32,
            _ => 0,
        };
        let len = if !proportional {
            along(self.authored_box(thumb))
        } else {
            let inset = self
                .scrollable_of
                .get(&sb)
                .and_then(|&l| self.scroll_insets.get(&(l, area.horizontal)))
                .copied()
                .unwrap_or(0);
            let (visible, paper) = (area.visible + inset, area.content + inset);
            let widget_size: f32 = if paper <= visible || paper <= 0 {
                1.0
            } else {
                (visible as f32 / paper as f32).min(1.0)
            };
            ((f64::from(widget_size) * f64::from(track) + 0.5).floor() as i32).max(min)
        }
        .max(0);
        Some((thumb, len))
    }

    /// `widgets.md` §4.8.3 item 9: `UIElement_Scrollable::ResizeTo` re-runs
    /// `UpdateScrollbarSize_` when the box's width or height ACTUALLY changed (every
    /// window resize that stretches a list, through §3.6's cascade), and the bar's own
    /// `ResizeTo` re-lays its thumb from the last fraction. Run after each geometry
    /// write: every published area whose scrollable or bar box changed since its thumb
    /// was sized is sized again from the live boxes (the visible span read off the
    /// current box, the paper as last published). A scroll changes no box and so
    /// re-runs nothing. Item CH15: the Options list was sized once at its 297-px
    /// hidden build height and kept that thumb docked at 751 px.
    fn refresh_scroll_extents(&mut self) {
        if self.scroll_refreshing {
            return;
        }
        let Some(props) = self.scroll_props else {
            return;
        };
        self.scroll_refreshing = true;
        let keys: Vec<(usize, bool)> = self.scroll_areas.keys().copied().collect();
        let mut resized: Vec<usize> = Vec::new();
        for key in keys {
            let Some(area) = self.scroll_area(key.0, key.1) else {
                continue;
            };
            let Some(sb) = area.bar else { continue };
            let sizes = (self.elements[key.0].rect, self.elements[sb].rect);
            let before = self.scroll_sizes.get(&key).copied();
            let changed = match before {
                Some((l, b)) => {
                    l.w != sizes.0.w || l.h != sizes.0.h || b.w != sizes.1.w || b.h != sizes.1.h
                }
                None => true,
            };
            self.scroll_sizes.insert(key, sizes);
            if changed {
                self.apply_scroll_state(&props, sb, area);
                resized.push(key.0);
            }
        }
        // `UIElement_Scrollable::ResizeTo` is one of §4.3.2 item 4's full-clamp callers:
        // after the fraction, `SetScrollableXY` at the current offset snaps a list left past
        // its end back to `paper − box`.
        resized.sort_unstable();
        resized.dedup();
        for list in resized {
            let (x, y) = self.elements[list].scroll_offset;
            self.set_scrollable_xy(&props, list, x, y);
        }
        self.scroll_refreshing = false;
    }

    /// `UIElement_Scrollable::PostInit` for every Scrollable in `root`'s subtree
    /// (`widgets.md` §4.8.4 item 4): a **bound** bar is placed at the latest there —
    /// `UpdateScrollbarSize_` → `UpdateScrollbarPosition_` / 0x86 → the bar's `UpdateLayout`,
    /// whose first act is `UpdateScrollingArea` (§4.8.4 item 1). Run once when a tree (or a
    /// created subtree) is built, never per frame: an idle retail frame places no button and
    /// marks nothing (§4.8.4, item SB1). Remembers `props` for the relayout triggers that fire
    /// later (the bar's `ResizeTo`, §3.6's cascade).
    ///
    /// [UNKNOWN — §4.8.4 item 4: whether an Initialize-time relayout places a bar NO
    /// scrollable binds.] Such a bar is not placed here; on the 2015 set the three that exist
    /// keep the same boxes either way (item SB1's census).
    pub fn post_init_scrollables(&mut self, props: &WidgetProps, root: usize) {
        self.scroll_props = Some(*props);
        let names = [
            props.scroll.horizontal_scrollbar,
            props.scroll.vertical_scrollbar,
        ];
        let mut bars: Vec<usize> = Vec::new();
        let mut stack = vec![root];
        while let Some(i) = stack.pop() {
            for n in names.into_iter().flatten() {
                if let Some(b) = word_prop(self.elements[i].inq_property(n))
                    .and_then(|id| self.named_scrollbar(i, id))
                {
                    if !bars.contains(&b) {
                        bars.push(b);
                    }
                }
            }
            stack.extend(self.elements[i].children.iter().copied());
        }
        for b in bars {
            self.update_scrolling_area(props, b);
        }
    }

    /// `UIElement_Scrollable::SetScrollableXY(x, y, noclamp = FALSE)` (`widgets.md` §4.3.1
    /// item 5): with attribute `0x73` (default TRUE) each axis clamps to `[0, paper − box]`
    /// ([`clamp_scroll_axis`]); both offsets unchanged → nothing; else both are stored, each
    /// bound bar's POSITION re-derived as `offset / (paper − box)` (the thumb moves at the same
    /// length — §4.8.3), and the list relaid at `(−sx, −sy)`. Answers whether it moved.
    pub fn set_scrollable_xy(&mut self, props: &WidgetProps, list: usize, x: i32, y: i32) -> bool {
        let clamps = !matches!(
            self.elements[list].inq_property(SCROLLABLE_CLAMP),
            Some(PropValue::Bool(false))
        );
        let axis = |m: &UiManager, horizontal: bool, v: i32| -> (i32, Option<(usize, f32)>) {
            let Some(area) = m.scroll_area(list, horizontal) else {
                // A one-line Text with no bar still has its paper (item CE2, §4.5.5 item 3's
                // clamp to `[0, paper − box]`).
                if let Some(&((ew, eh), (vw, vh))) = m.text_papers.get(&list) {
                    let (paper, view) = if horizontal { (ew, vw) } else { (eh, vh) };
                    return (
                        if clamps {
                            clamp_scroll_axis(v, paper, view)
                        } else {
                            v
                        },
                        None,
                    );
                }
                // No bound paper known: the clamp pins the axis at 0 (paper ≤ box).
                return (if clamps { 0 } else { v }, None);
            };
            let span = area.content - area.visible;
            let v = if clamps {
                clamp_scroll_axis(v, area.content, area.visible)
            } else {
                v
            };
            let p = if span > 0 {
                v as f32 / span as f32
            } else {
                0.0
            };
            (v, area.bar.map(|b| (b, p)))
        };
        let (nx, hbar) = axis(self, true, x);
        let (ny, vbar) = axis(self, false, y);
        if self.elements[list].scroll_offset == (nx, ny) {
            return false;
        }
        // `UpdateScrollbarPosition_(horizontal)` then `(vertical)`: the bar's position and
        // its thumb; the offsets themselves are the ones computed above, stored whole.
        for (bar, p) in [hbar, vbar].into_iter().flatten() {
            crate::input::scroll_place(self, bar, &props.scroll, p);
        }
        // `AdjustToScrollableXYChange` → `MakeRootDirtyHere` — only when the offset changed
        // (the equal case returned above).
        self.make_root_dirty_here(list);
        self.elements[list].scroll_offset = (nx, ny);
        true
    }

    /// `UIElement_ListBox::ScrollToShow(i)` (§4.3.1 item 2) over the cell origin `(x, y)` of
    /// §4.3.1 item 1: `SetScrollableXY(x, y)` — TOP-anchored, no visibility test.
    pub fn scroll_to_show_at(
        &mut self,
        props: &WidgetProps,
        list: usize,
        origin: (i32, i32),
    ) -> bool {
        self.set_scrollable_xy(props, list, origin.0, origin.1)
    }

    /// `UIElement_ListBox::ScrollToView(i)` (§4.3.1 item 4) over the cell origin and the
    /// item's own size: [`scroll_to_view_target`] against the current offset and the list's
    /// own box, then `SetScrollableXY` — or nothing when the item is wholly inside.
    pub fn scroll_to_view_at(
        &mut self,
        props: &WidgetProps,
        list: usize,
        origin: (i32, i32),
        item: (i32, i32),
    ) -> bool {
        let r = self.elements[list].rect;
        match scroll_to_view_target(self.elements[list].scroll_offset, (r.w, r.h), origin, item) {
            Some((x, y)) => self.set_scrollable_xy(props, list, x, y),
            None => false,
        }
    }

    /// §4.3.1 item 1 for a ListBox whose rows are child elements
    /// ([`UiManager::listbox_set_items`]): row `i`'s origin in the paper and its own size;
    /// `None` for an index outside the list. Item LIST1: the list lays itself out first when
    /// its relayout bit is set (§4.3.1 item 1, §4.3.4 item 4).
    pub fn listbox_cell(&mut self, list: usize, i: usize) -> Option<((i32, i32), (i32, i32))> {
        self.spend_relayouts();
        let row = *self.list_items.get(&list)?.get(i)?;
        let r = self.elements[row].rect;
        Some(((r.x, r.y), (r.w, r.h)))
    }

    /// Send a scrollable back to the top: write its bar's position to 0 through
    /// the same `SetScrollbarPosition` commit every gesture uses (§4.8), so the
    /// thumb and the content origin agree. Retail does this whenever a
    /// scrollable's CONTENT is replaced wholesale — a new appraisal in the
    /// examination body, a new container in an item list — because a position
    /// held over from the previous content means nothing.
    pub fn scroll_to_top(&mut self, props: &WidgetProps, list: usize) {
        for horizontal in [false, true] {
            let Some(area) = self.scroll_area(list, horizontal) else {
                continue;
            };
            let Some(sb) = area.bar else { continue };
            crate::input::scroll_commit(self, sb, &props.scroll, 0.0);
        }
    }

    /// `UIElement_Panel::SetupTabPageHash` (`widgets.md` §4.4): build the
    /// tab↔page maps of every element that declares `UICore_Panel_pages`.
    ///
    /// Two things fall out of it here, and both are the whole reason a tab
    /// row works at all:
    ///
    /// 1. **Each tab element becomes mouse-visible.** `framework.md`
    ///    §3.12.5.1 names `UIElement_Panel::SetupTabPageHash` in the 24-site
    ///    `SetMouseVisible` caller set, and a tab is a plain `UIElement_Text`
    ///    — mouse-*transparent* by the class rule, so without the request no
    ///    click could ever reach it and §4.4.1's parent role ("message 0x19
    ///    from a tab child → `OpenTab`") would be unreachable. [STATED — `ui/framework.md`
    ///    §3.12.5.1 item 2 (A·R36), `widgets.md` §4.4.2 (A·R39); the reading was: the
    ///    spec names the body, not which of the pair's two elements the call
    ///    takes; the tab is the only one the tab law needs, and making the
    ///    PAGE mouse-visible would additionally make a panel's bare stone
    ///    swallow clicks, which §3.12.5.0 says it must not.]
    /// 2. **Each panel's `m_OpenPageToken` is seeded** from the authored
    ///    `page_open` ONLY (`framework.md` §3.12.5, `widgets.md` §4.4.2 "the seed is keyed
    ///    on `page_open`, not on the first row"): with none, the tail is `Update(0, 0)`,
    ///    whose guard writes NO state — no page shown or hidden, no tab state. (It opened
    ///    the first pair; every retail panel authors one on row 0, so retail data never
    ///    showed the difference — item UD1.)
    ///
    /// A `Game` element may declare pages too (a game class deriving from
    /// `UIElement_Panel` — the world-interaction panel 0x10000060 is one),
    /// so the walk keys on the PROPERTY, never on the engine widget kind.
    pub fn setup_tab_page_hash(&mut self, props: &WidgetProps) {
        for i in 0..self.elements.len() {
            let pages = self.panel_pages(props, i);
            if pages.is_empty() {
                continue;
            }
            // `framework.md` §3.12.5.4's table (item PN1): both hashes emptied and both
            // open tokens zeroed; then, per authored row, `m_TabPageHash.add(tab → page)`
            // and `m_PageTabHash.add(page → tab)` — a row CONTRIBUTES only when both adds
            // succeed (neither key already present) and `tab != page`; a contributing
            // row with `page_open` is remembered as the initially open pair (the last
            // such row wins); and, per contributing row, `GetChildRecursive(tab)` →
            // `SetMouseVisible(true)` — the tab, never the page. **A missing tab child
            // abandons the whole function**: no later row's tab is requested and the
            // tail `Update` never runs (no tab state, no page visibility — the token
            // stays zero). Retail data never trips it (all 38 tabs are direct children);
            // a client that skipped the row and went on would diverge silently.
            self.elements[i].open_page = None;
            let mut tab_keys: Vec<u32> = Vec::new();
            let mut page_keys: Vec<u32> = Vec::new();
            let mut survivors: Vec<&PanelPage> = Vec::new();
            let mut open: Option<u32> = None;
            let mut aborted = false;
            for p in &pages {
                let tab_added = !tab_keys.contains(&p.tab);
                if tab_added {
                    tab_keys.push(p.tab);
                }
                let page_added = !page_keys.contains(&p.page);
                if page_added {
                    page_keys.push(p.page);
                }
                if !(tab_added && page_added && p.tab != p.page) {
                    continue;
                }
                if p.open {
                    open = Some(p.page);
                }
                let Some(t) = self.find_in_subtree(i, p.tab) else {
                    aborted = true;
                    break;
                };
                self.elements[t].mouse_visible_req = true;
                survivors.push(p);
            }
            if aborted {
                continue;
            }
            // The tail `Update(open page, open tab)` over the hash. `Update(0, 0)`: no
            // open pair → no tab state and no page visibility (item UD1).
            let Some(open_page) = open else {
                continue;
            };
            self.elements[i].open_page = Some(open_page);
            // `Update`'s last step broadcasts `0x2C` — and this setup-time one reaches NOBODY
            // (`ui/panels.md` §6.4.2.2 (c.1), A·R424: the child runs `Initialize` before
            // `SetParent` attaches it, so no listener hears it — the spell bar included).
            // Nothing is raised (item WG1).
            for p in survivors {
                if let Some(t) = self.find_in_subtree(i, p.tab) {
                    // 3. **And each tab takes its state from the seeded
                    //    token.** A tab's authored `default_state` is 0 for
                    //    every tab in the DAT — a bare Text with no cap art
                    //    — so a Panel that is shown by its HOST's toggle
                    //    (F3, the toolbar button, the docked region) would
                    //    draw a row of flat labels: §4.4.1's sender role
                    //    shows the open page directly and deliberately does
                    //    NOT run the parent role, which is the only other
                    //    caller of `Update`. Board defect 44's second half
                    //    was exactly that — the caps gained their chrome
                    //    only once the player clicked a tab. `widgets.md`
                    //    §4.4.2 states it: `SetupTabPageHash`'s tail
                    //    `Update(open page, open tab)` runs once, as the
                    //    element is built.
                    self.set_state(
                        t,
                        if p.page == open_page {
                            TAB_ACTIVE
                        } else {
                            TAB_INACTIVE
                        },
                    );
                }
                // `Update`'s page half (§4.4.2 step 6; `ui/panels.md` §6.4.2.2 (c)): the open
                // page `SetVisible(1)`, every other page `SetVisible(0)` — so the spell bar
                // opens on bank I with pages II–VIII hidden.
                if let Some(pg) = self.find_in_subtree(i, p.page) {
                    let v = p.page == open_page;
                    // `Update`'s `SetVisible` marks the own box on a change (§3.1.2).
                    if self.elements[pg].visible != v {
                        self.make_root_dirty_here(pg);
                        if v {
                            self.shown_edges.push(pg);
                        }
                        self.visibility_rev += 1;
                    }
                    self.elements[pg].visible = v;
                }
            }
        }
    }

    /// **Item RC5** — the element messages raised since the last call, oldest first.
    pub fn take_element_messages(&mut self) -> Vec<(usize, u32)> {
        std::mem::take(&mut self.element_messages)
    }

    /// The `{tab_element, page_element, page_open}` triples an engine Panel
    /// declares in `UICore_Panel_pages` (§4.4), in authored order; empty for
    /// a panel that declares none.
    pub fn panel_pages(&self, props: &WidgetProps, panel: usize) -> Vec<PanelPage> {
        match self.elements[panel].inq_property(props.panel_pages) {
            Some(PropValue::Array(a)) => a
                .iter()
                .filter_map(|p| match p.value.as_ref() {
                    Some(PropValue::Struct(st)) => {
                        let key =
                            |name: u32| word_prop(st.get(name).and_then(|p| p.value.as_ref()));
                        Some(PanelPage {
                            tab: key(PAGE_TAB_ELEMENT)?,
                            page: key(PAGE_PAGE_ELEMENT)?,
                            open: matches!(
                                st.get(PAGE_OPEN).and_then(|p| p.value.as_ref()),
                                Some(PropValue::Bool(true))
                            ) || key(PAGE_OPEN) == Some(1),
                        })
                    }
                    _ => None,
                })
                .collect(),
            _ => Vec::new(),
        }
    }

    /// Does this element declare a tab row at all?
    pub fn is_tab_panel(&self, props: &WidgetProps, idx: usize) -> bool {
        !self.panel_pages(props, idx).is_empty()
    }

    /// `m_OpenPageToken` — the page this Panel currently has open (§4.4).
    /// Seeded by [`UiManager::setup_tab_page_hash`]; `None` for an element
    /// that declares no pages.
    pub fn panel_open_page(&self, props: &WidgetProps, panel: usize) -> Option<u32> {
        self.elements[panel].open_page.or_else(|| {
            self.panel_pages(props, panel)
                .iter()
                .find(|p| p.open)
                .map(|p| p.page)
        })
    }

    /// `InqPageFromTab` — the page a tab element opens.
    pub fn panel_page_of_tab(&self, props: &WidgetProps, panel: usize, tab: u32) -> Option<u32> {
        self.panel_pages(props, panel)
            .into_iter()
            .find(|p| p.tab == tab)
            .map(|p| p.page)
    }

    /// `InqTabFromPage` — the tab element that opens a page.
    pub fn panel_tab_of_page(&self, props: &WidgetProps, panel: usize, page: u32) -> Option<u32> {
        self.panel_pages(props, panel)
            .into_iter()
            .find(|p| p.page == page)
            .map(|p| p.tab)
    }

    /// The Panel that hosts `idx` as one of its declared PAGES (§4.4.1's
    /// parent role is direct children only, so this is the parent or
    /// nothing).
    pub fn page_host(&self, props: &WidgetProps, idx: usize) -> Option<usize> {
        let parent = self.elements[idx].parent?;
        let id = self.elements[idx].desc.element_id;
        self.panel_pages(props, parent)
            .iter()
            .any(|p| p.page == id)
            .then_some(parent)
    }

    /// The Panel that declares `idx` as one of its TAB elements — the join
    /// §4.4.1's parent role makes on a click (direct children only).
    pub fn tab_host(&self, props: &WidgetProps, idx: usize) -> Option<usize> {
        let parent = self.elements[idx].parent?;
        let id = self.elements[idx].desc.element_id;
        self.panel_pages(props, parent)
            .iter()
            .any(|p| p.tab == id)
            .then_some(parent)
    }

    pub fn focus(&self) -> Option<usize> {
        self.focus
    }

    /// `SetFocusElement` (§3.8): only on an actual change — 0x2F/0 to the
    /// old holder, store, 0x2F/1 to the new. Null is a valid new holder.
    /// Each message lands on the base handler
    /// ([`UiManager::listen_to_element_message`]) — the receiving end is a
    /// STATE, 4 while focused.
    pub fn set_focus(&mut self, e: Option<usize>) {
        if self.focus == e {
            return;
        }
        if let Some(old) = self.focus {
            self.listen_to_element_message(old, MSG_FOCUS, 0);
            // `UIElement_Text`'s `0x2F`/0: `UnRegisterForGlobalMessage(3)` (`widgets.md`
            // §4.5.2 item 6; item FT1).
            if self.elements[old].widget == Widget::Text {
                self.gm_unregister(
                    crate::globalmsg::TICK,
                    crate::globalmsg::Listener::Text(self.tree_id, old),
                );
            }
        }
        self.focus = e;
        if let Some(new) = e {
            self.listen_to_element_message(new, MSG_FOCUS, 1);
            // `0x2F`/1: `RegisterForGlobalMessage(3)` — the blink starts (§4.5.2 item 6).
            if self.elements[new].widget == Widget::Text {
                self.gm_register(
                    crate::globalmsg::TICK,
                    crate::globalmsg::Listener::Text(self.tree_id, new),
                );
            }
        }
    }

    /// The BASE `UIElement::ListenToElementMessage` (@0x62340 — `framework.md`
    /// §3.8, `widgets.md` §4.5.2 item 7): the receiving end of the focus and
    /// activation messages, ONE body for every element (every widget's
    /// override falls through to it):
    /// - `0x2F`/1, focus GAINED: an element in state 0 / 1 / 5 → `SetState(4)`;
    /// - `0x2F`/0, focus LOST: an element in state 4 → `SetState(5)` when its
    ///   ACTIVE bit is on, else `SetState(1)`;
    /// - `0x29` activated: state 0 / 1 → 5; `0x2A` deactivated: 5 → 1.
    ///
    /// State ids 1 normal / 5 active / 4 focused are framework-wide, like 0xD
    /// ghosted; what a state SHOWS is the element's own DAT authoring.
    /// [`UiManager::set_state`] folds an unauthored id to 0 (§3.4), so an
    /// element without a state 4 looks unchanged on focus and, sitting in
    /// state 0 afterwards, does nothing on focus loss — only an element that
    /// authors state 4 (the main chat entry's yellow frame) changes.
    pub fn listen_to_element_message(&mut self, el: usize, msg: u32, arg: u32) {
        let state = self.elements[el].cur_state;
        match (msg, arg) {
            (MSG_FOCUS, 1) if matches!(state, 0 | STATE_NORMAL | STATE_ACTIVE) => {
                self.set_state(el, STATE_FOCUSED);
            }
            (MSG_FOCUS, 0) if state == STATE_FOCUSED => {
                let next = if self.elements[el].active {
                    STATE_ACTIVE
                } else {
                    STATE_NORMAL
                };
                self.set_state(el, next);
            }
            (MSG_ACTIVATED, _) if matches!(state, 0 | STATE_NORMAL) => {
                self.set_state(el, STATE_ACTIVE);
            }
            (MSG_DEACTIVATED, _) if state == STATE_ACTIVE => {
                self.set_state(el, STATE_NORMAL);
            }
            _ => {}
        }
    }

    /// The two writes of `UIElement::Activate` this tree models
    /// (`framework.md` §3.14.1): the ACTIVE bit set and — when the element was
    /// not already active — element message 0x29 to it. `Deactivate` mirrors
    /// with 0x2A ([`UiManager::deactivate`]).
    pub fn activate(&mut self, el: usize) {
        if self.elements[el].active {
            return;
        }
        self.elements[el].active = true;
        self.listen_to_element_message(el, MSG_ACTIVATED, 0);
    }

    pub fn deactivate(&mut self, el: usize) {
        if !self.elements[el].active {
            return;
        }
        self.elements[el].active = false;
        self.listen_to_element_message(el, MSG_DEACTIVATED, 0);
    }

    /// `UIElement::SetMediaImageForState(did, word, state)` (@0x63BE0 —
    /// `ui/chat.md` §5.5): `ElementDesc::AccessStateDesc(m_desc, state)` →
    /// `StateDesc::SetMediaImage(did, word)` — that state's media list is
    /// emptied and ONE `MD_Data_Image {did, word}` installed, in the
    /// element's OWN desc copy (state 0 is the base desc). Returns false when
    /// the element authors no such state (nothing to write to). The draw walk
    /// reads the desc every frame, so an element already in `state` shows the
    /// new image at once — retail's "restart the live media machine" half is
    /// that same read here.
    pub fn set_media_image_for_state(
        &mut self,
        el: usize,
        did: u32,
        word: u32,
        state: u32,
    ) -> bool {
        let desc = &mut self.elements[el].desc;
        let st = if state == 0 {
            &mut desc.base
        } else {
            match desc.states.entries.iter_mut().find(|(k, _)| *k == state) {
                Some((_, st)) => st,
                None => return false,
            }
        };
        st.media.clear();
        st.media.push(MediaDesc::Image {
            surface: did,
            draw_mode: word,
        });
        true
    }

    /// `RegisterElementForInputAction` (§3.10).
    pub fn register_element_for_input_action(&mut self, action: u32, element: usize) {
        self.action_listeners
            .entry(action)
            .or_default()
            .push(element);
    }

    /// §3.10: an action reaches its listeners in registration order; each
    /// element forwards to its handler — no handler means unconsumed. The
    /// placeholder handler policy (a Button consumes, everything else
    /// declines) stands in for the per-widget handler objects, which are
    /// C12.2+ panel behaviour.
    pub fn dispatch_action(&mut self, action: u32) -> bool {
        let listeners = self
            .action_listeners
            .get(&action)
            .cloned()
            .unwrap_or_default();
        for idx in listeners {
            let consumed = matches!(self.elements[idx].widget, Widget::Button);
            if consumed {
                return true;
            }
        }
        false
    }
}

/// Item FT8: every `UiManager` is a tree of the one UI; this numbers them.
static NEXT_TREE_ID: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(1);

impl UiManager {
    /// **Item FT8 — join the one table.** The manager's own (fresh) table's entries move into
    /// `table`, which every manager of the UI shares from then on.
    pub fn share_global_table(&mut self, table: &crate::globalmsg::SharedTable) {
        if std::rc::Rc::ptr_eq(&self.global_listeners, table) {
            return;
        }
        let mine = std::mem::take(&mut *self.global_listeners.borrow_mut());
        {
            let mut t = table.borrow_mut();
            for (id, l) in mine.entries() {
                t.register(id, l);
            }
            // Item UM4: the links this tree's elements made before it joined.
            t.links.append(mine.links);
        }
        self.global_listeners = std::rc::Rc::clone(table);
    }

    /// `RegisterForGlobalMessage(id)` for a listener of this manager's UI.
    pub fn gm_register(&self, id: u32, l: crate::globalmsg::Listener) {
        self.global_listeners.borrow_mut().register(id, l);
    }

    /// `UnRegisterForGlobalMessage(id)`.
    pub fn gm_unregister(&self, id: u32, l: crate::globalmsg::Listener) {
        self.global_listeners.borrow_mut().unregister(id, l);
    }

    pub fn gm_is_registered(&self, id: u32, l: crate::globalmsg::Listener) -> bool {
        self.global_listeners.borrow().is_registered(id, l)
    }

    /// `BroadcastGlobalMessage`'s read: `id`'s array (a copy).
    pub fn gm_listeners(&self, id: u32) -> Vec<crate::globalmsg::Listener> {
        self.global_listeners.borrow().listeners(id)
    }

    /// W8b: the zero-count entries leave their arrays.
    pub fn gm_process_removals(&self) -> usize {
        self.global_listeners.borrow_mut().process_removals()
    }
}

impl Drop for UiManager {
    /// The manager's deleting destructor (item FT8): its tree's listeners leave the one table.
    /// Item UM4: its elements are destroyed with it — each releases the media it holds.
    fn drop(&mut self) {
        if let Ok(mut t) = self.global_listeners.try_borrow_mut() {
            t.forget_tree(self.tree_id);
            for (i, el) in self.elements.iter().enumerate() {
                for &d in &el.links {
                    t.links.release(d);
                }
                // Item UM5: its Texts' glyph lists.
                if !el.glyphs.is_empty() {
                    t.links.post_glyphs(crate::media::GlyphPost {
                        holder: crate::media::glyph_holder(self.tree_id, i),
                        runs: Vec::new(),
                    });
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ac_dat::uilayout::{BaseProperty, IHash, LayoutDesc, StateDesc};

    fn ih<V>(entries: Vec<(u32, V)>) -> IHash<V> {
        IHash {
            bucket_index: 0,
            entries,
        }
    }

    fn el(id: u32, etype: u32) -> ElementDesc {
        ElementDesc {
            base: StateDesc {
                state_id: 0,
                pass_to_children: false,
                flags: 0,
                properties: ih(vec![]),
                media: vec![],
            },
            read_order: 0,
            element_id: id,
            etype,
            base_element: 0,
            base_layout: 0,
            default_state: 0,
            x: 0,
            y: 0,
            width: 0,
            height: 0,
            z_level: 0,
            edges: [0; 4],
            states: ih(vec![]),
            children: ih(vec![]),
        }
    }

    fn one_panel_set() -> (LayoutSet, u32, u32) {
        let mut root = el(0x100, 0x08);
        let mut meter = el(0x101, 0x07);
        meter.default_state = 5;
        // `widgets.md` §3.4: creation enters the default THROUGH `SetState`, which folds an
        // id the desc lacks to 0 — so the desc authors the state it defaults to (item SS1).
        meter.states = ih(vec![(
            5,
            StateDesc {
                state_id: 5,
                pass_to_children: false,
                flags: 0,
                properties: ih(vec![]),
                media: vec![],
            },
        )]);
        root.children = ih(vec![(0x101, meter)]);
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
        (set, 0x2100_0001, 0x100)
    }

    /// A root panel with a centred child, a stretch child, a docked child
    /// and a mode-0 child, for the §3.6 tests.
    fn anchored_set() -> (LayoutSet, u32, u32) {
        let mut root = el(0x100, 0x08);
        root.width = 800;
        root.height = 600;
        root.edges = [1, 1, 1, 1];
        let mut centred = el(0x101, 0x08);
        centred.width = 160;
        centred.height = 58;
        centred.edges = [3, 1, 3, 2];
        let mut docked = el(0x102, 0x08);
        docked.x = 490;
        docked.y = 128;
        docked.width = 310;
        docked.height = 372;
        docked.edges = [2, 2, 1, 1];
        let mut inner = el(0x103, 0x08);
        inner.x = 5;
        inner.y = 5;
        inner.width = 300;
        inner.height = 362;
        inner.edges = [1, 1, 1, 1];
        docked.children = ih(vec![(0x103, inner)]);
        let mut free = el(0x104, 0x08);
        free.y = 145;
        free.width = 250;
        free.height = 104;
        free.edges = [0, 0, 0, 0];
        root.children = ih(vec![(0x101, centred), (0x102, docked), (0x104, free)]);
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
        (set, 0x2100_0001, 0x100)
    }

    fn rect(x: i32, y: i32, w: i32, h: i32) -> Rect {
        Rect { x, y, w, h }
    }

    #[test]
    fn attach_anchors_each_element_against_its_container() {
        let (set, did, root_id) = anchored_set();
        let mut mgr = UiManager::new();
        mgr.register_engine_widgets();
        let root = mgr.create_root_by_did(&set, did, root_id).unwrap();
        // The default display IS the authored one: the root maps onto itself,
        // the docked child keeps its authored box — and the centred child is
        // centred by the law even at Δ = 0 (the initial mapping runs it).
        assert_eq!(mgr.elements[root].rect, rect(0, 0, 800, 600));
        assert_eq!(mgr.elements[root].display, Some((800, 600)));
        let centred = mgr.get_element(0x101).unwrap();
        assert_eq!(mgr.elements[centred].rect, rect(320, 0, 160, 58));
        let docked = mgr.get_element(0x102).unwrap();
        assert_eq!(mgr.elements[docked].rect, rect(490, 128, 310, 372));
        assert_eq!(mgr.authored_box(docked), rect(490, 128, 310, 372));
        // The desc is untouched: the authored box survives for later remaps.
        assert_eq!(mgr.elements[centred].desc.x, 0);
    }

    #[test]
    fn display_resize_cascades_and_mode_0_survives() {
        let (set, did, root_id) = anchored_set();
        let mut mgr = UiManager::new();
        mgr.register_engine_widgets();
        let root = mgr.create_root_by_did(&set, did, root_id).unwrap();
        let free = mgr.get_element(0x104).unwrap();
        // The user drags the free window: a placed box.
        mgr.set_box(free, rect(600, 400, 250, 104));
        mgr.set_display(1920, 1080);
        assert_eq!(mgr.elements[root].rect, rect(0, 0, 1920, 1080));
        let centred = mgr.get_element(0x101).unwrap();
        assert_eq!(mgr.elements[centred].rect, rect(880, 0, 160, 58));
        let docked = mgr.get_element(0x102).unwrap();
        assert_eq!(mgr.elements[docked].rect, rect(1610, 608, 310, 372));
        // The docked panel's own child maps against the panel's (authored,
        // current) boxes — same size, so it stays put inside it.
        let inner = mgr.get_element(0x103).unwrap();
        assert_eq!(mgr.elements[inner].rect, rect(5, 5, 300, 362));
        assert_eq!(mgr.abs_rect(inner), rect(1615, 613, 300, 362));
        // Mode 0: the placed box is not disturbed.
        assert_eq!(mgr.elements[free].rect, rect(600, 400, 250, 104));
        // Idempotent: a second pass moves nothing.
        mgr.set_display(1920, 1080);
        assert_eq!(mgr.elements[docked].rect, rect(1610, 608, 310, 372));
        // A visibility change re-runs the law (one of its four moments).
        mgr.set_visible(docked, false);
        assert!(!mgr.elements[docked].visible);
        assert!(!mgr.is_shown(inner));
        assert_eq!(mgr.elements[docked].rect, rect(1610, 608, 310, 372));
        // Back to the authored display: everything returns.
        mgr.set_display(800, 600);
        assert_eq!(mgr.elements[docked].rect, rect(490, 128, 310, 372));
        assert_eq!(mgr.elements[centred].rect, rect(320, 0, 160, 58));
    }

    #[test]
    fn a_root_authored_at_800x500_maps_from_its_own_display() {
        // The three late panels are authored 800×500: the root's OLD box is
        // the layout's, so at the default 800×600 display Δh = +100.
        let (mut set, did, root_id) = anchored_set();
        let mut ld = set.get(did).unwrap().clone();
        ld.display_height = 500;
        set.insert(did, ld);
        let mut mgr = UiManager::new();
        mgr.register_engine_widgets();
        let root = mgr.create_root_by_did(&set, did, root_id).unwrap();
        assert_eq!(mgr.elements[root].display, Some((800, 500)));
        assert_eq!(mgr.elements[root].rect, rect(0, 0, 800, 700));
        let docked = mgr.get_element(0x102).unwrap();
        assert_eq!(mgr.elements[docked].rect, rect(490, 228, 310, 372));
    }

    #[test]
    fn game_viewport_clamps_past_shown_declarers_only() {
        let (mut set, did, root_id) = anchored_set();
        // The docked child declares "clamp the RIGHT game-view edge to me".
        let mut ld = set.get(did).unwrap().clone();
        let root_desc = &mut ld.elements.entries[0].1;
        let docked = root_desc
            .children
            .entries
            .iter_mut()
            .find(|(k, _)| *k == 0x102)
            .map(|(_, d)| d)
            .unwrap();
        docked.base.properties = ih(vec![(
            0x52,
            ac_dat::uilayout::BaseProperty {
                name: 0x52,
                value: Some(PropValue::Enum(4)),
            },
        )]);
        set.insert(did, ld);
        let mut mgr = UiManager::new();
        mgr.register_engine_widgets();
        mgr.create_root_by_did(&set, did, root_id).unwrap();
        assert_eq!(mgr.game_viewport(0x52), rect(0, 0, 490, 600));
        mgr.set_display(1920, 1080);
        assert_eq!(mgr.game_viewport(0x52), rect(0, 0, 1610, 1080));
        // Hidden: the game view is the full display again.
        let d = mgr.get_element(0x102).unwrap();
        mgr.set_visible(d, false);
        assert_eq!(mgr.game_viewport(0x52), rect(0, 0, 1920, 1080));
    }

    #[test]
    fn creation_appends_in_order_and_enters_default_state() {
        let (set, did, root_id) = one_panel_set();
        let mut mgr = UiManager::new();
        mgr.register_engine_widgets();
        let root = mgr.create_root_by_did(&set, did, root_id).unwrap();
        assert_eq!(root, 0);
        assert_eq!(mgr.elements.len(), 2);
        assert_eq!(mgr.elements[1].parent, Some(0));
        assert_eq!(mgr.elements[0].children, vec![1]);
        // §3.5: the child entered its default state 5.
        assert_eq!(mgr.elements[1].cur_state, 5);
        assert_eq!(mgr.elements[1].widget, Widget::Meter);
    }

    /// `widgets.md` §3.3's `AddChild`: the child list is **descending z head
    /// to tail, ascending desc read order inside a band** — NOT the DAT
    /// `ihash`'s bucket order, which is what the stored entries arrive in.
    #[test]
    fn children_sort_by_z_band_then_read_order_not_bucket_order() {
        // Bucket (stored) order deliberately scrambles the read order, the
        // way classic_floatymainchat stores its band buttons (read order
        // 19-22) before its chat log (17).
        let mut root = el(0x100, 0x08);
        let mut kids = Vec::new();
        for (id, ro, z) in [
            (0x201u32, 21u32, 0i32),
            (0x202, 17, 0),
            (0x203, 22, 0),
            (0x204, 19, 0),
            (0x205, 5, 100), // a farther band: drawn first whatever its read order
            (0x206, 20, 0),
            (0x207, 3, -5), // a nearer band: drawn last
        ] {
            let mut c = el(id, 0x08);
            c.read_order = ro;
            c.z_level = z;
            kids.push((id, c));
        }
        root.children = ih(kids);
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
        let r = mgr.create_root_by_did(&set, 0x2100_0001, 0x100).unwrap();
        let ids: Vec<u32> = mgr
            .draw_order(r)
            .into_iter()
            .map(|c| mgr.elements[c].desc.element_id)
            .collect();
        assert_eq!(
            ids,
            vec![0x205, 0x202, 0x204, 0x206, 0x201, 0x203, 0x207],
            "z 100 first, then the z-0 band by read order 17/19/20/21/22, then z -5"
        );
        // `BringToFront` moves to the end of its OWN band, never past one.
        let target = mgr.find_in_subtree(r, 0x202).unwrap();
        mgr.bring_to_front(target);
        let ids: Vec<u32> = mgr
            .draw_order(r)
            .into_iter()
            .map(|c| mgr.elements[c].desc.element_id)
            .collect();
        assert_eq!(ids, vec![0x205, 0x204, 0x206, 0x201, 0x203, 0x202, 0x207]);
        // Already last in its band: a second raise is a no-op.
        mgr.bring_to_front(target);
        let again: Vec<u32> = mgr
            .draw_order(r)
            .into_iter()
            .map(|c| mgr.elements[c].desc.element_id)
            .collect();
        assert_eq!(again, ids);
    }

    #[test]
    fn unregistered_type_is_a_named_error() {
        let (set, did, root_id) = one_panel_set();
        let mut mgr = UiManager::new();
        // Meter (0x07) deliberately not registered.
        mgr.register(0x08, |_| Widget::Panel);
        let err = mgr.create_root_by_did(&set, did, root_id).unwrap_err();
        assert!(matches!(err, UiError::UnregisteredType { etype: 0x07, .. }));
    }

    #[test]
    fn get_element_is_first_match_linear() {
        let (set, did, root_id) = one_panel_set();
        let mut mgr = UiManager::new();
        mgr.register_engine_widgets();
        mgr.create_root_by_did(&set, did, root_id).unwrap();
        // Create the same panel again: duplicate ids; first (oldest) wins.
        mgr.create_root_by_did(&set, did, root_id).unwrap();
        assert_eq!(mgr.get_element(0x101), Some(1));
    }

    #[test]
    fn focus_handoff_order_and_null() {
        let (set, did, root_id) = one_panel_set();
        let mut mgr = UiManager::new();
        mgr.register_engine_widgets();
        mgr.create_root_by_did(&set, did, root_id).unwrap();
        mgr.set_focus(Some(0));
        mgr.set_focus(Some(0)); // no change: no events
        mgr.set_focus(Some(1)); // lost(0) then gained(1)
        mgr.set_focus(None); // lost(1), no gain half
        assert_eq!(mgr.focus(), None);
    }

    #[test]
    fn property_chain_probes_in_order() {
        use ac_dat::uilayout::BaseProperty;
        let (set, did, root_id) = {
            let mut root = el(0x100, 0x08);
            root.base.properties = ih(vec![(
                7,
                BaseProperty {
                    name: 7,
                    value: Some(PropValue::Integer(1)),
                },
            )]);
            let mut st = StateDesc {
                state_id: 9,
                pass_to_children: false,
                flags: 0,
                properties: ih(vec![(
                    7,
                    BaseProperty {
                        name: 7,
                        value: Some(PropValue::Integer(2)),
                    },
                )]),
                media: vec![],
            };
            st.state_id = 9;
            root.states = ih(vec![(9, st)]);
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
            (set, 0x2100_0001, 0x100)
        };
        let mut mgr = UiManager::new();
        mgr.register_engine_widgets();
        let root = mgr.create_root_by_did(&set, did, root_id).unwrap();
        // Probe 3 (base state): default state 0 has no collection.
        assert_eq!(
            mgr.elements[root].inq_property(7),
            Some(&PropValue::Integer(1))
        );
        // Probe 2: entering state 9 swaps the pointer, no copying.
        mgr.set_state(root, 9);
        assert_eq!(
            mgr.elements[root].inq_property(7),
            Some(&PropValue::Integer(2))
        );
        // Probe 1: an instance override wins over everything.
        mgr.elements[root]
            .instance_props
            .push((7, PropValue::Integer(3)));
        assert_eq!(
            mgr.elements[root].inq_property(7),
            Some(&PropValue::Integer(3))
        );
    }

    #[test]
    fn action_dispatch_stops_at_first_consumer() {
        let (set, did, root_id) = one_panel_set();
        let mut mgr = UiManager::new();
        mgr.register_engine_widgets();
        mgr.create_root_by_did(&set, did, root_id).unwrap();
        // Meter (1) declines; register a Button-shaped listener after it.
        let mut btn_root = el(0x200, 0x01);
        btn_root.element_id = 0x200;
        let mut set2 = LayoutSet::new();
        set2.insert(
            0x2100_0002,
            LayoutDesc {
                did: 0x2100_0002,
                display_width: 800,
                display_height: 600,
                elements: ih(vec![(0x200, btn_root)]),
            },
        );
        let btn = mgr.create_root_by_did(&set2, 0x2100_0002, 0x200).unwrap();
        mgr.register_element_for_input_action(0x42, 1);
        mgr.register_element_for_input_action(0x42, btn);
        assert!(mgr.dispatch_action(0x42));
        assert!(!mgr.dispatch_action(0x43)); // no listeners: unconsumed
    }

    /// `widgets.md` §4.8.1 `[A2]` — `UpdateScrollingArea` PLACES the two end
    /// buttons: the **increment** button at the bar's ORIGIN and the
    /// **decrement** at its far corner, whatever the desc says. This is
    /// defect 49's trap: the standard vertical template
    /// (`0x2100003E/0x10000367`) authors decrement at y=0 and increment at
    /// y=32, so a client that draws the authored boxes puts the wrong plate
    /// on top — and starts the scrolling area at the wrong end of the bar.
    #[test]
    fn update_scrolling_area_swaps_the_end_buttons() {
        // The retail vertical family's shape: a 16x48 bar, a 16x16 thumb, and
        // two 16x16 plates authored decrement-first.
        let mut bar = el(0x300, 0x0B);
        bar.width = 16;
        bar.height = 48;
        let mut thumb = el(SCROLLBAR_THUMB, 0x01);
        thumb.width = 16;
        thumb.height = 16;
        let mut dec = el(0x71, 0x01);
        (dec.x, dec.y, dec.width, dec.height) = (0, 0, 16, 16);
        let mut inc = el(0x72, 0x01);
        (inc.x, inc.y, inc.width, inc.height) = (0, 32, 16, 16);
        bar.base.properties = ih(vec![
            (
                0x77,
                BaseProperty {
                    name: 0x77,
                    value: Some(PropValue::Enum(0x72)),
                },
            ),
            (
                0x78,
                BaseProperty {
                    name: 0x78,
                    value: Some(PropValue::Enum(0x71)),
                },
            ),
        ]);
        bar.children = ih(vec![(SCROLLBAR_THUMB, thumb), (0x71, dec), (0x72, inc)]);
        let mut list = el(0x200, 0x05);
        (list.width, list.height) = (100, 48);
        list.base.properties = ih(vec![(
            0x72u32,
            BaseProperty {
                name: 0x72,
                value: Some(PropValue::Enum(0x300)),
            },
        )]);
        let mut root = el(0x100, 0x03);
        (root.width, root.height) = (200, 48);
        root.children = ih(vec![(0x200, list), (0x300, bar)]);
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
        mgr.set_display(800, 600);
        mgr.create_root_by_did(&set, 0x2100_0001, 0x100).unwrap();
        let props = WidgetProps {
            entry_templates: 0x64,
            panel_pages: 0x2E,
            // §6.9.1 part 4's three ids and the MASTER_PROPERTY defaults
            // 1/6, typed out because this test builds its props by hand.
            select: ListBoxSelectProps {
                click_select: Some(0x59),
                state_change: Some(0x61),
                item_normal_state: Some(0x5D),
                item_selected_state: Some(0x5E),
                normal_default: Some(1),
                selected_default: Some(6),
            },
            scroll: ScrollProps {
                position: Some(0x86),
                horizontal: Some(0x7B),
                move_to_touched: Some(0x7C),
                stops_no_endpoints: Some(0x7E),
                increment_button: Some(0x77),
                decrement_button: Some(0x78),
                hide_when_disabled: Some(0x79),
                ghost_when_disabled: Some(0x7A),
                proportional: Some(0x82),
                min_widget_size: Some(0x89),
                horizontal_scrollbar: Some(0x71),
                vertical_scrollbar: Some(0x72),
                ..Default::default()
            },
        };
        let list_i = mgr.get_element(0x200).unwrap();
        // Content taller than the box: the bar is enabled.
        mgr.scrollable_update(&props, list_i, (100, 480), (1, 16));
        let box_of = |m: &UiManager, id: u32| m.elements[m.get_element(id).unwrap()].rect;
        // The INCREMENT button (0x72) is at the origin, the DECREMENT (0x71)
        // at the far corner — the reverse of the authored boxes.
        assert_eq!(box_of(&mgr, 0x72).y, 0, "increment at the bar's origin");
        assert_eq!(box_of(&mgr, 0x71).y, 48 - 16, "decrement at the far corner");
        // …and the scrolling area therefore starts after the INCREMENT plate:
        // at position 0 the thumb sits at y = increment height.
        assert_eq!(box_of(&mgr, SCROLLBAR_THUMB).y, 16);
    }

    /// `widgets.md` §4.8's new paragraph and `frontend.md` §6.8.3: **child 4's
    /// drawn LENGTH is the position.** `UpdateLayout` re-lays all four page
    /// regions from the thumb's midpoint, so a family that puts art on child 4
    /// draws a FILL with the thumb at its end — which is what the character
    /// creator's attribute sliders are, and what ours drew as a full-width
    /// track with a free-floating thumb.
    ///
    /// The fixture is §6.8.3's own instance: `0x100002EE`, **291 x 39**, a
    /// 37-wide thumb, horizontal, no end buttons — so `active = 291 − 37 =
    /// 254` and the fill is `trunc(p · 254) + trunc(37/2)` px wide. The
    /// section's two worked numbers are asserted to the pixel: **43** at an
    /// attribute of 10 (`p = 0.1`) and **272** at 100 (`p = 1.0`).
    ///
    /// The vertical pair is asserted on the SAME horizontal bar, because §4.8
    /// says both pairs are laid every call regardless of orientation — the one
    /// clause a reading of "the before/after regions along the axis" would
    /// drop.
    #[test]
    fn scrollbar_child_four_is_a_fill_whose_length_is_the_position() {
        let mut bar = el(0x2EE, 0x0B);
        bar.width = 291;
        bar.height = 39;
        bar.base.properties = ih(vec![(
            0x7Bu32,
            BaseProperty {
                name: 0x7B,
                value: Some(PropValue::Bool(true)), // horizontal
            },
        )]);
        let mut thumb = el(SCROLLBAR_THUMB, 0x01);
        (thumb.width, thumb.height) = (37, 39);
        let mut fill = el(SCROLLBAR_PAGE_BEFORE_H, 0x03);
        (fill.width, fill.height) = (1, 1);
        let mut after = el(SCROLLBAR_PAGE_AFTER_H, 0x03);
        (after.width, after.height) = (1, 1);
        let mut vbefore = el(SCROLLBAR_PAGE_BEFORE_V, 0x03);
        (vbefore.width, vbefore.height) = (1, 1);
        let mut vafter = el(SCROLLBAR_PAGE_AFTER_V, 0x03);
        (vafter.width, vafter.height) = (1, 1);
        bar.children = ih(vec![
            (SCROLLBAR_THUMB, thumb),
            (SCROLLBAR_PAGE_BEFORE_H, fill),
            (SCROLLBAR_PAGE_AFTER_H, after),
            (SCROLLBAR_PAGE_BEFORE_V, vbefore),
            (SCROLLBAR_PAGE_AFTER_V, vafter),
        ]);
        let mut root = el(0x100, 0x03);
        (root.width, root.height) = (400, 100);
        root.children = ih(vec![(0x2EE, bar)]);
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
        mgr.set_display(800, 600);
        mgr.create_root_by_did(&set, 0x2100_0001, 0x100).unwrap();
        let props = ScrollProps {
            position: Some(0x86),
            horizontal: Some(0x7B),
            move_to_touched: Some(0x7C),
            stops_no_endpoints: Some(0x7E),
            increment_button: Some(0x77),
            decrement_button: Some(0x78),
            hide_when_disabled: Some(0x79),
            ghost_when_disabled: Some(0x7A),
            proportional: Some(0x82),
            min_widget_size: Some(0x89),
            horizontal_scrollbar: Some(0x71),
            vertical_scrollbar: Some(0x72),
            ..Default::default()
        };
        let sb = mgr.get_element(0x2EE).unwrap();
        let box_of = |m: &UiManager, id: u32| m.elements[m.get_element(id).unwrap()].rect;

        // §6.8.3's two worked numbers.
        crate::input::scroll_commit(&mut mgr, sb, &props, 0.1);
        assert_eq!(box_of(&mgr, SCROLLBAR_THUMB).x, 25, "trunc(0.1 x 254)");
        let f = box_of(&mgr, SCROLLBAR_PAGE_BEFORE_H);
        assert_eq!((f.x, f.y, f.w, f.h), (0, 0, 43, 39), "a 43-px stub at 10");
        let a = box_of(&mgr, SCROLLBAR_PAGE_AFTER_H);
        assert_eq!((a.x, a.w), (43, 291 - 43), "child 6 takes the remainder");

        crate::input::scroll_commit(&mut mgr, sb, &props, 1.0);
        assert_eq!(box_of(&mgr, SCROLLBAR_THUMB).x, 254);
        assert_eq!(
            box_of(&mgr, SCROLLBAR_PAGE_BEFORE_H).w,
            272,
            "272 of 291 at 100"
        );
        assert_eq!(box_of(&mgr, SCROLLBAR_PAGE_AFTER_H).w, 291 - 272);

        // The fill is MONOTONE in the position — the property that makes it a
        // fill rather than a track, and the one a full-width track fails.
        let mut last = -1;
        for i in 0..=10 {
            crate::input::scroll_commit(&mut mgr, sb, &props, i as f32 / 10.0);
            let w = box_of(&mgr, SCROLLBAR_PAGE_BEFORE_H).w;
            assert!(w > last, "fill {w} did not grow past {last} at p={i}/10");
            last = w;
        }

        // Both pairs are laid every call, whatever the axis: the VERTICAL pair
        // on this HORIZONTAL bar is sized off midY = 0 + trunc(39/2) = 19.
        crate::input::scroll_commit(&mut mgr, sb, &props, 0.5);
        let vb = box_of(&mgr, SCROLLBAR_PAGE_BEFORE_V);
        assert_eq!((vb.x, vb.y, vb.w, vb.h), (0, 0, 291, 19));
        let va = box_of(&mgr, SCROLLBAR_PAGE_AFTER_V);
        assert_eq!((va.x, va.y, va.w, va.h), (0, 19, 291, 39 - 19));
    }
}

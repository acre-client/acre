//! Layout + draw: the walk is `framework.md` §3.9's (children in sibling
//! order under the root); what gets drawn per widget is the C12.1
//! prove-the-pipe layer plus the C12.2 text raster.
//!
//! **Placeholder boundaries, stated once and marked where they apply** —
//! the specs deliberately defer the visual semantics to the M12 client-lane
//! screenshot gate (framework.md §5, uilayout.md §5), so this module draws
//! the minimum that proves data flows end to end and labels every rule it
//! had to choose:
//!
//! - A child's x/y are offsets from its parent's origin (the §3.6 law maps
//!   children against their parent's box, so the space is parent-relative);
//!   an absent field (flags bit clear) reads 0. The box the walk draws is the
//!   element's CURRENT one (`UiElement::rect`, `widgets.md` §3.6), never the
//!   raw authored desc.
//! - A state's Image media draw at the element's rect — base-state list first, then the
//!   current state's: a `DERIVED` reading at the site (§3.2 / §3.5, the order left to
//!   item DD1's read).
//! - A Meter is `widgets.md` §4.1: the fill child 2 clipped by [`meter_fill_clip`]'s
//!   law, or a frame meter's `frame_array` image.
//! - Text draws through [`crate::text`]'s glyph raster: the element's
//!   `UICore_Text_font` FONT record, coloured by `UICore_Text_font_color`,
//!   justified per the `UICore_Text_*_justification` enums — property
//!   names resolved from the MASTER_PROPERTY record by spelling (the
//!   data-driven join, uilayout.md §3.7), content from the caller's
//!   binding or the `UICore_Text_entry` StringInfo (literal or
//!   STRING_TABLE lookup). The raster *rules* are `text.rs`'s stated
//!   placeholders.
//!
//! None of these placeholders is a parity claim; `ui-dat` gates structure
//! and the read-through binding; no stored picture pins the composed pixels
//! (ADR 0009 §13).

use crate::binding::{Bindings, IconBlit, IconComposite, IconLayers, Scope, SpellIconLayers};

/// Side of one item-icon grid cell in canvas px — the NO-CHROME fallback grid only (see
/// the grid branch's `DERIVED`): a list whose ItemSlot chrome resolved never reaches it.
const GRID_CELL: i32 = 36;
use crate::binding::TextSpan;
use crate::text::FontAtlas;
use crate::tree::{UiManager, Widget};
use ac_dat::stringtable::StringTable;
use ac_dat::texture::DecodedImage;
use ac_dat::uilayout::{MasterProperty, MediaDesc, PropValue, StringInfo};

pub use crate::layout::Rect;

/// A Text widget's resolved style, read through the element's property
/// chain at walk time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TextStyle {
    /// FONT record DID (`UICore_Text_font`), or `None` — compose skips.
    pub font: Option<u32>,
    /// Packed colour dword (`UICore_Text_font_color`).
    pub color: u32,
    /// `widgets.md` §4.5.1's ONE ladder for both axes: **1 centres, 3 or 5
    /// take the far edge, everything else the NEAR one**
    /// (`crate::text::{H_LEFT, H_RIGHT, V_TOP, V_BOTTOM}` name the four the
    /// DAT actually authors). Unauthored is the constructor's seed —
    /// [`crate::text::H_SEED`] / [`crate::text::V_SEED`] — and both are
    /// near, so an unauthored Text draws TOP-LEFT.
    pub h_just: u32,
    pub v_just: u32,
    /// `UICore_Text_{left,right,top,bottom}_margin` (0x23–0x26, §4.5): the
    /// text box is the element rect shrunk by these before justification
    /// (the Slots checkbox authors left 16 — the label clears its box art).
    pub margins: [i32; 4],
    /// `UICore_Text_outline` (0x21, §4.5): `Some(outline colour)` when set —
    /// `UICore_Text_font_outline_color` (0x22) if the chain carries one, else
    /// the Text ctor's default `RGBAColor_Black` = [`OUTLINE_DEFAULT`].
    pub outline: Option<u32>,
    /// `UICore_Text_one_line` (§4.5): set, the text is one clipped line;
    /// unset (the default), a run wider than its box WRAPS at word breaks —
    /// retail's multi-line Text (the fellowship panel's explanatory
    /// paragraph is authored with `\n` breaks and wraps inside 284 px).
    pub one_line: bool,
    /// `UICore_Text_truncate_text_to_fit` (0xC7, §4.5 `RecalculateTruncation`):
    /// set, a one-line run wider than its box is cut and ends in the
    /// ellipsis string [`ELLIPSIS`] (the §6.15 effects rows' "Apprentice
    /// Clairvoyant's Ma...").
    pub truncate: bool,
}

/// `m_curOutlineColor`'s ctor default (`widgets.md` §4.5): RGBAColor_Black
/// (0, 0, 0, 1) packed → 0xFF000000. Property 0x22, when present, overrides.
pub const OUTLINE_DEFAULT: u32 = 0xFF00_0000;

impl Default for TextStyle {
    fn default() -> Self {
        TextStyle {
            font: None,
            color: 0xFFFF_FFFF,
            h_just: crate::text::H_SEED,
            v_just: crate::text::V_SEED,
            margins: [0; 4],
            outline: None,
            one_line: false,
            truncate: false,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum DrawItem {
    /// An element that owns a `UISurfaceObject` (`widgets.md` §3.1.1 item 1:
    /// every root, and any element authoring `0xCD` ≠ 0) opens its OWN surface:
    /// every item up to the matching [`DrawItem::SurfaceEnd`] composes into it at
    /// full strength (§3.2 / §3.2.1), and the finished surface is then blended
    /// ONCE onto the screen at `opacity` — the material's layer-0 diffuse alpha
    /// (§3.1.1 items 3–4). A surface opened inside another is skipped by the
    /// parent's `DrawChildren` and blended AFTER the parent's quad (item 2).
    SurfaceBegin {
        element: u32,
        /// The owner's index in its tree (`usize::MAX` for a surface a caller builds
        /// outside any tree — the drag ghosts): the object's identity across frames
        /// (ADR 0013; one element id can own a surface in several windows).
        index: usize,
        /// The box cut to the ancestor clip — what [`compose_with`]'s one-plane
        /// composite can paint.
        rect: Rect,
        /// The owner's WHOLE box, uncut: its object's surface and its quad (§3.1 / §3.1.4,
        /// mode 3 — the element's current w × h at its screen position).
        full: Rect,
        opacity: f32,
        /// **Item UT2** — the object's physical surface size when it is NOT the box's (a
        /// refused `Resize`, a mode-1 / 2 owner, `widgets.md` §3.1.4 / §3.1.6): the surface
        /// is drawn at this size and its quad stretched, filtered, onto `full`. `None` = the
        /// box's own size.
        surface: Option<(i32, i32)>,
        /// **Item UT2** — the object tiles its surface (`m_bTile`, a pow-2 mode-2 owner).
        tile: bool,
        /// **Item FX9** — the surface's raster as a writer outside the UI draw locked and
        /// wrote it (`UiManager::lock_object_surface`; the intro movie, `ui/frontend.md`
        /// §3.7.3.2), RGBA at the object's size: the surface starts from it and the items
        /// paint over. Filled after the frame's object sync ([`with_surfaces`]).
        base: Option<std::sync::Arc<Vec<u8>>>,
    },
    /// Closes the innermost open [`DrawItem::SurfaceBegin`].
    SurfaceEnd,
    /// An Image media blit at the element's rect. Chrome — composed in the
    /// first (background) pass, in §3.9 walk order. `draw_mode` is the
    /// layout's draw-mode WORD (`dat/uilayout.md` §3.6), translated to its
    /// `BlitMode` by [`BlitLaw::from_draw_mode`] at compose time
    /// (`widgets.md` §3.2, A·R10). `clip`, when set, restricts the blit to
    /// that sub-rect WITHOUT rescaling the image (the Meter fill law,
    /// `widgets.md` §4.1: fill media draw unscaled, clipped to the value
    /// fraction).
    Image {
        element: u32,
        rect: Rect,
        surface: u32,
        draw_mode: u32,
        clip: Option<Rect>,
        /// `m_ptTilingOffset` (`UICore_Element_ImageTileOffset_X/Y` 0x54 / 0x55, `widgets.md`
        /// §3.2) — the element's own media carry it; every other image is (0, 0). Item LK1.
        offset: (i32, i32),
    },
    /// A bound icon (a paperdoll slot's covering item, a pack cell, a
    /// shortcut, an effects row's spell) — CONTENT, composed in the second
    /// pass so it lands on top of the slot chrome and any panel overlay,
    /// exactly as retail draws items over their slots. `layers` are the
    /// item's icon composite layers (`widgets.md` §4.2: `GetIcon` returns the
    /// icon pre-composited with them — type underlay, custom underlay, icon,
    /// overlay, back to front); `blit` is the mode the composite meets the
    /// region with (§3.2's table: `UIItem_SetIcon`'s weenie icon Blit_Normal,
    /// the examine/spell/effect icons `SetBlitMode(1)` = 3Alpha).
    Icon {
        element: u32,
        rect: Rect,
        surface: u32,
        layers: IconComposite,
        blit: IconBlit,
        /// §4.8.2's ancestor clip, like every other kind — see
        /// [`DrawItem::clip`]. A stat row's icon sitting past the bottom of
        /// its ListBox is cut here; before board defect 60 the `Icon` kind
        /// carried no clip at all and drew a column of icons down the screen.
        clip: Option<Rect>,
    },
    /// A cell-state overlay drawn over a bound icon in the content pass
    /// (`widgets.md` §4.2's overlay table — the shortcut digit
    /// `m_elem_Icon_ShortcutNum`, an image from the
    /// `UI_ItemList_ShortcutOverlayArray`): a Blit_4Alpha over-composite of
    /// cutout art, like every other §4.2 overlay (§3.2, A·R10).
    Overlay {
        element: u32,
        rect: Rect,
        surface: u32,
        /// §4.8.2's ancestor clip — see [`DrawItem::clip`].
        clip: Option<Rect>,
    },
    /// A filled rect over `frac` of its rect — only the no-chrome fallback grid's
    /// highlight backing draws one now (a Meter is §4.1's clip law). `color` is the packed
    /// 0xRRGGBB fill, or `None` for the default red.
    MeterFill {
        element: u32,
        rect: Rect,
        frac: f32,
        color: Option<u32>,
        /// §4.8.2's ancestor clip — see [`DrawItem::clip`].
        clip: Option<Rect>,
    },
    /// `widgets.md` §3.2 step 2: an element with `m_bShouldEraseBackground`
    /// (`0x51`, authored on the instance or its template chain — or set in code: the spew
    /// box's `PostInit`, §3.2.4 (1) item 2a, item SPEW1) first clears its own
    /// box, per clipped rect, to (0,0,0,0) on the surface it draws into — `EraseSelf` →
    /// `EraseBackground` — before its image and children (item EC1, `types/appraisal.md`
    /// §3.12.1.1). A copy, not a blend.
    Erase {
        element: u32,
        rect: Rect,
        /// §4.8.2's ancestor clip — see [`DrawItem::clip`].
        clip: Option<Rect>,
    },
    /// A text widget's resolved string + style; rastered by `compose`
    /// when the style names a font. `clip`, when set, bounds the raster
    /// (§3.2's region clip — a list row half outside its ListBox draws only
    /// the inside half).
    Text {
        element: u32,
        rect: Rect,
        text: String,
        style: TextStyle,
        clip: Option<Rect>,
        /// Non-empty when the binding answered [`Bindings::text_indexed`]:
        /// the same content split into runs, each already resolved from its
        /// `UICore_Text_font_colors` INDEX to a packed colour through the
        /// element's own array (`widgets.md` §4.5, `types/appraisal.md`
        /// §3.14.1). `text` is their concatenation, so anything that only
        /// reads the string is unaffected.
        spans: Vec<(String, u32)>,
        /// The element's own `−scrollY` in **pixels** (§4.3's scroll origin,
        /// §4.8 applied to a Text: the examination window's item body is a
        /// scrolled Text with its own bar). The area published for a Text
        /// snaps to whole lines, so this is always a multiple of the line
        /// pitch — but the unit is the pixel, like every other scrollable.
        scroll: i32,
        /// The element's `scrollX` in pixels (`widgets.md` §4.5.5: a one-line Text scrolls
        /// horizontally to keep its caret in view; item CE2) — the lines drawn at `−scrollX`.
        scroll_x: i32,
        /// `widgets.md` §4.5.2's selection, as a **half-open glyph range**.
        /// The band is an in-place INVERSION of pixels already composited —
        /// there is no selection colour anywhere in the client — so it rides
        /// on the draw item rather than on the style.
        selection: Option<(usize, usize)>,
        /// `widgets.md` §4.5.2 items 4–6: the caret's glyph index when `DrawSelf`
        /// draws it (focused, EDITABLE and bit `0x200`), else `None`.
        caret: Option<usize>,
    },
    /// A radar blip at pixel centre (x, y) — `panels.md` §6.9.2's
    /// primitives, drawn with `SurfaceWindow::FillArea` whose endpoints are
    /// INCLUSIVE, so every one of them is an exact, tiny pixel set (a single
    /// pixel is `FillArea(c, x, y, x, y)`). `color` arrives finished: the
    /// ladder's colour already multiplied by the §6.9.2 brightness.
    /// `selected` adds `DrawSelected` on top — four static 5-px bars at
    /// radius 3, in this blip's own colour. There is no animation here.
    Blip {
        element: u32,
        x: i32,
        y: i32,
        color: u32,
        shape: crate::binding::BlipShape,
        selected: bool,
        /// §4.8.2's ancestor clip — see [`DrawItem::clip`]. §6.9.2's own
        /// square clip drops a blip outside the disc before it is ever
        /// emitted; this is the ordinary widget clip on top of that.
        clip: Option<Rect>,
    },
    /// A COLORIZED copy of a surface, blitted at the rect (`panels.md` §6.9.4):
    /// `VividTargetIndicator` authors no image on any of its five elements —
    /// `CopyImage` is `SurfaceWindow::BlitAndColor(dst, src, Blit_Normal, 1.0,
    /// NULL, Blit_Colorize, colour32)`: the art copied whole, then the colour
    /// pass's Fill arm at strength 255 — `widgets.md` §3.2.1 row 3's store arm,
    /// the colour's hue and saturation at the art pixel's VALUE, alpha kept
    /// ([`colorize_px`], item CZ1). The copy is installed with `SetImage` on an
    /// element that stays at **`Blit_Normal`**: stamped verbatim, its alpha byte
    /// included. `color` is packed 0xRRGGBB.
    Tinted {
        element: u32,
        rect: Rect,
        surface: u32,
        color: u32,
        /// §4.8.2's ancestor clip — see [`DrawItem::clip`].
        clip: Option<Rect>,
    },
    /// **Item EXT30** — a host's canvas (`crate::canvas`): its shapes, in pixels from `rect`'s
    /// top-left, drawn over the element's art and clipped to its box and `clip`.
    Canvas {
        element: u32,
        rect: Rect,
        items: std::sync::Arc<Vec<crate::canvas::CanvasItem>>,
        clip: Option<Rect>,
    },
    /// The player's own marker (`panels.md` §6.9.3): nine pixels — a plus with
    /// arms of length 2 — at `trunc(m_vecCenterPoint)`, drawn by
    /// `DrawChildren` AFTER every blip. It takes **no colour rule and no
    /// dimming** (the player is never in `m_aRadarInfos`), so it carries no
    /// colour: it is always `RadarBrightGreen` (0, 255, 0).
    RadarCenter {
        element: u32,
        x: i32,
        y: i32,
        /// §4.8.2's ancestor clip — see [`DrawItem::clip`].
        clip: Option<Rect>,
    },
    /// A list's bound rows, one line each — rows stack top-down at the style font's line
    /// height, clipped to the rect. A `DERIVED` path (the row pitch site): retail's rows are
    /// the ListBox's cloned templates (§4.3) and InfoRegion code (§4.6).
    List {
        element: u32,
        rect: Rect,
        rows: Vec<String>,
        style: TextStyle,
        /// §4.8.2's ancestor clip — see [`DrawItem::clip`].
        clip: Option<Rect>,
    },
    /// A Viewport widget (0x0D, `widgets.md` §4.7): NOT a surface but a hole
    /// rendered as live 3D — the device viewport set to the element rect, a
    /// DEPTH-ONLY clear, then a self-contained mini-scene drawn into it (the
    /// paperdoll doll). §4.7's backdrop law (A·R3): there is no backdrop —
    /// the host panel's own pixels stay behind the doll, so `compose_with`
    /// blits the caller's rendered pixels OVER the frame and never fills the
    /// rect. No doll → nothing.
    ///
    /// Where it lands is the object law (`widgets.md` §4.7 item 2, §3.1.1 item 2):
    /// a Viewport authoring `0xCD` owns a `UIViewportObject`, is skipped by its
    /// parent's `DrawChildren`, and its hole draws after the parent's finished
    /// quad, in pre-order among the other objects — so over the panel's own
    /// pixels (the attribute stripes) and under every object authored after it
    /// (the row texts, which own surfaces).
    Viewport {
        element: u32,
        rect: Rect,
        /// §4.8.2's ancestor clip — see [`DrawItem::clip`].
        clip: Option<Rect>,
    },
}

impl DrawItem {
    /// The element id this item was produced for — every variant carries
    /// one, so a caller can ask which panel a draw belongs to without
    /// re-deriving it from geometry.
    pub fn element(&self) -> u32 {
        match *self {
            DrawItem::Image { element, .. }
            | DrawItem::Icon { element, .. }
            | DrawItem::Overlay { element, .. }
            | DrawItem::MeterFill { element, .. }
            | DrawItem::Erase { element, .. }
            | DrawItem::Text { element, .. }
            | DrawItem::Blip { element, .. }
            | DrawItem::Tinted { element, .. }
            | DrawItem::Canvas { element, .. }
            | DrawItem::RadarCenter { element, .. }
            | DrawItem::List { element, .. }
            | DrawItem::Viewport { element, .. } => element,
            DrawItem::SurfaceBegin { element, .. } => element,
            // A surface's close belongs to no element.
            DrawItem::SurfaceEnd => 0,
        }
    }

    /// **§4.8.2's ancestor clip, for EVERY kind.** `UIRegion::DrawChildren`
    /// (@0x29FCA0) intersects a child's box with the parent's clip box and
    /// passes that down; `GetClipBox` (@0x29F3C0) is the running
    /// intersection of the whole parent chain. So the clip is a property of
    /// *where in the tree* an item was emitted, not of what kind it is —
    /// and this accessor is why. It is an exhaustive match on purpose: a new
    /// variant cannot compile without saying what its clip is, which is the
    /// one thing that stops board defect 60(b) from coming back in another
    /// kind. (`None` is the whole plane — the manager-root items a caller
    /// appends after the walk: the drag ghost, the cursor, the tooltip.)
    ///
    /// [`compose_with`] applies it to every primitive it owns; a `Text`
    /// intersects it with its own box (`widgets.md` §4.5.6 item 1's `U` — never
    /// the margin box), since the clip bounds the raster without moving it.
    /// **`widgets.md` §3.2.3 (A·R298): where a region may paint** — its own box clipped by its
    /// ancestor chain (§4.8.2's clip). `DrawHere` hands a region only the dirty rects that meet
    /// it; a region none meets draws nothing. `None` = no bound (a surface marker, or a
    /// manager-root item with no clip), which is never skipped. A point item (a blip, the
    /// radar centre) is bounded by its clip alone.
    pub fn paint_bound(&self) -> Option<Rect> {
        let (rect, clip) = match *self {
            DrawItem::Image { rect, clip, .. }
            | DrawItem::Icon { rect, clip, .. }
            | DrawItem::Overlay { rect, clip, .. }
            | DrawItem::MeterFill { rect, clip, .. }
            | DrawItem::Erase { rect, clip, .. }
            | DrawItem::Text { rect, clip, .. }
            | DrawItem::Tinted { rect, clip, .. }
            | DrawItem::Canvas { rect, clip, .. }
            | DrawItem::List { rect, clip, .. }
            | DrawItem::Viewport { rect, clip, .. } => (Some(rect), clip),
            DrawItem::Blip { clip, .. } | DrawItem::RadarCenter { clip, .. } => (None, clip),
            DrawItem::SurfaceBegin { .. } | DrawItem::SurfaceEnd => return None,
        };
        match (rect, clip) {
            (Some(r), Some(c)) => Some(crate::dirty::intersect(&r, &c)),
            (Some(r), None) => Some(r),
            (None, c) => c,
        }
    }

    pub fn clip(&self) -> Option<Rect> {
        match *self {
            DrawItem::Image { clip, .. }
            | DrawItem::Icon { clip, .. }
            | DrawItem::Overlay { clip, .. }
            | DrawItem::MeterFill { clip, .. }
            | DrawItem::Erase { clip, .. }
            | DrawItem::Text { clip, .. }
            | DrawItem::Blip { clip, .. }
            | DrawItem::Tinted { clip, .. }
            | DrawItem::Canvas { clip, .. }
            | DrawItem::RadarCenter { clip, .. }
            | DrawItem::List { clip, .. }
            | DrawItem::Viewport { clip, .. } => clip,
            DrawItem::SurfaceBegin { .. } | DrawItem::SurfaceEnd => None,
        }
    }

    /// The same item moved by `(dx, dy)` — how [`compose_with`] draws into a
    /// surface whose buffer starts at the element's box, not at the screen's
    /// origin. Clips move with their rects.
    pub fn shifted(&self, dx: i32, dy: i32) -> DrawItem {
        let mv = |r: Rect| Rect {
            x: r.x + dx,
            y: r.y + dy,
            ..r
        };
        let mv_clip = |c: Option<Rect>| c.map(mv);
        let mut it = self.clone();
        match &mut it {
            DrawItem::Image { rect, clip, .. }
            | DrawItem::Icon { rect, clip, .. }
            | DrawItem::Overlay { rect, clip, .. }
            | DrawItem::MeterFill { rect, clip, .. }
            | DrawItem::Erase { rect, clip, .. }
            | DrawItem::Text { rect, clip, .. }
            | DrawItem::Tinted { rect, clip, .. }
            | DrawItem::Canvas { rect, clip, .. }
            | DrawItem::List { rect, clip, .. }
            | DrawItem::Viewport { rect, clip, .. } => {
                *rect = mv(*rect);
                *clip = mv_clip(*clip);
            }
            DrawItem::Blip { x, y, clip, .. } | DrawItem::RadarCenter { x, y, clip, .. } => {
                *x += dx;
                *y += dy;
                *clip = mv_clip(*clip);
            }
            DrawItem::SurfaceBegin { rect, full, .. } => {
                *rect = mv(*rect);
                *full = mv(*full);
            }
            DrawItem::SurfaceEnd => {}
        }
        it
    }

    /// The screen box this item paints into. A `Blip` is the 3x3 dot
    /// `compose_with` fills; everything else carries its rect.
    pub fn rect(&self) -> Rect {
        match *self {
            DrawItem::Image { rect, .. }
            | DrawItem::Icon { rect, .. }
            | DrawItem::Overlay { rect, .. }
            | DrawItem::MeterFill { rect, .. }
            | DrawItem::Erase { rect, .. }
            | DrawItem::Text { rect, .. }
            | DrawItem::Tinted { rect, .. }
            | DrawItem::Canvas { rect, .. }
            | DrawItem::List { rect, .. }
            | DrawItem::Viewport { rect, .. }
            | DrawItem::SurfaceBegin { rect, .. } => rect,
            DrawItem::SurfaceEnd => Rect {
                x: 0,
                y: 0,
                w: 0,
                h: 0,
            },
            // The widest primitive is `DrawSelected`'s box (radius 3), so a
            // blip's box is the 7x7 it can reach; the centre marker's is 5x5.
            DrawItem::Blip { x, y, .. } => Rect {
                x: x - 3,
                y: y - 3,
                w: 7,
                h: 7,
            },
            DrawItem::RadarCenter { x, y, .. } => Rect {
                x: x - 2,
                y: y - 2,
                w: 5,
                h: 5,
            },
        }
    }
}

/// The chrome an ItemList instances its cells from (`widgets.md` §4.2): the
/// ItemSlot root named by `UI_ItemList_ItemSlotID` gives the cell its pixel
/// size (the root's own w/h — measured, not configured) and its empty-slot
/// background (the icon child's EMPTY-state media), drawn at the icon
/// child's own rect inside the root — the standard 32×32 cell fills its
/// root; the 36×36 container cell (0x1000033F) seats its 32×32 icon child at
/// (2,2), the 2-px ring being the cell's chrome.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CellChrome {
    /// The empty-slot background surface DID, or **0** when the cell root's
    /// icon child authors no EMPTY-state media. Exactly one retail cell root
    /// is in that case — `0x10000343`, the spellbook row — and it draws its
    /// own [`CellChrome::root_media`] band instead of a per-slot backing.
    pub bg: u32,
    /// The cell ROOT's own media (§3.2: a region draws its own media before
    /// its children), and its layout draw-mode word. 0 = the root authors
    /// none, which is every cell but the spellbook row and the hotbar well.
    pub root_media: u32,
    pub root_draw_mode: u32,
    /// `m_elem_Text` (0x10000344, §4.2's cell anatomy): the label line a
    /// cell variant may carry beside its icon — the spellbook row's spell
    /// name. Its own rect inside the cell root and its resolved style.
    /// `None` = this cell variant authors none, which is every cell but the
    /// spellbook row.
    pub label: Option<CellText>,
    pub w: i32,
    pub h: i32,
    /// The icon child's rect relative to the cell root (bg and icon draw here).
    pub inset: Rect,
    /// `UI_ItemList_ShortcutOverlayArray` off the cell's
    /// `m_elem_Icon_ShortcutNum` (0x1000034A, §4.2): the digit badge a
    /// FILLED cell wears when its item is on hotbar slot i (0 = none).
    pub shortcut_overlays: [u32; SHORTCUT_SLOTS],
    /// `UI_ItemList_ShortcutOverlayArray_Empty`: the big digit an EMPTY
    /// hotbar slot shows (a full-cell opaque picture, drawn over the bg).
    pub shortcut_empty: [u32; SHORTCUT_SLOTS],
    /// `UI_ItemList_ShortcutOverlayArray_Ghosted` (`0x10000043`, `ui/panels.md`
    /// §6.22.6.1): the grey digits a ghosted cell wears (magic mode).
    pub shortcut_ghosted: [u32; SHORTCUT_SLOTS],
    /// `m_elem_Icon_Quantity` (0x100004F5, §4.2's badge paragraph): the
    /// stack-quantity Text's rect relative to the cell root and its resolved
    /// style (outline on, right+bottom, right margin 3, the halo font). `None`
    /// when the ItemSlot tree does not carry it — [`badge_style_fallback`]
    /// then applies over the icon rect.
    pub quantity: Option<QuantityBadge>,
    /// `m_elem_Icon_Selected` (0x10000342, §4.2): the selection frame the
    /// cell shows while its object is THE selected one — a cutout drawn OVER
    /// the icon (draw-mode word 3 → 4Alpha, §3.2/A·R10), toggled by
    /// SetVisible, never authored hidden. 0 = the ItemSlot root carries none.
    pub selected: u32,
    /// The selection element's OWN rect inside the cell root. On the 32×32
    /// cell it is the icon's box; on the spellbook row it is the whole
    /// 280×32 band, so it cannot be assumed to be the icon inset.
    pub selected_rect: Rect,
    /// The selection element comes BEFORE the icon child in the cell root's draw order
    /// (`widgets.md` §3.3's sibling law — the spellbook row `0x10000343` authors it at read
    /// order 1, the icon area at 2): `Some(draw_mode)` draws it UNDER the icon with its
    /// authored mode; `None` keeps §4.2's cutout over the icon (item UI1).
    pub selected_under: Option<u32>,
    /// `m_elem_Icon_OpenContainer` (0x10000450, `panels.md` §6.26.4): the
    /// open-container marker, with its own rect inside the cell root. `None`
    /// = this cell variant does not author it, which is every non-container
    /// cell. Which cell WEARS it is [`crate::binding::GridCell::open`].
    pub open_container: Option<CellOverlay>,
    /// `m_elem_Icon_Ghosted` (0x10000349, `widgets.md` §4.2; `panels.md` §6.20.8): the
    /// grey stipple a waiting item's cell shows (`SetWaitingState`), authored hidden, its
    /// own media and rect. `None` = this cell variant does not author it.
    pub ghost: Option<CellOverlay>,
    /// `m_elem_Icon_TradeState` (0x10000438, `panels.md` §6.7.4 item 4): the trade mark, its
    /// own media and rect inside the cell root. `None` = this cell variant authors none (or
    /// no media). Which cell WEARS it is [`crate::binding::GridCell::trade`].
    pub trade_mark: Option<CellOverlay>,
    /// `m_elem_Icon_SellState` (0x10000437, `panels.md` §6.7.4 item 4): the sell mark — the
    /// same law on `sellState`. Which cell WEARS it is [`crate::binding::GridCell::sell`].
    pub sell_mark: Option<CellOverlay>,
    /// The ten cooldown pies `0x1000054F`…`0x10000558` ("Cooldown 10"…"Cooldown 100",
    /// `widgets.md` §4.2's overlay table / §4.2.1 (d); item LK1), each its own media and rect;
    /// all `None` when the cell variant has no `0x10000348` child (step 1: no pie ever shows).
    pub cooldown_pies: [Option<CellOverlay>; 10],
    /// `framework.md` §3.19.1: the cell's own authored
    /// `UICore_Element_tooltip_ID` / `_tooltip_layout`, read off the ItemSlot
    /// tree because a cell in this client is drawn INSIDE its list rather
    /// than being an element of its own. `(0, 0)` = the tree authors none,
    /// and §3.19.4 is explicit that without a `tooltip_ID` there is no
    /// tooltip.
    pub tooltip_root: u32,
    pub tooltip_layout: u32,
    /// `UI_ItemList_AtLeastOneEmptySlot` (§4.2's growth rule) — a GROWABLE
    /// list keeps one trailing empty cell. Without it the pack view offers no
    /// vacant cell at the end, and "drop onto an empty pack slot" has nowhere
    /// to land. Resolved per ELEMENT (the flag is the list's, not the cell
    /// root's) even though the rest of the chrome is shared per cell root.
    pub at_least_one_empty: bool,
    /// `m_elem_Icon_DragAccept` (0x1000045A, §4.2): the three drag-accept
    /// frames a cell wears while a drag hovers it (`panels.md` §6.20.2's
    /// `SetDragAcceptState`). Which of them a cell root authors is DATA —
    /// the standard 32x32 cell bases its drag-accept element on 0x1000045D
    /// (accept + reject only), and the CONTAINER column's cell on
    /// 0x1000045E, which is the one carrying the "into this container" state
    /// `0x10000046`. A frame the tree does not author is 0 and paints
    /// nothing.
    pub drag_accept: DragAcceptArt,
    /// §4.2's per-pack **capacity** bar and its **structure** twin — the two
    /// Meters at (26,1) 5×30 the cell root authors under its overlays host
    /// (`CELL_CAPACITY_METER` / `CELL_STRUCTURE_METER`). `None` = this cell
    /// variant carries no such bar, which is one of the four gates that hide
    /// it. What DRIVES them is per-cell: [`crate::binding::GridCell`].
    pub capacity: Option<CellMeter>,
    pub structure: Option<CellMeter>,
}

/// A cell sub-element that draws TEXT at its own rect inside the cell root
/// (§4.2's `m_elem_Text`): the rect relative to the cell root's top-left and
/// the style its property chain resolves to.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CellText {
    pub rect: Rect,
    pub style: TextStyle,
}

/// A cell sub-element that draws one surface at its own rect inside the cell
/// root (§4.2's cell anatomy): the surface and the rect, relative to the cell
/// root's top-left.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CellOverlay {
    pub surface: u32,
    pub rect: Rect,
}

/// The `m_elem_Icon_DragAccept` element's three state medias (§4.2 /
/// `panels.md` §6.20.2). All three are authored draw-mode 3 -> Blit_4Alpha
/// over (§3.2 / A·R10), the same cutout composite the selection frame uses.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DragAcceptArt {
    /// `0x10000040` — this drop is legal here.
    pub accept: u32,
    /// `0x10000041` — legal drag, illegal target.
    pub reject: u32,
    /// `0x10000046` — into this container.
    pub into: u32,
    /// The DragAccept element comes BEFORE the overlays host (`0x1000033C`) in the cell
    /// root's draw order (`widgets.md` §3.3): its frame draws over the icon and UNDER the
    /// overlays (the shortcut digit) — the hotbar well's `0x1000045C` (`panels.md`
    /// §6.22.11, item HW1). `false` keeps the frame last, over everything.
    pub under_overlays: bool,
}

impl DragAcceptArt {
    /// The frame for a `SetDragAcceptState` state id (0 or `0x1000003F` =
    /// neutral = nothing painted).
    pub fn frame(self, state: u32) -> u32 {
        match state {
            DRAG_ACCEPT_ACCEPT => self.accept,
            DRAG_ACCEPT_REJECT => self.reject,
            DRAG_ACCEPT_INTO => self.into,
            _ => 0,
        }
    }
}

/// The ItemSlot's `m_elem_Icon_DragAccept` element (0x1000045A, §4.2).
pub const CELL_DRAG_ACCEPT: u32 = 0x1000_045A;
/// `UICore_Element_ShouldEraseBackground` (`0x51`, `widgets.md` §3.2 step 2 / §3.1.2):
/// the element clears its own box to transparent before it draws (item EC1).
pub const SHOULD_ERASE_BACKGROUND: u32 = 0x51;
/// The ItemSlot's `m_elem_Icon_Overlays` host (0x1000033C, §4.2).
pub const CELL_OVERLAYS: u32 = 0x1000_033C;
/// The ItemSlot's `m_elem_Text` (0x10000344, §4.2's cell anatomy) — the
/// label line the spellbook row carries beside its icon.
pub const CELL_TEXT: u32 = 0x1000_0344;
/// `SetDragAcceptState`'s state ids (`panels.md` §6.20.2).
pub const DRAG_ACCEPT_NEUTRAL: u32 = 0x1000_003F;
pub const DRAG_ACCEPT_ACCEPT: u32 = 0x1000_0040;
pub const DRAG_ACCEPT_REJECT: u32 = 0x1000_0041;
pub const DRAG_ACCEPT_INTO: u32 = 0x1000_0046;

/// **Item UM4** — the records an ItemList's written cells hold (`widgets.md` §4.2: each
/// cell is a UIItem instanced from the ItemSlot root, and every child of it a region holding
/// ONE image, §3.2). Per laid-out cell (the written cells and the padded empties the accept
/// states cover): the root's own media; the icon child's image — the object's composite
/// sources when filled (`SetImageByDID`), the EMPTY state's slot background when not; the
/// children whose authored media `Initialize` put up whether shown or hidden (the selection
/// frame, the ghost, the open-container marker, the trade and sell marks, each cooldown pie,
/// both bars' track and fill); the shortcut digit code-set by `SetShortcutNum` (§4.2
/// `m_elem_Icon_ShortcutNum`: the `_Empty` array on an empty cell, `_Ghosted` on a ghosted
/// one); the drag-accept child's entered state's frame (`panels.md` §6.20.2); and (item UM3)
/// the FONT each of the cell's Texts holds — the quantity badge's, the label line's. One entry per
/// holding child: the same DID in two cells is two links. [DERIVED — declared] our cells are
/// drawn inside their list, not elements: the set is read off §4.2's anatomy, a padded empty
/// holds as an empty cell, and the drag-accept child in its neutral state holds nothing.
pub fn cell_holds(chrome: &CellChrome, cells: &crate::binding::ItemCells) -> Vec<u32> {
    let mut out = Vec::new();
    let n = cells.cells.len().max(cells.accept.len());
    for i in 0..n {
        let c = cells.cells.get(i).copied().unwrap_or_default();
        out.push(chrome.root_media);
        match c.icon {
            Some(icon) => out.extend(c.layers.sources(icon)),
            None => out.push(chrome.bg),
        }
        out.push(chrome.selected);
        for o in [
            chrome.ghost,
            chrome.open_container,
            chrome.trade_mark,
            chrome.sell_mark,
        ]
        .into_iter()
        .chain(chrome.cooldown_pies)
        .flatten()
        {
            out.push(o.surface);
        }
        for m in [chrome.capacity, chrome.structure].into_iter().flatten() {
            out.extend([m.track, m.fill]);
        }
        let digits = match (c.icon, c.shortcut_ghosted) {
            (None, _) => &chrome.shortcut_empty,
            (Some(_), true) => &chrome.shortcut_ghosted,
            (Some(_), false) => &chrome.shortcut_overlays,
        };
        if let Some(d) = c.shortcut.and_then(|k| digits.get(k as usize)) {
            out.push(*d);
        }
        out.push(
            chrome
                .drag_accept
                .frame(cells.accept.get(i).copied().unwrap_or(0)),
        );
        // Item UM3: the cell's Texts' fonts (`world/memory.md` S12.1 item 5 (i)) — the
        // quantity badge's (the fallback style's when the ItemSlot tree carries none) and the
        // label line's, one link per laid-out cell.
        out.push(
            chrome
                .quantity
                .map_or(Some(BADGE_FONT), |q| q.style.font)
                .unwrap_or(0),
        );
        out.push(chrome.label.and_then(|l| l.style.font).unwrap_or(0));
    }
    out.retain(|&d| d != 0);
    out
}

/// **Item UM6** — the texts an ItemList's cells lay glyphs out for, as `(font, text)` — each
/// cell's two Texts (`widgets.md` §4.2's anatomy): `m_elem_Text`'s label line in its own
/// resolved font, and `m_elem_Icon_Quantity`'s badge in the badge's (the fallback style's when
/// the ItemSlot tree carries none). Read at the cells' write, the cells the draw lays out: a
/// one-cell fixed slot's label alone (its badge is never drawn), else [`cell_count`]'s cells.
/// Each run's glyphs link their font or the fallback 0x40000018 (`world/memory.md` S12.1
/// item 5 (ii)). [DERIVED — declared, the same row as [`cell_holds`]: our cells are drawn
/// inside their list, so the list holds its cells' glyph lists.]
pub fn cell_texts(
    el: &crate::tree::UiElement,
    chrome: &CellChrome,
    cells: &crate::binding::ItemCells,
) -> Vec<(u32, String)> {
    let label = |i: usize| cells.texts.get(i).cloned().flatten();
    let label_font = chrome.label.and_then(|l| l.style.font);
    let mut out = Vec::new();
    if is_single_cell(el, 0) {
        if let (Some(f), Some(t)) = (label_font, label(0)) {
            out.push((f, t));
        }
    } else {
        let badge_font = chrome.quantity.map_or(Some(BADGE_FONT), |q| q.style.font);
        for i in 0..cell_count(el, *chrome, cells.cells.len()) {
            if let (Some(f), Some(t)) = (label_font, label(i)) {
                out.push((f, t));
            }
            if let (Some(f), Some(q)) = (badge_font, cells.cells.get(i).and_then(|c| c.badge)) {
                out.push((f, q.to_string()));
            }
        }
    }
    out.retain(|(_, t)| !t.is_empty());
    out
}

/// Does this ItemList draw as ONE fixed cell over its whole rect (a
/// paperdoll slot, the backpack column's top-pack cell) rather than a grid?
/// `UI_ItemList_FixedListSize` **exactly 1** with nothing bound — `UpdateFixedSlots`'
/// one cell (`panels.md` §6.26.2's table: the two top containers author 1, 1×1).
///
/// Never −1 (item UI3): a growable list is `UpdateEmptySlots`' and an all-empty strip
/// ends at `⌊W / c⌋` cells (`widgets.md` §4.2 "`UpdateEmptySlots` exactly" step 2) — the
/// old `≤ 1` sent every EMPTY −1 list (the ground container's column and grid, the trade
/// and vendor strips, the spell-bar banks) down this one-cell path. Never 0 either: a
/// size of 0 is exactly 0 cells ([`cell_count`], item UI2).
pub fn is_single_cell(el: &crate::tree::UiElement, bound: usize) -> bool {
    bound == 0 && fixed_list_size(el) == 1
}

/// A one-cell fixed list's ONE cell (`widgets.md` §4.2, A·R404, item FW2): `UpdateLayout`
/// moves cells and never resizes them, so the cell is the ItemSlot root's own `w × h` at
/// (0, 0) less the scroll — never the list's rect. (All 185 such lists author exactly
/// their root's size, so at the authored size the two are the same pixels.)
pub fn single_cell_rect(el: &crate::tree::UiElement, rect: Rect, chrome: CellChrome) -> Rect {
    let (sx, sy) = el.scroll_offset;
    Rect {
        x: rect.x - sx,
        y: rect.y - sy,
        w: chrome.w,
        h: chrome.h,
    }
}

/// How many cells an ItemList lays out (`widgets.md` §4.2's growth rule): a
/// fixed-size list pads/trims to exactly N; a growable one is its bound cells,
/// **plus one trailing empty** when `UI_ItemList_AtLeastOneEmptySlot` is set —
/// which is the vacant slot a drop lands on at the end of a pack.
///
/// A growable SINGLE-ROW strip (`max_columns` −1) is `UpdateEmptySlots`' other arm
/// (`widgets.md` §4.2 *Grid, columns, growth*): its trailing empty cells are padded / trimmed
/// to the widget's width in cells, so a strip is never shorter than it is wide — the trade
/// lists and the vendor lists show a row of empty slots (item UI1); with
/// `UI_ItemList_AtLeastOneEmptySlot` a full strip still keeps one trailing empty (and
/// scrolls).
///
/// **Exactly, per `widgets.md` §4.2 "`UpdateEmptySlots` exactly" (A·R289, item UI2):**
/// - `FixedListSize` ≥ 0 → `UpdateFixedSlots`: that many cells — **0 is exactly 0 cells**, not
///   growable (the bound cells still win above a positive size, as before);
/// - −1, `max_columns` −1 (the single-row arm) → pad to `⌊W / c⌋`, the trim stopping at the first
///   filled trailing cell, so `max(⌊W / c⌋, k)`; then, with `AtLeastOneEmptySlot` and the last
///   cell filled, one more — `max(⌊W / c⌋, k + 1)`. The flag is read on this arm ONLY;
/// - −1, `max_rows` −1 → every trailing empty trimmed: the `k` bound cells;
/// - −1, neither → untouched: the `k` bound cells.
///
/// `W` is the list's own live width. Retail stores the count and re-runs the body on its six
/// triggers (the show, every `ResizeTo`, an add / delete) and never while hidden; this one path
/// is evaluated from the live width wherever a visible list is drawn or hit-tested, which those
/// triggers make the same number (a hidden list is neither drawn nor hit).
pub fn cell_count(el: &crate::tree::UiElement, chrome: CellChrome, bound: usize) -> usize {
    let fixed = fixed_list_size(el);
    if fixed == 0 {
        return 0;
    }
    if fixed > 0 {
        return bound.max(fixed as usize);
    }
    let minus_one = |name| {
        matches!(
            el.inq_property(name),
            Some(PropValue::Integer(v)) | Some(PropValue::Enum(v)) if *v as i32 == -1
        )
    };
    if minus_one(LISTBOX_MAX_COLUMNS) {
        let width_cells = (el.rect.w / chrome.w.max(1)).max(0) as usize;
        let n = width_cells.max(bound);
        if chrome.at_least_one_empty && n > 0 && n == bound {
            n + 1
        } else {
            n
        }
    } else {
        bound
    }
}

/// The size a list is padded/trimmed to: the panel's **runtime**
/// [`crate::tree::UiElement::list_size`] when it has set one, else the
/// layout's authored `UI_ItemList_FixedListSize`.
fn fixed_list_size(el: &crate::tree::UiElement) -> i32 {
    if let Some(n) = el.list_size {
        return n;
    }
    match el.inq_property(ITEMLIST_FIXED_SIZE) {
        Some(PropValue::Integer(v)) | Some(PropValue::Enum(v)) => *v as i32,
        _ => -1,
    }
}

/// The cell rects an ItemList lays out, as `(index, rect)` pairs in cell
/// order — the ONE place the §4.2/§4.3 cell geometry lives, so the draw walk
/// and a caller's hit test (retail's `GetItemUnderMouse`) can never disagree.
///
/// `rect` is the element's own box in whatever space the caller works in
/// (the walk passes the absolute rect; a hit test passes the same), `bound`
/// the number of cells the binding produced. A fixed-size list pads to
/// exactly N cells (the empties show the slot background); a growable one is
/// its bound cells. Cells are the ItemSlot root's size, placed by the ListBox
/// law — `max_columns` columns, row-major when `horizontal`, else
/// column-major — from the element's scroll origin (§4.3's `(−scrollX,
/// −scrollY)`, which [`crate::input::scroll_commit`] maintains off the bound
/// scrollbar). A cell WHOLLY outside the element rect is left out; a cell the
/// list's edge cuts is kept at its full rect and CLIPPED by the draw to the list
/// box (`widgets.md` §4.8 item 2: `DrawChildren` clips — no row snapping, no drop).
pub fn item_cell_rects(
    el: &crate::tree::UiElement,
    rect: Rect,
    chrome: CellChrome,
    bound: usize,
) -> Vec<(usize, Rect)> {
    let n = cell_count(el, chrome, bound);
    let horizontal = matches!(
        el.inq_property(LISTBOX_HORIZONTAL),
        Some(PropValue::Bool(true))
    );
    let (cw, ch) = (chrome.w.max(1), chrome.h.max(1));
    let max_columns = match el.inq_property(LISTBOX_MAX_COLUMNS) {
        Some(PropValue::Integer(v)) | Some(PropValue::Enum(v)) => Some(*v as i32),
        // No authored column count: as many as the width holds.
        _ => Some((rect.w / cw).max(1)),
    };
    let (cols, rows, place) = listbox_grid(n, max_columns, horizontal);
    let (sx, sy) = el.scroll_offset;
    let mut out = Vec::with_capacity(n);
    for i in 0..n {
        let (col, row) = place(i, cols, rows);
        let cr = Rect {
            x: rect.x + col as i32 * cw - sx,
            y: rect.y + row as i32 * ch - sy,
            w: cw,
            h: ch,
        };
        if cr.x + cr.w <= rect.x
            || cr.y + cr.h <= rect.y
            || cr.x >= rect.x + rect.w.max(cw)
            || cr.y >= rect.y + rect.h.max(ch)
        {
            continue;
        }
        out.push((i, cr));
    }
    out
}

/// `widgets.md` §4.3.1 item 1 for an ItemList: cell `i`'s origin in the PAPER — x = the
/// widths of the columns before its column, y = the heights of the rows before its row (§4.3's
/// grid, no spacing) — and its own size; `None` outside the list. Unlike
/// [`item_cell_rects`] it drops nothing and ignores the scroll origin.
pub fn item_cell_origin(
    el: &crate::tree::UiElement,
    rect: Rect,
    chrome: CellChrome,
    bound: usize,
    i: usize,
) -> Option<((i32, i32), (i32, i32))> {
    let n = cell_count(el, chrome, bound);
    if i >= n {
        return None;
    }
    let horizontal = matches!(
        el.inq_property(LISTBOX_HORIZONTAL),
        Some(PropValue::Bool(true))
    );
    let (cw, ch) = (chrome.w.max(1), chrome.h.max(1));
    let max_columns = match el.inq_property(LISTBOX_MAX_COLUMNS) {
        Some(PropValue::Integer(v)) | Some(PropValue::Enum(v)) => Some(*v as i32),
        _ => Some((rect.w / cw).max(1)),
    };
    let (cols, rows, place) = listbox_grid(n, max_columns, horizontal);
    let (col, row) = place(i, cols, rows);
    Some(((col as i32 * cw, row as i32 * ch), (cw, ch)))
}

/// The FULL extent an ItemList's cells occupy — §4.3's `ResizeScrollableArea`
/// paper size, before any clipping to the element's box. This is what
/// [`crate::tree::UiManager::scrollable_update`] weighs the list's own box
/// against to decide whether its scrollbar has anything to scroll.
pub fn item_grid_extent(
    el: &crate::tree::UiElement,
    rect: Rect,
    chrome: CellChrome,
    bound: usize,
) -> (i32, i32) {
    let n = cell_count(el, chrome, bound);
    let horizontal = matches!(
        el.inq_property(LISTBOX_HORIZONTAL),
        Some(PropValue::Bool(true))
    );
    let (cw, ch) = (chrome.w.max(1), chrome.h.max(1));
    let max_columns = match el.inq_property(LISTBOX_MAX_COLUMNS) {
        Some(PropValue::Integer(v)) | Some(PropValue::Enum(v)) => Some(*v as i32),
        _ => Some((rect.w / cw).max(1)),
    };
    let (cols, rows, _) = listbox_grid(n, max_columns, horizontal);
    (cols as i32 * cw, rows as i32 * ch)
}

/// The stack-quantity badge as the ItemSlot layout authors it (§4.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct QuantityBadge {
    pub rect: Rect,
    pub style: TextStyle,
}

/// One of the cell's two 5×30 bottom-up Meters (§4.2, A·R46 — board defect
/// 50): the per-pack **capacity** indicator [`CELL_CAPACITY_METER`] and its
/// **structure** twin [`CELL_STRUCTURE_METER`], read off the ItemSlot tree
/// like every other piece of cell chrome.
///
/// Both are `child_direction` **4** (bottom-up), so §4.1's dir-4 clip law
/// applies: the fill is the bottom `trunc(p·h)` rows of the full-size art,
/// unsquished, over the track.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CellMeter {
    /// The Meter's box relative to the cell root — retail's (26,1) 5×30.
    pub rect: Rect,
    /// The Meter's OWN media: the empty track (`0x6004D22` capacity /
    /// `0x6004D24` structure), draw-mode word 1.
    pub track: u32,
    /// Its child id 2's media: the fill (`0x6004D23` yellow / `0x6004D25`
    /// green).
    pub fill: u32,
    /// Child id 2's own box relative to the cell root — what §4.1's cut is taken
    /// of (`panels.md` §6.1.2, A·R377 [B432]); the draw clips it to [`Self::rect`].
    pub fill_rect: Rect,
}

/// The length of the shortcut overlay arrays — **18**, read out of the DAT,
/// one entry per hotbar well (`ui/panels.md` §6.22.1's eighteen).
///
/// The first nine entries are the nine digits; entries 9..17 are all the same
/// **blank** badge (the retail 2013 set: `0x060019ED`..`F5` then `0x06004BD3`
/// nine times on `UI_ItemList_ShortcutOverlayArray`, and `0x0600744C`..`54`
/// then `0x06004BD2` on `_Ghosted`). `SetShortcutNum` (§6.22.6) indexes the
/// array by the well number and hides the element only for a *negative* one —
/// it does not stop at nine — so the overflow row wears the blank frame.
/// Truncating these arrays to 9 was A1 board defect 14.
pub const SHORTCUT_SLOTS: usize = 18;

/// The property-name ids the draw walk reads, resolved from the
/// MASTER_PROPERTY record **by spelling** — the same data-driven join the
/// client uses (`uilayout.md` §3.7's name table; never hard-coded ids).
#[derive(Debug, Clone, Copy)]
pub struct TextProps {
    pub entry: u32,
    pub font: u32,
    /// `UICore_Text_fonts` — the array form retail templates carry; the
    /// scalar wins when both appear. [ASSUMPTION — screenshot gate] the
    /// FIRST array entry is the drawing font (the array's index semantics
    /// have no spec).
    pub fonts: u32,
    pub color: u32,
    /// `UICore_Text_font_colors` — same array rule as `fonts`.
    pub colors: u32,
    /// `UICore_Text_tag_font_colors` (0x1D, `ui/chat.md` §5.1.1) — resolved by
    /// spelling; `None` when the record lacks it.
    pub tag_colors: Option<u32>,
    pub h_just: u32,
    pub v_just: u32,
    /// `UICore_Text_{left,right,top,bottom}_margin`.
    pub margins: [u32; 4],
    /// `UICore_Text_outline` / `UICore_Text_font_outline_color` (0x21/0x22,
    /// §4.5) — resolved by spelling like the rest; `None` when the master
    /// record does not carry the name (the property is then never set).
    pub outline: Option<u32>,
    pub outline_color: Option<u32>,
    /// `UICore_Text_one_line` (§4.5) — resolved by spelling; `None` when the
    /// record lacks it (then every Text wraps).
    pub one_line: Option<u32>,
    /// `UICore_Text_truncate_text_to_fit` (§4.5) — resolved by spelling.
    pub truncate: Option<u32>,
    /// `UICore_Element_DrawAfterChildren` (§3.2 step 3: the element's own
    /// image/text over its children — the tab template's label-over-caps).
    pub draw_after_children: Option<u32>,
}

impl TextProps {
    pub fn from_master(mp: &MasterProperty) -> Option<TextProps> {
        Some(TextProps {
            outline: mp.name_id(b"UICore_Text_outline"),
            outline_color: mp.name_id(b"UICore_Text_font_outline_color"),
            one_line: mp.name_id(b"UICore_Text_one_line"),
            truncate: mp.name_id(b"UICore_Text_truncate_text_to_fit"),
            draw_after_children: mp.name_id(b"UICore_Element_DrawAfterChildren"),
            tag_colors: mp.name_id(b"UICore_Text_tag_font_colors"),
            entry: mp.name_id(b"UICore_Text_entry")?,
            font: mp.name_id(b"UICore_Text_font")?,
            fonts: mp.name_id(b"UICore_Text_fonts")?,
            color: mp.name_id(b"UICore_Text_font_color")?,
            colors: mp.name_id(b"UICore_Text_font_colors")?,
            h_just: mp.name_id(b"UICore_Text_horizontal_justification")?,
            v_just: mp.name_id(b"UICore_Text_vertical_justification")?,
            margins: [
                mp.name_id(b"UICore_Text_left_margin")?,
                mp.name_id(b"UICore_Text_right_margin")?,
                mp.name_id(b"UICore_Text_top_margin")?,
                mp.name_id(b"UICore_Text_bottom_margin")?,
            ],
        })
    }
}

/// Loaded STRING_TABLE records for `UICore_Text_entry` id-pair lookups — **every** STRING_TABLE
/// record of the local DAT (`UiDats::load`), the whole shipped set, so a lookup answers any
/// `m_tableID` a `StringInfo` names the way retail's per-call `DBObj::Get(QualifiedDataID(m_tableID,
/// 0x25))` does (`dat/stringmeta.md` §3.1.1 item 1; `dat/stringtable.md` §5): no subset, no gate
/// (item STR1). Loading the set once is this crate's I/O policy, not a table census.
#[derive(Default, Clone)]
pub struct StringTables {
    tables: std::collections::HashMap<u32, StringTable>,
    /// The STRING_STATE record the meta-language reads (`dat/stringmeta.md` §3.6 / §3.12 /
    /// §3.13); `None` until the loader sets it — the shims' fallbacks then.
    lang: Option<ac_dat::stringtable::LanguageInfo>,
}

impl StringTables {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn insert(&mut self, did: u32, t: StringTable) {
        self.tables.insert(did, t);
    }
    /// The STRING_STATE record (`0x41000000`).
    pub fn set_language(&mut self, lang: Option<ac_dat::stringtable::LanguageInfo>) {
        self.lang = lang;
    }

    /// **`StringInfo::InqStringInternal(out, bKeepMetaLetters)`** (`dat/stringmeta.md` §3.1,
    /// §3.1.1; item SM1) for a table-path `StringInfo`: the placeholder first; `m_stringID` 0
    /// or no table DID → `gsUninitialized`; no table → `gsMissingTable`; no key →
    /// `gsMissingString` (each leaving the placeholder); otherwise each `m_variables` key → its
    /// `StringInfoData::ToString` (§3.11 — a nested `StringInfo` rendered by this same door with
    /// the meta letters KEPT, its failure swallowed into its buffer), and the entry's meta path
    /// ([`ac_dat::stringtable::TableString::inq_internal`]).
    pub fn inq_string_internal(
        &self,
        si: &ac_dat::uilayout::StringInfo,
        keep_meta: bool,
    ) -> (Vec<u16>, ac_dat::stringmeta::GetStringErrorCode) {
        use ac_dat::stringmeta::GetStringErrorCode as G;
        let placeholder = || -> Vec<u16> {
            ac_dat::stringmeta::error_placeholder(si.string_id, si.table_id)
                .encode_utf16()
                .collect()
        };
        // `m_tableID == INVALID_DID` is not tested apart: the specs give INVALID_DID as 0
        // (`container.md`) and 0xFFFFFFFF (`didmapper.md`); neither is a loaded table, so the
        // lookup below answers it with the same buffer (only the code word differs).
        if si.string_id == 0 {
            return (placeholder(), G::Uninitialized);
        }
        let Some(t) = self.tables.get(&si.table_id) else {
            return (placeholder(), G::MissingTable);
        };
        let Some(e) = t.get(si.string_id) else {
            return (placeholder(), G::MissingString);
        };
        let lang = self.lang.as_ref();
        let mut nested = |inner: &ac_dat::uilayout::StringInfo| match &inner.literal {
            Some(lit) => lit.clone(),
            None => self.inq_string_internal(inner, true).0,
        };
        let mut vars: std::collections::HashMap<u32, Vec<u16>> = std::collections::HashMap::new();
        for (key, v) in &si.variables.entries {
            vars.insert(*key, v.data.to_value(lang, &mut nested));
        }
        e.inq_internal(|id| vars.get(&id).cloned(), lang, keep_meta)
    }

    /// **`StringInfo::InqString`** (§3.1 / §3.1.1): [`Self::inq_string_internal`] with the meta
    /// letters stripped, then `UnescapeString` on `gsSuccess` only.
    pub fn inq_string(
        &self,
        si: &ac_dat::uilayout::StringInfo,
    ) -> (String, ac_dat::stringmeta::GetStringErrorCode) {
        let (out, code) = self.inq_string_internal(si, false);
        let out = if code == ac_dat::stringmeta::GetStringErrorCode::Success {
            ac_dat::stringmeta::unescape_string(&out)
        } else {
            out
        };
        (String::from_utf16_lossy(&out), code)
    }
    /// Resolve (table, string) to text; variables render empty (their
    /// values are runtime state no DAT carries).
    pub fn resolve(&self, table_id: u32, string_id: u32) -> Option<String> {
        let t = self.tables.get(&table_id)?;
        Some(t.get(string_id)?.render(|_| None))
    }
    /// The raw entry, for a caller that supplies variable values
    /// (`TableString::render_vars`).
    pub fn get(&self, table_id: u32, string_id: u32) -> Option<&ac_dat::stringtable::TableString> {
        self.tables.get(&table_id)?.get(string_id)
    }
    /// Look a key up by its literal (`compute_str_hash(token)`, §3.4 —
    /// the `ID_*` ids are runtime hashes of their names).
    pub fn get_named(&self, table_id: u32, key: &str) -> Option<&ac_dat::stringtable::TableString> {
        self.get(
            table_id,
            ac_dat::stringtable::compute_str_hash(key.as_bytes()),
        )
    }

    /// **Diagnostic only** — which of the loaded tables carry this key, sorted.
    ///
    /// It answers *"the key is missing from the table I asked"* with *"...and it
    /// is in these"*, which is the difference between a dead end and a lead. It
    /// is deliberately NOT a lookup path: `dat/stringtable.md` §5 names the table
    /// each code path feeds (A·R84's enum map, A·R501's call-site census), and
    /// *"search every table for the hash is not a substitute for knowing the
    /// enum"* — a key absent from its named table is the placeholder (§3.1.1), not
    /// a find in another. Callers print this; nothing renders from it.
    pub fn tables_holding(&self, key: &str) -> Vec<u32> {
        let h = ac_dat::stringtable::compute_str_hash(key.as_bytes());
        let mut v: Vec<u32> = self
            .tables
            .iter()
            .filter(|(_, t)| t.get(h).is_some())
            .map(|(did, _)| *did)
            .collect();
        v.sort_unstable();
        v
    }
}

/// §4.5 `RecalculateTruncation`: the longest prefix of `text` whose width plus
/// the ellipsis fits `width`, with the ellipsis appended.
fn truncate_to_fit(
    atlas: crate::text::GlyphFonts<'_>,
    text: &str,
    ellipsis: &str,
    width: i32,
) -> String {
    let ell_w = atlas.measure(ellipsis);
    let mut out = String::new();
    for ch in text.chars() {
        let mut candidate = out.clone();
        candidate.push(ch);
        if atlas.measure(&candidate) + ell_w > width {
            break;
        }
        out = candidate;
    }
    out.push_str(ellipsis);
    out
}

/// Everything the walk needs beside the manager: where the root draws,
/// how text properties are named, and where string ids resolve.
#[derive(Default)]
pub struct DrawCtx<'a> {
    /// Added to the root element's own x/y — pass the negated root
    /// position to compose a panel at the frame origin.
    pub origin: (i32, i32),
    pub text_props: Option<TextProps>,
    pub strings: Option<&'a StringTables>,
    /// An ItemList element id → its cell chrome (`widgets.md` §4.2: the cell
    /// look is instanced from the ItemSlot layout by `UI_ItemList_ItemSlotID`,
    /// and the panel layout carries none). The caller resolves it from the
    /// ItemSlot layout; when it answers for an element, that element renders
    /// as a grid of bordered slot cells (bg per cell, the bound icon seated
    /// inside) laid out by the §4.3 ListBox law, NOT loose icons or text rows.
    pub cell_chrome: Option<&'a dyn Fn(u32) -> Option<CellChrome>>,
    /// Element ids that open a binding [`Scope`] for their subtree (a
    /// twice-instanced field whose children share ids — `panels.md` §7).
    /// ListBox rows scope themselves (host = the list, index = the row).
    pub scopes: &'a [u32],
    /// An element's object opacity (`ui/chat.md` §5.2's fade, `widgets.md` §3.1.1
    /// item 3): answers `SetMaterialOpacity`'s value for an element id that carries
    /// one. It lands on that element's own surface — or, when it owns none, the
    /// nearest ancestor's (`GetObjectA`) — and is applied once, to the finished
    /// surface; it never scales an image or a glyph.
    pub alpha_of: Option<&'a dyn Fn(u32) -> Option<f32>>,
}

/// `UICore_ListBox_max_columns` (0x5F, `widgets.md` §4.3): < 0 → one row of
/// n; else `clamp(max_columns, 1, n)` columns.
const LISTBOX_MAX_COLUMNS: u32 = 0x5F;
/// `UICore_ListBox_horizontal` (0x5C): TRUE → row-major fill; the default
/// FALSE fills column-major (a column of `rows`, then the next).
const LISTBOX_HORIZONTAL: u32 = 0x5C;
/// `UI_ItemList_FixedListSize` (0x10000015, §4.2): N > 0 pads/trims the list
/// to exactly N cells (empties draw their slot background).
const ITEMLIST_FIXED_SIZE: u32 = 0x1000_0015;

/// `UI_ItemList_IsContainer` (0x10000011, `panels.md` §6.26.1): the flag that
/// makes an ItemList a **container column** rather than an item grid. Both
/// lists are the same widget class and only this separates them; it decides
/// which id list the fill walks (`_containersList` vs `_itemsList`), which
/// capacity sizes the list (`_containersCapacity` vs `_itemsCapacity`), and
/// **whether a single click on a cell opens that container into the list's
/// `childList`** (§6.26.3.1 — A1 board defect 56).
const ITEMLIST_IS_CONTAINER: u32 = 0x1000_0011;

/// Is this ItemList a container column (`panels.md` §6.26.1's
/// `UI_ItemList_IsContainer`)? Read off the property chain, so the answer is
/// the DAT's and not a hand-kept list of element ids.
pub fn is_container_list(el: &crate::tree::UiElement) -> bool {
    match el.inq_property(ITEMLIST_IS_CONTAINER) {
        Some(PropValue::Bool(b)) => *b,
        Some(PropValue::Integer(v)) | Some(PropValue::Enum(v)) => *v != 0,
        _ => false,
    }
}

/// The §4.3 `UpdateLayout` cell placement for `n` items: (cols, rows) and
/// the index → (col, row) rule. Cell boxes are uniform here (one ItemSlot
/// root per list), so the per-column/per-row maxima collapse to the cell
/// size; no implicit inter-cell spacing.
/// index, cols, rows → (col, row).
type CellPlacer = fn(usize, usize, usize) -> (usize, usize);

fn listbox_grid(
    n: usize,
    max_columns: Option<i32>,
    horizontal: bool,
) -> (usize, usize, CellPlacer) {
    let n = n.max(1);
    let cols = match max_columns {
        Some(c) if c < 0 => n,
        Some(c) => (c.max(1) as usize).min(n),
        None => 1,
    };
    let rows = n.div_ceil(cols);
    fn row_major(i: usize, cols: usize, _rows: usize) -> (usize, usize) {
        (i % cols, i / cols)
    }
    fn col_major(i: usize, _cols: usize, rows: usize) -> (usize, usize) {
        (i / rows, i % rows)
    }
    (cols, rows, if horizontal { row_major } else { col_major })
}

/// The children of `idx` in draw order (`widgets.md` §3.3): the child list
/// as `AddChild` maintains it — **descending `z_level` head→tail, ascending
/// desc read order inside a band** — walked head first, so the HIGHEST z is
/// painted first and is furthest BACK (z is a depth). (A Viewport child is
/// walked — and emitted — in its z place like any other; see `walk_clipped`.)
fn children_draw_order(mgr: &UiManager, idx: usize) -> Vec<usize> {
    mgr.draw_order(idx)
}

/// §3.9's walk: depth-first from the root, children in creation (sibling)
/// order, invisible subtrees skipped. Values cross from the caller's
/// [`Bindings`] source here — at walk time, never earlier.
pub fn build_draw_list(
    mgr: &UiManager,
    root: usize,
    bindings: &dyn Bindings,
    ctx: &DrawCtx,
) -> Vec<DrawItem> {
    let mut out = Vec::new();
    let Some(el) = mgr.elements.get(root).filter(|e| e.visible) else {
        return out;
    };
    // `widgets.md` §3.1.1 item 1 + `framework.md` §3.15.3 item 4 (A·R404, item FW2):
    // `CreateRootElement`'s `SetShouldOwnObject(1)` re-reads an authored `0xCD` and an
    // `ObjectMode` 0 clears it — so a root owns its surface unless it authors 0. A root that
    // owns none never draws its own media (`widgets.md` §3.1: `DrawRegion` draws only on
    // HAS_OBJECT — the gameplay root's full-screen `0x060022BA` is never drawn) and paints
    // only its owning descendants ([`walk_unowned`]).
    if authors_object_mode_zero(el) {
        walk_unowned(mgr, root, ctx.origin, bindings, ctx, &mut out);
    } else {
        walk_surface(
            mgr, root, ctx.origin, None, None, None, bindings, ctx, &mut out,
        );
    }
    out
}

/// Does the element author `UICore_Element_ObjectMode` `0xCD` = 0 (`framework.md` §3.15.3
/// item 4: the nine top-level elements of both DAT sets that do — the gameplay root
/// `0x10000495` among them)?
fn authors_object_mode_zero(el: &crate::tree::UiElement) -> bool {
    matches!(
        el.inq_property(ELEMENT_OBJECT_MODE),
        Some(PropValue::Enum(0)) | Some(PropValue::Integer(0))
    )
}

/// `UIElementManager::DrawRegion` below an element with no object (`widgets.md` §3.1, A·R404):
/// its own media is not drawn and `UIRegion::DrawChildren` has no owner surface to paint a
/// non-owning descendant into — so only the descendants that own an object reach the screen,
/// each as its own surface, in the draw order.
fn walk_unowned(
    mgr: &UiManager,
    idx: usize,
    origin: (i32, i32),
    bindings: &dyn Bindings,
    ctx: &DrawCtx,
    out: &mut Vec<DrawItem>,
) {
    let el = &mgr.elements[idx];
    let at = (origin.0 + el.rect.x, origin.1 + el.rect.y);
    for c in children_draw_order(mgr, idx) {
        let ce = &mgr.elements[c];
        if !ce.visible {
            continue;
        }
        if owns_object(ce) {
            walk_surface(mgr, c, at, None, None, None, bindings, ctx, out);
        } else {
            walk_unowned(mgr, c, at, bindings, ctx, out);
        }
    }
}

/// `UICore_Element_ObjectMode` (0xCD): the property whose `OnSetAttribute` arm
/// runs `SetShouldOwnObject(value != 0)` (`widgets.md` §3.1.1 item 1).
pub const ELEMENT_OBJECT_MODE: u32 = 0xCD;

/// Does this element own a UI object of its own (`widgets.md` §3.1.1 item 1: an
/// authored `0xCD` of 1/2/3; `0` does not)? For every widget it is a
/// `UISurfaceObject`; for a Viewport a `UIViewportObject` (§3.1) — not a surface,
/// but an object all the same: skipped by its parent's `DrawChildren`, its quad
/// linked after the parent's (§4.7 item 2). [`compose_with`] tells the two apart.
pub fn owns_object(el: &crate::tree::UiElement) -> bool {
    el.owns_surface
        || matches!(
            el.inq_property(ELEMENT_OBJECT_MODE),
            Some(PropValue::Enum(v)) | Some(PropValue::Integer(v)) if *v != 0
        )
}

/// A `StringInfo` rendered to text — **`StringInfo::GetString`**, the accessor that never
/// tests the code (`dat/stringmeta.md` §3.1.1): a literal verbatim, else the `(table, id)`
/// pair through the string tables, and on EVERY failure the buffer `InqStringInternal` left —
/// `m_stringID` 0, no table DID, the table absent, the key absent and a missing variable all
/// draw `<string table error; token: 0x%08X tableDID: 0x%08X>`; a pass-2 meta failure draws
/// the partial render (item STR1 — the shipped Nether-resist line, `ui/panels.md` §6.13).
/// `None` only when no tables were handed in at all. `framework.md` §3.19.4's authored
/// `UICore_Element_tooltip_entry` takes the same road, which is why this is public.
///
/// The string tables carry line breaks as a two-character backslash-n escape
/// (the fellowship paragraph), which retail's Text renders as a real break.
/// [OBSERVED — the retail Fellowship shot]
pub fn string_info_text_with(si: &StringInfo, strings: Option<&StringTables>) -> Option<String> {
    match &si.literal {
        // `SI_LITERAL`: `out = m_LiteralValue`; `InqString` unescapes on its `gsSuccess`
        // (`dat/stringmeta.md` §3.1).
        Some(lit) => Some(String::from_utf16_lossy(
            &ac_dat::stringmeta::unescape_string(lit),
        )),
        // The table path: `InqString`'s buffer whatever the code (§3.1.1's table, every row).
        None => Some(strings?.inq_string(si).0),
    }
}

fn string_info_text(si: &StringInfo, ctx: &DrawCtx) -> Option<String> {
    string_info_text_with(si, ctx.strings)
}

/// `UIElement::InqProperty` against an explicit state (the walk's EFFECTIVE
/// state — inherited from a parent, or bound per row — rather than the
/// element's own `cur_state`): instance overrides, that state's collection,
/// then the base state's.
/// One property as `el` resolves it in `state` through its chain (instance, the
/// state's desc, the base) — the read `prop_in` makes, for a caller outside the walk.
pub fn element_prop(el: &crate::tree::UiElement, state: u32, name: u32) -> Option<&PropValue> {
    prop_in(el, state, name)
}

pub(crate) fn prop_in(el: &crate::tree::UiElement, state: u32, name: u32) -> Option<&PropValue> {
    if let Some((_, v)) = el.instance_props.iter().find(|(n, _)| *n == name) {
        return Some(v);
    }
    if let Some(st) = el.desc.states.get(state) {
        if let Some(p) = crate::resolve::state_property(st, name) {
            return p.value.as_ref();
        }
    }
    crate::resolve::state_property(&el.desc.base, name).and_then(|p| p.value.as_ref())
}

/// [DERIVED — declared: no spec line for these kinds] the font a ListBox's or Menu's bound
/// rows and a game widget's bound label draw in when the element's chain names none — this
/// client draws them as the element's own text, where retail's rows and labels are Text
/// elements of their own. `0x40000000`, the font the draw contexts passed before item UM5.
pub const STAND_IN_FONT: u32 = 0x4000_0000;

/// Is `widget` a Text (`widgets.md` §4.4: a Button IS a Text; a Field is drawn as one; the
/// option checkbox is a boolean Button)?
pub(crate) fn is_text_class(widget: crate::tree::Widget) -> bool {
    use crate::tree::Widget;
    matches!(widget, Widget::Text | Widget::Field | Widget::Button)
        || widget == Widget::Game(OPTION_CHECKBOX)
}

/// **Item UM5** — the font an element whose chain names none draws in: a Text's constructor
/// seed `Default` 0x40000002 (`widgets.md` §4.5.6 item 6, [`crate::text::FONT_SEED`]); our
/// stand-ins' [`STAND_IN_FONT`]. The one answer the draw ([`text_style_in`]) and the font's
/// holder (`crate::media`) share.
pub(crate) fn unnamed_font(widget: crate::tree::Widget) -> u32 {
    if is_text_class(widget) {
        crate::text::FONT_SEED
    } else {
        STAND_IN_FONT
    }
}

/// The font an element's own chain names under `state`: the scalar `UICore_Text_font`
/// (`font`) first, then the first entry of the `UICore_Text_fonts` array (`fonts`) — `None`
/// when it names none. The one resolution the draw ([`text_style_in`]) and the font's holder
/// (`crate::media`, item UM3) share.
pub(crate) fn font_in(
    el: &crate::tree::UiElement,
    state: u32,
    font: u32,
    fonts: u32,
) -> Option<u32> {
    match prop_in(el, state, font) {
        Some(PropValue::DataFile(d)) if *d != 0 => Some(*d),
        _ => match prop_in(el, state, fonts) {
            Some(PropValue::Array(a)) => match a.first().and_then(|p| p.value.as_ref()) {
                Some(PropValue::DataFile(d)) if *d != 0 => Some(*d),
                _ => None,
            },
            _ => None,
        },
    }
}

/// Resolve an element's text style through the property chain (scalar
/// `UICore_Text_font`/`font_color` first, then the first entry of the
/// ARRAY forms retail templates carry — see `TextProps`).
fn text_style(ctx: &DrawCtx, el: &crate::tree::UiElement) -> TextStyle {
    text_style_in(ctx, el, el.cur_state)
}

/// [`text_style`] against the walk's effective state (a tab's 0xB/0xC
/// colour variants, a row's Online/Offline state, a ghosted button's grey).
fn text_style_in(ctx: &DrawCtx, el: &crate::tree::UiElement, state: u32) -> TextStyle {
    let Some(tp) = ctx.text_props else {
        return TextStyle::default();
    };
    let inq = |name: u32| prop_in(el, state, name);
    let first = |v: Option<&PropValue>| match v {
        Some(PropValue::Array(a)) => a.first().and_then(|p| p.value.as_ref()).cloned(),
        _ => None,
    };
    let font = font_in(el, state, tp.font, tp.fonts);
    let color = match inq(tp.color) {
        Some(PropValue::Color(c)) => *c,
        _ => match first(inq(tp.colors)) {
            Some(PropValue::Color(c)) => c,
            _ => 0xFFFF_FFFF,
        },
    };
    // `widgets.md` §4.5.1: an element that does not author a justification
    // has the CONSTRUCTOR's literal — 2 horizontally, 4 vertically — and
    // both are fall-through values, i.e. the NEAR edge. The seed is written
    // out rather than left as 0 (which lands on the same arm) so the value
    // this client uses is the value §4.5.1 states.
    let ej = |name: u32, seed: u32| match inq(name) {
        Some(PropValue::Enum(v)) => *v,
        _ => seed,
    };
    let margin = |name: u32| match inq(name) {
        Some(PropValue::Integer(v)) => *v as i32,
        _ => 0,
    };
    // §4.5: `UICore_Text_outline` set (any non-zero form) turns the outline
    // pass on; its colour is 0x22 when authored, else the ctor's black.
    let outline_on = match tp.outline.and_then(inq) {
        Some(PropValue::Bool(b)) => *b,
        Some(PropValue::Integer(v)) | Some(PropValue::Enum(v)) => *v != 0,
        _ => false,
    };
    let outline = outline_on.then(|| match tp.outline_color.and_then(inq) {
        Some(PropValue::Color(c)) => *c,
        _ => OUTLINE_DEFAULT,
    });
    let flag = |v: Option<&PropValue>| match v {
        Some(PropValue::Bool(b)) => *b,
        Some(PropValue::Integer(v)) | Some(PropValue::Enum(v)) => *v != 0,
        _ => false,
    };
    let one_line = flag(tp.one_line.and_then(inq));
    // `UICore_Text_truncate_text_to_fit` is authored as the ellipsis
    // StringInfo itself (0x037DDBC3 "..." on the §6.15 row name): present =
    // truncate, and its string is [`ELLIPSIS`].
    let truncate = tp.truncate.and_then(inq).is_some();
    TextStyle {
        font: Some(font.unwrap_or_else(|| unnamed_font(el.widget))),
        color,
        h_just: ej(tp.h_just, crate::text::H_SEED),
        v_just: ej(tp.v_just, crate::text::V_SEED),
        margins: tp.margins.map(margin),
        outline,
        one_line,
        truncate,
    }
}

/// `widgets.md` §4.5's INDEXED colour array: the element's whole
/// `UICore_Text_font_colors` (0x1B) under the effective state. The scalar
/// `UICore_Text_font_color` is not part of it — it is the fallback for an
/// index the array does not carry, which is how retail's canonical
/// `[normal, green, red]` behaves for an out-of-range index.
fn text_palette(ctx: &DrawCtx, el: &crate::tree::UiElement, state: u32) -> Vec<u32> {
    let Some(tp) = ctx.text_props else {
        return Vec::new();
    };
    color_array(el, state, tp.colors)
}

/// A Color-array property (`font_colors`, `tag_font_colors`) as `el` resolves it in
/// `state` through its property chain — the packed colours in array order; empty when
/// the chain carries none.
pub fn color_array(el: &crate::tree::UiElement, state: u32, name: u32) -> Vec<u32> {
    match prop_in(el, state, name) {
        Some(PropValue::Array(a)) => a
            .iter()
            .map(|p| match p.value.as_ref() {
                Some(PropValue::Color(c)) => *c,
                _ => 0xFFFF_FFFF,
            })
            .collect(),
        _ => Vec::new(),
    }
}

/// Turn a binding's [`TextSpan`]s — whose `color` is a `font_colors` INDEX,
/// never a colour (`types/appraisal.md` §3.14.1 / §4.18) — into runs carrying
/// the packed colour the element's own array gives that index.
///
/// **An index the array does not carry is a SILENT NO-OP, not a fallback**
/// (`ui/frontend.md` §6.7.2): `SetFontColorHelper` fetches the array property,
/// asks it for its element COUNT and compares the index against it
/// **unsigned**, jumping out on `index >= count` — so the CURRENT colour stays
/// as it was. It is not a clamp, not index 0, and not black. That is why the
/// running colour below starts at the element's own scalar ink (the state
/// before any span has spoken) and is only ever moved by an index the array
/// really carries.
///
/// The old body took `unwrap_or(style.color)`, which is a fallback: it made
/// every out-of-range span RESET to the scalar instead of inheriting its
/// predecessor's. On a Text with no array at all the two agree, which is why
/// it survived — the difference shows the moment one span in a run is out of
/// range and the ones before it were not.
fn resolve_spans(
    ctx: &DrawCtx,
    el: &crate::tree::UiElement,
    state: u32,
    style: &TextStyle,
    spans: Vec<TextSpan>,
) -> Vec<(String, u32)> {
    let palette = text_palette(ctx, el, state);
    let inks = span_inks(&palette, style.color, &spans);
    spans
        .into_iter()
        .zip(inks)
        .map(|(s, ink)| (s.text, ink))
        .collect()
}

/// `SetFontColorHelper`'s index rule alone (`ui/frontend.md` §6.7.2), over a
/// resolved palette — the part worth testing without a tree.
///
/// The current ink starts at the element's own scalar (the only thing it has
/// said before any span speaks) and is moved ONLY by an index the array really
/// carries. An index it does not carry changes nothing.
fn span_inks(palette: &[u32], scalar: u32, spans: &[TextSpan]) -> Vec<u32> {
    let mut current = scalar;
    spans
        .iter()
        .map(|s| {
            if let Some(c) = palette.get(s.color as usize).copied() {
                current = c;
            }
            // A span whose glyphs carry their own colour (a tag's) draws in it and
            // leaves the running colour as its index set it.
            s.ink.unwrap_or(current)
        })
        .collect()
}

/// The UI string table (`panels.md` §7: table enum 0x10000001 = 0x23000001).
pub const UI_STRING_TABLE: u32 = 0x2300_0001;
/// `truncate_text_to_fit`'s ellipsis string (§4.5 / §6.15): the property's
/// own value is the StringInfo (UI table, id 0x037DDBC3) whose text is "..."
/// in both retail sets — pinned here so a `Copy` style carries the flag alone.
pub const ELLIPSIS_STRING: u32 = 0x037D_DBC3;
pub const ELLIPSIS: &str = "...";

/// A Text element's resolved style, for callers outside the walk (the cell
/// chrome resolver reads the quantity badge's style off the ItemSlot tree).
pub fn resolve_text_style(ctx: &DrawCtx, el: &crate::tree::UiElement) -> TextStyle {
    text_style(ctx, el)
}

/// [`resolve_text_style`] under a state OTHER than the element's current one —
/// what a Button would draw if it entered `state`, which is how a gate asks
/// what `widgets.md` §4.4's hover swap is worth without hovering anything.
pub fn resolve_text_style_in(ctx: &DrawCtx, el: &crate::tree::UiElement, state: u32) -> TextStyle {
    text_style_in(ctx, el, state)
}

/// The DAT-side half of a Text's content: its `UICore_Text_entry` under the
/// element's effective state, resolved through the string tables.
///
/// The draw walk asks the **binding first** and falls back to this; a caller
/// that needs to know what a Text will draw before the walk runs (to measure
/// it, say) has to ask both in the same order, which is why this half is
/// public rather than re-spelled at the call site.
pub fn authored_text(ctx: &DrawCtx, el: &crate::tree::UiElement) -> Option<String> {
    let tp = ctx.text_props?;
    match prop_in(el, el.cur_state, tp.entry) {
        Some(PropValue::StringInfo(si)) => string_info_text(si, ctx),
        Some(PropValue::String(s)) => Some(ac_types::cp1252::decode(s).into_owned()),
        _ => None,
    }
}

/// The stack-quantity badge's style when no ItemSlot tree was resolved for
/// the cell (`widgets.md` §4.2's badge paragraph, read off the spec rather
/// than the DAT): template 0x10000377's font 0x40000001 + white ink, and
/// the ItemSlot instance's overrides — outline on (the ctor-default black
/// halo), right + bottom justified, right margin 3.
pub fn badge_style_fallback() -> TextStyle {
    TextStyle {
        font: Some(BADGE_FONT),
        color: 0xFFFF_FFFF,
        h_just: crate::text::H_RIGHT,
        v_just: crate::text::V_BOTTOM,
        margins: [0, 3, 0, 0],
        outline: Some(OUTLINE_DEFAULT),
        one_line: true,
        truncate: false,
    }
}

/// `widgets.md` §4.8 for a **Text**: publish the paper size a scrolled Text
/// holds, against the span it actually shows.
///
/// The §4.3/§4.8 machinery is per-scrollable and knows nothing about widget
/// kind, so this is the whole of what a Text needs — but it needs it from the
/// rasteriser's side, because the paper size is `pitch × the number of wrapped
/// lines` and only [`crate::text::span_lines`] knows how many that is.
///
/// **The visible span is not the element's rect.** §4.5 shrinks the text box
/// by the four margins before laying a single line out, so the body that
/// scrolls is `rect − (top + bottom)` tall; comparing the paper against the
/// whole box under-reports the overhang by exactly those margins and the last
/// line stays unreachable.
///
/// The step is ONE LINE: the area is not a ListBox, so the bar moves the body
/// whole lines and the last line lands flush with the bottom instead of a
/// part-line hanging out of the box.
///
/// Without this a bar has no area at all: it draws, it takes gestures, and it
/// moves nothing — a body longer than its box simply loses its tail. Every
/// scrolled Text in the client goes through here; there is no second spelling.
pub fn sync_text_scrollable<'a>(
    mgr: &mut crate::tree::UiManager,
    props: &crate::tree::WidgetProps,
    text: usize,
    style: &TextStyle,
    atlas: impl Into<crate::text::GlyphFonts<'a>>,
    spans: &[(String, u32)],
) {
    let atlas: crate::text::GlyphFonts<'a> = atlas.into();
    let rect = mgr.elements[text].rect;
    let [ml, mr, mt, mb] = style.margins;
    let box_w = (rect.w - ml - mr).max(1);
    let box_h = (rect.h - mt - mb).max(0);
    let pitch = (atlas.element().font.max_char_height as i32).max(1);
    let lines = crate::text::span_lines(atlas, spans, box_w, !style.one_line).len() as i32;
    // `widgets.md` §4.5.5: the paper is the glyph extent (plus the margins, which cancel in
    // `paper − box`). A wrapping Text's lines fit its box; a ONE-LINE Text's paper is as
    // wide as its line, which is what lets its x scroll (item CE2).
    let paper_w = if style.one_line {
        let all: String = spans.iter().map(|(t, _)| t.as_str()).collect();
        crate::caret::GlyphList::build(atlas, &all, box_w, false).extent_w()
    } else {
        box_w
    };
    mgr.scrollable_update_in(
        props,
        text,
        (paper_w, pitch * lines),
        (box_w, pitch),
        (box_w, box_h),
    );
    // `RecalculateGlyphList` then calls `SetScrollableXY(the offsets it holds, noclamp
    // TRUE)` — no clamp, and so no effect (`widgets.md` §4.5.5 item 4 / §4.8.3 item 10,
    // A·R288 CORRECTED). Text arriving below the view never moves the offset.
    //
    // The line records the Text's `InqScrollDelta` reads (§4.5.5 item 5), rebuilt only
    // when the glyphs or the wrap width changed.
    let key = {
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        for (t, _) in spans {
            t.hash(&mut h);
        }
        box_w.hash(&mut h);
        (!style.one_line).hash(&mut h);
        h.finish()
    };
    if mgr.text_lines(text).map(|(k, _)| k) != Some(key) {
        let all: String = spans.iter().map(|(t, _)| t.as_str()).collect();
        let list = crate::caret::GlyphList::build(atlas, &all, box_w, !style.one_line);
        mgr.set_text_lines(text, key, list.lines);
    }
}

/// One scrolled Text and the two things measuring it needs, as
/// [`scrolled_texts`] resolved them.
pub struct ScrolledText {
    /// The element's index in the tree.
    pub element: usize,
    pub style: TextStyle,
    /// What the element will draw, in the order the draw walk resolves it.
    pub spans: Vec<(String, u32)>,
}

/// Every **Text** in the tree that is a §4.8 scrollable — one that authors
/// `UICore_Scrollable_vertical_scrollbar` — with the string it will draw and
/// the style it will draw it in.
///
/// This is the SELECTION half of publishing a Text's scroll paper, split from
/// the measuring half ([`sync_text_scrollable`]) for one reason: the font
/// atlas comes out of a cache the caller owns mutably, and the string comes
/// out of a [`DrawCtx`] that borrows the same environment immutably. A caller
/// runs this first, then fetches each font, then measures — and both the
/// screen and its gate run the same selection rather than two spellings of
/// "which Texts are these".
///
/// Driven off the PROPERTY and never off a list of element ids: a Text that
/// names a bar IS a scrollable, so a page that gains a fourth one is covered
/// the day the DAT says so.
///
/// Hidden elements are skipped — a page that is not up has nothing to scroll,
/// and measuring it would fetch fonts for five pages every repaint.
pub fn scrolled_texts(
    mgr: &crate::tree::UiManager,
    props: &crate::tree::WidgetProps,
    ctx: &DrawCtx,
    bindings: &dyn Bindings,
) -> Vec<ScrolledText> {
    let Some(bar_prop) = props.scroll.vertical_scrollbar else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for element in 0..mgr.elements.len() {
        let el = &mgr.elements[element];
        if el.widget != crate::tree::Widget::Text || !mgr.is_shown(element) {
            continue;
        }
        if el.inq_property(bar_prop).is_none() {
            continue;
        }
        let id = el.desc.element_id;
        // The same two sources the draw walk consults, in the same order —
        // bound spans, bound text, then the authored `UICore_Text_entry`.
        // Asking only one of them measures a different string from the one
        // that is drawn, which is how a paper size comes out quietly wrong.
        let spans: Vec<(String, u32)> = match bindings.text_indexed(id).or_else(|| el.spans.clone())
        {
            Some(s) => s.into_iter().map(|s| (s.text, 0)).collect(),
            None => match bindings.text(id).or_else(|| authored_text(ctx, el)) {
                Some(t) => vec![(t, 0)],
                None => continue,
            },
        };
        out.push(ScrolledText {
            element,
            style: text_style(ctx, el),
            spans,
        });
    }
    out
}

/// Template 0x10000377's font — the halo font the badge draws with (§4.2).
pub const BADGE_FONT: u32 = 0x4000_0001;

/// The ItemSlot's `m_elem_Icon_Quantity` element (0x100004F5, §4.2).
pub const CELL_QUANTITY: u32 = 0x1000_04F5;

/// The ItemSlot's `m_elem_Icon_Selected` element (0x10000342, §4.2) — the
/// selection frame over a selected cell's icon.
pub const CELL_SELECTED: u32 = 0x1000_0342;

/// The ItemSlot's `m_elem_Icon_OpenContainer` element (0x10000450, §4.2 /
/// `panels.md` §6.26.4) — the marker on the cell whose container the child
/// grid is currently showing. `UpdateOpenContainerIndicator(id)` walks every
/// cell and calls `SetOpenContainerState(cell.itemID == id && id != 0)`, whose
/// whole body is a `SetVisible`; there is no other state, so it is purely the
/// list's `openItemID` projected onto its cells. Only the container-cell
/// variants author it.
pub const CELL_OPEN_CONTAINER: u32 = 0x1000_0450;
/// `m_elem_Icon_Ghosted` (0x10000349, `widgets.md` §4.2): the waiting item's ghost (item GS3).
pub const CELL_GHOSTED: u32 = 0x1000_0349;
/// `m_elem_Icon_TradeState` (`ui/panels.md` §6.7.4 item 4): the cell's trade mark, shown while
/// the object's client-local `tradeState` is non-zero.
pub const CELL_TRADE_MARK: u32 = 0x1000_0438;
/// The cell's sell mark (`ui/panels.md` §6.7.4 item 4: `sellState`, child `0x10000437`).
pub const CELL_SELL_MARK: u32 = 0x1000_0437;
/// The first of the ten cooldown pies (`widgets.md` §4.2; `0x1000054F` + k, k = 0…9).
pub const CELL_COOLDOWN_PIE: u32 = 0x1000_054F;
/// The cell child `UpdateCooldownDisplay` gates on (`widgets.md` §4.2.1 (d) step 1).
pub const CELL_STRUCTURE_BAR: u32 = 0x1000_0348;

/// The cell's **capacity** bar (§4.2, A·R46 — board defect 50): an ordinary
/// engine Meter at (26,1) 5×30, `child_direction` 4 (bottom-up), driven every
/// `UIItem_Update` by `UpdateCapacityDisplay`.
pub const CELL_CAPACITY_METER: u32 = 0x1000_0347;

/// Its **structure** twin (§4.2) — the same widget on the SAME pixels, driven
/// by `_structure / _maxStructure`. The two never both apply to one object on
/// retail data, but **neither authors `hide`**, so a client that instantiates
/// the cell and never runs the two `Update*` bodies draws BOTH, full-track, on
/// every filled cell. That is why both rules live here.
pub const CELL_STRUCTURE_METER: u32 = 0x1000_0348;

/// `UICore_Meter_child_direction` (0x6F): the fill axis. Default 1.
const METER_CHILD_DIRECTION: u32 = 0x6F;
/// `UICore_Meter_frame_meter` (0x67), `frame_array` (0x6D), `frame_array_draw_mode` (0x6E)
/// — §4.1's frame meter.
const METER_FRAME_METER: u32 = 0x67;
const METER_FRAME_ARRAY: u32 = 0x6D;
const METER_FRAME_ARRAY_DRAW_MODE: u32 = 0x6E;
/// `UICore_Meter_position` (0x69) — the meter's IMMEDIATE level, the property
/// a handler writes when it must not smooth (`widgets.md` §4.1's value flow;
/// `panels.md` §6.11.1: the power bar *"tracks the charge exactly"*). Neither
/// layout authors it; a runtime write ([`crate::tree::UiManager::set_meter_position`])
/// is read here when no binding answers for the element.
pub const METER_POSITION: u32 = 0x69;
/// `UICore_Meter_goal_position` (0x66) — the smoothed route. Untouched by the
/// power bar; a gate asserts its absence.
pub const METER_GOAL_POSITION: u32 = 0x66;
/// The fill child is element id 2 by convention (`widgets.md` §4.1).
/// A Meter's fill child (`widgets.md` §4.1): the engine child id whose media
/// is clipped to the value fraction while its empty siblings draw whole.
/// Public so a gate can find the drawn fill and read the fraction back off
/// the composed frame rather than off the binding that produced it.
pub const METER_FILL_CHILD: u32 = 0x0000_0002;

/// The state an element DRAWS (`widgets.md` §3.4, `framework.md` §3.4): its own `m_state` —
/// what creation entered (`Initialize`'s `SetState(default)`, a Button's `UpdateState_`), a
/// relay handed it, or code wrote; state 0 is the unstyled base desc (A·R104). **Item WG1:**
/// the draw-time fallbacks (a state-0 child drawn in its parent's state; a Button drawn in
/// state 1) are gone — the relays and `UpdateState_` (U137) now run where retail runs them.
/// `inherited` is no longer read.
pub fn effective_state(el: &crate::tree::UiElement, inherited: Option<u32>) -> u32 {
    effective_state_at(el, el.cur_state, inherited)
}

/// [`effective_state`] as it would answer with the element's own state `cur` — what a
/// state write's mark compares before and after the write (item DD2).
pub fn effective_state_at(_el: &crate::tree::UiElement, cur: u32, _inherited: Option<u32>) -> u32 {
    cur
}

/// `UICore_Element_ImageTileOffset_X` / `_Y` (`widgets.md` §3.2; item LK1).
pub const IMAGE_TILE_OFFSET_X: u32 = 0x54;
pub const IMAGE_TILE_OFFSET_Y: u32 = 0x55;

/// `UIOption_Checkbox` (`panels.md` §4's game widget registry, 0x10000035):
/// the labelled boolean button the option panels and the social pages use.
pub const OPTION_CHECKBOX: u32 = 0x1000_0035;

/// §4.4 Button state ids: normal and checked-normal.
pub const BUTTON_NORMAL: u32 = 1;
pub const BUTTON_CHECKED: u32 = 6;

/// The region walk with an active clip (the Meter fill applies one to its fill
/// child's subtree; every other element passes `clip` through untouched).
#[allow(clippy::too_many_arguments)]
fn walk_clipped(
    mgr: &UiManager,
    idx: usize,
    origin: (i32, i32),
    clip: Option<Rect>,
    inherited: Option<u32>,
    scope: Option<Scope>,
    bindings: &dyn Bindings,
    ctx: &DrawCtx,
    out: &mut Vec<DrawItem>,
) {
    let el = &mgr.elements[idx];
    if !el.visible {
        return;
    }
    // `widgets.md` §3.1.1 item 1: an element authoring `0xCD` is its own surface.
    if owns_object(el) {
        walk_surface(mgr, idx, origin, clip, inherited, scope, bindings, ctx, out);
        return;
    }
    // §3.1.1 item 3: an opacity written at an element with no object of its own
    // goes to the nearest ancestor's (`UIRegion::GetObjectA`) — the innermost
    // surface still open in the list.
    if let Some(o) = ctx.alpha_of.and_then(|f| f(el.desc.element_id)) {
        set_open_surface_opacity(out, o);
    }
    walk_clipped_body(mgr, idx, origin, clip, inherited, scope, bindings, ctx, out);
}

/// One element's subtree as its own surface (`widgets.md` §3.1.1): a
/// [`DrawItem::SurfaceBegin`] at the element's box — cut to the ancestor clip,
/// outside which nothing of it can paint (§4.8.2) — at the opacity its
/// `ChatInterface` last wrote (`alpha_of`), else the material default 1.0
/// (item 3: `SetUIObject` writes none), then the subtree, then the close.
/// Where the finished surface lands relative to its parent's is
/// [`compose_with`]'s job (item 2).
#[allow(clippy::too_many_arguments)]
fn walk_surface(
    mgr: &UiManager,
    idx: usize,
    origin: (i32, i32),
    clip: Option<Rect>,
    inherited: Option<u32>,
    scope: Option<Scope>,
    bindings: &dyn Bindings,
    ctx: &DrawCtx,
    out: &mut Vec<DrawItem>,
) {
    // Item FT4: the walk's inputs at this owner, for [`owner_items`] (a later rebuild of
    // this owner's span alone, when it is the one marked).
    OWNER_CTX.with(|v| {
        v.borrow_mut().push((
            idx,
            OwnerCtx {
                origin,
                clip,
                inherited,
                scope,
            },
        ))
    });
    let el = &mgr.elements[idx];
    let rect = Rect {
        x: origin.0 + el.rect.x,
        y: origin.1 + el.rect.y,
        w: el.rect.w,
        h: el.rect.h,
    };
    let opacity = ctx
        .alpha_of
        .and_then(|f| f(el.desc.element_id))
        .unwrap_or(1.0);
    out.push(DrawItem::SurfaceBegin {
        element: el.desc.element_id,
        index: idx,
        rect: intersect(clip, rect),
        full: rect,
        opacity,
        // Filled after the frame's object sync ([`with_surfaces`]).
        surface: None,
        tile: false,
        base: None,
    });
    walk_clipped_body(mgr, idx, origin, clip, inherited, scope, bindings, ctx, out);
    out.push(DrawItem::SurfaceEnd);
}

/// `SetMaterialOpacity` on the innermost surface still open in `out` (the
/// `GetObjectA` fallback of `widgets.md` §3.1.1 item 3). No open surface — the
/// list's start is always one — writes nothing.
fn set_open_surface_opacity(out: &mut [DrawItem], o: f32) {
    let mut depth = 0u32;
    for it in out.iter_mut().rev() {
        match it {
            DrawItem::SurfaceEnd => depth += 1,
            DrawItem::SurfaceBegin { opacity, .. } => {
                if depth == 0 {
                    *opacity = o;
                    return;
                }
                depth -= 1;
            }
            _ => {}
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn walk_clipped_body(
    mgr: &UiManager,
    idx: usize,
    origin: (i32, i32),
    clip: Option<Rect>,
    inherited: Option<u32>,
    scope: Option<Scope>,
    bindings: &dyn Bindings,
    ctx: &DrawCtx,
    out: &mut Vec<DrawItem>,
) {
    let el = &mgr.elements[idx];
    if !el.visible {
        return;
    }
    let d = &el.desc;
    let id = d.element_id;
    // A bound `SetVisible(0)` inside a scope skips the element and its subtree, the
    // same way the element's own flag does (§6.5's hidden XP sub-field and the vassal
    // row's "(Offline)" child).
    if scope.is_some_and(|sc| bindings.hidden_in(sc, id)) {
        return;
    }
    // A bound per-scope state (a row's selection / Online variant) wins over
    // the element's own; else the §3.4 state law.
    let state = scope
        .and_then(|sc| bindings.state_in(sc, id))
        .unwrap_or_else(|| effective_state(el, inherited));
    let inherited = Some(state);
    // Scoped reads: the row/field scope first, the flat id second.
    let bound_text = |id: u32| {
        scope
            .and_then(|sc| bindings.text_in(sc, id))
            .or_else(|| bindings.text(id))
    };
    let bound_spans = |id: u32| {
        scope
            .and_then(|sc| bindings.text_indexed_in(sc, id))
            .or_else(|| bindings.text_indexed(id))
    };
    let bound_meter = |id: u32| {
        scope
            .and_then(|sc| bindings.meter_in(sc, id))
            .or_else(|| bindings.meter(id))
    };
    // The scope this element's CHILDREN read under: a declared host opens
    // one; a ListBox's rows get their own per index (below).
    let child_scope = if ctx.scopes.contains(&id) {
        Some(Scope {
            host: id,
            index: 0,
            outer: scope.map_or(0, |s| s.host),
        })
    } else {
        scope
    };
    // The element's CURRENT box (`widgets.md` §3.6: the authored box
    // re-anchored by its edge words — never the raw desc), parent-relative:
    // child x/y offset the parent origin.
    let rect = Rect {
        x: origin.0 + el.rect.x,
        y: origin.1 + el.rect.y,
        w: el.rect.w,
        h: el.rect.h,
    };
    // §4.8.2's HARD guarantee — `UIRegion::DrawChildren` (@0x29FCA0) offsets
    // each child's box by this element's origin, intersects it with THIS
    // element's clip box and passes that intersection down as the child's
    // clip; `GetClipBox` (@0x29F3C0) is the parent chain's running
    // intersection, seeded at a root by its own surface size. So a child can
    // never paint outside its ancestor chain however long its own box is.
    // That, not the authored length, is why retail's scrollbars stop at the
    // edge of the area they belong to (defect 49's extent half) — and it is
    // one law for every widget, not a scrollbar special case.
    let clip = Some(intersect(clip, rect));

    // [DERIVED — §3.2 / §3.5 give no media order across the base and current state;
    // item DD1 reads §3.1 / §3.2] media: base-state list, then the current state's — into
    // the element's OWN item list, placed before or after its children by
    // `UICore_Element_DrawAfterChildren` (§3.2 steps 3–5).
    let mut own: Vec<DrawItem> = Vec::new();
    // Item RC5: a runtime `SetImage` (`UiElement::runtime_image`) — the tinted art at the
    // element's own box, under its clip.
    if let Some((surface, color)) = el.runtime_image {
        own.push(DrawItem::Tinted {
            element: id,
            rect,
            surface,
            color,
            clip,
        });
    }
    // `widgets.md` §3.2 step 2 (item EC1): `m_bShouldEraseBackground` — `0x51` on the
    // instance or its template chain — clears the element's own clipped box to (0,0,0,0)
    // before its image AND its children, so it goes out ahead of both, whichever order
    // `DrawAfterChildren` gives them.
    if matches!(
        el.inq_property(SHOULD_ERASE_BACKGROUND),
        Some(PropValue::Bool(true))
    ) {
        out.push(DrawItem::Erase {
            element: id,
            rect,
            clip,
        });
    }
    // Items this element draws over its OWN subtree (§3.2 step 3's sense),
    // flushed at every `return` path below that walks children.
    let mut after_children: Vec<DrawItem> = Vec::new();
    // `m_ptTilingOffset` (`widgets.md` §3.2, `OnSetAttribute(0x54 / 0x55)` → `SetTilingOffset`;
    // item LK1, U107): the element's own region image tiles from it.
    let tile = {
        let int = |name: u32| match el.inq_property(name) {
            Some(PropValue::Integer(v)) | Some(PropValue::Enum(v)) => *v as i32,
            _ => 0,
        };
        (int(IMAGE_TILE_OFFSET_X), int(IMAGE_TILE_OFFSET_Y))
    };
    let emit_media = |media: &[MediaDesc], out: &mut Vec<DrawItem>| {
        for m in media {
            match m {
                MediaDesc::Image { surface, draw_mode } => out.push(DrawItem::Image {
                    element: id,
                    rect,
                    surface: *surface,
                    draw_mode: *draw_mode,
                    clip,
                    offset: tile,
                }),
                // MD_Alpha media feed the region's separate ALPHA image
                // (`SetAlphaImageByDID`, `widgets.md` §3.2/§3.5) and a §3.5
                // read order of 2 — a per-pixel alpha channel FOR the region,
                // never a blit of its own. That path is still unimplemented, so
                // the media contributes nothing here.
                //
                // It used to be drawn as an over-composite "so it is at least
                // visible", which was wrong in a way nothing had witnessed until
                // A2.1c: `ui/frontend.md` §5.1.1's six selection-screen buttons
                // each author one as their per-pixel HIT MASK, and ENTER's plate
                // is transparent inside its circle — so the mask painted a solid
                // black disc where retail shows the background through. Drawing
                // nothing is not the alpha-image path either, but it is the half
                // of it that is not actively wrong.
                MediaDesc::Alpha { .. } => {}
                _ => {}
            }
        }
    };
    // Item UT1 — `widgets.md` §3.2 / §3.4 / §3.5: a region holds ONE image. The media program
    // of the list last Reset puts it up (each Image op is a `SetImageByDID` that replaces the
    // one before), so the region shows the LAST Image of that one list — the entered state's
    // when it carries media, else the base desc's (`Initialize`'s Reset) — never base and state
    // stacked. Alpha media set the separate alpha image, which no pixel reads (§3.1.2).
    let last_image = |media: &[MediaDesc], out: &mut Vec<DrawItem>| {
        let mut one = Vec::new();
        emit_media(media, &mut one);
        if let Some(img) = one
            .into_iter()
            .rev()
            .find(|it| matches!(it, DrawItem::Image { .. }))
        {
            out.push(img);
        }
    };
    if let Some(m) = &el.media {
        // §3.5: a machine-driven element shows the region image its program set, not
        // the list whole.
        if let Some((surface, draw_mode)) = m.image {
            own.push(DrawItem::Image {
                element: id,
                rect,
                surface,
                draw_mode,
                clip,
                offset: tile,
            });
        }
    } else {
        // §3.4 step 3 (items EF2, MEDST1): an ENTERED state with no media leaves the
        // previous image in place — the last media-bearing state `set_state` entered.
        // State 0's list is the base desc's, so an unknown id folded to 0 over an empty
        // base keeps the previous image too.
        let shown = if state == el.cur_state && crate::media::state_media(el, state).is_empty() {
            el.media_state
        } else {
            state
        };
        match d
            .states
            .get(shown)
            .filter(|st| shown != 0 && !st.media.is_empty())
        {
            Some(st) => last_image(&st.media, &mut own),
            None => last_image(&d.base.media, &mut own),
        }
    }
    // Item LK1 — a content icon game code wrote with `SetImageByDID` (or a `ClearImage`) IS the
    // region's one image (`widgets.md` §3.2): the authored media image is not drawn under it.
    if el.icon.is_some() || el.icon_cleared {
        own.retain(|it| !matches!(it, DrawItem::Image { .. }));
    }
    // A region image code set (`ClearImage` + `SetImage`, `ui/frontend.md` §6.10.1, A·R364,
    // item CG7): the region's ONE image — the authored picture is released, not drawn under
    // it — composited under the `m_eBlitMode` the authored media's `SetImageByDID` left (the
    // last Image the media put up; none → the constructor's Blit_Normal, `widgets.md` §3.2).
    if let Some(ri) = el.region_image {
        let word = own.iter().rev().find_map(|it| match it {
            DrawItem::Image { draw_mode, .. } => Some(*draw_mode),
            _ => None,
        });
        own.retain(|it| !matches!(it, DrawItem::Image { .. }));
        own.push(DrawItem::Icon {
            element: id,
            rect,
            surface: ri.surface,
            layers: ri.layers,
            blit: word.map_or(IconBlit::Normal, IconBlit::from_draw_mode),
            clip,
        });
    }

    // ItemList cell rendering (`widgets.md` §4.2): an ItemList with a resolved
    // slot background draws as bordered slot CELLS — the empty-slot bg per cell
    // (chrome) with the bound item icon seated inside (content, on top) and its
    // stack quantity — not loose icons or text rows. Empty cells show the bg.
    if let Some(chrome) = ctx.cell_chrome.and_then(|f| f(id)) {
        out.append(&mut own);
        let bg = chrome.bg;
        // Every cell draws clipped to the list's own box (§4.8 item 2 — a scrolled
        // edge cell shows its visible part).
        let clip = Some(intersect(clip, rect));
        let emit_cell = |cell: Rect,
                         icon: Option<u32>,
                         layers: IconComposite,
                         badge: Option<u32>,
                         shortcut: Option<u32>,
                         ghosted: bool,
                         selected: bool,
                         open: bool,
                         (trade, sell, waiting, cooldown): (bool, bool, bool, u8),
                         drag_accept: u32,
                         capacity: Option<f32>,
                         structure: Option<f32>,
                         label: Option<String>,
                         out: &mut Vec<DrawItem>| {
            // The icon child's rect inside the cell root (the chrome inset).
            let cr = Rect {
                x: cell.x + chrome.inset.x,
                y: cell.y + chrome.inset.y,
                w: chrome.inset.w,
                h: chrome.inset.h,
            };
            // §3.2: the cell ROOT is a region and draws its OWN media before
            // any child — the spellbook row's band, the hotbar well's plate.
            if chrome.root_media != 0 {
                out.push(DrawItem::Image {
                    element: id,
                    rect: cell,
                    surface: chrome.root_media,
                    draw_mode: chrome.root_draw_mode,
                    clip,
                    offset: (0, 0),
                });
            }
            // A selection element earlier in the root's draw order than the icon child is
            // drawn here, under the icon, with its own authored mode (item UI1 — the
            // spellbook row's full-width highlight; drawn over, opaque, it hid the icon).
            if let (true, Some(mode)) = (selected && chrome.selected != 0, chrome.selected_under) {
                out.push(DrawItem::Image {
                    element: id,
                    rect: Rect {
                        x: cell.x + chrome.selected_rect.x,
                        y: cell.y + chrome.selected_rect.y,
                        w: chrome.selected_rect.w,
                        h: chrome.selected_rect.h,
                    },
                    surface: chrome.selected,
                    draw_mode: mode,
                    clip,
                    offset: (0, 0),
                });
            }
            // §4.2 cell states: EMPTY (0x1000001C) shows the slot background;
            // FILLED (0x1000001D) carries NO media — the item's composited
            // icon replaces it, and it is the composite's ITEM_TYPE underlay
            // (`IconLayers::type_underlay`) that seats the icon on retail's
            // recessed, type-coloured backing.
            // §6.22.11: a DragAccept drawn before the overlays host sits over the icon /
            // empty-slot art and under the digit (item HW1); else it is the last layer below.
            let frame = chrome.drag_accept.frame(drag_accept);
            let accept_under = chrome.drag_accept.under_overlays && frame != 0;
            match icon {
                None => {
                    out.push(DrawItem::Image {
                        element: id,
                        rect: cr,
                        surface: bg,
                        draw_mode: 1,
                        clip,
                        offset: (0, 0),
                    });
                    // §4.2 `m_elem_Icon_ShortcutNum`, EMPTY variant: a vacant
                    // hotbar slot shows its big digit (chrome, over the bg;
                    // 24-bit full-cell art — drawn as the §3.2 over-composite
                    // every code-set overlay uses).
                    if let Some(d) = shortcut
                        .and_then(|i| chrome.shortcut_empty.get(i as usize))
                        .filter(|&&d| d != 0)
                    {
                        out.push(DrawItem::Image {
                            element: id,
                            rect: cr,
                            surface: *d,
                            draw_mode: 3,
                            clip,
                            offset: (0, 0),
                        });
                    }
                    // §6.22.11: the EMPTY state's hide is on the overlays host, not on
                    // the DragAccept — an empty well shows the plus over its slot art.
                    if accept_under {
                        out.push(DrawItem::Overlay {
                            element: id,
                            rect: cr,
                            surface: frame,
                            clip,
                        });
                    }
                }
                Some(icon) => {
                    // §4.2 "Cell states" (item SP3): the weenie icon Blit_Normal,
                    // a spell cell's composite Blit_3Alpha.
                    out.push(DrawItem::Icon {
                        element: id,
                        rect: cr,
                        surface: icon,
                        blit: layers.cell_blit(),
                        layers,
                        clip,
                    });
                    if accept_under {
                        out.push(DrawItem::Overlay {
                            element: id,
                            rect: cr,
                            surface: frame,
                            clip,
                        });
                    }
                    // §4.2 `m_elem_Icon_ShortcutNum`: the item is bound to
                    // hotbar slot i → the digit overlay over the icon.
                    // §6.22.6.1: a ghosted object's digit reads the `_Ghosted` array.
                    let digits = if ghosted {
                        &chrome.shortcut_ghosted
                    } else {
                        &chrome.shortcut_overlays
                    };
                    if let Some(d) = shortcut
                        .and_then(|i| digits.get(i as usize))
                        .filter(|&&d| d != 0)
                    {
                        out.push(DrawItem::Overlay {
                            element: id,
                            rect: cr,
                            surface: *d,
                            clip,
                        });
                    }
                }
            }
            // §4.2's two 5x30 bottom-up Meters (A·R46 — board defect 50): the
            // per-pack CAPACITY bar and its STRUCTURE twin, on the same
            // pixels. They are read order 1 and 2 inside the overlays host, so
            // they draw UNDER the ghost (3), the selection frame (4), the
            // shortcut digit (5) and the sell/trade/cooldown overlays. `None`
            // is the show rule having hidden the bar — the arithmetic lives in
            // [`crate::binding::capacity_bar`] / [`structure_bar`], because it
            // reads the object and this crate holds no gameplay state.
            for (bar, p) in [(chrome.capacity, capacity), (chrome.structure, structure)] {
                let (Some(bar), Some(p)) = (bar, p) else {
                    continue;
                };
                let r = Rect {
                    x: cell.x + bar.rect.x,
                    y: cell.y + bar.rect.y,
                    w: bar.rect.w,
                    h: bar.rect.h,
                };
                // The Meter's own media is the empty track, drawn whole …
                out.push(DrawItem::Image {
                    element: id,
                    rect: r,
                    surface: bar.track,
                    draw_mode: 1,
                    clip,
                    offset: (0, 0),
                });
                // … and child 2 is the fill, clipped by §4.1's dir-4 law (the art is
                // NOT squashed) — [`meter_fill_clip`], the one clip law, cut of the fill
                // child's own box and held inside the meter's (§6.1.2, A·R377 [B432]).
                let fr = Rect {
                    x: cell.x + bar.fill_rect.x,
                    y: cell.y + bar.fill_rect.y,
                    w: bar.fill_rect.w,
                    h: bar.fill_rect.h,
                };
                let fill = intersect(Some(intersect(clip, r)), meter_fill_clip(fr, p, 4));
                if fill.h > 0 && fill.w > 0 {
                    out.push(DrawItem::Image {
                        element: id,
                        rect: fr,
                        surface: bar.fill,
                        draw_mode: 1,
                        clip: Some(fill),
                        offset: (0, 0),
                    });
                }
            }
            // §6.20.8 (item GS3): the waiting item's ghost `0x10000349` — read order 3 in
            // the overlays host, over the bars and under the selection frame.
            if let (true, Some(g)) = (waiting, chrome.ghost) {
                out.push(DrawItem::Overlay {
                    element: id,
                    rect: Rect {
                        x: cell.x + g.rect.x,
                        y: cell.y + g.rect.y,
                        w: g.rect.w,
                        h: g.rect.h,
                    },
                    surface: g.surface,
                    clip,
                });
            }
            // §4.2 `m_elem_Icon_Selected`: the selection frame, a cutout over
            // the icon (and over the empty background — retail toggles the
            // element itself, which sits above the icon inside the overlays
            // host). Shown only for THE selected object.
            if selected && chrome.selected != 0 && chrome.selected_under.is_none() {
                out.push(DrawItem::Overlay {
                    element: id,
                    rect: Rect {
                        x: cell.x + chrome.selected_rect.x,
                        y: cell.y + chrome.selected_rect.y,
                        w: chrome.selected_rect.w,
                        h: chrome.selected_rect.h,
                    },
                    surface: chrome.selected,
                    clip,
                });
            }
            // §4.2's `m_elem_Text`: the cell's own label line (the spellbook
            // row's spell name), at its authored rect and its own style.
            if let (Some(t), Some(l)) = (label, chrome.label) {
                out.push(DrawItem::Text {
                    element: id,
                    rect: Rect {
                        x: cell.x + l.rect.x,
                        y: cell.y + l.rect.y,
                        w: l.rect.w,
                        h: l.rect.h,
                    },
                    text: t,
                    style: l.style,
                    clip,
                    spans: Vec::new(),
                    scroll: 0,
                    scroll_x: 0,
                    // An ItemList cell's own text is never selectable.
                    selection: None,
                    caret: None,
                });
            }
            // `panels.md` §6.26.4 `m_elem_Icon_OpenContainer`: the marker on
            // the ONE cell of a container list whose pack the child grid is
            // showing — `openItemID` projected onto the cells, nothing else.
            // It draws at its own authored rect inside the cell root, not over
            // the whole icon.
            if let (true, Some(o)) = (open, chrome.open_container) {
                out.push(DrawItem::Overlay {
                    element: id,
                    rect: Rect {
                        x: cell.x + o.rect.x,
                        y: cell.y + o.rect.y,
                        w: o.rect.w,
                        h: o.rect.h,
                    },
                    surface: o.surface,
                    clip,
                });
            }
            // `panels.md` §6.7.4 item 4: `UIItem_Update` shows the trade mark child while the
            // object's `tradeState` is non-zero — at its own rect, drawn as the DAT gives.
            // The sell mark beside it is the same law on `sellState` and child `0x10000437`
            // (§6.7.4 item 4; the vendor's Selling basket, `panels.md` §6.6.6 item 5 — VW2).
            // `widgets.md` §4.2.1 (d) step 4 (item LK1): the one cooldown pie the cell's bucket
            // names — k = 1…9 → pie k, > 9 → pie 10 — at its own rect, over the icon.
            let pie = (cooldown > 0)
                .then(|| chrome.cooldown_pies[usize::from(cooldown.min(10)) - 1])
                .flatten();
            for (on, mark) in [
                (trade, chrome.trade_mark),
                (sell, chrome.sell_mark),
                (pie.is_some(), pie),
            ] {
                let (true, Some(o)) = (on, mark) else {
                    continue;
                };
                out.push(DrawItem::Overlay {
                    element: id,
                    rect: Rect {
                        x: cell.x + o.rect.x,
                        y: cell.y + o.rect.y,
                        w: o.rect.w,
                        h: o.rect.h,
                    },
                    surface: o.surface,
                    clip,
                });
            }
            // §4.2's badge paragraph: `m_elem_Icon_Quantity` is an ordinary
            // outlined Text (the halo font's black background cells merge into
            // the "box"; no overlay quad, no Colorize). The SHOW rule (A·R4)
            // is `m_quantity < 0 hides, else shows`, and the only writer of
            // that field is the vendor panel's selected merchant row — see
            // [`GridCell::badge`]. A pack cell never carries one.
            if let Some(qty) = badge {
                let (brect, bstyle) = match chrome.quantity {
                    Some(q) => (
                        Rect {
                            x: cell.x + q.rect.x,
                            y: cell.y + q.rect.y,
                            w: q.rect.w,
                            h: q.rect.h,
                        },
                        q.style,
                    ),
                    None => (cr, badge_style_fallback()),
                };
                out.push(DrawItem::Text {
                    element: id,
                    rect: brect,
                    text: qty.to_string(),
                    style: bstyle,
                    clip,
                    spans: Vec::new(),
                    scroll: 0,
                    scroll_x: 0,
                    // An ItemList cell's own text is never selectable.
                    selection: None,
                    caret: None,
                });
            }
            // §4.2 `m_elem_Icon_DragAccept` / `panels.md` §6.20.2: while a
            // drag hovers this cell, the state its list's handler answered
            // paints one of the three frames over the cell — accept, reject,
            // or "into this container". The frames are authored draw-mode 3
            // (§3.2), the same 4Alpha cutout composite as the selection
            // frame, and a state the cell root does not author paints
            // nothing.
            if frame != 0 && !accept_under {
                out.push(DrawItem::Overlay {
                    element: id,
                    rect: cr,
                    surface: frame,
                    clip,
                });
            }
        };
        // The cells as the list's UIItems last wrote them (item DD1), else the binding's.
        let held = el.item_cells.as_deref();
        let bound = bindings.grid(id);
        let cells = if bound.is_empty() {
            held.map(|h| h.cells.clone()).unwrap_or_default()
        } else {
            bound
        };
        let held_text = |i: usize| held.and_then(|h| h.texts.get(i).cloned().flatten());
        let held_accept = |i: usize| held.and_then(|h| h.accept.get(i).copied()).unwrap_or(0);
        if let (Some(h), true) = (held, is_single_cell(el, 0)) {
            // A written single slot: its one cell as written, at the cell's own geometry.
            let c = h.cells.first().copied().unwrap_or_default();
            emit_cell(
                single_cell_rect(el, rect, chrome),
                c.icon,
                c.layers,
                None,
                c.shortcut,
                c.shortcut_ghosted,
                c.highlight,
                c.open,
                (false, false, c.waiting, c.cooldown),
                held_accept(0),
                c.capacity,
                c.structure,
                held_text(0),
                out,
            );
        } else if is_single_cell(el, cells.len()) {
            // A single fixed slot (paperdoll, top-pack): ONE cell at the ItemSlot root's
            // own geometry (§4.2, item FW2); the covering item's icon (if any) sits in it.
            emit_cell(
                single_cell_rect(el, rect, chrome),
                bindings.icon(id),
                bindings.icon_layers(id),
                None,
                bindings.shortcut(id),
                bindings.shortcut_ghosted(id),
                bindings.selected(id),
                bindings.open_container(id),
                (false, false, false, 0),
                bindings.drag_accept(id, 0),
                bindings.cell_bars(id).0,
                bindings.cell_bars(id).1,
                bindings.cell_text(id, 0),
                out,
            );
        } else {
            // §4.2/§4.3: a fixed-size list pads to exactly N cells (empties
            // show the slot background); a growable one is its bound cells.
            // Cells are the ItemSlot root's size, placed by the ListBox law —
            // `max_columns` columns, row-major when `horizontal`, else
            // column-major. Overflow scrolls (§4.8): the cells are placed from
            // the scroll origin and clipped to the list box.
            for (i, cr) in item_cell_rects(el, rect, chrome, cells.len()) {
                let c = cells.get(i).copied().unwrap_or_default();
                emit_cell(
                    cr,
                    c.icon,
                    c.layers,
                    c.badge,
                    c.shortcut,
                    c.shortcut_ghosted,
                    c.highlight,
                    c.open,
                    (
                        c.trade,
                        c.sell,
                        // The flag is written through with the held cells (item GS3).
                        c.waiting || held.and_then(|h| h.cells.get(i)).is_some_and(|h| h.waiting),
                        c.cooldown,
                    ),
                    match bindings.drag_accept(id, i) {
                        0 => held_accept(i),
                        a => a,
                    },
                    c.capacity,
                    c.structure,
                    bindings.cell_text(id, i).or_else(|| held_text(i)),
                    out,
                );
            }
        }
        // The ItemList's own children (drag icon, etc.) are not drawn here.
        return;
    }

    // Viewport (§4.7): the hole, at its own walk position — inside its own object
    // span when it authors `0xCD` (see [`owns_object`]), which is what places it.
    if el.widget == Widget::Viewport {
        out.push(DrawItem::Viewport {
            element: id,
            rect,
            clip,
        });
        return;
    }

    // §6.9.2/§6.9.3 the radar. `gmRadarUI::DrawChildren` runs the ordinary
    // child pass FIRST, then `DrawObjects`, then the player's own marker on
    // top of every blip — which is exactly the `after_children` order here,
    // and is why the blips land over the face art (0x1000003F) instead of
    // sinking under it.
    if let Some(radar) = bindings.radar(id) {
        // The geometry is authored, not measured: `UI_Radar_Radius` is 50 and
        // `m_vecCenterPoint` is (60,60) inside the 120x120 face, so the disc
        // is NOT the element box (the floaty root is 120x140 — it carries the
        // coordinate readout below the face).
        let (cx, cy) = (rect.x + RADAR_CENTER.0, rect.y + RADAR_CENTER.1);
        for b in &radar.blips {
            // §6.9.2 placement steps 4 and 5, through the ONE body §6.9.2 step
            // 6's latch and §3.19.8's tooltip also call — so the pixel a blip
            // is PICKED at is the pixel it was drawn at, by construction.
            let (bx, by) = radar_blip_pixel((cx, cy), RADAR_RADIUS, b);
            if !radar_blip_drawn((cx, cy), RADAR_RADIUS, (bx, by)) {
                continue;
            }
            after_children.push(DrawItem::Blip {
                element: id,
                x: bx,
                y: by,
                color: b.color,
                shape: b.shape,
                selected: b.selected,
                clip,
            });
        }
        after_children.push(DrawItem::RadarCenter {
            element: id,
            x: cx,
            y: cy,
            clip,
        });
    }

    // Item EXT30: a host's canvas — its shapes, then its labels in the small outlined font, over
    // the element's art and children.
    if let Some(items) = mgr.canvases.get(&idx) {
        after_children.push(DrawItem::Canvas {
            element: id,
            rect,
            items: std::sync::Arc::clone(items),
            clip,
        });
        for it in items.iter() {
            if let crate::canvas::CanvasItem::Text { at, text, rgba } = it {
                let [r, g, b, a] = *rgba;
                after_children.push(DrawItem::Text {
                    element: id,
                    rect: Rect {
                        x: rect.x + at.0.round() as i32,
                        y: rect.y + at.1.round() as i32,
                        w: 320,
                        h: 16,
                    },
                    text: text.clone(),
                    style: TextStyle {
                        font: Some(BADGE_FONT),
                        color: u32::from_be_bytes([a, r, g, b]),
                        h_just: crate::text::H_LEFT,
                        v_just: crate::text::V_TOP,
                        margins: [0; 4],
                        outline: Some(OUTLINE_DEFAULT),
                        one_line: true,
                        truncate: false,
                    },
                    clip: Some(intersect(clip, rect)),
                    spans: Vec::new(),
                    scroll: 0,
                    scroll_x: 0,
                    selection: None,
                    caret: None,
                });
            }
        }
    }

    // A bound icon (item slots; a scoped row's stat/spell icon): drawn as
    // CONTENT, over this element's chrome. A scoped element asks the scoped
    // form first (the effects rows' 0x10000129 repeats per row).
    // The element's own written icon (item DD1 stage 2) stands where a scoped one would.
    let scoped_icon = scope.and_then(|sc| bindings.icon_in(sc, id)).or(el.icon);
    match scoped_icon {
        Some(bound) => own.push(DrawItem::Icon {
            element: id,
            rect,
            surface: bound.surface,
            layers: bound.layers,
            blit: bound.blit,
            clip,
        }),
        None => {
            if let Some(surface) = bindings.icon(id) {
                own.push(DrawItem::Icon {
                    element: id,
                    rect,
                    surface,
                    layers: bindings.icon_layers(id),
                    blit: IconBlit::Normal,
                    clip,
                });
            }
        }
    }

    // An icon grid (retail's backpack pack view): the element draws its bound
    // cells as icons laid out left→right, top→bottom, with a quantity number
    // in the corner — NOT text rows. Only the first page (the cells that fit
    // the rect) is drawn; overflow is clipped. [DERIVED — the NO-CHROME fallback: a list
    // whose ItemSlot layout (§4.2) did not resolve draws 36-px icon cells, a blue backing
    // and no scroll; retail builds every cell from its ItemSlot root]
    let cells = bindings.grid(id);
    if !cells.is_empty() {
        // The element's own media first, then the grid it draws over it
        // (§3.2's region-media-then-content order).
        out.append(&mut own);
        let cell = GRID_CELL;
        let cols = (rect.w / cell).max(1);
        let rows_fit = (rect.h / cell).max(1);
        let page = (cols * rows_fit) as usize;
        for (i, c) in cells.iter().take(page).enumerate() {
            let col = i as i32 % cols;
            let row = i as i32 / cols;
            let cx = rect.x + col * cell;
            let cy = rect.y + row * cell;
            // The fallback grid's highlight: a filled backing under the cell.
            if c.highlight {
                out.push(DrawItem::MeterFill {
                    element: id,
                    rect: Rect {
                        x: cx,
                        y: cy,
                        w: cell,
                        h: cell,
                    },
                    frac: 1.0,
                    color: Some(0x30_50_78),
                    clip,
                });
            }
            if let Some(icon) = c.icon {
                out.push(DrawItem::Icon {
                    element: id,
                    rect: Rect {
                        x: cx + 2,
                        y: cy + 2,
                        w: cell - 4,
                        h: cell - 4,
                    },
                    surface: icon,
                    layers: c.layers,
                    // §4.2 "Cell states" (item SP3).
                    blit: c.layers.cell_blit(),
                    clip,
                });
            }
            if let Some(qty) = c.badge {
                // §4.2's badge paragraph, over the icon's 32×32: an outlined
                // Text in the halo font (no chrome resolved here — the spec's
                // authored values apply). Shown only where the vendor panel
                // wrote `m_quantity` — see [`GridCell::badge`].
                out.push(DrawItem::Text {
                    element: id,
                    rect: Rect {
                        x: cx + 2,
                        y: cy + 2,
                        w: cell - 4,
                        h: cell - 4,
                    },
                    text: qty.to_string(),
                    style: badge_style_fallback(),
                    clip,
                    spans: Vec::new(),
                    scroll: 0,
                    scroll_x: 0,
                    // An ItemList cell's own text is never selectable.
                    selection: None,
                    caret: None,
                });
            }
        }
        // The grid replaces this element's row/text drawing.
        for c in children_draw_order(mgr, idx) {
            walk_clipped(
                mgr,
                c,
                (rect.x, rect.y),
                clip,
                inherited,
                child_scope,
                bindings,
                ctx,
                out,
            );
        }
        out.append(&mut after_children);
        return;
    }

    // Meter (`widgets.md` §4.1): draw the empty siblings full, then the fill
    // child (id 2) CLIPPED to the value fraction along the fill direction, then
    // the label on top. The fill/empty bar art is the DAT's own caps+track
    // composite — no placeholder colour rect.
    if el.widget == Widget::Meter {
        // The level: the binding first (the read-through vitals), else the element's own
        // `position` 0x69 (a handler's immediate write), else **0** — §4.1 "Before the first
        // write" (A·R374): 0x69 has no MasterProperty default, `GetAttribute_Float` stores
        // 0.0 on the miss and `DrawChildren` uses it, so an unwritten meter draws empty.
        let p = bound_meter(id)
            .map(|v| v.fraction())
            .or_else(|| match el.inq_property(METER_POSITION) {
                Some(PropValue::Float(bits)) => Some(f32::from_bits(*bits)),
                _ => None,
            })
            .unwrap_or(0.0);
        // `clip` already holds this meter's box (the §4.8.2 / §3.2.3 intersection above), so
        // every child of the meter draws inside it (`panels.md` §6.1.3, A·R377 [B650]).
        // **Frame meters** (§4.1, `UpdateFrame`): no fill child; the meter's OWN image is
        // `frame_array[trunc(p·(n−1))]` drawn with `frame_array_draw_mode`, and the image
        // is CLEARED when that entry is missing. (Item UD1: these drew an invented red bar.)
        if matches!(
            el.inq_property(METER_FRAME_METER),
            Some(PropValue::Bool(true))
        ) {
            own.retain(|it| !matches!(it, DrawItem::Image { .. }));
            out.append(&mut own);
            if let Some(PropValue::Array(frames)) = el.inq_property(METER_FRAME_ARRAY) {
                let n = frames.len();
                let k = if n == 0 {
                    None
                } else {
                    Some((p.clamp(0.0, 1.0) * (n - 1) as f32) as usize)
                };
                let did = k
                    .and_then(|k| frames.get(k))
                    .and_then(|f| match f.value.as_ref() {
                        Some(PropValue::DataFile(d)) => Some(*d),
                        _ => None,
                    });
                let draw_mode = match el.inq_property(METER_FRAME_ARRAY_DRAW_MODE) {
                    Some(PropValue::Enum(v)) | Some(PropValue::Integer(v)) => *v,
                    _ => 1,
                };
                if let Some(surface) = did.filter(|&d| d != 0) {
                    out.push(DrawItem::Image {
                        element: id,
                        rect,
                        surface,
                        draw_mode,
                        clip,
                        offset: (0, 0),
                    });
                }
            }
            for &c in &el.children {
                walk_clipped(
                    mgr,
                    c,
                    (rect.x, rect.y),
                    clip,
                    inherited,
                    child_scope,
                    bindings,
                    ctx,
                    out,
                );
            }
            out.append(&mut after_children);
            return;
        }
        out.append(&mut own);
        if let Some(fill) = el
            .children
            .iter()
            .copied()
            .find(|&c| mgr.elements[c].desc.element_id == METER_FILL_CHILD)
        {
            let dir = match el.inq_property(METER_CHILD_DIRECTION) {
                Some(PropValue::Enum(v)) | Some(PropValue::Integer(v)) => *v,
                _ => 1,
            };
            // The cut is taken of the FILL CHILD's own box, not the meter's (`panels.md`
            // §6.1.2, A·R377 [B432]: `w` = x1 − x0 + 1 of the child's box — the mana snake's
            // 146 px in a 140-px meter), then intersected with the meter's clip above.
            let f = &mgr.elements[fill].rect;
            let fill_box = Rect {
                x: rect.x + f.x,
                y: rect.y + f.y,
                w: f.w,
                h: f.h,
            };
            let fill_clip = meter_fill_clip(fill_box, p, dir);
            // Empty siblings first (everything but the fill child and labels).
            for &c in &el.children {
                let cw = mgr.elements[c].widget;
                if c != fill && cw != Widget::Text {
                    walk_clipped(
                        mgr,
                        c,
                        (rect.x, rect.y),
                        clip,
                        inherited,
                        child_scope,
                        bindings,
                        ctx,
                        out,
                    );
                }
            }
            // The fill child, clipped to the fraction (intersect any outer clip).
            walk_clipped(
                mgr,
                fill,
                (rect.x, rect.y),
                Some(intersect(clip, fill_clip)),
                inherited,
                child_scope,
                bindings,
                ctx,
                out,
            );
            // Labels (the numeric value) on top.
            for &c in &el.children {
                if mgr.elements[c].widget == Widget::Text {
                    walk_clipped(
                        mgr,
                        c,
                        (rect.x, rect.y),
                        clip,
                        inherited,
                        child_scope,
                        bindings,
                        ctx,
                        out,
                    );
                }
            }
            out.append(&mut after_children);
            return;
        }
        // No fill child and not a frame meter: §4.1 draws no fill (the fill IS child 2);
        // the meter's own media and its children only.
        for &c in &el.children {
            walk_clipped(
                mgr,
                c,
                (rect.x, rect.y),
                clip,
                inherited,
                child_scope,
                bindings,
                ctx,
                out,
            );
        }
        out.append(&mut after_children);
        return;
    }

    match el.widget {
        Widget::Text | Widget::Field => {
            // Content: the binding first; else the DAT-side entry (under the
            // effective state — a state may carry its own `entry`).
            let text = bound_text(id)
                .or_else(|| {
                    let tp = ctx.text_props?;
                    match prop_in(el, state, tp.entry) {
                        Some(PropValue::StringInfo(si)) => string_info_text(si, ctx),
                        Some(PropValue::String(s)) => {
                            Some(ac_types::cp1252::decode(s).into_owned())
                        }
                        _ => None,
                    }
                })
                // `DrawSelf` runs for a Text with no glyphs too, and its caret's after-the-loop
                // arm puts the bar at the justified start, the element font's `maxCharHeight`
                // tall (`widgets.md` §4.5.2 item 4). A field nobody has written yet has no
                // entry at all, so without this its caret waited for the first key (item UF2).
                .or_else(|| el.caret.map(|_| String::new()));
            let style = text_style_in(ctx, el, state);
            // The bound runs, else the element's own written ones (item DD1 stage 2).
            let spans = bound_spans(id)
                .or_else(|| el.spans.clone())
                .map(|s| resolve_spans(ctx, el, state, &style, s));
            if let Some(text) = spans
                .as_ref()
                .map(|s: &Vec<(String, u32)>| s.iter().map(|(t, _)| t.as_str()).collect())
                .or(text)
            {
                own.push(DrawItem::Text {
                    element: id,
                    rect,
                    text,
                    style,
                    clip,
                    spans: spans.unwrap_or_default(),
                    scroll: el.scroll_offset.1,
                    scroll_x: el.scroll_offset.0,
                    // `widgets.md` §4.5.2. The element carries the range; the
                    // rasteriser inverts the glyph cells it names.
                    selection: el.selection,
                    caret: el.caret,
                });
            }
        }
        // Every other widget kind consults both bound forms: rows (a
        // ListBox/ItemList renders them as lines) and text (a Button-like
        // slot renders its bound label).
        _ => {
            let rows = bindings.rows(id);
            if !rows.is_empty() {
                own.push(DrawItem::List {
                    element: id,
                    rect,
                    rows,
                    style: text_style_in(ctx, el, state),
                    clip,
                });
            } else {
                // §4.4: a Button IS a Text — its label is Text's rendering
                // (§4.5) from the same `UICore_Text_entry`, under the bound
                // form. Other widget kinds draw only a bound label.
                // The option checkbox (UIOption_Checkbox, a boolean Button
                // with its caption set at PostInit) is a Text the same way.
                let text = bound_text(id).or_else(|| {
                    if el.widget != Widget::Button && el.widget != Widget::Game(OPTION_CHECKBOX) {
                        return None;
                    }
                    let tp = ctx.text_props?;
                    match prop_in(el, state, tp.entry) {
                        Some(PropValue::StringInfo(si)) => string_info_text(si, ctx),
                        Some(PropValue::String(s)) => {
                            Some(ac_types::cp1252::decode(s).into_owned())
                        }
                        _ => None,
                    }
                });
                if let Some(text) = text {
                    own.push(DrawItem::Text {
                        element: id,
                        rect,
                        text,
                        style: text_style_in(ctx, el, state),
                        clip,
                        spans: Vec::new(),
                        scroll: 0,
                        scroll_x: 0,
                        // §4.4: a Button IS a Text, and none is selectable.
                        selection: None,
                        caret: None,
                    });
                }
            }
        }
    }

    // §3.2 step 3: `DrawAfterChildren` flips self-under-children to
    // self-over-children (the tab label over its cap art).
    let after = matches!(
        ctx.text_props
            .and_then(|tp| tp.draw_after_children)
            .and_then(|n| prop_in(el, state, n)),
        Some(PropValue::Bool(true))
    );
    if !after {
        out.append(&mut own);
    }
    // §4.3: a ListBox lays its items out from `(-scrollX, -scrollY)`, so its
    // children ride the bar. One definition, shared with the hit test
    // ([`crate::tree::UiManager::content_origin`]).
    let (ox, oy) = mgr.content_origin(idx);
    for (i, c) in children_draw_order(mgr, idx).into_iter().enumerate() {
        // §4.3: a ListBox's children are its rows — each reads under its
        // own (list, row) scope so the template's repeated ids resolve.
        // (A row past the visible span shows only its inside part; that used
        // to be a ListBox-only clip and is now the §4.8.2 law above, which
        // every element gets.)
        let cs = if el.widget == Widget::ListBox {
            // §4.3: a row's scope index is its position in the LIST's own
            // item order (`AddItemFromTemplateList`'s insertion order), NOT
            // its position in the draw order. The two differ the moment a
            // list clones from more than one entry template: `AddChild`
            // keeps the child vector in z/read-order (§3.3), and the four
            // §6.2 section-header templates have a different read order from
            // the stat-row template — so the headers sort to the end of the
            // vector and every stat row would read the row before it.
            let index = mgr
                .list_items(idx)
                .iter()
                .position(|&r| r == c)
                .unwrap_or(i);
            Some(Scope {
                host: id,
                index,
                outer: scope.map_or(0, |s| s.host),
            })
        } else {
            child_scope
        };
        walk_clipped(
            mgr,
            c,
            (rect.x + ox, rect.y + oy),
            clip,
            inherited,
            cs,
            bindings,
            ctx,
            out,
        );
    }
    if after {
        out.append(&mut own);
    }
    out.append(&mut after_children);
}

/// Intersect two clip rects (an absent outer clip is the whole plane).
/// `UIElement_Meter::DrawChildren`'s clip law (`widgets.md` §4.1) — the fill child's draw
/// box clipped to the position fraction `p` along `child_direction` 0x6F (`move_fill` FALSE,
/// every retail meter). `rect` is the FILL CHILD's box, so `w`/`h` are its own (`panels.md`
/// §6.1.2, A·R377 [B432]); the caller intersects the result with the meter's clip:
/// - 1: right edge ← `x0 + trunc(p·w) − 1` (a left-anchored strip `trunc(p·w)` wide);
/// - 2: bottom edge ← `y0 + trunc(p·h) − 1` (top-anchored);
/// - 3: left edge ← `x0 + trunc((1−p)·w)`, width `trunc(p·w)` (right-anchored);
/// - 4: the same as 3 vertically (bottom-anchored — the item capacity bars).
///
/// Any other value takes dir 1's arm (the default). `p` is held to 0..1 (every writer
/// hands a fraction). [DERIVED — §4.1 states `trunc(p·size)` / `trunc((1−p)·size)`, not
/// the arithmetic's width: the product is taken in f64 over the float32 `p` (x87's
/// extended precision assumed), so `p` = 0.3 on 100 px gives 30 and 69, where f32 would give 70]
pub fn meter_fill_clip(rect: Rect, p: f32, dir: u32) -> Rect {
    let p = f64::from(p.clamp(0.0, 1.0));
    let (w, h) = (rect.w.max(0), rect.h.max(0));
    let along = |size: i32| (p * f64::from(size)) as i32;
    let rest = |size: i32| ((1.0 - p) * f64::from(size)) as i32;
    match dir {
        2 => Rect {
            x: rect.x,
            y: rect.y,
            w,
            h: along(h),
        },
        3 => Rect {
            x: rect.x + rest(w),
            y: rect.y,
            w: along(w),
            h,
        },
        4 => Rect {
            x: rect.x,
            y: rect.y + rest(h),
            w,
            h: along(h),
        },
        _ => Rect {
            x: rect.x,
            y: rect.y,
            w: along(w),
            h,
        },
    }
}

fn intersect(outer: Option<Rect>, inner: Rect) -> Rect {
    match outer {
        None => inner,
        Some(o) => {
            let x0 = o.x.max(inner.x);
            let y0 = o.y.max(inner.y);
            let x1 = (o.x + o.w).min(inner.x + inner.w);
            let y1 = (o.y + o.h).min(inner.y + inner.h);
            Rect {
                x: x0,
                y: y0,
                w: (x1 - x0).max(0),
                h: (y1 - y0).max(0),
            }
        }
    }
}

/// CPU composition of a draw list into an RGBA8 frame (rows top-to-bottom).
/// Nearest-neighbour scale to the item rect, straight-alpha over-blend.
/// The caller resolves surface DIDs and font DIDs — I/O stays outside this
/// crate.
///
/// **ONE pass, in the draw list's own order** (`widgets.md` §3.2/§3.3). The
/// list is already retail's paint order: an element's own media, then its
/// children head→tail — descending `m_zlevel`, ascending desc read order
/// inside a band — with `DrawAfterChildren` flipping self over its own
/// subtree. So the composite must not re-order it.
///
/// This used to be **two** passes (every `Image` first, then every
/// `Icon`/`Text`/`MeterFill`), a 12.x placeholder written before §3.3's
/// sibling law existed: back then the walk handed back bucket order, and
/// deferring content was the only thing keeping a meter's fill and a
/// label's glyphs out from under sibling frame art stored after them. Both
/// of those now come out right by order alone — the Meter draws its
/// empty/fill/label children explicitly (§4.1) and a tab label rides
/// `DrawAfterChildren` (§3.2 step 3) — while the deferral itself was a
/// **HUD-wide** layering fault: it put content from ANY element over chrome
/// from EVERY element, whatever the tree said. Its visible face was defect
/// 47, where the tooltip's box (media) sank under the item icons while its
/// own text (content) stayed on top. A33, 2026-09-07.
pub fn compose(
    items: &[DrawItem],
    width: u32,
    height: u32,
    resolve: &mut ImageResolve<'_>,
    fonts: &mut dyn FnMut(u32) -> Option<std::sync::Arc<FontAtlas>>,
) -> Vec<u8> {
    compose_with(items, width, height, resolve, fonts, &mut |_, _| None)
}

/// [`compose`] with the Viewport holes filled: `viewport(element, rect)`
/// returns the live-rendered RGBA8 pixels for that rect (`rect.w * rect.h *
/// 4` bytes, rows top-down, straight alpha — transparent where the scene
/// drew nothing) or `None`. They composite OVER the frame; the rect is never
/// cleared — retail's `UIViewportObject::Render` clears DEPTH only, and
/// skips clear and draw alike without a doll (`widgets.md` §4.7's backdrop
/// law), so the host panel's own pixels stay behind and around the doll.
pub fn compose_with(
    items: &[DrawItem],
    width: u32,
    height: u32,
    resolve: &mut ImageResolve<'_>,
    fonts: &mut dyn FnMut(u32) -> Option<std::sync::Arc<FontAtlas>>,
    viewport: &mut dyn FnMut(u32, Rect) -> Option<Vec<u8>>,
) -> Vec<u8> {
    let mut frame = vec![0u8; (width * height * 4) as usize];
    // `widgets.md` §3.1.1: the surfaces still open, innermost last.
    let mut open: Vec<OpenSurface> = Vec::new();
    // Has anything landed on the frame itself yet (the inline-root test below)?
    let mut touched = false;
    for item in items {
        match item {
            DrawItem::SurfaceBegin {
                element,
                rect,
                full,
                opacity,
                surface,
                tile,
                base,
                ..
            } => {
                // **Item UT2 — `widgets.md` §3.1.6 (b):** a stretched owner's surface is
                // drawn at its own physical size and its quad lands on the box stretched and
                // filtered — the front buffer retail's only capture reads.
                if let Some(sz) = surface {
                    let mut s = OpenSurface::stretched(
                        *element, *full, *sz, *tile, *opacity, width, height,
                    );
                    if let (Some(px), Some(buf)) = (base, s.buf.as_mut()) {
                        copy_base(buf, (s.w as i32, s.h as i32), (0, 0), px, *sz);
                    }
                    open.push(s);
                    continue;
                }
                // The first root onto an untouched frame at opacity 1.0 composes IN
                // the frame: its quad over a transparent frame is its own texels
                // (the §3.1.1 item 4 blend with `T` = 255 onto α = 0 is a copy).
                let inline = open.is_empty() && !touched && *opacity >= 1.0;
                let mut s = OpenSurface::new(*element, *rect, *opacity, inline, width, height);
                // Item FX9: a surface a lock wrote starts from that raster (§3.7.3.2) — its
                // box-sized raster laid at the box's origin, cut to what this surface holds.
                if let Some(px) = base {
                    let size = (full.w.max(1), full.h.max(1));
                    match s.buf.as_mut() {
                        Some(buf) => copy_base(
                            buf,
                            (s.w as i32, s.h as i32),
                            (s.x0 - full.x, s.y0 - full.y),
                            px,
                            size,
                        ),
                        None => copy_base_onto(
                            &mut frame,
                            (width as i32, height as i32),
                            px,
                            *full,
                            size,
                        ),
                    }
                }
                open.push(s);
            }
            DrawItem::SurfaceEnd => {
                let Some(done) = open.pop() else { continue };
                let quads = done.finish();
                // §3.1.1 item 2: a child surface is skipped by its parent's
                // `DrawChildren` and its quad drawn AFTER the parent's, in walk
                // (pre-)order — so it waits for the parent to finish; a surface
                // with no open parent reaches the screen now.
                match open.last_mut() {
                    Some(parent) => parent.after.extend(quads),
                    None => {
                        for q in &quads {
                            q.blend_onto(&mut frame, width, height);
                        }
                        touched |= !quads.is_empty();
                    }
                }
            }
            // A Viewport inside its OWN object (`widgets.md` §4.7 / §3.1): the
            // object holds nothing but the hole, so the scene's pixels go in as
            // they are, and its one blend at `T` = 255 lays them straight-alpha
            // over whatever the screen holds by then — the doll drawn onto the
            // device after the parent's quad.
            DrawItem::Viewport {
                element,
                rect,
                clip,
            } if open
                .last()
                .is_some_and(|o| o.buf.is_some() && o.element == *element) =>
            {
                let o = open.last_mut().expect("checked");
                if let (Some(buf), Some(px)) = (o.buf.as_mut(), viewport(*element, *rect)) {
                    if px.len() == (rect.w.max(0) * rect.h.max(0) * 4) as usize {
                        let r = Rect {
                            x: rect.x - o.x0,
                            y: rect.y - o.y0,
                            ..*rect
                        };
                        let c = clip.map(|c| Rect {
                            x: c.x - o.x0,
                            y: c.y - o.y0,
                            ..c
                        });
                        blit_copy(buf, o.w, o.h, &r, &px, c);
                    }
                }
            }
            other => match open.last_mut() {
                Some(OpenSurface {
                    buf: Some(buf),
                    x0,
                    y0,
                    w,
                    h,
                    ..
                }) => draw_item(
                    buf,
                    *w,
                    *h,
                    &other.shifted(-*x0, -*y0),
                    resolve,
                    fonts,
                    viewport,
                ),
                _ => {
                    touched = true;
                    draw_item(&mut frame, width, height, other, resolve, fonts, viewport);
                }
            },
        }
    }
    // A list that never closed its surfaces still shows what it drew.
    while let Some(done) = open.pop() {
        let quads = done.finish();
        match open.last_mut() {
            Some(parent) => parent.after.extend(quads),
            None => {
                for q in &quads {
                    q.blend_onto(&mut frame, width, height);
                }
            }
        }
    }
    frame
}

/// **Item INVUI1** — the caller's image lookup by surface DID: a BORROW of the decoded image
/// it already holds (`widgets.md` §3.2: a region reads its image, it does not own a copy).
pub type ImageResolve<'r> = dyn FnMut(u32) -> Option<&'r DecodedImage> + 'r;

/// Item FX9 — a lock-written surface raster (RGBA) and its size, the object's.
pub type SurfaceRaster = (std::sync::Arc<Vec<u8>>, (i32, i32));

/// One surface owner's share of a draw list (`widgets.md` §3.1, ADR 0013): its own items
/// (every item between its `SurfaceBegin` and the matching `SurfaceEnd`, with every
/// NESTED owner's span taken out — `UIRegion::DrawChildren` skips an object-owning child,
/// §3.1.1 item 2), its whole box on the screen, and the opacity its quad blends at.
/// **Item INVUI1:** the items are BORROWED from the list the span was cut from — a span is a
/// view of the retained list, never a copy of it.
#[derive(Debug, Clone)]
pub struct OwnerSpan<'a> {
    pub element: u32,
    /// **Item FX9** — the raster a lock last wrote into the surface and its size (the
    /// object's): the surface's pixels before the owner's items paint
    /// ([`raster_owner_rect`]).
    pub base: Option<SurfaceRaster>,
    /// The tree index (`usize::MAX` for a caller-built surface).
    pub index: usize,
    /// The whole box, screen space.
    pub rect: Rect,
    pub opacity: f32,
    /// Its own items, screen space (borrowed from the list).
    pub items: Vec<&'a DrawItem>,
    /// A Viewport's own object (§4.7): the surface holds nothing but the hole, whose
    /// pixels go in verbatim.
    pub viewport: bool,
}

/// Split a draw list into its owners, in walk (pre-)order — the order their quads are
/// linked and composited (§3.1 step 1, §3.1.1 item 2: an owner's quad before its nested
/// owners'). Items outside every span (none in a tree walk) are dropped.
pub fn owner_spans(items: &[DrawItem]) -> Vec<OwnerSpan<'_>> {
    let mut done: Vec<OwnerSpan<'_>> = Vec::new();
    // Open spans, innermost last, each with the slot its finished span takes in `done`
    // (pre-order: reserved when it OPENS).
    let mut open: Vec<usize> = Vec::new();
    for it in items {
        match it {
            DrawItem::SurfaceBegin {
                element,
                index,
                full,
                opacity,
                surface,
                base,
                ..
            } => {
                done.push(OwnerSpan {
                    base: base
                        .clone()
                        .map(|p| (p, surface.unwrap_or((full.w.max(1), full.h.max(1))))),
                    element: *element,
                    index: *index,
                    rect: *full,
                    opacity: *opacity,
                    items: Vec::new(),
                    viewport: false,
                });
                open.push(done.len() - 1);
            }
            DrawItem::SurfaceEnd => {
                open.pop();
            }
            other => {
                if let Some(&slot) = open.last() {
                    let span = &mut done[slot];
                    if let DrawItem::Viewport { element, .. } = other {
                        if *element == span.element && span.items.is_empty() {
                            span.viewport = true;
                        }
                    }
                    span.items.push(other);
                }
            }
        }
    }
    done
}

/// **Item UT2** — each owner's object surface size, after the frame's object sync, where it
/// is not the owner's box (`widgets.md` §3.1.4 / §3.1.6 (b): a refused `Resize`, a mode-1 / 2
/// owner): what [`compose_with`] draws the surface at and stretches onto the box.
pub fn with_surfaces(items: &mut [DrawItem], mgr: &UiManager) {
    for it in items {
        if let DrawItem::SurfaceBegin {
            index,
            full,
            surface,
            tile,
            base,
            ..
        } = it
        {
            if *index == usize::MAX {
                continue;
            }
            *tile = mgr.object_tile(*index);
            *base = mgr.object_pixels(*index);
            *surface = mgr
                .object_size(*index)
                .filter(|&s| s != (full.w.max(1), full.h.max(1)));
        }
    }
}

/// **Item VP2** — the list with every span of a REFUSED owner taken out: an owner the
/// frame's object sync gave no surface (`widgets.md` §3.1.4 A·R357: its box over 0x800 px
/// on an axis at its show; `panels.md` §5.3.10) composites nothing — not its own image, not
/// the plain children painted into it. Its `SurfaceBegin` / `SurfaceEnd` and its own items
/// go; a NESTED owner's span inside it is its own surface and stays.
pub fn without_owners(
    items: &[DrawItem],
    refused: &std::collections::HashSet<usize>,
) -> Vec<DrawItem> {
    let mut out = Vec::with_capacity(items.len());
    // Per open span: is it a refused owner's?
    let mut open: Vec<bool> = Vec::new();
    for it in items {
        match it {
            DrawItem::SurfaceBegin { index, .. } => {
                let r = *index != usize::MAX && refused.contains(index);
                open.push(r);
                if !r {
                    out.push(it.clone());
                }
            }
            DrawItem::SurfaceEnd => {
                if !open.pop().unwrap_or(false) {
                    out.push(it.clone());
                }
            }
            other => {
                if !open.last().copied().unwrap_or(false) {
                    out.push(other.clone());
                }
            }
        }
    }
    out
}

// The caret boxes the last `raster_owner_rect` drew, by element id, in SCREEN pixels —
// what `UIElement_Text::DrawSelf` writes into `m_lastCursor` (§4.5.2 item 6; item DD1).
thread_local! {
    static DRAWN_CARETS: std::cell::RefCell<Vec<(u32, Rect)>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

/// The caret boxes the last [`raster_owner_rect`] drew, `(element id, screen rect)`.
pub fn take_drawn_carets() -> Vec<(u32, Rect)> {
    DRAWN_CARETS.with(|v| std::mem::take(&mut *v.borrow_mut()))
}

/// **Item FT4** — the walk's inputs at one surface owner (`widgets.md` §3.1.5 item 1: the
/// owner's origin in the screen, the clip its ancestors handed down, the inherited font, the
/// binding scope), recorded by [`build_draw_list`] so that owner's span can be rebuilt alone
/// by [`owner_items`] when it is the one marked — the rest of the list standing.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct OwnerCtx {
    pub origin: (i32, i32),
    pub clip: Option<Rect>,
    pub inherited: Option<u32>,
    pub scope: Option<Scope>,
}

thread_local! {
    static OWNER_CTX: std::cell::RefCell<Vec<(usize, OwnerCtx)>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

/// The owners the last walk(s) opened, with the inputs each was walked with — drained.
pub fn take_owner_ctx() -> Vec<(usize, OwnerCtx)> {
    OWNER_CTX.with(|v| std::mem::take(&mut *v.borrow_mut()))
}

/// **Item FT4 — one owner's span, rebuilt** (`DrawRegionWithObject` for that owner and its
/// subtree, nested owners included), with the inputs the whole walk gave it. The caller
/// splices it over the owner's old span ([`splice_owner`]). The owner's context is pushed
/// again (drain it with [`take_owner_ctx`] if it is kept).
pub fn owner_items(
    mgr: &UiManager,
    idx: usize,
    ctx: &OwnerCtx,
    bindings: &dyn Bindings,
    dctx: &DrawCtx,
) -> Vec<DrawItem> {
    let mut out = Vec::new();
    if mgr.elements.get(idx).is_some_and(|e| e.visible && !e.dead) {
        walk_surface(
            mgr,
            idx,
            ctx.origin,
            ctx.clip,
            ctx.inherited,
            ctx.scope,
            bindings,
            dctx,
            &mut out,
        );
    }
    out
}

/// The span of owner `idx` in `items`: its `SurfaceBegin` and the index one past its
/// matching `SurfaceEnd`.
pub fn owner_span_range(items: &[DrawItem], idx: usize) -> Option<(usize, usize)> {
    let start = items
        .iter()
        .position(|it| matches!(it, DrawItem::SurfaceBegin { index, .. } if *index == idx))?;
    let mut depth = 0usize;
    for (k, it) in items.iter().enumerate().skip(start) {
        match it {
            DrawItem::SurfaceBegin { .. } => depth += 1,
            DrawItem::SurfaceEnd => {
                depth -= 1;
                if depth == 0 {
                    return Some((start, k + 1));
                }
            }
            _ => {}
        }
    }
    None
}

/// **Item FT4** — replace owner `idx`'s span in `items` with `fresh` (its rebuilt span).
/// Answers whether the owner was found.
pub fn splice_owner(items: &mut Vec<DrawItem>, idx: usize, fresh: Vec<DrawItem>) -> bool {
    match owner_span_range(items, idx) {
        Some((a, b)) => {
            items.splice(a..b, fresh);
            true
        }
        None => false,
    }
}

/// `DrawHere(S, S, dirty, surface)` for ONE rect of one owner (`widgets.md` §3.2, §3.1.5):
/// every one of the owner's items drawn clipped to the rect — in the owner's surface
/// pixels — in list order, over `retained`, the pixels the surface already holds there
/// (`rect.w × rect.h` RGBA, top-down). **Item ERASE1 — §3.2.4 (1):** the rect is never
/// cleared as a whole; the only clear is a should-erase region's [`DrawItem::Erase`] (`0x51`,
/// or the spew box's code setter — §3.2.4 (1) item 2a, item SPEW1), which the
/// list carries ahead of that region's image and children. A `retained` of the wrong
/// length (no surface yet) reads as the creation clear, `0x00000000`. Returns the rect's
/// RGBA, ready to land in the owner's surface at `(rect.x, rect.y)`. A Viewport's own
/// object takes its hole's pixels verbatim.
pub fn raster_owner_rect(
    span: &OwnerSpan<'_>,
    rect: Rect,
    retained: Vec<u8>,
    resolve: &mut ImageResolve<'_>,
    fonts: &mut dyn FnMut(u32) -> Option<std::sync::Arc<FontAtlas>>,
    viewport: &mut dyn FnMut(u32, Rect) -> Option<Vec<u8>>,
) -> Vec<u8> {
    let (w, h) = (rect.w.max(0) as u32, rect.h.max(0) as u32);
    // Item INVUI1: the retained pixels are the rect's buffer, taken by value (no second copy).
    let mut buf = if retained.len() == (w * h * 4) as usize {
        retained
    } else {
        vec![0u8; (w * h * 4) as usize]
    };
    let (dx, dy) = (-(span.rect.x + rect.x), -(span.rect.y + rect.y));
    if span.viewport {
        let full = span.rect;
        if let Some(px) = viewport(span.element, full) {
            if px.len() == (full.w.max(0) * full.h.max(0) * 4) as usize {
                // The hole is the whole surface: copy the rect's part of it.
                for y in 0..h as i32 {
                    let sy = rect.y + y;
                    if sy < 0 || sy >= full.h {
                        continue;
                    }
                    for x in 0..w as i32 {
                        let sx = rect.x + x;
                        if sx < 0 || sx >= full.w {
                            continue;
                        }
                        let si = ((sy * full.w + sx) * 4) as usize;
                        let di = ((y * w as i32 + x) * 4) as usize;
                        buf[di..di + 4].copy_from_slice(&px[si..si + 4]);
                    }
                }
            }
        }
        return buf;
    }
    // Item FX9: a surface a lock wrote starts from that raster (`ui/frontend.md` §3.7.3.2);
    // the owner's items paint over it.
    if let Some((px, (sw, sh))) = &span.base {
        copy_base(
            &mut buf,
            (w as i32, h as i32),
            (rect.x, rect.y),
            px,
            (*sw, *sh),
        );
    }
    DRAWN_CARETS.with(|v| v.borrow_mut().clear());
    // §3.2.3 (A·R298): a region draws only when the rect meets its (ancestor-clipped) box —
    // one it misses is neither drawn nor resolved (item SB1). The pixels are the same: the
    // item could paint only inside that box.
    let dirty = Rect {
        x: span.rect.x + rect.x,
        y: span.rect.y + rect.y,
        w: rect.w,
        h: rect.h,
    };
    for it in &span.items {
        if it
            .paint_bound()
            .is_some_and(|b| crate::dirty::is_empty(&crate::dirty::intersect(&b, &dirty)))
        {
            continue;
        }
        draw_item(
            &mut buf,
            w,
            h,
            &it.shifted(dx, dy),
            resolve,
            fonts,
            viewport,
        );
    }
    DRAWN_CARETS.with(|v| {
        for (_, r) in v.borrow_mut().iter_mut() {
            r.x -= dx;
            r.y -= dy;
        }
    });
    buf
}

/// A surface [`compose_with`] has open (`widgets.md` §3.1.1): its own ARGB
/// buffer — the element's box, a new surface filled whole with `0x00000000`
/// (`MakeUIObject`, §3.2.4 (1) 5) — or, for the inline first root, the frame itself.
struct OpenSurface {
    /// The element that owns it — a Viewport's own object takes its hole verbatim.
    element: u32,
    /// `None` = the inline root: its items land on the frame directly.
    buf: Option<Vec<u8>>,
    x0: i32,
    y0: i32,
    w: u32,
    h: u32,
    /// `D3DRS_TEXTUREFACTOR`'s alpha, `trunc(o · 255)` (§3.1.1 item 4).
    factor: u32,
    /// The finished descendant surfaces, in walk order, whose quads draw after
    /// this one's (item 2).
    after: Vec<Quad>,
    /// **Item UT2** — a stretched surface: `buf` is the `w × h` physical surface drawn from
    /// `(x0, y0)` = the box's origin, and the quad covers `full` on the frame, sampled
    /// bilinearly (`SetMaterialFiltering(1)`, §3.1.6 (b)).
    stretch: Option<(Rect, u32, u32, bool)>,
}

/// A finished surface waiting for its one blend onto the screen.
struct Quad {
    buf: Vec<u8>,
    x0: i32,
    y0: i32,
    w: u32,
    h: u32,
    factor: u32,
}

/// **Item FX9** — a lock-written surface raster (`base`, RGBA at `size`) into `buf` (RGBA at
/// `dims`), whose top-left is surface pixel `at`: each pixel of `buf` takes the raster's pixel
/// under it; outside the raster it is left as it is.
fn copy_base(buf: &mut [u8], dims: (i32, i32), at: (i32, i32), base: &[u8], size: (i32, i32)) {
    for y in 0..dims.1 {
        let sy = at.1 + y;
        if sy < 0 || sy >= size.1 {
            continue;
        }
        for x in 0..dims.0 {
            let sx = at.0 + x;
            if sx < 0 || sx >= size.0 {
                continue;
            }
            let s = ((sy * size.0 + sx) * 4) as usize;
            let d = ((y * dims.0 + x) * 4) as usize;
            if s + 4 <= base.len() && d + 4 <= buf.len() {
                buf[d..d + 4].copy_from_slice(&base[s..s + 4]);
            }
        }
    }
}

/// Item FX9 — [`copy_base`] for a surface composed IN the frame (the inline first root): the
/// raster at the box's screen origin, cut to the frame.
fn copy_base_onto(frame: &mut [u8], dims: (i32, i32), base: &[u8], full: Rect, size: (i32, i32)) {
    for y in 0..size.1 {
        let fy = full.y + y;
        if fy < 0 || fy >= dims.1 {
            continue;
        }
        for x in 0..size.0 {
            let fx = full.x + x;
            if fx < 0 || fx >= dims.0 {
                continue;
            }
            let s = ((y * size.0 + x) * 4) as usize;
            let d = ((fy * dims.0 + fx) * 4) as usize;
            if s + 4 <= base.len() && d + 4 <= frame.len() {
                frame[d..d + 4].copy_from_slice(&base[s..s + 4]);
            }
        }
    }
}

impl OpenSurface {
    fn new(element: u32, rect: Rect, opacity: f32, inline: bool, fw: u32, fh: u32) -> Self {
        // Only the part of the box on the screen can be drawn or blended.
        let x0 = rect.x.clamp(0, fw as i32);
        let y0 = rect.y.clamp(0, fh as i32);
        let x1 = (rect.x + rect.w.max(0)).clamp(0, fw as i32);
        let y1 = (rect.y + rect.h.max(0)).clamp(0, fh as i32);
        let (w, h) = ((x1 - x0) as u32, (y1 - y0) as u32);
        OpenSurface {
            element,
            buf: (!inline).then(|| vec![0u8; (w * h * 4) as usize]),
            x0,
            y0,
            w,
            h,
            // `SetupState`'s packing truncates; `as u8` saturates an opacity the
            // sliders never produce outside [0, 1].
            factor: u32::from((opacity * 255.0) as u8),
            after: Vec::new(),
            stretch: None,
        }
    }

    /// A surface whose physical size `size` is not its box `full` (item UT2): the items
    /// draw into a `size` buffer at the box's origin (anything past the surface is cut, as
    /// a raster into a smaller texture is), and [`Self::finish`] resamples it onto the box.
    fn stretched(
        element: u32,
        full: Rect,
        size: (i32, i32),
        tile: bool,
        opacity: f32,
        fw: u32,
        fh: u32,
    ) -> Self {
        let (w, h) = (size.0.max(1) as u32, size.1.max(1) as u32);
        OpenSurface {
            element,
            buf: Some(vec![0u8; (w * h * 4) as usize]),
            x0: full.x,
            y0: full.y,
            w,
            h,
            factor: u32::from((opacity * 255.0) as u8),
            after: Vec::new(),
            stretch: Some((full, fw, fh, tile)),
        }
    }

    /// The quads this surface hands on: its own (unless it composed inline),
    /// then its descendants' — `RenderUI::RenderObjects`' head→tail order.
    fn finish(self) -> Vec<Quad> {
        let mut quads = Vec::with_capacity(self.after.len() + 1);
        if let (Some(buf), Some((full, fw, fh, tile))) = (self.buf.as_ref(), self.stretch) {
            if let Some(q) = stretch_quad(buf, self.w, self.h, full, fw, fh, tile, self.factor) {
                quads.push(q);
            }
            quads.extend(self.after);
            return quads;
        }
        if let Some(buf) = self.buf {
            quads.push(Quad {
                buf,
                x0: self.x0,
                y0: self.y0,
                w: self.w,
                h: self.h,
                factor: self.factor,
            });
        }
        quads.extend(self.after);
        quads
    }
}

/// **Item UT2** — the quad of a surface `sw × sh` drawn onto `full`, filtered: each frame
/// pixel of the box (cut to the frame) samples the surface bilinearly at its centre mapped
/// into surface texels — `UpdateTransform`'s filtering when the virtual size is not the
/// physical one (`widgets.md` §3.1, §3.1.6 (b)). Clamped at the surface's edge.
///
/// A TILED surface (`m_bTile`, §3.1.6 (a)) maps one texel to one pixel and WRAPS.
#[allow(clippy::too_many_arguments)]
fn stretch_quad(
    buf: &[u8],
    sw: u32,
    sh: u32,
    full: Rect,
    fw: u32,
    fh: u32,
    tile: bool,
    factor: u32,
) -> Option<Quad> {
    let x0 = full.x.clamp(0, fw as i32);
    let y0 = full.y.clamp(0, fh as i32);
    let x1 = (full.x + full.w.max(0)).clamp(0, fw as i32);
    let y1 = (full.y + full.h.max(0)).clamp(0, fh as i32);
    let (w, h) = ((x1 - x0) as u32, (y1 - y0) as u32);
    if w == 0 || h == 0 || full.w <= 0 || full.h <= 0 {
        return None;
    }
    let (sx, sy) = if tile {
        (1.0, 1.0)
    } else {
        (sw as f32 / full.w as f32, sh as f32 / full.h as f32)
    };
    let texel = |x: i32, y: i32| {
        let (x, y) = if tile {
            (
                x.rem_euclid(sw as i32) as u32,
                y.rem_euclid(sh as i32) as u32,
            )
        } else {
            (
                x.clamp(0, sw as i32 - 1) as u32,
                y.clamp(0, sh as i32 - 1) as u32,
            )
        };
        let i = ((y * sw + x) * 4) as usize;
        [buf[i], buf[i + 1], buf[i + 2], buf[i + 3]]
    };
    let mut out = vec![0u8; (w * h * 4) as usize];
    for row in 0..h {
        let v = ((y0 + row as i32 - full.y) as f32 + 0.5) * sy - 0.5;
        let (vy, fy) = (v.floor() as i32, v - v.floor());
        for col in 0..w {
            let u = ((x0 + col as i32 - full.x) as f32 + 0.5) * sx - 0.5;
            let (ux, fx) = (u.floor() as i32, u - u.floor());
            let (a, b, c, d) = (
                texel(ux, vy),
                texel(ux + 1, vy),
                texel(ux, vy + 1),
                texel(ux + 1, vy + 1),
            );
            let o = ((row * w + col) * 4) as usize;
            for k in 0..4 {
                let top = f32::from(a[k]) * (1.0 - fx) + f32::from(b[k]) * fx;
                let bot = f32::from(c[k]) * (1.0 - fx) + f32::from(d[k]) * fx;
                out[o + k] = (top * (1.0 - fy) + bot * fy).round().clamp(0.0, 255.0) as u8;
            }
        }
    }
    Some(Quad {
        buf: out,
        x0,
        y0,
        w,
        h,
        factor,
    })
}

impl Quad {
    /// `UISurfaceObject::Render`'s one blend (`widgets.md` §3.1.1 item 4): stage 0
    /// alpha `MODULATE(TEXTURE, TFACTOR)` → `α = S.a · T / 255`, SRCALPHA /
    /// INVSRCALPHA. The frame is the HUD layer the window then lays over the 3D
    /// scene straight-alpha, so this is that blend's straight-alpha OVER — a
    /// quad over what the frame already holds, the frame's alpha accumulating —
    /// which makes the scene see `S · α + W · (1 − α)`, the sentence's own.
    fn blend_onto(&self, frame: &mut [u8], fw: u32, fh: u32) {
        let t = self.factor as f32 / 255.0;
        for row in 0..self.h {
            let y = self.y0 + row as i32;
            if y < 0 || y >= fh as i32 {
                continue;
            }
            for col in 0..self.w {
                let x = self.x0 + col as i32;
                if x < 0 || x >= fw as i32 {
                    continue;
                }
                let si = ((row * self.w + col) * 4) as usize;
                let s = &self.buf[si..si + 4];
                let a = f32::from(s[3]) / 255.0 * t;
                if a <= 0.0 {
                    continue;
                }
                let di = ((y as u32 * fw + x as u32) * 4) as usize;
                let d = &mut frame[di..di + 4];
                let da = f32::from(d[3]) / 255.0;
                let out_a = a + da * (1.0 - a);
                for c in 0..3 {
                    let v = (f32::from(s[c]) * a + f32::from(d[c]) * da * (1.0 - a)) / out_a;
                    d[c] = v.round().clamp(0.0, 255.0) as u8;
                }
                d[3] = (out_a * 255.0).round().clamp(0.0, 255.0) as u8;
            }
        }
    }
}

/// One item's pixels onto `frame` (`width` × `height`), by its §3.2 / §3.2.1
/// law at full strength — `alphaMod` 1.0, which retail's regions never leave
/// (`widgets.md` §3.1.1 item 5: no layout authors `0x4D`).
fn draw_item(
    frame: &mut [u8],
    width: u32,
    height: u32,
    item: &DrawItem,
    resolve: &mut ImageResolve<'_>,
    fonts: &mut dyn FnMut(u32) -> Option<std::sync::Arc<FontAtlas>>,
    viewport: &mut dyn FnMut(u32, Rect) -> Option<Vec<u8>>,
) {
    match item {
        // Surfaces are opened and closed by `compose_with`, never drawn.
        DrawItem::SurfaceBegin { .. } | DrawItem::SurfaceEnd => {}
        // Item EXT30: a host's canvas, clipped to its box and its clip.
        DrawItem::Canvas {
            rect, items, clip, ..
        } => {
            let c = intersect(*clip, *rect);
            crate::canvas::raster(items, (rect.x, rect.y), |x, y, rgba| {
                if c.w > 0 && c.h > 0 && x >= c.x && y >= c.y && x < c.x + c.w && y < c.y + c.h {
                    fill_px(frame, width, height, x, y, rgba, None);
                }
            });
        }
        DrawItem::Image {
            rect,
            surface,
            draw_mode,
            clip,
            offset,
            ..
        } => {
            if let Some(&DecodedImage::Rgba {
                width: sw,
                height: sh,
                ref data,
            }) = resolve(*surface)
            {
                // `UIRegion::SetImageByDID` (§3.2, A·R10): the layout's
                // draw-mode word → the region's BlitMode; the pixel work
                // is §3.2.1's law for that mode.
                blit_tiled(
                    frame,
                    width,
                    height,
                    rect,
                    sw,
                    sh,
                    data,
                    *clip,
                    BlitLaw::from_draw_mode(*draw_mode),
                    1.0,
                    *offset,
                );
            }
        }
        DrawItem::Viewport {
            element,
            rect,
            clip,
        } => {
            // The live 3D hole's pixels meet the composite as the scene
            // draws them: straight-alpha over the panel (§4.7).
            if let Some(px) = viewport(*element, *rect) {
                if px.len() == (rect.w.max(0) * rect.h.max(0) * 4) as usize {
                    blit_over(
                        frame,
                        width,
                        height,
                        rect,
                        rect.w as u32,
                        rect.h as u32,
                        &px,
                        *clip,
                    );
                }
            }
        }
        // Bound icons (`widgets.md` §4.2): the slot's chrome is this
        // element's own media and was emitted just before, so the icon
        // lands on top of it by walk order alone.
        DrawItem::Icon {
            rect,
            surface,
            layers,
            blit: mode,
            clip,
            ..
        } => {
            // §4.2 `IconData::RenderIcons`: the icon is pre-composited
            // on two icon-sized surfaces, then the result meets the
            // region by the item's blit mode (§3.2's table: Blit_Normal
            // for `UIItem_SetIcon`'s weenie icon, 3Alpha for the
            // code-set spell/effect icons).
            if let Some((cw, ch, px)) = render_icon_composite(resolve, *surface, layers) {
                blit(
                    frame,
                    width,
                    height,
                    rect,
                    cw,
                    ch,
                    &px,
                    *clip,
                    match mode {
                        IconBlit::Normal => BlitLaw::Normal,
                        IconBlit::ThreeAlpha => BlitLaw::ThreeAlpha,
                        IconBlit::FourAlpha => BlitLaw::FourAlpha,
                    },
                    1.0,
                );
            }
        }
        DrawItem::Overlay {
            rect,
            surface,
            clip,
            ..
        } => {
            if let Some(&DecodedImage::Rgba {
                width: sw,
                height: sh,
                ref data,
            }) = resolve(*surface)
            {
                blit(
                    frame,
                    width,
                    height,
                    rect,
                    sw,
                    sh,
                    data,
                    *clip,
                    BlitLaw::FourAlpha,
                    1.0,
                );
            }
        }
        DrawItem::MeterFill {
            rect,
            frac,
            color,
            clip,
            ..
        } => {
            // A left-anchored bar — reached only by the fallback grid's highlight
            // backing (its colour is always given); the red default is unreached.
            let fill = Rect {
                x: rect.x,
                y: rect.y,
                w: (rect.w as f32 * frac.clamp(0.0, 1.0)) as i32,
                h: rect.h,
            };
            let rgba = match color {
                Some(c) => [(*c >> 16) as u8, (*c >> 8) as u8, *c as u8, 255],
                None => [200, 30, 30, 255],
            };
            fill_rect(frame, width, height, &fill, rgba, *clip);
        }
        // §3.2 step 2: `EraseBackground` — the box cut to its clip, written (0,0,0,0).
        DrawItem::Erase { rect, clip, .. } => {
            let r = match clip {
                None => *rect,
                Some(c) => intersect(Some(*c), *rect),
            };
            for y in r.y.max(0)..(r.y + r.h).min(height as i32) {
                for x in r.x.max(0)..(r.x + r.w).min(width as i32) {
                    let i = ((y as u32 * width + x as u32) * 4) as usize;
                    frame[i..i + 4].copy_from_slice(&[0, 0, 0, 0]);
                }
            }
        }
        DrawItem::Text {
            element,
            rect,
            text,
            style,
            clip,
            spans,
            scroll,
            scroll_x,
            selection,
            caret,
            ..
        } => {
            let Some(did) = style.font else { return };
            let Some(atlas) = fonts(did) else { return };
            // Item UM5 — `widgets.md` §4.5.6 item 6: a character the element font lacks is laid
            // out and drawn from the fallback 0x40000018 (`Glyph::SetFont`); asked for only by a
            // text that holds one.
            let fallback = crate::text::fallback_for(&atlas, text, &mut *fonts);
            let glyphs = crate::text::GlyphFonts::new(&atlas, fallback.as_deref());
            // §4.5 margins shrink the text box before justification. The glyph clip is
            // `widgets.md` §4.5.6 item 1's `U` — the element's box clipped by its ancestors —
            // and **the margins clip nothing** (item UITXT1).
            let [ml, mr, mt, mb] = style.margins;
            let boxed = Rect {
                x: rect.x + ml,
                y: rect.y + mt,
                w: rect.w - ml - mr,
                h: rect.h - mt - mb,
            };
            let bounds = intersect(*clip, *rect);
            // §4.5 `RecalculateTruncation`: a one-line run wider than its
            // box loses trailing characters until it fits with the
            // ellipsis appended.
            let truncated;
            let text = if style.truncate && style.one_line && glyphs.measure(text) > boxed.w {
                truncated = truncate_to_fit(glyphs, text, ELLIPSIS, boxed.w);
                &truncated
            } else {
                text
            };
            let one = [(text.clone(), style.color)];
            let runs: &[(String, u32)] = if spans.is_empty() { &one } else { spans };
            // §4.5.2 item 5: the bar is `m_curFontColor` — the colour the element's
            // last append left current, which is the last run's.
            let caret = caret.map(|c| (c, runs.last().map_or(style.color, |r| r.1)));
            let before = crate::text::CARETS_DRAWN.with(|v| v.borrow().len());
            crate::text::raster_spans_caret_in(
                frame,
                width,
                height,
                (boxed.x, boxed.y, boxed.w, boxed.h),
                (bounds.x, bounds.y, bounds.w, bounds.h),
                glyphs,
                runs,
                style.h_just,
                style.v_just,
                style.outline,
                !style.one_line,
                *scroll,
                *selection,
                caret,
                mt + mb,
                *scroll_x,
            );
            let drawn: Vec<(i32, i32, i32, i32)> =
                crate::text::CARETS_DRAWN.with(|v| v.borrow_mut().split_off(before));
            DRAWN_CARETS.with(|v| {
                v.borrow_mut().extend(
                    drawn
                        .into_iter()
                        .map(|(x, y, w, h)| (*element, Rect { x, y, w, h })),
                )
            });
        }
        DrawItem::Blip {
            x,
            y,
            color,
            shape,
            selected,
            clip,
            ..
        } => {
            let px = [(*color >> 16) as u8, (*color >> 8) as u8, *color as u8, 255];
            for (dx, dy) in blip_pixels(*shape) {
                fill_px(frame, width, height, x + dx, y + dy, px, *clip);
            }
            if *selected {
                // §6.9.2 `DrawSelected`, in the blip's OWN already-dimmed
                // colour: four 5-px bars at radius 3, corners left out.
                for d in -2..=2 {
                    fill_px(frame, width, height, x + d, y - 3, px, *clip);
                    fill_px(frame, width, height, x + d, y + 3, px, *clip);
                    fill_px(frame, width, height, x - 3, y + d, px, *clip);
                    fill_px(frame, width, height, x + 3, y + d, px, *clip);
                }
            }
        }
        DrawItem::Tinted {
            rect,
            surface,
            color,
            clip,
            ..
        } => {
            if let Some(&DecodedImage::Rgba {
                width: sw,
                height: sh,
                ref data,
            }) = resolve(*surface)
            {
                // `CopyImage` (§6.9.4): the image pass (Normal — the art copied
                // whole), then the colour pass's Fill arm over the copy: a uniform
                // source `(strength << 24) | colour` at modifier 0xFF, Colorize.
                let fill = [
                    (*color >> 16) as u8,
                    (*color >> 8) as u8,
                    *color as u8,
                    TINT_STRENGTH,
                ];
                let mut tinted = data.clone();
                for px in tinted.chunks_exact_mut(4) {
                    let out = colorize_px([px[0], px[1], px[2], px[3]], fill, 0xFF);
                    px.copy_from_slice(&out);
                }
                // The installed copy meets the element at `Blit_Normal`.
                blit(
                    frame,
                    width,
                    height,
                    rect,
                    sw,
                    sh,
                    &tinted,
                    *clip,
                    BlitLaw::Normal,
                    1.0,
                );
            }
        }
        DrawItem::RadarCenter { x, y, clip, .. } => {
            // §6.9.3: nine pixels, always `RadarBrightGreen` (0,255,0).
            let px = [0, 255, 0, 255];
            for (dx, dy) in CENTRE_MARKER {
                fill_px(frame, width, height, x + dx, y + dy, px, *clip);
            }
        }
        DrawItem::List {
            rect,
            rows,
            style,
            clip,
            ..
        } => {
            let Some(did) = style.font else { return };
            let Some(atlas) = fonts(did) else { return };
            // `widgets.md` §4.3 (A·R480, item UIRES1): there is no font row pitch and no pitch
            // adds the font's vertical border — `Font +0x44` is read by `DrawCharacter`'s halo
            // alone. A Text holding the rows as lines stacks them at `maxCharHeight`; rows clip
            // at the list rect.
            let pitch = atlas.font.max_char_height.max(1) as i32;
            for (i, row) in rows.iter().enumerate() {
                let y = rect.y + i as i32 * pitch;
                if y >= rect.y + rect.h {
                    break;
                }
                // §4.8.2: the row box, cut to the ancestor clip.
                let line = Rect {
                    x: rect.x,
                    y,
                    w: rect.w,
                    h: pitch.min(rect.y + rect.h - y),
                };
                let line = intersect(*clip, line);
                if line.w <= 0 || line.h <= 0 {
                    continue;
                }
                crate::text::raster_line(
                    frame,
                    width,
                    height,
                    (line.x, line.y, line.w, line.h),
                    &atlas,
                    row,
                    style.color,
                    crate::text::H_LEFT,
                    crate::text::V_TOP,
                    style.outline,
                );
            }
        }
    }
}

/// `IconData::RenderIcons` (`widgets.md` §4.2) — the icon composite, on two
/// cleared icon-sized UI surfaces, each blit by its §3.2.1 law at fAlpha 1:
///
/// 1. surface 1 (`m_pDragIcon`): the icon Blit_Normal (a verbatim copy,
///    alpha byte included), the wire's custom overlay Blit_4Alpha; then, when
///    an effects overlay resolved, `ReplaceColor` swaps every pure-white
///    (1,1,1,1) pixel for the effect texture's pixel at the same spot.
/// 2. surface 2 (`m_pIcon`): the ITEM_TYPE underlay Blit_Normal, the custom
///    underlay Blit_3Alpha, then surface 1 Blit_3Alpha on top (3Alpha keeps
///    the destination alpha, so the composite's alpha is the type underlay's).
///
/// This path is `NoScale` (§3.2.1): a layer of another size is clamped to the
/// overlap. [DERIVED — §4.2's RenderIcons always has the type underlay; a caller
/// without the mapper] with no type underlay resolved, surface 1 is copied verbatim
/// as the base instead, so the icon still shows. Returns `(w, h, rgba)`, or `None` when the icon itself does
/// not resolve.
fn render_icon_composite(
    resolve: &mut ImageResolve<'_>,
    icon: u32,
    layers: &IconComposite,
) -> Option<(u32, u32, Vec<u8>)> {
    match layers {
        IconComposite::Item(l) => render_item_icon(resolve, icon, l),
        IconComposite::Spell(l) => render_spell_icon(resolve, icon, l),
        IconComposite::SpellComponent => render_spell_component_icon(resolve, icon),
        IconComposite::ColorSwatch(rgb) => render_chargen_colour(resolve, icon, *rgb, false),
        IconComposite::ColorRing(rgb) => render_chargen_colour(resolve, icon, *rgb, true),
        // §6.10.1 (A·R364): `Blit_Normal` onto a surface the picture's own size — the dwords
        // unchanged.
        IconComposite::Picture => match resolve(icon)? {
            DecodedImage::Rgba {
                width,
                height,
                data,
            } => Some((*width, *height, data.clone())),
            _ => None,
        },
    }
}

/// The creator's two colour ops (`ui/frontend.md` §6.10.1, item CG2) over one picture:
/// `DoColorSpots`' `ReplaceColor(black → rgb)` (§3.2.2 — only an exact opaque-black pixel
/// changes) or `DoGradDisk`'s `Blit_Multiply` by `rgb` (every pixel's r, g, b × the colour / 255,
/// alpha kept). `rgb` is packed `0xRRGGBB`.
/// [DERIVED — the multiply's rounding (truncating integer divide) is not stated]
fn render_chargen_colour(
    resolve: &mut ImageResolve<'_>,
    icon: u32,
    rgb: u32,
    multiply: bool,
) -> Option<(u32, u32, Vec<u8>)> {
    let &DecodedImage::Rgba {
        width,
        height,
        ref data,
    } = resolve(icon)?
    else {
        return None;
    };
    let mut data = data.clone();
    let (r, g, b) = ((rgb >> 16) & 0xFF, (rgb >> 8) & 0xFF, rgb & 0xFF);
    for px in data.chunks_exact_mut(4) {
        if multiply {
            px[0] = ((u32::from(px[0]) * r) / 255) as u8;
            px[1] = ((u32::from(px[1]) * g) / 255) as u8;
            px[2] = ((u32::from(px[2]) * b) / 255) as u8;
        } else if px == [0, 0, 0, 0xFF] {
            px.copy_from_slice(&[r as u8, g as u8, b as u8, 0xFF]);
        }
    }
    Some((width, height, data))
}

/// `ClientMagicSystem::CompositeSpellComponentIcon` (`panels.md` §6.4.3.2): a new 32×32 UI
/// surface; the `_iconID` surface `Blit_Normal` at α 1.0 — a straight copy, alpha included;
/// then `ReplaceColor(white (1,1,1,1), black (0,0,0,1))`, the colour-to-colour overload —
/// every pixel exactly `0xFFFFFFFF` becomes `0xFF000000`. The missing-surface `Fill` arm is
/// unreachable with retail data (`s_NullColor` unread): no surface draws nothing.
fn render_spell_component_icon(
    resolve: &mut ImageResolve<'_>,
    icon: u32,
) -> Option<(u32, u32, Vec<u8>)> {
    const SIZE: u32 = 32;
    let &DecodedImage::Rgba {
        width,
        height,
        ref data,
    } = resolve(icon)?
    else {
        return None;
    };
    let mut s = vec![0u8; (SIZE * SIZE * 4) as usize];
    surface_blit(&mut s, SIZE, SIZE, data, width, height, BlitLaw::Normal);
    for px in s.chunks_exact_mut(4) {
        if px == [0xFF, 0xFF, 0xFF, 0xFF] {
            px.copy_from_slice(&[0x00, 0x00, 0x00, 0xFF]);
        }
    }
    Some((SIZE, SIZE, s))
}

/// `ReplaceColor((1,1,1,1), src)` (`widgets.md` §3.2.2): wherever the
/// destination is pure opaque white, take the source's pixel at the same
/// spot. Both §4.2's effects overlay and §4.13's spell ring are this one op,
/// and it is what turns retail's white icon outlines into their real colour.
fn replace_white(dst: &mut [u8], dw: u32, dh: u32, src: &[u8], sw: u32, sh: u32) {
    for y in 0..dh.min(sh) {
        for x in 0..dw.min(sw) {
            let di = ((y * dw + x) * 4) as usize;
            let si = ((y * sw + x) * 4) as usize;
            if dst[di..di + 4] == [255, 255, 255, 255] {
                let s: [u8; 4] = src[si..si + 4].try_into().expect("4");
                dst[di..di + 4].copy_from_slice(&s);
            }
        }
    }
}

/// `ClientMagicSystem::CompositeSpellIcon` (`widgets.md` §4.13) — the four
/// passes onto ONE cached 32×32 surface, in this order: the opaque
/// `UISpellBackgrounds` scarab plate (Blit_Normal, which also clears), the
/// spell's own icon (Blit_4Alpha, null-guarded — a missing icon leaves the
/// plate bare), the `UISpellOverlays` ring by `ReplaceColor((1,1,1,1), …)`,
/// and the self/fellowship target badge (Blit_4Alpha, or nothing).
///
/// The surface is the PLATE's size when one resolved (retail's is 32×32 and
/// the composite is allocated at that size); with no plate — a caller
/// without the mapper — the icon's own size stands in so the spell still
/// shows. `None` when neither resolves.
fn render_spell_icon(
    resolve: &mut ImageResolve<'_>,
    icon: u32,
    layers: &SpellIconLayers,
) -> Option<(u32, u32, Vec<u8>)> {
    let mut fetch = |did: Option<u32>| match resolve(did?)? {
        DecodedImage::Rgba {
            width,
            height,
            data,
        } => Some((*width, *height, data.as_slice())),
        _ => None,
    };
    let plate = fetch(layers.background);
    let art = fetch(Some(icon));
    let (cw, ch) = match (&plate, &art) {
        (Some((w, h, _)), _) => (*w, *h),
        (None, Some((w, h, _))) => (*w, *h),
        (None, None) => return None,
    };
    if cw == 0 || ch == 0 {
        return None;
    }
    let ring = fetch(layers.ring);
    let target = fetch(layers.target);
    let mut s = vec![0u8; (cw * ch * 4) as usize];
    if let Some((w, h, px)) = &plate {
        surface_blit(&mut s, cw, ch, px, *w, *h, BlitLaw::Normal);
    }
    if let Some((w, h, px)) = &art {
        surface_blit(&mut s, cw, ch, px, *w, *h, BlitLaw::FourAlpha);
    }
    if let Some((w, h, px)) = &ring {
        replace_white(&mut s, cw, ch, px, *w, *h);
    }
    if let Some((w, h, px)) = &target {
        surface_blit(&mut s, cw, ch, px, *w, *h, BlitLaw::FourAlpha);
    }
    Some((cw, ch, s))
}

fn render_item_icon(
    resolve: &mut ImageResolve<'_>,
    icon: u32,
    layers: &IconLayers,
) -> Option<(u32, u32, Vec<u8>)> {
    let Some(&DecodedImage::Rgba {
        width: cw,
        height: ch,
        data: ref icon_px,
    }) = resolve(icon)
    else {
        return None;
    };
    if cw == 0 || ch == 0 {
        return None;
    }
    let mut fetch = |did: Option<u32>| match resolve(did?)? {
        DecodedImage::Rgba {
            width,
            height,
            data,
        } => Some((*width, *height, data.as_slice())),
        _ => None,
    };
    let overlay = fetch(layers.overlay);
    let effect = fetch(layers.effect);
    let type_underlay = fetch(layers.type_underlay);
    let underlay = fetch(layers.underlay);

    // Surface 1.
    let mut s1 = vec![0u8; (cw * ch * 4) as usize];
    surface_blit(&mut s1, cw, ch, icon_px, cw, ch, BlitLaw::Normal);
    if let Some((w, h, px)) = &overlay {
        surface_blit(&mut s1, cw, ch, px, *w, *h, BlitLaw::FourAlpha);
    }
    if let Some((w, h, eff)) = &effect {
        replace_white(&mut s1, cw, ch, eff, *w, *h);
    }
    // Surface 2.
    let mut s2 = vec![0u8; (cw * ch * 4) as usize];
    match &type_underlay {
        Some((w, h, px)) => surface_blit(&mut s2, cw, ch, px, *w, *h, BlitLaw::Normal),
        None => surface_blit(&mut s2, cw, ch, &s1, cw, ch, BlitLaw::Normal),
    }
    if let Some((w, h, px)) = &underlay {
        surface_blit(&mut s2, cw, ch, px, *w, *h, BlitLaw::ThreeAlpha);
    }
    surface_blit(&mut s2, cw, ch, &s1, cw, ch, BlitLaw::ThreeAlpha);
    Some((cw, ch, s2))
}

/// The strength byte of `CopyImage`'s colour (`panels.md` §6.9.4): `GetColor32`'s
/// alpha, 255 for every radar colour.
pub const TINT_STRENGTH: u8 = 255;

/// `⁺x` (`widgets.md` §3.2.1 "Common quantities"): `x + (x != 0)` — 0 stays 0, 1..255
/// become 2..256.
fn plus(x: u8) -> i32 {
    i32::from(x) + i32::from(x != 0)
}

/// `⁻x`: the inverse, `x − (x != 0)`.
fn minus(x: i32) -> i32 {
    x - i32::from(x != 0)
}

/// **`Blit_Colorize`, one pixel** — `widgets.md` §3.2.1 row 3, built as its integer
/// forms (item CZ1). `d` = the destination pixel, `s` = the source, both [r, g, b, a];
/// `modifier` = the pass's `i8AlphaModifier`.
///
/// `a = (⁺s.a·m′)≫8` (m′ = modifier + 1); a == 0 → `d` unchanged. In ⁺-space the
/// source's chroma `c = max − min`, `sat = c·256/max` (0 when c == 0) and the hue on a
/// 0x6000 circle, 0x1000 per sextant: `base + (t≪12)/c` with (base, t) = (0, g−b) for
/// an r max (base 0x6000 when g < b), (0x2000, b−r) for g, (0x4000, r−g) for b. The
/// colour is rebuilt at the DESTINATION's value `v = max(⁺d.r, ⁺d.g, ⁺d.b)`: sat == 0
/// → (v, v, v); else `c′ = (v·sat)≫8`, `k = hue≫12`, `f = round((hue − ((k+1)/2·0x2000))
/// ·c′ / 0x1000)` rounded half away from zero (the ±0x800 adjust), `m = v − c′`, and
/// the sextant's (r, g, b); then `⁻` per channel and the pack's 0..255 saturation.
/// a == 256 → stored; else `d − ((d − colorized)·a)≫8` with the signed `≫8`'s
/// round-toward-zero bias. The destination alpha is always kept.
pub fn colorize_px(d: [u8; 4], s: [u8; 4], modifier: u8) -> [u8; 4] {
    let a = (plus(s[3]) * (i32::from(modifier) + 1)) >> 8;
    if a == 0 {
        return d;
    }
    let (sr, sg, sb) = (plus(s[0]), plus(s[1]), plus(s[2]));
    let max = sr.max(sg).max(sb);
    let min = sr.min(sg).min(sb);
    let c = max - min;
    let sat = if c == 0 { 0 } else { c * 256 / max };
    let hue = if c == 0 {
        0
    } else if max == sr {
        let base = if sg < sb { 0x6000 } else { 0 };
        base + ((sg - sb) << 12) / c
    } else if max == sg {
        0x2000 + ((sb - sr) << 12) / c
    } else {
        0x4000 + ((sr - sg) << 12) / c
    };
    let v = plus(d[0]).max(plus(d[1])).max(plus(d[2]));
    let (r, g, b) = if sat == 0 {
        (v, v, v)
    } else {
        let cp = (v * sat) >> 8;
        let k = hue >> 12;
        let x = (hue - ((k + 1) / 2) * 0x2000) * cp;
        let f = (x + if x >= 0 { 0x800 } else { -0x800 }) / 0x1000;
        let m = v - cp;
        match k {
            0 => (v, m + f, m),
            1 => (m - f, v, m),
            2 => (m, v, m + f),
            3 => (m, m - f, v),
            4 => (m + f, m, v),
            _ => (v, m, m - f),
        }
    };
    let col = [r, g, b].map(|ch| minus(ch).clamp(0, 255));
    let mut out = d;
    for (o, ch) in out.iter_mut().take(3).zip(col) {
        *o = if a == 256 {
            ch as u8
        } else {
            let x = (i32::from(*o) - ch) * a;
            let q = (x + ((x >> 31) & 0xFF)) >> 8;
            (i32::from(*o) - q).clamp(0, 255) as u8
        };
    }
    out
}

/// The three §3.2.1 image-pass laws a region draws with, at fAlpha 1.0
/// (mod 255, `m′` 256 → `a = s.a`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BlitLaw {
    /// 0 Normal: `d = s` verbatim, the alpha byte included.
    Normal,
    /// 1 3Alpha: a==0 skip; a==255 → rgb copy; else the `(a+1)≫8` lerp;
    /// destination alpha always kept.
    ThreeAlpha,
    /// 2 4Alpha: a==0 skip; a==255 or d.a==0 → whole-pixel copy; d.a==255 →
    /// the 3Alpha lerp; else Porter-Duff over with alpha accumulation.
    FourAlpha,
}

impl BlitLaw {
    /// `UIRegion::SetImageByDID(did, word)` (`widgets.md` §3.2, A·R10): the
    /// layout's draw-mode word is NOT a BlitMode — it is translated: 2 →
    /// Blit_3Alpha, 3 → Blit_4Alpha (source-alpha over), anything else
    /// (retail writes 1) → Blit_Normal (a verbatim dword copy, alpha byte
    /// included — how a uniform α=175 slab makes a panel translucent).
    pub fn from_draw_mode(word: u32) -> BlitLaw {
        match word {
            2 => BlitLaw::ThreeAlpha,
            3 => BlitLaw::FourAlpha,
            _ => BlitLaw::Normal,
        }
    }
}

/// A same-origin, unscaled surface-to-surface blit (`BlitAndColor` clamps the
/// extent to the destination window; nothing on this path scales).
fn surface_blit(dst: &mut [u8], dw: u32, dh: u32, src: &[u8], sw: u32, sh: u32, law: BlitLaw) {
    for y in 0..dh.min(sh) {
        for x in 0..dw.min(sw) {
            let di = ((y * dw + x) * 4) as usize;
            let si = ((y * sw + x) * 4) as usize;
            let s: [u8; 4] = src[si..si + 4].try_into().expect("4");
            let d = &mut dst[di..di + 4];
            match law {
                BlitLaw::Normal => d.copy_from_slice(&s),
                BlitLaw::ThreeAlpha => px_3alpha(d, s),
                BlitLaw::FourAlpha => px_4alpha(d, s),
            }
        }
    }
}

/// §3.2.1 3Alpha at a = s.a: per channel `d = d − ((d·(a+1))≫8 − (s·(a+1))≫8)`,
/// saturating; the destination alpha byte is never written.
fn px_3alpha(d: &mut [u8], s: [u8; 4]) {
    let a = u32::from(s[3]);
    if a == 0 {
        return;
    }
    if a == 255 {
        d[..3].copy_from_slice(&s[..3]);
        return;
    }
    let a1 = (a + 1) as i32;
    for c in 0..3 {
        let dc = i32::from(d[c]);
        let sc = i32::from(s[c]);
        d[c] = (dc - ((dc * a1) >> 8) + ((sc * a1) >> 8)).clamp(0, 255) as u8;
    }
}

/// §3.2.1 4Alpha at a = s.a. The general branch is the SSE body retail-era
/// hardware ran: float divide, round to nearest.
pub(crate) fn px_4alpha(d: &mut [u8], s: [u8; 4]) {
    px_4alpha_m(d, s, 256);
}

/// §3.2.1 4Alpha with the modifier `m′`: `a = (s.a·m′)≫8`; a==0 → skip; a==255 **or
/// d.a==0** → `d = s`, the WHOLE dword — its alpha byte is `s.a`, not `a`; d.a==255 →
/// the 3Alpha lerp at `a`; else Porter-Duff over at `a`. The colour pass calls it with
/// `s = (A≪24) | colour.bgr` and `m′ = ⁺mod` (item IK1); the image pass with `m′ = 256`.
pub(crate) fn px_4alpha_m(d: &mut [u8], s: [u8; 4], m1: u32) {
    let a = ((u32::from(s[3]) * m1) >> 8).min(255);
    if a == 0 {
        return;
    }
    let da = u32::from(d[3]);
    if a == 255 || da == 0 {
        d.copy_from_slice(&s);
        return;
    }
    if da == 255 {
        px_3alpha(d, [s[0], s[1], s[2], a as u8]);
        return;
    }
    let a1 = a + 1;
    let da1 = da + 1;
    let out_a1 = da1 + a1 - ((da1 * a1) >> 8);
    for c in 0..3 {
        let dc = f32::from(d[c]);
        let sc = f32::from(s[c]);
        let v = dc - ((dc - sc) * a1 as f32) / out_a1 as f32;
        d[c] = v.round().clamp(0.0, 255.0) as u8;
    }
    d[3] = (out_a1 - 1).min(255) as u8;
}

/// `UI_Radar_Radius` — the authored blip radius of every radar layout, 50 px
/// (`panels.md` §6.9.2 step 3 / §6.9.3's tree). The disc it bounds is the
/// 120x120 face art, so the centre below is its middle.
pub const RADAR_RADIUS: i32 = 50;
/// `m_vecCenterPoint` — (60,60) inside the element box (`panels.md` §6.9.3).
pub const RADAR_CENTER: (i32, i32) = (60, 60);

/// §6.9.7's pick radius, **squared**: `CMP EAX,0x24 / JA` — a blip is a
/// candidate iff the integer `d² = dx² + dy²` is **≤ 36**, i.e. within 6 px of
/// the cursor. (`framework.md` §3.19.8 states the same test as "under `0x25`",
/// which is the same set over integers.)
pub const RADAR_PICK_D2: i32 = 36;

/// §6.9.2 placement step 4 for one blip: the pixel it draws at, given the
/// radar's centre in the SAME space the answer is wanted in.
///
/// `dx`/`dy` arrive as `v / range` (a radius fraction), so the step-3 scale
/// `m_nRadarRadius / m_fRadarRange` is folded into the multiply by `radius`.
/// **The y axis is negated** — screen-down against world-north.
///
/// §6.9.9 step 3: `bx = _ftol2(v.x·R/range + centre.x)`, `by = _ftol2(centre.y −
/// v.y·R/range)` with `centre` the element-local (60, 60) — the TRUNCATION runs on
/// the sum, in the element's own space; `centre`'s offset from [`RADAR_CENTER`]
/// (where the element sits) is added after, as a whole-pixel move.
///
/// This is the one body: the draw list below, §6.9.2 step 6's latch and
/// §3.19.8's tooltip all call it, so a blip's pick pixel cannot disagree with
/// the pixel it was drawn at.
pub fn radar_blip_pixel(centre: (i32, i32), radius: i32, b: &crate::binding::Blip) -> (i32, i32) {
    let (ox, oy) = (centre.0 - RADAR_CENTER.0, centre.1 - RADAR_CENTER.1);
    (
        ox + (b.dx * radius as f32 + RADAR_CENTER.0 as f32) as i32,
        oy + (RADAR_CENTER.1 as f32 - b.dy * radius as f32) as i32,
    )
}

/// §6.9.2 placement step 5's **square** clip: both axes within ±`radius` of
/// the centre. A blip outside it is not drawn, so it cannot be picked either.
pub fn radar_blip_drawn(centre: (i32, i32), radius: i32, px: (i32, i32)) -> bool {
    (px.0 - centre.0).abs() <= radius && (px.1 - centre.1).abs() <= radius
}

/// **`gmRadarUI::DrawObjects`' `m_iidObjectUnderMouse` latch** (`panels.md`
/// §6.9.7, §6.9.2 step 6) — *"the hit test is done BY THE DRAW, not by the
/// click"*, and this is it.
///
/// Per drawn entry: integer `d² = (mx − bx)² + (my − by)²`, accepted iff
/// `d² ≤ 36` ([`RADAR_PICK_D2`]) **and** strictly `<` the best so far, whose
/// slot is seeded `0xFFFFFFFF`. So the answer is **nearest wins, and on an
/// exact tie the EARLIER entry keeps it** — insertion order, the order
/// `AddObject` appends in. It is *not* nearest-topmost and *not* last-drawn.
///
/// `0` is "nothing under the pointer" — the latch is zeroed at the top of every
/// pass, and a zero latch is what makes §6.9.7's click do nothing at all.
///
/// The cursor is the LIVE one, read from the input manager and rebased to the
/// element, never taken from a message.
pub fn radar_object_under_mouse(
    blips: &[crate::binding::Blip],
    centre: (i32, i32),
    radius: i32,
    cursor: (i32, i32),
) -> u32 {
    let mut best = u32::MAX;
    let mut winner = 0;
    for b in blips {
        let px = radar_blip_pixel(centre, radius, b);
        if !radar_blip_drawn(centre, radius, px) {
            continue;
        }
        let (dx, dy) = (cursor.0 - px.0, cursor.1 - px.1);
        let d2 = dx * dx + dy * dy;
        if d2 > RADAR_PICK_D2 {
            continue;
        }
        // The strict improvement is the tie-break: an equal distance leaves the
        // earlier entry in place.
        if (d2 as u32) < best {
            best = d2 as u32;
            winner = b.gid;
        }
    }
    winner
}

/// §6.9.3's centre marker: `DrawPoint` + `DrawEdges` + four more at (+-2,0)
/// and (0,+-2) — a plus with arms of length 2.
const CENTRE_MARKER: [(i32, i32); 9] = [
    (0, 0),
    (0, -1),
    (0, 1),
    (-1, 0),
    (1, 0),
    (-2, 0),
    (2, 0),
    (0, -2),
    (0, 2),
];

/// `DrawEdges` — (0,-1) (0,+1) (-1,0) (+1,0).
const EDGES: [(i32, i32); 4] = [(0, -1), (0, 1), (-1, 0), (1, 0)];
/// `DrawCorners` — the four diagonals.
const CORNERS: [(i32, i32); 4] = [(1, 1), (-1, -1), (-1, 1), (1, -1)];

/// §6.9.2's primitive table, as the exact pixel set each shape fills relative
/// to the blip centre. `DrawPoint` and `DrawXBox` are absent on purpose:
/// `Circle` and `ThreatAllegiance` are returned by no path, so retail can
/// never reach them.
fn blip_pixels(shape: crate::binding::BlipShape) -> Vec<(i32, i32)> {
    use crate::binding::BlipShape as S;
    match shape {
        // `DrawCross` — Point + Edges, a 5-px plus.
        S::Default => std::iter::once((0, 0)).chain(EDGES).collect(),
        // `DrawX` — Point + Corners, a 5-px saltire.
        S::Threat => std::iter::once((0, 0)).chain(CORNERS).collect(),
        // `DrawHollow` — Edges + Corners, an 8-px ring, centre EMPTY.
        S::AllegianceMember => EDGES.into_iter().chain(CORNERS).collect(),
        // `DrawTriangle` — (0,0) (-1,+1) (0,+1) (+1,+1).
        S::FellowshipLeader => vec![(0, 0), (-1, 1), (0, 1), (1, 1)],
        // `DrawInvertedTriangle` — (0,0) (-1,-1) (0,-1) (+1,-1).
        S::Fellowship => vec![(0, 0), (-1, -1), (0, -1), (1, -1)],
    }
}

/// One `FillArea(c, x, y, x, y)` — a single opaque pixel, bounds-checked.
/// Is this destination pixel inside the item's §4.8.2 clip? An absent clip
/// is the whole plane.
fn clipped_in(clip: Option<Rect>, x: i32, y: i32) -> bool {
    match clip {
        None => true,
        Some(c) => x >= c.x && y >= c.y && x < c.x + c.w && y < c.y + c.h,
    }
}

fn fill_px(frame: &mut [u8], fw: u32, fh: u32, x: i32, y: i32, rgba: [u8; 4], clip: Option<Rect>) {
    if x < 0 || y < 0 || x >= fw as i32 || y >= fh as i32 || !clipped_in(clip, x, y) {
        return;
    }
    over(frame, fw, x as u32, y as u32, rgba);
}

fn fill_rect(frame: &mut [u8], fw: u32, fh: u32, r: &Rect, rgba: [u8; 4], clip: Option<Rect>) {
    let r = match clip {
        None => *r,
        Some(c) => intersect(Some(c), *r),
    };
    for y in r.y.max(0)..(r.y + r.h).min(fh as i32) {
        for x in r.x.max(0)..(r.x + r.w).min(fw as i32) {
            over(frame, fw, x as u32, y as u32, rgba);
        }
    }
}

/// A region-media blit into the frame by one §3.2.1 law.
///
/// **`Graphic::Draw` never scales** (`widgets.md` §3.2): it "blits once if the
/// image covers the box and no tiling offset is set, else **tiles** the image
/// across the box with modulo offsets". So the src→dst mapping here is
/// `src[(dy mod sh)][(dx mod sw)]` — one stamp when the surface is at least as
/// big as the box (the overhang is simply not reached), a repeat when it is
/// smaller. That is the whole of defect 49's art half: retail's braided
/// scrollbar track is a **16×32 tile** (`0x06004C5F`) repeated down a 48-px
/// bar, and the stretched-to-fit reading this used to implement is what made
/// every one of our bars wrong. It is not scrollbar-specific — the same law
/// gives the vitals track, the panel stone and the chat backdrop their retail
/// look at any re-anchored size (§3.6 re-anchors boxes; nothing rescales art).
///
/// `clip`, when present, restricts which destination pixels are written
/// WITHOUT changing the src→dst mapping — so a clipped meter fill shows the
/// left/bottom slice of the full-size bar art, unsquished (`widgets.md` §4.1).
///
/// The tiling offset is [`blit_tiled`]'s; this is the (0, 0) case.
#[allow(clippy::too_many_arguments)]
fn blit(
    frame: &mut [u8],
    fw: u32,
    fh: u32,
    r: &Rect,
    sw: u32,
    sh: u32,
    src: &[u8],
    clip: Option<Rect>,
    law: BlitLaw,
    alpha: f32,
) {
    blit_tiled(frame, fw, fh, r, sw, sh, src, clip, law, alpha, (0, 0));
}

/// [`blit`] with `m_ptTilingOffset` (`widgets.md` §3.2, A·R374; item LK1, U107): the box is
/// covered by native-size copies anchored at the box origin MINUS the offset — destination
/// column `x` shows image column `(x − box.x0 + offX) mod imgW` (a negative remainder + the
/// size), rows likewise. With the offset (0, 0) this is the one-blit / tile law above.
#[allow(clippy::too_many_arguments)]
fn blit_tiled(
    frame: &mut [u8],
    fw: u32,
    fh: u32,
    r: &Rect,
    sw: u32,
    sh: u32,
    src: &[u8],
    clip: Option<Rect>,
    law: BlitLaw,
    alpha: f32,
    offset: (i32, i32),
) {
    if r.w <= 0 || r.h <= 0 || sw == 0 || sh == 0 {
        return;
    }
    // `widgets.md` §3.2: `Blit(dst, src, mode, fAlpha)` — the region's alpha
    // multiplier scales the source alpha; a Normal (verbatim) copy under a
    // multiplier below 1 can only be shown blended, so it takes the 4Alpha law.
    let faded = alpha < 1.0;
    let law = if faded && law == BlitLaw::Normal {
        BlitLaw::FourAlpha
    } else {
        law
    };
    for dy in 0..r.h {
        let y = r.y + dy;
        if y < 0 || y >= fh as i32 {
            continue;
        }
        if let Some(c) = clip {
            if y < c.y || y >= c.y + c.h {
                continue;
            }
        }
        let sy = (dy + offset.1).rem_euclid(sh as i32) as u32;
        for dx in 0..r.w {
            let x = r.x + dx;
            if x < 0 || x >= fw as i32 {
                continue;
            }
            if let Some(c) = clip {
                if x < c.x || x >= c.x + c.w {
                    continue;
                }
            }
            let sx = (dx + offset.0).rem_euclid(sw as i32) as u32;
            let si = ((sy * sw + sx) * 4) as usize;
            let mut s: [u8; 4] = src[si..si + 4].try_into().expect("4");
            if faded {
                s[3] = (f32::from(s[3]) * alpha) as u8;
            }
            let di = ((y as u32 * fw + x as u32) * 4) as usize;
            let d = &mut frame[di..di + 4];
            match law {
                BlitLaw::Normal => d.copy_from_slice(&s),
                BlitLaw::ThreeAlpha => px_3alpha(d, s),
                BlitLaw::FourAlpha => px_4alpha(d, s),
            }
        }
    }
}

/// The live-3D hole's pixels (a Viewport, §4.7) meet the frame by straight-alpha OVER at
/// 1:1. [DERIVED — §4.7: retail renders the doll with the device straight over the
/// composited panel (a depth-only clear); this client renders it offscreen and composites
/// by OVER, which agrees wherever a doll pixel is opaque or empty]
#[allow(clippy::too_many_arguments)]
fn blit_over(
    frame: &mut [u8],
    fw: u32,
    fh: u32,
    r: &Rect,
    sw: u32,
    sh: u32,
    src: &[u8],
    clip: Option<Rect>,
) {
    if r.w <= 0 || r.h <= 0 || sw == 0 || sh == 0 {
        return;
    }
    for dy in 0..r.h.min(sh as i32) {
        let y = r.y + dy;
        if y < 0 || y >= fh as i32 {
            continue;
        }
        for dx in 0..r.w.min(sw as i32) {
            let x = r.x + dx;
            if x < 0 || x >= fw as i32 || !clipped_in(clip, x, y) {
                continue;
            }
            let si = ((dy as u32 * sw + dx as u32) * 4) as usize;
            let px: [u8; 4] = src[si..si + 4].try_into().expect("4");
            over(frame, fw, x as u32, y as u32, px);
        }
    }
}

/// A Viewport's pixels into its own (transparent, element-sized) object verbatim —
/// the object is the hole and holds nothing else, so there is nothing to blend with.
fn blit_copy(frame: &mut [u8], fw: u32, fh: u32, r: &Rect, src: &[u8], clip: Option<Rect>) {
    for dy in 0..r.h.max(0) {
        let y = r.y + dy;
        if y < 0 || y >= fh as i32 {
            continue;
        }
        for dx in 0..r.w.max(0) {
            let x = r.x + dx;
            if x < 0 || x >= fw as i32 || !clipped_in(clip, x, y) {
                continue;
            }
            let si = ((dy * r.w + dx) * 4) as usize;
            let di = ((y as u32 * fw + x as u32) * 4) as usize;
            frame[di..di + 4].copy_from_slice(&src[si..si + 4]);
        }
    }
}

/// Straight-alpha OVER: dst = src + dst * (1 - src.a), alpha accumulating toward opaque.
///
/// Its callers: the fallback fills (`fill_rect` / `fill_px`), the Viewport hole
/// (`blit_over`, a `DERIVED` reading — §4.7 renders the doll straight onto the composited
/// panel) and `acre`'s element-over-HUD pass (§3.1's surface blend — item DD1).
/// Glyphs do NOT use it: they are §3.2.1's colour pass (`text.rs`), and region media
/// blits take their draw mode's law ([`blit`]).
pub fn over(frame: &mut [u8], fw: u32, x: u32, y: u32, src: [u8; 4]) {
    let di = ((y * fw + x) * 4) as usize;
    let sa = u32::from(src[3]);
    if sa == 0 {
        return;
    }
    let inv = 255 - sa;
    for c in 0..4 {
        let d = u32::from(frame[di + c]);
        let s = u32::from(src[c]);
        frame[di + c] = ((s * sa + d * inv) / 255).min(255) as u8;
    }
    // Alpha accumulates toward opaque.
    let da = u32::from(frame[di + 3]);
    frame[di + 3] = (sa + da * inv / 255).min(255) as u8;
}

#[cfg(test)]
mod tests {
    /// The tests' images made on demand, handed out as the borrows [`ImageResolve`] asks for
    /// (item INVUI1); each lives for the test process.
    fn owned_images<'a>(
        mut make: impl FnMut(u32) -> Option<DecodedImage> + 'a,
    ) -> impl FnMut(u32) -> Option<&'a DecodedImage> + 'a {
        move |did| make(did).map(|i| &*Box::leak(Box::new(i)))
    }

    use super::*;
    use crate::binding::{Bindings, MeterValue};
    use crate::resolve::LayoutSet;
    use crate::tree::UiManager;
    use ac_dat::uilayout::{ElementDesc, IHash, LayoutDesc, StateDesc};

    fn ih<V>(entries: Vec<(u32, V)>) -> IHash<V> {
        IHash {
            bucket_index: 0,
            entries,
        }
    }

    fn meter_panel() -> (LayoutSet, u32, u32) {
        let mut meter = ElementDesc {
            base: StateDesc {
                state_id: 0,
                pass_to_children: false,
                flags: 0x1E,
                properties: ih(vec![]),
                media: vec![],
            },
            read_order: 0,
            element_id: 0x101,
            etype: 0x07,
            base_element: 0,
            base_layout: 0,
            default_state: 0,
            x: 10,
            y: 20,
            width: 100,
            height: 10,
            z_level: 0,
            edges: [0; 4],
            states: ih(vec![]),
            children: ih(vec![]),
        };
        meter.base.flags = 0x1E;
        let mut root = meter.clone();
        root.element_id = 0x100;
        root.etype = 0x08;
        root.x = 5;
        root.y = 5;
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

    /// [`meter_panel`]'s meter as `widgets.md` §4.1 "Anatomy" has it — holding its fill,
    /// **child id 2**, one Image the meter's own size — inside a root roomy enough that
    /// the root's clip (§4.8.2 item 2) cuts nothing off the meter.
    fn filled_meter_panel() -> (LayoutSet, u32, u32) {
        let blank = || ElementDesc {
            base: StateDesc {
                state_id: 0,
                pass_to_children: false,
                flags: 0x1E,
                properties: ih(vec![]),
                media: vec![],
            },
            read_order: 0,
            element_id: 0,
            etype: 0x08,
            base_element: 0,
            base_layout: 0,
            default_state: 0,
            x: 0,
            y: 0,
            width: 100,
            height: 10,
            z_level: 0,
            edges: [0; 4],
            states: ih(vec![]),
            children: ih(vec![]),
        };
        let mut fill = blank();
        fill.element_id = METER_FILL_CHILD;
        fill.etype = 0x03;
        fill.base.media = vec![MediaDesc::Image {
            surface: 0xF111,
            draw_mode: 1,
        }];
        let mut meter = blank();
        meter.element_id = 0x101;
        meter.etype = 0x07;
        meter.x = 10;
        meter.y = 20;
        meter.children = ih(vec![(METER_FILL_CHILD, fill)]);
        let mut root = blank();
        root.element_id = 0x100;
        root.x = 5;
        root.y = 5;
        root.width = 200;
        root.height = 100;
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

    struct M(u32);
    impl Bindings for M {
        fn meter(&self, id: u32) -> Option<MeterValue> {
            (id == 0x101).then_some(MeterValue::new(self.0, 100))
        }
        fn text(&self, _: u32) -> Option<String> {
            None
        }
    }

    #[test]
    fn meter_reads_binding_at_walk_time_and_offsets_parent() {
        let (set, did, root_id) = filled_meter_panel();
        let mut mgr = UiManager::new();
        mgr.register_engine_widgets();
        let root = mgr.create_root_by_did(&set, did, root_id).unwrap();
        let ctx = DrawCtx::default();
        let items = build_draw_list(&mgr, root, &M(40), &ctx);
        // The same tree, a different source value: read-through, no storage.
        // (0.75 is exact in binary: §4.1 states `trunc(p·w)` but not the product's width,
        // and at 0.9 an f32 and an f64 product disagree — 90 against 89.)
        let items2 = build_draw_list(&mgr, root, &M(75), &ctx);
        // `widgets.md` §3.1.1 item 1: every root owns a surface (`CreateRootElement`), so
        // the walk opens the root's surface first — at the root's own box — and the
        // meter paints into it.
        assert!(matches!(
            &items[0],
            DrawItem::SurfaceBegin { element: 0x100, full, opacity, .. }
                if *full == Rect { x: 5, y: 5, w: 200, h: 100 } && *opacity == 1.0
        ));
        assert_eq!(items.last(), Some(&DrawItem::SurfaceEnd));
        // `widgets.md` §4.1 "Fill rendering — the clip law": the bar is the DAT's fill
        // child (id 2), its media UNSCALED at its own box, its draw box clipped to the
        // position fraction — dir 1 (the default): a left-anchored strip `trunc(p·w)` wide.
        // (A meter draws no bar of its own: "the DAT, not code".)
        assert!(!items
            .iter()
            .any(|it| matches!(it, DrawItem::MeterFill { .. })));
        let f = |items: &[DrawItem]| match &items[1] {
            DrawItem::Image {
                element: METER_FILL_CHILD,
                rect,
                clip: Some(clip),
                ..
            } => (*rect, *clip),
            other => panic!("unexpected {other:?}"),
        };
        let (r1, c1) = f(&items);
        let (r2, c2) = f(&items2);
        // Child rect offsets the parent origin: (5+10, 5+20) — at either value.
        let at = |w| Rect {
            x: 15,
            y: 25,
            w,
            h: 10,
        };
        assert_eq!((r1, r2), (at(100), at(100)));
        // trunc(0.4 · 100) = 40, trunc(0.75 · 100) = 75.
        assert_eq!((c1, c2), (at(40), at(75)));
    }

    #[test]
    fn grid_lays_out_icon_cells_over_the_element_rect() {
        use crate::binding::GridCell;
        // A 72x72 element → 2x2 cells at GRID_CELL(36).
        struct G;
        impl Bindings for G {
            fn meter(&self, _: u32) -> Option<MeterValue> {
                None
            }
            fn text(&self, _: u32) -> Option<String> {
                None
            }
            fn grid(&self, id: u32) -> Vec<GridCell> {
                if id != 0x101 {
                    return Vec::new();
                }
                vec![
                    GridCell {
                        icon: Some(0x0600_0001),
                        badge: None,
                        ..Default::default()
                    },
                    GridCell {
                        icon: Some(0x0600_0002),
                        badge: None,
                        ..Default::default()
                    },
                ]
            }
        }
        let (set, did, root_id) = meter_panel();
        let mut mgr = UiManager::new();
        mgr.register_engine_widgets();
        // Widen the child element to hold a 2-wide grid.
        let root = mgr.create_root_by_did(&set, did, root_id).unwrap();
        let child = mgr.elements[root].children[0];
        // Size the cell by code (`ResizeTo`): the current box, not the desc.
        let cell = Rect {
            w: 72,
            h: 72,
            ..mgr.elements[child].rect
        };
        mgr.set_box(child, cell);
        let ctx = DrawCtx {
            ..Default::default()
        };
        let items = build_draw_list(&mgr, root, &G, &ctx);
        // Two bound icons, drawn as CONTENT-layer Icon items (not Image).
        let icons: Vec<&DrawItem> = items
            .iter()
            .filter(|it| matches!(it, DrawItem::Icon { .. }))
            .collect();
        assert_eq!(icons.len(), 2, "two grid cells: {items:?}");
        // Cell 0 top-left, cell 1 one column right (stride 36).
        let xs: Vec<i32> = icons
            .iter()
            .map(|it| match it {
                DrawItem::Icon { rect, .. } => rect.x,
                _ => unreachable!(),
            })
            .collect();
        assert!(xs[1] - xs[0] == 36, "cells step by the cell size: {xs:?}");
        // §4.2's SHOW rule (A·R4): neither cell carries a badge, because
        // neither binding set `m_quantity` — only the vendor panel's selected
        // merchant row ever does. A pack cell draws its icon and nothing else.
        let qty: Vec<&String> = items
            .iter()
            .filter_map(|it| match it {
                DrawItem::Text { text, .. } => Some(text),
                _ => None,
            })
            .collect();
        assert!(qty.is_empty(), "no badge outside the vendor row: {qty:?}");
    }

    /// A bare ItemList cell chrome for the badge tests: 32×32 cells, bg 0xB6,
    /// digit arrays with slot 0 = 0xD1 (filled) / 0xE1 (empty).
    fn badge_chrome(id: u32) -> Option<CellChrome> {
        if id != 0x101 {
            return None;
        }
        let mut shortcut_overlays = [0u32; SHORTCUT_SLOTS];
        let mut shortcut_empty = [0u32; SHORTCUT_SLOTS];
        shortcut_overlays[0] = 0x0600_00D1;
        shortcut_empty[0] = 0x0600_00E1;
        Some(CellChrome {
            open_container: None,
            ghost: None,
            trade_mark: None,
            sell_mark: None,
            cooldown_pies: [None; 10],
            selected_under: None,
            bg: 0x0600_00B6,
            tooltip_root: 0,
            tooltip_layout: 0,
            w: 32,
            h: 32,
            inset: Rect {
                x: 0,
                y: 0,
                w: 32,
                h: 32,
            },
            shortcut_overlays,
            shortcut_empty,
            shortcut_ghosted: [0; SHORTCUT_SLOTS],
            quantity: None,
            selected: 0x0600_4D09,
            selected_rect: Rect {
                x: 0,
                y: 0,
                w: 32,
                h: 32,
            },
            root_media: 0,
            root_draw_mode: 1,
            label: None,
            at_least_one_empty: false,
            capacity: None,
            structure: None,
            drag_accept: DragAcceptArt {
                accept: 0x0600_11F9,
                reject: 0x0600_11F8,
                into: 0x0600_11F7,
                under_overlays: false,
            },
        })
    }

    #[test]
    fn shortcut_cells_wear_the_digit_badge_or_the_empty_digit() {
        use crate::binding::GridCell;
        // §4.2 `m_elem_Icon_ShortcutNum`: a FILLED cell bound to slot 0 draws
        // the array's digit OVER its icon (a Badge after the Icon); an EMPTY
        // cell standing for slot 0 draws the `_Empty` digit over the bg; a
        // cell with no shortcut draws neither.
        struct G;
        impl Bindings for G {
            fn meter(&self, _: u32) -> Option<MeterValue> {
                None
            }
            fn text(&self, _: u32) -> Option<String> {
                None
            }
            fn grid(&self, id: u32) -> Vec<GridCell> {
                if id != 0x101 {
                    return Vec::new();
                }
                vec![
                    GridCell {
                        icon: Some(0x0600_0001),
                        shortcut: Some(0),
                        ..Default::default()
                    },
                    GridCell {
                        icon: None,
                        shortcut: Some(0),
                        ..Default::default()
                    },
                    GridCell {
                        icon: Some(0x0600_0003),
                        shortcut: None,
                        ..Default::default()
                    },
                ]
            }
        }
        let (set, did, root_id) = meter_panel();
        let mut mgr = UiManager::new();
        mgr.register_engine_widgets();
        let root = mgr.create_root_by_did(&set, did, root_id).unwrap();
        let child = mgr.elements[root].children[0];
        // Size the cell by code (`ResizeTo`): the current box, not the desc.
        let cell = Rect {
            w: 96,
            h: 32,
            ..mgr.elements[child].rect
        };
        mgr.set_box(child, cell);
        let ctx = DrawCtx {
            cell_chrome: Some(&badge_chrome),
            ..Default::default()
        };
        let items = build_draw_list(&mgr, root, &G, &ctx);
        let cell_items: Vec<&DrawItem> = items
            .iter()
            .filter(|it| {
                matches!(
                    it,
                    DrawItem::Icon { .. } | DrawItem::Overlay { .. } | DrawItem::Image { .. }
                )
            })
            .collect();
        let shape: Vec<String> = cell_items
            .iter()
            .map(|it| match it {
                DrawItem::Icon { surface, .. } => format!("icon {surface:#x}"),
                DrawItem::Overlay { surface, .. } => format!("overlay {surface:#x}"),
                DrawItem::Image { surface, .. } => format!("image {surface:#x}"),
                _ => unreachable!(),
            })
            .collect();
        assert_eq!(
            shape,
            vec![
                "icon 0x6000001",
                "overlay 0x60000d1",
                "image 0x60000b6",
                "image 0x60000e1",
                "icon 0x6000003",
            ],
            "{items:?}"
        );
        // The badge sits exactly on its cell.
        let (icon_rect, badge_rect) = match (cell_items[0], cell_items[1]) {
            (DrawItem::Icon { rect: a, .. }, DrawItem::Overlay { rect: b, .. }) => (*a, *b),
            _ => unreachable!(),
        };
        assert_eq!(icon_rect, badge_rect);
    }

    #[test]
    fn only_the_hovered_cell_wears_the_drag_accept_frame() {
        use crate::binding::GridCell;
        // `panels.md` §6.20.2: `SetDragAcceptState` is a per-CELL state, and
        // at most one cell in the HUD is non-neutral at a time. Cell 1 is
        // "into this container" (0x10000046 -> 0x60011F7); the others paint
        // nothing at all.
        struct G;
        impl Bindings for G {
            fn meter(&self, _: u32) -> Option<MeterValue> {
                None
            }
            fn text(&self, _: u32) -> Option<String> {
                None
            }
            fn grid(&self, id: u32) -> Vec<GridCell> {
                if id != 0x101 {
                    return Vec::new();
                }
                vec![GridCell::default(); 3]
            }
            fn drag_accept(&self, id: u32, cell: usize) -> u32 {
                if id == 0x101 && cell == 1 {
                    DRAG_ACCEPT_INTO
                } else {
                    0
                }
            }
        }
        let (set, did, root_id) = meter_panel();
        let mut mgr = UiManager::new();
        mgr.register_engine_widgets();
        let root = mgr.create_root_by_did(&set, did, root_id).unwrap();
        let child = mgr.elements[root].children[0];
        let cell = Rect {
            w: 96,
            h: 32,
            ..mgr.elements[child].rect
        };
        mgr.set_box(child, cell);
        let ctx = DrawCtx {
            cell_chrome: Some(&badge_chrome),
            ..Default::default()
        };
        let items = build_draw_list(&mgr, root, &G, &ctx);
        let frames: Vec<(i32, u32)> = items
            .iter()
            .filter_map(|it| match it {
                DrawItem::Overlay { rect, surface, .. } => Some((rect.x, *surface)),
                _ => None,
            })
            .collect();
        // Exactly one frame, the "into this container" art, on cell 1.
        assert_eq!(frames.len(), 1, "one hovered cell only: {items:?}");
        assert_eq!(frames[0].1, 0x0600_11F7);
        let empties: Vec<i32> = items
            .iter()
            .filter_map(|it| match it {
                DrawItem::Image { rect, .. } => Some(rect.x),
                _ => None,
            })
            .collect();
        assert_eq!(frames[0].0, empties[1], "on the SECOND cell: {empties:?}");
        // A state the cell root does not author paints nothing: the standard
        // cell (0x1000045D) has no `into` frame.
        let bare = DragAcceptArt {
            accept: 0x0600_11F9,
            reject: 0x0600_11F8,
            into: 0,
            under_overlays: false,
        };
        assert_eq!(bare.frame(DRAG_ACCEPT_INTO), 0);
        assert_eq!(bare.frame(DRAG_ACCEPT_ACCEPT), 0x0600_11F9);
        assert_eq!(bare.frame(DRAG_ACCEPT_NEUTRAL), 0);
        assert_eq!(bare.frame(0), 0);
    }

    #[test]
    fn a_runtime_list_size_overrides_the_authored_one() {
        // `widgets.md` §4.2's `UpdateFixedSlots` pads and trims to the list's
        // CURRENT size. The authored `UI_ItemList_FixedListSize` is the
        // default; a panel that points the list at a container of its own
        // (board defect 26a) writes the size, and both the draw walk and
        // every hit test read it here.
        let (set, did, root_id) = meter_panel();
        let mut mgr = UiManager::new();
        mgr.register_engine_widgets();
        let root = mgr.create_root_by_did(&set, did, root_id).unwrap();
        let child = mgr.elements[root].children[0];
        let chrome = badge_chrome(0x101).unwrap();
        // The synthetic panel authors no fixed size: growable, so 3 bound
        // cells are 3 cells.
        assert_eq!(cell_count(&mgr.elements[child], chrome, 3), 3);
        mgr.set_list_size(child, Some(24));
        assert_eq!(cell_count(&mgr.elements[child], chrome, 3), 24);
        // …and the bound cells still win when there are more of them than
        // the size says (`bound.max(fixed)`).
        assert_eq!(cell_count(&mgr.elements[child], chrome, 30), 30);
        mgr.set_list_size(child, None);
        assert_eq!(cell_count(&mgr.elements[child], chrome, 3), 3);
    }

    #[test]
    fn icon_composite_swaps_pure_white_for_the_effect_texture() {
        use crate::binding::IconLayers;
        // §4.2 `RenderIcons`: the icon's opaque pure-white pixels are replaced
        // by the effect texture's pixel at the same spot; transparent white
        // (the border) and every other colour stay; the type underlay shows
        // through the transparent border.
        let icon = 0x0600_0001;
        let effect = 0x0600_0002;
        let underlay = 0x0600_0003;
        let px2 = |a: [u8; 4], b: [u8; 4]| -> Vec<u8> { [a, b].concat() };
        let mut resolve = owned_images(|did: u32| -> Option<DecodedImage> {
            let data = match did {
                // px0: opaque white (the outline); px1: transparent white.
                d if d == icon => px2([255, 255, 255, 255], [255, 255, 255, 0]),
                // The effect: solid red.
                d if d == effect => px2([200, 0, 0, 255], [200, 0, 0, 255]),
                // The underlay: solid blue.
                d if d == underlay => px2([0, 0, 250, 255], [0, 0, 250, 255]),
                _ => return None,
            };
            Some(DecodedImage::Rgba {
                width: 2,
                height: 1,
                data,
            })
        });
        let layers = IconLayers {
            type_underlay: Some(underlay),
            underlay: None,
            overlay: None,
            effect: Some(effect),
        };
        let (w, h, out) = render_item_icon(&mut resolve, icon, &layers).unwrap();
        assert_eq!((w, h), (2, 1));
        assert_eq!(&out[0..4], &[200, 0, 0, 255], "outline → the effect's red");
        assert_eq!(&out[4..8], &[0, 0, 250, 255], "border → the underlay shows");
        // No effect resolved: the white outline is drawn as-is (retail's
        // ReplaceColor runs only when the row resolved).
        let plain = IconLayers {
            effect: None,
            ..layers
        };
        let (_, _, out) = render_item_icon(&mut resolve, icon, &plain).unwrap();
        assert_eq!(&out[0..4], &[255, 255, 255, 255]);
    }

    #[test]
    fn spell_icon_composite_plates_the_icon_and_recolours_its_white_outline() {
        // §4.13's four passes: the opaque scarab plate clears the surface,
        // the spell art goes over it 4Alpha, `ReplaceColor((1,1,1,1), ring)`
        // takes every pure-white pixel — which is retail's icon outline —
        // and the target badge lands 4Alpha last.
        let art = 0x0600_0001;
        let plate = 0x0600_0002;
        let ring = 0x0600_0003;
        let target = 0x0600_0004;
        let px3 = |a: [u8; 4], b: [u8; 4], c: [u8; 4]| -> Vec<u8> { [a, b, c].concat() };
        let mut resolve = owned_images(|did: u32| -> Option<DecodedImage> {
            let data = match did {
                // px0 the white outline, px1 a body colour, px2 transparent.
                d if d == art => px3([255, 255, 255, 255], [10, 20, 30, 255], [0, 0, 0, 0]),
                // The plate: opaque grey everywhere (it also clears).
                d if d == plate => px3([90, 90, 90, 255], [90, 90, 90, 255], [90, 90, 90, 255]),
                // The ring: solid green.
                d if d == ring => px3([0, 200, 0, 255], [0, 200, 0, 255], [0, 200, 0, 255]),
                // The target badge: opaque only on px2.
                d if d == target => px3([0, 0, 0, 0], [0, 0, 0, 0], [7, 8, 9, 255]),
                _ => return None,
            };
            Some(DecodedImage::Rgba {
                width: 3,
                height: 1,
                data,
            })
        });
        let layers = SpellIconLayers {
            background: Some(plate),
            ring: Some(ring),
            target: Some(target),
        };
        let (w, h, out) = render_spell_icon(&mut resolve, art, &layers).unwrap();
        assert_eq!((w, h), (3, 1));
        assert_eq!(
            &out[0..4],
            &[0, 200, 0, 255],
            "the white outline → the ring"
        );
        assert_eq!(
            &out[4..8],
            &[10, 20, 30, 255],
            "the art's body is untouched"
        );
        assert_eq!(
            &out[8..12],
            &[7, 8, 9, 255],
            "the target badge over the plate"
        );
        // No ring resolved: the outline survives as white — which is exactly
        // the defect a bare spell-icon blit shows.
        let bare = SpellIconLayers {
            ring: None,
            target: None,
            ..layers
        };
        let (_, _, out) = render_spell_icon(&mut resolve, art, &bare).unwrap();
        assert_eq!(&out[0..4], &[255, 255, 255, 255]);
        assert_eq!(&out[8..12], &[90, 90, 90, 255], "the plate shows through");
        // With no plate the icon's own size stands in; with neither, nothing.
        let none = SpellIconLayers::default();
        assert_eq!(
            render_spell_icon(&mut resolve, art, &none).map(|(w, h, _)| (w, h)),
            Some((3, 1))
        );
        assert!(render_spell_icon(&mut resolve, 0xDEAD, &none).is_none());
    }

    /// `panels.md` §6.9.7's latch: integer `d² ≤ 36`, nearest wins, and an
    /// exact tie leaves the EARLIER entry in place (the update demands a strict
    /// improvement). `cargo xtask parity radar-pick` is the full row.
    #[test]
    fn the_radar_latch_is_nearest_within_six_pixels() {
        let c = (60, 60);
        let r = RADAR_RADIUS;
        let at = |gid, ox: i32, oy: i32| crate::binding::Blip {
            gid,
            dx: ox as f32 / r as f32,
            dy: -(oy as f32) / r as f32,
            color: 0,
            shape: crate::binding::BlipShape::Default,
            selected: false,
        };
        // The radius, exactly: 6 px is d² = 36 and accepted, 7 px is 49 and not.
        assert_eq!(radar_object_under_mouse(&[at(1, 6, 0)], c, r, c), 1);
        assert_eq!(radar_object_under_mouse(&[at(1, 7, 0)], c, r, c), 0);
        // A DISC, not a box: (5,4) is inside a 6 px square and d² = 41.
        assert_eq!(radar_object_under_mouse(&[at(1, 5, 4)], c, r, c), 0);
        // Nearest wins, whichever end of the list it is.
        let pair = [at(1, 0, 0), at(2, 4, 0)];
        assert_eq!(radar_object_under_mouse(&pair, c, r, c), 1);
        assert_eq!(
            radar_object_under_mouse(&pair, c, r, (c.0 + 4, c.1)),
            2,
            "nearest, not first"
        );
        // An exact tie: insertion order decides.
        let tie = [at(1, -3, 0), at(2, 3, 0)];
        assert_eq!(radar_object_under_mouse(&tie, c, r, c), 1);
        assert_eq!(radar_object_under_mouse(&[tie[1], tie[0]], c, r, c), 2);
        // Nothing near, and nothing at all.
        assert_eq!(radar_object_under_mouse(&[at(1, 30, 30)], c, r, c), 0);
        assert_eq!(radar_object_under_mouse(&[], c, r, c), 0);
        // A blip the square clip drops is not pickable even under the cursor.
        let out = crate::binding::Blip {
            dx: 1.4,
            ..at(1, 0, 0)
        };
        let px = radar_blip_pixel(c, r, &out);
        assert_eq!(radar_object_under_mouse(&[out], c, r, px), 0);
    }

    /// `panels.md` §6.9.2's primitive table, pixel for pixel, through the
    /// real compose. Each shape is drawn at the centre of a 9x9 frame and the
    /// lit set is compared with the spec's own offsets — `FillArea`'s
    /// endpoints are inclusive, so a single pixel really is one pixel.
    #[test]
    fn the_blip_primitives_are_the_spec_pixel_sets() {
        use crate::binding::BlipShape;
        let lit = |items: &[DrawItem]| -> Vec<(i32, i32)> {
            let f = compose(items, 9, 9, &mut |_| None, &mut |_| None);
            let mut out = Vec::new();
            for y in 0..9 {
                for x in 0..9 {
                    if f[((y * 9 + x) * 4 + 3) as usize] != 0 {
                        out.push((x - 4, y - 4));
                    }
                }
            }
            out.sort();
            out
        };
        let blip = |shape, selected| DrawItem::Blip {
            element: 1,
            x: 4,
            y: 4,
            color: 0x00FF00,
            shape,
            selected,
            clip: None,
        };
        let mut want = vec![(0, 0), (0, -1), (0, 1), (-1, 0), (1, 0)];
        want.sort();
        assert_eq!(lit(&[blip(BlipShape::Default, false)]), want, "DrawCross");
        let mut want = vec![(0, 0), (1, 1), (-1, -1), (-1, 1), (1, -1)];
        want.sort();
        assert_eq!(lit(&[blip(BlipShape::Threat, false)]), want, "DrawX");
        let mut want = vec![
            (0, -1),
            (0, 1),
            (-1, 0),
            (1, 0),
            (1, 1),
            (-1, -1),
            (-1, 1),
            (1, -1),
        ];
        want.sort();
        assert_eq!(
            lit(&[blip(BlipShape::AllegianceMember, false)]),
            want,
            "DrawHollow — the centre is EMPTY"
        );
        let mut want = vec![(0, 0), (-1, 1), (0, 1), (1, 1)];
        want.sort();
        assert_eq!(
            lit(&[blip(BlipShape::FellowshipLeader, false)]),
            want,
            "DrawTriangle"
        );
        let mut want = vec![(0, 0), (-1, -1), (0, -1), (1, -1)];
        want.sort();
        assert_eq!(
            lit(&[blip(BlipShape::Fellowship, false)]),
            want,
            "DrawInvertedTriangle"
        );
        // `DrawSelected`: four 5-px bars at radius 3, corners empty — 20
        // pixels around whatever the blip itself drew.
        let sel = lit(&[blip(BlipShape::Default, true)]);
        let mut want: Vec<(i32, i32)> = vec![(0, 0), (0, -1), (0, 1), (-1, 0), (1, 0)];
        for d in -2..=2 {
            want.extend([(d, -3), (d, 3), (-3, d), (3, d)]);
        }
        want.sort();
        assert_eq!(sel, want);
        for c in [(-3, -3), (3, 3), (-3, 3), (3, -3)] {
            assert!(!sel.contains(&c), "the selection box's corners are empty");
        }
        // §6.9.3's centre marker: nine pixels, a plus with arms of length 2.
        let mut want = vec![
            (0, 0),
            (0, -1),
            (0, 1),
            (-1, 0),
            (1, 0),
            (-2, 0),
            (2, 0),
            (0, -2),
            (0, 2),
        ];
        want.sort();
        assert_eq!(
            lit(&[DrawItem::RadarCenter {
                element: 1,
                x: 4,
                y: 4,
                clip: None
            }]),
            want
        );
    }

    /// The centre marker is ALWAYS `RadarBrightGreen` and takes no colour
    /// rule; a blip draws the colour it was handed, dim included.
    #[test]
    fn the_centre_marker_takes_no_colour_and_a_blip_takes_its_own() {
        let px = |items: &[DrawItem], x: u32, y: u32| {
            let f = compose(items, 9, 9, &mut |_| None, &mut |_| None);
            let i = ((y * 9 + x) * 4) as usize;
            [f[i], f[i + 1], f[i + 2]]
        };
        assert_eq!(
            px(
                &[DrawItem::RadarCenter {
                    element: 1,
                    x: 4,
                    y: 4,
                    clip: None
                }],
                4,
                4
            ),
            [0, 255, 0]
        );
        // §6.9.2's own worked byte: dimmed Purple is (124, 64, 165).
        assert_eq!(
            px(
                &[DrawItem::Blip {
                    element: 1,
                    x: 4,
                    y: 4,
                    color: 0x7C_40_A5,
                    shape: crate::binding::BlipShape::Default,
                    selected: false,
                    clip: None,
                }],
                4,
                4
            ),
            [124, 64, 165]
        );
    }

    /// §6.9.4's `CopyImage` (item CZ1): Colorize at strength 255 — the colour's hue and
    /// saturation at the art pixel's value, alpha kept — stamped at `Blit_Normal`.
    /// §6.9.4's own example: `RadarGreen` (0, 127, 63) on a 254 grey is (0, 254, 127),
    /// where a multiply gave (0, 126, 62).
    #[test]
    fn a_tinted_blit_colorizes_and_stamps_normal() {
        let mut resolve = owned_images(|_did: u32| {
            Some(DecodedImage::Rgba {
                width: 2,
                height: 1,
                data: vec![254, 254, 254, 255, 128, 64, 32, 0],
            })
        });
        let f = compose(
            &[DrawItem::Tinted {
                element: 1,
                rect: Rect {
                    x: 0,
                    y: 0,
                    w: 2,
                    h: 1,
                },
                surface: 7,
                color: 0x00_7F_3F,
                clip: None,
            }],
            2,
            1,
            &mut resolve,
            &mut |_| None,
        );
        assert_eq!(
            &f[0..4],
            &[0, 254, 127, 255],
            "RadarGreen at the art's value"
        );
        // Normal stamps the dword verbatim: a transparent art texel stays
        // transparent, carrying the colour at its own value.
        assert_eq!(&f[4..8], &[0, 128, 64, 0]);
    }

    /// `ui/frontend.md` §6.7.2: **an out-of-range `UICore_Text_font_colors`
    /// index is a SILENT NO-OP — the current colour stays as it was.**
    ///
    /// `SetFontColorHelper` fetches the array, asks it for its element COUNT
    /// and compares the index against it **unsigned**, jumping out on
    /// `index >= count`. §6.7.2 spells out what it is not: *"not a clamp, not
    /// index 0, and not black."*
    ///
    /// The discriminating case is a run whose LATER span is out of range: a
    /// fallback resets it to the element's scalar ink, the no-op leaves it on
    /// whatever the previous span selected. On a Text with no array at all the
    /// two readings agree — which is exactly why this needs a two-entry array
    /// and three spans to see, and why the old fallback survived until the
    /// heritage page needed two inks in one string.
    #[test]
    fn an_out_of_range_font_color_index_is_a_no_op_not_a_fallback() {
        const WHITE: u32 = 0xFFFF_FFFF;
        const GREEN: u32 = 0xFF00_FF00;
        const SCALAR: u32 = 0xFF12_3456;
        // `0x100003C4`'s own array: index 0 white, index 1 green.
        let palette = [WHITE, GREEN];
        // §6.7.2's recipe: `(0, 1)` on a header picks green, `(0, 0)` on a body
        // picks white — then an index the array does not carry keeps what is
        // current.
        let inks = span_inks(
            &palette,
            SCALAR,
            &[
                TextSpan::new("header", 1),
                TextSpan::new("body", 0),
                TextSpan::new("out of range", 7),
            ],
        );
        assert_eq!(inks[0], GREEN, "index 1 is the authored green");
        assert_eq!(inks[1], WHITE, "index 0 is the authored white");
        assert_eq!(
            inks[2], WHITE,
            "an out-of-range index is a NO-OP: the current colour stands; a \
             fallback would give the scalar {SCALAR:#010x}"
        );
        assert_ne!(inks[2], SCALAR, "…and specifically not the scalar");
        // Before any span has spoken the current ink IS the scalar — the only
        // thing the element has said so far.
        assert_eq!(
            span_inks(&palette, SCALAR, &[TextSpan::new("x", 9)])[0],
            SCALAR
        );
        // A Text with NO array: every index is out of range, so every span is
        // the scalar. This is the case that hid the difference.
        let none = span_inks(&[], SCALAR, &[TextSpan::new("a", 1), TextSpan::new("b", 0)]);
        assert!(none.iter().all(|c| *c == SCALAR));
        // And the whole heritage description in one call: §6.7.2's six
        // fragments are indices [1, 0, 1, 0, 0, 0], so two headers are green
        // and the rest white — which is retail's two-colour page.
        let frags: Vec<TextSpan> = [1u32, 0, 1, 0, 0, 0]
            .iter()
            .map(|i| TextSpan::new("f", *i))
            .collect();
        assert_eq!(
            span_inks(&palette, SCALAR, &frags),
            vec![GREEN, WHITE, GREEN, WHITE, WHITE, WHITE]
        );
    }

    #[test]
    fn the_three_blit_laws_follow_section_3_2_1() {
        // Normal: the whole dword, alpha included — a transparent pixel copies.
        let mut d = [1u8, 2, 3, 255];
        surface_blit(&mut d, 1, 1, &[9, 9, 9, 0], 1, 1, BlitLaw::Normal);
        assert_eq!(d, [9, 9, 9, 0]);
        // 3Alpha: a==0 skips, a==255 copies rgb and KEEPS d.a, a mid lerps.
        let mut d = [100u8, 100, 100, 7];
        px_3alpha(&mut d, [0, 0, 0, 0]);
        assert_eq!(d, [100, 100, 100, 7]);
        px_3alpha(&mut d, [200, 0, 50, 255]);
        assert_eq!(d, [200, 0, 50, 7]);
        let mut d = [100u8, 100, 100, 7];
        px_3alpha(&mut d, [200, 0, 100, 127]);
        // d − ((d·128)≫8 − (s·128)≫8) = 100 − (50 − 100) = 150; 100 − (50 − 0) = 50.
        assert_eq!(d, [150, 50, 100, 7]);
        // 4Alpha: onto a transparent destination the source copies whole;
        // onto an opaque one it is the 3Alpha lerp; between, alpha accumulates.
        let mut d = [0u8, 0, 0, 0];
        px_4alpha(&mut d, [10, 20, 30, 40]);
        assert_eq!(d, [10, 20, 30, 40]);
        let mut d = [100u8, 100, 100, 255];
        px_4alpha(&mut d, [200, 0, 100, 127]);
        assert_eq!(d, [150, 50, 100, 255]);
        let mut d = [100u8, 100, 100, 127];
        px_4alpha(&mut d, [200, 0, 100, 127]);
        // outA′ = 128 + 128 − (128·128)≫8 = 192 → d.a = 191; channel: 100 − (100−200)·128/192 = 166.67 → 167.
        assert_eq!(d, [167, 33, 100, 191]);
    }

    #[test]
    fn origin_translates_the_whole_tree() {
        let (set, did, root_id) = filled_meter_panel();
        let mut mgr = UiManager::new();
        mgr.register_engine_widgets();
        let root = mgr.create_root_by_did(&set, did, root_id).unwrap();
        let ctx = DrawCtx {
            origin: (-5, -5),
            ..Default::default()
        };
        let items = build_draw_list(&mgr, root, &M(40), &ctx);
        // `widgets.md` §3.1.1 item 1: the root's own surface opens the list (every root
        // owns one); the origin moves it with the tree — the root's (5, 5) lands on (0, 0).
        match &items[0] {
            DrawItem::SurfaceBegin { element, full, .. } => {
                assert_eq!((*element, full.x, full.y), (0x100, 0, 0))
            }
            other => panic!("unexpected {other:?}"),
        }
        // The meter's fill child (`widgets.md` §4.1: child id 2 is the bar) rides along.
        match &items[1] {
            DrawItem::Image {
                element: METER_FILL_CHILD,
                rect,
                ..
            } => assert_eq!((rect.x, rect.y), (10, 20)),
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn compose_fills_the_bound_fraction() {
        let items = vec![DrawItem::MeterFill {
            element: 1,
            rect: Rect {
                x: 0,
                y: 0,
                w: 10,
                h: 1,
            },
            frac: 0.5,
            color: None,
            clip: None,
        }];
        let frame = compose(&items, 10, 1, &mut |_| None, &mut |_| None);
        let lit = frame.iter().skip(3).step_by(4).filter(|&&a| a != 0).count();
        assert_eq!(lit, 5);
    }

    #[test]
    fn invisible_subtree_is_skipped() {
        let (set, did, root_id) = meter_panel();
        let mut mgr = UiManager::new();
        mgr.register_engine_widgets();
        let root = mgr.create_root_by_did(&set, did, root_id).unwrap();
        mgr.elements[root].visible = false;
        assert!(build_draw_list(&mgr, root, &M(40), &DrawCtx::default()).is_empty());
    }
    /// `widgets.md` §3.2 (A·R10): the layout's draw-mode word → BlitMode.
    #[test]
    fn draw_mode_word_translates_to_the_blit_law() {
        assert_eq!(BlitLaw::from_draw_mode(1), BlitLaw::Normal);
        assert_eq!(BlitLaw::from_draw_mode(0), BlitLaw::Normal);
        assert_eq!(BlitLaw::from_draw_mode(2), BlitLaw::ThreeAlpha);
        assert_eq!(BlitLaw::from_draw_mode(3), BlitLaw::FourAlpha);
        assert_eq!(BlitLaw::from_draw_mode(7), BlitLaw::Normal);
    }

    /// A word-1 image is stamped verbatim (alpha included — the α=175 slab
    /// law); a word-3 image skips its a=0 pixels so what was drawn before
    /// shows through (the cutout law); no z band changes either.
    #[test]
    fn compose_stamps_word_one_and_over_composites_word_three() {
        let r = Rect {
            x: 0,
            y: 0,
            w: 2,
            h: 1,
        };
        let items = vec![
            DrawItem::Image {
                element: 1,
                rect: r,
                surface: 0xA,
                draw_mode: 1,
                clip: None,
                offset: (0, 0),
            },
            DrawItem::Image {
                element: 2,
                rect: r,
                surface: 0xB,
                draw_mode: 3,
                clip: None,
                offset: (0, 0),
            },
        ];
        let mut resolve = owned_images(|did: u32| {
            Some(DecodedImage::Rgba {
                width: 2,
                height: 1,
                data: match did {
                    // Opaque red, then a translucent slab.
                    0xA => vec![255, 0, 0, 255, 10, 20, 30, 175],
                    // A cutout: transparent, then opaque green.
                    _ => vec![0, 0, 0, 0, 0, 255, 0, 255],
                },
            })
        });
        let frame = compose(&items, 2, 1, &mut resolve, &mut |_| None);
        // Pixel 0: the cutout skipped it — the red stamp remains.
        assert_eq!(&frame[0..4], &[255, 0, 0, 255]);
        // Pixel 1: word 1 copied the slab's alpha byte verbatim (175), then
        // the opaque green replaced the whole pixel.
        assert_eq!(&frame[4..8], &[0, 255, 0, 255]);
        let only_slab = compose(&items[..1], 2, 1, &mut resolve, &mut |_| None);
        assert_eq!(&only_slab[4..8], &[10, 20, 30, 175]);
    }

    /// Defect 47, the shape of it: the composite runs the draw list in ONE
    /// pass, so a later item wins over an earlier one whatever their KINDS
    /// are. The tooltip's box is region media (`Image`) and it is emitted
    /// after the inventory cells' `Icon`s, so it must cover them — under the
    /// old chrome-then-content two-pass it sank underneath, which is exactly
    /// what the report showed (the box behind the icons, its own text on
    /// top). Both directions are asserted: order alone decides.
    #[test]
    fn compose_is_one_pass_so_a_later_image_covers_an_earlier_icon() {
        let r = Rect {
            x: 0,
            y: 0,
            w: 1,
            h: 1,
        };
        let icon = DrawItem::Icon {
            element: 1,
            rect: r,
            surface: 0xA,
            layers: IconComposite::Item(IconLayers::default()),
            blit: IconBlit::Normal,
            clip: None,
        };
        let boxart = DrawItem::Image {
            element: 2,
            rect: r,
            surface: 0xB,
            draw_mode: 1,
            clip: None,
            offset: (0, 0),
        };
        let mut resolve = owned_images(|did: u32| {
            Some(DecodedImage::Rgba {
                width: 1,
                height: 1,
                data: match did {
                    0xA => vec![255, 0, 0, 255],
                    _ => vec![0, 0, 255, 255],
                },
            })
        });
        let over = compose(
            &[icon.clone(), boxart.clone()],
            1,
            1,
            &mut resolve,
            &mut |_| None,
        );
        assert_eq!(&over[0..4], &[0, 0, 255, 255], "the later Image wins");
        let under = compose(&[boxart, icon], 1, 1, &mut resolve, &mut |_| None);
        assert_eq!(&under[0..4], &[255, 0, 0, 255], "the later Icon wins");
    }

    /// §3.2's `Graphic::Draw`: an image SMALLER than its box **tiles** with
    /// modulo offsets — it is never stretched to fit. This is defect 49's art
    /// half in miniature: retail's scrollbar track is one 16x32 braid
    /// (`0x06004C5F`) repeated down the bar, and the stretched-to-fit reading
    /// this client used to implement is what made every bar wrong.
    #[test]
    fn region_media_tiles_and_never_stretches() {
        // A 2x2 source: (r, g / b, w).
        let src = vec![
            255, 0, 0, 255, 0, 255, 0, 255, // row 0
            0, 0, 255, 255, 255, 255, 255, 255, // row 1
        ];
        let mut resolve = owned_images(|_did: u32| {
            Some(DecodedImage::Rgba {
                width: 2,
                height: 2,
                data: src.clone(),
            })
        });
        let items = [DrawItem::Image {
            element: 1,
            rect: Rect {
                x: 0,
                y: 0,
                w: 4,
                h: 4,
            },
            surface: 0xA,
            draw_mode: 1,
            clip: None,
            offset: (0, 0),
        }];
        let f = compose(&items, 4, 4, &mut resolve, &mut |_| None);
        let px = |x: usize, y: usize| &f[(y * 4 + x) * 4..(y * 4 + x) * 4 + 4];
        // The tile repeats: (2,0) is the same pixel as (0,0), (0,2) as (0,0).
        assert_eq!(px(0, 0), &[255, 0, 0, 255]);
        assert_eq!(px(2, 0), &[255, 0, 0, 255]);
        assert_eq!(px(0, 2), &[255, 0, 0, 255]);
        assert_eq!(px(3, 3), &[255, 255, 255, 255]);
        // …and a STRETCH would have put the source's row 0 across rows 0-1
        // and its row 1 across rows 2-3, i.e. (0,1) red. It is not.
        assert_eq!(px(0, 1), &[0, 0, 255, 255]);
    }

    /// §4.8.2 `[A11]`: `DrawChildren` intersects every child with its
    /// parent's clip box and passes the intersection down, so a child cannot
    /// paint outside its ancestor chain however long its own box is. That —
    /// not the authored length — is why retail's scrollbars stop at the edge
    /// of the area they belong to (defect 49's extent half).
    #[test]
    fn a_child_is_clipped_to_its_parents_box() {
        let mut child = ElementDesc {
            base: StateDesc {
                state_id: 0,
                pass_to_children: false,
                flags: 0x1E,
                properties: ih(vec![]),
                media: vec![ac_dat::uilayout::MediaDesc::Image {
                    surface: 0xA,
                    draw_mode: 1,
                }],
            },
            read_order: 0,
            element_id: 0x101,
            etype: 0x03,
            base_element: 0,
            base_layout: 0,
            default_state: 0,
            x: 0,
            y: 0,
            // Twice as tall as the parent: the overhang must not paint.
            width: 4,
            height: 8,
            z_level: 0,
            edges: [0; 4],
            states: ih(vec![]),
            children: ih(vec![]),
        };
        child.base.flags = 0x1E;
        let mut root = child.clone();
        root.element_id = 0x100;
        root.etype = 0x03;
        root.base.media = vec![];
        root.width = 4;
        root.height = 4;
        root.children = ih(vec![(0x101, child)]);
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
        let r = mgr.create_root_by_did(&set, 0x2100_0001, 0x100).unwrap();
        let items = build_draw_list(&mgr, r, &crate::NoBindings, &DrawCtx::default());
        let mut resolve = owned_images(|_: u32| {
            Some(DecodedImage::Rgba {
                width: 4,
                height: 8,
                data: vec![255; 4 * 8 * 4],
            })
        });
        let f = compose(&items, 4, 8, &mut resolve, &mut |_| None);
        let px = |y: usize| &f[(y * 4) * 4..(y * 4) * 4 + 4];
        assert_eq!(px(0), &[255, 255, 255, 255], "inside the parent");
        assert_eq!(px(3), &[255, 255, 255, 255], "the parent's last row");
        assert_eq!(px(4), &[0, 0, 0, 0], "past the parent: clipped away");
        assert_eq!(px(7), &[0, 0, 0, 0]);
    }

    /// §4.2's two cell Meters (A·R46 — board defect 50): a pack cell whose
    /// capacity rule answers draws the empty TRACK whole and the FILL clipped
    /// to the bottom `p` of the box (the dir-4 law), at the bar's own rect
    /// inside the cell; a cell whose rules both answer `None` draws neither.
    ///
    /// The negative half is the load-bearing one: **neither bar authors
    /// `hide`**, so a client that instantiates the cell without running the
    /// two `Update*` bodies draws BOTH on every filled cell.
    #[test]
    fn a_pack_cell_wears_its_capacity_bar_and_a_plain_item_wears_none() {
        use crate::binding::GridCell;
        fn bar_chrome(id: u32) -> Option<CellChrome> {
            let mut c = badge_chrome(id)?;
            let rect = Rect {
                x: 26,
                y: 1,
                w: 5,
                h: 30,
            };
            c.capacity = Some(CellMeter {
                rect,
                track: 0x0600_4D22,
                fill: 0x0600_4D23,
                fill_rect: rect,
            });
            c.structure = Some(CellMeter {
                rect,
                track: 0x0600_4D24,
                fill: 0x0600_4D25,
                fill_rect: rect,
            });
            Some(c)
        }
        struct G;
        impl Bindings for G {
            fn meter(&self, _: u32) -> Option<MeterValue> {
                None
            }
            fn text(&self, _: u32) -> Option<String> {
                None
            }
            fn grid(&self, id: u32) -> Vec<GridCell> {
                if id != 0x101 {
                    return Vec::new();
                }
                vec![
                    // A half-full pack: the capacity bar only.
                    GridCell {
                        icon: Some(0x0600_0001),
                        capacity: Some(0.5),
                        ..Default::default()
                    },
                    // A plain, undamaged item: both rules answered None.
                    GridCell {
                        icon: Some(0x0600_0002),
                        ..Default::default()
                    },
                ]
            }
        }
        let (set, did, root_id) = meter_panel();
        let mut mgr = UiManager::new();
        mgr.register_engine_widgets();
        let root = mgr.create_root_by_did(&set, did, root_id).unwrap();
        // The host has to be big enough to hold the cells: §4.8.2's clip is
        // now universal, so a child outside its parent's box paints nothing.
        let host = Rect {
            w: 200,
            h: 100,
            ..mgr.elements[root].rect
        };
        mgr.set_box(root, host);
        let child = mgr.elements[root].children[0];
        let cell = Rect {
            w: 64,
            h: 32,
            ..mgr.elements[child].rect
        };
        mgr.set_box(child, cell);
        let ctx = DrawCtx {
            cell_chrome: Some(&bar_chrome),
            ..Default::default()
        };
        let items = build_draw_list(&mgr, root, &G, &ctx);
        let bars: Vec<(u32, Rect, Option<Rect>)> = items
            .iter()
            .filter_map(|it| match it {
                DrawItem::Image {
                    surface,
                    rect,
                    clip,
                    ..
                } if (0x0600_4D22..=0x0600_4D25).contains(surface) => {
                    Some((*surface, *rect, *clip))
                }
                _ => None,
            })
            .collect();
        // Exactly two items, both from the CAPACITY pair, both on cell 0.
        assert_eq!(bars.len(), 2, "{bars:?}");
        let cell0 = mgr.abs_rect(child);
        let want = Rect {
            x: cell0.x + 26,
            y: cell0.y + 1,
            w: 5,
            h: 30,
        };
        assert_eq!(bars[0].0, 0x0600_4D22, "the empty track first");
        assert_eq!(bars[0].1, want);
        assert_eq!(bars[1].0, 0x0600_4D23, "then the fill");
        assert_eq!(bars[1].1, want, "the fill is NOT squashed — it is clipped");
        // dir 4: the bottom half of the box.
        assert_eq!(
            bars[1].2,
            Some(Rect {
                x: want.x,
                y: want.y + 15,
                w: 5,
                h: 15
            })
        );
    }
}

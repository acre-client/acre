//! The data-binding path — `panels.md` §6's rule made structural: a widget
//! that displays a value READS it from the owning crate's store at draw
//! time and stores nothing. The alternative (a widget field holding the
//! last value) is the second source of truth every finale spec warns
//! against — it drifts the first time an update is missed and cannot even
//! detect that it did.
//!
//! The caller (acre, or a test) implements [`Bindings`] over the real
//! state stores — e.g. the vitals meters read the M9 sheet through the
//! qualities store. This crate never sees those crates: keys are element
//! ids, values cross as plain numbers/strings, and the dependency graph
//! stays `ac-ui -> ac-dat` only.

/// `RadarBlipShape` — the shape ladder of `panels.md` §6.9.2, with the two
/// values it can never return left out.
///
/// The ladder has seven enumerators; `Circle (1)` and `ThreatAllegiance (7)`
/// are **returned by no path**, so `DrawPoint` and `DrawXBox` are unreachable
/// in retail and are not implemented here. `Undef (0)` is not a shape either —
/// an object whose shape is `Undef` is not admitted to the table at all
/// (§6.9.2's membership rule), which is why the caller answers with an
/// `Option` and not with a variant.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum BlipShape {
    /// `Default (4)` — `DrawCross`, a 5-px plus.
    #[default]
    Default,
    /// `Threat (3)` — `DrawX`, a 5-px saltire. A MUTUAL PK (or PK-lite) pair.
    Threat,
    /// `AllegianceMember (2)` — `DrawHollow`, an 8-px ring with the centre
    /// empty.
    AllegianceMember,
    /// `FellowshipLeader (5)` — `DrawTriangle`.
    FellowshipLeader,
    /// `Fellowship (6)` — `DrawInvertedTriangle`.
    Fellowship,
}

/// One radar blip, in RADIUS FRACTIONS relative to the radar centre:
/// `dx` east, `dy` north (the caller applies §6.9.2's circular world cut at
/// `m_fRadarRange`; the widget applies the square screen clip at
/// [`crate::draw::RADAR_RADIUS`]).
///
/// `color` is the FINISHED colour: §6.9.2's ladder result already multiplied
/// by `DrawObjects`' brightness (1.0 when the object's player-space `|z|` is
/// under 5.0, else 0.65 on r, g and b — never on a). That arithmetic is the
/// caller's because the ladder it feeds is entirely gameplay state, and a
/// widget that re-derived it would be the second source of truth §6 forbids.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Blip {
    /// The object this blip stands for. The draw LIST never reads it; the
    /// draw's **hit test** does — `gmRadarUI::DrawObjects` latches the nearest
    /// blip to the cursor into `m_iidObjectUnderMouse`
    /// ([`crate::draw::radar_object_under_mouse`]), which is both
    /// `framework.md` §3.19.8's second runtime tooltip and the id a click on
    /// the radar SELECTS (`panels.md` §6.9.7). Neither could be answered
    /// without running the same projection twice if the identity were dropped
    /// here.
    pub gid: u32,
    pub dx: f32,
    pub dy: f32,
    /// Packed ARGB, same convention as text colours.
    pub color: u32,
    /// Which primitive draws it (§6.9.2's shape ladder).
    pub shape: BlipShape,
    /// `object id == ACCWeenieObject::selectedID` — `DrawBlip` then calls
    /// `DrawSelected` on top, in this blip's own already-dimmed colour.
    pub selected: bool,
}

/// What the radar element draws (`panels.md` §6.9.2/§6.9.3). `Some` is what
/// makes an element a radar at all: `gmRadarUI::DrawChildren` runs the
/// ordinary child pass, then the blips, then the player's own centre marker —
/// and the marker draws whether or not there are any blips (it is in
/// `DrawChildren`, not `DrawBlip`, which is also why `m_bRadarBlank` — the
/// caller sending an empty list — never suppresses it).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct RadarView {
    pub blips: Vec<Blip>,
}

/// The layers `IconData::RenderIcons` composites around an item's icon
/// (`widgets.md` §4.2), each an ICON/RenderSurface DID, drawn back to front:
/// the ITEM_TYPE default underlay (the `UIIconBackgrounds` mapper row —
/// [`icon_background_enum`]), the wire's custom underlay
/// (`PublicWeenieDesc._iconUnderlay`), the icon itself, then the wire's
/// custom overlay (`_iconOverlay`). The type underlay is what gives every
/// retail cell its recessed, type-coloured backing under the icon.
///
/// `effect` is the `UIEffectIcons` row the item's `effects` bitfield selects
/// (`LowestSetBit(effects)+1`, row 0x21 Default when none — solid black):
/// `RenderIcons` REPLACES the icon composite's pure-white (1,1,1,1) pixels
/// with that texture's, pixel for pixel. Retail icon art carries a 1-px
/// opaque-white outline for exactly this: a plain item draws it black, a
/// fire/frost/… item in the effect's colour. Drawn as-is, the outline is
/// white — the §4.2 composite is not optional.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct IconLayers {
    pub type_underlay: Option<u32>,
    pub underlay: Option<u32>,
    pub overlay: Option<u32>,
    pub effect: Option<u32>,
}

/// The layers `ClientMagicSystem::CompositeSpellIcon` (`widgets.md` §4.13)
/// lays around a SPELL's own `_iconID` on its cached 32×32 surface. This is
/// a different composite from [`IconLayers`] — a different set of sources in
/// a different order — and every place a spell is drawn (the effects-bar
/// rows, spellbook cells, spell quickslots) goes through it:
///
/// 1. `background` — `UISpellBackgrounds` (map 0x10000006) row =
///    `GetPowerLevelOfPowerComponent()`, the SCARAB TIER of the spell's
///    power component (not its school). Blit_Normal and **opaque**, so it
///    also clears the surface.
/// 2. the spell's own icon, Blit_4Alpha (null-guarded).
/// 3. `ring` — `UISpellOverlays` (map 0x10000007) row 1 `Reversed` when
///    `SpellIndex::Reversed` is set, else row 2 `NonReversed`, applied as
///    `ReplaceColor((1,1,1,1), src)`: wherever the composite so far is pure
///    white, take the ring's pixel. Retail spell art carries a white
///    outline for exactly this — drawn without it, every spell icon wears a
///    white rim.
/// 4. `target` — `UISpellOverlays` row 4 `TargetFellowship` when
///    `SpellIndex::FellowshipSpell`, else row 3 `TargetSelf` when
///    `SpellIndex::SelfTargeted`, else nothing. Blit_4Alpha.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SpellIconLayers {
    pub background: Option<u32>,
    pub ring: Option<u32>,
    pub target: Option<u32>,
}

/// WHICH composite an icon is drawn by — there are exactly three in the
/// client, and no icon is drawn outside them: `IconData::RenderIcons`
/// (`widgets.md` §4.2) for a weenie object's icon and
/// `ClientMagicSystem::CompositeSpellIcon` (§4.13) for a spell's, and
/// `CompositeSpellComponentIcon` (`panels.md` §6.4.3.2) for a component row's. Making
/// this a sum type rather than an optional bundle is what keeps the choice
/// at every icon site a compile-time one — a panel cannot quietly draw a
/// bare surface and get the white outline back.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IconComposite {
    /// §4.2 — an object's icon over its type/wire layers.
    Item(IconLayers),
    /// §4.13 — a spell's icon on its scarab plate.
    Spell(SpellIconLayers),
    /// `ClientMagicSystem::CompositeSpellComponentIcon` (`panels.md` §6.4.3.2): the
    /// component table's `_iconID` copied onto a 32×32 surface, every pure-white pixel
    /// made opaque black — the components panel's row icon (item CP2).
    SpellComponent,
    /// `gmCGAppearancePage::DoColorSpots` (`ui/frontend.md` §6.10.1): the `ColorBullet` picture with
    /// `SurfaceWindow::ReplaceColor(black → rgb)` — §3.2.2's exact-match swap, every opaque-black
    /// pixel becomes the wheel colour (packed `0xRRGGBB`). Item CG2.
    ColorSwatch(u32),
    /// `DoGradDisk(no plug)` (§6.10.1): the `ColorRing` picture `BlitAndColor`ed by the current
    /// swatch colour under `Blit_Multiply` — every pixel's rgb × the colour, alpha kept. Item CG2.
    ColorRing(u32),
    /// `Blit(Blit_Normal, 1.0)` of the picture onto a surface its own size: a verbatim dword
    /// copy, alpha included — `DoColorSpots`' `ColorEmpty` arm and `DoGradDisk`'s plug arm
    /// (`ui/frontend.md` §6.10.1's destination table, A·R364). Item CG7.
    Picture,
}

impl Default for IconComposite {
    fn default() -> Self {
        IconComposite::Item(IconLayers::default())
    }
}

impl IconComposite {
    /// **Item UM1** — the RenderSurface DIDs a composite over `surface` is made from: §4.2's
    /// five sources (type underlay, underlay, the icon, overlay, effect), §4.13's four
    /// (background, the icon, ring, target), else the one picture.
    pub fn sources(&self, surface: u32) -> Vec<u32> {
        match self {
            IconComposite::Item(l) => [
                l.type_underlay,
                l.underlay,
                Some(surface),
                l.overlay,
                l.effect,
            ]
            .into_iter()
            .flatten()
            .collect(),
            IconComposite::Spell(l) => [l.background, Some(surface), l.ring, l.target]
                .into_iter()
                .flatten()
                .collect(),
            IconComposite::SpellComponent
            | IconComposite::ColorSwatch(_)
            | IconComposite::ColorRing(_)
            | IconComposite::Picture => vec![surface],
        }
    }

    /// **Item SP3** — the blit a FILLED ItemList cell's icon meets its cell with
    /// (`widgets.md` §4.2 "Cell states"): the object's pre-composited icon
    /// (`ACCWeenieObject::GetIcon`) is **Blit_Normal**; a spell cell uses the spell
    /// icon with **Blit_3Alpha** and the composited spell-icon path — a CUTOUT whose
    /// alpha-0 texels the 3Alpha pass skips, so the cell's backing shows there (§4.13).
    pub fn cell_blit(&self) -> IconBlit {
        match self {
            IconComposite::Spell(_) => IconBlit::ThreeAlpha,
            _ => IconBlit::Normal,
        }
    }
}

impl From<IconLayers> for IconComposite {
    fn from(l: IconLayers) -> Self {
        IconComposite::Item(l)
    }
}

impl From<SpellIconLayers> for IconComposite {
    fn from(l: SpellIconLayers) -> Self {
        IconComposite::Spell(l)
    }
}

/// `widgets.md` §4.2: the `UIIconBackgrounds` (map 0x10000004) row an item
/// type selects — `LowestSetBit(itemType) + 1`, or row 0x21 "Default" when
/// the type has no bit. `TYPE_CONTAINER` (0x200, bit 9) → row 0xA
/// "Container".
pub fn icon_background_enum(item_type: u32) -> u32 {
    if item_type == 0 {
        0x21
    } else {
        item_type.trailing_zeros() + 1
    }
}

/// `widgets.md` §4.2: the `UIEffectIcons` (map 0x10000005) row an item's
/// `effects` bitfield selects — the same `LowestSetBit + 1` / 0x21 Default
/// rule as the backgrounds map.
pub fn icon_effect_enum(effects: u32) -> u32 {
    icon_background_enum(effects)
}

/// An ItemList's cells as its `UIElement_UIItem`s last wrote them (`widgets.md` §4.2.1,
/// A·R296; item DD1): what each cell displays, its text line, its drag-accept state, and
/// the object (or spell) it stands for — the id `ItemAttributesChanged` matches.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ItemCells {
    pub cells: Vec<GridCell>,
    pub texts: Vec<Option<String>>,
    pub accept: Vec<u32>,
    pub idents: Vec<Option<u32>>,
}

/// One cell of an item-icon grid (retail's backpack / pack view): the icon
/// surface DID to blit, the cell's `m_quantity` badge, and whether the cell
/// is the SELECTED one (`widgets.md` §4.2's `m_elem_Icon_Selected`
/// 0x10000342 — the cutout frame over the icon). All read fresh at draw
/// time — the widget stores nothing.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct GridCell {
    pub icon: Option<u32>,
    /// `UIElement_UIItem::m_quantity` (`widgets.md` §4.2's SHOW rule, A·R4)
    /// — **not** a stack size. The field's ctor default is −1 (hidden) and
    /// its ONE writer in the whole client is the vendor panel's
    /// `UpdateQuantityOverlay`, which sets it on the SELECTED merchant row
    /// to that stock row's `amount`, with `amount < 1` back to hidden. So
    /// `None` here is retail's −1, and the pack view, paperdoll, hotbar,
    /// trade, ground containers and the split strip all leave it `None`: a
    /// stack of 1,000 arrows in a pack draws NO count. Numbers visible on
    /// retail pack icons are the item's own under/overlay ART, composited by
    /// [`IconLayers`] — suppressing this badge must never suppress those.
    pub badge: Option<u32>,
    /// The §4.2 selection frame is drawn over this cell's icon.
    pub highlight: bool,
    /// `panels.md` §6.26.4: this cell is the container whose contents the
    /// list's child grid is currently showing — `openItemID` projected onto
    /// the cells, and the only state the marker has. Never set outside a
    /// container list, whose cells are the only ones that author it.
    pub open: bool,
    /// `ui/panels.md` §6.7.4 item 4: the object's client-local `tradeState` is non-zero, so the
    /// cell shows its trade mark child `0x10000438`.
    pub trade: bool,
    /// The object's client-local `sellState` is non-zero (§6.7.4 item 4's sell half — the
    /// vendor's Selling basket, item VW2): the cell shows child `0x10000437`.
    pub sell: bool,
    /// **Item LK1** — `UpdateCooldownDisplay`'s bucket (`widgets.md` §4.2.1 (d)): 0 off cooldown,
    /// else 1…9 (pie k) or ≥ 10 (pie 100) — as the cell's last heartbeat left it.
    pub cooldown: u8,
    /// The icon's composite layers (`widgets.md` §4.2's `GetIcon` folds them
    /// into the drawn icon).
    pub layers: IconComposite,
    /// The 0-based shortcut slot this cell stands for (`widgets.md` §4.2
    /// `m_elem_Icon_ShortcutNum`): a FILLED cell draws the small digit badge
    /// `UI_ItemList_ShortcutOverlayArray[i]` over its icon (the item is on
    /// hotbar slot i), an EMPTY one the `_Empty` variant (the hotbar's own
    /// vacant slot, the big digit). `None` = no badge.
    pub shortcut: Option<u32>,
    /// `ACCWeenieObject::SetShortcutNum`'s `ghosted` flag, kept on the OBJECT
    /// (`ui/panels.md` §6.22.6.1): the digit draws from the `_Ghosted` array.
    pub shortcut_ghosted: bool,
    /// `widgets.md` §4.2's per-pack **capacity** bar and its **structure**
    /// twin (A·R46 — board defect 50): the meter position 0..1, or `None`
    /// where the show rule hides the bar. Build them with [`capacity_bar`] /
    /// [`structure_bar`] rather than dividing by hand — the two gates that
    /// surprise a reader are the ratio-exactly-0 arm (an EMPTY pack shows
    /// nothing) and the ratio-exactly-1 arm on the twin (an UNDAMAGED item
    /// shows nothing), and neither bar authors `hide`, so a client that gets
    /// them wrong draws both bars on every filled cell.
    pub capacity: Option<f32>,
    pub structure: Option<f32>,
    /// `ACCWeenieObject`'s waiting flag (`+0x70`), copied into the cell by `UIItem_Update`
    /// (`ui/panels.md` §6.20.8, A·R342, item GS3): the cell's `m_elem_Icon_Ghosted`
    /// `0x10000349` is shown — every cell showing the object ghosts together.
    pub waiting: bool,
}

/// `UIElement_UIItem::UpdateCapacityDisplay` (`widgets.md` §4.2, A·R46): the
/// per-pack capacity bar's position, or `None` for every gate that hides it.
///
/// It measures the **item COUNT** against the pack's own `_itemsCapacity` —
/// not burden, not encumbrance, and **not** the contained-CONTAINERS list, so
/// a backpack holding only side packs reads zero here. The four gates are: no
/// bound weenie, `is_container` false, `_itemsCapacity < 1`, **and a ratio of
/// exactly 0.0** — the zero test happens before anything is shown, which is
/// why an empty pack draws no bar at all.
pub fn capacity_bar(is_container: bool, items: u32, items_capacity: u32) -> Option<f32> {
    if !is_container || items_capacity < 1 {
        return None;
    }
    let p = (items as f32 / items_capacity as f32).clamp(0.0, 1.0);
    (p != 0.0).then_some(p)
}

/// The structure twin `0x10000348` (`widgets.md` §4.2): `_structure /
/// _maxStructure`, hidden when `_maxStructure` is 0 and hidden again when the
/// ratio is exactly **1.0** — an undamaged item shows nothing, where the
/// capacity bar hides at exactly 0.0.
pub fn structure_bar(structure: u32, max_structure: u32) -> Option<f32> {
    if max_structure == 0 {
        return None;
    }
    let p = (structure as f32 / max_structure as f32).clamp(0.0, 1.0);
    (p != 1.0).then_some(p)
}

/// A meter's current/max pair, read fresh on every draw — or, for a meter whose
/// level the spec states as a float fraction (the XP meter, `types/character.md`'s
/// meter row), that fraction itself, so the draw is not quantised to a pair (item SD1).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MeterValue {
    pub current: u32,
    pub max: u32,
    /// The stated fraction, when the source is a float rather than a pair.
    pub exact: Option<f32>,
}

impl MeterValue {
    /// A current/max pair.
    pub fn new(current: u32, max: u32) -> MeterValue {
        MeterValue {
            current,
            max,
            exact: None,
        }
    }

    /// A float fraction as the spec states it, drawn as is.
    pub fn of_fraction(f: f32) -> MeterValue {
        MeterValue {
            current: 0,
            max: 0,
            exact: Some(f),
        }
    }

    /// The fill fraction a meter draws; a zero max draws empty rather than
    /// dividing by zero (a meter with no range shows nothing).
    pub fn fraction(&self) -> f32 {
        if let Some(f) = self.exact {
            return f;
        }
        if self.max == 0 {
            0.0
        } else {
            self.current as f32 / self.max as f32
        }
    }
}

/// A draw-time scope for element ids that repeat inside one panel: the
/// rows a ListBox clones from its entry template (`widgets.md` §4.3 — every
/// clone carries the template's child ids), and the fields a layout
/// instances twice (the allegiance panel's monarch and patron blocks share
/// the `XP Produced` value id). `host` is the scoping element's id (the
/// list, the field), `index` the row's position under it (0 for a field).
/// Retail scopes `GetChildRecursive` to the same subtree (`panels.md` §7).
///
/// `outer` is the id of the nearest ENCLOSING declared scope host (0 when
/// there is none): a layout instanced twice by base reference (the two
/// §6.15 effects windows share every body id, ListBox and row template
/// included) is told apart by the window root the rows sit under.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Scope {
    pub host: u32,
    pub index: usize,
    pub outer: u32,
}

impl Scope {
    /// A scope with no enclosing host.
    pub fn new(host: u32, index: usize) -> Scope {
        Scope {
            host,
            index,
            outer: 0,
        }
    }
}

/// How a bound icon's composite meets its region (`widgets.md` §3.2's
/// table): `UIItem_SetIcon`'s weenie icon is Blit_Normal; every code-set
/// icon that goes through `SetBlitMode(1)` (examine, spell, effect rows) is
/// Blit_3Alpha; and §4.6's stat-row icon is `SetImageByDID(iconDID, 3)` —
/// a LAYOUT-vocabulary draw-mode word, which A·R10 translates to
/// **Blit_4Alpha**, the over-composite that accumulates destination alpha.
/// The distinction is not cosmetic on a HUD canvas that is later blended
/// over the world: 3Alpha keeps the destination's alpha, so an opaque icon
/// laid on a translucent panel would inherit the panel's translucency.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum IconBlit {
    #[default]
    Normal,
    ThreeAlpha,
    FourAlpha,
}

impl IconBlit {
    /// `UIRegion::SetImageByDID`'s translation of a layout draw-mode word into the region's
    /// `m_eBlitMode` (`widgets.md` §3.2, A·R10): 2 → Blit_3Alpha, 3 → Blit_4Alpha, anything
    /// else → Blit_Normal (also the constructor's mode, §3.2's table, A·R250).
    pub fn from_draw_mode(word: u32) -> IconBlit {
        match word {
            2 => IconBlit::ThreeAlpha,
            3 => IconBlit::FourAlpha,
            _ => IconBlit::Normal,
        }
    }
}

/// A picture code built off-screen and made a region's ONE image — `UIRegion::ClearImage`
/// then `UIRegion::SetImage(new Graphic on that surface)` (`ui/frontend.md` §6.10.1's
/// destination table, A·R364). It REPLACES the authored image (never a second layer), and it
/// writes the image only: the region keeps the `m_eBlitMode` its authored media set, so it
/// draws under that mode ([`IconBlit::from_draw_mode`] of the authored word). Written only by
/// [`crate::tree::UiManager::set_region_image`]. Item CG7.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RegionImage {
    /// The source picture (DB type `0x06`).
    pub surface: u32,
    /// What was done to it on the off-screen surface.
    pub layers: IconComposite,
}

/// A scoped bound icon — see [`Bindings::icon_in`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BoundIcon {
    pub surface: u32,
    pub layers: IconComposite,
    pub blit: IconBlit,
}

/// One run of a Text element's content with its own
/// `UICore_Text_font_colors` INDEX (`widgets.md` §4.5's indexed-colour law:
/// `SetTextWithFont(str, fontIdx, colorIdx)` renders with the indexed array
/// entries, and the canonical array is `[normal, green, red]`).
///
/// `types/appraisal.md` §3.14 is the caller that needs it: every line of the
/// examination window's item panel is appended through
/// `AddItemInfo(text, colour, single_newline)` →
/// `AppendTextWithFont(str, font = 0, colour)`, where **`colour` is that
/// index, not a colour** (§3.14.1 / §4.18) — 0 unenchanted, 1 the
/// enchantment bitfield's high half set, 2 the low half alone. A Text whose
/// binding answers [`Bindings::text_indexed`] is drawn run by run against the
/// element's own resolved array; an index the array does not carry falls back
/// to the element's scalar colour.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TextSpan {
    pub text: String,
    /// The `UICore_Text_font_colors` index (NOT a packed colour).
    pub color: u32,
    /// A packed colour the glyphs took when they were made, in place of the run
    /// colour — a `Tell` tag's glyphs take the element's tag colour (`ui/chat.md`
    /// §5.1.1). It leaves the running colour where the index put it.
    pub ink: Option<u32>,
}

impl TextSpan {
    pub fn new(text: impl Into<String>, color: u32) -> TextSpan {
        TextSpan {
            text: text.into(),
            color,
            ink: None,
        }
    }

    /// A span whose glyphs carry `ink` (`ui/chat.md` §5.1.1's tagged glyphs).
    pub fn inked(text: impl Into<String>, color: u32, ink: u32) -> TextSpan {
        TextSpan {
            text: text.into(),
            color,
            ink: Some(ink),
        }
    }
}

/// The read-through source. Keys are element ids — the same ids
/// `panels.md` §6's widget tables bind (0x100000E6 = the health meter, …).
pub trait Bindings {
    /// The value behind a Meter element, or `None` (draws empty).
    fn meter(&self, element_id: u32) -> Option<MeterValue>;
    /// The fill colour a Meter element draws (packed 0xRRGGBB), or `None`
    /// to leave the caller its default. Retail's meter fill colour is the
    /// fill child's pre-tinted bar surface; the three vitals are the
    /// classic red/yellow/blue, so a live HUD supplies them per element
    /// while the placeholder gates keep the single default.
    fn meter_color(&self, _element_id: u32) -> Option<u32> {
        None
    }
    /// The text behind a Text/Field element, or `None` (falls back to the
    /// element's own `UICore_Text_entry` property).
    fn text(&self, element_id: u32) -> Option<String>;
    /// The text behind a Text element as coloured RUNS — see [`TextSpan`].
    /// `None` (the default) means the element takes [`Bindings::text`] and its
    /// own single style; a `Some` answer WINS over `text` for that element.
    fn text_indexed(&self, _element_id: u32) -> Option<Vec<TextSpan>> {
        None
    }
    /// The radar view for a procedural radar element (`panels.md` §6.9 —
    /// the radar's contract is properties, not children). `None` — the
    /// default — means this element is not a radar and draws nothing;
    /// `Some` with an empty blip list still draws the centre marker.
    fn radar(&self, _element_id: u32) -> Option<RadarView> {
        None
    }
    /// A bound icon (RenderSurface DID) drawn at the element's rect —
    /// the item-slot/paperdoll case where the shown image is state, not
    /// layout media. `None` draws nothing.
    fn icon(&self, _element_id: u32) -> Option<u32> {
        None
    }
    /// The bound icon's composite layers — see [`IconComposite`].
    fn icon_layers(&self, _element_id: u32) -> IconComposite {
        IconComposite::default()
    }
    /// A bound icon inside a [`Scope`] — a cloned row's icon slot (the
    /// §4.6 InfoRegion stat icon, the §6.15 effects row's spell icon). The
    /// walk asks this first for a scoped element and falls back to
    /// [`Bindings::icon`].
    fn icon_in(&self, _scope: Scope, _element_id: u32) -> Option<BoundIcon> {
        None
    }
    /// The shortcut slot a single-cell element stands for — see
    /// [`GridCell::shortcut`]. A hotbar slot answers its own index whether
    /// or not it holds an item; a paperdoll slot answers the index its
    /// covering item is bound to, if any.
    fn shortcut(&self, _element_id: u32) -> Option<u32> {
        None
    }
    /// The single-cell form of [`GridCell::shortcut_ghosted`] (§6.22.6.1).
    fn shortcut_ghosted(&self, _element_id: u32) -> bool {
        false
    }
    /// The rows behind a ListBox/ItemList element, one display line each,
    /// in the order the owning panel's spec pins (e.g. the §6.2 attribute
    /// order 1,2,4,3,5,6). Empty means the list draws nothing.
    fn rows(&self, _element_id: u32) -> Vec<String> {
        Vec::new()
    }
    /// The item cells behind an icon-grid element (retail's backpack pack
    /// view), in slot order. A non-empty result makes the element draw as an
    /// icon grid (icons + quantities) instead of text rows. Empty = not a
    /// grid.
    fn grid(&self, _element_id: u32) -> Vec<GridCell> {
        Vec::new()
    }
    /// `UIElement_UIItem::SetDragAcceptState` (`panels.md` §6.20.2): the
    /// drag-accept state one cell of an item element is showing while a drag
    /// hovers it — `0x10000040` accept, `0x10000041` reject, `0x10000046`
    /// "into this container". 0 (or `0x1000003F`) is the neutral state every
    /// other cell is in, and it paints nothing.
    ///
    /// It is read per cell rather than held on the [`GridCell`] because the
    /// state is a property of the live gesture, not of the item: at most one
    /// cell in the whole HUD carries a non-neutral state at a time, and it
    /// changes on mouse-move rather than on any inventory event.
    /// The label line one cell of an ItemList draws (`widgets.md` §4.2's
    /// `m_elem_Text` 0x10000344) — the spellbook row's spell name, and
    /// nothing else in retail's HUD. It is asked per cell rather than carried
    /// on [`GridCell`] so that stays `Copy`.
    fn cell_text(&self, _element_id: u32, _cell: usize) -> Option<String> {
        None
    }
    fn drag_accept(&self, _element_id: u32, _cell: usize) -> u32 {
        0
    }
    /// The text behind an element inside a [`Scope`] — a cloned list row's
    /// name column, a twice-instanced field's value. The walk asks this
    /// first for any element under a scope and falls back to [`Bindings::text`],
    /// so a source answers here only for the ids that repeat.
    fn text_in(&self, _scope: Scope, _element_id: u32) -> Option<String> {
        None
    }
    /// [`Bindings::text_indexed`] inside a [`Scope`] — a cloned row's
    /// label/value column carrying its own colour index (`types/appraisal.md`
    /// §3.16's `AddLineToMiscInfo(label, value, colour)`, which writes both
    /// children through the same indexed `SetTextWithFont`).
    fn text_indexed_in(&self, _scope: Scope, _element_id: u32) -> Option<Vec<TextSpan>> {
        None
    }
    /// The STATE an element inside a scope shows (`widgets.md` §4.3's
    /// selection re-styling, a row's Online/Offline state variants): the
    /// walk enters it in place of the element's own current state. `None`
    /// keeps the element's own.
    fn state_in(&self, _scope: Scope, _element_id: u32) -> Option<u32> {
        None
    }
    /// A Meter inside a scope (the fellowship rows' vitals shares).
    fn meter_in(&self, _scope: Scope, _element_id: u32) -> Option<MeterValue> {
        None
    }
    /// `SetVisible(0)` on an element inside a scope — the walk skips it and its
    /// whole subtree, exactly as the element's own `visible` flag does.
    ///
    /// Retail's panels hide as readily as they re-text, and the two are not
    /// interchangeable: `panels.md` §6.5 has `gmAllegianceUI` hide the XP sub-field
    /// `0x10000490` outright for a **separate** monarch (*"a separate monarch shows no
    /// XP row at all"*) and hide the vassal row's authored *"(Offline)"* child
    /// `0x100004AA` with `SetVisible(!IsLoggedIn)`. Blanking the text instead leaves
    /// the caption and the box behind, which is a different panel.
    ///
    /// Default: nothing is hidden, so a panel that does not answer is unaffected.
    fn hidden_in(&self, _scope: Scope, _element_id: u32) -> bool {
        false
    }
    /// Is the object a SINGLE-cell item element shows the selected one
    /// (`widgets.md` §4.2: `m_elem_Icon_Selected` 0x10000342 is "toggled by
    /// SetVisible" from the object's selected state)? The grid path carries
    /// the same bit per cell in [`GridCell::highlight`]; this answers for a
    /// paperdoll slot, a hotbar well, or the top-pack cell, which have no
    /// grid. Default: nothing is selected.
    fn selected(&self, _element_id: u32) -> bool {
        false
    }
    /// §4.2's capacity/structure bars for a SINGLE-cell item element (a
    /// paperdoll slot, a hotbar well, the backpack column's top-pack cell) —
    /// `(capacity, structure)`, each as [`capacity_bar`] / [`structure_bar`]
    /// answer for the object that cell shows. The grid path carries the same
    /// pair per cell in [`GridCell`]; this is the no-grid case.
    fn cell_bars(&self, _element_id: u32) -> (Option<f32>, Option<f32>) {
        (None, None)
    }
    /// `panels.md` §6.26.4 for a SINGLE-cell item element (the backpack
    /// column's top-pack cell): does this cell's object equal the container
    /// its list's child grid is currently showing? The grid path carries the
    /// same answer per cell in [`GridCell::open`].
    /// The object (or spell) an ItemList's `cell` stands for — `UIElement_UIItem::itemID`,
    /// which `ItemAttributesChanged` matches (`widgets.md` §4.2.1). Read by the writer, never
    /// by the draw walk.
    fn cell_ident(&self, _element_id: u32, _cell: usize) -> Option<u32> {
        None
    }
    fn open_container(&self, _element_id: u32) -> bool {
        false
    }
}

/// No bindings: every widget falls back to its DAT-side content.
pub struct NoBindings;

impl Bindings for NoBindings {
    fn meter(&self, _: u32) -> Option<MeterValue> {
        None
    }
    fn text(&self, _: u32) -> Option<String> {
        None
    }
}

impl Bindings for &dyn Bindings {
    fn meter(&self, id: u32) -> Option<MeterValue> {
        (**self).meter(id)
    }
    fn meter_color(&self, id: u32) -> Option<u32> {
        (**self).meter_color(id)
    }
    fn text(&self, id: u32) -> Option<String> {
        (**self).text(id)
    }
    fn text_indexed(&self, id: u32) -> Option<Vec<TextSpan>> {
        (**self).text_indexed(id)
    }
    fn radar(&self, id: u32) -> Option<RadarView> {
        (**self).radar(id)
    }
    fn icon(&self, id: u32) -> Option<u32> {
        (**self).icon(id)
    }
    fn icon_layers(&self, id: u32) -> IconComposite {
        (**self).icon_layers(id)
    }
    fn icon_in(&self, scope: Scope, id: u32) -> Option<BoundIcon> {
        (**self).icon_in(scope, id)
    }
    fn shortcut(&self, id: u32) -> Option<u32> {
        (**self).shortcut(id)
    }
    fn shortcut_ghosted(&self, id: u32) -> bool {
        (**self).shortcut_ghosted(id)
    }
    fn rows(&self, id: u32) -> Vec<String> {
        (**self).rows(id)
    }
    fn grid(&self, id: u32) -> Vec<GridCell> {
        (**self).grid(id)
    }
    fn text_in(&self, scope: Scope, id: u32) -> Option<String> {
        (**self).text_in(scope, id)
    }
    fn text_indexed_in(&self, scope: Scope, id: u32) -> Option<Vec<TextSpan>> {
        (**self).text_indexed_in(scope, id)
    }
    fn state_in(&self, scope: Scope, id: u32) -> Option<u32> {
        (**self).state_in(scope, id)
    }
    fn hidden_in(&self, scope: Scope, id: u32) -> bool {
        (**self).hidden_in(scope, id)
    }
    fn meter_in(&self, scope: Scope, id: u32) -> Option<MeterValue> {
        (**self).meter_in(scope, id)
    }
    fn selected(&self, id: u32) -> bool {
        (**self).selected(id)
    }
    fn cell_text(&self, id: u32, cell: usize) -> Option<String> {
        (**self).cell_text(id, cell)
    }
    fn drag_accept(&self, id: u32, cell: usize) -> u32 {
        (**self).drag_accept(id, cell)
    }
    fn cell_bars(&self, id: u32) -> (Option<f32>, Option<f32>) {
        (**self).cell_bars(id)
    }
    fn open_container(&self, id: u32) -> bool {
        (**self).open_container(id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn icon_background_row_is_lowest_bit_plus_one_or_default() {
        // §4.2: TYPE_CONTAINER 0x200 → row 0xA "Container".
        assert_eq!(icon_background_enum(0x200), 0xA);
        assert_eq!(icon_background_enum(0x1), 1);
        // A multi-bit type takes its LOWEST bit.
        assert_eq!(icon_background_enum(0x1 | 0x200), 1);
        // No type → row 0x21 "Default".
        assert_eq!(icon_background_enum(0), 0x21);
    }

    /// `widgets.md` §4.2's capacity bar (A·R46 — board defect 50). The gate
    /// that surprises a reader is the last one: a ratio of exactly 0 hides
    /// the bar, so an EMPTY pack draws nothing at all.
    #[test]
    fn the_capacity_bar_measures_items_over_capacity_and_hides_when_empty() {
        assert_eq!(capacity_bar(true, 16, 24), Some(16.0 / 24.0));
        assert_eq!(capacity_bar(true, 24, 24), Some(1.0), "a full pack is full");
        assert_eq!(
            capacity_bar(true, 0, 24),
            None,
            "an EMPTY pack shows nothing"
        );
        assert_eq!(capacity_bar(false, 3, 24), None, "not a container");
        assert_eq!(capacity_bar(true, 3, 0), None, "_itemsCapacity < 1");
        // Over-full clamps rather than overflowing the meter.
        assert_eq!(capacity_bar(true, 30, 24), Some(1.0));
    }

    /// The structure twin on the same pixels: hidden with no `_maxStructure`
    /// and hidden again at exactly 1.0, so only a DAMAGED item wears one —
    /// the mirror of the capacity bar's zero rule. A client that implements
    /// one rule and not the other puts a capacity bar on a damaged sword.
    #[test]
    fn the_structure_twin_hides_on_an_undamaged_item() {
        assert_eq!(structure_bar(60, 100), Some(0.6));
        assert_eq!(structure_bar(100, 100), None, "undamaged shows nothing");
        assert_eq!(structure_bar(0, 100), Some(0.0), "destroyed still shows");
        assert_eq!(structure_bar(5, 0), None, "no _maxStructure");
    }

    #[test]
    fn fraction_handles_zero_max() {
        assert_eq!(MeterValue::new(5, 0).fraction(), 0.0);
        assert_eq!(MeterValue::new(3, 4).fraction(), 0.75);
    }
}

//! The composed HUD: `UiEnv`, the classic_gameplay tree's composition and tooltips, launched
//! windows and placements, dialogs, the panel pages' presses (stat rows, spellbook, fellowship,
//! effects), the chat entry and the `--place` harness (moved out of `acre.rs` at the
//! 2026-09-10 split, see [`super`]).

use crate::panels as bind;
use crate::panels::launched::{self};
use crate::panels::{resolve_cell_chrome, ShortcutProps};
use crate::play::app::App;
use crate::play::doll::{
    CREATURE_TYPE_ENUM_MAPPER, EMAPPER_ROW_CHARACTER_TITLE, GENDER_ENUM_MAPPER,
    HERITAGE_ENUM_MAPPER, STRINGTABLE_ROW_CHARACTER_TITLE,
};
use crate::play::frontend::STRINGTABLE_ROW_PREGAME;
use crate::play::input::{PendingUse, EXITGAME_ACTION};
use crate::play::inventory::DRAG_ICON_ROOT;
use crate::play::net::{SocialSync, PROPERTY_INT_CARRY_AUGS, PROPERTY_INT_ENCUMBRANCE};
use crate::play::uitick::ClientListener;
use ac_dat::didmapper::{
    EnumIdMap, MAP_UIASSET, MAP_UI_ATTRIBUTE2ND_ICONS, MAP_UI_ATTRIBUTE_ICONS, MAP_UI_EFFECT_ICONS,
    MAP_UI_ICON_BACKGROUNDS, MAP_UI_SPELL_BACKGROUNDS, MAP_UI_SPELL_OVERLAYS,
    MAP_UI_VIVID_INDICATORS, MAP_WCLASSID, UIASSET_PLAYER_ICON, WCLASSID_COINSTACK,
};
use ac_dat::enummapper::{
    EnumMapper, EnumMapperChain, INPUT_ACTIONS, INPUT_ACTIONS_BASE, INPUT_MAPS, INPUT_MAPS_BASE,
};
use ac_dat::keymap::{ActionMapRecord, KeymapRecord, ACTION_MAP, DEFAULT_MAP, GM_DEFAULT_MAP};
use ac_dat::stringtable::{LanguageInfo, NumberFormat};
use ac_dat::texture::{DecodedImage, Palette, RenderSurface};
use ac_dat::uilayout::BaseProperty;
use ac_dat::uilayout::{MasterProperty, PropValue};
use ac_dat::Container;
use ac_inventory::place;
use ac_object::module::{
    engine_property as ep, ArchiveEntry, ArchiveValue, PlayerModule, PropertyArchive,
    PropertyArchiveBody, StringInfo,
};
use ac_types::DataId;
use ac_ui::binding::IconLayers;
use ac_ui::cursor::CursorImage;
use ac_ui::draw::{
    build_draw_list, compose_with, CellChrome, DrawCtx, Rect, StringTables, TextProps,
};
use ac_ui::input::{self, InputProps, Notice};
use ac_ui::keymap::MasterInputMap;
use ac_ui::panels;
use ac_ui::resolve::LayoutSet;
use ac_ui::text::FontAtlas;
use ac_ui::toggles::{DockedRegion, Flip, ToggleRegistry};
use ac_ui::tree::{UiManager, WidgetProps, STATE_GHOSTED};
use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;

/// `gmUIElement_PortalStormIndicator`'s lapse: the lamp ghosts this long after the last positive
/// `PortalStormLevel` (`panels.md` §6.12, `physics/frame.md`'s "the storm warning lasts 120.0 s").
pub const PORTAL_STORM_WARNING_LASTS: f64 = 120.0;

/// Master-map row 1 = EMAPPER, row 4 = STRINGTABLE (`didmapper.md` §3.3).
pub const MAP_EMAPPER: u32 = 0x1;
/// Master-map row 2 → UNIQUEDB `0x25000002` (`ui/chat.md` §4.2 step 2).
pub const MAP_UNIQUEDB: u32 = 0x2;
/// UNIQUEDB row `UI_ChatFonts` → the chat font mapper `0x25000012` (`ui/chat.md` §4.2
/// step 2: `DBObj::GetByEnum(0x10000001, 2, 0x26)` — `0x26` is the DB type, not a row).
pub const UNIQUEDB_UI_CHAT_FONTS: u32 = 0x1000_0001;

pub const MAP_STRINGTABLE: u32 = 0x4;

// -------------------------------------------------------------------------------------
// HUD compose (the live twin of xtask's UiEnv)
// -------------------------------------------------------------------------------------

/// The classic_gameplay parent layout (`panels.md` §3/§5.1): enum
/// 0x10000006 -> layout 0x21000005, root element 0x10000495. The whole HUD
/// hangs off this ONE resolved tree, so every panel sits and sizes where
/// the DAT places it — no bin anchoring.
pub const GAMEPLAY_LAYOUT: u32 = 0x2100_0005;

pub const GAMEPLAY_ROOT: u32 = 0x1000_0495;

/// The two vitals floats the DAT leaves both visible (§5.1): the stacked
/// three-bar box (`gmFloatyVitalsUI`) — retail's default, top-centre — and the
/// side-by-side row (`gmFloatySideVitalsUI`). We show the STACKED one centred
/// and hide the side row.
pub const FLOATY_VITALS_STACKED: u32 = 0x1000_05FA;

pub const FLOATY_VITALS_SIDE: u32 = 0x1000_06D5;

/// The radar instance classic_gameplay embeds (`panels.md` §5.1's floaty slot;
/// the outer ref id wins, §3.4) — the element the blips, the coordinate readout
/// and the §6.9.5 compass ring all hang off.
pub const RADAR_ELEMENT: u32 = 0x1000_06D2;
/// `RADAR_UPDATE_INTERVAL` (`ui/panels.md` §6.9.1): the radar's `UseTime` step.
pub const RADAR_UPDATE_INTERVAL: f64 = 0.025;

/// The 3D-window subtree (`gmSmartBoxUI`, §5.1): the classic full-screen
/// viewport. The world PASS draws that region; its children other than the spew box
/// are hidden at build, and its eight resizebars (the gold frame) come back under
/// `set_lock_ui`'s lock law (`panels.md` §5.3.10). The gameplay root's own full-screen
/// image is never drawn (`widgets.md` §3.1, A·R404 — the root authors `0xCD` 0).
pub const SMARTBOX_3D: u32 = 0x1000_049A;

/// `framework.md` §3.19.11's "common one" — the tooltip root 110 of the 205
/// authors name, `max_height` 128, in layout `ac_ui::tooltip::LAYOUT`. The 3D
/// world tooltip's one direct start (`panels.md` §6.24 step 5, mid-drag only —
/// item TIPWORLD1) runs from code, so a root has to be named when the wrapper
/// authors none (it does: `0x10000395`, so this is the fallback); the four roots
/// differ only in `max_height` and (for one) font, so choosing among them
/// costs a wrap, not a layout.
pub const WORLD_TOOLTIP_ROOT: u32 = 0x1000_0395;

/// The docked content region (`classic_panel` float, §5.2): retail's ONE
/// main content window on the right. It hosts one panel at a time and is
/// hidden entirely when idle (the world shows through) — NOT a persistent
/// empty box. Inside it, tab container 0x10000180 holds one tab per panel.
pub const CONTENT_SHELL: u32 = 0x1000_05FF;

/// The draw-time scope hosts the HUD declares (`ac_ui::binding::Scope`):
/// the allegiance panel's twice-instanced fields and the two §6.15 effects
/// window roots (one body instanced twice by base reference).
/// (The effects hosts are the §5.2 TAB elements the docked region keys by
/// PanelID — the tree carries each launched window under its referencing
/// tab id, not the layout root's — so they are read off the tree at open.)
pub const HUD_SCOPES_STATIC: &[u32] = &[
    panels::allegiance::MONARCH_FIELD,
    panels::allegiance::PATRON_FIELD,
];

pub const TAB_CONTAINER: u32 = 0x1000_0180;

// The main tabs the HUD drives, each a base reference to its panel (§5.2).
pub const TAB_INVENTORY: u32 = 0x1000_018B; // gmInventoryUI

pub const TAB_WORLD: u32 = 0x1000_018C; // nested: map/house

pub const TAB_OPTIONS: u32 = 0x1000_018D; // nested: settings/gameplay/config/chat

pub const TAB_SKILLMGMT: u32 = 0x1000_018E; // "Character": attributes/skills/titles

pub const TAB_SOCIAL: u32 = 0x1000_018F; // nested: allegiance/fellowship/friends/squelch

pub const TAB_SPELLMGMT: u32 = 0x1000_0190; // nested: spellbook/components

// The nested sub-panels (the second-level gmPanelUI's Game children, §5.2),
// listed per panel in tab-header (left→right) order.
pub const SUB_ATTRIBUTES: u32 = 0x1000_022B; // gmAttributeUI

pub const SUB_SKILLS: u32 = 0x1000_022C; // gmSkillUI

pub const SUB_TITLES: u32 = 0x1000_0539; // gmCharacterTitleUI

pub const SUB_ALLEGIANCE: u32 = 0x1000_0291; // gmAllegianceUI

pub const SUB_FELLOWSHIP: u32 = 0x1000_0292; // gmFellowshipUI

pub const SUB_FRIENDS: u32 = 0x1000_0513; // gmFriendsUI

pub const SUB_SQUELCH: u32 = 0x1000_054A; // gmSquelchUI

pub const SUB_SPELLBOOK: u32 = 0x1000_02AC; // gmSpellbookUI

pub const SUB_COMPONENTS: u32 = 0x1000_02AD; // gmSpellComponentUI

pub const SUB_MAP: u32 = 0x1000_01F6; // gmMapUI (World tab default)

pub const SUB_HOUSE: u32 = 0x1000_01F7; // gmHouseUI

pub const SUB_OPT_SETTINGS: u32 = 0x1000_0211; // gmCharacterSettingsUI (Options default)

pub const SUB_OPT_GAMEPLAY: u32 = 0x1000_0212; // gmGameplayOptionsUI (Escape's target, §3.16.5)

pub const SUB_OPT_CONFIG: u32 = 0x1000_0213; // gmConfigUI

pub const SUB_OPT_CHAT: u32 = 0x1000_050C; // chat options (0x2100005C)

// `panels.md` §5.3: the window layer. Windows are keyed by `UI_Chat_WindowID`
// (read off the tree, never hard-coded); these are the few ids the close
// path names.
/// The floaty chat window's X (`panels.md` §5.3.4: close is hide).
pub const CHAT_CLOSE_BUTTON: u32 = 0x1000_052A;

/// The floaty examination window's X — the same title-bar button shape,
/// DAT-observed in classic_floatyexamination (not named by §5.3.4).
pub const EXAM_CLOSE_BUTTON: u32 = panels::examination::CLOSE;

/// `c_timeUpdateInterval` — `CPlayerModule::UseTime`'s save interval
/// (`messages-outbound.md` §3.20.2), a `double` read out of both retail images.
pub const MODULE_SAVE_INTERVAL: f64 = 480.0;

/// Which of `ui/panels.md` §6.2 / §6.2.3's entries a stat-page walk is (item RAISE1).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StatRefresh {
    /// `gmStatManagementUI::Update(CACQualities&)`: every row, then `UpdateSelection`.
    Update,
    /// `InfoRegion::OnQualityChanged` on the player's accepted quality update
    /// `(stat, property)`: the registered rows' `Update()` and their `0x10000004`;
    /// `UpdateSelection` only when `MessageIsFromSelectedElement` accepts a broadcast
    /// (§6.2.3's last arm; the per-panel compare is item RAISE2's).
    QualityChanged {
        stat: ac_object::enums::StatType,
        property: u32,
    },
}

/// `PlayerModule::LockUI` — `CharacterOptions2` bit (`enums.md` §11: 0x33
/// LockUI → options2 0x01000000): locking removes every grab area (§5.3.2).
pub const OPTIONS2_LOCK_UI: u32 = 0x0100_0000;
/// `PlayerOption` `0x33` LockUI — the WIRE ordinal the flip publishes on `0x0005`
/// (`types/enums.md` §9.4).
pub const PLAYER_OPTION_LOCK_UI: u32 = 0x33;
/// The radar's LockUI button (`panels.md` §6.9.7, (6,6) 27×27): its click is the
/// `SetLockUI(!LockUI())` arm, never a selection.
pub const LOCK_UI_BUTTON: u32 = 0x1000_0619;
/// `gmRadarUI::UpdateLockedStatus`'s two states for [`LOCK_UI_BUTTON`] (`panels.md` §5.3.8).
pub const RADAR_LOCKED_STATE: u32 = 0x1000_0063;
pub const RADAR_UNLOCKED_STATE: u32 = 0x1000_0064;

/// The elements `UpdateLockedStatus` touches, bound once off the built tree.
///
/// Retail's classes fetch their sixteen border children by id in `PostInit` (`panels.md`
/// §5.3.2 lists classic_floatypanel's; "every floaty layout authors the same pattern with its
/// own border set"). Here each window's live bar is paired with its locked twin as the DAT
/// authors them: a direct child Dragbar / Resizebar and the direct child, childless, `hide`-1
/// Field at the SAME box. Census of both halves over this DAT (item UC1): ten windows carry
/// the pattern, 8 bars and 8 twins each, every bar paired exactly once — classic_floatypanel's
/// pairs are §5.3.2's ids (0x1000065B ↔ 0x10000653 …). The four floaty chat windows
/// (`0x2100005B`) author no twin and are not paired.
/// [DERIVED — the twin of each bar is its same-box hidden Field; §5.3.2 lists the ids for
/// classic_floatypanel only, and the pairing reproduces exactly those.]
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LockChrome {
    /// (live bar, locked twin) for every floaty window.
    pub pairs: Vec<(usize, usize)>,
    /// The SmartBox's eight border / corner Resizebars.
    pub smartbox_borders: Vec<usize>,
    /// The radar's drag button (its one Dragbar) and its lock button.
    pub radar_drag: Option<usize>,
    pub radar_lock: Option<usize>,
}

impl LockChrome {
    pub fn bind(g: &UiManager, windows: &[(u32, usize)]) -> LockChrome {
        use ac_ui::tree::Widget;
        let is_bar = |i: usize| matches!(g.elements[i].widget, Widget::Dragbar | Widget::Resizebar);
        let mut out = LockChrome::default();
        for &(_, w) in windows {
            let kids = &g.elements[w].children;
            match g.elements[w].desc.element_id {
                SMARTBOX_3D => {
                    out.smartbox_borders = kids
                        .iter()
                        .copied()
                        .filter(|&i| g.elements[i].widget == Widget::Resizebar)
                        .collect();
                }
                RADAR_ELEMENT => {
                    out.radar_drag = kids
                        .iter()
                        .copied()
                        .find(|&i| g.elements[i].widget == Widget::Dragbar);
                    out.radar_lock = g.get_element(LOCK_UI_BUTTON);
                }
                _ => {
                    let mut used = Vec::new();
                    for &bar in kids.iter().filter(|&&i| is_bar(i)) {
                        let twin = kids.iter().copied().find(|&j| {
                            let e = &g.elements[j];
                            e.widget == Widget::Field
                                && !e.visible
                                && e.children.is_empty()
                                && e.rect == g.elements[bar].rect
                                && !used.contains(&j)
                        });
                        if let Some(t) = twin {
                            used.push(t);
                            out.pairs.push((bar, t));
                        }
                    }
                }
            }
        }
        out
    }
}

/// The indicator toolbar's logout button (`panels.md` §6.12): a plain Button
/// with NO click action — its click (element message 1) is
/// `CM_UI::SendNotice_EndCharacterSession(1)`.
pub const LOGOUT_BUTTON: u32 = 0x1000_00FA;

/// `ID_Client_EndCharacterSessionConfirm` — the logout ConfirmationDialog's
/// text (`panels.md` §6.19), a runtime-hashed key in the UI string table
/// (`framework.md` §4.2.1's `UICore_Dialog_text` 0xC5).
pub const END_SESSION_CONFIRM: &str = "ID_Client_EndCharacterSessionConfirm";

/// The four FLOATY chat windows' `UI_Chat_WindowID` values (`panels.md`
/// §5.3.1 / §5.4.7 step 3). The off-by-one is the whole trap: window *N*
/// carries title *N−1*, and its placement slot is array index *N−1*.
pub const CHAT_WINDOW_IDS: [u32; 4] = [2, 3, 4, 5];

/// The windows whose class writes and reads `Option_Placement_Visibility` `0x1000008A`
/// (`panels.md` §5.3.3, A·R403): the floaty chats 2–5, the floaty main chat 8, the toolbar
/// 10, the indicators 12 and the power bar 13. Every other window persists no visibility.
pub const VISIBILITY_WINDOW_IDS: [u32; 8] = [2, 3, 4, 5, 8, 10, 12, 13];

/// A Text's caret-law layout ([`UiEnv::text_layout`]): the glyph list the draw lays
/// out, the Text's screen box, its left / upper margins, its horizontal justification,
/// the text box's width, `viewH` (the box less both vertical margins) and the font's
/// `maxCharHeight`.
struct TextLayout {
    list: ac_ui::caret::GlyphList,
    rect: ac_ui::Rect,
    marg_l: i32,
    marg_u: i32,
    h_just: u32,
    box_w: i32,
    view_h: i32,
    max_h: i32,
    /// `m_bitField` bit `0x02` — §4.5.5's one-line arms (item CE2).
    one_line: bool,
    /// `m_margU + m_margD`: the paper is the glyph extent plus the margins (§4.5.5).
    marg_v: i32,
}

/// One chat window's log-side elements (`panels.md` §6.8.1), by tree index.
#[derive(Debug, Clone, Copy)]
pub struct ChatLogElements {
    pub log: usize,
    pub bar: Option<usize>,
    pub indicator: Option<usize>,
}

/// The MAIN chat window on the classic HUD (`panels.md` §5.3.1): classic_chat
/// lives inside classic_floatymainchat, window id **8**. Ids 1 and 8 are the
/// docked and floaty main window, and `/title` refuses both (§5.4.7 step 6) —
/// the main window has no title.
pub const MAIN_CHAT_WINDOW_ID: u32 = 8;

/// `gmFloatyChatUI`'s title Text, child `0x100004D9` of the shared floaty
/// chat layout `0x2100005B` (`panels.md` §5.3.3 / §5.4.7).
pub const CHAT_WINDOW_TITLE: u32 = 0x1000_04D9;

/// `widgets.md` §4.8.1's five authored scrollbar TRACK surfaces — the media
/// the bar element itself carries, one tile repeated down (or across) the box
/// by §3.2's `Graphic::Draw`. 55 of the interface set's 63 Scrollbar nodes
/// base on one of the five families; the other eight draw what they author,
/// and four of those author no track at all (which is retail-faithful).
pub const SCROLLBAR_TRACK_ART: [u32; 4] = [0x0600_4C5F, 0x0600_4C6F, 0x0600_4C7F, 0x0600_4D33];

/// `widgets.md` §4.2's capacity/structure bar TRACK art (the fills are
/// `0x06004D23` / `0x06004D25`). Both Meters sit on the same 5x30 pixels.
pub const CAPACITY_TRACK_ART: u32 = 0x0600_4D22;

pub const STRUCTURE_TRACK_ART: u32 = 0x0600_4D24;

/// A window's persisted placement (`panels.md` §5.3.3's `Option_Placement`):
/// the box and whether it is shown.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Placement {
    pub rect: Rect,
    pub visible: bool,
}

pub struct UiEnv {
    /// Item FT8: the one global-message table (`framework.md` §4.1), shared by every tree.
    pub global_table: ac_ui::globalmsg::SharedTable,
    pub portal: Container<ac_dat::container::DatFile>,
    /// The process's `SoundManager` while the pre-world screens own it (`audio/sound.md` §3.1:
    /// `Client::InitUI` runs before them). The front end creates it; the App takes it at world
    /// entry (`App::init_sound`) — item CG1.
    pub sound: Option<ac_audio::SoundManager>,
    pub mp: MasterProperty,
    pub strings: StringTables,
    /// STRING_STATE's number rules (`stringtable.md` §3.5) — grouping and
    /// separators for every `{VARIABLE}` a §6 text renders.
    pub number_format: NumberFormat,
    /// The STRING_STATE record itself — `NumToString`'s digit mill (`dat/stringmeta.md`
    /// §3.12) reads it whole. `None` = no `CLanguageInfo` loaded, and the mill prints "".
    pub language: Option<LanguageInfo>,
    /// **Item UM1** — the UI's RenderSurface records under the RENDERSURFACE `DBOCache`
    /// (`world/memory.md` §3.2 S1 / S12), linked by the elements that hold them
    /// ([`crate::play::uimedia`]).
    /// **Item UM3** — and the UI fonts: the FONT records and their A8 layers live in the same
    /// store's FONT and RENDERSURFACE caches (`world/memory.md` S12.1); no font table here.
    pub surfaces: crate::play::uimedia::UiMedia,
    /// The one persistent classic_gameplay tree the HUD draws off.
    pub gameplay: UiManager,
    pub gameplay_root: usize,
    /// **Item PP3** — `m_pPortalSpace` (`world/portalspace.md` §1): the portal Viewport
    /// `0x10000436`'s index, resolved once as `gmSmartBoxUI::PostInit`'s `GetChildRecursive`
    /// does. `None` when this tree does not instance it.
    pub portal_viewport: Option<usize>,
    /// ItemList element id → its cell chrome (size + empty-slot background,
    /// `widgets.md` §4.2), resolved from the ItemSlot layout at build time.
    pub cell_chrome: HashMap<u32, CellChrome>,
    /// The drag ghost's own cell size (`widgets.md` §4.2's `m_dragIcon` root
    /// 0x10000345), when the ItemSlot layout carries it.
    pub drag_ghost_cell: Option<(i32, i32)>,
    /// UIASSET row `PlayerIcon` (`didmapper.md` §3.4) — the backpack picture
    /// `RenderIcons` swaps in for THE player (`widgets.md` §4.2).
    pub player_icon: Option<u32>,
    /// The paperdoll's colour-keyed click map (`panels.md` §6.28.1), built once here —
    /// `CreateClickMap`'s one call site is `gmPaperDollUI::PostInit`.
    pub doll_click_map: Option<crate::panels::doll_pick::ClickMap>,
    /// WCLASSID row `COINSTACK` (`types/enums.md` §10.3.2) — the coin WCID that
    /// `ACCWeenieObject::IsCoinstack` compares `pwd._wcid` against, and so the
    /// gate on §6.18.1's `(of N)` arm. Retail seeds it once per process with
    /// `GetDIDByEnum(0x10000002, 0x0C)`, which is why this is read out of the
    /// DAT rather than written as 273: the coin id is exactly as data-driven as
    /// a skill name. `None` if the map is missing, which disables the arm
    /// rather than guessing.
    pub coinstack_wcid: Option<u32>,
    /// The whole WCLASSID map (`0x25000015`), enum row → weenie class id.
    /// `ui/frontend.md` §6.13 step 3 picks the create payload's `classID` out
    /// of six of its rows **by enum**, not by a baked-in number, so the map
    /// itself is what the client holds.
    pub wclassid: HashMap<u32, u32>,
    /// `SpellComponentTable::SCIDtoWCID` (`ui/panels.md` §6.4.2.1 item 3): master row
    /// `0x10000001` WEENIE_CATEGORIES → entry 3 SpellComponents → `0x27000002`, SCID → WCID.
    pub scid_to_wcid: HashMap<u32, u32>,
    /// `GetAppropriateSpellFormula`'s focus table (`dat/spell.md` §3.9 arm 0): WEENIE_CATEGORIES
    /// row 4 `SchoolOfMagic` → `0x27000003`, the focus WCID by `_school` − 1 (War 15271 … Void 43173).
    pub school_focus_wcid: [u32; 5],
    /// The portal's race `EnumMapper` **0x2200000B** (`types/enums.md` §8.5.3 /
    /// §9.6): the heritage display names `types/appraisal.md` §3.13.1's wield
    /// and activation requirements need.
    pub heritage: Option<ac_dat::enummapper::EnumMapper>,
    /// The portal's CreatureType `EnumMapper` **0x2200000E**
    /// (`types/appraisal.md` §3.15.10.1) — 102 identifier-shaped rows the
    /// appraisal path displays with `_` replaced by a space.
    pub creature_types: Option<ac_dat::enummapper::EnumMapper>,
    /// The portal's `Gender` `EnumMapper` **0x2200000A** (`types/appraisal.md`
    /// §3.15.10) — the other half of §3.6's header line.
    pub gender: Option<ac_dat::enummapper::EnumMapper>,
    /// The `CharacterTitle` `EnumMapper` (EMAPPER row 0x10000006) and the
    /// string-table DID its tokens hash into (STRINGTABLE row 0x10000007 =
    /// 0x2300000E) — `messages-inbound.md` §3.12.2's two-hop title lookup.
    pub titles: Option<ac_dat::enummapper::EnumMapper>,
    pub title_strings: u32,
    /// `UIAttributeIcons` (map 0x10000002) / `UIAttribute2ndIcons` (map
    /// 0x10000003): the §4.6 stat-row icons (`types/character.md` §3.7).
    pub attribute_icons: HashMap<u32, u32>,
    pub vital_icons: HashMap<u32, u32>,
    /// `UIIconBackgrounds` (map 0x10000004): row → the ITEM_TYPE underlay.
    pub icon_backgrounds: HashMap<u32, u32>,
    /// `UIEffectIcons` (map 0x10000005): row → the outline texture that
    /// replaces the icon's pure-white pixels (`widgets.md` §4.2).
    pub icon_effects: HashMap<u32, u32>,
    /// `UISpellBackgrounds` (map 0x10000006): power level → the scarab plate
    /// a spell icon is composited on (`widgets.md` §4.13 pass 1).
    pub spell_backgrounds: HashMap<u32, u32>,
    /// `UISpellOverlays` (map 0x10000007): the `ReplaceColor` ring (rows
    /// 1/2) and the target badge (rows 3/4) — §4.13 passes 3 and 4.
    pub spell_overlays: HashMap<u32, u32>,
    /// `VividIndicators` (map 0x10000009): enum 1…12 → the twelve 3D
    /// selection-indicator surfaces (`panels.md` §6.9.4).
    pub vivid_indicators: HashMap<u32, u32>,
    /// `MaterialTypeEnumMapper::MaterialTypeToString`'s table (`panels.md` §6.34.7, item
    /// SV1): WEENIE_CATEGORIES row 1 *Materials* → DUAL_DID_MAPPER `0x27000000`, each name
    /// with every `_` replaced by a space.
    pub material_names: HashMap<u32, String>,
    /// `ui/slumlord.md` §5.1 (item HP1): WEENIE_CATEGORIES row `0xA` *TradeNotes* →
    /// DUAL_DID_MAPPER `0x27000004`, read as `HouseSystem::IsTradeNote` reads it (`DIDToEnum`):
    /// a trade note's WCID → its pyreal value (the enum). Empty if the map is missing.
    pub trade_notes: HashMap<u32, u32>,
    /// `gmRadarUI`'s compass ring (`panels.md` §6.9.5): the four token elements,
    /// the magnitudes `PostInit` measured off their AUTHORED boxes, and the
    /// `m_fPlayerHeading` cache that skips the body while the player has not
    /// turned. Tree state, so it lives with the tree.
    pub compass: crate::panels::compass::Compass,
    /// `gmPowerbarUI` bound over the hosted `classic_floatypowerbar` (item JH2,
    /// `panels.md` §6.11.1): the root, its meter and the latched mode. `None`
    /// when the tree carries no power bar root.
    pub power_bar: Option<crate::jumpbar::PowerBarUi>,
    /// The real display the HUD is anchored to and composed at (`widgets.md`
    /// §3.6): the window's inner size, 1:1 pixels, never a stretched canvas.
    pub display: (u32, u32),
    /// `UICore_Element_ClampGameViewEdgeToObject` (0x52) as MASTER_PROPERTY
    /// names it — the §3.6 game-view clamp property; `None` if the record
    /// lacks the spelling (then the game view is the full display).
    pub clamp_prop: Option<u32>,
    /// The loaded layouts, kept for the runtime clones (`widgets.md` §4.3:
    /// a ListBox instances its rows from an entry template at runtime).
    pub set: LayoutSet,
    /// The tree-level widget laws' property names (§4.3/§4.4/§4.8).
    pub wprops: Option<WidgetProps>,
    /// ListBox element id → the row count its clones were last synced to.
    pub list_counts: HashMap<u32, usize>,
    /// The same, by per-row `entry_templates` index and by tree INDEX — the
    /// §6.2 stat list's shape, which a bare count cannot express, on the ONE
    /// of its two instances that is showing.
    pub list_templates_at: HashMap<usize, Vec<usize>>,
    /// The same by tree index (`sync_list_at`).
    pub list_counts_at: HashMap<usize, usize>,
    /// The §3.11–§3.15 dispatcher's property names.
    pub input: InputProps,
    /// The InputActions name space (`enums.md` §11.2) — keymap spellings ↔ ids.
    pub actions: EnumMapperChain,
    /// Every window root in the tree: (`UI_Chat_WindowID`, element index),
    /// in creation order (§5.3.1's inventory, read off the DAT).
    pub windows: Vec<(u32, usize)>,
    /// What `UpdateLockedStatus` swaps (`panels.md` §5.3.2 / §5.3.8), bound once at build.
    pub lock_chrome: LockChrome,
    /// `m_elementInputActionListenerTable` (`framework.md` §3.16.1): the
    /// DAT's own 0x57/0x58 rows, read off this tree — action → the elements
    /// it toggles. Nothing is registered by code.
    pub toggles: ToggleRegistry,
    /// **Item UF1** — the §5.4.4 lamps, resolved once per tree shape
    /// (`UiManager::structure_rev`, the lamps).
    pub lamps: Option<(u64, Vec<ac_ui::toggles::Lamp>)>,
    /// What the lamps were last lit for: the visibility flips (`UiManager::visibility_rev`),
    /// the shown panel and the pressed Button.
    pub lamps_lit_for: Option<(u64, Option<u32>, Option<usize>)>,
    /// **Item UF1** — the six §6.12 indicator elements `(type, index)`, found once per tree
    /// shape (`UiManager::structure_rev`), not by a whole-tree walk every frame.
    pub indicator_els: Option<(u64, Vec<(u32, usize)>)>,
    /// `gmPanelUI` (`panels.md` §5.4.3): the docked content region's
    /// one-panel-at-a-time policy, keyed by `UICore_Element_PanelID`.
    pub docked: DockedRegion,
    /// `UI_Effects_EffectsUIType` — which registry count an effects
    /// indicator shows (§6.12).
    pub effects_type_prop: Option<u32>,
    /// `UICore_Text_font_color` (0x19) — `ui/frontend.md` §5.3 step 4's colour
    /// for a character row pending delete. `None` if MASTER_PROPERTY lacks the
    /// spelling, which disables the red rather than guessing an id.
    pub text_color_prop: Option<u32>,
    /// `UICore_Text_entry` — the property retail's own `SetText` writes, and
    /// the route §6.8's six identical attribute rows and §6.11's shared-id
    /// description take (`acre::chargen::set_text_literal`). 0 when the
    /// master record lacks the spelling, which matches no property and so
    /// leaves the authored text standing.
    pub text_entry: u32,
    /// The STRING_TABLE DID behind string-table **enum 0x10000002**, which is
    /// where §3.4.1's `ID_CHAR_ERROR_*` literals live. Resolved by the
    /// `didmapper.md` §3.2 two-level walk, like every other table id here.
    pub pregame_strings: u32,
    /// `UICore_Element_hide`. Read once at build for the whole tree
    /// ([`apply_hide_defaults`]), and again per compose for the §6.2 footer
    /// frames, whose hide bit is authored PER STATE (§6.2.2's identity
    /// matrix) and therefore answers differently as the selection moves.
    pub hide_prop: u32,
    /// The draw-time scope hosts (`ac_ui::binding::Scope`): the static
    /// [`HUD_SCOPES_STATIC`] + the two effects windows' tab element ids + the five
    /// chat windows' roots.
    pub scope_hosts: Vec<u32>,
    /// `EnumIDMap` row 0x26 — the `Chat_<Face>_<Size>` → FONT DID map (`ui/chat.md`
    /// §4), read once for [`UiEnv::chat_post_init`].
    pub chat_fonts: Option<EnumIdMap>,
    /// `ui/chat.md` §1.10's `ChatPoseTable` — the single `0x0E000007` record, read
    /// once for `Pose`.
    pub chat_poses: Option<ac_dat::chatpose::ChatPoseTable>,
    /// `ui/chat.md` §3.1.1's `TABOO_TABLE` — the single `0x0E00001E` record, read once
    /// here and handed to the funnel (`App::chat_funnel`) at the App's construction.
    pub taboo: Option<ac_dat::taboo::TabooTable>,
    /// `ui/chat.md` §5.5.1: the two DBPROPERTIES records the Chat options page's
    /// opacity rows bind through — `0x78000000` `GameplayOptionList` (label, tooltip,
    /// range) and `0x78000001` `GameplayOptionDefaults`.
    pub gameplay_options: Option<ac_dat::dbproperties::DbProperties>,
    pub gameplay_option_defaults: Option<ac_dat::dbproperties::DbProperties>,
    /// `framework.md` §3.17's cursor set, built once at open: the UICURSOR map's
    /// 15 live rows (`didmapper.md` §3.5) resolved to DIDs, plus every icon —
    /// the 15 game-state rows at the hotspots §6.23.2's ladder can reach and the
    /// five §3.17.4 chrome shapes at (16, 16) — already through §3.17.5's build.
    /// Nothing here is drawn; the OS wants a prepared cursor.
    pub cursor_dids: HashMap<u32, u32>,
    pub cursor_icons: HashMap<(u32, (u16, u16)), CursorImage>,
    /// `types/enums.md` §11.3's input-map name space (`EnumMapper` table `0x1A`).
    pub input_maps: EnumMapperChain,
    /// The ACTIONMAP record (§11.5): toggle types and the conflicts table.
    pub action_map: Option<ActionMapRecord>,
    /// The two shipped KEYMAP records (§11.6), kept so the keymap FILE can be
    /// merged over them once the user-file folder is resolved
    /// ([`UiEnv::apply_keymap_file`]).
    pub gm_default_map: Option<KeymapRecord>,
    pub default_map: Option<KeymapRecord>,
    /// The live `CMasterInputMap` (§11.6.2) every bound key is matched against.
    pub keymap: MasterInputMap,
}

/// **`RenderDevice::SetViewport`'s clip to the render target** (`ui/panels.md` §5.3.9.1
/// item 3, `render/pipeline.md` §3.4 `[A6]`, A·R537; item SBOXVP1). Every world viewport —
/// `RecalculateClampedPosition`'s rectangle and the SBOX's own box — passes through this
/// before the aspect is computed and the device viewport set. `rtw × rth` is the render
/// target: the back buffer while it is bound (§5.3.9.1 item 5), i.e. the presentation W×H.
/// The arithmetic is unsigned, in this order:
/// - `x ≥ RTW` → `x = RTW − 1`; `y` likewise;
/// - `x + w > RTW` → `w = RTW − x` (the already-clipped `x`); `h` likewise.
///
/// Only the world's viewport comes here; the SBOX ELEMENT is never resized by it.
pub fn set_viewport_clip(r: Rect, rtw: u32, rth: u32) -> Rect {
    let (mut x, mut y, mut w, mut h) = (r.x as u32, r.y as u32, r.w as u32, r.h as u32);
    if x >= rtw {
        x = rtw.wrapping_sub(1);
    }
    if y >= rth {
        y = rth.wrapping_sub(1);
    }
    if x.wrapping_add(w) > rtw {
        w = rtw.wrapping_sub(x);
    }
    if y.wrapping_add(h) > rth {
        h = rth.wrapping_sub(y);
    }
    Rect {
        x: x as i32,
        y: y as i32,
        w: w as i32,
        h: h as i32,
    }
}

impl UiEnv {
    /// `gmClient::InitKeymap`'s file step (`types/enums.md` §11.6.2): re-run the
    /// load with the keymap FILE first, then the two records — the merge that only
    /// ADDS, so a binding the file made survives and a record's binding of a
    /// control the file did not use is appended. `None`, or a file that fails any
    /// of its checks, leaves the records-only map that [`UiEnv::open`] built (the
    /// missing-file branch). Returns whether the file merged.
    pub fn apply_keymap_file(&mut self, file: Option<&[u8]>) -> bool {
        let (Some(gm), Some(d), Some(am)) = (
            self.gm_default_map.as_ref(),
            self.default_map.as_ref(),
            self.action_map.as_ref(),
        ) else {
            return false;
        };
        let names = ac_ui::keymap::file::ChainNames {
            actions: &self.actions,
            maps: &self.input_maps,
        };
        let (live, ok) = ac_ui::keymap::init_keymap(file, gm, d, &names, am);
        self.keymap = live;
        ok
    }

    /// The live map as a keymap FILE (`CMasterInputMap::ToFileNode` +
    /// `PFileParser::SaveToFile`) — what the shutdown writer puts in the folder.
    pub fn keymap_file_bytes(&self) -> Vec<u8> {
        let names = ac_ui::keymap::file::ChainNames {
            actions: &self.actions,
            maps: &self.input_maps,
        };
        ac_ui::keymap::file::to_file_bytes(&self.keymap, &names)
    }

    pub fn open(install: &Path) -> Result<UiEnv, String> {
        let mut portal = Container::open(&install.join("client_portal.dat"))
            .map_err(|e| format!("client_portal.dat: {e}"))?;
        // Item LF2: the local DAT `SetLanguageInternal` opened (`ui/prefs.md` §2.3.8 (c)).
        let local_file = crate::locallang::current().file;
        let mut local = Container::open(&install.join(&local_file))
            .map_err(|e| format!("{local_file}: {e}"))?;
        let ac_ui::resolve::UiDats {
            mp,
            set,
            mut strings,
        } = ac_ui::resolve::UiDats::load(&mut portal, &mut local)?;
        let language = match local
            .lookup(DataId(0x4100_0000))
            .map_err(|e| e.to_string())?
        {
            Some(e) => {
                let bytes = local.read(&e).map_err(|err| err.to_string())?;
                Some(LanguageInfo::parse(&bytes).map_err(|err| format!("STRING_STATE: {err}"))?)
            }
            None => None,
        };
        let number_format = language
            .as_ref()
            .map_or_else(NumberFormat::default, NumberFormat::from_language);
        // `dat/stringmeta.md` §3.6 / §3.12 / §3.13: the meta-language reads the record (item SM1).
        strings.set_language(language.clone());
        // Build the classic_gameplay tree once (panels.md §5.1) and apply
        // the DAT's own default visibility, then hide the stacked-vitals
        // duplicate so only the slim tri-colour bar shows.
        let hide_name = mp
            .name_id(b"UICore_Element_hide")
            .ok_or("UICore_Element_hide missing from MASTER_PROPERTY")?;
        let mut gameplay = UiManager::new();
        // Item FT8: the gameplay tree's table is THE table (`framework.md` §4.1: one
        // `UIElementManager`, one `m_globalMessageListenerTable`); every other tree joins it.
        let global_table = gameplay.global_listeners.clone();
        gameplay.register_engine_widgets();
        panels::register_game_widgets(&mut gameplay);
        let gameplay_root = gameplay
            .create_root_by_did(&set, GAMEPLAY_LAYOUT, GAMEPLAY_ROOT)
            .map_err(|e| format!("classic_gameplay: {e}"))?;
        apply_hide_defaults(&mut gameplay, hide_name);
        // `panels.md` §6.1.3 item 4: the floats' PostInit `UpdateFromPlayerModule` before
        // any module has arrived reads the SideBySideVitals bit as clear — the stacked
        // float alone; the login re-derives it from the saved bit (`load_placements_if_due`).
        // The stacked box is placed by its own edge words ((3,1,3,2), `widgets.md` §3.6).
        if let Some(i) = gameplay.get_element(FLOATY_VITALS_SIDE) {
            gameplay.set_visible(i, false);
        }
        if let Some(i) = gameplay.get_element(FLOATY_VITALS_STACKED) {
            gameplay.set_visible(i, true);
        }
        // The 3D world is the overlay's background: hide the 3D-window
        // subtree's children so the world pass shows through everywhere the panels
        // don't cover (the root's own full-screen image is never drawn: it owns no
        // object, `ac_ui::draw::build_draw_list`, item FW2). The one
        // child kept is the spew box (`panels.md` §6.32, item SX1) — the root
        // itself authors no media and is neither mouse-visible nor click-blocking,
        // so showing it draws nothing and catches no click.
        // **Item TIPWORLD2** — and it must stay that way once `world_tooltip_start`
        // writes the hovered object's name onto it: a runtime tooltip makes an element
        // mouse-visible (`framework.md` §3.12.5.1 / §3.19.7), harmless on retail's
        // wrapper at read order 1 behind every window (`panels.md` §5.3.6) but fatal here,
        // where the wrapper spans the viewport and "nothing answered" is the world's click
        // (`App::over_world`, §6.24.1). The mark keeps it out of the hit test for good;
        // `update_tooltip` still stands it in as the entered element (item TIPWORLD1).
        if let Some(i) = gameplay.get_element(SMARTBOX_3D) {
            gameplay.set_visible(i, true);
            gameplay.elements[i].never_mouse_visible = true;
            let spew = gameplay.get_element(crate::play::spewbox::SPEWBOX);
            for c in gameplay.elements[i].children.clone() {
                if Some(c) != spew {
                    gameplay.set_visible(c, false);
                }
            }
            // `gmSpewBoxUI::PostInit` (`panels.md` §6.32 `[A3]`; `widgets.md` §3.2 step 2,
            // §3.2.4 (1) item 2a, A·R476; item SPEW1): right after `UIElement::PostInit` it
            // calls `SetShouldEraseBackground(true)` on ITSELF — the one code setter of the
            // should-erase bit. The box authors no `0x51`, so this is what clears its
            // surface on every redraw: `EraseSelf` writes `0x00000000` over each marked rect
            // before the list and the rows draw, so an expired line is gone and a row that
            // moved up draws on cleared pixels. Ours holds that bit as the resolved `0x51`
            // (`UiElement::inq_property`, instance first), the flag `walk_clipped_body` reads
            // into `DrawItem::Erase` — the authored `0x51` arm and this call set the SAME
            // flag; it paints nothing at the write (§3.1.2), hence `set_prop_quiet`.
            if let Some(spew) = spew {
                gameplay.set_prop_quiet(
                    spew,
                    ac_ui::draw::SHOULD_ERASE_BACKGROUND,
                    PropValue::Bool(true),
                );
            }
        }
        // `gmRadarUI::PostInit`'s compass half (`panels.md` §6.9.5): fetch each
        // token by the id its `UI_Radar_*Token` property carries and measure
        // `|centre − boxCentre|` off its AUTHORED box, ONCE. The box is
        // INCLUSIVE, which is why the four radii are not equal — measuring
        // rather than hard-coding is what carries that to any radar layout.
        // `m_vecCenterPoint` is `ac_ui::draw::RADAR_CENTER`, the same authored
        // (60,60) the blips and the centre marker are drawn from.
        // `gmRadarUI::PostInit`'s other half (§6.9.7): the dial is hit-testable
        // only because it calls `SetMouseVisible(true)` on itself.
        set_radar_mouse_visible(&mut gameplay);
        // `gmSpellcastingUI::PostInit`'s two requests (§3.12.5.1, A·R504; item PN2): the
        // bar background and the endowment well (then hidden).
        crate::play::spellbar::set_spellbar_mouse_visible(&mut gameplay);
        let compass = {
            let radar = gameplay.get_element(RADAR_ELEMENT);
            let centre = (
                ac_ui::draw::RADAR_CENTER.0 as f32,
                ac_ui::draw::RADAR_CENTER.1 as f32,
            );
            crate::panels::compass::Compass::bind(centre, |t| {
                // The property names the child; both bound layouts map the same
                // four in both DAT sets, so `Token::element` is the fallback and
                // not a guess.
                let named =
                    radar.and_then(|i| match gameplay.elements[i].inq_property(t.property) {
                        Some(
                            PropValue::Integer(v) | PropValue::DataFile(v) | PropValue::Enum(v),
                        ) => Some(*v),
                        _ => None,
                    });
                let id = named.unwrap_or(t.element);
                gameplay
                    .get_element(id)
                    .map(|i| (id, gameplay.elements[i].rect))
            })
        };
        // `gmPowerbarUI::PostInit` (`panels.md` §6.11.1, item JH2): bind the
        // root + meter, hide the 2013 field; the root keeps the DAT's hide bit.
        let power_bar = crate::jumpbar::PowerBarUi::attach(&mut gameplay);
        // `gmToolbarUI::PostInit` (`panels.md` §6.18): the split-stack strip
        // starts HIDDEN — the entry box and slider show only while the
        // SELECTED object is a stack. The DAT authors neither hidden.
        for id in [panels::toolbar::STACK_ENTRY, panels::toolbar::STACK_SLIDER] {
            if let Some(i) = gameplay.get_element(id) {
                gameplay.set_visible(i, false);
            }
        }
        // The examination window authors its three panel bodies all visible, and
        // they are ALTERNATIVES stacked at the same origin: nothing is displayed
        // until a `0x00C9` picks one (`types/appraisal.md` §3.11), so start with
        // all three hidden rather than with three panels drawn on top of each other.
        for id in panels::examination::BODIES {
            if let Some(i) = gameplay.get_element(id) {
                gameplay.set_visible(i, false);
            }
        }
        gameplay.elements[gameplay_root].desc.base.media.clear();
        // The paperdoll's nine armor-coverage slots hang off the "Slots"
        // checkbox (0x100005BE): retail opens the panel with it unchecked —
        // the doll standing clear, those slots hidden (`set_slots(false)`;
        // the click toggles it). [OBSERVED — the retail inventory shot]
        // Resolve every ItemList's slot-cell chrome (§4.2) so the panels
        // draw bordered cells of the slot's own size, not loose icons.
        let cell_chrome = match mp.name_id(b"UI_ItemList_ItemSlotID") {
            Some(p) => build_cell_chrome(
                &gameplay,
                &set,
                p,
                mp.name_id(b"UI_ItemList_AtLeastOneEmptySlot"),
                ShortcutProps {
                    filled: mp.name_id(b"UI_ItemList_ShortcutOverlayArray"),
                    empty: mp.name_id(b"UI_ItemList_ShortcutOverlayArray_Empty"),
                    ghosted: mp.name_id(b"UI_ItemList_ShortcutOverlayArray_Ghosted"),
                },
                TextProps::from_master(&mp),
                ac_ui::tooltip::TooltipProps::from_master(&mp),
            ),
            None => HashMap::new(),
        };
        // `widgets.md` §4.2's `m_dragIcon` 0x10000345 — its own ItemSlot root,
        // instanced as the drag ghost. Its w/h is the ghost's size (measured,
        // like every other cell); `None` falls back to the dragged cell's.
        let drag_ghost_cell = resolve_cell_chrome(
            &set,
            DRAG_ICON_ROOT,
            ShortcutProps {
                filled: None,
                empty: None,
                ghosted: None,
            },
            TextProps::from_master(&mp),
            ac_ui::tooltip::TooltipProps::from_master(&mp),
        )
        .map(|c| (c.w, c.h));
        // `ui/chat.md` §1.10: `DBObj::GetByEnum(7, 2, 0x11)` — the `ChatPoseTable`.
        let chat_poses = portal
            .lookup(DataId(ac_dat::chatpose::CHAT_POSE_TABLE))
            .ok()
            .flatten()
            .and_then(|e| portal.read(&e).ok())
            .and_then(|b| ac_dat::chatpose::ChatPoseTable::parse(&b).ok());
        // §3.1.1: `DBObj::GetByEnum(0x11, 2, 0x14)` — the `TabooTable`.
        let taboo = portal
            .lookup(DataId(ac_dat::taboo::TABOO_TABLE))
            .ok()
            .flatten()
            .and_then(|e| portal.read(&e).ok())
            .and_then(|b| ac_dat::taboo::TabooTable::parse(&b).ok());
        // §5.5.1: `UNIQUEDB[0x15]` / `[0x16]` — the gameplay option list and defaults.
        let mut db_properties = |did: u32| {
            portal
                .lookup(DataId(did))
                .ok()
                .flatten()
                .and_then(|e| portal.read(&e).ok())
                .and_then(|b| ac_dat::dbproperties::DbProperties::parse(&b, &mp).ok())
        };
        let gameplay_options = db_properties(ac_dat::dbproperties::GAMEPLAY_OPTION_LIST);
        let gameplay_option_defaults =
            db_properties(ac_dat::dbproperties::GAMEPLAY_OPTION_DEFAULTS);
        // The two DID_MAPPER records `IconData::RenderIcons` reads
        // (`didmapper.md` §3.2's two-level walk: master map → mapper).
        let mut mapper = |map_id: u32| ac_dat::didmapper::mapper(&mut portal, map_id);
        let player_icon = mapper(MAP_UIASSET).and_then(|m| m.did_for(UIASSET_PLAYER_ICON));
        let chat_fonts_did = mapper(MAP_UNIQUEDB).and_then(|u| u.did_for(UNIQUEDB_UI_CHAT_FONTS));
        // `types/enums.md` §10.3.2's `didCoinstack`, through the same two-level
        // walk: master row 0x0C = WCLASSID, entry 0x10000002 = COINSTACK.
        let coinstack_wcid = mapper(MAP_WCLASSID).and_then(|m| m.did_for(WCLASSID_COINSTACK));
        // …and the whole of the same map, for §6.13 step 3's six rows.
        let wclassid: HashMap<u32, u32> = mapper(MAP_WCLASSID)
            .map(|m| m.enum_to_id.entries.iter().copied().collect())
            .unwrap_or_default();
        // §6.4.2.1 item 3: the spell components' `DualEnumIDMap`, read by its enum side.
        let spell_components_did = mapper(0x1000_0001).and_then(|m| m.did_for(3));
        // `panels.md` §6.34.4 / §6.34.7 (item SV1): WEENIE_CATEGORIES row 1 *Materials* →
        // `0x27000000`, the `MaterialType` names the salvage line prints.
        let materials_did = mapper(0x1000_0001).and_then(|m| m.did_for(1));
        // `ui/slumlord.md` §5.1 (item HP1): WEENIE_CATEGORIES row 0xA *TradeNotes* →
        // `0x27000004`, the note WCID ↔ pyreal-value map.
        let trade_notes_did = mapper(0x1000_0001).and_then(|m| m.did_for(0xA));
        // `dat/spell.md` §3.9 arm 0 (item AG2): WEENIE_CATEGORIES row 4 *SchoolOfMagic* →
        // `0x27000003`, `EnumToDID(_school)` = the school's focus WCID.
        let school_focus_did = mapper(0x1000_0001).and_then(|m| m.did_for(4));
        // `types/character.md` §3.7's row icons, through the same two-level
        // walk. `UIAttribute2ndIcons` names the SAME surface under both halves
        // of a vital pair, so either id keys it.
        let attribute_icons: HashMap<u32, u32> = mapper(MAP_UI_ATTRIBUTE_ICONS)
            .map(|m| m.enum_to_id.entries.iter().copied().collect())
            .unwrap_or_default();
        let vital_icons: HashMap<u32, u32> = mapper(MAP_UI_ATTRIBUTE2ND_ICONS)
            .map(|m| m.enum_to_id.entries.iter().copied().collect())
            .unwrap_or_default();
        // §3.12.2's title vocabulary: EMAPPER row 0x10000006 → the mapper,
        // STRINGTABLE row 0x10000007 → the table its tokens hash into.
        let title_mapper_did =
            mapper(MAP_EMAPPER).and_then(|m| m.did_for(EMAPPER_ROW_CHARACTER_TITLE));
        let title_strings = mapper(MAP_STRINGTABLE)
            .and_then(|m| m.did_for(STRINGTABLE_ROW_CHARACTER_TITLE))
            .unwrap_or(0);
        let pregame_strings = mapper(MAP_STRINGTABLE)
            .and_then(|m| m.did_for(STRINGTABLE_ROW_PREGAME))
            .unwrap_or(0);
        let text_color_prop = mp.name_id(b"UICore_Text_font_color");
        let icon_backgrounds: HashMap<u32, u32> = mapper(MAP_UI_ICON_BACKGROUNDS)
            .map(|m| m.enum_to_id.entries.iter().copied().collect())
            .unwrap_or_default();
        let icon_effects: HashMap<u32, u32> = mapper(MAP_UI_EFFECT_ICONS)
            .map(|m| m.enum_to_id.entries.iter().copied().collect())
            .unwrap_or_default();
        // …and the two `CompositeSpellIcon` reads (`widgets.md` §4.13).
        let spell_backgrounds: HashMap<u32, u32> = mapper(MAP_UI_SPELL_BACKGROUNDS)
            .map(|m| m.enum_to_id.entries.iter().copied().collect())
            .unwrap_or_default();
        let spell_overlays: HashMap<u32, u32> = mapper(MAP_UI_SPELL_OVERLAYS)
            .map(|m| m.enum_to_id.entries.iter().copied().collect())
            .unwrap_or_default();
        // …and `VividTargetIndicator`'s twelve surfaces (`panels.md` §6.9.4),
        // fetched by enum 1…12 through the same two-level walk. None of them
        // is authored on an element, so this map is the only way to them.
        let vivid_indicators: HashMap<u32, u32> = mapper(MAP_UI_VIVID_INDICATORS)
            .map(|m| m.enum_to_id.entries.iter().copied().collect())
            .unwrap_or_default();
        // `framework.md` §3.17's cursor set. The UICURSOR map is master-map row 6
        // (`didmapper.md` §3.5) and only its 15 LIVE rows are wired: the other 26
        // — three `Combat_Advanced_Attack*` and 23 `Move_*` — have no reader
        // anywhere in retail either. The chrome shapes of §3.17.4 are NOT map
        // rows; they are element media, addressed by DID.
        let cursor_dids: HashMap<u32, u32> = mapper(uicursor_map())
            .map(|m| {
                m.enum_to_id
                    .entries
                    .iter()
                    .copied()
                    .filter(|(e, _)| ac_ui::cursor::uicursor::LIVE.contains(e))
                    .collect()
            })
            .unwrap_or_default();
        // `types/enums.md` §9.6: the portal's own race enum, read straight by
        // DID (it is a root EnumMapper, not a DID-mapper row).
        let read_enum_mapper = |portal: &mut Container<ac_dat::container::DatFile>, did: u32| {
            portal
                .lookup(DataId(did))
                .ok()
                .flatten()
                .and_then(|e| portal.read(&e).ok())
                .and_then(|b| ac_dat::enummapper::EnumMapper::parse(&b).ok())
        };
        // `ui/chat.md` §4.2 step 2: UNIQUEDB's `UI_ChatFonts` row names the chat font
        // mapper (`0x25000012`), fetched as an `EnumIDMap`.
        let chat_fonts =
            chat_fonts_did.and_then(|did| ac_dat::didmapper::read_map(&mut portal, did));
        let material_names: HashMap<u32, String> = materials_did
            .and_then(|did| ac_dat::didmapper::read_map(&mut portal, did))
            .map(|m| {
                m.enum_to_name
                    .entries
                    .iter()
                    .map(|(e, n)| (*e, String::from_utf8_lossy(n).replace('_', " ")))
                    .collect()
            })
            .unwrap_or_default();
        // `IsTradeNote` = `DIDToEnum` on the dual map: the DID side is the WCID, the enum
        // side the note's value — the map read by its DID side here.
        let trade_notes: HashMap<u32, u32> = trade_notes_did
            .and_then(|did| ac_dat::didmapper::read_map(&mut portal, did))
            .map(|m| {
                m.enum_to_id
                    .entries
                    .iter()
                    .map(|&(value, wcid)| (wcid, value))
                    .collect()
            })
            .unwrap_or_default();
        let school_focus_wcid: [u32; 5] = school_focus_did
            .and_then(|did| ac_dat::didmapper::read_map(&mut portal, did))
            .map(|m| {
                std::array::from_fn(|i| {
                    m.enum_to_id
                        .entries
                        .iter()
                        .find(|&&(school, _)| school == i as u32 + 1)
                        .map_or(0, |&(_, wcid)| wcid)
                })
            })
            .unwrap_or_default();
        let scid_to_wcid: HashMap<u32, u32> = spell_components_did
            .and_then(|did| ac_dat::didmapper::read_map(&mut portal, did))
            .map(|m| m.enum_to_id.entries.iter().copied().collect())
            .unwrap_or_default();
        let heritage = read_enum_mapper(&mut portal, HERITAGE_ENUM_MAPPER);
        let creature_types = read_enum_mapper(&mut portal, CREATURE_TYPE_ENUM_MAPPER);
        let gender = read_enum_mapper(&mut portal, GENDER_ENUM_MAPPER);
        let titles = title_mapper_did.and_then(|d| read_enum_mapper(&mut portal, d));
        let doll_click_map = crate::panels::doll_pick::ClickMap::load(&mut portal);
        let clamp_prop = mp.name_id(b"UICore_Element_ClampGameViewEdgeToObject");
        // The option check boxes' captions are their `PostInit`s' (`panels.md` §6.5 /
        // §6.5.3: `App::option_rows_post_init`, bound by the PlayerOption — item UIRES1).
        let text_entry = mp.name_id(b"UICore_Text_entry").unwrap_or(0);
        let wprops = WidgetProps::from_master(&mp);
        // `UIElement_Panel::SetupTabPageHash` (`widgets.md` §4.4): every
        // element declaring `UICore_Panel_pages` builds its tab↔page maps —
        // which is what makes each tab element mouse-visible (§3.12.5.1's
        // request half) and seeds each Panel's `m_OpenPageToken`. It must run
        // before the docked region's `init`, whose hides run §4.4.1's sender
        // role over those tokens.
        if let Some(wp) = wprops {
            gameplay.setup_tab_page_hash(&wp);
        }
        let display = gameplay.display();
        // The input pipeline's names (§3.11–§3.15) and the action name space.
        let input = InputProps::from_master(&mp);
        let read_mapper =
            |portal: &mut Container<ac_dat::container::DatFile>, did: u32| -> Option<EnumMapper> {
                let e = portal.lookup(DataId(did)).ok()??;
                EnumMapper::parse(&portal.read(&e).ok()?).ok()
            };
        let actions = EnumMapperChain {
            tables: [INPUT_ACTIONS, INPUT_ACTIONS_BASE]
                .iter()
                .filter_map(|&d| read_mapper(&mut portal, d))
                .collect(),
        };
        // `types/enums.md` §11.3: the section names a keymap spells in.
        let input_maps = EnumMapperChain {
            tables: [INPUT_MAPS, INPUT_MAPS_BASE]
                .iter()
                .filter_map(|&d| read_mapper(&mut portal, d))
                .collect(),
        };
        // `gmClient::InitKeymap` (§11.6.2): the file, then `gmDefaultMap`, then
        // `DefaultMap`, merged into an empty live map. The records are merged here
        // and the FILE arrives in [`UiEnv::apply_keymap_file`], once KM2's folder
        // (`ui/prefs.md` §2.2) has been resolved — a client with no file is
        // §11.6.2's own missing-file branch, which is exactly this state.
        let read_record =
            |portal: &mut Container<ac_dat::container::DatFile>, did: u32| -> Option<Vec<u8>> {
                let e = portal.lookup(DataId(did)).ok()??;
                portal.read(&e).ok()
            };
        let action_map =
            read_record(&mut portal, ACTION_MAP).and_then(|b| ActionMapRecord::parse(&b).ok());
        let gm_default =
            read_record(&mut portal, GM_DEFAULT_MAP).and_then(|b| KeymapRecord::parse(&b).ok());
        let default =
            read_record(&mut portal, DEFAULT_MAP).and_then(|b| KeymapRecord::parse(&b).ok());
        let keymap = match (&gm_default, &default, &action_map) {
            (Some(gm), Some(d), Some(am)) => {
                let names = ac_ui::keymap::file::ChainNames {
                    actions: &actions,
                    maps: &input_maps,
                };
                ac_ui::keymap::init_keymap(None, gm, d, &names, am).0
            }
            _ => {
                println!("keymap: a KEYMAP or the ACTIONMAP record is missing — no key is bound");
                MasterInputMap::new()
            }
        };
        let windows: Vec<(u32, usize)> = (0..gameplay.elements.len())
            .filter_map(|i| input.window_id_of(&gameplay, i).map(|w| (w, i)))
            .collect();
        let lock_chrome = LockChrome::bind(&gameplay, &windows);
        // §3.16.1: the toggle registry IS the DAT's 0x57 rows; §5.4.3: the
        // docked region starts with every content panel and the shell hidden.
        let toggles = ToggleRegistry::from_tree(&gameplay, &input);
        let mut docked = DockedRegion::new(&gameplay, CONTENT_SHELL, TAB_CONTAINER)
            .ok_or("classic_panel shell / tab container missing from classic_gameplay")?;
        docked.init(&mut gameplay, wprops.as_ref());
        let effects_type_prop = mp.name_id(b"UI_Effects_EffectsUIType");
        // Every icon the client can ever show, built once through §3.17.5: the
        // ladder's reachable (row, hotspot) pairs plus the five chrome shapes.
        // An icon the DAT refuses (over 32 px, or a format that will not decode)
        // is simply absent, and §3.17.2 step 2 then does nothing — an invalid DID
        // never clears the pointer.
        let mut cursor_icons: HashMap<(u32, (u16, u16)), CursorImage> = HashMap::new();
        // **Item UM2 — §3.17.2 step 4's fetch** (U175): each cursor's RenderSurface is fetched
        // through the RENDERSURFACE `DBOCache` (UM1's store, made here, before anything else
        // fetches through it), its icon built from the record (§3.17.5: every hotspot the
        // record is shown at), then RELEASED — the record parks on the free list, as any fetch
        // no holder keeps. The boot cursor (`Default`, hotspot (0, 0)) is one of these.
        // [DERIVED — platform] `winit` builds an OS cursor only on the event loop, so every
        // reachable icon is made here, once, and a change selects it (`App::apply_cursor`):
        // the record is fetched at `UiEnv` build, not at each change.
        let mut surfaces = crate::play::uimedia::UiMedia::default();
        let mut wanted: Vec<(u32, Vec<(u16, u16)>)> = Vec::new();
        for (did, hot) in ac_ui::cursor::reachable_game_states()
            .into_iter()
            .filter_map(|(e, hot)| cursor_dids.get(&e).map(|&d| (d, hot)))
            .chain(
                ac_ui::cursor::chrome::ALL
                    .into_iter()
                    .map(|d| (d, ac_ui::cursor::CHROME_HOTSPOT)),
            )
        {
            match wanted.iter_mut().find(|(d, _)| *d == did) {
                Some((_, hots)) if !hots.contains(&hot) => hots.push(hot),
                Some(_) => {}
                None => wanted.push((did, vec![hot])),
            }
        }
        for (did, hots) in wanted {
            surfaces.fetch_with(did, || {
                let (rs, pal) = read_surface(&mut portal, did)?;
                for &hot in &hots {
                    if let Ok(img) = ac_ui::cursor::build_icon(&rs, pal.as_ref(), hot) {
                        cursor_icons.insert((did, hot), img);
                    }
                }
                surface_image(&rs, pal.as_ref())
            });
        }
        let mut env = UiEnv {
            global_table,
            portal,
            mp,
            strings,
            number_format,
            language,
            surfaces,
            portal_viewport: gameplay.get_element(crate::portalspace::PORTAL_SPACE_VIEWPORT),
            gameplay,
            gameplay_root,
            cell_chrome,
            drag_ghost_cell,
            player_icon,
            doll_click_map,
            coinstack_wcid,
            wclassid,
            scid_to_wcid,
            school_focus_wcid,
            heritage,
            creature_types,
            gender,
            titles,
            title_strings,
            pregame_strings,
            text_color_prop,
            attribute_icons,
            vital_icons,
            icon_backgrounds,
            icon_effects,
            spell_backgrounds,
            spell_overlays,
            vivid_indicators,
            material_names,
            trade_notes,
            compass,
            power_bar,
            display: (display.0 as u32, display.1 as u32),
            clamp_prop,
            sound: None,
            set,
            wprops,
            list_counts: HashMap::new(),
            list_templates_at: HashMap::new(),
            list_counts_at: HashMap::new(),
            input,
            actions,
            windows,
            lock_chrome,
            toggles,
            lamps: None,
            lamps_lit_for: None,
            indicator_els: None,
            docked,
            effects_type_prop,
            hide_prop: hide_name,
            text_entry,
            scope_hosts: Vec::new(),
            chat_fonts,
            chat_poses,
            taboo,
            gameplay_options,
            gameplay_option_defaults,
            cursor_dids,
            cursor_icons,
            input_maps,
            action_map,
            gm_default_map: gm_default,
            default_map: default,
            keymap,
        };
        env.scope_hosts = HUD_SCOPES_STATIC
            .iter()
            .copied()
            .chain(
                [
                    panels::effects::PANEL_ID_BENEFICIAL,
                    panels::effects::PANEL_ID_HARMFUL,
                ]
                .into_iter()
                .filter_map(|pid| env.panel_tab(pid))
                .map(|t| env.gameplay.elements[t].desc.element_id),
            )
            // `ui/chat.md` §4: five `ChatInterface` instances share every element
            // id; each window's root opens the scope its log and entry read under.
            .chain(env.chat_windows().into_iter().map(|(root, _)| root))
            .collect();
        env.set_slots(false);
        // `gmPaperDollUI::PostInit` hides all three sigil slots (§6.3); the
        // live bitfield re-evaluates them every frame.
        env.set_aetheria(0);
        // `gmGamePlayUI::SetupChildren` stamps the four floaty chat titles
        // unconditionally at HUD construction (`panels.md` §5.4.7 step 1).
        env.stamp_default_chat_titles();
        // `UIElement_Scrollable::PostInit` for the built tree: every bound bar placed once
        // (`widgets.md` §4.8.4 item 4, item SB1).
        if let Some(wp) = env.wprops {
            let root = env.gameplay_root;
            env.gameplay.post_init_scrollables(&wp, root);
        }
        Ok(env)
    }

    /// `gmGamePlayUI::SetupChildren` (`panels.md` §5.4.7 step 1, A·R47 —
    /// board defect 51b): the four floaty chat windows' DEFAULT titles.
    ///
    /// It is a **literal table**, not a format string and not a word list —
    /// four whole strings `ID_Chat_Chat1..4_DefaultTitle` in the local UI
    /// STRING_TABLE, one frozen per window. That is why changing a window's
    /// ticked text types never moves its title, and why a window titled
    /// *Fellowship* can legitimately have *Allegiance* ticked.
    ///
    /// **Mind the off-by-one** (§5.4.7 step 3): the four instances author
    /// `UI_Chat_WindowID` 2, 3, 4, 5, so window *N* is titled *"Chat Window
    /// N−1"*. The MAIN chat window (ids 1 and 8) has no title at all — no
    /// step here reaches it.
    pub fn stamp_default_chat_titles(&mut self) {
        for wid in CHAT_WINDOW_IDS {
            let key = format!("ID_Chat_Chat{}_DefaultTitle", wid - 1);
            let Some(text) = self
                .strings
                .get_named(launched::UI_TABLE, &key)
                .map(|e| e.render(|_| None))
            else {
                eprintln!("chat window {wid}: {key} is not in the UI string table");
                continue;
            };
            self.set_chat_window_title(wid, &text);
        }
    }

    /// `gmFloatyChatUI::SetWindowTitle` (§5.4.7 step 4), the half that draws:
    /// the `StringInfo` onto the window's own title Text `0x100004D9` — the
    /// shared floaty-chat layout authors it with **no** `UICore_Text_entry`,
    /// so this is its only source. (The other half of the retail body — the
    /// `Option_Placement_Title` write-back — rides `record_placement`'s save,
    /// and this client does not yet change a title at runtime: §5.4.7 step 6
    /// says the ONLY writer after login is the `/title` command.)
    pub fn set_chat_window_title(&mut self, wid: u32, text: &str) {
        let Some(entry) = self.text_props().map(|tp| tp.entry) else {
            return;
        };
        let Some(w) = self.window(wid) else { return };
        let Some(t) = self.gameplay.find_in_subtree(w, CHAT_WINDOW_TITLE) else {
            return;
        };
        self.gameplay
            .set_prop_marked(t, entry, PropValue::String(ac_types::cp1252::encode(text)));
    }

    pub fn text_props(&self) -> Option<TextProps> {
        TextProps::from_master(&self.mp)
    }

    /// The chat windows in the tree, `(root element id, window id)`: the main chat
    /// (window 8, `classic_floatymainchat`) and the four floaty windows (2–5).
    pub fn chat_windows(&self) -> Vec<(u32, u32)> {
        self.windows
            .iter()
            .filter(|(wid, _)| *wid == MAIN_CHAT_WINDOW_ID || CHAT_WINDOW_IDS.contains(wid))
            .map(|(wid, root)| (self.gameplay.elements[*root].desc.element_id, *wid))
            .collect()
    }

    /// One chat window's three elements — the log, its bar, the indicator
    /// (`panels.md` §6.8.1) — resolved inside that window's own subtree.
    pub fn chat_log_of(&self, wid: u32) -> Option<ChatLogElements> {
        let w = self.window(wid)?;
        Some(ChatLogElements {
            log: self.gameplay.find_in_subtree(w, panels::chat::LOG)?,
            bar: self.gameplay.find_in_subtree(w, panels::chat::SCROLLBAR),
            indicator: self
                .gameplay
                .find_in_subtree(w, panels::chat::NEW_TEXT_INDICATOR),
        })
    }

    /// `ui/widgets.md` §4.5.3's `DeterminePositionFromXY` for the Text at tree index `ti`
    /// holding the visible glyphs `text`, from the screen point `(x, y)`: `x_local = x −
    /// screen x0 − m_margL`, `y_local = y − screen y0 − m_margU`, then the ONE body
    /// ([`ac_ui::caret::determine_position_from_xy`]) over the glyph list the draw lays
    /// out (its font, its text box, wrapping unless `one_line`). `None` when the Text has
    /// no font to lay out with.
    pub fn text_position_from_xy(
        &mut self,
        ti: usize,
        text: &str,
        x: i32,
        y: i32,
    ) -> Option<usize> {
        let t = self.text_layout(ti, text)?;
        Some(ac_ui::caret::determine_position_from_xy(
            &t.list,
            x - t.rect.x - t.marg_l,
            y - t.rect.y - t.marg_u,
            self.gameplay.elements[ti].scroll_offset,
            t.marg_l,
            t.h_just,
            t.box_w,
        ))
    }

    /// `IsPositionInView(pos)` for the Text at `ti` holding `text` (`widgets.md` §4.5.5
    /// item 2), at its current scroll, `viewH` = its box less the margins, `h` = the font's
    /// `maxCharHeight` capped at `viewH`. A ONE-LINE Text takes the x arm: `x ≥ scrollX`
    /// and `x + 2 ≤ scrollX + viewW` (item CE2). Like retail's, it relays out first
    /// (`RecalculateGlyphList`: a one-line Text's paper recorded). `true` when the Text
    /// cannot be laid out (nothing to scroll to).
    pub fn text_position_in_view(&mut self, ti: usize, text: &str, pos: usize) -> bool {
        let Some(t) = self.text_layout(ti, text) else {
            return true;
        };
        let (scroll_x, scroll_y) = self.gameplay.elements[ti].scroll_offset;
        if t.one_line {
            self.record_one_line_paper(ti, &t);
            return t.list.is_position_in_view_x(pos, scroll_x, t.box_w);
        }
        t.list.is_position_in_view(pos, scroll_y, t.view_h, t.max_h)
    }

    /// `RecalculateGlyphList` → `ResizeScrollableArea` for a one-line Text (`widgets.md`
    /// §4.5.5 item 4): the paper = the glyph extent (one line record per line, each the
    /// font's line pitch tall) — kept for the bar-less clamp
    /// ([`ac_ui::UiManager::set_text_paper`]); item CE2.
    fn record_one_line_paper(&mut self, ti: usize, t: &TextLayout) {
        let extent_h = t.list.lines.iter().map(|l| l.height).sum();
        self.gameplay
            .set_text_paper(ti, (t.list.extent_w(), extent_h), (t.box_w, t.view_h));
    }

    /// `UIElement_Text::IsAtVerticalEnd` (`widgets.md` §4.5.5 item 1, A·R288): no glyphs →
    /// TRUE; else `IsPositionInView(count − 1)` — the LAST GLYPH in view, never a compare of
    /// the offset with `paper − box`.
    pub fn text_at_vertical_end(&mut self, ti: usize, text: &str) -> bool {
        match text.chars().count() {
            0 => true,
            n => self.text_position_in_view(ti, text, n - 1),
        }
    }

    /// `ScrollToPosition(pos)` for the Text at `ti` holding `text` (§4.5.5 item 3, the
    /// multi-line arm): the new `scrollY` from [`ac_ui::caret::GlyphList::scroll_y_to_position`]
    /// (bottom edge when the line is below the view, else its top), then `SetScrollableXY(x,
    /// y, FALSE)` — each axis clamped to `[0, paper − box]` in pixels, the offset set
    /// exactly and the Text's bar moved to match. So `ScrollToPosition(count)` lands on
    /// exactly `paper − box`. Answers whether the scroll moved. (`x = max(0,
    /// m_iScrollableWidth − viewW)`: a wrapping Text's paper is its box wide, so x is 0.)
    pub fn text_scroll_to_position(&mut self, ti: usize, text: &str, pos: usize) -> bool {
        if pos > text.chars().count() {
            return false;
        }
        let Some(t) = self.text_layout(ti, text) else {
            return false;
        };
        let Some(wp) = self.wprops else {
            return false;
        };
        let (now_x, now_y) = self.gameplay.elements[ti].scroll_offset;
        if t.one_line {
            // §4.5.5 item 3's ONE-LINE arm (item CE2): `y = max(paperH − viewH, 0)`; `x` the
            // right-edge or the glyph's own; then the same clamp to `[0, paper − box]`.
            self.record_one_line_paper(ti, &t);
            let extent_h: i32 = t.list.lines.iter().map(|l| l.height).sum();
            let y = (extent_h + t.marg_v - t.view_h).max(0);
            let x = t.list.scroll_x_to_position(pos, now_x, t.box_w);
            return self.gameplay.set_scrollable_xy(&wp, ti, x, y);
        }
        let y = t.list.scroll_y_to_position(pos, now_y, t.view_h, t.max_h);
        self.gameplay.set_scrollable_xy(&wp, ti, 0, y)
    }

    /// [`UiEnv::text_position_in_view`] for a Text of `mgr` — the creator's name / value
    /// Texts and the Save As field (`widgets.md` §4.5.4 item 4 step 4, U187 → item UIRES1):
    /// `IsPositionInView(pos)` at the element's current scroll, a one-line Text's paper
    /// recorded on the way.
    pub fn text_position_in_view_in(
        &mut self,
        mgr: &mut UiManager,
        ti: usize,
        text: &str,
        pos: usize,
    ) -> bool {
        let Some(t) = self.text_layout_in(mgr, ti, text) else {
            return true;
        };
        let (scroll_x, scroll_y) = mgr.elements[ti].scroll_offset;
        if t.one_line {
            Self::record_one_line_paper_in(mgr, ti, &t);
            return t.list.is_position_in_view_x(pos, scroll_x, t.box_w);
        }
        t.list.is_position_in_view(pos, scroll_y, t.view_h, t.max_h)
    }

    /// [`UiEnv::text_scroll_to_position`] for a Text of `mgr` (item UIRES1): the same
    /// `ScrollToPosition(pos)` — the one-line x arm or the multi-line y arm, then
    /// `SetScrollableXY` clamped to `[0, paper − box]` on that tree's element.
    pub fn text_scroll_to_position_in(
        &mut self,
        mgr: &mut UiManager,
        ti: usize,
        text: &str,
        pos: usize,
    ) -> bool {
        if pos > text.chars().count() {
            return false;
        }
        let Some(t) = self.text_layout_in(mgr, ti, text) else {
            return false;
        };
        let Some(wp) = self.wprops else {
            return false;
        };
        let (now_x, now_y) = mgr.elements[ti].scroll_offset;
        if t.one_line {
            Self::record_one_line_paper_in(mgr, ti, &t);
            let extent_h: i32 = t.list.lines.iter().map(|l| l.height).sum();
            let y = (extent_h + t.marg_v - t.view_h).max(0);
            let x = t.list.scroll_x_to_position(pos, now_x, t.box_w);
            return mgr.set_scrollable_xy(&wp, ti, x, y);
        }
        let y = t.list.scroll_y_to_position(pos, now_y, t.view_h, t.max_h);
        mgr.set_scrollable_xy(&wp, ti, 0, y)
    }

    /// [`UiEnv::record_one_line_paper`] on another tree's manager.
    fn record_one_line_paper_in(mgr: &mut UiManager, ti: usize, t: &TextLayout) {
        let extent_h = t.list.lines.iter().map(|l| l.height).sum();
        mgr.set_text_paper(ti, (t.list.extent_w(), extent_h), (t.box_w, t.view_h));
    }

    /// The line records `MoveCursor` walks for the Text at `ti` holding `text` (`widgets.md`
    /// §4.5.4 item 3): the glyph list the draw lays out, its justification and its box width.
    pub fn text_glyph_lines(
        &mut self,
        ti: usize,
        text: &str,
    ) -> Option<(ac_ui::caret::GlyphList, u32, i32)> {
        let t = self.text_layout(ti, text)?;
        Some((t.list, t.h_just, t.box_w))
    }

    /// [`UiEnv::text_glyph_lines`] for a Text of `mgr` (item PS1).
    pub fn text_glyph_lines_in(
        &mut self,
        mgr: &UiManager,
        ti: usize,
        text: &str,
    ) -> Option<(ac_ui::caret::GlyphList, u32, i32)> {
        let t = self.text_layout_in(mgr, ti, text)?;
        Some((t.list, t.h_just, t.box_w))
    }

    /// [`UiEnv::text_position_from_xy`] for a Text of `mgr` (item PS1): `DeterminePositionFromXY`
    /// over the glyph list its draw lays out.
    pub fn text_position_from_xy_in(
        &mut self,
        mgr: &UiManager,
        ti: usize,
        text: &str,
        x: i32,
        y: i32,
    ) -> Option<usize> {
        let t = self.text_layout_in(mgr, ti, text)?;
        Some(ac_ui::caret::determine_position_from_xy(
            &t.list,
            x - t.rect.x - t.marg_l,
            y - t.rect.y - t.marg_u,
            mgr.elements[ti].scroll_offset,
            t.marg_l,
            t.h_just,
            t.box_w,
        ))
    }

    /// `PreviousPage` / `NextPage` on a focused Text (§4.5.4 item 3): `ScrollPage(up)` —
    /// [`ac_ui::tree::UiManager::text_scroll_page`], the width-derived page of §4.5.5 item 5
    /// — then `DeterminePositionFromXY(0, 0)`, the first glyph at the NEW top-left. `None`
    /// when the Text cannot be laid out.
    pub fn text_scroll_page(&mut self, ti: usize, text: &str, down: bool) -> Option<usize> {
        self.gameplay.text_scroll_page(ti, !down);
        let t = self.text_layout(ti, text)?;
        Some(ac_ui::caret::determine_position_from_xy(
            &t.list,
            0,
            0,
            self.gameplay.elements[ti].scroll_offset,
            t.marg_l,
            t.h_just,
            t.box_w,
        ))
    }

    /// The layout a Text's caret law reads: the glyph list the draw lays out (its font,
    /// its text box, wrapping unless `one_line`), its screen box, margins and
    /// justification. `None` when the Text has no font to lay out with.
    fn text_layout(&mut self, ti: usize, text: &str) -> Option<TextLayout> {
        let style = self.text_style_of(&self.gameplay, ti);
        let rect = self.gameplay.abs_rect(ti);
        self.layout_from(style, rect, text)
    }

    /// [`UiEnv::text_layout`] for a Text in ANOTHER tree — the creator's (item PS1: the
    /// pre-world screens' edit Texts take the same caret law, `widgets.md` §4.5.4).
    fn text_layout_in(&mut self, mgr: &UiManager, ti: usize, text: &str) -> Option<TextLayout> {
        let style = self.text_style_of(mgr, ti);
        let rect = mgr.abs_rect(ti);
        self.layout_from(style, rect, text)
    }

    /// The Text at `ti` of `mgr` as the draw resolves its style.
    fn text_style_of(&self, mgr: &UiManager, ti: usize) -> ac_ui::draw::TextStyle {
        let ctx = DrawCtx {
            origin: (0, 0),
            text_props: TextProps::from_master(&self.mp),
            strings: Some(&self.strings),
            cell_chrome: None,
            scopes: &self.scope_hosts,
            alpha_of: None,
        };
        ac_ui::draw::resolve_text_style(&ctx, &mgr.elements[ti])
    }

    /// The layout from a resolved style and the Text's screen box.
    fn layout_from(
        &mut self,
        style: ac_ui::draw::TextStyle,
        rect: Rect,
        text: &str,
    ) -> Option<TextLayout> {
        let atlas = self.font(style.font?)?;
        // Item UM5: a character the font lacks is laid out from the fallback, as drawn.
        let fb = ac_ui::text::fallback_for(&atlas, text, |d| self.font(d));
        let [ml, mr, mt, mb] = style.margins;
        let box_w = (rect.w - ml - mr).max(1);
        Some(TextLayout {
            list: ac_ui::caret::GlyphList::build(
                ac_ui::text::GlyphFonts::new(&atlas, fb.as_deref()),
                text,
                box_w,
                !style.one_line,
            ),
            rect,
            marg_l: ml,
            marg_u: mt,
            h_just: style.h_just,
            box_w,
            view_h: rect.h - mt - mb,
            max_h: atlas.font.max_char_height as i32,
            one_line: style.one_line,
            marg_v: mt + mb,
        })
    }

    /// `ui/chat.md` §5.1.1: window `wid`'s log element's `UICore_Text_tag_font_colors`
    /// as its property chain resolves it (the log's base authors `[0xFF00B200]`).
    pub fn chat_tag_font_colors(&self, wid: u32) -> Vec<u32> {
        let (Some(els), Some(name)) = (
            self.chat_log_of(wid),
            self.text_props().and_then(|tp| tp.tag_colors),
        ) else {
            return Vec::new();
        };
        let el = &self.gameplay.elements[els.log];
        ac_ui::draw::color_array(el, ac_ui::draw::effective_state(el, None), name)
    }

    /// `ChatInterface::PostInit`'s two writes on the log element (`ui/chat.md` §4):
    /// `BuildChatColorLookupTable` — the 34-entry `UICore_Text_font_colors` array
    /// indexed by chat type — and then the font body with the current pair
    /// ([`UiEnv::chat_font_settings_changed`], §4.2).
    pub fn chat_post_init(&mut self, face: u32, size: u32) {
        let Some(tp) = self.text_props() else { return };
        let colors: Vec<BaseProperty> = crate::chatscroll::FONT_COLORS
            .iter()
            .map(|&c| BaseProperty {
                name: tp.colors,
                value: Some(PropValue::Color(c)),
            })
            .collect();
        for (_, wid) in self.chat_windows() {
            let Some(els) = self.chat_log_of(wid) else {
                continue;
            };
            // `panels.md` §6.8.2: the new-text indicator's state 1 is a §3.5 program
            // (the blink), and its resolved default state 0 leaves it unstyled —
            // it "draws nothing until first shown".
            if let Some(ind) = els.indicator {
                self.gameplay.adopt_media_machine(ind);
            }
            self.gameplay
                .set_prop_marked(els.log, tp.colors, PropValue::Array(colors.clone()));
        }
        self.chat_font_settings_changed(face, size);
    }

    /// `ChatInterface::RecvNotice_FontSettingsChanged(face, size)` (`ui/chat.md` §4.2), on
    /// every chat window: a range guard (either > 5 → nothing); the mapper
    /// ([`UiEnv::chat_fonts`], master row 2 → `UI_ChatFonts`); the key `Chat_<Face>_<Size>`
    /// from the client's own words; name → enum (`_stricmp`, `m_EnumToName` then the
    /// internal table), enum → DID (`m_EnumToID` then internal), the FONT; then the LOG
    /// only takes it (`ChangeExistingTextToNewFont` + `SetFontDIDWithoutChangingExistingText`
    /// — the runs re-raster with it; the entry keeps its authored font). **Any miss
    /// changes nothing**: the log keeps the font it has (the authored `0x40000000` until
    /// a first success). Answers the DID applied.
    pub fn chat_font_settings_changed(&mut self, face: u32, size: u32) -> Option<u32> {
        if face > 5 || size > 5 {
            return None;
        }
        let (f, s) = (
            crate::prefs::font_face_name(face)?,
            crate::prefs::font_size_name(size)?,
        );
        let did = self.chat_font_did(&format!("Chat_{f}_{s}"))?;
        self.font(did)?;
        let tp = self.text_props()?;
        for (_, wid) in self.chat_windows() {
            let Some(els) = self.chat_log_of(wid) else {
                continue;
            };
            self.gameplay
                .set_prop_marked(els.log, tp.font, PropValue::DataFile(did));
        }
        Some(did)
    }

    /// §4.2 steps 4–5: `NameToEnum` (case-insensitive, the public then the internal
    /// name table) and `EnumToDID` (the public then the internal id table).
    fn chat_font_did(&self, name: &str) -> Option<u32> {
        let map = self.chat_fonts.as_ref()?;
        let e = map
            .enum_to_name
            .entries
            .iter()
            .chain(map.enum_to_name_internal.entries.iter())
            .find(|(_, n)| n.eq_ignore_ascii_case(name.as_bytes()))
            .map(|(e, _)| *e)?;
        map.did_for(e)
            .or_else(|| map.enum_to_id_internal.get(e).copied())
    }

    /// The title a chat window currently carries (§5.4.7) — `None` for the
    /// main window, which authors no title Text and is never stamped.
    pub fn chat_window_title(&self, wid: u32) -> Option<String> {
        let entry = self.text_props()?.entry;
        let w = self.window(wid)?;
        let t = self.gameplay.find_in_subtree(w, CHAT_WINDOW_TITLE)?;
        match self.gameplay.elements[t].inq_property(entry) {
            Some(PropValue::String(b)) => Some(ac_types::cp1252::decode(b).into_owned()),
            _ => None,
        }
    }

    /// `gmPaperDollUI::UpdateAetheria` (`panels.md` §6.3): each sigil slot's
    /// WHOLE element is visible iff its bit of `AetheriaBitfield` (PropertyInt
    /// 322) is set — a locked slot draws nothing, an unlocked empty one its
    /// EMPTY-state silhouette from its own ItemSlot root.
    pub fn set_aetheria(&mut self, bitfield: i32) {
        for (i, &id) in panels::paperdoll::SIGIL_SLOTS.iter().enumerate() {
            if let Some(e) = self.gameplay.get_element(id) {
                self.gameplay
                    .set_visible(e, bind::sigil_visible(bitfield, i));
            }
        }
    }

    /// The window's inner size changed (or was first known): re-anchor the
    /// whole classic_gameplay tree against it (`widgets.md` §3.6 — the
    /// manager-root resize cascades the edge-word remap down every element;
    /// mode-0 boxes stay) and compose at that size from now on.
    pub fn set_display(&mut self, w: u32, h: u32) {
        let (w, h) = (w.max(1), h.max(1));
        self.display = (w, h);
        self.gameplay.set_display(w as i32, h as i32);
    }

    /// **The world's viewport rectangle** — `ui/panels.md` §5.3.9 (A·R329, item VP1):
    /// `RenderUI::RecalculateClampedPosition` computes `ComputeGameViewport`'s rect
    /// (`widgets.md` §3.6: the display clamped past every shown element declaring the
    /// clamp property) and sends notice `0x186AD`, whose subscriber
    /// `gmSmartBoxUI::RecvNotice_UpdateGameView` ignores the notice's numbers and sets the
    /// device viewport to **the SBOX element's own screen box** — it runs last, so while
    /// the SBOX (`0x1000049A`) exists its box IS the viewport, and a resize or move of it
    /// (its Resizebars, a stored placement, the `<SBOX>` layout line) moves the world.
    /// Every world consumer — the plan's `base` and aspect, the pass viewport, the
    /// projection, the portal-view planes, the pick, the captures — reads this.
    ///
    /// Without an SBOX the clamp result stands (the pre-VP1 arm; classic_gameplay
    /// declares no clamper, so it is the full display).
    ///
    /// **Item SBOXVP1** (`ui/panels.md` §5.3.9.1, `render/pipeline.md` §3.4, A·R537): either
    /// arm's rectangle is what retail hands `RenderDevice::SetViewport`, which clips it to the
    /// render target — the back buffer, `display` here — BEFORE the aspect, the D3D viewport,
    /// the projection and the pick read it ([`set_viewport_clip`]). The SBOX ELEMENT keeps
    /// its restored size (§5.3.9.1 item 1: the restore clamps the position, never the size),
    /// so a stored 2560×1440 box on a 1920×1080 presentation is a 2560×1440 element at (0, 0)
    /// and a 1920×1080 world viewport.
    pub fn game_viewport(&self) -> Rect {
        // DERIVED: §5.3.9 UNKNOWN (a) — the SBOX's default rectangle before any placement
        // exists is not re-read as a size; this client takes the DAT's own anchoring
        // (edges 1/1/1/1 on the gameplay root → the full display), which is what its
        // authored box resolves to here.
        let r = if let Some(i) = self.gameplay.get_element(SMARTBOX_3D) {
            self.gameplay.abs_rect(i)
        } else {
            match self.clamp_prop {
                Some(p) => self.gameplay.game_viewport(p),
                None => Rect {
                    x: 0,
                    y: 0,
                    w: self.display.0 as i32,
                    h: self.display.1 as i32,
                },
            }
        };
        set_viewport_clip(r, self.display.0, self.display.1)
    }

    /// `IconData::RenderIcons`' inputs for one known object → (icon, layers)
    /// (`widgets.md` §4.2, `bind::render_icon`).
    pub fn render_icon(
        &self,
        o: &crate::KnownObject,
        is_the_player: bool,
    ) -> Option<(u32, IconLayers)> {
        let backgrounds = |row: u32| self.icon_backgrounds.get(&row).copied();
        let effects = |row: u32| self.icon_effects.get(&row).copied();
        bind::render_icon(
            &bind::IconInputs {
                is_the_player,
                icon: o.icon_id.filter(|&d| d != 0),
                item_type: o.object_type,
                underlay: o.icon_underlay,
                overlay: o.icon_overlay,
                effects: o.effects,
            },
            &bind::IconMaps {
                player_icon: self.player_icon,
                backgrounds: &backgrounds,
                effects: &effects,
            },
        )
    }

    /// The docked region's shown tab, as its element id — READ off the tree
    /// (`panels.md` §5.4.3). `None` while the region is idle. The tree is
    /// the one source of truth: this client keeps no index model of "what is
    /// open" beside it.
    pub fn shown_tab_id(&self) -> Option<u32> {
        let tab = self.docked.shown_tab(&self.gameplay, &self.input)?;
        Some(self.gameplay.elements[tab].desc.element_id)
    }

    /// Is this element on screen — its own bit set and every ancestor's too?
    /// For an engine Panel's page (`widgets.md` §4.4) that is exactly "this
    /// is the open page of a shown host", because the sender role clears
    /// every page bit under a hidden one.
    pub fn shown(&self, element_id: u32) -> bool {
        self.gameplay
            .get_element(element_id)
            .is_some_and(|i| self.gameplay.is_shown(i))
    }

    /// `UIElementManager::DoVisibilityToggleAction` (§3.16.3) + the 0x18
    /// listeners (§3.16.4 / §5.4.3): every element the DAT registered for
    /// `action` flips by its toggle type; each flip that is one of the
    /// docked region's tabs runs the gmPanelUI policy. Returns the flips so
    /// the caller can persist window visibility (§5.3.3).
    pub fn toggle(&mut self, action: u32) -> Vec<Flip> {
        let flips = ac_ui::toggles::do_visibility_toggle_action(
            &mut self.gameplay,
            self.wprops.as_ref(),
            &self.toggles,
            action,
        );
        for &f in &flips {
            self.docked
                .on_flip(&mut self.gameplay, &self.input, self.wprops.as_ref(), f);
        }
        flips
    }

    /// `gmPanelUI::RecvNotice_SetPanelVisibility` by PanelID (§5.4.3).
    pub fn set_panel_visible(&mut self, pid: u32, shown: bool) {
        self.docked.recv_set_panel_visibility(
            &mut self.gameplay,
            &self.input,
            self.wprops.as_ref(),
            pid,
            shown,
        );
    }

    /// The action the DAT registered for an element (its 0x57 row).
    pub fn toggle_action_of(&self, element_id: u32) -> Option<u32> {
        let i = self.gameplay.get_element(element_id)?;
        self.toggles.action_of(i)
    }

    /// `panels.md` §5.4.4: a toolbar / chat-band button is lit IFF what it
    /// toggles is the shown one — the panel's visibility, never the press.
    ///
    /// **Item UF1**: `gmToolbarUI::RecvNotice_SetPanelVisibility` / `gmMainChatUI::…` run on
    /// the notice a visibility FLIP sends, so the lamps are re-lit only when a flip happened
    /// (`UiManager::visibility_rev` moved), the shown panel changed, the tree's shape changed
    /// (the lamps re-resolved) or a held press was released (a flip during it skipped that
    /// Button, state 3) — never on a frame none of those happened. `pressed` = the Button a
    /// press holds ([`ac_ui::input::Mouse::pressed_button`]).
    pub fn illuminate(&mut self, pressed: Option<usize>) {
        let rev = self.gameplay.structure_rev;
        if self.lamps.as_ref().map(|(r, _)| *r) != Some(rev) {
            let lamps = ac_ui::toggles::lamps(&self.gameplay, &self.input, &self.toggles);
            self.lamps = Some((rev, lamps));
            self.lamps_lit_for = None;
        }
        let key = (self.gameplay.visibility_rev, self.docked.shown(), pressed);
        if self.lamps_lit_for == Some(key) {
            return;
        }
        self.lamps_lit_for = Some(key);
        if let Some((_, lamps)) = &self.lamps {
            ac_ui::toggles::light(&mut self.gameplay, lamps, key.1);
        }
    }

    /// `panels.md` §6.12: enter each indicator's law state from the live
    /// inputs, through the Button's `SetState` with `mouse`'s pressed byte and
    /// over bit (item EF1). Returns element index → the law state, for the
    /// ghosted click gate.
    pub fn set_indicators(
        &mut self,
        inputs: &bind::indicator::IndicatorInputs,
        mouse: &ac_ui::input::Mouse,
    ) -> HashMap<usize, u32> {
        let mut out = HashMap::new();
        let rev = self.gameplay.structure_rev;
        if self.indicator_els.as_ref().map(|(r, _)| *r) != Some(rev) {
            let els = panels::indicators::indicator_elements(&self.gameplay)
                .into_iter()
                .filter_map(|(t, id)| Some((t, self.gameplay.get_element(id)?)))
                .collect();
            self.indicator_els = Some((rev, els));
        }
        let els = self
            .indicator_els
            .as_ref()
            .map(|(_, e)| e.clone())
            .unwrap_or_default();
        for (t, i) in els {
            let fx_type = match self
                .effects_type_prop
                .and_then(|p| self.gameplay.elements[i].inq_property(p))
            {
                Some(PropValue::Enum(v)) | Some(PropValue::Integer(v)) => *v,
                _ => 0,
            };
            let Some(state) = bind::indicator::state_for(t, fx_type, inputs) else {
                continue;
            };
            out.insert(i, state);
            // The law's write through the Button's `SetState` (`widgets.md` §4.4.3 item 1,
            // item EF1) — pressed or not, as retail: a press never holds the law back, and
            // a release never puts it back (§4.4.4 item 3); it returns on its own notice.
            mouse.set_indicator_state(&mut self.gameplay, i, state);
        }
        out
    }

    /// The docked region's tab element for a `UICore_Element_PanelID`
    /// (§5.2) — the tree node a launched window lives under.
    pub fn panel_tab(&self, pid: u32) -> Option<usize> {
        self.docked.tab_of(&self.gameplay, &self.input, pid)
    }

    /// The tab's element id (the scope host / `EffectsWindow::root` key).
    pub fn panel_tab_id(&self, pid: u32) -> Option<u32> {
        self.panel_tab(pid)
            .map(|t| self.gameplay.elements[t].desc.element_id)
    }

    /// The window root carrying `UI_Chat_WindowID == wid`.
    pub fn window(&self, wid: u32) -> Option<usize> {
        self.windows
            .iter()
            .find(|(w, _)| *w == wid)
            .map(|(_, i)| *i)
    }

    /// Every window's `UpdateLockedStatus` — the answers to global **0xD** (`panels.md`
    /// §5.3.8's `@lockui` paragraph, `framework.md` §4.1): each floaty window swaps its
    /// Dragbar / Resizebar set for the hidden locked twins (§5.3.2) — a hidden bar is not
    /// hit-tested, so nothing drags or resizes, and the twin draws the same border — the
    /// SmartBox hides its eight border / corner resize elements (shown again unlocked), and
    /// the radar puts its lock button in state `0x10000063` (locked; `0x10000064` unlocked)
    /// and hides its drag button.
    pub fn set_lock_ui(&mut self, locked: bool) {
        let chrome = &self.lock_chrome;
        for &(bar, twin) in &chrome.pairs {
            self.gameplay.set_visible(bar, !locked);
            self.gameplay.set_visible(twin, locked);
        }
        for &bar in &chrome.smartbox_borders {
            self.gameplay.set_visible(bar, !locked);
        }
        if let Some(drag) = chrome.radar_drag {
            self.gameplay.set_visible(drag, !locked);
        }
        if let Some(button) = chrome.radar_lock {
            let state = if locked {
                RADAR_LOCKED_STATE
            } else {
                RADAR_UNLOCKED_STATE
            };
            self.gameplay.set_state(button, state);
        }
    }

    /// Does a display point land inside a (visible) element's CURRENT box
    /// (`widgets.md` §3.6 — the anchored box, in window pixels)?
    pub fn hit(&self, id: u32, canvas: (i32, i32)) -> bool {
        let Some(i) = self.gameplay.get_element(id) else {
            return false;
        };
        if !self.gameplay.elements[i].visible {
            return false;
        }
        let r = self.gameplay.abs_rect(i);
        (r.x..r.x + r.w).contains(&canvas.0) && (r.y..r.y + r.h).contains(&canvas.1)
    }

    /// The paperdoll "Slots" toggle (`panels.md` §6.3's slot checkbox): the
    /// checkbox enters its checked/normal look (§4.4 states 6/1), the doll
    /// viewport hides while the nine armour-coverage slots show, or back.
    pub fn set_slots(&mut self, shown: bool) {
        set_paperdoll_slots(&mut self.gameplay, shown);
    }

    /// A Button's enabled look (`widgets.md` §4.4): state 1 normal, else the
    /// ghosted state 0xD — the greyed frame and label.
    /// §6.18's strip: show or hide the entry box + slider together, put the
    /// slider on `splitSize / maxSplitSize` (`UICore_Scrollbar_position`), and
    /// give the selected-object Field its stack / non-stack look.
    ///
    /// `enter_state` is what separates the two callers. Only
    /// `HandleSelectionChanged` drives the Field through `UIElement::SetState`;
    /// the entry box's own commit (`ListenToElementMessage`, element message
    /// 0x2F) re-positions the slider and touches no state at all. Re-entering
    /// the state there would restart §6.1.1's quarter-second program, so a
    /// player typing a quantity would flash the green plate again.
    pub fn set_stack_strip(
        &mut self,
        strip: &bind::split::SplitStrip,
        selection: bool,
        enter_state: bool,
    ) {
        for id in [panels::toolbar::STACK_ENTRY, panels::toolbar::STACK_SLIDER] {
            if let Some(i) = self.gameplay.get_element(id) {
                self.gameplay.set_visible(i, strip.shown);
            }
        }
        if strip.shown {
            if let Some(sb) = self.gameplay.get_element(panels::toolbar::STACK_SLIDER) {
                ac_ui::input::scroll_commit(
                    &mut self.gameplay,
                    sb,
                    &self.input.scroll,
                    strip.position(),
                );
            }
        }
        if enter_state {
            if let Some(f) = self.gameplay.get_element(panels::toolbar::SEL_FIELD) {
                // The stack look (0x1000000C) vs a plain target (0x1000000B);
                // with no selection at all the Field keeps its authored default.
                let state = match (selection, strip.shown) {
                    (false, _) => 0,
                    (true, true) => bind::split::SEL_FIELD_STACK,
                    (true, false) => bind::split::SEL_FIELD_PLAIN,
                };
                self.gameplay.set_state(f, state);
            }
        }
    }

    /// The tree index of an element id (the dispatcher and the split strip
    /// both address elements that way).
    pub fn index_of(&self, id: u32) -> Option<usize> {
        self.gameplay.get_element(id)
    }

    /// A dialog's own draw list (`framework.md` §4.2): the same walk as the
    /// HUD's, over the dialog's separate tree, in display coordinates — so
    /// the two lists compose onto one canvas, the dialog last.
    pub fn dialog_items(&self, d: &ac_ui::dialog::OpenDialog) -> Vec<ac_ui::draw::DrawItem> {
        // The texts are written into the dialog's tree at its build (item DD1).
        self.root_items(&d.mgr, d.root)
    }

    /// Any separate ROOT tree's draw list (a dialog, the talk-focus popup — item CT2): the
    /// HUD's walk over that tree, in display coordinates, its texts already in the tree.
    pub fn root_items(&self, mgr: &UiManager, root: usize) -> Vec<ac_ui::draw::DrawItem> {
        let ctx = DrawCtx {
            origin: (0, 0),
            text_props: TextProps::from_master(&self.mp),
            strings: Some(&self.strings),
            cell_chrome: None,
            scopes: &[],
            alpha_of: None,
        };
        build_draw_list(mgr, root, &ac_ui::binding::NoBindings, &ctx)
    }

    pub fn set_button(&mut self, id: u32, enabled: bool) {
        if let Some(i) = self.gameplay.get_element(id) {
            // `UIElement_Button::SetState` — `0xD` ghosts (`widgets.md` §4.4.3).
            self.gameplay.set_button_state(
                i,
                if enabled {
                    ac_ui::draw::BUTTON_NORMAL
                } else {
                    STATE_GHOSTED
                },
            );
        }
    }

    /// An option checkbox's look: checked (state 6) or normal (1) — the
    /// box art child inherits the state (§4.4's boolean_button toggle).
    pub fn set_check(&mut self, id: u32, on: bool) {
        // Item FX7 — `widgets.md` §4.12: a checkbox is a boolean Button whose Refresh is
        // `SetAttribute_Bool(0xE, on)` → `UpdateState_` (§4.4.4) — the lamp computed from the
        // Button's own `highlighted`, so a hover never turns it off.
        if let Some(i) = self.gameplay.get_element(id) {
            if ac_ui::tree::is_button_family(self.gameplay.elements[i].widget) {
                self.gameplay.set_highlighted(i, on);
            } else {
                self.gameplay.set_state(
                    i,
                    if on {
                        ac_ui::draw::BUTTON_CHECKED
                    } else {
                        ac_ui::draw::BUTTON_NORMAL
                    },
                );
            }
        }
    }

    /// Re-sync a ListBox's row clones to `count` rows (`widgets.md` §4.3)
    /// when the count changed since the last sync — and the first time.
    pub fn sync_list(&mut self, list_id: u32, count: usize) {
        if self.list_counts.get(&list_id) == Some(&count) {
            return;
        }
        let Some(wp) = self.wprops else { return };
        let Some(li) = self.gameplay.get_element(list_id) else {
            return;
        };
        match self.gameplay.listbox_set_items(&self.set, &wp, li, count) {
            Ok(_) => {
                self.list_counts.insert(list_id, count);
            }
            Err(e) => println!("list {list_id:#x}: {e}"),
        }
    }

    /// [`UiEnv::sync_list`] with a `entry_templates` INDEX per row
    /// (`widgets.md` §4.3's `AddItemFromTemplateList(i)`): the §6.2 stat list
    /// mixes §4.6 stat rows with the four DAT section headers, so its rows
    /// are not all clones of the same template. Re-synced when the SHAPE
    /// changes, not merely the count.
    ///
    /// Addressed by tree INDEX, because the §6.2 scaffold layout 0x21000045
    /// is base-referenced by BOTH classic_attribute and classic_skill: the
    /// gameplay tree carries **two** elements with the list's id, one per
    /// page, and syncing "the first one" leaves whichever page is showing
    /// empty — which is exactly what the first live run of this work did.
    pub fn sync_list_from_at(&mut self, list: usize, templates: &[usize]) {
        if self
            .list_templates_at
            .get(&list)
            .is_some_and(|t| t == templates)
        {
            return;
        }
        let Some(wp) = self.wprops else { return };
        match self
            .gameplay
            .listbox_set_items_from(&self.set, &wp, list, templates)
        {
            Ok(_) => {
                self.list_templates_at.insert(list, templates.to_vec());
                self.list_counts_at.insert(list, templates.len());
            }
            Err(e) => println!("list #{list}: {e}"),
        }
    }

    /// [`UiEnv::sync_list`] for a ListBox addressed by tree INDEX — the two
    /// §6.15 effects windows carry the same list element id.
    pub fn sync_list_at(&mut self, list: usize, count: usize) {
        if self.list_counts_at.get(&list) == Some(&count) {
            return;
        }
        let Some(wp) = self.wprops else { return };
        match self.gameplay.listbox_set_items(&self.set, &wp, list, count) {
            Ok(_) => {
                self.list_counts_at.insert(list, count);
            }
            Err(e) => println!("list #{list}: {e}"),
        }
    }

    /// `widgets.md` §4.8 for an **ItemList**: publish the grid's paper size
    /// (§4.3's `ResizeScrollableArea`) against the list's own box, which is
    /// what decides whether the bar it names has anything to scroll.
    ///
    /// Without this, every ItemList bar drew unconditionally — including the
    /// side-pack column's, whose seven fixed cells fill its seven-cell list
    /// exactly and can never overflow at any size the panel takes. The law
    /// hides it wherever the content fits, so it stays right when the user
    /// resizes; clamping the panel's minimum size would not.
    pub fn sync_item_scrollable(&mut self, list_id: u32, bound: usize) {
        let Some(li) = self.gameplay.get_element(list_id) else {
            return;
        };
        self.sync_item_scrollable_at(li, list_id, bound);
    }

    /// [`UiEnv::sync_item_scrollable`] for an element by INDEX — the spell bar's eight bank
    /// lists share one element id, and each has its own content (item SB2). `list_id` names
    /// the cell chrome.
    pub fn sync_item_scrollable_at(&mut self, li: usize, list_id: u32, bound: usize) {
        let Some(wp) = self.wprops else { return };
        let Some(chrome) = self.cell_chrome.get(&list_id).copied() else {
            return;
        };
        let rect = self.gameplay.elements[li].rect;
        let content =
            ac_ui::draw::item_grid_extent(&self.gameplay.elements[li], rect, chrome, bound);
        // §4.8: an ItemList is a ListBox — its step is `paper / (columns or rows)`, the
        // average cell (every cell here is the ItemSlot root's size), capped at the box.
        let step = (
            chrome.w.max(1).min(rect.w.max(1)),
            chrome.h.max(1).min(rect.h.max(1)),
        );
        self.gameplay.scrollable_update(&wp, li, content, step);
    }

    /// `widgets.md` §4.8 for a **Text** — the examination window's item body
    /// (`0x1000013C`) is a scrolled Text with its own bar `0x1000013D`, and
    /// nothing else in this HUD is.
    ///
    /// The measuring and the publish are `ac_ui::draw::sync_text_scrollable`
    /// (`03-CANON.md`) — the one place a Text's paper size is computed, shared
    /// with the creator's two scrolled Texts. This side is only the lookup:
    /// which element, which resolved style, which font atlas.
    pub fn sync_text_scrollable(&mut self, text_id: u32, spans: &[(String, u32)]) {
        let Some(ti) = self.gameplay.get_element(text_id) else {
            return;
        };
        self.sync_text_scrollable_at(ti, spans);
    }

    /// [`UiEnv::sync_text_scrollable`] for an element by INDEX — the five chat logs
    /// share one element id and are told apart by their window subtree.
    pub fn sync_text_scrollable_at(&mut self, ti: usize, spans: &[(String, u32)]) {
        let Some(wp) = self.wprops else { return };
        let style = {
            let ctx = DrawCtx {
                origin: (0, 0),
                text_props: TextProps::from_master(&self.mp),
                strings: Some(&self.strings),
                cell_chrome: None,
                scopes: &self.scope_hosts,
                alpha_of: None,
            };
            ac_ui::draw::resolve_text_style(&ctx, &self.gameplay.elements[ti])
        };
        let Some(did) = style.font else { return };
        let Some(atlas) = self.font(did) else { return };
        let all: String = spans.iter().map(|(t, _)| t.as_str()).collect();
        let fb = ac_ui::text::fallback_for(&atlas, &all, |d| self.font(d));
        let glyphs = ac_ui::text::GlyphFonts::new(&atlas, fb.as_deref());
        ac_ui::draw::sync_text_scrollable(&mut self.gameplay, &wp, ti, &style, glyphs, spans);
    }

    /// The social panel's tree-side state, read off the live stores each
    /// compose: row clones per list, the monarch/patron field collapse, the
    /// §3.14.4 button laws, the option checkboxes, the fellowship frames.
    /// Every VALUE still crosses at draw time through the bindings — this
    /// only shapes the tree (structure, visibility, states).
    pub fn sync_social(&mut self, s: &SocialSync) {
        use panels::{allegiance, fellowship, friends};
        self.sync_list(allegiance::VASSAL_LIST, s.vassals);
        self.sync_list(fellowship::FELLOWS_LIST, s.fellows);
        // §6.5 (A·R531): the monarch Field is hidden when there is no monarch or
        // it is you; the patron Field when there is no patron or it is the
        // monarch (one PATRON/MONARCH field then). As monarch, neither shows.
        for (id, shown) in [
            (allegiance::MONARCH_FIELD, s.monarch_shown),
            (
                allegiance::PATRON_FIELD,
                s.has_patron && !s.patron_is_monarch,
            ),
        ] {
            if let Some(i) = self.gameplay.get_element(id) {
                self.gameplay.set_visible(i, shown);
            }
        }
        // `panels.md` §6.29 (item FE5): `UpdateBreakButton` (a patron), `UpdateSwearButton`
        // and `Update`'s Kick (`m_iidSelectedVassal`), re-evaluated on every pass — their
        // predicates are pure reads. The friends / squelch lists and buttons are written by
        // their panels' own notices (`play::friends`, item FR1).
        self.set_button(allegiance::BREAK_BUTTON, s.may_break);
        self.set_button(allegiance::SWEAR_BUTTON, s.may_swear);
        self.set_button(allegiance::KICK_BUTTON, s.may_kick);
        // The fellowship page's four option rows and the allegiance page's Ignore box follow
        // their option's notice and ReloadOptions (`panels.md` §6.5.3 / §6.5, items FW1 /
        // UIRES1: `App::option_rows_refresh`) — no per-pass read of the store.
        self.set_check(friends::APPEAR_OFFLINE_CHECKBOX, s.appear_offline);
        panels::fellowship::apply_membership(&mut self.gameplay, s.in_fellowship);
    }

    /// The classic_gameplay tree's draw list, off its real positions.
    ///
    /// `alphas` — `(root element id, opacity)` per chat window (`ui/chat.md` §5.2's
    /// fade): the value `SetMaterialOpacity` writes on that window's own surface, blended
    /// once when the finished surface is laid down (`widgets.md` §3.1.1).
    pub fn gameplay_items(
        &self,
        bindings: &dyn ac_ui::binding::Bindings,
        alphas: &[(u32, f32)],
    ) -> Vec<ac_ui::draw::DrawItem> {
        let cell_chrome = |id: u32| self.cell_chrome.get(&id).copied();
        let alpha_of = |id: u32| alphas.iter().find(|(e, _)| *e == id).map(|(_, a)| *a);
        let ctx = DrawCtx {
            origin: (0, 0),
            text_props: TextProps::from_master(&self.mp),
            strings: Some(&self.strings),
            cell_chrome: Some(&cell_chrome),
            scopes: &self.scope_hosts,
            alpha_of: Some(&alpha_of),
        };
        build_draw_list(&self.gameplay, self.gameplay_root, bindings, &ctx)
    }

    /// Item FT4: one owner's span of the gameplay list, rebuilt with the walk's inputs at it
    /// ([`ac_ui::draw::owner_items`]) and the same draw context as [`UiEnv::gameplay_items`].
    pub fn gameplay_owner_items(
        &self,
        owner: usize,
        octx: &ac_ui::draw::OwnerCtx,
        bindings: &dyn ac_ui::binding::Bindings,
        alphas: &[(u32, f32)],
    ) -> Vec<ac_ui::draw::DrawItem> {
        let cell_chrome = |id: u32| self.cell_chrome.get(&id).copied();
        let alpha_of = |id: u32| alphas.iter().find(|(e, _)| *e == id).map(|(_, a)| *a);
        let ctx = DrawCtx {
            origin: (0, 0),
            text_props: TextProps::from_master(&self.mp),
            strings: Some(&self.strings),
            cell_chrome: Some(&cell_chrome),
            scopes: &self.scope_hosts,
            alpha_of: Some(&alpha_of),
        };
        ac_ui::draw::owner_items(&self.gameplay, owner, octx, bindings, &ctx)
    }

    /// `Dialog::UpdatePopupSizeAndPosition` + the §4.2.1 modal law, applied
    /// once the dialog is built — both need what only this side has (the font
    /// behind element 0x3E, and `UICore_Element_blocks_clicks` resolved by
    /// spelling). It lives on `UiEnv` rather than on a screen because BOTH
    /// stages raise dialogs: the gameplay logout prompt and the selection
    /// screen's exit confirmation are the same §4.2 layer.
    pub fn fit_dialog(&mut self, dialogs: &mut ac_ui::dialog::DialogFactory, context: u32) {
        let ctx = DrawCtx {
            text_props: TextProps::from_master(&self.mp),
            ..Default::default()
        };
        let Some((text, width, font)) = dialogs.open().find(|d| d.context == context).map(|d| {
            let (w, font) = match d.mgr.get_element(ac_ui::dialog::TEXT) {
                Some(t) => (
                    d.mgr.elements[t].rect.w,
                    ac_ui::draw::resolve_text_style(&ctx, &d.mgr.elements[t]).font,
                ),
                None => (0, None),
            };
            (d.request.text.clone(), w, font)
        }) else {
            return;
        };
        // Lines stack at the font's `max_char_height` (`widgets.md` §4.5);
        // the message Text has no `one_line`, so it wraps.
        let height = match font.and_then(|f| self.font(f)) {
            Some(atlas) => {
                let fb = ac_ui::text::fallback_for(&atlas, &text, |d| self.font(d));
                let glyphs = ac_ui::text::GlyphFonts::new(&atlas, fb.as_deref());
                let pitch = atlas.font.max_char_height.max(1) as i32;
                let lines: usize = text
                    .split('\n')
                    .map(|para| ac_ui::text::wrap_words(glyphs, para, width).len())
                    .sum();
                pitch * lines as i32
            }
            None => 0,
        };
        let blocks = self.input.blocks_clicks;
        for d in dialogs.open_mut() {
            if d.context != context {
                continue;
            }
            if let Some(b) = blocks {
                ac_ui::dialog::apply_modal(d, b);
            }
            d.update_size_and_position(&|_, _| height);
        }
    }

    /// Item UM1: one RenderSurface, fetched through the RENDERSURFACE cache — linked only while a
    /// holder holds it (the elements' writes, item UM4); this fetch alone parks it.
    pub fn surface(&mut self, did: u32) -> Option<DecodedImage> {
        self.surfaces.fetch(&mut self.portal, did)
    }

    /// **Item UM4 — the media links the UI's writes posted, and the FIFO tick** (`world/memory.md`
    /// §3.2 S1 / S12, `world/objects.md` §3.8.0): `DBOCache::UseTime` at `now`, then each link an
    /// element's image write made or released since the last call (the one journal, shared by
    /// every tree). No tree is walked.
    pub fn apply_media_links(&mut self, now: f64) {
        self.surfaces.use_time(now);
        self.apply_posted_links();
    }

    /// The links posted since the last call, applied with no FIFO tick — for a draw outside the
    /// frame's (`compose_canvas`): item UM3, a font no holder has linked yet carries no layers.
    pub fn apply_posted_links(&mut self) {
        let (ops, glyphs) = {
            let mut t = self.global_table.borrow_mut();
            (t.links.take(), t.links.take_glyphs())
        };
        if !ops.is_empty() {
            self.surfaces.apply(&mut self.portal, ops);
        }
        // Item UM5: the Texts' glyph lists, after the links (a Text's own font link first); an
        // authored string-table text resolved through the tables the draw reads.
        if !glyphs.is_empty() {
            use ac_ui::media::GlyphText;
            let strings = &self.strings;
            let posts = glyphs
                .into_iter()
                .map(|g| {
                    let runs = g
                        .runs
                        .into_iter()
                        .filter_map(|(font, t)| match t {
                            GlyphText::Chars(s) => Some((font, s)),
                            GlyphText::Info(si) => {
                                ac_ui::draw::string_info_text_with(&si, Some(strings))
                                    .map(|s| (font, s))
                            }
                        })
                        .collect();
                    (g.holder, runs)
                })
                .collect();
            self.surfaces.apply_glyphs(&mut self.portal, posts);
        }
    }

    /// **Item UM4** — drag ghost `which` (0 item, 1 spell) holds the surfaces `items` name:
    /// at the drag's arming; an empty list at its end.
    pub fn hold_ghost(&mut self, which: usize, items: &[ac_ui::draw::DrawItem]) {
        self.surfaces
            .hold_ghost(&mut self.portal, which, draw_dids(items));
    }

    /// **Item UM3** — the FONT record `did` through the FONT cache (`world/memory.md` S12.1): in
    /// memory as it is, else a fetch no holder keeps (it parks). Its layers are linked only while
    /// an element holds the font (the journal, [`Self::apply_media_links`]); a reader of its
    /// glyph table alone (a measure, a wrap) needs none.
    pub fn font(&mut self, did: u32) -> Option<Arc<FontAtlas>> {
        self.surfaces.fetch_font(&mut self.portal, did)
    }

    /// Compose a set of panel draw lists into one RGBA canvas; `viewport`
    /// supplies the live pixels behind any Viewport hole (§4.7).
    pub fn compose_canvas(
        &mut self,
        items: &[ac_ui::draw::DrawItem],
        viewport: &mut dyn FnMut(u32, Rect) -> Option<Vec<u8>>,
    ) -> Vec<u8> {
        self.preload(items);
        self.apply_posted_links();
        let surfaces = &self.surfaces;
        compose_with(
            items,
            self.display.0,
            self.display.1,
            &mut |did| surfaces.get(&did).and_then(Option::as_ref),
            &mut |did| surfaces.font(did),
            viewport,
        )
    }

    /// Fonts and surfaces of a frame's lists, one `&mut self` at a time (as `compose_canvas`
    /// does). Item PF2: a reused gameplay list's are loaded already.
    pub fn preload_lists(&mut self, list: &HudDrawList) {
        for (tag, items) in &list.chunks {
            if *tag == crate::play::uiquads::TREE_GAMEPLAY && !list.gameplay_fresh {
                continue;
            }
            self.preload(items);
        }
    }

    /// Load every font and surface a draw list names (one `&mut self` at a time), so a
    /// raster can read them through shared borrows.
    pub fn preload(&mut self, items: &[ac_ui::draw::DrawItem]) {
        for it in items {
            let style = match it {
                ac_ui::draw::DrawItem::Text { style, .. }
                | ac_ui::draw::DrawItem::List { style, .. } => style,
                _ => continue,
            };
            if let Some(did) = style.font {
                self.font(did);
            }
        }
        for did in draw_dids(items) {
            self.surface(did);
        }
    }
}

/// Every RenderSurface a draw list names: an Image, an Icon's composite sources (§4.2's five,
/// §4.13's four, else the one picture — `IconComposite::sources`), an Overlay, §6.9.4's tinted
/// indicator art.
pub fn draw_dids(items: &[ac_ui::draw::DrawItem]) -> Vec<u32> {
    let mut out = Vec::new();
    for it in items {
        match it {
            ac_ui::draw::DrawItem::Image { surface, .. }
            | ac_ui::draw::DrawItem::Overlay { surface, .. }
            | ac_ui::draw::DrawItem::Tinted { surface, .. } => out.push(*surface),
            ac_ui::draw::DrawItem::Icon {
                surface, layers, ..
            } => out.extend(layers.sources(*surface)),
            _ => {}
        }
    }
    out
}

/// [`App::hud_draw_list`]'s answer: the draw list per tree, in composite order. The two
/// Viewport holes' scenes are not in it: the window draws them into the frame
/// ([`App::prepare_viewport_holes`]) and a capture reads them back (item DV1).
pub struct HudDrawList {
    /// Item INVUI1: each tree's list SHARED with its cache (a retained list reaches the draw
    /// without a copy).
    pub chunks: Vec<(u32, crate::play::uiframe::SharedList)>,
    /// **Item UIFRAME1** — each chunk's list generation (`uiframe::Chunk::generation`): the
    /// same number for the same kept list, `None` for a list built for this walk alone.
    pub generations: Vec<Option<u64>>,
    /// **Item UIFRAME1** — the owner spans this build spliced into the gameplay list.
    pub gameplay_splices: Vec<crate::play::uiframe::Splice>,
    /// Item PF2: the gameplay chunk was built this frame (false: the previous frame's list,
    /// reused because nothing marked — its fonts and surfaces are already loaded).
    pub gameplay_fresh: bool,
    /// **Item INVUI1** — every list is the previous frame's: the gameplay tree marked no
    /// owner, moved none and was not re-walked; every open dialog's list was reused and the
    /// open set is the last frame's; no talk-focus popup, tooltip or drag ghost (lists built
    /// whole each frame) is up. With no other mark, such a frame does no list work
    /// (`widgets.md` §3.1.5).
    pub unmarked: bool,
}

/// **Item PF2 — the gameplay tree's draw list, kept between frames.** `widgets.md` §3.1.5: a
/// frame that marked nothing draws nothing, and §3.2.3 draws only what a dirty rect touches.
/// The list is re-derived from the tree whenever an owner has a pending mark, the chat
/// windows' opacities (`alpha_of`, the one per-frame input that moves a quad without a mark,
/// §3.1.1) changed, or the tree's shape changed (`UiManager::structure_rev`); otherwise the
/// previous list is the same list, and the frame walks no tree.
pub struct HudListCache {
    /// (`structure_rev`, `visibility_rev`) the whole walk ran at.
    rev: (u64, u64),
    alphas: Vec<(u32, f32)>,
    /// Item INVUI1: shared with the frame's draw, never copied for it.
    items: crate::play::uiframe::SharedList,
    /// Item FT4: each owner's walk inputs, for its own rebuild (`ac_ui::draw::owner_items`).
    owner_ctx: HashMap<usize, ac_ui::draw::OwnerCtx>,
    /// Item UIFRAME1: the list's generation — a new one at every whole build or splice.
    generation: u64,
}

/// Item DL1 — `--debug-line`'s two pieces as the window last uploaded them, each with the
/// inputs its pixels are a function of: the figures (their text, where they start) and the
/// rows (their text, where they start, the display width). A piece whose inputs are
/// unchanged is not re-rastered or re-uploaded; its surface already holds exactly those
/// pixels, so the screen is the same (not retail: the overlay is item V tooling).
///
/// Item CA2: a re-rastered piece uploads only its CHANGED pixel rows — the instrument's own
/// dirty rects, full-width bands where the new raster differs from the one its surface
/// holds — not the whole strip (2557×56, ~559 KB, re-sent on every crossing frame when one
/// row's text changed). The whole piece goes up only when its box moved or resized.
#[derive(Default)]
pub struct DebugQuads {
    figures: Option<DebugPiece<(String, (i32, i32))>>,
    rows: Option<DebugPiece<RowsInputs>>,
}

/// The rows' text, where they start, the display width.
type RowsInputs = (Vec<String>, (i32, i32), u32);

struct DebugPiece<K> {
    inputs: K,
    rect: (i32, i32, u32, u32),
    px: Vec<u8>,
}

impl DebugQuads {
    /// Bring both pieces up to `overlay`; answers each piece's dirty rects (piece-local;
    /// empty = unchanged).
    fn update(
        &mut self,
        atlas: &FontAtlas,
        overlay: &crate::debugline::Overlay,
        origin: (i32, i32),
        width: u32,
    ) -> (Vec<Rect>, Vec<Rect>) {
        let fig_dirty = match &overlay.figures {
            None => {
                self.figures = None;
                Vec::new()
            }
            Some(f) => {
                let inputs = (f.clone(), origin);
                if self.figures.as_ref().is_some_and(|p| p.inputs == inputs) {
                    Vec::new()
                } else {
                    let (rect, px) = crate::debugline::raster_figures(atlas, f, origin);
                    let dirty = changed_bands(self.figures.as_ref(), rect, &px);
                    self.figures = Some(DebugPiece { inputs, rect, px });
                    dirty
                }
            }
        };
        let at = overlay.rows_origin(atlas, origin);
        let inputs = (overlay.rows.clone(), at, width);
        // Item DL1 (2026-10-05): `--debug-line=minimal` has no rows — no strip at all.
        let rows_dirty = if overlay.rows.is_empty() {
            self.rows = None;
            Vec::new()
        } else if self.rows.as_ref().is_some_and(|p| p.inputs == inputs) {
            Vec::new()
        } else {
            let (rect, px) = crate::debugline::raster_rows(atlas, &overlay.rows, at, width);
            let dirty = changed_bands(self.rows.as_ref(), rect, &px);
            self.rows = Some(DebugPiece { inputs, rect, px });
            dirty
        };
        (fig_dirty, rows_dirty)
    }

    /// The pieces as [`crate::play::uiframe::TopQuad`]s, the figures first.
    fn quads(&self, dirty: &(Vec<Rect>, Vec<Rect>)) -> Vec<crate::play::uiframe::TopQuad<'_>> {
        use crate::play::uiquads::TREE_DEBUG_LINE;
        let mut out = Vec::new();
        for (index, piece, piece_dirty) in [
            (
                0usize,
                self.figures.as_ref().map(|p| (p.rect, &p.px)),
                &dirty.0,
            ),
            (
                1usize,
                self.rows.as_ref().map(|p| (p.rect, &p.px)),
                &dirty.1,
            ),
        ] {
            if let Some(((x, y, w, h), px)) = piece {
                out.push(crate::play::uiframe::TopQuad {
                    key: (TREE_DEBUG_LINE, index, 0),
                    at: (x, y),
                    size: (w, h),
                    px,
                    dirty: piece_dirty.clone(),
                });
            }
        }
        out
    }
}

/// Item CA2: the rows of `px` (a piece's new raster, box `rect`) that differ from what
/// `old`'s surface holds, as full-width piece-local bands; the whole piece when there is
/// no old raster or its box moved or resized.
fn changed_bands<K>(
    old: Option<&DebugPiece<K>>,
    rect: (i32, i32, u32, u32),
    px: &[u8],
) -> Vec<Rect> {
    let (_, _, w, h) = rect;
    let whole = Rect {
        x: 0,
        y: 0,
        w: w as i32,
        h: h as i32,
    };
    let Some(old) = old.filter(|o| o.rect == rect && o.px.len() == px.len()) else {
        return vec![whole];
    };
    let stride = (w * 4) as usize;
    let mut out: Vec<Rect> = Vec::new();
    for y in 0..h as usize {
        let row = y * stride..(y + 1) * stride;
        if old.px[row.clone()] == px[row] {
            continue;
        }
        match out.last_mut() {
            Some(r) if (r.y + r.h) as usize == y => r.h += 1,
            _ => out.push(Rect {
                x: 0,
                y: y as i32,
                w: w as i32,
                h: 1,
            }),
        }
    }
    out
}

/// One `framework.md` §3.19.9 candidate: a Text authoring
/// `UICore_Text_auto_tooltip_truncated_text`, the string it drew this frame,
/// and everything the fit test needs — its §4.5 text box (the rect less the
/// four margins), its resolved font, and whether it is one-line.
pub struct TruncCandidate {
    pub text: String,
    pub boxed: Rect,
    pub font: u32,
    pub one_line: bool,
}

/// [`UiEnv::set_slots`] over any tree: the Slots checkbox's look, the doll viewport
/// `0x100001D5` **and** the drag mask `0x100001D6` hidden while the nine armour-coverage
/// cells `0x100005AB`–`0x100005B3` show, or back (`panels.md` §6.28.4's `0x01` row,
/// A·R523, item BADGE1). The mask is hidden by name, not as the viewport's child: with it
/// live in the Slots view it caught the drag cursor over the cells, and the badge — its
/// child — showed on the figure's spot instead of the hovered cell's own frame.
/// **`gmRadarUI::PostInit`'s `SetMouseVisible(true)` on itself** (`panels.md`
/// §6.9.7): *"It is hit-testable only because `PostInit` says so."*
///
/// `framework.md` §3.12.5.1's base class rule is a context-menu flag or a valid
/// tooltip, and neither is true at `Initialize`, so without this one call the
/// whole dial would be **click-through** — §3.12.5.0's walk would pass it and
/// deliver the click to whatever sits behind. In this client that "behind" is
/// the 3D world ([`App::over_world`] answers true on a miss), so before RD1 a
/// click anywhere on the radar cast the 3D selection ray *through* it.
///
/// It is the **request** half of `m_bIsMouseVisible = requested OR the class
/// rule` — the same `mouse_visible_req` a tab row and a chat field use — and it
/// is unconditional, which is what makes a click on **empty** radar arrive (and
/// then do nothing, §6.9.7) instead of falling through. The radar's runtime
/// tooltip (`App::update_radar_under_mouse`) also ORs in through the class rule
/// while a blip is named, but that is §3.19.7's road and covers only the frames
/// a blip is under the pointer.
///
/// §6.9.7's other two clickable children need nothing here: the LockUI button
/// and the drag button are engine Buttons/Dragbars, which the class rule makes
/// mouse-visible anyway, and the face art (`0x1000003F`) and the four compass
/// tokens (`0x10000040`–`43`) are propertyless **Fields** and must stay
/// click-through — *"a click on the ring, on a token glyph or on the bezel is a
/// click on the radar, and selects."*
pub fn set_radar_mouse_visible(gameplay: &mut UiManager) {
    if let Some(i) = gameplay.get_element(RADAR_ELEMENT) {
        gameplay.elements[i].mouse_visible_req = true;
    }
}

pub fn set_paperdoll_slots(gameplay: &mut UiManager, shown: bool) {
    if let Some(i) = gameplay.get_element(panels::paperdoll::SLOTS_CHECKBOX) {
        gameplay.set_state(
            i,
            if shown {
                ac_ui::draw::BUTTON_CHECKED
            } else {
                ac_ui::draw::BUTTON_NORMAL
            },
        );
    }
    for id in [
        panels::paperdoll::DOLL_VIEWPORT,
        panels::paperdoll::DOLL_BODY,
    ] {
        if let Some(i) = gameplay.get_element(id) {
            gameplay.set_visible(i, !shown);
        }
    }
    for &id in panels::paperdoll::ARMOR_SLOTS {
        if let Some(i) = gameplay.get_element(id) {
            gameplay.set_visible(i, shown);
        }
    }
}

/// Build the ItemList element id → cell-chrome map for every ItemList in the
/// gameplay tree (each names its cell root via `UI_ItemList_ItemSlotID`).
pub fn build_cell_chrome(
    gameplay: &UiManager,
    set: &LayoutSet,
    slot_prop: u32,
    empty_slot_prop: Option<u32>,
    shortcut: ShortcutProps,
    text_props: Option<TextProps>,
    tt: ac_ui::tooltip::TooltipProps,
) -> HashMap<u32, CellChrome> {
    let mut out = HashMap::new();
    let mut cache: HashMap<u32, Option<CellChrome>> = HashMap::new();
    for e in &gameplay.elements {
        let cell_root = match e.inq_property(slot_prop) {
            Some(PropValue::Enum(v)) => *v,
            _ => continue,
        };
        let chrome = *cache
            .entry(cell_root)
            .or_insert_with(|| resolve_cell_chrome(set, cell_root, shortcut, text_props, tt));
        if let Some(mut chrome) = chrome {
            // §4.2's growth rule is the LIST's property, not the cell root's:
            // a growable list with `UI_ItemList_AtLeastOneEmptySlot` keeps one
            // trailing empty cell — the vacant slot a drop lands on at the end
            // of a pack.
            chrome.at_least_one_empty = matches!(
                empty_slot_prop.and_then(|p| e.inq_property(p)),
                Some(PropValue::Bool(true))
            );
            out.insert(e.desc.element_id, chrome);
        }
    }
    out
}

pub fn apply_hide_defaults(mgr: &mut UiManager, hide_name: u32) {
    for i in 0..mgr.elements.len() {
        if matches!(
            mgr.elements[i].inq_property(hide_name),
            Some(PropValue::Bool(true))
        ) {
            mgr.set_visible(i, false);
        }
    }
}

/// `Graphic::PointTest` for the hit test (§3.12.5), off the compose cache:
/// every surface the HUD drew is decoded there; a miss counts as opaque.
/// `framework.md` §4.2's hit rule for the topmost open dialog, shared by both
/// stages — the gameplay screen's logout prompt and the selection screen's exit
/// confirmation route the same press through the same test.
///
/// Answers whether the dialog layer consumed the press — the §4.2.1 modal law (a
/// button, a hit inside the box, or anything at all while a MODAL dialog is up). A
/// button's commit is not decided here: it is the pressed Button's own release
/// ([`dialog_button_up`], `widgets.md` §4.4.4 item 3; items POP4 / POP5).
pub fn dialog_hit(dialogs: &ac_ui::dialog::DialogFactory, at: (i32, i32)) -> bool {
    dialogs.topmost().is_some_and(|d| {
        d.button_at(at.0, at.1).is_some() || d.box_contains(at.0, at.1) || d.request.modal
    })
}

/// The dialog root under the cursor for `framework.md` §3.12.2 step 4 (§3.14.1.1 item 5): the
/// topmost dialog when the point is on its box or a button, or — a MODAL dialog's root carrying
/// `blocks_clicks` — anywhere; else a non-modal dialog's full-screen root is not hit-testable
/// and the press falls to the root beneath. Both stages (items POP2 / POP6).
pub fn dialog_root_at(dialogs: &ac_ui::dialog::DialogFactory, at: (i32, i32)) -> Option<u32> {
    let d = dialogs.topmost()?;
    (d.request.modal || d.box_contains(at.0, at.1) || d.button_at(at.0, at.1).is_some())
        .then_some(d.context)
}

/// An owner of a `DialogFactory` — the gameplay `App` and the pre-world `Frontend` — as the
/// shared `CloseDialog` body ([`close_dialog`]) sees it (item POP8).
pub trait DialogOwner {
    /// The factory and the environment its builds and fits read.
    fn owner_dialogs(&mut self) -> (&mut ac_ui::dialog::DialogFactory, &mut UiEnv);
    /// The display the owner's dialogs lay out against.
    fn owner_display(&self) -> (i32, i32);
    /// The dialog roots a `MakeDialog` / `CloseDialog` removed and built (POP6's one model).
    fn owner_roots_changed(&mut self, before: &[u32]);
    /// `DialogDone`'s callback + `ECM_UI::SendNotice_CloseDialog` — the owner's
    /// `RecvNotice_CloseDialog` arms. `answer` is the family's result property read off the
    /// dialog before its close (§4.2.4: the text-input field's text, the menu's choice).
    fn owner_close_notice(
        &mut self,
        context: u32,
        request: ac_ui::dialog::DialogRequest,
        result: ac_ui::dialog::DialogResult,
        answer: (String, i32),
    );
}

/// `DialogFactory::CloseDialog` in retail's order (`framework.md` §4.2.2, `frontend.md` §5.2.0a
/// facts 1–4, A·R515) — the ONE body both stages close a dialog through (item POP8):
/// 1. the queue's current slot is emptied FIRST ([`ac_ui::dialog::DialogFactory::close_slot`]);
/// 2. `DialogDone`: the close notice runs — a request it makes on the same queue finds no
///    current dialog and is built at once, ahead of everything waiting — and only then
///    `RemoveRootElement` hides the closed root;
/// 3. `OpenNextDialog`: the waiting head is popped and DISCARDED when step 2 filled the slot,
///    else built — and a dialog it builds gets the fit a `MakeDialog` caller runs on an
///    immediate build (the message's height, §4.2.1's `blocks_clicks` on a modal root).
///
/// **A context still WAITING in its queue** (no widget; only queue 2 ever holds one,
/// `framework.md` §4.2.2, A·R517 / A·R518) takes the waiting arm below instead — the one
/// continuation for every owner (items POP10 / POP11): retail's `CloseDialog` edits a LOCAL
/// copy of the queue (the real queue KEEPS the entry) and sends a close notice whose data is the
/// address `0x5FC`, which the first data-first reader faults on — a callback dialog's own
/// callback, `gmGamePlayUI`'s handler in-world (`panels.md` §6.19.1 (g) rows 1–5), the selection
/// screen's pre-world (`frontend.md` §5.2.0b (5)). Every reachable case faults, so there is no
/// retail behaviour past the read to copy. acre: the entry is taken OUT of the queue (no zombie
/// built by a later `OpenNextDialog`), no callback and no close notice run, no root changes;
/// the caller zeroes its latch after the call as it does after any close.
pub fn close_dialog<H: DialogOwner + ?Sized>(
    h: &mut H,
    context: u32,
    result: ac_ui::dialog::DialogResult,
) {
    let display = h.owner_display();
    let Some(closed) = dialog_done(h, context, result) else {
        return;
    };
    let (dialogs, ui) = h.owner_dialogs();
    let before: Vec<u32> = dialogs.open().map(|d| d.context).collect();
    let built = dialogs.open_next(&ui.set, display, &closed);
    if let Some(ctx) = built {
        h.owner_roots_changed(&before);
        let (dialogs, ui) = h.owner_dialogs();
        ui.fit_dialog(dialogs, ctx);
    }
}

/// [`close_dialog`]'s steps 1–2 — the slot emptied, then `DialogDone` (the owner's close notice,
/// then `RemoveRootElement`) — and its waiting arm, with no `OpenNextDialog`. Answers the closed
/// entry of an open dialog; `None` for a waiting one (dropped, no notice) or an unknown context.
/// The one body both [`close_dialog`] and [`reset_dialogs`] run (item ALLEG3).
fn dialog_done<H: DialogOwner + ?Sized>(
    h: &mut H,
    context: u32,
    result: ac_ui::dialog::DialogResult,
) -> Option<ac_ui::dialog::Closed> {
    let (dialogs, _) = h.owner_dialogs();
    if dialogs.is_waiting(context) {
        // [DERIVED — retail faults here (A·R517 / A·R518: data 0x5FC read before any id test); ruling of 2026-10-08: parity copies jank, never a crash — the waiting entry dequeued with no notice, no callback; `04-DERIVED.md` row "retail faults here"; items POP10 / POP11]
        let _ = dialogs.close_slot(context, result);
        return None;
    }
    let answer = dialogs
        .open()
        .find(|d| d.context == context)
        .map(|d| (d.typed.clone(), d.choice))
        .unwrap_or_default();
    let was_open = dialogs.open().any(|d| d.context == context);
    let closed = dialogs.close_slot(context, result)?;
    h.owner_close_notice(context, closed.request.clone(), closed.result, answer);
    // `RemoveRootElement` — after the notice: a root the notice built activated over it already.
    if was_open {
        let (dialogs, _) = h.owner_dialogs();
        let mut before: Vec<u32> = dialogs.open().map(|d| d.context).collect();
        before.push(context);
        h.owner_roots_changed(&before);
    }
    Some(closed)
}

/// **`DialogFactory::Reset`**, the first call of every `~UIMainFramework` (`framework.md` §4.2's
/// row / §4.2.2, A·R517 / A·R519; `panels.md` §6.7.7 item 9 (d)): `DialogDone` on every
/// non-queued dialog, then every queue's CURRENT dialog — each an ordinary close with its own
/// data and NO answer set, heard by every handler still registered (missing `0x92` = No) — then
/// every waiting entry, then the tables freed. No `OpenNextDialog`: nothing waiting is built.
/// A waiting entry at `Reset` is §6.19.1 (g) row 5 (retail faults): the declared continuation,
/// dropped with no notice (item POP11), here by the tables' free. Item ALLEG3.
pub fn reset_dialogs<H: DialogOwner + ?Sized>(h: &mut H) {
    let (dialogs, _) = h.owner_dialogs();
    for context in dialogs.reset_order() {
        let _ = dialog_done(h, context, ac_ui::dialog::DialogResult::No);
    }
    let (dialogs, _) = h.owner_dialogs();
    dialogs.reset();
}

impl DialogOwner for App {
    fn owner_dialogs(&mut self) -> (&mut ac_ui::dialog::DialogFactory, &mut UiEnv) {
        (&mut self.dialogs, &mut self.ui)
    }
    fn owner_display(&self) -> (i32, i32) {
        self.ui.gameplay.display()
    }
    fn owner_roots_changed(&mut self, before: &[u32]) {
        self.dialog_roots_changed(before);
    }
    fn owner_close_notice(
        &mut self,
        context: u32,
        request: ac_ui::dialog::DialogRequest,
        result: ac_ui::dialog::DialogResult,
        answer: (String, i32),
    ) {
        self.close_dialog_notice(context, request, result, answer);
    }
}

/// §4.2.4: what a button's element message 1 commits — the committing button of each
/// family (Yes 0x17, Done 0x2E, OK 0x22) answers Yes, every other button No.
pub fn dialog_result_of(button: u32) -> ac_ui::dialog::DialogResult {
    if [
        ac_ui::dialog::YES_BUTTON,
        ac_ui::dialog::DONE_BUTTON,
        ac_ui::dialog::MENU_OK_BUTTON,
    ]
    .contains(&button)
    {
        ac_ui::dialog::DialogResult::Yes
    } else {
        ac_ui::dialog::DialogResult::No
    }
}

/// A committing button's message 1 (§4.2.4): its answer ([`dialog_result_of`]) written into
/// the dialog's data first — a ConfirmationMenuDialog's 0xAB, *OK* the selection, *Cancel*
/// −1 ([`ac_ui::dialog::OpenDialog::commit`]) — then the answer for `CloseDialog`. The one body
/// both stages' dialog layers commit through (item TEAR1).
pub fn dialog_commit(
    dialogs: &mut ac_ui::dialog::DialogFactory,
    context: u32,
    button: u32,
) -> ac_ui::dialog::DialogResult {
    let result = dialog_result_of(button);
    if let Some(d) = dialogs.open_mut().find(|d| d.context == context) {
        d.commit(result);
    }
    result
}

/// The topmost dialog's Button-family element under the point, as `(context, element)`:
/// one of §4.2.4's buttons, or the ConfirmationMenuDialog's Menu 0x21 while shown — a
/// Menu IS a Button (`widgets.md` §4.9) and runs the Button's own `MouseDown` / `MouseUp`
/// / `MouseOverTop` (§4.4.4 item 6's family). Item POP4; one body for both stages' dialog
/// layers (item POP5).
pub fn dialog_button_family_at(
    dialogs: &ac_ui::dialog::DialogFactory,
    at: (i32, i32),
) -> Option<(u32, usize)> {
    let d = dialogs.topmost()?;
    let inside = |r: Rect| at.0 >= r.x && at.1 >= r.y && at.0 < r.x + r.w && at.1 < r.y + r.h;
    let id = d.button_at(at.0, at.1).or_else(|| {
        let m = d.mgr.get_element(ac_ui::dialog::MENU)?;
        (d.mgr.elements[m].visible && inside(d.mgr.abs_rect(m))).then_some(ac_ui::dialog::MENU)
    })?;
    let el = d.mgr.get_element(id)?;
    ac_ui::tree::is_button_family(d.mgr.elements[el].widget).then_some((d.context, el))
}

/// What a dialog Button's press did ([`dialog_button_down`]): the dialog's context, and
/// the focus holder the Button's `TakeFocus` took it from when it moved — that holder's
/// `0x2F / 0` arm (`widgets.md` §4.5.4 item 1) is the owner's to run.
pub struct DialogButtonDown {
    pub context: u32,
    pub focus_lost: Option<usize>,
}

/// `UIElement_Button::MouseDown` on a dialog's Button-family element (`widgets.md`
/// §4.4.3 item 2 / §4.4.4 item 2; item POP4), on either stage's dialog layer (item POP5).
/// The chain below it runs first — `UIElement::MouseDown` (its 0x1C: no dialog class
/// listens, §4.2.4), then `UIElement_Scrollable::MouseDown`: `root->Activate()` (the
/// caller's) and `this->TakeFocus()` — *"this step has no button test"* (§4.5.4 item 9
/// step 1; `SetFocusElement`, §3.14.1.1 item 4). Then, for `7` — or `10`, flag bit 23
/// being clear (§3.13.3: one element image-wide opts in, not a dialog's) — and the element
/// not moving / resizing (no dialog carries a Dragbar or Resizebar, §4.2.5): the pressed
/// byte := 1, ONE `UpdateState_` — `3` (`8` checked) under the cursor, if authored — and
/// `pressed` holds the capture the release goes to (§3.12.3). The hot arm (`0xF`) is not
/// run on a dialog tree: no dialog class answers its message 2 (§4.2.4 lists message 1
/// alone). `None` when no Button-family element took the press.
pub fn dialog_button_down(
    dialogs: &mut ac_ui::dialog::DialogFactory,
    pressed: &mut Option<(u32, usize)>,
    at: (i32, i32),
    action: u32,
) -> Option<DialogButtonDown> {
    let (ctx, el) = dialog_button_family_at(dialogs, at)?;
    let d = dialogs.open_mut().find(|d| d.context == ctx)?;
    let old = d.mgr.focus();
    if old != Some(el) {
        d.mgr.set_focus(Some(el));
    }
    if ac_ui::input::fold_action(action) == ac_ui::input::SELECT_LEFT {
        d.mgr.elements[el].pressed = true;
        d.mgr.elements[el].over = true;
        d.mgr.update_state_(el);
        *pressed = Some((ctx, el));
    }
    Some(DialogButtonDown {
        context: ctx,
        focus_lost: old.filter(|&o| o != el),
    })
}

/// `UIElement_Scrollable::MouseDown`'s focus on a dialog's Text or ListBox under the press —
/// the topmost dialog's message Text 0x3E, a ConfirmationTextInputDialog's field 0x2C:
/// `root->Activate()` (the caller's §3.12.2 step 4, run first) then `this->TakeFocus()`, with
/// no button test (`widgets.md` §4.5.4 item 9 step 1; `framework.md` §3.16.6.1 item 2: every
/// Text and ListBox runs it). The old holder's `0x2F / 0` arm is the owner's
/// ([`DialogButtonDown::focus_lost`]); a field's caret (steps 2–8) is the owner's too. A Button
/// takes its press through [`dialog_button_down`] instead. Both stages' dialog layers (item
/// POP6).
pub fn dialog_text_down(
    dialogs: &mut ac_ui::dialog::DialogFactory,
    at: (i32, i32),
) -> Option<DialogButtonDown> {
    let ctx = dialogs.topmost()?.context;
    let d = dialogs.open_mut().find(|d| d.context == ctx)?;
    let inside = |r: Rect| at.0 >= r.x && at.1 >= r.y && at.0 < r.x + r.w && at.1 < r.y + r.h;
    let el = (0..d.mgr.elements.len()).rev().find(|&i| {
        matches!(
            d.mgr.elements[i].widget,
            ac_ui::tree::Widget::Text | ac_ui::tree::Widget::ListBox
        ) && d.mgr.is_shown(i)
            && inside(d.mgr.abs_rect(i))
    })?;
    let old = d.mgr.focus();
    if old != Some(el) {
        d.mgr.set_focus(Some(el));
    }
    Some(DialogButtonDown {
        context: ctx,
        focus_lost: old.filter(|&o| o != el),
    })
}

/// `UIElement_Button::MouseUp` on the dialog Button-family element the press captured
/// (`widgets.md` §4.4.3 item 3 / §4.4.4 item 3; item POP4), on either stage's dialog layer
/// (item POP5), in order: the base's `0x1D` / `0x19` (no dialog class listens for either,
/// §4.2.4) → the `0xD` / `0xC` reads → the click arm: pressed byte set, button `7` / `10`,
/// the cursor over it (the over bit the moves keep) and `0xD` clear → a `boolean_button`
/// flips `highlighted`, the click is armed → pressed byte := 0 → ONE `UpdateState_` (`1` /
/// `6`, `2` / `7` under an authored rollover — never a saved pre-press state). Answers
/// `None` when no pressed Button took the release, else `Some(message_1)`: the
/// `(context, element id)` of message 1 (`7`, `0`) iff armed, whose owner runs AFTER that
/// state write — the dialog's commit (§4.2.4) or the Menu's toggle (§4.9.1).
pub fn dialog_button_up(
    dialogs: &mut ac_ui::dialog::DialogFactory,
    pressed: &mut Option<(u32, usize)>,
    action: u32,
) -> Option<Option<(u32, u32)>> {
    let (ctx, el) = pressed.take()?;
    let d = dialogs.open_mut().find(|d| d.context == ctx)?;
    let e = &d.mgr.elements[el];
    let armed =
        ac_ui::input::fold_action(action) == ac_ui::input::SELECT_LEFT && e.over && !e.ghosted;
    if armed
        && matches!(
            e.inq_property(ac_ui::tree::BUTTON_BOOLEAN),
            Some(PropValue::Bool(true))
        )
    {
        d.mgr.elements[el].highlighted = !d.mgr.elements[el].highlighted;
    }
    d.mgr.elements[el].pressed = false;
    d.mgr.update_state_(el);
    Some(armed.then(|| (ctx, d.mgr.elements[el].desc.element_id)))
}

/// `SwitchMouseOver` over the topmost dialog's tree (`framework.md` §3.12.6) →
/// `UIElement_Button::MouseOverTop` and the leave (`widgets.md` §4.4.4 item 4): every
/// Button-family element's over bit follows the pointer, then `UpdateState_` — entering
/// and leaving alike, so a press dragged off computes `base + 1` and back on `base + 2`,
/// each entered only if authored. Runs on the move, never per frame. Item POP4; both
/// stages' dialog layers (item POP5).
pub fn dialog_button_hover(dialogs: &mut ac_ui::dialog::DialogFactory, at: (i32, i32)) {
    let hit = dialog_button_family_at(dialogs, at);
    let Some(ctx) = dialogs.topmost().map(|d| d.context) else {
        return;
    };
    let Some(d) = dialogs.open_mut().find(|d| d.context == ctx) else {
        return;
    };
    for el in 0..d.mgr.elements.len() {
        if !ac_ui::tree::is_button_family(d.mgr.elements[el].widget) {
            continue;
        }
        let over = hit == Some((ctx, el));
        if d.mgr.elements[el].over != over {
            d.mgr.elements[el].over = over;
            d.mgr.update_state_(el);
        }
    }
}

pub fn punched(
    surfaces: &crate::play::uimedia::UiMedia,
    mgr: &UiManager,
    idx: usize,
    lx: i32,
    ly: i32,
) -> bool {
    let transparent = |did: u32, x: i32, y: i32| -> Option<bool> {
        match surfaces.get(&did)? {
            Some(DecodedImage::Rgba {
                width,
                height,
                data,
            }) if *width > 0 && *height > 0 => {
                let px = (x as u32) % width;
                let py = (y as u32) % height;
                let i = ((py * width + px) * 4 + 3) as usize;
                Some(data.get(i).copied() == Some(0))
            }
            _ => None,
        }
    };
    input::point_test(mgr, idx, lx, ly, &transparent)
}

/// `panels.md` §5.3.3: the PlayerModule's `Option_PlacementArray`, indexed
/// `window_id − 1` — each element's X/Y/W/H (and its visibility flag).
/// Elements without an X entry are the array's growth filler.
pub fn read_placements(module: &PlayerModule) -> Vec<(u32, Placement)> {
    let Some(archive) = &module.gameplay_options else {
        return Vec::new();
    };
    let array = archive
        .body
        .entries
        .iter()
        .find(|e| e.key == ep::PLACEMENT_ARRAY);
    let Some(ArchiveValue::Array(elems)) = array.map(|e| &e.value) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for (i, body) in elems.iter().enumerate() {
        let int = |key: u32| {
            body.entries
                .iter()
                .find_map(|e| match (e.key == key, &e.value) {
                    (true, ArchiveValue::Int(v)) => Some(*v),
                    _ => None,
                })
        };
        let visible =
            body.entries
                .iter()
                .find_map(|e| match (e.key == ep::PLACEMENT_VISIBILITY, &e.value) {
                    (true, ArchiveValue::Bool(v)) => Some(*v != 0),
                    _ => None,
                });
        let (Some(x), Some(y)) = (int(ep::PLACEMENT_X), int(ep::PLACEMENT_Y)) else {
            continue;
        };
        out.push((
            i as u32 + 1,
            Placement {
                rect: Rect {
                    x,
                    y,
                    w: int(ep::PLACEMENT_WIDTH).unwrap_or(0),
                    h: int(ep::PLACEMENT_HEIGHT).unwrap_or(0),
                },
                visible: visible.unwrap_or(true),
            },
        ));
    }
    out
}

/// The stored `Option_Placement_Visibility` per window (`panels.md` §5.3.3, A·R403): the
/// entry is applied when it exists and reads as a Bool — independent of X/Y. Same
/// `window_id − 1` indexing as [`read_placements`].
pub fn read_placement_visibility(module: &PlayerModule) -> Vec<(u32, bool)> {
    let Some(archive) = &module.gameplay_options else {
        return Vec::new();
    };
    let Some(ArchiveValue::Array(elems)) = archive
        .body
        .entries
        .iter()
        .find(|e| e.key == ep::PLACEMENT_ARRAY)
        .map(|e| &e.value)
    else {
        return Vec::new();
    };
    elems
        .iter()
        .enumerate()
        .filter_map(|(i, body)| {
            body.entries
                .iter()
                .find_map(|e| match (e.key == ep::PLACEMENT_VISIBILITY, &e.value) {
                    (true, ArchiveValue::Bool(v)) => Some((i as u32 + 1, *v != 0)),
                    _ => None,
                })
        })
        .collect()
}

/// `gmFloatyChatUI::UpdateFromPlayerModule` (`panels.md` §5.4.7 step 5) reads
/// the saved title back LAST, after X/Y, W/H and Visibility — so login order
/// is: `SetupChildren` stamps the default literal, the PlayerModule arrives,
/// and a saved `Option_Placement_Title` (0x1000008D) **overwrites** it.
///
/// Same `window_id − 1` indexing as [`read_placements`]. A slot with no title
/// entry keeps the default; a `StringInfo` token is resolved against its own
/// string table, a literal used as it stands.
pub fn read_placement_titles(module: &PlayerModule) -> Vec<(u32, StringInfo)> {
    let Some(archive) = &module.gameplay_options else {
        return Vec::new();
    };
    let Some(ArchiveValue::Array(elems)) = archive
        .body
        .entries
        .iter()
        .find(|e| e.key == ep::PLACEMENT_ARRAY)
        .map(|e| &e.value)
    else {
        return Vec::new();
    };
    elems
        .iter()
        .enumerate()
        .filter_map(|(i, body)| {
            body.entries
                .iter()
                .find_map(|e| match (e.key == ep::PLACEMENT_TITLE, &e.value) {
                    (true, ArchiveValue::StringInfo { value, .. }) => {
                        Some((i as u32 + 1, value.clone()))
                    }
                    _ => None,
                })
        })
        .collect()
}

/// The saved `Option_TextType` (`0x1000007F`, a 64-bit word) per window out of the
/// placement array — `ui/chat.md` §4's override of the seed filter. Same
/// `window_id − 1` indexing as [`read_placements`]; a slot without one keeps the seed.
pub fn read_placement_text_types(module: &PlayerModule) -> Vec<(u32, u64)> {
    let Some(archive) = &module.gameplay_options else {
        return Vec::new();
    };
    let Some(ArchiveValue::Array(elems)) = archive
        .body
        .entries
        .iter()
        .find(|e| e.key == ep::PLACEMENT_ARRAY)
        .map(|e| &e.value)
    else {
        return Vec::new();
    };
    elems
        .iter()
        .enumerate()
        .filter_map(|(i, body)| {
            body.entries
                .iter()
                .find_map(|e| match (e.key == ep::TEXT_TYPE, &e.value) {
                    (true, ArchiveValue::Bits64(v)) => Some((i as u32 + 1, *v)),
                    _ => None,
                })
        })
        .collect()
}

/// `@title`'s `Option_Placement_Title` (`0x1000008D`) write-back (`ui/chat.md` §2 row
/// 112, §5.6): the title as a literal `StringInfo` in the window's placement slot.
pub fn write_placement_titles(module: &mut PlayerModule, titles: &HashMap<u32, String>) -> usize {
    if titles.is_empty() {
        return 0;
    }
    let Some(archive) = module.gameplay_options.as_mut() else {
        return 0;
    };
    let Some(ArchiveValue::Array(elems)) = archive
        .body
        .entries
        .iter_mut()
        .find(|e| e.key == ep::PLACEMENT_ARRAY)
        .map(|e| &mut e.value)
    else {
        return 0;
    };
    let mut written = 0;
    for (&wid, text) in titles {
        let Some(body) = elems.get_mut(wid as usize - 1) else {
            continue;
        };
        let value = ArchiveValue::StringInfo {
            value: StringInfo::Literal(text.encode_utf16().collect()),
            trailer: [1, 0, 0, 0, 1, 0],
        };
        match body
            .entries
            .iter_mut()
            .find(|e| e.key == ep::PLACEMENT_TITLE)
        {
            Some(e) => e.value = value,
            None => body.entries.push(ArchiveEntry {
                key: ep::PLACEMENT_TITLE,
                name: ep::PLACEMENT_TITLE,
                value,
            }),
        }
        written += 1;
    }
    written
}

/// `panels.md` §5.3.3's array is a **fixed 17 elements** in every retail save
/// (`messages-outbound.md` §3.20.2 censused 17,466 of them and found no other
/// length), indexed `window_id − 1` — which is why id 1, declared by no layout,
/// still costs element 0.
pub const PLACEMENT_ARRAY_LEN: usize = 17;

/// The inverse of [`read_placements`]: `SetChatWindowOption` writing each window's
/// box and visibility back into `m_colGameplayOptions` (§5.3.3), ready for the
/// `0x01A1` bulk save.
///
/// It **edits in place**. Everything the server sent that this client does not model
/// — element 0, the opacities, the window titles, the six-byte `StringInfo` trailers
/// — is left exactly as it arrived, so a save round-trips the parts we do not
/// understand instead of dropping them. Returns how many windows it wrote.
pub fn write_placements(module: &mut PlayerModule, placements: &HashMap<u32, Placement>) -> usize {
    let archive = module
        .gameplay_options
        .get_or_insert_with(PropertyArchive::default_v2);
    let array = match archive
        .body
        .entries
        .iter()
        .position(|e| e.key == ep::PLACEMENT_ARRAY)
    {
        Some(i) => i,
        None => {
            archive.body.entries.push(ArchiveEntry {
                key: ep::PLACEMENT_ARRAY,
                name: ep::PLACEMENT_ARRAY,
                value: ArchiveValue::Array(Vec::new()),
            });
            archive.body.entries.len() - 1
        }
    };
    let ArchiveValue::Array(elems) = &mut archive.body.entries[array].value else {
        return 0;
    };
    let want = PLACEMENT_ARRAY_LEN.max(placements.keys().copied().max().unwrap_or(0) as usize);
    // A body this client has to invent — only a server that sent a short array makes
    // that happen. Its `code` is never written: every collection goes out at code 0
    // (`types/qualities.md` §3.10.1, item PM1 — acre's copied code 1 was the crash).
    while elems.len() < want {
        elems.push(PropertyArchiveBody {
            code: 0,
            entries: Vec::new(),
        });
    }
    let mut written = 0;
    for (&wid, p) in placements {
        let Some(body) = elems.get_mut(wid as usize - 1) else {
            continue;
        };
        // §5.3.3 (A·R403): only windows 2–5, 8, 10, 12, 13 write `0x1000008A`.
        let visibility = VISIBILITY_WINDOW_IDS.contains(&wid).then_some((
            ep::PLACEMENT_VISIBILITY,
            ArchiveValue::Bool(u8::from(p.visible)),
        ));
        for (key, value) in [
            (ep::PLACEMENT_X, ArchiveValue::Int(p.rect.x)),
            (ep::PLACEMENT_Y, ArchiveValue::Int(p.rect.y)),
            (ep::PLACEMENT_WIDTH, ArchiveValue::Int(p.rect.w)),
            (ep::PLACEMENT_HEIGHT, ArchiveValue::Int(p.rect.h)),
        ]
        .into_iter()
        .chain(visibility)
        {
            match body.entries.iter_mut().find(|e| e.key == key) {
                Some(e) => e.value = value,
                None => body.entries.push(ArchiveEntry {
                    key,
                    name: key,
                    value,
                }),
            }
        }
        written += 1;
    }
    written
}

/// `dat/didmapper.md` §3.5's map id, as [`ac_ui::cursor`] names it.
pub fn uicursor_map() -> u32 {
    ac_ui::cursor::MAP_UICURSOR
}

/// One RenderSurface record as stored, with the palette it names (`texture.md` §3.3) — what a
/// UI image is decoded from and what §3.17.5's cursor icon is built from. The cursor takes
/// the record whole rather than decoded, because its mask comes off the **stored** high byte
/// and the surfaces declare a format whose alpha mask is empty (§3.5's trap).
pub fn read_surface(
    portal: &mut Container<ac_dat::container::DatFile>,
    did: u32,
) -> Option<(RenderSurface, Option<Palette>)> {
    let e = portal.lookup(DataId(did)).ok()??;
    let bytes = portal.read(&e).ok()?;
    let rs = RenderSurface::parse(&bytes).ok()?;
    let pal = match rs.palette_did {
        Some(p) => {
            let pe = portal.lookup(p).ok()??;
            Some(Palette::parse(&portal.read(&pe).ok()?).ok()?)
        }
        None => None,
    };
    Some((rs, pal))
}

/// The UI's image of a record: `decode_rgba`, not `decode` — a RAW_JPEG record stores an
/// undecoded JFIF stream (`texture.md` §3.6) and the UI draws real pixels; the
/// character-selection background is one (`ui/frontend.md` §5.1.1).
pub fn surface_image(rs: &RenderSurface, pal: Option<&Palette>) -> Option<DecodedImage> {
    rs.decode_rgba(pal, false).ok()
}

pub fn decode_surface(
    portal: &mut Container<ac_dat::container::DatFile>,
    did: u32,
) -> Option<DecodedImage> {
    let (rs, pal) = read_surface(portal, did)?;
    surface_image(&rs, pal.as_ref())
}

/// §3.22.5.1 steps 4 and 6 (A·R422): the image literal `Logging off...\n` — no string-table key;
/// the chat funnel trims the `\n`.
const LOGGING_OFF: &str = "Logging off...\n";

impl App {
    /// `UIElement_Text::RecalculateGlyphList`'s paper publish (`widgets.md` §4.5.5 item 4,
    /// §4.8.3 item 10; item UF2) for every SHOWN scrolled Text — one authoring
    /// `UICore_Scrollable_vertical_scrollbar` — outside the chat logs, the examine body and
    /// the inscription (each has its own caller): when the string it draws, its box or its
    /// font changed since it was last measured, `ResizeScrollableArea` with the re-wrapped
    /// extent plus the margins ([`UiEnv::sync_text_scrollable_at`]). The string is the one
    /// the draw takes (`ac_ui::draw::scrolled_texts`: written runs, else the entry).
    pub fn sync_other_scrolled_texts(&mut self) {
        let Some(wp) = self.ui.wprops else { return };
        let found = {
            let ctx = DrawCtx {
                origin: (0, 0),
                text_props: TextProps::from_master(&self.ui.mp),
                strings: Some(&self.ui.strings),
                cell_chrome: None,
                scopes: &self.ui.scope_hosts,
                alpha_of: None,
            };
            ac_ui::draw::scrolled_texts(&self.ui.gameplay, &wp, &ctx, &ac_ui::binding::NoBindings)
        };
        for t in found {
            let id = self.ui.gameplay.elements[t.element].desc.element_id;
            if matches!(
                id,
                panels::chat::LOG
                    | panels::examination::ITEM_TEXT
                    | panels::examination::ITEM_INSCRIPTION
            ) {
                continue;
            }
            let mut h = std::collections::hash_map::DefaultHasher::new();
            std::hash::Hash::hash(&t.spans, &mut h);
            let r = self.ui.gameplay.elements[t.element].rect;
            let key = (
                std::hash::Hasher::finish(&h),
                (r.x, r.y, r.w, r.h),
                t.style.font,
            );
            if self.text_paper_keys.get(&t.element) == Some(&key) {
                continue;
            }
            self.text_paper_keys.insert(t.element, key);
            self.ui.sync_text_scrollable_at(t.element, &t.spans);
        }
    }

    /// Whether a launched window (by its PanelID, §5.2) is shown with all
    /// its ancestors (`UIElement` visibility bit, message 0x18's operand).
    pub fn panel_shown(&self, pid: u32) -> bool {
        self.ui
            .panel_tab(pid)
            .is_some_and(|i| self.ui.gameplay.is_shown(i))
    }

    // ---- HUD ------------------------------------------------------------------------

    /// `--probe-ui`: the indicator of the frame this state would plan, into
    /// [`App::last_indicator`] — the gate never draws a frame, so it runs the
    /// per-frame path here.
    #[cfg(feature = "probes")]
    pub fn probe_indicator(&mut self) {
        let plan = self.world_plan();
        let items = self.vivid_items_for(&plan);
        self.last_indicator = items;
    }

    /// **The selection indicator** (`panels.md` §6.9.4 / §6.9.6, item RC5): `OnDraw` for the
    /// frame `plan` drew — [`App::vivid_items_for`] moves, images and shows the five real
    /// elements in the gameplay tree, each its own surface (`0xCD` 3, item PP2), so the
    /// tree's own walk draws them in their place in the SBOX's child order. Run BEFORE the
    /// frame's draw list is built. The window frame ([`App::draw_ui_frame`]) and the two
    /// captures ([`App::compose_hud_at`]) run this one body, so a picture and the screen
    /// agree.
    pub fn place_indicator(&mut self, plan: &crate::worldframe::FramePlan) {
        let vivid = self.vivid_items_for(plan);
        if self.args.probe_ui_running() {
            self.last_indicator = vivid;
        }
    }

    /// Compose the whole HUD off ONE classic_gameplay tree: drive the docked
    /// content region to the current view (one panel at a time, hidden when
    /// idle), fan every live crate's state through the single
    /// [`bind::HudBindings`] router, and draw the tree at its real positions.
    /// `framework.md` §3.19 once a frame: keep the entered element's runtime
    /// tooltip fields current, then run `CheckTooltip`.
    ///
    /// [DERIVED] **The one divergence, stated.** §3.19.8 puts the item-cell tooltip on
    /// the `UIElement_UIItem` CELL, and 49 of those author `tooltip_ID`. In
    /// this client a cell is not an element — an ItemList draws its cells
    /// itself (`widgets.md` §4.2) and the host answers the hit test for them
    /// (`ac_ui::input::should_be_mouse_visible`'s `stands_for_cells` clause).
    /// So the host carries the cell's tooltip: its ids come off the ItemSlot
    /// tree ([`CellChrome::tooltip_root`]) and are written as instance
    /// properties, and the runtime bit + text follow the cell under the
    /// pointer exactly as §3.19.8's `UpdateTooltip` makes them follow the
    /// cell's own content. Everything downstream — the ladder, the root
    /// lookup, the two resize passes, the placement, the cancel set — is
    /// §3.19 unchanged.
    pub fn update_tooltip(&mut self, now: f64) {
        // **Item TIPWORLD1** — `framework.md` §3.19.10.1 item 1 (A·R532): the 3D world
        // tooltip's box "appears only when `CheckTooltip`'s arm fires with the wrapper as the
        // entered element". Retail's `classic_smartbox` is a full-screen element behind every
        // window and takes whatever the HUD lets through (§5.3.6); this client hides that
        // subtree and draws the world itself, so "nothing answered" IS the wrapper
        // ([`App::over_world`]) — and here it is the entered element the check runs over, so
        // the SAME delay, capture test, placement and cancel set raise and remove the world's
        // box (items 2–4). No second timer. [`App::world_tooltip_found`] writes its text.
        // Item TIPEXP1 — §3.19.2's expire arm ran `SwitchMouseOver(NULL)`: nothing is entered
        // until the next move's hit test, the wrapper included.
        let entered = if self.entered_dropped {
            None
        } else if self.over_world() {
            self.ui.gameplay.get_element(SMARTBOX_3D)
        } else {
            self.mouse.entered
        };
        let cursor = (self.cursor.0 as i32, self.cursor.1 as i32);
        // The cell under the pointer, if the entered element is an ItemList
        // showing one.
        let hovered = entered.and_then(|e| self.item_cell_at(e, cursor));
        // §3.19.1's runtime writers each own their OWN elements, and this one
        // owns the item-cell hosts: an ItemList whose cells this client draws.
        // Writing (or clearing) anything else here would stomp the radar's
        // per-frame text (§3.19.8), a §3.19.9 truncated label, or an element
        // whose tooltip is AUTHORED — which is the whole chrome population.
        // The element written is the ITEM LIST the hit resolved to — which is
        // what stands for retail's cell (§4.2: an ItemList draws its cells
        // itself) — and, when the pointer is on no cell at all, the entered
        // element itself so a stale line clears.
        let target = hovered
            .and_then(|(list, _, _)| {
                // The eight bank lists share one id; the open bank's is the one hovered.
                if list == crate::play::spellbar::BANK_LIST {
                    self.spellbar_open_list()
                } else {
                    self.ui.gameplay.get_element(list)
                }
            })
            .or_else(|| {
                entered.filter(|&e| {
                    self.ui
                        .cell_chrome
                        .contains_key(&self.ui.gameplay.elements[e].desc.element_id)
                })
            });
        // **Item UIFRAME1** — `framework.md` §3.19.8: the cell's tooltip text is written when
        // its content changes (the cell notices the cell writes run under, `item_cells_key`) or
        // the pointer reaches another cell — never re-derived on a frame neither moved.
        let cell_key = (target, hovered, self.item_cells_key);
        let target = target.filter(|_| self.cell_tooltip_for != Some(cell_key));
        if target.is_some() {
            self.cell_tooltip_for = Some(cell_key);
        }
        if let Some(e) = target {
            let (text, ids) = match hovered {
                Some((list, cell, _)) if list == crate::play::spellbar::BANK_LIST => {
                    let ids = self
                        .ui
                        .cell_chrome
                        .get(&list)
                        .map(|c| (c.tooltip_root, c.tooltip_layout));
                    (self.spellbar_cell_tooltip(cell), ids)
                }
                Some((list, _, object)) => {
                    let ids = self
                        .ui
                        .cell_chrome
                        .get(&list)
                        .map(|c| (c.tooltip_root, c.tooltip_layout));
                    let name = object.map(|o| self.object_name(o));
                    // §3.19.8.1 — a PAPERDOLL slot is not an inventory cell.
                    // `gmPaperDollUI::SetUIItemIntoLocation` runs `AddItem`
                    // (which writes §3.19.8's `"%d %s"`) and then OVERWRITES it
                    // with the slot line, so the slot line is what a player
                    // sees: its own literal when empty, and
                    // `"%s (%s)\nDouble-click to %s"` when filled — with the
                    // `(state, verb)` pair taken from the SLOT, never the item.
                    // An empty slot still shows a tooltip here, which is why
                    // this arm matches on the cell and not on its object.
                    let t = if ac_ui::tooltip::PAPERDOLL_SLOT_TOOLTIPS
                        .iter()
                        .any(|(el, _, _)| *el == list)
                    {
                        ac_ui::tooltip::paperdoll_slot_text(list, name.as_deref())
                    } else {
                        // §3.19.8's `GetObjectNameWide(stack > 1 ? NAME_PLURAL :
                        // NAME_APPROPRIATE)`. `NAME_APPROPRIATE` picks by the
                        // stack size itself, so one call answers both arms.
                        name.map(|n| {
                            let stack = self
                                .session
                                .inventory()
                                .get(object.unwrap_or(0))
                                .map(|nd| nd.weenie.stack_size)
                                .unwrap_or(1);
                            ac_ui::tooltip::item_cell_text(stack, &n)
                        })
                    };
                    (t, ids)
                }
                _ => (None, None),
            };
            // §3.19.7's cheap-to-call contract: nothing happens when the text
            // is unchanged, and a change under the pointer REBUILDS the box.
            let changed = self.ui.gameplay.elements[e].set_tooltip(text.clone());
            self.ui.gameplay.elements[e].tooltips_on = text.is_some();
            if let (Some((root, layout)), Some(id), Some(lid)) = (
                ids,
                self.tooltip_props.tooltip_id,
                self.tooltip_props.tooltip_layout,
            ) {
                let props = &mut self.ui.gameplay.elements[e].instance_props;
                props.retain(|(n, _)| *n != id && *n != lid);
                if root != 0 {
                    props.push((id, ac_dat::uilayout::PropValue::Integer(root)));
                }
                if layout != 0 {
                    props.push((lid, ac_dat::uilayout::PropValue::DataFile(layout)));
                }
            }
            if changed && self.tooltips.showing().is_some_and(|sh| sh.owner == e) {
                self.tooltips.reset();
            }
        }
        let state = ac_ui::tooltip::HoverState {
            entered,
            captured: self.mouse.capture.is_some(),
            mouse_left_window: self.mouse.left_window,
            cursor,
            display: self.ui.gameplay.display(),
        };
        // §3.19.11's two tooltip fonts, warmed before the closure borrows the
        // cache: a cold font measures (0, 0) and the box would never size.
        for f in [0x4000_0002u32, 0x4000_0015] {
            let _ = self.ui.font(f);
        }
        let media = &self.ui.surfaces;
        let measure = |text: &str, wrap: i32, font: Option<u32>| -> (i32, i32) {
            let Some(atlas) = font.and_then(|f| media.font(f)) else {
                return (0, 0);
            };
            let fb = ac_ui::text::fallback_for(&atlas, text, |d| media.font(d));
            let glyphs = ac_ui::text::GlyphFonts::new(&atlas, fb.as_deref());
            let lines: Vec<String> = text
                .split('\n')
                .flat_map(|para| ac_ui::text::wrap_words(glyphs, para, wrap))
                .collect();
            let w = lines.iter().map(|l| glyphs.measure(l)).max().unwrap_or(0);
            let h = atlas.font.max_char_height.max(1) as i32 * lines.len().max(1) as i32;
            (w, h)
        };
        let strings = &self.ui.strings;
        let r = self.tooltips.check(
            now,
            &self.ui.gameplay,
            &self.ui.set,
            &self.tooltip_props,
            &state,
            // §3.19.4 step 1's second rung: the authored
            // `UICore_Element_tooltip_entry`, which is a `StringInfo` and so
            // needs the string tables to become text. This is the whole
            // *chrome* population — option rows, toolbar buttons, map pins.
            Some(strings),
            &measure,
        );
        // Item TIPEXP1 — `framework.md` §3.19.2: the expire arm ends in `SwitchMouseOver(NULL)`.
        // The entered element is dropped (its leave, `MouseOverTop(false)`, `CheckCursor` — the
        // win32 leave's clear, §3.12.4), so a still pointer does not re-tooltip; a move re-enters.
        if r == Err(ac_ui::tooltip::NoTooltip::Expired) {
            self.entered_dropped = true;
            let n = self.mouse.switch_mouse_over_null();
            self.check_cursor();
            self.handle_notices(n);
        }
        self.tooltips.stamp(now);
        // `panels.md` §6.24.1: the wrapper's `Global_Loop` — the blink tick, then the hover
        // arm (its step-5 tooltip TEXT rides the answer; the box is the check's above).
        self.smartbox_global_loop();
    }

    /// **`gmRadarUI::DrawObjects`' hit test** — `panels.md` §6.9.2 step 6 and
    /// §6.9.7: it writes `m_iidObjectUnderMouse`
    /// ([`App::radar_under_mouse`](crate::play::App)) **and** `framework.md`
    /// §3.19.8's second runtime tooltip, from **one** winner.
    ///
    /// *"The hit test is done BY THE DRAW, not by the click."* There is no
    /// inverse transform and no proximity search over world positions: the
    /// draw walks the blips it is about to paint, compares each one's pixel to
    /// the LIVE cursor, and latches the nearest within 6 px. A click on the
    /// radar (§6.9.7, [`App::radar_click`]) merely **spends** that latch.
    ///
    /// Four things follow from it being a product of the draw rather than of a
    /// hover, and all four are retail's:
    ///
    /// 1. it runs every frame whether or not the radar is the entered element;
    /// 2. the tooltip text is the **blip's** object, not the radar's;
    /// 3. the latch a click spends is the **last pass's** — at §6.9.2's 40 Hz at
    ///    most one tick stale, and a radar that is not being repainted keeps
    ///    whatever it last latched;
    /// 4. the latch is written **before** `DrawBlip`, which is where
    ///    `m_bRadarBlank` lives — so a blanked radar shows no blips and still
    ///    names them and still selects them.
    ///
    /// The arithmetic and the pixels are `ac_ui::draw`'s
    /// ([`ac_ui::draw::radar_object_under_mouse`]), the same body the draw list
    /// places blips with, so the pick can never disagree with what was drawn.
    /// Note that §3.19.8 states the accept as *"under `0x25`"* and §6.9.7 as
    /// *"`≤ 0x24`"*: the same set over integers, and integers is what retail
    /// uses (two `IMUL`s, no floats).
    pub fn update_radar_under_mouse(&mut self, blips: &[ac_ui::binding::Blip]) {
        let Some(i) = self.ui.gameplay.get_element(RADAR_ELEMENT) else {
            return;
        };
        let rect = self.ui.gameplay.abs_rect(i);
        let centre = (
            rect.x + ac_ui::draw::RADAR_CENTER.0,
            rect.y + ac_ui::draw::RADAR_CENTER.1,
        );
        // The LIVE cursor, rebased to the same space the blip pixels are in.
        let cursor = (self.cursor.0 as i32, self.cursor.1 as i32);
        let latch =
            ac_ui::draw::radar_object_under_mouse(blips, centre, ac_ui::draw::RADAR_RADIUS, cursor);
        // "+0x348: copied into `m_iidObjectUnderMouse` if non-zero; +0x34E: a
        // zero latch clears the tooltip and drops the flag" — and the field is
        // zeroed at the TOP of every pass, so a zero winner really does clear
        // it rather than leaving the previous id behind.
        self.radar_under_mouse = latch;
        let text = (latch != 0).then(|| self.object_name(latch));
        let changed = self.ui.gameplay.elements[i].set_tooltip(text.clone());
        self.ui.gameplay.elements[i].tooltips_on = text.is_some();
        if changed && self.tooltips.showing().is_some_and(|sh| sh.owner == i) {
            self.tooltips.reset();
        }
    }

    /// The wire facts §6.9.2's two ladders read, for one directory object.
    /// `has_physics` — "`CObjectMaint` has a physics object for it" — is a create
    /// that carried a position.
    fn radar_object_of(&self, o: &crate::KnownObject) -> bind::RadarObject {
        bind::RadarObject {
            gid: o.gid.0,
            bitfield: self.session.object_bitfield(o.gid.0),
            blip_color: o.blip_color,
            radar_enum: o.radar_enum,
            object_type: o.object_type,
            monarch: o.monarch,
            has_physics: o.position.is_some(),
        }
    }

    /// The player's half of both ladders (rows 6–12 of the colour ladder, 1–4 of
    /// the shape ladder) and the fellowship roster, as `GetBlipColor` /
    /// `GetBlipShape` read them at a look.
    fn radar_viewer(&self) -> (bind::PlayerRadarState, Vec<u32>, Option<u32>) {
        let me = self.session.player_id().map(|i| i.0).unwrap_or(0);
        let my_weenie = self.session.objects().find(|o| o.gid.0 == me);
        let state = bind::PlayerRadarState {
            gid: me,
            is_pk: my_weenie
                .is_some_and(|o| bind::blips::virt::is_pk(self.session.object_bitfield(o.gid.0))),
            is_pk_lite: my_weenie.is_some_and(|o| {
                bind::blips::virt::is_pk_lite(self.session.object_bitfield(o.gid.0))
            }),
            monarch: my_weenie.and_then(|o| o.monarch),
        };
        let fellows = self
            .session
            .fellowship()
            .roster()
            .iter()
            .map(|(id, _)| *id)
            .collect();
        let leader = self.session.fellowship().leader().map(|i| i.0);
        (state, fellows, leader)
    }

    /// **`gmRadarUI::Init`** (`panels.md` §6.9.2 / §6.9.9, item RD2), from
    /// `RecvNotice_PlayerDescReceived`: `m_aRadarInfos` rebuilt from the object
    /// table — every object `AddObject` admits, with its colour and shape looked up
    /// once. From here the list is kept by events only. [DERIVED — declared, RD2 3] the
    /// order is our directory's iteration order (retail walks `object_table`'s buckets);
    /// it decides only the hover latch's exact-tie keeper.
    pub fn radar_init(&mut self) {
        let (me, fellows, leader) = self.radar_viewer();
        let fel = bind::FellowshipView {
            members: &fellows,
            leader,
        };
        let infos = self
            .session
            .objects()
            .map(|o| self.radar_object_of(o))
            .filter(|o| bind::blips::admits(o, &me, fel))
            .map(|o| bind::blips::look(&o, &me, fel))
            .collect();
        self.radar_infos = Some(infos);
    }

    /// **`gmRadarUI::AddObject`** on `ECM_Physics::SendNotice_CreateObject`
    /// (`0x186AE`, subscribed by `Init` — so nothing is added before the first
    /// `PlayerDesc`): the membership rule, then the entry appended with its look. A
    /// rebuild's create replaces the held entry (Remove + create).
    pub fn radar_add_object(&mut self, gid: u32) {
        if self.radar_infos.is_none() {
            return;
        }
        let (me, fellows, leader) = self.radar_viewer();
        let fel = bind::FellowshipView {
            members: &fellows,
            leader,
        };
        let info = self
            .session
            .objects()
            .find(|o| o.gid.0 == gid)
            .map(|o| self.radar_object_of(o))
            .filter(|o| bind::blips::admits(o, &me, fel))
            .map(|o| bind::blips::look(&o, &me, fel));
        if let Some(list) = self.radar_infos.as_mut() {
            list.retain(|e| e.gid != gid);
            list.extend(info);
        }
    }

    /// The entry leaves on its `ECM_Physics::SendNotice_BeingDeleted` (`0x186AF`).
    pub fn radar_remove_object(&mut self, gid: u32) {
        if let Some(list) = self.radar_infos.as_mut() {
            list.retain(|e| e.gid != gid);
        }
    }

    /// The re-look (`panels.md` §6.9.2): colour and shape recomputed for the
    /// entries named — one object on its `ChangeRadarLook` or its own quality
    /// change, `None` = every entry (a quality change on the PLAYER). Membership is
    /// not re-run.
    pub fn radar_relook(&mut self, gid: Option<u32>) {
        let Some(list) = self.radar_infos.as_ref() else {
            return;
        };
        if gid.is_some_and(|g| !list.iter().any(|e| e.gid == g)) {
            return;
        }
        let (me, fellows, leader) = self.radar_viewer();
        let fel = bind::FellowshipView {
            members: &fellows,
            leader,
        };
        let looks: Vec<(u32, bind::RadarInfo)> = list
            .iter()
            .filter(|e| !gid.is_some_and(|g| g != e.gid))
            .filter_map(|e| {
                let o = self.session.objects().find(|o| o.gid.0 == e.gid)?;
                Some((e.gid, bind::blips::look(&self.radar_object_of(o), &me, fel)))
            })
            .collect();
        if let Some(list) = self.radar_infos.as_mut() {
            for (g, info) in looks {
                if let Some(e) = list.iter_mut().find(|e| e.gid == g) {
                    *e = info;
                }
            }
        }
    }

    /// **`gmRadarUI::DrawObjects`** (`panels.md` §6.9.9), once per radar paint: the
    /// event-kept list placed from each body's LIVE `m_position`
    /// ([`App::object_m_position`] — a tracked creature's simulated position, the
    /// frame its model is drawn at) against the player's own live position. No
    /// wire position, no cached position, no smoothing.
    fn radar_draw_objects(&self, selected: Option<u32>) -> Vec<ac_ui::binding::Blip> {
        let Some(infos) = self.radar_infos.as_ref() else {
            return Vec::new();
        };
        // Item LF5 — `ui/frontend.md` §3.6.5.3 item 6's "undefined in retail" row: `DrawObjects`
        // ignores `convert_to_player_space`'s 0 and reads a blip vector nothing wrote. [DERIVED —
        // a departure from an undefined read: no blip for an entry before the player's create.]
        let Some(player) = self.body_position() else {
            return Vec::new();
        };
        bind::radar_blips(&player, infos, |g| self.object_m_position(g), selected)
    }

    /// `panels.md` §6.24 step 5 + `framework.md` §3.19.10 — the **3D world**
    /// tooltip, the one the retail shots show floating over a Town Crier
    /// or a portal.
    ///
    /// Three things separate it from every other tooltip:
    ///
    /// - **its switch is a different switch.** `Misc.TooltipEnable` gates every
    ///   UI tooltip; this one is gated by **`PlayerOption 0x08 ShowTooltips`**
    ///   (`options_` bit `0x100`), a *character* option saved to the server. A
    ///   client that hangs the inventory tooltip off `ShowTooltips` gets both
    ///   wrong.
    /// - **it waits for the hover like every UI tooltip** (`framework.md` §3.19.10.1,
    ///   A·R532; item TIPWORLD1). `RecvNotice_SmartBoxObjectFound` runs `SetTooltip` and
    ///   ORs the `+0xA4` bit on the wrapper, **on a change of found id only**; the box is
    ///   raised by §3.19.2's `CheckTooltip` once the pointer has been still for
    ///   `Misc.TooltipDelay` (0.25 s), at the resting cursor + 32, never following
    ///   ([`App::update_tooltip`], where the wrapper is the entered element over the world).
    ///   The direct `ResetTooltip` + `StartTooltipAtMouse(0.0)` is taken ONLY while a
    ///   drag-and-drop element exists (`m_dragElement`) and the cursor is inside the render
    ///   viewport — the one immediate 3D tooltip.
    /// - the text is the object's `NAME_APPROPRIATE` name with **no count**.
    ///
    /// [DERIVED — the owner element] §6.24 puts the tooltip on the
    /// `UIElement_SmartBoxWrapper`. This client hides the smartbox subtree and
    /// draws the world itself ([`App::over_world`]), so the wrapper element is
    /// the owner here too but the ROOT is the one §3.19.11 calls "the common
    /// one" — see [`WORLD_TOOLTIP_ROOT`].
    ///
    /// **Item PICK1:** this is step 5 of the ONE handler ([`App::smartbox_object_found`]),
    /// run on every answer whatever its reason, with the filtered found id.
    ///
    /// **Item PICK2:** the gate is the found id itself, before `ShowTooltips` is read; on a
    /// change the tooltip is started or cleared, the id remembered, and then
    /// `ClientUISystem::UpdateCursorState` runs ([`App::update_cursor_state`]) — the ONE site
    /// that refreshes §6.23.2's `found` term.
    pub fn world_tooltip_found(&mut self, id: Option<u32>) {
        // "On a change of found id only" — the whole of step 5's gate, BEFORE the name is
        // built (item UIFRAME1: a hover over one object builds its name once).
        if id == self.world_tooltip_id {
            return;
        }
        self.world_tooltip_id = id;
        self.world_tooltip_start(id);
        self.update_cursor_state();
    }

    /// Step 5's tooltip half (`panels.md` §6.24.4 step 5; `framework.md` §3.19.10.1, A·R532;
    /// item TIPWORLD1): with `PlayerModule::ShowTooltips` on and a non-zero id, the wrapper's
    /// tooltip becomes the object's `NAME_APPROPRIATE` name and its `+0xA4` bit is set
    /// (`SetTooltip`); otherwise both are cleared (`ClearTooltip`). §3.19.7 on the write: a
    /// change while the wrapper's box shows is `ResetTooltip` — the box goes, the hover
    /// unlatches, and the per-frame check re-arms (the new name appears at once only if the
    /// pointer has already been still for the delay, else after the next settle); found id 0
    /// deletes it at once; equal text does nothing. **The box itself is started here ONLY
    /// while a drag-and-drop element exists** (`m_dragElement`, tested FIRST) and the cursor
    /// is inside the render viewport: `ResetTooltip` + `StartTooltipAtMouse(0.0)` at the
    /// cursor. Outside a drag the box is [`App::update_tooltip`]'s, after the delay.
    fn world_tooltip_start(&mut self, id: Option<u32>) {
        // `PlayerModule::ShowTooltips` — PlayerOption 0x08.
        let show = self
            .session
            .player_description()
            .and_then(|d| bind::player_option_value(&d.module, 0x08))
            .unwrap_or(true);
        let id = id.filter(|_| show);
        // The owner: the wrapper element (the owner-element note in the doc comment above).
        let Some(owner) = self.ui.gameplay.get_element(SMARTBOX_3D) else {
            return;
        };
        // `SetTooltip(name)` + `or [ebx+0xA4], 0x20`, or `ClearTooltip`: the text and the bit
        // on the wrapper. `set_tooltip` is §3.19.7's compare — equal text changes nothing.
        let name = id.map(|g| self.object_name(g));
        let changed = self.ui.gameplay.elements[owner].set_tooltip(name.clone());
        self.ui.gameplay.elements[owner].tooltips_on = name.is_some();
        // §3.19.7: the owner's text changed under a showing box → `ResetTooltip` (the box
        // deleted, the hover unlatched, `m_lastMouseMoveTime` left alone so the check re-arms).
        if changed && self.tooltips.showing().is_some_and(|sh| sh.owner == owner) {
            self.tooltips.reset();
        }
        let Some(name) = name else {
            return;
        };
        // §3.19.10.1 item 5 / §6.24.4 step 5's PRECISION: the direct start sits behind
        // `m_dragElement` non-null — `StartDragandDrop` has fired for an item or a spell
        // (`ItemDrag::active` / `SpellDrag::active`) — and then the viewport test. The
        // capture a live drag holds blocks `CheckTooltip`'s arm, so this is the only road to a
        // box mid-drag.
        let drag_live =
            self.drag.is_some_and(|d| d.active) || self.spellbar.drag.is_some_and(|d| d.active);
        if !drag_live {
            return;
        }
        let at = (self.cursor.0 as i32, self.cursor.1 as i32);
        let vp = self.ui.game_viewport();
        let inside = at.0 >= vp.x && at.1 >= vp.y && at.0 < vp.x + vp.w && at.1 < vp.y + vp.h;
        if !inside {
            return;
        }
        // `ResetTooltip` + `StartTooltipAtMouse(0.0)`, at the cursor, now.
        self.tooltips.reset();
        let state = ac_ui::tooltip::HoverState {
            entered: None,
            captured: false,
            mouse_left_window: false,
            cursor: at,
            display: self.ui.gameplay.display(),
        };
        for f in [0x4000_0002u32, 0x4000_0015] {
            let _ = self.ui.font(f);
        }
        // §3.19.4 steps 2-3, taken off the wrapper's OWN authoring: the
        // `classic_smartbox` root authors `tooltip_ID` 0x10000395 and
        // `tooltip_layout` 0x21000041 in both DAT sets, so this path uses the
        // element's own numbers exactly as a hover would, and
        // [`WORLD_TOOLTIP_ROOT`] is only the fallback.
        // [CONFIRMED — `hud_tooltips::the_smartbox_wrappers_own_tooltip_authoring_is_reported`]
        let (root_id, layout) = {
            let el = &self.ui.gameplay.elements[owner];
            let word = |name: Option<u32>| match name.and_then(|n| el.inq_property(n)) {
                Some(ac_dat::uilayout::PropValue::Integer(v))
                | Some(ac_dat::uilayout::PropValue::DataFile(v))
                | Some(ac_dat::uilayout::PropValue::Enum(v)) => Some(*v),
                _ => None,
            };
            (
                word(self.tooltip_props.tooltip_id).unwrap_or(WORLD_TOOLTIP_ROOT),
                word(self.tooltip_props.tooltip_layout)
                    .filter(|d| *d != 0 && *d != u32::MAX)
                    .unwrap_or(ac_ui::tooltip::LAYOUT),
            )
        };
        let media = &self.ui.surfaces;
        let measure = |text: &str, wrap: i32, font: Option<u32>| -> (i32, i32) {
            let Some(atlas) = font.and_then(|f| media.font(f)) else {
                return (0, 0);
            };
            let fb = ac_ui::text::fallback_for(&atlas, text, |d| media.font(d));
            let glyphs = ac_ui::text::GlyphFonts::new(&atlas, fb.as_deref());
            let lines: Vec<String> = text
                .split('\n')
                .flat_map(|para| ac_ui::text::wrap_words(glyphs, para, wrap))
                .collect();
            let w = lines.iter().map(|l| glyphs.measure(l)).max().unwrap_or(0);
            let h = atlas.font.max_char_height.max(1) as i32 * lines.len().max(1) as i32;
            (w, h)
        };
        let _ = self.tooltips.start_tooltip(
            &self.ui.set,
            &self.tooltip_props,
            layout,
            root_id,
            owner,
            name,
            &state,
            &measure,
        );
        self.tooltips.stamp(self.now());
    }

    /// **Item PICK1 — `UIElement_SmartBoxWrapper::Global_Loop`** (`panels.md` §6.24.1/
    /// §6.24.4): the blink tick FIRST, then the hover arm — `sr_MouseOver` at the pointer, every
    /// frame, under the ladder's `< 1` guard ([`App::arm_world_pick`]). The answer arrives one
    /// world draw later (§6.24.3) and the handler runs step 5's tooltip
    /// ([`App::world_tooltip_found`]). `Global_Loop` has no capture test (`panels.md` §6.23.2.1,
    /// item CURSOR1): the hover arm runs under a Dragbar / Resizebar capture too. No arm while
    /// the tunnel hides the world (item LO1).
    pub fn smartbox_global_loop(&mut self) {
        self.tick_world_blink();
        if !self.portal.state().shows_tunnel() {
            self.arm_world_pick(crate::partlight::sr::MOUSE_OVER);
        }
    }

    /// `framework.md` §3.19.9 applied to one frame's draw list.
    ///
    /// For every `Text` the walk emitted, if its element authors
    /// `UICore_Text_auto_tooltip_truncated_text` then its runtime tooltip is
    /// the full string while the string does not fit its text box, and
    /// nothing while it does. **Both arms matter**: §3.19.7 ties the runtime
    /// text to mouse-visibility, so this is also what makes a truncated
    /// label hit-testable and an untruncated one click-through.
    ///
    /// The fit test is the composite's own (`ac_ui::draw`): the element rect
    /// less §4.5's four margins, measured in the style's resolved font —
    /// width alone for a one-line Text, and the wrapped block's width and
    /// height otherwise. [DERIVED for the wrapping half: §3.19.9 says only
    /// "whether the string fits its box", and 38 of the authors are Text
    /// nodes whose `one_line` we read from the DAT rather than assume.]
    pub fn sync_truncation_tooltips(&mut self, items: &[ac_ui::draw::DrawItem]) {
        let Some(prop) = self.tooltip_props.auto_truncated else {
            return;
        };
        // The authors, and the Text item each of them actually drew. The walk
        // reports ABSOLUTE boxes while `UiElement::rect` is parent-relative,
        // so the join is on `abs_rect` — matching on the raw rect silently
        // finds only root elements, which is a way to implement this rule and
        // have it never fire. An author that drew nothing has no string to
        // fit, so its tooltip clears.
        let mut work: Vec<(usize, Option<TruncCandidate>)> = Vec::new();
        // Item UF1: the `0xD0` authors are a property of the tree's shape — found once per
        // shape, not by reading every element's property chain on each rebuilt list.
        let rev = self.ui.gameplay.structure_rev;
        if self.truncation_authors.as_ref().map(|(r, _)| *r) != Some(rev) {
            let authors = (0..self.ui.gameplay.elements.len())
                .filter(|&i| {
                    matches!(
                        self.ui.gameplay.elements[i].inq_property(prop),
                        Some(ac_dat::uilayout::PropValue::Bool(true))
                    )
                })
                .collect();
            self.truncation_authors = Some((rev, authors));
        }
        let authors = self
            .truncation_authors
            .as_ref()
            .map(|(_, a)| a.clone())
            .unwrap_or_default();
        for i in authors {
            let id = self.ui.gameplay.elements[i].desc.element_id;
            let abs = self.ui.gameplay.abs_rect(i);
            let drew = items.iter().find_map(|it| match it {
                ac_ui::draw::DrawItem::Text {
                    element,
                    rect,
                    text,
                    style,
                    ..
                } if *element == id && *rect == abs && !text.is_empty() => {
                    // §4.5: the text box is the rect less the four margins.
                    let [ml, mr, mt, mb] = style.margins;
                    style.font.map(|font| TruncCandidate {
                        text: text.clone(),
                        boxed: Rect {
                            x: rect.x + ml,
                            y: rect.y + mt,
                            w: rect.w - ml - mr,
                            h: rect.h - mt - mb,
                        },
                        font,
                        one_line: style.one_line,
                    })
                }
                _ => None,
            });
            work.push((i, drew));
        }
        for (_, d) in &work {
            if let Some(c) = d {
                let _ = self.ui.font(c.font);
            }
        }
        for (i, drew) in work {
            let want = drew.and_then(|c| {
                let atlas = self.ui.surfaces.font(c.font)?;
                let fb = ac_ui::text::fallback_for(&atlas, &c.text, |d| self.ui.surfaces.font(d));
                let glyphs = ac_ui::text::GlyphFonts::new(&atlas, fb.as_deref());
                let fits = if c.one_line {
                    glyphs.measure(&c.text) <= c.boxed.w
                } else {
                    let lines: Vec<String> = c
                        .text
                        .split('\n')
                        .flat_map(|para| ac_ui::text::wrap_words(glyphs, para, c.boxed.w))
                        .collect();
                    let h = atlas.font.max_char_height.max(1) as i32 * lines.len().max(1) as i32;
                    h <= c.boxed.h && lines.iter().all(|l| glyphs.measure(l) <= c.boxed.w)
                };
                ac_ui::tooltip::auto_tooltip(true, &c.text, fits)
            });
            let el = &mut self.ui.gameplay.elements[i];
            let changed = el.set_tooltip(want.clone());
            el.tooltips_on = want.is_some();
            if changed && self.tooltips.showing().is_some_and(|sh| sh.owner == i) {
                self.tooltips.reset();
            }
        }
    }

    pub fn compose_hud(&mut self) -> Result<Vec<u8>, String> {
        self.compose_hud_at(None)
    }

    /// [`App::compose_hud`] with this frame's selection indicator placed off `plan` — the
    /// same [`App::place_indicator`] the window frame runs (item PP2: the captures had
    /// painted the pips straight onto the canvas, outside the owner sync).
    pub fn compose_hud_at(
        &mut self,
        plan: Option<&crate::worldframe::FramePlan>,
    ) -> Result<Vec<u8>, String> {
        // Item PF2: a capture rasters the WHOLE list, so it is always built fresh.
        self.hud_list_cache = None;
        // §6.9.4 (item RC5): `OnDraw` writes the indicator's elements before the list.
        if let Some(plan) = plan {
            self.place_indicator(plan);
        }
        let list = self.hud_draw_list(true)?;
        // §4.7: the capture reads the two holes' scenes back (its own readback, off the
        // window's frame — item DV1).
        let doll_px = self.doll_shown().then(|| self.render_doll()).flatten();
        let avatar_px = self
            .examine_avatar_shown()
            .then(|| self.render_examine_avatar())
            .flatten();
        // Item VP2: the capture runs the frame's object sync on the gameplay tree and
        // drops the spans of owners with no surface (`uiframe::sync_owners`), exactly as
        // the window frame does — at 2560 wide the display-sized SBOX gets none.
        let mut items: Vec<ac_ui::draw::DrawItem> = Vec::new();
        for (tag, v) in list.chunks {
            if tag == crate::play::uiquads::TREE_GAMEPLAY {
                let found = ac_ui::draw::owner_spans(&v);
                // Item UT2: each owner's region Graphic decoded first (a mode-2 owner's size).
                for d in crate::play::uiframe::region_graphics(&found) {
                    self.ui.surface(d);
                }
                let surfaces = &self.ui.surfaces;
                let refused =
                    crate::play::uiframe::sync_owners(&mut self.ui.gameplay, &found, &|d| {
                        crate::play::uiframe::decoded_size(surfaces.get(&d))
                    });
                let mut kept = ac_ui::draw::without_owners(&v, &refused);
                // Item UT2: a stretched owner is captured stretched (`widgets.md` §3.1.6 (b)).
                ac_ui::draw::with_surfaces(&mut kept, &self.ui.gameplay);
                items.extend(kept);
            } else {
                items.extend(v.iter().cloned());
            }
        }
        let mut viewport = |el: u32, _rect: Rect| match el {
            panels::paperdoll::DOLL_VIEWPORT => doll_px.clone(),
            panels::examination::CREATURE_VIEWPORT => avatar_px.clone(),
            _ => None,
        };
        let mut canvas = self.ui.compose_canvas(&items, &mut viewport);
        // Item V: `--debug-line`, drawn LAST in screen space over everything
        // above. `debugline::apply` is a no-op with the flag off, so the HUD
        // is byte-identical then (`cargo xtask parity debug-line` [H]).
        self.apply_debug_line(&mut canvas);
        Ok(canvas)
    }

    /// Item V's `--debug-line` over a display-sized canvas (a no-op with the flag off).
    fn apply_debug_line(&mut self, canvas: &mut [u8]) {
        // Item DL1 (2026-10-05): `--debug-line=minimal` — the figures alone.
        if self.args.debug_line_minimal {
            if let Some(atlas) = self.ui.font(crate::debugline::FONT) {
                let origin = self.debug_line_origin();
                let (w, h) = self.ui.display;
                let overlay = crate::debugline::Overlay::figures_only(&self.debug_figures());
                crate::debugline::apply_overlay(canvas, w, h, &atlas, &overlay, origin);
            }
            return;
        }
        let lines = if self.args.debug_line {
            self.debug_lines()
        } else {
            Vec::new()
        };
        let atlas = if self.args.debug_line {
            self.ui.font(crate::debugline::FONT)
        } else {
            None
        };
        let origin = self.debug_line_origin();
        let (w, h) = self.ui.display;
        crate::debugline::apply(
            self.args.debug_line,
            canvas,
            w,
            h,
            atlas.as_deref(),
            &lines,
            origin,
        );
    }

    /// **Item UP1 — the UI's notice key**: the inbound events applied, the client-side notices
    /// ([`App::ui_notice`]) and the gameplay tree's shape revision. A writer that runs "on its
    /// notices" runs when this moved since its last run (`ui/widgets.md` §4.2.1 (f)). **Item
    /// UIFRAME1:** an input event is not a notice (`framework.md` §3.18.5) — a mouse move or a
    /// key moves nothing here; only the handler it is routed to writes, and says so.
    pub fn ui_notice_key(&self) -> (u64, u64, u64) {
        (
            self.ui_events,
            self.ui_notices,
            self.ui.gameplay.structure_rev,
        )
    }

    /// **Item UIFRAME1 — a client-side notice** (`framework.md` §3.18.3 / §3.18.5): the
    /// selection changed, a player option was written, a desired component level was set —
    /// the writes the HUD's session-derived writers (`hud_notice_writes`) read that are not an
    /// inbound event. Called where the write happens, never per input.
    pub fn ui_notice(&mut self) {
        self.ui_notices = self.ui_notices.wrapping_add(1);
    }

    /// **Item UP1** — every value the item cells' bindings read that is NOT the session's
    /// (the session changes only through [`App::on_event`], which the notice key counts):
    /// the selection, the drag hover, the open container, the ground window, the spell bar's
    /// bank / selection / name line, the spellbook's rows and highlight, the ghosted
    /// shortcuts, the trade and sell marks, the vendor's lists and badges, and the split
    /// box. Folded into one hash (the maps order-free) so a writer our client runs off a tick
    /// — `tick_combat_mode`'s ghosting, a range check closing a window — counts as the
    /// notice it is.
    /// **Item FT4 — the item cells' NOTICE** (`widgets.md` §4.2.1 (b): `ItemAttributesChanged`
    /// and the hosts' re-lists): every client-side writer of a value the cells' bindings read
    /// — the selection, the drag hover, the open container, the ground window, the spell bar's
    /// bank / selection / name line, the spellbook's rows and highlight, the ghosted shortcuts,
    /// the trade and sell marks, the vendor's lists and badges, the split box — calls this
    /// where it writes. The cell pass runs on the frame the counter moved, never by hashing
    /// those values per frame (the fingerprint `item_inputs_fingerprint` did until FT4; it
    /// stays for the probes' reads).
    pub fn item_notice(&mut self) {
        self.item_notice_rev = self.item_notice_rev.wrapping_add(1);
    }

    pub fn item_inputs_fingerprint(&self) -> u64 {
        use std::hash::{BuildHasher, Hash, Hasher};
        let b =
            std::hash::BuildHasherDefault::<std::collections::hash_map::DefaultHasher>::default();
        let one = |v: &dyn Fn(&mut std::collections::hash_map::DefaultHasher)| {
            let mut h = b.build_hasher();
            v(&mut h);
            h.finish()
        };
        let set = |it: &mut dyn Iterator<Item = u64>| it.fold(0u64, u64::wrapping_add);
        let mut h = b.build_hasher();
        self.selected.hash(&mut h);
        self.drag_hover.hash(&mut h);
        self.open_container.hash(&mut h);
        (self.ground.window, self.ground.grid).hash(&mut h);
        self.spellbar.selected.hash(&mut h);
        self.spellbar.endowment_selected.hash(&mut h);
        self.spellbar.open_bank.hash(&mut h);
        self.spellbar_open_bank().hash(&mut h);
        self.spellbar_name_line.hash(&mut h);
        self.spellbook_highlight.hash(&mut h);
        self.spellbook_list.hash(&mut h);
        set(&mut self.ghosted_shortcuts.iter().map(|g| one(&|h| g.hash(h)))).hash(&mut h);
        set(&mut self.trade_state.iter().map(|p| one(&|h| p.hash(h)))).hash(&mut h);
        set(&mut self.vendor.sell_state.iter().map(|p| one(&|h| p.hash(h)))).hash(&mut h);
        set(&mut self.vendor.badges.iter().map(|p| one(&|h| p.hash(h)))).hash(&mut h);
        self.vendor.listed.hash(&mut h);
        self.vendor.buy_cells.hash(&mut h);
        self.vendor.sell_cells.hash(&mut h);
        self.vendor.shop_vendor.hash(&mut h);
        (self.split.shown, self.split.split_size).hash(&mut h);
        self.text_field_text(panels::toolbar::STACK_ENTRY)
            .hash(&mut h);
        (!self.item_notices.is_empty()).hash(&mut h);
        h.finish()
    }

    /// Everything the HUD draws this frame, as a draw list per TREE (the gameplay HUD, each
    /// open dialog, the tooltip, the two drag ghosts — `crate::play::uiquads`' tags), plus
    /// the live pixels of the two Viewport holes. Captures raster it into one plane
    /// ([`App::compose_hud`]); the window draws it owner by owner (item DD1, ADR 0013).
    /// **Item FT4:** the body runs TWICE a frame — at W8 (`w8` true: the notices' writes, W8d's
    /// tooltip, then the list) and at the render step (`w8` false: the list alone, for the
    /// owners the world plan's indicator just marked). Nothing in it polls per frame: every
    /// write below runs on its notice key, and the gameplay list is patched per marked owner.
    pub fn hud_draw_list(&mut self, w8: bool) -> Result<HudDrawList, String> {
        if w8 {
            self.hud_notice_writes();
        }
        self.hud_list_build()
    }

    /// Element message `0x18` (a show): the stat pages answer it with `Update()`
    /// (`ui/panels.md` §6.2; item DD1 stage 2). Item FT4: with the `0x18` deliveries
    /// (`deliver_visibility_edges`), not on the draw.
    pub fn hud_show_edges(&mut self) {
        let shown = self.ui.gameplay.take_shown();
        if shown.is_empty() {
            return;
        }
        if shown.iter().any(|&i| {
            let id = self.ui.gameplay.elements[i].desc.element_id;
            id == SUB_ATTRIBUTES || id == SUB_SKILLS
        }) {
            self.stat_panels_update();
        }
        if let Some(t) = self.ui.panel_tab(panels::vitae::PANEL_ID) {
            if shown.contains(&t) {
                self.vitae_update();
            }
        }
        if let Some(t) = self.ui.panel_tab(panels::characterinfo::PANEL_ID) {
            if shown.contains(&t) {
                self.char_info_update();
            }
        }
    }

    /// §6.14: the Link Status text refreshes on the show and every 5 s while shown; §6.12's
    /// link indicator state on its 4 s clock. Item FT4: `gmUIElement_LinkStatusIndicator` /
    /// `gmLinkStatusUI`'s message-3 call (`physics/frame.md` §3.7.3), not the draw's.
    pub fn link_status_tick(&mut self) {
        let now = self.now();
        let link_visible = self.panel_shown(panels::linkstatus::PANEL_ID);
        let strings = launched::Strings {
            tables: &self.ui.strings,
            fmt: &self.ui.number_format,
        };
        if self
            .link_text
            .tick(now, link_visible, &mut self.link_stats, strings)
        {
            self.link_status_write();
        }
        self.link_state = self.link.tick(now);
    }

    /// The writes the HUD's panels make on their notices — each behind the key its notice
    /// moves, never per frame (item FT4; `widgets.md` §4.2.1; frame-loop audit E8) — then
    /// W8d's `CheckTooltip`.
    fn hud_notice_writes(&mut self) {
        // Item CP1 — `UpdateBuyRates(INVALID_DID)` (`panels.md` §6.4.3), what the login's
        // PlayerDescription notice and `PostInit` run: once, the first time the components
        // list has a component row.
        // Item CP2 — the tracker's add order, before anything reads a row's first object
        // (run with the update below, item UP1).
        // Item CP1 / DD1: `UpdateComponents` on the tracker's notice, rows then content.
        // **Item UP1** — the tracker is fed by the inventory's notices (`panels.md` §6.4.3:
        // an object added / removed / restacked in the player's possession) — all inbound
        // events — so the stamp, the update and the first seed run when the notice key moved.
        let components_key = self.ui_notice_key();
        if self.components_key != Some(components_key) {
            self.components_key = Some(components_key);
            self.components_stamp();
            self.components_update();
            // §3.17.4: `RecvNotice_UpdateSpellComponents` → the spell body's overlays (AP2).
            self.spell_examine_update_components();
            if !self.components_buy_rates_seeded
                && self
                    .component_rows()
                    .iter()
                    .any(|r| matches!(r, crate::play::components::ComponentRow::Entry(_)))
            {
                self.components_buy_rates_seeded = true;
                self.update_buy_rates(None);
            }
        }
        // A compose can be asked for outside the frame loop (every gate shot is
        // one), and §6.1.1's program advances on the clock, not on frames.
        self.tick_sel_field_flash();
        // Item SB1: no per-frame scrollbar placement. `UpdateScrollingArea` runs from a bar's
        // `UpdateLayout` only — a write, a resize, a changed offset / paper / box
        // (`widgets.md` §4.8.4 item 2) — and a bound bar is first placed at its scrollable's
        // `PostInit` (item 4; `UiEnv::open`'s `post_init_scrollables`). An idle frame places
        // and marks nothing.
        // §5.4.4: the toolbar / chat-band buttons light off the SHOWN panel — on the frame a
        // visibility flip (the notice) happened, never otherwise (item UF1).
        let pressed = self.mouse.pressed_button();
        self.ui.illuminate(pressed);
        // The session-derived writes, on the notice key (an inbound event, a client-side
        // notice, the tree's shape — `ui_notice_key`), never on a frame none moved (item FT4),
        // and never on an input (item UIFRAME1, `framework.md` §3.18.5).
        // [DERIVED — retail's panels each register a handler for their own notice
        // (`framework.md` §3.18.3); this client's notices are the event / notice counters, so a
        // panel's `Update` runs on ANY inbound event's frame, writing only a changed value.]
        let nk = self.ui_notice_key();
        if self.hud_notice_key != Some(nk) {
            self.hud_notice_key = Some(nk);
            // §6.5 / §6.29: `UpdateSwearButton`, `UpdateBreakButton`, the Kick, the option
            // checkboxes and the field collapse, on their panel's notices (item DD1).
            self.ui.sync_social(&self.social_sync());
            // `UpdateAetheria` (`panels.md` §6.3): the three sigil slots follow PropertyInt 322
            // — the login blob and every int-322 update are inbound events.
            let aetheria = self
                .session
                .player_properties()
                .and_then(|p| p.ints.get(&panels::paperdoll::AETHERIA_BITFIELD).copied())
                .unwrap_or(0);
            self.ui.set_aetheria(aetheria);
            self.vitae_on_notice();
        }
        // §4.8 for the five chat logs (`ui/chat.md` §5.1): the paper is the wrapped
        // runs, which a window resize re-wraps. **Item UP1** — `ResizeScrollableArea` runs
        // when the log's text changes (the pane's `rev`) or its box does (a relayout, a
        // resize — the tree's shape), not every frame (§4.3.2 item 2). **Item UIFRAME1** — the
        // relayout bit (`widgets.md` §4.5.7): a new line or a truncation (`rev`), the box's
        // size, the font / justification (the tree's shape); never the input counter or the
        // frame.
        for i in 0..self.chat_panes.len() {
            if let Some(e) = self.ui.chat_log_of(self.chat_panes[i].window_id) {
                self.chat_log_recalculate(i, e.log);
            }
        }
        // §4.5.5 item 4 / §4.8.3 item 10 for EVERY other scrolled Text (item UF2): a text
        // write sets the dirty bit, and the next reader or draw runs `RecalculateGlyphList`,
        // which hands `ResizeScrollableArea` the re-wrapped extent plus the margins — so the
        // bar's range follows the text. Character Information `0x1000011D`, the effects info
        // `0x10000126` and the editable scrolled fields had no caller at all, so an
        // overflowing text showed no thumb. Run here, once per drawn frame, when the Text's
        // string, box or font changed since it was last measured (an unchanged paper is a
        // no-op in `ResizeScrollableArea`, §4.3.2 item 2). The chat logs (above), the
        // examine body and the inscription (earlier) keep their own callers.
        // Item UF1: the dirty bit is set by the write, and a write (or a box change) MARKS
        // (ADR 0013; `widgets.md` §3.1.2), so the walk runs once a mark has landed since it last
        // ran (`mark_rev`: a mark made anywhere in a frame, even after this point, is seen on the
        // next) or the tree's shape changed — never on a frame after which nothing marked.
        let key = (self.ui.gameplay.mark_rev, self.ui.gameplay.structure_rev);
        if self.scrolled_texts_synced_rev != Some(key) {
            self.scrolled_texts_synced_rev = Some(key);
            self.sync_other_scrolled_texts();
            // §4.8 for the examination body: its paper is what its own bar scrolls, and it
            // changes with every appraisal (a text write, which marks — item FT4: on the mark,
            // with the other scrolled Texts, not per frame).
            if let Some(v) = self.examine_shown.as_ref() {
                let spans: Vec<(String, u32)> =
                    v.body.iter().map(|s| (s.text.clone(), 0u32)).collect();
                self.ui
                    .sync_text_scrollable(panels::examination::ITEM_TEXT, &spans);
            }
            // §4.8 / §4.8.3 for the inscription Text (`panels.md` §6.25.9, item ED2): its paper
            // is the field's glyphs (`ResizeScrollableArea` on every text change), so its bar
            // `0x1000046E` — `hide_when_disabled` 1 — hides while the text fits, as retail's.
            if let Some(text) = self
                .text_field_text(panels::examination::ITEM_INSCRIPTION)
                .map(str::to_string)
            {
                self.ui
                    .sync_text_scrollable(panels::examination::ITEM_INSCRIPTION, &[(text, 0)]);
            }
        }
        // §6.12: the six indicators enter their law states off the live stores — the load
        // from M6/M9, the effect tally and vitae from the M8 registry, the link from the
        // transport's heard-from clock (the 4 s listener's `link_state`, item FT4). Each
        // indicator's `Update` runs on its own notice or clock — Burden on `LoadChanged`,
        // Effects on `EnchantmentsChanged`, Vitae on `VitaeChanged` (all inbound events: the
        // notice key), LinkStatus on its 4 s clock. The inputs are READ only when one of those
        // moved (item FT4: `registry.counts()` walked no registry on a quiet frame); the laws
        // are entered when the inputs or the tree's shape changed (item UF1). A release does
        // NOT re-enter them (item EF1).
        let ikey = (nk, self.link_state, self.ui.gameplay.structure_rev);
        if self.indicators_inputs_for != Some(ikey) {
            self.indicators_inputs_for = Some(ikey);
            let has_registry = self.session.player_description().is_some();
            let registry = self.session.enchantments();
            let inputs = bind::indicator::IndicatorInputs {
                load: self.burden_load,
                effects: has_registry.then(|| registry.counts()),
                vitae_mod: registry.vitae().map(|e| e.stat_mod.value),
                link_state: self.link_state,
                // Item USE2 — `gmUIElement_MiniGameIndicator` (§6.12): `BeginGame` → 1,
                // `EndGame` → 0xD; the state is [`App::minigame_lamp`].
                minigame: self.minigame_lamp,
                // Item PSTORM1 — `gmUIElement_PortalStormIndicator::Update` (§6.12): > 0 → lit.
                portal_storm: self.portal_storm_level > 0.0,
            };
            let key = (inputs, self.ui.gameplay.structure_rev);
            if self.indicators_entered_for != Some(key) {
                self.indicators_entered_for = Some(key);
                self.indicator_states = self.ui.set_indicators(&inputs, &self.mouse);
            }
        }
        self.item_cells_on_notice();
    }

    /// **`gmUIElement_MiniGameIndicator::RecvNotice_BeginGame(game_id)`** (`panels.md` §6.12;
    /// item USE2): state **1**. Its one sender is `CM_Game::SendNotice_BeginGame` from
    /// `CPlayerSystem::UsingItem` on `DetermineUseResult` = 7 (`world/inventory.md` §3.15) — the
    /// lamp lights the moment a game board is USED, before any round trip. The state is entered
    /// off `minigame_lamp` on the notice key (`indicators_inputs_for`), which this moves. The
    /// `EndGame` that clears it (→ 0xD) has exactly two callers, both `gmMiniGameUI`'s
    /// (`RecvNotice_GameOver` with `winner == −2`; `RecvNotice_TryToQuitGame(true)`) — the chess
    /// window, U181 / CG1.
    pub fn minigame_begin_game(&mut self, game: u32) {
        self.minigame_lamp = true;
        self.ui_notice();
        self.log(&format!(
            "use {}: §3.15 code 7 — BeginGame, the §6.12 minigame lamp lit",
            self.object_name(game)
        ));
    }

    /// **`gmUIElement_PortalStormIndicator::Update(level)`** (`panels.md` §6.12; items PSTORM1 /
    /// PSTORM2): level > 0 → the lamp 1, registered for global message 3, the stamp = now;
    /// else 0xD, the stamp 0, unregistered. The lamp's state is entered off
    /// `portal_storm_level` on the notice key (`indicators_inputs_for`).
    pub fn portal_storm_update(&mut self, level: f32) {
        self.portal_storm_level = level;
        let registered = self.ui_is_registered(ClientListener::PortalStormIndicator);
        if level > 0.0 {
            if !registered {
                self.ui_register(ClientListener::PortalStormIndicator);
            }
            self.portal_storm_warning_time = Some(self.now());
        } else {
            self.portal_storm_warning_time = None;
            if registered {
                self.ui_unregister(ClientListener::PortalStormIndicator);
            }
        }
    }

    /// **The indicator's `ListenToGlobalMessage(3)`** (`panels.md` §6.12, A·R466; item
    /// PSTORM2): once `cur_time − stamp ≥ 120.0` s, `Update(0.0)` — the lamp to 0xD and the
    /// listener unregistered — as if a 0.0 level had arrived (the notice key moves).
    pub fn portal_storm_lapse(&mut self) {
        let Some(stamp) = self.portal_storm_warning_time else {
            return;
        };
        if self.now() - stamp >= PORTAL_STORM_WARNING_LASTS {
            self.portal_storm_update(0.0);
            self.ui_events += 1;
            self.log("portal storm: 120 s since the last warning — the lamp ghosts");
        }
    }

    /// §6.16 `RecvNotice_VitaeChanged` / `PlayerDescReceived` (on the notice key, item FT4):
    /// a vitae LOWER than the remembered value while the window is hidden pops it open
    /// (never auto-closed). A login blob the watch has not seen is `PlayerDescReceived`
    /// first, which remembers its vitae — so a login pops nothing; "then remember the value
    /// and `Update`" (item DD1 stage 2) — on a real change only.
    fn vitae_on_notice(&mut self) {
        if self.session.player_description().is_none() {
            return;
        }
        let hidden = !self.panel_shown(panels::vitae::PANEL_ID);
        let before = self.vitae_watch;
        if self.vitae_watch.frame(
            self.session.player_descriptions_received(),
            self.session.enchantments(),
            hidden,
        ) {
            self.ui.set_panel_visible(panels::vitae::PANEL_ID, true);
            self.log("== vitae lost: the Vitae window opens (§6.16)");
            self.after_ui_change();
        }
        if self.vitae_watch != before {
            self.vitae_update();
        }
    }

    /// `gmRadarUI::UseTime` (§6.9.9's paint clock; item FT4: the radar's message-3 call,
    /// registered while shown): the compass, the readout, the radar's mark — at most once per
    /// 0.025 s. When it marked, the paint runs `DrawObjects` (item RD2): every entry of the
    /// EVENT-kept list placed from its body's live `m_position` against the player's own, and
    /// the hover latch + tooltip written from that paint's blips. Between marks the radar is
    /// not repainted and both hold the last paint's answer. The mark rebuilds the RADAR's
    /// owner span alone at the next `DrawDirtyRegions`, nothing else.
    pub fn radar_tick(&mut self) {
        let selected_id = self.selected.as_ref().map(|(g, _)| *g);
        if self.radar_use_time() {
            // Item EXT33: a host that draws its own radar suppresses `DrawObjects` whole: no
            // blip, so nothing to pick or name under the cursor.
            let blips = if self.host_radar_suppressed {
                Vec::new()
            } else {
                self.radar_draw_objects(selected_id)
            };
            self.update_radar_under_mouse(&blips);
            self.radar_blips = blips;
        }
    }

    /// **Item UP1 — the item cells on their notices** (`ui/widgets.md` §4.2.1), item FT4: the
    /// notice is a COUNTER the writers bump (`item_notice`, the inventory's events, a show, a
    /// shape change) — no fingerprint is hashed per frame. The whole cell pass — the lists'
    /// paper sizes, the bindings' caches, the writer, the two code-set captions — runs on a
    /// frame whose notice moved.
    fn item_cells_on_notice(&mut self) {
        // THE selection (`panels.md` §6.18): the toolbar names it, and every
        // cell showing it wears the §4.2 selection frame.
        let selected_id = self.selected.as_ref().map(|(g, _)| *g);
        let notice_key = (
            self.item_events,
            self.ui.gameplay.visibility_rev,
            self.ui.gameplay.structure_rev,
            self.item_notice_rev,
        );
        if self.item_cells_key == Some(notice_key) {
            return;
        }
        self.item_cells_key = Some(notice_key);
        self.item_lists_publish_sizes();
        let default_props = ac_object::PropertyStore::default();
        let props = self.session.player_properties().unwrap_or(&default_props);
        // **Item UP1 — the item cells on their notices** (`ui/widgets.md` §4.2.1): every
        // `UIItem_Update` caller (`ItemList_AddItem`, `AddSpellShortcut`,
        // `ItemAttributesChanged`, the vendor's `UpdateQuantityOverlay`) runs inside a message
        // handler, an engine notice or an input handler (§4.2.1 (a), (b), (f)); nothing
        // periodic reaches it (the 1 s heartbeat runs the cooldown pie only, which this
        // client does not draw). So the whole cell pass — the bindings' caches, the
        // writer, the two code-set captions — runs on a frame whose notice source moved.
        // Item DV1: the cells are marked by the inventory's own events (`panels.md` §6.26 —
        // an item move / create / delete, `UpdateEmptySlots`; an `ItemAttributesChanged`
        // raiser — [`App::item_events`]), by the client-side writers the fingerprint folds
        // (the selection, the drag-accept hover, the trade / sell marks …), by a show (the
        // visibility revision) and by a tree shape change — never by a mouse move or an
        // unrelated inbound message.
        // [DERIVED — retail re-runs only the NAMED cells' `UIItem_Update`; this re-derives
        // every SHOWN cell on such a frame and writes the changed ones (items UP1, DV1). A
        // hidden list is written at its show, before its first draw, so every drawn cell is
        // what retail's would show.]
        {
            // Object caches for the inventory + toolbar bindings: the M6 model
            // keeps neither display names NOR icons, so the object directory does.
            // Item ObjectId → icon DID (0x06…) resolves through the same
            // texture-decode path every slot already calls.
            let names: HashMap<u32, String> = self
                .session
                .objects()
                .map(|o| (o.gid.0, o.name.text().to_string()))
                .collect();
            // `IconData::RenderIcons` per object (`widgets.md` §4.2): the icon
            // DID to draw + its composite layers (the ITEM_TYPE underlay from the
            // UIIconBackgrounds map, the wire's custom under/overlay); THE
            // player's own object draws the UIASSET backpack picture as a
            // container, never its wire figurine.
            let rendered = self.rendered_icons();
            let names_fn = |id: u32| names.get(&id).cloned();
            let icons_fn = |id: u32| rendered.get(&id).map(|r| r.0);
            // `panels.md` §6.7.4 item 4: a cell whose object's `tradeState` is set wears the mark.
            let trade_map = self.trade_state.clone();
            let pending_of = |list: u32| self.list_pending_cell(list);
            let trade_marked = move |id: u32| trade_map.get(&id).is_some_and(|&v| v != 0);
            // `widgets.md` §4.2.1 (d) (item LK1; FT1 per CELL): each cell's pie bucket as its
            // heartbeat left it.
            let cooldown_map = self.cooldown_buckets.clone();
            let cooldown_of =
                move |el: u32, slot: usize| cooldown_map.get(&(el, slot)).map_or(0, |(_, b)| *b);
            // `panels.md` §6.6.6 item 5 (item VW2): the Selling basket's `sellState` marks.
            let sell_map = self.vendor.sell_state.clone();
            let sell_marked = move |id: u32| sell_map.get(&id).is_some_and(|&v| v != 0);
            let layers_fn = |id: u32| rendered.get(&id).map(|r| r.1).unwrap_or_default();
            // The M9 PlayerModule's shortcut list: item → hotbar slot index, for
            // the `m_elem_Icon_ShortcutNum` badge on every cell showing it.
            let shortcuts: HashMap<u32, u32> = self
                .session
                .player_description()
                .map(|d| {
                    d.module
                        .shortcuts
                        .iter()
                        .filter(|s| s.index >= 0)
                        .map(|s| (s.object, s.index as u32))
                        .collect()
                })
                .unwrap_or_default();
            let shortcut_of = |id: u32| shortcuts.get(&id).copied();
            // `panels.md` §6.22.6.1: the ghosted digit flag, kept per object (item CM2).
            let ghosted_fn = |id: u32| self.ghosted_shortcuts.contains(&id);

            let int_prop = |id: u32| props.ints.get(&id).copied().unwrap_or(0);
            let enc = int_prop(PROPERTY_INT_ENCUMBRANCE);
            // `CACQualities::InqLoad` (`world/inventory.md` §3.13): capacity =
            // enchanted Strength × (150 + 30·min(augs, 5)) — never on the wire.
            let strength = bind::enchanted_attribute(
                self.session.sheet().attribute(1).unwrap_or(0),
                self.session.enchantments(),
                1,
            );
            let capacity = bind::encumbrance_capacity(strength, int_prop(PROPERTY_INT_CARRY_AUGS));

            // --- the router: one source per wired panel, id-fanned ---
            // §4.13's two maps again, re-borrowed here so the spellbook panel's
            // borrow starts after this compose's tree edits.
            let sb_fn = |row: u32| self.ui.spell_backgrounds.get(&row).copied();
            let so_fn = |row: u32| self.ui.spell_overlays.get(&row).copied();
            // The item binders answer the cell writer, not the walk (item DD1 stage 3).
            let mut sources: Vec<Box<dyn ac_ui::binding::Bindings>> =
                vec![Box::new(bind::InventoryBindings {
                    state: bind::InventoryState {
                        model: self.session.inventory(),
                        encumbrance: enc,
                        capacity,
                        names: &names_fn,
                        icons: &icons_fn,
                        layers: &layers_fn,
                        shortcut_of: &shortcut_of,
                        shortcut_ghosted: &ghosted_fn,
                        selected: selected_id,
                        trade_marked: &trade_marked,
                        cooldown_of: &cooldown_of,
                        sell_marked: &sell_marked,
                        open_container: self.open_container,
                        displayed: self.display_inventory,
                        ground: self.ground.window,
                        ground_grid: self.ground.grid,
                        pending: &pending_of,
                        drag_over: self.drag_hover,
                    },
                })];
            // The content-region panels: all bound always (the draw walk only
            // reaches a panel's ids when the docked region shows it, §5.2), so
            // opening a view is pure visibility — the bindings never change.
            sources.push(Box::new(bind::SpellbookPanelBindings {
                rows: &self.spellbook_list,
                table: &self.spell_table,
                // `panels.md` §6.4.1 (item SP1): the HIGHLIGHT, which a rebuild forgets;
                // `spellbook_selected` is `m_selectedSpellID`, which it keeps.
                selected: self.spellbook_highlight,
                maps: bind::SpellIconMaps {
                    backgrounds: &sb_fn,
                    overlays: &so_fn,
                },
            }));
            // The spell bar (`panels.md` §6.4.2, item SB1): the OPEN bank's row — only the open
            // page draws, so the eight `0x100000B6` instances never compete for one binding.
            {
                let bank = self.spellbar_open_bank();
                let rows = self.spellbar_bank(bank);
                let pad = self
                    .spellbar_open_list()
                    .map_or(rows.len(), |l| self.spellbar_cell_count(l, rows.len()));
                let me = self.session.player_id().map(|i| i.0);
                let endowment = self.spellbar_endowment().and_then(|(item, spell)| {
                    let o = self.session.objects().find(|o| o.gid.0 == item)?;
                    let (icon, layers) = self.ui.render_icon(o, Some(item) == me)?;
                    Some((icon, layers, spell))
                });
                sources.push(Box::new(crate::play::spellbar::SpellBarBindings {
                    rows,
                    pad,
                    selected: self.spellbar.selected[bank],
                    table: &self.spell_table,
                    maps: bind::SpellIconMaps {
                        backgrounds: &sb_fn,
                        overlays: &so_fn,
                    },
                    name_line: self.spellbar_name_line.clone(),
                    endowment,
                    drag_over: self.drag_hover,
                }));
            }
            // The floaty examination window (`types/appraisal.md` §3.11): read-through
            // over the profile the server last sent, and nothing at all before one has.
            // `panels.md` §6.7 (item TR1): the trade panel over the M11 window.
            if let Some(window) = self.session.trade_window() {
                sources.push(Box::new(bind::TradePanelBindings {
                    window,
                    icons: &icons_fn,
                    layers: &layers_fn,
                    selected: self.selected.as_ref().map(|(g, _)| *g),
                    trade_marked: &trade_marked,
                    cooldown_of: &cooldown_of,
                }));
            }
            // `panels.md` §6.6 (item VW1): the vendor window's stock cells and texts.
            sources.push(Box::new(bind::VendorPanelBindings {
                stock: &self.vendor.listed,
                buy_cells: &self.vendor.buy_cells,
                sell_cells: &self.vendor.sell_cells,
                sell_state: &self.vendor.sell_state,
                badges: &self.vendor.badges,
                selected: self.selected.as_ref().map(|(g, _)| *g),
                icons: &icons_fn,
                layers: &layers_fn,
            }));
            // `panels.md` §6.34 (item SV1): the salvage list's rows, each wearing its object's
            // trade mark (§6.34.3 item 6 → §6.7.4).
            sources.push(Box::new(bind::SalvagePanelBindings {
                rows: &self.salvage.rows,
                selected: self.selected.as_ref().map(|(g, _)| *g),
                icons: &icons_fn,
                layers: &layers_fn,
                trade_marked: &trade_marked,
                cooldown_of: &cooldown_of,
            }));
            // `ui/slumlord.md` §2 / §5 (item HP1): the slumlord panel's two lists, each row
            // wearing its object's trade mark.
            sources.push(Box::new(bind::SlumlordPanelBindings {
                buy_rows: &self.slumlord.buy_rows,
                rent_rows: &self.slumlord.rent_rows,
                selected: self.selected.as_ref().map(|(g, _)| *g),
                icons: &icons_fn,
                layers: &layers_fn,
                trade_marked: &trade_marked,
                cooldown_of: &cooldown_of,
            }));
            // The toolbar's shortcut mirror needs the PlayerModule; add it only
            // once the description has arrived.
            if let Some(desc) = self.session.player_description() {
                sources.push(Box::new(bind::ToolbarBindings {
                    state: bind::ToolbarState {
                        selected: selected_id,
                        selected_name: self.selected.as_ref().map(|(_, n)| n.as_str()),
                        split_text: self.split.shown.then(|| self.split_draft()),
                        module: &desc.module,
                        icons: &icons_fn,
                        layers: &layers_fn,
                        shortcut_ghosted: &ghosted_fn,
                    },
                }));
            }
            // `widgets.md` §4.2.1: every item list's cells written by their `UIItem`s' writers,
            // and the inventory panel's two captions (code-set, §6.3).
            let item_router = bind::HudBindings::new(sources);
            let desired = self.item_cells_desired(&item_router);
            let captions: Vec<(u32, Option<String>)> =
                [panels::inventory::TITLE, panels::inventory::CONTENTS_TITLE]
                    .into_iter()
                    .map(|id| (id, ac_ui::binding::Bindings::text(&item_router, id)))
                    .collect();
            drop(item_router);
            self.item_cells_write(desired);
            for (id, t) in captions {
                let changed = self.ui.gameplay.find_all(id).into_iter().any(|e| {
                    self.ui
                        .text_props()
                        .map(|tp| tp.entry)
                        .is_some_and(|entry| {
                            ac_ui::draw::string_info_text_with(
                                match self.ui.gameplay.elements[e].inq_property(entry) {
                                    Some(PropValue::StringInfo(si)) => si,
                                    _ => return t.is_some(),
                                },
                                None,
                            ) != t
                        })
                });
                // [DERIVED — §6.3: the panel title and the contents caption are code-set (their
                // writers — the panel's build, `OpenContainer` — are not named); written on a change]
                if changed {
                    self.write_text_by_id(id, t);
                }
            }
            // The icons the cells were written with, kept for the drag ghost (item UP1).
            self.item_icons = rendered;
        }
    }

    /// The item lists' paper sizes (`widgets.md` §4.8 / §4.3.1 item 7; `panels.md` §6.26.2):
    /// the two inventory grids' padded cell counts, then every item strip's bound count — the
    /// inventory, ground, trade, vendor and salvage lists, the spell bar's eight banks and the
    /// spellbook. Item FT4: on the item notice, with the cell pass — not per frame.
    fn item_lists_publish_sizes(&mut self) {
        // The size each bound list is padded to: the wide grid takes the OPEN container's
        // `_itemsCapacity`, the column the player's own `_containersCapacity`. The paper size
        // is computed from the cell count, so the size has to be published first.
        for id in [
            panels::inventory::CONTENTS_LIST,
            panels::backpack::CONTAINER_LIST,
            panels::external::CONTAINER_LIST,
            panels::external::ITEM_LIST,
        ] {
            let cells = self.item_list_cells(id);
            if let Some(l) = self.ui.gameplay.get_element(id) {
                self.ui.gameplay.set_list_size(l, cells);
            }
        }
        // The trade and vendor strips too (item UI1): a full strip keeps one trailing empty
        // past its width (`widgets.md` §4.2), and that overflow is what their bars scroll.
        for id in [
            panels::inventory::CONTENTS_LIST,
            panels::backpack::CONTAINER_LIST,
            panels::external::CONTAINER_LIST,
            panels::external::ITEM_LIST,
            panels::securetrade::SELF_ITEMS_LIST,
            panels::securetrade::OTHER_ITEMS_LIST,
            panels::vendor::SHOP_LIST,
            panels::vendor::BUY_LIST,
            panels::vendor::SELL_LIST,
            // `panels.md` §6.34.2: the salvage strip's bar `0x10000075` (item SV1).
            panels::salvage::LIST,
        ] {
            let bound = self.cell_objects(id).len();
            self.ui.sync_item_scrollable(id, bound);
        }
        // The spell bar's eight bank lists (`panels.md` §6.4.2, `widgets.md` §4.8, item SB2):
        // each list `0x100000B6` binds its page's arrow bar `0x100000B5` by property 0x71,
        // and its paper is ITS bank's spells — per element, the eight share one id.
        for bank in 0..crate::play::spellbar::PAGES.len() {
            let list = self
                .ui
                .index_of(crate::play::spellbar::PAGES[bank])
                .and_then(|p| {
                    self.ui
                        .gameplay
                        .find_in_subtree(p, crate::play::spellbar::BANK_LIST)
                });
            if let Some(li) = list {
                let n = self.spellbar_bank(bank).len();
                self.ui
                    .sync_item_scrollable_at(li, crate::play::spellbar::BANK_LIST, n);
            }
        }
        // …and the spellbook's list (`widgets.md` §4.3.1 item 7, item SP2).
        let spells = self.spellbook_list.len();
        self.ui
            .sync_item_scrollable(panels::spellbook::SPELL_LIST, spells);
    }

    /// **Item FT4 — the gameplay draw list, patched per marked owner** (`widgets.md` §3.1.5:
    /// `DrawHere` runs only for a non-empty list; the walk re-links every owner but paints only
    /// the marked). The list is re-derived whole only when the tree's shape or visibility
    /// changed or the chat windows' opacities moved (`alpha_of`, §3.1.1 — a quad input with no
    /// mark); otherwise each owner holding a mark has ITS span rebuilt
    /// ([`ac_ui::draw::owner_items`]) and spliced over the old one — a marked radar rebuilds
    /// the radar window's span, nothing else. Then the dialogs (each on its own tree's marks),
    /// the talk-focus popup, the tooltip and the two drag ghosts.
    fn hud_list_build(&mut self) -> Result<HudDrawList, String> {
        let radar = bind::RadarPanelBindings {
            // `DrawBlip`'s `m_bRadarBlank` early-out: no blip draws; the pick above
            // already latched (item SN4). [DERIVED — declared, RD2 4] another mark over the
            // radar box repaints the last paint's blips; retail re-runs `DrawObjects` in it.
            blips: if self.radar_blank || self.host_radar_suppressed {
                Vec::new()
            } else {
                self.radar_blips.clone()
            },
            element: RADAR_ELEMENT,
        };
        let sources: Vec<Box<dyn ac_ui::binding::Bindings>> = vec![Box::new(radar)];
        let alphas = self.chat_window_alphas();
        let router = bind::HudBindings::new(sources);

        // --- the classic_gameplay tree off its real positions ---
        let rev = (
            self.ui.gameplay.structure_rev,
            self.ui.gameplay.visibility_rev,
        );
        let whole = !self
            .hud_list_cache
            .as_ref()
            .is_some_and(|c| c.rev == rev && c.alphas == alphas);
        // Items FX15, FX20 — the moved elements with an owner under them (`widgets.md` §3.1.4,
        // `UpdateForScreenPositionChange`), each mapped to the nearest owner at or above it whose
        // walk inputs are cached — its inputs did not move: drained every frame, a whole build
        // included, through the one body every tree drains with.
        let replaced = match self.hud_list_cache.as_ref() {
            Some(c) if !whole => self
                .ui
                .gameplay
                .take_replaced_owners(|_, i| c.owner_ctx.contains_key(&i)),
            _ => self.ui.gameplay.take_replaced_owners(|_, _| false),
        };
        let mut gameplay_fresh = whole;
        let mut gameplay_marked = whole;
        let mut gameplay_splices: Vec<crate::play::uiframe::Splice> = Vec::new();
        let gameplay = if whole {
            let _ = ac_ui::draw::take_owner_ctx();
            let items = self.ui.gameplay_items(&router, &alphas);
            let owner_ctx: HashMap<usize, ac_ui::draw::OwnerCtx> =
                ac_ui::draw::take_owner_ctx().into_iter().collect();
            let items = std::sync::Arc::new(items);
            let generation = self.next_list_gen();
            self.hud_list_cache = Some(HudListCache {
                rev,
                alphas: alphas.clone(),
                items: items.clone(),
                owner_ctx,
                generation,
            });
            items
        } else {
            let mut dirty = self.ui.gameplay.dirty_owners();
            if !dirty.is_empty() || !replaced.is_empty() {
                gameplay_marked = true;
                let mut cache = self.hud_list_cache.take().expect("checked above");
                // Item FX15 — a moved element's descendant owners are re-placed (§3.1.4): each
                // one's recorded walk inputs (its parent's screen origin, its ancestors' clip)
                // went stale with the move, so the span re-derived is that of the NEAREST owner
                // at or above the moved element — its inputs did not move — and the walk lays
                // every owner under it off the new boxes. After the marked owners, so it wins.
                for i in replaced {
                    if !dirty.contains(&i) {
                        dirty.push(i);
                    }
                }
                let _ = ac_ui::draw::take_owner_ctx();
                for idx in dirty {
                    let Some(ctx) = cache.owner_ctx.get(&idx).copied() else {
                        // An owner the whole walk did not open (its object was made at a
                        // later sync): nothing of its span is in the list.
                        continue;
                    };
                    let fresh = self.ui.gameplay_owner_items(idx, &ctx, &router, &alphas);
                    // Item INVUI1: the last frame's draw has dropped its share, so this is the
                    // one holder of the list — patched in place, not copied.
                    let items = std::sync::Arc::make_mut(&mut cache.items);
                    // Item UIFRAME1: the splice is recorded, so the owner walk re-lays that
                    // owner's rows alone.
                    if let Some((a, b)) = ac_ui::draw::owner_span_range(items, idx) {
                        let new_len = fresh.len();
                        items.splice(a..b, fresh);
                        gameplay_fresh = true;
                        let before = cache.generation;
                        self.ui_list_gen += 1;
                        cache.generation = self.ui_list_gen;
                        gameplay_splices.push(crate::play::uiframe::Splice {
                            before,
                            after: cache.generation,
                            start: a,
                            old_end: b,
                            new_len,
                        });
                    }
                    // The walk's inputs at every owner it opened, kept before the next owner
                    // reads them (a re-placed owner's span may hold a marked one's).
                    for (i, ctx) in ac_ui::draw::take_owner_ctx() {
                        cache.owner_ctx.insert(i, ctx);
                    }
                }
                self.hud_list_cache = Some(cache);
            }
            self.hud_list_cache
                .as_ref()
                .map(|c| c.items.clone())
                .unwrap_or_default()
        };
        drop(router);
        use crate::play::uiquads::{
            TREE_DIALOG, TREE_DRAG_GHOST, TREE_GAMEPLAY, TREE_TALK_FOCUS, TREE_TOOLTIP,
        };
        // §6.9.4's `VividTargetIndicator` lives INSIDE classic_smartbox — the
        // 3D window, §5.3.1 window 16 — the lowest window in the tree, so its
        // elements draw over the world and under every HUD panel. It is NOT
        // composed here (item SI1): §6.9.6 makes its rectangle a product of
        // each rendered frame's world pass, so `App::draw_ui_frame` puts it in
        // per frame, at that same depth.
        // `framework.md` §3.19.9: every Text authoring `0xD0` carries its own
        // full string as a runtime tooltip exactly while that string does not
        // fit its box. It is driven off the draw list because that is where
        // the drawn string and its resolved §4.5 style meet — the same two
        // inputs `RecalculateTruncation` reads — and it takes effect on the
        // next frame's hit test, which the 0.25 s hover delay hides.
        // Item PF2: a reused list is the same list — its tooltips are already synced.
        if gameplay_fresh {
            self.sync_truncation_tooltips(&gameplay);
        }
        let mut chunks: Vec<(u32, crate::play::uiframe::SharedList)> =
            vec![(TREE_GAMEPLAY, gameplay)];
        let mut generations: Vec<Option<u64>> =
            vec![self.hud_list_cache.as_ref().map(|c| c.generation)];
        // §4.2: every open dialog draws AFTER the HUD, in queue order — a
        // dialog root is brought to front over the whole screen. Item FT4: a dialog's list is
        // re-derived only when its own tree marked or changed shape. Item FX20 — or when its tree
        // moved an element with an owner under it (§3.1.4): drained here with the gameplay
        // tree's body; a dialog's list is cached whole, so the one span that holds every moved
        // element is its root's, and the re-derive is the whole list.
        let open: Vec<(u32, u64, u64, bool)> = self
            .dialogs
            .open_mut()
            .map(|d| {
                let root = d.root;
                let moved = !d.mgr.take_replaced_owners(|_, i| i == root).is_empty();
                (
                    d.context,
                    d.mgr.structure_rev,
                    d.mgr.mark_rev,
                    d.mgr.has_dirty() || moved,
                )
            })
            .collect();
        let cached_before = self.dialog_list_cache.len();
        self.dialog_list_cache
            .retain(|ctx, _| open.iter().any(|(c, ..)| c == ctx));
        // Item INVUI1: a dialog closed since the last frame is a change of the open set.
        let mut dialogs_reused = self.dialog_list_cache.len() == cached_before;
        for (i, (ctx, srev, mrev, dirty)) in open.into_iter().enumerate() {
            let key = (srev, mrev);
            let cached = self
                .dialog_list_cache
                .get(&ctx)
                .filter(|(k, ..)| *k == key && !dirty)
                .map(|(_, items, g)| (items.clone(), *g));
            let (items, generation) = match cached {
                Some(kept) => kept,
                None => {
                    dialogs_reused = false;
                    let d = self
                        .dialogs
                        .open()
                        .find(|d| d.context == ctx)
                        .expect("listed above");
                    let items = std::sync::Arc::new(self.ui.dialog_items(d));
                    let generation = self.next_list_gen();
                    self.dialog_list_cache
                        .insert(ctx, (key, items.clone(), generation));
                    (items, generation)
                }
            };
            chunks.push((TREE_DIALOG + i as u32, items));
            generations.push(Some(generation));
        }
        // Item FX20 — the two trees whose lists are re-derived whole every frame (the
        // talk-focus popup, the showing tooltip) drain the same record with the same body; every
        // owner of theirs is laid off the current boxes, so the answer is unused.
        if let Some(t) = self.talk_focus.tree.as_mut() {
            let _ = t.take_replaced_owners(|_, _| false);
        }
        if let Some(t) = self.tooltips.showing_mut() {
            let _ = t.mgr.take_replaced_owners(|_, _| false);
        }
        // `widgets.md` §4.9 (item CT2): the talk-focus popup is a ROOT of its own, and
        // showing it activates it and brings it to the front — over every panel and every
        // dialog open before it (a later activation closes it).
        // Item UIFRAME1: kept like a dialog's list — rebuilt only when its tree marked or changed
        // shape, never per walk.
        let mut per_frame_lists = false;
        let mut popups_reused = true;
        let mut talk_focus_kept = None;
        if self.talk_focus.open {
            if let (Some(t), Some(p)) = (self.talk_focus.tree.as_ref(), self.talk_focus.popup) {
                let key = (t.tree_id, p, t.structure_rev, t.mark_rev);
                let kept = self
                    .talk_focus_list_cache
                    .take()
                    .filter(|(k, ..)| *k == key && !t.has_dirty());
                let entry = match kept {
                    Some(e) => e,
                    None => {
                        popups_reused = false;
                        let items = std::sync::Arc::new(self.ui.root_items(t, p));
                        self.ui_list_gen += 1;
                        (key, items, self.ui_list_gen)
                    }
                };
                chunks.push((TREE_TALK_FOCUS, entry.1.clone()));
                generations.push(Some(entry.2));
                talk_focus_kept = Some(entry);
            }
        }
        if talk_focus_kept.is_none() && self.talk_focus_list_cache.is_some() {
            popups_reused = false;
        }
        self.talk_focus_list_cache = talk_focus_kept;
        // `framework.md` §3.19.6: a tooltip is a widget in the tree and a
        // SIBLING of classic_gameplay — one level above every HUD window —
        // and it draws on top because all four roots author the DAT's only
        // negative `z` (−1), which by `widgets.md` §3.3's depth law draws
        // last. It is a separate root with a one-showing lifetime, so it is
        // composed here the same way a dialog is.
        let tt_start: usize = chunks.iter().map(|(_, v)| v.len()).sum();
        // **Item UIFRAME1** — `framework.md` §3.19.6.1: the box is built when it is made (or
        // re-marked by `ResetTooltip`), then composited as it stands — its list is kept like a
        // dialog's, never rebuilt per walk.
        let mut tooltip_kept = None;
        if let Some(t) = self.tooltips.showing() {
            let key = (t.mgr.tree_id, t.root, t.mgr.structure_rev, t.mgr.mark_rev);
            let kept = self
                .tooltip_list_cache
                .take()
                .filter(|(k, ..)| *k == key && !t.mgr.has_dirty());
            tooltip_kept = Some(match kept {
                Some(e) => e,
                None => {
                    popups_reused = false;
                    let ctx = DrawCtx {
                        origin: (0, 0),
                        text_props: TextProps::from_master(&self.ui.mp),
                        strings: Some(&self.ui.strings),
                        cell_chrome: None,
                        scopes: &[],
                        alpha_of: None,
                    };
                    // The text is written into the tooltip's tree (item DD1).
                    let items = std::sync::Arc::new(build_draw_list(
                        &t.mgr,
                        t.root,
                        &ac_ui::binding::NoBindings,
                        &ctx,
                    ));
                    self.ui_list_gen += 1;
                    (key, items, self.ui_list_gen)
                }
            });
        }
        if tooltip_kept.is_none() && self.tooltip_list_cache.is_some() {
            popups_reused = false;
        }
        let (tooltip, tooltip_gen) = match &tooltip_kept {
            Some((_, items, g)) => (items.clone(), Some(*g)),
            None => (std::sync::Arc::new(Vec::new()), None),
        };
        self.tooltip_list_cache = tooltip_kept;
        // Defect 47's own span: which draw-list entries are the TOOLTIP's, so
        // `--probe-ui` can assert that nothing paints over them.
        let tt_end = tt_start + tooltip.len();
        self.last_tooltip_span = (tt_end > tt_start).then_some((tt_start, tt_end));
        chunks.push((TREE_TOOLTIP, tooltip));
        generations.push(tooltip_gen);
        // The drag ghost (`widgets.md` §4.2's `m_pDragIcon`, framework §3.12.8 /
        // §3.12.8.1): its own root object, drawn LAST so its quad lands over the
        // whole HUD and the 3-D view alike, at the GRAB OFFSET — the point inside
        // the cell the item was picked up by, not centred on the cursor tip.
        let ghost = self.drag_ghost_items(&self.item_icons);
        let spell_ghost = self.spell_drag_ghost_items();
        per_frame_lists |= !ghost.is_empty() || !spell_ghost.is_empty();
        chunks.push((TREE_DRAG_GHOST, std::sync::Arc::new(ghost)));
        chunks.push((
            crate::play::uiquads::TREE_SPELL_GHOST,
            std::sync::Arc::new(spell_ghost),
        ));
        generations.extend([None, None]);
        if self.args.probe_ui_running() {
            self.last_draw = chunks.iter().flat_map(|(_, v)| v.iter().cloned()).collect();
        }
        Ok(HudDrawList {
            chunks,
            generations,
            gameplay_splices,
            gameplay_fresh,
            unmarked: !gameplay_marked && dialogs_reused && popups_reused && !per_frame_lists,
        })
    }

    /// **Item UIFRAME1** — a new list generation (`uiframe::Chunk::generation`).
    fn next_list_gen(&mut self) -> u64 {
        self.ui_list_gen += 1;
        self.ui_list_gen
    }

    /// **`UIElementManager::DrawDirtyRegions`, once per rendered frame** (`widgets.md`
    /// §3.1.5, item DD1 / ADR 0013 C1). Every surface owner the frame's walk finds — the
    /// roots and the `0xCD` elements, per tree — keeps a retained surface
    /// ([`crate::play::uiquads::UiQuads`]); a new or resized one is drawn whole (§3.1.4); a
    /// hidden one is released (§3.1.5). Each owner's dirty rects are redrawn by §3.2's
    /// per-rect law ([`ac_ui::draw::raster_owner_rect`]) and landed in its surface, and
    /// every owner's quad is composited, in walk order, at its §3.1.1 opacity.
    ///
    /// The body is [`crate::play::uiframe::draw_owners`], over the gameplay tree, every open
    /// dialog, the tooltip and the two drag ghosts, each tree with its own objects and marks.
    /// Nothing reads through: every owner is redrawn only where a write marked it.
    /// **Item FT4 — the two calls.** At W8 (`plan` None: before the world tick, `physics/frame.md`
    /// §3.7 W8g / CLIENT 6) the walk paints every owner's marked rects. At the render step
    /// (`plan` Some) the selection indicator is placed off THIS frame's world pass (§6.9.6:
    /// *"handed to `OnDraw` per rendered frame, never composed on the UI tick"*) and the
    /// owners that placement marked — and any marked since W8 — are painted; the `--debug-line`
    /// instrument's quads go up with it. [DERIVED — retail's `OnDraw` draws the indicator
    /// straight into the device frame; ours rasters the owner that holds its five elements at
    /// the render step, the same frame, through the one dirty-rect body.]
    ///
    /// **Item INVUI1.** `drawn`: this walk's composite is the one the frame presents (the render
    /// step, a frame with no world) — only then are the Viewport scenes prepared and ticked
    /// (`widgets.md` §4.7.2: once per DRAWN frame); the W8 walk lays its owners out with the
    /// holes the last drawn frame prepared. A walk whose lists are all unmarked, with no mark
    /// pending, no extra rect and the last walk's holes, display and instrument quads, does no
    /// list work at all (§3.1.5) — the last composite is presented as it stands.
    pub fn draw_ui_frame(&mut self, plan: Option<&crate::worldframe::FramePlan>, drawn: bool) {
        use crate::play::uiquads::{OwnerKey, TREE_GAMEPLAY};
        // §6.9.4 / §5.3.11: the selection indicator's five elements, each its own surface,
        // written off this frame's world pass BEFORE the list is built (items PP2 / RC5).
        if let Some(plan) = plan {
            self.place_indicator(plan);
        }
        let list = match self.hud_draw_list(plan.is_none()) {
            Ok(l) => l,
            Err(e) => {
                println!("hud: {e}");
                return;
            }
        };
        // Item DL1 (FP1 (b)): `hud-compose` split — the draw list, the debug line, the
        // preloads, the owners' raster + upload.
        self.stages.mark("hud-list");
        // Item V: `--debug-line` — not retail, drawn as two top quads sized to their text
        // (item DL1: the figures large, the rows at the ordinary size), each re-rastered only
        // when its own text or place changed, and only its changed rows uploaded (item CA2).
        let mut debug_dirty = (Vec::new(), Vec::new());
        // Item FT4: the instrument is re-rastered on the render pass (it reads the plan); the
        // W8 pass carries its quads unchanged.
        // Item EXT1 seam 4: the host's rows ride the same overlay, with or without `--debug-line`.
        let host_rows = self.ext_status_lines();
        if self.args.debug_line && plan.is_none() {
        } else if self.args.debug_line_minimal {
            // Item DL1 (2026-10-05): `--debug-line=minimal` — the figures row alone: no
            // `/loc`, no camera/plan row, no motion or selection segment is built.
            if let Some(atlas) = self.ui.font(crate::debugline::FONT) {
                let origin = self.debug_line_origin();
                let overlay = crate::debugline::Overlay::figures_only(&self.debug_figures());
                let width = self.ui.display.0;
                debug_dirty = self.debug_quads.update(&atlas, &overlay, origin, width);
            }
        } else if self.args.debug_line {
            // Item LO1: a tunnel frame has no plan (the world is hidden) and plans none for
            // the instrument either — the camera row stays as the last drawn frame left it.
            let mut lines = match plan {
                Some(p) => {
                    let lines = self.debug_lines_for(p);
                    self.debug_camera_row = lines[1].clone();
                    lines
                }
                None if self.portal.state().shows_tunnel() => self.debug_lines_hidden(),
                None => self.debug_lines(),
            };
            lines.extend(host_rows.iter().cloned());
            if let Some(atlas) = self.ui.font(crate::debugline::FONT) {
                let origin = self.debug_line_origin();
                let overlay = crate::debugline::Overlay::of(&lines);
                let width = self.ui.display.0;
                debug_dirty = self.debug_quads.update(&atlas, &overlay, origin, width);
            }
        } else if !host_rows.is_empty() {
            if let Some(atlas) = self.ui.font(crate::debugline::FONT) {
                let origin = self.debug_line_origin();
                let overlay = crate::debugline::Overlay::of(&host_rows);
                let width = self.ui.display.0;
                debug_dirty = self.debug_quads.update(&atlas, &overlay, origin, width);
            }
        } else {
            self.debug_quads = DebugQuads::default();
        }
        self.stages.mark("hud-debug");
        // Fonts and surfaces, one `&mut self` at a time (as `compose_canvas` does). Item
        // INVUI1: an unmarked frame's lists are all the last frame's — loaded already.
        if !list.unmarked {
            self.ui.preload_lists(&list);
        }
        // Item UM4: the links the UI's image writes posted, and the RENDERSURFACE FIFO tick.
        let now = self.now();
        self.ui.apply_media_links(now);
        self.stages.mark("hud-preload");
        let display = self.ui.display;
        // **Item UIFRAME1 — §6.9.4's indicator marks through the tree alone** (`panels.md`
        // §6.9.4, A·R475): `place_indicator`'s `MoveTo` / `ResizeTo` / `SetImage` / `SetVisible`
        // on the five elements mark as §3.1.4 states — the plain container's box on every call,
        // routed to the SBOX's surface (and dropped where the SBOX has none, wider than 2048);
        // a pip or the pointer (an owner) only when its own position or colour changed, or at
        // its show. No rect is re-marked here.
        let extra: std::collections::HashMap<OwnerKey, Vec<Rect>> = Default::default();
        // §4.7: a Viewport's own object is the 3-D hole — its scene drawn into the frame at
        // its box, nothing rastered or uploaded for it (item DV1). Item INVUI1: made, ticked and
        // aimed on the DRAWN walk only (§4.7.2); the W8 walk keeps the last drawn frame's.
        let holes = if drawn {
            let holes = self.prepare_viewport_holes();
            self.viewport_holes.clone_from(&holes);
            holes
        } else {
            self.viewport_holes.clone()
        };
        let top = self.debug_quads.quads(&debug_dirty);
        let shape = crate::play::uiframe::FrameShape::of(&holes, display, &top);
        // Item INVUI1 — `widgets.md` §3.1.5: nothing marked, nothing moved, nothing new — the
        // walk does no list work, and every owner's surface, place and order stand.
        let unmarked = list.unmarked
            && extra.is_empty()
            && !self.ui.gameplay.has_dirty()
            && self.dialogs.open().all(|d| !d.mgr.has_dirty())
            && self.ui_frame_inputs.as_ref() == Some(&shape);
        if unmarked {
            let Some(g) = self.gfx.as_mut() else { return };
            let costs = crate::play::uiframe::draw_top_only(&mut g.ui, &g.queue, &top, display);
            self.ui_costs[1] = std::mem::replace(&mut self.ui_costs[0], costs);
            if self.frame_timing.is_some() && self.stages.is_on() {
                self.ui_cost_frames.push(self.ui_costs[0].clone());
            }
            self.stages.mark("hud-owners");
            return;
        }
        if list.unmarked {
            // A mark landed after the lists were taken (a media link): the walk runs, over
            // the lists as they are.
            self.ui.preload_lists(&list);
        }
        self.ui_frame_inputs = Some(shape);
        let Some(g) = self.gfx.as_mut() else { return };
        // Each tree with its own manager: the gameplay tree, every open dialog, the tooltip.
        let mut gameplay = Some(&mut self.ui.gameplay);
        let mut dialogs: Vec<Option<&mut ac_ui::tree::UiManager>> =
            self.dialogs.open_mut().map(|d| Some(&mut d.mgr)).collect();
        let mut tooltip = self.tooltips.showing_mut().map(|t| &mut t.mgr);
        let mut talk_focus = self.talk_focus.tree.as_mut();
        let mut gameplay_splices = Some(list.gameplay_splices);
        let chunks: Vec<crate::play::uiframe::Chunk<'_>> = list
            .chunks
            .into_iter()
            .zip(list.generations)
            .map(|((tag, items), generation)| {
                let splices = if tag == TREE_GAMEPLAY {
                    gameplay_splices.take().unwrap_or_default()
                } else {
                    Vec::new()
                };
                let mgr = if tag == TREE_GAMEPLAY {
                    gameplay.take()
                } else if tag == crate::play::uiquads::TREE_TOOLTIP {
                    tooltip.take()
                } else if tag == crate::play::uiquads::TREE_TALK_FOCUS {
                    talk_focus.take()
                } else if tag >= crate::play::uiquads::TREE_DIALOG {
                    dialogs
                        .get_mut((tag - crate::play::uiquads::TREE_DIALOG) as usize)
                        .and_then(Option::take)
                } else {
                    None
                };
                crate::play::uiframe::Chunk {
                    tag,
                    items,
                    mgr,
                    generation,
                    splices,
                }
            })
            .collect();
        let mut viewport = |_: u32, _: Rect| -> Option<Vec<u8>> { None };
        let costs = crate::play::uiframe::draw_owners(
            &mut g.ui,
            &g.device,
            &g.queue,
            chunks,
            crate::play::uiframe::FrameInputs {
                surfaces: &self.ui.surfaces,
                display,
                extra,
                top,
                holes: &holes,
            },
            &mut viewport,
        );
        // FP1 (b): this frame's per-owner work beside the frame before it, for the crossing
        // line and `--frame-timing`'s summary.
        self.ui_costs[1] = std::mem::replace(&mut self.ui_costs[0], costs);
        if self.frame_timing.is_some() && self.stages.is_on() {
            self.ui_cost_frames.push(self.ui_costs[0].clone());
        }
        self.stages.mark("hud-owners");
        self.stages.note_change();
    }

    /// Where `--debug-line`'s first line starts: under the status toolbar
    /// (`ui/panels.md` §6.12, window 12) when it is shown in the top half of
    /// the screen, else the top-left corner.
    pub fn debug_line_origin(&self) -> (i32, i32) {
        use crate::debugline::{MARGIN, STATUS_WINDOW};
        match self.ui.window(STATUS_WINDOW) {
            Some(i) if self.ui.gameplay.is_shown(i) => {
                let r = self.ui.gameplay.abs_rect(i);
                if r.y + r.h < self.ui.display.1 as i32 / 2 {
                    (MARGIN, r.y + r.h + MARGIN)
                } else {
                    (MARGIN, MARGIN)
                }
            }
            _ => (MARGIN, MARGIN),
        }
    }

    // ---- input actions --------------------------------------------------------------

    /// Everything a visibility change owes the app: an immediate recompose,
    /// the docked shell's placement (§5.3.3 — window 9's `SetVisible`
    /// persists), and the allegiance subscription edge
    /// (`messages-outbound.md` §3.14.5: `0x001F {1}` as the panel opens —
    /// the server answers `0x0020` and pushes every change after — `{0}` as
    /// it closes).
    pub fn after_ui_change(&mut self) {
        let shell = self.ui.docked.shell;
        self.record_placement(shell);
        let open = self.social_open();
        if open != self.social_subscribed {
            // `gmAllegianceUI::OnVisibilityChanged` (`ui/chat.md` §5.4.1): the show
            // branch sets `m_bAwaitingUpdate` and sends `0x001F {1}`; the hide branch
            // sends `0x001F {0}` and clears it.
            if open {
                self.allegiance_request_update();
            } else {
                self.subscribe_allegiance(false);
                self.allegiance_update_answered();
            }
            self.social_subscribed = open;
        }
    }

    pub fn social_open(&self) -> bool {
        self.ui.shown_tab_id() == Some(TAB_SOCIAL)
    }

    /// Drive the docked region to one view for the HUD shots: close whatever
    /// is open (through the gmPanelUI policy, restores included), then fire
    /// the DAT's own toggle for `target` — the same path a key takes.
    ///
    /// `target` is an element id, and it may be either a §5.2 tab or a
    /// nested Panel's PAGE: every one of the 33 content panels authors its
    /// own 0x57 row (§5.4.1), and a page's toggle reaches its host through
    /// `widgets.md` §4.4.1's parent role.
    pub fn show_view(&mut self, target: Option<u32>) {
        while let Some(pid) = self.ui.docked.shown() {
            self.ui.set_panel_visible(pid, false);
        }
        if let Some(target) = target {
            match self.ui.toggle_action_of(target) {
                Some(a) => self.toggle_action(a),
                None => println!("show_view: {target:#010X} registered no toggle"),
            }
        }
        self.after_ui_change();
    }

    /// `ClientUISystem::UpdateCursorState` @0x164630 (`panels.md` §6.23.2) — the first of
    /// the **two** event-driven cursor writers of `framework.md` §3.17.2a (§3.17.3's
    /// `CheckCursor`, the second, is [`App::check_cursor`]).
    ///
    /// Everything the ladder reads and nothing else: the busy counter, the
    /// target mode, the combat mode, whether the 3D pick found something under
    /// the pointer, and — while `USE_TARGET` is live — whether that something is
    /// a legal target, which retail re-evaluates on **every answer of the pick** so
    /// the cursor previews the answer the click will give.
    ///
    /// **A29 (A·R33) changed how the two are joined, not what either says.** They do
    /// not arbitrate: `CheckCursor` fires when the entered element changes, the ladder
    /// fires when its own DID changes, and the last one to fire wins. So a game-state
    /// change while the pointer is already sitting on a bar DOES replace the bar shape
    /// — and keeps it until the pointer leaves the bar and comes back. The old reading
    /// re-arbitrated after every ladder answer, which let the element cursor win
    /// unconditionally; that is the one case the two readings differ on.
    ///
    /// The inputs:
    ///
    /// - `m_cBusy` is [`crate::Session::use_busy`] — `IncrementBusyCount` /
    ///   `DecrementBusyCount`'s ONE counter (the use sends, `0x01C7`, examine, vendor) —
    ///   so the busy rows (`Wait`, `0xE + found`) show while a use is outstanding (item PICK2);
    /// - `found` is `SmartBox::get_found_object_id()` — the §3.9 pick's last answer
    ///   ([`App::pick_world_object`]), which `find_object` clears to 0 at every arm (§6.24.3,
    ///   item PICK2), so a ladder run between an arm and its answer reads 0, as retail's does.
    ///
    /// **Item PICK2 — this body is `UpdateCursorState` itself and runs whenever it is
    /// called.** Its callers are the events (`framework.md` §3.12.4.1 item 2): the pick
    /// handler's step 5 on a change of found id ([`App::world_tooltip_found`]), and
    /// [`App::cursor_events`] for the state changes this client detects by compare (the target
    /// and combat modes, the targeting object, the busy count, the tunnel). The
    /// device write sits behind the ladder's own `m_didCurrentCursor` latch
    /// (`cursor_mgr.update_cursor_state`), so an unchanged answer never reaches the manager.
    pub fn update_cursor_state(&mut self) {
        use ac_ui::cursor as cur;
        // `found` = `SmartBox::get_found_object_id()`, read live (`panels.md` §6.23.2.1, item
        // CURSOR1): it has no capture clause. The hover arm keeps running under a capture, so
        // during a bar drag across world objects an answer that changes the found id runs
        // this ladder and replaces the bar shape (§3.17.2a; `framework.md` §3.17.3 PRECISION:
        // §3.17.3's "the bar shape stays" is `CheckCursor`'s half only).
        let found =
            // Item LO1: a hidden world (the tunnel, `portalspace.md` §3.3 step 6) answers no
            // pick — §3.9.7's answer is read back only after a world draw.
            !self.portal.state().shows_tunnel() && self.pick_world_object().is_some();
        let compatible = self.target_mode == place::TargetMode::UseTarget
            && found
            && self.target_preview_is_compatible();
        let state = cur::GameCursorState {
            // `m_cBusy != 0` — the busy rung, tested first (§6.23.2 row 1; item PICK2).
            busy: self.session.use_busy() != 0,
            mode: match self.target_mode {
                place::TargetMode::None => cur::TargetMode::None,
                place::TargetMode::Examine => cur::TargetMode::Examine,
                place::TargetMode::Use => cur::TargetMode::Use,
                place::TargetMode::UseTarget => cur::TargetMode::UseTarget,
            },
            combat: match self.session.combat().combat_mode() {
                ac_combat::enums::CombatMode::NonCombat => cur::CombatKind::NonCombat,
                ac_combat::enums::CombatMode::Melee | ac_combat::enums::CombatMode::Missile => {
                    cur::CombatKind::MeleeOrMissile
                }
                ac_combat::enums::CombatMode::Magic => cur::CombatKind::Magic,
            },
            found,
            compatible,
        };
        let (row, hotspot) = cur::game_state_cursor(state);
        let did = self.ui.cursor_dids.get(&row).copied();
        // Writer 1 — the §6.23.2 ladder, behind its own `m_didCurrentCursor` latch. An
        // unchanged answer never reaches the manager; a changed one is applied outright, over
        // an element cursor if one is showing (§3.17.2a: last writer wins).
        if let Some(t) = self.cursor_mgr.update_cursor_state(did, hotspot) {
            self.apply_cursor(t);
        }
    }

    /// **Items PICK2 / CURSOR1 — the ladder's event callers this client detects by compare**
    /// (`framework.md` §3.12.4.1 item 2: the target and combat modes, the targeting object, the
    /// busy count; item LO1's tunnel): [`App::update_cursor_state`] when one of them moved
    /// since the last call. `found` is NOT one of them — its one caller is the pick handler's
    /// step 5 ([`App::world_tooltip_found`]); `find_object`'s clear raises nothing and runs no
    /// ladder (§6.24.3). O(1): one tuple compare.
    ///
    /// Run where `panels.md` §6.23.2.1's build direction puts it, so a change is read against
    /// the `found` retail's synchronous call reads: before `Global_Loop`'s hover arm (the W1
    /// rows, W3's keys and buttons — `found` is the last answer), after it before the world
    /// draw (`found` is the arm's 0), and right after the answer's delivery
    /// ([`App::deliver_world_pick`]: steps 3–4's busy count / target mode, in the frame the
    /// answer lands). A change that reverts between two points is never written; that is
    /// invisible (§6.23.2.1 CLIENT 2).
    pub fn cursor_events(&mut self) {
        let inputs = (
            self.portal.state().shows_tunnel(),
            self.session.use_busy() != 0,
            self.target_mode,
            self.session.combat().combat_mode(),
            self.targeting_object,
        );
        if self.cursor_state_for != Some(inputs) {
            self.cursor_state_for = Some(inputs);
            self.update_cursor_state();
        }
    }

    /// Writer 2 — `framework.md` §3.17.3's `CheckCursor`, run inside `SwitchMouseOver` (item
    /// CURSOR1, `panels.md` §6.23.2.1): each hit test that can change the entered element (the
    /// move W8f / W8c, a press or release W3, the window leave) calls this right after it, and
    /// it acts ONLY when the entered element actually changed. That "only on change" is what
    /// makes a live drag work: while a bar holds the §3.12.7 capture the entered element never
    /// changes, so `CheckCursor` leaves the bar shape alone (the ladder can still replace it,
    /// §3.17.2a), and it leaves a game-state change that lands on a RESTING pointer in place
    /// until the pointer moves off and back. The two writers write in event order; the last in
    /// the frame wins.
    pub fn check_cursor(&mut self) {
        if self.mouse.take_cursor_check() {
            let (capture, entered) = self
                .mouse
                .cursor_elements(&self.ui.gameplay, &self.ui.input);
            if let Some(t) = self.cursor_mgr.check_cursor(capture, entered) {
                self.apply_cursor(t);
            }
        }
    }

    /// §3.17.5's handoff, as far as this client's window system goes: the
    /// prepared 32×32 icon becomes the OS pointer. `winit` wants the cursor made
    /// on the event loop, so one is built the first time a triple is shown and
    /// kept; a headless run (`--probe-ui`) has no window and records the triple
    /// only. A triple with no icon does nothing — §3.17.2 step 2's rule that an
    /// invalid DID never clears the pointer.
    pub fn apply_cursor(&mut self, triple: (u32, (u16, u16))) {
        self.cursor_shown = Some(triple);
        let Some(g) = &self.gfx else { return };
        if let Some(c) = self.cursor_cache.get(&triple) {
            g.window
                .set_cursor(winit::window::Cursor::Custom(c.clone()));
        }
    }

    /// `panels.md` §6.1.1's second `MediaMachine` entry — the `State` media that
    /// **leaves** the selection state the Field just entered, a quarter second
    /// after `Pause(0.25, 0.25)` expires.
    ///
    /// The Field's `0x1000000B` jumps to state 1 and its `0x1000000C` to
    /// `0x1000000D`; all four of its states pass to children, and the green
    /// plate `0x100001A0` authors NEITHER destination, so both fall back to its
    /// base state — an `Image` with DID `0x00000000`, which `widgets.md` §3.5
    /// turns into `ClearImage`. **At rest the plate draws nothing**, so the
    /// green bar is a quarter-second flash and then it is gone. No code fetches
    /// the element at all; everything it does is authored.
    ///
    /// `0x1000000D` exists precisely so the NAME text can keep its split-mode
    /// styling — 0x1000019F authors `0x1000000C` and `0x1000000D` with
    /// identical property sets — while the flash underneath ends.
    pub fn tick_sel_field_flash(&mut self) {
        let Some(due) = self.sel_field_flash_until else {
            return;
        };
        if self.now() < due {
            return;
        }
        self.sel_field_flash_until = None;
        let Some(f) = self.ui.gameplay.get_element(panels::toolbar::SEL_FIELD) else {
            return;
        };
        let cur = self.ui.gameplay.elements[f].cur_state;
        if let Some(idle) = bind::split::sel_field_idle_state(cur) {
            self.ui.gameplay.set_state(f, idle);
        }
    }

    // ---- the dialog layer (framework.md §4.2, panels.md §6.19) --------------------

    /// `gmGamePlayUI::RecvNotice_EndCharacterSession(1)` → the logout
    /// confirmation (§6.19): `{type 1, queue 1 (non-queued), text
    /// ID_Client_EndCharacterSessionConfirm}` — NOT modal, the DAT's own
    /// Yes/No labels — with `m_logoutContext` latching one at a time.
    pub fn end_character_session(&mut self) {
        if self.logout_context.is_some() {
            return;
        }
        // §6.10.1: `RecvNotice_EndCharacterSession(1)` sets `m_doEndSession`
        // true and `m_shouldQuitOnLogout` FALSE — the prompt string is how a
        // player tells this apart from `RecvNotice_Logoff`'s quit-flavoured twin.
        self.quit_on_logout = false;
        let text = self
            .ui
            .strings
            .get_named(launched::UI_TABLE, END_SESSION_CONFIRM)
            .map(|e| e.render(|_| None).replace("\\n", "\n"))
            .unwrap_or_default();
        if text.is_empty() {
            self.log(&format!(
                "{END_SESSION_CONFIRM} is not in the UI string table"
            ));
        }
        let req =
            ac_ui::dialog::DialogRequest::confirmation(text).queued_on(ac_ui::dialog::NON_QUEUED);
        match self.make_dialog(req) {
            Ok(ctx) => {
                self.logout_context = Some(ctx);
                self.ui.fit_dialog(&mut self.dialogs, ctx);
                self.log("EndCharacterSession: confirm?");
            }
            Err(e) => self.log(&format!("logout dialog: {e:?}")),
        }
    }

    /// A press/release over an open dialog. Returns true when the dialog
    /// consumed it — a click on one of its buttons commits (§4.2.4: the
    /// result property is written before the close broadcast), and the
    /// §4.2.1 modal law swallows anything that misses a MODAL dialog's box.
    ///
    /// `framework.md` §3.12.2 step 5 hands EVERY non-tap press to the element under the
    /// cursor, so a right / middle press on a dialog is the dialog's too (item POP3). What
    /// that element does with it is its class's: a Button-family element runs
    /// `UIElement_Button::MouseDown` (`widgets.md` §4.4.3 item 2 / §4.4.4 item 2 — the focus
    /// for any button, the pressed look for `7` / `10`; item POP4), a selectable Text takes
    /// the focus for any button and moves its caret for `7` alone (§4.5.4 item 9 steps 1–2),
    /// a list row selects on `0x1C` with action `7` (§4.9.1). A release goes where its press
    /// went (§3.12.3): a pressed Button's runs `UIElement_Button::MouseUp` (§4.4.4 item 3),
    /// whose message 1 is the commit (§4.2.4) or the Menu's toggle (§4.9.1).
    pub fn dialog_input(&mut self, at: (i32, i32), action: u32, release: bool) -> bool {
        let left = ac_ui::input::fold_action(action) == ac_ui::input::SELECT_LEFT;
        if release {
            if self.dialog_button_release(action) {
                return true;
            }
            if left {
                // The Save As field's drag release (`widgets.md` §4.5.4 item 12; item OQ1).
                self.kb_text_dialog_mouse(at, crate::play::frontend::CaretEdge::Up);
            }
            return true;
        }
        // The keyboard panel's Load dialog: its open list takes the press first (§6.33.9, KB1).
        if self.kb_menu_dialog_input(at, left) {
            return true;
        }
        // A dialog button, or the Menu 0x21 (a Menu IS a Button, §4.9).
        if self.dialog_button_press(at, action) {
            return true;
        }
        if !left {
            // The Save As field: `Scrollable::MouseDown`'s `TakeFocus`, then step 2 refuses.
            if self.kb_text_dialog_focus_press(at) {
                return true;
            }
        } else if self.kb_text_dialog_mouse(at, crate::play::frontend::CaretEdge::Down) {
            // The Save As field's mouse caret (`widgets.md` §4.5.4 items 9 / 12; item OQ1).
            return true;
        }
        // Any other Text of the dialog (its message 0x3E): `Scrollable::MouseDown`'s
        // `TakeFocus` — the Save As field's 0x2F / 0 (item POP6).
        if let Some(down) = dialog_text_down(&mut self.dialogs, at) {
            self.kb_save_field_focus_lost(down.context, down.focus_lost);
            return true;
        }
        dialog_hit(&self.dialogs, at)
    }

    /// `UIElement_Button::MouseDown` on a gameplay dialog's Button-family element — the one
    /// body, [`dialog_button_down`] (items POP4 / POP5). The root's `Activate` is
    /// `ui_mouse_down`'s step 4 (`activate_root(Dialog)`, POP2), run before `dialog_input`:
    /// the pressed dialog IS the active root (§3.14.1's "already active" arm). The focus the
    /// Button's `TakeFocus` moved runs the old holder's `0x2F / 0` — the Save As field's
    /// band and caret (`widgets.md` §4.5.4 item 1). Returns whether a Button-family element
    /// took the press.
    fn dialog_button_press(&mut self, at: (i32, i32), action: u32) -> bool {
        let Some(down) =
            dialog_button_down(&mut self.dialogs, &mut self.dialog_pressed, at, action)
        else {
            return false;
        };
        self.kb_save_field_focus_lost(down.context, down.focus_lost);
        true
    }

    /// `UIElement_Button::MouseUp` on the gameplay dialog Button the press captured — the
    /// one body, [`dialog_button_up`] (items POP4 / POP5); its message 1's owner: the
    /// dialog's commit (§4.2.4) or the Load menu's toggle (§4.9.1). Returns whether a
    /// pressed Button took the release.
    fn dialog_button_release(&mut self, action: u32) -> bool {
        let Some(click) = dialog_button_up(&mut self.dialogs, &mut self.dialog_pressed, action)
        else {
            return false;
        };
        if let Some((ctx, id)) = click {
            if id == ac_ui::dialog::MENU {
                self.kb_menu_toggle(ctx);
            } else {
                let result = dialog_commit(&mut self.dialogs, ctx, id);
                self.close_dialog(ctx, result);
            }
        }
        true
    }

    /// `widgets.md` §4.4.4 item 4 on the gameplay dialogs — [`dialog_button_hover`] (item POP4).
    pub fn dialog_mouse_move(&mut self, at: (i32, i32)) {
        dialog_button_hover(&mut self.dialogs, at);
    }

    /// `DialogFactory::MakeDialog` on the gameplay screen (`framework.md` §4.2.2): a dialog
    /// built at once is the active root from inside `CreateRootElement` — its root's show
    /// `Activate`s it (`activate_on_show`, §3.14.1.1 item 5), deactivating the gameplay root
    /// or an open popup — before the caller's `SetContext` / `SetData` / fit (item POP2).
    pub fn make_dialog(
        &mut self,
        req: ac_ui::dialog::DialogRequest,
    ) -> Result<u32, ac_ui::dialog::DialogError> {
        let display = self.ui.gameplay.display();
        let before: Vec<u32> = self.dialogs.open().map(|d| d.context).collect();
        let made = self.dialogs.make(&self.ui.set, display, req);
        self.dialog_roots_changed(&before);
        made
    }

    /// The dialog roots a `MakeDialog` / `CloseDialog` removed and built, in retail's order
    /// (`framework.md` §3.14.1.1 item 5): each removed root's hide first — `DialogDone` →
    /// `RemoveRootElement` → `SetVisible(false)`, so an ACTIVE one `Deactivate`s and runs
    /// `ActivateNext` — then each built root's activation (`OpenNextDialog`'s successor, a
    /// topmost request's new box) (item POP2) — the one model's body, shared with the
    /// pre-world stage (item POP6).
    fn dialog_roots_changed(&mut self, before: &[u32]) {
        let now: Vec<u32> = self.dialogs.open().map(|d| d.context).collect();
        // A closed dialog's tree is gone with its pressed byte (item POP4).
        if self.dialog_pressed.is_some_and(|(c, _)| !now.contains(&c)) {
            self.dialog_pressed = None;
        }
        crate::play::rootactivation::dialog_roots_changed(
            self,
            before,
            &now,
            crate::play::talkfocus::ActiveRoot::Dialog,
        );
    }

    /// The dialog root under the cursor for §3.12.2 step 4 (`framework.md` §3.14.1.1 item 5):
    /// the topmost dialog when the point is on its box or a button, or — a MODAL dialog's
    /// root carrying `blocks_clicks` — anywhere; else a non-modal dialog's full-screen root
    /// is not hit-testable and the press falls to the gameplay root (item POP2).
    pub fn dialog_root_at(&self, at: (i32, i32)) -> Option<u32> {
        dialog_root_at(&self.dialogs, at)
    }

    /// `DialogFactory::CloseDialog` — the shared body in retail's order ([`close_dialog`]:
    /// the slot emptied, this screen's notice, then `OpenNextDialog`; item POP8).
    pub fn close_dialog(&mut self, context: u32, result: ac_ui::dialog::DialogResult) {
        close_dialog(self, context, result);
    }

    /// The receiver half (`RecvNotice_CloseDialog`, §6.19), run by [`close_dialog`] inside
    /// `DialogDone`: match the remembered context, read `UICore_Dialog_type` then the family's
    /// result. For the logout context a Yes sets `m_bLogoutConfirmed` + `m_doEndSession`, which
    /// `UseTime`'s ladder turns into the end of the session.
    fn close_dialog_notice(
        &mut self,
        context: u32,
        req: ac_ui::dialog::DialogRequest,
        result: ac_ui::dialog::DialogResult,
        answer: (String, i32),
    ) {
        // `gmKeyboardUI` / `UIOption_ActionKeyMap::RecvNotice_CloseDialog` (`panels.md` §6.33).
        if self.kb_close_dialog(context, result, &answer.0, answer.1) {
            return;
        }
        if req.dialog_type != ac_ui::dialog::TYPE_CONFIRMATION {
            return;
        }
        // `CloseVendorDialogCallback` (`panels.md` §6.6.3 item 2) — item VW2.
        if self.vendor_close_dialog(context, result) {
            return;
        }
        // `gmGamePlayUI::CloseGameplayConfirmationDialog` (`panels.md` §6.19) — item CD1. Not
        // heard once the destructor unregistered the screen (§6.7.7 item 9 (a), item ALLEG2).
        if self.gameplay_notices_registered
            && self
                .gameplay_confirm_close_dialog(context, result == ac_ui::dialog::DialogResult::Yes)
        {
            return;
        }
        // `gmSlumlordUI::RecvNotice_CloseDialog` (`ui/slumlord.md` §6) — item HP1.
        if self.slumlord_close_dialog(context, result == ac_ui::dialog::DialogResult::Yes) {
            return;
        }
        // `gmFellowshipUI::RecvNotice_CloseDialog` (`panels.md` §6.19.1 (c)) — item CD2.
        if self.fellowship_request_close_dialog(context, result == ac_ui::dialog::DialogResult::Yes)
        {
            return;
        }
        // `gmAllegianceUI::RecvNotice_CloseDialog` (`panels.md` §6.5.2 item 4) — item AL1. Not
        // heard once its destructor unregistered it (§6.5.2 item 5, item ALLEG2).
        if self.allegiance_notices_registered
            && self.allegiance_close_dialog(context, result == ac_ui::dialog::DialogResult::Yes)
        {
            return;
        }
        // The Resolution row's `RecvNotice_CloseDialog` (`ui/widgets.md` §4.11.4.1) — OP4.
        if self.resolution_confirm_result(context, result == ac_ui::dialog::DialogResult::Yes) {
            return;
        }
        // `@die`'s `DieDialogCallback` (`ui/chat.md` §2 row 56).
        if self.chat_dialog_result(context, result == ac_ui::dialog::DialogResult::Yes) {
            return;
        }
        // `TrainSkillDialogCallback` (`messages-outbound.md` §3.11.4.1) — item TS1.
        if self.stat_train_dialog_result(context, result == ac_ui::dialog::DialogResult::Yes) {
            return;
        }
        // `DeleteSpellDialogCallback` (`panels.md` §6.4.1) — item SP1.
        if self.spellbook_dialog_result(context, result == ac_ui::dialog::DialogResult::Yes) {
            return;
        }
        if self.gameplay_notices_registered && self.logout_context == Some(context) {
            self.logout_context = None;
            match result {
                ac_ui::dialog::DialogResult::Yes => self.confirm_logout(),
                ac_ui::dialog::DialogResult::No => self.log("EndCharacterSession: cancelled"),
            }
            return;
        }
        // §3.15.3 step 7's three altar/rare confirmations and §6.23.4's two targeted
        // ones all end the same way: a Yes sends the message the ladder had ready.
        if self.use_confirm.map(|(c, _)| c) == Some(context) {
            let (_, pending) = self.use_confirm.take().expect("checked");
            if result == ac_ui::dialog::DialogResult::Yes {
                match pending {
                    PendingUse::Plain(o) => self.send_use(o),
                    PendingUse::WithTarget { source, target } => {
                        self.send_use_with_target(source, target)
                    }
                }
            }
        }
    }

    /// `m_bLogoutConfirmed` + `m_doEndSession` → `UseTime`'s end-of-session
    /// ladder (§6.19). The direct LOGOUT action (Shift+Esc) sets the same
    /// flags WITHOUT a dialog — that is the bypass, not a second path.
    ///
    /// The ladder's last rung is `m_shouldQuitOnLogout` (§6.10.1): clear reaches
    /// `CPlayerSystem::LogOffCharacter(false)` — retail's character list — and
    /// set reaches `QueueUIMode(0x10000009)`, the `gmEpilogueUI` mode whose ctor
    /// calls `LogOffCharacter(true)`. **The two arms now differ**: A2.1 built the
    /// character list, so the clear arm sends `0xF653` on a LIVE connection and
    /// waits for the server's fresh `0xF658` to drive §3.4's
    /// `gmGamePlayUI::Update` edge, while the set arm still ends the process.
    pub fn confirm_logout(&mut self) {
        self.log(match self.quit_on_logout {
            true => "EndCharacterSession: logging off (quit to desktop)",
            false => "EndCharacterSession: logging off (to the character list)",
        });
        // Item LO3 — `messages-outbound.md` §3.22.5.1 (A·R422): `gmGamePlayUI::UseTime` latches
        // `m_endingSession` (`+0xC4`) BEFORE it tests the quit flag, so the screen swap's
        // `EndSession` returns without doing anything on either arm.
        self.end_session_sent = true;
        if self.quit_on_logout {
            // The quit arm queues EPILOGUE and returns — it does not call `LogOffCharacter`;
            // `gmEpilogueUI`'s constructor does, with `immediate = true` ([`App::quit_from_gameplay`]).
            self.quit = true;
            return;
        }
        // Caller (c): the ladder's character-list arm, `LogOffCharacter(false)`.
        self.log_off_character();
    }

    /// **`CPlayerSystem::LogOffCharacter(false)`** — `messages-outbound.md` §3.22.5.1 steps 2, 4,
    /// 5 (items LO2 / LO3): `SaveToServer(false)` (sends only if dirty); then, with an interaction
    /// outstanding (`ACCWeenieObject::prevRequest != IR_NONE`), the `Logging off...` line and the
    /// `loggingOff` latch — `UseTime`'s retry runs [`Self::request_log_off`] on the tick the
    /// request clears; else `RequestLogOff` now. Callers (b) and (c) of the § table.
    pub fn log_off_character(&mut self) {
        // Item EXT29: a host's logout first, while the world can still be read.
        self.ext_leaving_world();
        // Step 2 — one of `SaveToServer`'s two callers, **`force = false`**: the save goes out
        // only if the module is dirty (A·R82: 81 of 3,074 retail log-off episodes carry one).
        self.save_module(false);
        if self.session.pending_item_request().is_some() {
            // Step 4 (A·R422): the image literal through the chat funnel — type 0, window 0 —
            // just before the latch (`+0x42`).
            self.add_text_to_scroll(LOGGING_OFF, 0, 0);
            self.log(
                "  log-off: an interaction is outstanding — loggingOff latched (§3.22.5.1 step 4)",
            );
            self.logging_off = true;
            return;
        }
        self.request_log_off();
    }

    /// **`CPlayerSystem::RequestLogOff`** — §3.22.5.1 steps 6–7: the `Logging off...` line (type
    /// 0, window 0, A·R422), `0xF653`, and `logOffRequestTime = cur_time + 3.0` (+20.0 for a PK).
    pub fn request_log_off(&mut self) {
        self.add_text_to_scroll(LOGGING_OFF, 0, 0);
        // The character-list arm. `0xF653` is a GAME message on the live logon
        // connection (`messages-outbound.md` §3.22.5) — NOT `Session::logoff`,
        // which is the transport teardown and would leave nothing to receive the
        // list on. The bounce happens when the set arrives (§3.4).
        //
        // The id is logged because A2.1d's second bug was invisible without it:
        // the console log showed the save going out and nothing coming back, and
        // "did the client send it, and for whom?" could only be answered from
        // the shard's log. Now the console answers it. A log-off with no player
        // means `PlayerCreate` never landed or the session already left the
        // world — either way `0xF653` would name a character the shard is not
        // holding, and it says so instead of going out silently.
        match self.session.player_id() {
            Some(gid) => self.log(&format!("  -> 0xF653 LogOffCharacter({:#010x})", gid.0)),
            None => self.log(
                "  -> 0xF653 LogOffCharacter(0x00000000) — this session holds no player; \
                 the shard has nothing to log off",
            ),
        }
        let step = self.session.log_off_character();
        let _ = self.emit(&step);
        // §3.22.5.1 step 6 / `world/portalspace.md` §3.1 entry A: the ladder's
        // log-off arm fires `LOG_OFF_DELAY_ANIM_TIME` (3.0 s) after the request,
        // not on it. The retail observation is ~3.1 s of the pink effect
        // before portal space appears, and §7 reconciles the two.
        // Step 7 (item PK1): the local player's `IsPlayerKiller()` — the BITS `0x20 | 0x2000000`
        // (`world/inventory.md` §3.14.11 item 7) — adds 20.0 s: PK and PK Lite wait 23 s, NPK and
        // Free 3 s.
        let pk = self
            .session
            .player_id()
            .and_then(|p| self.session.object(p.0))
            .is_some_and(|o| {
                use ac_physics::collide::Weenie as W;
                self.session.object_bitfield(o.gid.0)
                    & (W::BF_PLAYER_KILLER | W::BF_PKLITE_PKSTATUS)
                    != 0
            });
        let delay = crate::portalspace::LOG_OFF_DELAY_ANIM_TIME + if pk { 20.0 } else { 0.0 };
        self.log_off_request_at = Some(self.now() + delay);
        if pk {
            self.log("  log-off: the player is a player killer — the fade starts in 23 s (§3.22.5.1 step 7)");
        }
    }

    // ---- windows + input (framework.md §3.11–§3.15, panels.md §5.3) ----------------

    /// `UpdateFromPlayerModule` (§5.3.3): once the PlayerModule is here,
    /// apply each window's saved X/Y then W/H through its own MoveTo /
    /// ResizeTo (the resize clamps to the authored min/max; the move is
    /// clamped to the display so a box saved at a larger resolution stays
    /// reachable), then — for windows 2–5, 8, 10, 12, 13 only, and even when an `#auto`
    /// layout loaded — the stored Visibility through the window's own `SetVisible`
    /// (§5.3.3, A·R403, item WV1), then `UpdateLockedStatus`.
    pub fn load_placements_if_due(&mut self) {
        if self.placements_loaded {
            return;
        }
        let Some(desc) = self.session.player_description() else {
            return;
        };
        let list = read_placements(&desc.module);
        let titles = read_placement_titles(&desc.module);
        let text_types = read_placement_text_types(&desc.module);
        let visibility = read_placement_visibility(&desc.module);
        let opacities = crate::play::chatoptions::read_opacity_pair(&desc.module);
        // `types/qualities.md` §3.10.1: an archive out of bucket order (an acre save from
        // before item PM1) is read as retail reads it — kept up to the fault — and the
        // next save writes it clean.
        let fault = desc.module.gameplay_options.as_ref().and_then(|a| a.fault);
        let locked = desc.module.options2 & OPTIONS2_LOCK_UI != 0;
        self.placements_loaded = true;
        if let Some(f) = fault {
            self.log(&format!(
                "PlayerModule gameplay options: OUT OF BUCKET ORDER — retail's reader stops at depth {} \
                 element {:?} entry {} (key {:#010x}, {} buckets); kept up to the fault, the next \
                 0x01A1 writes it clean (types/qualities.md §3.10.1)",
                f.depth, f.element, f.entry, f.key, f.buckets
            ));
        }
        // `ui/chat.md` §5.2's one opacity pair seeding every chat window, and §5.4's
        // `EnableChatTalkFocuses` — both read the module that just arrived.
        self.load_window_opacities(opacities);
        self.enable_chat_talk_focuses();
        // `gmAllegianceUI::RecvNotice_PlayerDescReceived` (`ui/chat.md` §5.4.1): the
        // client ASKS for its allegiance profile at every login — `m_bAwaitingUpdate`
        // set and `0x001F {1}` sent.
        self.allegiance_request_update();
        // `ui/chat.md` §4: the seed is overwritten by the PlayerModule's saved
        // `Option_TextType` for that window when one exists
        // (`RecvNotice_GameplayOptionChanged` / `UpdateFromPlayerModule`).
        let mut overridden = 0;
        for (wid, word) in text_types {
            if let Some(p) = self.chat_panes.iter_mut().find(|p| p.window_id == wid) {
                p.filter = word;
                overridden += 1;
            }
        }
        if overridden > 0 {
            self.log(&format!(
                "chat filters: {overridden} window(s) took the PlayerModule's Option_TextType"
            ));
        }
        // Both vitals floats' `UpdateFromPlayerModule` (`panels.md` §6.1.3 item 4): the
        // SideBySideVitals bit shows exactly one, then the placement (item VT1).
        self.vitals_show_one_float();
        // `panels.md` §5.3.8 `#auto` (1): `RecvNotice_PlayerDescReceived` loads `"#auto"` and
        // stores what the load returned into `CPlayerSystem::m_layoutFromFile`; while it is
        // set every window's `UpdateFromPlayerModule` skips the PlayerModule placements — the
        // file wins. (The order of the two within the notice is UNKNOWN (b); either ends on
        // the file's boxes. Here the module's array is still taken into the store, and the
        // file's lines are applied after it, each persisting as any move does.)
        let auto = self.read_screen_layout(crate::layoutfile::AUTO);
        self.layout_from_file = auto.is_some();
        self.placements_loading = true;
        let mut applied = Vec::new();
        for (wid, p) in list {
            let Some(w) = self.ui.window(wid) else {
                continue;
            };
            if self.layout_from_file {
                self.placements.insert(wid, p);
                continue;
            }
            let cur = self.ui.gameplay.elements[w].rect;
            let (nw, nh) = if p.rect.w > 0 && p.rect.h > 0 {
                (p.rect.w, p.rect.h)
            } else {
                (cur.w, cur.h)
            };
            // **Item ANCHOR1** — `framework.md` §3.15.6 item 2: every `gmFloaty*::
            // UpdateFromPlayerModule` calls the virtual `MoveTo` and THEN the virtual
            // `ResizeTo`, so the class's parent clamp (item 1, in `move_to`) uses the size from
            // before the placement's own resize; `gmSmartBoxUI` calls them in the other order and
            // `gmRadarUI` calls only the move. A floaty chat window's move is not clamped.
            match self.ui.gameplay.elements[w].widget {
                ac_ui::tree::Widget::Game(ac_ui::tree::SMARTBOX_WRAPPER_TYPE) => {
                    self.resize_window(w, nw, nh);
                    self.ui.gameplay.move_to(w, p.rect.x, p.rect.y);
                }
                ac_ui::tree::Widget::Game(ac_ui::tree::RADAR_TYPE) => {
                    self.ui.gameplay.move_to(w, p.rect.x, p.rect.y);
                }
                _ => {
                    self.ui.gameplay.move_to(w, p.rect.x, p.rect.y);
                    self.resize_window(w, nw, nh);
                }
            }
            self.record_placement(w);
            applied.push((wid, self.ui.gameplay.elements[w].rect));
        }
        // §5.3.3 (A·R403, item WV1): after X/Y and W/H — and OUTSIDE the `m_layoutFromFile`
        // gate — the five persisting classes read `0x1000008A` and, when it is a Bool, call
        // their own `SetVisible` with it (which writes the same value back). No other window
        // reads it.
        let mut shown = 0;
        for (wid, v) in visibility {
            if !VISIBILITY_WINDOW_IDS.contains(&wid) {
                continue;
            }
            let Some(w) = self.ui.window(wid) else {
                continue;
            };
            self.set_window_visible(w, v);
            shown += 1;
        }
        if shown > 0 {
            self.log(&format!(
                "window visibility: {shown} window(s) took the PlayerModule's stored Visibility"
            ));
        }
        // §5.4.7 step 5: the saved title is applied LAST and OVERWRITES the
        // default literal `SetupChildren` stamped. Only the four floaty chat
        // windows carry one; a slot without a title keeps its default.
        let mut titled = 0;
        for (wid, si) in titles {
            if !CHAT_WINDOW_IDS.contains(&wid) {
                continue;
            }
            let text = match &si {
                StringInfo::Literal(u) => String::from_utf16_lossy(u),
                // `StringInfo::GetString` (`dat/stringmeta.md` §3.1.1): a saved key its table
                // does not hold is drawn as the placeholder, never skipped (item STR1).
                StringInfo::Token { table, token } => match self.ui.strings.get(*table, *token) {
                    Some(e) => e.render(|_| None),
                    None => ac_dat::stringmeta::error_placeholder(*token, *table),
                },
            };
            self.ui.set_chat_window_title(wid, &text);
            titled += 1;
        }
        if titled > 0 {
            self.log(&format!(
                "chat window titles: {titled} restored from the PlayerModule"
            ));
        }
        self.placements_loading = false;
        if let Some(lines) = auto {
            self.apply_screen_layout(&lines);
        }
        self.ui.set_lock_ui(locked);
        self.log(&format!(
            "window placements: {} applied from the PlayerModule{}{}",
            applied.len(),
            if self.layout_from_file {
                " — skipped: the #auto layout file wins (m_layoutFromFile)"
            } else {
                ""
            },
            if locked { " (LockUI on)" } else { "" }
        ));
        for (wid, r) in applied {
            println!("  window {wid}: ({},{}) {}x{}", r.x, r.y, r.w, r.h);
        }
        // Item VP1 (§5.3.9 item 4): a stored SBOX rectangle is a stored viewport.
        self.note_game_viewport("login placement");
    }

    /// **The world viewport as the plan will read it** (`ui/panels.md` §5.3.9, item
    /// VP1), logged when it changed: the rect, its aspect and the lens the projection is
    /// built at — `fovY = FieldOfView / (aspect − 0.1)` (`render/pipeline.md` §3.4; the
    /// angle is NOT kept across a resize), and the horizontal angle it implies.
    pub fn note_game_viewport(&mut self, reason: &str) {
        let v = self.ui.game_viewport();
        if self.last_game_viewport == Some(v) {
            return;
        }
        self.last_game_viewport = Some(v);
        let aspect = v.w.max(1) as f32 / v.h.max(1) as f32;
        let fov_y = self.fov_y(aspect);
        let fov_x = 2.0 * ((fov_y * 0.5).tan() * aspect).atan();
        let (dw, dh) = self.ui.display;
        self.log(&format!(
            "viewport: ({},{}) {}x{} on {dw}x{dh} — aspect {aspect:.6} fovY {:.3}° fovX {:.2}° ({reason})",
            v.x,
            v.y,
            v.w,
            v.h,
            fov_y.to_degrees(),
            fov_x.to_degrees()
        ));
    }

    /// `SetChatWindowOption` (§5.3.3): a window's box / visibility into the
    /// placement store, and — when it actually moved —
    /// `CPlayerModule::OnChanged` (`messages-outbound.md` §3.20.2), which stamps
    /// the dirty flag the 480 s save timer runs off.
    ///
    /// Three things do NOT dirty the module, and each is a way a client could end up
    /// saving on every login instead of on a real change: replaying the array the
    /// server just sent (`placements_loading`), the HUD's own build-out before the
    /// module has even arrived (`placements_loaded`), and a record that stores the
    /// same box it already held.
    pub fn record_placement(&mut self, w: usize) {
        let Some(wid) = self.ui.input.window_id_of(&self.ui.gameplay, w) else {
            return;
        };
        let e = &self.ui.gameplay.elements[w];
        let now = Placement {
            rect: e.rect,
            visible: e.visible,
        };
        // §5.3.3 (A·R403): a window outside the five persisting classes stores no
        // visibility, so showing / hiding one changes nothing the module holds.
        let persisted = |p: Placement| {
            if VISIBILITY_WINDOW_IDS.contains(&wid) {
                (p.rect, p.visible)
            } else {
                (p.rect, true)
            }
        };
        let changed = self.placements.insert(wid, now).map(persisted) != Some(persisted(now));
        // [DERIVED — `panels.md` §5.3.3: the login's re-apply (`placements_loading`) writes
        // back through `SetChatWindowOption` and does not mark the module dirty; whether
        // retail's `OnChanged` fires on that write-back is unstated. Wrong → retail saves
        // the module after a login whose stored visibility changed nothing (items WV1, FX1).]
        if changed && self.placements_loaded && !self.placements_loading {
            self.mark_module_dirty();
        }
    }

    /// Show/hide a window by element index, persisting it (§5.3.3/§5.3.4).
    pub fn set_window_visible(&mut self, w: usize, visible: bool) {
        self.ui.gameplay.set_visible(w, visible);
        self.record_placement(w);
    }

    pub fn window_root_of(&self, element: usize) -> Option<usize> {
        self.ui
            .input
            .window_id
            .and_then(|p| self.ui.gameplay.window_root(element, p))
            .filter(|&w| w != self.ui.gameplay_root)
    }

    /// Fold the dispatcher's element messages into the app: geometry into
    /// the placement store, clicks into their handlers, anything visual
    /// into an immediate recompose.
    pub fn handle_notices(&mut self, notices: Vec<Notice>) {
        // A focus the dispatcher moved (an uncaptured press, §3.12.2 step 5) delivers its
        // 0x2F listeners before anything else runs (item ED2).
        self.sync_focus_edges();
        for n in notices {
            match n {
                // `framework.md` §3.12.6 → `UIElement_Button::MouseOverTop` (`widgets.md` §4.4.4
                // item 4; items EF1, WG1): every Button-family element takes the over bit, then
                // `UpdateState_` — entering and leaving alike.
                Notice::Enter { element } => {
                    self.mouse
                        .button_mouse_over(&mut self.ui.gameplay, element, true);
                }
                Notice::Leave { element } => {
                    self.mouse
                        .button_mouse_over(&mut self.ui.gameplay, element, false);
                }
                Notice::Moved { element, .. } | Notice::Resized { element, .. } => {
                    if let Some(w) = self.window_root_of(element) {
                        self.record_placement(w);
                        // Item VP1: an SBOX resize / move is a viewport change (§5.3.9
                        // items 2–3: `SetVirtualScreenPosition` → the notice → the SBOX's
                        // own box → `SmartBox::SetMode` → `Set3DView`); the plan reads it
                        // next frame, this names it.
                        if self.ui.gameplay.elements[w].desc.element_id == SMARTBOX_3D {
                            self.note_game_viewport("SBOX resized/moved");
                        }
                    }
                }
                // §6.18's consumption law starts on the press over a cell
                // and resolves on the release (a travelled press is a DRAG,
                // a still one falls through to the click that selects).
                //
                // **And the double-click lives here** (`framework.md` §3.13.3,
                // A14): `MouseDown` broadcasts the 0x1C with the action
                // UNFOLDED, so `SelectDblLeft` (10) survives to the listener —
                // `UIElement_ItemList::ListenToElementMessage` switches on the
                // raw action and takes 10 to `ItemHolder::UseObject`, and the
                // 3D view's own `MouseDown` arms `sr_Use` the same way
                // (`panels.md` §6.24.1). Only `MouseUp` folds 10/11/12, so a
                // client that waited for the release would be an event late
                // AND on a message no gameplay element ever receives.
                Notice::Down { element, action } => {
                    // `framework.md` §3.16.6.1: `gmGamePlayUI`'s 0x1C arm — any press on
                    // an element that is not the focus element ends its focus FIRST (the
                    // inscription commits, the split box commits) — item ED2.
                    self.defocus_on_press(element);
                    // `ui/map.md` §5.2 (item MP1): `gmMapUI`'s 0x1C arm — any button.
                    self.map_press(element);
                    // `panels.md` §6.25.9 item 3: a press on a read-only inscription.
                    self.inscription_press(element, action);
                    // `framework.md` §3.12.5.1 / `widgets.md` §4.9.1 (item LISTSEL1): the
                    // ListBox's OWN press — one body for every `click_select` list — a left
                    // press (7) or a double-click's second press (10) selects the row under
                    // the cursor NOW, message 4 / 0x43 to the owning panel's arm; a right press
                    // selects nothing. The Effects lists author no `click_select`: the body
                    // refuses them, and their panel's own 0x1C arm selects (§6.15, A·R529).
                    self.listbox_press(element, action);
                    self.effects_list_press(element, action);
                    // `panels.md` §6.2.3: `gmStatManagementUI::ListenToElementMessage`
                    // answers element message **0x1C** — the press — for
                    // `dwParam1` ∈ {7, 8, 10, 11}, and does one thing with it:
                    // `SetSelection(ListBox::GetItemUnderMouse())`. All four
                    // actions, one arm; the message is the press, not the click.
                    if matches!(
                        action,
                        input::SELECT_LEFT
                            | input::SELECT_RIGHT
                            | input::SELECT_DBL_LEFT
                            | input::SELECT_DBL_RIGHT
                    ) {
                        // `widgets.md` §4.9.2 item 2: a press anywhere but an open popup and
                        // its menu closes it — the vendor's category popup (`panels.md`
                        // §6.6.4), the Config tab's popups (item SN1), the book's page menu
                        // (the talk-focus popup's close is its root's deactivation,
                        // `App::activate_root` — item POP1). A row CHOICE is the list's own
                        // press above.
                        self.vendor_menu_press_elsewhere(element);
                        self.config_menu_press_elsewhere(element);
                        self.book_menu_press_elsewhere(element);
                        self.stat_row_press(element);
                        // `panels.md` §6.11.5 item 6: a height member's 0x1C starts an
                        // attack request (item CB2).
                        if action == input::SELECT_LEFT {
                            self.combat_height_press_element(element);
                        }
                    }
                    // `widgets.md` §4.5.4 item 9: a chat log's own `MouseDown` — ANY
                    // button focuses it; a left press starts the drag band.
                    self.chat_log_mouse_down(element, action);
                    // `widgets.md` §4.5.4 item 9 on every other editable Text (item ED1):
                    // ANY button focuses it; a left press places the caret / starts a band.
                    self.text_field_mouse_down(element, action);
                    // …and item 9 step 1 on EVERY Scrollable (item CT2, U82): any button
                    // activates the root and takes the focus.
                    self.scrollable_mouse_down(element);
                    match action {
                        input::SELECT_LEFT => {
                            // §5.4.6: a press into a chat window's own field
                            // is how that window becomes the text sink; only
                            // the main window is reachable without one.
                            // `widgets.md` §4.5.3: the entry Text's own `MouseDown`
                            // (its focus BEFORE the press is what it reads).
                            let before = (self.typing, self.chat_window);
                            if self.chat_entry_press(element) {
                                let had_focus = before.0 && before.1 == self.chat_window;
                                self.chat_entry_mouse_down(element, had_focus);
                            }
                            // The Send button (`ui/chat.md` §1.4).
                            self.chat_send_press(element);
                            // §6.26.3.1's 0x1C in a target mode: a cell completes on the
                            // press (item MK2).
                            self.target_press_element = None;
                            // §6.20.7 (a): in a target mode the press completes and
                            // selects nothing; otherwise it selects (item GS2).
                            if !self.item_list_target_press(element) {
                                self.item_list_select_press(element, action);
                                // `panels.md` §6.4.1: a spellbook row's action 7 selects on
                                // the 0x1C press (item U1).
                                let at = (self.cursor.0 as i32, self.cursor.1 as i32);
                                self.spellbook_cell_press(element, at);
                            }
                            // (`framework.md` §3.11.9 item 6: the fellows list's press, MK3,
                            // is the ListBox's own press above — item LISTSEL1.)
                            self.paperdoll_press(element, action);
                            self.arm_item_drag(element);
                            // `panels.md` §6.4.2 (item SB1): a spellbook / bar row's drag.
                            self.arm_spell_drag(element);
                            // `panels.md` §6.26.3.1: the SAME 0x1C, raw action
                            // 7, is where a container list opens a pack.
                            self.item_list_container_press(element);
                        }
                        // A double press is not the start of a drag: retail's
                        // drag arms off `Select*`, and the pair's FIRST press
                        // already armed and released one.
                        // `panels.md` §6.28.4: the doll figure's raw action 8.
                        input::SELECT_RIGHT => {
                            // §6.20.7 (a): action 8 selects, then examines (item GS2).
                            self.item_list_select_press(element, action);
                            self.paperdoll_press(element, action);
                        }
                        input::SELECT_DBL_LEFT => {
                            // (A list body's second select — 0xA → `0x43`, item MK3 — is the
                            // ListBox's own press above, item LISTSEL1.)
                            self.on_dbl_click(element, true);
                        }
                        _ => {}
                    }
                }
                Notice::Up { element, action } => {
                    // `ui/chat.md` §5.1.1: `UIElement_Text::MouseUp` on a chat log —
                    // any button pressed on the element.
                    self.chat_log_mouse_up(element);
                    // `widgets.md` §4.5.3: the entry Text's own `MouseUp` (the drag's end).
                    self.chat_entry_mouse_up(element);
                    self.text_field_mouse_up(element);
                    if input::fold_action(action) == input::SELECT_LEFT {
                        // §3.12.3: the release always clears the potential-drag arm.
                        self.doll_drag = None;
                        if !self.finish_spell_drag() {
                            self.last_drop = self.finish_item_drag();
                        }
                    }
                }
                // Element message 0xA (`widgets.md` §4.8): a Scrollbar
                // committed a position, per-mille. `on_stack_slider` answers
                // only the split-stack slider and returns for every other bar
                // — but EVERY bar's commit has already moved its thumb and its
                // scrollable's content origin — both writes mark (`widgets.md`
                // §3.1.2), so the next frame draws them.
                Notice::Scrolled { element, param, .. } => {
                    // `ui/chat.md` §5.5: the Chat options page's two opacity bars.
                    // `panels.md` §6.11.3.1: the combat meter's message 10 (item CM2).
                    if !self.chat_options_slider(element, param)
                        && !self.config_options_slider(element, param)
                        && !self.combat_power_scrolled(element, param)
                        && !self.barber_scrolled(element, param)
                    {
                        self.on_stack_slider(element, param);
                    }
                }
                Notice::Activated { .. }
                | Notice::Deactivated { .. }
                | Notice::LatchStart { .. }
                // The Button's looks are `SetState` writes, which mark (item DD1).
                | Notice::LatchEnd { .. } => {}
                Notice::Click {
                    element,
                    action,
                    over,
                    dbl,
                    ghosted,
                } => {
                    // `panels.md` §6.9.7: the radar answers THIS message — the
                    // `0x19` click — for **any** button, and selects the blip
                    // its own draw latched. It is asked first and CONSUMES the
                    // click: the radar is neither an item surface nor a Button,
                    // so neither arm below is its. And it is not gated on
                    // `over`, because §3.13.2's `0x19` tests the element's own
                    // down set and not the cursor.
                    // §6.9.7's handler asks the LockUI button's row first.
                    let radar =
                        self.radar_lock_ui_click(element, over) || self.radar_click(element);
                    // `SelectRight` is the examination window's second trigger
                    // (`types/appraisal.md` §3.2.1); everything else is the left
                    // button's business.
                    let right = over && input::fold_action(action) == input::SELECT_RIGHT;
                    match (radar, right) {
                        (true, _) => {}
                        (false, true) => self.on_right_click(element),
                        // `widgets.md` §4.4.3: a ghosted Button broadcasts no message 1, so
                        // no Button owner (nor its `click_action`) hears it — item FE4.
                        (false, false) if !ghosted => self.on_click(element, action, over, dbl),
                        (false, false) => {}
                    }
                }
                // §3.13.2's 0x1A, gated by §3.13.3's flag bit 23. Retail has
                // exactly ONE opt-in — the character-management row, whose
                // consumer is `EnterGame()` — and this client has no character
                // list, so nothing here calls `set_dbl_click_opt_in` and this
                // message never arrives. The dispatcher emits the spec's own
                // fallback (a second 0x19 on the folded base) for every element
                // that has not opted in, so there is nothing to relay: an
                // element that HAD opted in would want 0x1A semantics, not the
                // fallback, and inventing one here is exactly the guess A·R23
                // retired.
                Notice::DblClick { element, .. } => {
                    self.log(&format!(
                        "element #{element} received a 0x1A: nothing in this client opts in (§3.13.3)"
                    ));
                }
                _ => {}
            }
        }
    }

    /// `gmStatManagementUI::SetSelection(ListBox::GetItemUnderMouse())`
    /// (`panels.md` §6.2.3) — board defect 64.
    ///
    /// `SetSelection` reads the clicked row's **`UI_InfoRegion_Index`
    /// (0x1000003A)** and nothing else, uses it to index `m_rgTokens`, and
    /// takes the row's stat from `GetStat()` (skill) or keeps the index itself
    /// (attribute). This client already holds the row list in exactly that
    /// shape — one entry per token, each carrying its own `StatSelection` —
    /// so the index IS the lookup, and the selection is stored by STAT ID
    /// rather than by row.
    ///
    /// > **A second click on the already-selected row DESELECTS it.** The body
    /// > compares the new selection against the stored one and, when they
    /// > match, stores the empty sentinel instead — 0 for `m_SelectedSkill`,
    /// > −1 for `m_SelectedIndex` — before calling `UpdateSelection`, which
    /// > then takes the default-footer arm.
    ///
    /// **This is the OPPOSITE of the inventory cell**, and §6.2.3 says so
    /// explicitly so that nobody merges the two: A1 defect 59 settled
    /// `SetSelectedObject(id, force = 0)` with `id == selectedID` as doing
    /// *nothing at all* (the green frame stays), sourced from §6.21.4 step 1
    /// and confirmed against retail. Two widgets, two rules, both sourced —
    /// do not unify them, and neither one's gate may assert the other's
    /// behaviour.
    ///
    /// A **section header** is not an `InfoRegion` and carries no
    /// `UI_InfoRegion_Index`, so `m_rgTokens` cannot be indexed by it and the
    /// selection is left alone. [DERIVED — §6.2.3 states the attribute read,
    /// not what a row without one does; leaving the selection untouched is
    /// the only arm that does not invent an index.]
    pub fn stat_row_press(&mut self, element: usize) {
        let Some((page, row)) = self.stat_row_of(element) else {
            return;
        };
        let default_props = ac_object::PropertyStore::default();
        let props = self.session.player_properties().unwrap_or(&default_props);
        let sheet = self.session.sheet();
        let rows = bind::stat_rows(sheet, &self.tables, props, page);
        let Some(bind::StatRow::Stat { sel, .. }) = rows.get(row) else {
            return;
        };
        let sel = *sel;
        let slot = usize::from(page == bind::StatPage::Skill);
        self.stat_selected[slot] = if self.stat_selected[slot] == Some(sel) {
            None
        } else {
            Some(sel)
        };
        // §6.2.3: the selection change's `UpdateSelection`, written through.
        self.stat_panels_update();
    }

    /// `gmStatManagementUI::Update(CACQualities&)` for both stat pages (`ui/panels.md`
    /// §6.2, [A10]/[A11]; item DD1 stage 2): `UpdateCharacterInfo`, `UpdatePKStatus`,
    /// `UpdateExperience`, every `InfoRegion`, `UpdateSelection` — the list's shape, the
    /// footer's frame and buttons, and every displayed value written into the elements.
    /// Run from the page's entries: `RecvNotice_PlayerDescReceived`, a quality the PAGE
    /// registered, `RecvNotice_EnchantmentsChanged`, the two title notices (§6.27.5), the
    /// show message `0x18`, and a selection change (§6.2.3). A quality a ROW registered is
    /// [`App::stat_panels_quality_changed`] — §6.2.3's `0x10000004` arm (item RAISE1).
    pub fn stat_panels_update(&mut self) {
        self.stat_panels_refresh(StatRefresh::Update);
    }

    /// `InfoRegion::OnQualityChanged` for the rows registered on the player's accepted quality
    /// update `(stat, property)` (`types/character.md` §3.7, `net/messages-inbound.md`
    /// §3.12.6): each such row's `Update()`, and its element message `0x10000004`, which
    /// `gmStatManagementUI::ListenToElementMessage` answers by clearing `m_bAwaitingRaise`
    /// (done where the update is applied — `Session`'s `Advancement::apply_update`, the
    /// sheet first and the clear second; the latch of the broadcasting row's OWN panel,
    /// visible or not — `ui/panels.md` §6.2.3 "Whose latch", A·R508, item RAISE3) and,
    /// **only when `MessageIsFromSelectedElement`**, by `UpdateSelection` (§6.2.3's last
    /// arm). So a stamina tick clears the attribute panel's latch but leaves a sent raise's
    /// ghosted button (§6.29) as it is until the selected row's own update, or the page's,
    /// re-runs the footer (item RAISE1).
    pub fn stat_panels_quality_changed(&mut self, stat: ac_object::enums::StatType, property: u32) {
        self.stat_panels_refresh(StatRefresh::QualityChanged { stat, property });
    }

    /// The one walk behind the two entries above.
    /// [DERIVED — `types/character.md` §3.7: a row's own registration runs only THAT row's
    /// `Update`, and a selection change only `UpdateSelection`; this re-writes the whole page's
    /// rows and texts on either entry, so the unchanged rows are marked too and repaint the same
    /// pixels. The footer's `UpdateSelection` is NOT in that: it runs on §6.2.3's arms only]
    fn stat_panels_refresh(&mut self, refresh: StatRefresh) {
        let Some(entry) = self.ui.text_props().map(|tp| tp.entry) else {
            return;
        };
        let default_props = ac_object::PropertyStore::default();
        // §6.2's stat list: its rows are ListBox CLONES of §4.6's row
        // template and of the four section-header templates, so the tree has
        // to carry the right shape before the walk reaches it.
        // The scaffold layout 0x21000045 is base-referenced by BOTH
        // classic_attribute and classic_skill, so the tree carries TWO lists
        // with this id — each is synced inside its own page's subtree.
        for (host, page) in [
            (SUB_ATTRIBUTES, bind::StatPage::Attribute),
            (SUB_SKILLS, bind::StatPage::Skill),
        ] {
            // `Update` is gated on the page's OWN visible bit (§6.2): a hidden page does
            // not refresh; its show (`0x18`) runs it.
            let Some(h) = self.ui.gameplay.get_element(host) else {
                continue;
            };
            if !self.ui.gameplay.elements[h].visible {
                continue;
            }
            let list = self
                .ui
                .gameplay
                .get_element(host)
                .and_then(|h| self.ui.gameplay.find_in_subtree(h, panels::statpanel::LIST));
            let Some(list) = list else { continue };
            let templates: Vec<usize> = bind::stat_row_templates(
                self.session.sheet(),
                &self.tables,
                self.session.player_properties().unwrap_or(&default_props),
                page,
            );
            self.ui.sync_list_from_at(list, &templates);
            // §6.2.2's footer, which is what `UpdateSelection` does after the
            // row walk: `SetState` on the panel root picks one of the three
            // stacked frames, and their `UICore_Element_hide` across those
            // states is an identity matrix, so exactly one is visible.
            //
            // Retail reaches the frames through the root's `pass_to_children`;
            // this tree has no such propagation, so the state is entered on
            // the three frames themselves and the hide bit re-resolved off it.
            // The two are the same thing for these three elements — they are
            // the only children of the root that declare the states — and
            // doing it here keeps the mechanism where its spec is.
            let sel = self.stat_selected[usize::from(page == bind::StatPage::Skill)];
            // §6.2.3: `Update` always reaches `UpdateSelection`. On a quality update every
            // page row registered for `(stat, property)` broadcasts `0x10000004` with its
            // `(m_StatType, GetStat)`, and the arm runs `UpdateSelection` for each broadcast
            // `MessageIsFromSelectedElement` accepts — the skill page on the id alone, the
            // attribute page on both words (A·R506; item RAISE2). Retail re-runs it once per
            // accepted broadcast; the footer it writes is the same each time.
            let update_selection = match refresh {
                StatRefresh::Update => true,
                StatRefresh::QualityChanged { stat, property } => bind::stat_rows(
                    self.session.sheet(),
                    &self.tables,
                    self.session.player_properties().unwrap_or(&default_props),
                    page,
                )
                .iter()
                .any(|r| match r {
                    bind::StatRow::Stat { sel: row, .. } => {
                        bind::stat_row_registered_for(&self.tables, *row, stat, property)
                            && bind::stat_message_is_from_selected(
                                page,
                                sel,
                                bind::stat_row_message(*row),
                            )
                    }
                    _ => false,
                }),
            };
            if update_selection {
                self.stat_update_selection(host, page, sel);
            }
            let props = self.session.player_properties().unwrap_or(&default_props);
            let sheet = self.session.sheet();
            // The page's texts, meters, rows and selection, written through.
            let writes = {
                let name_of = |m: &Option<ac_dat::enummapper::EnumMapper>, id: u32| {
                    m.as_ref()
                        .and_then(|m| m.name_for(id))
                        .map(|b| ac_types::cp1252::decode(b).into_owned())
                };
                let gender_fn = |id: u32| name_of(&self.ui.gender, id);
                // §3.15.10's three in-code overrides sit OUTSIDE the mapper.
                let heritage_fn = |id: u32| match id {
                    2 => Some("Gharu'ndim".to_string()),
                    5 => Some("Umbraen".to_string()),
                    13 => Some("Olthoi".to_string()),
                    _ => name_of(&self.ui.heritage, id),
                };
                let title_fn = |id: u32| self.ui.title_name(id);
                let b = bind::StatPanelBindings::new(
                    bind::SheetState {
                        sheet,
                        tables: &self.tables,
                        props,
                        name: &self.char_name,
                        throne_of_destiny: true,
                        display_title: self.session.advancement().titles.display(),
                        names: bind::SheetNames {
                            gender: &gender_fn,
                            heritage: &heritage_fn,
                            title: &title_fn,
                        },
                        icons: bind::StatIcons {
                            attributes: Some(&self.ui.attribute_icons),
                            vitals: Some(&self.ui.vital_icons),
                        },
                        // §6.2.1: `UpdatePKStatus` never reads the `CACQualities&` it
                        // is handed — it resolves the PLAYER'S OWN `ACCWeenieObject`
                        // and asks `IsPK` then `IsPKLite`. So this is the weenie
                        // bitfield, not a quality, and a client that binds it to a
                        // quality shows a stale value whenever the two diverge.
                        pk: bind::PkStatus::of(
                            self.session
                                .objects()
                                .find(|o| Some(o.gid) == self.session.player_id())
                                .map(|o| self.session.object_bitfield(o.gid.0)),
                        ),
                        fmt: &self.ui.number_format,
                        // §3.7.1 / §6.2.2.1: every printed value is a `raw = 0` read
                        // through the registry, and `GetVitaeValue` is its `_vitae`.
                        registry: self.session.enchantments(),
                    },
                    page,
                    sel,
                );
                b.writes(&self.ui.gameplay, h)
            };
            bind::held::apply(&mut self.ui.gameplay, entry, writes);
        }
    }

    /// `gmStatManagementUI::UpdateSelection`'s footer half for one page (`ui/panels.md` §6.2.2):
    /// the state ladder that picks the frame, then the selection footer's button writes.
    /// The row-state walk and the footer's texts are the bindings' writes
    /// ([`StatPanelBindings::writes`]), applied by the caller.
    fn stat_update_selection(
        &mut self,
        host: u32,
        page: bind::StatPage,
        sel: Option<bind::StatSelection>,
    ) {
        let default_props = ac_object::PropertyStore::default();
        let props = self.session.player_properties().unwrap_or(&default_props);
        let sheet = self.session.sheet();
        let (state, (raise_on, ten_on, ten_shown)) =
            bind::stat_footer(sheet, &self.tables, props, page, sel);
        let Some(h) = self.ui.gameplay.get_element(host) else {
            return;
        };
        for f in panels::statpanel::FOOTER_FRAMES {
            let Some(i) = self.ui.gameplay.find_in_subtree(h, f) else {
                continue;
            };
            self.ui.gameplay.set_state(i, state);
            let hidden = matches!(
                self.ui.gameplay.elements[i].inq_property(self.ui.hide_prop),
                Some(PropValue::Bool(true))
            );
            self.ui.gameplay.set_visible(i, !hidden);
        }
        // Both raise buttons are authored `default_state` 0xD — ghosted
        // before any code runs — and every selection footer ends by
        // setting the raise button to 1 or 0xD on an affordability test.
        // The raise-10 button is additionally `SetVisible`-toggled:
        // hidden outright in the untrained footer, shown in the trained
        // one.
        //
        // **The lookup is §6.2.2's TWO-STEP accessor, and that is board
        // defect 75's other half.** `GetFooterButton` resolves
        // `GetChildRecursive(GetChildRecursive(this, frame), childId)` —
        // the frame first, the child inside it — because the SAME child
        // ids live in more than one of the three stacked frames:
        // `0x10000246` is in both `0x10000241` (untrained / attribute) and
        // `0x10000247` (trained skill). A flat `find_in_subtree` over the
        // host returns whichever comes first in tree order, which is
        // `0x10000241`, and that is the HIDDEN one whenever a trained
        // skill is selected. So this loop used to repaint an invisible
        // button and leave the visible one at its authored ghost — which
        // is exactly the shape reported (board defect 75): right on
        // Attributes, wrong on Skills. Attributes were
        // never right by a different rule; they were right because the
        // attribute footer's frame IS the one the flat search happened to
        // find. `App::stat_footer_child` is that accessor, and the same
        // trap had already been caught once — on `--probe-ui`'s own
        // `button_box`, where it silently skipped the whole skill half of
        // the A47 raise leg.
        //
        // The press is wired (A47) and is deliberately NOT gated on this:
        // `messages-outbound.md` §3.11.6 is explicit that the affordability
        // arithmetic *"is a repaint, and the send path never consults it"*,
        // which is why the press works while the paint did not.
        for (b, on) in [
            (panels::statpanel::RAISE_BUTTON, raise_on),
            (panels::statpanel::RAISE_TEN_BUTTON, ten_on),
        ] {
            let Some(i) = self.stat_footer_child(host, b) else {
                continue;
            };
            // `UIElement_Button::SetState` — the ghosted attribute (`widgets.md`
            // §4.4.3, `panels.md` §6.29's two footer rows, item FE5).
            self.ui.gameplay.set_button_state(
                i,
                if on {
                    ac_ui::draw::BUTTON_NORMAL
                } else {
                    bind::indicator::GHOSTED
                },
            );
            if b == panels::statpanel::RAISE_TEN_BUTTON {
                self.ui.gameplay.set_visible(i, ten_shown);
            }
        }
    }

    /// `gmRadarUI::UseTime` (`ui/panels.md` §6.9.9's paint clock; §6.9.1 / §6.9.2; item
    /// DD1 stage 2): on global message 3, registered by the radar's show (`0x18`) and
    /// dropped by its hide. **The test:** the body runs when `cur_time ≥` the deadline,
    /// else returns at once. **The re-arm:** deadline := the time read at entry +
    /// `RADAR_UPDATE_INTERVAL` (0.025 s) — the overshoot dropped, and re-armed whether
    /// or not the gate passes. **The gate:** a live `PlayerDesc` and the player; then
    /// `UpdateCompassTokens`, `UpdateCoordinates`, and the radar marks its own whole
    /// box. Answers whether it marked — the paint `DrawObjects` then runs (item RD2).
    pub fn radar_use_time(&mut self) -> bool {
        let now = self.now();
        let root = self.ui.gameplay.get_element(RADAR_ELEMENT);
        // Not registered for message 3 while hidden.
        if !root.is_some_and(|r| self.ui.gameplay.is_shown(r)) {
            self.radar_next_use = None;
            return false;
        }
        #[allow(clippy::unnecessary_map_or)] // MSRV 1.80: no `is_none_or`
        if !self.radar_next_use.map_or(true, |t| now >= t) {
            return false;
        }
        self.radar_next_use = Some(now + RADAR_UPDATE_INTERVAL);
        if self.session.player_description().is_none() || self.session.player_id().is_none() {
            return false;
        }
        // Item LF5 — `ui/frontend.md` §3.6.5.3 item 6: `gmRadarUI::UseTime` tests
        // `SmartBox::player` after the `PlayerDesc` lookup — no range, compass, coordinates or
        // repaint before his create; the clock above has already stepped.
        let Some(p) = self.body_position() else {
            return false;
        };
        // §6.9.5 `gmRadarUI::UpdateCompassTokens` — the ring COUNTER-ROTATES.
        // The four N/E/S/W tokens are moved, one `MoveTo` each, to the screen
        // bearing of their own cardinal relative to the player's heading, so
        // facing south puts **S at the top**. Two things this is not: it is not
        // the blips' `convert_to_player_space` transform (the heading has its
        // own source, `CPhysicsObj::get_heading`), and it is not a repaint —
        // the whole body is skipped while the heading is bit-identical to the
        // cached one, which is why the ring moves only on a turn while the
        // blips run at every tick. A1 board defect 55.
        self.update_compass(p.frame.heading());

        // §6.9.1 the coordinate readout: the option gate, then the value.
        // Both halves answer `None` the same way — with the option off, or
        // indoors, `InqPlayerCoords` fails and every coordinate element is
        // hidden — so one `Option` carries the text AND the visibility.
        let radar_coords = self
            .session
            .player_description()
            .and_then(|d| bind::player_option_value(&d.module, bind::coords::COORDINATES_ON_RADAR))
            .unwrap_or(false)
            .then(|| bind::coords::combined_text(p.objcell.raw()))
            .flatten();
        // §6.9.1 step 6: classic_gameplay embeds classic_floatyradar, so the
        // classic HUD carries the COMBINED Text and never classic_panel's
        // two-field form — the other two ids in `COORD_FIELDS` belong to a
        // radar instance this HUD does not show, and are left alone.
        if let Some(i) = self.ui.gameplay.get_element(panels::radar::COMBINED_FIELD) {
            self.ui.gameplay.set_visible(i, radar_coords.is_some());
            if let Some(entry) = self.ui.text_props().map(|tp| tp.entry) {
                bind::held::apply(
                    &mut self.ui.gameplay,
                    entry,
                    vec![(i, bind::held::Held::Text(radar_coords))],
                );
            }
        }

        if let Some(r) = root {
            self.ui.gameplay.make_root_dirty_here(r);
        }
        true
    }

    /// The (page, row index) an element sits in, when it is inside one of the
    /// two §6.2 stat lists. The scaffold layout `0x21000045` is base-referenced
    /// by BOTH classic_attribute and classic_skill, so the tree carries two
    /// lists with the same element id and only the host subtree separates
    /// them — the same join `compose_hud` uses to sync their rows.
    pub fn stat_row_of(&self, element: usize) -> Option<(bind::StatPage, usize)> {
        for (host, page) in [
            (SUB_ATTRIBUTES, bind::StatPage::Attribute),
            (SUB_SKILLS, bind::StatPage::Skill),
        ] {
            let Some(list) = self
                .ui
                .gameplay
                .get_element(host)
                .and_then(|h| self.ui.gameplay.find_in_subtree(h, panels::statpanel::LIST))
            else {
                continue;
            };
            // §6.2.3's `SetSelection(ListBox::GetItemUnderMouse())`: the row by the hit,
            // else by geometry under the cursor when the hit is the list itself (item PN2).
            let at = (self.cursor.0 as i32, self.cursor.1 as i32);
            if let Some((_, i)) = self.ui.gameplay.list_row_of_hit(list, element, at) {
                return Some((page, i));
            }
        }
        None
    }

    /// §6.2.2's `GetFooter*` accessor, which is **a two-step lookup and not a
    /// flat one**: the frame is chosen by the panel's state, and the child is
    /// fetched inside *that* frame.
    ///
    /// > `widget = GetChildRecursive(GetChildRecursive(this, frame), childId)`
    ///
    /// This matters because the SAME child ids live in more than one of the
    /// three stacked frames — `0x10000246` is in both `0x10000241` and
    /// `0x10000247` — so a `find_in_subtree` over the host returns whichever
    /// comes first in tree order and is usually the HIDDEN one. §6.2.2 opens
    /// by warning about exactly this shape ("the same id at two scopes, which
    /// is a live trap for any client that resolves element ids globally").
    ///
    /// The frame is taken from which one is VISIBLE rather than from
    /// `m_state`, because this client enters the state on the three frames
    /// themselves (see `compose_hud`) — the two are the same thing for these
    /// three elements and §6.2.2's identity matrix guarantees exactly one.
    ///
    /// **The inner step searches the frame's CHILDREN, never the frame node
    /// itself**, and that is not a nicety: `GetFooterMeter`'s child id
    /// `0x10000247` is byte-for-byte the third FRAME's own id, so an inner
    /// search that can return its own root answers the frame — a 300-px box
    /// spanning the whole panel — instead of the ~238-px Meter inside it.
    /// [`ac_ui::tree::UiManager::find_in_subtree`] does return its root on a
    /// match, so the walk starts one level down. Retail cannot hit this either,
    /// and §6.2.2 says why in its own table: every accessor ends in a
    /// `DynamicCast` (`7 Meter` for this one), which a Frame would fail. This
    /// is the same shared-id trap as the outer step, one scope deeper.
    pub fn stat_footer_child(&self, host: u32, child: u32) -> Option<usize> {
        let h = self.ui.gameplay.get_element(host)?;
        let frame = panels::statpanel::FOOTER_FRAMES.into_iter().find_map(|f| {
            let i = self.ui.gameplay.find_in_subtree(h, f)?;
            self.ui.gameplay.elements[i].visible.then_some(i)
        })?;
        self.ui.gameplay.elements[frame]
            .children
            .iter()
            .find_map(|&c| self.ui.gameplay.find_in_subtree(c, child))
    }

    /// The drawn fill fraction of §6.2.2's footer meter under `host`, read off
    /// the COMPOSED frame rather than off the binding that produced it:
    /// `widgets.md` §4.1 clips the fill child to the value and leaves its empty
    /// siblings whole, so the clip width over the meter's width IS the fraction
    /// that reached the screen. Asking the binding instead would re-state it —
    /// and board defect 75's whole first cause was that no binding existed, so
    /// a gate that read one would have measured nothing.
    ///
    /// `None` when this footer frame carries no visible meter, which §6.2.2
    /// requires of every frame but the trained-skill one.
    pub fn stat_footer_meter_drawn(&self, host: u32) -> Option<(f32, Rect)> {
        let m = self.stat_footer_child(host, panels::statpanel::FOOTER_METER)?;
        if !self.ui.gameplay.is_shown(m) {
            return None;
        }
        let mr = self.ui.gameplay.abs_rect(m);
        if mr.w <= 0 {
            return None;
        }
        // The fill child's own items, identified by sitting inside the meter's
        // box — the engine child id 2 repeats across the HUD.
        let clip = self.last_draw.iter().find_map(|it| match it {
            ac_ui::draw::DrawItem::Image {
                element,
                rect,
                clip: Some(c),
                ..
            } if *element == ac_ui::draw::METER_FILL_CHILD
                && rect.x >= mr.x
                && rect.y >= mr.y
                && rect.x < mr.x + mr.w =>
            {
                Some(*c)
            }
            _ => None,
        })?;
        Some((clip.w as f32 / mr.w as f32, mr))
    }

    /// The (page, button element id) a click landed on, when it landed on one
    /// of the two §6.2.2 raise buttons. The two stat panels are two
    /// `gmStatManagementUI` instances over the SAME scaffold ids, so — as
    /// with the lists above — only the host subtree separates them.
    ///
    /// Walks the clicked element's own ancestors rather than searching the
    /// host for the id: a click can only have landed on a widget that is
    /// actually there, so this cannot pick the wrong frame's copy. The third
    /// word is that Button's own tree index — the receiver of the arm's
    /// `SetState` (§6.29).
    pub fn stat_raise_button_of(&self, element: usize) -> Option<(bind::StatPage, u32, usize)> {
        let mut n = Some(element);
        while let Some(k) = n {
            let id = self.ui.gameplay.elements[k].desc.element_id;
            if id == panels::statpanel::RAISE_BUTTON || id == panels::statpanel::RAISE_TEN_BUTTON {
                for (host, page) in [
                    (SUB_ATTRIBUTES, bind::StatPage::Attribute),
                    (SUB_SKILLS, bind::StatPage::Skill),
                ] {
                    if self
                        .ui
                        .gameplay
                        .get_element(host)
                        .is_some_and(|h| self.ui.gameplay.is_descendant(k, h))
                    {
                        return Some((page, id, k));
                    }
                }
                return None;
            }
            n = self.ui.gameplay.elements[k].parent;
        }
        None
    }

    /// `gmStatManagementUI::RaiseSelection` / `Raise10Selection`
    /// (`panels.md` §6.2.3's last two arms) — **the press that spends
    /// experience**, and the half A45 deliberately left unwired.
    ///
    /// §6.2.3 gives the listener exactly two conditions and ghosting is not
    /// one of them:
    ///
    /// | message | condition | effect |
    /// |---|---|---|
    /// | 1 | `idElement == 0x10000246`, `!m_bAwaitingRaise` | `RaiseSelection` |
    /// | 1 | `idElement == 0x100005EB`, `!m_bAwaitingRaise` | `Raise10Selection` |
    ///
    /// So the affordability test does **not** gate the send. That is not an
    /// omission here: `messages-outbound.md` §3.11.6 is explicit that the
    /// client's affordability arithmetic *"is a repaint, and the send path
    /// never consults it"*, which is why `raise_button_enabled` lives in the
    /// binding and not on this path.
    ///
    /// What DOES gate it is `m_bAwaitingRaise`, and that lives one layer down
    /// in [`crate::Session::send_train`] with the rest of §3.11.7 — one
    /// outstanding raise at a time PER PANEL (`panels.md` §6.2.3 "Whose latch",
    /// A·R508: `gmAttributeUI` and `gmSkillUI` each hold their own `+0x634`, tested
    /// through `this`; item RAISE3), `0x0047 TrainSkill` outside the gate, and
    /// the clear arriving as *any* of that panel's rows' quality change.
    ///
    /// An **untrained** skill (`InqSkillAdvancementClass < 2`, signed) diverts (`panels.md`
    /// §6.2.3 "The untrained divert", A·R506): Raise calls `TrainSkill` — the train box
    /// ([`App::stat_train_skill`], §3.11.4.1) — and returns; Raise-10 only releases the
    /// PlayerDesc and returns. **Neither sets the latch, writes `SetState` on either button,
    /// or sends anything** (§3.11.6 items 3–4; the box's Yes is what sends `0x0047`). Both
    /// are still dispatched only while the gate is clear (§3.11.7's listener). Returns
    /// whether the click was one of these buttons at all — a press on a ghosted button
    /// never gets here (`widgets.md` §4.4.3).
    ///
    /// **The await (`panels.md` §6.29's two footer rows, item RAISE1):** `RaiseSelection` /
    /// `Raise10Selection`'s TRAINED arms write `SetState(0xD)` on their own button right after the send,
    /// and nothing writes it back until `UpdateSelection` re-runs the selection footer —
    /// the server's answer through §6.2.3's `0x10000004` arm, or the page's `Update`
    /// ([`App::stat_panels_quality_changed`] / [`App::stat_panels_update`]). The
    /// `m_bAwaitingRaise` latch is `Session::send_train`'s.
    pub fn stat_raise_press(&mut self, element: usize) -> bool {
        let Some((page, button, button_el)) = self.stat_raise_button_of(element) else {
            return false;
        };
        let sel = self.stat_selected[usize::from(page == bind::StatPage::Skill)];
        if let Some(bind::StatSelection::Skill(skill)) = sel {
            let untrained = self
                .session
                .sheet()
                .skills
                .get(&skill)
                .is_some_and(|s| (s.training as u32) < 2);
            if untrained {
                // The skills panel's own latch (§6.2.3 "Whose latch"): an attribute
                // raise awaiting its answer does not block this.
                if !self
                    .session
                    .advancement()
                    .gate(ac_character::StatPanel::Skill)
                    .can_send(self.now())
                {
                    self.log("raise: dropped — a skill raise is awaiting its answer (§3.11.7)");
                } else if button == panels::statpanel::RAISE_BUTTON {
                    self.stat_train_skill(skill);
                } else {
                    // §6.2.3: the untrained arm only releases the PlayerDesc and returns —
                    // no `SetState`, no latch, nothing sent (item RAISE2).
                    self.log("raise-10 on an untrained skill: nothing (§3.11.6 item 4)");
                }
                return true;
            }
        }
        let action = bind::stat_raise(self.session.sheet(), &self.tables, sel, button);
        let Some(action) = action else {
            // §3.11.6's silent nothings, said out loud in the log: no
            // selection, or no record for the selected stat.
            self.log(&format!(
                "raise: nothing to send for {sel:?} (§3.11.6 — no selection, or no record)"
            ));
            return true;
        };
        let now = self.now();
        match self.session.send_train(&action, now) {
            Ok(step) => {
                self.log(&format!(
                    "-> {} {:#06X} {{ id {}, amount {} }}",
                    action.name(),
                    action.opcode(),
                    action.id(),
                    action.amount()
                ));
                let _ = self.emit(&step);
                self.raises_sent.push(action);
                // §6.29: `SetState(0xD)` on the pressed button after the send — the
                // await, held until the selection footer re-runs.
                self.ui
                    .gameplay
                    .set_button_state(button_el, bind::indicator::GHOSTED);
            }
            Err(e) => self.log(&format!("raise refused before the wire: {e}")),
        }
        true
    }

    /// `gmSkillUI::TrainSkill` (`messages-outbound.md` §3.11.4.1 items 1–2): the type-1
    /// confirmation (not modal, queue 2, no timer, the DAT's Yes / No) whose text is the
    /// image's literal with `%d` = `GetCostToRaise` (the skill's `_trained_cost`) and `%s` =
    /// `InqSkillName` (the SKILL_TABLE `_name`); the skill and the cost ride with it.
    fn stat_train_skill(&mut self, skill: u32) {
        let Some(base) = self.tables.skills.get(skill) else {
            return;
        };
        let cost = base.trained_cost;
        let name = ac_types::cp1252::decode(&base.name).into_owned();
        let text = format!("Are you sure you want to spend {cost} credits to train {name}?");
        match self.make_dialog(ac_ui::dialog::DialogRequest::confirmation(text)) {
            Ok(ctx) => {
                self.ui.fit_dialog(&mut self.dialogs, ctx);
                self.train_contexts.push((ctx, skill, cost));
                self.log(&format!("train: {name} for {cost} credits? (ctx {ctx})"));
            }
            Err(e) => self.log(&format!("train dialog: {e:?}")),
        }
    }

    /// `gmSkillUI::TrainSkillDialogCallback` (§3.11.4.1 item 3): Yes with both the skill and
    /// the cost non-zero → `0x0047 {skill, cost}` once, outside the raise gate (§3.11.7); No
    /// (or a cancel) → nothing. Answers whether `context` was a train box.
    pub fn stat_train_dialog_result(&mut self, context: u32, yes: bool) -> bool {
        let Some(i) = self.train_contexts.iter().position(|(c, ..)| *c == context) else {
            return false;
        };
        let (_, skill, cost) = self.train_contexts.remove(i);
        if yes && skill != 0 && cost != 0 {
            let action = ac_proto::train::TrainAction::TrainSkill {
                skill,
                credits: cost,
            };
            let step = self
                .session
                .send_action(&ac_proto::outbound::ActionPayload::Train(action));
            let _ = self.emit(&step);
            self.log(&format!(
                "-> {} {:#06X} {{ skill {skill}, credits {cost} }}",
                action.name(),
                action.opcode()
            ));
        }
        true
    }

    /// §6.4.1's `m_spellList` rows — the ONE list the binding draws, so a hit test and
    /// the draw walk index the same cells.
    pub fn spellbook_rows(&self) -> Vec<u32> {
        self.spellbook_list.clone()
    }

    /// The spell a click at `at` landed on, when it landed inside §6.4's
    /// `m_spellList`.
    ///
    /// This cannot go through [`App::item_cell_hit`]: that resolves a cell to
    /// an OBJECT through [`App::cell_objects`], and a spell cell has no
    /// object — its id is a spell id. The geometry is still
    /// [`ac_ui::draw::item_cell_rects`] — the one place §4.2/§4.3 cell layout
    /// lives — with the bound count taken from the same row list the binding
    /// draws.
    pub fn spellbook_cell_at(&self, element: usize, at: (i32, i32)) -> Option<u32> {
        self.spellbook_cell_hit(element, at).map(|(s, _)| s)
    }

    /// [`App::spellbook_cell_at`] with the cell's rect — a spell drag's grab offset
    /// (`panels.md` §6.4.2, item SB1).
    pub fn spellbook_cell_hit(&self, element: usize, at: (i32, i32)) -> Option<(u32, Rect)> {
        let list = {
            let mut n = Some(element);
            loop {
                let k = n?;
                if self.ui.gameplay.elements[k].desc.element_id == panels::spellbook::SPELL_LIST {
                    break k;
                }
                n = self.ui.gameplay.elements[k].parent;
            }
        };
        let chrome = *self.ui.cell_chrome.get(&panels::spellbook::SPELL_LIST)?;
        let rows = self.spellbook_rows();
        let rect = self.ui.gameplay.abs_rect(list);
        let el = &self.ui.gameplay.elements[list];
        for (i, cr) in ac_ui::draw::item_cell_rects(el, rect, chrome, rows.len()) {
            if at.0 >= cr.x && at.1 >= cr.y && at.0 < cr.x + cr.w && at.1 < cr.y + cr.h {
                return rows.get(i).copied().map(|s| (s, cr));
            }
        }
        None
    }

    /// Board defect 71 — a spellbook row selects.
    ///
    /// **Which of the HUD's three selection laws this is, and on what
    /// evidence.** It is the ITEM-CELL law (`panels.md` §6.26.3.1), the same
    /// one A1 defect 59 settled for the pack: *a second click on the selected
    /// cell does **not** deselect*. Two independent statements in `specs/`
    /// put the spellbook there and neither is an analogy:
    ///
    /// 1. §6.4 types `m_spellList` (0x10000295) as an **ItemList**,
    ///    `ref → 0x2100003D` — and §6.26.1 says 0x2100003D is *"the one
    ///    element in the DAT whose type really is `UIElement_ItemList`;
    ///    every list above reaches the class by base reference"*. So the
    ///    spellbook's rows are handled by
    ///    `UIElement_ItemList::ListenToElementMessage`, whose action-7 arm is
    ///    `SetSelectedObject(itemID, 0)` — §6.21.4 step 1, which does
    ///    *nothing at all* when the id is already selected.
    /// 2. §6.23.3's completing-surface table names the spellbook **by name**
    ///    in the row *"any ItemList cell — pack, doll grid, vendor, trade,
    ///    spellbook"*, routed to
    ///    `UIElement_ItemList::HandleTargetedUseLeftClick` — the other branch
    ///    of that same handler — and reads *"the cell's `spellID` if it has
    ///    one"*. A spellbook cell is therefore an ItemList cell carrying a
    ///    spell id, stated rather than inferred.
    ///
    /// It is **not** §6.2.3's InfoRegion toggle (defect 64): that law is a
    /// `gmStatManagementUI` method reading `UI_InfoRegion_Index` off a
    /// **ListBox** row, and §6.2.3 spells out that it is the opposite of the
    /// cell rule. It is not §6.15's effects-row toggle either, which is
    /// `gmEffectsUI::SetSelectedSpell` over a ListBox. Three widgets, three
    /// rules; nothing here unifies them and each gate asserts only its own.
    ///
    /// **What is NOT sourced, and is therefore not done:** §6.26.3.1's
    /// action-7 arm calls `SetSelectedObject(itemID, 0)` on the WORLD
    /// selection, and `specs/` does not say what a cell whose id is a
    /// `spellID` rather than an `itemID` passes there — nor what
    /// `gmSpellbookUI` reads back for its Delete button
    /// (`UI_Spellbook_DeletedSpellID`, §6.4). So this stores the selection
    /// panel-locally and leaves `ACCWeenieObject::selectedID` alone, which is
    /// the arm that invents nothing.
    ///
    /// **It runs off the 0x1C PRESS** (`panels.md` §6.4.1's row-gesture table, item U1),
    /// as retail's ItemList does, so a press that becomes a drag has already selected its
    /// spell; the list has no release arm, and a release on a spell cell does nothing.
    pub fn spellbook_cell_press(&mut self, element: usize, at: (i32, i32)) -> bool {
        let Some(spell) = self.spellbook_cell_at(element, at) else {
            return false;
        };
        // `panels.md` §6.4.1: action 7 selects (item SP1).
        self.spellbook_row_action(spell, ac_ui::input::SELECT_LEFT);
        true
    }

    /// §6.26.3.1's target-mode arm on a spell cell, off the PRESS (item MK2): the cell does
    /// NOT select — it completes, through `HandleTargetedUseLeftClick`, on its `spellID` →
    /// `ExecuteTargetModeForSpell`, *"which acts only in EXAMINE"*. It calls no
    /// `SetTargetMode`: the press's deferred leave ends the mode (`framework.md` §3.11.9).
    pub fn spellbook_cell_target_press(&mut self, element: usize, at: (i32, i32)) -> bool {
        if self.target_mode == place::TargetMode::None {
            return false;
        }
        let Some(spell) = self.spellbook_cell_at(element, at) else {
            return false;
        };
        if self.target_mode == place::TargetMode::Examine {
            self.log(&format!("examine spell {}", self.spell_name(spell)));
        } else {
            self.log(&format!(
                "a spell cell completes nothing in {:?} (§6.23.3 — \
                 ExecuteTargetModeForSpell acts only in EXAMINE)",
                self.target_mode
            ));
        }
        true
    }

    /// A spell's own name out of the M8 table, for the log.
    pub fn spell_name(&self, id: u32) -> String {
        self.spell_table
            .spell(id)
            .map(|s| s.name.clone())
            .unwrap_or_else(|| format!("spell {id}"))
    }

    /// §6.23.3's **sixth** completing surface, and the last one this client
    /// was missing: `gmFellowshipUI::ListenToElementMessage` completes a live
    /// target mode on *that fellow*.
    ///
    /// The fellow row is a per-fellow clone of §6.5's row template
    /// (0x10000281) inside the fellows ListBox 0x10000279, so the row index
    /// is the roster index — the same join [`bind::FellowshipPanelBindings`]
    /// binds its name and vitals through.
    pub fn fellow_row_at(&self, element: usize) -> Option<u32> {
        let list = self
            .ui
            .gameplay
            .get_element(SUB_FELLOWSHIP)
            .and_then(|h| {
                self.ui
                    .gameplay
                    .find_in_subtree(h, panels::fellowship::FELLOWS_LIST)
            })
            .or_else(|| {
                self.ui
                    .gameplay
                    .get_element(panels::fellowship::FELLOWS_LIST)
            })?;
        // The row by the hit, else — a press on the list BODY (a plain row's hit is its
        // ListBox, §3.12.5.1 A·R504) — the row under the cursor by geometry
        // (`GetItemUnderMouse`; item PN2).
        let at = (self.cursor.0 as i32, self.cursor.1 as i32);
        let (_, row) = self.ui.gameplay.list_row_of_hit(list, element, at)?;
        self.session
            .fellowship()
            .roster()
            .get(row)
            .map(|(id, _)| *id)
    }

    /// `gmEffectsUI::ListenToElementMessage`'s 0x1C arm (`panels.md` §6.15 "Which part of a
    /// row takes the press", A·R529; item EFFSEL1). The arm fires only when the press's SENDER
    /// is the ListBox 0x10000123 itself — the hit, since `UIElement::MouseDown` broadcasts from
    /// the pressed element and a Text never forwards — and only on action **7**: a row child
    /// that takes the press (the name Text while truncated, `framework.md` §3.19.9) or the
    /// scrollbar selects nothing, and a double-click's second press (10) is dropped, so it
    /// toggles once. `SetSelectedSpell(GetItemUnderMouse)`: the row BY GEOMETRY; no row (below
    /// the last, an empty list) → spell 0, the current spell again → 0, else its spell; then
    /// `UpdateSelection`. The list authors no `click_select`, so this is its only select.
    /// Answers whether the press was an effects list's.
    pub fn effects_list_press(&mut self, element: usize, action: u32) -> bool {
        for (w, pid) in [
            panels::effects::PANEL_ID_BENEFICIAL,
            panels::effects::PANEL_ID_HARMFUL,
        ]
        .into_iter()
        .enumerate()
        {
            let Some(r) = self.ui.panel_tab(pid) else {
                continue;
            };
            let Some(list) = self.ui.gameplay.find_in_subtree(r, panels::effects::LIST) else {
                continue;
            };
            if element != list {
                continue;
            }
            if action == input::SELECT_LEFT {
                let at = (self.cursor.0 as i32, self.cursor.1 as i32);
                let under = self
                    .ui
                    .gameplay
                    .list_item_at(list, at)
                    .and_then(|(_, i)| self.effects_rows[w].get(i).copied());
                self.effects_selected[w] = under.filter(|&id| self.effects_selected[w] != Some(id));
                self.effects_update_selection(w);
            }
            return true;
        }
        false
    }

    /// A key / button fired an input action: `DoVisibilityToggleAction`
    /// (`framework.md` §3.16.3) over the DAT's own registry — an action no
    /// element registered for is logged, never guessed at. Each flipped
    /// window root persists its visibility (§5.3.3).
    pub fn toggle_action(&mut self, action: u32) {
        if self.ui.toggles.targets(action).is_empty() {
            let name = self.action_name(action);
            self.log(&format!("{name}: no element registered for this action"));
            return;
        }
        let flips = self.ui.toggle(action);
        for f in flips {
            if self
                .ui
                .input
                .window_id_of(&self.ui.gameplay, f.element)
                .is_some()
            {
                self.record_placement(f.element);
            }
        }
        self.after_ui_change();
    }

    /// `gmGameplayOptionsUI::ListenToElementMessage` (`panels.md` §6.10.1) — the
    /// five buttons of the Options › Gameplay Options page that author no
    /// `UICore_Button_click_action`. Not being action-less is not what makes a
    /// button work: the status toolbar's own logout button authors none either
    /// and has always worked, through this same element-message-1 shape.
    pub fn gameplay_option_button(&mut self, b: panels::options::GameplayButton) {
        use panels::options::GameplayButton as G;
        match b {
            // Shares §6.19's dialog with the toolbar's logout button — that
            // notice has exactly three senders image-wide — but with the quit
            // flag CLEAR and the `ID_Client_EndCharacterSessionConfirm` prompt.
            G::ExitToCharacterSelection => self.end_character_session(),
            // A synthetic EXITGAME key action on the global-1 channel: neither a
            // new global id nor a `ClientSystem` call, and **no dialog**.
            G::ExitGame => self.broadcast_global(1, EXITGAME_ACTION),
            G::UseMouseTurningSettings => self.broadcast_global(0xC, 0),
            // Both arms `ShellExecuteA("open", …)` the SAME Turbine support
            // ticket URL and differ only in their failure text. The button, the
            // handler and the two texts are faithful; the TARGET is a deliberate
            // divergence — **ADR 0005 D1**, dead external endpoints are not
            // reproduced — so it stays a placeholder whether or not the literal
            // is ever recovered. This is not "the spec does not say" any more.
            G::SupportUrl { abuse } => self.log(match abuse {
                true => "Report Abuse: retail opens the Turbine support ticket URL; the target is a placeholder (ADR 0005 D1), so nothing opens",
                false => "Urgent Assistance: retail opens the Turbine support ticket URL; the target is a placeholder (ADR 0005 D1), so nothing opens",
            }),
            // Unreachable: `gameplay_class_handler` answers None for the two
            // rows that author a click action, because retail's ladder has no
            // case for them either.
            G::ClickAction(a) => self.log(&format!(
                "gameplay options: element with click action {a:#x} reached the class handler — it should have been answered by HandleButtonClick"
            )),
        }
    }

    /// The docked region's own clicks — what is left of them once
    /// `widgets.md` §4.4.1 owns the tab row: the paperdoll "Slots" checkbox,
    /// a §4.4 boolean button whose click toggles `highlighted` (state 6 ↔ 1)
    /// and swaps the doll for the armour grid. Returns true when it consumed
    /// the click, so object selection does not also fire.
    pub fn hud_click(&mut self) -> bool {
        if self.gfx.is_none() || self.ui.shown_tab_id() != Some(TAB_INVENTORY) {
            return false;
        }
        // The HUD is composed 1:1 at the window's size (§3.6): the cursor's
        // window pixel IS the display pixel.
        let canvas = (self.cursor.0 as i32, self.cursor.1 as i32);
        if self.ui.hit(panels::paperdoll::SLOTS_CHECKBOX, canvas) {
            self.slots_shown = !self.slots_shown;
            self.ui.set_slots(self.slots_shown);
            return true;
        }
        false
    }

    /// The chat-entry element of one window (`panels.md` §6.8's
    /// `m_chatEntry`), resolved inside that window's own subtree — the four
    /// floaty windows share every id with the docked one, so the WINDOW is
    /// what tells them apart.
    pub fn chat_entry_of(&self, wid: u32) -> Option<usize> {
        let w = self.ui.window(wid)?;
        self.ui.gameplay.find_in_subtree(w, panels::chat::ENTRY)
    }

    /// `ChatInterface::ActivateChatEntry` @0xF2F90 (§5.4.6): `Activate` (+0xFC), then
    /// `TakeFocus` (+0x104), and `SendNotice_ToggleChatEntry(true)` — the order
    /// `framework.md` §3.14.1.1 item 2 states (slots corrected by A·R509).
    pub fn activate_chat_entry(&mut self, wid: u32) {
        self.chat_window = wid;
        self.chat_entry_write();
        // The entry's `Activate` delegates to the gameplay root's: an open talk-focus list
        // closes (unless the cursor rests on its menu, `widgets.md` §4.9.2 item 2) and the
        // root's remembered focus is restored, before the entry takes it (item POP2).
        self.activate_root(crate::play::talkfocus::ActiveRoot::Gameplay);
        self.typing = true;
        if let Some(e) = self.chat_entry_of(wid) {
            self.keyboard_focus_to_ui(e);
        }
    }

    /// The keyboard moves from the command interpreter to a UI element —
    /// `CommandInterpreter::LoseKeyboardFocus` (`movement.md` §3.7.3): *"focus
    /// moving to a chat box or the UI drops the charge"* — `FinishJump`, no
    /// `Jump` sent — then `TakeFocus`. Every focus taker goes through here.
    /// `TakeFocus` writes the root's `m_pFocusElement` and the manager's only while the
    /// root is ACTIVE (`widgets.md` §4.5.4 item 9 step 1): with the talk-focus popup the
    /// active root, the gameplay root keeps it for its next `Activate` (item POP1).
    pub fn keyboard_focus_to_ui(&mut self, e: usize) {
        self.cancel_jump_charge("jump charge dropped: keyboard focus left the world");
        if crate::play::rootactivation::take_focus(
            self,
            crate::play::talkfocus::ActiveRoot::Gameplay,
            e,
        ) {
            self.ui.gameplay.set_focus(Some(e));
        }
    }

    pub fn deactivate_chat_entry(&mut self) {
        self.typing = false;
        self.set_entry_selected(false);
        self.chat_window = MAIN_CHAT_WINDOW_ID;
        self.chat_entry_write();
        self.ui.gameplay.set_focus(None);
    }

    /// `ChatInterface::OnAction`'s `EnterChatMode` (0x10000023) arm — the
    /// action bound to bare **Enter** in the `ChatCommands` input map
    /// (§5.4.6). Because `gmMainChatUI::PostInit` is the map's ONLY
    /// registration in the whole client, this reaches the MAIN chat window
    /// and nothing else, *whatever is focused* — which is exactly the retail
    /// behaviour reported and the reason the four floaties need a click
    /// into their own field first.
    pub fn enter_chat_mode(&mut self) {
        self.activate_chat_entry(MAIN_CHAT_WINDOW_ID);
        // `ui/chat.md` §1.1: then `SelectAll` on the entry — an existing draft is
        // selected so typing replaces it.
        self.set_entry_selected(true);
    }

    /// `ChatInterface::OnToggleChatEntry` @0xF3B30 — the `ToggleChatEntry`
    /// action, bound to **Tab** in its own one-action input map, and
    /// registered by the same single `PostInit`. It focuses/defocuses the
    /// main window's entry (§5.4.5).
    pub fn toggle_chat_entry(&mut self) {
        if self.typing {
            self.deactivate_chat_entry();
        } else {
            self.activate_chat_entry(MAIN_CHAT_WINDOW_ID);
        }
    }

    /// The floaties' ONLY road in (§5.4.6): `UIElementManager::ActionHandler`
    /// sends an action to `m_focusElement` if set, else `m_activeElement` —
    /// and a floaty chat window is neither until it is clicked. So a press
    /// that lands on (or under) a chat window's entry focuses that window's
    /// entry, and every keystroke and the Enter that sends the line then go
    /// to THAT window instead of the main one.
    pub fn chat_entry_press(&mut self, element: usize) -> bool {
        let Some(w) = self.window_root_of(element) else {
            return false;
        };
        let wid = match self.ui.input.window_id_of(&self.ui.gameplay, w) {
            Some(v) => v,
            None => return false,
        };
        if wid != MAIN_CHAT_WINDOW_ID && !CHAT_WINDOW_IDS.contains(&wid) {
            return false;
        }
        let Some(entry) = self.chat_entry_of(wid) else {
            return false;
        };
        if !self.ui.gameplay.is_descendant(element, entry) {
            return false;
        }
        self.activate_chat_entry(wid);
        true
    }

    /// `--place WID:X,Y,WxH` — the A11 acceptance harness. It drives exactly the
    /// path a user's drag drives (`resize_to` / `move_to` / `record_placement`),
    /// forces `SaveToServer` the way log-off does, and quits. Nothing here is a
    /// shortcut around the save: if the box does not come back on the next login,
    /// the save is broken.
    pub fn run_place_if_due(&mut self) {
        let Some((wid, want)) = self.args.place else {
            return;
        };
        if !self.placements_loaded {
            return;
        }
        match self.ui.window(wid) {
            None => println!("--place: no window {wid} on the tree"),
            Some(w) => {
                let got = self.resize_window(w, want.w, want.h);
                self.ui.gameplay.move_to(w, want.x, want.y);
                self.record_placement(w);
                let now = self.ui.gameplay.elements[w].rect;
                println!(
                    "--place: window {wid} -> ({},{}) {}x{} (asked for {}x{})",
                    now.x, now.y, got.w, got.h, want.w, want.h
                );
            }
        }
        self.save_module(true);
        self.quit = true;
    }
}

/// `rect` clipped to a `w × h` display; `None` when nothing of it is inside.
pub fn clip_to_display(rect: Rect, w: u32, h: u32) -> Option<Rect> {
    let x0 = rect.x.max(0);
    let y0 = rect.y.max(0);
    let x1 = (rect.x + rect.w).min(w as i32);
    let y1 = (rect.y + rect.h).min(h as i32);
    (x1 > x0 && y1 > y0).then_some(Rect {
        x: x0,
        y: y0,
        w: x1 - x0,
        h: y1 - y0,
    })
}

/// The pixels of `r` (already inside the display) out of a `w × h` RGBA
/// frame, row-major, `r.w × r.h × 4` bytes.
pub fn region_of(frame: &[u8], w: u32, h: u32, r: Rect) -> Option<Vec<u8>> {
    let r = clip_to_display(r, w, h)?;
    let mut out = Vec::with_capacity((r.w * r.h * 4) as usize);
    for yy in 0..r.h as u32 {
        let start = (((r.y as u32 + yy) * w + r.x as u32) * 4) as usize;
        out.extend_from_slice(&frame[start..start + (r.w as u32 * 4) as usize]);
    }
    Some(out)
}

/// Write a region's pixels back into a `w`-wide RGBA frame at `r`.
pub fn write_region(frame: &mut [u8], w: u32, r: Rect, px: &[u8]) {
    for yy in 0..r.h as u32 {
        let start = (((r.y as u32 + yy) * w + r.x as u32) * 4) as usize;
        let row = (yy * r.w as u32 * 4) as usize;
        frame[start..start + (r.w as u32 * 4) as usize]
            .copy_from_slice(&px[row..row + (r.w as u32 * 4) as usize]);
    }
}

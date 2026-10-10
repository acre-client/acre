//! Panel identities and per-panel element contracts — `specs/ui/panels.md`.
//!
//! Each panel is named by its §3 UILAYOUT mapper row (enum, layout DID,
//! retail name), its §4 root widget type, and the §6 element ids its game
//! class fetches. The tables here are the spec's, transcribed; a panel
//! module grows here when its client-lane item lands (C12.2+), and the
//! screenshot gate asserts every fetched id resolves in the built tree.

use crate::resolve::LayoutSet;
use crate::tree::{UiError, UiManager};

/// One §3 mapper row + the §6 root widget type.
pub struct PanelDef {
    /// Retail's own layout name (§3).
    pub name: &'static str,
    /// The UILAYOUT mapper enum (`didmapper.md` map 5).
    pub layout_enum: u32,
    /// The layout DID the mapper row names.
    pub layout: u32,
    /// The root element id.
    pub root: u32,
    /// The root's registered game widget type (§4).
    pub game_type: u32,
}

/// §4: every game widget type id (the 84 Register bodies, plus nothing —
/// 0x1000000B and 0x10000055 have no registration in either build). A
/// client must register them all before instantiating panel trees: half
/// the interface reaches other panels' roots by base reference, so a
/// single panel's tree can pull in many game types.
pub const GAME_WIDGET_TYPES: &[u32] = &[
    // 0x10000001..=0x1000000A (indicators, toolbar, panel, vitals, ...)
    0x1000_0001,
    0x1000_0002,
    0x1000_0003,
    0x1000_0004,
    0x1000_0005,
    0x1000_0006,
    0x1000_0007,
    0x1000_0008,
    0x1000_0009,
    0x1000_000A,
    // 0x1000000C..=0x10000054 (0x0B has no Register body)
    0x1000_000C,
    0x1000_000D,
    0x1000_000E,
    0x1000_000F,
    0x1000_0010,
    0x1000_0011,
    0x1000_0012,
    0x1000_0013,
    0x1000_0014,
    0x1000_0015,
    0x1000_0016,
    0x1000_0017,
    0x1000_0018,
    0x1000_0019,
    0x1000_001A,
    0x1000_001B,
    0x1000_001C,
    0x1000_001D,
    0x1000_001E,
    0x1000_001F,
    0x1000_0020,
    0x1000_0021,
    0x1000_0022,
    0x1000_0023,
    0x1000_0024,
    0x1000_0025,
    0x1000_0026,
    0x1000_0027,
    0x1000_0028,
    0x1000_0029,
    0x1000_002A,
    0x1000_002B,
    0x1000_002C,
    0x1000_002D,
    0x1000_002E,
    0x1000_002F,
    0x1000_0030,
    0x1000_0031,
    0x1000_0032,
    0x1000_0033,
    0x1000_0034,
    0x1000_0035,
    0x1000_0036,
    0x1000_0037,
    0x1000_0038,
    0x1000_0039,
    0x1000_003A,
    0x1000_003B,
    0x1000_003C,
    0x1000_003D,
    0x1000_003E,
    0x1000_003F,
    0x1000_0040,
    0x1000_0041,
    0x1000_0042,
    0x1000_0043,
    0x1000_0044,
    0x1000_0045,
    0x1000_0046,
    0x1000_0047,
    0x1000_0048,
    0x1000_0049,
    0x1000_004A,
    0x1000_004B,
    0x1000_004C,
    0x1000_004D,
    0x1000_004E,
    0x1000_004F,
    0x1000_0050,
    0x1000_0051,
    0x1000_0052,
    0x1000_0053,
    0x1000_0054,
    // 0x10000056 (floaty side vitals; 0x55 unregistered)
    0x1000_0056,
];

/// Register the whole §4 game table (as containers — behaviour is the
/// per-panel modules') on top of the engine registrations.
pub fn register_game_widgets(mgr: &mut UiManager) {
    for &t in GAME_WIDGET_TYPES {
        mgr.register_game_container(t);
    }
    // `widgets.md` §4.10: `UIOption_Slider` (0x10000037) IS a `UIElement_Scrollbar`
    // — the `UIOption` mixin over the engine bar — so it takes the §4.8 input and
    // draw paths, not a container's.
    mgr.register(0x1000_0037, |_| crate::tree::Widget::Scrollbar);
    // `widgets.md` §4.5: `UIOption_ActionKeyMap` (0x10000034)'s constructor calls
    // `UIElement_Text`'s — the keyboard panel's binding row IS a Text (its own text is the
    // action's name, `panels.md` §6.33.1; item KB1).
    mgr.register(0x1000_0034, |_| crate::tree::Widget::Text);
}

/// Build a panel's tree: engine + game registrations assumed done.
pub fn build(mgr: &mut UiManager, set: &LayoutSet, def: &PanelDef) -> Result<usize, UiError> {
    mgr.create_root_by_did(set, def.layout, def.root)
}

/// Assert every §6-fetched element id resolves in the built manager —
/// the structural half of a panel's gate.
pub fn require(mgr: &UiManager, ids: &[u32]) -> Result<(), String> {
    for &id in ids {
        if mgr.get_element(id).is_none() {
            return Err(format!(
                "panel element 0x{id:08X} did not resolve (panels.md §6)"
            ));
        }
    }
    Ok(())
}

/// §6.1 classic_vitals — root gmVitalsUI; binding: the M9 vitals.
pub mod vitals {
    use super::PanelDef;

    pub const DEF: PanelDef = PanelDef {
        name: "classic_vitals",
        layout_enum: 0x1000_0015,
        layout: 0x2100_0014,
        root: 0x1000_00E5,
        game_type: 0x1000_0009,
    };
    pub const HEALTH_METER: u32 = 0x1000_00E6;
    pub const STAMINA_METER: u32 = 0x1000_00EC;
    pub const MANA_METER: u32 = 0x1000_00EE;
    pub const HEALTH_LABEL: u32 = 0x1000_00EB;
    pub const STAMINA_LABEL: u32 = 0x1000_00ED;
    pub const MANA_LABEL: u32 = 0x1000_00EF;
    /// The ids `gmVitalsUI` fetches (§6.1) — the gate's require list.
    pub const FETCHED: &[u32] = &[
        HEALTH_METER,
        STAMINA_METER,
        MANA_METER,
        HEALTH_LABEL,
        STAMINA_LABEL,
        MANA_LABEL,
    ];
}

/// §6.2 classic_characterinfo — root gmCharacterInfoUI; binding: the M9
/// character sheet (the Update* family fills the info host).
pub mod charinfo {
    use super::PanelDef;

    pub const DEF: PanelDef = PanelDef {
        name: "classic_characterinfo",
        layout_enum: 0x1000_001B,
        layout: 0x2100_001A,
        root: 0x1000_011B,
        game_type: 0x1000_001A,
    };
    /// The info host Text the Update* family writes.
    pub const INFO_HOST: u32 = 0x1000_011D;
    pub const FETCHED: &[u32] = &[INFO_HOST];
}

/// §6.2 classic_attribute / classic_skill — the `gmStatManagementUI`
/// scaffold (shared layout 0x21000045, reached by base reference).
/// Binding: the M9 sheet + advancement state; list rows BY STAT ID.
pub mod statpanel {
    use super::PanelDef;

    pub const ATTRIBUTE: PanelDef = PanelDef {
        name: "classic_attribute",
        layout_enum: 0x1000_002D,
        layout: 0x2100_002C,
        root: 0x1000_0225,
        game_type: 0x1000_002A,
    };
    pub const SKILL: PanelDef = PanelDef {
        name: "classic_skill",
        layout_enum: 0x1000_002E,
        layout: 0x2100_002D,
        root: 0x1000_022E,
        game_type: 0x1000_002B,
    };
    // Header (character.md §3.6's block).
    pub const NAME_TEXT: u32 = 0x1000_0231;
    pub const HERITAGE_TEXT: u32 = 0x1000_0232;
    pub const PK_STATUS_TEXT: u32 = 0x1000_0233;
    pub const LEVEL_TEXT: u32 = 0x1000_023B;
    pub const TOTAL_XP_TEXT: u32 = 0x1000_0235;
    pub const XP_TO_LEVEL_TEXT: u32 = 0x1000_0238;
    pub const XP_METER: u32 = 0x1000_0236;
    pub const LUMINANCE_LABEL: u32 = 0x1000_05C5;
    pub const LUMINANCE_TEXT: u32 = 0x1000_05C6;
    /// The attribute/skill list.
    pub const LIST: u32 = 0x1000_023D;
    /// The list's `UICore_ListBox_entry_templates` (§4.3) — FIVE pairs, all
    /// in the shared scaffold layout 0x21000045:
    ///
    /// | index | element | what |
    /// |---|---|---|
    /// | 0 | 0x10000248 | `widgets.md` §4.6's stat row (icon / label / value) |
    /// | 1 | 0x10000249 | section header 1 |
    /// | 2 | 0x1000024A | section header 2 |
    /// | 3 | 0x1000024B | section header 3 |
    /// | 4 | 0x1000024C | section header 4 |
    ///
    /// `types/character.md` §3.8: `RebuildSkillList` "first inserts four
    /// section headers **from the list box's template list**". Each header
    /// template carries its own band art AND its own `UICore_Text_entry`
    /// (a STRING_TABLE 0x23000001 id-pair), so the four section names come
    /// out of the DAT — a client that clones template 0 for every row has
    /// to invent them.
    pub const ROW_TEMPLATE_STAT: usize = 0;
    /// The stat row template's own root element id (the clone's root — what
    /// §4.3's selection re-styling enters a state on).
    pub const ROW_TEMPLATE_ROOT: u32 = 0x1000_0248;
    pub const HEADER_TEMPLATES: [usize; 4] = [1, 2, 3, 4];
    /// The §4.6 row's three fixed children (the same ids every InfoRegion
    /// row carries — read under the row's [`crate::binding::Scope`]).
    pub const ROW_ICON: u32 = 0x1000_0129;
    pub const ROW_LABEL: u32 = 0x1000_012A;
    pub const ROW_VALUE: u32 = 0x1000_012B;
    /// §4.3's selection re-styling on the stat row template: state 6 carries
    /// the selection highlight (media 0x06000F93). **The list authors
    /// neither `item_normal_state` nor `item_selected_state`**, so the states
    /// do not come from the list at all — `panels.md` §6.2.2's
    /// `UpdateSelection` walks `m_rgTokens` and sets them by hand.
    ///
    /// [CORRECTED by A·R54. This used to say "an unselected row is left in
    /// its authored default", a [DERIVED] reading off a retail shot showing
    /// no band. The walk sets **`SetState(1)`** on every unselected row, which
    /// is `effects::ROW_STATE_NORMAL` on the same §4.6 template — so the
    /// number is sourced, and it happens to draw the same nothing.]
    pub const ROW_STATE_SELECTED: u32 = 6;
    pub const ROW_STATE_UNSELECTED: u32 = 1;
    /// The three footer frames stacked on the same box at the panel's
    /// bottom, and the scaffold root states that pick between them
    /// (`0x1000022F`'s own `default_state` is the first). Each is a clone of
    /// footer template `0x1000024D` and shows/hides by `UICore_Element_hide`
    /// under these three states.
    pub const FOOTER_FRAMES: [u32; 3] = [0x1000_0240, 0x1000_0241, 0x1000_0247];
    pub const SCAFFOLD_STATES: [u32; 3] = [0x1000_0011, 0x1000_0012, 0x1000_0013];
    /// The scaffold root itself (`gmStatManagementUI`, shared by both
    /// panels through their base references).
    pub const SCAFFOLD_ROOT: u32 = 0x1000_022F;
    // The XP-spend footer (§6.2).
    pub const FOOTER_TITLE: u32 = 0x1000_024E;
    pub const FOOTER_LINES: [u32; 4] = [0x1000_0242, 0x1000_0243, 0x1000_0244, 0x1000_0245];
    pub const RAISE_BUTTON: u32 = 0x1000_0246;
    pub const RAISE_TEN_BUTTON: u32 = 0x1000_05EB;
    pub const FOOTER_METER: u32 = 0x1000_0247;

    /// The ids both panels fetch through the scaffold — the gates' require
    /// list (per panel; both resolve the same scaffold ids).
    pub const FETCHED: &[u32] = &[
        NAME_TEXT,
        HERITAGE_TEXT,
        PK_STATUS_TEXT,
        LEVEL_TEXT,
        TOTAL_XP_TEXT,
        XP_TO_LEVEL_TEXT,
        XP_METER,
        LUMINANCE_LABEL,
        LUMINANCE_TEXT,
        LIST,
        FOOTER_TITLE,
        RAISE_BUTTON,
        RAISE_TEN_BUTTON,
        FOOTER_METER,
    ];
}

/// §6.3 classic_inventory — the composite: title + three sub-panels by
/// base reference. Binding: the M6 container/wield model.
pub mod inventory {
    use super::PanelDef;

    pub const DEF: PanelDef = PanelDef {
        name: "classic_inventory",
        layout_enum: 0x1000_0024,
        layout: 0x2100_0023,
        root: 0x1000_01CC,
        game_type: 0x1000_0023,
    };
    pub const TITLE: u32 = 0x1000_01D3;
    /// The three sub-panel hosts (base refs -> paperdoll/backpack/3ditems).
    pub const PAPERDOLL_HOST: u32 = 0x1000_01CD;
    pub const BACKPACK_HOST: u32 = 0x1000_01CE;
    pub const ITEMS3D_HOST: u32 = 0x1000_01CF;
    /// classic_3ditems (m_3DItemsUI): the "Contents of <container>" caption
    /// (Text, code-set — no `UICore_Text_entry` in the DAT) over the WIDE
    /// loose-item grid — an ItemList of 6 `max_columns`, `horizontal`
    /// (row-major), `FixedListSize` 102, standard 32×32 cells (ItemSlot
    /// 0x1000033A) with its own scrollbar 0x100001C7. This IS retail's
    /// multi-column pack view inside the inventory panel (the docked backpack
    /// column beside it holds only the pack + container slots).
    pub const CONTENTS_TITLE: u32 = 0x1000_01C5;
    pub const CONTENTS_LIST: u32 = 0x1000_01C6;
    pub const FETCHED: &[u32] = &[TITLE, PAPERDOLL_HOST, BACKPACK_HOST, ITEMS3D_HOST];
}

/// §6.3 classic_backpack — burden + the two item lists.
pub mod backpack {
    use super::PanelDef;

    pub const DEF: PanelDef = PanelDef {
        name: "classic_backpack",
        layout_enum: 0x1000_0023,
        layout: 0x2100_0022,
        root: 0x1000_01C8,
        game_type: 0x1000_0022,
    };
    pub const BURDEN_TEXT: u32 = 0x1000_01D8;
    pub const BURDEN_METER: u32 = 0x1000_01D9;
    /// The main pack view (UIElement_ItemList, ref -> 0x2100003D).
    pub const TOP_CONTAINER: u32 = 0x1000_01C9;
    /// The pack-slot list (UIElement_ItemList).
    pub const CONTAINER_LIST: u32 = 0x1000_01CA;
    pub const FETCHED: &[u32] = &[BURDEN_TEXT, BURDEN_METER, TOP_CONTAINER, CONTAINER_LIST];

    /// §6.26.1's `childList` link, as a table because it is a RUNTIME store
    /// and not a DAT property: `gmInventoryUI::RecvNotice_PlayerDescReceived`
    /// points **both** the top-container cell and the container column at
    /// `gm3DItemsUI::m_itemList`, and those two stores are the only ones the
    /// inventory window makes. A container list with a `childList` is what
    /// makes one click open a pack (§6.26.3.1); before the player description
    /// arrives retail's lists have no child at all, so the click is inert.
    pub const CHILD_LIST: &[(u32, u32)] = &[
        (TOP_CONTAINER, super::inventory::CONTENTS_LIST),
        (CONTAINER_LIST, super::inventory::CONTENTS_LIST),
    ];

    /// The child grid a container list feeds, if any (§6.26.1).
    pub fn child_list(list: u32) -> Option<u32> {
        CHILD_LIST.iter().find(|(l, _)| *l == list).map(|(_, c)| *c)
    }
}

/// `gmExternalContainerUI` (`panels.md` §6.26) — the ground-container window: the SAME
/// three-list rig as the inventory's, a child of the env window `0x100005FD` (item LT1).
pub mod external {
    /// The window's root in the gameplay tree (widget type `0x1000000D`).
    pub const ROOT: u32 = 0x1000_005D;
    /// `m_topContainer` — one cell, the ground object itself.
    pub const TOP_CONTAINER: u32 = 0x1000_0064;
    /// `m_containerList` — the ground object's contained containers.
    pub const CONTAINER_LIST: u32 = 0x1000_0067;
    /// `m_itemList` — the contents grid.
    pub const ITEM_LIST: u32 = 0x1000_006A;

    /// §6.26.1: `gmExternalContainerUI::PostInit` points both the top cell's and the
    /// column's `childList` at the grid.
    pub const CHILD_LIST: &[(u32, u32)] =
        &[(TOP_CONTAINER, ITEM_LIST), (CONTAINER_LIST, ITEM_LIST)];

    /// The child grid a container list feeds, if any (§6.26.1).
    pub fn child_list(list: u32) -> Option<u32> {
        CHILD_LIST.iter().find(|(l, _)| *l == list).map(|(_, c)| *c)
    }
}

/// `gmSalvageUI` (`panels.md` §6.34, item SV1) — `classic_salvage` `0x2100000C`, class
/// `0x10000011`: the env window's child `0x1000005E` (PanelID 19), a reference to
/// (`0x2100000C`, `0x10000073`) re-laid to the 600-wide env slot.
pub mod salvage {
    /// The panel's root in the gameplay tree — the env child that references the layout
    /// (the base-referenced root takes its referencing element's id).
    pub const ROOT: u32 = 0x1000_005E;
    /// The layout's own root, authored `(0, 0, 800, 110)`.
    pub const LAYOUT_ROOT: u32 = 0x1000_0073;
    /// The warning text, *"WARNING: Items in this panel will be destroyed!"*.
    pub const WARNING: u32 = 0x1000_0077;
    /// `m_salvageList` — the one-row `UIElement_ItemList`.
    pub const LIST: u32 = 0x1000_0074;
    /// The list's horizontal scrollbar (`UICore_Scrollable_horizontal_scrollbar`).
    pub const SCROLLBAR: u32 = 0x1000_0075;
    /// `m_salvageButton` — *Salvage*.
    pub const SALVAGE_BUTTON: u32 = 0x1000_0076;
    /// The close button (message 1 → `SetVisible(0)`).
    pub const CLOSE_BUTTON: u32 = 0x1000_0078;
}

/// §6.36 / `ui/slumlord.md` §2 — `classic_slumlord` `0x2100000E`, `gmSlumlordUI` (item HP1):
/// the env child `0x10000060` (PanelID 21) of `classic_floatyenvpanel`, the same 600 × 110
/// slot the vendor / trade / external-container / salvage children share.
pub mod slumlord {
    /// The panel's root in the gameplay tree — the env child that references the layout
    /// (the layout's own root `0x1000008C` takes this id).
    pub const ROOT: u32 = 0x1000_0060;
    /// The strip behind the tabs.
    pub const TAB_STRIP: u32 = 0x1000_008D;
    /// The *Buy* tab.
    pub const TAB_BUY: u32 = 0x1000_008E;
    /// The *Maintenance* tab.
    pub const TAB_RENT: u32 = 0x1000_008F;
    /// The Buy page (op 1 while visible).
    pub const PAGE_BUY: u32 = 0x1000_0090;
    /// The purchase requirements Text.
    pub const BUY_REQUIREMENTS: u32 = 0x1000_0091;
    /// The Buy page's owner Text.
    pub const BUY_OWNER: u32 = 0x1000_0093;
    /// The *Buy* button.
    pub const BUY_BUTTON: u32 = 0x1000_0094;
    /// The Buy item list (one row).
    pub const BUY_LIST: u32 = 0x1000_0095;
    /// The Maintenance page (op 2 while visible).
    pub const PAGE_RENT: u32 = 0x1000_0097;
    /// The maintenance requirements Text.
    pub const RENT_REQUIREMENTS: u32 = 0x1000_0098;
    /// The Maintenance page's owner Text.
    pub const RENT_OWNER: u32 = 0x1000_009A;
    /// The *Maintenance* button.
    pub const RENT_BUTTON: u32 = 0x1000_009B;
    /// The Maintenance item list (one row).
    pub const RENT_LIST: u32 = 0x1000_009C;
    /// The close button (message 1 → `SetVisible(0)`).
    pub const CLOSE_BUTTON: u32 = 0x1000_009E;
}

/// §6.3 classic_paperdoll — the 3D doll + 24 equipment slots (each a base
/// ref to the shared slot template 0x100001E4).
pub mod paperdoll {
    use super::PanelDef;

    pub const DEF: PanelDef = PanelDef {
        name: "classic_paperdoll",
        layout_enum: 0x1000_0025,
        layout: 0x2100_0024,
        root: 0x1000_01D4,
        game_type: 0x1000_0024,
    };
    /// The 3D doll viewport (0xD) — the whole 224×214 paperdoll region; the
    /// slot cells sit over it (`widgets.md` §4.7).
    pub const DOLL_VIEWPORT: u32 = 0x1000_01D5;
    /// The doll's drag mask — the figure's 100 × 214 hit area over the viewport, and
    /// the element `panels.md` §6.28's colour-keyed click map is sampled against. Its
    /// press selects the worn piece under the cursor; with a target mode live it
    /// completes on **`GetPlayerID()`** (§6.23.3's fifth surface), but only when the
    /// pick hit a region.
    pub const DOLL_BODY: u32 = 0x1000_01D6;
    /// The figure's drop badge (`panels.md` §6.28.7): 32 × 32 at (33, 68), driven through
    /// `UIElement::SetState` — `0x10000040` accept, `0x10000041` reject, `0x1000003F` rest.
    pub const DOLL_DROP_BADGE: u32 = 0x1000_046D;
    /// The "Slots" checkbox (0x100005BE): toggles the nine ARMOR coverage
    /// slots below. Retail shows it unchecked with those slots hidden.
    pub const SLOTS_CHECKBOX: u32 = 0x1000_05BE;
    pub const NECK: u32 = 0x1000_01DA;
    pub const WRIST_LEFT: u32 = 0x1000_01DB;
    pub const WRIST_RIGHT: u32 = 0x1000_01DD;
    pub const RING_LEFT: u32 = 0x1000_01DC;
    pub const RING_RIGHT: u32 = 0x1000_01DE;
    pub const WEAPON: u32 = 0x1000_01DF;
    pub const AMMO: u32 = 0x1000_01E0;
    pub const SHIELD: u32 = 0x1000_01E1;
    pub const SHIRT: u32 = 0x1000_01E2;
    pub const PANTS: u32 = 0x1000_01E3;
    pub const TRINKET: u32 = 0x1000_058E;
    pub const CLOAK: u32 = 0x1000_05E9;
    pub const SIGIL_ONE: u32 = 0x1000_0595;
    pub const SIGIL_TWO: u32 = 0x1000_0596;
    pub const SIGIL_THREE: u32 = 0x1000_0597;
    /// The three aetheria slots in bit order (`panels.md` §6.3): slot i is
    /// shown iff bit `1 << i` of `AetheriaBitfield` (PropertyInt 322) is set
    /// — the WHOLE element, hidden at PostInit, re-evaluated at login
    /// redress and on every int-322 change.
    pub const SIGIL_SLOTS: [u32; 3] = [SIGIL_ONE, SIGIL_TWO, SIGIL_THREE];
    /// `AetheriaBitfield` — PropertyInt 322 (0x142).
    pub const AETHERIA_BITFIELD: u32 = 322;
    pub const HEAD: u32 = 0x1000_05AB;
    pub const CHEST: u32 = 0x1000_05AC;
    pub const ABDOMEN: u32 = 0x1000_05AD;
    pub const UPPER_ARM: u32 = 0x1000_05AE;
    pub const LOWER_ARM: u32 = 0x1000_05AF;
    pub const HAND: u32 = 0x1000_05B0;
    pub const UPPER_LEG: u32 = 0x1000_05B1;
    pub const LOWER_LEG: u32 = 0x1000_05B2;
    pub const FOOT: u32 = 0x1000_05B3;
    /// The nine armor-coverage slots the "Slots" checkbox shows/hides.
    pub const ARMOR_SLOTS: &[u32] = &[
        HEAD, CHEST, ABDOMEN, UPPER_ARM, LOWER_ARM, HAND, UPPER_LEG, LOWER_LEG, FOOT,
    ];
    /// All 24 slots + the viewport — the gate's require list.
    pub const FETCHED: &[u32] = &[
        DOLL_VIEWPORT,
        NECK,
        WRIST_LEFT,
        WRIST_RIGHT,
        RING_LEFT,
        RING_RIGHT,
        WEAPON,
        AMMO,
        SHIELD,
        SHIRT,
        PANTS,
        TRINKET,
        CLOAK,
        SIGIL_ONE,
        SIGIL_TWO,
        SIGIL_THREE,
        HEAD,
        CHEST,
        ABDOMEN,
        UPPER_ARM,
        LOWER_ARM,
        HAND,
        UPPER_LEG,
        LOWER_LEG,
        FOOT,
    ];
}

/// §6.4 classic_spellbook — root gmSpellbookUI; binding: the M8 spellbook
/// filtered by the school/level toggles.
pub mod spellbook {
    use super::PanelDef;

    pub const DEF: PanelDef = PanelDef {
        name: "classic_spellbook",
        layout_enum: 0x1000_0033,
        layout: 0x2100_0032,
        root: 0x1000_0294,
        game_type: 0x1000_002E,
    };
    /// m_spellList (ItemList, ref -> 0x2100003D).
    pub const SPELL_LIST: u32 = 0x1000_0295;
    /// The five school toggles (ref -> 0x21000044 checkboxes).
    pub const BTN_CREATURE: u32 = 0x1000_0298;
    pub const BTN_ITEM: u32 = 0x1000_0299;
    pub const BTN_LIFE: u32 = 0x1000_029A;
    pub const BTN_WAR: u32 = 0x1000_029B;
    pub const BTN_VOID: u32 = 0x1000_05C0;
    /// The eight level toggles (levels 1..7 contiguous, 8 detached).
    pub const BTN_LEVELS: [u32; 8] = [
        0x1000_029C,
        0x1000_029D,
        0x1000_029E,
        0x1000_029F,
        0x1000_02A0,
        0x1000_02A1,
        0x1000_02A2,
        0x1000_054E,
    ];
    /// The delete button (ListenToElementMessage).
    pub const DELETE: u32 = 0x1000_02A5;
    pub const FETCHED: &[u32] = &[
        SPELL_LIST,
        BTN_CREATURE,
        BTN_ITEM,
        BTN_LIFE,
        BTN_WAR,
        BTN_VOID,
        BTN_LEVELS[0],
        BTN_LEVELS[1],
        BTN_LEVELS[2],
        BTN_LEVELS[3],
        BTN_LEVELS[4],
        BTN_LEVELS[5],
        BTN_LEVELS[6],
        BTN_LEVELS[7],
        DELETE,
    ];
}

/// §6.5 classic_allegiance — root gmAllegianceUI; binding: the M10
/// allegiance profile/tree.
pub mod allegiance {
    use super::PanelDef;

    pub const DEF: PanelDef = PanelDef {
        name: "classic_allegiance",
        layout_enum: 0x1000_0030,
        layout: 0x2100_002F,
        root: 0x1000_024F,
        game_type: 0x1000_002C,
    };
    pub const ALLEGIANCE_NAME: u32 = 0x1000_0251;
    pub const PLAYER_FOLLOWERS: u32 = 0x1000_0252;
    pub const PLAYER_RANK: u32 = 0x1000_0253;
    pub const MONARCH_FIELD: u32 = 0x1000_0255;
    pub const MONARCH_LABEL: u32 = 0x1000_0256;
    pub const MONARCH_NAME: u32 = 0x1000_0257;
    pub const MONARCH_FOLLOWERS: u32 = 0x1000_0258;
    pub const PATRON_FIELD: u32 = 0x1000_025A;
    pub const PATRON_NAME: u32 = 0x1000_025C;
    pub const VASSAL_LIST: u32 = 0x1000_0260;
    pub const VASSAL_SCROLLBAR: u32 = 0x1000_0261;
    pub const SWEAR_BUTTON: u32 = 0x1000_0263;
    pub const BREAK_BUTTON: u32 = 0x1000_0264;
    pub const KICK_BUTTON: u32 = 0x1000_0265;
    /// The "Ignore Allegiance Requests" check box (§6.5, A·R480 — CORRECTS the old
    /// "swear-target entry"): a `UIOption_Checkbox` ref, bound by `gmAllegianceUI::PostInit`
    /// to PlayerOption `0x01`, its label and `_Help` tooltip from table enum `0x10000003`.
    pub const IGNORE_CHECKBOX: u32 = 0x1000_0262;
    /// `m_pPatronLabel` — the "PATRON" caption of the patron field.
    pub const PATRON_LABEL: u32 = 0x1000_025B;
    /// The "XP Produced" caption + value pair instanced in BOTH the monarch
    /// and the patron field (`panels.md` §6.5's "monarch/patron extra
    /// fields") — read under the field's [`crate::binding::Scope`].
    pub const XP_FIELD: u32 = 0x1000_0490;
    pub const XP_LABEL: u32 = 0x1000_0491;
    pub const XP_VALUE: u32 = 0x1000_0492;
    /// The two fields whose children share ids: the scopes the walk opens.
    pub const SCOPES: &[u32] = &[MONARCH_FIELD, PATRON_FIELD];
    /// The vassal row template ids are EXTRA ROOTS of the layout (cloned
    /// per row, §7) — present in the record, NOT in the panel root's tree.
    pub const VASSAL_ROW_TEMPLATES: [u32; 3] = [0x1000_0268, 0x1000_0269, 0x1000_04AA];
    /// The row template root the list's `entry_templates` names (279×32):
    /// a name band (its own bg, state 6 = selected) over a status/XP line.
    pub const ROW_ROOT: u32 = 0x1000_0266;
    pub const ROW_BAND: u32 = 0x1000_0267;
    pub const ROW_NAME: u32 = 0x1000_0268;
    pub const ROW_XP: u32 = 0x1000_0269;
    pub const ROW_STATUS: u32 = 0x1000_04AA;
    pub const FETCHED: &[u32] = &[
        ALLEGIANCE_NAME,
        PLAYER_FOLLOWERS,
        PLAYER_RANK,
        MONARCH_FIELD,
        MONARCH_LABEL,
        MONARCH_NAME,
        MONARCH_FOLLOWERS,
        PATRON_FIELD,
        PATRON_NAME,
        VASSAL_LIST,
        SWEAR_BUTTON,
        BREAK_BUTTON,
        KICK_BUTTON,
    ];
}

/// §6.5 classic_fellowship — root gmFellowshipUI; binding: the M10
/// fellowship roster with per-fellow vitals shares.
pub mod fellowship {
    use super::PanelDef;
    use crate::tree::UiManager;

    pub const DEF: PanelDef = PanelDef {
        name: "classic_fellowship",
        layout_enum: 0x1000_0031,
        layout: 0x2100_0030,
        root: 0x1000_026A,
        game_type: 0x1000_002D,
    };
    pub const NOT_IN_FRAME: u32 = 0x1000_026B;
    pub const IN_FRAME: u32 = 0x1000_0275;
    pub const NAME_ENTRY: u32 = 0x1000_026F;
    pub const CREATE_BUTTON: u32 = 0x1000_0274;
    pub const FELLOWSHIP_NAME: u32 = 0x1000_0276;
    pub const FELLOWS_LIST: u32 = 0x1000_0279;
    pub const LEADER_BUTTON: u32 = 0x1000_027B;
    pub const QUIT_BUTTON: u32 = 0x1000_027C;
    pub const OPEN_BUTTON: u32 = 0x1000_027D;
    pub const RECRUIT_BUTTON: u32 = 0x1000_027E;
    pub const DISMISS_BUTTON: u32 = 0x1000_027F;
    pub const DISBAND_BUTTON: u32 = 0x1000_0280;
    /// Per-fellow row template ids — extra layout roots (§7): the root
    /// (279×32) holds a name band (name + level/XP% stat) over three
    /// vitals meters with their labels.
    pub const ROW_ROOT: u32 = 0x1000_0281;
    pub const ROW_BAND: u32 = 0x1000_0282;
    pub const ROW_NAME: u32 = 0x1000_0283;
    pub const ROW_STAT: u32 = 0x1000_0284;
    pub const ROW_HEALTH: u32 = 0x1000_0285;
    pub const ROW_HEALTH_LABEL: u32 = 0x1000_0286;
    pub const ROW_STAMINA: u32 = 0x1000_0287;
    pub const ROW_STAMINA_LABEL: u32 = 0x1000_0288;
    pub const ROW_MANA: u32 = 0x1000_0289;
    pub const ROW_MANA_LABEL: u32 = 0x1000_028A;
    pub const FELLOWS_SCROLLBAR: u32 = 0x1000_027A;
    /// The not-in-a-fellowship frame's paragraph (an authored multi-line
    /// string) and the four option checkboxes under the name entry, in
    /// their authored top-to-bottom order.
    pub const NOT_IN_TEXT: u32 = 0x1000_026C;
    pub const IGNORE_CHECKBOX: u32 = 0x1000_0270;
    pub const AUTO_ACCEPT_CHECKBOX: u32 = 0x1000_0271;
    pub const SHARE_XP_CHECKBOX: u32 = 0x1000_0272;
    pub const SHARE_LOOT_CHECKBOX: u32 = 0x1000_0273;
    pub const FETCHED: &[u32] = &[
        NOT_IN_FRAME,
        IN_FRAME,
        NAME_ENTRY,
        CREATE_BUTTON,
        FELLOWSHIP_NAME,
        FELLOWS_LIST,
        LEADER_BUTTON,
        QUIT_BUTTON,
        OPEN_BUTTON,
        RECRUIT_BUTTON,
        DISMISS_BUTTON,
        DISBAND_BUTTON,
    ];

    /// §6.5: the two frames toggle on membership. Call after build, before
    /// draw — the walk skips invisible subtrees.
    pub fn apply_membership(mgr: &mut UiManager, in_fellowship: bool) {
        if let Some(i) = mgr.get_element(NOT_IN_FRAME) {
            mgr.set_visible(i, !in_fellowship);
        }
        if let Some(i) = mgr.get_element(IN_FRAME) {
            mgr.set_visible(i, in_fellowship);
        }
    }
}

/// Hide each child subtree of `host` that contains one of `markers`,
/// leaving every other child (tab buttons, shared chrome) visible. The
/// show/hide-by-tab pattern (`gmPanelUI`/tabbed hosts, §5.2) — the walk
/// skips invisible subtrees, so this is how a tabbed panel deselects.
pub fn hide_subtrees_containing(mgr: &mut UiManager, host: u32, markers: &[u32]) {
    let Some(h) = mgr.get_element(host) else {
        return;
    };
    // Is `node` inside the subtree rooted at `c`?
    let contains = |mgr: &UiManager, c: usize, mut node: usize| loop {
        if node == c {
            return true;
        }
        match mgr.elements[node].parent {
            Some(p) => node = p,
            None => return false,
        }
    };
    let marks: Vec<usize> = markers.iter().filter_map(|&m| mgr.get_element(m)).collect();
    let children = mgr.elements[h].children.clone();
    for c in children {
        if marks.iter().any(|&m| contains(mgr, c, m)) {
            mgr.set_visible(c, false);
        }
    }
}

/// classic_friends 0x2100005D — root 0x10000511 = gmFriendsUI (0x10000045),
/// the third page of the social tab (`panels.md` §3's identity row; the
/// per-widget ids read off the layout — no §6 contract yet). Binding: the
/// M10 friends list (no client model yet — the list stays empty).
/// The Quest panel's Journal and Page List tabs (`ui/journal.md` §4.2 / §5 / §6, A·R328,
/// item JN1). In the gameplay tree the Quest panel is the docked child `0x10000559`
/// (PanelID 25); the Journal page `0x10000563` is `classic_journal`'s root, the Page List
/// page `0x10000564` `classic_pagelist`'s, the Contracts page `0x100005D4`.
pub mod journal {
    pub const QUEST_PANEL: u32 = 0x1000_0559;
    pub const JOURNAL_PAGE: u32 = 0x1000_0563;
    pub const PAGE_LIST_PAGE: u32 = 0x1000_0564;
    pub const CONTRACTS_PAGE: u32 = 0x1000_05D4;
    /// `ToggleJournalPanel` — authored on the Journal page (§6).
    pub const TOGGLE_JOURNAL: u32 = 0x1000_0128;
    pub const PREV: u32 = 0x1000_0565;
    pub const NEXT: u32 = 0x1000_0566;
    pub const NEW: u32 = 0x1000_0567;
    pub const LABEL: u32 = 0x1000_0569;
    pub const TITLE: u32 = 0x1000_056B;
    pub const NOTES: u32 = 0x1000_056D;
    pub const FIRST: u32 = 0x1000_056F;
    pub const PAGE_NUMBER: u32 = 0x1000_0570;
    pub const LAST: u32 = 0x1000_0571;
    pub const LOCATION: u32 = 0x1000_0573;
    pub const RECORD: u32 = 0x1000_0574;
    pub const DAYS: u32 = 0x1000_0576;
    pub const DAYS_LABEL: u32 = 0x1000_0577;
    pub const HOURS: u32 = 0x1000_0578;
    pub const HOURS_LABEL: u32 = 0x1000_0579;
    pub const MINUTES: u32 = 0x1000_057A;
    pub const MINUTES_LABEL: u32 = 0x1000_057B;
    pub const TIMER_TEXT: u32 = 0x1000_057C;
    pub const START: u32 = 0x1000_057D;
    // The Page List (§5).
    pub const HEADER_NUMBER: u32 = 0x1000_057F;
    pub const HEADER_TITLE: u32 = 0x1000_0580;
    pub const HEADER_TIMER: u32 = 0x1000_0581;
    pub const HEADER_LABEL: u32 = 0x1000_0582;
    pub const LIST: u32 = 0x1000_0583;
    pub const DELETE: u32 = 0x1000_0585;
    pub const SEARCH: u32 = 0x1000_0586;
    pub const SEARCH_ENTRY: u32 = 0x1000_0587;
    pub const RESET: u32 = 0x1000_0588;
    pub const ROW_NUMBER: u32 = 0x1000_058A;
    pub const ROW_TITLE: u32 = 0x1000_058B;
    pub const ROW_TIMER: u32 = 0x1000_058C;
    pub const ROW_LABEL: u32 = 0x1000_058D;
}

/// The Quest panel's Contracts tab — `classic_contracts` `0x21000069`, root `0x100005CD`
/// (`gmContractsUI`, class `0x1000004B`), `ui/contracts.md` §2.1 / §2.2 (A·R344, item JN2).
/// Referenced in the Quest panel as the page `0x100005D4` ([`journal::CONTRACTS_PAGE`]).
pub mod contracts {
    pub const ROOT: u32 = 0x1000_05CD;
    /// The Quest panel's page reference to `ROOT` (`ui/contracts.md` §2.4) — the element
    /// the gameplay tree holds for the tab, so its visibility is the tab's.
    pub const PAGE: u32 = super::journal::CONTRACTS_PAGE;
    /// `ToggleContractsPanel` (§2) — no default key.
    pub const TOGGLE: u32 = 0x1000_012E;
    /// The two sort headers (§5.4).
    pub const HEADER_NAME: u32 = 0x1000_05CE;
    pub const HEADER_STATUS: u32 = 0x1000_05D6;
    pub const LIST: u32 = 0x1000_05CF;
    /// The row template `0x100005D7` and its two Texts (§2.2).
    pub const ROW: u32 = 0x1000_05D7;
    pub const ROW_NAME: u32 = 0x1000_05D1;
    pub const ROW_STATUS: u32 = 0x1000_05D2;
    /// The detail pane (§2.1 / §5.5).
    pub const STATUS: u32 = 0x1000_05DF;
    pub const CONTACT: u32 = 0x1000_05E0;
    pub const CONTACT_LOCATION: u32 = 0x1000_05E1;
    pub const QUEST_LOCATION: u32 = 0x1000_05E2;
    pub const DESCRIPTION: u32 = 0x1000_05DE;
    pub const TIMED: u32 = 0x1000_05E3;
    pub const ABANDON: u32 = 0x1000_05DC;
}

pub mod friends {
    use super::PanelDef;

    pub const DEF: PanelDef = PanelDef {
        name: "classic_friends",
        layout_enum: 0x1000_0094,
        layout: 0x2100_005D,
        root: 0x1000_0511,
        game_type: 0x1000_0045,
    };
    pub const FRIENDS_LIST: u32 = 0x1000_0517;
    pub const FRIENDS_SCROLLBAR: u32 = 0x1000_0518;
    pub const APPEAR_OFFLINE_CHECKBOX: u32 = 0x1000_052C;
    pub const SEND_TELL_BUTTON: u32 = 0x1000_0516;
    pub const REMOVE_BUTTON: u32 = 0x1000_0515;
    pub const ADD_BUTTON: u32 = 0x1000_0514;
    pub const NAME_ENTRY: u32 = 0x1000_051B;
    /// Row template (270×24): name + a status Text whose states carry the
    /// "Online" (green) / "Offline" (grey) variants.
    pub const ROW_ROOT: u32 = 0x1000_0519;
    pub const ROW_NAME: u32 = 0x1000_051A;
    pub const ROW_STATUS: u32 = 0x1000_051F;
    pub const STATE_ONLINE: u32 = 0x1000_0054;
    pub const STATE_OFFLINE: u32 = 0x1000_0055;
    pub const FETCHED: &[u32] = &[
        FRIENDS_LIST,
        FRIENDS_SCROLLBAR,
        APPEAR_OFFLINE_CHECKBOX,
        SEND_TELL_BUTTON,
        REMOVE_BUTTON,
        ADD_BUTTON,
        NAME_ENTRY,
    ];
}

/// classic_squelch 0x21000060 — root 0x1000053C = gmSquelchUI (0x10000047),
/// the fourth page of the social tab. Binding: the M10 squelch database
/// (`ac-social::squelch`).
pub mod squelch {
    use super::PanelDef;

    pub const DEF: PanelDef = PanelDef {
        name: "classic_squelch",
        layout_enum: 0x1000_0095,
        layout: 0x2100_0060,
        root: 0x1000_053C,
        game_type: 0x1000_0047,
    };
    pub const SQUELCH_LIST: u32 = 0x1000_053E;
    pub const SQUELCH_SCROLLBAR: u32 = 0x1000_0543;
    pub const REMOVE_BUTTON: u32 = 0x1000_0547;
    pub const NAME_ENTRY: u32 = 0x1000_0540;
    pub const SQUELCH_CHARACTER_BUTTON: u32 = 0x1000_054B;
    pub const SQUELCH_ACCOUNT_BUTTON: u32 = 0x1000_054C;
    /// Row template (270×24): name + a type Text whose states carry the
    /// "Character" (yellow) / "Account" (red) variants.
    pub const ROW_ROOT: u32 = 0x1000_0541;
    pub const ROW_NAME: u32 = 0x1000_0542;
    pub const ROW_TYPE: u32 = 0x1000_054D;
    pub const STATE_CHARACTER: u32 = 0x1000_0056;
    pub const STATE_ACCOUNT: u32 = 0x1000_0057;
    pub const FETCHED: &[u32] = &[
        SQUELCH_LIST,
        SQUELCH_SCROLLBAR,
        REMOVE_BUTTON,
        NAME_ENTRY,
        SQUELCH_CHARACTER_BUTTON,
        SQUELCH_ACCOUNT_BUTTON,
    ];
}

/// classic_charactertitle 0x2100005E — root 0x1000052D = gmCharacterTitleUI
/// (0x10000046), the third page of the Character tab row (`panels.md` §6.27,
/// A·R55). The row template 0x10000536 is a SIBLING of the root, cloned only by
/// the ListBox. Binding: `acre::play::titles`.
pub mod titles {
    use super::PanelDef;

    pub const DEF: PanelDef = PanelDef {
        name: "classic_charactertitle",
        layout_enum: 0x1000_0093,
        layout: 0x2100_005E,
        root: 0x1000_052D,
        game_type: 0x1000_0046,
    };
    /// `m_pDisplayTitleText` (+0x5FC) — the worn title.
    pub const DISPLAY_TITLE_TEXT: u32 = 0x1000_052F;
    /// `m_pTitleListBox` (+0x604).
    pub const TITLE_LIST: u32 = 0x1000_0532;
    pub const TITLE_SCROLLBAR: u32 = 0x1000_0533;
    /// `m_pDisplayButton` (+0x600), "Set as Display Title", authored `default_state` 0xD.
    pub const DISPLAY_BUTTON: u32 = 0x1000_0535;
    pub const ROW_ROOT: u32 = 0x1000_0536;
    pub const ROW_TEXT: u32 = 0x1000_0537;
    /// The row attribute that carries its title id (`SetAttribute_Enum`, §6.27.1).
    pub const ROW_TITLE_ATTRIBUTE: u32 = 0x1000_008E;
    /// `PostInit`'s three fetches — nothing else in the panel is reached by id.
    pub const FETCHED: &[u32] = &[DISPLAY_TITLE_TEXT, DISPLAY_BUTTON, TITLE_LIST];
}

/// classic_social 0x21000031 — the tabbed host (engine Panel, `widgets.md`
/// §4.4's tab-row law) whose four pages base-reference the leaf panels
/// above. In the gameplay tree it is tab 0x1000018F of the docked shell
/// (`panels.md` §5.2).
pub mod social {
    /// The four tab Texts (shared tab template 0x1000043A), in page order.
    pub const TAB_ALLEGIANCE: u32 = 0x1000_028C;
    pub const TAB_FELLOWSHIP: u32 = 0x1000_028E;
    pub const TAB_FRIENDS: u32 = 0x1000_0512;
    pub const TAB_SQUELCH: u32 = 0x1000_053B;
    /// The four page elements (the leaf panels' base references).
    pub const PAGE_ALLEGIANCE: u32 = 0x1000_0291;
    pub const PAGE_FELLOWSHIP: u32 = 0x1000_0292;
    pub const PAGE_FRIENDS: u32 = 0x1000_0513;
    pub const PAGE_SQUELCH: u32 = 0x1000_054A;

    // The pages' option check boxes carry no text join here: `panels.md` §8 (A·R377) — a
    // client joins element → string by the PlayerOption, never by the text. The fellowship
    // page's four rows (§6.5.3) and the allegiance page's `0x10000262` (§6.5, A·R480) are
    // bound by their `PostInit`s — `acre::play::fellowship::{OPTION_ROWS,
    // ALLEGIANCE_OPTION_ROW}` (items OPT1 / UIRES1).
}

/// §6.6 classic_vendor — root gmVendorUI; binding: the M11 shop state.
pub mod vendor {
    use super::PanelDef;

    pub const DEF: PanelDef = PanelDef {
        name: "classic_vendor",
        layout_enum: 0x1000_0013,
        layout: 0x2100_0012,
        root: 0x1000_00B7,
        game_type: 0x1000_0017,
    };
    /// The tabbed host (engine Panel).
    pub const TAB_HOST: u32 = 0x1000_00B8;
    // VendorItemsUI
    pub const SHOP_LIST: u32 = 0x1000_00BD;
    pub const ITEM_TYPE_MENU: u32 = 0x1000_00BF;
    pub const ITEM_NAME_TEXT: u32 = 0x1000_00C0;
    pub const ITEM_COST_TEXT: u32 = 0x1000_00C1;
    pub const BUY_BUTTON_ITEMS: u32 = 0x1000_00C2;
    pub const ADD_BUTTON: u32 = 0x1000_00C3;
    // VendorBuyUI
    pub const BUY_LIST: u32 = 0x1000_00C5;
    pub const BUY_LIST_TEXT: u32 = 0x1000_00C7;
    pub const BUY_PURSE_TEXT: u32 = 0x1000_00C8;
    pub const BUY_BUTTON: u32 = 0x1000_00C9;
    pub const BUY_ALL_BUTTON: u32 = 0x1000_00CA;
    pub const BUY_CLEAR_ITEM: u32 = 0x1000_00CB;
    pub const BUY_CLEAR_LIST: u32 = 0x1000_00CC;
    // VendorSellUI
    pub const SELL_LIST: u32 = 0x1000_00CE;
    pub const SELL_LIST_TEXT: u32 = 0x1000_00D0;
    pub const SELL_PURSE_TEXT: u32 = 0x1000_00D1;
    pub const SELL_BUTTON: u32 = 0x1000_00D2;
    pub const SELL_ALL_BUTTON: u32 = 0x1000_00D3;
    pub const SELL_CLEAR_ITEM: u32 = 0x1000_00D4;
    pub const SELL_CLEAR_LIST: u32 = 0x1000_00D5;
    /// The three tabs of the host (`ui/panels.md` §6.6.4). `0x100000BB` is the **Selling
    /// tab** — §6.6's older "add-to-sell well" reading is the CONTRADICTION A·R265 resolved.
    pub const ITEMS_TAB: u32 = 0x1000_00B9;
    pub const BUYING_TAB: u32 = 0x1000_00BA;
    pub const SELLING_TAB: u32 = 0x1000_00BB;
    /// The three pages the tabs open.
    pub const ITEMS_PAGE: u32 = 0x1000_00BC;
    pub const BUYING_PAGE: u32 = 0x1000_00C4;
    pub const SELLING_PAGE: u32 = 0x1000_00CD;
    /// The close button (`HandleButtonClicks`, §6.6.3 item 2).
    pub const CLOSE_BUTTON: u32 = 0x1000_00D6;
    /// `classic_envpanel`'s child — the env band's `PanelID` 23 (§6.6.2 item 4).
    pub const ENV_CHILD: u32 = 0x1000_0062;
    pub const PANEL_ID: u32 = 23;
    /// `UI_Vendor_ShopFilters` — the category row's mask property (§6.6.4).
    pub const SHOP_FILTERS_PROP: u32 = 0x1000_0039;
    pub const FETCHED: &[u32] = &[
        TAB_HOST,
        SHOP_LIST,
        ITEM_TYPE_MENU,
        ITEM_NAME_TEXT,
        ITEM_COST_TEXT,
        BUY_BUTTON_ITEMS,
        ADD_BUTTON,
        BUY_LIST,
        BUY_LIST_TEXT,
        BUY_PURSE_TEXT,
        BUY_BUTTON,
        BUY_ALL_BUTTON,
        BUY_CLEAR_ITEM,
        BUY_CLEAR_LIST,
        SELL_LIST,
        SELL_LIST_TEXT,
        SELL_PURSE_TEXT,
        SELL_BUTTON,
        SELL_ALL_BUTTON,
        SELL_CLEAR_ITEM,
        SELL_CLEAR_LIST,
        SELLING_TAB,
    ];
}

/// §6.7 classic_securetrade — root gmSecureTradeUI; binding: the M11
/// trade state (accept flags SURFACED, never latched).
pub mod securetrade {
    use super::PanelDef;

    pub const DEF: PanelDef = PanelDef {
        name: "classic_securetrade",
        layout_enum: 0x1000_000E,
        layout: 0x2100_000D,
        root: 0x1000_007A,
        game_type: 0x1000_0012,
    };
    pub const ACCEPT_BUTTON: u32 = 0x1000_0086;
    pub const SELF_NAME: u32 = 0x1000_0085;
    pub const SELF_ITEMS_LABEL: u32 = 0x1000_0087;
    pub const SELF_ITEMS_LIST: u32 = 0x1000_0088;
    pub const OTHER_STATUS: u32 = 0x1000_007F;
    pub const OTHER_NAME: u32 = 0x1000_007E;
    pub const OTHER_ITEMS_LABEL: u32 = 0x1000_0080;
    pub const OTHER_ITEMS_LIST: u32 = 0x1000_0081;
    pub const CLEAR_ALL_BUTTON: u32 = 0x1000_008A;
    pub const FETCHED: &[u32] = &[
        ACCEPT_BUTTON,
        SELF_NAME,
        SELF_ITEMS_LABEL,
        SELF_ITEMS_LIST,
        OTHER_STATUS,
        OTHER_NAME,
        OTHER_ITEMS_LABEL,
        OTHER_ITEMS_LIST,
        CLEAR_ALL_BUTTON,
    ];
}

/// §6.8 classic_chat — root gmMainChatUI (base ChatInterface); binding:
/// the M10 chat lines routed by eChatTypes window filters.
pub mod chat {
    use super::PanelDef;

    pub const DEF: PanelDef = PanelDef {
        name: "classic_chat",
        layout_enum: 0x1000_0007,
        layout: 0x2100_0006,
        root: 0x1000_000E,
        game_type: 0x1000_0041,
    };
    /// `m_chatEntry` — the editable one-line Text, `max_chars` 255, between the
    /// talk-focus Menu and the Send button (§6.8.1, A·R51). **Not** a descendant of
    /// the log.
    pub const ENTRY: u32 = 0x1000_0016;
    /// `m_chatLog` — the multi-line selectable Text under host Field `0x10000010`,
    /// authoring `UICore_Scrollable_vertical_scrollbar` → [`SCROLLBAR`]; it CONTAINS
    /// the indicator (§6.8.1).
    pub const LOG: u32 = 0x1000_0011;
    /// The log's vertical scrollbar.
    pub const SCROLLBAR: u32 = 0x1000_0012;
    /// `m_chatNewNonVisibleTextIndicator` — the 16×16 new-text indicator, a child of
    /// the log; state 1 is its three-second blink (§6.8.2).
    pub const NEW_TEXT_INDICATOR: u32 = 0x1000_048C;
    /// `m_pChatTargetButtonText` — the talk-focus Menu's own label Text (§6.8.1). The
    /// squelch toggle has NO element id: it is row 0 of the runtime menu.
    pub const TALK_FOCUS_LABEL: u32 = 0x1000_0015;
    pub const TALK_FOCUS_MENU: u32 = 0x1000_0014;
    /// The Send button (§5.3).
    pub const SEND_BUTTON: u32 = 0x1000_0019;
    /// The four window-visibility buttons.
    pub const WINDOW_BUTTONS: [u32; 4] = [0x1000_0522, 0x1000_0523, 0x1000_0524, 0x1000_0525];
    pub const FETCHED: &[u32] = &[
        ENTRY,
        LOG,
        NEW_TEXT_INDICATOR,
        TALK_FOCUS_LABEL,
        TALK_FOCUS_MENU,
        WINDOW_BUTTONS[0],
        WINDOW_BUTTONS[1],
        WINDOW_BUTTONS[2],
        WINDOW_BUTTONS[3],
    ];
}

/// §6.9 classic_radar / classic_floatyradar — gmRadarUI. The classic root
/// is BARE (one element); the contract is master-property driven and the
/// blips are procedural. Binding: the M3/M4 object table + M9 options.
pub mod radar {
    use super::PanelDef;

    pub const CLASSIC: PanelDef = PanelDef {
        name: "classic_radar",
        layout_enum: 0x1000_000C,
        layout: 0x2100_000B,
        root: 0x1000_0036,
        game_type: 0x1000_0010,
    };
    pub const FLOATY: PanelDef = PanelDef {
        name: "classic_floatyradar",
        layout_enum: 0x1000_00A4,
        layout: 0x2100_0074,
        root: 0x1000_06D3,
        game_type: 0x1000_0010,
    };

    /// §6.9.1's coordinate readout. Only two of the three radar layouts bind
    /// any coordinate field, and they bind DIFFERENT ones: classic_panel two
    /// separate Texts, classic_floatyradar the single combined one. Since
    /// classic_gameplay embeds classic_floatyradar (§5.1), the classic HUD
    /// shows [`COMBINED_FIELD`] and never the pair.
    ///
    /// `UI_Radar_CoordinatesContainer` (0x10000035) is set by no layout in
    /// either DAT set, so there is no container to hide — the fields are
    /// hidden one by one.
    pub const COMBINED_FIELD: u32 = 0x1000_003E;
    /// classic_panel 0x21000017's X Text (`UI_Radar_XCoordField`).
    pub const PANEL_X_FIELD: u32 = 0x1000_017F;
    /// classic_panel 0x21000017's Y Text (`UI_Radar_YCoordField`).
    pub const PANEL_Y_FIELD: u32 = 0x1000_017E;

    /// Every coordinate element §6.9.1 names, in the order its table lists
    /// them — what the gate hides when the option is off or the player is
    /// indoors.
    pub const COORD_FIELDS: &[u32] = &[COMBINED_FIELD, PANEL_X_FIELD, PANEL_Y_FIELD];
}

/// §6.10 the options leaf panels — `UIOption_*` rows over the M9/M10
/// PlayerModule bitfields.
pub mod options {
    use super::PanelDef;

    pub const CHARACTERSETTINGS: PanelDef = PanelDef {
        name: "classic_charactersettings",
        layout_enum: 0x1000_0029,
        layout: 0x2100_0028,
        root: 0x1000_01F9,
        game_type: 0x1000_0027,
    };
    pub const CHARACTERSETTINGS_LIST: u32 = 0x1000_01FA;
    pub const CONFIG: PanelDef = PanelDef {
        name: "classic_config",
        layout_enum: 0x1000_002A,
        layout: 0x2100_0029,
        root: 0x1000_01FF,
        game_type: 0x1000_0028,
    };
    pub const CONFIG_LIST: u32 = 0x1000_0200;
    pub const FETCHED_CHARACTERSETTINGS: &[u32] = &[CHARACTERSETTINGS_LIST];

    /// §6.10.1 classic_gameplayoptions — the odd leaf: **seven Buttons and no
    /// `UIOption_*` row**, which is why it is the one Options page without the
    /// Apply/Reset/Defaults trio. Each button is a type-0 override of the
    /// shared widget template (0x21000040, 0x10000618).
    pub const GAMEPLAY: PanelDef = PanelDef {
        name: "classic_gameplayoptions",
        layout_enum: 0x1000_002B,
        layout: 0x2100_002A,
        root: 0x1000_0202,
        game_type: 0x1000_0029,
    };

    /// One row of §6.10.1's table: what `gmGameplayOptionsUI::ListenToElementMessage`
    /// does with element message **1** from each of the seven.
    ///
    /// Only two author a `UICore_Button_click_action`, and that is **not** a
    /// privileged path (`framework.md` §4.1): `HandleButtonClick` fabricates an
    /// `InputEvent` and re-enters `ActionHandler` exactly where a keypress does,
    /// so those two are listed here as [`GameplayButton::ClickAction`] and reach
    /// the client through the same §3.16.2 entry.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum GameplayButton {
        /// `CM_UI::SendNotice_EndCharacterSession(1)` — the §6.19 dialog shared
        /// with the status toolbar's logout button, but with
        /// `m_shouldQuitOnLogout` **clear** and the
        /// `ID_Client_EndCharacterSessionConfirm` prompt.
        ExitToCharacterSelection,
        /// `BroadcastGlobalMessage(1, 0x10000027)` — a **synthetic EXITGAME key
        /// action**, not a new global id and not a `ClientSystem` call. No dialog.
        ExitGame,
        /// `BroadcastGlobalMessage(0xC, 0)` — force the mouse-turning defaults
        /// across the Config page and every keyboard-binding row, ending in the
        /// page's own Apply virtual, so this path COMMITS.
        UseMouseTurningSettings,
        /// `ShellExecuteA("open", <the Turbine support ticket URL>)`; the two
        /// rows differ only in their `MessageBoxA` failure text. The target is a
        /// **deliberate divergence** [DERIVED — ADR 0005 D1] (dead external endpoints are
        /// not reproduced): the button and its wiring are faithful, the URL is a
        /// placeholder, and it stays one even once the literal is known.
        SupportUrl { abuse: bool },
        /// The two rows that author property 0x12 — the value it carries.
        ClickAction(u32),
    }

    /// The seven, **in read order** (§6.10.1) — which is the on-screen order and
    /// is NOT the numeric order of the element ids: the two late additions
    /// 0x100005CC and 0x10000617 sit fourth and second.
    pub const GAMEPLAY_BUTTONS: [(u32, GameplayButton); 7] = [
        (0x1000_0203, GameplayButton::ExitToCharacterSelection),
        (0x1000_0617, GameplayButton::ExitGame),
        (0x1000_0204, GameplayButton::ClickAction(0x1000_001F)),
        (0x1000_05CC, GameplayButton::UseMouseTurningSettings),
        (0x1000_0205, GameplayButton::ClickAction(0x7B)),
        (0x1000_0206, GameplayButton::SupportUrl { abuse: false }),
        (0x1000_0207, GameplayButton::SupportUrl { abuse: true }),
    ];

    /// The class handler's ladder: `gmGameplayOptionsUI::ListenToElementMessage`
    /// switches on the element id, and anything it does not name falls straight
    /// through to `UIElement::ListenToElementMessage`.
    ///
    /// It has **five** cases, not seven — the compare/subtract chain branches at
    /// 0x10000203, 0x10000206, 0x10000207, 0x100005CC and 0x10000617 only. The
    /// two rows that author a `UICore_Button_click_action` are answered by
    /// `HandleButtonClick` one layer down and never reach this ladder, so they
    /// are `None` here: a caller that fired them from the class handler would be
    /// papering over a failed property read.
    pub fn gameplay_class_handler(element_id: u32) -> Option<GameplayButton> {
        match GAMEPLAY_BUTTONS
            .iter()
            .find(|(id, _)| *id == element_id)
            .map(|(_, b)| *b)
        {
            Some(GameplayButton::ClickAction(_)) | None => None,
            Some(b) => Some(b),
        }
    }
}

/// §6.11 the combat HUD — gmCombatUI / gmPowerbarUI / gmEnvPanelUI.
/// Binding: the M7 combat state (mode, height, power, bar progress).
pub mod combat {
    use super::PanelDef;

    pub const DEF: PanelDef = PanelDef {
        name: "classic_combat",
        layout_enum: 0x1000_0008,
        layout: 0x2100_0007,
        root: 0x1000_004B,
        game_type: 0x1000_000C,
    };
    pub const POWER_SCROLLBAR: u32 = 0x1000_004F;
    pub const POWER_METER: u32 = 0x1000_0050;
    pub const HEIGHT_GROUP: u32 = 0x1000_0056;
    /// High / mid / low rows (ref -> the 0x1000005A template).
    pub const HEIGHT_ROWS: [u32; 3] = [0x1000_0057, 0x1000_0058, 0x1000_0059];
    /// The three option checkboxes (`UIOption_Checkbox`, `panels.md` §6.11's CONTRADICTION
    /// note): AutoRepeatAttack, AutoTarget, ViewCombatTarget — not stances.
    pub const OPTION_BOXES: [u32; 3] = [0x1000_0053, 0x1000_0054, 0x1000_0055];
    /// The Recklessness field inside the power meter (`panels.md` §6.11.3.1).
    pub const RECKLESSNESS_FIELD: u32 = 0x1000_05EF;
    pub const FETCHED: &[u32] = &[
        POWER_SCROLLBAR,
        POWER_METER,
        HEIGHT_GROUP,
        HEIGHT_ROWS[0],
        HEIGHT_ROWS[1],
        HEIGHT_ROWS[2],
        OPTION_BOXES[0],
        OPTION_BOXES[1],
        OPTION_BOXES[2],
    ];
}

/// §6.11 classic_powerbar — gmPowerbarUI; the root's four STATE ids select
/// the bar's look per mode.
pub mod powerbar {
    use super::PanelDef;

    pub const DEF: PanelDef = PanelDef {
        name: "classic_powerbar",
        layout_enum: 0x1000_000B,
        layout: 0x2100_000A,
        root: 0x1000_0033,
        game_type: 0x1000_000F,
    };
    pub const METER: u32 = 0x1000_0034;
    pub const LABEL: u32 = 0x1000_0035;
    /// The four per-mode root states (`RecvNotice_BeginPowerbar`).
    pub const STATE_JUMP: u32 = 0x1000_0042;
    pub const STATE_ADVANCED_MELEE: u32 = 0x1000_0043;
    pub const STATE_ADVANCED_MISSILE: u32 = 0x1000_0044;
    pub const STATE_DDD: u32 = 0x1000_0045;
    pub const FETCHED: &[u32] = &[METER, LABEL];
}

/// §6.1 classic_toolbar — root gmToolbarUI; binding: the M4 selection +
/// M6 items/shortcuts + M7 combat mode.
pub mod toolbar {
    use super::PanelDef;

    pub const DEF: PanelDef = PanelDef {
        name: "classic_toolbar",
        layout_enum: 0x1000_0017,
        layout: 0x2100_0016,
        root: 0x1000_0191,
        game_type: 0x1000_0007,
    };
    pub const USE_BUTTON: u32 = 0x1000_019D;
    pub const EXAMINE_BUTTON: u32 = 0x1000_01A5;
    pub const SEL_FIELD: u32 = 0x1000_019E;
    pub const SEL_NAME: u32 = 0x1000_019F;
    pub const SEL_HEALTH_METER: u32 = 0x1000_01A1;
    pub const SEL_MANA_METER: u32 = 0x1000_01A2;
    pub const STACK_ENTRY: u32 = 0x1000_01A3;
    pub const STACK_SLIDER: u32 = 0x1000_01A4;
    pub const SHORTCUT_WELL: u32 = 0x1000_01B1;
    /// The **eighteen** shortcut wells, in `gmToolbarUI::InitShortcutArray`'s own
    /// order (`panels.md` §6.22.1): two runs of nine — the classic bar
    /// `0x100001A7`…`AF` and the second row `0x100006B7`…`BF`, each fenced in the
    /// layout by an element of a different type. **The array position IS the wire
    /// index**, so this order is the `0x019C`/`0x019D` slot number and not a display
    /// convenience. Nothing pages or scrolls: all eighteen exist at once.
    ///
    /// (The badge digit art has only nine rows — `crate::draw::SHORTCUT_SLOTS` — which
    /// is why the second row carries no number. That is retail, not an omission.)
    pub const SHORTCUT_SLOTS: [u32; 18] = [
        0x1000_01A7,
        0x1000_01A8,
        0x1000_01A9,
        0x1000_01AA,
        0x1000_01AB,
        0x1000_01AC,
        0x1000_01AD,
        0x1000_01AE,
        0x1000_01AF,
        0x1000_06B7,
        0x1000_06B8,
        0x1000_06B9,
        0x1000_06BA,
        0x1000_06BB,
        0x1000_06BC,
        0x1000_06BD,
        0x1000_06BE,
        0x1000_06BF,
    ];
    /// The combat-mode row (0x10000194 = the ammo display).
    pub const MODE_ROW: [u32; 4] = [0x1000_0192, 0x1000_0193, 0x1000_0194, 0x1000_0195];
    pub const FETCHED: &[u32] = &[
        USE_BUTTON,
        EXAMINE_BUTTON,
        SEL_FIELD,
        SEL_NAME,
        SEL_HEALTH_METER,
        SEL_MANA_METER,
        STACK_ENTRY,
        STACK_SLIDER,
        SHORTCUT_WELL,
        SHORTCUT_SLOTS[0],
        SHORTCUT_SLOTS[8],
        SHORTCUT_SLOTS[9],
        SHORTCUT_SLOTS[17],
        MODE_ROW[0],
        MODE_ROW[2],
    ];
}

/// §6.1 classic_indicators — root gmIndicatorsUI; the six
/// `gmUIElement_*Indicator` widget classes (§4 ids 0x10000001–06) render
/// inside it. Binding: M6 burden, M9 vitae, M8 effects, link status,
/// portal storm, minigame.
pub mod indicators {
    use super::PanelDef;
    use crate::tree::{UiManager, Widget};

    pub const DEF: PanelDef = PanelDef {
        name: "classic_indicators",
        layout_enum: 0x1000_0016,
        layout: 0x2100_0015,
        root: 0x1000_00F0,
        game_type: 0x1000_000A,
    };
    pub const BUTTON: u32 = 0x1000_00FA;
    pub const FETCHED: &[u32] = &[BUTTON];

    /// The §4 indicator widget type ids, in id order: burden, effects,
    /// link status, minigame, portal storm, vitae.
    pub const INDICATOR_TYPES: [u32; 6] = [
        0x1000_0001,
        0x1000_0002,
        0x1000_0003,
        0x1000_0004,
        0x1000_0005,
        0x1000_0006,
    ];

    /// Discover which ELEMENT each indicator widget landed on in a built
    /// tree — §6.1 pins the types, not the element ids, so the join is
    /// made per instance rather than hard-coded.
    pub fn indicator_elements(mgr: &UiManager) -> Vec<(u32, u32)> {
        mgr.elements
            .iter()
            .filter_map(|e| match e.widget {
                Widget::Game(t) if INDICATOR_TYPES.contains(&t) => Some((t, e.desc.element_id)),
                _ => None,
            })
            .collect()
    }
}

/// §6.13 Character Information (classic_characterinfo 0x2100001A) — the
/// §6.12 status toolbar's launched window: one scrolling Text the six
/// `Update*` blocks rebuild whole. Binding: the M9 sheet, the M6 encumbrance
/// and the UI string table (every `ID_CharacterInfo_*` key is a runtime hash
/// of its name, §7).
///
/// **Tree ids vs layout ids** (this and the three modules below): `ROOT` is
/// the window's root in its OWN layout. In the assembled classic_gameplay
/// tree the window sits under the §5.2 panel-shell TAB that base-references
/// it — the tab's element id is the tree node, keyed by `PANEL_ID` through
/// the docked region (`DockedRegion::tab_of`); only the CHILD ids (`TEXT`,
/// `LIST`, …) are the same in both. Address windows by `PANEL_ID`.
pub mod characterinfo {
    /// The window root (gmCharacterInfoUI, PanelID 3).
    pub const ROOT: u32 = 0x1000_011B;
    /// The one Text `Update(CACQualities)` writes.
    pub const TEXT: u32 = 0x1000_011D;
    pub const SCROLLBAR: u32 = 0x1000_011E;
    /// The §6.12 toggle action the burden indicator / close button fire.
    pub const TOGGLE_ACTION: u32 = 0x1000_0005;
    pub const PANEL_ID: u32 = 3;
}

/// §6.14 Link Status (classic_linkstatus 0x2100001D): the §6.13 frame with
/// one Text. Binding: the M2 transport statistics (packet loss over the
/// averages' window; the ping round trip).
pub mod linkstatus {
    pub const ROOT: u32 = 0x1000_0167;
    pub const TEXT: u32 = 0x1000_0169;
    pub const TOGGLE_ACTION: u32 = 0x1000_0009;
    pub const PANEL_ID: u32 = 8;
}

/// §6.15 the two effects windows (classic_effects 0x2100001B): ONE
/// gmEffectsUI body instanced twice by base reference — the beneficial
/// window (type 1) and the harmful one (type 2) share every body id, so
/// their rows and info text read under a [`crate::binding::Scope`] whose
/// `outer` is the window ROOT. Binding: the M8 enchantment registry
/// filtered by the spell's `Beneficial` bit, sorted by spell name.
pub mod effects {
    /// The beneficial window root (`UI_Effects_EffectsUIType` = 1).
    pub const ROOT_BENEFICIAL: u32 = 0x1000_011F;
    /// The harmful window root (type 2).
    pub const ROOT_HARMFUL: u32 = 0x1000_0121;
    /// The shared body's ListBox, its scrollbar, the info Text.
    pub const LIST: u32 = 0x1000_0123;
    pub const LIST_SCROLLBAR: u32 = 0x1000_0124;
    pub const INFO_TEXT: u32 = 0x1000_0126;
    /// The row template (an extra layout root: state 1 / selected state 6)
    /// and its three fixed children — icon, name, value (duration).
    pub const ROW_ROOT: u32 = 0x1000_0128;
    pub const ROW_ICON: u32 = 0x1000_0129;
    pub const ROW_NAME: u32 = 0x1000_012A;
    pub const ROW_VALUE: u32 = 0x1000_012B;
    pub const ROW_STATE_NORMAL: u32 = 1;
    pub const ROW_STATE_SELECTED: u32 = 6;
    pub const TOGGLE_BENEFICIAL: u32 = 0x1000_0006;
    pub const TOGGLE_HARMFUL: u32 = 0x1000_0007;
    pub const PANEL_ID_BENEFICIAL: u32 = 4;
    pub const PANEL_ID_HARMFUL: u32 = 5;
}

/// The floaty examination window (classic_floatyexamination **0x2100006B**,
/// root 0x100005F2 = gmFloatyExaminationUI 0x1000004C) — `panels.md` §5.3.1's
/// **window 7**, hosted in classic_gameplay on 0x100005F7 and toggled by
/// `ToggleFloatingExaminationWindow` 0x10000130 (§5.4.1). It is a FLOATY
/// window, not a §5.2 docked tab, so it survives every panel switch under it.
///
/// **Three bodies, not four.** `types/appraisal.md` §3.11 names four
/// `SetAppraiseInfo` overrides (`ItemExamineUI`, `BasicCreatureExamineUI`,
/// `CreatureExamineUI`, `CharExamineUI`) and routes to three of them; the DAT
/// authors three sibling 300×365 bodies under the root, and they are NOT that
/// four-way split:
///
/// * [`ITEM_BODY`] — the item panel: a scrolled description, a second scrolled
///   block under a divider, and a footer line.
/// * [`CREATURE_BODY`] — the creature **and** character panel. Its two header
///   Fields sit at the same (0,0) 226×60 and are alternatives — a one-Text block
///   and a three-Text block. Its right column (the literals **"Character"** and
///   **"Level"** over the level Text) is a direct child of the body, a sibling of
///   both headers, and is shown for a creature and a character alike (item DG1).
///   §3.11's creature/character split therefore selects a *header*, not a body.
/// * [`SPELL_BODY`] — the spell panel `gmExaminationUI::ExamineSpell` switches to
///   (§3.2.3, the `object == 0` cancel). Its footer authors the literal
///   **"FORMULA"** and it carries a 32×32 component ListBox.
///
/// Read off the 2015 DAT set by `ac-ui`'s own resolver, not from a spec section — `panels.md` has no §6 contract for this window, and
/// `types/appraisal.md` §Scope puts the *text* each body shows (the 27
/// `ItemExamineUI::Appraisal_Show*` builders) explicitly out of scope. See
/// `client/BACKLOG.md`.
pub mod examination {
    /// classic_floatyexamination.
    pub const LAYOUT: u32 = 0x2100_006B;
    /// gmFloatyExaminationUI, the window root inside that layout.
    pub const ROOT: u32 = 0x1000_05F2;
    /// The host element in classic_gameplay that base-references it — the
    /// element that carries `UI_Chat_WindowID` 7.
    pub const HOST: u32 = 0x1000_05F7;
    pub const WINDOW_ID: u32 = 7;
    /// `ToggleFloatingExaminationWindow` (§5.4.1's 0x57 row on [`HOST`]).
    pub const TOGGLE_ACTION: u32 = 0x1000_0130;
    /// The title bar's Text and its X (the §5.3.4 close-is-hide button).
    pub const TITLE: u32 = 0x1000_012D;
    pub const CLOSE: u32 = 0x1000_05F3;

    /// The item panel body and its text regions.
    ///
    /// The named ids are `types/appraisal.md` §3.12's: the four constructors
    /// bind a value Text, a burden Text, an icon, the display Text, and the
    /// inscription trio. The display Text `0x1000013C` **is the whole item
    /// panel** — apart from the icon, the two optional value/burden Texts and
    /// the inscription pair, every line the 27 builders of §3.13 produce is
    /// appended to that one scrolling Text.
    pub const ITEM_BODY: u32 = 0x1000_012E;
    /// The dedicated value Text (§3.12). Only the DOCKED layout `0x2100001C` authors it
    /// (§3.13.3, A·R461) — the floaty window drawn here has none, so there §3.13's
    /// `Appraisal_ShowValueInfo` runs (it runs **iff the Text is absent**).
    pub const ITEM_VALUE: u32 = 0x1000_0138;
    /// The dedicated burden Text, under the same rule (docked only).
    pub const ITEM_BURDEN: u32 = 0x1000_0139;
    /// The item's own icon (docked only — absent from the floaty window, §3.13.3).
    pub const ITEM_ICON: u32 = 0x1000_013A;
    /// The inscription background (§3.12).
    pub const ITEM_INSCRIPTION_BG: u32 = 0x1000_0137;
    /// The main scrolled description (4,0) 280×286.
    pub const ITEM_TEXT: u32 = 0x1000_013C;
    pub const ITEM_SCROLLBAR: u32 = 0x1000_013D;
    /// The inscription Text — the second block under the divider (4,291)
    /// 276×57 (`types/appraisal.md` §3.12's inscription Text).
    pub const ITEM_EXTRA: u32 = 0x1000_013E;
    /// Alias for [`ITEM_EXTRA`] under §3.12's own name.
    pub const ITEM_INSCRIPTION: u32 = ITEM_EXTRA;
    pub const ITEM_EXTRA_SCROLLBAR: u32 = 0x1000_046E;
    /// The inscription's signature line (4,348) 292×17 (§3.12).
    pub const ITEM_FOOTER: u32 = 0x1000_013F;
    /// Alias for [`ITEM_FOOTER`] under §3.12's own name.
    pub const ITEM_INSCRIPTION_SIGNATURE: u32 = ITEM_FOOTER;

    /// The creature/character body: a 3D viewport over a stat ListBox, with two
    /// alternative header Fields and a right-hand label column.
    pub const CREATURE_BODY: u32 = 0x1000_0140;
    pub const CREATURE_VIEWPORT: u32 = 0x1000_0148;
    pub const CREATURE_LIST: u32 = 0x1000_0149;
    /// The right column: the authored literals "Character" and "Level", and a
    /// two-line value Text under them.
    pub const CREATURE_LABEL_CHARACTER: u32 = 0x1000_014A;
    pub const CREATURE_LABEL_LEVEL: u32 = 0x1000_014B;
    pub const CREATURE_VALUES: u32 = 0x1000_014C;
    /// Header A — one Text; the alternative used when there is nothing but a name.
    pub const CREATURE_HEADER_ONE: u32 = 0x1000_014D;
    pub const CREATURE_NAME: u32 = 0x1000_014E;
    /// Header B — three Texts, at the same origin as header A.
    pub const CREATURE_HEADER_THREE: u32 = 0x1000_014F;
    pub const CHARACTER_LINE1: u32 = 0x1000_0150;
    pub const CHARACTER_LINE2: u32 = 0x1000_0151;
    pub const CHARACTER_LINE3: u32 = 0x1000_0152;
    pub const CREATURE_FOOTER: u32 = 0x1000_053A;
    /// The extra-info ListBox `AddLineToMiscInfo` fills with two-column rows
    /// (`types/appraisal.md` §3.16).
    pub const CREATURE_LIST2: u32 = 0x1000_0335;
    /// `widgets.md` §4.6's row template children, shared by BOTH of this
    /// body's lists: the label column and the value column.
    pub const ROW_LABEL: u32 = 0x1000_012A;
    pub const ROW_VALUE: u32 = 0x1000_012B;

    /// The spell panel body (`types/appraisal.md` §3.17.2 — which id is which, A·R460).
    pub const SPELL_BODY: u32 = 0x1000_0153;
    /// `m_magicSchoolText` — `School: ` + the school name.
    pub const SPELL_SCHOOL: u32 = 0x1000_015E;
    /// `m_spellIcon` — the `GetSpellIcon` composite, Blit_3Alpha.
    pub const SPELL_ICON: u32 = 0x1000_015F;
    /// `m_spellManaText` — left-justified, sharing its row with [`SPELL_DURATION`].
    pub const SPELL_MANA: u32 = 0x1000_0160;
    /// `m_spellDurationText` — the same rect as [`SPELL_MANA`], right-justified.
    pub const SPELL_DURATION: u32 = 0x1000_0161;
    /// `m_spellRangeText`.
    pub const SPELL_RANGE: u32 = 0x1000_0162;
    /// `m_spellDisplayText` — the description, then the `COMPONENTS:` block.
    pub const SPELL_TEXT: u32 = 0x1000_0163;
    /// The authored `FORMULA` label; no code names it.
    pub const SPELL_FORMULA_LABEL: u32 = 0x1000_0165;
    /// `m_formulaListBox` — one 32×32 icon row per formula component.
    pub const SPELL_COMPONENTS: u32 = 0x1000_032D;
    /// The component row's dark overlay (template `0x1000032E`'s one child), shown while
    /// the component is not carried (§3.17.4).
    pub const SPELL_COMPONENT_OVERLAY: u32 = 0x1000_0330;
    /// The row property carrying the component's SCID (§3.17.3 step 10).
    pub const SPELL_COMPONENT_ID_PROP: u32 = 0x1000_0010;
    pub const SPELL_SCROLLBAR: u32 = 0x1000_0164;

    /// The three bodies, in the order they are authored.
    pub const BODIES: [u32; 3] = [ITEM_BODY, CREATURE_BODY, SPELL_BODY];

    /// Every id above that must resolve in the assembled tree.
    ///
    /// [`ROOT`] is **not** in it, and that is the same trap the §6.13–§6.16 windows
    /// carry: in the assembled classic_gameplay tree the window hangs off the [`HOST`]
    /// element that base-references its layout, so the layout root's own id is never a
    /// node there — only the CHILD ids are shared between the two trees.
    pub const FETCHED: &[u32] = &[
        HOST,
        TITLE,
        CLOSE,
        ITEM_BODY,
        ITEM_TEXT,
        ITEM_EXTRA,
        ITEM_FOOTER,
        CREATURE_BODY,
        CREATURE_LIST,
        CREATURE_LABEL_CHARACTER,
        CREATURE_LABEL_LEVEL,
        CREATURE_VALUES,
        CREATURE_HEADER_ONE,
        CREATURE_NAME,
        CREATURE_HEADER_THREE,
        CHARACTER_LINE1,
        CHARACTER_LINE2,
        CHARACTER_LINE3,
        SPELL_BODY,
        SPELL_SCHOOL,
        SPELL_TEXT,
    ];
}

/// §6.16 Vitae (classic_vitae 0x21000020): the §6.13 frame with one Text;
/// pops itself open on every vitae loss. Binding: the M8 vitae enchantment
/// + PropertyInts 129/139/25.
pub mod vitae {
    pub const ROOT: u32 = 0x1000_01C1;
    pub const TEXT: u32 = 0x1000_01C3;
    pub const TOGGLE_ACTION: u32 = 0x1000_000C;
    pub const PANEL_ID: u32 = 15;
}

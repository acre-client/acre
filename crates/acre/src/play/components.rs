//! **Item CP1** — `gmSpellComponentUI`, the F6 components panel (`ui/panels.md` §6.4.3,
//! classic_spellcomponent `0x21000033`): the `ComponentTracker`'s entries as ListBox rows —
//! a category header while the category has entries, then one row per distinct component
//! name (icon, name, owned count, the editable desired level) — the desired-level commit
//! (`0x0224`), and `@fillcomps clear`. **Item CP2** (§6.4.3.1–§6.4.3.4, `ui/chat.md` §2.6): the
//! row ↔ world selection, the entry's "first object" (the 11-bucket order), the component-table
//! icon, and the `@fillcomps` argument parse.

use crate::play::app::App;
use ac_proto::outbound::ActionPayload;
use ac_ui::binding::{Bindings, BoundIcon, IconBlit, IconComposite, MeterValue, Scope};
use ac_ui::tree::{ListBoxMessage, ListBoxPress};
use std::collections::BTreeMap;

/// `ComponentData::objects`' bucket count: a size request of 4 → the bucket-size table's
/// lower bound 11 (§6.4.3.1); it never grows.
pub const PILE_BUCKETS: u32 = 11;
/// `SpellComponentCategory` Undef — `@fillcomps`'s "every category" (§6.4.3.3).
pub const CATEGORY_UNDEF: u32 = 8;

/// The ListBox `0x10000464` (§6.4.3 *Layout*).
pub const LIST: u32 = 0x1000_0464;
/// Entry template 0 — the category header (a 284×32 Text).
pub const HEADER: u32 = 0x1000_0466;
/// Entry template 1 — the component row; its four children.
pub const ROW: u32 = 0x1000_0467;
pub const ROW_ICON: u32 = 0x1000_0468;
pub const ROW_NAME: u32 = 0x1000_0469;
pub const ROW_COUNT: u32 = 0x1000_046A;
/// The desired level: editable, max 5 characters, `NumberInputFilter`.
pub const ROW_DESIRED: u32 = 0x1000_046B;
/// The category titles' string table (§6.4.3 *The rows*).
pub const TITLE_STRINGS: u32 = 0x2300_0001;
/// `SetDesiredCompLevel`'s bound (`0x1388`).
pub const DESIRED_MAX: i32 = 5000;

/// The seven category titles, in `SpellComponentCategory` order 0…6.
pub const TITLES: [&str; 7] = [
    "ID_SpellComp_Category_Scarabs",
    "ID_SpellComp_Category_Herbs",
    "ID_SpellComp_Category_Gems",
    "ID_SpellComp_Category_Alchemical",
    "ID_SpellComp_Category_Talismans",
    "ID_SpellComp_Category_Tapers",
    "ID_SpellComp_Category_Peas",
];

/// One `ComponentTracker` entry: the distinct object name, the first-added object's WCID,
/// `GetFirstObjectID` (§6.4.3.1), and the summed stack sizes.
#[derive(Debug, Clone, PartialEq)]
pub struct ComponentEntry {
    pub name: String,
    pub wcid: u32,
    pub first: u32,
    pub count: u32,
}

/// `ComponentData::GetFirstObjectID` = `begin()` of the 11-bucket head-insert table
/// (§6.4.3.1): among `(object id, add sequence)` piles, the smallest `id mod 11`; within a
/// bucket the most recently added (the front node).
pub fn first_object(piles: &[(u32, u64)]) -> Option<u32> {
    piles
        .iter()
        .min_by_key(|&&(id, seq)| (id % PILE_BUCKETS, std::cmp::Reverse(seq)))
        .map(|&(id, _)| id)
}

/// One ListBox row.
#[derive(Debug, Clone, PartialEq)]
pub enum ComponentRow {
    /// Template 0, for category 0…6.
    Header(u32),
    /// Template 1.
    Entry(ComponentEntry),
}

impl ComponentRow {
    /// `AddItemFromTemplateList`'s index.
    pub fn template(&self) -> usize {
        match self {
            ComponentRow::Header(_) => 0,
            ComponentRow::Entry(_) => 1,
        }
    }
}

/// One row as the draw walk binds it, resolved before the walk.
pub struct ComponentRowView {
    pub title: Option<String>,
    pub name: String,
    pub count: String,
    pub desired: String,
    /// The component table's `_iconID` (§6.4.3.2); `None` leaves the Field as the template
    /// made it.
    pub icon: Option<u32>,
}

/// What the components rows last showed: (template, title, name, count, icon) per row.
pub type ComponentsShown = Vec<(usize, Option<String>, String, String, Option<u32>)>;

/// The panel's rows by scope index.
pub struct ComponentPanelBindings<'a> {
    pub rows: &'a [ComponentRowView],
}

impl Bindings for ComponentPanelBindings<'_> {
    fn meter(&self, _element_id: u32) -> Option<MeterValue> {
        None
    }
    fn text(&self, _element_id: u32) -> Option<String> {
        None
    }
    fn text_in(&self, scope: Scope, element_id: u32) -> Option<String> {
        if scope.host != LIST {
            return None;
        }
        let r = self.rows.get(scope.index)?;
        match element_id {
            HEADER => r.title.clone(),
            ROW_NAME => Some(r.name.clone()),
            ROW_COUNT => Some(r.count.clone()),
            ROW_DESIRED => Some(r.desired.clone()),
            _ => None,
        }
    }
    fn icon_in(&self, scope: Scope, element_id: u32) -> Option<BoundIcon> {
        if scope.host != LIST || element_id != ROW_ICON {
            return None;
        }
        // §6.4.3.2: `CompositeSpellComponentIcon`'s surface, drawn `SetBlitMode(1)` —
        // Blit_3Alpha.
        let surface = self.rows.get(scope.index)?.icon?;
        Some(BoundIcon {
            surface,
            layers: IconComposite::SpellComponent,
            blit: IconBlit::ThreeAlpha,
        })
    }
}

impl App {
    /// `ComponentTracker::DetermineComponentCategory(wcid)`: `WCIDtoSCID` over the ONE
    /// SCID ↔ WCID map (`UiEnv::scid_to_wcid`, CM1), then the component table's
    /// `_category` (`types/enums.md` §10.2, `dat/spell.md` §3.6). `None` for a non-component.
    pub fn component_category(&self, wcid: u32) -> Option<u32> {
        let scid = self.component_scid(wcid)?;
        use ac_magic::ComponentCategory as C;
        Some(match self.spell_table.component(scid)?.category? {
            C::Scarab => 0,
            C::Herb => 1,
            C::PowderedGem => 2,
            C::AlchemicalSubstance => 3,
            C::Talisman => 4,
            C::Taper => 5,
            C::Pea => 6,
        })
    }

    /// `SpellComponentTable::WCIDtoSCID` over the ONE map.
    pub fn component_scid(&self, wcid: u32) -> Option<u32> {
        self.ui
            .scid_to_wcid
            .iter()
            .find_map(|(&s, &w)| (w == wcid).then_some(s))
    }

    /// `ComponentTracker::AddComponent` / `RemoveItem`, as a diff run on every inbound event
    /// (item OQ1, `App::on_event`): every owned component object seen for the first time is
    /// stamped with the next add sequence — the arrival order (the piles one message brings
    /// together take ascending ids); one no longer owned is unlinked, so a later return is a
    /// fresh add.
    pub fn components_stamp(&mut self) {
        let model = self.session.inventory();
        let mut now: Vec<u32> = self
            .session
            .objects()
            .filter(|o| model.owned_by_player(o.gid.0) && self.component_category(o.wcid).is_some())
            .map(|o| o.gid.0)
            .collect();
        now.sort_unstable();
        let live: std::collections::HashSet<u32> = now.iter().copied().collect();
        self.component_seq.retain(|g, _| live.contains(g));
        for g in now {
            if !self.component_seq.contains_key(&g) {
                self.component_seq_next += 1;
                self.component_seq.insert(g, self.component_seq_next);
            }
        }
    }

    /// The `ComponentTracker` as the rows show it (§6.4.3 *The data* / *The rows*): every
    /// object `IsOwnedByPlayer` with a component category, one entry per distinct name in
    /// ascending byte-wise order, the count the summed stack sizes (an unstacked object
    /// counts 1), the WCID the first-added pile's, the row's object `GetFirstObjectID`
    /// ([`first_object`], §6.4.3.1); a header per category 0…6 that has entries, then its
    /// entries.
    pub fn component_rows(&self) -> Vec<ComponentRow> {
        let model = self.session.inventory();
        let mut objs: Vec<(&crate::KnownObject, u64)> = self
            .session
            .objects()
            .filter(|o| model.owned_by_player(o.gid.0))
            .map(|o| {
                (
                    o,
                    self.component_seq
                        .get(&o.gid.0)
                        .copied()
                        .unwrap_or(u64::MAX),
                )
            })
            .collect();
        // The tracker's add order (a pile not yet stamped comes last).
        objs.sort_by_key(|&(o, seq)| (seq, o.gid.0));
        // Per entry: (name, WCID of the first-added pile, piles, count).
        type Acc = (String, u32, Vec<(u32, u64)>, u32);
        let mut cats: [BTreeMap<Vec<u8>, Acc>; 7] = Default::default();
        for (o, seq) in objs {
            let Some(cat) = self.component_category(o.wcid) else {
                continue;
            };
            let Some(list) = cats.get_mut(cat as usize) else {
                continue;
            };
            let name = o.name.0.clone();
            // An unstacked object (no stack size on its description) counts 1.
            let n = model.get(o.gid.0).map_or(1, |n| n.weenie.stack_size.max(1));
            let e = list.entry(name.clone()).or_insert_with(|| {
                (
                    ac_types::cp1252::decode(&name).into_owned(),
                    o.wcid,
                    Vec::new(),
                    0,
                )
            });
            e.2.push((o.gid.0, seq));
            e.3 += n;
        }
        let mut rows = Vec::new();
        for (cat, list) in cats.into_iter().enumerate() {
            if list.is_empty() {
                continue;
            }
            rows.push(ComponentRow::Header(cat as u32));
            rows.extend(list.into_values().map(|(name, wcid, piles, count)| {
                ComponentRow::Entry(ComponentEntry {
                    name,
                    wcid,
                    first: first_object(&piles).unwrap_or(0),
                    count,
                })
            }));
        }
        rows
    }

    /// The `PlayerModule`'s desired-components table (`types/qualities.md` §3.8 `0x008`).
    fn desired_level(&self, wcid: u32) -> i32 {
        self.session
            .player_description()
            .and_then(|d| d.module.desired_components.get(&wcid).copied())
            .unwrap_or(0)
    }

    /// The rows resolved for the walk, and the list's template shape. The focused desired
    /// field of a row draws what is being typed.
    /// `gmSpellComponentUI::UpdateComponents` (§6.4.3 *The rows*; item DD1 stage 2) on the
    /// tracker's `0x4DD255` notice — raised on every tracker change, which is what a
    /// different row list is here: the rows re-synced (a header per category with
    /// entries, one clone per entry), then each row's title, name, count and icon written;
    /// the desired level only into a row the sync just inserted (the entry field keeps its
    /// own text otherwise — `UpdateBuyRates` and the commit write it, §6.4.3).
    pub fn components_update(&mut self) {
        let rows = self.component_rows();
        let views = self.component_row_views(&rows);
        let key: ComponentsShown = views
            .iter()
            .zip(&rows)
            .map(|(v, r)| {
                (
                    r.template(),
                    v.title.clone(),
                    v.name.clone(),
                    v.count.clone(),
                    v.icon,
                )
            })
            .collect();
        if self.components_shown.as_ref() == Some(&key) {
            return;
        }
        let (Some(entry), Some(list)) = (
            self.ui.text_props().map(|tp| tp.entry),
            self.ui
                .gameplay
                .get_element(crate::play::hud::SUB_COMPONENTS)
                .and_then(|h| self.ui.gameplay.find_in_subtree(h, LIST)),
        ) else {
            return;
        };
        let before: std::collections::HashSet<usize> =
            self.ui.gameplay.list_items(list).iter().copied().collect();
        let templates: Vec<usize> = rows.iter().map(|r| r.template()).collect();
        self.ui.sync_list_from_at(list, &templates);
        use crate::panels::held::{self, Held};
        let g = &self.ui.gameplay;
        let mut w = Vec::new();
        for (i, &r) in g.list_items(list).iter().enumerate() {
            let (Some(v), Some(row)) = (views.get(i), rows.get(i)) else {
                break;
            };
            held::each(g, r, HEADER, Held::Text(v.title.clone()), &mut w);
            if let ComponentRow::Entry(_) = row {
                held::each(g, r, ROW_NAME, Held::Text(Some(v.name.clone())), &mut w);
                held::each(g, r, ROW_COUNT, Held::Text(Some(v.count.clone())), &mut w);
                // §6.4.3.2: `CompositeSpellComponentIcon`'s surface, `SetBlitMode(1)`.
                let icon = v.icon.map(|surface| BoundIcon {
                    surface,
                    layers: IconComposite::SpellComponent,
                    blit: IconBlit::ThreeAlpha,
                });
                held::each(g, r, ROW_ICON, Held::Icon(icon), &mut w);
                if !before.contains(&r) {
                    held::each(
                        g,
                        r,
                        ROW_DESIRED,
                        Held::Text(Some(v.desired.clone())),
                        &mut w,
                    );
                }
            }
        }
        held::apply(&mut self.ui.gameplay, entry, w);
        self.components_shown = Some(key);
    }

    pub fn component_row_views(&self, rows: &[ComponentRow]) -> Vec<ComponentRowView> {
        let editing = self.text_field_focused().and_then(|e| {
            let row = self.component_row_of(e)?;
            let text = self.text_fields.fields.get(&e)?.text.clone();
            Some((row, text))
        });
        rows.iter()
            .enumerate()
            .map(|(i, r)| match r {
                ComponentRow::Header(cat) => ComponentRowView {
                    title: TITLES.get(*cat as usize).and_then(|k| {
                        self.ui
                            .strings
                            .get_named(TITLE_STRINGS, k)
                            .map(|e| e.render(|_| None))
                    }),
                    name: String::new(),
                    count: String::new(),
                    desired: String::new(),
                    icon: None,
                },
                ComponentRow::Entry(e) => ComponentRowView {
                    title: None,
                    name: e.name.clone(),
                    count: format!("{}", e.count),
                    desired: match &editing {
                        Some((row, text)) if *row == i => text.clone(),
                        _ => format!("{}", self.desired_level(e.wcid)),
                    },
                    // §6.4.3.2 `MakeIcon`: the component table's `_iconID`; none or 0 → the
                    // Field as the template made it.
                    icon: self
                        .component_scid(e.wcid)
                        .and_then(|s| self.spell_table.component(s))
                        .map(|c| c.icon.raw())
                        .filter(|&i| i != 0),
                },
            })
            .collect()
    }

    /// The list row index an element sits in (the scope index the draw gives it), when the
    /// element is inside the components list.
    pub fn component_row_of(&self, e: usize) -> Option<usize> {
        let tree = &self.ui.gameplay;
        let mut cur = e;
        loop {
            let parent = tree.elements[cur].parent?;
            if tree.elements[parent].desc.element_id == LIST {
                return tree.list_items(parent).iter().position(|&r| r == cur);
            }
            cur = parent;
        }
    }

    /// The desired field gaining the focus: its glyphs are the row's stored level
    /// (`UpdateComponents` wrote `%d` of it when the row was made).
    pub fn component_desired_focus_gained(&mut self, e: usize) {
        let empty = self
            .text_fields
            .fields
            .get(&e)
            .is_some_and(|f| f.text.is_empty());
        if !empty {
            return;
        }
        let rows = self.component_rows();
        if let Some(ComponentRow::Entry(entry)) = self.component_row_of(e).and_then(|i| rows.get(i))
        {
            let v = self.desired_level(entry.wcid);
            self.set_field_text(e, format!("{v}"));
        }
    }

    /// Committing the desired field (element message `0x2F`, `dwParam1` 0 — §6.4.3
    /// *Editing the desired level*): the text as an integer, 0 ≤ n ≤ 5000 → `0x0224
    /// {wcid, n}` and `SetDesiredCompLevel(wcid, n)`; otherwise the text goes back to the
    /// stored value. Then `UpdateBuyRates(wcid)`.
    pub fn component_desired_commit(&mut self, e: usize) {
        let rows = self.component_rows();
        let Some(ComponentRow::Entry(entry)) = self.component_row_of(e).and_then(|i| rows.get(i))
        else {
            return;
        };
        let wcid = entry.wcid;
        let text = self
            .text_fields
            .fields
            .get(&e)
            .map(|f| f.text.clone())
            .unwrap_or_default();
        match text.trim().parse::<i32>() {
            Ok(n) if (0..=DESIRED_MAX).contains(&n) => {
                self.send_desired_level(wcid, n);
                self.set_desired_level(wcid, n);
            }
            _ => {
                let v = self.desired_level(wcid);
                self.set_field_text(e, format!("{v}"));
            }
        }
        self.update_buy_rates(Some(wcid));
    }

    /// `PlayerModule::SetDesiredCompLevel(wcid, n)`: refuses anything outside 0…5000.
    fn set_desired_level(&mut self, wcid: u32, n: i32) {
        if !(0..=DESIRED_MAX).contains(&n) {
            return;
        }
        if let Some(d) = self.session.player_description_mut() {
            // A new key is `add`ed (it heads its bucket); an existing one keeps its place
            // (item VW3's iteration order).
            if d.module.desired_components.insert(wcid, n).is_none() {
                d.module.desired_components_order.push(wcid);
            }
        }
        // Item UIFRAME1: the rows' desired column reads it (`components_update`'s notice).
        self.ui_notice();
    }

    /// `0x0224 SetDesiredComponentLevel {wcid, amount}`.
    fn send_desired_level(&mut self, wcid: u32, amount: i32) {
        let step = self
            .session
            .send_action(&ActionPayload::SetDesiredComponentLevel { wcid, amount });
        let _ = self.emit(&step);
        self.log(&format!(
            "-> SetDesiredComponentLevel wcid {wcid:#x} amount {amount} (0x0224)"
        ));
    }

    /// `UpdateBuyRates(wcid)` (§6.4.3): the stored value of `wcid` — or, with `None`
    /// (`INVALID_DID`), of the first component row — is what that row shows; one outside
    /// 0…5000 is reset by `0x0224 {wcid, 0}` and a stored 0.
    pub fn update_buy_rates(&mut self, wcid: Option<u32>) {
        let wcid = match wcid {
            Some(w) => w,
            None => match self.component_rows().into_iter().find_map(|r| match r {
                ComponentRow::Entry(e) => Some(e.wcid),
                ComponentRow::Header(_) => None,
            }) {
                Some(w) => w,
                None => return,
            },
        };
        let v = self.desired_level(wcid);
        if !(0..=DESIRED_MAX).contains(&v) {
            self.send_desired_level(wcid, 0);
            if let Some(d) = self.session.player_description_mut() {
                if d.module.desired_components.insert(wcid, 0).is_none() {
                    d.module.desired_components_order.push(wcid);
                }
            }
            self.ui_notice();
        }
    }

    /// `@fillcomps clear` (§6.4.3): `0x0224 {INVALID_DID = 0, −1}`, the local desired table
    /// emptied, `UpdateSpellComponents(2)` (the rows re-sync off the tracker), and
    /// `Component list cleared.` at 0x1A.
    pub fn fillcomps_clear(&mut self) {
        self.send_desired_level(0, -1);
        if let Some(d) = self.session.player_description_mut() {
            d.module.desired_components.clear();
            d.module.desired_components_order.clear();
        }
        self.ui_notice();
        self.chat_reply("Component list cleared.", 0x1A);
    }

    /// `SendNotice_FillComponentBuyList(category, cap)` → `gmVendorUI::FillComponentList`
    /// (§6.4.3.3): step 0, no vendor open (`shopVendorID` 0) → `You need an open vendor.` at
    /// 0x1A; else steps 1–10 — [`App::vendor_fill_component_list`] (item VW3).
    pub fn fillcomps_fill(&mut self, category: u32, cap: i32) {
        if self.vendor.shop_vendor == 0 {
            self.chat_reply("You need an open vendor.", 0x1A);
            return;
        }
        self.vendor_fill_component_list(category, cap);
    }

    /// `DoFillComponents(argc, argv)` (`ui/chat.md` §2.6): every line at 0x1A.
    pub fn do_fillcomps_parse(&mut self, argv: &[String]) {
        const USAGE: &str = "Please use @help fillcomps for proper usage.";
        if argv.len() > 2 {
            self.chat_reply(USAGE, 0x1A);
            return;
        }
        let Some(w1) = argv.first() else {
            self.fillcomps_fill(CATEGORY_UNDEF, 0);
            return;
        };
        if w1.eq_ignore_ascii_case("clear") {
            self.fillcomps_clear();
            return;
        }
        let category = category_from_word(w1);
        let text = match (category, argv.get(1)) {
            (Some(_), Some(w2)) => w2,
            _ => w1,
        };
        match strtol_whole_i32(text) {
            Some(v) if v < 1 => {
                self.chat_reply("Please specify a value greater than 0.", 0x1A);
            }
            Some(v) => self.fillcomps_fill(category.unwrap_or(CATEGORY_UNDEF), v),
            None => match category {
                Some(c) => self.fillcomps_fill(c, 0),
                None => self.chat_reply("Invalid component type specified.", 0x1A),
            },
        }
    }
}

impl App {
    /// The components list's tree index.
    fn components_list(&self) -> Option<usize> {
        let host = self
            .ui
            .gameplay
            .get_element(crate::play::hud::SUB_COMPONENTS)?;
        self.ui.gameplay.find_in_subtree(host, LIST)
    }

    /// `UIElement_ListBox::SetSelectedItem(row, notify 1)` on the components list: message
    /// 4 (index of the new row, or −1 for none) only when the row changed — the same row is
    /// message `0x43`, which the panel does not answer.
    fn components_set_selected_item(&mut self, list: usize, row: Option<usize>) {
        let Some(wp) = self.ui.wprops else {
            return;
        };
        if !self.ui.gameplay.listbox_select(&wp, list, row) {
            return;
        }
        let index = row.and_then(|r| {
            self.ui
                .gameplay
                .list_items(list)
                .iter()
                .position(|&x| x == r)
        });
        self.components_list_message(index);
    }

    /// `gmSpellComponentUI::ListenToElementMessage`'s message-4 arm (§6.4.3.1): the row index
    /// ≠ 0 (a deselection's −1 passes); with the broadcast flag set and a selected row, a
    /// header → `SetSelectedObject(0, 0)`, a component row → its entry's current first
    /// object; then the flag re-armed.
    fn components_list_message(&mut self, index: Option<usize>) {
        if index == Some(0) {
            return;
        }
        if self.components_broadcast {
            if let Some(i) = index {
                match self.component_rows().get(i) {
                    Some(ComponentRow::Header(_)) => self.set_selected(None),
                    Some(ComponentRow::Entry(e)) if e.first != 0 => {
                        let first = e.first;
                        self.log(&format!(
                            "components row {i} → SetSelectedObject({first:#010x}) (§6.4.3.1)"
                        ));
                        self.set_selected(Some(first));
                    }
                    _ => {}
                }
            }
        }
        self.components_broadcast = true;
    }

    /// The components list's row messages, raised on the PRESS by the ListBox's own
    /// `SetSelectedItem` ([`App::listbox_press`], LISTSEL1): message 4 → the §6.4.3.1 arm
    /// ([`Self::components_list_message`]); `0x43` is not answered. Answers whether `p` is
    /// the components list's.
    pub fn components_row_message(&mut self, p: &ListBoxPress, m: ListBoxMessage) -> bool {
        if Some(p.list) != self.components_list() {
            return false;
        }
        if m == ListBoxMessage::SelectionChanged {
            self.components_list_message(Some(p.index));
        }
        true
    }

    /// `gmSpellComponentUI::RecvNotice_SelectionChanged` (§6.4.3.1): 0 → clear; an owned
    /// component → (unless it is the id already highlighted for) the first row with its
    /// WCID, flag cleared first; anything else → clear if a row is highlighted.
    pub fn components_selection_changed(&mut self, id: u32) {
        let Some(list) = self.components_list() else {
            return;
        };
        let owned_component = (id != 0)
            .then(|| {
                let model = self.session.inventory();
                if !model.owned_by_player(id) {
                    return None;
                }
                let wcid = self.session.objects().find(|o| o.gid.0 == id)?.wcid;
                self.component_category(wcid).map(|_| wcid)
            })
            .flatten();
        let clear = |app: &mut App| {
            app.components_broadcast = false;
            app.components_set_selected_item(list, None);
            app.components_highlight_id = 0;
        };
        match owned_component {
            _ if id == 0 => clear(self),
            Some(wcid) => {
                if id == self.components_highlight_id {
                    return;
                }
                let at = self
                    .component_rows()
                    .iter()
                    .position(|r| matches!(r, ComponentRow::Entry(e) if e.wcid == wcid));
                let row = at.and_then(|i| self.ui.gameplay.list_items(list).get(i).copied());
                if let Some(row) = row {
                    self.components_broadcast = false;
                    self.components_set_selected_item(list, Some(row));
                    self.components_highlight_id = id;
                }
            }
            None => {
                if self.components_highlight_id != 0 {
                    clear(self);
                }
            }
        }
    }
}

/// `MagicEnumMapper::SpellComponentCategoryFromString` (`ui/chat.md` §2.6 step 4): the 18
/// words, case-insensitive.
pub fn category_from_word(w: &str) -> Option<u32> {
    const WORDS: [(&str, u32); 18] = [
        ("Scarab", 0),
        ("Scarabs", 0),
        ("Herb", 1),
        ("Herbs", 1),
        ("PowderedGem", 2),
        ("PowderedGems", 2),
        ("Powder", 2),
        ("Powders", 2),
        ("AlchemicalSubstance", 3),
        ("AlchemicalSubstances", 3),
        ("Potion", 3),
        ("Potions", 3),
        ("Talisman", 4),
        ("Talismans", 4),
        ("Taper", 5),
        ("Tapers", 5),
        ("Pea", 6),
        ("Peas", 6),
    ];
    WORDS
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(w))
        .map(|&(_, c)| c)
}

/// `PSUtils::is_int32(text)` then `strtol(text, 0, 0)` (`ui/chat.md` §2.6 step 5): base 0
/// (`0x`/`0X` hex, a leading `0` octal, else decimal), an optional sign, the WHOLE word the
/// number, and no `ERANGE` (a 32-bit `long`).
pub fn strtol_whole_i32(text: &str) -> Option<i32> {
    let t = text.trim_start_matches([' ', '\t']);
    let (neg, body) = match t.as_bytes().first() {
        Some(b'-') => (true, &t[1..]),
        Some(b'+') => (false, &t[1..]),
        _ => (false, t),
    };
    let (radix, digits) = if body.len() > 2 && (body.starts_with("0x") || body.starts_with("0X")) {
        (16, &body[2..])
    } else if body.len() > 1 && body.starts_with('0') {
        (8, &body[1..])
    } else {
        (10, body)
    };
    if digits.is_empty() || !digits.chars().all(|c| c.is_digit(radix)) {
        return None;
    }
    let mag = i64::from_str_radix(digits, radix).ok()?;
    let v = if neg { -mag } else { mag };
    i32::try_from(v).ok()
}

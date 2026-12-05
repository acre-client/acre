//! Item cells, the selection, drag and drop, drops and shortcuts — `panels.md` §6.18–§6.23 as
//! this client wires them over the live inventory model (moved out of `acre.rs` at the
//! 2026-09-10 split, see [`super`]).

use crate::panels as bind;
use crate::play::app::App;
use crate::play::hud::punched;
use ac_inventory::place;
use ac_proto::items::ItemAction;
use ac_types::ObjectId;
use ac_ui::binding::IconLayers;
use ac_ui::draw::Rect;
use ac_ui::panels;
use ac_ui::tree::UiManager;
use std::collections::HashMap;

/// `UseQuickSlot_<n>` → the well index `gmToolbarUI::UseShortcut` takes. The keymap
/// names the wells **1-based**; `panels.md` §6.22.1's array is 0-based, so the join is
/// `n − 1` — nine on the bare digits (0…8) and five on Alt+5…9 (13…17).
pub fn quickslot_well(name: &str) -> Option<i32> {
    quickslot_key(name)
        .filter(|&(_, use_)| use_)
        .map(|(w, _)| w)
}

/// `gmToolbarUI::ListenToGlobalMessage`'s 36 well arms (`ui/panels.md` §6.22.10, A·R326, item
/// QS2): `UseQuickSlot_N` → `(N − 1, use = true)`, `SelectQuickSlot_N` → `(N − 1, use = false)`,
/// N = 1…18 — quickslots 13–18 are wells 12–17 (no paging).
pub fn quickslot_key(name: &str) -> Option<(i32, bool)> {
    let (rest, use_) = match name.strip_prefix("UseQuickSlot_") {
        Some(r) => (r, true),
        None => (name.strip_prefix("SelectQuickSlot_")?, false),
    };
    let n: i32 = rest.parse().ok()?;
    (1..=bind::shortcuts::SLOTS as i32)
        .contains(&n)
        .then_some((n - 1, use_))
}

/// An item drag in flight (`panels.md` §6.18's consumption law): every UI
/// placement funnels through `ItemHolder`, and what it sends depends on the
/// split strip — a drag of THE selected stack with `splitSize <
/// maxSplitSize` becomes a split, everything else a whole placement.
#[derive(Clone, Copy, Debug)]
pub struct ItemDrag {
    pub object: u32,
    /// The ItemList element and cell the press landed on.
    pub from_element: u32,
    pub from_cell: usize,
    pub press: (i32, i32),
    /// §6.20.1's `DropItemFlags` for the icon being dragged — an ALIAS icon
    /// (a vendor row, a hotbar shortcut, a salvage row) stands for an object
    /// that is somewhere else, and every real drop target refuses one.
    pub icon: bind::drop::DragIcon,
    /// `StartDragandDrop`'s **grab offset**: where inside the cell the item
    /// was picked up. The ghost rides the cursor at this offset — it is not
    /// centred on the tip (`framework.md` §3.12.8 /
    /// `widgets.md` §4.2's `m_dragIcon`).
    pub grab: (i32, i32),
    /// The dragged cell's size, so the ghost draws at the cell's own pixels.
    pub cell: (i32, i32),
    /// `StartDragandDrop` has fired: the press is past the drag threshold and
    /// a drag is LIVE. Until then this is only `m_pcPotentialDragElement`
    /// (`framework.md` §3.12.2 step 3) and the release is still a click.
    pub active: bool,
    /// The hotbar well the drag started from (`m_lastShortcutNumDragged`),
    /// when it started on one.
    pub from_well: Option<i32>,
}

impl ItemDrag {
    /// A drag that stands for a KEYBOARD gesture rather than a mouse one: the
    /// object, and no element, cell, pixel or well behind it.
    ///
    /// `SelectionPickUp` and `--probe-unequip` both need one, and both used to
    /// write these eleven fields out longhand — `run_drop_plan` reads only
    /// `object` for a planner that resolves its own destination.
    pub fn synthetic(object: u32) -> ItemDrag {
        ItemDrag {
            object,
            from_element: 0,
            from_cell: 0,
            press: (0, 0),
            icon: bind::drop::DragIcon {
                object,
                ..Default::default()
            },
            grab: (0, 0),
            cell: (0, 0),
            active: false,
            from_well: None,
        }
    }
}

/// One `GetItemUnderMouse` answer: the ItemList, the cell index, the object
/// that cell shows (an EMPTY cell is still a cell, and is the usual drop
/// target), and the cell's own screen rect.
#[derive(Clone, Copy, Debug)]
pub struct CellHit {
    pub list: u32,
    pub cell: usize,
    pub object: Option<u32>,
    pub rect: Rect,
}

/// `StartDragandDrop`'s drag threshold (`framework.md` §3.12.8): the cursor
/// must have moved so that `dx² + dy² > 15` (≈ 3.9 px) from the press point.
/// The test lives in `StartDragandDrop` — i.e. on the MOVE, arming the drag —
/// not on the release, which is why the ghost appears mid-gesture and a
/// release inside the threshold is still a plain click.
pub const ITEM_DRAG_THRESHOLD_SQ: i32 = 15;

/// `widgets.md` §4.2: `m_dragIcon` **0x10000345** — a separate ItemSlot root
/// instanced as the drag ghost, hidden until a drag.
pub const DRAG_ICON_ROOT: u32 = 0x1000_0345;

/// `ui/actions.md` §4.1 step 4: Give's refusal — the literal ends in a newline.
pub const GIVE_REFUSAL: &str = "You must select a creature or a character to give that to.
";
/// `ui/actions.md` §4.2: Drop's refusal for an unknown or unowned selection.
pub const DROP_REFUSAL: &str = "You must pick that up first";

impl App {
    // ---- item selection, the split strip, and item drags (panels.md §6.18) --------

    /// The objects an item element's cells show, in cell order — the same
    /// lists `InventoryBindings::grid` binds, so a hit test and the draw walk
    /// index the same way. A single-cell element (a paperdoll slot, the
    /// top-pack cell, a hotbar well) answers nothing here; see
    /// [`App::single_cell_object`].
    pub fn cell_objects(&self, element_id: u32) -> Vec<u32> {
        let model = self.session.inventory();
        let Some(player) = self.session.player_id() else {
            return Vec::new();
        };
        // §6.26.3.2 (item LI1): the grid and the column are bound at the first display.
        if !self.display_inventory
            && matches!(
                element_id,
                panels::inventory::CONTENTS_LIST | panels::backpack::CONTAINER_LIST
            )
        {
            return Vec::new();
        }
        match element_id {
            // The same two `CObjectInventory` lists the grid binds
            // (`world/inventory.md` §3.11): the wide grid is `_itemsList`,
            // the column `_containersList` — so a hit test and the draw walk
            // index the same cells.
            panels::inventory::CONTENTS_LIST => crate::panels::apply_pending(
                crate::items::pack_items(model, ObjectId(self.open_container())),
                self.list_pending_cell(element_id),
            ),
            panels::backpack::CONTAINER_LIST => crate::panels::apply_pending(
                crate::items::pack_containers(model, player),
                self.list_pending_cell(element_id),
            ),
            // `panels.md` §6.26.1: the ground container's column and grid (item LT1).
            panels::external::CONTAINER_LIST => {
                let g = self.ground.window;
                if g == 0 {
                    Vec::new()
                } else {
                    crate::panels::apply_pending(
                        crate::items::pack_containers(model, ObjectId(g)),
                        self.list_pending_cell(element_id),
                    )
                }
            }
            panels::external::ITEM_LIST => {
                if self.ground.grid == 0 {
                    Vec::new()
                } else {
                    crate::panels::apply_pending(
                        crate::items::pack_items(model, ObjectId(self.ground.grid)),
                        self.list_pending_cell(element_id),
                    )
                }
            }
            // `panels.md` §6.7: the trade panel's two ItemLists — the panel's own rows
            // (item TR1).
            panels::securetrade::SELF_ITEMS_LIST => self
                .session
                .trade_window()
                .map(|w| w.panel_self.iter().map(|o| o.0).collect())
                .unwrap_or_default(),
            panels::securetrade::OTHER_ITEMS_LIST => self
                .session
                .trade_window()
                .map(|w| w.panel_partner.iter().map(|o| o.0).collect())
                .unwrap_or_default(),
            // `panels.md` §6.6.4: the vendor's stock cells, `m_shopList` (item VW1).
            panels::vendor::SHOP_LIST => self.vendor.listed.clone(),
            // The two basket lists' cells (item VW2).
            panels::vendor::BUY_LIST => self.vendor.buy_cells.clone(),
            panels::vendor::SELL_LIST => self.vendor.sell_cells.clone(),
            // `panels.md` §6.34.3: the salvage list's rows, in add order (item SV1).
            panels::salvage::LIST => self.salvage.rows.clone(),
            // `ui/slumlord.md` §5: the slumlord panel's Buy / Rent rows, in add order (HP1).
            panels::slumlord::BUY_LIST => self.slumlord.buy_rows.clone(),
            panels::slumlord::RENT_LIST => self.slumlord.rent_rows.clone(),
            _ => Vec::new(),
        }
    }

    /// The object a SINGLE-cell item element shows: the player's own pack for
    /// the backpack column's top cell, the covering item for a paperdoll
    /// slot, the bound item for a hotbar well.
    pub fn single_cell_object(&self, element_id: u32) -> Option<u32> {
        let model = self.session.inventory();
        let player = self.session.player_id()?.0;
        if element_id == panels::backpack::TOP_CONTAINER {
            // `AddItem(playerID)` into the top cell happens at the first display (item LI1).
            return self.display_inventory.then_some(player);
        }
        // §6.26.3.2: the ground window's top cell holds the ground object (item LT1).
        if element_id == panels::external::TOP_CONTAINER {
            let g = self.ground.window;
            return (g != 0).then_some(g);
        }
        if let Some(i) = panels::toolbar::SHORTCUT_SLOTS
            .iter()
            .position(|&e| e == element_id)
        {
            let desc = self.session.player_description()?;
            return desc
                .module
                .shortcuts
                .iter()
                .find(|sc| sc.index == i as i32)
                .map(|sc| sc.object);
        }
        let (_, mask) = bind::paperdoll_slot_masks().find(|(el, _)| *el == element_id)?;
        // The same most-bits-covered pick the paperdoll draws with (§6.3).
        let mut hit: Option<(u32, u32)> = None;
        for node in model.objects() {
            if node.weenie.wielder_id != player {
                continue;
            }
            let covered = (node.weenie.location & mask).count_ones();
            if covered == 0 {
                continue;
            }
            let better = match hit {
                None => true,
                Some((c, id)) => covered > c || (covered == c && node.id < id),
            };
            if better {
                hit = Some((covered, node.id));
            }
        }
        hit.map(|(_, id)| id)
    }

    /// `GetItemUnderMouse`: the item cell a hit element + cursor point lands
    /// on — the ItemList (itself or an ancestor of the hit) whose chrome the
    /// §4.2 cells are drawn from, the cell index under the cursor through the
    /// SAME geometry the draw walk uses (`ac_ui::draw::item_cell_rects`), and
    /// the object that cell shows, if any.
    ///
    /// The object is an `Option` on purpose: an EMPTY cell is still a cell,
    /// and it is the usual DROP target — a plain move goes onto a vacant pack
    /// slot or a bare paperdoll slot. Answering `None` for the whole hit
    /// (which this did until the move path landed) makes those two gestures
    /// silently do nothing, and makes a drop on a vacant slot look to
    /// `finish_item_drag` like a drop on the WORLD.
    pub fn item_cell_at(
        &self,
        element: usize,
        at: (i32, i32),
    ) -> Option<(u32, usize, Option<u32>)> {
        self.item_cell_hit(element, at)
            .map(|h| (h.list, h.cell, h.object))
    }

    /// The same hit with its cell RECT, which `StartDragandDrop` needs: the
    /// ghost rides the cursor at the **grab offset**, the point inside the
    /// cell the item was picked up by (`framework.md` §3.12.8).
    pub fn item_cell_hit(&self, element: usize, at: (i32, i32)) -> Option<CellHit> {
        let mut n = Some(element);
        while let Some(k) = n {
            let id = self.ui.gameplay.elements[k].desc.element_id;
            // The spell bar's eight bank lists (one shared id) hold spells, not objects:
            // their cells are the OPEN bank's, mapped as the clicks map them
            // (`App::spellbar_cell_at`, `panels.md` §6.4.2) — one path for the hover too
            // (item SB2). The generic arm below saw no objects for the id and answered
            // cell 0 for every icon.
            if id == crate::play::spellbar::BANK_LIST {
                return self
                    .spellbar_cell_at(element, at)
                    .map(|(cell, rect)| CellHit {
                        list: id,
                        cell,
                        object: None,
                        rect,
                    });
            }
            if let Some(chrome) = self.ui.cell_chrome.get(&id).copied() {
                let el = &self.ui.gameplay.elements[k];
                let objects = self.cell_objects(id);
                let rect = self.ui.gameplay.abs_rect(k);
                if ac_ui::draw::is_single_cell(el, objects.len()) {
                    return Some(CellHit {
                        list: id,
                        cell: 0,
                        object: self.single_cell_object(id),
                        // `widgets.md` §4.2: the cell's own geometry (item FW2).
                        rect: ac_ui::draw::single_cell_rect(el, rect, chrome),
                    });
                }
                for (i, cr) in ac_ui::draw::item_cell_rects(el, rect, chrome, objects.len()) {
                    if at.0 >= cr.x && at.1 >= cr.y && at.0 < cr.x + cr.w && at.1 < cr.y + cr.h {
                        return Some(CellHit {
                            list: id,
                            cell: i,
                            object: objects.get(i).copied(),
                            rect: cr,
                        });
                    }
                }
                return None;
            }
            n = self.ui.gameplay.elements[k].parent;
        }
        None
    }

    /// The descriptor fields `world/inventory.md` §3.16's accessor reads, off
    /// the two live models: the wire's own strings from the object directory,
    /// the stack size and bitfield from the inventory tree. Empty when the
    /// client has never been told about `id`.
    pub fn name_parts(&self, id: u32) -> Option<(String, Option<String>, u32, u32, u32)> {
        // Item UIFRAME1: a keyed read of the object table, not a scan.
        let o = self.session.object(id)?;
        let name = o.name.text().into_owned();
        let plural = o.plural_name.as_ref().map(|p| p.text().into_owned());
        let w = self.session.inventory().get(id).map(|n| n.weenie);
        Some((
            name,
            plural,
            w.map(|w| w.stack_size).unwrap_or(0),
            w.map_or(0, |_| self.session.object_bitfield(id)),
            o.material_type,
        ))
    }

    /// `AppraisalSystem::InqMaterialName` (`world/inventory.md` §3.16 step 3, A·R333): the
    /// salvage panel's `0x27000000` table, `_` → space; `None` for an id it does not name.
    pub fn material_name(&self, material_type: u32) -> Option<&str> {
        self.ui
            .material_names
            .get(&material_type)
            .map(String::as_str)
    }

    /// The name the UI spells an object by — `ACCWeenieObject::GetObjectName`
    /// with `NAME_APPROPRIATE` (`world/inventory.md` §3.16), which is the ONE
    /// accessor every such place goes through: the toolbar's selected-object
    /// label, the item-cell tooltip, the radar's nearest blip, the 3D wrapper.
    ///
    /// It is not a field read. A stack of 2+ spells the **plural**, and when the
    /// server sent none — which is every coin row in the retail corpus — the
    /// client synthesises one by appending `"s"` (or `"es"` after a trailing
    /// `'s'`). That is where *"Pyreals"* comes from.
    ///
    /// An id with NO weenie in the object table spells EMPTY (`ui/panels.md` §6.7.3 item 3,
    /// A·R441: the id-taking `GetObjectName`'s NULL lookup returns the empty string — no
    /// id-as-text, no placeholder; item TP7 (0)).
    pub fn object_name(&self, id: u32) -> String {
        match self.name_parts(id) {
            None => String::new(),
            Some((name, plural, stack_size, bitfield, material_type)) => ac_inventory::object_name(
                &ac_inventory::NameParts {
                    name: &name,
                    plural: plural.as_deref(),
                    stack_size,
                    bitfield,
                    material_type,
                    material: self.material_name(material_type),
                },
                ac_inventory::NameType::Appropriate,
            ),
        }
    }

    /// `gmToolbarUI::HandleSelectionChanged`'s name line (`panels.md` §6.18.1)
    /// — the three arms, composed for `id`.
    ///
    /// The `(of N)` of arm 1 is the player's own `PropertyInt` 20 `CoinValue`,
    /// a server-sent quality: the client never sums coin itself. A failed
    /// resolve prints *"(of 0)"* rather than dropping the clause, which is why
    /// the `Option` is handed straight through.
    pub fn selected_object_line(&self, id: u32) -> String {
        let Some((name, plural, stack_size, bitfield, material_type)) = self.name_parts(id) else {
            return format!("{id:#010x}");
        };
        bind::split::selected_object_line(
            &bind::split::SelectedObject {
                name: &name,
                plural: plural.as_deref(),
                stack_size,
                bitfield,
                material_type,
                material: self.material_name(material_type),
                is_coinstack: self.ui.coinstack_wcid.is_some_and(|coin| {
                    self.session
                        .objects()
                        .find(|o| o.gid.0 == id)
                        .is_some_and(|o| o.wcid == coin)
                }),
                owned_by_player: self.session.inventory().owned_by_player(id),
            },
            self.coin_value(),
        )
    }

    /// `CBaseQualities::InqInt(20)` = `PropertyInt` `CoinValue` off the
    /// process's `PlayerDesc` (`panels.md` §6.18.1). `None` is the failed
    /// resolve, and the caller prints *"(of 0)"* for it.
    pub fn coin_value(&self) -> Option<i64> {
        let me = self.session.player_id()?.0;
        self.session
            .qualities()
            .get(me)
            .and_then(|o| o.qualities.base.props.ints.get(&bind::COIN_VALUE).copied())
            .map(i64::from)
    }

    /// `gmInventoryUI::RecvNotice_SetDisplayInventory` (`ui/panels.md` §6.26.3.2, item LI1),
    /// raised only by `CPlayerSystem::SendLoginCompleteNotification`: **if the column is not
    /// already bound to you** — flush the top cell, `AddItem(playerID)` into it, bind the column
    /// to the player, and `OpenContainer(m_topContainer, playerID)` so the grid shows the main
    /// pack. A later arrival (a teleport's) finds it bound and does nothing. The paperdoll's
    /// `RemakeCharacterInventory` (§6.11.2.1) is the session's half of the same notice.
    pub fn set_display_inventory(&mut self) {
        if self.display_inventory {
            return;
        }
        self.display_inventory = true;
        // `OpenContainer(m_topContainer, playerID)`: the grid on the player's own pack (0 reads
        // as the player, [`bind::open_container`]).
        self.open_container = 0;
        self.item_notice();
        self.log("SetDisplayInventory: the inventory bound to the player (§6.26.3.2)");
    }

    /// [`App::open_container`] resolved against the live model
    /// (`world/inventory.md` §3.14.6): the pack the player has open, or the
    /// player themselves. A pack that leaves the player's inventory — given
    /// away, dropped, destroyed — closes itself here rather than leaving the
    /// grid bound to something the model no longer holds.
    pub fn open_container(&self) -> u32 {
        bind::open_container(self.session.inventory(), self.open_container)
    }

    /// `ACCWeenieObject::SetWaitingState(v)` (`ui/panels.md` §6.20.8, item GS3): the flag
    /// lives on the OBJECT and is stored only on a change, which raises
    /// `ItemAttributesChanged` — every cell showing the object re-runs `UIItem_Update`.
    pub fn set_waiting(&mut self, object: u32, on: bool) {
        let changed = if on {
            self.waiting.insert(object)
        } else {
            self.waiting.remove(&object)
        };
        if changed {
            self.notice_item_attributes(object);
        }
    }

    /// The container a pending-capable list is bound to (`parentContainerID`, `+0x66C`).
    pub fn list_parent(&self, list: u32) -> Option<u32> {
        let player = self.session.player_id()?.0;
        match list {
            panels::inventory::CONTENTS_LIST => Some(self.open_container()),
            panels::backpack::CONTAINER_LIST => Some(player),
            panels::external::CONTAINER_LIST => Some(self.ground.window),
            panels::external::ITEM_LIST => Some(self.ground.grid),
            _ => None,
        }
    }

    /// The list's pending cell as its cells show it: `(item, index, fixed size)`. A list
    /// re-bound to another container since the insert has been flushed
    /// (`ItemList_SetParentContainer` → `ItemList_Flush`, §6.20.8 clear item 2).
    pub fn list_pending_cell(&self, list: u32) -> Option<(u32, usize, i32)> {
        let (item, index, parent) = *self.list_pending.get(&list)?;
        (self.list_parent(list) == Some(parent))
            .then(|| (item, index, self.item_list_cells(list).unwrap_or(-1)))
    }

    /// `ItemList_Flush` + refill on every list the answer touches (§6.20.8 clear item 3):
    /// a move answer rebuilds a list when the item is in it (`ItemList_IsInList` — its
    /// pending cell or any cell it last wrote) or the move's new container is its parent;
    /// a refusal (`ServerSaysAttemptFailed`) when the object is the list's parent or in it.
    pub fn rebuild_lists_for(&mut self, item: u32, container: Option<u32>) {
        let lists: Vec<u32> = self.list_pending.keys().copied().collect();
        for list in lists {
            let Some(&(pitem, _, _)) = self.list_pending.get(&list) else {
                continue;
            };
            let parent = self.list_parent(list);
            let shows = self
                .ui
                .gameplay
                .get_element(list)
                .and_then(|i| self.ui.gameplay.elements[i].item_cells.as_ref())
                .is_some_and(|h| h.idents.contains(&Some(item)));
            if pitem == item || shows || (container.is_some() && parent == container) {
                self.list_pending.remove(&list);
            }
        }
    }

    /// `gmInventoryUI::RecvNotice_ShowPendingInPlayer` (§6.20.8 set item 3): `PlaceInBackpack`
    /// inserts a non-container into the ITEM GRID at index 0 — whatever pack it shows — and
    /// sets it waiting. Its failure arm's `EndPendingInPlayer` undoes it, so only a sent
    /// request leaves one.
    pub fn show_pending_in_player(&mut self, item: u32) {
        let container = self.session.inventory().is_container(item);
        if container {
            return;
        }
        let parent = self.open_container();
        self.list_pending
            .insert(panels::inventory::CONTENTS_LIST, (item, 0, parent));
        self.set_waiting(item, true);
    }

    /// How many cells one of the two bound item lists is padded to —
    /// `panels.md` §6.26.2's size law, now that A·R26 has landed it:
    /// `ItemList_SetParentContainer` is the ONLY event that resizes a list,
    /// and the size it writes is the bound container's **own** capacity —
    /// `_containersCapacity` for a container COLUMN, `_itemsCapacity` for an
    /// item grid. `None` = nothing bound (or an unusable capacity), where the
    /// layout's authored number stands.
    ///
    /// This was [DERIVED] for the wide grid at board defect 26(a) and is now
    /// [CONFIRMED] by §6.26.2, which also adds the two arms that reading
    /// missed: the **column** is sized by `_containersCapacity` (both lists
    /// are the same widget class and only `UI_ItemList_IsContainer` separates
    /// them — so a character with an eighth pack slot draws eight cells where
    /// the layout authors seven), and a container that is **not
    /// `BF_OPENABLE`** and is not you sizes to **zero** — a locked chest
    /// shows nothing, not an empty grid of the authored size.
    ///
    /// The capacity is the wire byte SIGN-EXTENDED (§6.26.2 A·R289, `0xFF` = −1). `< 0` →
    /// `FixedListSize` −1, i.e. `UpdateEmptySlots` pads the list to its width (this shard's
    /// chests send `0xFF` / `0xFF`); `≥ 0` → exactly that many cells, 0 included — a 0 is
    /// never "growable" (item UI2: a −1 chest drew one cell).
    pub fn item_list_cells(&self, list_id: u32) -> Option<i32> {
        let player = self.session.player_id()?.0;
        // §6.26.3.2: the column is bound to YOU (it lists your side packs);
        // the wide grid to whichever container was last opened into it.
        let (container, column) = match list_id {
            panels::inventory::CONTENTS_LIST => (self.open_container(), false),
            panels::backpack::CONTAINER_LIST => (player, true),
            // The ground rig (item LT1): the column bound to the ground object, the grid to
            // whichever container it last opened.
            panels::external::CONTAINER_LIST => (self.ground.window, true),
            panels::external::ITEM_LIST => (self.ground.grid, false),
            _ => return None,
        };
        let node = self.session.inventory().get(container)?;
        // §6.26.2's gate, which runs before the capacity is used at all.
        if container != player
            && place::Flags::openable(self.session.object_bitfield(container)) != Some(true)
        {
            return Some(0);
        }
        let cap = if column {
            node.weenie.containers_capacity_signed()
        } else {
            node.weenie.items_capacity_signed()
        };
        Some(if cap < 0 { -1 } else { cap })
    }

    /// The `MainPackPreferred` PlayerOption (`ui/panels.md` §6.21.2's own
    /// input action `0x1000011D`): when it is on, a pick-up ignores the open
    /// pack and targets the main pack.
    pub fn main_pack_preferred(&self) -> bool {
        self.session
            .player_description()
            .and_then(|d| bind::player_option_value(&d.module, 0x29))
            .unwrap_or(false)
    }

    /// **One click on a container list opens that pack** (`panels.md`
    /// §6.26.3.1 — A1 board defect 56). There is no click handler on the
    /// column's *cell*; the handler is on the **list**.
    /// `UIElement_ItemList::ListenToElementMessage` gates element message
    /// **0x1C** (the press) and switches on the RAW action, so this is the
    /// same message and the same event as the gameplay double-click
    /// (`framework.md` §3.13.3) — not the release-side click that selects.
    /// For action 7 it selects and then, *when the list's own
    /// `UI_ItemList_IsContainer` flag is set and it has a `childList`*
    /// (§6.26.1), re-binds that child grid to the clicked cell's object.
    ///
    /// Two details a reasonable implementation gets wrong:
    ///
    /// - the flag is read off the **property chain**, not a hand-kept list of
    ///   element ids — both lists are the same widget class;
    /// - the child is re-bound **unconditionally** (a click on the
    ///   already-open pack still re-reads and re-fills it), while the
    ///   indicator and the scroll-to-home only move on a change. Here the
    ///   re-read is free — [`App::cell_objects`] rebuilds from the model on
    ///   every compose — so [`App::open_contained_container`]'s
    ///   same-container early return is the change edge and nothing else.
    ///
    /// The **top-container** cell is a container list too, which is why
    /// clicking it takes the grid back to your own main pack.
    pub fn item_list_container_press(&mut self, element: usize) {
        let at = (self.cursor.0 as i32, self.cursor.1 as i32);
        let Some(hit) = self.item_cell_hit(element, at) else {
            return;
        };
        let Some(li) = self.ui.gameplay.get_element(hit.list) else {
            return;
        };
        if !ac_ui::draw::is_container_list(&self.ui.gameplay.elements[li]) {
            return;
        }
        // §6.26.1: a container list with no `childList` has nowhere to push
        // the object, and retail's is inert until the player description
        // arrives and links it.
        if panels::backpack::child_list(hit.list).is_none()
            && panels::external::child_list(hit.list).is_none()
        {
            return;
        }
        // §6.26.3.1 (A·R459): an EMPTY cell carries `itemID` 0, and action 7's FIRST
        // instruction tests it — 0 jumps to the base ListBox tail: no select, no
        // `SetParentContainer` (so no flush), `openItemID`, the indicator and the scroll
        // untouched (item FX16; U1's flush is gone).
        let Some(object) = hit.object else {
            return;
        };
        // The ground window's lists feed ITS grid, never `mOpenContainerID` (§6.26.5).
        if self.ground_container_press(hit.list, object) {
            return;
        }
        self.open_contained_container(object);
    }

    /// §3.15's first post-switch action: `CM_UI::SendNotice_OpenContainedContainer`
    /// — a **local** notice, no wire traffic. It moves the wide grid, its
    /// caption, the hit test and `PlaceInBackpack`'s hint onto that pack.
    pub fn open_contained_container(&mut self, pack: u32) {
        let now = bind::open_container(self.session.inventory(), pack);
        if self.open_container == now {
            return;
        }
        self.open_container = now;
        self.item_notice();
        // `ItemList_OpenContainer` / `ScrollToHome` (`widgets.md` §4.3.1 item 6): a DIFFERENT
        // container opened → the contents list `ScrollToShow(0)`, if it has rows (item SP2).
        let rows = self.cell_objects(panels::inventory::CONTENTS_LIST).len();
        if rows > 0 {
            self.item_list_scroll_to_show(panels::inventory::CONTENTS_LIST, rows, 0);
        }
        // Its contents are a different list of a different length: the grid's
        // paper size, and so its bar, have to be re-published before the next
        // hit test reads a cell rect (`widgets.md` §4.8).
        self.log(&format!(
            "open the pack view of {} (§3.15 post-switch 1)",
            self.object_name(now)
        ));
    }

    /// THE selection changed (`gmToolbarUI::HandleSelectionChanged` +
    /// `ClientCombatSystem::RecvNotice_SelectionChanged`): the health
    /// subscription follows it (`QueryHealth(new)` / `QueryHealth(0)`,
    /// `messages-outbound.md` §3.9.6, which also cancels auto-repeat), and
    /// §6.18's strip resets off the newly selected object.
    pub fn set_selected(&mut self, sel: Option<u32>) {
        let now = sel;
        // §6.21.4 step 1: with `force = 0`, re-selecting what is already
        // selected does **nothing at all** — not even a repaint. It is
        // `smartbox::selection_changes` so that the gate asks the production body
        // (§6.24.5: the repeat right-click's examine still runs, its select does not).
        if !crate::panels::smartbox::selection_changes(
            self.selected.as_ref().map_or(0, |(g, _)| *g),
            now.unwrap_or(0),
        ) {
            return;
        }
        // The name line is composed by `HandleSelectionChanged` below, not here.
        let sel = sel.map(|id| (id, String::new()));
        // §6.21.4 step 4: on a real change `prevSelectedID = old`
        // **unconditionally, including when `old == 0`** — so selecting from
        // nothing CLEARS the slot rather than leaving an older id in it. (The
        // "last non-zero" shadow `prevSelectedValidID` is written twice and
        // read nowhere in either build; it is deliberately not implemented.)
        let old = self.selected.as_ref().map_or(0, |(g, _)| *g);
        self.prev_selected = self.selected.take();
        self.selected = sel;
        self.item_notice();
        // Item UIFRAME1: `SelectionChanged` is a notice (§6.5's `UpdateSwearButton`).
        self.ui_notice();
        // §6.21.4 step 5: `GenItemHolder::SetSelectedItem_s(old, new)` — its
        // `CPlayerSystem` listener is the range watch (item SL2, §6.21.5.1 item 5).
        self.player_system_set_selected_item(old, now.unwrap_or(0));
        for a in self
            .session
            .combat_mut()
            .on_selection_changed(now.map(ObjectId))
        {
            let step = self.session.send_combat_action(&a);
            let _ = self.emit(&step);
        }
        self.handle_selection_changed();
        // `ClientCombatSystem::RecvNotice_SelectionChanged` → `UpdateTargetTracking`
        // (`render/camera.md` §3.12.1, item CB3).
        self.update_target_tracking();
        // §6.9.6.1(a): `VividTargetIndicator` hears `SelectionChanged` too.
        self.vivid_set_selected();
        self.examination_selection_changed(now);
        // `gmFellowshipUI::RecvNotice_SelectionChanged` (`panels.md` §6.5.1 item 4).
        self.fellowship_selection_changed();
        // `gmMainChatUI::RecvNotice_SelectionChanged` (`ui/chat.md` §5.4.2 item 3, TALKF1).
        self.talk_focus_selection_changed();
        // `gmSpellComponentUI::RecvNotice_SelectionChanged` (`panels.md` §6.4.3.1, item CP2).
        self.components_selection_changed(now.unwrap_or(0));
        // `gmVendorUI::RecvNotice_SetSelectedItem` (`panels.md` §6.6.4, item VW1).
        self.vendor_selection_changed();
        // `panels.md` §6.28.5: `gmPaperDollUI::RecvNotice_SetSelectedItem` — any non-zero
        // new selection, wherever it came from, flashes the doll.
        if let Some(id) = now {
            self.begin_doll_flash(id);
        }
        // `ClientCombatSystem::RecvNotice_SelectionChanged`'s tail — `AutoTarget` on a lost
        // selection (`panels.md` §6.11.6.4, item CB4).
        self.selection_changed_auto_target();
    }

    /// **Item SL1** — `ACCWeenieObject::Remove`'s selection half (`panels.md` §6.21.5,
    /// the stale-target rule): when the object leaving the weenie table IS the
    /// selection, `selectedID = 0` and `prevSelectedID = the dead id`, then the
    /// `SelectionChanged` broadcast — which is exactly [`App::set_selected`]`(None)`
    /// (§6.21.4 step 4 pushes the outgoing id into the slot). Any other object's
    /// removal leaves the selection alone (`messages-inbound.md` §3.8.3: *"clears the
    /// selection if the removed object was selected"*).
    ///
    /// `Remove`'s callers are a closed pair (`messages-outbound.md` §3.7.4.3's writer table):
    /// `ObjectBeingDeleted` — every `CObjectMaint::DeleteObject`, which here is
    /// [`crate::Event::ObjectTornDown`] (the server's `ObjectDelete`, the 25 s lost-object
    /// sweep, and a create that replaces a held id) — and `ServerSaysRemove`
    /// (`0x0024 RemoveObject`). A `0xF74A` pick-up is neither: the selection survives it.
    /// The remembered id is NOT dropped — `SelectionPreviousSelection` re-selects the
    /// dead (§6.21.5), so P after a retirement selects an id nothing resolves.
    pub fn selection_object_removed(&mut self, gid: u32) {
        if self.selected.as_ref().map(|(g, _)| *g) != Some(gid) {
            return;
        }
        self.log(&format!(
            "selection {gid:#010x} removed — retired (§6.21.5 ACCWeenieObject::Remove)"
        ));
        // `Remove` raises `beingRemoved` around the notice (§6.11.6.4): the dying object
        // is skipped by the `AutoTarget` the notice may run.
        self.being_removed = Some(gid);
        self.set_selected(None);
        self.being_removed = None;
    }

    /// `gmToolbarUI::HandleSelectionChanged`'s well half (`panels.md` §6.1.2, item
    /// D3): [`bind::well::Well::selection_changed`] over the live objects — the
    /// selection's stack, bitfield, pet owner, `ObjectIsAttackable` and
    /// `IsOwnedByPlayer` — then every query it returns onto the wire, and the two
    /// meters onto the tree.
    pub fn well_selection_changed(&mut self) {
        let id = self.selected.as_ref().map_or(0, |(g, _)| *g);
        let sel = self.well_facts(id);
        let queries = self.well.selection_changed(id, sel);
        self.send_well_queries(&queries);
        self.apply_well();
    }

    /// What §6.1.2's four arms read of `id`; `None` when nothing resolves it.
    pub fn well_facts(&self, id: u32) -> Option<bind::well::Selected> {
        if id == 0 {
            return None;
        }
        let me = self.session.player_id().map_or(0, |i| i.0);
        let facts = |gid: u32| {
            self.session
                .objects()
                .find(|o| o.gid.0 == gid)
                .map(|o| bind::well::AttackFacts {
                    object_type: o.object_type,
                    bitfield: self.session.object_bitfield(o.gid.0),
                    pet_owner: o.pet_owner.unwrap_or(0),
                })
        };
        let object = facts(id);
        let node = self.session.inventory().get(id);
        if object.is_none() && node.is_none() {
            return None;
        }
        let player_bitfield = facts(me).map_or(0, |f| f.bitfield);
        Some(bind::well::Selected {
            stack_size: node.map_or(0, |n| n.weenie.stack_size),
            bitfield: object.map_or(0, |f| f.bitfield),
            pet_owner: object.map_or(0, |f| f.pet_owner),
            attackable: bind::well::object_is_attackable(id, me, object, player_bitfield),
            owned: self.session.inventory().owned_by_player(id),
        })
    }

    /// The well's sends, in order, through the one wire path each: `QueryHealth`
    /// through the combat model's subscription (`CombatModel::query_health`),
    /// `QueryItemMana` as its GameAction (§3.9.6's twin).
    pub fn send_well_queries(&mut self, queries: &[bind::well::WellQuery]) {
        for q in queries {
            #[cfg(feature = "probes")]
            self.d3_note(format!("sent {q:?}"));
            let step = match *q {
                bind::well::WellQuery::Health(id) => {
                    let a = self
                        .session
                        .combat_mut()
                        .query_health((id != 0).then_some(ObjectId(id)));
                    self.session.send_combat_action(&a)
                }
                bind::well::WellQuery::ItemMana(id) => self
                    .session
                    .send_action(&ac_proto::outbound::ActionPayload::QueryItemMana { object: id }),
            };
            let _ = self.emit(&step);
        }
    }

    /// The two meters onto the hosted tree — [`bind::well::apply`], the one writer.
    pub fn apply_well(&mut self) {
        bind::well::apply(&mut self.ui.gameplay, &self.well);
    }

    /// §6.1.2's two notices on an inbound event: `0x01C0` →
    /// `RecvNotice_UpdateObjectHealth`, `0x0264` → `RecvNotice_UpdateItemMana`
    /// (a `success` 0 answer unsubscribes and leaves the meter hidden).
    pub fn well_hears(&mut self, ev: &crate::Event) {
        match ev {
            crate::Event::CombatEvent { reflection, .. } => {
                if let ac_combat::Reflection::TargetHealth { object, health, .. } =
                    reflection.as_ref()
                {
                    #[cfg(feature = "probes")]
                    self.d3_note(format!("0x01C0 {:#010x} {health:.3}", object.0));
                    if self.well.update_health(object.0, *health) {
                        self.apply_well();
                    }
                }
            }
            crate::Event::ItemMana {
                object,
                fraction,
                success,
            } => {
                #[cfg(feature = "probes")]
                self.d3_note(format!(
                    "0x0264 {object:#010x} {fraction:.3} success {success}"
                ));
                let before = self.well;
                let unsub = self.well.update_mana(*object, *fraction, *success);
                if let Some(q) = unsub {
                    self.send_well_queries(&[q]);
                }
                if self.well != before {
                    self.apply_well();
                }
            }
            _ => {}
        }
    }

    /// `VividTargetIndicator::SetSelected(selectedID)` (`panels.md` §6.9.6.1(a),
    /// item D2): the filtered id `SmartBox::SetTargetObjectID` receives —
    /// [`bind::vivid::filter_selection`] over the live model. Re-run on
    /// `SelectionChanged` ([`App::set_selected`]) and on the inbound events the
    /// spec names ([`App::vivid_hears`]).
    ///
    /// Item PIPS2: with a filtered id of 0 both indicator elements are `SetVisible(0)`
    /// HERE, at the clear (§6.9.6.1(a)) — `RenderNormalMode` hands `OnDraw` nothing for a
    /// null target (§6.9.6), so the hide is `SetSelected`'s own and needs no world frame
    /// (a tunnel frame has none). A non-zero id shows nothing here; `OnDraw` does.
    pub fn vivid_set_selected(&mut self) {
        let id = self.selected.as_ref().map_or(0, |(g, _)| *g);
        let me = self.session.player_id().map_or(0, |i| i.0);
        self.vivid_target = bind::vivid::filter_selection(self.session.inventory(), me, id);
        if self.vivid_target == 0 {
            self.vivid_hide_both();
        }
    }

    /// The selection indicator's two elements — the on-screen container and the
    /// off-screen pointer — both `SetVisible(0)` (§6.9.6's disabled / display-off /
    /// target-0 row; §6.9.6.1(a)'s filtered id 0).
    pub fn vivid_hide_both(&mut self) {
        use bind::vivid::elements as ve;
        let g = &mut self.ui.gameplay;
        if let Some(container) = g.get_element(ve::BOX) {
            g.set_visible(container, false);
        }
        if let Some(pointer) = g.get_element(ve::POINTER) {
            g.set_visible(pointer, false);
        }
    }

    /// §6.9.6.1(a)'s re-run list, on an inbound event already applied to the
    /// model: a `ServerSaysMoveItem` for the selected id (the four answers
    /// `messages-inbound.md` §3.8 routes to it — `0x0022`, `0x0023`, `0x0024`,
    /// `0x019A` — and a notify-flagged descriptor, [`crate::Event::DescriptorMovedItem`],
    /// `world/inventory.md` §3.10), any quality change of the selected object, and
    /// `PlayerDescReceived`. This client has no notice bus, so the events are
    /// heard here, once per inbound datagram's event list.
    pub fn vivid_hears(&mut self, ev: &crate::Event) {
        let sel = self.selected.as_ref().map_or(0, |(g, _)| *g);
        if bind::vivid::set_selected_reruns(ev, sel) {
            self.vivid_set_selected();
        }
    }

    /// `ItemHolder::IsTargetCompatibleWithTargetingObject` for the object under
    /// the pointer — §6.23.2's per-frame preview, which is the same gate
    /// §6.23.5 will run on the click (`place::target_compatible_with_object`),
    /// read for its verdict only and with nothing sent.
    pub fn target_preview_is_compatible(&self) -> bool {
        let Some(target) = self.pick_world_object() else {
            return false;
        };
        let types: HashMap<u32, u32> = self
            .session
            .objects()
            .map(|o| (o.gid.0, o.object_type))
            .collect();
        let trades: HashMap<u32, u32> = self
            .session
            .inventory()
            .objects()
            .map(|n| (n.id, self.trade_state_of(n.id)))
            .collect();
        let item_type = move |id: u32| types.get(&id).copied().unwrap_or(0);
        let trade_state = move |id: u32| trades.get(&id).copied().unwrap_or(0);
        let hook = |_: u32| ac_inventory::place::Hook::default();
        let wcids: HashMap<u32, u32> = self.session.objects().map(|o| (o.gid.0, o.wcid)).collect();
        let same_kind = move |a: u32, b: u32| match (wcids.get(&a), wcids.get(&b)) {
            (Some(&x), Some(&y)) => x != 0 && x == y,
            _ => false,
        };
        let ctx = self.place_ctx(&item_type, &trade_state, &hook, &same_kind);
        matches!(
            place::target_compatible_with_object(&ctx, target, self.targeting_object),
            place::TargetGate::Ok { .. }
        )
    }

    /// `gmToolbarUI::HandleSelectionChanged` (`panels.md` §6.18 + §6.18.1),
    /// whole, over the live M6 model.
    ///
    /// In the body's own order: reset the name and the meters, hide the box and
    /// slider, `splitSize = maxSplitSize = 1`; **then write the name line**
    /// (§6.18.1 — the three arms, and the only place the coinstack diverges);
    /// then, if the selected object stacks ≥ 2, `maxSplitSize = _stackSize` and
    /// `splitSize` the FULL stack — except an item sitting in the OPEN vendor's
    /// stock whose ITEM_TYPE is in the 0x0DC41CB0 mask, which defaults to 1 —
    /// and show the strip.
    ///
    /// The A·R41 correction is load-bearing here: a player-owned coin stack does
    /// **not** skip that tail. The coin test picks the name text and nothing
    /// else, so a Pyreal stack is splittable exactly like any other stack.
    pub fn handle_selection_changed(&mut self) {
        let (stack, in_vendor_stock, item_type) = match self.selected.as_ref().map(|(g, _)| *g) {
            // A listed vendor stock cell (`panels.md` §6.6.6 item 1, item VW1): the stock
            // object is materialised from its descriptor and is not in the M6 tree — its
            // `_stackSize` is the display stack the stock-cell law wrote (§6.6.4 item 3).
            Some(id) if self.vendor.listed.contains(&id) => self
                .session
                .objects()
                .find(|o| o.gid.0 == id)
                .map_or((0, false, 0), |o| {
                    (u32::from(o.stack_size.unwrap_or(0)), true, o.object_type)
                }),
            Some(id) => match self.session.inventory().get(id) {
                Some(n) => {
                    // The ITEM_TYPE lives on the create (the flat object
                    // directory keeps it); the stack and container on the M6
                    // node the events maintain.
                    let vendor = self.session.vendor_model().vendor();
                    let item_type = self
                        .session
                        .objects()
                        .find(|o| o.gid.0 == id)
                        .map(|o| o.object_type)
                        .unwrap_or(0);
                    (
                        n.weenie.stack_size,
                        vendor.is_some_and(|v| n.weenie.container_id == v),
                        item_type,
                    )
                }
                None => (0, false, 0),
            },
            None => (0, false, 0),
        };
        // The name line, before the tail — §6.18.1's three arms.
        if let Some((id, line)) = self.selected.as_ref().map(|(g, _)| *g).map(|id| {
            let line = self.selected_object_line(id);
            (id, line)
        }) {
            self.selected = Some((id, line));
            self.item_notice();
        }
        // `m_pSelObjectName` 0x1000019F: reset, then the name line — written through (item
        // DD1 stage 2).
        let name = self
            .selected
            .as_ref()
            .map_or_else(String::new, |(_, n)| n.clone());
        self.write_text_by_id(panels::toolbar::SEL_NAME, Some(name));
        // §6.1.2: the well's half of the same handler — hide + unsubscribe the
        // visible meter, then the four-arm query choice.
        self.well_selection_changed();
        self.split =
            bind::split::SplitStrip::on_selection_changed(stack, in_vendor_stock, item_type);
        self.item_notice();
        self.set_split_draft(self.split.split_size.to_string());
        let has = self.selected.is_some();
        let field = self.ui.gameplay.get_element(panels::toolbar::SEL_FIELD);
        let before = field.map(|f| self.ui.gameplay.elements[f].cur_state);
        self.ui.set_stack_strip(&self.split, has, true);
        let after = field.map(|f| self.ui.gameplay.elements[f].cur_state);
        // §6.1.1: entering `0x1000000B`/`0x1000000C` starts that state's own
        // two-entry program — `Pause(0.25, 0.25)`, then the `State` media that
        // leaves it again. With nothing selected the Field is in state 0 and
        // there is nothing to leave. Item LK1 — `widgets.md` §3.4: a `SetState` into the state
        // the Field is ALREADY in does nothing at all, so its program is not Reset — a
        // reselect inside the 0.25 s leaves the running Pause where it was.
        if after != before {
            self.sel_field_flash_until = after
                .and_then(bind::split::sel_field_idle_state)
                .map(|_| self.now() + bind::split::SEL_FIELD_FLASH);
        }
    }

    /// §6.18.1's **refresh law**: `gmToolbarUI::RecvNotice_ItemAttributesChanged`
    /// re-runs the handler only when the changed object **is** the selection and
    /// its `_stackSize` (0 read as 1) differs from `GenItemHolder::maxSplitSize`.
    /// (The other repainter, `RecvNotice_UpdateToolbarSelectionDisplay`, is an
    /// eleven-byte tail-jump straight into the same handler.)
    ///
    /// Retail hears this as a notice; this client has no notice bus, so the same
    /// condition is evaluated once per inbound datagram. [DERIVED — item SD1: the
    /// notice's raisers are not all stated (`DeclareValid` is one, `panels.md` §6.21);
    /// a stack changed and restored within one datagram re-runs nothing here.] It is the condition
    /// that matters: **nothing subscribes to `CoinValue`**, so spending or
    /// gaining coin while a coin stack stays selected and unchanged leaves the
    /// `(of N)` on screen stale until the selection or that stack's size
    /// changes. That staleness is retail's and is reproduced, not fixed.
    pub fn item_attributes_changed(&mut self) {
        let Some(id) = self.selected.as_ref().map(|(g, _)| *g) else {
            return;
        };
        // The object's own `_stackSize`: the M6 node's, or — for a vendor stock object,
        // which is not in the M6 tree — the materialised object's (item VW2; reading the
        // tree alone saw 0 → 1 ≠ the stack and reset the split on every datagram).
        let size = self.vendor_facts(id).stack.max(1);
        if size == self.split.max_split_size {
            return;
        }
        self.handle_selection_changed();
    }

    /// `CM_UI::SendNotice_StackSliderChanged` (§6.18's slider law): the
    /// element-message-0xA broadcast carries `trunc(p·1000)`, and
    /// `splitSize = clamp(1 + trunc(param · max / 1000), 1, max)`. The entry
    /// box is rewritten from it.
    pub fn on_stack_slider(&mut self, element: usize, param: u32) {
        if self.ui.index_of(panels::toolbar::STACK_SLIDER) != Some(element) || !self.split.shown {
            return;
        }
        if self.split.on_slider(param) {
            self.set_split_draft(self.split.split_size.to_string());
            // `0x4DD264` → the vendor's `UpdateItemsUI` (§6.6.6 item 3).
            self.vendor_split_changed();
            self.log(&format!(
                "split {} / {}",
                self.split.split_size, self.split.max_split_size
            ));
        }
    }

    /// The entry box's text — the field the ONE edit route types into (item ED2); the
    /// committed `splitSize` while nothing has written it.
    pub fn split_draft(&self) -> String {
        self.text_field_text(panels::toolbar::STACK_ENTRY)
            .map_or_else(|| self.split.split_size.to_string(), str::to_string)
    }

    /// `SetText` on the entry box (`L"%d"` from the selection handler, the slider, a clamp).
    pub fn set_split_draft(&mut self, text: String) {
        if let Some(e) = self.ui.index_of(panels::toolbar::STACK_ENTRY) {
            self.set_field_text(e, text);
        }
    }

    /// Whether the entry box holds the keyboard focus.
    pub fn split_focused(&self) -> bool {
        self.ui
            .index_of(panels::toolbar::STACK_ENTRY)
            .is_some_and(|e| self.ui.gameplay.focus() == Some(e))
    }

    /// The entry box lost focus (element message 0x2F / 0, `panels.md` §6.18, A·R242):
    /// `wcstoul(text, NULL, 0)`, 0 → 1, capped at the stack; the box rewritten ONLY when
    /// the value was clamped; `splitSize` stored and the slider re-positioned.
    pub fn commit_split_entry(&mut self) {
        if !self.split.shown {
            return;
        }
        let draft = self.split_draft();
        let before = self.split.split_size;
        if let Some(clamped) = self.split.on_entry_commit(&draft) {
            self.set_split_draft(clamped);
        }
        if self.split.split_size != before {
            self.vendor_split_changed();
        }
        let has = self.selected.is_some();
        self.ui.set_stack_strip(&self.split, has, false);
    }

    /// `RecvNotice_SplitStack(id)` — the `SelectionSplitStack` action
    /// (0x1000002D, keymap T): with THE selected object a stack of ≥ 2,
    /// `Activate` + `TakeFocus` + `SelectAll` the entry box.
    pub fn focus_split_entry(&mut self) {
        if !self.split.shown {
            self.log("SelectionSplitStack: no stack selected");
            return;
        }
        // `Activate` + `TakeFocus`; the box's own 0x2F / 1 listener selects all (§6.18).
        if let Some(i) = self.ui.index_of(panels::toolbar::STACK_ENTRY) {
            self.keyboard_focus_to_ui(i);
            self.sync_focus_edges();
        }
        self.log(&format!(
            "split stack: {} of {} (type a number, Enter commits, Escape resets)",
            self.split.split_size, self.split.max_split_size
        ));
    }

    /// `framework.md` §3.12.2 step 3: a `SelectLeft` press over an item cell
    /// arms `m_pcPotentialDragElement` and records the press point. It does
    /// **not** start a drag — [`App::start_item_drag`] does that, on the
    /// first move that clears the threshold.
    pub fn arm_item_drag(&mut self, element: usize) {
        let at = (self.cursor.0 as i32, self.cursor.1 as i32);
        // Only a cell that HOLDS something can start a drag — and never one of a list
        // authoring `UI_ItemList_AllowDragging` 0 (`panels.md` §6.6.4: the vendor's stock
        // and buy lists, item VW1).
        let allow = self.ui.mp.name_id(b"UI_ItemList_AllowDragging");
        self.drag = self.item_cell_hit(element, at).and_then(|hit| {
            let object = hit.object?;
            let list = self.ui.index_of(hit.list)?;
            let refuses = allow.is_some_and(|p| {
                matches!(
                    self.ui.gameplay.elements[list].inq_property(p),
                    Some(ac_dat::uilayout::PropValue::Bool(false))
                        | Some(ac_dat::uilayout::PropValue::Integer(0))
                )
            });
            if refuses {
                return None;
            }
            Some(ItemDrag {
                object,
                from_element: hit.list,
                from_cell: hit.cell,
                press: at,
                icon: self.drag_icon_for(hit.list, object),
                // The GRAB OFFSET — where inside the cell it was picked up.
                grab: (at.0 - hit.rect.x, at.1 - hit.rect.y),
                cell: (hit.rect.w, hit.rect.h),
                active: false,
                from_well: self.hotbar_well_of(hit.list),
            })
        });
    }

    /// §6.20.1 `InqDropIconInfo`: what the drag icon is carrying. A hotbar
    /// well hands out an **alias** (`DROPITEM_IS_SHORTCUT`) — the icon stands
    /// for an object that lives in a pack — and a pack cell hands out
    /// `DROPITEM_IS_CONTAINER` when the object is one.
    pub fn drag_icon_for(&self, list: u32, object: u32) -> bind::drop::DragIcon {
        let mut flags = 0;
        if panels::toolbar::SHORTCUT_SLOTS.contains(&list) {
            flags |= bind::drop::flags::IS_SHORTCUT;
        }
        let model = self.session.inventory();
        let container = model
            .get(object)
            .map(|n| n.weenie.container_id)
            .unwrap_or(0);
        if model.is_container(object) {
            flags |= bind::drop::flags::IS_CONTAINER;
        }
        if container != 0 && self.session.vendor_model().vendor() == Some(container) {
            flags |= bind::drop::flags::IS_VENDOR;
        }
        // `panels.md` §6.6.6 item 7 (A·R539, EXA1): `PrepareDragIcon` copies the LIST's own
        // vendor byte, and the Selling list `0x100000CE` has `IsVendor` 1 — so a row dragged
        // out of the sale is a vendor alias every target refuses, the 3-D view included. The
        // item stays in the pack (it was dropping on the ground).
        if list == panels::vendor::SELL_LIST {
            flags |= bind::drop::flags::IS_VENDOR;
        }
        // `panels.md` §6.34.2: a salvage row dragged anywhere carries `DROPITEM_IS_SALVAGE`,
        // an alias every real target refuses (§6.20.1).
        if list == panels::salvage::LIST {
            flags |= bind::drop::flags::IS_SALVAGE;
        }
        bind::drop::DragIcon {
            object,
            container,
            flags,
        }
    }

    /// The hotbar well an element id is, if it is one.
    pub fn hotbar_well_of(&self, element: u32) -> Option<i32> {
        panels::toolbar::SHORTCUT_SLOTS
            .iter()
            .position(|&e| e == element)
            .map(|i| i as i32)
    }

    /// §6.20.5's own test: `gmToolbarUI::HandleDropRelease` matches the element the
    /// drop landed on against `m_shortcutSlots` **by ancestry**. So a release anywhere
    /// inside a well — on its cell art, on its badge overlay, or on the bare element
    /// of an empty one — is a release on that well.
    pub fn hotbar_well_under(&self, element: usize) -> Option<i32> {
        let mut n = Some(element);
        while let Some(k) = n {
            let id = self.ui.gameplay.elements[k].desc.element_id;
            if let Some(w) = self.hotbar_well_of(id) {
                return Some(w);
            }
            n = self.ui.gameplay.elements[k].parent;
        }
        None
    }

    /// `UIElementManager::StartDragandDrop(elem, grab_x, grab_y)`
    /// (`framework.md` §3.12.8), called from the MOVE handler (§3.12.4): with
    /// a potential drag armed and `SelectLeft` still in progress, the drag
    /// goes live once `dx² + dy² > 15`. **The threshold lives here, not on
    /// the release** — which is what makes the ghost appear mid-gesture.
    pub fn start_item_drag(&mut self) {
        self.start_doll_drag();
        let at = (self.cursor.0 as i32, self.cursor.1 as i32);
        // Was the drag ALREADY live before this move? Only the arming edge runs
        // §6.22.3's pick-up removal.
        let armed_shortcut = self.drag.is_some_and(|d| d.active);
        let live = match self.drag.as_mut() {
            Some(d) => {
                if !d.active {
                    let (dx, dy) = (at.0 - d.press.0, at.1 - d.press.1);
                    if dx * dx + dy * dy > ITEM_DRAG_THRESHOLD_SQ {
                        d.active = true;
                    }
                }
                d.active
            }
            None => false,
        };
        if live {
            // §6.22.3: `RecvNotice_ItemListBeginDrag` removes a shortcut ON PICK-UP,
            // not on release — the well is vacated and `0x019D(n)` goes out the moment
            // the drag arms. Drop it nowhere afterwards and the shortcut is simply
            // gone, which is retail.
            if !armed_shortcut {
                // Item UM4: `StartDragandDrop`'s ghost takes its image now — its link.
                self.item_ghost_hold();
                // `panels.md` §6.20.8 set item 1 (item GS3): `ItemList_BeginDrag` sets the
                // item's waiting flag before `StartDragandDrop` — not for a vendor, salvage or
                // shortcut list (their drags carry an alias bit). The source cell keeps its
                // item and ghosts at once.
                if let Some(d) = self.drag.filter(|d| !d.icon.is_alias()) {
                    self.set_waiting(d.object, true);
                }
                // `panels.md` §6.20.7 (b): `ItemList_BeginDrag` selects the dragged item if
                // its cell is not already selected, THEN `StartDragandDrop` — a live drag's
                // item is always the selection (item GS2). A hotbar well's drag is §6.22.3's
                // shortcut pick-up, not this list body.
                if let Some(d) = self.drag.filter(|d| d.from_well.is_none()) {
                    if self.selected.as_ref().map(|(g, _)| *g) != Some(d.object) {
                        let name = self.object_name(d.object);
                        self.log(&format!(
                            "selected: {name} ({:#010x}) — ItemList_BeginDrag",
                            d.object
                        ));
                        self.set_selected(Some(d.object));
                    }
                }
                // `panels.md` §6.6.6 item 7: `RecvNotice_ItemListBeginDrag` from the Selling
                // list takes the cell out of the basket (item VW2).
                if let Some(d) = self
                    .drag
                    .filter(|d| d.from_element == panels::vendor::SELL_LIST)
                {
                    self.vendor_sell_drag_out(d.object);
                }
                // `panels.md` §6.34.4: `RecvNotice_ItemListBeginDrag` on the salvage list —
                // `RemoveItem` of the row AT THE START of the drag (item SV1).
                if let Some(d) = self
                    .drag
                    .filter(|d| d.from_element == panels::salvage::LIST)
                {
                    self.salvage_remove_item(d.object);
                }
                // `ui/slumlord.md` §5.3 (HP1): `RecvNotice_ItemListBeginDrag` on the CURRENT
                // list — the row leaves at the start of the drag.
                if let Some(d) = self.drag.filter(|d| {
                    d.from_element == panels::slumlord::BUY_LIST
                        || d.from_element == panels::slumlord::RENT_LIST
                }) {
                    self.slumlord_begin_drag(d.from_element, d.object);
                }
                if let Some(from) = self.drag.and_then(|d| d.from_well) {
                    let changes = self
                        .session
                        .player_description()
                        .map(|d| bind::shortcuts::begin_shortcut_drag(&d.module, from))
                        .unwrap_or_default();
                    if !changes.is_empty() {
                        self.apply_shortcut_changes(&changes);
                        self.log(&format!("shortcut picked up out of well {from}"));
                    }
                }
            }
            // The ghost rides the cursor: recompose on every move.
        }
    }

    /// `IconData::RenderIcons` per known object (`widgets.md` §4.2) — the icon
    /// DID to draw plus its composite layers, keyed by object id.
    pub fn rendered_icons(&self) -> HashMap<u32, (u32, IconLayers)> {
        let me = self.session.player_id().map(|i| i.0).unwrap_or(0);
        self.session
            .objects()
            .filter_map(|o| Some((o.gid.0, self.ui.render_icon(o, o.gid.0 == me)?)))
            .collect()
    }

    /// The drag ghost's draw item, if a drag is live.
    ///
    /// `widgets.md` §4.2 splits `IconData::RenderIcons` into two surfaces, and
    /// the ghost is **surface 1** — the icon Blit_Normal plus the wire's
    /// custom overlay, with the effects `ReplaceColor` applied — *not* the
    /// full cell composite: no ITEM_TYPE underlay, no custom underlay, no
    /// slot chrome. It draws **Blit_Normal** (`framework.md` §3.12.8.1 item 4): the
    /// ghost is a CLONE of the hidden source `0x10000345`, and `MatchElement`
    /// copies the image but never the source's `Blit_3Alpha` (§6.28.6's
    /// `PrepareDragIcon` sets it on the source, which is never drawn) — so the
    /// icon lands on the ghost's own surface texel for texel, alpha included.
    /// [`Self::drag_ghost_items`] is what the frame draws.
    pub fn drag_ghost(
        &self,
        rendered: &HashMap<u32, (u32, IconLayers)>,
    ) -> Option<ac_ui::draw::DrawItem> {
        let d = self.drag.filter(|d| d.active)?;
        let (surface, layers) = rendered.get(&d.object).copied()?;
        let (w, h) = match self.ui.drag_ghost_cell {
            Some(c) => (c.0, c.1),
            None => d.cell,
        };
        let at = (self.cursor.0 as i32, self.cursor.1 as i32);
        Some(ac_ui::draw::DrawItem::Icon {
            element: DRAG_ICON_ROOT,
            rect: Rect {
                x: at.0 - d.grab.0,
                y: at.1 - d.grab.1,
                w,
                h,
            },
            surface,
            layers: ac_ui::IconComposite::Item(IconLayers {
                // Surface 1 only.
                type_underlay: None,
                underlay: None,
                overlay: layers.overlay,
                effect: layers.effect,
            }),
            blit: ac_ui::IconBlit::Normal,
            // The drag ghost rides the cursor over the whole display, not
            // inside any element's box: no ancestor clip (§4.8.2).
            clip: None,
        })
    }

    /// The drag ghost as the frame draws it (`framework.md` §3.12.8.1 items 2, 3, 6):
    /// its OWN root object — `SetShouldOwnObject(1)`, a 32×32 ARGB surface filled
    /// `RGBAColor_Null` — holding only the Normal-blit icon, at opacity 1.0 (no writer
    /// touches it), brought to the manager root's top so its quad draws after every
    /// panel: `out = S·S.a/255 + D·(1 − S.a/255)` over the world and a panel alike.
    pub fn drag_ghost_items(
        &self,
        rendered: &HashMap<u32, (u32, IconLayers)>,
    ) -> Vec<ac_ui::draw::DrawItem> {
        let Some(icon) = self.drag_ghost(rendered) else {
            return Vec::new();
        };
        vec![
            ac_ui::draw::DrawItem::SurfaceBegin {
                element: DRAG_ICON_ROOT,
                index: usize::MAX,
                rect: icon.rect(),
                full: icon.rect(),
                opacity: 1.0,
                surface: None,
                tile: false,
                base: None,
            },
            icon,
            ac_ui::draw::DrawItem::SurfaceEnd,
        ]
    }

    /// Everything `world/inventory.md` §3.14's resolvers read that is not in
    /// the inventory tree, assembled off the live session.
    pub fn place_ctx<'a>(
        &'a self,
        item_type: &'a dyn Fn(u32) -> u32,
        trade_state: &'a dyn Fn(u32) -> u32,
        hook: &'a dyn Fn(u32) -> ac_inventory::place::Hook,
        same_kind: &'a dyn Fn(u32, u32) -> bool,
    ) -> ac_inventory::place::Ctx<'a> {
        let sel = self.selected.as_ref().map(|(g, _)| *g);
        ac_inventory::place::Ctx {
            model: self.session.inventory(),
            facts: ac_inventory::place::Facts {
                item_type,
                trade_state,
                hook,
                same_kind,
            },
            // `mOpenContainerID` (§3.14.6): the side pack the inventory panel
            // currently shows, resolved against the live model — the player
            // when nothing is open, which is `PlaceInBackpack`'s own fallback.
            open_container: self.open_container(),
            ground_object: self.session.ground_object(),
            // §3.14.6 step 2's other half — one reader, so the resolver and any
            // caller that wants to explain itself read the same option.
            main_pack_preferred: self.main_pack_preferred(),
            drag_on_player_opens_trade: self
                .session
                .player_description()
                // `DragItemOnPlayerOpensSecureTrade` is ordinal 0x17 (`types/enums.md`'s
                // PlayerOption table: `options_` bit 0x04000000) — not 0x0A, ToggleRun.
                .and_then(|d| bind::player_option_value(&d.module, 0x17))
                .unwrap_or(false),
            on_ground: true,
            // §3.14.7's third `AutoWieldIsLegal` refusal — "Cannot hold %s while in
            // combat" — is the only reader.
            combat_mode: self.session.combat().combat_mode().to_wire(),
            split: ac_inventory::place::Split {
                object: self.split.shown.then_some(sel).flatten(),
                size: self.split.split_size,
                max: self.split.max_split_size,
            },
        }
    }

    /// `ACCWeenieObject::tradeState` (`ui/panels.md` §6.7.4) — the client-local word, 0 when
    /// never written; its one writer is [`App::set_trade_state`] (item TR2).
    pub fn trade_state_of(&self, id: u32) -> u32 {
        self.trade_state.get(&id).copied().unwrap_or(0)
    }

    /// `ACCWeenieObject::SetTradeState(v)` (§6.7.4 item 1): store a changed value; the item
    /// cells repaint (`ItemAttributesChanged_s`).
    pub fn set_trade_state(&mut self, id: u32, v: u32) {
        // `ACCWeenieObject::SetTradeState` raises `ItemAttributesChanged` (§4.2.1 (b)).
        self.notice_item_attributes(id);
        let was = self.trade_state_of(id);
        if was == v {
            return;
        }
        if v == 0 {
            self.trade_state.remove(&id);
            self.item_notice();
        } else {
            self.trade_state.insert(id, v);
            self.item_notice();
        }
    }

    /// §3.12.5.0 from the other side: what, if anything, is drawn IN FRONT of `behind`
    /// at this display point and answers the mouse.
    ///
    /// The walk is the manager's own order — the gameplay root's child list runs
    /// backmost→frontmost, so a window later in that list is drawn (and hit) in front.
    /// An element counts only when it is shown, its box contains the point, and it is
    /// mouse-visible or `blocks_clicks` by §3.12.5.1's class table. Everything else is
    /// click-through, which is exactly why a panel's bare stone does not shield the
    /// toolbar underneath it.
    pub fn covering_widget(&self, at: (i32, i32), behind: usize) -> Option<usize> {
        let mgr = &self.ui.gameplay;
        let root = mgr.root_of(behind);
        let order = mgr.draw_order(root);
        let window_of = |i: usize| order.iter().position(|&w| mgr.is_descendant(i, w));
        let mine = window_of(behind)?;
        (0..mgr.elements.len())
            .filter(|&i| {
                mgr.is_shown(i)
                    && window_of(i).is_some_and(|w| w > mine)
                    && {
                        let r = mgr.abs_rect(i);
                        at.0 >= r.x && at.1 >= r.y && at.0 < r.x + r.w && at.1 < r.y + r.h
                    }
                    && (ac_ui::input::should_be_mouse_visible(mgr, i, &self.ui.input)
                        || self.ui.input.blocks_clicks_of(mgr, i))
            })
            .last()
    }

    /// The element chain the cursor is currently over, innermost first — the one
    /// diagnostic a hit-test report always wants.
    pub fn hit_chain(&self) -> String {
        let mgr = &self.ui.gameplay;
        match self.mouse.over {
            None => "(nothing)".into(),
            Some(h) => std::iter::successors(Some(h), |&i| mgr.elements[i].parent)
                .map(|i| {
                    format!(
                        "{:08X}/{:?}",
                        mgr.elements[i].desc.element_id, mgr.elements[i].widget
                    )
                })
                .collect::<Vec<_>>()
                .join(" < "),
        }
    }

    /// "the cursor is over the WORLD" — nothing in the HUD answered the hit test.
    ///
    /// Before A10 this was `over == Some(gameplay_root)`, because every non-Text
    /// element was treated as mouse-visible and the root therefore caught everything
    /// that missed a panel. `framework.md` §3.12.5.1 says otherwise: the manager root
    /// draws nothing and authors nothing, so it is **not** mouse-visible and the walk
    /// falls off the end — `over` is `None`. Retail reaches the same place by the
    /// other route: classic_smartbox is a full-screen element at read order 1, behind
    /// every window, and it takes whatever the HUD lets through (§5.3.6). This client
    /// hides that subtree and draws the world itself, so "nothing answered" IS the
    /// smartbox. Both spellings are accepted so a future real smartbox element does
    /// not have to change every caller.
    pub fn over_world(&self) -> bool {
        self.mouse.over.is_none() || self.mouse.over == Some(self.ui.gameplay_root)
    }

    /// [`App::over_world`] for a point the pointer is not at — the same question
    /// asked as a read-only §3.12.4 hit test, with none of the hover, capture or
    /// tooltip state a synthesized move would write. The `--probe-ui` §3.9 scan
    /// uses it to skip the thousands of grid points the HUD covers.
    pub fn point_over_world(&self, x: i32, y: i32) -> bool {
        let surfaces = &self.ui.surfaces;
        let punch = |m: &UiManager, i: usize, lx: i32, ly: i32| punched(surfaces, m, i, lx, ly);
        let hit = ac_ui::input::hit_test(
            &self.ui.gameplay,
            self.ui.gameplay_root,
            x,
            y,
            &self.ui.input,
            &punch,
        );
        hit.is_none() || hit == Some(self.ui.gameplay_root)
    }

    /// §6.20.2's hover protocol, run on every mouse-move while a drag is
    /// live: the ItemList under the cursor answers the drag through the same
    /// §6.20 handler its release will run, and the cell it is over wears that
    /// state's frame (`SetDragAcceptState`). Exactly one cell in the HUD
    /// carries a non-neutral state at a time.
    ///
    /// Only the surfaces the spec gives an answer for paint: the two pack
    /// lists and the top-pack cell (§6.20.2's engine fallback) and the
    /// paperdoll (§6.20.4, whose hover *is* the drop's own verdict — both
    /// halves are gated on `AutoWieldIsLegal`), and the hotbar wells
    /// (`gmToolbarUI::OnItemListDragOver`, `panels.md` §6.22.11, item HW1).
    pub fn update_drag_hover(&mut self) {
        let over_figure = self
            .mouse
            .over
            .map(|e| self.ui.gameplay.elements[e].desc.element_id)
            == Some(bind::drop::DOLL_DRAG_MASK);
        let Some(drag) = self.drag.as_ref().filter(|d| d.active) else {
            // `panels.md` §6.28.4: `0x3E` over the figure with no drag puts the
            // badge back to `0x1000003F`.
            if over_figure {
                self.set_doll_badge(bind::drop::DragAccept::Neutral.state_id());
            }
            // `framework.md` §3.12.4.1 (item DRAGHOV1): a plain move is the stamp, the hit
            // test, the entered compare and one `NotifyMouseMove` — no notice. Only a hover
            // a drag left behind clears (and raises the notice, once); a live SPELL drag's
            // hover is `update_spell_drag_hover`'s, which runs next.
            if self.drag_hover.is_some() && !self.spellbar.drag.is_some_and(|d| d.active) {
                self.drag_hover = None;
                self.item_notice();
            }
            return;
        };
        let icon = drag.icon;
        // `framework.md` §3.12.6: the drag cursor's catcher is tracked as
        // `m_pElementLastDragCursorOver`, with `0x3E` arg 1 / 0 on enter / leave. On the
        // figure's mask `0x100001D6` the leave (arg 0) writes the badge `0x1000046D` back to
        // `0x1000003F` unconditionally, before any drag test (`panels.md` §6.28.4 / §6.28.7,
        // A·R523, item BADGE1) — the badge hides the moment the cursor leaves the figure.
        if over_figure {
            self.doll_drag_over = true;
            self.figure_drag_over(icon);
        } else if std::mem::take(&mut self.doll_drag_over) {
            self.set_doll_badge(bind::drop::DragAccept::Neutral.state_id());
        }
        // `panels.md` §6.22.11: `gmToolbarUI::OnItemListDragOver(cell, object, spell, flags)`
        // — object 0 (a spell) → nothing; no alias bit, or `IS_SHORTCUT` → accept
        // `0x10000040` on the hovered well; a vendor / salvage alias → nothing. It reads
        // only its arguments (a FULL well accepts like an empty one), never paints reject,
        // and always answers true, so no fallback runs. The well is matched by ANCESTRY,
        // as its drop is (§6.20.5 — an empty well's art punches through). The art is the
        // well cell's own `0x1000045F` (the green plus), read per cell root (item HW1).
        if let Some(w) = self.mouse.over.and_then(|e| self.hotbar_well_under(e)) {
            let accept = icon.object != 0 && (!icon.is_alias() || icon.is_shortcut());
            let now = accept.then(|| {
                (
                    panels::toolbar::SHORTCUT_SLOTS[w as usize],
                    0,
                    bind::drop::DragAccept::Accept.state_id(),
                )
            });
            if now != self.drag_hover {
                self.drag_hover = now;
                self.item_notice();
            }
            return;
        }
        let at = (self.cursor.0 as i32, self.cursor.1 as i32);
        let hit = self.mouse.over.and_then(|e| self.item_cell_hit(e, at));
        // `panels.md` §6.20.6: `gmSecureTradeUI::OnItemListDragOver` — a zero object or an
        // alias paints nothing; else `DragItemAcceptable(object, quiet = 1)` (item TR1).
        let trade_hover = match hit {
            Some(h) if h.list == panels::securetrade::SELF_ITEMS_LIST => {
                if icon.object == 0 || icon.is_alias() {
                    Some(bind::drop::DragAccept::Neutral)
                } else if self.trade_drag_acceptable(icon.object, true) {
                    Some(bind::drop::DragAccept::Accept)
                } else {
                    Some(bind::drop::DragAccept::Reject)
                }
            }
            // `VendorSellUI::OnItemListDragOver` — the same six lines, its own predicate
            // (item VW2).
            Some(h) if h.list == panels::vendor::SELL_LIST => {
                if icon.object == 0 || icon.is_alias() {
                    Some(bind::drop::DragAccept::Neutral)
                } else if self.vendor_sell_drag_acceptable(icon.object, true) {
                    Some(bind::drop::DragAccept::Accept)
                } else {
                    Some(bind::drop::DragAccept::Reject)
                }
            }
            // `gmExternalContainerUI::OnItemListDragOver` (`panels.md` §6.26.6 item 1, item
            // LT2): an item with none of the flags `0x0E` → `DragItemAcceptable(item, 1)`.
            Some(h) if h.list == panels::external::ITEM_LIST => {
                if icon.object == 0 || icon.flags & 0x0E != 0 {
                    Some(bind::drop::DragAccept::Neutral)
                } else if self.ground_drag_acceptable(icon.object) {
                    Some(bind::drop::DragAccept::Accept)
                } else {
                    Some(bind::drop::DragAccept::Reject)
                }
            }
            // `gmSalvageUI::OnItemListDragOver` (`panels.md` §6.34.3 item 8, item SV1).
            Some(h) if h.list == panels::salvage::LIST => Some(self.salvage_drag_over(icon)),
            // `gmSlumlordUI::OnItemListDragOver` (`ui/slumlord.md` §5.2's hover lamp, HP1).
            Some(h)
                if h.list == panels::slumlord::BUY_LIST
                    || h.list == panels::slumlord::RENT_LIST =>
            {
                Some(self.slumlord_drag_over(h.list, icon))
            }
            _ => None,
        };
        let ground_window = self.ground.window;
        let now = hit.and_then(|h| {
            let player = self.session.player_id()?.0;
            // The grid's `parentContainerID` — 0 once an empty cell flushed it (item U1).
            let open = self
                .list_parent(panels::inventory::CONTENTS_LIST)
                .unwrap_or(0);
            let state = self.hover_state(|ctx| match h.list {
                panels::inventory::CONTENTS_LIST => {
                    bind::drop::pack_hover(ctx, icon, false, open, h.object)
                }
                panels::backpack::CONTAINER_LIST => {
                    bind::drop::pack_hover(ctx, icon, true, player, h.object)
                }
                panels::backpack::TOP_CONTAINER => {
                    bind::drop::pack_hover(ctx, icon, false, player, None)
                }
                // `panels.md` §6.26.6 item 1: only the ground GRID gets
                // `gmExternalContainerUI`'s drag handler; its column and top cell are unowned
                // lists and take §6.20.2's engine fallback (item CX1).
                panels::external::CONTAINER_LIST if ground_window != 0 => {
                    bind::drop::pack_hover(ctx, icon, true, ground_window, h.object)
                }
                panels::external::TOP_CONTAINER if ground_window != 0 => {
                    bind::drop::pack_hover(ctx, icon, false, ground_window, None)
                }
                el if bind::drop::paperdoll_slot(el).is_some() => {
                    bind::drop::paperdoll_hover(ctx, icon, el)
                }
                _ => trade_hover.unwrap_or(bind::drop::DragAccept::Neutral),
            });
            (state != bind::drop::DragAccept::Neutral).then_some((h.list, h.cell, state.state_id()))
        });
        if now != self.drag_hover {
            self.drag_hover = now;
            self.item_notice();
        }
    }

    /// The spell drag's hover (`panels.md` §6.4.2 — `OnItemListDragOver` paints the open
    /// bank's cell `0x10000040` iff the drag carries a spell), run beside the item drag's.
    pub fn update_spell_drag_hover(&mut self) {
        if !self.spellbar.drag.is_some_and(|d| d.active) {
            return;
        }
        let now = self.spellbar_drag_hover();
        if now != self.drag_hover {
            self.drag_hover = now;
            self.item_notice();
        }
    }

    /// `gmPaperDollUI::HandlePaperDollDragOver` (`panels.md` §6.28.7) on a drag-cursor
    /// move over the figure: `AutoWearIsLegal(object, &alreadyWorn, quiet = 1)` with
    /// §3.14.1's gate asked for real — so while a request is outstanding the serialiser's
    /// sentence prints on every move, retail's jank included — and the three-valued badge.
    pub fn figure_drag_over(&mut self, icon: bind::drop::DragIcon) {
        // The gate's two refusal sentences are `messages-outbound.md` §3.8.10's.
        let gate = self.session.inventory_request_gate().map_err(|e| {
            e.line()
                .unwrap_or(ac_inventory::place::refusal::ONE_AT_A_TIME)
        });
        let (state, text) =
            self.hover_state(|ctx| bind::drop::paperdoll_figure_hover(ctx, icon, gate));
        if let Some(m) = text.message {
            let line = self.fill_refusal(m, text.subject_or(icon.object));
            self.log(&line);
            // The gate's line is `0x1A` (§3.14.5d step 1 → §3.15.3 step 2) — on every move.
            if let Some(t) = text.chat_type {
                self.add_text_to_scroll(&line, t, 0);
            }
        }
        if let Some(s) = state {
            self.set_doll_badge(s.state_id());
        }
    }

    /// `UIElement::SetState` on the figure's badge `0x1000046D` (§6.28.7).
    pub fn set_doll_badge(&mut self, state: u32) {
        let Some(i) = self
            .ui
            .gameplay
            .get_element(panels::paperdoll::DOLL_DROP_BADGE)
        else {
            return;
        };
        if self.ui.gameplay.elements[i].cur_state != state {
            self.ui.gameplay.set_state(i, state);
        }
    }

    /// Run a §6.20 hover predicate against a live [`place::Ctx`] — the same
    /// facts [`App::run_drop_plan`] resolves a drop with, so the
    /// cursor's answer and the release's answer come from one rule.
    pub fn hover_state<T, F>(&self, ask: F) -> T
    where
        F: FnOnce(&ac_inventory::place::Ctx<'_>) -> T,
    {
        let types: HashMap<u32, u32> = self
            .session
            .objects()
            .map(|o| (o.gid.0, o.object_type))
            .collect();
        let trades: HashMap<u32, u32> = self
            .session
            .inventory()
            .objects()
            .map(|n| (n.id, self.trade_state_of(n.id)))
            .collect();
        let item_type = move |id: u32| types.get(&id).copied().unwrap_or(0);
        let trade_state = move |id: u32| trades.get(&id).copied().unwrap_or(0);
        let hook = |_: u32| ac_inventory::place::Hook::default();
        let wcids: HashMap<u32, u32> = self.session.objects().map(|o| (o.gid.0, o.wcid)).collect();
        let same_kind = move |a: u32, b: u32| match (wcids.get(&a), wcids.get(&b)) {
            (Some(&x), Some(&y)) => x != 0 && x == y,
            _ => false,
        };
        let ctx = self.place_ctx(&item_type, &trade_state, &hook, &same_kind);
        ask(&ctx)
    }

    /// The release half. A live drag resolves through `ui/panels.md` §6.20's
    /// drop targets into `world/inventory.md` §3.14's resolvers; a press that
    /// never cleared the threshold falls through to the click (which selects).
    /// The drag's release (§6.20.8 clear item 4, item GS3): whatever handler took it, a
    /// release that sent no request clears the item's waiting flag — `HandleDropRelease`'s
    /// refusals, and the paperdoll / hotbar / vendor / trade / 3-D view release handlers
    /// [DERIVED — §6.20.8 names those handlers' `SetWaitingState(0)` calls, not their
    /// conditions; taken as HandleDropRelease's: cleared when nothing was sent]. A sent
    /// request's flag waits for the answer.
    pub fn finish_item_drag(&mut self) -> Option<ItemAction> {
        let live = self.drag.filter(|d| d.active);
        // `panels.md` §6.20.4 step (3) (item DROP1): on the paperdoll a zero id or an alias
        // drag returns before the clear path — the flag is left as it stands.
        let on_paperdoll = self.mouse.over.is_some_and(|e| {
            self.ui
                .index_of(panels::paperdoll::DEF.root)
                .is_some_and(|r| e == r || self.ui.gameplay.is_descendant(e, r))
        });
        let object = live
            .filter(|d| !on_paperdoll || bind::drop::paperdoll_release_clears_waiting(d.icon))
            .map(|d| d.object);
        let sent = self.finish_item_drag_release();
        // Item PICK1: a world drop waits for its `sr_Drop` answer, which settles the waiting
        // state itself ([`App::drop_answered`]).
        let latched = self
            .smartbox_pick
            .drop
            .is_some_and(|d| Some(d.object) == object);
        if let (true, Some(o), false) = (sent.is_none(), object, latched) {
            self.set_waiting(o, false);
        }
        sent
    }

    /// **Item PICK1 — the handler's `sr_Drop` row** (`panels.md` §6.24.4 step 4, §6.20.4):
    /// `ItemHolder::AttemptPlaceIn3D(dragged, id, 1)` on the latched item with the found id
    /// (nothing found = 0, the ground, §3.14.3); a refusal clears the item's waiting state.
    /// Steps 1–2 ran before it ([`App::smartbox_object_found`]).
    pub fn drop_answered(&mut self, id: Option<u32>) {
        let Some(drag) = self.smartbox_pick.drop.take() else {
            return;
        };
        let (object, target) = (drag.icon.object, id.unwrap_or(0));
        let sent = self.run_drop_plan(
            move |ctx| ac_inventory::place::attempt_place_in_3d(ctx, object, target, true),
            &drag,
        );
        if sent.is_none() {
            self.set_waiting(drag.object, false);
        }
        self.last_drop = sent;
    }

    fn finish_item_drag_release(&mut self) -> Option<ItemAction> {
        // The gesture is over: whatever cell was painted goes neutral.
        self.drag_hover = None;
        self.item_notice();
        let drag = self.drag.take()?;
        // The drag is over, and §3.12.6's drag-cursor catcher with it (item BADGE1).
        self.doll_drag_over = false;
        // Item UM4: the ghost goes with the drag — its link released.
        self.item_ghost_hold();
        if !drag.active {
            return None;
        }
        let at = (self.cursor.0 as i32, self.cursor.1 as i32);
        let over = self.mouse.over;
        // `panels.md` §6.28.4: the `0x15` drop release on the figure resets its badge.
        if over.map(|e| self.ui.gameplay.elements[e].desc.element_id)
            == Some(bind::drop::DOLL_DRAG_MASK)
        {
            self.set_doll_badge(bind::drop::DragAccept::Neutral.state_id());
        }
        let hit = over.and_then(|e| self.item_cell_hit(e, at));
        // A drop back onto the cell it came from is a no-op.
        if let Some(h) = hit {
            if h.list == drag.from_element && h.cell == drag.from_cell {
                return None;
            }
        }
        // The hovered element id, whether or not it resolved to a cell — the
        // paperdoll's bare doll and the toolbar's inventory button are drop
        // targets that are not ItemLists.
        let hovered_id = over.map(|e| self.ui.gameplay.elements[e].desc.element_id);
        // `panels.md` §6.4.2: the bar's `OnItemListDragOver` answers TRUE for every drag, so
        // an ITEM dropped on the spell bar does nothing (item SB1).
        if over.is_some_and(|e| self.spellbar_contains(e)) {
            return None;
        }

        // --- the hotbar is its own gesture and sends no CM_Inventory ---
        // §6.20.5: `gmToolbarUI::HandleDropRelease` matches a shortcut well "by
        // ANCESTRY", not by resolving an item cell — which is the whole difference
        // between a well that accepts a drop and one that does not. Asking
        // `item_cell_hit` first made the test conditional on the well's own cell art
        // answering the pixel punch (`Graphic::PointTest`, §3.12.5), so an EMPTY well
        // — whose art is transparent — punched through to the toolbar behind it, the
        // hit resolved to no cell at all, and the release fell through to the general
        // alias refusal below. That was A1 board defect 16(a), and it is why
        // well-to-well moves failed: the SOURCE well is emptied on pick-up (§6.22.3),
        // so by the time the cursor reaches the target the bar is full of holes.
        if let Some(well) = over.and_then(|e| self.hotbar_well_under(e)) {
            self.drop_on_hotbar_well(&drag, well);
            return None;
        }
        if hovered_id == Some(panels::toolbar::SHORTCUT_WELL) {
            // §6.20.5's first branch: the toolbar's inventory button stows.
            let object = drag.object;
            return self.run_drop_plan(
                move |ctx| bind::drop::toolbar_inventory_button_drop(ctx, object),
                &drag,
            );
        }

        // --- every real target refuses an ALIAS drag (§6.20.1) ---
        // "The single exception is the hotbar, which accepts `DROPITEM_IS_SHORTCUT`"
        // — and that exception is the branch immediately above, which has already
        // returned. Anything reaching here really is a real target refusing an alias.
        if drag.icon.is_alias() {
            let what =
                hovered_id.map_or_else(|| "nothing".to_string(), |e| format!("element {e:#010X}"));
            self.log(&format!(
                "an alias icon (flags {:#x}) cannot be dropped on {what} — nothing sent",
                drag.icon.flags
            ));
            // §6.22.7: a shortcut that misses a well is GONE. The pick-up already
            // removed it and announced `0x019D`, and no retail path puts it back —
            // restoring it here would be a divergence, not a fix.
            return None;
        }

        // `panels.md` §6.20.6: a drop on the trade panel's own list → `DragItemAcceptable`
        // (quiet 0) → `AddItem` → `0x01F8` (item TR1).
        if hit.is_some_and(|h| h.list == panels::securetrade::SELF_ITEMS_LIST) {
            self.trade_drop(drag.object);
            return None;
        }
        // `panels.md` §6.34.3 item 1: a release on the salvage list or inside it
        // (`IsAncestorOfMe`) → `AcceptDragObject` → `AddNewItem` (item SV1).
        let on_salvage_list = hit.is_some_and(|h| h.list == panels::salvage::LIST)
            || over.is_some_and(|e| {
                self.ui
                    .index_of(panels::salvage::LIST)
                    .is_some_and(|l| e == l || self.ui.gameplay.is_descendant(e, l))
            });
        if on_salvage_list {
            self.salvage_drop(drag.icon);
            return None;
        }
        // `ui/slumlord.md` §5.2 (HP1): message 0x15 whose element is inside the CURRENT list
        // → `HandleDropRelease` → `AcceptDragObject`.
        for list in [panels::slumlord::BUY_LIST, panels::slumlord::RENT_LIST] {
            let on_list = hit.is_some_and(|h| h.list == list)
                || over.is_some_and(|e| {
                    self.ui
                        .index_of(list)
                        .is_some_and(|l| e == l || self.ui.gameplay.is_descendant(e, l))
                });
            if on_list {
                self.slumlord_drop(list, drag.icon);
                return None;
            }
        }
        // `panels.md` §6.6.6 item 5: a drop on the vendor's Selling list (item VW2).
        if hit.is_some_and(|h| h.list == panels::vendor::SELL_LIST) {
            self.vendor_sell_drop(&drag);
            return None;
        }

        // The bare doll (§6.20.4's `AcceptPaperDollDragObject`): the hovered element is the
        // drag mask `0x100001D6` itself — the viewport around the figure is step (5)'s
        // "anything else", the silent clear path (item DROP1).
        let on_doll = hovered_id == Some(bind::drop::DOLL_DRAG_MASK);
        let icon = drag.icon;
        let in_world = self.over_world();
        // `panels.md` §6.20.4 / §6.24.4 step 2: `SmartBoxWrapper::HandleDropRelease` latches
        // the item, arms `sr_Drop` and re-runs `FindObject` at the cursor; that one answer
        // both lights what the pointer is over and is `AttemptPlaceIn3D(item, picked, 1)`'s
        // target (§6.24.4 statement 4: nothing picked = 0, the ground).
        // The ground window's rig (`panels.md` §6.26.1): the column and the top cell are
        // bound to the ground object, the grid to whichever container it last opened.
        let (ground_window, ground_grid) = (self.ground.window, self.ground.grid);
        // §6.20.8 set item 2 (item GS3): the list's pending cell, decided inside
        // `AcceptDragObject` before the send; the "Already attempting" gate reads it.
        let insert = std::cell::Cell::new(false);
        let insert = &insert;
        let busy = hit.is_some_and(|h| self.list_pending_cell(h.list).is_some());
        // §6.20.8 set item 2: the destination is the list's own `parentContainerID` — 0 once
        // an empty cell flushed the grid (item U1), which §3.14.2 step 3 refuses.
        let grid_parent = self
            .list_parent(panels::inventory::CONTENTS_LIST)
            .unwrap_or(0);
        let player_id = self.session.player_id().map_or(0, |p| p.0);
        // Item PICK1: the world drop latches the item and arms `sr_Drop`; the answer — one
        // world draw later (§6.24.3) — runs `AttemptPlaceIn3D` ([`App::drop_answered`]).
        if hit.is_none() && !on_doll && in_world {
            self.smartbox_pick.drop = Some(drag);
            // A refused drop keeps the latch while `lookingForObject` stands from an arm
            // accepted earlier this frame: that draw delivers id 0 under `sr_Drop`, the ground
            // drop (`panels.md` §6.24.3.1, A·R490, item CURSOR2).
            if !self.arm_world_pick(crate::partlight::sr::DROP) && !self.smartbox_pick.looking {
                self.smartbox_pick.drop = None;
            }
            return None;
        }
        let sent = self.run_drop_plan(
            move |ctx| match hit {
                // A paperdoll slot: wear or wield (§6.20.4).
                Some(h) if bind::drop::paperdoll_slot(h.list).is_some() => {
                    bind::drop::paperdoll_drop(ctx, icon, h.list)
                }
                // The wide pack grid: into the container it is SHOWING — the
                // player's own pack, or the side pack §3.15's post-switch
                // notice opened — at the cell dropped on
                // (`messages-outbound.md` §3.8.2's placement).
                Some(h) if h.list == panels::inventory::CONTENTS_LIST => {
                    insert.set(bind::drop::pack_drop_inserts_pending(
                        ctx,
                        icon,
                        false,
                        grid_parent,
                        h.object,
                        busy,
                    ));
                    bind::drop::pack_drop(ctx, icon, false, grid_parent, h.cell, h.object, busy)
                }
                // The side-pack column is the CONTAINERS list.
                Some(h) if h.list == panels::backpack::CONTAINER_LIST => {
                    insert.set(bind::drop::pack_drop_inserts_pending(
                        ctx,
                        icon,
                        true,
                        ctx.model.player(),
                        h.object,
                        busy,
                    ));
                    bind::drop::pack_drop(
                        ctx,
                        icon,
                        true,
                        ctx.model.player(),
                        h.cell,
                        h.object,
                        busy,
                    )
                }
                // The column's one-cell TOP container (§6.26.1) is an ItemList like
                // the other two, and the cell it holds is the PLAYER. So the drop
                // hovers an object with a non-zero `_itemsCapacity` and takes
                // §6.20.3's redirect — `merge = 1`, `top` = the player, placement 0 —
                // which is why dropping on "Main Pack" stows and auto-merges while a
                // drop on an ordinary grid cell does not.
                Some(h) if h.list == panels::backpack::TOP_CONTAINER => bind::drop::pack_drop(
                    ctx,
                    icon,
                    false,
                    ctx.model.player(),
                    0,
                    Some(ctx.model.player()),
                    false,
                ),
                // The ground window's three lists are ItemLists like the pack's, and
                // their release is §6.20.3's `HandleDropRelease` → `AcceptDragObject`
                // with `top` = the list's OWN parent container (item CX1): the grid's
                // bound container, the column's ground object — so an item on the column
                // is *"Cannot place item in container list"*, as in retail.
                Some(h) if h.list == panels::external::ITEM_LIST && ground_grid != 0 => {
                    insert.set(bind::drop::pack_drop_inserts_pending(
                        ctx,
                        icon,
                        false,
                        ground_grid,
                        h.object,
                        busy,
                    ));
                    bind::drop::pack_drop(ctx, icon, false, ground_grid, h.cell, h.object, busy)
                }
                Some(h) if h.list == panels::external::CONTAINER_LIST && ground_window != 0 => {
                    insert.set(bind::drop::pack_drop_inserts_pending(
                        ctx,
                        icon,
                        true,
                        ground_window,
                        h.object,
                        busy,
                    ));
                    bind::drop::pack_drop(ctx, icon, true, ground_window, h.cell, h.object, busy)
                }
                // The top cell holds the ground object: §6.20.3's step-2 redirect into it,
                // exactly as the player's own top cell stows.
                Some(h) if h.list == panels::external::TOP_CONTAINER && ground_window != 0 => {
                    bind::drop::pack_drop(
                        ctx,
                        icon,
                        false,
                        ground_window,
                        0,
                        Some(ground_window),
                        false,
                    )
                }
                // Any other cell-bearing element (a vendor / trade panel) — those bands are
                // §3.15/§3.16 and are reached by dropping on the ACTOR in the 3D view.
                Some(_) => ac_inventory::place::Plan::default(),
                None if on_doll => {
                    bind::drop::paperdoll_drop(ctx, icon, bind::drop::DOLL_DRAG_MASK)
                }
                // Nothing under the cursor but the world (§3.14.3) is the `sr_Drop` answer's
                // (item PICK1, above).
                None => ac_inventory::place::Plan::default(),
            },
            &drag,
        );
        // §6.20.8 set item 2: the pending cell was inserted inside `AcceptDragObject`,
        // before `AttemptToPlaceInContainer` decided — so it stands even when that refused
        // locally (the spec's DERIVED quirk: an un-ghosted duplicate until the next rebuild).
        if let (true, Some(h)) = (insert.get(), hit) {
            let parent = match h.list {
                panels::inventory::CONTENTS_LIST => grid_parent,
                panels::backpack::CONTAINER_LIST => player_id,
                panels::external::ITEM_LIST => ground_grid,
                _ => ground_window,
            };
            self.list_pending
                .insert(h.list, (drag.object, h.cell, parent));
        }
        sent
    }

    /// The first pack-grid cell whose item cannot MERGE — a non-stacking item
    /// (`_maxStackSize <= 1`). §3.14.2 step 5 runs the auto-merge probe before
    /// any slot is picked, so a drop of a stackable into a pack that already
    /// holds a matching stack is a `0x0054`, not a placement; a plain-move
    /// check has to use something that cannot merge, or it is testing the
    /// merge path by accident.
    pub fn first_unmergeable_pack_item(&self) -> Option<(usize, u32)> {
        let ids = self.cell_objects(panels::inventory::CONTENTS_LIST);
        let model = self.session.inventory();
        ids.iter()
            .enumerate()
            .find(|(_, &id)| model.get(id).is_some_and(|n| n.weenie.max_stack_size <= 1))
            .map(|(i, &id)| (i, id))
    }

    /// Run a §3.14 resolver, print whatever it refused with, and send
    /// whatever it produced. The §3.14.1 serialiser is `Session`'s own send
    /// gate — it refuses a second item action while one is outstanding, and
    /// that refusal IS *"You can only move or use one item at a time"*.
    ///
    /// There is no quiet variant: every caller in §3.14.5's table passes
    /// `quiet_gate = 0` except `AutoSort`, whose silence the resolver itself keeps
    /// (`allow_swap = 0`), and §3.14.9 step 3's retry passes 0 too (item DMSG4).
    pub fn run_drop_plan<F>(&mut self, resolve: F, drag: &ItemDrag) -> Option<ItemAction>
    where
        F: FnOnce(&ac_inventory::place::Ctx<'_>) -> ac_inventory::place::Plan,
    {
        let types: HashMap<u32, u32> = self
            .session
            .objects()
            .map(|o| (o.gid.0, o.object_type))
            .collect();
        let trades: HashMap<u32, u32> = self
            .session
            .inventory()
            .objects()
            .map(|n| (n.id, self.trade_state_of(n.id)))
            .collect();
        let item_type = move |id: u32| types.get(&id).copied().unwrap_or(0);
        let trade_state = move |id: u32| trades.get(&id).copied().unwrap_or(0);
        // Housing hooks are not decoded, and `CheckHookStatus` is a
        // pass-through for everything that is not one (§3.14.2).
        let hook = |_: u32| ac_inventory::place::Hook::default();
        // `IsMergeAttemptLegal`'s "same kind of item": the wire's own
        // `PublicWeenieDesc._wcid`. Keyed on ITEM_TYPE instead, the auto-merge
        // probe merges Blunt Arrows into Arrows — which is exactly what the
        // first live run of this path did.
        let wcids: HashMap<u32, u32> = self.session.objects().map(|o| (o.gid.0, o.wcid)).collect();
        let same_kind = move |a: u32, b: u32| match (wcids.get(&a), wcids.get(&b)) {
            (Some(&x), Some(&y)) => x != 0 && x == y,
            _ => false,
        };
        let plan = {
            let ctx = self.place_ctx(&item_type, &trade_state, &hook, &same_kind);
            resolve(&ctx)
        };
        self.apply_plan(plan, drag)
    }

    /// Send a resolved [`Plan`](ac_inventory::place::Plan): the message, the
    /// refusal literal, and §3.14.5's unblock latch.
    pub fn apply_plan(
        &mut self,
        plan: ac_inventory::place::Plan,
        drag: &ItemDrag,
    ) -> Option<ItemAction> {
        if plan.is_empty() {
            self.log("that drop landed on nothing that accepts items — nothing sent");
            return None;
        }
        // `AutoWield`'s occupied-slot lines and a refusing stow's own line print first
        // (`Plan::preceding`), then the plan's own sentence.
        for earlier in &plan.preceding {
            self.say_plan_sentence(earlier, drag.object);
        }
        self.say_plan_sentence(&plan, drag.object);
        if let Some(b) = plan.blocked {
            // Two round trips, not one: the wield is retried when the server
            // confirms the stow (§3.14.5).
            self.pending_wield = Some(b);
            self.log(&format!(
                "wield blocked by {} — stowing it first (§3.14.5)",
                self.object_name(b.blocking)
            ));
        }
        let gesture = plan.gesture?;
        match gesture {
            ac_inventory::place::Gesture::Item(action) => {
                match self.send_item(&action) {
                    Ok(step) => {
                        let _ = self.emit(&step);
                        self.log(&format!("-> {}", action.name()));
                        if let ItemAction::GetAndWieldItem { item, location } = action {
                            self.wields_sent.push((item.0, location));
                        }
                        // `world/inventory.md` §3.14.4: *"Two side effects ride
                        // the success, and both are local"* — `AttemptMerge`
                        // sets the current selection to the **destination**
                        // stack. It rides the SEND, not the server's answer,
                        // and it is the one thing in the whole drop path that
                        // moves the selection: an ordinary move keeps the same
                        // object, so the selection follows it for free, while a
                        // merge ends with the source stack shrunk or destroyed
                        // and retail hands the selection to what it merged into.
                        // The other side effect, `SendNotice_FullMergingItem`, rides
                        // every successful merge too (item U1).
                        if let ItemAction::StackableMerge {
                            merge_from,
                            merge_to,
                            ..
                        } = action
                        {
                            self.set_selected(Some(merge_to.0));
                            self.recv_notice_full_merging_item(merge_from.0, merge_to.0);
                        }
                        Some(action)
                    }
                    Err(e) => {
                        self.log(&format!("{} refused: {e}", action.name()));
                        // §3.14.1: the drop resolvers ask the gate with 0 — the player is
                        // told, in the gate's own line at `0x1A` (§3.15.3 step 2).
                        if let Some(line) = e.line() {
                            self.add_text_to_scroll(line, place::refusal::STRING_INFO_TYPE, 0);
                        }
                        None
                    }
                }
            }
            // §3.14.3 step 5.2 → `ClientUISystem::AttemptSellToVendor` (`panels.md` §6.6.2
            // item 1, item VW1).
            ac_inventory::place::Gesture::SellToVendor { vendor, item } => {
                self.vendor_attempt_sell(vendor, item);
                None
            }
            // §3.14.3 step 5.3 → `ClientTradeSystem::AttemptToTradeItem` (`panels.md` §6.7.5,
            // item TR2).
            ac_inventory::place::Gesture::OfferTrade { target, item } => {
                self.trade_attempt_item(target, item);
                None
            }
        }
    }

    /// Is this element the paperdoll's doll BODY (or inside it)? §6.23.3's fifth
    /// target-mode surface, and the only one that supplies a fixed object.
    /// `panels.md` §6.28.4: a `0x1C` press on the doll figure — select, select +
    /// examine, or complete a live target mode on the player — and, for `SelectLeft`,
    /// the potential drag §6.28.6 begins from.
    pub fn paperdoll_press(&mut self, element: usize, action: u32) {
        use crate::panels::doll_pick::{paperdoll_press, DollPick, DollPress};
        let at = (self.cursor.0 as i32, self.cursor.1 as i32);
        let press = paperdoll_press(
            &self.ui.gameplay,
            element,
            action,
            at,
            &DollPick {
                map: self.ui.doll_click_map.as_ref(),
                model: self.session.inventory(),
            },
            self.target_mode != place::TargetMode::None,
        );
        match press {
            DollPress::Nothing => {}
            DollPress::CompleteTargetMode(player) => {
                self.log("the paperdoll completes the target mode on the player (§6.28.4)");
                self.execute_target_mode_for_item(player);
            }
            // Message 7 selects; message 8 selects and THEN examines (§6.24.5's table).
            // Both run through the one ordering body, the same one the 3D view uses.
            other => {
                if let Some(pointer) = crate::panels::smartbox::doll_pointer(other) {
                    crate::panels::smartbox::apply(pointer, self);
                }
            }
        }
        // §3.12.2 step 3: any `SelectLeft` press arms the potential drag; the drag
        // mask is not `dragable`, so the threshold move broadcasts `0x21` instead.
        let on_mask =
            self.ui.gameplay.elements[element].desc.element_id == bind::drop::DOLL_DRAG_MASK;
        if action == ac_ui::input::SELECT_LEFT && on_mask {
            self.doll_drag = Some(at);
        }
    }

    /// `panels.md` §6.28.6, on the move that clears `StartDragandDrop`'s threshold
    /// (`framework.md` §3.12.4/§3.12.8): pick at THIS move's point (`msg.ptWindow`),
    /// `PrepareDragIcon`, `StartDragandDrop(icon, 16, 16)` — and **no legality test**:
    /// the figure is the one surface that begins a drag on a worn object. The existing
    /// §6.20 drop targets finish it (a creature in the 3D view ⇒ `0x00CD`).
    /// `SendNotice_BeginDrag(item, 0, false)` has no subscriber in this client.
    pub fn start_doll_drag(&mut self) {
        let Some(press) = self.doll_drag else {
            return;
        };
        let at = (self.cursor.0 as i32, self.cursor.1 as i32);
        let (dx, dy) = (at.0 - press.0, at.1 - press.1);
        if dx * dx + dy * dy <= ITEM_DRAG_THRESHOLD_SQ {
            return;
        }
        self.doll_drag = None;
        let item = crate::panels::doll_pick::doll_item_under(
            &self.ui.gameplay,
            &crate::panels::doll_pick::DollPick {
                map: self.ui.doll_click_map.as_ref(),
                model: self.session.inventory(),
            },
            at,
        );
        if item == 0 {
            return;
        }
        self.drag = Some(ItemDrag {
            object: item,
            from_element: bind::drop::DOLL_DRAG_MASK,
            from_cell: 0,
            press,
            icon: self.drag_icon_for(bind::drop::DOLL_DRAG_MASK, item),
            // `StartDragandDrop(m_dragIcon, 16, 16)` — the centre of a 32×32 icon.
            grab: (16, 16),
            cell: (32, 32),
            active: true,
            from_well: None,
        });
        // Item UM4: the ghost's link, at the drag's start.
        self.item_ghost_hold();
        self.log(&format!(
            "drag {} off the paperdoll (§6.28.6)",
            self.object_name(item)
        ));
    }

    /// **Item UM4** — the item drag's ghost holds what it draws (linked at the drag's arming,
    /// released at its end — an empty ghost holds nothing).
    pub fn item_ghost_hold(&mut self) {
        let items: Vec<ac_ui::draw::DrawItem> = self.drag_ghost_items(&self.item_icons);
        self.ui.hold_ghost(0, &items);
    }

    pub fn element_is_paperdoll_body(&self, element: usize) -> bool {
        let mgr = &self.ui.gameplay;
        std::iter::successors(Some(element), |&i| mgr.elements[i].parent)
            .any(|i| mgr.elements[i].desc.element_id == panels::paperdoll::DOLL_BODY)
    }

    /// `ACCWeenieObject::ServerSaysAttemptFailed(reason, show = 1)`'s line
    /// (`net/messages-inbound.md` §3.8.6, A·R408; item CT3): the head the pending
    /// `prevRequest` selects — *"The %s can't be <verb>"* over the object's `NAME_PLURAL`
    /// (merge, split) or `NAME_APPROPRIATE` (the rest); none for 8, 0, 10 or anything
    /// else; no period, no newline — then the reason's clause appended, and the result
    /// out at chat type `0x1A`. With neither head nor clause the call is still made,
    /// EMPTY, and this client's funnel takes it as it takes any line.
    ///
    /// The clause is §3.8.6's table (A·R409, item CT4): one wide image literal per reason,
    /// `0x37`–`0x39` one range; any other reason appends nothing. It depends on the reason
    /// only, never on `prevRequest`.
    pub fn server_says_attempt_failed(&mut self, request: u32, object: u32, reason: u32) {
        let verb = match request {
            1 => Some("merged"),
            2 => Some("split"),
            3 => Some("moved"),
            4 => Some("picked up"),
            5 => Some("put in the container"),
            6 => Some("dropped"),
            7 => Some("wielded"),
            9 => Some("given"),
            _ => None,
        };
        let mut line = match verb {
            Some(v) => {
                let name = if request == 1 || request == 2 {
                    self.object_plural_name(object)
                } else {
                    self.object_name(object)
                };
                format!("The {name} can't be {v}")
            }
            None => String::new(),
        };
        let clause = match reason {
            0x1D => " - you're too busy",
            0x20 => " - you must control both objects",
            0x28 => " - the item is under someone else's control",
            0x2A => " - you are too encumbered",
            0x36 => " - action cancelled",
            0x37..=0x39 => " - unable to move to object",
            0x3EE => " - the container is closed",
            _ => "",
        };
        line.push_str(clause);
        self.add_text_to_scroll(&line, 0x1A, 0);
    }

    /// Fill the `%s` placeholders in a refusal literal with the object's name.
    /// One plan sentence: the console log, and the chat window at the plan's type —
    /// `0x1A`, `SendNotice_DisplayStringInfo`'s, for every sentence of the family
    /// (`world/inventory.md` §3.14.1a, item DMSG2). `Plan::subject` is which object the
    /// `%s` names (§3.14.7's first two, the "full" line's `top`, the locked container…);
    /// §3.14.5b's ammo refusal takes the PLURAL name; `Plan::subject2` fills a second
    /// `%s`.
    fn say_plan_sentence(&mut self, plan: &ac_inventory::place::Plan, dragged: u32) {
        let Some(m) = plan.message else { return };
        let subject = plan.subject_or(dragged);
        self.last_refusal = Some((m, subject));
        let line = match (plan.subject_plural, plan.subject2) {
            (true, _) => m.replacen("%s", &self.object_plural_name(subject), 1),
            (false, Some(second)) => self.fill_refusal2(m, subject, second),
            (false, None) => self.fill_refusal(m, subject),
        };
        self.log(&line);
        if let Some(t) = plan.chat_type {
            self.add_text_to_scroll(&line, t, 0);
        }
    }

    pub fn fill_refusal(&self, message: &str, object: u32) -> String {
        message.replacen("%s", &self.object_name(object), 1)
    }

    /// The object's **plural** name (`world/inventory.md` §3.16's `NameType::Plural`
    /// — the wire's `_plural_name`, else the append rule), which exactly one refusal
    /// in the whole vocabulary asks for: §3.14.5b's *"You cannot wield more %s"*.
    /// Every other sentence takes the stack-size-appropriate name.
    pub fn object_plural_name(&self, id: u32) -> String {
        match self.name_parts(id) {
            None => format!("{id:#010x}"),
            Some((name, plural, stack_size, bitfield, material_type)) => ac_inventory::object_name(
                &ac_inventory::NameParts {
                    name: &name,
                    plural: plural.as_deref(),
                    stack_size,
                    bitfield,
                    material_type,
                    material: self.material_name(material_type),
                },
                ac_inventory::NameType::Plural,
            ),
        }
    }

    /// The two-placeholder form — §6.23.5 row 7's *"Cannot use the %s with the %s"*
    /// is the only refusal in the whole vocabulary that names a second object.
    pub fn fill_refusal2(&self, message: &str, a: u32, b: u32) -> String {
        message
            .replacen("%s", &self.object_name(a), 1)
            .replacen("%s", &self.object_name(b), 1)
    }

    /// §6.20.5's shortcut-well branch: a **real** object creates a shortcut,
    /// a `DROPITEM_IS_SHORTCUT` alias swaps two wells. Neither sends a
    /// `CM_Inventory` message — the wire half is `0x019C`/`0x019D` (§3.20).
    pub fn drop_on_hotbar_well(&mut self, drag: &ItemDrag, well: i32) {
        // Moving a shortcut between wells (§6.22.3's third row). The pick-up has
        // already vacated `from` and announced it, so the manager this reads is
        // exactly the state the retail handler runs in.
        if drag.icon.is_shortcut() {
            let Some(from) = drag.from_well else { return };
            let Some(desc) = self.session.player_description() else {
                return;
            };
            let changes =
                bind::shortcuts::drop_shortcut_on_well(&desc.module, drag.object, from, well);
            self.apply_shortcut_changes(&changes);
            self.log(&format!("shortcut moved: well {from} -> well {well}"));
            return;
        }
        if drag.icon.is_alias() {
            self.log("a vendor or salvage row cannot become a shortcut — nothing sent");
            return;
        }
        // `CreateShortcutToItem` runs `IsShortcutEligible` first.
        let player = self.session.player_id().map(|i| i.0).unwrap_or(0);
        let item_type = self
            .session
            .objects()
            .find(|o| o.gid.0 == drag.object)
            .map(|o| o.object_type)
            .unwrap_or(0);
        let vendor = self.session.vendor_model().vendor();
        let bitfield = self
            .session
            .inventory()
            .get(drag.object)
            .map(|_| self.session.object_bitfield(drag.object))
            .unwrap_or(0);
        if !bind::shortcuts::is_shortcut_eligible(
            drag.object,
            player,
            item_type,
            bitfield,
            drag.icon.container,
            vendor,
        ) {
            self.log("that object is not shortcut-eligible — nothing sent");
            return;
        }
        // "if the object is not yet owned by the player it picks it up first
        // and only shortcuts it on success" (§6.20.5). The pick-up is an
        // inventory gesture that completes on the server's answer, so the
        // shortcut is latched and applied when the answer lands.
        let owned = self.owned_by_player(drag.object);
        if !owned {
            let object = drag.object;
            let d = *drag;
            if self
                .run_drop_plan(
                    move |ctx| ac_inventory::place::place_in_backpack(ctx, object, false),
                    &d,
                )
                .is_some()
            {
                self.show_pending_in_player(object);
            }
            self.pending_shortcut = Some((object, well));
            self.log(&format!(
                "picking {} up first, then shortcutting it to well {well} (§6.20.5)",
                self.object_name(object)
            ));
            return;
        }
        self.assign_shortcut(drag.object, Some(well));
    }

    /// `ItemHolder::IsOwnedByPlayer` over the live model.
    pub fn owned_by_player(&self, object: u32) -> bool {
        let it = |_: u32| 0u32;
        let ts = |_: u32| 0u32;
        let hook = |_: u32| ac_inventory::place::Hook::default();
        let sk = |_: u32, _: u32| false;
        self.place_ctx(&it, &ts, &hook, &sk).owned_by_player(object)
    }

    /// `ACCWeenieObject::BlocksUseOfShield` (§3.14.7) over the live model — true for a
    /// two-hander, an ammo-taking launcher, or a `TYPE_CASTER`.
    pub fn blocks_use_of_shield(&self, object: u32) -> bool {
        let types: HashMap<u32, u32> = self
            .session
            .objects()
            .map(|o| (o.gid.0, o.object_type))
            .collect();
        let it = move |id: u32| types.get(&id).copied().unwrap_or(0);
        let ts = |_: u32| 0u32;
        let hook = |_: u32| ac_inventory::place::Hook::default();
        let sk = |_: u32, _: u32| false;
        let ctx = self.place_ctx(&it, &ts, &hook, &sk);
        ac_inventory::place::blocks_use_of_shield(&ctx, object)
    }

    /// The `CreateShortcut` key (`ui/panels.md` §6.22.10, A·R326, item QS2):
    /// `CreateShortcutToItem(selectedID, −1, allow_pickup = 1, quiet = 0)`. Nothing selected
    /// or an unknown object → nothing, no text; not `IsShortcutEligible` → *"You cannot make a
    /// shortcut to the %s"*; not owned → `PlaceInBackpack(obj, 0)` first (refused → stop,
    /// silently; else go on at once); then the lowest empty well from 0 — *"There is already
    /// a shortcut to the %s"* wins over *"There are no free shortcut slots"*; one `0x019C`.
    /// Every text at chat type `0x1A`.
    pub fn create_shortcut_key(&mut self) {
        let Some(object) = self.selected.as_ref().map(|(g, _)| *g) else {
            return;
        };
        if self.session.inventory().get(object).is_none() {
            return;
        }
        let player = self.session.player_id().map(|i| i.0).unwrap_or(0);
        let item_type = self
            .session
            .objects()
            .find(|o| o.gid.0 == object)
            .map(|o| o.object_type)
            .unwrap_or(0);
        let vendor = self.session.vendor_model().vendor();
        let (bitfield, container) = self
            .session
            .inventory()
            .get(object)
            .map(|n| (self.session.object_bitfield(object), n.weenie.container_id))
            .unwrap_or((0, 0));
        if !bind::shortcuts::is_shortcut_eligible(
            object, player, item_type, bitfield, container, vendor,
        ) {
            let line = self.fill_refusal(bind::shortcuts::CANNOT_SHORTCUT, object);
            self.add_text_to_scroll(&line, 0x1A, 0);
            return;
        }
        if !self.owned_by_player(object) {
            let drag = ItemDrag::synthetic(object);
            let sent = self.run_drop_plan(
                move |ctx| ac_inventory::place::place_in_backpack(ctx, object, false),
                &drag,
            );
            if sent.is_none() {
                return;
            }
            self.show_pending_in_player(object);
        }
        let Some(desc) = self.session.player_description() else {
            return;
        };
        match bind::shortcuts::create_shortcut_to_item(&desc.module, object, None) {
            Ok(changes) => {
                self.apply_shortcut_changes(&changes);
                self.log(&format!("CreateShortcut: {}", self.object_name(object)));
            }
            Err(m) => {
                let line = self.fill_refusal(m, object);
                self.add_text_to_scroll(&line, 0x1A, 0);
            }
        }
    }

    /// `CreateShortcutToItem` for an object the player already owns.
    pub fn assign_shortcut(&mut self, object: u32, well: Option<i32>) {
        let Some(desc) = self.session.player_description() else {
            return;
        };
        match bind::shortcuts::create_shortcut_to_item(&desc.module, object, well) {
            Ok(changes) => {
                let landed = changes
                    .iter()
                    .find_map(|c| match c {
                        bind::shortcuts::Change::Add {
                            index, object: o, ..
                        } if *o == object => Some(*index),
                        _ => None,
                    })
                    .unwrap_or(-1);
                self.apply_shortcut_changes(&changes);
                self.log(&format!(
                    "shortcut: {} -> well {landed}",
                    self.object_name(object)
                ));
            }
            Err(m) => self.log(m),
        }
    }

    /// `gmToolbarUI::RecvNotice_FullMergingItem(from, into)` (`ui/panels.md` §6.22.3's last
    /// row, item U1) — the local notice `AttemptMerge` broadcasts on EVERY successful merge
    /// (`world/inventory.md` §3.14.4, a clamped partial one too): `slot = RemoveShortcut(from,
    /// true)`, and only if the source had a well, `CreateShortcutToItem(into, slot,
    /// allow_pickup = false, quiet = true)` — §6.22.4's gate, silent: ineligible or not
    /// carried → nothing more. The shortcut migrates to the destination stack:
    /// `0x019D(slot)`, then optionally `0x019D(old well of into)` + `0x019C{slot, into, 0}`.
    pub fn recv_notice_full_merging_item(&mut self, from: u32, into: u32) {
        let Some(desc) = self.session.player_description() else {
            return;
        };
        let Some(slot) = bind::shortcuts::well_of(&desc.module, from) else {
            return;
        };
        let remove = bind::shortcuts::Change::Remove { index: slot };
        let mut after = desc.module.clone();
        remove.mirror(&mut after);
        let mut changes = vec![remove];
        let player = self.session.player_id().map_or(0, |i| i.0);
        let item_type = self
            .session
            .objects()
            .find(|o| o.gid.0 == into)
            .map_or(0, |o| o.object_type);
        let vendor = self.session.vendor_model().vendor();
        let (bitfield, container) = self.session.inventory().get(into).map_or((0, 0), |n| {
            (self.session.object_bitfield(into), n.weenie.container_id)
        });
        let eligible = bind::shortcuts::is_shortcut_eligible(
            into, player, item_type, bitfield, container, vendor,
        );
        if eligible && self.owned_by_player(into) {
            if let Ok(more) = bind::shortcuts::create_shortcut_to_item(&after, into, Some(slot)) {
                changes.extend(more);
            }
        }
        self.apply_shortcut_changes(&changes);
        self.log(&format!(
            "FullMergingItem: well {slot} {} -> {} (§6.22.3)",
            self.object_name(from),
            self.object_name(into)
        ));
    }

    /// `gmToolbarUI::RecvNotice_ServerSaysMoveItem` @0xBF2B0 — **§6.22.8, which is
    /// not a sweep.** §6.22.3's row is a summary and its wording admits a wide reading
    /// ("clear every well the player does not own right now"); that reading deletes
    /// real hotbar rows the first time anything moves, because a bar restored at login
    /// legitimately names objects that have not arrived yet. A·R20 read the handler:
    /// the loop is a **search for one id**. Every well is looked at, but a well is only
    /// *considered* when the object id its cell carries equals **the id this notice
    /// named**; only that well is then tested, and it is cleared iff
    /// `GetWeenieObject(that id)` is null **or** the object is no longer owned by the
    /// player. No other well's object is ever handed to the maintenance table, the
    /// removal block falls into the epilogue, and so **one notice costs at most one
    /// `0x019D`**.
    ///
    /// Both halves of the disjunction are live, and the null half is not defensive
    /// dead code: §6.22.9's four inbound answers each broadcast this notice for objects
    /// the client has never created, so a `0x0023 WieldObject` naming an unknown object
    /// clears the well even though the notice says the player just wielded it.
    /// `SetDelayedShortcutNum` takes no part — it is the *badge* latch
    /// (`UIElement_UIItem+0x648`), read only by `UIItem_Update`, and nothing consults it
    /// when deciding to remove.
    ///
    /// This client's previous reading was still one step too wide: it evaluated
    /// `(known && !owned)` over **every** well, so an unrelated move could clear a row.
    ///
    /// This entry is the four ANSWER routes' notice, raised after the answer applied, so
    /// the live tree is the broadcast's state. The descriptor route's notices (a create,
    /// a delete, a rebuild's `Remove`) carry their own answer: [`Self::toolbar_well_test`].
    pub fn sweep_lost_shortcuts(&mut self, moved: u32) {
        // The test, on that id and no other: unknown to the object maintenance table,
        // or known and no longer the player's.
        let known = self.session.inventory().is_created(moved);
        let owned = known && self.owned_by_player(moved);
        self.toolbar_well_test(moved, owned);
    }

    /// §6.22.8's loop for one notice, given `IsOwnedByPlayer` as the notice was raised
    /// (false for an object the table does not hold). Item HOTDEL1: a held `0xF7DB`
    /// runs `DeleteObject` → `Remove` → `ServerSaysMoveItem(0, 0, 0, 0, 1)` while the
    /// weenie is still hashed — not owned, so the well clears and `0x019D` goes; the
    /// create half re-files the item and restores no shortcut (A·R377 `[B600]`).
    pub fn toolbar_well_test(&mut self, moved: u32, owned: bool) {
        if moved == 0 {
            return;
        }
        let Some(desc) = self.session.player_description() else {
            return;
        };
        // The scan: the ONE well whose cell carries the id the notice named.
        let Some(slot) = bind::shortcuts::well_named_by(&desc.module, moved) else {
            return;
        };
        if owned {
            return;
        }
        // `RemoveShortcutInSlotNum(slot, announce = true)` — one `0x019D`, and stop.
        let changes = [bind::shortcuts::Change::Remove { index: slot }];
        self.apply_shortcut_changes(&changes);
        self.log(&format!(
            "shortcut well {slot} cleared — {} left the player (§6.22.8)",
            self.object_name(moved)
        ));
    }

    /// Send a shortcut change list and mirror it into the live
    /// `PlayerModule` — §3.20.1's "the client writes both halves".
    pub fn apply_shortcut_changes(&mut self, changes: &[bind::shortcuts::Change]) {
        for c in changes {
            let step = self.session.send_action(&c.payload());
            let _ = self.emit(&step);
            if let Some(d) = self.session.player_description_mut() {
                c.mirror(&mut d.module);
            }
            // `panels.md` §6.22.6.1: `AddShortcut` passes `ghosted = 0` to the object — a
            // shortcut added in magic mode shows a normal digit until the next mode change.
            if let bind::shortcuts::Change::Add { object, .. } = *c {
                self.ghosted_shortcuts.remove(&object);
                self.item_notice();
            }
        }
        if !changes.is_empty() {}
    }

    /// §6.22.4's deferred half and §3.14.9's unblock retry, both re-entered by
    /// the server's answer to the gesture that ran first
    /// (`CPlayerSystem::RecvNotice_ServerSaysMoveItem`). `moved` is the object
    /// that notice is about — **both** rules key on it, so neither fires on
    /// some other item's answer that happens to arrive first.
    pub fn on_item_answer_settled(&mut self, moved: u32) {
        // `CPlayerSystem::RecvNotice_ServerSaysMoveItem` (`panels.md` §6.7.4): a moved object
        // with `tradeState ≠ 0` that is no longer the player's loses its mark (the swap).
        if self.trade_state_of(moved) != 0 && !self.owned_by_player(moved) {
            self.set_trade_state(moved, 0);
        }
        // The toolbar's well test is the notice's own listener now (item HOTDEL1): the
        // four answers call [`Self::sweep_lost_shortcuts`] on every arrival, the descriptor
        // route [`Self::toolbar_well_test`] per notice — never a second hearing here.
        // `gmSlumlordUI`'s `0x186A8` listener (`ui/slumlord.md` §5.3, HP1): a listed object no
        // longer the player's leaves the current list.
        self.slumlord_server_says_move_item(moved);
        if self.pending_shortcut.is_some_and(|(o, _)| o == moved) {
            if let Some((object, well)) = self.pending_shortcut.take() {
                if self.owned_by_player(object) {
                    self.assign_shortcut(object, Some(well));
                }
            }
        }
        // §3.14.9's firing rule, in its four stated steps.
        //
        // 1. the gate: a latch is armed AND this notice is the BLOCKER's own move AND
        //    `blockedID` is real. Any other move — including the server's answer for
        //    the *wielded* item — falls straight through.
        let Some(b) = self.pending_wield else { return };
        if b.blocking != moved || b.item == 0 {
            return;
        }
        // 2. the latch is cleared FIRST, unconditionally — before the confirmation
        //    test, so a stow that landed somewhere else ends the gesture rather than
        //    leaving a latch armed for the next move that happens to match.
        self.pending_wield = None;
        // 3. the confirmation test: only if the blocker actually landed where the stow
        //    sent it (`blockingDestID == new_container`) is the wield retried.
        let landed = self
            .session
            .inventory()
            .get(moved)
            .map(|n| n.weenie.container_id)
            .unwrap_or(0);
        if landed != b.dest {
            self.log(&format!(
                "the stowed {} landed in {landed:#010x}, not {:#010x} — the wield is not retried (§3.14.9)",
                self.object_name(moved),
                b.dest
            ));
            return;
        }
        {
            let item = b.item;
            let side = b.side;
            let d = ItemDrag {
                object: item,
                from_element: 0,
                from_cell: 0,
                press: (0, 0),
                icon: bind::drop::DragIcon {
                    object: item,
                    container: 0,
                    flags: 0,
                },
                grab: (0, 0),
                cell: (0, 0),
                active: true,
                from_well: None,
            };
            // 4. `allow_swap = TRUE` on the retry (§3.14.9, CORRECTED by A·R19).
            //    A·R17 read `AutoWield`'s arguments 4 and 5 in the wrong order and
            //    concluded from `allow_sort = 0` that a wield is retried exactly once.
            //    The flag the retry actually passes as 1 is argument 4, `allow_swap` —
            //    the one that arms the latch — so **a wield is retried once PER
            //    BLOCKER**: this second `AutoWield` may find a different blocker, arm
            //    the latch again through `apply_plan`, and stow that one too. The chain
            //    still terminates, because every round takes one item off the doll and
            //    §3.14.9 step 1 refuses to stow the item it is trying to wield.
            //    (Dropping a two-hander while a one-hander AND a shield are wielded is
            //    the two-round case: stow the weapon, retry, stow the shield, retry.)
            //    And `quiet_gate = 0` (§3.14.9 step 3, §3.14.5's caller table): the
            //    retry's `AutoWield` prints every sentence it reaches — the next round's
            //    *Moving %s to your backpack*, `AutoWieldIsLegal`'s three, the ammo
            //    arm's *You cannot wield more %s*, the shirt+pants line, the
            //    someone-else line — exactly as the first call did (item DMSG4; this
            //    ran the retry quiet until then). The occupied-slot lines stay silent
            //    on their own `allow_swap` gate.
            let sent = self.run_drop_plan(
                move |ctx| ac_inventory::place::auto_wield(ctx, item, side, true, true),
                &d,
            );
            if sent.is_none() {
                // Step 4: a retry that returns false ends the gesture — the only
                // "silently" in §3.14.9 is `ACCWeenieObject::SetWaitingState(blockedID,
                // 0)` clearing the pending ghost, which this client does not draw, so
                // there is nothing to clear here. Whatever the retry printed stands.
            }
        }
    }

    /// `SelectionPreviousSelection` (keymap P, `panels.md` §6.21.4): re-target
    /// to `prevSelectedID`, whose **only** test is `!= 0`. The slot is ONE
    /// deep, not N — the 2-deep toggle a player observes is emergent, because
    /// re-selecting A writes the outgoing B back into the slot; a third press
    /// returns to A. It does not care what kind of thing either was: an item
    /// in a pack, an NPC, a monster, a portal.
    ///
    /// **No liveness or range check** (§6.21.5): `SetSelectedObject` skips the
    /// `selected` flag write when the object is gone but still sets the id and
    /// broadcasts, so retail *does* re-select a target that has died or walked
    /// away and the panels simply render an unknown id. The stale-target rule
    /// this used to apply was DERIVED and is a divergence — A·R15 settled it.
    pub fn select_previous(&mut self) {
        let Some(prev) = self.prev_selected.clone() else {
            self.log("no previous selection");
            return;
        };
        self.log(&format!("selected: {} ({:#010x})", prev.1, prev.0));
        self.set_selected(Some(prev.0));
    }

    /// `SelectionPickUp` — **`CPlayerSystem::PlaceInBackpack(item, false)` and nothing
    /// else** (`world/inventory.md` §3.14.6: the two keymap commands §6.21 names are one
    /// function with the boolean flipped, and `SelectionPickUp` passes `false`).
    ///
    /// This used to hand-build the message: resolve `mOpenContainerID` (or the player,
    /// for `MainPackPreferred`) and send §6.18's put-or-split straight at it, skipping
    /// §3.14.2 entirely. That is board defect 39 — the key that stows an item, picks one
    /// off the ground and loots a corpse never ran **any** of the resolver, so it never
    /// ran step 5's auto-merge probe and partial stacks would not consolidate. Both
    /// halves of the gesture live in `place_in_backpack`: the hint rule is §3.14.6's own
    /// step 2, and `merge = 1` is in its call to `AttemptToPlaceInContainer`.
    pub fn pick_up_selected(&mut self) {
        let Some((id, name)) = self.selected.clone() else {
            self.log("nothing selected to pick up");
            return;
        };
        if self.session.player_id().is_none() {
            return;
        }
        let drag = ItemDrag::synthetic(id);
        self.log(&format!("SelectionPickUp {name} (§3.14.6)"));
        let sent = self.run_drop_plan(
            move |ctx| ac_inventory::place::place_in_backpack(ctx, id, false),
            &drag,
        );
        if sent.is_some() {
            self.show_pending_in_player(id);
        }
        self.last_pick_up = sent;
    }

    /// `SelectionMoveToMainPack` (`ui/panels.md` §6.21.1 / §6.21.2) —
    /// `CPlayerSystem::PlaceInBackpack(selectedID, TRUE)`: [`App::pick_up_selected`]'s one
    /// function with the boolean flipped (`world/inventory.md` §3.14.6 step 2 — the main pack
    /// whatever pack is open or the option says), item IS1.
    /// Item EXT6: a host's move of `item` into `container` — `PlaceInBackpack(item, false)`
    /// for the player (or 0), else `AttemptToPlaceInContainer(item, player, container, merge,
    /// placement)` — through [`App::run_drop_plan`] on a synthetic drag. `true` = sent.
    pub fn move_item(&mut self, item: u32, container: u32, placement: i32) -> bool {
        let Some(me) = self.session.player_id().map(|p| p.0) else {
            return false;
        };
        let drag = ItemDrag::synthetic(item);
        let sent = if container == 0 || container == me {
            self.run_drop_plan(
                move |ctx| ac_inventory::place::place_in_backpack(ctx, item, false),
                &drag,
            )
        } else {
            self.run_drop_plan(
                move |ctx| {
                    ac_inventory::place::attempt_to_place_in_container(
                        ctx, item, me, container, true, placement,
                    )
                },
                &drag,
            )
        };
        if sent.is_some() {
            self.show_pending_in_player(item);
        }
        sent.is_some()
    }

    /// Item EXT15: a host's wield by id into a named side — `AutoWield(item, side, 0, 1, 0)`
    /// through [`App::run_drop_plan`] on a synthetic drag, the paperdoll drop's own call
    /// (§3.14.5's caller table: `prefer_other_side = 0`, the named cell means that cell).
    /// `offhand` picks the left side (the shield slot). `true` = sent.
    pub fn wield_item(&mut self, item: u32, offhand: bool) -> bool {
        let side = if offhand {
            ac_inventory::place::Side::Left
        } else {
            ac_inventory::place::Side::Right
        };
        let drag = ItemDrag::synthetic(item);
        let sent = self.run_drop_plan(
            move |ctx| ac_inventory::place::auto_wield(ctx, item, side, true, false),
            &drag,
        );
        sent.is_some()
    }

    /// Item EXT7: a host's stack merge — `AttemptMerge(from, into, quiet = false)` through
    /// [`App::run_drop_plan`] on a synthetic drag, exactly the drop of `from` onto `into`
    /// (§3.14.4: the whole source clamped to the destination's headroom). `true` = sent.
    pub fn merge_stack(&mut self, from: u32, into: u32) -> bool {
        let drag = ItemDrag::synthetic(from);
        self.run_drop_plan(
            move |ctx| ac_inventory::place::attempt_merge(ctx, from, into, false),
            &drag,
        )
        .is_some()
    }

    pub fn move_selected_to_main_pack(&mut self) {
        let Some((id, name)) = self.selected.clone() else {
            self.log("nothing selected to place in the main pack");
            return;
        };
        if self.session.player_id().is_none() {
            return;
        }
        let drag = ItemDrag::synthetic(id);
        self.log(&format!("SelectionMoveToMainPack {name} (§3.14.6)"));
        if self
            .run_drop_plan(
                move |ctx| ac_inventory::place::place_in_backpack(ctx, id, true),
                &drag,
            )
            .is_some()
        {
            self.show_pending_in_player(id);
        }
    }

    /// `SelectionGive` / `SelectionDrop` — `CPlayerSystem::OnAction`'s cases `0x15` / `0x16`
    /// (`ui/actions.md` §4.1 / §4.2, A·R355; item KB2 over IS1). Both end in
    /// `ItemHolder::AttemptPlaceIn3D` (`world/inventory.md` §3.14.3) — the resolver the 3-D
    /// view's drop runs — behind the arm's own preconditions, and both are consumed on every
    /// path.
    ///
    /// **Give** (§4.1): nothing unless the current and previous selections are both set and
    /// differ; then the PREVIOUS selection must be a known object whose `ITEM_TYPE` has bit
    /// `0x10` (`TYPE_CREATURE`) → `AttemptPlaceIn3D(selected, prev, 0)`, then
    /// `SetSelectedObject(prev, 0)` (the recipient re-selected); else the `0x1A` line.
    /// **Drop** (§4.2): nothing without a selection; a known object the player owns →
    /// `AttemptPlaceIn3D(selected, 0, 1)`; else *"You must pick that up first"* at `0x1A`.
    pub fn selection_place_in_3d(&mut self, give: bool) {
        let sel = self.selected.as_ref().map_or(0, |(g, _)| *g);
        let prev = self.prev_selected.as_ref().map_or(0, |(g, _)| *g);
        if give {
            if sel == 0 || prev == 0 || sel == prev {
                self.log("SelectionGive: needs two different selections — nothing (§4.1 step 2)");
                return;
            }
            let creature = self
                .session
                .objects()
                .find(|o| o.gid.0 == prev)
                .is_some_and(|o| o.object_type & ac_inventory::place::TYPE_CREATURE != 0);
            if !creature {
                self.add_text_to_scroll(GIVE_REFUSAL, ac_combat::text::REFUSAL_TYPE, 0);
                return;
            }
            self.log(&format!(
                "SelectionGive {} -> {} (§4.1, §3.14.3)",
                self.object_name(sel),
                self.object_name(prev)
            ));
            let drag = ItemDrag::synthetic(sel);
            self.run_drop_plan(
                move |ctx| ac_inventory::place::attempt_place_in_3d(ctx, sel, prev, false),
                &drag,
            );
            self.set_selected(Some(prev));
            return;
        }
        if sel == 0 {
            self.log("SelectionDrop: nothing selected — nothing (§4.2)");
            return;
        }
        if !self.owned_by_player(sel) {
            self.add_text_to_scroll(DROP_REFUSAL, ac_combat::text::REFUSAL_TYPE, 0);
            return;
        }
        self.log(&format!(
            "SelectionDrop {} (§4.2, §3.14.3)",
            self.object_name(sel)
        ));
        let drag = ItemDrag::synthetic(sel);
        self.run_drop_plan(
            move |ctx| ac_inventory::place::attempt_place_in_3d(ctx, sel, 0, true),
            &drag,
        );
    }

    /// `gmToolbarUI::UseShortcut(slot, use = true)` @0xBD350 (`panels.md` §6.22.6):
    /// read the well's object, and then either **complete a pending targeted action**
    /// on it — "a hotbar click is a valid target picker" (§6.23.3) — or use it.
    ///
    /// An UNBOUND well is not a broken one. `default.keymap` binds wells 1–9 and
    /// 14–18 and leaves 10–13 with no key at all; those four are reached by the mouse,
    /// and they still take a drag-placed item like any other well.
    pub fn use_shortcut(&mut self, slot: i32) {
        self.use_shortcut_as(slot, true);
    }

    /// `UseShortcut(well, use)` in full (`ui/panels.md` §6.22.10, A·R326, item QS2): an EMPTY
    /// well reads id 0. A live target mode → `ExecuteTargetModeForItem` on a non-zero id,
    /// then `SetTargetMode(0)` whatever the id (a key on an empty well just cancels the
    /// cursor). Else Use → `UseObject(id)` (id 0: nothing); Select → `SetSelectedObject(id,
    /// 0)` — on an empty well the selection is CLEARED. Nothing is sent by a select.
    pub fn use_shortcut_as(&mut self, slot: i32, use_: bool) {
        if !(0..bind::shortcuts::SLOTS as i32).contains(&slot) {
            return;
        }
        let object = self
            .session
            .player_description()
            .and_then(|d| bind::shortcuts::object_in(&d.module, slot))
            .unwrap_or(0);
        if self.target_mode != place::TargetMode::None {
            if object != 0 {
                self.execute_target_mode_for_item(object);
            }
            // `UseShortcut` executes, then clears — a key has no deferred leave (item MK2).
            self.set_target_mode(place::TargetMode::None, 0);
            return;
        }
        if use_ {
            if object == 0 {
                self.log(&format!("hotbar well {} is empty", slot + 1));
                return;
            }
            self.use_object(object);
        } else {
            self.set_selected((object != 0).then_some(object));
        }
    }
}

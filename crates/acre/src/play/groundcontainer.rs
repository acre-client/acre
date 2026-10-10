//! The ground container — `ClientUISystem::SetGroundObject`, `OnViewContents` and the
//! window they drive, `gmExternalContainerUI` (`ui/panels.md` §6.26.6; `ui/chat.md` §3.8.1
//! side call 1; `world/inventory.md` §3.15 post-switch 2 / §3.15.3 item 7;
//! `net/messages-inbound.md` §3.8.3) — items LT1 / LT2.
//!
//! **Open.** A double-click on a corpse or chest sends `0x0036` and, at the request,
//! `AttemptSetGroundObject` → `SetGroundObject(id, 1)`: `groundObject` = `requestedGroundObject`
//! = `id`, a corpse marked opened — and NO window. The window opens when the server's
//! `0x0196 ViewContents` names `requestedGroundObject` (`OnViewContents`, the session's
//! [`crate::Event::GroundContents`]). A chest the server never answers never shows it.
//!
//! **Close.** Every close is the panel's own hide (the X button `0x10000068`, the range
//! exit, another env panel, leaving the world); the hide's one callee is
//! `CloseCurrentContainer`, which USES the container again (`0x0036`) and clears only the
//! window. `ClientUISystem` forgets the object when the server's `0x0052` answers
//! (`SetGroundObject(0, false)` — no `0x0195`).
//!
//! The lists read the model at every compose ([`App::cell_objects`]): the top cell and the
//! column the window's `groundObjectID`, the grid its bound container.

use std::collections::HashSet;

use ac_ui::panels::external as ids;

use crate::play::app::App;
use crate::play::vendor::CHECK_GROUND_OBJECT_INTERVAL;
use crate::rangecheck::RangeHandler;

/// `BF_CORPSE` — `_bitfield` bit 13, what `IsCorpse()` reads (`panels.md` §6.11.6 table).
pub const BF_CORPSE: u32 = 0x2000;
/// `BF_OPENABLE` — `_bitfield` bit 0 (`world/inventory.md` §3.14.10).
pub const BF_OPENABLE: u32 = 0x1;
/// `ITEM_TYPE::TYPE_CREATURE` — the weenie's `IsCreature` / `InqType` test.
pub const TYPE_CREATURE: u32 = 0x10;
/// `gmExternalContainerUI`'s close button (`panels.md` §6.26.6 item 1).
pub const CLOSE_BUTTON: u32 = 0x1000_0068;
/// `AttemptSetGroundObject` step 3's line.
pub const NO_REPRESENTATION: &str = "The object has no representation on the client.";

/// The ground container's client-side state (`ClientUISystem::groundObject` itself is the
/// session's).
#[derive(Debug, Default)]
pub struct GroundContainer {
    /// `gmExternalContainerUI::groundObjectID` (`+0x610`): the object the window shows —
    /// its top cell and its column's parent. Zeroed by `CloseCurrentContainer`.
    pub window: u32,
    /// The container the window's grid is bound to (`m_itemList`'s `parentContainerID`):
    /// the ground object at the open, or a pack in its column after a click (§6.26.3.1).
    /// `CloseCurrentContainer` leaves it (§6.26.6 item 4 step 3).
    pub grid: u32,
    /// `ACCWeenieObject::m_openedCorpses` (`panels.md` §6.11.6.5): written by
    /// `SetGroundObject` at the request, erased by `SetCorpseDeleted`. Client-only, never
    /// sent. Item CB4's `SelectNext` corpse arm reads it through
    /// [`App::has_corpse_been_opened`].
    pub opened_corpses: HashSet<u32>,
}

impl App {
    /// `ACCWeenieObject::IsCorpse` — `_bitfield` bit 13.
    pub fn is_corpse(&self, id: u32) -> bool {
        self.session
            .inventory()
            .get(id)
            .is_some_and(|_| self.session.object_bitfield(id) & BF_CORPSE != 0)
    }

    /// `ACCWeenieObject::HasCorpseBeenOpened(id)` — membership (`panels.md` §6.11.6.5).
    pub fn has_corpse_been_opened(&self, id: u32) -> bool {
        self.ground.opened_corpses.contains(&id)
    }

    /// `ACCWeenieObject::SetCorpseDeleted(id)` — from `ACCObjectMaint::DeleteObject`.
    pub fn set_corpse_deleted(&mut self, id: u32) {
        self.ground.opened_corpses.remove(&id);
    }

    /// `ItemHolder::AttemptSetGroundObject(id)` (`panels.md` §6.26.6 item 6; `world/
    /// inventory.md` §3.15 post-switch 2). It sends nothing — the `0x0036` already went out
    /// — and every refusal is a `0x1A` line: the inventory-request gate's own line; *"The
    /// object has no representation on the client."*; no `BF_OPENABLE` → a creature
    /// silently, anything else *"The %s is locked"*. Otherwise `SetGroundObject(id, 1)`.
    pub fn attempt_set_ground_object(&mut self, id: u32) {
        // Step 2: `IsPlayerReadyToMakeInventoryRequest(0)` and its own line.
        if let Err(e) = self.session.inventory_request_gate() {
            let line = match e {
                crate::ItemGateError::AttackInProgress => {
                    "You cannot move or use an item while attacking"
                }
                _ => ac_inventory::place::refusal::ONE_AT_A_TIME,
            };
            self.add_text_to_scroll(line, 0x1A, 0);
            return;
        }
        // Step 3: the object must resolve.
        let Some(_node) = self.session.inventory().get(id) else {
            self.add_text_to_scroll(NO_REPRESENTATION, 0x1A, 0);
            return;
        };
        // Step 4: `BF_OPENABLE` on the client's copy of the bitfield.
        if self.session.object_bitfield(id) & BF_OPENABLE == 0 {
            let creature = self
                .session
                .objects()
                .find(|o| o.gid.0 == id)
                .is_some_and(|o| o.object_type & TYPE_CREATURE != 0);
            if !creature {
                let line = format!("The {} is locked", self.object_name(id));
                self.add_text_to_scroll(&line, 0x1A, 0);
            }
            return;
        }
        // Step 5.
        self.set_ground_object(id, true);
    }

    /// `ClientUISystem::SetGroundObject(id, notify)` (`panels.md` §6.26.6 item 5). Nothing
    /// when `id` is the open ground object. Otherwise: (a) an open vendor closes (U98's
    /// arm); **(b)–(d) only when an old ground object is open**: its contents queued for
    /// destruction, the window's notice with 0 (flushed, unwatched, hidden — no Use), and
    /// with `notify` `0x0195 {old}` — so `0x0195` never carries 0; (e) a selection inside
    /// the old container cleared; (f) `groundObject` = `requestedGroundObject` = `id`, and
    /// a non-zero corpse marked opened. It never opens the window.
    pub fn set_ground_object(&mut self, id: u32, notify: bool) {
        self.set_ground_object_queuing(id, notify, None);
    }

    /// [`App::set_ground_object`] with the old container's contents supplied by the caller
    /// — the server's `0x0052`, whose `StopViewingObjectContents` dropped the lists before
    /// the play layer ran (`panels.md` §6.26.6 item 8 has the queue step first).
    fn set_ground_object_queuing(&mut self, id: u32, notify: bool, contents: Option<Vec<u32>>) {
        let old = self.session.ground_object();
        if id == old {
            return;
        }
        // (a) The vendor arm (U98). Read off the panel's `shopVendorID`: this client's
        // session stores an arriving vendor's `vendorID` before `Handle_VendorInfo`'s own
        // `SetGroundObject(0, 1)` runs, and §6.6.3 item 3 has no ground object open while a
        // vendor is, so the arm is only ever reached with the window's vendor.
        if self.vendor.shop_vendor != 0 {
            self.log("ground: SetGroundObject closes the open vendor (panels.md §6.6.3 item 3)");
            self.vendor_panel_visible(false);
        }
        if old != 0 {
            // (b) `AddContentsToDestructionQueue(old)` — both id lists, when it resolves.
            let contents = contents.unwrap_or_else(|| {
                let model = self.session.inventory();
                if model.get(old).is_none() {
                    return Vec::new();
                }
                let c = ac_types::ObjectId(old);
                crate::items::pack_items(model, c)
                    .into_iter()
                    .chain(crate::items::pack_containers(model, c))
                    .collect()
            });
            let now = self.now();
            for c in contents {
                self.objmaint.add_object_to_be_destroyed(c, now);
            }
            // (c) The notice with 0: the window flushed, unwatched and hidden. Its hide
            // arm finds `groundObjectID` already 0 and sends no Use (item 4 (b)).
            self.external_set_ground_object(0);
            // (d) `Event_NoLongerViewingContents(old)` — ungated (`messages-outbound.md`
            // §3.8.8 / §3.8.10).
            if notify {
                let action = ac_proto::items::ItemAction::NoLongerViewingContents {
                    container: ac_types::ObjectId(old),
                };
                match self.session.send_item_action(&action) {
                    Ok(step) => {
                        let _ = self.emit(&step);
                        self.log(&format!("-> NoLongerViewingContents {old:#010x} (0x0195)"));
                    }
                    Err(e) => self.log(&format!("ground: 0x0195 not sent: {e:?}")),
                }
            }
        }
        // (e) The selection, when it is an item inside the container that closed.
        if let Some(sel) = self.selected.as_ref().map(|(g, _)| *g) {
            if old != 0 && sel != old && self.session.inventory().owned_by_object(sel, old) {
                self.set_selected(None);
            }
        }
        // (f) The store, and `SetCorpseOpened` — at the request.
        self.session.set_ground_object(id);
        if id != 0 && self.is_corpse(id) {
            self.ground.opened_corpses.insert(id);
        }
        self.log(&format!(
            "ground: SetGroundObject({}, {}) — was {}",
            if id == 0 {
                "0".to_string()
            } else {
                self.object_name(id)
            },
            u32::from(notify),
            if old == 0 {
                "none".to_string()
            } else {
                self.object_name(old)
            },
        ));
    }

    /// `ClientUISystem::OnViewContents`' second half (`panels.md` §6.26.6 item 2): a
    /// `0x0196` for `requestedGroundObject` → `CM_Item::SendNotice_SetGroundObject` → the
    /// window's `SetGroundObject(container)`. (The session recorded the list, cleared the
    /// gate and made the test before raising [`crate::Event::GroundContents`].)
    pub fn ground_contents(&mut self, container: u32) {
        // The two capacity bytes as the wire carried them and as retail reads them,
        // sign-extended (`panels.md` §6.26.2, A·R289 — this shard's chests send 0xFF / 0xFF).
        let caps = self.session.inventory().get(container).map(|n| {
            format!(
                "items {:#04x} ({}), containers {:#04x} ({})",
                n.weenie.items_capacity,
                n.weenie.items_capacity_signed(),
                n.weenie.containers_capacity,
                n.weenie.containers_capacity_signed()
            )
        });
        self.log(&format!(
            "ground: 0x0196 for {} (requestedGroundObject) — the window opens; capacity {}",
            self.object_name(container),
            caps.as_deref().unwrap_or("unknown")
        ));
        self.external_set_ground_object(container);
    }

    /// `ClientUISystem::OnViewContents`' first half, for EVERY `0x0196`: the container's
    /// contents leave the destruction queue (§6.26.6 item 2, a decompile-tagged half).
    pub fn view_contents_unqueue(&mut self, contents: &[u32]) {
        for &c in contents {
            self.objmaint.remove_object_to_be_destroyed(c);
        }
    }

    /// The case `0x0052` naming the open ground object (§6.26.6 item 8):
    /// `SetGroundObject(0, false)` — contents queued first, the window's notice(0), no
    /// `0x0195`, `groundObject` = 0. (`RecordResponse` and `StopViewingObjectContents` were
    /// the session's.)
    pub fn ground_closed_by_server(&mut self, container: u32, contents: Vec<u32>) {
        self.log(&format!(
            "ground: 0x0052 closed {} — SetGroundObject(0, 0)",
            self.object_name(container)
        ));
        self.set_ground_object_queuing(0, false, Some(contents));
    }

    /// `gmExternalContainerUI::SetGroundObject(id)` (`panels.md` §6.26.6 item 3), in order:
    /// the old object's range watch dropped; `groundObjectID` = `id`; the top cell and the
    /// column bound to it; the grid opened on it (0 when it is not a container); `id` 0 →
    /// hidden; else the range watch at its `_useRadius` (radii on, full 3-D, 1.0 s; 0.0 for
    /// an object created with none — no weenie, no watch) and shown through the env law.
    pub fn external_set_ground_object(&mut self, id: u32) {
        // 1–2.
        if self.ground.window != 0 {
            self.range_checks.unregister_all(RangeHandler::Ground);
        }
        self.ground.window = id;
        self.item_notice();
        // 3–5: the lists read `window` / `grid` at compose. `ItemList_OpenContainer`
        // fails for 0 or a non-container → the grid is bound to 0.
        let container = self.session.inventory().get(id).is_some_and(|n| {
            self.session.object_bitfield(id) & 0x0080_0000 != 0
                || n.weenie.items_capacity != 0
                || n.weenie.containers_capacity != 0
        });
        self.ground.grid = if id != 0 && container { id } else { 0 };
        self.item_notice();
        let Some(root) = self.ui.index_of(ids::ROOT) else {
            self.log("ground: gmExternalContainerUI is not in the gameplay tree");
            return;
        };
        let Some(pid) = self.ui.input.panel_id_of(&self.ui.gameplay, root) else {
            self.log("ground: gmExternalContainerUI has no PanelID");
            return;
        };
        // 6.
        if id == 0 {
            if self.ui.gameplay.is_shown(root) {
                self.env_panel_visible(root, pid, false);
            }
            return;
        }
        // 7.
        let radius = self
            .session
            .objects()
            .find(|o| o.gid.0 == id)
            .map(|o| o.use_radius.unwrap_or(0.0));
        if let Some(r) = radius {
            let now = self.now();
            self.range_checks.register(
                RangeHandler::Ground,
                id,
                f64::from(r),
                true,
                false,
                CHECK_GROUND_OBJECT_INTERVAL,
                0.0,
                now,
            );
            self.log(&format!(
                "ground: watching {} at its _useRadius {r} m every {CHECK_GROUND_OBJECT_INTERVAL} s",
                self.object_name(id)
            ));
        }
        // 8.
        self.env_panel_visible(root, pid, true);
        let rows = self.cell_objects(ids::ITEM_LIST).len();
        self.item_list_scroll_to_show(ids::ITEM_LIST, rows, 0);
    }

    /// Hide the window — `SetVisible(false)` → the env law, whose hide arm runs
    /// [`App::ground_on_hidden`].
    pub fn ground_panel_hide(&mut self) {
        let Some(root) = self.ui.index_of(ids::ROOT) else {
            return;
        };
        let Some(pid) = self.ui.input.panel_id_of(&self.ui.gameplay, root) else {
            return;
        };
        if self.ui.gameplay.is_shown(root) {
            self.env_panel_visible(root, pid, false);
        }
    }

    /// Is the ground-container window shown?
    pub fn ground_shown(&self) -> bool {
        self.ui
            .index_of(ids::ROOT)
            .is_some_and(|r| self.ui.gameplay.is_shown(r))
    }

    /// `gmExternalContainerUI::OnVisibilityChanged(false)` → `CloseCurrentContainer` (its
    /// ONE caller, §6.26.6 item 4): with `groundObjectID` ≠ 0, `ItemHolder::UseObject` on
    /// it (the `0x0036` that asks the server to close — its `SetGroundObject(id, 1)` a
    /// no-op), the range watch dropped, `groundObjectID` = 0, the top cell flushed and the
    /// column bound to 0. The grid is left bound. Never `ClientUISystem::SetGroundObject`,
    /// never `0x0195`.
    pub fn ground_on_hidden(&mut self) {
        let object = self.ground.window;
        if object == 0 {
            return;
        }
        self.log(&format!(
            "ground: the window hid — CloseCurrentContainer uses {} again",
            self.object_name(object)
        ));
        self.use_object(object);
        self.range_checks.unregister_all(RangeHandler::Ground);
        self.ground.window = 0;
        self.item_notice();
    }

    /// `gmExternalContainerUI::OnObjectRangeExit(id)` (§6.26.6 item 1): the open ground
    /// object → the panel's own `SetVisible(false)`; anything else nothing.
    pub fn ground_range_exit(&mut self, id: u32) {
        if id == 0 || id != self.ground.window {
            return;
        }
        let measure = self.ground_exit_measure(id);
        self.log(&format!(
            "ground: {} left its use radius — the window closes ({measure})",
            self.object_name(id)
        ));
        self.ground_panel_hide();
    }

    /// `ListenToElementMessage`: message 1 from the close button `0x10000068` →
    /// `SetVisible(false)`. Answers whether `element` was that button.
    pub fn ground_button_press(&mut self, element: usize) -> bool {
        let Some(b) = self.ui.index_of(CLOSE_BUTTON) else {
            return false;
        };
        if element != b && !self.ui.gameplay.is_descendant(element, b) {
            return false;
        }
        self.ground_panel_hide();
        true
    }

    /// The two `ServerSaysMoveItem` listeners (§6.26.6 items 1, 5, 9): `CPlayerSystem`'s —
    /// the ground object ITSELF moved → `SetGroundObject(0, 1)`; the window's — the pack
    /// the grid shows left for somewhere other than the ground object →
    /// `m_topContainer->ItemList_OpenFirstContainer()`, the grid back on the top cell's
    /// object.
    pub fn ground_move_notice(&mut self, item: u32, new_container: u32) {
        if item != 0 && item == self.session.ground_object() {
            self.set_ground_object(0, true);
        }
        if item != 0
            && item == self.ground.grid
            && item != self.ground.window
            && new_container != self.ground.window
        {
            self.ground.grid = self.ground.window;
            self.item_notice();
        }
    }

    /// `OnItemListDragOver` on the grid (§6.26.6 item 1): `DragItemAcceptable(item, 1)` —
    /// no ground object (or it no longer resolves) → accept; the dragged item unknown →
    /// refuse; else `ItemHolder::CheckHookStatus(item, ground)` (`world/inventory.md`
    /// §3.14.2's housing-hook filter).
    pub fn ground_drag_acceptable(&self, item: u32) -> bool {
        let ground = self.ground.window;
        let model = self.session.inventory();
        if ground == 0 || model.get(ground).is_none() {
            return true;
        }
        if model.get(item).is_none() {
            return false;
        }
        self.hover_state(|ctx| ac_inventory::place::check_hook_status(ctx, item, ground).0)
    }

    /// §6.26.3.1's action-7 container branch for the ground rig: the clicked cell's
    /// object is pushed into the grid (`ItemList_SetParentContainer(childList, item)`).
    /// Answers whether `list` is one of the ground rig's container lists.
    pub fn ground_container_press(&mut self, list: u32, object: u32) -> bool {
        if ids::child_list(list).is_none() {
            return false;
        }
        if self.ground.grid != object {
            self.ground.grid = object;
            self.item_notice();
            let rows = self.cell_objects(ids::ITEM_LIST).len();
            if rows > 0 {
                self.item_list_scroll_to_show(ids::ITEM_LIST, rows, 0);
            }
        }
        true
    }
}

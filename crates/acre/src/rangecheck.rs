//! **Item SL2** — `CPlayerSystem`'s object-range-handler machine (`ui/panels.md` §6.21.5.1,
//! A·R254): ONE watch list, swept once per frame, for every panel that must let go of a
//! distant object. The selection (§6.21.5.1 items 5–7) is its first client; the trade
//! window's partner watch (§6.21.5.1's table) is the next.
//!
//! The machine decides nothing about what an exit MEANS: [`ObjectRangeChecks::sweep`]
//! returns the exits (and the never-used timeouts) and the caller dispatches them to the
//! handler named in the record. Dispatching after the walk instead of from inside it is
//! the same machine because a registration always REPLACES (item 2): at most one live
//! node exists per `(handler, id)`, so no node the walk has still to visit can be the one
//! a handler re-registers or unwatches.

use ac_types::position::Position;

/// `m_handler` — which `ObjectRangeHandler` a record calls back. One variant per
/// registrant class in §6.21.5.1's client table; only the ones this client builds exist.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RangeHandler {
    /// `CPlayerSystem` itself: `RecvNotice_SetSelectedItem` registers, `OnObjectRangeExit`
    /// answers (§6.21.5.1 items 5–6).
    Selection,
    /// `gmSecureTradeUI`: `RecvNotice_RegisterTrade` registers the partner at 5.0,
    /// `OnObjectRangeExit` closes (`net/messages-outbound.md` §3.16.2.1) — item TR1.
    Trade,
    /// `gmVendorUI`: `OpenVendor` registers the vendor at its `_useRadius`,
    /// `OnObjectRangeExit` hides the window (`ui/panels.md` §6.6.3 item 1) — item VW1.
    Vendor,
    /// `gmExternalContainerUI`: `SetGroundObject` registers the open ground container at
    /// its `_useRadius` (`ui/panels.md` §6.21.5.1's table, a decompile-tagged row) — item LT1.
    Ground,
    /// `gmSlumlordUI`: `RecvNotice_UpdateHouseProfile` registers the slumlord at
    /// `MaxLordDistance` 9.0 m every 1.0 s; `OnObjectRangeExit` hides the panel
    /// (`ui/slumlord.md` §1 step 4, §8) — item HP1.
    Slumlord,
    /// `gmBookUI`: `OpenBook` registers an UNOWNED book at its `_useRadius` every 1.0 s;
    /// `OnObjectRangeExit` hides the panel (`ui/book.md` §3 step 6, §5) — item BK1.
    Book,
}

/// `ObjectRangeInfo` (§6.21.5.1 item 1): the record, field for field.
#[derive(Debug, Clone, PartialEq)]
pub struct ObjectRangeInfo {
    pub handler: RangeHandler,
    pub object_id: u32,
    pub range: f64,
    pub use_radii: bool,
    pub ignore_z_delta: bool,
    pub time_interval: f64,
    pub time_out: f64,
    pub execute_at_time: f64,
    pub next_update: f64,
    pub queued_for_deletion: bool,
}

/// What one sweep asks of its handlers (§6.21.5.1 item 3).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RangeFire {
    /// `m_handler->OnObjectRangeExit(id)`.
    Exit(RangeHandler, u32),
    /// `m_handler->OnObjectRangeTimeout(id)` — every registrant passes `timeOut = 0`, so in
    /// retail this arm never runs; it is kept because the record carries it.
    Timeout(RangeHandler, u32),
}

/// `CPlayerSystem::m_objectRangeCheckList` — index 0 is the HEAD (newest first).
#[derive(Debug, Default, Clone)]
pub struct ObjectRangeChecks {
    list: Vec<ObjectRangeInfo>,
}

impl ObjectRangeChecks {
    /// `RegisterObjectRangeHandler` (item 2): mark every `(handler, id)` node queued — a
    /// re-register REPLACES — then insert the new node at the head, first due at
    /// `now + interval`.
    #[allow(clippy::too_many_arguments)]
    pub fn register(
        &mut self,
        handler: RangeHandler,
        object_id: u32,
        range: f64,
        use_radii: bool,
        ignore_z_delta: bool,
        time_interval: f64,
        time_out: f64,
        now: f64,
    ) {
        self.unregister(handler, object_id);
        self.list.insert(
            0,
            ObjectRangeInfo {
                handler,
                object_id,
                range,
                use_radii,
                ignore_z_delta,
                time_interval,
                time_out,
                execute_at_time: now + time_out,
                next_update: now + time_interval,
                queued_for_deletion: false,
            },
        );
    }

    /// `UnregisterObjectRangeHandler(handler, id)`: MARK the nodes; the sweep unlinks.
    pub fn unregister(&mut self, handler: RangeHandler, object_id: u32) {
        for n in self
            .list
            .iter_mut()
            .filter(|n| n.handler == handler && n.object_id == object_id)
        {
            n.queued_for_deletion = true;
        }
    }

    /// `UnregisterAllObjectRangeHandlers(handler)`: mark every node of that handler.
    pub fn unregister_all(&mut self, handler: RangeHandler) {
        for n in self.list.iter_mut().filter(|n| n.handler == handler) {
            n.queued_for_deletion = true;
        }
    }

    /// `CPlayerSystem::End` — leaving the world flushes the whole list.
    pub fn flush(&mut self) {
        self.list.clear();
    }

    /// The live (unqueued) nodes, head first — for a log line.
    pub fn live(&self) -> impl Iterator<Item = &ObjectRangeInfo> {
        self.list.iter().filter(|n| !n.queued_for_deletion)
    }

    /// `CalculateObjectRangeChecks` (item 3), once per frame. Per node in list order: a
    /// queued node is unlinked; a node with `now > m_nextUpdate` (strict) is rescheduled
    /// at `now + interval` and tested — out of range → [`RangeFire::Exit`] and the node is
    /// marked (an exit fires ONCE); in range → [`RangeFire::Timeout`] only when
    /// `timeOut > 0` and `now > m_executeAtTime`. `in_range` is
    /// `ACCWeenieObject::ObjectsInRange` for the node (see [`objects_in_range`]).
    pub fn sweep(
        &mut self,
        now: f64,
        mut in_range: impl FnMut(&ObjectRangeInfo) -> bool,
    ) -> Vec<RangeFire> {
        let mut fires = Vec::new();
        self.list.retain_mut(|n| {
            if n.queued_for_deletion {
                return false;
            }
            if now > n.next_update {
                n.next_update = now + n.time_interval;
                if !in_range(n) {
                    fires.push(RangeFire::Exit(n.handler, n.object_id));
                    n.queued_for_deletion = true;
                } else if n.time_out > 0.0 && now > n.execute_at_time {
                    fires.push(RangeFire::Timeout(n.handler, n.object_id));
                    n.queued_for_deletion = true;
                }
            }
            true
        });
        fires
    }
}

/// One side of `ObjectsInRange`: the physics object's `m_position`, and — for the
/// `useRadii` cylinder arm — its `CPartArray::GetRadius` / `GetHeight` (0 with no part
/// array).
#[derive(Debug, Clone, Copy)]
pub struct RangeBody {
    pub position: Position,
    pub radius: f32,
    pub height: f32,
}

/// `ACCWeenieObject::ObjectsInRange(id, player, range, useRadii, ignoreZDelta)`
/// (§6.21.5.1 item 4). Either side missing from the physics object table → "out of range".
/// `ignoreZDelta` → `Position::xy_distance` (`get_offset`'s x/y only; `useRadii` ignored);
/// else `useRadii` → `Position::cylinder_distance`, else `Position::distance` (3-D). In
/// range iff `d ≤ range`, against the f64 range as given.
pub fn objects_in_range(
    object: Option<RangeBody>,
    player: Option<RangeBody>,
    range: f64,
    use_radii: bool,
    ignore_z_delta: bool,
) -> bool {
    let (Some(o), Some(p)) = (object, player) else {
        return false;
    };
    let d = if ignore_z_delta {
        let off = o.position.get_offset(&p.position);
        (off.x * off.x + off.y * off.y).sqrt()
    } else if use_radii {
        return cylinder_distance(o, p) <= range;
    } else {
        o.position.distance(&p.position)
    };
    f64::from(d) <= range
}

/// `Position::cylinder_distance(r₁, h₁, p₁, r₂, h₂, p₂)` — the ONE body
/// ([`ac_types::Position::cylinder_distance`], `physics/movement.md` §3.8.2 (b)), with `a` the
/// first position.
pub fn cylinder_distance(a: RangeBody, b: RangeBody) -> f64 {
    a.position
        .cylinder_distance(a.radius, a.height, &b.position, b.radius, b.height)
}

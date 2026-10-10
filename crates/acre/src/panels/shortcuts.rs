//! The hotbar's shortcut manager — `ui/panels.md` **§6.22** (the model; A·R17) +
//! `net/messages-outbound.md` §3.20 (the two messages).
//!
//! A hotbar well is one of §6.20's drop targets, but the assignment it performs is
//! **not** a `CM_Inventory` message: it is the `CM_Character` pair `0x019C AddShortCut`
//! / `0x019D RemoveShortCut`. (A·R15 settled that it is not `0x01A1` — `0x01A1` is the
//! bulk `PlayerModule` save, and the shortcut rows ride inside it as well.)
//!
//! **The client writes both halves on every change** (§3.20.1): the small message goes
//! out immediately *and* the row is mirrored into the client's own
//! `PlayerModule::ShortCutManager`, so the same change reaches the server twice — once
//! now and once in the eventual bulk save. That is why this type mutates the live
//! `PlayerModule` as well as emitting messages.
//!
//! Three laws out of §6.22 shape everything below, and each is one a plausible
//! implementation gets wrong:
//!
//! - **The client owns the index** (§6.22.2). No inbound message ever carries a
//!   shortcut assignment — the server stores what it is sent and hands it back in the
//!   login `PlayerModule`. Every slot choice here is local.
//! - **There is no move message** (§6.22.3). Moving a shortcut is always a remove
//!   followed by an add, and the client emits both; `CreateShortcutToItem` opens with
//!   `RemoveShortcut(object)`, so re-homing an object that is already in a well costs
//!   a `0x019D` for the old well first.
//! - **A shortcut is removed on PICK-UP, not on release** (§6.22.3's second row).
//!   Drag one out of a well and drop it nowhere and it is simply gone.

use ac_object::module::{PlayerModule, Shortcut};
use ac_proto::outbound::ActionPayload;

/// `ShortCutManager` is a fixed array of **18** slots (§3.20.1: both senders bound the
/// index with `CMP reg, 0x12`).
pub const SLOTS: usize = 18;

/// The number of wells the toolbar draws — **all eighteen** (§6.22.1: two runs of nine
/// in `InitShortcutArray`, `ac_ui::panels::toolbar::SHORTCUT_SLOTS`, all present at
/// once with nothing paging or scrolling). This used to be 9, on the reading that the
/// manager was twice the bar; A·R17 read the eighteen `GetChildRecursive` calls out of
/// both images and it is not.
///
/// The nine-ness that IS real is the badge art: there are only nine digit overlays
/// (`ac_ui::draw::SHORTCUT_SLOTS`), so the second row carries no number.
pub const VISIBLE_WELLS: usize = SLOTS;

/// §6.22.4's **four** refusal sentences, verbatim (A·R81 — they are wide literals in
/// both images, `%s` = the object's `GetObjectNameWide(NAME_APPROPRIATE)`).
///
/// Every one is raised as `SendNotice_DisplayStringInfo(0x1A, …)`
/// ([`ac_social::chat::ERROR_CHAT_TYPE`]) and every one is suppressed by
/// `CreateShortcutToItem`'s `quiet` argument. `ALREADY_SHORTCUT` used to read
/// *"That is already on your shortcut bar."* — the client's own wording, invented
/// when the spec quoted only the no-free-slot line.
pub const ALREADY_SHORTCUT: &str = "There is already a shortcut to the %s";
/// `IsShortcutEligible` refused it.
pub const CANNOT_SHORTCUT: &str = "You cannot make a shortcut to the %s";
/// Not owned by the player, with `allow_pickup` clear.
pub const NOT_CARRYING: &str = "You are not carrying the %s";

/// `gmToolbarUI::IsShortcutEligible` @0xBD1D0 (§6.22.4): a `BF_STUCK` non-player
/// object, a `TYPE_CREATURE` non-player object, and anything contained by the open
/// vendor are all ineligible.
///
/// All three tests now run: `BF_STUCK`'s value (`0x4`) is `world/inventory.md`
/// §3.14.10's, which A·R18 read out of the 11.4186 PDB's own `BitfieldIndex` enum.
/// Note what is **not** here — nothing excludes a container, and nothing excludes the
/// player's own object. `DROPITEM_IS_CONTAINER` is not one of §6.20.1's alias bits, so
/// a pack is an ordinary real-object drag; and the toolbar's pack cell IS the player,
/// which is how retail puts the Main Pack in a well (A1 board defect 16(b)).
pub fn is_shortcut_eligible(
    object: u32,
    player: u32,
    item_type: u32,
    bitfield: u32,
    container: u32,
    open_vendor: Option<u32>,
) -> bool {
    if object == 0 {
        return false;
    }
    if object != player && ac_inventory::place::Flags::stuck(bitfield) == Some(true) {
        return false;
    }
    if object != player && item_type & ac_inventory::place::TYPE_CREATURE != 0 {
        return false;
    }
    if open_vendor == Some(container) && container != 0 {
        return false;
    }
    true
}

/// One step of a shortcut gesture: the wire message, and the mirror it performs on the
/// client's own `PlayerModule`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Change {
    /// `gmToolbarUI::AddShortcut` @0xBD9A0 — `0x019C` + the local row.
    Add { index: i32, object: u32, spell: u32 },
    /// `gmToolbarUI::RemoveShortcut` @0xBD450 — `0x019D` + the local removal.
    Remove { index: i32 },
}

impl Change {
    /// The GameAction this change sends (§3.20).
    pub fn payload(self) -> ActionPayload {
        match self {
            Change::Add {
                index,
                object,
                spell,
            } => ActionPayload::AddShortCut {
                index,
                object,
                spell,
            },
            Change::Remove { index } => ActionPayload::RemoveShortCut { index },
        }
    }

    /// The local half — `PlayerModule::ShortCutManager`, kept in step so the digit
    /// badge (`widgets.md` §4.2's `m_elem_Icon_ShortcutNum`) follows immediately rather
    /// than waiting for a login.
    pub fn mirror(self, module: &mut PlayerModule) {
        match self {
            Change::Add {
                index,
                object,
                spell,
            } => {
                module.shortcuts.retain(|s| s.index != index);
                module.shortcuts.push(Shortcut {
                    index,
                    object,
                    spell,
                });
                module.shortcuts.sort_by_key(|s| s.index);
            }
            Change::Remove { index } => module.shortcuts.retain(|s| s.index != index),
        }
    }
}

/// The manager's read side over a live `PlayerModule`.
pub fn object_in(module: &PlayerModule, index: i32) -> Option<u32> {
    module
        .shortcuts
        .iter()
        .find(|s| s.index == index && s.object != 0)
        .map(|s| s.object)
}

/// The well an object currently occupies, if any — what the digit badge is drawn from.
pub fn well_of(module: &PlayerModule, object: u32) -> Option<i32> {
    module
        .shortcuts
        .iter()
        .find(|s| s.object == object)
        .map(|s| s.index)
}

/// `gmToolbarUI::GetFirstEmptyShortcutToTheRightOf(n)` (§6.20.5) — where a displaced
/// shortcut is re-homed. Scans the manager's whole 18-slot bound.
pub fn first_empty_to_the_right_of(module: &PlayerModule, n: i32) -> Option<i32> {
    (n + 1..SLOTS as i32).find(|&i| object_in(module, i).is_none())
}

/// The first free well anywhere — `CreateShortcutToItem`'s `slot == -1` scan.
pub fn first_empty(module: &PlayerModule) -> Option<i32> {
    (0..SLOTS as i32).find(|&i| object_in(module, i).is_none())
}

/// §6.22.3's first gesture — **drop an item on well *n***. Two functions in the
/// binary, one list of messages here, in the order the spec's own message column gives:
///
/// ```text
/// 0x019D(n)                    RemoveShortcutInSlotNum(n, true)  — clear the target
/// 0x019D(old well of object)   CreateShortcutToItem's opening RemoveShortcut(object)
/// 0x019C{n, object, 0}         AddShortcut(object, n, true)
/// 0x019C{free, displaced, 0}   AddShortcut(displaced, first empty right of n)
/// ```
///
/// `slot` is `CreateShortcutToItem`'s explicit slot; `None` is its `slot == -1`, which
/// scans for a free well — and, per §6.22.4, **refuses outright if the object is
/// already in one**. The pick-up-first branch is the caller's, because it is an
/// `ac_inventory::place` gesture that only completes on the server's answer.
pub fn create_shortcut_to_item(
    module: &PlayerModule,
    object: u32,
    slot: Option<i32>,
) -> Result<Vec<Change>, &'static str> {
    let held = well_of(module, object);
    let index = match slot {
        Some(i) => i,
        None => {
            // §6.22.4's `slot == -1` scan, in its stated order: already in a well is a
            // refusal, and only then "no free well".
            if held.is_some() {
                return Err(ALREADY_SHORTCUT);
            }
            first_empty(module).ok_or(ac_inventory::place::refusal::NO_FREE_SHORTCUT)?
        }
    };
    if !(0..SLOTS as i32).contains(&index) {
        return Err(ac_inventory::place::refusal::NO_FREE_SHORTCUT);
    }
    let mut out = Vec::new();
    let displaced = object_in(module, index).filter(|&d| d != object);
    // `RemoveShortcutInSlotNum(n)` — clear the target well.
    if object_in(module, index).is_some() {
        out.push(Change::Remove { index });
    }
    // …then `CreateShortcutToItem`'s own opening `RemoveShortcut(object, true)`: the
    // object leaves whatever OTHER well it was in. Without this a re-home leaves the
    // same object claiming two wells, which is the only way this model can hold a
    // duplicate (§6.22.3: "there is no move message").
    if let Some(old) = held.filter(|&o| o != index) {
        out.push(Change::Remove { index: old });
    }
    out.push(Change::Add {
        index,
        object,
        spell: 0,
    });
    // "if a different shortcut was displaced it is re-homed into
    // `GetFirstEmptyShortcutToTheRightOf(n)`" — and vanishes if there is no room.
    if let Some(d) = displaced {
        let mut after = module.clone();
        for c in &out {
            c.mirror(&mut after);
        }
        if let Some(home) = first_empty_to_the_right_of(&after, index) {
            out.push(Change::Add {
                index: home,
                object: d,
                spell: 0,
            });
        }
    }
    Ok(out)
}

/// §6.22.3's second gesture — **dragging a shortcut OUT of well *n***.
/// `gmToolbarUI::RecvNotice_ItemListBeginDrag` @0xBD930 removes it **on pick-up**, not
/// on release, and records *n* in `m_lastShortcutNumDragged`. That is what makes the
/// third and fourth rows of §6.22.3's table work at all: by the time the release is
/// resolved the source well is already empty and already announced.
///
/// The consequence is worth stating because it looks like a bug the first time it
/// happens: **drop the shortcut nowhere and it is gone.** Nothing else runs, and the
/// `0x019D(n)` has already gone out.
pub fn begin_shortcut_drag(module: &PlayerModule, from: i32) -> Vec<Change> {
    match object_in(module, from) {
        Some(_) => vec![Change::Remove { index: from }],
        None => Vec::new(),
    }
}

/// §6.22.3's third gesture — a `DROPITEM_IS_SHORTCUT` drag released on well *m*.
///
/// `module` is the manager **after** [`begin_shortcut_drag`] has already vacated
/// `from`, which is the state the retail handler runs in. The sequence is the spec's:
///
/// ```text
/// 0x019D(m)                RemoveShortcutInSlotNum(m, true)
/// 0x019C{m, object, 0}     AddShortcut(object, m, true) — no eligibility check and
///                          no pick-up: it is already a shortcut
/// 0x019C{n, displaced, 0}  only if `displaced` differs and well n is available
/// ```
///
/// That last conditional is what makes the gesture read as a *swap* rather than an
/// overwrite, and it is why `from` is passed in rather than inferred.
pub fn drop_shortcut_on_well(
    module: &PlayerModule,
    object: u32,
    from: i32,
    to: i32,
) -> Vec<Change> {
    let mut out = Vec::new();
    let displaced = object_in(module, to).filter(|&d| d != object);
    if object_in(module, to).is_some() {
        out.push(Change::Remove { index: to });
    }
    out.push(Change::Add {
        index: to,
        object,
        spell: 0,
    });
    // `IsShortcutSlotAvailable(m_lastShortcutNumDragged)` — the well the drag started
    // from, which the pick-up emptied, unless the release landed back on it.
    if let Some(d) = displaced {
        let mut after = module.clone();
        for c in &out {
            c.mirror(&mut after);
        }
        if from != to && (0..SLOTS as i32).contains(&from) && object_in(&after, from).is_none() {
            out.push(Change::Add {
                index: from,
                object: d,
                spell: 0,
            });
        }
    }
    out
}

/// **§6.22.8 — the item leaves the player, and it is NOT a sweep.**
/// `gmToolbarUI::RecvNotice_ServerSaysMoveItem` @0xBF2B0 walks the wells, but only to
/// find **the one cell whose object id equals the id the notice named**. Only that well
/// is then tested, and only it can be cleared — one `RemoveShortcutInSlotNum(well,
/// true)` per notice, maximum. An item moving somewhere cannot disturb a shortcut to a
/// different item.
///
/// This function is that search, and nothing more: it answers *which well, if any, this
/// notice is about*. The test itself — `GetWeenieObject(id)` is null **or** the object
/// is no longer owned by the player — needs an inventory this module does not have, so
/// the caller makes it (`acre::App::sweep_lost_shortcuts`).
///
/// The wide reading this replaces ("clear every well whose object is not the player's
/// right now") is not what retail does, and it costs real data: a bar restored at login
/// legitimately names objects that have not arrived yet — which is what
/// `SetDelayedShortcutNum` exists for — so the wide reading empties real rows the first
/// time anything moves. The first live run of it cleared three wells on the retail
/// reference character. A·R20's own wire census is the discriminator: of the 10,460
/// wells filed at login across the captures that then carried 188,071 move answers,
/// only 233 (2.23 %) were ever emptied.
///
/// There is no "clean up stale wells" pass anywhere in retail, and this module must not
/// grow one.
pub fn well_named_by(module: &PlayerModule, object: u32) -> Option<i32> {
    if object == 0 {
        return None;
    }
    (0..SLOTS as i32).find(|&i| object_in(module, i) == Some(object))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn module(rows: &[(i32, u32)]) -> PlayerModule {
        PlayerModule {
            shortcuts: rows
                .iter()
                .map(|&(index, object)| Shortcut {
                    index,
                    object,
                    spell: 0,
                })
                .collect(),
            ..PlayerModule::default()
        }
    }

    #[test]
    fn an_add_into_an_empty_well_is_one_message() {
        let m = module(&[]);
        let cs = create_shortcut_to_item(&m, 0x5001, Some(2)).unwrap();
        assert_eq!(
            cs,
            vec![Change::Add {
                index: 2,
                object: 0x5001,
                spell: 0
            }]
        );
        // §3.20's "both halves": the local mirror follows, so the digit badge moves now.
        let mut m2 = m.clone();
        for c in &cs {
            c.mirror(&mut m2);
        }
        assert_eq!(well_of(&m2, 0x5001), Some(2));
    }

    #[test]
    fn an_occupied_well_removes_first_and_re_homes_the_displaced_one_to_the_right() {
        let m = module(&[(2, 0x5001), (3, 0x5002)]);
        let cs = create_shortcut_to_item(&m, 0x5009, Some(2)).unwrap();
        assert_eq!(
            cs,
            vec![
                Change::Remove { index: 2 },
                Change::Add {
                    index: 2,
                    object: 0x5009,
                    spell: 0
                },
                // 3 is taken, so the displaced 0x5001 lands on 4.
                Change::Add {
                    index: 4,
                    object: 0x5001,
                    spell: 0
                },
            ]
        );
    }

    #[test]
    fn with_no_explicit_well_it_takes_the_first_free_one_and_refuses_when_full() {
        let m = module(&[(0, 0x5001), (1, 0x5002)]);
        let cs = create_shortcut_to_item(&m, 0x5009, None).unwrap();
        assert_eq!(
            cs[0],
            Change::Add {
                index: 2,
                object: 0x5009,
                spell: 0
            }
        );
        let full = module(
            &(0..SLOTS as i32)
                .map(|i| (i, 0x6000 + i as u32))
                .collect::<Vec<_>>(),
        );
        assert_eq!(
            create_shortcut_to_item(&full, 0x5009, None),
            Err(ac_inventory::place::refusal::NO_FREE_SHORTCUT)
        );
    }

    /// Run a change list against a module and hand back the result.
    fn applied(m: &PlayerModule, cs: &[Change]) -> PlayerModule {
        let mut after = m.clone();
        for c in cs {
            c.mirror(&mut after);
        }
        after
    }

    #[test]
    fn a_shortcut_dragged_between_wells_swaps_them_in_the_stated_order() {
        // §6.22.3, three rows of it. The pick-up is its own step and its own message:
        // well 1 is vacated and `0x019D(1)` goes out the moment the drag arms.
        let m = module(&[(1, 0x5001), (5, 0x5002)]);
        let pick = begin_shortcut_drag(&m, 1);
        assert_eq!(pick, vec![Change::Remove { index: 1 }]);
        let dragging = applied(&m, &pick);
        assert_eq!(object_in(&dragging, 1), None);

        // …then the release on well 5: clear it, fill it, re-home the displaced one
        // into `m_lastShortcutNumDragged`.
        let cs = drop_shortcut_on_well(&dragging, 0x5001, 1, 5);
        assert_eq!(
            cs,
            vec![
                Change::Remove { index: 5 },
                Change::Add {
                    index: 5,
                    object: 0x5001,
                    spell: 0
                },
                Change::Add {
                    index: 1,
                    object: 0x5002,
                    spell: 0
                },
            ]
        );
        let after = applied(&dragging, &cs);
        assert_eq!(object_in(&after, 5), Some(0x5001));
        assert_eq!(object_in(&after, 1), Some(0x5002));

        // Onto an EMPTY well there is nothing to displace and nothing to re-home: the
        // source stays vacated by the pick-up.
        let dragging = applied(&m, &begin_shortcut_drag(&m, 1));
        let after = applied(&dragging, &drop_shortcut_on_well(&dragging, 0x5001, 1, 7));
        assert_eq!(object_in(&after, 7), Some(0x5001));
        assert_eq!(object_in(&after, 1), None);
    }

    #[test]
    fn dropping_a_dragged_shortcut_nowhere_loses_it() {
        // §6.22.3's fourth row, and the one that looks like a bug: the removal already
        // happened on pick-up, so a release over nothing runs nothing at all.
        let m = module(&[(3, 0x5001)]);
        let after = applied(&m, &begin_shortcut_drag(&m, 3));
        assert_eq!(object_in(&after, 3), None);
        assert_eq!(well_of(&after, 0x5001), None);
        // An empty well announces nothing when the drag starts on it.
        assert!(begin_shortcut_drag(&m, 4).is_empty());
    }

    #[test]
    fn re_shortcutting_an_object_frees_the_well_it_was_in() {
        // `CreateShortcutToItem` opens with `RemoveShortcut(object, true)` (§6.22.3),
        // so the object's OLD well is announced-empty before the new one is filled —
        // and the model can never hold the same object twice.
        let m = module(&[(0, 0x5001), (4, 0x5002)]);
        let cs = create_shortcut_to_item(&m, 0x5001, Some(4)).unwrap();
        assert_eq!(
            cs,
            vec![
                Change::Remove { index: 4 },
                Change::Remove { index: 0 },
                Change::Add {
                    index: 4,
                    object: 0x5001,
                    spell: 0
                },
                Change::Add {
                    index: 5,
                    object: 0x5002,
                    spell: 0
                },
            ]
        );
        let after = applied(&m, &cs);
        assert_eq!(object_in(&after, 0), None);
        assert_eq!(object_in(&after, 4), Some(0x5001));
        assert_eq!(object_in(&after, 5), Some(0x5002));
        // §6.22.4: with no explicit slot, an object already in a well is refused.
        assert_eq!(
            create_shortcut_to_item(&m, 0x5001, None),
            Err(ALREADY_SHORTCUT)
        );
    }

    #[test]
    fn the_bar_is_eighteen_wells_and_a_lost_item_clears_its_own() {
        // §6.22.1: eighteen, all present at once — the second row is not a spillover
        // area, it is half the bar.
        assert_eq!(SLOTS, 18);
        assert_eq!(VISIBLE_WELLS, 18);
        assert_eq!(ac_ui::panels::toolbar::SHORTCUT_SLOTS.len(), SLOTS);
        assert_eq!(ac_ui::panels::toolbar::SHORTCUT_SLOTS[0], 0x1000_01A7);
        assert_eq!(ac_ui::panels::toolbar::SHORTCUT_SLOTS[8], 0x1000_01AF);
        assert_eq!(ac_ui::panels::toolbar::SHORTCUT_SLOTS[9], 0x1000_06B7);
        assert_eq!(ac_ui::panels::toolbar::SHORTCUT_SLOTS[17], 0x1000_06BF);
        // §6.22.8: the notice names ONE object, and the search answers with the one
        // well that carries it — or with nothing at all.
        let m = module(&[(0, 0x5001), (13, 0x5002), (17, 0x5003)]);
        assert_eq!(well_named_by(&m, 0x5002), Some(13));
        assert_eq!(well_named_by(&m, 0x5001), Some(0));
        // An object that is not on the bar disturbs no well, whoever owns it now.
        assert_eq!(well_named_by(&m, 0x5009), None);
        // …and neither does the zero the four unknown-object answers carry.
        assert_eq!(well_named_by(&m, 0), None);
        let cs = [Change::Remove { index: 13 }];
        let after = applied(&m, &cs);
        assert_eq!(object_in(&after, 0), Some(0x5001));
        assert_eq!(object_in(&after, 13), None);
        assert_eq!(object_in(&after, 17), Some(0x5003));
    }

    #[test]
    fn a_creature_that_is_not_the_player_is_not_shortcut_eligible() {
        assert!(!is_shortcut_eligible(
            0x5001,
            0x4000,
            ac_inventory::place::TYPE_CREATURE,
            0,
            0,
            None
        ));
        // The player's own object IS (the toolbar's pack cell is the player) — and it
        // stays eligible whatever bits its own descriptor carries.
        assert!(is_shortcut_eligible(
            0x4000,
            0x4000,
            ac_inventory::place::TYPE_CREATURE,
            ac_inventory::place::bf::STUCK,
            0,
            None
        ));
        // §3.14.10's `BF_STUCK` now runs: a stuck non-player object is refused.
        assert!(!is_shortcut_eligible(
            0x5001,
            0x4000,
            0x100,
            ac_inventory::place::bf::STUCK,
            0,
            None
        ));
        // A container is NOT excluded — `DROPITEM_IS_CONTAINER` is not an alias bit,
        // so a pack is shortcut-eligible like any other real object.
        assert!(is_shortcut_eligible(
            0x5001,
            0x4000,
            0x200,
            ac_inventory::place::bf::REQUIRES_PACKSLOT,
            0,
            None
        ));
        // Anything in the open vendor's stock is not.
        assert!(!is_shortcut_eligible(
            0x5001,
            0x4000,
            0x100,
            0,
            0x7777,
            Some(0x7777)
        ));
        assert!(is_shortcut_eligible(
            0x5001,
            0x4000,
            0x100,
            0,
            0x8888,
            Some(0x7777)
        ));
    }
}

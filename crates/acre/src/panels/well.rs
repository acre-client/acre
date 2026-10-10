//! `ui/panels.md` §6.1.2 (A·R221) — **the selected-object well**: the two engine
//! Meters inside the toolbar's selected-object Field `0x1000019E`, what asks for
//! them, and what shows and fills them.
//!
//! Both meters are authored HIDDEN and are shown only by a **server answer** —
//! never by the selection itself:
//!
//! * the health meter `0x100001A1` (track `0x0600193E`, the grey heart and an empty
//!   vial; fill child id 2 `0x0600193F`, red) answers `0x01BF QueryHealth` with
//!   `0x01C0 UpdateHealth` (`messages-outbound.md` §3.9.6, `messages-inbound.md` §3.9);
//! * the mana meter `0x100001A2` (track `0x060022D5`, the grey SNAKE; fill child id 2
//!   `0x060022D6`, the blue snake and vial) answers `0x0263 QueryItemMana` with
//!   `0x0264 QueryItemManaResponse`.
//!
//! The colour is the art: no tint, no colour constant. The fill is `widgets.md`
//! §4.1's clip law, direction 1, with `position` (0x69) written DIRECTLY by the
//! answer, so the authored `smooth_movement` never engages.
//!
//! This module is the whole decision — pure, so the App and `cargo xtask parity
//! selection-well` run one body. The App turns [`WellQuery`]s into wire sends and
//! [`Well`]'s two [`MeterState`]s into `set_visible` + `set_meter_position` on the
//! hosted tree ([`crate::play::App::apply_well`]).

use ac_inventory::place::{bf, TYPE_CREATURE};

/// The health meter, `m_pSelObjectHealthMeter`.
pub const HEALTH_METER: u32 = 0x1000_01A1;
/// The mana meter, `m_pSelObjectManaMeter`.
pub const MANA_METER: u32 = 0x1000_01A2;
/// The four surfaces §6.1.2's element table names — (meter, its own track
/// image, its fill child id 2's image).
pub const ART: [(u32, u32, u32); 2] = [
    (HEALTH_METER, 0x0600_193E, 0x0600_193F),
    (MANA_METER, 0x0600_22D5, 0x0600_22D6),
];

/// One subscription the well sends. `0` is the unsubscribe for both.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WellQuery {
    /// `0x01BF QueryHealth {u32 object}` (§3.9.6).
    Health(u32),
    /// `0x0263 QueryItemMana {u32 object}` (§3.9.6's twin).
    ItemMana(u32),
}

/// One meter as the toolbar holds it: shown or not, and the last `position`
/// an answer wrote.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct MeterState {
    pub visible: bool,
    pub position: f32,
}

/// What `HandleSelectionChanged` reads of the new selection (§6.1.2). `None`
/// for an object the client does not resolve.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Selected {
    /// `_stackSize` — 0 or 1 asks; ≥ 2 takes the split-strip arm and asks nothing.
    pub stack_size: u32,
    /// The public weenie bitfield (`BF_PLAYER` is `IsPlayer`).
    pub bitfield: u32,
    /// `_pet_owner`.
    pub pet_owner: u32,
    /// `ClientCombatSystem::ObjectIsAttackable(id)` — [`object_is_attackable`].
    pub attackable: bool,
    /// `IsOwnedByPlayer()` — the container/wielder chain (§6.22.8).
    pub owned: bool,
}

/// What `ObjectIsAttackable` reads of one object (§6.1.2 `[A5]`).
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct AttackFacts {
    /// `InqType()`.
    pub object_type: u32,
    pub bitfield: u32,
    pub pet_owner: u32,
}

/// `ClientCombatSystem::ObjectIsAttackable` (§6.1.2 `[A5]`), whole: `id == 0` →
/// true; `id == the player` → **true** (so selecting yourself asks for a health
/// bar); otherwise the object must resolve and be `TYPE_CREATURE`;
/// `BF_FREE_PKSTATUS` on it or on the player → true; a non-player creature is
/// attackable iff it has no pet owner and carries `BF_ATTACKABLE`; a player iff
/// both are PK or both are PK-lite.
pub fn object_is_attackable(
    id: u32,
    player: u32,
    object: Option<AttackFacts>,
    player_bitfield: u32,
) -> bool {
    if id == 0 || id == player {
        return true;
    }
    let Some(o) = object else {
        return false;
    };
    if o.object_type & TYPE_CREATURE == 0 {
        return false;
    }
    if (o.bitfield | player_bitfield) & bf::FREE_PKSTATUS != 0 {
        return true;
    }
    if o.bitfield & bf::PLAYER == 0 {
        return o.pet_owner == 0 && o.bitfield & bf::ATTACKABLE != 0;
    }
    let pk = |b: u32| b & bf::PLAYER_KILLER != 0;
    let pkl = |b: u32| b & bf::PKLITE_PKSTATUS != 0;
    (pk(o.bitfield) && pk(player_bitfield)) || (pkl(o.bitfield) && pkl(player_bitfield))
}

/// The two meters and the id they answer for (`m_iidSelectedObject`).
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Well {
    pub selected: u32,
    pub health: MeterState,
    pub mana: MeterState,
}

impl Well {
    /// `gmToolbarUI::HandleSelectionChanged`'s well half (§6.1.2 "Who asks"),
    /// on a real change of the selection to `new` (0 = none): each VISIBLE meter
    /// is hidden and its subscription cancelled (`QueryHealth(0)` /
    /// `QueryItemMana(0)` — only for the one that was showing); then, for a
    /// non-empty selection whose stack is 0 or 1, the first arm that holds:
    /// (1) `IsPlayer` or a pet → `QueryHealth`; (2) `ObjectIsAttackable` →
    /// `QueryHealth`; (3) `IsOwnedByPlayer` → `QueryItemMana`; (4) nothing.
    /// Returns the sends in order.
    pub fn selection_changed(&mut self, new: u32, sel: Option<Selected>) -> Vec<WellQuery> {
        let mut out = Vec::new();
        if self.health.visible {
            self.health.visible = false;
            out.push(WellQuery::Health(0));
        }
        if self.mana.visible {
            self.mana.visible = false;
            out.push(WellQuery::ItemMana(0));
        }
        self.selected = new;
        if new == 0 {
            return out;
        }
        let Some(s) = sel else {
            return out;
        };
        if s.stack_size >= 2 {
            return out;
        }
        if s.bitfield & bf::PLAYER != 0 || s.pet_owner != 0 || s.attackable {
            out.push(WellQuery::Health(new));
        } else if s.owned {
            out.push(WellQuery::ItemMana(new));
        }
        out
    }

    /// `gmToolbarUI::RecvNotice_UpdateObjectHealth` (§6.1.2 `[A6]`): ignored
    /// unless `object` is the selection; shown if hidden; `position` = the
    /// fraction, directly. Returns whether anything changed.
    pub fn update_health(&mut self, object: u32, fraction: f32) -> bool {
        if object != self.selected || self.selected == 0 {
            return false;
        }
        let before = self.health;
        self.health = MeterState {
            visible: true,
            position: fraction,
        };
        self.health != before
    }

    /// `gmToolbarUI::RecvNotice_UpdateItemMana` (§6.1.2 `[A6]`): the same id
    /// test; `success` false → `QueryItemMana(0)` and return, the meter stays
    /// hidden (an item without mana never shows the snake); else shown if
    /// hidden, `position` = the fraction. Returns the unsubscribe to send, if any.
    pub fn update_mana(&mut self, object: u32, fraction: f32, success: bool) -> Option<WellQuery> {
        if object != self.selected || self.selected == 0 {
            return None;
        }
        if !success {
            return Some(WellQuery::ItemMana(0));
        }
        self.mana = MeterState {
            visible: true,
            position: fraction,
        };
        None
    }
}

/// The well onto a hosted tree — the ONE writer (`App::apply_well` and `cargo xtask
/// parity selection-well` both call it): each meter `SetVisible` as the well holds
/// it, and `UICore_Meter_position` (0x69) written directly through
/// `UiManager::set_meter_position` (the immediate level, no `goal_position`, so
/// no smoothing). The fill is the draw's §4.1 clip law over the DAT art.
pub fn apply(mgr: &mut ac_ui::tree::UiManager, well: &Well) {
    for (element, m) in [(HEALTH_METER, well.health), (MANA_METER, well.mana)] {
        if let Some(i) = mgr.get_element(element) {
            if mgr.elements[i].visible != m.visible {
                mgr.set_visible(i, m.visible);
            }
            mgr.set_meter_position(i, m.position);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ME: u32 = 0x5000_0001;
    const MOB: u32 = 0x8000_0010;
    const SWORD: u32 = 0x8000_0020;

    #[test]
    fn attackable_follows_the_five_tests() {
        let creature = |bitfield, pet_owner| {
            Some(AttackFacts {
                object_type: TYPE_CREATURE,
                bitfield,
                pet_owner,
            })
        };
        assert!(object_is_attackable(0, ME, None, 0), "id 0");
        assert!(object_is_attackable(ME, ME, None, 0), "yourself");
        assert!(!object_is_attackable(MOB, ME, None, 0), "unresolved");
        assert!(!object_is_attackable(
            SWORD,
            ME,
            Some(AttackFacts {
                object_type: 0x1,
                bitfield: bf::ATTACKABLE,
                pet_owner: 0
            }),
            0
        ));
        assert!(object_is_attackable(
            MOB,
            ME,
            creature(bf::ATTACKABLE, 0),
            0
        ));
        assert!(
            !object_is_attackable(MOB, ME, creature(0, 0), 0),
            "a vendor NPC"
        );
        assert!(
            !object_is_attackable(MOB, ME, creature(bf::ATTACKABLE, 7), 0),
            "a pet"
        );
        assert!(object_is_attackable(
            MOB,
            ME,
            creature(bf::FREE_PKSTATUS, 7),
            0
        ));
        assert!(object_is_attackable(
            MOB,
            ME,
            creature(0, 0),
            bf::FREE_PKSTATUS
        ));
        let player = bf::PLAYER;
        assert!(
            !object_is_attackable(MOB, ME, creature(player, 0), 0),
            "NPK pair"
        );
        let pk = player | bf::PLAYER_KILLER;
        assert!(object_is_attackable(
            MOB,
            ME,
            creature(pk, 0),
            bf::PLAYER_KILLER
        ));
        assert!(
            !object_is_attackable(MOB, ME, creature(pk, 0), 0),
            "PK vs NPK"
        );
        let pkl = player | bf::PKLITE_PKSTATUS;
        assert!(object_is_attackable(
            MOB,
            ME,
            creature(pkl, 0),
            bf::PKLITE_PKSTATUS
        ));
    }

    #[test]
    fn a_change_hides_the_visible_one_and_asks_by_arm() {
        let mut w = Well::default();
        let mob = Selected {
            stack_size: 1,
            attackable: true,
            ..Default::default()
        };
        assert_eq!(
            w.selection_changed(MOB, Some(mob)),
            vec![WellQuery::Health(MOB)]
        );
        assert!(
            !w.health.visible,
            "shown by the ANSWER, never the selection"
        );
        assert!(w.update_health(MOB, 0.25));
        assert_eq!(
            w.health,
            MeterState {
                visible: true,
                position: 0.25
            }
        );
        assert!(!w.update_health(SWORD, 0.5), "another id changes nothing");
        let sword = Selected {
            stack_size: 1,
            owned: true,
            ..Default::default()
        };
        assert_eq!(
            w.selection_changed(SWORD, Some(sword)),
            vec![WellQuery::Health(0), WellQuery::ItemMana(SWORD)]
        );
        assert!(!w.health.visible);
        assert_eq!(
            w.update_mana(SWORD, 0.0, false),
            Some(WellQuery::ItemMana(0))
        );
        assert!(!w.mana.visible, "success 0 stays hidden");
        assert_eq!(w.update_mana(SWORD, 0.5, true), None);
        assert!(w.mana.visible);
        // A stack asks for nothing; a plain item asks for nothing.
        let stack = Selected {
            stack_size: 5,
            owned: true,
            ..Default::default()
        };
        assert_eq!(
            w.selection_changed(SWORD, Some(stack)),
            vec![WellQuery::ItemMana(0)]
        );
        assert_eq!(w.selection_changed(MOB, Some(Selected::default())), vec![]);
    }
}

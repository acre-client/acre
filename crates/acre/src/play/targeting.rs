//! Combat targeting — `ui/panels.md` §6.11.6 (A·R272, item CB4): the select keys,
//! `CPlayerSystem::SelectNext`, `ClientCombatSystem::AutoTarget`, the last-attacker key,
//! the corpse keys, and the App half of the auto-repeat loop (§6.11.6.7).
//!
//! ONE engine: every "closest / next / previous" key and `AutoTarget` call
//! [`App::select_next`] with different arguments, and it writes the selection at most
//! once, through [`App::set_selected`]. Nothing here sends a message but the corpse
//! keys' ordinary Use and the loop's `0x01B7` / `0x0008`.

use ac_combat::CombatMode;
use ac_inventory::place::bf;
use glam::Vec3;

use super::app::App;

/// `UI_SELECTION_TYPE` (`types/enums.md`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SelectionType {
    Item = 1,
    CompassItem = 2,
    Monster = 3,
    Player = 4,
    UnopenedCorpse = 5,
}

/// The sentinel an inverted reset measures inward from (§6.11.6.2 item 1).
pub const FAR_SENTINEL: f32 = 73728.0;
/// `AUTO_TARGET_LAST_ATTACKER_MAX_INTERVAL` (§6.11.6.4 item 2).
pub const LAST_ATTACKER_WINDOW: f64 = 15.0;
/// `TIME_BETWEEN_RADAR_UPDATES` — `CObjectMaint::visible_object_table`'s rebuild period
/// (`world/objects.md` §3.8.1; `ui/panels.md` §6.9.9's table). Despite the name the radar
/// never reads that set (A·R387).
pub const RADAR_UPDATE_PERIOD: f64 = 1.0;
/// PlayerDesc InstanceID 11 `CurrentAttacker` (§6.11.6.4 item 1).
pub const INSTANCE_CURRENT_ATTACKER: u32 = 11;
/// PlayerOption `AutoTarget` (`options_` bit 13) and `AutoRepeatAttack` (bit 1) — ordinals.
pub const OPTION_AUTO_TARGET: u32 = 0x0D;
pub const OPTION_AUTO_REPEAT: u32 = 0x00;
/// `BF_LIFESTONE | BF_PORTAL | BF_BINDSTONE` — "L/P/B" (§6.11.6.3).
pub const LPB: u32 = 0x0804_4000;
/// Physics state `CLOAKED` and `REPORT_COLLISIONS_AS_ENVIRONMENT` (§6.11.6.2 / .3).
pub const CLOAKED_PS: u32 = 0x0010_0000;
pub const REPORT_COLLISIONS_AS_ENVIRONMENT_PS: u32 = 0x0020_0000;
/// The `WeenieError` codes whose `HandleFailureEvent` aborts a repeat (§6.11.6.7 item 6):
/// MotionFailure, ActionCancelled, YouAreTooTiredToDoThat, NoMtableData,
/// YouAreTooFatiguedToAttack.
pub const REPEAT_ABORT_ERRORS: [u32; 5] = [0x23, 0x36, 0x3E, 0x43, 0x3F7];

/// `Farther(d₁, id₁, d₂, id₂)` (§6.11.6.2 item 5): strict lexicographic on (distance, id).
pub fn farther(d1: f32, id1: u32, d2: f32, id2: u32) -> bool {
    d1 > d2 || (d1 == d2 && id1 > id2)
}

/// `CObjectMaint::visible_object_table` (`ui/panels.md` §6.9.9's "Two sets, two clocks",
/// §6.11.6.2 item 3; A·R387): a snapshot of IDS — every object with a cell and physics
/// state `STATIC_PS` clear — rebuilt on the client tick when more than 1.0 s has passed.
/// Its readers are `SelectNext` and the Home arm's `contains`; the radar paints its own
/// event-kept list and never reads this one.
#[derive(Debug, Default)]
pub struct RadarSet {
    pub ids: Vec<u32>,
    pub rebuilt_at: Option<f64>,
}

impl App {
    /// `CObjectMaint::UseTime`'s first arm (§6.9.9's table, `world/objects.md` §3.8.1),
    /// once a client tick: when `cur_time − last > TIME_BETWEEN_RADAR_UPDATES` (strictly
    /// greater), `UpdateVisibleObjectList` — `delete_contents`, then every object-table
    /// entry with a cell and `STATIC_PS` clear, by id — and `last := cur_time` (the excess
    /// is dropped). Positions and §6.11.6.3's filters are NOT taken here: the scan reads
    /// them live. [DERIVED — `UseTime` runs the rebuild only while `is_active` (`+0x10`),
    /// whose writer §6.9.9 does not state; ours rebuilds on every in-world tick]
    pub fn radar_set_use_time(&mut self) {
        let now = self.now();
        if self
            .radar_set
            .rebuilt_at
            .is_some_and(|t| now - t <= RADAR_UPDATE_PERIOD)
        {
            return;
        }
        let ids: Vec<u32> = self.session.objects().map(|o| o.gid.0).collect();
        self.radar_set.ids = ids
            .into_iter()
            .filter(|&id| {
                let state = self.session.inventory().get(id).map_or(0, |n| n.state);
                self.object_live_origin(id).is_some() && state & ac_inventory::enums::STATIC_PS == 0
            })
            .collect();
        self.radar_set.rebuilt_at = Some(now);
    }

    /// An object's live `m_position` (`ui/panels.md` §6.9.9, A·R372: the radar's and the
    /// target cycle's sets both read *"the object's live simulated body — `m_position`"*, no
    /// wire-position read): `(objcell, block-local origin)`. **Item CV1** — the ONE reader,
    /// [`App::object_m_position`] (it was the wire's for an untracked object here). `None` =
    /// no body, or no cell.
    pub fn object_live_origin(&self, id: u32) -> Option<(u32, Vec3)> {
        let p = self.object_m_position(id)?;
        (p.objcell.raw() != 0).then(|| (p.objcell.raw(), p.frame.origin))
    }

    /// `SmartBox::convert_to_player_space` reduced to what `SelectNext` reads: the object's
    /// offset from the player, `(2-D distance, |z|)`. The player's frame turns about z
    /// only, so the 2-D length and `|z|` are the world offset's.
    fn player_space(&self, id: u32) -> Option<(f32, f32)> {
        let (cell, origin) = self.object_live_origin(id)?;
        let me = self.body_position()?;
        let off =
            ac_types::position::get_block_offset(me.objcell.raw(), cell) + origin - me.frame.origin;
        Some(((off.x * off.x + off.y * off.y).sqrt(), off.z.abs()))
    }

    /// `GetRadarRadius` — 75 m outdoors, 25 m indoors (the player's cell).
    fn radar_radius(&self) -> f32 {
        // Item LF5 — `ui/frontend.md` §3.6.5.3 item 6: before the player's create
        // `is_player_outside` answers 0, so `GetRadarRadius` is the indoor 25.0.
        self.body_position()
            .map_or(crate::panels::blips::RADAR_INDOOR_RADIUS, |p| {
                crate::panels::blips::radar_range(p.objcell.raw())
            })
    }

    fn is_fellow(&self, id: u32) -> bool {
        self.session
            .fellowship()
            .roster()
            .iter()
            .any(|(m, _)| *m == id)
    }

    /// §6.11.6.3's five type tests.
    fn qualifies(&self, id: u32, ty: SelectionType) -> bool {
        let Some(o) = self.session.objects().find(|o| o.gid.0 == id) else {
            return false;
        };
        let node = self.session.inventory().get(id);
        let wielder = node.map_or(0, |n| n.weenie.wielder_id);
        let state = node.map_or(0, |n| n.state);
        let showable = matches!(o.radar_enum, 2..=4);
        let lpb = self.session.object_bitfield(o.gid.0) & LPB != 0;
        let attackable = self.well_facts(id).is_some_and(|f| f.attackable);
        match ty {
            SelectionType::Item => wielder == 0 && (o.radar_enum == 0 || lpb),
            SelectionType::CompassItem => {
                let base = lpb || showable;
                let mode = self.session.combat().combat_mode();
                if !matches!(mode, CombatMode::Melee | CombatMode::Missile) {
                    return base;
                }
                base && attackable
                    && !self.is_fellow(id)
                    && self.session.object_bitfield(o.gid.0) & bf::VENDOR == 0
                    && state & REPORT_COLLISIONS_AS_ENVIRONMENT_PS == 0
            }
            SelectionType::Monster => {
                attackable
                    && self.session.object_bitfield(o.gid.0) & bf::VENDOR == 0
                    && showable
                    && !self.is_fellow(id)
            }
            SelectionType::Player => {
                self.session.object_bitfield(o.gid.0) & bf::PLAYER != 0 && showable
            }
            SelectionType::UnopenedCorpse => {
                self.session.object_bitfield(o.gid.0) & bf::CORPSE != 0
                    && !self.has_corpse_been_opened(id)
            }
        }
    }

    /// `CPlayerSystem::SelectNext(dir, reset, type, not_own)` (§6.11.6.2): one scan of the
    /// 1.0 s set as the last client tick left it ([`RadarSet`]), one pick, at most one
    /// `SetSelectedObject(best, 0)`. Answers whether a best was found.
    pub fn select_next(
        &mut self,
        dir: bool,
        reset: bool,
        ty: SelectionType,
        not_own: bool,
    ) -> bool {
        let me = self.session.player_id().map_or(0, |p| p.0);
        // 1. The reference: the selection, else the one-deep history.
        let ref_id = self
            .selected
            .as_ref()
            .map(|(g, _)| *g)
            .or_else(|| self.prev_selected.as_ref().map(|(g, _)| *g))
            .unwrap_or(0);
        let live = if reset {
            None
        } else {
            self.player_space(ref_id)
        };
        let (dir, ref_d) = match live {
            Some((d2, z)) => (dir, d2 + 1.2 * z),
            // The sentinel, and `dir` inverted.
            None if dir => (false, 0.0),
            None => (true, FAR_SENTINEL),
        };
        // 2. The best-so-far.
        let (mut best_d, mut best_id) = if dir {
            (0.0, 0u32)
        } else {
            (FAR_SENTINEL, 0u32)
        };
        let radius = self.radar_radius();
        // 3. The candidates.
        for &id in &self.radar_set.ids {
            if id == 0 || id == me || (id == ref_id && !reset) {
                continue;
            }
            if self.being_removed == Some(id) {
                continue;
            }
            let Some(o) = self.session.objects().find(|o| o.gid.0 == id) else {
                continue;
            };
            if self.session.object_bitfield(o.gid.0) & bf::UI_HIDDEN != 0 {
                continue;
            }
            let node = self.session.inventory().get(id);
            if not_own && node.is_some_and(|n| n.weenie.wielder_id == me) {
                continue;
            }
            if node.is_some_and(|n| n.state & CLOAKED_PS != 0) {
                continue;
            }
            let Some((d2, z)) = self.player_space(id) else {
                continue;
            };
            if d2 > radius {
                continue;
            }
            if !self.qualifies(id, ty) {
                continue;
            }
            // 4. The weighted distance; 6. the pick.
            let d = d2 + 1.2 * z;
            let take = if dir {
                farther(d, id, best_d, best_id) && !farther(d, id, ref_d, ref_id)
            } else {
                !farther(d, id, best_d, best_id) && farther(d, id, ref_d, ref_id)
            };
            if take {
                best_d = d;
                best_id = id;
            }
        }
        if best_id == 0 {
            return false;
        }
        self.log(&format!(
            "SelectNext({}, {}, {ty:?}) → {} {best_id:#010x} at {best_d:.2}",
            dir as u8,
            reset as u8,
            self.object_name(best_id)
        ));
        self.set_selected(Some(best_id));
        true
    }

    /// `CPlayerSystem::OnAction`'s targeting arms (§6.11.6.1). Answers whether the action
    /// was one of them — every targeting arm consumes its action.
    pub fn selection_action(&mut self, name: &str) -> bool {
        use SelectionType::*;
        let sel = |a: &App| a.selected.as_ref().map_or(0, |(g, _)| *g);
        let before = sel(self);
        // The three-arm shapes: Closest = (1, 1); Previous = (1, 0), unchanged → (0, 1);
        // Next = (0, 0), unchanged → (1, 1).
        let three = |a: &mut App, ty: SelectionType, which: u8, not_own: bool| match which {
            0 => {
                a.select_next(true, true, ty, not_own);
            }
            1 => {
                a.select_next(true, false, ty, not_own);
                if sel(a) == before {
                    a.select_next(false, true, ty, not_own);
                }
            }
            _ => {
                a.select_next(false, false, ty, not_own);
                if sel(a) == before {
                    a.select_next(true, true, ty, not_own);
                }
            }
        };
        match name {
            "SelectionClosestCompassItem" => three(self, CompassItem, 0, false),
            "SelectionPreviousCompassItem" => three(self, CompassItem, 1, false),
            "SelectionNextCompassItem" => three(self, CompassItem, 2, false),
            "SelectionClosestItem" => three(self, Item, 0, true),
            "SelectionPreviousItem" => three(self, Item, 1, false),
            "SelectionNextItem" => three(self, Item, 2, false),
            "SelectionClosestMonster" => three(self, Monster, 0, false),
            "SelectionPreviousMonster" => three(self, Monster, 1, false),
            "SelectionNextMonster" => three(self, Monster, 2, false),
            "SelectionClosestPlayer" => three(self, Player, 0, false),
            "SelectionPreviousPlayer" => three(self, Player, 1, false),
            "SelectionNextPlayer" => three(self, Player, 2, false),
            "SelectionClosestUnopenedCorpse" => three(self, UnopenedCorpse, 0, false),
            "SelectionNextUnopenedCorpse" => three(self, UnopenedCorpse, 2, false),
            "SelectionUseClosestUnopenedCorpse" => {
                three(self, UnopenedCorpse, 0, false);
                self.use_selected_corpse();
            }
            "SelectionUseNextUnopenedCorpse" => {
                three(self, UnopenedCorpse, 2, false);
                self.use_selected_corpse();
            }
            "SelectionLastAttacker" => self.select_last_attacker(),
            // `ClientFellowshipSystem::SelectPreviousFellow` / `SelectNextFellow` (`panels.md`
            // §6.10.3 item 8, item OK1).
            "SelectionPreviousFellow" => self.select_fellow(false),
            "SelectionNextFellow" => self.select_fellow(true),
            _ => return false,
        }
        true
    }

    /// `SelectNextFellow` / `SelectPreviousFellow` (`ui/panels.md` §6.10.3 item 8, A·R324,
    /// item OK1): walk the roster in `_fellowship_table`'s bucket order
    /// ([`ac_social::fellowship::FellowshipModel::bucket_order`] — the cycle includes you).
    /// Next: the entry after a selected fellow, else (the last one, or no fellow selected)
    /// the first; Previous: the entry before it, else the last. `SetSelectedObject(id, 0)`;
    /// nothing is sent. No fellowship → nothing.
    pub fn select_fellow(&mut self, next: bool) {
        if self.session.fellowship().fellowship().is_none() {
            return;
        }
        let order = self.session.fellowship().bucket_order();
        let sel = self.selected.as_ref().map_or(0, |(g, _)| *g);
        let at = order.iter().position(|&id| id == sel);
        let pick = match (next, at) {
            (true, Some(k)) if k + 1 < order.len() => order.get(k + 1),
            (true, _) => order.first(),
            (false, Some(k)) if k > 0 => order.get(k - 1),
            (false, _) => order.last(),
        };
        let id = pick.copied().unwrap_or(0);
        self.set_selected((id != 0).then_some(id));
    }

    /// §6.11.6.5: whatever is selected now, if it resolves and `IsCorpse()` →
    /// `ItemHolder::UseObject(selectedID, 1, 0)` — the double-click's ladder.
    fn use_selected_corpse(&mut self) {
        let Some(id) = self.selected.as_ref().map(|(g, _)| *g) else {
            return;
        };
        if self.is_corpse(id) {
            self.use_object(id);
        }
    }

    /// The player's `CurrentAttacker` (InstanceID 11), 0 when absent.
    fn current_attacker(&self) -> u32 {
        let me = self.session.player_id().map_or(0, |p| p.0);
        self.session
            .qualities()
            .get(me)
            .and_then(|o| {
                o.qualities
                    .base
                    .props
                    .instance_ids
                    .get(&INSTANCE_CURRENT_ATTACKER)
                    .copied()
            })
            .unwrap_or(0)
    }

    /// `SelectionLastAttacker` (Home, §6.11.6.6): `CurrentAttacker` non-zero, in the
    /// 1.0 s set (`+0xEC contains`, [`RadarSet`]), and 2-D strictly inside the radar
    /// radius → select it. No 15 s window.
    fn select_last_attacker(&mut self) {
        let a = self.current_attacker();
        if a == 0 || !self.radar_set.ids.contains(&a) {
            return;
        }
        let r = self.radar_radius();
        if self.player_space(a).is_some_and(|(d2, _)| d2 < r) {
            self.set_selected(Some(a));
        }
    }

    /// `ClientCombatSystem::AutoTarget` (§6.11.6.4): `CurrentAttacker` if it hit you less
    /// than 15 s ago and its weenie is known and not being removed; otherwise
    /// `SelectNext(1, 1, COMPASS_ITEM, 0)`.
    pub fn auto_target(&mut self) {
        let a = self.current_attacker();
        let now = self.now();
        // `+0x58` before the first hit is the spec's UNKNOWN; no stamp is "not recent".
        let recent = self
            .last_attacked_time
            .is_some_and(|t| now - t < LAST_ATTACKER_WINDOW);
        if a != 0
            && recent
            && self.being_removed != Some(a)
            && self.session.objects().any(|o| o.gid.0 == a)
        {
            self.log(&format!(
                "AutoTarget → the last attacker {} {a:#010x}",
                self.object_name(a)
            ));
            self.set_selected(Some(a));
            return;
        }
        if !self.select_next(true, true, SelectionType::CompassItem, false) {
            self.log("AutoTarget: nothing to select");
        }
    }

    fn auto_target_option(&self) -> bool {
        self.player_option(OPTION_AUTO_TARGET)
    }

    fn in_attacking_mode(&self) -> bool {
        matches!(
            self.session.combat().combat_mode(),
            CombatMode::Melee | CombatMode::Missile
        )
    }

    /// `RecvNotice_SelectionChanged`'s tail (§6.11.6.4): with nothing selected, the
    /// `targetWillinglyLost` latch is only cleared; otherwise, melee / missile with
    /// AutoTarget on → `AutoTarget`.
    pub fn selection_changed_auto_target(&mut self) {
        if self.selected.is_some() {
            return;
        }
        if self.target_willingly_lost {
            self.target_willingly_lost = false;
            return;
        }
        if self.in_attacking_mode() && self.auto_target_option() {
            self.auto_target();
        }
    }

    /// `SetCombatMode`'s step 8 (§6.11.2 / §6.11.6.4): entering melee or missile, a
    /// selection that is not the player becomes `GetAttackTarget()` when attackable, else
    /// is cleared; then, AutoTarget on and no attackable `GetAttackTarget()` → `AutoTarget`.
    pub fn combat_mode_auto_target(&mut self) {
        if !self.in_attacking_mode() {
            return;
        }
        let me = self.session.player_id().map_or(0, |p| p.0);
        let attackable = |a: &App, t: u32| t != 0 && a.well_facts(t).is_some_and(|f| f.attackable);
        if self.selected.as_ref().map(|(g, _)| *g) != Some(me) {
            let t = self.get_attack_target();
            if attackable(self, t) {
                self.set_selected(Some(t));
            } else {
                self.set_selected(None);
            }
        }
        let t = self.get_attack_target();
        if self.auto_target_option() && !attackable(self, t) {
            self.auto_target();
        }
    }

    /// The two defender handlers (`0x01B2` / `0x01B4`, §6.11.6.4): stamp `+0x58`, then
    /// melee / missile, AutoTarget on and nothing selected → `AutoTarget`.
    pub fn defender_auto_target(&mut self) {
        self.last_attacked_time = Some(self.now());
        if self.in_attacking_mode() && self.auto_target_option() && self.selected.is_none() {
            self.auto_target();
        }
    }

    // --- §6.11.6.7: the App half of the auto-repeat loop ---------------------------

    /// Every frame: the two PlayerOptions into the model, and the meter notices the
    /// model raised off the frame path.
    pub fn repeat_use_time(&mut self) {
        let repeat = self.player_option(OPTION_AUTO_REPEAT);
        let target = self.auto_target_option();
        let c = self.session.combat_mut();
        c.set_auto_repeat(repeat);
        c.set_auto_target(target);
        let notices = c.take_notices();
        if !notices.is_empty() {
            self.combat_power_notices(&notices);
        }
    }

    /// `AbortAutomaticAttack` from an App-side caller: the `0x01B7` when anything was
    /// outstanding.
    pub fn abort_automatic_attack(&mut self, why: &str) {
        if let Some(a) = self.session.combat_mut().abort_automatic_attack() {
            let step = self.session.send_combat_action(&a);
            let _ = self.emit(&step);
            self.log(&format!("-> {a:?} ({why})"));
        }
        let notices = self.session.combat_mut().take_notices();
        if !notices.is_empty() {
            self.combat_power_notices(&notices);
        }
    }

    /// The combat events the loop and the targeting hear (§6.11.6.4 / §6.11.6.7).
    pub fn targeting_hears(&mut self, ev: &crate::Event) {
        use ac_combat::Reflection as R;
        match ev {
            crate::Event::CombatEvent { reflection, .. } => match reflection.as_ref() {
                R::SwingArmed => {
                    self.log(&format!(
                        "CommenceAttack: repeating {}",
                        self.session.combat().auto_repeat()
                    ));
                    if let Some(n) = self.session.combat_mut().commence_meter() {
                        self.combat_power_notices(&[n]);
                    }
                }
                R::SwingDone { error, cancel, .. } => {
                    // Item LF5 — §3.6.5.3 item 6: no player, not ready (`net::ready`'s `None`).
                    let motions_pending = self.driver.as_ref().map(|d| d.sim.obj.motions_pending());
                    let cancelled = cancel.is_some();
                    let loads = self.combat_table_loads();
                    let mode = self.session.combat().combat_mode();
                    let rdy = super::net::ready(&self.stance, mode, loads, true, motions_pending);
                    let target = {
                        let t = self.get_attack_target();
                        (t != 0).then_some(ac_types::ObjectId(t))
                    };
                    let now = self.now();
                    let (resend, notices) = self
                        .session
                        .combat_mut()
                        .after_attack_done(target, rdy, now);
                    if let Some(a) = resend {
                        let step = self.session.send_combat_action(&a);
                        let _ = self.emit(&step);
                        self.log(&format!("-> {a:?} (the slider moved: the repeat re-sent)"));
                    }
                    self.combat_power_notices(&notices);
                    self.log(&format!(
                        "AttackDone {error:#x}: {}repeating {}",
                        if cancelled {
                            "0x01B7 CancelAttack sent (the abort), "
                        } else {
                            ""
                        },
                        self.session.combat().auto_repeat()
                    ));
                }
                R::YouWereHit(_) | R::YouEvaded { .. } => self.defender_auto_target(),
                _ => {}
            },
            crate::Event::Magic { event, .. } => {
                if let ac_proto::magicevents::MagicEvent::WeenieError { error } = event.as_ref() {
                    if REPEAT_ABORT_ERRORS.contains(error)
                        && self.session.combat().repeat_attack_in_progress()
                    {
                        self.abort_automatic_attack(&format!("WeenieError {error:#x}"));
                    }
                }
            }
            _ => {}
        }
    }
}

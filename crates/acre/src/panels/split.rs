//! `panels.md` §6.18 — the split-stack strip, the classic toolbar's
//! stack-size entry box + slider, and the placement law that consumes it.
//!
//! **This is not a dialog.** The UI is the quantity strip inside the
//! toolbar's selected-object box (`m_pStackSizeEntryBox` 0x100001A3 +
//! `m_pStackSizeSlider` 0x100001A4), shown only while the SELECTED object is
//! a stack, and its whole output is the process-wide pair
//! `GenItemHolder::splitSize` / `::maxSplitSize` that every drag-drop
//! placement then consumes. The floaty toolbar has no strip — classic only.

use ac_proto::items::ItemAction;
use ac_types::ObjectId;

/// §6.18's selection law: the ITEM_TYPE mask whose members default to **1**
/// when the selected stack is sitting in the open vendor's stock (everything
/// else defaults to the FULL stack).
pub const VENDOR_DEFAULT_ONE_TYPES: u32 = 0x0DC4_1CB0;

/// The selected-object Field's two looks (§6.18): 0x1000000C is the stack
/// look (the strip shows), 0x1000000B a non-stack target.
pub const SEL_FIELD_STACK: u32 = 0x1000_000C;
pub const SEL_FIELD_PLAIN: u32 = 0x1000_000B;

/// The state `0x1000000B` leaves for after its quarter second (`panels.md`
/// §6.1.1): plain state 1. `0x100001A0` authors neither this nor
/// [`SEL_FIELD_SPLIT_IDLE`], so both clear the green plate through its base
/// state's `Image` DID 0.
pub const SEL_FIELD_PLAIN_IDLE: u32 = 0x0000_0001;
/// The state `0x1000000C` leaves for. It exists precisely so the NAME text can
/// keep its split-mode styling — 0x1000019F authors `0x1000000C` and
/// `0x1000000D` with identical property sets — while the flash underneath ends.
pub const SEL_FIELD_SPLIT_IDLE: u32 = 0x1000_000D;

/// `Pause(0.25, 0.25)` — the first entry of the two-step `MediaMachine` program
/// on **both** of the Field's selection states (`panels.md` §6.1.1,
/// `widgets.md` §3.5). `uniform(0.25, 0.25)` is exactly a quarter second, so
/// the green plate is on for 0.25 s after a selection and then gone.
pub const SEL_FIELD_FLASH: f64 = 0.25;

/// Where a selection state goes when its own program runs out — §6.1.1's
/// second `MediaMachine` entry, a `State` media with `p = 1.0`. Anything else
/// (including no selection at all) stays put.
pub fn sel_field_idle_state(state: u32) -> Option<u32> {
    match state {
        SEL_FIELD_PLAIN => Some(SEL_FIELD_PLAIN_IDLE),
        SEL_FIELD_STACK => Some(SEL_FIELD_SPLIT_IDLE),
        _ => None,
    }
}

/// The descriptor facts §6.18.1's three name arms read.
#[derive(Debug, Clone, Copy, Default)]
pub struct SelectedObject<'a> {
    /// `pwd._name` and `pwd._plural_name` — fed to
    /// [`ac_inventory::object_name`] with `NAME_APPROPRIATE`, which is what all
    /// three arms spell (`world/inventory.md` §3.16).
    pub name: &'a str,
    pub plural: Option<&'a str>,
    pub stack_size: u32,
    pub bitfield: u32,
    /// `pwd._material_type` and its `InqMaterialName` — §3.16 step 3.
    pub material_type: u32,
    pub material: Option<&'a str>,
    /// `ACCWeenieObject::IsCoinstack` — `pwd._wcid == didCoinstack`
    /// (`types/enums.md` §10.3.2).
    pub is_coinstack: bool,
    /// `ACCWeenieObject::IsOwnedByPlayer` — the container/wielder chain, not an
    /// equality (`panels.md` §6.22.8).
    pub owned_by_player: bool,
}

/// §6.18.1 — what `m_pSelObjectName` (0x1000019F) shows, on **exactly one** of
/// three arms:
///
/// | # | when | what is written |
/// |---|---|---|
/// | 1 | `IsCoinstack` **and** `IsOwnedByPlayer` | `L"%d %hs (of %d)"` ← `_stackSize`, name, **the player's total coin** |
/// | 2 | otherwise, `_stackSize` ≥ 2 | `L"%d %hs"` ← `_stackSize`, name |
/// | 3 | otherwise | the name, widened — no format string at all |
///
/// So retail's *"12500 Pyreals (of 55235)"* is arm 1: the **selected stack's**
/// size, the plural name, and in the parenthetical the player's **total** coin
/// — not the stack's, not the container's.
///
/// `coin_value` is `PropertyInt` 20 `CoinValue` off the process's `PlayerDesc`.
/// **A failed resolve prints "(of 0)"** — the out slot is zeroed before the
/// `InterfacePtr` test, so the clause is not suppressed. Pass `None` for that
/// case rather than dropping the parenthetical.
///
/// The `(of N)` clause is coin-only *and* player-owned-coin-only: coin lying on
/// the ground, or coin in an open vendor's stock, takes arm 2 and gets no
/// parenthetical.
pub fn selected_object_line(o: &SelectedObject, coin_value: Option<i64>) -> String {
    let name = ac_inventory::object_name(
        &ac_inventory::NameParts {
            name: o.name,
            plural: o.plural,
            stack_size: o.stack_size,
            bitfield: o.bitfield,
            material_type: o.material_type,
            material: o.material,
        },
        ac_inventory::NameType::Appropriate,
    );
    if o.is_coinstack && o.owned_by_player {
        return format!("{} {name} (of {})", o.stack_size, coin_value.unwrap_or(0));
    }
    if o.stack_size >= 2 {
        return format!("{} {name}", o.stack_size);
    }
    name
}

/// `GenItemHolder::splitSize` / `::maxSplitSize` and whether the strip is
/// shown — the whole state §6.18 keeps.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SplitStrip {
    pub split_size: u32,
    pub max_split_size: u32,
    /// The entry box + slider are visible (PostInit hides them, and so does
    /// every selection change that is not a stack).
    pub shown: bool,
}

impl Default for SplitStrip {
    fn default() -> Self {
        SplitStrip {
            split_size: 1,
            max_split_size: 1,
            shown: false,
        }
    }
}

impl SplitStrip {
    /// `gmToolbarUI::HandleSelectionChanged` (§6.18's selection law): on ANY
    /// change reset to `splitSize = maxSplitSize = 1` with the strip hidden;
    /// then, if the newly selected object stacks ≥ 2, `maxSplitSize =
    /// _stackSize` and `splitSize` the FULL stack — except an item sitting in
    /// the open vendor's stock whose ITEM_TYPE intersects
    /// [`VENDOR_DEFAULT_ONE_TYPES`], which defaults to 1 — and the strip
    /// shows.
    ///
    /// `stack_size` is the selected object's `_stackSize` (0/1 = not a
    /// stack); `in_vendor_stock` is `_containerID == vendorID` for the open
    /// vendor.
    pub fn on_selection_changed(
        stack_size: u32,
        in_vendor_stock: bool,
        item_type: u32,
    ) -> SplitStrip {
        if stack_size < 2 {
            return SplitStrip::default();
        }
        let split_size = if in_vendor_stock && item_type & VENDOR_DEFAULT_ONE_TYPES != 0 {
            1
        } else {
            stack_size
        };
        SplitStrip {
            split_size,
            max_split_size: stack_size,
            shown: true,
        }
    }

    /// The slider's committed position, `splitSize / maxSplitSize` (§6.18:
    /// what `HandleSelectionChanged` writes into `UICore_Scrollbar_position`).
    pub fn position(&self) -> f32 {
        if self.max_split_size == 0 {
            0.0
        } else {
            self.split_size as f32 / self.max_split_size as f32
        }
    }

    /// §6.18's slider law, element message 0xA from 0x100001A4:
    /// `splitSize = clamp(1 + trunc(dwParam1 · maxSplitSize / 1000), 1,
    /// maxSplitSize)` — `dwParam1` being the §4.8 broadcast's per-mille
    /// `trunc(p · 1000)`. Returns whether the value changed.
    pub fn on_slider(&mut self, param: u32) -> bool {
        let max = self.max_split_size.max(1);
        let scaled = 1 + (u64::from(param) * u64::from(max) / 1000) as u32;
        let next = scaled.clamp(1, max);
        let changed = next != self.split_size;
        self.split_size = next;
        changed
    }

    /// §6.18's entry-box law (A·R242), element message 0x2F (focus LOSS) from
    /// 0x100001A3 — the commit: `v := wcstoul(text, NULL, 0)` (base 0: a leading `0`
    /// reads OCTAL, retail's quirk — `010` is 8), `v = 0` → 1, `v > maxSplitSize` →
    /// `maxSplitSize`, `splitSize := v`. The box is rewritten with `%d` **only when `v`
    /// was clamped**, so this answers that text, or `None` (the box keeps what was typed).
    pub fn on_entry_commit(&mut self, text: &str) -> Option<String> {
        let max = self.max_split_size.max(1);
        let v = wcstoul_base0(text);
        let (v, clamped) = if v == 0 {
            (1, true)
        } else if v > max {
            (max, true)
        } else {
            (v, false)
        };
        self.split_size = v;
        clamped.then(|| v.to_string())
    }

    /// `ItemHolder::GetObjectSplitSize` (§6.18's consumption law): the strip
    /// answers for THE selected object; any other object drags whole.
    pub fn amount_for(&self, object: u32, selected: Option<u32>, stack_size: u32) -> u32 {
        if selected == Some(object) && self.shown {
            self.split_size
        } else {
            stack_size.max(1)
        }
    }

    /// Is this drag a SPLIT (`splitSize < maxSplitSize`) rather than a whole
    /// placement?
    pub fn is_split(&self, object: u32, selected: Option<u32>) -> bool {
        selected == Some(object) && self.shown && self.split_size < self.max_split_size
    }
}

/// §6.18's `AttemptToPlaceInContainer`: after the merge/fit walk, a partial
/// stack becomes `Event_StackableSplitToContainer`, else the plain put
/// (`0x0019 PutItemInContainer`, `panels.md` §6.3).
pub fn place_in_container(
    strip: &SplitStrip,
    selected: Option<u32>,
    item: u32,
    container: u32,
    placement: i32,
) -> ItemAction {
    if strip.is_split(item, selected) {
        ItemAction::StackableSplitToContainer {
            stack: ObjectId(item),
            container: ObjectId(container),
            placement,
            amount: strip.split_size as i32,
        }
    } else {
        ItemAction::PutItemInContainer {
            item: ObjectId(item),
            container: ObjectId(container),
            placement,
        }
    }
}

/// §6.18's `AttemptPlaceIn3D`: the same rule dropping to the world
/// (`0x001B DropItem` whole, `Event_StackableSplitTo3D` partial).
pub fn place_in_3d(strip: &SplitStrip, selected: Option<u32>, item: u32) -> ItemAction {
    if strip.is_split(item, selected) {
        ItemAction::StackableSplitTo3D {
            stack: ObjectId(item),
            amount: strip.split_size as i32,
        }
    } else {
        ItemAction::DropItem {
            item: ObjectId(item),
        }
    }
}

/// §6.18: a partial stack dropped on a VENDOR is REFUSED, with this literal
/// — retail sells whole stacks only.
pub const VENDOR_PARTIAL_REFUSAL: &str = "You must split the stack before selling it.";

/// `wcstoul(text, NULL, 0)` (§6.18, A·R242 — the documented CRT contract): leading white
/// space skipped, an optional sign, then base 0's auto-radix — `0x`/`0X` hex, a leading
/// `0` octal, else decimal — digits consumed until the first that is not the radix's; no
/// digits → 0; an overflow → `ULONG_MAX` (32-bit). A `-` negates modulo 2³², as the CRT.
pub fn wcstoul_base0(text: &str) -> u32 {
    let s = text.trim_start_matches([' ', '\t', '\n', '\r', '\u{B}', '\u{C}']);
    let (neg, s) = match s.as_bytes().first() {
        Some(b'-') => (true, &s[1..]),
        Some(b'+') => (false, &s[1..]),
        _ => (false, s),
    };
    let b = s.as_bytes();
    let hex = b.len() >= 3 && b[0] == b'0' && (b[1] | 0x20) == b'x' && b[2].is_ascii_hexdigit();
    let (radix, digits) = if hex {
        (16, &s[2..])
    } else if b.first() == Some(&b'0') {
        (8, s)
    } else {
        (10, s)
    };
    let mut v: u64 = 0;
    for c in digits.chars() {
        let Some(d) = c.to_digit(radix) else { break };
        v = v * u64::from(radix) + u64::from(d);
        if v > u64::from(u32::MAX) {
            return u32::MAX;
        }
    }
    let v = v as u32;
    if neg {
        v.wrapping_neg()
    } else {
        v
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn coin(stack: u32, owned: bool) -> SelectedObject<'static> {
        SelectedObject {
            name: "Pyreal",
            plural: None,
            stack_size: stack,
            bitfield: 0,
            material_type: 0,
            material: None,
            is_coinstack: true,
            owned_by_player: owned,
        }
    }

    /// §6.18.1's three arms, and the plural that no server sends.
    #[test]
    fn the_selection_line_takes_exactly_one_of_three_arms() {
        // Arm 1 — retail's own line. The count is the SELECTED stack, the
        // parenthetical the player's TOTAL coin, and "Pyreals" is synthesised
        // client-side (the corpus's 38,839 coin rows carry no plural).
        assert_eq!(
            selected_object_line(&coin(12500, true), Some(55235)),
            "12500 Pyreals (of 55235)"
        );
        // Arm 1 does NOT test the stack size: one owned Pyreal still carries
        // the parenthetical, and NAME_APPROPRIATE spells it singular.
        assert_eq!(
            selected_object_line(&coin(1, true), Some(55235)),
            "1 Pyreal (of 55235)"
        );
        // Arm 2 — coin the player does not own (on the ground, or in an open
        // vendor's stock) gets the count but NO parenthetical.
        assert_eq!(
            selected_object_line(&coin(500, false), Some(55235)),
            "500 Pyreals"
        );
        // Arm 2 for any other stack, with the server's own plural preferred.
        let bread = SelectedObject {
            name: "Bread",
            plural: Some("Loaves of Bread"),
            stack_size: 4,
            ..Default::default()
        };
        assert_eq!(selected_object_line(&bread, None), "4 Loaves of Bread");
        // Arm 3 — the bare name, no count at all.
        let orb = SelectedObject {
            name: "Orb",
            stack_size: 1,
            ..Default::default()
        };
        assert_eq!(selected_object_line(&orb, Some(9)), "Orb");
    }

    /// The thing to REPRODUCE, not fix: a failed `CoinValue` resolve prints
    /// "(of 0)" — the out slot is zeroed before the test, so the clause stays.
    #[test]
    fn a_failed_coin_resolve_prints_of_zero_rather_than_dropping_the_clause() {
        assert_eq!(
            selected_object_line(&coin(25000, true), None),
            "25000 Pyreals (of 0)"
        );
    }

    /// §6.1.1's departure: each selection state leaves for one that
    /// `0x100001A0` does not author, which is what clears the green plate.
    #[test]
    fn each_selection_state_leaves_for_a_state_the_plate_does_not_author() {
        assert_eq!(sel_field_idle_state(SEL_FIELD_PLAIN), Some(1));
        assert_eq!(
            sel_field_idle_state(SEL_FIELD_STACK),
            Some(SEL_FIELD_SPLIT_IDLE)
        );
        // No selection: the Field keeps its authored default and nothing is due.
        assert_eq!(sel_field_idle_state(0), None);
        assert_eq!(sel_field_idle_state(SEL_FIELD_SPLIT_IDLE), None);
    }

    #[test]
    fn the_selection_law_defaults_to_the_full_stack_except_vendor_stock() {
        // Not a stack: hidden, both 1.
        assert_eq!(
            SplitStrip::on_selection_changed(1, false, 0),
            SplitStrip::default()
        );
        // A stack of 40 in the pack: the FULL stack, shown.
        let s = SplitStrip::on_selection_changed(40, false, 0x0000_0100);
        assert_eq!((s.split_size, s.max_split_size, s.shown), (40, 40, true));
        // The same stack in the open vendor's stock, of a type in the mask:
        // the default is 1.
        let v = SplitStrip::on_selection_changed(40, true, 0x0000_0010);
        assert_eq!((v.split_size, v.max_split_size, v.shown), (1, 40, true));
        // In vendor stock but NOT in the mask: still the full stack.
        let o = SplitStrip::on_selection_changed(40, true, 0x0000_0001);
        assert_eq!(o.split_size, 40);
    }

    #[test]
    fn the_slider_law_is_per_mille_and_clamped() {
        let mut s = SplitStrip::on_selection_changed(100, false, 0);
        // The A·R12 correction: dwParam1 is trunc(p·1000).
        s.on_slider(0);
        assert_eq!(s.split_size, 1);
        s.on_slider(500);
        assert_eq!(s.split_size, 51); // 1 + trunc(500·100/1000)
        s.on_slider(1000);
        assert_eq!(s.split_size, 100); // 1 + 100 = 101 -> clamped to max
                                       // A one-item "stack" never leaves 1.
        let mut one = SplitStrip::on_selection_changed(2, false, 0);
        one.on_slider(0);
        assert_eq!(one.split_size, 1);
    }

    #[test]
    fn the_entry_box_clamps_over_max_and_zero() {
        let mut s = SplitStrip::on_selection_changed(40, false, 0);
        assert_eq!(s.on_entry_commit("7"), None);
        assert_eq!(s.split_size, 7);
        // > max clamps to max, 0 clamps to 1 — and only a clamp is written back
        // (§6.18, A·R242).
        assert_eq!(s.on_entry_commit("999"), Some("40".to_string()));
        assert_eq!(s.on_entry_commit("0"), Some("1".to_string()));
        // Junk parses as 0 -> 1 (wcstoul's own answer).
        assert_eq!(s.on_entry_commit("abc"), Some("1".to_string()));
    }

    #[test]
    fn placement_splits_only_a_partial_drag_of_the_selected_stack() {
        let mut s = SplitStrip::on_selection_changed(40, false, 0);
        let sel = Some(0x5000_0001);
        // Whole stack: the plain put.
        assert!(matches!(
            place_in_container(&s, sel, 0x5000_0001, 0x5000_0009, 0),
            ItemAction::PutItemInContainer { .. }
        ));
        s.on_entry_commit("5");
        assert!(matches!(
            place_in_container(&s, sel, 0x5000_0001, 0x5000_0009, 0),
            ItemAction::StackableSplitToContainer { amount: 5, .. }
        ));
        assert!(matches!(
            place_in_3d(&s, sel, 0x5000_0001),
            ItemAction::StackableSplitTo3D { amount: 5, .. }
        ));
        // A DIFFERENT object drags whole even while the strip shows 5.
        assert!(matches!(
            place_in_3d(&s, sel, 0x5000_0002),
            ItemAction::DropItem { .. }
        ));
        assert_eq!(s.amount_for(0x5000_0002, sel, 12), 12);
        assert_eq!(s.amount_for(0x5000_0001, sel, 40), 5);
    }
}

//! The item / inventory actions — `specs/net/messages-outbound.md` §3.8 (`CM_Inventory`).
//!
//! The whole of `CM_Inventory` is twelve `Event_*` senders, and all twelve are
//! ordinary `0xF7B1` GameActions in the §3.1 frame on queue 3: the wrapper is
//! [`crate::outbound::GameAction`]'s and nothing here changes it. What is new is the
//! payloads, and they are uniform — **every field is 4 bytes**, so §3.3's `ALIGN_PTR`
//! is a no-op throughout, and each sender's allocation is `OrderHdr(8) + opcode(4) +
//! 4·words` exactly, which is what proves there is **no trailing field**.
//!
//! Eleven are a fixed size. The twelfth, salvage, is the only variable-length one,
//! and its `PackableList<u32>` count is the **only** thing delimiting the message.
//!
//! ## Two places where copying the obvious shape is wrong
//!
//! - [`ItemAction::GiveObjectRequest`] leads with the **recipient**, not the item.
//!   `ACCWeenieObject::UIAttemptGive` runs on the *item* and calls the sender as
//!   `(target, this→id, amount)` — the one action in §3.8 where the acting object is
//!   not argument 1. A codec that copies [`ItemAction::PutItemInContainer`]'s shape
//!   here gives the item to itself (§3.8.7).
//! - [`ItemAction::GetAndWieldItem`]'s `location` is an `INVENTORY_LOC` **bitmask**,
//!   a different field from `0xF749 ParentEvent`'s small `CSetup` `location_id`
//!   (`world/inventory.md` §3.8). 1,549 of 53,648 captured wields set more than one
//!   bit, so a decoder that treats it as a slot index is wrong on real traffic
//!   (§3.8.3).
//!
//! Field *roles* are DERIVED from the client's own `UIAttempt*` / `ItemHolder` /
//! `gmSalvageUI` callers (each sender is `__cdecl` with anonymous `ulong` args, so
//! the order alone says nothing); the layouts are CONFIRMED on both builds and, for
//! the eleven with a capture witness, byte-exact over the retail corpus
//! (`cargo xtask parity inv-action`).

use crate::wire::{CodecError, Reader, Writer};
use ac_types::ObjectId;

/// The twelve `CM_Inventory::Event_*` opcodes (§3.8.1).
pub mod opcode {
    pub const PUT_ITEM_IN_CONTAINER: u32 = 0x0019;
    pub const GET_AND_WIELD_ITEM: u32 = 0x001A;
    pub const DROP_ITEM: u32 = 0x001B;
    pub const USE_WITH_TARGET: u32 = 0x0035;
    pub const USE: u32 = 0x0036;
    pub const STACKABLE_MERGE: u32 = 0x0054;
    pub const STACKABLE_SPLIT_TO_CONTAINER: u32 = 0x0055;
    pub const STACKABLE_SPLIT_TO_3D: u32 = 0x0056;
    pub const GIVE_OBJECT_REQUEST: u32 = 0x00CD;
    pub const NO_LONGER_VIEWING_CONTENTS: u32 = 0x0195;
    pub const STACKABLE_SPLIT_TO_WIELD: u32 = 0x019B;
    /// Despite the name, the **salvage** action (§3.8.9).
    pub const CREATE_TINKERING_TOOL: u32 = 0x027D;

    /// All twelve in opcode order — the recognition set §6E `[B]` filters on, *after*
    /// the `0xF7B1` wrapper and never from a raw offset.
    pub const ALL: [u32; 12] = [
        PUT_ITEM_IN_CONTAINER,
        GET_AND_WIELD_ITEM,
        DROP_ITEM,
        USE_WITH_TARGET,
        USE,
        STACKABLE_MERGE,
        STACKABLE_SPLIT_TO_CONTAINER,
        STACKABLE_SPLIT_TO_3D,
        GIVE_OBJECT_REQUEST,
        NO_LONGER_VIEWING_CONTENTS,
        STACKABLE_SPLIT_TO_WIELD,
        CREATE_TINKERING_TOOL,
    ];
}

/// `PackableList<unsigned long>` (§3.8.1) — `u32 count`, then `count` ids.
///
/// No alignment, no terminator, no per-element header: `pack_size` is `4 + 4·count`
/// and the count self-delimits whatever message carries it.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PackableIdList(pub Vec<u32>);

impl PackableIdList {
    pub fn read(r: &mut Reader<'_>) -> Result<PackableIdList, CodecError> {
        let count = r.u32()? as usize;
        // Check the whole run fits before reserving: a bogus count is a lie about the
        // message, not a reason to allocate gigabytes.
        let need = count.saturating_mul(4);
        if r.remaining() < need {
            return Err(CodecError::Truncated {
                at: r.pos(),
                need,
                have: r.remaining(),
            });
        }
        let mut ids = Vec::with_capacity(count);
        for _ in 0..count {
            ids.push(r.u32()?);
        }
        Ok(PackableIdList(ids))
    }

    pub fn write(&self, w: &mut Writer) {
        w.u32(self.0.len() as u32);
        for id in &self.0 {
            w.u32(*id);
        }
    }

    pub fn pack_size(&self) -> usize {
        4 + 4 * self.0.len()
    }
    pub fn len(&self) -> usize {
        self.0.len()
    }
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

/// One `CM_Inventory` action payload (§3.8.1's table).
///
/// `ObjectId` fields are object ids; `i32` fields are the signed counts and masks the
/// client's own `long` arguments carry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ItemAction {
    /// `0x0019` — move an item into a container. **This is also how an item is picked
    /// up off the ground**: the same action with the player's own pack as `container`
    /// (§3.8.2). The server's half is `0xF74A PickupEvent`.
    PutItemInContainer {
        item: ObjectId,
        container: ObjectId,
        /// The slot index inside that container; 0 in 132,770 of 138,549 captured.
        placement: i32,
    },
    /// `0x001A` — equip. `location` is an `INVENTORY_LOC` **mask** (§3.8.3).
    GetAndWieldItem { item: ObjectId, location: i32 },
    /// `0x001B` — drop into the 3D world (§3.8.4).
    DropItem { item: ObjectId },
    /// `0x0035` — use `source` **on** `target`. `source == target` is legal and
    /// happens 41 times in the corpus (§3.8.5).
    UseWithTarget { source: ObjectId, target: ObjectId },
    /// `0x0036` — use an object (§3.8.5).
    Use { object: ObjectId },
    /// `0x0054` — merge `merge_from` into `merge_to` (§3.8.6).
    StackableMerge {
        merge_from: ObjectId,
        merge_to: ObjectId,
        amount: i32,
    },
    /// `0x0055` — split `amount` off `stack` into a container slot (§3.8.6).
    StackableSplitToContainer {
        stack: ObjectId,
        container: ObjectId,
        placement: i32,
        amount: i32,
    },
    /// `0x0056` — split `amount` off `stack` into the world (§3.8.6).
    StackableSplitTo3D { stack: ObjectId, amount: i32 },
    /// `0x00CD` — **the recipient comes first** (§3.8.7).
    GiveObjectRequest {
        target: ObjectId,
        object: ObjectId,
        amount: i32,
    },
    /// `0x0195` — a courtesy notification, not a request; the one sender that does
    /// not pass through §3.8.10's gate (§3.8.8).
    NoLongerViewingContents { container: ObjectId },
    /// `0x019B` — a **substitution** for [`ItemAction::GetAndWieldItem`], sent when
    /// the object's stack size is greater than 1 and the split UI is not asking for
    /// the whole stack (§3.8.6). **Zero instances in 3,685 retail captures**: the
    /// layout is CONFIRMED on both builds and by the ACE oracle, with no capture
    /// witness.
    StackableSplitToWield {
        stack: ObjectId,
        location: i32,
        amount: i32,
    },
    /// `0x027D` — **salvage** (§3.8.9). `gmSalvageUI::Salvage` walks the panel from
    /// its last row to its first, so the list is in **reverse panel order**, and the
    /// send is guarded on a non-empty list and a non-zero tool.
    CreateTinkeringTool {
        tool: ObjectId,
        items: PackableIdList,
    },
}

impl ItemAction {
    pub fn opcode(&self) -> u32 {
        use self::opcode as o;
        match self {
            ItemAction::PutItemInContainer { .. } => o::PUT_ITEM_IN_CONTAINER,
            ItemAction::GetAndWieldItem { .. } => o::GET_AND_WIELD_ITEM,
            ItemAction::DropItem { .. } => o::DROP_ITEM,
            ItemAction::UseWithTarget { .. } => o::USE_WITH_TARGET,
            ItemAction::Use { .. } => o::USE,
            ItemAction::StackableMerge { .. } => o::STACKABLE_MERGE,
            ItemAction::StackableSplitToContainer { .. } => o::STACKABLE_SPLIT_TO_CONTAINER,
            ItemAction::StackableSplitTo3D { .. } => o::STACKABLE_SPLIT_TO_3D,
            ItemAction::GiveObjectRequest { .. } => o::GIVE_OBJECT_REQUEST,
            ItemAction::NoLongerViewingContents { .. } => o::NO_LONGER_VIEWING_CONTENTS,
            ItemAction::StackableSplitToWield { .. } => o::STACKABLE_SPLIT_TO_WIELD,
            ItemAction::CreateTinkeringTool { .. } => o::CREATE_TINKERING_TOOL,
        }
    }

    /// The `Event_*` symbol, for logs and the parity census.
    pub fn name(&self) -> &'static str {
        match self {
            ItemAction::PutItemInContainer { .. } => "PutItemInContainer",
            ItemAction::GetAndWieldItem { .. } => "GetAndWieldItem",
            ItemAction::DropItem { .. } => "DropItem",
            ItemAction::UseWithTarget { .. } => "UseWithTarget",
            ItemAction::Use { .. } => "Use",
            ItemAction::StackableMerge { .. } => "StackableMerge",
            ItemAction::StackableSplitToContainer { .. } => "StackableSplitToContainer",
            ItemAction::StackableSplitTo3D { .. } => "StackableSplitTo3D",
            ItemAction::GiveObjectRequest { .. } => "GiveObjectRequest",
            ItemAction::NoLongerViewingContents { .. } => "NoLongerViewingContents",
            ItemAction::StackableSplitToWield { .. } => "StackableSplitToWield",
            ItemAction::CreateTinkeringTool { .. } => "CreateTinkeringTool",
        }
    }

    /// The whole blob size §3.8.1 pins from each sender's allocation immediate:
    /// `OrderHdr(8) + opcode(4) + payload`, with no trailing field.
    pub fn blob_len(&self) -> usize {
        12 + match self {
            ItemAction::CreateTinkeringTool { items, .. } => 4 + items.pack_size(),
            ItemAction::DropItem { .. }
            | ItemAction::Use { .. }
            | ItemAction::NoLongerViewingContents { .. } => 4,
            ItemAction::GetAndWieldItem { .. }
            | ItemAction::UseWithTarget { .. }
            | ItemAction::StackableSplitTo3D { .. } => 8,
            ItemAction::PutItemInContainer { .. }
            | ItemAction::StackableMerge { .. }
            | ItemAction::GiveObjectRequest { .. }
            | ItemAction::StackableSplitToWield { .. } => 12,
            ItemAction::StackableSplitToContainer { .. } => 16,
        }
    }

    /// The object the action is performed **on** — the `this` of the `UIAttempt*`
    /// caller that §3.8 reads each sender's argument order from, and what §3.8.10's
    /// send gate records as `prevRequestObjectID`.
    ///
    /// **DERIVED.** §3.8 names the caller for every sender and pins which argument is
    /// which, but does not spell out which id each stores in `prevRequestObjectID`;
    /// this applies the same "acting object" rule that fixes the argument order.
    /// Note `GiveObjectRequest`, where the acting object is the item and therefore
    /// *not* argument 1.
    pub fn acted_on(&self) -> ObjectId {
        match self {
            ItemAction::PutItemInContainer { item, .. }
            | ItemAction::GetAndWieldItem { item, .. }
            | ItemAction::DropItem { item } => *item,
            ItemAction::UseWithTarget { source, .. } => *source,
            ItemAction::Use { object } => *object,
            ItemAction::StackableMerge { merge_from, .. } => *merge_from,
            ItemAction::StackableSplitToContainer { stack, .. }
            | ItemAction::StackableSplitTo3D { stack, .. }
            | ItemAction::StackableSplitToWield { stack, .. } => *stack,
            ItemAction::GiveObjectRequest { object, .. } => *object,
            ItemAction::NoLongerViewingContents { container } => *container,
            ItemAction::CreateTinkeringTool { tool, .. } => *tool,
        }
    }

    /// Decode the payload for `opcode` from a cursor already sitting at blob offset
    /// 0x0C. `None` means `opcode` is not one of the twelve — the caller decides what
    /// that is (for [`crate::outbound::GameAction`] it is an out-of-scope action).
    pub fn read(opcode: u32, r: &mut Reader<'_>) -> Option<Result<ItemAction, CodecError>> {
        use self::opcode as o;
        // `?` inside a function returning `Option<Result<..>>` would need a helper per
        // arm; one closure keeps every arm a plain expression.
        let mut go = || -> Result<Option<ItemAction>, CodecError> {
            let id =
                |r: &mut Reader<'_>| -> Result<ObjectId, CodecError> { Ok(ObjectId(r.u32()?)) };
            Ok(Some(match opcode {
                o::PUT_ITEM_IN_CONTAINER => ItemAction::PutItemInContainer {
                    item: id(r)?,
                    container: id(r)?,
                    placement: r.i32()?,
                },
                o::GET_AND_WIELD_ITEM => ItemAction::GetAndWieldItem {
                    item: id(r)?,
                    location: r.i32()?,
                },
                o::DROP_ITEM => ItemAction::DropItem { item: id(r)? },
                o::USE_WITH_TARGET => ItemAction::UseWithTarget {
                    source: id(r)?,
                    target: id(r)?,
                },
                o::USE => ItemAction::Use { object: id(r)? },
                o::STACKABLE_MERGE => ItemAction::StackableMerge {
                    merge_from: id(r)?,
                    merge_to: id(r)?,
                    amount: r.i32()?,
                },
                o::STACKABLE_SPLIT_TO_CONTAINER => ItemAction::StackableSplitToContainer {
                    stack: id(r)?,
                    container: id(r)?,
                    placement: r.i32()?,
                    amount: r.i32()?,
                },
                o::STACKABLE_SPLIT_TO_3D => ItemAction::StackableSplitTo3D {
                    stack: id(r)?,
                    amount: r.i32()?,
                },
                o::GIVE_OBJECT_REQUEST => ItemAction::GiveObjectRequest {
                    target: id(r)?,
                    object: id(r)?,
                    amount: r.i32()?,
                },
                o::NO_LONGER_VIEWING_CONTENTS => {
                    ItemAction::NoLongerViewingContents { container: id(r)? }
                }
                o::STACKABLE_SPLIT_TO_WIELD => ItemAction::StackableSplitToWield {
                    stack: id(r)?,
                    location: r.i32()?,
                    amount: r.i32()?,
                },
                o::CREATE_TINKERING_TOOL => ItemAction::CreateTinkeringTool {
                    tool: id(r)?,
                    items: PackableIdList::read(r)?,
                },
                _ => return Ok(None),
            }))
        };
        match go() {
            Ok(None) => None,
            Ok(Some(a)) => Some(Ok(a)),
            Err(e) => Some(Err(e)),
        }
    }

    pub fn write(&self, w: &mut Writer) {
        match self {
            ItemAction::PutItemInContainer {
                item,
                container,
                placement,
            } => {
                w.u32(item.raw());
                w.u32(container.raw());
                w.i32(*placement);
            }
            ItemAction::GetAndWieldItem { item, location } => {
                w.u32(item.raw());
                w.i32(*location);
            }
            ItemAction::DropItem { item } => w.u32(item.raw()),
            ItemAction::UseWithTarget { source, target } => {
                w.u32(source.raw());
                w.u32(target.raw());
            }
            ItemAction::Use { object } => w.u32(object.raw()),
            ItemAction::StackableMerge {
                merge_from,
                merge_to,
                amount,
            } => {
                w.u32(merge_from.raw());
                w.u32(merge_to.raw());
                w.i32(*amount);
            }
            ItemAction::StackableSplitToContainer {
                stack,
                container,
                placement,
                amount,
            } => {
                w.u32(stack.raw());
                w.u32(container.raw());
                w.i32(*placement);
                w.i32(*amount);
            }
            ItemAction::StackableSplitTo3D { stack, amount } => {
                w.u32(stack.raw());
                w.i32(*amount);
            }
            ItemAction::GiveObjectRequest {
                target,
                object,
                amount,
            } => {
                w.u32(target.raw());
                w.u32(object.raw());
                w.i32(*amount);
            }
            ItemAction::NoLongerViewingContents { container } => w.u32(container.raw()),
            ItemAction::StackableSplitToWield {
                stack,
                location,
                amount,
            } => {
                w.u32(stack.raw());
                w.i32(*location);
                w.i32(*amount);
            }
            ItemAction::CreateTinkeringTool { tool, items } => {
                w.u32(tool.raw());
                items.write(w);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::outbound::{ActionPayload, GameAction};

    fn roundtrip(a: ItemAction) -> Vec<u8> {
        let want_len = a.blob_len();
        let action = GameAction {
            sequence: 42,
            payload: ActionPayload::Item(a.clone()),
        };
        let bytes = action.encode().unwrap();
        assert_eq!(
            bytes.len(),
            want_len,
            "{a:?}: blob_len disagrees with encode"
        );
        assert_eq!(bytes.len() % 4, 0, "{a:?}: every field is 4 bytes");
        assert_eq!(&bytes[0..4], &0xF7B1u32.to_le_bytes());
        assert_eq!(
            u32::from_le_bytes(bytes[8..12].try_into().unwrap()),
            a.opcode()
        );
        let back = GameAction::decode(&bytes).unwrap();
        assert_eq!(back.payload, ActionPayload::Item(a));
        assert_eq!(
            back.encode().unwrap(),
            bytes,
            "re-encode not byte-identical"
        );
        bytes
    }

    fn id(v: u32) -> ObjectId {
        ObjectId(v)
    }

    #[test]
    fn every_sender_roundtrips_at_its_specced_size() {
        // §3.8.1's blob column, every row that has one.
        let cases: [(ItemAction, usize); 12] = [
            (
                ItemAction::PutItemInContainer {
                    item: id(0x8000_0001),
                    container: id(0x5000_0002),
                    placement: 0,
                },
                24,
            ),
            (
                ItemAction::GetAndWieldItem {
                    item: id(0x8000_0003),
                    location: 0x0010_0000,
                },
                20,
            ),
            (
                ItemAction::DropItem {
                    item: id(0x8000_0004),
                },
                16,
            ),
            (
                ItemAction::UseWithTarget {
                    source: id(0x8000_0005),
                    target: id(0x8000_0006),
                },
                20,
            ),
            (
                ItemAction::Use {
                    object: id(0x8000_0007),
                },
                16,
            ),
            (
                ItemAction::StackableMerge {
                    merge_from: id(0x8000_0008),
                    merge_to: id(0x8000_0009),
                    amount: 1,
                },
                24,
            ),
            (
                ItemAction::StackableSplitToContainer {
                    stack: id(0x8000_000A),
                    container: id(0x5000_0002),
                    placement: 3,
                    amount: 5,
                },
                28,
            ),
            (
                ItemAction::StackableSplitTo3D {
                    stack: id(0x8000_000B),
                    amount: 2,
                },
                20,
            ),
            (
                ItemAction::GiveObjectRequest {
                    target: id(0x5000_00FF),
                    object: id(0x8000_000C),
                    amount: 1,
                },
                24,
            ),
            (
                ItemAction::NoLongerViewingContents {
                    container: id(0x8000_000D),
                },
                16,
            ),
            (
                ItemAction::StackableSplitToWield {
                    stack: id(0x8000_000E),
                    location: 0x0100_0000,
                    amount: 1,
                },
                24,
            ),
            (
                ItemAction::CreateTinkeringTool {
                    tool: id(0x8000_000F),
                    items: PackableIdList(vec![0x8000_0010]),
                },
                24,
            ),
        ];
        for (a, size) in cases {
            let bytes = roundtrip(a.clone());
            assert_eq!(bytes.len(), size, "{a:?}");
        }
    }

    #[test]
    fn give_leads_with_the_recipient() {
        // §3.8.7: the trap. `target` is at 0x00, `object` at 0x04 — the reverse of
        // every other sender's "acting object first".
        let a = ItemAction::GiveObjectRequest {
            target: id(0x5000_00AA),
            object: id(0x8000_00BB),
            amount: 7,
        };
        let bytes = roundtrip(a.clone());
        assert_eq!(
            u32::from_le_bytes(bytes[12..16].try_into().unwrap()),
            0x5000_00AA
        );
        assert_eq!(
            u32::from_le_bytes(bytes[16..20].try_into().unwrap()),
            0x8000_00BB
        );
        // ...and the object the gate records is the *item*, not argument 1.
        assert_eq!(a.acted_on(), id(0x8000_00BB));
    }

    #[test]
    fn salvage_list_sizes_the_message_and_is_self_delimiting() {
        // §3.8.1: 24…52 over the corpus = 1…8 items.
        for n in 1..=8usize {
            let a = ItemAction::CreateTinkeringTool {
                tool: id(0x8000_0001),
                items: PackableIdList((0..n as u32).map(|i| 0x8000_0100 + i).collect()),
            };
            let bytes = roundtrip(a);
            assert_eq!(bytes.len(), 20 + 4 * n);
        }
        // The count is the only delimiter: one too few words is a truncation, one
        // too many is trailing bytes — both must be errors, or the census could not
        // claim "exact consumption".
        let good = GameAction {
            sequence: 1,
            payload: ActionPayload::Item(ItemAction::CreateTinkeringTool {
                tool: id(1),
                items: PackableIdList(vec![2, 3]),
            }),
        }
        .encode()
        .unwrap();
        assert!(GameAction::decode(&good[..good.len() - 4]).is_err());
        let mut long = good.clone();
        long.extend_from_slice(&[0, 0, 0, 0]);
        assert_eq!(
            GameAction::decode(&long),
            Err(CodecError::TrailingBytes { n: 4 })
        );
    }

    #[test]
    fn a_lying_list_count_is_a_truncation_not_an_allocation() {
        let mut w = Writer::new();
        w.u32(0xF7B1);
        w.u32(1);
        w.u32(opcode::CREATE_TINKERING_TOOL);
        w.u32(0x8000_0001); // tool
        w.u32(0xFFFF_FFFF); // count
        assert!(matches!(
            GameAction::decode(&w.into_inner()),
            Err(CodecError::Truncated { .. })
        ));
    }

    #[test]
    fn empty_salvage_list_still_encodes_a_legal_message() {
        // The *client* never sends one (§3.8.9 guards on non-empty), but the codec
        // must not pretend the shape is impossible — refusing it here would make the
        // parity census unable to distinguish "never sent" from "cannot represent".
        let a = ItemAction::CreateTinkeringTool {
            tool: id(1),
            items: PackableIdList(vec![]),
        };
        assert_eq!(roundtrip(a).len(), 20);
    }

    #[test]
    fn masks_and_counts_survive_their_full_range() {
        // `location` is an INVENTORY_LOC mask (multi-bit is normal, §3.8.3) and the
        // signed fields are `long` in the client's signatures.
        for location in [0x0010_0000i32, 0x0000_7E00, 0x7FFF_FFFF, -1] {
            roundtrip(ItemAction::GetAndWieldItem {
                item: id(0x8000_0001),
                location,
            });
        }
        for amount in [1i32, 10_000, i32::MAX, -1] {
            roundtrip(ItemAction::StackableMerge {
                merge_from: id(1),
                merge_to: id(2),
                amount,
            });
        }
    }

    #[test]
    fn acted_on_is_the_acting_object() {
        assert_eq!(
            ItemAction::PutItemInContainer {
                item: id(7),
                container: id(9),
                placement: 0
            }
            .acted_on(),
            id(7)
        );
        assert_eq!(
            ItemAction::UseWithTarget {
                source: id(7),
                target: id(9)
            }
            .acted_on(),
            id(7)
        );
        assert_eq!(
            ItemAction::CreateTinkeringTool {
                tool: id(7),
                items: PackableIdList(vec![9])
            }
            .acted_on(),
            id(7)
        );
    }

    #[test]
    fn unknown_opcodes_are_not_claimed() {
        let buf = [0u8; 4];
        let mut r = Reader::new(&buf);
        assert!(ItemAction::read(0xF61C, &mut r).is_none());
        assert!(ItemAction::read(0x0015, &mut r).is_none());
        // 0x001C sits between DropItem and UseWithTarget and is not ours.
        assert!(ItemAction::read(0x001C, &mut r).is_none());
    }
}

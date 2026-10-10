//! The item / inventory **answers** — `specs/net/messages-inbound.md` §3.8.
//!
//! `messages-outbound.md` §3.8 is what the client sends; this is what comes back.
//! Eleven messages, all on **queue 9**, carrying the result of every `CM_Inventory`
//! action and — through §3.8.4's map — clearing §3.8.10's send gate. Without them a
//! client can send inventory actions and never learn whether they were taken.
//!
//! ## The two traps
//!
//! - **Nine are wrapped in the 12-byte `WOrderHdr` (`0xF7B0`); two are not.**
//!   `0x0024 RemoveObject` and `0x0197 SetStackSize` are **bare** — their leading
//!   `u32` is the opcode itself, like the login messages of §3.5. A decoder that
//!   assumes every game event is wrapped loses exactly the two that carry stack
//!   changes and deletions (§3.8.1).
//! - **`0x0197` is the one message in the file that is not 4-aligned.** Its leading
//!   field is a single byte and the three `u32`s after it start at offsets 1, 5 and 9,
//!   read unaligned with no `ALIGN_PTR`. Thirteen bytes of payload, never fourteen, in
//!   753,251 captured messages.
//!
//! And one that only shows up when pairing a request with its answer:
//! **`StackableSplitToContainer` is not answered on the object it names.** The gate is
//! armed on the *source* stack and what clears it is the `0x0197` that shrinks that
//! stack; the split-off object arrives separately (§3.8.2). A client that waits for a
//! `0x0022` naming the stack it split waits forever.
//!
//! The inbound `PackableList<T>` is **not** the outbound one of [`crate::items`]: its
//! count is **signed**, and a non-positive count is an empty list rather than an error
//! (the unpack loop is `for (i = 0; i < count; i++)`). The raw count is kept so a
//! re-encode reproduces it.

use crate::wire::{CodecError, PString, Reader, Writer};

/// The inbound ordered-event wrapper (`fragments.md` §3.8) — 12 bytes, and it carries
/// an `iid` the outbound `OrderHdr` has no room for (`messages-outbound.md` §4).
pub use crate::inbound::GAME_EVENT_MAGIC;

/// The eleven `CM_Inventory` answer opcodes (§3.8.1).
pub mod opcode {
    pub const SERVER_SAYS_CONTAIN_ID: u32 = 0x0022;
    pub const WIELD_OBJECT: u32 = 0x0023;
    /// **Bare** — no `WOrderHdr`.
    pub const REMOVE_OBJECT: u32 = 0x0024;
    pub const CLOSE_GROUND_CONTAINER: u32 = 0x0052;
    pub const SERVER_SAVE_FAILED: u32 = 0x00A0;
    pub const VIEW_CONTENTS: u32 = 0x0196;
    /// **Bare** — no `WOrderHdr`. 13-byte payload, not 4-aligned.
    pub const SET_STACK_SIZE: u32 = 0x0197;
    pub const PUT_OBJECT_IN_3D: u32 = 0x019A;
    pub const USE_DONE: u32 = 0x01C7;
    pub const SALVAGE_OPERATIONS_RESULT: u32 = 0x02B4;
    pub const TRANSIENT_STRING: u32 = 0x02EB;

    /// The nine that ride a `WOrderHdr`.
    pub const WRAPPED: [u32; 9] = [
        SERVER_SAYS_CONTAIN_ID,
        WIELD_OBJECT,
        CLOSE_GROUND_CONTAINER,
        SERVER_SAVE_FAILED,
        VIEW_CONTENTS,
        PUT_OBJECT_IN_3D,
        USE_DONE,
        SALVAGE_OPERATIONS_RESULT,
        TRANSIENT_STRING,
    ];
    /// The two that arrive bare.
    pub const BARE: [u32; 2] = [REMOVE_OBJECT, SET_STACK_SIZE];

    /// All eleven.
    pub const ALL: [u32; 11] = [
        SERVER_SAYS_CONTAIN_ID,
        WIELD_OBJECT,
        REMOVE_OBJECT,
        CLOSE_GROUND_CONTAINER,
        SERVER_SAVE_FAILED,
        VIEW_CONTENTS,
        SET_STACK_SIZE,
        PUT_OBJECT_IN_3D,
        USE_DONE,
        SALVAGE_OPERATIONS_RESULT,
        TRANSIENT_STRING,
    ];

    pub fn is_wrapped(op: u32) -> bool {
        WRAPPED.contains(&op)
    }
    pub fn is_bare(op: u32) -> bool {
        BARE.contains(&op)
    }
}

/// The inbound `PackableList<T>` (§3.8.1): `i32 count`, then `count` × `T`. No
/// terminator, no alignment.
///
/// **The count is signed and a non-positive count is an empty list, not an error.**
/// It is kept verbatim so a re-encode reproduces the bytes: a `-1` list must come back
/// out as `-1`, not as `0`.
#[derive(Debug, Clone, PartialEq)]
pub struct PackableList<T> {
    pub count: i32,
    pub items: Vec<T>,
}

impl<T> PackableList<T> {
    fn read(
        r: &mut Reader<'_>,
        mut item: impl FnMut(&mut Reader<'_>) -> Result<T, CodecError>,
    ) -> Result<PackableList<T>, CodecError> {
        let count = r.i32()?;
        let n = count.max(0) as usize;
        let mut items = Vec::with_capacity(n.min(1024));
        for _ in 0..n {
            items.push(item(r)?);
        }
        Ok(PackableList { count, items })
    }

    fn write(&self, w: &mut Writer, mut item: impl FnMut(&mut Writer, &T)) {
        w.i32(self.count);
        for it in &self.items {
            item(w, it);
        }
    }

    pub fn len(&self) -> usize {
        self.items.len()
    }
    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }
}

/// `{u32 iid, u32 container_properties}` — 8 bytes (`types/enums.md` §5.4). The word
/// routes the entry: zero files it into `_itemsList`, anything else into
/// `_containersList`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ContentProfile {
    pub iid: u32,
    pub container_properties: u32,
}

/// `{u32 material, f64 workmanship, i32 units}` — **16 bytes**, and the `f64` sits at
/// offset 4, so the struct is *not* 8-aligned inside its list (§3.8.1).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SalvageResult {
    pub material: u32,
    pub workmanship: f64,
    pub units: i32,
}

/// One decoded item answer (§3.8.1's table).
#[derive(Debug, Clone, PartialEq)]
pub enum ItemAnswer {
    /// `0x0022` — **taken**: the item is now in `container` at slot `placement`.
    /// Field order per §3.8.5, which closes `types/enums.md` §6's open question.
    ServerSaysContainId {
        item: u32,
        container: u32,
        placement: u32,
        /// The `ContentProfile` word: zero → `_itemsList`, else `_containersList`.
        container_properties: u32,
    },
    /// `0x0023` — **taken**: the item is now wielded by the player at `location`
    /// (an `INVENTORY_LOC` mask).
    WieldObject { item: u32, location: u32 },
    /// `0x0024` (**bare**) — **taken**: the object is gone. Destructive and
    /// **recursive** — its contents go with it (§3.8.3).
    RemoveObject { object: u32 },
    /// `0x0052` — the server closed the ground container the client had open.
    CloseGroundContainer { container: u32 },
    /// `0x00A0` — **refused**, with a `reason`. The `object` is advisory: when a
    /// request is pending the client substitutes `prevRequestObjectID` for it
    /// (§3.8.4), which is why this works as the universal refusal.
    ServerSaveFailed { object: u32, reason: u32 },
    /// `0x0196` — the container's contents. **A replacement, not a delta**, and an
    /// empty list legitimately means "empty" (§3.8.3).
    ViewContents {
        container: u32,
        contents: PackableList<ContentProfile>,
    },
    /// `0x0197` (**bare**, 13 bytes, unaligned) — the stack's size and value changed.
    /// Applied only when `stack_size <= _maxStackSize` and the `sequence` byte is
    /// accepted; otherwise dropped, and the gate is *not* cleared (§3.8.3).
    SetStackSize {
        sequence: u8,
        object: u32,
        stack_size: u32,
        value: u32,
    },
    /// `0x019A` — **taken**: the item is on the ground.
    PutObjectIn3D { object: u32 },
    /// `0x01C7` — the `Use`/`UseWithTarget` pair is finished. `result == 0` is
    /// success; anything else is why it failed. Does **not** touch the send gate.
    UseDone { result: u32 },
    /// `0x02B4` — what a salvage produced. The *inventory* effects ride
    /// `0x0024`/`0x0197`, not this.
    SalvageOperationsResult {
        /// A `Skill` id (`types/enums.md` §3).
        skill: u32,
        not_salvagable: PackableList<u32>,
        results: PackableList<SalvageResult>,
        aug_bonus: i32,
    },
    /// `0x02EB` — the one-line message the server wants shown. Frequently the only
    /// human-readable half of a refusal.
    TransientString { text: PString },
}

impl ItemAnswer {
    pub fn opcode(&self) -> u32 {
        use opcode as o;
        match self {
            ItemAnswer::ServerSaysContainId { .. } => o::SERVER_SAYS_CONTAIN_ID,
            ItemAnswer::WieldObject { .. } => o::WIELD_OBJECT,
            ItemAnswer::RemoveObject { .. } => o::REMOVE_OBJECT,
            ItemAnswer::CloseGroundContainer { .. } => o::CLOSE_GROUND_CONTAINER,
            ItemAnswer::ServerSaveFailed { .. } => o::SERVER_SAVE_FAILED,
            ItemAnswer::ViewContents { .. } => o::VIEW_CONTENTS,
            ItemAnswer::SetStackSize { .. } => o::SET_STACK_SIZE,
            ItemAnswer::PutObjectIn3D { .. } => o::PUT_OBJECT_IN_3D,
            ItemAnswer::UseDone { .. } => o::USE_DONE,
            ItemAnswer::SalvageOperationsResult { .. } => o::SALVAGE_OPERATIONS_RESULT,
            ItemAnswer::TransientString { .. } => o::TRANSIENT_STRING,
        }
    }

    pub fn name(&self) -> &'static str {
        match self {
            ItemAnswer::ServerSaysContainId { .. } => "ServerSaysContainId",
            ItemAnswer::WieldObject { .. } => "WieldObject",
            ItemAnswer::RemoveObject { .. } => "RemoveObject",
            ItemAnswer::CloseGroundContainer { .. } => "CloseGroundContainer",
            ItemAnswer::ServerSaveFailed { .. } => "ServerSaveFailed",
            ItemAnswer::ViewContents { .. } => "ViewContents",
            ItemAnswer::SetStackSize { .. } => "SetStackSize",
            ItemAnswer::PutObjectIn3D { .. } => "PutObjectIn3D",
            ItemAnswer::UseDone { .. } => "UseDone",
            ItemAnswer::SalvageOperationsResult { .. } => "SalvageOperationsResult",
            ItemAnswer::TransientString { .. } => "TransientString",
        }
    }

    /// The object this answer is **about** — what §3.8.4 clears the send gate for.
    /// `None` for the three that arm and clear nothing (`0x01C7`, `0x02B4`, `0x02EB`)
    /// and for `0x00A0`, whose wire id is advisory and whose real target is whatever
    /// is pending.
    pub fn clears_for(&self) -> Option<u32> {
        match self {
            ItemAnswer::ServerSaysContainId { item, .. } => Some(*item),
            ItemAnswer::WieldObject { item, .. } => Some(*item),
            ItemAnswer::RemoveObject { object } => Some(*object),
            ItemAnswer::PutObjectIn3D { object } => Some(*object),
            ItemAnswer::SetStackSize { object, .. } => Some(*object),
            ItemAnswer::CloseGroundContainer { container } => Some(*container),
            ItemAnswer::ViewContents { container, .. } => Some(*container),
            // §3.8.4 point 3: the refusal clears whatever is pending, whatever id it
            // names — so it is deliberately not answered here.
            ItemAnswer::ServerSaveFailed { .. } => None,
            ItemAnswer::UseDone { .. }
            | ItemAnswer::SalvageOperationsResult { .. }
            | ItemAnswer::TransientString { .. } => None,
        }
    }

    fn read(op: u32, r: &mut Reader<'_>) -> Result<ItemAnswer, CodecError> {
        Ok(match op {
            opcode::SERVER_SAYS_CONTAIN_ID => ItemAnswer::ServerSaysContainId {
                item: r.u32()?,
                container: r.u32()?,
                placement: r.u32()?,
                container_properties: r.u32()?,
            },
            opcode::WIELD_OBJECT => ItemAnswer::WieldObject {
                item: r.u32()?,
                location: r.u32()?,
            },
            opcode::REMOVE_OBJECT => ItemAnswer::RemoveObject { object: r.u32()? },
            opcode::CLOSE_GROUND_CONTAINER => ItemAnswer::CloseGroundContainer {
                container: r.u32()?,
            },
            opcode::SERVER_SAVE_FAILED => ItemAnswer::ServerSaveFailed {
                object: r.u32()?,
                reason: r.u32()?,
            },
            opcode::VIEW_CONTENTS => ItemAnswer::ViewContents {
                container: r.u32()?,
                contents: PackableList::read(r, |r| {
                    Ok(ContentProfile {
                        iid: r.u32()?,
                        container_properties: r.u32()?,
                    })
                })?,
            },
            // Unaligned by design: a byte, then three `u32`s at offsets 1/5/9.
            opcode::SET_STACK_SIZE => ItemAnswer::SetStackSize {
                sequence: r.u8()?,
                object: r.u32()?,
                stack_size: r.u32()?,
                value: r.u32()?,
            },
            opcode::PUT_OBJECT_IN_3D => ItemAnswer::PutObjectIn3D { object: r.u32()? },
            opcode::USE_DONE => ItemAnswer::UseDone { result: r.u32()? },
            opcode::SALVAGE_OPERATIONS_RESULT => ItemAnswer::SalvageOperationsResult {
                skill: r.u32()?,
                not_salvagable: PackableList::read(r, |r| r.u32())?,
                results: PackableList::read(r, |r| {
                    Ok(SalvageResult {
                        material: r.u32()?,
                        workmanship: r.f64()?,
                        units: r.i32()?,
                    })
                })?,
                aug_bonus: r.i32()?,
            },
            opcode::TRANSIENT_STRING => ItemAnswer::TransientString { text: r.pstring()? },
            _ => return Err(CodecError::UnknownObjectOpcode { opcode: op }),
        })
    }

    fn write(&self, w: &mut Writer) {
        match self {
            ItemAnswer::ServerSaysContainId {
                item,
                container,
                placement,
                container_properties,
            } => {
                w.u32(*item);
                w.u32(*container);
                w.u32(*placement);
                w.u32(*container_properties);
            }
            ItemAnswer::WieldObject { item, location } => {
                w.u32(*item);
                w.u32(*location);
            }
            ItemAnswer::RemoveObject { object } | ItemAnswer::PutObjectIn3D { object } => {
                w.u32(*object)
            }
            ItemAnswer::CloseGroundContainer { container } => w.u32(*container),
            ItemAnswer::ServerSaveFailed { object, reason } => {
                w.u32(*object);
                w.u32(*reason);
            }
            ItemAnswer::ViewContents {
                container,
                contents,
            } => {
                w.u32(*container);
                contents.write(w, |w, c| {
                    w.u32(c.iid);
                    w.u32(c.container_properties);
                });
            }
            ItemAnswer::SetStackSize {
                sequence,
                object,
                stack_size,
                value,
            } => {
                w.u8(*sequence);
                w.u32(*object);
                w.u32(*stack_size);
                w.u32(*value);
            }
            ItemAnswer::UseDone { result } => w.u32(*result),
            ItemAnswer::SalvageOperationsResult {
                skill,
                not_salvagable,
                results,
                aug_bonus,
            } => {
                w.u32(*skill);
                not_salvagable.write(w, |w, id| w.u32(*id));
                results.write(w, |w, s| {
                    w.u32(s.material);
                    w.f64(s.workmanship);
                    w.i32(s.units);
                });
                w.i32(*aug_bonus);
            }
            ItemAnswer::TransientString { text } => w.pstring(text),
        }
    }
}

/// One answer as it arrived: the wrapper it wore, and the answer itself.
#[derive(Debug, Clone, PartialEq)]
pub struct AnswerMessage {
    /// `Some((iid, sequence))` for the nine wrapped in a `WOrderHdr`; `None` for the
    /// two bare ones (§3.8.1). Kept verbatim so a re-encode is byte-exact.
    pub header: Option<(u32, u32)>,
    pub answer: ItemAnswer,
}

impl AnswerMessage {
    /// Decode one complete reassembled queue-9 blob.
    ///
    /// `None` means "not one of the eleven" — the caller's other q9 decoders get it.
    /// Recognition is by wrapper **then** opcode for the nine, and by the leading
    /// `u32` for the two bare ones; nothing is ever read from a guessed offset.
    pub fn decode(blob: &[u8]) -> Option<Result<AnswerMessage, CodecError>> {
        let (mut r, header) =
            crate::inbound::event_preamble(blob, opcode::is_wrapped, opcode::is_bare)?;
        let op = match r.u32() {
            Ok(v) => v,
            Err(e) => return Some(Err(e)),
        };
        let answer = match ItemAnswer::read(op, &mut r) {
            Ok(a) => a,
            Err(e) => return Some(Err(e)),
        };
        // Exact consumption is the layout check: a short read is `Truncated`, a long
        // one `TrailingBytes`.
        if let Err(e) = r.finish() {
            return Some(Err(e));
        }
        Some(Ok(AnswerMessage { header, answer }))
    }

    /// The mirror of [`AnswerMessage::decode`] — captured bytes come back exactly.
    pub fn encode(&self) -> Vec<u8> {
        let mut w = Writer::new();
        if let Some((iid, seq)) = self.header {
            w.u32(GAME_EVENT_MAGIC);
            w.u32(iid);
            w.u32(seq);
        }
        w.u32(self.answer.opcode());
        self.answer.write(&mut w);
        w.into_inner()
    }

    /// Does this opcode's wrapper class match what §3.8.1 states? A wrapped opcode
    /// arriving bare (or the reverse) is a wire fact worth failing on, not a shrug.
    pub fn wrapper_is_correct(&self) -> bool {
        let op = self.answer.opcode();
        self.header.is_some() == opcode::is_wrapped(op)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn roundtrip(m: AnswerMessage) -> Vec<u8> {
        let bytes = m.encode();
        let back = AnswerMessage::decode(&bytes).expect("recognised").unwrap();
        assert_eq!(back, m);
        assert_eq!(back.encode(), bytes, "re-encode not byte-identical");
        assert!(back.wrapper_is_correct());
        bytes
    }

    fn wrapped(answer: ItemAnswer) -> AnswerMessage {
        AnswerMessage {
            header: Some((0x5000_0001, 7)),
            answer,
        }
    }
    fn bare(answer: ItemAnswer) -> AnswerMessage {
        AnswerMessage {
            header: None,
            answer,
        }
    }

    #[test]
    fn every_fixed_answer_roundtrips_at_its_specced_size() {
        // §3.8.1's payload column; blob = wrapper(12 if wrapped) + opcode(4) + payload.
        let cases: [(AnswerMessage, usize); 8] = [
            (
                wrapped(ItemAnswer::ServerSaysContainId {
                    item: 0x8000_0001,
                    container: 0x5000_0001,
                    placement: 3,
                    container_properties: 0,
                }),
                16 + 16,
            ),
            (
                wrapped(ItemAnswer::WieldObject {
                    item: 0x8000_0002,
                    location: 0x0010_0000,
                }),
                16 + 8,
            ),
            (
                bare(ItemAnswer::RemoveObject {
                    object: 0x8000_0003,
                }),
                4 + 4,
            ),
            (
                wrapped(ItemAnswer::CloseGroundContainer {
                    container: 0x8000_0004,
                }),
                16 + 4,
            ),
            (
                wrapped(ItemAnswer::ServerSaveFailed {
                    object: 0x8000_0005,
                    reason: 0x1D,
                }),
                16 + 8,
            ),
            (
                bare(ItemAnswer::SetStackSize {
                    sequence: 200,
                    object: 0x8000_0006,
                    stack_size: 49,
                    value: 1000,
                }),
                4 + 13,
            ),
            (
                wrapped(ItemAnswer::PutObjectIn3D {
                    object: 0x8000_0007,
                }),
                16 + 4,
            ),
            (wrapped(ItemAnswer::UseDone { result: 0 }), 16 + 4),
        ];
        for (m, size) in cases {
            let bytes = roundtrip(m.clone());
            assert_eq!(bytes.len(), size, "{:?}", m.answer.name());
        }
    }

    #[test]
    fn set_stack_size_is_thirteen_bytes_and_unaligned() {
        // §3.8.1: the single trap that a 4-aligned reader gets wrong every time.
        let bytes = roundtrip(bare(ItemAnswer::SetStackSize {
            sequence: 0xAB,
            object: 0x8000_0001,
            stack_size: 7,
            value: 42,
        }));
        assert_eq!(bytes.len(), 17); // opcode + 13, never 18
        assert_eq!(bytes[4], 0xAB);
        // The object starts at blob offset 5 — one past a byte, not four.
        assert_eq!(
            u32::from_le_bytes(bytes[5..9].try_into().unwrap()),
            0x8000_0001
        );
    }

    #[test]
    fn the_two_bare_opcodes_are_not_wrapped() {
        // A `WOrderHdr` in front of `0x0024` is not a RemoveObject — nothing in the
        // wrapped set has that opcode, so it must not be recognised at all.
        let mut w = Writer::new();
        w.u32(GAME_EVENT_MAGIC);
        w.u32(0);
        w.u32(0);
        w.u32(opcode::REMOVE_OBJECT);
        w.u32(0x8000_0001);
        assert!(AnswerMessage::decode(&w.into_inner()).is_none());
    }

    #[test]
    fn view_contents_replaces_and_an_empty_list_is_legal() {
        // §3.8.3: an empty list means "the container is empty", not a short message.
        let bytes = roundtrip(wrapped(ItemAnswer::ViewContents {
            container: 0x8000_0001,
            contents: PackableList {
                count: 0,
                items: vec![],
            },
        }));
        assert_eq!(bytes.len(), 16 + 8);
        // …and 46 entries is the corpus' widest.
        let big = wrapped(ItemAnswer::ViewContents {
            container: 0x8000_0001,
            contents: PackableList {
                count: 46,
                items: (0..46)
                    .map(|i| ContentProfile {
                        iid: 0x8000_1000 + i,
                        container_properties: i % 3,
                    })
                    .collect(),
            },
        });
        assert_eq!(roundtrip(big).len(), 16 + 376);
    }

    #[test]
    fn a_negative_list_count_is_an_empty_list_and_survives_re_encode() {
        // §3.8.1: the unpack loop is `for (i = 0; i < count; i++)`, so a non-positive
        // count is empty rather than an error — and the raw count must come back out.
        let mut w = Writer::new();
        w.u32(GAME_EVENT_MAGIC);
        w.u32(0);
        w.u32(0);
        w.u32(opcode::VIEW_CONTENTS);
        w.u32(0x8000_0001);
        w.i32(-1);
        let blob = w.into_inner();
        let m = AnswerMessage::decode(&blob).unwrap().unwrap();
        match &m.answer {
            ItemAnswer::ViewContents { contents, .. } => {
                assert_eq!(contents.count, -1);
                assert!(contents.is_empty());
            }
            other => panic!("{other:?}"),
        }
        assert_eq!(m.encode(), blob);
    }

    #[test]
    fn salvage_result_is_sixteen_bytes_with_an_unaligned_f64() {
        let sizes = [(0, 0, 16), (1, 0, 20), (2, 0, 24), (0, 1, 32), (1, 1, 36)];
        for (a, b, payload) in sizes {
            let m = wrapped(ItemAnswer::SalvageOperationsResult {
                skill: 41,
                not_salvagable: PackableList {
                    count: a,
                    items: (0..a as u32).map(|i| 0x8000_0001 + i).collect(),
                },
                results: PackableList {
                    count: b,
                    items: (0..b)
                        .map(|_| SalvageResult {
                            material: 60,
                            workmanship: 5.25,
                            units: 100,
                        })
                        .collect(),
                },
                aug_bonus: 0,
            });
            assert_eq!(
                roundtrip(m).len(),
                16 + payload,
                "{a} not-salvagable, {b} results"
            );
        }
    }

    #[test]
    fn transient_string_pads_relative_to_the_blob_base() {
        // The pstring pad is base-relative, and the base here is 16 bytes in — so a
        // decoder handed a mid-message slice would misplace it. Round-tripping the
        // whole blob is what proves the base is right.
        for text in ["", "You cannot pick that up.", "abc"] {
            let m = wrapped(ItemAnswer::TransientString {
                text: PString::new(text),
            });
            let bytes = roundtrip(m);
            assert_eq!(bytes.len() % 4, 0);
        }
    }

    #[test]
    fn trailing_or_short_payloads_are_errors() {
        let mut good = wrapped(ItemAnswer::WieldObject {
            item: 1,
            location: 2,
        })
        .encode();
        good.extend_from_slice(&[0, 0, 0, 0]);
        assert_eq!(
            AnswerMessage::decode(&good).unwrap(),
            Err(CodecError::TrailingBytes { n: 4 })
        );
        let short = &wrapped(ItemAnswer::WieldObject {
            item: 1,
            location: 2,
        })
        .encode()[..20];
        assert!(matches!(
            AnswerMessage::decode(short).unwrap(),
            Err(CodecError::Truncated { .. })
        ));
    }

    #[test]
    fn unrelated_blobs_are_not_claimed() {
        // A q9 message that is not one of the eleven, and an outbound GameAction.
        let mut w = Writer::new();
        w.u32(0xF658); // CharacterSet
        assert!(AnswerMessage::decode(&w.into_inner()).is_none());
        let mut w = Writer::new();
        w.u32(0xF7B1);
        w.u32(1);
        w.u32(0x0022);
        assert!(AnswerMessage::decode(&w.into_inner()).is_none());
    }

    #[test]
    fn clears_for_names_the_object_the_gate_waits_on() {
        assert_eq!(
            ItemAnswer::ServerSaysContainId {
                item: 7,
                container: 9,
                placement: 0,
                container_properties: 0
            }
            .clears_for(),
            Some(7)
        );
        // §3.8.4 point 3: the refusal's wire id is advisory.
        assert_eq!(
            ItemAnswer::ServerSaveFailed {
                object: 7,
                reason: 0x1D
            }
            .clears_for(),
            None
        );
        // §3.8.4 point 1: a Use never armed the gate, so nothing clears it.
        assert_eq!(ItemAnswer::UseDone { result: 0 }.clears_for(), None);
    }
}

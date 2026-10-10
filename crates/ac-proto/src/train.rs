//! The advancement actions — `specs/net/messages-outbound.md` §3.11 (`CM_Train`).
//!
//! `CM_Train` exports exactly **five** functions and **four** of them are `Event_*`
//! senders; all four are ordinary `0xF7B1` GameActions in the §3.1 frame on queue 3,
//! walking the *same six-call send path* §3.8's twelve `CM_Inventory`, §3.9's five
//! `CM_Combat` and §3.10's three `CM_Magic` senders walk, so the wrapper is
//! [`crate::outbound::GameAction`]'s and nothing here changes it. Every payload is
//! **exactly two `u32`s**, so §3.3's `ALIGN_PTR` is a no-op and **all four messages
//! are 20 bytes** — pinned from the allocation immediate (§6I `[A3]`), which is what
//! proves there is no third field.
//!
//! ## The one thing to get right in this band is that the client's own names are wrong
//!
//! The four symbols are `Event_TrainAttribute`, `Event_TrainAttribute2nd`,
//! `Event_TrainSkill` and `Event_TrainSkillAdvancementClass`, and **every one of them
//! is off by one against what it does**: the first three are *raises* (spend XP on one
//! more rank) and the actual *train this skill* request is the fourth, whose name says
//! "AdvancementClass" and whose payload contains no advancement class at all. Worst of
//! all, `CM_Train::Event_TrainSkill` is the XP **raise**, so "TrainSkill" names two
//! different opcodes depending on which side of the wire you read it from. This module
//! names each variant by **what it does** and carries the client symbol in
//! [`TrainAction::client_symbol`].
//!
//! ## What a codec that copies the obvious shape gets wrong
//!
//! - **The id comes first, and the wire cannot prove it.** Both fields are `u32`, so a
//!   byte-exact round trip is satisfied with the names swapped. §6I `[A5]` settles it
//!   out of the callers' own bytes in both builds: every raise entry point pushes the
//!   cost getter's result **first** and the stat id **last**, and cdecl pushes right to
//!   left, so parameter 1 — payload word 0 — is the id. A transposing client passes
//!   every round-trip test and asks the server to spend a stat id's worth of XP on
//!   experience-point number 6. `advance-action` says so too; the pin is the unit test
//!   at the bottom of this file.
//! - **`amount` is a client-computed cost, not a rank count** (§3.11.3). The client
//!   prices the rank out of `XP_TABLE` and puts the *number of experience points* on
//!   the wire; the server re-adjudicates it. `ac_character::advance` is where that
//!   pricing lives — this module carries whatever number it was handed.
//! - **The ×10 button is one message with a ten-rank amount**, not ten messages. There
//!   is no repeat count and no second opcode (§6I `[A8]`: two call sites per raise
//!   opcode, the ×1 entry point and the ×10 one).
//! - **`0x0047`'s second word is skill CREDITS, not experience.** The same virtual
//!   (`gmSkillUI::GetCostToRaise`) fills word 1 of `0x0046` and `0x0047` and returns a
//!   different currency on each — `SkillBase::_trained_cost` below `2 Trained`, an XP
//!   delta at or above it. Nothing on the wire distinguishes them; only the opcode
//!   does. The corpus settles it: `0x0047`'s word 1 takes seven values (2, 4, 6, 8,
//!   10, 12, 16) against `0x0046`'s range to 2.37 billion, and all 32 distinct
//!   `(skill, value)` pairs equal that skill's DAT `_trained_cost` (`enums.md` §8.2).
//! - **A vital raise names the MAXIMUM.** `0x0044`'s id is an `Attribute_2nd` id and
//!   only the **odd** ones — 1 `Maximum Health`, 3 `Maximum Stamina`, 5 `Maximum Mana`
//!   — ever ride it, 2,061 of 2,061. A client that sends the current (even) id has
//!   asked to buy ranks of a quantity that has no ranks.
//! - **There is no `SkillAdvancementClass` on the wire**, so a *specialize* request
//!   cannot be expressed: this client's only transition is untrained → trained, and
//!   specialization is a character-generation affair (`enums.md` §8.2 finding 2).
//!
//! ## The send gate is three-quarters of the band (§3.11.7)
//!
//! `gmStatManagementUI::m_bAwaitingRaise` blocks a second **raise** until the server's
//! quality update for the first one lands — and **`0x0047` sits outside it**. The gate
//! itself is `ac_character::advance::RaiseGate`, not this module's; what belongs here
//! is [`TrainAction::is_gated`], which says which side of it each opcode falls.
//!
//! Layouts are CONFIRMED on both builds and byte-exact over the retail corpus
//! (`cargo xtask parity advance-action`).

use crate::wire::{CodecError, Reader, Writer};

/// The four `CM_Train::Event_*` opcodes (§3.11.1). The class's fifth function,
/// `SendNotice_SkillAdvancementClassChanged`, **sends nothing** — it is a local
/// broadcast on the client's UI notice bus, the same trap §3.10 records for
/// `CM_Magic`'s sixteen `SendNotice_*`.
pub mod opcode {
    /// `{u32 vital, u32 amount}` — the vital's **maximum**, an odd `Attribute_2nd` id.
    pub const RAISE_VITAL: u32 = 0x0044;
    /// `{u32 attribute, u32 amount}` — a primary attribute id, 1–6.
    pub const RAISE_ATTRIBUTE: u32 = 0x0045;
    /// `{u32 skill, u32 amount}` — a `SKILL_TABLE 0x0E000004` key; `amount` is XP.
    pub const RAISE_SKILL: u32 = 0x0046;
    /// `{u32 skill, u32 credits}` — the same key; word 1 is **skill credits**.
    pub const TRAIN_SKILL: u32 = 0x0047;

    /// All four in opcode order — the recognition set the parity check filters on,
    /// *after* the `0xF7B1` wrapper and never from a raw offset.
    pub const ALL: [u32; 4] = [RAISE_VITAL, RAISE_ATTRIBUTE, RAISE_SKILL, TRAIN_SKILL];

    /// The three that spend **experience** and sit behind §3.11.7's send gate.
    /// `TRAIN_SKILL` is in neither set: it spends credits and is ungated.
    pub const RAISES: [u32; 3] = [RAISE_VITAL, RAISE_ATTRIBUTE, RAISE_SKILL];
}

/// The whole blob size §3.11.1 pins from every sender's allocation immediate:
/// `OrderHdr(8) + opcode(4) + 2 words` — **20 for all four, and nothing else**.
pub const BLOB_LEN: usize = 20;

/// One `CM_Train` action payload (§3.11.1's table).
///
/// Named by **what each does**, not by the client symbol — see the module docs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrainAction {
    /// `0x0044` — spend `amount` experience on the vital whose **maximum** `vital`
    /// names. Only the odd `Attribute_2nd` ids 1 / 3 / 5 are legal here
    /// (`types/character.md` §3.3); the even ids are the *current* values and have no
    /// ranks to buy.
    RaiseVital { vital: u32, amount: u32 },
    /// `0x0045` — spend `amount` experience on primary attribute `attribute`, 1–6.
    RaiseAttribute { attribute: u32, amount: u32 },
    /// `0x0046` — spend `amount` experience on skill `skill`. The client prices this
    /// off `XP_TABLE`'s trained or specialized curve, chosen by the skill's own
    /// `_sac`; a skill that is neither has no curve and no cost (`enums.md` §8.2).
    RaiseSkill { skill: u32, amount: u32 },
    /// `0x0047` — train `skill`, paying `credits` **skill credits**. Not experience,
    /// despite sharing an offset and a getter with [`TrainAction::RaiseSkill`].
    TrainSkill { skill: u32, credits: u32 },
}

impl TrainAction {
    pub fn opcode(&self) -> u32 {
        use self::opcode as o;
        match self {
            TrainAction::RaiseVital { .. } => o::RAISE_VITAL,
            TrainAction::RaiseAttribute { .. } => o::RAISE_ATTRIBUTE,
            TrainAction::RaiseSkill { .. } => o::RAISE_SKILL,
            TrainAction::TrainSkill { .. } => o::TRAIN_SKILL,
        }
    }

    /// What the action does — §3.11.1's `Name` column, and ACE's names, which are the
    /// accurate ones.
    pub fn name(&self) -> &'static str {
        match self {
            TrainAction::RaiseVital { .. } => "RaiseVital",
            TrainAction::RaiseAttribute { .. } => "RaiseAttribute",
            TrainAction::RaiseSkill { .. } => "RaiseSkill",
            TrainAction::TrainSkill { .. } => "TrainSkill",
        }
    }

    /// The **client's own symbol**, which is wrong for all four (§3.11). Carried so a
    /// log line can be matched against a decompiler window without the reader having
    /// to remember the off-by-one.
    pub fn client_symbol(&self) -> &'static str {
        match self {
            TrainAction::RaiseVital { .. } => "CM_Train::Event_TrainAttribute2nd",
            TrainAction::RaiseAttribute { .. } => "CM_Train::Event_TrainAttribute",
            TrainAction::RaiseSkill { .. } => "CM_Train::Event_TrainSkill",
            TrainAction::TrainSkill { .. } => "CM_Train::Event_TrainSkillAdvancementClass",
        }
    }

    /// Always [`BLOB_LEN`]. Kept as a method for the same reason the other action
    /// families keep one: the parity check compares it against the captured length,
    /// so a future variant with a different size cannot slip through.
    pub fn blob_len(&self) -> usize {
        BLOB_LEN
    }

    /// Payload word 0 — the stat this action names.
    pub fn id(&self) -> u32 {
        match *self {
            TrainAction::RaiseVital { vital: id, .. }
            | TrainAction::RaiseAttribute { attribute: id, .. }
            | TrainAction::RaiseSkill { skill: id, .. }
            | TrainAction::TrainSkill { skill: id, .. } => id,
        }
    }

    /// Payload word 1 — **experience** on the three raises, **skill credits** on
    /// `TrainSkill` (§3.11.4). The unit is a property of the opcode, which is exactly
    /// why this accessor is not called `experience`.
    pub fn amount(&self) -> u32 {
        match *self {
            TrainAction::RaiseVital { amount, .. }
            | TrainAction::RaiseAttribute { amount, .. }
            | TrainAction::RaiseSkill { amount, .. }
            | TrainAction::TrainSkill {
                credits: amount, ..
            } => amount,
        }
    }

    /// Does §3.11.7's `m_bAwaitingRaise` gate cover this action? **True for the three
    /// raises, false for `TrainSkill`** — §6I `[A7]` asserts the *absence* of any set
    /// or test in `gmSkillUI::TrainSkill` and `TrainSkillDialogCallback`, which is the
    /// falsifiable form of "`0x0047` is ungated".
    ///
    /// A re-implementation that builds one gate for the whole band will be wrong about
    /// `0x0047`, and one that builds none will send raises retail could not.
    pub fn is_gated(&self) -> bool {
        opcode::RAISES.contains(&self.opcode())
    }

    /// §3.11.2's and §6I `[C]`'s laws as one predicate: **no zero id and no zero
    /// amount on any of the four**, `RaiseAttribute` names only 1–6, and `RaiseVital`
    /// names only the **odd** `Attribute_2nd` ids 1 / 3 / 5.
    ///
    /// Like `is_legal` in [`crate::magic`], this is asked *of* a decoded message
    /// rather than enforced *by* the decoder — a decoder that threw would fail on a
    /// capture instead of reporting it.
    pub fn is_legal(&self) -> bool {
        if self.id() == 0 || self.amount() == 0 {
            return false;
        }
        match *self {
            // The odd ids are the maxima; a vital raise buys ranks of a maximum.
            TrainAction::RaiseVital { vital, .. } => (1..=6).contains(&vital) && vital % 2 == 1,
            TrainAction::RaiseAttribute { attribute, .. } => (1..=6).contains(&attribute),
            TrainAction::RaiseSkill { .. } | TrainAction::TrainSkill { .. } => true,
        }
    }

    /// Decode the payload for `opcode` from a cursor already sitting at blob offset
    /// 0x0C. `None` means `opcode` is not one of the four.
    ///
    /// **The id is read first on all four** — §6I `[A5]`, the one claim a byte-exact
    /// round trip is blind to.
    pub fn read(opcode: u32, r: &mut Reader<'_>) -> Option<Result<TrainAction, CodecError>> {
        use self::opcode as o;
        let mut go = || -> Result<Option<TrainAction>, CodecError> {
            Ok(Some(match opcode {
                o::RAISE_VITAL => TrainAction::RaiseVital {
                    vital: r.u32()?,
                    amount: r.u32()?,
                },
                o::RAISE_ATTRIBUTE => TrainAction::RaiseAttribute {
                    attribute: r.u32()?,
                    amount: r.u32()?,
                },
                o::RAISE_SKILL => TrainAction::RaiseSkill {
                    skill: r.u32()?,
                    amount: r.u32()?,
                },
                o::TRAIN_SKILL => TrainAction::TrainSkill {
                    skill: r.u32()?,
                    credits: r.u32()?,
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
        w.u32(self.id());
        w.u32(self.amount());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::outbound::{ActionPayload, GameAction};

    fn roundtrip(a: TrainAction) -> Vec<u8> {
        let action = GameAction {
            sequence: 7,
            payload: ActionPayload::Train(a),
        };
        let bytes = action.encode().unwrap();
        assert_eq!(bytes.len(), a.blob_len(), "{a:?}: blob_len disagrees");
        assert_eq!(&bytes[0..4], &0xF7B1u32.to_le_bytes());
        assert_eq!(
            u32::from_le_bytes(bytes[8..12].try_into().unwrap()),
            a.opcode()
        );
        let back = GameAction::decode(&bytes).unwrap();
        assert_eq!(back.payload, ActionPayload::Train(a));
        assert_eq!(
            back.encode().unwrap(),
            bytes,
            "re-encode not byte-identical"
        );
        bytes
    }

    /// §3.11.1: all four are 20 bytes, which is what the allocation immediate proves
    /// and what "there is no `SkillAdvancementClass` on the wire" means concretely.
    #[test]
    fn all_four_senders_are_twenty_bytes() {
        for a in [
            TrainAction::RaiseVital {
                vital: 1,
                amount: 2_051,
            },
            TrainAction::RaiseAttribute {
                attribute: 2,
                amount: 7_684,
            },
            TrainAction::RaiseSkill {
                skill: 45,
                amount: 2_369_800_980,
            },
            TrainAction::TrainSkill {
                skill: 40,
                credits: 6,
            },
        ] {
            assert_eq!(roundtrip(a).len(), 20, "{a:?}");
        }
    }

    /// §6I `[A5]`: the claim the wire cannot make. Both words are `u32`, so a
    /// transposed codec round-trips perfectly and spends a stat id's worth of XP on
    /// experience-point number 6. Pin the two words at their spec offsets.
    #[test]
    fn payload_word_0_is_the_id_and_word_1_is_the_amount() {
        let bytes = roundtrip(TrainAction::RaiseSkill {
            skill: 45,
            amount: 12_345,
        });
        assert_eq!(&bytes[12..16], &45u32.to_le_bytes(), "word 0 is the id");
        assert_eq!(
            &bytes[16..20],
            &12_345u32.to_le_bytes(),
            "word 1 is the amount"
        );
        // …and on the train, where word 1 is a different currency at the same offset.
        let bytes = roundtrip(TrainAction::TrainSkill {
            skill: 40,
            credits: 6,
        });
        assert_eq!(&bytes[12..16], &40u32.to_le_bytes());
        assert_eq!(&bytes[16..20], &6u32.to_le_bytes());
    }

    /// §3.11.7: the gate covers the three raises and **not** `0x0047`. A client with
    /// one gate for the whole band is wrong about the train.
    #[test]
    fn the_send_gate_covers_the_raises_and_not_the_train() {
        assert!(TrainAction::RaiseVital {
            vital: 1,
            amount: 1
        }
        .is_gated());
        assert!(TrainAction::RaiseAttribute {
            attribute: 1,
            amount: 1
        }
        .is_gated());
        assert!(TrainAction::RaiseSkill {
            skill: 1,
            amount: 1
        }
        .is_gated());
        assert!(!TrainAction::TrainSkill {
            skill: 1,
            credits: 1
        }
        .is_gated());
    }

    /// §3.11.2 / §6I `[C]`: the laws are **asked**, not enforced — the codec still
    /// decodes an illegal message so a capture carrying one is reported rather than
    /// crashing the walk.
    #[test]
    fn the_zero_and_id_laws_are_asked_not_enforced() {
        let zero_id = TrainAction::RaiseSkill {
            skill: 0,
            amount: 5,
        };
        let zero_amount = TrainAction::RaiseSkill {
            skill: 5,
            amount: 0,
        };
        // The even `Attribute_2nd` ids are the CURRENT values; buying ranks of one is
        // the mistake `character.md` §3.3 exists to prevent.
        let current_vital = TrainAction::RaiseVital {
            vital: 2,
            amount: 5,
        };
        let no_such_attribute = TrainAction::RaiseAttribute {
            attribute: 7,
            amount: 5,
        };
        for a in [zero_id, zero_amount, current_vital, no_such_attribute] {
            assert!(!a.is_legal(), "{a:?}");
            assert_eq!(roundtrip(a).len(), 20, "{a:?} still decodes");
        }
        for vital in [1u32, 3, 5] {
            assert!(TrainAction::RaiseVital { vital, amount: 5 }.is_legal());
        }
        for attribute in 1..=6u32 {
            assert!(TrainAction::RaiseAttribute {
                attribute,
                amount: 5
            }
            .is_legal());
        }
    }

    /// §3.11: the client's symbol is not the action. Recorded as a test so the
    /// mapping cannot be "tidied" into agreement.
    #[test]
    fn the_client_symbol_disagrees_with_what_the_message_does() {
        let raise = TrainAction::RaiseSkill {
            skill: 1,
            amount: 1,
        };
        let train = TrainAction::TrainSkill {
            skill: 1,
            credits: 1,
        };
        assert_eq!(raise.client_symbol(), "CM_Train::Event_TrainSkill");
        assert_eq!(raise.name(), "RaiseSkill");
        assert_eq!(
            train.client_symbol(),
            "CM_Train::Event_TrainSkillAdvancementClass"
        );
        assert_eq!(train.name(), "TrainSkill");
    }
}

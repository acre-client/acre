//! The magic actions — `specs/net/messages-outbound.md` §3.10 (`CM_Magic`).
//!
//! `CM_Magic` has exactly **three** `Event_*` senders and all three are ordinary
//! `0xF7B1` GameActions in the §3.1 frame on queue 3 — the same six-call send path
//! §3.8's twelve `CM_Inventory` and §3.9's five `CM_Combat` senders walk, so the
//! wrapper is [`crate::outbound::GameAction`]'s and nothing here changes it. Every
//! field is a `u32`, so §3.3's `ALIGN_PTR` is a no-op and each message is a fixed
//! size pinned from the sender's allocation immediate (§6H `[A3]`).
//!
//! ## The single most important thing about this band is how small it is
//!
//! The client→server half of spellcasting is **one 20-byte or 16-byte message
//! carrying a spell id and at most a target**. There is no component list, no formula,
//! no gesture id, no cast time, no mana figure and no fizzle flag on the wire — the
//! allocation immediate leaves no room for one. Everything the client knows about
//! components and gestures it reads out of the spell DAT and uses only to decide
//! *whether to send at all* (`ac-magic`'s `cast` module); it never transmits any of it.
//!
//! ## What a codec that copies the obvious shape gets wrong
//!
//! - **`0x004A` is target-then-spell, and the wire cannot prove it.** Both fields are
//!   `u32`, so a byte-exact round trip is satisfied with the names swapped. §6H `[A5]`
//!   settles it out of `FreeHandsAndCastSpell`'s own bytes in both builds: cdecl
//!   pushes right to left, so parameter 1 is the **target**, and [A1]–[A3] put
//!   parameter 1 at payload word 0. A re-implementation that transposes these two
//!   words passes every round-trip test and casts the wrong spell at the wrong thing.
//! - **`target` is never 0 on `0x004A`** — 0 of 1,426,572 captured. A zero target is
//!   *precisely* the condition that routes the cast to the untargeted sender, so
//!   `0x004A` with `target == 0` is a message the client cannot build. Contrast
//!   §3.9.6's `QueryHealth`, where `0` is the meaningful unsubscribe.
//! - **`spell_id` is never 0**, on either opcode — the UI refuses to cast with nothing
//!   selected and never reaches the sender.
//! - **`0x01A8` is used in BOTH directions with the same opcode and the same 4-byte
//!   payload.** Outbound it is the spellbook's *delete spell* confirm button; inbound
//!   it is the server saying a spell is gone ([`crate::magicevents`]). A decoder that
//!   keys on the opcode alone, without direction, will mix them — nothing else will
//!   catch it. Here the `0xF7B1` wrapper is what separates them.
//! - **Which sender is used is a property of the SPELL, not of the moment** (§3.10.3).
//!   That decision lives in `ac-magic`, not here; this module carries whichever
//!   message the send path built.
//!
//! Layouts are CONFIRMED on both builds and byte-exact over the retail corpus
//! (`cargo xtask parity magic-action`).

use crate::wire::{CodecError, Reader, Writer};
use ac_types::ObjectId;

/// The three `CM_Magic::Event_*` opcodes (§3.10.1). `CM_Magic` exports 29 functions
/// and only these three reach the network — the sixteen `SendNotice_*` and ten
/// `DispatchUI_*` are the client's local UI notice bus and send nothing.
pub mod opcode {
    /// `{u32 spell_id}` — only for spells whose *formula target type* is 0.
    pub const CAST_UNTARGETED_SPELL: u32 = 0x0048;
    /// `{u32 target, u32 spell_id}` — including every self-buff, at your own id.
    pub const CAST_TARGETED_SPELL: u32 = 0x004A;
    /// `{u32 spell_id}` — the spellbook's delete-spell confirm, **not** a cast.
    pub const REMOVE_SPELL: u32 = 0x01A8;

    /// All three in opcode order — the recognition set the parity check filters on,
    /// *after* the `0xF7B1` wrapper and never from a raw offset.
    pub const ALL: [u32; 3] = [CAST_UNTARGETED_SPELL, CAST_TARGETED_SPELL, REMOVE_SPELL];

    /// The two that cast (§3.10.3). `REMOVE_SPELL` is not part of casting.
    pub const CASTS: [u32; 2] = [CAST_UNTARGETED_SPELL, CAST_TARGETED_SPELL];
}

/// One `CM_Magic` action payload (§3.10.1's table).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MagicAction {
    /// `0x0048` — cast a spell at nothing. Reached only for spells whose formula
    /// target type is 0, or (site 2) for a self-targeted spell with no player object
    /// yet, where a zero target degrades to untargeted (§3.10.3).
    CastUntargetedSpell { spell_id: u32 },
    /// `0x004A` — cast `spell_id` at `target`. **`target` first**: §6H `[A5]`.
    ///
    /// A self-buff is one of these, at the player's **own** object id — the common
    /// case for the whole Life/Creature buff school. Sending `0x0048` for a self-buff
    /// is the default mistake and disagrees with retail on 881 of 905 spells.
    CastTargetedSpell { target: ObjectId, spell_id: u32 },
    /// `0x01A8` — drop `spell_id` from the spellbook. Its one caller is
    /// `gmSpellbookUI::DeleteSpellDialogCallback`; witnessed 4 times in the corpus,
    /// which proves the layout and says nothing about frequency.
    RemoveSpell { spell_id: u32 },
}

impl MagicAction {
    /// §3.10.3's rule, as a constructor: **a zero target routes to the untargeted
    /// sender**, which is why `0x004A` can never carry one.
    ///
    /// This is `FreeHandsAndCastSpell`'s own branch, and it is the only place a
    /// caller should decide between the two opcodes from a target — the *spell*
    /// decides everything else (`ac_magic::cast`).
    pub fn cast(target: ObjectId, spell_id: u32) -> MagicAction {
        if target.raw() == 0 {
            MagicAction::CastUntargetedSpell { spell_id }
        } else {
            MagicAction::CastTargetedSpell { target, spell_id }
        }
    }

    pub fn opcode(&self) -> u32 {
        use self::opcode as o;
        match self {
            MagicAction::CastUntargetedSpell { .. } => o::CAST_UNTARGETED_SPELL,
            MagicAction::CastTargetedSpell { .. } => o::CAST_TARGETED_SPELL,
            MagicAction::RemoveSpell { .. } => o::REMOVE_SPELL,
        }
    }

    /// The `Event_*` symbol, for logs and the parity census.
    pub fn name(&self) -> &'static str {
        match self {
            MagicAction::CastUntargetedSpell { .. } => "CastUntargetedSpell",
            MagicAction::CastTargetedSpell { .. } => "CastTargetedSpell",
            MagicAction::RemoveSpell { .. } => "RemoveSpell",
        }
    }

    /// The whole blob size §3.10.1 pins from each sender's allocation immediate:
    /// `OrderHdr(8) + opcode(4) + 4·words` — 20 / 16 / 16, and nothing else.
    pub fn blob_len(&self) -> usize {
        12 + match self {
            MagicAction::CastTargetedSpell { .. } => 8,
            MagicAction::CastUntargetedSpell { .. } | MagicAction::RemoveSpell { .. } => 4,
        }
    }

    /// The spell this action names — every one of the three carries exactly one.
    pub fn spell_id(&self) -> u32 {
        match *self {
            MagicAction::CastUntargetedSpell { spell_id }
            | MagicAction::RemoveSpell { spell_id }
            | MagicAction::CastTargetedSpell { spell_id, .. } => spell_id,
        }
    }

    /// The target, for the one opcode that has one. Never `Some(0)` on a legal
    /// message — see [`MagicAction::is_legal`].
    pub fn target(&self) -> Option<ObjectId> {
        match *self {
            MagicAction::CastTargetedSpell { target, .. } => Some(target),
            _ => None,
        }
    }

    /// Is this a cast at all? `RemoveSpell` is not (§3.10.5).
    pub fn is_cast(&self) -> bool {
        !matches!(self, MagicAction::RemoveSpell { .. })
    }

    /// §3.10.2's two laws as one predicate: **no zero spell id on any opcode, and no
    /// zero target on `0x004A`**. Both are gated by §6H `[C]` at 0 of 1,450,061.
    ///
    /// Like `power_is_legal` in [`crate::combat`], this is asked *of* a decoded
    /// message rather than enforced *by* the decoder — a decoder that threw would
    /// fail on a capture instead of reporting it.
    pub fn is_legal(&self) -> bool {
        self.spell_id() != 0 && self.target().map_or(true, |t| t.raw() != 0)
    }

    /// Decode the payload for `opcode` from a cursor already sitting at blob offset
    /// 0x0C. `None` means `opcode` is not one of the three.
    pub fn read(opcode: u32, r: &mut Reader<'_>) -> Option<Result<MagicAction, CodecError>> {
        use self::opcode as o;
        let mut go = || -> Result<Option<MagicAction>, CodecError> {
            Ok(Some(match opcode {
                o::CAST_UNTARGETED_SPELL => MagicAction::CastUntargetedSpell { spell_id: r.u32()? },
                // Target FIRST. §6H [A5] — the one claim the wire cannot make.
                o::CAST_TARGETED_SPELL => MagicAction::CastTargetedSpell {
                    target: ObjectId(r.u32()?),
                    spell_id: r.u32()?,
                },
                o::REMOVE_SPELL => MagicAction::RemoveSpell { spell_id: r.u32()? },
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
            MagicAction::CastUntargetedSpell { spell_id }
            | MagicAction::RemoveSpell { spell_id } => w.u32(*spell_id),
            MagicAction::CastTargetedSpell { target, spell_id } => {
                w.u32(target.raw());
                w.u32(*spell_id);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::outbound::{ActionPayload, GameAction};

    fn roundtrip(a: MagicAction) -> Vec<u8> {
        let want_len = a.blob_len();
        let action = GameAction {
            sequence: 11,
            payload: ActionPayload::Magic(a),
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
        assert_eq!(back.payload, ActionPayload::Magic(a));
        assert_eq!(
            back.encode().unwrap(),
            bytes,
            "re-encode not byte-identical"
        );
        bytes
    }

    #[test]
    fn every_sender_roundtrips_at_its_specced_size() {
        // §3.10.1's `blob` column, all three rows: 20 / 16 / 16.
        let cases: [(MagicAction, usize); 3] = [
            (
                MagicAction::CastTargetedSpell {
                    target: ObjectId(0x5000_1234),
                    spell_id: 2083,
                },
                20,
            ),
            (MagicAction::CastUntargetedSpell { spell_id: 157 }, 16),
            (MagicAction::RemoveSpell { spell_id: 157 }, 16),
        ];
        for (a, size) in cases {
            assert_eq!(roundtrip(a).len(), size, "{a:?}");
        }
    }

    #[test]
    fn targeted_cast_is_target_then_spell() {
        // §6H [A5]: the one claim a byte-exact round trip is blind to. Pin it by
        // reading the two words back out of the encoded blob at their spec offsets,
        // because a transposed codec round-trips perfectly and casts the wrong spell
        // at the wrong thing.
        let bytes = roundtrip(MagicAction::CastTargetedSpell {
            target: ObjectId(0x5000_1234),
            spell_id: 2083,
        });
        assert_eq!(
            &bytes[12..16],
            &0x5000_1234u32.to_le_bytes(),
            "payload word 0 is the target"
        );
        assert_eq!(
            &bytes[16..20],
            &2083u32.to_le_bytes(),
            "payload word 1 is the spell"
        );
    }

    #[test]
    fn a_zero_target_routes_to_the_untargeted_sender() {
        // §3.10.2: `0x004A` with target 0 is a message the client cannot build,
        // because a zero target is exactly what picks the other sender.
        assert_eq!(
            MagicAction::cast(ObjectId(0), 157),
            MagicAction::CastUntargetedSpell { spell_id: 157 }
        );
        assert_eq!(
            MagicAction::cast(ObjectId(0x5000_0001), 157),
            MagicAction::CastTargetedSpell {
                target: ObjectId(0x5000_0001),
                spell_id: 157
            }
        );
    }

    #[test]
    fn the_two_zero_laws_are_asked_not_enforced() {
        // §6H [C] gates both at 0 over 1,450,061 captured actions -- but the codec
        // still decodes them, so a capture that carried one would be reported rather
        // than crash the walk.
        let zero_spell = MagicAction::CastUntargetedSpell { spell_id: 0 };
        let zero_target = MagicAction::CastTargetedSpell {
            target: ObjectId(0),
            spell_id: 157,
        };
        assert!(!zero_spell.is_legal());
        assert!(!zero_target.is_legal());
        assert!(!MagicAction::RemoveSpell { spell_id: 0 }.is_legal());
        assert_eq!(roundtrip(zero_spell).len(), 16);
        assert_eq!(roundtrip(zero_target).len(), 20);
        for a in [
            MagicAction::CastUntargetedSpell { spell_id: 157 },
            MagicAction::CastTargetedSpell {
                target: ObjectId(0x5000_0001),
                spell_id: 157,
            },
            MagicAction::RemoveSpell { spell_id: 157 },
        ] {
            assert!(a.is_legal(), "{a:?}");
        }
    }

    #[test]
    fn remove_spell_is_not_a_cast() {
        // §3.10.5: same frame, same queue, same six-call path -- and not part of
        // casting. A cast-window model that opens on it counts 4 casts that never were.
        assert!(!MagicAction::RemoveSpell { spell_id: 157 }.is_cast());
        assert!(MagicAction::CastUntargetedSpell { spell_id: 157 }.is_cast());
        assert!(MagicAction::CastTargetedSpell {
            target: ObjectId(1),
            spell_id: 157
        }
        .is_cast());
    }

    #[test]
    fn the_outbound_remove_spell_is_recognised_through_the_f7b1_wrapper() {
        // §3.10.7: `0x01A8` is the same opcode with the same 4-byte payload in both
        // directions. What separates them is the wrapper, and `MagicAction::read` is
        // reachable only from inside `GameAction::decode`, after the magic.
        let bytes = roundtrip(MagicAction::RemoveSpell { spell_id: 157 });
        assert_eq!(&bytes[0..4], &0xF7B1u32.to_le_bytes());
        // The inbound form wears 0xF7B0 and is `magicevents`' -- not decodable here.
        let mut inbound = bytes.clone();
        inbound[0..4].copy_from_slice(&0xF7B0u32.to_le_bytes());
        assert!(GameAction::decode(&inbound).is_err());
    }
}

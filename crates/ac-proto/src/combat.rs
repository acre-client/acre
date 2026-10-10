//! The combat actions — `specs/net/messages-outbound.md` §3.9 (`CM_Combat`).
//!
//! `CM_Combat` has exactly **five** `Event_*` senders and all five are ordinary
//! `0xF7B1` GameActions in the §3.1 frame on queue 3 — the same six-call send path
//! §3.8's twelve `CM_Inventory` senders walk, so the wrapper is
//! [`crate::outbound::GameAction`]'s and nothing here changes it. Their payloads are
//! uniform: **every field is 4 bytes**, so §3.3's `ALIGN_PTR` is a no-op and every
//! message is a fixed size pinned from the sender's allocation immediate. One of the
//! five has **no payload at all**.
//!
//! Unlike §3.8, every one of the five is capture-witnessed.
//!
//! ## What a codec that copies the obvious shape gets wrong
//!
//! - **Melee and missile are the same struct filled from the same variable.**
//!   `ExecuteAttack` picks the opcode purely on stance and passes
//!   `requestedAttackPower` to both; only the *server* calls the third field
//!   "accuracy" for missile (§3.9.2). [`CombatAction::attack`] is the one constructor
//!   for both, and there is one `power` field, not two.
//! - **`0` is a legal and frequent `QueryHealth` argument** — it is the *unsubscribe*,
//!   396,203 of 1,736,389 captured (§3.9.6). A decoder that rejects a zero object id
//!   rejects a quarter of them. The attack `target`, by contrast, is never 0.
//! - **`USE_POWER_BAR_LEVEL` (`-1.0f`) is an in-client sentinel that must never reach
//!   the wire** (§3.9.3). It means "read the bar"; resolving it is the *sender's* job
//!   (`ac-combat`), and the law is [`CombatAction::power_is_legal`].
//! - **`CancelAttack` is payload-less**, 12 bytes total, and fires on movement and
//!   selection changes as well as an explicit cancel (§3.9.5). A decoder that requires
//!   at least one field rejects 757,191 real messages.
//!
//! Layouts are CONFIRMED on both builds and byte-exact over the retail corpus
//! (`cargo xtask parity cbt-action`).

use crate::wire::{CodecError, Reader, Writer};
use ac_types::ObjectId;

/// The five `CM_Combat::Event_*` opcodes (§3.9.1).
pub mod opcode {
    pub const TARGETED_MELEE_ATTACK: u32 = 0x0008;
    pub const TARGETED_MISSILE_ATTACK: u32 = 0x000A;
    pub const CHANGE_COMBAT_MODE: u32 = 0x0053;
    pub const CANCEL_ATTACK: u32 = 0x01B7;
    pub const QUERY_HEALTH: u32 = 0x01BF;

    /// All five in opcode order — the recognition set the parity check filters on,
    /// *after* the `0xF7B1` wrapper and never from a raw offset.
    pub const ALL: [u32; 5] = [
        TARGETED_MELEE_ATTACK,
        TARGETED_MISSILE_ATTACK,
        CHANGE_COMBAT_MODE,
        CANCEL_ATTACK,
        QUERY_HEALTH,
    ];

    /// The two that carry an attack (§3.9.2) — one struct, two opcodes.
    pub const ATTACKS: [u32; 2] = [TARGETED_MELEE_ATTACK, TARGETED_MISSILE_ATTACK];
}

/// `USE_POWER_BAR_LEVEL` — the in-client sentinel meaning *"read the power bar"*
/// (§3.9.3), read out of both images as a `-1.0f`. **It must never reach the wire**:
/// 0 of 1,509,383 captured attacks carry it.
pub const USE_POWER_BAR_LEVEL: f32 = -1.0;

/// One `CM_Combat` action payload (§3.9.1's table).
///
/// `power` is carried as an `f32` and encoded by bit reinterpretation
/// (`f32::to_le_bytes`), so a decode/re-encode round trip is a **byte identity** and
/// not a float normalisation — which is what §6F `[B]` requires and what makes the
/// corpus check a test of the layout rather than of `f32`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum CombatAction {
    /// `0x0008` — attack `target` in melee stance. `power` is the attack bar in
    /// `[0, 1]` (§3.9.3).
    TargetedMeleeAttack {
        target: ObjectId,
        attack_height: u32,
        power: f32,
    },
    /// `0x000A` — the **same struct** in missile stance; the server calls the third
    /// field `accuracy` and the client fills it from the same variable (§3.9.2).
    TargetedMissileAttack {
        target: ObjectId,
        attack_height: u32,
        power: f32,
    },
    /// `0x0053` — the sheathe/draw gesture, and the **magic** stance transition too
    /// (`combat_mode = 8`). A single `COMBAT_MODE` bit, never a mask (§3.9.4).
    ChangeCombatMode { combat_mode: u32 },
    /// `0x01B7` — **no payload**; cancels the client's attack intent, whatever it was
    /// (§3.9.5).
    CancelAttack,
    /// `0x01BF` — a health-bar **subscription**; `object == 0` unsubscribes (§3.9.6).
    QueryHealth { object: ObjectId },
}

impl CombatAction {
    /// The one constructor for both attack opcodes (§3.9.2): the stance picks the
    /// opcode, everything else is identical.
    pub fn attack(missile: bool, target: ObjectId, attack_height: u32, power: f32) -> CombatAction {
        if missile {
            CombatAction::TargetedMissileAttack {
                target,
                attack_height,
                power,
            }
        } else {
            CombatAction::TargetedMeleeAttack {
                target,
                attack_height,
                power,
            }
        }
    }

    pub fn opcode(&self) -> u32 {
        use self::opcode as o;
        match self {
            CombatAction::TargetedMeleeAttack { .. } => o::TARGETED_MELEE_ATTACK,
            CombatAction::TargetedMissileAttack { .. } => o::TARGETED_MISSILE_ATTACK,
            CombatAction::ChangeCombatMode { .. } => o::CHANGE_COMBAT_MODE,
            CombatAction::CancelAttack => o::CANCEL_ATTACK,
            CombatAction::QueryHealth { .. } => o::QUERY_HEALTH,
        }
    }

    /// The `Event_*` symbol, for logs and the parity census.
    pub fn name(&self) -> &'static str {
        match self {
            CombatAction::TargetedMeleeAttack { .. } => "TargetedMeleeAttack",
            CombatAction::TargetedMissileAttack { .. } => "TargetedMissileAttack",
            CombatAction::ChangeCombatMode { .. } => "ChangeCombatMode",
            CombatAction::CancelAttack => "CancelAttack",
            CombatAction::QueryHealth { .. } => "QueryHealth",
        }
    }

    /// The whole blob size §3.9.1 pins from each sender's allocation immediate:
    /// `OrderHdr(8) + opcode(4) + 4·words`, with no trailing field. `CancelAttack`'s
    /// immediate is `+4` — the opcode alone.
    pub fn blob_len(&self) -> usize {
        12 + match self {
            CombatAction::CancelAttack => 0,
            CombatAction::ChangeCombatMode { .. } | CombatAction::QueryHealth { .. } => 4,
            CombatAction::TargetedMeleeAttack { .. }
            | CombatAction::TargetedMissileAttack { .. } => 12,
        }
    }

    /// The attack this action carries, if it is one (§3.9.2).
    pub fn as_attack(&self) -> Option<(ObjectId, u32, f32)> {
        match *self {
            CombatAction::TargetedMeleeAttack {
                target,
                attack_height,
                power,
            }
            | CombatAction::TargetedMissileAttack {
                target,
                attack_height,
                power,
            } => Some((target, attack_height, power)),
            _ => None,
        }
    }

    /// §3.9.3's law on the bar, as a predicate: finite, inside `[0, 1]`, and **never**
    /// the [`USE_POWER_BAR_LEVEL`] sentinel. Non-attacks trivially satisfy it.
    ///
    /// The sentinel test is by *bit pattern*, because the claim is about the constant
    /// the client holds, not about an arithmetic value.
    pub fn power_is_legal(&self) -> bool {
        match self.as_attack() {
            None => true,
            Some((_, _, p)) => {
                p.to_bits() != USE_POWER_BAR_LEVEL.to_bits()
                    && p.is_finite()
                    && (0.0..=1.0).contains(&p)
            }
        }
    }

    /// Decode the payload for `opcode` from a cursor already sitting at blob offset
    /// 0x0C. `None` means `opcode` is not one of the five — the caller decides what
    /// that is (for [`crate::outbound::GameAction`] it is an out-of-scope action).
    pub fn read(opcode: u32, r: &mut Reader<'_>) -> Option<Result<CombatAction, CodecError>> {
        use self::opcode as o;
        let mut go = || -> Result<Option<CombatAction>, CodecError> {
            Ok(Some(match opcode {
                o::TARGETED_MELEE_ATTACK => CombatAction::TargetedMeleeAttack {
                    target: ObjectId(r.u32()?),
                    attack_height: r.u32()?,
                    power: r.f32()?,
                },
                o::TARGETED_MISSILE_ATTACK => CombatAction::TargetedMissileAttack {
                    target: ObjectId(r.u32()?),
                    attack_height: r.u32()?,
                    power: r.f32()?,
                },
                o::CHANGE_COMBAT_MODE => CombatAction::ChangeCombatMode {
                    combat_mode: r.u32()?,
                },
                o::CANCEL_ATTACK => CombatAction::CancelAttack,
                o::QUERY_HEALTH => CombatAction::QueryHealth {
                    object: ObjectId(r.u32()?),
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
            CombatAction::TargetedMeleeAttack {
                target,
                attack_height,
                power,
            }
            | CombatAction::TargetedMissileAttack {
                target,
                attack_height,
                power,
            } => {
                w.u32(target.raw());
                w.u32(*attack_height);
                w.f32(*power);
            }
            CombatAction::ChangeCombatMode { combat_mode } => w.u32(*combat_mode),
            CombatAction::CancelAttack => {}
            CombatAction::QueryHealth { object } => w.u32(object.raw()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::outbound::{ActionPayload, GameAction};

    fn roundtrip(a: CombatAction) -> Vec<u8> {
        let want_len = a.blob_len();
        let action = GameAction {
            sequence: 7,
            payload: ActionPayload::Combat(a),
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
        assert_eq!(back.payload, ActionPayload::Combat(a));
        assert_eq!(
            back.encode().unwrap(),
            bytes,
            "re-encode not byte-identical"
        );
        bytes
    }

    #[test]
    fn every_sender_roundtrips_at_its_specced_size() {
        // §3.9.1's `blob` column, all five rows.
        let cases: [(CombatAction, usize); 5] = [
            (
                CombatAction::TargetedMeleeAttack {
                    target: ObjectId(0x8000_1234),
                    attack_height: 3,
                    power: 1.0,
                },
                24,
            ),
            (
                CombatAction::TargetedMissileAttack {
                    target: ObjectId(0x8000_1234),
                    attack_height: 1,
                    power: 0.5,
                },
                24,
            ),
            (CombatAction::ChangeCombatMode { combat_mode: 2 }, 16),
            (CombatAction::CancelAttack, 12),
            (
                CombatAction::QueryHealth {
                    object: ObjectId(0x8000_1234),
                },
                16,
            ),
        ];
        for (a, size) in cases {
            assert_eq!(roundtrip(a).len(), size, "{a:?}");
        }
    }

    #[test]
    fn cancel_attack_is_the_opcode_alone() {
        // §3.9.5: the allocation immediate is +4 on both builds — there is no room
        // for a field, and a decoder that demands one rejects 757,191 real messages.
        assert_eq!(roundtrip(CombatAction::CancelAttack).len(), 12);
    }

    #[test]
    fn query_health_zero_is_the_unsubscribe_and_decodes() {
        // §3.9.6: 396,203 of 1,736,389 carry object id 0. Not an error.
        let bytes = roundtrip(CombatAction::QueryHealth {
            object: ObjectId(0),
        });
        assert_eq!(&bytes[12..16], &0u32.to_le_bytes());
    }

    #[test]
    fn melee_and_missile_are_one_struct() {
        // §3.9.2: same three fields, same order, same size; only the opcode differs.
        let a = roundtrip(CombatAction::attack(false, ObjectId(0x8000_0001), 2, 0.25));
        let b = roundtrip(CombatAction::attack(true, ObjectId(0x8000_0001), 2, 0.25));
        assert_eq!(a.len(), b.len());
        assert_eq!(a[12..], b[12..], "payload bytes differ between the two");
        assert_ne!(a[8..12], b[8..12], "the opcode is what differs");
    }

    #[test]
    fn the_power_field_is_a_byte_identity_not_a_float_round_trip() {
        // §6F [B]: the float is carried as its exact bytes. Every bit pattern must
        // survive, including ones no legal bar produces — otherwise a corpus
        // re-encode would be testing normalisation instead of layout.
        for bits in [
            0x0000_0000u32, // +0.0
            0x8000_0000,    // -0.0
            0x3F80_0000,    // 1.0
            0xBF80_0000,    // -1.0, the USE_POWER_BAR_LEVEL sentinel
            0x7FA0_0000,    // a signalling NaN
            0x0000_0001,    // the smallest subnormal
        ] {
            let a = CombatAction::TargetedMeleeAttack {
                target: ObjectId(1),
                attack_height: 1,
                power: f32::from_bits(bits),
            };
            let mut w = Writer::new();
            a.write(&mut w);
            let buf = w.into_inner();
            assert_eq!(
                u32::from_le_bytes(buf[8..12].try_into().unwrap()),
                bits,
                "{bits:#010x} did not survive the encode"
            );
            let mut r = Reader::new(&buf);
            let back = CombatAction::read(opcode::TARGETED_MELEE_ATTACK, &mut r)
                .expect("one of the five")
                .expect("decodes");
            let mut w2 = Writer::new();
            back.write(&mut w2);
            assert_eq!(w2.into_inner(), buf, "{bits:#010x} re-encoded differently");
        }
    }

    #[test]
    fn the_sentinel_is_refused_by_the_law_but_not_by_the_codec() {
        // §3.9.3: -1.0f is an in-client value. The codec still round-trips it — a
        // decoder that threw would fail on a capture instead of reporting it —
        // and `power_is_legal` is what the gate asks.
        assert!(!CombatAction::attack(false, ObjectId(1), 1, USE_POWER_BAR_LEVEL).power_is_legal());
        for p in [0.0f32, 0.5, 1.0, -0.0] {
            // -0.0 is finite and inside [0,1] by comparison: the law admits it. Stated
            // here so the next reader does not "fix" it.
            assert!(CombatAction::attack(false, ObjectId(1), 1, p).power_is_legal());
        }
        for p in [1.000_001f32, f32::NAN, f32::INFINITY, -0.5] {
            assert!(!CombatAction::attack(false, ObjectId(1), 1, p).power_is_legal());
        }
    }
}

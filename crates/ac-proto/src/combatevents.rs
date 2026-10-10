//! The combat **outcome** events — `specs/net/messages-inbound.md` §3.9.
//!
//! `messages-outbound.md` §3.9 is what the client sends; this is what comes back. Ten
//! messages, all on **queue 9**, carrying the outcome of an attack — and, crucially,
//! the two that drive the attack loop. Without them a spec-built client can attack
//! once and never attack again, and because the two send gates interlock (§3.9.4) it
//! wedges its inventory as well.
//!
//! **The set of ten was derived from the dispatch, not sampled from a capture**
//! (§3.9), so it is complete: no eleventh opcode can reach a combat handler.
//!
//! ## The four traps
//!
//! - **Nine wear the 12-byte `WOrderHdr` (`0xF7B0`); `0x019E PlayerKilled` is bare.**
//!   Its leading `u32` is the opcode itself, like `0x0024`/`0x0197` in §3.8.1.
//! - **`0x01B8 CombatCommenceAttack` has a ZERO-byte payload** — 939,945 times — and
//!   it arrives **after** `AttackDone`, announcing the *next* auto-repeat swing. A
//!   decoder that requires at least one field rejects the message that arms half of
//!   the state machine; a client that waits for it before expecting outcomes stalls
//!   one swing behind forever. Drive the loop off [`CombatEvent::AttackDone`].
//! - **`conditions` is eight bytes on the wire and four to the client.** Both
//!   notification handlers read a `u32` and `CDQ`-widen it while the server writes a
//!   `u64` (high dword 0 in all 1,587,996 captured). A decoder must consume 8 or
//!   nothing re-encodes — so this module keeps the whole `u64` (§3.9.7).
//! - **The hit/miss distinction is *which opcode arrives*, not a field.** `0x01B1` vs
//!   `0x01B3` for your swing, `0x01B2` vs `0x01B4` for the incoming one, and a swing
//!   that neither hits nor is evaded simply ends with `0x01A7` (§3.9.2).
//!
//! And one the binary could not settle: `0x01AC` and `0x01AD` are **COMDAT-folded** —
//! one function, two PDB names — so only the wire says which is the victim notice.
//! §3.9.6 settles it by their proximity to `0x019E PlayerKilled`: `0x01AC` is *"you
//! died"*, `0x01AD` is *"you killed it"*.
//!
//! Verified by `cargo xtask parity cbt-event`.

use crate::wire::{CodecError, PString, Reader, Writer};

/// The inbound ordered-event wrapper (`fragments.md` §3.8) — the same 12 bytes
/// [`crate::answers`] decodes.
pub use crate::inbound::GAME_EVENT_MAGIC;

/// The ten combat event opcodes (§3.9.1).
pub mod opcode {
    /// **Bare** — no `WOrderHdr`. Broadcast when a *player* dies.
    pub const PLAYER_KILLED: u32 = 0x019E;
    /// The one that unwedges everything (§3.9.3).
    pub const ATTACK_DONE: u32 = 0x01A7;
    /// *"You died"* — the COMDAT-folded pair's victim half (§3.9.6).
    pub const VICTIM_NOTIFICATION: u32 = 0x01AC;
    /// *"You killed it"* — the other half.
    pub const KILLER_NOTIFICATION: u32 = 0x01AD;
    /// You hit the named defender.
    pub const ATTACKER_NOTIFICATION: u32 = 0x01B1;
    /// You were hit by the named attacker.
    pub const DEFENDER_NOTIFICATION: u32 = 0x01B2;
    /// You missed — the named defender evaded you.
    pub const EVASION_ATTACKER_NOTIFICATION: u32 = 0x01B3;
    /// You evaded the named attacker. **This one retargets** (§3.9.5).
    pub const EVASION_DEFENDER_NOTIFICATION: u32 = 0x01B4;
    /// **Zero-byte payload**, and it arrives *after* `AttackDone` (§3.9.2).
    pub const COMBAT_COMMENCE_ATTACK: u32 = 0x01B8;
    /// The `QueryHealth` subscription's answer — a **fraction** (§3.9.5).
    pub const UPDATE_HEALTH: u32 = 0x01C0;

    /// The nine that ride a `WOrderHdr`.
    pub const WRAPPED: [u32; 9] = [
        ATTACK_DONE,
        VICTIM_NOTIFICATION,
        KILLER_NOTIFICATION,
        ATTACKER_NOTIFICATION,
        DEFENDER_NOTIFICATION,
        EVASION_ATTACKER_NOTIFICATION,
        EVASION_DEFENDER_NOTIFICATION,
        COMBAT_COMMENCE_ATTACK,
        UPDATE_HEALTH,
    ];
    /// The one that arrives bare.
    pub const BARE: [u32; 1] = [PLAYER_KILLED];

    /// All ten, in opcode order.
    pub const ALL: [u32; 10] = [
        PLAYER_KILLED,
        ATTACK_DONE,
        VICTIM_NOTIFICATION,
        KILLER_NOTIFICATION,
        ATTACKER_NOTIFICATION,
        DEFENDER_NOTIFICATION,
        EVASION_ATTACKER_NOTIFICATION,
        EVASION_DEFENDER_NOTIFICATION,
        COMBAT_COMMENCE_ATTACK,
        UPDATE_HEALTH,
    ];

    pub fn is_wrapped(op: u32) -> bool {
        WRAPPED.contains(&op)
    }
    pub fn is_bare(op: u32) -> bool {
        BARE.contains(&op)
    }
}

/// One decoded combat event (§3.9.1's table).
///
/// The `f64 percent` and `f32 health` are carried as values and encoded by bit
/// reinterpretation, so a re-encode is a **byte identity** — §6G `[B]`'s bar.
#[derive(Debug, Clone, PartialEq)]
pub enum CombatEvent {
    /// `0x019E` (**bare**) — a player died, broadcast to everyone nearby. The handler
    /// suppresses its chat line when the local player is *either* id, which is why
    /// both are read. `killer` is 0 for an environmental death (§3.9.6).
    PlayerKilled {
        message: PString,
        victim: u32,
        killer: u32,
    },
    /// `0x01A7` — that swing is finished. `error == 0` is a normal finish; non-zero
    /// **aborts auto-repeat**. The single most load-bearing message in the file:
    /// it clears the attack gate *and* the inventory interlock (§3.9.3).
    AttackDone { error: u32 },
    /// `0x01AC` — **you died** (§3.9.6). Prints only; the folded twin of the next.
    VictimNotification { message: PString },
    /// `0x01AD` — **you killed something**.
    KillerNotification { message: PString },
    /// `0x01B1` — **you hit** the named defender. Every field is for *rendering*:
    /// neither handler writes the quality store (§3.9.5).
    AttackerNotification {
        defender: PString,
        damage_type: u32,
        /// The fraction of the defender's **maximum** health this removed; used only
        /// to pick the severity of the verb, at 0.1 / 0.25 / 0.5.
        percent: f64,
        damage: u32,
        critical: u32,
        /// **Eight bytes on the wire, four to the client** (§3.9.7).
        conditions: u64,
    },
    /// `0x01B2` — **you were hit**. The same struct plus `body_part`, which is the one
    /// field that separates the two (§3.9.1).
    DefenderNotification {
        attacker: PString,
        damage_type: u32,
        percent: f64,
        damage: u32,
        body_part: u32,
        critical: u32,
        conditions: u64,
    },
    /// `0x01B3` — **you missed**; the named defender evaded you.
    EvasionAttackerNotification { defender: PString },
    /// `0x01B4` — **you evaded** the named attacker. Not a pure chat line: its handler
    /// can silently **retarget** the client (§3.9.5).
    EvasionDefenderNotification { attacker: PString },
    /// `0x01B8` — **zero-byte payload**. The server has begun *a* swing; it arrives
    /// *after* `AttackDone` and announces the next auto-repeat one (§3.9.2).
    CombatCommenceAttack,
    /// `0x01C0` — the health **fraction** in `[0, 1]` of an object the client
    /// subscribed to with `QueryHealth`. Not a quality write; a UI notice (§3.9.5).
    UpdateHealth { object: u32, health: f32 },
}

impl CombatEvent {
    pub fn opcode(&self) -> u32 {
        use opcode as o;
        match self {
            CombatEvent::PlayerKilled { .. } => o::PLAYER_KILLED,
            CombatEvent::AttackDone { .. } => o::ATTACK_DONE,
            CombatEvent::VictimNotification { .. } => o::VICTIM_NOTIFICATION,
            CombatEvent::KillerNotification { .. } => o::KILLER_NOTIFICATION,
            CombatEvent::AttackerNotification { .. } => o::ATTACKER_NOTIFICATION,
            CombatEvent::DefenderNotification { .. } => o::DEFENDER_NOTIFICATION,
            CombatEvent::EvasionAttackerNotification { .. } => o::EVASION_ATTACKER_NOTIFICATION,
            CombatEvent::EvasionDefenderNotification { .. } => o::EVASION_DEFENDER_NOTIFICATION,
            CombatEvent::CombatCommenceAttack => o::COMBAT_COMMENCE_ATTACK,
            CombatEvent::UpdateHealth { .. } => o::UPDATE_HEALTH,
        }
    }

    /// ACE's name for the message, for logs and the parity census.
    pub fn name(&self) -> &'static str {
        match self {
            CombatEvent::PlayerKilled { .. } => "PlayerKilled",
            CombatEvent::AttackDone { .. } => "AttackDone",
            CombatEvent::VictimNotification { .. } => "VictimNotification",
            CombatEvent::KillerNotification { .. } => "KillerNotification",
            CombatEvent::AttackerNotification { .. } => "AttackerNotification",
            CombatEvent::DefenderNotification { .. } => "DefenderNotification",
            CombatEvent::EvasionAttackerNotification { .. } => "EvasionAttackerNotification",
            CombatEvent::EvasionDefenderNotification { .. } => "EvasionDefenderNotification",
            CombatEvent::CombatCommenceAttack => "CombatCommenceAttack",
            CombatEvent::UpdateHealth { .. } => "UpdateHealth",
        }
    }

    /// The **other** party's name, for the five events that carry one (§3.9.7): the
    /// defender for your swing, the attacker for the incoming one.
    pub fn other_party(&self) -> Option<&PString> {
        match self {
            CombatEvent::AttackerNotification { defender: s, .. }
            | CombatEvent::EvasionAttackerNotification { defender: s }
            | CombatEvent::DefenderNotification { attacker: s, .. }
            | CombatEvent::EvasionDefenderNotification { attacker: s } => Some(s),
            CombatEvent::VictimNotification { message: s }
            | CombatEvent::KillerNotification { message: s }
            | CombatEvent::PlayerKilled { message: s, .. } => Some(s),
            _ => None,
        }
    }

    fn read(op: u32, r: &mut Reader<'_>) -> Result<CombatEvent, CodecError> {
        Ok(match op {
            opcode::PLAYER_KILLED => CombatEvent::PlayerKilled {
                message: r.pstring()?,
                victim: r.u32()?,
                killer: r.u32()?,
            },
            opcode::ATTACK_DONE => CombatEvent::AttackDone { error: r.u32()? },
            opcode::VICTIM_NOTIFICATION => CombatEvent::VictimNotification {
                message: r.pstring()?,
            },
            opcode::KILLER_NOTIFICATION => CombatEvent::KillerNotification {
                message: r.pstring()?,
            },
            opcode::ATTACKER_NOTIFICATION => CombatEvent::AttackerNotification {
                defender: r.pstring()?,
                damage_type: r.u32()?,
                percent: r.f64()?,
                damage: r.u32()?,
                critical: r.u32()?,
                // Eight, not four: the client widens a u32 but the server writes a
                // u64, and consuming four leaves the message unreproducible.
                conditions: r.u64()?,
            },
            opcode::DEFENDER_NOTIFICATION => CombatEvent::DefenderNotification {
                attacker: r.pstring()?,
                damage_type: r.u32()?,
                percent: r.f64()?,
                damage: r.u32()?,
                body_part: r.u32()?,
                critical: r.u32()?,
                conditions: r.u64()?,
            },
            opcode::EVASION_ATTACKER_NOTIFICATION => CombatEvent::EvasionAttackerNotification {
                defender: r.pstring()?,
            },
            opcode::EVASION_DEFENDER_NOTIFICATION => CombatEvent::EvasionDefenderNotification {
                attacker: r.pstring()?,
            },
            // Reads nothing. The case body reads nothing either.
            opcode::COMBAT_COMMENCE_ATTACK => CombatEvent::CombatCommenceAttack,
            opcode::UPDATE_HEALTH => CombatEvent::UpdateHealth {
                object: r.u32()?,
                health: r.f32()?,
            },
            _ => return Err(CodecError::UnknownObjectOpcode { opcode: op }),
        })
    }

    fn write(&self, w: &mut Writer) {
        match self {
            CombatEvent::PlayerKilled {
                message,
                victim,
                killer,
            } => {
                w.pstring(message);
                w.u32(*victim);
                w.u32(*killer);
            }
            CombatEvent::AttackDone { error } => w.u32(*error),
            CombatEvent::VictimNotification { message }
            | CombatEvent::KillerNotification { message } => w.pstring(message),
            CombatEvent::AttackerNotification {
                defender,
                damage_type,
                percent,
                damage,
                critical,
                conditions,
            } => {
                w.pstring(defender);
                w.u32(*damage_type);
                w.f64(*percent);
                w.u32(*damage);
                w.u32(*critical);
                w.u64(*conditions);
            }
            CombatEvent::DefenderNotification {
                attacker,
                damage_type,
                percent,
                damage,
                body_part,
                critical,
                conditions,
            } => {
                w.pstring(attacker);
                w.u32(*damage_type);
                w.f64(*percent);
                w.u32(*damage);
                w.u32(*body_part);
                w.u32(*critical);
                w.u64(*conditions);
            }
            CombatEvent::EvasionAttackerNotification { defender } => w.pstring(defender),
            CombatEvent::EvasionDefenderNotification { attacker } => w.pstring(attacker),
            CombatEvent::CombatCommenceAttack => {}
            CombatEvent::UpdateHealth { object, health } => {
                w.u32(*object);
                w.f32(*health);
            }
        }
    }
}

/// One combat event as it arrived: the wrapper it wore, and the event itself.
#[derive(Debug, Clone, PartialEq)]
pub struct CombatEventMessage {
    /// `Some((iid, sequence))` for the nine wrapped in a `WOrderHdr`; `None` for the
    /// bare `0x019E`. Kept verbatim so a re-encode is byte-exact.
    pub header: Option<(u32, u32)>,
    pub event: CombatEvent,
}

impl CombatEventMessage {
    /// Decode one complete reassembled queue-9 blob.
    ///
    /// `None` means "not one of the ten" — the caller's other q9 decoders get it.
    /// Recognition is by wrapper **then** opcode for the nine, and by the leading
    /// `u32` for the bare one; nothing is read from a guessed offset.
    pub fn decode(blob: &[u8]) -> Option<Result<CombatEventMessage, CodecError>> {
        let (mut r, header) =
            crate::inbound::event_preamble(blob, opcode::is_wrapped, opcode::is_bare)?;
        let op = match r.u32() {
            Ok(v) => v,
            Err(e) => return Some(Err(e)),
        };
        let event = match CombatEvent::read(op, &mut r) {
            Ok(e) => e,
            Err(e) => return Some(Err(e)),
        };
        // Exact consumption is the layout check: a short read is `Truncated`, a long
        // one `TrailingBytes`. This is what catches a 4-byte `conditions`.
        if let Err(e) = r.finish() {
            return Some(Err(e));
        }
        Some(Ok(CombatEventMessage { header, event }))
    }

    /// The mirror of [`CombatEventMessage::decode`] — captured bytes come back exactly.
    pub fn encode(&self) -> Vec<u8> {
        let mut w = Writer::new();
        if let Some((iid, seq)) = self.header {
            w.u32(GAME_EVENT_MAGIC);
            w.u32(iid);
            w.u32(seq);
        }
        w.u32(self.event.opcode());
        self.event.write(&mut w);
        w.into_inner()
    }

    /// Does this opcode's wrapper class match what §3.9.1 states? A wrapped opcode
    /// arriving bare (or the reverse) is a wire fact worth failing on.
    pub fn wrapper_is_correct(&self) -> bool {
        self.header.is_some() == opcode::is_wrapped(self.event.opcode())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wrapped(e: CombatEvent) -> CombatEventMessage {
        CombatEventMessage {
            header: Some((0x1234_5678, 9)),
            event: e,
        }
    }

    fn roundtrip(m: CombatEventMessage) -> Vec<u8> {
        let bytes = m.encode();
        let back = CombatEventMessage::decode(&bytes)
            .expect("recognised")
            .expect("decodes");
        assert_eq!(back, m);
        assert_eq!(back.encode(), bytes, "re-encode not byte-identical");
        assert!(back.wrapper_is_correct(), "{m:?} wore the wrong wrapper");
        bytes
    }

    fn attacker(conditions: u64) -> CombatEvent {
        CombatEvent::AttackerNotification {
            defender: PString::new("Drudge Slave"),
            damage_type: 0x2,
            percent: 0.125,
            damage: 17,
            critical: 0,
            conditions,
        }
    }

    #[test]
    fn all_ten_roundtrip_and_wear_the_right_wrapper() {
        let events = [
            CombatEvent::AttackDone { error: 0 },
            CombatEvent::VictimNotification {
                message: PString::new("Your body is shattered by a Drudge!"),
            },
            CombatEvent::KillerNotification {
                message: PString::new("You cleave a Drudge in twain!"),
            },
            attacker(0),
            CombatEvent::DefenderNotification {
                attacker: PString::new("Drudge Slave"),
                damage_type: 0x1,
                percent: 0.5,
                damage: 3,
                body_part: 16,
                critical: 1,
                conditions: 8,
            },
            CombatEvent::EvasionAttackerNotification {
                defender: PString::new("Drudge Slave"),
            },
            CombatEvent::EvasionDefenderNotification {
                attacker: PString::new("Drudge Slave"),
            },
            CombatEvent::CombatCommenceAttack,
            CombatEvent::UpdateHealth {
                object: 0x8000_0001,
                health: 0.5,
            },
        ];
        for e in events {
            roundtrip(wrapped(e));
        }
        // §3.9.1: the tenth is BARE, and a bare blob's leading u32 is the opcode.
        let bare = roundtrip(CombatEventMessage {
            header: None,
            event: CombatEvent::PlayerKilled {
                message: PString::new("Bob has been slain by a Drudge!"),
                victim: 0x5000_0001,
                killer: 0x8000_0002,
            },
        });
        assert_eq!(
            u32::from_le_bytes(bare[0..4].try_into().unwrap()),
            opcode::PLAYER_KILLED
        );
    }

    #[test]
    fn commence_attack_is_a_zero_byte_payload() {
        // §3.9.1: a bare 0xF7B0 header plus the opcode, nothing after it — 939,945
        // times. A decoder that expects at least one field rejects the message that
        // arms half the state machine.
        let bytes = roundtrip(wrapped(CombatEvent::CombatCommenceAttack));
        assert_eq!(bytes.len(), 16, "12 wrapper + 4 opcode, no payload");
    }

    #[test]
    fn conditions_is_eight_bytes_on_the_wire() {
        // §3.9.7: the client reads 32 bits and widens; the server writes 64. Consume
        // four and the parse leaves four trailing bytes.
        let bytes = roundtrip(wrapped(attacker(0)));
        // wrapper 12 + opcode 4 + string "Drudge Slave" (2 + 12, padded to 16)
        // + damage_type 4 + percent 8 + damage 4 + critical 4 + conditions 8
        assert_eq!(bytes.len(), 12 + 4 + 16 + 4 + 8 + 4 + 4 + 8);
        let mut short = bytes.clone();
        short.truncate(bytes.len() - 4);
        assert!(
            matches!(
                CombatEventMessage::decode(&short),
                Some(Err(CodecError::Truncated { .. }))
            ),
            "a 4-byte conditions must not parse"
        );
        // And the high dword survives, though the corpus never sets it.
        roundtrip(wrapped(attacker(0x0000_0001_0000_0008)));
    }

    #[test]
    fn the_two_notifications_differ_by_exactly_one_field() {
        // §3.9.1: the defender's carries `body_part`, the attacker's does not — and
        // that is the whole difference, which is why the sizes differ by 4.
        let a = wrapped(attacker(2)).encode();
        let d = wrapped(CombatEvent::DefenderNotification {
            attacker: PString::new("Drudge Slave"),
            damage_type: 0x2,
            percent: 0.125,
            damage: 17,
            body_part: 0,
            critical: 0,
            conditions: 2,
        })
        .encode();
        assert_eq!(d.len(), a.len() + 4);
    }

    /// A re-encode identity that does not go through `PartialEq` — `NaN != NaN`, and
    /// the corpus check compares **bytes**, so this test has to as well.
    fn reencodes_identically(m: CombatEventMessage) {
        let bytes = m.encode();
        let back = CombatEventMessage::decode(&bytes)
            .expect("recognised")
            .expect("decodes");
        assert_eq!(back.encode(), bytes, "{m:?} re-encoded differently");
    }

    #[test]
    fn floats_are_byte_identities() {
        // §6G [B]: both the f64 percent and the f32 health re-encode bit-for-bit,
        // including the NaN a value comparison would call unequal to itself.
        for bits in [
            0u64,
            0x3FB9_9999_9999_999A, // 0.1, the first severity threshold
            0x7FF8_0000_0000_0000, // a quiet NaN
            0xBFF0_0000_0000_0000, // -1.0: §3.9.7 says a negative percent is legal
        ] {
            reencodes_identically(wrapped(CombatEvent::AttackerNotification {
                defender: PString::new("x"),
                damage_type: 0,
                percent: f64::from_bits(bits),
                damage: 0,
                critical: 0,
                conditions: 0,
            }));
        }
        for bits in [0u32, 0x3F80_0000, 0x7FA0_0000, 0x8000_0000] {
            reencodes_identically(wrapped(CombatEvent::UpdateHealth {
                object: 1,
                health: f32::from_bits(bits),
            }));
        }
    }

    #[test]
    fn a_non_combat_blob_is_not_claimed() {
        // Recognition is wrapper-then-opcode. An 0xF7B0 event that is not one of the
        // ten, and a bare blob whose leading u32 is an unrelated opcode, both come
        // back `None` for the caller's other decoders.
        let mut w = Writer::new();
        w.u32(GAME_EVENT_MAGIC);
        w.u32(0);
        w.u32(0);
        w.u32(0x0013); // PlayerDescription
        assert!(CombatEventMessage::decode(&w.into_inner()).is_none());
        assert!(CombatEventMessage::decode(&0x02EBu32.to_le_bytes()).is_none());
        assert!(CombatEventMessage::decode(&[0u8; 3]).is_none());
    }
}

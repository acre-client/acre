//! `ac-world-interact` — the M11 world-interaction layer: what the client *does* with
//! the economy and world-interaction bands, over `ac-proto`'s bytes.
//!
//! Implemented strictly from `../specs/net/messages-outbound.md` §3.15/§3.16 and
//! `messages-inbound.md` §3.16/§3.17 (`11.1`/`11.2`): [`vendor`] is C11.1's shop
//! layer, [`trade`] is C11.2's secure-trade window, and [`interact`] is C11.3's
//! world-interaction layer (§3.17/§3.18) — the confirmation exchange, the recall
//! command family, and the housing mirrors.
//!
//! The split is the one `ac-social` took and for the same `client/CLAUDE.md` reason:
//! **`ac-proto` owns wire layout** — the two `CM_Vendor` senders and the `0x0062`
//! stock view live in [`ac_proto::vendor`] — and what is here is everything that is
//! *not* bytes: the shop state `Handle_VendorInfo` writes (§3.16.4), the list-building
//! laws of the four vendor gestures (§3.15.4), and the §3.15.6 interlock with
//! §3.8.10's one-at-a-time send gate.
//!
//! ## The two rules that shape the vendor layer
//!
//! - **No price math, no local coin moves.** Neither vendor message carries a price
//!   (§3.15.1), and the money moves on M6's ordinary answers — `0x0022` files the
//!   bought item, `0x0197` shrinks or grows the coin stack, `0x0024` removes the sold
//!   one — all applied by `ac-inventory`'s tree, which reflects the server and never
//!   guesses ahead. This crate computes nothing it would have to un-compute on a
//!   refusal. The window's DISPLAY price law (`ui/panels.md` §6.6.5 — what the info
//!   and basket lines print; the server charges its own, §3.15.7) is
//!   [`vendor::sell_price`] / [`vendor::buy_price`]: pure functions of the kept
//!   profile, never written back into a coin or item (item VW1).
//! - **The band arms the gate and never checks it** (§3.15.6). The vendor flow is the
//!   one place in the client where §3.8.10's serialiser is written but not read, and
//!   the clear condition on `0x0062` is *tighter* than the ordinary one — kind AND
//!   object id. [`vendor::clears_shop_gate`] is that condition; the gate slot itself
//!   is the session's, exactly as it is for M6's senders.

pub mod interact;
pub mod trade;
pub mod vendor;

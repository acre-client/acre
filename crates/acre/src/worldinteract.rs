//! C11's **live** gates — the observation layer and the verdict for the two scripted
//! M11 runs, `--worldinteract` (C11.1's live half + the M11 gate's scripted world
//! interactions) and `--tradelive` (C11.4, the first gate needing two clients on the
//! wire at once).
//!
//! The socket driving lives in `main.rs` (as it does for combat, magic and social);
//! this module is the checks. It reads `../../specs/net/messages-outbound.md`
//! §3.15/§3.16/§3.17 and `messages-inbound.md` §3.16/§3.17/§3.18, and it adds no
//! decode of its own: every fact a check reads came out of `ac-proto` /
//! `ac-world-interact` through [`crate::Event`].
//!
//! ## What `--worldinteract` settles that the corpus could not
//!
//! - **§3.15.6's UNKNOWN**: whether the server sends exactly one `0x01C7 UseDone`
//!   per shop event — the corpus count was a co-occurrence, not an attribution.
//! - **§3.15.7's DERIVED coin attribution**: on a quiet server, the `0x0022` /
//!   `0x0197` / `0x0024` answers between a Buy going out and its `0x0062` re-open
//!   belong to that shop event — the live run is the causal link the time-span
//!   census could not be.
//! - The **unaffordable buy** — retail clients pre-flight it locally (§3.15.7), so
//!   the corpus cannot contain the server's refusal; this client has no pre-flight,
//!   and sends it deliberately.
//! - The **pipelined second shop event** — §3.15.6's interlock blocks the retail
//!   client's *item* actions, not its shop events, and no second shop event ever
//!   went out inside an outstanding window in 3,685 retail captures. This client
//!   sends one deliberately and records what the server does.
//!
//! ## What `--tradelive` settles
//!
//! C11.2 shipped with one DERIVED rule — *a content change is what clears both
//! accepts* — and three paths retail never sent: a decline (`0x01FB`, two wire
//! witnesses), the attuned refusal (`0x0207`), and the deliberate empty `0x01FA`
//! after a `0x0208`. The two-client run exercises all four, and reconciles the
//! committed swap on both trees at once — §3.16.6 rule 3's "the band never carries
//! the swap" measured from both ends of the same trade.

/// One reconciliation verdict — the same shape as [`crate::social::Check`] and
/// [`crate::combat::Check`], and for the same reason: a check that could not run is
/// **not** a pass.
pub use crate::social::Check;

/// Case-insensitive "name names it" — how the runs pick a world object or a stock
/// row out of what the server described, so a scripted run never hard-codes an iid.
pub fn named(name: &str, want: &str) -> bool {
    name.to_ascii_lowercase()
        .contains(&want.to_ascii_lowercase())
}

/// Print one check block and return (ran, failed, skipped).
pub fn print_checks(title: &str, checks: &[Check]) -> (usize, usize, usize) {
    println!("\n  -- {title} --");
    let (mut ran, mut failed, mut skipped) = (0, 0, 0);
    for c in checks {
        println!("     [{}] {:<52} {}", c.verdict(), c.what, c.detail);
        if !c.ran {
            skipped += 1;
        } else {
            ran += 1;
            if !c.pass {
                failed += 1;
            }
        }
    }
    (ran, failed, skipped)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn named_is_case_insensitive_containment() {
        assert!(named("Shopkeeper Renald the Elder", "renald"));
        assert!(named("Life Stone", "life stone"));
        assert!(!named("Door", "lifestone"));
    }
}

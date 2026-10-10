//! The precondition every other `hud_*` suite silently assumes.
//!
//! **Why this file exists (A38, board defect 58's audit half).** Each `hud_*`
//! suite loads the real interface DATs through a `-> Option<…>` helper and, on
//! `None`, prints *"AC_INSTALL unset — skipping"* to stderr and **returns**, so
//! the test passes. Two things make that worse than it sounds:
//!
//! 1. `cargo test` captures a passing test's output, so the suite reports
//!    `test result: ok. 6 passed` whether it ran the gate or ran nothing. A
//!    green `hud_items` is not evidence the DATs were read.
//! 2. The `None` arm is also the **error** path — `Container::open`, the
//!    `MASTER_PROPERTY` lookup, `LayoutDesc::parse` all feed the same `?` — so a
//!    moved DAT, a truncated file or a parse regression skips under a message
//!    that blames an unset environment variable. The label is wrong exactly when
//!    it matters.
//!
//! `xtask/src/ui_dat.rs` already carries the rule this file applies —
//! *"A gate must not silently pass: no $AC_INSTALL is a failure, not a skip"* —
//! and the `hud_*` suites are the family that never got it. Rather than rewrite
//! twenty skip arms across six files (two of which other lanes are editing this
//! round), this asserts the shared premise once: if this test fails, every
//! sibling's green means nothing, and it says so.

use ac_dat::uilayout::{LayoutDesc, MasterProperty};
use ac_dat::Container;
use ac_types::DataId;

/// `dat/uilayout.md` §3.7 — the property dictionary every layout resolves
/// against.
const MASTER_PROPERTY_DID: u32 = 0x3900_0001;
/// `dat/uilayout.md` §3.1 — the UI_LAYOUT id range in `client_local_English`.
const UI_LAYOUT_RANGE: std::ops::RangeInclusive<u32> = 0x2100_0000..=0x21FF_FFFF;
/// `ui/framework.md` §3.1: 101 layouts in both retail sets. Asserted as a floor
/// rather than an equality — `ui-dat` owns the exact census; this only has to
/// prove the suites are reading a real DAT.
const LAYOUTS_AT_LEAST: usize = 101;

#[test]
fn the_hud_suites_have_the_dats_they_report_passing_against() {
    let install = std::env::var("AC_INSTALL").expect(
        "AC_INSTALL is not set. Every hud_* suite SKIPS AND PASSES in that case, \
         so their green says nothing about the HUD — see this file's header.",
    );
    let install = std::path::Path::new(&install);

    let portal_path = install.join("client_portal.dat");
    let local_path = install.join("client_local_English.dat");
    let mut portal =
        Container::open(&portal_path).unwrap_or_else(|e| panic!("{}: {e}", portal_path.display()));
    let mut local =
        Container::open(&local_path).unwrap_or_else(|e| panic!("{}: {e}", local_path.display()));

    // The one record the layout parser cannot work without.
    let mp_entry = portal
        .lookup(DataId(MASTER_PROPERTY_DID))
        .expect("portal lookup failed")
        .expect("MASTER_PROPERTY 0x39000001 is not in this portal");
    let mp_bytes = portal.read(&mp_entry).expect("MASTER_PROPERTY read failed");
    let mp = MasterProperty::parse(&mp_bytes).expect("MASTER_PROPERTY parse failed");

    // …and that the layouts actually parse. A suite whose loader returns `None`
    // here would report "AC_INSTALL unset" and pass; this reports the parse.
    let entries = local
        .entries()
        .expect("client_local_English entries failed");
    let mut parsed = 0usize;
    let mut failed: Vec<u32> = Vec::new();
    for e in &entries {
        let raw = e.id.raw();
        if !UI_LAYOUT_RANGE.contains(&raw) {
            continue;
        }
        let bytes = local
            .read(e)
            .unwrap_or_else(|err| panic!("UI_LAYOUT {raw:#010x} read: {err}"));
        match LayoutDesc::parse(&bytes, &mp) {
            Ok(_) => parsed += 1,
            Err(_) => failed.push(raw),
        }
    }
    assert!(
        failed.is_empty(),
        "{} UI_LAYOUT(s) did not parse ({:#010x?}); every hud_* suite would have \
         SKIPPED AND PASSED on this",
        failed.len(),
        failed
    );
    assert!(
        parsed >= LAYOUTS_AT_LEAST,
        "only {parsed} UI_LAYOUTs parsed, framework.md §3.1 says {LAYOUTS_AT_LEAST}"
    );
}

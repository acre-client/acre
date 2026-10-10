//! A1 gate: the camera action vocabulary (`render/camera.md` §3.8) joined to the
//! **real DAT**. Board defect 77.
//!
//! `ac_render::cameraset` is unit-tested against §3.5/§3.6/§3.8's arithmetic, but
//! every one of those tests takes the action id as a given. This suite is the other
//! half, and it is the half that could silently be wrong: the client dispatches on
//! the twelve ids §3.8 quotes, and the *keymap* names an action by **spelling**, so
//! the join between them is the DAT's `InputActions` enum mapper. If that chain
//! disagreed, every camera key would resolve to nothing, reach no arm, and look
//! exactly like the defect this work closes — with the unit tests still green.
//!
//! Needs the real portal DAT; with `$AC_INSTALL` unset it skips.

use ac_dat::enummapper::{EnumMapper, EnumMapperChain, INPUT_ACTIONS, INPUT_ACTIONS_BASE};
use ac_dat::Container;
use ac_render::cameraset::{self, CameraSet, CAMERA_ACTIONS};
use ac_types::DataId;

fn actions() -> Option<EnumMapperChain> {
    let install = std::env::var("AC_INSTALL").ok()?;
    let mut portal =
        Container::open(&std::path::Path::new(&install).join("client_portal.dat")).ok()?;
    let mut tables = Vec::new();
    for did in [INPUT_ACTIONS, INPUT_ACTIONS_BASE] {
        let e = portal.lookup(DataId(did)).ok()??;
        tables.push(EnumMapper::parse(&portal.read(&e).ok()?).ok()?);
    }
    Some(EnumMapperChain { tables })
}

/// §3.8's twelve ids, against the DAT's own name→id table. This is the join the
/// whole camera path hangs on, and nothing else in the suite would notice it break.
#[test]
fn the_twelve_camera_actions_resolve_to_section_three_eight_s_ids() {
    let Some(chain) = actions() else {
        eprintln!("AC_INSTALL unset — skipped");
        return;
    };
    let mut wrong = Vec::new();
    for (id, name) in CAMERA_ACTIONS {
        match chain.id_for(name) {
            Some(a) if a == id => {}
            other => wrong.push(format!("{name}: §3.8 says {id:#04x}, DAT says {other:?}")),
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// ...and the set really is exactly `0x33..=0x3E`, in that order, with no gaps —
/// §3.8's switch normalises by `−0x33` and bounds against `0x0B`, so a thirteenth
/// name or a hole would mean the dispatch had drifted from the spec's shape.
#[test]
fn the_claimed_band_is_contiguous_and_twelve_long() {
    let ids: Vec<u32> = CAMERA_ACTIONS.iter().map(|(i, _)| *i).collect();
    assert_eq!(ids, (0x33u32..=0x3E).collect::<Vec<_>>());
    for id in 0x2Fu32..=0x60 {
        assert_eq!(
            CameraSet::claims(id),
            (0x33..=0x3E).contains(&id),
            "{id:#x}"
        );
    }
}

/// §3.8.4 — the twenty `Internal_Camera*` dev actions **do** have ACTIONMAP rows,
/// and every one carries action class 0 with both string ids 0, which by
/// `types/enums.md` §11.5's `IsUserBindable` law makes them not user-bindable: the
/// keyboard-options panel cannot list or bind them, so a player cannot reach them
/// even by rebinding.
///
/// What this test can check from the client side is the half that matters here —
/// **`OnAction` has no case for any of them**, so even a hand-forged delivery is
/// refused. (The DAT-row half is `re/tools/camera_actions.py`'s; a client must not
/// re-derive it.) The rule for anything downstream: never surface these in a
/// key-binding UI.
#[test]
fn the_internal_camera_ids_are_not_claimed() {
    for id in 0x3Fu32..=0x52 {
        assert!(!CameraSet::claims(id), "{id:#x} reached an arm");
        assert_eq!(
            cameraset::toggle_type(id),
            None,
            "{id:#x} has a toggle type"
        );
    }
}

/// §3.8.2 — the authored edge type, as the input layer sees it. The four *view*
/// actions are ACTIONMAP toggle type **3** (one-shot) and everything else is type
/// **1** (a start/stop pair per press). A client that took the edge from
/// `OnAction`'s handler shape instead — where the view arms simply ignore
/// `m_fStart` — would fire them on both edges and toggle look-down on and straight
/// back off inside one keypress.
#[test]
fn the_view_actions_are_authored_one_shot() {
    let one_shot: Vec<&str> = CAMERA_ACTIONS
        .iter()
        .filter(|(id, _)| cameraset::toggle_type(*id) == Some(3))
        .map(|(_, n)| *n)
        .collect();
    assert_eq!(
        one_shot,
        vec![
            "CameraViewDefault",
            "CameraViewFirstPerson",
            "CameraViewLookDown",
            "CameraViewMapMode",
        ]
    );
    // ...and the consequence, driven through the dispatch itself.
    let mut c = CameraSet::new();
    c.on_action(1.0, cameraset::CAMERA_VIEW_LOOK_DOWN, true);
    assert!(c.looking_down);
    c.on_action(1.0, cameraset::CAMERA_VIEW_LOOK_DOWN, false);
    assert!(
        !c.looking_down,
        "the arm ignores m_fStart — so the toggle type, not the handler, is what \
         must stop a second edge from ever arriving"
    );
}

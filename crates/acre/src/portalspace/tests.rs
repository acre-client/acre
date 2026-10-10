//! The offline gate for `specs/world/portalspace.md`: the ladder as a state
//! machine, with every constant and the whole ease table pinned to the spec's
//! own values.
//!
//! Two things these tests deliberately do NOT do:
//!
//! * assert that a compare *occurs*. §3's four fixed steps each run on
//!   `elapsed >= K` and never on `< K`, and a check that only saw "there is a
//!   test here" would bless the inverted reading — the failure mode A·R75 shipped
//!   an Easter egg with. Every direction below is pinned at both sides of its own
//!   edge ([`fade_steps_run_on_ge_and_not_before`],
//!   [`continue_floor_is_a_hard_floor`], [`continue_ceiling_short_circuits`]);
//! * take a number from anywhere but the spec. The corpus figures the durations
//!   are checked against are §6's, quoted where they are used.

use super::*;

/// A scripted `RandDouble`, in the shape `ac_character::chargen`'s generator
/// uses: it **panics rather than inventing a draw**, so "this tick consumed no
/// randomness" is itself asserted rather than assumed.
struct Scripted {
    draws: Vec<f64>,
    at: usize,
}

impl Scripted {
    fn new(draws: &[f64]) -> Scripted {
        Scripted {
            draws: draws.to_vec(),
            at: 0,
        }
    }
}

impl PortalRandom for Scripted {
    fn rand_double(&mut self, lo: f64, hi: f64) -> f64 {
        let v = *self
            .draws
            .get(self.at)
            .unwrap_or_else(|| panic!("the ladder made an unscripted RandDouble({lo}, {hi})"));
        self.at += 1;
        assert!(
            (lo..=hi).contains(&v),
            "scripted draw {v} is outside RandDouble({lo}, {hi})"
        );
        v
    }
}

/// The yaw walk asks for a duration and an angle every segment; a long run
/// needs a supply of both. Durations alternate with angles.
fn segments(n: usize, duration: f64) -> Scripted {
    let mut v = Vec::new();
    for i in 0..n {
        v.push(duration);
        v.push((i as f64 * 37.0) % 360.0);
    }
    Scripted::new(&v)
}

fn tick_at(now: f64, teleport_in_progress: bool) -> Tick {
    Tick {
        now,
        teleport_in_progress,
        log_off_due: false,
        world_view_distance: 100.0,
    }
}

// ---------------------------------------------------------------------------
// §2 — the constants
// ---------------------------------------------------------------------------

#[test]
fn constants_are_the_specs() {
    assert_eq!(TRANSITION_VIEW_PLANE_DISTANCE, 0.001);
    assert_eq!(TELEPORT_ANIM_MIN_CONTINUE_TIME, 2.0);
    assert_eq!(TELEPORT_ANIM_MAX_CONTINUE_TIME, 5.0);
    assert_eq!(TELEPORT_ANIM_FADE_TIME, 1.0);
    assert_eq!(TELEPORT_ANIM_FPS, 40.0);
    assert_eq!(LOG_OFF_DELAY_ANIM_TIME, 3.0);
    assert_eq!(TUNNEL_FRAME_COUNT, 120);
    assert_eq!(TUNNEL_SETUP, 0x0200_0306);
    assert_eq!(TUNNEL_ANIMATION, 0x0300_05AC);
    assert_eq!(PORTAL_SPACE_VIEWPORT, 0x1000_0436);
    assert_eq!(TUNNEL_CAMERA_POS, [0.24, -2.7, 0.88]);
    assert_eq!(TUNNEL_LIGHT_DIR, [0.3, -1.9, 0.65]);
    assert_eq!(TUNNEL_LIGHT_INTENSITY, 2.0);
    assert_eq!(SOUND_UI_ENTER_PORTAL, 0x6A);
    assert_eq!(SOUND_UI_EXIT_PORTAL, 0x6B);
    assert_eq!(PORTAL_SPACE_CHANNEL, 0x1A);
    assert_eq!(PORTAL_SPACE_TEXT, "In Portal Space - Please Wait...");
    assert_eq!(ROTATION_DURATION_MIN, 0.6);
    assert_eq!(ROTATION_DURATION_MAX, 1.8);
    // §2's frame-window adds are f64 operands holding f32 constants, so they
    // are NOT 0.1 and 0.3. Pinning the widened value is the whole point.
    assert_eq!(FRAME_WINDOW_LOW_ADD, 0.1f32 as f64);
    assert_eq!(FRAME_WINDOW_HIGH_ADD, 0.3f32 as f64);
    assert_ne!(FRAME_WINDOW_LOW_ADD, 0.1f64);
    assert_ne!(FRAME_WINDOW_HIGH_ADD, 0.3f64);
    assert_eq!(ANIM_LEVEL_SCALE, 1.0 / 1024.0);
}

#[test]
fn the_state_numbering_is_the_enums() {
    assert_eq!(TeleportAnimState::Off as u8, 0);
    assert_eq!(TeleportAnimState::WorldFadeOut as u8, 1);
    assert_eq!(TeleportAnimState::TunnelFadeIn as u8, 2);
    assert_eq!(TeleportAnimState::Tunnel as u8, 3);
    assert_eq!(TeleportAnimState::TunnelContinue as u8, 4);
    assert_eq!(TeleportAnimState::TunnelFadeOut as u8, 5);
    assert_eq!(TeleportAnimState::WorldFadeIn as u8, 6);
    // §3.3: "any of 2, 3, 4, 5" and no others.
    for s in [
        TeleportAnimState::TunnelFadeIn,
        TeleportAnimState::Tunnel,
        TeleportAnimState::TunnelContinue,
        TeleportAnimState::TunnelFadeOut,
    ] {
        assert!(s.shows_tunnel(), "{}", s.name());
    }
    for s in [
        TeleportAnimState::Off,
        TeleportAnimState::WorldFadeOut,
        TeleportAnimState::WorldFadeIn,
    ] {
        assert!(!s.shows_tunnel(), "{}", s.name());
    }
}

// ---------------------------------------------------------------------------
// §3.5 — the ease table
// ---------------------------------------------------------------------------

#[test]
fn the_ease_table_is_the_sine_integral() {
    let l = AnimLevels::build();
    let t = l.table();
    assert_eq!(t.len(), 100, "a 100-entry table");
    assert_eq!(t[0], 0, "0 at t = 0");
    assert_eq!(t[99], 1024, "exactly 1024 at t = 1");
    for i in 1..100 {
        assert!(t[i] >= t[i - 1], "monotone at {i}: {} < {}", t[i], t[i - 1]);
    }
    // §3.5: "within ~0.008 of (1 - cos(pi t))/2 at every entry, but not that
    // function". Both halves are the assertion — a table that MATCHED the ideal
    // would fail the second one.
    let mut worst = 0.0f64;
    let mut exact = 0;
    for (i, v) in t.iter().enumerate() {
        let ideal = (1.0 - (std::f64::consts::PI * i as f64 / 99.0).cos()) / 2.0;
        let d = (f64::from(*v) / 1024.0 - ideal).abs();
        if d > worst {
            worst = d;
        }
        if d < 1e-9 {
            exact += 1;
        }
    }
    assert!(worst < 0.008, "max deviation {worst} should be under 0.008");
    assert!(
        worst > 0.0075,
        "max deviation {worst} should be the ~0.008 the spec measured, not smaller"
    );
    assert_eq!(exact, 2, "only the two endpoints coincide with the ideal");
}

/// §3.5's worked example, and the one place this module DISAGREES with the
/// spec's prose.
///
/// The section says `level(0.5) = 528/1024, not 512`. Under the index rule the
/// same section reads out of the listing — `trunc(t x 99)` with no `fadd [0.5]`
/// — `t = 0.5` indexes entry 49. Entry 49 **is** 512 and entry 50 **is** 528, so
/// the table is right and the example names the wrong entry: 528 is
/// `level(50/99)`. Both are pinned here so a future correction to either side
/// has something to land against.
#[test]
fn the_two_middle_entries_and_the_index_rule() {
    let l = AnimLevels::build();
    assert_eq!(l.table()[49], 512);
    assert_eq!(l.table()[50], 528);
    assert_eq!(l.level(0.5), 512, "trunc(0.5 x 99) = 49");
    // Entry 50 is reached from t = 0.51 (trunc(50.49) = 50). NOT from
    // `50.0 / 99.0`: that rounds to an f32 a hair BELOW 50/99, so `t x 99`
    // lands at 49.999... and truncates to 49 — the same one-ulp trap the
    // widened `0.1f`/`0.3f` window edges are, from the other side.
    assert_eq!(l.level(0.51), 528, "528 is entry 50");
    // The clamps are substitutions, not branches: out-of-range t lands on the
    // ends rather than panicking or extrapolating.
    assert_eq!(l.level(-5.0), 0);
    assert_eq!(l.level(0.0), 0);
    assert_eq!(l.level(1.0), 1024);
    assert_eq!(l.level(9.0), 1024);
    assert_eq!(l.eased(1.0), 1.0);
    assert_eq!(l.eased(0.0), 0.0);
}

/// §3.5 says the first constant is `3.141592`, a **truncated pi**, and that "a
/// client that substitutes `math.PI` will produce a table that differs by one or
/// two units in the middle".
///
/// **Measured here, that second half is not true.** The per-entry `trunc` of
/// `sin(...) x 1024` absorbs the whole difference: the raw sine bump is
/// identical at all 100 entries, the total is `64478` either way, and the
/// finished table is identical. So the literal is what the listing carries and
/// this module keeps it — but it is **unobservable in this table**, and a client
/// that used `PI` would not be caught by any check on the table's contents.
/// Recorded rather than tuned around; filed for RE beside the `level(0.5)` nit.
///
/// The test therefore pins what IS true and would catch a real drift: the bump's
/// total, and that the two builds agree entry for entry.
#[test]
fn truncated_pi_is_absorbed_by_the_truncation() {
    let real = AnimLevels::build();
    let mut bump = [0i64; 100];
    for (i, b) in bump.iter_mut().enumerate() {
        *b = ((i as f64 * std::f64::consts::PI * (1.0 / 99.0)).sin() * 1024.0) as i64;
    }
    let total: i64 = bump.iter().sum();
    assert_eq!(
        total, 64478,
        "the bump's total, which is what normalises the table"
    );
    let mut with_pi = [0u16; 100];
    let mut acc = 0i64;
    for (i, v) in with_pi.iter_mut().enumerate() {
        acc += bump[i];
        *v = ((acc << 10) / total) as u16;
    }
    assert_eq!(
        &with_pi,
        real.table(),
        "the truncated pi is absorbed by the per-entry truncation — if this ever          goes red, §3.5's sentence has become true and the spec nit is closed"
    );
    // And the truncated-pi build really is the one shipped here.
    #[allow(clippy::approx_constant)]
    const TRUNCATED_PI: f64 = 3.141592;
    let mut bump2 = [0i64; 100];
    for (i, b) in bump2.iter_mut().enumerate() {
        *b = ((i as f64 * TRUNCATED_PI * (1.0 / 99.0)).sin() * 1024.0) as i64;
    }
    assert_eq!(bump2.iter().sum::<i64>(), 64478);
}

// ---------------------------------------------------------------------------
// §3.1 / §4.1 — the arrival entry
// ---------------------------------------------------------------------------

#[test]
fn an_arrival_starts_at_tunnel_and_never_fades_the_world_out() {
    let l = AnimLevels::default();
    let mut r = segments(4, 1.0);
    let mut p = PortalSpace::new();

    // Nothing is arriving: the ladder is off and the TAS_OFF site is live, which
    // is where an arrival with no ladder would complete.
    let o = p.tick(&tick_at(0.0, false), &l, &mut r);
    assert_eq!(p.state(), TeleportAnimState::Off);
    assert!(o.at_off);
    assert!(o.is_quiet());

    // The player object lands and its position is not settled yet.
    let o = p.tick(&tick_at(0.1, true), &l, &mut r);
    assert_eq!(
        p.state(),
        TeleportAnimState::Tunnel,
        "§9 step 2: TAS_TUNNEL"
    );
    assert_eq!(o.entered, vec![TeleportAnimState::Tunnel]);
    assert!(
        !o.entered.contains(&TeleportAnimState::WorldFadeOut)
            && !o.entered.contains(&TeleportAnimState::TunnelFadeIn),
        "states 1 and 2 never run on an arrival"
    );
    assert!(o.install_scene, "§3.3 installs on the first tunnel tick");
    assert!(o.hide_world, "SmartBox::Hide()");
    assert!(o.scroll_line, "the first line is immediate (§3.3)");
    assert_eq!(o.sounds, vec![SOUND_UI_ENTER_PORTAL]);
    assert!(!o.at_off);
    assert!(!o.send_login_complete);

    // The install happens ONCE, not every tick.
    let o = p.tick(&tick_at(0.2, true), &l, &mut r);
    assert!(!o.install_scene);
    assert!(!o.hide_world);
    assert_eq!(o.sounds, Vec::<u32>::new(), "the sound does not repeat");
}

/// §9 step 3, the one that matters: `TAS_TUNNEL` is left by the **cell load**,
/// never by a timer. Sixty seconds of ticks with the load still in flight leave
/// the state exactly where it was.
#[test]
fn the_tunnel_ends_on_the_cell_load_and_not_on_a_timer() {
    let l = AnimLevels::default();
    let mut r = segments(200, 0.6);
    let mut p = PortalSpace::new();
    p.tick(&tick_at(0.0, true), &l, &mut r);
    assert_eq!(p.state(), TeleportAnimState::Tunnel);

    let mut now = 0.0;
    while now < 60.0 {
        now += 1.0 / 30.0;
        p.tick(&tick_at(now, true), &l, &mut r);
        assert_eq!(
            p.state(),
            TeleportAnimState::Tunnel,
            "still loading at {now:.2} s"
        );
    }
    // The landblock finishes: `blocking_for_cells` clears, the arming block runs,
    // `teleport_in_progress()` goes false — and the ladder moves on.
    let o = p.tick(&tick_at(now + 0.05, false), &l, &mut r);
    assert_eq!(p.state(), TeleportAnimState::TunnelContinue);
    assert!(
        o.clear_view_distance,
        "EndTeleportAnimation releases the FOV"
    );
}

// ---------------------------------------------------------------------------
// §3 — the four fixed steps, at both sides of their own edge
// ---------------------------------------------------------------------------

/// The eight-instruction pattern runs on `elapsed >= K`. `ah` bit 0 is `C0`,
/// set iff `elapsed < K`, so the `JNZ` **skips**.
///
/// **This is the sabotage target for the offline gate.** Turn any of these four
/// `>=` into `<` (or into `>`) and this test goes red at the named edge; a test
/// that only sampled `elapsed = 2.0` would pass under `>` and a test that only
/// sampled `0.5` would pass under `<`.
#[test]
fn fade_steps_run_on_ge_and_not_before() {
    let l = AnimLevels::default();

    // State 1 -> 2, driven from the log-off entry (the only way in).
    let mut r = segments(8, 1.0);
    let mut p = PortalSpace::new();
    let logoff = |now: f64| Tick {
        now,
        teleport_in_progress: false,
        log_off_due: true,
        world_view_distance: 100.0,
    };
    p.tick(&logoff(0.0), &l, &mut r);
    assert_eq!(p.state(), TeleportAnimState::WorldFadeOut);
    p.tick(&logoff(0.999_999), &l, &mut r);
    assert_eq!(
        p.state(),
        TeleportAnimState::WorldFadeOut,
        "a hair under 1.0 s must NOT advance"
    );
    p.tick(&logoff(1.0), &l, &mut r);
    assert_eq!(
        p.state(),
        TeleportAnimState::TunnelFadeIn,
        "exactly 1.0 s MUST advance — the step is >=, not >"
    );

    // State 2 -> 3, on the same ladder.
    p.tick(&logoff(1.999_999), &l, &mut r);
    assert_eq!(p.state(), TeleportAnimState::TunnelFadeIn);
    p.tick(&logoff(2.0), &l, &mut r);
    assert_eq!(p.state(), TeleportAnimState::Tunnel);

    // States 5 -> 6 and 6 -> 0, driven from an arrival.
    let mut r = segments(20, 1.0);
    let mut p = PortalSpace::new();
    p.tick(&tick_at(0.0, true), &l, &mut r);
    p.tick(&tick_at(0.05, false), &l, &mut r); // -> TunnelContinue
    p.tick(&tick_at(5.06, false), &l, &mut r); // MAX -> TunnelFadeOut
    assert_eq!(p.state(), TeleportAnimState::TunnelFadeOut);
    p.tick(&tick_at(6.059_999, false), &l, &mut r);
    assert_eq!(p.state(), TeleportAnimState::TunnelFadeOut);
    let o = p.tick(&tick_at(6.06, false), &l, &mut r);
    assert_eq!(p.state(), TeleportAnimState::WorldFadeIn);
    assert!(o.show_world, "the world comes back at the 5 -> 6 edge");
    assert_eq!(o.sounds, vec![SOUND_UI_EXIT_PORTAL]);
    p.tick(&tick_at(7.059_999, false), &l, &mut r);
    assert_eq!(p.state(), TeleportAnimState::WorldFadeIn);
    let o = p.tick(&tick_at(7.06, false), &l, &mut r);
    assert_eq!(p.state(), TeleportAnimState::Off);
    assert!(o.send_login_complete, "0x00A1 goes out HERE, §9 step 7");
    assert!(o.clear_view_distance);
}

// ---------------------------------------------------------------------------
// §3.4 — TAS_TUNNEL_CONTINUE
// ---------------------------------------------------------------------------

/// `MIN` is a hard floor: the frame window is not even looked at before 2.0 s,
/// so an arrival can never be shorter than `MIN + 2 x FADE` = 4.0 s.
#[test]
fn continue_floor_is_a_hard_floor() {
    let l = AnimLevels::default();
    let mut r = segments(40, 1.8);
    let mut p = PortalSpace::new();
    p.tick(&tick_at(0.0, true), &l, &mut r);
    p.tick(&tick_at(0.0, false), &l, &mut r);
    assert_eq!(p.state(), TeleportAnimState::TunnelContinue);
    // The window IS satisfied at 1.675..1.875 s of animation — and it is ignored.
    let mut now = 0.0;
    while now < 1.999 {
        now += 1.0 / 60.0;
        p.tick(&tick_at(now, false), &l, &mut r);
        assert_eq!(
            p.state(),
            TeleportAnimState::TunnelContinue,
            "left before MIN at {now:.3} s"
        );
    }
}

/// `MAX` **short-circuits** the frame test rather than gating it: at 5.0 s the
/// transition happens whatever the animation is doing.
#[test]
fn continue_ceiling_short_circuits() {
    let l = AnimLevels::default();
    let mut r = segments(40, 1.8);
    let mut p = PortalSpace::new();
    p.tick(&tick_at(0.0, true), &l, &mut r);
    p.tick(&tick_at(0.0, false), &l, &mut r);
    // Step straight past every window to a time where `remaining` is nowhere
    // near 1.1..1.3 s, and assert the ceiling fires anyway.
    let at = 5.0;
    let rem = p.frames_remaining_secs(at);
    assert!(
        !((TELEPORT_ANIM_FADE_TIME + FRAME_WINDOW_LOW_ADD)
            ..=(TELEPORT_ANIM_FADE_TIME + FRAME_WINDOW_HIGH_ADD))
            .contains(&rem),
        "the fixture must sample OUTSIDE the window for this to test the ceiling \
         (remaining = {rem})"
    );
    p.tick(&tick_at(4.999, false), &l, &mut r);
    assert_eq!(p.state(), TeleportAnimState::TunnelContinue);
    p.tick(&tick_at(at, false), &l, &mut r);
    assert_eq!(p.state(), TeleportAnimState::TunnelFadeOut);
}

/// §3.4's frame arithmetic. The window is `remaining` in `(1.1, 1.3)` s, which
/// §3.4 rounds to `curr_frame` in `(68, 76)`.
///
/// **Measured against the widened constants it is frames 68..=75 inclusive**,
/// and frame 68 is the interesting end: `remaining` there is exactly `1.3`, and
/// the high edge is not `1.3` but `0.3f` widened to f64 = `1.30000001192...`, so
/// 68 is INSIDE. An implementation that compared against a literal `0.3` would
/// exclude it. That is what §2's "`0.3f` as f64" is for, and it is why this test
/// walks every frame rather than sampling the middle.
#[test]
fn the_frame_window_is_frames_68_to_75() {
    let l = AnimLevels::default();
    let mut r = segments(40, 1.8);
    let mut p = PortalSpace::new();
    p.tick(&tick_at(0.0, true), &l, &mut r); // installs; the anim epoch is 0.0
    assert_eq!(p.tunnel_frame(0.0), 1.0, "low_frame = 1");
    // CORRECTED by B.4b. This used to read `tunnel_frame(3.0) == 1.0`, quoting
    // §3.4's aside *"120 frames at 40 fps = a 3.0 s loop"*. `physics/
    // animation.md` §3.5's clamp makes the node `[1, 119]`, so the cycle is 119
    // frames and repeats at **2.975 s**; at 3.000 s the clock is on frame 2.
    // See `the_tunnel_loop_is_2_975_seconds`.
    assert_eq!(
        p.tunnel_frame(2.975),
        1.0,
        "the loop is high - low + 1 = 119 frames at 40 fps"
    );
    for frame in 0..=200u32 {
        let at = f64::from(frame) / f64::from(TELEPORT_ANIM_FPS);
        let f = p.tunnel_frame(at);
        let rem = p.frames_remaining_secs(at);
        let inside = (TELEPORT_ANIM_FADE_TIME + FRAME_WINDOW_LOW_ADD) < rem
            && rem < (TELEPORT_ANIM_FADE_TIME + FRAME_WINDOW_HIGH_ADD);
        let expect = (68.0..=75.0).contains(&f);
        assert_eq!(inside, expect, "frame {f} remaining {rem}");
    }
    // The two ends, named: 1.675 s and 1.850 s into the loop.
    assert_eq!(p.tunnel_frame(1.675), 68.0);
    assert_eq!(p.tunnel_frame(1.850), 75.0);
    // And the literal-0.3 reading really would differ — this is the check that
    // makes the widened constant load-bearing rather than decorative.
    let rem68 = p.frames_remaining_secs(1.675);
    assert_eq!(rem68, 1.3);
    assert!(rem68 < TELEPORT_ANIM_FADE_TIME + FRAME_WINDOW_HIGH_ADD);
    assert!(rem68 >= TELEPORT_ANIM_FADE_TIME + 0.3f64);
    // A frame number past 120 reads as a huge unsigned `remaining` and can never
    // match — the retail wrap reproduced, not corrected.
    assert!(p.frames_remaining_secs(0.0) < 3.0);
}

/// The band §3.4 derives, and the mode §6 measured, from a login whose cell
/// load returns immediately — which is what this client's synchronous landblock
/// loader does today.
#[test]
fn an_arrival_lands_in_the_four_to_seven_second_band() {
    let l = AnimLevels::default();
    let mut r = segments(400, 1.2);
    let mut p = PortalSpace::new();
    let start = 10.0;
    p.tick(&tick_at(start, true), &l, &mut r);
    let mut now = start;
    let mut sent_at = None;
    while now < start + 30.0 {
        now += 1.0 / 60.0;
        let o = p.tick(&tick_at(now, false), &l, &mut r);
        if o.send_login_complete {
            sent_at = Some(now - start);
            break;
        }
    }
    let d = sent_at.expect("the ladder must complete on an arrival");
    assert!(
        (4.0..=7.0).contains(&d),
        "§3.4's band is [4.0, 7.0]; got {d:.3} s"
    );
    // §6: the retail mode is 6.6..7.0 s, and §3.4 explains why — the window is
    // first reachable a whole 3.0 s loop after MIN.
    assert!(
        (6.6..=7.0).contains(&d),
        "an instant cell load should land in the corpus mode 6.6..7.0 s; got {d:.3} s"
    );
    assert_eq!(p.state(), TeleportAnimState::Off);
}

// ---------------------------------------------------------------------------
// §3.5 — the fade is a view-distance squeeze
// ---------------------------------------------------------------------------

#[test]
fn the_fade_squeezes_the_view_distance_and_is_never_an_alpha() {
    let l = AnimLevels::default();
    let mut r = segments(20, 1.0);
    let mut p = PortalSpace::new();
    let logoff = |now: f64| Tick {
        now,
        teleport_in_progress: false,
        log_off_due: true,
        world_view_distance: 100.0,
    };
    let o = p.tick(&logoff(0.0), &l, &mut r);
    // level(0) = 0, so the first frame is still the world's own distance.
    assert_eq!(o.set_view_distance, Some(100.0));
    let mut last = 100.0f32;
    let mut now = 0.0;
    while now < 0.999 {
        now += 1.0 / 60.0;
        let o = p.tick(&logoff(now), &l, &mut r);
        let v = o.set_view_distance.expect("state 1 eases every tick");
        assert!(v <= last, "monotone down: {v} after {last}");
        last = v;
    }
    // At the edge the clamp substitutes a literal 1.0, so level = 1024 exactly
    // and the value is exactly TRANSITION_VIEW_PLANE_DISTANCE.
    let o = p.tick(&logoff(1.0), &l, &mut r);
    // The same tick enters state 2, whose ease starts back at 0.001.
    assert_eq!(o.set_view_distance, Some(0.001));
    assert_eq!(p.state(), TeleportAnimState::TunnelFadeIn);
    // And the ease is the TABLE, not a straight line: halfway through a fade the
    // value is level(0.5)/1024 of the way, which is 512/1024 and not a linear
    // 0.5 of some other curve.
    let mut p2 = PortalSpace::new();
    let mut r2 = segments(20, 1.0);
    p2.tick(&logoff(0.0), &l, &mut r2);
    let o = p2.tick(&logoff(0.5), &l, &mut r2);
    let want = 100.0 + (0.001 - 100.0) * (512.0 / 1024.0);
    assert!(
        (f64::from(o.set_view_distance.unwrap()) - want).abs() < 1e-3,
        "{:?} vs {want}",
        o.set_view_distance
    );
}

// ---------------------------------------------------------------------------
// §3.5 + §1.2.4 — `Render::set_vdst`: the fade is a lens ramp (item PS1)
// ---------------------------------------------------------------------------

/// `set_vdst(d)`: `fovY = 2·atan(1/d)` clamped to `[0.001, π]`, `znear = 0.1`
/// while `d >= 0.4` and `0.25·d` below. §3.5's two consequences pinned: at
/// `TRANSITION_VIEW_PLANE_DISTANCE` the lens is 179.885° (never the π clamp)
/// with `znear` 0.00025.
#[test]
fn set_vdst_is_the_lens_ramp_with_its_near_plane() {
    let end = set_vdst(TRANSITION_VIEW_PLANE_DISTANCE as f32);
    assert!(
        (f64::from(end.fov_y).to_degrees() - 179.885).abs() < 1e-3,
        "{}°",
        f64::from(end.fov_y).to_degrees()
    );
    assert!(end.fov_y < std::f32::consts::PI, "the ramp never clamps");
    assert!((end.znear - 0.00025).abs() < 1e-7, "znear {}", end.znear);
    // The near-plane threshold, both sides of its own edge.
    assert_eq!(set_vdst(0.4).znear, 0.1, "d >= 0.4 keeps 0.1");
    assert_eq!(set_vdst(0.5).znear, 0.1);
    assert!(
        (set_vdst(0.39).znear - 0.0975).abs() < 1e-7,
        "0.25 · d below 0.4"
    );
    // The angle floor: a huge distance is 0.001 rad, not smaller.
    assert_eq!(
        f64::from(set_vdst(1.0e7).fov_y),
        SET_VDST_ANGLE_FLOOR as f32 as f64
    );
}

/// `GetOverrideFovDistance()` with no override armed is `1/tan(fovY/2)`, and
/// `set_vdst` of it is `fovY` again — the round trip is the identity, at both
/// of §1.2.5's default lenses (72.973° at 4:3, 53.642° at 16:9) and at the 10°
/// and 160° ends of the preference's range.
#[test]
fn the_override_distance_round_trips_through_set_vdst() {
    let p = crate::display::RenderPreferences::default();
    for fov in [
        p.fov_y(4.0 / 3.0),
        p.fov_y(16.0 / 9.0),
        10.0f32.to_radians() / (16.0 / 9.0 - 0.1),
        160.0f32.to_radians() / (4.0 / 3.0 - 0.1),
    ] {
        let d = override_fov_distance(fov);
        let back = set_vdst(d as f32);
        assert!(
            (back.fov_y - fov).abs() < 2e-6,
            "{}° came back as {}°",
            fov.to_degrees(),
            back.fov_y.to_degrees()
        );
        assert_eq!(back.znear, ZNEAR_PINNED);
    }
    assert!((f64::from(p.fov_y(4.0 / 3.0)).to_degrees() - 72.973).abs() < 1e-3);
    assert!((f64::from(p.fov_y(16.0 / 9.0)).to_degrees() - 53.642).abs() < 1e-3);
}

/// `apply_override` over one arrival: released at `TAS_TUNNEL` and
/// `TAS_TUNNEL_CONTINUE` (no override armed — the tunnel runs on the game
/// lens, §1.2's third arm), armed every tick of the two fades, dropped at the
/// end of `TAS_WORLD_FADE_IN` (§3.5: `SetOverrideFovDistance(false, 0.0)`).
#[test]
fn the_override_is_armed_only_through_the_two_fades() {
    let l = AnimLevels::default();
    let mut r = segments(400, 0.6);
    let mut p = PortalSpace::new();
    let game =
        override_fov_distance(crate::display::RenderPreferences::default().fov_y(16.0 / 9.0));
    let tick = |now: f64, tip: bool| Tick {
        now,
        teleport_in_progress: tip,
        log_off_due: false,
        world_view_distance: game,
    };
    let mut over: Option<f32> = None;
    let o = p.tick(&tick(0.0, true), &l, &mut r);
    over = apply_override(over, &o);
    assert_eq!(p.state(), TeleportAnimState::Tunnel);
    assert_eq!(over, None, "an arrival enters with no override armed");
    let o = p.tick(&tick(0.05, false), &l, &mut r);
    over = apply_override(over, &o);
    assert_eq!(p.state(), TeleportAnimState::TunnelContinue);
    assert_eq!(over, None, "EndTeleportAnimation releases it");
    let mut now = 0.05;
    let mut armed_in = std::collections::BTreeMap::<&str, usize>::new();
    while p.state() != TeleportAnimState::Off && now < 12.0 {
        now += 1.0 / 60.0;
        let o = p.tick(&tick(now, false), &l, &mut r);
        over = apply_override(over, &o);
        let st = p.state();
        match st {
            TeleportAnimState::TunnelFadeOut | TeleportAnimState::WorldFadeIn => {
                assert!(over.is_some(), "{} holds the override", st.name());
                *armed_in.entry(st.name()).or_default() += 1;
            }
            _ => assert_eq!(over, None, "{} holds no override", st.name()),
        }
    }
    assert_eq!(p.state(), TeleportAnimState::Off);
    assert_eq!(over, None, "dropped at the end of TAS_WORLD_FADE_IN");
    assert!(armed_in["TAS_TUNNEL_FADE_OUT"] >= 59 && armed_in["TAS_WORLD_FADE_IN"] >= 59);
    // And the value the fade-out ends on is the far end of the ramp: the last
    // tick of TAS_TUNNEL_FADE_OUT enters state 6 whose ease starts at 0.001.
    let end = set_vdst(TRANSITION_VIEW_PLANE_DISTANCE as f32);
    assert!((f64::from(end.fov_y).to_degrees() - 179.885).abs() < 1e-3);
}

// ---------------------------------------------------------------------------
// §4.3 / §9 step 8 — the log-off ladder that never finishes
// ---------------------------------------------------------------------------

/// The client's own log-off ladder needs at least
/// `3.0 + 1.0 + 1.0 + 2.0 + 1.0 + 1.0 = 9.0 s` from the request, and the server
/// answers in a median **5.1769 s**.
///
/// §9 step 8: do not gate the screen swap on the ladder — it will not finish.
#[test]
fn the_log_off_ladder_never_reaches_world_fade_in() {
    let l = AnimLevels::default();
    let mut r = segments(200, 0.6);
    let mut p = PortalSpace::new();
    // The 3.0 s delay is the caller's; the arm fires when it is past.
    let mut now = 0.0;
    while now < 3.0 {
        now += 1.0 / 60.0;
        let o = p.tick(&tick_at(now, false), &l, &mut r);
        assert!(o.entered.is_empty(), "nothing before the delay");
    }
    let logoff = |now: f64| Tick {
        now,
        teleport_in_progress: false,
        log_off_due: true,
        world_view_distance: 100.0,
    };
    let o = p.tick(&logoff(3.0), &l, &mut r);
    assert_eq!(o.entered, vec![TeleportAnimState::WorldFadeOut], "the TOP");
    assert_eq!(o.sounds, vec![SOUND_UI_ENTER_PORTAL]);

    // The arm must not re-fire: `SetLogOffStarted` is what stops it, and without
    // it the ladder would restamp and replay the sound once a frame.
    let o = p.tick(&logoff(3.1), &l, &mut r);
    assert!(o.entered.is_empty());
    assert!(o.sounds.is_empty());

    // Run to the median server answer and stop where the server would.
    let mut now = 3.1;
    while now < 5.1769 {
        now += 1.0 / 60.0;
        p.tick(&logoff(now), &l, &mut r);
    }
    // §4.3's own footnote, reproduced: on a log-off `teleport_in_progress()` is
    // already FALSE while the UI mirror was just set true, so the standing
    // disagreement is live every tick — and the moment state 2's fade hands the
    // ladder to `TAS_TUNNEL` (at t = 5.0 exactly), the `else if` finds the state
    // it wants and ends it immediately. So the state at the server's median
    // answer is `TAS_TUNNEL_CONTINUE`, not the `TAS_TUNNEL` §4.3's timeline
    // sketches — which is the same sentence read forwards.
    assert_eq!(p.state(), TeleportAnimState::TunnelContinue);
    // The retail observation, §7: ~3.1 s of the pink effect, then 2.1-2.8 s
    // of portal space. The tunnel became visible one fade after the arm.
    assert!(p.scene_visible());

    // The whole claim: it CANNOT be finished by the time the server answers.
    // Nine seconds is the floor and the server's p95 is 5.3552 s.
    let mut now = 5.1769;
    while now < 8.999 {
        now += 1.0 / 60.0;
        let o = p.tick(&logoff(now), &l, &mut r);
        assert!(
            !o.send_login_complete,
            "the log-off ladder must not complete at {now:.3} s"
        );
        assert_ne!(p.state(), TeleportAnimState::Off);
    }

    // §9 step 8: the swap throws the ladder away wherever it is.
    p.abandon();
    assert_eq!(p.state(), TeleportAnimState::Off);
    assert!(!p.scene_visible());
}

/// The ladder needs 9.0 s and the server takes 5.1769 s — asserted as
/// arithmetic on the spec's own constants, so a future edit to one of them
/// cannot quietly make the log-off ladder completable.
#[test]
fn nine_seconds_against_the_servers_five() {
    let need = LOG_OFF_DELAY_ANIM_TIME
        + TELEPORT_ANIM_FADE_TIME
        + TELEPORT_ANIM_FADE_TIME
        + TELEPORT_ANIM_MIN_CONTINUE_TIME
        + TELEPORT_ANIM_FADE_TIME
        + TELEPORT_ANIM_FADE_TIME;
    assert_eq!(need, 9.0);
    const SERVER_MEDIAN: f64 = 5.1769; // §6
    assert!(SERVER_MEDIAN < need);
}

// ---------------------------------------------------------------------------
// §3.7.4.2 — where 0x00A1 comes from
// ---------------------------------------------------------------------------

/// The two sites, and the fact that an arrival gets exactly one of them.
#[test]
fn the_two_login_complete_sites() {
    let l = AnimLevels::default();
    let mut r = segments(400, 1.2);
    let mut p = PortalSpace::new();

    // With no ladder running, the TAS_OFF site is live every tick — that is what
    // drains §3.7.4.3's retry and what completes an arrival that never started a
    // ladder.
    for i in 0..5 {
        let o = p.tick(&tick_at(f64::from(i) * 0.1, false), &l, &mut r);
        assert!(o.at_off);
        assert!(!o.send_login_complete);
    }
    // Once the ladder is up, the TAS_OFF site is closed for its whole length and
    // the send happens exactly once, at the +0x62D arm.
    p.tick(&tick_at(1.0, true), &l, &mut r);
    let mut now = 1.0;
    let mut sends = 0;
    let mut off_ticks_during = 0;
    while now < 20.0 {
        now += 1.0 / 60.0;
        let o = p.tick(&tick_at(now, false), &l, &mut r);
        if o.send_login_complete {
            sends += 1;
        }
        if o.at_off && sends == 0 {
            off_ticks_during += 1;
        }
    }
    assert_eq!(sends, 1, "exactly one +0x62D send per arrival");
    assert_eq!(
        off_ticks_during, 0,
        "the TAS_OFF site is closed while the ladder runs"
    );
}

// ---------------------------------------------------------------------------
// §3.3 — the camera walk's amplitude and rate, and §3.5's frame clock
// ---------------------------------------------------------------------------

/// A `RandDouble` that RECORDS the range of every draw, so a test can assert
/// what the walk asked for rather than what a scripted supply happened to give.
struct Recording {
    asked: Vec<(f64, f64)>,
    next: f64,
}

impl PortalRandom for Recording {
    fn rand_double(&mut self, lo: f64, hi: f64) -> f64 {
        self.asked.push((lo, hi));
        // Mid-range for a duration, a walking target for an angle: enough to
        // drive many segments without the test depending on the value.
        if hi > 100.0 {
            self.next = (self.next + 61.0) % 360.0;
            self.next
        } else {
            (lo + hi) / 2.0
        }
    }
}

/// §3.3: the yaw walk draws its segment length from `RandDouble(0.6, 1.8)` and
/// its target from `RandDouble(0.0, 360.0)`, and asks for **nothing else**.
///
/// The B.4b observation was that ours *"walks left and right"* where retail
/// *"rotates"*, and the guide's second hypothesis was that our walk might be
/// exceeding the spec's amplitude or rate. This is that hypothesis as a check:
/// over ~30 segments of tunnel the two ranges are the only ones requested, in
/// strict alternation, and the count is bounded by the durations themselves.
#[test]
fn the_yaw_walk_asks_for_exactly_the_two_specced_ranges() {
    let l = AnimLevels::build();
    let mut r = Recording {
        asked: Vec::new(),
        next: 0.0,
    };
    let mut p = PortalSpace::new();
    p.tick(&tick_at(0.0, true), &l, &mut r);
    let mut now = 0.0;
    // Long enough for many segments; the ladder stays in TAS_TUNNEL because
    // `teleport_in_progress` never goes false (the cell load never clears).
    while now < 30.0 {
        now += 1.0 / 60.0;
        p.tick(&tick_at(now, true), &l, &mut r);
    }
    assert!(
        r.asked.len() >= 2,
        "the walk drew nothing over 30 s of tunnel"
    );
    assert_eq!(
        r.asked.len() % 2,
        0,
        "each segment draws a duration then an angle"
    );
    for (i, &(lo, hi)) in r.asked.iter().enumerate() {
        let want = if i % 2 == 0 {
            (ROTATION_DURATION_MIN, ROTATION_DURATION_MAX)
        } else {
            (0.0, 360.0)
        };
        assert_eq!(
            (lo, hi),
            want,
            "draw {i} asked RandDouble({lo}, {hi}); §3.3 gives only {want:?}"
        );
    }
    // Every draw here is mid-range, so each segment is exactly 1.2 s and 30 s
    // of tunnel is 25 of them — which pins the RATE and not merely the range.
    let segments = r.asked.len() / 2;
    assert_eq!(
        segments, 25,
        "1.2 s segments over 30 s of tunnel is 25 of them, not {segments}"
    );
}

/// §3.3: within a segment the roll EASES from the old target to the new one
/// through `GetAnimLevel`, and arrives — it does not jump at the edge and it
/// does not overshoot. The amplitude of one segment is therefore exactly the
/// distance between two `RandDouble(0, 360)` draws. (§3.3.1: the angle is a
/// ROLL about the look axis, not a yaw — the walk is unchanged.)
#[test]
fn the_roll_eases_across_a_segment_and_arrives_at_its_target() {
    let l = AnimLevels::build();
    // One segment of 1.0 s, target 300 deg; then a second so the first ends.
    let mut r = Scripted::new(&[1.0, 300.0, 1.0, 90.0]);
    let mut p = PortalSpace::new();
    p.tick(&tick_at(0.0, true), &l, &mut r);
    assert_eq!(
        p.camera_roll_deg(),
        0.0,
        "the first tick starts a segment at 0"
    );
    let mut last = 0.0;
    let mut now = 0.0;
    while now < 0.99 {
        now += 1.0 / 60.0;
        p.tick(&tick_at(now, true), &l, &mut r);
        let y = p.camera_roll_deg();
        assert!(
            y >= last - 1e-9 && y <= 300.0 + 1e-9,
            "roll {y} left [{last}, 300] — the ease is monotone and does not overshoot"
        );
        last = y;
    }
    assert!(
        (last - 300.0).abs() < 1.0,
        "the segment ends within a degree of its target, got {last}"
    );
}

/// §3.5's frame-range clamp, at the tunnel's own node: `low_frame = 1` and
/// `high_frame = num_frames − 1`, so the clock visits **1..=119** and never
/// 120 — the index `part_frame` answers `None` at, which §3.10 says freezes
/// every part.
///
/// This is the check the pre-B.4b `1 + (t·40) mod 120` fails.
#[test]
fn the_frame_clock_is_3_5s_node_and_never_reaches_the_missing_index() {
    let l = AnimLevels::build();
    let mut r = segments(200, 1.2);
    let mut p = PortalSpace::new();
    let out = p.tick(&tick_at(0.0, true), &l, &mut r);
    assert!(out.install_scene, "the arrival tick installs the scene");
    let step = 1.0 / f64::from(TELEPORT_ANIM_FPS);
    let mut seen = std::collections::BTreeSet::new();
    for k in 0..(2 * (TUNNEL_ANIM_FRAMES - TUNNEL_LOW_FRAME)) {
        seen.insert(p.tunnel_frame(f64::from(k) * step + step / 2.0).floor() as u32);
    }
    let want: std::collections::BTreeSet<u32> = (TUNNEL_LOW_FRAME..TUNNEL_ANIM_FRAMES).collect();
    assert_eq!(seen, want, "the clock's index set is §3.5's node");
    assert!(
        !seen.contains(&TUNNEL_ANIM_FRAMES),
        "index {TUNNEL_ANIM_FRAMES} has no pose; reaching it freezes every part (§3.10)"
    );
}

/// The cycle is `high − low + 1` = 119 frames, i.e. **2.975 s** — not the
/// 3.000 s `world/portalspace.md` §3.4's aside computes from 120 frames.
/// §3.4's `[MIN, MAX]` band is 3 s wide, so the 25 ms is nowhere near it; the
/// number is pinned here because it is the one that moved.
#[test]
fn the_tunnel_loop_is_2_975_seconds() {
    let l = AnimLevels::build();
    let mut r = segments(200, 1.2);
    let mut p = PortalSpace::new();
    p.tick(&tick_at(0.0, true), &l, &mut r);
    let step = 1.0 / f64::from(TELEPORT_ANIM_FPS);
    let period = f64::from(TUNNEL_ANIM_FRAMES - TUNNEL_LOW_FRAME) / f64::from(TELEPORT_ANIM_FPS);
    assert!((period - 2.975).abs() < 1e-9, "{period}");
    assert_eq!(
        p.tunnel_frame(step / 2.0),
        p.tunnel_frame(period + step / 2.0),
        "the clock repeats after one period"
    );
    assert_ne!(
        p.tunnel_frame(step / 2.0),
        p.tunnel_frame(3.0 + step / 2.0),
        "and NOT after 3.000 s — that is the aside this corrects"
    );
}

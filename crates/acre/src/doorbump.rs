//! The BUMP — `--probe-door`'s *"a shut door stops the body"* assertion, as a
//! pure machine over per-tick samples, so `cargo xtask parity phys-dyn` can
//! drive it offline over a real door and a live leg can print it per tick.
//!
//! `physics/collision.md` §3.13 row 3: a closed, non-ethereal door rejects the
//! step and **the body stops**. A leg that walks into a door for a fixed number
//! of seconds and then asks *"am I still outdoors?"* has not tested that —
//! running out of budget in open ground also leaves the body outdoors, and on
//! 2026-09-10 `--probe-door` run 2 printed *"STOPPED … as retail does"* from
//! 6.5 m short of the door (the bump began ~14.7 m out on a 2 s budget that
//! covers ~7.5 m). The false witness is what this module replaces, and the
//! shape it replaces it with is the precondition-before-outcome rule:
//!
//! 1. **Reach the door** — walk until the body is within [`BumpRules::contact_m`]
//!    of the door OBJECT's own position (never the doorway mouth: that is a
//!    hole in the building shell, and a door hangs 1.2 m from it in Holtburg),
//!    OR until the transition machine names the door as the object that
//!    rejected a step. A body that never gets there is [`BumpStep::NeverReached`]
//!    — a FAIL that says how close it came and what was rejecting it.
//! 2. **Confirm the stop** — keep walking into it. The door's origin is not
//!    where its leaf is (a hinge-side origin, a wide door), so the body may
//!    still have up to `contact_m` to go after entering the band; the stop is
//!    measured from the first step the door **rejects** (the geometric contact,
//!    "pinned"), and from there the body must move less than
//!    [`BumpRules::stop_tol_m`] over [`BumpRules::confirm_secs`]. Only then is
//!    it [`BumpStep::Stopped`]. Moving further is [`BumpStep::Slipped`], as is
//!    sitting in the band for a whole window without the door ever rejecting
//!    a step (something else is holding the body, and the verdict names it);
//!    a body that gets INDOORS at any point is [`BumpStep::WalkedIn`].
//!
//! Every verdict carries the numbers it was decided on, because a live run gets
//! read once and the next lane has to tune nothing.

use glam::Vec3;

/// The bump's parameters — named so the leg and the offline row hand in the
/// same ones, and so a run's log can print them.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BumpRules {
    /// Within this horizontal distance of the door object's position the body
    /// counts as AT the door. A retail door's origin is not necessarily the
    /// middle of its leaf, so this is a band and not a contact radius; the
    /// transition naming the door is the other, exact, way in.
    pub contact_m: f32,
    /// Two windows of this length: from entering the band, how long the door
    /// has to reject a step (else something else is holding the body); and from
    /// that first rejection, how long the body is walked into it before the
    /// movement is judged.
    pub confirm_secs: f64,
    /// The most the body may move over the confirm window and still count as
    /// stopped. A body walking freely covers ~3.75 m/s; one that is stopped
    /// covers ~0; one sliding along an angled leaf covers something between,
    /// and that is a finding to read, not a tolerance to raise.
    pub stop_tol_m: f32,
    /// The budget to REACH the door from where the bump began.
    pub reach_secs: f64,
    /// Before contact, no [`BumpRules::progress_m`] of progress toward the door
    /// for this long is a stall — caught on something that is not the door.
    pub stall_secs: f64,
    pub progress_m: f32,
}

/// One tick's measurements, as the leg (or the offline row) takes them.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BumpSample {
    /// The clock, seconds.
    pub t: f64,
    /// The body's position and the door object's, in ONE frame (world, or the
    /// same block's — only their difference is read).
    pub body: Vec3,
    pub door: Vec3,
    /// The door object's id, and the object the last transition named as
    /// having rejected a step (`StepVerdict::blocked_by_object`).
    pub door_id: u32,
    pub rejected_by: Option<u32>,
    /// Is the body in an outdoor cell?
    pub outdoors: bool,
}

impl BumpSample {
    /// Horizontal distance from the body to the door object.
    pub fn dist(&self) -> f32 {
        (self.door - self.body).truncate().length()
    }
}

/// What the machine says after a tick. The first three are in-progress; the
/// last four end the bump, and only [`BumpStep::Stopped`] is the pass.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum BumpStep {
    /// Still walking toward the door.
    Approaching { dist: f32 },
    /// This tick the body arrived: by distance, or because the door rejected
    /// a step (`by_geometry`) — reported so a run says which.
    Contact { dist: f32, by_geometry: bool },
    /// At the door, still walking into it. `moved` is from the first step the
    /// door rejected once there is one, else from entering the band.
    Confirming {
        dist: f32,
        moved: f32,
        rejections: u32,
        pinned: bool,
    },
    /// **The pass.** The confirm window elapsed, the body moved `moved` (<
    /// tolerance) and the door rejected `rejections` (≥ 1) steps.
    Stopped {
        dist: f32,
        moved: f32,
        rejections: u32,
    },
    /// The body got into an interior cell — through a door that is still shut.
    WalkedIn,
    /// The body never got to the door: `closest` is the nearest it came, `why`
    /// names the budget or the stall, and `last_rejected_by` what — if anything
    /// — the transition was blaming at the end.
    NeverReached {
        dist: f32,
        closest: f32,
        secs: f64,
        why: &'static str,
        last_rejected_by: Option<u32>,
    },
    /// At the door, but the leaf did not stop the body: after the door's first
    /// rejection it still moved `moved` ≥ the tolerance; or the door never
    /// rejected a step at all (`rejections == 0`) and `last_rejected_by` says
    /// what, if anything, was holding the body instead.
    Slipped {
        moved: f32,
        rejections: u32,
        last_rejected_by: Option<u32>,
    },
}

impl BumpStep {
    /// Has the bump ended, and — if so — did it pass?
    pub fn ended(&self) -> Option<bool> {
        match self {
            BumpStep::Approaching { .. }
            | BumpStep::Contact { .. }
            | BumpStep::Confirming { .. } => None,
            BumpStep::Stopped { .. } => Some(true),
            BumpStep::WalkedIn | BumpStep::NeverReached { .. } | BumpStep::Slipped { .. } => {
                Some(false)
            }
        }
    }
}

/// The machine. Feed it one [`BumpSample`] per tick; read the [`BumpStep`].
#[derive(Debug, Clone)]
pub struct Bump {
    rules: BumpRules,
    started: Option<f64>,
    /// The nearest the body has come, and when it last got nearer.
    closest: f32,
    progress_at: f64,
    /// Set at contact (the band, or the door's first rejection — whichever is
    /// first): when, and where the body stood.
    contact_at: Option<f64>,
    contact_from: Vec3,
    /// Set at the door's FIRST rejection: the geometric contact the stop is
    /// measured from.
    pinned_at: Option<f64>,
    pinned_from: Vec3,
    /// Steps the door rejected since contact.
    rejections: u32,
    last_rejected_by: Option<u32>,
    done: Option<BumpStep>,
}

impl Bump {
    pub fn new(rules: BumpRules) -> Bump {
        Bump {
            rules,
            started: None,
            closest: f32::MAX,
            progress_at: 0.0,
            contact_at: None,
            contact_from: Vec3::ZERO,
            pinned_at: None,
            pinned_from: Vec3::ZERO,
            rejections: 0,
            last_rejected_by: None,
            done: None,
        }
    }

    pub fn rules(&self) -> &BumpRules {
        &self.rules
    }

    /// Has the body reached the door yet?
    pub fn in_contact(&self) -> bool {
        self.contact_at.is_some()
    }

    /// One tick. Once the bump has ended, the same verdict is returned again.
    pub fn tick(&mut self, s: &BumpSample) -> BumpStep {
        if let Some(d) = self.done {
            return d;
        }
        let r = self.rules;
        let started = *self.started.get_or_insert_with(|| {
            self.progress_at = s.t;
            s.t
        });
        let dist = s.dist();
        if s.rejected_by.is_some() {
            self.last_rejected_by = s.rejected_by;
        }
        let rejected_by_door = s.rejected_by == Some(s.door_id);

        // Indoors at any point is the one verdict that needs no other numbers.
        if !s.outdoors {
            return self.end(BumpStep::WalkedIn);
        }

        let Some(contact_at) = self.contact_at else {
            // ---- reaching the door ----
            if rejected_by_door || dist <= r.contact_m {
                self.contact_at = Some(s.t);
                self.contact_from = s.body;
                if rejected_by_door {
                    self.pinned_at = Some(s.t);
                    self.pinned_from = s.body;
                    self.rejections = 1;
                }
                return BumpStep::Contact {
                    dist,
                    by_geometry: rejected_by_door,
                };
            }
            if dist < self.closest - r.progress_m {
                self.closest = dist;
                self.progress_at = s.t;
            } else if self.closest == f32::MAX {
                self.closest = dist;
            }
            let secs = s.t - started;
            let stalled = s.t - self.progress_at > r.stall_secs;
            if stalled || secs > r.reach_secs {
                return self.end(BumpStep::NeverReached {
                    dist,
                    closest: self.closest.min(dist),
                    secs,
                    why: if stalled { "stalled" } else { "out of budget" },
                    last_rejected_by: self.last_rejected_by,
                });
            }
            return BumpStep::Approaching { dist };
        };

        // ---- confirming the stop ----
        if rejected_by_door {
            self.rejections += 1;
            if self.pinned_at.is_none() {
                self.pinned_at = Some(s.t);
                self.pinned_from = s.body;
            }
        }
        let Some(pinned_at) = self.pinned_at else {
            // In the band, not yet rejected by the door. It has `contact_m`
            // (plus the tolerance) of ground to be stopped in, and one window
            // of time: past either, the door is not what is holding it.
            let moved = (s.body - self.contact_from).truncate().length();
            if moved >= r.contact_m + r.stop_tol_m || s.t - contact_at >= r.confirm_secs {
                return self.end(BumpStep::Slipped {
                    moved,
                    rejections: 0,
                    last_rejected_by: self.last_rejected_by,
                });
            }
            return BumpStep::Confirming {
                dist,
                moved,
                rejections: 0,
                pinned: false,
            };
        };
        let moved = (s.body - self.pinned_from).truncate().length();
        if moved >= r.stop_tol_m {
            return self.end(BumpStep::Slipped {
                moved,
                rejections: self.rejections,
                last_rejected_by: self.last_rejected_by,
            });
        }
        if s.t - pinned_at < r.confirm_secs {
            return BumpStep::Confirming {
                dist,
                moved,
                rejections: self.rejections,
                pinned: true,
            };
        }
        self.end(BumpStep::Stopped {
            dist,
            moved,
            rejections: self.rejections,
        })
    }

    fn end(&mut self, step: BumpStep) -> BumpStep {
        self.done = Some(step);
        step
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DOOR: u32 = 0x7a9b_4015;

    fn rules() -> BumpRules {
        BumpRules {
            contact_m: 2.0,
            confirm_secs: 1.0,
            stop_tol_m: 0.5,
            reach_secs: 8.0,
            stall_secs: 2.0,
            progress_m: 0.5,
        }
    }

    fn sample(t: f64, x: f32, rejected_by: Option<u32>) -> BumpSample {
        BumpSample {
            t,
            body: Vec3::new(x, 0.0, 0.0),
            door: Vec3::new(10.0, 0.0, 0.0),
            door_id: DOOR,
            rejected_by,
            outdoors: true,
        }
    }

    /// Walk at 3.75 m/s in 1/30 s ticks until `stop_x`, then be rejected by
    /// `blocker` there.
    fn drive(b: &mut Bump, stop_x: f32, blocker: Option<u32>, until: f64) -> BumpStep {
        let mut x = 0.0f32;
        let mut t = 0.0f64;
        let mut last = BumpStep::Approaching { dist: 0.0 };
        while t <= until {
            let (rej, next) = if x + 0.125 >= stop_x {
                (blocker, stop_x)
            } else {
                (None, x + 0.125)
            };
            x = next;
            last = b.tick(&sample(t, x, rej));
            if last.ended().is_some() {
                break;
            }
            t += 1.0 / 30.0;
        }
        last
    }

    #[test]
    fn a_door_that_stops_the_body_is_stopped() {
        let mut b = Bump::new(rules());
        let v = drive(&mut b, 9.0, Some(DOOR), 10.0);
        match v {
            BumpStep::Stopped {
                dist,
                moved,
                rejections,
            } => {
                assert!((dist - 1.0).abs() < 1e-3, "{dist}");
                assert!(moved < 1e-3, "{moved}");
                assert!(rejections >= 29, "{rejections}");
            }
            other => panic!("{other:?}"),
        }
        assert_eq!(v.ended(), Some(true));
    }

    #[test]
    fn contact_by_geometry_outside_the_band_still_counts() {
        // The door's origin is 3 m from where the leaf actually stops the
        // body (a wide door, a hinge-side origin): the transition naming the
        // door IS contact.
        let mut b = Bump::new(rules());
        let mut first_contact = None;
        let mut x = 0.0f32;
        let mut t = 0.0;
        let v = loop {
            x = (x + 0.125).min(7.0);
            let rej = (x >= 7.0).then_some(DOOR);
            let s = b.tick(&sample(t, x, rej));
            if let BumpStep::Contact { by_geometry, dist } = s {
                first_contact = Some((by_geometry, dist));
            }
            if s.ended().is_some() {
                break s;
            }
            t += 1.0 / 30.0;
        };
        assert_eq!(first_contact.map(|(g, _)| g), Some(true));
        assert!(first_contact.is_some_and(|(_, d)| (d - 3.0).abs() < 1e-3));
        assert!(matches!(v, BumpStep::Stopped { .. }), "{v:?}");
    }

    #[test]
    fn running_out_of_budget_in_open_ground_is_never_reached_not_stopped() {
        // Run 2's shape: the door is further than the walk covers. A slow body
        // (0.5 m/s) covers 4 m in 8 s toward a door 10 m away.
        let mut b = Bump::new(rules());
        let mut t = 0.0;
        let mut x = 0.0f32;
        let v = loop {
            x += 0.5 / 30.0;
            let s = b.tick(&sample(t, x, None));
            if s.ended().is_some() {
                break s;
            }
            t += 1.0 / 30.0;
        };
        match v {
            BumpStep::NeverReached {
                closest, why, secs, ..
            } => {
                assert_eq!(why, "out of budget");
                assert!(secs > 8.0, "{secs}");
                assert!(closest > 5.0 && closest < 6.5, "{closest}");
            }
            other => panic!("{other:?}"),
        }
        assert_eq!(v.ended(), Some(false));
    }

    #[test]
    fn caught_on_something_else_is_a_stall_naming_it() {
        let wall = 0x1234;
        let mut b = Bump::new(rules());
        let v = drive(&mut b, 5.0, Some(wall), 20.0);
        match v {
            BumpStep::NeverReached {
                why,
                last_rejected_by,
                closest,
                ..
            } => {
                assert_eq!(why, "stalled");
                assert_eq!(last_rejected_by, Some(wall));
                assert!((closest - 5.0).abs() < 1e-3, "{closest}");
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn at_the_door_but_not_rejected_is_slipped() {
        // The body arrives inside the band and is held there by something that
        // is NOT the door (a wall beside it): the door never rejects a step, so
        // the stop is not the door's, and the verdict names what it was.
        let mut b = Bump::new(rules());
        let wall = 0x1234;
        let v = drive(&mut b, 8.5, Some(wall), 10.0);
        assert!(
            matches!(
                v,
                BumpStep::Slipped {
                    rejections: 0,
                    last_rejected_by: Some(0x1234),
                    ..
                }
            ),
            "{v:?}"
        );
    }

    #[test]
    fn still_moving_at_the_door_is_slipped() {
        let mut b = Bump::new(rules());
        let mut t = 0.0;
        let mut x = 0.0f32;
        let v = loop {
            // Never stops: 3.75 m/s straight through the band.
            x += 0.125;
            let s = b.tick(&sample(t, x, (x > 8.0).then_some(DOOR)));
            if s.ended().is_some() {
                break s;
            }
            t += 1.0 / 30.0;
        };
        assert!(matches!(v, BumpStep::Slipped { .. }), "{v:?}");
        if let BumpStep::Slipped { moved, .. } = v {
            assert!(moved >= 0.5, "{moved}");
        }
    }

    #[test]
    fn indoors_is_walked_in_whatever_else() {
        let mut b = Bump::new(rules());
        let mut s = sample(0.0, 9.0, Some(DOOR));
        assert!(matches!(b.tick(&s), BumpStep::Contact { .. }));
        s.outdoors = false;
        s.t = 0.1;
        assert_eq!(b.tick(&s), BumpStep::WalkedIn);
        // and it sticks
        s.outdoors = true;
        assert_eq!(b.tick(&s), BumpStep::WalkedIn);
    }
}

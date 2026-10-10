//! `CInputManager`'s own key repeat — `ui/framework.md` §3.11.7 (A·R291, item KR1).
//!
//! Retail throws the operating system's auto-repeat away for actions (item 1: a key-down
//! whose previous-state bit is set never reaches `FireInputEvent`) and repeats a held
//! **type-4** action itself: `ActivateActionKey` stamps the press (item 2), and every frame
//! `CInputManager::UseTime` (item 3) fires ONE event when a new repeat is due —
//! `n = trunc((now − began − delay) / interval) + 1` once `now ≥ began + delay`, one event
//! whenever `n` exceeds the state's count. A consumer takes ONE step per event (item 6), so
//! a frame that missed several repeats still moves one glyph. Type 5 (one event every call)
//! is carried for completeness; no shipped action is type 5.
//!
//! The press's target rides on the state (`the PRESS's callback`): a repeat goes to whatever
//! took the press, whatever holds focus now. The caller defines what a target is.

/// §3.11.7 item 4: `sm_timeKeyRepeatDelay` / `sm_timeKeyRepeatSpeed`, in seconds.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RepeatTiming {
    pub delay: f64,
    pub interval: f64,
}

impl RepeatTiming {
    /// The statics' initial values, which a FAILED `SystemParametersInfoA` query leaves
    /// in place (item 4): delay 0.25 s, interval 0.025 s.
    pub const QUERY_FAILED: RepeatTiming = RepeatTiming {
        delay: 0.25,
        interval: 0.025,
    };

    /// Item 4's two conversions, each on its own query: `SPI_GETKEYBOARDDELAY` v →
    /// `(v + 1) × 0.25`; `SPI_GETKEYBOARDSPEED` v → `0.4 − v × 11/930`, any v > 31 → 1/30.
    /// A failed query (`None`) leaves that static's initial value ([`Self::QUERY_FAILED`]).
    pub fn from_system_values(delay_v: Option<u32>, speed_v: Option<u32>) -> RepeatTiming {
        let delay = delay_v.map_or(Self::QUERY_FAILED.delay, |v| (f64::from(v) + 1.0) * 0.25);
        let interval = speed_v.map_or(Self::QUERY_FAILED.interval, |v| {
            if v > 31 {
                1.0 / 30.0
            } else {
                0.4 - f64::from(v) * 0.011_827_956_989_247_313
            }
        });
        RepeatTiming { delay, interval }
    }

    /// Windows' defaults (delay 1, speed 31): 0.5 s, then 30 per second (item 4).
    pub fn windows_defaults() -> RepeatTiming {
        RepeatTiming::from_system_values(Some(1), Some(31))
    }
}

/// One `ActionState` (item 2) — a held type-4 / type-5 action.
#[derive(Debug, Clone, PartialEq)]
struct ActionState<T> {
    action: u32,
    toggle: u32,
    /// The keys holding it (`m_hashActionStates`' key list — two keys bound to one
    /// action release cleanly, §3.11.3).
    keys: Vec<u32>,
    began: f64,
    count: u32,
    target: T,
}

/// One repeat event `UseTime` sends (`SendActionToListeners` with `m_fStart` TRUE).
/// `delta` / `total` ride on the event; retail's edit consumers never read them.
#[derive(Debug, Clone, PartialEq)]
pub struct RepeatEvent<T> {
    pub action: u32,
    pub target: T,
    pub delta: u32,
    pub total: u32,
}

/// `m_hashActionStates` for the held-style toggle types.
#[derive(Debug, Clone, Default)]
pub struct ActionRepeat<T> {
    states: Vec<ActionState<T>>,
}

impl<T: Clone> ActionRepeat<T> {
    pub fn new() -> ActionRepeat<T> {
        ActionRepeat { states: Vec::new() }
    }

    /// `ActivateActionKey` (item 2) for a type-4 or type-5 action pressed by `key` at
    /// `now`: make or update its state — `began` = now, count 0, the press's target.
    /// Any other toggle type starts nothing.
    pub fn press(&mut self, action: u32, toggle: u32, key: u32, now: f64, target: T) {
        if !(4..=5).contains(&toggle) {
            return;
        }
        match self.states.iter_mut().find(|s| s.action == action) {
            Some(s) => {
                if !s.keys.contains(&key) {
                    s.keys.push(key);
                }
                s.toggle = toggle;
                s.began = now;
                s.count = 0;
                s.target = target;
            }
            None => self.states.push(ActionState {
                action,
                toggle,
                keys: vec![key],
                began: now,
                count: 0,
                target,
            }),
        }
    }

    /// `DeactivateActionKey` (item 2): the key-up removes the key; a state no key holds
    /// is removed (its stop event is the caller's to ignore — the edit control does).
    pub fn release(&mut self, key: u32) {
        for s in &mut self.states {
            s.keys.retain(|&k| k != key);
        }
        self.states.retain(|s| !s.keys.is_empty());
    }

    /// Whether anything is held.
    pub fn is_empty(&self) -> bool {
        self.states.is_empty()
    }

    /// `CInputManager::UseTime` (item 3) at `now`: at most ONE event per state.
    ///
    /// [DERIVED — §3.11.7 item 3 states `now ≥ began + delay` and the `trunc` count, not
    /// which way a frame landing EXACTLY on a boundary falls in floating point; this takes
    /// the plain comparison. Visible effect: none but a one-frame shift of a repeat on an
    /// exact boundary.]
    pub fn tick(&mut self, now: f64, timing: RepeatTiming) -> Vec<RepeatEvent<T>> {
        let mut out = Vec::new();
        for s in &mut self.states {
            match s.toggle {
                4 => {
                    let since = now - s.began - timing.delay;
                    if since < 0.0 {
                        continue;
                    }
                    let n = (since / timing.interval).trunc() as u32 + 1;
                    if n > s.count {
                        out.push(RepeatEvent {
                            action: s.action,
                            target: s.target.clone(),
                            delta: n - s.count,
                            total: n,
                        });
                        s.count = n;
                    }
                }
                5 => {
                    s.count += 1;
                    out.push(RepeatEvent {
                        action: s.action,
                        target: s.target.clone(),
                        delta: 1,
                        total: s.count,
                    });
                }
                _ => {}
            }
        }
        out
    }
}

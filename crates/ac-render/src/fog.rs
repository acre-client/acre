//! Distance fog — `render/lighting.md` §3.8 (A·R142), the only copy of what the
//! device does with the numbers; `render/sky.md` §3.7 owns where they come from
//! (`ac_world::sky::get_world_fog`).
//!
//! **The mode (§3.8.1):** LINEAR VERTEX fog with RANGE fog on —
//! `f = clamp((end − |eye − vertex|) / (end − start), 0, 1)` per VERTEX,
//! interpolated across the triangle, `colour = f · shaded + (1 − f) · fog`. The
//! shaders compute `f` in the vertex stage off the true radial distance in the
//! render space (the viewer's block, `camera.md` §3.13) and mix in the fragment
//! stage after the texture and the light, before the blend — where the
//! fixed-function unit applies it.
//!
//! **The switches (§3.8.2):** [`FogDevice`] is `RenderDeviceD3D`'s cached layer —
//! the live enable and its two disables — and its three writers are the only way
//! the enable changes. **What is not fogged (§3.8.4):** additive surfaces
//! (`SetSurface`'s per-draw `SetFFFogAlphaDisabled`, carried per statics item),
//! the sky passes (`GameSky::Draw` forces `SetFFFogEnable(m_override_enabled)`,
//! which is off — the sky renderer is handed FOGENABLE false,
//! `acre::worldframe::WorldGpu::record`), and map mode
//! (`SetFFFogSystemDisabled`, driven by `CameraSet::in_map_mode`).

use ac_world::sky::WorldFog;

/// `RenderDeviceD3D`'s fog cache (§3.8.2): `+0x4BC` the live enable, `+0x4BD`
/// system-disabled, `+0x4BE` user-disabled, the colour at `+0x4AC`, end/start at
/// `+0x4C0`/`+0x4C4`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FogDevice {
    live: bool,
    system_disabled: bool,
    user_disabled: bool,
    color: [u8; 3],
    start: f32,
    end: f32,
}

impl Default for FogDevice {
    /// `SetDefaultDeviceStates` (§3.8.1): fog off, opaque white, `0.0 .. 1000.0` —
    /// a boot placeholder the first light tick overwrites.
    fn default() -> Self {
        Self {
            live: false,
            system_disabled: false,
            user_disabled: false,
            color: [255; 3],
            start: 0.0,
            end: 1000.0,
        }
    }
}

impl FogDevice {
    /// `SetFFFogEnable(b)`: `FOGENABLE = b && !systemDisabled && !userDisabled`.
    pub fn set_enable(&mut self, b: bool) {
        self.live = b && !self.system_disabled && !self.user_disabled;
    }

    /// What `SetFFFogEnable(b)` would make live — the sky pass's forced
    /// `SetFFFogEnable(m_override_enabled)` (`render/sky.md` §3.2), read without
    /// disturbing the world's own state.
    pub fn enable_for(&self, b: bool) -> bool {
        b && !self.system_disabled && !self.user_disabled
    }

    /// `SetFFFogUserDisabled(b)`: store, and when set tail-jump to
    /// `SetFFFogEnable(false)`. Only `LScape::UseTime` calls it.
    pub fn set_user_disabled(&mut self, b: bool) {
        self.user_disabled = b;
        if b {
            self.set_enable(false);
        }
    }

    /// `SetFFFogSystemDisabled(b)`: the same shape. Only `SmartBox::DisableFogging`
    /// calls it — map mode (`render/camera.md` §3.6). Clearing it re-enables
    /// nothing by itself: the next light tick's `SetFFFogEnable(true)` does.
    pub fn set_system_disabled(&mut self, b: bool) {
        self.system_disabled = b;
        if b {
            self.set_enable(false);
        }
    }

    /// `SetFFFogProperties(colour, start, end)`.
    pub fn set_properties(&mut self, color: [u8; 3], start: f32, end: f32) {
        self.color = color;
        self.start = start;
        self.end = end;
    }

    /// `LScape::UseTime`'s fog block (§3.8.3), on the 0.8 s `tick_size` clock —
    /// the block the 15 s light tick is NESTED inside (`render/lighting.md`
    /// §3.9): `SetFFFogUserDisabled(!m_fFogEnabled)`, then — when enabled —
    /// `SetFFFogEnable(true)` and, if `GetWorldFog` answered,
    /// `SetFFFogProperties(colour, min, max)`. The weather override blend is
    /// skipped: `m_override_enabled` is BSS zero and only an admin message sets it
    /// (`render/sky.md` §3.10).
    pub fn apply_fog_tick(&mut self, fog_enabled: bool, fog: Option<WorldFog>) {
        self.set_user_disabled(!fog_enabled);
        if fog_enabled {
            self.set_enable(true);
            if let Some(f) = fog {
                self.set_properties(f.color, f.start, f.end);
            }
        }
    }

    /// What a `CreatureMode` scene draws with (`ui/widgets.md` §4.7.1 (4)): no body on its path
    /// writes fog, and `RenderDeviceD3D::SetupState` — the UI material bind that drew the host
    /// panel just before — calls `SetFFFogEnable(true)`, so the enable is `!system && !user`
    /// disabled and the colour and range are whatever the world last set (the boot placeholder
    /// before any world).
    pub fn ui_scene_state(&self) -> FogState {
        FogState {
            enabled: self.enable_for(true),
            ..self.state()
        }
    }

    /// What this frame's shaders read.
    pub fn state(&self) -> FogState {
        FogState {
            enabled: self.live,
            color: self.color,
            start: self.start,
            end: self.end,
        }
    }
}

/// The fog render states as a frame reads them.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FogState {
    pub enabled: bool,
    pub color: [u8; 3],
    pub start: f32,
    pub end: f32,
}

impl FogState {
    /// No fog: what a caller with no `LScape` clock (a tool, a probe) draws with.
    pub const OFF: FogState = FogState {
        enabled: false,
        color: [255; 3],
        start: 0.0,
        end: 1000.0,
    };
}

/// One frame's fog: the states plus the eye the radial distance is measured
/// from, in the render space the vertices are placed in.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FogFrame {
    pub state: FogState,
    pub eye: [f32; 3],
}

impl FogFrame {
    pub const OFF: FogFrame = FogFrame {
        state: FogState::OFF,
        eye: [0.0; 3],
    };

    /// The three `vec4`s both world shaders read: `(eye, enabled)`,
    /// `(start, end, 0, 0)`, `(colour, 0)`. The colour is the device's FOGCOLOR
    /// byte over 255.
    pub fn uniform(&self) -> [[f32; 4]; 3] {
        let s = &self.state;
        let c = s.color.map(|b| f32::from(b) / 255.0);
        [
            [
                self.eye[0],
                self.eye[1],
                self.eye[2],
                f32::from(u8::from(s.enabled)),
            ],
            [s.start, s.end, 0.0, 0.0],
            [c[0], c[1], c[2], 0.0],
        ]
    }
}

/// §3.8.1's factor, as the shaders compute it — kept here so a test can hold the
/// arithmetic (the `max` guards only a zero span, which no retail row has).
pub fn fog_factor(start: f32, end: f32, distance: f32) -> f32 {
    ((end - distance) / (end - start).max(1.0e-6)).clamp(0.0, 1.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `lighting.md` §3.8.5's worked Sunny midday row: 150 / 2400.
    #[test]
    fn the_worked_midday_factors() {
        let f = |d| fog_factor(150.0, 2400.0, d);
        assert_eq!(f(150.0), 1.0);
        assert!((f(500.0) - 0.8444).abs() < 1e-3);
        assert!((f(1632.0) - 0.3413).abs() < 1e-3);
        assert!((f(2208.0) - 0.0853).abs() < 1e-3);
        assert_eq!(f(2400.0), 0.0);
        assert_eq!(f(5000.0), 0.0);
    }

    /// §3.8.2: the live enable is the AND of the argument and both disables; a
    /// cleared disable does not re-enable by itself.
    #[test]
    fn the_three_switches() {
        let mut d = FogDevice::default();
        assert!(!d.state().enabled);
        d.apply_fog_tick(true, None);
        assert!(d.state().enabled);
        d.set_system_disabled(true);
        assert!(!d.state().enabled);
        d.set_system_disabled(false);
        assert!(!d.state().enabled, "SetFFFogSystemDisabled(0) only stores");
        d.apply_fog_tick(true, None);
        assert!(d.state().enabled);
        d.apply_fog_tick(false, None);
        assert!(!d.state().enabled);
        d.set_enable(true);
        assert!(!d.state().enabled, "user-disabled holds it off");
    }

    #[test]
    fn a_tick_writes_the_region_numbers() {
        let mut d = FogDevice::default();
        d.apply_fog_tick(
            true,
            Some(WorldFog {
                start: 0.0,
                end: 400.0,
                color: [23, 23, 36],
            }),
        );
        let s = d.state();
        assert_eq!((s.start, s.end, s.color), (0.0, 400.0, [23, 23, 36]));
    }
}

//! Which GPU backend the client asks wgpu for — one answer for the window and
//! the headless device alike, so a gate renders through the same driver path
//! production presents through.
//!
//! **Why this exists (Frame-cadence row, 2026-09-10).** On Windows wgpu's
//! default `Backends::all()` picked Vulkan for the RTX 4090, and under that
//! backend a FIFO (vsync) swapchain on a 165 Hz display released images in
//! bursts: `get_current_texture` returned instantly three times and then
//! blocked 18-20 ms, so the loop's frame period was either ~0 or ~19 ms and the
//! 30 Hz physics/camera quantum — which steps on the first frame whose elapsed
//! time reaches 1/30 s — landed anywhere from 33 to 60 ms apart. The same
//! window under the DX12 backend paces every frame at the vblank (median 6.05
//! ms, p95 6.6, max 12 at 165 Hz), which is what a vsync'd loop is supposed to
//! do. Measured with `present-probe` (`acre/src/bin`), which is also the
//! gate: `present-probe --gate` fails when FIFO's p95 period exceeds 1.5x the
//! refresh period, and does fail with this preference removed.
//!
//! A platform measurement, not a spec claim, and the backend preference stands
//! whatever retail does: A·R106 has since answered the presentation question
//! (`specs/render/pipeline.md` §3.10 — windowed retail presents
//! `D3DPRESENT_INTERVAL_IMMEDIATE`, one back buffer, DISCARD, no limiter), and
//! `present_mode` at the foot of this file implements it. The burst is a
//! property of the Vulkan swapchain, not of the mode we ask it for, so DX12
//! remains the preference under an unsynced present too — see the unsynced
//! budget in `present-probe`.
//!
//! **Superseded as the default by ADR 0005 D7 (amended 2026-10-05):** after the
//! backend scoreboard (`b251bdf7`) the Windows default is VULKAN, with DX12 then every
//! backend as the no-adapter fallbacks ([`instance_with_adapter`]); DX12 stays one
//! `GraphicsBackend` / `ACRE_WGPU_BACKEND` choice away.

/// **Item AI1 — ADR 0005 D7:** `acre.ini`'s `GraphicsBackend`, handed in once at
/// start-up by the binary (this crate reads no user file) before the first
/// [`instance`] call. Unset = the Windows default below.
static PREFERRED: std::sync::OnceLock<wgpu::Backends> = std::sync::OnceLock::new();

/// Record `acre.ini`'s `GraphicsBackend` (D7). The first call wins; it must come
/// before [`instance`] is first asked for, or the instance keeps the default.
pub fn set_preferred(backends: wgpu::Backends) {
    let _ = PREFERRED.set(backends);
}

/// The backends to enumerate, in wgpu's own preference order within the set.
///
/// `ACRE_WGPU_BACKEND` overrides for diagnosis: `dx12`, `vulkan`, `gl`, `all`.
/// Otherwise `acre.ini`'s `GraphicsBackend` ([`set_preferred`], ADR 0005 D7), else
/// Vulkan alone on Windows (D7's default; a choice that yields no adapter falls back
/// — see [`instance_with_adapter`]), and everything elsewhere.
pub fn backends() -> wgpu::Backends {
    match std::env::var("ACRE_WGPU_BACKEND").as_deref() {
        Ok("dx12") => wgpu::Backends::DX12,
        Ok("vulkan") => wgpu::Backends::VULKAN,
        Ok("gl") => wgpu::Backends::GL,
        Ok("all") => wgpu::Backends::all(),
        _ => match PREFERRED.get() {
            Some(&b) => b,
            None if cfg!(windows) => wgpu::Backends::VULKAN,
            None => wgpu::Backends::all(),
        },
    }
}

/// The instance every device in the client comes from — **one per process**.
///
/// It is memoized (`wgpu::Instance` is a cheap `Arc` clone) so that every
/// device in the process is created from the SAME instance. That is what makes
/// a `wgpu::Device` a sound cache key in [`crate::pipelines`]: a device's
/// identity is its instance-local id (`CoreDevice => .id`), so two devices from
/// two DIFFERENT instances can share an id and collide — which would hand one
/// device's pipelines to another and panic with `BindGroupLayout does not
/// exist`. From one instance every live device has a distinct id, so the HH2
/// pipeline cache never crosses devices.
/// **Item PF1** — the instance flags: wgpu's defaults, and in a release build
/// `DISCARD_HAL_LABELS` — the backend never names its resources. Debug names are a
/// diagnostic for a graphics debugger and reach no pixel; FP3 found the DX12 backend
/// re-naming the swapchain texture on every present (0.14 ms a frame).
pub fn instance_flags() -> wgpu::InstanceFlags {
    let flags = wgpu::InstanceFlags::default();
    if cfg!(debug_assertions) {
        flags
    } else {
        flags | wgpu::InstanceFlags::DISCARD_HAL_LABELS
    }
}

/// **Item MM1** — the smallest device-memory block wgpu's allocator takes: 4 MiB, the floor
/// gpu-allocator 0.27 clamps every block size to (`AllocationSizes::new`, 4–256 MiB, a multiple of
/// 4 MiB). wgpu 25's D3D12 backend reads `MemoryHints::Manual`'s range START as the GPU-only
/// block and half of it as the CPU-visible block (clamped up to 4 MiB); the Vulkan backend takes
/// the range as gpu-alloc's first and last free-list chunk.
pub const DEVICE_BLOCK_BYTES: u64 = 4 * 1024 * 1024;

/// **Item MM1 — `world/memory.md` §3.6 X3 / §3.3 item 9:** retail makes every device object
/// with its own create call, sized to the object, and keeps no reserved-but-empty device heap.
/// wgpu sub-allocates from blocks it reserves; the default (`MemoryHints::Performance`) reserves
/// 256 MiB GPU-only and 64 MiB CPU-visible blocks (DM3: 2,148 MB in 17 blocks for 1,124 MB
/// allocated). Here the blocks are the 4 MiB floor, so an object larger than a block takes a
/// DEDICATED heap of its own size (gpu-allocator's `size > memblock_size` arm) and the empty
/// remainder of the shared blocks is bounded by the 4 MiB granule. The descriptor every device
/// in the process is created with.
///
/// **Item MM7** (`world/memory.md` §3.1 step 6, §3.6 M2 / M3): a DXT texture's device copy is
/// its chain in the record's own block format, so the device asks for
/// [`wgpu::Features::TEXTURE_COMPRESSION_BC`] wherever `adapter` offers it (every desktop
/// D3D12 / Vulkan / Metal adapter does); without it the upload takes the declared fallback
/// ([`crate::sampling::upload_dxt_chain`]).
pub fn device_descriptor(adapter: &wgpu::Adapter) -> wgpu::DeviceDescriptor<'static> {
    wgpu::DeviceDescriptor {
        required_features: adapter.features() & wgpu::Features::TEXTURE_COMPRESSION_BC,
        memory_hints: wgpu::MemoryHints::Manual {
            suballocated_device_memory_block_size: DEVICE_BLOCK_BYTES..DEVICE_BLOCK_BYTES,
        },
        ..Default::default()
    }
}

pub fn instance() -> wgpu::Instance {
    static INSTANCE: std::sync::OnceLock<wgpu::Instance> = std::sync::OnceLock::new();
    INSTANCE
        .get_or_init(|| {
            wgpu::Instance::new(&wgpu::InstanceDescriptor {
                backends: backends(),
                flags: instance_flags(),
                ..Default::default()
            })
        })
        .clone()
}

/// The instance, plus the fallback: if the preferred backend enumerates no
/// adapter at all, try the next rather than fail — ADR 0005 D7: Vulkan, then DX12,
/// then every backend; any other choice, then every backend.
///
/// The resolved instance (preferred or fallback) is memoized too, for the same
/// one-instance-per-process reason as [`instance`].
pub fn instance_with_adapter() -> wgpu::Instance {
    static RESOLVED: std::sync::OnceLock<wgpu::Instance> = std::sync::OnceLock::new();
    RESOLVED
        .get_or_init(|| {
            let inst = instance();
            if !inst.enumerate_adapters(backends()).is_empty() {
                return inst;
            }
            let make = |backends| {
                wgpu::Instance::new(&wgpu::InstanceDescriptor {
                    backends,
                    flags: instance_flags(),
                    ..Default::default()
                })
            };
            if cfg!(windows) && backends() == wgpu::Backends::VULKAN {
                let dx12 = make(wgpu::Backends::DX12);
                if !dx12.enumerate_adapters(wgpu::Backends::DX12).is_empty() {
                    return dx12;
                }
            }
            if backends() == wgpu::Backends::all() {
                inst
            } else {
                make(wgpu::Backends::all())
            }
        })
        .clone()
}

// ---------------------------------------------------------------------------
// Presentation: which present mode the window asks the swapchain for.
// ---------------------------------------------------------------------------

/// Retail's two `Display.*` preferences that reach the swap chain, and the only
/// two that do: `specs/render/pipeline.md` §3.10.5 — `Resolution` sizes the back
/// buffer, `RefreshRate` is the fullscreen rate, and `TripleBuffering` /
/// `Antialiasing` are dead (registered nowhere, read nowhere).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DisplayPrefs {
    /// `Display.FullScreen`. Retail seeds it `true` with an explicit `MOV
    /// byte,1`; we present in a window until the Display page can flip it.
    pub full_screen: bool,
    /// `Display.SyncToRefresh` (`FSSyncToDisplayRefresh` at the swap chain).
    /// Its compiled-in default is `false` — its byte has two loads, the
    /// registration `PUSH`, and no store (§3.10.5, which corrects
    /// `ui/widgets.md` §4.11).
    pub sync_to_refresh: bool,
}

/// **The hook.** The single place the future Display options page reaches the
/// swap chain: when `ui/widgets.md` §4.11's page lands it returns the two live
/// preferences here, and `present_mode` below turns them into retail's answer
/// with nothing else changed. The ruling of 2026-09-10: leave it uncapped and
/// build the option when Options comes — the retail Config
/// page carries "Full Screen" and "Sync with Refresh Rate" as separate boxes,
/// which is exactly this pair.
///
/// Item OP3: the stored `Display.SyncToRefresh`, read at the device's creation and again by
/// every `ChangePresentation`. `full_screen` is left false: under ADR 0005 D5 a window and full
/// screen choose the same present mode (item FS1 serves full screen, `acre::play::win32`).
pub fn display_prefs(sync_to_refresh: bool) -> DisplayPrefs {
    DisplayPrefs {
        full_screen: false,
        sync_to_refresh,
    }
}

/// Unsynced modes in the order we want them, most like `IMMEDIATE` first.
///
/// `Immediate` is the literal equivalent — present on demand, tear. `Mailbox`
/// is the next nearest: it never blocks the loop on the display either, it just
/// drops the frames the display does not get to. `AutoNoVsync` is wgpu's own
/// "whichever of those two you have".
const UNSYNCED: [wgpu::PresentMode; 3] = [
    wgpu::PresentMode::Immediate,
    wgpu::PresentMode::Mailbox,
    wgpu::PresentMode::AutoNoVsync,
];

/// The present mode for a surface, from retail's law.
///
/// `specs/render/pipeline.md` §3.10.2: `RenderDeviceD3D::SetupPresentation`
/// writes `PresentationInterval = D3DPRESENT_INTERVAL_IMMEDIATE`, and **only
/// the fullscreen arm** replaces it — with `INTERVAL_ONE` on any real driver,
/// and then back to `IMMEDIATE` when `FSSyncToDisplayRefresh` is false and the
/// caps carry the `IMMEDIATE` bit. So:
///
/// - windowed: **never vsync**, whatever the checkbox says;
/// - fullscreen: vsync iff `Display.SyncToRefresh`.
///
/// **ADR 0005 D5 (2026-09-28) diverges from the windowed half:** *Sync with
/// Refresh Rate* selects the synced mode in a window too — retail's windowed arm ignores
/// the checkbox, a dead control on today's systems. So: vsync iff `Display.SyncToRefresh`.
///
/// There is no frame limiter anywhere in retail's loop either — `DoFrameSleep`
/// is `Sleep(0)` while the app is active (§3.10.1) — so an unsynced acre loop
/// running at whatever rate the machine allows *is* the parity answer, not an
/// oversight. The physics/camera sweep is gated at 1/30 s independently
/// (`physics/frame.md` §3.4), and it is the fixed-60-Hz present that lands on
/// that law's bad row, not an uncapped one.
///
/// `supported` is the surface's own `present_modes`. `Fifo` is the one mode
/// wgpu guarantees, so it is the last resort; taking it is a divergence forced
/// by the surface rather than a choice, and the caller says so.
/// [DERIVED — platform] `render/pipeline.md` §3.10.2: retail's windowed present is IMMEDIATE.
pub fn present_mode(supported: &[wgpu::PresentMode], prefs: DisplayPrefs) -> wgpu::PresentMode {
    // ADR 0005 D5: the synced arm for a window as well as full screen. `Fifo` is always
    // supported.
    if prefs.sync_to_refresh {
        return wgpu::PresentMode::Fifo;
    }
    UNSYNCED
        .iter()
        .copied()
        .find(|m| supported.contains(m))
        .unwrap_or(wgpu::PresentMode::Fifo)
}

/// The swap chain's `desired_maximum_frame_latency` — **3** (`render/pipeline.md` §3.10.10
/// CLIENT 2, item PP3): retail makes a plain D3D9 device, never 9Ex, so it never sets a frame
/// latency and runs at the driver's default queue, "typically 3" (§3.10.10 (3), INFERRED from the
/// runtime docs). wgpu's `get_default_config` gives 2, so the caller sets this explicitly. Under
/// DX12 it is `SetMaximumFrameLatency(3)` on a flip-model chain of 4 buffers, and the back-pressure
/// is a wait in `get_current_texture` at the frame's START, where retail's is `Flip`'s
/// `DONOTWAIT` spin at its END — a pair compares retail's `Present` against our acquire +
/// present summed.
///
/// §3.10.10's DECLARED table — what wgpu cannot express (each a visible-or-not consequence, stated):
/// [DERIVED — platform: §3.10.10 DECLARED row 1 — retail's `BackBufferCount` 1 with a
/// `D3DSWAPEFFECT_DISCARD` blit is a DX12 flip-model chain of latency + 1 buffers here; nothing
/// on screen differs, the count of buffers in memory does.]
/// [DERIVED — platform: §3.10.10 DECLARED row 2 — retail's `DONOTWAIT` re-issue is a CPU spin in
/// `Flip`; ours is a kernel wait in `acquire` — the same wall time per frame, retail burns a core
/// while it waits and we do not, and the stall sits at the other end of the frame.]
/// [DERIVED — platform: §3.10.10 DECLARED row 3 — retail's queue depth is the driver's default,
/// so a per-program control-panel override changes it; ours is pinned by this constant.]
/// [DERIVED — platform: §3.10.10 DECLARED row 4 — `CreateDevice`'s `0x106` (FPU_PRESERVE |
/// MULTITHREADED | DISABLE_DRIVER_MANAGEMENT) has no wgpu counterpart; x87 precision is §3.10.4's,
/// kept by f64 arithmetic.]
pub const MAX_FRAME_LATENCY: u32 = 3;

/// True when `present_mode` returned a synced mode — the caller prints it, and
/// the pacing gate judges the two cases against different budgets.
pub fn is_synced(mode: wgpu::PresentMode) -> bool {
    matches!(
        mode,
        wgpu::PresentMode::Fifo | wgpu::PresentMode::FifoRelaxed | wgpu::PresentMode::AutoVsync
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use wgpu::PresentMode::*;

    #[test]
    fn windowed_syncs_with_the_checkbox_adr_0005_d5() {
        // §3.10.2: retail's windowed arm ignores SyncToRefresh; ADR 0005 D5
        // (2026-09-28) makes the checkbox work in a window too.
        for (sync, want) in [(false, Immediate), (true, Fifo)] {
            let prefs = DisplayPrefs {
                full_screen: false,
                sync_to_refresh: sync,
            };
            assert_eq!(present_mode(&[Fifo, Mailbox, Immediate], prefs), want);
        }
    }

    #[test]
    fn fullscreen_syncs_only_when_the_preference_is_set() {
        let on = DisplayPrefs {
            full_screen: true,
            sync_to_refresh: true,
        };
        let off = DisplayPrefs {
            full_screen: true,
            sync_to_refresh: false,
        };
        assert_eq!(present_mode(&[Fifo, Mailbox, Immediate], on), Fifo);
        assert_eq!(present_mode(&[Fifo, Mailbox, Immediate], off), Immediate);
    }

    #[test]
    fn falls_back_to_the_nearest_unsynced_mode() {
        let prefs = display_prefs(false);
        // Immediate present: taken.
        assert_eq!(present_mode(&[Fifo, Mailbox, Immediate], prefs), Immediate);
        // No Immediate: Mailbox is the nearest — it does not block on the
        // display either.
        assert_eq!(present_mode(&[Fifo, Mailbox], prefs), Mailbox);
        // Neither: wgpu's own pick of the two.
        assert_eq!(present_mode(&[Fifo, AutoNoVsync], prefs), AutoNoVsync);
        // A surface with nothing unsynced at all leaves only the guaranteed
        // mode — a divergence the surface forces.
        assert_eq!(present_mode(&[Fifo], prefs), Fifo);
        assert_eq!(present_mode(&[], prefs), Fifo);
    }

    #[test]
    fn the_hook_states_what_the_client_does_today() {
        // `full_screen` unconsulted (ADR 0005 D5), and the stored SyncToRefresh — its compiled-in default false (§3.10.5).
        assert_eq!(
            display_prefs(false),
            DisplayPrefs {
                full_screen: false,
                sync_to_refresh: false
            }
        );
    }

    #[test]
    fn synced_and_unsynced_are_told_apart() {
        for m in [Fifo, FifoRelaxed, AutoVsync] {
            assert!(is_synced(m), "{m:?}");
        }
        for m in [Immediate, Mailbox, AutoNoVsync] {
            assert!(!is_synced(m), "{m:?}");
        }
    }
}

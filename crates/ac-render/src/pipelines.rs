//! A device-lifetime cache of wgpu render pipelines and the layouts, shader
//! and samplers they are built from — **item HH2**.
//!
//! `render/pipeline.md` §3.7: retail is fixed-function Direct3D 9. It sets the
//! device states once (`SetDefaultD3DStates`, then the per-frame `BeginScene`
//! states of §3.7.1/§3.7.2) and builds NOTHING per cell crossing — a landblock,
//! a doorway or a dynamics rebuild reuses the one pipeline the device already
//! holds. A `wgpu::RenderPipeline` has no retail counterpart; it is this
//! client's stand-in for that device state, and building one costs ~29 ms
//! (`create_render_pipeline`). Before HH2 every `StaticsRenderer`,
//! `TerrainRenderer` and `PortalStamp` built its own on construction, so a
//! crossing that rebuilt the cells renderer and the two doorway stamps, and the
//! dynamics tick that rebuilt `set_dynamics`, each paid it two or more times.
//!
//! So the pipelines — and the shader, bind-group layouts, pipeline layout and
//! samplers they need, none of which depend on the scene — are built **once per
//! `(device, target format, family)` and shared for the life of the device**.
//! A renderer constructed on a crossing then pays only for its own textures and
//! bind groups; the pipeline is an `Arc` clone. This is a PLATFORM MAPPING
//! (ADR 0009 §4's impossible class): it changes no state, no format and no
//! shader, so every drawn pixel is identical — it only stops rebuilding a thing
//! retail never rebuilds.
//!
//! [DERIVED — platform] a `wgpu::RenderPipeline` maps retail's fixed-function
//! D3D9 device state (`render/pipeline.md` §3.7): built once per (device,
//! target format), shared for the device's life, never per crossing. Wrong →
//! a render gate reddens (a mismatched state or a stale pipeline changes
//! pixels); right → identical pixels, no per-crossing pipeline build. The
//! platform-kind row in the client's derived-readings ledger (§4) records it.
//!
//! The cache holds a **clone of the `Device`** as its key, which keeps that
//! device (and its handful of small pipeline objects) alive until the process
//! exits. A device is long-lived and there are one or two of them, so the cost
//! is negligible and, because the key keeps the device alive, a cached pipeline
//! is never handed out for a device that has been dropped.

use std::any::{Any, TypeId};
use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};

type Key = (wgpu::Device, wgpu::TextureFormat, u64, TypeId);

#[allow(clippy::type_complexity)]
static CACHE: OnceLock<Mutex<HashMap<Key, Arc<dyn Any + Send + Sync>>>> = OnceLock::new();

/// The one family of type `T` for `(device, format)`, built once and shared.
///
/// `build` runs at most once per `(device, format, T)`; every later call — on
/// another renderer constructed at a crossing — returns an `Arc` clone of the
/// same family. `T` is a renderer's pipeline family (its shader, layouts,
/// samplers and the pipeline(s) built from them); it may hold interior
/// mutability (a `Mutex` over a lazily grown pipeline map) since the family
/// itself is shared immutably.
pub fn family<T: Send + Sync + 'static>(
    device: &wgpu::Device,
    format: wgpu::TextureFormat,
    build: impl FnOnce() -> T,
) -> Arc<T> {
    family_keyed(device, format, 0, build)
}

/// [`family`] with one more key word — a family whose samplers follow a
/// preference (`crate::sampling::TexturePrefs::key`, WL2) is one family per
/// preference value, never a shared one rebuilt.
pub fn family_keyed<T: Send + Sync + 'static>(
    device: &wgpu::Device,
    format: wgpu::TextureFormat,
    variant: u64,
    build: impl FnOnce() -> T,
) -> Arc<T> {
    let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    let key = (device.clone(), format, variant, TypeId::of::<T>());
    let mut map = cache.lock().expect("pipeline cache poisoned");
    let entry = map
        .entry(key)
        .or_insert_with(|| Arc::new(build()) as Arc<dyn Any + Send + Sync>);
    entry
        .clone()
        .downcast::<T>()
        .expect("one TypeId maps to one family type")
}

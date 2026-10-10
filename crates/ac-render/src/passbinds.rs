//! **Item RR2 — the world pass's ONE state shadow** (`render/pipeline.md` §3.10.9.1 (e)): retail's
//! `RenderDeviceD3D` keeps one device-wide shadow behind its setters and sends a state only when
//! it differs from the shadow. This is that shadow for a `record_world` render pass, shared by
//! every recorder that records into it (the terrain, the doorway stamps, each statics renderer,
//! the sky): a pipeline, a bind group per slot, the vertex and index buffers, the viewport and the
//! scissor are set on the pass only when the shadow does not already hold that value. A
//! renderer switch therefore re-sends only what differs; the draws, their order and every word
//! they read are unchanged.
//!
//! CLIENT paragraph, §3.10.9.1: retail's five unfiltered leaks (the sampler five, `ZENABLE`, the
//! FVF and the D3DX binds) carry values that belong in a pipeline or bind-group key; here they ARE
//! the pipeline and the material's groups, so they go through the same compare and are never
//! re-sent unchanged.
//!
//! Platform note: the shadow holds a clone of each bound object (an `Arc`), compared by
//! wgpu's identity; wgpu keeps a bound group across `set_pipeline` (its binder re-checks the
//! layouts at the draw), so identity is exactly what the pass holds. A pass [`begin_pass`] opens
//! starts with an empty shadow (wgpu's own defaults are never assumed). Outside `record_world`
//! nothing is tracked: every set is sent, as before (a viewport, the tunnel, a probe). Every set
//! inside a tracked pass MUST come through here, or the shadow is stale.

use std::cell::RefCell;

/// The tracked pass's bound state; `None` in a field = not yet set in this pass.
#[derive(Default)]
struct Shadow {
    pipeline: Option<wgpu::RenderPipeline>,
    groups: [Option<wgpu::BindGroup>; 4],
    vertex: Option<wgpu::Buffer>,
    index: Option<(wgpu::Buffer, wgpu::IndexFormat)>,
    viewport: Option<[u32; 6]>,
    scissor: Option<(u32, u32, u32, u32)>,
}

thread_local! {
    /// The tracked pass now open on this thread; `None` when none is.
    static SHADOW: RefCell<Option<Shadow>> = const { RefCell::new(None) };
}

/// A new tracked pass is open: nothing is bound yet.
pub fn begin_pass() {
    SHADOW.with(|s| *s.borrow_mut() = Some(Shadow::default()));
}

/// Held for `record_world`'s body: when it drops, no pass is tracked (and the shadow's clones
/// are released).
pub struct Tracked;

impl Drop for Tracked {
    fn drop(&mut self) {
        SHADOW.with(|s| *s.borrow_mut() = None);
    }
}

/// `true` when the value must be sent: no tracked pass, or the shadow holds something else (the
/// shadow then takes `value`).
fn changed<T: PartialEq + Clone>(
    field: impl FnOnce(&mut Shadow) -> &mut Option<T>,
    value: &T,
) -> bool {
    SHADOW.with(|s| match s.borrow_mut().as_mut() {
        None => true,
        Some(sh) => {
            let f = field(sh);
            if f.as_ref() == Some(value) {
                false
            } else {
                *f = Some(value.clone());
                true
            }
        }
    })
}

/// `set_pipeline`, unless the shadow already holds `p`.
pub fn pipeline(pass: &mut wgpu::RenderPass<'_>, p: &wgpu::RenderPipeline) {
    if changed(|s| &mut s.pipeline, p) {
        pass.set_pipeline(p);
    }
}

/// `set_bind_group(index, g, &[])`, unless the shadow's slot `index` already holds `g`.
pub fn group(pass: &mut wgpu::RenderPass<'_>, index: u32, g: &wgpu::BindGroup) {
    if changed(|s| &mut s.groups[index as usize], g) {
        pass.set_bind_group(index, g, &[]);
    }
}

/// `set_vertex_buffer(0, b.slice(..))`, unless the shadow already holds `b`.
pub fn vertex(pass: &mut wgpu::RenderPass<'_>, b: &wgpu::Buffer) {
    if changed(|s| &mut s.vertex, b) {
        pass.set_vertex_buffer(0, b.slice(..));
    }
}

/// `set_index_buffer(b.slice(..), format)`, unless the shadow already holds both.
pub fn index(pass: &mut wgpu::RenderPass<'_>, b: &wgpu::Buffer, format: wgpu::IndexFormat) {
    if changed(|s| &mut s.index, &(b.clone(), format)) {
        pass.set_index_buffer(b.slice(..), format);
    }
}

/// `set_viewport`, unless the shadow already holds the same six words.
pub fn viewport(pass: &mut wgpu::RenderPass<'_>, x: f32, y: f32, w: f32, h: f32) {
    let key = [x, y, w, h, 0.0f32, 1.0].map(f32::to_bits);
    if changed(|s| &mut s.viewport, &key) {
        pass.set_viewport(x, y, w, h, 0.0, 1.0);
    }
}

/// `set_scissor_rect`, unless the shadow already holds `r`.
pub fn scissor(pass: &mut wgpu::RenderPass<'_>, r: (u32, u32, u32, u32)) {
    if changed(|s| &mut s.scissor, &r) {
        pass.set_scissor_rect(r.0, r.1, r.2, r.3);
    }
}

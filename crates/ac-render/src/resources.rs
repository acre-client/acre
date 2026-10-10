//! **Item MM11 — `GraphicsResource::s_Resources`, the one resource list** (`world/memory.md` S9;
//! `dat/texture.md` §3.6.1 (j) item 6 and its CLIENT paragraph; `render/pipeline.md` §3.10.5.1 (c)).
//!
//! Every texture record ([`crate::material::TexRecord`], retail's `ImgTex`) and every surface
//! (a [`crate::material::Material`] and a landscape composite, retail's `CSurface`) links itself
//! here when it is made and out when it is destroyed. The order law is retail's: the link
//! APPENDS (slot `m_num`, `LinkResource`), the unlink moves the LAST entry into the freed slot
//! (`UnlinkResource`). A texture-detail flush walks the list twice in index order, restarting at
//! 0 after every success: [`purge_resources`] (step 2) and [`restore_lost_resources`] (step 3 —
//! only the surfaces are `AutoRestore`). Each surface's restore arm stores its scale into
//! `fCurrentTextureScale` ([`crate::material::set_texture_scale`]) as §3.6.1 (j) item 6's table
//! says, so the value a plain texture is rebuilt at in the frame of the change is the one the
//! walk's last writing call left.
//!
//! Ours, not retail's: a landscape composite is ONE entry (its surface) — its image is the
//! scene's and its device copy the terrain pool's, neither a record here; a surface's purge keeps
//! its link on its texture (the record itself is purged through its own entry).

use crate::material::TexCore;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

/// `CSurface::RestoreLostSurface`'s arm for one surface — decided when the surface's load
/// completes (`InitEnd`), by its handler.
#[derive(Debug)]
pub enum SurfaceRestore {
    /// `type & 6 == 0`: `RestoreLostSurface` is not called; nothing is stored.
    Untextured,
    /// Handler 1 (a non-paletted DAT texture): `fCurrentTextureScale = fRGBATextureScale`, then
    /// `DBObj::Get` of the same texture — still lost; nothing is rebuilt here.
    Database,
    /// Handler 2 (palette-shifted): `RestorePalShiftSurface` — the clipmap scale (type bit 0x4)
    /// or the indexed scale, then `CreateCombinedTexture`: the combined texture re-made at it.
    PalShift {
        clipmap: bool,
        texture: Arc<TexCore>,
    },
    /// Handler 3 (texture merge): `fCurrentTextureScale = FULL_RES`, then
    /// `TexMerge::RestoreSurface` — the composite of this cell code re-baked at the new edge.
    TexMerge { code: u32 },
}

/// A surface's own state in the list: its lost flag (+0x08) and its restore arm.
#[derive(Debug, Default)]
pub struct SurfaceState {
    lost: AtomicBool,
    restore: OnceLock<SurfaceRestore>,
}

#[derive(Clone)]
enum Res {
    Texture(Arc<TexCore>),
    Surface(Arc<SurfaceState>),
}

impl Res {
    fn lost(&self) -> bool {
        match self {
            Res::Texture(t) => t.is_lost(),
            Res::Surface(s) => s.lost.load(Relaxed),
        }
    }
}

struct Entry {
    res: Res,
    /// The resource's index (+0x24), rewritten when the unlink moves the entry.
    slot: Arc<AtomicUsize>,
}

static RESOURCES: Mutex<Vec<Entry>> = Mutex::new(Vec::new());

fn list() -> std::sync::MutexGuard<'static, Vec<Entry>> {
    RESOURCES.lock().unwrap_or_else(PoisonError::into_inner)
}

/// One resource's link in the list: made by its constructor, dropped with it.
pub struct ResourceLink {
    slot: Arc<AtomicUsize>,
    surface: Option<Arc<SurfaceState>>,
}

impl std::fmt::Debug for ResourceLink {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ResourceLink")
            .field("slot", &self.slot.load(Relaxed))
            .finish()
    }
}

impl ResourceLink {
    fn link(res: Res, surface: Option<Arc<SurfaceState>>) -> ResourceLink {
        let mut v = list();
        let slot = Arc::new(AtomicUsize::new(v.len()));
        v.push(Entry {
            res,
            slot: Arc::clone(&slot),
        });
        ResourceLink { slot, surface }
    }

    /// An `ImgTex`'s link (the `GraphicsResource` constructor).
    pub(crate) fn texture(core: &Arc<TexCore>) -> ResourceLink {
        ResourceLink::link(Res::Texture(Arc::clone(core)), None)
    }

    /// A `CSurface`'s link — its constructor, the one `SetAutoRestore(1)` caller. Its restore
    /// arm is set when its load completes ([`Self::set_restore`]).
    pub fn surface() -> ResourceLink {
        let s = Arc::new(SurfaceState::default());
        ResourceLink::link(Res::Surface(Arc::clone(&s)), Some(s))
    }

    /// The surface's restore arm, decided by `InitEnd` (first set wins; a texture link ignores it).
    pub fn set_restore(&self, r: SurfaceRestore) {
        if let Some(s) = &self.surface {
            let _ = s.restore.set(r);
        }
    }
}

impl Drop for ResourceLink {
    /// `UnlinkResource`: the LAST entry moves into the freed slot.
    fn drop(&mut self) {
        let gone = {
            let mut v = list();
            let i = self.slot.load(Relaxed);
            if i >= v.len() {
                return;
            }
            let gone = v.swap_remove(i);
            if let Some(moved) = v.get(i) {
                moved.slot.store(i, Relaxed);
            }
            gone
        };
        // The entry's own references drop outside the list's lock.
        drop(gone);
    }
}

/// The first entry at index `from` or later that `pick` takes, with its index — one lock, no
/// call made under it.
fn next(from: usize, pick: impl Fn(&Res) -> bool) -> Option<(usize, Res)> {
    let v = list();
    (from..v.len())
        .find(|&j| pick(&v[j].res))
        .map(|j| (j, v[j].res.clone()))
}

/// The list's length (the census).
pub fn count() -> usize {
    list().len()
}

/// **`GraphicsResource::PurgeResources`** (`render/pipeline.md` §3.10.5.1 (c) step 2): every
/// resource not already lost gets its purge; a true answer marks it lost and restarts the walk
/// at index 0. A texture frees its device copy and — a plain DAT texture — its CPU copy's texels
/// ([`TexCore::purge`]); a surface is marked lost. Answers how many were purged.
pub fn purge_resources() -> usize {
    let (mut i, mut n) = (0, 0);
    while let Some((j, res)) = next(i, |r| !r.lost()) {
        let purged = match &res {
            Res::Texture(t) => t.purge(),
            Res::Surface(s) => {
                s.lost.store(true, Relaxed);
                true
            }
        };
        if purged {
            n += 1;
            i = 0;
        } else {
            i = j + 1;
        }
    }
    n
}

/// What the restore walk did: the surfaces restored, the restores that failed (still lost),
/// and how many calls stored a scale.
#[derive(Debug, Default, Clone, Copy)]
pub struct RestoreReport {
    pub restored: usize,
    pub failed: usize,
    pub writes: usize,
}

/// **`GraphicsResource::RestoreLostResources`** (§3.10.5.1 (c) step 3; `dat/texture.md` §3.6.1 (j)
/// item 6 *"The walk's last write"*): `i = 0 … m_num − 1`, every entry that is lost AND
/// `AutoRestore` — a surface — gets its restore; a TRUE answer restarts at `i = 0`; a failed one
/// stays lost and is called again on every later pass. Each arm stores its scale as its first
/// act (handler 2 after the indexed fetch): handler 1 the RGBA scale, handler 2 the clipmap or
/// indexed scale and the combined texture re-made at it, handler 3 `FULL_RES` and `texmerge`'s
/// re-bake of the code; an untextured surface stores nothing.
pub fn restore_lost_resources(mut texmerge: impl FnMut(u32) -> bool) -> RestoreReport {
    use crate::material::{
        clipmap_texture_scale, indexed_texture_scale, rgba_texture_scale, set_texture_scale,
    };
    let mut report = RestoreReport::default();
    let mut i = 0;
    while let Some((j, res)) = next(i, |r| matches!(r, Res::Surface(_)) && r.lost()) {
        let Res::Surface(s) = res else {
            unreachable!("picked a surface")
        };
        let ok = match s.restore.get() {
            None | Some(SurfaceRestore::Untextured) => true,
            Some(SurfaceRestore::Database) => {
                set_texture_scale(rgba_texture_scale());
                report.writes += 1;
                true
            }
            Some(SurfaceRestore::PalShift { clipmap, texture }) => {
                set_texture_scale(if *clipmap {
                    clipmap_texture_scale()
                } else {
                    indexed_texture_scale()
                });
                report.writes += 1;
                texture.remake_combined();
                true
            }
            Some(SurfaceRestore::TexMerge { code }) => {
                set_texture_scale(0);
                report.writes += 1;
                texmerge(*code)
            }
        };
        if ok {
            s.lost.store(false, Relaxed);
            report.restored += 1;
            i = 0;
        } else {
            report.failed += 1;
            i = j + 1;
        }
    }
    report
}

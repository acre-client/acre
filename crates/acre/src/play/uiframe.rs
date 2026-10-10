//! `UIElementManager::DrawDirtyRegions` over any set of trees (`ui/widgets.md` §3.1.5, item
//! DD1 / ADR 0013 C1) — the one body the gameplay window and the front end both draw with.
//!
//! Every surface owner a tree's walk finds (its roots and its `0xCD` elements) keeps a
//! retained surface in [`UiQuads`]; a tree that has a [`UiManager`] makes the object when the
//! owner is shown (marked whole when new or resized, §3.1.4) and releases it when it is not
//! (§3.1.5). Each owner's dirty list is swapped out, each rect redrawn by §3.2's per-rect law
//! ([`ac_ui::draw::raster_owner_rect`]) and landed in the surface, and every owner's quad is
//! composited in walk order at its §3.1.1 opacity.

use crate::play::uiquads::{OwnerKey, UiQuads};
use ac_dat::texture::DecodedImage;
use ac_ui::draw::{DrawItem, OwnerSpan, Rect};
use ac_ui::tree::UiManager;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

/// **Item INVUI1** — a tree's draw list as the frame reads it: shared with its retained copy.
pub type SharedList = Arc<Vec<DrawItem>>;

/// **Item INVUI1** — one instrument quad's key, size and place ([`FrameShape`]).
pub type TopShape = (OwnerKey, (u32, u32), (i32, i32));

/// One tree's draw list, tagged, with the manager that holds its objects and marks (`None`
/// for a list the App builds itself — the drag ghosts, redrawn whole). Item INVUI1: the list
/// is SHARED with the tree's retained copy (the HUD's caches), never copied for the frame.
pub struct Chunk<'a> {
    pub tag: u32,
    pub items: SharedList,
    pub mgr: Option<&'a mut UiManager>,
    /// **Item UIFRAME1** — the list's generation: two walks handed the same `Some(g)` under the
    /// same tag are handed the same list, so its owner layout stands ([`draw_owners`]); `None` is
    /// a list built for this walk alone, laid out whole.
    pub generation: Option<u64>,
    /// **Item UIFRAME1** — the owner spans re-derived in this list since the walk before
    /// (one is patched into the kept layout; any other count lays the list out whole).
    pub splices: Vec<Splice>,
}

/// What a frame's draw reads besides the trees.
pub struct FrameInputs<'a> {
    pub surfaces: &'a crate::play::uimedia::UiMedia,
    pub display: (u32, u32),
    /// Rects to mark in an owner beyond its tree's own (the App-moved indicator, a movie
    /// frame), in the owner's surface pixels.
    pub extra: HashMap<OwnerKey, Vec<Rect>>,
    /// Quads drawn on top of every owner, in order (`--debug-line`'s two pieces, not
    /// retail — item DL1).
    pub top: Vec<TopQuad<'a>>,
    /// The Viewport elements whose scene the caller draws into the frame this frame
    /// (`widgets.md` §4.7, item DV1): each one's own object is a hole in the composite —
    /// no surface, nothing rastered or uploaded for it (§3.1.5 item 2: "a rectangle or
    /// viewport object's list is emptied and nothing is drawn").
    pub holes: &'a [u32],
}

/// **Item INVUI1** — what an owner walk drew with besides the trees' lists: the Viewport
/// holes, the display, and each instrument quad's key, size and place. Two frames with the same
/// shape and unmarked lists lay out the same owners at the same places (`widgets.md` §3.1.5).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FrameShape {
    pub holes: Vec<u32>,
    pub display: (u32, u32),
    pub top: Vec<TopShape>,
}

impl FrameShape {
    pub fn of(holes: &[u32], display: (u32, u32), top: &[TopQuad<'_>]) -> FrameShape {
        FrameShape {
            holes: holes.to_vec(),
            display,
            top: top.iter().map(|t| (t.key, t.size, t.at)).collect(),
        }
    }
}

/// One App-rastered piece drawn over the UI at its own size (item DL1: `--debug-line`'s
/// figures and its rows, each sized to its text rather than the display). Its `dirty`
/// rects are uploaded, or the whole of it when its surface is new; otherwise the surface
/// already holds `px`.
pub struct TopQuad<'a> {
    pub key: OwnerKey,
    /// The quad's screen position and size, px.
    pub at: (i32, i32),
    pub size: (u32, u32),
    /// Exactly `size.0 × size.1 × 4` bytes.
    pub px: &'a [u8],
    /// The rects of `px` that differ from what the surface holds, quad-local (item CA2:
    /// the instrument's own dirty rects); empty = unchanged.
    pub dirty: Vec<Rect>,
}

/// Item DL1 (FP1's candidate (b), diagnostics only): one owner's work this frame — the
/// rects it rastered, their pixels, and the bytes it uploaded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OwnerCost {
    pub key: OwnerKey,
    /// The owner's surface size.
    pub size: (u32, u32),
    pub rects: u32,
    pub raster_px: u64,
    pub upload_bytes: u64,
}

/// **The frame's object sync for one tree** (`widgets.md` §3.1.4 / §3.1.5): every owner the
/// walk found visible gets `sync_object` (made at its SHOW at its box then, or refused over
/// the 2048 px cap — items VP2, PP2; a refused owner stays refused through any resize or drag
/// until its next show), every other owner's object is released. Answers the REFUSED
/// owners — the spans [`ac_ui::draw::without_owners`] drops. The window frame
/// ([`draw_owners`]) and the captures (`App::compose_hud`, the front end's) run the same
/// sync, so a picture and the screen agree on which owner has a surface.
///
/// **Item UT2:** `graphic` answers a decoded image's size by DID — a mode-2 owner's region
/// Graphic sizes its surface (`widgets.md` §3.1.6 (a)); [`region_graphics`] names the DIDs a
/// caller decodes first.
pub fn sync_owners(
    m: &mut UiManager,
    found: &[OwnerSpan<'_>],
    graphic: &dyn Fn(u32) -> Option<(i32, i32)>,
) -> HashSet<usize> {
    let live: HashSet<usize> = found
        .iter()
        .map(|s| s.index)
        .filter(|&i| i != usize::MAX)
        .collect();
    let mut refused: HashSet<usize> = HashSet::new();
    for s in found {
        if s.index == usize::MAX {
            continue;
        }
        let g = region_graphic(s).and_then(graphic);
        if !m.sync_object(s.index, true, g) {
            refused.insert(s.index);
        }
    }
    m.release_objects_except(&live);
    refused
}

/// **Item UT2** — an owner's region Graphic: the one image its own region draws (UT1's one
/// image per region), by DID.
fn region_graphic(s: &OwnerSpan<'_>) -> Option<u32> {
    s.items.iter().rev().find_map(|it| match it {
        ac_ui::draw::DrawItem::Image {
            element, surface, ..
        } if *element == s.element => Some(*surface),
        _ => None,
    })
}

/// **Item UT2** — every owner's region Graphic DID — what a caller decodes before
/// [`sync_owners`].
pub fn region_graphics(found: &[OwnerSpan<'_>]) -> Vec<u32> {
    found.iter().filter_map(region_graphic).collect()
}

/// A decoded image's size (a JPEG stream's is not read here).
pub fn decoded_size(d: Option<&Option<DecodedImage>>) -> Option<(i32, i32)> {
    match d {
        Some(Some(DecodedImage::Rgba { width, height, .. })) => {
            Some((*width as i32, *height as i32))
        }
        _ => None,
    }
}

/// **Item UIFRAME1 — one owner of a tree's list, as the last full walk of that list laid it
/// out** (`widgets.md` §3.1.7: the frame re-links each visible owner and tests its dirty list;
/// only a marked owner's items are read). `range` is its `SurfaceBegin` … `SurfaceEnd` in the
/// list, valid while the list's generation is unchanged.
#[derive(Debug, Clone, Copy)]
pub struct OwnerRow {
    pub key: OwnerKey,
    pub range: (usize, usize),
    pub rect: Rect,
    pub opacity: f32,
    pub viewport: bool,
    /// The object's physical surface size (the box when it has no object).
    pub size: (u32, u32),
    /// The object's box when it has one (a difference from `size` is the stretch, item UT1).
    pub quad: Option<(i32, i32)>,
    pub tile: bool,
}

/// **Item UIFRAME1** — a tree's owner rows, at the list generation they were laid out from.
#[derive(Debug, Clone, Default)]
pub struct TreeLayout {
    pub generation: u64,
    pub rows: Vec<OwnerRow>,
}

/// Each owner's `SurfaceBegin` … one past its matching `SurfaceEnd`, in walk (pre-)order —
/// the order [`ac_ui::draw::owner_spans`] answers its spans in.
fn span_ranges(items: &[DrawItem]) -> Vec<(usize, usize)> {
    let mut done: Vec<(usize, usize)> = Vec::new();
    let mut open: Vec<usize> = Vec::new();
    for (k, it) in items.iter().enumerate() {
        match it {
            DrawItem::SurfaceBegin { .. } => {
                done.push((k, items.len()));
                open.push(done.len() - 1);
            }
            DrawItem::SurfaceEnd => {
                if let Some(slot) = open.pop() {
                    done[slot].1 = k + 1;
                }
            }
            _ => {}
        }
    }
    done
}

/// One owner's own span, cut from its range of the list (its nested owners' items left out —
/// the first span of the slice is the owner's, pre-order).
fn span_of(items: &[DrawItem], range: (usize, usize)) -> Option<OwnerSpan<'_>> {
    let end = range.1.min(items.len());
    ac_ui::draw::owner_spans(&items[range.0.min(end)..end])
        .into_iter()
        .next()
}

/// **Item UIFRAME1** — one owner's span re-derived in a kept list: the list's generation before
/// and after, the span's old range and its new length.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Splice {
    pub before: u64,
    pub after: u64,
    pub start: usize,
    pub old_end: usize,
    pub new_len: usize,
}

/// **Item UIFRAME1** — the owners of `items` (a whole list, or one owner's span at `offset` in
/// it) laid out: each synced to its object (`widgets.md` §3.1.4 / §3.1.5; made at its show,
/// refused over the cap — item VP2: a refused owner draws nothing, its nested owners do), and
/// its row taken off the object (item UT1: the surface is the object's size, the quad its box;
/// item UT2: `m_bTile`). An owner the sync made is noted in `made` (item ERASE1).
fn lay_out(
    tag: u32,
    items: &[DrawItem],
    offset: usize,
    mut mgr: Option<&mut UiManager>,
    graphic: &dyn Fn(u32) -> Option<(i32, i32)>,
    made: &mut HashSet<OwnerKey>,
) -> (Vec<OwnerRow>, HashSet<usize>) {
    let found = ac_ui::draw::owner_spans(items);
    // Every owner found is shown — a refused one too (it stays refused until its next show).
    let live: HashSet<usize> = found
        .iter()
        .map(|s| s.index)
        .filter(|&i| i != usize::MAX)
        .collect();
    let mut refused: HashSet<usize> = HashSet::new();
    if let Some(m) = mgr.as_deref_mut() {
        for s in &found {
            if s.index == usize::MAX {
                continue;
            }
            // Item ERASE1 — an owner with no object before the sync: the one it makes is
            // `MakeUIObject`'s, filled whole with `0x00000000` (`widgets.md` §3.2.4 (1) 5).
            let had = m.object_size(s.index).is_some();
            let g = region_graphic(s).and_then(graphic);
            if !m.sync_object(s.index, true, g) {
                refused.insert(s.index);
            } else if !had {
                made.insert((tag, s.index, s.element));
            }
        }
    }
    let mut laid = Vec::with_capacity(found.len());
    for (s, (a, b)) in found.iter().zip(span_ranges(items)) {
        if s.index != usize::MAX && refused.contains(&s.index) {
            continue;
        }
        let m = mgr.as_deref().filter(|_| s.index != usize::MAX);
        let object = m.and_then(|m| Some((m.object_size(s.index)?, m.object_box(s.index)?)));
        let (w, h) = object.map_or((s.rect.w, s.rect.h), |(sz, _)| sz);
        laid.push(OwnerRow {
            key: (tag, s.index, s.element),
            range: (a + offset, b + offset),
            rect: s.rect,
            opacity: s.opacity,
            viewport: s.viewport,
            size: (w.max(1) as u32, h.max(1) as u32),
            quad: object.map(|(_, bx)| bx),
            tile: m.is_some_and(|m| m.object_tile(s.index)),
        });
    }
    (laid, live)
}

/// **Item UIFRAME1** — a kept layout patched for one splice: the spliced owner's rows (it and
/// its nested owners) replaced by its new span's, every later row's range shifted, an owner
/// the new span no longer holds released. False when the owner is not in the layout (the
/// caller lays the list out whole).
fn patch_layout(
    rows: &mut Vec<OwnerRow>,
    sp: &Splice,
    items: &[DrawItem],
    tag: u32,
    mut mgr: Option<&mut UiManager>,
    graphic: &dyn Fn(u32) -> Option<(i32, i32)>,
    made: &mut HashSet<OwnerKey>,
) -> bool {
    let Some(p) = rows.iter().position(|r| r.range.0 == sp.start) else {
        return false;
    };
    let q = p + rows[p..]
        .iter()
        .take_while(|r| r.range.0 >= sp.start && r.range.1 <= sp.old_end)
        .count();
    let end = sp.start + sp.new_len;
    if end > items.len() {
        return false;
    }
    let (fresh, live) = lay_out(
        tag,
        &items[sp.start..end],
        sp.start,
        mgr.as_deref_mut(),
        graphic,
        made,
    );
    if let Some(m) = mgr {
        for gone in &rows[p..q] {
            let i = gone.key.1;
            if i != usize::MAX && !live.contains(&i) {
                m.sync_object(i, false, None);
            }
        }
    }
    let delta = sp.new_len as isize - (sp.old_end - sp.start) as isize;
    for r in &mut rows[q..] {
        r.range.0 = (r.range.0 as isize + delta) as usize;
        r.range.1 = (r.range.1 as isize + delta) as usize;
    }
    rows.splice(p..q, fresh);
    true
}

/// A chunk's tag, generation, splices and manager, as the walk reads them.
type ChunkMeta<'a> = (u32, Option<u64>, Vec<Splice>, Option<&'a mut UiManager>);

/// Draw one frame's owners into `quads`. `viewport` answers a Viewport owner's pixels;
/// `post` may paint into a rect's pixels after the raster (the intro movie's frame).
///
/// **Item UIFRAME1 — the walk is over OWNERS** (`widgets.md` §3.1.7 / §3.1.5): a tree whose
/// list is the one the last walk laid out (the same [`Chunk::generation`]) is not split, synced
/// or re-measured — its owner rows stand; each is re-linked (its quad placed in walk order) and
/// its dirty list taken, and only an owner with a marked rect (or a new surface, or an extra
/// rect) has its items read and rastered. A list built anew is laid out whole, as before.
pub fn draw_owners(
    quads: &mut UiQuads,
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    chunks: Vec<Chunk<'_>>,
    mut inputs: FrameInputs<'_>,
    viewport: &mut dyn FnMut(u32, Rect) -> Option<Vec<u8>>,
) -> Vec<OwnerCost> {
    let mut costs: Vec<OwnerCost> = Vec::new();
    // Item INVUI1: the lists stay whole for the frame; every span borrows its items from them.
    let mut lists: Vec<SharedList> = Vec::with_capacity(chunks.len());
    let mut metas: Vec<ChunkMeta<'_>> = Vec::with_capacity(chunks.len());
    for c in chunks {
        lists.push(c.items);
        metas.push((c.tag, c.generation, c.splices, c.mgr));
    }
    // Every owner of the frame in walk order: its row and the list it lives in.
    let mut rows: Vec<(OwnerRow, usize)> = Vec::new();
    let mut dirty: HashMap<OwnerKey, Vec<Rect>> = HashMap::new();
    let mut mgrs: HashMap<u32, &mut UiManager> = HashMap::new();
    let mut made: HashSet<OwnerKey> = HashSet::new();
    let mut tags: HashSet<u32> = HashSet::new();
    for (li, (tag, generation, splices, mut mgr)) in metas.into_iter().enumerate() {
        let items: &[DrawItem] = &lists[li];
        tags.insert(tag);
        let surfaces = inputs.surfaces;
        let graphic = |d: u32| decoded_size(surfaces.get(&d));
        // Item UIFRAME1: the same list — its owners stand. One splice since the layout (a
        // marked owner's span re-derived, the radar's 40 Hz mark) re-lays only that owner's rows.
        let kept: Option<Vec<OwnerRow>> = generation.and_then(|g| {
            let l = quads.layouts.get(&tag)?;
            if l.generation == g {
                return Some(l.rows.clone());
            }
            match splices.as_slice() {
                [sp] if sp.before == l.generation && sp.after == g => {
                    let mut rows = l.rows.clone();
                    patch_layout(
                        &mut rows,
                        sp,
                        items,
                        tag,
                        mgr.as_deref_mut(),
                        &graphic,
                        &mut made,
                    )
                    .then_some(rows)
                }
                _ => None,
            }
        });
        let laid = match kept {
            Some(rows) => rows,
            None => {
                let (laid, live) = lay_out(tag, items, 0, mgr.as_deref_mut(), &graphic, &mut made);
                // §3.1.5: every owner the walk did not find releases its object.
                if let Some(m) = mgr.as_deref_mut() {
                    m.release_objects_except(&live);
                }
                laid
            }
        };
        // Each owner's dirty list, taken (the swap, §3.1.5).
        if let Some(m) = mgr {
            for r in &laid {
                if r.key.1 != usize::MAX {
                    let d = m.take_dirty(r.key.1);
                    if !d.is_empty() {
                        dirty.insert(r.key, d);
                    }
                }
            }
            mgrs.insert(tag, m);
        }
        match generation {
            Some(g) => {
                quads.layouts.insert(
                    tag,
                    TreeLayout {
                        generation: g,
                        rows: laid.clone(),
                    },
                );
            }
            None => {
                quads.layouts.remove(&tag);
            }
        }
        rows.extend(laid.into_iter().map(|r| (r, li)));
    }
    // A tree not drawn this walk keeps no layout (its owners' surfaces are released below).
    quads.layouts.retain(|t, _| tags.contains(t));
    let mut sizes: Vec<(OwnerKey, (u32, u32))> =
        rows.iter().map(|(r, _)| (r.key, r.size)).collect();
    for t in &inputs.top {
        sizes.push((t.key, t.size));
    }
    // §4.7 / §3.1.5 item 2: a live Viewport's object is the hole, at its screen box.
    let holes: HashMap<OwnerKey, Rect> = rows
        .iter()
        .filter(|(r, _)| r.viewport && inputs.holes.contains(&r.key.2))
        .map(|(r, _)| (r.key, r.rect))
        .collect();
    let fresh = quads.begin_frame(device, &sizes, &holes);
    for key in made.difference(&fresh) {
        quads.clear_local(*key);
    }
    let surfaces = inputs.surfaces;
    for (row, li) in &rows {
        let key = &row.key;
        let mut rects = dirty.remove(key).unwrap_or_default();
        if holes.contains_key(key) {
            // The list is emptied and nothing is drawn (§3.1.5 item 2).
            continue;
        }
        let whole = Rect {
            x: 0,
            y: 0,
            w: row.size.0 as i32,
            h: row.size.1 as i32,
        };
        // Only the surface's own pixels are rastered — a stretched owner's new box is drawn
        // into its old-size surface (§3.1.4, item UT1).
        rects.retain_mut(|r| {
            let x1 = (r.x + r.w).min(whole.w);
            let y1 = (r.y + r.h).min(whole.h);
            r.w = x1 - r.x;
            r.h = y1 - r.y;
            r.w > 0 && r.h > 0
        });
        // A new / recreated surface is drawn whole (§3.1.4 / §3.1.5); so is a list the App
        // builds itself (a drag ghost: no tree to mark it). [DERIVED — `widgets.md` §3.12.8's
        // `m_pDragIcon` is set once per drag; with no tree here it is redrawn whole each frame]
        if fresh.contains(key) || key.1 == usize::MAX {
            ac_ui::dirty::add_dirty_rect(&mut rects, whole);
        }
        for r in inputs.extra.remove(key).unwrap_or_default() {
            ac_ui::dirty::add_dirty_rect(&mut rects, r);
        }
        // Item UIFRAME1: an unmarked owner's items are never read — `DrawHere` runs only for a
        // non-empty list (§3.1.5).
        let span = if rects.is_empty() {
            None
        } else {
            span_of(&lists[*li], row.range).map(|mut s| {
                // Item FX9: the raster a lock wrote into the owner's object (the intro
                // movie, `ui/frontend.md` §3.7.3.2) is the surface's base.
                if key.1 != usize::MAX {
                    if let Some(m) = mgrs.get(&key.0) {
                        s.base = m.object_pixels(key.1).zip(m.object_size(key.1));
                    }
                }
                s
            })
        };
        if let Some(span) = span {
            let mut cost = OwnerCost {
                key: *key,
                size: (whole.w as u32, whole.h as u32),
                rects: 0,
                raster_px: 0,
                upload_bytes: 0,
            };
            for r in rects {
                // Item ERASE1 — `widgets.md` §3.2.4 CLIENT 1–3: the rect starts from the pixels
                // the surface holds; only a `0x51` region in the list clears. A list the App
                // builds itself is redrawn whole every frame in place of being drawn once on a
                // new surface (above), so it starts from that new surface's clear.
                let retained = if key.1 == usize::MAX {
                    Vec::new()
                } else {
                    quads.retained(*key, r)
                };
                // Item INVUI1: the retained pixels move in; each image is a borrow of the
                // decoded surface the media store holds.
                let px = ac_ui::draw::raster_owner_rect(
                    &span,
                    r,
                    retained,
                    &mut |did| surfaces.get(&did).and_then(Option::as_ref),
                    &mut |did| surfaces.font(did),
                    viewport,
                );
                // `m_lastCursor`: each caret the raster drew, recorded on its tree.
                for (el, cr) in ac_ui::draw::take_drawn_carets() {
                    if let Some(m) = mgrs.get_mut(&key.0) {
                        m.note_caret_drawn(key.1, el, cr);
                    }
                }
                cost.rects += 1;
                cost.raster_px += (r.w.max(0) as u64) * (r.h.max(0) as u64);
                cost.upload_bytes += quads.upload(queue, *key, r, &px);
            }
            if cost.rects > 0 {
                costs.push(cost);
            }
        }
        quads.place(
            queue,
            *key,
            (row.rect.x, row.rect.y),
            row.quad,
            row.tile,
            row.opacity,
            inputs.display,
        );
    }
    draw_top(
        quads,
        queue,
        &inputs.top,
        &fresh,
        inputs.display,
        &mut costs,
    );
    // Item MM6: the quad buffers the frame's first draws need, and its placements.
    quads.commit(device, queue);
    costs
}

/// **Item INVUI1 — the unmarked frame** (`widgets.md` §3.1.5: `DrawHere` runs only for a
/// non-empty list): no tree list is walked, no owner synced, rastered or re-placed — every
/// surface, its quad's place and the composite order stand as the last walk left them, and the
/// frame presents that composite. Only the instrument quads (`--debug-line`, not retail) land
/// their own dirty rects; the caller has checked their shape is the last walk's.
pub fn draw_top_only(
    quads: &mut UiQuads,
    queue: &wgpu::Queue,
    top: &[TopQuad<'_>],
    display: (u32, u32),
) -> Vec<OwnerCost> {
    let mut costs = Vec::new();
    draw_top(quads, queue, top, &HashSet::new(), display, &mut costs);
    costs
}

/// The instrument quads drawn over every owner (item DL1), each landing its dirty rects (the
/// whole of it when its surface is `fresh`), placed at its spot.
fn draw_top(
    quads: &mut UiQuads,
    queue: &wgpu::Queue,
    top: &[TopQuad<'_>],
    fresh: &HashSet<OwnerKey>,
    display: (u32, u32),
    costs: &mut Vec<OwnerCost>,
) {
    for t in top {
        let whole = Rect {
            x: 0,
            y: 0,
            w: t.size.0 as i32,
            h: t.size.1 as i32,
        };
        // [DERIVED — platform] Item CA2: an instrument quad (`--debug-line`, not retail) uploads
        // only its own dirty rects — the rows its new raster changed — not its whole surface.
        let rects = if fresh.contains(&t.key) {
            vec![whole]
        } else {
            t.dirty.clone()
        };
        if !rects.is_empty() {
            let mut cost = OwnerCost {
                key: t.key,
                size: t.size,
                rects: 0,
                raster_px: 0,
                upload_bytes: 0,
            };
            for r in rects {
                let bytes = if r == whole {
                    quads.upload(queue, t.key, r, t.px)
                } else {
                    quads.upload(queue, t.key, r, &sub_rect(t.px, t.size.0, r))
                };
                cost.rects += 1;
                cost.raster_px += (r.w.max(0) as u64) * (r.h.max(0) as u64);
                cost.upload_bytes += bytes;
            }
            costs.push(cost);
        }
        quads.place(queue, t.key, t.at, None, false, 1.0, display);
    }
}

/// The pixels of `r` (inside a `w`-wide RGBA image `px`), row by row.
fn sub_rect(px: &[u8], w: u32, r: Rect) -> Vec<u8> {
    let stride = (w * 4) as usize;
    let mut out = Vec::with_capacity((r.w.max(0) * r.h.max(0) * 4) as usize);
    for y in r.y..r.y + r.h {
        let at = y as usize * stride + r.x as usize * 4;
        out.extend_from_slice(&px[at..at + r.w as usize * 4]);
    }
    out
}

/// FP1 (b): one frame's owner work as a log fragment — the totals, then the `top` owners by
/// bytes uploaded (`tag:element WxH rects r px p up KB`).
pub fn describe_costs(costs: &[OwnerCost], top: usize) -> String {
    let rects: u32 = costs.iter().map(|c| c.rects).sum();
    let px: u64 = costs.iter().map(|c| c.raster_px).sum();
    let up: u64 = costs.iter().map(|c| c.upload_bytes).sum();
    let mut v: Vec<&OwnerCost> = costs.iter().collect();
    v.sort_by_key(|c| std::cmp::Reverse(c.upload_bytes));
    let owners: Vec<String> = v
        .iter()
        .take(top)
        .map(|c| {
            format!(
                "{}:{:#010x} {}x{} {}r {}px {:.1}KB",
                c.key.0,
                c.key.2,
                c.size.0,
                c.size.1,
                c.rects,
                c.raster_px,
                c.upload_bytes as f64 / 1024.0
            )
        })
        .collect();
    format!(
        "{} owner(s) drew {rects} rect(s), {px} px, {:.1} KB up [{}]",
        costs.len(),
        up as f64 / 1024.0,
        owners.join("; ")
    )
}

/// FP1 (b): a run of frames' owner work — per owner, the frames it drew in and its mean
/// rects / px / KB per frame of the run, the `top` owners by bytes.
pub fn summarize_costs(frames: &[Vec<OwnerCost>], top: usize) -> Vec<String> {
    let n = frames.len().max(1) as f64;
    let mut by: HashMap<OwnerKey, (OwnerCost, u32)> = HashMap::new();
    for f in frames {
        for c in f {
            let e = by.entry(c.key).or_insert((
                OwnerCost {
                    rects: 0,
                    raster_px: 0,
                    upload_bytes: 0,
                    ..*c
                },
                0,
            ));
            e.0.rects += c.rects;
            e.0.raster_px += c.raster_px;
            e.0.upload_bytes += c.upload_bytes;
            e.1 += 1;
        }
    }
    let mut v: Vec<(OwnerCost, u32)> = by.into_values().collect();
    v.sort_by_key(|(c, _)| std::cmp::Reverse(c.upload_bytes));
    let total: u64 = v.iter().map(|(c, _)| c.upload_bytes).sum();
    let mut out = vec![format!(
        "ui owners over {} frame(s): {:.1} KB uploaded per frame",
        frames.len(),
        total as f64 / 1024.0 / n
    )];
    for (c, k) in v.iter().take(top) {
        out.push(format!(
            "  {}:{:#010x} {}x{}: drew in {k} frame(s); per frame {:.2} rect(s), {:.0} px, {:.1} KB",
            c.key.0,
            c.key.2,
            c.size.0,
            c.size.1,
            f64::from(c.rects) / n,
            c.raster_px as f64 / n,
            c.upload_bytes as f64 / 1024.0 / n
        ));
    }
    out
}

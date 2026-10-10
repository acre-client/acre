//! **Item UM1 — the UI's media under the RENDERSURFACE record cache** (`world/memory.md` §3.2 S1:
//! RENDERSURFACE ideal 100 / max 400; S12: UI media — images, cursors, icons — are RenderSurface
//! records fetched directly, kept *"while an element holds them"*; §3.6 M1: one record cache per
//! DB type, live while linked, then the FIFO with the 30.0 s dwell, no byte budget; X5: no age or
//! byte eviction of anything linked).
//!
//! The records are the decoded surfaces the UI raster reads ([`UiMedia::get`]). **Item UM4 —
//! the links are made at their writes**, never by a frame walk (`ui/widgets.md` §3.2:
//! `SetImageByDID` takes the new record and releases the old, `ClearImage` and the element's
//! destruction release it; `physics/frame.md` §3.7: no per-frame walk over the UI tree):
//!
//! * **the elements** — each write that changes what an element holds (its content icon, a
//!   region image, a runtime image, a state entry, the machine's Image / Anim op, an ItemList's
//!   cell write, creation, destruction, a tree dropped) posts the link made or released to the
//!   UI's one journal (`ac_ui::media::LinkJournal`); [`UiMedia::apply`] turns each post into
//!   `acquire` / `release`;
//! * **the drag ghosts** — [DERIVED — declared] the two ghosts this client draws from its drag
//!   state, not from an element of its own (retail's is a clone element, `MatchElement`
//!   copying the source's image, `framework.md` §3.12.8.1): linked when the drag arms
//!   ([`UiMedia::hold_ghost`]) and released when it ends.
//!
//! A fetch no holder makes ([`UiMedia::fetch`]) is `DBObj::Get` + `Release` in one call: the
//! record parks at once. A record no holder links sits on the free list, and the one FIFO tick
//! ([`UiMedia::use_time`]) drains it past S1's ideal after 30 s (past the maximum the oldest goes
//! at once). [DERIVED — declared] A DID the DAT does not decode is kept as an empty record (the
//! session map's own behaviour), so a holder does not re-read it each frame.
//!
//! **Item UM3 — the UI fonts under the record caches** (`world/memory.md` S12.1; §3.6 M11 / X9):
//! a FONT record (DB type 0x2E) lives in the FONT cache (`dbocache::FONT`, 3 / 15, the same FIFO
//! shape); each of its layers — the foreground, and the background when the record names one —
//! is ONE RENDERSURFACE record of the cache above, kept **A8 at the DAT size** (category 10 keeps
//! the source format, S12.1 item 1; [`SurfaceRecord::A8`]) and **linked** by the font, never
//! copied. The links are taken while a holder links the font (`Font::GetSubObjects`) and dropped
//! the moment its last holder lets go (`ReleaseSubObjects`, S12.1 item 2): a parked font holds no
//! surface, its atlases park on the RENDERSURFACE FIFO, a font revived from its own FIFO re-takes
//! them. The holders are the elements' (`ac_ui::media`'s font holds, posted to the same journal:
//! a FONT DID routes to [`UiMedia::font_link`] / [`UiMedia::font_release`]). No device texture of
//! a UI font exists anywhere: a glyph is a CPU blit into the owner's surface.
//!
//! **Item UM5 — the glyphs' links** (`world/memory.md` S12.1 item 5 (ii)): each Text's glyph
//! list, posted at its text write, is laid out here against the FONT records' character maps
//! ([`UiMedia::apply_glyphs`]): one link per glyph on its font — the element's, or the fallback
//! 0x40000018 for a character the element font lacks (`ui/widgets.md` §4.5.6 item 6) — the old
//! list's links released after the new list's are taken, the whole list released when its Text
//! goes.

use std::collections::HashMap;
use std::sync::Arc;

use ac_dat::container::{Container, DatFile};
use ac_dat::font::Font;
use ac_dat::texture::DecodedImage;
use ac_types::DataId;
use ac_ui::text::{A8Image, FontAtlas, FontLayers, FALLBACK_FONT};
use ac_world::dbocache::{Links, RecordCache, FONT, RENDERSURFACE};

/// A RENDERSURFACE record as the UI holds it: the decoded image the UI media raster reads, or —
/// for a category-10 A8 surface, a font's layer — the A8 texels as stored
/// (`RenderSurface::SelectSurfaceFormat`'s keep-the-source arm, S12.1 item 1).
pub enum SurfaceRecord {
    /// `None`: the DAT has no decodable surface there.
    Image(Option<DecodedImage>),
    A8(Arc<A8Image>),
}

/// A UI media reader's answer for an A8 record (no RGBA image of it is ever made, X9).
static NO_IMAGE: Option<DecodedImage> = None;

/// The FONT DB type's DID range (`dat/font.md`: 0x40000000–0x40000FFF) — how a posted link is
/// routed to its cache, as `QualifiedDataID` carries the type.
fn is_font(did: u32) -> bool {
    did >> 24 == 0x40
}

/// The RENDERSURFACE record of `did`, read from the DAT: A8 kept as stored when the record is
/// category 10 in format 0x1C (S12.1 item 1 — every font surface); else the UI's decoded image.
fn load_surface(portal: &mut Container<DatFile>, did: u32) -> SurfaceRecord {
    match super::hud::read_surface(portal, did) {
        Some((rs, _)) if rs.category == 10 && rs.format.id == 0x1C => {
            SurfaceRecord::A8(Arc::new(A8Image {
                width: rs.width,
                height: rs.height,
                data: rs.data,
            }))
        }
        Some((rs, pal)) => SurfaceRecord::Image(super::hud::surface_image(&rs, pal.as_ref())),
        None => SurfaceRecord::Image(None),
    }
}

/// The FONT record of `did`, read from the DAT: its glyph table and character map, no layers.
fn load_font(portal: &mut Container<DatFile>, did: u32) -> Option<FontAtlas> {
    let e = portal.lookup(DataId(did)).ok()??;
    FontAtlas::new(Font::parse(&portal.read(&e).ok()?).ok()?)
}

/// The UI's record caches: RENDERSURFACE (media and font layers), FONT, and the drag ghosts'
/// links.
pub struct UiMedia {
    cache: RecordCache<SurfaceRecord>,
    fonts: RecordCache<FontAtlas>,
    /// The item drag's ghost (0) and the spell drag's (1).
    ghosts: [Links; 2],
    /// Item UM5: each Text's glyph list — the font of every laid-out glyph, by the journal's
    /// holder name (`ac_ui::media::GlyphPost`).
    glyphs: HashMap<u64, Vec<u32>>,
}

impl Default for UiMedia {
    fn default() -> Self {
        UiMedia {
            cache: RecordCache::new(RENDERSURFACE),
            fonts: RecordCache::new(FONT),
            ghosts: [Links::default(), Links::default()],
            glyphs: HashMap::new(),
        }
    }
}

impl UiMedia {
    /// The record for `did` when it is in memory (linked or parked) — the raster's read, which
    /// touches no lifetime. `Some(None)`: the DAT has no decodable surface there (or the record
    /// is a font's A8 layer, which no media reader draws).
    pub fn get(&self, did: &u32) -> Option<&Option<DecodedImage>> {
        self.cache.peek(*did).map(|r| match &**r {
            SurfaceRecord::Image(i) => i,
            SurfaceRecord::A8(_) => &NO_IMAGE,
        })
    }

    /// A fetch no holder keeps (`DBObj::Get` + `Release`): the record, loaded on a miss and
    /// parked at once unless a holder links it.
    pub fn fetch(&mut self, portal: &mut Container<DatFile>, did: u32) -> Option<DecodedImage> {
        let r = self
            .cache
            .get(did, || {
                Ok::<_, std::convert::Infallible>(Some(load_surface(portal, did)))
            })
            .unwrap_or_else(|e| match e {});
        match r.as_deref() {
            Some(SurfaceRecord::Image(i)) => i.clone(),
            _ => None,
        }
    }

    /// **Item UM2** — a fetch no holder keeps whose miss arm is `load` (the record's image), for
    /// a reader that builds something else from the record as it is read (§3.17.2 step 4's
    /// cursor). A hit runs nothing. The record parks at once unless a holder links it.
    pub fn fetch_with(&mut self, did: u32, load: impl FnOnce() -> Option<DecodedImage>) {
        let _ = self.cache.get(did, || {
            Ok::<_, std::convert::Infallible>(Some(SurfaceRecord::Image(load())))
        });
    }

    /// **Item UM4** — the elements' posted links, in order: `(did, true)` an element linked the
    /// record (a miss loads it), `(did, false)` one released it (at its last link it parks).
    /// Item UM3: a FONT DID goes to the FONT cache.
    pub fn apply(&mut self, portal: &mut Container<DatFile>, ops: Vec<(u32, bool)>) {
        for (did, link) in ops {
            match (is_font(did), link) {
                (true, true) => self.font_link(portal, did),
                (true, false) => self.font_release(did),
                (false, true) => {
                    let _ = self.cache.acquire(did, || {
                        Ok::<_, std::convert::Infallible>(Some(load_surface(portal, did)))
                    });
                }
                (false, false) => self.cache.release(did),
            }
        }
    }

    /// **Item UM3** — a holder's `DBObj::Get` of a FONT record: linked (a miss reads the DAT);
    /// a font that had no holder — new, or revived from the FONT FIFO — takes its layers' links
    /// (`GetSubObjects`, S12.1 items 1–2). A foreground that is not an A8 surface fails the
    /// layers, as a failed Get fails the font: the font then draws nothing.
    pub fn font_link(&mut self, portal: &mut Container<DatFile>, did: u32) {
        let first = self.fonts.links(did) == 0;
        let rec = self
            .fonts
            .acquire(did, || {
                Ok::<_, std::convert::Infallible>(load_font(portal, did))
            })
            .unwrap_or_else(|e| match e {});
        let Some(rec) = rec else { return };
        if !first {
            return;
        }
        let fg = self.layer_link(portal, rec.font.fg_surface);
        let bg = match rec.font.bg_surface {
            0 => None,
            d => self.layer_link(portal, d),
        };
        match fg {
            Some(fg) => rec.link_layers(FontLayers { fg, bg }),
            None if bg.is_some() => self.cache.release(rec.font.bg_surface),
            None => {}
        }
    }

    /// One layer's RENDERSURFACE link: the A8 record, or `None` (the link given back) when the
    /// record is absent or not A8.
    fn layer_link(&mut self, portal: &mut Container<DatFile>, did: u32) -> Option<Arc<A8Image>> {
        let rec = self
            .cache
            .acquire(did, || {
                Ok::<_, std::convert::Infallible>(Some(load_surface(portal, did)))
            })
            .unwrap_or_else(|e| match e {})?;
        match &*rec {
            SurfaceRecord::A8(a) => Some(Arc::clone(a)),
            SurfaceRecord::Image(_) => {
                self.cache.release(did);
                None
            }
        }
    }

    /// **Item UM3** — a holder's `DBObj::Release` of a FONT record: at its last link the font
    /// drops its layers' links AT THAT MOMENT (`FreeObject` → `ReleaseSubObjects`, S12.1 item 2)
    /// and parks; the layers park on the RENDERSURFACE FIFO.
    pub fn font_release(&mut self, did: u32) {
        if self.fonts.links(did) == 1 {
            if let Some(rec) = self.fonts.peek(did).cloned() {
                if let Some(layers) = rec.unlink_layers() {
                    self.cache.release(rec.font.fg_surface);
                    if layers.bg.is_some() {
                        self.cache.release(rec.font.bg_surface);
                    }
                }
            }
        }
        self.fonts.release(did);
    }

    /// The FONT record of `did` when it is in memory (linked or parked) — the raster's read,
    /// touching no lifetime. A parked font carries no layers and draws nothing.
    pub fn font(&self, did: u32) -> Option<Arc<FontAtlas>> {
        self.fonts.peek(did).cloned()
    }

    /// A FONT fetch no holder keeps (`DBObj::Get` + `Release`) for a reader of its glyph table
    /// (a measure, a wrap): a record in memory is answered as it is; a miss is linked and
    /// released — read, its layers loaded and parked with it.
    pub fn fetch_font(
        &mut self,
        portal: &mut Container<DatFile>,
        did: u32,
    ) -> Option<Arc<FontAtlas>> {
        if let Some(r) = self.font(did) {
            return Some(r);
        }
        self.font_link(portal, did);
        let r = self.font(did);
        if r.is_some() {
            self.font_release(did);
        }
        r
    }

    /// **Item UM5** — the glyph lists, in posting order: `(holder, runs)` lays the holder's list
    /// out anew from each `(font, text)` run (a Text's one; an ItemList's cell texts, item UM6),
    /// empty `runs` releasing it — each character's glyph on `font`, or on the fallback
    /// 0x40000018 when `font` lacks it and the fallback has it (`Glyph::SetFont`, `widgets.md`
    /// §4.5.6 item 6; a `\n` keeps `font`). A glyph is one link on its
    /// font (`world/memory.md` S12.1 item 5 (ii)); the new list's links are taken before the old
    /// list's are released, so a font both lists hold never parks between them. A font the DAT
    /// does not give lays out no glyphs.
    pub fn apply_glyphs(
        &mut self,
        portal: &mut Container<DatFile>,
        posts: Vec<(u64, Vec<(u32, String)>)>,
    ) {
        for (holder, runs) in posts {
            let new: Vec<u32> = runs
                .iter()
                .flat_map(|(font, text)| self.lay_glyphs(portal, *font, text))
                .collect();
            let old = match new.is_empty() {
                true => self.glyphs.remove(&holder),
                false => self.glyphs.insert(holder, new.clone()),
            }
            .unwrap_or_default();
            let count = |list: &[u32]| {
                let mut m: HashMap<u32, usize> = HashMap::new();
                for &d in list {
                    *m.entry(d).or_default() += 1;
                }
                m
            };
            let (n, o) = (count(&new), count(&old));
            for (&did, &k) in &n {
                for _ in o.get(&did).copied().unwrap_or(0)..k {
                    self.font_link(portal, did);
                }
            }
            for (&did, &k) in &o {
                for _ in n.get(&did).copied().unwrap_or(0)..k {
                    self.font_release(did);
                }
            }
        }
    }

    /// One glyph list: the font of each character of `text` (`Glyph::SetFont`). The fallback's
    /// record is read only for a text holding a character `font` lacks.
    fn lay_glyphs(&mut self, portal: &mut Container<DatFile>, font: u32, text: &str) -> Vec<u32> {
        let Some(own) = self.fetch_font(portal, font) else {
            return Vec::new();
        };
        let fallback = match own.lacks_any(text) && font != FALLBACK_FONT {
            true => self.fetch_font(portal, FALLBACK_FONT),
            false => None,
        };
        text.encode_utf16()
            .map(|u| match &fallback {
                Some(f) if u != 10 && !own.contains(u) && f.contains(u) => FALLBACK_FONT,
                _ => font,
            })
            .collect()
    }

    /// **Item UM4** — drag ghost `which` (0 the item's, 1 the spell's) holds `dids`: linked
    /// when its drag arms, released (`dids` empty) when the drag ends.
    pub fn hold_ghost(&mut self, portal: &mut Container<DatFile>, which: usize, dids: Vec<u32>) {
        let mut load =
            |did: u32| Ok::<_, std::convert::Infallible>(Some(load_surface(portal, did)));
        let _ = self.ghosts[which].retarget(&mut self.cache, dids, &mut load);
    }

    /// `DBOCache::UseTime` on the RENDERSURFACE and FONT caches: once a frame, the clock
    /// latched.
    pub fn use_time(&mut self, now: f64) {
        self.cache.use_time(now);
        self.fonts.use_time(now);
    }

    /// Records in memory, and how many are parked (the census) — the RENDERSURFACE cache.
    pub fn census(&self) -> (usize, usize) {
        (self.cache.len(), self.cache.free_len())
    }
}

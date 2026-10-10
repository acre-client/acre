//! Text raster — FONT glyph cells blitted from the font's foreground
//! surface (`specs/dat/font.md` §3).
//!
//! What is spec-verified here is the *data*: the glyph descriptors, the
//! char map, the cell rectangles and the per-glyph advance fields are all
//! the gate-verified FONT record's. The *render rules* are `widgets.md` §4.5.6
//! (A·R374: the glyph draw — the clip, the pen, one glyph, the ink) over §3.2.1's
//! colour pass; what is still a reading is marked below (no stored picture pins
//! them, ADR 0009 §13).
//!
//! - Pen advance: `h_before + width + h_after` per glyph, drawn at `x + h_before` —
//!   `widgets.md` §4.5's main pass (flags `0x1000`). [DERIVED — §4.5 states the x half
//!   only] top at `line_top + v_before`.
//! - Coverage: a glyph pixel's ink is the foreground layer's A8 texel — the
//!   font surfaces are format 0x1C A8, kept A8 as the RENDERSURFACE record's
//!   image (`world/memory.md` S12.1 item 1; item UM3), so the one byte is the
//!   whole shape.
//!   The blend of that ink with the text colour is `widgets.md` §4.5's
//!   glyph ink blend: `DrawCharacter` on a PFID_A8 surface is
//!   `SurfaceWindow::Color(…, Blit_4Alpha, ink)` — §3.2.1's colour pass.
//! - Justification: `widgets.md` §4.5's `CalcJustification` values (2 =
//!   left, 3 = right, 4 = top, 5 = bottom, anything else centres).
//! - **Outline text** (`widgets.md` §4.5, `UICore_Text_outline`): a font
//!   WITH a background surface draws, per glyph, its BACKGROUND cell
//!   (expanded by the border words) coloured the outline colour before the
//!   ink pass — retail's flags-0x7000 one-call path; a font WITHOUT one
//!   stamps the foreground mask 8× at (dx,dy) ∈ {−1,0,1}²\{0,0} in the
//!   outline colour (flags 0x9000). Both outline passes and the outlined
//!   ink pass land by §3.2.1's colour pass (`FromA8`: source =
//!   `(A ≪ 24) | colour.bgr`, strength = the colour's top byte, the
//!   Blit_4Alpha law) — the exact math; the plain (non-outline) main pass
//!   (flags 0x1000) lands by the same colour pass (item CH6).

use std::sync::{Arc, Mutex, MutexGuard};

use ac_dat::font::{CharMap, Font, GlyphDesc};

/// **Item UM3** — one layer of a FONT record: the RENDERSURFACE record's image as
/// `world/memory.md` S12.1 item 1 states it — **A8 at the DAT size**, 1 byte per texel (the
/// glyph's ink), rows top-to-bottom; the whole glyph set on ONE image, never split into pages
/// and never expanded to RGBA (X9). It lives on the CPU only: a glyph is blitted from it into
/// the owner's UI surface (`widgets.md` §4.5.6).
pub struct A8Image {
    pub width: u32,
    pub height: u32,
    pub data: Vec<u8>,
}

/// A FONT record's two surface links (`Font::GetSubObjects`, S12.1 item 1): the foreground
/// layer and, when the record names one, the background (the outline halo, `widgets.md`
/// §4.2's badge paragraph / §4.5). The `Arc`s are the RENDERSURFACE records themselves —
/// linked, never copied.
pub struct FontLayers {
    pub fg: Arc<A8Image>,
    pub bg: Option<Arc<A8Image>>,
}

/// **Item UM3** — a FONT record (`dat/font.md`; `world/memory.md` S12.1): its glyph
/// descriptors and derived character map, and the links to its layers. The links are taken
/// while a holder links the font (`GetSubObjects`) and dropped the moment the last holder lets
/// go (`ReleaseSubObjects`, item 2): a parked font holds no surface and draws nothing. The
/// caller owns the I/O and the caches (`acre::play::uimedia`).
pub struct FontAtlas {
    pub font: Font,
    pub char_map: CharMap,
    layers: Mutex<Option<FontLayers>>,
}

impl FontAtlas {
    /// The record without its layers (a font parsed, not yet linked to its surfaces).
    pub fn new(font: Font) -> Option<FontAtlas> {
        let char_map = font.char_map().ok()?;
        Some(FontAtlas {
            font,
            char_map,
            layers: Mutex::new(None),
        })
    }

    /// The record with its layers linked — for a caller holding the font outside the record
    /// caches (the offline sidecar replay, `debugline::load_font`).
    pub fn with_layers(font: Font, layers: FontLayers) -> Option<FontAtlas> {
        let a = FontAtlas::new(font)?;
        a.link_layers(layers);
        Some(a)
    }

    /// `GetSubObjects`: the layers' links taken.
    pub fn link_layers(&self, layers: FontLayers) {
        *self.layers() = Some(layers);
    }

    /// `ReleaseSubObjects`: both links dropped and nulled; answers what was linked.
    pub fn unlink_layers(&self) -> Option<FontLayers> {
        self.layers().take()
    }

    /// The linked layers (`None` while the font is parked).
    pub fn layers(&self) -> MutexGuard<'_, Option<FontLayers>> {
        self.layers.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The advance a glyph run occupies under the placeholder pen rule.
    pub fn measure(&self, text: &str) -> i32 {
        let mut w = 0i32;
        for u in text.encode_utf16() {
            if let Some(i) = self.char_map.glyph_index(&self.font, u) {
                let g = &self.font.glyphs[i];
                w += i32::from(g.h_before) + i32::from(g.width) + i32::from(g.h_after);
            }
        }
        w
    }

    /// Does the character map hold `u` (`Glyph::SetFont`'s test, `widgets.md` §4.5.6 item 6)?
    pub fn contains(&self, u: u16) -> bool {
        self.char_map.glyph_index(&self.font, u).is_some()
    }

    /// **Item UM5** — does `text` hold a character (not a `\n`) this font lacks: one whose glyph
    /// takes the fallback [`FALLBACK_FONT`] (`widgets.md` §4.5.6 item 6)? A caller asks the
    /// fallback for a text only then.
    pub fn lacks_any(&self, text: &str) -> bool {
        text.encode_utf16().any(|u| u != 10 && !self.contains(u))
    }
}

/// `widgets.md` §4.5.6 item 6 — `Glyph::SetFont`'s fallback for a character the element font
/// lacks: `GetByEnum(0x14 Default_Korean)`, then `GetByEnum(0x16 Default_Japanese)` on the FONT
/// mapper `0x25000012` — both rows are `0x40000018` in the data (`world/memory.md` S12.1 item 4),
/// so the last one holding the character is this font.
pub const FALLBACK_FONT: u32 = 0x4000_0018;

/// **Item UM5** — the fonts one Text's glyphs take (`widgets.md` §4.5.6 item 6, `Glyph::SetFont`;
/// `world/memory.md` S12.1 item 5 (ii)): the element's font, and for a character it lacks the
/// fallback [`FALLBACK_FONT`] when that font holds it. A `\n` keeps the element font, and so
/// does a character neither holds (the draw then skips it, §4.5.6 item 5's null glyph as
/// before). Each glyph is laid out and drawn from its own font: its descriptor, advance and
/// atlas. The caller supplies the fallback only for a text that needs it
/// ([`FontAtlas::lacks_any`]); `None` lays every glyph out in the element font.
#[derive(Clone, Copy)]
pub struct GlyphFonts<'a> {
    font: &'a FontAtlas,
    fallback: Option<&'a FontAtlas>,
}

impl<'a> GlyphFonts<'a> {
    pub fn new(font: &'a FontAtlas, fallback: Option<&'a FontAtlas>) -> GlyphFonts<'a> {
        // A Text whose own font IS the fallback has one font: its layers are locked once.
        let fallback = fallback.filter(|f| !std::ptr::eq(*f, font));
        GlyphFonts { font, fallback }
    }

    /// The element's font (`m_curFontObj`): the line height, a `\n`'s font.
    pub fn element(&self) -> &'a FontAtlas {
        self.font
    }

    /// `Glyph::SetFont`: the font character `u`'s glyph takes.
    pub fn font_of(&self, u: u16) -> &'a FontAtlas {
        if u == 10 || self.font.contains(u) {
            return self.font;
        }
        match self.fallback {
            Some(f) if f.contains(u) => f,
            _ => self.font,
        }
    }

    /// The glyph of `u` in its own font — `true` when that font is the fallback — or `None` when
    /// its font has no descriptor for it.
    fn glyph(&self, u: u16) -> Option<(GlyphDesc, bool)> {
        let f = self.font_of(u);
        let i = f.char_map.glyph_index(&f.font, u)?;
        Some((f.font.glyphs[i], !std::ptr::eq(f, self.font)))
    }

    /// [`FontAtlas::measure`] with each glyph's advance read from its own font.
    pub fn measure(&self, text: &str) -> i32 {
        text.encode_utf16()
            .filter_map(|u| self.glyph(u))
            .map(|(g, _)| i32::from(g.h_before) + i32::from(g.width) + i32::from(g.h_after))
            .sum()
    }
}

/// **Item UM5** — the fallback record a text laid out in `font` needs: `get(FALLBACK_FONT)` when
/// `text` holds a character `font` lacks ([`FontAtlas::lacks_any`]), else `None` (not asked).
pub fn fallback_for(
    font: &FontAtlas,
    text: &str,
    get: impl FnOnce(u32) -> Option<Arc<FontAtlas>>,
) -> Option<Arc<FontAtlas>> {
    font.lacks_any(text).then(|| get(FALLBACK_FONT)).flatten()
}

impl<'a> From<&'a FontAtlas> for GlyphFonts<'a> {
    fn from(font: &'a FontAtlas) -> GlyphFonts<'a> {
        GlyphFonts::new(font, None)
    }
}

impl<'a> From<&'a Arc<FontAtlas>> for GlyphFonts<'a> {
    fn from(font: &'a Arc<FontAtlas>) -> GlyphFonts<'a> {
        GlyphFonts::new(font, None)
    }
}

/// Raster one line of text into an RGBA8 frame, clipped to `clip`.
/// `color` is the packed `UICore_Text_font_color` dword (ARGB as stored;
/// [ASSUMPTION — screenshot gate] byte order A<<24|R<<16|G<<8|B, the
/// D3DCOLOR convention the render specs use elsewhere).
///
/// `outline` is `Some(outline_colour)` for `UICore_Text_outline` text
/// (`widgets.md` §4.5): the halo/stamp pass runs first, over the whole
/// line, then the ink pass — so ink always lands on top of every halo.
#[allow(clippy::too_many_arguments)]
pub fn raster_line<'a>(
    frame: &mut [u8],
    fw: u32,
    fh: u32,
    clip: (i32, i32, i32, i32),
    atlas: impl Into<GlyphFonts<'a>>,
    text: &str,
    color: u32,
    h_just: u32,
    v_just: u32,
    outline: Option<u32>,
) {
    let atlas: GlyphFonts<'a> = atlas.into();
    raster_line_in(
        frame, fw, fh, clip, clip, atlas, text, color, h_just, v_just, outline, None,
    );
}

/// [`raster_line`] justified in `text_box`, painted only inside `bounds`.
#[allow(clippy::too_many_arguments)]
pub fn raster_line_in<'a>(
    frame: &mut [u8],
    fw: u32,
    fh: u32,
    text_box: (i32, i32, i32, i32),
    bounds: (i32, i32, i32, i32),
    atlas: impl Into<GlyphFonts<'a>>,
    text: &str,
    color: u32,
    h_just: u32,
    v_just: u32,
    outline: Option<u32>,
    // `widgets.md` §4.5.2's selection, as a **half-open glyph range** into
    // this line's own run. `None` is the ordinary case: only the creator's
    // summary name field is ever selected in this client.
    selection: Option<(usize, usize)>,
) {
    let atlas: GlyphFonts<'a> = atlas.into();
    raster_runs_line_in(
        frame,
        fw,
        fh,
        text_box,
        bounds,
        atlas,
        &[(text.to_string(), color)],
        h_just,
        v_just,
        outline,
        selection,
        None,
        0,
        0,
        text_box.2,
        0,
    );
}

/// [`raster_line_in`] over one line of RUNS, each glyph inked with its own
/// run's colour. `widgets.md` §4.5's main pass inks every glyph with **the
/// glyph's `m_color`**, so a `SetTextWithFont` followed by an
/// `AppendTextWithFont` in another colour index changes colour MID-LINE
/// (`panels.md` §6.2.2.1: `Heavy Weapons: 340` white, ` (-18)` pale cyan).
/// Justification measures the whole line; the outline pass runs over the
/// whole line before any ink.
#[allow(clippy::too_many_arguments)]
fn raster_runs_line_in(
    frame: &mut [u8],
    fw: u32,
    fh: u32,
    text_box: (i32, i32, i32, i32),
    bounds: (i32, i32, i32, i32),
    atlas: GlyphFonts<'_>,
    runs: &[(String, u32)],
    h_just: u32,
    v_just: u32,
    outline: Option<u32>,
    selection: Option<(usize, usize)>,
    // `widgets.md` §4.5.2 items 4–5: the caret, as an index into this line's own
    // glyphs (the count = after the last glyph) and `m_curFontColor`.
    caret: Option<(usize, u32)>,
    // The element's two vertical margins, summed (`m_margU + m_margD`) — `text_box` is
    // already the box less them; §4.5.1's paper puts them back into the extent.
    v_marg: i32,
    // `scrollX` (+0x5F8) in pixels: the line is drawn at `−scrollX` (`widgets.md` §4.5.5,
    // the one-line Text's horizontal scroll; item CE2). The clip stays the box's.
    scroll_x: i32,
    // §4.5.1's HORIZONTAL `CalcJustification` box, `MAX(paper width, W) − both margins` (item
    // LK1): the margin box's width for a lone line, the widest line's for a wrapped block.
    h_box: i32,
    // The width of the line's trailing break space(s) (`widgets.md` §4.5.4 (vi)): drawn and
    // banded as the line's last glyphs, but the line is placed by its width WITHOUT them.
    hang_w: i32,
) {
    let (cx, cy, _, ch) = text_box;
    // `widgets.md` §4.5.6 item 1: every glyph, band cell and the caret is clipped to the
    // window `U` (`bounds`) and to nothing smaller — the margin box positions the text and
    // clips nothing (item UITXT1).
    let clip = bounds;
    let run_w: i32 = runs.iter().map(|(t, _)| atlas.measure(t)).sum();
    let line_h = atlas.element().font.max_char_height as i32;
    // A run wider than its box starts at the left edge whatever the
    // justification and clips on the right — retail's right-justified
    // "Character Name:" label in a 100-px box shows "Character" (the head),
    // not the tail. [OBSERVED — the retail Squelch shot]
    // `widgets.md` §4.5.1 (A·R359): the horizontal box is `MAX(paper width, W)` less both
    // margins — a run wider than the margin box makes the box its own width (offset 0).
    // §4.5.4 (vi): a wrapped line is placed by its width without its break space, so on a
    // centred or right-justified line the space hangs past the justified edge.
    let place_w = run_w - hang_w;
    let pen_x = cx + just_offset(h_just, h_box.max(place_w), place_w) - scroll_x;
    // `widgets.md` §4.5.1 (A·R359), one line: paper `C + m` with `C` the line's height;
    // `box = MAX(paper, H) − m = MAX(C, ch)`, `extent = MAX(paper, maxCharHeight)`.
    let line_top = cy + just_offset(v_just, line_h.max(ch), (line_h + v_marg).max(line_h));
    // The glyph run: (glyph, pen x at its cell, top of its cell, its ink, from the fallback —
    // item UM5: each glyph is drawn from its own font, `widgets.md` §4.5.6 item 6).
    let mut run: Vec<(GlyphDesc, i32, i32, u32, bool)> = Vec::new();
    // …and, for `widgets.md` §4.5.2's selection band, the CELL each glyph
    // occupies: the pen x BEFORE the advance and the advance itself, which is
    // what `DrawCharacter` returns and what `Box2D(x, y, advance, lineHeight)`
    // is built from. The band is per glyph, not once per run.
    let mut cells: Vec<(i32, i32)> = Vec::new();
    let mut x = pen_x;
    for (text, color) in runs {
        for u in text.encode_utf16() {
            let Some((g, fallback)) = atlas.glyph(u) else {
                continue;
            };
            run.push((
                g,
                x + i32::from(g.h_before),
                line_top + i32::from(g.v_before),
                *color,
                fallback,
            ));
            let advance = i32::from(g.h_before) + i32::from(g.width) + i32::from(g.h_after);
            cells.push((x, advance));
            x += advance;
        }
    }

    // The fonts' linked layers (`None` while a font is parked — no holder, item UM3): no ink
    // from that font then. The element font and the fallback are two records, locked once each.
    let el_layers = atlas.element().layers();
    let fb_layers = atlas.fallback.map(|f| f.layers());
    let layers_of = |fallback: bool| match fallback {
        false => el_layers.as_ref(),
        true => fb_layers.as_ref().and_then(|l| l.as_ref()),
    };
    if let Some(oc) = outline {
        // Each glyph's outline by ITS font's arm: the element font's glyphs, then the
        // fallback's.
        for (fallback, font) in [(false, Some(atlas.element())), (true, atlas.fallback)] {
            let (Some(font), Some(l)) = (font, layers_of(fallback)) else {
                continue;
            };
            let glyphs = || run.iter().filter(|r| r.4 == fallback);
            match &l.bg {
                // Flags 0x7000: the BACKGROUND cell, expanded by the border words,
                // in the outline colour; the foreground skipped.
                Some(halo) => {
                    let hb = font.font.h_border as i32;
                    let vb = font.font.v_border as i32;
                    for (g, gx, gy, _, _) in glyphs() {
                        let cell = Cell {
                            sx: i32::from(g.offset_x) - hb,
                            sy: i32::from(g.offset_y) - vb,
                            w: i32::from(g.width) + 2 * hb,
                            h: i32::from(g.height) + 2 * vb,
                        };
                        draw_cell(
                            frame,
                            fw,
                            fh,
                            clip,
                            (halo.width, halo.height, &halo.data[..]),
                            cell,
                            (gx - hb, gy - vb),
                            oc,
                            Ink::ColorPass,
                        );
                    }
                }
                // Flags 0x9000 ×8: the FOREGROUND mask stamped around the glyph.
                None => {
                    for dy in -1..=1 {
                        for dx in -1..=1 {
                            if dx == 0 && dy == 0 {
                                continue;
                            }
                            for (g, gx, gy, _, _) in glyphs() {
                                draw_cell(
                                    frame,
                                    fw,
                                    fh,
                                    clip,
                                    (l.fg.width, l.fg.height, &l.fg.data[..]),
                                    Cell::of(g),
                                    (gx + dx, gy + dy),
                                    oc,
                                    Ink::ColorPass,
                                );
                            }
                        }
                    }
                }
            }
        }
    }
    // The main pass (flags 0x1000): ink = the glyph colour, by §3.2.1's colour
    // pass whether or not the text is outlined (`widgets.md` §4.5's glyph ink
    // blend: an A8 font surface is `SurfaceWindow::Color(…, Blit_4Alpha, ink)`).
    let ink = Ink::ColorPass;
    for (i, (g, gx, gy, color, fallback)) in run.iter().enumerate() {
        if let Some(l) = layers_of(*fallback) {
            draw_cell(
                frame,
                fw,
                fh,
                clip,
                (l.fg.width, l.fg.height, &l.fg.data[..]),
                Cell::of(g),
                (*gx, *gy),
                *color,
                ink,
            );
        }
        // `widgets.md` §4.5.2: the selection band, **in the main glyph pass
        // only** — never the outline pass — and immediately after each glyph
        // is drawn, over the glyph's own cell. It is an in-place INVERSION of
        // pixels already composited: there is no selection colour anywhere in
        // the client, not a property, not a constant, not a state.
        let Some((start, end)) = selection else {
            continue;
        };
        // Half-open [start, end), which is the JC/JNC pair §4.5.2 pins.
        if i < start || i >= end {
            continue;
        }
        let Some((px, advance)) = cells.get(i).copied() else {
            continue;
        };
        not_color_bits(frame, fw, fh, clip, px, line_top, advance, line_h);
    }
    // `widgets.md` §4.5.2 items 4–5: after the whole glyph pass — so over the band's
    // inverted pixels — `FillArea(m_curFontColor, x, y, x, y + h − 1)`: a solid bar ONE
    // pixel wide and `maxCharHeight` tall from the line's top, at the pen x BEFORE the
    // caret's glyph (its left edge), or the pen x after the last glyph when the caret
    // is at the count; intersected with the surface box, the colour written raw.
    if let Some((c, color)) = caret {
        let bar_x = cells.get(c).map_or(x, |&(px, _)| px);
        fill_area_raw(frame, fw, fh, clip, bar_x, line_top, 1, line_h, color);
        // `m_lastCursor` (§4.5.2 item 6): the drawn caret box, for the blink's mark.
        CARETS_DRAWN.with(|v| v.borrow_mut().push((bar_x, line_top, 1, line_h)));
    }
}

// The caret boxes the rasteriser drew since the draw walk last took them, in frame
// pixels (item DD1: `m_lastCursor`, §4.5.2 item 6).
thread_local! {
    pub(crate) static CARETS_DRAWN: std::cell::RefCell<Vec<(i32, i32, i32, i32)>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

/// `SurfaceWindow::FillArea(colour, x0, y0, x1, y1)` → `Fill` (`widgets.md` §4.5.2 item
/// 5): the packed colour written RAW into every pixel of the (clipped) rect — no blend,
/// no inversion, the alpha byte carried as-is.
#[allow(clippy::too_many_arguments)]
fn fill_area_raw(
    frame: &mut [u8],
    fw: u32,
    fh: u32,
    clip: (i32, i32, i32, i32),
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    color: u32,
) {
    let x0 = x.max(clip.0).max(0);
    let y0 = y.max(clip.1).max(0);
    let x1 = (x + w).min(clip.0 + clip.2).min(fw as i32);
    let y1 = (y + h).min(clip.1 + clip.3).min(fh as i32);
    let px = [
        (color >> 16) as u8,
        (color >> 8) as u8,
        color as u8,
        (color >> 24) as u8,
    ];
    for py in y0..y1 {
        for qx in x0..x1 {
            let o = ((py as u32 * fw + qx as u32) * 4) as usize;
            if o + 3 < frame.len() {
                frame[o..o + 4].copy_from_slice(&px);
            }
        }
    }
}

/// `SurfaceWindow::NotColorBits(left, top, right, bottom)` (`widgets.md`
/// §4.5.2), over one glyph cell already clipped to the region.
///
/// The pixel law is `px = (~px & (r|g|b masks)) | (px & alpha mask)` — **the
/// three colour channels inverted and the alpha ANDed through untouched**, not
/// an XOR of the whole word. A whole-`.text` census finds `NotColorBits` with
/// exactly one caller per image and it is the block above: nothing else in the
/// client inverts pixels, which is why this is a private helper and not a
/// general primitive.
///
/// `Box2D(x, y, cx, cy)` stores `x1 = x + cx − 1` on both axes and the call
/// adds one back, so the rect is `[x, x + cx)` × `[y, y + cy)` — expressed
/// here as the width and height directly.
#[allow(clippy::too_many_arguments)]
fn not_color_bits(
    frame: &mut [u8],
    fw: u32,
    fh: u32,
    clip: (i32, i32, i32, i32),
    x: i32,
    y: i32,
    w: i32,
    h: i32,
) {
    let x0 = x.max(clip.0).max(0);
    let y0 = y.max(clip.1).max(0);
    let x1 = (x + w).min(clip.0 + clip.2).min(fw as i32);
    let y1 = (y + h).min(clip.1 + clip.3).min(fh as i32);
    for py in y0..y1 {
        for px in x0..x1 {
            let o = ((py as u32 * fw + px as u32) * 4) as usize;
            if o + 3 >= frame.len() {
                continue;
            }
            frame[o] = !frame[o];
            frame[o + 1] = !frame[o + 1];
            frame[o + 2] = !frame[o + 2];
            // frame[o + 3] — the alpha lane — is ANDed through untouched.
        }
    }
}

/// A source cell on a font surface.
#[derive(Clone, Copy)]
struct Cell {
    sx: i32,
    sy: i32,
    w: i32,
    h: i32,
}

impl Cell {
    fn of(g: &GlyphDesc) -> Cell {
        Cell {
            sx: i32::from(g.offset_x),
            sy: i32::from(g.offset_y),
            w: i32::from(g.width),
            h: i32::from(g.height),
        }
    }
}

/// How a mask texel meets the frame.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Ink {
    /// `widgets.md` §3.2.1's colour pass, mask format A: the source pixel is
    /// `(A ≪ 24) | colour.bgr`, `mod` = the colour's top byte (strength),
    /// `a = (A · ⁺mod) ≫ 8`, then the Blit_4Alpha law.
    ColorPass,
}

/// Draw one font-surface cell (`src` = width, height, the layer's A8 texels — each byte the
/// mask) at `at`, coloured `color`, clipped to `clip` and the frame.
#[allow(clippy::too_many_arguments)]
fn draw_cell(
    frame: &mut [u8],
    fw: u32,
    fh: u32,
    clip: (i32, i32, i32, i32),
    src: (u32, u32, &[u8]),
    cell: Cell,
    at: (i32, i32),
    color: u32,
    ink: Ink,
) {
    let (cx, cy, cw, ch) = clip;
    let (sw, sh, data) = src;
    let ca = (color >> 24) as u8;
    let cr = (color >> 16) as u8;
    let cg = (color >> 8) as u8;
    let cb = color as u8;
    // §3.2.1's colour pass: a glyph is a MASK blit, so `mod` := the colour's top byte
    // (the strength), and a whole blit with mod == 0 is SKIPPED — an alpha-0 colour
    // draws nothing (it was forced opaque — item UD1).
    if ca == 0 {
        return;
    }
    // `⁺x` = x + (x != 0).
    let m1 = u32::from(ca) + 1;
    for row in 0..cell.h {
        let y = at.1 + row;
        if y < cy || y >= cy + ch || y < 0 || y >= fh as i32 {
            continue;
        }
        let sy = cell.sy + row;
        if sy < 0 || sy >= sh as i32 {
            continue;
        }
        for col in 0..cell.w {
            let x = at.0 + col;
            if x < cx || x >= cx + cw || x < 0 || x >= fw as i32 {
                continue;
            }
            let sx = cell.sx + col;
            if sx < 0 || sx >= sw as i32 {
                continue;
            }
            let si = (sy as u32 * sw + sx as u32) as usize;
            let sa = u32::from(data[si]);
            match ink {
                Ink::ColorPass => {
                    // The synthesized source pixel is `(A ≪ 24) | colour.bgr` — the MASK
                    // texel is its alpha byte, and `a = (A · ⁺mod) ≫ 8` is taken inside the
                    // 4Alpha law, so its whole-dword arm writes `A` (item IK1).
                    let di = ((y as u32 * fw + x as u32) * 4) as usize;
                    crate::draw::px_4alpha_m(&mut frame[di..di + 4], [cr, cg, cb, sa as u8], m1);
                }
            }
        }
    }
}

/// `CalcJustification`'s ONE ladder, serving BOTH axes
/// (`widgets.md` §4.5.1): the `bool` argument only picks which member is
/// read, and the horizontal arm jumps into the same `DEC ECX` the vertical
/// arm falls into, so the two properties share one vocabulary.
///
/// | authored value | offset | horizontal | vertical |
/// |---|---|---|---|
/// | 1 | `(box>>1) − (extent>>1)` | centre | centre |
/// | 3 **or** 5 | `box − extent` | right | bottom |
/// | anything else (0, 2, 4, 6…) | 0 | left | top |
///
/// **The fall-through arm is the NEAR edge, not centre.** §4.5's old
/// parenthetical ("else center") had it backwards, and this client
/// implemented the backwards reading: centre is specifically the value 1,
/// which the DAT authors 116 times.
pub const JUST_CENTER: u32 = 1;
/// The two values that mean the FAR edge — right horizontally, bottom
/// vertically. Both arms are the same `box − extent`.
pub const JUST_FAR_ODD: u32 = 3;
pub const JUST_FAR_EVEN: u32 = 5;

/// `(box>>1) − (extent>>1)` and not `(box − extent)/2`: the shifts are what
/// `CalcJustification` performs, and the two differ by a pixel whenever
/// `box` is odd and `extent` even (11, 4 → 3 and 3; 10, 3 → 4 and 3).
pub(crate) fn just_offset(just: u32, box_len: i32, extent: i32) -> i32 {
    match just {
        JUST_CENTER => (box_len >> 1) - (extent >> 1),
        JUST_FAR_ODD | JUST_FAR_EVEN => box_len - extent,
        _ => 0,
    }
}

/// The horizontal near edge. Named for the axis it reads on, but it is only
/// a fall-through value: any value but 1, 3 and 5 draws here.
pub const H_LEFT: u32 = 2;
/// The horizontal far edge (`JUST_FAR_ODD`; 5 does the same thing).
pub const H_RIGHT: u32 = 3;
/// The vertical near edge — **and the constructor's own seed**
/// (`UIElement_Text::UIElement_Text` stores 2 horizontally and 4
/// vertically, both fall-through), so a Text that authors neither property
/// draws its lines at the TOP-LEFT of its box.
pub const V_TOP: u32 = 4;
/// The vertical far edge (`JUST_FAR_EVEN`; 3 does the same thing).
pub const V_BOTTOM: u32 = 5;

/// `UIElement_Text`'s constructor literals (§4.5.1), which are what an
/// element that authors no justification actually has: **2** horizontally,
/// **4** vertically. Nothing else can reach the members — the one setter has
/// one caller, the property-0x15 arm of `OnSetAttribute` — and the
/// MASTER_PROPERTY descs for 0x14 and 0x15 carry no default, no min and no
/// max in either DAT set, so there is nothing to fall back to. A
/// `UIElement_Button` IS a `UIElement_Text` and inherits the same seed.
pub const H_SEED: u32 = 2;
pub const V_SEED: u32 = 4;

/// **Item UM5** — the constructor's font seed (`widgets.md` §4.5.6 item 6): `m_curFontObj` is
/// `GetByEnum(0x18, map 9 FONT)`, the FONT mapper `0x25000012`'s row `0x18 Default` →
/// `0x40000002` (Palatino Linotype 14; `GetByEnum(3, …)` is the same font). A Text whose chain
/// names no `UICore_Text_font` draws in it; `UICore_Text_font` replaces it.
pub const FONT_SEED: u32 = 0x4000_0002;

/// Raster text that may contain newlines: lines stack at the font's
/// `max_char_height` pitch, the WHOLE block justified by
/// `v_just`, each line by `h_just`. A single line degenerates to
/// [`raster_line`] exactly. No wrapping — [`raster_block`] adds it.
#[allow(clippy::too_many_arguments)]
pub fn raster_text<'a>(
    frame: &mut [u8],
    fw: u32,
    fh: u32,
    clip: (i32, i32, i32, i32),
    atlas: impl Into<GlyphFonts<'a>>,
    text: &str,
    color: u32,
    h_just: u32,
    v_just: u32,
    outline: Option<u32>,
) {
    let atlas: GlyphFonts<'a> = atlas.into();
    raster_block(
        frame, fw, fh, clip, atlas, text, color, h_just, v_just, outline, false,
    );
}

/// Greedy word wrap of one paragraph to `width` under the atlas's advance:
/// a word that alone exceeds the width stands on its own line (clipped).
///
/// `widgets.md` §4.5.4 (vi) / §4.5.6 items 2 and 5 (item WRAP1): `Recalculate` lays out EVERY
/// glyph and breaks only AFTER a space, so a paragraph's leading spaces are its first line's
/// first glyphs — kept here, measured in the line's width, drawn like any glyph (`@hslist`'s
/// `     35.7N, 52.3W` keeps its indent). A break space is dropped from the wrapped text and
/// never opens a later line (the raster draws it back as the old line's hang glyph).
pub fn wrap_words<'a>(atlas: impl Into<GlyphFonts<'a>>, para: &str, width: i32) -> Vec<String> {
    let atlas: GlyphFonts<'a> = atlas.into();
    let mut lines = Vec::new();
    let lead = para.len() - para.trim_start_matches(' ').len();
    let (head, rest) = para.split_at(lead);
    let mut cur = String::from(head);
    let mut words = rest.split(' ');
    if let Some(first) = words.next() {
        cur.push_str(first);
    }
    for word in words {
        if cur.is_empty() {
            cur.push_str(word);
            continue;
        }
        let candidate = format!("{cur} {word}");
        if atlas.measure(&candidate) <= width {
            cur = candidate;
        } else {
            lines.push(std::mem::take(&mut cur));
            cur.push_str(word);
        }
    }
    lines.push(cur);
    lines
}

/// [`raster_text`] with word wrap: when `wrap` is set (a Text without
/// `UICore_Text_one_line`, `widgets.md` §4.5), each newline-separated
/// paragraph is broken at spaces so no line exceeds the clip width; the
/// block then lays out exactly as `raster_text` would the explicit lines.
#[allow(clippy::too_many_arguments)]
pub fn raster_block<'a>(
    frame: &mut [u8],
    fw: u32,
    fh: u32,
    clip: (i32, i32, i32, i32),
    atlas: impl Into<GlyphFonts<'a>>,
    text: &str,
    color: u32,
    h_just: u32,
    v_just: u32,
    outline: Option<u32>,
    wrap: bool,
) {
    let atlas: GlyphFonts<'a> = atlas.into();
    raster_block_in(
        frame, fw, fh, clip, clip, atlas, text, color, h_just, v_just, outline, wrap,
    );
}

/// [`raster_block`] laid out in `text_box` but painted only inside
/// `bounds` (§3.2's region clip: the box positions the text, the clip
/// limits the pixels — a row half outside its list keeps its layout and
/// loses its outside half).
#[allow(clippy::too_many_arguments)]
pub fn raster_block_in<'a>(
    frame: &mut [u8],
    fw: u32,
    fh: u32,
    text_box: (i32, i32, i32, i32),
    bounds: (i32, i32, i32, i32),
    atlas: impl Into<GlyphFonts<'a>>,
    text: &str,
    color: u32,
    h_just: u32,
    v_just: u32,
    outline: Option<u32>,
    wrap: bool,
) {
    let atlas: GlyphFonts<'a> = atlas.into();
    raster_spans_in(
        frame,
        fw,
        fh,
        text_box,
        bounds,
        atlas,
        &[(text.to_string(), color)],
        h_just,
        v_just,
        outline,
        wrap,
        0,
        None,
    );
}

/// [`raster_block_in`] over RUNS that each carry their own packed colour
/// (`ac_ui::binding::TextSpan`, resolved from indices to colours by the draw
/// walk), plus a vertical `scroll` in whole lines.
///
/// A run boundary that is not a newline continues the current line, and each
/// run keeps its OWN colour on it: `widgets.md` §4.5 inks every glyph with the
/// glyph's `m_color`, so retail's one-colour-per-append `AppendTextWithFont`
/// colours per append whether or not the append opens a line. A body built the
/// way `types/appraisal.md` §3.14 builds one (every append after the first
/// prefixed by a newline or two) therefore colours line by line, and
/// `panels.md` §6.2.2.1's footer title changes colour mid-line.
#[allow(clippy::too_many_arguments)]
pub fn raster_spans_in<'a>(
    frame: &mut [u8],
    fw: u32,
    fh: u32,
    text_box: (i32, i32, i32, i32),
    bounds: (i32, i32, i32, i32),
    atlas: impl Into<GlyphFonts<'a>>,
    spans: &[(String, u32)],
    h_just: u32,
    v_just: u32,
    outline: Option<u32>,
    wrap: bool,
    scroll: i32,
    selection: Option<(usize, usize)>,
) {
    let atlas: GlyphFonts<'a> = atlas.into();
    raster_spans_caret_in(
        frame, fw, fh, text_box, bounds, atlas, spans, h_just, v_just, outline, wrap, scroll,
        selection, None, 0, 0,
    );
}

/// [`raster_spans_in`] with `widgets.md` §4.5.2's caret: `(index, m_curFontColor)`, the
/// index into the whole run (the count = after the last glyph). A line takes the
/// caret when the index is one of its glyphs, or — on the LAST line — its count.
#[allow(clippy::too_many_arguments)]
pub fn raster_spans_caret_in<'a>(
    frame: &mut [u8],
    fw: u32,
    fh: u32,
    text_box: (i32, i32, i32, i32),
    bounds: (i32, i32, i32, i32),
    atlas: impl Into<GlyphFonts<'a>>,
    spans: &[(String, u32)],
    h_just: u32,
    v_just: u32,
    outline: Option<u32>,
    wrap: bool,
    // `scroll` is the block's `−scrollY` in PIXELS
    // ([`crate::draw::DrawItem::Text`]'s `scroll`): a Text bound to a
    // scrollbar slides its whole line block up by this much before the
    // per-line clip.
    scroll: i32,
    // `widgets.md` §4.5.2's selection, as a half-open glyph range over the
    // whole run — the glyph list's indices (`crate::caret::GlyphList`), where
    // each `\n` and each wrap's break space is a glyph of its own. Each
    // line's first index is found in the run the way `GlyphList::build` finds
    // its line records, so the band the chat log's drag makes (§4.5.4 items
    // 9–13) lands on the glyphs the hit test named. §4.5.4 (vi): a `\n` is
    // drawn by no line (no cell inverts for it); a wrap's break space stays the
    // old line's last glyph, drawn and banded like any glyph (item TEXT2).
    selection: Option<(usize, usize)>,
    caret: Option<(usize, u32)>,
    // `m_margU + m_margD` — `text_box` is the box less them (§4.5.1's paper adds them back).
    v_marg: i32,
    // `scrollX` in pixels: every line drawn at `−scrollX` (§4.5.5; item CE2).
    scroll_x: i32,
) {
    let atlas: GlyphFonts<'a> = atlas.into();
    let (cx, cy, cw, ch) = text_box;
    // Lines stack at the font's `max_char_height` — retail's paragraph
    // lines sit 18 px apart in font 0x40000001 (max_char_height 18, no
    // border added). [OBSERVED — the retail Fellowship shot]
    let pitch = atlas.element().font.max_char_height.max(1) as i32;
    let lines = span_lines(atlas, spans, cw, wrap);
    if lines.len() == 1 && scroll == 0 {
        raster_runs_line_in(
            frame, fw, fh, text_box, bounds, atlas, &lines[0], h_just, v_just, outline, selection,
            caret, v_marg, scroll_x, cw, 0,
        );
        return;
    }
    // §4.5.1's horizontal box for the block (item LK1): the paper's width is the widest line
    // plus both margins, so the box every line justifies in is `MAX(widest line, W − margins)`.
    let h_box = lines
        .iter()
        .map(|l| l.iter().map(|(t, _)| atlas.measure(t)).sum::<i32>())
        .max()
        .unwrap_or(0)
        .max(cw);
    let block_h = pitch * lines.len() as i32;
    // `widgets.md` §4.5.1 (A·R359): `CalcJustification`'s vertical box is `MAX(paper, H)` less
    // both margins and its extent `MAX(paper, maxCharHeight)`, with paper = the block + both
    // margins — so `box = MAX(block, ch)`, `extent = MAX(block + m, pitch)`. A block taller
    // than its box therefore starts at the top (offset 0 with no margins) and loses its tail —
    // retail's 18-px "Character Name:" label wraps to two lines and shows only "Character"
    // (the retail Squelch shot, which the law reproduces).
    let top = cy + just_offset(v_just, block_h.max(ch), (block_h + v_marg).max(pitch)) - scroll;
    // The glyph index each line starts at, for the selection and the caret:
    // past the line before it, over its closing `\n`, then over any break
    // space until the run matches this line's text. EVERY line is located by
    // the text the wrap produced for it (item WRAP1) — the first line and the
    // line after a `\n` too — so `end` below is always the line's own last
    // glyph and the hang is only the glyphs the wrap dropped; the glyph list
    // (`GlyphList::build`) finds its records the same way.
    let inks: Vec<(char, u32)> = spans
        .iter()
        .flat_map(|(t, c)| t.chars().map(move |ch| (ch, *c)))
        .collect();
    let run: Vec<char> = inks.iter().map(|(ch, _)| *ch).collect();
    let mut starts = Vec::with_capacity(lines.len());
    let mut next = 0usize;
    for (i, line) in lines.iter().enumerate() {
        let want: Vec<char> = line.iter().flat_map(|(t, _)| t.chars()).collect();
        let mut consumed = next;
        if i > 0 && run.get(consumed) == Some(&'\n') {
            consumed += 1;
        }
        while consumed < run.len()
            && !run[consumed..]
                .iter()
                .take(want.len())
                .copied()
                .eq(want.iter().copied())
        {
            consumed += 1;
        }
        next = consumed + want.len();
        starts.push(consumed);
    }
    for (i, line) in lines.iter().enumerate() {
        let y = top + i as i32 * pitch;
        let consumed = starts[i];
        let end = consumed + line.iter().map(|(t, _)| t.chars().count()).sum::<usize>();
        // `widgets.md` §4.5.4 (vi) (A·R374, item TEXT2): **a wrap keeps its break space** —
        // `Recalculate` breaks AFTER it, so the glyphs between this line's text and the next
        // line's first glyph (never a `\n`, which ends its line undrawn) stay this line's last
        // glyphs, drawn and banded like any glyph; the line is placed by its width without them.
        let hang_to = match starts.get(i + 1) {
            Some(&s) if run.get(end) != Some(&'\n') => s.clamp(end, run.len().max(end)),
            _ => end,
        };
        let hang = &inks[end.min(inks.len())..hang_to.min(inks.len())];
        let drawn: std::borrow::Cow<[(String, u32)]> = if hang.is_empty() {
            std::borrow::Cow::Borrowed(line.as_slice())
        } else {
            let mut d = line.clone();
            for &(ch, c) in hang {
                push_run(&mut d, ch.encode_utf8(&mut [0u8; 4]), c);
            }
            std::borrow::Cow::Owned(d)
        };
        let hang_w = atlas.measure(&hang.iter().map(|(ch, _)| *ch).collect::<String>());
        let line = &*drawn;
        let here: usize = line.iter().map(|(t, _)| t.encode_utf16().count()).sum();
        let sel = selection.map(|(a, b)| {
            (
                a.saturating_sub(consumed),
                b.saturating_sub(consumed).min(here),
            )
        });
        let last = i + 1 == lines.len();
        let car = caret.and_then(|(c, color)| {
            let local = c.checked_sub(consumed)?;
            (local < here || (last && local == here)).then_some((local, color))
        });
        // §4.5.6 item 2: every glyph of every line is drawn — no line cull, no test against
        // the view; a line outside the window `U` draws nothing by item 3's per-glyph clip.
        raster_runs_line_in(
            frame,
            fw,
            fh,
            (cx, y, cw, pitch),
            bounds,
            atlas,
            line,
            h_just,
            V_TOP,
            outline,
            sel,
            car,
            0,
            scroll_x,
            h_box,
            hang_w,
        );
    }
}

/// The display lines a run list resolves to, each a list of RUNS with their
/// own colours (`widgets.md` §4.5's per-glyph ink, [`raster_spans_in`]) — the
/// measurement half of [`raster_spans_in`], so a caller that has to know how
/// tall a body is (§4.8's scrollable paper size) asks the same function the
/// rasteriser does.
///
/// Wrapping breaks the line's whole text with [`wrap_words`] and then hands
/// each wrapped line the colours of the characters it took; a break space is not
/// measured into its line (`widgets.md` §4.5.4 (vi): `Recalculate` measures the old line
/// without it) — the rasteriser draws it as that line's last glyph.
pub fn span_lines<'a>(
    atlas: impl Into<GlyphFonts<'a>>,
    spans: &[(String, u32)],
    width: i32,
    wrap: bool,
) -> Vec<Vec<(String, u32)>> {
    let atlas: GlyphFonts<'a> = atlas.into();
    let nl = char::from(10);
    let mut raw: Vec<Vec<(String, u32)>> = Vec::new();
    for (text, color) in spans {
        for (i, piece) in text.split(nl).enumerate() {
            match raw.last_mut() {
                Some(cur) if i == 0 => push_run(cur, piece, *color),
                _ => raw.push(vec![(piece.to_string(), *color)]),
            }
        }
    }
    if raw.is_empty() {
        raw.push(vec![(String::new(), 0)]);
    }
    if !wrap {
        return raw;
    }
    raw.into_iter()
        .flat_map(|line| wrap_runs(atlas, &line, width))
        .collect()
}

/// Continue a display line with `piece` in `color`. A line that holds only
/// its empty opening run takes the colour of the first piece written to it; a
/// piece in the last run's colour joins that run.
fn push_run(line: &mut Vec<(String, u32)>, piece: &str, color: u32) {
    if let [only] = line.as_mut_slice() {
        if only.0.is_empty() {
            only.1 = color;
        }
    }
    if piece.is_empty() {
        return;
    }
    match line.last_mut() {
        Some(r) if r.1 == color => r.0.push_str(piece),
        _ => line.push((piece.to_string(), color)),
    }
}

/// [`wrap_words`] over one display line of runs: the break positions come
/// from the line's whole text, and each wrapped line takes back the colours of
/// the characters it holds. `wrap_words` only ever drops break spaces and
/// never opens a later line with one, so each wrapped line is found by
/// skipping forward to where its text starts.
fn wrap_runs(atlas: GlyphFonts<'_>, line: &[(String, u32)], width: i32) -> Vec<Vec<(String, u32)>> {
    let text: String = line.iter().map(|(t, _)| t.as_str()).collect();
    let inks: Vec<(char, u32)> = line
        .iter()
        .flat_map(|(t, c)| t.chars().map(move |ch| (ch, *c)))
        .collect();
    let opening = line.first().map_or(0, |r| r.1);
    let mut at = 0usize;
    wrap_words(atlas, &text, width)
        .into_iter()
        .map(|wrapped| {
            let want: Vec<char> = wrapped.chars().collect();
            while at < inks.len()
                && !inks[at..]
                    .iter()
                    .map(|(ch, _)| *ch)
                    .take(want.len())
                    .eq(want.iter().copied())
            {
                at += 1;
            }
            let mut runs: Vec<(String, u32)> =
                vec![(String::new(), inks.get(at).map_or(opening, |(_, c)| *c))];
            for &(ch, c) in inks.iter().skip(at).take(want.len()) {
                push_run(&mut runs, &ch.to_string(), c);
            }
            at += want.len();
            runs
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use ac_dat::font::GlyphDesc;

    /// `types/appraisal.md` §3.14 builds its body by appending runs that each
    /// open with their own newline, so a run boundary IS a line boundary and
    /// every line takes the colour of the run that wrote it.
    #[test]
    fn span_lines_colours_line_by_line() {
        let atlas = tiny_font();
        let nl = char::from(10);
        let spans = vec![
            ("first".to_string(), 10u32),
            (format!("{nl}second"), 20),
            (format!("{nl}{nl}third"), 30),
        ];
        let got = span_lines(&atlas, &spans, 1000, false);
        let line = |t: &str, c: u32| vec![(t.to_string(), c)];
        assert_eq!(
            got,
            vec![
                line("first", 10),
                line("second", 20),
                line("", 30),
                line("third", 30),
            ]
        );
    }

    /// `widgets.md` §4.5: the main pass inks each glyph with the glyph's own
    /// `m_color`, so an append that does NOT open a line keeps its own colour
    /// beside the run before it — `panels.md` §6.2.2.1's footer title,
    /// `Heavy Weapons: 340` in style 0 and ` (-18)` in style 3 on one line.
    #[test]
    fn a_mid_line_append_keeps_its_own_colour() {
        let atlas = tiny_font();
        let joined = span_lines(
            &atlas,
            &[("ab".to_string(), 1), ("cd".to_string(), 2)],
            1000,
            false,
        );
        assert_eq!(
            joined,
            vec![vec![("ab".to_string(), 1), ("cd".to_string(), 2)]]
        );
        // Wrapped: the break comes from the whole line's text, and each
        // wrapped line takes back the colours of the characters it holds —
        // including a run that straddles the break.
        let wrapped = span_lines(
            &atlas,
            &[("AA B".to_string(), 1), ("B".to_string(), 2)],
            5,
            true,
        );
        assert_eq!(
            wrapped,
            vec![
                vec![("AA".to_string(), 1)],
                vec![("B".to_string(), 1), ("B".to_string(), 2)],
            ]
        );
        // …and the rasteriser inks them so: 'A' white at x 0..2, 'B' green at
        // x 3..5.
        let mut frame = vec![0u8; 8 * 2 * 4];
        raster_spans_in(
            &mut frame,
            8,
            2,
            (0, 0, 8, 2),
            (0, 0, 8, 2),
            &atlas,
            &[
                ("A".to_string(), 0xFFFF_FFFF),
                ("B".to_string(), 0xFF00_FF00),
            ],
            H_LEFT,
            V_TOP,
            None,
            false,
            0,
            None,
        );
        let px = |x: usize| &frame[x * 4..x * 4 + 4];
        assert_eq!(px(0), &[255, 255, 255, 255], "the first run's own ink");
        assert_eq!(px(3), &[0, 255, 0, 255], "the appended run's own ink");
    }

    fn tiny_font() -> FontAtlas {
        // Two glyphs 'A' (2x2 at 0,0) and 'B' (2x2 at 2,0) on a 4x2 white
        // fully-opaque surface.
        let font = Font {
            did: 1,
            max_char_height: 2,
            max_char_width: 2,
            glyphs: vec![
                GlyphDesc {
                    unicode: 'A' as u16,
                    offset_x: 0,
                    offset_y: 0,
                    width: 2,
                    height: 2,
                    h_before: 0,
                    h_after: 1,
                    v_before: 0,
                },
                GlyphDesc {
                    unicode: 'B' as u16,
                    offset_x: 2,
                    offset_y: 0,
                    width: 2,
                    height: 2,
                    h_before: 0,
                    h_after: 0,
                    v_before: 0,
                },
            ],
            h_border: 0,
            v_border: 0,
            baseline_offset: 0,
            fg_surface: 2,
            bg_surface: 0,
        };
        FontAtlas::with_layers(
            font,
            FontLayers {
                fg: Arc::new(A8Image {
                    width: 4,
                    height: 2,
                    data: vec![255u8; 4 * 2],
                }),
                bg: None,
            },
        )
        .unwrap()
    }

    #[test]
    fn measure_uses_advance_fields() {
        let a = tiny_font();
        assert_eq!(a.measure("A"), 3); // 0 + 2 + 1
        assert_eq!(a.measure("AB"), 5);
        assert_eq!(a.measure("AZ"), 3); // unmapped glyph contributes nothing
    }

    #[test]
    fn raster_covers_glyph_cells_and_clips() {
        let a = tiny_font();
        let mut frame = vec![0u8; 8 * 2 * 4];
        raster_line(
            &mut frame,
            8,
            2,
            (0, 0, 8, 2),
            &a,
            "AB",
            0xFF00_FF00,
            H_LEFT,
            V_TOP,
            None,
        );
        // 'A' at x 0..2, 'B' at x 3..5 (after A's h_after 1).
        let lit: Vec<u32> = (0..8)
            .filter(|&x| frame[(x * 4 + 3) as usize] != 0)
            .collect();
        assert_eq!(lit, vec![0, 1, 3, 4]);
        // Green channel carried the colour.
        assert_eq!(frame[1], 255);
        // Clip: nothing outside a 1px-wide clip.
        let mut f2 = vec![0u8; 8 * 2 * 4];
        raster_line(
            &mut f2,
            8,
            2,
            (0, 0, 1, 2),
            &a,
            "AB",
            0xFF00_FF00,
            H_LEFT,
            V_TOP,
            None,
        );
        let lit2 = (0..8).filter(|&x| f2[(x * 4 + 3) as usize] != 0).count();
        assert_eq!(lit2, 1);
    }

    #[test]
    fn justification_is_one_ladder_and_its_fall_through_is_the_near_edge() {
        let a = tiny_font();
        // §4.5.1: **1 alone centres**. §4.5's old "else center" reading is
        // what this test used to assert, with 0 and 7 in the centre set.
        let mut c = vec![0u8; 16 * 2 * 4];
        raster_line(
            &mut c,
            16,
            2,
            (0, 0, 16, 2),
            &a,
            "A",
            0xFFFF_FFFF,
            JUST_CENTER,
            V_TOP,
            None,
        );
        // run 3 wide in 16: `(16>>1) - (3>>1)` = 8 - 1 = 7.
        assert_ne!(c[(7 * 4 + 3) as usize], 0, "1 centres");
        assert_eq!(c[(6 * 4 + 3) as usize], 0);
        // …and EVERYTHING else — the ctor's 2 and 4, an unset 0, a 6, a 7 —
        // is the near edge. This is the whole of the correction: before it,
        // every one of these centred.
        for near in [0u32, 2, 4, 6, 7, 100] {
            let mut n = vec![0u8; 16 * 2 * 4];
            raster_line(
                &mut n,
                16,
                2,
                (0, 0, 16, 2),
                &a,
                "A",
                0xFFFF_FFFF,
                near,
                V_TOP,
                None,
            );
            assert_ne!(n[3], 0, "h_just {near} draws at the LEFT edge");
        }
        // 3 AND 5 are both the far edge, on both axes — one ladder, two
        // members. A client that keeps a per-axis table has 5 meaning
        // nothing horizontally and 3 meaning nothing vertically.
        for far in [JUST_FAR_ODD, JUST_FAR_EVEN] {
            let mut r = vec![0u8; 16 * 2 * 4];
            raster_line(
                &mut r,
                16,
                2,
                (0, 0, 16, 2),
                &a,
                "A",
                0xFFFF_FFFF,
                far,
                V_TOP,
                None,
            );
            // starts at 16-3 = 13, cells 13,14.
            assert_ne!(
                r[(13 * 4 + 3) as usize],
                0,
                "h_just {far} is the right edge"
            );
            assert_eq!(r[(15 * 4 + 3) as usize], 0); // h_after cell is empty
        }
        // Vertical, the same ladder: a 1-px-tall glyph in 5 rows.
        let row_lit = |f: &[u8], y: usize| f[(y * 16 * 4) + 3] != 0;
        let line_h = a.font.max_char_height as usize;
        for (v, want) in [
            (V_SEED, 0),
            (0, 0),
            (2, 0),
            (JUST_FAR_ODD, 5 - line_h),
            (JUST_FAR_EVEN, 5 - line_h),
            (JUST_CENTER, (5 >> 1) - (line_h >> 1)),
        ] {
            let mut f = vec![0u8; 16 * 5 * 4];
            raster_line(
                &mut f,
                16,
                5,
                (0, 0, 16, 5),
                &a,
                "A",
                0xFFFF_FFFF,
                H_LEFT,
                v,
                None,
            );
            assert!(row_lit(&f, want), "v_just {v} draws at row {want}");
        }
    }

    #[test]
    fn an_unauthored_text_draws_at_the_top_left() {
        // §4.5.1's headline, stated as the pair of ctor literals rather than
        // as two numbers: `UIElement_Text`'s constructor seeds 2 / 4 and both
        // are fall-through values, so a Text (or a Button caption — a Button
        // IS-A Text) that authors neither property draws TOP-LEFT.
        let a = tiny_font();
        let mut f = vec![0u8; 16 * 5 * 4];
        raster_line(
            &mut f,
            16,
            5,
            (0, 0, 16, 5),
            &a,
            "A",
            0xFFFF_FFFF,
            H_SEED,
            V_SEED,
            None,
        );
        assert_ne!(f[3], 0, "the seeds draw the glyph at (0, 0)");
    }

    #[test]
    fn centring_is_two_shifts_and_not_one_halving() {
        // §4.5.1's offset is `(box>>1) - (extent>>1)`, which is not
        // `(box - extent)/2`: 11 and 4 agree at 3, 10 and 3 do not (4 vs 3).
        assert_eq!(just_offset(JUST_CENTER, 11, 4), 3);
        assert_eq!(just_offset(JUST_CENTER, 10, 3), 4);
        assert_eq!((10 - 3) / 2, 3);
        assert_eq!(just_offset(JUST_FAR_ODD, 10, 3), 7);
        assert_eq!(just_offset(JUST_FAR_EVEN, 10, 3), 7);
        assert_eq!(just_offset(H_SEED, 10, 3), 0);
        assert_eq!(just_offset(V_SEED, 10, 3), 0);
    }

    fn halo_font() -> FontAtlas {
        // Same glyphs as `tiny_font`, borders 1/1, plus a background surface
        // whose cells are the glyph cells dilated by one pixel each way (a
        // 4x2 fg with two 2x2 glyphs -> the bg is read with 1-px borders, so
        // it must be at least 6x4 and every texel opaque).
        let mut font = tiny_font().font;
        font.h_border = 1;
        font.v_border = 1;
        font.bg_surface = 3;
        FontAtlas::with_layers(
            font,
            FontLayers {
                fg: Arc::new(A8Image {
                    width: 4,
                    height: 2,
                    data: vec![255u8; 4 * 2],
                }),
                bg: Some(Arc::new(A8Image {
                    width: 6,
                    height: 4,
                    data: vec![255u8; 6 * 4],
                })),
            },
        )
        .unwrap()
    }

    #[test]
    fn outline_with_a_halo_font_draws_the_expanded_background_cell_first_in_the_outline_colour() {
        // §4.5 flags 0x7000 / §4.2's badge paragraph: 'A' at (2,1) in an 8x4
        // box. Ink covers x 2..4, y 1..3; the halo (bg cell expanded by the
        // 1/1 borders) covers x 1..5, y 0..4 — black; the ink lands on top,
        // white; the halo's corners are whatever the bg atlas holds (opaque
        // here, so the ring is a full box in this fixture).
        let a = halo_font();
        let mut frame = vec![0u8; 8 * 4 * 4];
        raster_line(
            &mut frame,
            8,
            4,
            (2, 1, 6, 3),
            &a,
            "A",
            0xFFFF_FFFF,
            H_LEFT,
            V_TOP,
            Some(0xFF00_0000),
        );
        let px = |x: usize, y: usize| -> [u8; 4] {
            let i = (y * 8 + x) * 4;
            frame[i..i + 4].try_into().unwrap()
        };
        // Ink: white, opaque (4Alpha onto a transparent destination copies whole).
        assert_eq!(px(2, 1), [255, 255, 255, 255]);
        assert_eq!(px(3, 2), [255, 255, 255, 255]);
        // Halo ring — clipped to the text box (x >= 2, y >= 1), so the left
        // and top rows of the ring are cut and the right/bottom ones remain.
        assert_eq!(px(4, 1), [0, 0, 0, 255], "right of the glyph: black halo");
        assert_eq!(px(2, 3), [0, 0, 0, 255], "below the glyph: black halo");
        assert_eq!(px(1, 1), [0, 0, 0, 0], "outside the box: untouched");
        // No outline: no halo anywhere.
        let mut plain = vec![0u8; 8 * 4 * 4];
        raster_line(
            &mut plain,
            8,
            4,
            (2, 1, 6, 3),
            &a,
            "A",
            0xFFFF_FFFF,
            H_LEFT,
            V_TOP,
            None,
        );
        assert_eq!(plain[((8 + 4) * 4) + 3], 0);
    }

    #[test]
    fn outline_without_a_halo_font_stamps_the_mask_eight_times() {
        // §4.5 flags 0x9000: a font with no background surface outlines by
        // stamping the foreground at the eight neighbours.
        let a = tiny_font();
        let mut frame = vec![0u8; 8 * 4 * 4];
        raster_line(
            &mut frame,
            8,
            4,
            (0, 0, 8, 4),
            &a,
            "A",
            0xFFFF_FFFF,
            H_LEFT,
            V_TOP,
            Some(0xFFFF_0000),
        );
        // 'A' at x 0..2, y 0..2 (V_TOP, line height 2, drawn at row 0). The
        // (+1,+1) stamp reaches (2,2); the ink never does.
        let px = |x: usize, y: usize| -> [u8; 4] {
            let i = (y * 8 + x) * 4;
            frame[i..i + 4].try_into().unwrap()
        };
        assert_eq!(
            px(2, 2),
            [255, 0, 0, 255],
            "the diagonal stamp, outline red"
        );
        assert_eq!(px(0, 0), [255, 255, 255, 255], "ink on top");
        assert_eq!(px(3, 3), [0, 0, 0, 0]);
    }

    #[test]
    fn the_colour_pass_scales_the_mask_by_the_colour_strength_byte() {
        // §3.2.1: `a = (A · ⁺mod) ≫ 8` with mod = the colour's top byte; over a
        // transparent texel the 4Alpha law copies the whole source dword
        // `(A ≪ 24) | colour` — alpha A, not a (item IK1).
        let a = tiny_font();
        let mut frame = vec![0u8; 8 * 2 * 4];
        raster_line(
            &mut frame,
            8,
            2,
            (0, 0, 8, 2),
            &a,
            "A",
            0x80FF_FFFF,
            H_LEFT,
            V_TOP,
            Some(0xFF00_0000),
        );
        // ⁺0x80 = 0x81; a = (255 · 0x81) ≫ 8 = 128. The outline stamps made
        // the pixel opaque black first, so the ink lands by the d.a==255 branch
        // (the 3Alpha lerp): r = 0 − ((0·129)≫8) + ((255·129)≫8) = 128, a kept.
        assert_eq!(&frame[0..4], &[128, 128, 128, 255]);
    }
}

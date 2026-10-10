//! The caret hit-test — `ui/widgets.md` §4.5.3 (A·R231): `DeterminePositionFromXY`,
//! `GlyphList::FindLineFromY`, `GlyphList::FindPosFromLineAndPixels`, `InqGlyph`.
//!
//! ONE law for every mouse path into a Text: the edit control's click (`MouseDown` →
//! `SetCursorPosition`) and the log's tag click (`MouseUp` → `InqGlyph` → the tag's
//! `HandleClick`, `ui/chat.md` §5.1.1) call the same body, [`determine_position_from_xy`].
//!
//! The glyph list is the Text's VISIBLE glyphs — tag markup made none — one glyph per
//! character, a `\n` included; its line records are the draw's own lines
//! ([`crate::text::wrap_words`] at the text box's width, the Text wrapping unless it
//! is `one_line`), each `maxCharHeight` tall.

use crate::text::GlyphFonts;

/// `GlyphLine`: the first glyph's index, the line's width, its height.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GlyphLine {
    pub index: usize,
    pub width: i32,
    pub height: i32,
}

/// `GlyphList`: every glyph's advance and whether it is a `\n`, and the line records.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct GlyphList {
    pub advances: Vec<i32>,
    pub newline: Vec<bool>,
    pub lines: Vec<GlyphLine>,
}

/// A glyph's advance (§4.5.3): `Font::GetCharWidthA` = `HorizontalOffsetBefore + Width
/// + HorizontalOffsetAfter` summed unsigned as ONE BYTE, read from the glyph's own font
/// (item UM5: the fallback for a character the element font lacks, `widgets.md` §4.5.6 item
/// 6); a code point neither font holds takes the element font's `?` descriptor.
pub fn glyph_advance<'a>(fonts: impl Into<GlyphFonts<'a>>, u: u16) -> i32 {
    let atlas = fonts.into().font_of(u);
    let desc = atlas
        .char_map
        .glyph_index(&atlas.font, u)
        .or_else(|| atlas.char_map.glyph_index(&atlas.font, u16::from(b'?')))
        .and_then(|i| atlas.font.glyphs.get(i));
    match desc {
        Some(g) => i32::from(
            (g.h_before as u8)
                .wrapping_add(g.width)
                .wrapping_add(g.h_after as u8),
        ),
        None => 0,
    }
}

impl GlyphList {
    /// The glyph list of `text` laid out in a box `box_w` wide: one record per display
    /// line — each `\n` ends its record (the `\n` is that line's last glyph), a wrapped
    /// line's record starts where its text starts (a break space ends the line before
    /// it), and a trailing `\n` leaves the empty record after it at the count. An empty
    /// text has no lines. Every record is located by the text the wrap produced for its
    /// line (item WRAP1): a paragraph's leading spaces are its first line's first glyphs
    /// (`widgets.md` §4.5.4 (vi), §4.5.6 items 2 and 5), as the raster draws them.
    pub fn build<'a>(
        atlas: impl Into<GlyphFonts<'a>>,
        text: &str,
        box_w: i32,
        wrap: bool,
    ) -> GlyphList {
        let atlas: GlyphFonts<'a> = atlas.into();
        let chars: Vec<char> = text.chars().collect();
        let advance = |c: char| {
            let mut b = [0u16; 2];
            glyph_advance(atlas, c.encode_utf16(&mut b)[0])
        };
        let advances: Vec<i32> = chars.iter().map(|&c| advance(c)).collect();
        let newline: Vec<bool> = chars.iter().map(|&c| c == '\n').collect();
        let height = (atlas.element().font.max_char_height as i32).max(1);
        let mut lines = Vec::new();
        if chars.is_empty() {
            return GlyphList {
                advances,
                newline,
                lines,
            };
        }
        let width_of = |from: usize, len: usize| -> i32 { advances[from..from + len].iter().sum() };
        let mut start = 0usize;
        for para in text.split('\n') {
            let len = para.chars().count();
            let pieces = if wrap {
                crate::text::wrap_words(atlas, para, box_w)
            } else {
                vec![para.to_string()]
            };
            let pchars: Vec<char> = para.chars().collect();
            let mut at = 0usize;
            for piece in pieces {
                let want: Vec<char> = piece.chars().collect();
                // A line starts where its text starts: a wrapped line past the break
                // space(s); the first line at the paragraph's first glyph, spaces included.
                while at < pchars.len()
                    && !pchars[at..]
                        .iter()
                        .take(want.len())
                        .copied()
                        .eq(want.iter().copied())
                {
                    at += 1;
                }
                lines.push(GlyphLine {
                    index: start + at,
                    width: width_of(start + at, want.len().min(len - at)),
                    height,
                });
                at += want.len();
            }
            start += len + 1;
        }
        GlyphList {
            advances,
            newline,
            lines,
        }
    }

    /// The glyph count.
    pub fn count(&self) -> usize {
        self.advances.len()
    }

    /// `GlyphList::FindLineFromY(y)`: `y ≤ 0` → line 0; else the first line whose
    /// running height sum is `≥ y` (a band is `(top, bottom]`); past the last → the
    /// LAST line; 0 with no lines.
    pub fn find_line_from_y(&self, y: i32) -> usize {
        if y <= 0 {
            return 0;
        }
        let mut sum = 0i32;
        for (i, l) in self.lines.iter().enumerate() {
            sum += l.height;
            if sum >= y {
                return i;
            }
        }
        self.lines.len().saturating_sub(1)
    }

    /// `GlyphList::FindPosFromLineAndPixels(line, x, halve)`: `None` for a line past
    /// the records. `x > width` compared UNSIGNED (a negative `x` too) → the line's
    /// last glyph, or the count on the last line; else the walk — `x ≤ advance / 2`
    /// (halved when `halve`, integer floor, signed) → this glyph; the line's closing
    /// `\n` → its index; else `x −= advance`, next — the list ending → the count.
    pub fn find_pos_from_line_and_pixels(&self, line: usize, x: i32, halve: bool) -> Option<usize> {
        let rec = self.lines.get(line)?;
        let last_line = line + 1 == self.lines.len();
        let end = self.lines.get(line + 1).map_or(self.count(), |n| n.index);
        if (x as u32) > (rec.width as u32) {
            return Some(if last_line { self.count() } else { end - 1 });
        }
        let mut x = x;
        let mut pos = rec.index;
        while pos < self.count() {
            let w = self.advances[pos];
            let limit = if halve { w / 2 } else { w };
            if x <= limit {
                return Some(pos);
            }
            if self.newline[pos] && pos + 1 == end {
                return Some(pos);
            }
            x -= w;
            pos += 1;
        }
        Some(pos)
    }

    /// `GlyphList::InqGlyph(pos)`: the glyph AT `pos`; the count (or past it) is none.
    pub fn inq_glyph(&self, pos: usize) -> Option<usize> {
        (pos < self.count()).then_some(pos)
    }

    /// `FindXYFromPosition(pos)`'s y and that line's height: the line is the last record
    /// starting at or before `pos` (`FindCurrentLine`), its top the heights above it
    /// summed. `(0, 0)` with no lines.
    pub fn line_top_of(&self, pos: usize) -> (i32, i32) {
        let line = self.lines.iter().rposition(|l| l.index <= pos).unwrap_or(0);
        let top = self.lines.iter().take(line).map(|l| l.height).sum();
        (top, self.lines.get(line).map_or(0, |l| l.height))
    }

    /// `IsPositionInView(pos)`'s multi-line arm (`widgets.md` §4.5.5 item 2, A·R288):
    /// `top ≥ scrollY` and `top + h ≤ scrollY + viewH`, `h = min(the element font's
    /// maxCharHeight, viewH)` — exact to the pixel, no tolerance. A `pos` past the count
    /// (`FindXYFromPosition` fails) is FALSE.
    pub fn is_position_in_view(&self, pos: usize, scroll_y: i32, view_h: i32, max_h: i32) -> bool {
        if pos > self.count() {
            return false;
        }
        let (top, _) = self.line_top_of(pos);
        top >= scroll_y && top + max_h.min(view_h) <= scroll_y + view_h
    }

    /// `FindXYFromPosition(pos)`'s x: the advances from `pos`'s line's first glyph up to
    /// `pos`, in glyph-list pixels (no margin, no justification). Item CE2.
    pub fn x_of(&self, pos: usize) -> i32 {
        let from = self
            .lines
            .iter()
            .rfind(|l| l.index <= pos)
            .map_or(0, |l| l.index);
        self.advances[from.min(pos)..pos.min(self.count())]
            .iter()
            .sum()
    }

    /// The glyph extent's width — the widest line record (§4.5.5's paper, less margins).
    pub fn extent_w(&self) -> i32 {
        self.lines.iter().map(|l| l.width).max().unwrap_or(0)
    }

    /// `IsPositionInView(pos)`'s ONE-LINE arm (`widgets.md` §4.5.5 item 2; item CE2): TRUE
    /// iff `x ≥ scrollX` and `x + 2 ≤ scrollX + viewW`, exact to the pixel. A `pos` past
    /// the count is FALSE.
    pub fn is_position_in_view_x(&self, pos: usize, scroll_x: i32, view_w: i32) -> bool {
        if pos > self.count() {
            return false;
        }
        let x = self.x_of(pos);
        x >= scroll_x && x + 2 <= scroll_x + view_w
    }

    /// `ScrollToPosition(pos)`'s ONE-LINE `x` (§4.5.5 item 3; item CE2) before the clamp:
    /// `x + 2 − viewW` when `x + 2 > scrollX + viewW`, otherwise the glyph's own `x`. (The
    /// arm's `y` is `max(paperH − viewH, 0)`, the caller's.)
    pub fn scroll_x_to_position(&self, pos: usize, scroll_x: i32, view_w: i32) -> i32 {
        let x = self.x_of(pos);
        if x + 2 > scroll_x + view_w {
            x + 2 - view_w
        } else {
            x
        }
    }

    /// `ScrollToPosition(pos)`'s multi-line arm (§4.5.5 item 3, A·R288) before the clamp:
    /// `h = min(maxCharHeight, viewH)`; its bottom below `scrollY + viewH` → `scrollY = top
    /// + h − viewH`, **otherwise `scrollY = top`** — above the view and already inside it
    /// alike (the body is NOT minimal). The caller clamps to `[0, paper − box]`
    /// (`SetScrollableXY`, attribute 0x73 unauthored reads TRUE) and moves the bar.
    pub fn scroll_y_to_position(&self, pos: usize, scroll_y: i32, view_h: i32, max_h: i32) -> i32 {
        let (top, _) = self.line_top_of(pos);
        let h = max_h.min(view_h);
        if top + h > scroll_y + view_h {
            top + h - view_h
        } else {
            top
        }
    }
}

/// `UIElement_Text::DeterminePositionFromXY(x_local, y_local)` (§4.5.3), where the caller
/// passes `x_local = x − screen x0 − m_margL`, `y_local = y − screen y0 − m_margU`:
/// `line = FindLineFromY(y_local + scrollY)`; `FindPosFromLineAndPixels(line, x_local +
/// scrollX − CalcJustification(lineWidth, horizontal), halve)`; `min(pos, count)`; 0 on
/// failure. `CalcJustification` = `m_margL` + §4.5.1's horizontal offset over `box_w`
/// (the text box the draw lays the line into) — so the left margin is subtracted twice.
/// [DERIVED — §4.5.3's own tag: the 2 px bias of the chat log / entry is read, not
/// witnessed; kept.] No vertical justification enters.
pub fn determine_position_from_xy(
    list: &GlyphList,
    x_local: i32,
    y_local: i32,
    scroll: (i32, i32),
    marg_l: i32,
    h_just: u32,
    box_w: i32,
) -> usize {
    let line = list.find_line_from_y(y_local + scroll.1);
    let w = list.lines.get(line).map_or(0, |l| l.width);
    // §4.5.1 (item LK1): the horizontal box is `MAX(paper width, W)` less both margins — the
    // widest line's width when a line overflows the margin box.
    let box_w = list
        .lines
        .iter()
        .map(|l| l.width)
        .max()
        .unwrap_or(0)
        .max(box_w);
    let just = marg_l + crate::text::just_offset(h_just, box_w, w);
    match list.find_pos_from_line_and_pixels(line, x_local + scroll.0 - just, true) {
        Some(pos) => pos.min(list.count()),
        None => 0,
    }
}

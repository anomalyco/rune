//! Synthetic bold, as Chromium's Skia draws it for text asking for bold of a face that has none
//! (SimSun, MS Gothic): the glyph's outline filled and stroked at once, the stroke
//! `size × [1/24 at 9 px … 1/32 at 36 px]` wide (`SkScalerContext::MakeRecAndEffects`,
//! `kStdFakeBoldInterpKeys`), so it grows by half that on every side with mitred joins, and Blink
//! widens each advance by a pixel ([`ADVANCE`]). Which runs take it is
//! `system_weight::synthetic_bold`; their brush carries [`SYNTHETIC_BOLD`] to the rasteriser.

#[cfg(test)]
use std::ops::Range;

use skrifa::instance::{LocationRef, NormalizedCoord, Size};
use skrifa::outline::{DrawSettings, OutlinePen};
use skrifa::{FontRef, GlyphId, MetadataProvider};
use zeno::{Command, Format, Join, Mask, Origin, Placement, Point, Stroke};

#[cfg(test)]
use crate::Span;

/// What Blink adds to each advance in synthetic bold, in points (`SimpleFontData`'s
/// `SyntheticBoldOffset`, a CSS pixel).
pub(crate) const ADVANCE: f32 = 1.0;

/// The brush bit of a glyph run in synthetic bold; the rest is its `Ink`.
pub(crate) const SYNTHETIC_BOLD: u32 = 0x8000_0000;

/// The brushes `ranges` take: each piece's layout-span ordinal (the last layout-affecting span
/// over it) with [`SYNTHETIC_BOLD`], split where those spans change.
#[cfg(test)]
pub(crate) fn inks(ranges: &[Range<usize>], spans: &[Span]) -> Vec<(Range<usize>, u32)> {
    if ranges.is_empty() {
        return Vec::new();
    }
    let map = crate::layout::span_map::SpanMap::new(
        crate::layout::span::layout_spans(spans).enumerate().map(|(i, s)| {
            let ink = i
                .checked_add(1)
                .and_then(|n| u32::try_from(n).ok())
                .filter(|&n| n <= crate::layout::mono_cells::INK_SPAN_MASK)
                .unwrap_or(0);
            (s.start as usize..s.end as usize, ink)
        }),
    );
    let mut out = Vec::with_capacity(ranges.len());
    for r in ranges {
        map.for_each_in(r.clone(), |piece, ink| {
            out.push((piece, ink.unwrap_or(0) | SYNTHETIC_BOLD));
        });
    }
    out
}

/// The stroke Skia adds round a glyph `ppem` device px tall (`SkScalarInterpFunc` over
/// 9 → 1/24 and 36 → 1/32, held past either end).
pub(crate) fn stroke(ppem: f32) -> f32 {
    let t = ((ppem - 9.0) / (36.0 - 9.0)).clamp(0.0, 1.0);
    ppem * (1.0 / 24.0 + t * (1.0 / 32.0 - 1.0 / 24.0))
}

struct BoldPen {
    lean: f32,
    phase_x: f32,
    shift_y: f32,
    path: Vec<Command>,
}

impl BoldPen {
    fn p(&self, x: f32, y: f32) -> Point { Point::new(x + y * self.lean + self.phase_x, y - self.shift_y) }
}

impl OutlinePen for BoldPen {
    fn move_to(&mut self, x: f32, y: f32) { let a = self.p(x, y); self.path.push(Command::MoveTo(a)); }
    fn line_to(&mut self, x: f32, y: f32) { let a = self.p(x, y); self.path.push(Command::LineTo(a)); }
    fn quad_to(&mut self, cx0: f32, cy0: f32, x: f32, y: f32) {
        let (a, b) = (self.p(cx0, cy0), self.p(x, y));
        self.path.push(Command::QuadTo(a, b));
    }
    fn curve_to(&mut self, c0x: f32, c0y: f32, c1x: f32, c1y: f32, x: f32, y: f32) {
        let (a, b, c) = (self.p(c0x, c0y), self.p(c1x, c1y), self.p(x, y));
        self.path.push(Command::CurveTo(a, b, c));
    }
    fn close(&mut self) { self.path.push(Command::Close); }
}

/// `glyph`'s coverage at `ppem` emboldened, its pen `phase_x` right and `shift_y` down of the
/// whole pixel, leaning `skew` degrees (`top` is rows above the baseline).
#[allow(clippy::too_many_arguments)]
pub(crate) fn mask(font: &FontRef<'_>, coords: &[i16], glyph: u16, ppem: f32, phase_x: f32, shift_y: f32, skew: u8) -> Option<(Vec<u8>, Placement)> {
    let g = font.outline_glyphs().get(GlyphId::new(glyph as u32))?;
    let location: Vec<NormalizedCoord> = coords.iter().map(|&c| NormalizedCoord::from_bits(c)).collect();
    let lean = if skew == 0 { 0.0 } else { (skew as f32).to_radians().tan() };
    let mut pen = BoldPen { lean, phase_x, shift_y, path: Vec::new() };
    g.draw(DrawSettings::unhinted(Size::new(ppem), LocationRef::new(&location)), &mut pen).ok()?;
    let path = pen.path;
    if path.is_empty() {
        return None;
    }
    let mut style = Stroke::new(stroke(ppem));
    style.join(Join::Miter).miter_limit(4.0);
    let (mut out, at) = Mask::new(&path[..]).style(style).format(Format::Alpha).origin(Origin::BottomLeft).inspect(|_, _, _| {}).render();
    // Stroke and fill: the fill's coverage joins the stroke's, inside its bounds.
    let (fill, f) = Mask::new(&path[..]).format(Format::Alpha).origin(Origin::BottomLeft).inspect(|_, _, _| {}).render();
    let (dx, dy) = (f.left - at.left, at.top - f.top);
    for row in 0..f.height as i32 {
        for col in 0..f.width as i32 {
            let (x, y) = (col + dx, row + dy);
            if x < 0 || y < 0 || x >= at.width as i32 || y >= at.height as i32 {
                continue;
            }
            let o = &mut out[(y * at.width as i32 + x) as usize];
            *o = (*o).max(fill[(row * f.width as i32 + col) as usize]);
        }
    }
    Some((out, at))
}

#[cfg(test)]
#[path = "synthetic_bold_tests.rs"]
mod tests;

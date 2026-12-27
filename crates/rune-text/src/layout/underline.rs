//! Underline edges on whole device pixels.

use crate::{BreakReason, LineView, PositionedItem};

#[cfg(test)]
thread_local! {
    static LINE_END_ITEM_VISITS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
pub(crate) fn take_line_end_item_visits() -> usize {
    LINE_END_ITEM_VISITS.with(|c| c.replace(0))
}

/// Per-line horizontal underline bounds in layout device px.
///
/// On lines that ended at a soft wrap ([`BreakReason::Regular`] or [`BreakReason::Emergency`]),
/// trailing hanging whitespace is excluded from the visual trailing edge (right for LTR
/// paragraphs, left for RTL paragraphs). Spaces at the end of the text ([`BreakReason::None`]) or
/// before an explicit newline ([`BreakReason::Explicit`]) stay underlined.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct UnderlineBounds {
    clip_lo: f32,
    clip_hi: f32,
    end: f32,
}

impl UnderlineBounds {
    /// Trims a layout-local span `a..b` to exclude trailing hanging whitespace on a soft-wrapped
    /// line. Returns `None` when trimming removes the entire span.
    #[inline]
    pub fn trim(self, a: f32, b: f32) -> Option<(f32, f32)> {
        let lo = a.max(self.clip_lo);
        let hi = b.min(self.clip_hi);
        if lo == a && hi == b {
            return Some((a, b));
        }
        (hi - lo > 1e-3).then_some((lo, hi))
    }

    /// Trims `a..b` against soft-wrap trailing whitespace and snaps it to whole device pixels
    /// relative to `origin_x`. Returns `None` when trimming leaves no visible underline.
    #[inline]
    pub fn edges(self, origin_x: f32, a: f32, b: f32) -> Option<(f32, f32)> {
        let (lo, hi) = self.trim(a, b)?;
        let (l, r) = underline_edges_with_end(self.end, origin_x, lo, hi);
        if (lo != a || hi != b) && r <= l {
            return None;
        }
        Some((l, r))
    }
}

#[inline]
fn has_wrapped_hanging(line: &LineView<'_>) -> bool {
    matches!(line.break_reason(), BreakReason::Regular | BreakReason::Emergency)
        && line.hanging_advance().is_finite()
        && line.hanging_advance() > 0.0
}

/// Computes [`UnderlineBounds`] for `line` in one pass over its glyph runs.
#[doc(hidden)]
pub fn underline_bounds(line: &LineView<'_>) -> UnderlineBounds {
    let (mut start, mut end) = (f32::INFINITY, f32::NEG_INFINITY);
    for item in line.items() {
        if let PositionedItem::GlyphRun(gr) = item {
            #[cfg(test)]
            LINE_END_ITEM_VISITS.with(|c| c.set(c.get() + 1));
            let x0 = gr.offset();
            start = start.min(x0);
            end = end.max(x0 + gr.advance());
        }
    }
    if !end.is_finite() {
        return UnderlineBounds { clip_lo: f32::NEG_INFINITY, clip_hi: f32::INFINITY, end: 0.0 };
    }
    let (mut clip_lo, mut clip_hi) = (f32::NEG_INFINITY, f32::INFINITY);
    if has_wrapped_hanging(line) {
        let hanging = line.hanging_advance();
        if line.is_rtl() {
            clip_lo = (start + hanging).min(end);
        } else {
            clip_hi = (end - hanging).max(start);
            end = clip_hi;
        }
    }
    UnderlineBounds { clip_lo, clip_hi, end }
}

/// Trims a layout-local underline span `a..b` on a soft-wrapped line using `cache` so each
/// wrapped line is scanned at most once. Lines without soft-wrap hanging whitespace return `a..b`
/// without scanning or inserting into `cache`.
#[inline]
pub(crate) fn trim_wrapped_cached(
    cache: &mut rune_core::HashMap<usize, UnderlineBounds>,
    line_idx: usize,
    line: &LineView<'_>,
    a: f32,
    b: f32,
) -> Option<(f32, f32)> {
    if !has_wrapped_hanging(line) {
        return Some((a, b));
    }
    cache.entry(line_idx).or_insert_with(|| underline_bounds(line)).trim(a, b)
}

/// Rightmost glyph-run edge on `line` in layout device px.
#[doc(hidden)]
pub fn line_end(line: &LineView<'_>) -> f32 {
    let end = line.items().fold(f32::NEG_INFINITY, |e, item| match item {
        PositionedItem::GlyphRun(gr) => {
            #[cfg(test)]
            LINE_END_ITEM_VISITS.with(|c| c.set(c.get() + 1));
            e.max(gr.offset() + gr.advance())
        }
        PositionedItem::InlineBox(_) => e,
    });
    if end.is_finite() { end } else { 0.0 }
}

/// [`underline_edges`] given a precomputed [`line_end`] for `line`.
#[doc(hidden)]
pub fn underline_edges_with_end(end: f32, origin_x: f32, a: f32, b: f32) -> (f32, f32) {
    let r = if b >= end - 0.01 { b } else { b.round() };
    ((origin_x + a.round()).round(), (origin_x + r).round())
}

/// An underline's left and right edges (device px) under layout x `a..b` of `line`, its text
/// starting at `origin_x`. Both are on whole pixels, so runs that touch share an edge, and one
/// that ends its line runs on to where it ends, rounded as the next text box's start rounds (a
/// text box is as wide as its text to a 64th of a pixel and starts at its exact place): a link
/// split into a text element a word meets the next word's line with no gap or overlap at the space.
/// Trailing hanging whitespace on soft-wrapped lines is trimmed before rounding.
#[doc(hidden)]
pub fn underline_edges(line: &LineView<'_>, origin_x: f32, a: f32, b: f32) -> (f32, f32) {
    underline_bounds(line).edges(origin_x, a, b).unwrap_or_else(|| {
        let x = (origin_x + a.round()).round();
        (x, x)
    })
}

/// Unrounded automatic underline thickness in device px (`font_size_px / 10`, at least `1.0`),
/// matching Blink's `text-decoration-thickness: auto`.
#[doc(hidden)]
#[inline]
pub fn auto_underline_thickness_raw(font_size_px: f32) -> f32 {
    if font_size_px.is_finite() && font_size_px > 0.0 {
        (font_size_px * 0.1).max(1.0)
    } else {
        1.0
    }
}

/// Snapped automatic underline thickness in whole device px (`floor(font_size_px / 10)`, min `1.0`).
#[doc(hidden)]
#[inline]
pub fn auto_underline_thickness(font_size_px: f32) -> f32 {
    auto_underline_thickness_raw(font_size_px).floor().max(1.0)
}

/// Automatic gap in device px from the alphabetic baseline to the top edge of an underline of
/// `thickness_px` (`ceil(thickness / 2).max(1.0)`), matching Blink's `text-underline-offset: auto`.
#[doc(hidden)]
#[inline]
pub fn auto_underline_offset(thickness_px: f32) -> f32 {
    if thickness_px.is_finite() && thickness_px > 0.0 {
        (thickness_px * 0.5).ceil().max(1.0)
    } else {
        1.0
    }
}

/// Resolves `(offset_below_baseline_px, thickness_px)` in device px for an underline on text of
/// `font_size_px` (device px), applying optional logical-point `thickness_pt` and baseline-relative
/// `offset_pt` overrides (CSS `text-underline-offset`).
#[doc(hidden)]
#[inline]
pub fn underline_metrics(
    font_size_px: f32,
    scale: f32,
    thickness_pt: Option<f32>,
    offset_pt: Option<f32>,
) -> (f32, f32) {
    let eff_size = if font_size_px.is_finite() && font_size_px > 0.0 {
        font_size_px
    } else {
        10.0 * scale.max(1.0)
    };
    let raw_h = match thickness_pt {
        Some(pt) => (pt * scale).max(0.5),
        None => auto_underline_thickness_raw(eff_size),
    };
    let h = match thickness_pt {
        Some(_) => raw_h,
        None => raw_h.floor().max(1.0),
    };
    let off = match offset_pt {
        Some(pt) => pt * scale,
        None => auto_underline_offset(raw_h),
    };
    (off, h)
}

#[doc(hidden)]
pub use super::decorations::skip_ink::for_each_skip_ink_segment;

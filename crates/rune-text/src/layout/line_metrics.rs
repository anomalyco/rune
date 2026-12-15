//! Heights and line fill read from a finished layout.

use crate::{BrokenParagraph, LineHeightMode, LineMetrics};
use rune_core::tok::TextStyle;

/// `px` device pixels rounded up to a 64th of one, the unit Chromium's layout keeps a text
/// run's width in (`LayoutUnit`): a label is as wide as its glyphs, so what follows it sits
/// where Chromium puts it, never up to a pixel further on.
#[doc(hidden)]
pub fn text_width(px: f32) -> f32 {
    ((px - 1e-3) * 64.0).ceil().max(0.0) / 64.0
}

/// Whether `l` carries text bytes or inline boxes rather than Parley's synthetic empty-string
/// line used solely to hold placeholder metrics.
#[inline]
pub(crate) fn layout_has_content(l: &BrokenParagraph) -> bool {
    !l.is_empty() && (l.text_len() > 0 || l.inline_boxes().next().is_some())
}

fn raw_height(l: &BrokenParagraph, style: TextStyle, scale: f32, mode: LineHeightMode) -> f32 {
    if mode.skips_height_floor() && layout_has_content(l) && l.height() > 0.0 {
        l.height()
    } else {
        l.height().max(style.line_px() * scale)
    }
}

/// Layout height in device px: whole lines at the style's line height (an empty text still
/// takes one line, like a browser).
pub fn layout_height(l: &BrokenParagraph, style: TextStyle, scale: f32) -> f32 {
    layout_height_with_mode(l, style, scale, LineHeightMode::Relative)
}

/// Like [`layout_height`], skipping the `style.line_px() * scale` floor on non-empty layouts
/// when `mode` is [`LineHeightMode::FontMetrics`].
pub fn layout_height_with_mode(l: &BrokenParagraph, style: TextStyle, scale: f32, mode: LineHeightMode) -> f32 {
    raw_height(l, style, scale, mode).ceil()
}

/// [`layout_height`], or with `exact` the lines' own height kept fractional, to 1/64 px as a
/// browser's layout units keep a 22.4 px line (`El::exact_lines`, every text's default).
#[doc(hidden)]
pub fn spec_height(l: &BrokenParagraph, style: TextStyle, scale: f32, exact: bool) -> f32 {
    spec_height_with_mode(l, style, scale, exact, LineHeightMode::Relative)
}

/// Like [`spec_height`], respecting `mode`'s minimum-height floor policy.
#[doc(hidden)]
pub fn spec_height_with_mode(l: &BrokenParagraph, style: TextStyle, scale: f32, exact: bool, mode: LineHeightMode) -> f32 {
    if !exact {
        return layout_height_with_mode(l, style, scale, mode);
    }
    (raw_height(l, style, scale, mode) * 64.0).round() / 64.0
}

/// Fraction of the final line occupied by ink advance, excluding hanging whitespace.
/// Width and the layout use device pixels. No shaping or allocation occurs here.
pub fn last_line_fill(l: &BrokenParagraph, width: f32) -> f32 {
    let Some(line) = l.lines().next_back() else { return 0.0 };
    let m = line.metrics();
    ((m.advance - m.hanging_advance) / width.max(1.0)).clamp(0.0, 1.0)
}

pub(crate) fn line_height_lag(m: &LineMetrics, width: f32, scale: f32, multi: bool) -> f32 {
    let cap = if multi { 0.82 } else { 0.52 };
    let fill = ((m.advance - m.hanging_advance) / width.max(1.0)).clamp(0.0, 1.0);
    let lag = m.line_height / scale * cap * (1.0 - fill);
    (lag * 64.0).round() / 64.0
}

/// Height held back while the last line fills (research/18 §7), in points.
pub fn stream_height_lag(l: &BrokenParagraph, width: f32, scale: f32) -> f32 {
    let Some(line) = l.lines().next_back() else { return 0.0 };
    line_height_lag(&line.metrics(), width, scale, l.len() > 1)
}

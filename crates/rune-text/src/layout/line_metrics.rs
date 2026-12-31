//! Heights and line fill read from a finished layout.

use crate::{BrokenParagraph, LineHeightMode, LineMetrics, TextBoxEdge, TextBoxOver, TextBoxTrim, TextBoxUnder};
use rune_core::tok::TextStyle;
use rune_text_types::engine_types::FontMetrics;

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
    if (l.text_box_trimmed || (mode.skips_height_floor() && layout_has_content(l))) && l.height() > 0.0 {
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

/// Resolves the primary font metrics and scaled font size (device px) for `line_idx`.
///
/// Prefers the logically first non-emoji run with the root style (`style_index == 0`), falling
/// back to the first non-emoji run, the first run on the line, the paragraph's first run/metrics,
/// and finally [`FontMetrics::fallback`].
fn line_primary_metrics(
    target: &BrokenParagraph,
    line_idx: usize,
    fallback_font_size_px: f32,
) -> (FontMetrics, f32) {
    let shaped = &target.shaped;
    let mut best_root: Option<(u32, usize)> = None;
    let mut best_non_emoji: Option<(u32, usize)> = None;
    let mut best_any: Option<(u32, usize)> = None;
    let keep_min = |slot: &mut Option<(u32, usize)>, byte_start: u32, ri: usize| {
        if slot.is_none_or(|(cur, _)| byte_start < cur) {
            *slot = Some((byte_start, ri));
        }
    };
    for item_idx in target.line_item_range(line_idx) {
        let item = target.items[item_idx];
        if item.is_inline_box() {
            continue;
        }
        let Some(slice) = target.glyph_slices.get(item.index as usize) else {
            continue;
        };
        let ri = slice.run_index as usize;
        let Some(run) = shaped.runs.get(ri) else {
            continue;
        };
        let is_emoji = (run.flags & crate::engine::shaped::RUN_FLAG_IS_EMOJI) != 0;
        let is_root = shaped.run_style_indices.get(ri).copied() == Some(0);
        keep_min(&mut best_any, run.byte_start, ri);
        if !is_emoji {
            keep_min(&mut best_non_emoji, run.byte_start, ri);
            if is_root {
                keep_min(&mut best_root, run.byte_start, ri);
            }
        }
    }
    let chosen = best_root
        .or(best_non_emoji)
        .or(best_any)
        .and_then(|(_, ri)| shaped.runs.get(ri))
        .or_else(|| shaped.runs.first());
    if let Some(run) = chosen {
        let fm = shaped
            .font_metrics
            .get(run.metrics_index as usize)
            .copied()
            .unwrap_or_else(|| FontMetrics::fallback(run.font_size));
        return (fm, run.font_size);
    }
    if let Some(&fm) = shaped.font_metrics.first() {
        return (fm, fallback_font_size_px);
    }
    if let Some(sm) = shaped.span_metrics.first()
        && sm.ascent > 0.0
        && sm.descent >= 0.0
    {
        return (
            FontMetrics {
                ascent: sm.ascent,
                descent: sm.descent,
                ..FontMetrics::fallback(fallback_font_size_px)
            },
            fallback_font_size_px,
        );
    }
    (FontMetrics::fallback(fallback_font_size_px), fallback_font_size_px)
}

/// Seeds `target.shaped.font_metrics` with the root style's exact scaled [`FontMetrics`] when a
/// trimmed paragraph has no shaped runs (empty text), so [`apply_text_box_trim`] uses the real
/// font's ascent, descent, cap height, and x-height instead of the `0.8` / `0.2` fallback.
/// Untrimmed empty paragraphs never call this, keeping their `font_metrics` capacity at zero.
pub(crate) fn seed_empty_trim_metrics(
    target: &mut BrokenParagraph,
    fonts: &crate::fonts::collection::FontCollection,
    families: &crate::engine::FamilyStack,
    style: TextStyle,
    font_width: crate::fonts::locale::FontWidth,
    variations: &[crate::engine::Variation],
    scale: f32,
) {
    if !target.shaped.runs.is_empty() || !target.shaped.font_metrics.is_empty() {
        return;
    }
    let attrs = crate::fonts::locale::Attributes::new(
        font_width,
        if style.italic {
            crate::fonts::locale::FontStyle::Italic
        } else {
            crate::fonts::locale::FontStyle::Normal
        },
        crate::fonts::locale::FontWeight::new(style.weight),
    );
    let Some(fm) = crate::engine::spans::resolve_face_metrics(
        fonts,
        families,
        attrs,
        variations,
        style.size * scale,
    ) else {
        return;
    };
    if let Some(shaped) = std::sync::Arc::get_mut(&mut target.shaped) {
        shaped.font_metrics.reserve_exact(1);
        shaped.font_metrics.push(fm);
    }
}

/// Maximum unrounded font-metric and in-flow inline-box reach `(over, under)` relative to
/// `line_idx`'s baseline, in device px. Returns `(0.0, 0.0)` when the line has no items.
fn line_content_edges(target: &BrokenParagraph, line_idx: usize) -> (f32, f32) {
    use crate::engine::spans::{SPAN_FLAG_VA_BOTTOM, SPAN_FLAG_VA_TOP};
    use rune_text_types::engine_types::InlineBoxKind;

    let shaped = &target.shaped;
    let mut over = 0.0f32;
    let mut under = 0.0f32;
    for item_idx in target.line_item_range(line_idx) {
        let item = target.items[item_idx];
        if item.is_inline_box() {
            let Some(sb) = shaped.inline_boxes.get(item.index as usize) else {
                continue;
            };
            if sb.inline_box.kind == InlineBoxKind::OutOfFlow {
                continue;
            }
            let box_over = sb.ascent + sb.baseline_offset;
            let box_under = (sb.inline_box.height - sb.ascent).max(sb.descent) - sb.baseline_offset;
            if box_over.is_finite() {
                over = over.max(box_over);
            }
            if box_under.is_finite() {
                under = under.max(box_under);
            }
            continue;
        }
        let Some(slice) = target.glyph_slices.get(item.index as usize) else {
            continue;
        };
        let ri = slice.run_index as usize;
        let Some(run) = shaped.runs.get(ri) else {
            continue;
        };
        let fm = shaped
            .font_metrics
            .get(run.metrics_index as usize)
            .copied()
            .unwrap_or_else(|| FontMetrics::fallback(run.font_size));
        let si = if slice.cluster_start < slice.cluster_end {
            shaped.cluster_style_index(ri, slice.cluster_start as usize)
        } else {
            shaped.run_style_indices.get(ri).copied().unwrap_or(0)
        } as usize;
        let sf = shaped.span_flags.get(si).copied().unwrap_or(0);
        let shift = if (sf & (SPAN_FLAG_VA_TOP | SPAN_FLAG_VA_BOTTOM)) != 0 {
            0.0
        } else {
            shaped.span_metrics.get(si).map_or(0.0, |m| m.baseline_offset)
        };
        let run_over = fm.ascent.max(0.0) + shift;
        let run_under = fm.descent.abs() - shift;
        if run_over.is_finite() {
            over = over.max(run_over);
        }
        if run_under.is_finite() {
            under = under.max(run_under);
        }
    }
    (over, under)
}

/// Distance (device px) below `line_idx`'s baseline for `edge` given its primary font metrics `fm`.
#[inline]
fn under_edge_px(
    target: &BrokenParagraph,
    line_idx: usize,
    fm: FontMetrics,
    edge: TextBoxUnder,
) -> f32 {
    match edge {
        TextBoxUnder::Text => fm.descent.abs(),
        TextBoxUnder::Alphabetic => 0.0,
        TextBoxUnder::Content => line_content_edges(target, line_idx).1.max(fm.descent.abs()),
    }
}

/// Height (device px) of `l` through line `last` when `max_lines` hides trailing lines and `trim`
/// trims the end edge, matching [`spec_height_with_mode`]'s rounding for `exact`. Returns `None`
/// when `trim` does not trim the end edge or `last` is out of range.
#[doc(hidden)]
pub fn trimmed_height_to_line(
    l: &BrokenParagraph,
    last: usize,
    trim: TextBoxTrim,
    edge: TextBoxEdge,
    font_size_px: f32,
    exact: bool,
) -> Option<f32> {
    let line = l.lines.get(last).filter(|_| trim.trims_end())?;
    let fm = line_primary_metrics(l, last, font_size_px).0;
    let h = (line.baseline + under_edge_px(l, last, fm, edge.under)).max(0.0);
    Some(if exact { (h * 64.0).round() / 64.0 } else { h.ceil() })
}

/// Trims (or, for tight lines, expands) space above the first line and/or below the last line of
/// `target` in place according to `trim` and `edge` (CSS `text-box-trim` / `text-box-edge`).
///
/// Shifts every line's coordinates by `-top_trim` so measured height, `first_baseline`, painting,
/// and hit testing all follow the trimmed box while glyphs extending past the trimmed edges remain
/// unclipped.
pub(crate) fn apply_text_box_trim(
    target: &mut BrokenParagraph,
    trim: TextBoxTrim,
    edge: TextBoxEdge,
    fallback_font_size_px: f32,
) {
    let n = target.lines.len();
    if trim == TextBoxTrim::None || n == 0 {
        return;
    }
    let (first_fm, first_sz) = line_primary_metrics(target, 0, fallback_font_size_px);
    let last_fm = if n == 1 {
        first_fm
    } else {
        line_primary_metrics(target, n - 1, fallback_font_size_px).0
    };
    let over_px = match edge.over {
        TextBoxOver::Text => first_fm.ascent.max(0.0),
        TextBoxOver::Cap => first_fm
            .cap_height
            .filter(|&v| v.is_finite() && v > 0.0)
            .unwrap_or(first_sz * 0.7),
        TextBoxOver::Ex => first_fm
            .x_height
            .filter(|&v| v.is_finite() && v > 0.0)
            .unwrap_or(first_fm.ascent.max(0.0) * 0.56),
        TextBoxOver::Content => line_content_edges(target, 0).0.max(first_fm.ascent.max(0.0)),
    };
    let under_px = under_edge_px(target, n - 1, last_fm, edge.under);
    let first = target.lines[0];
    let last = target.lines[n - 1];
    // Negative trims happen on tight lines whose chosen metric extends past the line box; allowing
    // them expands the outer box to the metric edge.
    let top_trim = if trim.trims_start() {
        first.baseline - over_px - first.top
    } else {
        0.0
    };
    let bottom_trim = if trim.trims_end() {
        last.bottom - (last.baseline + under_px)
    } else {
        0.0
    };
    if !top_trim.is_finite() || !bottom_trim.is_finite() || (top_trim == 0.0 && bottom_trim == 0.0) {
        return;
    }
    if top_trim != 0.0 {
        for rec in &mut target.lines {
            rec.top -= top_trim;
            rec.baseline -= top_trim;
            rec.bottom -= top_trim;
        }
        target.lines[0].top = first.top;
        for ex in &mut target.line_extras {
            ex.content_top -= top_trim;
            ex.content_bottom -= top_trim;
        }
    }
    if bottom_trim != 0.0 {
        let last_rec = &mut target.lines[n - 1];
        last_rec.bottom = (last_rec.bottom - bottom_trim).max(last_rec.top);
    }
    let total_trim = f64::from(top_trim) + f64::from(bottom_trim);
    target.height_f64 = (target.height_f64 - total_trim).max(0.0);
    target.height = (target.height - top_trim - bottom_trim).max(0.0);
    target.text_box_trimmed = true;
    target.invalidate_inline_glyphs();
}

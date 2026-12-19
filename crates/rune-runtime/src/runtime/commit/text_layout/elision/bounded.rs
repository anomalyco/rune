//! Bounded prefix and suffix slicing for `El::max_lines` clamping so multi-MB text stays
//! proportional to the visible lines rather than shaping or grapheme-segmenting the entire string.

use crate::text::BrokenParagraph;
use super::super::{FIT_SLACK, Rc, TextSpec, TextSystem};
use super::{Elision, cut_bounds, last_line_width, spec_elide_keys, spec_middle_options};

#[cfg(any(test, feature = "test-helpers"))]
rune_core::tls::thread_local! {
    static CLAMP_MAX_LAYOUT_BYTES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static CLAMP_MAX_CUT_BOUNDS_BYTES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Resets per-thread bounded-clamping probe counters for unit tests.
#[cfg(any(test, feature = "test-helpers"))]
#[doc(hidden)] pub fn reset_clamp_probe_stats() {
    CLAMP_MAX_LAYOUT_BYTES.with(|c| c.set(0));
    CLAMP_MAX_CUT_BOUNDS_BYTES.with(|c| c.set(0));
}

/// Returns `(max_layout_bytes, max_cut_bounds_bytes)` observed since the last reset.
#[cfg(any(test, feature = "test-helpers"))]
#[doc(hidden)] pub fn clamp_probe_stats() -> (usize, usize) {
    (
        CLAMP_MAX_LAYOUT_BYTES.with(|c| c.get()),
        CLAMP_MAX_CUT_BOUNDS_BYTES.with(|c| c.get()),
    )
}

#[cfg(any(test, feature = "test-helpers"))]
#[inline]
#[doc(hidden)] pub fn record_clamp_layout_bytes(len: usize) {
    CLAMP_MAX_LAYOUT_BYTES.with(|c| {
        if len > c.get() {
            c.set(len);
        }
    });
}

#[cfg(not(any(test, feature = "test-helpers")))]
#[inline]
#[doc(hidden)] pub fn record_clamp_layout_bytes(_len: usize) {}

#[cfg(any(test, feature = "test-helpers"))]
#[inline]
#[doc(hidden)] pub fn record_cut_bounds_bytes(len: usize) {
    CLAMP_MAX_CUT_BOUNDS_BYTES.with(|c| {
        if len > c.get() {
            c.set(len);
        }
    });
}

#[cfg(not(any(test, feature = "test-helpers")))]
#[inline]
#[doc(hidden)] pub fn record_cut_bounds_bytes(_len: usize) {}

/// Conservative initial byte budget for `lines` visible lines at device-pixel width `max_w`.
/// Small strings (`content.len() <= budget`) bypass prefix slicing completely.
#[doc(hidden)] pub fn initial_byte_budget(
    spec: &TextSpec,
    scale: f32,
    max_w: f32,
    lines: usize,
) -> usize {
    let font_px = (spec.style.size * scale).max(1.0);
    let min_adv = (font_px * 0.25).max(1.0);
    let per_line = ((max_w.max(font_px) / min_adv).ceil() as usize).max(32);
    per_line
        .saturating_mul(lines.saturating_add(2))
        .saturating_mul(2)
        .max(256)
}

#[inline]
#[doc(hidden)] pub fn overflow_margin(spec: &TextSpec, scale: f32) -> f32 {
    (spec.style.size * scale).max(1.0) * 2.0 + 16.0
}

#[inline]
#[doc(hidden)] pub fn ellipsis_margin(
    spec: &TextSpec,
    scale: f32,
    ellipsis: &str,
) -> f32 {
    let font_px = (spec.style.size * scale).max(1.0);
    font_px * (ellipsis.chars().count().max(1) as f32 + 2.0) + 16.0
}

#[inline]
fn hard_break_len_at(bytes: &[u8], i: usize) -> usize {
    match bytes[i] {
        b'\n' | 0x0B | 0x0C => 1,
        b'\r' => if bytes.get(i + 1) == Some(&b'\n') { 2 } else { 1 },
        0xC2 if bytes.get(i + 1) == Some(&0x85) => 2,
        0xE2 if bytes.get(i + 1) == Some(&0x80)
            && matches!(bytes.get(i + 2), Some(0xA8 | 0xA9)) => 3,
        _ => 0,
    }
}

/// First extended grapheme cluster boundary in `s` at or after `at`.
#[doc(hidden)] pub fn ceil_grapheme_boundary(s: &str, at: usize) -> usize {
    rune_text::segmenter::ceil_grapheme_boundary(s, at)
}

/// Last extended grapheme cluster boundary in `s` at or before `at`.
#[doc(hidden)] pub fn floor_grapheme_boundary(s: &str, at: usize) -> usize {
    rune_text::segmenter::floor_grapheme_boundary(s, at)
}

/// If `content[..limit]` contains `lines` hard line breaks before the end of `content`, returns
/// the byte offset one grapheme cluster past the `lines`-th hard break so the prefix is guaranteed
/// to contain all `lines` leading paragraphs plus the start of paragraph `lines + 1`.
#[doc(hidden)] pub fn hard_break_prefix_end(
    content: &str,
    lines: usize,
    limit: usize,
) -> Option<usize> {
    if lines == 0 {
        return None;
    }
    let bytes = content.as_bytes();
    let scan_end = limit.min(bytes.len());
    let mut i = 0usize;
    let mut breaks = 0usize;
    while i < scan_end {
        let blen = hard_break_len_at(bytes, i);
        if blen > 0 {
            i += blen;
            breaks += 1;
            if breaks == lines {
                return (i < bytes.len()).then(|| ceil_grapheme_boundary(content, i + 1));
            }
        } else {
            i += 1;
        }
    }
    None
}

/// Scans backwards from the end of `content` down to `floor` looking for `lines + 1` hard line
/// breaks after non-whitespace text, returning the byte offset immediately after the earliest of
/// those breaks when it lies strictly after `floor`.
#[doc(hidden)] pub fn hard_break_suffix_start(
    content: &str,
    lines: usize,
    floor: usize,
) -> Option<usize> {
    if lines == 0 {
        return None;
    }
    let bytes = content.as_bytes();
    let floor = floor.min(bytes.len());
    let mut i = bytes.len();
    let mut breaks = 0usize;
    let mut saw_non_blank = false;
    while i > floor {
        let b = bytes[i - 1];
        let blen = match b {
            b'\n' => if i >= 2 && bytes[i - 2] == b'\r' { 2 } else { 1 },
            b'\r' | 0x0B | 0x0C => 1,
            0x85 if i >= 2 && bytes[i - 2] == 0xC2 => 2,
            0xA8 | 0xA9 if i >= 3 && bytes[i - 3] == 0xE2 && bytes[i - 2] == 0x80 => 3,
            _ => 0,
        };
        if blen > 0 {
            let after = i;
            i -= blen;
            if saw_non_blank {
                breaks += 1;
                if breaks > lines {
                    return (after > floor).then_some(after);
                }
            }
        } else {
            if !matches!(b, b' ' | b'\t') {
                saw_non_blank = true;
            }
            i -= 1;
        }
    }
    None
}

/// Snaps a prefix cut offset forward to an extended grapheme boundary outside any straddling
/// pill, span box, or no-wrap range.
#[doc(hidden)] pub fn snap_prefix_end(
    content: &str,
    pos: usize,
    spec: &TextSpec,
) -> usize {
    let len = content.len();
    let mut pos = ceil_grapheme_boundary(content, pos.min(len));
    if pos >= len {
        return len;
    }
    let mut changed = true;
    while changed && pos < len {
        changed = false;
        for p in &spec.cold.pills {
            let (s, e) = (p.start as usize, (p.end as usize).min(len));
            if s < pos && pos < e {
                pos = ceil_grapheme_boundary(content, e);
                changed = true;
            }
        }
        for b in &spec.cold.span_boxes {
            let (s, e) = (b.start as usize, (b.end as usize).min(len));
            if s < pos && pos < e {
                pos = ceil_grapheme_boundary(content, e);
                changed = true;
            }
        }
        for &(a, b) in &spec.cold.no_wrap_ranges {
            let (s, e) = (a as usize, (b as usize).min(len));
            if s < pos && pos < e {
                pos = ceil_grapheme_boundary(content, e);
                changed = true;
            }
        }
    }
    pos.min(len)
}

/// Snaps a suffix cut offset backward to an extended grapheme boundary outside any straddling
/// pill, span box, or no-wrap range.
#[doc(hidden)] pub fn snap_suffix_start(
    content: &str,
    pos: usize,
    spec: &TextSpec,
) -> usize {
    let len = content.len();
    let mut pos = floor_grapheme_boundary(content, pos.min(len));
    if pos == 0 {
        return 0;
    }
    let mut changed = true;
    while changed && pos > 0 {
        changed = false;
        for p in &spec.cold.pills {
            let (s, e) = (p.start as usize, (p.end as usize).min(len));
            if s < pos && pos < e {
                pos = floor_grapheme_boundary(content, s);
                changed = true;
            }
        }
        for b in &spec.cold.span_boxes {
            let (s, e) = (b.start as usize, (b.end as usize).min(len));
            if s < pos && pos < e {
                pos = floor_grapheme_boundary(content, s);
                changed = true;
            }
        }
        for &(a, b) in &spec.cold.no_wrap_ranges {
            let (s, e) = (a as usize, (b as usize).min(len));
            if s < pos && pos < e {
                pos = floor_grapheme_boundary(content, s);
                changed = true;
            }
        }
    }
    pos
}

/// Finds the byte offset of the last `tail_g` grapheme clusters (treating pills as indivisible)
/// using a bounded suffix window that grows only if needed. Returns `None` when `tail_g` is at
/// least the total grapheme count of `content`.
#[doc(hidden)] pub fn find_tail_grapheme_offset(
    content: &str,
    tail_g: usize,
    spec: &TextSpec,
    pills: &[crate::text::PillChip],
) -> Option<usize> {
    let mut budget = tail_g.saturating_mul(6).max(128);
    loop {
        let win_start = if budget >= content.len() {
            0
        } else {
            snap_suffix_start(content, content.len() - budget, spec)
        };
        let bounds = cut_bounds(content, win_start, content.len(), pills);
        let n = bounds.len() - 1;
        if n > tail_g {
            return Some(bounds[n - tail_g]);
        }
        if win_start == 0 {
            return None;
        }
        budget = budget.max(content.len() - win_start).saturating_mul(2);
    }
}

/// Result of resolving the trailing anchor for a clamped middle truncation.
#[derive(Clone, Copy)]
pub(crate) enum ClampTail {
    /// No fixed tail anchor (use balanced middle or head clamping).
    None,
    /// Explicit `tail_graphemes` covers the whole string; fall back to end clamping.
    EndFallback,
    /// Preserve `&content[tail_b..]` intact as the trailing suffix.
    At(usize),
}

/// Scans backwards for the last single-scalar separator cluster strictly before the final
/// non-separator character (and not inside a pill), returning its UTF-8 byte offset.
pub(crate) fn find_last_separator_tail_offset(
    content: &str,
    seps: &str,
    pills: &[crate::text::PillChip],
) -> Option<usize> {
    if seps.is_empty() {
        return None;
    }
    let (last_non_sep, _) = content.char_indices().rev().find(|&(_, c)| !seps.contains(c))?;
    if last_non_sep <= 1 {
        return None;
    }
    for (sep_b, c) in content[..last_non_sep].char_indices().rev() {
        if sep_b == 0 {
            break;
        }
        if !seps.contains(c) {
            continue;
        }
        let sep_end = sep_b + c.len_utf8();
        if floor_grapheme_boundary(content, sep_b) == sep_b
            && rune_text::segmenter::grapheme_indices(&content[sep_b..])
                .next()
                .is_some_and(|(_, g)| g.len() == c.len_utf8())
            && !super::has_pill_overlap(pills, sep_b, sep_end)
        {
            return Some(sep_b);
        }
    }
    None
}

/// Resolves the trailing byte offset for [`super::fitting::clamped_with_limit`] and its custom
/// measurer counterpart.
pub(crate) fn resolve_clamp_tail(
    content: &str,
    spec: &TextSpec,
    pills: &[crate::text::PillChip],
    mt: Option<&crate::text::MiddleTruncateOptions>,
) -> ClampTail {
    let Some(mt) = mt else {
        return ClampTail::None;
    };
    if let Some(tail_g) = mt.base.tail_graphemes {
        match find_tail_grapheme_offset(content, tail_g, spec, pills) {
            Some(b) => ClampTail::At(b),
            None => ClampTail::EndFallback,
        }
    } else {
        match find_last_separator_tail_offset(content, mt.separators_str(), pills) {
            Some(b) => ClampTail::At(b),
            None => ClampTail::None,
        }
    }
}

/// Whether `prefix` and `tail` join into an ASCII alphanumeric/underscore run with zero UAX #14
/// soft-break opportunities when `wrap_anywhere` is disabled.
#[doc(hidden)] pub fn is_unbreakable_tail(
    prefix: &str,
    tail: &str,
    wrap_anywhere: bool,
) -> bool {
    if wrap_anywhere || prefix.is_empty() || tail.is_empty() {
        return false;
    }
    let last = prefix.as_bytes()[prefix.len() - 1];
    if !(last.is_ascii_alphanumeric() || last == b'_') {
        return false;
    }
    tail.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

/// Content advance (`indent + advance - hanging_advance`) of the widest line in `l`.
#[doc(hidden)] pub fn max_line_content_width(l: &BrokenParagraph) -> f32 {
    l.lines()
        .map(|line| {
            let m = line.metrics();
            m.indent + m.advance - m.hanging_advance
        })
        .fold(0.0f32, f32::max)
}

fn line_width_at(l: &BrokenParagraph, idx: usize) -> f32 {
    l.get(idx).map_or(0.0, |line| {
        let m = line.metrics();
        m.inline_min_coord + m.indent + m.advance - m.hanging_advance
    })
}

fn line_overflows_fit(l: &BrokenParagraph, idx: usize, max_w: f32, margin: f32) -> bool {
    l.get(idx).is_some_and(|line| {
        let m = line.metrics();
        let room = (m.inline_max_coord - m.inline_min_coord).min(max_w);
        m.indent + m.advance - m.hanging_advance > room + margin
    })
}

#[allow(clippy::too_many_arguments)]
fn probe_sufficient(
    l: &BrokenParagraph,
    content: &str,
    prefix_end: usize,
    lines: usize,
    max_w: f32,
    margin: f32,
    end_mode: bool,
    hit_hard_break: bool,
    wrap_anywhere: bool,
) -> bool {
    if end_mode {
        if l.len() >= lines.saturating_add(2) {
            return true;
        }
        if hit_hard_break && l.len() > lines {
            return true;
        }
        if l.len() == lines + 1 && line_width_at(l, lines) > max_w + margin {
            return true;
        }
        if l.len() == lines && last_line_width(l, lines) > max_w + margin {
            return true;
        }
        if l.len() < lines
            && last_line_width(l, l.len()) > max_w + margin
            && is_unbreakable_tail(&content[..prefix_end], &content[prefix_end..], wrap_anywhere)
        {
            return true;
        }
        false
    } else {
        if l.len() > lines {
            return true;
        }
        if l.len() == lines && line_overflows_fit(l, lines - 1, max_w, margin) {
            return true;
        }
        if !l.is_empty()
            && l.len() < lines
            && line_overflows_fit(l, l.len() - 1, max_w, margin)
            && is_unbreakable_tail(&content[..prefix_end], &content[prefix_end..], wrap_anywhere)
        {
            return true;
        }
        false
    }
}

#[allow(clippy::too_many_arguments)]
fn layout_prefix(
    text: &mut TextSystem,
    spec: &TextSpec,
    content: &str,
    prefix_end: usize,
    scale: f32,
    wrap: Option<f32>,
    align: crate::text::Alignment,
    live: bool,
) -> Rc<BrokenParagraph> {
    record_clamp_layout_bytes(prefix_end);
    let mut input = spec.as_text_input_with(None, scale);
    input.content = content;
    if prefix_end >= content.len() {
        return if live {
            text.layout_live_spec(&input, scale, wrap, align)
        } else {
            text.layout_for_spec(&input, scale, wrap, align)
        };
    }
    let prefix = &content[..prefix_end];
    if spec.dir() == crate::el::TextDir::Auto && crate::Direction::of(prefix).is_none()
        && let Some(d) = crate::Direction::of(content)
    {
        let flow = if d.is_rtl() { crate::el::Flow::Rtl } else { crate::el::Flow::Ltr };
        input.dir = crate::el::TextDir::Fixed(flow);
    }
    let no_rich = input.spans.is_empty()
        && input.pills.is_empty()
        && input.span_boxes.is_empty()
        && input.inline_boxes.is_empty()
        && input.no_wrap_ranges.is_empty()
        && input.span_styles.is_empty();
    if no_rich {
        return if live {
            text.layout_cut_live_rich(&input, prefix, &[], &[], &[], &[], &[], &[], scale, wrap, align)
        } else {
            text.layout_cut_rich(&input, prefix, &[], &[], &[], &[], &[], &[], scale, wrap, align, !spec.redacted)
        };
    }
    let cut = Elision::new(prefix_end, content.len(), 0);
    let mut spans = Vec::new();
    if !input.spans.is_empty() {
        spans.extend(input.spans.iter().filter_map(|sp| {
            let (s, e) = cut.mark(sp.start as usize, sp.end as usize, false);
            (s < e).then(|| crate::text::Span { start: s as u32, end: e as u32, ..sp.clone() })
        }));
    }
    let mut pills = Vec::new();
    cut.pills_into(input.pills, &mut pills);
    let mut span_boxes = Vec::new();
    cut.span_boxes_into(input.span_boxes, &mut span_boxes);
    let mut inline_boxes = Vec::new();
    cut.inline_boxes_into(input.inline_boxes, content.len(), &mut inline_boxes);
    let mut no_wrap_ranges = Vec::new();
    cut.no_wrap_ranges_into(input.no_wrap_ranges, &mut no_wrap_ranges);
    let mut span_styles = Vec::new();
    cut.span_styles_into(input.span_styles, &mut span_styles);
    if live {
        text.layout_cut_live_rich(
            &input,
            prefix,
            &spans,
            &pills,
            &span_boxes,
            &inline_boxes,
            &no_wrap_ranges,
            &span_styles,
            scale,
            wrap,
            align,
        )
    } else {
        text.layout_cut_rich(
            &input,
            prefix,
            &spans,
            &pills,
            &span_boxes,
            &inline_boxes,
            &no_wrap_ranges,
            &span_styles,
            scale,
            wrap,
            align,
            !spec.redacted,
        )
    }
}

#[allow(clippy::too_many_arguments)]
fn layout_clamped_probe(
    text: &mut TextSystem,
    spec: &TextSpec,
    content: &str,
    scale: f32,
    max_w: Option<f32>,
    wrap: Option<f32>,
    align: crate::text::Alignment,
    live: bool,
) -> (Rc<BrokenParagraph>, usize) {
    let lines = spec.max_lines as usize;
    if lines == 0 || content.is_empty() {
        return (layout_prefix(text, spec, content, content.len(), scale, wrap, align, live), content.len());
    }
    let mt = spec_middle_options(spec);
    let end_mode = spec.elide() == crate::el::Elide::End || mt.and_then(|m| m.base.tail_graphemes) == Some(0);
    let Some(mw) = max_w else {
        const MAX_CONTENT_THRESHOLD: usize = 4096;
        if content.len() <= MAX_CONTENT_THRESHOLD {
            return (layout_prefix(text, spec, content, content.len(), scale, wrap, align, live), content.len());
        }
        let mut budget = MAX_CONTENT_THRESHOLD;
        let wide_cap = 16_384.0 * scale.max(1.0);
        loop {
            let raw_end = if end_mode {
                hard_break_prefix_end(content, lines, budget.min(content.len()))
                    .unwrap_or_else(|| budget.min(content.len()))
            } else {
                budget.min(content.len())
            };
            let end = snap_prefix_end(content, raw_end, spec);
            let l = layout_prefix(text, spec, content, end, scale, wrap, align, live);
            if end >= content.len() || l.len() > lines || l.full_width() > wide_cap {
                return (l, end);
            }
            budget = budget.max(end).saturating_mul(2);
        }
    };
    let mut budget = initial_byte_budget(spec, scale, mw, lines);
    if content.len() <= budget {
        return (layout_prefix(text, spec, content, content.len(), scale, wrap, align, live), content.len());
    }
    let margin = overflow_margin(spec, scale);
    loop {
        let (raw_end, hit_hard_break) = match hard_break_prefix_end(content, lines, budget.min(content.len())) {
            Some(hb) => (hb, true),
            None => (budget.min(content.len()), false),
        };
        let end = snap_prefix_end(content, raw_end, spec);
        let l = layout_prefix(text, spec, content, end, scale, wrap, align, live);
        if end >= content.len()
            || probe_sufficient(&l, content, end, lines, mw, margin, end_mode, hit_hard_break, spec.wrap_anywhere())
        {
            return (l, end);
        }
        budget = budget.max(end).saturating_mul(2);
    }
}

/// Bounded layout for Taffy leaf measurement of a `max_lines > 0` wrapped Parley text leaf.
#[doc(hidden)] pub fn layout_clamped_for_measure(
    text: &mut TextSystem,
    spec: &TextSpec,
    content: &str,
    scale: f32,
    w: Option<f32>,
    live: bool,
) -> Rc<BrokenParagraph> {
    let max_w = w.map(|w| w * scale);
    let wrap = max_w.map(|mw| mw + FIT_SLACK);
    layout_clamped_probe(text, spec, content, scale, max_w, wrap, crate::text::Alignment::Start, live).0
}

/// Bounded layout for Taffy leaf measurement of a `max_lines > 0` multi-column text leaf.
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn layout_clamped_columns_for_measure(
    text: &mut TextSystem,
    spec: &TextSpec,
    cols: crate::text::TextColumns,
    scale: f32,
    break_w: Option<f32>,
    track_w: Option<f32>,
    col_h: Option<f32>,
) -> Rc<crate::text::ColumnLayout> {
    let col_w_px = crate::text::ColumnLayout::column_width_for(break_w, cols, scale);
    let col_w_unslacked = crate::text::ColumnLayout::column_width_for(track_w, cols, scale);
    let layout = layout_clamped_probe(
        text,
        spec,
        spec.content_str(),
        scale,
        col_w_unslacked,
        col_w_px,
        crate::text::Alignment::Start,
        false,
    )
    .0;
    Rc::new(crate::text::ColumnLayout::build_clamped(
        layout,
        cols,
        scale,
        track_w,
        col_h,
        spec.max_lines as usize,
    ))
}

/// Bounded final layout and clamping for a `max_lines > 0` wrapped Parley text leaf, consulting
/// the elision cache before shaping any prefix.
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn layout_clamped_final(
    text: &mut TextSystem,
    spec: &TextSpec,
    content: &str,
    scale: f32,
    max_w: f32,
    wrap_w: Option<f32>,
    align: crate::text::Alignment,
    live: bool,
) -> (Rc<BrokenParagraph>, Option<Elision>) {
    let lines = spec.max_lines as usize;
    let mt = spec_middle_options(spec);
    let ellipsis_len = mt.map_or(Elision::ELLIPSIS.len(), |m| m.ellipsis_str().len());
    let keys = (!live)
        .then(|| spec_elide_keys(spec, content, scale, 1 + spec.elide() as u8, lines, max_w, align))
        .flatten();
    if let Some((_, key)) = keys
        && let Some(hit) = text.get_elision(key)
    {
        return (hit.layout, Some(Elision::new(hit.head, hit.tail, ellipsis_len)));
    }
    let (layout, probe_end) = layout_clamped_probe(
        text,
        spec,
        content,
        scale,
        Some(max_w),
        wrap_w,
        align,
        live,
    );
    if let Some((cut, e)) =
        super::fitting::clamped_with_limit(text, spec, content, scale, max_w, &layout, probe_end)
    {
        (cut, Some(e))
    } else {
        (layout, None)
    }
}

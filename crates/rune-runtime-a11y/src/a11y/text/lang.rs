//! Per-span content language splitting and `Role::TextRun` emission for the accessibility tree.

#![cfg_attr(not(feature = "text-edit"), allow(dead_code, unused_imports))]

use rune_a11y::{Action as Ak, Node as AkNode, NodeId as AkId, Rect as AkRect, Role, TextDirection};

use super::runs::{Line, strip_trailing_break};
use super::{LocalLines, spoken_slice_with};
use crate::a11y::tree::{Walk, line_id, link_id, round};
use crate::el::TextSpec;
use crate::runtime::semantic::SemanticView;
use crate::text::{Language, SpanStyle};

/// Whether any [`SpanStyle`] carries a non-empty content language override.
#[inline]
#[doc(hidden)] pub fn has_span_lang(span_styles: &[SpanStyle]) -> bool {
    span_styles.iter().any(|s| s.start() < s.end() && s.span_lang().is_some())
}

#[doc(hidden)] pub use crate::el::{flatten_lang_ranges, flatten_mark_ranges, has_marked_highlight};

/// Hashes non-empty semantic `mark` highlight ranges into `h` for a11y cache invalidation.
#[inline]
pub(crate) fn hash_marked_highlights(highlights: &[crate::text::TextHighlight], h: &mut impl std::hash::Hasher) {
    use std::hash::Hash as _;
    for hl in highlights {
        if hl.mark && hl.start < hl.end {
            (hl.start, hl.end).hash(h);
        }
    }
}

/// Returns sorted, disjoint `(start, end, link_index)` byte ranges for default inline `Role::Link`
/// spans whose spoken text comes from the text run itself (`label.is_none()`, `role` is `"link"`
/// or empty, and `a11y_replacements` is empty). Links with explicit labels (such as spoiler chips)
/// stay unsplit so their override label is preserved intact.
#[doc(hidden)] pub fn flatten_wrappable_links(spec: &TextSpec) -> Vec<(usize, usize, usize)> {
    if spec.cold.links.is_empty() || !spec.cold.a11y_replacements.is_empty() {
        return Vec::new();
    }
    let mut raw: Vec<(usize, usize, usize)> = spec
        .cold
        .links
        .iter()
        .enumerate()
        .filter_map(|(k, l)| {
            let (s, e) = (l.start as usize, l.end as usize);
            (s < e && l.label.is_none() && (l.role == "link" || l.role.is_empty()))
                .then_some((s, e, k))
        })
        .collect();
    rune_core::sort::small_sort_unstable_by(&mut raw, |a, b| a < b);
    let mut out = Vec::with_capacity(raw.len());
    for (s, e, k) in raw {
        if out.last().is_none_or(|&(_, prev_e, _)| s >= prev_e) {
            out.push((s, e, k));
        }
    }
    out
}

#[inline]
fn index_for_span<K>(ranges: &[(usize, usize, K)], start: usize, end: usize) -> Option<usize> {
    if start >= end {
        return None;
    }
    let idx = ranges.partition_point(|(_, b, _)| *b <= start);
    ranges.get(idx).and_then(|(a, _, _)| (*a < end).then_some(idx))
}

trait RangeKeys {
    fn range_count(&self) -> usize;
    fn index_for_span(&self, start: usize, end: usize) -> Option<usize>;
    fn same_key(&self, a: usize, b: usize) -> bool;
    fn apply(&self, line: &mut Line, idx: Option<usize>);
}

const _: Option<&dyn RangeKeys> = None;

struct SliceRangeKeys<'a, K, F> {
    ranges: &'a [(usize, usize, K)],
    set_key: &'a F,
}

impl<K: Copy + Eq, F: Fn(&mut Line, Option<K>)> RangeKeys for SliceRangeKeys<'_, K, F> {
    fn range_count(&self) -> usize {
        self.ranges.len()
    }

    fn index_for_span(&self, start: usize, end: usize) -> Option<usize> {
        index_for_span(self.ranges, start, end)
    }

    fn same_key(&self, a: usize, b: usize) -> bool {
        self.ranges[a].2 == self.ranges[b].2
    }

    fn apply(&self, line: &mut Line, idx: Option<usize>) {
        (self.set_key)(line, idx.map(|i| self.ranges[i].2));
    }
}

struct RangeSeg {
    c_start: usize,
    c_end: usize,
    b_start: usize,
    b_end: usize,
    sp_start: usize,
    sp_end: usize,
    range_idx: Option<usize>,
}

/// Splits laid-out accessibility [`Line`] runs on [`SpanStyle::span_lang`] boundaries.
#[doc(hidden)] pub fn split_lines_for_lang(
    content: Option<&str>,
    lines: Vec<Line>,
    span_styles: &[SpanStyle],
    max_runs: usize,
    rtl_from_right: bool,
) -> Vec<Line> {
    let ranges = flatten_lang_ranges(span_styles);
    split_lines_for_lang_ranges(content, lines, &ranges, max_runs, rtl_from_right)
}

/// Splits laid-out accessibility [`Line`] runs on pre-flattened, disjoint
/// `(start, end, Language)` ranges while staying within `max_runs`.
#[doc(hidden)] pub fn split_lines_for_lang_ranges(
    content: Option<&str>,
    lines: Vec<Line>,
    ranges: &[(usize, usize, Language)],
    max_runs: usize,
    rtl_from_right: bool,
) -> Vec<Line> {
    let set_key = |l: &mut Line, lang: Option<Language>| l.lang = lang;
    let keys = SliceRangeKeys { ranges, set_key: &set_key };
    split_lines_by_ranges(content, lines, &keys, max_runs, rtl_from_right)
}

/// Splits laid-out accessibility [`Line`] runs on marked [`TextHighlight`](crate::text::TextHighlight)
/// boundaries while staying within `max_runs`.
#[doc(hidden)] pub fn split_lines_for_marks(
    content: Option<&str>,
    lines: Vec<Line>,
    highlights: &[crate::text::TextHighlight],
    max_runs: usize,
    rtl_from_right: bool,
) -> Vec<Line> {
    let ranges = flatten_mark_ranges(highlights);
    split_lines_for_mark_ranges(content, lines, &ranges, max_runs, rtl_from_right)
}

/// Splits laid-out accessibility [`Line`] runs on pre-flattened, disjoint `(start, end)` mark
/// ranges while staying within `max_runs`.
#[doc(hidden)] pub fn split_lines_for_mark_ranges(
    content: Option<&str>,
    lines: Vec<Line>,
    ranges: &[(usize, usize)],
    max_runs: usize,
    rtl_from_right: bool,
) -> Vec<Line> {
    if ranges.is_empty() {
        return lines;
    }
    let keyed: Vec<(usize, usize, ())> = ranges.iter().map(|&(a, b)| (a, b, ())).collect();
    let set_key = |l: &mut Line, m: Option<()>| l.highlighted = m.is_some();
    let keys = SliceRangeKeys { ranges: &keyed, set_key: &set_key };
    split_lines_by_ranges(content, lines, &keys, max_runs, rtl_from_right)
}

/// Applies both `span_lang` and semantic `mark` highlight splits for a non-secure `spec`.
pub(super) fn split_lines_for_spec_attrs(
    content: Option<&str>,
    mut lines: Vec<Line>,
    spec: &TextSpec,
    max_runs: usize,
) -> Vec<Line> {
    if has_span_lang(&spec.cold.span_styles) {
        lines = split_lines_for_lang(content, lines, &spec.cold.span_styles, max_runs, true);
    }
    if !spec.redacted && has_marked_highlight(&spec.cold.highlights) {
        lines = split_lines_for_marks(content, lines, &spec.cold.highlights, max_runs, true);
    }
    lines
}

/// Splits laid-out accessibility [`Line`] runs on pre-flattened, disjoint
/// `(start, end, link_index)` ranges so inline link text can live inside its `Role::Link` node
/// while preserving `line.lang`, `continues_line`, glyph offsets, and `max_runs`.
#[doc(hidden)] pub fn split_lines_for_link_ranges(
    content: Option<&str>,
    lines: Vec<Line>,
    ranges: &[(usize, usize, usize)],
    max_runs: usize,
    rtl_from_right: bool,
) -> Vec<Line> {
    let set_key = |_: &mut Line, _: Option<usize>| {};
    let keys = SliceRangeKeys { ranges, set_key: &set_key };
    split_lines_by_ranges(content, lines, &keys, max_runs, rtl_from_right)
}

#[inline(never)]
fn split_lines_by_ranges(
    content: Option<&str>,
    lines: Vec<Line>,
    keys: &dyn RangeKeys,
    max_runs: usize,
    rtl_from_right: bool,
) -> Vec<Line> {
    let range_count = keys.range_count();
    if range_count == 0
        || lines.is_empty()
        || !lines
            .iter()
            .any(|l| !l.lengths.is_empty() && keys.index_for_span(l.range.start, l.range.end).is_some())
    {
        return lines;
    }
    let total = lines.len();
    let mut out = Vec::with_capacity((total + range_count * 2).min(max_runs));
    let mut segments: Vec<RangeSeg> = Vec::new();
    for (line_idx, mut line) in lines.into_iter().enumerate() {
        let remaining = total - line_idx - 1;
        if line.lengths.is_empty() || keys.index_for_span(line.range.start, line.range.end).is_none() {
            out.push(line);
            continue;
        }
        segments.clear();
        let n = line.lengths.len();
        let mut raw_at = line.range.start;
        let mut sp_at = 0usize;
        let mut c = 0usize;
        while c < n {
            let (g_end, b0, b1, s0, s1) = match &line.raw_offsets {
                Some(raw) => {
                    // Replacement groups (`inline_image` / `a11y_replace`) repeat one starting raw
                    // byte offset for every spoken character; resolve ownership once over the full
                    // group span so leading characters are not treated as empty ranges.
                    let b0 = raw[c];
                    let mut g_end = c + 1;
                    let mut sp_len = usize::from(line.lengths[c]);
                    while g_end < n && raw[g_end] == b0 {
                        sp_len += usize::from(line.lengths[g_end]);
                        g_end += 1;
                    }
                    let b1 = raw[g_end];
                    let s0 = sp_at;
                    let s1 = sp_at + sp_len;
                    sp_at = s1;
                    (g_end, b0, b1, s0, s1)
                }
                None => {
                    let len_usize = usize::from(line.lengths[c]);
                    let s = raw_at;
                    let e = raw_at + len_usize;
                    raw_at = e;
                    let s0 = sp_at;
                    let s1 = sp_at + len_usize;
                    sp_at = s1;
                    (c + 1, s, e, s0, s1)
                }
            };
            let range_idx = keys.index_for_span(b0, b1);
            if let Some(last) = segments.last_mut().filter(|seg| {
                seg.range_idx == range_idx
                    || matches!((seg.range_idx, range_idx), (Some(a), Some(b)) if keys.same_key(a, b))
            }) {
                last.c_end = g_end;
                last.b_end = b1;
                last.sp_end = s1;
            } else {
                segments.push(RangeSeg {
                    c_start: c,
                    c_end: g_end,
                    b_start: b0,
                    b_end: b1,
                    sp_start: s0,
                    sp_end: s1,
                    range_idx,
                });
            }
            c = g_end;
        }
        if segments.len() <= 1 {
            if let Some(seg) = segments.first() {
                keys.apply(&mut line, seg.range_idx);
            }
            out.push(line);
            continue;
        }
        let budget = max_runs.saturating_sub(out.len() + remaining);
        if segments.len() > budget {
            out.push(line);
            continue;
        }
        for (seg_idx, seg) in segments.iter().enumerate() {
            let (mut min_p, mut max_p) = (f32::INFINITY, f32::NEG_INFINITY);
            for (&p, &raw_w) in line.positions[seg.c_start..seg.c_end]
                .iter()
                .zip(&line.widths[seg.c_start..seg.c_end])
            {
                let w = raw_w.max(0.0);
                min_p = min_p.min(p);
                max_p = max_p.max(p + w);
            }
            if !min_p.is_finite() {
                min_p = 0.0;
                max_p = 0.0;
            }
            let seg_w = (max_p - min_p).max(0.0);
            let seg_x0 = if rtl_from_right && line.rtl {
                line.rect[0] + line.rect[2] - max_p
            } else {
                line.rect[0] + min_p
            };
            let seg_rect = [seg_x0, line.rect[1], seg_w, line.rect[3]];
            let seg_lengths = line.lengths[seg.c_start..seg.c_end].to_vec();
            let seg_positions: Vec<f32> = line.positions[seg.c_start..seg.c_end]
                .iter()
                .map(|&p| (p - min_p).max(0.0))
                .collect();
            let seg_widths = line.widths[seg.c_start..seg.c_end].to_vec();
            let (seg_text, seg_raw_offsets) = match (&line.text, &line.raw_offsets) {
                (Some(txt), Some(raw)) => (
                    Some(txt[seg.sp_start..seg.sp_end].to_owned()),
                    Some(raw[seg.c_start..=seg.c_end].to_vec()),
                ),
                _ => (None, None),
            };
            let is_first_overall = out.is_empty();
            let seg_word_starts = if let Some(content) = content {
                if seg.c_end <= 256 {
                    line.word_starts
                        .iter()
                        .copied()
                        .filter(|&ws| {
                            let wi = usize::from(ws);
                            wi >= seg.c_start && wi < seg.c_end
                        })
                        .map(|ws| (usize::from(ws) - seg.c_start) as u8)
                        .filter(|&ws| !(is_first_overall && ws == 0))
                        .collect()
                } else {
                    let slice_str = seg_text
                        .as_deref()
                        .unwrap_or_else(|| content.get(seg.b_start..seg.b_end).unwrap_or_default());
                    let (vis_text, vis_lengths) = strip_trailing_break(slice_str, &seg_lengths);
                    let mut ws = rune_text::segmenter::word_starts_for_lengths(vis_text, vis_lengths);
                    if !is_first_overall
                        && super::runs::first_segment_is_word(vis_text)
                        && ws.first() != Some(&0)
                    {
                        ws.insert(0, 0);
                    }
                    ws
                }
            } else {
                Vec::new()
            };
            let mut seg_line = Line {
                range: seg.b_start..seg.b_end,
                text: seg_text,
                raw_offsets: seg_raw_offsets,
                rect: seg_rect,
                lengths: seg_lengths,
                positions: seg_positions,
                widths: seg_widths,
                word_starts: seg_word_starts,
                rtl: line.rtl,
                continues_line: seg_idx > 0 || line.continues_line,
                spelling_error: line.spelling_error,
                highlighted: line.highlighted,
                lang: line.lang,
            };
            keys.apply(&mut seg_line, seg.range_idx);
            out.push(seg_line);
        }
    }
    out
}

/// Builds each `Role::TextRun` node from `lines`, moving per-character vectors directly when
/// `lines` is owned and cloning only for shared `LineCache` hits.
#[doc(hidden)] pub fn for_each_run(
    lines: LocalLines,
    content: &str,
    node_id: rune_motion::NodeId,
    base: [f64; 2],
    w: &Walk,
    mut emit: impl FnMut(usize, usize, &str, AkId, AkNode, AkRect),
) {
    let mut build = |k: usize,
                     next_continues: bool,
                     l_rect: [f32; 4],
                     l_rtl: bool,
                     l_continues: bool,
                     l_spelling: bool,
                     l_highlighted: bool,
                     l_lang: Option<Language>,
                     l_start: usize,
                     l_end: usize,
                     val: &str,
                     mut positions: Vec<f32>,
                     lengths: Vec<u8>,
                     widths: Vec<f32>,
                     word_starts: Vec<u8>| {
        let id = line_id(node_id, k);
        let bounds = AkRect {
            x0: round(f64::from(l_rect[0]) + base[0]),
            y0: round(f64::from(l_rect[1]) + base[1]),
            x1: round(f64::from(l_rect[0] + l_rect[2]) + base[0]),
            y1: round(f64::from(l_rect[1] + l_rect[3]) + base[1]),
        };
        let mut run = AkNode::new(Role::TextRun);
        run.set_value(val);
        run.set_text_direction(if l_rtl { TextDirection::RightToLeft } else { TextDirection::LeftToRight });
        if l_continues && k > 0 {
            run.set_previous_on_line(line_id(node_id, k - 1));
        }
        if next_continues {
            run.set_next_on_line(line_id(node_id, k + 1));
        }
        // BiDi runs measure RTL positions from the right, unlike long-field lines.
        w.set_run_bounds(&mut run, bounds, &mut positions, l_rtl);
        run.set_character_lengths(lengths);
        run.set_character_positions(positions);
        run.set_character_widths(widths);
        run.set_word_starts(word_starts);
        if l_spelling {
            run.set_is_spelling_error();
        }
        if l_highlighted {
            run.set_is_highlighted();
        }
        if let Some(lang) = l_lang {
            run.set_language(lang.as_str());
        }
        emit(l_start, l_end, val, id, run, bounds);
    };
    match lines {
        LocalLines::Owned(vec) => {
            let mut iter = vec.into_iter().enumerate().peekable();
            while let Some((k, l)) = iter.next() {
                let next_continues = iter.peek().is_some_and(|(_, next)| next.continues_line);
                let Line {
                    range, text, rect, lengths, positions, widths, word_starts, rtl, continues_line, spelling_error, highlighted, lang, ..
                } = l;
                let val = text.as_deref().unwrap_or_else(|| content.get(range.clone()).unwrap_or_default());
                build(
                    k, next_continues, rect, rtl, continues_line, spelling_error, highlighted, lang,
                    range.start, range.end, val, positions, lengths, widths, word_starts,
                );
            }
        }
        LocalLines::Cached(arc) => {
            for (k, l) in arc.iter().enumerate() {
                let next_continues = arc.get(k + 1).is_some_and(|next| next.continues_line);
                let val = l.text.as_deref().unwrap_or_else(|| content.get(l.range.clone()).unwrap_or_default());
                build(
                    k, next_continues, l.rect, l.rtl, l.continues_line, l.spelling_error, l.highlighted, l.lang,
                    l.range.start, l.range.end, val, l.positions.clone(), l.lengths.clone(),
                    l.widths.clone(), l.word_starts.clone(),
                );
            }
        }
    }
}

pub(super) fn build_link_nodes(
    view: SemanticView<'_>,
    i: usize,
    spec: &TextSpec,
    w: &Walk,
    box_base: [f64; 2],
    local_box: [f32; 4],
) -> Vec<Option<(AkId, AkNode)>> {
    let n = view.node(i);
    let boxes = view.link_boxes(i, local_box);
    spec.cold
        .links
        .iter()
        .enumerate()
        .map(|(k, l)| {
            let r = boxes.iter().filter(|(j, _)| *j == k).fold(None, |u: Option<[f32; 4]>, (_, r)| {
                Some(u.map_or(*r, |u| [u[0].min(r[0]), u[1].min(r[1]), u[2].max(r[2]), u[3].max(r[3])]))
            })?;
            let role = crate::a11y::roles::map(l.role, &crate::a11y::roles::RoleCtx {
                pressable: true, focusable: true, input: false, multiline: false, secure: false, scrolls: false, modal: false,
                default_button: false, labelled: true, keyed: true, has_text: true, image: false,
            }).unwrap_or(Role::Link);
            let mut link = AkNode::new(role);
            let words = spoken_slice_with(spec, n.input.as_deref(), l.start, l.end);
            link.set_label(l.label.as_deref().unwrap_or(words.as_ref()));
            link.set_author_id(l.id.as_str());
            if role == Role::Link
                && let Some(url) = crate::runtime::selection::link_menu::link_url(spec, l)
            {
                link.set_url(url);
            }
            let bounds = AkRect {
                x0: round(f64::from(r[0]) + box_base[0]), y0: round(f64::from(r[1]) + box_base[1]),
                x1: round(f64::from(r[2]) + box_base[0]), y1: round(f64::from(r[3]) + box_base[1]),
            };
            if let Some(bounds) = w.clip_bounds(bounds, w.shift) { link.set_bounds(bounds); }
            let disabled = view.node_disabled(i) || n.inert();
            if disabled { link.set_disabled(); }
            if view.allowed(i) {
                if !disabled && spec.cold.on_link.is_some() { link.add_action(Ak::Click); }
                if view.can_focus(i) { link.add_action(Ak::Focus); }
                if !disabled
                    && (spec.cold.on_link_secondary.is_some()
                        || (!view.ancestor_has_secondary_press(i)
                            && crate::runtime::selection::link_menu::link_address(spec, l).is_some()))
                {
                    link.add_action(Ak::ShowContextMenu);
                }
            }
            Some((link_id(n.id, k), link))
        })
        .collect()
}

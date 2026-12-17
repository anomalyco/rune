//! Per-span content language splitting and `Role::TextRun` emission for the accessibility tree.

#![cfg_attr(not(feature = "text-edit"), allow(dead_code))]

use rune_a11y::{Node as AkNode, NodeId as AkId, Rect as AkRect, Role, TextDirection};

use super::runs::{Line, strip_trailing_break};
use super::LocalLines;
use crate::a11y::tree::{Walk, line_id, round};
use crate::text::{Language, SpanStyle};

/// Whether any [`SpanStyle`] carries a non-empty content language override.
#[inline]
#[doc(hidden)] pub fn has_span_lang(span_styles: &[SpanStyle]) -> bool {
    span_styles.iter().any(|s| s.start() < s.end() && s.span_lang().is_some())
}

#[doc(hidden)] pub use crate::el::flatten_lang_ranges;

#[inline]
fn lang_for_span(ranges: &[(usize, usize, Language)], start: usize, end: usize) -> Option<Language> {
    if start >= end {
        return None;
    }
    let idx = ranges.partition_point(|&(_, b, _)| b <= start);
    ranges.get(idx).and_then(|&(a, _, lang)| (a < end).then_some(lang))
}

#[inline]
fn intersects_any(ranges: &[(usize, usize, Language)], start: usize, end: usize) -> bool {
    lang_for_span(ranges, start, end).is_some()
}

struct LangSeg {
    c_start: usize,
    c_end: usize,
    b_start: usize,
    b_end: usize,
    sp_start: usize,
    sp_end: usize,
    lang: Option<Language>,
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
    if ranges.is_empty()
        || lines.is_empty()
        || !lines
            .iter()
            .any(|l| !l.lengths.is_empty() && intersects_any(ranges, l.range.start, l.range.end))
    {
        return lines;
    }
    let total = lines.len();
    let mut out = Vec::with_capacity((total + ranges.len() * 2).min(max_runs));
    let mut segments: Vec<LangSeg> = Vec::new();
    for (line_idx, mut line) in lines.into_iter().enumerate() {
        let remaining = total - line_idx - 1;
        if line.lengths.is_empty() || !intersects_any(ranges, line.range.start, line.range.end) {
            out.push(line);
            continue;
        }
        segments.clear();
        let mut raw_at = line.range.start;
        let mut sp_at = 0usize;
        for (c, &len) in line.lengths.iter().enumerate() {
            let len_usize = usize::from(len);
            let (b0, b1) = match &line.raw_offsets {
                Some(raw) => (raw[c], raw[c + 1]),
                None => {
                    let s = raw_at;
                    let e = raw_at + len_usize;
                    raw_at = e;
                    (s, e)
                }
            };
            let s0 = sp_at;
            let s1 = sp_at + len_usize;
            sp_at = s1;
            let lang = lang_for_span(ranges, b0, b1);
            if let Some(last) = segments.last_mut().filter(|seg| seg.lang == lang) {
                last.c_end = c + 1;
                last.b_end = b1;
                last.sp_end = s1;
            } else {
                segments.push(LangSeg {
                    c_start: c,
                    c_end: c + 1,
                    b_start: b0,
                    b_end: b1,
                    sp_start: s0,
                    sp_end: s1,
                    lang,
                });
            }
        }
        if segments.len() <= 1 {
            if let Some(seg) = segments.first() {
                line.lang = seg.lang;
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
                        && vis_text.chars().next().is_some_and(|c| !c.is_whitespace())
                        && ws.first() != Some(&0)
                    {
                        ws.insert(0, 0);
                    }
                    ws
                }
            } else {
                Vec::new()
            };
            out.push(Line {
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
                lang: seg.lang,
            });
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
    mut emit: impl FnMut(usize, &str, AkId, AkNode, AkRect),
) {
    let mut build = |k: usize,
                     next_continues: bool,
                     l_rect: [f32; 4],
                     l_rtl: bool,
                     l_continues: bool,
                     l_spelling: bool,
                     l_lang: Option<Language>,
                     l_start: usize,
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
        if let Some(lang) = l_lang {
            run.set_language(lang.as_str());
        }
        emit(l_start, val, id, run, bounds);
    };
    match lines {
        LocalLines::Owned(vec) => {
            let mut iter = vec.into_iter().enumerate().peekable();
            while let Some((k, l)) = iter.next() {
                let next_continues = iter.peek().is_some_and(|(_, next)| next.continues_line);
                let Line {
                    range, text, rect, lengths, positions, widths, word_starts, rtl, continues_line, spelling_error, lang, ..
                } = l;
                let val = text.as_deref().unwrap_or_else(|| content.get(range.clone()).unwrap_or_default());
                build(
                    k, next_continues, rect, rtl, continues_line, spelling_error, lang,
                    range.start, val, positions, lengths, widths, word_starts,
                );
            }
        }
        LocalLines::Cached(arc) => {
            for (k, l) in arc.iter().enumerate() {
                let next_continues = arc.get(k + 1).is_some_and(|next| next.continues_line);
                let val = l.text.as_deref().unwrap_or_else(|| content.get(l.range.clone()).unwrap_or_default());
                build(
                    k, next_continues, l.rect, l.rtl, l.continues_line, l.spelling_error, l.lang,
                    l.range.start, val, l.positions.clone(), l.lengths.clone(),
                    l.widths.clone(), l.word_starts.clone(),
                );
            }
        }
    }
}

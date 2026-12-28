//! Active spellcheck range resolution and `TextRun` splitting for text fields in the accessibility
//! tree, exposing misspelled words via `rune_a11y::Node::set_is_spelling_error` while respecting
//! `El::spellcheck_skip`, atomic `Mark::Pill` chips, typing-pause suppression, and `.secure()`.

#![cfg_attr(not(feature = "text-edit"), allow(dead_code))]

use crate::runtime::semantic::SemanticView;

use super::runs::Line;

/// Active misspelled UTF-8 byte ranges in `content` (display coordinates) for text field `i`.
/// Always empty for non-fields, secure fields, read-only fields, non-spellchecked fields, and
/// fields with an active IME composition.
#[doc(hidden)] pub fn field_display_misspelled(
    view: SemanticView<'_>,
    i: usize,
    content: &str,
) -> Vec<(usize, usize)> {
    let n = view.node(i);
    if n.is_secure() || view.node_is_secure(i) {
        return Vec::new();
    }
    let Some(input) = n.input.as_deref() else {
        return Vec::new();
    };
    let e = &input.edit;
    if !input.spellcheck || e.is_secure() || view.is_node_read_only(i) || e.preedit().is_some() {
        return Vec::new();
    }
    let pause_caret = if e.focused {
        view.spell_pause_caret(&n.path, e.range())
    } else {
        None
    };
    let model_ranges = input.active_misspelled_ranges(false, Some(view.live_waker()), pause_caret);
    if model_ranges.is_empty() {
        return Vec::new();
    }
    let len = content.len();
    let mut out = Vec::with_capacity(model_ranges.len());
    for (a, b) in model_ranges {
        let (da, db) = e.display_selection_range(a, b);
        let (da, db) = (da.min(len), db.min(len));
        if da < db && content.is_char_boundary(da) && content.is_char_boundary(db) {
            out.push((da, db));
        }
    }
    merge_ranges(&mut out);
    out
}

fn merge_ranges(out: &mut Vec<(usize, usize)>) {
    if out.len() > 1 {
        rune_core::sort::small_sort_unstable_by(out, |a, b| a < b);
        out.dedup_by(|next, prev| {
            if next.0 <= prev.1 {
                prev.1 = prev.1.max(next.1);
                true
            } else {
                false
            }
        });
    }
}

/// Active misspelled UTF-8 byte ranges in `content` (display coordinates) intersecting any
/// display byte band `(band_a, band_b)` in `bands`, for windowed long fields (`> 64 KiB`)
/// so off-screen megabytes are never scanned.
#[doc(hidden)] pub fn field_display_misspelled_in_bands(
    view: SemanticView<'_>,
    i: usize,
    content: &str,
    bands: &[(usize, usize)],
) -> Vec<(usize, usize)> {
    if bands.is_empty() {
        return Vec::new();
    }
    let n = view.node(i);
    if n.is_secure() || view.node_is_secure(i) {
        return Vec::new();
    }
    let Some(input) = n.input.as_deref() else {
        return Vec::new();
    };
    let e = &input.edit;
    if !input.spellcheck || e.is_secure() || view.is_node_read_only(i) || e.preedit().is_some() {
        return Vec::new();
    }
    let pause_caret = if e.focused {
        view.spell_pause_caret(&n.path, e.range())
    } else {
        None
    };
    let text_len = e.text.len();
    let content_len = content.len();
    let mut out = Vec::new();
    for &(band_a, band_b) in bands {
        if band_a >= band_b {
            continue;
        }
        let (mut from, mut to) = if e.has_display_transforms() {
            (
                e.model_index_start(band_a).min(text_len),
                e.model_index(band_b).min(text_len),
            )
        } else {
            (band_a.min(text_len), band_b.min(text_len))
        };
        from = e.text.floor_char_boundary(from);
        to = e.text.ceil_char_boundary(to);
        while from > 0 {
            let Some(ch) = e.text[..from].chars().next_back() else { break };
            if ch.is_whitespace() {
                break;
            }
            from -= ch.len_utf8();
        }
        while to < text_len {
            let Some(ch) = e.text[to..].chars().next() else { break };
            if ch.is_whitespace() {
                break;
            }
            to += ch.len_utf8();
        }
        if from >= to || input.is_spellcheck_slice_fully_skipped(from, to) {
            continue;
        }
        let Some(sub) = e.text.get(from..to) else {
            continue;
        };
        let raw = crate::spell::misspelled(sub, Some(view.live_waker()));
        for &(ra, rb) in raw.iter() {
            let (a, b) = (ra + from, rb + from);
            if input.is_spellcheck_skipped(a, b) || pause_caret.is_some_and(|c| (a..=b).contains(&c)) {
                continue;
            }
            let (da, db) = e.display_selection_range(a, b);
            let (da, db) = (da.min(content_len), db.min(content_len));
            if da < db && content.is_char_boundary(da) && content.is_char_boundary(db) {
                out.push((da, db));
            }
        }
    }
    merge_ranges(&mut out);
    out
}

#[inline]
fn intersects_any(ranges: &[(usize, usize)], start: usize, end: usize) -> bool {
    if start >= end {
        return false;
    }
    let idx = ranges.partition_point(|&(_, b)| b <= start);
    ranges.get(idx).is_some_and(|&(a, _)| a < end)
}

struct Segment {
    c_start: usize,
    c_end: usize,
    b_start: usize,
    b_end: usize,
    sp_start: usize,
    sp_end: usize,
    err: bool,
}

/// Splits laid-out accessibility [`Line`] runs at misspelled byte boundaries in `content`, setting
/// [`Line::spelling_error`] on misspelled segments and linking sibling segments on the same visual
/// line via [`Line::continues_line`] while staying within `max_runs`.
#[doc(hidden)] pub fn split_lines_for_spelling(
    content: &str,
    lines: Vec<Line>,
    misspelled: &[(usize, usize)],
    max_runs: usize,
) -> Vec<Line> {
    split_lines_for_spelling_with(Some(content), lines, misspelled, max_runs, true)
}

/// Like [`split_lines_for_spelling`], letting callers specify whether RTL character positions
/// are measured from the run's right edge (`true` for BiDi `TextRun`s, `false` for left-origin
/// long-field visual lines) and omit `content` when `word_starts` are not emitted.
#[doc(hidden)] pub fn split_lines_for_spelling_with(
    content: Option<&str>,
    lines: Vec<Line>,
    misspelled: &[(usize, usize)],
    max_runs: usize,
    rtl_from_right: bool,
) -> Vec<Line> {
    if misspelled.is_empty()
        || lines.is_empty()
        || !lines
            .iter()
            .any(|l| !l.lengths.is_empty() && intersects_any(misspelled, l.range.start, l.range.end))
    {
        return lines;
    }
    let total = lines.len();
    let mut out = Vec::with_capacity((total + misspelled.len() * 2).min(max_runs));
    let mut segments: Vec<Segment> = Vec::new();
    for (line_idx, mut line) in lines.into_iter().enumerate() {
        let remaining = total - line_idx - 1;
        if line.lengths.is_empty() || !intersects_any(misspelled, line.range.start, line.range.end)
        {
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
            let err = intersects_any(misspelled, b0, b1);
            if let Some(last) = segments.last_mut().filter(|seg| seg.err == err) {
                last.c_end = c + 1;
                last.b_end = b1;
                last.sp_end = s1;
            } else {
                segments.push(Segment {
                    c_start: c,
                    c_end: c + 1,
                    b_start: b0,
                    b_end: b1,
                    sp_start: s0,
                    sp_end: s1,
                    err,
                });
            }
        }
        if segments.len() <= 1 {
            if let Some(seg) = segments.first() {
                line.spelling_error = seg.err;
            }
            out.push(line);
            continue;
        }
        let budget = max_runs.saturating_sub(out.len() + remaining);
        if segments.len() > budget {
            if budget < 2 || !segments[..budget - 1].iter().any(|s| s.err) {
                out.push(line);
                continue;
            }
            let last = segments.last().unwrap();
            let (tail_c_end, tail_b_end, tail_sp_end) = (last.c_end, last.b_end, last.sp_end);
            let mut keep = budget - 1;
            while keep > 0 && !segments[keep - 1].err {
                keep -= 1;
            }
            let (tail_c_start, tail_b_start, tail_sp_start) = (
                segments[keep].c_start,
                segments[keep].b_start,
                segments[keep].sp_start,
            );
            segments.truncate(keep);
            segments.push(Segment {
                c_start: tail_c_start,
                c_end: tail_c_end,
                b_start: tail_b_start,
                b_end: tail_b_end,
                sp_start: tail_sp_start,
                sp_end: tail_sp_end,
                err: false,
            });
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
                    let mut ws = rune_text::segmenter::word_starts_for_lengths(slice_str, &seg_lengths);
                    if !is_first_overall
                        && seg_idx > 0
                        && super::runs::first_segment_is_word(slice_str)
                        && !ws.contains(&0)
                    {
                        ws.insert(0, 0);
                    }
                    ws.retain(|&w| !(is_first_overall && w == 0) && usize::from(w) < seg_lengths.len());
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
                continues_line: if seg_idx == 0 {
                    line.continues_line
                } else {
                    true
                },
                spelling_error: seg.err, highlighted: line.highlighted, lang: line.lang,
            });
        }
    }
    out
}

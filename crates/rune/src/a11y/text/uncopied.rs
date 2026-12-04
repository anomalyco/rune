//! Post-processing of accessibility [`Line`] runs to remove [`El::uncopied`](crate::El::uncopied)
//! bytes (such as Markdown's inline-code padding and bidi isolates) while keeping `raw_offsets`,
//! per-character geometry and word starts aligned with the drawn bytes.

use crate::el::TextSpec;

use super::runs::Line;

/// Removes `spec.cold.uncopied` bytes from each laid-out `Line` of a non-field text, publishing
/// modified lines in `Line { text: Some, raw_offsets: Some }` form so `runs::position` and
/// `runs::byte_at` continue mapping between reader characters and drawn bytes.
pub(super) fn strip_lines(content: &str, spec: &TextSpec, lines: &mut [Line]) {
    let merged = merge_uncopied(content, &spec.cold.uncopied);
    if merged.is_empty() {
        return;
    }
    let labelled_images: Vec<(usize, usize, &str)> = if lines.iter().any(|l| l.text.is_some()) {
        spec.labelled_images().map(|(a, b, lbl)| (a as usize, b as usize, lbl)).collect()
    } else {
        Vec::new()
    };
    for (line_idx, line) in lines.iter_mut().enumerate() {
        if !intersects_any(&merged, line.range.start, line.range.end) {
            continue;
        }
        strip_line(line_idx, content, &merged, &labelled_images, line);
    }
}

/// Normalizes `uncopied` into sorted, disjoint, char-boundary-aligned byte ranges within `content`.
fn merge_uncopied(content: &str, uncopied: &[(u32, u32)]) -> Vec<(usize, usize)> {
    let len = content.len();
    let mut ranges: Vec<(usize, usize)> = uncopied
        .iter()
        .filter_map(|&(raw_a, raw_b)| {
            let a = content.floor_char_boundary((raw_a as usize).min(len));
            let b = content.ceil_char_boundary((raw_b as usize).min(len));
            (a < b).then_some((a, b))
        })
        .collect();
    ranges.sort_unstable_by_key(|r| r.0);
    let mut merged: Vec<(usize, usize)> = Vec::with_capacity(ranges.len());
    for (a, b) in ranges {
        if let Some(last) = merged.last_mut().filter(|last| a <= last.1) {
            last.1 = last.1.max(b);
        } else {
            merged.push((a, b));
        }
    }
    merged
}

fn intersects_any(merged: &[(usize, usize)], start: usize, end: usize) -> bool {
    if start >= end {
        return false;
    }
    let idx = merged.partition_point(|r| r.1 <= start);
    merged.get(idx).is_some_and(|r| r.0 < end)
}

#[allow(clippy::too_many_arguments)]
fn push_chunked(
    content: &str,
    mut cur: usize,
    end: usize,
    pos: f32,
    width: f32,
    first: &mut bool,
    spoken: &mut String,
    raw_offsets: &mut Vec<usize>,
    lengths: &mut Vec<u8>,
    positions: &mut Vec<f32>,
    widths: &mut Vec<f32>,
) {
    let Some(slice) = content.get(cur..end) else { return };
    if slice.is_empty() {
        return;
    }
    spoken.push_str(slice);
    while cur < end {
        let rem = end - cur;
        let step = if rem <= 255 {
            rem
        } else {
            let cut = content.floor_char_boundary(cur + 255);
            if cut > cur { cut - cur } else { rem.min(255) }
        };
        raw_offsets.push(cur);
        lengths.push(step as u8);
        if *first {
            positions.push(pos);
            widths.push(width);
            *first = false;
        } else {
            positions.push(pos + width);
            widths.push(0.0);
        }
        cur += step;
    }
}

#[allow(clippy::too_many_arguments)]
fn push_kept_span(
    content: &str,
    raw_start: usize,
    raw_end: usize,
    pos: f32,
    width: f32,
    merged: &[(usize, usize)],
    u_idx: &mut usize,
    spoken: &mut String,
    raw_offsets: &mut Vec<usize>,
    lengths: &mut Vec<u8>,
    positions: &mut Vec<f32>,
    widths: &mut Vec<f32>,
) {
    if raw_start >= raw_end {
        return;
    }
    while merged.get(*u_idx).is_some_and(|r| r.1 <= raw_start) {
        *u_idx += 1;
    }
    let mut first = true;
    if merged.get(*u_idx).is_none_or(|r| r.0 >= raw_end) {
        push_chunked(content, raw_start, raw_end, pos, width, &mut first, spoken, raw_offsets, lengths, positions, widths);
        return;
    }
    let mut cur = raw_start;
    let mut j = *u_idx;
    while cur < raw_end {
        if let Some(&(ua, ub)) = merged.get(j).filter(|r| r.0 < raw_end) {
            if ua > cur {
                push_chunked(content, cur, ua, pos, width, &mut first, spoken, raw_offsets, lengths, positions, widths);
            }
            cur = ub.min(raw_end);
            if ub <= raw_end {
                j += 1;
            } else {
                break;
            }
        } else {
            push_chunked(content, cur, raw_end, pos, width, &mut first, spoken, raw_offsets, lengths, positions, widths);
            cur = raw_end;
        }
    }
}

fn strip_line(
    line_idx: usize,
    content: &str,
    merged: &[(usize, usize)],
    labelled_images: &[(usize, usize, &str)],
    line: &mut Line,
) {
    let orig_len = line.lengths.len();
    let orig_had_0 = line.word_starts.first() == Some(&0);
    let mut spoken = String::with_capacity(line.range.len());
    let mut raw_offsets = Vec::with_capacity(orig_len + 1);
    let mut new_lengths = Vec::with_capacity(orig_len);
    let mut new_positions = Vec::with_capacity(orig_len);
    let mut new_widths = Vec::with_capacity(orig_len);
    let mut old_to_new = Vec::with_capacity(orig_len);
    let mut u_idx = merged.partition_point(|r| r.1 <= line.range.start);

    if let (Some(orig_text), Some(orig_raw)) = (line.text.take(), line.raw_offsets.take()) {
        let mut i = 0usize;
        let mut text_pos = 0usize;
        while i < orig_len {
            let raw_start = orig_raw.get(i).copied().unwrap_or(line.range.start);
            let mut g_end = i + 1;
            while g_end < orig_len && orig_raw.get(g_end).copied() == Some(raw_start) {
                g_end += 1;
            }
            let raw_end = orig_raw.get(g_end).copied().unwrap_or(line.range.end);
            let group_text_len: usize = line.lengths[i..g_end].iter().map(|&n| usize::from(n)).sum();
            let group_text = orig_text.get(text_pos..text_pos + group_text_len).unwrap_or_default();
            let is_label = (g_end - i > 1)
                || labelled_images.iter().any(|&(pa, pb, lbl)| pa <= raw_start && raw_end <= pb && group_text == lbl);
            if is_label {
                let mut cur_t = text_pos;
                for k in i..g_end {
                    let clen = usize::from(line.lengths[k]);
                    old_to_new.push(new_lengths.len());
                    if let Some(ch) = orig_text.get(cur_t..cur_t + clen) {
                        spoken.push_str(ch);
                    }
                    raw_offsets.push(orig_raw.get(k).copied().unwrap_or(raw_start));
                    new_lengths.push(line.lengths[k]);
                    new_positions.push(line.positions.get(k).copied().unwrap_or(0.0));
                    new_widths.push(line.widths.get(k).copied().unwrap_or(0.0));
                    cur_t += clen;
                }
            } else {
                old_to_new.push(new_lengths.len());
                let pos = line.positions.get(i).copied().unwrap_or(0.0);
                let width = line.widths.get(i).copied().unwrap_or(0.0);
                let char_raw_end = (raw_start + group_text.len()).min(raw_end).min(content.len());
                push_kept_span(
                    content,
                    raw_start,
                    char_raw_end,
                    pos,
                    width,
                    merged,
                    &mut u_idx,
                    &mut spoken,
                    &mut raw_offsets,
                    &mut new_lengths,
                    &mut new_positions,
                    &mut new_widths,
                );
            }
            text_pos += group_text_len;
            i = g_end;
        }
    } else {
        let mut raw_cur = line.range.start.min(content.len());
        let line_end = line.range.end.min(content.len());
        for i in 0..orig_len {
            let raw_end = (raw_cur + usize::from(line.lengths[i])).min(line_end);
            old_to_new.push(new_lengths.len());
            let pos = line.positions.get(i).copied().unwrap_or(0.0);
            let width = line.widths.get(i).copied().unwrap_or(0.0);
            push_kept_span(
                content,
                raw_cur,
                raw_end,
                pos,
                width,
                merged,
                &mut u_idx,
                &mut spoken,
                &mut raw_offsets,
                &mut new_lengths,
                &mut new_positions,
                &mut new_widths,
            );
            raw_cur = raw_end;
        }
    }

    raw_offsets.push(if new_lengths.is_empty() { line.range.start } else { line.range.end });

    let (vis_text, vis_lengths) = strip_trailing_break(&spoken, &new_lengths);
    let word_len = vis_lengths.len();
    let new_word_starts = if orig_len >= 256 {
        let mut ws = rune_text::segmenter::word_starts_for_lengths(vis_text, vis_lengths);
        let starts_word = line_idx > 0
            && word_len > 0
            && (orig_had_0 || (!line.continues_line && vis_text.chars().next().is_some_and(|c| !c.is_whitespace())));
        if starts_word && ws.first() != Some(&0) {
            ws.insert(0, 0);
        }
        ws.retain(|&w| (w as usize) < word_len);
        ws
    } else {
        let mut ws = Vec::with_capacity(line.word_starts.len());
        for &w in &line.word_starts {
            let wi = usize::from(w);
            let Some(&mapped) = old_to_new.get(wi) else { continue };
            if mapped >= word_len || mapped >= 256 {
                continue;
            }
            if mapped == 0 && line_idx == 0 {
                continue;
            }
            let m = mapped as u8;
            if ws.last().is_none_or(|&prev| prev < m) {
                ws.push(m);
            }
        }
        if line_idx > 0
            && !line.continues_line
            && word_len > 0
            && vis_text.chars().next().is_some_and(|c| !c.is_whitespace())
            && ws.first() != Some(&0)
        {
            ws.insert(0, 0);
        }
        ws
    };

    line.text = Some(spoken);
    line.raw_offsets = Some(raw_offsets);
    line.lengths = new_lengths;
    line.positions = new_positions;
    line.widths = new_widths;
    line.word_starts = new_word_starts;
}

fn strip_trailing_break<'a>(text: &'a str, lengths: &'a [u8]) -> (&'a str, &'a [u8]) {
    if let Some(prefix) = text.strip_suffix("\r\n")
        && lengths.last() == Some(&2)
    {
        return (prefix, &lengths[..lengths.len() - 1]);
    }
    if let Some(prefix) = text.strip_suffix('\n')
        && lengths.last() == Some(&1)
    {
        return (prefix, &lengths[..lengths.len() - 1]);
    }
    (text, lengths)
}
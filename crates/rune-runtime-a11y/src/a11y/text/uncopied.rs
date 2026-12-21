//! Post-processing of accessibility [`Line`] runs to remove [`El::uncopied`](crate::El::uncopied)
//! bytes (such as Markdown's inline-code padding and bidi isolates) and apply
//! [`El::a11y_replace`](crate::El::a11y_replace) / [`El::a11y_exclude`](crate::El::a11y_exclude)
//! ranges while keeping `raw_offsets`, per-character geometry, and word starts aligned with the
//! drawn bytes without leaking hidden text.

use crate::el::TextSpec;

use super::runs::Line;

/// Removes `spec.cold.uncopied` bytes and applies `spec.cold.a11y_replacements` on each laid-out
/// `Line` of a non-field text, publishing modified lines in `Line { text: Some, raw_offsets: Some }`
/// form so `runs::position` and `runs::byte_at` continue mapping between reader characters and
/// drawn bytes.
#[doc(hidden)] pub fn strip_lines(content: &str, spec: &TextSpec, lines: &mut [Line]) {
    let merged = merge_uncopied(content, &spec.cold.uncopied);
    let reps = normalize_replacements(content, &spec.cold.a11y_replacements);
    if merged.is_empty() && reps.is_empty() {
        return;
    }
    let labelled_images: Vec<(usize, usize, &str)> = if lines.iter().any(|l| l.text.is_some()) {
        spec.labelled_images().map(|(a, b, lbl)| (a as usize, b as usize, lbl)).collect()
    } else {
        Vec::new()
    };
    let mut emitted = vec![false; reps.len()];
    for (line_idx, line) in lines.iter_mut().enumerate() {
        if !intersects_any(&merged, line.range.start, line.range.end)
            && !intersects_any_rep(&reps, line.range.start, line.range.end)
        {
            continue;
        }
        strip_line(line_idx, content, &merged, &reps, &mut emitted, &labelled_images, line);
    }
}

/// Normalizes `uncopied` into sorted, disjoint, char-boundary-aligned byte ranges within `content`.
pub(super) fn merge_uncopied(content: &str, uncopied: &[(u32, u32)]) -> Vec<(usize, usize)> {
    let len = content.len();
    let mut ranges: Vec<(usize, usize)> = uncopied
        .iter()
        .filter_map(|&(raw_a, raw_b)| {
            let a = content.floor_char_boundary((raw_a as usize).min(len));
            let b = content.ceil_char_boundary((raw_b as usize).min(len));
            (a < b).then_some((a, b))
        })
        .collect();
    rune_core::sort::small_sort_unstable_by(&mut ranges, |a, b| a.0 < b.0);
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

/// Trims leading and trailing bytes covered by sorted, disjoint `merged` uncopied spans from
/// `s..e` so a stripped run whose raw span absorbed an adjacent uncopied delimiter (such as
/// `"Go~now"` with `.uncopied(2..3)` producing raw `0..3` for `"Go"`) still matches its link.
#[inline]
pub(super) fn trim_uncopied(merged: &[(usize, usize)], mut s: usize, mut e: usize) -> (usize, usize) {
    if merged.is_empty() || s >= e {
        return (s, e);
    }
    let li = merged.partition_point(|&(_, b)| b <= s);
    if let Some(&(a, b)) = merged.get(li)
        && a <= s
    {
        s = b.min(e);
    }
    if s < e {
        let ri = merged.partition_point(|&(a, _)| a < e);
        if let Some(&(a, b)) = ri.checked_sub(1).and_then(|i| merged.get(i))
            && b >= e
        {
            e = a.max(s);
        }
    }
    (s, e)
}

/// Normalizes `a11y_replacements` into sorted, disjoint, char-boundary-aligned ranges in `content`.
fn normalize_replacements<'a>(
    content: &str,
    reps: &'a [(u32, u32, String)],
) -> Vec<(usize, usize, &'a str)> {
    let len = content.len();
    let mut ranges: Vec<(usize, usize, &'a str)> = reps
        .iter()
        .filter_map(|(raw_a, raw_b, label)| {
            let ra = (*raw_a as usize).min(len);
            let rb = (*raw_b as usize).min(len);
            if ra >= rb {
                return None;
            }
            let a = content.floor_char_boundary(ra);
            let b = content.ceil_char_boundary(rb);
            (a < b).then_some((a, b, label.as_str()))
        })
        .collect();
    // Stable two-pass LSD sort keeps exact `(a, b)` tie order without truncating `usize`.
    rune_core::sort::sort_by_u64_key_stable(&mut ranges, |&(_, b, _)| b as u64);
    rune_core::sort::sort_by_u64_key_stable(&mut ranges, |&(a, _, _)| a as u64);
    let mut out: Vec<(usize, usize, &'a str)> = Vec::with_capacity(ranges.len());
    for (a, b, label) in ranges {
        if let Some(prev) = out.last_mut() {
            let start = a.max(prev.1);
            if start >= b {
                continue;
            }
            if start == prev.1 && prev.2.is_empty() && label.is_empty() {
                prev.1 = b;
                continue;
            }
            out.push((start, b, label));
        } else {
            out.push((a, b, label));
        }
    }
    out
}

fn intersects_any(merged: &[(usize, usize)], start: usize, end: usize) -> bool {
    if start >= end {
        return false;
    }
    let idx = merged.partition_point(|r| r.1 <= start);
    merged.get(idx).is_some_and(|r| r.0 < end)
}

fn intersects_any_rep(reps: &[(usize, usize, &str)], start: usize, end: usize) -> bool {
    if start >= end {
        return false;
    }
    let idx = reps.partition_point(|r| r.1 <= start);
    reps.get(idx).is_some_and(|r| r.0 < end)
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

struct PendingRep {
    idx: usize,
    raw_start: usize,
    min_x: f32,
    max_x: f32,
}

struct LineBuilder<'a> {
    content: &'a str,
    uncopied: &'a [(usize, usize)],
    u_idx: usize,
    reps: &'a [(usize, usize, &'a str)],
    r_idx: usize,
    emitted: &'a mut [bool],
    pending: Option<PendingRep>,
    touched_rep: bool,
    spoken: String,
    raw_offsets: Vec<usize>,
    lengths: Vec<u8>,
    positions: Vec<f32>,
    widths: Vec<f32>,
}

impl LineBuilder<'_> {
    fn flush_pending(&mut self) {
        let Some(p) = self.pending.take() else { return };
        if self.emitted[p.idx] {
            return;
        }
        self.emitted[p.idx] = true;
        let label = self.reps[p.idx].2;
        if label.is_empty() {
            return;
        }
        self.spoken.push_str(label);
        let count = if label.is_ascii() {
            label.len()
        } else {
            label.chars().count()
        };
        let base_x = if p.min_x.is_finite() { p.min_x } else { 0.0 };
        let total_w = if p.min_x.is_finite() && p.max_x.is_finite() {
            (p.max_x - p.min_x).max(0.0)
        } else {
            0.0
        };
        // Uniform width across replacement characters avoids leaking per-glyph advances of hidden text.
        let cw = if count > 0 { total_w / count as f32 } else { 0.0 };
        for (ci, ch) in label.chars().enumerate() {
            self.raw_offsets.push(p.raw_start);
            self.lengths.push(ch.len_utf8() as u8);
            self.positions.push(base_x + ci as f32 * cw);
            self.widths.push(cw);
        }
    }

    fn push_rep_span(&mut self, r_idx: usize, seg_start: usize, pos: f32, width: f32) {
        self.touched_rep = true;
        let x0 = pos;
        let x1 = pos + width.max(0.0);
        if let Some(p) = self.pending.as_mut() {
            if p.idx == r_idx {
                p.min_x = p.min_x.min(x0);
                p.max_x = p.max_x.max(x1);
                return;
            }
            self.flush_pending();
        }
        self.pending = Some(PendingRep { idx: r_idx, raw_start: seg_start, min_x: x0, max_x: x1 });
    }

    fn push_raw_span(&mut self, raw_start: usize, raw_end: usize, pos: f32, width: f32) {
        if raw_start >= raw_end {
            return;
        }
        while self.reps.get(self.r_idx).is_some_and(|r| r.1 <= raw_start) {
            self.r_idx += 1;
        }
        if self.reps.get(self.r_idx).is_none_or(|r| r.0 >= raw_end) {
            self.flush_pending();
            push_kept_span(
                self.content,
                raw_start,
                raw_end,
                pos,
                width,
                self.uncopied,
                &mut self.u_idx,
                &mut self.spoken,
                &mut self.raw_offsets,
                &mut self.lengths,
                &mut self.positions,
                &mut self.widths,
            );
            return;
        }
        let total = (raw_end - raw_start) as f32;
        let sub_geom = |a: usize, b: usize| -> (f32, f32) {
            if a == raw_start && b == raw_end {
                (pos, width)
            } else if total <= 0.0 || width <= 0.0 {
                (pos, 0.0)
            } else {
                let f0 = (a - raw_start) as f32 / total;
                let f1 = (b - raw_start) as f32 / total;
                (pos + width * f0, width * (f1 - f0))
            }
        };
        let mut cur = raw_start;
        let mut j = self.r_idx;
        while cur < raw_end {
            if let Some(&(ra, rb, _)) = self.reps.get(j).filter(|r| r.0 < raw_end) {
                if ra > cur {
                    self.flush_pending();
                    let (sp, sw) = sub_geom(cur, ra);
                    push_kept_span(
                        self.content,
                        cur,
                        ra,
                        sp,
                        sw,
                        self.uncopied,
                        &mut self.u_idx,
                        &mut self.spoken,
                        &mut self.raw_offsets,
                        &mut self.lengths,
                        &mut self.positions,
                        &mut self.widths,
                    );
                    cur = ra;
                }
                let seg_end = rb.min(raw_end);
                let (rp, rw) = sub_geom(cur, seg_end);
                self.push_rep_span(j, cur, rp, rw);
                cur = seg_end;
                if rb <= raw_end {
                    j += 1;
                } else {
                    break;
                }
            } else {
                self.flush_pending();
                let (sp, sw) = sub_geom(cur, raw_end);
                push_kept_span(
                    self.content,
                    cur,
                    raw_end,
                    sp,
                    sw,
                    self.uncopied,
                    &mut self.u_idx,
                    &mut self.spoken,
                    &mut self.raw_offsets,
                    &mut self.lengths,
                    &mut self.positions,
                    &mut self.widths,
                );
                cur = raw_end;
            }
        }
    }
}

fn strip_line(
    line_idx: usize,
    content: &str,
    merged: &[(usize, usize)],
    reps: &[(usize, usize, &str)],
    emitted: &mut [bool],
    labelled_images: &[(usize, usize, &str)],
    line: &mut Line,
) {
    let orig_len = line.lengths.len();
    let orig_had_0 = line.word_starts.first() == Some(&0);
    let mut old_to_new = Vec::with_capacity(orig_len);
    let mut b = LineBuilder {
        content,
        uncopied: merged,
        u_idx: merged.partition_point(|r| r.1 <= line.range.start),
        reps,
        r_idx: reps.partition_point(|r| r.1 <= line.range.start),
        emitted,
        pending: None,
        touched_rep: false,
        spoken: String::with_capacity(line.range.len()),
        raw_offsets: Vec::with_capacity(orig_len + 1),
        lengths: Vec::with_capacity(orig_len),
        positions: Vec::with_capacity(orig_len),
        widths: Vec::with_capacity(orig_len),
    };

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
                if intersects_any_rep(reps, raw_start, raw_end) {
                    let (mut min_x, mut max_x) = (f32::INFINITY, f32::NEG_INFINITY);
                    for k in i..g_end {
                        let p = line.positions.get(k).copied().unwrap_or(0.0);
                        let w = line.widths.get(k).copied().unwrap_or(0.0).max(0.0);
                        min_x = min_x.min(p);
                        max_x = max_x.max(p + w);
                    }
                    let (pos, width) = if min_x.is_finite() {
                        (min_x, (max_x - min_x).max(0.0))
                    } else {
                        (0.0, 0.0)
                    };
                    for _ in i..g_end {
                        old_to_new.push(b.lengths.len());
                    }
                    b.push_raw_span(raw_start.min(content.len()), raw_end.min(content.len()), pos, width);
                } else {
                    b.flush_pending();
                    let mut cur_t = text_pos;
                    for k in i..g_end {
                        let clen = usize::from(line.lengths[k]);
                        old_to_new.push(b.lengths.len());
                        if let Some(ch) = orig_text.get(cur_t..cur_t + clen) {
                            b.spoken.push_str(ch);
                        }
                        b.raw_offsets.push(orig_raw.get(k).copied().unwrap_or(raw_start));
                        b.lengths.push(line.lengths[k]);
                        b.positions.push(line.positions.get(k).copied().unwrap_or(0.0));
                        b.widths.push(line.widths.get(k).copied().unwrap_or(0.0));
                        cur_t += clen;
                    }
                }
            } else {
                old_to_new.push(b.lengths.len());
                let pos = line.positions.get(i).copied().unwrap_or(0.0);
                let width = line.widths.get(i).copied().unwrap_or(0.0);
                let char_raw_end = (raw_start + group_text.len()).min(raw_end).min(content.len());
                b.push_raw_span(raw_start.min(content.len()), char_raw_end, pos, width);
            }
            text_pos += group_text_len;
            i = g_end;
        }
    } else {
        let mut raw_cur = line.range.start.min(content.len());
        let line_end = line.range.end.min(content.len());
        for i in 0..orig_len {
            let raw_end = (raw_cur + usize::from(line.lengths[i])).min(line_end);
            old_to_new.push(b.lengths.len());
            let pos = line.positions.get(i).copied().unwrap_or(0.0);
            let width = line.widths.get(i).copied().unwrap_or(0.0);
            b.push_raw_span(raw_cur, raw_end, pos, width);
            raw_cur = raw_end;
        }
    }

    b.flush_pending();
    b.raw_offsets.push(if b.lengths.is_empty() { line.range.start } else { line.range.end });

    let (vis_text, vis_lengths) = strip_trailing_break(&b.spoken, &b.lengths);
    let word_len = vis_lengths.len();
    let new_word_starts = if orig_len >= 256 || b.touched_rep {
        let mut ws = rune_text::segmenter::word_starts_for_lengths(vis_text, vis_lengths);
        if !labelled_images.is_empty() {
            let extra = super::runs::shaped::labelled_image_word_starts(
                vis_text,
                vis_lengths,
                &b.raw_offsets,
                labelled_images,
            );
            if !extra.is_empty() {
                ws.extend(extra.into_iter().filter_map(|i| u8::try_from(i).ok()));
                ws.sort_unstable();
                ws.dedup();
            }
        }
        let starts_word = line_idx > 0
            && word_len > 0
            && super::runs::first_segment_is_word(vis_text)
            && (orig_had_0 || !line.continues_line);
        if starts_word && ws.first() != Some(&0) {
            ws.insert(0, 0);
        }
        ws.retain(|&w| (w as usize) < word_len);
        ws
    } else {
        let starts_word = line_idx > 0
            && !line.continues_line
            && word_len > 0
            && super::runs::first_segment_is_word(vis_text);
        let mut ws = Vec::with_capacity(line.word_starts.len() + usize::from(starts_word));
        if starts_word {
            ws.push(0);
        }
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
        if !ws.is_empty() {
            let (mut cur_c, mut cur_b) = (0usize, 0usize);
            let mut advance = |target: usize| {
                while cur_c < target && cur_c < vis_lengths.len() {
                    cur_b += usize::from(vis_lengths[cur_c]);
                    cur_c += 1;
                }
                cur_b.min(vis_text.len())
            };
            let mut kept = 0usize;
            let mut s = advance(usize::from(ws[0]));
            for i in 0..ws.len() {
                let e = ws.get(i + 1).map_or(vis_text.len(), |&n| advance(usize::from(n)));
                if vis_text.get(s..e).is_none_or(rune_text::segmenter::is_word_segment) {
                    ws[kept] = ws[i];
                    kept += 1;
                }
                s = e;
            }
            ws.truncate(kept);
        }
        ws
    };

    line.text = Some(b.spoken);
    line.raw_offsets = Some(b.raw_offsets);
    line.lengths = b.lengths;
    line.positions = b.positions;
    line.widths = b.widths;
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

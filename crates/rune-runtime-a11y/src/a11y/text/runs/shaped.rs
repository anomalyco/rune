//! Build directional runs for a shaped text piece and attach its paragraph break.

use super::{Line, push_span_chunks};

/// Maximum characters per `Role::TextRun`: `accesskit_consumer` truncates `character_index` to
/// `u8` before binary-searching `Node::word_starts(&[u8])`.
#[doc(hidden)] pub const A11Y_MAX_CHARS: usize = 255;

/// Reusable scratch entry for one visual cluster or replaced inline image on a line.
/// The trailing index points into `piece_pills` when a replaced image carries an accessible label.
#[allow(clippy::type_complexity)]
#[doc(hidden)] pub type RawCluster = (std::ops::Range<usize>, f32, f32, bool, bool, Option<usize>);

#[doc(hidden)] pub fn strip_trailing_break<'a>(text: &'a str, lengths: &'a [u8]) -> (&'a str, &'a [u8]) {
    if let Some(p) = text.strip_suffix("\r\n") && lengths.last() == Some(&2) {
        return (p, &lengths[..lengths.len() - 1]);
    }
    if let Some(p) = text.strip_suffix('\n') && lengths.last() == Some(&1) {
        return (p, &lengths[..lengths.len() - 1]);
    }
    (text, lengths)
}

/// Full-run Unicode (UAX #29) word-start character indices (`1..lengths.len()`) computed once
/// over the complete logical run so `> 255`-char chunk splits never sever contractions or words.
fn full_word_starts(text: &str, lengths: &[u8]) -> Vec<usize> {
    let mut out = Vec::new();
    let mut byte_pos = 0usize;
    let mut char_idx = 0usize;
    for (w, seg) in rune_text::segmenter::split_word_bound_indices(text) {
        if w == 0 || w >= text.len() || !rune_text::segmenter::is_word_segment(seg) {
            continue;
        }
        while char_idx < lengths.len() && byte_pos < w {
            byte_pos += usize::from(lengths[char_idx]);
            char_idx += 1;
        }
        if byte_pos == w && char_idx < lengths.len() {
            out.push(char_idx);
        }
    }
    out
}

/// Splits any `Line` in `lines` exceeding [`A11Y_MAX_CHARS`] characters into linked chunks.
#[doc(hidden)] pub fn chunk_lines(content: &str, lines: Vec<Line>) -> Vec<Line> {
    chunk_lines_with_pills(content, lines, &[])
}

fn line_labelled_starts(line: &Line, labelled: &[(usize, usize, &str)]) -> Vec<usize> {
    if labelled.is_empty() {
        return Vec::new();
    }
    let (Some(text), Some(raw)) = (line.text.as_deref(), line.raw_offsets.as_deref()) else {
        return Vec::new();
    };
    let (vis, vis_lens) = strip_trailing_break(text, &line.lengths);
    labelled_image_word_starts(vis, vis_lens, raw, labelled)
}

fn merge_u8_starts(word_starts: &mut Vec<u8>, extra: &[usize]) {
    let mut added = false;
    for &idx in extra {
        if let Ok(u) = u8::try_from(idx) && u > 0 && !word_starts.contains(&u) {
            word_starts.push(u);
            added = true;
        }
    }
    if added {
        word_starts.sort_unstable();
    }
}

/// Splits any `Line` in `lines` exceeding [`A11Y_MAX_CHARS`] characters into linked chunks,
/// preserving start indices of labelled replaced inline images whose first segment is a word
/// (including on `<= 255`-char sub-runs recomputed after language, link, or spelling splits).
pub(crate) fn chunk_lines_with_pills(
    content: &str,
    mut lines: Vec<Line>,
    pills: &[crate::text::PillChip],
) -> Vec<Line> {
    let needs_chunk = lines.iter().any(|l| l.lengths.len() > A11Y_MAX_CHARS);
    let labelled: Vec<(usize, usize, &str)> = if !pills.is_empty()
        && lines.iter().any(|l| l.raw_offsets.is_some())
    {
        pills
            .iter()
            .filter_map(|p| {
                let lbl = p.bare.as_deref().filter(|b| b.replace.is_some())?.label.as_deref()?;
                first_segment_is_word(lbl).then_some((p.start as usize, p.end as usize, lbl))
            })
            .collect()
    } else {
        Vec::new()
    };
    if !needs_chunk && labelled.is_empty() {
        return lines;
    }
    if !needs_chunk {
        for line in &mut lines {
            let extra = line_labelled_starts(line, &labelled);
            merge_u8_starts(&mut line.word_starts, &extra);
        }
        return lines;
    }
    let mut out = Vec::with_capacity(lines.len());
    for line in lines {
        let extra = line_labelled_starts(&line, &labelled);
        push_chunked_line_with(line, content, &extra, &mut out);
    }
    out
}

/// Pushes `line` into `out`, splitting runs exceeding [`A11Y_MAX_CHARS`] into linked chunks after
/// computing full-run Unicode word starts once and rebasing them into each chunk.
#[doc(hidden)] pub fn push_chunked_line(line: Line, content: &str, out: &mut Vec<Line>) {
    push_chunked_line_with(line, content, &[], out);
}

fn push_chunked_line_with(
    mut line: Line,
    content: &str,
    extra_starts: &[usize],
    out: &mut Vec<Line>,
) {
    if line.lengths.len() <= A11Y_MAX_CHARS {
        merge_u8_starts(&mut line.word_starts, extra_starts);
        out.push(line);
        return;
    }
    let full = line
        .text
        .as_deref()
        .unwrap_or_else(|| content.get(line.range.clone()).unwrap_or_default());
    let (vis_full, vis_lens) = strip_trailing_break(full, &line.lengths);
    let mut all_ws = full_word_starts(vis_full, vis_lens);
    if !extra_starts.is_empty() {
        all_ws.extend(extra_starts.iter().copied().filter(|&i| i > 0 && i < vis_lens.len()));
        all_ws.sort_unstable();
        all_ws.dedup();
    }
    if line.word_starts.first() == Some(&0) && !vis_lens.is_empty() && all_ws.first() != Some(&0) {
        all_ws.insert(0, 0);
    }
    let (mut c_start, mut t_start, mut ws_idx) = (0usize, 0usize, 0usize);
    while c_start < line.lengths.len() {
        let mut c_end = (c_start + A11Y_MAX_CHARS).min(line.lengths.len());
        if c_end < line.lengths.len() && let Some(raw) = &line.raw_offsets {
            let mut b = c_end;
            while b > c_start && raw[b] == raw[b - 1] {
                b -= 1;
            }
            if b > c_start {
                c_end = b;
            }
        }
        let chunk_lengths = line.lengths[c_start..c_end].to_vec();
        let chunk_bytes: usize = chunk_lengths.iter().map(|&n| usize::from(n)).sum();
        let t_end = (t_start + chunk_bytes).min(full.len());
        let (min_p, max_p) = line.positions[c_start..c_end]
            .iter()
            .zip(&line.widths[c_start..c_end])
            .fold((f32::INFINITY, f32::NEG_INFINITY), |(lo, hi), (&p, &w)| {
                (lo.min(p), hi.max(p + w.max(0.0)))
            });
        let (min_p, max_p) = if min_p.is_finite() { (min_p, max_p) } else { (0.0, 0.0) };
        let chunk_x0 = if line.rtl {
            line.rect[0] + line.rect[2] - max_p
        } else {
            line.rect[0] + min_p
        };
        let (range, text, raw_offsets) = match (&line.text, &line.raw_offsets) {
            (Some(s), Some(raw)) => (
                raw[c_start]..raw[c_end],
                Some(s.get(t_start..t_end).unwrap_or_default().to_owned()),
                Some(raw[c_start..=c_end].to_vec()),
            ),
            (Some(s), None) => (
                t_start..t_end,
                Some(s.get(t_start..t_end).unwrap_or_default().to_owned()),
                None,
            ),
            (None, _) => ((line.range.start + t_start)..(line.range.start + t_end), None, None),
        };
        let mut word_starts = Vec::new();
        while ws_idx < all_ws.len() && all_ws[ws_idx] < c_end {
            word_starts.push((all_ws[ws_idx] - c_start) as u8);
            ws_idx += 1;
        }
        out.push(Line {
            range,
            text,
            raw_offsets,
            rect: [chunk_x0, line.rect[1], (max_p - min_p).max(0.0), line.rect[3]],
            lengths: chunk_lengths,
            positions: line.positions[c_start..c_end]
                .iter()
                .map(|&p| (p - min_p).max(0.0))
                .collect(),
            widths: line.widths[c_start..c_end].to_vec(),
            word_starts,
            rtl: line.rtl,
            continues_line: c_start > 0 || line.continues_line,
            spelling_error: line.spelling_error, lang: line.lang,
        });
        (c_start, t_start) = (c_end, t_end);
    }
}

#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn push_piece_runs(
    p: crate::text::Piece<'_>,
    content: &str,
    pills: &[crate::text::PillChip],
    s: f32,
    origin: [f32; 2],
    blank_dx: f32,
    raw_clusters: &mut Vec<RawCluster>,
    out: &mut Vec<Line>,
) {
    let origin = [origin[0] + p.x / s, origin[1]];
    let first = out.len();
    let piece_pills = p.pills(pills);
    if !p.is_blank() {
        for li in p.line_range() {
            let Some(ln) = p.layout.get(li) else { break };
            if !push_bidi_line_runs(&p, ln, li, content, &piece_pills, s, origin, raw_clusters, out) {
                break;
            }
        }
    }
    if !p.is_whole() && out.len() == first {
        out.push(Line {
            range: p.start..p.start,
            text: None,
            raw_offsets: None,
            rect: [origin[0] + blank_dx, origin[1] + p.y / s, 0.0, p.height / s],
            lengths: Vec::new(),
            positions: Vec::new(),
            widths: Vec::new(),
            word_starts: Vec::new(),
            rtl: p.flow == crate::el::Flow::Rtl,
            continues_line: false,
            spelling_error: false, lang: None,
        });
    }
    finish_piece_newline(&p, content, first, true, true, out);
}

#[doc(hidden)] pub fn finish_piece_newline(
    p: &crate::text::Piece<'_>,
    content: &str,
    first: usize,
    included_last: bool,
    right_edge_rtl: bool,
    out: &mut Vec<Line>,
) {
    if p.is_whole() || !included_last { return; }
    let br = if content.as_bytes().get(p.end..p.end + 2) == Some(b"\r\n") {
        2
    } else if content.as_bytes().get(p.end) == Some(&b'\n') {
        1
    } else {
        return;
    };
    // Parley treats a `\r` at the end of a `\n`-split paragraph (`CRLF`) as a forced break that
    // adds a trailing empty `p.end..p.end` visual line; drop that spurious empty line before `\n`.
    if p.end > p.start
        && content.as_bytes().get(p.end - 1) == Some(&b'\r')
        && out.len() > first + 1
        && out.last().is_some_and(|l| l.range == (p.end..p.end))
    {
        out.pop();
    }
    if let Some(l) = out.last_mut() {
        l.range.end += br;
        if let Some(ref mut s) = l.text {
            s.push_str(if br == 2 { "\r\n" } else { "\n" });
        }
        if let Some(ref mut map) = l.raw_offsets {
            map.push(l.range.end);
        }
        l.lengths.push(br as u8);
        // On BiDi-split `TextRun`s (`right_edge_rtl = true`), RTL positions are measured from
        // `rect.x1` leftward so logical end is at `l.rect[2]`; on long-field `\x1frune-line`s
        // (`right_edge_rtl = false`), positions are measured from `rect.x0` rightward (`0.0`).
        l.positions.push(if l.rtl && !right_edge_rtl { 0.0 } else { l.rect[2] });
        l.widths.push(0.0);
    }
}

#[allow(clippy::too_many_arguments)]
fn push_bidi_line_runs(
    p: &crate::text::Piece<'_>,
    line: crate::text::LineView<'_>,
    li: usize,
    content: &str,
    piece_pills: &[crate::text::PillChip],
    s: f32,
    origin: [f32; 2],
    raw_clusters: &mut Vec<RawCluster>,
    out: &mut Vec<Line>,
) -> bool {
    let m = line.metrics();
    if !m.block_min_coord.is_finite() || !m.block_max_coord.is_finite() || m.block_max_coord < m.block_min_coord {
        return false;
    }
    let range = p.content(line.text_range().start)..p.content(line.text_range().end);
    if range.end > content.len() { return false; }
    let top = (p.y + m.block_min_coord) / s;
    let height = (m.block_max_coord - m.block_min_coord) / s;
    let line_start = m.inline_min_coord + m.offset;
    let line_x0 = origin[0] + line_start / s;
    let line_y0 = origin[1] + top;

    let mut max_right = line_start;
    let has_replaced = piece_pills.iter().any(|pill| pill.bare.as_deref().is_some_and(|b| b.replace.is_some()));
    let mut replaced_boxes: Vec<(std::ops::Range<usize>, f32, f32, Option<usize>)> = Vec::new();
    if has_replaced {
        for item in line.items() {
            if let crate::text::PositionedItem::InlineBox(ib) = item
                && let Some(k) = crate::text::replaced_pill_index(ib.id)
                && ib.box_data.inline_box.baseline.is_some()
                && let Some(pill) = piece_pills.get(k)
                && let Some(bare) = pill.bare.as_deref().filter(|b| b.replace.is_some())
            {
                let r = p.content(pill.start as usize)..p.content(pill.end as usize);
                if r.start < range.end && r.end <= range.end && !r.is_empty() {
                    max_right = max_right.max(ib.x + ib.width);
                    replaced_boxes.push((
                        r,
                        (ib.x - line_start) / s,
                        ib.width / s,
                        bare.label.is_some().then_some(k),
                    ));
                }
            }
        }
    }

    raw_clusters.clear();
    raw_clusters.reserve(range.len().min(A11Y_MAX_CHARS));
    for run in line.runs() {
        if has_replaced && crate::text::is_hidden_size(run.font_size()) {
            continue;
        }
        let mut cx = run.offset();
        for cl in run.visual_clusters() {
            let adv = cl.advance();
            let r = cl.text_range();
            let r = p.content(r.start)..p.content(r.end);
            let in_replaced = !replaced_boxes.is_empty()
                && replaced_boxes.iter().any(|(rr, _, _, _)| rr.start <= r.start && r.end <= rr.end);
            if !in_replaced && r.start < range.end && r.end <= range.end && !r.is_empty() {
                raw_clusters.push((r, (cx - line_start) / s, adv / s, cl.is_word_boundary(), cl.is_rtl(), None));
            }
            cx += adv;
            max_right = max_right.max(cx);
        }
    }
    let line_rtl = p.flow == crate::el::Flow::Rtl;
    for (r, vis_left, vis_w, label) in replaced_boxes {
        raw_clusters.push((r, vis_left, vis_w, true, line_rtl, label));
    }
    rune_core::sort::sort_by_u64_key_stable(raw_clusters, |(r, _, _, _, _, _)| r.start as u64);
    clear_whitespace_word_starts(
        raw_clusters,
        range.end,
        |c| &c.0,
        |c| c.3,
        |c| if c.5.is_none() { c.3 = false; },
        |s, e| content.get(s..e).is_none_or(rune_text::segmenter::is_word_segment),
    );

    if raw_clusters.is_empty() {
        let (mut lengths, mut positions, mut widths) = (Vec::new(), Vec::new(), Vec::new());
        if !range.is_empty() {
            push_span_chunks(content, range.clone(), 0.0, 0.0, &mut lengths, &mut positions, &mut widths);
        }
        out.push(Line {
            range,
            text: None,
            raw_offsets: None,
            rect: [line_x0, line_y0, (max_right - line_start).max(0.0) / s, height],
            lengths,
            positions,
            widths,
            word_starts: Vec::new(),
            rtl: line_rtl,
            continues_line: false,
            spelling_error: false, lang: None,
        });
        return true;
    }

    let mut cur_byte = range.start;
    let mut si = 0usize;
    let mut idx = 0usize;
    while idx < raw_clusters.len() {
        let run_rtl = raw_clusters[idx].4;
        let mut end_idx = idx + 1;
        while end_idx < raw_clusters.len() && raw_clusters[end_idx].4 == run_rtl {
            end_idx += 1;
        }
        let slice = &raw_clusters[idx..end_idx];
        let is_last_slice = end_idx == raw_clusters.len();
        let (mut min_x, mut max_x) = (f32::INFINITY, f32::NEG_INFINITY);
        for &(_, vis_left, vis_w, _, _, _) in slice {
            min_x = min_x.min(vis_left);
            max_x = max_x.max(vis_left + vis_w.max(0.0));
        }
        if !min_x.is_finite() { min_x = 0.0; max_x = 0.0; }
        let run_w = (max_x - min_x).max(0.0);

        let run_start = cur_byte;
        let has_label = slice.iter().any(|c| c.5.is_some());
        let cap = (slice.len() + usize::from(is_last_slice)).min(A11Y_MAX_CHARS + 1);
        let (mut lengths, mut positions, mut widths, mut word_starts) = (
            Vec::with_capacity(cap),
            Vec::with_capacity(cap),
            Vec::with_capacity(cap),
            Vec::new(),
        );

        if has_label {
            let mut spoken = String::new();
            let mut raw_offsets = Vec::new();
            let mut label_starts = Vec::new();
            for (r, vis_left, vis_w, _, _, label_pill) in slice {
                if r.end <= cur_byte { continue; }
                let pos = if run_rtl {
                    (max_x - (vis_left + vis_w.max(0.0))).max(0.0)
                } else {
                    (vis_left - min_x).max(0.0)
                };
                let span_start = r.start.max(cur_byte);
                if span_start > cur_byte {
                    let prev_end = positions.last().zip(widths.last()).map_or(0.0, |(&px, &pw)| px + pw);
                    push_spoken_chunks(
                        content,
                        cur_byte..span_start,
                        prev_end,
                        0.0,
                        &mut spoken,
                        &mut lengths,
                        &mut positions,
                        &mut widths,
                        &mut raw_offsets,
                    );
                }
                if let Some(lbl) = (*label_pill)
                    .and_then(|k| piece_pills.get(k))
                    .and_then(|pill| pill.bare.as_deref())
                    .and_then(|b| b.label.as_deref())
                {
                    let start_len = lengths.len();
                    if start_len > 0 && start_len < 256 && first_segment_is_word(lbl) {
                        label_starts.push(start_len as u8);
                    }
                    spoken.push_str(lbl);
                    if lbl.is_ascii() { lengths.resize(start_len + lbl.len(), 1); } else { lengths.extend(lbl.chars().map(|ch| ch.len_utf8() as u8)); }
                    let count = lengths.len() - start_len;
                    let cw = if count > 0 { vis_w.max(0.0) / count as f32 } else { 0.0 };
                    raw_offsets.resize(raw_offsets.len() + count, span_start);
                    positions.extend((0..count).map(|ci| pos + ci as f32 * cw));
                    widths.resize(widths.len() + count, cw);
                } else {
                    push_spoken_chunks(
                        content,
                        span_start..r.end,
                        pos,
                        *vis_w,
                        &mut spoken,
                        &mut lengths,
                        &mut positions,
                        &mut widths,
                        &mut raw_offsets,
                    );
                }
                cur_byte = r.end;
            }
            if is_last_slice && cur_byte < range.end {
                push_spoken_chunks(
                    content,
                    cur_byte..range.end,
                    run_w,
                    0.0,
                    &mut spoken,
                    &mut lengths,
                    &mut positions,
                    &mut widths,
                    &mut raw_offsets,
                );
                cur_byte = range.end;
            }
            raw_offsets.push(cur_byte);
            word_starts = rune_text::segmenter::word_starts_for_lengths(&spoken, &lengths);
            if !label_starts.is_empty() {
                word_starts.extend(label_starts);
                word_starts.sort_unstable();
                word_starts.dedup();
            }
            if (si > 0 || li > 0) && first_segment_is_word(&spoken) && word_starts.first() != Some(&0) {
                word_starts.insert(0, 0);
            }
            word_starts.retain(|&w| (w as usize) < lengths.len());
            out.push(Line {
                range: run_start..cur_byte,
                text: Some(spoken),
                raw_offsets: Some(raw_offsets),
                rect: [line_x0 + min_x, line_y0, run_w, height],
                lengths,
                positions,
                widths,
                word_starts,
                rtl: run_rtl,
                continues_line: si > 0,
                spelling_error: false, lang: None,
            });
        } else {
            for (r, vis_left, vis_w, wb, _, _) in slice {
                if r.end <= cur_byte { continue; }
                let pos = if run_rtl {
                    (max_x - (vis_left + vis_w.max(0.0))).max(0.0)
                } else {
                    (vis_left - min_x).max(0.0)
                };
                let mut span_start = r.start.max(cur_byte);
                if span_start > cur_byte {
                    let gap = span_start - cur_byte;
                    if let Some(last) = lengths.last_mut().filter(|l| usize::from(**l) + gap <= 255) {
                        *last += gap as u8;
                    } else if lengths.is_empty() && r.end - cur_byte <= 255 {
                        span_start = cur_byte;
                    } else {
                        let prev_end = positions.last().zip(widths.last()).map_or(0.0, |(&px, &pw)| px + pw);
                        push_span_chunks(content, cur_byte..span_start, prev_end, 0.0, &mut lengths, &mut positions, &mut widths);
                    }
                }
                if *wb && (si > 0 || li > 0 || !lengths.is_empty()) && lengths.len() < 256 {
                    word_starts.push(lengths.len() as u8);
                }
                push_span_chunks(content, span_start..r.end, pos, *vis_w, &mut lengths, &mut positions, &mut widths);
                cur_byte = r.end;
            }
            if is_last_slice && cur_byte < range.end {
                let tail = range.end - cur_byte;
                if let Some(last) = lengths.last_mut().filter(|l| usize::from(**l) + tail <= 255) {
                    *last += tail as u8;
                } else {
                    push_span_chunks(content, cur_byte..range.end, run_w, 0.0, &mut lengths, &mut positions, &mut widths);
                }
                cur_byte = range.end;
            }
            word_starts.retain(|&w| (w as usize) < lengths.len());
            out.push(Line {
                range: run_start..cur_byte,
                text: None,
                raw_offsets: None,
                rect: [line_x0 + min_x, line_y0, run_w, height],
                lengths,
                positions,
                widths,
                word_starts,
                rtl: run_rtl,
                continues_line: si > 0,
                spelling_error: false, lang: None,
            });
        }
        si += 1;
        idx = end_idx;
    }
    true
}

/// Whether `s`'s first UAX #29 word-bound segment satisfies `is_word_segment` (with an `O(1)`
/// visible-ASCII fast path).
pub(crate) fn first_segment_is_word(s: &str) -> bool {
    if let Some(&b) = s.as_bytes().first()
        && b < 0x80
        && !matches!(b, b' ' | b'\t' | b'\n' | b'\r' | 0x0b | 0x0c)
    {
        return true;
    }
    rune_text::segmenter::split_word_bound_indices(s)
        .next()
        .is_some_and(|(_, seg)| rune_text::segmenter::is_word_segment(seg))
}

/// Start character indices (`1..vis_lens.len()`) of labelled replaced inline images inside a
/// `Line` whose spoken `vis` text is aligned with `raw_offsets`.
pub(crate) fn labelled_image_word_starts(
    vis: &str,
    vis_lens: &[u8],
    raw_offsets: &[usize],
    labelled: &[(usize, usize, &str)],
) -> Vec<usize> {
    let mut out = Vec::new();
    let (mut i, mut text_pos) = (0usize, 0usize);
    while i < vis_lens.len() {
        let Some(&raw_start) = raw_offsets.get(i) else { break };
        let mut g_end = i + 1;
        while g_end < vis_lens.len() && raw_offsets.get(g_end).copied() == Some(raw_start) {
            g_end += 1;
        }
        let group_bytes: usize = vis_lens[i..g_end].iter().map(|&n| usize::from(n)).sum();
        if i > 0
            && let Some(group_text) = vis.get(text_pos..text_pos + group_bytes)
            && first_segment_is_word(group_text)
            && labelled.iter().any(|&(pa, pb, lbl)| pa <= raw_start && raw_start < pb && group_text == lbl)
        {
            out.push(i);
        }
        text_pos += group_bytes;
        i = g_end;
    }
    out
}

/// Clears `is_word_boundary` flags whose logical segment (including any skipped ignorable gap
/// before the next boundary or `line_end`) contains only whitespace or `Format` characters.
pub(super) fn clear_whitespace_word_starts<T>(
    clusters: &mut [T],
    line_end: usize,
    range_of: impl Fn(&T) -> &std::ops::Range<usize>,
    wb_of: impl Fn(&T) -> bool,
    clear_wb: impl Fn(&mut T),
    is_word: impl Fn(usize, usize) -> bool,
) {
    let mut i = 0;
    while i < clusters.len() {
        if !wb_of(&clusters[i]) {
            i += 1;
            continue;
        }
        let mut b_start = range_of(&clusters[i]).start;
        let mut b_end = range_of(&clusters[i]).end;
        let mut j = i + 1;
        while j < clusters.len() && !wb_of(&clusters[j]) {
            let r = range_of(&clusters[j]);
            b_start = b_start.min(r.start);
            b_end = b_end.max(r.end);
            j += 1;
        }
        let next_start = clusters.get(j).map_or(line_end, |c| range_of(c).start);
        b_end = b_end.max(next_start).min(line_end);
        if !is_word(b_start, b_end) {
            clear_wb(&mut clusters[i]);
        }
        i = j;
    }
}

#[allow(clippy::too_many_arguments)]
fn push_spoken_chunks(
    content: &str,
    span: std::ops::Range<usize>,
    pos: f32,
    width: f32,
    spoken: &mut String,
    lengths: &mut Vec<u8>,
    positions: &mut Vec<f32>,
    widths: &mut Vec<f32>,
    raw_offsets: &mut Vec<usize>,
) {
    let mut cur = span.start.min(content.len());
    let end = span.end.min(content.len());
    if cur < end {
        spoken.push_str(&content[cur..end]);
    }
    let mut first = true;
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
        if first {
            positions.push(pos);
            widths.push(width);
            first = false;
        } else {
            positions.push(pos + width);
            widths.push(0.0);
        }
        cur += step;
    }
}

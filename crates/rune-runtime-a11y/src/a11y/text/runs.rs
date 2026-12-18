//! Laid-out text runs and visual lines for accessibility: extracting per-character lengths,
//! positions, widths and word starts from Parley layouts, and mapping between drawn byte offsets
//! and `(line, character)` indices.

#[doc(hidden)] pub mod shaped;
#[doc(hidden)] pub mod slice;

use crate::text::TextFlow;
#[doc(hidden)] pub use shaped::{chunk_lines, push_chunked_line, strip_trailing_break};
use shaped::{A11Y_MAX_CHARS, RawCluster, finish_piece_newline, push_piece_runs};

#[doc(hidden)]
pub use crate::runtime::semantic::hooks::Line;

/// `content`'s BiDi-split `TextRun`s from `layout` (device px at `s`), placed from `origin` in points.
/// Each visual line splits at directional boundaries (`RightToLeft` runs measure positions from the
/// run's right edge) and links sibling runs of the same visual line with `continues_line`.
#[doc(hidden)] pub fn lines(layout: TextFlow<'_>, content: &str, pills: &[crate::text::PillChip], s: f32, origin: [f32; 2]) -> Vec<Line> {
    if let TextFlow::Custom(c) = layout {
        return custom_lines(c, content, s, origin);
    }
    let line_hint = match layout {
        TextFlow::Single(l) => l.len(),
        TextFlow::Columns(c) => c.layout.len(),
        TextFlow::Paragraphs(pl) => pl.paragraphs.len(),
        TextFlow::Custom(_) => 0,
    };
    let mut out = Vec::with_capacity(line_hint.min(A11Y_MAX_CHARS * 16));
    let mut raw_clusters: Vec<RawCluster> = Vec::new();
    let waiting = match layout {
        TextFlow::Paragraphs(pl) => pl.waiting_ascii(),
        TextFlow::Single(_) | TextFlow::Columns(_) | TextFlow::Custom(_) => None,
    };
    for p in layout.pieces() {
        if !p.shaped {
            let (TextFlow::Paragraphs(pl), Some(ascii)) = (layout, waiting) else { break };
            let mut ok = true;
            let handled = pl.for_each_waiting_a11y_line_with_advances(&p, |ls, le, pos, sw, col, tc, ms, ts, advs| {
                let has_prior = !out.is_empty();
                ok = push_waiting_ascii_line(content.get(ls..le).unwrap_or_default(), (ls, le), pos, ascii, Some((col, tc, ms, ts)), sw, advs, has_prior, content, s, origin, &mut out);
                ok
            });
            if !handled {
                let mut y_acc = pl.waiting_piece_base_y(&p);
                let mut at = p.start;
                for raw in content.get(p.start..p.end).unwrap_or_default().split('\n') {
                    let words = if at + raw.len() < p.end { raw.strip_suffix('\r').unwrap_or(raw) } else { raw };
                    let shaped = (p.flow != crate::el::Flow::Rtl && words.is_ascii())
                        .then(|| ascii.waiting_ltr_advances(words))
                        .flatten();
                    let x = pl.waiting_line_x_offset_with(&p, words, shaped.as_ref().map(|v| v.1));
                    let (ls, le, pos) = (at, at + words.len(), [x, y_acc.round() as f32]);
                    at += raw.len() + 1;
                    y_acc += f64::from(ascii.height);
                    let has_prior = !out.is_empty();
                    if !push_waiting_ascii_line(words, (ls, le), pos, ascii, None, false, shaped.as_ref().map(|v| &*v.0), has_prior, content, s, origin, &mut out) { ok = false; break; }
                }
            }
            if !ok { break; }
        } else {
            let blank_dx = layout.blank_line_layout_x(&p) / s;
            push_piece_runs(p, content, pills, s, origin, blank_dx, &mut raw_clusters, &mut out);
        }
    }
    out
}

/// The lines of a field the app lays out (`El::text_geometry`), placed from `origin` (points)
/// at the field's drawn scale `z`.
#[doc(hidden)] pub fn geometry_lines(g: &[crate::el::TextGeometryLine], content: &str, origin: [f32; 2], z: f32) -> Vec<Line> {
    let mut out = Vec::with_capacity(g.len());
    for l in g {
        let (Some(words), Some(&x0)) = (content.get(l.range.clone()), l.carets.first()) else { continue };
        let lengths = if words.is_ascii() { vec![1u8; words.len()] } else { words.chars().map(|c| c.len_utf8() as u8).collect() };
        let n = lengths.len();
        let at = |k: usize| l.carets.get(k).or(l.carets.last()).copied().unwrap_or(x0);
        let (vis_words, vis_lengths) = strip_trailing_break(words, &lengths);
        let mut word_starts = rune_text::segmenter::word_starts_for_lengths(vis_words, vis_lengths);
        if !out.is_empty() && vis_words.chars().next().is_some_and(|c| !c.is_whitespace()) && word_starts.first() != Some(&0) {
            word_starts.insert(0, 0);
        }
        push_chunked_line(Line {
            range: l.range.clone(), text: None, raw_offsets: None,
            rect: [origin[0] + l.rect[0] * z, origin[1] + l.rect[1] * z, l.rect[2] * z, l.rect[3] * z],
            lengths, positions: (0..n).map(|k| (at(k) - l.rect[0]) * z).collect(),
            widths: (0..n).map(|k| (at(k + 1) - at(k)) * z).collect(),
            word_starts, rtl: false, continues_line: false, spelling_error: false, lang: None,
        }, content, &mut out);
    }
    out
}

#[allow(clippy::too_many_arguments)]
pub(super) fn push_waiting_ascii_line(
    words: &str, (line_start, line_end): (usize, usize), [px, py]: [f32; 2], ascii: &crate::text::AsciiLine,
    mut tab: Option<(u32, u8, bool, f32)>, soft_wrap: bool, shaped_advs: Option<&[f32]>, has_prior_output: bool,
    content: &str, s: f32, origin: [f32; 2], out: &mut Vec<Line>,
) -> bool {
    let n = words.len();
    let (mut lengths, mut positions, mut widths) = (Vec::with_capacity(n + 1), Vec::with_capacity(n + 1), Vec::with_capacity(n + 1));
    let (mut cx, mut max_x, wb) = (px, 0.0f32, words.as_bytes());
    let after_str = soft_wrap.then(|| content.get(line_end..)).flatten();
    let after = after_str.and_then(|t| t.as_bytes().first().copied());
    let is_ascii_line = words.is_ascii() && after.is_none_or(|b| b < 0x80);
    if is_ascii_line {
        let shaped_slice = shaped_advs.filter(|a| a.len() == n);
        for (i, &b) in wb.iter().enumerate() {
            let adv = if b == b'\t' {
                let Some((col, tc, ms, ts)) = tab.as_mut() else { return false };
                let fill = if *ms && *tc > 1 { let st = u32::from(*tc); st - (*col % st) } else { 1 };
                *col = col.saturating_add(fill);
                let cell = ascii.advance[0];
                if fill <= 1 || cell <= 0.0 || !ts.is_finite() || *ts <= 0.0 { cell } else { cell + ((fill - 1) as f32 * (cell / *ts)) * *ts }
            } else if (0x20..0x7f).contains(&b) {
                if let Some((col, ..)) = tab.as_mut() { *col = col.saturating_add(1); }
                shaped_slice.map_or_else(|| ascii.exact_char_advance(b, wb.get(i + 1).copied().or(after)), |a| a[i])
            } else { return false };
            let (vis_left, vis_w) = ((cx - px) / s, adv / s);
            max_x = max_x.max(vis_left + vis_w.max(0.0));
            lengths.push(1);
            positions.push(vis_left.max(0.0));
            widths.push(vis_w);
            cx += adv;
        }
    } else if !ascii.for_each_waiting_char_advance(words, after_str, |_, blen, adv| {
        let Ok(blen_u8) = u8::try_from(blen) else { return false };
        let (vis_left, vis_w) = ((cx - px) / s, adv / s);
        max_x = max_x.max(vis_left + vis_w.max(0.0));
        lengths.push(blen_u8);
        positions.push(vis_left.max(0.0));
        widths.push(vis_w);
        cx += adv;
        true
    }) { return false; }
    let mut word_starts = if is_ascii_line { rune_text::segmenter::non_complex_word_starts(words, n) } else { rune_text::segmenter::word_starts_for_lengths(words, &lengths) };
    if has_prior_output && words.chars().next().is_some_and(|c| !c.is_whitespace()) && word_starts.first() != Some(&0) {
        word_starts.insert(0, 0);
    }
    let br = if soft_wrap { 0 } else if content.as_bytes().get(line_end..line_end + 2) == Some(b"\r\n") { 2 } else { usize::from(content.as_bytes().get(line_end) == Some(&b'\n')) };
    if br > 0 {
        lengths.push(br as u8);
        positions.push(max_x);
        widths.push(0.0);
    }
    let [min_y, max_y] = ascii.box_bounds();
    let (top, height) = if min_y.is_finite() && max_y.is_finite() && max_y >= min_y {
        ((py + min_y) / s, (max_y - min_y) / s)
    } else {
        (py / s, ascii.height / s)
    };
    out.push(Line {
        range: line_start..(line_end + br), text: None, raw_offsets: None,
        rect: [origin[0] + px / s, origin[1] + top, max_x, height],
        lengths, positions, widths, word_starts, rtl: false, continues_line: false, spelling_error: false, lang: None,
    });
    true
}

/// Borrowed view over either an unelided display string or a virtual elided string
/// (`full[..head] + ellipsis + full[tail..]`), allowing drawn-line extraction over elided layouts
/// of any length (including `> 64 KiB`) without materializing the full elided buffer.
#[derive(Clone, Copy)]
#[doc(hidden)] pub enum DrawnText<'a> {
    Full(&'a str),
    Elided {
        full: &'a str,
        el: crate::runtime::Elision,
        ellipsis: &'a str,
    },
}

impl<'a> DrawnText<'a> {
    #[doc(hidden)] pub fn len(self) -> usize {
        match self {
            Self::Full(s) => s.len(),
            Self::Elided { full, el, ellipsis } => el.drawn_total_len(full, ellipsis),
        }
    }

    #[doc(hidden)] pub fn byte_at(self, i: usize) -> Option<u8> {
        match self {
            Self::Full(s) => s.as_bytes().get(i).copied(),
            Self::Elided { full, el, ellipsis } => el.drawn_byte_at(full, ellipsis, i),
        }
    }

    #[doc(hidden)] pub fn floor_char_boundary(self, i: usize) -> usize {
        match self {
            Self::Full(s) => s.floor_char_boundary(i.min(s.len())),
            Self::Elided { full, el, ellipsis } => el.drawn_floor_char_boundary(full, ellipsis, i),
        }
    }

    #[doc(hidden)] pub fn newline_bytes_at(self, i: usize) -> usize {
        match self {
            Self::Full(s) => {
                if s.as_bytes().get(i..i + 2) == Some(b"\r\n") {
                    2
                } else if s.as_bytes().get(i) == Some(&b'\n') {
                    1
                } else {
                    0
                }
            }
            Self::Elided { .. } => 0,
        }
    }

    #[doc(hidden)] pub fn get_slice(self, range: std::ops::Range<usize>) -> Option<std::borrow::Cow<'a, str>> {
        match self {
            Self::Full(s) => s.get(range).map(std::borrow::Cow::Borrowed),
            Self::Elided { full, el, ellipsis } => el.drawn_slice(full, ellipsis, range),
        }
    }
}

#[doc(hidden)] pub fn push_span_chunks(
    content: &str,
    span: std::ops::Range<usize>,
    pos: f32,
    width: f32,
    lengths: &mut Vec<u8>,
    positions: &mut Vec<f32>,
    widths: &mut Vec<f32>,
) {
    push_span_chunks_in(DrawnText::Full(content), span, pos, width, lengths, positions, widths);
}

fn push_span_chunks_in(
    content: DrawnText<'_>,
    span: std::ops::Range<usize>,
    pos: f32,
    width: f32,
    lengths: &mut Vec<u8>,
    positions: &mut Vec<f32>,
    widths: &mut Vec<f32>,
) {
    let mut cur = span.start.min(content.len());
    let end = span.end.min(content.len());
    let mut first = true;
    while cur < end {
        let rem = end - cur;
        let step = if rem <= 255 {
            rem
        } else {
            let cut = content.floor_char_boundary(cur + 255);
            if cut > cur { cut - cur } else { rem.min(255) }
        };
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

type VisualCluster = (std::ops::Range<usize>, f32, f32, bool);

#[doc(hidden)] pub fn build_visual_line(
    p: &crate::text::Piece<'_>,
    line: crate::text::LineView<'_>,
    content: DrawnText<'_>,
    s: f32,
    origin: [f32; 2],
) -> Option<Line> {
    let mut raw_clusters = Vec::new();
    build_visual_line_with(p, line, content, s, origin, &mut raw_clusters)
}

fn build_visual_line_with(
    p: &crate::text::Piece<'_>,
    line: crate::text::LineView<'_>,
    content: DrawnText<'_>,
    s: f32,
    origin: [f32; 2],
    raw_clusters: &mut Vec<VisualCluster>,
) -> Option<Line> {
    let m = line.metrics();
    let range = p.content(line.text_range().start)..p.content(line.text_range().end);
    if range.end > content.len() { return None; }
    raw_clusters.clear();
    raw_clusters.reserve(range.len().min(A11Y_MAX_CHARS));
    let line_rtl = p.flow == crate::el::Flow::Rtl;
    let line_start = m.inline_min_coord + m.offset;
    let mut max_right = line_start;
    for run in line.runs() {
        let mut cx = run.offset();
        for cl in run.visual_clusters() {
            let adv = cl.advance();
            let r = cl.text_range();
            let r = p.content(r.start)..p.content(r.end);
            if r.start < range.end && r.end <= range.end && !r.is_empty() {
                raw_clusters.push((r, (cx - line_start) / s, adv / s, cl.is_word_boundary()));
            }
            cx += adv;
            max_right = max_right.max(cx);
        }
    }
    rune_core::sort::sort_by_u64_key_stable(raw_clusters, |(r, _, _, _)| r.start as u64);
    let cap = (raw_clusters.len() + 1).min(A11Y_MAX_CHARS);
    let (mut lengths, mut positions, mut widths, mut word_starts) = (
        Vec::with_capacity(cap),
        Vec::with_capacity(cap),
        Vec::with_capacity(cap),
        Vec::new(),
    );
    let mut at = range.start;
    for (r, vis_pos, vis_w, wb) in raw_clusters.drain(..) {
        if r.end <= at { continue; }
        let start = r.start.max(at);
        if start > at {
            // Bytes a cluster skipped (an ignorable or BiDi mark) join the character before when
            // they fit in its u8 length, avoiding an extra zero-width character stop.
            let gap = start - at;
            if let Some(last) = lengths.last_mut().filter(|l| usize::from(**l) + gap <= 255) {
                *last += gap as u8;
            } else {
                let prev_end = positions.last().zip(widths.last()).map_or(0.0, |(&px, &pw)| px + pw);
                push_span_chunks_in(content, at..start, prev_end, 0.0, &mut lengths, &mut positions, &mut widths);
            }
        }
        if wb && !lengths.is_empty() && lengths.len() < 256 {
            word_starts.push(lengths.len() as u8);
        }
        push_span_chunks_in(content, start..r.end, vis_pos, vis_w, &mut lengths, &mut positions, &mut widths);
        at = r.end;
    }
    if at < range.end {
        let end_x = (max_right - line_start).max(0.0) / s;
        push_span_chunks_in(content, at..range.end, end_x, 0.0, &mut lengths, &mut positions, &mut widths);
    }
    word_starts.retain(|&w| (w as usize) < lengths.len());
    if !m.block_min_coord.is_finite() || !m.block_max_coord.is_finite() || m.block_max_coord < m.block_min_coord {
        return None;
    }
    let top = (p.y + m.block_min_coord) / s;
    let height = (m.block_max_coord - m.block_min_coord) / s;
    let rect = [origin[0] + line_start / s, origin[1] + top, (max_right - line_start).max(0.0) / s, height];
    Some(Line { range, text: None, raw_offsets: None, rect, lengths, positions, widths, word_starts, rtl: line_rtl, continues_line: false, spelling_error: false, lang: None })
}

#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn push_piece_lines_in(
    layout: TextFlow<'_>,
    p: crate::text::Piece<'_>,
    content: DrawnText<'_>,
    s: f32,
    origin: [f32; 2],
    band: Option<(f32, f32)>,
    max_out: usize,
    out: &mut Vec<Line>,
) {
    if out.len() >= max_out { return; }
    let blank_dx = layout.blank_line_layout_x(&p) / s;
    let origin = [origin[0] + p.x / s, origin[1]];
    let first = out.len();
    if p.is_blank() {
        if band.is_none_or(|(top_px, bot_px)| p.y + p.height >= top_px && p.y <= bot_px) {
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
            if let DrawnText::Full(s) = content {
                finish_piece_newline(&p, s, first, true, false, out);
            }
        }
        return;
    }
    let range = p.line_range();
    let total = range.end.min(p.layout.len());
    let start = range.start.min(total);
    let lo = match band {
        Some((top_px, _)) => {
            let (mut l, mut h) = (start, total);
            while l < h {
                let mid = l + (h - l) / 2;
                if p.layout.get(mid).is_some_and(|ln| p.y + ln.metrics().block_max_coord < top_px) {
                    l = mid + 1;
                } else {
                    h = mid;
                }
            }
            l
        }
        None => start,
    };
    out.reserve(total.saturating_sub(lo).min(max_out.saturating_sub(out.len())));
    let mut raw_clusters = Vec::new();
    let mut last_built = None;
    for li in lo..total {
        if out.len() >= max_out { break; }
        let Some(ln) = p.layout.get(li) else { break };
        if let Some((_, bot_px)) = band
            && p.y + ln.metrics().block_min_coord > bot_px
        {
            break;
        }
        if let Some(built) = build_visual_line_with(&p, ln, content, s, origin, &mut raw_clusters) {
            out.push(built);
            last_built = Some(li);
        } else {
            break;
        }
    }
    if !p.is_whole() && total == 0 && out.len() == first && out.len() < max_out
        && band.is_none_or(|(top_px, bot_px)| p.y + p.height >= top_px && p.y <= bot_px)
    {
        out.push(Line {
            range: p.start..p.start,
            text: None,
            raw_offsets: None,
            rect: [origin[0], origin[1] + p.y / s, 0.0, p.height / s],
            lengths: Vec::new(),
            positions: Vec::new(),
            widths: Vec::new(),
            word_starts: Vec::new(),
            rtl: p.flow == crate::el::Flow::Rtl,
            continues_line: false,
            spelling_error: false, lang: None,
        });
        if let DrawnText::Full(s) = content {
            finish_piece_newline(&p, s, first, true, false, out);
        }
        return;
    }
    if let DrawnText::Full(s) = content {
        finish_piece_newline(&p, s, first, total > 0 && last_built == Some(total - 1), false, out);
    }
}

#[inline]
fn finite_or_zero(v: f32) -> f32 {
    if v.is_finite() { v } else { 0.0 }
}

#[inline]
fn non_neg_finite(v: f32) -> f32 {
    if v.is_finite() { v.max(0.0) } else { 0.0 }
}

fn custom_line_x_span(line: &crate::text::MeasuredLine) -> (f32, f32) {
    if !line.clusters.is_empty() {
        let (mut lo, mut hi) = (f32::INFINITY, f32::NEG_INFINITY);
        for cl in &line.clusters {
            let cs = finite_or_zero(cl.x.start);
            let ce = finite_or_zero(cl.x.end);
            lo = lo.min(cs.min(ce));
            hi = hi.max(cs.max(ce));
        }
        if lo.is_finite() && hi.is_finite() {
            return (lo, hi);
        }
    }
    if !line.carets.is_empty() {
        let (mut lo, mut hi) = (f32::INFINITY, f32::NEG_INFINITY);
        for c in &line.carets {
            let x = finite_or_zero(c.x);
            lo = lo.min(x);
            hi = hi.max(x);
        }
        if lo.is_finite() && hi.is_finite() {
            return (lo, hi);
        }
    }
    (0.0, 0.0)
}

/// Whether `line`'s clusters or caret stops progress right-to-left in logical order.
fn custom_line_is_rtl(line: &crate::text::MeasuredLine) -> bool {
    let mut first: Option<(usize, f32, f32)> = None;
    let mut last: Option<(usize, f32, f32)> = None;
    let mut any_inverted = false;
    for cl in &line.clusters {
        if cl.bytes.is_empty() {
            continue;
        }
        let cs = finite_or_zero(cl.x.start);
        let ce = finite_or_zero(cl.x.end);
        if ce + 1e-4 < cs {
            any_inverted = true;
        }
        let (lo, hi) = (cs.min(ce), cs.max(ce));
        match first {
            Some((fb, flo, fhi)) if cl.bytes.start == fb => {
                first = Some((fb, flo.min(lo), fhi.max(hi)));
            }
            Some((fb, _, _)) if cl.bytes.start > fb => {}
            _ => first = Some((cl.bytes.start, lo, hi)),
        }
        match last {
            Some((lb, llo, lhi)) if cl.bytes.start == lb => {
                last = Some((lb, llo.min(lo), lhi.max(hi)));
            }
            Some((lb, _, _)) if cl.bytes.start < lb => {}
            _ => last = Some((cl.bytes.start, lo, hi)),
        }
    }
    if let (Some((fb, flo, fhi)), Some((lb, llo, lhi))) = (first, last) {
        if fb < lb {
            let fx = (flo + fhi) * 0.5;
            let lx = (llo + lhi) * 0.5;
            if (lx - fx).abs() > 1e-4 {
                return lx < fx;
            }
        } else if any_inverted {
            return true;
        }
    }
    if line.bytes.start < line.bytes.end && !line.carets.is_empty() {
        let caret_at = |byte: usize| {
            line.carets
                .iter()
                .find(|c| c.byte == byte && c.side == crate::text::CaretSide::Downstream)
                .or_else(|| line.carets.iter().find(|c| c.byte == byte))
                .map(|c| finite_or_zero(c.x))
        };
        if let (Some(sx), Some(ex)) = (caret_at(line.bytes.start), caret_at(line.bytes.end))
            && (ex - sx).abs() > 1e-4
        {
            return ex < sx;
        }
    }
    false
}

/// Number of line-ending bytes (`\r\n`, `\n`, or bare `\r` on a hard break) immediately following
/// `line.bytes.end` in `content` before `next_start` (or end of `content` for a trailing hard break).
fn custom_line_break_len(
    line: &crate::text::MeasuredLine,
    next_start: Option<usize>,
    content: DrawnText<'_>,
) -> usize {
    let end = line.bytes.end;
    let Some(limit) = next_start.map(|ns| ns.min(content.len())).or_else(|| {
        (line.end == crate::text::LineEnd::HardBreak).then_some(content.len())
    }) else {
        return 0;
    };
    if end >= limit {
        return 0;
    }
    match (content.byte_at(end), (end + 1 < limit).then(|| content.byte_at(end + 1)).flatten()) {
        (Some(b'\r'), Some(b'\n')) => 2,
        (Some(b'\n'), _) => 1,
        (Some(b'\r'), _) if line.end == crate::text::LineEnd::HardBreak => 1,
        _ => 0,
    }
}

/// Builds one accessible `Line` from `custom.measured.lines[idx]`, scaling provider logical points
/// by `custom.scale / s`, attaching any trailing hard line break, inferring visual RTL direction,
/// and mapping cluster geometry in `O(N)` (unioning overlapping or duplicate-byte cluster extents).
///
/// When `for_text_run` is `true` (`Role::TextRun`), word starts are computed and RTL positions are
/// measured from the run's right edge leftward; when `false` (long-field `\x1frune-line`), word
/// starts are skipped and positions are measured from the left edge rightward.
#[doc(hidden)] pub fn build_custom_line(
    custom: &crate::text::CustomTextLayout,
    idx: usize,
    content: &str,
    s: f32,
    origin: [f32; 2],
    for_text_run: bool,
) -> Option<Line> {
    build_custom_line_in(custom, idx, DrawnText::Full(content), s, origin, for_text_run)
}

#[doc(hidden)] pub fn build_custom_line_in(
    custom: &crate::text::CustomTextLayout,
    idx: usize,
    content: DrawnText<'_>,
    s: f32,
    origin: [f32; 2],
    for_text_run: bool,
) -> Option<Line> {
    let l = custom.measured.lines.get(idx)?;
    let words = content.get_slice(l.bytes.clone())?;
    let words = words.as_ref();
    let pt_scale = if s.is_finite() && s > 0.0 { custom.scale / s } else { 1.0 };
    let next_start = custom.measured.lines.get(idx + 1).map(|n| n.bytes.start);
    let br = custom_line_break_len(l, next_start, content);
    let ascii = words.is_ascii();
    let n = if ascii { words.len() } else { words.chars().count() };
    let cap = n + usize::from(br > 0);
    let mut lengths = if ascii {
        let mut v = Vec::with_capacity(cap);
        v.resize(n, 1u8);
        v
    } else {
        Vec::with_capacity(cap)
    };
    let (mut positions, mut widths) = (Vec::with_capacity(cap), Vec::with_capacity(cap));
    let (line_x0, line_x_hi) = custom_line_x_span(l);
    let adv_w = non_neg_finite(l.full_advance).max(non_neg_finite(l.advance));
    let line_w_pt = adv_w.max((line_x_hi - line_x0).max(0.0));
    let line_x1 = line_x0 + line_w_pt;
    let line_w = line_w_pt * pt_scale;
    let line_h = non_neg_finite(l.height) * pt_scale;
    let rtl = custom_line_is_rtl(l);

    let clusters = &l.clusters;
    let sorted_disjoint = clusters.iter().all(|c| !c.bytes.is_empty())
        && clusters.windows(2).all(|w| w[0].bytes.end <= w[1].bytes.start);
    let merged: Vec<(usize, usize, f32, f32)> = if sorted_disjoint {
        Vec::new()
    } else {
        let mut spans: Vec<(usize, usize, f32, f32)> = Vec::with_capacity(clusters.len());
        for cl in clusters {
            if cl.bytes.is_empty() {
                continue;
            }
            let cs = finite_or_zero(cl.x.start);
            let ce = finite_or_zero(cl.x.end);
            spans.push((cl.bytes.start, cl.bytes.end, cs.min(ce), cs.max(ce)));
        }
        rune_core::sort::small_sort_unstable_by(&mut spans, |a, b| (a.0, a.1) < (b.0, b.1));
        let mut write = 0usize;
        for read in 0..spans.len() {
            let (start, end, lo, hi) = spans[read];
            if write > 0 && start < spans[write - 1].1 {
                let prev = &mut spans[write - 1];
                prev.1 = prev.1.max(end);
                prev.2 = prev.2.min(lo);
                prev.3 = prev.3.max(hi);
            } else {
                spans[write] = (start, end, lo, hi);
                write += 1;
            }
        }
        spans.truncate(write);
        spans
    };
    let mut ci = 0usize;
    let mut emitted_ci: Option<usize> = None;
    let mut push_at = |cursor_b: usize| {
        let matched = if sorted_disjoint {
            while ci < clusters.len() && clusters[ci].bytes.end <= cursor_b {
                ci += 1;
            }
            clusters.get(ci).filter(|cl| cl.bytes.start <= cursor_b).map(|cl| {
                let cs = finite_or_zero(cl.x.start);
                let ce = finite_or_zero(cl.x.end);
                (cs.min(ce), cs.max(ce))
            })
        } else {
            while ci < merged.len() && merged[ci].1 <= cursor_b {
                ci += 1;
            }
            merged.get(ci).filter(|s| s.0 <= cursor_b).map(|s| (s.2, s.3))
        };
        let (cx0, cw) = matched.map_or((0.0, 0.0), |(lo, hi)| {
            let span_w = (hi - lo).max(0.0);
            let pos = if rtl && for_text_run {
                (line_x1 - hi).max(0.0) * pt_scale
            } else {
                (lo - line_x0).max(0.0) * pt_scale
            };
            let first_in_span = emitted_ci != Some(ci);
            emitted_ci = Some(ci);
            (pos, if first_in_span { span_w * pt_scale } else { 0.0 })
        });
        positions.push(cx0);
        widths.push(cw);
    };
    if ascii {
        for cursor_b in l.bytes.start..l.bytes.end {
            push_at(cursor_b);
        }
    } else {
        let mut cursor_b = l.bytes.start;
        for ch in words.chars() {
            push_at(cursor_b);
            let len = ch.len_utf8();
            lengths.push(len as u8);
            cursor_b += len;
        }
    }
    let word_starts = if for_text_run {
        rune_text::segmenter::word_starts_for_lengths(words, &lengths)
    } else {
        Vec::new()
    };
    if br > 0 {
        lengths.push(br as u8);
        positions.push(if rtl && !for_text_run { 0.0 } else { line_w });
        widths.push(0.0);
    }
    Some(Line {
        range: l.bytes.start..(l.bytes.end + br),
        text: None,
        raw_offsets: None,
        rect: [
            origin[0] + line_x0 * pt_scale,
            origin[1] + finite_or_zero(l.top) * pt_scale,
            line_w,
            line_h,
        ],
        lengths,
        positions,
        widths,
        word_starts,
        rtl,
        continues_line: false,
        spelling_error: false, lang: None,
    })
}

fn custom_lines(custom: &crate::text::CustomTextLayout, content: &str, s: f32, origin: [f32; 2]) -> Vec<Line> {
    (0..custom.measured.lines.len())
        .filter_map(|idx| build_custom_line(custom, idx, content, s, origin, true))
        .collect()
}

/// End byte in `content` of `layout`'s last laid-out line (mapped through [`Piece::content`],
/// plus any paragraph-ending line break), in O(1) without building every line.
#[doc(hidden)] pub fn layout_end_byte(layout: TextFlow<'_>, content: &str) -> Option<usize> {
    if let TextFlow::Custom(c) = layout {
        return c.end_byte(content);
    }
    // Parley shapes an empty text as one space, so its caret has a line: that line ends at
    // byte 1 of nothing.
    if content.is_empty() || matches!(layout, TextFlow::Paragraphs(pl) if pl.paragraphs.is_empty()) {
        return Some(0);
    }
    let p = layout.piece_at(usize::MAX);
    let end = if !p.shaped {
        p.end
    } else if p.is_blank() || p.layout.is_empty() {
        if p.is_whole() { 0 } else { p.start }
    } else {
        let last_ix = p.line_range().end.min(p.layout.len()).checked_sub(1)?;
        let last_ln = p.layout.get(last_ix)?;
        p.content(last_ln.text_range().end)
    };
    if end > content.len() { return None; }
    let br = if p.is_whole() {
        0
    } else if content.as_bytes().get(p.end..p.end + 2) == Some(b"\r\n") {
        2
    } else if content.as_bytes().get(p.end) == Some(&b'\n') {
        1
    } else {
        0
    };
    let total = end + br;
    (total <= content.len()).then_some(total)
}

/// The line and character index of drawn byte `byte`.
#[doc(hidden)] pub fn position(lines: &[Line], byte: usize) -> Option<(usize, usize)> {
    let last = lines.len().checked_sub(1)?;
    let k = lines.iter().position(|l| byte < l.range.end).unwrap_or(last);
    let l = &lines[k];
    if let Some(map) = &l.raw_offsets {
        let c = map.partition_point(|&b| b < byte).min(l.lengths.len());
        return Some((k, c));
    }
    let mut at = l.range.start;
    for (c, len) in l.lengths.iter().enumerate() {
        if byte < at + *len as usize { return Some((k, c)); }
        at += *len as usize;
    }
    Some((k, l.lengths.len()))
}

/// Drawn byte at line `k`'s character `c`.
#[doc(hidden)] pub fn byte_at(lines: &[Line], k: usize, c: usize) -> Option<usize> {
    let l = lines.get(k)?;
    if let Some(map) = &l.raw_offsets {
        return map.get(c).copied().or_else(|| map.last().copied());
    }
    Some(l.range.start + l.lengths.iter().take(c).map(|&n| n as usize).sum::<usize>())
}

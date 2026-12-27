//! Direct line, caret, hit-test, and range-box queries over unshaped waiting ASCII paragraphs and
//! packed waiting runs (`!p.shaped && !p.is_blank()`).

use super::super::{
    Alignment, AsciiLine, BoundingBox, Flow, Hit, ParagraphLayout, Piece, count_newlines, lazy,
};

/// One visual line resolved inside a waiting paragraph or packed waiting run.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(in crate::paragraphs) struct WaitingLine {
    pub line: usize,
    pub start: usize,
    pub end: usize,
    pub y: f32,
    pub height: f32,
    pub box_top: f32,
    pub box_bottom: f32,
    pub caret_top: f32,
    pub caret_bottom: f32,
    pub soft_wrap_end: bool,
    pub start_col: u32,
    pub line_adv: f32,
    pub hanging: f32,
    /// Hanging indent before this visual line (device px; `0.0` on a source line's first).
    pub indent: f32,
    pub src_start: usize,
    pub src_end: usize,
}

#[derive(Clone, Copy)]
struct RtlCluster {
    byte: usize,
    x0: f32,
    x1: f32,
    rtl: bool,
}

#[inline]
pub(super) fn advance_range(ascii: &AsciiLine, line_bytes: &[u8], start: usize, end: usize) -> f32 {
    if !line_bytes.is_ascii() { return lazy::latin1_advance_sum(ascii, &line_bytes[start..end], line_bytes.get(end..)); }
    let mut sum = 0.0f32;
    for i in start..end {
        sum += ascii.char_advance(line_bytes[i], line_bytes.get(i + 1).copied());
    }
    sum
}

/// Maximum deferred `!can_shape` lines synchronously shaped per `range_boxes` / `inline_range_boxes` call.
pub(super) const MAX_RANGE_SHAPED_LINES: usize = 64;

/// Resolves single-line LTR selection endpoints in `f64` starting from `x0`, matching
/// `layout::cursor::selection::range_boxes_unclamped` (full-line `f32` advance vs `f64` cluster sum).
#[inline]
fn ltr_span_x(pl: &ParagraphLayout, p: &Piece<'_>, ascii: &AsciiLine, bytes: &[u8], ra: usize, rb: usize, is_last: bool, budget: &mut usize) -> (f32, f32) {
    if !bytes.is_ascii() { return lazy::latin1_span_x(ascii, bytes, ra, rb, pl.newline, |la| line_x_offset(pl, p, bytes, ascii, la)); }
    // Keep 1 slot reserved so a huge multi-line selection still shapes its trailing endpoint row
    // (partial or full). Skip the fallback cache when exhausted so intervening caret/hit queries
    // cannot alter selection geometry by warming or evicting `adv_cache`.
    let endpoint = is_last || ((ra > 0 || rb < bytes.len()) && ra < rb);
    let shaped = if endpoint || *budget > 1 { ascii.shaped_ltr_advances(bytes, Some(budget)) } else { None };
    let line_adv = shaped.as_ref().map_or_else(|| advance_range(ascii, bytes, 0, bytes.len()), |s| s.1);
    let x0 = line_x_offset(pl, p, bytes, ascii, line_adv);
    if ra >= rb { return trailing_newline_x(x0, line_adv, pl.newline); }
    let mut cx = f64::from(x0);
    if ra == 0 && rb == bytes.len() { return (x0, (cx + f64::from(line_adv)) as f32); }
    let mut xa = cx;
    for i in 0..rb {
        if i == ra { xa = cx; }
        let adv = shaped.as_ref().map_or_else(|| ascii.char_advance(bytes[i], bytes.get(i + 1).copied()), |s| s.0[i]);
        cx += f64::from(adv);
    }
    (xa as f32, cx as f32)
}

#[inline]
fn trailing_newline_x(x0: f32, line_adv: f32, newline: f32) -> (f32, f32) {
    let end = f64::from(x0) + f64::from(line_adv);
    (end as f32, (end + f64::from(newline)) as f32)
}

#[inline]
pub(super) fn waiting_base_y(pl: &ParagraphLayout, p: &Piece<'_>) -> f64 {
    f64::from(p.y) + f64::from(pl.paragraphs[p.index].y_frac)
}

#[inline]
fn line_top(base_y: f64, line: usize, h: f32) -> f32 {
    lazy::advance_waiting_y(base_y, line as u32, h).round() as f32
}

#[inline]
pub(super) fn make_waiting_line(
    line: usize,
    start: usize,
    end: usize,
    y: f32,
    height: f32,
    ascii: &AsciiLine,
    use_ascii_bounds: bool,
) -> WaitingLine {
    let (box_top, box_bottom, caret_top, caret_bottom) = if use_ascii_bounds {
        (
            y + ascii.box_bounds[0],
            y + ascii.box_bounds[1],
            y + ascii.caret_bounds[0],
            y + ascii.caret_bounds[1],
        )
    } else {
        (y, y + height, y, y + height)
    };
    WaitingLine { line, start, end, y, height, box_top, box_bottom, caret_top, caret_bottom, soft_wrap_end: false, start_col: 0, line_adv: 0.0, hanging: 0.0, indent: 0.0, src_start: start, src_end: end }
}

/// Resolves the waiting line holding document byte `at` (with `side` affinity) inside unshaped piece `p`.
pub(in crate::paragraphs) fn line_at(
    pl: &ParagraphLayout,
    p: &Piece<'_>,
    at: usize,
    side: crate::Affinity,
) -> Option<WaitingLine> {
    if pl.paragraphs[p.index].is_fixed_wrap() {
        return super::waiting_wrap::line_at(pl, p, at, side);
    }
    let lazy = pl.lazy.as_deref()?;
    let q = &pl.paragraphs[p.index];
    let ascii = &lazy.ascii;
    let h = ascii.height;
    if q.lines <= 1 {
        let height = if p.height > 0.0 { p.height } else { h };
        let use_ascii = (height - h).abs() <= 1e-3;
        return Some(make_waiting_line(0, p.start, p.end, p.y, height, ascii, use_ascii));
    }
    let len = lazy.content.len();
    let run_start = p.start.min(len);
    let run_end = p.end.min(len).max(run_start);
    let slice = lazy.content.slice(run_start..run_end);
    let b = slice.as_bytes();
    let mut rel = at.clamp(run_start, run_end) - run_start;
    if rel < b.len() && b[rel] == b'\n' && rel > 0 && b[rel - 1] == b'\r' {
        rel += 1;
    }
    let max_line = (q.lines as usize).saturating_sub(1);
    let line = count_newlines(&b[..rel]).min(max_line);
    let ls = b[..rel].iter().rposition(|&c| c == b'\n').map_or(0, |i| i + 1);
    let le = match b[rel..].iter().position(|&c| c == b'\n') {
        Some(off) => {
            let nl = rel + off;
            if nl > ls && b[nl - 1] == b'\r' { nl - 1 } else { nl }
        }
        None => b.len(),
    };
    let y = line_top(waiting_base_y(pl, p), line, h);
    Some(make_waiting_line(line, run_start + ls, run_start + le, y, h, ascii, true))
}

/// Resolves the `target`-th (0-based, clamped) waiting line inside unshaped piece `p`.
pub(in crate::paragraphs) fn line_nth(
    pl: &ParagraphLayout,
    p: &Piece<'_>,
    target: usize,
) -> Option<WaitingLine> {
    if pl.paragraphs[p.index].is_fixed_wrap() {
        return super::waiting_wrap::line_nth(pl, p, target);
    }
    let lazy = pl.lazy.as_deref()?;
    let q = &pl.paragraphs[p.index];
    let ascii = &lazy.ascii;
    let h = ascii.height;
    if q.lines <= 1 {
        let height = if p.height > 0.0 { p.height } else { h };
        let use_ascii = (height - h).abs() <= 1e-3;
        return Some(make_waiting_line(0, p.start, p.end, p.y, height, ascii, use_ascii));
    }
    let max_line = (q.lines as usize).saturating_sub(1);
    let target = target.min(max_line);
    let len = lazy.content.len();
    let run_start = p.start.min(len);
    let run_end = p.end.min(len).max(run_start);
    let slice = lazy.content.slice(run_start..run_end);
    let b = slice.as_bytes();
    let base_y = waiting_base_y(pl, p);
    let (mut line, mut ls) = (0usize, 0usize);
    for (i, &c) in b.iter().enumerate() {
        if c == b'\n' {
            if line == target {
                let le = if i > ls && b[i - 1] == b'\r' { i - 1 } else { i };
                let y = line_top(base_y, line, h);
                return Some(make_waiting_line(line, run_start + ls, run_start + le, y, h, ascii, true));
            }
            line += 1;
            ls = i + 1;
        }
    }
    let line = line.min(max_line);
    let y = line_top(base_y, line, h);
    Some(make_waiting_line(line, run_start + ls, run_end, y, h, ascii, true))
}

pub(super) fn line_x_offset(
    pl: &ParagraphLayout,
    p: &Piece<'_>,
    bytes: &[u8],
    ascii: &AsciiLine,
    line_adv: f32,
) -> f32 {
    let is_rtl = p.flow == Flow::Rtl;
    let Some(mw) = pl.max_width else {
        if is_rtl {
            let base_x = if pl.paragraphs[p.index].is_run() {
                (pl.width - line_adv).max(0.0)
            } else {
                p.x
            };
            return base_x + p.pad[0];
        }
        return p.x + p.pad[0];
    };
    let line_width = (mw - p.pad[0] - p.pad[1]).max(0.0);
    let trailing_spaces = bytes.iter().rev().take_while(|&&c| c == b' ').count();
    let raw_trailing = trailing_spaces as f32 * ascii.advance[0];
    let hanging = raw_trailing.min(line_adv - line_width).max(0.0);
    let mut offset = if is_rtl { -hanging } else { 0.0 };
    let free_space = line_width - line_adv + hanging;
    if free_space <= 0.0 {
        if is_rtl {
            offset += free_space;
        }
    } else {
        let line_align = if pl.align == Alignment::Justify {
            Alignment::Start
        } else {
            pl.align
        };
        match (line_align, is_rtl) {
            (Alignment::Left, _) | (Alignment::Start, false) | (Alignment::End, true) => {}
            (Alignment::Right, _) | (Alignment::Start, true) | (Alignment::End, false) => {
                offset += free_space;
            }
            (Alignment::Center, _) => offset += free_space * 0.5,
            (Alignment::Justify, _) => {}
        }
    }
    p.x + p.pad[0] + offset
}

/// Resolves exact UAX #9 visual cluster coordinates for a `Flow::Rtl` printable-ASCII line.
fn rtl_visual_clusters(
    pl: &ParagraphLayout,
    p: &Piece<'_>,
    bytes: &[u8],
    ascii: &AsciiLine,
) -> (f32, Vec<RtlCluster>) {
    if bytes.is_empty() {
        return (line_x_offset(pl, p, bytes, ascii, 0.0), Vec::new());
    }
    let data = crate::engine::unicode::UnicodeData::new();
    let mut bidi = crate::engine::bidi::BidiResolver::default();
    bidi.resolve(
        bytes.iter().map(|&b| {
            let ch = b as char;
            (ch, data.bidi_class(ch), data.bracket(ch))
        }),
        crate::engine::BaseDirection::Rtl,
        false,
    );
    let lvl_at = |i: usize| bidi.levels.get(i).copied().unwrap_or(crate::engine::BidiLevel::new(1));
    struct Run {
        start: usize,
        end: usize,
        level: crate::engine::BidiLevel,
    }
    let mut runs = Vec::new();
    let mut rs = 0usize;
    while rs < bytes.len() {
        let lvl = lvl_at(rs);
        let mut re = rs + 1;
        while re < bytes.len() && lvl_at(re) == lvl {
            re += 1;
        }
        runs.push(Run { start: rs, end: re, level: lvl });
        rs = re;
    }
    crate::engine::bidi::reorder_visual(&mut runs, |r| r.level);
    let mut raw: Vec<(usize, f32, bool)> = Vec::with_capacity(bytes.len());
    let mut line_adv = 0.0f32;
    for run in &runs {
        let rtl = run.level.is_rtl();
        if rtl {
            for i in (run.start..run.end).rev() {
                let adv = ascii.char_advance(bytes[i], None);
                raw.push((i, adv, true));
                line_adv += adv;
            }
        } else {
            for i in run.start..run.end {
                let next = (i + 1 < run.end).then(|| bytes[i + 1]);
                let adv = ascii.char_advance(bytes[i], next);
                raw.push((i, adv, false));
                line_adv += adv;
            }
        }
    }
    let x0 = line_x_offset(pl, p, bytes, ascii, line_adv);
    let mut cx = x0;
    let mut clusters = Vec::with_capacity(raw.len());
    for (byte, adv, rtl) in raw {
        clusters.push(RtlCluster { byte, x0: cx, x1: cx + adv, rtl });
        cx += adv;
    }
    (x0, clusters)
}

fn rtl_caret_x(clusters: &[RtlCluster], x0: f32, col: usize) -> f32 {
    let Some(first) = clusters.first() else { return x0 };
    let (first_x0, last_x1) = (first.x0, clusters.last().unwrap().x1);
    let mut prev: Option<(usize, f32, bool)> = None;
    let mut next: Option<(usize, f32, bool)> = None;
    for (idx, c) in clusters.iter().enumerate() {
        if c.byte + 1 == col {
            prev = Some((idx, if c.rtl { c.x0 } else { c.x1 }, c.rtl));
        }
        if c.byte == col {
            next = Some((idx, if c.rtl { c.x1 } else { c.x0 }, c.rtl));
        }
    }
    match (prev, next) {
        (Some((pi, p_trail, p_rtl)), Some((ni, n_lead, n_rtl))) => {
            if p_rtl == n_rtl {
                p_trail
            } else {
                let enclosing_rtl = pi > ni;
                if p_rtl == enclosing_rtl { p_trail } else { n_lead }
            }
        }
        (Some((_, p_trail, p_rtl)), None) => if p_rtl { p_trail } else { first_x0 },
        (None, Some((_, n_lead, n_rtl))) => if n_rtl { n_lead } else { last_x1 },
        (None, None) => x0,
    }
}

fn rtl_hit(
    clusters: &[RtlCluster],
    wl: WaitingLine,
    x0: f32,
    x: f32,
) -> (usize, crate::Affinity, Option<usize>) {
    let len = wl.end - wl.start;
    if clusters.is_empty() {
        return (wl.start, crate::Affinity::Downstream, None);
    }
    if clusters.iter().all(|c| c.rtl) {
        let (idx, aff) = if x <= x0 {
            (wl.end, if len == 0 { crate::Affinity::Downstream } else { crate::Affinity::Upstream })
        } else {
            let mut found = None;
            for c in clusters {
                if x <= c.x1 {
                    let adv = c.x1 - c.x0;
                    found = Some(if x - c.x0 <= adv * 0.5 {
                        (wl.start + c.byte + 1, crate::Affinity::Upstream)
                    } else {
                        (wl.start + c.byte, crate::Affinity::Downstream)
                    });
                    break;
                }
            }
            found.unwrap_or((wl.start, crate::Affinity::Downstream))
        };
        let aff = if idx == wl.start { crate::Affinity::Downstream } else { aff };
        let before = if aff == crate::Affinity::Upstream && idx > wl.start {
            Some(idx - 1)
        } else {
            None
        };
        return (idx, aff, before);
    }
    let (first_x0, last_x1) = (clusters[0].x0, clusters[clusters.len() - 1].x1);
    // Single O(n) pass over visual clusters: map each logical byte to its visual slot and track the
    // cluster directly under `x`.
    let mut vis_of = vec![usize::MAX; len];
    let mut hit_before = None;
    for (vi, c) in clusters.iter().enumerate() {
        vis_of[c.byte] = vi;
        if hit_before.is_none() && x >= c.x0 && x <= c.x1 {
            hit_before = Some(wl.start + c.byte);
        }
    }
    let cmp_stop = |a: (usize, f32), b: (usize, f32)| {
        a.1.total_cmp(&b.1).then_with(|| b.0.cmp(&a.0))
    };
    let mut min_stop: Option<(usize, f32)> = None;
    let mut max_stop: Option<(usize, f32)> = None;
    let mut left_stop: Option<(usize, f32)> = None;
    let mut right_stop: Option<(usize, f32)> = None;
    for b in 0..=len {
        let prev = b.checked_sub(1).and_then(|i| {
            let vi = vis_of[i];
            let c = clusters.get(vi)?;
            Some((vi, if c.rtl { c.x0 } else { c.x1 }, c.rtl))
        });
        let next = vis_of.get(b).and_then(|&vi| {
            let c = clusters.get(vi)?;
            Some((vi, if c.rtl { c.x1 } else { c.x0 }, c.rtl))
        });
        let sx = match (prev, next) {
            (Some((pi, p_trail, p_rtl)), Some((ni, n_lead, n_rtl))) => {
                if p_rtl == n_rtl || p_rtl == (pi > ni) { p_trail } else { n_lead }
            }
            (Some((_, p_trail, p_rtl)), None) => if p_rtl { p_trail } else { first_x0 },
            (None, Some((_, n_lead, n_rtl))) => if n_rtl { n_lead } else { last_x1 },
            (None, None) => x0,
        };
        let s = (b, sx);
        if min_stop.is_none_or(|m| cmp_stop(s, m).is_lt()) {
            min_stop = Some(s);
        }
        if max_stop.is_none_or(|m| cmp_stop(s, m).is_gt()) {
            max_stop = Some(s);
        }
        if sx < x && left_stop.is_none_or(|l| cmp_stop(s, l).is_gt()) {
            left_stop = Some(s);
        }
        if sx >= x && right_stop.is_none_or(|r| cmp_stop(s, r).is_lt()) {
            right_stop = Some(s);
        }
    }
    let (min_s, max_s) = (min_stop.expect("0..=len non-empty"), max_stop.expect("0..=len non-empty"));
    let chosen = if x <= min_s.1 {
        min_s.0
    } else if x >= max_s.1 {
        max_s.0
    } else if let (Some((lb, lx)), Some((rb, rx))) = (left_stop, right_stop) {
        if x - lx <= (rx - lx) * 0.5 { lb } else { rb }
    } else {
        max_s.0
    };
    let aff = if chosen > 0 && chosen >= len {
        crate::Affinity::Upstream
    } else {
        crate::Affinity::Downstream
    };
    let idx = wl.start + chosen;
    let before = hit_before.or_else(|| {
        if aff == crate::Affinity::Upstream && idx > wl.start {
            Some(idx - 1)
        } else {
            None
        }
    });
    (idx, aff, before)
}

fn line_x_at(
    pl: &ParagraphLayout,
    p: &Piece<'_>,
    wl: WaitingLine,
    at: usize,
) -> Option<f32> {
    if pl.paragraphs[p.index].is_fixed_wrap() {
        return super::waiting_wrap::line_x_at(pl, p, wl, at);
    }
    let lazy = pl.lazy.as_deref()?;
    let slice = lazy.content.slice(wl.start..wl.end);
    let bytes = slice.as_bytes();
    let col = at.clamp(wl.start, wl.end) - wl.start;
    if p.flow == Flow::Rtl {
        let (x0, clusters) = rtl_visual_clusters(pl, p, bytes, &lazy.ascii);
        return Some(rtl_caret_x(&clusters, x0, col));
    }
    if !bytes.is_ascii() { return Some(lazy::latin1_line_x_at(&lazy.ascii, bytes, None, col, |la| line_x_offset(pl, p, bytes, &lazy.ascii, la))); }
    let shaped = lazy.ascii.shaped_ltr_advances(bytes, None);
    let line_adv = shaped.as_ref().map_or_else(|| advance_range(&lazy.ascii, bytes, 0, bytes.len()), |s| s.1);
    let mut cx = line_x_offset(pl, p, bytes, &lazy.ascii, line_adv);
    for i in 0..col.min(bytes.len()) {
        cx += shaped.as_ref().map_or_else(|| lazy.ascii.char_advance(bytes[i], bytes.get(i + 1).copied()), |s| s.0[i]);
    }
    Some(cx)
}

pub(super) fn caret(
    pl: &ParagraphLayout,
    p: &Piece<'_>,
    at: usize,
    side: crate::Affinity,
    size: f32,
) -> Option<BoundingBox> {
    let wl = line_at(pl, p, at, side)?;
    let x = line_x_at(pl, p, wl, at)?;
    Some(BoundingBox::new(x, wl.caret_top, x + size, wl.caret_bottom))
}

pub(super) fn line_and_x(
    pl: &ParagraphLayout,
    p: &Piece<'_>,
    at: usize,
    side: crate::Affinity,
) -> Option<(usize, f32)> {
    let wl = line_at(pl, p, at, side)?;
    let x = line_x_at(pl, p, wl, at)?;
    Some((wl.line, x))
}

fn hit_on_line(
    pl: &ParagraphLayout,
    p: &Piece<'_>,
    wl: WaitingLine,
    x: f32,
) -> Option<(usize, crate::Affinity, Option<usize>)> {
    if pl.paragraphs[p.index].is_fixed_wrap() {
        return super::waiting_wrap::hit_on_line(pl, p, wl, x);
    }
    let lazy = pl.lazy.as_deref()?;
    let slice = lazy.content.slice(wl.start..wl.end);
    let bytes = slice.as_bytes();
    if p.flow == Flow::Rtl {
        let (x0, clusters) = rtl_visual_clusters(pl, p, bytes, &lazy.ascii);
        return Some(rtl_hit(&clusters, wl, x0, x));
    }
    if !bytes.is_ascii() { return Some(lazy::latin1_hit_on_line(&lazy.ascii, bytes, None, wl.start, wl.end, x, |la| line_x_offset(pl, p, bytes, &lazy.ascii, la))); }
    let shaped = lazy.ascii.shaped_ltr_advances(bytes, None);
    let line_adv = shaped.as_ref().map_or_else(|| advance_range(&lazy.ascii, bytes, 0, bytes.len()), |s| s.1);
    let x0 = line_x_offset(pl, p, bytes, &lazy.ascii, line_adv);
    if bytes.is_empty() || x <= x0 {
        return Some((wl.start, crate::Affinity::Downstream, None));
    }
    let mut cx = x0;
    for (i, &b) in bytes.iter().enumerate() {
        let adv = shaped.as_ref().map_or_else(|| lazy.ascii.char_advance(b, bytes.get(i + 1).copied()), |s| s.0[i]);
        if x <= cx + adv {
            return Some(if x - cx <= adv * 0.5 {
                (wl.start + i, crate::Affinity::Downstream, None)
            } else {
                (wl.start + i + 1, crate::Affinity::Upstream, Some(wl.start + i))
            });
        }
        cx += adv;
    }
    Some((wl.end, crate::Affinity::Upstream, Some(wl.end - 1)))
}

pub(super) fn hit_line(
    pl: &ParagraphLayout,
    p: &Piece<'_>,
    line: usize,
    x: f32,
) -> Option<(usize, crate::Affinity)> {
    let wl = line_nth(pl, p, line)?;
    let (index, side, _) = hit_on_line(pl, p, wl, x)?;
    Some((index, side))
}

pub(super) fn hit_point(pl: &ParagraphLayout, p: &Piece<'_>, x: f32, y: f32) -> Option<Hit> {
    let lazy = pl.lazy.as_deref()?;
    let n = (pl.paragraphs[p.index].lines as usize).max(1);
    let h = lazy.ascii.height;
    let base_y = waiting_base_y(pl, p);
    let target = if n <= 1 || !h.is_finite() || h <= 0.0 || y <= p.y {
        0
    } else {
        let raw = ((f64::from(y) - base_y) / f64::from(h)).floor();
        let mut idx = if raw.is_finite() {
            raw.clamp(0.0, (n - 1) as f64) as usize
        } else {
            0
        };
        if idx > 0 && y < line_top(base_y, idx, h) {
            idx -= 1;
        } else if idx + 1 < n && y >= line_top(base_y, idx + 1, h) {
            idx += 1;
        }
        idx
    };
    let wl = line_nth(pl, p, target)?;
    let (index, side, before) = hit_on_line(pl, p, wl, x)?;
    Some(Hit { index, side, before })
}

pub(super) fn line_span(
    pl: &ParagraphLayout,
    p: &Piece<'_>,
    start: usize,
    end: usize,
) -> Option<(f32, f32)> {
    let a = start.max(p.start);
    let b = end.min(p.end);
    if a >= b {
        return None;
    }
    let n = (pl.paragraphs[p.index].lines as usize).max(1);
    let mut first = line_at(pl, p, a, crate::Affinity::Downstream)?;
    if first.end <= a {
        if first.line + 1 >= n {
            return None;
        }
        first = line_nth(pl, p, first.line + 1)?;
    }
    if first.start >= b {
        return None;
    }
    let mut last = line_at(pl, p, b - 1, crate::Affinity::Downstream)?;
    if last.start >= b {
        if last.line == 0 {
            return None;
        }
        last = line_nth(pl, p, last.line - 1)?;
    }
    if last.line < first.line {
        return None;
    }
    Some((first.box_top, last.box_bottom.max(first.box_top)))
}

fn for_each_waiting_line(
    pl: &ParagraphLayout,
    p: &Piece<'_>,
    mut f: impl FnMut(WaitingLine, &[u8]),
) {
    if pl.paragraphs[p.index].is_fixed_wrap() {
        super::waiting_wrap::for_each_line(pl, p, f);
        return;
    }
    let Some(lazy) = pl.lazy.as_deref() else { return };
    let q = &pl.paragraphs[p.index];
    let n = (q.lines as usize).max(1);
    let ascii = &lazy.ascii;
    let len = lazy.content.len();
    let run_start = p.start.min(len);
    let run_end = p.end.min(len).max(run_start);
    let slice = lazy.content.slice(run_start..run_end);
    let bytes = slice.as_bytes();
    if n <= 1 {
        let h = if p.height > 0.0 { p.height } else { ascii.height };
        let use_ascii = (h - ascii.height).abs() <= 1e-3;
        f(make_waiting_line(0, run_start, run_end, p.y, h, ascii, use_ascii), bytes);
        return;
    }
    let h = ascii.height;
    let base_y = waiting_base_y(pl, p);
    let mut at = 0usize;
    let mut line_idx = 0usize;
    for raw in bytes.split(|&c| c == b'\n') {
        let raw_len = raw.len();
        let line_bytes = if at + raw_len < bytes.len() {
            raw.strip_suffix(b"\r").unwrap_or(raw)
        } else {
            raw
        };
        let doc_ls = run_start + at;
        let doc_le = doc_ls + line_bytes.len();
        let y = line_top(base_y, line_idx, h);
        f(make_waiting_line(line_idx, doc_ls, doc_le, y, h, ascii, true), line_bytes);
        at += raw_len + 1;
        line_idx += 1;
        if line_idx >= n {
            break;
        }
    }
}

fn rtl_merged_intervals(clusters: &[RtlCluster], rel_a: usize, rel_b: usize) -> Vec<(f32, f32)> {
    let mut intervals: Vec<(f32, f32)> = clusters
        .iter()
        .filter(|c| c.byte >= rel_a && c.byte < rel_b && c.x1 > c.x0)
        .map(|c| (c.x0, c.x1))
        .collect();
    rune_core::sort::small_sort_unstable_by(&mut intervals, |l, r| l.0.total_cmp(&r.0).is_lt());
    intervals.dedup_by(|&mut (x0, x1), last| {
        if x0 <= last.1 + 0.5 {
            last.1 = last.1.max(x1);
            true
        } else {
            false
        }
    });
    intervals
}

pub(super) fn push_range_boxes(
    pl: &ParagraphLayout,
    p: &Piece<'_>,
    a: usize,
    b: usize,
    out: &mut Vec<(BoundingBox, f32, usize)>,
    line_tops: &mut Vec<f64>,
    shape_budget: &mut usize,
) {
    if a >= b { return; }
    let Some(lazy) = pl.lazy.as_deref() else { return };
    let ascii = &lazy.ascii;
    let base_line = pl.paragraph_line_offset(p.index);
    let n = (pl.paragraphs[p.index].lines as usize).max(1);
    let (rtl, mut shaped_row) = (p.flow == Flow::Rtl, None);
    let has_following_para = p.index + 1 < pl.paragraphs.len();
    for_each_waiting_line(pl, p, |wl, line_bytes| {
        if wl.start >= b {
            return;
        }
        let has_nl = !wl.soft_wrap_end && ((wl.line + 1 < n) || has_following_para);
        let nl_selected = has_nl && a <= wl.end && wl.end < b;
        let sa = a.max(wl.start);
        let sb = b.min(wl.end);
        if sa >= sb && !nl_selected {
            return;
        }
        if rtl {
            let (x0, clusters) = rtl_visual_clusters(pl, p, line_bytes, ascii);
            let mut intervals = if sa < sb {
                rtl_merged_intervals(&clusters, sa - wl.start, sb - wl.start)
            } else {
                Vec::new()
            };
            if nl_selected {
                if let Some(first) = intervals.first_mut() {
                    first.0 -= pl.newline;
                } else {
                    intervals.push((x0 - pl.newline, x0));
                }
            }
            for (bx0, bx1) in intervals {
                if bx1 > bx0 {
                    out.push((
                        BoundingBox::new(bx0, wl.caret_top, bx1, wl.caret_bottom),
                        pl.blank_box[0] + wl.y,
                        base_line + wl.line,
                    ));
                    line_tops.push(f64::from(wl.box_top));
                }
            }
            return;
        }
        let is_last = b <= wl.end || (nl_selected && (b == wl.end + 1 || (b == wl.end + 2 && wl.end + 1 < lazy.content.len() && lazy.content.slice(wl.end..wl.end + 1) == "\r")));
        let (bx0, mut bx1) = if pl.paragraphs[p.index].is_fixed_wrap() {
            let Some((x0, la, xa, xb)) = super::waiting_wrap::range_x(pl, p, wl, sa.min(sb), sb, line_bytes, is_last, shape_budget, &mut shaped_row) else { return };
            if sa < sb { (xa, xb) } else { trailing_newline_x(x0, la, pl.newline) }
        } else {
            ltr_span_x(pl, p, ascii, line_bytes, sa - wl.start, sb.saturating_sub(wl.start), is_last, shape_budget)
        };
        if sa < sb && nl_selected {
            bx1 += pl.newline;
        }
        if bx1 > bx0 {
            out.push((
                BoundingBox::new(bx0, wl.caret_top, bx1, wl.caret_bottom),
                pl.blank_box[0] + wl.y,
                base_line + wl.line,
            ));
            line_tops.push(f64::from(wl.box_top));
        }
    });
}

pub(super) fn push_inline_boxes(
    pl: &ParagraphLayout,
    p: &Piece<'_>,
    a: usize,
    b: usize,
    out: &mut Vec<BoundingBox>,
    shape_budget: &mut usize,
) {
    if a >= b {
        return;
    }
    let Some(lazy) = pl.lazy.as_deref() else { return };
    let ascii = &lazy.ascii;
    let (rtl, mut shaped_row) = (p.flow == Flow::Rtl, None);
    for_each_waiting_line(pl, p, |wl, line_bytes| {
        if wl.start >= b {
            return;
        }
        let sa = a.max(wl.start);
        let sb = b.min(wl.end);
        if sa >= sb {
            return;
        }
        let base = wl.y + pl.blank_box[0];
        let (iy0, iy1) = (base - pl.blank_box[1], base + pl.blank_box[2].abs());
        let (y0, y1) = if iy0 < iy1 { (iy0, iy1) } else { (wl.caret_top, wl.caret_bottom) };
        if rtl {
            let (_, clusters) = rtl_visual_clusters(pl, p, line_bytes, ascii);
            for (bx0, bx1) in rtl_merged_intervals(&clusters, sa - wl.start, sb - wl.start) {
                if bx1 > bx0 {
                    out.push(BoundingBox::new(bx0, y0, bx1, y1));
                }
            }
            return;
        }
        let has_nl = !wl.soft_wrap_end && wl.end < lazy.content.len();
        let is_last = b <= wl.end || (has_nl && (b == wl.end + 1 || (b == wl.end + 2 && wl.end + 1 < lazy.content.len() && lazy.content.slice(wl.end..wl.end + 1) == "\r")));
        let (bx0, bx1) = if pl.paragraphs[p.index].is_fixed_wrap() {
            let Some((_, _, xa, xb)) = super::waiting_wrap::range_x(pl, p, wl, sa, sb, line_bytes, is_last, shape_budget, &mut shaped_row) else { return };
            (xa, xb)
        } else {
            ltr_span_x(pl, p, ascii, line_bytes, sa - wl.start, sb - wl.start, is_last, shape_budget)
        };
        if bx1 > bx0 {
            out.push(BoundingBox::new(bx0, y0, bx1, y1));
        }
    });
}

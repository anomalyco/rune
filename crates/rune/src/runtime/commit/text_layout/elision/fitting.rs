//! Fits single-line truncation and multi-line clamping to the available width.

use super::super::{Ink, Layout, Rc, TextSpec, TextSystem, line_alignment};
use super::{
    CutScratch, Elision, cut_bounds, has_pill_overlap, last_line_width,
    spec_elide_keys, spec_middle_options,
};

#[inline]
pub(in crate::runtime::commit::text_layout) fn is_blank_slice(s: &str) -> bool {
    if s.is_ascii() {
        s.bytes().all(|b| matches!(b, b' ' | b'\t'..=b'\r'))
    } else {
        s.chars().all(char::is_whitespace)
    }
}

fn pill_start_before(pills: &[crate::text::PillChip], at: usize) -> usize {
    let i = pills.partition_point(|p| (p.end as usize) <= at);
    if i < pills.len() && (pills[i].start as usize) < at { pills[i].start as usize } else { at }
}

fn pill_end_after(pills: &[crate::text::PillChip], at: usize, len: usize) -> usize {
    let i = pills.partition_point(|p| (p.end as usize) <= at);
    if i < pills.len() && (pills[i].start as usize) < at { (pills[i].end as usize).min(len) } else { at }
}

fn first_line_width(l: &Layout<Ink>) -> f32 {
    l.get(0).map_or(l.full_width(), |line| line.metrics().indent + line.metrics().advance)
}

#[allow(clippy::too_many_arguments)]
fn end_truncated<M>(
    text: &mut TextSystem,
    content: &str,
    bounds: &[usize],
    blank: &impl Fn(usize) -> bool,
    ellipsis_len: usize,
    max_w: f32,
    make: &mut M,
) -> Option<(Rc<Layout<Ink>>, Elision)>
where
    M: FnMut(&mut TextSystem, Elision) -> Rc<Layout<Ink>>,
{
    let n = bounds.len() - 1;
    if max_w > 0.0 && n <= 1 {
        return None;
    }
    let cut = |mut head: usize| {
        while head > 0 && blank(head - 1) { head -= 1; }
        Elision::new(bounds[head], content.len(), ellipsis_len)
    };
    let fits = |l: &Layout<Ink>| first_line_width(l) <= max_w + 0.5;
    let (lo, best) = search_elision(text, 0, n.saturating_sub(1), None, &cut, make, &fits);
    let pair = match best {
        Some((k, l, e)) if k == lo => (l, e),
        _ => {
            let e = if lo == 0 && max_w > 0.0 {
                Elision::new(bounds[1], content.len(), ellipsis_len)
            } else {
                cut(lo)
            };
            (make(text, e), e)
        }
    };
    Some(pair)
}

/// `spec`'s content cut to fit `max_w` device px with an ellipsis, keeping as many whole
/// graphemes as fit at the start, the end or both ends (half each, or a fixed trailing grapheme
/// count when configured via `El::truncate_middle_with`) as its `elide` says.
/// Whitespace graphemes beside the ellipsis are dropped whole (except the explicit tail preserved
/// by `MiddleTruncate::tail_graphemes`). For end truncation (including narrow-box fallback from a
/// fixed tail) in a non-zero box, the first grapheme is clipped rather than replaced by an
/// ellipsis (CSS Overflow 3 / Blink), returning `None` for a single-grapheme string so the caller
/// keeps and clips it as-is.
pub(in crate::runtime) fn truncated(text: &mut TextSystem, spec: &TextSpec, content: &str, scale: f32, max_w: f32) -> Option<(Rc<Layout<Ink>>, Elision)> {
    let mt = spec_middle_options(spec);
    let ellipsis = mt.map_or(Elision::ELLIPSIS, crate::text::MiddleTruncate::ellipsis_str);
    let ellipsis_len = ellipsis.len();
    let tail_graphemes = mt.and_then(|m| m.tail_graphemes);
    let keys = spec_elide_keys(spec, content, scale, 0, spec.elide() as usize, max_w, parley::Alignment::Start);
    if let Some((_, key)) = keys
        && let Some(hit) = text.get_elision(key)
    {
        return Some((hit.layout, Elision::new(hit.head, hit.tail, ellipsis_len)));
    }
    let pills = spec.cold.pills.as_slice();
    let bounds = cut_bounds(content, 0, content.len(), pills);
    let n = bounds.len() - 1;
    let blank = |g: usize| !has_pill_overlap(pills, bounds[g], bounds[g + 1]) && is_blank_slice(&content[bounds[g]..bounds[g + 1]]);
    let mut scratch = CutScratch::new(spec, content.len(), ellipsis_len);
    let input = spec.as_text_input_for(content, scale, false);
    let mut make = |text: &mut TextSystem, e: Elision| scratch.layout(text, spec, &input, e, ellipsis, scale, None, parley::Alignment::Start);
    let (layout, e) = if spec.elide() == crate::el::Elide::End || tail_graphemes == Some(0) {
        end_truncated(text, content, &bounds, &blank, ellipsis_len, max_w, &mut make)?
    } else if let Some(tail_g) = tail_graphemes {
        if tail_g >= n {
            end_truncated(text, content, &bounds, &blank, ellipsis_len, max_w, &mut make)?
        } else {
            let tail_idx = n - tail_g;
            let tail_b = bounds[tail_idx];
            let e0 = Elision::new(0, tail_b, ellipsis_len);
            let l0 = make(text, e0);
            if first_line_width(&l0) > max_w + 0.5 {
                end_truncated(text, content, &bounds, &blank, ellipsis_len, max_w, &mut make)?
            } else {
                let cut = |mut head: usize| {
                    while head > 0 && blank(head - 1) { head -= 1; }
                    Elision::new(bounds[head], tail_b, ellipsis_len)
                };
                let fits = |l: &Layout<Ink>| first_line_width(l) <= max_w + 0.5;
                let (lo, best) = search_elision(text, 0, tail_idx - 1, Some((0, l0, e0)), &cut, &mut make, &fits);
                match best {
                    Some((k, l, e)) if k == lo => (l, e),
                    _ => {
                        let e = cut(lo);
                        (make(text, e), e)
                    }
                }
            }
        }
    } else {
        let cut = |k: usize| {
            let (mut head, tail) = match spec.elide() {
                crate::el::Elide::Middle => (k - k / 2, k / 2),
                crate::el::Elide::Head => (0, k),
                crate::el::Elide::End => unreachable!(),
            };
            let mut tail = n - tail;
            while head > 0 && blank(head - 1) { head -= 1; }
            while tail < n && blank(tail) { tail += 1; }
            Elision::new(bounds[head], bounds[tail], ellipsis_len)
        };
        let fits = |l: &Layout<Ink>| first_line_width(l) <= max_w + 0.5;
        let (lo, best) = search_elision(text, 0, n, None, &cut, &mut make, &fits);
        match best {
            Some((k, l, e)) if k == lo => (l, e),
            _ => {
                let e = cut(lo);
                (make(text, e), e)
            }
        }
    };
    if let Some((shape, key)) = keys {
        text.insert_elision(
            key,
            shape,
            e.drawn_len(content.len()),
            crate::text::CachedElision { layout: layout.clone(), head: e.head, tail: e.tail },
        );
    }
    Some((layout, e))
}

fn all_lines_fit(l: &Layout<Ink>, lines: usize, max_w: f32) -> bool {
    l.len() <= lines
        && l.lines().all(|line| {
            let m = line.metrics();
            let room = (m.inline_max_coord - m.inline_min_coord).min(max_w);
            m.indent + m.advance - m.hanging_advance <= room + 0.5
        })
}

type ElisionBest = (usize, Rc<Layout<Ink>>, Elision);

fn search_elision<C, M, F>(
    text: &mut TextSystem,
    mut lo: usize,
    mut hi: usize,
    mut best: Option<ElisionBest>,
    cut: &C,
    make: &mut M,
    fits: &F,
) -> (usize, Option<ElisionBest>)
where
    C: Fn(usize) -> Elision,
    M: FnMut(&mut TextSystem, Elision) -> Rc<Layout<Ink>>,
    F: Fn(&Layout<Ink>) -> bool,
{
    while lo < hi {
        let mid = (lo + hi).div_ceil(2);
        let e = cut(mid);
        let l = make(text, e);
        if fits(&l) {
            lo = mid;
            best = Some((mid, l, e));
        } else {
            hi = mid - 1;
        }
    }
    (lo, best)
}

#[allow(clippy::too_many_arguments)]
fn clamp_end<M>(
    text: &mut TextSystem,
    content: &str,
    pills: &[crate::text::PillChip],
    full: &Layout<Ink>,
    lines: usize,
    max_w: f32,
    ellipsis_len: usize,
    make: &mut M,
) -> Option<(Rc<Layout<Ink>>, Elision)>
where
    M: FnMut(&mut TextSystem, Elision) -> Rc<Layout<Ink>>,
{
    // The cut falls in the last shown line or the next, whose first word may fill the last.
    let start = pill_start_before(pills, full.lines().nth(lines.min(full.len()).max(1) - 1)?.text_range().start.min(content.len()));
    let end = pill_end_after(pills, full.lines().nth(lines).map_or(content.len(), |l| l.text_range().end.min(content.len())), content.len());
    let bounds = cut_bounds(content, start, end, pills);
    let floor = pills.iter().filter(|p| p.end as usize <= start).map(|p| p.end as usize).max().unwrap_or(0);
    let blank = |g: usize| !has_pill_overlap(pills, bounds[g], bounds[g + 1]) && is_blank_slice(&content[bounds[g]..bounds[g + 1]]);
    let cut = |mut k: usize| {
        while k > 0 && blank(k - 1) { k -= 1; }
        let head = if k == 0 { floor + content[floor..start].trim_end().len() } else { bounds[k] };
        Elision::new(head, content.len(), ellipsis_len)
    };
    let fits = |l: &Layout<Ink>| l.len() <= lines && last_line_width(l, lines) <= max_w + 0.5;
    let (lo, best) = search_elision(text, 0, bounds.len() - 1, None, &cut, make, &fits);
    Some(match best {
        Some((k, l, e)) if k == lo => (l, e),
        _ => {
            let e = cut(lo);
            (make(text, e), e)
        }
    })
}

/// `spec`'s content wrapped at `max_w` device px and cut to at most `spec.max_lines` lines,
/// placing the ellipsis at the end, middle or start as `spec.elide()` asks, with as many whole
/// graphemes as fit within `max_w`, a word that wraps or overflows included. None when `full`
/// (the uncut layout) already fits. Whitespace and line breaks beside the ellipsis are dropped
/// (except an explicit tail preserved by `El::elide_middle_with`).
pub(in crate::runtime) fn clamped(text: &mut TextSystem, spec: &TextSpec, content: &str, scale: f32, max_w: f32, full: &Layout<Ink>) -> Option<(Rc<Layout<Ink>>, Elision)> {
    let lines = spec.max_lines as usize;
    let mt = spec_middle_options(spec);
    let ellipsis = mt.map_or(Elision::ELLIPSIS, crate::text::MiddleTruncate::ellipsis_str);
    let ellipsis_len = ellipsis.len();
    let tail_graphemes = mt.and_then(|m| m.tail_graphemes);
    let end_mode = spec.elide() == crate::el::Elide::End || tail_graphemes == Some(0);
    if lines == 0
        || if end_mode {
            full.len() <= lines && last_line_width(full, lines) <= max_w + 0.5
        } else {
            all_lines_fit(full, lines, max_w)
        }
    {
        return None;
    }
    let align = line_alignment(spec);
    let keys = spec_elide_keys(spec, content, scale, 1 + spec.elide() as u8, lines, max_w, align);
    if let Some((_, key)) = keys
        && let Some(hit) = text.get_elision(key)
    {
        return Some((hit.layout, Elision::new(hit.head, hit.tail, ellipsis_len)));
    }
    let pills = spec.cold.pills.as_slice();
    let mut scratch = CutScratch::new(spec, content.len(), ellipsis_len);
    let input = spec.as_text_input_for(content, scale, false);
    let mut make = |text: &mut TextSystem, e: Elision| scratch.layout(text, spec, &input, e, ellipsis, scale, Some(max_w), align);
    let (layout, e) = if end_mode {
        clamp_end(text, content, pills, full, lines, max_w, ellipsis_len, &mut make)?
    } else if let Some(tail_g) = tail_graphemes {
        let bounds = cut_bounds(content, 0, content.len(), pills);
        let n = bounds.len() - 1;
        if tail_g >= n {
            clamp_end(text, content, pills, full, lines, max_w, ellipsis_len, &mut make)?
        } else {
            let tail_idx = n - tail_g;
            let tail_b = bounds[tail_idx];
            let e0 = Elision::new(0, tail_b, ellipsis_len);
            let l0 = make(text, e0);
            let fits = |l: &Layout<Ink>| all_lines_fit(l, lines, max_w);
            if !fits(&l0) {
                clamp_end(text, content, pills, full, lines, max_w, ellipsis_len, &mut make)?
            } else {
                let blank = |g: usize| !has_pill_overlap(pills, bounds[g], bounds[g + 1]) && is_blank_slice(&content[bounds[g]..bounds[g + 1]]);
                let cut = |mut head: usize| {
                    while head > 0 && blank(head - 1) { head -= 1; }
                    Elision::new(bounds[head], tail_b, ellipsis_len)
                };
                let hi_max = tail_idx - 1;
                let (mut lo, mut best) = search_elision(text, 0, hi_max, Some((0, l0, e0)), &cut, &mut make, &fits);
                if lines > 1
                    && best.as_ref().is_none_or(|(_, l, _)| l.len() < lines)
                    && let Some(ws) = (1..tail_idx).find(|&g| blank(g) && !blank(g - 1))
                {
                    let k_h = ws + 2;
                    if k_h > lo && k_h <= hi_max {
                        let e = cut(k_h);
                        let l = make(text, e);
                        if fits(&l) {
                            (lo, best) = search_elision(text, k_h, hi_max, Some((k_h, l, e)), &cut, &mut make, &fits);
                        }
                    }
                }
                match best {
                    Some((k, l, e)) if k == lo => (l, e),
                    _ => {
                        let e = cut(lo);
                        (make(text, e), e)
                    }
                }
            }
        }
    } else {
        let bounds = cut_bounds(content, 0, content.len(), pills);
        let n = bounds.len() - 1;
        let blank = |g: usize| !has_pill_overlap(pills, bounds[g], bounds[g + 1]) && is_blank_slice(&content[bounds[g]..bounds[g + 1]]);
        let cut = |k: usize| {
            let (mut head, tail_keep) = match spec.elide() {
                crate::el::Elide::Middle => (k - k / 2, k / 2),
                crate::el::Elide::Head => (0, k),
                crate::el::Elide::End => unreachable!(),
            };
            let mut tail = n - tail_keep;
            while head > 0 && blank(head - 1) { head -= 1; }
            while tail < n && blank(tail) { tail += 1; }
            Elision::new(bounds[head], bounds[tail], ellipsis_len)
        };
        let fits = |l: &Layout<Ink>| all_lines_fit(l, lines, max_w);
        let hi_max = n.saturating_sub(1);
        let (mut lo, mut best) = search_elision(text, 0, hi_max, None, &cut, &mut make, &fits);
        // Joining head + ellipsis + tail before reaching a whitespace break can form one
        // unbreakable chunk that overflows `max_w` even though a slightly larger `k` past that
        // break wraps cleanly across `lines` lines. Probe just past the first/last whitespace
        // when stuck below `lines` lines.
        if lines > 1 && best.as_ref().is_none_or(|(_, l, _)| l.len() < lines) {
            let mut probes = [0usize; 2];
            let mut probe_len = 0usize;
            if spec.elide() == crate::el::Elide::Middle
                && let Some(ws) = (1..n).find(|&g| blank(g) && !blank(g - 1))
            {
                let k_h = (ws + 2).saturating_mul(2).saturating_sub(1);
                if k_h > lo && k_h <= hi_max {
                    probes[probe_len] = k_h;
                    probe_len += 1;
                }
            }
            if let Some(ws) = (0..n.saturating_sub(1)).rev().find(|&g| blank(g) && !blank(g + 1)) {
                let tail_need = (n - ws) + 1;
                let k_t = if spec.elide() == crate::el::Elide::Middle { tail_need.saturating_mul(2) } else { tail_need };
                if k_t > lo && k_t <= hi_max {
                    probes[probe_len] = k_t;
                    probe_len += 1;
                }
            }
            for &k_c in &probes[..probe_len] {
                if k_c <= lo { continue; }
                let e = cut(k_c);
                let l = make(text, e);
                if fits(&l) {
                    (lo, best) = search_elision(text, k_c, hi_max, Some((k_c, l, e)), &cut, &mut make, &fits);
                }
            }
        }
        match best {
            Some((k, l, e)) if k == lo => (l, e),
            _ => {
                let e = cut(lo);
                (make(text, e), e)
            }
        }
    };
    if let Some((shape, key)) = keys {
        text.insert_elision(
            key,
            shape,
            e.drawn_len(content.len()),
            crate::text::CachedElision { layout: layout.clone(), head: e.head, tail: e.tail },
        );
    }
    Some((layout, e))
}

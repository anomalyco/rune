//! Fits single-line truncation and multi-line clamping to the available width.

use crate::text::BrokenParagraph;
use super::super::{Rc, TextSpec, TextSystem, line_alignment};
use super::bounded;
use super::{
    CutScratch, Elision, cut_bounds, has_fewer_graphemes, has_pill_overlap, head_meets_min_px,
    head_prefix_meets_min_px,
    last_line_width, refine_middle_tail, resolve_middle_tail_idx, spec_elide_keys,
    spec_ellipsis_str, spec_middle_options,
};

fn head_width_px(
    text: &mut TextSystem,
    spec: &TextSpec,
    input: &crate::text::TextInput<'_>,
    head: usize,
    scale: f32,
) -> f32 {
    if head == 0 {
        return 0.0;
    }
    let mut s = CutScratch::new(spec, head, 0);
    let l = s.layout(
        text,
        spec,
        input,
        Elision::new(head, input.content.len(), 0),
        "",
        scale,
        None,
        crate::text::Alignment::Start,
    );
    first_line_width(&l)
}

#[inline]
#[doc(hidden)] pub fn is_blank_slice(s: &str) -> bool {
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

fn first_line_width(l: &BrokenParagraph) -> f32 {
    l.get(0).map_or(l.full_width(), |line| line.metrics().indent + line.metrics().advance)
}

type MakeLayout<'a> = dyn FnMut(&mut TextSystem, Elision) -> Rc<BrokenParagraph> + 'a;

#[allow(clippy::too_many_arguments)]
#[inline(never)]
fn end_truncated(
    text: &mut TextSystem,
    content: &str,
    bounds: &[usize],
    blank: &dyn Fn(usize) -> bool,
    ellipsis_len: usize,
    max_w: f32,
    make: &mut MakeLayout<'_>,
) -> Option<(Rc<BrokenParagraph>, Elision)> {
    let n = bounds.len() - 1;
    if max_w > 0.0 && n <= 1 {
        return None;
    }
    let cut = |mut head: usize| {
        while head > 0 && blank(head - 1) { head -= 1; }
        Elision::new(bounds[head], content.len(), ellipsis_len)
    };
    let fits = |l: &BrokenParagraph| first_line_width(l) <= max_w + 0.5;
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
#[doc(hidden)] pub fn truncated(text: &mut TextSystem, spec: &TextSpec, content: &str, scale: f32, max_w: f32) -> Option<(Rc<BrokenParagraph>, Elision)> {
    let mt = spec_middle_options(spec);
    let ellipsis = spec_ellipsis_str(spec);
    let ellipsis_len = ellipsis.len();
    let tail_graphemes = mt.as_ref().and_then(|m| m.base.tail_graphemes);
    let keys = spec_elide_keys(spec, content, scale, 0, spec.elide() as usize, max_w, crate::text::Alignment::Start);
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
    let mut make = |text: &mut TextSystem, e: Elision| scratch.layout(text, spec, &input, e, ellipsis, scale, None, crate::text::Alignment::Start);
    if mt.as_ref().is_some_and(|m| m.min_graphemes > n) {
        return None;
    }
    let (layout, e) = if spec.elide() == crate::el::Elide::End
        || tail_graphemes.is_some_and(|g| g == 0 || g >= n)
    {
        end_truncated(text, content, &bounds, &blank, ellipsis_len, max_w, &mut make)?
    } else if let Some(tail_idx) = resolve_middle_tail_idx(mt.as_ref(), content, &bounds) {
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
            let fits = |l: &BrokenParagraph| first_line_width(l) <= max_w + 0.5;
            let (lo, best) = search_elision(text, 0, tail_idx - 1, Some((0, l0, e0)), &cut, &mut make, &fits);
            let (l, e) = finish_elision(text, lo, best, &cut, &mut make);
            match refine_middle_tail(
                text, mt.as_ref(), content, &bounds, scale, l, e,
                |t, ce| Some(make(t, ce)), |layout| fits(layout),
                |t, hb| head_width_px(t, spec, &input, hb, scale),
            ) {
                Ok(Some(pair)) => pair,
                _ => end_truncated(text, content, &bounds, &blank, ellipsis_len, max_w, &mut make)?,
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
        let fits = |l: &BrokenParagraph| first_line_width(l) <= max_w + 0.5;
        let (lo, best) = search_elision(text, 0, n, None, &cut, &mut make, &fits);
        let (l, e) = finish_elision(text, lo, best, &cut, &mut make);
        if e.tail < content.len()
            && let Some(mt) = mt.as_ref()
            && mt.has_head_guard()
            && !head_meets_min_px(mt, bounds.binary_search(&e.head).unwrap_or(0), e.head, scale, |hb| {
                head_width_px(text, spec, &input, hb, scale)
            })
        {
            end_truncated(text, content, &bounds, &blank, ellipsis_len, max_w, &mut make)?
        } else {
            (l, e)
        }
    };
    text.ensure_layout_id(&layout);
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

fn all_lines_fit(l: &BrokenParagraph, lines: usize, max_w: f32) -> bool {
    l.len() <= lines
        && l.lines().all(|line| {
            let m = line.metrics();
            let room = (m.inline_max_coord - m.inline_min_coord).min(max_w);
            m.indent + m.advance - m.hanging_advance <= room + 0.5
        })
}

type ElisionBest = (usize, Rc<BrokenParagraph>, Elision);

#[inline(never)]
fn search_elision(
    text: &mut TextSystem,
    mut lo: usize,
    mut hi: usize,
    mut best: Option<ElisionBest>,
    cut: &dyn Fn(usize) -> Elision,
    make: &mut MakeLayout<'_>,
    fits: &dyn Fn(&BrokenParagraph) -> bool,
) -> (usize, Option<ElisionBest>) {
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
#[inline(never)]
fn clamp_end(
    text: &mut TextSystem,
    content: &str,
    pills: &[crate::text::PillChip],
    full: &BrokenParagraph,
    probe_end: usize,
    lines: usize,
    max_w: f32,
    ellipsis_len: usize,
    make: &mut MakeLayout<'_>,
) -> Option<(Rc<BrokenParagraph>, Elision)> {
    let limit = probe_end.min(content.len());
    // The cut falls in the last shown line or the next, whose first word may fill the last.
    let start = pill_start_before(pills, full.lines().nth(lines.min(full.len()).max(1) - 1)?.text_range().start.min(limit));
    let end = pill_end_after(pills, full.lines().nth(lines).map_or(limit, |l| l.text_range().end.min(limit)), content.len());
    let bounds = cut_bounds(content, start, end, pills);
    let floor = pills.iter().filter(|p| p.end as usize <= start).map(|p| p.end as usize).max().unwrap_or(0);
    let blank = |g: usize| !has_pill_overlap(pills, bounds[g], bounds[g + 1]) && is_blank_slice(&content[bounds[g]..bounds[g + 1]]);
    let cut = |mut k: usize| {
        while k > 0 && blank(k - 1) { k -= 1; }
        let head = if k == 0 { floor + content[floor..start].trim_end().len() } else { bounds[k] };
        Elision::new(head, content.len(), ellipsis_len)
    };
    let fits = |l: &BrokenParagraph| l.len() <= lines && last_line_width(l, lines) <= max_w + 0.5;
    let (lo, best) = search_elision(text, 0, bounds.len() - 1, None, &cut, make, &fits);
    Some(match best {
        Some((k, l, e)) if k == lo => (l, e),
        _ => {
            let e = cut(lo);
            (make(text, e), e)
        }
    })
}

#[inline(never)]
fn finish_elision(
    text: &mut TextSystem,
    lo: usize,
    best: Option<ElisionBest>,
    cut: &dyn Fn(usize) -> Elision,
    make: &mut MakeLayout<'_>,
) -> (Rc<BrokenParagraph>, Elision) {
    match best {
        Some((k, l, e)) if k == lo => (l, e),
        _ => {
            let e = cut(lo);
            (make(text, e), e)
        }
    }
}

#[allow(clippy::too_many_arguments)]
#[inline(never)]
fn clamp_middle_tail(
    text: &mut TextSystem,
    spec: &TextSpec,
    content: &str,
    pills: &[crate::text::PillChip],
    full: &BrokenParagraph,
    probe_end: usize,
    scale: f32,
    lines: usize,
    max_w: f32,
    input: &crate::text::TextInput<'_>,
    ellipsis: &str,
    tail_b: usize,
    mt: Option<&crate::text::MiddleTruncateOptions>,
    make: &mut MakeLayout<'_>,
) -> Option<(Rc<BrokenParagraph>, Elision)> {
    let ellipsis_len = ellipsis.len();
    let e0 = Elision::new(0, tail_b, ellipsis_len);
    let l0 = make(text, e0);
    let fits = |l: &BrokenParagraph| all_lines_fit(l, lines, max_w);
    if !fits(&l0) {
        return clamp_end(text, content, pills, full, probe_end, lines, max_w, ellipsis_len, make);
    }
    let mut budget = bounded::initial_byte_budget(spec, scale, max_w, lines);
    let ell_margin = bounded::ellipsis_margin(spec, scale, ellipsis);
    let head_end = if tail_b <= budget {
        tail_b
    } else {
        let mut prev_prefix_end = 0usize;
        loop {
            let (raw_end, hit_hard_break) = match bounded::hard_break_prefix_end(&content[..tail_b], lines, budget.min(tail_b)) {
                Some(hb) => (hb, true),
                None => (budget.min(tail_b), false),
            };
            let end = bounded::snap_prefix_end(&content[..tail_b], raw_end, spec);
            if end >= tail_b {
                break tail_b;
            }
            if end <= prev_prefix_end {
                break end;
            }
            prev_prefix_end = end;
            let trim_floor = pills.iter().filter(|p| p.end as usize <= end).map(|p| p.end as usize).max().unwrap_or(0);
            let trimmed_end = trim_floor + content[trim_floor..end].trim_end().len();
            let l_win = make(text, Elision::new(trimmed_end, tail_b, ellipsis_len));
            if !fits(&l_win)
                && (l_win.len() >= lines.saturating_add(2)
                    || (hit_hard_break && l_win.len() > lines)
                    || bounded::max_line_content_width(&l_win) > max_w + ell_margin)
            {
                break end;
            }
            budget = budget.max(end).saturating_mul(2);
        }
    };
    let bounds = cut_bounds(content, 0, head_end, pills);
    let head_n = bounds.len() - 1;
    let blank = |g: usize| !has_pill_overlap(pills, bounds[g], bounds[g + 1]) && is_blank_slice(&content[bounds[g]..bounds[g + 1]]);
    let cut = |mut head: usize| {
        while head > 0 && blank(head - 1) { head -= 1; }
        Elision::new(bounds[head], tail_b, ellipsis_len)
    };
    let hi_max = head_n.saturating_sub(1);
    let (mut lo, mut best) = search_elision(text, 0, hi_max, Some((0, l0, e0)), &cut, make, &fits);
    if lines > 1
        && best.as_ref().is_none_or(|(_, l, _)| l.len() < lines)
        && let Some(ws) = (1..head_n).find(|&g| blank(g) && !blank(g - 1))
    {
        let k_h = ws + 2;
        if k_h > lo && k_h <= hi_max {
            let e = cut(k_h);
            let l = make(text, e);
            if fits(&l) {
                (lo, best) = search_elision(text, k_h, hi_max, Some((k_h, l, e)), &cut, make, &fits);
            }
        }
    }
    let (l, e) = finish_elision(text, lo, best, &cut, make);
    match refine_middle_tail(
        text, mt, content, &bounds, scale, l, e,
        |t, ce| Some(make(t, ce)), |layout| fits(layout),
        |t, hb| head_width_px(t, spec, input, hb, scale),
    ) {
        Ok(Some(pair)) => Some(pair),
        _ => clamp_end(text, content, pills, full, probe_end, lines, max_w, ellipsis_len, make),
    }
}

#[allow(clippy::too_many_arguments)]
#[inline(never)]
fn clamp_head(
    text: &mut TextSystem,
    spec: &TextSpec,
    content: &str,
    pills: &[crate::text::PillChip],
    scale: f32,
    lines: usize,
    max_w: f32,
    ellipsis: &str,
    make: &mut MakeLayout<'_>,
) -> (Rc<BrokenParagraph>, Elision) {
    let ellipsis_len = ellipsis.len();
    let fits = |l: &BrokenParagraph| all_lines_fit(l, lines, max_w);
    let mut budget = bounded::initial_byte_budget(spec, scale, max_w, lines);
    let ell_margin = bounded::ellipsis_margin(spec, scale, ellipsis);
    let bounds = loop {
        if budget >= content.len() {
            break cut_bounds(content, 0, content.len(), pills);
        }
        let floor = content.len() - budget;
        let mut check_suffix = |raw: usize, hit_hb: bool| -> Result<Vec<usize>, usize> {
            let start = bounded::snap_suffix_start(content, raw, spec);
            let b = cut_bounds(content, start, content.len(), pills);
            if start == 0 {
                return Ok(b);
            }
            let n = b.len() - 1;
            let mut t = 0usize;
            while t < n && !has_pill_overlap(pills, b[t], b[t + 1]) && is_blank_slice(&content[b[t]..b[t + 1]]) {
                t += 1;
            }
            let l_win = make(text, Elision::new(0, b[t], ellipsis_len));
            if !fits(&l_win)
                && (l_win.len() >= lines.saturating_add(2)
                    || (hit_hb && l_win.len() > lines)
                    || bounded::max_line_content_width(&l_win) > max_w + ell_margin)
            {
                Ok(b)
            } else {
                Err(start)
            }
        };
        if let Some(hs) = bounded::hard_break_suffix_start(content, lines, floor)
            && let Ok(b) = check_suffix(hs, true)
        {
            break b;
        }
        match check_suffix(floor, false) {
            Ok(b) => break b,
            Err(start) => budget = budget.max(content.len() - start).saturating_mul(2),
        }
    };
    let n = bounds.len() - 1;
    let blank = |g: usize| !has_pill_overlap(pills, bounds[g], bounds[g + 1]) && is_blank_slice(&content[bounds[g]..bounds[g + 1]]);
    let cut = |k: usize| {
        let mut tail = n - k;
        while tail < n && blank(tail) { tail += 1; }
        Elision::new(0, bounds[tail], ellipsis_len)
    };
    let hi_max = n.saturating_sub(1);
    let (mut lo, mut best) = search_elision(text, 0, hi_max, None, &cut, make, &fits);
    if lines > 1
        && best.as_ref().is_none_or(|(_, l, _)| l.len() < lines)
        && let Some(ws) = (0..n.saturating_sub(1)).rev().find(|&g| blank(g) && !blank(g + 1))
    {
        let k_t = (n - ws) + 1;
        if k_t > lo && k_t <= hi_max {
            let e = cut(k_t);
            let l = make(text, e);
            if fits(&l) {
                (lo, best) = search_elision(text, k_t, hi_max, Some((k_t, l, e)), &cut, make, &fits);
            }
        }
    }
    finish_elision(text, lo, best, &cut, make)
}

#[allow(clippy::too_many_arguments)]
#[inline(never)]
fn clamp_middle_full(
    text: &mut TextSystem,
    content: &str,
    pills: &[crate::text::PillChip],
    lines: usize,
    max_w: f32,
    ellipsis_len: usize,
    make: &mut MakeLayout<'_>,
) -> (Rc<BrokenParagraph>, Elision) {
    let bounds = cut_bounds(content, 0, content.len(), pills);
    let n = bounds.len() - 1;
    let blank = |g: usize| !has_pill_overlap(pills, bounds[g], bounds[g + 1]) && is_blank_slice(&content[bounds[g]..bounds[g + 1]]);
    let cut = |k: usize| {
        let (mut head, tail_keep) = (k - k / 2, k / 2);
        let mut tail = n - tail_keep;
        while head > 0 && blank(head - 1) { head -= 1; }
        while tail < n && blank(tail) { tail += 1; }
        Elision::new(bounds[head], bounds[tail], ellipsis_len)
    };
    let fits = |l: &BrokenParagraph| all_lines_fit(l, lines, max_w);
    let hi_max = n.saturating_sub(1);
    let (mut lo, mut best) = search_elision(text, 0, hi_max, None, &cut, make, &fits);
    // Joining head + ellipsis + tail before reaching a whitespace break can form one
    // unbreakable chunk that overflows `max_w` even though a slightly larger `k` past that
    // break wraps cleanly across `lines` lines. Probe just past the first/last whitespace
    // when stuck below `lines` lines.
    if lines > 1 && best.as_ref().is_none_or(|(_, l, _)| l.len() < lines) {
        let mut probes = [0usize; 2];
        let mut probe_len = 0usize;
        if let Some(ws) = (1..n).find(|&g| blank(g) && !blank(g - 1)) {
            let k_h = (ws + 2).saturating_mul(2).saturating_sub(1);
            if k_h > lo && k_h <= hi_max {
                probes[probe_len] = k_h;
                probe_len += 1;
            }
        }
        if let Some(ws) = (0..n.saturating_sub(1)).rev().find(|&g| blank(g) && !blank(g + 1)) {
            let k_t = ((n - ws) + 1).saturating_mul(2);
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
                (lo, best) = search_elision(text, k_c, hi_max, Some((k_c, l, e)), &cut, make, &fits);
            }
        }
    }
    finish_elision(text, lo, best, &cut, make)
}

#[allow(clippy::too_many_arguments)]
#[inline(never)]
fn clamp_middle_even(
    text: &mut TextSystem,
    spec: &TextSpec,
    content: &str,
    pills: &[crate::text::PillChip],
    scale: f32,
    lines: usize,
    max_w: f32,
    ellipsis: &str,
    make: &mut MakeLayout<'_>,
) -> (Rc<BrokenParagraph>, Elision) {
    let ellipsis_len = ellipsis.len();
    let init = bounded::initial_byte_budget(spec, scale, max_w, lines);
    let mut head_budget = init;
    let mut tail_budget = init;
    let ell_margin = bounded::ellipsis_margin(spec, scale, ellipsis);
    let fits = |l: &BrokenParagraph| all_lines_fit(l, lines, max_w);
    loop {
        if head_budget.saturating_add(tail_budget) >= content.len() {
            return clamp_middle_full(text, content, pills, lines, max_w, ellipsis_len, make);
        }
        let head_end = bounded::snap_prefix_end(content, head_budget, spec);
        let tail_start = bounded::snap_suffix_start(content, content.len().saturating_sub(tail_budget), spec);
        if head_end >= tail_start {
            return clamp_middle_full(text, content, pills, lines, max_w, ellipsis_len, make);
        }
        let head_bounds = cut_bounds(content, 0, head_end, pills);
        let tail_bounds = cut_bounds(content, tail_start, content.len(), pills);
        let head_n = head_bounds.len() - 1;
        let tail_n = tail_bounds.len() - 1;
        let k_max = head_n.min(tail_n).saturating_mul(2);
        let head_blank = |g: usize| !has_pill_overlap(pills, head_bounds[g], head_bounds[g + 1]) && is_blank_slice(&content[head_bounds[g]..head_bounds[g + 1]]);
        let tail_blank = |g: usize| !has_pill_overlap(pills, tail_bounds[g], tail_bounds[g + 1]) && is_blank_slice(&content[tail_bounds[g]..tail_bounds[g + 1]]);
        let cut = |k: usize| {
            let (mut head, tail_keep) = (k - k / 2, k / 2);
            let mut tail = tail_n - tail_keep;
            while head > 0 && head_blank(head - 1) { head -= 1; }
            while tail < tail_n && tail_blank(tail) { tail += 1; }
            Elision::new(head_bounds[head], tail_bounds[tail], ellipsis_len)
        };
        if k_max > 0 {
            let l_max = make(text, cut(k_max));
            if !fits(&l_max)
                && (l_max.len() >= lines.saturating_add(2)
                    || bounded::max_line_content_width(&l_max) > 2.0 * max_w + ell_margin)
            {
                let hi_max = k_max.saturating_sub(1);
                let (mut lo, mut best) = search_elision(text, 0, hi_max, None, &cut, make, &fits);
                if lines > 1 && best.as_ref().is_none_or(|(_, l, _)| l.len() < lines) {
                    let mut probes = [0usize; 2];
                    let mut probe_len = 0usize;
                    if let Some(ws) = (1..head_n).find(|&g| head_blank(g) && !head_blank(g - 1)) {
                        let k_h = (ws + 2).saturating_mul(2).saturating_sub(1);
                        if k_h > lo && k_h <= hi_max {
                            probes[probe_len] = k_h;
                            probe_len += 1;
                        }
                    }
                    if let Some(ws) = (0..tail_n.saturating_sub(1)).rev().find(|&g| tail_blank(g) && !tail_blank(g + 1)) {
                        let k_t = ((tail_n - ws) + 1).saturating_mul(2);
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
                            (lo, best) = search_elision(text, k_c, hi_max, Some((k_c, l, e)), &cut, make, &fits);
                        }
                    }
                }
                return finish_elision(text, lo, best, &cut, make);
            }
        }
        head_budget = head_budget.max(head_end).saturating_mul(2);
        tail_budget = tail_budget.max(content.len() - tail_start).saturating_mul(2);
    }
}

/// `spec`'s content wrapped at `max_w` device px and cut to at most `spec.max_lines` lines,
/// placing the ellipsis at the end, middle or start as `spec.elide()` asks, with as many whole
/// graphemes as fit within `max_w`, a word that wraps or overflows included. None when `full`
/// (the uncut layout) already fits. Whitespace and line breaks beside the ellipsis are dropped
/// (except an explicit tail preserved by `El::elide_middle_with`).
#[doc(hidden)] pub fn clamped(text: &mut TextSystem, spec: &TextSpec, content: &str, scale: f32, max_w: f32, full: &BrokenParagraph) -> Option<(Rc<BrokenParagraph>, Elision)> {
    clamped_with_limit(text, spec, content, scale, max_w, full, content.len())
}

/// Like [`clamped`], when `full` was laid out from a bounded prefix `content[..probe_end]`.
#[doc(hidden)] pub fn clamped_with_limit(
    text: &mut TextSystem,
    spec: &TextSpec,
    content: &str,
    scale: f32,
    max_w: f32,
    full: &BrokenParagraph,
    probe_end: usize,
) -> Option<(Rc<BrokenParagraph>, Elision)> {
    let lines = spec.max_lines as usize;
    let mt = spec_middle_options(spec);
    let ellipsis = spec_ellipsis_str(spec);
    let ellipsis_len = ellipsis.len();
    let tail_graphemes = mt.as_ref().and_then(|m| m.base.tail_graphemes);
    let end_mode = spec.elide() == crate::el::Elide::End || tail_graphemes == Some(0);
    if lines == 0
        || mt.as_ref().is_some_and(|m| has_fewer_graphemes(content, m.min_graphemes))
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
    let mut scratch = CutScratch::new(spec, probe_end, ellipsis_len);
    let input = spec.as_text_input_for(content, scale, false);
    let mut make = |text: &mut TextSystem, e: Elision| scratch.layout(text, spec, &input, e, ellipsis, scale, Some(max_w), align);
    let (layout, e) = if end_mode {
        clamp_end(text, content, pills, full, probe_end, lines, max_w, ellipsis_len, &mut make)?
    } else if spec.elide() == crate::el::Elide::Head {
        clamp_head(text, spec, content, pills, scale, lines, max_w, ellipsis, &mut make)
    } else {
        match bounded::resolve_clamp_tail(content, spec, pills, mt.as_ref()) {
            bounded::ClampTail::EndFallback => {
                clamp_end(text, content, pills, full, probe_end, lines, max_w, ellipsis_len, &mut make)?
            }
            bounded::ClampTail::At(tail_b) => {
                clamp_middle_tail(text, spec, content, pills, full, probe_end, scale, lines, max_w, &input, ellipsis, tail_b, mt.as_ref(), &mut make)?
            }
            bounded::ClampTail::None => {
                let (l, e) = clamp_middle_even(text, spec, content, pills, scale, lines, max_w, ellipsis, &mut make);
                if e.tail < content.len() && let Some(mt) = mt.as_ref() && mt.has_head_guard()
                    && !head_prefix_meets_min_px(mt, content, e.head, scale, |hb| head_width_px(text, spec, &input, hb, scale))
                {
                    clamp_end(text, content, pills, full, probe_end, lines, max_w, ellipsis_len, &mut make)?
                } else {
                    (l, e)
                }
            }
        }
    };
    text.ensure_layout_id(&layout);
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

/// Moves an already-elided end-truncation or `max_lines` cut back so the last visible line plus
/// `reserve_px` (for [`El::ellipsis_el`](crate::El::ellipsis_el)) fit inside `max_w` device px.
/// Returns `None` when `cur_layout` already leaves enough room or `spec` is not end-elided.
#[allow(clippy::too_many_arguments)]
#[inline(never)]
#[doc(hidden)] pub fn trim_end_for_reserve(
    text: &mut TextSystem,
    spec: &TextSpec,
    content: &str,
    scale: f32,
    max_w: f32,
    reserve_px: f32,
    cur_layout: &BrokenParagraph,
    cur_elision: Elision,
) -> Option<(Rc<BrokenParagraph>, Elision)> {
    if spec.elide() != crate::el::Elide::End || reserve_px <= 0.0 || cur_elision.tail != content.len() {
        return None;
    }
    let target_w = (max_w - reserve_px).max(0.0);
    let ellipsis = spec_ellipsis_str(spec);
    let ellipsis_len = ellipsis.len();
    let keep_trailing_ws = ellipsis.ends_with(char::is_whitespace);
    let measure_last = |l: &BrokenParagraph, lines: usize| -> f32 {
        if keep_trailing_ws {
            l.lines().take(lines).last().map_or(0.0, |line| {
                let m = line.metrics();
                (m.inline_min_coord + m.indent + m.advance).max(0.0)
            })
        } else {
            last_line_width(l, lines)
        }
    };
    let pills = spec.cold.pills.as_slice();
    let head_cap = content.floor_char_boundary(cur_elision.head.min(content.len()));
    let input = spec.as_text_input_for(content, scale, false);
    if spec.truncate {
        if first_line_width(cur_layout) <= target_w + 0.5 {
            return None;
        }
        let bounds = cut_bounds(content, 0, head_cap, pills);
        let blank = |g: usize| !has_pill_overlap(pills, bounds[g], bounds[g + 1]) && is_blank_slice(&content[bounds[g]..bounds[g + 1]]);
        let mut scratch = CutScratch::new(spec, head_cap, ellipsis_len);
        let mut make = |text: &mut TextSystem, e: Elision| {
            scratch.layout(text, spec, &input, e, ellipsis, scale, None, crate::text::Alignment::Start)
        };
        let cut = |mut k: usize| {
            while k > 0 && blank(k - 1) { k -= 1; }
            Elision::new(bounds[k], content.len(), ellipsis_len)
        };
        let fits = |l: &BrokenParagraph| first_line_width(l) <= target_w + 0.5;
        let (lo, best) = search_elision(text, 0, bounds.len() - 1, None, &cut, &mut make, &fits);
        let (layout, e) = finish_elision(text, lo, best, &cut, &mut make);
        text.ensure_layout_id(&layout);
        return Some((layout, e));
    }
    let lines = spec.max_lines as usize;
    if lines == 0 || (cur_layout.len() <= lines && (cur_layout.len() < lines || measure_last(cur_layout, lines) <= target_w + 0.5)) {
        return None;
    }
    let align = line_alignment(spec);
    let last_start = cur_layout.lines().nth(lines.min(cur_layout.len()).max(1) - 1)?.text_range().start.min(head_cap);
    let start = pill_start_before(pills, content.floor_char_boundary(last_start));
    let end = head_cap.max(start);
    let bounds = cut_bounds(content, start, end, pills);
    let floor = pills.iter().filter(|p| p.end as usize <= start).map(|p| p.end as usize).max().unwrap_or(0);
    let blank = |g: usize| !has_pill_overlap(pills, bounds[g], bounds[g + 1]) && is_blank_slice(&content[bounds[g]..bounds[g + 1]]);
    let mut scratch = CutScratch::new(spec, end, ellipsis_len);
    let mut make = |text: &mut TextSystem, e: Elision| {
        scratch.layout(text, spec, &input, e, ellipsis, scale, Some(max_w), align)
    };
    let cut = |mut k: usize| {
        while k > 0 && blank(k - 1) { k -= 1; }
        let head = if k == 0 { floor + content[floor..start].trim_end().len() } else { bounds[k] };
        Elision::new(head, content.len(), ellipsis_len)
    };
    let fits = |l: &BrokenParagraph| l.len() <= lines && (l.len() < lines || measure_last(l, lines) <= target_w + 0.5);
    let (lo, best) = search_elision(text, 0, bounds.len() - 1, None, &cut, &mut make, &fits);
    let (layout, e) = finish_elision(text, lo, best, &cut, &mut make);
    text.ensure_layout_id(&layout);
    Some((layout, e))
}

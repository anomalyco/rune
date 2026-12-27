//! Truncation and multi-line clamping for provider-measured [`crate::text::CustomTextLayout`]
//! leaves (`truncated_custom`, `clamped_custom`), mirroring [`super::elision`] for Parley
//! `TextLayout::Single`.

use super::elision::{bounded, cut_bounds, has_fewer_graphemes, head_meets_min_px, head_prefix_meets_min_px, is_blank_slice, refine_middle_tail, resolve_middle_tail_idx, spec_middle_options};
use super::*;

fn custom_head_width_px(text: &TextSystem, spec: &TextSpec, input: &crate::text::TextInput<'_>, content_len: usize, head: usize, scale: f32) -> f32 {
    if head == 0 { return 0.0; }
    layout_cut_custom(text, spec, input, &mut String::new(), Elision::new(head, content_len, 0), "", crate::text::TextWidth::MaxContent, crate::text::PlainWrap::NoWrap, crate::text::Alignment::Start, scale).map_or(0.0, |l| custom_first_line_width(&l))
}

#[derive(Clone, Copy)]
struct EllipsisSpec {
    len: usize,
    ascii: bool,
}

impl EllipsisSpec {
    #[inline]
    const fn elision(self, head: usize, tail: usize) -> Elision {
        Elision::new(head, tail, self.len).with_ascii_ellipsis(self.ascii)
    }
}

enum CustomElideOutcome {
    /// Produced an elided layout and cut record.
    Elided(Rc<crate::text::CustomTextLayout>, Elision),
    /// Intentionally left unelided (e.g. single-grapheme end truncation in a non-zero box).
    Unelided,
    /// The attached `TextMeasurer` declined a candidate containing this ellipsis string.
    Declined,
}

#[inline]
fn is_line_break(c: char) -> bool {
    matches!(c, '\n' | '\r' | '\u{000B}' | '\u{000C}' | '\u{0085}' | '\u{2028}' | '\u{2029}')
}

#[inline(never)]
fn try_ellipsis_fallbacks(
    primary: &str,
    run: &mut dyn FnMut(&str, EllipsisSpec) -> CustomElideOutcome,
) -> Option<(Rc<crate::text::CustomTextLayout>, Elision)> {
    match run(primary, EllipsisSpec { len: primary.len(), ascii: false }) {
        CustomElideOutcome::Elided(l, e) => return Some((l, e)),
        CustomElideOutcome::Unelided => return None,
        CustomElideOutcome::Declined => {}
    }
    if !primary.is_empty() && primary != Elision::ASCII_ELLIPSIS {
        match run(
            Elision::ASCII_ELLIPSIS,
            EllipsisSpec { len: Elision::ASCII_ELLIPSIS.len(), ascii: true },
        ) {
            CustomElideOutcome::Elided(l, e) => return Some((l, e)),
            CustomElideOutcome::Unelided => return None,
            CustomElideOutcome::Declined => {}
        }
    }
    if !primary.is_empty()
        && let CustomElideOutcome::Elided(l, e) = run("", EllipsisSpec { len: 0, ascii: false })
    {
        return Some((l, e));
    }
    None
}

#[inline]
fn line_advance_px(line: &crate::text::MeasuredLine, scale: f32) -> f32 {
    let adv = if line.advance.is_finite() { line.advance.max(0.0) } else { 0.0 };
    adv * scale
}

/// First visual line's advance in device px for a [`crate::text::CustomTextLayout`].
#[doc(hidden)] pub fn custom_first_line_width(c: &crate::text::CustomTextLayout) -> f32 {
    c.measured.lines.first().map_or(c.full_width, |line| line_advance_px(line, c.scale))
}

fn custom_last_line_width(c: &crate::text::CustomTextLayout, lines: usize) -> f32 {
    let n = c.measured.lines.len().min(lines);
    n.checked_sub(1).map_or(0.0, |i| line_advance_px(&c.measured.lines[i], c.scale))
}

fn custom_all_lines_fit(c: &crate::text::CustomTextLayout, lines: usize, max_w: f32) -> bool {
    c.measured.lines.len() <= lines
        && c.measured.lines.iter().all(|line| line_advance_px(line, c.scale) <= max_w + 0.5)
}

#[allow(clippy::too_many_arguments)]
fn layout_cut_custom(
    text: &TextSystem,
    spec: &TextSpec,
    input: &crate::text::TextInput<'_>,
    scratch: &mut String,
    e: Elision,
    ellipsis: &str,
    tw: crate::text::TextWidth,
    pw: crate::text::PlainWrap,
    align: crate::text::Alignment,
    scale: f32,
) -> Option<Rc<crate::text::CustomTextLayout>> {
    let content = input.content;
    let measure = |candidate: &str| {
        let cut_input = crate::text::TextInput {
            content: candidate,
            shape_key: None,
            ..*input
        };
        match text.try_layout_custom(&cut_input, tw, pw, align, spec.exact_lines, scale) {
            Some(TextLayout::Custom(c)) => Some(c),
            _ => None,
        }
    };
    if spec.redacted {
        let s = rune_core::zeroize::Zeroizing::new([&content[..e.head], ellipsis, &content[e.tail..]].concat());
        return measure(&s);
    }
    scratch.clear();
    scratch.push_str(&content[..e.head]);
    scratch.push_str(ellipsis);
    scratch.push_str(&content[e.tail..]);
    measure(scratch)
}

type CustomElisionBest = (usize, Rc<crate::text::CustomTextLayout>, Elision);
type MakeCustomLayout<'a> = dyn FnMut(Elision) -> Option<Rc<crate::text::CustomTextLayout>> + 'a;

#[inline(never)]
fn search_custom_elision(
    mut lo: usize,
    mut hi: usize,
    mut best: Option<CustomElisionBest>,
    cut: &dyn Fn(usize) -> Elision,
    make: &mut MakeCustomLayout<'_>,
    fits: &dyn Fn(&crate::text::CustomTextLayout) -> bool,
) -> Option<(usize, Option<CustomElisionBest>)> {
    while lo < hi {
        let mid = (lo + hi).div_ceil(2);
        let e = cut(mid);
        let l = make(e)?;
        if fits(&l) {
            lo = mid;
            best = Some((mid, l, e));
        } else {
            hi = mid - 1;
        }
    }
    Some((lo, best))
}

#[inline(never)]
fn end_truncated_custom(
    content: &str,
    bounds: &[usize],
    blank: &dyn Fn(usize) -> bool,
    ell: EllipsisSpec,
    max_w: f32,
    make: &mut MakeCustomLayout<'_>,
) -> CustomElideOutcome {
    let n = bounds.len() - 1;
    if max_w > 0.0 && n <= 1 {
        return CustomElideOutcome::Unelided;
    }
    let cut = |mut head: usize| {
        while head > 0 && blank(head - 1) {
            head -= 1;
        }
        ell.elision(bounds[head], content.len())
    };
    let fits = |l: &crate::text::CustomTextLayout| custom_first_line_width(l) <= max_w + 0.5;
    let Some((lo, best)) = search_custom_elision(0, n.saturating_sub(1), None, &cut, make, &fits)
    else {
        return CustomElideOutcome::Declined;
    };
    match best {
        Some((k, l, e)) if k == lo => CustomElideOutcome::Elided(l, e),
        _ => {
            let e = if lo == 0 && max_w > 0.0 {
                ell.elision(bounds[1], content.len())
            } else {
                cut(lo)
            };
            match make(e) {
                Some(l) => CustomElideOutcome::Elided(l, e),
                None => CustomElideOutcome::Declined,
            }
        }
    }
}

/// Custom-measurer counterpart of [`super::elision::truncated`]: cuts `content` to fit `max_w`
/// device px with an ellipsis, re-measuring candidates through the attached `TextMeasurer`.
/// If the measurer declines the primary ellipsis, falls back cleanly to `"..."` and then `""`.
#[doc(hidden)] pub fn truncated_custom(
    text: &TextSystem,
    spec: &TextSpec,
    content: &str,
    scale: f32,
    max_w: f32,
) -> Option<(Rc<crate::text::CustomTextLayout>, Elision)> {
    let mt = spec_middle_options(spec);
    let primary = mt.as_ref().map_or(Elision::ELLIPSIS, crate::text::MiddleTruncateOptions::ellipsis_str);
    let tail_graphemes = mt.as_ref().and_then(|m| m.base.tail_graphemes);
    let bounds = cut_bounds(content, 0, content.len(), &[]);
    let n = bounds.len() - 1;
    let blank = |g: usize| is_blank_slice(&content[bounds[g]..bounds[g + 1]]);
    let mut scratch = if spec.redacted {
        String::new()
    } else {
        String::with_capacity(content.len().min(4096) + primary.len().max(Elision::ASCII_ELLIPSIS.len()))
    };
    let input = spec.as_text_input_for(content, scale, false);
    let fits = |l: &crate::text::CustomTextLayout| custom_first_line_width(l) <= max_w + 0.5;
    try_ellipsis_fallbacks(primary, &mut |ellipsis: &str, ell: EllipsisSpec| {
        let mut make = |e: Elision| {
            layout_cut_custom(
                text,
                spec,
                &input,
                &mut scratch,
                e,
                ellipsis,
                crate::text::TextWidth::MaxContent,
                crate::text::PlainWrap::NoWrap,
                crate::text::Alignment::Start,
                scale,
            )
        };
        if mt.as_ref().is_some_and(|m| m.min_graphemes > n) { return CustomElideOutcome::Unelided; }
        let mh = |hb: usize| custom_head_width_px(text, spec, &input, content.len(), hb, scale);
        if spec.elide() == crate::el::Elide::End || tail_graphemes.is_some_and(|g| g == 0 || g >= n) {
            end_truncated_custom(content, &bounds, &blank, ell, max_w, &mut make)
        } else if let Some(tail_idx) = resolve_middle_tail_idx(mt.as_ref(), content, &bounds) {
            let tail_b = bounds[tail_idx];
            let e0 = ell.elision(0, tail_b);
            let Some(l0) = make(e0) else { return CustomElideOutcome::Declined; };
            if !fits(&l0) {
                end_truncated_custom(content, &bounds, &blank, ell, max_w, &mut make)
            } else {
                let cut = |mut head: usize| { while head > 0 && blank(head - 1) { head -= 1; } ell.elision(bounds[head], tail_b) };
                let Some((lo, best)) = search_custom_elision(0, tail_idx - 1, Some((0, l0, e0)), &cut, &mut make, &fits) else { return CustomElideOutcome::Declined; };
                let CustomElideOutcome::Elided(l, e) = finish_custom(lo, best, &cut, &mut make) else { return CustomElideOutcome::Declined; };
                match refine_middle_tail(&mut (), mt.as_ref(), content, &bounds, scale, l, e, |_, ce| make(ce), |layout| fits(layout), |_, hb| mh(hb)) {
                    Ok(Some((l, e))) => CustomElideOutcome::Elided(l, e),
                    Ok(None) => end_truncated_custom(content, &bounds, &blank, ell, max_w, &mut make),
                    Err(()) => CustomElideOutcome::Declined,
                }
            }
        } else {
            let cut = |k: usize| {
                let (mut head, tail) = match spec.elide() { crate::el::Elide::Middle => (k - k / 2, k / 2), crate::el::Elide::Head => (0, k), crate::el::Elide::End => unreachable!() };
                let mut tail = n - tail;
                while head > 0 && blank(head - 1) { head -= 1; }
                while tail < n && blank(tail) { tail += 1; }
                ell.elision(bounds[head], bounds[tail])
            };
            let Some((lo, best)) = search_custom_elision(0, n, None, &cut, &mut make, &fits) else { return CustomElideOutcome::Declined; };
            let CustomElideOutcome::Elided(l, e) = finish_custom(lo, best, &cut, &mut make) else { return CustomElideOutcome::Declined; };
            if e.tail < content.len() && let Some(mt) = mt.as_ref() && mt.has_head_guard() && !head_meets_min_px(mt, bounds.binary_search(&e.head).unwrap_or(0), e.head, scale, mh) {
                end_truncated_custom(content, &bounds, &blank, ell, max_w, &mut make)
            } else {
                CustomElideOutcome::Elided(l, e)
            }
        }
    })
}

fn custom_max_line_width(c: &crate::text::CustomTextLayout) -> f32 {
    c.measured.lines.iter().map(|line| line_advance_px(line, c.scale)).fold(0.0f32, f32::max)
}

#[allow(clippy::too_many_arguments)]
fn custom_probe_sufficient(
    c: &crate::text::CustomTextLayout,
    content: &str,
    prefix_end: usize,
    lines: usize,
    max_w: f32,
    margin: f32,
    end_mode: bool,
    hit_hard_break: bool,
    wrap_anywhere: bool,
) -> bool {
    let n = c.measured.lines.len();
    if end_mode {
        n >= lines.saturating_add(2)
            || (hit_hard_break && n > lines)
            || (n == lines + 1 && line_advance_px(&c.measured.lines[lines], c.scale) > max_w + margin)
            || (n == lines && custom_last_line_width(c, lines) > max_w + margin)
            || (n > 0
                && n < lines
                && custom_last_line_width(c, n) > max_w + margin
                && bounded::is_unbreakable_tail(&content[..prefix_end], &content[prefix_end..], wrap_anywhere))
    } else {
        n > lines
            || (n == lines && custom_last_line_width(c, lines) > max_w + margin)
            || (n > 0
                && n < lines
                && custom_last_line_width(c, n) > max_w + margin
                && bounded::is_unbreakable_tail(&content[..prefix_end], &content[prefix_end..], wrap_anywhere))
    }
}

/// Bounded probe layout through the attached `TextMeasurer` for `max_lines > 0` wrapped text.
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn try_layout_custom_clamped_probe(
    text: &TextSystem,
    spec: &TextSpec,
    content: &str,
    tw: crate::text::TextWidth,
    pw: crate::text::PlainWrap,
    align: crate::text::Alignment,
    scale: f32,
) -> Option<(Rc<crate::text::CustomTextLayout>, usize)> {
    let lines = spec.max_lines as usize;
    let base_input = spec.as_text_input_with(None, scale);
    let measure_prefix = |end: usize| {
        let slice = &content[..end];
        let cut_input = crate::text::TextInput {
            content: slice,
            shape_key: if end >= content.len() { base_input.shape_key } else { None },
            ..base_input
        };
        match text.try_layout_custom(&cut_input, tw, pw, align, spec.exact_lines, scale)? {
            TextLayout::Custom(c) => Some(c),
            _ => None,
        }
    };
    if lines == 0 || content.is_empty() {
        return Some((measure_prefix(content.len())?, content.len()));
    }
    let mt = spec_middle_options(spec);
    let end_mode = spec.elide() == crate::el::Elide::End || mt.and_then(|m| m.base.tail_graphemes) == Some(0);
    let mw = match tw {
        crate::text::TextWidth::AtMost(w) => w.max(0.0) * scale,
        crate::text::TextWidth::MinContent => 0.0,
        crate::text::TextWidth::MaxContent => {
            const MAX_CONTENT_THRESHOLD: usize = 4096;
            if content.len() <= MAX_CONTENT_THRESHOLD {
                return Some((measure_prefix(content.len())?, content.len()));
            }
            let mut budget = MAX_CONTENT_THRESHOLD;
            let wide_cap = 16_384.0 * scale.max(1.0);
            let mut prev_end = 0usize;
            loop {
                let raw_end = if end_mode {
                    bounded::hard_break_prefix_end(content, lines, budget.min(content.len()))
                        .unwrap_or_else(|| budget.min(content.len()))
                } else {
                    budget.min(content.len())
                };
                let end = bounded::ceil_grapheme_boundary(content, raw_end);
                let c = measure_prefix(end)?;
                if end >= content.len() || end <= prev_end || c.measured.lines.len() > lines || c.full_width > wide_cap {
                    return Some((c, end));
                }
                prev_end = end;
                budget = budget.max(end).saturating_mul(2);
            }
        }
    };
    let mut budget = bounded::initial_byte_budget(spec, scale, mw, lines);
    if content.len() <= budget {
        return Some((measure_prefix(content.len())?, content.len()));
    }
    let margin = bounded::overflow_margin(spec, scale);
    let mut prev_end = 0usize;
    loop {
        let (raw_end, hit_hb) = match bounded::hard_break_prefix_end(content, lines, budget.min(content.len())) {
            Some(hb) => (hb, true),
            None => (budget.min(content.len()), false),
        };
        let end = bounded::ceil_grapheme_boundary(content, raw_end);
        let c = measure_prefix(end)?;
        if end >= content.len()
            || end <= prev_end
            || custom_probe_sufficient(&c, content, end, lines, mw, margin, end_mode, hit_hb, spec.wrap_anywhere())
        {
            return Some((c, end));
        }
        prev_end = end;
        budget = budget.max(end).saturating_mul(2);
    }
}

#[inline(never)]
fn finish_custom(
    lo: usize,
    best: Option<CustomElisionBest>,
    cut: &dyn Fn(usize) -> Elision,
    make: &mut MakeCustomLayout<'_>,
) -> CustomElideOutcome {
    match best {
        Some((k, l, e)) if k == lo => CustomElideOutcome::Elided(l, e),
        _ => {
            let e = cut(lo);
            match make(e) {
                Some(l) => CustomElideOutcome::Elided(l, e),
                None => CustomElideOutcome::Declined,
            }
        }
    }
}

#[inline(never)]
fn clamp_end_custom(
    content: &str,
    full: &crate::text::CustomTextLayout,
    probe_end: usize,
    lines: usize,
    max_w: f32,
    ell: EllipsisSpec,
    make: &mut MakeCustomLayout<'_>,
) -> CustomElideOutcome {
    let limit = probe_end.min(content.len());
    let full_len = full.measured.lines.len();
    let Some(start_raw) =
        full.measured.lines.get(lines.min(full_len).max(1) - 1).map(|l| l.bytes.start)
    else {
        return CustomElideOutcome::Unelided;
    };
    let end_raw = full.measured.lines.get(lines).map_or(limit, |l| l.bytes.end);
    let start = content.floor_char_boundary(start_raw.min(limit));
    let end = content.ceil_char_boundary(end_raw.min(limit)).max(start);
    let bounds = cut_bounds(content, start, end, &[]);
    let blank = |g: usize| is_blank_slice(&content[bounds[g]..bounds[g + 1]]);
    let cut = |mut k: usize| {
        while k > 0 && blank(k - 1) {
            k -= 1;
        }
        let head = if k == 0 {
            // Preserve a preceding hard break when eliding at the start of an empty/capped line
            // (so `"a\n\nb".max_lines(2)` displays `"a\n…"` instead of `"a…"`).
            content[..start]
                .trim_end_matches(|c: char| c.is_whitespace() && !is_line_break(c))
                .len()
        } else {
            bounds[k]
        };
        ell.elision(head, content.len())
    };
    let fits = |l: &crate::text::CustomTextLayout| {
        l.measured.lines.len() <= lines && custom_last_line_width(l, lines) <= max_w + 0.5
    };
    let Some((lo, best)) = search_custom_elision(0, bounds.len() - 1, None, &cut, make, &fits)
    else {
        return CustomElideOutcome::Declined;
    };
    finish_custom(lo, best, &cut, make)
}

#[allow(clippy::too_many_arguments)]
#[inline(never)]
fn clamp_middle_tail_custom(
    text: &TextSystem,
    spec: &TextSpec,
    input: &crate::text::TextInput<'_>,
    content: &str,
    full: &crate::text::CustomTextLayout,
    probe_end: usize,
    scale: f32,
    lines: usize,
    max_w: f32,
    ellipsis: &str,
    ell: EllipsisSpec,
    tail_b: usize,
    mt: Option<&crate::text::MiddleTruncateOptions>,
    make: &mut MakeCustomLayout<'_>,
) -> CustomElideOutcome {
    let e0 = ell.elision(0, tail_b);
    let Some(l0) = make(e0) else {
        return CustomElideOutcome::Declined;
    };
    let fits = |l: &crate::text::CustomTextLayout| custom_all_lines_fit(l, lines, max_w);
    if !fits(&l0) {
        return clamp_end_custom(content, full, probe_end, lines, max_w, ell, make);
    }
    let mut budget = bounded::initial_byte_budget(spec, scale, max_w, lines);
    let ell_margin = bounded::ellipsis_margin(spec, scale, ellipsis);
    let head_end = if tail_b <= budget {
        tail_b
    } else {
        let mut prev_prefix_end = 0usize;
        loop {
            let (raw_end, hit_hb) = match bounded::hard_break_prefix_end(&content[..tail_b], lines, budget.min(tail_b)) {
                Some(hb) => (hb, true),
                None => (budget.min(tail_b), false),
            };
            let end = bounded::ceil_grapheme_boundary(&content[..tail_b], raw_end);
            if end >= tail_b {
                break tail_b;
            }
            if end <= prev_prefix_end {
                break end;
            }
            prev_prefix_end = end;
            let trimmed_end = content[..end].trim_end().len();
            let Some(l_win) = make(ell.elision(trimmed_end, tail_b)) else {
                return CustomElideOutcome::Declined;
            };
            if !fits(&l_win)
                && (l_win.measured.lines.len() >= lines.saturating_add(2)
                    || (hit_hb && l_win.measured.lines.len() > lines)
                    || custom_max_line_width(&l_win) > max_w + ell_margin)
            {
                break end;
            }
            budget = budget.max(end).saturating_mul(2);
        }
    };
    let bounds = cut_bounds(content, 0, head_end, &[]);
    let head_n = bounds.len() - 1;
    let blank = |g: usize| is_blank_slice(&content[bounds[g]..bounds[g + 1]]);
    let cut = |mut head: usize| {
        while head > 0 && blank(head - 1) { head -= 1; }
        ell.elision(bounds[head], tail_b)
    };
    let hi_max = head_n.saturating_sub(1);
    let Some((mut lo, mut best)) = search_custom_elision(0, hi_max, Some((0, l0, e0)), &cut, make, &fits) else {
        return CustomElideOutcome::Declined;
    };
    if lines > 1
        && best.as_ref().is_none_or(|(_, l, _)| l.measured.lines.len() < lines)
        && let Some(ws) = (1..head_n).find(|&g| blank(g) && !blank(g - 1))
    {
        let k_h = ws + 2;
        if k_h > lo && k_h <= hi_max {
            let e = cut(k_h);
            let Some(l) = make(e) else { return CustomElideOutcome::Declined };
            if fits(&l) {
                let Some(res) = search_custom_elision(k_h, hi_max, Some((k_h, l, e)), &cut, make, &fits) else {
                    return CustomElideOutcome::Declined;
                };
                (lo, best) = res;
            }
        }
    }
    let CustomElideOutcome::Elided(l, e) = finish_custom(lo, best, &cut, make) else { return CustomElideOutcome::Declined; };
    match refine_middle_tail(&mut (), mt, content, &bounds, scale, l, e, |_, ce| make(ce), |layout| fits(layout), |_, hb| custom_head_width_px(text, spec, input, content.len(), hb, scale)) {
        Ok(Some((l, e))) => CustomElideOutcome::Elided(l, e),
        Ok(None) => clamp_end_custom(content, full, probe_end, lines, max_w, ell, make),
        Err(()) => CustomElideOutcome::Declined,
    }
}

#[allow(clippy::too_many_arguments)]
#[inline(never)]
fn clamp_head_or_middle_custom(
    spec: &TextSpec,
    content: &str,
    scale: f32,
    lines: usize,
    max_w: f32,
    ellipsis: &str,
    ell: EllipsisSpec,
    make: &mut MakeCustomLayout<'_>,
) -> CustomElideOutcome {
    let fits = |l: &crate::text::CustomTextLayout| custom_all_lines_fit(l, lines, max_w);
    let init = bounded::initial_byte_budget(spec, scale, max_w, lines);
    let ell_margin = bounded::ellipsis_margin(spec, scale, ellipsis);
    let is_head = spec.elide() == crate::el::Elide::Head;
    let (mut head_budget, mut tail_budget) = (init, init);
    let (head_bounds, tail_bounds, k_max) = loop {
        let full_fallback = if is_head { tail_budget >= content.len() } else { head_budget.saturating_add(tail_budget) >= content.len() };
        if full_fallback {
            let b = cut_bounds(content, 0, content.len(), &[]);
            let n = b.len() - 1;
            break (b, Vec::new(), n);
        }
        if is_head {
            let floor = content.len() - tail_budget;
            let raw = bounded::hard_break_suffix_start(content, lines, floor).unwrap_or(floor);
            let hit_hb = raw != floor;
            let start = bounded::floor_grapheme_boundary(content, raw);
            let b = cut_bounds(content, start, content.len(), &[]);
            if start == 0 {
                let n = b.len() - 1;
                break (b, Vec::new(), n);
            }
            let n = b.len() - 1;
            let mut t = 0usize;
            while t < n && is_blank_slice(&content[b[t]..b[t + 1]]) { t += 1; }
            let Some(l_win) = make(ell.elision(0, b[t])) else { return CustomElideOutcome::Declined };
            if !fits(&l_win)
                && (l_win.measured.lines.len() >= lines.saturating_add(2)
                    || (hit_hb && l_win.measured.lines.len() > lines)
                    || custom_max_line_width(&l_win) > max_w + ell_margin)
            {
                break (Vec::new(), b, n);
            }
            tail_budget = tail_budget.max(content.len() - start).saturating_mul(2);
            if hit_hb {
                let start2 = bounded::floor_grapheme_boundary(content, floor);
                let b2 = cut_bounds(content, start2, content.len(), &[]);
                if start2 == 0 {
                    let n2 = b2.len() - 1;
                    break (b2, Vec::new(), n2);
                }
                let n2 = b2.len() - 1;
                let mut t2 = 0usize;
                while t2 < n2 && is_blank_slice(&content[b2[t2]..b2[t2 + 1]]) { t2 += 1; }
                let Some(l2) = make(ell.elision(0, b2[t2])) else { return CustomElideOutcome::Declined };
                if !fits(&l2)
                    && (l2.measured.lines.len() >= lines.saturating_add(2)
                        || custom_max_line_width(&l2) > max_w + ell_margin)
                {
                    break (Vec::new(), b2, n2);
                }
                tail_budget = tail_budget.max(content.len() - start2).saturating_mul(2);
            }
        } else {
            let head_end = bounded::ceil_grapheme_boundary(content, head_budget);
            let tail_start = bounded::floor_grapheme_boundary(content, content.len().saturating_sub(tail_budget));
            if head_end >= tail_start {
                let b = cut_bounds(content, 0, content.len(), &[]);
                let n = b.len() - 1;
                break (b, Vec::new(), n);
            }
            let hb = cut_bounds(content, 0, head_end, &[]);
            let tb = cut_bounds(content, tail_start, content.len(), &[]);
            let (hn, tn) = (hb.len() - 1, tb.len() - 1);
            let km = hn.min(tn).saturating_mul(2);
            if km > 0 {
                let (mut h, tk) = (km - km / 2, km / 2);
                let mut t = tn - tk;
                while h > 0 && is_blank_slice(&content[hb[h - 1]..hb[h]]) { h -= 1; }
                while t < tn && is_blank_slice(&content[tb[t]..tb[t + 1]]) { t += 1; }
                let Some(l_max) = make(ell.elision(hb[h], tb[t])) else { return CustomElideOutcome::Declined };
                if !fits(&l_max)
                    && (l_max.measured.lines.len() >= lines.saturating_add(2)
                        || custom_max_line_width(&l_max) > 2.0 * max_w + ell_margin)
                {
                    break (hb, tb, km);
                }
            }
            head_budget = head_budget.max(head_end).saturating_mul(2);
            tail_budget = tail_budget.max(content.len() - tail_start).saturating_mul(2);
        }
    };
    let split = !tail_bounds.is_empty();
    let hb = head_bounds.as_slice();
    let tb = if split { tail_bounds.as_slice() } else { head_bounds.as_slice() };
    let hn = hb.len().saturating_sub(1);
    let tn = tb.len().saturating_sub(1);
    let h_blank = |g: usize| is_blank_slice(&content[hb[g]..hb[g + 1]]);
    let t_blank = |g: usize| is_blank_slice(&content[tb[g]..tb[g + 1]]);
    let cut = |k: usize| {
        let (mut head, tail_keep) = if is_head { (0, k) } else { (k - k / 2, k / 2) };
        let mut tail = tn - tail_keep;
        while head > 0 && h_blank(head - 1) { head -= 1; }
        while tail < tn && t_blank(tail) { tail += 1; }
        let h_byte = if is_head { 0 } else { hb[head] };
        ell.elision(h_byte, tb[tail])
    };
    let hi_max = k_max.saturating_sub(1);
    let Some((mut lo, mut best)) = search_custom_elision(0, hi_max, None, &cut, make, &fits) else {
        return CustomElideOutcome::Declined;
    };
    if lines > 1 && best.as_ref().is_none_or(|(_, l, _)| l.measured.lines.len() < lines) {
        let mut probes = [0usize; 2];
        let mut probe_len = 0usize;
        if !is_head && let Some(ws) = (1..hn).find(|&g| h_blank(g) && !h_blank(g - 1)) {
            let k_h = (ws + 2).saturating_mul(2).saturating_sub(1);
            if k_h > lo && k_h <= hi_max {
                probes[probe_len] = k_h;
                probe_len += 1;
            }
        }
        if let Some(ws) = (0..tn.saturating_sub(1)).rev().find(|&g| t_blank(g) && !t_blank(g + 1)) {
            let tail_need = (tn - ws) + 1;
            let k_t = if is_head { tail_need } else { tail_need.saturating_mul(2) };
            if k_t > lo && k_t <= hi_max {
                probes[probe_len] = k_t;
                probe_len += 1;
            }
        }
        for &k_c in &probes[..probe_len] {
            if k_c <= lo { continue; }
            let e = cut(k_c);
            let Some(l) = make(e) else { return CustomElideOutcome::Declined };
            if fits(&l) {
                let Some(res) = search_custom_elision(k_c, hi_max, Some((k_c, l, e)), &cut, make, &fits) else {
                    return CustomElideOutcome::Declined;
                };
                (lo, best) = res;
            }
        }
    }
    finish_custom(lo, best, &cut, make)
}

/// Custom-measurer counterpart of [`super::elision::clamped`]: wraps `content` at logical width
/// `w` and cuts it to at most `spec.max_lines` lines with an ellipsis. If the attached
/// `TextMeasurer` declines the primary ellipsis, falls back cleanly to `"..."` and then `""`.
#[doc(hidden)] pub fn clamped_custom(
    text: &TextSystem,
    spec: &TextSpec,
    content: &str,
    w: f32,
    scale: f32,
    full: &crate::text::CustomTextLayout,
) -> Option<(Rc<crate::text::CustomTextLayout>, Elision)> {
    clamped_custom_with_limit(text, spec, content, w, scale, full, content.len())
}

/// Like [`clamped_custom`], when `full` was measured from a bounded prefix `content[..probe_end]`.
#[doc(hidden)] pub fn clamped_custom_with_limit(
    text: &TextSystem,
    spec: &TextSpec,
    content: &str,
    w: f32,
    scale: f32,
    full: &crate::text::CustomTextLayout,
    probe_end: usize,
) -> Option<(Rc<crate::text::CustomTextLayout>, Elision)> {
    let lines = spec.max_lines as usize;
    let max_w = w.max(0.0) * full.scale;
    let mt = spec_middle_options(spec);
    let primary = mt.as_ref().map_or(Elision::ELLIPSIS, crate::text::MiddleTruncateOptions::ellipsis_str);
    let tail_graphemes = mt.as_ref().and_then(|m| m.base.tail_graphemes);
    let end_mode = spec.elide() == crate::el::Elide::End || tail_graphemes == Some(0);
    if lines == 0
        || mt.as_ref().is_some_and(|m| has_fewer_graphemes(content, m.min_graphemes))
        || if end_mode {
            full.measured.lines.len() <= lines && custom_last_line_width(full, lines) <= max_w + 0.5
        } else {
            custom_all_lines_fit(full, lines, max_w)
        }
    {
        return None;
    }
    let tw = if spec.wrap { crate::text::TextWidth::AtMost(w.max(0.0)) } else { crate::text::TextWidth::MaxContent };
    let pw = plain_wrap(spec);
    let align = line_alignment(spec);
    let mut scratch = if spec.redacted { String::new() } else { String::with_capacity(probe_end.min(4096) + primary.len().max(Elision::ASCII_ELLIPSIS.len())) };
    let input = spec.as_text_input_for(content, scale, false);
    try_ellipsis_fallbacks(primary, &mut |ellipsis: &str, ell: EllipsisSpec| {
        let mut make = |e: Elision| layout_cut_custom(text, spec, &input, &mut scratch, e, ellipsis, tw, pw, align, scale);
        if end_mode {
            clamp_end_custom(content, full, probe_end, lines, max_w, ell, &mut make)
        } else if spec.elide() == crate::el::Elide::Head {
            clamp_head_or_middle_custom(spec, content, scale, lines, max_w, ellipsis, ell, &mut make)
        } else {
            match bounded::resolve_clamp_tail(content, spec, &[], mt.as_ref()) {
                bounded::ClampTail::EndFallback => clamp_end_custom(content, full, probe_end, lines, max_w, ell, &mut make),
                bounded::ClampTail::At(tail_b) => clamp_middle_tail_custom(text, spec, &input, content, full, probe_end, scale, lines, max_w, ellipsis, ell, tail_b, mt.as_ref(), &mut make),
                bounded::ClampTail::None => match clamp_head_or_middle_custom(spec, content, scale, lines, max_w, ellipsis, ell, &mut make) {
                    CustomElideOutcome::Elided(l, e) if e.tail < content.len() && mt.as_ref().is_some_and(|m| m.has_head_guard() && !head_prefix_meets_min_px(m, content, e.head, scale, |hb| custom_head_width_px(text, spec, &input, content.len(), hb, scale))) => {
                        clamp_end_custom(content, full, probe_end, lines, max_w, ell, &mut make)
                    }
                    other => other,
                },
            }
        }
    })
}

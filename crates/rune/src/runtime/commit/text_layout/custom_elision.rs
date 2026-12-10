//! Truncation and multi-line clamping for provider-measured [`crate::text::CustomTextLayout`]
//! leaves (`truncated_custom`, `clamped_custom`), mirroring [`super::elision`] for Parley
//! `TextLayout::Single`.

use super::elision::{cut_bounds, is_blank_slice, spec_middle_options};
use super::*;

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

fn try_ellipsis_fallbacks(
    primary: &str,
    mut run: impl FnMut(&str, EllipsisSpec) -> CustomElideOutcome,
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
pub(in crate::runtime) fn custom_first_line_width(c: &crate::text::CustomTextLayout) -> f32 {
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
    align: parley::Alignment,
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
        let s = zeroize::Zeroizing::new([&content[..e.head], ellipsis, &content[e.tail..]].concat());
        return measure(&s);
    }
    scratch.clear();
    scratch.push_str(&content[..e.head]);
    scratch.push_str(ellipsis);
    scratch.push_str(&content[e.tail..]);
    measure(scratch)
}

type CustomElisionBest = (usize, Rc<crate::text::CustomTextLayout>, Elision);

fn search_custom_elision<C, M, F>(
    mut lo: usize,
    mut hi: usize,
    mut best: Option<CustomElisionBest>,
    cut: &C,
    make: &mut M,
    fits: &F,
) -> Option<(usize, Option<CustomElisionBest>)>
where
    C: Fn(usize) -> Elision,
    M: FnMut(Elision) -> Option<Rc<crate::text::CustomTextLayout>>,
    F: Fn(&crate::text::CustomTextLayout) -> bool,
{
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

fn end_truncated_custom<M>(
    content: &str,
    bounds: &[usize],
    blank: &impl Fn(usize) -> bool,
    ell: EllipsisSpec,
    max_w: f32,
    make: &mut M,
) -> CustomElideOutcome
where
    M: FnMut(Elision) -> Option<Rc<crate::text::CustomTextLayout>>,
{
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
pub(in crate::runtime) fn truncated_custom(
    text: &TextSystem,
    spec: &TextSpec,
    content: &str,
    scale: f32,
    max_w: f32,
) -> Option<(Rc<crate::text::CustomTextLayout>, Elision)> {
    let mt = spec_middle_options(spec);
    let primary = mt.map_or(Elision::ELLIPSIS, crate::text::MiddleTruncate::ellipsis_str);
    let tail_graphemes = mt.and_then(|m| m.tail_graphemes);
    let bounds = cut_bounds(content, 0, content.len(), &[]);
    let n = bounds.len() - 1;
    let blank = |g: usize| is_blank_slice(&content[bounds[g]..bounds[g + 1]]);
    let mut scratch = if spec.redacted {
        String::new()
    } else {
        String::with_capacity(content.len() + primary.len().max(Elision::ASCII_ELLIPSIS.len()))
    };
    let input = spec.as_text_input_for(content, scale, false);
    let fits = |l: &crate::text::CustomTextLayout| custom_first_line_width(l) <= max_w + 0.5;
    try_ellipsis_fallbacks(primary, |ellipsis, ell| {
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
                parley::Alignment::Start,
                scale,
            )
        };
        if spec.elide() == crate::el::Elide::End || tail_graphemes == Some(0) {
            end_truncated_custom(content, &bounds, &blank, ell, max_w, &mut make)
        } else if let Some(tail_g) = tail_graphemes {
            if tail_g >= n {
                end_truncated_custom(content, &bounds, &blank, ell, max_w, &mut make)
            } else {
                let tail_idx = n - tail_g;
                let tail_b = bounds[tail_idx];
                let e0 = ell.elision(0, tail_b);
                let Some(l0) = make(e0) else {
                    return CustomElideOutcome::Declined;
                };
                if !fits(&l0) {
                    end_truncated_custom(content, &bounds, &blank, ell, max_w, &mut make)
                } else {
                    let cut = |mut head: usize| {
                        while head > 0 && blank(head - 1) {
                            head -= 1;
                        }
                        ell.elision(bounds[head], tail_b)
                    };
                    let Some((lo, best)) = search_custom_elision(
                        0,
                        tail_idx - 1,
                        Some((0, l0, e0)),
                        &cut,
                        &mut make,
                        &fits,
                    ) else {
                        return CustomElideOutcome::Declined;
                    };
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
            }
        } else {
            let cut = |k: usize| {
                let (mut head, tail) = match spec.elide() {
                    crate::el::Elide::Middle => (k - k / 2, k / 2),
                    crate::el::Elide::Head => (0, k),
                    crate::el::Elide::End => unreachable!(),
                };
                let mut tail = n - tail;
                while head > 0 && blank(head - 1) {
                    head -= 1;
                }
                while tail < n && blank(tail) {
                    tail += 1;
                }
                ell.elision(bounds[head], bounds[tail])
            };
            let Some((lo, best)) = search_custom_elision(0, n, None, &cut, &mut make, &fits)
            else {
                return CustomElideOutcome::Declined;
            };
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
    })
}

fn clamp_end_custom<M>(
    content: &str,
    full: &crate::text::CustomTextLayout,
    lines: usize,
    max_w: f32,
    ell: EllipsisSpec,
    make: &mut M,
) -> CustomElideOutcome
where
    M: FnMut(Elision) -> Option<Rc<crate::text::CustomTextLayout>>,
{
    let full_len = full.measured.lines.len();
    let Some(start_raw) =
        full.measured.lines.get(lines.min(full_len).max(1) - 1).map(|l| l.bytes.start)
    else {
        return CustomElideOutcome::Unelided;
    };
    let end_raw = full.measured.lines.get(lines).map_or(content.len(), |l| l.bytes.end);
    let start = content.floor_char_boundary(start_raw.min(content.len()));
    let end = content.ceil_char_boundary(end_raw.min(content.len())).max(start);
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

/// Custom-measurer counterpart of [`super::elision::clamped`]: wraps `content` at logical width
/// `w` and cuts it to at most `spec.max_lines` lines with an ellipsis. If the attached
/// `TextMeasurer` declines the primary ellipsis, falls back cleanly to `"..."` and then `""`.
pub(in crate::runtime) fn clamped_custom(
    text: &TextSystem,
    spec: &TextSpec,
    content: &str,
    w: f32,
    scale: f32,
    full: &crate::text::CustomTextLayout,
) -> Option<(Rc<crate::text::CustomTextLayout>, Elision)> {
    let lines = spec.max_lines as usize;
    let max_w = w.max(0.0) * full.scale;
    let mt = spec_middle_options(spec);
    let primary = mt.map_or(Elision::ELLIPSIS, crate::text::MiddleTruncate::ellipsis_str);
    let tail_graphemes = mt.and_then(|m| m.tail_graphemes);
    let end_mode = spec.elide() == crate::el::Elide::End || tail_graphemes == Some(0);
    if lines == 0
        || if end_mode {
            full.measured.lines.len() <= lines && custom_last_line_width(full, lines) <= max_w + 0.5
        } else {
            custom_all_lines_fit(full, lines, max_w)
        }
    {
        return None;
    }
    let tw = if spec.wrap {
        crate::text::TextWidth::AtMost(w.max(0.0))
    } else {
        crate::text::TextWidth::MaxContent
    };
    let pw = plain_wrap(spec);
    let align = line_alignment(spec);
    let mut scratch = if spec.redacted {
        String::new()
    } else {
        String::with_capacity(content.len() + primary.len().max(Elision::ASCII_ELLIPSIS.len()))
    };
    let input = spec.as_text_input_for(content, scale, false);
    try_ellipsis_fallbacks(primary, |ellipsis, ell| {
        let mut make = |e: Elision| {
            layout_cut_custom(text, spec, &input, &mut scratch, e, ellipsis, tw, pw, align, scale)
        };
        if end_mode {
            clamp_end_custom(content, full, lines, max_w, ell, &mut make)
        } else if let Some(tail_g) = tail_graphemes {
            let bounds = cut_bounds(content, 0, content.len(), &[]);
            let n = bounds.len() - 1;
            if tail_g >= n {
                clamp_end_custom(content, full, lines, max_w, ell, &mut make)
            } else {
                let tail_idx = n - tail_g;
                let tail_b = bounds[tail_idx];
                let e0 = ell.elision(0, tail_b);
                let Some(l0) = make(e0) else {
                    return CustomElideOutcome::Declined;
                };
                let fits = |l: &crate::text::CustomTextLayout| custom_all_lines_fit(l, lines, max_w);
                if !fits(&l0) {
                    clamp_end_custom(content, full, lines, max_w, ell, &mut make)
                } else {
                    let blank = |g: usize| is_blank_slice(&content[bounds[g]..bounds[g + 1]]);
                    let cut = |mut head: usize| {
                        while head > 0 && blank(head - 1) {
                            head -= 1;
                        }
                        ell.elision(bounds[head], tail_b)
                    };
                    let hi_max = tail_idx - 1;
                    let Some((mut lo, mut best)) = search_custom_elision(
                        0,
                        hi_max,
                        Some((0, l0, e0)),
                        &cut,
                        &mut make,
                        &fits,
                    ) else {
                        return CustomElideOutcome::Declined;
                    };
                    if lines > 1
                        && best.as_ref().is_none_or(|(_, l, _)| l.measured.lines.len() < lines)
                        && let Some(ws) = (1..tail_idx).find(|&g| blank(g) && !blank(g - 1))
                    {
                        let k_h = ws + 2;
                        if k_h > lo && k_h <= hi_max {
                            let e = cut(k_h);
                            let Some(l) = make(e) else {
                                return CustomElideOutcome::Declined;
                            };
                            if fits(&l) {
                                let Some(res) = search_custom_elision(
                                    k_h,
                                    hi_max,
                                    Some((k_h, l, e)),
                                    &cut,
                                    &mut make,
                                    &fits,
                                ) else {
                                    return CustomElideOutcome::Declined;
                                };
                                (lo, best) = res;
                            }
                        }
                    }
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
            }
        } else {
            let bounds = cut_bounds(content, 0, content.len(), &[]);
            let n = bounds.len() - 1;
            let blank = |g: usize| is_blank_slice(&content[bounds[g]..bounds[g + 1]]);
            let cut = |k: usize| {
                let (mut head, tail_keep) = match spec.elide() {
                    crate::el::Elide::Middle => (k - k / 2, k / 2),
                    crate::el::Elide::Head => (0, k),
                    crate::el::Elide::End => unreachable!(),
                };
                let mut tail = n - tail_keep;
                while head > 0 && blank(head - 1) {
                    head -= 1;
                }
                while tail < n && blank(tail) {
                    tail += 1;
                }
                ell.elision(bounds[head], bounds[tail])
            };
            let fits = |l: &crate::text::CustomTextLayout| custom_all_lines_fit(l, lines, max_w);
            let hi_max = n.saturating_sub(1);
            let Some((mut lo, mut best)) =
                search_custom_elision(0, hi_max, None, &cut, &mut make, &fits)
            else {
                return CustomElideOutcome::Declined;
            };
            if lines > 1 && best.as_ref().is_none_or(|(_, l, _)| l.measured.lines.len() < lines) {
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
                    let k_t = if spec.elide() == crate::el::Elide::Middle {
                        tail_need.saturating_mul(2)
                    } else {
                        tail_need
                    };
                    if k_t > lo && k_t <= hi_max {
                        probes[probe_len] = k_t;
                        probe_len += 1;
                    }
                }
                for &k_c in &probes[..probe_len] {
                    if k_c <= lo {
                        continue;
                    }
                    let e = cut(k_c);
                    let Some(l) = make(e) else {
                        return CustomElideOutcome::Declined;
                    };
                    if fits(&l) {
                        let Some(res) = search_custom_elision(
                            k_c,
                            hi_max,
                            Some((k_c, l, e)),
                            &cut,
                            &mut make,
                            &fits,
                        ) else {
                            return CustomElideOutcome::Declined;
                        };
                        (lo, best) = res;
                    }
                }
            }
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
    })
}

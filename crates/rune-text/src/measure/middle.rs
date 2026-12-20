//! Tail-preserving middle truncation ([`MiddleTruncate`], [`MiddleFit`], [`fit_middle`]).
//!
//! Splits a single-line string on Unicode extended grapheme cluster boundaries so a caller can
//! preserve a fixed trailing suffix (such as a file extension, version tag, or path leaf) while
//! shrinking only the leading prefix to fit a measured width in points, using the active
//! [`TextSystem`](crate::TextSystem).

use rune_core::tok::TextStyle;

use super::with_text;

pub use rune_text_types::spec::{MiddleFit, MiddleTruncate, MiddleTruncateOptions};

/// Fits `text` onto a single line within `max_width` points in `style`, using `options` for the
/// trailing grapheme budget and ellipsis string.
///
/// Uses the same active [`TextSystem`](crate::TextSystem) (lent window fonts, thread override, or
/// thread-local measurer) as [`super::advance`] and [`super::measure`].
///
/// - When `text` is empty or already fits within `max_width`, returns
///   `MiddleFit { head: text.len(), tail: text.len(), truncated: false, width }`.
/// - When `options.tail_graphemes` is `None`, keeps a balanced head/tail split (trimming
///   whitespace graphemes beside the ellipsis).
/// - When `options.tail_graphemes` is `Some(0)`, performs end truncation (`prefix + ellipsis`).
/// - When `options.tail_graphemes` is `Some(tail_g)` with `tail_g > 0`, keeps those exact
///   `tail_g` trailing grapheme clusters whenever `tail_g < grapheme_count` and `ellipsis + tail`
///   fits within `max_width`, then binary-searches the longest grapheme-aligned prefix (trimming
///   trailing whitespace before the ellipsis). Otherwise falls back to end truncation with the
///   same `ellipsis`.
/// - Non-finite widths: `NaN` and negative values are treated as `0.0`; `+∞` fits any string
///   uncut.
pub fn fit_middle(
    text: &str,
    style: TextStyle,
    max_width: f32,
    options: &MiddleTruncate,
) -> MiddleFit {
    fit_middle_with(text, style, max_width, &MiddleTruncateOptions::from_truncate(options.clone()))
}

/// Like [`fit_middle`], accepting extended [`MiddleTruncateOptions`] (minimum length, head
/// guards, and separator/path awareness).
pub fn fit_middle_with(
    text: &str,
    style: TextStyle,
    max_width: f32,
    options: &MiddleTruncateOptions,
) -> MiddleFit {
    if text.is_empty() {
        return MiddleFit { head: 0, tail: 0, truncated: false, width: 0.0 };
    }
    with_text(|ts| {
        fit_middle_options_by(text, max_width, options, |s| {
            ts.layout_rich(s, &[], style, 1.0, None).full_width()
        })
    })
}

#[cfg(test)]
fn fit_middle_by(
    text: &str,
    max_width: f32,
    options: &MiddleTruncate,
    measure: impl FnMut(&str) -> f32,
) -> MiddleFit {
    fit_middle_options_by(text, max_width, &MiddleTruncateOptions::from_truncate(options.clone()), measure)
}

#[inline]
fn fit_middle_options_by(
    text: &str,
    max_width: f32,
    options: &MiddleTruncateOptions,
    mut measure: impl FnMut(&str) -> f32,
) -> MiddleFit {
    fit_middle_options_by_inner(text, max_width, options, &mut measure)
}

#[inline(never)]
fn fit_middle_options_by_inner(
    text: &str,
    max_width: f32,
    options: &MiddleTruncateOptions,
    measure: &mut dyn FnMut(&str) -> f32,
) -> MiddleFit {
    let limit = if max_width.is_nan() || max_width <= 0.0 { 0.0 } else { max_width };
    let full_w = measure(text);
    if full_w <= limit {
        return MiddleFit { head: text.len(), tail: text.len(), truncated: false, width: full_w };
    }

    // In UAX #29, CR LF is the only multi-byte ASCII grapheme cluster, so plain ASCII without CR
    // skips the grapheme state machine and allocates the exact boundary table in one shot.
    let bounds: Vec<usize> = if text.is_ascii() && !text.as_bytes().contains(&b'\r') {
        (0..=text.len()).collect()
    } else {
        crate::segmenter::grapheme_indices(text)
            .map(|(i, _)| i)
            .chain([text.len()])
            .collect()
    };
    let n = bounds.len() - 1;
    if n < options.min_graphemes {
        return MiddleFit { head: text.len(), tail: text.len(), truncated: false, width: full_w };
    }
    let ellipsis = options.ellipsis_str();
    let min_head_g = options.min_head_graphemes;
    let min_head_w = options.min_head_width_points();
    let blank = |g: usize| {
        let cluster = &text[bounds[g]..bounds[g + 1]];
        if cluster.is_ascii() {
            // Matches Unicode `White_Space` on ASCII (including U+000B vertical tab).
            cluster.bytes().all(|b| matches!(b, b' ' | 0x09..=0x0d))
        } else {
            cluster.chars().all(char::is_whitespace)
        }
    };
    let trim_head = |mut h: usize| {
        while h > 0 && blank(h - 1) {
            h -= 1;
        }
        h
    };
    let trim_tail = |mut t: usize| {
        while t < n && blank(t) {
            t += 1;
        }
        t
    };

    let mut scratch = String::with_capacity(text.len() + ellipsis.len());
    let mut measure_slice = |head_b: usize, tail_b: usize, with_ell: bool| -> f32 {
        scratch.clear();
        scratch.push_str(&text[..head_b]);
        if with_ell {
            scratch.push_str(ellipsis);
        }
        scratch.push_str(&text[tail_b..]);
        measure(&scratch)
    };
    let head_ok = |hg: usize, ms: &mut dyn FnMut(usize, usize, bool) -> f32| -> bool {
        hg >= min_head_g && (min_head_w <= 0.0 || (hg > 0 && ms(bounds[hg], text.len(), false) >= min_head_w))
    };

    let fit_end = |ms: &mut dyn FnMut(usize, usize, bool) -> f32| -> MiddleFit {
        let (mut lo, mut hi) = (0usize, n.saturating_sub(1));
        let mut best: Option<(usize, usize, f32)> = None;
        while lo < hi {
            let mid = (lo + hi).div_ceil(2);
            let hb = bounds[trim_head(mid)];
            let w = ms(hb, text.len(), true);
            if w <= limit {
                lo = mid;
                best = Some((mid, hb, w));
            } else {
                hi = mid - 1;
            }
        }
        match best {
            Some((k, hb, w)) if k == lo => {
                MiddleFit { head: hb, tail: text.len(), truncated: true, width: w }
            }
            _ => {
                let w = ms(0, text.len(), true);
                MiddleFit { head: 0, tail: text.len(), truncated: true, width: w }
            }
        }
    };

    let fixed_tail = match options.base.tail_graphemes {
        Some(tail_g) if tail_g == 0 || tail_g >= n => return fit_end(&mut measure_slice),
        Some(tail_g) => Some(n - tail_g),
        None => options.last_segment_separator(text, &bounds),
    };

    if let Some(tail_idx) = fixed_tail {
        let tail_b = bounds[tail_idx];
        let w0 = measure_slice(0, tail_b, true);
        if w0 > limit {
            return fit_end(&mut measure_slice);
        }
        let (mut lo, mut hi) = (0usize, tail_idx - 1);
        let mut best = (0usize, 0usize, w0);
        while lo < hi {
            let mid = (lo + hi).div_ceil(2);
            let hg = trim_head(mid);
            let w = measure_slice(bounds[hg], tail_b, true);
            if w <= limit {
                lo = mid;
                best = (mid, hg, w);
            } else {
                hi = mid - 1;
            }
        }
        let (mut hg, mut w) = (best.1, best.2);
        if let Some(sg) = options.snap_head_separator(text, &bounds, hg)
            && head_ok(sg, &mut measure_slice)
        {
            let sw = measure_slice(bounds[sg], tail_b, true);
            if sw <= limit {
                (hg, w) = (sg, sw);
            }
        }
        if !head_ok(hg, &mut measure_slice) {
            return fit_end(&mut measure_slice);
        }
        MiddleFit { head: bounds[hg], tail: tail_b, truncated: true, width: w }
    } else {
        let (mut lo, mut hi) = (0usize, n.saturating_sub(1));
        let mut best: Option<(usize, usize, usize, f32)> = None;
        while lo < hi {
            let mid = (lo + hi).div_ceil(2);
            let hg = trim_head(mid - mid / 2);
            let tb = bounds[trim_tail(n - mid / 2)];
            let w = measure_slice(bounds[hg], tb, true);
            if w <= limit {
                lo = mid;
                best = Some((mid, hg, tb, w));
            } else {
                hi = mid - 1;
            }
        }
        match best {
            Some((k, hg, tb, w)) if k == lo => {
                if tb < text.len() && !head_ok(hg, &mut measure_slice) {
                    fit_end(&mut measure_slice)
                } else {
                    MiddleFit { head: bounds[hg], tail: tb, truncated: true, width: w }
                }
            }
            _ => {
                let w = measure_slice(0, text.len(), true);
                MiddleFit { head: 0, tail: text.len(), truncated: true, width: w }
            }
        }
    }
}

#[path = "middle_tests.rs"]
#[cfg(test)]
mod tests;

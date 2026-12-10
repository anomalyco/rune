//! Tail-preserving middle truncation ([`MiddleTruncate`], [`MiddleFit`], [`fit_middle`]).
//!
//! Splits a single-line string on Unicode extended grapheme cluster boundaries so a caller can
//! preserve a fixed trailing suffix (such as a file extension, version tag, or path leaf) while
//! shrinking only the leading prefix to fit a measured width in points, using the active
//! [`TextSystem`](crate::TextSystem).

use std::borrow::Cow;

use rune_core::tok::TextStyle;
use unicode_segmentation::UnicodeSegmentation;

use super::with_text;

/// Configuration for tail-preserving middle truncation ([`fit_middle`] and
/// `El::truncate_middle_with`).
///
/// The default matches `El::truncate_middle`: an even prefix/suffix split (`tail_graphemes: None`)
/// with the horizontal ellipsis `"…"` (U+2026). Setting `tail_graphemes` to `Some(n)` keeps the
/// last `n` Unicode extended grapheme clusters intact whenever `ellipsis + tail` fits inside the
/// available width, shrinking only the prefix; when the width is narrower than `ellipsis + tail`
/// (including when `n` is at least the string's grapheme count), truncation falls back to standard
/// end truncation with the same ellipsis.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct MiddleTruncate {
    /// Trailing grapheme clusters to keep intact when truncating, or `None` for an even split
    /// between head and tail. `Some(0)` keeps no tail (end truncation with `ellipsis`).
    pub tail_graphemes: Option<usize>,
    /// Ellipsis string inserted between the preserved prefix and suffix. Defaults to `"…"`
    /// (U+2026).
    pub ellipsis: Cow<'static, str>,
}

impl MiddleTruncate {
    /// Default ellipsis string (`"…"`, U+2026).
    pub const DEFAULT_ELLIPSIS: &str = "…";

    /// Default configuration: even head/tail split with `"…"` (U+2026).
    pub const DEFAULT: Self = Self {
        tail_graphemes: None,
        ellipsis: Cow::Borrowed(Self::DEFAULT_ELLIPSIS),
    };

    /// Creates the default configuration (even head/tail split, `"…"` ellipsis).
    #[inline]
    pub const fn new() -> Self {
        Self::DEFAULT
    }

    /// Creates a configuration that preserves the last `graphemes` extended grapheme clusters with
    /// the default `"…"` ellipsis.
    #[inline]
    pub const fn tail(graphemes: usize) -> Self {
        Self {
            tail_graphemes: Some(graphemes),
            ellipsis: Cow::Borrowed(Self::DEFAULT_ELLIPSIS),
        }
    }

    /// Sets the number of trailing extended grapheme clusters to preserve when truncating.
    /// Passing `0` switches to end truncation with the configured ellipsis.
    #[inline]
    pub const fn tail_graphemes(mut self, graphemes: usize) -> Self {
        self.tail_graphemes = Some(graphemes);
        self
    }

    /// Resets the split to an even balance between prefix and suffix (`tail_graphemes = None`).
    #[inline]
    pub const fn even(mut self) -> Self {
        self.tail_graphemes = None;
        self
    }

    /// Sets a custom ellipsis string (for example `"..."`, `" ⋯ "`, or `""`).
    #[inline]
    pub fn ellipsis(mut self, ellipsis: impl Into<Cow<'static, str>>) -> Self {
        self.ellipsis = ellipsis.into();
        self
    }

    /// Returns the configured ellipsis string.
    #[inline]
    pub fn ellipsis_str(&self) -> &str {
        self.ellipsis.as_ref()
    }

    /// Whether this matches [`Self::DEFAULT`] (even split with `"…"`).
    #[inline]
    pub fn is_default(&self) -> bool {
        self.tail_graphemes.is_none() && self.ellipsis.as_ref() == Self::DEFAULT_ELLIPSIS
    }
}

impl Default for MiddleTruncate {
    #[inline]
    fn default() -> Self {
        Self::DEFAULT
    }
}

/// Result of fitting a string into a horizontal width with [`fit_middle`].
///
/// `head` and `tail` are UTF-8 byte offsets into the input string on extended grapheme cluster
/// boundaries with `head <= tail <= text.len()`. When `truncated` is `false`, `head` and `tail`
/// equal `text.len()` and the entire input already fits without inserting an ellipsis.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MiddleFit {
    /// End byte offset of the preserved leading slice (`&text[..head]`).
    pub head: usize,
    /// Start byte offset of the preserved trailing slice (`&text[tail..]`).
    pub tail: usize,
    /// Whether the string was shortened and needs the ellipsis inserted between `..head` and
    /// `tail..`.
    pub truncated: bool,
    /// Unrounded single-line advance in points of the fitted string (matching [`super::advance`]).
    pub width: f32,
}

impl MiddleFit {
    /// Preserved leading slice of `text`.
    ///
    /// Panics if `self` was not computed for `text`.
    #[inline]
    pub fn prefix<'a>(&self, text: &'a str) -> &'a str {
        &text[..self.head]
    }

    /// Preserved trailing slice of `text` (empty when `!self.truncated` or after end-truncation
    /// fallback).
    ///
    /// Panics if `self` was not computed for `text`.
    #[inline]
    pub fn suffix<'a>(&self, text: &'a str) -> &'a str {
        &text[self.tail..]
    }

    /// Returns `text` borrowed when `!self.truncated`, or `prefix + ellipsis + suffix` when
    /// truncated.
    ///
    /// Panics if `self` was not computed for `text`.
    pub fn format<'a>(&self, text: &'a str, ellipsis: &str) -> Cow<'a, str> {
        if !self.truncated {
            return Cow::Borrowed(text);
        }
        let mut out = String::with_capacity(self.head + ellipsis.len() + (text.len() - self.tail));
        out.push_str(&text[..self.head]);
        out.push_str(ellipsis);
        out.push_str(&text[self.tail..]);
        Cow::Owned(out)
    }
}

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
    if text.is_empty() {
        return MiddleFit { head: 0, tail: 0, truncated: false, width: 0.0 };
    }
    with_text(|ts| {
        fit_middle_by(text, max_width, options, |s| {
            ts.layout_rich(s, &[], style, 1.0, None).full_width()
        })
    })
}

fn fit_middle_by(
    text: &str,
    max_width: f32,
    options: &MiddleTruncate,
    mut measure: impl FnMut(&str) -> f32,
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
        text.grapheme_indices(true)
            .map(|(i, _)| i)
            .chain([text.len()])
            .collect()
    };
    let n = bounds.len() - 1;
    let ellipsis = options.ellipsis_str();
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
    let mut measure_cut = |head_b: usize, tail_b: usize| -> f32 {
        scratch.clear();
        scratch.push_str(&text[..head_b]);
        scratch.push_str(ellipsis);
        scratch.push_str(&text[tail_b..]);
        measure(&scratch)
    };

    let fit_end = |measure_cut: &mut dyn FnMut(usize, usize) -> f32| -> MiddleFit {
        let (mut lo, mut hi) = (0usize, n.saturating_sub(1));
        let mut best: Option<(usize, usize, f32)> = None;
        while lo < hi {
            let mid = (lo + hi).div_ceil(2);
            let hb = bounds[trim_head(mid)];
            let w = measure_cut(hb, text.len());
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
                let w = measure_cut(0, text.len());
                MiddleFit { head: 0, tail: text.len(), truncated: true, width: w }
            }
        }
    };

    match options.tail_graphemes {
        Some(tail_g) if tail_g == 0 || tail_g >= n => fit_end(&mut measure_cut),
        Some(tail_g) => {
            let tail_idx = n - tail_g;
            let tail_b = bounds[tail_idx];
            let w0 = measure_cut(0, tail_b);
            if w0 > limit {
                return fit_end(&mut measure_cut);
            }
            let (mut lo, mut hi) = (0usize, tail_idx - 1);
            let mut best = (0usize, 0usize, w0);
            while lo < hi {
                let mid = (lo + hi).div_ceil(2);
                let hb = bounds[trim_head(mid)];
                let w = measure_cut(hb, tail_b);
                if w <= limit {
                    lo = mid;
                    best = (mid, hb, w);
                } else {
                    hi = mid - 1;
                }
            }
            MiddleFit { head: best.1, tail: tail_b, truncated: true, width: best.2 }
        }
        None => {
            let (mut lo, mut hi) = (0usize, n.saturating_sub(1));
            let mut best: Option<(usize, usize, usize, f32)> = None;
            while lo < hi {
                let mid = (lo + hi).div_ceil(2);
                let hb = bounds[trim_head(mid - mid / 2)];
                let tb = bounds[trim_tail(n - mid / 2)];
                let w = measure_cut(hb, tb);
                if w <= limit {
                    lo = mid;
                    best = Some((mid, hb, tb, w));
                } else {
                    hi = mid - 1;
                }
            }
            match best {
                Some((k, hb, tb, w)) if k == lo => {
                    MiddleFit { head: hb, tail: tb, truncated: true, width: w }
                }
                _ => {
                    let w = measure_cut(0, text.len());
                    MiddleFit { head: 0, tail: text.len(), truncated: true, width: w }
                }
            }
        }
    }
}

#[path = "middle_tests.rs"]
#[cfg(test)]
mod tests;

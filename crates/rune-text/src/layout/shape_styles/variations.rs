//! Font variation settings (`style.variations`, optical size, hidden axes) for a shaping call.

use std::ops::Range;
use std::rc::Rc;

use rune_core::tok::TextStyle;

use crate::engine::Variation;
use crate::layout::span::merge_variations;
use crate::{Span, SpanStyle};

/// Resolves `style.variations`, `style.optical_size`, and hidden-axis `axes` without allocating
/// on the common plain-style path (`style.variations.is_empty() && axes.is_empty()`).
pub(in crate::layout) fn resolve_variations(
    style: TextStyle,
    size: f32,
    axes: &[Variation],
) -> (Option<Variation>, Vec<Variation>) {
    const OPSZ: [u8; 4] = *b"opsz";
    if style.variations.is_empty() && axes.is_empty() {
        let value = match style.optical_size {
            rune_core::tok::OpticalSize::Auto => Some(size),
            rune_core::tok::OpticalSize::Fixed(v) => Some(v),
            _ => None,
        };
        return (value.filter(|v| v.is_finite() && *v > 0.0).map(|v| Variation::new(OPSZ, v)), Vec::new());
    }
    let mut settings: Vec<_> = crate::fonts::css::parse_css_variation_list(style.variations).flatten().collect();
    let value = match style.optical_size {
        rune_core::tok::OpticalSize::Auto if !settings.iter().any(|v| v.tag == OPSZ) => Some(size),
        rune_core::tok::OpticalSize::Fixed(value) => { settings.retain(|v| v.tag != OPSZ); Some(value) }
        _ => None,
    };
    if let Some(value) = value.filter(|v| v.is_finite() && *v > 0.0) {
        settings.push(Variation::new(OPSZ, value));
    }
    let base_len = settings.len();
    for &a in axes {
        if !settings[..base_len].iter().any(|v| v.tag == a.tag) {
            settings.push(a);
        }
    }
    (None, settings)
}

/// Layers per-range [`SpanStyle::span_variations`] over `default_vars` (and any overlapping
/// [`Span`]'s resized `opsz` or hidden-axis variations), with later tags winning.
#[allow(clippy::too_many_arguments)]
pub(in crate::layout) fn resolve_span_style_variations(
    text: &str,
    spans: &[Span],
    flat_styles: &[SpanStyle],
    style: TextStyle,
    base_axes: &[Variation],
    span_axes: &[Option<Rc<[Variation]>>],
    default_vars: &[Variation],
) -> Vec<(Range<usize>, Vec<Variation>)> {
    let len = text.len();
    let mut out = Vec::new();
    let mut cuts = Vec::new();
    for ss in flat_styles {
        let extra = ss.span_variations();
        if extra.is_empty() {
            continue;
        }
        let start = (ss.start() as usize).min(len);
        let end = (ss.end() as usize).min(len);
        if start >= end || !text.is_char_boundary(start) || !text.is_char_boundary(end) {
            continue;
        }
        cuts.clear();
        for (i, s) in spans.iter().enumerate() {
            if !(s.start < s.end && s.affects_shaping()) {
                continue;
            }
            let rs = (s.start as usize).min(len);
            let re = (s.end as usize).min(len);
            if re <= start || rs >= end {
                continue;
            }
            let resized =
                s.size.is_some() && style.optical_size == rune_core::tok::OpticalSize::Auto;
            let axes = span_axes.get(i).and_then(Option::as_deref).unwrap_or(base_axes);
            if resized || axes != base_axes {
                let cs = rs.max(start);
                let ce = re.min(end);
                if cs > start && text.is_char_boundary(cs) {
                    cuts.push(cs);
                }
                if ce < end && text.is_char_boundary(ce) {
                    cuts.push(ce);
                }
                if cuts.is_empty() {
                    cuts.push(start);
                }
            }
        }
        if cuts.is_empty() {
            out.push((start..end, merge_variations(default_vars, extra)));
            continue;
        }
        cuts.push(start);
        cuts.push(end);
        rune_core::sort::sort_usize(&mut cuts);
        cuts.dedup();
        for w in cuts.windows(2) {
            let (a, b) = (w[0], w[1]);
            if a >= b {
                continue;
            }
            let mut winner: Option<(f32, &[Variation])> = None;
            for (i, s) in spans.iter().enumerate() {
                if !(s.start < s.end && s.affects_shaping()) {
                    continue;
                }
                let rs = (s.start as usize).min(len);
                let re = (s.end as usize).min(len);
                if rs <= a && b <= re {
                    let resized =
                        s.size.is_some() && style.optical_size == rune_core::tok::OpticalSize::Auto;
                    let axes = span_axes.get(i).and_then(Option::as_deref).unwrap_or(base_axes);
                    if resized || axes != base_axes {
                        winner = Some((s.size.unwrap_or(style.size), axes));
                    }
                }
            }
            let merged = match winner {
                Some((sz, axes)) => match resolve_variations(style, sz, axes) {
                    (Some(one), _) => merge_variations(&[one], extra),
                    (None, list) => merge_variations(&list, extra),
                },
                None => merge_variations(default_vars, extra),
            };
            out.push((a..b, merged));
        }
    }
    out
}

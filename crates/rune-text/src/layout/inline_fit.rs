//! The spaces that pad inline code keep inside the line box their paragraph sets.
//!
//! Inline code itself grows the line as Blink's does: Parley lays each run's box out with
//! quantizing (`BoxMetrics::from_font`: ascent and descent rounded to device px, the half-leading
//! over the text floored), and the line box is the largest reach above the baseline plus the
//! largest below. That is Chromium's rule to the device pixel: at 13/16 IBM Plex Mono reaches 4
//! under the baseline where Inter reaches 3, so a table cell with code is 17 tall at 1x and 2x
//! (33 device px) and 16 at 1.25x, 1.5x and 1.875x, and a 14/22.4 paragraph with code is 22.933
//! at 1.875x (`operation-detox` `proof/layout-cards/icline/`). The smaller spaces that stand for
//! the code's CSS padding have no box in a browser, so theirs is cut until it fits in the strut.
//! Glyphs stay on the shared baseline; only the box moves.
use std::ops::Range;

use rune_core::tok::TextStyle;

use crate::engine::BrokenParagraph;
use crate::{LineHeightMode, Span, SpanStyle};

use super::shape_styles::ShapedPill;
use super::span_map::SpanMap;

const INLINE_ROOMS: usize = 8;

/// Pre-collected smaller-than-base padding spans (`CodePad`), stored inline when sorted, disjoint,
/// and at most [`INLINE_ROOMS`] entries.
pub(super) enum FitRooms {
    Inline { items: [(u32, u32, f32); INLINE_ROOMS], len: u8 },
    Map(SpanMap<f32>),
}

impl FitRooms {
    #[inline]
    pub(super) const fn empty() -> Self {
        Self::Inline { items: [(0, 0, 0.0); INLINE_ROOMS], len: 0 }
    }

    #[inline]
    pub(super) fn is_empty(&self) -> bool {
        match self {
            Self::Inline { len, .. } => *len == 0,
            Self::Map(map) => map.is_empty(),
        }
    }

    #[inline]
    fn contains(&self, at: usize) -> bool {
        match self {
            Self::Inline { items, len } => {
                items[..usize::from(*len)].iter().any(|&(a, b, _)| a as usize <= at && at < b as usize)
            }
            Self::Map(map) => map.get(at).is_some(),
        }
    }

    #[inline]
    fn overlaps(&self, range: Range<usize>) -> bool {
        if range.is_empty() {
            return false;
        }
        match self {
            Self::Inline { items, len } => items[..usize::from(*len)]
                .iter()
                .any(|&(a, b, _)| (a as usize) < range.end && range.start < (b as usize)),
            Self::Map(map) => map.overlaps(range),
        }
    }
}

#[inline]
pub(super) fn is_pad_char(c: char) -> bool {
    c.is_whitespace() || super::shape::is_zero_width_format_control(c)
}

/// Fast-path equivalent of `!s.is_empty() && s.chars().all(is_pad_char)` for ASCII whitespace
/// (including `U+000B` vertical tab, which `u8::is_ascii_whitespace` omits) and the 3-byte UTF-8
/// padding/isolate sequences `U+200B`, `U+202F`, `U+2066`, and `U+2069`.
#[inline]
pub(super) fn is_pad_str(s: &str) -> bool {
    if s.is_empty() {
        return false;
    }
    let bytes = s.as_bytes();
    let len = bytes.len();
    let mut i = 0;
    while i < len {
        let b = bytes[i];
        if b == b' ' {
            i += 1;
        } else if b == 0xE2 && i + 2 < len {
            match (bytes[i + 1], bytes[i + 2]) {
                (0x80, 0x8B | 0xAF) | (0x81, 0xA6 | 0xA9) => i += 3,
                _ => return s[i..].chars().all(is_pad_char),
            }
        } else if b < 0x80 {
            if matches!(b, b'\t'..=b'\r') {
                i += 1;
            } else {
                return false;
            }
        } else {
            return s[i..].chars().all(is_pad_char);
        }
    }
    true
}

#[inline]
fn fit_for_size(
    last_fit: &mut Option<(u32, Option<f32>)>,
    size: f32,
    line: f32,
    style_size_px: f32,
    strut: (f32, f32),
    over: f32,
    under: f32,
) -> Option<f32> {
    let bits = size.to_bits();
    if let Some((prev, res)) = *last_fit
        && prev == bits
    {
        return res;
    }
    // The span's line height as `layout_rich` gave it: the text's, scaled with a span size.
    // Parley computes `StyleMetrics` for `FontSizeRelative` / `Absolute` from the style's
    // first available font (not a fallback font that shaped U+202F), so scale `strut`.
    let own = line / style_size_px * size;
    let res = fit((strut.0 * size).round(), (strut.1 * size).round(), own, over, under);
    *last_fit = Some((bits, res));
    res
}

/// Predicts line-height overrides (points) for the smaller spaces padding monospace spans before
/// the first shaping pass, returning `(pre_fits, rooms, exact_empty)`. When `exact_empty` is
/// `true` and `font_scales` is empty, the post-shaping [`mono_fits`] pass is guaranteed empty.
#[allow(clippy::too_many_arguments)]
pub(super) fn predict_mono_fits(
    text: &str,
    spans: &[Span],
    flat_styles: &[SpanStyle],
    pills: &[ShapedPill],
    style: TextStyle,
    scale: f32,
    strut: (f32, f32),
    has_mono_span: bool,
) -> (Vec<(Range<usize>, f32)>, FitRooms, bool) {
    if !has_mono_span || style.size <= 0.0 || scale <= 0.0 {
        return (Vec::new(), FitRooms::empty(), true);
    }
    let mut inline = [(0u32, 0u32, 0.0f32); INLINE_ROOMS];
    let mut inline_len = 0usize;
    let mut spill: Vec<(Range<usize>, f32)> = Vec::new();
    let mut disjoint = true;
    let mut last_end = 0usize;
    let mut has_other_sized = false;
    for s in spans {
        let Some(z) = s.size else { continue };
        if s.start >= s.end {
            continue;
        }
        let (rs, re) = (s.start as usize, s.end as usize);
        if !s.mono && z < style.size && text.get(rs..re).is_some_and(is_pad_str) {
            if rs < last_end {
                disjoint = false;
            }
            last_end = last_end.max(re);
            if spill.is_empty() && inline_len < INLINE_ROOMS {
                inline[inline_len] = (s.start, s.end, z);
                inline_len += 1;
            } else {
                if spill.is_empty() {
                    spill.reserve(inline_len + 4);
                    for &(a, b, v) in &inline[..inline_len] {
                        spill.push((a as usize..b as usize, v));
                    }
                }
                spill.push((rs..re, z));
            }
        } else {
            has_other_sized = true;
        }
    }
    if inline_len == 0 && spill.is_empty() {
        return (Vec::new(), FitRooms::empty(), true);
    }
    let rooms = if spill.is_empty() && disjoint {
        FitRooms::Inline { items: inline, len: inline_len as u8 }
    } else if spill.is_empty() {
        FitRooms::Map(SpanMap::new(
            inline[..inline_len].iter().map(|&(a, b, v)| (a as usize..b as usize, v)),
        ))
    } else {
        FitRooms::Map(SpanMap::new(spill))
    };
    let (ascent, descent) = (strut.0 * style.size * scale, strut.1 * style.size * scale);
    let style_size_px = style.size * scale;
    let line = style.line_px() * scale;
    let (over, under) = quantized(ascent, descent, line);
    let mut out: Vec<(Range<usize>, f32)> = Vec::new();
    let mut last_fit: Option<(u32, Option<f32>)> = None;
    let mut had_any_fit = false;
    let mut visit = |r: Range<usize>, sz_pt: f32| {
        if pills.iter().any(|p| p.stands.is_some() && p.range.start < r.end && r.start < p.range.end)
        {
            return;
        }
        let size = sz_pt * scale;
        if size > style_size_px + 1e-3 {
            return;
        }
        let Some(fit_px) =
            fit_for_size(&mut last_fit, size, line, style_size_px, strut, over, under)
        else {
            return;
        };
        had_any_fit = true;
        let lh = fit_px / scale;
        match out.last_mut() {
            Some((last, v)) if last.end == r.start && *v == lh => last.end = r.end,
            _ => out.push((r, lh)),
        }
    };
    match &rooms {
        FitRooms::Inline { items, len } => {
            for &(a, b, sz_pt) in &items[..usize::from(*len)] {
                visit(a as usize..b as usize, sz_pt);
            }
        }
        FitRooms::Map(map) => {
            map.for_each_in(0..text.len(), |r, sz_opt| {
                if let Some(sz_pt) = sz_opt {
                    visit(r, sz_pt);
                }
            });
        }
    }
    if !out.is_empty() && !flat_styles.is_empty() {
        out.retain(|(r, _)| {
            !flat_styles.iter().any(|s| {
                s.span_line_height_mode().is_some_and(|m| m != LineHeightMode::Relative)
                    && (s.start() as usize) < r.end
                    && r.start < (s.end() as usize)
            })
        });
    }
    // Check `had_any_fit` before `out.retain` so coalesced entries partially masked by a
    // non-`Relative` `flat_styles` span still allow the post-shaping pass to inspect split runs.
    let mut exact_empty = !had_any_fit && pills.iter().all(|p| p.stands.is_none());
    if exact_empty && has_other_sized {
        for s in spans {
            let Some(z) = s.size else { continue };
            if s.start >= s.end {
                continue;
            }
            let (rs, re) = (s.start as usize, s.end as usize);
            if !s.mono && z < style.size && text.get(rs..re).is_some_and(is_pad_str) {
                continue;
            }
            let (cs, ce) = (rs.min(text.len()), re.min(text.len()));
            if cs < ce
                && (!text.is_char_boundary(cs)
                    || !text.is_char_boundary(ce)
                    || rooms.overlaps(cs..ce))
            {
                exact_empty = false;
                break;
            }
        }
    }
    (out, rooms, exact_empty)
}

/// Line heights (points) for the runs of the smaller spaces padding `layout`'s monospace spans
/// whose box would stand out of the strut of proportional `style` text, by byte range.
pub(super) fn mono_fits(
    layout: &BrokenParagraph,
    rooms: &FitRooms,
    style: TextStyle,
    scale: f32,
    strut: (f32, f32),
) -> Vec<(Range<usize>, f32)> {
    if rooms.is_empty() || style.size <= 0.0 || scale <= 0.0 {
        return Vec::new();
    }
    let (ascent, descent) = (strut.0 * style.size * scale, strut.1 * style.size * scale);
    let style_size_px = style.size * scale;
    let line = style.line_px() * scale;
    let (over, under) = quantized(ascent, descent, line);
    let mut out: Vec<(Range<usize>, f32)> = Vec::new();
    let mut last_fit: Option<(u32, Option<f32>)> = None;
    for line_item in layout.lines() {
        for run in line_item.runs() {
            let range = run.text_range();
            if range.is_empty() || !rooms.contains(range.start) {
                continue;
            }
            let size = run.font_size();
            if size > style_size_px + 1e-3 {
                continue;
            }
            let Some(fit_px) =
                fit_for_size(&mut last_fit, size, line, style_size_px, strut, over, under)
            else {
                continue;
            };
            let lh = fit_px / scale;
            match out.last_mut() {
                Some((last, v)) if last.end == range.start && *v == lh => last.end = range.end,
                _ => out.push((range, lh)),
            }
        }
    }
    out
}

/// A span box's extent over and under the baseline as Parley lays it out with quantizing
/// (`BoxMetrics::from_font`): ascent and descent rounded, the half-leading above floored.
#[inline]
fn quantized(ascent: f32, descent: f32, line: f32) -> (f32, f32) {
    let (a, d) = (ascent.round(), descent.round());
    let over = a + ((line - a - d) / 2.0).floor();
    (over, line - over)
}

/// The tallest line height up to `own` at which a box of rounded `a` and `d` stays within the
/// strut's `over` and `under`, or None when `own` already does. With the half-leading above
/// floored to `k`, the box reaches `a + k` over the baseline and `h - a - k` under it, and `k`
/// holds for heights from `a + d + 2k` up to `a + d + 2k + 2`.
fn fit(a: f32, d: f32, own: f32, over: f32, under: f32) -> Option<f32> {
    let (o, u) = quantized(a, d, own);
    if o <= over && u <= under {
        return None;
    }
    let mut k = ((own - a - d) / 2.0).floor();
    for _ in 0..64 {
        let low = a + d + 2.0 * k;
        let h = own.min(under + a + k).min(low + 2.0 - 1.0 / 64.0);
        if a + k <= over && h >= low + 1e-3 && h > 0.0 {
            return Some(h);
        }
        k -= 1.0;
    }
    Some(0.0)
}

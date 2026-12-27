//! Primitive types and text measurement shared between the default `ui` build (backed by `rune`)
//! and `default-features = false` SVG export (backed by `rune-core` and `rune-shape` only).
//!
//! `tools/mermaid-wasm` aliases its zero-dependency `mermaid-rune-shim` as `crate::compat` so all
//! 17 diagram parsers, layout, and `canvas/svg.rs` compile unchanged in both crates.

use std::ops::Range;
use std::rc::Rc;
use std::sync::Arc;

#[cfg(feature = "ui")]
pub(crate) use rune::{Align, Span};
pub(crate) use rune_core::{Color, TextStyle, color, oklch, tok};
pub(crate) use rune_shape as shape;
pub(crate) use rune_shape::{LineCap, Shape};

/// Horizontal label alignment used internally when the `ui` feature is disabled.
#[cfg(not(feature = "ui"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub(crate) enum Align {
    #[default]
    Start,
    Center,
    End,
}

/// Inline monospace code span used internally when the `ui` feature is disabled.
#[cfg(not(feature = "ui"))]
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Span {
    pub start: u32,
    pub end: u32,
    pub mono: bool,
    pub size: Option<f32>,
    pub bg: Option<Color>,
    pub bg_pad: f32,
}

#[cfg(not(feature = "ui"))]
impl Span {
    pub fn new(start: usize, end: usize) -> Self {
        Self {
            start: start as u32,
            end: end as u32,
            ..Self::default()
        }
    }

    pub fn mono(mut self) -> Self {
        self.mono = true;
        self
    }

    pub fn size(mut self, size: f32) -> Self {
        self.size = Some(size);
        self
    }
}

/// Text measurement and line-breaking hook for SVG export without linking Rune's UI runtime, or
/// when overriding the default font metrics via [`crate::try_render_svg_with`] and
/// [`crate::try_render_svg_bare_with`].
///
/// All dimensions and baselines are in logical points.
pub trait TextMeasurer {
    /// Measures `text` styled with `font`, optionally wrapped to `max_width`.
    ///
    /// `code_ranges` lists UTF-8 byte ranges inside `text` rendered as inline monospace code at
    /// `code_size` points. Returns `(width, height)` in logical points.
    fn measure(
        &self,
        text: &str,
        code_ranges: &[Range<usize>],
        code_size: f32,
        font: TextStyle,
        max_width: Option<f32>,
    ) -> (f32, f32);

    /// Breaks `text` styled with `font` into visual lines, optionally wrapped to `max_width`.
    ///
    /// Each entry is `(byte_range, baseline_y)`, where `byte_range` is a valid UTF-8 byte range in
    /// `text` (without trailing `\r` or `\n`) and `baseline_y` is the alphabetic baseline offset
    /// from the top of the text box in logical points.
    fn measure_lines(
        &self,
        text: &str,
        font: TextStyle,
        max_width: Option<f32>,
    ) -> Vec<(Range<usize>, f32)>;
}

impl<T: TextMeasurer + ?Sized> TextMeasurer for &T {
    fn measure(
        &self,
        text: &str,
        code_ranges: &[Range<usize>],
        code_size: f32,
        font: TextStyle,
        max_width: Option<f32>,
    ) -> (f32, f32) {
        (**self).measure(text, code_ranges, code_size, font, max_width)
    }

    fn measure_lines(
        &self,
        text: &str,
        font: TextStyle,
        max_width: Option<f32>,
    ) -> Vec<(Range<usize>, f32)> {
        (**self).measure_lines(text, font, max_width)
    }
}

impl<T: TextMeasurer + ?Sized> TextMeasurer for Box<T> {
    fn measure(
        &self,
        text: &str,
        code_ranges: &[Range<usize>],
        code_size: f32,
        font: TextStyle,
        max_width: Option<f32>,
    ) -> (f32, f32) {
        (**self).measure(text, code_ranges, code_size, font, max_width)
    }

    fn measure_lines(
        &self,
        text: &str,
        font: TextStyle,
        max_width: Option<f32>,
    ) -> Vec<(Range<usize>, f32)> {
        (**self).measure_lines(text, font, max_width)
    }
}

impl<T: TextMeasurer + ?Sized> TextMeasurer for Rc<T> {
    fn measure(
        &self,
        text: &str,
        code_ranges: &[Range<usize>],
        code_size: f32,
        font: TextStyle,
        max_width: Option<f32>,
    ) -> (f32, f32) {
        (**self).measure(text, code_ranges, code_size, font, max_width)
    }

    fn measure_lines(
        &self,
        text: &str,
        font: TextStyle,
        max_width: Option<f32>,
    ) -> Vec<(Range<usize>, f32)> {
        (**self).measure_lines(text, font, max_width)
    }
}

impl<T: TextMeasurer + ?Sized> TextMeasurer for Arc<T> {
    fn measure(
        &self,
        text: &str,
        code_ranges: &[Range<usize>],
        code_size: f32,
        font: TextStyle,
        max_width: Option<f32>,
    ) -> (f32, f32) {
        (**self).measure(text, code_ranges, code_size, font, max_width)
    }

    fn measure_lines(
        &self,
        text: &str,
        font: TextStyle,
        max_width: Option<f32>,
    ) -> Vec<(Range<usize>, f32)> {
        (**self).measure_lines(text, font, max_width)
    }
}

/// Deterministic, font-free [`TextMeasurer`] used by default when the `ui` feature is disabled.
///
/// Estimates glyph advances from character width classes (including monospace inline code spans,
/// font weight, tracking, and wide CJK/fullwidth characters) and wraps on whitespace with a
/// per-character fallback for words wider than `max_width`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ApproxTextMeasurer;

impl TextMeasurer for ApproxTextMeasurer {
    fn measure(
        &self,
        text: &str,
        code_ranges: &[Range<usize>],
        code_size: f32,
        font: TextStyle,
        max_width: Option<f32>,
    ) -> (f32, f32) {
        let lh = font.line_px();
        if text.is_empty() {
            return (0.0, lh);
        }
        let lines = wrap_lines(text, code_ranges, code_size, font, max_width);
        let width = lines.iter().map(|&(_, w)| w).fold(0.0f32, f32::max);
        let height = (lines.len().max(1) as f32) * lh;
        (width, height)
    }

    fn measure_lines(
        &self,
        text: &str,
        font: TextStyle,
        max_width: Option<f32>,
    ) -> Vec<(Range<usize>, f32)> {
        if text.is_empty() {
            return Vec::new();
        }
        let lh = font.line_px();
        let ascent = (lh - font.size) * 0.5 + font.size * 0.8;
        wrap_lines(text, &[], 0.0, font, max_width)
            .into_iter()
            .enumerate()
            .map(|(i, (range, _))| (range, i as f32 * lh + ascent))
            .collect()
    }
}

#[inline]
fn is_wide_char(ch: char) -> bool {
    let cp = ch as u32;
    matches!(
        cp,
        0x1100..=0x115F
            | 0x2E80..=0x303E
            | 0x3040..=0xA4CF
            | 0xAC00..=0xD7A3
            | 0xF900..=0xFAFF
            | 0xFE10..=0xFE19
            | 0xFE30..=0xFE6F
            | 0xFF00..=0xFF60
            | 0xFFE0..=0xFFE6
            | 0x1F300..=0x1FAFF
            | 0x20000..=0x3FFFD
    )
}

#[inline]
fn char_advance(ch: char, size: f32, is_mono: bool, weight_scale: f32, tracking: f32) -> f32 {
    if ch == '\t' {
        return (size * 2.4).max(0.0);
    }
    let raw = if is_wide_char(ch) {
        size
    } else if is_mono {
        size * 0.60
    } else {
        let factor = match ch {
            ' ' => 0.28,
            'i' | 'l' | '!' | '|' | '.' | ',' | ':' | ';' | '\'' | '`' => 0.28,
            'I' | 'j' | 'f' | 'r' | 't' | '(' | ')' | '[' | ']' | '{' | '}' => 0.36,
            'W' | 'M' | 'm' | 'w' | '@' | '%' => 0.84,
            'A'..='Z' | '#' | '&' => 0.68,
            '0'..='9' => 0.58,
            _ if ch.is_ascii() => 0.54,
            _ => 0.60,
        };
        size * factor * weight_scale
    };
    (raw + tracking).max(0.0)
}

#[inline]
fn in_code_range(byte_idx: usize, code_ranges: &[Range<usize>]) -> bool {
    code_ranges
        .iter()
        .any(|r| byte_idx >= r.start && byte_idx < r.end)
}

fn wrap_lines(
    text: &str,
    code_ranges: &[Range<usize>],
    code_size: f32,
    font: TextStyle,
    max_width: Option<f32>,
) -> Vec<(Range<usize>, f32)> {
    let base_mono = matches!(font.family, tok::Family::Mono | tok::Family::SystemMono);
    let mono_pt = if code_size.is_finite() && code_size > 0.0 {
        code_size
    } else {
        font.size
    };
    let weight_scale = 1.0 + ((font.weight - 400.0).max(0.0) / 500.0) * 0.08;
    let tracking = if font.tracking.is_finite() {
        font.tracking
    } else {
        0.0
    };
    let limit = max_width.filter(|w| w.is_finite()).map(|w| w.max(0.0));
    let adv_at = |idx: usize, ch: char| -> f32 {
        let is_code = !code_ranges.is_empty() && in_code_range(idx, code_ranges);
        let size = if is_code { mono_pt } else { font.size };
        char_advance(ch, size, base_mono || is_code, weight_scale, tracking)
    };

    let mut out = Vec::new();
    let mut hard_start = 0usize;
    let bytes = text.as_bytes();
    loop {
        let rel_nl = bytes[hard_start..].iter().position(|&b| b == b'\n');
        let raw_end = rel_nl.map_or(text.len(), |off| hard_start + off);
        let hard_end = if raw_end > hard_start && bytes[raw_end - 1] == b'\r' {
            raw_end - 1
        } else {
            raw_end
        };
        let slice = &text[hard_start..hard_end];
        match limit {
            None => {
                let w = slice
                    .char_indices()
                    .map(|(rel, ch)| adv_at(hard_start + rel, ch))
                    .sum();
                out.push((hard_start..hard_end, w));
            }
            Some(mw) => {
                let mut line_start = hard_start;
                let mut line_w = 0.0f32;
                let mut in_ws = false;
                // (ws_start, ws_end, width_before_ws)
                let mut last_break: Option<(usize, usize, f32)> = None;
                for (rel, ch) in slice.char_indices() {
                    let idx = hard_start + rel;
                    let next = idx + ch.len_utf8();
                    let adv = adv_at(idx, ch);
                    if ch.is_whitespace() {
                        if !in_ws {
                            last_break = Some((idx, next, line_w));
                            in_ws = true;
                        } else if let Some((_, ref mut ws_end, _)) = last_break {
                            *ws_end = next;
                        }
                        line_w += adv;
                        continue;
                    }
                    in_ws = false;
                    if line_w + adv > mw && idx > line_start {
                        if let Some((ws_start, ws_end, before_w)) =
                            last_break.filter(|&(ws_s, _, _)| ws_s > line_start)
                        {
                            out.push((line_start..ws_start, before_w));
                            line_start = ws_end;
                            line_w = text[ws_end..idx]
                                .char_indices()
                                .map(|(r, c)| adv_at(ws_end + r, c))
                                .sum::<f32>()
                                + adv;
                            last_break = None;
                        } else {
                            out.push((line_start..idx, line_w));
                            line_start = idx;
                            line_w = adv;
                            last_break = None;
                        }
                    } else {
                        line_w += adv;
                    }
                }
                out.push((line_start..hard_end, line_w));
            }
        }
        match rel_nl {
            Some(_) => hard_start = raw_end + 1,
            None => break,
        }
    }
    out
}

#[cfg(not(all(feature = "ui", target_arch = "wasm32", target_os = "unknown")))]
pub(crate) mod text {
    use std::cell::RefCell;
    use std::ops::Range;
    use std::rc::Rc;

    #[cfg(not(feature = "ui"))]
    use super::ApproxTextMeasurer;
    use super::{Span, TextMeasurer, TextStyle};

    rune_core::tls::thread_local! {
        static ACTIVE_MEASURER: RefCell<Option<Rc<dyn TextMeasurer>>> = const { RefCell::new(None) };
    }

    /// Runs `f` with `measurer` active for all layout and SVG text measurements on this thread,
    /// restoring any enclosing measurer on return or unwind.
    pub(crate) fn with_measurer<R>(measurer: Rc<dyn TextMeasurer>, f: impl FnOnce() -> R) -> R {
        struct Reset(Option<Rc<dyn TextMeasurer>>);
        impl Drop for Reset {
            fn drop(&mut self) {
                let prev = self.0.take();
                ACTIVE_MEASURER.with(|slot| {
                    *slot.borrow_mut() = prev;
                });
            }
        }
        let prev = ACTIVE_MEASURER.with(|slot| slot.borrow_mut().replace(measurer));
        let _reset = Reset(prev);
        f()
    }

    fn active() -> Option<Rc<dyn TextMeasurer>> {
        ACTIVE_MEASURER.with(|slot| slot.borrow().clone())
    }

    fn measure_via(
        measurer: &dyn TextMeasurer,
        text: &str,
        spans: &[Span],
        font: TextStyle,
        max_width: Option<f32>,
    ) -> (f32, f32) {
        let (w, h) = if spans.is_empty() {
            measurer.measure(text, &[], 0.0, font, max_width)
        } else {
            let code_size = spans.iter().find_map(|s| s.size).unwrap_or(font.size);
            let ranges: Vec<Range<usize>> = spans
                .iter()
                .filter(|s| s.mono)
                .map(|s| s.start as usize..s.end as usize)
                .collect();
            measurer.measure(text, &ranges, code_size, font, max_width)
        };
        let clean = |v: f32| if v.is_finite() && v >= 0.0 { v } else { 0.0 };
        (clean(w), clean(h))
    }

    pub(crate) fn measure(
        text: &str,
        spans: &[Span],
        font: TextStyle,
        max_width: Option<f32>,
    ) -> (f32, f32) {
        if let Some(m) = active() {
            return measure_via(&*m, text, spans, font, max_width);
        }
        #[cfg(feature = "ui")]
        {
            rune::text::measure(text, spans, font, max_width)
        }
        #[cfg(not(feature = "ui"))]
        {
            measure_via(&ApproxTextMeasurer, text, spans, font, max_width)
        }
    }

    pub(crate) fn measure_lines(
        text: &str,
        font: TextStyle,
        max_width: Option<f32>,
    ) -> Vec<(Range<usize>, f32)> {
        if let Some(m) = active() {
            return m.measure_lines(text, font, max_width);
        }
        #[cfg(feature = "ui")]
        {
            rune::text::measure_lines(text, font, max_width)
        }
        #[cfg(not(feature = "ui"))]
        {
            ApproxTextMeasurer.measure_lines(text, font, max_width)
        }
    }

    #[cfg(all(not(feature = "ui"), target_arch = "wasm32", target_os = "unknown"))]
    pub(crate) fn measure_wrapped(
        text: &str,
        spans: &[Span],
        font: TextStyle,
        max_w: f32,
    ) -> (f32, f32, bool) {
        let (w, h) = measure(text, spans, font, None);
        if w <= max_w {
            (w, h, false)
        } else {
            let (w2, h2) = measure(text, spans, font, Some(max_w));
            (w2, h2, true)
        }
    }

    #[cfg(all(not(feature = "ui"), target_arch = "wasm32", target_os = "unknown"))]
    pub(crate) fn measure_balanced(
        text: &str,
        spans: &[Span],
        font: TextStyle,
        max_w: f32,
    ) -> (f32, f32, bool) {
        let (mut bw, bh, wrap) = measure_wrapped(text, spans, font, max_w);
        if !wrap || !bw.is_finite() {
            return (bw, bh, wrap);
        }
        let (mut lo, mut hi) = (0.0, bw);
        let mut iters = 0u8;
        while hi - lo > 1.0 && iters < 32 {
            iters += 1;
            let mid = lo + (hi - lo) * 0.5;
            let (w, h) = measure(text, spans, font, Some(mid));
            if h > bh + 0.5 {
                lo = mid;
            } else {
                (hi, bw) = (mid, w);
            }
        }
        (bw, bh, true)
    }

    #[cfg(all(not(feature = "ui"), target_arch = "wasm32", target_os = "unknown"))]
    pub(crate) fn has_missing_measures() -> bool {
        false
    }
}

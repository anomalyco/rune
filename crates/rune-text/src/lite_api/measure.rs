//! Free-standing text measurement helpers (delegating to `SystemTextEngine` under `text-system`).

use std::borrow::Cow;
use std::ops::Range;
use std::rc::Rc;

use rune_core::tok::TextStyle;

use super::layout::RichLayoutOptions;
use super::measurer::TextMeasurer;
use super::span::Span;
use super::styles::{InlineBox, SpanStyle};
use super::system::TextSystem;

#[cfg(feature = "text-system")]
fn with_engine<R>(f: impl FnOnce(&mut crate::system_text::SystemTextEngine) -> R) -> Option<R> {
    use std::cell::RefCell;
    thread_local! {
        static ENGINE: RefCell<Option<Option<crate::system_text::SystemTextEngine>>> =
            const { RefCell::new(None) };
    }
    ENGINE.with(|cell| {
        let mut slot = cell.borrow_mut();
        let engine = slot.get_or_insert_with(crate::system_text::SystemTextEngine::new);
        engine.as_mut().map(f)
    })
}

#[cfg(feature = "text-system")]
pub(super) fn sys_style_for<'a>(style: TextStyle, scale: f32, sans: &'a str, mono: &'a str) -> crate::system_text::SystemFontStyle<'a> {
    use crate::system_text::{SystemFontFamily, SystemFontStyle};
    use rune_core::tok::Family;
    fn pick<'b>(spec: &'b str, is_sans: bool) -> SystemFontFamily<'b> {
        let first = spec.split(',').next().unwrap_or("").trim().trim_matches(|c| c == '"' || c == '\'');
        match first {
            "" | "system-ui" | "ui-sans-serif" | "sans-serif" | "-apple-system" => SystemFontFamily::Sans,
            "ui-monospace" | "monospace" | "SFMono-Regular" => SystemFontFamily::Monospace,
            "Inter" if is_sans => SystemFontFamily::Sans,
            other => SystemFontFamily::Named(other),
        }
    }
    let family = match style.family {
        Family::Sans => pick(sans, true),
        Family::Mono => pick(mono, false),
        Family::SystemMono => SystemFontFamily::Monospace,
        Family::Named(name) => pick(name, false),
    };
    let size_px = (style.size * scale).max(1.0);
    let weight = style.weight.round().clamp(100.0, 999.0) as u16;
    SystemFontStyle::new(size_px)
        .with_family(family)
        .with_weight(weight)
        .with_italic(style.italic)
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TextInk {
    pub bounds: [f32; 4],
    pub mass: [f32; 2],
}

impl TextInk {
    pub fn centre(&self) -> [f32; 2] {
        [self.bounds[0] + self.bounds[2] * 0.5, self.bounds[1] + self.bounds[3] * 0.5]
    }
    pub fn optical(&self, pull: f32) -> [f32; 2] {
        let c = self.centre();
        [c[0] + (self.mass[0] - c[0]) * pull, c[1] + (self.mass[1] - c[1]) * pull]
    }
}

pub fn ink(_text: &str, _style: TextStyle) -> Option<TextInk> { None }

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct MiddleTruncate {
    pub tail_graphemes: Option<usize>,
    pub ellipsis: Cow<'static, str>,
}

impl MiddleTruncate {
    pub const DEFAULT_ELLIPSIS: &str = "…";
    pub const DEFAULT: Self = Self {
        tail_graphemes: None,
        ellipsis: Cow::Borrowed(Self::DEFAULT_ELLIPSIS),
    };
    pub const fn new() -> Self { Self::DEFAULT }
    pub const fn tail(graphemes: usize) -> Self { Self { tail_graphemes: Some(graphemes), ellipsis: Cow::Borrowed(Self::DEFAULT_ELLIPSIS) } }
    pub const fn tail_graphemes(mut self, graphemes: usize) -> Self { self.tail_graphemes = Some(graphemes); self }
    pub const fn even(mut self) -> Self { self.tail_graphemes = None; self }
    pub fn ellipsis(mut self, ellipsis: impl Into<Cow<'static, str>>) -> Self { self.ellipsis = ellipsis.into(); self }
    pub fn ellipsis_str(&self) -> &str { &self.ellipsis }
    pub fn is_default(&self) -> bool { self.tail_graphemes.is_none() && self.ellipsis == Self::DEFAULT_ELLIPSIS }
}

impl Default for MiddleTruncate {
    fn default() -> Self { Self::DEFAULT }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MiddleFit {
    pub head: usize,
    pub tail: usize,
    pub truncated: bool,
    pub width: f32,
}

impl MiddleFit {
    pub fn prefix<'a>(&self, text: &'a str) -> &'a str { &text[..self.head.min(text.len())] }
    pub fn suffix<'a>(&self, text: &'a str) -> &'a str { &text[self.tail.min(text.len())..] }
    pub fn format<'a>(&self, text: &'a str, ellipsis: &str) -> Cow<'a, str> {
        if !self.truncated {
            return Cow::Borrowed(text);
        }
        let mut out = String::with_capacity(self.head + ellipsis.len() + text.len().saturating_sub(self.tail));
        out.push_str(self.prefix(text));
        out.push_str(ellipsis);
        out.push_str(self.suffix(text));
        Cow::Owned(out)
    }
}

pub fn fit_middle(text: &str, style: TextStyle, _max_width: f32, _options: &MiddleTruncate) -> MiddleFit {
    MiddleFit { head: text.len(), tail: text.len(), truncated: false, width: advance(text, style) }
}

#[derive(Clone, Debug, PartialEq)]
pub struct MeasuredLineMetrics {
    pub range: Range<usize>,
    pub baseline: f32,
    pub block_min: f32,
    pub block_max: f32,
    pub line_height: f32,
}

pub fn advance(text: &str, style: TextStyle) -> f32 {
    #[cfg(feature = "text-system")]
    {
        if text.is_empty() {
            return 0.0;
        }
        let ss = sys_style_for(style, 1.0, "", "");
        with_engine(|eng| eng.shape_line(text, ss).map_or(0.0, |l| l.width)).unwrap_or(0.0)
    }
    #[cfg(not(feature = "text-system"))]
    {
        let _ = (text, style);
        0.0
    }
}

pub fn measure(text: &str, _spans: &[Span], style: TextStyle, max_width: Option<f32>) -> (f32, f32) {
    #[cfg(feature = "text-system")]
    {
        let lh = style.line_px();
        if text.is_empty() {
            return (0.0, lh);
        }
        let ss = sys_style_for(style, 1.0, "", "");
        if let Some(Some(lines)) = with_engine(|eng| eng.shape_lines(text, ss, max_width)) {
            let w = lines.iter().map(|l| l.width).fold(0.0f32, f32::max);
            let h: f32 = lines.iter().map(|l| if style.line_height > 0.0 { style.line_height } else if l.line_height > 0.0 { l.line_height } else { lh }).sum();
            return (w, h.max(lh));
        }
        (0.0, lh)
    }
    #[cfg(not(feature = "text-system"))]
    {
        let _ = (text, max_width);
        (0.0, style.line_px())
    }
}

pub fn measure_with(text: &str, spans: &[Span], style: TextStyle, max_width: Option<f32>, _options: RichLayoutOptions) -> (f32, f32) {
    measure(text, spans, style, max_width)
}

pub fn measure_styled(
    text: &str,
    spans: &[Span],
    _span_styles: &[SpanStyle],
    style: TextStyle,
    max_width: Option<f32>,
    options: RichLayoutOptions,
) -> (f32, f32) {
    measure_with(text, spans, style, max_width, options)
}

pub fn measure_inline(
    text: &str,
    spans: &[Span],
    _boxes: &[(usize, InlineBox)],
    style: TextStyle,
    max_width: Option<f32>,
) -> (f32, f32) {
    measure(text, spans, style, max_width)
}

pub fn measure_inline_with(
    text: &str,
    spans: &[Span],
    _boxes: &[(usize, InlineBox)],
    style: TextStyle,
    max_width: Option<f32>,
    options: RichLayoutOptions,
) -> (f32, f32) {
    measure_with(text, spans, style, max_width, options)
}

pub fn content_widths(text: &str, spans: &[Span], style: TextStyle) -> (f32, f32) {
    let (w, _) = measure(text, spans, style, None);
    (0.0, w)
}

pub fn content_widths_with(text: &str, spans: &[Span], style: TextStyle, _options: RichLayoutOptions) -> (f32, f32) {
    content_widths(text, spans, style)
}

pub fn content_widths_styled(
    text: &str,
    spans: &[Span],
    _span_styles: &[SpanStyle],
    style: TextStyle,
    options: RichLayoutOptions,
) -> (f32, f32) {
    content_widths_with(text, spans, style, options)
}

pub fn measure_line_metrics(text: &str, style: TextStyle, max_width: Option<f32>) -> Vec<MeasuredLineMetrics> {
    let (_, h) = measure(text, &[], style, max_width);
    if text.is_empty() {
        return Vec::new();
    }
    vec![MeasuredLineMetrics {
        range: 0..text.len(),
        baseline: h * 0.8,
        block_min: 0.0,
        block_max: h,
        line_height: h,
    }]
}

pub fn measure_line_metrics_with(text: &str, style: TextStyle, max_width: Option<f32>, _options: RichLayoutOptions) -> Vec<MeasuredLineMetrics> {
    measure_line_metrics(text, style, max_width)
}

pub fn measure_line_metrics_styled(
    text: &str,
    _spans: &[Span],
    style: TextStyle,
    max_width: Option<f32>,
    options: RichLayoutOptions,
) -> Vec<MeasuredLineMetrics> {
    measure_line_metrics_with(text, style, max_width, options)
}

pub fn measure_lines(text: &str, style: TextStyle, max_width: Option<f32>) -> Vec<(Range<usize>, f32)> {
    measure_line_metrics(text, style, max_width).into_iter().map(|m| (m.range, m.line_height)).collect()
}

pub fn measure_lines_with(text: &str, style: TextStyle, max_width: Option<f32>, options: RichLayoutOptions) -> Vec<(Range<usize>, f32)> {
    measure_line_metrics_with(text, style, max_width, options).into_iter().map(|m| (m.range, m.line_height)).collect()
}

pub fn measure_lines_styled(
    text: &str,
    spans: &[Span],
    style: TextStyle,
    max_width: Option<f32>,
    options: RichLayoutOptions,
) -> Vec<(Range<usize>, f32)> {
    measure_line_metrics_styled(text, spans, style, max_width, options).into_iter().map(|m| (m.range, m.line_height)).collect()
}

#[doc(hidden)]
pub fn stream_line_metrics_with(
    text: &str,
    style: TextStyle,
    max_width: Option<f32>,
    options: RichLayoutOptions,
    _secure: bool,
    mut on_line: impl FnMut(MeasuredLineMetrics),
) {
    for m in measure_line_metrics_with(text, style, max_width, options) {
        on_line(m);
    }
}

#[doc(hidden)]
pub fn measure_line_heights_with(
    text: &str,
    style: TextStyle,
    max_width: Option<f32>,
    options: RichLayoutOptions,
    secure: bool,
    mut on_line: impl FnMut(Range<usize>, f32),
) {
    stream_line_metrics_with(text, style, max_width, options, secure, |m| on_line(m.range, m.line_height));
}

#[doc(hidden)]
pub fn measure_byte_x_with(line_text: &str, byte: usize, style: TextStyle, _options: RichLayoutOptions) -> f32 {
    let end = super::segmenter::floor_grapheme_boundary(line_text, byte);
    advance(&line_text[..end], style)
}

#[doc(hidden)]
pub fn measure_byte_x_with_measurer(
    line_text: &str,
    byte: usize,
    style: TextStyle,
    options: RichLayoutOptions,
    _measurer: Option<&dyn TextMeasurer>,
) -> f32 {
    measure_byte_x_with(line_text, byte, style, options)
}

#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
#[doc(hidden)]
pub fn line_starts(_text: &str, _size: f32, _weight: f32, _width: f32) -> Vec<usize> {
    Vec::new()
}

pub fn primary_extents(style: TextStyle) -> Option<(f32, f32)> {
    Some((style.size * 0.8, style.size * 0.2))
}

#[doc(hidden)]
pub fn ascii_metrics(_style: TextStyle) -> Option<([f32; 95], f32, bool)> { None }
#[doc(hidden)]
pub fn active_measurer() -> Option<Rc<dyn TextMeasurer>> { None }
#[doc(hidden)]
pub fn lend<R>(_text: &mut TextSystem, f: impl FnOnce() -> R) -> R { f() }
#[doc(hidden)]
pub fn font_epoch() -> u64 { 0 }

pub struct FamiliesGuard;
impl Drop for FamiliesGuard { fn drop(&mut self) {} }
pub fn with_families(_sans: &str, _mono: &str) -> FamiliesGuard { FamiliesGuard }

pub struct FontsGuard;
impl Drop for FontsGuard { fn drop(&mut self) {} }
pub fn with_fonts(_fonts: &[&'static [u8]], _families: (&str, &str)) -> FontsGuard { FontsGuard }

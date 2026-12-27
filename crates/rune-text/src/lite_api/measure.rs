//! Free-standing text measurement helpers (delegating to `SystemTextEngine` under `text-system-core`).

use std::ops::Range;
use std::rc::Rc;

use rune_core::tok::TextStyle;

use super::layout::RichLayoutOptions;
use super::measurer::TextMeasurer;
use super::span::Span;
use super::styles::{InlineBox, SpanStyle};
use super::system::TextSystem;

#[cfg(feature = "text-system-core")]
fn with_engine<R>(f: impl FnOnce(&mut crate::system_text::SystemTextEngine) -> R) -> Option<R> {
    use std::cell::RefCell;
    rune_core::tls::thread_local! {
        static ENGINE: RefCell<Option<Option<crate::system_text::SystemTextEngine>>> =
            const { RefCell::new(None) };
    }
    ENGINE.with(|cell| {
        let mut slot = cell.borrow_mut();
        let engine = slot.get_or_insert_with(crate::system_text::SystemTextEngine::new);
        engine.as_mut().map(f)
    })
}

#[cfg(feature = "text-system-core")]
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

pub use rune_text_types::spec::{MiddleFit, MiddleTruncate, MiddleTruncateOptions};

pub fn fit_middle(text: &str, style: TextStyle, _max_width: f32, _options: &MiddleTruncate) -> MiddleFit {
    MiddleFit { head: text.len(), tail: text.len(), truncated: false, width: advance(text, style) }
}

pub fn fit_middle_with(text: &str, style: TextStyle, _max_width: f32, _options: &MiddleTruncateOptions) -> MiddleFit {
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
    #[cfg(feature = "text-system-core")]
    {
        if text.is_empty() {
            return 0.0;
        }
        let ss = sys_style_for(style, 1.0, "", "");
        with_engine(|eng| eng.shape_line(text, ss).map_or(0.0, |l| l.width)).unwrap_or(0.0)
    }
    #[cfg(not(feature = "text-system-core"))]
    {
        let _ = (text, style);
        0.0
    }
}

pub fn measure(text: &str, _spans: &[Span], style: TextStyle, max_width: Option<f32>) -> (f32, f32) {
    #[cfg(feature = "text-system-core")]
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
    #[cfg(not(feature = "text-system-core"))]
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

#[derive(Clone, Debug)]
pub struct MeasuredLayout {
    size: (f32, f32),
    lines: Vec<MeasuredLineMetrics>,
    text_len: usize,
}

impl MeasuredLayout {
    #[inline]
    pub fn size(&self) -> (f32, f32) {
        self.size
    }

    pub fn lines(&self) -> Vec<MeasuredLineMetrics> {
        self.lines.clone()
    }

    pub fn caret(&self, _byte: usize, _affinity: rune_core::Affinity, width: f32) -> [f32; 4] {
        [0.0, 0.0, width.max(0.0), self.size.1]
    }

    pub fn hit(&self, _x: f32, _y: f32) -> (usize, rune_core::Affinity) {
        (0, rune_core::Affinity::Downstream)
    }

    pub fn line_edge(
        &self,
        _byte: usize,
        _affinity: rune_core::Affinity,
        end: bool,
    ) -> (usize, rune_core::Affinity) {
        (
            if end { self.text_len } else { 0 },
            rune_core::Affinity::Downstream,
        )
    }

    pub fn move_line(
        &self,
        _byte: usize,
        _affinity: rune_core::Affinity,
        _down: bool,
        _goal_x: Option<f32>,
    ) -> Option<(usize, rune_core::Affinity, f32)> {
        None
    }

    pub fn visual_line(&self, _byte: usize, _affinity: rune_core::Affinity) -> (usize, usize) {
        (0, 1)
    }

    pub fn range_boxes(&self, range: Range<usize>) -> Vec<([f32; 4], f32)> {
        let a = range.start.min(self.text_len);
        let b = range.end.min(self.text_len);
        if a >= b {
            return Vec::new();
        }
        vec![([0.0, 0.0, self.size.0, self.size.1], self.size.1 * 0.8)]
    }

    #[inline]
    pub fn is_rtl(&self) -> bool {
        false
    }

    pub fn move_visually(
        &self,
        _byte: usize,
        _affinity: rune_core::Affinity,
        _right: bool,
        _word: bool,
    ) -> Option<(usize, rune_core::Affinity)> {
        None
    }

    pub fn glyph_runs(&self) -> impl Iterator<Item = MeasuredGlyphRun<'_>> + '_ {
        std::iter::empty()
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct MeasuredGlyph {
    pub id: u32,
    pub x: f32,
    pub y: f32,
    pub advance: f32,
}

#[derive(Clone, Copy, Debug)]
pub struct MeasuredGlyphRun<'a> {
    font: &'a crate::FontBlob,
}

impl<'a> MeasuredGlyphRun<'a> {
    #[inline]
    pub fn line(self) -> usize { 0 }
    #[inline]
    pub fn font(self) -> &'a crate::FontBlob { self.font }
    #[inline]
    pub fn font_data(self) -> &'a [u8] { &[] }
    #[inline]
    pub fn font_index(self) -> u32 { 0 }
    #[inline]
    pub fn font_size(self) -> f32 { 0.0 }
    #[inline]
    pub fn normalized_coords(self) -> &'a [i16] { &[] }
    #[inline]
    pub fn text_range(self) -> Range<usize> { 0..0 }
    #[inline]
    pub fn offset(self) -> f32 { 0.0 }
    #[inline]
    pub fn baseline(self) -> f32 { 0.0 }
    #[inline]
    pub fn advance(self) -> f32 { 0.0 }
    #[inline]
    pub fn is_rtl(self) -> bool { false }
    #[inline]
    pub fn glyphs(self) -> impl Iterator<Item = MeasuredGlyph> + 'a {
        std::iter::empty()
    }
}

pub fn layout(
    text: &str,
    spans: &[Span],
    style: TextStyle,
    max_width: Option<f32>,
) -> MeasuredLayout {
    layout_with(text, spans, style, max_width, RichLayoutOptions::default())
}

pub fn layout_with(
    text: &str,
    spans: &[Span],
    style: TextStyle,
    max_width: Option<f32>,
    options: RichLayoutOptions,
) -> MeasuredLayout {
    layout_styled(text, spans, &[], style, max_width, options)
}

pub fn layout_styled(
    text: &str,
    spans: &[Span],
    span_styles: &[SpanStyle],
    style: TextStyle,
    max_width: Option<f32>,
    options: RichLayoutOptions,
) -> MeasuredLayout {
    layout_styled_no_wrap(text, spans, span_styles, &[], style, max_width, options)
}

pub fn layout_styled_no_wrap(
    text: &str,
    spans: &[Span],
    span_styles: &[SpanStyle],
    _no_wrap_ranges: &[Range<usize>],
    style: TextStyle,
    max_width: Option<f32>,
    options: RichLayoutOptions,
) -> MeasuredLayout {
    let size = measure_styled(text, spans, span_styles, style, max_width, options);
    let lines = measure_line_metrics_styled(text, spans, style, max_width, options);
    MeasuredLayout {
        size,
        lines,
        text_len: text.len(),
    }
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

#[doc(hidden)]
pub struct ContentWidthsBatch<'a>(std::marker::PhantomData<&'a ()>);

impl ContentWidthsBatch<'_> {
    pub fn content_widths(
        &mut self,
        text: &str,
        spans: &[Span],
        span_styles: &[SpanStyle],
        style: TextStyle,
        options: RichLayoutOptions,
    ) -> (f32, f32) {
        content_widths_styled(text, spans, span_styles, style, options)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn content_widths_padded_ascii_code(
        &mut self,
        _text: &str,
        _style: TextStyle,
        _pad_size: Option<f32>,
        _pad_letter_spacing: Option<f32>,
        _code_weight: Option<f32>,
        _code_size: Option<f32>,
        _code_features: &[([u8; 4], u16)],
        _options: RichLayoutOptions,
    ) -> Option<(f32, f32)> {
        None
    }
}

#[doc(hidden)]
pub fn with_content_widths<R>(f: impl FnOnce(&mut ContentWidthsBatch<'_>) -> R) -> R {
    let mut batch = ContentWidthsBatch(std::marker::PhantomData);
    f(&mut batch)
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
#[doc(hidden)]
pub fn metrics_invalidation_epoch() -> Option<u64> { Some(0) }
#[doc(hidden)]
pub fn metrics_scope_stamp() -> Option<(u64, u64)> { Some((0, 0)) }
pub fn metrics_stamp() -> Option<(u64, u64)> { Some((0, 0)) }

pub struct FamiliesGuard;
impl Drop for FamiliesGuard { fn drop(&mut self) {} }
pub fn with_families(_sans: &str, _mono: &str) -> FamiliesGuard { FamiliesGuard }

pub struct FontsGuard;
impl Drop for FontsGuard { fn drop(&mut self) {} }
pub fn with_fonts(_fonts: &[&'static [u8]], _families: (&str, &str)) -> FontsGuard { FontsGuard }

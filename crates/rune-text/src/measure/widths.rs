//! The measuring entry points: sizes, visual lines, content widths, and advances of text, on
//! this thread's text system (`with_text`).

use std::ops::Range;

use rune_core::tok::TextStyle;

use super::with_text;
use crate::{InlineBox, InlineBoxRun, RichLayoutOptions, Span, SpanStyle};

/// The size in points of `text` (with `spans`, as `rune::rich` takes them) set in `style`,
/// wrapped at `max_width` points when given, as the runtime will lay it out. Widths round up
/// to a 64th of a point, as Chromium keeps a text run's width; heights are the lines' own, as a text lays out unless it asks for
/// `El::rounded_lines`. `max_width: Some(0.0)` gives the widest unbreakable run (CSS min-content).
///
/// The first call on a thread loads the fonts (a few milliseconds); later calls cost a hash
/// lookup when the same text was measured recently, or one shaping pass when not.
pub fn measure(text: &str, spans: &[Span], style: TextStyle, max_width: Option<f32>) -> (f32, f32) {
    measure_with(text, spans, style, max_width, RichLayoutOptions::default())
}

/// Visual line geometry returned by [`measure_line_metrics`], [`measure_line_metrics_with`],
/// and [`measure_line_metrics_styled`], in logical points.
#[derive(Clone, Debug, PartialEq)]
pub struct MeasuredLineMetrics {
    /// UTF-8 byte range in the source text (without trailing `\r` or `\n`).
    pub range: Range<usize>,
    /// Alphabetic baseline offset from the top of the text layout in points.
    pub baseline: f32,
    /// Top vertical bound of the line box in points (`block_min_coord`).
    pub block_min: f32,
    /// Bottom vertical bound of the line box in points (`block_max_coord`).
    pub block_max: f32,
    /// Exact unrounded typographic line height in points (`LineMetrics::line_height`).
    pub line_height: f32,
}

pub(super) fn strip_trailing_line_break(mut range: Range<usize>, bytes: &[u8]) -> Range<usize> {
    while range.end > range.start && matches!(bytes.get(range.end - 1), Some(b'\n' | b'\r')) {
        range.end -= 1;
    }
    range
}

pub(super) fn collect_layout_line_metrics(
    layout: &crate::BrokenParagraph,
    bytes: &[u8],
) -> Vec<MeasuredLineMetrics> {
    layout
        .lines()
        .map(|line| {
            let range = strip_trailing_line_break(line.text_range(), bytes);
            let m = line.metrics();
            MeasuredLineMetrics {
                range,
                baseline: m.baseline,
                block_min: m.block_min_coord,
                block_max: m.block_max_coord,
                line_height: m.line_height,
            }
        })
        .collect()
}

/// Visual line geometry of `text` laid out in `style` at `max_width` points.
///
/// Each entry gives the visual line's UTF-8 byte range (with trailing `\r` and `\n` stripped),
/// alphabetic baseline offset, vertical line-box bounds (`block_min` / `block_max`), and
/// unrounded typographic `line_height` in logical points. Returns an empty `Vec` when `text` is
/// empty.
pub fn measure_line_metrics(
    text: &str,
    style: TextStyle,
    max_width: Option<f32>,
) -> Vec<MeasuredLineMetrics> {
    measure_line_metrics_with(text, style, max_width, RichLayoutOptions::default())
}

/// Like [`measure_line_metrics`], laid out with [`RichLayoutOptions`] (such as
/// [`RichLayoutOptions::wrap_anywhere`], [`RichLayoutOptions::direction`], or
/// [`RichLayoutOptions::mono_tab_columns`]).
pub fn measure_line_metrics_with(
    text: &str,
    style: TextStyle,
    max_width: Option<f32>,
    options: RichLayoutOptions,
) -> Vec<MeasuredLineMetrics> {
    if text.is_empty() {
        return Vec::new();
    }
    let bytes = text.as_bytes();
    with_text(|t| {
        if t.has_measurer() && options.language_value().is_none() && options.word_break_value() == crate::WordBreak::Normal && !options.is_wrap_trailing_spaces() && options.text_box_trim_value() == crate::TextBoxTrim::None && options.has_default_font_extras() && options.text_dir_value() != crate::TextDir::Fixed(crate::Flow::Rtl) {
            let (width, wrap) = custom_width_wrap(max_width, options.is_wrap_anywhere());
            if let Some(m) = t.try_measure_custom(
                text, style, width, wrap, options.alignment(),
                options.line_height_mode_value(), true, options.mono_tab_columns_value(), 1.0,
            ) {
                return m.lines.into_iter().map(|line| {
                    let range = strip_trailing_line_break(line.bytes, bytes);
                    let block_min = if line.top.is_finite() { line.top } else { 0.0 };
                    let height = if line.height.is_finite() && line.height > 0.0 { line.height } else { 0.0 };
                    MeasuredLineMetrics {
                        range,
                        baseline: line.baseline,
                        block_min,
                        block_max: block_min + height,
                        line_height: height,
                    }
                }).collect();
            }
        }
        let l = t.layout_rich_with(text, &[], style, 1.0, max_width, options);
        collect_layout_line_metrics(&l, bytes)
    })
}

/// Like [`measure_line_metrics_with`], applying per-range [`Span`] overrides (weight, size,
/// monospace, italic, and decorations) during shaping and line breaking.
///
/// When `spans` is empty, this delegates directly to [`measure_line_metrics_with`], preserving
/// any active [`crate::TextMeasurer`] fast path.
pub fn measure_line_metrics_styled(
    text: &str,
    spans: &[Span],
    style: TextStyle,
    max_width: Option<f32>,
    options: RichLayoutOptions,
) -> Vec<MeasuredLineMetrics> {
    if spans.is_empty() {
        return measure_line_metrics_with(text, style, max_width, options);
    }
    if text.is_empty() {
        return Vec::new();
    }
    let bytes = text.as_bytes();
    with_text(|t| {
        let l = t.layout_rich_with(text, spans, style, 1.0, max_width, options);
        collect_layout_line_metrics(&l, bytes)
    })
}

/// Visual lines of `text` laid out in `style` at `max_width` points: each line's UTF-8 byte
/// range (with trailing `\r` and `\n` stripped) and its alphabetic baseline offset from the top
/// in logical points.
pub fn measure_lines(
    text: &str,
    style: TextStyle,
    max_width: Option<f32>,
) -> Vec<(Range<usize>, f32)> {
    measure_lines_with(text, style, max_width, RichLayoutOptions::default())
}

/// Like [`measure_lines`], laid out with [`RichLayoutOptions`] (such as
/// [`RichLayoutOptions::wrap_anywhere`], [`RichLayoutOptions::direction`], or
/// [`RichLayoutOptions::mono_tab_columns`]).
pub fn measure_lines_with(
    text: &str,
    style: TextStyle,
    max_width: Option<f32>,
    options: RichLayoutOptions,
) -> Vec<(Range<usize>, f32)> {
    measure_line_metrics_with(text, style, max_width, options)
        .into_iter()
        .map(|m| (m.range, m.baseline))
        .collect()
}

/// Like [`measure_lines_with`], applying per-range [`Span`] overrides (weight, size, monospace,
/// italic, and decorations) during shaping and line breaking.
///
/// When `spans` is empty, this delegates directly to [`measure_lines_with`], preserving any
/// active [`crate::TextMeasurer`] fast path.
pub fn measure_lines_styled(
    text: &str,
    spans: &[Span],
    style: TextStyle,
    max_width: Option<f32>,
    options: RichLayoutOptions,
) -> Vec<(Range<usize>, f32)> {
    if spans.is_empty() {
        return measure_lines_with(text, style, max_width, options);
    }
    measure_line_metrics_styled(text, spans, style, max_width, options)
        .into_iter()
        .map(|m| (m.range, m.baseline))
        .collect()
}

fn measure_byte_x_custom(
    measurer: &dyn crate::TextMeasurer,
    line_text: &str,
    at: usize,
    style: TextStyle,
    options: RichLayoutOptions,
) -> Option<f32> {
    if options.language_value().is_some() || options.word_break_value() != crate::WordBreak::Normal || options.is_wrap_trailing_spaces() || options.text_box_trim_value() != crate::TextBoxTrim::None || !options.has_default_font_extras() || options.text_dir_value() == crate::TextDir::Fixed(crate::Flow::Rtl) {
        return None;
    }
    let align = crate::PlainAlign::from_alignment(options.alignment())?;
    let req = crate::TextMeasureRequest {
        display: line_text,
        style,
        width: crate::TextWidth::MaxContent,
        wrap: crate::PlainWrap::NoWrap,
        align,
        line_height_mode: options.line_height_mode_value(),
        exact_lines: true,
        tab_columns: options.mono_tab_columns_value(),
        scale: 1.0,
    };
    let m = measurer.layout(&req)?;
    let layout = crate::CustomTextLayout::new(m, 1.0);
    let bb = layout.caret(at, crate::Affinity::Downstream, 0.0);
    let x = bb.x0;
    Some(if x.is_finite() { x.max(0.0) } else { 0.0 })
}

/// Horizontal `x` offset in logical points of UTF-8 `byte` within single-line `line_text` laid
/// out in `style` with `options` (unwrapped).
///
/// `byte` is clamped to `line_text.len()` and floored to a UTF-8 char boundary. Matches Rune's
/// shaped caret position including monospace tab stops, wide/fallback glyphs, grapheme clusters,
/// and any active [`crate::TextMeasurer`].
#[doc(hidden)]
pub fn measure_byte_x_with(
    line_text: &str,
    byte: usize,
    style: TextStyle,
    options: RichLayoutOptions,
) -> f32 {
    if line_text.is_empty() {
        return 0.0;
    }
    let at = line_text.floor_char_boundary(byte.min(line_text.len()));
    with_text(|t| {
        if let Some(m) = t.measurer()
            && let Some(x) = measure_byte_x_custom(&**m, line_text, at, style, options)
        {
            return x;
        }
        let l = t.layout_rich_with(line_text, &[], style, 1.0, None, options);
        let cursor = crate::layout::cursor::Cursor::from_byte_index(&l, at, crate::Affinity::Downstream);
        let bb = crate::layout::cursor::cursor_geometry(&cursor, &l, 0.0);
        let x = bb.x0;
        if x.is_finite() { x.max(0.0) } else { 0.0 }
    })
}

/// Like [`measure_byte_x_with`], using an explicit captured [`crate::TextMeasurer`] instead of
/// consulting whichever measurer happens to be lent on the current thread.
///
/// When `measurer` is `Some(m)`, `m` is consulted first (falling back to Parley if it declines);
/// when `measurer` is `None`, Parley is used directly regardless of any ambient lent
/// [`crate::TextMeasurer`].
#[doc(hidden)]
pub fn measure_byte_x_with_measurer(
    line_text: &str,
    byte: usize,
    style: TextStyle,
    options: RichLayoutOptions,
    measurer: Option<&dyn crate::TextMeasurer>,
) -> f32 {
    if line_text.is_empty() {
        return 0.0;
    }
    let at = line_text.floor_char_boundary(byte.min(line_text.len()));
    if let Some(m) = measurer
        && let Some(x) = measure_byte_x_custom(m, line_text, at, style, options)
    {
        return x;
    }
    with_text(|t| {
        let l = t.layout_rich_with(line_text, &[], style, 1.0, None, options);
        let cursor = crate::layout::cursor::Cursor::from_byte_index(&l, at, crate::Affinity::Downstream);
        let bb = crate::layout::cursor::cursor_geometry(&cursor, &l, 0.0);
        let x = bb.x0;
        if x.is_finite() { x.max(0.0) } else { 0.0 }
    })
}

/// [`measure`] laid out with [`RichLayoutOptions`], so text that an `El` draws with
/// `wrap_anywhere` measures to the lines it will actually take:
/// `measure_with(text, &[], style, Some(w), RichLayoutOptions::new().wrap_anywhere())`.
pub fn measure_with(
    text: &str,
    spans: &[Span],
    style: TextStyle,
    max_width: Option<f32>,
    options: RichLayoutOptions,
) -> (f32, f32) {
    measure_styled(text, spans, &[], style, max_width, options)
}

/// Like [`measure_with`], applying per-range [`SpanStyle`] font family and OpenType feature
/// overrides (matching `El::span_family` / `El::span_features` / `El::span_style`).
pub(super) fn custom_width_wrap(max_width: Option<f32>, wrap_anywhere: bool) -> (crate::TextWidth, crate::PlainWrap) {
    let wrap = if wrap_anywhere { crate::PlainWrap::Anywhere } else { crate::PlainWrap::Word };
    match max_width {
        None => (crate::TextWidth::MaxContent, crate::PlainWrap::NoWrap),
        Some(w) if w.is_nan() || w <= 0.0 => (crate::TextWidth::MinContent, wrap),
        Some(w) if !w.is_finite() => (crate::TextWidth::MaxContent, crate::PlainWrap::NoWrap),
        Some(w) => (crate::TextWidth::AtMost(w), wrap),
    }
}

pub fn measure_styled(
    text: &str,
    spans: &[Span],
    span_styles: &[SpanStyle],
    style: TextStyle,
    max_width: Option<f32>,
    options: RichLayoutOptions,
) -> (f32, f32) {
    let lh_mode = options.line_height_mode_value();
    with_text(|t| {
        if spans.is_empty() && span_styles.is_empty() {
            return super::cache::get_or_measure(t, super::cache::MeasureKind::Measure, text, style, max_width, options, |t| {
                if t.has_measurer() && options.language_value().is_none() && options.word_break_value() == crate::WordBreak::Normal && !options.is_wrap_trailing_spaces() && options.text_box_trim_value() == crate::TextBoxTrim::None && options.has_default_font_extras() && options.text_dir_value() != crate::TextDir::Fixed(crate::Flow::Rtl) {
                    let (width, wrap) = custom_width_wrap(max_width, options.is_wrap_anywhere());
                    if let Some(m) = t.try_measure_custom(text, style, width, wrap, options.alignment(), lh_mode, true, options.mono_tab_columns_value(), 1.0) {
                        let w = if max_width.is_some() { m.width() } else { m.full_width() };
                        return (crate::text_width(w), m.spec_height_px(style, 1.0, true, lh_mode));
                    }
                }
                let l = if options == RichLayoutOptions::default() { t.layout_rich(text, &[], style, 1.0, max_width) } else { t.layout_rich_styled(text, &[], &[], style, 1.0, max_width, options) };
                let w = if max_width.is_some() { l.width() } else { l.full_width() };
                (crate::text_width(w), crate::line_metrics::spec_height_with_mode(&l, style, 1.0, true, lh_mode))
            });
        }
        let l = t.layout_rich_styled(text, spans, span_styles, style, 1.0, max_width, options);
        // Spaces hanging past a wrapped line's end take no room, as the runtime measures them.
        let w = if max_width.is_some() { l.width() } else { l.full_width() };
        (crate::text_width(w), crate::line_metrics::spec_height_with_mode(&l, style, 1.0, true, lh_mode))
    })
}

/// Like [`measure`], reserving fixed-size in-flow [`InlineBox`] slots at UTF-8 byte offsets
/// `boxes`, matching `El::inline`.
///
/// ```
/// use rune_core::tok::TextStyle;
/// use rune_text::{InlineAlign, InlineBox, measure_inline};
///
/// let style = TextStyle::new(14.0, 400.0);
/// let slot = InlineBox::new(40.0, 16.0).align(InlineAlign::TextCenter);
/// let (w, h) = measure_inline("Open  and edit it.", &[], &[(5, slot)], style, Some(240.0));
/// assert!(w > 40.0 && h >= 16.0);
/// ```
pub fn measure_inline(
    text: &str,
    spans: &[Span],
    boxes: &[(usize, InlineBox)],
    style: TextStyle,
    max_width: Option<f32>,
) -> (f32, f32) {
    measure_inline_with(text, spans, boxes, style, max_width, RichLayoutOptions::default())
}

/// Like [`measure_inline`], laid out with [`RichLayoutOptions`] (alignment, `wrap_anywhere`,
/// base direction).
///
/// ```
/// use rune_core::tok::TextStyle;
/// use rune_text::{InlineBox, RichLayoutOptions, measure_inline_with};
///
/// let style = TextStyle::new(14.0, 400.0);
/// let slot = InlineBox::new(32.0, 16.0);
/// let (w, h) = measure_inline_with(
///     "Open  now",
///     &[],
///     &[(5, slot)],
///     style,
///     Some(120.0),
///     RichLayoutOptions::new().wrap_anywhere(),
/// );
/// assert!(w > 0.0 && h >= 16.0);
/// ```
pub fn measure_inline_with(
    text: &str,
    spans: &[Span],
    boxes: &[(usize, InlineBox)],
    style: TextStyle,
    max_width: Option<f32>,
    options: RichLayoutOptions,
) -> (f32, f32) {
    if boxes.is_empty() {
        return measure_with(text, spans, style, max_width, options);
    }
    let runs: Vec<InlineBoxRun> = boxes
        .iter()
        .map(|&(at, slot)| InlineBoxRun {
            at: at.min(u32::MAX as usize) as u32,
            slot,
            child: 0,
        })
        .collect();
    with_text(|t| {
        let l = t.layout_inline_with(text, spans, &runs, style, 1.0, max_width, options);
        let w = if max_width.is_some() { l.width() } else { l.full_width() };
        (crate::text_width(w), crate::line_metrics::spec_height_with_mode(&l, style, 1.0, true, options.line_height_mode_value()))
    })
}

/// CSS's min-content and max-content widths of `text` (with `spans`) in `style`, in points and
/// unrounded, as a browser's automatic table layout reads a cell: its widest unbreakable run,
/// and its width on one line, neither counting the spaces that end a line.
pub fn content_widths(text: &str, spans: &[Span], style: TextStyle) -> (f32, f32) {
    content_widths_with(text, spans, style, RichLayoutOptions::default())
}

/// Like [`content_widths`], laid out with [`RichLayoutOptions`] (for example `wrap_anywhere`,
/// `direction`, or `mono_tab_columns`).
pub fn content_widths_with(text: &str, spans: &[Span], style: TextStyle, options: RichLayoutOptions) -> (f32, f32) {
    content_widths_styled(text, spans, &[], style, options)
}

/// Like [`content_widths_with`], applying per-range [`SpanStyle`] overrides.
pub fn content_widths_styled(text: &str, spans: &[Span], span_styles: &[SpanStyle], style: TextStyle, options: RichLayoutOptions) -> (f32, f32) {
    with_text(|t| {
        if spans.is_empty() && span_styles.is_empty() {
            return super::cache::get_or_measure(t, super::cache::MeasureKind::ContentWidths, text, style, None, options, |t| t.content_widths_styled(text, &[], &[], style, options));
        }
        t.content_widths_styled(text, spans, span_styles, style, options)
    })
}

/// Scoped batch handle for measuring multiple CSS `(min-content, max-content)` width pairs against
/// one borrowed [`crate::TextSystem`], amortizing TLS borrow, epoch sync, scope lookup, and cached
/// `AsciiLine` handles across a table.
#[doc(hidden)]
pub struct ContentWidthsBatch<'a> {
    text: &'a mut crate::TextSystem,
    scope: super::cache::MeasureScope,
    ascii_cache: [Option<(super::cache::StyleKey, bool, Option<std::rc::Rc<crate::AsciiLine>>)>; 3],
    ascii_cursor: usize,
    padded_cache: [Option<(super::cache::PaddedCodeKey, Option<super::cache::PaddedCodeMetrics>)>; 2],
    padded_cursor: usize,
}

impl ContentWidthsBatch<'_> {
    #[inline]
    fn clear_local_caches(&mut self) {
        self.ascii_cache = [const { None }; 3];
        self.ascii_cursor = 0;
        self.padded_cache = [const { None }; 2];
        self.padded_cursor = 0;
    }

    /// Like [`content_widths_styled`], reusing this batch's borrowed [`crate::TextSystem`] and
    /// taking the 0-ULP `AsciiShapePlan` fast path for unstyled printable-ASCII cells.
    pub fn content_widths(
        &mut self,
        text: &str,
        spans: &[Span],
        span_styles: &[SpanStyle],
        style: TextStyle,
        options: RichLayoutOptions,
    ) -> (f32, f32) {
        if spans.is_empty() && span_styles.is_empty() {
            if text.is_empty() && !self.text.has_measurer() {
                return (0.0, 0.0);
            }
            let prev_scope = self.scope;
            let ascii_cache = &mut self.ascii_cache;
            let ascii_cursor = &mut self.ascii_cursor;
            let out = super::cache::get_or_measure_with_scope(
                self.text,
                &mut self.scope,
                super::cache::MeasureKind::ContentWidths,
                text,
                style,
                None,
                options,
                |t| {
                    if t.can_fast_plain_ascii_widths(style, options)
                        && crate::layout::rich::scan_printable_ascii_mask(text.as_bytes()).is_some()
                    {
                        let style_key = super::cache::StyleKey::from(style);
                        let wrap_anywhere = options.is_wrap_anywhere();
                        let (ascii_opt, mutated) = if let Some((_, _, cached)) = ascii_cache
                            .iter()
                            .flatten()
                            .find(|(k, w, _)| *k == style_key && *w == wrap_anywhere)
                        {
                            (cached.clone(), false)
                        } else {
                            let loaded = t.ascii_line(style, 1.0, wrap_anywhere);
                            ascii_cache[*ascii_cursor] = Some((style_key, wrap_anywhere, loaded.clone()));
                            *ascii_cursor = (*ascii_cursor + 1) % ascii_cache.len();
                            (loaded, true)
                        };
                        if let Some(ascii) = ascii_opt
                            && let Some(widths) = t.try_content_widths_plain_ascii(text, style, options, Some(&ascii))
                        {
                            return (widths, mutated);
                        }
                    }
                    (t.content_widths_styled(text, &[], &[], style, options), true)
                },
            );
            if self.scope != prev_scope {
                self.clear_local_caches();
            }
            return out;
        }
        let prev_scope = self.scope;
        let out = self.text.content_widths_styled(text, spans, span_styles, style, options);
        let next_scope = super::cache::scope_of(self.text);
        if next_scope != prev_scope {
            self.scope = next_scope;
            self.clear_local_caches();
        }
        out
    }

    /// Evaluates exact 0-ULP `(min-content, max-content)` widths for a single Markdown
    /// `OPEN + ascii + CLOSE` inline-code span using a sentinel-verified cached metric entry, or
    /// returns `None` when the cell must fall back to [`Self::content_widths`].
    #[allow(clippy::too_many_arguments)]
    pub fn content_widths_padded_ascii_code(
        &mut self,
        text: &str,
        style: TextStyle,
        pad_size: Option<f32>,
        pad_letter_spacing: Option<f32>,
        code_weight: Option<f32>,
        code_size: Option<f32>,
        code_features: &[([u8; 4], u16)],
        options: RichLayoutOptions,
    ) -> Option<(f32, f32)> {
        let (bytes, mask) = crate::layout::rich::scan_padded_code_inner(text)?;
        let params = crate::layout::rich::PaddedCodeParams {
            style,
            pad_size,
            pad_letter_spacing,
            code_weight,
            code_size,
            code_features,
            options,
        };
        let key_ref = params.key_ref();
        if let Some((_, cached)) = self.padded_cache.iter().flatten().find(|(k, _)| k.matches(&key_ref)) {
            return crate::layout::rich::eval_padded_ascii_code(text, bytes, mask, cached.as_ref()?);
        }
        let (metrics, cacheable, changed) = self.text.resolve_padded_ascii_code(&mut self.scope, &params);
        if changed {
            self.clear_local_caches();
        } else if cacheable {
            self.padded_cache[self.padded_cursor] = Some((key_ref.to_owned(), metrics.clone()));
            self.padded_cursor = (self.padded_cursor + 1) % self.padded_cache.len();
        }
        crate::layout::rich::eval_padded_ascii_code(text, bytes, mask, metrics.as_ref()?)
    }
}

/// Runs `f` with a [`ContentWidthsBatch`] bound to this thread's active [`crate::TextSystem`].
/// Callers must not invoke re-entrant free-standing measurement helpers (such as [`measure`] or
/// [`super::metrics_stamp`]) inside `f`.
#[doc(hidden)]
pub fn with_content_widths<R>(f: impl FnOnce(&mut ContentWidthsBatch<'_>) -> R) -> R {
    with_text(|text| {
        let scope = super::cache::scope_of(text);
        let mut batch = ContentWidthsBatch {
            text,
            scope,
            ascii_cache: [const { None }; 3],
            ascii_cursor: 0,
            padded_cache: [const { None }; 2],
            padded_cursor: 0,
        };
        f(&mut batch)
    })
}

/// The advance in points of `text` set on one line in `style`, unrounded: how much wider a row
/// of `El::advance_in` cells gets for it, to within a device pixel.
pub fn advance(text: &str, style: TextStyle) -> f32 {
    with_text(|t| {
        super::cache::get_or_measure(t, super::cache::MeasureKind::Advance, text, style, None, RichLayoutOptions::default(), |t| {
            if let Some(m) = t.try_measure_custom(text, style, crate::TextWidth::MaxContent, crate::PlainWrap::NoWrap, crate::Alignment::Start, crate::LineHeightMode::Relative, true, crate::DEFAULT_MONO_TAB_COLUMNS, 1.0) {
                return (m.full_width(), 0.0);
            }
            (t.layout_rich(text, &[], style, 1.0, None).full_width(), 0.0)
        }).0
    })
}

/// Where each line of `text` starts (byte offsets), set in the sans family at `size` points and
/// `weight` and wrapped at `width` points, as the runtime lays it out: for a page's harness to
/// compare with the browser's own lines (`platform/web.rs`, `__runeLines`).
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
#[doc(hidden)]
pub fn line_starts(text: &str, size: f32, weight: f32, width: f32) -> Vec<usize> {
    with_text(|t| {
        let l = t.layout_rich_with(text, &[], TextStyle::new(size, weight), 1.0, Some(width), RichLayoutOptions::default());
        l.lines().map(|line| line.text_range().start).collect()
    })
}

#[cfg(test)]
#[path = "widths_tests.rs"]
mod tests;

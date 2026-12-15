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

fn strip_trailing_line_break(mut range: Range<usize>, bytes: &[u8]) -> Range<usize> {
    while range.end > range.start && matches!(bytes.get(range.end - 1), Some(b'\n' | b'\r')) {
        range.end -= 1;
    }
    range
}

fn collect_layout_line_metrics(
    layout: &parley::Layout<crate::Ink>,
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
        if t.has_measurer() && options.text_dir_value() != crate::TextDir::Fixed(crate::Flow::Rtl) {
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

/// Maximum byte length of a single streaming measurement chunk (matches
/// `LAYOUT_CX_RESET_TEXT_BYTES` so `layout_cx_scratch` stays `Normal` and `Shaper` stays warm).
const MAX_STREAM_CHUNK_BYTES: usize = crate::layout::cache::LAYOUT_CX_RESET_TEXT_BYTES;
/// Maximum logical lines per streaming measurement chunk so `Layout<Ink>` scratch stays bounded
/// even on newline-dense documents (`"\n".repeat(N)`).
const MAX_STREAM_CHUNK_LINES: usize = 512;

#[inline]
fn strip_cr(bytes: &[u8], start: usize, nl: usize) -> usize {
    if nl > start && bytes[nl - 1] == b'\r' {
        nl - 1
    } else {
        nl
    }
}

#[inline]
fn ascii_printable_or_tab_sample(bytes: &[u8], out: &mut [u8; 96]) -> Option<usize> {
    let mut mask = 0u128;
    for &b in bytes {
        if (0x20..=0x7E).contains(&b) {
            mask |= 1u128 << b;
        } else if b == b'\t' {
            mask |= 1u128 << b' ';
        } else {
            return None;
        }
    }
    let mut n = 0usize;
    for b in 0x20u8..=0x7Eu8 {
        if (mask & (1u128 << b)) != 0 {
            out[n] = b;
            n += 1;
        }
    }
    (n > 0).then_some(n)
}

#[inline]
fn make_stream_input<'a>(
    content: &'a str,
    style: TextStyle,
    options: RichLayoutOptions,
) -> crate::TextInput<'a> {
    crate::TextInput {
        mono_tab_columns: options.mono_tab_columns_value(),
        line_height_mode: options.line_height_mode_value(),
        wrap_anywhere: options.is_wrap_anywhere(),
        dir: options.text_dir_value(),
        ..crate::TextInput::plain(content, &[], style)
    }
}

fn shape_stream_chunk(
    t: &mut crate::TextSystem,
    chunk: &str,
    style: TextStyle,
    max_width: Option<f32>,
    options: RichLayoutOptions,
    keep: crate::layout::cache::Keep,
    ephemeral_primed: &mut bool,
) -> std::rc::Rc<crate::Layout<crate::Ink>> {
    if keep == crate::layout::cache::Keep::Owned && !*ephemeral_primed {
        t.layouts.put_ephemeral(std::rc::Rc::new(crate::Layout::default()));
        *ephemeral_primed = true;
    }
    let input = make_stream_input(chunk, style, options);
    t.layout_input_mode(&input, 1.0, max_width, options.alignment(), keep, false, false, true)
}

fn emit_layout_heights(
    layout: &parley::Layout<crate::Ink>,
    chunk_bytes: &[u8],
    base_offset: usize,
    on_line: &mut impl FnMut(Range<usize>, f32),
) {
    for line in layout.lines() {
        let range = strip_trailing_line_break(line.text_range(), chunk_bytes);
        on_line((base_offset + range.start)..(base_offset + range.end), line.metrics().line_height);
    }
}

#[allow(clippy::too_many_arguments)]
fn stream_empty_line_height(
    t: &mut crate::TextSystem,
    cached: &mut Option<f32>,
    style: TextStyle,
    max_width: Option<f32>,
    options: RichLayoutOptions,
    secure: bool,
    ephemeral_primed: &mut bool,
) -> f32 {
    if let Some(h) = *cached {
        return h;
    }
    let keep = if secure {
        crate::layout::cache::Keep::Secret
    } else {
        crate::layout::cache::Keep::Owned
    };
    let layout = shape_stream_chunk(t, "\n", style, max_width, options, keep, ephemeral_primed);
    let h = layout
        .get(0)
        .map_or_else(|| style.line_px(), |line| line.metrics().line_height);
    if !secure {
        t.layouts.put_ephemeral(layout);
    }
    *cached = Some(h);
    h
}

/// Streams each visual line's UTF-8 byte range (without trailing `\r` or `\n`) and exact unrounded
/// typographic line height in logical points without populating `TextSystem`'s layout cache or
/// growing `parley::LayoutContext` scratch past `LAYOUT_CX_RESET_TEXT_BYTES`.
///
/// Produces bit-identical `(range, line_height)` pairs to [`measure_line_metrics_with`] while
/// reusing a single scoped ephemeral `Layout<Ink>` across bounded `<= 16 KiB` / `<= 512`-line
/// chunks. When `secure` is `true`, every chunk shapes in a throwaway `Keep::Secret` context.
#[doc(hidden)]
pub fn measure_line_heights_with(
    text: &str,
    style: TextStyle,
    max_width: Option<f32>,
    options: RichLayoutOptions,
    secure: bool,
    mut on_line: impl FnMut(Range<usize>, f32),
) {
    if text.is_empty() {
        return;
    }
    let bytes = text.as_bytes();
    let len = bytes.len();
    with_text(|t| {
        if t.has_measurer() && options.text_dir_value() != crate::TextDir::Fixed(crate::Flow::Rtl) {
            let (width, wrap) = custom_width_wrap(max_width, options.is_wrap_anywhere());
            if let Some(m) = t.try_measure_custom(
                text,
                style,
                width,
                wrap,
                options.alignment(),
                options.line_height_mode_value(),
                true,
                options.mono_tab_columns_value(),
                1.0,
            ) {
                for line in m.lines {
                    let range = strip_trailing_line_break(line.bytes, bytes);
                    let height = if line.height.is_finite() && line.height > 0.0 {
                        line.height
                    } else {
                        0.0
                    };
                    on_line(range, height);
                }
                return;
            }
        }

        struct EphemeralGuard<'a>(&'a mut crate::TextSystem);
        impl Drop for EphemeralGuard<'_> {
            fn drop(&mut self) {
                self.0.layouts.clear_ephemeral();
            }
        }

        let guard = EphemeralGuard(t);
        let mut ephemeral_primed = false;
        let mut empty_h: Option<f32> = None;
        let normal_keep = if secure {
            crate::layout::cache::Keep::Secret
        } else {
            crate::layout::cache::Keep::Owned
        };

        let mut chunk_start = 0usize;
        while chunk_start < len {
            let limit = len.min(chunk_start.saturating_add(MAX_STREAM_CHUNK_BYTES));
            let mut last_nl: Option<usize> = None;
            let mut lines_in_chunk = 0usize;
            let mut hit_line_cap = false;
            let mut pos = chunk_start;
            while pos < limit {
                let Some(rel) = bytes[pos..limit].iter().position(|&b| b == b'\n') else {
                    break;
                };
                let nl = pos + rel;
                last_nl = Some(nl);
                lines_in_chunk += 1;
                pos = nl + 1;
                if lines_in_chunk >= MAX_STREAM_CHUNK_LINES {
                    hit_line_cap = true;
                    break;
                }
            }

            // Final chunk fits within both byte and line caps: `lines_in_chunk` newlines produce
            // `lines_in_chunk + 1` logical rows (including a trailing empty row), so only fold
            // the tail when `!hit_line_cap` (`<= MAX_STREAM_CHUNK_LINES` total logical rows).
            if limit == len && !hit_line_cap {
                let chunk = &text[chunk_start..len];
                let layout = shape_stream_chunk(
                    guard.0,
                    chunk,
                    style,
                    max_width,
                    options,
                    normal_keep,
                    &mut ephemeral_primed,
                );
                emit_layout_heights(&layout, chunk.as_bytes(), chunk_start, &mut on_line);
                if !secure {
                    guard.0.layouts.put_ephemeral(layout);
                }
                break;
            }

            if let Some(nl) = last_nl {
                let chunk_end = strip_cr(bytes, chunk_start, nl);
                if chunk_end == chunk_start {
                    let h = stream_empty_line_height(
                        guard.0,
                        &mut empty_h,
                        style,
                        max_width,
                        options,
                        secure,
                        &mut ephemeral_primed,
                    );
                    on_line(chunk_start..chunk_start, h);
                } else {
                    let chunk = &text[chunk_start..chunk_end];
                    let layout = shape_stream_chunk(
                        guard.0,
                        chunk,
                        style,
                        max_width,
                        options,
                        normal_keep,
                        &mut ephemeral_primed,
                    );
                    emit_layout_heights(&layout, chunk.as_bytes(), chunk_start, &mut on_line);
                    if !secure {
                        guard.0.layouts.put_ephemeral(layout);
                    }
                }
                if nl + 1 == len {
                    let h = stream_empty_line_height(
                        guard.0,
                        &mut empty_h,
                        style,
                        max_width,
                        options,
                        secure,
                        &mut ephemeral_primed,
                    );
                    on_line(len..len, h);
                }
                chunk_start = nl + 1;
                continue;
            }

            // Oversized single line (`> MAX_STREAM_CHUNK_BYTES` without `\n`).
            let first_nl = bytes[limit..].iter().position(|&b| b == b'\n').map(|o| limit + o);
            let line_end = match first_nl {
                Some(nl) => strip_cr(bytes, chunk_start, nl),
                None => len,
            };
            let line_text = &text[chunk_start..line_end];
            let mut sample_buf = [0u8; 96];
            if !secure
                && max_width.is_none()
                && let Some(sample_len) =
                    ascii_printable_or_tab_sample(line_text.as_bytes(), &mut sample_buf)
                && let Ok(sample) = std::str::from_utf8(&sample_buf[..sample_len])
            {
                let layout = shape_stream_chunk(
                    guard.0,
                    sample,
                    style,
                    None,
                    options,
                    crate::layout::cache::Keep::Owned,
                    &mut ephemeral_primed,
                );
                let h = layout
                    .get(0)
                    .map_or_else(|| style.line_px(), |line| line.metrics().line_height);
                guard.0.layouts.put_ephemeral(layout);
                on_line(chunk_start..line_end, h);
            } else {
                let layout = shape_stream_chunk(
                    guard.0,
                    line_text,
                    style,
                    max_width,
                    options,
                    crate::layout::cache::Keep::Secret,
                    &mut ephemeral_primed,
                );
                emit_layout_heights(&layout, line_text.as_bytes(), chunk_start, &mut on_line);
            }

            match first_nl {
                Some(nl) => {
                    if nl + 1 == len {
                        let h = stream_empty_line_height(
                            guard.0,
                            &mut empty_h,
                            style,
                            max_width,
                            options,
                            secure,
                            &mut ephemeral_primed,
                        );
                        on_line(len..len, h);
                    }
                    chunk_start = nl + 1;
                }
                None => break,
            }
        }
    });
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
    if options.text_dir_value() == crate::TextDir::Fixed(crate::Flow::Rtl) {
        return None;
    }
    let align = crate::PlainAlign::from_parley(options.alignment())?;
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
    let bb = layout.caret(at, parley::layout::Affinity::Downstream, 0.0);
    let x = bb.x0 as f32;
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
        let cursor = parley::editing::Cursor::from_byte_index(&l, at, parley::layout::Affinity::Downstream);
        let bb = crate::layout::cursor::cursor_geometry(&cursor, &l, 0.0);
        let x = bb.x0 as f32;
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
        let cursor = parley::editing::Cursor::from_byte_index(&l, at, parley::layout::Affinity::Downstream);
        let bb = crate::layout::cursor::cursor_geometry(&cursor, &l, 0.0);
        let x = bb.x0 as f32;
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
fn custom_width_wrap(max_width: Option<f32>, wrap_anywhere: bool) -> (crate::TextWidth, crate::PlainWrap) {
    match max_width {
        None => (crate::TextWidth::MaxContent, crate::PlainWrap::NoWrap),
        Some(w) if w <= 0.0 => (
            crate::TextWidth::MinContent,
            if wrap_anywhere { crate::PlainWrap::Anywhere } else { crate::PlainWrap::Word },
        ),
        Some(w) => (
            crate::TextWidth::AtMost(w),
            if wrap_anywhere { crate::PlainWrap::Anywhere } else { crate::PlainWrap::Word },
        ),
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
                if t.has_measurer() && options.text_dir_value() != crate::TextDir::Fixed(crate::Flow::Rtl) {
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

/// The advance in points of `text` set on one line in `style`, unrounded: how much wider a row
/// of `El::advance_in` cells gets for it, to within a device pixel.
pub fn advance(text: &str, style: TextStyle) -> f32 {
    with_text(|t| {
        super::cache::get_or_measure(t, super::cache::MeasureKind::Advance, text, style, None, RichLayoutOptions::default(), |t| {
            if let Some(m) = t.try_measure_custom(text, style, crate::TextWidth::MaxContent, crate::PlainWrap::NoWrap, parley::Alignment::Start, crate::LineHeightMode::Relative, true, crate::DEFAULT_MONO_TAB_COLUMNS, 1.0) {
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

//! Public opaque layout snapshot ([`MeasuredLayout`]) returned by [`layout`], [`layout_with`], and
//! [`layout_styled`] for caret placement, hit-testing, visual-line navigation, and selection boxes.

use std::fmt;
use std::ops::Range;
use std::rc::Rc;

use rune_core::tok::TextStyle;

use super::widths::{
    MeasuredLineMetrics, collect_layout_line_metrics, custom_width_wrap, strip_trailing_line_break,
};
use super::with_text;
use crate::{
    Affinity, BoundingBox, BrokenParagraph, CustomTextLayout, FontBlob, GlyphRunView,
    RichLayoutOptions, Span, SpanStyle, TextFlow,
};

/// One shaped, positioned glyph inside a [`MeasuredGlyphRun`], in logical points.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct MeasuredGlyph {
    /// Font-local glyph identifier (`0` is `.notdef`).
    pub id: u32,
    /// Glyph origin x in logical points relative to the layout's left edge.
    pub x: f32,
    /// Glyph origin y in logical points relative to the layout's top edge (y-down, baseline plus
    /// any shaping y offset).
    pub y: f32,
    /// Horizontal advance in logical points, including any justification adjustment.
    pub advance: f32,
}

/// One shaped glyph run on a visual line of a [`MeasuredLayout`], borrowing its resolved font and
/// variation coordinates without allocating.
#[derive(Clone, Copy)]
pub struct MeasuredGlyphRun<'a> {
    line: usize,
    run: GlyphRunView<'a>,
}

impl fmt::Debug for MeasuredGlyphRun<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MeasuredGlyphRun")
            .field("line", &self.line)
            .field("font_id", &self.font().id())
            .field("font_index", &self.font_index())
            .field("font_size", &self.font_size())
            .field("text_range", &self.text_range())
            .field("is_rtl", &self.is_rtl())
            .finish_non_exhaustive()
    }
}

impl<'a> MeasuredGlyphRun<'a> {
    /// Zero-based visual line index containing this run.
    #[inline]
    pub fn line(self) -> usize {
        self.line
    }

    /// The resolved font blob backing this run. Its [`FontBlob::id`] stays stable across layouts
    /// of the same font and can be used in a glyph atlas key.
    #[inline]
    pub fn font(self) -> &'a FontBlob {
        &self.run.face().blob
    }

    /// Raw SFNT font bytes (`.ttf`, `.otf`, or `.ttc`) for this run's resolved face.
    #[inline]
    pub fn font_data(self) -> &'a [u8] {
        self.run.face().blob.data()
    }

    /// Zero-based face index inside a font collection (`.ttc`), or `0` for single-face fonts.
    #[inline]
    pub fn font_index(self) -> u32 {
        self.run.face().index
    }

    /// Font em size in logical points.
    #[inline]
    pub fn font_size(self) -> f32 {
        self.run.font_size()
    }

    /// Normalized OpenType variation coordinates in F2Dot14 (`-16384..=16384`).
    #[inline]
    pub fn normalized_coords(self) -> &'a [i16] {
        self.run.normalized_coords()
    }

    /// UTF-8 byte range in the source text covered by this run slice.
    #[inline]
    pub fn text_range(self) -> Range<usize> {
        self.run.text_range()
    }

    /// Horizontal start offset in logical points relative to the layout's left edge.
    #[inline]
    pub fn offset(self) -> f32 {
        self.run.offset()
    }

    /// Baseline y in logical points relative to the layout's top edge (y-down).
    #[inline]
    pub fn baseline(self) -> f32 {
        self.run.baseline()
    }

    /// Total horizontal advance of this run in logical points.
    #[inline]
    pub fn advance(self) -> f32 {
        self.run.advance()
    }

    /// Whether this run is ordered right to left.
    #[inline]
    pub fn is_rtl(self) -> bool {
        self.run.is_rtl()
    }

    /// Positioned glyphs in visual paint order, without allocating.
    #[inline]
    pub fn glyphs(self) -> impl Iterator<Item = MeasuredGlyph> + 'a {
        self.run.positioned_glyphs().map(|g| MeasuredGlyph {
            id: g.id,
            x: g.x,
            y: g.y,
            advance: g.advance,
        })
    }
}

#[derive(Clone)]
enum LayoutInner {
    Single(Rc<BrokenParagraph>),
    Custom(Rc<CustomTextLayout>),
}

/// A laid-out text run in logical points, returned by [`layout`], [`layout_with`], and
/// [`layout_styled`].
///
/// Uses the same active [`crate::TextSystem`], fonts, layout cache, and optional
/// [`crate::TextMeasurer`] as [`super::measure_styled`].
#[derive(Clone)]
pub struct MeasuredLayout {
    inner: LayoutInner,
    size: (f32, f32),
    lines: Vec<MeasuredLineMetrics>,
    text_len: usize,
}

impl fmt::Debug for MeasuredLayout {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MeasuredLayout")
            .field("size", &self.size)
            .field("lines", &self.lines)
            .field("text_len", &self.text_len)
            .finish_non_exhaustive()
    }
}

#[inline]
fn bbox_rect(bb: BoundingBox) -> [f32; 4] {
    [
        bb.x0,
        bb.y0,
        (bb.x1 - bb.x0).max(0.0),
        (bb.y1 - bb.y0).max(0.0),
    ]
}

impl MeasuredLayout {
    #[inline]
    fn flow(&self) -> TextFlow<'_> {
        match &self.inner {
            LayoutInner::Single(l) => TextFlow::Single(l),
            LayoutInner::Custom(c) => TextFlow::Custom(c),
        }
    }

    /// The `(width, height)` in logical points, matching [`super::measure_styled`] for the same
    /// arguments.
    #[inline]
    pub fn size(&self) -> (f32, f32) {
        self.size
    }

    /// Visual line geometry in logical points, matching [`super::measure_line_metrics_styled`].
    /// Returns an empty `Vec` when the source text was empty.
    pub fn lines(&self) -> Vec<MeasuredLineMetrics> {
        self.lines.clone()
    }

    /// Caret rectangle `[x, y, w, h]` in logical points at UTF-8 `byte` with `affinity` and
    /// stroke `width`.
    pub fn caret(&self, byte: usize, affinity: Affinity, width: f32) -> [f32; 4] {
        let at = byte.min(self.text_len);
        bbox_rect(self.flow().caret(at, affinity, width))
    }

    /// Hit-tests a point `(x, y)` in logical points relative to the top-left of the layout,
    /// returning the nearest UTF-8 byte offset and its [`Affinity`].
    pub fn hit(&self, x: f32, y: f32) -> (usize, Affinity) {
        let hit = self.flow().hit(x, y);
        (hit.index, hit.side)
    }

    /// Returns the first (`!end`) or last (`end`) UTF-8 byte offset of the visual line containing
    /// `byte` with `affinity`, preserving affinity across soft-wrap boundaries.
    pub fn line_edge(&self, byte: usize, affinity: Affinity, end: bool) -> (usize, Affinity) {
        let at = byte.min(self.text_len);
        self.flow().line_edge_with_affinity(at, affinity, end)
    }

    /// Moves one visual line down (`down`) or up (`!down`) from `byte` with `affinity`, aiming for
    /// `goal_x` in logical points (or the caret's current `x` when `None`).
    ///
    /// Returns `Some((byte, affinity, goal_x))`, or `None` when already on the first (moving up)
    /// or last (moving down) visual line.
    pub fn move_line(
        &self,
        byte: usize,
        affinity: Affinity,
        down: bool,
        goal_x: Option<f32>,
    ) -> Option<(usize, Affinity, f32)> {
        let at = byte.min(self.text_len);
        self.flow().move_line_strict(at, affinity, down, goal_x)
    }

    /// Returns `(line, total)`: the 0-based visual line index holding `byte` with `affinity` and
    /// the total visual line count (`total >= 1`).
    pub fn visual_line(&self, byte: usize, affinity: Affinity) -> (usize, usize) {
        let at = byte.min(self.text_len);
        self.flow().visual_line(at, affinity)
    }

    /// Selection rectangles covering UTF-8 byte `range`, each as `([x, y, w, h], baseline)` in
    /// logical points.
    pub fn range_boxes(&self, range: Range<usize>) -> Vec<([f32; 4], f32)> {
        let a = range.start.min(self.text_len);
        let b = range.end.min(self.text_len);
        if a >= b {
            return Vec::new();
        }
        self.flow()
            .range_boxes(a, b, false)
            .into_iter()
            .map(|(bb, baseline)| (bbox_rect(bb), baseline))
            .collect()
    }

    /// Whether the paragraph's resolved base direction reads right to left.
    #[inline]
    pub fn is_rtl(&self) -> bool {
        match &self.inner {
            LayoutInner::Single(l) => l.is_rtl(),
            LayoutInner::Custom(_) => false,
        }
    }

    /// Moves the caret one grapheme cluster, or one `word`, to the `right` (or left when `!right`)
    /// as drawn on its visual line.
    ///
    /// Word moves follow the current platform's `text_input` convention: on macOS and iOS a
    /// forward word move stops at the end of the word; on Windows and Linux it continues past
    /// trailing spaces to the next word's start. Returns `None` past the visual line's edge, or
    /// when the layout came from a custom [`crate::TextMeasurer`].
    pub fn move_visually(
        &self,
        byte: usize,
        affinity: Affinity,
        right: bool,
        word: bool,
    ) -> Option<(usize, Affinity)> {
        let LayoutInner::Single(l) = &self.inner else {
            return None;
        };
        let at = byte.min(self.text_len);
        let (mut j, mut side) = crate::layout::cursor::visual_step(l, at, affinity, right, word)?;
        if word && !rune_core::KeyPlatform::current().mac() {
            while crate::layout::cursor::space_ahead(l, j, side, right)
                && let Some((k, s)) = crate::layout::cursor::visual_step(l, j, side, right, false)
            {
                if (k, s) == (j, side) {
                    break;
                }
                (j, side) = (k, s);
            }
        }
        Some((j, side))
    }

    /// The shaped glyph runs and their resolved fonts, line by line in visual paint order.
    ///
    /// Yields nothing when the layout is empty or came from a custom [`crate::TextMeasurer`].
    pub fn glyph_runs(&self) -> impl Iterator<Item = MeasuredGlyphRun<'_>> + '_ {
        let single = match &self.inner {
            LayoutInner::Single(l) => Some(l.as_ref()),
            LayoutInner::Custom(_) => None,
        };
        single.into_iter().flat_map(|l| {
            l.lines().enumerate().flat_map(|(line_ix, line)| {
                line.glyph_runs()
                    .map(move |run| MeasuredGlyphRun { line: line_ix, run })
            })
        })
    }
}

fn normalize_no_wrap_ranges(text: &str, ranges: &[Range<usize>]) -> Vec<(u32, u32)> {
    if ranges.is_empty() {
        return Vec::new();
    }
    let len = text.len().min(u32::MAX as usize);
    let mut out = Vec::with_capacity(ranges.len());
    for r in ranges {
        let start = r.start.min(len);
        let end = r.end.min(len);
        if start < end && text.is_char_boundary(start) && text.is_char_boundary(end) {
            out.push((start as u32, end as u32));
        }
    }
    if out.len() > 1 {
        rune_core::sort::sort_u32_pairs(&mut out);
        // Merge overlapping ranges while keeping touching adjacent ranges separate so a soft
        // break at their shared boundary remains allowed, matching `El::no_wrap_ranges`.
        out.dedup_by(|next, prev| {
            if next.0 < prev.1 {
                prev.1 = prev.1.max(next.1);
                true
            } else {
                false
            }
        });
    }
    out
}

/// Lays out `text` (with `spans`) in `style`, wrapped at `max_width` logical points when given,
/// returning a [`MeasuredLayout`] for geometry, caret, hit-testing, and selection queries.
pub fn layout(
    text: &str,
    spans: &[Span],
    style: TextStyle,
    max_width: Option<f32>,
) -> MeasuredLayout {
    layout_with(text, spans, style, max_width, RichLayoutOptions::default())
}

/// Like [`layout`], laid out with [`RichLayoutOptions`].
pub fn layout_with(
    text: &str,
    spans: &[Span],
    style: TextStyle,
    max_width: Option<f32>,
    options: RichLayoutOptions,
) -> MeasuredLayout {
    layout_styled(text, spans, &[], style, max_width, options)
}

/// Like [`layout_with`], applying per-range [`SpanStyle`] font family and OpenType feature
/// overrides, with the same arguments and size as [`super::measure_styled`].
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

/// Like [`layout_styled`], preventing soft line breaks strictly inside each UTF-8 byte range in
/// `no_wrap_ranges`, matching `El::no_wrap_ranges` while keeping [`RichLayoutOptions`] `Copy`.
///
/// Ranges are clamped to `text.len()`; empty ranges and ranges whose endpoints are not UTF-8 char
/// boundaries are ignored. Overlapping ranges merge, while touching adjacent ranges stay separate
/// so a soft break at their shared boundary remains allowed.
pub fn layout_styled_no_wrap(
    text: &str,
    spans: &[Span],
    span_styles: &[SpanStyle],
    no_wrap_ranges: &[Range<usize>],
    style: TextStyle,
    max_width: Option<f32>,
    options: RichLayoutOptions,
) -> MeasuredLayout {
    let lh_mode = options.line_height_mode_value();
    let bytes = text.as_bytes();
    let no_wrap = normalize_no_wrap_ranges(text, no_wrap_ranges);
    with_text(|t| {
        if spans.is_empty()
            && span_styles.is_empty()
            && no_wrap.is_empty()
            && t.has_measurer()
            && options.language_value().is_none()
            && options.word_break_value() == crate::WordBreak::Normal
            && !options.is_wrap_trailing_spaces()
            && options.text_box_trim_value() == crate::TextBoxTrim::None && options.has_default_font_extras()
            && options.text_dir_value() != crate::TextDir::Fixed(crate::Flow::Rtl)
        {
            let (width, wrap) = custom_width_wrap(max_width, options.is_wrap_anywhere());
            if let Some(m) = t.try_measure_custom(
                text,
                style,
                width,
                wrap,
                options.alignment(),
                lh_mode,
                true,
                options.mono_tab_columns_value(),
                1.0,
            ) {
                let w = if max_width.is_some() {
                    m.width()
                } else {
                    m.full_width()
                };
                let size = (
                    crate::text_width(w),
                    m.spec_height_px(style, 1.0, true, lh_mode),
                );
                let lines = if text.is_empty() {
                    Vec::new()
                } else {
                    m.lines
                        .iter()
                        .map(|line| {
                            let range = strip_trailing_line_break(line.bytes.clone(), bytes);
                            let block_min = if line.top.is_finite() { line.top } else { 0.0 };
                            let height = if line.height.is_finite() && line.height > 0.0 {
                                line.height
                            } else {
                                0.0
                            };
                            MeasuredLineMetrics {
                                range,
                                baseline: line.baseline,
                                block_min,
                                block_max: block_min + height,
                                line_height: height,
                            }
                        })
                        .collect()
                };
                let custom = CustomTextLayout::new(m, 1.0);
                return MeasuredLayout {
                    inner: LayoutInner::Custom(Rc::new(custom)),
                    size,
                    lines,
                    text_len: text.len(),
                };
            }
        }
        let l = if spans.is_empty()
            && span_styles.is_empty()
            && no_wrap.is_empty()
            && options == RichLayoutOptions::default()
        {
            t.layout_rich(text, &[], style, 1.0, max_width)
        } else {
            t.layout_rich_styled_no_wrap(
                text,
                spans,
                span_styles,
                &no_wrap,
                style,
                1.0,
                max_width,
                options,
            )
        };
        let w = if max_width.is_some() {
            l.width()
        } else {
            l.full_width()
        };
        let size = (
            crate::text_width(w),
            crate::line_metrics::spec_height_with_mode(&l, style, 1.0, true, lh_mode),
        );
        let lines = if text.is_empty() {
            Vec::new()
        } else {
            collect_layout_line_metrics(&l, bytes)
        };
        MeasuredLayout {
            inner: LayoutInner::Single(l),
            size,
            lines,
            text_len: text.len(),
        }
    })
}

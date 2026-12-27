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
    Affinity, BoundingBox, BrokenParagraph, CustomTextLayout, RichLayoutOptions, Span, SpanStyle,
    TextFlow,
};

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
    let lh_mode = options.line_height_mode_value();
    let bytes = text.as_bytes();
    with_text(|t| {
        if spans.is_empty()
            && span_styles.is_empty()
            && t.has_measurer()
            && options.language_value().is_none()
            && options.word_break_value() == crate::WordBreak::Normal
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
            && options == RichLayoutOptions::default()
        {
            t.layout_rich(text, &[], style, 1.0, max_width)
        } else {
            t.layout_rich_styled(text, spans, span_styles, style, 1.0, max_width, options)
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

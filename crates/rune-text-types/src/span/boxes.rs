//! Inline element slots and padded span boxes.

use rune_core::color::Color;

use super::nonneg_pt;

/// Tags the inline boxes around padded [`SpanBox`] ranges: the rest of the id is the box's index
/// shifted left once, with the low bit set on the trailing spacer.
#[doc(hidden)]
pub const SPAN_BOX: u64 = 1 << 61;

/// Tags in-flow element [`InlineBox`] slots: the lower bits carry the index into the slice of
/// [`InlineBoxRun`]s passed to shaping.
#[doc(hidden)]
pub const INLINE_BOX: u64 = 1 << 60;

/// Vertical alignment of an [`InlineBox`] within its text line.
///
/// Follows CSS Inline Layout Level 3 `vertical-align` for [`Baseline`](Self::Baseline),
/// [`Middle`](Self::Middle), [`TextTop`](Self::TextTop), and [`TextBottom`](Self::TextBottom),
/// with [`TextCenter`](Self::TextCenter) centring the box on the font's ascent/descent box so
/// taller boxes grow line height symmetrically.
///
/// ```
/// use rune_text::{InlineAlign, InlineBox};
///
/// let slot = InlineBox::new(72.0, 18.0).align(InlineAlign::TextCenter);
/// assert_eq!(slot, InlineBox::new(72.0, 18.0).align(InlineAlign::TextCenter));
/// ```
#[non_exhaustive]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum InlineAlign {
    /// Aligns the box's baseline (its bottom edge, or [`InlineBox::baseline`] points below its
    /// top) with the text line's baseline (CSS `vertical-align: baseline`).
    #[default]
    Baseline,
    /// Centres the box vertically between the primary font's ascent and descent so boxes taller
    /// than the line grow line height symmetrically above and below the text.
    TextCenter,
    /// Aligns the box's vertical midpoint with the baseline plus half the parent font's x-height
    /// (CSS `vertical-align: middle`).
    Middle,
    /// Aligns the box's top edge with the parent font's ascent (CSS `vertical-align: text-top`).
    TextTop,
    /// Aligns the box's bottom edge with the parent font's descent (CSS `vertical-align: text-bottom`).
    TextBottom,
}

/// Fixed-size room reserved inline in a text run (an atomic CSS `display: inline-block` slot).
///
/// Pass to `El::inline` to lay out a child element inside wrapped text lines, or to
/// [`measure_inline`](crate::measure_inline) / [`measure_inline_with`](crate::measure_inline_with)
/// to measure the resulting paragraph width and height ahead of layout.
///
/// ```
/// use rune_text::{InlineAlign, InlineBox};
///
/// let badge = InlineBox::new(72.0, 18.0).align(InlineAlign::TextCenter);
/// let math = InlineBox::new(24.0, 16.0).baseline(12.0);
/// assert_ne!(badge, math);
/// ```
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct InlineBox {
    width: f32,
    height: f32,
    align: InlineAlign,
    baseline: Option<f32>,
    keep_with_prev: bool,
    keep_with_next: bool,
}

const _: () = assert!(std::mem::size_of::<InlineBox>() == 20);

impl InlineBox {
    /// Reserves a `width` by `height` box in points, aligned on the [`InlineAlign::Baseline`].
    /// Negative or non-finite dimensions clamp to `0.0`.
    pub const fn new(width: f32, height: f32) -> Self {
        Self {
            width: nonneg_pt(width),
            height: nonneg_pt(height),
            align: InlineAlign::Baseline,
            baseline: None,
            keep_with_prev: false,
            keep_with_next: false,
        }
    }

    /// Sets how the box aligns vertically within its line ([`InlineAlign::Baseline`] by default).
    pub const fn align(mut self, align: InlineAlign) -> Self {
        self.align = align;
        self
    }

    /// Places the box's baseline `points` below its top edge when aligned with
    /// [`InlineAlign::Baseline`] (defaults to the box's bottom edge). Negative or non-finite
    /// values clamp to `0.0`.
    pub const fn baseline(mut self, points: f32) -> Self {
        self.baseline = Some(nonneg_pt(points));
        self
    }

    /// Keeps this box on the same line as the content immediately following it (suppressing soft
    /// and emergency breaks after the box, including across an intervening space, while still
    /// honouring explicit newlines). Useful for verse numbers or leading badges.
    pub const fn keep_with_next(mut self, keep: bool) -> Self {
        self.keep_with_next = keep;
        self
    }

    /// Keeps this box on the same line as the content immediately preceding it (suppressing soft
    /// and emergency breaks before the box). Useful for footnote markers or trailing badges.
    pub const fn keep_with_prev(mut self, keep: bool) -> Self {
        self.keep_with_prev = keep;
        self
    }

    #[doc(hidden)]
    pub const fn width(&self) -> f32 {
        self.width
    }

    #[doc(hidden)]
    pub const fn height(&self) -> f32 {
        self.height
    }

    #[doc(hidden)]
    pub const fn alignment(&self) -> InlineAlign {
        self.align
    }

    #[doc(hidden)]
    pub const fn baseline_offset(&self) -> Option<f32> {
        self.baseline
    }

    #[doc(hidden)]
    pub const fn keeps_with_prev(&self) -> bool {
        self.keep_with_prev
    }

    #[doc(hidden)]
    pub const fn keeps_with_next(&self) -> bool {
        self.keep_with_next
    }
}

/// An [`InlineBox`] attached before UTF-8 byte offset `at` of a text element, bound to child
/// ordinal `child`.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct InlineBoxRun {
    pub at: u32,
    pub slot: InlineBox,
    pub child: u32,
}

const _: () = assert!(std::mem::size_of::<InlineBoxRun>() == 28);

/// Height mode for a full-width block widget attached to a multi-line text field via
/// `El::line_widget_with_height` (or `El::line_widget` / `El::line_widget_auto`).
///
/// [`LineWidgetHeight::Fixed`] reserves an explicit height in logical points, while
/// [`LineWidgetHeight::Auto`] measures `child` at the field's content width and reserves its
/// exact laid-out height automatically.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum LineWidgetHeight {
    /// Reserves an explicit fixed height in logical points and sizes the child to that height.
    Fixed(f32),
    /// Measures the child at the text field's available content width with unconstrained vertical
    /// room and reserves its exact laid-out height automatically.
    Auto,
}

impl From<f32> for LineWidgetHeight {
    #[inline]
    fn from(height: f32) -> Self {
        Self::Fixed(height)
    }
}

/// A full-width block widget reserved below the visual line holding UTF-8 byte offset `at` of a
/// text field, bound to direct child ordinal `child` (`El::line_widget` / `El::line_widget_auto`).
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LineWidgetRun {
    pub at: u32,
    pub height: f32,
    pub child: u32,
    pub auto: bool,
}

/// Default vertical padding in points above ascent and below descent for a [`SpanBox`].
const DEFAULT_SPAN_BOX_PAD_Y: f32 = 1.0;

/// Style for a padded inline box drawn around a UTF-8 byte range of text (including
/// `text_input` fields) via `El::span_box`, `El::span_boxes`, or `El::inline_code_box`.
///
/// Unlike [`Span::bg`](super::Span::bg), horizontal padding (`pad` / `pad_x`) reserves layout room in the line so
/// adjacent inline chips (such as a search filter's `from:` key and `ada` value) meet without
/// overlapping, [`Self::pad_y`] / [`Self::vpad`] control vertical room above ascent and below
/// descent (`1.0` pt each by default), and [`Self::corners`] sets per-corner radii `[top_left,
/// top_right, bottom_right, bottom_left]` in CSS `border-radius` order (matching `El::corners`).
/// When a box wraps across multiple lines, corners and border strokes on broken vertical edges are
/// omitted (matching CSS `box-decoration-break: slice`).
///
/// ```
/// use rune_core::color::Color;
/// use rune_text::SpanBox;
///
/// let key = SpanBox::new()
///     .bg(Color { r: 0.2, g: 0.2, b: 0.25, a: 1.0 })
///     .pad_x(6.0, 4.0)
///     .pad_y(2.0, 1.0)
///     .corners([4.0, 0.0, 0.0, 4.0]);
/// let val = SpanBox::new()
///     .bg(Color { r: 0.15, g: 0.35, b: 0.65, a: 1.0 })
///     .pad_x(4.0, 6.0)
///     .corners([0.0, 4.0, 4.0, 0.0])
///     .border(Color { r: 0.4, g: 0.6, b: 1.0, a: 0.8 }, 1.0);
/// ```
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SpanBox {
    bg: Option<Color>,
    pad_left: f32,
    pad_right: f32,
    pad_top: f32,
    pad_bottom: f32,
    corners: [f32; 4],
    border: Option<(Color, f32)>,
    open_start: bool,
    open_end: bool,
}

impl Default for SpanBox {
    fn default() -> Self {
        Self::new()
    }
}

impl SpanBox {
    /// An empty box with no fill, no border, zero horizontal padding, `1.0` pt vertical padding
    /// above ascent and below descent, and the default [`SPAN_RADIUS`](crate::SPAN_RADIUS) corner
    /// radius on all four corners.
    pub const fn new() -> Self {
        Self {
            bg: None,
            pad_left: 0.0,
            pad_right: 0.0,
            pad_top: DEFAULT_SPAN_BOX_PAD_Y,
            pad_bottom: DEFAULT_SPAN_BOX_PAD_Y,
            corners: [crate::SPAN_RADIUS; 4],
            border: None,
            open_start: false,
            open_end: false,
        }
    }

    /// Fill colour drawn behind the range and its horizontal padding.
    pub const fn bg(mut self, color: Color) -> Self {
        self.bg = Some(color);
        self
    }

    /// Symmetric layout-affecting horizontal padding in points on both sides of the range.
    /// Negative or non-finite values become `0.0`.
    pub const fn pad(mut self, pad: f32) -> Self {
        let p = nonneg_pt(pad);
        self.pad_left = p;
        self.pad_right = p;
        self
    }

    /// Asymmetric layout-affecting horizontal padding in points: `left` at the range's start and
    /// `right` at its end (in RTL text, leading and trailing inline padding). Negative or
    /// non-finite values become `0.0`.
    pub const fn pad_x(mut self, left: f32, right: f32) -> Self {
        self.pad_left = nonneg_pt(left);
        self.pad_right = nonneg_pt(right);
        self
    }

    /// Asymmetric vertical padding in points: `top` above the run's ascent and `bottom` below its
    /// descent (`1.0` on each side by default). Does not affect line height or horizontal layout;
    /// negative or non-finite values become `0.0`.
    pub const fn pad_y(mut self, top: f32, bottom: f32) -> Self {
        self.pad_top = nonneg_pt(top);
        self.pad_bottom = nonneg_pt(bottom);
        self
    }

    /// Symmetric vertical padding in points above the run's ascent and below its descent (`1.0` by
    /// default). Equivalent to [`Self::pad_y`]`(pad, pad)`; negative or non-finite values become
    /// `0.0`.
    pub const fn vpad(mut self, pad: f32) -> Self {
        let p = nonneg_pt(pad);
        self.pad_top = p;
        self.pad_bottom = p;
        self
    }

    /// Uniform corner radius in points for all four corners. Negative or non-finite values become
    /// `0.0`. Clamped to half the box's shorter side at paint time.
    pub const fn radius(mut self, radius: f32) -> Self {
        let r = nonneg_pt(radius);
        self.corners = [r; 4];
        self
    }

    /// Per-corner radii in points: `[top_left, top_right, bottom_right, bottom_left]`, matching
    /// CSS `border-radius` order and `El::corners`. Negative or non-finite values become `0.0`.
    pub const fn corners(mut self, corners: [f32; 4]) -> Self {
        self.corners = [
            nonneg_pt(corners[0]),
            nonneg_pt(corners[1]),
            nonneg_pt(corners[2]),
            nonneg_pt(corners[3]),
        ];
        self
    }

    /// Inset border ring `width` points wide inside the box edges (ignored when `width` is not
    /// finite and positive). Wrapped multi-line fragments omit the border stroke on broken
    /// vertical edges.
    pub const fn border(mut self, color: Color, width: f32) -> Self {
        self.border = if width > 0.0 && width.is_finite() { Some((color, width)) } else { None };
        self
    }

    #[doc(hidden)]
    pub const fn bg_color(&self) -> Option<Color> {
        self.bg
    }

    #[doc(hidden)]
    pub const fn pad_left(&self) -> f32 {
        self.pad_left
    }

    #[doc(hidden)]
    pub const fn pad_right(&self) -> f32 {
        self.pad_right
    }

    #[doc(hidden)]
    pub const fn pad_top(&self) -> f32 {
        self.pad_top
    }

    #[doc(hidden)]
    pub const fn pad_bottom(&self) -> f32 {
        self.pad_bottom
    }

    #[doc(hidden)]
    pub const fn corner_radii(&self) -> [f32; 4] {
        self.corners
    }

    #[doc(hidden)]
    pub const fn border_ring(&self) -> Option<(Color, f32)> {
        self.border
    }

    #[doc(hidden)]
    pub const fn with_open_edges(mut self, start: bool, end: bool) -> Self {
        self.open_start = self.open_start || start;
        self.open_end = self.open_end || end;
        self
    }

    #[doc(hidden)]
    pub const fn is_open_start(&self) -> bool {
        self.open_start
    }

    #[doc(hidden)]
    pub const fn is_open_end(&self) -> bool {
        self.open_end
    }

    #[doc(hidden)]
    pub const fn has_padding(&self) -> bool {
        self.pad_left > 0.0 || self.pad_right > 0.0
    }

    #[doc(hidden)]
    pub const fn is_painted(&self) -> bool {
        self.bg.is_some() || self.border.is_some()
    }

    #[doc(hidden)]
    pub const fn has_effect(&self) -> bool {
        self.is_painted() || self.has_padding()
    }
}

/// A [`SpanBox`] attached to UTF-8 byte range `start..end`.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SpanBoxRun {
    pub start: u32,
    pub end: u32,
    pub style: SpanBox,
}

//! Paint-only styled line decorations (`DecorationLine`, `DecorationStyle`, `TextDecoration`).
//!
//! Kept separate from literal-constructible [`Span`](super::Span) and shaping-only
//! [`SpanStyle`](super::SpanStyle) so adding, updating, or clearing styled underlines, overlines,
//! and strikethroughs never splits glyph runs or triggers Parley reshapes.

use std::ops::Range;

use super::style::FinitePt;
use rune_core::color::Color;

/// The corner radius in points of a span's rounded background unless its text element sets
/// another (`El::span_radius`).
pub const SPAN_RADIUS: f32 = 4.0;

/// Which horizontal line a [`TextDecoration`] paints across its UTF-8 byte range
/// (CSS `text-decoration-line`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum DecorationLine {
    /// Beneath the baseline (CSS `underline`).
    #[default]
    Underline,
    /// Across the vertical midpoint of the glyphs (CSS `line-through`).
    Strikethrough,
    /// Above the font ascent (CSS `overline`).
    Overline,
}

/// Stroke pattern for a [`TextDecoration`] (CSS `text-decoration-style`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum DecorationStyle {
    /// Single continuous stroke.
    #[default]
    Solid,
    /// Two parallel continuous strokes.
    Double,
    /// Repeating circular dots rendered in one analytic SDF quad.
    Dotted,
    /// Repeating horizontal dashes rendered in one analytic SDF quad.
    Dashed,
    /// Smooth repeating sine wave rendered in one analytic SDF quad.
    Wavy,
}

/// A paint-only styled line decoration over a UTF-8 byte range of text, matching CSS
/// `text-decoration-{line,style,color,thickness}` and `text-underline-offset`.
///
/// Drawn from the shaped layout's glyph boxes without splitting runs, so adding, moving, or
/// clearing decorations never reshapes text or shifts line breaks. Attach with
/// `El::text_decoration` or `El::text_decorations` on both static text and `text_input`.
#[derive(Clone, Copy, Debug, PartialEq, Hash)]
pub struct TextDecoration {
    #[doc(hidden)]
    pub start: u32,
    #[doc(hidden)]
    pub end: u32,
    line: DecorationLine,
    style: DecorationStyle,
    skip_ink: Option<bool>,
    color: Option<Color>,
    thickness: Option<FinitePt>,
    offset: Option<FinitePt>,
}

impl TextDecoration {
    /// Creates a solid [`TextDecoration`] of kind `line` over UTF-8 byte `range`, inheriting
    /// the span's or element's text colour and the font's default thickness and placement.
    pub fn new(range: Range<usize>, line: DecorationLine) -> Self {
        Self {
            start: range.start.min(u32::MAX as usize) as u32,
            end: range.end.min(u32::MAX as usize) as u32,
            line,
            style: DecorationStyle::Solid,
            skip_ink: None,
            color: None,
            thickness: None,
            offset: None,
        }
    }

    /// Creates a solid underline decoration over UTF-8 byte `range`.
    pub fn underline(range: Range<usize>) -> Self {
        Self::new(range, DecorationLine::Underline)
    }

    /// Creates a solid overline decoration over UTF-8 byte `range`.
    pub fn overline(range: Range<usize>) -> Self {
        Self::new(range, DecorationLine::Overline)
    }

    /// Creates a solid strikethrough decoration over UTF-8 byte `range`.
    pub fn strikethrough(range: Range<usize>) -> Self {
        Self::new(range, DecorationLine::Strikethrough)
    }

    /// Sets which decoration line to draw (underline, strikethrough, or overline).
    pub fn line(mut self, line: DecorationLine) -> Self {
        self.line = line;
        self
    }

    /// Sets the stroke pattern ([`DecorationStyle`]).
    pub fn style(mut self, style: DecorationStyle) -> Self {
        self.style = style;
        self
    }

    /// Shorthand for `.style(DecorationStyle::Solid)`.
    pub fn solid(self) -> Self {
        self.style(DecorationStyle::Solid)
    }

    /// Shorthand for `.style(DecorationStyle::Double)`.
    pub fn double(self) -> Self {
        self.style(DecorationStyle::Double)
    }

    /// Shorthand for `.style(DecorationStyle::Dotted)`.
    pub fn dotted(self) -> Self {
        self.style(DecorationStyle::Dotted)
    }

    /// Shorthand for `.style(DecorationStyle::Dashed)`.
    pub fn dashed(self) -> Self {
        self.style(DecorationStyle::Dashed)
    }

    /// Shorthand for `.style(DecorationStyle::Wavy)`.
    pub fn wavy(self) -> Self {
        self.style(DecorationStyle::Wavy)
    }

    /// Sets an explicit stroke colour (by default inherits the covering span's or text's colour).
    pub fn color(mut self, color: Color) -> Self {
        self.color = Some(color);
        self
    }

    /// Sets stroke thickness in logical points. Non-positive or non-finite values reset to the
    /// automatic default thickness (size-based for underlines, font-metric for overlines and
    /// strikethroughs).
    pub fn thickness(mut self, pt: f32) -> Self {
        self.thickness = (pt > 0.0).then(|| FinitePt::new(pt)).flatten();
        self
    }

    /// Sets the vertical offset in logical points, positive downward.
    ///
    /// For [`DecorationLine::Underline`], this is measured from the alphabetic baseline to the
    /// underline's top edge (matching CSS `text-underline-offset`). For
    /// [`DecorationLine::Strikethrough`] and [`DecorationLine::Overline`], it shifts the line
    /// relative to its default position. Non-finite values reset to the default position.
    pub fn offset(mut self, pt: f32) -> Self {
        self.offset = FinitePt::new(pt);
        self
    }

    /// Controls whether underlines and overlines break around intersecting glyph ink
    /// (CSS `text-decoration-skip-ink`).
    ///
    /// By default, solid, double, dotted, and dashed underlines and overlines skip ink (`true`),
    /// while [`DecorationStyle::Wavy`] stays continuous (`false`) so diagnostic squiggles remain
    /// unbroken. Strikethroughs never skip ink.
    pub fn skip_ink(mut self, skip: bool) -> Self {
        self.skip_ink = Some(skip);
        self
    }

    /// The UTF-8 byte range covered by this decoration.
    pub fn range(&self) -> Range<usize> {
        self.start as usize..self.end as usize
    }

    /// Returns this decoration with its UTF-8 byte range replaced by `range`.
    pub fn with_range(mut self, range: Range<usize>) -> Self {
        self.start = range.start.min(u32::MAX as usize) as u32;
        self.end = range.end.min(u32::MAX as usize) as u32;
        self
    }

    /// Which line this decoration paints.
    pub fn decoration_line(&self) -> DecorationLine {
        self.line
    }

    /// Stroke pattern of this decoration.
    pub fn decoration_style(&self) -> DecorationStyle {
        self.style
    }

    /// Explicit stroke colour, or `None` when inheriting span/text colour.
    pub fn decoration_color(&self) -> Option<Color> {
        self.color
    }

    /// Optional stroke thickness override in logical points.
    pub fn decoration_thickness(&self) -> Option<f32> {
        self.thickness.map(FinitePt::get)
    }

    /// Optional vertical offset override in logical points (positive downward).
    pub fn decoration_offset(&self) -> Option<f32> {
        self.offset.map(FinitePt::get)
    }

    /// Explicit ink-skipping override, or `None` when using the default for this line and style.
    pub fn decoration_skip_ink(&self) -> Option<bool> {
        self.skip_ink
    }

    /// Effective ink-skipping behaviour for this decoration.
    ///
    /// Always `false` for [`DecorationLine::Strikethrough`]. For underlines and overlines, returns
    /// the explicit [`Self::skip_ink`] override when set, or `true` for every style except
    /// [`DecorationStyle::Wavy`].
    pub fn skips_ink(&self) -> bool {
        if self.line == DecorationLine::Strikethrough {
            return false;
        }
        self.skip_ink.unwrap_or(self.style != DecorationStyle::Wavy)
    }
}

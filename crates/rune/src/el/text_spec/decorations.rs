//! Decorative text style types (`TextStroke`, `TextShadow`, `LineFill`, `Elide`) and effect
//! queries on [`TextSpec`].

use crate::color::Color;

use super::TextSpec;

/// Maximum authored glyph stroke width in points (`El::text_stroke`).
pub(crate) const MAX_TEXT_STROKE_WIDTH: f32 = 16.0;
/// Maximum authored glyph shadow blur radius in points (`El::text_shadow`).
pub(crate) const MAX_TEXT_SHADOW_BLUR: f32 = 32.0;

/// A glyph outline stroke drawn behind the text fill ([`El::text_stroke`](crate::El::text_stroke)).
///
/// `width` is the outer outline thickness in points (clamped to `0.0..=16.0`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TextStroke {
    pub width: f32,
    pub color: Color,
}

impl TextStroke {
    pub const fn new(width: f32, color: Color) -> Self {
        Self { width, color }
    }
}

/// A CSS-style drop shadow drawn behind text glyphs ([`El::text_shadow`](crate::El::text_shadow)).
///
/// `x` and `y` are the shadow offset in points (positive right/down). `blur` is the CSS
/// `text-shadow` blur radius in points (`blur = 2σ`, clamped to `0.0..=32.0`; `0.0` draws a
/// crisp hard drop shadow).
#[derive(Clone, Copy, Debug, PartialEq, Default)]
pub struct TextShadow {
    pub x: f32,
    pub y: f32,
    /// Twice the Gaussian's standard deviation, in points (CSS blur radius).
    pub blur: f32,
    pub color: Color,
}

impl TextShadow {
    pub const fn new(x: f32, y: f32, blur: f32, color: Color) -> Self {
        Self { x, y, blur, color }
    }
}

/// A display-only full-width line background fill and/or left vertical bar over the visual lines
/// intersecting UTF-8 bytes `start..end` of a [`text_input`](crate::text_input) or
/// [`text`](crate::text()) element (for fenced code blocks, block quotes, diff hunks, and similar
/// line-level decorations).
///
/// Attach with [`El::line_fill`](crate::El::line_fill) or [`El::line_fills`](crate::El::line_fills).
/// Drawn under the text across the full field width without altering [`TextEdit`](crate::TextEdit),
/// undo history, selection, or line wrapping.
///
/// ```
/// use rune::{Color, LineFill};
///
/// let code = LineFill::new(0, 24).bg(Color { r: 1.0, g: 1.0, b: 1.0, a: 0.06 });
/// let quote = LineFill::new(25, 60).left_bar(2.0, Color { r: 0.6, g: 0.6, b: 0.6, a: 0.8 });
/// ```
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LineFill {
    pub(crate) start: u32,
    pub(crate) end: u32,
    pub(crate) bg: Option<Color>,
    pub(crate) left_bar: Option<(f32, Color)>,
    pub(crate) radius: f32,
}

impl LineFill {
    /// A line decoration covering every visual line intersected by UTF-8 bytes `start..end`.
    ///
    /// The default corner radius for [`Self::bg`] is `6.0` points, matching rich `Block::Code`.
    pub const fn new(start: usize, end: usize) -> Self {
        let s = if start > u32::MAX as usize { u32::MAX } else { start as u32 };
        let e = if end > u32::MAX as usize { u32::MAX } else { end as u32 };
        Self { start: s, end: e, bg: None, left_bar: None, radius: 6.0 }
    }

    /// Full-width rounded background fill behind the covered lines.
    pub const fn bg(mut self, color: Color) -> Self {
        self.bg = Some(color);
        self
    }

    /// Vertical bar `width` points wide along the left edge of the covered lines (ignored when
    /// `width` is not finite and positive).
    pub const fn left_bar(mut self, width: f32, color: Color) -> Self {
        self.left_bar = if width > 0.0 && width.is_finite() { Some((width, color)) } else { None };
        self
    }

    /// Corner radius in points for [`Self::bg`] (`6.0` by default). Non-finite or negative
    /// values become `0.0`.
    pub const fn radius(mut self, radius: f32) -> Self {
        self.radius = if radius.is_finite() && radius > 0.0 { radius } else { 0.0 };
        self
    }

    /// The UTF-8 byte range this line fill covers.
    pub const fn range(&self) -> std::ops::Range<usize> {
        self.start as usize..self.end as usize
    }

    pub(crate) const fn is_visible(&self) -> bool {
        self.start < self.end && (self.bg.is_some() || self.left_bar.is_some())
    }
}

/// The part of an overflowing `truncate`d or `max_lines`-clamped text the ellipsis replaces.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Elide {
    /// [`El::truncate`](crate::El::truncate) and default [`El::max_lines`](crate::El::max_lines): keeps the start.
    #[default]
    End,
    /// [`El::truncate_middle`](crate::El::truncate_middle) and [`El::elide_middle`](crate::El::elide_middle): keeps the start and the end.
    Middle,
    /// [`El::truncate_head`](crate::El::truncate_head) and [`El::elide_head`](crate::El::elide_head): keeps the end.
    Head,
}

impl TextSpec {
    /// Whether this text fills its glyphs with a linear gradient (`El::text_gradient`).
    #[inline]
    pub(crate) fn has_text_gradient(&self) -> bool {
        self.cold.get().is_some_and(|c| c.text_gradient.as_deref().is_some_and(|g| !g.is_empty()))
    }

    /// Whether this text carries a visible glyph outline stroke or drop shadow.
    #[inline]
    pub(crate) fn has_glyph_effects(&self) -> bool {
        self.cold.get().is_some_and(|c| {
            c.text_stroke.is_some_and(|st| st.width > 0.0 && st.color.a > 0.0)
                || c.text_shadows.iter().any(|sh| sh.color.a > 0.0)
        })
    }

    /// Maximum outward visual bleed in points caused by `text_stroke` and `text_shadows` beyond
    /// normal glyph bounds (`0.0` for plain text).
    #[inline]
    pub(crate) fn effect_bleed_pt(&self) -> f32 {
        let Some(cold) = self.cold.get() else { return 0.0 };
        let stroke = cold
            .text_stroke
            .filter(|st| st.width > 0.0 && st.color.a > 0.0)
            .map_or(0.0, |st| st.width);
        let shadow = cold
            .text_shadows
            .iter()
            .filter(|sh| sh.color.a > 0.0)
            .fold(0.0f32, |acc, sh| {
                acc.max(sh.x.abs().max(sh.y.abs()) + sh.blur * 1.5 + stroke)
            });
        let bleed = stroke.max(shadow);
        if bleed > 0.0 { bleed + 1.0 } else { 0.0 }
    }
}

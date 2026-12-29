//! Decorative text style types (`TextStroke`, `TextShadow`, `LineFill`, `Elide`) and effect
//! queries on [`TextSpec`].

use crate::color::Color;

use super::TextSpec;

/// Maximum authored glyph stroke width in points (`El::text_stroke`).
#[doc(hidden)] pub const MAX_TEXT_STROKE_WIDTH: f32 = 16.0;
/// Maximum authored glyph shadow blur radius in points (`El::text_shadow`).
#[doc(hidden)] pub const MAX_TEXT_SHADOW_BLUR: f32 = 32.0;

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

#[inline]
const fn nonneg_pt(v: f32) -> f32 {
    if v.is_finite() && v > 0.0 { v } else { 0.0 }
}

#[inline]
fn f32_hash_bits(x: f32) -> u32 {
    if x == 0.0 { 0 } else if x.is_nan() { f32::NAN.to_bits() } else { x.to_bits() }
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
    #[doc(hidden)] pub start: u32,
    pub end: u32,
    #[doc(hidden)] pub bg: Option<Color>,
    pub left_bar: Option<(f32, Color)>,
    #[doc(hidden)] pub radius: f32,
    pub outset_x: f32,
    #[doc(hidden)] pub outset_y: f32,
}

impl std::hash::Hash for LineFill {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.start.hash(state);
        self.end.hash(state);
        self.bg.hash(state);
        self.left_bar.map(|(w, c)| (f32_hash_bits(w), c)).hash(state);
        f32_hash_bits(self.radius).hash(state);
        f32_hash_bits(self.outset_x).hash(state);
        f32_hash_bits(self.outset_y).hash(state);
    }
}

impl LineFill {
    /// A line decoration covering every visual line intersected by UTF-8 bytes `start..end`.
    ///
    /// The default corner radius for [`Self::bg`] is `6.0` points, matching rich `Block::Code`,
    /// and the default visual outset is `(0.0, 0.0)`.
    pub const fn new(start: usize, end: usize) -> Self {
        let s = if start > u32::MAX as usize { u32::MAX } else { start as u32 };
        let e = if end > u32::MAX as usize { u32::MAX } else { end as u32 };
        Self { start: s, end: e, bg: None, left_bar: None, radius: 6.0, outset_x: 0.0, outset_y: 0.0 }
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

    /// Corner radius in points for [`Self::bg`] (`6.0` by default). Non-finite, negative, or
    /// `-0.0` values become `+0.0`.
    pub const fn radius(mut self, radius: f32) -> Self {
        self.radius = nonneg_pt(radius);
        self
    }

    /// Visual outset (padding) in logical points added symmetrically outside the covered line
    /// bounds without shifting glyph layout (`(0.0, 0.0)` by default).
    ///
    /// `x` expands [`Self::bg`] on both the left and right edges (and shifts [`Self::left_bar`]
    /// left by `x` to stay aligned); `y` expands [`Self::bg`] and [`Self::left_bar`] above the
    /// first covered line and below the last. Non-finite, negative, or `-0.0` values become `+0.0`.
    pub const fn outset(mut self, x: f32, y: f32) -> Self {
        self.outset_x = nonneg_pt(x);
        self.outset_y = nonneg_pt(y);
        self
    }

    /// Horizontal visual outset in logical points applied to both the left and right edges
    /// (`0.0` by default). Non-finite, negative, or `-0.0` values become `+0.0`.
    pub const fn outset_x(mut self, x: f32) -> Self {
        self.outset_x = nonneg_pt(x);
        self
    }

    /// Vertical visual outset in logical points applied above the first covered line and below
    /// the last (`0.0` by default). Non-finite, negative, or `-0.0` values become `+0.0`.
    pub const fn outset_y(mut self, y: f32) -> Self {
        self.outset_y = nonneg_pt(y);
        self
    }

    /// The UTF-8 byte range this line fill covers.
    pub const fn range(&self) -> std::ops::Range<usize> {
        self.start as usize..self.end as usize
    }

    /// Background fill colour set by [`Self::bg`], if any.
    pub const fn bg_color(&self) -> Option<Color> {
        self.bg
    }

    /// Left vertical bar `(width, color)` set by [`Self::left_bar`], if any.
    pub const fn left_bar_spec(&self) -> Option<(f32, Color)> {
        self.left_bar
    }

    /// Corner radius in points for [`Self::bg`] (`6.0` by default).
    pub const fn corner_radius(&self) -> f32 {
        self.radius
    }

    /// Horizontal and vertical visual outsets `(outset_x, outset_y)` in logical points.
    pub const fn outsets(&self) -> (f32, f32) {
        (self.outset_x, self.outset_y)
    }

    #[doc(hidden)] pub const fn is_visible(&self) -> bool {
        self.start < self.end && (self.bg.is_some() || self.left_bar.is_some())
    }
}

/// The part of an overflowing `truncate`d or `max_lines`-clamped text the ellipsis replaces.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub enum Elide {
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
    #[doc(hidden)] pub fn has_text_gradient(&self) -> bool {
        self.cold.get().is_some_and(|c| c.text_gradient.as_deref().is_some_and(|g| !g.is_empty()))
    }

    /// Whether this text carries a visible glyph outline stroke or drop shadow.
    #[inline]
    #[doc(hidden)] pub fn has_glyph_effects(&self) -> bool {
        self.cold.get().is_some_and(|c| {
            c.text_stroke.is_some_and(|st| st.width > 0.0 && st.color.a > 0.0)
                || c.text_shadows.iter().any(|sh| sh.color.a > 0.0)
                || c.text_stroke_ranges.iter().any(|&(s, e, st)| s < e && st.is_some_and(|st| st.width > 0.0 && st.color.a > 0.0))
                || c.text_shadow_ranges.iter().any(|&(s, e, sh)| s < e && sh.is_some_and(|sh| sh.color.a > 0.0))
        })
    }

    /// Maximum outward visual bleed in points caused by `text_stroke`, `text_shadows`, and their
    /// per-range overrides beyond normal glyph bounds (`0.0` for plain text).
    #[inline]
    #[doc(hidden)] pub fn effect_bleed_pt(&self) -> f32 {
        let Some(cold) = self.cold.get() else { return 0.0 };
        let base_stroke = cold
            .text_stroke
            .filter(|st| st.width > 0.0 && st.color.a > 0.0)
            .map_or(0.0, |st| st.width);
        let stroke = cold
            .text_stroke_ranges
            .iter()
            .filter_map(|&(s, e, st)| (s < e).then_some(st).flatten())
            .filter(|st| st.width > 0.0 && st.color.a > 0.0)
            .fold(base_stroke, |acc, st| acc.max(st.width));
        let shadow_bleed = |acc: f32, sh: &TextShadow| {
            acc.max(sh.x.abs().max(sh.y.abs()) + sh.blur * 1.5 + stroke)
        };
        let base_shadow = cold
            .text_shadows
            .iter()
            .filter(|sh| sh.color.a > 0.0)
            .fold(0.0f32, shadow_bleed);
        let shadow = cold
            .text_shadow_ranges
            .iter()
            .filter_map(|(s, e, sh)| (s < e).then_some(sh.as_ref()).flatten())
            .filter(|sh| sh.color.a > 0.0)
            .fold(base_shadow, shadow_bleed);
        let bleed = stroke.max(shadow);
        if bleed > 0.0 { bleed + 1.0 } else { 0.0 }
    }

    /// Maximum outward visual bleed in points caused by [`LineFill::outset`] beyond normal text
    /// box bounds (`0.0` when no line fill has a positive outset).
    #[inline]
    #[doc(hidden)] pub fn line_fill_outset_pt(&self) -> f32 {
        let Some(cold) = self.cold.get() else { return 0.0 };
        cold.line_fills.iter().fold(0.0f32, |acc, f| acc.max(f.outset_x).max(f.outset_y))
    }

    /// Maximum outward visual bleed in points across glyph effects (`text_stroke` / `text_shadow`)
    /// and [`LineFill::outset`], used for visibility culling, scroll-reuse bounds, and rounded-clip
    /// isolation.
    #[inline]
    #[doc(hidden)] pub fn paint_bleed_pt(&self) -> f32 {
        self.effect_bleed_pt().max(self.line_fill_outset_pt())
    }
}

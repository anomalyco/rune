//! How a text field or selectable text paints its selection
//! ([`El::selection_style`](crate::El::selection_style)): the highlight under the selected text,
//! its corner radius, and the ink the selected glyphs take, while the window is active and while
//! it isn't, as a browser paints `::selection`.

use crate::color::Color;

/// Selection colours and highlight corner radius: active while the window has focus, inactive
/// while it doesn't. `None` ink keeps the text's own colours.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SelectionStyle {
    active: Color,
    active_ink: Option<Color>,
    inactive: Color,
    inactive_ink: Option<Color>,
    radius: f32,
}

impl SelectionStyle {
    /// Default highlight corner radius in logical points when no style overrides it.
    const DEFAULT_RADIUS: f32 = 2.0;
    /// Upper bound on highlight corner radius in logical points so device-pixel scaling stays finite.
    const MAX_RADIUS: f32 = 1e4;

    /// Chromium's default selection on Windows and Linux in either color scheme: its
    /// `kDefaultActiveSelectionBgColor` (#1967D2) and `kDefaultInactiveSelectionBgColor`
    /// (#C8C8C8) made see-through by `Color::BlendWithWhite` (alpha 0.8, so they look the same
    /// over white), with white text, and #323232 text while the window is inactive.
    pub fn chromium() -> Self {
        let c = |h: &str| crate::color::hex(h).unwrap_or(Color::TRANSPARENT);
        SelectionStyle { active: c("#0041c6cc"), active_ink: Some(Color::WHITE), inactive: c("#bababacc"), inactive_ink: Some(c("#323232")), radius: Self::DEFAULT_RADIUS }
    }

    /// `highlight` under the selected text, active or not, the text keeping its colours.
    pub const fn new(highlight: Color) -> Self {
        SelectionStyle { active: highlight, active_ink: None, inactive: highlight, inactive_ink: None, radius: Self::DEFAULT_RADIUS }
    }

    /// The selected glyphs take `ink` while the window is active.
    pub const fn ink(mut self, ink: Color) -> Self {
        self.active_ink = Some(ink);
        self
    }

    /// While the window is inactive, `highlight` under the selected text and `ink`, if any, on it.
    pub const fn inactive(mut self, highlight: Color, ink: Option<Color>) -> Self {
        self.inactive = highlight;
        self.inactive_ink = ink;
        self
    }

    /// Sets the highlight's corner radius in logical points (`2.0` by default).
    ///
    /// Non-finite, negative, or `-0.0` values become `+0.0` (square corners). Values larger than
    /// half the highlight's shorter side are capped when painted.
    #[inline]
    pub const fn radius(mut self, radius: f32) -> Self {
        self.radius = if radius.is_finite() && radius > 0.0 {
            if radius > Self::MAX_RADIUS { Self::MAX_RADIUS } else { radius }
        } else {
            0.0
        };
        self
    }

    /// The highlight corner radius in logical points for `style`, or the default `2.0` when `None`.
    #[inline]
    #[doc(hidden)] pub fn radius_of(style: Option<Self>) -> f32 {
        style.map_or(Self::DEFAULT_RADIUS, |st| st.radius)
    }

    /// The highlight and ink for a window that is `active`.
    #[doc(hidden)] pub fn pick(&self, active: bool) -> (Color, Option<Color>) {
        if active { (self.active, self.active_ink) } else { (self.inactive, self.inactive_ink) }
    }
}

/// Visual shape of a text field's insertion caret ([`CaretStyle::shape`]).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum CaretShape {
    /// Vertical bar at the insertion point (default).
    #[default]
    Bar,
    /// Solid block covering the grapheme cluster after the caret, painted behind the glyph with
    /// contrasting ink (falling back to a default cell width at end of line or in an empty field).
    Block,
    /// Horizontal underline beneath the grapheme cluster after the caret, using
    /// [`CaretStyle::width`] (default `1.5` pt) as its thickness.
    Underline,
}

/// Per-field insertion caret geometry and animation style
/// ([`El::caret_style`](crate::El::caret_style)).
///
/// Defaults match Rune's built-in caret (`width: 1.5` pt, `inset: 0.0` pt, `radius: 0.0` pt,
/// `pulse: None`, i.e. standard on/off blinking). Non-finite or out-of-range values are clamped
/// via [`Self::sanitized`] when applied to an element.
///
/// ```
/// use std::time::Duration;
/// use rune::{CaretShape, CaretStyle};
///
/// let pill = CaretStyle::new()
///     .width(2.5)
///     .inset(1.5)
///     .radius(1.25)
///     .pulse(Duration::from_millis(1200));
/// assert_eq!(pill.width, 2.5);
/// assert_eq!(pill.shape, CaretShape::Bar);
/// ```
#[derive(Debug, Clone, Copy, PartialEq)]
#[non_exhaustive]
pub struct CaretStyle {
    /// Caret width in logical points (default: `1.5` pt; clamped to `0.5..=64.0` pt). Also sets
    /// the line thickness for [`CaretShape::Underline`].
    pub width: f32,
    /// Additional vertical inset in logical points from both top and bottom of the caret
    /// (default: `0.0`, preserving the built-in 10% top/bottom line-box margin).
    pub inset: f32,
    /// Corner radius in logical points (e.g. `width * 0.5` for pill caps; default: `0.0`).
    pub radius: f32,
    /// Optional smooth pulse full-cycle period. When `Some`, opacity eases smoothly with a cosine
    /// curve instead of hard on/off blinking (clamped to `100 ms..=120 s`; zero disables pulse).
    pub pulse: Option<std::time::Duration>,
    /// Caret shape (default: [`CaretShape::Bar`]).
    pub shape: CaretShape,
    /// Optional glyph ink override for the character covered by [`CaretShape::Block`]. When `None`,
    /// black or white is chosen automatically from the caret colour's relative luminance.
    pub ink: Option<Color>,
}

impl Default for CaretStyle {
    #[inline]
    fn default() -> Self {
        Self::DEFAULT
    }
}

impl CaretStyle {
    /// Default insertion caret width in logical points (`1.5` pt).
    pub const DEFAULT_WIDTH: f32 = 1.5;
    /// Minimum sanitized caret width in logical points (`0.5` pt).
    pub const MIN_WIDTH: f32 = 0.5;
    /// Maximum sanitized caret width in logical points (`64.0` pt).
    pub const MAX_WIDTH: f32 = 64.0;
    /// Maximum sanitized vertical inset in logical points (`1024.0` pt; further clamped per line height).
    pub const MAX_INSET: f32 = 1024.0;
    /// Maximum sanitized corner radius in logical points (`64.0` pt; further capped at half the shorter edge).
    pub const MAX_RADIUS: f32 = 64.0;
    /// Minimum sanitized smooth pulse period (`100` ms).
    pub const MIN_PULSE: std::time::Duration = std::time::Duration::from_millis(100);
    /// Maximum sanitized smooth pulse period (`120` s).
    pub const MAX_PULSE: std::time::Duration = std::time::Duration::from_secs(120);
    /// Default caret style matching Rune's built-in 1.5 pt sharp blinking caret.
    pub const DEFAULT: Self = Self {
        width: Self::DEFAULT_WIDTH,
        inset: 0.0,
        radius: 0.0,
        pulse: None,
        shape: CaretShape::Bar,
        ink: None,
    };

    /// Creates the default caret style (`width: 1.5`, `inset: 0.0`, `radius: 0.0`, `pulse: None`).
    #[inline]
    pub const fn new() -> Self {
        Self::DEFAULT
    }

    /// Sets the caret width in logical points.
    #[inline]
    pub const fn width(mut self, width: f32) -> Self {
        self.width = width;
        self
    }

    /// Sets the additional vertical inset in logical points from both top and bottom of the caret.
    #[inline]
    pub const fn inset(mut self, inset: f32) -> Self {
        self.inset = inset;
        self
    }

    /// Sets the corner radius in logical points (e.g. `width * 0.5` for pill caps).
    #[inline]
    pub const fn radius(mut self, radius: f32) -> Self {
        self.radius = radius;
        self
    }

    /// Enables smooth cosine opacity pulsing with full-cycle `period`.
    #[inline]
    pub const fn pulse(mut self, period: std::time::Duration) -> Self {
        self.pulse = Some(period);
        self
    }

    /// Sets the optional smooth pulse period (`None` uses standard on/off blinking).
    #[inline]
    pub const fn with_pulse(mut self, period: Option<std::time::Duration>) -> Self {
        self.pulse = period;
        self
    }

    /// Sets the caret shape ([`CaretShape::Bar`], [`CaretShape::Block`], or
    /// [`CaretShape::Underline`]).
    #[inline]
    pub const fn shape(mut self, shape: CaretShape) -> Self {
        self.shape = shape;
        self
    }

    /// Overrides the glyph ink colour drawn over a [`CaretShape::Block`] caret.
    #[inline]
    pub const fn ink(mut self, ink: Color) -> Self {
        self.ink = Some(ink);
        self
    }

    /// Sets the optional glyph ink colour override for [`CaretShape::Block`] (`None` picks black or
    /// white automatically from the caret colour's luminance).
    #[inline]
    pub const fn with_ink(mut self, ink: Option<Color>) -> Self {
        self.ink = ink;
        self
    }

    /// Resolves the glyph ink colour drawn inside a [`CaretShape::Block`] caret of `caret_color`.
    #[inline]
    pub fn block_ink(self, caret_color: Color) -> Color {
        self.ink.unwrap_or_else(|| {
            if caret_color.luminance() > 0.179 {
                Color::BLACK
            } else {
                Color::WHITE
            }
        })
    }

    /// Returns a copy with non-finite or out-of-range values clamped to safe bounds:
    /// - `width`: `0.5..=64.0` pt (non-finite falls back to `1.5` pt).
    /// - `inset`: `0.0..=1024.0` pt (negative, `-0.0`, or non-finite becomes `0.0`).
    /// - `radius`: `0.0..=64.0` pt (negative, `-0.0`, or non-finite becomes `0.0`).
    /// - `pulse`: zero becomes `None`; positive durations clamp to `100 ms..=120 s`.
    #[inline]
    pub fn sanitized(self) -> Self {
        let clean_nonneg = |v: f32, max: f32| {
            if !v.is_finite() || v <= 0.0 {
                0.0
            } else {
                v.min(max)
            }
        };
        let width = if self.width.is_finite() {
            self.width.clamp(Self::MIN_WIDTH, Self::MAX_WIDTH)
        } else {
            Self::DEFAULT_WIDTH
        };
        let inset = clean_nonneg(self.inset, Self::MAX_INSET);
        let radius = clean_nonneg(self.radius, Self::MAX_RADIUS);
        let pulse = self.pulse.and_then(|d| {
            if d.is_zero() {
                None
            } else {
                Some(d.clamp(Self::MIN_PULSE, Self::MAX_PULSE))
            }
        });
        Self { width, inset, radius, pulse, shape: self.shape, ink: self.ink }
    }

    /// Whether every field matches [`Self::DEFAULT`] bit-for-bit.
    #[inline]
    pub fn is_default(self) -> bool {
        self.bits() == Self::DEFAULT.bits()
    }

    #[inline]
    #[doc(hidden)] pub fn bits(self) -> (u32, u32, u32, Option<std::time::Duration>, CaretShape, Option<[u32; 4]>) {
        (self.width.to_bits(), self.inset.to_bits(), self.radius.to_bits(), self.pulse, self.shape, self.ink.map(|c| [c.r.to_bits(), c.g.to_bits(), c.b.to_bits(), c.a.to_bits()]))
    }
}

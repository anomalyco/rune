//! Animated fill and stroke styles ([`VectorPaint`], [`VectorFill`], [`VectorStroke`]) for
//! retained vector scenes.

use rune_core::color::Color;
use rune_shape::{DEFAULT_MITER_LIMIT, FillRule, Gradient as ShapeGradient, LineCap, LineJoin, MAX_MITER_LIMIT, StrokeStyle};

use super::sink::ResolvedPaint;
use super::track::{Track, TrackActivity};

#[inline]
pub(super) fn max_dur(a: f32, b: f32) -> f32 {
    let a = if a.is_finite() && a > 0.0 { a } else { 0.0 };
    let b = if b.is_finite() && b > 0.0 { b } else { 0.0 };
    a.max(b)
}

/// Animated fill paint on a [`VectorFill`].
#[derive(Clone, Debug, PartialEq)]
pub enum VectorPaint {
    /// Solid or animated linear-sRGB colour (interpolated in premultiplied OKLab).
    Solid(Track<Color>),
    /// Solid or animated linear/radial shape gradient.
    Gradient(Track<ShapeGradient>),
}

impl From<Color> for VectorPaint {
    #[inline]
    fn from(color: Color) -> Self {
        Self::Solid(Track::constant(color))
    }
}

impl From<Track<Color>> for VectorPaint {
    #[inline]
    fn from(track: Track<Color>) -> Self {
        Self::Solid(track)
    }
}

impl From<ShapeGradient> for VectorPaint {
    #[inline]
    fn from(gradient: ShapeGradient) -> Self {
        Self::Gradient(Track::constant(gradient))
    }
}

impl From<Track<ShapeGradient>> for VectorPaint {
    #[inline]
    fn from(track: Track<ShapeGradient>) -> Self {
        Self::Gradient(track)
    }
}

impl VectorPaint {
    #[inline]
    pub(super) fn sample(&self, t: f64) -> ResolvedPaint {
        match self {
            Self::Solid(track) => ResolvedPaint::Solid(track.sample(t)),
            Self::Gradient(track) => ResolvedPaint::Gradient(track.sample(t)),
        }
    }

    #[inline]
    pub(super) fn duration(&self) -> f32 {
        match self {
            Self::Solid(track) => track.duration(),
            Self::Gradient(track) => track.duration(),
        }
    }

    #[inline]
    pub(super) fn is_constant(&self) -> bool {
        match self {
            Self::Solid(track) => track.is_constant(),
            Self::Gradient(track) => track.is_constant(),
        }
    }

    #[inline]
    pub(super) fn activity_at(&self, t: f64, forward: bool) -> TrackActivity {
        match self {
            Self::Solid(track) => track.activity_at(t, forward),
            Self::Gradient(track) => track.activity_at(t, forward),
        }
    }
}

/// Fill style attached to a [`VectorShape`](super::VectorShape).
#[derive(Clone, Debug, PartialEq)]
pub struct VectorFill {
    pub paint: VectorPaint,
    pub rule: FillRule,
    pub anti_alias: bool,
    pub opacity: Track<f32>,
}

impl VectorFill {
    /// Creates a fill from any [`VectorPaint`] under [`FillRule::NonZero`] with antialiasing.
    pub fn new(paint: impl Into<VectorPaint>) -> Self {
        Self {
            paint: paint.into(),
            rule: FillRule::NonZero,
            anti_alias: true,
            opacity: Track::constant(1.0),
        }
    }

    /// Solid (or keyframed-colour) fill.
    pub fn solid(color: impl Into<Track<Color>>) -> Self {
        Self::new(VectorPaint::Solid(color.into()))
    }

    /// Linear or radial gradient (or keyframed-gradient) fill.
    pub fn gradient(gradient: impl Into<Track<ShapeGradient>>) -> Self {
        Self::new(VectorPaint::Gradient(gradient.into()))
    }

    /// Sets the compound fill rule (`NonZero` or `EvenOdd`).
    #[inline]
    pub const fn rule(mut self, rule: FillRule) -> Self {
        self.rule = rule;
        self
    }

    /// Shorthand for `.rule(FillRule::EvenOdd)`.
    #[inline]
    pub const fn even_odd(self) -> Self {
        self.rule(FillRule::EvenOdd)
    }

    /// Disables edge antialiasing (`shape-rendering="crispEdges"`) for solid fills.
    #[inline]
    pub const fn crisp(mut self) -> Self {
        self.anti_alias = false;
        self
    }

    /// Sets edge antialiasing for solid fills.
    #[inline]
    pub const fn anti_alias(mut self, anti_alias: bool) -> Self {
        self.anti_alias = anti_alias;
        self
    }

    /// Sets an independent fill opacity multiplier (`0.0..=1.0`, static or animated).
    pub fn opacity(mut self, opacity: impl Into<Track<f32>>) -> Self {
        self.opacity = opacity.into();
        self
    }

    pub(super) fn duration(&self) -> f32 {
        max_dur(self.paint.duration(), self.opacity.duration())
    }

    pub(super) fn is_constant(&self) -> bool {
        self.paint.is_constant() && self.opacity.is_constant()
    }

    pub(super) fn activity_at(&self, t: f64, forward: bool) -> TrackActivity {
        self.paint
            .activity_at(t, forward)
            .merge(self.opacity.activity_at(t, forward), forward)
    }
}

/// Stroke style attached to a [`VectorShape`](super::VectorShape), including independent
/// per-stroke trim paths.
#[derive(Clone, Debug, PartialEq)]
pub struct VectorStroke {
    pub color: Track<Color>,
    pub width: Track<f32>,
    pub cap: LineCap,
    pub join: LineJoin,
    pub miter_limit: f32,
    pub dash_array: Vec<f32>,
    pub dash_offset: Track<f32>,
    pub trim_start: Track<f32>,
    pub trim_end: Track<f32>,
    pub trim_offset: Track<f32>,
    pub opacity: Track<f32>,
    /// When `true` (the default), stroke width scales by the composed affine transform's
    /// isotropic scale factor. Set `false` for SVG `vector-effect="non-scaling-stroke"`.
    pub scale_width: bool,
}

impl VectorStroke {
    /// Creates a round-capped stroke with full `[0.0, 1.0]` trim span and `opacity = 1.0`.
    #[inline]
    pub fn new(color: impl Into<Track<Color>>, width: impl Into<Track<f32>>) -> Self {
        Self::new_owned(color.into(), width.into())
    }

    fn new_owned(color: Track<Color>, width: Track<f32>) -> Self {
        Self {
            color,
            width,
            cap: LineCap::Round,
            join: LineJoin::Round,
            miter_limit: DEFAULT_MITER_LIMIT,
            dash_array: Vec::new(),
            dash_offset: Track::constant(0.0),
            trim_start: Track::constant(0.0),
            trim_end: Track::constant(1.0),
            trim_offset: Track::constant(0.0),
            opacity: Track::constant(1.0),
            scale_width: true,
        }
    }

    /// Sets stroke endpoint cap style.
    #[inline]
    pub const fn cap(mut self, cap: LineCap) -> Self {
        self.cap = cap;
        self
    }

    /// Shorthand for `.cap(LineCap::Butt)`.
    #[inline]
    pub const fn butt(self) -> Self {
        self.cap(LineCap::Butt)
    }

    /// Shorthand for `.cap(LineCap::Round)`.
    #[inline]
    pub const fn round(self) -> Self {
        self.cap(LineCap::Round)
    }

    /// Sets stroke corner join style.
    #[inline]
    pub const fn join(mut self, join: LineJoin) -> Self {
        self.join = join;
        self
    }

    /// Sets miter ratio limit (`1.0..=MAX_MITER_LIMIT`; non-finite falls back to default `4.0`).
    #[inline]
    pub fn miter_limit(mut self, limit: f32) -> Self {
        self.miter_limit = if limit.is_finite() {
            limit.clamp(1.0, MAX_MITER_LIMIT)
        } else {
            DEFAULT_MITER_LIMIT
        };
        self
    }

    /// Sets the stroke dash pattern (`[on, off, ...]` in local shape units).
    pub fn dash_array(mut self, dashes: impl Into<Vec<f32>>) -> Self {
        self.dash_array = dashes.into();
        self
    }

    /// Sets the stroke dash phase offset (static or animated, in local shape units).
    pub fn dash_offset(mut self, offset: impl Into<Track<f32>>) -> Self {
        self.dash_offset = offset.into();
        self
    }

    /// Sets normalized trim `[start, end]` (`0.0..=1.0`, static or animated).
    pub fn trim(mut self, start: impl Into<Track<f32>>, end: impl Into<Track<f32>>) -> Self {
        self.trim_start = start.into();
        self.trim_end = end.into();
        self
    }

    /// Sets normalized trim start (`0.0..=1.0`).
    pub fn trim_start(mut self, start: impl Into<Track<f32>>) -> Self {
        self.trim_start = start.into();
        self
    }

    /// Sets normalized trim end (`0.0..=1.0`).
    pub fn trim_end(mut self, end: impl Into<Track<f32>>) -> Self {
        self.trim_end = end.into();
        self
    }

    /// Sets wrapping trim offset (`rem_euclid(1.0)`) for continuous spinning/travelling strokes.
    pub fn trim_offset(mut self, offset: impl Into<Track<f32>>) -> Self {
        self.trim_offset = offset.into();
        self
    }

    /// Sets an independent stroke opacity multiplier (`0.0..=1.0`).
    pub fn opacity(mut self, opacity: impl Into<Track<f32>>) -> Self {
        self.opacity = opacity.into();
        self
    }

    /// Controls whether stroke width scales with ancestor/shape transforms (`true` by default).
    #[inline]
    pub const fn scale_width(mut self, scale_width: bool) -> Self {
        self.scale_width = scale_width;
        self
    }

    /// Shorthand for `.scale_width(!non_scaling)`.
    #[inline]
    pub const fn non_scaling(self, non_scaling: bool) -> Self {
        self.scale_width(!non_scaling)
    }

    #[inline]
    pub(super) fn is_styled(&self) -> bool {
        self.cap == LineCap::Square
            || self.join != LineJoin::Round
            || (self.cap == LineCap::Butt && self.join == LineJoin::Round)
            || !self.dash_array.is_empty()
    }

    pub(super) fn resolved_style(&self, t: f64) -> StrokeStyle {
        let mut style = StrokeStyle::new()
            .with_cap(self.cap)
            .with_join(self.join)
            .with_miter_limit(self.miter_limit);
        if !self.dash_array.is_empty() {
            style = style
                .with_dash_array(&self.dash_array)
                .with_dash_offset(self.dash_offset.sample(t));
        }
        style
    }

    pub(super) fn duration(&self) -> f32 {
        let mut d = max_dur(self.color.duration(), self.width.duration());
        d = max_dur(d, self.dash_offset.duration());
        d = max_dur(d, self.trim_start.duration());
        d = max_dur(d, self.trim_end.duration());
        d = max_dur(d, self.trim_offset.duration());
        max_dur(d, self.opacity.duration())
    }

    pub(super) fn is_constant(&self) -> bool {
        self.color.is_constant()
            && self.width.is_constant()
            && self.dash_offset.is_constant()
            && self.trim_start.is_constant()
            && self.trim_end.is_constant()
            && self.trim_offset.is_constant()
            && self.opacity.is_constant()
    }

    pub(super) fn activity_at(&self, t: f64, forward: bool) -> TrackActivity {
        self.color
            .activity_at(t, forward)
            .merge(self.width.activity_at(t, forward), forward)
            .merge(self.dash_offset.activity_at(t, forward), forward)
            .merge(self.trim_start.activity_at(t, forward), forward)
            .merge(self.trim_end.activity_at(t, forward), forward)
            .merge(self.trim_offset.activity_at(t, forward), forward)
            .merge(self.opacity.activity_at(t, forward), forward)
    }

    pub(super) fn is_full_trim(start: f32, end: f32) -> bool {
        let s = if start.is_nan() { 0.0 } else { start.clamp(0.0, 1.0) };
        let e = if end.is_nan() { 1.0 } else { end.clamp(0.0, 1.0) };
        (e - s) >= 1.0 - 1e-6
    }
}
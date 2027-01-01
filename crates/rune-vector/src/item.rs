//! Drawable vector leaf ([`VectorShape`]) and geometry primitives ([`VectorGeometry`]).

use rune_core::color::Color;
use rune_shape::{Area, Gradient as ShapeGradient, Path};

use super::morph::MorphPath;
use super::style::{VectorFill, VectorStroke, max_dur};
use super::track::{Track, TrackActivity};
use super::transform::Transform2D;

mod emit;

#[inline]
pub(super) fn clamp_alpha(a: f32) -> f32 {
    if a.is_finite() {
        a.clamp(0.0, 1.0)
    } else {
        0.0
    }
}

/// Geometry primitive owned by a [`VectorShape`].
#[derive(Clone, Debug, PartialEq)]
pub enum VectorGeometry {
    /// Static flattened path (built with [`Path`] or [`Path::from_svg`]).
    Path(Path),
    /// Pre-triangulated compound region whose triangles are reused under affine transforms.
    Area(Area),
    /// Pre-aligned keyframed path morph sequence.
    Morph(MorphPath),
    /// Rectangle with static or animated origin `[x, y]`, size `[w, h]`, and corner radii
    /// `[tl, tr, br, bl]`.
    Rect {
        origin: Track<[f32; 2]>,
        size: Track<[f32; 2]>,
        radii: Track<[f32; 4]>,
    },
    /// Circle or ellipse with static or animated `center` and `radius = [rx, ry]`.
    Ellipse {
        center: Track<[f32; 2]>,
        radius: Track<[f32; 2]>,
    },
}

impl VectorGeometry {
    fn duration(&self) -> f32 {
        match self {
            Self::Path(_) | Self::Area(_) => 0.0,
            Self::Morph(m) => m.duration(),
            Self::Rect {
                origin,
                size,
                radii,
            } => max_dur(
                max_dur(origin.duration(), size.duration()),
                radii.duration(),
            ),
            Self::Ellipse { center, radius } => max_dur(center.duration(), radius.duration()),
        }
    }

    fn is_constant(&self) -> bool {
        match self {
            Self::Path(_) | Self::Area(_) => true,
            Self::Morph(m) => m.is_constant(),
            Self::Rect {
                origin,
                size,
                radii,
            } => origin.is_constant() && size.is_constant() && radii.is_constant(),
            Self::Ellipse { center, radius } => center.is_constant() && radius.is_constant(),
        }
    }

    fn activity_at(&self, t: f64, forward: bool) -> TrackActivity {
        match self {
            Self::Path(_) | Self::Area(_) => TrackActivity::Static,
            Self::Morph(m) => m.activity_at(t, forward),
            Self::Rect {
                origin,
                size,
                radii,
            } => origin
                .activity_at(t, forward)
                .merge(size.activity_at(t, forward), forward)
                .merge(radii.activity_at(t, forward), forward),
            Self::Ellipse { center, radius } => center
                .activity_at(t, forward)
                .merge(radius.activity_at(t, forward), forward),
        }
    }
}

/// A single drawable vector leaf with optional fill, optional stroke, transform, and opacity.
#[derive(Clone, Debug, PartialEq)]
pub struct VectorShape {
    pub name: Option<String>,
    pub geometry: VectorGeometry,
    pub fill: Option<VectorFill>,
    pub stroke: Option<VectorStroke>,
    pub transform: Track<Transform2D>,
    pub opacity: Track<f32>,
    pub visible: bool,
    /// When `true`, paint stroke beneath fill (`paint-order: stroke fill`).
    pub stroke_first: bool,
    pub(crate) ext: Option<Box<crate::scene::ext::ShapeExt>>,
}

impl VectorShape {
    fn from_geometry(geometry: VectorGeometry) -> Self {
        Self {
            name: None,
            geometry,
            fill: None,
            stroke: None,
            transform: Track::constant(Transform2D::IDENTITY),
            opacity: Track::constant(1.0),
            visible: true,
            stroke_first: false,
            ext: None,
        }
    }

    /// Creates a shape from a flattened [`Path`].
    pub fn path(path: Path) -> Self {
        Self::from_geometry(VectorGeometry::Path(path))
    }

    /// Parses SVG 2 path data (`d`) via [`Path::from_svg`].
    pub fn svg(d: &str) -> Self {
        Self::path(Path::from_svg(d))
    }

    /// Creates a shape from a pre-triangulated [`Area`].
    pub fn area(area: Area) -> Self {
        Self::from_geometry(VectorGeometry::Area(area))
    }

    /// Creates a shape driven by a pre-aligned [`MorphPath`].
    pub fn morph(morph: MorphPath) -> Self {
        Self::from_geometry(VectorGeometry::Morph(morph))
    }

    /// Creates a sharp axis-aligned rectangle `[x, y, width, height]`.
    pub fn rect(rect: [f32; 4]) -> Self {
        Self::rounded_rect_corners(rect, [0.0; 4])
    }

    /// Creates a rounded rectangle `[x, y, width, height]` with uniform corner `radius`.
    pub fn rounded_rect(rect: [f32; 4], radius: f32) -> Self {
        Self::rounded_rect_corners(rect, [radius; 4])
    }

    /// Creates a rounded rectangle `[x, y, width, height]` with per-corner `radii`
    /// `[top_left, top_right, bottom_right, bottom_left]`.
    pub fn rounded_rect_corners(rect: [f32; 4], radii: [f32; 4]) -> Self {
        Self::animated_rect([rect[0], rect[1]], [rect[2], rect[3]], radii)
    }

    /// Creates a rectangle with individually animatable `origin`, `size`, and `radii`.
    pub fn animated_rect(
        origin: impl Into<Track<[f32; 2]>>,
        size: impl Into<Track<[f32; 2]>>,
        radii: impl Into<Track<[f32; 4]>>,
    ) -> Self {
        Self::from_geometry(VectorGeometry::Rect {
            origin: origin.into(),
            size: size.into(),
            radii: radii.into(),
        })
    }

    /// Creates a circle centered at `center` with uniform `radius`.
    pub fn circle(center: impl Into<Track<[f32; 2]>>, radius: f32) -> Self {
        Self::ellipse(center, [radius, radius])
    }

    /// Creates an ellipse with static or animated `center` and `radius = [rx, ry]`.
    pub fn ellipse(center: impl Into<Track<[f32; 2]>>, radius: impl Into<Track<[f32; 2]>>) -> Self {
        Self::from_geometry(VectorGeometry::Ellipse {
            center: center.into(),
            radius: radius.into(),
        })
    }

    /// Assigns an optional debug/authoring name.
    pub fn name(mut self, name: impl Into<String>) -> Self {
        self.name = Some(name.into());
        self
    }

    /// Sets the shape's fill style.
    pub fn fill(mut self, fill: VectorFill) -> Self {
        self.fill = Some(fill);
        self
    }

    /// Shorthand for `.fill(VectorFill::solid(color))`.
    pub fn fill_color(self, color: impl Into<Track<Color>>) -> Self {
        self.fill(VectorFill::solid(color))
    }

    /// Shorthand for `.fill(VectorFill::gradient(gradient))`.
    pub fn fill_gradient(self, gradient: impl Into<Track<ShapeGradient>>) -> Self {
        self.fill(VectorFill::gradient(gradient))
    }

    /// Sets the shape's stroke style.
    pub fn stroke(mut self, stroke: VectorStroke) -> Self {
        self.stroke = Some(stroke);
        self
    }

    /// Shorthand for `.stroke(VectorStroke::new(color, width))`.
    pub fn stroke_color(
        self,
        color: impl Into<Track<Color>>,
        width: impl Into<Track<f32>>,
    ) -> Self {
        self.stroke(VectorStroke::new(color, width))
    }

    /// Sets the shape's local transform (static or animated).
    pub fn transform(mut self, transform: impl Into<Track<Transform2D>>) -> Self {
        self.transform = transform.into();
        self
    }

    /// Sets the shape's local opacity multiplier (`0.0..=1.0`, static or animated).
    pub fn opacity(mut self, opacity: impl Into<Track<f32>>) -> Self {
        self.opacity = opacity.into();
        self
    }

    /// Toggles whether this shape participates in evaluation and idle-sleep activity.
    #[inline]
    pub const fn visible(mut self, visible: bool) -> Self {
        self.visible = visible;
        self
    }

    /// When `true`, draws stroke before fill (`paint-order: stroke fill`).
    #[inline]
    pub const fn stroke_first(mut self, stroke_first: bool) -> Self {
        self.stroke_first = stroke_first;
        self
    }

    pub(super) fn duration(&self) -> f32 {
        if !self.visible {
            return 0.0;
        }
        // `max_dur` clamps to finite non-negative, so an absent fill or stroke's `0.0` is a no-op.
        let (transform, opacity) = (self.transform.duration(), self.opacity.duration());
        let fill = self.fill.as_ref().map_or(0.0, VectorFill::duration);
        let stroke = self.stroke.as_ref().map_or(0.0, VectorStroke::duration);
        let ext_d = self.ext.as_deref().map_or(0.0, crate::scene::ext::ShapeExt::duration);
        [transform, opacity, fill, stroke, ext_d]
            .into_iter()
            .fold(self.geometry.duration(), max_dur)
    }

    pub(super) fn is_constant(&self) -> bool {
        if !self.visible {
            return true;
        }
        self.geometry.is_constant()
            && self.transform.is_constant()
            && self.opacity.is_constant()
            && self.fill.as_ref().is_none_or(VectorFill::is_constant)
            && self.stroke.as_ref().is_none_or(VectorStroke::is_constant)
            && self.ext.as_deref().is_none_or(crate::scene::ext::ShapeExt::is_constant)
    }

    pub(super) fn activity_at(&self, t: f64, forward: bool) -> TrackActivity {
        let has_image = self.ext.as_deref().is_some_and(|e| e.image.is_some());
        if !self.visible || (self.fill.is_none() && self.stroke.is_none() && !has_image) {
            return TrackActivity::Static;
        }
        let mut act = self
            .geometry
            .activity_at(t, forward)
            .merge(self.transform.activity_at(t, forward), forward)
            .merge(self.opacity.activity_at(t, forward), forward);
        if let Some(fill) = &self.fill {
            act = act.merge(fill.activity_at(t, forward), forward);
        }
        if let Some(stroke) = &self.stroke {
            act = act.merge(stroke.activity_at(t, forward), forward);
        }
        if let Some(ext) = self.ext.as_deref() {
            act = act.merge(ext.activity_at(t, forward), forward);
        }
        act
    }
}

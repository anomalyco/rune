//! Drawable vector leaf ([`VectorShape`]) and geometry primitives ([`VectorGeometry`]).

use crate::color::Color;
use crate::shape::{Area, Gradient as ShapeGradient, Path, Subpath};

use super::morph::{MorphPath, ellipse_path, rounded_rect_path, trim_path};
use super::sink::VectorSink;
use super::style::{VectorFill, VectorStroke, max_dur};
use super::track::{Track, TrackActivity};
use super::transform::{Affine2, Transform2D};

const ALPHA_EPS: f32 = 1e-4;

#[inline]
pub(super) fn clamp_alpha(a: f32) -> f32 {
    if a.is_finite() { a.clamp(0.0, 1.0) } else { 0.0 }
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
            Self::Rect { origin, size, radii } => {
                max_dur(max_dur(origin.duration(), size.duration()), radii.duration())
            }
            Self::Ellipse { center, radius } => max_dur(center.duration(), radius.duration()),
        }
    }

    fn is_constant(&self) -> bool {
        match self {
            Self::Path(_) | Self::Area(_) => true,
            Self::Morph(m) => m.is_constant(),
            Self::Rect { origin, size, radii } => {
                origin.is_constant() && size.is_constant() && radii.is_constant()
            }
            Self::Ellipse { center, radius } => center.is_constant() && radius.is_constant(),
        }
    }

    fn activity_at(&self, t: f64, forward: bool) -> TrackActivity {
        match self {
            Self::Path(_) | Self::Area(_) => TrackActivity::Static,
            Self::Morph(m) => m.activity_at(t, forward),
            Self::Rect { origin, size, radii } => origin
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
    pub fn ellipse(
        center: impl Into<Track<[f32; 2]>>,
        radius: impl Into<Track<[f32; 2]>>,
    ) -> Self {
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
        let mut d = max_dur(self.geometry.duration(), self.transform.duration());
        d = max_dur(d, self.opacity.duration());
        if let Some(fill) = &self.fill {
            d = max_dur(d, fill.duration());
        }
        if let Some(stroke) = &self.stroke {
            d = max_dur(d, stroke.duration());
        }
        d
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
    }

    pub(super) fn activity_at(&self, t: f64, forward: bool) -> TrackActivity {
        if !self.visible || (self.fill.is_none() && self.stroke.is_none()) {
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
        act
    }

    pub(super) fn evaluate(
        &self,
        t: f64,
        parent_xform: Affine2,
        parent_opacity: f32,
        sink: &mut impl VectorSink,
    ) {
        if !self.visible || (self.fill.is_none() && self.stroke.is_none()) {
            return;
        }
        let node_opacity = parent_opacity * clamp_alpha(self.opacity.sample(t));
        if node_opacity <= ALPHA_EPS {
            return;
        }
        let world = parent_xform.concat(self.transform.sample(t).to_affine());
        if !world.is_finite() {
            return;
        }

        let sampled_morph = match &self.geometry {
            VectorGeometry::Morph(m) => Some(m.sample(t)),
            _ => None,
        };
        let sampled_rect = match &self.geometry {
            VectorGeometry::Rect { origin, size, radii } => {
                let o = origin.sample(t);
                let s = size.sample(t);
                Some(([o[0], o[1], s[0], s[1]], radii.sample(t)))
            }
            _ => None,
        };
        let sampled_ellipse = match &self.geometry {
            VectorGeometry::Ellipse { center, radius } => {
                Some(ellipse_path(center.sample(t), radius.sample(t)))
            }
            _ => None,
        };

        if self.stroke_first {
            self.emit_stroke(t, world, node_opacity, sampled_morph.as_ref(), sampled_rect, sampled_ellipse.as_ref(), sink);
            self.emit_fill(t, world, node_opacity, sampled_morph.as_ref(), sampled_rect, sampled_ellipse.as_ref(), sink);
        } else {
            self.emit_fill(t, world, node_opacity, sampled_morph.as_ref(), sampled_rect, sampled_ellipse.as_ref(), sink);
            self.emit_stroke(t, world, node_opacity, sampled_morph.as_ref(), sampled_rect, sampled_ellipse.as_ref(), sink);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn emit_fill(
        &self,
        t: f64,
        world: Affine2,
        node_opacity: f32,
        sampled_morph: Option<&Path>,
        sampled_rect: Option<([f32; 4], [f32; 4])>,
        sampled_ellipse: Option<&Path>,
        sink: &mut impl VectorSink,
    ) {
        let Some(fill) = &self.fill else { return };
        let opacity = node_opacity * clamp_alpha(fill.opacity.sample(t));
        if opacity <= ALPHA_EPS {
            return;
        }
        let paint = fill.paint.sample(t);
        match &self.geometry {
            VectorGeometry::Path(path) => {
                sink.fill_path(path, fill.rule, fill.anti_alias, paint, world, opacity);
            }
            VectorGeometry::Area(area) => {
                sink.fill_area(area, fill.anti_alias, paint, world, opacity);
            }
            VectorGeometry::Morph(_) => {
                if let Some(path) = sampled_morph {
                    sink.fill_path(path, fill.rule, fill.anti_alias, paint, world, opacity);
                }
            }
            VectorGeometry::Rect { .. } => {
                if let Some((rect, radii)) = sampled_rect {
                    sink.fill_rect(rect, radii, fill.anti_alias, paint, world, opacity);
                }
            }
            VectorGeometry::Ellipse { .. } => {
                if let Some(path) = sampled_ellipse {
                    sink.fill_path(path, fill.rule, fill.anti_alias, paint, world, opacity);
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn emit_stroke(
        &self,
        t: f64,
        world: Affine2,
        node_opacity: f32,
        sampled_morph: Option<&Path>,
        sampled_rect: Option<([f32; 4], [f32; 4])>,
        sampled_ellipse: Option<&Path>,
        sink: &mut impl VectorSink,
    ) {
        let Some(stroke) = &self.stroke else { return };
        let opacity = node_opacity * clamp_alpha(stroke.opacity.sample(t));
        if opacity <= ALPHA_EPS {
            return;
        }
        let width = stroke.width.sample(t);
        if !width.is_finite() || width <= 0.0 {
            return;
        }
        let color = stroke.color.sample(t);
        let ts = stroke.trim_start.sample(t);
        let te = stroke.trim_end.sample(t);
        let to = stroke.trim_offset.sample(t);
        let full = VectorStroke::is_full_trim(ts, te);

        let area_path;
        let rect_path;
        let base_path: &Path = match &self.geometry {
            VectorGeometry::Path(path) => path,
            VectorGeometry::Area(area) => {
                area_path = Path {
                    subpaths: area
                        .contours()
                        .iter()
                        .map(|c| Subpath { points: c.clone(), closed: true })
                        .collect(),
                };
                &area_path
            }
            VectorGeometry::Morph(_) => {
                let Some(path) = sampled_morph else { return };
                path
            }
            VectorGeometry::Rect { .. } => {
                let Some((rect, radii)) = sampled_rect else { return };
                rect_path = rounded_rect_path(rect, radii);
                &rect_path
            }
            VectorGeometry::Ellipse { .. } => {
                let Some(path) = sampled_ellipse else { return };
                path
            }
        };

        let trimmed;
        let final_path: &Path = if full {
            base_path
        } else {
            trimmed = trim_path(base_path, ts, te, to);
            if trimmed.subpaths.is_empty() {
                return;
            }
            &trimmed
        };
        if stroke.is_styled() {
            let style = stroke.resolved_style(t);
            sink.stroke_path_styled(
                final_path,
                width,
                &style,
                color,
                stroke.scale_width,
                world,
                opacity,
            );
        } else {
            sink.stroke_path(final_path, width, stroke.cap, color, stroke.scale_width, world, opacity);
        }
    }
}
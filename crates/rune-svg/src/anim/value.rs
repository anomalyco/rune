//! Animatable SVG/CSS targets, parsed values, and interpolation.

use crate::compile::shapes::{parse_number_list, parse_path_d, viewport_diag};
use crate::css::color::{PaintValue, parse_color, parse_paint};
use crate::geom::Point;
use crate::path_stroke::{PathBuf, PathBuilder};
use crate::xml::Length;

pub(crate) use super::transform::{
    MotionPath, MotionRotate, TransformKind, TransformOp, lerp_transform_ops, ops_to_transform,
    parse_angle_deg, parse_css_transform_ops, resolve_transform_origin, tf_is_finite,
};

/// Maximum repeated `stroke-dasharray` entries when aligning mismatched dash lengths.
const MAX_DASH_ALIGN: usize = 64;
/// Supported animatable attribute or CSS property.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum AnimTarget {
    Opacity,
    FillOpacity,
    StrokeOpacity,
    Fill,
    Stroke,
    Color,
    StrokeWidth,
    StrokeDashoffset,
    StrokeDasharray,
    StrokeMiterlimit,
    Visibility,
    Display,
    FontSize,
    LetterSpacing,
    X,
    Y,
    Width,
    Height,
    Rx,
    Ry,
    Cx,
    Cy,
    R,
    X1,
    Y1,
    X2,
    Y2,
    D,
    Points,
    CssTransform,
}

impl AnimTarget {
    pub(crate) fn from_name(raw: &str) -> Option<Self> {
        let s = raw.trim();
        if s.eq_ignore_ascii_case("opacity") {
            Some(Self::Opacity)
        } else if s.eq_ignore_ascii_case("fill-opacity") {
            Some(Self::FillOpacity)
        } else if s.eq_ignore_ascii_case("stroke-opacity") {
            Some(Self::StrokeOpacity)
        } else if s.eq_ignore_ascii_case("fill") {
            Some(Self::Fill)
        } else if s.eq_ignore_ascii_case("stroke") {
            Some(Self::Stroke)
        } else if s.eq_ignore_ascii_case("color") {
            Some(Self::Color)
        } else if s.eq_ignore_ascii_case("stroke-width") {
            Some(Self::StrokeWidth)
        } else if s.eq_ignore_ascii_case("stroke-dashoffset") {
            Some(Self::StrokeDashoffset)
        } else if s.eq_ignore_ascii_case("stroke-dasharray") {
            Some(Self::StrokeDasharray)
        } else if s.eq_ignore_ascii_case("stroke-miterlimit") {
            Some(Self::StrokeMiterlimit)
        } else if s.eq_ignore_ascii_case("visibility") {
            Some(Self::Visibility)
        } else if s.eq_ignore_ascii_case("display") {
            Some(Self::Display)
        } else if s.eq_ignore_ascii_case("font-size") {
            Some(Self::FontSize)
        } else if s.eq_ignore_ascii_case("letter-spacing") {
            Some(Self::LetterSpacing)
        } else if s.eq_ignore_ascii_case("transform") {
            Some(Self::CssTransform)
        } else {
            match s {
                "x" => Some(Self::X),
                "y" => Some(Self::Y),
                "width" => Some(Self::Width),
                "height" => Some(Self::Height),
                "rx" => Some(Self::Rx),
                "ry" => Some(Self::Ry),
                "cx" => Some(Self::Cx),
                "cy" => Some(Self::Cy),
                "r" => Some(Self::R),
                "x1" => Some(Self::X1),
                "y1" => Some(Self::Y1),
                "x2" => Some(Self::X2),
                "y2" => Some(Self::Y2),
                "d" => Some(Self::D),
                "points" => Some(Self::Points),
                _ => None,
            }
        }
    }

    pub(crate) fn attr_name(self) -> &'static str {
        match self {
            Self::Opacity => "opacity",
            Self::FillOpacity => "fill-opacity",
            Self::StrokeOpacity => "stroke-opacity",
            Self::Fill => "fill",
            Self::Stroke => "stroke",
            Self::Color => "color",
            Self::StrokeWidth => "stroke-width",
            Self::StrokeDashoffset => "stroke-dashoffset",
            Self::StrokeDasharray => "stroke-dasharray",
            Self::StrokeMiterlimit => "stroke-miterlimit",
            Self::Visibility => "visibility",
            Self::Display => "display",
            Self::FontSize => "font-size",
            Self::LetterSpacing => "letter-spacing",
            Self::X => "x",
            Self::Y => "y",
            Self::Width => "width",
            Self::Height => "height",
            Self::Rx => "rx",
            Self::Ry => "ry",
            Self::Cx => "cx",
            Self::Cy => "cy",
            Self::R => "r",
            Self::X1 => "x1",
            Self::Y1 => "y1",
            Self::X2 => "x2",
            Self::Y2 => "y2",
            Self::D => "d",
            Self::Points => "points",
            Self::CssTransform => "transform",
        }
    }

    pub(crate) fn default_value(self) -> Option<AnimValue> {
        match self {
            Self::Opacity | Self::FillOpacity | Self::StrokeOpacity => Some(AnimValue::Scalar(1.0)),
            Self::StrokeWidth => Some(AnimValue::Scalar(1.0)),
            Self::StrokeMiterlimit => Some(AnimValue::Scalar(4.0)),
            Self::StrokeDashoffset | Self::LetterSpacing => Some(AnimValue::Scalar(0.0)),
            Self::X
            | Self::Y
            | Self::Width
            | Self::Height
            | Self::Rx
            | Self::Ry
            | Self::Cx
            | Self::Cy
            | Self::R
            | Self::X1
            | Self::Y1
            | Self::X2
            | Self::Y2 => Some(AnimValue::Scalar(0.0)),
            Self::FontSize => Some(AnimValue::Scalar(12.0)),
            Self::Fill => Some(AnimValue::Paint(PaintValue::Color([0, 0, 0, 255]))),
            Self::Stroke => Some(AnimValue::Paint(PaintValue::None)),
            Self::Visibility | Self::Display => Some(AnimValue::Bool(true)),
            Self::CssTransform => Some(AnimValue::TransformOps(Box::new([]))),
            Self::StrokeDasharray => Some(AnimValue::NumList(Box::new([]))),
            Self::Color | Self::D | Self::Points => None,
        }
    }

    /// Parses a raw attribute/CSS string into an [`AnimValue`] for this target.
    pub(crate) fn parse_value(
        self,
        raw: &str,
        vp: [f32; 2],
        font_size: f32,
        current_color: [u8; 4],
    ) -> Option<AnimValue> {
        let t = raw.trim();
        if t.is_empty() {
            return None;
        }
        match self {
            Self::Opacity | Self::FillOpacity | Self::StrokeOpacity => {
                let v = if let Some(pct) = t.strip_suffix('%') {
                    pct.trim().parse::<f32>().ok()? * 0.01
                } else {
                    t.parse::<f32>().ok()?
                };
                v.is_finite().then_some(AnimValue::Scalar(v.clamp(0.0, 1.0)))
            }
            Self::Fill | Self::Stroke => parse_paint(t, current_color, true).map(AnimValue::Paint),
            Self::Color => parse_color(t, current_color).map(AnimValue::Color),
            Self::StrokeWidth | Self::StrokeDashoffset | Self::R => {
                let v = Length::parse(t)?.resolve(viewport_diag(vp), font_size);
                v.is_finite().then_some(AnimValue::Scalar(v))
            }
            Self::StrokeMiterlimit => {
                let v: f32 = t.parse().ok()?;
                (v.is_finite() && v >= 1.0).then_some(AnimValue::Scalar(v))
            }
            Self::StrokeDasharray => {
                if t.eq_ignore_ascii_case("none") {
                    return Some(AnimValue::NumList(Box::new([])));
                }
                let mut nums = parse_number_list(t);
                if nums.is_empty() || !nums.iter().all(|&n| n.is_finite() && n >= 0.0) {
                    return None;
                }
                nums.truncate(MAX_DASH_ALIGN);
                Some(AnimValue::NumList(nums.into_boxed_slice()))
            }
            Self::Visibility => {
                if t.eq_ignore_ascii_case("visible") {
                    Some(AnimValue::Bool(true))
                } else if t.eq_ignore_ascii_case("hidden") || t.eq_ignore_ascii_case("collapse") {
                    Some(AnimValue::Bool(false))
                } else {
                    None
                }
            }
            Self::Display => Some(AnimValue::Bool(!t.eq_ignore_ascii_case("none"))),
            Self::FontSize => {
                let v = Length::parse(t)?.resolve(font_size, font_size);
                (v.is_finite() && v >= 0.0).then_some(AnimValue::Scalar(v))
            }
            Self::LetterSpacing => {
                if t.eq_ignore_ascii_case("normal") {
                    return Some(AnimValue::Scalar(0.0));
                }
                let v = Length::parse(t)?.resolve(font_size, font_size);
                v.is_finite().then_some(AnimValue::Scalar(v))
            }
            Self::X | Self::Width | Self::Rx | Self::Cx | Self::X1 | Self::X2 => {
                let v = Length::parse(t)?.resolve(vp[0], font_size);
                v.is_finite().then_some(AnimValue::Scalar(v))
            }
            Self::Y | Self::Height | Self::Ry | Self::Cy | Self::Y1 | Self::Y2 => {
                let v = Length::parse(t)?.resolve(vp[1], font_size);
                v.is_finite().then_some(AnimValue::Scalar(v))
            }
            Self::D => {
                // Also accept CSS `d: path("...")` syntax.
                let inner = strip_css_path_fn(t).unwrap_or(t);
                parse_path_d(inner).map(AnimValue::Path)
            }
            Self::Points => {
                let nums = parse_number_list(t);
                if nums.len() < 4 || !nums.iter().all(|v| v.is_finite()) {
                    return None;
                }
                Some(AnimValue::NumList(nums.into_boxed_slice()))
            }
            Self::CssTransform => {
                parse_css_transform_ops(t, vp, font_size).map(|v| AnimValue::TransformOps(v.into_boxed_slice()))
            }
        }
    }
}

fn strip_css_path_fn(s: &str) -> Option<&str> {
    let rest = s.strip_prefix("path(")?.strip_suffix(')')?.trim();
    if (rest.starts_with('"') && rest.ends_with('"'))
        || (rest.starts_with('\'') && rest.ends_with('\''))
    {
        (rest.len() >= 2).then_some(&rest[1..rest.len() - 1])
    } else {
        None
    }
}

/// Typed keyframe value.
#[derive(Clone, Debug)]
pub(crate) enum AnimValue {
    Scalar(f32),
    Color([u8; 4]),
    Paint(PaintValue),
    NumList(Box<[f32]>),
    Path(PathBuf),
    Bool(bool),
    TransformOps(Box<[TransformOp]>),
    SmilTf(TransformKind, [f32; 3]),
}

impl AnimValue {
    pub(crate) fn estimated_bytes(&self) -> usize {
        match self {
            Self::NumList(v) => v.len().saturating_mul(std::mem::size_of::<f32>()),
            Self::Path(p) => p
                .verbs
                .capacity()
                .saturating_add(p.points.capacity().saturating_mul(std::mem::size_of::<Point>())),
            Self::TransformOps(v) => v.len().saturating_mul(std::mem::size_of::<TransformOp>()),
            Self::Paint(PaintValue::Url(u, _)) => u.len(),
            _ => 0,
        }
    }

    /// Adds `delta` to `self` for SMIL `by` animations.
    pub(crate) fn add(&self, delta: &Self) -> Option<Self> {
        match (self, delta) {
            (Self::Scalar(a), Self::Scalar(b)) => {
                let s = a + b;
                s.is_finite().then_some(Self::Scalar(s))
            }
            (Self::SmilTf(ka, a), Self::SmilTf(kb, b)) if ka == kb => {
                let out = [a[0] + b[0], a[1] + b[1], a[2] + b[2]];
                out.iter().all(|v| v.is_finite()).then_some(Self::SmilTf(*ka, out))
            }
            _ => None,
        }
    }

    /// Euclidean distance for SMIL `calcMode="paced"`.
    pub(crate) fn distance(&self, other: &Self) -> f64 {
        match (self, other) {
            (Self::Scalar(a), Self::Scalar(b)) => f64::from((b - a).abs()),
            (Self::Color(a), Self::Color(b))
            | (Self::Paint(PaintValue::Color(a)), Self::Paint(PaintValue::Color(b))) => {
                let dr = f64::from(b[0]) - f64::from(a[0]);
                let dg = f64::from(b[1]) - f64::from(a[1]);
                let db = f64::from(b[2]) - f64::from(a[2]);
                let da = f64::from(b[3]) - f64::from(a[3]);
                (dr * dr + dg * dg + db * db + da * da).sqrt()
            }
            (Self::SmilTf(ka, a), Self::SmilTf(kb, b)) if ka == kb => {
                let d0 = f64::from(b[0] - a[0]);
                let d1 = f64::from(b[1] - a[1]);
                let d2 = f64::from(b[2] - a[2]);
                (d0 * d0 + d1 * d1 + d2 * d2).sqrt()
            }
            _ => 0.0,
        }
    }
}

#[inline]
pub(crate) fn lerp(a: f32, b: f32, t: f32) -> f32 {
    let v = a + (b - a) * t;
    if v.is_finite() { v } else { a }
}

/// Premultiplied sRGB RGBA8 interpolation (avoids dark fringes when fading to `transparent`).
fn lerp_color(a: [u8; 4], b: [u8; 4], t: f32) -> [u8; 4] {
    let t = t.clamp(0.0, 1.0);
    let aa = f32::from(a[3]) / 255.0;
    let ba = f32::from(b[3]) / 255.0;
    let out_a = lerp(aa, ba, t).clamp(0.0, 1.0);
    if out_a <= 1e-6 {
        return [0, 0, 0, 0];
    }
    let ch = |ca: u8, cb: u8| -> u8 {
        let pa = f32::from(ca) * aa;
        let pb = f32::from(cb) * ba;
        (lerp(pa, pb, t) / out_a).round().clamp(0.0, 255.0) as u8
    };
    [
        ch(a[0], b[0]),
        ch(a[1], b[1]),
        ch(a[2], b[2]),
        (out_a * 255.0).round().clamp(0.0, 255.0) as u8,
    ]
}

/// Interpolates between two [`AnimValue`]s at eased progress `t`.
pub(crate) fn lerp_value(a: &AnimValue, b: &AnimValue, t: f32, is_dash: bool, is_vis: bool) -> AnimValue {
    match (a, b) {
        (AnimValue::Scalar(x), AnimValue::Scalar(y)) => AnimValue::Scalar(lerp(*x, *y, t)),
        (AnimValue::Color(x), AnimValue::Color(y)) => AnimValue::Color(lerp_color(*x, *y, t)),
        (AnimValue::Paint(PaintValue::Color(x)), AnimValue::Paint(PaintValue::Color(y))) => {
            AnimValue::Paint(PaintValue::Color(lerp_color(*x, *y, t)))
        }
        (AnimValue::Bool(x), AnimValue::Bool(y)) => {
            if is_vis && (*x || *y) {
                if t <= 0.0 {
                    AnimValue::Bool(*x)
                } else if t >= 1.0 {
                    AnimValue::Bool(*y)
                } else {
                    AnimValue::Bool(true)
                }
            } else {
                AnimValue::Bool(if t < 0.5 { *x } else { *y })
            }
        }
        (AnimValue::NumList(x), AnimValue::NumList(y)) => {
            if x.len() == y.len() {
                let out: Vec<f32> = x.iter().zip(y.iter()).map(|(&u, &v)| lerp(u, v, t)).collect();
                AnimValue::NumList(out.into_boxed_slice())
            } else if is_dash && !x.is_empty() && !y.is_empty() {
                let g = gcd_usize(x.len(), y.len()).max(1);
                let lcm = (x.len() / g).saturating_mul(y.len());
                if lcm <= MAX_DASH_ALIGN {
                    let out: Vec<f32> = (0..lcm)
                        .map(|i| lerp(x[i % x.len()], y[i % y.len()], t).max(0.0))
                        .collect();
                    AnimValue::NumList(out.into_boxed_slice())
                } else if t < 0.5 {
                    a.clone()
                } else {
                    b.clone()
                }
            } else if t < 0.5 {
                a.clone()
            } else {
                b.clone()
            }
        }
        (AnimValue::Path(x), AnimValue::Path(y)) => {
            if x.verbs == y.verbs && x.points.len() == y.points.len() && x.weights.len() == y.weights.len() {
                if let Some(p) = lerp_path(x, y, t) {
                    return AnimValue::Path(p);
                }
            }
            if t < 0.5 { a.clone() } else { b.clone() }
        }
        (AnimValue::SmilTf(ka, x), AnimValue::SmilTf(kb, y)) if ka == kb => AnimValue::SmilTf(
            *ka,
            [lerp(x[0], y[0], t), lerp(x[1], y[1], t), lerp(x[2], y[2], t)],
        ),
        (AnimValue::TransformOps(x), AnimValue::TransformOps(y)) => {
            AnimValue::TransformOps(lerp_transform_ops(x, y, t))
        }
        _ => {
            if t < 0.5 { a.clone() } else { b.clone() }
        }
    }
}

fn lerp_path(a: &PathBuf, b: &PathBuf, t: f32) -> Option<PathBuf> {
    let mut pb = PathBuilder::new();
    let mut pi = 0usize;
    let lp = |p0: Point, p1: Point| -> (f32, f32) { (lerp(p0.x, p1.x, t), lerp(p0.y, p1.y, t)) };
    for &verb in &a.verbs {
        match verb {
            crate::path_stroke::Verb::Move => {
                let (x, y) = lp(*a.points.get(pi)?, *b.points.get(pi)?);
                pb.move_to(x, y);
                pi += 1;
            }
            crate::path_stroke::Verb::Line => {
                let (x, y) = lp(*a.points.get(pi)?, *b.points.get(pi)?);
                pb.line_to(x, y);
                pi += 1;
            }
            crate::path_stroke::Verb::Quad => {
                let (x1, y1) = lp(*a.points.get(pi)?, *b.points.get(pi)?);
                let (x2, y2) = lp(*a.points.get(pi + 1)?, *b.points.get(pi + 1)?);
                pb.quad_to(x1, y1, x2, y2);
                pi += 2;
            }
            crate::path_stroke::Verb::Cubic => {
                let (x1, y1) = lp(*a.points.get(pi)?, *b.points.get(pi)?);
                let (x2, y2) = lp(*a.points.get(pi + 1)?, *b.points.get(pi + 1)?);
                let (x3, y3) = lp(*a.points.get(pi + 2)?, *b.points.get(pi + 2)?);
                pb.cubic_to(x1, y1, x2, y2, x3, y3);
                pi += 3;
            }
            crate::path_stroke::Verb::Conic => return None,
            crate::path_stroke::Verb::Close => pb.close(),
        }
    }
    pb.finish()
}

fn gcd_usize(mut a: usize, mut b: usize) -> usize {
    while b != 0 {
        let r = a % b;
        a = b;
        b = r;
    }
    a
}

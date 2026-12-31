//! 2D SVG/CSS `transform` and `transform-origin` parsing, interpolation, and bounded
//! `<animateMotion>` polyline sampling.

use crate::compile::shapes::{NumCursor, concat_tf};
use crate::geom::{Point, Transform};
use crate::path_stroke::{PathBuf, Segment};
use crate::xml::Length;

use super::MAX_MOTION_SAMPLES;
use super::value::lerp;

/// Maximum CSS transform functions stored in one keyframe value.
const MAX_TRANSFORM_OPS: usize = 32;
/// SMIL `<animateTransform type="...">` operation kind.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TransformKind {
    Translate,
    Scale,
    Rotate,
    SkewX,
    SkewY,
}

impl TransformKind {
    pub(crate) fn parse(raw: Option<&str>) -> Option<Self> {
        match raw.map(str::trim) {
            None | Some("translate") => Some(Self::Translate),
            Some("scale") => Some(Self::Scale),
            Some("rotate") => Some(Self::Rotate),
            Some("skewX") => Some(Self::SkewX),
            Some("skewY") => Some(Self::SkewY),
            _ => None,
        }
    }

    pub(crate) fn identity_args(self) -> [f32; 3] {
        match self {
            Self::Scale => [1.0, 1.0, 0.0],
            Self::Translate | Self::Rotate | Self::SkewX | Self::SkewY => [0.0, 0.0, 0.0],
        }
    }

    pub(crate) fn parse_args(self, raw: &str) -> Option<[f32; 3]> {
        let mut cur = NumCursor::new(raw);
        let a = cur.next_f32()?;
        let b = cur.next_f32();
        let c = cur.next_f32();
        cur.skip_sep();
        if cur.peek().is_some() {
            return None;
        }
        let out = match self {
            Self::Translate => [a, b.unwrap_or(0.0), 0.0],
            Self::Scale => [a, b.unwrap_or(a), 0.0],
            Self::Rotate => match (b, c) {
                (Some(cx), Some(cy)) => [a, cx, cy],
                (None, None) => [a, 0.0, 0.0],
                _ => return None,
            },
            Self::SkewX | Self::SkewY => {
                if b.is_some() {
                    return None;
                }
                [a, 0.0, 0.0]
            }
        };
        out.iter().all(|v| v.is_finite()).then_some(out)
    }

    pub(crate) fn to_transform(self, args: [f32; 3]) -> Transform {
        let t = match self {
            Self::Translate => Transform::new(1.0, 0.0, 0.0, 1.0, args[0], args[1]),
            Self::Scale => Transform::new(args[0], 0.0, 0.0, args[1], 0.0, 0.0),
            Self::Rotate => {
                let (s, c) = args[0].to_radians().sin_cos();
                let (cx, cy) = (args[1], args[2]);
                Transform::new(c, s, -s, c, cx - c * cx + s * cy, cy - s * cx - c * cy)
            }
            Self::SkewX => Transform::new(1.0, 0.0, args[0].to_radians().tan(), 1.0, 0.0, 0.0),
            Self::SkewY => Transform::new(1.0, args[0].to_radians().tan(), 0.0, 1.0, 0.0, 0.0),
        };
        if tf_is_finite(t) { t } else { Transform::IDENTITY }
    }
}

/// One CSS or SVG 2D transform function kept structured so `rotate(0deg)` -> `rotate(360deg)`
/// interpolates angles rather than collapsing to the identity matrix.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum TransformOp {
    Translate(f32, f32),
    Scale(f32, f32),
    Rotate(f32, f32, f32),
    Skew(f32, f32),
    Matrix([f32; 6]),
}

impl TransformOp {
    fn identity_like(self) -> Self {
        match self {
            Self::Translate(..) => Self::Translate(0.0, 0.0),
            Self::Scale(..) => Self::Scale(1.0, 1.0),
            Self::Rotate(_, cx, cy) => Self::Rotate(0.0, cx, cy),
            Self::Skew(..) => Self::Skew(0.0, 0.0),
            Self::Matrix(..) => Self::Matrix([1.0, 0.0, 0.0, 1.0, 0.0, 0.0]),
        }
    }

    fn to_transform(self) -> Transform {
        match self {
            Self::Translate(tx, ty) => Transform::new(1.0, 0.0, 0.0, 1.0, tx, ty),
            Self::Scale(sx, sy) => Transform::new(sx, 0.0, 0.0, sy, 0.0, 0.0),
            Self::Rotate(deg, cx, cy) => {
                let (s, c) = deg.to_radians().sin_cos();
                Transform::new(c, s, -s, c, cx - c * cx + s * cy, cy - s * cx - c * cy)
            }
            Self::Skew(ax, ay) => Transform::new(
                1.0,
                ay.to_radians().tan(),
                ax.to_radians().tan(),
                1.0,
                0.0,
                0.0,
            ),
            Self::Matrix([a, b, c, d, e, f]) => Transform::new(a, b, c, d, e, f),
        }
    }

    fn lerp_same(self, other: Self, t: f32) -> Option<Self> {
        match (self, other) {
            (Self::Translate(ax, ay), Self::Translate(bx, by)) => {
                Some(Self::Translate(lerp(ax, bx, t), lerp(ay, by, t)))
            }
            (Self::Scale(ax, ay), Self::Scale(bx, by)) => {
                Some(Self::Scale(lerp(ax, bx, t), lerp(ay, by, t)))
            }
            (Self::Rotate(aa, acx, acy), Self::Rotate(ba, bcx, bcy)) => Some(Self::Rotate(
                lerp(aa, ba, t),
                lerp(acx, bcx, t),
                lerp(acy, bcy, t),
            )),
            (Self::Skew(ax, ay), Self::Skew(bx, by)) => {
                Some(Self::Skew(lerp(ax, bx, t), lerp(ay, by, t)))
            }
            (Self::Matrix(a), Self::Matrix(b)) => Some(Self::Matrix([
                lerp(a[0], b[0], t),
                lerp(a[1], b[1], t),
                lerp(a[2], b[2], t),
                lerp(a[3], b[3], t),
                lerp(a[4], b[4], t),
                lerp(a[5], b[5], t),
            ])),
            _ => None,
        }
    }
}

pub(crate) fn lerp_transform_ops(a: &[TransformOp], b: &[TransformOp], t: f32) -> Box<[TransformOp]> {
    if a.is_empty() && b.is_empty() {
        return Box::new([]);
    }
    if a.is_empty() {
        return b
            .iter()
            .map(|&op| op.identity_like().lerp_same(op, t).unwrap_or(op))
            .collect::<Vec<_>>()
            .into_boxed_slice();
    }
    if b.is_empty() {
        return a
            .iter()
            .map(|&op| op.lerp_same(op.identity_like(), t).unwrap_or(op))
            .collect::<Vec<_>>()
            .into_boxed_slice();
    }
    if a.len() == b.len() {
        let mut out = Vec::with_capacity(a.len());
        let mut matched = true;
        for (&oa, &ob) in a.iter().zip(b.iter()) {
            if let Some(m) = oa.lerp_same(ob, t) {
                out.push(m);
            } else {
                matched = false;
                break;
            }
        }
        if matched {
            return out.into_boxed_slice();
        }
    }
    // Mismatched function lists: fall back to 2D matrix decomposition (CSS Transforms 1 §17).
    let ma = ops_to_transform(a);
    let mb = ops_to_transform(b);
    let m = lerp_matrix_decomposed(ma, mb, t);
    Box::new([TransformOp::Matrix([m.xx, m.xy, m.yx, m.yy, m.x, m.y])])
}

fn lerp_matrix_decomposed(a: Transform, b: Transform, t: f32) -> Transform {
    let decomp = |m: Transform| -> Option<(f32, f32, f32, f32, f32, f32)> {
        let mut r0x = m.xx;
        let mut r0y = m.xy;
        let mut r1x = m.yx;
        let mut r1y = m.yy;
        let mut sx = r0x.hypot(r0y);
        let sy_raw = r1x.hypot(r1y);
        if sx < 1e-6 || sy_raw < 1e-6 {
            return None;
        }
        if r0x * r1y - r0y * r1x < 0.0 {
            sx = -sx;
            r0x = -r0x;
            r0y = -r0y;
        }
        r0x /= sx.abs();
        r0y /= sx.abs();
        let shear = r0x * r1x + r0y * r1y;
        r1x -= r0x * shear;
        r1y -= r0y * shear;
        let sy = r1x.hypot(r1y);
        if sy < 1e-6 {
            return None;
        }
        let angle = r0y.atan2(r0x);
        Some((m.x, m.y, sx, sy, shear / sy, angle))
    };
    if let (Some((ax, ay, asx, asy, ash, mut aa)), Some((bx, by, bsx, bsy, bsh, mut ba))) =
        (decomp(a), decomp(b))
    {
        if (aa - ba).abs() > core::f32::consts::PI {
            if aa > ba {
                aa -= core::f32::consts::TAU;
            } else {
                ba -= core::f32::consts::TAU;
            }
        }
        let tx = lerp(ax, bx, t);
        let ty = lerp(ay, by, t);
        let sx = lerp(asx, bsx, t);
        let sy = lerp(asy, bsy, t);
        let sh = lerp(ash, bsh, t);
        let (s, c) = lerp(aa, ba, t).sin_cos();
        let rot = Transform::new(c, s, -s, c, tx, ty);
        let skew = Transform::new(1.0, 0.0, sh, 1.0, 0.0, 0.0);
        let scale = Transform::new(sx, 0.0, 0.0, sy, 0.0, 0.0);
        let out = concat_tf(concat_tf(rot, skew), scale);
        if tf_is_finite(out) {
            return out;
        }
    }
    Transform::new(
        lerp(a.xx, b.xx, t),
        lerp(a.xy, b.xy, t),
        lerp(a.yx, b.yx, t),
        lerp(a.yy, b.yy, t),
        lerp(a.x, b.x, t),
        lerp(a.y, b.y, t),
    )
}

/// Composes a slice of [`TransformOp`]s into a single affine [`Transform`].
pub(crate) fn ops_to_transform(ops: &[TransformOp]) -> Transform {
    let mut acc = Transform::IDENTITY;
    for &op in ops {
        let t = op.to_transform();
        let next = concat_tf(acc, t);
        if !tf_is_finite(t) || !tf_is_finite(next) {
            return Transform::IDENTITY;
        }
        acc = next;
    }
    acc
}

/// Parses a CSS or SVG 2D `transform` list (supporting `deg`/`rad`/`grad`/`turn`, CSS lengths,
/// `translateX`/`translateY`/`scaleX`/`scaleY`, 3-arg SVG `rotate(deg cx cy)`, and `none`).
pub(crate) fn parse_css_transform_ops(
    raw: &str,
    vp: [f32; 2],
    font_size: f32,
) -> Option<Vec<TransformOp>> {
    let s = raw.trim();
    if s.eq_ignore_ascii_case("none") {
        return Some(Vec::new());
    }
    let bytes = s.as_bytes();
    let mut i = 0usize;
    let mut out = Vec::new();
    while i < bytes.len() {
        while i < bytes.len() && (bytes[i].is_ascii_whitespace() || bytes[i] == b',') {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        if out.len() >= MAX_TRANSFORM_OPS {
            return None;
        }
        let ns = i;
        while i < bytes.len() && bytes[i].is_ascii_alphanumeric() {
            i += 1;
        }
        let name = &s[ns..i];
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if bytes.get(i) != Some(&b'(') {
            return None;
        }
        i += 1;
        let as_ = i;
        while i < bytes.len() && bytes[i] != b')' {
            i += 1;
        }
        if i >= bytes.len() {
            return None;
        }
        let args_raw = &s[as_..i];
        i += 1;
        let args: Vec<&str> = args_raw
            .split(|c: char| c == ',' || c.is_ascii_whitespace())
            .filter(|p| !p.is_empty())
            .collect();
        let op = parse_one_transform_op(name, &args, vp, font_size)?;
        out.push(op);
    }
    (!out.is_empty()).then_some(out)
}

fn parse_one_transform_op(
    name: &str,
    args: &[&str],
    vp: [f32; 2],
    font_size: f32,
) -> Option<TransformOp> {
    let len_x = |s: &str| Length::parse(s).map(|l| l.resolve(vp[0], font_size)).filter(|v| v.is_finite());
    let len_y = |s: &str| Length::parse(s).map(|l| l.resolve(vp[1], font_size)).filter(|v| v.is_finite());
    let num = |s: &str| s.parse::<f32>().ok().filter(|v| v.is_finite());
    let scale_num = |s: &str| {
        if let Some(p) = s.strip_suffix('%') {
            p.parse::<f32>().ok().map(|v| v * 0.01).filter(|v| v.is_finite())
        } else {
            num(s)
        }
    };
    if name.eq_ignore_ascii_case("translate") {
        match args {
            [x] => Some(TransformOp::Translate(len_x(x)?, 0.0)),
            [x, y] => Some(TransformOp::Translate(len_x(x)?, len_y(y)?)),
            _ => None,
        }
    } else if name.eq_ignore_ascii_case("translateX") {
        match args {
            [x] => Some(TransformOp::Translate(len_x(x)?, 0.0)),
            _ => None,
        }
    } else if name.eq_ignore_ascii_case("translateY") {
        match args {
            [y] => Some(TransformOp::Translate(0.0, len_y(y)?)),
            _ => None,
        }
    } else if name.eq_ignore_ascii_case("scale") {
        match args {
            [x] => {
                let v = scale_num(x)?;
                Some(TransformOp::Scale(v, v))
            }
            [x, y] => Some(TransformOp::Scale(scale_num(x)?, scale_num(y)?)),
            _ => None,
        }
    } else if name.eq_ignore_ascii_case("scaleX") {
        match args {
            [x] => Some(TransformOp::Scale(scale_num(x)?, 1.0)),
            _ => None,
        }
    } else if name.eq_ignore_ascii_case("scaleY") {
        match args {
            [y] => Some(TransformOp::Scale(1.0, scale_num(y)?)),
            _ => None,
        }
    } else if name.eq_ignore_ascii_case("rotate") {
        match args {
            [a] => Some(TransformOp::Rotate(parse_angle_deg(a)?, 0.0, 0.0)),
            [a, cx, cy] => Some(TransformOp::Rotate(parse_angle_deg(a)?, len_x(cx)?, len_y(cy)?)),
            _ => None,
        }
    } else if name.eq_ignore_ascii_case("skew") {
        match args {
            [x] => Some(TransformOp::Skew(parse_angle_deg(x)?, 0.0)),
            [x, y] => Some(TransformOp::Skew(parse_angle_deg(x)?, parse_angle_deg(y)?)),
            _ => None,
        }
    } else if name.eq_ignore_ascii_case("skewX") {
        match args {
            [x] => Some(TransformOp::Skew(parse_angle_deg(x)?, 0.0)),
            _ => None,
        }
    } else if name.eq_ignore_ascii_case("skewY") {
        match args {
            [y] => Some(TransformOp::Skew(0.0, parse_angle_deg(y)?)),
            _ => None,
        }
    } else if name.eq_ignore_ascii_case("matrix") {
        match args {
            [a, b, c, d, e, f] => Some(TransformOp::Matrix([
                num(a)?, num(b)?, num(c)?, num(d)?, num(e)?, num(f)?,
            ])),
            _ => None,
        }
    } else {
        None
    }
}

/// Parses an angle in `deg`, `rad`, `grad`, `turn`, or unitless degrees.
pub(crate) fn parse_angle_deg(raw: &str) -> Option<f32> {
    let s = raw.trim();
    let (num, mul) = if let Some(n) = strip_ci(s, "deg") {
        (n, 1.0f32)
    } else if let Some(n) = strip_ci(s, "grad") {
        (n, 0.9f32)
    } else if let Some(n) = strip_ci(s, "rad") {
        (n, 180.0 / core::f32::consts::PI)
    } else if let Some(n) = strip_ci(s, "turn") {
        (n, 360.0f32)
    } else {
        (s, 1.0f32)
    };
    let v = num.trim().parse::<f32>().ok()? * mul;
    v.is_finite().then_some(v)
}

fn strip_ci<'a>(s: &'a str, suffix: &str) -> Option<&'a str> {
    let split = s.len().checked_sub(suffix.len())?;
    s.is_char_boundary(split)
        .then(|| &s[..split])
        .filter(|_| s[split..].eq_ignore_ascii_case(suffix))
}

/// Resolves a CSS `transform-origin` against a reference box `[x, y, w, h]`.
pub(crate) fn resolve_transform_origin(raw: &str, rbox: [f32; 4], font_size: f32) -> (f32, f32) {
    let [bx, by, bw, bh] = rbox;
    let mut toks = raw.split_ascii_whitespace();
    let Some(t0) = toks.next() else {
        return (0.0, 0.0);
    };
    let t1 = toks.next();
    let resolve_axis = |tok: &str, base: f32, span: f32| -> f32 {
        if tok.eq_ignore_ascii_case("left") || tok.eq_ignore_ascii_case("top") {
            base
        } else if tok.eq_ignore_ascii_case("center") {
            base + span * 0.5
        } else if tok.eq_ignore_ascii_case("right") || tok.eq_ignore_ascii_case("bottom") {
            base + span
        } else if let Some(l) = Length::parse(tok) {
            let v = base + l.resolve(span, font_size);
            if v.is_finite() { v } else { base }
        } else {
            base
        }
    };
    let (tx, ty) = match t1 {
        None => {
            if t0.eq_ignore_ascii_case("top") || t0.eq_ignore_ascii_case("bottom") {
                ("center", t0)
            } else {
                (t0, "center")
            }
        }
        Some(second) => {
            if (t0.eq_ignore_ascii_case("top") || t0.eq_ignore_ascii_case("bottom"))
                && (second.eq_ignore_ascii_case("left")
                    || second.eq_ignore_ascii_case("right")
                    || second.eq_ignore_ascii_case("center"))
            {
                (second, t0)
            } else {
                (t0, second)
            }
        }
    };
    (resolve_axis(tx, bx, bw), resolve_axis(ty, by, bh))
}

/// `<animateMotion rotate="...">` mode.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum MotionRotate {
    FixedRad(f32),
    Auto,
    AutoReverse,
}

#[derive(Clone, Copy, Debug)]
struct MotionSample {
    x: f32,
    y: f32,
    cum_len: f32,
    angle: f32,
}

/// Bounded pre-flattened polyline for `<animateMotion>`.
#[derive(Clone, Debug)]
pub(crate) struct MotionPath {
    samples: Box<[MotionSample]>,
    total_len: f32,
}

impl MotionPath {
    pub(crate) fn from_path(path: &PathBuf) -> Option<Self> {
        let mut pts: Vec<(f32, f32, bool)> = Vec::new();
        let mut cur = Point::new(0.0, 0.0);
        let mut start = Point::new(0.0, 0.0);
        let seg_count = path.verbs.len().max(1);
        let curve_steps = (MAX_MOTION_SAMPLES / seg_count).clamp(4, 24);
        for seg in path.segments() {
            if pts.len() >= MAX_MOTION_SAMPLES {
                break;
            }
            match seg {
                Segment::MoveTo(p) => {
                    cur = p;
                    start = p;
                    pts.push((p.x, p.y, true));
                }
                Segment::LineTo(p) => {
                    pts.push((p.x, p.y, false));
                    cur = p;
                }
                Segment::QuadTo(c, p) => {
                    for k in 1..=curve_steps {
                        if pts.len() >= MAX_MOTION_SAMPLES {
                            break;
                        }
                        let t = k as f32 / curve_steps as f32;
                        let inv = 1.0 - t;
                        let x = inv * inv * cur.x + 2.0 * inv * t * c.x + t * t * p.x;
                        let y = inv * inv * cur.y + 2.0 * inv * t * c.y + t * t * p.y;
                        pts.push((x, y, false));
                    }
                    cur = p;
                }
                Segment::CubicTo(c1, c2, p) => {
                    for k in 1..=curve_steps {
                        if pts.len() >= MAX_MOTION_SAMPLES {
                            break;
                        }
                        let t = k as f32 / curve_steps as f32;
                        let inv = 1.0 - t;
                        let x = inv * inv * inv * cur.x
                            + 3.0 * inv * inv * t * c1.x
                            + 3.0 * inv * t * t * c2.x
                            + t * t * t * p.x;
                        let y = inv * inv * inv * cur.y
                            + 3.0 * inv * inv * t * c1.y
                            + 3.0 * inv * t * t * c2.y
                            + t * t * t * p.y;
                        pts.push((x, y, false));
                    }
                    cur = p;
                }
                Segment::ConicTo(_, p, _) => {
                    pts.push((p.x, p.y, false));
                    cur = p;
                }
                Segment::Close => {
                    if (cur.x - start.x).hypot(cur.y - start.y) > 1e-6 {
                        pts.push((start.x, start.y, false));
                    }
                    cur = start;
                }
            }
        }
        Self::from_points(&pts)
    }

    pub(crate) fn from_coords(coords: &[(f32, f32)]) -> Option<Self> {
        let pts: Vec<(f32, f32, bool)> = coords
            .iter()
            .take(MAX_MOTION_SAMPLES)
            .enumerate()
            .map(|(i, &(x, y))| (x, y, i == 0))
            .collect();
        Self::from_points(&pts)
    }

    fn from_points(pts: &[(f32, f32, bool)]) -> Option<Self> {
        if pts.is_empty() {
            return None;
        }
        let mut samples = Vec::with_capacity(pts.len());
        let mut cum = 0.0f32;
        let mut last_angle = 0.0f32;
        for (i, &(x, y, is_move)) in pts.iter().enumerate() {
            if !x.is_finite() || !y.is_finite() {
                return None;
            }
            if i > 0 && !is_move {
                let (px, py, _) = pts[i - 1];
                let dx = x - px;
                let dy = y - py;
                let d = dx.hypot(dy);
                if d > 1e-6 && d.is_finite() {
                    cum += d;
                    last_angle = dy.atan2(dx);
                }
            }
            samples.push(MotionSample {
                x,
                y,
                cum_len: cum,
                angle: last_angle,
            });
        }
        if samples.len() >= 2 {
            samples[0].angle = samples[1].angle;
        }
        Some(Self {
            samples: samples.into_boxed_slice(),
            total_len: cum,
        })
    }

    pub(crate) fn estimated_bytes(&self) -> usize {
        self.samples.len().saturating_mul(std::mem::size_of::<MotionSample>())
    }

    /// Samples `(x, y, tangent_angle)` at normalized arc-length fraction `frac` in `0.0..=1.0`
    /// and returns the resulting supplemental [`Transform`].
    pub(crate) fn sample_transform(&self, frac: f32, rotate: MotionRotate) -> Transform {
        let Some(&first) = self.samples.first() else {
            return Transform::IDENTITY;
        };
        let (x, y, tang) = if self.samples.len() == 1 || self.total_len <= 1e-6 {
            (first.x, first.y, first.angle)
        } else {
            let target = frac.clamp(0.0, 1.0) * self.total_len;
            let idx = self.samples.partition_point(|s| s.cum_len <= target);
            if idx == 0 {
                (first.x, first.y, first.angle)
            } else if idx >= self.samples.len() {
                let last = self.samples[self.samples.len() - 1];
                (last.x, last.y, last.angle)
            } else {
                let a = self.samples[idx - 1];
                let b = self.samples[idx];
                let span = b.cum_len - a.cum_len;
                let u = if span <= 1e-6 { 0.0 } else { ((target - a.cum_len) / span).clamp(0.0, 1.0) };
                (lerp(a.x, b.x, u), lerp(a.y, b.y, u), b.angle)
            }
        };
        let rad = match rotate {
            MotionRotate::FixedRad(r) => r,
            MotionRotate::Auto => tang,
            MotionRotate::AutoReverse => tang + core::f32::consts::PI,
        };
        let (s, c) = rad.sin_cos();
        let tf = Transform::new(c, s, -s, c, x, y);
        if tf_is_finite(tf) { tf } else { Transform::IDENTITY }
    }
}

#[inline]
pub(crate) fn tf_is_finite(t: Transform) -> bool {
    t.xx.is_finite()
        && t.xy.is_finite()
        && t.yx.is_finite()
        && t.yy.is_finite()
        && t.x.is_finite()
        && t.y.is_finite()
}

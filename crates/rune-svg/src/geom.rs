//! First-party 2D geometry, affine transform, path command, and rasterization descriptors
//! shared by `rune-svg`, `rune-svg::aaa`, `rune-svg::path_stroke`, and `rune-text`.

use std::ops::{Add, AddAssign, Mul, MulAssign, Neg, Sub, SubAssign};

/// A 2D point (or displacement vector) in `f32` coordinates.
#[derive(Copy, Clone, Default, PartialEq, Debug)]
pub struct Point {
    pub x: f32,
    pub y: f32,
}

/// Alias for [`Point`] used for offsets and displacements.
pub type Vector = Point;

impl Point {
    pub const ZERO: Self = Self { x: 0.0, y: 0.0 };

    #[inline]
    pub const fn new(x: f32, y: f32) -> Self {
        Self { x, y }
    }

    #[inline]
    pub fn dot(self, other: Self) -> f32 {
        self.x * other.x + self.y * other.y
    }

    #[inline]
    pub fn cross(self, other: Self) -> f32 {
        self.x * other.y - self.y * other.x
    }
}

impl From<[f32; 2]> for Point {
    #[inline]
    fn from([x, y]: [f32; 2]) -> Self {
        Self { x, y }
    }
}

impl From<(f32, f32)> for Point {
    #[inline]
    fn from((x, y): (f32, f32)) -> Self {
        Self { x, y }
    }
}

impl From<Point> for [f32; 2] {
    #[inline]
    fn from(p: Point) -> Self {
        [p.x, p.y]
    }
}

impl Add for Point {
    type Output = Self;
    #[inline]
    fn add(self, rhs: Self) -> Self {
        Self::new(self.x + rhs.x, self.y + rhs.y)
    }
}

impl AddAssign for Point {
    #[inline]
    fn add_assign(&mut self, rhs: Self) {
        self.x += rhs.x;
        self.y += rhs.y;
    }
}

impl Sub for Point {
    type Output = Self;
    #[inline]
    fn sub(self, rhs: Self) -> Self {
        Self::new(self.x - rhs.x, self.y - rhs.y)
    }
}

impl SubAssign for Point {
    #[inline]
    fn sub_assign(&mut self, rhs: Self) {
        self.x -= rhs.x;
        self.y -= rhs.y;
    }
}

impl Mul<f32> for Point {
    type Output = Self;
    #[inline]
    fn mul(self, rhs: f32) -> Self {
        Self::new(self.x * rhs, self.y * rhs)
    }
}

impl MulAssign<f32> for Point {
    #[inline]
    fn mul_assign(&mut self, rhs: f32) {
        self.x *= rhs;
        self.y *= rhs;
    }
}

impl Neg for Point {
    type Output = Self;
    #[inline]
    fn neg(self) -> Self {
        Self::new(-self.x, -self.y)
    }
}

/// 2D affine transformation matrix with SVG / Skia column layout:
/// `x' = x * xx + y * yx + x_t`, `y' = x * xy + y * yy + y_t`.
#[derive(Copy, Clone, PartialEq, Debug)]
pub struct Transform {
    pub xx: f32,
    pub xy: f32,
    pub yx: f32,
    pub yy: f32,
    pub x: f32,
    pub y: f32,
}

impl Default for Transform {
    #[inline]
    fn default() -> Self {
        Self::IDENTITY
    }
}

impl Transform {
    pub const IDENTITY: Self = Self {
        xx: 1.0,
        xy: 0.0,
        yx: 0.0,
        yy: 1.0,
        x: 0.0,
        y: 0.0,
    };

    #[inline]
    pub const fn new(xx: f32, xy: f32, yx: f32, yy: f32, x: f32, y: f32) -> Self {
        Self { xx, xy, yx, yy, x, y }
    }

    #[inline]
    pub const fn translation(x: f32, y: f32) -> Self {
        Self::new(1.0, 0.0, 0.0, 1.0, x, y)
    }

    #[inline]
    pub const fn scale(x: f32, y: f32) -> Self {
        Self::new(x, 0.0, 0.0, y, 0.0, 0.0)
    }

    #[inline]
    pub fn rotation(angle: f32) -> Self {
        let (s, c) = angle.sin_cos();
        Self::new(c, s, -s, c, 0.0, 0.0)
    }

    #[inline]
    pub fn skew(x: f32, y: f32) -> Self {
        Self::new(1.0, y.tan(), x.tan(), 1.0, 0.0, 0.0)
    }

    #[inline]
    pub fn transform_point(&self, p: Point) -> Point {
        Point::new(
            p.x * self.xx + p.y * self.yx + self.x,
            p.x * self.xy + p.y * self.yy + self.y,
        )
    }

    #[inline]
    pub fn transform_vector(&self, v: Vector) -> Vector {
        Vector::new(
            v.x * self.xx + v.y * self.yx,
            v.x * self.xy + v.y * self.yy,
        )
    }

    /// Applies `self`, then translates by `(x, y)`.
    #[inline]
    pub fn then_translate(mut self, x: f32, y: f32) -> Self {
        self.x += x;
        self.y += y;
        self
    }

    /// Applies `self`, then scales by `(x, y)`.
    #[inline]
    pub fn then_scale(self, x: f32, y: f32) -> Self {
        self.then(&Self::scale(x, y))
    }

    /// Composes `self`, then `other` (`p -> other(self(p))`).
    #[inline]
    pub fn then(&self, other: &Self) -> Self {
        Self::new(
            self.xx * other.xx + self.xy * other.yx,
            self.xx * other.xy + self.xy * other.yy,
            self.yx * other.xx + self.yy * other.yx,
            self.yx * other.xy + self.yy * other.yy,
            self.x * other.xx + self.y * other.yx + other.x,
            self.x * other.xy + self.y * other.yy + other.y,
        )
    }

    /// Returns the inverse affine transform, or `None` if singular or non-finite.
    pub fn invert(&self) -> Option<Self> {
        let det = f64::from(self.xx) * f64::from(self.yy)
            - f64::from(self.xy) * f64::from(self.yx);
        if !det.is_finite() || det.abs() < 1e-12 {
            return None;
        }
        let inv = 1.0 / det;
        let xx = (f64::from(self.yy) * inv) as f32;
        let xy = (-f64::from(self.xy) * inv) as f32;
        let yx = (-f64::from(self.yx) * inv) as f32;
        let yy = (f64::from(self.xx) * inv) as f32;
        let x = ((f64::from(self.yx) * f64::from(self.y)
            - f64::from(self.yy) * f64::from(self.x))
            * inv) as f32;
        let y = ((f64::from(self.xy) * f64::from(self.x)
            - f64::from(self.xx) * f64::from(self.y))
            * inv) as f32;
        if !(xx.is_finite()
            && xy.is_finite()
            && yx.is_finite()
            && yy.is_finite()
            && x.is_finite()
            && y.is_finite())
        {
            return None;
        }
        Some(Self::new(xx, xy, yx, yy, x, y))
    }
}

/// Stroke end-cap geometry.
#[derive(Copy, Clone, Default, PartialEq, Eq, Hash, Debug)]
pub enum Cap {
    #[default]
    Butt,
    Square,
    Round,
}

/// Stroke corner join geometry.
#[derive(Copy, Clone, Default, PartialEq, Eq, Hash, Debug)]
pub enum Join {
    Bevel,
    #[default]
    Miter,
    Round,
}

/// Polygon fill winding rule.
#[derive(Copy, Clone, Default, PartialEq, Eq, Hash, Debug)]
pub enum Fill {
    #[default]
    NonZero,
    EvenOdd,
}

/// Coordinate system origin for rasterized masks.
#[derive(Copy, Clone, Default, PartialEq, Eq, Hash, Debug)]
pub enum Origin {
    /// Y increases downward (`top` is the minimum integer Y).
    #[default]
    TopLeft,
    /// Y increases upward (`top` is the maximum integer Y above the baseline).
    BottomLeft,
}

/// Output pixel format of a rasterized mask.
#[derive(Copy, Clone, Default, PartialEq, Eq, Hash, Debug)]
pub enum Format {
    /// 1 byte per pixel grayscale coverage (`0..=255`).
    #[default]
    Alpha,
    /// 3 bytes per pixel horizontal 3× RGB subpixel coverage (`0..=255` per channel).
    Subpixel,
}

impl Format {
    #[inline]
    pub const fn channels(self) -> usize {
        match self {
            Self::Alpha => 1,
            Self::Subpixel => 3,
        }
    }

    #[inline]
    pub const fn buffer_size(self, width: u32, height: u32) -> usize {
        (width as usize)
            .saturating_mul(height as usize)
            .saturating_mul(self.channels())
    }
}

/// Tight integer bounding box of a rasterized mask relative to the path origin.
#[derive(Copy, Clone, Default, PartialEq, Eq, Hash, Debug)]
pub struct Placement {
    pub left: i32,
    pub top: i32,
    pub width: u32,
    pub height: u32,
}

/// Elementary 2D vector path command.
#[derive(Copy, Clone, PartialEq, Debug)]
pub enum Command {
    MoveTo(Point),
    LineTo(Point),
    QuadTo(Point, Point),
    CurveTo(Point, Point, Point),
    Close,
}
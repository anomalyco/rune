//! UI-independent device pixel and logical point geometry.
//!
//! Coordinates are separated into physical pixels ([`PhysicalPosition`], [`PhysicalSize`]) and
//! scale-independent logical points ([`LogicalPosition`], [`LogicalSize`]), with dynamic wrappers
//! ([`Position`], [`Size`]) for APIs that accept either coordinate space.

use std::ops::{Add, Sub};

/// Returns `true` if `scale_factor` is a positive, finite, normal floating-point number.
#[inline]
pub fn validate_scale_factor(scale_factor: f64) -> bool {
    scale_factor.is_sign_positive() && scale_factor.is_normal()
}

/// Scalar coordinate type convertible to and from `f64` for DPI scaling.
pub trait Pixel: Copy + PartialOrd {
    /// Converts an `f64` coordinate into `Self`, rounding to nearest for integer types.
    fn from_f64(f: f64) -> Self;
    /// Converts `self` into `f64`.
    fn into_f64(self) -> f64;
    /// Casts `self` into another [`Pixel`] type.
    fn cast<P: Pixel>(self) -> P {
        P::from_f64(self.into_f64())
    }
}

macro_rules! impl_int_pixel {
    ($($ty:ty),* $(,)?) => {
        $(
            impl Pixel for $ty {
                #[inline]
                fn from_f64(f: f64) -> Self {
                    f.round() as $ty
                }

                #[inline]
                fn into_f64(self) -> f64 {
                    self as f64
                }
            }
        )*
    };
}

impl_int_pixel!(u8, u16, u32, i8, i16, i32, isize, usize);

impl Pixel for f32 {
    #[inline]
    fn from_f64(f: f64) -> Self {
        f as f32
    }

    #[inline]
    fn into_f64(self) -> f64 {
        f64::from(self)
    }
}

impl Pixel for f64 {
    #[inline]
    fn from_f64(f: f64) -> Self {
        f
    }

    #[inline]
    fn into_f64(self) -> f64 {
        self
    }
}

/// A position represented in logical points.
#[derive(Debug, Copy, Clone, Eq, PartialEq, Ord, PartialOrd, Default, Hash)]
pub struct LogicalPosition<P> {
    pub x: P,
    pub y: P,
}

impl<P> LogicalPosition<P> {
    /// Creates a new logical position.
    #[inline]
    pub const fn new(x: P, y: P) -> Self {
        Self { x, y }
    }
}

impl<P: Pixel> LogicalPosition<P> {
    /// Converts a physical position into a logical position by dividing by `scale_factor`.
    #[inline]
    pub fn from_physical<T: Into<PhysicalPosition<X>>, X: Pixel>(
        physical: T,
        scale_factor: f64,
    ) -> Self {
        physical.into().to_logical(scale_factor)
    }

    /// Converts this logical position into a physical position by multiplying by `scale_factor`.
    #[inline]
    pub fn to_physical<X: Pixel>(&self, scale_factor: f64) -> PhysicalPosition<X> {
        assert!(validate_scale_factor(scale_factor), "invalid scale factor: {scale_factor}");
        let x = self.x.into_f64() * scale_factor;
        let y = self.y.into_f64() * scale_factor;
        PhysicalPosition::new(X::from_f64(x), X::from_f64(y))
    }

    /// Casts both coordinates to another [`Pixel`] type.
    #[inline]
    pub fn cast<X: Pixel>(&self) -> LogicalPosition<X> {
        LogicalPosition { x: self.x.cast(), y: self.y.cast() }
    }
}

impl<P, X: Pixel> From<(X, X)> for LogicalPosition<P>
where
    P: Pixel,
{
    #[inline]
    fn from((x, y): (X, X)) -> Self {
        Self::new(x.cast(), y.cast())
    }
}

impl<P, X: Pixel> From<[X; 2]> for LogicalPosition<P>
where
    P: Pixel,
{
    #[inline]
    fn from([x, y]: [X; 2]) -> Self {
        Self::new(x.cast(), y.cast())
    }
}

impl<P: Pixel, X: Pixel> From<LogicalPosition<P>> for (X, X) {
    #[inline]
    fn from(pos: LogicalPosition<P>) -> Self {
        (pos.x.cast(), pos.y.cast())
    }
}

impl<P: Pixel, X: Pixel> From<LogicalPosition<P>> for [X; 2] {
    #[inline]
    fn from(pos: LogicalPosition<P>) -> Self {
        [pos.x.cast(), pos.y.cast()]
    }
}

impl<P: Add<Output = P>> Add for LogicalPosition<P> {
    type Output = Self;
    #[inline]
    fn add(self, rhs: Self) -> Self {
        Self { x: self.x + rhs.x, y: self.y + rhs.y }
    }
}

impl<P: Sub<Output = P>> Sub for LogicalPosition<P> {
    type Output = Self;
    #[inline]
    fn sub(self, rhs: Self) -> Self {
        Self { x: self.x - rhs.x, y: self.y - rhs.y }
    }
}

/// A position represented in physical pixels.
#[derive(Debug, Copy, Clone, Eq, PartialEq, Ord, PartialOrd, Default, Hash)]
pub struct PhysicalPosition<P> {
    pub x: P,
    pub y: P,
}

impl<P> PhysicalPosition<P> {
    /// Creates a new physical position.
    #[inline]
    pub const fn new(x: P, y: P) -> Self {
        Self { x, y }
    }
}

impl<P: Pixel> PhysicalPosition<P> {
    /// Converts a logical position into a physical position by multiplying by `scale_factor`.
    #[inline]
    pub fn from_logical<T: Into<LogicalPosition<X>>, X: Pixel>(
        logical: T,
        scale_factor: f64,
    ) -> Self {
        logical.into().to_physical(scale_factor)
    }

    /// Converts this physical position into a logical position by dividing by `scale_factor`.
    #[inline]
    pub fn to_logical<X: Pixel>(&self, scale_factor: f64) -> LogicalPosition<X> {
        assert!(validate_scale_factor(scale_factor), "invalid scale factor: {scale_factor}");
        let x = self.x.into_f64() / scale_factor;
        let y = self.y.into_f64() / scale_factor;
        LogicalPosition::new(X::from_f64(x), X::from_f64(y))
    }

    /// Casts both coordinates to another [`Pixel`] type.
    #[inline]
    pub fn cast<X: Pixel>(&self) -> PhysicalPosition<X> {
        PhysicalPosition { x: self.x.cast(), y: self.y.cast() }
    }
}

impl<P: Pixel, X: Pixel> From<(X, X)> for PhysicalPosition<P> {
    #[inline]
    fn from((x, y): (X, X)) -> Self {
        Self::new(x.cast(), y.cast())
    }
}

impl<P: Pixel, X: Pixel> From<[X; 2]> for PhysicalPosition<P> {
    #[inline]
    fn from([x, y]: [X; 2]) -> Self {
        Self::new(x.cast(), y.cast())
    }
}

impl<P: Pixel, X: Pixel> From<PhysicalPosition<P>> for (X, X) {
    #[inline]
    fn from(pos: PhysicalPosition<P>) -> Self {
        (pos.x.cast(), pos.y.cast())
    }
}

impl<P: Pixel, X: Pixel> From<PhysicalPosition<P>> for [X; 2] {
    #[inline]
    fn from(pos: PhysicalPosition<P>) -> Self {
        [pos.x.cast(), pos.y.cast()]
    }
}

impl<P: Add<Output = P>> Add for PhysicalPosition<P> {
    type Output = Self;
    #[inline]
    fn add(self, rhs: Self) -> Self {
        Self { x: self.x + rhs.x, y: self.y + rhs.y }
    }
}

impl<P: Sub<Output = P>> Sub for PhysicalPosition<P> {
    type Output = Self;
    #[inline]
    fn sub(self, rhs: Self) -> Self {
        Self { x: self.x - rhs.x, y: self.y - rhs.y }
    }
}

/// A size represented in logical points.
#[derive(Debug, Copy, Clone, Eq, PartialEq, Ord, PartialOrd, Default, Hash)]
pub struct LogicalSize<S> {
    pub width: S,
    pub height: S,
}

impl<S> LogicalSize<S> {
    /// Creates a new logical size.
    #[inline]
    pub const fn new(width: S, height: S) -> Self {
        Self { width, height }
    }
}

impl<S: Pixel> LogicalSize<S> {
    /// Converts a physical size into a logical size by dividing by `scale_factor`.
    #[inline]
    pub fn from_physical<T: Into<PhysicalSize<X>>, X: Pixel>(
        physical: T,
        scale_factor: f64,
    ) -> Self {
        physical.into().to_logical(scale_factor)
    }

    /// Converts this logical size into a physical size by multiplying by `scale_factor`.
    #[inline]
    pub fn to_physical<X: Pixel>(&self, scale_factor: f64) -> PhysicalSize<X> {
        assert!(validate_scale_factor(scale_factor), "invalid scale factor: {scale_factor}");
        let width = self.width.into_f64() * scale_factor;
        let height = self.height.into_f64() * scale_factor;
        PhysicalSize::new(X::from_f64(width), X::from_f64(height))
    }

    /// Casts both dimensions to another [`Pixel`] type.
    #[inline]
    pub fn cast<X: Pixel>(&self) -> LogicalSize<X> {
        LogicalSize { width: self.width.cast(), height: self.height.cast() }
    }
}

impl<S: Pixel, X: Pixel> From<(X, X)> for LogicalSize<S> {
    #[inline]
    fn from((width, height): (X, X)) -> Self {
        Self::new(width.cast(), height.cast())
    }
}

impl<S: Pixel, X: Pixel> From<[X; 2]> for LogicalSize<S> {
    #[inline]
    fn from([width, height]: [X; 2]) -> Self {
        Self::new(width.cast(), height.cast())
    }
}

impl<S: Pixel, X: Pixel> From<LogicalSize<S>> for (X, X) {
    #[inline]
    fn from(size: LogicalSize<S>) -> Self {
        (size.width.cast(), size.height.cast())
    }
}

impl<S: Pixel, X: Pixel> From<LogicalSize<S>> for [X; 2] {
    #[inline]
    fn from(size: LogicalSize<S>) -> Self {
        [size.width.cast(), size.height.cast()]
    }
}

/// A size represented in physical pixels.
#[derive(Debug, Copy, Clone, Eq, PartialEq, Ord, PartialOrd, Default, Hash)]
pub struct PhysicalSize<S> {
    pub width: S,
    pub height: S,
}

impl<S> PhysicalSize<S> {
    /// Creates a new physical size.
    #[inline]
    pub const fn new(width: S, height: S) -> Self {
        Self { width, height }
    }
}

impl<S: Pixel> PhysicalSize<S> {
    /// Converts a logical size into a physical size by multiplying by `scale_factor`.
    #[inline]
    pub fn from_logical<T: Into<LogicalSize<X>>, X: Pixel>(
        logical: T,
        scale_factor: f64,
    ) -> Self {
        logical.into().to_physical(scale_factor)
    }

    /// Converts this physical size into a logical size by dividing by `scale_factor`.
    #[inline]
    pub fn to_logical<X: Pixel>(&self, scale_factor: f64) -> LogicalSize<X> {
        assert!(validate_scale_factor(scale_factor), "invalid scale factor: {scale_factor}");
        let width = self.width.into_f64() / scale_factor;
        let height = self.height.into_f64() / scale_factor;
        LogicalSize::new(X::from_f64(width), X::from_f64(height))
    }

    /// Casts both dimensions to another [`Pixel`] type.
    #[inline]
    pub fn cast<X: Pixel>(&self) -> PhysicalSize<X> {
        PhysicalSize { width: self.width.cast(), height: self.height.cast() }
    }
}

impl<S: Ord> PhysicalSize<S> {
    /// Clamps `self` between `min` and `max` along each axis.
    #[inline]
    pub fn clamp(self, min: Self, max: Self) -> Self {
        Self {
            width: self.width.clamp(min.width, max.width),
            height: self.height.clamp(min.height, max.height),
        }
    }
}

impl<S: Pixel, X: Pixel> From<(X, X)> for PhysicalSize<S> {
    #[inline]
    fn from((width, height): (X, X)) -> Self {
        Self::new(width.cast(), height.cast())
    }
}

impl<S: Pixel, X: Pixel> From<[X; 2]> for PhysicalSize<S> {
    #[inline]
    fn from([width, height]: [X; 2]) -> Self {
        Self::new(width.cast(), height.cast())
    }
}

impl<S: Pixel, X: Pixel> From<PhysicalSize<S>> for (X, X) {
    #[inline]
    fn from(size: PhysicalSize<S>) -> Self {
        (size.width.cast(), size.height.cast())
    }
}

impl<S: Pixel, X: Pixel> From<PhysicalSize<S>> for [X; 2] {
    #[inline]
    fn from(size: PhysicalSize<S>) -> Self {
        [size.width.cast(), size.height.cast()]
    }
}

/// A position that is either physical or logical.
#[derive(Debug, Copy, Clone, PartialEq)]
pub enum Position {
    Physical(PhysicalPosition<i32>),
    Logical(LogicalPosition<f64>),
}

impl Position {
    /// Wraps any position convertible into [`Position`].
    #[inline]
    pub fn new<P: Into<Position>>(position: P) -> Self {
        position.into()
    }

    /// Resolves this position to logical coordinates at `scale_factor`.
    #[inline]
    pub fn to_logical<P: Pixel>(&self, scale_factor: f64) -> LogicalPosition<P> {
        match *self {
            Self::Physical(pos) => pos.to_logical(scale_factor),
            Self::Logical(pos) => pos.cast(),
        }
    }

    /// Resolves this position to physical coordinates at `scale_factor`.
    #[inline]
    pub fn to_physical<P: Pixel>(&self, scale_factor: f64) -> PhysicalPosition<P> {
        match *self {
            Self::Physical(pos) => pos.cast(),
            Self::Logical(pos) => pos.to_physical(scale_factor),
        }
    }
}

impl<P: Pixel> From<PhysicalPosition<P>> for Position {
    #[inline]
    fn from(position: PhysicalPosition<P>) -> Self {
        Self::Physical(position.cast())
    }
}

impl<P: Pixel> From<LogicalPosition<P>> for Position {
    #[inline]
    fn from(position: LogicalPosition<P>) -> Self {
        Self::Logical(position.cast())
    }
}

/// A size that is either physical or logical.
#[derive(Debug, Copy, Clone, PartialEq)]
pub enum Size {
    Physical(PhysicalSize<u32>),
    Logical(LogicalSize<f64>),
}

impl Size {
    /// Wraps any size convertible into [`Size`].
    #[inline]
    pub fn new<S: Into<Size>>(size: S) -> Self {
        size.into()
    }

    /// Resolves this size to logical dimensions at `scale_factor`.
    #[inline]
    pub fn to_logical<S: Pixel>(&self, scale_factor: f64) -> LogicalSize<S> {
        match *self {
            Self::Physical(size) => size.to_logical(scale_factor),
            Self::Logical(size) => size.cast(),
        }
    }

    /// Resolves this size to physical dimensions at `scale_factor`.
    #[inline]
    pub fn to_physical<S: Pixel>(&self, scale_factor: f64) -> PhysicalSize<S> {
        match *self {
            Self::Physical(size) => size.cast(),
            Self::Logical(size) => size.to_physical(scale_factor),
        }
    }

    /// Clamps a size between `min` and `max` in physical `f64` space before converting to `u32`,
    /// preserving fractional bounds and handling `NaN` without panicking.
    #[inline]
    pub fn clamp(
        input: impl Into<Size>,
        min: impl Into<Size>,
        max: impl Into<Size>,
        scale_factor: f64,
    ) -> Size {
        let input = input.into().to_physical::<f64>(scale_factor);
        let min = min.into().to_physical::<f64>(scale_factor);
        let max = max.into().to_physical::<f64>(scale_factor);
        let width = input.width.max(min.width).min(max.width);
        let height = input.height.max(min.height).min(max.height);
        Size::Physical(PhysicalSize::new(width, height).cast())
    }
}

impl<S: Pixel> From<PhysicalSize<S>> for Size {
    #[inline]
    fn from(size: PhysicalSize<S>) -> Self {
        Self::Physical(size.cast())
    }
}

impl<S: Pixel> From<LogicalSize<S>> for Size {
    #[inline]
    fn from(size: LogicalSize<S>) -> Self {
        Self::Logical(size.cast())
    }
}
//! Core geometry primitives and axis selectors.

mod math;
pub use math::{MaybeMath, MaybeResolve, ResolveOrZero};

use core::ops::{Add, Div, Mul, Sub};

use crate::types::{FlexDirection, RequestedAxis};

/// Physical layout axis.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AbsoluteAxis {
    Horizontal,
    Vertical,
}

impl AbsoluteAxis {
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub const fn other_axis(self) -> Self {
        match self {
            Self::Horizontal => Self::Vertical,
            Self::Vertical => Self::Horizontal,
        }
    }
}

impl From<AbsoluteAxis> for RequestedAxis {
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    fn from(axis: AbsoluteAxis) -> Self {
        match axis {
            AbsoluteAxis::Horizontal => Self::Horizontal,
            AbsoluteAxis::Vertical => Self::Vertical,
        }
    }
}

/// Writing-mode-relative layout axis (horizontal writing mode: `Inline == Horizontal`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AbstractAxis {
    Inline,
    Block,
}

impl AbstractAxis {
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub const fn other(self) -> Self {
        match self {
            Self::Inline => Self::Block,
            Self::Block => Self::Inline,
        }
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub const fn to_abs(self) -> AbsoluteAxis {
        match self {
            Self::Inline => AbsoluteAxis::Horizontal,
            Self::Block => AbsoluteAxis::Vertical,
        }
    }
}

/// A 2D point `(x, y)`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct Point<T> {
    pub x: T,
    pub y: T,
}

impl Point<f32> {
    pub const ZERO: Self = Self { x: 0.0, y: 0.0 };
}

impl<T> Point<Option<T>> {
    pub const NONE: Self = Self { x: None, y: None };
}

impl<T> Point<T> {
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub const fn new(x: T, y: T) -> Self {
        Self { x, y }
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub fn map<R, F: FnMut(T) -> R>(self, mut f: F) -> Point<R> {
        Point { x: f(self.x), y: f(self.y) }
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub fn transpose(self) -> Point<T> {
        Point { x: self.y, y: self.x }
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub fn get(self, axis: AbstractAxis) -> T {
        match axis {
            AbstractAxis::Inline => self.x,
            AbstractAxis::Block => self.y,
        }
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub fn get_abs(self, axis: AbsoluteAxis) -> T {
        match axis {
            AbsoluteAxis::Horizontal => self.x,
            AbsoluteAxis::Vertical => self.y,
        }
    }
}

impl<T: Add<Output = T>> Add for Point<T> {
    type Output = Self;
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    fn add(self, rhs: Self) -> Self {
        Self { x: self.x + rhs.x, y: self.y + rhs.y }
    }
}

impl<T: Sub<Output = T>> Sub for Point<T> {
    type Output = Self;
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    fn sub(self, rhs: Self) -> Self {
        Self { x: self.x - rhs.x, y: self.y - rhs.y }
    }
}

/// A 2D size `(width, height)`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct Size<T> {
    pub width: T,
    pub height: T,
}

impl Size<f32> {
    pub const ZERO: Self = Self { width: 0.0, height: 0.0 };
}

impl<T> Size<Option<T>> {
    pub const NONE: Self = Self { width: None, height: None };
}

impl Size<AvailableSpace> {
    pub const MIN_CONTENT: Self = Self {
        width: AvailableSpace::MinContent,
        height: AvailableSpace::MinContent,
    };
    pub const MAX_CONTENT: Self = Self {
        width: AvailableSpace::MaxContent,
        height: AvailableSpace::MaxContent,
    };
}

impl<T> From<Point<T>> for Size<T> {
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    fn from(p: Point<T>) -> Self {
        Self { width: p.x, height: p.y }
    }
}

impl<T> Size<T> {
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub const fn new(width: T, height: T) -> Self {
        Self { width, height }
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub fn map<R, F: FnMut(T) -> R>(self, mut f: F) -> Size<R> {
        Size { width: f(self.width), height: f(self.height) }
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub fn zip_map<B, R, F: FnMut(T, B) -> R>(self, other: Size<B>, mut f: F) -> Size<R> {
        Size {
            width: f(self.width, other.width),
            height: f(self.height, other.height),
        }
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub fn get(self, axis: AbstractAxis) -> T {
        match axis {
            AbstractAxis::Inline => self.width,
            AbstractAxis::Block => self.height,
        }
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub fn get_abs(self, axis: AbsoluteAxis) -> T {
        match axis {
            AbsoluteAxis::Horizontal => self.width,
            AbsoluteAxis::Vertical => self.height,
        }
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub fn set(&mut self, axis: AbstractAxis, value: T) {
        match axis {
            AbstractAxis::Inline => self.width = value,
            AbstractAxis::Block => self.height = value,
        }
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub fn set_abs(&mut self, axis: AbsoluteAxis, value: T) {
        match axis {
            AbsoluteAxis::Horizontal => self.width = value,
            AbsoluteAxis::Vertical => self.height = value,
        }
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub fn from_cross(dir: FlexDirection, value: T) -> Self
    where
        T: Default,
    {
        if dir.is_row() {
            Self { width: T::default(), height: value }
        } else {
            Self { width: value, height: T::default() }
        }
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub fn from_axes(axis: AbstractAxis, primary: T, other: T) -> Self {
        match axis {
            AbstractAxis::Inline => Self { width: primary, height: other },
            AbstractAxis::Block => Self { width: other, height: primary },
        }
    }
}

impl<T> Size<Option<T>> {
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub fn or(self, other: Self) -> Self {
        Self {
            width: self.width.or(other.width),
            height: self.height.or(other.height),
        }
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub fn unwrap_or(self, other: Size<T>) -> Size<T> {
        Size {
            width: self.width.unwrap_or(other.width),
            height: self.height.unwrap_or(other.height),
        }
    }
}

impl Size<Option<f32>> {
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub fn maybe_apply_aspect_ratio(self, aspect_ratio: Option<f32>) -> Self {
        let Some(ratio) = aspect_ratio else { return self };
        match (self.width, self.height) {
            (Some(w), None) => Self { width: Some(w), height: Some(w / ratio) },
            (None, Some(h)) => Self { width: Some(h * ratio), height: Some(h) },
            _ => self,
        }
    }
}

impl<T: Add<Output = T>> Add for Size<T> {
    type Output = Self;
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    fn add(self, rhs: Self) -> Self {
        Self { width: self.width + rhs.width, height: self.height + rhs.height }
    }
}

impl<T: Sub<Output = T>> Sub for Size<T> {
    type Output = Self;
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    fn sub(self, rhs: Self) -> Self {
        Self { width: self.width - rhs.width, height: self.height - rhs.height }
    }
}

impl<T: Copy + Mul<Output = T>> Mul<T> for Size<T> {
    type Output = Self;
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    fn mul(self, rhs: T) -> Self {
        Self { width: self.width * rhs, height: self.height * rhs }
    }
}

impl<T: Copy + Div<Output = T>> Div<T> for Size<T> {
    type Output = Self;
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    fn div(self, rhs: T) -> Self {
        Self { width: self.width / rhs, height: self.height / rhs }
    }
}

/// Start and end values along a single axis.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct Line<T> {
    pub start: T,
    pub end: T,
}

impl Line<bool> {
    pub const FALSE: Self = Self { start: false, end: false };
    pub const TRUE: Self = Self { start: true, end: true };
}

impl Line<f32> {
    pub const ZERO: Self = Self { start: 0.0, end: 0.0 };
}

impl<T> Line<T> {
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub const fn new(start: T, end: T) -> Self {
        Self { start, end }
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub fn map<R, F: FnMut(T) -> R>(self, mut f: F) -> Line<R> {
        Line { start: f(self.start), end: f(self.end) }
    }
}

impl<T: Add<Output = T>> Line<T> {
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub fn sum(self) -> T {
        self.start + self.end
    }
}

/// Four-sided rectangle edges `(left, right, top, bottom)`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct Rect<T> {
    pub left: T,
    pub right: T,
    pub top: T,
    pub bottom: T,
}

impl Rect<f32> {
    pub const ZERO: Self = Self { left: 0.0, right: 0.0, top: 0.0, bottom: 0.0 };

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub fn union(self, other: Self) -> Self {
        Self {
            left: self.left.min(other.left),
            right: self.right.max(other.right),
            top: self.top.min(other.top),
            bottom: self.bottom.max(other.bottom),
        }
    }
}

impl<T> Rect<Option<T>> {
    pub const NONE: Self = Self { left: None, right: None, top: None, bottom: None };
}

impl<T> Rect<T> {
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub fn map<R, F: FnMut(T) -> R>(self, mut f: F) -> Rect<R> {
        Rect {
            left: f(self.left),
            right: f(self.right),
            top: f(self.top),
            bottom: f(self.bottom),
        }
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub fn horizontal_components(self) -> Line<T> {
        Line { start: self.left, end: self.right }
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub fn vertical_components(self) -> Line<T> {
        Line { start: self.top, end: self.bottom }
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub fn grid_axis_sum(self, axis: AbstractAxis) -> T
    where
        T: Add<Output = T>,
    {
        match axis {
            AbstractAxis::Inline => self.left + self.right,
            AbstractAxis::Block => self.top + self.bottom,
        }
    }
}

impl<T: Copy + Add<Output = T>> Rect<T> {
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub fn horizontal_axis_sum(&self) -> T {
        self.left + self.right
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub fn vertical_axis_sum(&self) -> T {
        self.top + self.bottom
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub fn sum_axes(&self) -> Size<T> {
        Size {
            width: self.left + self.right,
            height: self.top + self.bottom,
        }
    }
}

impl<T: Add<Output = T>> Add for Rect<T> {
    type Output = Self;
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    fn add(self, rhs: Self) -> Self {
        Self {
            left: self.left + rhs.left,
            right: self.right + rhs.right,
            top: self.top + rhs.top,
            bottom: self.bottom + rhs.bottom,
        }
    }
}

/// Space available along a single axis for layout.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum AvailableSpace {
    Definite(f32),
    MinContent,
    MaxContent,
}

impl AvailableSpace {
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub const fn is_definite(self) -> bool {
        matches!(self, Self::Definite(_))
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub const fn is_rough(self) -> bool {
        !self.is_definite()
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub const fn into_option(self) -> Option<f32> {
        match self {
            Self::Definite(v) => Some(v),
            Self::MinContent | Self::MaxContent => None,
        }
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub const fn unwrap_or(self, default: f32) -> f32 {
        match self {
            Self::Definite(v) => v,
            Self::MinContent | Self::MaxContent => default,
        }
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub fn map_definite_value(self, f: impl FnOnce(f32) -> f32) -> Self {
        match self {
            Self::Definite(v) => Self::Definite(f(v)),
            other => other,
        }
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub fn maybe_set(self, value: Option<f32>) -> Self {
        match value {
            Some(v) => Self::Definite(v),
            None => self,
        }
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub fn compute_free_space(self, used: f32) -> f32 {
        match self {
            Self::MaxContent => f32::INFINITY,
            Self::MinContent => 0.0,
            Self::Definite(v) => v - used,
        }
    }
}

impl From<f32> for AvailableSpace {
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    fn from(v: f32) -> Self {
        Self::Definite(v)
    }
}

impl From<Option<f32>> for AvailableSpace {
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    fn from(v: Option<f32>) -> Self {
        match v {
            Some(v) => Self::Definite(v),
            None => Self::MaxContent,
        }
    }
}

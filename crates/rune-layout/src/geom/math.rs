//! Optional-preserving float arithmetic and CSS length resolution traits.

use super::{AvailableSpace, Size};

/// Optional-preserving float arithmetic matching CSS layout conventions.
pub trait MaybeMath<In, Out> {
    fn maybe_min(self, rhs: In) -> Out;
    fn maybe_max(self, rhs: In) -> Out;
    fn maybe_clamp(self, min: In, max: In) -> Out;
    fn maybe_add(self, rhs: In) -> Out;
    fn maybe_sub(self, rhs: In) -> Out;
}

impl MaybeMath<Option<f32>, f32> for f32 {
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    fn maybe_min(self, rhs: Option<f32>) -> f32 {
        rhs.map_or(self, |r| self.min(r))
    }
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    fn maybe_max(self, rhs: Option<f32>) -> f32 {
        rhs.map_or(self, |r| self.max(r))
    }
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    fn maybe_clamp(self, min: Option<f32>, max: Option<f32>) -> f32 {
        self.maybe_min(max).maybe_max(min)
    }
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    fn maybe_add(self, rhs: Option<f32>) -> f32 {
        rhs.map_or(self, |r| self + r)
    }
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    fn maybe_sub(self, rhs: Option<f32>) -> f32 {
        rhs.map_or(self, |r| self - r)
    }
}

impl MaybeMath<f32, Option<f32>> for Option<f32> {
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    fn maybe_min(self, rhs: f32) -> Option<f32> {
        self.map(|v| v.min(rhs))
    }
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    fn maybe_max(self, rhs: f32) -> Option<f32> {
        self.map(|v| v.max(rhs))
    }
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    fn maybe_clamp(self, min: f32, max: f32) -> Option<f32> {
        self.map(|v| v.min(max).max(min))
    }
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    fn maybe_add(self, rhs: f32) -> Option<f32> {
        self.map(|v| v + rhs)
    }
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    fn maybe_sub(self, rhs: f32) -> Option<f32> {
        self.map(|v| v - rhs)
    }
}

impl MaybeMath<Option<f32>, Option<f32>> for Option<f32> {
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    fn maybe_min(self, rhs: Option<f32>) -> Option<f32> {
        self.map(|v| v.maybe_min(rhs))
    }
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    fn maybe_max(self, rhs: Option<f32>) -> Option<f32> {
        self.map(|v| v.maybe_max(rhs))
    }
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    fn maybe_clamp(self, min: Option<f32>, max: Option<f32>) -> Option<f32> {
        self.map(|v| v.maybe_clamp(min, max))
    }
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    fn maybe_add(self, rhs: Option<f32>) -> Option<f32> {
        self.map(|v| v.maybe_add(rhs))
    }
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    fn maybe_sub(self, rhs: Option<f32>) -> Option<f32> {
        self.map(|v| v.maybe_sub(rhs))
    }
}

impl MaybeMath<f32, AvailableSpace> for AvailableSpace {
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    fn maybe_min(self, rhs: f32) -> AvailableSpace {
        self.map_definite_value(|v| v.min(rhs))
    }
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    fn maybe_max(self, rhs: f32) -> AvailableSpace {
        self.map_definite_value(|v| v.max(rhs))
    }
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    fn maybe_clamp(self, min: f32, max: f32) -> AvailableSpace {
        self.map_definite_value(|v| v.min(max).max(min))
    }
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    fn maybe_add(self, rhs: f32) -> AvailableSpace {
        self.map_definite_value(|v| v + rhs)
    }
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    fn maybe_sub(self, rhs: f32) -> AvailableSpace {
        self.map_definite_value(|v| v - rhs)
    }
}

impl MaybeMath<Option<f32>, AvailableSpace> for AvailableSpace {
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    fn maybe_min(self, rhs: Option<f32>) -> AvailableSpace {
        self.map_definite_value(|v| v.maybe_min(rhs))
    }
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    fn maybe_max(self, rhs: Option<f32>) -> AvailableSpace {
        self.map_definite_value(|v| v.maybe_max(rhs))
    }
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    fn maybe_clamp(self, min: Option<f32>, max: Option<f32>) -> AvailableSpace {
        self.map_definite_value(|v| v.maybe_clamp(min, max))
    }
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    fn maybe_add(self, rhs: Option<f32>) -> AvailableSpace {
        self.map_definite_value(|v| v.maybe_add(rhs))
    }
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    fn maybe_sub(self, rhs: Option<f32>) -> AvailableSpace {
        self.map_definite_value(|v| v.maybe_sub(rhs))
    }
}

impl<T, In, Out> MaybeMath<Size<In>, Size<Out>> for Size<T>
where
    T: MaybeMath<In, Out>,
{
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    fn maybe_min(self, rhs: Size<In>) -> Size<Out> {
        Size { width: self.width.maybe_min(rhs.width), height: self.height.maybe_min(rhs.height) }
    }
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    fn maybe_max(self, rhs: Size<In>) -> Size<Out> {
        Size { width: self.width.maybe_max(rhs.width), height: self.height.maybe_max(rhs.height) }
    }
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    fn maybe_clamp(self, min: Size<In>, max: Size<In>) -> Size<Out> {
        Size {
            width: self.width.maybe_clamp(min.width, max.width),
            height: self.height.maybe_clamp(min.height, max.height),
        }
    }
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    fn maybe_add(self, rhs: Size<In>) -> Size<Out> {
        Size { width: self.width.maybe_add(rhs.width), height: self.height.maybe_add(rhs.height) }
    }
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    fn maybe_sub(self, rhs: Size<In>) -> Size<Out> {
        Size { width: self.width.maybe_sub(rhs.width), height: self.height.maybe_sub(rhs.height) }
    }
}

/// Resolving CSS lengths/percentages against an optional containing-block basis.
pub trait MaybeResolve<Context, Concrete> {
    fn maybe_resolve(self, context: Context) -> Concrete;
}

/// Resolving CSS lengths/percentages to concrete values, defaulting unresolved percentages to `0.0`.
pub trait ResolveOrZero<Context, Concrete> {
    fn resolve_or_zero(self, context: Context) -> Concrete;
}

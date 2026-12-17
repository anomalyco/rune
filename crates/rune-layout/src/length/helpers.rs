//! CSS length resolution impls and ergonomic constructor helpers.

use crate::geom::{Line, MaybeResolve, Point, Rect, ResolveOrZero, Size};

use super::grid::{GridPlacement, GridTemplateComponent, GridTrack};
use super::{Dimension, LengthPercentage, LengthPercentageAuto};

macro_rules! impl_resolve_scalar {
    ($ty:ty) => {
        impl MaybeResolve<Option<f32>, Option<f32>> for $ty {
            #[cfg_attr(not(feature = "size-lean"), inline(always))]
            fn maybe_resolve(self, context: Option<f32>) -> Option<f32> {
                self.into_raw().resolve_to_option(context)
            }
        }
        impl MaybeResolve<f32, Option<f32>> for $ty {
            #[cfg_attr(not(feature = "size-lean"), inline(always))]
            fn maybe_resolve(self, context: f32) -> Option<f32> {
                self.into_raw().resolve_to_option(Some(context))
            }
        }
        impl ResolveOrZero<Option<f32>, f32> for $ty {
            #[cfg_attr(not(feature = "size-lean"), inline(always))]
            fn resolve_or_zero(self, context: Option<f32>) -> f32 {
                self.into_raw().resolve_or_zero(context)
            }
        }
        impl ResolveOrZero<f32, f32> for $ty {
            #[cfg_attr(not(feature = "size-lean"), inline(always))]
            fn resolve_or_zero(self, context: f32) -> f32 {
                self.into_raw().resolve_or_zero(Some(context))
            }
        }
    };
}

impl_resolve_scalar!(LengthPercentage);
impl_resolve_scalar!(LengthPercentageAuto);
impl_resolve_scalar!(Dimension);

impl<T: MaybeResolve<Option<f32>, Option<f32>>> MaybeResolve<Size<Option<f32>>, Size<Option<f32>>>
    for Size<T>
{
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    fn maybe_resolve(self, context: Size<Option<f32>>) -> Size<Option<f32>> {
        Size {
            width: self.width.maybe_resolve(context.width),
            height: self.height.maybe_resolve(context.height),
        }
    }
}

impl<T: MaybeResolve<Option<f32>, Option<f32>>> MaybeResolve<Size<f32>, Size<Option<f32>>>
    for Size<T>
{
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    fn maybe_resolve(self, context: Size<f32>) -> Size<Option<f32>> {
        Size {
            width: self.width.maybe_resolve(Some(context.width)),
            height: self.height.maybe_resolve(Some(context.height)),
        }
    }
}

impl<T: ResolveOrZero<Option<f32>, f32>> ResolveOrZero<Size<Option<f32>>, Size<f32>> for Size<T> {
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    fn resolve_or_zero(self, context: Size<Option<f32>>) -> Size<f32> {
        Size {
            width: self.width.resolve_or_zero(context.width),
            height: self.height.resolve_or_zero(context.height),
        }
    }
}

impl<T: ResolveOrZero<Option<f32>, f32>> ResolveOrZero<Option<f32>, Rect<f32>> for Rect<T> {
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    fn resolve_or_zero(self, context: Option<f32>) -> Rect<f32> {
        Rect {
            left: self.left.resolve_or_zero(context),
            right: self.right.resolve_or_zero(context),
            top: self.top.resolve_or_zero(context),
            bottom: self.bottom.resolve_or_zero(context),
        }
    }
}

// ---------------------------------------------------------------------------
// Style-helper constructors matching Taffy ergonomics
// ---------------------------------------------------------------------------

pub trait FromLength {
    fn from_length(v: f32) -> Self;
}

pub trait FromPercent {
    fn from_percent(v: f32) -> Self;
}

pub trait FromFr {
    fn from_fr(v: f32) -> Self;
}

pub trait LayoutZero {
    const ZERO: Self;
    fn zero() -> Self
    where
        Self: Sized,
    {
        Self::ZERO
    }
}

pub trait LayoutAuto {
    const AUTO: Self;
    fn auto() -> Self
    where
        Self: Sized,
    {
        Self::AUTO
    }
}

pub trait LayoutMinContent {
    const MIN_CONTENT: Self;
    fn min_content() -> Self
    where
        Self: Sized,
    {
        Self::MIN_CONTENT
    }
}

pub trait LayoutMaxContent {
    const MAX_CONTENT: Self;
    fn max_content() -> Self
    where
        Self: Sized,
    {
        Self::MAX_CONTENT
    }
}

pub trait LayoutFitContent {
    fn fit_content(arg: LengthPercentage) -> Self;
}

pub use LayoutAuto as TaffyAuto;
pub use LayoutFitContent as TaffyFitContent;
pub use LayoutMaxContent as TaffyMaxContent;
pub use LayoutMinContent as TaffyMinContent;
pub use LayoutZero as TaffyZero;

impl FromLength for LengthPercentage {
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    fn from_length(v: f32) -> Self { Self::length(v) }
}
impl FromLength for LengthPercentageAuto {
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    fn from_length(v: f32) -> Self { Self::length(v) }
}
impl FromLength for Dimension {
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    fn from_length(v: f32) -> Self { Self::length(v) }
}
impl FromLength for GridTrack {
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    fn from_length(v: f32) -> Self { Self::fixed(v) }
}
impl FromLength for GridTemplateComponent {
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    fn from_length(v: f32) -> Self { Self::Single(GridTrack::fixed(v)) }
}

impl FromPercent for LengthPercentage {
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    fn from_percent(v: f32) -> Self { Self::percent(v) }
}
impl FromPercent for LengthPercentageAuto {
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    fn from_percent(v: f32) -> Self { Self::percent(v) }
}
impl FromPercent for Dimension {
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    fn from_percent(v: f32) -> Self { Self::percent(v) }
}
impl FromPercent for GridTrack {
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    fn from_percent(v: f32) -> Self { Self::percent(v) }
}
impl FromPercent for GridTemplateComponent {
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    fn from_percent(v: f32) -> Self { Self::Single(GridTrack::percent(v)) }
}

impl FromFr for GridTrack {
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    fn from_fr(v: f32) -> Self { Self::fr(v) }
}
impl FromFr for GridTemplateComponent {
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    fn from_fr(v: f32) -> Self { Self::Single(GridTrack::fr(v)) }
}

impl LayoutZero for f32 {
    const ZERO: Self = 0.0;
}
impl LayoutZero for LengthPercentage {
    const ZERO: Self = Self::ZERO;
}
impl LayoutZero for LengthPercentageAuto {
    const ZERO: Self = Self::ZERO;
}
impl LayoutZero for Dimension {
    const ZERO: Self = Self::ZERO;
}
impl<T: LayoutZero> LayoutZero for Size<T> {
    const ZERO: Self = Self { width: T::ZERO, height: T::ZERO };
}
impl<T: LayoutZero> LayoutZero for Rect<T> {
    const ZERO: Self = Self { left: T::ZERO, right: T::ZERO, top: T::ZERO, bottom: T::ZERO };
}
impl<T: LayoutZero> LayoutZero for Point<T> {
    const ZERO: Self = Self { x: T::ZERO, y: T::ZERO };
}

impl LayoutAuto for LengthPercentageAuto {
    const AUTO: Self = Self::AUTO;
}
impl LayoutAuto for Dimension {
    const AUTO: Self = Self::AUTO;
}
impl LayoutAuto for GridTrack {
    const AUTO: Self = Self::AUTO;
}
impl LayoutAuto for GridPlacement {
    const AUTO: Self = Self::Auto;
}
impl<T: LayoutAuto> LayoutAuto for Size<T> {
    const AUTO: Self = Self { width: T::AUTO, height: T::AUTO };
}
impl<T: LayoutAuto> LayoutAuto for Rect<T> {
    const AUTO: Self = Self { left: T::AUTO, right: T::AUTO, top: T::AUTO, bottom: T::AUTO };
}
impl<T: LayoutAuto> LayoutAuto for Line<T> {
    const AUTO: Self = Self { start: T::AUTO, end: T::AUTO };
}

impl LayoutMinContent for Dimension {
    const MIN_CONTENT: Self = Self::MIN_CONTENT;
}
impl LayoutMinContent for GridTrack {
    const MIN_CONTENT: Self = Self::MIN_CONTENT;
}
impl LayoutMaxContent for Dimension {
    const MAX_CONTENT: Self = Self::MAX_CONTENT;
}
impl LayoutMaxContent for GridTrack {
    const MAX_CONTENT: Self = Self::MAX_CONTENT;
}

impl LayoutFitContent for Dimension {
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    fn fit_content(arg: LengthPercentage) -> Self {
        if arg.into_raw().is_percent() {
            Self::fit_content_percent(arg.into_raw().value())
        } else {
            Self::fit_content_px(arg.into_raw().value())
        }
    }
}
impl LayoutFitContent for GridTrack {
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    fn fit_content(arg: LengthPercentage) -> Self {
        if arg.into_raw().is_percent() {
            Self::fit_content_percent(arg.into_raw().value())
        } else {
            Self::fit_content_px(arg.into_raw().value())
        }
    }
}

#[cfg_attr(not(feature = "size-lean"), inline(always))]
pub fn length<T: FromLength>(v: f32) -> T { T::from_length(v) }
#[cfg_attr(not(feature = "size-lean"), inline(always))]
pub fn percent<T: FromPercent>(v: f32) -> T { T::from_percent(v) }
#[cfg_attr(not(feature = "size-lean"), inline(always))]
pub fn fr<T: FromFr>(v: f32) -> T { T::from_fr(v) }
#[cfg_attr(not(feature = "size-lean"), inline(always))]
pub fn flex<T: FromFr>(v: f32) -> T { T::from_fr(v) }
#[cfg_attr(not(feature = "size-lean"), inline(always))]
pub fn zero<T: LayoutZero>() -> T { T::ZERO }
#[cfg_attr(not(feature = "size-lean"), inline(always))]
pub fn auto<T: LayoutAuto>() -> T { T::AUTO }
#[cfg_attr(not(feature = "size-lean"), inline(always))]
pub fn min_content<T: LayoutMinContent>() -> T { T::MIN_CONTENT }
#[cfg_attr(not(feature = "size-lean"), inline(always))]
pub fn max_content<T: LayoutMaxContent>() -> T { T::MAX_CONTENT }
#[cfg_attr(not(feature = "size-lean"), inline(always))]
pub fn fit_content<T: LayoutFitContent>(arg: LengthPercentage) -> T { T::fit_content(arg) }

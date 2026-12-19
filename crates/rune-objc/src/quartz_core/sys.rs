//! Raw `QuartzCore` structs, bitflags, opaque Objective-C types, and foreign bindings.

#![allow(non_upper_case_globals)]

use crate::cf::CFTimeInterval;
use crate::runtime::{AnyObject, NSUInteger};

/// Preferred frame-rate range for `CADisplayLink` (`CAFrameRateRange`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, PartialEq)]
pub struct CAFrameRateRange {
    /// Minimum requested frame rate in Hz.
    pub minimum: f32,
    /// Maximum requested frame rate in Hz.
    pub maximum: f32,
    /// Preferred frame rate in Hz.
    pub preferred: f32,
}

impl CAFrameRateRange {
    /// Default system-chosen frame-rate range (`0.0, 0.0, 0.0`).
    pub const DEFAULT: Self = Self {
        minimum: 0.0,
        maximum: 0.0,
        preferred: 0.0,
    };

    /// Creates a new frame-rate range.
    #[inline]
    pub const fn new(minimum: f32, maximum: f32, preferred: f32) -> Self {
        Self {
            minimum,
            maximum,
            preferred,
        }
    }
}

define_bitflags! {
    /// Autoresizing flags for `CALayer.autoresizingMask` (macOS).
    pub struct CAAutoresizingMask(u32) {
        const LayerNotSizable = 0;
        const LayerMinXMargin = 1;
        const LayerWidthSizable = 1 << 1;
        const LayerMaxXMargin = 1 << 2;
        const LayerMinYMargin = 1 << 3;
        const LayerHeightSizable = 1 << 4;
        const LayerMaxYMargin = 1 << 5;
    }
}

define_bitflags! {
    /// Corner mask flags for `CALayer.maskedCorners`.
    pub struct CACornerMask(NSUInteger) {
        const LayerMinXMinYCorner = 1;
        const LayerMaxXMinYCorner = 1 << 1;
        const LayerMinXMaxYCorner = 1 << 2;
        const LayerMaxXMaxYCorner = 1 << 3;
    }
}

define_objc_type! {
    /// Opaque `CALayer` instance.
    pub struct CALayer;
}
define_objc_type! {
    /// Opaque `CAMetalLayer` instance (subclass of [`CALayer`]).
    pub struct CAMetalLayer;
}
define_objc_type! {
    /// Opaque `id<CAMetalDrawable>` instance.
    pub struct CAMetalDrawable;
}
define_objc_type! {
    /// Opaque `CAEDRMetadata` instance.
    pub struct CAEDRMetadata;
}
define_objc_type! {
    /// Opaque `CATransaction` class namespace.
    pub struct CATransaction;
}
define_objc_type! {
    /// Opaque `CADisplayLink` instance.
    pub struct CADisplayLink;
}
define_objc_type! {
    /// Opaque `CAAnimation` instance.
    pub struct CAAnimation;
}
define_objc_type! {
    /// Opaque `CAKeyframeAnimation` instance (subclass of [`CAAnimation`]).
    pub struct CAKeyframeAnimation;
}
define_objc_type! {
    /// Opaque `CAMediaTimingFunction` instance.
    pub struct CAMediaTimingFunction;
}

impl_objc_deref!(CAMetalLayer => CALayer);
impl_objc_deref!(CAKeyframeAnimation => CAAnimation);
#[cfg(feature = "metal")]
impl_objc_deref!(CAMetalDrawable => crate::metal::MTLDrawable);

impl_objc_new!(CALayer);
impl_objc_new!(CAMetalLayer);

#[link(name = "QuartzCore", kind = "framework")]
unsafe extern "C" {
    pub static CAFrameRateRangeDefault: CAFrameRateRange;

    pub static kCAGravityCenter: *const AnyObject;
    pub static kCAGravityTop: *const AnyObject;
    pub static kCAGravityBottom: *const AnyObject;
    pub static kCAGravityLeft: *const AnyObject;
    pub static kCAGravityRight: *const AnyObject;
    pub static kCAGravityTopLeft: *const AnyObject;
    pub static kCAGravityTopRight: *const AnyObject;
    pub static kCAGravityBottomLeft: *const AnyObject;
    pub static kCAGravityBottomRight: *const AnyObject;
    pub static kCAGravityResize: *const AnyObject;
    pub static kCAGravityResizeAspect: *const AnyObject;
    pub static kCAGravityResizeAspectFill: *const AnyObject;

    pub static kCACornerCurveCircular: *const AnyObject;
    pub static kCACornerCurveContinuous: *const AnyObject;

    pub static kCAAnimationLinear: *const AnyObject;
    pub static kCAAnimationDiscrete: *const AnyObject;
    pub static kCAFillModeBoth: *const AnyObject;
    pub static kCAFillModeBackwards: *const AnyObject;
    pub static kCAMediaTimingFunctionLinear: *const AnyObject;

    pub static kCATransactionAnimationDuration: *const AnyObject;
    pub static kCATransactionDisableActions: *const AnyObject;
    pub static kCATransactionAnimationTimingFunction: *const AnyObject;
    pub static kCATransactionCompletionBlock: *const AnyObject;
}

#[link(name = "QuartzCore", kind = "framework")]
unsafe extern "C-unwind" {
    pub fn CACurrentMediaTime() -> CFTimeInterval;
    pub fn CAFrameRateRangeMake(minimum: f32, maximum: f32, preferred: f32) -> CAFrameRateRange;
    pub fn CAFrameRateRangeIsEqualToRange(range: CAFrameRateRange, other: CAFrameRateRange)
    -> bool;
}

/// Returns QuartzCore's current monotonic host media time in seconds.
#[inline]
pub fn current_media_time() -> CFTimeInterval {
    // SAFETY: `CACurrentMediaTime` is thread-safe and has no preconditions.
    unsafe { CACurrentMediaTime() }
}

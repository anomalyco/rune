//! Value structs, constants, and block handler aliases for `Metal`.

#![allow(non_upper_case_globals)]

use core::ptr::NonNull;

use crate::block::Block;
use crate::runtime::NSUInteger;

use super::objects::{MTLCommandBuffer, MTLDrawable};

/// Sentinel written into a counter sample buffer when a sample fails (`!0u64`).
pub const MTLCounterErrorValue: u64 = !0;

/// Sentinel pass sample index indicating no counter sample should be recorded.
pub const MTLCounterDontSample: NSUInteger = NSUInteger::MAX;

/// Bit shift of the CPU cache mode field inside `MTLResourceOptions`.
pub const MTLResourceCPUCacheModeShift: NSUInteger = 0;
/// Bit mask of the CPU cache mode field inside `MTLResourceOptions`.
pub const MTLResourceCPUCacheModeMask: NSUInteger = 0xf;
/// Bit shift of the storage mode field inside `MTLResourceOptions`.
pub const MTLResourceStorageModeShift: NSUInteger = 4;
/// Bit mask of the storage mode field inside `MTLResourceOptions`.
pub const MTLResourceStorageModeMask: NSUInteger = 0xf << MTLResourceStorageModeShift;
/// Bit shift of the hazard tracking mode field inside `MTLResourceOptions`.
pub const MTLResourceHazardTrackingModeShift: NSUInteger = 8;
/// Bit mask of the hazard tracking mode field inside `MTLResourceOptions`.
pub const MTLResourceHazardTrackingModeMask: NSUInteger = 0x3 << MTLResourceHazardTrackingModeShift;

/// Completion/scheduled handler block pointer (`MTLCommandBufferHandler`).
pub type MTLCommandBufferHandler = *mut Block<dyn Fn(NonNull<MTLCommandBuffer>)>;

/// Drawable presented handler block pointer (`MTLDrawablePresentedHandler`).
pub type MTLDrawablePresentedHandler = *mut Block<dyn Fn(NonNull<MTLDrawable>)>;

/// Opaque GPU-visible handle to a Metal resource for Tier 2 argument buffers (`MTLResourceID`,
/// macOS 13+ / iOS 16+).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct MTLResourceID {
    pub _impl: u64,
}

/// Three-dimensional pixel/texel origin (`MTLOrigin`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct MTLOrigin {
    pub x: NSUInteger,
    pub y: NSUInteger,
    pub z: NSUInteger,
}

impl MTLOrigin {
    /// Creates a new origin.
    #[inline]
    pub const fn new(x: NSUInteger, y: NSUInteger, z: NSUInteger) -> Self {
        Self { x, y, z }
    }
}

/// Three-dimensional extent in pixels/texels/threads (`MTLSize`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct MTLSize {
    pub width: NSUInteger,
    pub height: NSUInteger,
    pub depth: NSUInteger,
}

impl MTLSize {
    /// Creates a new size.
    #[inline]
    pub const fn new(width: NSUInteger, height: NSUInteger, depth: NSUInteger) -> Self {
        Self {
            width,
            height,
            depth,
        }
    }
}

/// Axis-aligned three-dimensional region (`MTLRegion`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct MTLRegion {
    pub origin: MTLOrigin,
    pub size: MTLSize,
}

impl MTLRegion {
    /// Creates a new region from `origin` and `size`.
    #[inline]
    pub const fn new(origin: MTLOrigin, size: MTLSize) -> Self {
        Self { origin, size }
    }

    /// Creates a 2D region at `z = 0` with `depth = 1`.
    #[inline]
    pub const fn new_2d(
        x: NSUInteger,
        y: NSUInteger,
        width: NSUInteger,
        height: NSUInteger,
    ) -> Self {
        Self {
            origin: MTLOrigin::new(x, y, 0),
            size: MTLSize::new(width, height, 1),
        }
    }
}

/// RGBA clear color for a render pass color attachment (`MTLClearColor`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, PartialEq)]
pub struct MTLClearColor {
    pub red: f64,
    pub green: f64,
    pub blue: f64,
    pub alpha: f64,
}

impl MTLClearColor {
    /// Creates a new clear color.
    #[inline]
    pub const fn new(red: f64, green: f64, blue: f64, alpha: f64) -> Self {
        Self {
            red,
            green,
            blue,
            alpha,
        }
    }
}

/// Render viewport (`MTLViewport`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, PartialEq)]
#[allow(non_snake_case)]
pub struct MTLViewport {
    pub originX: f64,
    pub originY: f64,
    pub width: f64,
    pub height: f64,
    pub znear: f64,
    pub zfar: f64,
}

/// Scissor rectangle (`MTLScissorRect`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct MTLScissorRect {
    pub x: NSUInteger,
    pub y: NSUInteger,
    pub width: NSUInteger,
    pub height: NSUInteger,
}

/// Resolved GPU timestamp counter sample (`MTLCounterResultTimestamp`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct MTLCounterResultTimestamp {
    pub timestamp: u64,
}

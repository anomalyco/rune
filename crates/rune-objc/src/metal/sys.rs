//! Foreign declarations and device-discovery helpers for Apple's `Metal` framework.

#![allow(non_upper_case_globals)]

#[cfg(not(any(target_os = "macos", target_abi = "macabi")))]
use core::ffi::c_void;

#[cfg(any(target_os = "macos", target_abi = "macabi"))]
use crate::cf::CFArrayRef;
use crate::cf::{CFArray, CfRef};
use crate::retained::Retained;
use crate::runtime::AnyObject;

use super::objects::MTLDevice;

#[link(name = "Metal", kind = "framework")]
unsafe extern "C" {
    /// Common counter set name for GPU timestamps (`"timestamp"`).
    pub static MTLCommonCounterSetTimestamp: *const AnyObject;
    /// Common counter set name for stage utilization (`"stageutilization"`).
    pub static MTLCommonCounterSetStageUtilization: *const AnyObject;
    /// Common counter set name for pipeline statistics (`"statistic"`).
    pub static MTLCommonCounterSetStatistic: *const AnyObject;
}

#[link(name = "Metal", kind = "framework")]
unsafe extern "C-unwind" {
    /// Returns the preferred system default `MTLDevice` (`+1` retained), or null.
    ///
    /// Note: Apple's `Metal` runtime expects `CoreGraphics` to be linked when
    /// calling this symbol.
    pub fn MTLCreateSystemDefaultDevice() -> *mut MTLDevice;

    /// Returns a `+1` retained `NSArray<id<MTLDevice>> *` (toll-free bridged to
    /// `CFArray`) of all Metal devices in the system (macOS / Mac Catalyst).
    #[cfg(any(target_os = "macos", target_abi = "macabi"))]
    pub fn MTLCopyAllDevices() -> CFArrayRef;
}

/// Returns the system default Metal device, if one is available.
#[inline]
pub fn create_system_default_device() -> Option<Retained<MTLDevice>> {
    // SAFETY: `MTLCreateSystemDefaultDevice` returns a `+1` retained device or null.
    let raw = unsafe { MTLCreateSystemDefaultDevice() };
    // SAFETY: `raw` is `+1` retained per the Create Rule.
    unsafe { Retained::from_retained(raw) }
}

/// Returns all Metal devices as a toll-free bridged `CFArray` of `MTLDevice` pointers.
///
/// On macOS and Mac Catalyst this calls `MTLCopyAllDevices()`. On other Apple
/// platforms (iOS/tvOS/visionOS, where `MTLCopyAllDevices` was only added in
/// OS 18/2), it wraps [`create_system_default_device`] in a 0- or 1-element array.
#[inline]
pub fn copy_all_devices() -> CfRef<CFArray> {
    #[cfg(any(target_os = "macos", target_abi = "macabi"))]
    {
        // SAFETY: `MTLCopyAllDevices` returns a `+1` retained `NSArray` bridged to `CFArray`.
        let raw = unsafe { MTLCopyAllDevices() };
        // SAFETY: `raw` is `+1` retained per the Copy Rule.
        unsafe { CfRef::from_create_rule(raw) }.expect("MTLCopyAllDevices returned NULL")
    }
    #[cfg(not(any(target_os = "macos", target_abi = "macabi")))]
    {
        if let Some(device) = create_system_default_device() {
            let ptr = device.as_ptr().cast_const().cast::<c_void>();
            // SAFETY: `ptr` is a valid live Objective-C `MTLDevice`; `CFArray` retains it.
            unsafe { CFArray::from_ptrs(&[ptr]) }
        } else {
            // SAFETY: Empty slice requires no element pointers.
            unsafe { CFArray::from_ptrs(&[]) }
        }
    }
}

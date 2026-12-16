//! Minimal `IOSurface` ABI types, keys, foreign declarations, and
//! [`CfRef`](crate::CfRef) helpers.
//!
//! Enabled by the `io-surface` Cargo feature, which links Apple's `IOSurface`
//! framework.

#![allow(non_upper_case_globals)]

use core::ffi::{c_int, c_void};
use core::ptr;

use crate::cf::{Boolean, CFDictionary, CFDictionaryRef, CFStringRef, CFTypeID, CfRef};

/// Global `IOSurface` identifier (`IOSurfaceID`).
pub type IOSurfaceID = u32;
/// Four-character pixel format code (`OSType` / `FourCharCode`).
pub type OSType = u32;
/// Mach kernel return code (`kern_return_t`; `0` is `KERN_SUCCESS`).
pub type KernReturn = c_int;

define_bitflags! {
    /// Options for [`IOSurfaceLock`] and [`IOSurfaceUnlock`].
    pub struct IOSurfaceLockOptions(u32) {
        const ReadOnly = 0x1;
        const AvoidSync = 0x2;
    }
}

define_bitflags! {
    /// Purgeability state values for [`IOSurfaceSetPurgeable`].
    pub struct IOSurfacePurgeabilityState(u32) {
        const PurgeableNonVolatile = 0;
        const PurgeableVolatile = 1;
        const PurgeableEmpty = 2;
        const PurgeableKeepCurrent = 3;
    }
}

define_cf_type! {
    /// Opaque `IOSurface` CoreFoundation-bridged object.
    pub struct IOSurface;
}

/// Raw `IOSurfaceRef`.
pub type IOSurfaceRef = *const IOSurface;

#[link(name = "IOSurface", kind = "framework")]
unsafe extern "C" {
    pub static kIOSurfaceAllocSize: CFStringRef;
    pub static kIOSurfaceWidth: CFStringRef;
    pub static kIOSurfaceHeight: CFStringRef;
    pub static kIOSurfaceBytesPerRow: CFStringRef;
    pub static kIOSurfaceBytesPerElement: CFStringRef;
    pub static kIOSurfaceElementWidth: CFStringRef;
    pub static kIOSurfaceElementHeight: CFStringRef;
    pub static kIOSurfaceOffset: CFStringRef;
    pub static kIOSurfacePlaneInfo: CFStringRef;
    pub static kIOSurfacePlaneWidth: CFStringRef;
    pub static kIOSurfacePlaneHeight: CFStringRef;
    pub static kIOSurfacePlaneBytesPerRow: CFStringRef;
    pub static kIOSurfacePlaneOffset: CFStringRef;
    pub static kIOSurfacePlaneSize: CFStringRef;
    pub static kIOSurfacePlaneBytesPerElement: CFStringRef;
    pub static kIOSurfacePlaneElementWidth: CFStringRef;
    pub static kIOSurfacePlaneElementHeight: CFStringRef;
    pub static kIOSurfaceCacheMode: CFStringRef;
    pub static kIOSurfaceIsGlobal: CFStringRef;
    pub static kIOSurfacePixelFormat: CFStringRef;
    pub static kIOSurfaceName: CFStringRef;
}

#[link(name = "IOSurface", kind = "framework")]
unsafe extern "C-unwind" {
    pub fn IOSurfaceGetTypeID() -> CFTypeID;
    pub fn IOSurfaceCreate(properties: CFDictionaryRef) -> IOSurfaceRef;
    pub fn IOSurfaceLookup(csid: IOSurfaceID) -> IOSurfaceRef;
    pub fn IOSurfaceGetID(buffer: IOSurfaceRef) -> IOSurfaceID;
    pub fn IOSurfaceLock(
        buffer: IOSurfaceRef,
        options: IOSurfaceLockOptions,
        seed: *mut u32,
    ) -> KernReturn;
    pub fn IOSurfaceUnlock(
        buffer: IOSurfaceRef,
        options: IOSurfaceLockOptions,
        seed: *mut u32,
    ) -> KernReturn;
    pub fn IOSurfaceGetAllocSize(buffer: IOSurfaceRef) -> usize;
    pub fn IOSurfaceGetWidth(buffer: IOSurfaceRef) -> usize;
    pub fn IOSurfaceGetHeight(buffer: IOSurfaceRef) -> usize;
    pub fn IOSurfaceGetBytesPerElement(buffer: IOSurfaceRef) -> usize;
    pub fn IOSurfaceGetBytesPerRow(buffer: IOSurfaceRef) -> usize;
    pub fn IOSurfaceGetBaseAddress(buffer: IOSurfaceRef) -> *mut c_void;
    pub fn IOSurfaceGetElementWidth(buffer: IOSurfaceRef) -> usize;
    pub fn IOSurfaceGetElementHeight(buffer: IOSurfaceRef) -> usize;
    pub fn IOSurfaceGetPixelFormat(buffer: IOSurfaceRef) -> OSType;
    pub fn IOSurfaceGetSeed(buffer: IOSurfaceRef) -> u32;
    pub fn IOSurfaceGetPlaneCount(buffer: IOSurfaceRef) -> usize;
    pub fn IOSurfaceGetWidthOfPlane(buffer: IOSurfaceRef, plane_index: usize) -> usize;
    pub fn IOSurfaceGetHeightOfPlane(buffer: IOSurfaceRef, plane_index: usize) -> usize;
    pub fn IOSurfaceGetBytesPerElementOfPlane(buffer: IOSurfaceRef, plane_index: usize) -> usize;
    pub fn IOSurfaceGetBytesPerRowOfPlane(buffer: IOSurfaceRef, plane_index: usize) -> usize;
    pub fn IOSurfaceGetElementWidthOfPlane(buffer: IOSurfaceRef, plane_index: usize) -> usize;
    pub fn IOSurfaceGetElementHeightOfPlane(buffer: IOSurfaceRef, plane_index: usize) -> usize;
    pub fn IOSurfaceGetBaseAddressOfPlane(buffer: IOSurfaceRef, plane_index: usize) -> *mut c_void;
    pub fn IOSurfaceIncrementUseCount(buffer: IOSurfaceRef);
    pub fn IOSurfaceDecrementUseCount(buffer: IOSurfaceRef);
    pub fn IOSurfaceGetUseCount(buffer: IOSurfaceRef) -> i32;
    pub fn IOSurfaceIsInUse(buffer: IOSurfaceRef) -> Boolean;
    pub fn IOSurfaceSetPurgeable(
        buffer: IOSurfaceRef,
        new_state: u32,
        old_state: *mut u32,
    ) -> KernReturn;
}

impl IOSurface {
    /// Returns the CoreFoundation runtime type ID for `IOSurface`.
    #[inline]
    pub fn cf_type_id() -> CFTypeID {
        // SAFETY: Always safe to call.
        unsafe { IOSurfaceGetTypeID() }
    }

    /// Creates a new `IOSurface` described by `properties` (`IOSurfaceCreate`).
    ///
    /// # Safety
    ///
    /// `properties` must contain valid `kIOSurface*` keys and matching CF value types.
    #[inline]
    pub unsafe fn create(properties: &CFDictionary) -> Option<CfRef<Self>> {
        // SAFETY: Caller guarantees `properties` matches `IOSurfaceCreate` expectations.
        let raw = unsafe { IOSurfaceCreate(ptr::from_ref(properties)) };
        // SAFETY: `raw` is `+1` retained per the Create Rule.
        unsafe { CfRef::from_create_rule(raw) }
    }

    /// Looks up an existing `IOSurface` by ID (`IOSurfaceLookup`).
    #[inline]
    pub fn lookup(id: IOSurfaceID) -> Option<CfRef<Self>> {
        // SAFETY: `IOSurfaceLookup` returns a `+1` surface or null.
        let raw = unsafe { IOSurfaceLookup(id) };
        // SAFETY: `raw` is `+1` retained on success.
        unsafe { CfRef::from_create_rule(raw) }
    }

    /// Returns this surface's `IOSurfaceID`.
    #[inline]
    pub fn id(&self) -> IOSurfaceID {
        // SAFETY: `self` is a valid `IOSurface`.
        unsafe { IOSurfaceGetID(ptr::from_ref(self)) }
    }

    /// Locks the surface for CPU access (`IOSurfaceLock`).
    ///
    /// # Safety
    ///
    /// If non-null, `seed` must be valid for writing a `u32`. Every successful
    /// lock must be paired with [`Self::unlock`] using the same `options`.
    #[inline]
    pub unsafe fn lock(&self, options: IOSurfaceLockOptions, seed: *mut u32) -> KernReturn {
        // SAFETY: `self` is valid; caller guarantees `seed` validity.
        unsafe { IOSurfaceLock(ptr::from_ref(self), options, seed) }
    }

    /// Unlocks the surface after CPU access (`IOSurfaceUnlock`).
    ///
    /// # Safety
    ///
    /// If non-null, `seed` must be valid for writing a `u32`, and `options` must
    /// match the corresponding [`Self::lock`] call.
    #[inline]
    pub unsafe fn unlock(&self, options: IOSurfaceLockOptions, seed: *mut u32) -> KernReturn {
        // SAFETY: `self` is valid; caller guarantees `seed` validity and pairing.
        unsafe { IOSurfaceUnlock(ptr::from_ref(self), options, seed) }
    }

    /// Returns the total allocated backing size in bytes.
    #[inline]
    pub fn alloc_size(&self) -> usize {
        // SAFETY: `self` is a valid `IOSurface`.
        unsafe { IOSurfaceGetAllocSize(ptr::from_ref(self)) }
    }

    /// Returns the surface width in pixels.
    #[inline]
    pub fn width(&self) -> usize {
        // SAFETY: `self` is a valid `IOSurface`.
        unsafe { IOSurfaceGetWidth(ptr::from_ref(self)) }
    }

    /// Returns the surface height in pixels.
    #[inline]
    pub fn height(&self) -> usize {
        // SAFETY: `self` is a valid `IOSurface`.
        unsafe { IOSurfaceGetHeight(ptr::from_ref(self)) }
    }

    /// Returns the bytes per element.
    #[inline]
    pub fn bytes_per_element(&self) -> usize {
        // SAFETY: `self` is a valid `IOSurface`.
        unsafe { IOSurfaceGetBytesPerElement(ptr::from_ref(self)) }
    }

    /// Returns the stride in bytes per row.
    #[inline]
    pub fn bytes_per_row(&self) -> usize {
        // SAFETY: `self` is a valid `IOSurface`.
        unsafe { IOSurfaceGetBytesPerRow(ptr::from_ref(self)) }
    }

    /// Returns the base CPU address of the surface (must be locked before dereferencing).
    #[inline]
    pub fn base_address(&self) -> *mut c_void {
        // SAFETY: `self` is a valid `IOSurface`.
        unsafe { IOSurfaceGetBaseAddress(ptr::from_ref(self)) }
    }

    /// Returns the four-character pixel format code (`OSType`).
    #[inline]
    pub fn pixel_format(&self) -> OSType {
        // SAFETY: `self` is a valid `IOSurface`.
        unsafe { IOSurfaceGetPixelFormat(ptr::from_ref(self)) }
    }

    /// Returns the current modification seed.
    #[inline]
    pub fn seed(&self) -> u32 {
        // SAFETY: `self` is a valid `IOSurface`.
        unsafe { IOSurfaceGetSeed(ptr::from_ref(self)) }
    }

    /// Returns the number of planes (`0` for non-planar surfaces).
    #[inline]
    pub fn plane_count(&self) -> usize {
        // SAFETY: `self` is a valid `IOSurface`.
        unsafe { IOSurfaceGetPlaneCount(ptr::from_ref(self)) }
    }

    /// Returns the width in pixels of `plane_index`.
    #[inline]
    pub fn width_of_plane(&self, plane_index: usize) -> usize {
        // SAFETY: `self` is a valid `IOSurface`.
        unsafe { IOSurfaceGetWidthOfPlane(ptr::from_ref(self), plane_index) }
    }

    /// Returns the height in pixels of `plane_index`.
    #[inline]
    pub fn height_of_plane(&self, plane_index: usize) -> usize {
        // SAFETY: `self` is a valid `IOSurface`.
        unsafe { IOSurfaceGetHeightOfPlane(ptr::from_ref(self), plane_index) }
    }

    /// Returns the bytes per element of `plane_index`.
    #[inline]
    pub fn bytes_per_element_of_plane(&self, plane_index: usize) -> usize {
        // SAFETY: `self` is a valid `IOSurface`.
        unsafe { IOSurfaceGetBytesPerElementOfPlane(ptr::from_ref(self), plane_index) }
    }

    /// Returns the stride in bytes per row of `plane_index`.
    #[inline]
    pub fn bytes_per_row_of_plane(&self, plane_index: usize) -> usize {
        // SAFETY: `self` is a valid `IOSurface`.
        unsafe { IOSurfaceGetBytesPerRowOfPlane(ptr::from_ref(self), plane_index) }
    }

    /// Returns the base CPU address of `plane_index` (must be locked before dereferencing).
    #[inline]
    pub fn base_address_of_plane(&self, plane_index: usize) -> *mut c_void {
        // SAFETY: `self` is a valid `IOSurface`.
        unsafe { IOSurfaceGetBaseAddressOfPlane(ptr::from_ref(self), plane_index) }
    }

    /// Increments the surface's cross-process in-use count.
    #[inline]
    pub fn increment_use_count(&self) {
        // SAFETY: `self` is a valid `IOSurface`.
        unsafe { IOSurfaceIncrementUseCount(ptr::from_ref(self)) };
    }

    /// Decrements the surface's cross-process in-use count.
    #[inline]
    pub fn decrement_use_count(&self) {
        // SAFETY: `self` is a valid `IOSurface`.
        unsafe { IOSurfaceDecrementUseCount(ptr::from_ref(self)) };
    }

    /// Returns the local use count.
    #[inline]
    pub fn use_count(&self) -> i32 {
        // SAFETY: `self` is a valid `IOSurface`.
        unsafe { IOSurfaceGetUseCount(ptr::from_ref(self)) }
    }

    /// Returns `true` if any process holds an active use count on this surface.
    #[inline]
    pub fn is_in_use(&self) -> bool {
        // SAFETY: `self` is a valid `IOSurface`.
        unsafe { IOSurfaceIsInUse(ptr::from_ref(self)) != 0 }
    }

    /// Updates the surface purgeability state (`IOSurfaceSetPurgeable`).
    #[inline]
    pub fn set_purgeable(&self, new_state: u32, old_state: Option<&mut u32>) -> KernReturn {
        let out = old_state.map_or(ptr::null_mut(), ptr::from_mut);
        // SAFETY: `self` is valid and `out` is null or points to a writable `u32`.
        unsafe { IOSurfaceSetPurgeable(ptr::from_ref(self), new_state, out) }
    }
}

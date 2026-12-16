//! Ergonomic [`CfRef`] wrappers over `CVBuffer`, `CVImageBuffer`,
//! `CVPixelBuffer`, and `CoreVideo` host-clock/color helpers.

use core::ffi::{c_double, c_int, c_void};
use core::ptr;

use crate::cf::{
    CFDictionary, CFString, CFStringRef, CFType, CFTypeID, CFTypeRef, CfRef, kCFAllocatorDefault,
};
#[cfg(feature = "core-graphics")]
use crate::core_graphics::CGColorSpace;
#[cfg(feature = "io-surface")]
use crate::io_surface::IOSurface;
use crate::macros::opt_ptr;
use crate::runtime::{CGRect, CGSize};

use super::sys::{
    CVBuffer, CVBufferCopyAttachment, CVBufferCopyAttachments, CVBufferHasAttachment,
    CVBufferPropagateAttachments, CVBufferRemoveAllAttachments, CVBufferRemoveAttachment,
    CVBufferSetAttachment, CVBufferSetAttachments, CVColorPrimariesGetIntegerCodePointForString,
    CVGetCurrentHostTime, CVGetHostClockFrequency, CVGetHostClockMinimumTimeDelta, CVImageBuffer,
    CVImageBufferGetCleanRect, CVImageBufferGetDisplaySize, CVImageBufferGetEncodedSize,
    CVPixelBuffer, CVPixelBufferCreate, CVPixelBufferCreateWithBytes,
    CVPixelBufferCreateWithPlanarBytes, CVPixelBufferGetBaseAddress,
    CVPixelBufferGetBaseAddressOfPlane, CVPixelBufferGetBytesPerRow,
    CVPixelBufferGetBytesPerRowOfPlane, CVPixelBufferGetDataSize, CVPixelBufferGetExtendedPixels,
    CVPixelBufferGetHeight, CVPixelBufferGetHeightOfPlane, CVPixelBufferGetPixelFormatType,
    CVPixelBufferGetPlaneCount, CVPixelBufferGetTypeID, CVPixelBufferGetWidth,
    CVPixelBufferGetWidthOfPlane, CVPixelBufferIsPlanar, CVPixelBufferLockBaseAddress,
    CVPixelBufferReleaseBytesCallback, CVPixelBufferReleasePlanarBytesCallback,
    CVPixelBufferUnlockBaseAddress, CVTransferFunctionGetIntegerCodePointForString,
    CVYCbCrMatrixGetIntegerCodePointForString,
};
#[cfg(feature = "core-graphics")]
use super::sys::{CVImageBufferCreateColorSpaceFromAttachments, CVImageBufferGetColorSpace};
#[cfg(feature = "io-surface")]
use super::sys::{CVPixelBufferCreateWithIOSurface, CVPixelBufferGetIOSurface};
use super::types::{
    CVAttachmentMode, CVPixelBufferLockFlags, CVReturn, OSType, kCVReturnError, kCVReturnSuccess,
};

/// Returns the current host clock tick count (`CVGetCurrentHostTime`).
#[inline]
pub fn current_host_time() -> u64 {
    // SAFETY: `CVGetCurrentHostTime` is thread-safe and has no preconditions.
    unsafe { CVGetCurrentHostTime() }
}

/// Returns the host clock frequency in ticks per second (`CVGetHostClockFrequency`).
#[inline]
pub fn host_clock_frequency() -> c_double {
    // SAFETY: `CVGetHostClockFrequency` is thread-safe and has no preconditions.
    unsafe { CVGetHostClockFrequency() }
}

/// Returns the minimum host clock increment in ticks (`CVGetHostClockMinimumTimeDelta`).
#[inline]
pub fn host_clock_minimum_time_delta() -> u32 {
    // SAFETY: `CVGetHostClockMinimumTimeDelta` is thread-safe and has no preconditions.
    unsafe { CVGetHostClockMinimumTimeDelta() }
}

/// Maps a `kCVImageBufferColorPrimaries_*` string to its ISO/IEC 23091-4 integer code point.
///
/// # Safety
///
/// If non-null, `name` must be a valid `CFStringRef`.
#[inline]
pub unsafe fn color_primaries_code_point(name: CFStringRef) -> c_int {
    // SAFETY: Caller guarantees `name` is null or a valid `CFStringRef`.
    unsafe { CVColorPrimariesGetIntegerCodePointForString(name) }
}

/// Maps a `kCVImageBufferTransferFunction_*` string to its ISO/IEC 23091-4 integer code point.
///
/// # Safety
///
/// If non-null, `name` must be a valid `CFStringRef`.
#[inline]
pub unsafe fn transfer_function_code_point(name: CFStringRef) -> c_int {
    // SAFETY: Caller guarantees `name` is null or a valid `CFStringRef`.
    unsafe { CVTransferFunctionGetIntegerCodePointForString(name) }
}

/// Maps a `kCVImageBufferYCbCrMatrix_*` string to its ISO/IEC 23091-4 integer code point.
///
/// # Safety
///
/// If non-null, `name` must be a valid `CFStringRef`.
#[inline]
pub unsafe fn ycbcr_matrix_code_point(name: CFStringRef) -> c_int {
    // SAFETY: Caller guarantees `name` is null or a valid `CFStringRef`.
    unsafe { CVYCbCrMatrixGetIntegerCodePointForString(name) }
}

impl CVPixelBuffer {
    /// Returns the CoreFoundation runtime type ID for `CVPixelBuffer`.
    #[inline]
    pub fn cf_type_id() -> CFTypeID {
        // SAFETY: Always safe to call.
        unsafe { CVPixelBufferGetTypeID() }
    }

    /// Allocates a new `CVPixelBuffer` (`CVPixelBufferCreate`).
    ///
    /// # Safety
    ///
    /// If `attributes` is `Some`, its keys and values must match CoreVideo's
    /// `kCVPixelBuffer*` attribute types.
    #[inline]
    pub unsafe fn create(
        width: usize,
        height: usize,
        pixel_format_type: OSType,
        attributes: Option<&CFDictionary>,
    ) -> Result<CfRef<Self>, CVReturn> {
        let mut raw = ptr::null();
        // SAFETY: `raw` is a valid out-pointer; caller guarantees `attributes` validity.
        let status = unsafe {
            CVPixelBufferCreate(
                kCFAllocatorDefault,
                width,
                height,
                pixel_format_type,
                opt_ptr(attributes),
                &raw mut raw,
            )
        };
        if status != kCVReturnSuccess {
            return Err(status);
        }
        // SAFETY: `CVPixelBufferCreate` returned `kCVReturnSuccess`, transferring `+1` ownership.
        unsafe { CfRef::from_create_rule(raw) }.ok_or(kCVReturnError)
    }

    /// Wraps caller-supplied interleaved pixel memory in a `CVPixelBuffer`
    /// (`CVPixelBufferCreateWithBytes`).
    ///
    /// # Safety
    ///
    /// - `base_address` must be non-null and valid for `height * bytes_per_row`
    ///   bytes matching `width`, `height`, `pixel_format_type`, and `bytes_per_row`.
    /// - The memory must remain valid until `release_callback` is invoked (or
    ///   until the last reference to the buffer is dropped if `None`).
    /// - If `release_callback` is `Some`, CoreVideo may invoke it from any
    ///   thread when the buffer's retain count drops to zero, so
    ///   `release_ref_con` must be `'static` and safe to release across threads (`Send`).
    /// - If `attributes` is `Some`, it must contain valid `kCVPixelBuffer*` entries.
    #[inline]
    pub unsafe fn create_with_bytes(
        width: usize,
        height: usize,
        pixel_format_type: OSType,
        base_address: *mut c_void,
        bytes_per_row: usize,
        release_callback: CVPixelBufferReleaseBytesCallback,
        release_ref_con: *mut c_void,
        attributes: Option<&CFDictionary>,
    ) -> Result<CfRef<Self>, CVReturn> {
        let mut raw = ptr::null();
        // SAFETY: Forwarded from caller.
        let status = unsafe {
            CVPixelBufferCreateWithBytes(
                kCFAllocatorDefault,
                width,
                height,
                pixel_format_type,
                base_address,
                bytes_per_row,
                release_callback,
                release_ref_con,
                opt_ptr(attributes),
                &raw mut raw,
            )
        };
        if status != kCVReturnSuccess {
            return Err(status);
        }
        // SAFETY: `CVPixelBufferCreateWithBytes` succeeded, transferring `+1` ownership.
        unsafe { CfRef::from_create_rule(raw) }.ok_or(kCVReturnError)
    }

    /// Wraps caller-supplied planar pixel memory in a `CVPixelBuffer`
    /// (`CVPixelBufferCreateWithPlanarBytes`).
    ///
    /// # Safety
    ///
    /// - `plane_base_address`, `plane_width`, `plane_height`, and
    ///   `plane_bytes_per_row` must each be valid for `number_of_planes`
    ///   readable entries for the duration of this call, matching `width`,
    ///   `height`, and `pixel_format_type`.
    /// - Every plane's backing allocation (`plane_base_address[i]`, as well as
    ///   `data_ptr` if non-null for `data_size` bytes) must be suitably aligned
    ///   and cover at least `plane_height[i] * plane_bytes_per_row[i]` bytes,
    ///   and must remain valid and allocated until the `CVPixelBuffer` is
    ///   finally released—that is, until `release_callback` is invoked, or
    ///   until the last reference to the buffer (including clones and any
    ///   CoreVideo/GPU retains) is dropped when `release_callback` is `None`.
    /// - If `release_callback` is `Some`, CoreVideo may invoke it on any thread
    ///   on final release, so `release_ref_con`, `data_ptr`, and the plane
    ///   backing allocations must be `'static` and safe to release across
    ///   threads (`Send`).
    /// - If `attributes` is `Some`, it must contain valid `kCVPixelBuffer*`
    ///   keys and matching CoreFoundation value types.
    #[inline]
    pub unsafe fn create_with_planar_bytes(
        width: usize,
        height: usize,
        pixel_format_type: OSType,
        data_ptr: *mut c_void,
        data_size: usize,
        number_of_planes: usize,
        plane_base_address: *const *mut c_void,
        plane_width: *const usize,
        plane_height: *const usize,
        plane_bytes_per_row: *const usize,
        release_callback: CVPixelBufferReleasePlanarBytesCallback,
        release_ref_con: *mut c_void,
        attributes: Option<&CFDictionary>,
    ) -> Result<CfRef<Self>, CVReturn> {
        let mut raw = ptr::null();
        // SAFETY: Forwarded from caller.
        let status = unsafe {
            CVPixelBufferCreateWithPlanarBytes(
                kCFAllocatorDefault,
                width,
                height,
                pixel_format_type,
                data_ptr,
                data_size,
                number_of_planes,
                plane_base_address,
                plane_width,
                plane_height,
                plane_bytes_per_row,
                release_callback,
                release_ref_con,
                opt_ptr(attributes),
                &raw mut raw,
            )
        };
        if status != kCVReturnSuccess {
            return Err(status);
        }
        // SAFETY: `CVPixelBufferCreateWithPlanarBytes` succeeded, transferring `+1` ownership.
        unsafe { CfRef::from_create_rule(raw) }.ok_or(kCVReturnError)
    }

    /// Creates a `CVPixelBuffer` backed by an existing [`IOSurface`] without
    /// copying pixels (`CVPixelBufferCreateWithIOSurface`; requires `io-surface`).
    ///
    /// # Safety
    ///
    /// If `attributes` is `Some`, its keys and values must match CoreVideo's
    /// `kCVPixelBuffer*` attribute types.
    #[cfg(feature = "io-surface")]
    #[inline]
    pub unsafe fn create_with_iosurface(
        surface: &IOSurface,
        attributes: Option<&CFDictionary>,
    ) -> Result<CfRef<Self>, CVReturn> {
        let mut raw = ptr::null();
        // SAFETY: `surface` is valid; `raw` is a valid out-pointer; caller validates `attributes`.
        let status = unsafe {
            CVPixelBufferCreateWithIOSurface(
                kCFAllocatorDefault,
                ptr::from_ref(surface),
                opt_ptr(attributes),
                &raw mut raw,
            )
        };
        if status != kCVReturnSuccess {
            return Err(status);
        }
        // SAFETY: `CVPixelBufferCreateWithIOSurface` succeeded, transferring `+1` ownership.
        unsafe { CfRef::from_create_rule(raw) }.ok_or(kCVReturnError)
    }

    /// Returns the retained backing [`IOSurface`], if any
    /// (`CVPixelBufferGetIOSurface`; requires `io-surface`).
    #[cfg(feature = "io-surface")]
    #[inline]
    pub fn iosurface(&self) -> Option<CfRef<IOSurface>> {
        // SAFETY: `self` is a valid `CVPixelBuffer`.
        let raw = unsafe { CVPixelBufferGetIOSurface(ptr::from_ref(self)) };
        // SAFETY: `raw` follows the Get Rule and is retained here.
        unsafe { CfRef::from_get_rule(raw) }
    }

    /// Locks the pixel buffer base address for CPU access.
    ///
    /// # Safety
    ///
    /// Every successful call must be balanced with [`Self::unlock_base_address`]
    /// using the same `lock_flags`. Callers must also ensure exclusive write
    /// synchronization when locking without [`CVPixelBufferLockFlags::ReadOnly`].
    #[inline]
    pub unsafe fn lock_base_address(&self, lock_flags: CVPixelBufferLockFlags) -> CVReturn {
        // SAFETY: `self` is a valid `CVPixelBuffer`; caller upholds lock pairing.
        unsafe { CVPixelBufferLockBaseAddress(ptr::from_ref(self), lock_flags) }
    }

    /// Unlocks the pixel buffer base address after CPU access.
    ///
    /// # Safety
    ///
    /// Must pair with a prior successful [`Self::lock_base_address`] with the
    /// same `unlock_flags`.
    #[inline]
    pub unsafe fn unlock_base_address(&self, unlock_flags: CVPixelBufferLockFlags) -> CVReturn {
        // SAFETY: `self` is a valid `CVPixelBuffer`; caller upholds lock pairing.
        unsafe { CVPixelBufferUnlockBaseAddress(ptr::from_ref(self), unlock_flags) }
    }

    /// Returns the pixel buffer width in pixels.
    #[inline]
    pub fn width(&self) -> usize {
        // SAFETY: `self` is a valid `CVPixelBuffer`.
        unsafe { CVPixelBufferGetWidth(ptr::from_ref(self)) }
    }

    /// Returns the pixel buffer height in pixels.
    #[inline]
    pub fn height(&self) -> usize {
        // SAFETY: `self` is a valid `CVPixelBuffer`.
        unsafe { CVPixelBufferGetHeight(ptr::from_ref(self)) }
    }

    /// Returns the four-character pixel format code (`OSType`).
    #[inline]
    pub fn pixel_format_type(&self) -> OSType {
        // SAFETY: `self` is a valid `CVPixelBuffer`.
        unsafe { CVPixelBufferGetPixelFormatType(ptr::from_ref(self)) }
    }

    /// Returns the base CPU address of a non-planar pixel buffer (or the plane
    /// descriptor for a planar buffer).
    ///
    /// # Safety
    ///
    /// The caller must hold a lock acquired via [`Self::lock_base_address`]
    /// (`CVPixelBufferLockBaseAddress`) for the entire duration that the
    /// returned pointer is obtained and dereferenced, and must lock without
    /// [`CVPixelBufferLockFlags::ReadOnly`] before writing through it. Callers
    /// must also check for null before dereferencing.
    #[inline]
    pub unsafe fn base_address(&self) -> *mut c_void {
        // SAFETY: `self` is a valid `CVPixelBuffer`; caller holds the base-address lock.
        unsafe { CVPixelBufferGetBaseAddress(ptr::from_ref(self)) }
    }

    /// Returns the row stride in bytes.
    #[inline]
    pub fn bytes_per_row(&self) -> usize {
        // SAFETY: `self` is a valid `CVPixelBuffer`.
        unsafe { CVPixelBufferGetBytesPerRow(ptr::from_ref(self)) }
    }

    /// Returns the total byte size of the pixel data.
    #[inline]
    pub fn data_size(&self) -> usize {
        // SAFETY: `self` is a valid `CVPixelBuffer`.
        unsafe { CVPixelBufferGetDataSize(ptr::from_ref(self)) }
    }

    /// Returns `true` if the pixel buffer is planar.
    #[inline]
    pub fn is_planar(&self) -> bool {
        // SAFETY: `self` is a valid `CVPixelBuffer`.
        unsafe { CVPixelBufferIsPlanar(ptr::from_ref(self)) != 0 }
    }

    /// Returns the plane count (`0` for non-planar buffers).
    #[inline]
    pub fn plane_count(&self) -> usize {
        // SAFETY: `self` is a valid `CVPixelBuffer`.
        unsafe { CVPixelBufferGetPlaneCount(ptr::from_ref(self)) }
    }

    /// Returns the width in pixels of `plane_index`, or `None` if
    /// `plane_index >= self.plane_count()`.
    #[inline]
    pub fn width_of_plane(&self, plane_index: usize) -> Option<usize> {
        if plane_index >= self.plane_count() {
            return None;
        }
        // SAFETY: `self` is a valid `CVPixelBuffer` and `plane_index < self.plane_count()`.
        Some(unsafe { CVPixelBufferGetWidthOfPlane(ptr::from_ref(self), plane_index) })
    }

    /// Returns the height in pixels of `plane_index`, or `None` if
    /// `plane_index >= self.plane_count()`.
    #[inline]
    pub fn height_of_plane(&self, plane_index: usize) -> Option<usize> {
        if plane_index >= self.plane_count() {
            return None;
        }
        // SAFETY: `self` is a valid `CVPixelBuffer` and `plane_index < self.plane_count()`.
        Some(unsafe { CVPixelBufferGetHeightOfPlane(ptr::from_ref(self), plane_index) })
    }

    /// Returns the base CPU address of `plane_index`, or null if
    /// `plane_index >= self.plane_count()` (including for non-planar buffers).
    ///
    /// # Safety
    ///
    /// The caller must hold a lock acquired via [`Self::lock_base_address`]
    /// (`CVPixelBufferLockBaseAddress`) for the entire duration that the
    /// returned pointer is obtained and dereferenced, and must lock without
    /// [`CVPixelBufferLockFlags::ReadOnly`] before writing through it. Callers
    /// must also check for null before dereferencing.
    #[inline]
    pub unsafe fn base_address_of_plane(&self, plane_index: usize) -> *mut c_void {
        if plane_index >= self.plane_count() {
            return ptr::null_mut();
        }
        // SAFETY: `self` is valid, `plane_index < self.plane_count()`, and caller holds the lock.
        unsafe { CVPixelBufferGetBaseAddressOfPlane(ptr::from_ref(self), plane_index) }
    }

    /// Returns the row stride in bytes of `plane_index`, or `None` if
    /// `plane_index >= self.plane_count()`.
    #[inline]
    pub fn bytes_per_row_of_plane(&self, plane_index: usize) -> Option<usize> {
        if plane_index >= self.plane_count() {
            return None;
        }
        // SAFETY: `self` is a valid `CVPixelBuffer` and `plane_index < self.plane_count()`.
        Some(unsafe { CVPixelBufferGetBytesPerRowOfPlane(ptr::from_ref(self), plane_index) })
    }

    /// Returns `(left, right, top, bottom)` extended padding pixel counts.
    #[inline]
    pub fn extended_pixels(&self) -> (usize, usize, usize, usize) {
        let (mut left, mut right, mut top, mut bottom) = (0, 0, 0, 0);
        // SAFETY: `self` is valid and all four out-pointers are writable `usize`s.
        unsafe {
            CVPixelBufferGetExtendedPixels(
                ptr::from_ref(self),
                &raw mut left,
                &raw mut right,
                &raw mut top,
                &raw mut bottom,
            );
        }
        (left, right, top, bottom)
    }
}

impl CVImageBuffer {
    /// Returns the encoded full size of the image buffer.
    #[inline]
    pub fn encoded_size(&self) -> CGSize {
        // SAFETY: `self` is a valid `CVImageBuffer`.
        unsafe { CVImageBufferGetEncodedSize(ptr::from_ref(self)) }
    }

    /// Returns the display size (accounting for clean aperture and pixel aspect ratio).
    #[inline]
    pub fn display_size(&self) -> CGSize {
        // SAFETY: `self` is a valid `CVImageBuffer`.
        unsafe { CVImageBufferGetDisplaySize(ptr::from_ref(self)) }
    }

    /// Returns the clean aperture rectangle of the image buffer.
    #[inline]
    pub fn clean_rect(&self) -> CGRect {
        // SAFETY: `self` is a valid `CVImageBuffer`.
        unsafe { CVImageBufferGetCleanRect(ptr::from_ref(self)) }
    }

    /// Returns the retained `CGColorSpace` attached directly to this image
    /// buffer, if any (requires `core-graphics`).
    #[cfg(feature = "core-graphics")]
    #[inline]
    pub fn color_space(&self) -> Option<CfRef<CGColorSpace>> {
        // SAFETY: `self` is a valid `CVImageBuffer`.
        let raw = unsafe { CVImageBufferGetColorSpace(ptr::from_ref(self)) };
        // SAFETY: `raw` follows the Get Rule and is retained here.
        unsafe { CfRef::from_get_rule(raw) }
    }

    /// Creates a `CGColorSpace` from a `CVBuffer` attachments dictionary
    /// (`CVImageBufferCreateColorSpaceFromAttachments`; requires `core-graphics`).
    ///
    /// # Safety
    ///
    /// `attachments` must be a valid `CVBuffer` attachment dictionary whose
    /// color keys match CoreVideo's documented types.
    #[cfg(feature = "core-graphics")]
    #[inline]
    pub unsafe fn create_color_space_from_attachments(
        attachments: &CFDictionary,
    ) -> Option<CfRef<CGColorSpace>> {
        // SAFETY: Caller guarantees `attachments` is a valid CoreVideo dictionary.
        let raw =
            unsafe { CVImageBufferCreateColorSpaceFromAttachments(ptr::from_ref(attachments)) };
        // SAFETY: `raw` is `+1` retained per the Create Rule.
        unsafe { CfRef::from_create_rule(raw) }
    }
}

impl CVBuffer {
    /// Sets attachment `key` to `value` (`CVBufferSetAttachment`).
    ///
    /// # Safety
    ///
    /// `key` must be a valid non-null `CFStringRef`, and `value` must be a valid
    /// non-null `CFTypeRef` whose type matches CoreVideo's expectation for `key`.
    #[inline]
    pub unsafe fn set_attachment(
        &self,
        key: CFStringRef,
        value: CFTypeRef,
        mode: CVAttachmentMode,
    ) {
        // SAFETY: `self` is valid; caller guarantees `key` and `value` are valid.
        unsafe { CVBufferSetAttachment(ptr::from_ref(self), key, value, mode) };
    }

    /// Copies the attachment for `key` (`CVBufferCopyAttachment`).
    ///
    /// # Safety
    ///
    /// `key` must be a valid non-null `CFStringRef`.
    #[inline]
    pub unsafe fn copy_attachment(
        &self,
        key: CFStringRef,
        mode_out: Option<&mut CVAttachmentMode>,
    ) -> Option<CfRef<CFType>> {
        let mode_ptr = mode_out.map_or(ptr::null_mut(), ptr::from_mut);
        // SAFETY: `self` is valid, `mode_ptr` is null or writable, and caller validates `key`.
        let raw = unsafe { CVBufferCopyAttachment(ptr::from_ref(self), key, mode_ptr) };
        // SAFETY: `raw` is `+1` retained per the Copy Rule.
        unsafe { CfRef::from_create_rule(raw.cast::<CFType>()) }
    }

    /// Copies all attachments with the given propagation `mode`
    /// (`CVBufferCopyAttachments`).
    #[inline]
    pub fn copy_attachments(&self, mode: CVAttachmentMode) -> Option<CfRef<CFDictionary>> {
        // SAFETY: `self` is a valid `CVBuffer`.
        let raw = unsafe { CVBufferCopyAttachments(ptr::from_ref(self), mode) };
        // SAFETY: `raw` is `+1` retained per the Copy Rule.
        unsafe { CfRef::from_create_rule(raw) }
    }

    /// Removes attachment `key` (`CVBufferRemoveAttachment`).
    ///
    /// # Safety
    ///
    /// `key` must be a valid non-null `CFStringRef`.
    #[inline]
    pub unsafe fn remove_attachment(&self, key: CFStringRef) {
        // SAFETY: `self` is valid; caller guarantees `key` is a valid `CFStringRef`.
        unsafe { CVBufferRemoveAttachment(ptr::from_ref(self), key) };
    }

    /// Removes all attachments (`CVBufferRemoveAllAttachments`).
    #[inline]
    pub fn remove_all_attachments(&self) {
        // SAFETY: `self` is a valid `CVBuffer`.
        unsafe { CVBufferRemoveAllAttachments(ptr::from_ref(self)) };
    }

    /// Sets a dictionary of attachments (`CVBufferSetAttachments`).
    ///
    /// # Safety
    ///
    /// `attachments` must contain valid `CFString` keys and matching `CFType` values.
    #[inline]
    pub unsafe fn set_attachments(&self, attachments: &CFDictionary, mode: CVAttachmentMode) {
        // SAFETY: `self` is valid; caller validates `attachments`.
        unsafe { CVBufferSetAttachments(ptr::from_ref(self), ptr::from_ref(attachments), mode) };
    }

    /// Propagates all propagatable attachments from `self` into `destination`.
    #[inline]
    pub fn propagate_attachments(&self, destination: &Self) {
        // SAFETY: Both `self` and `destination` are valid `CVBuffer`s.
        unsafe { CVBufferPropagateAttachments(ptr::from_ref(self), ptr::from_ref(destination)) };
    }

    /// Returns `true` if attachment `key` is present (`CVBufferHasAttachment`).
    #[inline]
    pub fn has_attachment(&self, key: &CFString) -> bool {
        // SAFETY: `self` and `key` are valid.
        unsafe { CVBufferHasAttachment(ptr::from_ref(self), ptr::from_ref(key)) != 0 }
    }
}

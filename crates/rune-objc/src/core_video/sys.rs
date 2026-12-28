//! Raw `CoreVideo` opaque types, reference aliases, constants, and foreign
//! declarations.

#![allow(non_upper_case_globals)]

use core::ffi::{c_double, c_int, c_void};
use core::ops::Deref;
use core::ptr;
#[cfg(target_os = "macos")]
use core::ptr::NonNull;

#[cfg(target_os = "macos")]
use crate::cf::CFIndex;
use crate::cf::{Boolean, CFAllocatorRef, CFDictionaryRef, CFStringRef, CFTypeID, CFTypeRef};
#[cfg(feature = "core-graphics")]
use crate::core_graphics::CGColorSpaceRef;
#[cfg(feature = "io-surface")]
use crate::io_surface::IOSurfaceRef;
#[cfg(feature = "metal")]
use crate::metal::{MTLDevice, MTLPixelFormat, MTLTexture};
use crate::runtime::{CGRect, CGSize};

#[cfg(target_os = "macos")]
use super::types::CVTimeStamp;
use super::types::{
    CVAttachmentMode, CVOptionFlags, CVPixelBufferLockFlags, CVReturn, CVTime, OSType,
};

define_cf_type! {
    /// Opaque `CVBuffer` CoreFoundation-bridged base object (`__CVBuffer`).
    pub struct CVBuffer;
}
define_cf_type! {
    /// Opaque `CVImageBuffer` CoreFoundation-bridged object (subtype of [`CVBuffer`]).
    pub struct CVImageBuffer;
}
define_cf_type! {
    /// Opaque `CVPixelBuffer` CoreFoundation-bridged object (subtype of [`CVImageBuffer`]).
    pub struct CVPixelBuffer;
}
#[cfg(feature = "metal")]
define_cf_type! {
    /// Opaque `CVMetalTexture` CoreFoundation-bridged object (subtype of
    /// [`CVImageBuffer`]; requires `metal`).
    pub struct CVMetalTexture;
}

impl CVImageBuffer {
    /// Upcasts this `CVImageBuffer` reference to its base [`CVBuffer`].
    #[inline]
    pub fn as_buffer(&self) -> &CVBuffer {
        // SAFETY: Every `CVImageBuffer` is a `CVBuffer` (`CVImageBufferRef` is a
        // subtype of `CVBufferRef`), and both are align-1 ZST `#[repr(C)]` wrappers.
        unsafe { &*ptr::from_ref(self).cast::<CVBuffer>() }
    }
}

impl Deref for CVImageBuffer {
    type Target = CVBuffer;

    #[inline]
    fn deref(&self) -> &CVBuffer {
        self.as_buffer()
    }
}

impl CVPixelBuffer {
    /// Upcasts this `CVPixelBuffer` reference to its base [`CVImageBuffer`].
    #[inline]
    pub fn as_image_buffer(&self) -> &CVImageBuffer {
        // SAFETY: Every `CVPixelBuffer` is a `CVImageBuffer`, and both are
        // align-1 ZST `#[repr(C)]` wrappers.
        unsafe { &*ptr::from_ref(self).cast::<CVImageBuffer>() }
    }

    /// Upcasts this `CVPixelBuffer` reference to its base [`CVBuffer`].
    #[inline]
    pub fn as_buffer(&self) -> &CVBuffer {
        self.as_image_buffer().as_buffer()
    }
}

impl Deref for CVPixelBuffer {
    type Target = CVImageBuffer;

    #[inline]
    fn deref(&self) -> &CVImageBuffer {
        self.as_image_buffer()
    }
}

#[cfg(feature = "metal")]
impl CVMetalTexture {
    /// Upcasts this `CVMetalTexture` reference to its base [`CVImageBuffer`].
    #[inline]
    pub fn as_image_buffer(&self) -> &CVImageBuffer {
        // SAFETY: Every `CVMetalTexture` is a `CVImageBuffer`, and both are
        // align-1 ZST `#[repr(C)]` wrappers.
        unsafe { &*ptr::from_ref(self).cast::<CVImageBuffer>() }
    }

    /// Upcasts this `CVMetalTexture` reference to its base [`CVBuffer`].
    #[inline]
    pub fn as_buffer(&self) -> &CVBuffer {
        self.as_image_buffer().as_buffer()
    }
}

#[cfg(feature = "metal")]
impl Deref for CVMetalTexture {
    type Target = CVImageBuffer;

    #[inline]
    fn deref(&self) -> &CVImageBuffer {
        self.as_image_buffer()
    }
}

/// Raw `CVBufferRef`.
pub type CVBufferRef = *const CVBuffer;
/// Raw `CVImageBufferRef`.
pub type CVImageBufferRef = *const CVImageBuffer;
/// Raw `CVPixelBufferRef`.
pub type CVPixelBufferRef = *const CVPixelBuffer;
/// Raw `CVMetalTextureRef` (requires `metal`).
#[cfg(feature = "metal")]
pub type CVMetalTextureRef = *const CVMetalTexture;

#[cfg(feature = "metal")]
define_cf_type! {
    /// Opaque `CVMetalTextureCache` CoreFoundation-bridged object (requires `metal`).
    pub struct CVMetalTextureCache;
}

/// Raw `CVMetalTextureCacheRef` (requires `metal`).
#[cfg(feature = "metal")]
pub type CVMetalTextureCacheRef = *const CVMetalTextureCache;

#[cfg(target_os = "macos")]
define_cf_type! {
    /// Opaque `CVDisplayLink` CoreFoundation-bridged object (macOS only).
    pub struct CVDisplayLink;
}

/// Raw `CVDisplayLinkRef` (macOS only).
#[cfg(target_os = "macos")]
pub type CVDisplayLinkRef = *const CVDisplayLink;

/// Callback invoked by `CVDisplayLink` on its background display thread (macOS only).
#[cfg(target_os = "macos")]
pub type CVDisplayLinkOutputCallback = Option<
    unsafe extern "C-unwind" fn(
        NonNull<CVDisplayLink>,
        NonNull<CVTimeStamp>,
        NonNull<CVTimeStamp>,
        CVOptionFlags,
        NonNull<CVOptionFlags>,
        *mut c_void,
    ) -> CVReturn,
>;

/// Release callback passed to [`CVPixelBufferCreateWithBytes`].
pub type CVPixelBufferReleaseBytesCallback =
    Option<unsafe extern "C-unwind" fn(*mut c_void, *const c_void)>;

/// Release callback passed to [`CVPixelBufferCreateWithPlanarBytes`].
pub type CVPixelBufferReleasePlanarBytesCallback = Option<
    unsafe extern "C-unwind" fn(*mut c_void, *const c_void, usize, usize, *mut *const c_void),
>;

#[link(name = "CoreVideo", kind = "framework")]
unsafe extern "C" {
    pub static kCVZeroTime: CVTime;
    pub static kCVIndefiniteTime: CVTime;

    pub static kCVBufferPropagatedAttachmentsKey: CFStringRef;
    pub static kCVBufferNonPropagatedAttachmentsKey: CFStringRef;

    pub static kCVImageBufferCGColorSpaceKey: CFStringRef;
    pub static kCVImageBufferICCProfileKey: CFStringRef;
    pub static kCVImageBufferYCbCrMatrixKey: CFStringRef;
    pub static kCVImageBufferYCbCrMatrix_ITU_R_709_2: CFStringRef;
    pub static kCVImageBufferYCbCrMatrix_ITU_R_601_4: CFStringRef;
    pub static kCVImageBufferYCbCrMatrix_SMPTE_240M_1995: CFStringRef;
    pub static kCVImageBufferYCbCrMatrix_ITU_R_2020: CFStringRef;

    pub static kCVImageBufferColorPrimariesKey: CFStringRef;
    pub static kCVImageBufferColorPrimaries_ITU_R_709_2: CFStringRef;
    pub static kCVImageBufferColorPrimaries_EBU_3213: CFStringRef;
    pub static kCVImageBufferColorPrimaries_SMPTE_C: CFStringRef;
    pub static kCVImageBufferColorPrimaries_DCI_P3: CFStringRef;
    pub static kCVImageBufferColorPrimaries_P3_D65: CFStringRef;
    pub static kCVImageBufferColorPrimaries_ITU_R_2020: CFStringRef;

    pub static kCVImageBufferTransferFunctionKey: CFStringRef;
    pub static kCVImageBufferTransferFunction_ITU_R_709_2: CFStringRef;
    pub static kCVImageBufferTransferFunction_SMPTE_240M_1995: CFStringRef;
    pub static kCVImageBufferTransferFunction_UseGamma: CFStringRef;
    pub static kCVImageBufferTransferFunction_EBU_3213: CFStringRef;
    pub static kCVImageBufferTransferFunction_SMPTE_C: CFStringRef;
    pub static kCVImageBufferTransferFunction_sRGB: CFStringRef;
    pub static kCVImageBufferTransferFunction_ITU_R_2020: CFStringRef;
    pub static kCVImageBufferTransferFunction_SMPTE_ST_2084_PQ: CFStringRef;
    pub static kCVImageBufferTransferFunction_ITU_R_2100_HLG: CFStringRef;
    pub static kCVImageBufferTransferFunction_Linear: CFStringRef;

    pub static kCVImageBufferMasteringDisplayColorVolumeKey: CFStringRef;
    pub static kCVImageBufferContentLightLevelInfoKey: CFStringRef;
    pub static kCVImageBufferAlphaChannelModeKey: CFStringRef;
    pub static kCVImageBufferAlphaChannelMode_StraightAlpha: CFStringRef;
    pub static kCVImageBufferAlphaChannelMode_PremultipliedAlpha: CFStringRef;

    pub static kCVPixelBufferPixelFormatTypeKey: CFStringRef;
    pub static kCVPixelBufferMemoryAllocatorKey: CFStringRef;
    pub static kCVPixelBufferWidthKey: CFStringRef;
    pub static kCVPixelBufferHeightKey: CFStringRef;
    pub static kCVPixelBufferBytesPerRowAlignmentKey: CFStringRef;
    pub static kCVPixelBufferCGBitmapContextCompatibilityKey: CFStringRef;
    pub static kCVPixelBufferCGImageCompatibilityKey: CFStringRef;
    pub static kCVPixelBufferPlaneAlignmentKey: CFStringRef;
    pub static kCVPixelBufferIOSurfacePropertiesKey: CFStringRef;
    pub static kCVPixelBufferMetalCompatibilityKey: CFStringRef;
    pub static kCVPixelBufferIOSurfaceCoreAnimationCompatibilityKey: CFStringRef;

    #[cfg(feature = "metal")]
    pub static kCVMetalTextureUsage: CFStringRef;
    #[cfg(feature = "metal")]
    pub static kCVMetalTextureStorageMode: CFStringRef;
    #[cfg(feature = "metal")]
    pub static kCVMetalTextureCacheMaximumTextureAgeKey: CFStringRef;
}

#[link(name = "CoreVideo", kind = "framework")]
unsafe extern "C-unwind" {
    pub fn CVGetCurrentHostTime() -> u64;
    pub fn CVGetHostClockFrequency() -> c_double;
    pub fn CVGetHostClockMinimumTimeDelta() -> u32;

    pub fn CVBufferSetAttachment(
        buffer: CVBufferRef,
        key: CFStringRef,
        value: CFTypeRef,
        attachment_mode: CVAttachmentMode,
    );
    pub fn CVBufferRemoveAttachment(buffer: CVBufferRef, key: CFStringRef);
    pub fn CVBufferRemoveAllAttachments(buffer: CVBufferRef);
    pub fn CVBufferSetAttachments(
        buffer: CVBufferRef,
        the_attachments: CFDictionaryRef,
        attachment_mode: CVAttachmentMode,
    );
    pub fn CVBufferPropagateAttachments(
        source_buffer: CVBufferRef,
        destination_buffer: CVBufferRef,
    );
    pub fn CVBufferCopyAttachments(
        buffer: CVBufferRef,
        attachment_mode: CVAttachmentMode,
    ) -> CFDictionaryRef;
    pub fn CVBufferCopyAttachment(
        buffer: CVBufferRef,
        key: CFStringRef,
        attachment_mode: *mut CVAttachmentMode,
    ) -> CFTypeRef;
    pub fn CVBufferHasAttachment(buffer: CVBufferRef, key: CFStringRef) -> Boolean;

    pub fn CVYCbCrMatrixGetIntegerCodePointForString(y_cb_cr_matrix_string: CFStringRef) -> c_int;
    pub fn CVColorPrimariesGetIntegerCodePointForString(
        color_primaries_string: CFStringRef,
    ) -> c_int;
    pub fn CVTransferFunctionGetIntegerCodePointForString(
        transfer_function_string: CFStringRef,
    ) -> c_int;
    pub fn CVImageBufferGetEncodedSize(image_buffer: CVImageBufferRef) -> CGSize;
    pub fn CVImageBufferGetDisplaySize(image_buffer: CVImageBufferRef) -> CGSize;
    pub fn CVImageBufferGetCleanRect(image_buffer: CVImageBufferRef) -> CGRect;
    #[cfg(feature = "core-graphics")]
    pub fn CVImageBufferGetColorSpace(image_buffer: CVImageBufferRef) -> CGColorSpaceRef;
    #[cfg(feature = "core-graphics")]
    pub fn CVImageBufferCreateColorSpaceFromAttachments(
        attachments: CFDictionaryRef,
    ) -> CGColorSpaceRef;

    pub fn CVPixelBufferGetTypeID() -> CFTypeID;
    pub fn CVPixelBufferCreate(
        allocator: CFAllocatorRef,
        width: usize,
        height: usize,
        pixel_format_type: OSType,
        pixel_buffer_attributes: CFDictionaryRef,
        pixel_buffer_out: *mut CVPixelBufferRef,
    ) -> CVReturn;
    pub fn CVPixelBufferCreateWithBytes(
        allocator: CFAllocatorRef,
        width: usize,
        height: usize,
        pixel_format_type: OSType,
        base_address: *mut c_void,
        bytes_per_row: usize,
        release_callback: CVPixelBufferReleaseBytesCallback,
        release_ref_con: *mut c_void,
        pixel_buffer_attributes: CFDictionaryRef,
        pixel_buffer_out: *mut CVPixelBufferRef,
    ) -> CVReturn;
    pub fn CVPixelBufferCreateWithPlanarBytes(
        allocator: CFAllocatorRef,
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
        pixel_buffer_attributes: CFDictionaryRef,
        pixel_buffer_out: *mut CVPixelBufferRef,
    ) -> CVReturn;
    pub fn CVPixelBufferLockBaseAddress(
        pixel_buffer: CVPixelBufferRef,
        lock_flags: CVPixelBufferLockFlags,
    ) -> CVReturn;
    pub fn CVPixelBufferUnlockBaseAddress(
        pixel_buffer: CVPixelBufferRef,
        unlock_flags: CVPixelBufferLockFlags,
    ) -> CVReturn;
    pub fn CVPixelBufferGetWidth(pixel_buffer: CVPixelBufferRef) -> usize;
    pub fn CVPixelBufferGetHeight(pixel_buffer: CVPixelBufferRef) -> usize;
    pub fn CVPixelBufferGetPixelFormatType(pixel_buffer: CVPixelBufferRef) -> OSType;
    pub fn CVPixelBufferGetBaseAddress(pixel_buffer: CVPixelBufferRef) -> *mut c_void;
    pub fn CVPixelBufferGetBytesPerRow(pixel_buffer: CVPixelBufferRef) -> usize;
    pub fn CVPixelBufferGetDataSize(pixel_buffer: CVPixelBufferRef) -> usize;
    pub fn CVPixelBufferIsPlanar(pixel_buffer: CVPixelBufferRef) -> Boolean;
    pub fn CVPixelBufferGetPlaneCount(pixel_buffer: CVPixelBufferRef) -> usize;
    pub fn CVPixelBufferGetWidthOfPlane(
        pixel_buffer: CVPixelBufferRef,
        plane_index: usize,
    ) -> usize;
    pub fn CVPixelBufferGetHeightOfPlane(
        pixel_buffer: CVPixelBufferRef,
        plane_index: usize,
    ) -> usize;
    pub fn CVPixelBufferGetBaseAddressOfPlane(
        pixel_buffer: CVPixelBufferRef,
        plane_index: usize,
    ) -> *mut c_void;
    pub fn CVPixelBufferGetBytesPerRowOfPlane(
        pixel_buffer: CVPixelBufferRef,
        plane_index: usize,
    ) -> usize;
    pub fn CVPixelBufferGetExtendedPixels(
        pixel_buffer: CVPixelBufferRef,
        extra_columns_on_left: *mut usize,
        extra_columns_on_right: *mut usize,
        extra_rows_on_top: *mut usize,
        extra_rows_on_bottom: *mut usize,
    );

    #[cfg(feature = "io-surface")]
    pub fn CVPixelBufferGetIOSurface(pixel_buffer: CVPixelBufferRef) -> IOSurfaceRef;
    #[cfg(feature = "io-surface")]
    pub fn CVPixelBufferCreateWithIOSurface(
        allocator: CFAllocatorRef,
        surface: IOSurfaceRef,
        pixel_buffer_attributes: CFDictionaryRef,
        pixel_buffer_out: *mut CVPixelBufferRef,
    ) -> CVReturn;

    #[cfg(feature = "metal")]
    pub fn CVMetalTextureGetTypeID() -> CFTypeID;
    #[cfg(feature = "metal")]
    pub fn CVMetalTextureGetTexture(image: CVMetalTextureRef) -> *mut MTLTexture;
    #[cfg(feature = "metal")]
    pub fn CVMetalTextureIsFlipped(image: CVMetalTextureRef) -> Boolean;
    #[cfg(feature = "metal")]
    pub fn CVMetalTextureCacheGetTypeID() -> CFTypeID;
    #[cfg(feature = "metal")]
    pub fn CVMetalTextureCacheCreate(
        allocator: CFAllocatorRef,
        cache_attributes: CFDictionaryRef,
        metal_device: *const MTLDevice,
        texture_attributes: CFDictionaryRef,
        cache_out: *mut CVMetalTextureCacheRef,
    ) -> CVReturn;
    #[cfg(feature = "metal")]
    pub fn CVMetalTextureCacheCreateTextureFromImage(
        allocator: CFAllocatorRef,
        texture_cache: CVMetalTextureCacheRef,
        source_image: CVImageBufferRef,
        texture_attributes: CFDictionaryRef,
        pixel_format: MTLPixelFormat,
        width: usize,
        height: usize,
        plane_index: usize,
        texture_out: *mut CVMetalTextureRef,
    ) -> CVReturn;
    #[cfg(feature = "metal")]
    pub fn CVMetalTextureCacheFlush(texture_cache: CVMetalTextureCacheRef, options: CVOptionFlags);

    #[cfg(target_os = "macos")]
    pub fn CVDisplayLinkGetTypeID() -> CFTypeID;
    #[cfg(target_os = "macos")]
    pub fn CVDisplayLinkCreateWithCGDisplays(
        display_array: *const u32,
        count: CFIndex,
        display_link_out: *mut CVDisplayLinkRef,
    ) -> CVReturn;
    #[cfg(target_os = "macos")]
    pub fn CVDisplayLinkCreateWithCGDisplay(
        display_id: u32,
        display_link_out: *mut CVDisplayLinkRef,
    ) -> CVReturn;
    #[cfg(target_os = "macos")]
    pub fn CVDisplayLinkCreateWithActiveCGDisplays(
        display_link_out: *mut CVDisplayLinkRef,
    ) -> CVReturn;
    #[cfg(target_os = "macos")]
    pub fn CVDisplayLinkSetCurrentCGDisplay(
        display_link: CVDisplayLinkRef,
        display_id: u32,
    ) -> CVReturn;
    #[cfg(target_os = "macos")]
    pub fn CVDisplayLinkGetCurrentCGDisplay(display_link: CVDisplayLinkRef) -> u32;
    #[cfg(target_os = "macos")]
    pub fn CVDisplayLinkSetOutputCallback(
        display_link: CVDisplayLinkRef,
        callback: CVDisplayLinkOutputCallback,
        user_info: *mut c_void,
    ) -> CVReturn;
    #[cfg(target_os = "macos")]
    pub fn CVDisplayLinkStart(display_link: CVDisplayLinkRef) -> CVReturn;
    #[cfg(target_os = "macos")]
    pub fn CVDisplayLinkStop(display_link: CVDisplayLinkRef) -> CVReturn;
    #[cfg(target_os = "macos")]
    pub fn CVDisplayLinkGetNominalOutputVideoRefreshPeriod(
        display_link: CVDisplayLinkRef,
    ) -> CVTime;
    #[cfg(target_os = "macos")]
    pub fn CVDisplayLinkGetOutputVideoLatency(display_link: CVDisplayLinkRef) -> CVTime;
    #[cfg(target_os = "macos")]
    pub fn CVDisplayLinkGetActualOutputVideoRefreshPeriod(
        display_link: CVDisplayLinkRef,
    ) -> c_double;
    #[cfg(target_os = "macos")]
    pub fn CVDisplayLinkIsRunning(display_link: CVDisplayLinkRef) -> Boolean;
    #[cfg(target_os = "macos")]
    pub fn CVDisplayLinkGetCurrentTime(
        display_link: CVDisplayLinkRef,
        out_time: *mut CVTimeStamp,
    ) -> CVReturn;
    #[cfg(target_os = "macos")]
    pub fn CVDisplayLinkTranslateTime(
        display_link: CVDisplayLinkRef,
        in_time: *const CVTimeStamp,
        out_time: *mut CVTimeStamp,
    ) -> CVReturn;
}

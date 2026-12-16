//! Ergonomic [`CfRef`] wrappers over [`CMFormatDescription`],
//! [`CMSampleBuffer`], and [`CMBlockBuffer`].

use core::ffi::c_void;
use core::ptr;

use crate::cf::{
    CFArray, CFDictionary, CFGetTypeID, CFString, CFType, CFTypeID, CFTypeRef, CfRef,
    kCFAllocatorDefault,
};
#[cfg(feature = "core-video")]
use crate::core_video::{CVImageBuffer, CVPixelBuffer};
use crate::macros::opt_ptr;

use super::sys::{
    CMBlockBuffer, CMBlockBufferCopyDataBytes, CMBlockBufferGetDataLength, CMBlockBufferGetTypeID,
    CMFormatDescription, CMFormatDescriptionCreate, CMFormatDescriptionGetExtension,
    CMFormatDescriptionGetExtensions, CMFormatDescriptionGetMediaSubType,
    CMFormatDescriptionGetMediaType, CMFormatDescriptionGetTypeID, CMSampleBuffer,
    CMSampleBufferDataIsReady, CMSampleBufferGetDataBuffer, CMSampleBufferGetDecodeTimeStamp,
    CMSampleBufferGetDuration, CMSampleBufferGetFormatDescription, CMSampleBufferGetNumSamples,
    CMSampleBufferGetPresentationTimeStamp, CMSampleBufferGetSampleAttachmentsArray,
    CMSampleBufferGetTypeID, CMSampleBufferIsValid, CMVideoFormatDescriptionGetDimensions,
};
#[cfg(feature = "core-video")]
use super::sys::{
    CMSampleBufferCreateReadyWithImageBuffer, CMSampleBufferGetImageBuffer,
    CMVideoFormatDescriptionCreateForImageBuffer,
};
use super::types::{
    CMItemCount, CMMediaType, CMTime, CMVideoDimensions, FourCharCode, OSStatus,
    kCMBlockBufferBadOffsetParameterErr, kCMBlockBufferNoErr,
    kCMFormatDescriptionError_AllocationFailed, kCMMediaType_Video,
};
#[cfg(feature = "core-video")]
use super::types::{CMSampleTimingInfo, kCMSampleBufferError_AllocationFailed};

impl CMFormatDescription {
    /// Returns the CoreFoundation runtime type ID for `CMFormatDescription`.
    #[inline]
    pub fn cf_type_id() -> CFTypeID {
        // SAFETY: Always safe to call.
        unsafe { CMFormatDescriptionGetTypeID() }
    }

    /// Checks `CFGetTypeID(raw)` and, if it matches `CMFormatDescription`,
    /// retains and returns it under the Get Rule.
    ///
    /// # Safety
    ///
    /// If non-null, `raw` must be a valid CoreFoundation (or toll-free bridged
    /// Objective-C) object pointer.
    #[inline]
    pub unsafe fn retain_if_type(raw: CFTypeRef) -> Option<CfRef<Self>> {
        if raw.is_null() {
            return None;
        }
        // SAFETY: Caller guarantees `raw` is a valid non-null CF object.
        if unsafe { CFGetTypeID(raw) } != Self::cf_type_id() {
            return None;
        }
        // SAFETY: `raw` is non-null and its runtime type ID matched `CMFormatDescription`.
        unsafe { CfRef::from_get_rule(raw.cast::<Self>()) }
    }

    /// Creates a `CMFormatDescription` (`CMFormatDescriptionCreate`).
    ///
    /// # Safety
    ///
    /// If `extensions` is `Some`, its keys must be `CFString` instances and its
    /// values must be property-list CoreFoundation objects matching CoreMedia's
    /// `kCMFormatDescriptionExtension_*` contracts.
    #[inline]
    pub unsafe fn create(
        media_type: CMMediaType,
        media_sub_type: FourCharCode,
        extensions: Option<&CFDictionary>,
    ) -> Result<CfRef<Self>, OSStatus> {
        let mut raw = ptr::null();
        // SAFETY: `raw` is a valid out-pointer; caller validates `extensions`.
        let status = unsafe {
            CMFormatDescriptionCreate(
                kCFAllocatorDefault,
                media_type,
                media_sub_type,
                opt_ptr(extensions),
                &raw mut raw,
            )
        };
        if status != 0 {
            return Err(status);
        }
        // SAFETY: `CMFormatDescriptionCreate` succeeded, transferring `+1` ownership.
        unsafe { CfRef::from_create_rule(raw) }.ok_or(kCMFormatDescriptionError_AllocationFailed)
    }

    /// Creates a video `CMFormatDescription` describing `image_buffer`
    /// (`CMVideoFormatDescriptionCreateForImageBuffer`; requires `core-video`).
    #[cfg(feature = "core-video")]
    #[inline]
    pub fn create_for_image_buffer(image_buffer: &CVImageBuffer) -> Result<CfRef<Self>, OSStatus> {
        let mut raw = ptr::null();
        // SAFETY: `image_buffer` is a valid `CVImageBuffer` and `raw` is a valid out-pointer.
        let status = unsafe {
            CMVideoFormatDescriptionCreateForImageBuffer(
                kCFAllocatorDefault,
                ptr::from_ref(image_buffer),
                &raw mut raw,
            )
        };
        if status != 0 {
            return Err(status);
        }
        // SAFETY: Succeeded, transferring `+1` ownership per the Create Rule.
        unsafe { CfRef::from_create_rule(raw) }.ok_or(kCMFormatDescriptionError_AllocationFailed)
    }

    /// Returns the media type (`CMFormatDescriptionGetMediaType`).
    #[inline]
    pub fn media_type(&self) -> CMMediaType {
        // SAFETY: `self` is a valid `CMFormatDescription`.
        unsafe { CMFormatDescriptionGetMediaType(ptr::from_ref(self)) }
    }

    /// Returns the media subtype / codec four-character code
    /// (`CMFormatDescriptionGetMediaSubType`).
    #[inline]
    pub fn media_sub_type(&self) -> FourCharCode {
        // SAFETY: `self` is a valid `CMFormatDescription`.
        unsafe { CMFormatDescriptionGetMediaSubType(ptr::from_ref(self)) }
    }

    /// Returns the retained immutable dictionary of format-description
    /// extensions, if any (`CMFormatDescriptionGetExtensions`).
    #[inline]
    pub fn extensions(&self) -> Option<CfRef<CFDictionary>> {
        // SAFETY: `self` is a valid `CMFormatDescription`.
        let raw = unsafe { CMFormatDescriptionGetExtensions(ptr::from_ref(self)) };
        // SAFETY: `raw` follows the Get Rule and is retained here.
        unsafe { CfRef::from_get_rule(raw) }
    }

    /// Returns the retained extension value for `key`, if present
    /// (`CMFormatDescriptionGetExtension`).
    #[inline]
    pub fn extension(&self, key: &CFString) -> Option<CfRef<CFType>> {
        // SAFETY: `self` is a valid `CMFormatDescription` and `key` is a valid `CFString`.
        let raw =
            unsafe { CMFormatDescriptionGetExtension(ptr::from_ref(self), ptr::from_ref(key)) };
        // SAFETY: `raw` follows the Get Rule and is retained here.
        unsafe { CfRef::from_get_rule(raw.cast::<CFType>()) }
    }

    /// Returns the encoded video dimensions if `self.media_type() == kCMMediaType_Video`,
    /// or `None` for non-video format descriptions (`CMVideoFormatDescriptionGetDimensions`).
    #[inline]
    pub fn video_dimensions(&self) -> Option<CMVideoDimensions> {
        if self.media_type() != kCMMediaType_Video {
            return None;
        }
        // SAFETY: `self` is a valid video `CMFormatDescription`.
        Some(unsafe { CMVideoFormatDescriptionGetDimensions(ptr::from_ref(self)) })
    }
}

impl CMSampleBuffer {
    /// Returns the CoreFoundation runtime type ID for `CMSampleBuffer`.
    #[inline]
    pub fn cf_type_id() -> CFTypeID {
        // SAFETY: Always safe to call.
        unsafe { CMSampleBufferGetTypeID() }
    }

    /// Checks `CFGetTypeID(raw)` and, if it matches `CMSampleBuffer`, retains
    /// and returns it under the Get Rule.
    ///
    /// # Safety
    ///
    /// If non-null, `raw` must be a valid CoreFoundation (or toll-free bridged
    /// Objective-C) object pointer.
    #[inline]
    pub unsafe fn retain_if_type(raw: CFTypeRef) -> Option<CfRef<Self>> {
        if raw.is_null() {
            return None;
        }
        // SAFETY: Caller guarantees `raw` is a valid non-null CF object.
        if unsafe { CFGetTypeID(raw) } != Self::cf_type_id() {
            return None;
        }
        // SAFETY: `raw` is non-null and its runtime type ID matched `CMSampleBuffer`.
        unsafe { CfRef::from_get_rule(raw.cast::<Self>()) }
    }

    /// Creates a ready `CMSampleBuffer` wrapping `image_buffer`
    /// (`CMSampleBufferCreateReadyWithImageBuffer`; requires `core-video`).
    ///
    /// # Safety
    ///
    /// `format_description` must be a video `CMFormatDescription` compatible
    /// with `image_buffer` (for example from
    /// [`CMFormatDescription::create_for_image_buffer`]).
    #[cfg(feature = "core-video")]
    #[inline]
    pub unsafe fn create_ready_with_image_buffer(
        image_buffer: &CVImageBuffer,
        format_description: &CMFormatDescription,
        sample_timing: &CMSampleTimingInfo,
    ) -> Result<CfRef<Self>, OSStatus> {
        let mut raw = ptr::null();
        // SAFETY: All inputs are valid references; caller ensures `format_description`
        // matches `image_buffer`.
        let status = unsafe {
            CMSampleBufferCreateReadyWithImageBuffer(
                kCFAllocatorDefault,
                ptr::from_ref(image_buffer),
                ptr::from_ref(format_description),
                ptr::from_ref(sample_timing),
                &raw mut raw,
            )
        };
        if status != 0 {
            return Err(status);
        }
        // SAFETY: Succeeded, transferring `+1` ownership per the Create Rule.
        unsafe { CfRef::from_create_rule(raw) }.ok_or(kCMSampleBufferError_AllocationFailed)
    }

    /// Returns `true` if the sample buffer has not been invalidated
    /// (`CMSampleBufferIsValid`).
    #[inline]
    pub fn is_valid(&self) -> bool {
        // SAFETY: `self` is a valid `CMSampleBuffer`.
        unsafe { CMSampleBufferIsValid(ptr::from_ref(self)) != 0 }
    }

    /// Returns `true` if the sample buffer's data is ready for access
    /// (`CMSampleBufferDataIsReady`).
    #[inline]
    pub fn data_is_ready(&self) -> bool {
        // SAFETY: `self` is a valid `CMSampleBuffer`.
        unsafe { CMSampleBufferDataIsReady(ptr::from_ref(self)) != 0 }
    }

    /// Returns the number of media samples in this buffer (`0` for marker-only
    /// buffers; `CMSampleBufferGetNumSamples`).
    #[inline]
    pub fn num_samples(&self) -> CMItemCount {
        // SAFETY: `self` is a valid `CMSampleBuffer`.
        unsafe { CMSampleBufferGetNumSamples(ptr::from_ref(self)) }
    }

    /// Returns the presentation timestamp of the earliest sample
    /// (`CMSampleBufferGetPresentationTimeStamp`).
    #[inline]
    pub fn presentation_time_stamp(&self) -> CMTime {
        // SAFETY: `self` is a valid `CMSampleBuffer`.
        unsafe { CMSampleBufferGetPresentationTimeStamp(ptr::from_ref(self)) }
    }

    /// Returns the total duration of the samples in this buffer
    /// (`CMSampleBufferGetDuration`).
    #[inline]
    pub fn duration(&self) -> CMTime {
        // SAFETY: `self` is a valid `CMSampleBuffer`.
        unsafe { CMSampleBufferGetDuration(ptr::from_ref(self)) }
    }

    /// Returns the decode timestamp of the first sample
    /// (`CMSampleBufferGetDecodeTimeStamp`).
    #[inline]
    pub fn decode_time_stamp(&self) -> CMTime {
        // SAFETY: `self` is a valid `CMSampleBuffer`.
        unsafe { CMSampleBufferGetDecodeTimeStamp(ptr::from_ref(self)) }
    }

    /// Returns the retained [`CMFormatDescription`] for the buffer's samples,
    /// if present (`CMSampleBufferGetFormatDescription`).
    #[inline]
    pub fn format_description(&self) -> Option<CfRef<CMFormatDescription>> {
        // SAFETY: `self` is a valid `CMSampleBuffer`.
        let raw = unsafe { CMSampleBufferGetFormatDescription(ptr::from_ref(self)) };
        // SAFETY: `raw` follows the Get Rule and is retained here.
        unsafe { CfRef::from_get_rule(raw) }
    }

    /// Returns the retained [`CMBlockBuffer`] of media data, if this sample
    /// buffer contains a block buffer (`CMSampleBufferGetDataBuffer`).
    #[inline]
    pub fn data_buffer(&self) -> Option<CfRef<CMBlockBuffer>> {
        // SAFETY: `self` is a valid `CMSampleBuffer`.
        let raw = unsafe { CMSampleBufferGetDataBuffer(ptr::from_ref(self)) };
        // SAFETY: `raw` follows the Get Rule and is retained here.
        unsafe { CfRef::from_get_rule(raw) }
    }

    /// Returns the retained [`CVImageBuffer`] of media data, if this sample
    /// buffer contains an image buffer (`CMSampleBufferGetImageBuffer`;
    /// requires `core-video`).
    ///
    /// `CMSampleBufferGetImageBuffer` follows the Get Rule and returns a valid,
    /// retainable `CVImageBufferRef`. Retains it via [`CfRef::from_get_rule`]
    /// so the returned handle may safely outlive `self`.
    #[cfg(feature = "core-video")]
    #[inline]
    pub fn image_buffer(&self) -> Option<CfRef<CVImageBuffer>> {
        // SAFETY: `self` is a valid `CMSampleBuffer`.
        let raw = unsafe { CMSampleBufferGetImageBuffer(ptr::from_ref(self)) };
        // SAFETY: `raw` follows the Get Rule and is a retainable `CVImageBufferRef`.
        unsafe { CfRef::from_get_rule(raw) }
    }

    /// Returns the retained [`CVPixelBuffer`] if this sample buffer contains an
    /// image buffer whose `CFTypeID` matches [`CVPixelBuffer::cf_type_id`]
    /// (requires `core-video`).
    #[cfg(feature = "core-video")]
    #[inline]
    pub fn pixel_buffer(&self) -> Option<CfRef<CVPixelBuffer>> {
        let image = self.image_buffer()?;
        if image.type_id() != CVPixelBuffer::cf_type_id() {
            return None;
        }
        // SAFETY: Verified above that `image`'s runtime `CFTypeID` is `CVPixelBuffer`.
        Some(unsafe { image.cast::<CVPixelBuffer>() })
    }

    /// Returns the retained `CFArray` of per-sample attachment dictionaries,
    /// creating it when `create_if_necessary` is `true`
    /// (`CMSampleBufferGetSampleAttachmentsArray`).
    #[inline]
    pub fn sample_attachments_array(&self, create_if_necessary: bool) -> Option<CfRef<CFArray>> {
        // SAFETY: `self` is a valid `CMSampleBuffer`.
        let raw = unsafe {
            CMSampleBufferGetSampleAttachmentsArray(
                ptr::from_ref(self),
                u8::from(create_if_necessary),
            )
        };
        // SAFETY: `raw` follows the Get Rule and is retained here.
        unsafe { CfRef::from_get_rule(raw) }
    }
}

impl CMBlockBuffer {
    /// Returns the CoreFoundation runtime type ID for `CMBlockBuffer`.
    #[inline]
    pub fn cf_type_id() -> CFTypeID {
        // SAFETY: Always safe to call.
        unsafe { CMBlockBufferGetTypeID() }
    }

    /// Checks `CFGetTypeID(raw)` and, if it matches `CMBlockBuffer`, retains
    /// and returns it under the Get Rule.
    ///
    /// # Safety
    ///
    /// If non-null, `raw` must be a valid CoreFoundation (or toll-free bridged
    /// Objective-C) object pointer.
    #[inline]
    pub unsafe fn retain_if_type(raw: CFTypeRef) -> Option<CfRef<Self>> {
        if raw.is_null() {
            return None;
        }
        // SAFETY: Caller guarantees `raw` is a valid non-null CF object.
        if unsafe { CFGetTypeID(raw) } != Self::cf_type_id() {
            return None;
        }
        // SAFETY: `raw` is non-null and its runtime type ID matched `CMBlockBuffer`.
        unsafe { CfRef::from_get_rule(raw.cast::<Self>()) }
    }

    /// Returns the total reachable byte length (`CMBlockBufferGetDataLength`).
    #[inline]
    pub fn data_length(&self) -> usize {
        // SAFETY: `self` is a valid `CMBlockBuffer`.
        unsafe { CMBlockBufferGetDataLength(ptr::from_ref(self)) }
    }

    /// Returns `true` if this block buffer contains zero bytes.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.data_length() == 0
    }

    /// Copies `dst.len()` bytes starting at `offset` into `dst`
    /// (`CMBlockBufferCopyDataBytes`).
    #[inline]
    pub fn copy_data_bytes(&self, offset: usize, dst: &mut [u8]) -> Result<(), OSStatus> {
        if dst.is_empty() {
            return if offset <= self.data_length() {
                Ok(())
            } else {
                Err(kCMBlockBufferBadOffsetParameterErr)
            };
        }
        // SAFETY: `self` is a valid `CMBlockBuffer`, `dst` is valid for
        // `dst.len()` writable bytes, and `CMBlockBufferCopyDataBytes` bounds-
        // checks `offset` and `data_length` before writing.
        let status = unsafe {
            CMBlockBufferCopyDataBytes(
                ptr::from_ref(self),
                offset,
                dst.len(),
                dst.as_mut_ptr().cast::<c_void>(),
            )
        };
        if status == kCMBlockBufferNoErr {
            Ok(())
        } else {
            Err(status)
        }
    }
}

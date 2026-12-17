//! Raw `CoreMedia` opaque types, reference aliases, constants, and foreign
//! declarations.

#![allow(non_upper_case_globals)]

use core::ffi::{c_char, c_void};

use crate::cf::{
    Boolean, CFAllocatorRef, CFArrayRef, CFDictionaryRef, CFStringRef, CFTypeID, CFTypeRef,
};
#[cfg(feature = "core-video")]
use crate::core_video::CVImageBufferRef;

use super::types::{
    CMItemCount, CMMediaType, CMSampleTimingInfo, CMTime, CMTimeEpoch, CMTimeRange,
    CMTimeRoundingMethod, CMTimeScale, CMTimeValue, CMVideoDimensions, FourCharCode, OSStatus,
};

define_cf_type! {
    /// Opaque `CMFormatDescription` CoreFoundation-bridged object.
    pub struct CMFormatDescription;
}
define_cf_type! {
    /// Opaque `CMSampleBuffer` CoreFoundation-bridged object.
    pub struct CMSampleBuffer;
}
define_cf_type! {
    /// Opaque `CMBlockBuffer` CoreFoundation-bridged object.
    pub struct CMBlockBuffer;
}

/// Raw `CMFormatDescriptionRef`.
pub type CMFormatDescriptionRef = *const CMFormatDescription;
/// Raw `CMSampleBufferRef`.
pub type CMSampleBufferRef = *const CMSampleBuffer;
/// Raw `CMBlockBufferRef`.
pub type CMBlockBufferRef = *const CMBlockBuffer;

#[link(name = "CoreMedia", kind = "framework")]
unsafe extern "C" {
    pub static kCMTimeInvalid: CMTime;
    pub static kCMTimeIndefinite: CMTime;
    pub static kCMTimePositiveInfinity: CMTime;
    pub static kCMTimeNegativeInfinity: CMTime;
    pub static kCMTimeZero: CMTime;

    pub static kCMTimeRangeZero: CMTimeRange;
    pub static kCMTimeRangeInvalid: CMTimeRange;

    pub static kCMTimingInfoInvalid: CMSampleTimingInfo;

    pub static kCMFormatDescriptionExtension_ColorPrimaries: CFStringRef;
    pub static kCMFormatDescriptionColorPrimaries_ITU_R_709_2: CFStringRef;
    pub static kCMFormatDescriptionColorPrimaries_EBU_3213: CFStringRef;
    pub static kCMFormatDescriptionColorPrimaries_SMPTE_C: CFStringRef;
    pub static kCMFormatDescriptionColorPrimaries_DCI_P3: CFStringRef;
    pub static kCMFormatDescriptionColorPrimaries_P3_D65: CFStringRef;
    pub static kCMFormatDescriptionColorPrimaries_ITU_R_2020: CFStringRef;

    pub static kCMFormatDescriptionExtension_TransferFunction: CFStringRef;
    pub static kCMFormatDescriptionTransferFunction_ITU_R_709_2: CFStringRef;
    pub static kCMFormatDescriptionTransferFunction_ITU_R_2020: CFStringRef;
    pub static kCMFormatDescriptionTransferFunction_SMPTE_ST_2084_PQ: CFStringRef;
    pub static kCMFormatDescriptionTransferFunction_ITU_R_2100_HLG: CFStringRef;
    pub static kCMFormatDescriptionTransferFunction_Linear: CFStringRef;
    pub static kCMFormatDescriptionTransferFunction_sRGB: CFStringRef;

    pub static kCMFormatDescriptionExtension_YCbCrMatrix: CFStringRef;
    pub static kCMFormatDescriptionYCbCrMatrix_ITU_R_709_2: CFStringRef;
    pub static kCMFormatDescriptionYCbCrMatrix_ITU_R_601_4: CFStringRef;
    pub static kCMFormatDescriptionYCbCrMatrix_ITU_R_2020: CFStringRef;

    pub static kCMFormatDescriptionExtension_FullRangeVideo: CFStringRef;
    pub static kCMFormatDescriptionExtension_ICCProfile: CFStringRef;
}

#[link(name = "CoreMedia", kind = "framework")]
unsafe extern "C-unwind" {
    pub fn CMTimeMake(value: CMTimeValue, timescale: CMTimeScale) -> CMTime;
    pub fn CMTimeMakeWithEpoch(
        value: CMTimeValue,
        timescale: CMTimeScale,
        epoch: CMTimeEpoch,
    ) -> CMTime;
    pub fn CMTimeMakeWithSeconds(seconds: f64, preferred_timescale: i32) -> CMTime;
    pub fn CMTimeGetSeconds(time: CMTime) -> f64;
    pub fn CMTimeCompare(time1: CMTime, time2: CMTime) -> i32;
    pub fn CMTimeConvertScale(
        time: CMTime,
        new_timescale: i32,
        method: CMTimeRoundingMethod,
    ) -> CMTime;

    pub fn CMTimeRangeMake(start: CMTime, duration: CMTime) -> CMTimeRange;
    pub fn CMTimeRangeFromTimeToTime(start: CMTime, end: CMTime) -> CMTimeRange;
    pub fn CMTimeRangeGetEnd(range: CMTimeRange) -> CMTime;
    pub fn CMTimeRangeEqual(range1: CMTimeRange, range2: CMTimeRange) -> Boolean;
    pub fn CMTimeRangeContainsTime(range: CMTimeRange, time: CMTime) -> Boolean;

    pub fn CMFormatDescriptionGetTypeID() -> CFTypeID;
    pub fn CMFormatDescriptionCreate(
        allocator: CFAllocatorRef,
        media_type: CMMediaType,
        media_sub_type: FourCharCode,
        extensions: CFDictionaryRef,
        format_description_out: *mut CMFormatDescriptionRef,
    ) -> OSStatus;
    pub fn CMFormatDescriptionGetMediaType(desc: CMFormatDescriptionRef) -> CMMediaType;
    pub fn CMFormatDescriptionGetMediaSubType(desc: CMFormatDescriptionRef) -> FourCharCode;
    pub fn CMFormatDescriptionGetExtensions(desc: CMFormatDescriptionRef) -> CFDictionaryRef;
    pub fn CMFormatDescriptionGetExtension(
        desc: CMFormatDescriptionRef,
        extension_key: CFStringRef,
    ) -> CFTypeRef;
    #[cfg(feature = "core-video")]
    pub fn CMVideoFormatDescriptionCreateForImageBuffer(
        allocator: CFAllocatorRef,
        image_buffer: CVImageBufferRef,
        format_description_out: *mut CMFormatDescriptionRef,
    ) -> OSStatus;
    pub fn CMVideoFormatDescriptionGetDimensions(
        video_desc: CMFormatDescriptionRef,
    ) -> CMVideoDimensions;

    pub fn CMSampleBufferGetTypeID() -> CFTypeID;
    #[cfg(feature = "core-video")]
    pub fn CMSampleBufferCreateReadyWithImageBuffer(
        allocator: CFAllocatorRef,
        image_buffer: CVImageBufferRef,
        format_description: CMFormatDescriptionRef,
        sample_timing: *const CMSampleTimingInfo,
        sample_buffer_out: *mut CMSampleBufferRef,
    ) -> OSStatus;
    pub fn CMSampleBufferIsValid(sbuf: CMSampleBufferRef) -> Boolean;
    pub fn CMSampleBufferDataIsReady(sbuf: CMSampleBufferRef) -> Boolean;
    pub fn CMSampleBufferGetNumSamples(sbuf: CMSampleBufferRef) -> CMItemCount;
    pub fn CMSampleBufferGetDuration(sbuf: CMSampleBufferRef) -> CMTime;
    pub fn CMSampleBufferGetPresentationTimeStamp(sbuf: CMSampleBufferRef) -> CMTime;
    pub fn CMSampleBufferGetDecodeTimeStamp(sbuf: CMSampleBufferRef) -> CMTime;
    pub fn CMSampleBufferGetFormatDescription(sbuf: CMSampleBufferRef) -> CMFormatDescriptionRef;
    pub fn CMSampleBufferGetDataBuffer(sbuf: CMSampleBufferRef) -> CMBlockBufferRef;
    #[cfg(feature = "core-video")]
    pub fn CMSampleBufferGetImageBuffer(sbuf: CMSampleBufferRef) -> CVImageBufferRef;
    pub fn CMSampleBufferGetSampleAttachmentsArray(
        sbuf: CMSampleBufferRef,
        create_if_necessary: Boolean,
    ) -> CFArrayRef;

    pub fn CMBlockBufferGetTypeID() -> CFTypeID;
    pub fn CMBlockBufferGetDataLength(the_buffer: CMBlockBufferRef) -> usize;
    pub fn CMBlockBufferCopyDataBytes(
        the_source_buffer: CMBlockBufferRef,
        offset_to_data: usize,
        data_length: usize,
        destination: *mut c_void,
    ) -> OSStatus;
    pub fn CMBlockBufferGetDataPointer(
        the_buffer: CMBlockBufferRef,
        offset: usize,
        length_at_offset_out: *mut usize,
        total_length_out: *mut usize,
        data_pointer_out: *mut *mut c_char,
    ) -> OSStatus;
}

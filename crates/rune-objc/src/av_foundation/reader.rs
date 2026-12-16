//! Objective-C wrappers for [`AVAssetReader`], [`AVAssetReaderOutput`], and
//! [`AVAssetReaderTrackOutput`].

#[cfg(feature = "foundation")]
use core::ptr;

#[cfg(feature = "core-media")]
use crate::cf::CfRef;
use crate::cf::NSString;
#[cfg(feature = "foundation")]
use crate::class;
#[cfg(feature = "core-media")]
use crate::core_media::{CMSampleBuffer, CMSampleBufferRef, CMTimeRange};
#[cfg(feature = "foundation")]
use crate::foundation::{FoundationResult, NSArray, NSDictionary, NSError};
#[cfg(feature = "foundation")]
use crate::macros::opt_ptr;
use crate::msg_send;
use crate::retained::Retained;
use crate::runtime::{AnyObject, BOOL, from_objc_bool, objc_bool};

#[cfg(feature = "foundation")]
use super::sys::finish_retained_err;
use super::sys::{
    AVAsset, AVAssetReader, AVAssetReaderOutput, AVAssetReaderTrackOutput, AVAssetTrack,
};
use super::types::AVAssetReaderStatus;

impl AVAssetReader {
    /// Creates an `AVAssetReader` for `asset`
    /// (`-[AVAssetReader initWithAsset:error:]`; requires `foundation`).
    #[cfg(feature = "foundation")]
    #[inline]
    pub fn with_asset(asset: &AVAsset) -> FoundationResult<Retained<Self>> {
        let cls = class!(AVAssetReader);
        let mut err: *mut NSError = ptr::null_mut();
        // SAFETY: `alloc` + `initWithAsset:error:` returns a `+1` instance or
        // null (releasing the shell on null) with an autoreleased `NSError *`.
        let raw: *mut Self = unsafe {
            let alloc: *mut AnyObject = msg_send![cls, alloc];
            msg_send![alloc, initWithAsset: asset.as_ptr(), error: &raw mut err]
        };
        // SAFETY: `raw` is `+1` retained per the `init` method family when non-null;
        // `err` is `+0` autoreleased when `raw` is null.
        unsafe { finish_retained_err(raw, err) }
    }

    /// Returns the retained [`AVAsset`] being read (`-[AVAssetReader asset]`).
    #[inline]
    pub fn asset(&self) -> Retained<AVAsset> {
        // SAFETY: `self` is a valid `AVAssetReader`.
        let raw: *mut AVAsset = unsafe { msg_send![self.as_objc_ptr(), asset] };
        // SAFETY: Retains the returned asset.
        unsafe { Retained::retain_raw(raw) }.expect("AVAssetReader.asset returned NULL")
    }

    /// Returns the current reader status (`-[AVAssetReader status]`).
    #[inline]
    pub fn status(&self) -> AVAssetReaderStatus {
        // SAFETY: `self` is a valid `AVAssetReader`.
        unsafe { msg_send![self.as_objc_ptr(), status] }
    }

    /// Returns the failure error when `status() == AVAssetReaderStatus::Failed`
    /// (`-[AVAssetReader error]`; requires `foundation`).
    #[cfg(feature = "foundation")]
    #[inline]
    pub fn error(&self) -> Option<Retained<NSError>> {
        // SAFETY: `self` is a valid `AVAssetReader`.
        let raw: *mut NSError = unsafe { msg_send![self.as_objc_ptr(), error] };
        // SAFETY: Retains `raw` if non-null.
        unsafe { Retained::retain_raw(raw) }
    }

    /// Returns the configured read time range (`-[AVAssetReader timeRange]`;
    /// requires `core-media`).
    #[cfg(feature = "core-media")]
    #[inline]
    pub fn time_range(&self) -> CMTimeRange {
        // SAFETY: `self` is a valid `AVAssetReader`.
        unsafe { msg_send![self.as_objc_ptr(), timeRange] }
    }

    /// Restricts reading to `time_range` (`-[AVAssetReader setTimeRange:]`;
    /// requires `core-media`).
    ///
    /// # Safety
    ///
    /// Must be called before [`Self::start_reading`] (while
    /// `self.status() == AVAssetReaderStatus::Unknown`); otherwise AVFoundation
    /// throws an Objective-C exception.
    #[cfg(feature = "core-media")]
    #[inline]
    pub unsafe fn set_time_range(&self, time_range: CMTimeRange) {
        // SAFETY: `self` is valid; caller guarantees reading has not started.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setTimeRange: time_range];
        }
    }

    /// Returns the `NSArray` of attached [`AVAssetReaderOutput`]s
    /// (`-[AVAssetReader outputs]`; requires `foundation`).
    #[cfg(feature = "foundation")]
    #[inline]
    pub fn outputs(&self) -> Retained<NSArray> {
        // SAFETY: `self` is a valid `AVAssetReader`.
        let raw: *mut NSArray = unsafe { msg_send![self.as_objc_ptr(), outputs] };
        // SAFETY: Retains the returned array.
        unsafe { Retained::retain_raw(raw) }.expect("AVAssetReader.outputs returned NULL")
    }

    /// Returns `true` if `output` can be attached to this reader.
    #[inline]
    pub fn can_add_output(&self, output: &AVAssetReaderOutput) -> bool {
        // SAFETY: `self` and `output` are valid.
        let ok: BOOL = unsafe { msg_send![self.as_objc_ptr(), canAddOutput: output.as_ptr()] };
        from_objc_bool(ok)
    }

    /// Attaches `output` to this reader (`-[AVAssetReader addOutput:]`).
    ///
    /// # Safety
    ///
    /// `self.can_add_output(output)` must be `true`, `output` must not already
    /// be attached to a reader, and reading must not have started; otherwise
    /// AVFoundation throws an Objective-C exception.
    #[inline]
    pub unsafe fn add_output(&self, output: &AVAssetReaderOutput) {
        // SAFETY: Forwarded from caller.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), addOutput: output.as_ptr()];
        }
    }

    /// Begins reading samples from attached outputs (`-[AVAssetReader startReading]`).
    ///
    /// # Safety
    ///
    /// Must only be called while `self.status() == AVAssetReaderStatus::Unknown`;
    /// otherwise AVFoundation throws an Objective-C exception.
    #[inline]
    pub unsafe fn start_reading(&self) -> bool {
        // SAFETY: `self` is valid; caller guarantees reading has not started.
        let ok: BOOL = unsafe { msg_send![self.as_objc_ptr(), startReading] };
        from_objc_bool(ok)
    }

    /// Cancels reading and stops background read-ahead (`-[AVAssetReader cancelReading]`).
    ///
    /// Must not be called concurrently with
    /// [`AVAssetReaderOutput::copy_next_sample_buffer`].
    #[inline]
    pub fn cancel_reading(&self) {
        // SAFETY: `self` is a valid `AVAssetReader`.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), cancelReading];
        }
    }
}

impl AVAssetReaderOutput {
    /// Returns the retained media-type string of samples vended by this output.
    #[inline]
    pub fn media_type(&self) -> NSString {
        // SAFETY: `self` is a valid `AVAssetReaderOutput`.
        let raw: *const AnyObject = unsafe { msg_send![self.as_objc_ptr(), mediaType] };
        // SAFETY: Retains the toll-free bridged `NSString *`.
        unsafe { NSString::retain_ptr(raw) }.expect("AVAssetReaderOutput.mediaType returned NULL")
    }

    /// Returns whether vended sample buffers are always copied before delivery.
    #[inline]
    pub fn always_copies_sample_data(&self) -> bool {
        // SAFETY: `self` is a valid `AVAssetReaderOutput`.
        let ok: BOOL = unsafe { msg_send![self.as_objc_ptr(), alwaysCopiesSampleData] };
        from_objc_bool(ok)
    }

    /// Sets whether vended sample buffers are copied before delivery.
    ///
    /// # Safety
    ///
    /// Must be called before the attached `AVAssetReader` starts reading;
    /// otherwise AVFoundation throws an Objective-C exception. When set to
    /// `false`, callers must not mutate vended sample buffer data in place.
    #[inline]
    pub unsafe fn set_always_copies_sample_data(&self, always_copies: bool) {
        // SAFETY: Forwarded from caller.
        unsafe {
            let (): () = msg_send![
                self.as_objc_ptr(),
                setAlwaysCopiesSampleData: objc_bool(always_copies)
            ];
        }
    }

    /// Synchronously copies the next [`CMSampleBuffer`]
    /// (`-[AVAssetReaderOutput copyNextSampleBuffer]`; requires `core-media`).
    ///
    /// Returns `None` at end-of-stream, cancellation, or failure (inspect
    /// `reader.status()` / `reader.error()`). The returned buffer is adopted at
    /// `+1` per the Create/Copy Rule.
    ///
    /// # Safety
    ///
    /// This output must be attached to an `AVAssetReader` on which
    /// `start_reading` has been called, and must not be called concurrently
    /// with `cancel_reading`.
    #[cfg(feature = "core-media")]
    #[inline]
    pub unsafe fn copy_next_sample_buffer(&self) -> Option<CfRef<CMSampleBuffer>> {
        // SAFETY: Forwarded from caller; returns `+1` `CMSampleBufferRef` or null.
        let raw: CMSampleBufferRef = unsafe { msg_send![self.as_objc_ptr(), copyNextSampleBuffer] };
        // SAFETY: `raw` is `+1` retained per the `copy` method family when non-null.
        unsafe { CfRef::from_create_rule(raw) }
    }
}

impl AVAssetReaderTrackOutput {
    /// Creates a track output reading from `track` with optional uncompressed
    /// `output_settings`
    /// (`-[AVAssetReaderTrackOutput initWithTrack:outputSettings:]`; requires
    /// `foundation`).
    ///
    /// # Safety
    ///
    /// If `output_settings` is `Some`, its keys must be `NSString` instances
    /// and its values must satisfy AVFoundation's uncompressed audio/video
    /// output settings contracts (otherwise AVFoundation throws an exception).
    #[cfg(feature = "foundation")]
    #[inline]
    pub unsafe fn with_track_output_settings(
        track: &AVAssetTrack,
        output_settings: Option<&NSDictionary>,
    ) -> Retained<Self> {
        let cls = class!(AVAssetReaderTrackOutput);
        // SAFETY: `alloc` + `initWithTrack:outputSettings:` returns a `+1` instance;
        // caller guarantees `output_settings` validity.
        let raw: *mut Self = unsafe {
            let alloc: *mut AnyObject = msg_send![cls, alloc];
            msg_send![
                alloc,
                initWithTrack: track.as_ptr(),
                outputSettings: opt_ptr(output_settings)
            ]
        };
        // SAFETY: `raw` is `+1` retained per the `init` method family.
        unsafe { Retained::from_retained(raw) }
            .expect("AVAssetReaderTrackOutput.initWithTrack:outputSettings: failed")
    }

    /// Returns the retained [`AVAssetTrack`] read by this output.
    #[inline]
    pub fn track(&self) -> Retained<AVAssetTrack> {
        // SAFETY: `self` is a valid `AVAssetReaderTrackOutput`.
        let raw: *mut AVAssetTrack = unsafe { msg_send![self.as_objc_ptr(), track] };
        // SAFETY: Retains the returned track.
        unsafe { Retained::retain_raw(raw) }.expect("AVAssetReaderTrackOutput.track returned NULL")
    }

    /// Returns the retained output-settings dictionary, if set (requires `foundation`).
    #[cfg(feature = "foundation")]
    #[inline]
    pub fn output_settings(&self) -> Option<Retained<NSDictionary>> {
        // SAFETY: `self` is a valid `AVAssetReaderTrackOutput`.
        let raw: *mut NSDictionary = unsafe { msg_send![self.as_objc_ptr(), outputSettings] };
        // SAFETY: Retains `raw` if non-null.
        unsafe { Retained::retain_raw(raw) }
    }
}

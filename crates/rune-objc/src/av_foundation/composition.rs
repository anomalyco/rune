//! Objective-C wrappers for [`AVMutableComposition`] and [`AVMutableCompositionTrack`].

#[cfg(all(feature = "core-media", feature = "foundation"))]
use core::ptr;

#[cfg(feature = "core-media")]
use crate::cf::NSString;
#[cfg(feature = "core-media")]
use crate::core_media::CMPersistentTrackID;
#[cfg(all(feature = "core-media", feature = "foundation"))]
use crate::core_media::{CMTime, CMTimeRange};
#[cfg(all(feature = "core-media", feature = "foundation"))]
use crate::foundation::{FoundationResult, NSError};
use crate::retained::Retained;
#[cfg(all(feature = "core-media", feature = "foundation"))]
use crate::runtime::BOOL;
use crate::runtime::CGAffineTransform;
use crate::{class, msg_send};

#[cfg(all(feature = "core-media", feature = "foundation"))]
use super::sys::{AVAssetTrack, finish_bool_err};
use super::sys::{AVMutableComposition, AVMutableCompositionTrack};

impl AVMutableComposition {
    /// Creates an empty mutable composition (`+[AVMutableComposition composition]`).
    #[inline]
    pub fn new() -> Option<Retained<Self>> {
        // SAFETY: `+[AVMutableComposition composition]` returns a `+0` autoreleased instance (or nil).
        let raw: *mut Self = unsafe { msg_send![class!(AVMutableComposition), composition] };
        // SAFETY: Retains the returned autoreleased object if non-null.
        unsafe { Retained::retain_raw(raw) }
    }

    /// Adds an empty mutable track of `media_type`
    /// (`-[AVMutableComposition addMutableTrackWithMediaType:preferredTrackID:]`; requires
    /// `core-media`). Pass `0` (`kCMPersistentTrackID_Invalid`) to let AVFoundation assign an ID.
    #[cfg(feature = "core-media")]
    #[inline]
    pub fn add_mutable_track_with_media_type(
        &self,
        media_type: &NSString,
        preferred_track_id: CMPersistentTrackID,
    ) -> Option<Retained<AVMutableCompositionTrack>> {
        // SAFETY: `self` and `media_type` are valid; returns a `+0` autoreleased track (or nil).
        let raw: *mut AVMutableCompositionTrack = unsafe {
            msg_send![
                self.as_objc_ptr(),
                addMutableTrackWithMediaType: media_type.as_objc_ptr(),
                preferredTrackID: preferred_track_id
            ]
        };
        // SAFETY: Retains the returned autoreleased object if non-null.
        unsafe { Retained::retain_raw(raw) }
    }
}

impl AVMutableCompositionTrack {
    /// Inserts `time_range` of `track` into this composition track starting at `at_time`
    /// (`-[AVMutableCompositionTrack insertTimeRange:ofTrack:atTime:error:]`; requires
    /// `core-media` and `foundation`).
    #[cfg(all(feature = "core-media", feature = "foundation"))]
    #[inline]
    pub fn insert_time_range(
        &self,
        time_range: CMTimeRange,
        track: &AVAssetTrack,
        at_time: CMTime,
    ) -> FoundationResult<()> {
        let mut err: *mut NSError = ptr::null_mut();
        // SAFETY: `self` and `track` are valid, `time_range` and `at_time` are plain `CMTime*`
        // values, and `err` receives null or an autoreleased `NSError *` on `NO`.
        let ok: BOOL = unsafe {
            msg_send![
                self.as_objc_ptr(),
                insertTimeRange: time_range,
                ofTrack: track.as_objc_ptr(),
                atTime: at_time,
                error: &mut err
            ]
        };
        // SAFETY: `err` is null or a valid autoreleased `NSError *` when `ok` is `NO`.
        unsafe { finish_bool_err(ok, err) }
    }

    /// Sets the track's display transform (`-[AVMutableCompositionTrack setPreferredTransform:]`).
    #[inline]
    pub fn set_preferred_transform(&self, transform: CGAffineTransform) {
        // SAFETY: `self` is a valid `AVMutableCompositionTrack`.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setPreferredTransform: transform];
        }
    }
}

//! Objective-C wrappers for [`AVAsset`], [`AVURLAsset`], [`AVAssetTrack`], and
//! [`AVAssetImageGenerator`].

#[cfg(all(
    feature = "core-graphics",
    feature = "core-media",
    feature = "foundation"
))]
use core::ptr;

#[cfg(all(
    feature = "core-graphics",
    feature = "core-media",
    feature = "foundation"
))]
use crate::cf::CfRef;
use crate::cf::NSString;
#[cfg(all(
    feature = "core-graphics",
    feature = "core-media",
    feature = "foundation"
))]
use crate::core_graphics::{CGImage, CGImageRef};
#[cfg(feature = "core-media")]
use crate::core_media::{CMPersistentTrackID, CMTime, CMTimeMapping, CMTimeRange};
#[cfg(all(
    feature = "core-graphics",
    feature = "core-media",
    feature = "foundation"
))]
use crate::foundation::{FoundationResult, NSError};
#[cfg(feature = "foundation")]
use crate::foundation::{NSArray, NSDictionary, NSURL};
#[cfg(feature = "foundation")]
use crate::macros::opt_ptr;
use crate::retained::Retained;
use crate::runtime::{AnyObject, BOOL, CGAffineTransform, CGSize, from_objc_bool, objc_bool};
use crate::{class, msg_send};

#[cfg(all(
    feature = "core-graphics",
    feature = "core-media",
    feature = "foundation"
))]
use super::sys::finish_cf_create_err;
use super::sys::{
    AVAsset, AVAssetImageGenerator, AVAssetResourceLoader, AVAssetTrack, AVAssetTrackSegment,
    AVURLAsset,
};
use super::types::AVAssetReferenceRestrictions;

impl AVAsset {
    /// Returns the asset's duration (`-[AVAsset duration]`; requires `core-media`).
    ///
    /// May block synchronously on a background thread until container metadata loads.
    #[cfg(feature = "core-media")]
    #[inline]
    pub fn duration(&self) -> CMTime {
        // SAFETY: `self` is a valid `AVAsset`.
        unsafe { msg_send![self.as_objc_ptr(), duration] }
    }

    /// Returns an `NSArray` of [`AVAssetTrack`]s matching `media_type`
    /// (`-[AVAsset tracksWithMediaType:]`; requires `foundation`).
    ///
    /// May block synchronously on a background thread until tracks load.
    #[cfg(feature = "foundation")]
    #[inline]
    pub fn tracks_with_media_type(&self, media_type: &NSString) -> Retained<NSArray> {
        // SAFETY: `self` and `media_type` are valid; returns a `+0` autoreleased `NSArray`.
        let raw: *mut NSArray =
            unsafe { msg_send![self.as_objc_ptr(), tracksWithMediaType: media_type.as_objc_ptr()] };
        // SAFETY: Retains the returned array.
        unsafe { Retained::retain_raw(raw) }.expect("AVAsset.tracksWithMediaType: returned NULL")
    }

    /// Returns `true` if the asset is playable (`-[AVAsset isPlayable]`).
    #[inline]
    pub fn is_playable(&self) -> bool {
        // SAFETY: `self` is a valid `AVAsset`.
        let ok: BOOL = unsafe { msg_send![self.as_objc_ptr(), isPlayable] };
        from_objc_bool(ok)
    }

    /// Returns the active external-reference restrictions
    /// (`-[AVAsset referenceRestrictions]`).
    #[inline]
    pub fn reference_restrictions(&self) -> AVAssetReferenceRestrictions {
        // SAFETY: `self` is a valid `AVAsset`.
        unsafe { msg_send![self.as_objc_ptr(), referenceRestrictions] }
    }

    /// Cancels loading of all asynchronously requested metadata keys
    /// (`-[AVAsset cancelLoading]`).
    #[inline]
    pub fn cancel_loading(&self) {
        // SAFETY: `self` is a valid `AVAsset`.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), cancelLoading];
        }
    }
}

impl AVURLAsset {
    /// Creates an `AVURLAsset` for `url` with optional `options`
    /// (`-[AVURLAsset initWithURL:options:]`; requires `foundation`).
    ///
    /// # Safety
    ///
    /// If `options` is `Some`, its keys must be `NSString` instances and its
    /// values must match AVFoundation's `AVURLAsset*Key` value types.
    #[cfg(feature = "foundation")]
    #[inline]
    pub unsafe fn with_url_options(url: &NSURL, options: Option<&NSDictionary>) -> Retained<Self> {
        let cls = class!(AVURLAsset);
        // SAFETY: `alloc` + `initWithURL:options:` returns a `+1` instance;
        // caller guarantees `options` matches `AVURLAsset` key/value types.
        let raw: *mut Self = unsafe {
            let alloc: *mut AnyObject = msg_send![cls, alloc];
            msg_send![alloc, initWithURL: url.as_ptr(), options: opt_ptr(options)]
        };
        // SAFETY: `raw` is `+1` retained per the `init` method family.
        unsafe { Retained::from_retained(raw) }.expect("AVURLAsset.initWithURL:options: failed")
    }

    /// Returns the URL with which this asset was initialized
    /// (`-[AVURLAsset URL]`; requires `foundation`).
    #[cfg(feature = "foundation")]
    #[inline]
    pub fn url(&self) -> Retained<NSURL> {
        // SAFETY: `self` is a valid `AVURLAsset`.
        let raw: *mut NSURL = unsafe { msg_send![self.as_objc_ptr(), URL] };
        // SAFETY: Retains the returned `NSURL`.
        unsafe { Retained::retain_raw(raw) }.expect("AVURLAsset.URL returned NULL")
    }

    /// Returns the retained [`AVAssetResourceLoader`] associated with this asset
    /// (`-[AVURLAsset resourceLoader]`).
    #[inline]
    pub fn resource_loader(&self) -> Retained<AVAssetResourceLoader> {
        // SAFETY: `self` is a valid `AVURLAsset`.
        let raw: *mut AVAssetResourceLoader =
            unsafe { msg_send![self.as_objc_ptr(), resourceLoader] };
        // SAFETY: Retains the returned resource loader.
        unsafe { Retained::retain_raw(raw) }.expect("AVURLAsset.resourceLoader returned NULL")
    }
}

impl AVAssetTrack {
    /// Returns the persistent track identifier (`-[AVAssetTrack trackID]`;
    /// requires `core-media`).
    #[cfg(feature = "core-media")]
    #[inline]
    pub fn track_id(&self) -> CMPersistentTrackID {
        // SAFETY: `self` is a valid `AVAssetTrack`.
        unsafe { msg_send![self.as_objc_ptr(), trackID] }
    }

    /// Returns the retained media-type string (e.g. `AVMediaTypeVideo`).
    #[inline]
    pub fn media_type(&self) -> NSString {
        // SAFETY: `self` is a valid `AVAssetTrack`.
        let raw: *const AnyObject = unsafe { msg_send![self.as_objc_ptr(), mediaType] };
        // SAFETY: Retains the toll-free bridged `NSString *`.
        unsafe { NSString::retain_ptr(raw) }.expect("AVAssetTrack.mediaType returned NULL")
    }

    /// Returns the `NSArray` of `CMFormatDescription` objects describing this
    /// track (`-[AVAssetTrack formatDescriptions]`; requires `foundation`).
    #[cfg(feature = "foundation")]
    #[inline]
    pub fn format_descriptions(&self) -> Retained<NSArray> {
        // SAFETY: `self` is a valid `AVAssetTrack`.
        let raw: *mut NSArray = unsafe { msg_send![self.as_objc_ptr(), formatDescriptions] };
        // SAFETY: Retains the returned array.
        unsafe { Retained::retain_raw(raw) }.expect("AVAssetTrack.formatDescriptions returned NULL")
    }

    /// Returns `true` if this track is playable in the current environment.
    #[inline]
    pub fn is_playable(&self) -> bool {
        // SAFETY: `self` is a valid `AVAssetTrack`.
        let ok: BOOL = unsafe { msg_send![self.as_objc_ptr(), isPlayable] };
        from_objc_bool(ok)
    }

    /// Returns `true` if this track carries `characteristic`
    /// (`-[AVAssetTrack hasMediaCharacteristic:]`).
    #[inline]
    pub fn has_media_characteristic(&self, characteristic: &NSString) -> bool {
        // SAFETY: `self` is a valid `AVAssetTrack` and `characteristic` is a live `NSString`.
        let ok: BOOL = unsafe {
            msg_send![self.as_objc_ptr(), hasMediaCharacteristic: characteristic.as_objc_ptr()]
        };
        from_objc_bool(ok)
    }

    /// Returns the track's time range (`-[AVAssetTrack timeRange]`;
    /// requires `core-media`).
    #[cfg(feature = "core-media")]
    #[inline]
    pub fn time_range(&self) -> CMTimeRange {
        // SAFETY: `self` is a valid `AVAssetTrack`.
        unsafe { msg_send![self.as_objc_ptr(), timeRange] }
    }

    /// Returns the `NSArray` of [`AVAssetTrackSegment`]s presenting this track
    /// (`-[AVAssetTrack segments]`; requires `foundation`), or `None` if `nil`.
    #[cfg(feature = "foundation")]
    #[inline]
    pub fn segments(&self) -> Option<Retained<NSArray>> {
        // SAFETY: `self` is a valid `AVAssetTrack`; returns a `+0` autoreleased `NSArray`.
        let raw: *mut NSArray = unsafe { msg_send![self.as_objc_ptr(), segments] };
        // SAFETY: Retains the returned array when non-null.
        unsafe { Retained::retain_raw(raw) }
    }

    /// Returns the encoded visual dimensions (`-[AVAssetTrack naturalSize]`).
    #[inline]
    pub fn natural_size(&self) -> CGSize {
        // SAFETY: `self` is a valid `AVAssetTrack`.
        unsafe { msg_send![self.as_objc_ptr(), naturalSize] }
    }

    /// Returns the container's display transform (`-[AVAssetTrack preferredTransform]`).
    #[inline]
    pub fn preferred_transform(&self) -> CGAffineTransform {
        // SAFETY: `self` is a valid `AVAssetTrack`.
        unsafe { msg_send![self.as_objc_ptr(), preferredTransform] }
    }

    /// Returns the nominal frame rate in frames per second (`-[AVAssetTrack nominalFrameRate]`).
    #[inline]
    pub fn nominal_frame_rate(&self) -> f32 {
        // SAFETY: `self` is a valid `AVAssetTrack`.
        unsafe { msg_send![self.as_objc_ptr(), nominalFrameRate] }
    }

    /// Returns the minimum frame duration (`-[AVAssetTrack minFrameDuration]`;
    /// requires `core-media`).
    #[cfg(feature = "core-media")]
    #[inline]
    pub fn min_frame_duration(&self) -> CMTime {
        // SAFETY: `self` is a valid `AVAssetTrack`.
        unsafe { msg_send![self.as_objc_ptr(), minFrameDuration] }
    }
}

impl AVAssetTrackSegment {
    /// Returns `true` if this segment represents an empty edit
    /// (`-[AVAssetTrackSegment isEmpty]`).
    #[inline]
    pub fn is_empty(&self) -> bool {
        // SAFETY: `self` is a valid `AVAssetTrackSegment`.
        let ok: BOOL = unsafe { msg_send![self.as_objc_ptr(), isEmpty] };
        from_objc_bool(ok)
    }

    /// Returns the source-to-target time mapping
    /// (`-[AVAssetTrackSegment timeMapping]`; requires `core-media`).
    #[cfg(feature = "core-media")]
    #[inline]
    pub fn time_mapping(&self) -> CMTimeMapping {
        // SAFETY: `self` is a valid `AVAssetTrackSegment`.
        unsafe { msg_send![self.as_objc_ptr(), timeMapping] }
    }
}

impl AVAssetImageGenerator {
    /// Creates an image generator for `asset` (`-[AVAssetImageGenerator initWithAsset:]`).
    #[inline]
    pub fn with_asset(asset: &AVAsset) -> Retained<Self> {
        let cls = class!(AVAssetImageGenerator);
        // SAFETY: `alloc` + `initWithAsset:` returns a `+1` instance.
        let raw: *mut Self = unsafe {
            let alloc: *mut AnyObject = msg_send![cls, alloc];
            msg_send![alloc, initWithAsset: asset.as_ptr()]
        };
        // SAFETY: `raw` is `+1` retained per the `init` method family.
        unsafe { Retained::from_retained(raw) }
            .expect("AVAssetImageGenerator.initWithAsset: failed")
    }

    /// Returns whether generated images apply the track's `preferredTransform`.
    #[inline]
    pub fn applies_preferred_track_transform(&self) -> bool {
        // SAFETY: `self` is a valid `AVAssetImageGenerator`.
        let ok: BOOL = unsafe { msg_send![self.as_objc_ptr(), appliesPreferredTrackTransform] };
        from_objc_bool(ok)
    }

    /// Sets whether generated images apply the track's `preferredTransform`.
    #[inline]
    pub fn set_applies_preferred_track_transform(&self, applies: bool) {
        // SAFETY: `self` is a valid `AVAssetImageGenerator`.
        unsafe {
            let (): () = msg_send![
                self.as_objc_ptr(),
                setAppliesPreferredTrackTransform: objc_bool(applies)
            ];
        }
    }

    /// Returns the maximum output dimensions (zero means unconstrained).
    #[inline]
    pub fn maximum_size(&self) -> CGSize {
        // SAFETY: `self` is a valid `AVAssetImageGenerator`.
        unsafe { msg_send![self.as_objc_ptr(), maximumSize] }
    }

    /// Sets the maximum output dimensions (`CGSize::default()` clears the cap).
    #[inline]
    pub fn set_maximum_size(&self, size: CGSize) {
        // SAFETY: `self` is a valid `AVAssetImageGenerator`.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setMaximumSize: size];
        }
    }

    /// Returns the tolerance before the requested timestamp (requires `core-media`).
    #[cfg(feature = "core-media")]
    #[inline]
    pub fn requested_time_tolerance_before(&self) -> CMTime {
        // SAFETY: `self` is a valid `AVAssetImageGenerator`.
        unsafe { msg_send![self.as_objc_ptr(), requestedTimeToleranceBefore] }
    }

    /// Sets the tolerance before the requested timestamp (requires `core-media`).
    #[cfg(feature = "core-media")]
    #[inline]
    pub fn set_requested_time_tolerance_before(&self, tolerance: CMTime) {
        // SAFETY: `self` is a valid `AVAssetImageGenerator`.
        unsafe {
            let (): () = msg_send![
                self.as_objc_ptr(),
                setRequestedTimeToleranceBefore: tolerance
            ];
        }
    }

    /// Returns the tolerance after the requested timestamp (requires `core-media`).
    #[cfg(feature = "core-media")]
    #[inline]
    pub fn requested_time_tolerance_after(&self) -> CMTime {
        // SAFETY: `self` is a valid `AVAssetImageGenerator`.
        unsafe { msg_send![self.as_objc_ptr(), requestedTimeToleranceAfter] }
    }

    /// Sets the tolerance after the requested timestamp (requires `core-media`).
    #[cfg(feature = "core-media")]
    #[inline]
    pub fn set_requested_time_tolerance_after(&self, tolerance: CMTime) {
        // SAFETY: `self` is a valid `AVAssetImageGenerator`.
        unsafe {
            let (): () = msg_send![
                self.as_objc_ptr(),
                setRequestedTimeToleranceAfter: tolerance
            ];
        }
    }

    /// Synchronously decodes a `CGImage` at or near `requested_time`
    /// (`-[AVAssetImageGenerator copyCGImageAtTime:actualTime:error:]`;
    /// requires `core-graphics`, `core-media`, and `foundation`).
    ///
    /// Returns a `+1` retained [`CfRef<CGImage>`] per the Create/Copy Rule.
    #[cfg(all(
        feature = "core-graphics",
        feature = "core-media",
        feature = "foundation"
    ))]
    #[inline]
    pub fn copy_cg_image_at_time(
        &self,
        requested_time: CMTime,
        actual_time: Option<&mut CMTime>,
    ) -> FoundationResult<CfRef<CGImage>> {
        let actual_ptr = actual_time.map_or(ptr::null_mut(), ptr::from_mut);
        let mut err: *mut NSError = ptr::null_mut();
        // SAFETY: `self` is a valid `AVAssetImageGenerator`; `actual_ptr` is
        // null or writable; `err` is an autoreleasing out-pointer. Returns a
        // `+1` `CGImageRef` per the Copy Rule on success.
        let raw: CGImageRef = unsafe {
            msg_send![
                self.as_objc_ptr(),
                copyCGImageAtTime: requested_time,
                actualTime: actual_ptr,
                error: &raw mut err
            ]
        };
        // SAFETY: `raw` is `+1` retained when non-null; `err` is `+0` autoreleased.
        unsafe { finish_cf_create_err(raw, err) }
    }

    /// Cancels all pending asynchronous image generation requests.
    #[inline]
    pub fn cancel_all_cg_image_generation(&self) {
        // SAFETY: `self` is a valid `AVAssetImageGenerator`.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), cancelAllCGImageGeneration];
        }
    }
}

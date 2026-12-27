//! Objective-C wrappers for [`AVPlayerItem`], [`AVPlayerItemOutput`], and
//! [`AVPlayerItemVideoOutput`].

#[cfg(all(feature = "core-media", feature = "core-video"))]
use core::ptr;

#[cfg(feature = "core-media")]
use crate::cf::CFTimeInterval;
#[cfg(all(feature = "core-media", feature = "core-video"))]
use crate::cf::CfRef;
#[cfg(feature = "core-media")]
use crate::core_media::CMTime;
#[cfg(all(feature = "core-media", feature = "core-video"))]
use crate::core_video::{CVPixelBuffer, CVPixelBufferRef};
#[cfg(feature = "foundation")]
use crate::foundation::{NSArray, NSDictionary, NSError, NSURL};
#[cfg(feature = "foundation")]
use crate::macros::opt_ptr;
use crate::retained::Retained;
use crate::runtime::{AnyObject, BOOL, CGSize, NSInteger, from_objc_bool, objc_bool};
use crate::{class, msg_send};

#[cfg(any(feature = "foundation", feature = "core-media"))]
use super::sys::AVPlayerItemVideoOutput;
use super::sys::{AVAsset, AVPlayerItem, AVPlayerItemOutput};
use super::types::AVPlayerItemStatus;

impl AVPlayerItem {
    /// Creates an `AVPlayerItem` for `asset` (`-[AVPlayerItem initWithAsset:]`).
    ///
    /// # Safety
    ///
    /// Must be called on the main thread (`AVPlayerItem` is main-thread-only in
    /// AVFoundation).
    #[inline]
    pub unsafe fn with_asset(asset: &AVAsset) -> Retained<Self> {
        let cls = class!(AVPlayerItem);
        // SAFETY: Caller guarantees the main thread; `alloc` + `initWithAsset:`
        // returns a `+1` instance.
        let raw: *mut Self = unsafe {
            let alloc: *mut AnyObject = msg_send![cls, alloc];
            msg_send![alloc, initWithAsset: asset.as_ptr()]
        };
        // SAFETY: `raw` is `+1` retained per the `init` method family.
        unsafe { Retained::from_retained(raw) }.expect("AVPlayerItem.initWithAsset: failed")
    }

    /// Creates an `AVPlayerItem` for `url` (`-[AVPlayerItem initWithURL:]`;
    /// requires `foundation`).
    ///
    /// # Safety
    ///
    /// Must be called on the main thread (`AVPlayerItem` is main-thread-only in
    /// AVFoundation).
    #[cfg(feature = "foundation")]
    #[inline]
    pub unsafe fn with_url(url: &NSURL) -> Retained<Self> {
        let cls = class!(AVPlayerItem);
        // SAFETY: Caller guarantees the main thread; `alloc` + `initWithURL:`
        // returns a `+1` instance.
        let raw: *mut Self = unsafe {
            let alloc: *mut AnyObject = msg_send![cls, alloc];
            msg_send![alloc, initWithURL: url.as_ptr()]
        };
        // SAFETY: `raw` is `+1` retained per the `init` method family.
        unsafe { Retained::from_retained(raw) }.expect("AVPlayerItem.initWithURL: failed")
    }

    /// Returns the item's readiness status (`-[AVPlayerItem status]`).
    #[inline]
    pub fn status(&self) -> AVPlayerItemStatus {
        // SAFETY: `self` is a valid `AVPlayerItem`.
        unsafe { msg_send![self.as_objc_ptr(), status] }
    }

    /// Returns the failure error when `status() == AVPlayerItemStatus::Failed`
    /// (`-[AVPlayerItem error]`; requires `foundation`).
    #[cfg(feature = "foundation")]
    #[inline]
    pub fn error(&self) -> Option<Retained<NSError>> {
        // SAFETY: `self` is a valid `AVPlayerItem`.
        let raw: *mut NSError = unsafe { msg_send![self.as_objc_ptr(), error] };
        // SAFETY: Retains `raw` if non-null.
        unsafe { Retained::retain_raw(raw) }
    }

    /// Returns the retained underlying [`AVAsset`] (`-[AVPlayerItem asset]`).
    #[inline]
    pub fn asset(&self) -> Retained<AVAsset> {
        // SAFETY: `self` is a valid `AVPlayerItem`.
        let raw: *mut AVAsset = unsafe { msg_send![self.as_objc_ptr(), asset] };
        // SAFETY: Retains the returned asset.
        unsafe { Retained::retain_raw(raw) }.expect("AVPlayerItem.asset returned NULL")
    }

    /// Returns the item's duration (`-[AVPlayerItem duration]`; requires `core-media`).
    #[cfg(feature = "core-media")]
    #[inline]
    pub fn duration(&self) -> CMTime {
        // SAFETY: `self` is a valid `AVPlayerItem`.
        unsafe { msg_send![self.as_objc_ptr(), duration] }
    }

    /// Returns the item's current time (`-[AVPlayerItem currentTime]`; requires `core-media`).
    #[cfg(feature = "core-media")]
    #[inline]
    pub fn current_time(&self) -> CMTime {
        // SAFETY: `self` is a valid `AVPlayerItem`.
        unsafe { msg_send![self.as_objc_ptr(), currentTime] }
    }

    /// Returns the natural presentation dimensions (`-[AVPlayerItem presentationSize]`).
    #[inline]
    pub fn presentation_size(&self) -> CGSize {
        // SAFETY: `self` is a valid `AVPlayerItem`.
        unsafe { msg_send![self.as_objc_ptr(), presentationSize] }
    }

    /// Returns `true` if playback has consumed all buffered media and will stall
    /// or end (`-[AVPlayerItem isPlaybackBufferEmpty]`).
    #[inline]
    pub fn is_playback_buffer_empty(&self) -> bool {
        // SAFETY: `self` is a valid `AVPlayerItem`.
        let ok: BOOL = unsafe { msg_send![self.as_objc_ptr(), isPlaybackBufferEmpty] };
        from_objc_bool(ok)
    }

    /// Returns `true` if stepping forward is supported (`-[AVPlayerItem canStepForward]`).
    #[inline]
    pub fn can_step_forward(&self) -> bool {
        // SAFETY: `self` is a valid `AVPlayerItem`.
        let ok: BOOL = unsafe { msg_send![self.as_objc_ptr(), canStepForward] };
        from_objc_bool(ok)
    }

    /// Returns `true` if stepping backward is supported (`-[AVPlayerItem canStepBackward]`).
    #[inline]
    pub fn can_step_backward(&self) -> bool {
        // SAFETY: `self` is a valid `AVPlayerItem`.
        let ok: BOOL = unsafe { msg_send![self.as_objc_ptr(), canStepBackward] };
        from_objc_bool(ok)
    }

    /// Steps the playback cursor by `step_count` frames (`-[AVPlayerItem stepByCount:]`).
    #[inline]
    pub fn step_by_count(&self, step_count: NSInteger) {
        // SAFETY: `self` is a valid `AVPlayerItem`.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), stepByCount: step_count];
        }
    }

    /// Cancels any pending seek operations on this item (`-[AVPlayerItem cancelPendingSeeks]`).
    #[inline]
    pub fn cancel_pending_seeks(&self) {
        // SAFETY: `self` is a valid `AVPlayerItem`.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), cancelPendingSeeks];
        }
    }

    /// Attaches `output` to this item (`-[AVPlayerItem addOutput:]`).
    #[inline]
    pub fn add_output(&self, output: &AVPlayerItemOutput) {
        // SAFETY: `self` and `output` are valid.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), addOutput: output.as_ptr()];
        }
    }

    /// Detaches `output` from this item (`-[AVPlayerItem removeOutput:]`).
    #[inline]
    pub fn remove_output(&self, output: &AVPlayerItemOutput) {
        // SAFETY: `self` and `output` are valid.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), removeOutput: output.as_ptr()];
        }
    }

    /// Returns the `NSArray` of attached [`AVPlayerItemOutput`]s
    /// (`-[AVPlayerItem outputs]`; requires `foundation`).
    #[cfg(feature = "foundation")]
    #[inline]
    pub fn outputs(&self) -> Retained<NSArray> {
        // SAFETY: `self` is a valid `AVPlayerItem`.
        let raw: *mut NSArray = unsafe { msg_send![self.as_objc_ptr(), outputs] };
        // SAFETY: Retains the returned array.
        unsafe { Retained::retain_raw(raw) }.expect("AVPlayerItem.outputs returned NULL")
    }
}

impl AVPlayerItemOutput {
    /// Converts a host clock time in seconds (e.g. `CACurrentMediaTime`) to item
    /// time (`-[AVPlayerItemOutput itemTimeForHostTime:]`; requires `core-media`).
    #[cfg(feature = "core-media")]
    #[inline]
    pub fn item_time_for_host_time(&self, host_time_in_seconds: CFTimeInterval) -> CMTime {
        // SAFETY: `self` is a valid `AVPlayerItemOutput`.
        unsafe { msg_send![self.as_objc_ptr(), itemTimeForHostTime: host_time_in_seconds] }
    }

    /// Converts a Mach absolute timestamp to item time
    /// (`-[AVPlayerItemOutput itemTimeForMachAbsoluteTime:]`; requires `core-media`).
    #[cfg(feature = "core-media")]
    #[inline]
    pub fn item_time_for_mach_absolute_time(&self, mach_absolute_time: i64) -> CMTime {
        // SAFETY: `self` is a valid `AVPlayerItemOutput`.
        unsafe { msg_send![self.as_objc_ptr(), itemTimeForMachAbsoluteTime: mach_absolute_time] }
    }

    /// Returns whether this output suppresses normal player video rendering.
    #[inline]
    pub fn suppresses_player_rendering(&self) -> bool {
        // SAFETY: `self` is a valid `AVPlayerItemOutput`.
        let ok: BOOL = unsafe { msg_send![self.as_objc_ptr(), suppressesPlayerRendering] };
        from_objc_bool(ok)
    }

    /// Sets whether this output suppresses normal player video rendering.
    #[inline]
    pub fn set_suppresses_player_rendering(&self, suppresses: bool) {
        // SAFETY: `self` is a valid `AVPlayerItemOutput`.
        unsafe {
            let (): () = msg_send![
                self.as_objc_ptr(),
                setSuppressesPlayerRendering: objc_bool(suppresses)
            ];
        }
    }
}

#[cfg(any(feature = "foundation", feature = "core-media"))]
impl AVPlayerItemVideoOutput {
    /// Creates a video output configured with optional CoreVideo
    /// `pixel_buffer_attributes`
    /// (`-[AVPlayerItemVideoOutput initWithPixelBufferAttributes:]`; requires
    /// `foundation`).
    ///
    /// # Safety
    ///
    /// If `pixel_buffer_attributes` is `Some`, its keys must be `NSString`
    /// instances and its values must match CoreVideo's `kCVPixelBuffer*`
    /// attribute types.
    #[cfg(feature = "foundation")]
    #[inline]
    pub unsafe fn with_pixel_buffer_attributes(
        pixel_buffer_attributes: Option<&NSDictionary>,
    ) -> Retained<Self> {
        let cls = class!(AVPlayerItemVideoOutput);
        // SAFETY: `alloc` + `initWithPixelBufferAttributes:` returns a `+1`
        // instance; caller validates dictionary entries.
        let raw: *mut Self = unsafe {
            let alloc: *mut AnyObject = msg_send![cls, alloc];
            msg_send![
                alloc,
                initWithPixelBufferAttributes: opt_ptr(pixel_buffer_attributes)
            ]
        };
        // SAFETY: `raw` is `+1` retained per the `init` method family.
        unsafe { Retained::from_retained(raw) }
            .expect("AVPlayerItemVideoOutput.initWithPixelBufferAttributes: failed")
    }

    /// Returns `true` if a new video frame is available for `item_time`
    /// (`-[AVPlayerItemVideoOutput hasNewPixelBufferForItemTime:]`; requires
    /// `core-media`).
    #[cfg(feature = "core-media")]
    #[inline]
    pub fn has_new_pixel_buffer_for_item_time(&self, item_time: CMTime) -> bool {
        // SAFETY: `self` is a valid `AVPlayerItemVideoOutput`.
        let ok: BOOL =
            unsafe { msg_send![self.as_objc_ptr(), hasNewPixelBufferForItemTime: item_time] };
        from_objc_bool(ok)
    }

    /// Copies the [`CVPixelBuffer`] for `item_time`, optionally writing its true
    /// display timestamp into `out_item_time_for_display`
    /// (`-[AVPlayerItemVideoOutput copyPixelBufferForItemTime:itemTimeForDisplay:]`;
    /// requires `core-media` and `core-video`).
    ///
    /// Returns a `+1` retained [`CfRef<CVPixelBuffer>`] per the Create/Copy Rule.
    #[cfg(all(feature = "core-media", feature = "core-video"))]
    #[inline]
    pub fn copy_pixel_buffer_for_item_time(
        &self,
        item_time: CMTime,
        out_item_time_for_display: Option<&mut CMTime>,
    ) -> Option<CfRef<CVPixelBuffer>> {
        let out_ptr = out_item_time_for_display.map_or(ptr::null_mut(), ptr::from_mut);
        // SAFETY: `self` is valid; `out_ptr` is null or points to a writable
        // `CMTime`. Returns `+1` `CVPixelBufferRef` per the Copy Rule or null.
        let raw: CVPixelBufferRef = unsafe {
            msg_send![
                self.as_objc_ptr(),
                copyPixelBufferForItemTime: item_time,
                itemTimeForDisplay: out_ptr
            ]
        };
        // SAFETY: `raw` is `+1` retained per the `copy` method family when non-null.
        unsafe { CfRef::from_create_rule(raw) }
    }
}

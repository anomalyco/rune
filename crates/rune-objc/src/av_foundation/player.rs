//! Objective-C wrappers for [`AVPlayer`], [`AVQueuePlayer`], and (outside
//! `watchos`) `AVPlayerLooper` and `AVPlayerLayer`.

#[cfg(not(target_os = "watchos"))]
use crate::cf::NSString;
#[cfg(feature = "core-media")]
use crate::core_media::CMTime;
#[cfg(all(feature = "foundation", not(target_os = "watchos")))]
use crate::foundation::NSArray;
#[cfg(feature = "foundation")]
use crate::foundation::{NSError, NSURL};
#[cfg(target_os = "macos")]
use crate::macros::opt_ns_str;
use crate::macros::opt_ptr;
use crate::retained::Retained;
#[cfg(not(target_os = "watchos"))]
use crate::runtime::NSInteger;
use crate::runtime::{AnyObject, BOOL, from_objc_bool, objc_bool};
use crate::{class, msg_send};

#[cfg(not(target_os = "watchos"))]
use super::sys::{AVPlayerLayer, AVPlayerLooper};
use super::sys::{AVPlayer, AVPlayerItem, AVQueuePlayer};
#[cfg(feature = "core-media")]
use super::types::AVBoolCompletionBlock;
#[cfg(not(target_os = "watchos"))]
use super::types::AVPlayerLooperStatus;
use super::types::{AVPlayerActionAtItemEnd, AVPlayerStatus, AVPlayerTimeControlStatus};

impl AVPlayer {
    /// Allocates and initializes a new `AVPlayer` with no item (`+[AVPlayer new]`).
    ///
    /// # Safety
    ///
    /// Must be called on the main thread (`AVPlayer` is main-thread-only in
    /// AVFoundation).
    #[inline]
    pub unsafe fn new() -> Retained<Self> {
        let cls = class!(AVPlayer);
        // SAFETY: Caller guarantees the main thread; `+new` returns a `+1` instance.
        let raw: *mut Self = unsafe { msg_send![cls, new] };
        // SAFETY: `raw` is `+1` retained per the `new` method family.
        unsafe { Retained::from_retained(raw) }.expect("+[AVPlayer new] returned NULL")
    }

    /// Creates an `AVPlayer` initialized with an optional [`AVPlayerItem`]
    /// (`-[AVPlayer initWithPlayerItem:]`).
    ///
    /// # Safety
    ///
    /// - Must be called on the main thread (`AVPlayer` is main-thread-only in
    ///   AVFoundation).
    /// - If `item` is `Some`, it must not already be associated with another
    ///   `AVPlayer`; otherwise AVFoundation throws `NSInvalidArgumentException`.
    #[inline]
    pub unsafe fn with_player_item(item: Option<&AVPlayerItem>) -> Retained<Self> {
        let cls = class!(AVPlayer);
        // SAFETY: Caller guarantees the main thread and that `item` is not
        // attached to another `AVPlayer`; `alloc` + `initWithPlayerItem:`
        // returns a `+1` instance.
        let raw: *mut Self = unsafe {
            let alloc: *mut AnyObject = msg_send![cls, alloc];
            msg_send![alloc, initWithPlayerItem: opt_ptr(item)]
        };
        // SAFETY: `raw` is `+1` retained per the `init` method family.
        unsafe { Retained::from_retained(raw) }.expect("AVPlayer.initWithPlayerItem: failed")
    }

    /// Creates an `AVPlayer` for `url` (`-[AVPlayer initWithURL:]`; requires
    /// `foundation`).
    ///
    /// # Safety
    ///
    /// Must be called on the main thread (`AVPlayer` is main-thread-only in
    /// AVFoundation).
    #[cfg(feature = "foundation")]
    #[inline]
    pub unsafe fn with_url(url: &NSURL) -> Retained<Self> {
        let cls = class!(AVPlayer);
        // SAFETY: Caller guarantees the main thread; `alloc` + `initWithURL:`
        // returns a `+1` instance.
        let raw: *mut Self = unsafe {
            let alloc: *mut AnyObject = msg_send![cls, alloc];
            msg_send![alloc, initWithURL: url.as_ptr()]
        };
        // SAFETY: `raw` is `+1` retained per the `init` method family.
        unsafe { Retained::from_retained(raw) }.expect("AVPlayer.initWithURL: failed")
    }

    /// Returns the player's readiness status (`-[AVPlayer status]`).
    #[inline]
    pub fn status(&self) -> AVPlayerStatus {
        // SAFETY: `self` is a valid `AVPlayer`.
        unsafe { msg_send![self.as_objc_ptr(), status] }
    }

    /// Returns the failure error when `status() == AVPlayerStatus::Failed`
    /// (`-[AVPlayer error]`; requires `foundation`).
    #[cfg(feature = "foundation")]
    #[inline]
    pub fn error(&self) -> Option<Retained<NSError>> {
        // SAFETY: `self` is a valid `AVPlayer`.
        let raw: *mut NSError = unsafe { msg_send![self.as_objc_ptr(), error] };
        // SAFETY: Retains `raw` if non-null.
        unsafe { Retained::retain_raw(raw) }
    }

    /// Returns the retained current [`AVPlayerItem`], if any.
    ///
    /// # Safety
    ///
    /// Must be called on the main thread (`AVPlayer` and `AVPlayerItem` are
    /// main-thread-only in AVFoundation).
    #[inline]
    pub unsafe fn current_item(&self) -> Option<Retained<AVPlayerItem>> {
        // SAFETY: `self` is a valid `AVPlayer`; caller guarantees the main thread.
        let raw: *mut AVPlayerItem = unsafe { msg_send![self.as_objc_ptr(), currentItem] };
        // SAFETY: Retains `raw` if non-null.
        unsafe { Retained::retain_raw(raw) }
    }

    /// Replaces the current item with `item` (or clears it when `None`)
    /// (`-[AVPlayer replaceCurrentItemWithPlayerItem:]`).
    ///
    /// # Safety
    ///
    /// - Must be called on the main thread (`AVPlayer` and `AVPlayerItem` are
    ///   main-thread-only in AVFoundation).
    /// - If `item` is `Some`, it must not already be associated with another
    ///   `AVPlayer`; otherwise AVFoundation throws `NSInvalidArgumentException`.
    #[inline]
    pub unsafe fn replace_current_item(&self, item: Option<&AVPlayerItem>) {
        // SAFETY: Forwarded from caller.
        unsafe {
            let (): () =
                msg_send![self.as_objc_ptr(), replaceCurrentItemWithPlayerItem: opt_ptr(item)];
        }
    }

    /// Returns the current playback rate (`0.0` paused, `1.0` natural speed).
    #[inline]
    pub fn rate(&self) -> f32 {
        // SAFETY: `self` is a valid `AVPlayer`.
        unsafe { msg_send![self.as_objc_ptr(), rate] }
    }

    /// Sets the playback rate (`-[AVPlayer setRate:]`).
    #[inline]
    pub fn set_rate(&self, rate: f32) {
        // SAFETY: `self` is a valid `AVPlayer`.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setRate: rate];
        }
    }

    /// Starts or resumes playback (`-[AVPlayer play]`).
    #[inline]
    pub fn play(&self) {
        // SAFETY: `self` is a valid `AVPlayer`.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), play];
        }
    }

    /// Pauses playback (`-[AVPlayer pause]`).
    #[inline]
    pub fn pause(&self) {
        // SAFETY: `self` is a valid `AVPlayer`.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), pause];
        }
    }

    /// Returns whether playback is paused, waiting to buffer, or actively playing
    /// (`-[AVPlayer timeControlStatus]`).
    #[inline]
    pub fn time_control_status(&self) -> AVPlayerTimeControlStatus {
        // SAFETY: `self` is a valid `AVPlayer`.
        unsafe { msg_send![self.as_objc_ptr(), timeControlStatus] }
    }

    /// Starts playback immediately at `rate` without waiting for stall-minimization
    /// buffering heuristics (`-[AVPlayer playImmediatelyAtRate:]`).
    #[inline]
    pub fn play_immediately_at_rate(&self, rate: f32) {
        // SAFETY: `self` is a valid `AVPlayer`.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), playImmediatelyAtRate: rate];
        }
    }

    /// Returns whether the player automatically delays playback to minimize stalling.
    #[inline]
    pub fn automatically_waits_to_minimize_stalling(&self) -> bool {
        // SAFETY: `self` is a valid `AVPlayer`.
        let ok: BOOL =
            unsafe { msg_send![self.as_objc_ptr(), automaticallyWaitsToMinimizeStalling] };
        from_objc_bool(ok)
    }

    /// Sets whether the player automatically delays playback to minimize stalling.
    #[inline]
    pub fn set_automatically_waits_to_minimize_stalling(&self, waits: bool) {
        // SAFETY: `self` is a valid `AVPlayer`.
        unsafe {
            let (): () = msg_send![
                self.as_objc_ptr(),
                setAutomaticallyWaitsToMinimizeStalling: objc_bool(waits)
            ];
        }
    }

    /// Returns the action performed when the current item reaches its end.
    #[inline]
    pub fn action_at_item_end(&self) -> AVPlayerActionAtItemEnd {
        // SAFETY: `self` is a valid `AVPlayer`.
        unsafe { msg_send![self.as_objc_ptr(), actionAtItemEnd] }
    }

    /// Sets the action performed when the current item reaches its end.
    ///
    /// # Safety
    ///
    /// [`AVPlayerActionAtItemEnd::Advance`] is only valid on `AVQueuePlayer`;
    /// passing it to a plain `AVPlayer` throws `NSInvalidArgumentException`.
    #[inline]
    pub unsafe fn set_action_at_item_end(&self, action: AVPlayerActionAtItemEnd) {
        // SAFETY: Forwarded from caller.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setActionAtItemEnd: action];
        }
    }

    /// Returns the relative audio volume (`0.0` silent, `1.0` full).
    #[inline]
    pub fn volume(&self) -> f32 {
        // SAFETY: `self` is a valid `AVPlayer`.
        unsafe { msg_send![self.as_objc_ptr(), volume] }
    }

    /// Sets the relative audio volume (`0.0` to `1.0`).
    #[inline]
    pub fn set_volume(&self, volume: f32) {
        // SAFETY: `self` is a valid `AVPlayer`.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setVolume: volume];
        }
    }

    /// Returns `true` if the player's audio output is muted.
    #[inline]
    pub fn is_muted(&self) -> bool {
        // SAFETY: `self` is a valid `AVPlayer`.
        let ok: BOOL = unsafe { msg_send![self.as_objc_ptr(), isMuted] };
        from_objc_bool(ok)
    }

    /// Mutes or unmutes the player's audio output.
    #[inline]
    pub fn set_muted(&self, muted: bool) {
        // SAFETY: `self` is a valid `AVPlayer`.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setMuted: objc_bool(muted)];
        }
    }

    /// Returns the CoreAudio output device UID, or `None` for the default
    /// output device (macOS only).
    #[cfg(target_os = "macos")]
    #[inline]
    pub fn audio_output_device_unique_id(&self) -> Option<NSString> {
        // SAFETY: `self` is a valid `AVPlayer`.
        let raw: *const AnyObject =
            unsafe { msg_send![self.as_objc_ptr(), audioOutputDeviceUniqueID] };
        // SAFETY: Retains the toll-free bridged `NSString *` if non-null.
        unsafe { NSString::retain_ptr(raw) }
    }

    /// Sets the CoreAudio output device UID, or `None` to restore the default
    /// output device (macOS only).
    #[cfg(target_os = "macos")]
    #[inline]
    pub fn set_audio_output_device_unique_id(&self, uid: Option<&NSString>) {
        // SAFETY: `self` is valid; `uid` is null or a valid `NSString` (copied).
        unsafe {
            let (): () =
                msg_send![self.as_objc_ptr(), setAudioOutputDeviceUniqueID: opt_ns_str(uid)];
        }
    }

    /// Returns the current playback time (`-[AVPlayer currentTime]`; requires
    /// `core-media`).
    #[cfg(feature = "core-media")]
    #[inline]
    pub fn current_time(&self) -> CMTime {
        // SAFETY: `self` is a valid `AVPlayer`.
        unsafe { msg_send![self.as_objc_ptr(), currentTime] }
    }

    /// Seeks to `time` with default tolerances (`-[AVPlayer seekToTime:]`;
    /// requires `core-media`).
    #[cfg(feature = "core-media")]
    #[inline]
    pub fn seek_to_time(&self, time: CMTime) {
        // SAFETY: `self` is a valid `AVPlayer`.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), seekToTime: time];
        }
    }

    /// Seeks to `time` within `[time - tolerance_before, time + tolerance_after]`
    /// (requires `core-media`).
    #[cfg(feature = "core-media")]
    #[inline]
    pub fn seek_to_time_with_tolerance(
        &self,
        time: CMTime,
        tolerance_before: CMTime,
        tolerance_after: CMTime,
    ) {
        // SAFETY: `self` is a valid `AVPlayer`.
        unsafe {
            let (): () = msg_send![
                self.as_objc_ptr(),
                seekToTime: time,
                toleranceBefore: tolerance_before,
                toleranceAfter: tolerance_after
            ];
        }
    }

    /// Seeks asynchronously to `time` and invokes `completion_handler` with
    /// `YES` on completion or `NO` if interrupted (requires `core-media`).
    ///
    /// # Safety
    ///
    /// AVFoundation copies `completion_handler` and may invoke it
    /// asynchronously on an arbitrary queue (or synchronously on the caller's
    /// thread). All captured Rust state must be `'static` and thread-safe
    /// (`Send` + `Sync` as accessed).
    #[cfg(feature = "core-media")]
    #[inline]
    pub unsafe fn seek_to_time_completion_handler(
        &self,
        time: CMTime,
        completion_handler: &AVBoolCompletionBlock,
    ) {
        // SAFETY: Forwarded from caller.
        unsafe {
            let (): () = msg_send![
                self.as_objc_ptr(),
                seekToTime: time,
                completionHandler: completion_handler.as_ptr()
            ];
        }
    }

    /// Seeks asynchronously within `[time - tolerance_before, time + tolerance_after]`
    /// and invokes `completion_handler` when finished or interrupted (requires
    /// `core-media`).
    ///
    /// # Safety
    ///
    /// AVFoundation copies `completion_handler` and may invoke it
    /// asynchronously on an arbitrary queue (or synchronously on the caller's
    /// thread). All captured Rust state must be `'static` and thread-safe
    /// (`Send` + `Sync` as accessed).
    #[cfg(feature = "core-media")]
    #[inline]
    pub unsafe fn seek_to_time_with_tolerance_completion_handler(
        &self,
        time: CMTime,
        tolerance_before: CMTime,
        tolerance_after: CMTime,
        completion_handler: &AVBoolCompletionBlock,
    ) {
        // SAFETY: Forwarded from caller.
        unsafe {
            let (): () = msg_send![
                self.as_objc_ptr(),
                seekToTime: time,
                toleranceBefore: tolerance_before,
                toleranceAfter: tolerance_after,
                completionHandler: completion_handler.as_ptr()
            ];
        }
    }

    /// Cancels any pending `prerollAtRate:completionHandler:` requests.
    #[inline]
    pub fn cancel_pending_prerolls(&self) {
        // SAFETY: `self` is a valid `AVPlayer`.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), cancelPendingPrerolls];
        }
    }
}

impl AVQueuePlayer {
    /// Allocates and initializes an empty `AVQueuePlayer` (`+[AVQueuePlayer new]`).
    ///
    /// # Safety
    ///
    /// Must be called on the main thread (`AVQueuePlayer` is main-thread-only in
    /// AVFoundation).
    #[inline]
    pub unsafe fn new() -> Option<Retained<Self>> {
        let cls = class!(AVQueuePlayer);
        // SAFETY: Caller guarantees the main thread; `+new` returns a `+1` instance.
        let raw: *mut Self = unsafe { msg_send![cls, new] };
        // SAFETY: `raw` is null or `+1` retained per the `new` method family.
        unsafe { Retained::from_retained(raw) }
    }

    /// Returns `true` if `item` can be inserted after `after_item` (or at the
    /// end of the queue when `None`) (`-[AVQueuePlayer canInsertItem:afterItem:]`).
    ///
    /// # Safety
    ///
    /// Must be called on the main thread.
    #[inline]
    pub unsafe fn can_insert_item(
        &self,
        item: &AVPlayerItem,
        after_item: Option<&AVPlayerItem>,
    ) -> bool {
        // SAFETY: `self` and `item` are valid; caller guarantees the main thread.
        let ok: BOOL = unsafe {
            msg_send![
                self.as_objc_ptr(),
                canInsertItem: item.as_ptr(),
                afterItem: opt_ptr(after_item)
            ]
        };
        from_objc_bool(ok)
    }

    /// Inserts `item` after `after_item` (or appends it when `None`)
    /// (`-[AVQueuePlayer insertItem:afterItem:]`).
    ///
    /// # Safety
    ///
    /// - Must be called on the main thread.
    /// - `item` must not already be in this queue or associated with another
    ///   `AVPlayer`, and `after_item` (if `Some`) must currently be in this
    ///   queue; otherwise AVFoundation throws `NSInvalidArgumentException`.
    /// - Must not be called while an active `AVPlayerLooper` owns this queue.
    #[inline]
    pub unsafe fn insert_item(&self, item: &AVPlayerItem, after_item: Option<&AVPlayerItem>) {
        // SAFETY: Forwarded from caller.
        unsafe {
            let (): () = msg_send![
                self.as_objc_ptr(),
                insertItem: item.as_ptr(),
                afterItem: opt_ptr(after_item)
            ];
        }
    }

    /// Removes every item from the queue (`-[AVQueuePlayer removeAllItems]`).
    ///
    /// # Safety
    ///
    /// Must be called on the main thread, and not while an active
    /// `AVPlayerLooper` owns this queue.
    #[inline]
    pub unsafe fn remove_all_items(&self) {
        // SAFETY: `self` is a valid `AVQueuePlayer`; caller guarantees the main thread.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), removeAllItems];
        }
    }
}

#[cfg(not(target_os = "watchos"))]
impl AVPlayerLooper {
    /// Creates an `AVPlayerLooper` that continuously loops `template_item` on
    /// `player` (`+[AVPlayerLooper playerLooperWithPlayer:templateItem:]`).
    ///
    /// # Safety
    ///
    /// - Must be called on the main thread.
    /// - `template_item` must not have a duration of `0`; otherwise
    ///   AVFoundation throws `NSInvalidArgumentException`.
    /// - The caller must not modify `player`'s queue while looping is active.
    #[inline]
    pub unsafe fn with_player_template_item(
        player: &AVQueuePlayer,
        template_item: &AVPlayerItem,
    ) -> Option<Retained<Self>> {
        let cls = class!(AVPlayerLooper);
        // SAFETY: Forwarded from caller; `+playerLooperWithPlayer:templateItem:`
        // returns a `+0` autoreleased `AVPlayerLooper *`.
        let raw: *mut Self = unsafe {
            msg_send![
                cls,
                playerLooperWithPlayer: player.as_ptr(),
                templateItem: template_item.as_ptr()
            ]
        };
        // SAFETY: Retains `raw` if non-null.
        unsafe { Retained::retain_raw(raw) }
    }

    /// Returns the looper's status (`-[AVPlayerLooper status]`).
    #[inline]
    pub fn status(&self) -> AVPlayerLooperStatus {
        // SAFETY: `self` is a valid `AVPlayerLooper`.
        unsafe { msg_send![self.as_objc_ptr(), status] }
    }

    /// Returns the failure error when `status() == AVPlayerLooperStatus::Failed`
    /// (`-[AVPlayerLooper error]`; requires `foundation`).
    #[cfg(feature = "foundation")]
    #[inline]
    pub fn error(&self) -> Option<Retained<NSError>> {
        // SAFETY: `self` is a valid `AVPlayerLooper`.
        let raw: *mut NSError = unsafe { msg_send![self.as_objc_ptr(), error] };
        // SAFETY: Retains `raw` if non-null.
        unsafe { Retained::retain_raw(raw) }
    }

    /// Stops looping and lets the current replica play to completion
    /// (`-[AVPlayerLooper disableLooping]`).
    #[inline]
    pub fn disable_looping(&self) {
        // SAFETY: `self` is a valid `AVPlayerLooper`.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), disableLooping];
        }
    }

    /// Returns the number of completed loop iterations (`-[AVPlayerLooper loopCount]`).
    #[inline]
    pub fn loop_count(&self) -> NSInteger {
        // SAFETY: `self` is a valid `AVPlayerLooper`.
        unsafe { msg_send![self.as_objc_ptr(), loopCount] }
    }

    /// Returns the `NSArray` of replica [`AVPlayerItem`]s managed by this looper
    /// (`-[AVPlayerLooper loopingPlayerItems]`; requires `foundation`).
    #[cfg(feature = "foundation")]
    #[inline]
    pub fn looping_player_items(&self) -> Option<Retained<NSArray>> {
        // SAFETY: `self` is a valid `AVPlayerLooper`.
        let raw: *mut NSArray = unsafe { msg_send![self.as_objc_ptr(), loopingPlayerItems] };
        // SAFETY: Retains `raw` if non-null.
        unsafe { Retained::retain_raw(raw) }
    }
}

#[cfg(not(target_os = "watchos"))]
impl AVPlayerLayer {
    /// Creates an `AVPlayerLayer` displaying `player`
    /// (`+[AVPlayerLayer playerLayerWithPlayer:]`).
    ///
    /// # Safety
    ///
    /// Must be called on the main thread when associating or rendering an
    /// [`AVPlayer`] on a player layer.
    #[inline]
    pub unsafe fn with_player(player: Option<&AVPlayer>) -> Retained<Self> {
        let cls = class!(AVPlayerLayer);
        // SAFETY: Caller guarantees the main thread;
        // `+[AVPlayerLayer playerLayerWithPlayer:]` returns a `+0` autoreleased layer.
        let raw: *mut Self = unsafe { msg_send![cls, playerLayerWithPlayer: opt_ptr(player)] };
        // SAFETY: Retains the returned layer.
        unsafe { Retained::retain_raw(raw) }
            .expect("+[AVPlayerLayer playerLayerWithPlayer:] returned NULL")
    }

    /// Returns the retained [`AVPlayer`] currently attached to this layer, if any.
    ///
    /// # Safety
    ///
    /// Must be called on the main thread (`AVPlayer` is main-thread-only in
    /// AVFoundation).
    #[inline]
    pub unsafe fn player(&self) -> Option<Retained<AVPlayer>> {
        // SAFETY: `self` is a valid `AVPlayerLayer`; caller guarantees the main thread.
        let raw: *mut AVPlayer = unsafe { msg_send![self.as_objc_ptr(), player] };
        // SAFETY: Retains `raw` if non-null.
        unsafe { Retained::retain_raw(raw) }
    }

    /// Attaches (or detaches when `None`) an [`AVPlayer`].
    #[inline]
    pub fn set_player(&self, player: Option<&AVPlayer>) {
        // SAFETY: `self` is valid; `player` is null or valid.
        unsafe {
            let (): () = msg_send![self.as_objc_ptr(), setPlayer: opt_ptr(player)];
        }
    }

    /// Returns the retained video-gravity string (`AVLayerVideoGravity*`).
    #[inline]
    pub fn video_gravity(&self) -> NSString {
        // SAFETY: `self` is a valid `AVPlayerLayer`.
        let raw: *const AnyObject = unsafe { msg_send![self.as_objc_ptr(), videoGravity] };
        // SAFETY: Retains the toll-free bridged `NSString *`.
        unsafe { NSString::retain_ptr(raw) }.expect("AVPlayerLayer.videoGravity returned NULL")
    }

    /// Sets the video-gravity string (`AVLayerVideoGravity*`).
    #[inline]
    pub fn set_video_gravity(&self, video_gravity: &NSString) {
        // SAFETY: `self` and `video_gravity` are valid.
        unsafe {
            let (): () =
                msg_send![self.as_objc_ptr(), setVideoGravity: video_gravity.as_objc_ptr()];
        }
    }
}

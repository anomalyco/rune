//! macOS and iOS media-session backend using public `MediaPlayer` framework APIs
//! (`MPNowPlayingInfoCenter` and `MPRemoteCommandCenter`).

#![allow(unsafe_code)]

use super::{
    ActionSet, CommandSink, MAX_ARTWORK_BYTES, MediaAction, MediaArtwork, MediaCommand,
    MediaPlayback, MediaPlaybackState, MediaRepeatMode, MediaSessionConfig, MediaSessionError,
    NowPlaying, RateRange, SessionBackend, SkipIntervals,
};
use crate::lock::lock;
use rune_objc::foundation::{NSData, NSMutableDictionary, NSNumber, NSSize, NSString};
use rune_objc::{
    AnyObject, NO, RcBlock, Retained, YES, autoreleasepool, lookup_class, msg_send,
};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::ptr::{self, NonNull};
use std::sync::Mutex;

/// `MPRemoteCommandHandlerStatusSuccess`.
const COMMAND_STATUS_SUCCESS: isize = 0;

/// `MPRepeatType` (`NSInteger`, public `MediaPlayer` API: iOS 7.1+ / macOS 10.12.2+).
pub(super) const REPEAT_TYPE_OFF: isize = 0;
pub(super) const REPEAT_TYPE_ONE: isize = 1;
pub(super) const REPEAT_TYPE_ALL: isize = 2;

#[cfg(target_os = "macos")]
pub(super) const PLAYBACK_STATE_PLAYING: usize = 1;
#[cfg(target_os = "macos")]
pub(super) const PLAYBACK_STATE_PAUSED: usize = 2;
#[cfg(target_os = "macos")]
pub(super) const PLAYBACK_STATE_STOPPED: usize = 3;

#[link(name = "MediaPlayer", kind = "framework")]
unsafe extern "C" {
    static MPMediaItemPropertyTitle: *const AnyObject;
    static MPMediaItemPropertyArtist: *const AnyObject;
    static MPMediaItemPropertyAlbumTitle: *const AnyObject;
    static MPMediaItemPropertyAlbumArtist: *const AnyObject;
    static MPMediaItemPropertyPlaybackDuration: *const AnyObject;
    static MPMediaItemPropertyAlbumTrackNumber: *const AnyObject;
    static MPMediaItemPropertyArtwork: *const AnyObject;
    static MPNowPlayingInfoPropertyElapsedPlaybackTime: *const AnyObject;
    static MPNowPlayingInfoPropertyPlaybackRate: *const AnyObject;
    static MPNowPlayingInfoPropertyDefaultPlaybackRate: *const AnyObject;
    static MPNowPlayingInfoPropertyPlaybackQueueIndex: *const AnyObject;
    static MPNowPlayingInfoPropertyPlaybackQueueCount: *const AnyObject;
}

struct RegisteredCommand {
    action: MediaAction,
    command: Retained<AnyObject>,
    token: Retained<AnyObject>,
}

struct AppleState {
    registered: Vec<RegisteredCommand>,
    metadata: Option<NowPlaying>,
    artwork: Option<Retained<AnyObject>>,
    playback: MediaPlayback,
    repeat_mode: MediaRepeatMode,
    rate_range: RateRange,
    #[cfg(target_os = "ios")]
    ios_lease: Option<crate::audio::ios::IosSessionLease>,
}

// SAFETY: `AppleState` is always accessed while holding `AppleBackend::state`'s `Mutex`, and
// `MPNowPlayingInfoCenter` / `MPRemoteCommandCenter` references are process-lifetime singletons
// whose retained command/token/artwork objects are only mutated under that lock.
unsafe impl Send for AppleState {}

struct AppleBackend {
    sink: CommandSink,
    state: Mutex<AppleState>,
}

pub(super) fn is_supported() -> bool {
    true
}

pub(super) fn open(
    _config: &MediaSessionConfig,
    sink: CommandSink,
) -> Result<Box<dyn SessionBackend>, MediaSessionError> {
    if lookup_class(c"MPNowPlayingInfoCenter").is_none()
        || lookup_class(c"MPRemoteCommandCenter").is_none()
    {
        return Err(MediaSessionError::Unavailable(
            "MediaPlayer framework classes are unavailable".to_owned(),
        ));
    }
    Ok(Box::new(AppleBackend {
        sink,
        state: Mutex::new(AppleState {
            registered: Vec::new(),
            metadata: None,
            artwork: None,
            playback: MediaPlayback::stopped(),
            repeat_mode: MediaRepeatMode::Off,
            rate_range: RateRange::default(),
            #[cfg(target_os = "ios")]
            ios_lease: None,
        }),
    }))
}

impl SessionBackend for AppleBackend {
    fn set_actions(&self, actions: ActionSet, intervals: SkipIntervals) {
        let mut state = lock(&self.state);
        autoreleasepool(|| {
            let Some(center) = shared_command_center() else {
                return;
            };
            // Remove handlers for actions that are no longer enabled.
            let mut kept = Vec::with_capacity(state.registered.len());
            for entry in state.registered.drain(..) {
                if actions.contains(entry.action) {
                    kept.push(entry);
                } else {
                    // SAFETY: `entry.command` is a live `MPRemoteCommand` and `entry.token` was
                    // returned by its `addTargetWithHandler:`.
                    unsafe {
                        let (): () = msg_send![entry.command.as_ptr(), removeTarget: entry.token.as_ptr()];
                        let (): () = msg_send![entry.command.as_ptr(), setEnabled: NO];
                    }
                }
            }
            state.registered = kept;

            for action in MediaAction::ALL {
                let Some(cmd) = command_for_action(&center, action) else {
                    continue;
                };
                if !actions.contains(action) {
                    // SAFETY: `cmd` is a live `MPRemoteCommand`.
                    unsafe {
                        let (): () = msg_send![cmd.as_ptr(), setEnabled: NO];
                    }
                    continue;
                }
                match action {
                    MediaAction::SkipForward => set_preferred_interval(&cmd, intervals.forward),
                    MediaAction::SkipBackward => set_preferred_interval(&cmd, intervals.backward),
                    MediaAction::Repeat => set_current_repeat_type(&cmd, state.repeat_mode),
                    MediaAction::PlaybackRate => set_supported_playback_rates(&cmd, state.rate_range),
                    _ => {}
                }
                let already = state.registered.iter().any(|r| r.action == action);
                if !already && let Some(token) = install_handler(&cmd, action, self.sink.clone()) {
                    state.registered.push(RegisteredCommand {
                        action,
                        command: cmd.clone(),
                        token,
                    });
                }
                // SAFETY: `cmd` is a live `MPRemoteCommand`.
                unsafe {
                    let (): () = msg_send![cmd.as_ptr(), setEnabled: YES];
                }
            }
        });
    }

    fn set_now_playing(&self, metadata: Option<&NowPlaying>) {
        let mut state = lock(&self.state);
        autoreleasepool(|| {
            let artwork_changed = state.metadata.as_ref().and_then(|m| m.artwork.as_ref())
                != metadata.and_then(|m| m.artwork.as_ref());
            if artwork_changed {
                state.artwork = metadata
                    .and_then(|m| m.artwork.as_ref())
                    .and_then(build_artwork);
            }
            state.metadata = metadata.cloned();
            publish_now_playing(&state);
        });
    }

    fn set_playback(&self, playback: MediaPlayback) {
        let mut state = lock(&self.state);
        state.playback = playback;
        #[cfg(target_os = "ios")]
        {
            if playback.state == MediaPlaybackState::Stopped {
                state.ios_lease = None;
            } else if state.ios_lease.is_none() {
                state.ios_lease = crate::audio::ios::acquire_playback_session().ok();
            }
        }
        autoreleasepool(|| {
            publish_now_playing(&state);
            #[cfg(target_os = "macos")]
            publish_macos_playback_state(playback.state);
        });
    }

    fn set_repeat_mode(&self, mode: MediaRepeatMode) {
        let mut state = lock(&self.state);
        state.repeat_mode = mode;
        autoreleasepool(|| {
            if let Some(center) = shared_command_center()
                && let Some(cmd) = command_for_action(&center, MediaAction::Repeat)
            {
                set_current_repeat_type(&cmd, mode);
            }
        });
    }

    fn set_rate_range(&self, range: RateRange) {
        let mut state = lock(&self.state);
        state.rate_range = range;
        autoreleasepool(|| {
            if let Some(center) = shared_command_center()
                && let Some(cmd) = command_for_action(&center, MediaAction::PlaybackRate)
            {
                set_supported_playback_rates(&cmd, range);
            }
        });
    }
}

impl Drop for AppleBackend {
    fn drop(&mut self) {
        let mut state = lock(&self.state);
        autoreleasepool(|| {
            for entry in state.registered.drain(..) {
                // SAFETY: `entry.command` is a live `MPRemoteCommand` and `entry.token` is the
                // target token registered by `install_handler`.
                unsafe {
                    if entry.action == MediaAction::Repeat {
                        let (): () =
                            msg_send![entry.command.as_ptr(), setCurrentRepeatType: REPEAT_TYPE_OFF];
                    }
                    let (): () = msg_send![entry.command.as_ptr(), removeTarget: entry.token.as_ptr()];
                    let (): () = msg_send![entry.command.as_ptr(), setEnabled: NO];
                }
            }
            if let Some(center) = default_info_center() {
                // SAFETY: `setNowPlayingInfo:` accepts `nil` to clear published metadata.
                unsafe {
                    let nil: *const AnyObject = ptr::null();
                    let (): () = msg_send![center.as_ptr(), setNowPlayingInfo: nil];
                }
            }
            #[cfg(target_os = "macos")]
            publish_macos_playback_state(MediaPlaybackState::Stopped);
        });
    }
}

fn default_info_center() -> Option<Retained<AnyObject>> {
    let cls = lookup_class(c"MPNowPlayingInfoCenter")?;
    // SAFETY: `defaultCenter` returns the process-lifetime `MPNowPlayingInfoCenter` singleton.
    unsafe {
        let raw: *mut AnyObject = msg_send![cls, defaultCenter];
        Retained::retain_raw(raw)
    }
}

fn shared_command_center() -> Option<Retained<AnyObject>> {
    let cls = lookup_class(c"MPRemoteCommandCenter")?;
    // SAFETY: `sharedCommandCenter` returns the process-lifetime `MPRemoteCommandCenter` singleton.
    unsafe {
        let raw: *mut AnyObject = msg_send![cls, sharedCommandCenter];
        Retained::retain_raw(raw)
    }
}

fn command_for_action(center: &Retained<AnyObject>, action: MediaAction) -> Option<Retained<AnyObject>> {
    let ptr = center.as_ptr();
    // SAFETY: Every selector is a public read-only `MPRemoteCommandCenter` property returning a
    // `+0` `MPRemoteCommand *` (or subclass).
    let raw: *mut AnyObject = unsafe {
        match action {
            MediaAction::Play => msg_send![ptr, playCommand],
            MediaAction::Pause => msg_send![ptr, pauseCommand],
            MediaAction::TogglePlayPause => msg_send![ptr, togglePlayPauseCommand],
            MediaAction::Stop => msg_send![ptr, stopCommand],
            MediaAction::NextTrack => msg_send![ptr, nextTrackCommand],
            MediaAction::PreviousTrack => msg_send![ptr, previousTrackCommand],
            MediaAction::SeekTo => msg_send![ptr, changePlaybackPositionCommand],
            MediaAction::SkipForward => msg_send![ptr, skipForwardCommand],
            MediaAction::SkipBackward => msg_send![ptr, skipBackwardCommand],
            MediaAction::Repeat => msg_send![ptr, changeRepeatModeCommand],
            MediaAction::PlaybackRate => msg_send![ptr, changePlaybackRateCommand],
            MediaAction::Raise | MediaAction::Quit | MediaAction::Custom => return None,
        }
    };
    // SAFETY: `raw` is a `+0` Objective-C object pointer or null.
    unsafe { Retained::retain_raw(raw) }
}

fn set_preferred_interval(cmd: &Retained<AnyObject>, seconds: f64) {
    let Some(array_cls) = lookup_class(c"NSArray") else {
        return;
    };
    let num = NSNumber::new_f64(seconds);
    // SAFETY: `cmd` is an `MPSkipIntervalCommand`; `arrayWithObject:` returns a `+0` autoreleased
    // `NSArray<NSNumber *>` and `setPreferredIntervals:` copies it.
    unsafe {
        let arr: *mut AnyObject = msg_send![array_cls, arrayWithObject: num.as_objc_ptr()];
        if !arr.is_null() {
            let (): () = msg_send![cmd.as_ptr(), setPreferredIntervals: arr];
        }
    }
}

/// Discrete rates sampled inside `range` for `MPChangePlaybackRateCommand.supportedPlaybackRates`.
pub(super) fn discrete_playback_rates(range: RateRange) -> Vec<f32> {
    const STANDARD: &[f32] = &[0.25, 0.5, 0.75, 1.0, 1.25, 1.5, 1.75, 2.0, 2.5, 3.0, 4.0];
    const EPS: f32 = 1e-3;
    let mut out = Vec::with_capacity(STANDARD.len() + 2);
    out.push(range.min);
    for &r in STANDARD {
        if r > range.min + EPS && r < range.max - EPS {
            out.push(r);
        }
    }
    if range.max - range.min > EPS {
        out.push(range.max);
    }
    out
}

fn set_supported_playback_rates(cmd: &Retained<AnyObject>, range: RateRange) {
    let Some(array_cls) = lookup_class(c"NSMutableArray") else {
        return;
    };
    let rates = discrete_playback_rates(range);
    // SAFETY: `arrayWithCapacity:` returns a `+0` autoreleased `NSMutableArray *`, `addObject:`
    // retains each `NSNumber`, and `MPChangePlaybackRateCommand.setSupportedPlaybackRates:` is a
    // public property (iOS 7.1+ / macOS 10.12.2+) that copies the array.
    unsafe {
        let arr: *mut AnyObject = msg_send![array_cls, arrayWithCapacity: rates.len()];
        if arr.is_null() {
            return;
        }
        for rate in rates {
            let num = NSNumber::new_f32(rate);
            let (): () = msg_send![arr, addObject: num.as_objc_ptr()];
        }
        let (): () = msg_send![cmd.as_ptr(), setSupportedPlaybackRates: arr];
    }
}

#[cfg(all(target_os = "macos", test))]
pub(super) fn current_macos_supported_rate_count() -> Option<usize> {
    let center = shared_command_center()?;
    let cmd = command_for_action(&center, MediaAction::PlaybackRate)?;
    // SAFETY: `supportedPlaybackRates` is a public `NSArray<NSNumber *> *` property.
    unsafe {
        let arr: *mut AnyObject = msg_send![cmd.as_ptr(), supportedPlaybackRates];
        if arr.is_null() {
            return Some(0);
        }
        Some(msg_send![arr, count])
    }
}

fn set_current_repeat_type(cmd: &Retained<AnyObject>, mode: MediaRepeatMode) {
    let raw = mp_repeat_type(mode);
    // SAFETY: `cmd` is an `MPChangeRepeatModeCommand`; `currentRepeatType` is a public
    // `MPRepeatType` (`NSInteger`) property (iOS 8.0+ / macOS 10.12.2+).
    unsafe {
        let (): () = msg_send![cmd.as_ptr(), setCurrentRepeatType: raw];
    }
}

pub(super) const fn mp_repeat_type(mode: MediaRepeatMode) -> isize {
    match mode {
        MediaRepeatMode::Off => REPEAT_TYPE_OFF,
        MediaRepeatMode::One => REPEAT_TYPE_ONE,
        MediaRepeatMode::All => REPEAT_TYPE_ALL,
    }
}

pub(super) const fn repeat_mode_from_mp(raw: isize) -> Option<MediaRepeatMode> {
    match raw {
        REPEAT_TYPE_OFF => Some(MediaRepeatMode::Off),
        REPEAT_TYPE_ONE => Some(MediaRepeatMode::One),
        REPEAT_TYPE_ALL => Some(MediaRepeatMode::All),
        _ => None,
    }
}

#[cfg(all(target_os = "macos", test))]
pub(super) fn current_macos_repeat_type() -> Option<isize> {
    let center = shared_command_center()?;
    let cmd = command_for_action(&center, MediaAction::Repeat)?;
    // SAFETY: `MPChangeRepeatModeCommand.currentRepeatType` is a public `NSInteger` property.
    Some(unsafe { msg_send![cmd.as_ptr(), currentRepeatType] })
}

fn install_handler(
    cmd: &Retained<AnyObject>,
    action: MediaAction,
    sink: CommandSink,
) -> Option<Retained<AnyObject>> {
    let block = RcBlock::new(move |event: NonNull<AnyObject>| -> isize {
        let _ok = catch_unwind(AssertUnwindSafe(|| {
            let command = match action {
                MediaAction::Play => MediaCommand::Play,
                MediaAction::Pause => MediaCommand::Pause,
                MediaAction::TogglePlayPause => MediaCommand::TogglePlayPause,
                MediaAction::Stop => MediaCommand::Stop,
                MediaAction::NextTrack => MediaCommand::NextTrack,
                MediaAction::PreviousTrack => MediaCommand::PreviousTrack,
                MediaAction::SeekTo => {
                    // SAFETY: `changePlaybackPositionCommand` passes an
                    // `MPChangePlaybackPositionCommandEvent` whose `positionTime` is `NSTimeInterval`.
                    let pos: f64 = unsafe { msg_send![event.as_ptr(), positionTime] };
                    MediaCommand::SeekTo(pos)
                }
                MediaAction::SkipForward => {
                    // SAFETY: `skipForwardCommand` passes an `MPSkipIntervalCommandEvent` whose
                    // `interval` is `NSTimeInterval`.
                    let secs: f64 = unsafe { msg_send![event.as_ptr(), interval] };
                    MediaCommand::SkipForward(Some(secs))
                }
                MediaAction::SkipBackward => {
                    // SAFETY: `skipBackwardCommand` passes an `MPSkipIntervalCommandEvent` whose
                    // `interval` is `NSTimeInterval`.
                    let secs: f64 = unsafe { msg_send![event.as_ptr(), interval] };
                    MediaCommand::SkipBackward(Some(secs))
                }
                MediaAction::Repeat => {
                    // SAFETY: `changeRepeatModeCommand` passes an `MPChangeRepeatModeCommandEvent`
                    // whose `repeatType` is `MPRepeatType` (`NSInteger`).
                    let raw: isize = unsafe { msg_send![event.as_ptr(), repeatType] };
                    let Some(mode) = repeat_mode_from_mp(raw) else {
                        return;
                    };
                    MediaCommand::SetRepeatMode(mode)
                }
                MediaAction::PlaybackRate => {
                    // SAFETY: `changePlaybackRateCommand` passes an
                    // `MPChangePlaybackRateCommandEvent` whose `playbackRate` is `float` (`f32`).
                    let rate: f32 = unsafe { msg_send![event.as_ptr(), playbackRate] };
                    if rate == 0.0 {
                        sink.push_or_toggle(MediaCommand::Pause);
                        return;
                    }
                    MediaCommand::SetPlaybackRate(rate)
                }
                MediaAction::Raise | MediaAction::Quit | MediaAction::Custom => return,
            };
            sink.push(command);
        }));
        COMMAND_STATUS_SUCCESS
    });
    // SAFETY: `addTargetWithHandler:` copies `block` (which captures only `Send + Sync + 'static`
    // `CommandSink` and `MediaAction`) and returns a `+0` opaque target token.
    unsafe {
        let token: *mut AnyObject = msg_send![cmd.as_ptr(), addTargetWithHandler: block.as_ptr()];
        Retained::retain_raw(token)
    }
}

fn publish_now_playing(state: &AppleState) {
    let Some(center) = default_info_center() else {
        return;
    };
    if state.metadata.is_none() && state.playback.state == MediaPlaybackState::Stopped {
        // SAFETY: `setNowPlayingInfo:` accepts `nil` to clear metadata.
        unsafe {
            let nil: *const AnyObject = ptr::null();
            let (): () = msg_send![center.as_ptr(), setNowPlayingInfo: nil];
        }
        return;
    }

    let dict = NSMutableDictionary::with_capacity(12);
    // SAFETY: Every `MPMediaItemProperty*` and `MPNowPlayingInfoProperty*` constant is an
    // immutable `NSString *` exported by `MediaPlayer.framework`, and every value is a valid
    // non-null Objective-C object retained by `NSMutableDictionary`.
    unsafe {
        if let Some(meta) = &state.metadata {
            if let Some(title) = &meta.title {
                let s = NSString::from_str(title);
                put_obj(&dict, s.as_objc_ptr(), MPMediaItemPropertyTitle);
            }
            if let Some(artist) = &meta.artist {
                let s = NSString::from_str(artist);
                put_obj(&dict, s.as_objc_ptr(), MPMediaItemPropertyArtist);
            }
            if let Some(album) = &meta.album {
                let s = NSString::from_str(album);
                put_obj(&dict, s.as_objc_ptr(), MPMediaItemPropertyAlbumTitle);
            }
            if let Some(album_artist) = &meta.album_artist {
                let s = NSString::from_str(album_artist);
                put_obj(&dict, s.as_objc_ptr(), MPMediaItemPropertyAlbumArtist);
            }
            if let Some(duration) = meta.duration {
                let n = NSNumber::new_f64(duration);
                put_obj(&dict, n.as_objc_ptr(), MPMediaItemPropertyPlaybackDuration);
            }
            if let Some(track) = meta.track_number {
                let n = NSNumber::new_u32(track);
                put_obj(&dict, n.as_objc_ptr(), MPMediaItemPropertyAlbumTrackNumber);
            }
            if let Some(idx) = meta.queue_index {
                let n = NSNumber::new_u32(idx);
                put_obj(&dict, n.as_objc_ptr(), MPNowPlayingInfoPropertyPlaybackQueueIndex);
            }
            if let Some(count) = meta.queue_count {
                let n = NSNumber::new_u32(count);
                put_obj(&dict, n.as_objc_ptr(), MPNowPlayingInfoPropertyPlaybackQueueCount);
            }
            if let Some(artwork) = &state.artwork {
                put_obj(&dict, artwork.as_ptr(), MPMediaItemPropertyArtwork);
            }
        }
        let elapsed = NSNumber::new_f64(state.playback.position);
        put_obj(&dict, elapsed.as_objc_ptr(), MPNowPlayingInfoPropertyElapsedPlaybackTime);
        let rate = NSNumber::new_f64(state.playback.effective_rate());
        put_obj(&dict, rate.as_objc_ptr(), MPNowPlayingInfoPropertyPlaybackRate);
        let default_rate = NSNumber::new_f64(f64::from(state.playback.rate));
        put_obj(&dict, default_rate.as_objc_ptr(), MPNowPlayingInfoPropertyDefaultPlaybackRate);

        let (): () = msg_send![center.as_ptr(), setNowPlayingInfo: dict.as_objc_ptr()];
    }
}

/// # Safety
/// `value` and `key` must be valid, non-null Objective-C objects (`key` conforming to `NSCopying`).
unsafe fn put_obj(dict: &NSMutableDictionary, value: *const AnyObject, key: *const AnyObject) {
    if value.is_null() || key.is_null() {
        return;
    }
    // SAFETY: caller guarantees `value` and `key` are valid Objective-C objects.
    unsafe {
        let (): () = msg_send![dict.as_objc_ptr(), setObject: value, forKey: key];
    }
}

#[cfg(target_os = "macos")]
pub(super) const fn macos_playback_state(state: MediaPlaybackState) -> usize {
    match state {
        // Report buffering as playing (with `MPNowPlayingInfoPropertyPlaybackRate` = 0.0) so Now
        // Playing keeps the pause button, routes play/pause to pause, and freezes the clock.
        MediaPlaybackState::Playing | MediaPlaybackState::Buffering => PLAYBACK_STATE_PLAYING,
        MediaPlaybackState::Paused => PLAYBACK_STATE_PAUSED,
        MediaPlaybackState::Stopped => PLAYBACK_STATE_STOPPED,
    }
}

#[cfg(all(target_os = "macos", test))]
pub(super) fn current_macos_playback_state() -> Option<usize> {
    let center = default_info_center()?;
    // SAFETY: `MPNowPlayingInfoCenter.playbackState` is a public macOS 10.12.2+ `NSUInteger` property.
    Some(unsafe { msg_send![center.as_ptr(), playbackState] })
}

#[cfg(target_os = "macos")]
fn publish_macos_playback_state(state: MediaPlaybackState) {
    let Some(center) = default_info_center() else {
        return;
    };
    let raw = macos_playback_state(state);
    // SAFETY: `MPNowPlayingInfoCenter.playbackState` is a public macOS 10.12.2+ `NSUInteger` property.
    unsafe {
        let (): () = msg_send![center.as_ptr(), setPlaybackState: raw];
    }
}

fn build_artwork(artwork: &MediaArtwork) -> Option<Retained<AnyObject>> {
    let MediaArtwork::Bytes { data, .. } = artwork else {
        return None;
    };
    if data.is_empty() || data.len() > MAX_ARTWORK_BYTES {
        return None;
    }
    let artwork_cls = lookup_class(c"MPMediaItemArtwork")?;
    let ns_data = NSData::with_bytes(data);
    #[cfg(target_os = "macos")]
    let image = {
        let img_cls = lookup_class(c"NSImage")?;
        // SAFETY: `[[NSImage alloc] initWithData:]` returns a `+1` retained `NSImage *` or `nil`.
        unsafe {
            let alloc: *mut AnyObject = msg_send![img_cls, alloc];
            let raw: *mut AnyObject = msg_send![alloc, initWithData: ns_data.as_objc_ptr()];
            Retained::from_retained(raw)?
        }
    };
    #[cfg(target_os = "ios")]
    let image = {
        let img_cls = lookup_class(c"UIImage")?;
        // SAFETY: `[UIImage imageWithData:]` returns a `+0` autoreleased `UIImage *` or `nil`.
        unsafe {
            let raw: *mut AnyObject = msg_send![img_cls, imageWithData: ns_data.as_objc_ptr()];
            Retained::retain_raw(raw)?
        }
    };
    // SAFETY: Both `NSImage` and `UIImage` expose `size` returning `CGSize` / `NSSize`.
    let size: NSSize = unsafe { msg_send![image.as_ptr(), size] };
    if !size.width.is_finite() || !size.height.is_finite() || size.width <= 0.0 || size.height <= 0.0 {
        return None;
    }
    let handler = RcBlock::new(move |_requested: NSSize| -> *mut AnyObject {
        // SAFETY: `image` is retained by this block; returning `[[image retain] autorelease]`
        // obeys the Objective-C `+0` autoreleased block return convention even if the block is
        // released before the caller finishes reading the image.
        unsafe {
            let retained: *mut AnyObject = msg_send![image.as_ptr(), retain];
            msg_send![retained, autorelease]
        }
    });
    // SAFETY: `[[MPMediaItemArtwork alloc] initWithBoundsSize:requestHandler:]` is public on
    // macOS 10.13.2+ and iOS 10.0+ and returns a `+1` retained `MPMediaItemArtwork *`.
    unsafe {
        let alloc: *mut AnyObject = msg_send![artwork_cls, alloc];
        let raw: *mut AnyObject = msg_send![
            alloc,
            initWithBoundsSize: size,
            requestHandler: handler.as_ptr()
        ];
        Retained::from_retained(raw)
    }
}

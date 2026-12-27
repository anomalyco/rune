//! iOS Core Audio / AudioToolbox (`AudioQueueNewOutput`) audio output backend behind
//! [`SinkDevice`](super::SinkDevice).
//!
//! Activates `AVAudioSession` in `AVAudioSessionCategoryPlayback` without downgrading an active
//! `AVAudioSessionCategoryPlayAndRecord` voice session, reference-counts active playback leases so
//! the session deactivates cleanly on final drop or open failure without disturbing voice,
//! negotiates sample rate and channel count from `AVAudioSession`, feeds `IOBufferDuration` and
//! `outputLatency` into [`CoreAudioOutputTiming`] / [`super::coreaudio::plan_coreaudio_pool_for`],
//! opens a shared [`super::apple`] `AudioQueue` output sink, and registers `NSNotificationCenter`
//! observers for route changes, interruptions, and media-services resets (unregistered cleanly on
//! `Drop`).

#![allow(unsafe_code)]

use super::apple::{QueueSignal, RebindReason, open_audio_queue};
use super::coreaudio::{CoreAudioOutputTiming, IOS_AUDIO_QUEUE_BUFFERS, timing_from_ios_session};
use super::{
    AudioOutputError, MAX_CHANNELS, MAX_SAMPLE_RATE, MIN_CHANNELS, MIN_SAMPLE_RATE, OpenedSink,
    ReopenSpec,
};
use rune_objc::foundation::{
    NSError, NSNotification, NSNotificationBlock, NSNotificationCenter, NSNumber, NSString,
};
use rune_objc::{
    AnyObject, BOOL, NO, RcBlock, Retained, YES, autoreleasepool, from_objc_bool, lookup_class,
    msg_send,
};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::ptr::{self, NonNull};

/// `AVAudioSessionSetActiveOptionNotifyOthersOnDeactivation`.
const NOTIFY_OTHERS_ON_DEACTIVATION: usize = 1;

/// `AVAudioSessionInterruptionTypeBegan` (`Ended` is `0`).
const INTERRUPTION_TYPE_BEGAN: usize = 1;
/// `AVAudioSessionInterruptionTypeEnded`.
const INTERRUPTION_TYPE_ENDED: usize = 0;
/// `AVAudioSessionInterruptionOptionShouldResume`.
const INTERRUPTION_OPTION_SHOULD_RESUME: usize = 1;

// Declared directly so iOS audio output compiles even when the optional `ios-media` feature
// (`rune-objc/av-foundation`) is disabled.
#[link(name = "AVFoundation", kind = "framework")]
unsafe extern "C" {
    static AVAudioSessionCategoryPlayback: *const AnyObject;
    static AVAudioSessionCategoryPlayAndRecord: *const AnyObject;
    static AVAudioSessionModeDefault: *const AnyObject;
    static AVAudioSessionInterruptionNotification: *const AnyObject;
    static AVAudioSessionInterruptionTypeKey: *const AnyObject;
    static AVAudioSessionInterruptionOptionKey: *const AnyObject;
    static AVAudioSessionRouteChangeNotification: *const AnyObject;
    static AVAudioSessionRouteChangeReasonKey: *const AnyObject;
    static AVAudioSessionMediaServicesWereResetNotification: *const AnyObject;
}

/// Whether this backend can open real OS audio devices.
pub(super) const IS_SUPPORTED: bool = true;

struct IosSessionInfo {
    timing: CoreAudioOutputTiming,
    output_channels: u16,
}

/// RAII lease on an activated iOS playback `AVAudioSession`. Deactivates the shared session with
/// `NotifyOthersOnDeactivation` when the final lease drops (including on `AudioQueue` open
/// failure), unless an active voice session (`PlayAndRecord`) owns the category.
pub(crate) struct IosSessionLease {
    _private: (),
}

impl Drop for IosSessionLease {
    fn drop(&mut self) {
        let mut active = rune_core::ios_audio_session::lock();
        *active = active.saturating_sub(1);
        if *active == 0 {
            deactivate_playback_session();
        }
    }
}

/// Owns iOS `NSNotificationCenter` observer tokens for a live `AudioQueue` output sink and
/// unregisters every token synchronously on `Drop`.
struct IosSessionObservers {
    observers: Vec<Retained<AnyObject>>,
}

// SAFETY: `IosSessionObservers` is owned exclusively by `CoreAudioSink` on the single audio output
// worker thread, and `NSNotificationCenter` observer registration/removal is thread-safe on iOS.
unsafe impl Send for IosSessionObservers {}

impl IosSessionObservers {
    fn new(signal: QueueSignal) -> Self {
        let mut observers = Vec::with_capacity(3);
        autoreleasepool(|| {
            if lookup_class(c"NSNotificationCenter").is_none() {
                return;
            }
            let center = NSNotificationCenter::default_center();

            // Interruptions (phone calls, Siri, alarms, OS background suspension).
            {
                let sig = signal.clone();
                let block = RcBlock::new(move |note: NonNull<NSNotification>| {
                    let _ok = catch_unwind(AssertUnwindSafe(|| {
                        // SAFETY: `AVAudioSessionInterruptionTypeKey` and `OptionKey` are immutable
                        // static `NSString *` constants exported by AVFoundation.
                        let (kind, opts) = unsafe {
                            (
                                notification_uint(note, AVAudioSessionInterruptionTypeKey),
                                notification_uint(note, AVAudioSessionInterruptionOptionKey)
                                    .unwrap_or(0),
                            )
                        };
                        match kind {
                            Some(INTERRUPTION_TYPE_BEGAN) => sig.interruption_began(),
                            Some(INTERRUPTION_TYPE_ENDED) => {
                                sig.interruption_ended(
                                    (opts & INTERRUPTION_OPTION_SHOULD_RESUME) != 0,
                                );
                            }
                            _ => {}
                        }
                    }))
                    .is_ok();
                });
                // SAFETY: `AVAudioSessionInterruptionNotification` is an immutable static
                // `NSString *`, and `block` captures only sendable `QueueSignal`.
                if let Some(tok) =
                    unsafe { add_observer(&center, AVAudioSessionInterruptionNotification, &block) }
                {
                    observers.push(tok);
                }
            }

            // Route changes (headphones, AirPods, Bluetooth, AirPlay, speaker override, route
            // config change `8`). Ignore `CategoryChange` (`3`) to avoid rebinding on our own
            // `setCategory:` call.
            {
                let sig = signal.clone();
                let block = RcBlock::new(move |note: NonNull<NSNotification>| {
                    let _ok = catch_unwind(AssertUnwindSafe(|| {
                        // SAFETY: `AVAudioSessionRouteChangeReasonKey` is an immutable static
                        // `NSString *` constant exported by AVFoundation.
                        let reason =
                            unsafe { notification_uint(note, AVAudioSessionRouteChangeReasonKey) };
                        if matches!(reason, Some(1 | 2 | 4 | 6 | 8)) {
                            sig.request_rebind(RebindReason::RouteChanged);
                        }
                    }))
                    .is_ok();
                });
                // SAFETY: `AVAudioSessionRouteChangeNotification` is an immutable static
                // `NSString *`, and `block` captures only sendable `QueueSignal`.
                if let Some(tok) =
                    unsafe { add_observer(&center, AVAudioSessionRouteChangeNotification, &block) }
                {
                    observers.push(tok);
                }
            }

            // Media services reset (`mediaserverd` restart requires rebuilding the `AudioQueue`).
            {
                let sig = signal;
                let block = RcBlock::new(move |_note: NonNull<NSNotification>| {
                    let _ok = catch_unwind(AssertUnwindSafe(|| {
                        sig.request_rebind(RebindReason::MediaServicesReset);
                    }))
                    .is_ok();
                });
                // SAFETY: `AVAudioSessionMediaServicesWereResetNotification` is an immutable
                // static `NSString *`, and `block` captures only sendable `QueueSignal`.
                if let Some(tok) = unsafe {
                    add_observer(&center, AVAudioSessionMediaServicesWereResetNotification, &block)
                } {
                    observers.push(tok);
                }
            }
        });
        Self { observers }
    }
}

impl Drop for IosSessionObservers {
    fn drop(&mut self) {
        autoreleasepool(|| {
            if lookup_class(c"NSNotificationCenter").is_none() {
                return;
            }
            let center = NSNotificationCenter::default_center();
            for token in self.observers.drain(..) {
                center.remove_observer(&token);
            }
        });
    }
}

/// Drops `NSNotificationCenter` observers first, then releases the refcounted `AVAudioSession`
/// lease (after `CoreAudioSink::drop` has stopped and disposed the `AudioQueue`).
struct IosSessionGuard {
    _observers: IosSessionObservers,
    _lease: IosSessionLease,
}

/// # Safety
/// `name` must be null or a valid `NSString *`, and any state captured by `block` must be safe to
/// invoke concurrently from arbitrary notification-posting threads.
unsafe fn add_observer(
    center: &NSNotificationCenter,
    name: *const AnyObject,
    block: &NSNotificationBlock,
) -> Option<Retained<AnyObject>> {
    // SAFETY: caller guarantees `name` is null or a valid `NSString *`.
    let name = unsafe { NSString::retain_ptr(name) }?;
    // SAFETY: `center` is `NSNotificationCenter.defaultCenter`, `name` is a valid `NSString`, and
    // `block` is copied by Foundation until `remove_observer` in `IosSessionObservers::drop`.
    Some(unsafe { center.add_observer_for_name(Some(&name), None, None, block) })
}

/// # Safety
/// `note` must point to a live `NSNotification`, and `key` must be null or a valid `NSString *`.
unsafe fn notification_uint(note: NonNull<NSNotification>, key: *const AnyObject) -> Option<usize> {
    // SAFETY: caller guarantees `note` is a live `NSNotification`.
    let info = unsafe { note.as_ref() }.user_info()?;
    // SAFETY: caller guarantees `key` is null or a valid `NSString *`.
    let val = unsafe { info.object_for_key(key) }?;
    // SAFETY: `AVAudioSession` numeric notification keys map to `NSNumber` objects.
    let number = unsafe { &*val.as_ptr().cast::<NSNumber>() };
    Some(number.unsigned_integer_value())
}

/// # Safety
/// `err` must be null or a valid autoreleased `NSError *`.
unsafe fn error_message(err: *mut NSError) -> String {
    // SAFETY: caller guarantees `err` is null or a valid autoreleased `NSError *`.
    unsafe { Retained::retain_raw(err) }
        .map_or_else(|| "unknown error".to_owned(), |e| e.localized_description().to_string())
}

/// # Safety
/// `session` must be the live `AVAudioSession.sharedInstance`.
unsafe fn is_play_and_record_category(session: &AnyObject) -> bool {
    // SAFETY: `category` returns a `+0` autoreleased `NSString *` (or null).
    let raw: *const AnyObject = unsafe { msg_send![session, category] };
    // SAFETY: `raw` is null or a valid `NSString *`.
    let Some(cat) = (unsafe { NSString::retain_ptr(raw) }) else {
        return false;
    };
    // SAFETY: `AVAudioSessionCategoryPlayAndRecord` is an immutable static `NSString *`.
    let play_and_record = unsafe { AVAudioSessionCategoryPlayAndRecord };
    // SAFETY: `cat` and `play_and_record` are valid `NSString *` objects.
    let eq: BOOL = unsafe { msg_send![&cat, isEqualToString: play_and_record] };
    from_objc_bool(eq)
}

fn deactivate_playback_session() {
    autoreleasepool(|| {
        let Some(cls) = lookup_class(c"AVAudioSession") else {
            return;
        };
        // SAFETY: `AVAudioSession.sharedInstance` is a process-lifetime singleton; avoid
        // deactivating while a duplex voice session (`PlayAndRecord`) is active.
        unsafe {
            let raw: *mut AnyObject = msg_send![cls, sharedInstance];
            let Some(session) = Retained::retain_raw(raw) else {
                return;
            };
            if is_play_and_record_category(&session) {
                return;
            }
            let mut err: *mut NSError = ptr::null_mut();
            let _ok: BOOL = msg_send![
                &session,
                setActive: NO,
                withOptions: NOTIFY_OTHERS_ON_DEACTIVATION,
                error: &raw mut err
            ];
        }
    });
}

fn activate_and_query_session(
    spec: &ReopenSpec,
) -> Result<(IosSessionInfo, IosSessionLease), AudioOutputError> {
    let mut active = rune_core::ios_audio_session::lock();
    let info = autoreleasepool(|| {
        let cls = lookup_class(c"AVAudioSession").ok_or_else(|| {
            AudioOutputError::OpenFailed("AVAudioSession class is unavailable".to_owned())
        })?;
        // SAFETY: `AVAudioSession.sharedInstance` is a process-lifetime singleton and its
        // category, activation, and timing selectors match AVFAudio's Objective-C signatures.
        unsafe {
            let raw: *mut AnyObject = msg_send![cls, sharedInstance];
            let session = Retained::retain_raw(raw).ok_or_else(|| {
                AudioOutputError::OpenFailed("AVAudioSession sharedInstance returned nil".to_owned())
            })?;
            if !is_play_and_record_category(&session) {
                let mut err: *mut NSError = ptr::null_mut();
                let ok: BOOL = msg_send![
                    &session,
                    setCategory: AVAudioSessionCategoryPlayback,
                    mode: AVAudioSessionModeDefault,
                    options: 0usize,
                    error: &raw mut err
                ];
                if !from_objc_bool(ok) {
                    return Err(AudioOutputError::OpenFailed(format!(
                        "AVAudioSession setCategory failed: {}",
                        error_message(err)
                    )));
                }
                if !spec.negotiate_format {
                    let mut rate_err: *mut NSError = ptr::null_mut();
                    let _rate_ok: BOOL = msg_send![
                        &session,
                        setPreferredSampleRate: f64::from(spec.sample_rate),
                        error: &raw mut rate_err
                    ];
                }
            }
            let mut active_err: *mut NSError = ptr::null_mut();
            let active_ok: BOOL = msg_send![&session, setActive: YES, error: &raw mut active_err];
            if !from_objc_bool(active_ok) {
                return Err(AudioOutputError::OpenFailed(format!(
                    "AVAudioSession setActive failed: {}",
                    error_message(active_err)
                )));
            }
            let sample_rate: f64 = msg_send![&session, sampleRate];
            let io_buffer_duration: f64 = msg_send![&session, IOBufferDuration];
            let output_latency: f64 = msg_send![&session, outputLatency];
            let raw_channels: isize = msg_send![&session, outputNumberOfChannels];
            let output_channels = if raw_channels <= 0 {
                0
            } else {
                usize::try_from(raw_channels)
                    .unwrap_or(0)
                    .min(usize::from(u16::MAX)) as u16
            };
            Ok(IosSessionInfo {
                timing: timing_from_ios_session(sample_rate, io_buffer_duration, output_latency),
                output_channels,
            })
        }
    })?;
    *active += 1;
    drop(active);
    Ok((info, IosSessionLease { _private: () }))
}

/// Acquires a shared, reference-counted `AVAudioSessionCategoryPlayback` lease without
/// downgrading an active `AVAudioSessionCategoryPlayAndRecord` voice session.
pub(crate) fn acquire_playback_session() -> Result<IosSessionLease, String> {
    let mut active = rune_core::ios_audio_session::lock();
    autoreleasepool(|| {
        let cls = lookup_class(c"AVAudioSession")
            .ok_or_else(|| "AVAudioSession class is unavailable".to_owned())?;
        // SAFETY: `AVAudioSession.sharedInstance` is a process-lifetime singleton and its
        // category and activation selectors match AVFAudio's Objective-C signatures.
        unsafe {
            let raw: *mut AnyObject = msg_send![cls, sharedInstance];
            let session = Retained::retain_raw(raw)
                .ok_or_else(|| "AVAudioSession sharedInstance returned nil".to_owned())?;
            if !is_play_and_record_category(&session) {
                let mut err: *mut NSError = ptr::null_mut();
                let ok: BOOL = msg_send![
                    &session,
                    setCategory: AVAudioSessionCategoryPlayback,
                    mode: AVAudioSessionModeDefault,
                    options: 0usize,
                    error: &raw mut err
                ];
                if !from_objc_bool(ok) {
                    return Err(format!(
                        "AVAudioSession setCategory failed: {}",
                        error_message(err)
                    ));
                }
            }
            let mut active_err: *mut NSError = ptr::null_mut();
            let active_ok: BOOL = msg_send![&session, setActive: YES, error: &raw mut active_err];
            if !from_objc_bool(active_ok) {
                return Err(format!(
                    "AVAudioSession setActive failed: {}",
                    error_message(active_err)
                ));
            }
            Ok(())
        }
    })?;
    *active += 1;
    drop(active);
    Ok(IosSessionLease { _private: () })
}

/// Attempts to reactivate the shared iOS `AVAudioSession` after an interruption without tearing
/// down the live `AudioQueue` first. Returns `true` if iOS granted activation and `false` if
/// another higher-priority session still holds audio (so the caller can remain `Interrupted`).
pub(super) fn try_reactivate_session() -> bool {
    let _active = rune_core::ios_audio_session::lock();
    autoreleasepool(|| {
        let Some(cls) = lookup_class(c"AVAudioSession") else {
            return false;
        };
        // SAFETY: `AVAudioSession.sharedInstance` is a process-lifetime singleton and
        // `setActive:error:` matches AVFAudio's Objective-C signature.
        unsafe {
            let raw: *mut AnyObject = msg_send![cls, sharedInstance];
            let Some(session) = Retained::retain_raw(raw) else {
                return false;
            };
            let mut err: *mut NSError = ptr::null_mut();
            let ok: BOOL = msg_send![&session, setActive: YES, error: &raw mut err];
            from_objc_bool(ok)
        }
    })
}

/// Opens a Core Audio / AudioToolbox output queue backed by the shared iOS `AVAudioSession`.
pub(super) fn open(spec: &ReopenSpec) -> Result<OpenedSink, AudioOutputError> {
    if let Some(id) = spec.device_id.as_deref() {
        return Err(AudioOutputError::DeviceNotFound(id.to_owned()));
    }
    let (session, lease) = activate_and_query_session(spec)?;

    let (mut rate, mut channels) = (spec.sample_rate, spec.channels);
    if spec.negotiate_format {
        if (MIN_SAMPLE_RATE..=MAX_SAMPLE_RATE).contains(&session.timing.nominal_sample_rate) {
            rate = session.timing.nominal_sample_rate;
        }
        if (MIN_CHANNELS..=MAX_CHANNELS).contains(&session.output_channels) {
            channels = session.output_channels;
        } else if session.output_channels > MAX_CHANNELS {
            channels = MAX_CHANNELS;
        }
    }

    open_audio_queue(spec, rate, channels, session.timing, IOS_AUDIO_QUEUE_BUFFERS, move |signal| {
        let observers = IosSessionObservers::new(signal);
        Some(Box::new(IosSessionGuard {
            _observers: observers,
            _lease: lease,
        }) as Box<dyn Send>)
    })
}

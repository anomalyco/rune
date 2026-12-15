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
use block2::RcBlock;
use objc2::msg_send;
use objc2::rc::{Retained, autoreleasepool};
use objc2::runtime::{AnyClass, AnyObject, Bool};
use objc2_foundation::{NSError, NSString};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::ptr;
use std::sync::{Mutex, PoisonError};

/// `AVAudioSessionSetActiveOptionNotifyOthersOnDeactivation`.
const NOTIFY_OTHERS_ON_DEACTIVATION: usize = 1;

/// `AVAudioSessionInterruptionTypeBegan` (`Ended` is `0`).
const INTERRUPTION_TYPE_BEGAN: usize = 1;
/// `AVAudioSessionInterruptionTypeEnded`.
const INTERRUPTION_TYPE_ENDED: usize = 0;
/// `AVAudioSessionInterruptionOptionShouldResume`.
const INTERRUPTION_OPTION_SHOULD_RESUME: usize = 1;

#[link(name = "AVFoundation", kind = "framework")]
unsafe extern "C" {
    static AVAudioSessionCategoryPlayback: &'static NSString;
    static AVAudioSessionCategoryPlayAndRecord: &'static NSString;
    static AVAudioSessionModeDefault: &'static NSString;
    static AVAudioSessionInterruptionNotification: &'static NSString;
    static AVAudioSessionInterruptionTypeKey: &'static NSString;
    static AVAudioSessionInterruptionOptionKey: &'static NSString;
    static AVAudioSessionRouteChangeNotification: &'static NSString;
    static AVAudioSessionRouteChangeReasonKey: &'static NSString;
    static AVAudioSessionMediaServicesWereResetNotification: &'static NSString;
}

/// Whether this backend can open real OS audio devices.
pub(super) const IS_SUPPORTED: bool = true;

/// Reference count of live iOS `AudioOutput` sinks holding a playback session activation.
/// Serialized by a mutex so activation and final deactivation cannot interleave across opens,
/// rebinds, and drops.
static ACTIVE_PLAYBACK_SESSIONS: Mutex<usize> = Mutex::new(0);

struct IosSessionInfo {
    timing: CoreAudioOutputTiming,
    output_channels: u16,
}

/// RAII lease on an activated iOS playback `AVAudioSession`. Deactivates the shared session with
/// `NotifyOthersOnDeactivation` when the final lease drops (including on `AudioQueue` open
/// failure), unless an active voice session (`PlayAndRecord`) owns the category.
struct IosSessionLease {
    _private: (),
}

impl Drop for IosSessionLease {
    fn drop(&mut self) {
        let mut active = ACTIVE_PLAYBACK_SESSIONS
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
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
        autoreleasepool(|_| {
            let Some(center_cls) = AnyClass::get(c"NSNotificationCenter") else {
                return;
            };
            // SAFETY: `NSNotificationCenter.defaultCenter` is a process-lifetime singleton.
            let center: Retained<AnyObject> = unsafe { msg_send![center_cls, defaultCenter] };

            // Interruptions (phone calls, Siri, alarms, OS background suspension).
            {
                let sig = signal.clone();
                let block = RcBlock::new(move |note: *mut AnyObject| {
                    let _ok = catch_unwind(AssertUnwindSafe(|| {
                        // SAFETY: `AVAudioSessionInterruptionTypeKey` and `OptionKey` are immutable
                        // static `NSString` constants exported by AVFoundation.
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
                // SAFETY: `AVAudioSessionInterruptionNotification` is an immutable static `NSString`.
                let name = unsafe { AVAudioSessionInterruptionNotification };
                if let Some(tok) = add_observer(&center, name, &block) {
                    observers.push(tok);
                }
            }

            // Route changes (headphones, AirPods, Bluetooth, AirPlay, speaker override, route
            // config change `8`). Ignore `CategoryChange` (`3`) to avoid rebinding on our own
            // `setCategory:` call.
            {
                let sig = signal.clone();
                let block = RcBlock::new(move |note: *mut AnyObject| {
                    let _ok = catch_unwind(AssertUnwindSafe(|| {
                        // SAFETY: `AVAudioSessionRouteChangeReasonKey` is an immutable static
                        // `NSString` constant exported by AVFoundation.
                        let reason =
                            unsafe { notification_uint(note, AVAudioSessionRouteChangeReasonKey) };
                        if matches!(reason, Some(1 | 2 | 4 | 6 | 8)) {
                            sig.request_rebind(RebindReason::RouteChanged);
                        }
                    }))
                    .is_ok();
                });
                // SAFETY: `AVAudioSessionRouteChangeNotification` is an immutable static `NSString`.
                let name = unsafe { AVAudioSessionRouteChangeNotification };
                if let Some(tok) = add_observer(&center, name, &block) {
                    observers.push(tok);
                }
            }

            // Media services reset (`mediaserverd` restart requires rebuilding the `AudioQueue`).
            {
                let sig = signal;
                let block = RcBlock::new(move |_note: *mut AnyObject| {
                    let _ok = catch_unwind(AssertUnwindSafe(|| {
                        sig.request_rebind(RebindReason::MediaServicesReset);
                    }))
                    .is_ok();
                });
                // SAFETY: `AVAudioSessionMediaServicesWereResetNotification` is an immutable
                // static `NSString`.
                let name = unsafe { AVAudioSessionMediaServicesWereResetNotification };
                if let Some(tok) = add_observer(&center, name, &block) {
                    observers.push(tok);
                }
            }
        });
        Self { observers }
    }
}

impl Drop for IosSessionObservers {
    fn drop(&mut self) {
        autoreleasepool(|_| {
            let Some(center_cls) = AnyClass::get(c"NSNotificationCenter") else {
                return;
            };
            // SAFETY: Removes every observer token previously returned by `add_observer`.
            unsafe {
                let center: Retained<AnyObject> = msg_send![center_cls, defaultCenter];
                for token in self.observers.drain(..) {
                    let _: () = msg_send![&*center, removeObserver: &*token];
                }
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

fn add_observer(
    center: &AnyObject,
    name: &NSString,
    block: &RcBlock<dyn Fn(*mut AnyObject)>,
) -> Option<Retained<AnyObject>> {
    // SAFETY: `center` is `NSNotificationCenter.defaultCenter`, `name` is a valid `NSString`,
    // `object`/`queue` are null (deliver on posting thread for any sender), and `block` is copied
    // by Foundation until `removeObserver:` in `IosSessionObservers::drop`.
    unsafe {
        msg_send![
            center,
            addObserverForName: name,
            object: ptr::null::<AnyObject>(),
            queue: ptr::null::<AnyObject>(),
            usingBlock: &**block
        ]
    }
}

/// # Safety
/// `note` must be null or a valid `NSNotification` pointer.
unsafe fn notification_uint(note: *mut AnyObject, key: &NSString) -> Option<usize> {
    if note.is_null() {
        return None;
    }
    // SAFETY: `note` was checked non-null above and is a live `NSNotification` delivered by
    // `NSNotificationCenter`.
    let note = unsafe { &*note };
    // SAFETY: `userInfo` returns a nullable `NSDictionary` on `NSNotification`.
    let info: Option<Retained<AnyObject>> = unsafe { msg_send![note, userInfo] };
    let info = info?;
    // SAFETY: `info` is an `NSDictionary` and `key` is a valid `NSString`.
    let val: Option<Retained<AnyObject>> = unsafe { msg_send![&*info, objectForKey: key] };
    let val = val?;
    // SAFETY: `AVAudioSession` numeric notification keys map to `NSNumber` objects.
    let number: usize = unsafe { msg_send![&*val, unsignedIntegerValue] };
    Some(number)
}

/// # Safety
/// `session` must be the live `AVAudioSession.sharedInstance`.
unsafe fn is_play_and_record_category(session: &AnyObject) -> bool {
    // SAFETY: `category` returns the current `AVAudioSessionCategory` (`NSString`).
    let current_category: Option<Retained<NSString>> = unsafe { msg_send![session, category] };
    // SAFETY: `AVAudioSessionCategoryPlayAndRecord` is an immutable static `NSString` constant.
    let play_and_record: &NSString = unsafe { AVAudioSessionCategoryPlayAndRecord };
    match current_category.as_deref() {
        Some(cat) => {
            // SAFETY: Both `cat` and `play_and_record` are valid `NSString` references.
            let eq: Bool = unsafe { msg_send![cat, isEqualToString: play_and_record] };
            eq.as_bool()
        }
        None => false,
    }
}

fn deactivate_playback_session() {
    autoreleasepool(|_| {
        let Some(cls) = AnyClass::get(c"AVAudioSession") else {
            return;
        };
        // SAFETY: `AVAudioSession.sharedInstance` is a process-lifetime singleton; avoid
        // deactivating while a duplex voice session (`PlayAndRecord`) is active.
        unsafe {
            let session: Retained<AnyObject> = msg_send![cls, sharedInstance];
            if is_play_and_record_category(&session) {
                return;
            }
            let res: Result<(), Retained<NSError>> = msg_send![
                &*session,
                setActive: Bool::NO,
                withOptions: NOTIFY_OTHERS_ON_DEACTIVATION,
                error: _
            ];
            let _ok = res.is_ok();
        }
    });
}

fn activate_and_query_session(
    spec: &ReopenSpec,
) -> Result<(IosSessionInfo, IosSessionLease), AudioOutputError> {
    let mut active = ACTIVE_PLAYBACK_SESSIONS
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    let info = autoreleasepool(|_| {
        let cls = AnyClass::get(c"AVAudioSession").ok_or_else(|| {
            AudioOutputError::OpenFailed("AVAudioSession class is unavailable".to_owned())
        })?;
        // SAFETY: `AVAudioSession.sharedInstance` is a process-lifetime singleton and its
        // category, activation, and timing selectors match AVFAudio's Objective-C signatures.
        unsafe {
            let session: Retained<AnyObject> = msg_send![cls, sharedInstance];
            if !is_play_and_record_category(&session) {
                let cat: &NSString = AVAudioSessionCategoryPlayback;
                let mode: &NSString = AVAudioSessionModeDefault;
                let res: Result<(), Retained<NSError>> = msg_send![
                    &*session,
                    setCategory: cat,
                    mode: mode,
                    options: 0usize,
                    error: _
                ];
                if let Err(err) = res {
                    return Err(AudioOutputError::OpenFailed(format!(
                        "AVAudioSession setCategory failed: {}",
                        err.localizedDescription()
                    )));
                }
                if !spec.negotiate_format {
                    let rate_res: Result<(), Retained<NSError>> = msg_send![
                        &*session,
                        setPreferredSampleRate: f64::from(spec.sample_rate),
                        error: _
                    ];
                    let _rate_ok = rate_res.is_ok();
                }
            }
            let active_res: Result<(), Retained<NSError>> =
                msg_send![&*session, setActive: Bool::YES, error: _];
            if let Err(err) = active_res {
                return Err(AudioOutputError::OpenFailed(format!(
                    "AVAudioSession setActive failed: {}",
                    err.localizedDescription()
                )));
            }
            let sample_rate: f64 = msg_send![&*session, sampleRate];
            let io_buffer_duration: f64 = msg_send![&*session, IOBufferDuration];
            let output_latency: f64 = msg_send![&*session, outputLatency];
            let raw_channels: isize = msg_send![&*session, outputNumberOfChannels];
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

/// Attempts to reactivate the shared iOS `AVAudioSession` after an interruption without tearing
/// down the live `AudioQueue` first. Returns `true` if iOS granted activation and `false` if
/// another higher-priority session still holds audio (so the caller can remain `Interrupted`).
pub(super) fn try_reactivate_session() -> bool {
    let _active = ACTIVE_PLAYBACK_SESSIONS
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    autoreleasepool(|_| {
        let Some(cls) = AnyClass::get(c"AVAudioSession") else {
            return false;
        };
        // SAFETY: `AVAudioSession.sharedInstance` is a process-lifetime singleton and
        // `setActive:error:` matches AVFAudio's Objective-C signature.
        unsafe {
            let session: Retained<AnyObject> = msg_send![cls, sharedInstance];
            let res: Result<(), Retained<NSError>> =
                msg_send![&*session, setActive: Bool::YES, error: _];
            res.is_ok()
        }
    })
}

/// Opens a Core Audio / AudioToolbox output queue backed by the shared iOS `AVAudioSession`.
pub(super) fn open(spec: &ReopenSpec) -> Result<OpenedSink, AudioOutputError> {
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
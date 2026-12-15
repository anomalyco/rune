//! iOS Core Audio / AudioToolbox (`AudioQueueNewOutput`) audio output backend behind
//! [`SinkDevice`](super::SinkDevice).
//!
//! Activates `AVAudioSession` in `AVAudioSessionCategoryPlayback` without downgrading an active
//! `AVAudioSessionCategoryPlayAndRecord` voice session, negotiates sample rate and channel count
//! from `AVAudioSession`, feeds `IOBufferDuration` and `outputLatency` into
//! [`CoreAudioOutputTiming`] / [`super::coreaudio::plan_coreaudio_pool`], opens a shared
//! [`super::apple`] `AudioQueue` output sink, and registers `NSNotificationCenter` observers for
//! route changes, interruptions, and media-services resets (unregistered cleanly on `Drop`).

#![allow(unsafe_code)]

use super::apple::{QueueSignal, RebindReason, open_audio_queue};
use super::coreaudio::{CoreAudioOutputTiming, timing_from_ios_session};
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

/// `AVAudioSessionInterruptionTypeBegan` (`Ended` is `0`).
const INTERRUPTION_TYPE_BEGAN: usize = 1;
/// `AVAudioSessionInterruptionTypeEnded`.
const INTERRUPTION_TYPE_ENDED: usize = 0;

#[link(name = "AVFoundation", kind = "framework")]
unsafe extern "C" {
    static AVAudioSessionCategoryPlayback: &'static NSString;
    static AVAudioSessionCategoryPlayAndRecord: &'static NSString;
    static AVAudioSessionModeDefault: &'static NSString;
    static AVAudioSessionInterruptionNotification: &'static NSString;
    static AVAudioSessionInterruptionTypeKey: &'static NSString;
    static AVAudioSessionRouteChangeNotification: &'static NSString;
    static AVAudioSessionRouteChangeReasonKey: &'static NSString;
    static AVAudioSessionMediaServicesWereResetNotification: &'static NSString;
}

/// Whether this backend can open real OS audio devices.
pub(super) const IS_SUPPORTED: bool = true;

struct IosSessionInfo {
    timing: CoreAudioOutputTiming,
    output_channels: u16,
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
                        // SAFETY: `AVAudioSessionInterruptionTypeKey` is an immutable static
                        // `NSString` constant exported by AVFoundation.
                        let kind =
                            unsafe { notification_uint(note, AVAudioSessionInterruptionTypeKey) };
                        match kind {
                            Some(INTERRUPTION_TYPE_BEGAN) => sig.interruption_began(),
                            Some(INTERRUPTION_TYPE_ENDED) => sig.interruption_ended(),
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
            // config change). Ignore `CategoryChange` (`3`) to avoid rebinding on our own
            // `setCategory:` call.
            {
                let sig = signal.clone();
                let block = RcBlock::new(move |note: *mut AnyObject| {
                    let _ok = catch_unwind(AssertUnwindSafe(|| {
                        // SAFETY: `AVAudioSessionRouteChangeReasonKey` is an immutable static
                        // `NSString` constant exported by AVFoundation.
                        let reason =
                            unsafe { notification_uint(note, AVAudioSessionRouteChangeReasonKey) };
                        if matches!(reason, Some(1 | 2 | 4 | 6 | 7)) {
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

fn activate_and_query_session(spec: &ReopenSpec) -> Result<IosSessionInfo, AudioOutputError> {
    autoreleasepool(|_| {
        let cls = AnyClass::get(c"AVAudioSession").ok_or_else(|| {
            AudioOutputError::OpenFailed("AVAudioSession class is unavailable".to_owned())
        })?;
        // SAFETY: `AVAudioSession.sharedInstance` is a process-lifetime singleton and its
        // category, activation, and timing selectors match AVFAudio's Objective-C signatures.
        unsafe {
            let session: Retained<AnyObject> = msg_send![cls, sharedInstance];
            let current_category: Option<Retained<NSString>> = msg_send![&*session, category];
            let play_and_record: &NSString = AVAudioSessionCategoryPlayAndRecord;
            let preserve_voice_category = match current_category.as_deref() {
                Some(cat) => {
                    let eq: Bool = msg_send![cat, isEqualToString: play_and_record];
                    eq.as_bool()
                }
                None => false,
            };
            if !preserve_voice_category {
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
    })
}

/// Opens a Core Audio / AudioToolbox output queue backed by the shared iOS `AVAudioSession`.
pub(super) fn open(spec: &ReopenSpec) -> Result<OpenedSink, AudioOutputError> {
    let session = activate_and_query_session(spec)?;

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

    open_audio_queue(spec, rate, channels, session.timing, |signal| {
        Some(Box::new(IosSessionObservers::new(signal)) as Box<dyn Send>)
    })
}
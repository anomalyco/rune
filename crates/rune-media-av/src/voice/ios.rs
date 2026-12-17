//! iOS `AVAudioSession` activation (`PlayAndRecord` + `VoiceChat` mode, loudspeaker default with
//! Bluetooth HFP headset support) and `NSNotificationCenter` observers for interruptions, route
//! changes, media server resets, and app background/foreground transitions.

#![allow(unsafe_code)]

use super::worker::Signal;
use rune_objc::foundation::{
    NSError, NSNotification, NSNotificationBlock, NSNotificationCenter, NSNumber, NSString,
};
use rune_objc::{
    AnyObject, BOOL, NO, RcBlock, Retained, YES, autoreleasepool, from_objc_bool, lookup_class,
    msg_send,
};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::ptr::{self, NonNull};

/// `AVAudioSessionCategoryOptionAllowBluetooth` (`1 << 2`) |
/// `AVAudioSessionCategoryOptionDefaultToSpeaker` (`1 << 3`).
const CATEGORY_OPTIONS: usize = (1 << 2) | (1 << 3);

/// `AVAudioSessionSetActiveOptionNotifyOthersOnDeactivation`.
const NOTIFY_OTHERS_ON_DEACTIVATION: usize = 1;

/// `AVAudioSessionInterruptionTypeBegan` (`Ended` is `0`).
const INTERRUPTION_TYPE_BEGAN: usize = 1;

/// `AVAudioSessionInterruptionOptionShouldResume`.
const INTERRUPTION_OPTION_SHOULD_RESUME: usize = 1;

// Declared directly so iOS duplex voice compiles even when the optional `ios-media` feature
// (`rune-objc/av-foundation`) is disabled.
#[link(name = "AVFoundation", kind = "framework")]
unsafe extern "C" {
    static AVAudioSessionCategoryPlayAndRecord: *const AnyObject;
    static AVAudioSessionModeVoiceChat: *const AnyObject;
    static AVAudioSessionInterruptionNotification: *const AnyObject;
    static AVAudioSessionInterruptionTypeKey: *const AnyObject;
    static AVAudioSessionInterruptionOptionKey: *const AnyObject;
    static AVAudioSessionRouteChangeNotification: *const AnyObject;
    static AVAudioSessionRouteChangeReasonKey: *const AnyObject;
    static AVAudioSessionMediaServicesWereResetNotification: *const AnyObject;
}

/// Owns iOS `NSNotificationCenter` observer tokens for a live [`Voice`](super::Voice) session and
/// configures the shared `AVAudioSession` in `PlayAndRecord` + `VoiceChat` mode.
pub(super) struct IosSession {
    observers: Vec<Retained<AnyObject>>,
}

// SAFETY: `IosSession` is owned and mutated only by the single `rune-voice` control thread, and
// `NSNotificationCenter` observer registration/removal is thread-safe on iOS.
unsafe impl Send for IosSession {}

impl IosSession {
    pub(super) fn new(signal: &Signal) -> Self {
        let mut observers = Vec::with_capacity(5);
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
                            Some(0) => {
                                sig.interruption_ended((opts & INTERRUPTION_OPTION_SHOULD_RESUME) != 0);
                            }
                            _ => {}
                        }
                    }))
                    .is_ok();
                });
                // SAFETY: `AVAudioSessionInterruptionNotification` is an immutable static
                // `NSString *`, and `block` captures only sendable `Signal`.
                if let Some(tok) =
                    unsafe { add_observer(&center, AVAudioSessionInterruptionNotification, &block) }
                {
                    observers.push(tok);
                }
            }

            // Audio route changes (Bluetooth headset, wired mic, speaker override). Ignore
            // `CategoryChange` (`3`) to avoid rebuilding in response to our own `setCategory:`.
            {
                let sig = signal.clone();
                let block = RcBlock::new(move |note: NonNull<NSNotification>| {
                    let _ok = catch_unwind(AssertUnwindSafe(|| {
                        // SAFETY: `AVAudioSessionRouteChangeReasonKey` is an immutable static `NSString *`.
                        let reason = unsafe { notification_uint(note, AVAudioSessionRouteChangeReasonKey) };
                        if matches!(reason, Some(1 | 2 | 4 | 6 | 8)) {
                            sig.device_changed();
                        }
                    }))
                    .is_ok();
                });
                // SAFETY: `AVAudioSessionRouteChangeNotification` is an immutable static
                // `NSString *`, and `block` captures only sendable `Signal`.
                if let Some(tok) =
                    unsafe { add_observer(&center, AVAudioSessionRouteChangeNotification, &block) }
                {
                    observers.push(tok);
                }
            }

            // Media server resets.
            {
                let sig = signal.clone();
                let block = RcBlock::new(move |_note: NonNull<NSNotification>| {
                    let _ok = catch_unwind(AssertUnwindSafe(|| {
                        sig.media_server_reset();
                    }))
                    .is_ok();
                });
                // SAFETY: `AVAudioSessionMediaServicesWereResetNotification` is an immutable
                // static `NSString *`, and `block` captures only sendable `Signal`.
                if let Some(tok) = unsafe {
                    add_observer(&center, AVAudioSessionMediaServicesWereResetNotification, &block)
                } {
                    observers.push(tok);
                }
            }

            // App lifecycle (kept running when active; apps without `UIBackgroundModes: audio`
            // are suspended by iOS and recover via interruption notifications).
            {
                let sig = signal.clone();
                let block = RcBlock::new(move |_note: NonNull<NSNotification>| {
                    let _ok = catch_unwind(AssertUnwindSafe(|| {
                        sig.enter_background();
                    }))
                    .is_ok();
                });
                let name = NSString::from_str("UIApplicationDidEnterBackgroundNotification");
                // SAFETY: `name` is a live `NSString` and `block` captures only sendable `Signal`.
                if let Some(tok) = unsafe { add_observer(&center, name.as_objc_ptr(), &block) } {
                    observers.push(tok);
                }
            }
            {
                let sig = signal.clone();
                let block = RcBlock::new(move |_note: NonNull<NSNotification>| {
                    let _ok = catch_unwind(AssertUnwindSafe(|| {
                        sig.enter_foreground();
                    }))
                    .is_ok();
                });
                let name = NSString::from_str("UIApplicationWillEnterForegroundNotification");
                // SAFETY: `name` is a live `NSString` and `block` captures only sendable `Signal`.
                if let Some(tok) = unsafe { add_observer(&center, name.as_objc_ptr(), &block) } {
                    observers.push(tok);
                }
            }
        });
        Self { observers }
    }

    pub(super) fn activate(&self, sample_rate: u32) -> Result<(), String> {
        autoreleasepool(|| {
            let cls = lookup_class(c"AVAudioSession")
                .ok_or_else(|| "AVAudioSession class is unavailable".to_owned())?;
            // SAFETY: `AVAudioSession.sharedInstance` is a process-lifetime singleton and its
            // configuration selectors match AVFAudio's Objective-C signatures.
            unsafe {
                let raw: *mut AnyObject = msg_send![cls, sharedInstance];
                let session = Retained::retain_raw(raw)
                    .ok_or_else(|| "AVAudioSession sharedInstance returned nil".to_owned())?;
                let mut err: *mut NSError = ptr::null_mut();
                let ok: BOOL = msg_send![
                    &session,
                    setCategory: AVAudioSessionCategoryPlayAndRecord,
                    mode: AVAudioSessionModeVoiceChat,
                    options: CATEGORY_OPTIONS,
                    error: &raw mut err
                ];
                if !from_objc_bool(ok) {
                    return Err(format!(
                        "AVAudioSession setCategory failed: {}",
                        error_message(err)
                    ));
                }
                let mut rate_err: *mut NSError = ptr::null_mut();
                let _rate_ok: BOOL = msg_send![
                    &session,
                    setPreferredSampleRate: f64::from(sample_rate),
                    error: &raw mut rate_err
                ];
                let mut active_err: *mut NSError = ptr::null_mut();
                let active_ok: BOOL =
                    msg_send![&session, setActive: YES, error: &raw mut active_err];
                if from_objc_bool(active_ok) {
                    Ok(())
                } else {
                    Err(format!(
                        "AVAudioSession setActive failed: {}",
                        error_message(active_err)
                    ))
                }
            }
        })
    }

    pub(super) fn deactivate(&self) {
        autoreleasepool(|| {
            let Some(cls) = lookup_class(c"AVAudioSession") else {
                return;
            };
            // SAFETY: Deactivates the shared `AVAudioSession`, notifying other apps that suspended
            // audio may resume.
            unsafe {
                let raw: *mut AnyObject = msg_send![cls, sharedInstance];
                let Some(session) = Retained::retain_raw(raw) else {
                    return;
                };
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
}

impl Drop for IosSession {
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
    // `block` is copied by Foundation until `remove_observer` in `IosSession::drop`.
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

//! iOS `AVAudioSession` activation (`PlayAndRecord` + `VoiceChat` mode, loudspeaker default with
//! Bluetooth HFP headset support) and `NSNotificationCenter` observers for interruptions, route
//! changes, media server resets, and app background/foreground transitions.

#![allow(unsafe_code)]

use super::worker::Signal;
use block2::RcBlock;
use objc2::msg_send;
use objc2::rc::{Retained, autoreleasepool};
use objc2::runtime::{AnyClass, AnyObject, Bool};
use objc2_foundation::{NSError, NSString};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::ptr;

/// `AVAudioSessionCategoryOptionAllowBluetooth` (`1 << 2`) |
/// `AVAudioSessionCategoryOptionDefaultToSpeaker` (`1 << 3`).
const CATEGORY_OPTIONS: usize = (1 << 2) | (1 << 3);

/// `AVAudioSessionSetActiveOptionNotifyOthersOnDeactivation`.
const NOTIFY_OTHERS_ON_DEACTIVATION: usize = 1;

/// `AVAudioSessionInterruptionTypeBegan` (`Ended` is `0`).
const INTERRUPTION_TYPE_BEGAN: usize = 1;

/// `AVAudioSessionInterruptionOptionShouldResume`.
const INTERRUPTION_OPTION_SHOULD_RESUME: usize = 1;

#[link(name = "AVFoundation", kind = "framework")]
unsafe extern "C" {
    static AVAudioSessionCategoryPlayAndRecord: &'static NSString;
    static AVAudioSessionModeVoiceChat: &'static NSString;
    static AVAudioSessionInterruptionNotification: &'static NSString;
    static AVAudioSessionInterruptionTypeKey: &'static NSString;
    static AVAudioSessionInterruptionOptionKey: &'static NSString;
    static AVAudioSessionRouteChangeNotification: &'static NSString;
    static AVAudioSessionRouteChangeReasonKey: &'static NSString;
    static AVAudioSessionMediaServicesWereResetNotification: &'static NSString;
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
                            Some(0) => {
                                sig.interruption_ended((opts & INTERRUPTION_OPTION_SHOULD_RESUME) != 0);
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

            // Audio route changes (Bluetooth headset, wired mic, speaker override). Ignore
            // `CategoryChange` (`3`) to avoid rebuilding in response to our own `setCategory:`.
            {
                let sig = signal.clone();
                let block = RcBlock::new(move |note: *mut AnyObject| {
                    let _ok = catch_unwind(AssertUnwindSafe(|| {
                        // SAFETY: `AVAudioSessionRouteChangeReasonKey` is an immutable static `NSString`.
                        let reason = unsafe { notification_uint(note, AVAudioSessionRouteChangeReasonKey) };
                        if matches!(reason, Some(1 | 2 | 4 | 6 | 8)) {
                            sig.device_changed();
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

            // Media server resets.
            {
                let sig = signal.clone();
                let block = RcBlock::new(move |_note: *mut AnyObject| {
                    let _ok = catch_unwind(AssertUnwindSafe(|| {
                        sig.media_server_reset();
                    }))
                    .is_ok();
                });
                // SAFETY: `AVAudioSessionMediaServicesWereResetNotification` is an immutable static `NSString`.
                let name = unsafe { AVAudioSessionMediaServicesWereResetNotification };
                if let Some(tok) = add_observer(&center, name, &block) {
                    observers.push(tok);
                }
            }

            // App lifecycle (kept running when active; apps without `UIBackgroundModes: audio`
            // are suspended by iOS and recover via interruption notifications).
            {
                let sig = signal.clone();
                let block = RcBlock::new(move |_note: *mut AnyObject| {
                    let _ok = catch_unwind(AssertUnwindSafe(|| {
                        sig.enter_background();
                    }))
                    .is_ok();
                });
                let name = NSString::from_str("UIApplicationDidEnterBackgroundNotification");
                if let Some(tok) = add_observer(&center, &name, &block) {
                    observers.push(tok);
                }
            }
            {
                let sig = signal.clone();
                let block = RcBlock::new(move |_note: *mut AnyObject| {
                    let _ok = catch_unwind(AssertUnwindSafe(|| {
                        sig.enter_foreground();
                    }))
                    .is_ok();
                });
                let name = NSString::from_str("UIApplicationWillEnterForegroundNotification");
                if let Some(tok) = add_observer(&center, &name, &block) {
                    observers.push(tok);
                }
            }
        });
        Self { observers }
    }

    pub(super) fn activate(&self, sample_rate: u32) -> Result<(), String> {
        autoreleasepool(|_| {
            let cls = AnyClass::get(c"AVAudioSession")
                .ok_or_else(|| "AVAudioSession class is unavailable".to_owned())?;
            // SAFETY: `AVAudioSession.sharedInstance` is a process-lifetime singleton and its
            // configuration selectors match AVFAudio's Objective-C signatures.
            unsafe {
                let session: Retained<AnyObject> = msg_send![cls, sharedInstance];
                let cat: &NSString = AVAudioSessionCategoryPlayAndRecord;
                let mode: &NSString = AVAudioSessionModeVoiceChat;
                let res: Result<(), Retained<NSError>> = msg_send![
                    &*session,
                    setCategory: cat,
                    mode: mode,
                    options: CATEGORY_OPTIONS,
                    error: _
                ];
                if let Err(err) = res {
                    return Err(format!(
                        "AVAudioSession setCategory failed: {}",
                        err.localizedDescription()
                    ));
                }
                let rate_res: Result<(), Retained<NSError>> = msg_send![
                    &*session,
                    setPreferredSampleRate: f64::from(sample_rate),
                    error: _
                ];
                let _rate_ok = rate_res.is_ok();
                let active_res: Result<(), Retained<NSError>> =
                    msg_send![&*session, setActive: Bool::YES, error: _];
                active_res.map_err(|err| {
                    format!(
                        "AVAudioSession setActive failed: {}",
                        err.localizedDescription()
                    )
                })
            }
        })
    }

    pub(super) fn deactivate(&self) {
        autoreleasepool(|_| {
            let Some(cls) = AnyClass::get(c"AVAudioSession") else {
                return;
            };
            // SAFETY: Deactivates the shared `AVAudioSession`, notifying other apps that suspended
            // audio may resume.
            unsafe {
                let session: Retained<AnyObject> = msg_send![cls, sharedInstance];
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
}

impl Drop for IosSession {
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
    // by Foundation until `removeObserver:` in `IosSession::drop`.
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

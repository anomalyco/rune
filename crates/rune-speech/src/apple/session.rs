//! Serialized, off-main-thread iOS `AVAudioSession` lease and interruption observer for
//! `rune-speech`.
//!
//! Configures `AVAudioSessionCategoryPlayback` + `AVAudioSessionModeSpokenAudio` with the
//! requested [`SpeechAudioSession`] options while leaving an active `PlayAndRecord` voice session
//! untouched, shares the activation refcount with `rune-media-av` through
//! [`rune_core::ios_audio_session`], and releases with `NotifyOthersOnDeactivation` off the main
//! thread so `setActive:NO` never stalls the UI thread.

#![allow(unsafe_code)]

use std::collections::HashMap;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::ptr::{self, NonNull};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock, mpsc};

use rune_objc::foundation::{
    NSError, NSNotification, NSNotificationBlock, NSNotificationCenter, NSNumber, NSString,
};
use rune_objc::{
    AnyObject, BOOL, NO, RcBlock, Retained, YES, autoreleasepool, from_objc_bool, lookup_class,
    msg_send,
};

use crate::model::SpeechAudioSession;

/// `AVAudioSessionSetActiveOptionNotifyOthersOnDeactivation`.
const NOTIFY_OTHERS_ON_DEACTIVATION: usize = 1;
/// `AVAudioSessionCategoryOptionMixWithOthers`.
const CATEGORY_OPTION_MIX_WITH_OTHERS: usize = 0x1;
/// `AVAudioSessionCategoryOptionDuckOthers`.
const CATEGORY_OPTION_DUCK_OTHERS: usize = 0x2;
/// `AVAudioSessionCategoryOptionInterruptSpokenAudioAndMixWithOthers`.
const CATEGORY_OPTION_INTERRUPT_SPOKEN_AUDIO_AND_MIX: usize = 0x11;
/// `AVAudioSessionInterruptionTypeBegan` (`Ended` is `0`).
const INTERRUPTION_TYPE_BEGAN: usize = 1;

#[link(name = "AVFoundation", kind = "framework")]
unsafe extern "C" {
    static AVAudioSessionCategoryPlayback: *const AnyObject;
    static AVAudioSessionCategoryPlayAndRecord: *const AnyObject;
    static AVAudioSessionModeSpokenAudio: *const AnyObject;
    static AVAudioSessionInterruptionNotification: *const AnyObject;
    static AVAudioSessionInterruptionTypeKey: *const AnyObject;
}

const fn category_options(policy: SpeechAudioSession) -> Option<usize> {
    match policy {
        SpeechAudioSession::DuckOthers => Some(CATEGORY_OPTION_DUCK_OTHERS),
        SpeechAudioSession::MixWithOthers => Some(CATEGORY_OPTION_MIX_WITH_OTHERS),
        SpeechAudioSession::InterruptSpokenAudio => {
            Some(CATEGORY_OPTION_INTERRUPT_SPOKEN_AUDIO_AND_MIX)
        }
        SpeechAudioSession::Exclusive => Some(0),
        SpeechAudioSession::Unmanaged => None,
    }
}

enum SessionCmd {
    Acquire {
        owner: u64,
        options: usize,
        then: Box<dyn FnOnce() + Send>,
    },
    Release {
        owner: u64,
    },
}

static NEXT_OWNER: AtomicU64 = AtomicU64::new(1);
static WORKER: OnceLock<Option<mpsc::Sender<SessionCmd>>> = OnceLock::new();

fn worker_sender() -> Option<&'static mpsc::Sender<SessionCmd>> {
    WORKER
        .get_or_init(|| {
            let (tx, rx) = mpsc::channel::<SessionCmd>();
            std::thread::Builder::new()
                .name("rune-speech-audio-session".into())
                .spawn(move || run_worker(rx))
                .ok()
                .map(|_| tx)
        })
        .as_ref()
}

fn try_worker_sender() -> Option<&'static mpsc::Sender<SessionCmd>> {
    WORKER.get().and_then(Option::as_ref)
}

fn run_worker(rx: mpsc::Receiver<SessionCmd>) {
    let mut held: HashMap<u64, usize> = HashMap::new();
    while let Ok(first) = rx.recv() {
        let mut desired: HashMap<u64, Option<usize>> = HashMap::new();
        let mut callbacks: Vec<Box<dyn FnOnce() + Send>> = Vec::new();
        let mut record = |cmd: SessionCmd| match cmd {
            SessionCmd::Acquire { owner, options, then } => {
                desired.insert(owner, Some(options));
                callbacks.push(then);
            }
            SessionCmd::Release { owner } => {
                desired.insert(owner, None);
            }
        };
        record(first);
        while let Ok(next) = rx.try_recv() {
            record(next);
        }

        for (owner, want) in desired {
            match want {
                Some(options) => {
                    let prev = held.get(&owner).copied();
                    let already_held = prev.is_some();
                    if already_held && prev == Some(options) {
                        continue;
                    }
                    if activate_speech_session(options, already_held) {
                        held.insert(owner, options);
                    }
                }
                None => {
                    if held.remove(&owner).is_some() {
                        release_speech_session();
                    }
                }
            }
        }

        for cb in callbacks {
            let _ok = catch_unwind(AssertUnwindSafe(cb)).is_ok();
        }
    }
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

fn activate_speech_session(options: usize, already_held: bool) -> bool {
    let mut active = rune_core::ios_audio_session::lock();
    let ok = autoreleasepool(|| {
        let Some(cls) = lookup_class(c"AVAudioSession") else {
            return false;
        };
        // SAFETY: `AVAudioSession.sharedInstance` is a process-lifetime singleton and its
        // category/activation selectors match AVFAudio's Objective-C signatures.
        unsafe {
            let raw: *mut AnyObject = msg_send![cls, sharedInstance];
            let Some(session) = Retained::retain_raw(raw) else {
                return false;
            };
            if !is_play_and_record_category(&session) {
                let mut err: *mut NSError = ptr::null_mut();
                let cat_ok: BOOL = msg_send![
                    &session,
                    setCategory: AVAudioSessionCategoryPlayback,
                    mode: AVAudioSessionModeSpokenAudio,
                    options: options,
                    error: &raw mut err
                ];
                if !from_objc_bool(cat_ok) {
                    return false;
                }
            }
            let mut active_err: *mut NSError = ptr::null_mut();
            let active_ok: BOOL = msg_send![&session, setActive: YES, error: &raw mut active_err];
            from_objc_bool(active_ok)
        }
    });
    if ok && !already_held {
        *active += 1;
    }
    ok
}

fn release_speech_session() {
    let mut active = rune_core::ios_audio_session::lock();
    *active = active.saturating_sub(1);
    if *active != 0 {
        return;
    }
    autoreleasepool(|| {
        let Some(cls) = lookup_class(c"AVAudioSession") else {
            return;
        };
        // SAFETY: `AVAudioSession.sharedInstance` is a process-lifetime singleton; avoid
        // deactivating while a duplex voice session (`PlayAndRecord`) owns the category.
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
    // `block` is copied by Foundation until `remove_observer` runs.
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

/// Per-`AppleBackend` controller for iOS `AVAudioSession` leases and interruption observation.
pub(super) struct IosSessionController {
    owner: u64,
    generation: AtomicU64,
    last_policy: Mutex<SpeechAudioSession>,
    observer: Mutex<Option<Retained<AnyObject>>>,
}

// SAFETY: `observer` holds an opaque `NSNotificationCenter` token guarded by a `Mutex`; observer
// registration and removal are thread-safe on iOS.
unsafe impl Send for IosSessionController {}
// SAFETY: All interior state is synchronized via atomics or `Mutex`.
unsafe impl Sync for IosSessionController {}

impl IosSessionController {
    pub(super) fn new() -> Self {
        Self {
            owner: NEXT_OWNER.fetch_add(1, Ordering::Relaxed),
            generation: AtomicU64::new(1),
            last_policy: Mutex::new(SpeechAudioSession::default()),
            observer: Mutex::new(None),
        }
    }

    /// Registers an `AVAudioSessionInterruptionNotification` observer once, invoking `on_began`
    /// when an interruption starts. Interruption end intentionally does not auto-resume; callers
    /// resume explicitly with `Speech::resume()`.
    pub(super) fn install_interruption_observer(&self, on_began: impl Fn() + Send + Sync + 'static) {
        let mut slot = self.observer.lock().unwrap_or_else(|e| e.into_inner());
        if slot.is_some() {
            return;
        }
        let token = autoreleasepool(|| {
            lookup_class(c"NSNotificationCenter")?;
            let center = NSNotificationCenter::default_center();
            let block = RcBlock::new(move |note: NonNull<NSNotification>| {
                let _ok = catch_unwind(AssertUnwindSafe(|| {
                    // SAFETY: `AVAudioSessionInterruptionTypeKey` is an immutable static
                    // `NSString *` exported by AVFoundation.
                    let kind = unsafe { notification_uint(note, AVAudioSessionInterruptionTypeKey) };
                    if kind == Some(INTERRUPTION_TYPE_BEGAN) {
                        on_began();
                    }
                }))
                .is_ok();
            });
            // SAFETY: `AVAudioSessionInterruptionNotification` is an immutable static
            // `NSString *`, and `block` captures only a `Send + Sync + 'static` closure.
            unsafe { add_observer(&center, AVAudioSessionInterruptionNotification, &block) }
        });
        *slot = token;
    }

    /// Acquires (or updates) the session lease for `policy` off the main thread, then invokes
    /// `then(token)`. When `policy` is [`SpeechAudioSession::Unmanaged`], releases any previously
    /// held lease and invokes `then(token)` immediately.
    pub(super) fn acquire_then(
        &self,
        policy: SpeechAudioSession,
        then: impl FnOnce(u64) + Send + 'static,
    ) {
        *self.last_policy.lock().unwrap_or_else(|e| e.into_inner()) = policy;
        let token = self.generation.fetch_add(1, Ordering::AcqRel).wrapping_add(1);
        let Some(options) = category_options(policy) else {
            if let Some(tx) = try_worker_sender() {
                let _ = tx.send(SessionCmd::Release { owner: self.owner });
            }
            then(token);
            return;
        };
        if let Some(tx) = worker_sender() {
            let cmd = SessionCmd::Acquire {
                owner: self.owner,
                options,
                then: Box::new(move || then(token)),
            };
            if let Err(mpsc::SendError(SessionCmd::Acquire { then, .. })) = tx.send(cmd) {
                then();
            }
            return;
        }
        then(token);
    }

    /// Re-acquires the most recently requested session policy (used on `resume()`).
    pub(super) fn reacquire_then(&self, then: impl FnOnce(u64) + Send + 'static) {
        let policy = *self.last_policy.lock().unwrap_or_else(|e| e.into_inner());
        self.acquire_then(policy, then);
    }

    /// Cancels any pending `acquire_then` callback and releases this backend's lease off the main
    /// thread (without spawning the worker if no managed lease was ever requested).
    pub(super) fn release(&self) {
        self.generation.fetch_add(1, Ordering::AcqRel);
        if let Some(tx) = try_worker_sender() {
            let _ = tx.send(SessionCmd::Release { owner: self.owner });
        }
    }

    #[inline]
    pub(super) fn is_current(&self, token: u64) -> bool {
        self.generation.load(Ordering::Acquire) == token
    }

    pub(super) fn shutdown(&self) {
        self.release();
        let token = self.observer.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(token) = token {
            autoreleasepool(|| {
                if lookup_class(c"NSNotificationCenter").is_some() {
                    NSNotificationCenter::default_center().remove_observer(&token);
                }
            });
        }
    }
}

impl Drop for IosSessionController {
    fn drop(&mut self) {
        self.shutdown();
    }
}

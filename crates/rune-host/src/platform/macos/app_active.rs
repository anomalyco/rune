//! macOS `NSApplication` active/deactivating observer for same-app key-window blur preservation.
//!
//! When a Rune window resigns key while the application stays active (for example, key focus moves
//! to another Rune window or a hosted native window such as a web view), AppKit keeps sending
//! pointer-drag and mouse-up events to the window that received mouse-down and keeps tracking
//! pointer motion. Observing `NSApplicationWillResignActiveNotification`,
//! `NSApplicationDidResignActiveNotification`, `NSApplicationWillBecomeActiveNotification`, and
//! `NSApplicationDidBecomeActiveNotification` on `NSNotificationCenter` works for both Rune's own
//! `NSApplicationDelegate` and foreign host delegates, so cross-app deactivation still cancels
//! hover and any started press immediately (or on the next run-loop turn if `windowDidResignKey:`
//! precedes `WillResignActive` or the app deactivates later while another window is key).

#![allow(unsafe_code)]

use std::ptr::NonNull;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use rune_objc::app_kit::NSApplication;
use rune_objc::foundation::{NSNotification, NSNotificationCenter, NSThread};
use rune_objc::{AnyObject, NSString, RcBlock, Retained, autoreleasepool};

use crate::runtime::Waker;
use crate::window::host::events::window::keys::{
    SameAppBlurAction, SameAppBlurState, should_keep_same_app_blur_pointer,
};

const WILL_RESIGN_ACTIVE: &str = "NSApplicationWillResignActiveNotification";
const DID_RESIGN_ACTIVE: &str = "NSApplicationDidResignActiveNotification";
const WILL_BECOME_ACTIVE: &str = "NSApplicationWillBecomeActiveNotification";
const DID_BECOME_ACTIVE: &str = "NSApplicationDidBecomeActiveNotification";

/// Returns `true` on the main thread when `NSApplication.sharedApplication` is active and not
/// hidden. Returns `false` off the main thread.
#[doc(hidden)] pub fn ns_app_is_active() -> bool {
    if !NSThread::is_main_thread() {
        return false;
    }
    autoreleasepool(|| {
        // SAFETY: Verified on the AppKit main thread; `sharedApplication`, `isActive`, and
        // `isHidden` are public AppKit APIs.
        let app = unsafe { NSApplication::shared_application() };
        app.is_active() && !app.is_hidden()
    })
}

#[derive(Default)]
struct AppActiveSignal {
    resigning: AtomicBool,
    deactivation_gen: AtomicU64,
    wake_on_deactivate: AtomicBool,
}

/// Per-window `NSNotificationCenter` observer tracking AppKit application deactivation.
/// Unregisters all observer tokens on [`Drop`].
#[doc(hidden)] pub struct AppActiveObserver {
    center: Retained<NSNotificationCenter>,
    tokens: Vec<Retained<AnyObject>>,
    signal: Arc<AppActiveSignal>,
}

impl AppActiveObserver {
    /// Installs observers on the default `NSNotificationCenter`. Returns `None` off the main thread.
    #[doc(hidden)] pub fn new(wake: Waker) -> Option<Self> {
        if !NSThread::is_main_thread() {
            return None;
        }
        Some(Self::from_center(NSNotificationCenter::default_center(), wake))
    }

    /// Installs observers on an explicit `NSNotificationCenter` (used directly by unit tests
    /// without opening a GUI window or touching process-global state).
    #[doc(hidden)] pub fn from_center(center: Retained<NSNotificationCenter>, wake: Waker) -> Self {
        let signal = Arc::new(AppActiveSignal::default());
        let mut tokens = Vec::with_capacity(4);
        for name in [WILL_RESIGN_ACTIVE, DID_RESIGN_ACTIVE] {
            let sig = Arc::clone(&signal);
            let wake_cb = Arc::clone(&wake);
            let block = RcBlock::new(move |_: NonNull<NSNotification>| {
                sig.resigning.store(true, Ordering::Release);
                sig.deactivation_gen.fetch_add(1, Ordering::AcqRel);
                if sig.wake_on_deactivate.load(Ordering::Acquire) {
                    wake_cb();
                }
            });
            tokens.push(autoreleasepool(|| {
                let ns_name = NSString::from_str(name);
                // SAFETY: `center` is a live `NSNotificationCenter`, `ns_name` is a valid
                // `NSString`, `block` captures only `Send + Sync` `Arc` handles, and the returned
                // token is retained and removed in `AppActiveObserver::drop`.
                unsafe { center.add_observer_for_name(Some(&ns_name), None, None, &block) }
            }));
        }
        for name in [WILL_BECOME_ACTIVE, DID_BECOME_ACTIVE] {
            let sig = Arc::clone(&signal);
            let block = RcBlock::new(move |_: NonNull<NSNotification>| {
                sig.resigning.store(false, Ordering::Release);
            });
            tokens.push(autoreleasepool(|| {
                let ns_name = NSString::from_str(name);
                // SAFETY: `center` is a live `NSNotificationCenter`, `ns_name` is a valid
                // `NSString`, `block` captures only `Send + Sync` `Arc` handles, and the returned
                // token is retained and removed in `AppActiveObserver::drop`.
                unsafe { center.add_observer_for_name(Some(&ns_name), None, None, &block) }
            }));
        }
        Self { center, tokens, signal }
    }

    /// Returns `(resigning, deactivation_gen)`.
    #[inline]
    #[doc(hidden)] pub fn snapshot(&self) -> (bool, u64) {
        let deactivation_gen = self.signal.deactivation_gen.load(Ordering::Acquire);
        let resigning = self.signal.resigning.load(Ordering::Acquire);
        (resigning, deactivation_gen)
    }

    #[inline]
    fn set_wake_on_deactivate(&self, enabled: bool) {
        self.signal.wake_on_deactivate.store(enabled, Ordering::Release);
    }

    #[inline]
    fn clear_resigning(&self) {
        self.signal.resigning.store(false, Ordering::Release);
    }
}


impl Drop for AppActiveObserver {
    fn drop(&mut self) {
        for token in self.tokens.drain(..) {
            self.center.remove_observer(&token);
        }
    }
}

/// Per-window macOS state pairing [`SameAppBlurState`] with its [`AppActiveObserver`].
#[doc(hidden)] pub struct SameAppBlur {
    state: SameAppBlurState,
    observer: Option<AppActiveObserver>,
}

impl SameAppBlur {
    /// Creates a new tracker observing `NSNotificationCenter::default_center()` on the main thread.
    #[doc(hidden)] pub fn new(wake: Waker) -> Self {
        Self { state: SameAppBlurState::Idle, observer: AppActiveObserver::new(wake) }
    }

    /// Creates a tracker backed by an explicit observer (for tests).
    #[doc(hidden)] pub fn with_observer(observer: Option<AppActiveObserver>) -> Self {
        Self { state: SameAppBlurState::Idle, observer }
    }

    /// Whether this window is currently keeping pointer state from a same-app blur.
    #[inline]
    #[doc(hidden)] pub const fn is_kept(&self) -> bool {
        self.state.is_kept()
    }

    /// Clears any kept blur state when the window regains key focus.
    #[doc(hidden)] pub fn on_focus_gained(&mut self, app_active: bool) {
        self.state.on_focus_gained();
        if let Some(obs) = &self.observer {
            obs.set_wake_on_deactivate(false);
            if app_active {
                obs.clear_resigning();
            }
        }
    }

    /// Evaluates whether a blur should keep pointer state and updates the tracker.
    ///
    /// Returns `(keep_pointer, action)`, where `action` is [`SameAppBlurAction::CancelPointer`]
    /// when a previously kept blur must now finish cancelling.
    #[doc(hidden)] pub fn on_blur(
        &mut self,
        eligible: bool,
        app_active: bool,
        arm_if_kept: bool,
    ) -> (bool, SameAppBlurAction) {
        let Some(obs) = &self.observer else {
            return (false, self.state.on_blur(false, 0));
        };
        let (resigning, deactivation_gen) = obs.snapshot();
        let keep = should_keep_same_app_blur_pointer(eligible, app_active, resigning);
        let action = if keep && (arm_if_kept || self.state.is_kept()) {
            self.state.on_blur(true, deactivation_gen)
        } else if keep {
            SameAppBlurAction::None
        } else {
            self.state.on_blur(false, deactivation_gen)
        };
        obs.set_wake_on_deactivate(self.state.is_kept());
        (keep, action)
    }

    /// Re-checks a kept same-app blur against current window focus, eligibility, and app activity.
    #[doc(hidden)] pub fn reconcile(
        &mut self,
        focused: bool,
        eligible: bool,
        app_active: bool,
    ) -> SameAppBlurAction {
        let (resigning, deactivation_gen) =
            self.observer.as_ref().map_or((true, u64::MAX), AppActiveObserver::snapshot);
        let action = self.state.reconcile(focused, eligible, app_active, resigning, deactivation_gen);
        if let Some(obs) = &self.observer {
            obs.set_wake_on_deactivate(self.state.is_kept());
        }
        action
    }
}

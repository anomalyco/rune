#![allow(unsafe_code)]

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use rune_objc::NSString;
use rune_objc::foundation::{NSNotificationCenter, NSThread};

use rune_host::window::host::events::window::keys::SameAppBlurAction;

use super::{AppActiveObserver, SameAppBlur, ns_app_is_active};

#[test]
fn off_main_thread_returns_false_and_none() {
    assert!(!NSThread::is_main_thread());
    assert!(!ns_app_is_active());
    assert!(AppActiveObserver::new(Arc::new(|| {})).is_none());
}

#[test]
fn observer_tracks_app_activation_notifications_and_wakes_only_when_kept() {
    let center = NSNotificationCenter::new();
    let wakes = Arc::new(AtomicUsize::new(0));
    let wakes_cb = Arc::clone(&wakes);
    let observer = AppActiveObserver::from_center(
        center.clone(),
        Arc::new(move || {
            wakes_cb.fetch_add(1, Ordering::SeqCst);
        }),
    );
    let mut blur = SameAppBlur::with_observer(Some(observer));

    let post = |name: &str| {
        let ns_name = NSString::from_str(name);
        // SAFETY: `center` is a live local `NSNotificationCenter` owned by this test.
        unsafe { center.post_notification_name(&ns_name, None, None) };
    };

    // Deactivating while idle does not wake, and a following blur is not kept even if
    // `NSApp.isActive` still reports true during `WillResignActive`.
    post("NSApplicationWillResignActiveNotification");
    assert_eq!(wakes.load(Ordering::SeqCst), 0);
    assert_eq!(blur.on_blur(true, true, true), (false, SameAppBlurAction::None));
    assert!(!blur.is_kept());

    // Becoming active again allows same-app blur preservation.
    post("NSApplicationDidBecomeActiveNotification");
    assert_eq!(blur.on_blur(true, true, false), (true, SameAppBlurAction::None));
    assert!(!blur.is_kept(), "unarmed repeat blur does not arm wake tracking");

    assert_eq!(blur.on_blur(true, true, true), (true, SameAppBlurAction::None));
    assert!(blur.is_kept());
    assert_eq!(blur.reconcile(false, true, true), SameAppBlurAction::None);

    // Later deactivation wakes the loop and cancels the kept blur once.
    post("NSApplicationWillResignActiveNotification");
    assert_eq!(wakes.load(Ordering::SeqCst), 1);
    assert_eq!(blur.reconcile(false, true, true), SameAppBlurAction::CancelPointer);
    assert!(!blur.is_kept());

    // Follow-up `DidResignActive` does not wake once no blur is kept.
    post("NSApplicationDidResignActiveNotification");
    assert_eq!(wakes.load(Ordering::SeqCst), 1);

    // Regaining focus clears kept state and suppresses wakes.
    post("NSApplicationWillBecomeActiveNotification");
    assert_eq!(blur.on_blur(true, true, true), (true, SameAppBlurAction::None));
    blur.on_focus_gained(true);
    assert!(!blur.is_kept());
    post("NSApplicationDidResignActiveNotification");
    assert_eq!(wakes.load(Ordering::SeqCst), 1);

    // Dropping unregisters all tokens cleanly even while kept.
    blur.on_focus_gained(true);
    assert_eq!(blur.on_blur(true, true, true), (true, SameAppBlurAction::None));
    assert!(blur.is_kept());
    drop(blur);
    post("NSApplicationWillResignActiveNotification");
    post("NSApplicationDidResignActiveNotification");
    assert_eq!(wakes.load(Ordering::SeqCst), 1);
}

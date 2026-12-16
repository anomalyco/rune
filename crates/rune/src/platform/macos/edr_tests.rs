#![allow(unsafe_code)]

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use rune_objc::app_kit::NSScreen;
use rune_objc::foundation::{NSNotificationCenter, NSObject, NSThread};
use rune_objc::{AnyObject, NSString};

use super::{EdrObserver, main_screen_edr_headroom, screen_edr_headroom};

#[test]
fn off_main_thread_returns_none() {
    // libtest always spawns worker threads, even with `--test-threads=1`.
    assert!(!NSThread::is_main_thread());
    assert_eq!(main_screen_edr_headroom(), None);
}

#[test]
fn live_macos_nsscreen_edr_headroom_is_at_least_sdr() {
    crate::testing::on_main();
}

// TODO(rune-objc): Drop `MainThreadMarker` once `register_main_thread_tests!` migrates.
fn live_macos_nsscreen_edr_headroom_is_at_least_sdr_on_main(_mtm: objc2::MainThreadMarker) {
    // SAFETY: `register_main_thread_tests!` runs on the AppKit main thread.
    let screens = unsafe { NSScreen::screens() };
    if screens.is_empty() {
        assert_eq!(main_screen_edr_headroom(), None);
        return;
    }
    let main = main_screen_edr_headroom().expect("attached macOS display reports EdrHeadroom");
    eprintln!(
        "live macOS NSScreen EDR headroom: current={}, potential={}, reference={:?}",
        main.current, main.potential, main.reference,
    );
    assert!(main.current.is_finite() && main.current >= 1.0);
    assert!(main.potential.is_finite() && main.potential >= main.current);
    assert!(main.reference.is_none_or(|r| r.is_finite() && r >= 1.0));

    for i in 0..screens.count() {
        let Some(obj) = screens.object_at_index(i) else { continue };
        // SAFETY: `NSScreen.screens` contains only `NSScreen` instances.
        let screen = unsafe { obj.cast::<NSScreen>() };
        let h = screen_edr_headroom(&screen);
        assert!(h.current.is_finite() && h.current >= 1.0);
        assert!(h.potential.is_finite() && h.potential >= h.current);
        assert!(h.reference.is_none_or(|r| r.is_finite() && r >= 1.0));
    }
}

#[test]
fn observer_coalesces_screen_and_window_notifications_and_drops_cleanly() {
    let center = NSNotificationCenter::new();
    let this_win = NSObject::new();
    let other_win = NSObject::new();
    let this_obj = this_win.as_any_object();
    let other_obj = other_win.as_any_object();

    let wakes = Arc::new(AtomicUsize::new(0));
    let wakes_cb = Arc::clone(&wakes);
    let observer = EdrObserver::from_center(
        center.clone(),
        Some(this_obj),
        Arc::new(move || {
            wakes_cb.fetch_add(1, Ordering::SeqCst);
        }),
    )
    .expect("register EdrObserver on local NSNotificationCenter");

    let post = |name: &str, object: Option<&AnyObject>| {
        let ns_name = NSString::from_str(name);
        // SAFETY: `center` is a local `NSNotificationCenter` and `object` is live for the call.
        unsafe { center.post_notification_name(&ns_name, object, None) };
    };

    // Burst of 237 ramp notifications coalesces into a single wake.
    for _ in 0..237 {
        post("NSApplicationDidChangeScreenParametersNotification", None);
    }
    assert_eq!(wakes.load(Ordering::SeqCst), 1);

    // Clearing the latch re-arms notifications; unrelated window moves are ignored.
    observer.clear_queued();
    post("NSWindowDidChangeScreenNotification", Some(other_obj));
    assert_eq!(wakes.load(Ordering::SeqCst), 1);

    // A move of *this* window wakes once, and subsequent bursts coalesce until cleared again.
    post("NSWindowDidChangeScreenNotification", Some(this_obj));
    post("NSApplicationDidChangeScreenParametersNotification", None);
    assert_eq!(wakes.load(Ordering::SeqCst), 2);

    // Dropping the observer unregisters both tokens cleanly.
    drop(observer);
    post("NSApplicationDidChangeScreenParametersNotification", None);
    post("NSWindowDidChangeScreenNotification", Some(this_obj));
    assert_eq!(wakes.load(Ordering::SeqCst), 2);
}

crate::testing::register_main_thread_tests! {
    live_macos_nsscreen_edr_headroom_is_at_least_sdr => live_macos_nsscreen_edr_headroom_is_at_least_sdr_on_main,
}

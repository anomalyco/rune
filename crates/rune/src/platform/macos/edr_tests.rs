#![allow(unsafe_code)]

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use objc2::rc::Retained;
use objc2::runtime::{AnyClass, AnyObject};
use objc2::{MainThreadMarker, msg_send};
use objc2_app_kit::NSScreen;
use objc2_foundation::NSString;

use super::{EdrObserver, main_screen_edr_headroom, screen_edr_headroom};

#[test]
fn off_main_thread_returns_none() {
    // libtest always spawns worker threads, even with `--test-threads=1`.
    assert!(MainThreadMarker::new().is_none());
    assert_eq!(main_screen_edr_headroom(), None);
}

#[test]
fn live_macos_nsscreen_edr_headroom_is_at_least_sdr() {
    crate::testing::on_main();
}

fn live_macos_nsscreen_edr_headroom_is_at_least_sdr_on_main(mtm: MainThreadMarker) {
    let screens = NSScreen::screens(mtm);
    if screens.iter().next().is_none() {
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

    for screen in screens.iter() {
        let h = screen_edr_headroom(&screen);
        assert!(h.current.is_finite() && h.current >= 1.0);
        assert!(h.potential.is_finite() && h.potential >= h.current);
        assert!(h.reference.is_none_or(|r| r.is_finite() && r >= 1.0));
    }
}

#[test]
fn observer_coalesces_screen_and_window_notifications_and_drops_cleanly() {
    let center_cls = AnyClass::get(c"NSNotificationCenter").expect("NSNotificationCenter class");
    let obj_cls = AnyClass::get(c"NSObject").expect("NSObject class");
    // SAFETY: `+[NSNotificationCenter new]` returns a retained local center owned by this test.
    let center: Retained<AnyObject> = unsafe { msg_send![center_cls, new] };
    // SAFETY: `+[NSObject new]` returns retained synthetic window identities for filtering tests.
    let this_win: Retained<AnyObject> = unsafe { msg_send![obj_cls, new] };
    // SAFETY: same as above.
    let other_win: Retained<AnyObject> = unsafe { msg_send![obj_cls, new] };

    let wakes = Arc::new(AtomicUsize::new(0));
    let wakes_cb = Arc::clone(&wakes);
    // SAFETY: `this_win` is a live local `NSObject` outliving `observer`.
    let observer = unsafe {
        EdrObserver::from_center(
            center.clone(),
            &*this_win,
            Arc::new(move || {
                wakes_cb.fetch_add(1, Ordering::SeqCst);
            }),
        )
    }
    .expect("register EdrObserver on local NSNotificationCenter");

    let post = |name: &str, object: *const AnyObject| {
        let ns_name = NSString::from_str(name);
        // SAFETY: `center` is a live local `NSNotificationCenter` owned by this test.
        unsafe {
            let _: () = msg_send![
                &*center,
                postNotificationName: &*ns_name,
                object: object
            ];
        }
    };

    // Burst of 237 ramp notifications coalesces into a single wake.
    for _ in 0..237 {
        post("NSApplicationDidChangeScreenParametersNotification", std::ptr::null());
    }
    assert_eq!(wakes.load(Ordering::SeqCst), 1);

    // Clearing the latch re-arms notifications; unrelated window moves are ignored.
    observer.clear_queued();
    post("NSWindowDidChangeScreenNotification", &*other_win);
    assert_eq!(wakes.load(Ordering::SeqCst), 1);

    // A move of *this* window wakes once, and subsequent bursts coalesce until cleared again.
    post("NSWindowDidChangeScreenNotification", &*this_win);
    post("NSApplicationDidChangeScreenParametersNotification", std::ptr::null());
    assert_eq!(wakes.load(Ordering::SeqCst), 2);

    // Dropping the observer unregisters both tokens cleanly.
    drop(observer);
    post("NSApplicationDidChangeScreenParametersNotification", std::ptr::null());
    post("NSWindowDidChangeScreenNotification", &*this_win);
    assert_eq!(wakes.load(Ordering::SeqCst), 2);
}

crate::testing::register_main_thread_tests! {
    live_macos_nsscreen_edr_headroom_is_at_least_sdr => live_macos_nsscreen_edr_headroom_is_at_least_sdr_on_main,
}

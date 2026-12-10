use std::sync::atomic::AtomicUsize;

use super::*;
use crate::platform::text_scale::{MAX, MIN};

#[test]
fn macos_text_scale_reads_valid_bounded_scale_and_populates_cache() {
    let system_pt = read_system_font_size();
    assert!(
        system_pt.is_finite() && system_pt > 0.0,
        "expected positive finite NSFont.systemFontSize, got {system_pt}"
    );
    if let Some(body_pt) = read_preferred_body_points() {
        assert!(
            body_pt.is_finite() && body_pt > 0.0,
            "expected positive finite NSFontTextStyleBody point size, got {body_pt}"
        );
    }
    let scale = read_scale();
    assert!(
        scale.is_finite() && (MIN..=MAX).contains(&scale),
        "unexpected macOS text scale: {scale}"
    );
    let sampled = current();
    assert_eq!(sampled.to_bits(), scale.to_bits());
    assert_eq!(cached().to_bits(), sampled.to_bits());
}

#[test]
fn store_into_reports_only_real_changes_after_first_sample() {
    let slot = AtomicU32::new(0);
    assert!(!store_into(&slot, 1.0), "first sample should not signal change");
    assert!(!store_into(&slot, 1.0), "unchanged repeat should not signal change");
    assert!(store_into(&slot, 1.5), "distinct scale should signal change");
    assert!(!store_into(&slot, 1.5), "repeat of new scale should not signal change");
    assert!(store_into(&slot, 1.0), "return to 1.0 should signal change");
}

#[test]
fn text_scale_observer_fires_on_workspace_accessibility_notification_and_detaches_on_drop() {
    let center_cls = AnyClass::get(c"NSNotificationCenter").expect("NSNotificationCenter class");
    // SAFETY: `NSNotificationCenter`'s `+new` returns a fresh retained instance.
    let center: Retained<AnyObject> = unsafe { msg_send![center_cls, new] };
    let calls = Arc::new(AtomicUsize::new(0));
    let calls_cb = Arc::clone(&calls);

    let observer = TextScaleObserver::register(center.clone(), std::ptr::null(), move || {
        calls_cb.fetch_add(1, Ordering::SeqCst);
    })
    .expect("register TextScaleObserver");

    let post = || {
        // SAFETY: `center` is a live local `NSNotificationCenter` owned by this test; null queue
        // delivers synchronously on the posting thread.
        unsafe {
            let _: () = msg_send![
                &*center,
                postNotificationName: ns_string!("NSWorkspaceAccessibilityDisplayOptionsDidChangeNotification"),
                object: std::ptr::null::<AnyObject>()
            ];
        }
    };

    post();
    assert_eq!(calls.load(Ordering::SeqCst), 1);

    post();
    assert_eq!(calls.load(Ordering::SeqCst), 2);

    drop(observer);
    post();
    assert_eq!(calls.load(Ordering::SeqCst), 2);
}

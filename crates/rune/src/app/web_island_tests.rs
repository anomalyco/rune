use std::sync::{Arc, Weak, atomic::{AtomicUsize, Ordering}};

use crate::app::{WebWindowEventTarget, classify_web_window_event};
use super::IslandControl;

#[test]
fn classify_routes_live_island_window_event_to_island() {
    assert_eq!(
        classify_web_window_event(true, Some(1u64), 2u64),
        WebWindowEventTarget::Island,
    );
    // Even if primary is absent/retired, a live island keeps receiving its own events.
    assert_eq!(
        classify_web_window_event(true, None, 2u64),
        WebWindowEventTarget::Island,
    );
}

#[test]
fn classify_routes_active_primary_window_event_to_primary() {
    assert_eq!(
        classify_web_window_event(false, Some(1u64), 1u64),
        WebWindowEventTarget::Primary,
    );
}

#[test]
fn classify_drops_closed_island_window_event_while_primary_alive() {
    // After an island unmounts, its window ID is no longer in `IslandManager::slots`, while the
    // primary canvas keeps its own ID. Trailing events for the unmounted island (such as
    // `Occluded(true)`, `Resized(0, 0)`, or `Destroyed`) must be treated as stale rather than
    // falling through to the primary window.
    assert_eq!(
        classify_web_window_event(false, Some(1u64), 2u64),
        WebWindowEventTarget::Stale,
    );
}

#[test]
fn classify_drops_non_island_window_event_when_primary_absent_or_retired() {
    assert_eq!(
        classify_web_window_event(false, None, 1u64),
        WebWindowEventTarget::Stale,
    );
    assert_eq!(
        classify_web_window_event(false, None, 99u64),
        WebWindowEventTarget::Stale,
    );
}

#[test]
fn island_control_releases_waker_on_unmount_and_fail() {
    // 1. `mark_mounted(false)` releases the stored waker so unmounting an island drops any
    //    `EventLoopProxy` / closure references held by the waker and silences later notifications.
    let control = IslandControl::new("chart-a".into());
    let hits = Arc::new(AtomicUsize::new(0));
    let token = Arc::new(());
    let token_weak: Weak<()> = Arc::downgrade(&token);
    let hits_clone = Arc::clone(&hits);
    control.connect(Arc::new(move || {
        let _keep = &token;
        hits_clone.fetch_add(1, Ordering::Relaxed);
    }));
    control.mark_mounted(true);
    assert!(token_weak.upgrade().is_some());

    control.mark_mounted(false);
    assert!(token_weak.upgrade().is_none(), "mark_mounted(false) must drop the stored waker");
    control.notify();
    assert_eq!(hits.load(Ordering::Relaxed), 0);

    // 2. `fail(...)` likewise drops the stored waker and records the mount error.
    let control = IslandControl::new("chart-b".into());
    let hits = Arc::new(AtomicUsize::new(0));
    let token = Arc::new(());
    let token_weak: Weak<()> = Arc::downgrade(&token);
    let hits_clone = Arc::clone(&hits);
    control.connect(Arc::new(move || {
        let _keep = &token;
        hits_clone.fetch_add(1, Ordering::Relaxed);
    }));
    assert!(token_weak.upgrade().is_some());

    control.fail("GPU init failed");
    assert!(token_weak.upgrade().is_none(), "fail() must drop the stored waker");
    assert_eq!(control.mount_error().as_deref(), Some("GPU init failed"));
    assert!(!control.is_mounted());
    control.notify();
    assert_eq!(hits.load(Ordering::Relaxed), 0);
}

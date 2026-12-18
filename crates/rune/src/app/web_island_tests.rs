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

#[test]
fn update_island_purges_on_mark_mounted_false_and_close_host() {
    let spec = crate::AppSpec::new("Islands", (200.0, 100.0), || 0u32, |_, _| crate::el());
    let mut app = crate::App::new(spec).canvas_id("primary");
    let handle = app.handle();
    let island_a = app.web_island("island-a", |_, _| crate::el());
    let island_b = handle.mount_web_island(crate::WebIsland::new("island-b", |_, _| crate::el()));

    let tok_a = Arc::new(());
    let weak_a: Weak<()> = Arc::downgrade(&tok_a);
    handle.update_island(&island_a, move |s, _| {
        let _keep = &tok_a;
        *s += 1;
    });
    assert!(weak_a.upgrade().is_some());
    assert_eq!(app.shared.island_update_count(island_a.inner.id()), 1);

    // Terminal slot teardown via mark_mounted(false) purges queued updates and blocks new ones.
    island_a.inner.mark_mounted(false);
    assert!(weak_a.upgrade().is_none(), "mark_mounted(false) must purge queued island updates");
    assert_eq!(app.shared.island_update_count(island_a.inner.id()), 0);
    let after_a = Arc::new(());
    let after_a_weak: Weak<()> = Arc::downgrade(&after_a);
    handle.update_island(&island_a, move |s, _| {
        let _keep = &after_a;
        *s += 1;
    });
    assert!(after_a_weak.upgrade().is_none());

    // Closing the owning app host purges all remaining island update queues and rejects later calls.
    let tok_b = Arc::new(());
    let weak_b: Weak<()> = Arc::downgrade(&tok_b);
    handle.update_island(&island_b, move |s, _| {
        let _keep = &tok_b;
        *s += 1;
    });
    assert!(weak_b.upgrade().is_some());
    app.shared.close_host();
    assert!(weak_b.upgrade().is_none(), "close_host() must purge all queued island updates");
    assert_eq!(app.shared.total_island_update_queues(), 0);
    let after_close = Arc::new(());
    let after_close_weak: Weak<()> = Arc::downgrade(&after_close);
    handle.update_island(&island_b, move |s, _| {
        let _keep = &after_close;
        *s += 1;
    });
    assert!(after_close_weak.upgrade().is_none());
}

#[test]
fn shared_core_close_host_purges_queued_island_updates_while_handle_alive() {
    let spec = crate::AppSpec::new("CoreClose", (200.0, 100.0), || 0u32, |_, _| crate::el());
    let mut app = crate::App::new(spec).canvas_id("primary");
    let handle = app.handle();
    let island = app.web_island("island-core-close", |_, _| crate::el());

    let tok = Arc::new(());
    let weak: Weak<()> = Arc::downgrade(&tok);
    handle.update_island(&island, move |s, _| {
        let _keep = &tok;
        *s += 1;
    });
    assert!(weak.upgrade().is_some());
    assert_eq!(app.shared.island_update_count(island.inner.id()), 1);

    // Web hosts close via `Arc<SharedCore>::close_host()` without holding `Shared<S>`.
    // Ensure it purges typed per-island queues immediately while `AppHandle<S>` stays alive.
    app.shared.core.close_host();
    assert!(
        weak.upgrade().is_none(),
        "SharedCore::close_host() must immediately purge queued island updates",
    );
    assert_eq!(app.shared.total_island_update_queues(), 0);

    let after = Arc::new(());
    let after_weak: Weak<()> = Arc::downgrade(&after);
    handle.update_island(&island, move |s, _| {
        let _keep = &after;
        *s += 1;
    });
    assert!(after_weak.upgrade().is_none());
    assert_eq!(app.shared.total_island_update_queues(), 0);
}

#[test]
fn idle_surface_builder_defaults_normalization_and_handle_release_queues() {
    use std::time::Duration;

    // 1. App::web_idle_surface_reconfigure defaults to 3s and normalizes Some(ZERO) -> None.
    let spec = crate::AppSpec::new("IdleSurf", (320.0, 240.0), || (), |_, _| crate::el());
    let app_default = crate::App::new(spec);
    assert_eq!(app_default.web_idle_surface_reconfigure, Some(Duration::from_secs(3)));

    let spec_zero = crate::AppSpec::new("IdleZero", (320.0, 240.0), || (), |_, _| crate::el());
    let app_zero = crate::App::new(spec_zero).web_idle_surface_reconfigure(Some(Duration::ZERO));
    assert_eq!(app_zero.web_idle_surface_reconfigure, None);

    let spec_custom = crate::AppSpec::new("IdleCustom", (320.0, 240.0), || (), |_, _| crate::el());
    let app_custom = crate::App::new(spec_custom).web_idle_surface_reconfigure(Some(Duration::from_secs(8)));
    assert_eq!(app_custom.web_idle_surface_reconfigure, Some(Duration::from_secs(8)));

    // 2. WebIsland::web_idle_surface_reconfigure defaults to None (inherit) and normalizes ZERO -> Some(None).
    let island_inherit = crate::WebIsland::<()>::new("i-inherit", |_, _| crate::el());
    assert_eq!(island_inherit.web_idle_surface_reconfigure, None);
    let island_opt_out = crate::WebIsland::<()>::new("i-off", |_, _| crate::el())
        .web_idle_surface_reconfigure(Some(Duration::ZERO));
    assert_eq!(island_opt_out.web_idle_surface_reconfigure, Some(None));
    let island_custom = crate::WebIsland::<()>::new("i-5s", |_, _| crate::el())
        .web_idle_surface_reconfigure(Some(Duration::from_secs(5)));
    assert_eq!(island_custom.web_idle_surface_reconfigure, Some(Some(Duration::from_secs(5))));

    // 3. AppHandle::release_surface_buffers queues on dedicated AtomicBool, wakes loop, NEVER sets requests.woken.
    let handle = app_default.handle();
    let app_wakes = Arc::new(AtomicUsize::new(0));
    let wakes_clone = Arc::clone(&app_wakes);
    app_default.shared.core.connect(Arc::new(move || {
        wakes_clone.fetch_add(1, Ordering::Relaxed);
    }));
    let initial_wakes = app_wakes.load(Ordering::Relaxed);

    handle.release_surface_buffers();
    assert_eq!(app_wakes.load(Ordering::Relaxed), initial_wakes + 1);
    let reqs = app_default.shared.core.take_window();
    assert!(!reqs.woken, "release_surface_buffers must never set WindowRequests::woken");
    assert!(app_default.shared.core.take_release_surface_buffers());
    assert!(!app_default.shared.core.take_release_surface_buffers());

    // Closing the host clears any pending flag and ignores subsequent release requests.
    handle.release_surface_buffers();
    app_default.shared.core.close_host();
    assert!(!app_default.shared.core.take_release_surface_buffers());
    let wakes_after_close = app_wakes.load(Ordering::Relaxed);
    handle.release_surface_buffers();
    assert_eq!(app_wakes.load(Ordering::Relaxed), wakes_after_close);
    assert!(!app_default.shared.core.take_release_surface_buffers());

    // 4. IslandHandle::release_surface_buffers: no-op before mount, wakes while mounted, cleared on unmount/fail.
    let island_handle = crate::IslandHandle::new("chart-release");
    let island_wakes = Arc::new(AtomicUsize::new(0));
    let iw = Arc::clone(&island_wakes);
    island_handle.inner.connect(Arc::new(move || {
        iw.fetch_add(1, Ordering::Relaxed);
    }));

    // Before mount -> safe no-op.
    island_handle.release_surface_buffers();
    assert_eq!(island_wakes.load(Ordering::Relaxed), 0);
    assert!(!island_handle.inner.take_release_surface_buffers());

    // Mounted -> sets dedicated flag and notifies waker.
    island_handle.inner.mark_mounted(true);
    island_handle.release_surface_buffers();
    assert_eq!(island_wakes.load(Ordering::Relaxed), 1);
    assert!(island_handle.inner.take_release_surface_buffers());
    assert!(!island_handle.inner.take_release_surface_buffers());

    // Unmount clears pending flag and blocks later calls.
    island_handle.release_surface_buffers();
    island_handle.unmount();
    assert!(!island_handle.inner.take_release_surface_buffers());
    let wakes_after_unmount = island_wakes.load(Ordering::Relaxed);
    island_handle.release_surface_buffers();
    assert_eq!(island_wakes.load(Ordering::Relaxed), wakes_after_unmount);
    assert!(!island_handle.inner.take_release_surface_buffers());

    // Mount failure also clears pending flag.
    let failing = crate::IslandHandle::new("chart-fail");
    failing.inner.mark_mounted(true);
    failing.release_surface_buffers();
    failing.inner.fail("failed");
    assert!(!failing.inner.take_release_surface_buffers());
}

#[test]
fn app_whole_frames_stored_in_window_options_extra_and_survives_window_options() {
    let app_default = crate::App::new(crate::AppSpec::new("A", (100.0, 100.0), || (), |_, _| crate::el()));
    assert!(!app_default.window_options.is_whole_frames());
    assert!(app_default.window_options.extra.is_none());

    let app_enabled = crate::App::new(crate::AppSpec::new("A", (100.0, 100.0), || (), |_, _| crate::el()))
        .whole_frames(true)
        .window_options(crate::WindowOptions::default());
    assert!(app_enabled.window_options.is_whole_frames());
    assert!(!app_enabled.whole_frames(false).window_options.is_whole_frames());

    // False on a fresh app avoids allocating `Box<WindowOptionsExtra>`.
    let app_false = crate::App::new(crate::AppSpec::new("A", (100.0, 100.0), || (), |_, _| crate::el())).whole_frames(false);
    assert!(app_false.window_options.extra.is_none());
}
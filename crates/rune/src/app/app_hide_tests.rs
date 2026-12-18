use std::num::NonZeroU64;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use crate::el::{AppHideRequest, El, Tx, el};
use crate::runtime::{Cx, Env, Runtime};
use crate::{App, AppSpec, SharedWindowSpec};

fn spec() -> AppSpec<u32> {
    AppSpec::new(
        "app-hide-test",
        (120.0, 80.0),
        || 0,
        |_: &u32, _: &mut Cx<u32>| el(),
    )
}

#[test]
fn tx_hide_and_unhide_coalesce_last_wins_and_mark_tx_dirty() {
    assert!(Tx::default().is_clean_for_text_coalesce());

    let mut hide = Tx::default();
    hide.hide_app();
    assert!(!hide.is_clean_for_text_coalesce());
    assert_eq!(
        hide.cold().and_then(|c| c.app_hide).map(|(_, r)| r),
        Some(AppHideRequest::Hide)
    );

    let mut unhide = Tx::default();
    unhide.unhide_app();
    assert!(!unhide.is_clean_for_text_coalesce());
    assert_eq!(
        unhide.cold().and_then(|c| c.app_hide).map(|(_, r)| r),
        Some(AppHideRequest::Unhide)
    );

    // Merging keeps the later request and ignores an empty trailing Tx.
    crate::runtime::input::action::merge(&mut hide, unhide);
    assert_eq!(
        hide.cold().and_then(|c| c.app_hide).map(|(_, r)| r),
        Some(AppHideRequest::Unhide)
    );
    crate::runtime::input::action::merge(&mut hide, Tx::default());
    assert_eq!(
        hide.cold().and_then(|c| c.app_hide).map(|(_, r)| r),
        Some(AppHideRequest::Unhide)
    );

    let mut rt = Runtime::new(
        0u32,
        |_: &u32, _: &mut Cx<u32>| el(),
        (100.0, 60.0),
        Env::default(),
    );
    assert_eq!(rt.take_app_hide_request(), None);
    rt.update(|_, tx| {
        tx.hide_app();
        tx.unhide_app();
        tx.hide_app();
    });
    assert_eq!(rt.take_app_hide_request(), Some(AppHideRequest::Hide));
    assert_eq!(rt.take_app_hide_request(), None);
}

#[test]
fn app_handle_hide_and_unhide_coalesce_wake_and_preserve_other_requests() {
    let app = App::new(spec());
    let handle = app.handle();
    let wakes = Arc::new(AtomicUsize::new(0));
    let w = Arc::clone(&wakes);
    app.shared.connect(Arc::new(move || {
        w.fetch_add(1, Ordering::Relaxed);
    }));
    let before = wakes.load(Ordering::Relaxed);

    handle.set_position((10, 20));
    handle.show();
    handle.focus();
    handle.hide_app();
    handle.unhide_app();
    assert_eq!(wakes.load(Ordering::Relaxed), before + 5);
    let reqs = app.shared.take();
    assert_eq!(reqs.app_hide.map(|(_, r)| r), Some(AppHideRequest::Unhide));
    assert_eq!(reqs.window, Some(super::WindowRequest::Show));
    assert_eq!(reqs.activation, Some(super::Activation::Focus));
    assert_eq!(reqs.position, Some((10, 20)));
    assert_eq!(app.shared.take().app_hide, None);

    handle.unhide_app();
    handle.hide_app();
    #[cfg(not(target_arch = "wasm32"))]
    {
        assert!(app.shared.core.asks_window());
        let drained = app.shared.take();
        assert!(!drained.only_updates());
        assert!(!drained.poll_only());
        assert_eq!(drained.app_hide.map(|(_, r)| r), Some(AppHideRequest::Hide));
    }
    #[cfg(target_arch = "wasm32")]
    assert_eq!(
        app.shared.take().app_hide.map(|(_, r)| r),
        Some(AppHideRequest::Hide)
    );
}

#[test]
fn headless_runtime_latches_app_hide_and_ignores_stale_orders() {
    let app = App::new(spec());
    let handle = app.handle();
    // Pre-runtime call drains on the first frame, matching AppHandle::update.
    handle.hide_app();
    let mut rt = app.headless_runtime((120.0, 80.0), Env::default());
    assert_eq!(rt.take_app_hide_request(), None);
    rt.frame(0.0);
    assert_eq!(rt.take_app_hide_request(), Some(AppHideRequest::Hide));
    assert_eq!(rt.take_app_hide_request(), None);

    // Handle call queued after a Tx call inside an update wins because its monotonic order is higher.
    let h2 = handle.clone();
    handle.update(move |_, tx| {
        tx.unhide_app();
        h2.hide_app();
    });
    rt.frame(0.0);
    assert_eq!(rt.take_app_hide_request(), Some(AppHideRequest::Hide));

    // A stale handle request cannot resurrect after a newer Tx request was already consumed.
    handle.hide_app();
    rt.update(|_, tx| tx.unhide_app());
    assert_eq!(rt.take_app_hide_request(), Some(AppHideRequest::Unhide));
    rt.frame(0.0);
    assert_eq!(rt.take_app_hide_request(), None);

    // Explicit lower order passed to latch_app_hide is rejected.
    let hi = NonZeroU64::new(u64::MAX - 1).unwrap();
    let lo = NonZeroU64::new(1).unwrap();
    let mut fresh = Runtime::new(
        0u32,
        |_: &u32, _: &mut Cx<u32>| el(),
        (40.0, 40.0),
        Env::default(),
    );
    fresh
        .core_mut()
        .host
        .latch_app_hide(hi, AppHideRequest::Unhide);
    fresh
        .core_mut()
        .host
        .latch_app_hide(lo, AppHideRequest::Hide);
    assert_eq!(fresh.take_app_hide_request(), Some(AppHideRequest::Unhide));
    fresh
        .core_mut()
        .host
        .latch_app_hide(lo, AppHideRequest::Hide);
    assert_eq!(fresh.take_app_hide_request(), None);
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn drain_window_latches_app_hide_and_non_macos_consumes_cleanly() {
    let app = App::new(spec());
    let handle = app.handle();
    let mut rt = Runtime::new(
        0u32,
        |_: &u32, _: &mut Cx<u32>| el(),
        (100.0, 60.0),
        Env::default(),
    );
    handle.hide_app();
    let batch = app.shared.drain_window(&mut rt, |_| {});
    assert_eq!(batch.app_hide.map(|(_, r)| r), Some(AppHideRequest::Hide));
    assert_eq!(rt.take_app_hide_request(), Some(AppHideRequest::Hide));
    assert_eq!(rt.take_app_hide_request(), None);

    // Closed app handle ignores subsequent hide/unhide requests.
    app.shared.close_host();
    handle.hide_app();
    assert_eq!(app.shared.take().app_hide, None);
}

#[test]
fn secondary_headless_window_forwards_app_hide_including_on_close() {
    fn sec_view(_: &u32, _: &mut Cx<u32>) -> El {
        el()
    }
    let mut app = App::new(spec());
    let _sec = app.shared_window(SharedWindowSpec::new(
        "sec",
        "Secondary",
        (80.0, 60.0),
        sec_view,
    ));
    let mut rt = app.headless_runtime((120.0, 80.0), Env::default());
    rt.frame(0.0);

    assert!(
        rt.with_window("sec", |w| w.update(|_, tx| tx.hide_app()))
            .is_some()
    );
    rt.frame(0.0);
    assert_eq!(rt.take_app_hide_request(), Some(AppHideRequest::Hide));

    assert!(
        rt.with_window("sec", |w| {
            w.update(|_, tx| {
                tx.unhide_app();
                tx.close_window();
            });
        })
        .is_some()
    );
    rt.frame(0.0);
    assert_eq!(rt.take_app_hide_request(), Some(AppHideRequest::Unhide));
    assert_eq!(rt.take_app_hide_request(), None);
}

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[test]
fn finishing_secondary_window_dispatches_app_hide_unless_quitting() {
    use crate::platform::reopen::{dispatch_app_hide_with_flags, record_app_hide_for_test};

    let mut rt = Runtime::new(
        0u32,
        |_: &u32, _: &mut Cx<u32>| el(),
        (100.0, 60.0),
        Env::default(),
    );
    rt.update(|_, tx| {
        tx.close_window();
        tx.hide_app();
    });
    let ((dispatched, before_called), log) = record_app_hide_for_test(|| {
        let mut called = false;
        let ok = dispatch_app_hide_with_flags(rt.core_mut(), false, false, || called = true);
        (ok, called)
    });
    assert!(dispatched && before_called);
    assert_eq!(log.len(), 1);
    assert_eq!(log[0].1, AppHideRequest::Hide);
    assert_eq!(rt.take_app_hide_request(), None);

    // Exiting or pending quit skips dispatching whole-app hide while still consuming the slot.
    for (exiting, pending_quit) in [(true, false), (false, true), (true, true)] {
        rt.update(|_, tx| tx.hide_app());
        let (ok, log) = record_app_hide_for_test(|| {
            dispatch_app_hide_with_flags(rt.core_mut(), exiting, pending_quit, || {
                panic!(
                    "must not apply hide_app when exiting={exiting} pending_quit={pending_quit}"
                );
            })
        });
        assert!(!ok);
        assert!(log.is_empty());
        assert_eq!(rt.take_app_hide_request(), None);
    }
}

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[test]
fn overlay_handlers_consume_and_dispatch_app_hide_including_on_close() {
    use crate::overlay::{AppOverlayDefaults, OverlayHost};
    use crate::platform::reopen::record_app_hide_for_test;
    use crate::{OverlayOptions, OverlaySpec};

    fn ov_view(_: &u32, _: &mut Cx<u32>) -> El {
        el()
    }
    let app = spec();
    let ov_spec = OverlaySpec::new("ov-hide", app.size, ov_view).options(OverlayOptions::default());
    let (mut host, handle) = OverlayHost::new(ov_spec, 0u32, &app, AppOverlayDefaults::default());

    handle.update(|_, tx| tx.hide_app());
    let ((), log) = record_app_hide_for_test(|| host.drain_updates_for_test());
    assert_eq!(log.len(), 1);
    assert_eq!(log[0].1, AppHideRequest::Hide);
    assert!(!host.app.rt().host.has_app_hide_request());

    // Closing the overlay via `Tx::close_window()` alongside `Tx::unhide_app()` still dispatches.
    handle.update(|_, tx| {
        tx.close_window();
        tx.unhide_app();
    });
    let (closed, log) = record_app_hide_for_test(|| {
        let _ = host.app.drain_updates();
        host.core.take_shell_close(host.app.as_mut())
    });
    assert!(closed);
    assert_eq!(log.len(), 1);
    assert_eq!(log[0].1, AppHideRequest::Unhide);
    assert!(!host.app.rt().host.has_app_hide_request());
}

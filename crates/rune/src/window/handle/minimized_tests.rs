//! Unit tests for [`WindowHandle::is_minimized`], [`AppHandle::is_minimized`],
//! [`resolve_minimized_state`], lifecycle resets, and platform cache/observer transitions.

use std::sync::atomic::AtomicU8;

use super::*;
use crate::{App, AppSpec, el};

fn dummy_app_handle() -> crate::AppHandle<()> {
    App::new(AppSpec::new("MinTest", (320.0, 200.0), || (), |_, _| el())).handle()
}

const SHOWN_WINDOW: MinimizedContext = MinimizedContext {
    closed: false,
    shown: true,
    non_winit: false,
    has_window: true,
    panel: false,
};

#[test]
fn uncreated_window_and_app_handles_return_none() {
    let window = WindowHandle::new("uncreated");
    let app = dummy_app_handle();
    assert_eq!(window.is_minimized(), None);
    assert_eq!(app.is_minimized(), None);

    app.shared
        .core
        .set_native_window(Some(Arc::downgrade(&window.native)));
    assert_eq!(window.is_minimized(), None);
    assert_eq!(app.is_minimized(), None);
}

#[test]
fn resolve_returns_none_when_uncreated_hidden_closed_or_non_winit() {
    let cache = AtomicU8::new(encode_minimized(Some(true)));
    let queried = AtomicBool::new(false);
    let check = |ctx: MinimizedContext| {
        queried.store(false, Ordering::SeqCst);
        let result = resolve_minimized_state(ctx, &cache, || {
            queried.store(true, Ordering::SeqCst);
            PlatformMinimized::Live(Some(true))
        });
        assert!(
            !queried.load(Ordering::SeqCst),
            "must short-circuit without backend query"
        );
        result
    };

    // Uncreated: no native window, not shown.
    assert_eq!(check(MinimizedContext::default()), None);
    // Hidden while keeping native window (release_gpu_when_hidden = false): must return None.
    assert_eq!(
        check(MinimizedContext {
            has_window: true,
            ..MinimizedContext::default()
        }),
        None
    );
    // Hidden with released native window (release_gpu_when_hidden = true): identical None.
    assert_eq!(
        check(MinimizedContext {
            shown: false,
            has_window: false,
            ..MinimizedContext::default()
        }),
        None
    );
    // Hidden adopted macOS panel: still None while hidden.
    assert_eq!(
        check(MinimizedContext {
            has_window: true,
            panel: true,
            ..MinimizedContext::default()
        }),
        None
    );
    // Closed even if shown/window/panel flags were stale.
    assert_eq!(
        check(MinimizedContext {
            closed: true,
            ..SHOWN_WINDOW
        }),
        None
    );
    assert_eq!(
        check(MinimizedContext {
            closed: true,
            panel: true,
            ..SHOWN_WINDOW
        }),
        None
    );
    // Non-winit host (Android/web/callback): always None even when shown.
    assert_eq!(
        check(MinimizedContext {
            non_winit: true,
            ..SHOWN_WINDOW
        }),
        None
    );
    assert_eq!(
        check(MinimizedContext {
            non_winit: true,
            panel: true,
            ..SHOWN_WINDOW
        }),
        None
    );
    // Shown flag set without a live winit window (e.g. headless or destroyed HWND race).
    assert_eq!(
        check(MinimizedContext {
            has_window: false,
            ..SHOWN_WINDOW
        }),
        None
    );
}

#[test]
fn adopted_macos_panel_returns_some_false_without_querying_source_window() {
    let cache = AtomicU8::new(encode_minimized(Some(true)));
    let queried = AtomicBool::new(false);
    let result = resolve_minimized_state(
        MinimizedContext {
            panel: true,
            ..SHOWN_WINDOW
        },
        &cache,
        || {
            queried.store(true, Ordering::SeqCst);
            PlatformMinimized::Live(Some(true))
        },
    );
    assert_eq!(result, Some(false));
    assert!(
        !queried.load(Ordering::SeqCst),
        "adopted NSPanel must not touch source NSWindow"
    );
}

#[test]
fn wayland_and_unsupported_backends_return_none() {
    let cache = AtomicU8::new(MINIMIZED_UNKNOWN);
    let result = resolve_minimized_state(SHOWN_WINDOW, &cache, || PlatformMinimized::Live(None));
    assert_eq!(result, None);
    assert_eq!(cache.load(Ordering::Acquire), MINIMIZED_UNKNOWN);
}

#[test]
fn win32_and_x11_live_queries_report_false_true_and_hide_parity() {
    let cache = AtomicU8::new(MINIMIZED_UNKNOWN);

    // Shown and restored.
    assert_eq!(
        resolve_minimized_state(SHOWN_WINDOW, &cache, || PlatformMinimized::Live(Some(false))),
        Some(false)
    );
    // Shown and minimized.
    assert_eq!(
        resolve_minimized_state(SHOWN_WINDOW, &cache, || PlatformMinimized::Live(Some(true))),
        Some(true)
    );
    // Hidden while retaining native window (`release_gpu_when_hidden(false)`) => None.
    assert_eq!(
        resolve_minimized_state(
            MinimizedContext {
                shown: false,
                ..SHOWN_WINDOW
            },
            &cache,
            || panic!("hidden window must not query Win32/X11"),
        ),
        None
    );
    // Shown again and deminiaturized/restored.
    assert_eq!(
        resolve_minimized_state(SHOWN_WINDOW, &cache, || PlatformMinimized::Live(Some(false))),
        Some(false)
    );
    // Destroyed HWND race returns None instead of stale cached state.
    assert_eq!(
        resolve_minimized_state(SHOWN_WINDOW, &cache, || PlatformMinimized::Live(None)),
        None
    );
}

#[test]
fn macos_main_thread_refreshes_cache_and_off_thread_reads_atomically() {
    let cache = AtomicU8::new(MINIMIZED_UNKNOWN);

    // Off-thread read before any cache seed returns None.
    assert_eq!(
        resolve_minimized_state(SHOWN_WINDOW, &cache, || PlatformMinimized::UseCache),
        None
    );

    // Main-thread live query returns Some(false) and refreshes cache.
    assert_eq!(
        resolve_minimized_state(SHOWN_WINDOW, &cache, || PlatformMinimized::Live(Some(false))),
        Some(false)
    );
    assert_eq!(decode_minimized(cache.load(Ordering::Acquire)), Some(false));

    // Off-thread read observes cached Some(false) without blocking on main.
    assert_eq!(
        resolve_minimized_state(SHOWN_WINDOW, &cache, || PlatformMinimized::UseCache),
        Some(false)
    );

    // Simulated NSWindowDidMiniaturizeNotification updates cache to Some(true).
    cache.store(encode_minimized(Some(true)), Ordering::Release);
    assert_eq!(
        resolve_minimized_state(SHOWN_WINDOW, &cache, || PlatformMinimized::UseCache),
        Some(true)
    );

    // Main-thread live query agrees and keeps cache synchronized.
    assert_eq!(
        resolve_minimized_state(SHOWN_WINDOW, &cache, || PlatformMinimized::Live(Some(true))),
        Some(true)
    );

    // Simulated NSWindowDidDeminiaturizeNotification clears cache back to Some(false).
    cache.store(encode_minimized(Some(false)), Ordering::Release);
    assert_eq!(
        resolve_minimized_state(SHOWN_WINDOW, &cache, || PlatformMinimized::UseCache),
        Some(false)
    );

    // Main-thread query with detached NSWindow returns None rather than stale cache.
    assert_eq!(
        resolve_minimized_state(SHOWN_WINDOW, &cache, || PlatformMinimized::Live(None)),
        None
    );
}

#[test]
fn clear_and_close_reset_shown_panel_and_minimized_cache() {
    let handle = WindowHandle::new("lifecycle");
    handle.set_shown(true);
    handle.native.panel.store(true, Ordering::Release);
    handle
        .native
        .minimized
        .store(encode_minimized(Some(true)), Ordering::Release);

    handle.clear_minimized_state();
    assert!(!handle.native.shown.load(Ordering::Acquire));
    assert!(!handle.native.panel.load(Ordering::Acquire));
    assert_eq!(
        handle.native.minimized.load(Ordering::Acquire),
        MINIMIZED_UNKNOWN
    );
    assert_eq!(handle.is_minimized(), None);

    handle.set_shown(true);
    handle.native.panel.store(true, Ordering::Release);
    handle
        .native
        .minimized
        .store(encode_minimized(Some(true)), Ordering::Release);
    handle.mark_closed(None);
    assert!(handle.is_closed());
    assert!(!handle.native.shown.load(Ordering::Acquire));
    assert!(!handle.native.panel.load(Ordering::Acquire));
    assert_eq!(
        handle.native.minimized.load(Ordering::Acquire),
        MINIMIZED_UNKNOWN
    );
    assert_eq!(handle.is_minimized(), None);
}

#[test]
fn app_handle_and_window_handle_parity_including_poisoned_mutexes_and_close() {
    let window = WindowHandle::new("parity");
    let app = dummy_app_handle();
    app.shared
        .core
        .set_native_window(Some(Arc::downgrade(&window.native)));

    // Non-winit callback host reports None on both handles even when shown.
    window.bind_callback(Arc::new(|_| {}), 0);
    window.set_shown(true);
    app.shared.core.set_visible(true);
    assert_eq!(window.is_minimized(), None);
    assert_eq!(app.is_minimized(), None);

    // Poison both NativeWindow::window and SharedCore::native_window mutexes.
    let fresh_window = WindowHandle::new("poison");
    let fresh_app = dummy_app_handle();
    fresh_app
        .shared
        .core
        .set_native_window(Some(Arc::downgrade(&fresh_window.native)));
    fresh_window.set_shown(true);
    fresh_app.shared.core.set_visible(true);

    assert!(std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _guard = fresh_window.native.window.lock().unwrap();
        panic!("poison native window mutex");
    }))
    .is_err());
    assert!(std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _guard = fresh_app.shared.core.native_window_mutex().lock().unwrap();
        panic!("poison shared core native_window mutex");
    }))
    .is_err());
    assert!(fresh_window.native.window.is_poisoned());
    assert!(fresh_app.shared.core.native_window_mutex().is_poisoned());

    // Neither handle panics; both return None.
    assert_eq!(fresh_window.is_minimized(), None);
    assert_eq!(fresh_app.is_minimized(), None);

    // Dropping the WindowHandle expires Weak; AppHandle returns None cleanly.
    drop(fresh_window);
    assert_eq!(fresh_app.is_minimized(), None);

    // close_host clears native_window even when previously poisoned.
    fresh_app.shared.core.close_host();
    assert_eq!(fresh_app.is_minimized(), None);
    assert!(crate::sync::lock_unpoisoned(fresh_app.shared.core.native_window_mutex()).is_none());
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn handles_are_safe_to_query_from_background_thread() {
    let window = WindowHandle::new("bg");
    let app = dummy_app_handle();
    app.shared
        .core
        .set_native_window(Some(Arc::downgrade(&window.native)));
    window.set_shown(true);
    app.shared.core.set_visible(true);

    let window_bg = window.clone();
    let app_bg = app.clone();
    let (win_res, app_res) =
        std::thread::spawn(move || (window_bg.is_minimized(), app_bg.is_minimized()))
            .join()
            .expect("background query thread");
    assert_eq!(win_res, None);
    assert_eq!(app_res, None);
}

#[cfg(target_os = "macos")]
#[test]
#[allow(unsafe_code)]
fn macos_miniaturize_observer_tracks_notifications_and_unregisters_on_drop() {
    use objc2::runtime::AnyObject;
    use objc2_foundation::{NSNotificationCenter, NSObject, NSString};

    let center = NSNotificationCenter::new();
    let this_win = NSObject::new();
    let other_win = NSObject::new();
    let this_obj: &AnyObject = &this_win;
    let other_obj: &AnyObject = &other_win;

    let handle = WindowHandle::new("mac-obs");
    let weak = Arc::downgrade(&handle.native);
    let observer = crate::platform::macos::MiniaturizeObserver::from_center(
        center.clone(),
        this_obj,
        Arc::new(move |minimized| {
            if let Some(native) = weak.upgrade() {
                native
                    .minimized
                    .store(encode_minimized(Some(minimized)), Ordering::Release);
            }
        }),
    );

    let post = |name: &str, object: &AnyObject| {
        let ns_name = NSString::from_str(name);
        // SAFETY: `center` is a local `NSNotificationCenter` and `object` is live for the call.
        unsafe { center.postNotificationName_object(&ns_name, Some(object)) };
    };

    // Unrelated window notifications are ignored.
    post("NSWindowDidMiniaturizeNotification", other_obj);
    assert_eq!(
        decode_minimized(handle.native.minimized.load(Ordering::Acquire)),
        None
    );

    // Target window miniaturize/deminiaturize updates cache atomically.
    post("NSWindowDidMiniaturizeNotification", this_obj);
    assert_eq!(
        decode_minimized(handle.native.minimized.load(Ordering::Acquire)),
        Some(true)
    );
    post("NSWindowDidDeminiaturizeNotification", this_obj);
    assert_eq!(
        decode_minimized(handle.native.minimized.load(Ordering::Acquire)),
        Some(false)
    );

    // Dropping the observer unregisters cleanly before NSWindow teardown.
    drop(observer);
    post("NSWindowDidMiniaturizeNotification", this_obj);
    assert_eq!(
        decode_minimized(handle.native.minimized.load(Ordering::Acquire)),
        Some(false)
    );
}
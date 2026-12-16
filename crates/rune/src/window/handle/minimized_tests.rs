//! Unit tests for [`WindowHandle::is_minimized`], [`AppHandle::is_minimized`],
//! [`resolve_minimized_state`], lifecycle resets, and platform cache/observer transitions.

use std::sync::atomic::AtomicU8;

use super::*;
use crate::{App, AppSpec, el};

fn dummy_app_handle() -> crate::AppHandle<()> {
    App::new(AppSpec::new("MinTest", (320.0, 200.0), || (), |_, _| el())).handle()
}

const SHOWN_WINDOW: MinimizedFlags = MinimizedFlags {
    closed: false,
    shown: true,
    non_winit: false,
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
    let check = |flags: MinimizedFlags, strategy: MinimizedStrategy| {
        queried.store(false, Ordering::SeqCst);
        let result = resolve_minimized_state(flags, strategy, &cache, || {
            queried.store(true, Ordering::SeqCst);
            Some(true)
        });
        assert!(
            !queried.load(Ordering::SeqCst),
            "must short-circuit without backend query or Weak::upgrade"
        );
        result
    };

    for strategy in [MinimizedStrategy::Live, MinimizedStrategy::CachedOnly] {
        // Uncreated / hidden: not shown.
        assert_eq!(check(MinimizedFlags::default(), strategy), None);
        // Hidden adopted macOS panel: still None while hidden.
        assert_eq!(
            check(
                MinimizedFlags {
                    panel: true,
                    ..MinimizedFlags::default()
                },
                strategy
            ),
            None
        );
        // Closed even if shown/panel flags were stale.
        assert_eq!(
            check(
                MinimizedFlags {
                    closed: true,
                    ..SHOWN_WINDOW
                },
                strategy
            ),
            None
        );
        assert_eq!(
            check(
                MinimizedFlags {
                    closed: true,
                    panel: true,
                    ..SHOWN_WINDOW
                },
                strategy
            ),
            None
        );
        // Non-winit host (Android/web/callback): always None even when shown.
        assert_eq!(
            check(
                MinimizedFlags {
                    non_winit: true,
                    ..SHOWN_WINDOW
                },
                strategy
            ),
            None
        );
        assert_eq!(
            check(
                MinimizedFlags {
                    non_winit: true,
                    panel: true,
                    ..SHOWN_WINDOW
                },
                strategy
            ),
            None
        );
    }
}

#[test]
fn adopted_macos_panel_returns_some_false_without_querying_source_window() {
    let cache = AtomicU8::new(encode_minimized(Some(true)));
    for strategy in [MinimizedStrategy::Live, MinimizedStrategy::CachedOnly] {
        let result = resolve_minimized_state(
            MinimizedFlags {
                panel: true,
                ..SHOWN_WINDOW
            },
            strategy,
            &cache,
            || panic!("adopted NSPanel must not upgrade Weak<Window> or touch source NSWindow"),
        );
        assert_eq!(result, Some(false));
    }
}

#[test]
fn wayland_and_unsupported_backends_return_none() {
    let cache = AtomicU8::new(MINIMIZED_UNKNOWN);
    let result = resolve_minimized_state(SHOWN_WINDOW, MinimizedStrategy::Live, &cache, || None);
    assert_eq!(result, None);
    assert_eq!(cache.load(Ordering::Acquire), MINIMIZED_UNKNOWN);
}

#[test]
fn win32_and_x11_live_queries_report_false_true_and_hide_parity() {
    let cache = AtomicU8::new(MINIMIZED_UNKNOWN);

    // Shown and restored.
    assert_eq!(
        resolve_minimized_state(SHOWN_WINDOW, MinimizedStrategy::Live, &cache, || Some(false)),
        Some(false)
    );
    // Shown and minimized.
    assert_eq!(
        resolve_minimized_state(SHOWN_WINDOW, MinimizedStrategy::Live, &cache, || Some(true)),
        Some(true)
    );
    // Hidden while retaining native window (`release_gpu_when_hidden(false)`) => None.
    assert_eq!(
        resolve_minimized_state(
            MinimizedFlags {
                shown: false,
                ..SHOWN_WINDOW
            },
            MinimizedStrategy::Live,
            &cache,
            || panic!("hidden window must not query Win32/X11"),
        ),
        None
    );
    // Shown again and restored.
    assert_eq!(
        resolve_minimized_state(SHOWN_WINDOW, MinimizedStrategy::Live, &cache, || Some(false)),
        Some(false)
    );
    // Destroyed HWND or expired Weak<Window> race returns None instead of stale cached state.
    assert_eq!(
        resolve_minimized_state(SHOWN_WINDOW, MinimizedStrategy::Live, &cache, || None),
        None
    );
}

#[test]
fn macos_main_thread_refreshes_cache_and_off_thread_never_upgrades_window() {
    let cache = AtomicU8::new(MINIMIZED_UNKNOWN);

    // Off-thread read before any cache seed returns None without calling live query / Weak::upgrade.
    assert_eq!(
        resolve_minimized_state(SHOWN_WINDOW, MinimizedStrategy::CachedOnly, &cache, || {
            panic!("off-thread cache read must never upgrade Weak<Window>")
        }),
        None
    );

    // Main-thread live query returns Some(false) and refreshes cache.
    assert_eq!(
        resolve_minimized_state(SHOWN_WINDOW, MinimizedStrategy::Live, &cache, || Some(false)),
        Some(false)
    );
    assert_eq!(decode_minimized(cache.load(Ordering::Acquire)), Some(false));

    // Off-thread read observes cached Some(false) without upgrading Weak<Window>.
    assert_eq!(
        resolve_minimized_state(SHOWN_WINDOW, MinimizedStrategy::CachedOnly, &cache, || {
            panic!("off-thread cache read must never upgrade Weak<Window>")
        }),
        Some(false)
    );

    // Simulated NSWindowDidMiniaturizeNotification updates cache to Some(true).
    cache.store(encode_minimized(Some(true)), Ordering::Release);
    assert_eq!(
        resolve_minimized_state(SHOWN_WINDOW, MinimizedStrategy::CachedOnly, &cache, || {
            panic!("off-thread cache read must never upgrade Weak<Window>")
        }),
        Some(true)
    );

    // Main-thread live query agrees and keeps cache synchronized.
    assert_eq!(
        resolve_minimized_state(SHOWN_WINDOW, MinimizedStrategy::Live, &cache, || Some(true)),
        Some(true)
    );

    // Simulated NSWindowDidDeminiaturizeNotification clears cache back to Some(false).
    cache.store(encode_minimized(Some(false)), Ordering::Release);
    assert_eq!(
        resolve_minimized_state(SHOWN_WINDOW, MinimizedStrategy::CachedOnly, &cache, || {
            panic!("off-thread cache read must never upgrade Weak<Window>")
        }),
        Some(false)
    );

    // Main-thread query with detached NSWindow returns None rather than stale cache.
    assert_eq!(
        resolve_minimized_state(SHOWN_WINDOW, MinimizedStrategy::Live, &cache, || None),
        None
    );
}

#[test]
fn clear_hide_and_close_reset_minimized_state_and_transparency_hide_is_immediate() {
    let handle = WindowHandle::new("lifecycle");
    let app = dummy_app_handle();
    app.shared
        .core
        .set_native_window(Some(Arc::downgrade(&handle.native)));

    // Simulate shown window with cached minimized state and (on macOS) panel flag.
    handle.set_shown(true);
    app.shared.core.set_visible(true);
    handle.native.panel.store(true, Ordering::Release);
    handle
        .native
        .minimized
        .store(encode_minimized(Some(true)), Ordering::Release);
    #[cfg(target_os = "windows")]
    handle.native.hwnd.store(1234, Ordering::Release);

    // Hiding via stop_showing clears shown and cached minimized state immediately while
    // retaining native identity (panel / Win32 hwnd) for later re-show without recreation.
    handle.set_shown(false);
    handle.clear_minimized_cache();
    app.shared.core.set_visible(false);
    assert!(!handle.native.shown.load(Ordering::Acquire));
    assert!(handle.native.panel.load(Ordering::Acquire));
    #[cfg(target_os = "windows")]
    assert_eq!(handle.native.hwnd.load(Ordering::Acquire), 1234);
    assert_eq!(
        handle.native.minimized.load(Ordering::Acquire),
        MINIMIZED_UNKNOWN
    );
    assert_eq!(handle.is_minimized(), None);
    assert_eq!(app.is_minimized(), None);

    // Transparency teardown (`teardown_native_window_keeping_gpu`) clears shown, panel,
    // minimized cache, and Win32 hwnd immediately when hiding—before `on_window_released` runs.
    handle.set_shown(true);
    app.shared.core.set_visible(true);
    handle
        .native
        .minimized
        .store(encode_minimized(Some(true)), Ordering::Release);
    app.shared.core.set_visible(false);
    handle.clear_minimized_state();
    assert!(!app.is_visible());
    assert!(!handle.native.shown.load(Ordering::Acquire));
    assert!(!handle.native.panel.load(Ordering::Acquire));
    #[cfg(target_os = "windows")]
    assert_eq!(handle.native.hwnd.load(Ordering::Acquire), 0);
    assert_eq!(
        handle.native.minimized.load(Ordering::Acquire),
        MINIMIZED_UNKNOWN
    );
    assert_eq!(handle.is_minimized(), None);
    assert_eq!(app.is_minimized(), None);

    // Closing resets all state and permanently returns None.
    handle.set_shown(true);
    handle.native.panel.store(true, Ordering::Release);
    handle
        .native
        .minimized
        .store(encode_minimized(Some(true)), Ordering::Release);
    #[cfg(target_os = "windows")]
    handle.native.hwnd.store(5678, Ordering::Release);
    handle.mark_closed(None);
    assert!(handle.is_closed());
    assert!(!handle.native.shown.load(Ordering::Acquire));
    assert!(!handle.native.panel.load(Ordering::Acquire));
    #[cfg(target_os = "windows")]
    assert_eq!(handle.native.hwnd.load(Ordering::Acquire), 0);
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

#[cfg(target_os = "windows")]
#[test]
fn win32_background_query_never_locks_window_mutex_and_rejects_null_hwnd() {
    let handle = WindowHandle::new("win32-lockfree");
    let app = dummy_app_handle();
    app.shared
        .core
        .set_native_window(Some(Arc::downgrade(&handle.native)));
    handle.set_shown(true);
    app.shared.core.set_visible(true);
    // Hold `native.window` lock on this thread: if `is_minimized()` touched `self.window` or
    // called `live_window()`, this would deadlock immediately.
    let _hold = handle.native.window.lock().unwrap();
    assert_eq!(handle.is_minimized(), None);
    assert_eq!(app.is_minimized(), None);
    assert_eq!(crate::platform::win32::is_hwnd_minimized(0), None);
}

#[cfg(target_os = "macos")]
#[test]
fn macos_off_main_thread_reads_atomic_cache_without_locking_or_upgrading_window() {
    // libtest runs unit tests on a worker thread (off the AppKit main thread).
    assert!(!crate::platform::macos::is_main_thread());

    let handle = WindowHandle::new("mac-off-main");
    let app = dummy_app_handle();
    app.shared
        .core
        .set_native_window(Some(Arc::downgrade(&handle.native)));
    handle.set_shown(true);
    app.shared.core.set_visible(true);

    // Hold `native.window` lock on this thread: proves off-thread `is_minimized()` never touches
    // `native.window` or upgrades `Weak<Window>` (preventing teardown deadlocks in winit's Drop).
    let _hold = handle.native.window.lock().unwrap();

    assert_eq!(handle.is_minimized(), None);
    assert_eq!(app.is_minimized(), None);

    handle
        .native
        .minimized
        .store(encode_minimized(Some(false)), Ordering::Release);
    assert_eq!(handle.is_minimized(), Some(false));
    assert_eq!(app.is_minimized(), Some(false));

    handle
        .native
        .minimized
        .store(encode_minimized(Some(true)), Ordering::Release);
    assert_eq!(handle.is_minimized(), Some(true));
    assert_eq!(app.is_minimized(), Some(true));

    // Adopted NSPanel short-circuits to Some(false) even if cached value were true.
    handle.native.panel.store(true, Ordering::Release);
    assert_eq!(handle.is_minimized(), Some(false));
    assert_eq!(app.is_minimized(), Some(false));

    // Hiding immediately flips both handles to None.
    handle.set_shown(false);
    assert_eq!(handle.is_minimized(), None);
    assert_eq!(app.is_minimized(), None);
}

#[cfg(target_os = "macos")]
#[test]
#[allow(unsafe_code)]
fn macos_miniaturize_observer_tracks_notifications_and_unregisters_on_drop() {
    use rune_objc::foundation::{NSNotificationCenter, NSObject};
    use rune_objc::{AnyObject, NSString, autoreleasepool};

    autoreleasepool(|| {
        let center = NSNotificationCenter::new();
        let this_win = NSObject::new();
        let other_win = NSObject::new();
        let this_obj = this_win.as_any_object();
        let other_obj = other_win.as_any_object();

        let handle = WindowHandle::new("mac-obs");
        let weak = Arc::downgrade(&handle.native);
        // TODO(rune-objc): pass `center.clone()` and `this_obj` directly once
        // `platform::macos::MiniaturizeObserver::from_center` migrates off `objc2`.
        // SAFETY: `clone().into_raw()` transfers one owned `+1` retain count on the live
        // `NSNotificationCenter` to `objc2::rc::Retained::from_raw`, and `objc2_this` borrows
        // (`+0`) the live `this_win` for the call (both `AnyObject`s are align-1 opaque wrappers).
        let observer = unsafe {
            let objc2_center = objc2::rc::Retained::from_raw(
                center.clone().into_raw().cast::<objc2_foundation::NSNotificationCenter>(),
            )
                .expect("non-null NSNotificationCenter");
            let objc2_this = &*std::ptr::from_ref(this_obj).cast::<objc2::runtime::AnyObject>();
            crate::platform::macos::MiniaturizeObserver::from_center(
                objc2_center,
                objc2_this,
                Arc::new(move |minimized| {
                    if let Some(native) = weak.upgrade() {
                        native
                            .minimized
                            .store(encode_minimized(Some(minimized)), Ordering::Release);
                    }
                }),
            )
        };

        let post = |name: &str, object: &AnyObject| {
            let ns_name = NSString::from_str(name);
            // SAFETY: `center` is a local `NSNotificationCenter` and `object` is live for the call.
            unsafe { center.post_notification_name(&ns_name, Some(object), None) };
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
    });
}
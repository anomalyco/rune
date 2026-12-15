use std::ffi::c_void;
use std::num::{NonZeroIsize, NonZeroU32};
use std::ptr::NonNull;

use crate::raw_window_handle::{
    AndroidNdkWindowHandle, AppKitWindowHandle, RawWindowHandle, UiKitWindowHandle,
    WaylandWindowHandle, WebWindowHandle, Win32WindowHandle, XcbWindowHandle, XlibWindowHandle,
};
use crate::text::TextSystem;
use crate::{
    App, AppSpec, Env, ForegroundRequest, Runtime, SharedWindowSpec, allow_foreground,
    bring_window_to_front, el,
};

use super::{
    ANY_PROCESS_ID, headless_runtime_count, is_capturing, resolve_process_id, with_capture,
};

fn dummy_ptr(addr: usize) -> NonNull<c_void> {
    NonNull::new(std::ptr::without_provenance_mut(addr)).expect("non-zero test address")
}

fn win32_handle(hwnd: isize) -> RawWindowHandle {
    RawWindowHandle::Win32(Win32WindowHandle::new(
        NonZeroIsize::new(hwnd).expect("non-zero HWND"),
    ))
}

#[test]
fn resolve_process_id_maps_some_and_none_to_asfw_any() {
    assert_eq!(resolve_process_id(Some(4242)), 4242);
    assert_eq!(resolve_process_id(Some(0)), 0);
    assert_eq!(resolve_process_id(Some(u32::MAX - 1)), u32::MAX - 1);
    assert_eq!(resolve_process_id(None), ANY_PROCESS_ID);
    assert_eq!(ANY_PROCESS_ID, u32::MAX);

    #[cfg(target_os = "windows")]
    assert_eq!(
        ANY_PROCESS_ID,
        windows_sys::Win32::UI::WindowsAndMessaging::ASFW_ANY
    );
}

#[test]
fn allow_foreground_captures_specific_pid_and_any_process() {
    let (results, captured) = with_capture(|| {
        let specific = allow_foreground(Some(9876));
        let any = allow_foreground(None);
        let second = allow_foreground(Some(1));
        (specific, any, second)
    });

    assert_eq!(results, (true, true, true));
    assert_eq!(
        captured,
        [
            ForegroundRequest::AllowProcess(Some(9876)),
            ForegroundRequest::AllowProcess(None),
            ForegroundRequest::AllowProcess(Some(1)),
        ]
    );
}

#[test]
fn bring_window_to_front_captures_win32_and_rejects_non_win32_handles() {
    let non_win32 = [
        RawWindowHandle::AppKit(AppKitWindowHandle::new(dummy_ptr(0x10))),
        RawWindowHandle::UiKit(UiKitWindowHandle::new(dummy_ptr(0x20))),
        RawWindowHandle::Xlib(XlibWindowHandle::new(42)),
        RawWindowHandle::Xcb(XcbWindowHandle::new(NonZeroU32::new(7).unwrap())),
        RawWindowHandle::Wayland(WaylandWindowHandle::new(dummy_ptr(0x30))),
        RawWindowHandle::AndroidNdk(AndroidNdkWindowHandle::new(dummy_ptr(0x40))),
        RawWindowHandle::Web(WebWindowHandle::new(9)),
    ];

    let ((win32_ok, second_ok, other_results), captured) = with_capture(|| {
        let win32_ok = bring_window_to_front(win32_handle(0x1234));
        let other_results: Vec<bool> = non_win32
            .into_iter()
            .map(bring_window_to_front)
            .collect();
        let second_ok = bring_window_to_front(win32_handle(0x5678));
        (win32_ok, second_ok, other_results)
    });

    assert!(win32_ok);
    assert!(second_ok);
    assert!(
        other_results.iter().all(|&ok| !ok),
        "every non-Win32 handle must return false: {other_results:?}"
    );
    assert_eq!(
        captured,
        [
            ForegroundRequest::BringWin32WindowToFront(0x1234),
            ForegroundRequest::BringWin32WindowToFront(0x5678),
        ]
    );
}

#[test]
fn runtime_take_foreground_requests_drains_in_order() {
    let (_, leftover) = with_capture(|| {
        let mut rt = Runtime::new((), |_, _| el(), (80.0, 40.0), Env::default());
        assert!(rt.take_foreground_requests().is_empty());

        rt.update(|_, _| {
            assert!(allow_foreground(Some(2026)));
            assert!(allow_foreground(None));
            assert!(bring_window_to_front(win32_handle(0x2468)));
            assert!(!bring_window_to_front(RawWindowHandle::Web(WebWindowHandle::new(3))));
        });

        assert_eq!(
            rt.take_foreground_requests(),
            [
                ForegroundRequest::AllowProcess(Some(2026)),
                ForegroundRequest::AllowProcess(None),
                ForegroundRequest::BringWin32WindowToFront(0x2468),
            ]
        );
        assert!(rt.take_foreground_requests().is_empty());
    });
    assert!(leftover.is_empty());
}

#[test]
fn app_init_and_shared_window_preserve_foreground_requests_in_headless_runtime() {
    // Drain any prior requests on this thread without entering `with_capture`, so
    // `App::headless_runtime` is exercised directly with `scoped_depth == 0`.
    let _ = super::take_requests();

    let mut app = App::new(AppSpec::new("Launcher", (200.0, 120.0), || (), |_, _| el())).init(
        || {
            assert!(allow_foreground(Some(3141)));
            assert!(bring_window_to_front(win32_handle(0x3142)));
        },
    );
    let _child = app.shared_window(SharedWindowSpec::new(
        "child",
        "Child",
        (120.0, 80.0),
        |_, _| el(),
    ));

    let mut rt = app.headless_runtime((200.0, 120.0), Env::default());
    assert_eq!(
        rt.take_foreground_requests(),
        [
            ForegroundRequest::AllowProcess(Some(3141)),
            ForegroundRequest::BringWin32WindowToFront(0x3142),
        ]
    );
    assert!(rt.take_foreground_requests().is_empty());

    // Creating another Runtime on the same thread must not clear queued requests.
    rt.update(|_, _| {
        assert!(allow_foreground(Some(4242)));
    });
    let _other = Runtime::new((), |_, _| el(), (60.0, 40.0), Env::default());
    assert_eq!(
        rt.take_foreground_requests(),
        [ForegroundRequest::AllowProcess(Some(4242))]
    );
    assert!(rt.take_foreground_requests().is_empty());
}

#[test]
fn standalone_runtime_arms_and_disarms_headless_capture_while_hosted_stays_unarmed() {
    let base = headless_runtime_count();

    let mut rt1 = Runtime::new((), |_, _| el(), (80.0, 40.0), Env::default());
    assert_eq!(headless_runtime_count(), base + 1);
    assert!(is_capturing());

    // Without any `with_capture` wrapper, standalone `Runtime::new` captures deterministically.
    let _ = rt1.take_foreground_requests();
    rt1.update(|_, _| {
        assert!(allow_foreground(Some(5150)));
        assert!(bring_window_to_front(win32_handle(0x5150)));
    });
    assert_eq!(
        rt1.take_foreground_requests(),
        [
            ForegroundRequest::AllowProcess(Some(5150)),
            ForegroundRequest::BringWin32WindowToFront(0x5150),
        ]
    );

    let mut text = TextSystem::default();
    text.set_respect_user_font_smoothing(false);
    let rt2 = Runtime::with_text((), |_, _| el(), (80.0, 40.0), Env::default(), text);
    assert_eq!(headless_runtime_count(), base + 2);

    // Native hosted runtimes (`with_text_hosted`) must NOT arm headless foreground capture.
    let mut hosted_text = TextSystem::default();
    hosted_text.set_respect_user_font_smoothing(false);
    let hosted =
        Runtime::with_text_hosted((), |_, _| el(), (80.0, 40.0), Env::default(), hosted_text);
    assert_eq!(headless_runtime_count(), base + 2);
    drop(hosted);
    assert_eq!(headless_runtime_count(), base + 2);

    drop(rt2);
    assert_eq!(headless_runtime_count(), base + 1);
    assert!(is_capturing());

    drop(rt1);
    assert_eq!(headless_runtime_count(), base);
}

#[test]
fn nested_with_capture_isolates_outer_requests_and_recovers_from_unwind() {
    let (_, outer) = with_capture(|| {
        assert!(allow_foreground(Some(10)));

        let (_, inner) = with_capture(|| {
            assert!(allow_foreground(None));
            assert!(bring_window_to_front(win32_handle(0xAA)));
        });
        assert_eq!(
            inner,
            [
                ForegroundRequest::AllowProcess(None),
                ForegroundRequest::BringWin32WindowToFront(0xAA),
            ]
        );

        #[cfg(not(target_arch = "wasm32"))]
        {
            let panicked = std::panic::catch_unwind(|| {
                let _ = with_capture(|| {
                    assert!(allow_foreground(Some(999)));
                    panic!("simulated failure inside capture scope");
                });
            });
            assert!(panicked.is_err());
        }

        assert!(allow_foreground(Some(20)));
    });

    assert_eq!(
        outer,
        [
            ForegroundRequest::AllowProcess(Some(10)),
            ForegroundRequest::AllowProcess(Some(20)),
        ]
    );
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn capture_is_isolated_per_thread() {
    use std::sync::{Arc, Barrier};
    use std::thread;

    let barrier = Arc::new(Barrier::new(2));
    let worker_barrier = Arc::clone(&barrier);

    let (_, main_captured) = with_capture(|| {
        let worker = thread::spawn(move || {
            let (_, worker_captured) = with_capture(|| {
                assert!(allow_foreground(Some(7001)));
                worker_barrier.wait();
                assert!(bring_window_to_front(win32_handle(0x7002)));
                assert!(allow_foreground(None));
            });
            assert!(super::take_requests().is_empty());
            worker_captured
        });

        assert!(allow_foreground(Some(8001)));
        barrier.wait();
        assert!(bring_window_to_front(win32_handle(0x8002)));

        let worker_captured = worker.join().expect("worker thread panicked");
        assert_eq!(
            worker_captured,
            [
                ForegroundRequest::AllowProcess(Some(7001)),
                ForegroundRequest::BringWin32WindowToFront(0x7002),
                ForegroundRequest::AllowProcess(None),
            ]
        );
    });

    assert_eq!(
        main_captured,
        [
            ForegroundRequest::AllowProcess(Some(8001)),
            ForegroundRequest::BringWin32WindowToFront(0x8002),
        ]
    );
}

#[cfg(not(target_os = "windows"))]
#[test]
fn non_windows_platform_fallbacks_return_expected_defaults() {
    assert!(super::platform_allow_foreground(Some(4242)));
    assert!(super::platform_allow_foreground(None));
    assert!(!super::platform_bring_win32_to_front(0x1234));
}

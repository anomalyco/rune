use std::ptr;

use rune_win32::Win32::Foundation::HWND;
use rune_win32::Win32::UI::WindowsAndMessaging::{CreateWindowExW, DestroyWindow, HWND_MESSAGE};

use super::window::{force_window_active, foreground_activation_succeeded};

#[test]
fn foreground_activation_succeeded_requires_non_null_set_ok_and_matching_hwnd() {
    let null: HWND = ptr::null_mut();
    let target: HWND = ptr::without_provenance_mut(0x1001);
    let other: HWND = ptr::without_provenance_mut(0x2002);

    assert!(!foreground_activation_succeeded(null, true, null));
    assert!(!foreground_activation_succeeded(null, false, null));
    assert!(!foreground_activation_succeeded(target, false, target));
    assert!(!foreground_activation_succeeded(target, false, other));
    assert!(!foreground_activation_succeeded(target, true, null));
    assert!(!foreground_activation_succeeded(target, true, other));
    assert!(foreground_activation_succeeded(target, true, target));
}

#[test]
fn force_window_active_returns_false_for_null_and_message_only_window() {
    // SAFETY: null HWND is rejected before calling Win32 activation APIs.
    assert!(!unsafe { force_window_active(ptr::null_mut()) });

    let class_name: [u16; 7] = [
        u16::from(b'S'),
        u16::from(b'T'),
        u16::from(b'A'),
        u16::from(b'T'),
        u16::from(b'I'),
        u16::from(b'C'),
        0,
    ];
    // SAFETY: creates a non-visible message-only `STATIC` window on this thread so activation
    // cannot steal desktop focus and is guaranteed to be rejected by Windows.
    let hwnd = unsafe {
        CreateWindowExW(
            0,
            class_name.as_ptr(),
            ptr::null(),
            0,
            0,
            0,
            0,
            0,
            HWND_MESSAGE,
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null(),
        )
    };
    assert!(!hwnd.is_null(), "failed to create message-only test window");
    // SAFETY: `hwnd` is a live message-only window owned by this thread.
    let activated = unsafe { force_window_active(hwnd) };
    // SAFETY: destroys the test window owned by this thread.
    let destroyed = unsafe { DestroyWindow(hwnd) };
    assert_ne!(destroyed, 0, "DestroyWindow failed");
    assert!(!activated, "message-only window must not report foreground activation");
}

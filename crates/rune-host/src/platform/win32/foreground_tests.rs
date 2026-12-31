use std::ptr;

use rune_win32::Win32::Foundation::HWND;
use rune_win32::Win32::UI::WindowsAndMessaging::{CreateWindowExW, DestroyWindow, HWND_MESSAGE};

use super::{is_foreground_hwnd, is_foreground_hwnd_match};

#[test]
fn is_foreground_hwnd_match_rejects_null_and_mismatched_handles() {
    let null: HWND = ptr::null_mut();
    let a: HWND = ptr::without_provenance_mut(0x1110);
    let b: HWND = ptr::without_provenance_mut(0x2220);

    assert!(!is_foreground_hwnd_match(null, null));
    assert!(!is_foreground_hwnd_match(null, a));
    assert!(!is_foreground_hwnd_match(a, null));
    assert!(!is_foreground_hwnd_match(a, b));
    assert!(is_foreground_hwnd_match(a, a));
}

#[test]
#[allow(unsafe_code)]
fn is_foreground_hwnd_returns_false_for_null_message_only_and_destroyed_windows() {
    assert!(!is_foreground_hwnd(ptr::null_mut()));

    let class_name: [u16; 7] = [
        u16::from(b'S'),
        u16::from(b'T'),
        u16::from(b'A'),
        u16::from(b'T'),
        u16::from(b'I'),
        u16::from(b'C'),
        0,
    ];
    // SAFETY: creates a non-visible message-only `STATIC` window owned by this thread.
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
    assert!(!is_foreground_hwnd(hwnd));
    // SAFETY: destroys the test window owned by this thread.
    assert_ne!(unsafe { DestroyWindow(hwnd) }, 0, "DestroyWindow failed");
    assert!(!is_foreground_hwnd(hwnd));
}

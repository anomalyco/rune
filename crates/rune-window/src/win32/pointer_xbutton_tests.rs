//! Live standalone-HWND regression tests for Win32 `WM_XBUTTON*` return values and capture counts.

use std::cell::RefCell;

use rune_win32::Win32::UI::WindowsAndMessaging::{
    WM_LBUTTONDBLCLK, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MBUTTONDBLCLK, WM_MBUTTONDOWN,
    WM_MBUTTONUP, WM_RBUTTONDBLCLK, WM_RBUTTONDOWN, WM_RBUTTONUP, WM_XBUTTONDBLCLK,
    WM_XBUTTONDOWN, WM_XBUTTONUP, WS_OVERLAPPEDWINDOW,
};

use crate::event::{ElementState, MouseButton, WindowEvent};
use crate::win32::event_loop::{EventLoopRunner, InternalEvent};
use crate::win32::hooks::with_live_window;
use crate::win32::standalone::{
    create_standalone_hwnd, destroy_standalone_hwnd, send_standalone_message,
};

const XBUTTON1: u16 = 1;
const XBUTTON2: u16 = 2;
const XBUTTON3: u16 = 3;
const CLIENT_POINT_LPARAM: isize = (34 << 16) | 12;

fn xbutton_wparam(xbutton: u16) -> usize {
    usize::from(xbutton) << 16
}

struct HandlerGuard<'a>(&'a EventLoopRunner);

impl Drop for HandlerGuard<'_> {
    fn drop(&mut self) {
        self.0.clear_event_handler();
    }
}

struct StandaloneWindow(isize);

impl StandaloneWindow {
    fn new() -> Self {
        let hwnd = create_standalone_hwnd(WS_OVERLAPPEDWINDOW, 0, [40, 40, 200, 150], false)
            .expect("create_standalone_hwnd failed");
        Self(hwnd)
    }

    fn capture_count(&self) -> u32 {
        with_live_window(self.0, |wd| wd.window_state_lock().mouse.capture_count)
            .expect("standalone HWND must remain registered")
    }

    fn send(&self, msg: u32, wparam: usize) -> (isize, Vec<(ElementState, MouseButton)>) {
        let events = RefCell::new(Vec::new());
        let result = with_live_window(self.0, |wd| {
            let _guard = HandlerGuard(&wd.event_loop_runner);
            // SAFETY: `_guard` clears the handler before `with_live_window` returns and before
            // `events` is consumed via `into_inner()`.
            unsafe {
                wd.event_loop_runner.set_event_handler(|ev| {
                    if let InternalEvent::WindowEvent {
                        event: WindowEvent::MouseInput { state, button, .. },
                        ..
                    } = ev
                    {
                        events.borrow_mut().push((state, button));
                    }
                });
            }
            // SAFETY: mouse button messages carry scalar `(wparam, lparam)` with no pointers.
            unsafe { send_standalone_message(self.0, msg, wparam, CLIENT_POINT_LPARAM) }
        })
        .expect("standalone HWND must remain registered");
        (result, events.into_inner())
    }
}

impl Drop for StandaloneWindow {
    fn drop(&mut self) {
        destroy_standalone_hwnd(self.0);
    }
}

fn assert_button_cycle(
    win: &StandaloneWindow,
    down_msg: u32,
    up_msg: u32,
    wparam: usize,
    expected_result: isize,
    expected_button: MouseButton,
) {
    assert_eq!(win.capture_count(), 0);

    let (down_res, down_events) = win.send(down_msg, wparam);
    assert_eq!(down_res, expected_result, "down msg {down_msg:#x} wparam {wparam:#x}");
    assert_eq!(down_events, [(ElementState::Pressed, expected_button)]);
    assert_eq!(win.capture_count(), 1);

    let (up_res, up_events) = win.send(up_msg, wparam);
    assert_eq!(up_res, expected_result, "up msg {up_msg:#x} wparam {wparam:#x}");
    assert_eq!(up_events, [(ElementState::Released, expected_button)]);
    assert_eq!(win.capture_count(), 0);
}

#[test]
fn wm_xbutton_returns_true_and_preserves_balanced_capture() {
    let win = StandaloneWindow::new();

    for (xbutton, expected_button) in [
        (XBUTTON1, MouseButton::Back),
        (XBUTTON2, MouseButton::Forward),
        (XBUTTON3, MouseButton::Other(3)),
    ] {
        let wparam = xbutton_wparam(xbutton);
        assert_button_cycle(&win, WM_XBUTTONDOWN, WM_XBUTTONUP, wparam, 1, expected_button);
        assert_button_cycle(&win, WM_XBUTTONDBLCLK, WM_XBUTTONUP, wparam, 1, expected_button);
    }
}

#[test]
fn standard_mouse_buttons_still_return_zero_with_balanced_capture() {
    let win = StandaloneWindow::new();

    for (down_msg, dblclk_msg, up_msg, expected_button) in [
        (WM_LBUTTONDOWN, WM_LBUTTONDBLCLK, WM_LBUTTONUP, MouseButton::Left),
        (WM_RBUTTONDOWN, WM_RBUTTONDBLCLK, WM_RBUTTONUP, MouseButton::Right),
        (WM_MBUTTONDOWN, WM_MBUTTONDBLCLK, WM_MBUTTONUP, MouseButton::Middle),
    ] {
        assert_button_cycle(&win, down_msg, up_msg, 0, 0, expected_button);
        assert_button_cycle(&win, dblclk_msg, up_msg, 0, 0, expected_button);
    }
}

#[test]
fn inline_or_heap_stays_inline_within_capacity_and_spills_above() {
    use super::inline_or_heap;

    let mut stack = [0u32; 4];
    let mut heap = Vec::new();
    let empty = inline_or_heap(&mut stack, &mut heap, 0);
    assert!(empty.is_empty());
    assert_eq!(heap.capacity(), 0);

    let fit = inline_or_heap(&mut stack, &mut heap, 3);
    assert_eq!(fit.len(), 3);
    fit.copy_from_slice(&[7, 8, 9]);
    assert_eq!(&stack[..3], &[7, 8, 9]);
    assert_eq!(heap.capacity(), 0);

    let spilled = inline_or_heap(&mut stack, &mut heap, 6);
    assert_eq!(spilled.len(), 6);
    assert_eq!(heap.len(), 6);
}

#[test]
fn pointer_source_cache_evicts_oldest_updates_in_place_and_clears_on_end() {
    use super::{MAX_CACHED_POINTER_SOURCES, cache_pointer_source, take_cached_pointer_source};
    use crate::event::TouchPhase;
    use crate::platform::windows::{Win32PointerSample, Win32TouchInfo};

    std::thread::spawn(|| {
        let cap = MAX_CACHED_POINTER_SOURCES as u32;
        for id in 0..cap {
            cache_pointer_source(
                id,
                Win32PointerSample::Touch(Some(Win32TouchInfo {
                    pointer_id: id,
                    touch_mask: 1,
                    contact_width_px: 4,
                    contact_height_px: 4,
                    pressure: 512,
                })),
                TouchPhase::Started,
            );
        }
        // Updating an existing entry does not evict the oldest entry.
        cache_pointer_source(5, Win32PointerSample::Pen(None), TouchPhase::Moved);
        assert_eq!(take_cached_pointer_source(5), Some(Win32PointerSample::Pen(None)));
        assert_eq!(take_cached_pointer_source(5), None);

        // Refill to capacity, then push one more to evict pointer `0`.
        cache_pointer_source(cap, Win32PointerSample::Mouse, TouchPhase::Started);
        cache_pointer_source(cap + 1, Win32PointerSample::Touchpad, TouchPhase::Started);
        assert_eq!(take_cached_pointer_source(0), None);
        assert_eq!(take_cached_pointer_source(1), Some(Win32PointerSample::Touch(None)));
        assert_eq!(take_cached_pointer_source(cap + 1), Some(Win32PointerSample::Touchpad));

        cache_pointer_source(2, Win32PointerSample::Mouse, TouchPhase::Ended);
        assert_eq!(take_cached_pointer_source(2), None);
        cache_pointer_source(3, Win32PointerSample::Mouse, TouchPhase::Cancelled);
        assert_eq!(take_cached_pointer_source(3), None);
    })
    .join()
    .expect("pointer source cache test thread panicked");
}

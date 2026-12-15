//! Standalone hidden `RuneWndProc` HWND helpers for live-HWND unit tests without touching
//! `EVENT_LOOP_CREATED`.

use std::cell::Cell;
use std::ffi::c_void;
use std::ptr::NonNull;
use std::rc::Rc;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};

use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DestroyWindow, HWND_MESSAGE, SendMessageW, WINDOW_EX_STYLE, WINDOW_STYLE,
    WM_KILLFOCUS, WM_LBUTTONDOWN, WM_MOUSEACTIVATE, WM_MOUSEWHEEL, WM_PASTE, WM_XBUTTONDBLCLK,
    WS_CAPTION, WS_MAXIMIZE, WS_VISIBLE,
};
use windows::core::PCWSTR;

use crate::event::WindowEvent;
use crate::window::{Theme, WindowAttributes};

use super::dpi::{dpi_to_scale_factor, hwnd_dpi};
use super::event_loop::{EventLoopRunner, InternalEvent};
use super::hooks::{WindowHooks, is_rune_hwnd, register_live_window, with_live_window};
use super::keyboard::KeyEventBuilder;
use super::state::{WindowFlags, WindowState};
use super::window::register_window_class;
use super::wndproc::WindowData;
use super::{encode_wide, get_instance_handle, ignore};

thread_local! {
    /// Thread-local flags passed synchronously from `create_standalone_hwnd` into `WM_NCCREATE`.
    static STANDALONE_INIT_FLAGS: Cell<Option<WindowFlags>> = const { Cell::new(None) };
}

pub(crate) fn take_standalone_init_flags() -> Option<WindowFlags> {
    STANDALONE_INIT_FLAGS.take()
}

pub(crate) fn make_standalone_window_data(window: HWND, flags: WindowFlags) -> isize {
    // SAFETY: `window` is a freshly created HWND on this UI thread.
    let scale_factor = dpi_to_scale_factor(unsafe { hwnd_dpi(window) });
    let mut ws = WindowState::new(&WindowAttributes::default(), scale_factor, Theme::Light, None);
    ws.set_window_flags_in_place(|f| *f = flags);
    let atomics = Arc::clone(&ws.atomics);
    let userdata = WindowData {
        window_state: Arc::new(Mutex::new(ws)),
        atomics,
        destroyed: Arc::new(AtomicBool::new(false)),
        event_loop_runner: Rc::new(EventLoopRunner::new()),
        key_event_builder: KeyEventBuilder::default(),
        hooks: WindowHooks::default(),
        userdata_removed: Cell::new(false),
        recurse_depth: Cell::new(0),
    };
    let raw = Box::into_raw(Box::new(userdata));
    if let Some(nn) = NonNull::new(raw) {
        register_live_window(window, nn);
    }
    raw.expose_provenance() as isize
}

pub(crate) fn create_standalone_hwnd(
    style: u32,
    ex_style: u32,
    rect: [i32; 4],
    message_only: bool,
) -> Option<isize> {
    let class_name = encode_wide("RuneStandaloneWindow");
    // SAFETY: registers the Win32 window class backed by `public_window_callback`.
    unsafe { register_window_class(&class_name) };
    let mut flags = WindowFlags::empty();
    if (style & WS_CAPTION.0) == WS_CAPTION.0 { flags.insert(WindowFlags::MARKER_DECORATIONS); }
    if (style & WS_MAXIMIZE.0) != 0 { flags.insert(WindowFlags::MAXIMIZED); }
    if (style & WS_VISIBLE.0) != 0 { flags.insert(WindowFlags::VISIBLE); }
    struct ClearInit;
    impl Drop for ClearInit { fn drop(&mut self) { STANDALONE_INIT_FLAGS.set(None); } }
    STANDALONE_INIT_FLAGS.set(Some(flags));
    let _clear = ClearInit;
    let parent = message_only.then_some(HWND_MESSAGE);
    // SAFETY: creates a hidden `RuneStandaloneWindow` on this thread with `public_window_callback`.
    let hwnd = unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE(ex_style), PCWSTR(class_name.as_ptr()), PCWSTR::null(),
            WINDOW_STYLE(style), rect[0], rect[1], rect[2], rect[3],
            parent, None, Some(get_instance_handle().into()), None,
        )
    }.ok()?;
    (!hwnd.0.is_null()).then_some(hwnd.0 as isize)
}

/// # Safety
/// Caller must ensure `wparam` and `lparam` satisfy Win32's ABI contract for `msg`.
pub(crate) unsafe fn send_standalone_message(
    hwnd: isize,
    msg: u32,
    wparam: usize,
    lparam: isize,
) -> isize {
    if !is_rune_hwnd(hwnd) {
        return 0;
    }
    let raw = HWND(std::ptr::with_exposed_provenance_mut::<c_void>(hwnd as usize));
    // SAFETY: caller upholds Win32's `wparam`/`lparam` contract for `msg` on this live UI-thread HWND.
    unsafe { SendMessageW(raw, msg, Some(WPARAM(wparam)), Some(LPARAM(lparam))) }.0
}

pub(crate) fn send_standalone_wm_paste(hwnd: isize) -> isize {
    // SAFETY: `WM_PASTE` carries scalar `(0, 0)` with no pointers.
    unsafe { send_standalone_message(hwnd, WM_PASTE, 0, 0) }
}

pub(crate) fn send_standalone_mouse_activate(hwnd: isize, hit_test: u16, trigger_msg: u16) -> isize {
    let lparam = ((usize::from(trigger_msg) << 16) | usize::from(hit_test)) as isize;
    // SAFETY: `WM_MOUSEACTIVATE` carries scalar `(0, MAKELPARAM(hit_test, trigger_msg))`.
    unsafe { send_standalone_message(hwnd, WM_MOUSEACTIVATE, 0, lparam) }
}

pub(crate) fn send_standalone_kill_focus(hwnd: isize) -> isize {
    // SAFETY: `WM_KILLFOCUS` with `(0, 0)` carries null gaining HWND and no pointers.
    unsafe { send_standalone_message(hwnd, WM_KILLFOCUS, 0, 0) }
}

pub(crate) fn dispatch_standalone_mouse_button(
    hwnd: isize,
    msg: u32,
    x: i16,
    y: i16,
    inspect: impl FnOnce(),
) -> bool {
    if !(WM_LBUTTONDOWN..=WM_XBUTTONDBLCLK).contains(&msg) || msg == WM_MOUSEWHEEL {
        return false;
    }
    let lparam = ((u32::from(y as u16) << 16) | u32::from(x as u16)) as isize;
    with_live_window(hwnd, |wd| {
        let mut inspect = Some(inspect);
        struct ClearHandler<'a>(&'a EventLoopRunner);
        impl Drop for ClearHandler<'_> { fn drop(&mut self) { self.0.clear_event_handler(); } }
        let _clear = ClearHandler(&wd.event_loop_runner);
        // SAFETY: `_clear` removes the handler before `inspect` drops at the end of this scope.
        unsafe {
            wd.event_loop_runner.set_event_handler(|ev| {
                if matches!(ev, InternalEvent::WindowEvent { event: WindowEvent::MouseInput { .. }, .. }) {
                    if let Some(f) = inspect.take() {
                        f();
                    }
                }
            });
        }
        // SAFETY: mouse button message carries scalar `(0, MAKELPARAM(x, y))`.
        let _ = unsafe { send_standalone_message(hwnd, msg, 0, lparam) };
    })
    .is_some()
}

pub(crate) fn destroy_standalone_hwnd(hwnd: isize) {
    if !is_rune_hwnd(hwnd) {
        return;
    }
    let raw = HWND(std::ptr::with_exposed_provenance_mut::<c_void>(hwnd as usize));
    // SAFETY: `hwnd` is verified live on the calling UI thread via `LIVE_WINDOWS`.
    ignore(unsafe { DestroyWindow(raw) });
}
//! Win32 mouse, wheel, double-click, capture, touch (`WM_TOUCH`), and pointer (`WM_POINTER*`) handlers.

use std::ffi::c_void;
use std::mem;
use std::ptr;

use windows::Win32::Foundation::{HWND, LPARAM, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::ScreenToClient;
use windows::Win32::UI::Controls::{HOVER_DEFAULT, WM_MOUSELEAVE};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    ReleaseCapture, SetCapture, TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent,
};
use windows::Win32::UI::Input::Pointer::{
    POINTER_FLAG_CANCELED, POINTER_FLAG_DOWN, POINTER_FLAG_INCONTACT, POINTER_FLAG_UP,
    POINTER_FLAG_UPDATE, POINTER_FLAGS, POINTER_INFO, POINTER_PEN_INFO, POINTER_TOUCH_INFO,
};
use windows::Win32::UI::Input::Touch::{
    CloseTouchInputHandle, GetTouchInputInfo, HTOUCHINPUT, TOUCHEVENTF_DOWN, TOUCHEVENTF_MOVE,
    TOUCHEVENTF_UP, TOUCHINPUT,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetClientRect, PT_PEN, PT_TOUCH, WHEEL_DELTA, WM_CAPTURECHANGED, WM_LBUTTONDBLCLK,
    WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MBUTTONDBLCLK, WM_MBUTTONDOWN, WM_MBUTTONUP, WM_MOUSEHWHEEL,
    WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_POINTERCAPTURECHANGED, WM_POINTERDOWN, WM_POINTERUP,
    WM_POINTERUPDATE, WM_RBUTTONDBLCLK, WM_RBUTTONDOWN, WM_RBUTTONUP, WM_TOUCH, WM_XBUTTONDBLCLK,
    WM_XBUTTONDOWN, WM_XBUTTONUP,
};

use crate::dpi::PhysicalPosition;
use crate::event::{
    ElementState, Force, MouseButton, MouseScrollDelta, Touch, TouchPhase, WindowEvent,
};

use super::dll;
use super::state::{CursorFlags, MouseProperties};
use super::wndproc::{ProcResult, WindowData, update_modifiers};
use super::{
    DEVICE_ID, get_x_lparam, get_xbutton_wparam, get_y_lparam, hwnd_to_window_id, loword,
};

/// Dispatches mouse, wheel, capture, touch, and pointer messages; returns `None` for other messages.
pub(crate) unsafe fn handle_pointer_message(
    window: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    userdata: &WindowData,
) -> Option<ProcResult> {
    let window_id = hwnd_to_window_id(window);
    match msg {
        WM_MOUSEMOVE => {
            let x = i32::from(get_x_lparam(lparam.0 as u32));
            let y = i32::from(get_y_lparam(lparam.0 as u32));
            let position = PhysicalPosition::new(f64::from(x), f64::from(y));

            let was_inside = userdata.window_state_lock().mouse.cursor_flags().contains(CursorFlags::IN_WINDOW);
            match pointer_move_kind(window, was_inside, x, y) {
                PointerMoveKind::Enter => {
                    crate::win32::ignore(MouseProperties::set_cursor_flags_unlocked(
                        &userdata.window_state,
                        window,
                        |f| f.set(CursorFlags::IN_WINDOW, true),
                    ));
                    userdata.send_window_event(window_id, WindowEvent::CursorEntered { device_id: DEVICE_ID });
                    let mut tme = TRACKMOUSEEVENT {
                        cbSize: mem::size_of::<TRACKMOUSEEVENT>() as u32,
                        dwFlags: TME_LEAVE,
                        hwndTrack: window,
                        dwHoverTime: HOVER_DEFAULT,
                    };
                    // SAFETY: requests `WM_MOUSELEAVE` delivery for `window`.
                    crate::win32::ignore(unsafe { TrackMouseEvent(&mut tme) });
                }
                PointerMoveKind::Leave => {
                    crate::win32::ignore(MouseProperties::set_cursor_flags_unlocked(
                        &userdata.window_state,
                        window,
                        |f| f.set(CursorFlags::IN_WINDOW, false),
                    ));
                    userdata.send_window_event(window_id, WindowEvent::CursorLeft { device_id: DEVICE_ID });
                }
                PointerMoveKind::None => {}
            }
            let cursor_moved = {
                let mut w = userdata.window_state_lock();
                let moved = w.mouse.last_position != Some(position);
                w.mouse.last_position = Some(position);
                moved
            };

            if cursor_moved {
                update_modifiers(window, userdata);
                userdata.send_window_event(
                    window_id,
                    WindowEvent::CursorMoved { device_id: DEVICE_ID, position },
                );
            }
            Some(ProcResult::Value(0))
        }
        WM_MOUSELEAVE => {
            crate::win32::ignore(MouseProperties::set_cursor_flags_unlocked(
                &userdata.window_state,
                window,
                |f| f.set(CursorFlags::IN_WINDOW, false),
            ));
            userdata.send_window_event(window_id, WindowEvent::CursorLeft { device_id: DEVICE_ID });
            Some(ProcResult::Value(0))
        }
        WM_MOUSEWHEEL => {
            let value = f32::from((wparam.0 >> 16) as i16) / (WHEEL_DELTA as f32);
            update_modifiers(window, userdata);
            userdata.send_window_event(
                window_id,
                WindowEvent::MouseWheel {
                    device_id: DEVICE_ID,
                    delta: MouseScrollDelta::LineDelta(0.0, value),
                    phase: TouchPhase::Moved,
                },
            );
            Some(ProcResult::Value(0))
        }
        WM_MOUSEHWHEEL => {
            let value = -f32::from((wparam.0 >> 16) as i16) / (WHEEL_DELTA as f32);
            update_modifiers(window, userdata);
            userdata.send_window_event(
                window_id,
                WindowEvent::MouseWheel {
                    device_id: DEVICE_ID,
                    delta: MouseScrollDelta::LineDelta(value, 0.0),
                    phase: TouchPhase::Moved,
                },
            );
            Some(ProcResult::Value(0))
        }
        WM_LBUTTONDOWN | WM_LBUTTONDBLCLK => {
            // SAFETY: caller guarantees `window` is a valid HWND on this UI thread.
            unsafe { emit_button_down(window, userdata, MouseButton::Left) };
            Some(ProcResult::Value(0))
        }
        WM_LBUTTONUP => {
            // SAFETY: caller guarantees `window` is a valid HWND on this UI thread.
            unsafe { emit_button_up(window, userdata, MouseButton::Left) };
            Some(ProcResult::Value(0))
        }
        WM_RBUTTONDOWN | WM_RBUTTONDBLCLK => {
            // SAFETY: caller guarantees `window` is a valid HWND on this UI thread.
            unsafe { emit_button_down(window, userdata, MouseButton::Right) };
            Some(ProcResult::Value(0))
        }
        WM_RBUTTONUP => {
            // SAFETY: caller guarantees `window` is a valid HWND on this UI thread.
            unsafe { emit_button_up(window, userdata, MouseButton::Right) };
            Some(ProcResult::Value(0))
        }
        WM_MBUTTONDOWN | WM_MBUTTONDBLCLK => {
            // SAFETY: caller guarantees `window` is a valid HWND on this UI thread.
            unsafe { emit_button_down(window, userdata, MouseButton::Middle) };
            Some(ProcResult::Value(0))
        }
        WM_MBUTTONUP => {
            // SAFETY: caller guarantees `window` is a valid HWND on this UI thread.
            unsafe { emit_button_up(window, userdata, MouseButton::Middle) };
            Some(ProcResult::Value(0))
        }
        WM_XBUTTONDOWN | WM_XBUTTONDBLCLK => {
            let button = decode_xbutton(get_xbutton_wparam(wparam.0 as u32));
            // SAFETY: caller guarantees `window` is a valid HWND on this UI thread.
            unsafe { emit_button_down(window, userdata, button) };
            Some(ProcResult::Value(0))
        }
        WM_XBUTTONUP => {
            let button = decode_xbutton(get_xbutton_wparam(wparam.0 as u32));
            // SAFETY: caller guarantees `window` is a valid HWND on this UI thread.
            unsafe { emit_button_up(window, userdata, button) };
            Some(ProcResult::Value(0))
        }
        WM_CAPTURECHANGED => {
            let gaining = HWND(std::ptr::with_exposed_provenance_mut::<c_void>(lparam.0 as usize));
            if gaining != window {
                userdata.window_state_lock().mouse.capture_count = 0;
            }
            Some(ProcResult::Value(0))
        }
        WM_TOUCH => {
            // SAFETY: `wparam`/`lparam` belong to a live `WM_TOUCH` message on `window`.
            unsafe { handle_wm_touch(window, wparam, lparam, userdata) };
            Some(ProcResult::Value(0))
        }
        WM_POINTERDOWN | WM_POINTERUPDATE | WM_POINTERUP => {
            // SAFETY: `wparam` belongs to a live `WM_POINTER*` message on `window`.
            if unsafe { handle_wm_pointer(window, wparam, userdata) } {
                Some(ProcResult::Value(0))
            } else {
                Some(ProcResult::DefWindowProc(wparam))
            }
        }
        WM_POINTERCAPTURECHANGED => {
            handle_wm_pointer_capture_changed(window, wparam, userdata);
            Some(ProcResult::Value(0))
        }
        _ => None,
    }
}

fn decode_xbutton(xbutton: u16) -> MouseButton {
    match xbutton {
        1 => MouseButton::Back,
        2 => MouseButton::Forward,
        other => MouseButton::Other(other),
    }
}

unsafe fn emit_button_down(window: HWND, userdata: &WindowData, button: MouseButton) {
    {
        let mut state = userdata.window_state_lock();
        state.mouse.capture_count = state.mouse.capture_count.saturating_add(1);
    }
    if !window.0.is_null() {
        // SAFETY: retains mouse capture after releasing `window_state_lock`.
        let _ = unsafe { SetCapture(window) };
    }
    update_modifiers(window, userdata);
    userdata.send_window_event(
        hwnd_to_window_id(window),
        WindowEvent::MouseInput { device_id: DEVICE_ID, state: ElementState::Pressed, button },
    );
}

unsafe fn emit_button_up(window: HWND, userdata: &WindowData, button: MouseButton) {
    let should_release = {
        let mut state = userdata.window_state_lock();
        state.mouse.capture_count = state.mouse.capture_count.saturating_sub(1);
        state.mouse.capture_count == 0
    };
    if should_release && !window.0.is_null() {
        // SAFETY: releases mouse capture once all pressed buttons are up.
        crate::win32::ignore(unsafe { ReleaseCapture() });
    }
    update_modifiers(window, userdata);
    userdata.send_window_event(
        hwnd_to_window_id(window),
        WindowEvent::MouseInput { device_id: DEVICE_ID, state: ElementState::Released, button },
    );
}

enum PointerMoveKind {
    Enter,
    Leave,
    None,
}

fn pointer_move_kind(window: HWND, was_inside: bool, x: i32, y: i32) -> PointerMoveKind {
    let mut rect = RECT::default();
    // SAFETY: queries client rectangle of `window`.
    if unsafe { GetClientRect(window, &mut rect) }.is_err() {
        return PointerMoveKind::None;
    }
    let inside = x >= rect.left && x < rect.right && y >= rect.top && y < rect.bottom;
    match (was_inside, inside) {
        (false, true) => PointerMoveKind::Enter,
        (true, false) => PointerMoveKind::Leave,
        _ => PointerMoveKind::None,
    }
}

unsafe fn handle_wm_touch(window: HWND, wparam: WPARAM, lparam: LPARAM, userdata: &WindowData) {
    let count = usize::from(loword(wparam.0 as u32));
    let htouch = HTOUCHINPUT(std::ptr::with_exposed_provenance_mut::<c_void>(lparam.0 as usize));
    let mut inputs = vec![TOUCHINPUT::default(); count];
    // SAFETY: reads `count` `TOUCHINPUT` structs from `htouch` and closes the handle afterwards.
    let ok = unsafe {
        GetTouchInputInfo(htouch, &mut inputs, mem::size_of::<TOUCHINPUT>() as i32).is_ok()
    };
    if ok {
        let window_id = hwnd_to_window_id(window);
        for input in &inputs {
            let mut pt = POINT { x: input.x / 100, y: input.y / 100 };
            // SAFETY: converts touch screen coordinate to `window` client coordinates.
            if !unsafe { ScreenToClient(window, &mut pt) }.as_bool() {
                continue;
            }
            let phase = if input.dwFlags.contains(TOUCHEVENTF_DOWN) {
                TouchPhase::Started
            } else if input.dwFlags.contains(TOUCHEVENTF_UP) {
                TouchPhase::Ended
            } else if input.dwFlags.contains(TOUCHEVENTF_MOVE) {
                TouchPhase::Moved
            } else {
                continue;
            };
            let loc = PhysicalPosition::new(
                f64::from(pt.x) + f64::from(input.x % 100) / 100.0,
                f64::from(pt.y) + f64::from(input.y % 100) / 100.0,
            );
            userdata.send_window_event(
                window_id,
                WindowEvent::Touch(Touch {
                    device_id: DEVICE_ID,
                    phase,
                    location: loc,
                    force: None,
                    id: u64::from(input.dwID),
                }),
            );
        }
    }
    // SAFETY: closes the Win32 `HTOUCHINPUT` handle supplied by `WM_TOUCH`.
    crate::win32::ignore(unsafe { CloseTouchInputHandle(htouch) });
}

/// Splits a virtual-desktop coordinate into its floored integer pixel and non-negative sub-pixel
/// remainder in `[0.0, 1.0)` so negative coordinates on left/top monitors never shift by `-1.0 px`.
#[inline]
pub(crate) fn split_screen_subpixel(coord: f64) -> (i32, f64) {
    let base = coord.floor();
    (base as i32, coord - base)
}

/// Maps Win32 `POINTER_FLAGS` to a Rune [`TouchPhase`], returning `None` for hovering frames so
/// `DefWindowProcW` promotes them cleanly to `WM_SETCURSOR`/`WM_MOUSEMOVE`.
pub(crate) fn classify_pointer_phase(flags: POINTER_FLAGS) -> Option<TouchPhase> {
    if flags.contains(POINTER_FLAG_CANCELED) {
        Some(TouchPhase::Cancelled)
    } else if flags.contains(POINTER_FLAG_DOWN) {
        Some(TouchPhase::Started)
    } else if flags.contains(POINTER_FLAG_UP) {
        Some(TouchPhase::Ended)
    } else if flags.contains(POINTER_FLAG_UPDATE) && flags.contains(POINTER_FLAG_INCONTACT) {
        Some(TouchPhase::Moved)
    } else {
        None
    }
}

/// Returns whether the originating `pointer_id`'s current (most recent) record in a
/// `GetPointerFrameInfoHistory` buffer has a handled touch phase.
///
/// `GetPointerFrameInfoHistory` stores frames in reverse chronological order with `pointers`
/// records per frame, so `infos[..pointers]` is the current frame. Inspecting only the
/// originating pointer's current entry ensures an unrelated contact in the same frame or a
/// stale history sample never suppresses `DefWindowProcW` hover promotion.
pub(crate) fn pointer_frame_handles_originating(
    infos: &[POINTER_INFO],
    pointers: usize,
    originating_pointer_id: u32,
) -> bool {
    let current_frame_len = pointers.min(infos.len());
    infos[..current_frame_len]
        .iter()
        .find(|info| info.pointerId == originating_pointer_id)
        .is_some_and(|info| classify_pointer_phase(info.pointerFlags).is_some())
}

unsafe fn pointer_info_client_location(
    window: HWND,
    info: &POINTER_INFO,
    get_rects: dll::GetPointerDeviceRectsFn,
) -> Option<PhysicalPosition<f64>> {
    let mut device_rect = RECT::default();
    let mut display_rect = RECT::default();
    // SAFETY: queries device and display bounds for `info.sourceDevice`.
    if !unsafe { get_rects(info.sourceDevice, &mut device_rect, &mut display_rect) }.as_bool() {
        return None;
    }
    let dw = (device_rect.right - device_rect.left) as f64;
    let dh = (device_rect.bottom - device_rect.top) as f64;
    if dw == 0.0 || dh == 0.0 {
        return None;
    }
    let x = f64::from(display_rect.left)
        + f64::from(info.ptHimetricLocation.x)
            * (f64::from(display_rect.right - display_rect.left) / dw);
    let y = f64::from(display_rect.top)
        + f64::from(info.ptHimetricLocation.y)
            * (f64::from(display_rect.bottom - display_rect.top) / dh);
    let (px, fx) = split_screen_subpixel(x);
    let (py, fy) = split_screen_subpixel(y);
    let mut pt = POINT { x: px, y: py };
    // SAFETY: converts pointer desktop position to `window` client coordinates.
    if !unsafe { ScreenToClient(window, &mut pt) }.as_bool() {
        return None;
    }
    Some(PhysicalPosition::new(f64::from(pt.x) + fx, f64::from(pt.y) + fy))
}

unsafe fn handle_wm_pointer(window: HWND, wparam: WPARAM, userdata: &WindowData) -> bool {
    let (Some(get_history), Some(skip_frame), Some(get_rects)) = (
        dll::get_pointer_frame_info_history(),
        dll::skip_pointer_frame_messages(),
        dll::get_pointer_device_rects(),
    ) else {
        return false;
    };
    let pointer_id = u32::from(loword(wparam.0 as u32));
    let mut entries = 0u32;
    let mut pointers = 0u32;
    // SAFETY: queries frame history dimensions.
    if !unsafe { get_history(pointer_id, &mut entries, &mut pointers, ptr::null_mut()) }.as_bool() {
        return false;
    }
    let total = (entries as usize).saturating_mul(pointers as usize);
    let mut infos = vec![POINTER_INFO::default(); total];
    // SAFETY: fills `infos` with `entries * pointers` pointer records.
    if !unsafe { get_history(pointer_id, &mut entries, &mut pointers, infos.as_mut_ptr()) }
        .as_bool()
    {
        return false;
    }

    let pointers_per_frame = pointers as usize;
    if !pointer_frame_handles_originating(&infos, pointers_per_frame, pointer_id) {
        return false;
    }

    let current_frame_len = pointers_per_frame.min(infos.len());
    let window_id = hwnd_to_window_id(window);
    let mut originating_handled = false;
    for (idx, info) in infos.iter().enumerate().rev() {
        let Some(phase) = classify_pointer_phase(info.pointerFlags) else {
            continue;
        };
        // SAFETY: `window` and `info` belong to the live pointer frame being dispatched.
        let Some(location) = (unsafe { pointer_info_client_location(window, info, get_rects) })
        else {
            continue;
        };
        let force = match info.pointerType {
            PT_TOUCH => dll::get_pointer_touch_info().and_then(|f| {
                let mut ti = POINTER_TOUCH_INFO::default();
                // SAFETY: `ti` is a valid writable `POINTER_TOUCH_INFO`.
                unsafe { f(info.pointerId, &mut ti) }
                    .as_bool()
                    .then(|| normalize_pressure(ti.pressure))
                    .flatten()
            }),
            PT_PEN => dll::get_pointer_pen_info().and_then(|f| {
                let mut pi = POINTER_PEN_INFO::default();
                // SAFETY: `pi` is a valid writable `POINTER_PEN_INFO`.
                unsafe { f(info.pointerId, &mut pi) }
                    .as_bool()
                    .then(|| normalize_pressure(pi.pressure))
                    .flatten()
            }),
            _ => None,
        };
        if idx < current_frame_len && info.pointerId == pointer_id {
            originating_handled = true;
        }
        userdata.send_window_event(
            window_id,
            WindowEvent::Touch(Touch {
                device_id: DEVICE_ID,
                phase,
                location,
                force,
                id: u64::from(info.pointerId),
            }),
        );
    }
    if originating_handled {
        // SAFETY: marks pointer frame messages handled only after handling the originating
        // pointer's current frame entry.
        crate::win32::ignore(unsafe { skip_frame(pointer_id) });
    }
    originating_handled
}

fn handle_wm_pointer_capture_changed(
    window: HWND,
    wparam: WPARAM,
    userdata: &WindowData,
) {
    let pointer_id = u32::from(loword(wparam.0 as u32));
    let location = resolve_pointer_capture_location(window, pointer_id)
        .or_else(|| userdata.window_state_lock().mouse.last_position)
        .unwrap_or_else(|| PhysicalPosition::new(0.0, 0.0));
    userdata.send_window_event(
        hwnd_to_window_id(window),
        WindowEvent::Touch(Touch {
            device_id: DEVICE_ID,
            phase: TouchPhase::Cancelled,
            location,
            force: None,
            id: u64::from(pointer_id),
        }),
    );
}

fn resolve_pointer_capture_location(
    window: HWND,
    pointer_id: u32,
) -> Option<PhysicalPosition<f64>> {
    let get_info = dll::get_pointer_info()?;
    let mut info = POINTER_INFO::default();
    // SAFETY: `info` is a valid writable `POINTER_INFO` buffer for `GetPointerInfo`.
    if !unsafe { get_info(pointer_id, &mut info) }.as_bool() {
        return None;
    }
    if let Some(get_rects) = dll::get_pointer_device_rects() {
        // SAFETY: `window` and `info` belong to the live `WM_POINTERCAPTURECHANGED` dispatch.
        if let Some(pos) = unsafe { pointer_info_client_location(window, &info, get_rects) } {
            return Some(pos);
        }
    }
    let mut pt = info.ptPixelLocation;
    // SAFETY: converts pointer screen pixel coordinate to `window` client coordinates.
    unsafe { ScreenToClient(window, &mut pt) }
        .as_bool()
        .then(|| PhysicalPosition::new(f64::from(pt.x), f64::from(pt.y)))
}

fn normalize_pressure(pressure: u32) -> Option<Force> {
    (1..=1024).contains(&pressure).then(|| Force::Normalized(f64::from(pressure) / 1024.0))
}
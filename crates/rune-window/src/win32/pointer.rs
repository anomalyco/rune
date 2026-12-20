//! Win32 mouse, wheel, double-click, capture, touch (`WM_TOUCH`), and pointer (`WM_POINTER*`) handlers.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::ffi::c_void;
use std::mem;
use std::ptr;

use rune_win32::Win32::Foundation::{HWND, LPARAM, POINT, RECT, WPARAM};
use rune_win32::Win32::Graphics::Gdi::ScreenToClient;
use rune_win32::Win32::System::SystemServices::{
    MK_LBUTTON, MK_MBUTTON, MK_RBUTTON, MK_XBUTTON1, MK_XBUTTON2,
};
use rune_win32::Win32::UI::Controls::{HOVER_DEFAULT, WM_MOUSELEAVE};
use rune_win32::Win32::UI::Input::KeyboardAndMouse::{
    GetCapture, ReleaseCapture, SetCapture, TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent,
};
use rune_win32::Win32::UI::Input::Pointer::{
    POINTER_FLAG_CANCELED, POINTER_FLAG_DOWN, POINTER_FLAG_INCONTACT, POINTER_FLAG_UP,
    POINTER_FLAG_UPDATE, POINTER_FLAGS, POINTER_INFO, POINTER_PEN_INFO, POINTER_TOUCH_INFO,
};
use rune_win32::Win32::UI::Input::Touch::{
    CloseTouchInputHandle, GetTouchInputInfo, TOUCHEVENTF_DOWN, TOUCHEVENTF_MOVE,
    TOUCHEVENTF_UP, TOUCHINPUT,
};
use rune_win32::Win32::UI::WindowsAndMessaging::{
    GetClientRect, HTCAPTION, PT_MOUSE, PT_PEN, PT_TOUCH, PT_TOUCHPAD, WHEEL_DELTA,
    WM_CAPTURECHANGED,
    WM_LBUTTONDBLCLK,
    WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MBUTTONDBLCLK, WM_MBUTTONDOWN, WM_MBUTTONUP, WM_MOUSEHWHEEL,
    WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_POINTERCAPTURECHANGED, WM_POINTERDOWN, WM_POINTERUP,
    WM_POINTERUPDATE, WM_RBUTTONDBLCLK, WM_RBUTTONDOWN, WM_RBUTTONUP, WM_TOUCH, WM_XBUTTONDBLCLK,
    WM_XBUTTONDOWN, WM_XBUTTONUP,
};

use crate::dpi::PhysicalPosition;
use crate::event::{
    ElementState, Force, MouseButton, MouseScrollDelta, MouseScrollSource, Touch, TouchPhase, WindowEvent,
};

use crate::platform::windows::{
    Win32PenInfo, Win32PointerSample, Win32TouchInfo, hiword_i16, loword_i16,
};
use super::dll;
use super::hooks::{ButtonDownKind, PressPointScope};
use super::keyboard::layout::LayoutCache;
use super::state::{CursorFlags, MouseProperties};
use super::wndproc::{ProcResult, WindowData, apply_modifiers, update_modifiers};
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
            let x = i32::from(get_x_lparam(lparam as u32));
            let y = i32::from(get_y_lparam(lparam as u32));
            let position = PhysicalPosition::new(f64::from(x), f64::from(y));

            let (was_inside, has_pressed, capture_count_zero, has_pending_drag) = {
                let state = userdata.window_state_lock();
                (
                    state.mouse.cursor_flags().contains(CursorFlags::IN_WINDOW),
                    state.mouse.pressed_buttons != 0,
                    state.mouse.capture_count == 0,
                    state.pending_drag.is_some(),
                )
            };
            if has_pressed {
                // SAFETY: `GetCapture` is a thread-local query with no preconditions.
                let uncaptured =
                    capture_count_zero || window.is_null() || unsafe { GetCapture() != window };
                if uncaptured {
                    let lost = {
                        let mut state = userdata.window_state_lock();
                        let mouse = &mut state.mouse;
                        let mask =
                            drain_released_move_buttons(wparam, true, &mut mouse.pressed_buttons);
                        if mask != 0 {
                            mouse.clear_capture_tracking();
                            state.pending_drag = None;
                        }
                        mask != 0
                    };
                    if lost {
                        userdata.send_window_event(window_id, WindowEvent::CaptureLost);
                    }
                }
            }
            if has_pressed || has_pending_drag {
                let left_down = (wparam & MK_LBUTTON as usize) != 0;
                let start_drag = {
                    let mut state = userdata.window_state_lock();
                    if left_down
                        && (state.mouse.pressed_buttons & pressed_button_bit(MouseButton::Left))
                            != 0
                    {
                        state.mouse.left_move_position = Some((x, y));
                    }
                    state.advance_pending_drag((x, y), left_down)
                };
                if start_drag {
                    // SAFETY: lock is released; `window` is a live HWND on this UI thread.
                    unsafe {
                        super::window::dispatch_os_drag_unlocked(window, HTCAPTION as usize);
                    }
                    return Some(ProcResult::Value(0));
                }
            }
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
            let modifiers = LayoutCache::current_mods();
            let (cursor_moved, modifiers_changed) = {
                let mut w = userdata.window_state_lock();
                let moved = w.mouse.last_position != Some(position);
                w.mouse.last_position = Some(position);
                let mods_changed = moved && apply_modifiers(&mut w, modifiers);
                (moved, mods_changed)
            };

            if cursor_moved {
                if modifiers_changed {
                    userdata.send_window_event(
                        window_id,
                        WindowEvent::ModifiersChanged(modifiers.into()),
                    );
                }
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
            let value = f32::from((wparam >> 16) as i16) / (WHEEL_DELTA as f32);
            update_modifiers(window, userdata);
            userdata.send_window_event(
                window_id,
                WindowEvent::MouseWheel {
                    device_id: DEVICE_ID,
                    delta: MouseScrollDelta::LineDelta(0.0, value),
                    phase: TouchPhase::Moved,
                    source: MouseScrollSource::Unknown,
                },
            );
            Some(ProcResult::Value(0))
        }
        WM_MOUSEHWHEEL => {
            let value = -f32::from((wparam >> 16) as i16) / (WHEEL_DELTA as f32);
            update_modifiers(window, userdata);
            userdata.send_window_event(
                window_id,
                WindowEvent::MouseWheel {
                    device_id: DEVICE_ID,
                    delta: MouseScrollDelta::LineDelta(value, 0.0),
                    phase: TouchPhase::Moved,
                    source: MouseScrollSource::Unknown,
                },
            );
            Some(ProcResult::Value(0))
        }
        WM_LBUTTONDOWN | WM_LBUTTONDBLCLK => {
            // SAFETY: caller guarantees `window` is a valid HWND on this UI thread.
            unsafe { emit_button_down(window, lparam, userdata, MouseButton::Left, ButtonDownKind::Left) };
            Some(ProcResult::Value(0))
        }
        WM_LBUTTONUP => {
            // SAFETY: caller guarantees `window` is a valid HWND on this UI thread.
            unsafe { emit_button_up(window, lparam, userdata, MouseButton::Left) };
            Some(ProcResult::Value(0))
        }
        WM_RBUTTONDOWN | WM_RBUTTONDBLCLK => {
            // SAFETY: caller guarantees `window` is a valid HWND on this UI thread.
            unsafe { emit_button_down(window, lparam, userdata, MouseButton::Right, ButtonDownKind::Right) };
            Some(ProcResult::Value(0))
        }
        WM_RBUTTONUP => {
            // SAFETY: caller guarantees `window` is a valid HWND on this UI thread.
            unsafe { emit_button_up(window, lparam, userdata, MouseButton::Right) };
            Some(ProcResult::Value(0))
        }
        WM_MBUTTONDOWN | WM_MBUTTONDBLCLK => {
            // SAFETY: caller guarantees `window` is a valid HWND on this UI thread.
            unsafe { emit_button_down(window, lparam, userdata, MouseButton::Middle, ButtonDownKind::Middle) };
            Some(ProcResult::Value(0))
        }
        WM_MBUTTONUP => {
            // SAFETY: caller guarantees `window` is a valid HWND on this UI thread.
            unsafe { emit_button_up(window, lparam, userdata, MouseButton::Middle) };
            Some(ProcResult::Value(0))
        }
        WM_XBUTTONDOWN | WM_XBUTTONDBLCLK => {
            let button = decode_xbutton(get_xbutton_wparam(wparam as u32));
            // SAFETY: caller guarantees `window` is a valid HWND on this UI thread.
            unsafe { emit_button_down(window, lparam, userdata, button, ButtonDownKind::X) };
            // Win32 requires `TRUE` (1) when handling `WM_XBUTTON*`; returning 0 lets mouse
            // driver hooks synthesize fallback navigation chords (e.g. `Alt+Left`/`Alt+Right`).
            Some(ProcResult::Value(1))
        }
        WM_XBUTTONUP => {
            let button = decode_xbutton(get_xbutton_wparam(wparam as u32));
            // SAFETY: caller guarantees `window` is a valid HWND on this UI thread.
            unsafe { emit_button_up(window, lparam, userdata, button) };
            // Win32 requires `TRUE` (1) when handling `WM_XBUTTON*` (matching `WM_XBUTTONDOWN`).
            Some(ProcResult::Value(1))
        }
        WM_CAPTURECHANGED => {
            let gaining = ptr::with_exposed_provenance_mut::<c_void>(lparam as usize);
            let lost = {
                let mut state = userdata.window_state_lock();
                if gaining != window {
                    state.pending_drag = None;
                    state.mouse.left_down_position = None;
                    state.mouse.left_move_position = None;
                }
                let mouse = &mut state.mouse;
                drain_capture_lost_buttons(
                    gaining == window,
                    &mut mouse.capture_count,
                    &mut mouse.pressed_buttons,
                ) != 0
            };
            if lost {
                userdata.send_window_event(window_id, WindowEvent::CaptureLost);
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

const PRESSED_BUTTON_MAP: [(u8, u32); 5] = [
    (1 << 0, MK_LBUTTON),
    (1 << 1, MK_RBUTTON),
    (1 << 2, MK_MBUTTON),
    (1 << 3, MK_XBUTTON1),
    (1 << 4, MK_XBUTTON2),
];

#[inline]
pub(crate) const fn pressed_button_bit(button: MouseButton) -> u8 {
    match button {
        MouseButton::Left => 1 << 0,
        MouseButton::Right => 1 << 1,
        MouseButton::Middle => 1 << 2,
        MouseButton::Back => 1 << 3,
        MouseButton::Forward => 1 << 4,
        MouseButton::Other(_) => 0,
    }
}

/// Clears `capture_count` and drains tracked held buttons when capture moves off this window.
#[inline]
pub(crate) fn drain_capture_lost_buttons(
    same_window: bool,
    capture_count: &mut u32,
    pressed_buttons: &mut u8,
) -> u8 {
    if same_window {
        return 0;
    }
    *capture_count = 0;
    mem::take(pressed_buttons)
}

/// Drains tracked buttons whose `MK_*BUTTON` flag is clear in `WM_MOUSEMOVE` while uncaptured.
#[inline]
pub(crate) fn drain_released_move_buttons(
    wparam: WPARAM,
    uncaptured: bool,
    pressed_buttons: &mut u8,
) -> u8 {
    if !uncaptured || *pressed_buttons == 0 {
        return 0;
    }
    let mut released = 0u8;
    for &(bit, mk_flag) in &PRESSED_BUTTON_MAP {
        if (*pressed_buttons & bit) != 0 && (wparam & (mk_flag as usize)) == 0 {
            released |= bit;
        }
    }
    *pressed_buttons &= !released;
    released
}

/// Returns `true` only when the capture refcount reached zero and `window` still owns thread-local
/// Win32 mouse capture (`GetCapture() == window`), so a late release cannot drop another window's
/// capture.
#[inline]
pub(crate) fn should_release_capture(
    should_release: bool,
    window: HWND,
    capture_owner: HWND,
) -> bool {
    should_release && !window.is_null() && capture_owner == window
}

fn decode_xbutton(xbutton: u16) -> MouseButton {
    match xbutton {
        1 => MouseButton::Back,
        2 => MouseButton::Forward,
        other => MouseButton::Other(other),
    }
}

unsafe fn emit_button_down(
    window: HWND,
    lparam: LPARAM,
    userdata: &WindowData,
    button: MouseButton,
    kind: ButtonDownKind,
) {
    let x = i32::from(loword_i16(lparam));
    let y = i32::from(hiword_i16(lparam));
    let activated = userdata.hooks.take_pending_mouse_activate(kind);
    let _scope = PressPointScope::enter(window, x, y, Some(activated));
    {
        let mut state = userdata.window_state_lock();
        state.pending_drag = None;
        state.mouse.capture_count = state.mouse.capture_count.saturating_add(1);
        state.mouse.pressed_buttons |= pressed_button_bit(button);
        if button == MouseButton::Left {
            state.mouse.left_down_position = Some((x, y));
            state.mouse.left_move_position = None;
        }
    }
    if !window.is_null() {
        // SAFETY: retains mouse capture after releasing `window_state_lock`.
        let _ = unsafe { SetCapture(window) };
    }
    update_modifiers(window, userdata);
    userdata.send_window_event(
        hwnd_to_window_id(window),
        WindowEvent::MouseInput { device_id: DEVICE_ID, state: ElementState::Pressed, button },
    );
}

unsafe fn emit_button_up(window: HWND, lparam: LPARAM, userdata: &WindowData, button: MouseButton) {
    let x = i32::from(loword_i16(lparam));
    let y = i32::from(hiword_i16(lparam));
    let _scope = PressPointScope::enter(window, x, y, None);
    let should_release = {
        let mut state = userdata.window_state_lock();
        let had_capture = state.mouse.capture_count > 0;
        state.mouse.capture_count = state.mouse.capture_count.saturating_sub(1);
        state.mouse.pressed_buttons &= !pressed_button_bit(button);
        if button == MouseButton::Left {
            state.pending_drag = None;
            state.mouse.left_down_position = None;
            state.mouse.left_move_position = None;
        }
        had_capture && state.mouse.capture_count == 0
    };
    if should_release && !window.is_null() {
        // SAFETY: `GetCapture` is thread-local; release only while `window` still holds capture.
        let owner = unsafe { GetCapture() };
        if should_release_capture(true, window, owner) {
            // SAFETY: `window` is non-null and currently owns mouse capture on this thread.
            crate::win32::ignore(unsafe { ReleaseCapture() });
        }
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
    if unsafe { GetClientRect(window, &mut rect) } == 0 {
        return PointerMoveKind::None;
    }
    let inside = x >= rect.left && x < rect.right && y >= rect.top && y < rect.bottom;
    match (was_inside, inside) {
        (false, true) => PointerMoveKind::Enter,
        (true, false) => PointerMoveKind::Leave,
        _ => PointerMoveKind::None,
    }
}

const INLINE_POINTER_BATCH: usize = 8;

#[inline]
fn inline_or_heap<'a, T: Copy + Default, const N: usize>(
    stack: &'a mut [T; N],
    heap: &'a mut Vec<T>,
    len: usize,
) -> &'a mut [T] {
    if len <= N {
        &mut stack[..len]
    } else {
        heap.resize(len, T::default());
        heap.as_mut_slice()
    }
}

unsafe fn handle_wm_touch(window: HWND, wparam: WPARAM, lparam: LPARAM, userdata: &WindowData) {
    let count = usize::from(loword(wparam as u32));
    let htouch = ptr::with_exposed_provenance_mut::<c_void>(lparam as usize);
    let mut stack_inputs = [TOUCHINPUT::default(); INLINE_POINTER_BATCH];
    let mut heap_inputs = Vec::new();
    let inputs = inline_or_heap(&mut stack_inputs, &mut heap_inputs, count);
    // SAFETY: reads `count` `TOUCHINPUT` structs from `htouch` and closes the handle afterwards.
    let ok = unsafe {
        GetTouchInputInfo(htouch, inputs.len() as u32, inputs.as_mut_ptr(), mem::size_of::<TOUCHINPUT>() as i32) != 0
    };
    if ok {
        let window_id = hwnd_to_window_id(window);
        for input in inputs.iter() {
            let mut pt = POINT { x: input.x / 100, y: input.y / 100 };
            // SAFETY: converts touch screen coordinate to `window` client coordinates.
            if unsafe { ScreenToClient(window, &mut pt) } == 0 {
                continue;
            }
            let phase = if (input.dwFlags & TOUCHEVENTF_DOWN) != 0 {
                TouchPhase::Started
            } else if (input.dwFlags & TOUCHEVENTF_UP) != 0 {
                TouchPhase::Ended
            } else if (input.dwFlags & TOUCHEVENTF_MOVE) != 0 {
                TouchPhase::Moved
            } else {
                continue;
            };
            let loc = PhysicalPosition::new(
                f64::from(pt.x) + f64::from(input.x % 100) / 100.0,
                f64::from(pt.y) + f64::from(input.y % 100) / 100.0,
            );
            userdata.event_loop_runner.send_touch_event(
                window_id,
                Touch {
                    device_id: DEVICE_ID,
                    phase,
                    location: loc,
                    force: None,
                    id: u64::from(input.dwID),
                },
                Some((None, Win32PointerSample::Touch(None))),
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
    if (flags & POINTER_FLAG_CANCELED) != 0 {
        Some(TouchPhase::Cancelled)
    } else if (flags & POINTER_FLAG_DOWN) != 0 {
        Some(TouchPhase::Started)
    } else if (flags & POINTER_FLAG_UP) != 0 {
        Some(TouchPhase::Ended)
    } else if (flags & POINTER_FLAG_UPDATE) != 0 && (flags & POINTER_FLAG_INCONTACT) != 0 {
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
    if unsafe { get_rects(info.sourceDevice, &mut device_rect, &mut display_rect) } == 0 {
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
    if unsafe { ScreenToClient(window, &mut pt) } == 0 {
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
    let pointer_id = u32::from(loword(wparam as u32));
    let mut entries = 0u32;
    let mut pointers = 0u32;
    // SAFETY: queries frame history dimensions.
    if unsafe { get_history(pointer_id, &mut entries, &mut pointers, ptr::null_mut()) } == 0 {
        return false;
    }
    let total = (entries as usize).saturating_mul(pointers as usize);
    let mut stack_infos = [POINTER_INFO::default(); INLINE_POINTER_BATCH];
    let mut heap_infos = Vec::new();
    let infos = inline_or_heap(&mut stack_infos, &mut heap_infos, total);
    // SAFETY: fills `infos` with `entries * pointers` pointer records.
    if unsafe { get_history(pointer_id, &mut entries, &mut pointers, infos.as_mut_ptr()) } == 0
    {
        return false;
    }

    let pointers_per_frame = pointers as usize;
    if !pointer_frame_handles_originating(infos, pointers_per_frame, pointer_id) {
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
        let (force, sample) = match info.pointerType {
            PT_TOUCH => {
                let ti_opt = dll::get_pointer_touch_info().and_then(|f| {
                    let mut ti = POINTER_TOUCH_INFO::default();
                    // SAFETY: `ti` is a valid writable `POINTER_TOUCH_INFO`.
                    (unsafe { f(info.pointerId, &mut ti) } != 0).then_some(ti)
                });
                let force = ti_opt.and_then(|ti| normalize_pressure(ti.pressure));
                let touch_info = ti_opt.map(|ti| Win32TouchInfo {
                    pointer_id: info.pointerId,
                    touch_mask: ti.touchMask,
                    contact_width_px: ti.rcContact.right.saturating_sub(ti.rcContact.left),
                    contact_height_px: ti.rcContact.bottom.saturating_sub(ti.rcContact.top),
                    pressure: ti.pressure,
                });
                (force, Some(Win32PointerSample::Touch(touch_info)))
            }
            PT_PEN => {
                let pi_opt = dll::get_pointer_pen_info().and_then(|f| {
                    let mut pi = POINTER_PEN_INFO::default();
                    // SAFETY: `pi` is a valid writable `POINTER_PEN_INFO`.
                    (unsafe { f(info.pointerId, &mut pi) } != 0).then_some(pi)
                });
                let force = pi_opt.and_then(|pi| normalize_pressure(pi.pressure));
                let pen_info = pi_opt.map(|pi| Win32PenInfo {
                    pointer_id: info.pointerId,
                    pen_flags: pi.penFlags,
                    pen_mask: pi.penMask,
                    pressure: pi.pressure,
                    rotation: pi.rotation,
                    tilt_x: pi.tiltX,
                    tilt_y: pi.tiltY,
                });
                (force, Some(Win32PointerSample::Pen(pen_info)))
            }
            PT_MOUSE => (None, Some(Win32PointerSample::Mouse)),
            PT_TOUCHPAD => (None, Some(Win32PointerSample::Touchpad)),
            _ => (None, None),
        };
        if idx < current_frame_len && info.pointerId == pointer_id {
            originating_handled = true;
        }
        if let Some(s) = sample {
            cache_pointer_source(info.pointerId, s, phase);
        }
        userdata.event_loop_runner.send_touch_event(
            window_id,
            Touch {
                device_id: DEVICE_ID,
                phase,
                location,
                force,
                id: u64::from(info.pointerId),
            },
            sample.map(|s| (Some(info.pointerId), s)),
        );
    }
    if originating_handled {
        // SAFETY: marks pointer frame messages handled only after handling the originating
        // pointer's current frame entry.
        crate::win32::ignore(unsafe { skip_frame(pointer_id) });
    }
    originating_handled
}

const MAX_CACHED_POINTER_SOURCES: usize = 32;

thread_local! {
    static POINTER_SOURCES: RefCell<VecDeque<(u32, Win32PointerSample)>> = const { RefCell::new(VecDeque::new()) };
}

fn cache_pointer_source(pointer_id: u32, sample: Win32PointerSample, phase: TouchPhase) {
    let kind_only = match sample {
        Win32PointerSample::Touch(_) => Win32PointerSample::Touch(None),
        Win32PointerSample::Pen(_) => Win32PointerSample::Pen(None),
        Win32PointerSample::Mouse => Win32PointerSample::Mouse,
        Win32PointerSample::Touchpad => Win32PointerSample::Touchpad,
    };
    POINTER_SOURCES.with(|list| {
        let mut list = list.borrow_mut();
        if matches!(phase, TouchPhase::Ended | TouchPhase::Cancelled) {
            list.retain(|(id, _)| *id != pointer_id);
            return;
        }
        if let Some((_, slot)) = list.iter_mut().find(|(id, _)| *id == pointer_id) {
            *slot = kind_only;
            return;
        }
        if list.len() >= MAX_CACHED_POINTER_SOURCES {
            let _ = list.pop_front();
        }
        list.push_back((pointer_id, kind_only));
    });
}

fn take_cached_pointer_source(pointer_id: u32) -> Option<Win32PointerSample> {
    POINTER_SOURCES.with(|list| {
        let mut list = list.borrow_mut();
        list.iter()
            .position(|(id, _)| *id == pointer_id)
            .and_then(|i| list.swap_remove_back(i))
            .map(|(_, sample)| sample)
    })
}

fn handle_wm_pointer_capture_changed(
    window: HWND,
    wparam: WPARAM,
    userdata: &WindowData,
) {
    let pointer_id = u32::from(loword(wparam as u32));
    let (live_pos, live_sample) = resolve_pointer_capture_info(window, pointer_id);
    let cached_sample = take_cached_pointer_source(pointer_id);
    let sample = live_sample.or(cached_sample);
    let location = live_pos
        .or_else(|| userdata.window_state_lock().mouse.last_position)
        .unwrap_or_else(|| PhysicalPosition::new(0.0, 0.0));
    userdata.event_loop_runner.send_touch_event(
        hwnd_to_window_id(window),
        Touch {
            device_id: DEVICE_ID,
            phase: TouchPhase::Cancelled,
            location,
            force: None,
            id: u64::from(pointer_id),
        },
        sample.map(|s| (Some(pointer_id), s)),
    );
}

fn resolve_pointer_capture_info(
    window: HWND,
    pointer_id: u32,
) -> (Option<PhysicalPosition<f64>>, Option<Win32PointerSample>) {
    let Some(get_info) = dll::get_pointer_info() else { return (None, None) };
    let mut info = POINTER_INFO::default();
    // SAFETY: `info` is a valid writable `POINTER_INFO` buffer for `GetPointerInfo`.
    if unsafe { get_info(pointer_id, &mut info) } == 0 {
        return (None, None);
    }
    let sample = match info.pointerType {
        PT_TOUCH => Some(Win32PointerSample::Touch(None)),
        PT_PEN => Some(Win32PointerSample::Pen(None)),
        PT_MOUSE => Some(Win32PointerSample::Mouse),
        PT_TOUCHPAD => Some(Win32PointerSample::Touchpad),
        _ => None,
    };
    if let Some(get_rects) = dll::get_pointer_device_rects() {
        // SAFETY: `window` and `info` belong to the live `WM_POINTERCAPTURECHANGED` dispatch.
        if let Some(pos) = unsafe { pointer_info_client_location(window, &info, get_rects) } {
            return (Some(pos), sample);
        }
    }
    let mut pt = info.ptPixelLocation;
    // SAFETY: converts pointer screen pixel coordinate to `window` client coordinates.
    let pos = (unsafe { ScreenToClient(window, &mut pt) } != 0)
        .then(|| PhysicalPosition::new(f64::from(pt.x), f64::from(pt.y)));
    (pos, sample)
}

fn normalize_pressure(pressure: u32) -> Option<Force> {
    (1..=1024).contains(&pressure).then(|| Force::Normalized(f64::from(pressure) / 1024.0))
}

#[cfg(test)]
#[path = "pointer_xbutton_tests.rs"]
mod xbutton_tests;

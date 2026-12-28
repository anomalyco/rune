//! Win32 mouse, wheel, double-click, capture, touch (`WM_TOUCH`), and pointer (`WM_POINTER*`) handlers.

mod wm_pointer;

use std::ffi::c_void;
use std::mem;
use std::ptr;
use std::time::Duration;

use rune_win32::Win32::Foundation::{HWND, LPARAM, RECT, WPARAM};
use rune_win32::Win32::System::SystemServices::{
    MK_LBUTTON, MK_MBUTTON, MK_RBUTTON, MK_XBUTTON1, MK_XBUTTON2,
};
use rune_win32::Win32::UI::Controls::{HOVER_DEFAULT, WM_MOUSELEAVE};
use rune_win32::Win32::UI::Input::KeyboardAndMouse::{
    GetCapture, ReleaseCapture, SetCapture, TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent,
};
use rune_win32::Win32::UI::WindowsAndMessaging::{
    GetClientRect, GetMessageExtraInfo, GetMessageTime, HTCAPTION, WHEEL_DELTA, WM_CAPTURECHANGED,
    WM_LBUTTONDBLCLK, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MBUTTONDBLCLK, WM_MBUTTONDOWN, WM_MBUTTONUP,
    WM_MOUSEHWHEEL, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_POINTERCAPTURECHANGED, WM_POINTERDOWN,
    WM_POINTERUP, WM_POINTERUPDATE, WM_RBUTTONDBLCLK, WM_RBUTTONDOWN, WM_RBUTTONUP, WM_TOUCH,
    WM_XBUTTONDBLCLK, WM_XBUTTONDOWN, WM_XBUTTONUP,
};

use crate::dpi::PhysicalPosition;
use crate::event::{
    ElementState, MouseButton, MouseScrollDelta, MouseScrollSource, TouchPhase, WindowEvent,
};
use crate::platform::windows::{hiword_i16, loword_i16};

#[cfg(test)]
pub(crate) use self::wm_pointer::{
    classify_pointer_phase, pointer_frame_handles_originating, split_screen_subpixel,
};
use self::wm_pointer::{
    handle_wm_pointer, handle_wm_pointer_capture_changed, handle_wm_touch,
    take_cached_pointer_source,
};
#[cfg(test)]
use self::wm_pointer::{
    MAX_CACHED_POINTER_SOURCES, PointerFrame, cache_pointer_source, dispatch_pointer_sample_batch,
    inline_or_heap,
};
use super::hooks::{ButtonDownKind, PressPointScope};
use super::keyboard::layout::LayoutCache;
use super::state::{CursorFlags, MouseProperties, WindowFlags, WindowState};
use super::wndproc::{ProcResult, WindowData, apply_modifiers, update_modifiers};
use super::{
    DEVICE_ID, get_x_lparam, get_xbutton_wparam, get_y_lparam, hwnd_to_window_id, loword,
};

/// `GetMessageExtraInfo()` signature identifying Windows mouse messages promoted from touch or pen.
pub(crate) const MI_WP_SIGNATURE: u32 = 0xFF51_5700;
/// Mask covering the upper 24 signature bits of `GetMessageExtraInfo()`.
pub(crate) const MI_WP_SIGNATURE_MASK: u32 = 0xFFFF_FF00;

/// Returns whether a raw `GetMessageExtraInfo()` value was promoted from a pen or touch pointer.
#[inline]
pub(crate) const fn is_promoted_pointer_extra_info(extra: usize) -> bool {
    (extra as u32) & MI_WP_SIGNATURE_MASK == MI_WP_SIGNATURE
}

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
                    let left_tracked =
                        (state.mouse.pressed_buttons & pressed_button_bit(MouseButton::Left)) != 0;
                    if left_down && left_tracked {
                        state.mouse.left_move_position = Some((x, y));
                    }
                    // Keep `pending_drag` alive across a hovering `WM_MOUSEMOVE` queued ahead of
                    // the kernel-promoted `WM_LBUTTONDOWN` after `DefWindowProcW(WM_POINTERDOWN)`.
                    if !left_down && !left_tracked && state.promoted_drag_pointer.is_some() {
                        false
                    } else {
                        state.advance_pending_drag((x, y), left_down)
                    }
                };
                if start_drag {
                    // SAFETY: lock is released; `window` is a live HWND on this UI thread.
                    unsafe {
                        super::os_drag::dispatch_os_drag_unlocked(window, HTCAPTION as usize);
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
                    userdata.send_window_event(
                        window_id,
                        WindowEvent::CursorEntered { device_id: DEVICE_ID },
                    );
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
                    userdata.send_window_event(
                        window_id,
                        WindowEvent::CursorLeft { device_id: DEVICE_ID },
                    );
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
                    WindowEvent::CursorMoved { device_id: DEVICE_ID, position, time: message_time() },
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
                    inverted: None,
                    momentum: None,
                    may_begin: None,
                    momentum_follows: None,
                    time: message_time(),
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
                    inverted: None,
                    momentum: None,
                    may_begin: None,
                    momentum_follows: None,
                    time: message_time(),
                },
            );
            Some(ProcResult::Value(0))
        }
        WM_LBUTTONDOWN | WM_LBUTTONDBLCLK => {
            // SAFETY: caller guarantees `window` is a valid HWND on this UI thread.
            unsafe {
                emit_button_down(window, lparam, userdata, MouseButton::Left, ButtonDownKind::Left);
            }
            Some(ProcResult::Value(0))
        }
        WM_LBUTTONUP => {
            // SAFETY: caller guarantees `window` is a valid HWND on this UI thread.
            unsafe { emit_button_up(window, lparam, userdata, MouseButton::Left) };
            Some(ProcResult::Value(0))
        }
        WM_RBUTTONDOWN | WM_RBUTTONDBLCLK => {
            // SAFETY: caller guarantees `window` is a valid HWND on this UI thread.
            unsafe {
                emit_button_down(
                    window,
                    lparam,
                    userdata,
                    MouseButton::Right,
                    ButtonDownKind::Right,
                );
            }
            Some(ProcResult::Value(0))
        }
        WM_RBUTTONUP => {
            // SAFETY: caller guarantees `window` is a valid HWND on this UI thread.
            unsafe { emit_button_up(window, lparam, userdata, MouseButton::Right) };
            Some(ProcResult::Value(0))
        }
        WM_MBUTTONDOWN | WM_MBUTTONDBLCLK => {
            // SAFETY: caller guarantees `window` is a valid HWND on this UI thread.
            unsafe {
                emit_button_down(
                    window,
                    lparam,
                    userdata,
                    MouseButton::Middle,
                    ButtonDownKind::Middle,
                );
            }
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
        WM_POINTERDOWN | WM_POINTERUPDATE | WM_POINTERUP | WM_POINTERCAPTURECHANGED => {
            let pointer_id = u32::from(loword(wparam as u32));
            let forward = should_forward_pointer_to_def_proc(
                &mut userdata.window_state_lock(),
                msg,
                pointer_id,
            );
            if msg == WM_POINTERDOWN
                || (forward && matches!(msg, WM_POINTERUP | WM_POINTERCAPTURECHANGED))
            {
                let _ = take_cached_pointer_source(pointer_id);
            }
            if forward {
                return Some(ProcResult::DefWindowProc(wparam));
            }
            if msg == WM_POINTERCAPTURECHANGED {
                handle_wm_pointer_capture_changed(window, wparam, userdata);
                Some(ProcResult::Value(0))
            } else {
                // SAFETY: `wparam` belongs to a live `WM_POINTER*` message on `window`.
                if unsafe { handle_wm_pointer(window, msg == WM_POINTERDOWN, wparam, userdata) } {
                    Some(ProcResult::Value(0))
                } else {
                    Some(ProcResult::DefWindowProc(wparam))
                }
            }
        }
        _ => None,
    }
}

const MAX_TRACKED_POINTERS: usize = 32;

fn set_bounded_pointer_id(list: &mut Vec<u32>, pointer_id: u32, present: bool) {
    if present {
        if !list.contains(&pointer_id) {
            if list.len() >= MAX_TRACKED_POINTERS {
                list.remove(0);
            }
            list.push(pointer_id);
        }
    } else {
        list.retain(|&id| id != pointer_id);
    }
}

/// Returns whether an OS move/size drag is currently deferred or active on `state`.
#[inline]
pub(super) fn has_active_or_pending_os_drag(state: &WindowState) -> bool {
    state.dragging
        || state.pending_drag.is_some()
        || state.window_flags().contains(WindowFlags::MARKER_IN_SIZE_MOVE)
}

/// Returns whether `pointer_id` currently has an unended in-contact `Touch` lifecycle in Rune.
#[inline]
pub(super) fn is_rune_pointer_active(state: &WindowState, pointer_id: u32) -> bool {
    state.active_rune_pointers.contains(&pointer_id)
}

/// Records or clears whether `pointer_id` has an active in-contact `Touch` lifecycle in Rune.
#[inline]
pub(super) fn set_rune_pointer_active(state: &mut WindowState, pointer_id: u32, active: bool) {
    set_bounded_pointer_id(&mut state.active_rune_pointers, pointer_id, active);
}

/// Returns whether `pointer_id` started mid-drag and is being forwarded to `DefWindowProcW`.
#[inline]
pub(super) fn is_forwarded_drag_pointer(state: &WindowState, pointer_id: u32) -> bool {
    state.forwarded_drag_pointers.contains(&pointer_id)
}

/// Records or clears a mid-drag contact forwarded to `DefWindowProcW` without entering Rune.
#[inline]
pub(super) fn set_forwarded_drag_pointer(state: &mut WindowState, pointer_id: u32, active: bool) {
    set_bounded_pointer_id(&mut state.forwarded_drag_pointers, pointer_id, active);
}

fn should_forward_pointer_to_def_proc(
    state: &mut WindowState,
    msg: u32,
    pointer_id: u32,
) -> bool {
    let matches_promoted = state.promoted_drag_pointer == Some(pointer_id);
    if msg == WM_POINTERDOWN {
        // A fresh `WM_POINTERDOWN` with a reused `pointerId` means any earlier contact with the
        // same ID already ended without reaching our release handler.
        if matches_promoted {
            state.promoted_drag_pointer = None;
            state.pending_drag = None;
        }
        set_rune_pointer_active(state, pointer_id, false);
        set_forwarded_drag_pointer(state, pointer_id, false);
        if has_active_or_pending_os_drag(state) {
            set_forwarded_drag_pointer(state, pointer_id, true);
            return true;
        }
        return false;
    }
    if matches_promoted {
        if matches!(msg, WM_POINTERUP | WM_POINTERCAPTURECHANGED) {
            state.promoted_drag_pointer = None;
            state.pending_drag = None;
        }
        set_rune_pointer_active(state, pointer_id, false);
        set_forwarded_drag_pointer(state, pointer_id, false);
        return true;
    }
    if is_forwarded_drag_pointer(state, pointer_id) {
        if matches!(msg, WM_POINTERUP | WM_POINTERCAPTURECHANGED) {
            set_forwarded_drag_pointer(state, pointer_id, false);
        }
        set_rune_pointer_active(state, pointer_id, false);
        return true;
    }
    if !has_active_or_pending_os_drag(state) {
        return false;
    }
    // Contacts that already delivered `TouchPhase::Started` before the OS drag began must still
    // reach Rune for `Moved`/`Ended`/`Cancelled` so touch mode cannot get stuck active.
    !is_rune_pointer_active(state, pointer_id)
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
    // SAFETY: `GetMessageExtraInfo` reads the current thread's message extra info.
    let extra = unsafe { GetMessageExtraInfo() };
    // SAFETY: caller guarantees `window` is a valid HWND on this UI thread.
    unsafe { emit_button_down_with_extra(window, lparam, userdata, button, kind, extra) };
}

unsafe fn emit_button_down_with_extra(
    window: HWND,
    lparam: LPARAM,
    userdata: &WindowData,
    button: MouseButton,
    kind: ButtonDownKind,
    extra: LPARAM,
) {
    let x = i32::from(loword_i16(lparam));
    let y = i32::from(hiword_i16(lparam));
    let is_promoted_left =
        button == MouseButton::Left && is_promoted_pointer_extra_info(extra as usize);
    {
        let mut state = userdata.window_state_lock();
        let promoted_drag = is_promoted_left && state.promoted_drag_pointer.is_some();
        if promoted_drag && state.dragging {
            return;
        }
        if !promoted_drag {
            state.pending_drag = None;
        }
        state.mouse.capture_count = state.mouse.capture_count.saturating_add(1);
        state.mouse.pressed_buttons |= pressed_button_bit(button);
        if button == MouseButton::Left {
            state.mouse.left_down_position = Some((x, y));
            state.mouse.left_move_position = None;
        }
    }
    let activated = userdata.hooks.take_pending_mouse_activate(kind);
    let _scope = PressPointScope::enter(window, x, y, Some(activated));
    if !window.is_null() {
        // SAFETY: retains mouse capture after releasing `window_state_lock`.
        let _ = unsafe { SetCapture(window) };
    }
    update_modifiers(window, userdata);
    userdata.send_window_event(
        hwnd_to_window_id(window),
        WindowEvent::MouseInput { device_id: DEVICE_ID, state: ElementState::Pressed, button, time: message_time() },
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
        // SAFETY: `GetCapture` is thread-local; release only while `window` still owns capture.
        let owner = unsafe { GetCapture() };
        if should_release_capture(true, window, owner) {
            // SAFETY: `window` is non-null and currently owns mouse capture on this thread.
            crate::win32::ignore(unsafe { ReleaseCapture() });
        }
    }
    update_modifiers(window, userdata);
    userdata.send_window_event(
        hwnd_to_window_id(window),
        WindowEvent::MouseInput { device_id: DEVICE_ID, state: ElementState::Released, button, time: message_time() },
    );
}

/// Returns the 32-bit wrapping millisecond timestamp of the last message retrieved on this thread.
#[inline]
pub(super) fn message_time() -> Option<Duration> {
    // SAFETY: `GetMessageTime` reads the current thread's last-message timestamp with no preconditions.
    let raw = unsafe { GetMessageTime() };
    Some(Duration::from_millis(u64::from(raw as u32)))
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

#[cfg(test)]
#[path = "pointer_drag_tests.rs"]
mod drag_tests;

#[cfg(test)]
#[path = "pointer_xbutton_tests.rs"]
mod xbutton_tests;

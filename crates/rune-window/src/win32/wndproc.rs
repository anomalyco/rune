//! Owned `RuneWndProc` and thread-event-target window procedures.
//!
//! Every OS-supplied `LPARAM` struct buffer (`CREATESTRUCTW`, `NCCALCSIZE_PARAMS`, `WINDOWPOS`,
//! `RECT`, `MINMAXINFO`) is accessed strictly via `std::ptr::with_exposed_provenance{,_mut}` and
//! raw place reads/writes (never `&mut *(lparam as *mut T)`). Structured cleanly so `SIMP-2` can
//! later fold Rune's Win32 subclasses directly into `RuneWndProc`.

use std::cell::Cell;
use std::ffi::c_void;
use std::mem;
use std::ptr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use rune_win32::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use rune_win32::Win32::Graphics::Gdi::{
    RDW_INTERNALPAINT, RedrawWindow, SC_SCREENSAVE, ValidateRect,
};
use rune_win32::Win32::UI::Input::Ime::ISC_SHOWUICOMPOSITIONWINDOW;
use rune_win32::Win32::UI::WindowsAndMessaging::{
    CREATESTRUCTW, DefWindowProcW, DestroyWindow, GIDC_ARRIVAL, GIDC_REMOVAL, GWL_USERDATA,
    GetMenu, HTCAPTION, MNC_CLOSE, PostMessageW, SC_MAXIMIZE, SC_MINIMIZE,
    SC_RESTORE, SIZE_MAXIMIZED, SIZE_MINIMIZED, SIZE_RESTORED, SWP_HIDEWINDOW, SWP_NOMOVE,
    SWP_NOSIZE, SWP_SHOWWINDOW, WINDOWPOS, WM_CANCELMODE, WM_CHAR,
    WM_CLOSE, WM_COMMAND, WM_CREATE,
    WM_DEADCHAR, WM_DESTROY, WM_DPICHANGED, WM_ENTERMENULOOP, WM_ENTERSIZEMOVE, WM_EXITMENULOOP,
    WM_EXITSIZEMOVE, WM_GETMINMAXINFO, WM_IME_COMPOSITION, WM_IME_ENDCOMPOSITION, WM_IME_NOTIFY,
    WM_IME_SETCONTEXT, WM_IME_STARTCOMPOSITION, WM_INPUT, WM_INPUT_DEVICE_CHANGE, WM_KEYDOWN,
    WM_KEYUP, WM_KILLFOCUS, WM_LBUTTONUP, WM_MENUCHAR, WM_MOUSEACTIVATE, WM_MOUSEMOVE,
    WM_NCACTIVATE, WM_NCCALCSIZE, WM_NCCREATE, WM_NCDESTROY, WM_NCLBUTTONDOWN, WM_PAINT, WM_PASTE,
    WM_SETCURSOR, WM_SETFOCUS, WM_SETTINGCHANGE, WM_SHOWWINDOW, WM_SIZE, WM_SIZING, WM_SYSCHAR,
    WM_SYSCOMMAND,
    WM_SYSCOLORCHANGE, WM_SYSDEADCHAR, WM_SYSKEYDOWN, WM_SYSKEYUP, WM_THEMECHANGED,
    WM_WINDOWPOSCHANGED, WM_WINDOWPOSCHANGING, WM_WTSSESSION_CHANGE,
};

use crate::dpi::{PhysicalPosition, PhysicalSize};
use crate::event::{DeviceEvent, DeviceId, Ime, WindowEvent};
use crate::keyboard::ModifiersState;
use crate::window::WindowId;

use super::cursor::handle_set_cursor;
use super::dpi::{handle_dpichanged, handle_getminmaxinfo, handle_nccalcsize, handle_sizing};
use super::event_loop::{
    DEFERRED_ACTION_MSG_ID, DESTROY_MSG_ID, EXEC_MSG_ID, EventLoopRunnerShared, InternalEvent,
    SET_RETAIN_STATE_ON_SIZE_MSG_ID, TASKBAR_BUTTON_CREATED_MSG_ID, TASKBAR_CREATED_MSG_ID,
    ThreadExecQueue, USER_EVENT_MSG_ID, drain_exec_queue,
};
use super::fullscreen::{handle_windowposchanging, set_skip_taskbar};
use super::hooks::{self, RecurseDepthGuard, WindowHooks};
use super::ime::{ImeContext, handle_ime_composition};
use super::keyboard::KeyEventBuilder;
use super::keyboard::layout::LayoutCache;
use super::pointer::{handle_pointer_message, message_time};
use super::raw_input;
use super::state::{ImeState, MouseProperties, WindowFlags, WindowState};
use super::window::InitData;
use super::{
    DEVICE_ID, get_window_long, hiword, hwnd_to_window_id, loword, set_window_long,
    should_def_window_proc_syskeydown,
};

/// Result returned by a `RuneWndProc` handler arm.
#[derive(Clone, Copy)]
pub(crate) enum ProcResult {
    DefWindowProc(WPARAM),
    Value(isize),
}

/// Per-window userdata stored in `GWL_USERDATA` for `RuneWndProc`.
pub(crate) struct WindowData {
    pub(crate) window_state: Arc<Mutex<WindowState>>,
    pub(crate) destroyed: Arc<AtomicBool>,
    pub(crate) event_loop_runner: EventLoopRunnerShared,
    pub(crate) key_event_builder: KeyEventBuilder,
    pub(crate) hooks: WindowHooks,
    pub(crate) userdata_removed: Cell<bool>,
    pub(crate) recurse_depth: Cell<u32>,
}

impl WindowData {
    #[inline]
    pub(crate) fn send_window_event(&self, window_id: WindowId, event: WindowEvent) {
        self.event_loop_runner.send_event(InternalEvent::WindowEvent { window_id, event });
    }

    #[inline]
    pub(crate) fn window_state_lock(&self) -> MutexGuard<'_, WindowState> {
        self.window_state.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// Userdata stored in `GWL_USERDATA` on the cloaked thread-event-target helper HWND.
pub(crate) struct ThreadMsgTargetData {
    pub(crate) event_loop_runner: EventLoopRunnerShared,
    pub(crate) exec_tasks: ThreadExecQueue,
    pub(crate) userdata_removed: Cell<bool>,
    pub(crate) recurse_depth: Cell<u32>,
}

/// Stores `modifiers` on `state` and returns whether `modifiers_state` changed.
#[inline]
pub(crate) fn apply_modifiers(state: &mut WindowState, modifiers: ModifiersState) -> bool {
    if state.modifiers_state == modifiers {
        return false;
    }
    state.modifiers_state = modifiers;
    true
}

/// Refreshes and emits `WindowEvent::ModifiersChanged` if the active modifier state changed.
pub(crate) fn update_modifiers(window: HWND, userdata: &WindowData) {
    let modifiers = LayoutCache::current_mods();
    let changed = apply_modifiers(&mut userdata.window_state_lock(), modifiers);
    if changed {
        userdata.send_window_event(
            hwnd_to_window_id(window),
            WindowEvent::ModifiersChanged(modifiers.into()),
        );
    }
}

/// Returns whether `WM_DPICHANGED` should refit a maximized window to the target monitor's `rcWork`.
pub(crate) fn should_refit_maximized_on_dpi_change(
    window_flags: WindowFlags,
    in_fullscreen: bool,
    is_zoomed: bool,
    size_changed: bool,
) -> bool {
    if size_changed || in_fullscreen {
        return false;
    }
    if window_flags.intersects(
        WindowFlags::MARKER_EXCLUSIVE_FULLSCREEN | WindowFlags::MARKER_BORDERLESS_FULLSCREEN,
    ) {
        return false;
    }
    window_flags.contains(WindowFlags::MAXIMIZED) || is_zoomed
}

/// Returns whether `WM_NCACTIVATE` should pass the documented `lparam = -1` sentinel to
/// `DefWindowProcW` so Windows does not repaint a classic non-client border on focus change.
pub(crate) fn should_suppress_ncactivate_paint(flags: WindowFlags) -> bool {
    !flags.contains(WindowFlags::MARKER_DECORATIONS) && !flags.contains(WindowFlags::CHILD)
}

/// Primary `RuneWndProc` window procedure registered for every Rune Win32 window.
pub(crate) unsafe extern "system" fn public_window_callback(
    window: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    // SAFETY: reads `GWL_USERDATA` installed during `WM_NCCREATE`.
    let raw_userdata = unsafe { get_window_long(window, GWL_USERDATA) };
    match (raw_userdata, msg) {
        (0, WM_NCCREATE) => {
            if lparam == 0 { return 0; }
            let cs_ptr = std::ptr::with_exposed_provenance::<CREATESTRUCTW>(lparam as usize);
            // SAFETY: `lparam` is non-null (checked above) and addresses a valid `CREATESTRUCTW` in `WM_NCCREATE`.
            let create_param = unsafe { (&raw const (*cs_ptr).lpCreateParams).read() };
            let userdata = if create_param.is_null() {
                hooks::take_standalone_init_flags()
                    .map(|flags| hooks::make_standalone_window_data(window, flags))
            } else {
                let init_ptr = create_param.cast::<InitData<'_>>();
                // SAFETY: `CreateWindowExW` passed `&mut initdata` synchronously on this stack.
                unsafe { (*init_ptr).on_nccreate(window) }
            };
            return match userdata {
                Some(userdata) => {
                    // SAFETY: installs owned `WindowData` pointer and forwards `WM_NCCREATE`.
                    unsafe {
                        set_window_long(window, GWL_USERDATA, userdata);
                        DefWindowProcW(window, msg, wparam, lparam)
                    }
                }
                // `WM_NCCREATE` returns `FALSE` (`0`) to abort creation cleanly.
                None => 0,
            };
        }
        (0, WM_CREATE) => return -1,
        (_, WM_CREATE) => {
            if lparam == 0 { return -1; }
            let cs_ptr = std::ptr::with_exposed_provenance::<CREATESTRUCTW>(lparam as usize);
            // SAFETY: `lparam` is non-null (checked above) and addresses a valid `CREATESTRUCTW` in `WM_CREATE`.
            let create_param = unsafe { (&raw const (*cs_ptr).lpCreateParams).read() };
            if create_param.is_null() {
                // SAFETY: standalone window has no `InitData`; forward `WM_CREATE` cleanly.
                return unsafe { DefWindowProcW(window, msg, wparam, lparam) };
            }
            let init_ptr = create_param.cast::<InitData<'_>>();
            // SAFETY: `initdata` stays live on the `CreateWindowExW` stack frame.
            let runner = unsafe { (*init_ptr).event_loop.runner_shared.clone() };
            let ok = runner
                .catch_unwind(|| {
                    // SAFETY: `init_ptr` stays live for synchronous `CreateWindowExW`.
                    unsafe { (*init_ptr).on_create() }
                })
                .is_some();
            if ok {
                // SAFETY: forwards `WM_CREATE` to `DefWindowProcW`.
                return unsafe { DefWindowProcW(window, msg, wparam, lparam) };
            }
            return -1;
        }
        (0, _) => {
            // SAFETY: forwards messages arriving before `WM_NCCREATE` or after `WM_NCDESTROY`.
            return unsafe { DefWindowProcW(window, msg, wparam, lparam) };
        }
        _ => {}
    }

    let userdata_ptr = std::ptr::with_exposed_provenance_mut::<WindowData>(raw_userdata as usize);
    // SAFETY: `_depth_guard` pins `userdata_ptr` alive across dispatch and unwind until depth 0.
    let _depth_guard = unsafe { RecurseDepthGuard::enter(userdata_ptr) };
    // SAFETY: `userdata_ptr` remains live for this entire frame via `_depth_guard`.
    let userdata = unsafe { &*userdata_ptr };

    if msg == WM_NCDESTROY {
        // Unregister and detach FIRST so any re-entrant hook teardown never re-borrows `WindowHooks`.
        hooks::unregister_live_window(window);
        userdata.destroyed.store(true, Ordering::Release);
        // SAFETY: detaches `WindowData` before teardown callbacks run.
        unsafe { set_window_long(window, GWL_USERDATA, 0) };
        userdata.userdata_removed.set(true);
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            MouseProperties::release_os_cursor_for_destroy(&userdata.window_state);
            userdata.hooks.on_ncdestroy(window);
            ImeContext::remove_window_state(window);
            0
        }))
        .unwrap_or(-1)
    } else {
        userdata
            .event_loop_runner
            .catch_unwind(|| {
                userdata.hooks.dispatch(window, msg, wparam, lparam, &mut |eff_lparam| {
                    // SAFETY: `window` and `userdata` stay pinned for this dispatch frame.
                    unsafe { public_window_callback_inner(window, msg, wparam, eff_lparam, userdata) }
                })
            })
            .unwrap_or(-1)
    }
}

pub(crate) unsafe fn public_window_callback_inner(
    window: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    userdata: &WindowData,
) -> isize {
    let mut result = ProcResult::DefWindowProc(wparam);
    let window_id = hwnd_to_window_id(window);

    let callback = || {
        if matches!(msg, WM_KEYDOWN | WM_SYSKEYDOWN | WM_KEYUP | WM_SYSKEYUP) {
            update_modifiers(window, userdata);
        }
        if matches!(
            msg,
            WM_KEYDOWN | WM_SYSKEYDOWN | WM_KEYUP | WM_SYSKEYUP | WM_CHAR | WM_SYSCHAR
                | WM_DEADCHAR | WM_SYSDEADCHAR | WM_SETFOCUS | WM_KILLFOCUS
        ) {
            let ime_composing =
                msg == WM_CHAR && userdata.window_state_lock().ime_state != ImeState::Disabled;
            let events = userdata.key_event_builder.process_message(
                window,
                msg,
                wparam,
                lparam,
                ime_composing,
                &mut result,
            );
            for ev in events {
                userdata.send_window_event(
                    window_id,
                    WindowEvent::KeyboardInput {
                        device_id: DEVICE_ID,
                        event: ev.event,
                        is_synthetic: ev.is_synthetic,
                        time: (!ev.is_synthetic).then(message_time).flatten(),
                    },
                );
            }
        }

        let pointer_res = {
            // SAFETY: `window` and `userdata` are live for this message dispatch.
            unsafe { handle_pointer_message(window, msg, wparam, lparam, userdata) }
        };
        if let Some(pointer_res) = pointer_res {
            result = pointer_res;
            return;
        }

        match msg {
            WM_NCCALCSIZE => {
                // SAFETY: `lparam` addresses `NCCALCSIZE_PARAMS` when `wparam != 0`, or `RECT`
                // when `wparam == 0` (null `lparam` returns `0` inside `handle_nccalcsize`).
                result = unsafe { handle_nccalcsize(window, wparam, lparam, userdata) };
            }
            WM_ENTERSIZEMOVE => {
                let mut state = userdata.window_state_lock();
                state.pending_drag = None;
                state.set_window_flags_in_place(|f| f.insert(WindowFlags::MARKER_IN_SIZE_MOVE));
                result = ProcResult::Value(0);
            }
            WM_EXITSIZEMOVE => {
                let was_dragging = {
                    let mut state = userdata.window_state_lock();
                    state.pending_drag = None;
                    let d = mem::take(&mut state.dragging);
                    state.set_window_flags_in_place(|f| f.remove(WindowFlags::MARKER_IN_SIZE_MOVE));
                    d
                };
                if was_dragging {
                    // SAFETY: posts balancing release after programmatic OS drag finishes.
                    crate::win32::ignore(unsafe { PostMessageW(window, WM_LBUTTONUP, 0, lparam) });
                }
                result = ProcResult::Value(0);
            }
            WM_NCLBUTTONDOWN => {
                let is_dragging = {
                    let mut state = userdata.window_state_lock();
                    state.pending_drag = None;
                    state.dragging
                };
                if is_dragging {
                    // SAFETY: forwards programmatic drag/resize to Win32 modal move/size loop.
                    let res = unsafe { DefWindowProcW(window, msg, wparam, lparam) };
                    let still_dragging = mem::take(&mut userdata.window_state_lock().dragging);
                    if still_dragging && !userdata.userdata_removed.get() {
                        // SAFETY: `DefWindowProcW` returned without entering `WM_EXITSIZEMOVE`.
                        crate::win32::ignore(unsafe {
                            PostMessageW(window, WM_LBUTTONUP, 0, lparam)
                        });
                    }
                    result = ProcResult::Value(res);
                } else {
                    if wparam == HTCAPTION as usize {
                        // SAFETY: dummy mouse-move cancels the ~500 ms Win32 titlebar click pause.
                        crate::win32::ignore(unsafe {
                            PostMessageW(window, WM_MOUSEMOVE, 0, 0)
                        });
                    }
                    result = ProcResult::DefWindowProc(wparam);
                }
            }
            WM_CLOSE => {
                userdata.send_window_event(window_id, WindowEvent::CloseRequested);
                result = ProcResult::Value(0);
            }
            WM_CANCELMODE => {
                userdata.window_state_lock().pending_drag = None;
                result = ProcResult::DefWindowProc(wparam);
            }
            WM_DESTROY => {
                {
                    let mut state = userdata.window_state_lock();
                    state.pending_drag = None;
                    state.active_pointer_down = None;
                    state.promoted_drag_pointer = None;
                    state.active_rune_pointers.clear();
                    state.forwarded_drag_pointers.clear();
                }
                MouseProperties::release_os_cursor_for_destroy(&userdata.window_state);
                userdata.send_window_event(window_id, WindowEvent::Destroyed);
                result = ProcResult::Value(0);
            }
            WM_NCDESTROY => result = ProcResult::Value(0),
            WM_PAINT => {
                if userdata.event_loop_runner.should_buffer() {
                    userdata.window_state_lock().redraw_requested = true;
                    userdata.event_loop_runner.queue_pending_redraw(
                        window,
                        &userdata.window_state,
                        &userdata.destroyed,
                    );
                    // SAFETY: validates `WM_PAINT` via `DefWindowProcW`; deferred wake arms once
                    // the active event handler exits and `dispatch_buffered_events` flushes.
                    let res = unsafe { DefWindowProcW(window, msg, wparam, lparam) };
                    result = ProcResult::Value(res);
                } else {
                    userdata.window_state_lock().redraw_requested = false;
                    // SAFETY: validates `WM_PAINT` before dispatching `RedrawRequested` so
                    // re-entrant modal loops or follow-up `request_redraw()` calls stay clean.
                    let res = unsafe { DefWindowProcW(window, msg, wparam, lparam) };
                    userdata.send_window_event(window_id, WindowEvent::RedrawRequested);
                    let redraw_requested =
                        mem::take(&mut userdata.window_state_lock().redraw_requested);
                    if redraw_requested && !userdata.destroyed.load(Ordering::Acquire) {
                        // SAFETY: requests next internal paint armed during `RedrawRequested`.
                        crate::win32::ignore(unsafe {
                            RedrawWindow(window, ptr::null(), ptr::null_mut(), RDW_INTERNALPAINT)
                        });
                    }
                    result = ProcResult::Value(res);
                }
            }
            WM_WINDOWPOSCHANGING => {
                // SAFETY: `lparam` addresses a live `WINDOWPOS` during `WM_WINDOWPOSCHANGING`.
                unsafe { handle_windowposchanging(window, lparam, userdata) };
                result = ProcResult::Value(0);
            }
            WM_SHOWWINDOW => {
                // Only `lparam == 0` is an explicit `ShowWindow`; `SW_OTHERZOOM`/`SW_OTHERUNZOOM`
                // must not flip visibility, while parent hide/show arrives via `WM_WINDOWPOSCHANGED`.
                if lparam == 0 {
                    WindowState::sync_external_visibility(&userdata.window_state, window, wparam != 0);
                }
                result = ProcResult::DefWindowProc(wparam);
            }
            WM_WINDOWPOSCHANGED => {
                if lparam == 0 {
                    result = ProcResult::Value(0);
                    return;
                }
                let wp_ptr = std::ptr::with_exposed_provenance::<WINDOWPOS>(lparam as usize);
                // SAFETY: `lparam` is non-null (checked above) and addresses a live `WINDOWPOS` during `WM_WINDOWPOSCHANGED`.
                let wp = unsafe { wp_ptr.read() };
                if (wp.flags & SWP_SHOWWINDOW) != 0 {
                    WindowState::sync_external_visibility(&userdata.window_state, window, true);
                } else if (wp.flags & SWP_HIDEWINDOW) != 0 {
                    WindowState::sync_external_visibility(&userdata.window_state, window, false);
                } else if (wp.flags & (SWP_NOMOVE | SWP_NOSIZE)) != (SWP_NOMOVE | SWP_NOSIZE) {
                    MouseProperties::sync_os_cursor_for_window(&userdata.window_state, window, false);
                }
                if (wp.flags & SWP_NOMOVE) == 0 {
                    userdata.send_window_event(
                        window_id,
                        WindowEvent::Moved(PhysicalPosition::new(wp.x, wp.y)),
                    );
                }
                result = ProcResult::DefWindowProc(wparam);
            }
            WM_SIZE => {
                let size = PhysicalSize::new(
                    u32::from(loword(lparam as u32)),
                    u32::from(hiword(lparam as u32)),
                );
                {
                    let mut state = userdata.window_state_lock();
                    if !state
                        .window_flags()
                        .contains(WindowFlags::MARKER_IN_SIZE_MOVE)
                    {
                        state.pending_drag = None;
                    }
                    if !state.window_flags().contains(WindowFlags::MARKER_RETAIN_STATE_ON_SIZE) {
                        match wparam as u32 {
                            SIZE_MAXIMIZED => state.set_window_flags_in_place(|f| {
                                f.insert(WindowFlags::MAXIMIZED);
                                f.remove(WindowFlags::MINIMIZED);
                            }),
                            SIZE_MINIMIZED => state.set_window_flags_in_place(|f| {
                                // Preserve `MAXIMIZED` so restoring a minimized maximized window retains it.
                                f.insert(WindowFlags::MINIMIZED);
                            }),
                            SIZE_RESTORED => state.set_window_flags_in_place(|f| {
                                f.remove(WindowFlags::MAXIMIZED | WindowFlags::MINIMIZED);
                            }),
                            // `SIZE_MAXSHOW` / `SIZE_MAXHIDE` apply to other pop-up windows.
                            _ => {}
                        }
                    }
                }
                MouseProperties::sync_os_cursor_for_window(
                    &userdata.window_state,
                    window,
                    wparam as u32 == SIZE_MINIMIZED,
                );
                userdata.send_window_event(window_id, WindowEvent::Resized(size));
                result = ProcResult::Value(0);
            }
            WM_SIZING => {
                // SAFETY: `lparam` addresses a live `RECT` during `WM_SIZING`.
                result = unsafe { handle_sizing(window, wparam, lparam, userdata) };
            }
            WM_MENUCHAR => result = ProcResult::Value((MNC_CLOSE << 16) as isize),
            WM_IME_STARTCOMPOSITION => {
                let started = {
                    let mut state = userdata.window_state_lock();
                    if state.ime_allowed {
                        state.ime_state = ImeState::Enabled;
                        true
                    } else {
                        false
                    }
                };
                if started {
                    userdata.send_window_event(window_id, WindowEvent::Ime(Ime::Enabled));
                }
                result = ProcResult::DefWindowProc(wparam);
            }
            WM_IME_COMPOSITION => {
                // SAFETY: `window` is a live HWND receiving `WM_IME_COMPOSITION`.
                unsafe { handle_ime_composition(window, window_id, lparam, userdata) };
                // Suppress OS composition window by returning 0 instead of DefWindowProcW.
                result = ProcResult::Value(0);
            }
            WM_IME_ENDCOMPOSITION => {
                ImeContext::on_end_composition(window);
                let (active, was_preedit) = {
                    let w = userdata.window_state_lock();
                    (w.ime_allowed || w.ime_state != ImeState::Disabled, w.ime_state == ImeState::Preedit)
                };
                if active {
                    if was_preedit {
                        // Recover Hangul IME final syllable committed on `WM_IME_ENDCOMPOSITION`.
                        // SAFETY: acquires current IMM32 context on this UI thread.
                        let committed = unsafe { ImeContext::current(window).get_composed_text() };
                        userdata.send_window_event(
                            window_id,
                            WindowEvent::Ime(Ime::Preedit(String::new(), None)),
                        );
                        if let Some(text) = committed {
                            if !text.is_empty() {
                                userdata.send_window_event(window_id, WindowEvent::Ime(Ime::Commit(text)));
                            }
                        }
                    }
                    userdata.window_state_lock().ime_state = ImeState::Disabled;
                    userdata.send_window_event(window_id, WindowEvent::Ime(Ime::Disabled));
                }
                result = ProcResult::DefWindowProc(wparam);
            }
            WM_IME_NOTIFY => {
                let (allowed, scale) = {
                    let w = userdata.window_state_lock();
                    (w.ime_allowed, w.scale_factor)
                };
                if allowed {
                    // SAFETY: updates IMM32 candidate window placement for open candidate lists.
                    unsafe { ImeContext::handle_ime_notify(window, wparam as u32, lparam, scale) };
                }
                result = ProcResult::DefWindowProc(wparam);
            }
            WM_IME_SETCONTEXT => {
                let masked = lparam & !(ISC_SHOWUICOMPOSITIONWINDOW as isize);
                // SAFETY: forwards masked `WM_IME_SETCONTEXT` to `DefWindowProcW`.
                result = ProcResult::Value(unsafe { DefWindowProcW(window, msg, wparam, masked) });
            }
            WM_SYSCOMMAND => {
                // Low 4 bits of `wParam` are reserved by Windows; match masked and forward raw.
                match (wparam as u32) & 0xFFF0 {
                    SC_RESTORE | SC_MAXIMIZE => {
                        userdata
                            .window_state_lock()
                            .set_window_flags_in_place(|f| f.remove(WindowFlags::MINIMIZED));
                    }
                    SC_MINIMIZE => {
                        userdata
                            .window_state_lock()
                            .set_window_flags_in_place(|f| f.insert(WindowFlags::MINIMIZED));
                    }
                    SC_SCREENSAVE => {
                        let in_fullscreen = userdata.window_state_lock().fullscreen.is_some();
                        if in_fullscreen {
                            result = ProcResult::Value(0);
                            return;
                        }
                    }
                    _ => {}
                }
                result = ProcResult::DefWindowProc(wparam);
            }
            WM_KEYDOWN | WM_SYSKEYDOWN => {
                if msg == WM_SYSKEYDOWN && should_def_window_proc_syskeydown(wparam) {
                    result = ProcResult::DefWindowProc(wparam);
                }
            }
            WM_KEYUP | WM_SYSKEYUP => {
                // SAFETY: checks whether `window` owns a native menu bar for Alt menu activation.
                if msg == WM_SYSKEYUP && unsafe { !GetMenu(window).is_null() } {
                    result = ProcResult::DefWindowProc(wparam);
                }
            }
            WM_NCACTIVATE => {
                let is_active = wparam != 0;
                let (changed, mut flags) = {
                    let mut state = userdata.window_state_lock();
                    if !is_active {
                        state.pending_drag = None;
                    }
                    (state.set_active(is_active), state.window_flags)
                };
                if changed {
                    if is_active {
                        gain_active_focus(window, window_id, userdata);
                    } else {
                        lose_active_focus(window, window_id, userdata);
                    }
                    flags = userdata.window_state_lock().window_flags;
                }
                if should_suppress_ncactivate_paint(flags) {
                    // SAFETY: forwards `WM_NCACTIVATE` with documented `lparam = -1` sentinel so
                    // Windows skips painting a non-client border on borderless top-level windows.
                    result = ProcResult::Value(unsafe { DefWindowProcW(window, msg, wparam, -1) });
                } else {
                    result = ProcResult::DefWindowProc(wparam);
                }
            }
            WM_SETFOCUS => {
                let changed = userdata.window_state_lock().set_focused(true);
                if changed {
                    gain_active_focus(window, window_id, userdata);
                }
                result = ProcResult::Value(0);
            }
            WM_KILLFOCUS => {
                userdata.hooks.clear_mouse_activate();
                let changed = {
                    let mut state = userdata.window_state_lock();
                    state.pending_drag = None;
                    state.set_focused(false)
                };
                if changed {
                    lose_active_focus(window, window_id, userdata);
                }
                result = ProcResult::Value(0);
            }
            WM_MOUSEACTIVATE => {
                // SAFETY: queries default activation verdict before noting client button activation.
                let res = unsafe { DefWindowProcW(window, msg, wparam, lparam) };
                userdata.hooks.note_mouse_activate(lparam, res);
                result = ProcResult::Value(res);
            }
            WM_PASTE | WM_COMMAND | WM_ENTERMENULOOP | WM_EXITMENULOOP | WM_WTSSESSION_CHANGE => {
                result = match userdata.hooks.handle_core_hook_message(window as isize, msg, wparam, lparam) {
                    Some(v) => ProcResult::Value(v),
                    None => ProcResult::DefWindowProc(wparam),
                };
            }
            WM_SETCURSOR => {
                result = handle_set_cursor(window, wparam, lparam, &userdata.window_state);
            }
            WM_GETMINMAXINFO => {
                // SAFETY: `lparam` addresses a live `MINMAXINFO` struct.
                unsafe { handle_getminmaxinfo(window, lparam, userdata) };
                result = ProcResult::Value(0);
            }
            WM_DPICHANGED => {
                // SAFETY: `lparam` addresses a live suggested `RECT` during `WM_DPICHANGED`.
                unsafe { handle_dpichanged(window, window_id, wparam, lparam, userdata) };
                result = ProcResult::Value(0);
            }
            WM_SETTINGCHANGE | WM_SYSCOLORCHANGE | WM_THEMECHANGED => {
                // SAFETY: on `WM_SETTINGCHANGE`, `lparam` is null or NUL-terminated UTF-16.
                unsafe { hooks::handle_system_settings_change(window, window_id, msg, wparam, lparam, userdata) };
                result = ProcResult::DefWindowProc(wparam);
            }
            _ => {
                if msg == DESTROY_MSG_ID.get() {
                    // SAFETY: destroys `window` on its owning UI thread.
                    crate::win32::ignore(unsafe { DestroyWindow(window) });
                    result = ProcResult::Value(0);
                } else if msg == SET_RETAIN_STATE_ON_SIZE_MSG_ID.get() {
                    userdata.window_state_lock().set_window_flags_in_place(|f| {
                        f.set(WindowFlags::MARKER_RETAIN_STATE_ON_SIZE, wparam != 0);
                    });
                    result = ProcResult::Value(0);
                } else if msg == DEFERRED_ACTION_MSG_ID.get() {
                    userdata.hooks.run_deferred_action(wparam as u64);
                    result = ProcResult::Value(0);
                } else if msg == TASKBAR_CREATED_MSG_ID.get() || msg == TASKBAR_BUTTON_CREATED_MSG_ID.get() {
                    // SAFETY: run default handling first so our `DeleteTab` / replay always runs last.
                    let res = unsafe { DefWindowProcW(window, msg, wparam, lparam) };
                    let skip_taskbar = userdata.window_state_lock().skip_taskbar;
                    if skip_taskbar {
                        // SAFETY: re-applies `skip_taskbar` after Explorer restarts.
                        unsafe { set_skip_taskbar(window, true) };
                    }
                    if msg == TASKBAR_BUTTON_CREATED_MSG_ID.get() {
                        userdata.hooks.notify_taskbar_button_created(window as isize);
                    }
                    result = ProcResult::Value(res);
                } else {
                    result = ProcResult::DefWindowProc(wparam);
                }
            }
        }
    };

    userdata
        .event_loop_runner
        .catch_unwind(callback)
        .unwrap_or_else(|| result = ProcResult::Value(-1));

    match result {
        // SAFETY: default Win32 message processing for unhandled messages.
        ProcResult::DefWindowProc(wp) => unsafe { DefWindowProcW(window, msg, wp, lparam) },
        ProcResult::Value(v) => v,
    }
}

fn gain_active_focus(window: HWND, window_id: WindowId, userdata: &WindowData) {
    update_modifiers(window, userdata);
    MouseProperties::sync_os_cursor_for_window(&userdata.window_state, window, false);
    userdata.send_window_event(window_id, WindowEvent::Focused(true));
}

fn lose_active_focus(window: HWND, window_id: WindowId, userdata: &WindowData) {
    raw_input::reset_absolute_mouse();
    userdata.window_state_lock().modifiers_state = ModifiersState::empty();
    MouseProperties::sync_os_cursor_for_window(&userdata.window_state, window, false);
    userdata.send_window_event(
        window_id,
        WindowEvent::ModifiersChanged(ModifiersState::empty().into()),
    );
    userdata.send_window_event(window_id, WindowEvent::Focused(false));
}

/// Window procedure for the cloaked thread-event-target helper window.
pub(crate) unsafe extern "system" fn thread_event_target_callback(
    window: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    // SAFETY: reads `GWL_USERDATA` installed after helper window creation.
    let raw = unsafe { get_window_long(window, GWL_USERDATA) };
    if raw == 0 {
        // SAFETY: forwards messages arriving before `GWL_USERDATA` is set.
        return unsafe { DefWindowProcW(window, msg, wparam, lparam) };
    }
    let ptr = std::ptr::with_exposed_provenance_mut::<ThreadMsgTargetData>(raw as usize);
    // SAFETY: `ptr` stays allocated until `recurse_depth == 0` after `WM_NCDESTROY`.
    let userdata = unsafe { &*ptr };
    userdata.recurse_depth.set(userdata.recurse_depth.get() + 1);

    if msg != WM_PAINT {
        // SAFETY: triggers internal paint on helper window so modal loops stay responsive.
        crate::win32::ignore(unsafe { RedrawWindow(window, ptr::null(), ptr::null_mut(), RDW_INTERNALPAINT) });
    }

    let res = userdata
        .event_loop_runner
        .catch_unwind(|| match msg {
            WM_NCDESTROY => {
                // SAFETY: detaches `ThreadMsgTargetData` prior to dropping it once at depth 0.
                unsafe { set_window_long(window, GWL_USERDATA, 0) };
                userdata.userdata_removed.set(true);
                0
            }
            WM_PAINT => {
                // SAFETY: validates helper window paint region and forwards to `DefWindowProcW`.
                unsafe {
                    crate::win32::ignore(ValidateRect(window, ptr::null()));
                    DefWindowProcW(window, msg, wparam, lparam)
                }
            }
            WM_INPUT_DEVICE_CHANGE => {
                let event = match wparam as u32 {
                    GIDC_ARRIVAL => DeviceEvent::Added,
                    GIDC_REMOVAL => { raw_input::reset_absolute_mouse_device(DeviceId(lparam as usize as u64)); DeviceEvent::Removed }
                    _ => return 0,
                };
                userdata.event_loop_runner.send_event(InternalEvent::DeviceEvent {
                    device_id: DeviceId(lparam as usize as u64),
                    event,
                });
                0
            }
            WM_INPUT => {
                let hraw = ptr::with_exposed_provenance_mut::<c_void>(lparam as usize);
                if let Some(data) = raw_input::get_raw_input_data(hraw) {
                    raw_input::dispatch_raw_input(data, |device_id, event| {
                        userdata
                            .event_loop_runner
                            .send_event(InternalEvent::DeviceEvent { device_id, event });
                    });
                }
                // SAFETY: Win32 requires `DefWindowProcW` to clean up `WM_INPUT`.
                unsafe { DefWindowProcW(window, msg, wparam, lparam) }
            }
            _ if msg == USER_EVENT_MSG_ID.get() => {
                userdata.event_loop_runner.send_event(InternalEvent::UserEvent);
                0
            }
            _ if msg == EXEC_MSG_ID.get() => {
                drain_exec_queue(&userdata.exec_tasks);
                0
            }
            // SAFETY: default processing for unhandled helper messages.
            _ => unsafe { DefWindowProcW(window, msg, wparam, lparam) },
        })
        .unwrap_or(-1);

    let depth = userdata.recurse_depth.get() - 1;
    userdata.recurse_depth.set(depth);
    if userdata.userdata_removed.get() && depth == 0 {
        // SAFETY: last active frame after `WM_NCDESTROY` cleared `GWL_USERDATA`.
        drop(unsafe { Box::from_raw(ptr) });
    }
    res
}